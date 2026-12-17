use std::{
    collections::BTreeSet,
    io::{IsTerminal, stdin},
    num::{NonZeroU32, NonZeroUsize},
    path::PathBuf,
};

use anstream::println;
use camino::Utf8PathBuf;
use clap::Parser;
use color_eyre::eyre::{Error, Result, bail};
use futures_util::TryFutureExt;
use indicatif::ProgressBar;
use itertools::Itertools;
use secrecy::SecretString;
use strsim::levenshtein;
use tokio::try_join;
use tracing::warn;
use winget_types::{
    InstallerManifest, PackageIdentifier, PackageVersion,
    installer::{Architecture, Installer, InstallerType, NestedInstallerFiles, Switches},
    url::{DecodedUrl, ReleaseNotesUrl},
};

use crate::{
    commands::utils::{SPINNER_TICK_RATE, SubmitOption, environment::CI},
    download::Downloader,
    github::{
        GITHUB_HOST, GitHubError,
        client::{GitHub, GitHubValues},
        upstream,
        utils::{PackagePath, pull_request::Change},
    },
    i18n::fl,
    manifests::{Url, print_changes},
    prompts::text::optional_prompt,
    terminal::success,
    token::TokenManager,
    traits::path::NormalizePath,
};

#[expect(clippy::struct_excessive_bools)]
#[derive(Parser)]
#[command(about = fl!("command-update"))]
pub struct UpdateVersion {
    #[arg(value_name = "PACKAGE_IDENTIFIER", help = fl!("arg-identifier"))]
    identifier: PackageIdentifier,

    #[arg(short = 'v', long = "version", help = fl!("arg-version"))]
    version: PackageVersion,

    #[arg(
        short,
        long,
        num_args = 1..,
        required = true,
        value_hint = clap::ValueHint::Url,
        help = fl!("arg-urls"),
    )]
    urls: Vec<Url>,

    #[arg(
        long,
        default_value_t = std::thread::available_parallelism().unwrap_or(NonZeroUsize::MIN),
        help = fl!("arg-concurrent-downloads"),
    )]
    concurrent_downloads: NonZeroUsize,

    #[arg(long, help = fl!("arg-update-resolves"))]
    resolves: Vec<NonZeroU32>,

    #[arg(short, long, help = fl!("arg-submit"))]
    submit: bool,

    #[arg(long, conflicts_with_all = ["submit", "dry_run"], help = fl!("arg-exit"))]
    exit: bool,

    #[arg(long, value_hint = clap::ValueHint::Url, help = fl!("arg-update-release-notes-url"))]
    release_notes_url: Option<ReleaseNotesUrl>,

    #[arg(long, env = "KOMAC_CREATED_WITH", help = fl!("arg-created-with"))]
    created_with: Option<String>,

    #[arg(
        long,
        env = "KOMAC_CREATED_WITH_URL",
        value_hint = clap::ValueHint::Url,
        help = fl!("arg-created-with-url"),
    )]
    created_with_url: Option<DecodedUrl>,

    #[arg(
        short,
        long,
        env = "OUTPUT_DIRECTORY",
        value_hint = clap::ValueHint::DirPath,
        help = fl!("arg-output"),
    )]
    output: Option<PathBuf>,

    #[arg(long, env = "OPEN_PR", help = fl!("arg-open-pr"))]
    open_pr: bool,

    #[arg(long, env = "DRY_RUN", help = fl!("arg-dry-run"))]
    dry_run: bool,

    #[arg(
        short,
        long,
        num_args = 0..=1,
        default_missing_value = "latest",
        help = fl!("arg-update-replace"),
    )]
    replace: Option<PackageVersion>,

    #[arg(long, env, help = fl!("arg-skip-pr-check"))]
    skip_pr_check: bool,

    #[arg(short, long, env = "GITHUB_TOKEN", hide_env_values = true, help = fl!("arg-token"))]
    token: Option<SecretString>,
}

