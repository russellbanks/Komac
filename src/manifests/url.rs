use std::{
    fmt,
    ops::{Deref, DerefMut},
    str::FromStr,
};

use url::ParseError;
use winget_types::{installer::Architecture, url::DecodedUrl};

use crate::i18n::fl;

#[derive(Clone, Debug, Eq, PartialEq, PartialOrd, Ord, Hash)]
pub struct Url {
    inner: DecodedUrl,
    override_architecture: Option<Architecture>,
}

impl Url {
    #[inline]
    pub const fn override_architecture(&self) -> Option<Architecture> {
        self.override_architecture
    }

    #[inline]
    pub const fn inner(&self) -> &DecodedUrl {
        &self.inner
    }

    #[inline]
    pub const fn inner_mut(&mut self) -> &mut DecodedUrl {
        &mut self.inner
    }

    #[inline]
    pub fn into_inner(self) -> DecodedUrl {
        self.inner
    }
}

impl Deref for Url {
    type Target = DecodedUrl;

    #[inline]
    fn deref(&self) -> &Self::Target {
        &self.inner
    }
}

impl DerefMut for Url {
    #[inline]
    fn deref_mut(&mut self) -> &mut Self::Target {
        &mut self.inner
    }
}

impl fmt::Display for Url {
    #[inline]
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        self.inner().fmt(f)
    }
}

impl FromStr for Url {
    type Err = ParseError;

    fn from_str(s: &str) -> Result<Self, Self::Err> {
        let (url, architecture) = s.rsplit_once('|').unwrap_or((s, ""));

        Ok(Self {
            inner: url.parse()?,
            override_architecture: architecture.parse().ok(),
        })
    }
}

/// Returns true when the value holds a second URL inside the first one.
fn has_second_url(value: &str) -> bool {
    value
        .find("://")
        .is_some_and(|scheme_end| value[scheme_end + 3..].contains("://"))
}

/// Parses one `--urls` value. A value that holds more than one URL is an error, as each installer
/// URL must be passed as its own argument.
pub fn parse_installer_url(value: &str) -> Result<Url, String> {
    let url = value
        .parse::<Url>()
        .map_err(|error: ParseError| error.to_string())?;

    if has_second_url(url.as_str()) {
        return Err(fl!("error-multiple-urls-in-one-argument"));
    }

    Ok(url)
}

impl From<DecodedUrl> for Url {
    fn from(url: DecodedUrl) -> Self {
        Self {
            inner: url,
            override_architecture: None,
        }
    }
}

impl From<url::Url> for Url {
    fn from(url: url::Url) -> Self {
        Self {
            inner: DecodedUrl::from_str(url.as_str()).unwrap(),
            override_architecture: None,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::parse_installer_url;

    #[rstest::rstest]
    #[case::google_chrome("https://dl.google.com/chrome/install/latest/chrome_installer.exe")]
    #[case::microsoft_winget(
        "https://github.com/microsoft/winget-cli/releases/download/v1.11.430/Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle"
    )]
    #[case::architecture_override(
        "https://github.com/microsoft/terminal/releases/download/v1.22.12111.0/Microsoft.WindowsTerminal_1.22.12111.0_8wekyb3d8bbwe.msixbundle|x64"
    )]
    fn accepts_one_url(#[case] value: &str) {
        assert!(parse_installer_url(value).is_ok(), "{value}");
    }

    #[rstest::rstest]
    #[case::comma_separated(
        "https://dl.google.com/chrome/install/latest/chrome_installer.exe,https://github.com/microsoft/winget-cli/releases/download/v1.11.430/Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle"
    )]
    #[case::space_separated(
        "https://dl.google.com/chrome/install/latest/chrome_installer.exe https://github.com/microsoft/winget-cli/releases/download/v1.11.430/Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle"
    )]
    fn rejects_two_urls_in_one_argument(#[case] value: &str) {
        let error = parse_installer_url(value).unwrap_err();
        assert!(error.contains("own argument"), "{error}");
    }
}
