//! Opt-in Windows preview channels previously maintained by standalone launchers.
use crate::{execution_context::ExecutionContext, step::Step, terminal::print_separator};
use color_eyre::eyre::{Context, Result, eyre};
use serde_json::Value;
use std::{
    fs,
    path::{Path, PathBuf},
};

use crate::maintenance::state::{self, read_json, write_report};
pub(crate) mod automation;
mod creative;
mod krita;
mod legacy;
mod ollama;
mod python;
mod scoop;

pub(crate) fn name(step: Step) -> &'static str {
    match step {
        Step::WindowsKritaNext => "Krita Next",
        Step::WindowsKritaResources => "Krita Plugins and Brushes",
        Step::WindowsPowerToysPreview => "PowerToys preview",
        Step::WindowsPythonPreview => "Python preview (uv)",
        Step::WindowsPythonLauncher => "Python launcher registrations",
        Step::WindowsScoopRolling => "Scoop rolling runtimes",
        Step::WindowsRake => "Ruby tools (Rake)",
        Step::WindowsNushellPlugins => "Nushell bundled plugins",
        Step::WindowsOllamaModels => "Local Ollama models",
        _ => unreachable!(),
    }
}

pub(super) fn lock_step_in(root: &Path, step: Step) -> Result<fs::File> {
    studio_core::output::prepare_user_root(root)?;
    let dir = state::directory(root, Path::new("locks"), true)?;
    // Preserve existing filenames. Scoop updates the same shims and caches
    // whether it is called directly, for rolling runtimes, or for Neovim.
    let lock_name = match step {
        Step::WindowsKritaResources => Step::WindowsKritaNext,
        Step::WindowsPythonPreview => Step::WindowsPythonLauncher,
        Step::Scoop => Step::WindowsScoopRolling,
        _ => step,
    };
    let lock = studio_core::locking::lock_empty(&dir.join(format!("{lock_name:?}.lock")))
        .wrap_err("Cannot acquire the Windows profile operation lock")?;
    Ok(lock)
}

fn backup_directory(root: &Path, prefix: &str) -> Result<PathBuf> {
    let parent = state::directory(root, Path::new("rollback"), true)?;
    Ok(tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?.keep())
}

pub(crate) fn run(step: Step, ctx: &ExecutionContext) -> Result<()> {
    print_separator(name(step));
    if !ctx.config().krita_updates()
        && !ctx.config().windows_profile_check_only()
        && matches!(step, Step::WindowsKritaNext | Step::WindowsKritaResources)
    {
        return Err(crate::error::SkipStep(crate::krita_policy::FROZEN.to_owned()).into());
    }
    if ctx.run_type().dry() {
        println!("Would inspect the installed {} profile", name(step));
        return Ok(());
    }
    let mode = ctx.run_type();
    let check = ctx.config().windows_profile_check_only();
    let root = &ctx.maintenance_lock()?.dir;
    let _lock = lock_step_in(root, step)?;
    use crate::maintenance::profile::{ReportLayout, recorded};
    let reports = state::reports(root)?;
    let report = |file: &str, run: &dyn Fn() -> Result<Value>| {
        recorded(name(step), &reports.join(file), check, ReportLayout::WindowsStatus, run)
    };
    match step {
        Step::WindowsKritaResources => report("KritaResources-latest.json", &|| krita::run(check)),
        Step::WindowsKritaNext => report("KritaNext-latest.json", &|| creative::krita(root, mode, check)),
        Step::WindowsPowerToysPreview => report("PowerToysPreview-latest.json", &|| {
            creative::powertoys(root, mode, check)
        }),
        Step::WindowsPythonPreview => report("PythonPreview-latest.json", &|| python::preview(root, mode, check)),
        Step::WindowsPythonLauncher => report("PythonLauncher-latest.json", &|| python::launcher(root, mode, check)),
        Step::WindowsScoopRolling => report("ScoopRolling-latest.json", &|| scoop::rolling(ctx, check)),
        Step::WindowsRake => report("Rake-latest.json", &|| {
            let ruby = crate::maintenance::dependencies::find_tool("ruby")?
                .ok_or_else(|| crate::error::SkipStep("Ruby is not installed".into()))?;
            crate::maintenance::rake::update(mode, check, None, &ruby)
        }),
        Step::WindowsNushellPlugins => report("NushellPlugins-latest.json", &|| {
            crate::maintenance::nushell::run(mode, check, root)
                .wrap_err(crate::error::NoAutomaticRetry("Nushell registration stopped".into()))
        }),
        Step::WindowsOllamaModels => report("OllamaModels-latest.json", &|| ollama::models(mode, check)),
        _ => unreachable!(),
    }
}

fn env_path(key: &str) -> Result<PathBuf> {
    Ok(studio_core::input::env_directory(key)?)
}
fn scoop_root() -> Result<PathBuf> {
    Ok(studio_core::input::scoop_root(
        std::env::var_os("SCOOP"),
        std::env::var_os("USERPROFILE"),
    )?)
}
use crate::input::sha256_path as sha;
use crate::maintenance::profile::output;
fn field<'a>(data: &'a Value, name: &str) -> Result<&'a str> {
    data[name].as_str().ok_or_else(|| eyre!("Missing string field {name}"))
}
