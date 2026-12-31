use super::{field, output, read_json, scoop_root};
use crate::execution_context::{ExecutionContext, RunType};
use color_eyre::eyre::{Context, Result, ensure, eyre};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    env, fs,
    io::Seek,
    path::{Path, PathBuf},
    time::Duration,
};

fn version_key(app: &str, label: &str) -> Result<(Vec<u32>, u32)> {
    let pattern = if app == "nodejs-nightly" {
        r"^(\d+\.\d+\.\d+)-nightly(\d{8})[a-f0-9]+$"
    } else {
        r"^(\d+\.\d+\.\d+)-canary\.(\d+)\+[a-f0-9]+$"
    };
    let caps = Regex::new(pattern)?
        .captures(label)
        .ok_or_else(|| eyre!("Unknown {app} version: {label}"))?;
    Ok((crate::revision::version_numbers(&caps[1])?, caps[2].parse()?))
}
fn advance(app: &str, old: &str, new: &str, hash_changed: bool) -> Result<bool> {
    let a = version_key(app, old)?;
    let b = version_key(app, new)?;
    Ok(if old == new {
        hash_changed
    } else if app == "nodejs-nightly" {
        b.0 >= a.0 && b.1 >= a.1
    } else {
        b >= a
    })
}
fn bun_revision_matches(runtime: &str, installed: &str) -> bool {
    let Some((version, revision)) = installed.split_once('+') else {
        return false;
    };
    runtime.trim().split_once('+').is_some_and(|(actual, commit)| {
        actual == version
            && revision.len() >= 7
            && commit.bytes().all(|b| b.is_ascii_hexdigit())
            && commit.starts_with(revision)
    })
}

fn strings(v: &Value) -> Result<Vec<&str>> {
    if let Some(s) = v.as_str() {
        return Ok(vec![s]);
    }
    let a = v.as_array().ok_or_else(|| eyre!("Expected a list of strings"))?;
    ensure!(!a.is_empty(), "Empty manifest list");
    a.iter()
        .map(|v| v.as_str().ok_or_else(|| eyre!("Invalid manifest list entry")))
        .collect()
}
fn hashes(manifest: &Value, app: &str) -> Result<Vec<String>> {
    let info = &manifest["architecture"]["64bit"];
    let urls = strings(&info["url"])?;
    let hashes = strings(&info["hash"])?;
    let version = field(manifest, "version")?;
    version_key(app, version)?;
    ensure!(urls.len() == hashes.len(), "Missing {app} checksums");
    for (url, hash) in urls.iter().zip(&hashes) {
        let valid = if app == "nodejs-nightly" {
            *url == format!("https://nodejs.org/download/nightly/v{version}/node-v{version}-win-x64.7z")
        } else {
            matches!(
                *url,
                "https://github.com/oven-sh/bun/releases/download/canary/bun-windows-x64.zip"
                    | "https://github.com/oven-sh/bun/releases/download/canary/bun-windows-x64-baseline.zip"
            )
        };
        ensure!(
            valid && hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit()),
            "Unexpected {app} release source or checksum"
        );
    }
    Ok(hashes.into_iter().map(str::to_ascii_lowercase).collect())
}
fn scoop_cache(root: &Path) -> Result<PathBuf> {
    if let Some(path) = env::var_os("SCOOP_CACHE").filter(|s| !s.is_empty()) {
        return Ok(studio_core::input::configured_directory("SCOOP_CACHE", Some(path))?);
    }
    let mut config = root.join("config.json");
    if !config.try_exists()? {
        let home = match env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
            Some(path) => studio_core::input::configured_directory("XDG_CONFIG_HOME", Some(path))?,
            None => super::env_path("USERPROFILE")?.join(".config"),
        };
        config = home.join("scoop/config.json");
    }
    if config.try_exists()? {
        let value = read_json(&config)?;
        if let Some(path) = value
            .as_object()
            .and_then(|map| {
                map.iter()
                    .find(|(key, _)| key.eq_ignore_ascii_case("cache_path"))
                    .and_then(|(_, value)| value.as_str())
            })
            .filter(|path| !path.is_empty())
        {
            return Ok(studio_core::input::configured_directory(
                "Scoop cache_path",
                Some(path),
            )?);
        }
    }
    Ok(root.join("cache"))
}

fn bun_cache_path(cache: &Path, version: &str, url: &str) -> PathBuf {
    let key = format!("{:x}", Sha256::digest(url.as_bytes()));
    cache.join(format!("bun-canary#{version}#{}.zip", &key[..7]))
}

