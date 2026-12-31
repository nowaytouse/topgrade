//! Same-directory publication of bounded settings, reports and exports.
//! Callers still own their document format, permissions and recovery policy.
use crate::input::{is_link, read_regular, unchanged};
use std::{
    fs,
    io::{self, Write},
    path::Path,
};
use tempfile::TempPath;

/// A prior absence check is insufficient. Fail if even an empty
/// destination appears while a file or directory is being prepared.
pub fn move_exclusive(source: &Path, dest: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        use std::os::windows::ffi::OsStrExt;
        use windows_sys::Win32::Storage::FileSystem::MoveFileW;
        let wide = |path: &Path| -> io::Result<Vec<u16>> {
            let mut name = path.as_os_str().encode_wide().collect::<Vec<_>>();
            if name.contains(&0) {
                return Err(invalid("Invalid publication path"));
            }
            name.push(0);
            Ok(name)
        };
        let source = wide(source)?;
        let dest = wide(dest)?;
        // SAFETY: both NUL-terminated buffers remain live until the call returns.
        if unsafe { MoveFileW(source.as_ptr(), dest.as_ptr()) } == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    {
        rename_path(source, dest, false)
    }
    #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
    {
        let _ = (source, dest);
        Err(io::ErrorKind::Unsupported.into())
    }
}

#[cfg(any(target_os = "macos", target_os = "linux"))]
pub fn exchange(left: &Path, right: &Path) -> io::Result<()> {
    rename_path(left, right, true)
}

#[cfg(target_os = "macos")]
fn rename_path(source: &Path, dest: &Path, swap: bool) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let source = CString::new(source.as_os_str().as_bytes())?;
    let dest = CString::new(dest.as_os_str().as_bytes())?;
    let flags = if swap {
        libc::RENAME_SWAP
    } else {
        libc::RENAME_EXCL
    };
    // SAFETY: both NUL-terminated paths stay live for the entire call.
    if unsafe { libc::renamex_np(source.as_ptr(), dest.as_ptr(), flags) } == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn rename_path(source: &Path, dest: &Path, swap: bool) -> io::Result<()> {
    use std::{ffi::CString, os::unix::ffi::OsStrExt};
    let old = CString::new(source.as_os_str().as_bytes())?;
    let new = CString::new(dest.as_os_str().as_bytes())?;
    let flags = if swap {
        libc::RENAME_EXCHANGE
    } else {
        libc::RENAME_NOREPLACE
    };
    // SAFETY: both NUL-terminated paths live through this call. Use the
    // kernel ABI on musl too. Never emulate EXCHANGE with unlink + rename.
    let result = unsafe {
        libc::syscall(
            libc::SYS_renameat2,
            libc::AT_FDCWD,
            old.as_ptr(),
            libc::AT_FDCWD,
            new.as_ptr(),
            flags,
        )
    };
    if result != 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

#[cfg(all(test, any(windows, target_os = "macos", target_os = "linux")))]
#[test]
fn a_new_empty_directory_is_also_an_occupied_destination() -> io::Result<()> {
    let tmp = tempfile::tempdir()?;
    let candidate = tmp.path().join("staged");
    let dest = tmp.path().join("released");
    fs::create_dir(&candidate)?;
    fs::write(candidate.join("entry"), b"selected")?;
    fs::create_dir(&dest)?;
    assert!(move_exclusive(&candidate, &dest).is_err());
    assert_eq!(fs::read_dir(&dest)?.count(), 0);
    assert_eq!(fs::read(candidate.join("entry"))?, b"selected");
    Ok(())
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Directories {
    /// Validate every existing component without creating a missing one.
    Inspect,
    /// All directories must already exist.
    Require,
    /// Create missing directories one at a time.
    Create,
}

fn create_one(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    let result = {
        use std::os::unix::fs::DirBuilderExt;
        fs::DirBuilder::new().mode(0o700).create(path)
    };
    #[cfg(not(unix))]
    let result = fs::create_dir(path);
    match result {
        Ok(()) => {
            #[cfg(unix)]
            fs::File::open(
                path.parent()
                    .ok_or_else(|| invalid("Missing directory parent"))?,
            )?
            .sync_all()?;
        }
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => {}
        Err(error) => return Err(error),
    }
    crate::input::user_directory(path, false)
}

/// Resolve application-managed components below an existing account root.
/// Check the complete relative spelling before making even the first directory.
pub fn user_directories(
    root: &Path,
    relative: &Path,
    mode: Directories,
) -> io::Result<std::path::PathBuf> {
    crate::input::absolute_directory_path(root)?;
    if !relative
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)))
    {
        return Err(invalid("Expected a relative path with ordinary components"));
    }
    crate::input::user_directory(root, false)?;
    let mut path = root.to_path_buf();
    for entry in relative.components() {
        path.push(entry);
        match crate::input::user_directory(&path, false) {
            Err(error)
                if error.kind() == io::ErrorKind::NotFound && mode == Directories::Inspect => {}
            Err(error)
                if error.kind() == io::ErrorKind::NotFound && mode == Directories::Create =>
            {
                create_one(&path)?
            }
            result => result?,
        }
    }
    Ok(path)
}

