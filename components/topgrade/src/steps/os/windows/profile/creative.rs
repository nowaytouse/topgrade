use super::super::dotnetup::signature::verify_publisher;
use super::{backup_directory, env_path, field, python::optional, read_json, sha, state};
use color_eyre::eyre::{Context, Result, ensure, eyre};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    fs,
    os::windows::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    time::Duration,
};
use windows_registry::{CURRENT_USER, LOCAL_MACHINE};

use crate::{command::CommandExt, execution_context::RunType};
mod win32;
const KDE: &str = "K Desktop Environment e.V.";
const MICROSOFT: &str = "Microsoft Corporation";
use crate::maintenance::{https, krita as kde};
const RELEASES: &str = "https://github.com/microsoft/PowerToys/releases";

fn page(url: &str) -> Result<String> {
    ensure!(
        studio_core::network::trusted_https(url, &["api.github.com", "github.com"]),
        "Unexpected release page"
    );
    crate::ctrlc::check()?;
    let client = https::client(Duration::from_secs(40), &[])?;
    Ok(String::from_utf8(https::bytes(
        client.get(url).send(),
        8 * 1024 * 1024,
    )?)?)
}

fn download(url: &str, hosts: &'static [&'static str], file: &mut fs::File) -> Result<()> {
    const MAX_INSTALLER: u64 = 1_500_000_000;
    ensure!(
        studio_core::network::trusted_https(url, hosts),
        "Unexpected installer URL"
    );
    ensure!(file.metadata()?.len() == 0, "Release staging file is not empty");
    let client = https::client(Duration::from_secs(900), hosts)?;
    // The retry budget ends before the first byte is written.
    let response = https::retry_read(
        || https::checked(client.get(url).send(), MAX_INSTALLER),
        crate::ctrlc::backoff,
    )?;
    https::copy_response(response, file, MAX_INSTALLER)?;
    file.sync_all()?;
    Ok(())
}

