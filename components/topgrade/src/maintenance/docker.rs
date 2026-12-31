//! Dockerfile planning shared by scratch review and the supervised rolling task.
use color_eyre::eyre::{Context, Result, ensure};
use regex::Regex;
use sha2::{Digest, Sha256};
use std::{sync::LazyLock, time::Duration};
fn image_ref(value: &str) -> Result<(String, &str)> {
    let base = match value.split_once('@') {
        Some((base, digest)) => {
            ensure!(valid_digest(digest), "Invalid Docker image digest");
            base
        }
        None => value,
    };
    let (repo, tag) = match base.rsplit_once(':') {
        Some((repo, tag)) if !tag.contains('/') => (repo, tag),
        _ => (base, "latest"),
    };
    ensure!(
        !repo.is_empty()
            && repo.len() <= 255
            && repo.as_bytes()[0].is_ascii_alphanumeric()
            && repo
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b':' | b'/' | b'_' | b'-'))
            && repo.rsplit('/').next().is_some_and(|leaf| !leaf.contains(':'))
            && repo.split('/').all(|part| !matches!(part, "" | "." | ".."))
            && !tag.is_empty()
            && (tag.as_bytes()[0].is_ascii_alphanumeric() || tag.starts_with('_'))
            && tag.len() <= 128
            && tag
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'.' | b'_' | b'-')),
        "Unsupported Docker image reference"
    );
    let qualified = if let Some((first, _)) = repo.split_once('/') {
        if first.contains(['.', ':']) || first == "localhost" {
            repo.into()
        } else {
            format!("docker.io/{repo}")
        }
    } else {
        format!("docker.io/library/{repo}")
    };
    Ok((qualified, tag))
}

pub(crate) fn channel(value: &str) -> Result<Option<(String, &str)>> {
    let (repo, tag) = image_ref(value)?;
    // Digest-only inputs have no channel to refresh. Do not assume latest.
    if value
        .split_once('@')
        .is_some_and(|(prefix, _)| !prefix.rsplit('/').next().unwrap_or_default().contains(':'))
    {
        return Ok(None);
    }
    Ok(Some((repo, tag)))
}

fn numeric_tag(tag: &str) -> Option<(&str, Vec<u32>, &str)> {
    static TAG: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"^(v?)([0-9]+(?:\.[0-9]+)*)(.*)$").unwrap());
    let captures = TAG.captures(tag)?;
    let parts = crate::revision::version_numbers(captures.get(2)?.as_str()).ok()?;
    Some((captures.get(1)?.as_str(), parts, captures.get(3)?.as_str()))
}

fn pick_tag<'a>(current: &'a str, tags: impl Iterator<Item = &'a str>) -> Result<&'a str> {
    let Some((prefix, version, flavor)) = numeric_tag(current) else {
        return Ok(current);
    };
    let mut latest = crate::revision::Latest::default();
    for tag in tags {
        if tag.len() > 128 || !tag.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c)) {
            continue;
        }
        if let Some((pfx, ver, suffix)) = numeric_tag(tag)
            && pfx == prefix
            && suffix == flavor
            && ver > version
        {
            latest.consider(ver, tag, PartialEq::eq);
        }
    }
    Ok(latest
        .finish()
        .wrap_err("Ambiguous registry version tags")?
        .map_or(current, |(_, tag)| tag))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum RegistryFailure {
    Missing,
    Unpublished,
    Retryable,
    Other,
}

pub(crate) fn official_docker_image(repo: &str) -> bool {
    repo.strip_prefix("docker.io/library/").is_some_and(|name| {
        !name.is_empty()
            && name
                .bytes()
                .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || b"-._".contains(&c))
            && name.as_bytes()[0].is_ascii_alphanumeric()
    })
}

use studio_core::output::Workspace;
const EMPTY_AUTH: &[u8] = br#"{"auths":{}}"#;

pub(crate) fn anonymous_config() -> Result<Workspace> {
    let account = Workspace::new("topgrade-crane-")?;
    std::fs::write(account.path().join("config.json"), EMPTY_AUTH)?;
    verify_config(&account)?;
    Ok(account)
}

pub(crate) fn verify_config(account: &Workspace) -> Result<()> {
    account.verify()?;
    ensure!(
        crate::input::read_regular(&account.path().join("config.json"), 64)? == EMPTY_AUTH,
        "Unexpected change to the anonymous registry configuration"
    );
    Ok(())
}

