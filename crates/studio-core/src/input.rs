//! Read evidence through the handle we inspected. Each caller retains
//! its own root, owner, permission, hard-link and content restrictions.
use sha2::{Digest, Sha256};
use std::{
    ffi::OsString,
    fs::{self, File, Metadata, OpenOptions},
    io::{self, Read},
    path::{Path, PathBuf},
};

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

/// A single portable filename, including when a Unix export is later
/// restored on Windows. Do not apply these rules to native absolute paths.
pub fn portable_component(name: &str) -> bool {
    let stem = name
        .split('.')
        .next()
        .unwrap_or_default()
        .trim_end()
        .to_ascii_uppercase();
    !name.is_empty()
        && !name.ends_with(['.', ' '])
        && !name.chars().any(|ch| {
            ch.is_control() || matches!(ch, '/' | '\\' | ':' | '<' | '>' | '"' | '|' | '?' | '*')
        })
        && !matches!(
            stem.as_str(),
            "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$"
        )
        && !["COM", "LPT"].iter().any(|prefix| {
            stem.strip_prefix(prefix).is_some_and(|suffix| {
                suffix.chars().count() == 1
                    && suffix.ends_with(|ch: char| ch.is_ascii_digit() || "¹²³".contains(ch))
            })
        })
}

pub fn bounded(reader: impl Read, limit: u64) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    reader
        .take(limit.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if (bytes.len() as u64) > limit {
        return Err(invalid("Input exceeded its size limit"));
    }
    Ok(bytes)
}

pub fn sha256(reader: impl Read, expected: u64) -> io::Result<String> {
    let mut digest = Sha256::new();
    if io::copy(&mut reader.take(expected.saturating_add(1)), &mut digest)? != expected {
        return Err(invalid("Input length changed while hashing"));
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// Hash the file behind a previously admitted snapshot handle. Keep the
/// caller's bound, ownership and provenance checks around this operation.
pub fn hash_snapshot(path: &Path, file: &File) -> io::Result<String> {
    let before = file.metadata()?;
    if !still_named(path, file, &before)? {
        return Err(invalid("Unexpected file at hash input path"));
    }
    let digest = sha256(file, before.len())?;
    if !still_named(path, file, &before)? {
        return Err(invalid("File changed while hashing"));
    }
    Ok(digest)
}

pub fn is_link(metadata: &Metadata) -> bool {
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT;
        metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
    }
    #[cfg(not(windows))]
    {
        metadata.is_symlink()
    }
}

#[cfg(windows)]
pub(crate) fn file_info(
    file: &File,
) -> io::Result<windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION> {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Storage::FileSystem::{
        BY_HANDLE_FILE_INFORMATION, GetFileInformationByHandle,
    };
    let mut info = BY_HANDLE_FILE_INFORMATION::default();
    // SAFETY: the borrowed handle stays open and info is writable.
    if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
        return Err(io::Error::last_os_error());
    }
    Ok(info)
}

#[cfg(windows)]
pub(crate) fn windows_id(
    info: &windows_sys::Win32::Storage::FileSystem::BY_HANDLE_FILE_INFORMATION,
) -> (u32, u32, u32) {
    (
        info.dwVolumeSerialNumber,
        info.nFileIndexHigh,
        info.nFileIndexLow,
    )
}

