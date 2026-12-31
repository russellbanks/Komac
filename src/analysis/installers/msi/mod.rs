mod directory_table;
mod property_table;

use std::{
    io::{Error, ErrorKind, Read, Result, Seek},
    str::SplitAsciiWhitespace,
};

use msi::{LanguageId, Package, Select};
use property_table::PropertyTable;
use winget_types::{
    LanguageTag, PathBuf,
    icu_locale::langid,
    installer::{
        AppsAndFeaturesEntries, AppsAndFeaturesEntry, Architecture, InstallationMetadata,
        Installer, InstallerType, Scope, Switches,
    },
};

use crate::{
    analysis::{
        Installers, installers::msi::directory_table::DirectoryTable, placeholder_installer,
    },
    traits::AsciiExt,
};

const PROPERTY: &str = "Property";
const CONTROL: &str = "Control";

const ALL_USERS: &str = "ALLUSERS";
const INSTALL_DIR: &str = "INSTALLDIR";
const TARGET_DIR: &str = "TARGETDIR";

#[derive(Debug)]
pub struct Msi {
    pub architecture: Architecture,
    pub may_mutate_all_users: bool,
    pub property_table: PropertyTable,
    pub directory_table: DirectoryTable,
    pub creating_application: Option<String>,
    pub comments: Option<String>,
}

