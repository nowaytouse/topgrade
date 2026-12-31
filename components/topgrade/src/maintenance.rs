//! One non-blocking lock for an entire maintenance run. Platform adapters
//! choose the state directory and may require additional admission checks.

mod ai;
pub(crate) use studio_core::archive;
pub(crate) mod dependencies;
pub(crate) mod docker;
pub(crate) mod gradle;
pub(crate) mod https;
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) mod tar;
// Linux has no managed KDE installer. Exercise the same channel rules in its test build.
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) mod krita;
pub(crate) mod npm;
pub(crate) mod nushell;
pub(crate) mod profile;
mod projects;
pub(crate) mod python;
pub(crate) mod rake;
pub(crate) mod skills;
pub(crate) mod sqlite;
pub(crate) mod state;
pub(crate) mod tool_updates;
pub(crate) mod versions;
pub(crate) mod zig;

use color_eyre::eyre::{Context, Result, bail};
#[cfg(test)]
use std::fs;
use std::{fs::File, path::Path};

pub(crate) fn lock(state: &Path) -> Result<File> {
    match studio_core::locking::maintenance(state) {
        Ok(lock) => Ok(lock),
        Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
            bail!("Another Topgrade maintenance operation is running. Try again after it finishes.")
        }
        Err(error) => Err(error).wrap_err_with(|| format!("Cannot acquire maintenance lock in {}", state.display())),
    }
}

#[cfg(target_os = "macos")]
pub(crate) use crate::studio::lock_cli_run;

#[cfg(windows)]
pub(crate) struct WindowsLock {
    pub(crate) dir: std::path::PathBuf,
    _file: File,
}

#[cfg(windows)]
impl WindowsLock {
    pub(crate) fn acquire(dir: std::path::PathBuf) -> Result<Self> {
        Ok(Self {
            _file: lock(&dir)?,
            dir,
        })
    }

    #[cfg(feature = "self-update")]
    pub(crate) fn release_for_restart(&self) -> Result<()> {
        Ok(self._file.unlock()?)
    }
}

#[cfg(windows)]
pub(crate) fn lock_cli_run() -> Result<WindowsLock> {
    WindowsLock::acquire(studio_core::locking::maintenance_dir()?)
}

#[cfg(target_os = "linux")]
pub(crate) fn lock_cli_run() -> Result<File> {
    lock(&studio_core::locking::maintenance_dir()?)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[cfg(target_os = "linux")]
    #[test]
    fn shared_home_uses_root_identity_not_environment_labels() -> Result<()> {
        let state = tempfile::tempdir()?;
        let host = fs::metadata("/")?;
        let container = fs::metadata(state.path())?;
        let lock_for_root = |base: &Path, root: &fs::Metadata| lock(&studio_core::locking::linux_state(base, root));
        let _parent = lock_for_root(state.path(), &host)?;
        let _child = lock_for_root(state.path(), &container)?;
        assert!(lock_for_root(state.path(), &host).is_err());
        assert!(lock_for_root(state.path(), &container).is_err());
        Ok(())
    }

    #[test]
    fn contends_until_drop_and_never_truncates() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let guard = lock(dir.path())?;
        assert!(
            lock(dir.path())
                .unwrap_err()
                .to_string()
                .contains("maintenance operation is running")
        );
        // A parallel fork can retain the descriptor until exec on Unix.
        #[cfg(unix)]
        guard.unlock()?;
        drop(guard);
        drop(lock(dir.path())?);
        let path = dir.path().join("maintenance.lock");
        fs::write(&path, b"unrelated")?;
        assert!(lock(dir.path()).is_err());
        assert_eq!(fs::read(&path)?, b"unrelated");
        Ok(())
    }

    #[test]
    fn private_resource_locks_reject_nonempty_files_and_unsafe_aliases() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let file = temp.path().join("mutation.lock");
        let acquire = || studio_core::locking::lock_empty(&file);
        fs::write(&file, b"not a lock")?;
        assert!(acquire().is_err());
        assert_eq!(fs::read(&file)?, b"not a lock");
        fs::remove_file(&file)?;
        drop(acquire()?);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&file, fs::Permissions::from_mode(0o644))?;
            assert!(acquire().is_err());
            #[cfg(target_os = "macos")]
            drop(studio_core::locking::lock_legacy_empty(&file)?);
            fs::set_permissions(&file, fs::Permissions::from_mode(0o600))?;
        }
        fs::hard_link(&file, temp.path().join("unrelated"))?;
        assert!(acquire().is_err());
        fs::remove_file(&file)?;
        fs::create_dir(&file)?;
        assert!(acquire().is_err());
        Ok(())
    }

    #[test]
    fn refuses_linked_lock_files() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("maintenance.lock");
        drop(lock(dir.path())?);
        fs::hard_link(&path, dir.path().join("other"))?;
        assert!(lock(dir.path()).is_err());
        #[cfg(unix)]
        {
            fs::remove_file(&path)?;
            std::os::unix::fs::symlink(dir.path().join("other"), &path)?;
            assert!(lock(dir.path()).is_err());
        }
        Ok(())
    }
}
