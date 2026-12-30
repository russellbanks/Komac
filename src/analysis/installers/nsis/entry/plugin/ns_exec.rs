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

    let exit_code = if is_output_search(&command) || is_installed_search(&command) {
        "1"
    } else if is_process_search(&command) {
        else_exit_code(&command).unwrap_or("1")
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

/// Returns `true` if the command searches the output of another command with `find` or `findstr`.
///
/// Commands are assumed to not have any output, so nothing is found. Installers use this to check
/// whether the app is running, as `tasklist` succeeds even if there are no matching processes.
fn is_output_search(command: &str) -> bool {
    command.split('|').skip(1).any(|filter| {
        words(filter)
            .next()
            .is_some_and(|word| is_program(word, "find") || is_program(word, "findstr"))
    })
}

/// Returns `true` if the command searches for a running process with PowerShell.
///
/// Installers use this to check whether the app is already running, where an exit code of `0` means
/// that it is. electron-builder installers quit in that case, before anything has been installed.
///
/// <https://github.com/electron-userland/electron-builder/blob/v26.0.0/packages/app-builder-lib/templates/nsis/include/allowOnlyOneInstallerInstance.nsh>
fn is_process_search(command: &str) -> bool {
    ["Get-Process", "Win32_Process"]
        .iter()
        .any(|search| command.contains_ignore_ascii_case(search))
        && !command.contains_ignore_ascii_case("Stop-Process")
}

/// Returns the exit code from `else { exit 1 }` in a PowerShell command, which is used when what
/// the command searches for was not found. This can be negative.
fn else_exit_code(command: &str) -> Option<&str> {
    command
        .split(|char: char| !char.is_ascii_alphanumeric() && char != '-')
        .filter(|word| !word.is_empty())
        .tuple_windows()
        .find(|(keyword, exit, code)| {
            keyword.eq_ignore_ascii_case("else")
                && exit.eq_ignore_ascii_case("exit")
                && code.parse::<i32>().is_ok()
        })
        .map(|(.., code)| code)
}

/// Returns `true` if the command searches for an installed service or registry key.
///
/// Like with running processes, an exit code of `0` means that it was found, and installers may quit
/// if the app is already installed.
fn is_installed_search(command: &str) -> bool {
    words(command).tuple_windows().any(|(word, next)| {
        (is_program(word, "reg") && next.eq_ignore_ascii_case("query"))
            || (is_program(word, "sc")
                && (next.eq_ignore_ascii_case("query") || next.eq_ignore_ascii_case("queryex")))
    })
}

/// Returns the words of a command, without any quotes.
fn words(command: &str) -> impl Iterator<Item = &str> + Clone {
    command
        .split(|char: char| char.is_whitespace() || char == '"')
        .filter(|word| !word.is_empty())
}

/// Returns `true` if the word is the name of the program or a path to it.
///
/// Options can directly follow the program, such as in `findstr/i`.
fn is_program(word: &str, name: &str) -> bool {
    let without_options = word.split_once('/').map_or(word, |(program, _)| program);

    [word, without_options].into_iter().any(|program| {
        Utf8WindowsPath::new(program)
            .file_stem()
            .is_some_and(|stem| stem.eq_ignore_ascii_case(name))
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
    fn finds_nothing_installed(#[case] command: &str) {
        assert_eq!(call("Exec", &[command]), ["1"]);
    }

    /// Installers use `where` to check that a program they need is installed.
    #[rstest]
    #[case::program("where git")]
    #[case::cmd(r"%SystemRoot%\System32\cmd.exe /c where.exe git")]
    fn finds_required_programs(#[case] command: &str) {
        assert_eq!(call("Exec", &[command]), ["0"]);
    }

    /// Commands are assumed to have no output, which `find` and `findstr` fail to find anything in.
    #[rstest]
    #[case::wmic(r#"cmd /c wmic process get name | find "App.exe""#)]
    #[case::net("cmd /c net start | findstr AppService")]
    #[case::path(r#"cmd /c sc qc App |"%SystemRoot%\System32\FIND.EXE" /I "App""#)]
    #[case::chained(r#"cmd /c net start | find "App" >NUL && exit 0 || exit 1"#)]
    #[case::option_without_space(r#"cmd /c tasklist|findstr/i "App.exe""#)]
    #[case::path_with_option(r"cmd /c net start | C:\Windows\System32\findstr.exe/i/c:App")]
    #[case::path_with_forward_slashes(r#"cmd /c net start | "C:/Windows/System32/find.exe" "App""#)]
    fn finds_nothing_in_output(#[case] command: &str) {
        assert_eq!(call("Exec", &[command]), ["1"]);
    }

    /// The exit codes for whether a process was found are chosen by the script.
    #[rstest]
    #[case::found_is_0("if (Get-Process App) { exit 0 } else { exit 1 }", "1")]
    #[case::found_is_1("if (Get-Process App) {exit 1} else {exit 0}", "0")]
    #[case::found_is_0_uppercase("IF (Get-Process App) { EXIT 0 } ELSE { EXIT 2 }", "2")]
    #[case::not_found_is_negative("if (Get-Process App) { exit 0 } else { exit -1 }", "-1")]
    fn uses_exit_code_for_no_running_processes(#[case] script: &str, #[case] expected: &str) {
        let command = format!(r#"powershell.exe -C "{script}""#);

        assert_eq!(call("Exec", &[&command]), [expected]);
    }

    #[rstest]
    #[case::service("sc create AppService binPath= query.exe")]
    #[case::registry(r"reg add HKLM\Software\App /v query")]
    #[case::find("find.exe /C setup.log")]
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
