use std::{
    collections::BTreeMap,
    fs::File,
    io::Write,
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
};

use crate::maintenance::gradle::{API, WRAPPER, rewrite_report, rewrite_wrapper, wrapper_distribution};
use color_eyre::eyre::{ContextCompat, Result, ensure};

use super::{Status, files, process};

mod proxy;

const MAX: u64 = 8 * 1024 * 1024;
const INIT: &str = r#"
import com.github.benmanes.gradle.versions.VersionsSettingsPlugin

initscript {
    repositories { gradlePluginPortal() }
    dependencies { classpath 'io.github.ben-manes:gradle-versions-plugin:0.67.0' }
}

settingsEvaluated { settings ->
    if (!settings.pluginManager.hasPlugin("io.github.ben-manes.versions.settings")) {
        settings.pluginManager.apply(VersionsSettingsPlugin)
    }
}
"#;

fn executable(root: &Path) -> Result<Option<PathBuf>> {
    for directory in root.ancestors() {
        let wrapper = directory.join("gradlew");
        if super::super::super::exists(&wrapper)? {
            let metadata = super::super::super::open_file(&wrapper, false, 1024 * 1024)?.metadata()?;
            let properties = files::read(&directory.join(WRAPPER), 128 * 1024)?;
            if metadata.mode() & 0o111 != 0 && wrapper_distribution(std::str::from_utf8(&properties.bytes)?)? {
                return Ok(Some(wrapper));
            }
            eprintln!("Using installed Gradle for an unpinned or non-executable project wrapper");
            break;
        }
        if directory.join(".git").exists() {
            break;
        }
    }
    let nightly = super::super::super::account_home()?.join(".local/bin/gradle-nightly");
    if super::super::super::exists(&nightly)? {
        let metadata = super::super::super::open_file(&nightly, false, 1024 * 1024)?.metadata()?;
        ensure!(
            metadata.mode() & 0o111 != 0,
            "Managed Gradle Nightly launcher is not executable"
        );
        return Ok(Some(nightly));
    }
    process::find_tool("gradle")
}

struct Source {
    original: files::Content,
    text: String,
}

fn wrapper_plan(root: &Path) -> Result<Option<(PathBuf, Source)>> {
    if !root.join("gradlew").exists() {
        return Ok(None);
    }
    let path = root.join(WRAPPER);
    let original = files::read(&path, 128 * 1024)?;
    let old = std::str::from_utf8(&original.bytes)?;
    wrapper_distribution(old)?;
    let Some(curl) = process::find_tool("curl")? else {
        color_eyre::eyre::bail!("Missing curl for Gradle Nightly metadata");
    };
    let mut command = process::command(&curl, root);
    command.args([
        "--disable",
        "--silent",
        "--show-error",
        "--fail",
        "--max-time",
        "20",
        "--proto",
        "=https",
        "--max-filesize",
        "1048576",
        "--",
        API,
    ]);
    let output = process::capture(command, process::QUERY_TIMEOUT)?;
    ensure!(output.status.success(), "Gradle Nightly metadata lookup failed");
    let text = rewrite_wrapper(old, output.stdout.as_bytes())?;
    Ok(Some((path, Source { original, text })))
}

pub(super) fn run(root: &Path, edge: bool, log: &mut File) -> Result<(Status, Vec<String>)> {
    let Some(executable) = executable(root)? else {
        return Ok((Status::Skipped, vec!["missing Gradle executable".into()]));
    };
    let temp = tempfile::tempdir()?;
    let private = temp.path().canonicalize()?;
    let init = private.join("rolling.init.gradle");
    let report_dir = private.join("report");
    let mut init_file = super::super::super::create_file(&init)?;
    init_file.write_all(INIT.as_bytes())?;
    std::fs::create_dir(&report_dir)?;
    let mut command = process::command(&executable, root);
    let home = super::super::super::account_home()?;
    let route = proxy::gradle_args(&command, root, &home)?;
    command
        .args(route)
        .arg("--no-daemon")
        .arg("--project-cache-dir")
        .arg(private.join("project-cache"))
        .arg("--init-script")
        .arg(&init)
        .args([
            "dependencyUpdates",
            "--revision",
            if edge { "integration" } else { "release" },
            "--no-reject-out-of-bounds",
            "--output-formatter",
            "json",
            "--output-dir",
        ])
        .arg(&report_dir)
        .args(["--report-file-name", "report", "--gradle-release-channel", "nightly"]);
    let output = process::capture(command, process::UPDATE_TIMEOUT)?;
    if !output.status.success() {
        if output.contains_any(&["remote host terminated the handshake"]) {
            color_eyre::eyre::bail!(
                "Gradle repository TLS handshake was terminated; dependency discovery could not finish ({})",
                output.status
            );
        }
        color_eyre::eyre::bail!("Gradle dependency discovery failed ({})", output.status);
    }
    let paths = files::walk(&report_dir)?;
    let reports = paths
        .iter()
        .filter(|path| files::name(path) == "report.json")
        .collect::<Vec<_>>();
    let [report] = reports.as_slice() else {
        color_eyre::eyre::bail!("Gradle must produce exactly one dependency report");
    };
    let mut originals = BTreeMap::new();
    let mut sources = BTreeMap::new();
    for path in files::tracked(root)?
        .into_iter()
        .filter(|path| files::gradle_source(path))
    {
        let original = files::read(&path, MAX)?;
        let text = std::str::from_utf8(&original.bytes)?.to_owned();
        originals.insert(path.clone(), original);
        sources.insert(path, text);
    }
    let notes = rewrite_report(&files::read(report, MAX)?.bytes, &mut sources, edge)?;
    if edge && let Some((path, wrapper)) = wrapper_plan(root)? {
        originals.insert(path.clone(), wrapper.original);
        sources.insert(path, wrapper.text);
    }
    for (path, text) in sources {
        let original = originals.get(&path).context("Missing Gradle input snapshot")?;
        if text.as_bytes() != original.bytes {
            files::rewrite(&path, original, text.as_bytes())?;
            writeln!(
                log,
                "Updated Gradle dependency declaration: {}",
                path.strip_prefix(root)?.display()
            )?;
        }
    }
    Ok((
        if notes.is_empty() {
            Status::Current
        } else {
            Status::Discovered
        },
        notes,
    ))
}
