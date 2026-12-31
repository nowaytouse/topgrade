//! Local developer package inventory, never credentials, projects or a restore script.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

mod capture;
#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(crate) use capture::brew_runtime_ready;
pub(crate) mod pip;
pub mod scoop;
#[cfg(any(windows, test))]
mod windows_capture;

const LINUX_PROVIDERS_V1: [&str; 2] = ["cargo", "uv"];
pub const LINUX_PROVIDERS: [&str; 4] = ["cargo", "uv", "npm", "vscode"];
pub const PROVIDERS: [&str; 6] = ["brew_formula", "brew_cask", "cargo", "uv", "npm", "vscode"];
const WINDOWS_PROVIDERS_V1: [&str; 5] = ["cargo", "uv", "npm", "pip", "vscode"];
pub const WINDOWS_PROVIDERS: [&str; 6] = ["cargo", "uv", "npm", "pip", "vscode", "scoop"];

pub fn provider_kinds(platform: &str) -> Result<&'static [&'static str]> {
    match platform {
        "linux" => Ok(&LINUX_PROVIDERS),
        "macos" => Ok(&PROVIDERS),
        "windows" => Ok(&WINDOWS_PROVIDERS),
        _ => anyhow::bail!("Unsupported developer backup platform"),
    }
}
const INVENTORY: &str = "Inventory only: tool binaries, credentials, configuration, source code and virtual environments are not included.";
const LOCATIONS: &str =
    "Only supported standard installations are inspected; unavailable does not prove uninstalled.";
const PYTHON_SCOPE: &str = "Pip captures distributions visible to one selected registered standard CPython interpreter; other interpreters, virtual environments and editable projects are not backed up.";
const PARTIAL: &str =
    "Some providers were not completely captured; their entries are not a complete environment.";
const COMPLETE: &str = "Collected installed package identities and versions.";
const UNAVAILABLE: &str = "Tool not found in supported locations.";
const BREW_UNAVAILABLE: &str =
    "Homebrew or its required local runtime is unavailable in supported locations.";
const FAILED: &str = "Command failed; package list was not captured.";
const TIMED_OUT: &str = "Command timed out; package list was not captured.";
const INVALID: &str = "Command output was invalid; package list was not captured.";
const CAPTURE_FAILED: &str = "Command could not be started or fully captured.";
const OMITTED: &str =
    "Some entries were omitted because their identities or versions are unsupported.";
pub(crate) const MAX_PACKAGES: usize = 10_000;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Snapshot {
    pub schema_version: u32,
    /// UTC Unix seconds, independent of locale and the current time zone.
    pub captured_at: String,
    pub platform: String,
    pub providers: Vec<ProviderSnapshot>,
    pub warnings: Vec<String>,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ProviderSnapshot {
    pub kind: String,
    /// complete, unavailable or failed. An empty unavailable/failed list proves nothing.
    pub status: String,
    pub packages: Vec<Package>,
    pub detail: String,
}
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Package {
    pub name: String,
    /// Homebrew can have multiple installed versions, joined with commas.
    pub version: String,
}

#[cfg(target_os = "macos")]
pub(crate) fn homebrew_program() -> Option<std::path::PathBuf> {
    ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"]
        .into_iter()
        .map(std::path::PathBuf::from)
        .find(|path| path.is_file() && capture::brew_runtime_ready(path))
}
#[cfg(target_os = "macos")]
pub(crate) fn uv_program() -> Result<std::path::PathBuf> {
    let home = std::env::var_os("HOME")
        .map(std::path::PathBuf::from)
        .context("macOS home directory is unavailable")?;
    capture::uv_program(&home).context("uv was not found in supported standard locations")
}
#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn uv_program() -> Result<std::path::PathBuf> {
    crate::process::standard_tool("uv")
}
#[cfg(windows)]
pub(crate) fn uv_program() -> Result<std::path::PathBuf> {
    Ok(crate::windows::developer_tool("uv")?.program)
}

