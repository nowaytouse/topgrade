use super::{field, output, read_json, scoop_root};
use crate::execution_context::{ExecutionContext, RunType};
use color_eyre::eyre::{Context, Result, ensure, eyre};
use regex::Regex;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{self, Read, Seek},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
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
    Ok((
        caps[1].split('.').map(str::parse).collect::<Result<_, _>>()?,
        caps[2].parse()?,
    ))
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
        return Ok(path.into());
    }
    let mut config = root.join("config.json");
    if !config.try_exists()? {
        let home = match env::var_os("XDG_CONFIG_HOME").filter(|s| !s.is_empty()) {
            Some(path) => PathBuf::from(path),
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
            return Ok(path.into());
        }
    }
    Ok(root.join("cache"))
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
        let key = format!("{:x}", Sha256::digest(url.as_bytes()));
        // Scoop currently hashes URLs in cache filenames. Older installations use underscores.
        let legacy = legacy_separators.replace_all(url, "_");
        for suffix in [format!("{}.zip", &key[..7]), legacy.into_owned()] {
            let path = cache.join(format!("bun-canary#{version}#{suffix}"));
            if !path.try_exists()? {
                continue;
            }
            let mut file = fs::OpenOptions::new().read(true).share_mode(1).open(path)?;
            ensure!(file.metadata()?.len() <= LIMIT, "Unexpected Bun cache archive size");
            let mut digest = Sha256::new();
            io::copy(&mut file, &mut digest)?;
            if format!("{:x}", digest.finalize()) != checksum {
                continue;
            }
            file.rewind()?;
            let mut archive = zip::ZipArchive::new(file)?;
            let name = url.rsplit('/').next().unwrap_or_default().trim_end_matches(".zip");
            let member = archive.by_name(&format!("{name}/bun.exe"))?;
            if member.size() != size {
                continue;
            }
            let mut digest = Sha256::new();
            if io::copy(&mut member.take(size + 1), &mut digest)? == size
                && format!("{:x}", digest.finalize()) == installed
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

pub(super) fn rolling(ctx: &ExecutionContext, check: bool) -> Result<Value> {
    let mode = ctx.run_type();
    let root = scoop_root()?;
    let mut items = Vec::new();
    for app in ["nodejs-nightly", "bun-canary"] {
        let current = root.join("apps").join(app).join("current");
        if !current.try_exists()? {
            continue;
        }
        let manifest = current.join("scoop-manifest.json");
        let before = read_json(&manifest)?;
        let owner = read_json(&current.join("scoop-install.json"))?;
        if owner["bucket"] != "versions" || !matches!(owner["hold"], Value::Null | Value::Bool(false)) {
            items.push(json!({"app":app,"status":"Held or owned by another bucket"}));
            continue;
        }
        let catalog = read_json(&root.join("buckets/versions/bucket").join(format!("{app}.json")))?;
        let old = field(&before, "version")?;
        let new = field(&catalog, "version")?;
        let wanted = hashes(&catalog, app)?;
        let pending = advance(app, old, new, hashes(&before, app)? != wanted)?;
        if pending && !check {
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
            let installed = if pending && !check { new } else { old };
            if !bun_revision_matches(&runtime, installed) {
                let reason =
                    format!("Bun executable revision {runtime} differs from installed Scoop manifest {installed}");
                ensure!(
                    installed == new
                        && (pending && !check || hashes(&before, app)? == wanted)
                        && version_key(app, &runtime)? == version_key(app, installed)?
                        && runtime.split_once('+').is_some_and(|(_, rev)| rev.len() >= 7)
                        && bun_archive_matches(&scoop_cache(&root)?, &catalog, &current.join(exe))
                            .wrap_err_with(|| reason.clone())?,
                    "{reason}; no matching catalog-verified archive proves the installed executable"
                );
                verified_archive = true;
                println!("{reason}; verified the installed executable against the SHA-256-pinned catalog archive.");
            }
        }
        println!("{app}: {runtime} (catalog {new})");
        items.push(json!({"app":app,"before":old,"catalog":new,"update_available":pending,"changed":pending && !check,"runtime":runtime,"verified_via_archive":verified_archive}));
    }
    Ok(
        json!({"status":if check && items.iter().any(|v|v["update_available"]==true){"UpdateAvailable"}else{"Verified"},"items":items}),
    )
}
const PLUGINS: [&str; 5] = ["polars", "formats", "gstat", "query", "inc"];
pub(super) fn plugins(mode: RunType, check: bool) -> Result<Value> {
    let current = scoop_root()?.join("apps/nu/current");
    let nu = current.join("nu.exe");
    let registry_dir =
        output(
            mode.execute(&nu)
                .args(["--no-config-file", "--commands", "$nu.default-config-dir | print"]),
        )?;
    let dir = Path::new(&registry_dir);
    ensure!(dir.is_absolute(), "Nushell returned a relative registry directory");
    let registry = dir.join("plugin.msgpackz");
    for name in PLUGINS {
        ensure!(
            current.join(format!("nu_plugin_{name}.exe")).is_file(),
            "Missing bundled Nushell plugin {name}"
        );
    }
    if !check {
        std::fs::create_dir_all(dir)?;
        for name in PLUGINS {
            output(
                mode.execute(&nu)
                    .env("TOPGRADE_NU_REGISTRY", &registry)
                    .env("TOPGRADE_NU_PLUGIN", current.join(format!("nu_plugin_{name}.exe")))
                    .args([
                        "--no-config-file",
                        "--commands",
                        "plugin add --plugin-config $env.TOPGRADE_NU_REGISTRY $env.TOPGRADE_NU_PLUGIN",
                    ]),
            )?;
        }
    }
    let result = output(mode.execute(nu).env("TOPGRADE_NU_REGISTRY", &registry).args([
        "--no-config-file",
        "--commands",
        "plugin list --plugin-config $env.TOPGRADE_NU_REGISTRY --registry | get name | to json --raw",
    ]))?;
    let actual: BTreeSet<String> = serde_json::from_str(&result)?;
    for name in PLUGINS {
        ensure!(actual.contains(name), "Plugin registry is missing {name}");
    }
    Ok(json!({"status":"Verified","plugins":PLUGINS}))
}
#[cfg(test)]
mod tests {
    use super::*;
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
