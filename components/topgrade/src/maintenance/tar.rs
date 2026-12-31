//! TAR readers choose their own source and permitted tree. Inspect
//! paths and types before creating anything and copy only regular files.
use color_eyre::eyre::{Result, ensure};
use std::{collections::BTreeSet, io::Read};

pub(crate) fn inspect<R: Read>(entry: &tar::Entry<'_, R>, seen: &mut BTreeSet<String>, limit: usize) -> Result<String> {
    let raw = entry.path_bytes();
    let name = studio_core::archive::relative(&raw)?;
    let kind = entry.header().entry_type();
    ensure!(
        kind.is_file() || kind.is_dir() && entry.size() == 0,
        "Unsupported TAR entry type"
    );
    ensure!(kind.is_dir() || !raw.ends_with(b"/"), "Invalid TAR file name");
    ensure!(
        seen.len() < limit && seen.insert(name.to_owned()),
        "Duplicate or excessive TAR members"
    );
    Ok(name.to_owned())
}
