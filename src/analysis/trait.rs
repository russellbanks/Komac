use std::sync::LazyLock;

use winget_types::{
    Sha256String,
    installer::{Architecture, Installer},
    url::HttpUrl,
};

pub trait Installers {
    fn installers(&self) -> Vec<Installer>;
}

/// Creates an [`Installer`] with a placeholder URL and hash, for an analyzer to add values to.
///
/// An analyzer only has the file's contents, so it doesn't know the URL that the file is downloaded
/// from. The real URL and hash are set once the file has been analyzed.
pub fn placeholder_installer(architecture: Architecture) -> Installer {
    static PLACEHOLDER_URL: LazyLock<HttpUrl> =
        LazyLock::new(|| "https://example.com".parse().unwrap());

    Installer::new(
        architecture,
        PLACEHOLDER_URL.clone(),
        Sha256String::from_bytes([0; 32]),
    )
}