/// Retain network routing (including explicit removals by a supervisor) but
/// prevent credential helpers and config fallbacks into the real user's home.
pub(crate) fn anonymous_command(raw: &mut std::process::Command, account: &Workspace) -> Result<()> {
    verify_config(account)?;
    let dir = account.path();
    let inherited: Vec<_> = ["SystemRoot", "WINDIR", "SystemDrive", "PATHEXT", "COMSPEC"]
        .into_iter()
        .chain(studio_core::network::routing_keys())
        .filter_map(|key| studio_core::network::inherited_value(raw, key).map(|value| (key, value)))
        .collect();
    raw.env_clear().envs(inherited).current_dir(dir);
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TMP",
        "TEMP",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "XDG_RUNTIME_DIR",
        "XDG_CACHE_HOME",
        "DOCKER_CONFIG",
    ] {
        raw.env(key, dir);
    }
    Ok(())
}

pub(crate) type Query = Result<std::result::Result<String, RegistryFailure>>;

fn valid_digest(value: &str) -> bool {
    value.strip_prefix("sha256:").is_some_and(crate::input::lower_hex_256)
}

/// Only read-only registry probes can retry. Missing manifests and rate
/// limits defer the update. A failed login must never cause an anonymous retry.
pub(crate) fn registry_read(mut probe: impl FnMut(u8) -> Result<Option<(bool, String, String)>>) -> Query {
    for attempt in 1..=3 {
        crate::ctrlc::check()?;
        if attempt > 1 {
            crate::ctrlc::backoff(Duration::from_secs(1));
            crate::ctrlc::check()?;
        }
        let result = probe(attempt)?;
        crate::ctrlc::check()?;
        let Some((success, stdout, stderr)) = result else {
            continue;
        };
        if success {
            return Ok(Ok(stdout));
        }
        let output = format!("{stdout}\n{stderr}").to_ascii_lowercase();
        let contains = |terms: &[&str]| terms.iter().any(|term| output.contains(term));
        if crate::runner::transport_retry_blocked(&output) {
            return Ok(Err(RegistryFailure::Other));
        }
        if contains(&["manifest_unknown", "manifest unknown", "404 not found"]) {
            return Ok(Err(RegistryFailure::Missing));
        }
        if contains(&["too many requests", "retry-after", "429"]) {
            return Ok(Err(RegistryFailure::Retryable));
        }
        if !contains(&[
            "unexpected eof",
            ": eof",
            "connection reset by peer",
            "tls handshake timeout",
            "i/o timeout",
            "context deadline exceeded",
            "temporary failure",
            "502 bad gateway",
            "503 service unavailable",
            "504 gateway timeout",
        ]) {
            return Ok(Err(RegistryFailure::Other));
        }
    }
    Ok(Err(RegistryFailure::Retryable))
}
fn manifest_digest(bytes: &[u8]) -> String {
    format!("sha256:{:x}", Sha256::digest(bytes))
}

pub(crate) fn has_image_manifest(document: &serde_json::Value) -> bool {
    if let Some(entries) = document["manifests"].as_array() {
        return entries.iter().any(|entry| {
            matches!(
                entry["mediaType"].as_str(),
                Some(
                    "application/vnd.oci.image.manifest.v1+json"
                        | "application/vnd.oci.image.index.v1+json"
                        | "application/vnd.docker.distribution.manifest.v2+json"
                        | "application/vnd.docker.distribution.manifest.list.v2+json"
                )
            ) && entry["digest"].as_str().is_some_and(valid_digest)
                && entry["artifactType"].is_null()
                && entry["annotations"]["vnd.docker.reference.type"] != "attestation-manifest"
                && entry["platform"]["architecture"] != "unknown"
                && entry["platform"]["os"] != "unknown"
        });
    }
    // A single image has no platform list. Scratch-based images may have zero layers.
    (document["schemaVersion"] == 2
        && document["artifactType"].is_null()
        && document["config"]["digest"].as_str().is_some_and(valid_digest)
        && document["layers"].is_array())
        || (document["schemaVersion"] == 1 && document["fsLayers"].is_array())
}

