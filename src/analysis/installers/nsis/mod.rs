mod entry;
mod error;
mod file_system;
mod first_header;
mod header;
mod language;
mod registry;
mod section;
mod state;
mod strings;
#[cfg(test)]
mod test_installer;
mod variables;
mod version;

use std::{
    fs::File,
    io,
    io::{Read, Seek},
};

use camino::Utf8PathBuf;
use color_eyre::eyre::{OptionExt, Result};
pub use error::NsisError;
use itertools::Itertools;
use msi::LanguageId;
use registry::Registry;
use state::NsisState;
use strsim::levenshtein;
use tracing::{debug, error, warn};
use typed_path::{Utf8Component, Utf8WindowsPath, Utf8WindowsPathBuf};
use variables::Variables;
use winget_types::{
    LanguageTag,
    installer::{
        AppsAndFeaturesEntries, AppsAndFeaturesEntry, Architecture, InstallationMetadata,
        Installer, InstallerType, Scope,
    },
};

use super::{
    super::extensions::{APPX, APPX_BUNDLE, EXE, MSIX, MSIX_BUNDLE},
    msix_family::{Msix, bundle::MsixBundle},
    nsis::{
        entry::{Entry, EntryError},
        file_system::FsEntry,
        first_header::FirstHeader,
        header::{Decompressed, Files, Header},
    },
    pe::{PE, utils::machine_from_exe_reader},
    utils::{RELATIVE_PROGRAM_FILES_64, RELATIVE_TEMP_FOLDER},
};
use crate::{
    analysis::{Installers, installers::nsis::first_header::finder::FirstHeaderFinder},
    traits::{FromMachine, IntoWingetArchitecture},
};

const APP_32: &str = "app-32";
const APP_64: &str = "app-64";

pub struct Nsis {
    pub architecture: Architecture,
    pub is_portable: bool,
    pub registry: Registry,
    pub primary_language_id: u16,
    pub install_directory: Option<Utf8WindowsPathBuf>,
}

impl Nsis {
    pub fn new<R: Read + Seek>(mut reader: R, pe: &PE) -> Result<Self, NsisError> {
        let manifest = pe.manifest(&mut reader).ok();

        let finder = FirstHeaderFinder::find(&mut reader, pe)?;

        debug!(?finder);

        let Decompressed {
            data: decompressed_data,
            files,
        } = Header::decompress(&mut reader, finder.first_header())?;

        let architecture = pe.winget_architecture();

        let header = Header::read_from(&decompressed_data, architecture.is_64_bit())?;

        debug!(?header);

        let mut state = NsisState::new(&decompressed_data, &header, manifest.as_deref())?;

        // https://nsis.sourceforge.io/Reference/.onInit
        if header.code_on_init() != -1 {
            debug!("Simulating code execution for .onInit callback");
            if let Err(invalid_entry) = state.execute_code_segment(header.code_on_init()) {
                error!(%invalid_entry);
            }
        }

        for (index, section) in header.blocks().sections(&decompressed_data).enumerate() {
            debug!(
                r#"Simulating code execution for section {index} "{}""#,
                state.get_string(section.name_offset())
            );
            match state.execute_code_segment(section.code_offset()) {
                Ok(Entry::Quit) => break,
                Err(invalid_entry) => error!(%invalid_entry),
                _ => {}
            }
        }

        // https://nsis.sourceforge.io/Reference/.onInstSuccess
        if header.code_on_inst_success() != -1 {
            debug!("Simulating code execution for .onInstSuccess callback");
            match state.execute_code_segment(header.code_on_inst_success()) {
                Err(EntryError::Abort { .. }) | Ok(..) => {}
                Err(invalid_entry) => error!(%invalid_entry),
            }
        }

        let mut architecture =
            Option::from(architecture).filter(|&architecture| architecture != Architecture::X86);

        for entry in state.file_system.entries().map(FsEntry::name) {
            // If there is an app-64 entry, the app is x64.
            // If there is an app-32 entry or both entries are present, the app is x86.
            // (x86 apps can still install on x64 systems)
            if entry.contains(APP_64) && architecture.is_none() {
                architecture = Some(Architecture::X64);
            } else if entry.contains(APP_32) {
                architecture = Some(Architecture::X86);
            }
        }

        debug!(%state.registry, %state.file_system);

        architecture = architecture
            .or_else(|| {
                state
                    .variables
                    .install_dir()
                    .is_some_and(|dir| dir.as_str().contains(RELATIVE_PROGRAM_FILES_64))
                    .then_some(Architecture::X64)
            })
            .or_else(|| payload_architecture(&state, files));

        Ok(Self {
            architecture: architecture.unwrap_or(Architecture::X86),
            is_portable: state.is_portable(),
            registry: state.registry,
            install_directory: state.variables.install_dir(),
            primary_language_id: state.language_table.id(),
        })
    }

