//! Verify the installed npm and bundled dependencies against one observed
//! set of metadata. Transport and reviewed file promotion are caller policy.
use color_eyre::eyre::{Context, ContextCompat, Result, ensure};
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::Path,
};

pub(crate) const NAMES: [&str; 2] = ["undici", "ip-address"];
#[derive(PartialEq, Eq)]
struct Snapshot {
    versions: [String; 3],
    digests: [[u8; 32]; 3],
}

pub(crate) const LIMIT: u64 = 1024 * 1024;
pub(crate) const ENDPOINT: &str = "https://registry.npmjs.org/-/npm/v1/security/advisories/bulk";

pub(crate) fn strict<T: serde::de::DeserializeOwned>(input: &[u8]) -> Result<T> {
    crate::strict_json::decode(input).wrap_err("Unexpected npm JSON schema")
}

#[derive(Deserialize)]
struct Metadata {
    name: String,
    version: String,
}

fn snapshot(root: &Path, read: &impl Fn(&Path, u64) -> Result<Vec<u8>>) -> Result<Snapshot> {
    let mut digests = [[0; 32]; 3];
    let mut result: [String; 3] = std::array::from_fn(|_| String::new());
    for (index, name) in ["npm", NAMES[0], NAMES[1]].into_iter().enumerate() {
        let path = if index == 0 {
            root.to_path_buf()
        } else {
            root.join("node_modules").join(name)
        };
        let data = read(&path.join("package.json"), LIMIT)?;
        digests[index] = Sha256::digest(&data).into();
        let metadata: Metadata = strict(&data)?;
        ensure!(
            metadata.name == name
                && semver::Version::parse(&metadata.version).is_ok()
                && nodejs_semver::Version::parse(&metadata.version).is_ok(),
            "Invalid installed package identity: {name}"
        );
        result[index] = metadata.version;
    }
    Ok(Snapshot {
        versions: result,
        digests,
    })
}

#[derive(Deserialize)]
struct Advisory {
    id: u64,
    url: String,
    title: String,
    severity: String,
    vulnerable_versions: String,
}

fn check(input: &[u8], versions: &[String; 3]) -> Result<bool> {
    let report: BTreeMap<String, Vec<Advisory>> = strict(input)?;
    let empty = report.is_empty();
    let mut ids = BTreeSet::new();
    let mut matches = Vec::new();
    for (name, records) in report {
        let index = NAMES
            .iter()
            .position(|package| *package == name)
            .context("Unexpected advisory package")?;
        let version = &versions[index + 1];
        let parsed = nodejs_semver::Version::parse(version).wrap_err("Invalid installed package version")?;
        for record in records {
            let official = record
                .url
                .strip_prefix("https://github.com/advisories/GHSA-")
                .is_some_and(|id| {
                    !id.is_empty()
                        && id
                            .bytes()
                            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == b'-')
                });
            ensure!(
                record.id > 0
                    && ids.insert(record.id)
                    && official
                    && !record.title.trim().is_empty()
                    && matches!(record.severity.as_str(), "low" | "moderate" | "high" | "critical")
                    && !record.vulnerable_versions.trim().is_empty()
                    && record.vulnerable_versions.len() <= 1024,
                "Invalid advisory registry fields"
            );
            let range =
                nodejs_semver::Range::parse(&record.vulnerable_versions).wrap_err("Invalid npm advisory range")?;
            if range.satisfies(&parsed) {
                matches.push(format!("{name} {version} {}", record.url));
            }
        }
    }
    ensure!(
        matches.is_empty(),
        "Known vulnerable dependencies in the installed npm tree: {}",
        matches.join(", ")
    );
    Ok(empty)
}

pub(crate) fn payload(versions: &[String; 3]) -> Value {
    json!({(NAMES[0]):[&versions[1]], (NAMES[1]):[&versions[2]]})
}

