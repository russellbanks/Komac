pub mod app_installer;
pub mod bundle;
mod utils;

use std::{
    collections::BTreeSet,
    io::{Read, Seek},
};

use color_eyre::eyre::Result;
use quick_xml::{Reader, XmlVersion, events::Event};
use winget_types::{
    Sha256String,
    installer::{
        AppsAndFeaturesEntry, Architecture, Capability, FileExtension, InstallationMetadata,
        Installer, InstallerType, MinimumOSVersion, PackageFamilyName, Platform,
        RestrictedCapability, UpgradeBehavior,
    },
};
use zip::ZipArchive;

use super::msix_family::utils::{get_install_location, hash_signature, read_manifest};
use crate::{
    analysis::{Installers, extensions::MSIX},
    traits::AsciiExt,
};

pub struct Msix {
    appx_manifest: String,
    pub signature_sha_256: Sha256String,
    pub manifest: Package,
}

const APPX_MANIFEST_XML: &str = "AppxManifest.xml";

const MSIX_MIN_VERSION: MinimumOSVersion = MinimumOSVersion::new(10, 0, 17763, 0);

impl Msix {
    pub fn new<R: Read + Seek>(reader: R) -> Result<Self> {
        let mut zip = ZipArchive::new(reader)?;

        let appx_manifest = read_manifest(&mut zip, APPX_MANIFEST_XML)?;

        let signature_sha_256 = hash_signature(&mut zip)?;

        let mut manifest = Package::default();

        let mut reader = Reader::from_str(&appx_manifest);
        let config = reader.config_mut();
        config.expand_empty_elements = true;
        config.trim_text(true);

        loop {
            match reader.read_event()? {
                Event::Start(event) => match event.local_name().into_inner() {
                    "Identity" => {
                        for attribute in event.attributes().flatten() {
                            match attribute.key.into_inner() {
                                "Name" => {
                                    manifest.identity.name = attribute
                                        .normalized_value(XmlVersion::Implicit1_0)?
                                        .into_owned();
                                }
                                "Version" => {
                                    manifest.identity.version = attribute
                                        .normalized_value(XmlVersion::Implicit1_0)?
                                        .into_owned();
                                }
                                "Publisher" => {
                                    manifest.identity.publisher = attribute
                                        .normalized_value(XmlVersion::Implicit1_0)?
                                        .into_owned();
                                }
                                "ProcessorArchitecture" => {
                                    manifest.identity.processor_architecture = attribute
                                        .normalized_value(XmlVersion::Implicit1_0)?
                                        .into_owned();
                                }
                                "ResourceId" => {
                                    manifest.identity.resource_id = attribute
                                        .normalized_value(XmlVersion::Implicit1_0)?
                                        .into_owned();
                                }
                                _ => {}
                            }
                        }
                    }
                    "DisplayName" if event.name().prefix().is_none() => {
                        manifest.properties.display_name = reader
                            .read_text(event.to_end().name())?
                            .xml10_content()
                            .into_owned();
                    }
                    "PublisherDisplayName" => {
                        manifest.properties.publisher_display_name = reader
                            .read_text(event.to_end().name())?
                            .xml10_content()
                            .into_owned();
                    }
                    "TargetDeviceFamily" => {
                        let mut name = None;
                        let mut min_version = None;
                        for attribute in event.attributes().flatten() {
                            if attribute.key.into_inner() == "Name"
                                && let Ok(platform) =
                                    attribute.normalized_value(XmlVersion::Implicit1_0)
                                && let Ok(platform) = platform.parse()
                            {
                                name = Some(platform);
                            } else if attribute.key.into_inner() == "MinVersion"
                                && let Ok(version) =
                                    attribute.normalized_value(XmlVersion::Implicit1_0)
                                && let Ok(version) = version.parse()
                            {
                                min_version = Some(version);
                            }
                        }
                        if let (Some(name), Some(min_version)) = (name, min_version) {
                            manifest
                                .dependencies
                                .target_device_family
                                .insert(TargetDeviceFamily { name, min_version });
                        }
                    }
                    "FileType" => {
                        if let Ok(extension) = FileExtension::new(
                            reader
                                .read_text(event.to_end().name())?
                                .xml10_content()
                                .trim_start_matches('.'),
                        ) {
                            manifest
                                .file_type_association
                                .supported_file_types
                                .insert(extension);
                        }
                    }
                    "Capability" => {
                        if let Some(capability) = event
                            .attributes()
                            .flatten()
                            .find(|attribute| attribute.key.into_inner() == "Name")
                            .map(|attribute| attribute.value)
                        {
                            if event
                                .name()
                                .prefix()
                                .is_some_and(|prefix| prefix.into_inner() == "rescap")
                            {
                                if let Ok(restricted_capability) =
                                    capability.parse::<RestrictedCapability>()
                                {
                                    manifest
                                        .capabilities
                                        .restricted
                                        .insert(restricted_capability);
                                }
                            } else if let Ok(capability) = capability.parse::<Capability>() {
                                manifest.capabilities.unrestricted.insert(capability);
                            }
                        }
                    }
                    _ => {}
                },
                Event::Eof => break,
                _ => {}
            }
        }

        // The architecture is only required if the package contains executable code
        // https://learn.microsoft.com/uwp/schemas/appxpackage/uapmanifestschema/element-identity
        if manifest.identity.processor_architecture.is_empty() {
            manifest.identity.processor_architecture = Architecture::Neutral.to_string();
        }

        Ok(Self {
            appx_manifest,
            signature_sha_256,
            manifest,
        })
    }
}

impl Msix {
    /// Returns the package's processor architecture.
    pub fn architecture(&self) -> Architecture {
        self.manifest
            .identity
            .processor_architecture
            .parse()
            .unwrap_or(Architecture::X86)
    }
}

