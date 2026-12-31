use crate::utils::CancellationToken;
use std::path::{Path, PathBuf};

use anyhow::{Result, ensure};
use std::fs::{self, File};
use studio_core::{
    archive,
    input::{self, Access},
};

const MAX_DEPENDENCIES: u64 = 512 * 1024 * 1024;
const MAX_BUNDLE: u64 = 1024 * 1024 * 1024;

mod release;
pub(crate) use release::fetch;

pub(crate) fn verified_version(tag: &str, result: &crate::utils::CommandResult) -> bool {
    result.succeeded() && result.output.trim() == tag
}

#[test]
fn deployment_needs_success_and_the_selected_version() {
    use crate::utils::{CommandResult, CommandState};
    let selected = "v1.30.320";
    let mut result = CommandResult {
        state: CommandState::Exited,
        exit_code: Some(0),
        output: "v1.30.320\r\n".into(),
    };
    assert!(verified_version(selected, &result));
    result.exit_code = Some(1);
    assert!(!verified_version(selected, &result));
    result.exit_code = Some(0);
    for mismatch in ["", "v1.30.32", "v1.30.321", "v1.30.320\nerror"] {
        result.output = mismatch.into();
        assert!(!verified_version(selected, &result));
    }
}

/// Keep the verified packages sealed against replacement on Windows until
/// AddPackageAsync completes, including all dependencies unpacked from the ZIP.
pub(crate) struct Packages {
    pub paths: Vec<PathBuf>,
    _held: Vec<File>,
}

pub(crate) fn packages(
    root: &Path,
    bundle: &Path,
    zip_path: &Path,
    cancellation: &CancellationToken,
) -> Result<Packages> {
    ensure!(!cancellation.is_cancelled(), "WinGet bootstrap cancelled");
    input::check_directory(root)?;
    let mut held = vec![input::open(bundle, MAX_BUNDLE, Access::Snapshot)?];
    let source = input::open(zip_path, MAX_DEPENDENCIES, Access::Snapshot)?;
    let mut zip = archive::open(source, 512)?;
    let mut selected = Vec::new();
    let mut total = 0;
    // Admit the entire directory and all entry types before extracting a file.
    // Never use an archive member to create a directory or choose another root.
    for index in 0..zip.len() {
        ensure!(!cancellation.is_cancelled(), "WinGet bootstrap cancelled");
        let mut entry = zip.by_index(index)?;
        let name = archive::inspect(&mut entry)?;
        let Some((arch, file)) = name.split_once('/') else {
            continue;
        };
        if !arch.eq_ignore_ascii_case("x64") {
            continue;
        }
        ensure!(
            input::portable_component(file) && !entry.is_dir(),
            "Unexpected WinGet dependency path"
        );
        let Some((_, ext)) = file.rsplit_once('.') else {
            continue;
        };
        if ["appx", "msix", "msixbundle"]
            .iter()
            .any(|kind| ext.eq_ignore_ascii_case(kind))
        {
            ensure!(
                entry.size() > 0 && entry.size() <= MAX_DEPENDENCIES - total,
                "Unexpected WinGet dependency size"
            );
            total += entry.size();
            selected.push((index, file.to_owned()));
        }
    }
    ensure!(
        !selected.is_empty(),
        "No x64 MSIX or AppX dependencies in the WinGet release"
    );
    let directory = root.join("x64");
    fs::create_dir(&directory)?;
    let mut paths = Vec::new();
    for (index, file) in selected {
        input::check_directory(&directory)?;
        let path = directory.join(file);
        let mut output = File::create_new(&path)?;
        let entry = zip.by_index(index)?;
        let expected = entry.size();
        archive::copy(entry, &mut output, &mut total, || {
            cancellation.is_cancelled()
        })?;
        output.sync_all()?;
        drop(output);
        let verified = input::open(&path, expected, Access::Snapshot)?;
        ensure!(
            verified.metadata()?.len() == expected,
            "Incomplete WinGet dependency"
        );
        ensure!(
            input::hash_snapshot(&path, &verified)?
                == input::sha256(zip.by_index(index)?, expected)?,
            "WinGet dependency readback differs from its ZIP member"
        );
        held.push(verified);
        paths.push(path);
    }
    ensure!(
        total == 0 && !cancellation.is_cancelled(),
        "WinGet dependency extraction incomplete or cancelled"
    );
    paths.sort();
    Ok(Packages { paths, _held: held })
}