impl UpdateVersion {
    pub async fn run(mut self) -> Result<()> {
        let token_manager = TokenManager::handle(self.token.take()).await?;
        let github = GitHub::new(&token_manager)?;

        let mut package = github
            .get_versioned_package(&self.identifier, &self.version)
            .await?;

        println!(
            "{}",
            fl!(
                "latest-version",
                identifier = self.identifier.as_str(),
                version = package.latest_version().to_string()
            )
        );

        if !self.skip_pr_check && !self.dry_run && !package.prompt_existing_pr()? {
            return Ok(());
        }

        let replace_version = self
            .resolve_replace_version(package.versions(), package.latest_version())?
            .cloned();

        let downloader = Downloader::new_with_concurrent(self.concurrent_downloads)?;
        let (mut github_values, mut files) = try_join!(
            self.fetch_github_values(&github).map_err(Error::new),
            downloader.download(self.urls.iter().cloned()),
        )?;

        let manifests = package.manifests_mut().unwrap();

        let download_results = files
            .analyze(|architecture, possible_installer_files| {
                previous_zip_installer(&manifests.installer, architecture)
                    .map(|previous_installer| {
                        previous_nested_files(
                            previous_installer,
                            &manifests.installer,
                            possible_installer_files,
                        )
                    })
                    .unwrap_or_default()
            })
            .await?;

        let previous = PreviousInstallers::new(&manifests.installer);
        let installers = download_results
            .into_values()
            .flat_map(|analyzer| {
                let possible_installer_files = analyzer
                    .zip
                    .as_ref()
                    .map(|zip| zip.possible_installer_files.clone())
                    .unwrap_or_default();
                analyzer
                    .into_installers()
                    .into_iter()
                    .flat_map(|installer| {
                        merge_with_previous(installer, &previous, &possible_installer_files)
                    })
                    .collect::<Vec<_>>()
            })
            .collect();

        manifests.installer.package_version = self.version.clone();
        manifests.installer.installers = installers;

        manifests
            .installer
            .installers
            .iter_mut()
            .flat_map(|installer| &mut installer.apps_and_features_entries)
            .for_each(|entry| entry.deduplicate(&manifests.default_locale));

        manifests.installer.optimize();

        // The previous version had a release notes URL that would otherwise be dropped
        if self.release_notes_url.is_none()
            && github_values
                .as_ref()
                .and_then(GitHubValues::release_notes_url)
                .is_none()
            && let Some(previous_url) = &manifests.default_locale.release_notes_url
        {
            if self.is_interactive() {
                self.release_notes_url = optional_prompt(
                    None,
                    Some(suggest_release_notes_url(
                        previous_url.as_str(),
                        manifests.default_locale.package_version.as_str(),
                        self.version.as_str(),
                    )),
                )?;
            } else {
                warn!(
                    "The previous version had a release notes URL ({previous_url}). Use --release-notes-url to set one for {}",
                    self.version
                );
            }
        }

        manifests.update(
            &self.version,
            &mut github_values,
            self.release_notes_url.as_ref(),
        );

        let mut changes = manifests.create(
            &self.identifier,
            &self.version,
            self.created_with.as_deref(),
        );

        if self.dry_run {
            print_changes(changes.iter().map(Change::manifest));
            return Ok(());
        }

        let submit_option = SubmitOption::prompt(
            &mut changes,
            &self.identifier,
            &self.version,
            self.submit,
            self.exit,
        )?;

        let package_path = PackagePath::new(&self.identifier, Some(&self.version), None);
        if let Some(output) = self
            .output
            .as_ref()
            .map(|out| out.join(package_path.as_str()))
        {
            changes.write_to(output.as_path()).await?;
            println!(
                "{}",
                fl!(
                    "manifests-written",
                    success = success(),
                    path = output.display().to_string()
                )
            );
        }

        if submit_option.is_exit() {
            return Ok(());
        }

        // Create an indeterminate progress bar to show as a pull request is being created
        let pr_progress = ProgressBar::new_spinner().with_message(fl!(
            "pull-request-creating",
            identifier = self.identifier.as_str(),
            version = self.version.to_string()
        ));
        pr_progress.enable_steady_tick(SPINNER_TICK_RATE);

        let pull_request = github
            .add_version()
            .identifier(&self.identifier)
            .version(&self.version)
            .versions(package.versions())
            .changes(changes)
            .maybe_replace_version(replace_version.as_ref())
            .issue_resolves(&self.resolves)
            .maybe_created_with(self.created_with.as_deref())
            .maybe_created_with_url(self.created_with_url.as_ref())
            .send()
            .await?;

        pr_progress.finish_and_clear();

        pull_request.print_success();

        if self.open_pr {
            open::that(pull_request.url().as_str())?;
        }

        Ok(())
    }

    fn is_interactive(&self) -> bool {
        !self.submit && !self.exit && !self.dry_run && !*CI && stdin().is_terminal()
    }

