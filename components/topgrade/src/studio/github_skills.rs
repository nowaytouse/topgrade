//! Update only verified GitHub CLI-owned skills and protect the shared NPX lock.
use color_eyre::eyre::{Context, ContextCompat, Result, bail, ensure};
use std::{
    collections::{BTreeMap, BTreeSet},
    path::{Path, PathBuf},
    time::Duration,
};

mod lock;
pub(super) mod ownership;
mod remote;
mod retirement;
mod staged;

#[cfg(test)]
mod tests;

use lock::{Lock, Snapshot};
use ownership::{Metadata, directory, metadata, preflight};

const COMMAND_LIMIT: Duration = Duration::from_secs(600);
use crate::steps::generic::SKILL_OUTPUT_LIMIT as OUTPUT_LIMIT;

struct Item {
    path: PathBuf,
    alias: String,
    repo: String,
    meta: Metadata,
    expected: String,
    commit: String,
}

impl Item {
    fn keys(&self) -> [&str; 2] {
        [&self.alias, &self.meta.name]
    }

    fn skill_path(&self) -> String {
        if matches!(self.meta.directory.as_str(), "" | ".") {
            "SKILL.md".into()
        } else {
            format!("{}/SKILL.md", self.meta.directory)
        }
    }

    fn changed(&self) -> bool {
        self.meta.tree != self.expected
    }
}

use studio_core::revision::valid_hex as hex;

struct Output {
    success: bool,
    code: Option<i32>,
    stdout: String,
    stderr: String,
}

fn gh(executable: &Path, args: &[&str], stage: Option<(&Path, &str)>) -> Result<Output> {
    let mut command = super::tool_command(executable)?;
    if let Some((stage, token)) = stage {
        command
            .env("GH_TOKEN", token)
            .env("GH_CONFIG_DIR", stage.join("config"))
            .env("GH_NO_UPDATE_NOTIFIER", "1")
            .env("GH_TELEMETRY", "0")
            .env("HOME", stage)
            .current_dir(stage);
    }
    let output = crate::command::Utf8Output::try_from(
        crate::executor::probe(
            command.args(args),
            COMMAND_LIMIT,
            OUTPUT_LIMIT,
            None,
            crate::ctrlc::interrupted,
        )
        .context("Could not complete GitHub CLI command")?,
    )?;
    Ok(Output {
        success: output.status.success(),
        code: output.status.code(),
        stdout: output.stdout,
        stderr: output.stderr,
    })
}

fn accepted(output: &Output, group: &[&Item]) -> Result<()> {
    ensure!(output.success, "Native GH skill update failed (exit {:?})", output.code);
    crate::maintenance::skills::github_confirmed(&output.stdout, &output.stderr, |name| {
        group.iter().any(|item| item.keys().contains(&name))
    })
}

fn resolve_expected(items: &mut [&mut Item], run: &mut impl FnMut(&[&str]) -> Result<Output>) -> Result<()> {
    let mut directories = BTreeMap::<&str, BTreeSet<&str>>::new();
    for item in items.iter() {
        directories.entry(&item.repo).or_default().insert(&item.meta.directory);
    }
    let mut expected = BTreeMap::new();
    let mut missing = Vec::new();
    for (repo, paths) in directories {
        expected.insert(repo.to_owned(), remote::expectations(run, repo, &paths, &mut missing)?);
    }
    ensure!(
        missing.is_empty(),
        "Remote skill preflight failed before any updates:\n{}",
        missing.join("\n")
    );
    for item in items {
        let (commit, trees) = &expected[&item.repo];
        item.expected = trees[directory(&item.meta.directory)?].clone();
        item.commit = commit.clone();
    }
    Ok(())
}

fn apply_group(
    home: &Path,
    parent: &Path,
    group: &[&Item],
    snapshot: &Snapshot,
    run: &mut impl FnMut(&[&str]) -> Result<Output>,
) -> Result<Snapshot> {
    let before = Snapshot::read(home)?;
    ensure!(&before == snapshot, "Shared skill lock changed after preflight");
    for item in group {
        ensure!(
            metadata(&item.path)? == item.meta,
            "Skill metadata changed after preflight: {}",
            item.path.display()
        );
    }
    let parent = parent.to_str().context("Non-UTF-8 GitHub skill root")?;
    let mut args = vec!["skill", "update", "--dir", parent, "--all"];
    let mut names = group.iter().map(|item| item.meta.name.as_str()).collect::<Vec<_>>();
    names.sort_unstable();
    args.extend(names);
    let native = run(&args).and_then(|output| accepted(&output, group));
    let after = Snapshot::read(home)
        .and_then(|after| {
            before.verify_after(&after, group, native.is_ok())?;
            Ok(after)
        })
        .context("Shared lock verification failed; restore the verified pre-update backup before retrying")?;
    if let Err(error) = native {
        ensure!(
            after == before,
            "{error}; shared lock changed; restore the verified pre-update backup before retrying"
        );
        return Err(error);
    }
    for item in group {
        let after = metadata(&item.path)
            .context("Read GitHub skill metadata after update; verify the pre-update backup before retrying")?;
        ensure!(
            after.name == item.meta.name
                && after.source == item.meta.source
                && after.directory == item.meta.directory
                && after.tree == item.expected,
            "GitHub skill update verification failed: {}; restore the verified pre-update backup before retrying",
            item.path.display()
        );
    }
    Ok(after)
}

