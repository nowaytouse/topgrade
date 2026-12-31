//! A staged set includes the receipt as its last member. A crash leaves the originals
//! and journal in pending-update; never assume a previous transaction completed.
use super::*;
use crate::maintenance::state::move_exclusive;
use studio_core::output::{create_journal, hold_directory};

pub(super) fn exists(path: &Path) -> Result<bool> {
    match fs::symlink_metadata(path) {
        Ok(_) => {
            plain(path)?;
            Ok(true)
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn files(dir: &Path) -> Result<Map> {
    inventory(dir, true)
}

// The upstream catalog ignores bytecode and maps a legacy action alias.
// The local transaction must also notice those changes and empty directories.
fn inventory(dir: &Path, catalog: bool) -> Result<Map> {
    ensure!(exists(dir)? && dir.is_dir(), "Invalid plugin directory");
    let mut map = Map::new();
    for entry in walkdir::WalkDir::new(dir).follow_links(false) {
        let entry = entry?;
        let path = entry.path();
        plain(path)?;
        if path.is_dir() {
            if !catalog && path != dir {
                let name = path
                    .strip_prefix(dir)?
                    .to_str()
                    .context("Invalid plugin folder")?
                    .replace('\\', "/");
                ensure!(
                    map.insert(format!("{name}/"), String::new()).is_none(),
                    "Duplicate plugin directory"
                );
            }
            continue;
        }
        ensure!(path.is_file(), "Non-file in plugin");
        if catalog
            && path
                .parent()
                .and_then(Path::file_name)
                .is_some_and(|p| p == "__pycache__")
            && path.extension().is_some_and(|ext| ext == "pyc")
        {
            continue;
        }
        let mut name = path
            .strip_prefix(dir)?
            .to_str()
            .context("Invalid plugin filename")?
            .replace('\\', "/");
        if catalog && dir.ends_with("blender_layer2") && name == "blender_layer2.action" {
            name = "blender_layer_shortcuts.action".into()
        }
        ensure!(map.insert(name, sha(path)?).is_none(), "Duplicate plugin action");
    }
    Ok(map)
}

pub(super) fn stamp(path: &Path) -> Result<String> {
    plain(path)?;
    if path.is_dir() {
        Ok(fingerprint(&inventory(path, false)?))
    } else {
        sha(path)
    }
}

#[derive(Serialize)]
pub(super) struct Change {
    dest: PathBuf,
    staged: PathBuf,
    old: Option<String>,
    next: String,
}
impl Change {
    pub(super) fn new(dest: PathBuf, staged: PathBuf, old: Option<String>) -> Result<Self> {
        let next = stamp(&staged)?;
        Ok(Self {
            dest,
            staged,
            old,
            next,
        })
    }
    pub(super) fn check(&self) -> Result<()> {
        for path in [&self.dest, &self.staged] {
            studio_core::input::check_directory(path.parent().context("Missing parent")?)?;
        }
        let now = exists(&self.dest)?.then(|| stamp(&self.dest)).transpose()?;
        ensure!(
            now == self.old && stamp(&self.staged)? == self.next,
            "Krita resources changed during preparation"
        );
        Ok(())
    }
}

const LOG: &str = "journal.json";

fn review(dir: &Path, journal: &[u8], backups: &[Change]) -> Result<()> {
    studio_core::input::check_directory(dir)?;
    ensure!(
        crate::input::read_regular(&dir.join(LOG), journal.len() as u64)? == journal,
        "Krita transaction journal changed"
    );
    let mut expected = 1;
    for (i, c) in backups.iter().enumerate() {
        if let Some(old) = &c.old {
            ensure!(
                stamp(&dir.join(i.to_string()))? == *old,
                "Krita backup changed. Inspect pending-update"
            );
            expected += 1;
        }
    }
    let mut found = 0;
    for entry in fs::read_dir(dir)? {
        entry?;
        found += 1;
        ensure!(found <= expected, "Unexpected files in Krita transaction directory");
    }
    ensure!(found == expected, "Incomplete Krita transaction directory");
    Ok(())
}

pub(super) fn apply(
    state: &Path,
    changes: &[Change],
    guard: impl Fn() -> Result<()>,
    verify: impl FnOnce() -> Result<()>,
) -> Result<()> {
    for change in changes {
        change.check()?
    }
    let journal = serde_json::to_vec_pretty(changes)?;
    let pending = state.join(PENDING);
    let log = pending.join(LOG);
    let _state = hold_directory(state)?;
    crate::ctrlc::check()?;
    fs::create_dir(&pending)?;
    let held = hold_directory(&pending)?;
    let mut published = false;
    if let Err(error) = create_journal(&log, &journal, || published = true) {
        drop(held);
        if !published {
            // Never remove another entry that appeared after create_dir.
            fs::remove_dir(&pending)?;
        }
        return Err(error.into());
    }
    let record = studio_core::input::open_regular(&log)?;
    let mut moved = 0;
    let mut originals = 0;
    let result = (|| -> Result<()> {
        for (i, c) in changes.iter().enumerate() {
            guard()?;
            crate::ctrlc::check()?;
            c.check()?;
            if i == 0 {
                review(&pending, &journal, &[])?;
            }
            let backup = pending.join(i.to_string());
            if c.old.is_some() {
                move_exclusive(&c.dest, &backup)?;
            }
            originals = i + 1;
            if let Some(old) = &c.old {
                ensure!(stamp(&backup)? == *old, "Krita original changed during activation");
            }
            move_exclusive(&c.staged, &c.dest)?;
            moved = i + 1;
            ensure!(stamp(&c.dest)? == c.next, "Krita activation readback failed");
        }
        crate::ctrlc::check()?;
        verify()?;
        for c in changes {
            ensure!(
                stamp(&c.dest)? == c.next && !exists(&c.staged)?,
                "Krita resource changed during verification"
            );
        }
        review(&pending, &journal, changes)
    })();
    if let Err(err) = result {
        // Validate every original before touching even the last installed file.
        review(&pending, &journal, &changes[..originals])?;
        for (i, c) in changes[..originals].iter().enumerate().rev() {
            if i < moved {
                ensure!(stamp(&c.dest)? == c.next, "Concurrent edit. Inspect pending-update");
                move_exclusive(&c.dest, &c.staged)?;
                ensure!(
                    stamp(&c.staged)? == c.next,
                    "Moved resource changed. Inspect pending-update"
                );
            }
            if let Some(old) = &c.old {
                let backup = pending.join(i.to_string());
                ensure!(stamp(&backup)? == *old, "Krita backup changed. Inspect pending-update");
                move_exclusive(&backup, &c.dest)?;
                ensure!(
                    stamp(&c.dest)? == *old,
                    "Failed to restore resource. Inspect pending-update"
                );
            }
        }
        review(&pending, &journal, &[])?;
        drop(record);
        fs::remove_file(&log)?;
        drop(held);
        fs::remove_dir(&pending)?;
        return Err(err.wrap_err("Krita update rolled back"));
    }
    let retired = tempfile::tempdir_in(state)?;
    let committed = retired.path().join("committed");
    drop(record);
    drop(held);
    move_exclusive(&pending, &committed)?;
    // The name was released for the move. Revalidate the relocated contents
    // before permitting recursive cleanup of this private retired directory.
    if let Err(error) = review(&committed, &journal, changes) {
        let path = retired.keep();
        return Err(error.wrap_err(format!(
            "Krita update committed. Review retained files in {}",
            path.display()
        )));
    }
    retired.close()?;
    Ok(())
}
