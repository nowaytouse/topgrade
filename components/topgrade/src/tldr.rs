//! Stage tealdeer's multilingual cache. GitHub release assets and codeload use different hosts.
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io,
    path::{Path, PathBuf},
};

use crate::maintenance::archive as package;
use color_eyre::eyre::{Context, Result, bail, ensure};
use studio_core::input::portable_component as page_segment;

use crate::input::{check_dir, exists, is_link};
#[cfg(unix)]
use crate::maintenance::state::move_directory;
use crate::{
    command::{CommandExt, display_output},
    error::NoAutomaticRetry,
    executor::Executor,
};

const RELEASE: &str = "https://github.com/tldr-pages/tldr/releases/latest/download";
const SOURCE: &str = "https://codeload.github.com/tldr-pages/tldr/zip/refs/heads/main";

pub(crate) fn roots() -> Option<(PathBuf, PathBuf)> {
    let directory = |key: &str| std::env::var_os(key).map(PathBuf::from).filter(|p| p.is_absolute());
    #[cfg(windows)]
    return Some((directory("APPDATA")?, directory("LOCALAPPDATA")?));
    #[cfg(unix)]
    {
        use etcetera::BaseStrategy as _;
        #[cfg(target_os = "linux")]
        let fallback = || crate::HOME_DIR.join(".cache");
        #[cfg(target_os = "macos")]
        let fallback = || crate::HOME_DIR.join("Library/Caches");
        Some((
            crate::XDG_DIRS.config_dir(),
            directory("XDG_CACHE_HOME").unwrap_or_else(fallback),
        ))
    }
}

fn curl() -> Result<Executor> {
    #[cfg(target_os = "macos")]
    return Ok(Executor::Wet(crate::studio::tool_command(Path::new("/usr/bin/curl"))?));
    #[cfg(not(target_os = "macos"))]
    Ok(crate::execution_context::RunType::Wet.execute(crate::utils::require("curl")?))
}

#[cfg(unix)]
fn cache_lock(cache: &Path) -> Result<File> {
    let lock = File::open(cache)?;
    lock.try_lock().wrap_err("Another TLDR update is active")?;
    Ok(lock)
}

#[cfg(windows)]
fn cache_lock(cache: &Path) -> Result<File> {
    crate::maintenance::lock(cache)
}

#[cfg(windows)]
fn move_directory(source: &Path, dest: &Path, swap: bool) -> Result<()> {
    swap_with_rollback(source, dest, swap, crate::maintenance::state::move_exclusive)
}

// Windows has no atomic directory exchange. Never move the old directory
// into disposable staging until the new one is live. An interrupted rollback
// leaves a visible, non-overwritable backup beside the cache.
#[cfg(any(windows, test))]
fn swap_with_rollback(
    source: &Path,
    dest: &Path,
    swap: bool,
    rename: impl Fn(&Path, &Path) -> Result<()>,
) -> Result<()> {
    let backup = dest.with_file_name(".topgrade-previous-pages");
    ensure!(
        !exists(&backup)?,
        "Review interrupted TLDR update at {}",
        backup.display()
    );
    if !swap {
        return rename(source, dest);
    }
    rename(dest, &backup)?;
    if let Err(error) = rename(source, dest) {
        rename(&backup, dest).wrap_err_with(|| {
            format!(
                "TLDR installation failed ({error}), restore the previous cache from {}",
                backup.display()
            )
        })?;
        return Err(error);
    }
    rename(&backup, source).wrap_err_with(|| {
        format!(
            "New TLDR cache is active. Previous cache retained at {}",
            backup.display()
        )
    })
}

fn languages(config: &str) -> Option<BTreeSet<String>> {
    let config = config.parse::<toml::Table>().ok()?;
    let updates = config.get("updates")?;
    if updates
        .get("archive_source")
        .is_some_and(|url| url.as_str() != Some(RELEASE))
    {
        return None;
    }
    let mut languages = BTreeSet::new();
    for value in updates.get("download_languages")?.as_array()? {
        let lang = value.as_str()?;
        if !(2..=16).contains(&lang.len())
            || !lang
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
        {
            return None;
        }
        languages.insert(lang.to_owned());
    }
    (!languages.is_empty()).then_some(languages)
}

