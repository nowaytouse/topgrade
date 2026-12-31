//! One native resolver for deployment, inventory and the legacy installer.
//! Never run a WinGet executable found via PATH or user-controlled variables.
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{OsString, c_void},
    fs::{File, OpenOptions},
    io,
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, io::AsRawHandle},
    path::{Path, PathBuf},
};
use winreg::{
    RegKey,
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
};

#[repr(C)]
struct Guid {
    a: u32,
    b: u16,
    c: u16,
    d: [u8; 8],
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn SHGetKnownFolderPath(
        folder: *const Guid,
        flags: u32,
        token: *mut c_void,
        path: *mut *mut u16,
    ) -> i32;
}
#[link(name = "ole32")]
unsafe extern "system" {
    fn CoTaskMemFree(memory: *mut c_void);
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn DeviceIoControl(
        handle: *mut c_void,
        code: u32,
        input: *const c_void,
        input_size: u32,
        output: *mut c_void,
        output_size: u32,
        returned: *mut u32,
        overlapped: *mut c_void,
    ) -> i32;
}
pub fn local_app_data() -> Result<PathBuf> {
    const LOCAL: Guid = Guid {
        a: 0xf1b32785,
        b: 0x6fba,
        c: 0x4fcf,
        d: [0x9d, 0x55, 0x7b, 0x8e, 0x7f, 0x15, 0x70, 0x91],
    };
    known_folder(&LOCAL)
}
pub fn roaming_app_data() -> Result<PathBuf> {
    const ROAMING: Guid = Guid {
        a: 0x3eb685db,
        b: 0x65f9,
        c: 0x4cf6,
        d: [0xa0, 0x3a, 0xe3, 0xef, 0x65, 0x72, 0x9f, 0x3d],
    };
    known_folder(&ROAMING)
}
pub fn user_profile() -> Result<PathBuf> {
    const PROFILE: Guid = Guid {
        a: 0x5e6c858f,
        b: 0x0e22,
        c: 0x4760,
        d: [0x9a, 0xfe, 0xea, 0x33, 0x17, 0xb6, 0x71, 0x73],
    };
    known_folder(&PROFILE)
}
fn known_folder(folder: &Guid) -> Result<PathBuf> {
    let mut pointer = std::ptr::null_mut();
    // SAFETY: Windows allocates a nul-terminated string; it is freed exactly once.
    let result = unsafe { SHGetKnownFolderPath(folder, 0, std::ptr::null_mut(), &mut pointer) };
    if result < 0 || pointer.is_null() {
        // SAFETY: SHGetKnownFolderPath transfers its allocation even on
        // failure. CoTaskMemFree accepts a null pointer.
        unsafe { CoTaskMemFree(pointer.cast()) };
        anyhow::bail!("Read Windows known folder failed: 0x{result:08X}");
    }
    let mut len = 0;
    while len < 32768 && unsafe { *pointer.add(len) } != 0 {
        len += 1;
    }
    if len == 32768 {
        unsafe { CoTaskMemFree(pointer.cast()) };
        anyhow::bail!("Known folder path exceeds limit");
    }
    let path = PathBuf::from(OsString::from_wide(unsafe {
        std::slice::from_raw_parts(pointer, len)
    }));
    unsafe { CoTaskMemFree(pointer.cast()) };
    ensure!(path.is_absolute(), "Windows known folder is not absolute");
    Ok(path)
}
pub fn program_files() -> Result<PathBuf> {
    let key = RegKey::predef(HKEY_LOCAL_MACHINE).open_subkey_with_flags(
        r"SOFTWARE\Microsoft\Windows\CurrentVersion",
        KEY_READ | KEY_WOW64_64KEY,
    )?;
    let path: OsString = key.get_value("ProgramFilesDir")?;
    let path = PathBuf::from(path);
    ensure!(path.is_absolute(), "ProgramFilesDir must be absolute");
    Ok(path)
}

/// Hold the inspected reparse point against writes and deletion until
/// CreateProcess has returned. Windows still launches the alias itself.
pub struct WinGetAlias {
    path: PathBuf,
    _handle: File,
}

impl WinGetAlias {
    pub fn path(&self) -> &Path {
        &self.path
    }

    /// A missing entry can be eligible for opt-in installation. A malformed
    /// entry or an access error must never trigger a bootstrap download.
    pub fn inspect() -> Result<Option<Self>> {
        let root = local_app_data()?.join("Microsoft");
        studio_core::input::regular_directory_if_present(&root)?;
        let directory = root.join("WindowsApps");
        studio_core::input::regular_directory_if_present(&directory)?;
        Self::open(directory.join("winget.exe"))
    }

    pub fn required() -> Result<Self> {
        Self::inspect()?.context("App Installer WinGet execution alias is unavailable")
    }

    pub fn for_program(selected: &Path) -> Result<Option<Self>> {
        if !selected
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("winget.exe"))
        {
            return Ok(None);
        }
        let alias = Self::required()?;
        ensure!(
            selected.as_os_str().eq_ignore_ascii_case("winget.exe")
                || selected.as_os_str() == alias.path().as_os_str(),
            "WinGet invocation does not match the verified Windows alias"
        );
        Ok(Some(alias))
    }

    fn open(path: PathBuf) -> Result<Option<Self>> {
        const OPEN_REPARSE_POINT: u32 = 0x0020_0000;
        const BACKUP_SEMANTICS: u32 = 0x0200_0000;
        const SHARE_READ: u32 = 1;
        const GET_REPARSE_POINT: u32 = 0x0009_00a8;
        let handle = match OpenOptions::new()
            .read(true)
            .custom_flags(OPEN_REPARSE_POINT | BACKUP_SEMANTICS)
            .share_mode(SHARE_READ)
            .open(&path)
        {
            Ok(handle) => handle,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error).context("Open WinGet execution alias"),
        };
        let mut bytes = [0_u8; 16_384];
        let mut returned = 0u32;
        // SAFETY: The handle stays open, the output slice is writable for
        // exactly the stated length, and this request has no input buffer.
        let ok = unsafe {
            DeviceIoControl(
                handle.as_raw_handle(),
                GET_REPARSE_POINT,
                std::ptr::null(),
                0,
                bytes.as_mut_ptr().cast(),
                bytes.len() as u32,
                &mut returned,
                std::ptr::null_mut(),
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error())
                .context("WinGet must be a Windows app execution link");
        }
        let data = bytes
            .get(..returned as usize)
            .context("Invalid WinGet alias length")?;
        let root = program_files()?.join("WindowsApps");
        super::app_exec_link::verify(
            data,
            root.to_str().context("Invalid Program Files encoding")?,
        )?;
        Ok(Some(Self {
            path,
            _handle: handle,
        }))
    }
}

#[cfg(test)]
#[test]
fn absent_alias_and_an_untrusted_entry_are_never_equivalent() -> Result<()> {
    let dir = studio_core::output::Workspace::new("alias-check-")?;
    let file = dir.path().join("winget.exe");
    assert!(WinGetAlias::open(file.clone())?.is_none());
    std::fs::write(&file, b"local placeholder")?;
    assert!(WinGetAlias::open(file.clone()).is_err());
    let link = dir.path().join("fake.exe");
    match std::os::windows::fs::symlink_file(&file, &link) {
        Ok(()) => assert!(WinGetAlias::open(link).is_err()),
        // Symlink creation on Windows can require SeCreateSymbolicLinkPrivilege.
        Err(error) if error.raw_os_error() == Some(1314) => {}
        Err(error) => return Err(error.into()),
    }
    assert_eq!(std::fs::read(file)?, b"local placeholder");
    Ok(())
}
