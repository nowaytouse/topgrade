//! Managed global skill maintenance and coverage.
pub(super) mod cursor;
mod design;
mod lean_ctx;
mod npx;

use color_eyre::eyre::{Context, ContextCompat, Result, ensure};
use serde::Deserialize;
use serde_json::{Map, Value};
use sha2::{Digest, Sha256};
use std::{
    fs::{self, DirBuilder, File},
    io::{self, Read, Write},
    os::unix::{fs::DirBuilderExt, fs::PermissionsExt},
    path::{Component, Path, PathBuf},
    process::Command,
    time::Duration,
};

use super::{
    DATA_LIMIT, account_home, bounded, capture, capture_with, check_dir, exists, open_file, proxy::Route, resolve_tool,
    tool_command, user_only,
};

#[cfg(test)]
use crate::command::CommandExt as _;

const LOCK_PATH: &str = ".agents/.skill-lock.json";

pub(super) fn update() -> Result<()> {
    user_only()?;
    update_at(&account_home()?)
}

fn update_at(home: &Path) -> Result<()> {
    let deferred = npx::run(home).wrap_err(crate::error::NoAutomaticRetry(
        "Skills update failed; inspect per-source results before retrying".into(),
    ))?;
    design::sync(home).wrap_err(crate::error::NoAutomaticRetry("Design kit sync failed".into()))?;
    match deferred {
        Some(partial) => Err(partial.into()),
        None => Ok(()),
    }
}

pub(super) fn coverage() -> Result<()> {
    user_only()?;
    let home = account_home()?;
    cursor::run(&home)?;
    design::verify(&home)
}

struct SkillLock(File);

impl SkillLock {
    fn acquire(file: File) -> io::Result<Self> {
        file.try_lock()?;
        Ok(Self(file))
    }
}

impl Drop for SkillLock {
    fn drop(&mut self) {
        // A concurrent fork can retain another descriptor for the locked file until exec.
        let _ = self.0.unlock();
    }
}

fn directory(home: &Path, relative: &Path, create: bool) -> Result<PathBuf> {
    let mut path = home.to_path_buf();
    for component in relative.components() {
        let Component::Normal(component) = component else {
            return Err(color_eyre::eyre::eyre!("Unsafe skill directory path"));
        };
        path.push(component);
        if create
            && let Err(error) = DirBuilder::new().mode(0o700).create(&path)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        check_dir(&path, false)?;
    }
    Ok(path)
}

fn bytes(path: &Path, limit: u64) -> Result<Vec<u8>> {
    bounded(open_file(path, false, limit)?, limit)
}

fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

fn sync_directory(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

fn atomic_write(path: &Path, payload: &[u8], mode: u32) -> Result<()> {
    let parent = path.parent().context("Missing skill file parent")?;
    check_dir(parent, false)?;
    ensure!(parent.canonicalize()? == parent, "Non-canonical skill file parent");
    if exists(path)? {
        open_file(path, false, DATA_LIMIT)?;
    }
    let mut file = tempfile::NamedTempFile::new_in(parent)?;
    file.write_all(payload)?;
    file.as_file().set_permissions(fs::Permissions::from_mode(mode))?;
    file.as_file().sync_all()?;
    file.persist(path)?;
    sync_directory(parent)
}

use super::strict_json::parse as json;

fn command(home: &Path, executable: &str, route: Option<&Route>) -> Result<Command> {
    let mut command = tool_command(&resolve_tool(executable)?)?;
    command.env("HOME", home).current_dir(home);
    if executable == "gh" {
        for key in ["GH_TOKEN", "GITHUB_TOKEN"] {
            if let Ok(value) = std::env::var(key)
                && !value.is_empty()
            {
                ensure!(
                    !value.chars().any(char::is_whitespace),
                    "Malformed GitHub credential environment"
                );
                command.env(key, value);
            }
        }
    }
    if let Some(route) = route {
        route.apply(&mut command);
    }
    Ok(command)
}

fn npm_config(command: &mut Command, work: &Path) -> Result<()> {
    for (name, file) in [
        ("npm_config_userconfig", "user.npmrc"),
        ("npm_config_globalconfig", "global.npmrc"),
    ] {
        let path = work.join(file);
        File::create_new(&path)?;
        command.env(name, path);
    }
    command.args([
        "--ignore-scripts",
        "--strict-ssl=true",
        "--registry=https://registry.npmjs.org",
    ]);
    Ok(())
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct Row {
    skill_name: String,
    #[serde(rename = "sourceURL")]
    source_url: Option<String>,
    path: PathBuf,
    pinned: bool,
    #[serde(default)]
    scope: Option<String>,
}

fn rows(home: &Path, route: Option<&Route>) -> Result<Vec<Row>> {
    let out = capture(
        command(home, "gh", route)?.args(["skill", "list", "--json", "skillName,sourceURL,pinned,path,scope"]),
        Duration::from_secs(90),
        DATA_LIMIT,
    )?;
    ensure!(
        out.status.success(),
        "GitHub CLI skill discovery failed ({})",
        out.status
    );
    let rows: Vec<Row> = serde_json::from_value(json(&out.out)?)?;
    ensure!(
        !rows.is_empty() && rows.len() <= 4096,
        "Unbounded or empty GitHub CLI skill inventory"
    );
    Ok(rows)
}

fn lock_entries(lock: &Value) -> Result<&Map<String, Value>> {
    ensure!(
        lock.get("version").and_then(Value::as_u64) == Some(3),
        "Unsupported shared skill lock version"
    );
    lock.get("skills")
        .and_then(Value::as_object)
        .context("Shared skill lock has no skills object")
}

fn lock_path(home: &Path) -> Result<PathBuf> {
    ensure!(
        std::env::var_os("XDG_STATE_HOME").is_none_or(|value| value.is_empty()),
        "Non-default XDG_STATE_HOME changes the skill lock owner"
    );
    Ok(home.join(LOCK_PATH))
}

#[cfg(test)]
#[test]
fn failed_skill_update_runs_once_and_allows_the_next_step() -> Result<()> {
    use crate::{
        config::{CommandLineArgs, Config},
        execution_context::{ExecutionContext, RunType},
        runner::{Runner, StepResult},
        step::Step,
    };
    use clap::Parser;
    use std::cell::Cell;

    let temp = tempfile::tempdir()?;
    let config_file = temp.path().join("config.toml");
    fs::write(
        &config_file,
        "[misc]\nask_retry = false\nauto_retry = 1\n[commands]\nprobe = 'true'\n",
    )?;
    let config = Config::load(CommandLineArgs::parse_from([
        "topgrade",
        "--config",
        config_file.to_str().unwrap(),
    ]))?;
    let ctx = ExecutionContext::new(RunType::Wet, None, &config);
    let mut runner = Runner::new(&ctx);
    let attempts = Cell::new(0);
    runner.execute(Step::Skills, "Skills", || {
        attempts.set(attempts.get() + 1);
        update_at(temp.path())
    })?;
    Step::CustomCommands.run(&mut runner, &ctx)?;
    assert_eq!(attempts.get(), 1);
    assert!(
        matches!(runner.report().as_slice(), [(_, StepResult::Failure), (name, StepResult::Success)] if name == "probe")
    );
    Ok(())
}

#[cfg(test)]
#[test]
fn rejects_nested_duplicate_skill_lock_keys() {
    assert!(json(br#"{"skills":{"design":{"source":"first","source":"second"}}}"#).is_err());
}