fn transport_failure(stderr: &str) -> bool {
    stderr.lines().any(|line| {
        line.trim_start()
            .starts_with(&format!("Could not download tldr pages from {RELEASE}/tldr-pages."))
            && ["UnexpectedEof", "ConnectionReset", "TimedOut"]
                .iter()
                .any(|kind| line.contains(kind))
    })
}

pub(crate) fn update(config_root: &Path, cache_root: &Path, make: impl Fn() -> Result<Executor>) -> Result<()> {
    let mut command = make()?;
    let config = config_root.join("tealdeer/config.toml");
    let cache = cache_root.join("tealdeer");
    const CONFIG_LIMIT: u64 = 1024 * 1024;
    let original = match crate::input::read_regular(&config, CONFIG_LIMIT) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return command.arg("--update").status_checked(),
        Err(error) => return Err(error).wrap_err("Could not verify tealdeer configuration"),
    };
    let Some(requested) = languages(std::str::from_utf8(&original)?) else {
        return command.arg("--update").status_checked();
    };
    // Only manage the standard layout when the selected client confirms both paths.
    let paths = make()?.arg("--show-paths").output_checked_utf8();
    let Ok(paths) = paths else {
        return command.arg("--update").status_checked();
    };
    let matches = |label: &str, path: &Path| {
        paths.stdout.lines().any(|line| {
            line.strip_prefix(label)
                .is_some_and(|value| value.trim() == format!("{} (OS convention)", path.display()))
        })
    };
    if !matches("Config path:", &config) || !matches("Cache dir:", &cache) {
        return command.arg("--update").status_checked();
    }
    stage(&mut command, &cache, &requested, || {
        ensure!(
            crate::input::read_regular(&config, CONFIG_LIMIT)? == original,
            "Tealdeer configuration changed during staging"
        );
        Ok(())
    })
    .wrap_err(NoAutomaticRetry("TLDR cache update failed".into()))
}

fn stage(
    command: &mut Executor,
    cache: &Path,
    requested: &BTreeSet<String>,
    verify: impl Fn() -> Result<()>,
) -> Result<()> {
    fs::create_dir_all(cache)?;
    check_dir(cache, false)?;
    let _lock = cache_lock(cache)?;
    verify()?;
    let live = cache.join("tldr-pages");
    let replacing = exists(&live)?;
    if replacing {
        check_dir(&live, false)?;
    }
    let temp = tempfile::tempdir_in(cache)?;
    let location = toml::Value::String(
        temp.path()
            .to_str()
            .ok_or_else(|| color_eyre::eyre::eyre!("Invalid cache path"))?
            .into(),
    );
    crate::ctrlc::check()?;
    let result = command
        .arg("--override-config")
        .arg(format!("directories.cache_dir = {location}"))
        .arg("--update")
        .output_checked_with(|_| Ok(()))?;
    let candidate = if result.status.success() {
        temp.path().join("tldr-pages")
    } else {
        if result.status.code() != Some(1) || !transport_failure(&String::from_utf8_lossy(&result.stderr)) {
            display_output(&result)?;
            bail!("tealdeer exited with {}", result.status);
        }
        eprintln!("TLDR release transfer interrupted. Fetching the official tldr-pages main snapshot via codeload.");
        let archive = temp.path().join("pages.zip");
        crate::ctrlc::check()?;
        curl()?
            .args([
                "-q",
                "--fail",
                "--silent",
                "--show-error",
                "--proto",
                "=https",
                "--connect-timeout",
                "10",
                "--max-time",
                "90",
                "--max-filesize",
                "67108864",
                "--output",
            ])
            .arg(&archive)
            .arg(SOURCE)
            .status_checked()?;
        let fallback = temp.path().join("source");
        extract(&archive, &fallback, requested)?;
        fallback
    };
    crate::ctrlc::check()?;
    verify()?;
    publish(&candidate, &live, requested, replacing)?;
    println!(
        "TLDR cache updated for {}",
        requested.iter().cloned().collect::<Vec<_>>().join(", ")
    );
    Ok(())
}

