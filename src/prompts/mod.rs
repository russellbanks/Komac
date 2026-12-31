use std::{fmt, process};

use inquire::{InquireError, MultiSelect, Select, error::InquireResult};
use winget_types::{
    enumset::{EnumSet, EnumSetType},
    installer::{InstallMode, UpgradeBehavior},
};

use crate::{i18n::fl, traits::Name};

pub mod list;
pub mod text;

/// A value that can be picked from a list of all the values of its type
pub trait Choice: Copy {
    /// Returns every value that can be picked
    fn all() -> impl IntoIterator<Item = Self>;

    /// Returns the translated label of this value
    fn label(self) -> String;
}

impl Choice for UpgradeBehavior {
    fn all() -> impl IntoIterator<Item = Self> {
        [Self::Install, Self::UninstallPrevious, Self::Deny]
    }

    fn label(self) -> String {
        match self {
            Self::Install => fl!("field-upgrade-behavior", "install"),
            Self::UninstallPrevious => fl!("field-upgrade-behavior", "uninstall-previous"),
            Self::Deny => fl!("field-upgrade-behavior", "deny"),
            _ => self.to_string(),
        }
    }
}

impl Choice for InstallMode {
    fn all() -> impl IntoIterator<Item = Self> {
        EnumSet::all()
    }

    fn label(self) -> String {
        match self {
            Self::Interactive => fl!("field-install-modes", "interactive"),
            Self::Silent => fl!("field-install-modes", "silent"),
            Self::SilentWithProgress => fl!("field-install-modes", "silent-with-progress"),
            _ => self.to_string(),
        }
    }
}

/// Displays a [`Choice`] with its label, as inquire shows an option with its [`Display`]
/// implementation.
///
/// [`Display`]: fmt::Display
struct Labelled<T>(T);

impl<T: Choice> fmt::Display for Labelled<T> {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0.label())
    }
}

pub fn radio_prompt<T>() -> InquireResult<T>
where
    T: Name + Choice,
{
    Select::new(
        &format!("{}:", T::name()),
        T::all().into_iter().map(Labelled).collect(),
    )
    .prompt()
    .map(|Labelled(item)| item)
    .map_err(handle_inquire_error)
}

pub fn check_prompt<T>() -> InquireResult<EnumSet<T>>
where
    T: Name + Choice + EnumSetType,
{
    MultiSelect::new(
        &format!("{}:", T::name()),
        T::all().into_iter().map(Labelled).collect(),
    )
    .prompt()
    .map(|items| items.into_iter().map(|Labelled(item)| item).collect())
    .map_err(handle_inquire_error)
}

/// Inquire captures Ctrl+C and returns an error. This will instead exit normally if the prompt is
/// interrupted.
pub fn handle_inquire_error(error: InquireError) -> InquireError {
    if matches!(
        error,
        InquireError::OperationCanceled | InquireError::OperationInterrupted
    ) {
        process::exit(0);
    }
    error
}
