//! Follow the official stable release tag without changing the reviewed component.
use super::mac::git;
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::{
    collections::BTreeMap,
    fs,
    io::ErrorKind,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
    time::{SystemTime, UNIX_EPOCH},
};
use studio_deployment::maintenance::{account_home, topgrade_upstream::official_tag_refs};

const PIN_PATH: &str = "topgrade-upstream.json";
const MANIFEST_PATH: &str = "components/topgrade/Cargo.toml";
const AGENT_LABEL: &str = "io.github.nowaytouse.topgrade.upstream";
const STATE_DIR: &str = "Library/Application Support/DevEnv Studio Topgrade Upstream";

#[derive(Debug, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Release {
    tag: String,
    tag_object: String,
    commit: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Status {
    Current,
    NewRelease,
    PinChanged,
    PinMissing,
}

#[derive(Serialize)]
struct Report {
    schema_version: u32,
    checked_at_unix_seconds: u64,
    studio_commit: String,
    pinned: Release,
    latest: Release,
    status: Status,
}

fn sha(value: &str) -> bool {
    studio_core::revision::valid_hex(value, 40)
}

use studio_core::revision::{GitTag, stable_version, tag_refs};

fn reviewed_pin(pin: &str, manifest: &str) -> Result<Release> {
    let release: Release =
        studio_core::json::decode(pin.as_bytes()).context("Invalid Topgrade upstream pin")?;
    ensure!(
        stable_version(&release.tag).is_some() && sha(&release.tag_object) && sha(&release.commit),
        "Topgrade pin requires a stable tag and full tag object and commit SHAs"
    );
    // The component declares a literal version in its [package] table.
    let mut package = false;
    let mut versions = manifest.lines().filter_map(|line| {
        let line = line.trim();
        if line.starts_with('[') {
            package = line == "[package]";
        }
        let (key, value) = line.split_once('=')?;
        (package && key.trim() == "version").then_some(value.trim())
    });
    let expected = format!("\"{}\"", &release.tag[1..]);
    ensure!(
        versions.next() == Some(expected.as_str()) && versions.next().is_none(),
        "Reviewed Topgrade component version does not match the upstream pin"
    );
    Ok(release)
}

fn release(tag: &str, entry: &GitTag<'_>) -> Result<Release> {
    Ok(Release {
        tag: tag.to_owned(),
        tag_object: entry.object.to_owned(),
        commit: entry
            .peeled
            .context("Missing peeled upstream tag commit")?
            .to_owned(),
    })
}

fn compare_refs(pinned: &Release, refs: &str) -> Result<(Release, Status)> {
    let mut tags = BTreeMap::new();
    for (tag, entry) in tag_refs(refs)? {
        if let Some(version) = stable_version(tag) {
            tags.insert(version, (tag, entry));
        }
    }
    let (tag, entry) = tags
        .values()
        .next_back()
        .context("No official stable Topgrade tags")?;
    let latest = release(tag, entry)?;
    let version = stable_version(&pinned.tag).context("Invalid pinned Topgrade release")?;
    let status = match tags.get(&version) {
        None => Status::PinMissing,
        Some((tag, entry)) if release(tag, entry)? != *pinned => Status::PinChanged,
        Some(_) if latest != *pinned => Status::NewRelease,
        Some(_) => Status::Current,
    };
    Ok((latest, status))
}

fn snapshot(checkout: &Path) -> Result<String> {
    ensure!(
        checkout.is_absolute()
            && checkout.canonicalize()? == checkout
            && checkout.to_str()
                == Some(git(checkout, &["rev-parse", "--show-toplevel"])?.as_str()),
        "Expected a canonical absolute Studio checkout"
    );
    let revision = git(checkout, &["rev-parse", "HEAD"])?;
    ensure!(sha(&revision), "Invalid Studio commit");
    Ok(revision)
}

fn read_pin(checkout: &Path, revision: &str) -> Result<Release> {
    let pin = git(checkout, &["show", &format!("{revision}:{PIN_PATH}")])?;
    let manifest = git(checkout, &["show", &format!("{revision}:{MANIFEST_PATH}")])?;
    reviewed_pin(&pin, &manifest)
}

fn check_pin(revision: &str, pinned: Release) -> Result<Report> {
    let (latest, status) = compare_refs(&pinned, &official_tag_refs()?)?;
    Ok(Report {
        schema_version: 1,
        checked_at_unix_seconds: SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs(),
        studio_commit: revision.to_owned(),
        pinned,
        latest,
        status,
    })
}