#[cfg(any(windows, target_os = "linux", test))]
#[derive(Debug)]
pub(crate) struct MissingProvider;
#[cfg(any(windows, target_os = "linux", test))]
impl std::fmt::Display for MissingProvider {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Tool not found in supported locations")
    }
}
#[cfg(any(windows, target_os = "linux", test))]
impl std::error::Error for MissingProvider {}

pub(crate) fn vscode_cli_paths() -> Result<(std::path::PathBuf, std::path::PathBuf)> {
    #[cfg(target_os = "macos")]
    {
        capture::vscode_cli_paths(&crate::process::user_home()?)
            .context("Install stable Visual Studio Code in /Applications or ~/Applications first")
    }
    #[cfg(target_os = "linux")]
    {
        capture::linux_vscode_paths(&crate::process::user_home()?)?
            .context("Install stable VS Code in ~/.local/share/code or /usr/share/code first")
    }
    #[cfg(windows)]
    {
        let tool = crate::windows::developer_tool("vscode")?;
        Ok((
            tool.program,
            tool.vscode_cli.context("Missing VS Code CLI")?,
        ))
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    anyhow::bail!("Unsupported VS Code host")
}

pub fn collect(cancel: Arc<AtomicBool>) -> Result<Snapshot> {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    {
        capture::collect(cancel)
    }
    #[cfg(windows)]
    {
        windows_capture::collect(cancel)
    }
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = cancel;
        anyhow::bail!("Unsupported developer environment inventory host");
    }
}
/// Check the entire provider response before treating a selected tool
/// as absent. A CLI, terminal tree or progress line is not an inventory.
pub fn installed_developer(kind: &str, wanted: &str, stdout: &str) -> Result<bool> {
    if kind == "pip" {
        let id = crate::normalize_pip_id(wanted).context("Invalid Pip identity")?;
        return pip::listed(stdout, &id);
    }
    ensure!(
        crate::developer_ids::valid(kind, wanted),
        "Invalid developer package identity"
    );
    match kind {
        "cargo" => Ok(crate::cargo_tools::parse_inventory(stdout)?
            .iter()
            .any(|item| item.name == wanted)),
        "uv" => {
            let id = crate::normalize_pip_id(wanted).context("Invalid uv tool identity")?;
            Ok(parse_uv_output(stdout)?
                .iter()
                .any(|item| crate::normalize_pip_id(&item.name).as_ref() == Some(&id)))
        }
        "vscode" => Ok(crate::vscode_tools::parse_inventory(stdout)?
            .iter()
            .any(|p| p.name.eq_ignore_ascii_case(wanted))),
        _ => anyhow::bail!("Unsupported command inventory provider"),
    }
}

/// npm also requires proof of the exact queried global root.
pub fn installed_npm(wanted: &str, stdout: &str, prefix: &str) -> Result<bool> {
    ensure!(valid_name("npm", wanted), "Invalid npm identity");
    Ok(
        crate::npm_tools::parse_inventory(stdout, std::path::Path::new(prefix))?
            .iter()
            .any(|p| p.name == wanted),
    )
}

pub(crate) fn parse_uv_output(text: &str) -> Result<Vec<Package>> {
    let (packages, omitted) = capture::parse_packages("uv", text, None)?;
    ensure!(!omitted, "Incomplete uv tool inventory");
    Ok(packages)
}

pub(crate) fn valid_name(kind: &str, value: &str) -> bool {
    if kind == "scoop" {
        scoop::valid_name(value)
    } else if matches!(kind, "brew_formula" | "brew_cask") {
        !value.is_empty()
            && value.len() <= 128
            && value.as_bytes()[0].is_ascii_alphanumeric()
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"-_.@+".contains(&b))
    } else {
        crate::developer_ids::valid(kind, value)
    }
}
fn identity_key(kind: &str, name: &str) -> String {
    if matches!(kind, "uv" | "pip") {
        crate::normalize_pip_id(name).unwrap_or_else(|| name.to_ascii_lowercase())
    } else {
        name.to_ascii_lowercase()
    }
}
pub(crate) fn valid_version(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".,_+~-".contains(&b))
        && (value.bytes().any(|b| b.is_ascii_digit())
            || value.strip_prefix("HEAD-").is_some_and(|commit| {
                !commit.is_empty() && commit.bytes().all(|b| b.is_ascii_hexdigit())
            }))
}