/// A configured absolute directory can be missing. Never create through a
/// redirected nearest parent. Only the selected root and its newly created
/// suffix must be account-owned, not an OS-provided ancestor such as /tmp.
pub fn prepare_user_root(path: &Path) -> io::Result<()> {
    crate::input::absolute_directory_path(path)?;
    let mut parent = path;
    loop {
        match crate::input::check_directory(parent) {
            Ok(()) => break,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                parent = parent
                    .parent()
                    .ok_or_else(|| invalid("Missing root directory"))?;
            }
            Err(error) => return Err(error),
        }
    }
    let mut current = parent.to_owned();
    for part in path
        .strip_prefix(parent)
        .map_err(|_| invalid("Missing root prefix"))?
        .components()
    {
        current.push(part);
        create_one(&current)?;
    }
    crate::input::user_directory(path, false)
}

#[derive(Clone, Copy)]
pub enum Policy<'a> {
    /// A managed document whose previous contents need no review.
    Replace,
    /// Compare the original bytes immediately before committing. If there
    /// was no document, the commit itself must also refuse replacement.
    Reviewed(Option<&'a [u8]>),
    /// Publish a new file without replacing pending evidence.
    Create,
    /// Preserve the user export contract: require hard-link support.
    Export,
}

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

use crate::input::check_directory;

fn hold_writer(file: &fs::File) -> io::Result<()> {
    // On Windows snapshot sharing already denies writes and replacement
    // while allowing live history reads. Unix locks are advisory.
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        file.try_lock()?;
        let metadata = file.metadata()?;
        // SAFETY: geteuid has no arguments and cannot fail.
        if metadata.nlink() != 1
            || metadata.mode() & 0o022 != 0
            || metadata.uid() != unsafe { libc::geteuid() }
        {
            return Err(invalid("Unsafe journal owner, permissions or link count"));
        }
    }
    #[cfg(windows)]
    if crate::input::file_info(file)?.nNumberOfLinks != 1 {
        return Err(invalid("Unsafe journal link count"));
    }
    Ok(())
}

/// Create a new private log with one writer and concurrent live readers.
/// Never replace a pending journal, including an existing empty file.
pub fn create_log(path: &Path) -> io::Result<fs::File> {
    let mut options = fs::OpenOptions::new();
    options.read(true).write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .share_mode(FILE_SHARE_READ);
    }
    let file = options.open(path)?;
    hold_writer(&file)?;
    let metadata = file.metadata()?;
    if metadata.len() != 0 || !unchanged(&metadata, &path.symlink_metadata()?)? {
        return Err(invalid("Journal changed during creation"));
    }
    Ok(file)
}

