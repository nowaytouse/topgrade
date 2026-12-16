//! ConfigMgr enumerates live devnodes. WUA is used only for a search on the
//! configured update service (including managed environments).
use super::Device;
use color_eyre::eyre::{Result, bail, ensure};
use std::{ffi::OsString, os::windows::ffi::OsStringExt, path::PathBuf};
use windows::{
    Win32::{
        Devices::{DeviceAndDriverInstallation::*, Properties::*},
        Foundation::{DEVPROPKEY, VARIANT_TRUE},
        System::{
            Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize},
            SystemInformation::GetSystemWindowsDirectoryW,
            UpdateAgent::{IUpdateSession, UpdateSession, orcSucceeded},
        },
    },
    core::{BSTR, HSTRING, PCWSTR},
};

fn check(rc: CONFIGRET, operation: &str) -> Result<()> {
    ensure!(rc == CR_SUCCESS, "{operation}: CONFIGRET {}", rc.0);
    Ok(())
}

fn ids() -> Result<Vec<u16>> {
    let flags = CM_GETIDLIST_FILTER_PRESENT;
    for _ in 0..3 {
        let mut len = 0;
        // SAFETY: null enumerator selects all present devices; the slice passed
        // to the second call has exactly the queried number of WCHARs.
        unsafe {
            check(
                CM_Get_Device_ID_List_SizeW(&mut len, PCWSTR::null(), flags),
                "device list size",
            )?;
            ensure!((2..=16_777_216).contains(&len), "Invalid device list length");
            let mut buf = vec![0; len as usize];
            let rc = CM_Get_Device_ID_ListW(PCWSTR::null(), &mut buf, flags);
            if rc == CR_BUFFER_SMALL {
                continue;
            }
            check(rc, "device list")?;
            return Ok(buf);
        }
    }
    bail!("Device list changed repeatedly during enumeration")
}

fn property(node: u32, key: &DEVPROPKEY) -> Result<String> {
    let mut ty = DEVPROPTYPE::default();
    let mut buf = [0u16; 2048];
    let mut bytes = std::mem::size_of_val(&buf) as u32;
    // SAFETY: ConfigMgr receives a writable buffer with its size in bytes.
    let rc = unsafe { CM_Get_DevNode_PropertyW(node, key, &mut ty, Some(buf.as_mut_ptr().cast()), &mut bytes, 0) };
    if rc == CR_NO_SUCH_VALUE {
        return Ok(String::new());
    }
    check(rc, "device property")?;
    ensure!(
        ty == DEVPROP_TYPE_STRING && bytes.is_multiple_of(2) && (bytes as usize) <= std::mem::size_of_val(&buf),
        "Invalid device string"
    );
    Ok(String::from_utf16_lossy(&buf[..bytes as usize / 2])
        .trim_end_matches('\0')
        .to_owned())
}

pub(super) fn devices() -> Result<Vec<Device>> {
    let mut result = Vec::new();
    for id in ids()?.split(|c| *c == 0).take_while(|v| !v.is_empty()) {
        let id = String::from_utf16(id)?;
        let mut node = 0;
        let mut status = CM_DEVNODE_STATUS_FLAGS::default();
        let mut problem = CM_PROB::default();
        // SAFETY: HSTRING is NUL terminated and lives through Locate; outputs
        // are initialized and the devnode handle needs no release.
        unsafe {
            let rc = CM_Locate_DevNodeW(&mut node, &HSTRING::from(&id), CM_LOCATE_DEVNODE_NORMAL);
            if rc == CR_NO_SUCH_DEVNODE {
                continue;
            }
            check(rc, "locate device")?;
            check(
                CM_Get_DevNode_Status(&mut status, &mut problem, node, 0),
                "device status",
            )?;
        }
        let name = property(node, &DEVPKEY_Device_DeviceDesc)?;
        result.push(Device {
            id,
            name,
            problem: if status.contains(DN_HAS_PROBLEM) {
                Some(problem.0)
            } else {
                None
            },
            parent: property(node, &DEVPKEY_Device_Parent)?,
            provider: property(node, &DEVPKEY_Device_DriverProvider)?,
            version: property(node, &DEVPKEY_Device_DriverVersion)?,
            inf: property(node, &DEVPKEY_Device_DriverInfPath)?,
            matching: property(node, &DEVPKEY_Device_MatchingDeviceId)?,
        });
    }
    ensure!(!result.is_empty(), "No present devices returned");
    Ok(result)
}

pub(super) fn inf(name: &str) -> Result<(PathBuf, bool)> {
    ensure!(
        super::filename(name) && name.to_ascii_lowercase().ends_with(".inf"),
        "Invalid INF name"
    );
    let mut dir = [0u16; 32768];
    // SAFETY: the generated binding derives capacity from the supplied slice.
    let len = unsafe { GetSystemWindowsDirectoryW(Some(&mut dir)) } as usize;
    ensure!(len > 0 && len < dir.len(), "Windows directory unavailable");
    let path = PathBuf::from(OsString::from_wide(&dir[..len])).join("INF").join(name);
    let mut signer = SP_INF_SIGNER_INFO_V2_W {
        cbSize: std::mem::size_of::<SP_INF_SIGNER_INFO_V2_W>() as u32,
        ..Default::default()
    };
    // SAFETY: the path is NUL terminated and the V2 structure advertises its size.
    let valid = unsafe { SetupVerifyInfFileW(&HSTRING::from(path.as_os_str()), None, &mut signer) }.as_bool();
    Ok((path, valid))
}

struct Apartment;
impl Drop for Apartment {
    fn drop(&mut self) {
        // SAFETY: created only after successful initialization on this thread.
        unsafe {
            CoUninitialize();
        }
    }
}

pub(super) fn candidates() -> Result<Vec<String>> {
    // SAFETY: WUA interfaces remain on this thread and drop before the COM guard.
    unsafe {
        CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        let _apartment = Apartment;
        let session: IUpdateSession = CoCreateInstance(&UpdateSession, None, CLSCTX_INPROC_SERVER)?;
        session.SetClientApplicationID(&BSTR::from("Topgrade DriverCheck"))?;
        let searcher = session.CreateUpdateSearcher()?;
        searcher.SetOnline(VARIANT_TRUE)?;
        let result = searcher.Search(&BSTR::from("IsInstalled=0 and Type='Driver'"))?;
        let code = result.ResultCode()?;
        let warnings = result.Warnings()?.Count()?;
        ensure!(
            code == orcSucceeded && warnings == 0,
            "WUA result {}, warnings {warnings}",
            code.0
        );
        let updates = result.Updates()?;
        let mut titles = Vec::new();
        for i in 0..updates.Count()? {
            let item = updates.get_Item(i)?;
            let hidden = if item.IsHidden()?.as_bool() { " [hidden]" } else { "" };
            titles.push(format!("{}{hidden}", String::from_utf16_lossy(&item.Title()?)));
        }
        Ok(titles)
    }
}
