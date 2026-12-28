use super::super::state::NsisState;
use crate::traits::AsciiExt;

/// The file name of the nsExec plugin.
pub const NS_EXEC_DLL: &str = "nsExec.dll";

/// Simulates the effect that calling a function of the nsExec plugin has on the stack.
///
/// The command that nsExec was called with is replaced with its exit code. For `ExecToStack`, the
/// output of the command is below the exit code.
///
/// The command isn't run, so it is assumed to have succeeded without any output.
///
/// <https://github.com/NSIS-Dev/nsis/blob/v311/Contrib/nsExec/nsexec.c>
pub fn call(function: &str, state: &mut NsisState) {
    let is_exec_to_stack = match function {
        "Exec" | "ExecToLog" => false,
        "ExecToStack" => true,
        _ => return,
    };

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

    let exit_code = if is_process_search(&command) {
        "1"
    } else {
        "0"
    };
    state.stack.push(state.encode(exit_code).into());
}

/// Returns `true` if the argument is an option rather than the command to run.
fn is_option(argument: &str) -> bool {
    argument.starts_with("/TIMEOUT=")
        || argument.eq_ignore_ascii_case("/OEM")
        || argument.eq_ignore_ascii_case("/MBCS")
}

/// Returns `true` if the command searches for a running process.
///
/// Installers use this to check whether the app is already running, where an exit code of `0` means
/// that it is. electron-builder installers quit in that case, before anything has been installed.
///
/// <https://github.com/electron-userland/electron-builder/blob/v26.0.0/packages/app-builder-lib/templates/nsis/include/allowOnlyOneInstallerInstance.nsh>
fn is_process_search(command: &str) -> bool {
    ["tasklist", "Get-Process", "Win32_Process"]
        .iter()
        .any(|search| command.contains_ignore_ascii_case(search))
        && !command.contains_ignore_ascii_case("Stop-Process")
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

    #[test]
    fn only_removes_its_own_arguments() {
        assert_eq!(
            call(
                "Exec",
                &["/TIMEOUT=5000", "/oem", "/MBCS", "setup.exe", "unrelated"]
            ),
            ["unrelated", "0"]
        );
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

    #[rstest]
    #[case::taskkill("taskkill.exe /F /IM App.exe")]
    #[case::stop_process(r#"powershell.exe -C "Get-Process App | Stop-Process""#)]
    fn stopping_processes_succeeds(#[case] command: &str) {
        assert_eq!(call("Exec", &[command]), ["0"]);
    }
}