/// Reopen an already authenticated journal for recovery. Only a trailing,
/// unterminated record may be discarded, and only if the entire reviewed
/// snapshot (including its tail) still matches the held writable file.
pub fn resume_log(path: &Path, reviewed: &[u8], valid_len: u64) -> io::Result<fs::File> {
    use std::io::{Seek, SeekFrom};
    let (prefix, _) = crate::json::complete_lines(reviewed);
    if prefix.is_empty() || valid_len != prefix.len() as u64 {
        return Err(invalid("Invalid recovery journal boundary"));
    }
    let size = reviewed.len() as u64;
    let mut file = crate::input::open_for_update(path, size)?;
    hold_writer(&file)?;
    let before = file.metadata()?;
    if crate::input::read_named(path, &file, size)? != reviewed
        || !unchanged(&before, &path.symlink_metadata()?)?
    {
        return Err(invalid("Recovery journal changed after inspection"));
    }
    if size != valid_len {
        file.set_len(valid_len)?;
        file.sync_all()?;
    }
    file.seek(SeekFrom::Start(valid_len))?;
    let ready = file.metadata()?;
    if ready.len() != valid_len || !unchanged(&ready, &path.symlink_metadata()?)? {
        return Err(invalid("Recovery journal changed during resume"));
    }
    Ok(file)
}

/// A private temporary directory. Never recursively remove a replacement
/// that appeared at the original name while a child process was running.
pub struct Workspace {
    path: std::path::PathBuf,
    directory: Option<fs::File>,
    output: Option<&'static str>,
}

/// Also deny deleting or renaming this selected directory on Windows.
/// Unix callers must independently verify the identity before reuse.
pub fn hold_directory(path: &Path) -> io::Result<fs::File> {
    open_directory(path, true)
}

fn open_directory(path: &Path, hold_name: bool) -> io::Result<fs::File> {
    #[cfg(not(windows))]
    let _ = hold_name;
    check_directory(path)?;
    let mut options = fs::File::options();
    options.read(true);
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_BACKUP_SEMANTICS, FILE_FLAG_OPEN_REPARSE_POINT,
        };
        options.custom_flags(FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OPEN_REPARSE_POINT);
        if hold_name {
            use windows_sys::Win32::Storage::FileSystem::{FILE_SHARE_READ, FILE_SHARE_WRITE};
            options.share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE);
        }
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_DIRECTORY | libc::O_NOFOLLOW);
    }
    let file = options.open(path)?;
    let info = file.metadata()?;
    if !info.is_dir() || is_link(&info) {
        return Err(invalid("Unsafe workspace directory"));
    }
    Ok(file)
}

impl Workspace {
    pub fn new(prefix: &str) -> io::Result<Self> {
        if !crate::input::portable_component(prefix) || !std::env::temp_dir().is_absolute() {
            return Err(invalid("Unsafe temporary directory or prefix"));
        }
        Self::within(&std::env::temp_dir().canonicalize()?, prefix)
    }

    /// Keep staging on the destination filesystem for atomic publication.
    /// The caller selects an existing parent and must check it before use.
    pub fn within(parent: &Path, prefix: &str) -> io::Result<Self> {
        Self::create(parent, prefix, None)
    }

    /// A child may create one specified file. Even on error or drop,
    /// never recursively remove other entries the child left in the directory.
    pub fn for_export(parent: &Path, prefix: &str, name: &'static str) -> io::Result<Self> {
        if !crate::input::portable_component(name) {
            return Err(invalid("Invalid export file name"));
        }
        Self::create(parent, prefix, Some(name))
    }