fn file_uri_string(path: &Path) -> anyhow::Result<String> {
    let path = path
        .to_str()
        .ok_or_else(|| anyhow::anyhow!("MSIX 路径不是有效 Unicode"))?
        .replace('\\', "/");
    // Workspace paths are canonical Windows paths. A Win32 verbatim
    // prefix is not a URI authority.
    let drive = |s: &str| {
        s.as_bytes().first().is_some_and(u8::is_ascii_alphabetic)
            && s.as_bytes().get(1..3) == Some(b":/")
    };
    let path = if let Some(unc) = path.strip_prefix("//?/UNC/") {
        format!("//{unc}")
    } else if let Some(value) = path.strip_prefix("//?/") {
        anyhow::ensure!(drive(value), "Unsupported WinGet device path");
        value.to_owned()
    } else {
        path
    };
    if !drive(&path)
        && !path.strip_prefix("//").is_some_and(|unc| {
            unc.split_once('/').is_some_and(|(host, file)| {
                !matches!(host, "" | "." | ".." | "?") && !file.is_empty()
            })
        })
    {
        anyhow::bail!("MSIX 路径不是 Windows 绝对路径：{path}");
    }
    let mut uri = if path.starts_with("//") {
        String::from("file:")
    } else {
        String::from("file:///")
    };
    for byte in path.bytes() {
        if byte.is_ascii_alphanumeric() || b"-._~/:".contains(&byte) {
            uri.push(byte as char);
        } else {
            use std::fmt::Write;
            write!(uri, "%{byte:02X}")?;
        }
    }
    Ok(uri)
}

#[cfg(target_os = "windows")]
pub fn install(
    bundle: &Path,
    dependencies: &[PathBuf],
    cancellation: &CancellationToken,
) -> anyhow::Result<()> {
    use std::time::{Duration, Instant};
    use windows::Foundation::Uri;
    use windows::Management::Deployment::{DeploymentOptions, PackageManager};
    use windows::Win32::System::WinRT::{RO_INIT_MULTITHREADED, RoInitialize, RoUninitialize};
    use windows::core::HSTRING;
    use windows_collections::IIterable;

    struct Apartment;
    impl Drop for Apartment {
        fn drop(&mut self) {
            unsafe { RoUninitialize() };
        }
    }

    unsafe { RoInitialize(RO_INIT_MULTITHREADED) }?;
    let _apartment = Apartment;
    let uri =
        |path: &Path| Uri::CreateUri(&HSTRING::from(file_uri_string(path)?)).map_err(Into::into);
    let bundle_uri = uri(bundle)?;
    let dependency_uris = dependencies
        .iter()
        .map(|path| uri(path).map(Some))
        .collect::<anyhow::Result<Vec<_>>>()?;
    let dependency_uris: IIterable<Uri> = dependency_uris.into();
    let operation = PackageManager::new()?.AddPackageAsync(
        &bundle_uri,
        &dependency_uris,
        DeploymentOptions::None,
    )?;
    let started = Instant::now();
    loop {
        if cancellation.is_cancelled() {
            let _ = operation.Cancel();
            anyhow::bail!("WinGet 安装已取消");
        }
        if started.elapsed() >= Duration::from_secs(600) {
            let _ = operation.Cancel();
            anyhow::bail!("WinGet 安装超过 10 分钟，已请求系统取消部署");
        }
        match operation.Status()?.0 {
            0 => std::thread::sleep(Duration::from_millis(250)),
            1 => {
                let result = operation.GetResults()?;
                let code = result.ExtendedErrorCode()?;
                if code.is_err() {
                    anyhow::bail!("MSIX 部署失败：{code:?} {}", result.ErrorText()?);
                }
                return Ok(());
            }
            2 => anyhow::bail!("WinGet 安装已被系统取消"),
            3 => anyhow::bail!("MSIX 部署失败：{:?}", operation.ErrorCode()?),
            status => anyhow::bail!("MSIX 部署返回未知状态：{status}"),
        }
    }
}

