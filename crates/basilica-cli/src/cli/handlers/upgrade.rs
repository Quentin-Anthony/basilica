//! CLI upgrade handler using self_update crate

use crate::error::CliError;
use crate::github_releases::{
    extract_version_from_tag, find_latest_cli_release, format_cli_tag, is_version_supported,
    GitHubConfig, MIN_SUPPORTED_VERSION,
};
use color_eyre::eyre::{eyre, Result as EyreResult};
use console::style;
use self_update::cargo_crate_version;
use self_update::Checksum;
use semver::Version;
use std::path::Path;
use std::time::Duration;

/// Command names kept next to the real binary as symlinks: the CLI itself
/// (`tplr`, for installs whose binary file is still called `basilica`) and the
/// pre-rename names `basilica` and `bs`.
const CLI_ALIASES: &[&str] = &["tplr", "basilica", "bs"];
/// Release archives are `<prefix>-<version>-<target>.tar.gz` (plus `.sha256`)
/// and hold a binary called `<prefix>`. Releases since the rename carry both
/// `tplr-*` and, for older installers and `basilica upgrade` of older CLIs,
/// `basilica-*` archives; earlier releases carry only `basilica-*`.
const ARCHIVE_PREFIXES: &[&str] = &["tplr", "basilica"];
/// CLI release tags are `basilica-cli-v<version>`.
const CLI_TAG_PREFIX: &str = "basilica-cli-";
const DOWNLOAD_CONNECT_TIMEOUT: Duration = Duration::from_secs(15);
const DOWNLOAD_TIMEOUT: Duration = Duration::from_secs(600);

/// Resolve the actual binary path by following symlinks.
///
/// `std::env::current_exe()` on macOS does NOT resolve symlinks — when invoked
/// as `bs` (a symlink to `tplr`), it returns `.../bin/bs`. This helper
/// canonicalizes the path so we always operate on the real binary.
fn resolve_binary_path() -> Option<std::path::PathBuf> {
    let current_exe = std::env::current_exe().ok()?;
    Some(std::fs::canonicalize(&current_exe).unwrap_or(current_exe))
}

fn parse_sha256_file(contents: &str) -> Option<String> {
    let digest = contents.split_whitespace().next()?.to_lowercase();

    if digest.len() == 64 && digest.chars().all(|c| c.is_ascii_hexdigit()) {
        Some(digest)
    } else {
        None
    }
}

fn release_download_client() -> EyreResult<reqwest::blocking::Client> {
    reqwest::blocking::Client::builder()
        .connect_timeout(DOWNLOAD_CONNECT_TIMEOUT)
        .timeout(DOWNLOAD_TIMEOUT)
        .build()
        .map_err(|e| eyre!("Failed to configure release download client: {}", e))
}

fn download_url_to_string(url: &str) -> EyreResult<String> {
    let client = release_download_client()?;
    let response = client
        .get(url)
        .header("Accept", "application/octet-stream")
        .header("User-Agent", "tplr-cli")
        .send()
        .map_err(|e| eyre!("Failed to download checksum file: {}", e))?;

    if !response.status().is_success() {
        return Err(eyre!(
            "Download request failed with status: {}",
            response.status()
        ));
    }

    response
        .text()
        .map_err(|e| eyre!("Failed to read checksum file: {}", e))
}

/// The archive to install from a release: the first of [`ARCHIVE_PREFIXES`]
/// that has an archive and a checksum for `target`.
#[derive(Debug, Clone)]
struct ReleaseArchive {
    /// Binary name inside the archive.
    bin_name: &'static str,
    archive: self_update::ReleaseAsset,
    checksum: self_update::ReleaseAsset,
}

fn select_release_archive(
    assets: &[self_update::ReleaseAsset],
    version: &str,
    target: &str,
) -> Option<ReleaseArchive> {
    let version = version.trim_start_matches('v');
    let find = |name: &str| assets.iter().find(|a| a.name() == name).cloned();
    ARCHIVE_PREFIXES.iter().find_map(|prefix| {
        let archive_name = format!("{prefix}-{version}-{target}.tar.gz");
        Some(ReleaseArchive {
            bin_name: prefix,
            checksum: find(&format!("{archive_name}.sha256"))?,
            archive: find(&archive_name)?,
        })
    })
}

