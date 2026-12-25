//! A staged set includes the receipt as its last member. A crash leaves the originals
//! and journal in pending-update; never assume a previous transaction completed.
use super::*;
use std::io::Write;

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
    ensure!(exists(dir)? && dir.is_dir(), "Invalid plugin directory");
    let mut map = Map::new();
    for entry in walkdir::WalkDir::new(dir).follow_links(false) {
        let entry = entry?;
        let path = entry.path();
        plain(path)?;
        if path.is_dir() {
            continue;
        }
        ensure!(path.is_file(), "Non-file in plugin");
        if path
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
        if dir.ends_with("blender_layer2") && name == "blender_layer2.action" {
            name = "blender_layer_shortcuts.action".into()
        }
        ensure!(map.insert(name, sha(path)?).is_none(), "Duplicate plugin action");
    }
    Ok(map)
}

pub(super) fn stamp(path: &Path) -> Result<String> {
    plain(path)?;
    if path.is_dir() {
        Ok(fingerprint(&files(path)?))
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
    fn check(&self) -> Result<()> {
        plain(self.dest.parent().context("Missing parent")?)?;
        let now = exists(&self.dest)?.then(|| stamp(&self.dest)).transpose()?;
        ensure!(
            now == self.old && stamp(&self.staged)? == self.next,
            "Krita resources changed during preparation"
        );
        Ok(())
    }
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
    let pending = state.join(PENDING);
    fs::create_dir(&pending)?;
    let mut moved = 0;
    let mut originals = 0;
    let result = (|| -> Result<()> {
        let mut log = fs::File::create_new(pending.join("journal.json"))?;
        serde_json::to_writer_pretty(&mut log, changes)?;
        log.flush()?;
        log.sync_all()?;
        for (i, c) in changes.iter().enumerate() {
            c.check()?;
            guard()?;
            if c.old.is_some() {
                fs::rename(&c.dest, pending.join(i.to_string()))?;
            }
            originals = i + 1;
            ensure!(!exists(&c.dest)?, "Resource appeared while committing");
            fs::rename(&c.staged, &c.dest)?;
            moved = i + 1;
        }
        for c in changes {
            ensure!(stamp(&c.dest)? == c.next, "Krita readback failed");
        }
        verify()
    })();
    if let Err(err) = result {
        for (i, c) in changes[..originals].iter().enumerate().rev() {
            if i < moved {
                ensure!(stamp(&c.dest)? == c.next, "Concurrent edit; inspect pending-update");
                fs::rename(&c.dest, &c.staged)?;
            }
            if let Some(old) = &c.old {
                ensure!(!exists(&c.dest)?, "Concurrent edit; inspect pending-update");
                fs::rename(pending.join(i.to_string()), &c.dest)?;
                ensure!(
                    stamp(&c.dest)? == *old,
                    "Failed to restore resource; inspect pending-update"
                );
            }
        }
        fs::remove_dir_all(pending)?;
        return Err(err.wrap_err("Krita update rolled back"));
    }
    // Do not leave an ambiguous half-cleaned journal if deleting old files fails.
    let retired = tempfile::tempdir_in(state)?;
    fs::rename(&pending, retired.path().join("committed"))?;
    retired.close()?;
    Ok(())
}
