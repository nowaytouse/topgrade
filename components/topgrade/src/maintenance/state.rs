//! Bounded maintenance state. Write a sibling, sync, publish, then read it back.
use crate::input::{check_dir, exists, is_link, read_regular};
use color_eyre::eyre::{Context, ContextCompat, Result, ensure};
use serde_json::Value;
#[cfg(test)]
use std::fs;
use std::path::{Path, PathBuf};
use studio_core::output::{Directories, Policy, prepare_user_root, user_directories};

/// Publish without replacing an unrelated destination. Never emulate this
/// with an existence check followed by an overwriting rename.
pub(crate) fn move_exclusive(source: &Path, dest: &Path) -> Result<()> {
    let moved = studio_core::output::move_exclusive(source, dest);
    moved.wrap_err_with(|| {
        format!(
            "Could not move into {} without overwriting an existing path",
            dest.display()
        )
    })
}

/// An exchange must leave both trees available continuously. Keep Windows
/// recovery operations separate since that API has no atomic directory swap.
#[cfg(unix)]
pub(crate) fn move_directory(source: &Path, dest: &Path, swap: bool) -> Result<()> {
    if swap {
        Ok(studio_core::output::exchange(source, dest)?)
    } else {
        move_exclusive(source, dest)
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn directory_id(path: &Path) -> Result<(u64, u64)> {
    use std::{fs, os::unix::fs::MetadataExt};
    check_dir(path, false)?;
    let metadata = fs::symlink_metadata(path)?;
    Ok((metadata.dev(), metadata.ino()))
}

/// Keep the old installation until both names and the selected runtime
/// verify. An interrupted or unsafe rollback must leave both trees intact.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn publish_runtime(
    label: &str,
    mut stage: tempfile::TempDir,
    candidate: &Path,
    target: &Path,
    previous: Option<(u64, u64)>,
    validate: impl FnOnce() -> Result<()>,
) -> Result<()> {
    use std::fs;
    ensure!(
        candidate != stage.path() && !target.starts_with(stage.path()) && !stage.path().starts_with(target),
        "Invalid {label} staging paths"
    );
    user_directories(
        stage.path(),
        candidate.strip_prefix(stage.path())?,
        Directories::Require,
    )?;
    let staging = directory_id(stage.path())?;
    let proposed = directory_id(candidate)?;
    if let Some(previous) = previous {
        ensure!(
            directory_id(target)? == previous,
            "Existing {label} runtime changed before repair"
        );
    }
    move_directory(candidate, target, previous.is_some())?;
    stage.disable_cleanup(true);
    let check_both = || -> Result<()> {
        ensure!(
            directory_id(stage.path())? == staging,
            "{label} staging directory changed"
        );
        if let Some(previous) = previous {
            ensure!(directory_id(candidate)? == previous, "{label} backup changed");
        }
        ensure!(directory_id(target)? == proposed, "Published {label} runtime changed");
        Ok(())
    };
    let result = (|| {
        check_both()?;
        fs::File::open(candidate.parent().context("Missing staging parent")?)?.sync_all()?;
        fs::File::open(target.parent().context("Missing installation parent")?)?.sync_all()?;
        validate()?;
        check_both()
    })();
    if let Err(error) = result {
        let restored = (|| -> Result<()> {
            check_both()?;
            move_directory(target, candidate, previous.is_some())?;
            ensure!(
                directory_id(candidate)? == proposed,
                "{label} candidate changed during rollback"
            );
            if let Some(previous) = previous {
                ensure!(
                    directory_id(target)? == previous,
                    "{label} rollback verification failed"
                );
            }
            fs::File::open(candidate.parent().context("Missing staging parent")?)?.sync_all()?;
            fs::File::open(target.parent().context("Missing installation parent")?)?.sync_all()?;
            Ok(())
        })();
        if let Err(rollback) = restored {
            let retained = stage.keep();
            return Err(color_eyre::eyre::eyre!(
                "{error:#}; {label} rollback could not complete: {rollback:#}. Staging retained at {}",
                retained.display()
            ));
        }
        stage.disable_cleanup(false);
        return Err(error);
    }
    if previous.is_some() {
        // The original is in the staging directory after an atomic exchange. Keep it for recovery.
        let retained = stage.keep();
        println!("{label}: previous runtime retained at {}", retained.display());
    } else {
        stage.disable_cleanup(false);
    }
    Ok(())
}

#[cfg(all(test, any(target_os = "linux", target_os = "macos")))]
#[test]
fn runtime_recovery_preserves_foreign_entries_and_the_exact_original() -> Result<()> {
    let root = tempfile::tempdir()?;
    let live = root.path().join("live");
    for previous in [false, true] {
        let stage = tempfile::tempdir_in(root.path())?;
        let candidate = stage.path().join("extracted/runtime");
        fs::create_dir_all(&candidate)?;
        let backup = if previous {
            fs::create_dir(&live)?;
            fs::write(live.join("old"), b"keep")?;
            Some(directory_id(&live)?)
        } else {
            None
        };
        let new = directory_id(&candidate)?;
        let mut reached = false;
        let failure = publish_runtime("Test", stage, &candidate, &live, backup, || {
            reached = true;
            assert_eq!(directory_id(&live)?, new);
            Err(color_eyre::eyre::eyre!("verification failed"))
        });
        assert!(reached && failure.is_err() && !candidate.exists());
        if let Some(old) = backup {
            assert_eq!(directory_id(&live)?, old);
            assert_eq!(fs::read(live.join("old"))?, b"keep");
        } else {
            assert!(!live.exists());
        }
    }
    let stage = tempfile::tempdir_in(root.path())?;
    let candidate = stage.path().join("candidate");
    fs::create_dir(&candidate)?;
    let backup = directory_id(&live)?;
    let moved = root.path().join("moved");
    let new = directory_id(&candidate)?;
    let result = publish_runtime("Test", stage, &candidate, &live, Some(backup), || {
        fs::rename(&live, &moved)?;
        fs::create_dir(&live)?;
        fs::write(live.join("foreign"), b"unrelated")?;
        Ok(())
    });
    assert!(result.is_err());
    assert_eq!(directory_id(&moved)?, new);
    assert_eq!(directory_id(&candidate)?, backup);
    assert_eq!(fs::read(candidate.join("old"))?, b"keep");
    assert_eq!(fs::read(live.join("foreign"))?, b"unrelated");
    Ok(())
}

#[cfg(test)]
#[test]
fn exclusive_publication_preserves_existing_files_and_trees() -> Result<()> {
    let root = tempfile::tempdir()?;
    let from = root.path().join("候选");
    let to = root.path().join("existing");
    fs::write(&from, b"first")?;
    fs::write(&to, b"second")?;
    assert!(move_exclusive(&from, &to).is_err());
    assert_eq!(fs::read(&from)?, b"first");
    assert_eq!(fs::read(&to)?, b"second");
    let from = root.path().join("目录");
    let to = root.path().join("published");
    fs::create_dir(&from)?;
    fs::write(from.join("old"), b"one")?;
    move_exclusive(&from, &to)?;
    fs::create_dir(&from)?;
    fs::write(from.join("new"), b"two")?;
    assert!(move_exclusive(&from, &to).is_err());
    assert_eq!(fs::read(to.join("old"))?, b"one");
    assert_eq!(fs::read(from.join("new"))?, b"two");
    #[cfg(unix)]
    {
        move_directory(&from, &to, true)?;
        assert_eq!(fs::read(from.join("old"))?, b"one");
        assert_eq!(fs::read(to.join("new"))?, b"two");
    }
    Ok(())
}

const REPORT_LIMIT: u64 = 64 * 1024 * 1024;

pub(crate) fn read_json(path: &Path) -> Result<Value> {
    Ok(read_json_with_bytes(path)?.1)
}

/// Preserve the reviewed bytes as well as the parsed value for rollback.
pub(crate) fn read_json_with_bytes(path: &Path) -> Result<(Vec<u8>, Value)> {
    let bytes = read_regular(path, REPORT_LIMIT).wrap_err_with(|| format!("Reading {}", path.display()))?;
    let value = crate::strict_json::parse(&bytes)?;
    Ok((bytes, value))
}

/// Validate each state subdirectory, including existing ancestors inside the
/// trusted root. Check-only calls do not create missing subdirectories.
pub(crate) fn directory(root: &Path, relative: &Path, create: bool) -> Result<PathBuf> {
    Ok(user_directories(
        root,
        relative,
        if create {
            Directories::Create
        } else {
            Directories::Inspect
        },
    )?)
}

pub(crate) fn reports(root: &Path) -> Result<PathBuf> {
    directory(root, Path::new("reports"), true)
}

pub(crate) fn preserve(path: &Path, original: &[u8]) -> Result<()> {
    if !exists(path)? {
        publish(path, original, false)?;
    }
    ensure!(
        read_regular(path, original.len() as u64)? == original,
        "Original file backup differs from its content address"
    );
    Ok(())
}

pub(crate) fn report_bytes(data: &Value) -> Result<Vec<u8>> {
    let mut payload = serde_json::to_vec_pretty(data)?;
    payload.push(b'\n');
    ensure!(payload.len() as u64 <= REPORT_LIMIT, "Report exceeds size limit");
    Ok(payload)
}

pub(crate) fn write_report(path: &Path, data: &Value) -> Result<()> {
    let parent = path.parent().context("Missing report directory")?;
    prepare_user_root(parent)?;
    publish(path, &report_bytes(data)?, true)
}

pub(crate) fn review_report(path: &Path) -> Result<Option<Vec<u8>>> {
    let parent = path.parent().context("Missing report directory")?;
    ensure!(path.is_absolute(), "Expected an absolute report path");
    prepare_user_root(parent)?;
    check_dir(parent, false)?;
    if !exists(path)? {
        return Ok(None);
    }
    Ok(Some(read_regular(path, REPORT_LIMIT)?))
}

pub(crate) fn save_report(path: &Path, data: &Value, previous: Option<&[u8]>) -> Result<()> {
    publish_with(path, &report_bytes(data)?, Policy::Reviewed(previous))
}

pub(crate) fn publish(path: &Path, payload: &[u8], replace: bool) -> Result<()> {
    publish_with(path, payload, if replace { Policy::Replace } else { Policy::Create })
}

pub(crate) fn publish_with(path: &Path, payload: &[u8], policy: Policy<'_>) -> Result<()> {
    let parent = path.parent().context("Missing state directory")?;
    check_dir(parent, false)?;
    if exists(path)? {
        let info = path.symlink_metadata()?;
        ensure!(
            !matches!(policy, Policy::Create | Policy::Reviewed(None)) && info.is_file() && !is_link(&info),
            "Unsafe or occupied state file: {}",
            path.display()
        );
    }
    studio_core::output::publish(path, payload, policy, |_| {
        check_dir(parent, false).map_err(|error| std::io::Error::other(error.to_string()))
    })
    .wrap_err_with(|| format!("Publishing {}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn state_writes_read_back_and_keep_existing_recovery_evidence() -> Result<()> {
        let scratch = tempfile::tempdir()?;
        let root = scratch.path();
        let dir = directory(root, Path::new("合成/review"), false)?;
        assert!(!dir.exists());
        assert!(directory(root, Path::new("../outside"), true).is_err());
        directory(root, Path::new("合成/review"), true)?;
        let file = dir.join("receipt");
        publish(&file, b"old", false)?;
        assert!(publish(&file, b"new", false).is_err());
        assert_eq!(fs::read(&file)?, b"old");
        write_report(&file, &serde_json::json!({"ok":true}))?;
        assert_eq!(read_json(&file)?["ok"], true);
        assert!(publish(&dir, b"new", true).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&file, root.join("alias"))?;
            assert!(publish(&root.join("alias"), b"new", true).is_err());
            std::os::unix::fs::symlink(&dir, root.join("link"))?;
            assert!(directory(root, Path::new("link/run"), true).is_err());
            assert!(!dir.join("run").exists());
        }
        Ok(())
    }
}
