//! Read untrusted inventories and cache entries through a single, bounded handle.
use color_eyre::eyre::Result;
use std::{fs::File, io, path::Path};
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) use studio_core::input::bounded;
#[cfg(not(target_os = "macos"))]
pub(crate) use studio_core::input::open_regular;
pub(crate) use studio_core::input::{is_link, read_regular};

#[cfg(any(windows, test))]
pub(crate) fn sha256_path(path: &Path) -> Result<String> {
    let file = studio_core::input::open_regular(path)?;
    Ok(studio_core::input::hash_snapshot(path, &file)?)
}

pub(crate) fn sha256(file: File) -> Result<String> {
    let before = file.metadata()?;
    let digest = studio_core::input::sha256(&file, before.len())?;
    color_eyre::eyre::ensure!(
        studio_core::input::unchanged(&before, &file.metadata()?)?,
        "File changed while hashing"
    );
    Ok(digest)
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) fn exists(path: &Path) -> Result<bool> {
    match path.symlink_metadata() {
        Ok(_) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(error) => Err(error.into()),
    }
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) fn check_dir(path: &Path, private: bool) -> Result<()> {
    use color_eyre::eyre::Context;
    studio_core::input::user_directory(path, private).wrap_err_with(|| format!("Unsafe directory: {}", path.display()))
}

#[cfg(target_os = "macos")]
pub(crate) fn owned_directories(root: &Path, relative: &Path, create: bool) -> Result<std::path::PathBuf> {
    use studio_core::output::{Directories, user_directories};
    Ok(user_directories(
        root,
        relative,
        if create {
            Directories::Create
        } else {
            Directories::Require
        },
    )?)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub(crate) fn lower_hex_256(id: &str) -> bool {
    studio_core::revision::valid_hex(id, 64)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn consumes_only_one_lookahead_byte() {
        let mut data = &b"abcdef"[..];
        assert!(bounded(&mut data, 3).is_err());
        assert_eq!(data, b"ef");
        assert_eq!(bounded(&mut data, 2).unwrap(), b"ef");
        assert!(bounded(&mut data, 0).unwrap().is_empty());
    }

    #[test]
    fn bounded_file_and_streaming_digest() -> Result<()> {
        let root = tempfile::tempdir()?;
        let file = root.path().join("合成 file");
        std::fs::write(&file, b"abc")?;
        assert_eq!(read_regular(&file, 3)?, b"abc");
        assert_eq!(sha256_path(&file)?, sha256(File::open(&file)?)?);
        assert!(sha256_path(root.path()).is_err());
        #[cfg(unix)]
        {
            let alias = root.path().join("alias");
            std::os::unix::fs::symlink(&file, &alias)?;
            assert!(sha256_path(&alias).is_err());
            let opened = File::open(&file)?;
            std::fs::rename(&file, root.path().join("before"))?;
            std::fs::write(&file, b"abc")?;
            assert!(studio_core::input::hash_snapshot(&file, &opened).is_err());
        }
        assert!(read_regular(&file, 2).is_err());
        assert!(read_regular(root.path(), 4096).is_err());
        assert_eq!(
            sha256(File::open(file)?)?,
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        Ok(())
    }
}