pub(super) fn krita_running() -> Result<bool> {
    let mut system = sysinfo::System::new()?;
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::nothing(),
    );
    Ok(system
        .processes()
        .values()
        .any(|p| p.name().eq_ignore_ascii_case("krita.exe")))
}
pub(super) fn krita_closed() -> Result<()> {
    ensure!(!krita_running()?, "Save and close Krita before updating");
    Ok(())
}
pub(super) fn plain(path: &Path) -> Result<()> {
    ensure!(
        fs::symlink_metadata(path)?.file_attributes() & 0x400 == 0,
        "Refusing a redirected application or resource path"
    );
    Ok(())
}
fn staging() -> Result<PathBuf> {
    let base = if Path::new(r"D:\").is_dir() {
        PathBuf::from(r"D:\Maintenance-Staging")
    } else {
        env_path("LOCALAPPDATA")?.join("Topgrade").join("Maintenance-Staging")
    };
    for path in [&base, &base.join("KritaNext-Installers")] {
        fs::create_dir_all(path)?;
        plain(path)?;
    }
    Ok(base.join("KritaNext-Installers"))
}
pub(super) fn verified_krita() -> Result<PathBuf> {
    let root = env_path("ProgramFiles")?.join("Krita (x64)");
    let installed = LOCAL_MACHINE
        .options()
        .read()
        .wow64_64()
        .open(r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\Krita_x64")?
        .get_string("InstallLocation")?;
    ensure!(
        fs::canonicalize(installed)? == fs::canonicalize(&root)?,
        "Unexpected machine-wide Krita installation"
    );
    let exe = root.join("bin/krita.exe");
    verify_publisher(&exe, KDE)?;
    Ok(root)
}
fn stage_krita(
    setup: &Path,
    fetch: impl FnOnce(&mut fs::File) -> Result<()>,
    verify: impl Fn(&Path) -> Result<()>,
) -> Result<(fs::File, String)> {
    let stage = setup.parent().ok_or_else(|| eyre!("Missing Krita staging directory"))?;
    plain(stage)?;
    // Cached signed binaries can be from a different KDE build. Compare to
    // the exact selected URL before allowing an existing package to run.
    use std::io::Seek;
    let temp = tempfile::Builder::new().suffix(".exe").make_in(stage, |path| {
        fs::OpenOptions::new()
            .create_new(true)
            .read(true)
            .write(true)
            .share_mode(1)
            .open(path)
    })?;
    // This writer denies deletion on Windows. Close it before TempPath
    // cleanup even when fetching, rewinding or hashing fails.
    let (writer, tmp) = temp.into_parts();
    let expected = {
        let mut file = writer;
        fetch(&mut file)?;
        file.rewind()?;
        let size = file.metadata()?.len();
        ensure!((1..=1_500_000_000).contains(&size), "Invalid Krita installer size");
        studio_core::input::sha256(&file, size)?
    };
    plain(&tmp)?;
    verify(&tmp)?;
    ensure!(sha(&tmp)? == expected, "Downloaded Krita package changed");
    if !setup.try_exists()? {
        tmp.persist_noclobber(setup).map_err(|e| e.error)?;
    }
    plain(setup)?;
    let installer = studio_core::input::open(setup, 1_500_000_000, studio_core::input::Access::Snapshot)?;
    verify(setup)?;
    ensure!(
        sha(setup)? == expected,
        "Existing Krita installer differs from the selected package"
    );
    Ok((installer, expected))
}

pub(super) fn krita(state_root: &Path, mode: RunType, check: bool) -> Result<Value> {
    let root = verified_krita()?;
    let exe = root.join("bin/krita.exe");
    let before = win32::version(&exe, "ProductVersion")?;
    ensure!(!mode.dry(), "Preview cannot contact KDE");
    crate::ctrlc::check()?;
    let client = https::client(Duration::from_secs(40), kde::CDN_HOSTS)?;
    let body = https::bytes(client.get(kde::WINDOWS).send(), kde::MAX_LISTING)?;
    let release = kde::listing(std::str::from_utf8(&body)?, kde::WINDOWS)?
        .pop()
        .expect("one Windows installer");
    let pending = kde::windows_update(&before, &release, |url| {
        crate::ctrlc::check()?;
        let web = https::client(Duration::from_secs(25), &[])?;
        https::bytes(web.get(url).send(), 32 * 1024)
    })?;
    let mut report = json!({"before":before,"selected_build":release.sha,"official_url":release.url,"status":"Current","changed":false});
    if !pending {
        crate::summary::verified("Krita", &before, &before);
        return Ok(report);
    }
    if check {
        report["status"] = json!("UpdateAvailable");
        return Ok(report);
    }
    krita_closed()?;
    let prior = sha(&exe)?;
    let stage = staging()?;
    let setup = stage.join(&release.name);
    let (_installer, expected) = stage_krita(
        &setup,
        |file| download(&release.url, kde::CDN_HOSTS, file),
        |path| verify_publisher(path, KDE),
    )?;
    report["installer_sha256"] = json!(expected);
    let backup = backup_directory(state_root, "KritaNext-before-")?;
    let mut prefs = Vec::new();
    for path in [
        env_path("LOCALAPPDATA")?.join("kritarc"),
        env_path("LOCALAPPDATA")?.join("kritadisplayrc"),
        env_path("APPDATA")?.join("krita/KRITA_RESOURCE_VERSION"),
    ] {
        if path.try_exists()? {
            let hash = sha(&path)?;
            let copy = backup.join(path.file_name().unwrap());
            fs::copy(&path, &copy)?;
            ensure!(sha(&copy)? == hash, "Preference backup changed");
            prefs.push((path, hash));
        }
    }
    krita_closed()?;
    ensure!(
        verified_krita()? == root && win32::version(&exe, "ProductVersion")? == before && sha(&exe)? == prior,
        "Krita changed during download"
    );
    for (path, hash) in &prefs {
        ensure!(sha(path)? == *hash, "Krita preferences changed before installation");
    }
    crate::ctrlc::check()?;
    win32::elevated_krita(&setup, &root)?;
    verify_publisher(&exe, KDE)?;
    let after = win32::version(&exe, "ProductVersion")?;
    ensure!(
        !kde::windows_update(&after, &release, |url| {
            crate::ctrlc::check()?;
            let web = https::client(Duration::from_secs(25), &[])?;
            https::bytes(web.get(url).send(), 32 * 1024)
        })?,
        "Installed Krita differs from selected KDE build"
    );
    for (path, hash) in &prefs {
        ensure!(
            sha(path)? == *hash,
            "Krita preferences changed; backup at {}",
            backup.display()
        );
    }
    retire_krita_backup(&backup, &prefs)?;
    crate::summary::verified("Krita", &before, &after);
    report["after"] = json!(after);
    report["installer_retained"] = json!(setup);
    report["changed"] = json!(true);
    report["status"] = json!("Updated");
    Ok(report)
}

fn retire_krita_backup(backup: &Path, prefs: &[(PathBuf, String)]) -> Result<()> {
    plain(backup)?;
    ensure!(
        fs::symlink_metadata(backup)?.file_type().is_dir(),
        "Backup directory changed at {}",
        backup.display()
    );
    let entries = fs::read_dir(backup)?.collect::<std::io::Result<Vec<_>>>()?;
    ensure!(
        entries.len() == prefs.len(),
        "Unexpected content in backup at {}",
        backup.display()
    );
    for entry in &entries {
        let path = entry.path();
        plain(&path)?;
        let expected = prefs
            .iter()
            .find(|(original, _)| original.file_name() == path.file_name());
        let (_, hash) = expected.ok_or_else(|| eyre!("Unexpected content in backup at {}", backup.display()))?;
        ensure!(
            entry.file_type()?.is_file() && sha(&path)? == *hash,
            "Backup changed at {}",
            path.display()
        );
    }
    for entry in entries {
        fs::remove_file(entry.path())?;
    }
    fs::remove_dir(backup)?;
    Ok(())
}

#[test]
fn krita_backup_retirement_preserves_unexpected_content() -> Result<()> {
    let dir = tempfile::tempdir()?;
    let backup = dir.path().join("backup");
    fs::create_dir(&backup)?;
    let copy = backup.join("kritarc");
    fs::write(&copy, b"original")?;
    let prefs = vec![(PathBuf::from("kritarc"), sha(&copy)?)];
    fs::write(backup.join("extra"), b"keep")?;
    assert!(retire_krita_backup(&backup, &prefs).is_err());
    assert!(copy.exists());
    fs::remove_file(backup.join("extra"))?;
    fs::write(&copy, b"changed")?;
    assert!(retire_krita_backup(&backup, &prefs).is_err());
    assert!(copy.exists());
    fs::write(&copy, b"original")?;
    retire_krita_backup(&backup, &prefs)?;
    assert!(!backup.exists());
    Ok(())
}

fn numbers(s: &str) -> Result<[u32; 4]> {
    let parts = crate::revision::version_numbers(s)?;
    ensure!((3..=4).contains(&parts.len()), "Invalid release version {s}");
    let mut result = [0; 4];
    result[..parts.len()].copy_from_slice(&parts);
    Ok(result)
}
struct Release {
    version: [u32; 4],
    name: String,
    url: String,
    hash: String,
}
fn release(tag: &str, name: &str, checksum_text: &str) -> Result<Release> {
    let ver = Regex::new(r"^PowerToysUserSetup-(\d+\.\d+\.\d+\.\d+)-x64\.exe$")?;
    let caps = ver
        .captures(name)
        .ok_or_else(|| eyre!("Unexpected per-user x64 filename"))?;
    let text = tag.strip_prefix('v').ok_or_else(|| eyre!("Unexpected release tag"))?;
    let published = numbers(text)?;
    let file_version = numbers(&caps[1])?;
    ensure!(
        published[..3] == file_version[..3] && (text.matches('.').count() == 2 || published == file_version),
        "PowerToys installer version disagrees with its release tag"
    );
    let hashes = Regex::new(r"(?i)\b[0-9a-f]{64}\b")?
        .find_iter(checksum_text)
        .map(|h| h.as_str().to_ascii_lowercase())
        .collect::<std::collections::BTreeSet<_>>();
    ensure!(hashes.len() == 1, "Missing or ambiguous PowerToys installer checksum");
    Ok(Release {
        version: file_version,
        name: name.into(),
        url: format!("{RELEASES}/download/{tag}/{name}"),
        hash: hashes.into_iter().next().unwrap(),
    })
}
#[derive(Debug)]
struct PowerToysApiLimit;

impl std::fmt::Display for PowerToysApiLimit {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("GitHub's public core API quota is exhausted")
    }
}

