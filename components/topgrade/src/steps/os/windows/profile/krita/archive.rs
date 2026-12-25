use super::*;
use std::io::{Read, Write};
use zip::{ZipArchive, ZipWriter, write::SimpleFileOptions};

pub(super) type Files = BTreeMap<String, Vec<u8>>;
pub(super) const MANIFEST: &str = "META-INF/manifest.xml";
pub(super) const LINKS: &str = "META-INF/shared.json";
pub(super) const ORIGINAL: &str = "META-INF/source-manifest.xml";
pub(super) const POOL: &str = "Krita_Shared.bundle";
const NS: &str = "urn:oasis:names:tc:opendocument:xmlns:manifest:1.0";
pub(super) const MIME: &[u8] = b"application/x-krita-resourcebundle";

pub(super) fn safe(name: &str) -> bool {
    !name.is_empty()
        && name.split('/').all(|part| {
            let stem = part.split('.').next().unwrap_or("").trim_end().to_ascii_uppercase();
            !part.is_empty()
                && !part.ends_with(['.', ' '])
                && !part.contains(['\\', ':', '<', '>', '"', '|', '?', '*'])
                && !part.chars().any(char::is_control)
                && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL" | "CONIN$" | "CONOUT$")
                && !((stem.starts_with("COM") || stem.starts_with("LPT"))
                    && stem[3..].chars().count() == 1
                    && stem.ends_with(|c: char| c.is_ascii_digit() || "¹²³".contains(c)))
        })
}
pub(super) fn unpack(path: &Path, module: &str, out: &Path) -> Result<()> {
    let mut fork = false;
    let desktop = format!("{module}.desktop");
    let prefix = format!("{module}/");
    read(path, 1024 << 20, |key, data| {
        if key == "ORIGIN.txt" {
            fork = std::str::from_utf8(&data)?.lines().any(|line| line == "Channel: fork");
        }
        if key == desktop || key.starts_with(&prefix) {
            let dest = out.join(key);
            fs::create_dir_all(dest.parent().context("Bad plugin path")?)?;
            fs::File::create_new(dest)?.write_all(&data)?;
        }
        Ok(())
    })?;
    let metadata = fs::read_to_string(out.join(desktop))?;
    let libraries: Vec<_> = metadata
        .lines()
        .filter_map(|line| line.trim().strip_prefix("X-KDE-Library="))
        .collect();
    ensure!(
        fork && libraries == [module] && out.join(module).join("__init__.py").is_file(),
        "Wrong Krita plugin identity"
    );
    Ok(())
}
fn read(path: &Path, mut left: u64, mut visit: impl FnMut(&str, Vec<u8>) -> Result<()>) -> Result<()> {
    plain(path)?;
    let mut zip = ZipArchive::new(fs::File::open(path)?)?;
    ensure!(zip.len() <= 50000, "Too many ZIP entries");
    zip.validate_header_consistency()?;
    let mut seen = BTreeSet::new();
    for i in 0..zip.len() {
        let file = zip.by_index(i)?;
        let raw = std::str::from_utf8(file.name_raw())?;
        let key = raw.strip_suffix('/').unwrap_or(raw).to_owned();
        ensure!(
            safe(&key) && seen.insert(key.to_lowercase()) && !file.is_symlink(),
            "Unsafe or duplicate archive entry"
        );
        if file.is_dir() {
            continue;
        }
        let size = file.size();
        ensure!(size <= left, "Oversize resource archive");
        left -= size;
        let mut data = Vec::new();
        file.take(size + 1).read_to_end(&mut data)?;
        ensure!(data.len() as u64 == size, "Invalid ZIP size");
        visit(&key, data)?;
    }
    Ok(())
}
pub(super) fn load(path: &Path) -> Result<Files> {
    let mut files = Files::new();
    read(path, 512 << 20, |name, data| {
        files.insert(name.to_string(), data);
        Ok(())
    })?;
    ensure!(
        files.get("mimetype").map(Vec::as_slice) == Some(MIME),
        "Invalid Krita bundle type"
    );
    Ok(files)
}
pub(super) fn write(path: &Path, files: &Files) -> Result<()> {
    let mut zip = ZipWriter::new(fs::File::create_new(path)?);
    for key in std::iter::once("mimetype").chain(files.keys().map(String::as_str).filter(|k| *k != "mimetype")) {
        let mut options = SimpleFileOptions::default();
        if key == "mimetype" {
            options = options.compression_method(zip::CompressionMethod::Stored);
        }
        zip.start_file(key, options)?;
        zip.write_all(&files[key])?;
    }
    zip.finish()?.sync_all()?;
    ensure!(&load(path)? == files, "Shared archive round trip failed");
    Ok(())
}
pub(super) fn content(files: &Files) -> String {
    fingerprint(&files.iter().map(|(k, v)| (k.clone(), digest(v))).collect())
}
pub(super) struct Entry {
    pub md5: String,
    pub tags: BTreeSet<String>,
    pub range: std::ops::Range<usize>,
}
pub(super) fn index(files: &Files) -> Result<BTreeMap<String, Entry>> {
    let xml = files.get(MANIFEST).context("Missing brush manifest")?;
    ensure!(xml.len() <= 4 << 20, "Oversize manifest");
    let doc = roxmltree::Document::parse(std::str::from_utf8(xml)?)?;
    let root = doc.root_element();
    ensure!(root.has_tag_name((NS, "manifest")), "Not a Krita manifest");
    let mut entries = BTreeMap::new();
    for node in root.children().filter(|n| n.is_element()) {
        let key = node.attribute((NS, "full-path")).context("Missing resource path")?;
        ensure!(key == "/" || files.contains_key(key), "Missing brush resource");
        let entry = Entry {
            md5: node.attribute((NS, "md5sum")).unwrap_or_default().into(),
            tags: node
                .descendants()
                .filter(|n| n.has_tag_name((NS, "tag")))
                .map(|tag| tag.text().unwrap_or_default().into())
                .collect(),
            range: node.range(),
        };
        ensure!(entries.insert(key.to_owned(), entry).is_none(), "Duplicate brush entry");
    }
    ensure!(entries.contains_key("/"), "Missing root in manifest");
    Ok(entries)
}
pub(super) fn validate(old: &Files, new: &Files) -> Result<()> {
    let prior = index(old)?;
    let next = index(new)?;
    for key in new.keys() {
        let lower = key.to_lowercase();
        ensure!(
            key != ORIGINAL
                && key != LINKS
                && !matches!(
                    lower.rsplit('.').next(),
                    Some(
                        "py" | "pyc"
                            | "desktop"
                            | "exe"
                            | "dll"
                            | "ps1"
                            | "vbs"
                            | "js"
                            | "pyd"
                            | "so"
                            | "dylib"
                            | "bat"
                            | "cmd"
                            | "sh"
                            | "lnk"
                            | "msi"
                            | "com"
                            | "scr"
                    )
                ),
            "Code or shared metadata in update"
        );
        if matches!(lower.split('/').next(), Some("paintoppresets" | "brushes" | "patterns")) {
            ensure!(
                next.contains_key(key) || old.get(key) == new.get(key),
                "Unindexed brush"
            );
        }
    }
    for (key, bytes) in old {
        if key.contains('/') && !key.starts_with("META-INF/") {
            ensure!(
                new.get(key) == Some(bytes),
                "Existing brush resource changed or removed"
            );
        }
    }
    for (key, item) in &prior {
        ensure!(
            next.get(key).is_some_and(|n| item.tags.is_subset(&n.tags)),
            "Resource or tag removed"
        );
    }
    for (key, item) in &next {
        if key != "/" && !(old.get(key) == new.get(key) && prior.get(key).is_some_and(|e| e.md5 == item.md5)) {
            ensure!(
                format!("{:x}", md5::compute(&new[key])) == item.md5,
                "Invalid resource MD5"
            );
        }
    }
    Ok(())
}
