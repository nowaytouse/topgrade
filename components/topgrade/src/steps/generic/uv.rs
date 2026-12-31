//! Per-tool verification for uv, shared by all CLI platforms.
use std::{collections::BTreeMap, env, path::Path};

use color_eyre::eyre::{Context, Result, bail, ensure};
use semver::Version;

use crate::{
    command::{CommandExt as _, display_output},
    ctrlc,
    error::{DryRun, NoAutomaticRetry, PartialStep},
    execution_context::{ExecutionContext, RunType},
    executor::ExecutorOutput,
    step::Step,
    terminal::print_separator,
    utils::require,
};

pub fn run_uv(ctx: &ExecutionContext) -> Result<()> {
    let exe = require("uv")?;
    print_separator("uv");
    let mode = ctx.run_type();
    let info = mode.execute(&exe).always().arg("--version").output_checked_utf8()?;
    let version = info
        .stdout
        .strip_prefix("uv ")
        .and_then(|text| text.split_whitespace().next())
        .and_then(|s| Version::parse(s).ok())
        .ok_or_else(|| color_eyre::eyre::eyre!("Unexpected uv version"))?;
    // Once an update may have run, never replay the entire group automatically.
    update(ctx, &exe, &version).wrap_err(NoAutomaticRetry("uv maintenance did not complete".into()))
}

fn update(ctx: &ExecutionContext, exe: &Path, version: &Version) -> Result<()> {
    let mode = ctx.run_type();
    ctrlc::check()?;
    // Older releases expose 'self' only when compiled with self-update.
    if *version < Version::new(0, 4, 25) {
        if mode
            .execute(exe)
            .always()
            .args(["self", "--help"])
            .output_checked()
            .is_ok()
        {
            ctrlc::check()?;
            mode.execute(exe).args(["self", "update"]).status_checked()?;
        }
    } else {
        let ExecutorOutput::Wet(out) = mode
            .execute(exe)
            .args(["self", "update"])
            .bounded_output(std::time::Duration::MAX)?
        else {
            return Err(DryRun().into());
        };
        let msg = String::from_utf8_lossy(&out.stderr);
        if !msg.contains("uv was installed through an external package manager")
            && !msg.contains(
                "Self-update is only available for uv binaries installed via the standalone installation scripts.",
            )
        {
            display_output(&out)?;
            ensure!(out.status.success(), "uv self update failed");
        }
    }
    if mode.dry() {
        return Err(DryRun().into());
    }
    upgrade_tools(mode, exe, ctx.config().auto_retry(Step::Uv, "uv") > 0)?;
    if *version >= Version::new(0, 10, 0) {
        ctrlc::check()?;
        mode.execute(exe).args(["python", "upgrade"]).status_checked()?;
    }
    if ctx.config().cleanup() {
        ctrlc::check()?;
        mode.execute(exe)
            .args(["cache", "prune"])
            .arg_if(ctx.config().uv_cache_force(), "--force")
            .status_checked()?;
    }
    Ok(())
}

type Tools = BTreeMap<String, String>;

fn parse_inventory(stdout: &str, stderr: &str) -> Result<Tools> {
    // uv can skip broken tool environments, warn, then exit successfully.
    if studio_core::uv::explicit_empty(stdout, stderr) {
        return Ok(Tools::new());
    }
    ensure!(
        stderr.trim().is_empty(),
        "uv tool list emitted diagnostics; check tool environments"
    );
    let tools = studio_core::uv::parse_tools(stdout).map_err(|error| color_eyre::eyre::eyre!(error))?;
    ensure!(!tools.is_empty(), "Empty uv tool inventory without confirmation");
    Ok(tools)
}

fn inventory(mode: RunType, exe: &Path) -> Result<Tools> {
    ctrlc::check()?;
    let ExecutorOutput::Wet(out) = mode
        .execute(exe)
        .env("UV_COLOR", "never")
        .env("UV_OFFLINE", "1")
        .args(["tool", "list"])
        .bounded_output(std::time::Duration::from_secs(30))?
    else {
        return Err(DryRun().into());
    };
    ensure!(out.status.success(), "Cannot inspect uv tools ({})", out.status);
    parse_inventory(std::str::from_utf8(&out.stdout)?, std::str::from_utf8(&out.stderr)?)
}