#[cfg(not(target_os = "windows"))]
pub fn install(
    _bundle: &Path,
    _dependencies: &[PathBuf],
    _cancellation: &CancellationToken,
) -> anyhow::Result<()> {
    anyhow::bail!("MSIX 部署仅支持 Windows")
}

#[cfg(test)]
mod tests {
    use super::file_uri_string;
    use std::path::Path;

    #[test]
    fn extracted_dependencies_are_selected_verified_and_not_overwritten() -> anyhow::Result<()> {
        use super::{CancellationToken, packages};
        use std::{fs, io::Write};
        use studio_core::output::Workspace;
        use zip::{ZipWriter, write::SimpleFileOptions};
        let staging = Workspace::new("winget-packages-")?;
        let root = staging.path();
        let bundle = root.join("example.msixbundle");
        fs::write(&bundle, b"bundle")?;
        let zip = root.join("dependencies.zip");
        let build = |names: &[&str], linked: bool| -> anyhow::Result<()> {
            let mut writer = ZipWriter::new(fs::File::create(&zip)?);
            let opts = SimpleFileOptions::default();
            writer.add_directory("x64/", opts)?;
            for name in names {
                writer.start_file(*name, opts)?;
                writer.write_all(name.as_bytes())?;
            }
            if linked {
                writer.add_symlink("arm64/link", "x64/ok.appx", opts)?;
            }
            writer.finish()?;
            Ok(())
        };
        let token = CancellationToken::default();
        let get = || packages(root, &bundle, &zip, &token);
        for (name, link) in [
            ("x64/another.MSIX", true),
            ("x64/OK.AppX", false),
            ("../outside.appx", false),
            ("x64/child/other.appx", false),
            ("x64/AUX.msix", false),
            ("x64/other.msix:stream", false),
        ] {
            build(&["x64/ok.appx", name], link)?;
            assert!(get().is_err(), "{name}");
            assert!(!root.join("x64").exists());
        }
        build(&["arm64/ok.appx", "x64/readme"], false)?;
        assert!(get().is_err());
        let members = [
            "x64/B.APPX",
            "x64/A.msix",
            "arm64/ignored.appx",
            "x64/readme",
        ];
        build(&members, false)?;
        let cancelled = CancellationToken::default();
        cancelled.cancel();
        assert!(packages(root, &bundle, &zip, &cancelled).is_err());
        assert!(!root.join("x64").exists());
        let inspected = get()?;
        let first = root.join("x64/A.msix");
        assert_eq!(inspected.paths, [first.clone(), root.join("x64/B.APPX")]);
        assert_eq!(fs::read(&first)?, b"x64/A.msix");
        assert!(!root.join("arm64").exists() && !root.join("x64/readme").exists());
        #[cfg(windows)]
        {
            assert!(fs::write(&first, "changed").is_err());
            assert!(fs::write(&bundle, "changed").is_err());
        }
        drop(inspected);
        fs::write(&first, b"keep")?;
        assert!(get().is_err());
        assert_eq!(fs::read(&first)?, b"keep");
        Ok(())
    }

    #[test]
    fn msix_uri_escapes_special_characters_and_preserves_unc_paths() {
        assert_eq!(
            file_uri_string(Path::new(r"C:\Users\我 #1\WinGet.msixbundle")).unwrap(),
            "file:///C:/Users/%E6%88%91%20%231/WinGet.msixbundle"
        );
        assert_eq!(
            file_uri_string(Path::new(r"\\host\share\WinGet.appx")).unwrap(),
            "file://host/share/WinGet.appx"
        );
        for (input, expected) in [
            (
                r"\\?\C:\WinGet #.msixbundle",
                "file:///C:/WinGet%20%23.msixbundle",
            ),
            (
                r"\\?\UNC\host\share\WinGet.appx",
                "file://host/share/WinGet.appx",
            ),
        ] {
            assert_eq!(file_uri_string(Path::new(input)).unwrap(), expected);
        }
        assert!(file_uri_string(Path::new(r"\\?\GLOBALROOT\device")).is_err());
        assert!(file_uri_string(Path::new(r"\\.\pipe\test")).is_err());
        assert!(file_uri_string(Path::new("relative.appx")).is_err());
        assert!(file_uri_string(Path::new("C:relative.appx")).is_err());
    }
}
