//! Select one native, official CPython preview from uv's embedded catalog.
//! Selection never installs an interpreter or writes a launcher registration.
use super::profile::output;
use crate::{
    execution_context::RunType,
    executor::{Executor, ExecutorOutput},
};
use color_eyre::eyre::{ContextCompat, Result, bail, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{path::Path, sync::LazyLock, time::Duration};
use studio_core::input::SelectedFile;

type Rank = (u32, u32, u8, u32);
fn rank(version: &str) -> Option<Rank> {
    static PYTHON: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"^3\.(0|[1-9][0-9]*)\.(0|[1-9][0-9]*)(?:(a|b|rc)([1-9][0-9]*))?$").unwrap());
    let c = PYTHON.captures(version)?;
    let phase = match c.get(3).map(|m| m.as_str()) {
        Some("a") => 0,
        Some("b") => 1,
        Some("rc") => 2,
        None => 3,
        _ => return None,
    };
    Some((
        c[1].parse().ok()?,
        c[2].parse().ok()?,
        phase,
        c.get(4).map_or("0", |m| m.as_str()).parse().ok()?,
    ))
}

#[derive(Clone, Copy)]
struct Platform {
    os: &'static str,
    arch: &'static str,
    libc: &'static str,
}
impl Platform {
    fn host() -> Result<Self> {
        let os = std::env::consts::OS;
        let arch = std::env::consts::ARCH;
        ensure!(
            matches!(arch, "x86_64" | "aarch64") || (os == "windows" && arch == "x86"),
            "Unsupported Python preview architecture: {arch}"
        );
        let libc = match os {
            "macos" | "windows" => "none",
            "linux" if cfg!(target_env = "gnu") => "gnu",
            "linux" if cfg!(target_env = "musl") => "musl",
            _ => bail!("Unsupported Python preview platform: {os}"),
        };
        Ok(Self { os, arch, libc })
    }

    fn distribution(self) -> String {
        let arch = if self.arch == "x86" { "i686" } else { self.arch };
        match self.os {
            "windows" => format!("{arch}-pc-windows-msvc"),
            "macos" => format!("{arch}-apple-darwin"),
            _ => format!("{arch}-unknown-linux-{}", self.libc),
        }
    }
}

