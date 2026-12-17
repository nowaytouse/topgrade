//! Native managed-profile operations that keep terminal authorization semantics.
use super::{gradle, headsync, npm_guard, preview, rolling, skills_profile, sqlite, xcode};
use crate::{command::CommandExt, execution_context::RunType};
use color_eyre::eyre::{Result, WrapErr, bail, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, io::Write, path::Path, thread, time::Duration};

const MAS: &str = "/opt/homebrew/bin/mas";
pub(super) fn run(id: &str, mode: RunType) -> Result<()> {
    let action: fn() -> Result<()> = match id {
        "betterdisplay_preview" => preview::betterdisplay,
        "brew_headsync" => || headsync::run(headsync::Mode::Upgrade),
        "brew_headsync_recover" => || headsync::run(headsync::Mode::Recover),
        "gradle_nightly" => gradle::run,
        "krita_next" => preview::krita_next,
        "mas_verified" => mas,
        "npm_bundled_security" => npm_guard::run,
        "rolling_projects" => || rolling::run(false),
        "skills_unattended" => skills_profile::update,
        "skills_coverage" => skills_profile::coverage,
        "sqlite_trunk" => || sqlite::run(false),
        "sqlite_python_trunk" => || sqlite::run(true),
        "tourbox_beta" => preview::tourbox_beta,
        "xcode_select_beta" => xcode::run,
        "xcode_beta_install" => || preview::xcode_beta(false),
        "xcode_beta_check" => || preview::xcode_beta(true),
        _ => bail!("Unknown native profile operation: {id}"),
    };
    if mode.dry() {
        println!("Dry running: {id}");
        if id == "rolling_projects" {
            return rolling::run(true);
        }
        return Ok(());
    }
    action()
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct MasRow {
    name: Option<String>,
    #[serde(rename = "adamID")]
    adam_id: u64,
    version: String,
    new_version: String,
}

fn mas_rows(stdout: &str, allowed: Option<&BTreeSet<u64>>) -> Result<Vec<MasRow>> {
    let mut seen = BTreeSet::new();
    stdout
        .lines()
        .enumerate()
        .map(|(index, line)| {
            let row: MasRow =
                serde_json::from_str(line).wrap_err_with(|| format!("Invalid MAS candidate on line {}", index + 1))?;
            ensure!(
                row.adam_id > 0 && seen.insert(row.adam_id),
                "Invalid or duplicate MAS candidate ID"
            );
            ensure!(
                !row.version.trim().is_empty() && !row.new_version.trim().is_empty() && row.version != row.new_version,
                "Invalid MAS candidate versions for {}",
                row.adam_id
            );
            ensure!(
                allowed.is_none_or(|ids| ids.contains(&row.adam_id)),
                "Unselected MAS candidate {}",
                row.adam_id
            );
            Ok(row)
        })
        .collect()
}

fn mas_lookup_pending(status: Option<i32>, stdout: &str, stderr: &str, ids: &BTreeSet<u64>) -> bool {
    status == Some(1)
        && stdout.is_empty()
        && stderr
            .trim_end_matches(['\r', '\n'])
            .strip_prefix("Error: No installed apps with ADAM ID ")
            .and_then(|id| id.parse().ok())
            .is_some_and(|id| ids.contains(&id))
}

fn mas_query(mode: &str, ids: Option<&[u64]>, after_upgrade: bool) -> Result<Vec<u64>> {
    Ok(
        mas_query_at(Path::new(MAS), mode, ids, after_upgrade, Duration::from_secs(90))?
            .into_iter()
            .map(|row| row.adam_id)
            .collect(),
    )
}

fn mas_query_at(
    executable: &Path,
    mode: &str,
    ids: Option<&[u64]>,
    after_upgrade: bool,
    timeout: Duration,
) -> Result<Vec<MasRow>> {
    let allowed = ids.map(|ids| ids.iter().copied().collect::<BTreeSet<_>>());
    let delays = if after_upgrade { &[1, 2, 4, 8][..] } else { &[] };
    for attempt in 0..=delays.len() {
        ensure!(!crate::ctrlc::interrupted(), "MAS verification interrupted");
        let crate::executor::Executor::Wet(mut command) = RunType::Wet.execute(executable) else {
            bail!("MAS query requires a live executor");
        };
        command
            .args(["outdated", mode, "--json"])
            .args(ids.into_iter().flatten().map(u64::to_string));
        let output = super::capture(&mut command, timeout, super::DATA_LIMIT)
            .wrap_err_with(|| format!("MAS {mode} inventory could not be verified"))?;
        let stdout = std::str::from_utf8(&output.out)?;
        let stderr = std::str::from_utf8(&output.err)?;
        if output.status.success() {
            std::io::stderr().write_all(&output.err)?;
            return mas_rows(stdout, allowed.as_ref());
        }
        ensure!(
            attempt < delays.len()
                && allowed
                    .as_ref()
                    .is_some_and(|allowed| { mas_lookup_pending(output.status.code(), stdout, stderr, allowed) }),
            "MAS {mode} inventory failed ({}): {stderr}",
            output.status
        );
        let delay = delays[attempt];
        println!("MAS: App Store inventory has not caught up; checking again in {delay}s");
        thread::sleep(Duration::from_secs(delay));
    }
    bail!("MAS verification did not complete")
}

// On this build the two CommerceKit services require "anchor apple".
// mas 7 waits for a callback after the XPC rejection (4097). Even an
// inaccurate upgrade still needs the rejected purchase service.
pub(crate) fn mas_catalog_fallback(executable: &Path) -> Result<bool> {
    let crate::executor::Executor::Wet(mut command) = RunType::Wet.execute(executable) else {
        bail!("MAS configuration requires a live executor");
    };
    let config = super::capture(command.args(["config", "--json"]), Duration::from_secs(5), 64 * 1024)?;
    // Older mas releases do not support config --json.
    if !config.status.success() {
        return Ok(false);
    }
    let info: serde_json::Value = serde_json::from_slice(&config.out)?;
    if info["macos"] != "27.4 (26D5036g)" || !matches!(info["mas"].as_str(), Some("7.0.0" | "7.0.0+")) {
        return Ok(false);
    }
    let rows = mas_query_at(executable, "--inaccurate", None, false, Duration::from_secs(90))
        .wrap_err(crate::error::NoAutomaticRetry("MAS catalog query failed".into()))?;
    if rows.is_empty() {
        println!("MAS: no catalog candidates (CommerceKit verification unavailable)");
        return Ok(true);
    }
    for row in &rows {
        println!(
            "MAS candidate {:?} ({}): {:?} -> {:?}",
            row.name.as_deref().unwrap_or("Unknown app"),
            row.adam_id,
            row.version,
            row.new_version
        );
    }
    Err(crate::error::PartialStep(format!(
        "macOS 27.4 (26D5036g) rejects mas 7.0.0 via CommerceKit signing checks. Check {} candidate(s) in App Store > Updates. No installation attempted.",
        rows.len()
    )).into())
}

fn mas() -> Result<()> {
    if mas_catalog_fallback(Path::new(MAS))? {
        return Ok(());
    }
    let candidates = mas_query("--inaccurate", None, false).wrap_err(crate::error::NoAutomaticRetry(
        "MAS inventory unavailable; no upgrade attempted".into(),
    ))?;
    if candidates.is_empty() {
        println!("MAS: current (inaccurate catalog found no candidates)");
        return Ok(());
    }
    // Accurate lookup can initiate a download and show an authorization dialog.
    println!(
        "MAS: verifying {} candidate(s). Check App Store for a pending dialog.",
        candidates.len()
    );
    let verified = mas_query("--accurate", Some(&candidates), false).wrap_err(crate::error::NoAutomaticRetry(
        "MAS accurate check failed before installation; check App Store before retrying".into(),
    ))?;
    if verified.is_empty() {
        println!("MAS: current after accurate App Store verification");
        return Ok(());
    }
    println!("MAS: accurately confirmed update candidates: {verified:?}");
    std::io::stdout().flush()?;
    crate::error::run_package_batch(
        || {
            RunType::Wet
                .execute(Path::new(MAS))
                .args(["upgrade", "--accurate"])
                .args(verified.iter().map(u64::to_string))
                .status_checked()?;
            Ok(())
        },
        || {
            let remaining = mas_query("--accurate", Some(&verified), true)?;
            ensure!(
                remaining.is_empty(),
                "MAS exited successfully but these updates remain: {remaining:?}"
            );
            Ok(())
        },
    )?;
    println!("MAS: verified current after accurate update");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejected_commercekit_never_starts_a_purchase_or_accurate_probe() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};

        let dir = tempfile::tempdir()?;
        let script = dir.path().join("mas");
        fs::write(
            &script,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo "$@" >> calls
case "$*" in
  "config --json") cat config ;;
  "outdated --inaccurate --json") cat candidates ;;
  *) exit 42 ;;
