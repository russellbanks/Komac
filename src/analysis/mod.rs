mod analyzer;
pub mod extensions;
pub mod installers;
mod r#trait;

pub use analyzer::Analyzer;
pub use r#trait::{Installers, placeholder_installer};
