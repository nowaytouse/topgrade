//! Validate the fields together. A package name in an unrelated field
//! does not establish which executable the execution alias will select.
use anyhow::{Context, Result, ensure};

const FAMILY: &str = "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe";
const APP: &str = "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe!winget";
const APP_EXEC_LINK: u32 = 0x8000_001b;

pub(super) fn verify(data: &[u8], windows_apps: &str) -> Result<()> {
    ensure!(
        (12..=16_384).contains(&data.len())
            && u32::from_le_bytes(data[..4].try_into()?) == APP_EXEC_LINK
            && 8 + usize::from(u16::from_le_bytes(data[4..6].try_into()?)) == data.len()
            && u32::from_le_bytes(data[8..12].try_into()?) == 3,
        "Expected a complete Windows AppExecLink v3"
    );
    let (units, trailing) = data[12..].as_chunks::<2>();
    ensure!(trailing.is_empty(), "Incomplete AppExecLink text");
    let units = units
        .iter()
        .copied()
        .map(u16::from_le_bytes)
        .collect::<Vec<_>>();
    let text = String::from_utf16(&units).context("Invalid AppExecLink text")?;
    let mut fields = text.split('\0');
    ensure!(
        fields.next() == Some(FAMILY) && fields.next() == Some(APP),
        "Expected Microsoft's Desktop App Installer WinGet application"
    );
    let program = fields.next().context("Missing WinGet target")?;
    let flags = fields.next().context("Missing WinGet execution flags")?;
    ensure!(
        !flags.is_empty()
            && flags.bytes().all(|b| b.is_ascii_digit())
            && flags.parse::<u32>().is_ok()
            && fields.next() == Some("")
            && fields.next().is_none(),
        "Invalid WinGet alias fields"
    );
    // Require a direct package child. Do not normalize dot segments,
    // alternate separators, device namespaces or alternate data streams.
    let mut path = program.rsplitn(3, '\\');
    let executable = path.next().context("Missing WinGet executable")?;
    let folder = path.next().context("Missing App Installer directory")?;
    let root = path.next().context("Missing WindowsApps directory")?;
    ensure!(
        root.eq_ignore_ascii_case(windows_apps) && executable.eq_ignore_ascii_case("winget.exe"),
        "WinGet must come from the protected WindowsApps directory"
    );
    let (version, architecture) = folder
        .strip_prefix("Microsoft.DesktopAppInstaller_")
        .and_then(|name| name.strip_suffix("__8wekyb3d8bbwe"))
        .and_then(|package| package.split_once('_'))
        .context("Unexpected WinGet package identity")?;
    ensure!(
        matches!(architecture, "x86" | "x64" | "arm" | "arm64" | "neutral")
            && studio_core::revision::numeric_version::<4>(version)
                .is_some_and(|parts| parts.into_iter().all(|v| u16::try_from(v).is_ok())),
        "Invalid WinGet package version or architecture"
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const ROOT: &str = r"D:\程序\WindowsApps";
    const TARGET: &str = r"D:\程序\WindowsApps\Microsoft.DesktopAppInstaller_1.30.320.0_x64__8wekyb3d8bbwe\winget.exe";
    fn packet(text: &str) -> Vec<u8> {
        let mut data = vec![27, 0, 0, 128, 0, 0, 0, 0, 3, 0, 0, 0];
        data.extend(text.encode_utf16().flat_map(u16::to_le_bytes));
        let size = (data.len() - 8) as u16;
        data[4..6].copy_from_slice(&size.to_le_bytes());
        data
    }

    #[test]
    fn alias_requires_all_four_fields_in_their_defined_order() -> Result<()> {
        let text = format!("{FAMILY}\0{APP}\0{TARGET}\0{}\0", "0");
        let original = packet(&text);
        verify(&original, ROOT)?;
        verify(&packet(&text.replace("x64", "arm64")), ROOT)?;
        verify(&packet(&text.replace("winget.exe", "WinGet.exe")), ROOT)?;
        for bad in [
            text.replace("!winget", "!other"),
            text.replacen(FAMILY, "Other", 1),
            text.replace("1.30.320.0", "1.30.65536.0"),
            text.replace("1.30.320.0", "1.030.320.0"),
            text.replace("x64", "x64_extra"),
            text.replace("__8wekyb3d8bbwe", "__another"),
            text.replace(ROOT, r"D:\程序\WindowsApps\sub"),
            text.replace(ROOT, r"D:\程序\WindowsApps\..\public"),
            text.replace("winget.exe", "winget.exe:other"),
            text.replace("winget.exe", r"sub\winget.exe"),
            format!("other\0{FAMILY}\0{APP}\0{TARGET}\0"),
            format!("{text}{TARGET}\0"),
            format!("{text}\0"),
            text.trim_end_matches('\0').into(),
        ] {
            assert!(verify(&packet(&bad), ROOT).is_err(), "{bad:?}");
        }
        assert!(verify(&original, r"D:\WindowsApps").is_err());
        for index in [0, 4, 8] {
            let mut bad = original.clone();
            bad[index] ^= 1;
            assert!(verify(&bad, ROOT).is_err());
        }
        for end in 0..original.len() {
            assert!(verify(&original[..end], ROOT).is_err());
        }
        let mut odd = original.clone();
        odd.push(0);
        odd[4] += 1;
        assert!(verify(&odd, ROOT).is_err());
        let mut invalid = original;
        invalid[12..14].copy_from_slice(&0xd800u16.to_le_bytes());
        assert!(verify(&invalid, ROOT).is_err());
        Ok(())
    }
}
