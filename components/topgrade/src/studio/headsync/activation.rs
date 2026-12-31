use std::{
    fs,
    os::unix::fs::PermissionsExt,
    path::{Component, Path, PathBuf},
};

use color_eyre::eyre::{Context, ContextCompat, Result, ensure};

use serde::{Deserialize, Serialize};

use super::{
    super::{MAX_JSON, exists, read_json_bytes},
    basename, names,
};

const PENDING: &str = "formula-links-pending.json";

pub(super) fn prepare(state: &Path, prefix: &Path, batch: &[&str]) -> Result<()> {
    let linked = batch
        .iter()
        .filter_map(|name| LinkedFormula::capture(prefix, name).transpose())
        .collect::<Result<Vec<_>>>()?;
    if !linked.is_empty() {
        let bytes = serde_json::to_vec(&linked)?;
        ensure!(
            bytes.len() as u64 <= MAX_JSON,
            "Homebrew activation record exceeds its size limit"
        );
        crate::maintenance::state::publish(&state.join(PENDING), &bytes, false)?;
    }
    Ok(())
}

pub(super) fn finish(state: &Path, prefix: &Path, mut relink: impl FnMut(&Path) -> Result<()>) -> Result<()> {
    let path = state.join(PENDING);
    if !exists(&path)? {
        return Ok(());
    }
    let records: Vec<LinkedFormula> = crate::strict_json::decode(&read_json_bytes(&path, true)?)?;
    ensure!(!records.is_empty(), "Empty Homebrew activation record");
    for record in &records {
        record.validate()?;
    }
    let mut problems = Vec::new();
    for record in records {
        if let Err(error) = record.recover(prefix, &mut relink) {
            problems.push(format!("{}: {error:#}", record.name));
        }
    }
    ensure!(
        problems.is_empty(),
        "Homebrew activation is incomplete. Inspect the listed links before retrying. Record: {}\n{}",
        path.display(),
        problems.join("\n")
    );
    fs::remove_file(&path)?;
    fs::File::open(state)?.sync_all()?;
    Ok(())
}

/// Only verify entry points that Homebrew actually owned before this upgrade.
#[derive(Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
struct LinkedFormula {
    name: String,
    version: String,
    commands: Vec<PathBuf>,
}

