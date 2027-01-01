use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

use color_eyre::eyre::{Context, Result, bail, ensure};
use serde::Deserialize;

use crate::command::CommandExt;
use crate::execution_context::ExecutionContext;

#[derive(Deserialize)]
struct Installs {
    installs: BTreeMap<String, Install>,
}

#[derive(Deserialize)]
struct Install {
    bins: Vec<String>,
    features: Vec<String>,
    all_features: bool,
    no_default_features: bool,
    profile: String,
    target: Option<String>,
}

fn missing_libgit2(links: &str, exists: impl Fn(&Path) -> bool) -> Option<PathBuf> {
    links.lines().skip(1).find_map(|line| {
        let path = Path::new(line.trim().split(" (").next()?);
        let name = path.file_name()?.to_str()?;
        (path.is_absolute() && name.starts_with("libgit2.") && name.ends_with(".dylib") && !exists(path))
            .then(|| path.to_owned())
    })
}

fn install_options(metadata: &str) -> Result<(String, Install)> {
    let installs: Installs = serde_json::from_str(metadata).wrap_err("Read Cargo installation metadata")?;
    let mut matches = installs.installs.into_iter().filter_map(|(key, install)| {
        let version = key
            .strip_prefix("cargo-update ")?
            .strip_suffix(" (registry+https://github.com/rust-lang/crates.io-index)")?;
        Some((version.to_owned(), install))
    });
    let Some((version, install)) = matches.next() else {
        bail!("Cannot safely rebuild cargo-update from its recorded source");
    };
    ensure!(matches.next().is_none(), "Ambiguous cargo-update installation");
    semver::Version::parse(&version).wrap_err("Invalid cargo-update version")?;
    ensure!(
        install.bins.iter().any(|bin| bin == "cargo-install-update")
            && install
                .bins
                .iter()
                .all(|bin| matches!(bin.as_str(), "cargo-install-update" | "cargo-install-update-config"))
            && install.features.is_empty()
            && !install.all_features
            && !install.no_default_features
            && install.profile == "release"
            && install.target.as_ref().is_none_or(|target| {
                !target.starts_with('-')
                    && target
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || b"-_.".contains(&ch))
            }),
        "Custom cargo-update installation requires a manual rebuild"
    );
    Ok((version, install))
}

pub(super) fn repair(ctx: &ExecutionContext, cargo: &Path, cargo_dir: &Path, binary: &Path) -> Result<()> {
    let inspect = || -> Result<std::process::Output> {
        Ok(ctx
            .execute("/usr/bin/otool")
            .always()
            .arg("-L")
            .arg(binary)
            .output()?
            .unwrap_wet())
    };
    let links = inspect().wrap_err("Inspect Cargo updater linkage")?;
    if !links.status.success() {
        // A wrapper script has no Mach-O load commands.
        return Ok(());
    }
    let Some(missing) = missing_libgit2(&String::from_utf8_lossy(&links.stdout), Path::exists) else {
        return Ok(());
    };
    let expected = cargo_dir.join("bin/cargo-install-update");
    ensure!(
        !fs::symlink_metadata(&expected)?.file_type().is_symlink()
            && binary.canonicalize()? == expected.canonicalize()?,
        "Cargo updater links to missing {} and is outside the Cargo installation",
        missing.display()
    );
    let metadata = fs::read_to_string(cargo_dir.join(".crates2.json")).wrap_err("Read Cargo installation metadata")?;
    let (version, install) = install_options(&metadata)?;
    println!(
        "Rebuilding cargo-update {version} because {} is missing",
        missing.display()
    );
    let mut command = ctx.execute(cargo);
    command
        .args(["install", "cargo-update", "--force", "--locked", "--version"])
        .arg(format!("={version}"))
        .arg("--root")
        .arg(cargo_dir)
        .env("LIBGIT2_NO_PKG_CONFIG", "1");
    if let Some(target) = install.target {
        command.arg("--target").arg(target);
    }
    for bin in install.bins {
        command.arg("--bin").arg(bin);
    }
    command.status_checked()?;
    if !ctx.run_type().dry() {
        let links = inspect().wrap_err("Verify Cargo updater linkage")?;
        ensure!(
            links.status.success() && missing_libgit2(&String::from_utf8_lossy(&links.stdout), Path::exists).is_none(),
            "Rebuilt Cargo updater still has missing libgit2 linkage"
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detects_only_missing_absolute_libgit2_links() {
        let links = "binary:\n\t/opt/home brew/libgit2.1.9.dylib (compatibility version 1.9.0)\n\t/usr/lib/libz.dylib (version 1)\n";
        assert_eq!(
            missing_libgit2(links, |_| false),
            Some(PathBuf::from("/opt/home brew/libgit2.1.9.dylib"))
        );
        assert_eq!(missing_libgit2(links, |_| true), None);
        assert_eq!(
            missing_libgit2("binary:\n\t@rpath/libgit2.dylib (version 1)", |_| false),
            None
        );
    }

    #[test]
    fn rebuild_only_known_default_registry_installations() {
        let metadata = r#"{"installs":{"cargo-update 22.1.8 (registry+https://github.com/rust-lang/crates.io-index)":{"bins":["cargo-install-update"],"features":[],"all_features":false,"no_default_features":false,"profile":"release","target":"aarch64-apple-darwin"}}}"#;
        assert_eq!(install_options(metadata).unwrap().0, "22.1.8");
        assert!(
            install_options(&metadata.replace(
                "registry+https://github.com/rust-lang/crates.io-index",
                "git+https://example.com"
            ))
            .is_err()
        );
        assert!(install_options(&metadata.replace("\"all_features\":false", "\"all_features\":true")).is_err());
    }
}