/// On Unix the stamp already includes the device and inode. On Windows,
/// timestamps and size alone can match on two different files. Resolve the
/// name again without following reparse points and compare both open IDs.
fn still_named(path: &Path, file: &File, stamp: &Metadata) -> io::Result<bool> {
    if !unchanged(stamp, &file.metadata()?)? || !unchanged(stamp, &path.symlink_metadata()?)? {
        return Ok(false);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::FILE_FLAG_OPEN_REPARSE_POINT;
        // Metadata-only re-open is compatible with a held writer. No
        // write or delete access is requested or granted by this handle.
        let name = OpenOptions::new()
            .access_mode(0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT)
            .open(path)?;
        if !unchanged(stamp, &name.metadata()?)?
            || windows_id(&file_info(file)?) != windows_id(&file_info(&name)?)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

pub fn unchanged(before: &Metadata, after: &Metadata) -> io::Result<bool> {
    if !before.is_file()
        || !after.is_file()
        || is_link(before)
        || is_link(after)
        || before.len() != after.len()
    {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let stamp = |m: &Metadata| {
            (
                m.dev(),
                m.ino(),
                m.mtime(),
                m.mtime_nsec(),
                m.ctime(),
                m.ctime_nsec(),
            )
        };
        Ok(stamp(before) == stamp(after))
    }
    #[cfg(not(unix))]
    {
        Ok(before.created().ok() == after.created().ok()
            && before.modified()? == after.modified()?)
    }
}

/// The request and history formats have a narrower ABI support contract.
/// Cross-check their reviewed flag on the running architecture. All actual
/// file opens use platform constants, never a caller-provided bit pattern.
pub fn linux_nofollow_flag(architecture: &str) -> io::Result<i32> {
    match architecture {
        "x86" | "x86_64" => Ok(0x20000),
        "arm" | "aarch64" => Ok(0x8000),
        _ => Err(io::Error::new(
            io::ErrorKind::Unsupported,
            format!("No verified O_NOFOLLOW flag for Linux/Android architecture {architecture}"),
        )),
    }
}

pub fn verify_evidence_abi() -> io::Result<()> {
    #[cfg(any(target_os = "linux", target_os = "android"))]
    if linux_nofollow_flag(std::env::consts::ARCH)? != libc::O_NOFOLLOW {
        return Err(invalid("Unexpected Linux open flags"));
    }
    Ok(())
}

/// Seal writes and replacements while inspecting a Windows snapshot.
/// History can also be read while a deployment is still appending records.
#[derive(Copy, Clone)]
pub enum Access {
    Snapshot,
    LiveLog,
}

pub fn open(path: &Path, limit: u64, access: Access) -> io::Result<File> {
    open_existing(path, limit, access, false)
}

/// Open an existing snapshot for a guarded in-place update. Never
/// create or truncate before the provider has checked its prior contents.
pub fn open_for_update(path: &Path, limit: u64) -> io::Result<File> {
    open_existing(path, limit, Access::Snapshot, true)
}

fn open_existing(path: &Path, limit: u64, access: Access, writable: bool) -> io::Result<File> {
    let before = fs::symlink_metadata(path)?;
    if !before.is_file() || is_link(&before) || before.len() > limit {
        return Err(invalid("Expected a bounded regular file"));
    }
    let mut options = OpenOptions::new();
    options.read(true).write(writable).truncate(false);
    #[cfg(unix)]
    {
        use std::os::unix::fs::OpenOptionsExt;
        options.custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK);
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::OpenOptionsExt;
        use windows_sys::Win32::Storage::FileSystem::{
            FILE_FLAG_OPEN_REPARSE_POINT, FILE_SHARE_READ,
        };
        options.custom_flags(FILE_FLAG_OPEN_REPARSE_POINT);
        if matches!(access, Access::Snapshot) {
            options.share_mode(FILE_SHARE_READ);
        }
    }
    let file = options.open(path)?;
    let opened = file.metadata()?;
    if !opened.is_file() || is_link(&opened) || opened.len() > limit {
        return Err(invalid("Unsafe opened file"));
    }
    match access {
        Access::Snapshot => {
            if !unchanged(&before, &opened)? || !still_named(path, &file, &opened)? {
                return Err(invalid("File changed while opening"));
            }
        }
        Access::LiveLog => {
            #[cfg(unix)]
            {
                use std::os::unix::fs::MetadataExt;
                let after = path.symlink_metadata()?;
                let identity = |m: &Metadata| (m.dev(), m.ino());
                if identity(&before) != identity(&opened) || identity(&opened) != identity(&after) {
                    return Err(invalid("Log changed while opening"));
                }
            }
        }
    }
    Ok(file)
}

/// Check the named directory itself. Callers that require a full chain
/// check every managed component, starting from their trusted base.
pub fn check_directory(path: &Path) -> io::Result<()> {
    let metadata = path.symlink_metadata()?;
    if !metadata.is_dir() || is_link(&metadata) {
        return Err(invalid("Expected a real directory"));
    }
    Ok(())
}

/// An installer may create a missing directory. A link or an inaccessible
/// existing location is a failure, not a reason to pick another destination.
pub fn regular_directory_if_present(path: &Path) -> io::Result<()> {
    match check_directory(path) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(()),
        result => result,
    }
}

