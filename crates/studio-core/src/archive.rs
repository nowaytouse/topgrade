//! Archive admission and bounded streaming for downloaded and cached artifacts.
//! Each updater still chooses its source, expected layout, byte limits and destination.
use std::io::Result;
use std::{
    collections::HashSet,
    io::{self, Read, Seek, Write},
};
use zip::{ZipArchive, read::ZipFile};

fn invalid(reason: &'static str) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, reason)
}

pub fn relative(raw: &[u8]) -> Result<&str> {
    let raw = std::str::from_utf8(raw).map_err(|_| invalid("Non-UTF-8 archive entry"))?;
    let name = raw.strip_suffix('/').unwrap_or(raw);
    if name.contains(['\\', ':'])
        || name.chars().any(char::is_control)
        || name.split('/').any(|part| matches!(part, "" | "." | ".."))
    {
        return Err(invalid("Unsafe archive entry path"));
    }
    Ok(name)
}

pub fn open<R: Read + Seek>(source: R, limit: usize) -> Result<ZipArchive<R>> {
    let mut zip = ZipArchive::new(source)?;
    if zip.is_empty() || zip.len() > limit {
        return Err(invalid("Unexpected ZIP entry count"));
    }
    // Also rejects repeated raw names, overlapping payloads and unlisted local headers.
    zip.validate_header_consistency()?;
    let mut paths = HashSet::new();
    for raw in zip.file_names_raw() {
        if !paths.insert(relative(raw)?.to_lowercase()) {
            return Err(invalid("Conflicting ZIP entry paths"));
        }
    }
    Ok(zip)
}

fn check_kind(directory: bool, mode: Option<u32>, linked: bool, encrypted: bool) -> Result<()> {
    // These bits belong to the ZIP Unix external attributes, including on Windows.
    let kind = mode.unwrap_or(0) & 0o170000;
    if linked || encrypted || (kind != 0 && kind != if directory { 0o040000 } else { 0o100000 }) {
        return Err(invalid(
            "ZIP entry is encrypted, a link, a special file or has a conflicting type",
        ));
    }
    Ok(())
}

/// Validate an entry before using its contents, including the payload of a directory.
pub fn inspect<R: Read>(entry: &mut ZipFile<'_, R>) -> Result<String> {
    let directory = entry.is_dir();
    check_kind(
        directory,
        entry.unix_mode(),
        entry.is_symlink(),
        entry.encrypted(),
    )?;
    if directory != entry.name_raw().ends_with(b"/") {
        return Err(invalid("ZIP entry type differs from its path"));
    }
    if directory && (entry.size() != 0 || entry.read(&mut [0u8; 1])? != 0) {
        return Err(invalid("ZIP directory contains data"));
    }
    Ok(relative(entry.name_raw())?.to_owned())
}

/// Read an extra byte to force end-of-stream and CRC validation, even when
/// the input declared exactly the allowed length. Debit only complete entries.
pub fn copy<R: Read>(
    entry: ZipFile<'_, R>,
    target: &mut impl Write,
    remaining: &mut u64,
    cancelled: impl Fn() -> bool,
) -> Result<()> {
    let size = entry.size();
    if entry.is_dir() {
        return Err(invalid("Cannot extract a directory as a file"));
    }
    copy_exact(entry, size, target, remaining, cancelled)
}