pub(crate) fn audit(
    root: &Path,
    read: impl Fn(&Path, u64) -> Result<Vec<u8>>,
    query: impl FnOnce(&[String; 3], &Value) -> Result<Vec<u8>>,
) -> Result<([String; 3], bool)> {
    ensure!(root.is_absolute(), "Expected an absolute npm root");
    let before = snapshot(root, &read)?;
    crate::ctrlc::check()?;
    let response = query(&before.versions, &payload(&before.versions))?;
    crate::ctrlc::check()?;
    ensure!(response.len() as u64 <= LIMIT, "Advisory response exceeds size limit");
    let empty = check(&response, &before.versions)?;
    ensure!(
        snapshot(root, &read)? == before,
        "npm package metadata changed during audit"
    );
    Ok((before.versions, empty))
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) fn run(ctx: &crate::execution_context::ExecutionContext) -> Result<Value> {
    use super::{https, profile::output};
    use crate::{
        input::{is_link, read_regular},
        utils::require,
    };

    let npm = require("npm")?;
    let root = || -> Result<std::path::PathBuf> {
        let prefix = output(ctx.execute(&npm).args(["root", "--global"]))?;
        Ok(Path::new(&prefix).join("npm"))
    };
    let base = root()?;
    let runtime = || output(ctx.execute(&npm).arg("--version"));
    let read = |file: &Path, limit| -> Result<Vec<u8>> {
        let mut directory = file.parent().context("Missing npm package directory")?;
        while directory.starts_with(&base) {
            let meta = directory.symlink_metadata()?;
            ensure!(meta.is_dir() && !is_link(&meta), "Redirected npm package directory");
            if directory == base {
                break;
            }
            directory = directory.parent().context("Missing npm parent")?;
        }
        Ok(read_regular(file, limit)?)
    };
    let (versions, empty) = audit(&base, read, |versions, payload| {
        ensure!(runtime()? == versions[0], "npm runtime and prefix differ");
        crate::ctrlc::check()?;
        let web = https::client(std::time::Duration::from_secs(40), &[])?;
        https::bytes(web.post(ENDPOINT).json(payload).send(), LIMIT)
    })?;
    let version = &versions[0];
    ensure!(
        empty,
        "npm {version} bundled dependencies returned advisory entries. Update npm and repeat the audit"
    );
    ensure!(
        root()? == base && runtime()? == *version,
        "npm runtime or prefix changed during audit"
    );
    Ok(
        json!({"summary":format!("npm {version}: no registry advisories returned for undici or ip-address"),"checked":payload(&versions)}),
    )
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn refuses_a_changed_snapshot_even_when_the_version_string_stays_equal() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let changed = std::cell::Cell::new(false);
        let read = |file: &Path, _| {
            let name = if file.parent() == Some(root) {
                "npm"
            } else {
                file.parent().unwrap().file_name().unwrap().to_str().unwrap()
            };
            Ok(json!({"name":name,"version":"1.2.3","changed":changed.get()})
                .to_string()
                .into_bytes())
        };
        let (_, empty) = audit(root, read, |_, body| {
            assert_eq!(body, &json!({"undici":["1.2.3"],"ip-address":["1.2.3"]}));
            Ok(b"{}".to_vec())
        })?;
        assert!(empty);
        let (_, empty) = audit(root, read, |_, _| Ok(br#"{"undici":[]}"#.to_vec()))?;
        assert!(!empty);
        assert!(
            audit(root, read, |_, _| {
                changed.set(true);
                Ok(b"{}".to_vec())
            })
            .is_err()
        );
        assert!(
            audit(
                root,
                |_, _| Ok(br#"{"name":"npm","version":"1.0.0"}"#.to_vec()),
                |_, _| unreachable!()
            )
            .is_err()
        );
        Ok(())
    }
    #[test]
    fn rejects_matching_npm_ranges_and_ambiguous_or_malformed_registry_results() -> Result<()> {
        let versions = ["12.2.1".into(), "6.29.0".into(), "10.7.5".into()];
        let record = |range: &str| {
            serde_json::json!({
                "undici": [{"id":123,"url":"https://github.com/advisories/GHSA-abcd-1234-efgh",
                    "title":"test","severity":"high","vulnerable_versions":range}]
            })
            .to_string()
        };
        check(record("<6.28.0 || 6.30.x").as_bytes(), &versions)?;
        assert!(check(record("6.28.0 - 6.29.0").as_bytes(), &versions).is_err());
        assert!(check(record("nonsense").as_bytes(), &versions).is_err());
        assert!(check(br#"{"undici":[],"undici":[]}"#, &versions).is_err());
        assert!(check(br#"{"other":[]}"#, &versions).is_err());
        Ok(())
    }
}