pub fn absolute_directory_path(path: &Path) -> io::Result<()> {
    if !path.is_absolute()
        || path
            .components()
            .any(|p| matches!(p, std::path::Component::ParentDir))
    {
        return Err(invalid(
            "Expected an absolute directory without parent traversal",
        ));
    }
    Ok(())
}

/// Validate before joining a filename or inspecting the filesystem. The
/// provider chooses its fallback only when its override is missing. Preserve
/// native path units and never include the value in an error message.
pub fn configured_directory(key: &str, value: Option<impl Into<PathBuf>>) -> io::Result<PathBuf> {
    let path = value
        .ok_or_else(|| {
            io::Error::new(io::ErrorKind::InvalidInput, format!("{key} is unavailable"))
        })?
        .into();
    absolute_directory_path(&path)
        .map_err(|err| io::Error::new(err.kind(), format!("Invalid {key} directory. {err}")))?;
    Ok(path)
}

pub fn env_directory(key: &str) -> io::Result<PathBuf> {
    configured_directory(key, std::env::var_os(key))
}

/// The legacy adapter also consults the persisted user setting. Deployment
/// supplies its trusted profile directory, never an environment fallback.
pub fn scoop_root(configured: Option<OsString>, profile: Option<OsString>) -> io::Result<PathBuf> {
    match configured {
        Some(value) => configured_directory("SCOOP", Some(value)),
        None => Ok(configured_directory("user profile", profile)?.join("scoop")),
    }
}

#[cfg(unix)]
pub(crate) fn account_owned(metadata: &Metadata, private: bool) -> bool {
    use std::os::unix::fs::MetadataExt;
    // SAFETY: getuid does not take a pointer or report errors.
    let uid = unsafe { libc::getuid() };
    metadata.uid() == uid && metadata.mode() & if private { 0o077 } else { 0o022 } == 0
}

/// Inherited Windows ACLs remain native. Always refuse redirecting entries.
pub fn user_directory(path: &Path, private: bool) -> io::Result<()> {
    let metadata = fs::symlink_metadata(path)?;
    #[cfg(unix)]
    let safe = account_owned(&metadata, private);
    #[cfg(not(unix))]
    let safe = {
        let _ = private;
        true
    };
    if !metadata.is_dir() || is_link(&metadata) || !safe {
        return Err(invalid("Unsafe directory type, ownership or permissions"));
    }
    Ok(())
}

pub fn open_regular(path: &Path) -> io::Result<File> {
    open(path, u64::MAX, Access::Snapshot)
}

/// Hold a selected executable or interpreter input for a whole operation.
/// The provider chooses whether a final symlink is a supported launcher.
/// Always recheck both the selected path and its original target.
pub struct SelectedFile {
    path: std::path::PathBuf,
    file: File,
    stamp: Metadata,
    exact: bool,
}

impl SelectedFile {
    pub fn program(path: &Path) -> io::Result<Self> {
        Self::select(path, false, open_program)
    }

    pub fn exact_program(path: &Path) -> io::Result<Self> {
        Self::select(path, true, open_program)
    }

    pub fn source(path: &Path) -> io::Result<Self> {
        Self::select(path, true, open_program_source)
    }

