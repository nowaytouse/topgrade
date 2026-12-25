//! Narrow repair for split macOS framework flags in the installed zvbi pkg-config metadata.
use color_eyre::eyre::{ContextCompat, Result, ensure};
use std::{
    fs,
    io::{Read, Write},
    os::unix::fs::MetadataExt,
    path::Path,
};

use super::super::{check_dir, open_file};

const MAX_PC: u64 = 64 * 1024;
const FOUNDATION: &str = "-Wl,-framework -Wl,CoreFoundation";
const SERVICES: &str = "-Wl,-framework -Wl,CoreServices";

fn normalize(original: &str) -> Result<Option<String>> {
    let mut fields = original.split_inclusive('\n').filter(|line| line.starts_with("Libs:"));
    let line = fields.next().wrap_err("zvbi pkg-config metadata has no Libs field")?;
    ensure!(
        fields.next().is_none(),
        "Duplicate Libs fields in zvbi pkg-config metadata"
    );
    let tokens: Vec<_> = line.split_ascii_whitespace().collect();
    let repeated = tokens.iter().filter(|&&token| token == "-Wl,-framework").count();
    if repeated < 2 {
        return Ok(None);
    }
    // Only the reproduced pair is understood. Unknown/ambiguous flags must not
    // be guessed, dropped, or converted into a different linker invocation.
    ensure!(
        original
            .lines()
            .any(|row| row.strip_prefix("Name:").is_some_and(|name| name.trim() == "ZVBI"))
            && repeated == 2
            && tokens
                .windows(2)
                .filter(|pair| *pair == ["-Wl,-framework", "-Wl,CoreFoundation"])
                .count()
                == 1
            && tokens
                .windows(2)
                .filter(|pair| *pair == ["-Wl,-framework", "-Wl,CoreServices"])
                .count()
                == 1
            && line.matches(FOUNDATION).count() == 1
            && line.matches(SERVICES).count() == 1,
        "Unrecognized repeated framework flags in zvbi pkg-config metadata; refusing to guess"
    );
    let fixed = line
        .replace(FOUNDATION, "-Wl,-framework,CoreFoundation")
        .replace(SERVICES, "-Wl,-framework,CoreServices");
    Ok(Some(original.replacen(line, &fixed, 1)))
}

pub(super) fn verify_flags(flags: &str, repaired: bool) -> Result<()> {
    let tokens: Vec<_> = flags.split_ascii_whitespace().collect();
    for (index, token) in tokens.iter().enumerate() {
        if matches!(*token, "-Wl,CoreFoundation" | "-Wl,CoreServices") {
            ensure!(
                index > 0 && tokens[index - 1] == "-Wl,-framework",
                "pkg-config emitted an orphaned zvbi framework flag; refusing dependent upgrades"
            );
        }
    }
    if repaired {
        ensure!(
            tokens.contains(&"-Wl,-framework,CoreFoundation")
                && tokens.contains(&"-Wl,-framework,CoreServices")
                && !tokens.contains(&"-Wl,-framework"),
            "pkg-config did not verify the repaired zvbi framework flags; refusing dependent upgrades"
        );
    }
    Ok(())
}