fn map_update_error(error: self_update::errors::Error, config: &GitHubConfig) -> CliError {
    let error_msg = format!("{}", error);
    if error_msg.contains("permission") || error_msg.contains("Permission") {
        CliError::Internal(eyre!(
            "Failed to replace binary: {}. You may need elevated permissions.\n\
             Try running: sudo -E tplr upgrade",
            error
        ))
    } else if error.http_status() == Some(404) {
        CliError::Internal(eyre!(
            "Release not found. Please check that the version exists.\n\
             View available releases: https://github.com/{}/{}/releases",
            config.owner,
            config.repo
        ))
    } else if error_msg.contains("target") || error_msg.contains("asset") {
        CliError::Internal(eyre!(
            "No binary available for your platform.\n\
             Supported platforms: Linux (x86_64, aarch64), macOS (x86_64, aarch64)\n\
             Error: {}",
            error
        ))
    } else {
        CliError::Internal(eyre!("Update failed: {}", error))
    }
}

/// The updater for one release tag. `build()` refuses a builder without a binary
/// name, and the release is read before its archive is chosen, so the name starts
/// as `tplr`; choosing an older `basilica-*` archive replaces it.
fn configure_update(
    config: &GitHubConfig,
    install_path: &Path,
    current_version: &str,
    target_tag: &str,
) -> self_update::backends::github::UpdateBuilder {
    let mut builder = self_update::backends::github::Update::configure();
    builder
        .repo_owner(config.owner)
        .repo_name(config.repo)
        .bin_name("tplr")
        .bin_install_path(install_path)
        .current_version(current_version)
        .show_download_progress(true)
        .show_output(false)
        .no_confirm(true)
        // The updater accepts only `v<version>` once this prefix is removed.
        .tag_prefix(CLI_TAG_PREFIX)
        .release_tag(target_tag)
        .timeout(DOWNLOAD_TIMEOUT);
    builder
}

/// Install the archive for `target` from the release `target_tag`.
fn install_release(
    mut update_builder: self_update::backends::github::UpdateBuilder,
    config: &GitHubConfig,
    target_tag: &str,
    target: &str,
) -> Result<self_update::VersionStatus, CliError> {
    // Fetch release metadata up front to locate and verify the published checksum
    // asset before any bytes of the running binary are touched.
    let release = update_builder
        .build()
        .map_err(|e| CliError::Internal(eyre!("Failed to configure updater: {}", e)))?
        .get_release_version(target_tag)
        .map_err(|e| map_update_error(e, config))?;

    let release_version = extract_version_from_tag(target_tag)
        .map(|v| v.to_string())
        .unwrap_or_else(|| release.version().to_string());
    let selected =
        select_release_archive(release.assets(), &release_version, target).ok_or_else(|| {
            CliError::Internal(eyre!(
                "No release archive with a `.sha256` checksum found for target `{}` in {}",
                target,
                target_tag
            ))
        })?;
    let archive_name = selected.archive.name().to_string();
    update_builder
        .bin_name(selected.bin_name)
        .asset_matcher(move |assets| assets.iter().find(|a| a.name() == archive_name).cloned());
    let checksum_contents =
        download_url_to_string(selected.checksum.download_url()).map_err(CliError::Internal)?;
    let expected_checksum = parse_sha256_file(&checksum_contents).ok_or_else(|| {
        CliError::Internal(eyre!(
            "Release checksum file did not contain a valid SHA-256 digest"
        ))
    })?;

    update_builder.verify_checksum(Checksum::Sha256(expected_checksum));

    // The running binary is not touched until the archive is downloaded and its
    // checksum verified against the published `.sha256` asset configured above.
    update_builder
        .build()
        .map_err(|e| CliError::Internal(eyre!("Failed to configure updater: {}", e)))?
        .update()
        .map_err(|e| map_update_error(e, config))
}