    pub fn display_name(&self) -> Option<&registry::Value> {
        const DISPLAY_NAME: &str = "DisplayName";

        self.registry.get_value_by_name(DISPLAY_NAME)
    }
}

/// Returns the architecture of the app that the installer extracts.
///
/// This is read from the executable, MSIX package or MSIX bundle whose name is the most similar to
/// the app's name. Several files are equally similar if the app is included for different
/// architectures, in which case this is the one that can be installed on the most systems.
fn payload_architecture<R: Read + Seek>(
    state: &NsisState,
    mut files: Files<R>,
) -> Option<Architecture> {
    let app_name = state.get_string(state.language_table.name_offset()?);
    let app_name = app_name.to_string_lossy();

    state
        .extractable_files()
        .filter_map(|(name, position)| {
            let name = name.to_string_lossy();
            let name = Utf8WindowsPath::new(&*name);
            let extension = name.extension()?;
            let is_extension = |other| extension.eq_ignore_ascii_case(other);
            let read_architecture = if is_extension(EXE) {
                exe_architecture
            } else if is_extension(MSIX) || is_extension(APPX) {
                msix_architecture
            } else if is_extension(MSIX_BUNDLE) || is_extension(APPX_BUNDLE) {
                msix_bundle_architecture
            } else {
                return None;
            };
            let distance = levenshtein(name.file_stem()?, &app_name);
            Some((distance, position, read_architecture))
        })
        .min_set_by_key(|&(distance, ..)| distance)
        .into_iter()
        .unique_by(|&(_, position, _)| position)
        .filter_map(|(_, position, read_architecture)| {
            read_architecture(&mut files, position)
                .inspect_err(|error| warn!("Failed to read the architecture of the app: {error}"))
                .ok()
        })
        // Architectures are ordered from x86, which can also be installed on x64 and ARM64 systems,
        // to neutral, which isn't specific to the app if there are others
        .min()
}

fn exe_architecture<R: Read + Seek>(files: &mut Files<R>, position: u64) -> Result<Architecture> {
    let machine = machine_from_exe_reader(files.read(position)?)?;
    Ok(Architecture::from_machine(machine))
}

fn msix_architecture<R: Read + Seek>(files: &mut Files<R>, position: u64) -> Result<Architecture> {
    Ok(Msix::new(extract_to_temp_file(files, position)?)?.architecture())
}

fn msix_bundle_architecture<R: Read + Seek>(
    files: &mut Files<R>,
    position: u64,
) -> Result<Architecture> {
    MsixBundle::new(extract_to_temp_file(files, position)?)?
        .msix_files
        .iter()
        .map(Msix::architecture)
        .min()
        .ok_or_eyre("The MSIX bundle does not contain an app")
}

/// Extracts a file so that it can be read as a ZIP file, which requires seeking. That isn't
/// possible while decompressing.
fn extract_to_temp_file<R: Read + Seek>(files: &mut Files<R>, position: u64) -> io::Result<File> {
    let mut file = tempfile::tempfile()?;
    io::copy(&mut files.read(position)?, &mut file)?;
    Ok(file)
}