impl LinkedFormula {
    fn capture(prefix: &Path, name: &str) -> Result<Option<Self>> {
        let short = basename(name);
        if !exists(&prefix.join("var/homebrew/linked").join(short))? {
            return Ok(None); // keg-only and deliberately unlinked installations
        }
        let keg = linked_keg(prefix, short)?;
        let mut commands = Vec::new();
        for dir in ["bin", "sbin"] {
            if !keg.join(dir).try_exists()? {
                continue;
            }
            for entry in fs::read_dir(keg.join(dir))? {
                let path = Path::new(dir).join(entry?.file_name());
                let public = prefix.join(&path);
                let installed = keg.join(&path);
                if executable(&installed)?
                    && public.is_symlink()
                    && public.try_exists()?
                    && public.canonicalize()? == installed.canonicalize()?
                {
                    commands.push(path);
                }
            }
        }
        Ok(Some(Self {
            name: name.to_owned(),
            version: version(&keg)?.to_owned(),
            commands,
        }))
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            names(&self.name)? == [self.name.as_str()],
            "Invalid formula in Homebrew activation record"
        );
        for path in &self.commands {
            let mut parts = path.components();
            ensure!(
                matches!(parts.next(), Some(Component::Normal(d)) if d == "bin" || d == "sbin")
                    && matches!(parts.next(), Some(Component::Normal(_)))
                    && parts.next().is_none(),
                "Invalid command path in Homebrew activation record"
            );
        }
        Ok(())
    }

    fn owned_receipt(name: &str, keg: &Path) -> Result<serde_json::Value> {
        let tab = read_tab(keg)?;
        let tap = name.rsplit_once('/').map_or("homebrew/core", |(tap, _)| tap);
        let spec = if version(keg)?.starts_with("HEAD-") {
            "head"
        } else {
            "stable"
        };
        ensure!(
            tab.pointer("/source/tap").and_then(|v| v.as_str()) == Some(tap)
                && tab.pointer("/source/spec").and_then(|v| v.as_str()) == Some(spec),
            "Cannot confirm Homebrew ownership of {}",
            keg.display()
        );
        Ok(tab)
    }

    fn recover(&self, prefix: &Path, relink: &mut impl FnMut(&Path) -> Result<()>) -> Result<()> {
        let short = basename(&self.name);
        let linked = prefix.join("var/homebrew/linked").join(short);
        // Brew unlinks before building. Only restore the exact recorded HEAD
        // when opt still selects it and the linked record is entirely absent.
        if self.version.starts_with("HEAD-") && !exists(&linked)? {
            let opt = prefix.join("opt").join(short);
            let keg = opt.canonicalize()?;
            let formula = keg.join(".brew").join(format!("{short}.rb"));
            ensure!(
                opt.is_symlink()
                    && keg.parent() == Some(prefix.join("Cellar").join(short).as_path())
                    && version(&keg)? == self.version
                    && formula.is_file()
                    && formula.canonicalize()? == formula,
                "Cannot confirm previous HEAD keg for {}",
                self.name
            );
            self.verify_git_head(&keg, true)?;
            relink(&keg)?;
            self.verify(prefix, true)?;
            println!("Restored Homebrew links for {}", keg.display());
            return Ok(());
        }
        self.verify(prefix, true)
    }

    fn verify_git_head(&self, keg: &Path, restoring: bool) -> Result<()> {
        let tab = if restoring {
            Self::owned_receipt(&self.name, keg)?
        } else {
            read_tab(keg)?
        };
        // Non-Git HEADs can be verified normally, never automatically restored.
        if restoring
            || tab
                .pointer("/source/scm_revision")
                .and_then(|v| v.as_str())
                .is_some_and(|v| super::super::is_hex(v, 40))
        {
            git_revision(keg, &tab)?;
        }
        Ok(())
    }

    fn verify(&self, prefix: &Path, repair_missing: bool) -> Result<()> {
        let keg = linked_keg(prefix, basename(&self.name))?;
        let current = version(&keg)?;
        ensure!(
            current.starts_with("HEAD-") == self.version.starts_with("HEAD-"),
            "{} changed its installed HEAD/stable channel",
            self.name
        );
        if current.starts_with("HEAD-") {
            self.verify_git_head(&keg, false)?;
        }
        for path in &self.commands {
            let installed = keg.join(path);
            // An upstream release can retire or rename a command.
            let public = prefix.join(path);
            if current == self.version || exists(&installed)? {
                if repair_missing && !exists(&public)? && executable(&installed)? {
                    let parent = public.parent().expect("validated command path");
                    Self::owned_receipt(&self.name, &keg)?;
                    ensure!(
                        parent.canonicalize()? == parent && installed.canonicalize()?.starts_with(&keg),
                        "Cannot confirm Homebrew ownership to restore {}",
                        public.display()
                    );
                    // symlink(2) fails if another process has already placed anything here.
                    std::os::unix::fs::symlink(Path::new("..").join(installed.strip_prefix(prefix)?), &public)
                        .wrap_err_with(|| format!("Cannot restore {}", public.display()))?;
                    ensure!(
                        linked_keg(prefix, basename(&self.name))? == keg,
                        "{} switched kegs during link recovery",
                        self.name
                    );
                    println!("Restored {} from the verified {} keg", public.display(), self.name);
                }
                ensure!(
                    executable(&installed)?
                        && public.is_symlink()
                        && public.try_exists()?
                        && public.canonicalize()? == installed.canonicalize()?,
                    "{} no longer exposes {} from its active keg {}",
                    self.name,
                    public.display(),
                    keg.display()
                );
                // The link may have been created during this or an interrupted
                // recovery. Persist it before the activation record is removed.
                if repair_missing {
                    fs::File::open(public.parent().expect("validated command path"))?.sync_all()?;
                }
            } else if public.is_symlink() {
                let rack = keg.parent().expect("validated formula rack");
                ensure!(
                    public.try_exists()? && !public.canonicalize()?.starts_with(rack),
                    "Retired command {} still selects a missing or obsolete {} executable",
                    public.display(),
                    self.name
                );
            }
        }
        Ok(())
    }
}

fn git_revision<'a>(keg: &Path, tab: &'a serde_json::Value) -> Result<&'a str> {
    let short = super::head_revision(version(keg)?);
    tab.pointer("/source/scm_revision")
        .and_then(|v| v.as_str())
        .filter(|sha| super::super::is_hex(sha, 40) && short.is_some_and(|abbr| sha.starts_with(abbr)))
        .wrap_err_with(|| format!("HEAD keg and source revision disagree for {}", keg.display()))
}

