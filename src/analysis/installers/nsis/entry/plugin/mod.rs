mod ns_exec;
mod system;

pub use ns_exec::Commands;
pub use system::MockCaller;

use crate::analysis::installers::nsis::{state::NsisState, strings::NsisStr};

/// Simulates calling a function of a plugin, as plugins themselves can't be run.
///
/// Calls to plugins that aren't simulated do nothing.
pub fn call(dll: NsisStr, function: NsisStr, state: &mut NsisState) {
    if dll.ends_with("System.dll") {
        system::call(function, state);
    } else if dll.ends_with("nsExec.dll") {
        ns_exec::call(function, state);
    }
}
