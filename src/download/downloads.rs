use std::{
    collections::{BTreeSet, HashMap},
    io::{Read, Seek},
    mem,
    num::NonZeroUsize,
    thread,
};

use camino::Utf8PathBuf;
use color_eyre::Result;
use futures_util::{StreamExt, TryStreamExt, stream};
use tracing::debug;
use winget_types::{
    installer::{Architecture, NestedInstallerFiles},
    url::DecodedUrl,
};

use super::DownloadedFile;
use crate::{analysis::Analyzer, manifests::Url};

#[derive(Default)]
pub struct Downloads(Vec<DownloadedFile>);

impl Downloads {
    /// Creates a new [`Downloads`] from an iterator of [`DownloadedFile`].
    #[expect(unused)]
    pub fn new<I>(downloads: I) -> Self
    where
        I: IntoIterator<Item = DownloadedFile>,
    {
        Self(downloads.into_iter().collect())
    }

    pub async fn analyze<F>(
        &mut self,
        previous_portable_architecture: Option<Architecture>,
        previous_nested_files: F,
    ) -> Result<HashMap<DecodedUrl, Analyzer<'_, impl Read + Seek>>>
    where
        F: Fn(Option<Architecture>, &[Utf8PathBuf]) -> BTreeSet<NestedInstallerFiles>,
    {
        let previous_portable_architecture =
            previous_portable_architecture.filter(|_| self.0.len() == 1);
        let previous_nested_files = &previous_nested_files;
        stream::iter(self.0.iter_mut().map(
            |DownloadedFile {
                 file,
                 download,
                 sha_256,
                 last_modified,
                 ..
             }| async move {
                let mut file_analyzer = Analyzer::new(file, &download.file_name)?;
                let architecture = download_architecture(
                    download.url(),
                    file_analyzer.portable_pe_architecture,
                    previous_portable_architecture,
                );
                if let Some(zip) = &mut file_analyzer.zip
                    && file_analyzer
                        .installers
                        .iter()
                        .all(|installer| installer.nested_installer_files.is_empty())
                    && let Some(installers) = zip.analyze_nested_files(&previous_nested_files(
                        architecture,
                        &zip.possible_installer_files,
                    ))?
                {
                    file_analyzer.installers = installers;
                }
                for installer in &mut file_analyzer.installers {
                    if let Some(architecture) = architecture {
                        installer.architecture = architecture;
                    }
                    debug!("{download}: {architecture:?}");
                    installer.url = download.url().inner().clone();
                    installer.sha_256 = sha_256.clone();
                    installer.release_date = *last_modified;
                }
                file_analyzer.file_name = mem::take(&mut download.file_name);
                Ok((mem::take(download.url_mut().inner_mut()), file_analyzer))
            },
        ))
        .buffer_unordered(thread::available_parallelism().map_or(1, NonZeroUsize::get))
        .try_collect::<HashMap<_, _>>()
        .await
    }
}

fn download_architecture(
    url: &Url,
    portable_pe_architecture: Option<Architecture>,
    previous_portable_architecture: Option<Architecture>,
) -> Option<Architecture> {
    if let Some(architecture) = url.override_architecture() {
        return Some(architecture);
    }

    let hint = Architecture::from_url(url.as_str());
    match (hint, portable_pe_architecture) {
        (Some(Architecture::X86), Some(file)) if previous_portable_architecture == Some(file) => {
            Some(file)
        }
        _ => hint,
    }
}

impl Extend<DownloadedFile> for Downloads {
    fn extend<T: IntoIterator<Item = DownloadedFile>>(&mut self, iter: T) {
        self.0.extend(iter);
    }
}

#[cfg(test)]
mod tests {
    use Architecture::{Arm64, Neutral, X64, X86};
    use rstest::rstest;

    use super::{Architecture, download_architecture};

    #[rstest]
    #[case::corroborated_x64("win32/app.exe", Some(X64), Some(X64), Some(X64))]
    #[case::corroborated_arm64("win32/app.exe", Some(Arm64), Some(Arm64), Some(Arm64))]
    #[case::explicit_override("win32/app.exe|x86", Some(X64), Some(X64), Some(X86))]
    #[case::explicit_neutral("win32/app.exe|neutral", Some(X64), Some(X64), Some(Neutral))]
    #[case::new_or_ambiguous_update("win32/app.exe", Some(X64), None, Some(X86))]
    #[case::different_previous_architecture("win32/app.exe", Some(X64), Some(Arm64), Some(X86))]
    #[case::missing_portable_pe_evidence("win32/app.exe", None, Some(X64), Some(X86))]
    #[case::non_x86_url_hint("arm64/app.exe", Some(X64), Some(X64), Some(Arm64))]
    #[case::no_url_hint("app.exe", Some(X64), Some(X64), None)]
    fn selects_architecture_for_manifest(
        #[case] path: &str,
        #[case] file: Option<Architecture>,
        #[case] previous: Option<Architecture>,
        #[case] expected: Option<Architecture>,
    ) {
        let url = format!("https://example.com/{path}").parse().unwrap();
        assert_eq!(download_architecture(&url, file, previous), expected);
    }
}