impl std::error::Error for PowerToysApiLimit {}

fn api_core_quota_exhausted(status: reqwest::StatusCode, headers: &reqwest::header::HeaderMap) -> bool {
    let one = |key: &str, value: &str| {
        let mut values = headers.get_all(key).iter();
        values.next().and_then(|v| v.to_str().ok()) == Some(value) && values.next().is_none()
    };
    let mut resets = headers.get_all("x-ratelimit-reset").iter();
    let primary_reset = resets
        .next()
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.parse::<u64>().ok())
        .is_some_and(|v| v > 0)
        && resets.next().is_none();
    status == reqwest::StatusCode::FORBIDDEN
        && primary_reset
        && one("x-ratelimit-remaining", "0")
        && one("x-ratelimit-resource", "core")
        && !headers.contains_key(reqwest::header::RETRY_AFTER)
        && !headers.contains_key(reqwest::header::WWW_AUTHENTICATE)
        && !headers.contains_key(reqwest::header::LOCATION)
        && !headers.contains_key(reqwest::header::CONTENT_RANGE)
        && !headers.contains_key("x-github-otp")
}

fn api_release() -> Result<Release> {
    crate::ctrlc::check()?;
    let client = https::client(Duration::from_secs(40), &[])?;
    let response = client
        .get("https://api.github.com/repos/microsoft/PowerToys/releases?per_page=20")
        .send()?;
    crate::ctrlc::check()?;
    if api_core_quota_exhausted(response.status(), response.headers()) {
        return Err(PowerToysApiLimit.into());
    }
    let data: Vec<Value> = crate::strict_json::decode(&https::bytes(Ok(response), 8 * 1024 * 1024)?)?;
    let filename = Regex::new(r"^PowerToysUserSetup-(\d+\.\d+\.\d+\.\d+)-x64\.exe$")?;
    let mut candidates = crate::revision::Latest::default();
    for r in &data {
        if r["draft"] != false {
            continue;
        }
        for asset in r["assets"].as_array().ok_or_else(|| eyre!("Invalid release assets"))? {
            let name = field(asset, "name")?;
            if let Some(c) = filename.captures(name) {
                candidates.consider(numbers(&c[1])?, (r, asset, name), |_, _| false);
            }
        }
    }
    let (_, (r, asset, name)) = candidates
        .finish()
        .wrap_err("Ambiguous PowerToys release")?
        .ok_or_else(|| eyre!("Missing official Windows release"))?;
    let rows = field(r, "body")?
        .lines()
        .filter(|line| line.contains(name))
        .collect::<Vec<_>>()
        .join("\n");
    let selected = release(field(r, "tag_name")?, name, &rows)?;
    ensure!(
        field(asset, "browser_download_url")? == selected.url,
        "Unexpected PowerToys asset URL"
    );
    // Older releases have no API digest. The independent checksum in
    // the release notes is always mandatory, also for the HTML fallback.
    if !asset["digest"].is_null() {
        let (_, digest) = studio_core::https::github_asset(asset, &selected.url, 1_500_000_000)?;
        ensure!(
            digest == selected.hash,
            "PowerToys release and asset checksums disagree"
        );
    }
    Ok(selected)
}
fn latest_html_tag(html: &str) -> Result<&str> {
    let tags = Regex::new(r#"/microsoft/PowerToys/releases/tag/(v\d+\.\d+\.\d+(?:\.\d+)?)["'/?#]"#)?;
    let mut versions = crate::revision::Latest::default();
    for c in tags.captures_iter(html) {
        let tag = c.get(1).expect("matched release tag").as_str();
        versions.consider(numbers(&tag[1..])?, tag, PartialEq::eq);
    }
    Ok(versions
        .finish()
        .wrap_err("Ambiguous PowerToys release tags")?
        .ok_or_else(|| eyre!("No numeric PowerToys release tag"))?
        .1)
}
fn html_release() -> Result<Release> {
    let listing = page(RELEASES)?;
    let tag = latest_html_tag(&listing)?;
    let html = page(&format!("{RELEASES}/tag/{tag}"))?;
    let names = Regex::new(r"PowerToysUserSetup-\d+\.\d+\.\d+\.\d+-x64\.exe")?;
    let rows = Regex::new(r"(?is)<tr\b[^>]*>.*?</tr>")?
        .find_iter(&html)
        .filter(|r| names.is_match(r.as_str()))
        .collect::<Vec<_>>();
    ensure!(rows.len() == 1, "Ambiguous PowerToys checksum table");
    let row = rows[0].as_str();
    release(tag, names.find(row).unwrap().as_str(), row)
}
#[test]
fn only_explicit_public_core_quota_exhaustion_allows_the_special_fallback() {
    use reqwest::{StatusCode, header::HeaderMap};
    let mut h = HeaderMap::new();
    assert!(!api_core_quota_exhausted(StatusCode::FORBIDDEN, &h));
    h.insert("x-ratelimit-remaining", "0".parse().unwrap());
    h.insert("x-ratelimit-resource", "core".parse().unwrap());
    assert!(!api_core_quota_exhausted(StatusCode::FORBIDDEN, &h));
    h.insert("x-ratelimit-reset", "1798565178".parse().unwrap());
    assert!(api_core_quota_exhausted(StatusCode::FORBIDDEN, &h));
    assert!(!api_core_quota_exhausted(StatusCode::UNAUTHORIZED, &h));
    h.insert("retry-after", "60".parse().unwrap());
    assert!(!api_core_quota_exhausted(StatusCode::FORBIDDEN, &h));
    h.remove("retry-after");
    h.insert("www-authenticate", "Basic".parse().unwrap());
    assert!(!api_core_quota_exhausted(StatusCode::FORBIDDEN, &h));
    h.remove("www-authenticate");
    h.append("x-ratelimit-remaining", "1".parse().unwrap());
    assert!(!api_core_quota_exhausted(StatusCode::FORBIDDEN, &h));
}

#[test]
fn html_listing_cannot_select_between_distinct_top_tags() -> Result<()> {
    let html =
        |a: &str, b: &str| format!("/microsoft/PowerToys/releases/tag/{a}/ /microsoft/PowerToys/releases/tag/{b}/");
    assert_eq!(latest_html_tag(&html("v1.10.0", "v1.9.0"))?, "v1.10.0");
    assert_eq!(latest_html_tag(&html("v1.10.0", "v1.10.0"))?, "v1.10.0");
    assert!(latest_html_tag(&html("v1.10.0", "v1.10.0.0")).is_err());
    assert!(latest_html_tag(&html("v1.010.0", "v1.10.0")).is_err());
    Ok(())
}
fn backup_powertoys(root: &Path, original: &[u8]) -> Result<PathBuf> {
    let backup = backup_directory(root, "PowerToys-before-")?;
    state::publish(&backup.join("settings.json"), original, false)?;
    Ok(backup)
}

#[test]
fn powertoys_recovery_keeps_each_run_and_never_reuses_an_installer_log() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let first = backup_powertoys(root, b"{ }\r\n")?;
    fs::write(first.join("installer.log"), b"first")?;
    let next = backup_powertoys(root, b"{}")?;
    assert_ne!(first, next);
    assert!(next.starts_with(root.join("rollback")));
    assert_eq!(fs::read(first.join("settings.json"))?, b"{ }\r\n");
    assert_eq!(fs::read(first.join("installer.log"))?, b"first");
    assert_eq!(fs::read(next.join("settings.json"))?, b"{}");
    assert!(!next.join("installer.log").try_exists()?);
    Ok(())
}

