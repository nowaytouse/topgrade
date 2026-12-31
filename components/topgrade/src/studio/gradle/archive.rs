//! Extract only bounded regular Gradle distribution entries into private staging.
use crate::maintenance::archive;
use color_eyre::eyre::{Result, ensure, eyre};
use std::{
    fs::{self, DirBuilder, File, OpenOptions},
    io::{Read, Seek},
    os::unix::fs::{DirBuilderExt, OpenOptionsExt},
    path::{Path, PathBuf},
};

const MAX_FILES: usize = 8192;
const MAX_EXPANDED: u64 = 2 * 1024 * 1024 * 1024;

fn entry_path(path: &str, directory: bool, expected_root: &str) -> Result<PathBuf> {
    ensure!(
        path.len() <= 1024
            && path.bytes().all(|b| b.is_ascii_graphic())
            && path.split('/').next() == Some(expected_root)
            && (directory || path.contains('/')),
        "Unexpected Gradle ZIP root or filename"
    );
    Ok(PathBuf::from(path))
}

pub(super) fn extract(source: impl Read + Seek, directory: &Path, version: &str) -> Result<PathBuf> {
    let mut archive = archive::open(source, MAX_FILES)?;
    DirBuilder::new().mode(0o700).create(directory)?;
    let expected_root = format!("gradle-{version}");
    let mut remaining = MAX_EXPANDED;
    for index in 0..archive.len() {
        let mut member = archive.by_index(index)?;
        let is_dir = member.is_dir();
        let name = archive::inspect(&mut member)?;
        let path = entry_path(&name, is_dir, &expected_root)?;
        let dest = directory.join(&path);
        if is_dir {
            fs::create_dir_all(&dest)?;
            continue;
        }
        fs::create_dir_all(dest.parent().ok_or_else(|| eyre!("Gradle ZIP entry has no parent"))?)?;
        let mode = if path.ends_with("bin/gradle") { 0o755 } else { 0o644 };
        let mut file = OpenOptions::new().write(true).create_new(true).mode(mode).open(&dest)?;
        archive::copy(member, &mut file, &mut remaining, crate::ctrlc::interrupted)?;
        file.sync_all()?;
    }
    let root = directory.join(expected_root);
    File::open(&root)?.sync_all()?;
    Ok(root)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Cursor, Write};
    use zip::{ZipWriter, write::SimpleFileOptions};

    const VERSION: &str = "9.10.0-20261104002831+0000";

    #[test]
    fn stages_regular_files_and_rejects_escapes_and_symbolic_links() -> Result<()> {
        let root = format!("gradle-{VERSION}");
        let base = tempfile::tempdir()?;
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default();
        writer.start_file(format!("{root}/bin/gradle"), opts)?;
        writer.write_all(b"launcher")?;
        writer.add_directory(format!("{root}/lib/"), opts)?;
        let verified = extract(writer.finish()?, &base.path().join("valid"), VERSION)?;
        assert_eq!(fs::read(verified.join("bin/gradle"))?, b"launcher");
        assert!(verified.join("lib").is_dir());

        for name in [
            format!("{root}/../escape"),
            format!("/{root}/bin/gradle"),
            "different/bin/gradle".into(),
        ] {
            let mut bad = ZipWriter::new(Cursor::new(Vec::new()));
            bad.start_file(name, opts)?;
            assert!(extract(bad.finish()?, &base.path().join("unsafe"), VERSION).is_err());
        }
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        writer.add_symlink(format!("{root}/escape"), "/tmp", opts)?;
        let result = extract(writer.finish()?, &base.path().join("invalid"), VERSION);
        assert!(result.is_err());
        assert!(!base.path().join("invalid").join(root).join("escape").exists());
        Ok(())
    }

    #[test]
    fn rejects_crc_mismatch_while_streaming() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default().compression_method(zip::CompressionMethod::Stored);
        writer.start_file(format!("gradle-{VERSION}/bin/gradle"), opts)?;
        let content = b"fixture-launcher-content";
        writer.write_all(content)?;
        let mut bytes = writer.finish()?.into_inner();
        let payload = bytes
            .windows(content.len())
            .position(|window| window == content)
            .unwrap();
        bytes[payload] ^= 1;
        assert!(extract(Cursor::new(bytes), &directory.path().join("bad-crc"), VERSION).is_err());
        Ok(())
    }
}
