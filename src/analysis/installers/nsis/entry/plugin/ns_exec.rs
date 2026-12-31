use std::collections::BTreeSet;

use indexmap::IndexSet;

use crate::analysis::installers::nsis::{state::NsisState, strings::NsisStr};

/// Simulates the effect that calling a function of the nsExec plugin has on the stack.
///
/// The command that nsExec was called with is replaced with its exit code. For `ExecToStack`, the
/// output of the command is below the exit code.
///
/// The command isn't run, so it is assumed to not have any output. Its exit code is `0`, unless it is
/// one of the [`Commands`] that are assumed to fail.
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

    let exit_code = state.commands.run(command);
    state.stack.push(state.encode(exit_code).into());
}

/// The commands that a script runs, which aren't actually run.
#[derive(Default)]
pub struct Commands {
    /// The commands that are assumed to fail.
    failing: BTreeSet<String>,
    /// The commands that were run.
    run: IndexSet<String>,
}

impl Commands {
    /// Creates a new set of commands where all commands other than those in `failing` succeed.
    #[inline]
    pub fn with_failing(failing: BTreeSet<String>) -> Self {
        Self {
            failing,
            run: IndexSet::new(),
        }
    }

    /// Returns the exit code of the command.
    fn run(&mut self, command: String) -> &'static str {
        let exit_code = if self.failing.contains(&command) {
            "1"
        } else {
            "0"
        };
        self.run.insert(command);
        exit_code
    }

    /// Returns `true` if no commands were run.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.run.is_empty()
    }

    /// Returns each set of failing commands that also includes one of the commands that succeeded.
    ///
    /// This starts with the last command, as it is the most likely to have stopped the installer.
    pub fn retries(&self) -> impl Iterator<Item = BTreeSet<String>> {
        self.run
            .iter()
            .rev()
            .filter(|&command| !self.failing.contains(command))
            .map(|command| {
                let mut failing = self.failing.clone();
                failing.insert(command.clone());
                failing
            })
    }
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

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rstest::rstest;

    use super::Commands;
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

    #[test]
    fn retries_have_one_more_failing_command() {
        let mut commands = Commands::with_failing(BTreeSet::from([String::from("first")]));

        assert_eq!(commands.run(String::from("first")), "1");
        assert_eq!(commands.run(String::from("second")), "0");
        assert_eq!(commands.run(String::from("third")), "0");

        assert!(commands.retries().eq([
            BTreeSet::from([String::from("first"), String::from("third")]),
            BTreeSet::from([String::from("first"), String::from("second")]),
        ]));
    }
}