/// Called under the existing HEAD-sync lock, before any dependent build and
/// immediately after replacing the provider. Store original bytes before a
/// same-directory, atomic replacement. No library, executable or formula edit.
pub(super) fn repair(prefix: &Path, state: &Path) -> Result<bool> {
    let opt = prefix.join("opt/zvbi");
    ensure!(opt.is_symlink() && opt.is_dir(), "Invalid active zvbi keg link");
    let keg = opt.canonicalize()?;
    let rack = prefix.join("Cellar/zvbi").canonicalize()?;
    ensure!(
        keg.parent() == Some(rack.as_path()),
        "Active zvbi points outside its cellar"
    );
    let path = keg.join("lib/pkgconfig/zvbi-0.2.pc");
    let mut file = open_file(&path, false, MAX_PC)?;
    let metadata = file.metadata()?;
    let mut original = String::new();
    (&mut file).take(MAX_PC + 1).read_to_string(&mut original)?;
    ensure!(
        original.len() as u64 <= MAX_PC,
        "zvbi pkg-config metadata exceeded the size limit"
    );
    let Some(fixed) = normalize(&original)? else {
        return Ok(false);
    };
    check_dir(state, false)?;
    let mut backup = tempfile::Builder::new()
        .prefix("zvbi-pkgconfig-original-")
        .tempfile_in(state)?;
    backup.write_all(original.as_bytes())?;
    backup.as_file().sync_all()?;
    let (_, backup_path) = backup.keep()?;
    fs::File::open(state)?.sync_all()?;

    let parent = path.parent().wrap_err("Missing pkg-config directory")?;
    let mut staged = tempfile::NamedTempFile::new_in(parent)?;
    staged.write_all(fixed.as_bytes())?;
    staged.as_file().set_permissions(metadata.permissions())?;
    staged.as_file().sync_all()?;
    let mut current = open_file(&path, false, MAX_PC)?;
    let current_metadata = current.metadata()?;
    let mut current_bytes = Vec::new();
    (&mut current).take(MAX_PC + 1).read_to_end(&mut current_bytes)?;
    ensure!(
        opt.canonicalize()? == keg
            && metadata.dev() == current_metadata.dev()
            && metadata.ino() == current_metadata.ino()
            && current_bytes == original.as_bytes(),
        "Active zvbi metadata changed before repair; original backup retained"
    );
    staged.persist(&path)?;
    fs::File::open(parent)?.sync_all()?;
    let mut readback = Vec::new();
    open_file(&path, false, MAX_PC)?
        .take(MAX_PC + 1)
        .read_to_end(&mut readback)?;
    ensure!(
        opt.canonicalize()? == keg && readback == fixed.as_bytes(),
        "zvbi metadata repair readback failed; backup: {}",
        backup_path.display()
    );
    println!(
        "Repaired zvbi framework flags; original metadata: {}",
        backup_path.display()
    );
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        fs,
        os::unix::fs::{PermissionsExt, symlink},
    };

    const BROKEN: &str = "Name: ZVBI \nVersion: 0.2.47\nLibs: -L${libdir} -lzvbi -lm -lintl -Wl,-framework -Wl,CoreFoundation -Wl,-framework -Wl,CoreServices -lpthread -lm -liconv -lpng -lz\nCflags: -I${includedir}\n";
    const FIXED: &str = "Name: ZVBI \nVersion: 0.2.47\nLibs: -L${libdir} -lzvbi -lm -lintl -Wl,-framework,CoreFoundation -Wl,-framework,CoreServices -lpthread -lm -liconv -lpng -lz\nCflags: -I${includedir}\n";

    fn fixture(content: &str) -> Result<(tempfile::TempDir, std::path::PathBuf, std::path::PathBuf)> {
        let root = tempfile::tempdir()?;
        let keg = root.path().join("Cellar/zvbi/0.2.47");
        let pc = keg.join("lib/pkgconfig/zvbi-0.2.pc");
        fs::create_dir_all(pc.parent().unwrap())?;
        fs::write(&pc, content)?;
        fs::set_permissions(&pc, fs::Permissions::from_mode(0o444))?;
        fs::create_dir_all(root.path().join("opt"))?;
        symlink(&keg, root.path().join("opt/zvbi"))?;
        let state = root.path().join("state");
        fs::create_dir(&state)?;
        Ok((root, pc, state))
    }

    #[test]
    fn repairs_both_frameworks_preserves_other_flags_and_is_idempotent() -> Result<()> {
        let (root, pc, state) = fixture(BROKEN)?;
        assert!(repair(root.path(), &state)?);
        assert_eq!(fs::read_to_string(&pc)?, FIXED);
        assert_eq!(fs::metadata(&pc)?.permissions().mode() & 0o777, 0o444);
        assert!(!repair(root.path(), &state)?);
        let backups = fs::read_dir(&state)?.collect::<std::io::Result<Vec<_>>>()?;
        assert_eq!(backups.len(), 1);
        assert_eq!(fs::read_to_string(backups[0].path())?, BROKEN);
        Ok(())
    }

    #[test]
    fn flags_are_checked_even_after_a_previous_repair() -> Result<()> {
        assert!(verify_flags("-lzvbi -Wl,CoreFoundation -Wl,-framework -Wl,CoreServices", false).is_err());
        assert!(verify_flags("-lzvbi -Wl,-framework -Wl,CoreFoundation", false).is_ok());
        assert!(verify_flags("-lzvbi -Wl,-framework,CoreFoundation", true).is_err());
        verify_flags("-lzvbi -Wl,-framework,CoreFoundation -Wl,-framework,CoreServices", true)
    }

    #[test]
    fn replacement_provider_is_repaired_and_verified_before_returning() -> Result<()> {
        let (root, old_pc, state) = fixture(BROKEN)?;
        let new_keg = root.path().join("Cellar/zvbi/0.2.48");
        let new_pc = new_keg.join("lib/pkgconfig/zvbi-0.2.pc");
        fs::create_dir_all(new_pc.parent().unwrap())?;
        fs::write(&new_pc, BROKEN.replace("0.2.47", "0.2.48"))?;
        let brew = root.path().join("brew");
        fs::write(
            &brew,
            r#"#!/bin/sh
set -eu
base=$(dirname "$0")
case "$1" in
--prefix) printf '%s\n' "$base" ;;
outdated)
    if [ -f "$base/upgraded" ]; then
        echo '{"formulae":[],"casks":[]}'
    else
        echo '{"formulae":[{"name":"zvbi","pinned":false,"current_version":"0.2.48","installed_versions":["0.2.47"]}],"casks":[]}'
        exit 1
    fi ;;
