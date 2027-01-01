use std::io::{Read, Seek};

use color_eyre::Result;
use inno::{Inno, InnoInner, error::InnoError};
use winget_types::installer::{Architecture, Installer, InstallerType};

use super::{super::Installers, AdvancedInstaller, Burn, Nsis, Squirrel};
use crate::{
    analysis::installers::{
        advanced::AdvancedInstallerError,
        burn::BurnError,
        nsis::NsisError,
        pe::{PE, VSVersionInfo},
        squirrel::SquirrelError,
    },
    traits::{AsciiExt, IntoWingetArchitecture},
};

const ORIGINAL_FILENAME: &str = "OriginalFilename";
const FILE_DESCRIPTION: &str = "FileDescription";
const BASIC_INSTALLER_KEYWORDS: [&str; 4] = ["installer", "setup", "7zs.sfx", "7zsd.sfx"];

pub struct Exe {
    r#type: ExeType,
    pub legal_copyright: Option<String>,
    pub product_name: Option<String>,
    pub company_name: Option<String>,
}

pub enum ExeType {
    AdvancedInstaller(AdvancedInstaller),
    Burn(Box<Burn>),
    Inno(Box<InnoInner>),
    Nsis(Nsis),
    Squirrel(Squirrel),
    Generic(Box<Installer>),
}

impl Exe {
    pub fn new<R: Read + Seek>(mut reader: R) -> Result<Self> {
        let pe = PE::read_from(&mut reader)?;

        let vs_version_info_bytes = pe.vs_version_info(&mut reader).ok();
        let vs_version_info = vs_version_info_bytes
            .as_deref()
            .and_then(|version_info_bytes| VSVersionInfo::read_from(version_info_bytes).ok());
        let mut string_table = vs_version_info.as_ref().map(VSVersionInfo::string_table);
        let legal_copyright = string_table
            .as_mut()
            .and_then(|table| table.swap_remove("LegalCopyright"))
            .map(str::to_owned);
        let product_name = string_table
            .as_mut()
            .and_then(|table| table.swap_remove("ProductName"))
            .map(str::to_owned);
        let company_name = string_table
            .as_mut()
            .and_then(|table| table.swap_remove("CompanyName"))
            .map(str::to_owned);

        match AdvancedInstaller::new(&mut reader) {
            Ok(advanced) => {
                return Ok(Self {
                    r#type: ExeType::AdvancedInstaller(advanced),
                    legal_copyright,
                    product_name,
                    company_name,
                });
            }
            Err(AdvancedInstallerError::NotAdvancedInstallerFile) => {}
            Err(error) => return Err(error.into()),
        }

        match Burn::new(&mut reader, &pe) {
            Ok(burn) => {
                return Ok(Self {
                    r#type: ExeType::Burn(Box::new(burn)),
                    legal_copyright,
                    product_name,
                    company_name,
                });
            }
            Err(BurnError::NotBurnFile) => {}
            Err(error) => return Err(error.into()),
        }

        match Inno::new(&mut reader) {
            Ok(inno) => {
                return Ok(Self {
                    r#type: ExeType::Inno(Box::new(inno.inner)),
                    legal_copyright,
                    product_name,
                    company_name,
                });
            }
            Err(InnoError::NotInnoFile) => {}
            Err(error) => return Err(error.into()),
        }

        match Nsis::new(&mut reader, &pe) {
            Ok(nsis) => {
                return Ok(Self {
                    r#type: ExeType::Nsis(nsis),
                    legal_copyright,
                    product_name,
                    company_name,
                });
            }
            Err(NsisError::NotNsisFile) => {}
            Err(error) => return Err(error.into()),
        }

        match Squirrel::new(&mut reader, &pe) {
            Ok(squirrel) => {
                return Ok(Self {
                    r#type: ExeType::Squirrel(squirrel),
                    legal_copyright,
                    product_name,
                    company_name,
                });
            }
            Err(SquirrelError::NotSquirrelFile) => {}
            Err(error) => return Err(error.into()),
        }

        Ok(Self {
            r#type: ExeType::Generic(Box::new(Installer {
                architecture: pe.winget_architecture(),
                r#type: if string_table.is_some_and(|mut table| {
                    [ORIGINAL_FILENAME, FILE_DESCRIPTION]
                        .into_iter()
                        .filter_map(|key| table.swap_remove(key))
                        .any(|value| {
                            BASIC_INSTALLER_KEYWORDS
                                .iter()
                                .any(|keyword| value.contains_ignore_ascii_case(keyword))
                        })
                }) {
                    Some(InstallerType::Exe)
                } else {
                    Some(InstallerType::Portable)
                },
                ..Installer::default()
            })),
            legal_copyright,
            product_name,
            company_name,
        })
    }

    pub fn portable_pe_architecture(&self) -> Option<Architecture> {
        match &self.r#type {
            ExeType::Generic(installer)
                if installer.r#type == Some(InstallerType::Portable)
                    && installer.architecture.is_64_bit() =>
            {
                Some(installer.architecture)
            }
            _ => None,
        }
    }
}

impl Installers for Exe {
    fn installers(&self) -> Vec<Installer> {
        match &self.r#type {
            ExeType::AdvancedInstaller(advanced) => advanced.installers(),
            ExeType::Burn(burn) => burn.installers(),
            ExeType::Inno(inno) => inno.installers(),
            ExeType::Nsis(nsis) => nsis.installers(),
            ExeType::Squirrel(squirrel) => squirrel.installers(),
            ExeType::Generic(installer) => vec![*installer.clone()],
        }
    }
}