    fn select(path: &Path, exact: bool, open: fn(&Path) -> io::Result<File>) -> io::Result<Self> {
        if !path.is_absolute() {
            return Err(invalid("Selected tool path must be absolute"));
        }
        let resolved = path.canonicalize()?;
        if resolved.file_name() != path.file_name() {
            return Err(invalid("Selected tool resolves to a different file name"));
        }
        let file = open(if exact { path } else { &resolved })?;
        let stamp = file.metadata()?;
        let value = Self {
            path: resolved,
            file,
            stamp,
            exact,
        };
        value.check(path)?;
        Ok(value)
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn check(&self, selected: &Path) -> io::Result<()> {
        if !selected.is_absolute()
            || selected.canonicalize()? != self.path
            || !still_named(&self.path, &self.file, &self.stamp)?
            || self.exact && !still_named(selected, &self.file, &self.stamp)?
        {
            return Err(invalid("Selected tool changed during the operation"));
        }
        Ok(())
    }
}

#[cfg(all(test, unix))]
#[test]
fn selected_tools_distinguish_launcher_aliases_from_direct_inputs() -> io::Result<()> {
    use std::os::unix::fs::{PermissionsExt, symlink};
    let root = tempfile::tempdir()?;
    let actual = root.path().join("tool");
    let directory = root.path().join("bin");
    fs::create_dir(&directory)?;
    let alias = directory.join("tool");
    fs::write(&actual, "first")?;
    fs::set_permissions(&actual, fs::Permissions::from_mode(0o700))?;
    symlink(&actual, &alias)?;
    assert!(SelectedFile::exact_program(&alias).is_err() && SelectedFile::source(&alias).is_err());
    let program = SelectedFile::program(&alias)?;
    let direct = SelectedFile::exact_program(&actual)?;
    let input = SelectedFile::source(&actual)?;
    assert_eq!(program.path(), actual.canonicalize()?);
    fs::rename(&alias, directory.join("other"))?;
    assert!(program.check(&alias).is_err());
    assert!(SelectedFile::program(&directory.join("other")).is_err());
    fs::rename(&actual, root.path().join("backup"))?;
    fs::write(&actual, "first")?;
    fs::set_permissions(&actual, fs::Permissions::from_mode(0o700))?;
    assert!(direct.check(&actual).is_err() && input.check(&actual).is_err());
    Ok(())
}

/// Open the selected tool without following a final symlink. The caller
/// must still check the handle and path around each use.
pub fn open_program(path: &Path) -> io::Result<File> {
    let file = open_program_source(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if file.metadata()?.mode() & 0o111 == 0 {
            return Err(invalid("Executable permission is required"));
        }
    }
    Ok(file)
}

/// A selected interpreter entry point needs the same ownership and write
/// restrictions as its executable. It need not be directly executable.
pub fn open_program_source(path: &Path) -> io::Result<File> {
    if !path.is_absolute() {
        return Err(invalid("Executable path must be absolute"));
    }
    let file = open_regular(path)?;
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let meta = file.metadata()?;
        // SAFETY: getuid has no arguments and no failure mode.
        let uid = unsafe { libc::getuid() };
        if (meta.uid() != 0 && meta.uid() != uid) || meta.mode() & 0o6022 != 0 {
            return Err(invalid("Unsafe executable owner or permissions"));
        }
    }
    Ok(file)
}

pub fn read_regular(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    let file = open(path, limit, Access::Snapshot)?;
    read_named(path, &file, limit)
}

/// For callers with additional checks on an already open handle. The
/// inspected file must still name the exact snapshot that supplied the data.
pub fn read_named(path: &Path, file: &File, limit: u64) -> io::Result<Vec<u8>> {
    let before = file.metadata()?;
    if !still_named(path, file, &before)? {
        return Err(invalid("Unexpected file at snapshot path"));
    }
    let bytes = read_snapshot(file, limit)?;
    if !still_named(path, file, &before)? {
        return Err(invalid("File changed while reading"));
    }
    Ok(bytes)
}

/// Read the entire inspected file from its current position (expected to be
/// the start). Also usable for an anonymous file redirected to a subprocess.
pub fn read_snapshot(file: &File, limit: u64) -> io::Result<Vec<u8>> {
    let before = file.metadata()?;
    if !before.is_file() || is_link(&before) || before.len() > limit {
        return Err(invalid("Expected a bounded regular file"));
    }
    let bytes = bounded(file, limit)?;
    if bytes.len() as u64 != before.len() || !unchanged(&before, &file.metadata()?)? {
        return Err(invalid("File changed while reading"));
    }
    Ok(bytes)
}

