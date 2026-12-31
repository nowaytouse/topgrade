//! Only the existing installer can change a skill. Preserve its lock before
//! running it, then verify the original identities and auxiliary metadata.
#[cfg(any(windows, target_os = "linux"))]
use crate::input::exists;
use crate::{
    command::{CommandExt, display_output},
    error::NoAutomaticRetry,
    execution_context::ExecutionContext,
    executor::{Executor, ExecutorOutput},
    input::{check_dir, read_regular},
};
use color_eyre::eyre::{Context, ContextCompat, Result, ensure};
use regex::Regex;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    path::{Path, PathBuf},
    sync::LazyLock,
};

const LIMIT: u64 = 16 * 1024 * 1024;

static FAILURE: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)✗|✘|^\s*Error:|Failed to (?:check|update)\b|appear to have been deleted upstream")
        .expect("static failure pattern")
});
static SUCCESS: LazyLock<Regex> = LazyLock::new(|| {
    Regex::new(r"(?m)All global skills are up to date|Updated [0-9]+ skill\(s\)|No global skills (?:to check|tracked in lock file)")
        .expect("static success pattern")
});

pub(crate) fn lock_entries(lock: &Value) -> Result<&Map<String, Value>> {
    ensure!(
        lock.get("version").and_then(Value::as_u64) == Some(3),
        "Unsupported shared skill lock version"
    );
    lock.get("skills")
        .and_then(Value::as_object)
        .context("Shared skill lock has no skills object")
}

pub(crate) fn accepted(output: &str, has_deferred: bool) -> bool {
    let plain = crate::command::diagnostic_lines(output);
    !FAILURE.is_match(&plain)
        && (has_deferred
            || (SUCCESS.is_match(&plain) && !plain.contains("Skill source checks finished with warnings:")))
}

pub(crate) fn repository(url: &str) -> Result<String> {
    let path = url
        .strip_prefix("https://github.com/")
        .context("Skill source must be a canonical GitHub repository URL")?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let (owner, repo) = path.split_once('/').context("Invalid GitHub repository URL")?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    ensure!(component(owner) && component(repo), "Invalid GitHub repository URL");
    Ok(format!("{owner}/{repo}").to_ascii_lowercase())
}

pub(crate) fn component(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

/// Compare the path reported by gh with the actual installation. Never
/// resolve an untrusted path on disk just to compare inventory records.
fn installation_key(path: &Path) -> Result<String> {
    let text = path.to_str().context("Non-UTF-8 GitHub skill path")?;
    ensure!(
        path.is_absolute() && path.file_name().is_some() && !text.chars().any(char::is_control),
        "Expected an absolute GitHub skill installation path"
    );
    #[cfg(windows)]
    let path = {
        use std::path::{Component, Prefix};
        let Some(Component::Prefix(prefix)) = path.components().next() else {
            color_eyre::eyre::bail!("Missing skill installation root");
        };
        ensure!(
            matches!(
                prefix.kind(),
                Prefix::Disk(_) | Prefix::VerbatimDisk(_) | Prefix::UNC(..) | Prefix::VerbatimUNC(..)
            ) && path.components().all(|part| match part {
                Component::Normal(value) => value.to_str().is_some_and(studio_core::input::portable_component),
                Component::ParentDir | Component::CurDir => false,
                _ => true,
            }),
            "Unsupported GitHub skill installation path"
        );
        let key = text.replace('\\', "/").to_lowercase();
        if let Some(unc) = key.strip_prefix("//?/unc/") {
            format!("//{unc}")
        } else {
            key.strip_prefix("//?/").unwrap_or(&key).to_owned()
        }
    };
    #[cfg(not(windows))]
    let path = text.to_owned();
    let rest = if cfg!(windows) {
        path.strip_prefix("//").unwrap_or(&path)
    } else {
        path.strip_prefix('/').unwrap_or(&path)
    };
    ensure!(
        !rest.split('/').any(|part| matches!(part, "" | "." | "..")),
        "Ambiguous GitHub skill installation path"
    );
    Ok(path)
}

/// The native updater and Mac ownership checks use different JSON fields.
/// The same bounded, unambiguous installation identities are needed by both.
pub(crate) fn discovery<'a>(entries: impl IntoIterator<Item = (&'a str, &'a Path)>) -> Result<()> {
    let mut paths = std::collections::HashSet::new();
    for (name, path) in entries {
        ensure!(paths.len() < 4096, "GitHub skill inventory exceeds its limit");
        ensure!(
            !name.is_empty() && name.trim() == name && !name.chars().any(char::is_control),
            "Invalid GitHub skill name"
        );
        ensure!(
            paths.insert(installation_key(path)?),
            "Ambiguous GitHub skill installation"
        );
    }
    Ok(())
}

