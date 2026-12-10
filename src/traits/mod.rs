mod ascii_ext;
pub mod name;
pub mod path;

use std::{mem, sync::LazyLock};

pub use ascii_ext::AsciiExt;
use html2text::render::{TaggedLine, TextDecorator};
pub use name::Name;
use regex::Regex;
use tracing::warn;
use winget_types::{
    Manifest, PackageVersion,
    installer::Architecture,
    locale::{DefaultLocaleManifest, LocaleManifest, ReleaseNotes},
    url::{PackageUrl, ReleaseNotesUrl},
};

use super::{
    analysis::installers::pe::{
        IMAGE_FILE_MACHINE_AM33, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM,
        IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_ARM64EC, IMAGE_FILE_MACHINE_ARM64X,
        IMAGE_FILE_MACHINE_ARMNT, IMAGE_FILE_MACHINE_I386, IMAGE_FILE_MACHINE_IA64,
        IMAGE_FILE_MACHINE_M32R, IMAGE_FILE_MACHINE_POWERPC, IMAGE_FILE_MACHINE_POWERPCFP,
        IMAGE_FILE_MACHINE_R4000, IMAGE_FILE_MACHINE_SH3, IMAGE_FILE_MACHINE_SH3DSP,
        IMAGE_FILE_MACHINE_SH4, IMAGE_FILE_MACHINE_SH5, IMAGE_FILE_MACHINE_THUMB,
        IMAGE_FILE_MACHINE_UNKNOWN,
    },
    github::{client::GitHubValues, graphql::types::Html},
};
use crate::analysis::installers::pe::PE;

pub trait FromMachine {
    fn from_machine(machine: u16) -> Self;
}

impl FromMachine for Architecture {
    fn from_machine(machine: u16) -> Self {
        match machine {
            IMAGE_FILE_MACHINE_AMD64
            | IMAGE_FILE_MACHINE_IA64
            | IMAGE_FILE_MACHINE_POWERPC
            | IMAGE_FILE_MACHINE_POWERPCFP
            | IMAGE_FILE_MACHINE_R4000
            | IMAGE_FILE_MACHINE_SH5 => Self::X64,
            IMAGE_FILE_MACHINE_AM33
            | IMAGE_FILE_MACHINE_I386
            | IMAGE_FILE_MACHINE_M32R
            | IMAGE_FILE_MACHINE_SH3
            | IMAGE_FILE_MACHINE_SH3DSP
            | IMAGE_FILE_MACHINE_SH4 => Self::X86,
            IMAGE_FILE_MACHINE_ARM64 | IMAGE_FILE_MACHINE_ARM64EC | IMAGE_FILE_MACHINE_ARM64X => {
                Self::Arm64
            }
            IMAGE_FILE_MACHINE_ARM | IMAGE_FILE_MACHINE_ARMNT | IMAGE_FILE_MACHINE_THUMB => {
                Self::Arm
            }
            IMAGE_FILE_MACHINE_UNKNOWN => Self::Neutral,
            _ => {
                // Unrecognised machine types (e.g. RISC-V, LoongArch, EFI byte code) come from
                // untrusted installer headers, so they must not abort analysis.
                warn!("Unrecognised PE machine type {machine:#06X}, treating it as neutral");
                Self::Neutral
            }
        }
    }
}

pub trait IntoWingetArchitecture {
    fn winget_architecture(&self) -> Architecture;
}

impl IntoWingetArchitecture for PE {
    fn winget_architecture(&self) -> Architecture {
        Architecture::from_machine(self.machine())
    }
}

struct GitHubHtmlDecorator;

impl TextDecorator for GitHubHtmlDecorator {
    type Annotation = ();

    fn decorate_link_start(&mut self, _url: &str) -> (String, Self::Annotation) {
        (String::new(), ())
    }

    fn decorate_link_end(&mut self) -> String {
        String::new()
    }

    fn decorate_em_start(&self) -> (String, Self::Annotation) {
        (String::new(), ())
    }