fn official(url: &str, version: &str, host: Platform) -> bool {
    let Some((date, name)) = [
        "https://github.com/astral-sh/python-build-standalone/releases/download/",
        "https://releases.astral.sh/github/python-build-standalone/releases/download/",
    ]
    .into_iter()
    .find_map(|prefix| url.strip_prefix(prefix))
    .and_then(|path| path.split_once('/')) else {
        return false;
    };
    if date.len() != 8
        || !date.bytes().all(|b| b.is_ascii_digit())
        || chrono::NaiveDate::parse_from_str(date, "%Y%m%d").is_err()
    {
        return false;
    }
    let name = name.replace("%2B", "+").replace("%2b", "+");
    let triple = host.distribution();
    ["install_only", "install_only_stripped"]
        .iter()
        .any(|kind| name == format!("cpython-{version}+{date}-{triple}-{kind}.tar.gz"))
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Target {
    pub(crate) manager: String,
    pub(crate) version: String,
    pub(crate) key: String,
    pub(crate) source: String,
}

fn select(data: &[u8], host: Platform, manager: String) -> Result<Target> {
    let list = crate::strict_json::parse(data)?;
    let mut best = crate::revision::Latest::default();
    let mut seen = std::collections::HashSet::new();
    for item in list.as_array().context("Invalid uv download catalog")? {
        ensure!(item.is_object(), "Invalid uv download entry");
        if item["implementation"] != "cpython"
            || item["os"] != host.os
            || item["arch"] != host.arch
            || item["libc"] != host.libc
            || item["variant"] != "default"
        {
            continue;
        }
        let version = item["version"].as_str().context("Missing CPython version")?;
        let candidate = rank(version).context("Invalid CPython catalog version")?;
        if candidate.2 == 3 {
            continue;
        }
        ensure!(seen.insert(candidate), "Ambiguous CPython preview in uv catalog");
        // Fail duplicates anywhere in the catalog, including older ranks.
        best.consider(candidate, (version, item), |_, _| false);
    }
    let ((minor, patch, _, _), (version, item)) =
        best.finish()?.context("No compatible CPython preview in uv catalog")?;
    let key = format!("cpython-{version}-{}-{}-{}", host.os, host.arch, host.libc);
    let parts = &item["version_parts"];
    ensure!(
        item["key"] == key
            && parts["major"] == 3
            && parts["minor"] == minor
            && parts["patch"] == patch
            && item.get("path") == Some(&Value::Null)
            && item.get("symlink") == Some(&Value::Null),
        "Inconsistent CPython download identity"
    );
    let url = item["url"].as_str().context("Missing CPython distribution URL")?;
    ensure!(official(url, version, host), "Unrecognized Python distribution source");
    Ok(Target {
        manager,
        version: version.into(),
        source: url.into(),
        key,
    })
}

pub(crate) fn command(mode: RunType, uv: &SelectedFile) -> Executor {
    let mut cmd = mode.execute(uv.path());
    for key in [
        "UV_CONFIG_FILE",
        "UV_WORKING_DIR",
        "UV_PROJECT",
        "UV_PYTHON_DOWNLOADS_JSON_URL",
        "UV_PYTHON_INSTALL_MIRROR",
        "UV_INSECURE_HOST",
    ] {
        cmd.env_remove(key);
    }
    cmd.env("UV_NO_CONFIG", "1");
    cmd
}

pub(crate) fn catalog(mode: RunType, uv: &SelectedFile, selected: &Path) -> Result<Target> {
    crate::ctrlc::check()?;
    uv.check(selected)?;
    let manager = output(command(mode, uv).arg("--version"))?;
    let mut fields = manager.split_whitespace();
    ensure!(
        manager.len() <= 256
            && !manager.chars().any(char::is_control)
            && !studio_core::diagnostics::sensitive(&manager)
            && fields.next() == Some("uv")
            && fields.next().is_some_and(|v| semver::Version::parse(v).is_ok()),
        "Invalid uv version"
    );
    uv.check(selected)?;
    let ExecutorOutput::Wet(result) = command(mode, uv)
        .args([
            "python",
            "list",
            "--only-downloads",
            "--all-versions",
            "--show-urls",
            "--output-format",
            "json",
            "--no-config",
            "--offline",
        ])
        .limited_output(Duration::from_secs(60), 4 * 1024 * 1024, None)?
    else {
        bail!("A dry run cannot select a Python download")
    };
    uv.check(selected)?;
    crate::ctrlc::check()?;
    ensure!(
        result.status.success() && result.stderr.is_empty(),
        "Could not read a clean offline Python catalog ({})",
        result.status
    );
    select(&result.stdout, Platform::host()?, manager)
}

#[cfg(any(windows, test))]
pub(crate) fn ahead(installed: &str, version: &str) -> Result<bool> {
    Ok(rank(installed).context("Invalid installed CPython version")?
        > rank(version).context("Invalid CPython preview")?)
}

// The catalog is re-read only to confirm the original target. A newer
// release, changed build, or changed installation requires a fresh review.
#[cfg(any(windows, test))]
impl Target {
    pub(crate) fn install_if_unchanged(
        &self,
        refresh: impl FnOnce() -> Result<Target>,
        same_installation: impl FnOnce() -> Result<bool>,
        install: impl FnOnce(&str) -> Result<()>,
    ) -> Result<()> {
        crate::ctrlc::check()?;
        ensure!(&refresh()? == self, "Python catalog changed before installation");
        crate::ctrlc::check()?;
        ensure!(same_installation()?, "Python changed before installation");
        crate::ctrlc::check()?;
        install(&self.version)
    }
}

pub(super) fn plan(mode: RunType) -> Result<Value> {
    let path = super::profile::program("uv")?;
    let uv = SelectedFile::program(&path)?;
    let target = catalog(mode, &uv, &path)?;
    Ok(
        json!({"summary":format!("Selected {} from the offline uv catalog (no installation)",target.key),
        "status":"CatalogOnly","selected_version":target.version,"manager":target.manager,"source":target.source,"key":target.key}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    const WIN: Platform = Platform {
        os: "windows",
        arch: "x86_64",
        libc: "none",
    };
    fn row(v: &str, p: Platform) -> Value {
        let (minor, patch, _, _) = rank(v).unwrap();
        json!({"version":v,"implementation":"cpython","os":p.os,"arch":p.arch,"libc":p.libc,"variant":"default",
            "path":null,"symlink":null,"version_parts":{"major":3,"minor":minor,"patch":patch},
            "key":format!("cpython-{v}-{}-{}-{}",p.os,p.arch,p.libc),
            "url":format!("https://releases.astral.sh/github/python-build-standalone/releases/download/20261211/cpython-{v}%2B20261211-{}-install_only_stripped.tar.gz",p.distribution())})
    }
    fn choose(rows: &[Value], host: Platform) -> Result<Target> {
        select(&serde_json::to_vec(rows)?, host, "uv 0.14.0".into())
    }

    #[test]
    fn older_catalog_must_not_downgrade_a_newer_preview() -> Result<()> {
        assert!(ahead("3.16.0a3", "3.16.0a2")?);
        assert!(ahead("3.16.0b1", "3.16.0a10")?);
        assert!(!ahead("3.16.0rc1", "3.17.0a1")?);
        assert!(ahead("3.16.0", "3.16.0rc4")?);
        assert!(ahead("3.17.1", "3.16.2rc1")?);
        assert!(!ahead("3.15.9", "3.16.0a1")?);
        assert!(ahead("3.16.0rc01", "3.16.0a1").is_err());
        Ok(())
    }

    #[test]
    fn selection_orders_prereleases_and_rejects_untrusted_owner() -> Result<()> {
        let mut rows = ["3.16.0a10", "3.16.0b2", "3.16.0b10", "3.15.0rc3", "3.16.0"].map(|v| row(v, WIN));
        assert_eq!(choose(&rows, WIN)?.version, "3.16.0b10");
        rows[2]["url"] = json!("https://github.com/other/python-build-standalone/releases/download/build/x");
        assert!(choose(&rows, WIN).is_err());
        Ok(())
    }

    #[test]
    fn variant_architecture_and_libc_are_part_of_the_target() -> Result<()> {
        let platforms = [
            WIN,
            Platform {
                os: "macos",
                arch: "aarch64",
                libc: "none",
            },
            Platform {
                os: "linux",
                arch: "x86_64",
                libc: "gnu",
            },
            Platform {
                os: "linux",
                arch: "x86_64",
                libc: "musl",
            },
        ];
        let mut rows = platforms.map(|p| row("3.16.0a2", p)).to_vec();
        for p in platforms {
            let mut test = row("3.17.0b2", p);
            test["variant"] = json!("freethreaded");
            rows.push(test);
            let selected = choose(&rows, p)?;
            assert_eq!(selected.version, "3.16.0a2");
            assert!(selected.source.contains(&p.distribution()));
            let mut wrong = rows.clone();
            wrong.push(row("3.16.0a2", p));
            assert!(choose(&wrong, p).is_err());
        }
        Ok(())
    }

    #[test]
    fn install_only_the_selected_build_once_if_catalog_and_local_state_still_match() -> Result<()> {
        let original = || choose(&[row("3.16.0a2", WIN)], WIN);
        let target = original()?;
        let mut rebuilt = original()?;
        rebuilt.source = rebuilt.source.replace("20261211", "20261215");
        for other in [choose(&[row("3.16.0a3", WIN)], WIN)?, rebuilt] {
            assert!(
                target
                    .install_if_unchanged(
                        || Ok(other),
                        || panic!("changed catalog"),
                        |_| panic!("unexpected install")
                    )
                    .is_err()
            );
        }
        assert!(
            target
                .install_if_unchanged(original, || Ok(false), |_| panic!("local drift"))
                .is_err()
        );
        let mut calls = vec![];
        let result = target.install_if_unchanged(
            original,
            || Ok(true),
            |version| {
                calls.push(version.to_owned());
                bail!("installer failed")
            },
        );
        assert!(result.is_err());
        assert_eq!(calls, ["3.16.0a2"]);
        Ok(())
    }

    #[test]
    fn version_build_and_source_must_describe_the_same_download() {
        let input = row("3.16.0a2", WIN);
        let url = input["url"].as_str().unwrap();
        for bad in [
            url.replace("20261211", "20260230"),
            url.replace("%2B20261211", "%2B20261212"),
            url.replace("windows-msvc", "linux-gnu"),
            url.replace("3.16.0a2", "3.16.0a3"),
            url.replace("download/", "download/../"),
            format!("{url}#tag"),
            format!("{url}?from=somewhere"),
        ] {
            let mut item = input.clone();
            item["url"] = json!(bad);
            assert!(choose(&[item], WIN).is_err());
        }
        for field in ["key", "version_parts", "path", "symlink"] {
            let mut item = input.clone();
            item[field] = json!("unrelated");
            assert!(choose(&[item], WIN).is_err());
        }
        let mut valid = input.clone();
        valid["url"] = json!(
            url.replace("releases.astral.sh/github/", "github.com/astral-sh/")
                .replace("%2B", "+")
        );
        assert!(choose(&[valid], WIN).is_ok());
    }
}