pub(crate) fn github_confirmed(stdout: &str, stderr: &str, known: impl Fn(&str) -> bool) -> Result<()> {
    static WARNING: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"(?im)!|✗|✘|^\s*Error:|\bSkipping\b").expect("static warning regex"));
    static EMPTY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\bno (?:installed |updatable )?skills\b|none of the specified skills")
            .expect("static no-skills regex")
    });

    let text = crate::command::diagnostic_lines(&format!("{stdout}\n{stderr}"));
    ensure!(
        !WARNING.is_match(&text),
        "Native GH skill updater reported a warning or error despite exit 0"
    );
    ensure!(
        !EMPTY.is_match(&text),
        "Native GH updater did not select the verified skills"
    );
    let current = text.lines().any(|line| line.trim() == "All skills are up to date.");
    let mut updated = false;
    for name in text.lines().filter_map(|line| line.trim().strip_prefix("Updated ")) {
        ensure!(known(name.trim()), "Native GH updater reported an unverified skill");
        updated = true;
    }
    ensure!(
        current || updated,
        "Native GH updater returned an unrecognized success summary"
    );
    Ok(())
}

pub(crate) fn verify_lock(before: &Value, after: &Value) -> Result<()> {
    let new = lock_entries(after)?;
    let old = lock_entries(before)?;
    ensure!(
        before
            .as_object()
            .context("Invalid skills lock root")?
            .iter()
            .filter(|(key, _)| key.as_str() != "skills")
            .all(|(key, value)| after.get(key) == Some(value)),
        "The skills CLI changed existing global skill lock metadata"
    );
    for (name, previous) in old {
        let entry = new
            .get(name)
            .context("The skills CLI removed an installed skill lock entry")?;
        ensure!(
            previous
                .as_object()
                .context("Invalid skills lock entry")?
                .iter()
                .filter(|(key, _)| !matches!(key.as_str(), "skillFolderHash" | "updatedAt"))
                .all(|(key, value)| entry.get(key) == Some(value)),
            "The skills CLI changed an installed skill identity or auxiliary metadata: {name}"
        );
    }
    Ok(())
}

fn read_lock(path: &Path) -> Result<Vec<u8>> {
    ensure!(path.is_absolute(), "Expected an absolute skill lock path");
    check_dir(path.parent().context("No skill state directory")?, false)?;
    Ok(read_regular(path, LIMIT)?)
}

fn archive(root: &Path, original: &[u8]) -> Result<PathBuf> {
    let dir = super::state::directory(root, Path::new("skill-locks"), true)?;
    let path = dir.join(format!("{:x}.json", Sha256::digest(original)));
    super::state::preserve(&path, original)?;
    Ok(path)
}

fn verified(command: &mut Executor, lock: &Path, root: &Path, strict: bool) -> Result<()> {
    let original = read_lock(lock)?;
    let before = crate::strict_json::parse(&original)?;
    for (name, entry) in lock_entries(&before)? {
        ensure!(!name.is_empty() && entry.is_object(), "Invalid skills lock entry");
    }
    let evidence = archive(root, &original)?;
    ensure!(read_lock(lock)? == original, "Skill lock changed before update");
    crate::ctrlc::check()?;
    let ExecutorOutput::Wet(output) = command.limited_output(
        std::time::Duration::MAX,
        crate::steps::generic::SKILL_OUTPUT_LIMIT,
        None,
    )?
    else {
        unreachable!()
    };
    crate::ctrlc::check()?;
    display_output(&output)?;
    ensure!(
        output.status.success(),
        "Skills command failed ({}). Original lock at {}",
        output.status,
        evidence.display()
    );
    let text = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    let confirmed = if strict {
        accepted(&text, false)
    } else {
        let plain = crate::command::diagnostic_lines(&text);
        !FAILURE.is_match(&plain) && !plain.contains("Skill source checks finished with warnings:")
    };
    ensure!(
        confirmed,
        "Skills reported a failure or did not confirm a complete update. Original lock at {}",
        evidence.display()
    );
    let after = crate::strict_json::parse(&read_lock(lock)?)?;
    verify_lock(&before, &after).wrap_err_with(|| format!("Original skill lock at {}", evidence.display()))?;
    Ok(())
}

