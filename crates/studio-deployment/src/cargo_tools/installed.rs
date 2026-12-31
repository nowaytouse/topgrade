//! Compare the selected source with both of Cargo's records. The short ID
//! from "install --list" is only a consistency check, never an install target.
use super::{
    BTreeMap, BTreeSet, Context, Deserialize, Path, Result, ensure, repository, valid_version,
};
use crate::backup::Package;
use studio_core::input::{open_program, portable_component};
use studio_core::revision::Revision;

pub(super) struct Installed {
    pub package: Package,
    pub revision: Option<String>,
    bins: BTreeSet<String>,
}

fn pinned_source(name: &str, s: &str) -> Result<String> {
    let repo = repository(name)?;
    let source = s
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .and_then(|s| s.strip_prefix(repo))
        .and_then(|s| s.strip_prefix("?rev="))
        .context("Expected the reviewed Cargo Git source")?;
    let (full, display) = source
        .split_once('#')
        .context("Missing displayed Cargo Git identifier")?;
    Revision::full(full)?;
    // Cargo displays 8 characters even when the URL includes the full revision.
    ensure!(
        display.len() == 8 && full.starts_with(display),
        "Inconsistent Cargo Git revision"
    );
    Ok(full.to_owned())
}

pub(super) fn parse(text: &str) -> Result<BTreeMap<String, Installed>> {
    ensure!(
        text.len() <= 1024 * 1024 && !text.contains('\u{fffd}'),
        "Incomplete or invalid Cargo inventory"
    );
    let mut packages = BTreeMap::new();
    let mut current: Option<&mut Installed> = None;
    let mut executables = BTreeSet::new();
    for line in text.lines().filter(|line| !line.trim().is_empty()) {
        if line.starts_with(char::is_whitespace) {
            let package = current
                .as_deref_mut()
                .context("Executable appears before a Cargo header")?;
            let name = line.trim();
            ensure!(
                name.len() <= 255
                    && portable_component(name)
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
                "Invalid Cargo executable name"
            );
            let key = if cfg!(windows) {
                name.to_ascii_lowercase()
            } else {
                name.to_owned()
            };
            ensure!(executables.insert(key), "Duplicate Cargo executable");
            package.bins.insert(name.to_owned());
            continue;
        }
        let mut fields = line
            .strip_suffix(':')
            .context("Missing Cargo package marker")?
            .split_whitespace();
        let name = fields.next().context("Missing Cargo package name")?;
        let version = fields
            .next()
            .and_then(|s| s.strip_prefix('v'))
            .context("Missing Cargo package version")?;
        let revision = fields.next().map(|s| pinned_source(name, s)).transpose()?;
        ensure!(
            fields.next().is_none()
                && crate::backup::valid_name("cargo", name)
                && valid_version(version),
            "Invalid Cargo package header"
        );
        ensure!(
            packages.len() < crate::backup::MAX_PACKAGES,
            "Cargo package count limit exceeded"
        );
        let std::collections::btree_map::Entry::Vacant(entry) = packages.entry(name.to_owned())
        else {
            anyhow::bail!("Duplicate Cargo package identity")
        };
        current = Some(entry.insert(Installed {
            package: Package {
                name: name.to_owned(),
                version: version.to_owned(),
            },
            revision,
            bins: BTreeSet::new(),
        }));
    }
    ensure!(
        packages.values().all(|item| !item.bins.is_empty()),
        "Incomplete Cargo executable list"
    );
    Ok(packages)
}

pub(super) fn packages(installed: BTreeMap<String, Installed>) -> Vec<Package> {
    installed.into_values().map(|item| item.package).collect()
}

#[derive(Deserialize)]
struct Receipt {
    installs: BTreeMap<String, Record>,
}
#[derive(Deserialize)]
struct Record {
    bins: Vec<String>,
    target: String,
    profile: String,
    features: Vec<String>,
    all_features: bool,
    no_default_features: bool,
}

pub(super) fn check_root(root: &Path) -> Result<()> {
    ensure!(root.is_absolute(), "Cargo install root must be absolute");
    for directory in [root, &root.join("bin")] {
        studio_core::input::check_directory(directory)
            .context("Cargo requires a regular install directory")?;
    }
    Ok(())
}

impl Installed {
    pub(super) fn verify(&self, root: &Path) -> Result<()> {
        check_root(root)?;
        let receipt: Receipt =
            studio_core::json::read(&root.join(".crates2.json"), studio_core::MAX_INPUT_BYTES)
                .map_err(|_| {
                    anyhow::anyhow!("Cargo installation receipt unavailable or invalid")
                })?;
        let Package { name, version } = &self.package;
        let mut matches = receipt
            .installs
            .iter()
            .filter(|(key, _)| key.split_whitespace().next() == Some(name.as_str()));
        let (key, record) = matches
            .next()
            .context("Missing Cargo installation receipt")?;
        ensure!(
            matches.next().is_none(),
            "Ambiguous Cargo installation receipts"
        );
        let source = key
            .strip_prefix(&format!("{name} {version} ("))
            .and_then(|s| s.strip_suffix(')'))
            .context("Cargo receipt version mismatch")?;
        if let Some(revision) = &self.revision {
            let repository = repository(name)?;
            ensure!(
                source == format!("git+{repository}?rev={revision}#{revision}"),
                "Cargo receipt does not match the pinned source"
            );
        } else {
            ensure!(
                matches!(
                    source,
                    "registry+https://github.com/rust-lang/crates.io-index"
                        | "sparse+https://index.crates.io/"
                ),
                "Unverified Cargo registry source"
            );
        }
        ensure!(
            crate::toolchains::hosts().contains(&record.target.as_str())
                && record.profile == "release"
                && record.features.is_empty()
                && !record.all_features
                && !record.no_default_features,
            "Cargo receipt does not match the reviewed platform or build options"
        );
        ensure!(
            record.bins.len() == self.bins.len()
                && record
                    .bins
                    .iter()
                    .collect::<BTreeSet<_>>()
                    .into_iter()
                    .eq(self.bins.iter()),
            "Cargo executable records disagree"
        );
        let expected = match name.as_str() {
            "ripgrep" => "rg",
            "fd-find" => "fd",
            "git-delta" => "delta",
            other => other,
        };
        ensure!(
            self.bins
                .contains(&format!("{expected}{}", std::env::consts::EXE_SUFFIX)),
            "Expected Cargo tool was not installed"
        );
        for file in &self.bins {
            let binary = open_program(&root.join("bin").join(file))?;
            ensure!(binary.metadata()?.len() > 0, "Empty Cargo tool");
        }
        Ok(())
    }
}