impl Msi {
    pub fn new<R: Read + Seek>(reader: R) -> Result<Self> {
        let mut msi = Package::open(reader)?;

        let architecture = match msi.summary_info().arch() {
            Some("x64" | "Intel64" | "AMD64") => Architecture::X64,
            Some("Intel") | None => Architecture::X86,
            Some("Arm64") => Architecture::Arm64,
            Some("Arm") => Architecture::Arm,
            Some(arch) => {
                return Err(Error::new(
                    ErrorKind::InvalidData,
                    format!(r#"Unknown MSI architecture: "{arch}""#),
                ));
            }
        };

        let property_table = PropertyTable::new(&mut msi)?;

        let may_mutate_all_users = msi
            .select_rows(Select::table(CONTROL).columns(&[PROPERTY]))
            .is_ok_and(|mut rows| rows.any(|row| row[0].as_str() == Some(ALL_USERS)));

        let directory_table = DirectoryTable::new(&mut msi, &property_table)?;
        let summary_info = msi.summary_info();

        Ok(Self {
            architecture,
            may_mutate_all_users,
            property_table,
            directory_table,
            creating_application: summary_info.creating_application().map(str::to_owned),
            comments: summary_info.comments().map(str::to_owned),
        })
    }

    #[inline]
    fn build_directory(&self, current_dir: &str, target_dir: &str) -> Option<PathBuf> {
        self.directory_table
            .build_directory(current_dir, target_dir)
    }

    pub fn find_scope(&self) -> Option<Scope> {
        // https://learn.microsoft.com/windows/win32/msi/allusers
        match self.property_table.get(ALL_USERS) {
            Some("1") => Some(Scope::Machine),
            Some("2") => None, // Installs depending on installation context and user privileges
            Some("") => Some(Scope::User), // An empty string specifies per-user context
            _ => {
                if self.may_mutate_all_users {
                    // ALLUSERS could be changed at runtime
                    None
                } else {
                    // No value or control specifies per-user context
                    self.find_install_directory()
                        .as_deref()
                        .and_then(Scope::from_install_directory)
                        .or(Some(Scope::User))
                }
            }
        }
    }

    pub fn find_install_directory(&self) -> Option<PathBuf> {
        self.build_directory(INSTALL_DIR, TARGET_DIR)
            .or_else(|| {
                // Check the value of the `WIXUI_INSTALLDIR` property
                self.wix_ui_install_dir()
                    .and_then(|install_dir| self.build_directory(install_dir, TARGET_DIR))
            })
            .or_else(|| {
                // Check for an `INSTALLLOCATION` directory entry
                const INSTALL_LOCATION: &str = "INSTALLLOCATION";

                self.build_directory(INSTALL_LOCATION, TARGET_DIR)
            })
            .or_else(|| {
                // Check for an `APPDIR` directory entry
                const APP_DIR: &str = "APPDIR";

                self.build_directory(APP_DIR, TARGET_DIR)
            })
            .or_else(|| {
                // Find a directory entry with `installdir` in its name
                self.directory_table
                    .keys()
                    .find(|name| name.contains_ignore_ascii_case(INSTALL_DIR))
                    .and_then(|install_dir| self.build_directory(install_dir, TARGET_DIR))
            })
            .or_else(|| {
                // Get the first directory with zero or multiple subdirectories
                const SKIP_DIRECTORIES: [&str; 2] = ["DesktopFolder", "ProgramMenuFolder"];

                let mut path = PathBuf::new();
                let mut current_dir = TARGET_DIR;
                loop {
                    let sub_directories = self
                        .directory_table
                        .iter()
                        .filter(|(directory, (directory_parent, _))| {
                            !SKIP_DIRECTORIES.contains(&directory.as_str())
                                && directory_parent.as_deref() == Some(current_dir)
                        })
                        .collect::<Vec<_>>();

                    if sub_directories.len() == 1 {
                        let (directory, (_directory_parent, default_dir)) = sub_directories[0];
                        current_dir = directory;
                        path.push(
                            directory_table::get_property_relative_path(current_dir)
                                .unwrap_or(default_dir),
                        );
                    } else {
                        break;
                    }
                }
                Option::from(path).filter(|path| !path.as_str().is_empty())
            })
            .map(|directory| directory.normalize())
    }

    /// Returns the actual `ProductVersion` for Google Chrome.
    ///
    /// Google Chrome translates its `ProductVersion` into a different one. The actual
    /// `DisplayVersion` is retrieved from the MSI Summary Info Comments.
    ///
    /// See <https://issues.chromium.org/issues/382215764#comment8>.
    fn get_actual_chrome_version(&self) -> Option<&str> {
        self.comments
            .as_deref()
            .map(str::split_ascii_whitespace)
            .as_mut()
            .and_then(SplitAsciiWhitespace::next)
            .filter(|version| version.split('.').all(|part| part.parse::<u16>().is_ok()))
    }

    fn product_code(&self) -> Option<&str> {
        const PRODUCT_CODE: &str = "ProductCode";

        self.property_table.get(PRODUCT_CODE)
    }

    fn upgrade_code(&self) -> Option<&str> {
        const UPGRADE_CODE: &str = "UpgradeCode";

        self.property_table.get(UPGRADE_CODE)
    }

    fn product_name(&self) -> Option<&str> {
        const PRODUCT_NAME: &str = "ProductName";

        self.property_table.get(PRODUCT_NAME)
    }

    fn product_version(&self) -> Option<&str> {
        const GOOGLE_CHROME: &str = "Google Chrome";
        const PRODUCT_VERSION: &str = "ProductVersion";

        if self.product_name() == Some(GOOGLE_CHROME) {
            self.get_actual_chrome_version()
        } else {
            self.property_table.get(PRODUCT_VERSION)
        }
    }

    fn manufacturer(&self) -> Option<&str> {
        const MANUFACTURER: &str = "Manufacturer";

        self.property_table.get(MANUFACTURER)
    }

    fn product_language(&self) -> Option<LanguageTag> {
        const PRODUCT_LANGUAGE: &str = "ProductLanguage";

        let product_language = self.property_table.get(PRODUCT_LANGUAGE)?;
        let language_code = product_language.parse::<u16>().ok()?;

        LanguageId::from_id(language_code)
            .tag()
            .parse::<LanguageTag>()
            .ok()
            .filter(|language_tag| language_tag != &langid!("und"))
    }

    fn wix_ui_install_dir(&self) -> Option<&str> {
        const WIX_UI_INSTALL_DIR: &str = "WIXUI_INSTALLDIR";

        self.property_table.get(WIX_UI_INSTALL_DIR)
    }

    fn install_location_switches(&self) -> Switches {
        self.wix_ui_install_dir()
            .and_then(|install_dir| {
                format!(r#"{install_dir}="<INSTALLPATH>""#)
                    .parse()
                    .map(|switch| Switches {
                        install_location: Some(switch),
                        ..Switches::default()
                    })
                    .ok()
            })
            .unwrap_or_default()
    }

    fn is_wix(&self) -> bool {
        const WIX: &str = "Wix";
        const WINDOWS_INSTALLER_XML: &str = "Windows Installer XML";

        // Check if the MSI has been created by WiX
        if self.creating_application.as_deref().is_some_and(|app| {
            app.contains_ignore_ascii_case(WIX)
                || app.contains_ignore_ascii_case(WINDOWS_INSTALLER_XML)
        }) {
            return true;
        }

        self.property_table.iter().any(|(property, value)| {
            property.contains_ignore_ascii_case(WIX) || value.contains_ignore_ascii_case(WIX)
        })
    }
}

impl Installers for Msi {
    fn installers(&self) -> Vec<Installer> {
        let product_code = self.product_code().and_then(|code| code.parse().ok());
        let product_name = self.product_name();
        let manufacturer = self.manufacturer();
        let product_version = self.product_version();
        let upgrade_code = self.upgrade_code();

        let installer = Installer {
            locale: self.product_language(),
            r#type: Some(if self.is_wix() {
                InstallerType::Wix
            } else {
                InstallerType::Msi
            }),
            scope: self.find_scope(),
            switches: self.install_location_switches(),
            product_code: product_code.clone(),
            apps_and_features_entries: if product_name.is_some()
                || manufacturer.is_some()
                || product_version.is_some()
                || upgrade_code.is_some()
            {
                [AppsAndFeaturesEntry {
                    display_name: product_name.and_then(|name| name.parse().ok()),
                    publisher: manufacturer.and_then(|publisher| publisher.parse().ok()),
                    display_version: product_version.and_then(|version| version.parse().ok()),
                    product_code,
                    upgrade_code: upgrade_code.and_then(|code| code.parse().ok()),
                    installer_type: None,
                }]
                .into()
            } else {
                AppsAndFeaturesEntries::new()
            },
            installation_metadata: InstallationMetadata::new_install_location(
                self.find_install_directory()
                    .and_then(|directory| directory.try_into().ok()),
            ),
            ..placeholder_installer(self.architecture)
        };

        vec![installer]
    }
}