pub(super) fn active_git_head(prefix: &Path, name: &str) -> Result<Option<(String, String)>> {
    let short = basename(name);
    // Keg-only and intentionally unlinked installations retain normal Brew checks.
    if !exists(&prefix.join("var/homebrew/linked").join(short))? {
        return Ok(None);
    }
    let keg = linked_keg(prefix, short)?;
    let tab = LinkedFormula::owned_receipt(name, &keg)?;
    let revision = git_revision(&keg, &tab)?;
    ensure!(
        linked_keg(prefix, short)? == keg,
        "Homebrew switched active kegs for {name}"
    );
    Ok(Some((version(&keg)?.to_owned(), revision.to_owned())))
}

fn read_tab(keg: &Path) -> Result<serde_json::Value> {
    let receipt = keg.join("INSTALL_RECEIPT.json");
    crate::strict_json::decode(&read_json_bytes(&receipt, false)?)
}

fn version(keg: &Path) -> Result<&str> {
    keg.file_name()
        .and_then(|v| v.to_str())
        .wrap_err("Missing Homebrew keg version")
}

fn executable(path: &Path) -> Result<bool> {
    match fs::metadata(path) {
        Ok(meta) => Ok(meta.is_file() && meta.permissions().mode() & 0o111 != 0),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e).wrap_err_with(|| format!("Cannot inspect {}", path.display())),
    }
}

