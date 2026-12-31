//! File locks used by the CLI and Studio. Keep path selection, admission
//! and intentional descriptor hand-off separate from lock acquisition.
use crate::input::{is_link, unchanged};
#[cfg(unix)]
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
#[cfg(any(windows, target_os = "linux"))]
use std::path::PathBuf;
use std::{
    fs::{self, File, Metadata, OpenOptions},
    io,
    path::Path,
};

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

#[cfg(unix)]
use crate::input::account_owned as owner;

fn check_path(metadata: &Metadata, _private: bool, empty: bool) -> io::Result<()> {
    if !metadata.is_file() || is_link(metadata) || (empty && metadata.len() != 0) {
        return Err(invalid("Unexpected lock file type or contents"));
    }
    #[cfg(unix)]
    if !owner(metadata, _private) || metadata.nlink() != 1 {
        return Err(invalid("Unsafe lock ownership, permissions or link count"));
    }
    Ok(())
}

/// Acquire one empty private lock without truncating or replacing a file.
/// The returned handle owns the lock. No process or environment variable
/// can opt out of contention.
pub fn lock_empty(path: &Path) -> io::Result<File> {
    acquire(path, true, true)
}

/// Older Mac updaters created empty locks with the account umask.
/// Other users must still have no write permission.
#[cfg(any(target_os = "macos", all(test, unix)))]
pub fn lock_legacy_empty(path: &Path) -> io::Result<File> {
    acquire(path, false, true)
}

/// Engine and installer locks can hold existing state. Never truncate it.
pub fn lock_private_state(path: &Path) -> io::Result<File> {
    acquire(path, true, false)
}

fn acquire(path: &Path, private: bool, empty: bool) -> io::Result<File> {
    let parent = path
        .parent()
        .ok_or_else(|| invalid("Missing lock parent"))?;
    let directory = fs::symlink_metadata(parent)?;
    if !path.is_absolute() || !directory.is_dir() || is_link(&directory) {
        return Err(invalid("Unsafe lock directory"));
    }
    #[cfg(unix)]
    if !owner(&directory, false) {
        return Err(invalid("Unsafe lock directory owner or permissions"));
    }
    let before = match fs::symlink_metadata(path) {
        Ok(meta) => {
            check_path(&meta, private, empty)?;
            Some(meta)
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => None,
        Err(err) => return Err(err),
    };
    let mut options = OpenOptions::new();
    options.read(true).write(true).create(true).truncate(false);
    #[cfg(unix)]
    options
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ, FILE_SHARE_WRITE,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    check_path(&opened, private, empty)?;
    if let Some(meta) = before
        && !unchanged(&meta, &opened)?
    {
        return Err(invalid("Lock changed while opening"));
    }
    #[cfg(windows)]
    if crate::input::file_info(&file)?.nNumberOfLinks != 1 {
        return Err(invalid("Unsafe lock link count"));
    }
    file.try_lock()?;
    let held = fs::symlink_metadata(path)?;
    check_path(&held, private, empty)?;
    if !unchanged(&opened, &held)? {
        return Err(invalid("Lock changed during acquisition"));
    }
    Ok(file)
}

/// Both macOS entry points must use this exact account-relative location.
/// The account adapter still checks pending operations and descriptor handoff.
pub const MAC_STATE: &str = "Library/Application Support/LTSC Studio";

/// All supported hosts use this filename. macOS prepares its account
/// directory and performs recovery checks in its own adapter.
pub fn maintenance(state: &Path) -> io::Result<File> {
    if !state.is_absolute() {
        return Err(invalid("Expected an absolute maintenance directory"));
    }
    #[cfg(any(windows, target_os = "linux"))]
    crate::output::prepare_user_root(state)?;
    lock_empty(&state.join("maintenance.lock"))
}

#[cfg(any(windows, target_os = "linux"))]
fn inspect_base(path: &Path) -> io::Result<()> {
    crate::input::absolute_directory_path(path)?;
    match crate::input::user_directory(path, false) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

#[cfg(windows)]
pub fn maintenance_dir() -> io::Result<PathBuf> {
    let local =
        std::env::var_os("LOCALAPPDATA").ok_or_else(|| invalid("LOCALAPPDATA is missing"))?;
    let base = PathBuf::from(local);
    inspect_base(&base)?;
    Ok(base.join("Topgrade"))
}

#[cfg(target_os = "linux")]
pub fn maintenance_dir() -> io::Result<PathBuf> {
    let base = std::env::var_os("XDG_STATE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .or_else(|| std::env::home_dir().map(|home| home.join(".local/state")))
        .ok_or_else(|| invalid("Missing Topgrade state directory"))?;
    inspect_base(&base)?;
    inspect_base(&base.join("topgrade"))?;
    Ok(linux_state(&base, &fs::metadata("/")?))
}

/// Toolbx and Distrobox may share HOME with their parent. Scope by the
/// actual root filesystem, never by a caller-controlled display prefix.
#[cfg(target_os = "linux")]
pub fn linux_state(base: &Path, root: &Metadata) -> PathBuf {
    base.join("topgrade")
        .join(format!("{}-{}", root.dev(), root.ino()))
}

#[cfg(test)]
#[test]
fn state_lock_preserves_contents_and_legacy_mode_does_not_relax_private_locks() -> io::Result<()> {
    let root = std::env::temp_dir().canonicalize()?.join(format!(
        "topgrade-lock-{}-{}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_nanos()
    ));
    fs::create_dir(&root)?;
    let path = root.join("lock");
    drop(lock_empty(&path)?);
    fs::write(&path, b"state")?;
    assert!(lock_empty(&path).is_err());
    let held = lock_private_state(&path)?;
    assert_eq!(
        lock_private_state(&path).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    held.unlock()?;
    drop(held);
    assert_eq!(fs::read(&path)?, b"state");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        assert!(lock_legacy_empty(&path).is_err());
        fs::write(&path, b"")?;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644))?;
        assert!(lock_empty(&path).is_err());
        assert!(lock_private_state(&path).is_err());
        drop(lock_legacy_empty(&path)?);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o664))?;
        assert!(lock_legacy_empty(&path).is_err());
    }
    fs::remove_file(path)?;
    fs::remove_dir(root)
}