pub(crate) fn update(ctx: &ExecutionContext, command: &mut Executor, lock: &Path, strict: bool) -> Result<()> {
    if ctx.run_type().dry() {
        return command.status_checked();
    }
    let (root, _) = super::profile::paths(ctx)?;
    verified(command, lock, &root, strict).wrap_err(NoAutomaticRetry(
        "Skills update stopped. Check the installation and lock before retrying".into(),
    ))
}

#[cfg(any(windows, target_os = "linux"))]
fn installed_names(dir: &Path) -> Result<std::collections::BTreeMap<String, String>> {
    use crate::input::is_link;
    let mut installed = std::collections::BTreeMap::new();
    if exists(dir)? {
        check_dir(dir, false)?;
        for child in std::fs::read_dir(dir)? {
            let child = child?;
            let meta = child.path().symlink_metadata()?;
            ensure!(!is_link(&meta), "Redirected skills directory");
            if !meta.is_dir() {
                continue;
            }
            let marker = child.path().join("SKILL.md");
            if exists(&marker)? {
                let meta = marker.symlink_metadata()?;
                ensure!(
                    !is_link(&meta) && meta.is_file() && meta.len() > 0,
                    "Invalid installed skill manifest"
                );
                let name = child
                    .file_name()
                    .into_string()
                    .map_err(|_| color_eyre::eyre::eyre!("Unreadable skill name"))?;
                ensure!(
                    installed
                        .insert(name.to_ascii_lowercase(), installation_key(&child.path())?)
                        .is_none(),
                    "Ambiguous installed skill name"
                );
            }
        }
    }
    Ok(installed)
}

#[cfg(any(windows, target_os = "linux"))]
fn tracked(
    lock: &Path,
    installed: &std::collections::BTreeMap<String, String>,
) -> Result<std::collections::BTreeSet<String>> {
    let mut names = std::collections::BTreeSet::new();
    if exists(lock)? {
        let document = crate::strict_json::parse(&read_lock(lock)?)?;
        for (name, value) in lock_entries(&document)? {
            let key = name.to_ascii_lowercase();
            ensure!(
                !key.is_empty()
                    && key.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                    && !key.starts_with('.')
                    && names.insert(key.clone())
                    && value
                        .get("source")
                        .and_then(Value::as_str)
                        .is_some_and(|s| !s.trim().is_empty()),
                "Invalid skill name or source"
            );
            ensure!(installed.contains_key(&key), "Managed skill is missing: {name}");
        }
    }
    Ok(names)
}