impl Installers for Msix {
    fn installers(&self) -> Vec<Installer> {
        let is_appx = self
            .manifest
            .target_device_families()
            .all(|target_device_family| target_device_family.min_version < MSIX_MIN_VERSION)
            && !self.appx_manifest.contains_ignore_ascii_case(MSIX);

        vec![Installer {
            platform: self
                .manifest
                .target_device_families()
                .map(|target_device_family| target_device_family.name)
                .collect(),
            minimum_os_version: self
                .manifest
                .target_device_families()
                .find(|target_device_family| target_device_family.is_windows_desktop())
                .map(|target_device_family| target_device_family.min_version)
                .or_else(|| {
                    self.manifest
                        .target_device_families()
                        .map(|target_device_family| target_device_family.min_version)
                        .min()
                }),
            architecture: self.architecture(),
            r#type: if is_appx {
                Some(InstallerType::Appx)
            } else {
                Some(InstallerType::Msix)
            },
            signature_sha_256: Some(self.signature_sha_256.clone()),
            upgrade_behavior: Some(UpgradeBehavior::Install),
            file_extensions: self
                .manifest
                .file_type_association
                .supported_file_types
                .clone(),
            package_family_name: Some(self.manifest.package_family_name()),
            capabilities: self.manifest.capabilities.unrestricted.clone(),
            restricted_capabilities: self.manifest.capabilities.restricted.clone(),
            apps_and_features_entries: AppsAndFeaturesEntry::builder()
                .display_name(&self.manifest.properties.display_name)
                .publisher(&self.manifest.properties.publisher_display_name)
                .display_version(&self.manifest.identity.version)
                .build()
                .into(),
            installation_metadata: InstallationMetadata::new_install_location(
                get_install_location(
                    &self.manifest.identity.name,
                    &self.manifest.identity.publisher,
                    &self.manifest.identity.version,
                    &self.manifest.identity.processor_architecture,
                    &self.manifest.identity.resource_id,
                ),
            ),
            ..Installer::default()
        }]
    }
}

/// <https://learn.microsoft.com/uwp/schemas/appxpackage/uapmanifestschema/element-package>
#[derive(Clone, Default)]
pub struct Package {
    identity: Identity,
    properties: Properties,
    dependencies: Dependencies,
    capabilities: Capabilities,
    file_type_association: FileTypeAssociation,
}

impl Package {
    #[must_use]
    #[inline]
    pub fn package_family_name(&self) -> PackageFamilyName {
        PackageFamilyName::new(&self.identity.name, &self.identity.publisher)
    }

    /// Returns an iterator of [`TargetDeviceFamily`].
    #[inline]
    pub fn target_device_families(&self) -> impl Iterator<Item = &TargetDeviceFamily> {
        self.dependencies.target_device_family.iter()
    }
}

/// <https://learn.microsoft.com/uwp/schemas/appxpackage/uapmanifestschema/element-identity>
#[derive(Clone, Default)]
pub struct Identity {
    name: String,
    processor_architecture: String,
    publisher: String,
    version: String,
    resource_id: String,
}

/// <https://learn.microsoft.com/uwp/schemas/appxpackage/uapmanifestschema/element-properties>
#[derive(Clone, Default)]
pub struct Properties {
    display_name: String,
    publisher_display_name: String,
}

/// <https://learn.microsoft.com/uwp/schemas/appxpackage/uapmanifestschema/element-dependencies>
#[derive(Clone, Default)]
pub struct Dependencies {
    target_device_family: BTreeSet<TargetDeviceFamily>,
}

/// <https://learn.microsoft.com/uwp/schemas/appxpackage/uapmanifestschema/element-targetdevicefamily>
#[derive(Clone, Eq, Ord, PartialEq, PartialOrd)]
pub struct TargetDeviceFamily {
    name: Platform,
    min_version: MinimumOSVersion,
}

impl TargetDeviceFamily {
    /// Returns `true` if the target device family's name is `Windows.Desktop`.
    #[must_use]
    #[inline]
    pub const fn is_windows_desktop(&self) -> bool {
        self.name.contains(Platform::WINDOWS_DESKTOP)
    }
}

/// <https://learn.microsoft.com/uwp/schemas/appxpackage/uapmanifestschema/element-capabilities>
#[derive(Clone, Default)]
pub struct Capabilities {
    restricted: BTreeSet<RestrictedCapability>,
    unrestricted: BTreeSet<Capability>,
}

/// <https://learn.microsoft.com/uwp/schemas/appxpackage/uapmanifestschema/element-uap-filetypeassociation>
#[derive(Clone, Default)]
pub struct FileTypeAssociation {
    supported_file_types: BTreeSet<FileExtension>,
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use rstest::rstest;
    use winget_types::installer::{Architecture, InstallationMetadata};

    use super::{Msix, get_install_location};
    use crate::analysis::{
        Installers,
        installers::nsis::test_installer::{msix, msix_without_architecture},
    };

    #[rstest]
    #[case::x64(msix("x64"), Architecture::X64)]
    #[case::unspecified(msix_without_architecture(), Architecture::Neutral)]
    fn reads_architecture(#[case] msix: Vec<u8>, #[case] expected: Architecture) {
        let installer = Msix::new(Cursor::new(msix))
            .unwrap()
            .installers()
            .swap_remove(0);

        assert_eq!(installer.architecture, expected);
        assert_eq!(
            installer.installation_metadata,
            InstallationMetadata::new_install_location(get_install_location(
                "Test",
                "CN=Test",
                "1.0.0.0",
                expected.as_str(),
                ""
            ))
        );
    }
}
