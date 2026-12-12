//! Stage tealdeer's multilingual cache. GitHub release assets and codeload use different hosts.
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{self, Read},
    path::Path,
};

use color_eyre::eyre::{Context, Result, bail, ensure};
use zip::ZipArchive;

use super::{check_dir, exists, move_directory, tool_command};
use crate::{
    command::{CommandExt, display_output},
    error::NoAutomaticRetry,
    executor::Executor,
};

const RELEASE: &str = "https://github.com/tldr-pages/tldr/releases/latest/download";
const SOURCE: &str = "https://codeload.github.com/tldr-pages/tldr/zip/refs/heads/main";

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
    let Some(requested) = fs::read_to_string(&config).ok().and_then(|s| languages(&s)) else {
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
    stage(&mut command, &cache, &requested).wrap_err(NoAutomaticRetry("TLDR cache update failed".into()))
}

fn stage(command: &mut Executor, cache: &Path, requested: &BTreeSet<String>) -> Result<()> {
    fs::create_dir_all(cache)?;
    check_dir(cache, false)?;
    let lock = File::open(cache)?;
    lock.try_lock().wrap_err("Another TLDR update is active")?;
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
        tool_command(Path::new("/usr/bin/curl"))?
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
        for page in walkdir::WalkDir::new(&dir).min_depth(2).max_depth(2) {
            let page = page?;
            if page.file_type().is_file()
                && page.path().extension().is_some_and(|ext| ext == "md")
                && page.metadata()?.len() > 0
            {
                found = true;
                break;
            }
        }
        ensure!(found, "No usable TLDR pages for {language}");
    }
    move_directory(candidate, live, replacing)
}

fn extract(file: &Path, dest: &Path, requested: &BTreeSet<String>) -> Result<()> {
    let mut zip = ZipArchive::new(File::open(file)?)?;
    ensure!(zip.len() <= 150_000, "Too many TLDR entries");
    zip.validate_header_consistency()?;
    let mut remaining = 128 * 1024 * 1024u64;
    let mut license = Vec::new();
    zip.by_name("tldr-main/LICENSE.md")?
        .take(65537)
        .read_to_end(&mut license)?;
    ensure!(
        (1..=65536).contains(&license.len()),
        "Missing or oversized TLDR license"
    );
    for i in 0..zip.len() {
        let entry = zip.by_index(i)?;
        let Some(path) = std::str::from_utf8(entry.name_raw())?.strip_prefix("tldr-main/") else {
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
            !entry.is_symlink()
                && !matches!(platform, "" | "." | "..")
                && name.ends_with(".md")
                && !name.contains('/')
                && !path.contains(['\\', ':', '\0']),
            "Unsafe TLDR entry"
        );
        let directory = dest.join(format!("pages.{lang}")).join(platform);
        fs::create_dir_all(&directory)?;
        let size = entry.size();
        ensure!(
            size > 0 && size <= remaining && size <= 1024 * 1024,
            "Invalid TLDR page size"
        );
        let mut output = File::create_new(directory.join(name))?;
        ensure!(
            io::copy(&mut entry.take(size + 1), &mut output)? == size,
            "Incomplete TLDR page"
        );
        remaining -= size;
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