    fn create(parent: &Path, prefix: &str, output: Option<&'static str>) -> io::Result<Self> {
        crate::input::absolute_directory_path(parent)?;
        crate::input::check_directory(parent)?;
        if !crate::input::portable_component(prefix) {
            return Err(invalid("Unsafe temporary directory prefix"));
        }
        let mut builder = tempfile::Builder::new();
        builder.prefix(prefix);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            builder.permissions(fs::Permissions::from_mode(0o700));
        }
        let path = builder.tempdir_in(parent)?.keep();
        let directory = Some(open_directory(&path, output.is_some())?);
        Ok(Self {
            path,
            directory,
            output,
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn verify(&self) -> io::Result<()> {
        let held = self
            .directory
            .as_ref()
            .ok_or_else(|| invalid("Workspace was closed"))?;
        let current = open_directory(&self.path, false)?;
        #[cfg(unix)]
        let same = {
            use std::os::unix::fs::MetadataExt;
            let (a, b) = (held.metadata()?, current.metadata()?);
            (a.dev(), a.ino()) == (b.dev(), b.ino()) && b.mode() & 0o077 == 0
        };
        #[cfg(windows)]
        let same = identity(held)? == identity(&current)?;
        #[cfg(not(any(windows, unix)))]
        let same = held.metadata()?.created()? == current.metadata()?.created()?;
        if !same {
            return Err(invalid("Workspace directory changed"));
        }
        Ok(())
    }

    pub fn cleanup(&mut self) -> io::Result<()> {
        if self.directory.is_none() {
            return Ok(());
        }
        let result = self.verify().and_then(|()| {
            if let Some(name) = self.output {
                let path = self.path.join(name);
                match fs::symlink_metadata(&path) {
                    Ok(m) if m.is_file() && !is_link(&m) => fs::remove_file(path)?,
                    Ok(_) => return Err(invalid("Unexpected export file type")),
                    Err(e) if e.kind() == io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e),
                }
                self.verify()?;
            }
            Ok(())
        });
        self.directory.take();
        result?;
        if self.output.is_some() {
            fs::remove_dir(&self.path)
        } else {
            fs::remove_dir_all(&self.path)
        }
    }
}

impl Drop for Workspace {
    fn drop(&mut self) {
        let _ = self.cleanup();
    }
}

fn verify(path: &Path, expected: &[u8]) -> io::Result<()> {
    if read_regular(path, expected.len() as u64)? != expected {
        return Err(invalid(
            "Published bytes differ from the requested document",
        ));
    }
    Ok(())
}

// Inspect the same file object even when two candidates share timestamps
// and a byte count. A replacement must never be published or unlinked.
#[cfg(windows)]
fn identity(file: &fs::File) -> io::Result<(u32, u32, u32)> {
    let info = crate::input::file_info(file)?;
    if info.nNumberOfLinks != 1 {
        return Err(invalid("Staging file has more than one name"));
    }
    Ok(crate::input::windows_id(&info))
}

#[cfg(unix)]
fn identity(file: &fs::File) -> io::Result<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    let info = file.metadata()?;
    if info.nlink() != 1 {
        return Err(invalid("Staging file has more than one name"));
    }
    Ok((info.dev(), info.ino()))
}

#[cfg(not(any(windows, unix)))]
fn identity(file: &fs::File) -> io::Result<std::time::SystemTime> {
    file.metadata()?.created()
}

fn cleanup(stage: TempPath, result: io::Result<()>) -> io::Result<()> {
    match (result, stage.close()) {
        (Err(error), Err(cleanup)) => Err(io::Error::new(
            error.kind(),
            format!("{error}. Staging cleanup failed: {cleanup}"),
        )),
        (Err(error), _) => Err(error),
        (Ok(()), cleanup) => cleanup,
    }
}

/// Publish an immutable transaction journal. Recovery owns the stage as
/// soon as the journal is visible, even if directory sync or readback fails.
/// A conflict leaves ownership with the caller.
pub fn create_journal(path: &Path, bytes: &[u8], visible: impl FnOnce()) -> io::Result<()> {
    publish_prepared(path, bytes, Policy::Create, |_| Ok(()), |_| Ok(()), visible)
}

/// Write privately, close the writer before snapshot reads, recheck any
/// review and cancellation constraints, publish and verify the bytes.
/// A failed readback after publication does not authorize an automatic retry.
pub fn publish(
    path: &Path,
    bytes: &[u8],
    policy: Policy<'_>,
    before_commit: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    publish_prepared(path, bytes, policy, |_| Ok(()), before_commit, || {})
}