// The moving release may veto a download. It must never supply a replacement pin.
fn bun_sums() -> Result<String> {
    use crate::maintenance::https;
    let web = https::client(Duration::from_secs(15), https::GITHUB_ASSETS)?;
    let response = web
        .get("https://github.com/oven-sh/bun/releases/download/canary/SHASUMS256.txt")
        .send();
    Ok(String::from_utf8(https::bytes(response, 65536)?)?)
}

fn release_hash<'a>(sums: &'a str, name: &str) -> Result<&'a str> {
    let mut entries = sums.lines().filter_map(|line| {
        let mut fields = line.split_whitespace();
        let digest = fields.next()?;
        let file = fields.next()?;
        (file.strip_prefix('*').unwrap_or(file) == name && fields.next().is_none()).then_some(digest)
    });
    let digest = entries.next().ok_or_else(|| eyre!("Missing Bun checksum for {name}"))?;
    ensure!(
        entries.next().is_none() && digest.len() == 64 && digest.bytes().all(|b| b.is_ascii_hexdigit()),
        "Ambiguous or invalid Bun checksum for {name}"
    );
    Ok(digest)
}

fn bun_drift(cache: &Path, catalog: &Value, fetch: impl FnOnce() -> Result<String>) -> Result<Vec<String>> {
    let version = field(catalog, "version")?;
    let urls = strings(&catalog["architecture"]["64bit"]["url"])?;
    let mut missing = Vec::new();
    for (url, pin) in urls.into_iter().zip(hashes(catalog, "bun-canary")?) {
        let path = bun_cache_path(cache, version, url);
        if !path.try_exists()? || super::sha(&path)? != pin {
            missing.push((url.rsplit('/').next().unwrap_or_default(), pin));
        }
    }
    let mut drift = Vec::new();
    if !missing.is_empty() {
        let sums = fetch()?;
        for (name, pin) in missing {
            if !release_hash(&sums, name)?.eq_ignore_ascii_case(&pin) {
                drift.push(name.to_owned());
            }
        }
    }
    Ok(drift)
}

// When a newer candidate is pending, recover the installed pin from the local
// Versions history. Never accept an old manifest solely on the app's authority.
fn historical_pin(mode: RunType, root: &Path, before: &Value) -> Result<bool> {
    let bucket = root.join("buckets/versions");
    let program = crate::maintenance::dependencies::find_tool("git")?
        .ok_or_else(|| color_eyre::eyre::eyre!("Missing Git for bucket history verification"))?;
    let git = || {
        let mut cmd = crate::steps::git::scoped_executor(mode.execute(&program));
        cmd.arg("-C")
            .arg(&bucket)
            .args(crate::maintenance::dependencies::GIT_INSPECT)
            .arg("--no-lazy-fetch");
        cmd
    };
    let revisions = output(git().args(["log", "-16", "--format=%H", "HEAD", "--", "bucket/bun-canary.json"]))?;
    for rev in revisions.lines() {
        ensure!(
            matches!(rev.len(), 40 | 64) && rev.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid bucket revision"
        );
        let text = output(git().args(["show", &format!("{rev}:bucket/bun-canary.json")]))?;
        let past = crate::strict_json::parse(text.as_bytes())?;
        if past["version"] == before["version"] && past["architecture"]["64bit"] == before["architecture"]["64bit"] {
            return Ok(true);
        }
    }
    Ok(false)
}

