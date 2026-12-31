use winget_types::{
    LanguageTag, PackageIdentifier, PackageVersion,
    installer::{
        Channel, Command, FileExtension, InstallMode, InstallerReturnCode, PortableCommandAlias,
        Protocol, UpgradeBehavior, switches::CustomSwitch,
    },
    locale::{
        Author, Copyright, Description, InstallationNotes, License, Moniker, PackageName,
        Publisher, ShortDescription, Tag,
    },
};

use crate::i18n::fl;

pub trait Name {
    /// Returns the translated name of this manifest field
    fn name() -> String;
}

macro_rules! impl_names {
    ($( $name:ty => $message_id:literal ),*$(,)?) => {
        $(
            impl Name for $name {
                fn name() -> String {
                    fl!($message_id)
                }
            }
        )*
    };
}

impl_names!(
    Author => "field-author",
    Channel => "field-channel",
    Command => "field-command",
    Copyright => "field-copyright",
    CustomSwitch => "field-custom-switch",
    Description => "field-description",
    FileExtension => "field-file-extension",
    InstallationNotes => "field-installation-notes",
    InstallerReturnCode => "field-installer-return-code",
    InstallMode => "field-install-modes",
    LanguageTag => "field-language-tag",
    License => "field-license",
    Moniker => "field-moniker",
    PackageIdentifier => "field-package-identifier",
    PackageName => "field-package-name",
    PackageVersion => "field-package-version",
    PortableCommandAlias => "field-portable-command-alias",
    Protocol => "field-protocol",
    Publisher => "field-publisher",
    ShortDescription => "field-short-description",
    Tag => "field-tag",
    UpgradeBehavior => "field-upgrade-behavior",
);