/// Some Unix destinations are executable, read-only, or require restoration
/// of a recorded modification time. Apply these properties on the private
/// writer and check them both before and after the same publication protocol.
#[cfg(unix)]
pub fn publish_unix(
    path: &Path,
    bytes: &[u8],
    policy: Policy<'_>,
    mode: u32,
    restore: Option<std::time::SystemTime>,
    before_commit: impl FnOnce(&Path) -> io::Result<()>,
) -> io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    if mode & !0o7777 != 0 {
        return Err(invalid("Invalid document mode"));
    }
    let prepare = |file: &fs::File| -> io::Result<()> {
        file.set_permissions(fs::Permissions::from_mode(mode))?;
        if let Some(time) = restore {
            file.set_times(fs::FileTimes::new().set_accessed(time).set_modified(time))?;
        }
        Ok(())
    };
    let verify_properties = |entry: &Path| -> io::Result<()> {
        let meta = crate::input::open_regular(entry)?.metadata()?;
        if meta.permissions().mode() & 0o7777 != mode
            || restore.is_some_and(|time| meta.modified().ok() != Some(time))
        {
            return Err(invalid(
                "Published document mode or modification time differs",
            ));
        }
        Ok(())
    };
    publish_prepared(
        path,
        bytes,
        policy,
        prepare,
        |stage| {
            before_commit(stage)?;
            verify_properties(stage)
        },
        || {},
    )?;
    verify_properties(path)
}

