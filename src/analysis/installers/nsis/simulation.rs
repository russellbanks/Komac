use std::collections::BTreeSet;

use indexmap::IndexSet;
use tracing::debug;

use super::{
    NsisError,
    entry::{Entry, EntryError, plugin::Commands},
    header::Header,
    state::NsisState,
};

/// The maximum number of times that a script is simulated again with different exit codes.
const MAX_RETRIES: usize = 32;

/// The result of simulating an installer's script.
pub struct Simulation<'data> {
    pub state: NsisState<'data>,
    /// The errors that stopped a callback or section.
    pub errors: Vec<EntryError>,
}

impl<'data> Simulation<'data> {
    /// Simulates an installer's script.
    ///
    /// Commands that the script runs aren't actually run, so their exit codes aren't known. They
    /// are all assumed to succeed at first, but this can cause the installer to stop early. For
    /// example, a command that searches for a running process succeeds if the app is already
    /// running.
    ///
    /// If the installer stops early, its script is simulated again with a different command failing
    /// each time, and then with several of them failing.
    pub fn new(
        data: &'data [u8],
        header: &Header,
        manifest: Option<&str>,
    ) -> Result<Self, NsisError> {
        let mut best = Self::run(data, header, manifest, Commands::default())?;
        let mut retries = IndexSet::<BTreeSet<String>>::new();
        retries.extend(best.state.commands.retries().take(MAX_RETRIES));

        let mut index = 0;
        while !best.is_complete()
            && let Some(failing) = retries.get_index(index)
        {
            debug!(?failing, "Simulating again with failing commands");
            let commands = Commands::with_failing(failing.clone());
            let simulation = Self::run(data, header, manifest, commands)?;

            retries.extend(simulation.state.commands.retries().take(MAX_RETRIES));
            retries.truncate(MAX_RETRIES);
            index += 1;

            if simulation.progress() > best.progress() {
                best = simulation;
            }
        }

        Ok(best)
    }

    fn run(
        data: &'data [u8],
        header: &Header,
        manifest: Option<&str>,
        commands: Commands,
    ) -> Result<Self, NsisError> {
        let mut state = NsisState::new(data, header, manifest)?;
        state.commands = commands;
        let mut errors = Vec::new();

        // https://nsis.sourceforge.io/Reference/.onInit
        if header.code_on_init() != -1 {
            debug!("Simulating code execution for .onInit callback");
            errors.extend(state.execute_code_segment(header.code_on_init()).err());
        }

        for (index, section) in header.blocks().sections(data).enumerate() {
            debug!(
                r#"Simulating code execution for section {index} "{}""#,
                state.get_string(section.name_offset())
            );
            match state.execute_code_segment(section.code_offset()) {
                Ok(Entry::Quit) => break,
                Err(error) => errors.push(error),
                _ => {}
            }
        }

        // https://nsis.sourceforge.io/Reference/.onInstSuccess
        if header.code_on_inst_success() != -1 {
            debug!("Simulating code execution for .onInstSuccess callback");
            errors.extend(
                state
                    .execute_code_segment(header.code_on_inst_success())
                    .err()
                    .filter(|error| !error.is_abort()),
            );
        }

        Ok(Self { state, errors })
    }

    /// Returns whether the installer registered the app, and whether it did so without any errors.
    fn progress(&self) -> (bool, bool) {
        (
            self.state.registry.display_name().is_some(),
            self.errors.is_empty(),
        )
    }

    /// Returns `true` if the installer registered the app without any errors.
    fn is_complete(&self) -> bool {
        self.progress() == (true, true)
    }
}

#[cfg(test)]
mod tests {
    use std::collections::BTreeSet;

    use rstest::rstest;

    use super::{MAX_RETRIES, Simulation};
    use crate::analysis::installers::nsis::{
        entry::EntryError,
        header::{Compression, Header},
        test_installer::TestInstaller,
    };

    fn simulate<T>(installer: &TestInstaller, check: impl FnOnce(&Simulation) -> T) -> T {
        let data = installer.header();
        let header = Header::read_from(&data, false).unwrap();
        check(&Simulation::new(&data, &header, None).unwrap())
    }

    /// Runs a command and aborts if it doesn't have the exit code.
    fn check_command(installer: &mut TestInstaller, command: &str, exit_code: &str) {
        installer.push(command);
        installer.call_plugin("nsExec.dll", "Exec");
        installer.pop_to_0();
        installer.abort_unless_0_equals(exit_code);
    }

    /// Errors from simulations with the wrong exit codes would otherwise be shown to the user.
    #[rstest]
    #[case::succeeds("0")]
    #[case::fails("1")]
    fn only_has_errors_from_best_simulation(#[case] exit_code: &str) {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        check_command(&mut installer, "setup.exe", exit_code);
        installer.write_registry_string("DisplayName", TestInstaller::APP_NAME);

        assert_eq!(simulate(&installer, |best| best.errors.clone()), []);
    }

    #[test]
    fn continues_after_registering_app() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.write_registry_string("DisplayName", TestInstaller::APP_NAME);
        check_command(&mut installer, "setup.exe", "1");
        installer.write_registry_string("Publisher", "Test");

        assert!(simulate(&installer, |best| {
            best.state.registry.get_value_by_name("Publisher").is_some()
        }));
    }

    /// Only the commands that have to fail should, as others can change what is installed.
    #[test]
    fn fewest_commands_fail() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        for command in ["first.exe", "second.exe"] {
            installer.push(command);
            installer.call_plugin("nsExec.dll", "Exec");
        }
        installer.pop_to_0();
        installer.pop_to_0();
        installer.abort_unless_0_equals("1");
        installer.write_registry_string("DisplayName", TestInstaller::APP_NAME);

        simulate(&installer, |best| {
            assert!(best.is_complete());
            // The second command succeeded, so it is the only one that could also fail
            assert!(best.state.commands.retries().eq([BTreeSet::from([
                String::from("first.exe"),
                String::from("second.exe"),
            ])]));
        });
    }

    #[test]
    fn uses_first_simulation_if_none_register_app() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        for index in 0..MAX_RETRIES * 2 {
            installer.push(&format!("{index}.exe"));
            installer.call_plugin("nsExec.dll", "Exec");
        }
        installer.pop_to_0();
        installer.abort_unless_0_equals("unknown");

        simulate(&installer, |best| {
            assert!(best.errors.iter().all(EntryError::is_abort));
            assert_eq!(best.errors.len(), 1);
            assert!(
                best.state
                    .stack
                    .iter()
                    .all(|code| code.to_string_lossy() == "0")
            );
        });
    }
}
