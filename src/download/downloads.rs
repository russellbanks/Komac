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
use crate::analysis::Analyzer;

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
                let override_architecture = download.url().override_architecture();
                let url_architecture = if override_architecture.is_none() {
                    Architecture::from_url(download.url().as_str())
                } else {
                    None
                };
                if let Some(zip) = &mut file_analyzer.zip
                    && file_analyzer
                        .installers
                        .iter()
                        .all(|installer| installer.nested_installer_files.is_empty())
                    && let Some(installers) = zip.analyze_nested_files(&previous_nested_files(
                        override_architecture.or(url_architecture),
                        &zip.possible_installer_files,
                    ))?
                {
                    file_analyzer.installers = installers;
                }
                let architecture = manifest_architecture(
                    override_architecture,
                    url_architecture,
                    file_analyzer.portable_pe_architecture,
                    previous_portable_architecture,
                );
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

fn manifest_architecture(
    override_architecture: Option<Architecture>,
    url_architecture: Option<Architecture>,
    portable_pe_architecture: Option<Architecture>,
    previous_portable_architecture: Option<Architecture>,
) -> Option<Architecture> {
    override_architecture.or_else(|| match (url_architecture, portable_pe_architecture) {
        (Some(Architecture::X86), Some(file)) if previous_portable_architecture == Some(file) => {
            Some(file)
        }
        _ => url_architecture,
    })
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

    use super::{Architecture, manifest_architecture};

    #[rstest]
    #[case::corroborated_x64(None, Some(X86), Some(X64), Some(X64), Some(X64))]
    #[case::corroborated_arm64(None, Some(X86), Some(Arm64), Some(Arm64), Some(Arm64))]
    #[case::explicit_override(Some(X86), None, Some(X64), Some(X64), Some(X86))]
    #[case::explicit_neutral(Some(Neutral), None, Some(X64), Some(X64), Some(Neutral))]
    #[case::new_or_ambiguous_update(None, Some(X86), Some(X64), None, Some(X86))]
    #[case::different_previous_architecture(None, Some(X86), Some(X64), Some(Arm64), Some(X86))]
    #[case::missing_portable_pe_evidence(None, Some(X86), None, Some(X64), Some(X86))]
    #[case::non_x86_url_hint(None, Some(Arm64), Some(X64), Some(X64), Some(Arm64))]
    #[case::no_url_hint(None, None, Some(X64), Some(X64), None)]
    fn selects_architecture_for_manifest(
        #[case] explicit: Option<Architecture>,
        #[case] url: Option<Architecture>,
        #[case] file: Option<Architecture>,
        #[case] previous: Option<Architecture>,
        #[case] expected: Option<Architecture>,
    ) {
        assert_eq!(
            manifest_architecture(explicit, url, file, previous),
            expected
        );
    }
}