    fn decorate_em_end(&self) -> String {
        String::new()
    }

    fn decorate_strong_start(&self) -> (String, Self::Annotation) {
        (String::new(), ())
    }

    fn decorate_strong_end(&self) -> String {
        String::new()
    }

    fn decorate_strikeout_start(&self) -> (String, Self::Annotation) {
        (String::new(), ())
    }

    fn decorate_strikeout_end(&self) -> String {
        String::new()
    }

    fn decorate_code_start(&self) -> (String, Self::Annotation) {
        (String::new(), ())
    }

    fn decorate_code_end(&self) -> String {
        String::new()
    }

    fn decorate_preformat_first(&self) -> Self::Annotation {}

    fn decorate_preformat_cont(&self) -> Self::Annotation {}

    fn decorate_image(&mut self, _src: &str, title: &str) -> (String, Self::Annotation) {
        (title.to_string(), ())
    }

    fn header_prefix(&self, _level: usize) -> String {
        String::new()
    }

    fn quote_prefix(&self) -> String {
        String::from("> ")
    }

    fn unordered_item_prefix(&self) -> String {
        String::from("- ")
    }

    fn ordered_item_prefix(&self, i: i64) -> String {
        format!("{i}. ")
    }

    fn make_subblock_decorator(&self) -> Self {
        Self
    }

    fn finalise(&mut self, _links: Vec<String>) -> Vec<TaggedLine<()>> {
        Vec::new()
    }
}

pub trait FromHtml {
    fn from_html(html: &Html) -> Option<Self>
    where
        Self: Sized;
}

impl FromHtml for ReleaseNotes {
    fn from_html(html: &Html) -> Option<Self> {
        // Strings that have whitespace before newlines get escaped and treated as literal strings
        // in YAML so this regex identifies any amount of whitespace and duplicate newlines
        static NEWLINE_REGEX: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"\s+\n").unwrap());

        html2text::from_read_with_decorator(html.as_bytes(), usize::MAX, GitHubHtmlDecorator)
            .ok()
            .and_then(|text| Self::new(NEWLINE_REGEX.replace_all(&text, "\n")).ok())
    }
}

pub trait LocaleExt {
    fn update(
        &mut self,
        package_version: &PackageVersion,
        github_values: &mut Option<GitHubValues>,
        release_notes_url: Option<&ReleaseNotesUrl>,
        package_url: Option<&PackageUrl>,
    );
}

impl LocaleExt for LocaleManifest {
    fn update(
        &mut self,
        package_version: &PackageVersion,
        github_values: &mut Option<GitHubValues>,
        release_notes_url: Option<&ReleaseNotesUrl>,
        package_url: Option<&PackageUrl>,
    ) {
        self.package_version.clone_from(package_version);
        if let Some(package_url) = package_url {
            self.package_url = Some(package_url.clone());
        }
        self.release_notes_url = release_notes_url
            .or_else(|| github_values.as_ref()?.release_notes_url())
            .cloned();
        self.manifest_type = Self::TYPE;
        self.update_manifest_version();
    }
}

impl LocaleExt for DefaultLocaleManifest {
    fn update(
        &mut self,
        package_version: &PackageVersion,
        github_values: &mut Option<GitHubValues>,
        release_notes_url: Option<&ReleaseNotesUrl>,
        package_url: Option<&PackageUrl>,
    ) {
        self.package_version.clone_from(package_version);
        if let Some(package_url) = package_url {
            self.package_url = Some(package_url.clone());
        }
        if self.publisher_url.is_none() {
            self.publisher_url = github_values
                .as_mut()
                .map(|values| mem::take(&mut values.publisher_url));
        }
        if self.publisher_support_url.is_none() {
            self.publisher_support_url = github_values
                .as_mut()
                .and_then(|values| values.issues_url.take());
        }
        if self.package_url.is_none() {
            self.package_url = github_values
                .as_ref()
                .map(|values| values.package_url.clone());
        }
        if self.license_url.is_none() {
            self.license_url = github_values
                .as_mut()
                .and_then(|values| values.license_url.take());
        }
        if self.tags.is_empty() {
            self.tags = github_values
                .as_mut()
                .map(|values| mem::take(&mut values.topics))
                .unwrap_or_default();
        }
        self.release_notes_url = release_notes_url
            .or_else(|| github_values.as_ref()?.release_notes_url())
            .cloned();
        self.release_notes = github_values
            .as_mut()
            .and_then(|values| values.release_notes.take());
        self.manifest_type = Self::TYPE;
        self.update_manifest_version();
    }
}