esac
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let config = dir.path().join("config");
        let candidates = dir.path().join("candidates");
        fs::write(&config, r#"{"mas":"7.0.0+","macos":"27.4 (26D5036g)"}"#)?;
        fs::write(
            &candidates,
            r#"{"adamID":42,"name":"Example","version":"1","newVersion":"2"}"#,
        )?;
        let error = mas_catalog_fallback(&script).unwrap_err();
        assert!(error.downcast_ref::<crate::error::PartialStep>().is_some());
        fs::write(&candidates, "")?;
        assert!(mas_catalog_fallback(&script)?);
        fs::write(&config, r#"{"mas":"7.0.1","macos":"27.4 (26D5036g)"}"#)?;
        assert!(!mas_catalog_fallback(&script)?);
        fs::write(&config, r#"{"mas":"7.0.0+","macos":"27.4 (other)"}"#)?;
        assert!(!mas_catalog_fallback(&script)?);
        assert_eq!(
            fs::read_to_string(dir.path().join("calls"))?,
            "config --json\noutdated --inaccurate --json\nconfig --json\noutdated --inaccurate --json\nconfig --json\nconfig --json\n"
        );
        Ok(())
    }

    #[test]
    fn stalled_mas_pipeline_is_reaped_without_replaying_or_accepting_partial_output() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};

        let dir = tempfile::tempdir()?;
        let script = dir.path().join("mas");
        fs::write(
            &script,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo "$@" >> calls
echo '{"adamID":42,"version":"1","newVersion":"2"}'
sleep 30 &
echo $! > pid
wait
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let error = mas_query_at(&script, "--accurate", Some(&[42]), true, Duration::from_secs(1)).unwrap_err();
        assert!(format!("{error:#}").contains("MAS --accurate"), "{error:#}");
        assert!(format!("{error:#}").contains("timed out"), "{error:#}");
        assert_eq!(
            fs::read_to_string(dir.path().join("calls"))?,
            "outdated --accurate --json 42\n"
        );
        let pid = fs::read_to_string(dir.path().join("pid"))?.trim().parse()?;
        assert_eq!(
            nix::sys::signal::kill(nix::unistd::Pid::from_raw(pid), None),
            Err(nix::errno::Errno::ESRCH)
        );
        Ok(())
    }

    #[test]
    fn mas_rejects_duplicate_equal_and_unselected_candidates() {
        let line = r#"{"adamID":42,"version":"1","newVersion":"2"}"#;
        assert_eq!(mas_rows(line, Some(&BTreeSet::from([42]))).unwrap()[0].adam_id, 42);
        assert!(mas_rows(line, Some(&BTreeSet::from([43]))).is_err());
        assert!(mas_rows(&format!("{line}\n{line}"), None).is_err());
        assert!(mas_rows(&line.replace("\"2\"", "\"1\""), None).is_err());
        assert!(mas_rows(&line.replace("42", "true"), None).is_err());
    }

    #[test]
    fn mas_lookup_retry_requires_the_exact_requested_id_and_error() {
        let ids = BTreeSet::from([42, 43]);
        let missing = "Error: No installed apps with ADAM ID 42\n";
        assert!(mas_lookup_pending(Some(1), "", missing, &ids));
        assert!(!mas_lookup_pending(Some(2), "", missing, &ids));
        assert!(!mas_lookup_pending(Some(1), "{}", missing, &ids));
        assert!(!mas_lookup_pending(Some(1), "", &missing.replace("42", "44"), &ids));
        assert!(!mas_lookup_pending(
            Some(1),
            "",
            &format!("{missing}Network error"),
            &ids
        ));
    }
}