fn publish_prepared(
    path: &Path,
    bytes: &[u8],
    policy: Policy<'_>,
    prepare: impl FnOnce(&fs::File) -> io::Result<()>,
    before_commit: impl FnOnce(&Path) -> io::Result<()>,
    visible: impl FnOnce(),
) -> io::Result<()> {
    if path.file_name().is_none() {
        return Err(invalid("Missing destination filename"));
    }
    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or(Path::new("."));
    check_directory(parent)?;
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.mode(0o600);
    }
    // A hard-linked export would otherwise keep FILE_ATTRIBUTE_TEMPORARY on Windows.
    let (mut file, mut stage) = tempfile::Builder::new()
        .prefix(".topgrade-")
        .suffix(".tmp")
        .make_in(parent, |stage| options.open(stage))?
        .into_parts();
    stage.disable_cleanup(true);
    let created = identity(&file)?;
    let prepared = file
        .write_all(bytes)
        .and_then(|_| prepare(&file))
        .and_then(|_| file.sync_all());
    // Keep a read-only handle live while the writer is closed. Otherwise
    // an unlinked stage could donate its inode/file index to a replacement.
    let anchor = crate::input::open(&stage, u64::MAX, crate::input::Access::LiveLog)?;
    if identity(&anchor)? != created {
        return Err(invalid(
            "Staging entry changed while preparing the document",
        ));
    }
    drop(file);
    let checked = (|| {
        prepared?;
        verify(&stage, bytes)?;
        before_commit(&stage)?;
        check_directory(parent)?;
        match policy {
            Policy::Reviewed(Some(expected)) => verify(path, expected)
                .map_err(|_| invalid("Document changed since review. Reload before saving"))?,
            Policy::Replace => match path.symlink_metadata() {
                Ok(info) if !info.is_file() || is_link(&info) => {
                    return Err(invalid("Unsafe replacement destination"));
                }
                Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
                _ => {}
            },
            _ => {}
        }
        Ok(())
    })();
    // Even a failed final check can coincide with a path replacement.
    // Do not unlink a different entry occupying the old staging name.
    check_directory(parent)?;
    {
        let candidate = crate::input::open_regular(&stage)?;
        if created != identity(&candidate)? {
            return Err(invalid("Staging file changed before publication"));
        }
        if checked.is_ok() {
            let current = candidate.metadata()?;
            if crate::input::bounded(&candidate, bytes.len() as u64)? != bytes
                || !unchanged(&current, &stage.symlink_metadata()?)?
            {
                return Err(invalid("Staging content changed before publication"));
            }
        }
    }
    drop(anchor);
    stage.disable_cleanup(false);
    if let Err(error) = checked {
        return cleanup(stage, Err(error));
    }
    if matches!(policy, Policy::Export) {
        let result = fs::hard_link(&stage, path);
        cleanup(stage, result)?;
    } else {
        let result = match policy {
            Policy::Create | Policy::Reviewed(None) => stage.persist_noclobber(path),
            _ => stage.persist(path),
        };
        if let Err(error) = result {
            return cleanup(error.path, Err(error.error));
        }
    }
    visible();
    #[cfg(unix)]
    fs::File::open(parent)?.sync_all()?;
    verify(path, bytes)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_journal_hands_over_the_stage_only_at_publication() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("transaction.json");
        let stage = tempfile::tempdir_in(dir.path())?;
        let check = stage.path().to_owned();
        fs::write(&path, b"other")?;
        let conflict = create_journal(&path, b"first", || {
            let _owned = stage.keep();
        });
        assert!(conflict.is_err() && !check.exists());
        assert_eq!(fs::read(&path)?, b"other");
        fs::remove_file(&path)?;
        let mut visible = false;
        let changed = create_journal(&path, b"first", || {
            assert_eq!(fs::read(&path).unwrap(), b"first");
            visible = true;
            fs::write(&path, b"changed").unwrap();
        });
        assert!(visible && changed.is_err());
        assert_eq!(fs::read(&path)?, b"changed");
        fs::remove_file(&path)?;
        let stage = tempfile::tempdir_in(dir.path())?;
        let check = stage.path().to_owned();
        create_journal(&path, b"last", || {
            let _owned = stage.keep();
        })?;
        assert!(check.is_dir());
        assert_eq!(fs::read(&path)?, b"last");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(path.metadata()?.permissions().mode() & 0o777, 0o600);
        }
        Ok(())
    }

    #[cfg(windows)]
    #[test]
    fn held_recovery_directory_cannot_be_swapped_until_retirement() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let a = root.path().join("pending");
        let b = root.path().join("retired");
        fs::create_dir(&a)?;
        let hold = hold_directory(&a)?;
        assert!(move_exclusive(&a, &b).is_err());
        drop(hold);
        move_exclusive(&a, &b)?;
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn unix_file_modes_and_restored_times_follow_reviewed_content() -> io::Result<()> {
        use std::os::unix::fs::PermissionsExt;
        use std::time::{Duration, UNIX_EPOCH};
        let root = tempfile::tempdir()?;
        let path = root.path().join("脚本");
        let old = UNIX_EPOCH + Duration::new(1_620_000_000, 123_000_000);
        publish_unix(&path, b"old", Policy::Create, 0o444, Some(old), |_| Ok(()))?;
        assert_eq!(path.metadata()?.modified()?, old);
        assert_eq!(path.metadata()?.permissions().mode() & 0o7777, 0o444);
        assert!(
            publish_unix(
                &path,
                b"new",
                Policy::Reviewed(Some(b"old")),
                0o755,
                None,
                |stage| { fs::set_permissions(stage, fs::Permissions::from_mode(0o600)) }
            )
            .is_err()
        );
        assert!(
            publish_unix(
                &path,
                b"new",
                Policy::Reviewed(Some(b"bad")),
                0o755,
                None,
                |_| Ok(())
            )
            .is_err()
        );
        assert_eq!(fs::read(&path)?, b"old");
        assert_eq!(path.metadata()?.modified()?, old);
        publish_unix(
            &path,
            b"new",
            Policy::Reviewed(Some(b"old")),
            0o755,
            None,
            |_| Ok(()),
        )?;
        assert_eq!(path.metadata()?.permissions().mode() & 0o7777, 0o755);
        assert_eq!(fs::read(&path)?, b"new");
        assert_eq!(fs::read_dir(root.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn managed_trees_distinguish_missing_inspection_from_required_inputs_and_creation()
    -> io::Result<()> {
        use Directories::{Create, Inspect, Require};
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let relative = Path::new("合成/App Support/Topgrade");
        let target = root.join(relative);
        assert_eq!(user_directories(root, relative, Inspect)?, target);
        assert!(user_directories(root, relative, Require).is_err());
        assert!(!root.join("合成").exists());
        assert!(user_directories(root, Path::new("unexpected/../leaf"), Create).is_err());
        assert!(!root.join("unexpected").exists());
        assert!(user_directories(root, &target, Create).is_err());
        assert!(prepare_user_root(Path::new("relative")).is_err());
        assert_eq!(user_directories(root, relative, Create)?, target);
        assert_eq!(user_directories(root, relative, Require)?, target);
        assert_eq!(user_directories(root, relative, Create)?, target);
        crate::input::user_directory(&target, true)?;
        let other = root.join("pre-existing");
        fs::write(&other, b"keep")?;
        for mode in [Inspect, Require, Create] {
            assert!(user_directories(root, Path::new("pre-existing/nested"), mode).is_err());
        }
        assert!(prepare_user_root(&other).is_err());
        assert_eq!(fs::read(other)?, b"keep");
        let fresh = root.join("another/parent");
        prepare_user_root(&fresh)?;
        crate::input::user_directory(&fresh, true)?;
        assert_eq!(
            crate::locking::MAC_STATE,
            "Library/Application Support/LTSC Studio"
        );
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn managed_trees_refuse_redirects_and_writable_intermediate_components() -> io::Result<()> {
        use std::os::unix::fs::{PermissionsExt, symlink};
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let actual = root.join("real");
        fs::create_dir(&actual)?;
        let link = root.join("link");
        symlink(&actual, &link)?;
        for mode in [
            Directories::Create,
            Directories::Inspect,
            Directories::Require,
        ] {
            assert!(user_directories(root, Path::new("link/new"), mode).is_err());
        }
        assert!(prepare_user_root(&link.join("new")).is_err());
        assert!(prepare_user_root(&link).is_err());
        assert!(!actual.join("new").exists());
        fs::set_permissions(&actual, fs::Permissions::from_mode(0o755))?;
        crate::input::user_directory(&actual, false)?;
        assert!(crate::input::user_directory(&actual, true).is_err());
        fs::set_permissions(&actual, fs::Permissions::from_mode(0o777))?;
        assert!(user_directories(root, Path::new("real/new"), Directories::Create).is_err());
        assert!(!actual.join("new").exists());
        Ok(())
    }

    #[test]
    fn temporary_exports_never_recursively_remove_other_entries() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let parent = root.path().canonicalize()?;
        for invalid in ["", "..", "../other", "a/b", "bad:name"] {
            assert!(Workspace::for_export(&parent, "test-", invalid).is_err());
        }
        for (wrote, foreign) in [(false, false), (true, false), (false, true), (true, true)] {
            let mut work = Workspace::for_export(&parent, "test-", "packages.json")?;
            let path = work.path().to_owned();
            if wrote {
                fs::write(path.join("packages.json"), b"export")?;
            }
            if foreign {
                fs::write(path.join("other"), b"untouched")?;
            }
            assert_eq!(work.cleanup().is_ok(), !foreign);
            drop(work);
            assert!(!path.join("packages.json").exists());
            if foreign {
                assert_eq!(fs::read(path.join("other"))?, b"untouched");
            } else {
                assert!(!path.exists());
            }
        }
        let work = Workspace::for_export(&parent, "test-", "packages.json")?;
        let obstacle = work.path().join("packages.json");
        fs::create_dir(&obstacle)?;
        fs::write(obstacle.join("other"), b"keep")?;
        drop(work);
        assert_eq!(fs::read(obstacle.join("other"))?, b"keep");
        Ok(())
    }

    #[test]
    fn cleanup_keeps_an_unrelated_directory_at_the_old_name() -> io::Result<()> {
        let mut work = Workspace::new("studio-test-")?;
        work.verify()?;
        let root = tempfile::tempdir()?;
        let other = root.path().join("held");
        fs::rename(work.path(), &other)?;
        let stale = work.path().to_owned();
        fs::create_dir(&stale)?;
        fs::write(stale.join("marker"), b"keep")?;
        assert!(work.verify().is_err());
        assert!(work.cleanup().is_err());
        drop(work);
        assert_eq!(fs::read(stale.join("marker"))?, b"keep");
        fs::remove_file(stale.join("marker"))?;
        fs::remove_dir(stale)?;
        Ok(())
    }

    #[test]
    fn reviewed_bytes_are_rechecked_after_staging_and_cancellation() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("设置.json");
        let previous = b"{ \"before\": 1 }\n";
        publish(&path, previous, Policy::Reviewed(None), |_| Ok(()))?;
        let result = publish(
            &path,
            b"candidate",
            Policy::Reviewed(Some(previous)),
            |stage| {
                assert_eq!(fs::read(stage)?, b"candidate");
                fs::write(&path, b"external")
            },
        );
        assert!(result.is_err());
        assert_eq!(fs::read(&path)?, b"external");
        let interrupted = publish(
            &path,
            b"candidate",
            Policy::Reviewed(Some(b"external")),
            |_| Err(io::Error::new(io::ErrorKind::Interrupted, "cancelled")),
        );
        assert_eq!(interrupted.unwrap_err().kind(), io::ErrorKind::Interrupted);
        assert_eq!(fs::read(&path)?, b"external");
        publish(
            &path,
            b"accepted",
            Policy::Reviewed(Some(b"external")),
            |_| Ok(()),
        )?;
        assert_eq!(fs::read(&path)?, b"accepted");
        assert_eq!(fs::read_dir(root.path())?.count(), 1);
        Ok(())
    }

    #[test]
    fn newly_occupied_destinations_are_never_replaced() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        for policy in [Policy::Reviewed(None), Policy::Create, Policy::Export] {
            let path = root.path().join("pending");
            let occupied = publish(&path, b"candidate", policy, |_| {
                fs::write(&path, b"unrelated")
            });
            assert_eq!(occupied.unwrap_err().kind(), io::ErrorKind::AlreadyExists);
            assert_eq!(fs::read(&path)?, b"unrelated");
            assert_eq!(fs::read_dir(root.path())?.count(), 1);
            fs::remove_file(path)?;
        }
        Ok(())
    }

    #[test]
    fn substituted_staging_entry_is_not_published_or_cleaned_up() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        for fail in [false, true] {
            let target = root.path().join("settings");
            let mut changed = None;
            let result = publish(&target, b"expected", Policy::Replace, |stage| {
                fs::rename(stage, root.path().join(format!("original-{fail}")))?;
                fs::write(stage, b"replaced")?;
                changed = Some(stage.to_owned());
                if fail {
                    return Err(io::Error::other("stop"));
                }
                Ok(())
            });
            assert!(result.is_err() && !target.exists());
            let path = changed.unwrap();
            assert_eq!(fs::read(&path)?, b"replaced");
            fs::remove_file(path)?;
        }
        Ok(())
    }

    #[test]
    fn extra_staging_links_and_in_place_edits_cannot_reach_the_destination() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("state.json");
        for hard_link in [true, false] {
            let result = publish(&path, b"candidate", Policy::Create, |stage| {
                if hard_link {
                    fs::hard_link(stage, root.path().join("external"))
                } else {
                    fs::write(stage, b"rewritten")
                }
            });
            assert!(result.is_err() && !path.exists());
        }
        Ok(())
    }

    #[test]
    fn documents_are_private_plain_files_and_keep_exact_line_endings() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        for policy in [Policy::Export, Policy::Replace, Policy::Create] {
            let path = root.path().join("data");
            let bytes = b"first\r\nsecond";
            publish(&path, bytes, policy, |_| Ok(()))?;
            assert_eq!(fs::read(&path)?, bytes);
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                assert_eq!(path.metadata()?.mode() & 0o777, 0o600);
            }
            #[cfg(windows)]
            {
                use std::os::windows::fs::MetadataExt;
                use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_TEMPORARY;
                assert_eq!(
                    path.metadata()?.file_attributes() & FILE_ATTRIBUTE_TEMPORARY,
                    0
                );
            }
            fs::remove_file(path)?;
        }
        Ok(())
    }
}