#[derive(Debug, PartialEq, Eq)]
struct Summary {
    github: usize,
    npx: usize,
    cursor: usize,
    local: usize,
    updated: usize,
}

fn update(
    home: &Path,
    run: &mut impl FnMut(&[&str]) -> Result<Output>,
    stage_install: &mut impl FnMut(&Path, &[&str]) -> Result<Output>,
) -> Result<Summary> {
    let listing = run(&["skill", "list", "--json", "skillName,sourceURL,path,pinned,scope"])?;
    ensure!(
        listing.success,
        "GitHub CLI skill discovery failed (exit {:?})",
        listing.code
    );
    let rows = crate::strict_json::decode(listing.stdout.as_bytes())
        .map_err(|_| color_eyre::eyre::eyre!("Unsupported GitHub CLI skill discovery schema"))?;
    let mut snapshot = Snapshot::read(home)?;
    let (mut selected, delegated) = preflight(rows, home, &snapshot.lock)?;
    let (mut current, deferred): (Vec<_>, Vec<_>) =
        selected.iter_mut().partition(|item| !retirement::candidate(home, item));
    resolve_expected(&mut current, run)?;
    if !deferred.is_empty() {
        retirement::migrate(home, &mut selected, &snapshot, stage_install)?;
        let mut successor: Vec<_> = selected.iter_mut().filter(|item| item.expected.is_empty()).collect();
        resolve_expected(&mut successor, run)?;
    }
    snapshot.lock.collisions(&selected)?;
    let protected = snapshot.lock.protected();
    let updated = if protected {
        staged::update(home, &selected, &snapshot, stage_install)?
    } else {
        let mut groups = BTreeMap::<&Path, Vec<&Item>>::new();
        for item in &selected {
            let parent = item.path.parent().context("GitHub skill directory has no parent")?;
            groups.entry(parent).or_default().push(item);
        }
        for (parent, group) in groups {
            snapshot = apply_group(home, parent, &group, &snapshot, run)?;
        }
        selected.iter().filter(|item| item.changed()).count()
    };
    Ok(Summary {
        github: selected.len(),
        npx: delegated.npx,
        cursor: delegated.cursor,
        local: delegated.local,
        updated,
    })
}

pub(super) fn run() -> Result<()> {
    ensure!(
        std::env::var_os("XDG_STATE_HOME").is_none_or(|value| value.is_empty()),
        "Non-default shared skill lock ownership needs review"
    );
    let home = super::account_home()?;
    let executable = Path::new("/opt/homebrew/bin/gh")
        .canonicalize()
        .context("GitHub CLI is unavailable")?;
    let metadata = std::fs::metadata(&executable)?;
    use std::os::unix::fs::PermissionsExt as _;
    if !executable.starts_with("/opt/homebrew/Cellar/gh")
        || !metadata.is_file()
        || metadata.permissions().mode() & 0o111 == 0
        || metadata.permissions().mode() & 0o022 != 0
    {
        bail!("GitHub CLI does not resolve to the expected Homebrew executable");
    }
    let mut token = None;
    let summary = update(&home, &mut |args| gh(&executable, args, None), &mut |stage, args| {
        if token.is_none() {
            let output = gh(&executable, &["auth", "token", "--hostname", "github.com"], None)?;
            let value = output.stdout.trim();
            ensure!(
                output.success && !value.is_empty() && !value.chars().any(char::is_whitespace),
                "GitHub CLI sign-in is required to authenticate the isolated skill installer"
            );
            token = Some(value.to_owned());
        }
        gh(
            &executable,
            args,
            Some((stage, token.as_deref().context("Missing GitHub sign-in")?)),
        )
    })?;
    println!(
        "Verified {} GitHub skills ({} updated); delegated {} to NPX and {} to Cursor.",
        summary.github, summary.updated, summary.npx, summary.cursor,
    );
    if summary.local > 0 {
        println!(
            "Retained {} reviewed local skill copies without updating them.",
            summary.local
        );
    }
    Ok(())
}