    fn resolve_replace_version<'a>(
        &'a self,
        versions: &'a BTreeSet<PackageVersion>,
        latest_version: &'a PackageVersion,
    ) -> Result<Option<&'a PackageVersion>> {
        let replace_version = self
            .replace
            .as_ref()
            .map(|version| {
                if version.is_latest() {
                    latest_version
                } else {
                    version
                }
            })
            .filter(|&version| version.as_str() != self.version.as_str());

        if let Some(version) = replace_version
            && !versions.contains(version)
            && let Some(closest) = version.closest(versions)
        {
            bail!(
                "{}",
                fl!(
                    "error-replacement-version-not-found",
                    version = version.to_string(),
                    upstream = upstream().to_string(),
                    closest = closest.to_string()
                )
            );
        }

        Ok(replace_version)
    }

    async fn fetch_github_values(
        &self,
        github: &GitHub,
    ) -> Result<Option<GitHubValues>, GitHubError> {
        if let Some(url) = self
            .urls
            .iter()
            .find(|url| url.host_str() == Some(GITHUB_HOST))
        {
            github
                .get_all_values_from_url(url.clone().into_inner())
                .await
                .transpose()
        } else {
            Ok(None)
        }
    }
}

/// Suggests a release notes URL for the new version by replacing occurrences of the previous
/// version in the previous URL. Occurrences that are part of a longer version, such as `1.2` in
/// `1.2.3`, are left untouched. A URL without the previous version is returned as is, as it's
/// likely to be shared between versions.
fn suggest_release_notes_url(
    previous_url: &str,
    previous_version: &str,
    new_version: &str,
) -> String {
    let is_digit = |char: char| char.is_ascii_digit();
    let mut suggested = String::with_capacity(previous_url.len());
    let mut last_end = 0;

    for (start, _) in previous_url.match_indices(previous_version) {
        let end = start + previous_version.len();
        let before = &previous_url[..start];
        let after = &previous_url[end..];
        let continues_before = before
            .strip_suffix('.')
            .unwrap_or(before)
            .ends_with(is_digit);
        let continues_after = after
            .strip_prefix('.')
            .unwrap_or(after)
            .starts_with(is_digit);

        if !continues_before && !continues_after {
            suggested.push_str(&previous_url[last_end..start]);
            suggested.push_str(new_version);
            last_end = end;
        }
    }

    suggested.push_str(&previous_url[last_end..]);
    suggested
}

/// Fills in the nested installer of a zip installer that couldn't be detected, such as when the zip
/// contains more than one executable, from the previous zip installer. A nested exe installer or
/// portable keeps the previous choice between the two, as [`carry_over_installer_type`] does.
fn carry_over_nested_installer(
    installer: &mut Installer,
    previous_manifest: &InstallerManifest,
    possible_installer_files: &[Utf8PathBuf],
) {
    if installer.r#type != Some(InstallerType::Zip) {
        return;
    }

    let Some(previous_installer) =
        previous_zip_installer(previous_manifest, Some(installer.architecture))
    else {
        return;
    };

    let previous_nested_type = previous_installer
        .nested_installer_type
        .or(previous_manifest.nested_installer_type);

    if installer.nested_installer_files.is_empty() {
        installer.nested_installer_files = previous_nested_files(
            previous_installer,
            previous_manifest,
            possible_installer_files,
        );
        installer.nested_installer_type = installer.nested_installer_type.or(previous_nested_type);
    }

    if is_exe_or_portable(installer.nested_installer_type.map(InstallerType::from))
        && is_exe_or_portable(previous_nested_type.map(InstallerType::from))
    {
        installer.nested_installer_type = previous_nested_type;
    }
}