// Scoop checks the version and hashes of a moving canary URL separately.
// Authenticate the ZIP before interpreting it; compare the member without extracting or executing it.
fn bun_archive_matches(cache: &Path, manifest: &Value, exe: &Path) -> Result<bool> {
    let version = field(manifest, "version")?;
    let checksums = hashes(manifest, "bun-canary")?;
    let urls = strings(&manifest["architecture"]["64bit"]["url"])?;
    let size = fs::metadata(exe)?.len();
    const LIMIT: u64 = 512 * 1024 * 1024;
    ensure!(size > 0 && size <= LIMIT, "Unexpected installed Bun executable size");
    let installed = super::sha(exe)?;
    let legacy_separators = Regex::new(r"[^\w.\-]+")?;
    for (url, checksum) in urls.into_iter().zip(checksums) {
        // Scoop currently hashes URLs in cache filenames. Older installations use underscores.
        let legacy = legacy_separators.replace_all(url, "_");
        for path in [
            bun_cache_path(cache, version, url),
            cache.join(format!("bun-canary#{version}#{legacy}")),
        ] {
            if !path.try_exists()? {
                continue;
            }
            let mut file = crate::input::open_regular(&path)?;
            let compressed = file.metadata()?.len();
            ensure!(compressed <= LIMIT, "Unexpected Bun cache archive size");
            if studio_core::input::hash_snapshot(&path, &file)? != checksum {
                continue;
            }
            file.rewind()?;
            use crate::maintenance::archive;
            let mut zip = archive::open(file, 8192)?;
            let name = url.rsplit('/').next().unwrap_or_default().trim_end_matches(".zip");
            let key = format!("{name}/bun.exe");
            let mut member = zip.by_name(&key)?;
            ensure!(
                archive::inspect(&mut member)? == key && !member.is_dir(),
                "Unexpected Bun executable member"
            );
            if member.size() != size {
                continue;
            }
            if studio_core::input::sha256(member, size)? == installed {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

fn within_app(exe: &Path, app: &Path) -> bool {
    let mut components = exe.components();
    app.components().all(|part| {
        components
            .next()
            .is_some_and(|candidate| candidate.as_os_str().eq_ignore_ascii_case(part.as_os_str()))
    }) && components.next().is_some()
}

fn running_app(app: &Path) -> Result<bool> {
    let mut system = sysinfo::System::new()?;
    system.refresh_processes_specifics(
        sysinfo::ProcessesToUpdate::All,
        true,
        sysinfo::ProcessRefreshKind::nothing().with_exe(sysinfo::UpdateKind::Always),
    );
    Ok(system
        .processes()
        .values()
        .any(|process| process.exe().is_some_and(|exe| within_app(exe, app))))
}

pub(super) fn rolling(ctx: &ExecutionContext, check: bool) -> Result<Value> {
    let mode = ctx.run_type();
    let root = scoop_root()?;
    let mut items = Vec::new();
    let mut deferred = Vec::new();
    let mut busy_count = 0;
    let mut changed_any = false;
    for app in ["nodejs-nightly", "bun-canary"] {
        let current = root.join("apps").join(app).join("current");
        if !current.try_exists()? {
            continue;
        }
        let manifest = current.join("scoop-manifest.json");
        let before = read_json(&manifest)?;
        let owner = read_json(&current.join("scoop-install.json"))?;
        if owner["bucket"] != "versions" || !matches!(owner["hold"], Value::Null | Value::Bool(false)) {
            crate::summary::protected();
            items.push(json!({"app":app,"status":"Held or owned by another bucket"}));
            continue;
        }
        let catalog = read_json(&root.join("buckets/versions/bucket").join(format!("{app}.json")))?;
        let old = field(&before, "version")?;
        let new = field(&catalog, "version")?;
        let wanted = hashes(&catalog, app)?;
        let pending = advance(app, old, new, hashes(&before, app)? != wanted)?;
        let busy = pending && !check && running_app(&root.join("apps").join(app))?;
        if busy {
            busy_count += 1;
            deferred.push(format!(
                "{app} {new} deferred: a process from this Scoop installation is running. Kept {old}; close it before retrying."
            ));
        }
        let drift = if app == "bun-canary" && pending && !check && !busy {
            bun_drift(&scoop_cache(&root)?, &catalog, bun_sums).unwrap_or_else(|err| {
                eprintln!("Bun checksum preflight unavailable ({err:#}); retaining Scoop's hash checks.");
                Vec::new()
            })
        } else {
            Vec::new()
        };
        let changed = pending && !check && !busy && drift.is_empty();
        if changed {
            changed_any = true;
            super::super::scoop::dispatch(ctx, &root.join("shims/scoop.ps1"), &["update", "--force", app])?;
            let actual = read_json(&manifest)?;
            ensure!(
                actual["version"] == new && hashes(&actual, app)? == wanted,
                "Installed {app} manifest differs from the selected release"
            );
        }
        let (exe, arg) = if app == "nodejs-nightly" {
            ("node.exe", "--version")
        } else {
            ("bun.exe", "--revision")
        };
        let runtime = output(mode.execute(current.join(exe)).arg(arg))?;
        let mut verified_archive = false;
        if app == "bun-canary" {
            let installed = if changed { new } else { old };
            if !bun_revision_matches(&runtime, installed) {
                let reason =
                    format!("Bun executable revision {runtime} differs from installed Scoop manifest {installed}");
                let pin = if pending && !changed {
                    ensure!(
                        historical_pin(mode, &root, &before)?,
                        "{reason}; installed pin missing from Versions history"
                    );
                    &before
                } else {
                    ensure!(installed == new, "{reason}; catalog version differs");
                    &catalog
                };
                ensure!(
                    version_key(app, &runtime)? == version_key(app, installed)?
                        && runtime.split_once('+').is_some_and(|(_, rev)| rev.len() >= 7)
                        && bun_archive_matches(&scoop_cache(&root)?, pin, &current.join(exe))
                            .wrap_err_with(|| reason.clone())?,
                    "{reason}; no matching catalog-verified archive proves the installed executable"
                );
                verified_archive = true;
                println!("{reason}; verified the installed executable against the SHA-256-pinned catalog archive.");
            }
        }
        println!("{app}: {runtime} (catalog {new})");
        if !drift.is_empty() {
            deferred.push(format!(
                "Bun Canary {new} deferred: upstream SHA-256 differs from Scoop for {}. Kept {runtime}. Retry after the versions bucket refreshes.",
                drift.join(", ")
            ));
        }
        let installed = if changed { new } else { old };
        if app == "nodejs-nightly" && runtime.trim().strip_prefix('v').unwrap_or(runtime.trim()) != installed {
            crate::summary::unknown(format!(
                "{app} could not verify the installed manifest against the runtime"
            ));
            deferred.push(format!(
                "{app} runtime does not match the installed manifest. Check the active Scoop installation."
            ));
        } else if busy || !drift.is_empty() {
            crate::summary::deferred(format!("{app} kept {old}, pending {new}"));
        } else if (changed && old != installed) || (!pending && old == new) {
            crate::summary::verified(app, old, installed);
        }
        items.push(json!({
            "app": app, "before": old, "catalog": new, "update_available": pending,
            "changed": changed, "runtime": runtime, "verified_via_archive": verified_archive,
            "checksum_drift": drift, "deferred_running_process": busy
        }));
    }
    if !deferred.is_empty() {
        if !changed_any && busy_count == deferred.len() {
            crate::summary::held_before_changes();
        }
        return Ok(json!({"status":"Partial","reason":deferred.join("; "),"items":items}));
    }
    let status = if check && items.iter().any(|v| v["update_available"] == true) {
        "UpdateAvailable"
    } else {
        "Verified"
    };
    Ok(json!({"status": status, "items": items}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn historical_bun_proof_requires_the_same_version_urls_and_pins() -> Result<()> {
        let root = tempfile::tempdir()?;
        let bucket = root.path().join("buckets/versions");
        fs::create_dir_all(bucket.join("bucket"))?;
        let program = crate::utils::require("git")?;
        let git = |args: &[&str]| -> Result<()> {
            output(
                crate::steps::git::scoped_executor(RunType::Wet.execute(&program))
                    .arg("-C")
                    .arg(&bucket)
                    .args([
                        "-c",
                        "user.name=Fixture",
                        "-c",
                        "user.email=test@example.invalid",
                        "-c",
                        "commit.gpgsign=false",
                        "-c",
                        "core.hooksPath=disabled",
                    ])
                    .args(args),
            )?;
            Ok(())
        };
        git(&["init", "--quiet"])?;
        let mut installed = json!({"version":"1.5.0-canary.1+abcdef123","architecture":{"64bit":{
            "url":"https://github.com/oven-sh/bun/releases/download/canary/bun-windows-x64.zip","hash":"a".repeat(64)
        }}});
        let path = bucket.join("bucket/bun-canary.json");
        fs::write(&path, installed.to_string())?;
        git(&["add", "bucket/bun-canary.json"])?;
        git(&["commit", "-m", "previous"])?;
        let mut newer = installed.clone();
        newer["version"] = json!("1.5.0-canary.1+abcdef456");
        newer["architecture"]["64bit"]["hash"] = json!("b".repeat(64));
        fs::write(&path, newer.to_string())?;
        git(&["commit", "-am", "candidate"])?;
        assert!(historical_pin(RunType::Wet, root.path(), &installed)?);
        installed["architecture"]["64bit"]["hash"] = json!("b".repeat(64));
        assert!(!historical_pin(RunType::Wet, root.path(), &installed)?);
        Ok(())
    }

    #[test]
    fn bun_preflight_checks_each_missing_asset_and_keeps_scoop_pins() -> Result<()> {
        let cache = tempfile::tempdir()?;
        let version = "1.5.0-canary.1+abcdef123";
        let url = "https://github.com/oven-sh/bun/releases/download/canary/bun-windows-x64.zip";
        let baseline = url.replace(".zip", "-baseline.zip");
        let a = format!("{:x}", Sha256::digest(b"fast"));
        let b = format!("{:x}", Sha256::digest(b"slow"));
        let manifest = json!({"version":version,"architecture":{"64bit":{"url":[url,baseline],"hash":[a,b]}}});
        let drift = |sums: &str| bun_drift(cache.path(), &manifest, || Ok(sums.into()));
        let sums = format!("{b} *bun-windows-x64-baseline.zip\r\n{a}  bun-windows-x64.zip\n");
        assert!(drift(&sums)?.is_empty());
        assert_eq!(drift(&sums.replace(&a, &b))?, ["bun-windows-x64.zip"]);
        assert_eq!(drift(&sums.replace(&b, &a))?, ["bun-windows-x64-baseline.zip"]);
        assert!(drift(&sums.repeat(2)).is_err());
        assert!(drift(&sums.replace(&a, "invalid")).is_err());
        assert!(drift(&sums.replace("x64.zip", "x64-profile.zip")).is_err());
        fs::write(bun_cache_path(cache.path(), version, url), b"fast")?;
        assert!(drift(&sums.replace(&a, &b))?.is_empty());
        fs::write(bun_cache_path(cache.path(), version, &baseline), b"slow")?;
        assert!(bun_drift(cache.path(), &manifest, || panic!("unexpected fetch"))?.is_empty());
        fs::write(bun_cache_path(cache.path(), version, url), b"wrong")?;
        assert_eq!(drift(&sums.replace(&a, &b))?, ["bun-windows-x64.zip"]);
        Ok(())
    }

    #[test]
    fn bun_checks_the_running_revision_even_when_the_catalog_version_is_unchanged() {
        let manifest = "1.4.6-canary.1+c5aff20c4";
        assert!(bun_revision_matches("1.4.6-canary.1+c5aff20c4aa", manifest));
        assert!(!bun_revision_matches("1.4.6-canary.1+f3ed10fa7", manifest));
        assert!(!bun_revision_matches("1.4.6-canary.2+c5aff20c4", manifest));
    }

    #[test]
    fn bun_canary_archive_proof_requires_both_archive_and_executable() -> Result<()> {
        use std::io::Write;
        let root = tempfile::tempdir()?;
        let url = "https://github.com/oven-sh/bun/releases/download/canary/bun-windows-x64.zip";
        let version = "1.5.0-canary.1+a17abd0b0";
        let path = root.path().join(format!("bun-canary#{version}#40211c6.zip"));
        let mut zip = zip::ZipWriter::new(fs::File::create(&path)?);
        zip.start_file("bun-windows-x64/bun.exe", zip::write::SimpleFileOptions::default())?;
        zip.write_all(b"fixture")?;
        drop(zip.finish()?);
        let mut manifest =
            json!({"version":version, "architecture":{"64bit":{"url":url,"hash":super::super::sha(&path)?}}});
        let exe = root.path().join("bun.exe");
        fs::write(&exe, b"fixture")?;
        assert!(bun_archive_matches(root.path(), &manifest, &exe)?);
        fs::write(&exe, b"changed")?;
        assert!(!bun_archive_matches(root.path(), &manifest, &exe)?);
        fs::write(&exe, b"fixture")?;
        manifest["architecture"]["64bit"]["hash"] = json!("0".repeat(64));
        assert!(!bun_archive_matches(root.path(), &manifest, &exe)?);
        Ok(())
    }

    #[test]
    fn busy_process_scope_matches_windows_installation_not_other_node_processes() {
        let app = Path::new(r"C:\Scoop\apps\nodejs-nightly");
        assert!(within_app(
            Path::new(r"c:\scoop\apps\NODEJS-NIGHTLY\current\node.exe"),
            app
        ));
        assert!(within_app(
            Path::new(r"C:\Scoop\apps\nodejs-nightly\28.0.0\node.exe"),
            app
        ));
        assert!(!within_app(
            Path::new(r"C:\Scoop\apps\nodejs-nightly-other\node.exe"),
            app
        ));
        assert!(!within_app(Path::new(r"C:\Codex\node.exe"), app));
        assert!(!within_app(app, app));
    }

    #[test]
    fn rolling_versions_respect_each_channel() {
        let a = "28.0.0-nightly20261109abcd";
        let b = "28.0.0-nightly20261114abcd";
        assert!(advance("nodejs-nightly", a, b, true).unwrap());
        assert!(!advance("nodejs-nightly", b, a, true).unwrap());
        assert!(!advance("nodejs-nightly", b, b, false).unwrap());
        let v = "1.4.5-canary.1+abc";
        for (new, hash, want) in [
            ("1.4.5-canary.1+def", true, true),
            (v, true, true),
            ("1.4.4-canary.1+def", true, false),
            ("1.4.5-canary.0+def", true, false),
        ] {
            assert_eq!(advance("bun-canary", v, new, hash).unwrap(), want);
        }
    }
}