#[cfg(test)]
mod tests {
    use std::str::FromStr;

    use rstest::rstest;
    use winget_types::{
        PackageVersion,
        installer::Architecture,
        locale::{DefaultLocaleManifest, LocaleManifest},
        url::PackageUrl,
    };

    use super::{
        FromMachine, IMAGE_FILE_MACHINE_AMD64, IMAGE_FILE_MACHINE_ARM64, IMAGE_FILE_MACHINE_I386,
        IMAGE_FILE_MACHINE_UNKNOWN, LocaleExt,
    };

    fn package_url(url: &str) -> PackageUrl {
        PackageUrl::from_str(url).unwrap()
    }

    fn default_locale() -> DefaultLocaleManifest {
        DefaultLocaleManifest {
            package_url: Some(package_url(OLD_URL)),
            ..DefaultLocaleManifest::default()
        }
    }

    fn locale() -> LocaleManifest {
        LocaleManifest {
            package_url: Some(package_url(OLD_URL)),
            ..LocaleManifest::default()
        }
    }

    const OLD_URL: &str = "https://danielmevit.github.io/eqho/";
    const NEW_URL: &str = "https://damt.xyz/";

    #[test]
    fn default_locale_replaces_package_url_when_one_is_given() {
        let mut manifest = default_locale();
        let version = PackageVersion::from_str("0.9.5").unwrap();

        manifest.update(&version, &mut None, None, Some(&package_url(NEW_URL)));

        assert_eq!(manifest.package_url, Some(package_url(NEW_URL)));
    }

    #[test]
    fn locale_replaces_package_url_when_one_is_given() {
        let mut manifest = locale();
        let version = PackageVersion::from_str("0.9.5").unwrap();

        manifest.update(&version, &mut None, None, Some(&package_url(NEW_URL)));

        assert_eq!(manifest.package_url, Some(package_url(NEW_URL)));
    }

    #[test]
    fn default_locale_keeps_package_url_when_none_is_given() {
        let mut manifest = default_locale();
        let version = PackageVersion::from_str("0.9.5").unwrap();

        manifest.update(&version, &mut None, None, None);

        assert_eq!(manifest.package_url, Some(package_url(OLD_URL)));
    }

    #[test]
    fn locale_keeps_package_url_when_none_is_given() {
        let mut manifest = locale();
        let version = PackageVersion::from_str("0.9.5").unwrap();

        manifest.update(&version, &mut None, None, None);

        assert_eq!(manifest.package_url, Some(package_url(OLD_URL)));
    }

    #[rstest]
    #[case(IMAGE_FILE_MACHINE_AMD64, Architecture::X64)]
    #[case(IMAGE_FILE_MACHINE_I386, Architecture::X86)]
    #[case(IMAGE_FILE_MACHINE_ARM64, Architecture::Arm64)]
    #[case(IMAGE_FILE_MACHINE_UNKNOWN, Architecture::Neutral)]
    #[case(0x5064, Architecture::Neutral)] // RISC-V 64
    #[case(0x6264, Architecture::Neutral)] // LoongArch 64
    #[case(u16::MAX, Architecture::Neutral)]
    fn from_machine(#[case] machine: u16, #[case] expected: Architecture) {
        assert_eq!(Architecture::from_machine(machine), expected);
    }
}
