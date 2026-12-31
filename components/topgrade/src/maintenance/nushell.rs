//! Verify only the five plugins bundled with the selected Nushell.
//! The registry is opaque. Nu alone edits a copy; never evaluate a user's config.
use super::state;
use crate::{
    execution_context::RunType,
    executor::{Executor, ExecutorOutput},
    input::{check_dir, exists, read_regular},
};
use color_eyre::eyre::{ContextCompat, Result, ensure};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs,
    path::{Component, Path, PathBuf},
    time::Duration,
};
use studio_core::input::SelectedFile;

const MAX_REGISTRY: u64 = 16 * 1024 * 1024;
fn plugin(dir: &Path, name: &str) -> PathBuf {
    dir.join(format!("nu_plugin_{name}{}", std::env::consts::EXE_SUFFIX))
}

const PLUGINS: [&str; 5] = ["polars", "formats", "gstat", "query", "inc"];
fn bundled_plugins_current(rows: &[Value], current: &Path, version: &str) -> Result<bool> {
    for name in PLUGINS {
        let mut entries = rows.iter().filter(|row| row["name"] == name);
        let Some(entry) = entries.next() else { return Ok(false) };
        ensure!(entries.next().is_none(), "Ambiguous Nushell plugin {name}");
        let registered = Path::new(entry["filename"].as_str().context("Missing plugin filename")?);
        let expected = plugin(current, name);
        if entry["version"] != version
            || entry["status"] == "invalid"
            || !entry["shell"].is_null()
            || !registered.is_absolute()
            || registered.canonicalize().ok().as_ref() != Some(&expected.canonicalize()?)
        {
            return Ok(false);
        }
    }
    Ok(true)
}

fn launcher() -> Result<PathBuf> {
    #[cfg(windows)]
    {
        if let Some(nu) = crate::utils::which("nu.exe")? {
            return Ok(nu);
        }
        let root = studio_core::input::scoop_root(std::env::var_os("SCOOP"), std::env::var_os("USERPROFILE"))?;
        Ok(root.join("apps/nu/current/nu.exe"))
    }
    #[cfg(target_os = "macos")]
    {
        crate::studio::resolve_tool("nu")
    }
    #[cfg(target_os = "linux")]
    {
        Ok(crate::utils::require("nu")?.canonicalize()?)
    }
}

fn invoke(
    mode: RunType,
    program: &Path,
    script: &str,
    registry: Option<&Path>,
    binary: Option<&Path>,
) -> Result<Vec<u8>> {
    crate::ctrlc::check()?;
    #[cfg(target_os = "macos")]
    let mut command = match mode {
        RunType::Damp => Executor::Damp(crate::studio::tool_command(program)?),
        _ => Executor::Wet(crate::studio::tool_command(program)?),
    };
    #[cfg(not(target_os = "macos"))]
    let mut command: Executor = mode.execute(program);
    command.args(["--no-config-file", "--no-history", "--commands", script]);
    if let Some(registry) = registry {
        command.env("TOPGRADE_NU_REGISTRY", registry);
    }
    if let Some(binary) = binary {
        command.env("TOPGRADE_NU_PLUGIN", binary);
    }
    let ExecutorOutput::Wet(result) = command.bounded_output(Duration::from_secs(45))? else {
        color_eyre::eyre::bail!("Nushell inspection did not run");
    };
    crate::ctrlc::check()?;
    ensure!(
        result.status.success() && result.stderr.is_empty(),
        "Nushell reported a failure or unexpected diagnostics ({})",
        result.status
    );
    Ok(result.stdout)
}

fn entries(mode: RunType, nu: &Path, registry: &Path) -> Result<Vec<Value>> {
    let output = invoke(
        mode,
        nu,
        "plugin list --plugin-config $env.TOPGRADE_NU_REGISTRY --registry | select name filename version status shell commands | to json --raw",
        Some(registry),
        None,
    )?;
    crate::strict_json::decode(&output).map_err(|_| color_eyre::eyre::eyre!("Invalid Nushell registry data"))
}

fn unrelated(rows: &[Value]) -> Result<BTreeMap<&str, &Value>> {
    let mut result = BTreeMap::new();
    for row in rows {
        let name = row["name"]
            .as_str()
            .filter(|name| !name.trim().is_empty())
            .context("Unnamed Nushell plugin")?;
        ensure!(
            result.insert(name, row).is_none(),
            "Ambiguous Nushell plugin registrations"
        );
    }
    result.retain(|name, _| !PLUGINS.contains(name));
    Ok(result)
}

