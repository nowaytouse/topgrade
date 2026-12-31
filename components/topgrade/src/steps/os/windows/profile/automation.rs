//! Explicit Windows counterparts of the native profile commands. No implicit project discovery.
use super::{env_path, field, output, read_json, write_report};
use crate::{execution_context::ExecutionContext, utils::require};
use color_eyre::eyre::{Result, bail, ensure};
use serde_json::{Value, json};
use std::{fs, path::Path};

mod channels;
mod sqlite;
use crate::maintenance::profile::Settings;

// Each alias takes the same resource lock as the original Windows step,
// always after the CLI maintenance lock.
pub(crate) fn profile_lock(maintenance: &crate::maintenance::WindowsLock, id: &str) -> Result<Option<fs::File>> {
    let step = match id {
        "neovim_nightly" => crate::step::Step::Scoop,
        "python_preview" => crate::step::Step::WindowsPythonPreview,
        "rake" => crate::step::Step::WindowsRake,
        "nushell_plugins" => crate::step::Step::WindowsNushellPlugins,
        _ => return Ok(None),
    };
    super::lock_step_in(&maintenance.dir, step).map(Some)
}

pub(crate) fn run(ctx: &ExecutionContext, id: &str, dir: &Path, settings: &Settings, check: bool) -> Result<Value> {
    match id {
        "neovim_nightly" => channels::neovim(ctx, dir, check),
        "sqlite_trunk" => sqlite::run(ctx, settings, check),
        _ => bail!("Unsupported native Windows command {id}"),
    }
}

#[test]
fn scoop_routes_exclude_each_other_and_release_both_locks() -> Result<()> {
    use crate::step::Step;

    let temp = tempfile::tempdir()?;
    let dir = temp.path();
    // Each call simulates a separate CLI invocation.
    let operation_locks = |dir: &Path, id: &str| -> Result<_> {
        let maintenance = crate::maintenance::WindowsLock::acquire(dir.to_owned())?;
        let guard = profile_lock(&maintenance, id)?;
        Ok((maintenance, guard))
    };
    for step in [Step::Scoop, Step::WindowsScoopRolling] {
        let guard = super::lock_step_in(dir, step)?;
        assert!(dir.join("locks/WindowsScoopRolling.lock").is_file());
        assert!(super::lock_step_in(dir, Step::Scoop).is_err());
        assert!(super::lock_step_in(dir, Step::WindowsScoopRolling).is_err());
        assert!(operation_locks(dir, "neovim_nightly").is_err());
        // A failed attempt must release maintenance.lock. Unrelated tasks
        // remain independent of Scoop, even on an account with custom paths.
        drop(operation_locks(dir, "cli_versions")?);
        drop(guard);
    }
    let nightly = operation_locks(dir, "neovim_nightly")?;
    assert!(operation_locks(dir, "cli_versions").is_err());
    assert!(super::lock_step_in(dir, Step::Scoop).is_err());
    assert!(super::lock_step_in(dir, Step::WindowsScoopRolling).is_err());
    drop(nightly);
    drop(operation_locks(dir, "neovim_nightly")?);
    let python = operation_locks(dir, "python_preview")?;
    assert!(super::lock_step_in(dir, Step::WindowsPythonLauncher).is_err());
    assert!(super::lock_step_in(dir, Step::WindowsPythonPreview).is_err());
    drop(python);
    let python = super::lock_step_in(dir, Step::WindowsPythonLauncher)?;
    assert!(operation_locks(dir, "python_preview").is_err());
    drop(python);
    let rake = operation_locks(dir, "rake")?;
    assert!(super::lock_step_in(dir, Step::WindowsRake).is_err());
    drop(rake);
    let rake = super::lock_step_in(dir, Step::WindowsRake)?;
    assert!(operation_locks(dir, "rake").is_err());
    drop(rake);
    let nu = operation_locks(dir, "nushell_plugins")?;
    assert!(super::lock_step_in(dir, Step::WindowsNushellPlugins).is_err());
    drop(nu);
    let direct = super::lock_step_in(dir, Step::WindowsNushellPlugins)?;
    assert!(operation_locks(dir, "nushell_plugins").is_err());
    drop(direct);
    drop(operation_locks(dir, "nushell_plugins")?);
    Ok(())
}