impl Installers for Nsis {
    fn installers(&self) -> Vec<Installer> {
        let product_code = self.registry.product_code();
        let display_name = self.display_name();
        let publisher = self.registry.get_value_by_name("Publisher");
        let display_version = self.registry.get_value_by_name("DisplayVersion");

        let installer = Installer {
            locale: LanguageId::from_id(self.primary_language_id)
                .tag()
                .parse::<LanguageTag>()
                .ok(),
            architecture: self.architecture,
            r#type: if self.is_portable {
                Some(InstallerType::Portable)
            } else {
                Some(InstallerType::Nullsoft)
            },
            scope: self
                .install_directory
                .as_deref()
                .and_then(Scope::from_install_directory),
            product_code: product_code.map(str::to_owned),
            apps_and_features_entries: if display_name.is_some()
                || publisher.is_some()
                || display_version.is_some()
            {
                AppsAndFeaturesEntry::builder()
                    .maybe_display_name(display_name.cloned())
                    .maybe_publisher(publisher.cloned())
                    .maybe_display_version(display_version.cloned())
                    .maybe_product_code(product_code)
                    .build()
                    .into()
            } else {
                AppsAndFeaturesEntries::new()
            },
            installation_metadata: InstallationMetadata::new_install_location(
                self.install_directory
                    .as_deref()
                    .filter(|path| {
                        !path.components().next().is_none_or(|component| {
                            component
                                .as_str()
                                .eq_ignore_ascii_case(RELATIVE_TEMP_FOLDER)
                        })
                    })
                    .map(|path| Utf8PathBuf::from(path.as_str())),
            ),
            ..Installer::default()
        };

        vec![installer]
    }
}

#[cfg(test)]
mod tests {
    use std::io::Cursor;

    use rstest::rstest;
    use winget_types::installer::Architecture;

    use super::{
        Nsis,
        header::Compression,
        test_installer::{TestInstaller, msix, msix_bundle, pe},
    };
    use crate::analysis::installers::pe::{
        IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386,
        IMAGE_FILE_MACHINE_UNKNOWN, PE,
    };

    fn analyze(installer: &TestInstaller) -> Nsis {
        let mut reader = Cursor::new(installer.build());
        let pe = PE::read_from(&mut reader).unwrap();
        Nsis::new(reader, &pe).unwrap()
    }

    /// <https://github.com/russellbanks/Komac/issues/2037>
    #[test]
    fn continues_after_checking_ns_exec_exit_code() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.push(r#"powershell.exe -File "$PLUGINSDIR\install.ps1""#);
        installer.call_plugin("nsExec.dll", "ExecToStack");
        installer.pop_to_0();
        installer.abort_unless_0_equals("0");
        installer.write_registry_string("DisplayName", TestInstaller::APP_NAME);

        let nsis = analyze(&installer);

        assert_eq!(
            nsis.display_name().map(ToString::to_string).as_deref(),
            Some(TestInstaller::APP_NAME)
        );
    }

    #[rstest]
    #[case::zlib(Compression::Zlib, false)]
    #[case::zlib_solid(Compression::Zlib, true)]
    #[case::lzma(Compression::Lzma(false), false)]
    #[case::lzma_solid(Compression::Lzma(false), true)]
    #[case::uncompressed(Compression::None, false)]
    fn architecture_from_exe(#[case] compression: Compression, #[case] is_solid: bool) {
        for (machine, architecture) in [
            (IMAGE_FILE_MACHINE_AMD64, Architecture::X64),
            (IMAGE_FILE_MACHINE_ARM64, Architecture::Arm64),
            (IMAGE_FILE_MACHINE_I386, Architecture::X86),
        ] {
            let mut installer = TestInstaller::new(compression, is_solid);
            installer.extract_file("readme.txt", b"An unrelated file before the executable");
            installer.extract_file("Test App.exe", &pe(machine));

            assert_eq!(analyze(&installer).architecture, architecture);
        }
    }