/// Handle the upgrade command
/// Note: This function uses blocking operations from self_update crate
pub fn handle_upgrade(version: Option<String>, dry_run: bool) -> Result<(), CliError> {
    let current_version = cargo_crate_version!();

    // Validate version if specified
    if let Some(ref ver) = version {
        let target_version = ver.trim_start_matches('v');

        // Parse and validate the requested version
        let requested_version = Version::parse(target_version).map_err(|e| {
            CliError::Internal(eyre!("Invalid version format '{}': {}", target_version, e))
        })?;

        if !is_version_supported(&requested_version) {
            return Err(CliError::Internal(eyre!(
                "Version {} is not supported for auto-updates. Minimum supported version is {}",
                target_version,
                MIN_SUPPORTED_VERSION
            )));
        }
    }

    // Handle dry-run mode: check for updates without installing
    if dry_run {
        return handle_dry_run(current_version);
    }

    println!("Current version: {}", style(current_version).cyan());
    println!("Checking for updates...");

    // Ensure the command links exist even when already up to date
    ensure_alias_symlinks();

    // Determine target tag
    let target_tag = if let Some(ref ver) = version {
        // User specified a version - use it directly
        format_cli_tag(ver)
    } else {
        // Find latest release
        match find_latest_cli_release(current_version, true).map_err(CliError::Internal)? {
            Some(release) => release.tag,
            None => {
                println!("{}", style("Already up to date!").green());
                println!("Current version: {}", style(current_version).cyan());
                return Ok(());
            }
        }
    };

    let config = GitHubConfig::basilica();
    let resolved_exe = resolve_binary_path()
        .ok_or_else(|| CliError::Internal(eyre!("Failed to determine executable path")))?;
    let bin_dir = resolved_exe
        .parent()
        .ok_or_else(|| CliError::Internal(eyre!("Failed to determine binary directory")))?
        .to_path_buf();
    let target = self_update::get_target();

    let update_builder = configure_update(&config, &resolved_exe, current_version, &target_tag);

    println!("Downloading release assets for {}", style(target).cyan());

    // Change CWD to the binary's directory so that self_replace's
    // read_link() → relative path resolves correctly
    std::env::set_current_dir(&bin_dir).map_err(|e| {
        CliError::Internal(eyre!(
            "failed to set CWD to binary's parent directory: {}",
            e
        ))
    })?;

    let status = install_release(update_builder, &config, &target_tag, target)?;

    // Display results
    match status {
        self_update::VersionStatus::UpToDate(v) => {
            println!("{}", style("Already up to date!").green());
            println!("Current version: {}", style(v).cyan());
        }
        self_update::VersionStatus::Updated(v) => {
            println!(
                "\n{} Updated to version {}",
                style("✓").green().bold(),
                style(v).green().bold()
            );

            ensure_alias_symlinks();
            println!(
                "\nRun {} to verify the new version",
                style("tplr --version").cyan()
            );
        }
        _ => {
            return Err(CliError::Internal(eyre!(
                "Updater returned an unsupported status"
            )));
        }
    }

    Ok(())
}

/// Ensure the command links (`tplr`, `basilica`, `bs`) exist next to the
/// real binary. A link is (re)created when the name is missing or already a
/// symlink; a regular file with that name is left alone.
#[cfg(unix)]
fn ensure_alias_symlinks() {
    let Some(resolved) = resolve_binary_path() else {
        return;
    };
    let (Some(parent), Some(binary_name)) = (resolved.parent(), resolved.file_name()) else {
        return;
    };
    for alias in CLI_ALIASES {
        match ensure_alias_symlink(parent, binary_name, alias) {
            Ok(true) => println!("Created '{}' command link", alias),
            Ok(false) => {}
            Err(e) => eprintln!("Failed to create '{}' command link: {}", alias, e),
        }
    }
}

/// Make `dir/alias` a relative symlink to `binary_name`. Returns whether a
/// link was created or changed.
#[cfg(unix)]
fn ensure_alias_symlink(
    dir: &std::path::Path,
    binary_name: &std::ffi::OsStr,
    alias: &str,
) -> std::io::Result<bool> {
    use std::os::unix::fs::symlink;

    // Never make the binary a link to itself.
    if binary_name == alias {
        return Ok(false);
    }
    let alias_path = dir.join(alias);
    match std::fs::symlink_metadata(&alias_path) {
        Ok(meta) if meta.file_type().is_symlink() => {
            if std::fs::read_link(&alias_path)?.as_os_str() == binary_name {
                return Ok(false);
            }
            std::fs::remove_file(&alias_path)?;
        }
        // A real file (for example an older binary someone installed by hand).
        Ok(_) => return Ok(false),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e),
    }
    // Relative, so it survives directory moves.
    symlink(binary_name, &alias_path)?;
    Ok(true)
}

#[cfg(not(unix))]
fn ensure_alias_symlinks() {
    // Symlinks on Windows require special permissions
    // Skip for now - Windows not currently supported
}