pub(crate) fn resolve_image(value: &str, edge: bool, mut query: impl FnMut(&[&str], bool) -> Query) -> Query {
    let Some((repo, current)) = channel(value)? else {
        return Ok(Err(RegistryFailure::Other));
    };
    // Public official images do not need the interactive Docker credential helper.
    let anonymous = official_docker_image(&repo);
    let tags;
    let tag = if edge && numeric_tag(current).is_some() {
        tags = match query(&["ls", &repo], anonymous)? {
            Ok(tags) => tags,
            Err(status) => return Ok(Err(status)),
        };
        pick_tag(current, tags.lines().map(str::trim))?
    } else {
        current
    };
    let selected = format!("{repo}:{tag}");
    let digest = match query(&["digest", &selected], anonymous)? {
        Ok(digest) => digest,
        Err(status) => return Ok(Err(status)),
    };
    let digest = digest.trim();
    ensure!(
        valid_digest(digest),
        "Registry returned an invalid SHA-256 manifest digest"
    );
    let pinned = format!("{selected}@{digest}");
    // A registry can publish a new tag with a valid digest before any images are available.
    // Read by digest so a tag moving between requests cannot validate another index.
    let manifest = match query(&["manifest", &pinned], anonymous)? {
        Ok(manifest) => manifest,
        Err(status) => return Ok(Err(status)),
    };
    // crane may print one extra line terminator after the registry payload.
    // Never reserialize JSON or trim other whitespace before checking its digest.
    ensure!(
        manifest_digest(manifest.as_bytes()) == digest
            || manifest
                .strip_suffix('\n')
                .is_some_and(|body| manifest_digest(body.as_bytes()) == digest),
        "Downloaded registry manifest differs from its selected digest"
    );
    let document = crate::strict_json::parse(manifest.as_bytes()).wrap_err("Invalid registry manifest")?;
    if !has_image_manifest(&document) {
        eprintln!("Deferring image update because the registry manifest contains no image");
        return Ok(Err(RegistryFailure::Unpublished));
    }
    Ok(Ok(pinned))
}