/// Keeps the previous choice between an exe installer and a portable, as a generic exe can only be
/// told apart from a portable by guessing from its version info.
fn carry_over_installer_type(installer: &mut Installer, previous_manifest: &InstallerManifest) {
    if is_exe_or_portable(installer.r#type)
        && let Some(previous_installer) = previous_installer(
            previous_manifest,
            Some(installer.architecture),
            is_exe_or_portable,
        )
    {
        installer.r#type = previous_installer.r#type.or(previous_manifest.r#type);
    }
}

const fn is_exe_or_portable(installer_type: Option<InstallerType>) -> bool {
    matches!(
        installer_type,
        Some(InstallerType::Exe | InstallerType::Portable)
    )
}

fn previous_zip_installer(
    previous_manifest: &InstallerManifest,
    architecture: Option<Architecture>,
) -> Option<&Installer> {
    previous_installer(previous_manifest, architecture, |installer_type| {
        installer_type == Some(InstallerType::Zip)
    })
}

/// Finds the previous installer of the same architecture whose type matches, or the only one whose
/// type matches.
fn previous_installer<F>(
    previous_manifest: &InstallerManifest,
    architecture: Option<Architecture>,
    matches_type: F,
) -> Option<&Installer>
where
    F: Fn(Option<InstallerType>) -> bool,
{
    let installers = previous_manifest
        .installers
        .iter()
        .filter(|previous| matches_type(previous.r#type.or(previous_manifest.r#type)));
    installers
        .clone()
        .find(|previous| Some(previous.architecture) == architecture)
        .or_else(|| installers.exactly_one().ok())
}

fn previous_nested_files(
    previous_installer: &Installer,
    previous_manifest: &InstallerManifest,
    possible_installer_files: &[Utf8PathBuf],
) -> BTreeSet<NestedInstallerFiles> {
    let previous_nested_files = if previous_installer.nested_installer_files.is_empty() {
        &previous_manifest.nested_installer_files
    } else {
        &previous_installer.nested_installer_files
    };

    previous_nested_files
        .iter()
        .map(|nested_file| fix_relative_path(nested_file, possible_installer_files))
        .collect()
}

/// The previous version's installers, used to fill in what analysis can't detect.
struct PreviousInstallers<'a> {
    manifest: &'a InstallerManifest,

    /// Each installer with the fields it inherits from the root of the manifest applied.
    installers: Vec<Installer>,

    /// The fields from the root of the manifest that apply to the whole package rather than to a
    /// type of installer, for installers that don't match a previous one.
    package_wide: Installer,
}

impl<'a> PreviousInstallers<'a> {
    fn new(manifest: &'a InstallerManifest) -> Self {
        macro_rules! root_installer {
            ($($field:ident),* $(,)?) => {
                Installer {
                    $($field: manifest.$field.clone(),)*
                    ..Installer::default()
                }
            };
        }

        let root = root_installer!(
            locale,
            platform,
            minimum_os_version,
            r#type,
            nested_installer_type,
            nested_installer_files,
            scope,
            install_modes,
            switches,
            success_codes,
            expected_return_codes,
            upgrade_behavior,
            commands,
            protocols,
            file_extensions,
            dependencies,
            package_family_name,
            product_code,
            capabilities,
            restricted_capabilities,
            markets,
            aborts_terminal,
            release_date,
            install_location_required,
            require_explicit_upgrade,
            display_install_warnings,
            unsupported_os_architectures,
            unsupported_arguments,
            apps_and_features_entries,
            elevation_requirement,
            installation_metadata,
            download_command_prohibited,
            repair_behavior,
            archive_binaries_depend_on_path,
        );

        Self {
            manifest,
            installers: manifest
                .installers
                .iter()
                .map(|installer| merge_installer(installer.clone(), root.clone()))
                .collect(),
            package_wide: Installer {
                platform: root.platform,
                minimum_os_version: root.minimum_os_version,
                commands: root.commands.clone(),
                protocols: root.protocols.clone(),
                file_extensions: root.file_extensions.clone(),
                dependencies: root.dependencies,
                ..Installer::default()
            },
        }
    }
}

/// Fills in what analysis couldn't detect for an installer from the previous installer it matches.
///
/// An installer matches a previous installer of the same type, scope, and architecture. If its
/// architecture couldn't be detected and the previous version used the same file for several
/// architectures, it's split back into one installer per architecture. Installers without a match,
/// such as a newly added installer type, only get the package-wide fields.
fn merge_with_previous(
    mut installer: Installer,
    previous: &PreviousInstallers<'_>,
    possible_installer_files: &[Utf8PathBuf],
) -> Vec<Installer> {
    let candidates = previous
        .installers
        .iter()
        .filter(|previous| {
            (previous.r#type == installer.r#type
                || (is_exe_or_portable(previous.r#type) && is_exe_or_portable(installer.r#type)))
                && (installer.scope.is_none()
                    || previous.scope.is_none()
                    || previous.scope == installer.scope)
        })
        .collect::<Vec<_>>();

    let same_architecture = candidates
        .iter()
        .filter(|previous| previous.architecture == installer.architecture)
        .min_by_key(|previous| {
            levenshtein(
                file_name(previous.url.as_str()),
                file_name(installer.url.as_str()),
            )
        });

    let matches = if let Some(previous) = same_architecture {
        vec![*previous]
    } else if installer.architecture == Architecture::Neutral
        && candidates
            .first()
            .is_some_and(|first| candidates.iter().all(|previous| previous.url == first.url))
    {
        candidates
    } else {
        Vec::new()
    };

    if matches.is_empty() {
        carry_over_nested_installer(&mut installer, previous.manifest, possible_installer_files);
        carry_over_installer_type(&mut installer, previous.manifest);
        return vec![merge_installer(installer, previous.package_wide.clone())];
    }

    matches
        .into_iter()
        .map(|previous| {
            let detected_nested_files = !installer.nested_installer_files.is_empty();
            let mut merged = merge_installer(installer.clone(), without_version_specific(previous));
            merged.architecture = previous.architecture;
            if is_exe_or_portable(installer.r#type) {
                merged.r#type = previous.r#type;
            }
            if is_exe_or_portable(merged.nested_installer_type.map(InstallerType::from))
                && is_exe_or_portable(previous.nested_installer_type.map(InstallerType::from))
            {
                merged.nested_installer_type = previous.nested_installer_type;
            }
            if !detected_nested_files {
                merged.nested_installer_files = merged
                    .nested_installer_files
                    .iter()
                    .map(|nested_file| fix_relative_path(nested_file, possible_installer_files))
                    .collect();
            }
            merged
        })
        .collect()
}

/// Fills the fields of `installer` that are unset from `other`, keeping the switches of `installer`
/// if it has any.
fn merge_installer(installer: Installer, mut other: Installer) -> Installer {
    if !installer.switches.is_empty() {
        other.switches = Switches::default();
    }
    installer.merge_with(other)
}

/// Clears the fields of a previous installer that change with every version.
fn without_version_specific(previous: &Installer) -> Installer {
    Installer {
        product_code: None,
        apps_and_features_entries: Default::default(),
        release_date: None,
        ..previous.clone()
    }
}

fn file_name(url: &str) -> &str {
    url.rsplit('/').next().unwrap_or(url)
}

/// Points a nested file at the closest matching file in the new zip, as paths often contain the
/// version.
fn fix_relative_path(
    nested_file: &NestedInstallerFiles,
    possible_installer_files: &[Utf8PathBuf],
) -> NestedInstallerFiles {
    let relative_file_path = nested_file.relative_file_path.normalize();
    if possible_installer_files.contains(&relative_file_path) {
        return nested_file.clone();
    }

    possible_installer_files
        .iter()
        .min_by_key(|file_path| levenshtein(file_path.as_str(), relative_file_path.as_str()))
        .map_or_else(
            || nested_file.clone(),
            |file_path| NestedInstallerFiles {
                relative_file_path: file_path.clone(),
                ..nested_file.clone()
            },
        )
}

#[cfg(test)]
mod tests {
    use std::{collections::BTreeSet, str::FromStr};

    use camino::Utf8PathBuf;
    use rstest::rstest;
    use winget_types::{
        InstallerManifest,
        installer::{
            Architecture, Installer, InstallerType, MinimumOSVersion, NestedInstallerFiles, Scope,
            UpgradeBehavior,
        },
        url::DecodedUrl,
    };

    use super::{
        PreviousInstallers, carry_over_installer_type, carry_over_nested_installer,
        fix_relative_path, merge_with_previous, suggest_release_notes_url,
    };

    #[rstest]
    #[case(
        "https://github.com/owner/repo/releases/tag/v1.2.3",
        "1.2.3",
        "1.3.0",
        "https://github.com/owner/repo/releases/tag/v1.3.0"
    )]
    #[case(
        "https://example.com/app_1.2.3/notes-1.2.3.html",
        "1.2.3",
        "2.0.0",
        "https://example.com/app_2.0.0/notes-2.0.0.html"
    )]
    #[case(
        "https://docs.nvidia.com/cuda/cuda-toolkit-release-notes/index.html",
        "13.0.2",
        "13.1.0",
        "https://docs.nvidia.com/cuda/cuda-toolkit-release-notes/index.html"
    )]
    #[case(
        "https://example.com/releases/1.2.30",
        "1.2.3",
        "1.2.4",
        "https://example.com/releases/1.2.30"
    )]
    #[case(
        "https://example.com/v5/releases/15",
        "5",
        "6",
        "https://example.com/v6/releases/15"
    )]
    fn suggests_release_notes_url(
        #[case] previous_url: &str,
        #[case] previous_version: &str,
        #[case] new_version: &str,
        #[case] expected: &str,
    ) {
        assert_eq!(
            suggest_release_notes_url(previous_url, previous_version, new_version),
            expected
        );
    }

    fn nested_files(paths: &[&str]) -> BTreeSet<NestedInstallerFiles> {
        paths
            .iter()
            .map(|path| NestedInstallerFiles {
                relative_file_path: Utf8PathBuf::from(*path),
                portable_command_alias: None,
            })
            .collect()
    }

    fn typed_installer(architecture: Architecture, r#type: InstallerType) -> Installer {
        Installer {
            architecture,
            r#type: Some(r#type),
            ..Installer::default()
        }
    }

    fn zip_installer(architecture: Architecture) -> Installer {
        typed_installer(architecture, InstallerType::Zip)
    }

    fn previous_manifest() -> InstallerManifest {
        InstallerManifest {
            r#type: Some(InstallerType::Zip),
            nested_installer_type: InstallerType::Portable.try_into().ok(),
            installers: vec![
                Installer {
                    nested_installer_files: nested_files(&["app-x64/app.exe", "app-x64/cli.exe"]),
                    ..zip_installer(Architecture::X64)
                },
                Installer {
                    nested_installer_files: nested_files(&[
                        "app-arm64/app.exe",
                        "app-arm64/cli.exe",
                    ]),
                    ..zip_installer(Architecture::Arm64)
                },
            ],
            ..InstallerManifest::default()
        }
    }

    #[test]
    fn carries_over_nested_files_of_same_architecture() {
        let mut installer = zip_installer(Architecture::Arm64);
        let possible_files = [
            Utf8PathBuf::from("app-arm64/app.exe"),
            Utf8PathBuf::from("app-arm64/cli.exe"),
        ];

        let previous = previous_manifest();

        carry_over_nested_installer(&mut installer, &previous, &possible_files);

        assert_eq!(
            installer.nested_installer_files,
            nested_files(&["app-arm64/app.exe", "app-arm64/cli.exe"])
        );
        assert!(previous.nested_installer_type.is_some());
        assert_eq!(
            installer.nested_installer_type,
            previous.nested_installer_type
        );
    }

    #[test]
    fn carries_over_root_nested_files() {
        let previous = InstallerManifest {
            nested_installer_files: nested_files(&["app.exe", "cli.exe"]),
            installers: vec![zip_installer(Architecture::X64)],
            ..previous_manifest()
        };
        let mut installer = zip_installer(Architecture::X64);

        carry_over_nested_installer(
            &mut installer,
            &previous,
            &[Utf8PathBuf::from("app.exe"), Utf8PathBuf::from("cli.exe")],
        );

        assert_eq!(
            installer.nested_installer_files,
            nested_files(&["app.exe", "cli.exe"])
        );
    }

    #[test]
    fn carries_over_only_previous_zip_installer_of_other_architecture() {
        let previous = InstallerManifest {
            nested_installer_type: InstallerType::Msi.try_into().ok(),
            nested_installer_files: nested_files(&["Setup.msi"]),
            installers: vec![zip_installer(Architecture::X86)],
            ..previous_manifest()
        };
        let mut installer = zip_installer(Architecture::Neutral);

        carry_over_nested_installer(
            &mut installer,
            &previous,
            &[
                Utf8PathBuf::from("Setup.msi"),
                Utf8PathBuf::from("setup.exe"),
            ],
        );

        assert_eq!(
            installer.nested_installer_files,
            nested_files(&["Setup.msi"])
        );
        assert_eq!(
            installer.nested_installer_type,
            previous.nested_installer_type
        );
    }

    #[test]
    fn ignores_previous_zip_installers_of_other_architectures() {
        let mut installer = zip_installer(Architecture::X86);

        carry_over_nested_installer(&mut installer, &previous_manifest(), &[]);

        assert!(installer.nested_installer_files.is_empty());
    }

    #[test]
    fn keeps_detected_nested_files() {
        let mut installer = Installer {
            nested_installer_files: nested_files(&["detected.exe"]),
            ..zip_installer(Architecture::X64)
        };

        carry_over_nested_installer(&mut installer, &previous_manifest(), &[]);

        assert_eq!(
            installer.nested_installer_files,
            nested_files(&["detected.exe"])
        );
    }

    #[test]
    fn ignores_non_zip_installers() {
        let mut installer = typed_installer(Architecture::X64, InstallerType::Wix);

        carry_over_nested_installer(&mut installer, &previous_manifest(), &[]);

        assert!(installer.nested_installer_files.is_empty());
        assert_eq!(installer.nested_installer_type, None);
    }

    #[rstest]
    #[case::root_exe(
        Some(InstallerType::Exe),
        None,
        InstallerType::Portable,
        InstallerType::Exe
    )]
    #[case::installer_portable(
        None,
        Some(InstallerType::Portable),
        InstallerType::Exe,
        InstallerType::Portable
    )]
    #[case::installer_overrides_root(
        Some(InstallerType::Portable),
        Some(InstallerType::Exe),
        InstallerType::Portable,
        InstallerType::Exe
    )]
    #[case::previous_inno(
        Some(InstallerType::Inno),
        None,
        InstallerType::Portable,
        InstallerType::Portable
    )]
    #[case::previous_msi(None, Some(InstallerType::Msi), InstallerType::Exe, InstallerType::Exe)]
    #[case::detected_nullsoft(
        Some(InstallerType::Exe),
        None,
        InstallerType::Nullsoft,
        InstallerType::Nullsoft
    )]
    fn carries_over_exe_or_portable_type(
        #[case] previous_root_type: Option<InstallerType>,
        #[case] previous_installer_type: Option<InstallerType>,
        #[case] analyzed_type: InstallerType,
        #[case] expected: InstallerType,
    ) {
        let previous = InstallerManifest {
            r#type: previous_root_type,
            installers: vec![Installer {
                architecture: Architecture::X64,
                r#type: previous_installer_type,
                ..Installer::default()
            }],
            ..InstallerManifest::default()
        };
        let installer = typed_installer(Architecture::X64, analyzed_type);
        let merged = merge_with_previous(installer, &PreviousInstallers::new(&previous), &[]);

        assert_eq!(merged[0].r#type, Some(expected));
    }

    #[test]
    fn carries_over_exe_or_portable_type_of_same_architecture() {
        let previous = InstallerManifest {
            installers: vec![
                typed_installer(Architecture::X64, InstallerType::Exe),
                typed_installer(Architecture::X86, InstallerType::Portable),
            ],
            ..InstallerManifest::default()
        };
        let mut x64 = typed_installer(Architecture::X64, InstallerType::Portable);
        let mut x86 = typed_installer(Architecture::X86, InstallerType::Exe);
        let mut arm64 = typed_installer(Architecture::Arm64, InstallerType::Portable);

        carry_over_installer_type(&mut x64, &previous);
        carry_over_installer_type(&mut x86, &previous);
        carry_over_installer_type(&mut arm64, &previous);

        assert_eq!(x64.r#type, Some(InstallerType::Exe));
        assert_eq!(x86.r#type, Some(InstallerType::Portable));
        assert_eq!(arm64.r#type, Some(InstallerType::Portable));
    }

    #[rstest]
    #[case::previous_exe(InstallerType::Exe, InstallerType::Portable, InstallerType::Exe)]
    #[case::previous_msi(InstallerType::Msi, InstallerType::Portable, InstallerType::Portable)]
    #[case::detected_inno(InstallerType::Exe, InstallerType::Inno, InstallerType::Inno)]
    fn carries_over_exe_or_portable_nested_type(
        #[case] previous_nested_type: InstallerType,
        #[case] analyzed_nested_type: InstallerType,
        #[case] expected: InstallerType,
    ) {
        let previous = InstallerManifest {
            nested_installer_type: previous_nested_type.try_into().ok(),
            ..previous_manifest()
        };
        let installer = Installer {
            nested_installer_type: analyzed_nested_type.try_into().ok(),
            nested_installer_files: nested_files(&["app-x64/app.exe"]),
            ..zip_installer(Architecture::X64)
        };

        let merged = merge_with_previous(installer, &PreviousInstallers::new(&previous), &[]);

        assert_eq!(
            merged[0].nested_installer_type.map(InstallerType::from),
            Some(expected)
        );
        assert_eq!(
            merged[0].nested_installer_files,
            nested_files(&["app-x64/app.exe"])
        );
    }

    fn installer(r#type: InstallerType, architecture: Architecture, url: &str) -> Installer {
        Installer {
            architecture,
            r#type: Some(r#type),
            url: DecodedUrl::from_str(url).unwrap(),
            ..Installer::default()
        }
    }

    fn files(paths: &[&str]) -> Vec<Utf8PathBuf> {
        paths.iter().map(Utf8PathBuf::from).collect()
    }

    #[test]
    fn merges_nested_files_of_same_architecture() {
        let previous = InstallerManifest {
            r#type: Some(InstallerType::Zip),
            nested_installer_type: InstallerType::Portable.try_into().ok(),
            installers: vec![
                Installer {
                    nested_installer_files: nested_files(&["app-x64/app.exe", "app-x64/cli.exe"]),
                    ..installer(
                        InstallerType::Zip,
                        Architecture::X64,
                        "https://e.com/1.0/app-x64.zip",
                    )
                },
                Installer {
                    nested_installer_files: nested_files(&[
                        "app-arm64/app.exe",
                        "app-arm64/cli.exe",
                    ]),
                    ..installer(
                        InstallerType::Zip,
                        Architecture::Arm64,
                        "https://e.com/1.0/app-arm64.zip",
                    )
                },
            ],
            ..InstallerManifest::default()
        };

        let merged = merge_with_previous(
            installer(
                InstallerType::Zip,
                Architecture::Arm64,
                "https://e.com/1.1/app-arm64.zip",
            ),
            &PreviousInstallers::new(&previous),
            &files(&["app-arm64/app.exe", "app-arm64/cli.exe"]),
        );

        assert_eq!(merged.len(), 1);
        assert_eq!(
            merged[0].nested_installer_files,
            nested_files(&["app-arm64/app.exe", "app-arm64/cli.exe"])
        );
        assert_eq!(
            merged[0].nested_installer_type,
            previous.nested_installer_type
        );
    }

    #[test]
    fn carries_over_root_fields() {
        let previous = InstallerManifest {
            upgrade_behavior: Some(UpgradeBehavior::UninstallPrevious),
            installers: vec![installer(
                InstallerType::Exe,
                Architecture::X64,
                "https://e.com/1.0/setup.exe",
            )],
            ..InstallerManifest::default()
        };

        let merged = merge_with_previous(
            installer(
                InstallerType::Exe,
                Architecture::X64,
                "https://e.com/1.1/setup.exe",
            ),
            &PreviousInstallers::new(&previous),
            &[],
        );

        assert_eq!(
            merged[0].upgrade_behavior,
            Some(UpgradeBehavior::UninstallPrevious)
        );
    }

    #[test]
    fn splits_neutral_installer_by_previous_architectures() {
        let url = "https://e.com/app.zip";
        let previous = InstallerManifest {
            installers: vec![
                Installer {
                    nested_installer_files: nested_files(&["app.exe"]),
                    ..installer(InstallerType::Zip, Architecture::X86, url)
                },
                Installer {
                    nested_installer_files: nested_files(&["app64.exe"]),
                    ..installer(InstallerType::Zip, Architecture::X64, url)
                },
            ],
            ..InstallerManifest::default()
        };

        let merged = merge_with_previous(
            installer(InstallerType::Zip, Architecture::Neutral, url),
            &PreviousInstallers::new(&previous),
            &files(&["app.exe", "app64.exe"]),
        );

        assert_eq!(
            merged
                .iter()
                .map(|installer| (
                    installer.architecture,
                    installer.nested_installer_files.clone()
                ))
                .collect::<Vec<_>>(),
            vec![
                (Architecture::X86, nested_files(&["app.exe"])),
                (Architecture::X64, nested_files(&["app64.exe"])),
            ]
        );
    }

    #[test]
    fn keeps_installers_without_a_previous_match() {
        let previous = InstallerManifest {
            installers: vec![Installer {
                nested_installer_files: nested_files(&["app.exe"]),
                ..installer(
                    InstallerType::Zip,
                    Architecture::X64,
                    "https://e.com/1.0/app.zip",
                )
            }],
            ..InstallerManifest::default()
        };
        let msi = installer(
            InstallerType::Wix,
            Architecture::X64,
            "https://e.com/1.1/app.msi",
        );

        let merged = merge_with_previous(msi.clone(), &PreviousInstallers::new(&previous), &[]);

        assert_eq!(merged, vec![msi]);
    }

    #[test]
    fn gives_unmatched_installers_package_wide_fields() {
        let minimum_os_version = MinimumOSVersion::from_str("10.0.17763.0").ok();
        let previous = InstallerManifest {
            minimum_os_version,
            upgrade_behavior: Some(UpgradeBehavior::UninstallPrevious),
            installers: vec![installer(
                InstallerType::Zip,
                Architecture::X64,
                "https://e.com/1.0/app.zip",
            )],
            ..InstallerManifest::default()
        };

        let merged = merge_with_previous(
            installer(
                InstallerType::Wix,
                Architecture::X64,
                "https://e.com/1.1/app.msi",
            ),
            &PreviousInstallers::new(&previous),
            &[],
        );

        assert_eq!(merged[0].minimum_os_version, minimum_os_version);
        assert_eq!(merged[0].upgrade_behavior, None);
    }

    #[test]
    fn keeps_detected_values_and_skips_version_specific_ones() {
        let previous = InstallerManifest {
            installers: vec![Installer {
                scope: Some(Scope::Machine),
                product_code: Some(String::from("App 1.0")),
                ..installer(
                    InstallerType::Nullsoft,
                    Architecture::X64,
                    "https://e.com/1.0/setup.exe",
                )
            }],
            ..InstallerManifest::default()
        };
        let new = Installer {
            scope: Some(Scope::Machine),
            upgrade_behavior: Some(UpgradeBehavior::Install),
            ..installer(
                InstallerType::Nullsoft,
                Architecture::X64,
                "https://e.com/1.1/setup.exe",
            )
        };

        let merged = merge_with_previous(new.clone(), &PreviousInstallers::new(&previous), &[]);

        assert_eq!(merged, vec![new]);
    }

    #[test]
    fn fixes_versioned_relative_path() {
        let possible_files = [
            Utf8PathBuf::from("app_1.1.0/app.exe"),
            Utf8PathBuf::from("app_1.1.0/cli.exe"),
        ];
        let nested_file = NestedInstallerFiles {
            relative_file_path: Utf8PathBuf::from("app_1.0.0/cli.exe"),
            portable_command_alias: None,
        };

        assert_eq!(
            fix_relative_path(&nested_file, &possible_files).relative_file_path,
            "app_1.1.0/cli.exe"
        );
    }
}