fn linked_keg(prefix: &Path, short: &str) -> Result<PathBuf> {
    let opt = prefix.join("opt").join(short);
    let linked = prefix.join("var/homebrew/linked").join(short);
    let keg = opt
        .canonicalize()
        .wrap_err_with(|| format!("Cannot resolve {}", opt.display()))?;
    ensure!(
        opt.is_symlink()
            && keg.is_dir()
            && keg.parent() == Some(prefix.join("Cellar").join(short).as_path())
            && linked.is_symlink()
            && linked
                .canonicalize()
                .wrap_err_with(|| format!("Cannot resolve {}", linked.display()))?
                == keg,
        "{} and {} must select the same {} keg",
        opt.display(),
        linked.display(),
        short
    );
    ensure!(
        keg.join("INSTALL_RECEIPT.json")
            .symlink_metadata()
            .is_ok_and(|m| m.is_file()),
        "Missing Homebrew installation receipt in {}",
        keg.display()
    );
    Ok(keg)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    #[test]
    fn interrupted_head_relinks_only_the_recorded_complete_keg() -> Result<()> {
        let root = tempfile::tempdir()?;
        let prefix = root.path().canonicalize()?;
        let state = prefix.join("state");
        let old = prefix.join("Cellar/tool/HEAD-aaaaaaa_1");
        let linked = prefix.join("var/homebrew/linked/tool");
        let opt = prefix.join("opt/tool");
        for dir in [
            &state,
            &prefix.join("opt"),
            &prefix.join("var/homebrew/linked"),
            &old.join(".brew"),
        ] {
            fs::create_dir_all(dir)?;
        }
        fs::write(old.join(".brew/tool.rb"), "fixture")?;
        let receipt = old.join("INSTALL_RECEIPT.json");
        let tab = |sha: char| {
            serde_json::json!({"source":{"tap":"owner/tap","spec":"head","scm_revision":sha.to_string().repeat(40)}})
                .to_string()
        };
        fs::write(&receipt, tab('a'))?;
        symlink(&old, &opt)?;
        symlink(&old, &linked)?;
        prepare(&state, &prefix, &["owner/tap/tool"])?;
        fs::write(&receipt, tab('b'))?;
        assert!(
            finish(&state, &prefix, |_| unreachable!()).is_err(),
            "mismatched active HEAD"
        );
        fs::remove_file(&linked)?;
        assert!(finish(&state, &prefix, |_| unreachable!()).is_err());
        fs::write(&receipt, tab('a'))?;
        assert!(finish(&state, &prefix, |_| Ok(())).is_err(), "recheck after link");
        assert!(state.join(PENDING).exists());
        finish(&state, &prefix, |path| {
            assert_eq!(path, old);
            symlink(path, &linked)?;
            Ok(())
        })?;
        assert!(!state.join(PENDING).exists());
        Ok(())
    }

    #[test]
    fn activation_survives_interruption_and_respects_user_owned_and_retired_commands() -> Result<()> {
        let root = tempfile::tempdir()?;
        let prefix = root.path().canonicalize()?;
        let state = prefix.join("state");
        let old = prefix.join("Cellar/tool/HEAD-aaaaaaa");
        let new = prefix.join("Cellar/tool/HEAD-bbbbbbb");
        for parent in [
            &state,
            &prefix.join("opt"),
            &prefix.join("var/homebrew/linked"),
            &prefix.join("bin"),
            &old.join("bin"),
            &new.join("bin"),
        ] {
            fs::create_dir_all(parent)?;
        }
        for keg in [&old, &new] {
            fs::write(
                keg.join("INSTALL_RECEIPT.json"),
                r#"{"source":{"tap":"homebrew/core","spec":"head"}}"#,
            )?;
            fs::write(keg.join("bin/keep"), "command")?;
            fs::set_permissions(keg.join("bin/keep"), fs::Permissions::from_mode(0o755))?;
            fs::write(keg.join("bin/custom"), "vendor copy")?;
        }
        fs::write(old.join("bin/retired"), "command")?;
        fs::set_permissions(old.join("bin/retired"), fs::Permissions::from_mode(0o755))?;
        fs::write(prefix.join("bin/custom"), "my command")?;
        let opt = prefix.join("opt/tool");
        let linked = prefix.join("var/homebrew/linked/tool");
        symlink(&old, &opt)?;
        prepare(&state, &prefix, &["tool"])?;
        assert!(!state.join(PENDING).exists(), "intentionally unlinked");
        symlink(&old, &linked)?;
        symlink(opt.join("bin/keep"), prefix.join("bin/keep"))?;
        symlink(old.join("bin/retired"), prefix.join("bin/retired"))?;
        prepare(&state, &prefix, &["tool"])?;
        assert!(
            prepare(&state, &prefix, &["tool"]).is_err(),
            "never overwrite a pending record"
        );
        for link in [opt, linked] {
            fs::remove_file(&link)?;
            symlink(&new, link)?;
        }
        assert!(
            finish(&state, &prefix, |_| unreachable!())
                .unwrap_err()
                .to_string()
                .contains("bin/retired")
        );
        assert!(state.join(PENDING).exists());
        fs::remove_file(prefix.join("bin/retired"))?;
        fs::set_permissions(new.join("bin/keep"), fs::Permissions::from_mode(0o644))?;
        assert!(
            finish(&state, &prefix, |_| unreachable!())
                .unwrap_err()
                .to_string()
                .contains("bin/keep")
        );
        fs::set_permissions(new.join("bin/keep"), fs::Permissions::from_mode(0o755))?;
        fs::remove_file(prefix.join("bin/keep"))?;
        fs::write(
            new.join("INSTALL_RECEIPT.json"),
            r#"{"source":{"tap":"other/tools","spec":"head"}}"#,
        )?;
        assert!(finish(&state, &prefix, |_| unreachable!()).is_err());
        assert!(!exists(&prefix.join("bin/keep"))?);
        fs::write(
            new.join("INSTALL_RECEIPT.json"),
            r#"{"source":{"tap":"homebrew/core","spec":"head"}}"#,
        )?;
        finish(&state, &prefix, |_| unreachable!())?;
        assert_eq!(prefix.join("bin/keep").canonicalize()?, new.join("bin/keep"));
        finish(&state, &prefix, |_| unreachable!())?;
        assert!(!state.join(PENDING).exists());
        assert_eq!(fs::read_to_string(prefix.join("bin/custom"))?, "my command");
        Ok(())
    }

    #[test]
    #[ignore = "reads the explicitly selected local Homebrew linked kegs"]
    fn local_linked_formulae_round_trip_without_modifying_homebrew() -> Result<()> {
        let prefix =
            PathBuf::from(std::env::var_os("TOPGRADE_TEST_BREW_PREFIX").wrap_err("Set TOPGRADE_TEST_BREW_PREFIX")?)
                .canonicalize()?;
        let links = fs::read_dir(prefix.join("var/homebrew/linked"))?
            .map(|entry| {
                entry?
                    .file_name()
                    .into_string()
                    .map_err(|_| std::io::Error::other("non-UTF8 formula name"))
            })
            .collect::<std::io::Result<Vec<String>>>()?;
        ensure!(!links.is_empty(), "No linked formulae to verify");
        for name in &links {
            LinkedFormula::capture(&prefix, name)?
                .wrap_err("Expected a linked formula")?
                .verify(&prefix, false)?;
        }
        println!("Verified {} linked formulae", links.len());
        Ok(())
    }
}