fn status_directory(home: &Path) -> Result<PathBuf> {
    let directory = home.join(STATE_DIR);
    let parent = directory
        .parent()
        .context("Missing upstream status parent")?;
    let uid = home.metadata()?.uid();
    let metadata = parent.symlink_metadata()?;
    ensure!(
        metadata.is_dir()
            && metadata.uid() == uid
            && metadata.mode() & 0o022 == 0
            && parent.canonicalize()? == parent,
        "Expected the account-owned Application Support directory"
    );
    match fs::DirBuilder::new().mode(0o700).create(&directory) {
        Ok(()) => {}
        Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error).context("Create private upstream status directory"),
    }
    let metadata = directory.symlink_metadata()?;
    ensure!(
        metadata.is_dir() && metadata.uid() == uid && metadata.mode() & 0o077 == 0,
        "Expected a private account-owned upstream status directory"
    );
    Ok(directory)
}

fn record(report: &Report, home: &Path) -> Result<PathBuf> {
    let directory = status_directory(home)?;
    let target = directory.join("status-v1.json");
    let inspect = || -> Result<Option<fs::Metadata>> {
        match target.symlink_metadata() {
            Ok(metadata) => {
                ensure!(
                    metadata.is_file()
                        && metadata.uid() == home.metadata()?.uid()
                        && metadata.mode() & 0o077 == 0
                        && metadata.nlink() == 1,
                    "Expected a private account-owned upstream status file"
                );
                Ok(Some(metadata))
            }
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error).context("Inspect existing upstream status file"),
        }
    };
    let original = inspect()?;
    let previous = original
        .as_ref()
        .map(|_| studio_core::input::read_regular(&target, 64 * 1024))
        .transpose()?;
    let mut bytes = serde_json::to_vec_pretty(report)?;
    bytes.push(b'\n');
    use studio_core::output::{Policy, publish};
    publish(
        &target,
        &bytes,
        Policy::Reviewed(previous.as_deref()),
        |_| {
            status_directory(home).map_err(std::io::Error::other)?;
            match (&original, inspect().map_err(std::io::Error::other)?) {
                (Some(old), Some(now)) if studio_core::input::unchanged(old, &now)? => {}
                (None, None) => {}
                _ => {
                    return Err(std::io::Error::other(
                        "Upstream status file changed before publication",
                    ));
                }
            }
            Ok(())
        },
    )?;
    Ok(target)
}

fn xml_path(path: &Path) -> Result<String> {
    let value = path.to_str().context("LaunchAgent paths must be UTF-8")?;
    ensure!(
        !value.chars().any(char::is_control),
        "LaunchAgent paths must not contain control characters"
    );
    Ok(value
        .replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;"))
}

// Only public reviewed release metadata is passed to the background job. It must
// not open the interactive checkout (e.g. inside macOS Downloads or Documents).
fn snapshot_pin(revision: &str, tag: &str, tag_object: &str, commit: &str) -> Result<Release> {
    ensure!(
        sha(revision) && stable_version(tag).is_some() && sha(tag_object) && sha(commit),
        "Expected a Studio commit and reviewed stable release with full Git object IDs"
    );
    Ok(Release {
        tag: tag.to_owned(),
        tag_object: tag_object.to_owned(),
        commit: commit.to_owned(),
    })
}

fn launch_agent(executable: &Path, revision: &str, pin: &Release) -> Result<String> {
    ensure!(
        executable.is_absolute(),
        "Expected an absolute Topgrade executable"
    );
    let executable = xml_path(executable)?;
    let pin = snapshot_pin(revision, &pin.tag, &pin.tag_object, &pin.commit)?;
    let Release {
        tag,
        tag_object,
        commit,
    } = pin;
    Ok(format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
    <key>Label</key>
    <string>{AGENT_LABEL}</string>
    <key>ProgramArguments</key>
    <array>
        <string>{executable}</string>
        <string>topgrade-engine</string>
        <string>record-upstream-snapshot</string>
        <string>{revision}</string>
        <string>{tag}</string>
        <string>{tag_object}</string>
        <string>{commit}</string>
    </array>
    <key>RunAtLoad</key>
    <true/>
    <key>StartInterval</key>
    <integer>86400</integer>
    <key>Umask</key>
    <integer>63</integer>
</dict>
</plist>
"#
    ))
}

pub(super) fn record_snapshot(args: &[String]) -> Result<()> {
    let [revision, tag, tag_object, commit] = args else {
        anyhow::bail!("Expected four reviewed snapshot arguments, not a checkout path");
    };
    let pin = snapshot_pin(revision, tag, tag_object, commit)?;
    let report = check_pin(revision, pin)?;
    println!("{}", record(&report, &account_home()?)?.display());
    Ok(())
}

pub(super) fn execute(mode: &str, checkout: &Path) -> Result<()> {
    let revision = snapshot(checkout)?;
    let pin = read_pin(checkout, &revision)?;
    if mode == "export-upstream-agent" {
        let executable = std::env::current_exe()?.canonicalize()?;
        print!("{}", launch_agent(&executable, &revision, &pin)?);
        return Ok(());
    }
    let report = check_pin(&revision, pin)?;
    if mode == "record-upstream" {
        println!("{}", record(&report, &account_home()?)?.display());
    } else {
        println!("{}", serde_json::to_string_pretty(&report)?);
    }
    Ok(())
}

#[cfg(test)]
mod tests;