fn publish(candidate: &Path, live: &Path, requested: &BTreeSet<String>, replacing: bool) -> Result<()> {
    check_dir(candidate, false)?;
    for language in requested {
        let dir = candidate.join(format!("pages.{language}"));
        check_dir(&dir, false)?;
        let mut found = false;
        for page in walkdir::WalkDir::new(&dir).min_depth(1).max_depth(2) {
            let page = page?;
            ensure!(!is_link(&page.path().symlink_metadata()?), "Unsafe link in TLDR pages");
            if page.depth() == 2
                && page.file_type().is_file()
                && page.path().extension().is_some_and(|ext| ext == "md")
                && page.metadata()?.len() > 0
            {
                found = true;
            }
        }
        ensure!(found, "No usable TLDR pages for {language}");
    }
    ensure!(exists(live)? == replacing, "TLDR cache changed during staging");
    if replacing {
        check_dir(live, false)?;
    }
    crate::ctrlc::check()?;
    move_directory(candidate, live, replacing)
}

fn extract(file: &Path, dest: &Path, requested: &BTreeSet<String>) -> Result<()> {
    let mut zip = package::open(studio_core::input::open_regular(file)?, 150_000)?;
    let mut remaining = 128 * 1024 * 1024u64;
    let mut license = Vec::new();
    let mut entry = zip.by_name("tldr-main/LICENSE.md")?;
    ensure!(
        package::inspect(&mut entry)? == "tldr-main/LICENSE.md" && (1..=65536).contains(&entry.size()),
        "Missing or oversized TLDR license"
    );
    package::copy(entry, &mut license, &mut remaining, crate::ctrlc::interrupted)?;
    let mut pages = BTreeSet::new();
    for i in 0..zip.len() {
        let mut entry = zip.by_index(i)?;
        let key = package::inspect(&mut entry)?;
        let Some(path) = key.strip_prefix("tldr-main/") else {
            continue;
        };
        let Some((folder, path)) = path.split_once('/') else {
            continue;
        };
        let lang = if folder == "pages" {
            "en"
        } else if let Some(code) = folder.strip_prefix("pages.") {
            code
        } else {
            continue;
        };
        if !requested.contains(lang) || entry.is_dir() {
            continue;
        }
        let Some((platform, name)) = path.split_once('/') else {
            bail!("Unexpected TLDR page layout")
        };
        ensure!(
            page_segment(platform)
                && page_segment(name)
                && name.ends_with(".md")
                && pages.insert(format!("pages.{lang}/{platform}/{name}").to_lowercase()),
            "Unsafe TLDR entry"
        );
        let directory = dest.join(format!("pages.{lang}")).join(platform);
        fs::create_dir_all(&directory)?;
        ensure!((1..=1024 * 1024).contains(&entry.size()), "Invalid TLDR page size");
        let mut output = File::create_new(directory.join(name))?;
        package::copy(entry, &mut output, &mut remaining, crate::ctrlc::interrupted)?;
    }
    for lang in requested {
        fs::write(dest.join(format!("pages.{lang}/LICENSE.md")), &license)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Write;
    use zip::{ZipWriter, write::SimpleFileOptions};

    #[test]
    fn fallback_requires_a_known_transport_failure_on_the_official_release() {
        let error =
            format!("Could not download tldr pages from {RELEASE}/tldr-pages.en.zip: Err(Io(Kind(UnexpectedEof)))");
        assert!(transport_failure(&error));
        assert!(!transport_failure(
            &error.replace("UnexpectedEof", "InvalidCertificate")
        ));
        assert!(!transport_failure(&error.replace(RELEASE, "https://example.invalid")));
        assert!(languages("[updates]\narchive_source='https://example.invalid'\ndownload_languages=['en']").is_none());
        assert!(languages("[updates]\ndownload_languages=['../en']").is_none());
    }

    fn archive(path: &Path, extra: &str) -> Result<()> {
        let mut zip = ZipWriter::new(File::create(path)?);
        for name in ["LICENSE.md", "pages/common/tar.md", "pages.fr/common/tar.md", extra] {
            zip.start_file(format!("tldr-main/{name}"), SimpleFileOptions::default())?;
            zip.write_all(name.as_bytes())?;
        }
        zip.finish()?;
        Ok(())
    }

    #[test]
    fn repository_snapshot_installs_only_requested_languages_and_preserves_the_license() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let archive_path = dir.path().join("snapshot.zip");
        let candidate = dir.path().join("candidate");
        let live = dir.path().join("tldr-pages");
        let requested = BTreeSet::from(["en".to_owned(), "zh".to_owned()]);
        archive(&archive_path, "pages.zh/osx/tar.md")?;
        extract(&archive_path, &candidate, &requested)?;
        publish(&candidate, &live, &requested, false)?;
        assert_eq!(
            fs::read_to_string(live.join("pages.en/common/tar.md"))?,
            "pages/common/tar.md"
        );
        assert_eq!(
            fs::read_to_string(live.join("pages.zh/osx/tar.md"))?,
            "pages.zh/osx/tar.md"
        );
        assert!(live.join("pages.zh/LICENSE.md").is_file());
        assert!(!live.join("pages.fr").exists());
        Ok(())
    }

    #[test]
    fn incomplete_update_preserves_previous_cache_until_every_language_is_ready() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let candidate = dir.path().join("candidate");
        let live = dir.path().join("tldr-pages");
        let requested = BTreeSet::from(["en".to_owned(), "zh".to_owned()]);
        fs::create_dir(&live)?;
        fs::write(live.join("previous"), "old")?;
        fs::create_dir_all(candidate.join("pages.en/common"))?;
        fs::write(candidate.join("pages.en/common/git.md"), "git")?;
        fs::create_dir_all(candidate.join("pages.zh/common"))?;
        fs::write(candidate.join("pages.zh/LICENSE.md"), "license")?;
        assert!(publish(&candidate, &live, &requested, true).is_err());
        assert_eq!(fs::read_to_string(live.join("previous"))?, "old");
        fs::write(candidate.join("pages.zh/common/git.md"), "git")?;
        publish(&candidate, &live, &requested, true)?;
        assert!(live.join("pages.zh/common/git.md").is_file());
        assert!(candidate.join("previous").is_file());
        Ok(())
    }

    #[test]
    fn failed_swap_recovers_and_never_overwrites_a_pending_backup() -> Result<()> {
        let root = tempfile::tempdir()?;
        let live = root.path().join("tldr-pages");
        let staged = root.path().join("candidate");
        fs::create_dir(&live)?;
        fs::create_dir(&staged)?;
        fs::write(live.join("last"), b"original")?;
        let backup = root.path().join(".topgrade-previous-pages");
        for rollback_fails in [false, true] {
            let result = swap_with_rollback(&staged, &live, true, |from, to| {
                if from == staged || (rollback_fails && from == backup) {
                    bail!("injected move failure");
                }
                Ok(fs::rename(from, to)?)
            });
            assert!(result.is_err());
            let previous = if rollback_fails { &backup } else { &live };
            assert_eq!(fs::read(previous.join("last"))?, b"original");
        }
        assert!(
            swap_with_rollback(&staged, &live, false, |_, _| panic!(
                "pending backup must block publish"
            ))
            .is_err()
        );
        assert_eq!(fs::read(backup.join("last"))?, b"original");
        Ok(())
    }

    #[test]
    fn cache_paths_reject_aliases_and_device_names() {
        for unsafe_name in [
            "",
            ".",
            "..",
            ".. ",
            "aux.md",
            "CoM1.md",
            "lpt4.txt",
            "NUL",
            "x:y",
            "a/b",
            "a\\b",
            "COM¹.md",
            "Lpt³.doc",
            "nul .txt",
            "CONIN$.md",
            "has*wildcard",
        ] {
            assert!(!page_segment(unsafe_name), "{unsafe_name}");
        }
        assert!(page_segment("command.md") && page_segment("common"));
    }

    #[test]
    fn invalid_or_truncated_archives_cannot_escape_staging() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let archive_path = dir.path().join("snapshot.zip");
        let requested = BTreeSet::from(["en".to_owned()]);
        archive(&archive_path, "pages/../escape.md")?;
        assert!(extract(&archive_path, &dir.path().join("candidate"), &requested).is_err());
        assert!(!dir.path().join("candidate/escape.md").exists());
        fs::write(&archive_path, b"PK")?;
        assert!(extract(&archive_path, &dir.path().join("truncated"), &requested).is_err());
        Ok(())
    }
}
