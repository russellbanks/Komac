use std::{
    fmt::{Debug, Display},
    str::FromStr,
};

use inquire::{
    Confirm, CustomUserError, InquireError, Text, error::InquireResult, validator::Validation,
};
use winget_types::{
    LanguageTag, PackageIdentifier, PackageVersion,
    installer::{PortableCommandAlias, switches::CustomSwitch},
    locale::{
        Author, Copyright, Description, License, Moniker, PackageName, Publisher, ShortDescription,
    },
};

use crate::{i18n::fl, prompts::handle_inquire_error, traits::Name};

pub trait TextPrompt: Name {
    /// Returns the translated help message shown below the prompt
    fn help_message() -> Option<String> {
        None
    }

    /// Returns the translated placeholder shown in the prompt while it's empty
    fn placeholder() -> Option<String> {
        None
    }
}

impl TextPrompt for PackageIdentifier {
    fn help_message() -> Option<String> {
        Some(fl!("field-package-identifier", "help"))
    }

    fn placeholder() -> Option<String> {
        Some(fl!("field-package-identifier", "placeholder"))
    }
}

impl TextPrompt for PackageVersion {
    fn help_message() -> Option<String> {
        Some(fl!("field-package-version", "help"))
    }
}

impl TextPrompt for Moniker {
    fn help_message() -> Option<String> {
        Some(fl!("field-moniker", "help"))
    }
}

impl TextPrompt for Description {}

impl TextPrompt for ShortDescription {}

impl TextPrompt for LanguageTag {
    fn help_message() -> Option<String> {
        Some(fl!("field-language-tag", "help"))
    }
}

impl TextPrompt for Publisher {
    fn help_message() -> Option<String> {
        Some(fl!("field-publisher", "help"))
    }
}

impl TextPrompt for License {
    fn help_message() -> Option<String> {
        Some(fl!("field-license", "help"))
    }
}

impl TextPrompt for CustomSwitch {
    fn help_message() -> Option<String> {
        Some(fl!("field-custom-switch", "help"))
    }
}

impl TextPrompt for Copyright {
    fn help_message() -> Option<String> {
        Some(fl!("field-copyright", "help"))
    }
}

impl TextPrompt for Author {}

impl TextPrompt for PackageName {
    fn help_message() -> Option<String> {
        Some(fl!("field-package-name", "help"))
    }
}

impl TextPrompt for PortableCommandAlias {}

/// The text that a prompt shows for the manifest field it asks for
pub struct TextField {
    name: String,
    help_message: Option<String>,
    placeholder: Option<String>,
}

impl TextField {
    /// Creates a field from its translated name.
    ///
    /// This is for a field whose type doesn't implement [`TextPrompt`], as other fields have the
    /// same type.
    pub const fn new(name: String) -> Self {
        Self {
            name,
            help_message: None,
            placeholder: None,
        }
    }

    /// Sets the translated help message shown below the prompt
    pub fn with_help_message(self, help_message: String) -> Self {
        Self {
            help_message: Some(help_message),
            ..self
        }
    }

    fn of<T: TextPrompt>() -> Self {
        Self {
            name: T::name(),
            help_message: T::help_message(),
            placeholder: T::placeholder(),
        }
    }
}

pub fn optional_prompt<T, U>(parameter: Option<T>, default: Option<U>) -> InquireResult<Option<T>>
where
    T: FromStr + TextPrompt,
    <T as FromStr>::Err: Display + Debug + Sync + Send + 'static,
    U: AsRef<str>,
{
    optional_field_prompt(&TextField::of::<T>(), parameter, default)
}

pub fn optional_field_prompt<T, U>(
    field: &TextField,
    parameter: Option<T>,
    default: Option<U>,
) -> InquireResult<Option<T>>
where
    T: FromStr,
    <T as FromStr>::Err: Display + Debug + Sync + Send + 'static,
    U: AsRef<str>,
{
    if let Some(value) = parameter {
        Ok(Some(value))
    } else {
        let message = format!("{}:", field.name);
        let mut prompt = Text::new(&message).with_validator(|input: &str| {
            if input.is_empty() {
                Ok(Validation::Valid)
            } else {
                match input.parse::<T>() {
                    Ok(_) => Ok(Validation::Valid),
                    Err(error) => Ok(Validation::Invalid(error.into())),
                }
            }
        });
        if let Some(help_message) = &field.help_message {
            prompt = prompt.with_help_message(help_message);
        }
        if let Some(placeholder) = &field.placeholder {
            prompt = prompt.with_placeholder(placeholder);
        }
        let default = default.as_ref().map(U::as_ref);
        if let Some(default) = default {
            prompt = prompt.with_default(default);
        }
        let result = prompt.prompt().map_err(handle_inquire_error)?;
        if result.is_empty() {
            Ok(None)
        } else {
            Ok(Some(result.parse::<T>().map_err(|err| {
                InquireError::from(CustomUserError::from(err.to_string()))
            })?))
        }
    }
}

pub fn required_prompt<T, U>(parameter: Option<T>, default: Option<U>) -> InquireResult<T>
where
    T: FromStr + TextPrompt,
    <T as FromStr>::Err: ToString,
    U: AsRef<str>,
{
    required_field_prompt(&TextField::of::<T>(), parameter, default)
}

pub fn required_field_prompt<T, U>(
    field: &TextField,
    parameter: Option<T>,
    default: Option<U>,
) -> InquireResult<T>
where
    T: FromStr,
    <T as FromStr>::Err: ToString,
    U: AsRef<str>,
{
    if let Some(value) = parameter {
        Ok(value)
    } else {
        let mut prompt =
            Text::new(&field.name).with_validator(|input: &str| match input.parse::<T>() {
                Ok(_) => Ok(Validation::Valid),
                Err(error) => Ok(Validation::Invalid(error.into())),
            });
        if let Some(help_message) = &field.help_message {
            prompt = prompt.with_help_message(help_message);
        }
        if let Some(placeholder) = &field.placeholder {
            prompt = prompt.with_placeholder(placeholder);
        }
        let default = default.as_ref().map(U::as_ref);
        if let Some(default) = default {
            prompt = prompt.with_default(default);
        }
        prompt
            .prompt()
            .map_err(handle_inquire_error)?
            .parse::<T>()
            .map_err(|err| InquireError::from(CustomUserError::from(err.to_string())))
    }
}

pub fn confirm_prompt(message: &str) -> InquireResult<bool> {
    Confirm::new(message)
        .with_placeholder("y/n")
        .prompt()
        .map_err(handle_inquire_error)
}
