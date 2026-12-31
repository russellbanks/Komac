mod call;
mod kernel32;
mod parsed_call;

use call::Call;
pub use kernel32::Kernel32;
use parsed_call::ParsedCall;

use crate::analysis::installers::nsis::{state::NsisState, strings::NsisStr};

/// Simulates calling a function of the System plugin.
///
/// `Call` takes the Windows function to call from the stack, which is passed to the
/// [`MockCaller`]. `Int64Op` takes an operator and its operands, of which only `|` is simulated.
pub fn call(function: NsisStr, state: &mut NsisState) {
    if function == "Call" {
        if let Some(call) = state.stack.pop()
            && let Some(output) = state.mock_caller.call(&call.to_string_lossy())
        {
            state.stack.push(state.encode(output).into());
        }
    } else if function == "Int64Op"
        && let [.., second, operator, first] = &*state.stack
        && operator.as_nsis_str() == "|"
    {
        let [first, second] =
            [first, second].map(|operand| operand.as_nsis_str().parse_int(10).unwrap_or_default());
        state.stack.truncate(state.stack.len() - 3);
        state
            .stack
            .push(state.encode(&(first | second).to_string()).into());
    }
}

#[derive(Clone, Debug)]
pub struct MockCaller {
    kernel32: Kernel32,
}

impl MockCaller {
    /// Creates a new mock caller.
    #[inline]
    pub fn new() -> Self {
        Self {
            kernel32: Kernel32::new(),
        }
    }

    /// Returns the mock [`Kernel32`].
    #[inline]
    pub const fn kernel32(&self) -> &Kernel32 {
        &self.kernel32
    }

    /// Mocks a Windows system call.
    ///
    /// Returns the output that the call pushes to the stack. This is `None` if it doesn't have any,
    /// or if the call was not in the expected format or is unimplemented.
    pub fn call(&mut self, call: &str) -> Option<&'static str> {
        let parsed_call = ParsedCall::parse(call)?;

        if parsed_call.module().eq_ignore_ascii_case(Kernel32::NAME) {
            return self.kernel32.call(&parsed_call);
        }

        None
    }
}

#[cfg(test)]
mod tests {
    use indexmap::indexmap;
    use rstest::rstest;

    use crate::analysis::installers::nsis::{
        header::{Compression, Header},
        state::NsisState,
        test_installer::TestInstaller,
    };

    #[rstest]
    #[case::output_last(r#"Kernel32::SetEnvironmentVariable(t, t)i ("foo", "bar").r0"#)]
    #[case::output_first(r#"Kernel32::SetEnvironmentVariable(t, t)i.r0 ("foo", "bar")"#)]
    fn calls_mocked_function_from_the_stack(#[case] call: &str) {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.push("unrelated");
        installer.push(call);
        installer.call_plugin("System.dll", "Call");

        let data = installer.header();
        let header = Header::read_from(&data, false).unwrap();
        let mut state = NsisState::new(&data, &header, None).unwrap();
        state.execute_code_segment(0).unwrap();

        assert_eq!(
            state.mock_caller.kernel32().environment_variables(),
            &indexmap! { String::from("foo") => String::from("bar") }
        );
        assert_eq!(state.stack.len(), 1);
    }

    /// `${If} ${RunningX64}` pops the result of the check, but there can be something else on the
    /// stack, such as an exit code from nsExec that wasn't popped.
    ///
    /// - <https://github.com/NSIS-Dev/nsis/blob/v251/Include/x64.nsh#L28>
    /// - <https://github.com/NSIS-Dev/nsis/blob/v303/Include/x64.nsh#L31>
    /// - <https://github.com/NSIS-Dev/nsis/blob/v311/Include/x64.nsh#L52>
    #[rstest]
    #[case::v2(&["GetCurrentProcess()i.s", "IsWow64Process(is,*i.s)"], false)]
    #[case::v3(&["GetCurrentProcess()p.s", "IsWow64Process(ps,*i0s)"], false)]
    #[case::v3_04(&["GetCurrentProcess()p.s", "IsWow64Process2(ps,*i0s,*i)", "IsWow64Process(p-1,*i0s)"], true)]
    fn windows_is_64_bit(#[case] calls: &[&str], #[case] combines_results: bool) {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.push("0");
        for (index, call) in calls.iter().enumerate() {
            if combines_results && index == calls.len() - 1 {
                installer.push("|");
            }
            installer.push(&format!("kernel32::{call}"));
            installer.call_plugin("System.dll", "Call");
        }
        if combines_results {
            installer.call_plugin("System.dll", "Int64Op");
        }
        installer.pop_to_0();

        let data = installer.header();
        let header = Header::read_from(&data, false).unwrap();
        let mut state = NsisState::new(&data, &header, None).unwrap();
        state.execute_code_segment(0).unwrap();

        assert!(state.variables.get(&0).unwrap().parse_int(10).unwrap() > 0);
        assert!(
            state
                .stack
                .iter()
                .map(|value| value.to_string_lossy())
                .eq(["0"])
        );
    }

    /// `${If} ${IsNativeAMD64}` pops the architecture of Windows.
    ///
    /// <https://github.com/NSIS-Dev/nsis/blob/v311/Include/x64.nsh#L78>
    #[test]
    fn windows_is_x64() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.push("unrelated");
        for call in ["GetCurrentProcess()p.s", "IsWow64Process2(ps,*i,*i0s)"] {
            installer.push(&format!("kernel32::{call}"));
            installer.call_plugin("System.dll", "Call");
        }

        let data = installer.header();
        let header = Header::read_from(&data, false).unwrap();
        let mut state = NsisState::new(&data, &header, None).unwrap();
        state.execute_code_segment(0).unwrap();

        // `IMAGE_FILE_MACHINE_AMD64`
        assert_eq!(
            state
                .stack
                .iter()
                .map(|value| value.to_string_lossy())
                .collect::<Vec<_>>(),
            ["unrelated", "34404"]
        );
    }
}