pub(crate) fn npm_cli_paths() -> Result<(std::path::PathBuf, std::path::PathBuf, std::path::PathBuf)>
{
    #[cfg(target_os = "macos")]
    {
        capture::npm_cli_paths().context("Install Node.js and npm with Homebrew first")
    }
    #[cfg(target_os = "linux")]
    {
        capture::linux_npm_paths(&crate::process::user_home()?)?
            .context("Install Node.js and npm in a supported standard location first")
    }
    #[cfg(windows)]
    {
        let tool = crate::windows::developer_tool("npm")?;
        Ok((
            tool.program,
            tool.npm_cli.context("Missing npm CLI")?,
            tool.npm_prefix.context("Missing npm prefix")?,
        ))
    }
    #[cfg(not(any(target_os = "macos", windows, target_os = "linux")))]
    anyhow::bail!("Unsupported npm host")
}

pub fn validate(snapshot: &Snapshot) -> Result<()> {
    let expected_providers = match (snapshot.platform.as_str(), snapshot.schema_version) {
        ("linux", 1) => &LINUX_PROVIDERS_V1[..],
        ("linux", 2) => &LINUX_PROVIDERS[..],
        ("macos", 1) => &PROVIDERS[..],
        ("windows", 1) => &WINDOWS_PROVIDERS_V1[..],
        ("windows", 2) => &WINDOWS_PROVIDERS[..],
        _ => anyhow::bail!("Unsupported developer backup schema or platform"),
    };
    ensure!(
        !snapshot.captured_at.is_empty()
            && snapshot.captured_at.len() <= 20
            && snapshot.captured_at.bytes().all(|b| b.is_ascii_digit())
            && snapshot.captured_at.parse::<u64>().is_ok(),
        "Invalid UTC Unix timestamp"
    );
    ensure!(
        snapshot.providers.len() == expected_providers.len(),
        "Backup must describe every provider for its platform"
    );
    let mut providers = BTreeSet::new();
    let mut count = 0usize;
    for provider in &snapshot.providers {
        ensure!(
            expected_providers.contains(&provider.kind.as_str())
                && providers.insert(&provider.kind),
            "Unknown or duplicate backup provider"
        );
        let details: &[&str] = match provider.status.as_str() {
            "complete" => &[COMPLETE],
            "partial" if provider.kind == "scoop" => &[OMITTED],
            "unavailable" => &[UNAVAILABLE, BREW_UNAVAILABLE],
            "failed" => &[FAILED, TIMED_OUT, INVALID, CAPTURE_FAILED, OMITTED],
            _ => anyhow::bail!("Invalid backup provider status"),
        };
        ensure!(
            details.contains(&provider.detail.as_str()),
            "Invalid backup detail"
        );
        ensure!(
            provider.status == "complete"
                || provider.detail == OMITTED
                || provider.packages.is_empty(),
            "Incomplete provider cannot claim a complete package list"
        );
        ensure!(
            provider.status != "partial" || !provider.packages.is_empty(),
            "Partial provider must include at least one retained package"
        );
        count = count
            .checked_add(provider.packages.len())
            .context("Package count overflow")?;
        ensure!(count <= MAX_PACKAGES, "Backup exceeds package count limit");
        let mut packages = BTreeSet::new();
        for package in &provider.packages {
            let valid = if provider.kind == "scoop" {
                scoop::valid_identity(&package.name, &package.version)
            } else {
                valid_name(&provider.kind, &package.name) && valid_version(&package.version)
            };
            ensure!(valid, "Invalid backup package identity or version");
            ensure!(
                packages.insert(identity_key(&provider.kind, &package.name)),
                "Duplicate backup package identity"
            );
        }
    }
    ensure!(snapshot.warnings.len() <= 4, "Too many backup warnings");
    let mut warnings = BTreeSet::new();
    for warning in &snapshot.warnings {
        ensure!(
            ([INVENTORY, LOCATIONS, PARTIAL].contains(&warning.as_str())
                || (snapshot.platform == "windows" && warning == PYTHON_SCOPE))
                && warnings.insert(warning),
            "Unknown or duplicate backup warning"
        );
    }
    ensure!(
        serde_json::to_vec(snapshot)?.len() as u64 <= studio_core::MAX_INPUT_BYTES,
        "Backup exceeds 1 MiB limit"
    );
    Ok(())
}
pub fn save(snapshot: &Snapshot, path: &Path) -> Result<()> {
    validate(snapshot)?;
    studio_core::export_document(snapshot, path)
}
pub fn load(path: &Path) -> Result<Snapshot> {
    let bytes = studio_core::input::read_regular(path, studio_core::MAX_INPUT_BYTES)
        .context("Read developer backup within the 1 MiB limit")?;
    parse(&bytes)
}
fn parse(bytes: &[u8]) -> Result<Snapshot> {
    ensure!(
        bytes.len() as u64 <= studio_core::MAX_INPUT_BYTES,
        "Backup exceeds 1 MiB limit"
    );
    let snapshot: Snapshot =
        studio_core::json::decode(bytes).context("Invalid developer backup JSON")?;
    validate(&snapshot)?;
    Ok(snapshot)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use std::sync::atomic::{AtomicU64, Ordering};

    fn sample() -> Snapshot {
        Snapshot {
            schema_version: 1,
            captured_at: "1792720000".into(),
            platform: "macos".into(),
            providers: PROVIDERS
                .iter()
                .map(|kind| ProviderSnapshot {
                    kind: (*kind).into(),
                    status: "unavailable".into(),
                    packages: vec![],
                    detail: UNAVAILABLE.into(),
                })
                .collect(),
            warnings: vec![INVENTORY.into(), LOCATIONS.into(), PARTIAL.into()],
        }
    }
    #[test]
    fn strict_document_rejects_duplicates_unknown_schema_and_private_fields() {
        let sample = sample();
        let text = serde_json::to_string(&sample).unwrap();
        assert_eq!(parse(text.as_bytes()).unwrap(), sample);
        assert!(
            parse(
                text.replacen(
                    "\"schema_version\":1",
                    "\"schema_version\":1,\"schema_version\":1",
                    1
                )
                .as_bytes()
            )
            .is_err()
        );
        assert!(
            parse(
                text.replacen("\"schema_version\":1", "\"schema_version\":2", 1)
                    .as_bytes()
            )
            .is_err()
        );
        assert!(
            parse(
                text.replacen(
                    "\"platform\":\"macos\"",
                    "\"platform\":\"macos\",\"home\":\"/private\"",
                    1
                )
                .as_bytes()
            )
            .is_err()
        );
        let mut invalid = sample.clone();
        invalid.providers[0].status = "complete".into();
        invalid.providers[0].detail = COMPLETE.into();
        invalid.providers[0].packages = vec![
            Package {
                name: "rust".into(),
                version: "1.91.0".into(),
            },
            Package {
                name: "rust".into(),
                version: "1.90.0".into(),
            },
        ];
        assert!(validate(&invalid).is_err());
        invalid.providers[0].packages.pop();
        invalid.providers[0].detail = "/private/user/token".into();
        assert!(validate(&invalid).is_err());
        assert!(!valid_name("brew_formula", "private/tap/tool"));
        assert!(!valid_version("1.0 (/private/home)"));
        assert!(valid_version("HEAD-deadbeef"));
        assert!(!valid_version("HEAD-"));
    }
    #[test]
    fn platform_provider_contracts_preserve_macos_and_reject_cross_platform_lists() {
        let mut windows = sample();
        windows.schema_version = 2;
        windows.platform = "windows".into();
        windows.providers = WINDOWS_PROVIDERS
            .iter()
            .map(|kind| ProviderSnapshot {
                kind: (*kind).into(),
                status: "unavailable".into(),
                packages: vec![],
                detail: UNAVAILABLE.into(),
            })
            .collect();
        assert_eq!(provider_kinds("windows").unwrap(), WINDOWS_PROVIDERS);
        assert_eq!(provider_kinds("macos").unwrap(), PROVIDERS);
        assert_eq!(provider_kinds("linux").unwrap(), LINUX_PROVIDERS);
        assert!(provider_kinds("unknown").is_err());
        let mut linux = windows.clone();
        linux.platform = "linux".into();
        linux.schema_version = 1;
        assert!(validate(&linux).is_err());
        linux
            .providers
            .retain(|entry| LINUX_PROVIDERS.contains(&entry.kind.as_str()));
        assert!(validate(&linux).is_err());
        linux.schema_version = 2;
        assert_eq!(parse(&serde_json::to_vec(&linux).unwrap()).unwrap(), linux);
        linux
            .providers
            .retain(|p| LINUX_PROVIDERS_V1.contains(&p.kind.as_str()));
        assert!(validate(&linux).is_err());
        linux.schema_version = 1;
        assert_eq!(parse(&serde_json::to_vec(&linux).unwrap()).unwrap(), linux);
        linux.providers.pop();
        assert!(validate(&linux).is_err());
        assert_eq!(
            parse(&serde_json::to_vec(&windows).unwrap()).unwrap(),
            windows
        );

        let mut legacy_windows = sample();
        legacy_windows.platform = "windows".into();
        legacy_windows.providers = WINDOWS_PROVIDERS_V1
            .iter()
            .map(|kind| ProviderSnapshot {
                kind: (*kind).into(),
                status: "unavailable".into(),
                packages: vec![],
                detail: UNAVAILABLE.into(),
            })
            .collect();
        assert!(validate(&legacy_windows).is_ok());

        let mut partial = windows.clone();
        {
            let scoop = partial
                .providers
                .iter_mut()
                .find(|provider| provider.kind == "scoop")
                .unwrap();
            scoop.status = "partial".into();
            scoop.detail = OMITTED.into();
            scoop.packages = vec![Package {
                name: "main/7zip".into(),
                version: "nightly".into(),
            }];
        }
        assert!(validate(&partial).is_ok());
        let mut invalid_partial = partial.clone();
        invalid_partial.providers[0].status = "partial".into();
        invalid_partial.providers[0].detail = OMITTED.into();
        invalid_partial.providers[0].packages = vec![Package {
            name: "ripgrep".into(),
            version: "15.0.0".into(),
        }];
        assert!(validate(&invalid_partial).is_err());

        windows.providers[0].kind = "brew_formula".into();
        assert!(validate(&windows).is_err());
        let mut mac = sample();
        mac.providers[0].kind = "pip".into();
        assert!(validate(&mac).is_err());
        assert!(validate(&sample()).is_ok());
    }
    #[test]
    fn atomic_save_load_never_overwrites_or_follows_destination_links() {
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "ltsc-backup-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let path = dir.join("backup.json");
        let sample = sample();
        save(&sample, &path).unwrap();
        assert_eq!(load(&path).unwrap(), sample);
        assert!(save(&sample, &path).is_err());
        let before = fs::read(&path).unwrap();
        #[cfg(unix)]
        {
            let link = dir.join("linked.json");
            std::os::unix::fs::symlink(&path, &link).unwrap();
            assert!(load(&link).is_err());
            assert!(save(&sample, &link).is_err());
            assert_eq!(fs::read(&path).unwrap(), before);
        }
        #[cfg(not(unix))]
        assert!(!before.is_empty());
        fs::remove_dir_all(dir).unwrap();
    }
}