/// Handle dry-run mode: check for updates without installing
fn handle_dry_run(current_version: &str) -> Result<(), CliError> {
    println!("Current version: {}", style(current_version).cyan());
    println!("Checking for updates...");

    // Use shared logic to find latest release
    match find_latest_cli_release(current_version, true).map_err(CliError::Internal)? {
        Some(release) => {
            println!(
                "Latest version available: {}",
                style(&release.version).green()
            );
            println!("\nRun {} to upgrade", style("tplr upgrade").cyan().bold());
        }
        None => {
            println!("{}", style("Already up to date!").green());
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(name: &str) -> self_update::ReleaseAsset {
        self_update::ReleaseAsset::new(name, format!("https://example.invalid/{name}"))
    }

    const TARGET: &str = "aarch64-apple-darwin";

    #[test]
    fn select_prefers_the_tplr_archive() {
        let assets = [
            asset("basilica-0.37.0-aarch64-apple-darwin.tar.gz"),
            asset("basilica-0.37.0-aarch64-apple-darwin.tar.gz.sha256"),
            asset("tplr-0.37.0-x86_64-apple-darwin.tar.gz"),
            asset("tplr-0.37.0-aarch64-apple-darwin.tar.gz"),
            asset("tplr-0.37.0-aarch64-apple-darwin.tar.gz.sha256"),
        ];
        let selected = select_release_archive(&assets, "0.37.0", TARGET).unwrap();
        assert_eq!(selected.bin_name, "tplr");
        assert_eq!(
            selected.archive.name(),
            "tplr-0.37.0-aarch64-apple-darwin.tar.gz"
        );
        assert_eq!(
            selected.checksum.name(),
            "tplr-0.37.0-aarch64-apple-darwin.tar.gz.sha256"
        );
    }

    #[test]
    fn select_falls_back_to_pre_rename_archives() {
        let assets = [
            asset("basilica-0.36.0-aarch64-apple-darwin.tar.gz.sha256"),
            asset("basilica-0.36.0-aarch64-apple-darwin.tar.gz"),
            // A tplr archive without its checksum is not installable.
            asset("tplr-0.36.0-aarch64-apple-darwin.tar.gz"),
        ];
        let selected = select_release_archive(&assets, "v0.36.0", TARGET).unwrap();
        assert_eq!(selected.bin_name, "basilica");
        assert_eq!(
            selected.archive.name(),
            "basilica-0.36.0-aarch64-apple-darwin.tar.gz"
        );
    }

    /// Updates a copy of the CLI from a local release that holds only `prefix`
    /// archives, and returns what the installed file contains afterwards.
    fn update_from_local_release(
        prefix: &str,
        version: &str,
        checksum: Option<&str>,
    ) -> (Result<self_update::VersionStatus, CliError>, String) {
        use sha2::{Digest, Sha256};
        use wiremock::matchers::{method, path};
        use wiremock::{Mock, MockServer, ResponseTemplate};

        let program = format!("{prefix} {version}");
        let mut header = tar::Header::new_gnu();
        header.set_size(program.len() as u64);
        header.set_mode(0o755);
        let mut tar = tar::Builder::new(flate2::write::GzEncoder::new(
            Vec::new(),
            flate2::Compression::default(),
        ));
        tar.append_data(&mut header, prefix, program.as_bytes())
            .unwrap();
        let archive = tar.into_inner().unwrap().finish().unwrap();
        let digest: String = Sha256::digest(&archive)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect();

        let tag = format_cli_tag(version);
        let name = format!("{prefix}-{version}-{TARGET}.tar.gz");
        // The server answers on the runtime's own threads while the updater blocks this one.
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(1)
            .enable_all()
            .build()
            .unwrap();
        let server = runtime.block_on(MockServer::start());
        let assets: Vec<_> = [name.clone(), format!("{name}.sha256")]
            .iter()
            .map(|asset| {
                let url = format!("{}/download/{asset}", server.uri());
                serde_json::json!({ "name": asset, "url": url, "browser_download_url": url })
            })
            .collect();
        let release = serde_json::json!({
            "tag_name": tag, "name": tag, "created_at": "2026-12-29T00:00:00Z", "assets": assets,
        });
        let sums = format!("{}  {name}\n", checksum.unwrap_or(&digest));
        for (url, reply) in [
            (
                format!("/repos/templar-labs/basilica/releases/tags/{tag}"),
                ResponseTemplate::new(200).set_body_json(release),
            ),
            (
                format!("/download/{name}"),
                ResponseTemplate::new(200).set_body_bytes(archive),
            ),
            (
                format!("/download/{name}.sha256"),
                ResponseTemplate::new(200).set_body_string(sums),
            ),
        ] {
            runtime.block_on(
                Mock::given(method("GET"))
                    .and(path(url))
                    .respond_with(reply)
                    .mount(&server),
            );
        }

        let dir = tempfile::tempdir().unwrap();
        let installed = dir.path().join("tplr");
        std::fs::write(&installed, "old").unwrap();
        let config = GitHubConfig::basilica();
        let mut builder = configure_update(&config, &installed, "0.38.0", &tag);
        builder.api_base_url(server.uri());
        let status = install_release(builder, &config, &tag, TARGET);
        (status, std::fs::read_to_string(&installed).unwrap())
    }

    #[test]
    fn a_release_replaces_the_installed_program() {
        let (status, installed) = update_from_local_release("tplr", "0.38.3", None);
        assert!(
            matches!(status, Ok(self_update::VersionStatus::Updated(_))),
            "{status:?}"
        );
        assert_eq!(installed, "tplr 0.38.3");
    }

    #[test]
    fn an_older_release_installs_from_its_basilica_archive() {
        let (status, installed) = update_from_local_release("basilica", "0.33.0", None);
        assert!(
            matches!(status, Ok(self_update::VersionStatus::Updated(_))),
            "{status:?}"
        );
        assert_eq!(installed, "basilica 0.33.0");
    }

    #[test]
    fn a_wrong_checksum_leaves_the_installed_program_alone() {
        let wrong = "0".repeat(64);
        let (status, installed) = update_from_local_release("tplr", "0.38.3", Some(&wrong));
        let error = format!("{status:?}");
        assert!(error.contains("checksum mismatch"), "{error}");
        assert_eq!(installed, "old");
    }

    #[test]
    fn select_needs_the_exact_target() {
        let assets = [
            asset("tplr-0.37.0-x86_64-apple-darwin.tar.gz"),
            asset("tplr-0.37.0-x86_64-apple-darwin.tar.gz.sha256"),
        ];
        assert!(select_release_archive(&assets, "0.37.0", TARGET).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn alias_links_point_at_the_binary_and_spare_real_files() {
        let dir = tempfile::tempdir().unwrap();
        let bin = std::ffi::OsStr::new("basilica");
        std::fs::write(dir.path().join("basilica"), b"binary").unwrap();
        std::fs::write(dir.path().join("bs"), b"someone else's file").unwrap();
        std::os::unix::fs::symlink("old-target", dir.path().join("tplr")).unwrap();

        assert!(!ensure_alias_symlink(dir.path(), bin, "basilica").unwrap());
        assert!(ensure_alias_symlink(dir.path(), bin, "tplr").unwrap());
        assert!(!ensure_alias_symlink(dir.path(), bin, "tplr").unwrap());
        assert!(!ensure_alias_symlink(dir.path(), bin, "bs").unwrap());

        assert_eq!(
            std::fs::read_link(dir.path().join("tplr")).unwrap(),
            std::path::Path::new("basilica")
        );
        assert_eq!(
            std::fs::read(dir.path().join("bs")).unwrap(),
            b"someone else's file"
        );
    }

    #[test]
    fn parse_sha256_file_accepts_shasum_format() {
        let checksum = "BA7816BF8F01CFEA414140DE5DAE2223B00361A396177A9CB410FF61F20015AD  basilica-0.1.0-x86_64-unknown-linux-gnu.tar.gz\n";

        assert_eq!(
            parse_sha256_file(checksum),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string())
        );
    }

    #[test]
    fn parse_sha256_file_accepts_sha256sum_format() {
        let checksum = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad *basilica-0.1.0-x86_64-unknown-linux-gnu.tar.gz\n";

        assert_eq!(
            parse_sha256_file(checksum),
            Some("ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad".to_string())
        );
    }

    #[test]
    fn parse_sha256_file_rejects_garbage() {
        assert_eq!(parse_sha256_file("not-a-checksum archive.tar.gz"), None);
        assert_eq!(parse_sha256_file("abcd"), None);
        assert_eq!(
            parse_sha256_file(
                "zz7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad archive"
            ),
            None
        );
    }
}