pub(super) fn powertoys(root: &Path, mode: RunType, check: bool) -> Result<Value> {
    let local = env_path("LOCALAPPDATA")?;
    let exe = local.join("PowerToys/PowerToys.exe");
    let settings = local.join("Microsoft/PowerToys/settings.json");
    verify_publisher(&exe, MICROSOFT)?;
    let (original, before) = state::read_json_with_bytes(&settings)?;
    ensure!(
        before["include_prerelease_updates"] == true,
        "PowerToys preview updates are disabled"
    );
    for hive in [CURRENT_USER, LOCAL_MACHINE] {
        if let Some(key) = optional(hive.open(r"SOFTWARE\Policies\PowerToys"))? {
            ensure!(
                optional(key.get_u32("DisablePreviewUpdates"))? != Some(1),
                "PowerToys preview updates are disabled by policy"
            );
        }
    }
    let current = win32::version(&exe, "FileVersion")?;
    let (latest, metadata) = match api_release() {
        Ok(r) => (r, "GitHub API"),
        Err(err) if err.downcast_ref::<PowerToysApiLimit>().is_some() => (
            // No API retry or credential substitution. Use Microsoft's independent
            // public release notes, with the same tag, checksum and publisher gates.
            html_release().wrap_err("Public API quota exhausted; official release page unavailable")?,
            "GitHub HTML (API quota exhausted)",
        ),
        Err(err)
            if err.downcast_ref::<reqwest::Error>().is_some_and(|e| {
                e.is_timeout()
                    || e.is_connect()
                    || e.status()
                        .is_some_and(|s| s.is_server_error() || matches!(s.as_u16(), 403 | 404 | 408 | 429))
            }) && !crate::runner::transport_retry_blocked(&format!("{err:#}")) =>
        {
            (
                html_release().wrap_err_with(|| format!("API failed ({err:#}); official HTML fallback failed"))?,
                "GitHub HTML",
            )
        }
        Err(err) => return Err(err),
    };
    let pending = latest.version > numbers(&current)?;
    let mut report = json!({"status":if pending{"UpdateAvailable"}else{"Current"},"before":current,"release":latest.name,"metadata":metadata,"source":latest.url,"changed":false});
    if !pending || check {
        return Ok(report);
    }
    let backup = backup_powertoys(root, &original)?;
    report["backup_directory"] = json!(backup);
    let tmp = tempfile::tempdir()?;
    let setup = tmp.path().join(&latest.name);
    {
        let mut file = fs::File::create_new(&setup)?;
        download(&latest.url, https::GITHUB_ASSETS, &mut file)?;
    }
    let _installer = studio_core::input::open(&setup, 1_500_000_000, studio_core::input::Access::Snapshot)?;
    ensure!(sha(&setup)? == latest.hash, "PowerToys download checksum mismatch");
    verify_publisher(&setup, MICROSOFT)?;
    verify_publisher(&exe, MICROSOFT)?;
    ensure!(
        win32::version(&exe, "FileVersion")? == current && state::read_json_with_bytes(&settings)?.0 == original,
        "PowerToys changed during download"
    );
    crate::ctrlc::check()?;
    let rc = mode
        .execute(setup)
        .args(["/install", "/quiet", "/norestart", "/log"])
        .arg(backup.join("installer.log"))
        .output_checked_with(|o| {
            if matches!(o.status.code(), Some(0 | 3010)) {
                Ok(())
            } else {
                Err(())
            }
        })?
        .status;
    verify_publisher(&exe, MICROSOFT)?;
    let after = read_json(&settings)?;
    for key in [
        "startup",
        "run_elevated",
        "include_prerelease_updates",
        "download_updates_automatically",
        "enable_experimentation",
    ] {
        ensure!(before.get(key) == after.get(key), "PowerToys preference changed: {key}");
    }
    for (key, value) in before["enabled"]
        .as_object()
        .ok_or_else(|| eyre!("Missing module settings"))?
    {
        ensure!(
            after["enabled"].get(key) == Some(value),
            "PowerToys module preference changed: {key}"
        );
    }
    let installed = win32::version(&exe, "FileVersion")?;
    ensure!(
        numbers(&installed)? == latest.version,
        "PowerToys installed version differs from the release"
    );
    report["status"] = json!("Updated");
    report["after"] = json!(installed);
    report["changed"] = json!(true);
    report["reboot_required"] = json!(rc.code() == Some(3010));
    Ok(report)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn installer_identity_survives_staging_and_excludes_writers() -> Result<()> {
        use std::io::Write;
        let dir = tempfile::tempdir()?;
        let setup = dir.path().join("离线-setup.exe");
        let fetch = |file: &mut fs::File| -> Result<()> {
            file.write_all(b"current")?;
            Ok(())
        };
        for _ in 0..2 {
            let (guard, digest) = stage_krita(&setup, fetch, |path| {
                ensure!(fs::read(path)? == b"current", "Unexpected staged content");
                Ok(())
            })?;
            assert_eq!(sha(&setup)?, digest);
            assert!(fs::write(&setup, b"changed").is_err());
            drop(guard);
            assert_eq!(fs::read(&setup)?, b"current");
        }
        fs::write(&setup, b"older but also signed")?;
        assert!(stage_krita(&setup, fetch, |_| Ok(())).is_err());
        assert_eq!(fs::read(&setup)?, b"older but also signed");
        let other = dir.path().join("other-setup.exe");
        assert!(stage_krita(&other, fetch, |_| Err(eyre!("publisher rejected"))).is_err());
        assert!(!other.exists());
        assert!(
            stage_krita(&other, fetch, |path| {
                fs::write(path, b"changed after download")?;
                Ok(())
            })
            .is_err()
        );
        assert!(!other.exists());
        assert!(stage_krita(&other, |_| Ok(()), |_| Ok(())).is_err());
        assert!(
            stage_krita(
                &other,
                |file| {
                    file.write_all(b"partial")?;
                    Err(eyre!("connection lost"))
                },
                |_| panic!("Cannot verify incomplete bytes")
            )
            .is_err()
        );
        assert_eq!(fs::read_dir(dir.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn no_ambiguous_checksum_or_non_release_tags() {
        let name = "PowerToysUserSetup-1.2.3.4-x64.exe";
        assert!(release("v1.2.3", name, &"a".repeat(64)).is_ok());
        assert!(release("v1.2.3", name, &format!("{} {}", "a".repeat(64), "b".repeat(64))).is_err());
        assert!(release("v1.2.3/other", name, &"a".repeat(64)).is_err());
        assert!(release("v1.2.2", name, &"a".repeat(64)).is_err());
        assert!(release("v1.2.3.5", name, &"a".repeat(64)).is_err());
        assert!(release("v1.2.3.4", name, &"a".repeat(64)).is_ok());
    }
}