#[cfg(any(windows, target_os = "linux"))]
pub(super) fn coverage(ctx: &ExecutionContext, check: bool) -> Result<Value> {
    use crate::{error::PartialStep, utils::require};
    let base = crate::HOME_DIR.join(".agents");
    if exists(&base)? {
        check_dir(&base, false)?;
    }
    let lock = crate::steps::generic::skills_lock_path();
    let fallback = base.join(".skill-lock.json");
    ensure!(
        lock == fallback || !exists(&fallback)?,
        "A different skill lock exists under .agents. Verify XDG_STATE_HOME"
    );
    let skills = base.join("skills");
    let mut installed = installed_names(&skills)?;
    let mut names = tracked(&lock, &installed)?;
    // Coverage on Linux is inspection only. The Windows profile already
    // opted into refreshing these entries unless check_only was selected.
    if cfg!(windows) && !check && !names.is_empty() {
        update(
            ctx,
            ctx.execute(require("skills")?).args(["update", "--global"]),
            &lock,
            true,
        )?;
        installed = installed_names(&skills)?;
        names = tracked(&lock, &installed)?;
    }
    installed.retain(|name, _| !names.contains(name));
    crate::ctrlc::check()?;
    let gh = require("gh")?;
    let (inventory, warnings) = crate::steps::generic::github_inventory(ctx.run_type(), &gh, true)?;
    let mut missing = 0;
    for skill in &inventory {
        if skill.source_url.trim().is_empty() {
            missing += 1;
        } else {
            // A same-named project skill cannot cover a local user copy.
            let name = skill.name.to_ascii_lowercase();
            let key = installation_key(Path::new(skill.path.as_deref().context("Missing GitHub skill path")?))?;
            if installed.get(&name) == Some(&key) {
                installed.remove(&name);
            }
        }
    }
    if missing > 0 || !installed.is_empty() || warnings > 0 {
        return Err(PartialStep(format!(
            "{missing} GitHub entries without sources, {} local skills without tracking, {warnings} warnings",
            installed.len()
        ))
        .into());
    }
    Ok(
        serde_json::json!({"summary":format!("Verified {} locked and {} GitHub skill entries",names.len(),inventory.len())}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn keeps_the_installer_and_all_existing_metadata() -> Result<()> {
        let before = json!({"version":3,"additional":1,"skills":{"example":{"source":"a","tag":"stable","skillFolderHash":"old","updatedAt":"then"}}});
        let mut after = before.clone();
        after["skills"]["example"]["skillFolderHash"] = json!("new");
        after["skills"]["example"]["updatedAt"] = json!("now");
        verify_lock(&before, &after)?;
        for bad in [
            "/skills/example/tag",
            "/skills/example/source",
            "/skills/example",
            "/additional",
            "/version",
        ] {
            let mut copy = after.clone();
            *copy.pointer_mut(bad).unwrap() = Value::Null;
            assert!(verify_lock(&before, &copy).is_err());
        }
        Ok(())
    }

    #[test]
    fn rejects_contradictory_or_missing_skill_confirmation() {
        assert!(accepted("\x1b[32mAll global skills are up to date\x1b[0m", false));
        assert!(!accepted("Updated 2 skill(s)\rFailed to check a repository", false));
        assert!(!accepted("Error: partial", true));
        assert!(!accepted("diagnostic only", false));
    }

    #[test]
    fn preimage_is_idempotent_but_cannot_replace_earlier_evidence() -> Result<()> {
        let root = tempfile::tempdir()?;
        let first = archive(root.path(), b"original")?;
        assert_eq!(first, archive(root.path(), b"original")?);
        std::fs::write(&first, b"other")?;
        assert!(archive(root.path(), b"original").is_err());
        assert_eq!(std::fs::read(first)?, b"other");
        Ok(())
    }
}

#[test]
fn discovery_checks_row_limit_and_distinct_installations() -> Result<()> {
    let root = tempfile::tempdir()?;
    let left = root.path().join("one/合成");
    let right = root.path().join("two/合成");
    let row = ("alias/fixture", left.as_path());
    discovery([row, (row.0, right.as_path())])?;
    assert!(discovery([row, row]).is_err());
    for name in ["", " fixture", "x\nwarning", "x\u{7}"] {
        assert!(discovery([(name, left.as_path())]).is_err());
    }
    let many: Vec<_> = (0..4097).map(|i| root.path().join(i.to_string())).collect();
    let rows = many.iter().map(|p| ("skill", p.as_path()));
    discovery(rows.clone().take(4096))?;
    assert!(discovery(rows).is_err());
    for source in [
        "https://github.com/org/../repo",
        "https://github.com/user/repo?query",
        "https://github.com@fake.invalid/org/repo",
    ] {
        assert!(repository(source).is_err());
    }
    assert_eq!(repository("https://github.com/Org/Repo.git/")?, "org/repo");
    #[cfg(windows)]
    {
        assert!(discovery([("a", Path::new(r"C:\Temp\Demo")), ("b", Path::new(r"\\?\C:\temp\demo"))]).is_err());
        assert!(
            discovery([
                ("a", Path::new(r"\\host\share\Demo")),
                ("b", Path::new(r"\\?\UNC\host\share\demo"))
            ])
            .is_err()
        );
        assert!(discovery([("a", Path::new(r"\\.\pipe\test"))]).is_err());
        assert!(discovery([("a", Path::new(r"C:\Temp\demo:stream"))]).is_err());
    }
    Ok(())
}