    /// If the app is extracted for several architectures, it can be installed on x86 systems if one
    /// of them is x86.
    #[rstest]
    #[case::x64_then_x86([IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_I386], Architecture::X86)]
    #[case::x86_then_x64([IMAGE_FILE_MACHINE_I386, IMAGE_FILE_MACHINE_AMD64], Architecture::X86)]
    #[case::x64_then_arm64([IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64], Architecture::X64)]
    #[case::arm64_then_x64([IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_AMD64], Architecture::X64)]
    #[case::unknown_then_x64([IMAGE_FILE_MACHINE_UNKNOWN, IMAGE_FILE_MACHINE_AMD64], Architecture::X64)]
    fn architecture_from_exes_with_the_same_name(
        #[case] machines: [u16; 2],
        #[case] expected: Architecture,
        #[values(Compression::Zlib, Compression::Lzma(false))] compression: Compression,
        #[values(false, true)] is_solid: bool,
    ) {
        let mut installer = TestInstaller::new(compression, is_solid);
        for (directory, machine) in ["first", "second"].into_iter().zip(machines) {
            installer.extract_file(&format!(r"{directory}\Test App.exe"), &pe(machine));
        }

        assert_eq!(analyze(&installer).architecture, expected);
    }

    #[rstest]
    fn architecture_from_exes_in_different_branches(#[values(false, true)] is_solid: bool) {
        let mut installer = TestInstaller::new(Compression::Zlib, is_solid);
        installer.extract_file_if_running_x64(
            "Test App.exe",
            &pe(IMAGE_FILE_MACHINE_AMD64),
            &pe(IMAGE_FILE_MACHINE_I386),
        );

        assert_eq!(analyze(&installer).architecture, Architecture::X86);
    }

    #[rstest]
    #[case::exe("exe", &pe(IMAGE_FILE_MACHINE_AMD64), &pe(IMAGE_FILE_MACHINE_I386))]
    #[case::msix("msix", &msix("x64"), &msix("x86"))]
    fn architecture_from_files_named_by_architecture(
        #[case] extension: &str,
        #[case] x64: &[u8],
        #[case] x86: &[u8],
    ) {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.extract_file(&format!("TestApp_x64.{extension}"), x64);
        installer.extract_file(&format!("TestApp_x86.{extension}"), x86);

        assert_eq!(analyze(&installer).architecture, Architecture::X86);
    }

    #[rstest]
    #[case::exe("Test App.exe", &pe(IMAGE_FILE_MACHINE_AMD64))]
    #[case::msix("TestApp.msix", &msix("x64"))]
    fn helper_does_not_change_architecture(
        #[case] name: &str,
        #[case] app: &[u8],
        #[values(false, true)] is_solid: bool,
    ) {
        let mut installer = TestInstaller::new(Compression::Zlib, is_solid);
        installer.extract_file("vc_redist.x64.exe", &pe(IMAGE_FILE_MACHINE_I386));
        installer.extract_file(name, app);
        installer.extract_file("Uninstall.exe", &pe(IMAGE_FILE_MACHINE_I386));

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }

    /// Variables are often reused, so their final values can be unrelated to the file.
    #[test]
    fn architecture_from_exe_named_by_variable() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.push(TestInstaller::APP_NAME);
        installer.pop_to_0();
        installer.extract_exe_named_by_0(&pe(IMAGE_FILE_MACHINE_AMD64));
        installer.extract_file("Test Helper.exe", &pe(IMAGE_FILE_MACHINE_I386));
        installer.push("vc_redist");
        installer.pop_to_0();

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }

    #[test]
    fn helper_named_by_variable_does_not_change_architecture() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.push("vc_redist");
        installer.pop_to_0();
        installer.extract_exe_named_by_0(&pe(IMAGE_FILE_MACHINE_I386));
        installer.extract_file("TestApp.exe", &pe(IMAGE_FILE_MACHINE_AMD64));
        installer.push(TestInstaller::APP_NAME);
        installer.pop_to_0();

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }

    #[rstest]
    #[case::app_first([TestInstaller::APP_NAME, "vc_redist"])]
    #[case::app_last(["vc_redist", TestInstaller::APP_NAME])]
    fn architecture_from_exe_extracted_with_different_names(#[case] names: [&str; 2]) {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.extract_exe_for_each_name(names, &pe(IMAGE_FILE_MACHINE_AMD64));
        installer.extract_file("Test Helper.exe", &pe(IMAGE_FILE_MACHINE_I386));

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }

    #[test]
    fn architecture_from_deleted_msix() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.extract_file(r"Temp\TestApp.msix", &msix("x64"));
        installer.remove_directory("Temp");

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }

    /// 16-bit executables have an `NE` header, and MS-DOS executables don't have either.
    #[rstest]
    #[case::invalid_dos_signature(b"MZ", b"\0\0")]
    #[case::invalid_pe_signature(b"PE\0\0", b"NE\0\0")]
    fn invalid_exe_is_not_used_for_architecture(#[case] signature: &[u8], #[case] invalid: &[u8]) {
        let mut exe = pe(IMAGE_FILE_MACHINE_AMD64);
        let offset = memchr::memmem::find(&exe, signature).unwrap();
        exe[offset..offset + invalid.len()].copy_from_slice(invalid);
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.extract_file("Test App.exe", &exe);

        assert_eq!(analyze(&installer).architecture, Architecture::X86);
    }

    #[test]
    fn architecture_from_stored_exe_in_compressed_installer() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.extract_stored_file("Test App.exe", &pe(IMAGE_FILE_MACHINE_AMD64));

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }

    #[rstest]
    fn uninstaller_is_not_used_for_architecture(#[values(false, true)] is_solid: bool) {
        let mut installer = TestInstaller::new(Compression::Zlib, is_solid);
        installer.write_uninstaller("Uninstall.exe");

        assert_eq!(analyze(&installer).architecture, Architecture::X86);
    }

    #[rstest]
    #[case::default(TestInstaller::write_uninstaller)]
    #[case::finalized(TestInstaller::write_finalized_uninstaller)]
    fn architecture_from_msix_with_uninstaller(
        #[case] write_uninstaller: fn(&mut TestInstaller, &str),
        #[values(false, true)] is_solid: bool,
    ) {
        let mut installer = TestInstaller::new(Compression::Zlib, is_solid);
        installer.extract_file("TestApp.msix", &msix("x64"));
        write_uninstaller(&mut installer, "Uninstall.exe");

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }

    #[rstest]
    #[case::zlib(Compression::Zlib, false)]
    #[case::zlib_solid(Compression::Zlib, true)]
    #[case::lzma(Compression::Lzma(false), false)]
    #[case::lzma_solid(Compression::Lzma(false), true)]
    #[case::uncompressed(Compression::None, false)]
    fn architecture_from_msix(#[case] compression: Compression, #[case] is_solid: bool) {
        let mut installer = TestInstaller::new(compression, is_solid);
        installer.extract_file("Microsoft.VCLibs.appx", &msix("x86"));
        installer.extract_file("TestApp.msix", &msix("x64"));
        installer.extract_file("Microsoft.WindowsAppRuntime.msix", &msix("arm64"));

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }

    /// If the bundle contains the app for several architectures, it can be installed on x86 systems
    /// if one of them is x86.
    #[rstest]
    #[case::x64(&["x64"], Architecture::X64)]
    #[case::x64_and_arm64(&["arm64", "x64"], Architecture::X64)]
    #[case::x86_and_x64(&["x64", "x86"], Architecture::X86)]
    fn architecture_from_msix_bundle(
        #[case] architectures: &[&str],
        #[case] expected: Architecture,
        #[values("msixbundle", "appxbundle")] extension: &str,
    ) {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.extract_file("Microsoft.VCLibs.appx", &msix("arm64"));
        installer.extract_file(&format!("TestApp.{extension}"), &msix_bundle(architectures));

        assert_eq!(analyze(&installer).architecture, expected);
    }

    #[test]
    fn architecture_from_stored_msix_in_compressed_installer() {
        let mut installer = TestInstaller::new(Compression::Zlib, false);
        installer.extract_stored_file("TestApp.msix", &msix("x64"));
        installer.extract_file("readme.txt", &[0; 1 << 17]);

        assert_eq!(analyze(&installer).architecture, Architecture::X64);
    }
}
