use itertools::Itertools;
use typed_path::Utf8WindowsPath;

use crate::{
    analysis::installers::nsis::{state::NsisState, strings::NsisStr},
    traits::AsciiExt,
};

/// Simulates the effect that calling a function of the nsExec plugin has on the stack.
///
/// The command that nsExec was called with is replaced with its exit code. For `ExecToStack`, the
/// output of the command is below the exit code.
///
/// The command isn't run, so it is assumed to have succeeded without any output.
///
/// <https://github.com/NSIS-Dev/nsis/blob/v311/Contrib/nsExec/nsexec.c>
pub fn call(function: NsisStr, state: &mut NsisState) {
    let is_exec_to_stack = function == "ExecToStack";
    if !is_exec_to_stack && function != "Exec" && function != "ExecToLog" {
        return;
    }

    let command = loop {
        match state
            .stack
            .pop()
            .map(|argument| argument.into_string_lossy())
        {
            Some(argument) if is_option(&argument) => {}
            command => break command.unwrap_or_default(),
        }
    };

    if command.is_empty() {
        state.stack.push(state.encode("error").into());
        return;
    }

    if is_exec_to_stack {
        state.stack.push(state.encode("").into());
    }

    let exit_code = if is_process_search(&command) || is_installed_search(&command) {
        "1"
    } else {
        "0"
    };
    state.stack.push(state.encode(exit_code).into());
}

/// Returns `true` if the argument is an option rather than the command to run.
fn is_option(argument: &str) -> bool {
    const TIMEOUT: &str = "/TIMEOUT=";

    argument
        .get(..TIMEOUT.len())
        .is_some_and(|prefix| prefix.eq_ignore_ascii_case(TIMEOUT))
        || argument.eq_ignore_ascii_case("/OEM")
        || argument.eq_ignore_ascii_case("/MBCS")
}

/// Returns `true` if the command searches for a running process.
///
/// Installers use this to check whether the app is already running, where an exit code of `0` means
/// that it is. electron-builder installers quit in that case, before anything has been installed.
///
/// `tasklist` succeeds even if there are no matching processes, so it is only a search if its output
/// is passed to `find` or `findstr`.
///
/// <https://github.com/electron-userland/electron-builder/blob/v26.0.0/packages/app-builder-lib/templates/nsis/include/allowOnlyOneInstallerInstance.nsh>
fn is_process_search(command: &str) -> bool {
    let is_filtered_task_list = command.split_once('|').is_some_and(|(list, filter)| {
        list.contains_ignore_ascii_case("tasklist") && filter.contains_ignore_ascii_case("find")
    });

    (is_filtered_task_list
        || command.contains_ignore_ascii_case("Get-Process")
        || command.contains_ignore_ascii_case("Win32_Process"))
        && !command.contains_ignore_ascii_case("Stop-Process")
}

/// Returns `true` if the command searches for an installed service, registry key or program.
///
/// Like with running processes, an exit code of `0` means that it was found, and installers may quit
/// if the app is already installed.
fn is_installed_search(command: &str) -> bool {
    let is_program = |word: &str, name: &str| {
        Utf8WindowsPath::new(word)
            .file_stem()
            .is_some_and(|stem| stem.eq_ignore_ascii_case(name))
    };

    let mut words = command
        .split(|char: char| char.is_whitespace() || char == '"')
        .filter(|word| !word.is_empty())
        .peekable();

    // `where` is also a PowerShell alias and a WMIC keyword, so it has to be the command itself
    words.peek().is_some_and(|word| is_program(word, "where"))
        || words.tuple_windows().any(|(word, next)| {
            (word.eq_ignore_ascii_case("/c") && is_program(next, "where"))
                || (is_program(word, "reg") && next.eq_ignore_ascii_case("query"))
                || (is_program(word, "sc")
                    && ["query", "queryex"]
                        .iter()
                        .any(|query| next.eq_ignore_ascii_case(query)))
        })
}

#[cfg(test)]
mod tests {
    use rstest::rstest;

    use crate::analysis::installers::nsis::{
        header::{Compression, Header},
        state::NsisState,
        test_installer::TestInstaller,
    };

