//! Optional anonymous review of official Docker Hub images. No layer pulls,
//! builds, private registries or credentials in the scratch review path.
use super::tool;
use crate::{
    execution_context::ExecutionContext,
    executor::{Executor, ExecutorOutput},
    maintenance::docker,
};
use color_eyre::eyre::{ContextCompat, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
    time::Duration,
};
use studio_core::output::Workspace;

fn official(value: &str) -> Result<Option<String>> {
    let Some((repo, tag)) = docker::channel(value)? else {
        return Ok(None);
    };
    Ok(docker::official_docker_image(&repo).then(|| format!("{repo}:{tag}")))
}

pub(super) fn inventory(text: &str, tags: &mut BTreeSet<String>) -> Result<usize> {
    let (_, other) = docker::rewrite_docker(text, |value| {
        if let Some(tag) = official(value)? {
            tags.insert(tag);
            Ok(Ok(value.to_owned()))
        } else {
            Ok(Err(docker::RegistryFailure::Other))
        }
    })?;
    Ok(other.len())
}

fn query(ctx: &ExecutionContext, executable: &Path, account: &Workspace, args: &[&str]) -> docker::Query {
    docker::registry_read(|_| {
        let mut cmd = ctx.execute(executable);
        let (Executor::Wet(raw) | Executor::Damp(raw)) = &mut cmd else {
            bail!("Unexpected dry registry query")
        };
        docker::anonymous_command(raw, account)?;
        let ExecutorOutput::Wet(out) = cmd.args(args).bounded_output(Duration::from_secs(30))? else {
            unreachable!()
        };
        docker::verify_config(account)?;
        ensure!(
            !out.status.success() || out.stderr.is_empty(),
            "Unexpected registry diagnostic"
        );
        Ok(Some((
            out.status.success(),
            String::from_utf8(out.stdout)?,
            String::from_utf8(out.stderr)?,
        )))
    })
}

pub(super) fn review(ctx: &ExecutionContext, files: BTreeMap<PathBuf, String>, newer_tags: bool) -> Result<()> {
    let mut tags = BTreeSet::new();
    for text in files.values() {
        crate::ctrlc::check()?;
        ensure!(
            !studio_core::diagnostics::sensitive(text) && inventory(text, &mut tags)? == 0,
            "Image review requires simple, non-sensitive, official Docker Hub image tags"
        );
    }
    if tags.is_empty() {
        return Ok(());
    }
    let executable = tool("crane")?;
    let mut account = docker::anonymous_config()?;
    let mut pins = BTreeMap::new();
    for tag in tags {
        let pin = docker::resolve_image(&tag, newer_tags, |args, anonymous| {
            ensure!(anonymous, "Refusing non-official registry query");
            query(ctx, &executable, &account, args)
        })?
        .map_err(|failure| color_eyre::eyre::eyre!("Could not verify a Docker image ({failure:?})"))?;
        pins.insert(tag, pin);
    }
    account.cleanup()?;
    for (path, text) in files {
        crate::ctrlc::check()?;
        let (updated, issues) = docker::rewrite_docker(&text, |value| {
            let key = official(value)?.context("Unexpected Dockerfile input")?;
            Ok(Ok(pins.get(&key).context("Unresolved Dockerfile tag")?.clone()))
        })?;
        ensure!(issues.is_empty(), "Unresolved Dockerfile input");
        ensure!(
            crate::input::read_regular(&path, 1024 * 1024)? == text.as_bytes(),
            "Staged Dockerfile changed during review"
        );
        if text != updated {
            fs::write(path, updated)?;
        }
    }
    Ok(())
}

#[test]
fn inventory_never_sends_unresolved_or_private_references_to_an_official_registry() -> Result<()> {
    let mut tags = BTreeSet::new();
    let source = "FROM --platform=linux/amd64 rust:1.90 AS builder\r\nFROM builder\nFROM scratch\nFROM docker.io/library/rust:1.90 AS second\n";
    assert_eq!(inventory(source, &mut tags)?, 0);
    assert_eq!(tags, BTreeSet::from(["docker.io/library/rust:1.90".to_owned()]));
    for blocked in [
        "FROM ghcr.io/org/test:1",
        "FROM user/package:1",
        "FROM $base",
        "RUN <<EOF\nFROM rust:latest\nEOF",
        "RUN printf \\\nFROM rust:latest",
    ] {
        let mut rejected = BTreeSet::new();
        assert_eq!(inventory(blocked, &mut rejected)?, 1);
        assert!(rejected.is_empty());
    }
    assert!(official(&format!("rust@sha256:{}", "1".repeat(64)))?.is_none());
    Ok(())
}