pub(crate) fn run(mode: RunType, check: bool, root: &Path) -> Result<Value> {
    ensure!(!mode.dry(), "Nushell maintenance requires an explicit execution");
    let launcher = launcher()?;
    let launcher_file = SelectedFile::exact_program(&launcher)?;
    let metadata = invoke(
        mode,
        &launcher,
        "[$nu.default-config-dir $nu.current-exe (version | get version)] | to json --raw",
        None,
        None,
    )?;
    let (dir, nu, version): (PathBuf, PathBuf, String) = crate::strict_json::decode(&metadata)
        .map_err(|_| color_eyre::eyre::eyre!("Invalid Nushell runtime metadata"))?;
    launcher_file.check(&launcher)?;
    ensure!(
        dir.is_absolute()
            && !dir.components().any(|c| matches!(c, Component::ParentDir))
            && nu.is_absolute()
            && version.len() <= 128
            && semver::Version::parse(&version).is_ok(),
        "Invalid Nushell runtime metadata"
    );
    #[cfg(unix)]
    ensure!(
        nu.canonicalize()? == launcher.canonicalize()?,
        "Unexpected Nushell executable"
    );
    let current = nu.parent().context("Missing Nushell binary directory")?;
    let binaries = std::iter::once(nu.clone())
        .chain(PLUGINS.iter().map(|name| plugin(current, name)))
        .map(|path| -> Result<_> {
            let file = SelectedFile::exact_program(&path)?;
            Ok((path, file))
        })
        .collect::<Result<Vec<_>>>()?;
    let verify = || -> Result<()> {
        crate::ctrlc::check()?;
        launcher_file.check(&launcher)?;
        for (path, file) in &binaries {
            file.check(path)?;
        }
        Ok(())
    };
    let registry = dir.join("plugin.msgpackz");
    if exists(&dir)? {
        check_dir(&dir, false)?;
    }
    let prior = if exists(&registry)? {
        Some(read_regular(&registry, MAX_REGISTRY)?)
    } else {
        None
    };
    let before = if prior.is_some() {
        entries(mode, &nu, &registry)?
    } else {
        Vec::new()
    };
    let others = unrelated(&before)?;
    let changed = !bundled_plugins_current(&before, current, &version)?;
    verify()?;
    if changed {
        ensure!(
            !check,
            "Bundled plugin registrations are missing or stale for Nushell {version}"
        );
        fs::create_dir_all(&dir)?;
        check_dir(&dir, false)?;
        let staging = tempfile::tempdir_in(&dir)?;
        let staged = staging.path().join("plugin.msgpackz");
        if let Some(bytes) = &prior {
            state::publish(&staged, bytes, false)?;
        }
        for name in PLUGINS {
            verify()?;
            invoke(
                mode,
                &nu,
                "plugin add --plugin-config $env.TOPGRADE_NU_REGISTRY $env.TOPGRADE_NU_PLUGIN",
                Some(&staged),
                Some(&plugin(current, name)),
            )?;
        }
        let bytes = read_regular(&staged, MAX_REGISTRY)?;
        let candidate = entries(mode, &nu, &staged)?;
        ensure!(
            bundled_plugins_current(&candidate, current, &version)?
                && unrelated(&candidate)? == others
                && read_regular(&staged, MAX_REGISTRY)? == bytes,
            "Staged Nushell registry failed verification"
        );
        if let Some(content) = &prior {
            let backups = state::directory(root, Path::new("nushell-backups"), true)?;
            let digest = studio_core::input::sha256(content.as_slice(), content.len() as u64)?;
            state::preserve(&backups.join(format!("{digest}.msgpackz")), content)?;
        }
        studio_core::output::publish(
            &registry,
            &bytes,
            studio_core::output::Policy::Reviewed(prior.as_deref()),
            |_| {
                check_dir(&dir, false)
                    .and_then(|_| verify())
                    .map_err(|err| std::io::Error::other(err.to_string()))
            },
        )?;
        let after = entries(mode, &nu, &registry)?;
        ensure!(
            bundled_plugins_current(&after, current, &version)?
                && unrelated(&after)? == others
                && read_regular(&registry, MAX_REGISTRY)? == bytes,
            "Nushell registry readback failed"
        );
    } else {
        ensure!(
            prior.as_deref() == Some(read_regular(&registry, MAX_REGISTRY)?.as_slice()),
            "Nushell registry changed during inspection"
        );
    }
    verify()?;
    Ok(
        json!({"status":"Verified","plugins":PLUGINS,"version":version,"changed":changed,
        "summary":format!("Nushell {version}: verified {} bundled plugins",PLUGINS.len())}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn bundled_plugins_require_matching_binaries_and_channel() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("Nightly bin");
        fs::create_dir(&dir)?;
        let version = "0.118.0-nightly.1";
        let mut rows = Vec::new();
        for name in PLUGINS {
            let path = plugin(&dir, name);
            fs::write(&path, [])?;
            rows.push(json!({"name":name,"filename":path,"version":version}));
        }
        rows.push(json!({"name":"unrelated"}));
        assert!(bundled_plugins_current(&rows, &dir, version)?);
        assert!(!bundled_plugins_current(&rows, &dir, "0.118.0")?);
        assert!(!bundled_plugins_current(&rows[1..], &dir, version)?);
        let other = plugin(root.path(), "polars");
        fs::write(&other, [])?;
        rows[0]["filename"] = json!(other);
        assert!(!bundled_plugins_current(&rows, &dir, version)?);
        rows.push(rows[0].clone());
        assert!(bundled_plugins_current(&rows, &dir, version).is_err());
        Ok(())
    }
}
