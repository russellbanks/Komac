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
/// [`MockCaller`].
pub fn call(function: NsisStr, state: &mut NsisState) {
    if function == "Call"
        && let Some(call) = state.stack.pop()
    {
        state.mock_caller.call(&call.to_string_lossy());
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
    /// Returns `true` if logic was successfully executed for the mocked call, or `false` if the
    /// call was not in the expected format or is unimplemented.
    pub fn call(&mut self, call: &str) -> bool {
        let Some(parsed_call) = ParsedCall::parse(call) else {
            return false;
        };

        if parsed_call.module().eq_ignore_ascii_case(Kernel32::NAME) {
            return self.kernel32.call(&parsed_call);
        }

        false
    }
}

#[cfg(test)]
mod tests {
    use indexmap::indexmap;

    use crate::analysis::installers::nsis::{
        header::{Compression, Header},
        state::NsisState,
        test_installer::TestInstaller,
    };

    #[test]
    fn calls_mocked_function_from_the_stack() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.push("unrelated");
        installer.push(r#"Kernel32::SetEnvironmentVariable(t, t)i ("foo", "bar").r0"#);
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
}