    /// Returns the stack, from bottom to top, after calling nsExec with the given arguments.
    fn call(function: &str, arguments: &[&str]) -> Vec<String> {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        // Plugin arguments are pushed in reverse so that the first is at the top of the stack
        for argument in arguments.iter().rev() {
            installer.push(argument);
        }
        installer.call_plugin("nsExec.dll", function);

        let data = installer.header();
        let header = Header::read_from(&data, false).unwrap();
        let mut state = NsisState::new(&data, &header, None).unwrap();
        state.execute_code_segment(0).unwrap();
        state
            .stack
            .iter()
            .map(|value| value.to_string_lossy().into_owned())
            .collect()
    }

    #[rstest]
    #[case::exec("Exec", &["0"])]
    #[case::exec_to_log("ExecToLog", &["0"])]
    #[case::exec_to_stack("ExecToStack", &["", "0"])]
    fn replaces_command_with_result(#[case] function: &str, #[case] expected: &[&str]) {
        assert_eq!(call(function, &["setup.exe /S"]), expected);
    }

    #[rstest]
    #[case::uppercase(&["/TIMEOUT=5000", "/OEM", "/MBCS", "setup.exe", "unrelated"])]
    #[case::lowercase(&["/timeout=5000", "/oem", "/mbcs", "setup.exe", "unrelated"])]
    fn only_removes_its_own_arguments(#[case] arguments: &[&str]) {
        assert_eq!(call("Exec", arguments), ["unrelated", "0"]);
    }

    #[test]
    fn missing_command_is_an_error() {
        assert_eq!(call("ExecToStack", &[]), ["error"]);
    }

    #[test]
    fn unknown_function_does_not_change_the_stack() {
        assert_eq!(call("Unknown", &["setup.exe"]), ["setup.exe"]);
    }

    /// Installers search for running processes to ask for them to be closed. An exit code of `0`
    /// means that one was found, and that the installer should not continue.
    #[rstest]
    #[case::tasklist(r#"cmd.exe /C TASKLIST /FI "IMAGENAME eq App.exe" | find.exe "App.exe""#)]
    #[case::get_process(r#"powershell.exe -C "if (Get-Process App) { exit 0 } else { exit 1 }""#)]
    #[case::cim(r#"powershell.exe -C "Get-CimInstance -ClassName Win32_Process | ? { $_.Path }""#)]
    fn finds_no_running_processes(#[case] command: &str) {
        assert_eq!(call("Exec", &[command]), ["1"]);
    }

    /// `tasklist` succeeds even if there are no matching processes.
    #[rstest]
    #[case::tasklist(r#"tasklist /NH /FI "IMAGENAME eq App.exe""#)]
    #[case::cmd(r#"cmd.exe /C "tasklist /FI "IMAGENAME eq App.exe" > processes.txt""#)]
    fn listing_processes_succeeds(#[case] command: &str) {
        assert_eq!(call("ExecToStack", &[command]), ["", "0"]);
    }

    /// Installers check whether the app is already installed, where an exit code of `0` means that
    /// it is.
    #[rstest]
    #[case::service("sc query AppService")]
    #[case::service_path(r#""C:\Windows\System32\sc.exe" QUERYEX AppService"#)]
    #[case::registry(r#"cmd.exe /C "reg.exe query HKLM\Software\App /v Version""#)]
    #[case::program("where app.exe")]
    #[case::program_cmd(r"%SystemRoot%\System32\cmd.exe /c where.exe app")]
    fn finds_nothing_installed(#[case] command: &str) {
        assert_eq!(call("Exec", &[command]), ["1"]);
    }

    #[rstest]
    #[case::service("sc create AppService binPath= query.exe")]
    #[case::registry(r"reg add HKLM\Software\App /v query")]
    #[case::wmic(r#"wmic process where "name='App.exe'" call terminate"#)]
    #[case::power_shell(r#"powershell.exe -C "Get-Service | where Name -eq App | Remove-Service""#)]
    fn commands_similar_to_queries_succeed(#[case] command: &str) {
        assert_eq!(call("Exec", &[command]), ["0"]);
    }

    #[rstest]
    #[case::taskkill("taskkill.exe /F /IM App.exe")]
    #[case::stop_process(r#"powershell.exe -C "Get-Process App | Stop-Process""#)]
    fn stopping_processes_succeeds(#[case] command: &str) {
        assert_eq!(call("Exec", &[command]), ["0"]);
    }
}