pub(crate) fn rewrite_docker(
    source: &str,
    mut resolve: impl FnMut(&str) -> Result<std::result::Result<String, RegistryFailure>>,
) -> Result<(String, Vec<RegistryFailure>)> {
    // A literal FROM inside a heredoc or continued RUN is not an image.
    if source.contains("<<") {
        return Ok((source.to_owned(), vec![RegistryFailure::Other]));
    }
    static FROM: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)^([ \t]*FROM[ \t]+(?:--platform=[^ \t]+[ \t]+)?)([^ \t\r\n]+)(.*)$").unwrap()
    });
    static ALIAS: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?i)^[ \t]+AS[ \t]+([a-z0-9][a-z0-9._-]*)[ \t]*\r?$").unwrap());
    let mut continuing = false;
    let mut aliases = std::collections::BTreeSet::new();
    let mut result = String::with_capacity(source.len());
    let mut failures = Vec::new();
    for line in source.split_inclusive('\n') {
        let body = line.trim_end_matches('\n');
        if body.trim_start().starts_with('#') || body.trim().is_empty() {
            result.push_str(line);
            continue;
        }
        let inside = continuing;
        continuing = body.trim_end().ends_with(['\\', '\x60']);
        let Some(from) = FROM.captures(body) else {
            result.push_str(line);
            continue;
        };
        if inside || continuing || (!from[3].trim().is_empty() && !ALIAS.is_match(&from[3])) {
            failures.push(RegistryFailure::Other);
            result.push_str(line);
            continue;
        }
        let reference = &from[2];
        let lower = reference.to_ascii_lowercase();
        if lower == "scratch" || aliases.contains(&lower) {
            result.push_str(line);
        } else if reference.contains(['$', '\\']) || reference.starts_with('-') {
            failures.push(RegistryFailure::Other);
            result.push_str(line);
        } else {
            match resolve(reference)? {
                Ok(new) => {
                    result.push_str(&from[1]);
                    result.push_str(&new);
                    result.push_str(&from[3]);
                    if line.ends_with('\n') {
                        result.push('\n');
                    }
                }
                Err(failure) => {
                    failures.push(failure);
                    result.push_str(line);
                }
            }
        }
        if let Some(alias) = ALIAS.captures(&from[3]) {
            aliases.insert(alias[1].to_ascii_lowercase());
        }
    }
    Ok((result, failures))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn docker_preserves_channels_and_stage_aliases() -> Result<()> {
        assert!(official_docker_image(&image_ref("ubuntu:26.10")?.0));
        assert!(!official_docker_image(&image_ref("docker.io/owner/image:1.0")?.0));
        assert!(!official_docker_image(
            &image_ref("registry.example/library/ubuntu:26.10")?.0
        ));
        assert!(!official_docker_image(
            &image_ref("docker.io/library/nested/image:1.0")?.0
        ));
        let source = "FROM --platform=linux/arm64 rust:1.90-bookworm AS build\r\nFROM build AS copy\nFROM scratch\n";
        let (text, failed) = rewrite_docker(source, |reference| {
            assert_eq!(reference, "rust:1.90-bookworm");
            Ok(Ok("docker.io/library/rust:1.91-bookworm@sha256:example".into()))
        })?;
        assert!(failed.is_empty());
        assert_eq!(
            text,
            "FROM --platform=linux/arm64 docker.io/library/rust:1.91-bookworm@sha256:example AS build\r\nFROM build AS copy\nFROM scratch\n"
        );
        assert_eq!(
            pick_tag(
                "1.90-bookworm",
                ["1.92-slim", "1.91-bookworm", "1.89-bookworm"].into_iter()
            )?,
            "1.91-bookworm"
        );
        assert_eq!(pick_tag("3.0", ["2.9"].into_iter())?, "3.0");
        assert_eq!(
            pick_tag("24.04", ["23.12", "24.10", "24.10", "24.09"].into_iter())?,
            "24.10"
        );
        assert_eq!(
            pick_tag("v1.90", ["1.99", "v1.91", "v2.0-alpine"].into_iter())?,
            "v1.91"
        );
        assert!(pick_tag("1.1", ["1.9", "1.10", "1.010"].into_iter()).is_err());
        let mut calls = 0;
        assert!(
            resolve_image("rust:1.90", true, |args, anonymous| {
                calls += 1;
                assert_eq!(args, ["ls", "docker.io/library/rust"]);
                assert!(anonymous);
                Ok(Ok("1.91\n1.091\n".into()))
            })
            .is_err()
        );
        assert_eq!(calls, 1);
        let continued = "FROM rust\nRUN echo ok \\\n  && true\nFROM scratch\n";
        let (updated, errors) = rewrite_docker(continued, |_| Ok(Ok("rust:latest".into())))?;
        assert_eq!(updated, continued.replacen("rust", "rust:latest", 1));
        assert!(errors.is_empty());
        let invalid = "FROM rust invalid\nFROM rust \\\n AS base\nRUN echo \\\n# comment\nFROM secret\n";
        let (unchanged, errors) = rewrite_docker(invalid, |_| panic!("unexpected lookup"))?;
        assert_eq!(unchanged, invalid);
        assert_eq!(errors.len(), 3);
        assert_eq!(channel("rust")?, channel("docker.io/library/rust:latest")?);
        assert!(channel(&format!("registry.example:5000/team/file@sha256:{}", "c".repeat(64)))?.is_none());
        Ok(())
    }

    #[test]
    fn pins_one_target_and_rejects_a_malformed_or_ambiguous_manifest() -> Result<()> {
        let manifest =
            serde_json::json!({"schemaVersion":2,"config":{"digest":format!("sha256:{}","b".repeat(64))},"layers":[]})
                .to_string();
        let pin = manifest_digest(manifest.as_bytes());
        let mut calls = Vec::new();
        let selected = resolve_image("rust:1.90-bookworm", false, |args, anonymous| {
            assert!(anonymous);
            calls.push(args.join(" "));
            Ok(Ok(match args[0] {
                "digest" => pin.clone(),
                "manifest" => format!("{manifest}\n"),
                _ => panic!("unrequested tag change"),
            }))
        })?
        .unwrap();
        assert_eq!(selected, format!("docker.io/library/rust:1.90-bookworm@{pin}"));
        assert_eq!(
            calls,
            [
                "digest docker.io/library/rust:1.90-bookworm".to_owned(),
                format!("manifest {selected}")
            ]
        );
        let duplicate = r#"{"config":{},"config":{}}"#;
        assert!(
            resolve_image("rust", false, |args, _| Ok(Ok(if args[0] == "digest" {
                manifest_digest(duplicate.as_bytes())
            } else {
                duplicate.into()
            })))
            .is_err()
        );
        assert!(
            resolve_image("rust", false, |args, _| Ok(Ok(if args[0] == "digest" {
                pin.clone()
            } else {
                format!(" {manifest}")
            })))
            .is_err()
        );
        assert!(resolve_image("rust", false, |_, _| Ok(Ok("sha256:abc".into()))).is_err());
        assert!(image_ref("rust:foo@sha256:bad").is_err());
        assert!(image_ref("rust:foo:bar").is_err());
        assert!(!official_docker_image("docker.io/library/foo:443"));
        Ok(())
    }
    #[test]
    fn stops_on_denial_or_missing_images_and_retries_only_transient_reads() -> Result<()> {
        for (stderr, expected) in [
            ("denied: unexpected EOF", RegistryFailure::Other),
            ("checksum mismatch: i/o timeout", RegistryFailure::Other),
            ("cancelled: connection reset by peer", RegistryFailure::Other),
            ("HTTP 429", RegistryFailure::Retryable),
            ("MANIFEST_UNKNOWN", RegistryFailure::Missing),
        ] {
            let result = registry_read(|attempt| {
                assert_eq!(attempt, 1);
                Ok(Some((false, String::new(), stderr.into())))
            })?;
            assert_eq!(result, Err(expected));
        }
        let result = registry_read(|attempt| {
            Ok(Some(if attempt == 1 {
                (false, String::new(), "unexpected EOF".into())
            } else {
                (true, "ready".into(), String::new())
            }))
        })?;
        assert_eq!(result, Ok("ready".to_string()));
        Ok(())
    }
}