fetch)
    [ "$2 $3 $4" = "--formula --retry zvbi" ]
    [ "$HOMEBREW_DOWNLOAD_CONCURRENCY" = 1 ]
    touch "$base/fetched" ;;
upgrade)
    [ -f "$base/fetched" ]
    if [ "$2" = --dry-run ]; then
        echo 'zvbi 0.2.47 -> 0.2.48'
    else
        [ "$HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK" = 1 ]
        [ "$HOMEBREW_NO_AUTOREMOVE" = 1 ]
        grep -q -- '-Wl,-framework,CoreFoundation' "$base/opt/zvbi/lib/pkgconfig/zvbi-0.2.pc"
        rm "$base/opt/zvbi"
        ln -s "$base/Cellar/zvbi/0.2.48" "$base/opt/zvbi"
        touch "$base/upgraded"
    fi ;;
*) exit 2 ;;
esac
"#,
        )?;
        fs::set_permissions(&brew, fs::Permissions::from_mode(0o755))?;
        let pc_tool = root.path().join("bin/pkg-config");
        fs::create_dir_all(pc_tool.parent().unwrap())?;
        fs::write(
            &pc_tool,
            r#"#!/bin/sh
set -eu
grep -q -- '-Wl,-framework,CoreFoundation -Wl,-framework,CoreServices' "$PKG_CONFIG_LIBDIR/zvbi-0.2.pc"
printf '%s\n' '-lzvbi -Wl,-framework,CoreFoundation -Wl,-framework,CoreServices'
"#,
        )?;
        fs::set_permissions(&pc_tool, fs::Permissions::from_mode(0o755))?;
        let sync = super::super::Headsync {
            brew,
            state: state.clone(),
            git_config_index: None,
            rolling_z3_for_llvm: false,
        };
        sync.prepare_zvbi(&["zvbi".to_owned()], &[])?;
        assert!(root.path().join("upgraded").exists());
        assert_eq!(fs::read_to_string(old_pc)?, FIXED);
        assert_eq!(fs::read_to_string(new_pc)?, FIXED.replace("0.2.47", "0.2.48"));
        assert_eq!(fs::read_dir(state)?.count(), 2);
        Ok(())
    }

    #[test]
    fn keeps_working_or_single_framework_metadata_byte_identical() -> Result<()> {
        for contents in [FIXED.to_owned(), BROKEN.replace(" -Wl,-framework -Wl,CoreServices", "")] {
            let (root, pc, state) = fixture(&contents)?;
            assert!(!repair(root.path(), &state)?);
            assert_eq!(fs::read_to_string(&pc)?, contents);
            assert_eq!(fs::read_dir(&state)?.count(), 0);
        }
        Ok(())
    }

    #[test]
    fn rejects_unknown_repeated_frameworks_and_symlinked_metadata() -> Result<()> {
        let unknown = BROKEN.replace("CoreServices", "DifferentFramework");
        let (root, pc, state) = fixture(&unknown)?;
        assert!(repair(root.path(), &state).is_err());
        assert_eq!(fs::read_to_string(&pc)?, unknown);
        let (root, pc, state) = fixture(BROKEN)?;
        let external = root.path().join("external.pc");
        fs::rename(&pc, &external)?;
        symlink(&external, &pc)?;
        assert!(repair(root.path(), &state).is_err());
        assert_eq!(fs::read_to_string(&external)?, BROKEN);
        Ok(())
    }
}