/// An in-progress append may race this read. Decoders determine how to
/// treat a final incomplete record and authenticate the complete prefix.
pub fn read_log(path: &Path, limit: u64) -> io::Result<Vec<u8>> {
    bounded(open(path, limit, Access::LiveLog)?, limit)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn configured_roots_keep_native_paths_and_never_fallback_from_bad_values() -> io::Result<()> {
        let fixture = tempfile::tempdir()?;
        let home = fixture.path().join("配置 home");
        let custom = fixture.path().join("Scoop nightly");
        let profile = || Some(home.clone().into_os_string());
        assert_eq!(scoop_root(None, profile())?, home.join("scoop"));
        assert_eq!(
            scoop_root(Some(custom.clone().into_os_string()), None)?,
            custom
        );
        assert!(scoop_root(None, None).is_err());
        for path in [
            PathBuf::new(),
            PathBuf::from("relative"),
            home.join("../unreviewed"),
        ] {
            let value = path.into_os_string();
            assert!(scoop_root(Some(value.clone()), profile()).is_err());
            assert!(scoop_root(None, Some(value.clone())).is_err());
            let error = configured_directory("CACHE", Some(value))
                .unwrap_err()
                .to_string();
            assert!(error.contains("CACHE") && !error.contains("unreviewed"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStringExt;
            let native = home.join(OsString::from_vec(vec![0xff]));
            assert_eq!(
                configured_directory("CACHE", Some(native.as_os_str()))?,
                native
            );
        }
        assert!(!custom.exists() && !home.exists());
        Ok(())
    }

    #[test]
    fn stream_digest_and_one_byte_overrun_are_deterministic() -> io::Result<()> {
        assert!(sha256(&b"abc"[..], 2).is_err());
        assert!(sha256(&b"abc"[..], 4).is_err());
        assert_eq!(
            sha256(&b"abc"[..], 3)?,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let mut stream = &b"abcdZ"[..];
        assert!(bounded(&mut stream, 3).is_err());
        assert_eq!(stream, b"Z");
        Ok(())
    }

    #[test]
    fn identical_timestamps_cannot_substitute_a_different_file() -> io::Result<()> {
        use std::io::Seek;
        let root = tempfile::tempdir()?;
        let a = root.path().join("first");
        let b = root.path().join("second");
        fs::write(&a, b"first")?;
        fs::write(&b, b"other")?;
        let source = fs::metadata(&a)?;
        let times = fs::FileTimes::new().set_modified(source.modified()?);
        #[cfg(windows)]
        let times = {
            use std::os::windows::fs::FileTimesExt;
            times.set_created(source.created()?)
        };
        File::options().write(true).open(&b)?.set_times(times)?;
        let mut file = open_regular(&a)?;
        let other = fs::metadata(&b)?;
        assert_eq!(source.modified()?, other.modified()?);
        #[cfg(windows)]
        assert_eq!(source.created()?, other.created()?);
        assert!(hash_snapshot(&b, &file).is_err());
        assert!(read_named(&b, &file, 5).is_err());
        assert_eq!(file.stream_position()?, 0);
        assert_eq!(read_named(&a, &file, 5)?, b"first");
        Ok(())
    }

    #[test]
    fn read_the_selected_name_and_never_truncate_before_review() -> io::Result<()> {
        use std::io::{Seek, Write};
        let root = tempfile::tempdir()?;
        let path = root.path().join("证据.json");
        let other = root.path().join("another.json");
        assert!(open_for_update(&path, 5).is_err() && !path.exists());
        fs::write(&path, b"first")?;
        fs::write(&other, b"alternate")?;
        assert!(open_for_update(&path, 4).is_err());
        let mut file = open_for_update(&path, 5)?;
        assert!(read_named(&other, &file, 10).is_err());
        assert_eq!(file.stream_position()?, 0);
        assert_eq!(read_named(&path, &file, 5)?, b"first");
        file.rewind()?;
        file.write_all(b"after")?;
        file.sync_all()?;
        drop(file);
        assert_eq!(read_regular(&path, 5)?, b"after");
        assert_eq!(read_regular(&other, 9)?, b"alternate");
        Ok(())
    }

    #[cfg(unix)]
    #[test]
    fn same_length_path_replacement_cannot_supply_an_old_handle() -> io::Result<()> {
        use std::os::unix::fs::symlink;
        let fixture = tempfile::tempdir()?;
        let path = fixture.path().join("config");
        let next = fixture.path().join("replacement");
        fs::write(&path, b"prior")?;
        let file = open_regular(&path)?;
        fs::write(&next, b"other")?;
        fs::rename(&next, &path)?;
        assert!(read_named(&path, &file, 5).is_err());
        symlink(&path, &next)?;
        assert!(open_for_update(&next, 5).is_err());
        assert_eq!(read_regular(&path, 5)?, b"other");
        Ok(())
    }

    #[test]
    fn inspected_file_reads_require_an_entire_bounded_snapshot() -> io::Result<()> {
        use std::io::{Seek, Write};
        let mut file = tempfile::tempfile()?;
        file.write_all(b"hello")?;
        assert!(read_snapshot(&file, 5).is_err());
        file.rewind()?;
        assert!(read_snapshot(&file, 4).is_err());
        assert_eq!(read_snapshot(&file, 5)?, b"hello");
        Ok(())
    }

    #[test]
    fn recovery_truncates_only_the_exact_reviewed_tail_on_a_single_held_file() -> io::Result<()> {
        use crate::output::{create_log, resume_log};
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("journal.jsonl");
        let old = b"{}\ntail";
        assert!(resume_log(&path, old, 3).is_err());
        assert!(!path.exists());
        for other in [b"{}\nevil".as_slice(), b"{}\nmore\n", b"{}"] {
            fs::write(&path, other)?;
            assert!(resume_log(&path, old, 3).is_err());
            assert_eq!(fs::read(&path)?, other);
        }
        fs::write(&path, old)?;
        assert!(resume_log(&path, old, 0).is_err());
        assert!(resume_log(&path, old, 2).is_err());
        let alias = dir.path().join("alias");
        fs::hard_link(&path, &alias)?;
        assert!(resume_log(&path, old, 3).is_err());
        assert_eq!(fs::read(&alias)?, old);
        fs::remove_file(&alias)?;
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(&path, &alias)?;
            assert!(resume_log(&alias, old, 3).is_err());
            assert_eq!(fs::read(&path)?, old);
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let permissions = path.metadata()?.permissions();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o666))?;
            assert!(resume_log(&path, old, 3).is_err());
            fs::set_permissions(&path, permissions)?;
        }
        let fresh = dir.path().join("new.jsonl");
        let mut writer = create_log(&fresh)?;
        crate::json::append_line(&mut writer, b"{}\n", 3)?;
        assert_eq!(read_log(&fresh, 3)?, b"{}\n");
        assert!(create_log(&fresh).is_err());
        assert!(resume_log(&fresh, b"{}\n", 3).is_err());
        drop(writer);
        assert!(create_log(&fresh).is_err());
        assert_eq!(read_log(&fresh, 3)?, b"{}\n");
        let mut resumed = resume_log(&path, old, 3)?;
        assert!(resume_log(&path, b"{}\n", 3).is_err());
        assert_eq!(read_log(&path, 8)?, b"{}\n");
        crate::json::append_line(&mut resumed, b"[]\n", 6)?;
        assert_eq!(read_log(&path, 8)?, b"{}\n[]\n");
        drop(resumed);
        let _owned = resume_log(&path, b"{}\n[]\n", 6)?;
        Ok(())
    }

    #[test]
    fn live_logs_allow_append_but_still_enforce_the_reader_limit() -> io::Result<()> {
        use std::io::Write;
        let path = std::env::temp_dir().join(format!(
            "topgrade-log-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        let mut writer = OpenOptions::new()
            .create_new(true)
            .append(true)
            .open(&path)?;
        writer.write_all(b"first\n")?;
        let reader = open(&path, 6, Access::LiveLog)?;
        writer.write_all(b"next\n")?;
        assert!(bounded(reader, 6).is_err());
        assert_eq!(read_log(&path, 11)?, b"first\nnext\n");
        drop(writer);
        fs::remove_file(path)
    }

    #[test]
    fn opened_files_must_match_the_inspected_regular_file() -> io::Result<()> {
        let root = std::env::temp_dir().join(format!(
            "topgrade-input-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        fs::create_dir(&root)?;
        let p = root.join("证据.json");
        fs::write(&p, b"abcd")?;
        assert_eq!(read_regular(&p, 4)?, b"abcd");
        assert!(open(&p, 3, Access::LiveLog).is_err());
        assert!(open_regular(&root).is_err());
        let before = p.symlink_metadata()?;
        let handle = open_regular(&p)?;
        #[cfg(windows)]
        {
            assert!(OpenOptions::new().write(true).open(&p).is_err());
            drop(handle);
            fs::write(&p, b"x")?;
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::MetadataExt;
            fs::rename(&p, root.join("old"))?;
            fs::write(&p, b"abcd")?;
            assert_ne!(handle.metadata()?.ino(), p.metadata()?.ino());
            drop(handle);
            std::os::unix::fs::symlink(&p, root.join("alias"))?;
            assert!(read_regular(&root.join("alias"), 4).is_err());
            fs::remove_file(root.join("alias"))?;
            fs::remove_file(root.join("old"))?;
        }
        assert!(!unchanged(&before, &p.symlink_metadata()?)?);
        fs::remove_file(p)?;
        fs::remove_dir(root)
    }
}