fn transient(stderr: &[u8]) -> bool {
    let msg = String::from_utf8_lossy(stderr).to_ascii_lowercase();
    // A package name such as pytest-timeout or a UV_HTTP_TIMEOUT setting is
    // not evidence of a transient error.
    if crate::runner::transport_retry_blocked(&msg) {
        return false;
    }
    msg.lines().any(|line| {
        [
            "timed out",
            "connection reset by peer",
            "connection was reset",
            "gateway timeout",
        ]
        .iter()
        .any(|s| line.contains(s))
            || matches!(line.trim(), "timeout" | "error: timeout" | "caused by: timeout")
    })
}

fn upgrade_tools(mode: RunType, exe: &Path, retry: bool) -> Result<()> {
    let before = inventory(mode, exe)?;
    if before.is_empty() {
        println!("No uv tools installed");
        return Ok(());
    }
    let mut failed = BTreeMap::new();
    for (name, version) in &before {
        let mut can_retry = retry;
        loop {
            ensure!(!ctrlc::interrupted(), "uv update interrupted");
            let ExecutorOutput::Wet(out) = mode
                .execute(exe)
                .env_if(
                    env::var_os("UV_CONCURRENT_DOWNLOADS").is_none(),
                    "UV_CONCURRENT_DOWNLOADS",
                    "4",
                )
                .env_if(env::var_os("UV_HTTP_TIMEOUT").is_none(), "UV_HTTP_TIMEOUT", "60")
                .args(["tool", "upgrade", name])
                .bounded_output(std::time::Duration::MAX)?
            else {
                return Err(DryRun().into());
            };
            ensure!(
                !ctrlc::interrupted() && out.status.code().is_some(),
                "uv update interrupted during {name}"
            );
            if out.status.success() {
                break;
            }
            let network = transient(&out.stderr)
                && !crate::runner::transport_retry_blocked(&String::from_utf8_lossy(&out.stdout));
            if crate::runner::retry_unchanged(&mut can_retry, network, || {
                let observed = inventory(mode, exe)?;
                ensure!(
                    observed.keys().eq(before.keys()),
                    "uv tool inventory changed before retry"
                );
                Ok(observed.get(name) == Some(version))
            })? {
                eprintln!("Transient uv failure for {name}, retrying this tool once");
                continue;
            }
            let cause = if network { "network failure" } else { "upgrade failed" };
            failed.insert(name, format!("{name} ({cause}, {})", out.status));
            break;
        }
    }
    let after = inventory(mode, exe)?;
    ensure!(
        before.keys().eq(after.keys()),
        "uv tool inventory changed unexpectedly; inspect 'uv tool list'"
    );
    for (name, version) in &before {
        let state = if failed.contains_key(name) {
            "FAILED"
        } else {
            crate::summary::verified(name, version, &after[name]);
            "VERIFIED"
        };
        println!("{state} {name} {version} -> {}", after[name]);
    }
    if !failed.is_empty() {
        let summary = format!(
            "uv tools not verified: {}. Check with 'uv tool list'",
            failed.values().cloned().collect::<Vec<_>>().join(", ")
        );
        if failed.len() == before.len() {
            bail!(summary);
        }
        return Err(PartialStep(summary).into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn retry_requires_a_network_error() {
        for text in [
            "operation timed out",
            "Caused by: timeout",
            "Connection reset by peer",
            "504 Gateway Timeout",
        ] {
            assert!(transient(text.as_bytes()), "{text}");
        }
        for text in [
            "error: failed to upgrade pytest-timeout",
            "invalid UV_HTTP_TIMEOUT",
            "authentication timed out",
            "Permission denied after connection was reset",
            "operation timed out\ncancelled",
            "certificate verification failed\nerror: timeout",
            "checksum mismatch\nconnection reset by peer",
        ] {
            assert!(!transient(text.as_bytes()), "{text}");
        }
    }

    #[test]
    fn inventory_keeps_only_tools_and_requires_explicit_empty_output() {
        let rows = "example-task v1!2.0+cpu\r\n- example.exe\r\nother v1.2b1\r\n";
        let list = parse_inventory(rows, "").unwrap();
        assert_eq!(list.len(), 2);
        assert_eq!(list["example-task"], "1!2.0+cpu");
        assert!(parse_inventory("", "No tools installed\n").unwrap().is_empty());
        for invalid in [
            "",
            "- stray",
            "--all v1.0",
            "tool v1\nbad",
            "tool v1\ntool v2",
            "project @ file:///synthetic",
            "pkg v1.2 (path)",
            "foo-bar v1.0\nFoo._BAR v1.3",
            "foo v1.0\n- ../escape",
        ] {
            assert!(parse_inventory(invalid, "").is_err(), "{invalid}");
        }
        assert!(parse_inventory(rows, "warning: malformed tool").is_err());
        assert!(parse_inventory("", "No tools installed\n\n").is_err());
    }
}