/// A ZIP decoder must see EOF to verify its CRC. TAR decoders must also
/// deliver exactly the declared length. Never debit a partial transfer.
pub fn copy_exact(
    entry: impl Read,
    size: u64,
    target: &mut impl Write,
    remaining: &mut u64,
    cancelled: impl Fn() -> bool,
) -> Result<()> {
    if size > *remaining {
        return Err(invalid("Archive entry exceeds its extraction limit"));
    }
    // Keep the CRC probe byte off the destination and check cancellation
    // between reads even for a single large member.
    let mut entry = entry.take(
        size.checked_add(1)
            .ok_or_else(|| invalid("Archive entry length overflow"))?,
    );
    let mut buffer = [0u8; 32 * 1024];
    let mut received = 0;
    loop {
        if cancelled() {
            return Err(io::Error::other("Archive extraction cancelled"));
        }
        let n = match entry.read(&mut buffer) {
            Ok(0) => break,
            Ok(n) => n,
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        };
        if cancelled() {
            return Err(io::Error::other("Archive extraction cancelled"));
        }
        if n as u64 > size - received {
            return Err(invalid("Archive entry length mismatch"));
        }
        target.write_all(&buffer[..n])?;
        received += n as u64;
    }
    if received != size {
        return Err(invalid("Archive entry length mismatch"));
    }
    *remaining -= size;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;
    use zip::{CompressionMethod, ZipWriter, write::SimpleFileOptions};

    fn fixture(names: &[&str]) -> Result<Vec<u8>> {
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let options = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
        for name in names {
            writer.start_file(*name, options)?;
            writer.write_all(b"fixture-123")?;
        }
        Ok(writer.finish()?.into_inner())
    }

    #[test]
    fn names_are_normalized_once_before_any_extraction() -> Result<()> {
        for bad in [
            "", ".", "/bin", "a//b", "a/./b", "a/../b", "a\\b", "c:/root", "a\0b", "a/\nb", "a//",
        ] {
            assert!(relative(bad.as_bytes()).is_err(), "{bad:?}");
        }
        let mut regular = open(Cursor::new(fixture(&["安装 包/名称"])?), 1)?;
        assert_eq!(inspect(&mut regular.by_index(0)?)?, "安装 包/名称");
        for pair in [
            ["Bin/TOOL", "bin/tool"],
            ["Dir", "dir/"],
            ["Doc/É", "doc/é"],
        ] {
            assert!(open(Cursor::new(fixture(&pair)?), 2).is_err());
        }
        assert!(open(Cursor::new(fixture(&["a", "b"])?), 1).is_err());
        Ok(())
    }

    #[test]
    fn zip_types_are_consistent_on_unix_and_windows() -> Result<()> {
        for (folder, mode) in [(false, 0o100755), (true, 0o040755)] {
            check_kind(folder, None, false, false)?;
            check_kind(folder, Some(mode), false, false)?;
            assert!(check_kind(!folder, Some(mode), false, false).is_err());
            for special in [0o010600, 0o020600, 0o060600, 0o120777, 0o140600] {
                assert!(check_kind(folder, Some(special), false, false).is_err());
            }
            assert!(check_kind(folder, None, true, false).is_err());
            assert!(check_kind(folder, None, false, true).is_err());
        }
        let mut writer = ZipWriter::new(Cursor::new(Vec::new()));
        let opts = SimpleFileOptions::default();
        writer.add_directory("real/", opts)?;
        writer.add_symlink("link", "real", opts)?;
        let mut zip = open(writer.finish()?, 2)?;
        assert_eq!(inspect(&mut zip.by_index(0)?)?, "real");
        assert!(inspect(&mut zip.by_index(1)?).is_err());
        Ok(())
    }

    #[test]
    fn copy_limits_cover_all_members_and_crc_failures_do_not_consume_budget() -> Result<()> {
        let bytes = fixture(&["a", "b"])?;
        let mut zip = open(Cursor::new(&bytes), 2)?;
        let mut left = 21;
        let mut output = Vec::new();
        let calls = std::cell::Cell::new(0);
        assert!(
            copy(zip.by_index(0)?, &mut output, &mut left, || {
                calls.set(calls.get() + 1);
                calls.get() > 1
            })
            .is_err()
        );
        assert!(output.is_empty());
        assert_eq!(left, 21);
        copy(zip.by_index(0)?, &mut output, &mut left, || false)?;
        assert_eq!(left, 10);
        assert!(copy(zip.by_index(1)?, &mut output, &mut left, || false).is_err());
        assert_eq!(output, b"fixture-123");
        assert_eq!(left, 10);
        let mut corrupt = bytes;
        let offset = corrupt
            .windows(11)
            .position(|v| v == b"fixture-123")
            .unwrap();
        corrupt[offset] ^= 1;
        let mut zip = open(Cursor::new(corrupt), 2)?;
        let mut left = 11;
        assert!(copy(zip.by_index(0)?, &mut io::sink(), &mut left, || false).is_err());
        assert_eq!(left, 11);
        Ok(())
    }
}

#[test]
fn raw_members_cannot_exceed_declared_or_total_sizes() -> Result<()> {
    let mut total = 7;
    let mut dest = Vec::new();
    for (input, size) in [("early", 6), ("extra", 4), ("12345678", 8)] {
        dest.clear();
        assert!(copy_exact(input.as_bytes(), size, &mut dest, &mut total, || false).is_err());
        assert_eq!(total, 7);
        assert!(dest.len() <= size as usize);
    }
    dest.clear();
    assert!(copy_exact(&b"ok"[..], 2, &mut dest, &mut total, || true).is_err());
    assert_eq!((dest.len(), total), (0, 7));
    copy_exact(&b"ok"[..], 2, &mut dest, &mut total, || false)?;
    assert_eq!((dest.as_slice(), total), (&b"ok"[..], 5));
    Ok(())
}
