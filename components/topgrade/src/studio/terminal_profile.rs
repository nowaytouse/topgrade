//! Native managed-profile operations that keep terminal authorization semantics.
use super::{gradle, headsync, npm_guard, preview, rolling, skills_profile, sqlite, xcode};
use crate::{command::CommandExt, execution_context::RunType, maintenance::tool_updates::ToolUpdate};
use color_eyre::eyre::{Result, WrapErr, bail, ensure};
use serde::Deserialize;
use std::{collections::BTreeSet, io::Write, path::Path, time::Duration};

const MAS: &str = "/opt/homebrew/bin/mas";
// Krita's Mac App Store listing, linked from https://krita.org/en/download/.
const KRITA_ADAM_ID: u64 = 1_594_607_976;

pub(crate) fn run_verified_mas(mode: RunType, krita_updates: bool) -> Result<()> {
    mas_verified(Path::new(MAS), mode, krita_updates)
}

pub(super) fn run(id: &str, mode: RunType, skipped: &[ToolUpdate]) -> Result<()> {
    // The nested Homebrew update must finish recovery and other formulae even
    // when LLVM HEAD is excluded. The dry path does not inspect installed kegs.
    if id == "brew_headsync" {
        if mode.dry() {
            println!("Dry running: {id}");
            if ToolUpdate::LlvmHead.skipped(skipped) {
                println!("Would skip llvm_head (configured in skip_tool_updates)");
            }
            return Ok(());
        }
        return headsync::run(headsync::Mode::Upgrade, skipped);
    }
    if id == "gradle_nightly" {
        return ToolUpdate::GradleNightly
            .run_if_enabled(skipped, || {
                if mode.dry() {
                    println!("Dry running: {id}");
                    Ok(())
                } else {
                    gradle::run()
                }
            })
            .map(|_| ());
    }
    let action: fn() -> Result<()> = match id {
        "betterdisplay_preview" => preview::betterdisplay,
        "verified_cleanup" => || headsync::run(headsync::Mode::Cleanup, &[]),
        "brew_headsync_recover" => || headsync::run(headsync::Mode::Recover, &[]),
        "krita_next" => preview::krita_next,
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
            let row: MasRow = crate::strict_json::decode(line.as_bytes())
                .wrap_err_with(|| format!("Invalid MAS candidate on line {}", index + 1))?;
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

const MAS_TIMEOUT: Duration = Duration::from_secs(90);

#[derive(Debug, thiserror::Error)]
#[error("Both App Store download and transaction services disconnected from mas (XPC 4097)")]
struct CommerceKitDisconnected;

fn commercekit_disconnected(messages: &str) -> bool {
    ["com.apple.storedownloadd", "com.apple.CommerceKit.TransactionService"]
        .iter()
        .all(|service| {
            let error = format!("Error from {service} - Error Domain=NSCocoaErrorDomain Code=4097");
            messages.lines().any(|line| line.contains(&error))
        })
}

// The Homebrew launcher runs mas in a pipeline. Only inspect the live mas in
// this query's process group. A lone XPC interruption can be transient.
fn mas_disconnected(pgid: i32, elapsed: Duration) -> Result<bool> {
    let pids = super::capture(
        super::command(Path::new("/usr/bin/pgrep")).args(["-g", &pgid.to_string(), "-x", "mas"]),
        Duration::from_secs(1),
        128,
    )?;
    if !pids.status.success() {
        return Ok(false);
    }
    let pid: u32 = std::str::from_utf8(&pids.out)?.trim().parse()?;
    let predicate = format!(
        r#"processIdentifier == {pid} AND process == "mas" AND eventMessage CONTAINS "NSCocoaErrorDomain Code=4097" AND (eventMessage CONTAINS "com.apple.storedownloadd" OR eventMessage CONTAINS "com.apple.CommerceKit.TransactionService")"#
    );
    let logs = super::capture(
        super::command(Path::new("/usr/bin/log")).args([
            "show",
            "--last",
            &format!("{}s", elapsed.as_secs() + 1),
            "--style",
            "ndjson",
            "--predicate",
            &predicate,
        ]),
        Duration::from_secs(5),
        64 * 1024,
    )?;
    Ok(logs.status.success() && commercekit_disconnected(std::str::from_utf8(&logs.out)?))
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
        let mut checks = [4, 15, 45].into_iter().peekable();
        let output = super::capture_observed(
            &mut command,
            timeout,
            super::DATA_LIMIT,
            |reader, limit, _| super::bounded(reader, limit),
            |pgid, elapsed| {
                if mode == "--accurate" && checks.next_if(|&at| elapsed.as_secs() >= at).is_some() {
                    match mas_disconnected(pgid, elapsed) {
                        Ok(true) => return Err(CommerceKitDisconnected.into()),
                        Ok(false) => (),
                        Err(error) => tracing::debug!("MAS connection diagnostic unavailable: {error}"),
                    }
                }
                Ok(())
            },
        )
        .wrap_err_with(|| format!("MAS {mode} inventory could not be verified"))?;
        let stdout = std::str::from_utf8(&output.out)?;
        let stderr = std::str::from_utf8(&output.err)?;
        if mode == "--accurate" && commercekit_disconnected(stderr) {
            return Err(CommerceKitDisconnected.into());
        }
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
        crate::ctrlc::backoff(Duration::from_secs(delay));
    }
    bail!("MAS verification did not complete")
}

// The standalone step also supports older mas versions without JSON queries.
pub(crate) fn run_mas(executable: &Path, mode: RunType, krita_updates: bool) -> Result<()> {
    if mode.dry() && !krita_updates {
        return mas_verified(executable, mode, false);
    }
    if !mode.dry() {
        let crate::executor::Executor::Wet(mut command) = RunType::Wet.execute(executable) else {
            unreachable!()
        };
        let help = super::capture(command.args(["outdated", "--help"]), Duration::from_secs(5), 64 * 1024)?;
        let usage = std::str::from_utf8(&help.out)?;
        ensure!(
            help.status.success() && usage.contains("outdated"),
            "Unable to determine mas capabilities"
        );
        if usage.contains("--accurate") && usage.contains("--inaccurate") && usage.contains("--json") {
            return mas_verified(executable, mode, krita_updates);
        }
        if !krita_updates {
            return Err(crate::error::PartialStep(format!(
                "MAS: {}. Update mas to support accurate JSON queries. No upgrade attempted.",
                crate::krita_policy::FROZEN
            ))
            .into());
        }
        println!("MAS: legacy client without accurate JSON queries, using native upgrade");
    }
    mode.execute(executable).arg("upgrade").status_checked()
}

// The App Store can finish an automatic update during the accurate query.
// Read only the selected IDs. A disappeared catalog entry is not proof of installation.
fn mas_installed(executable: &Path, rows: &[MasRow]) -> Result<std::collections::BTreeMap<u64, String>> {
    #[derive(Deserialize)]
    struct Installed {
        #[serde(rename = "adamID")]
        id: u64,
        version: String,
    }
    let ids: BTreeSet<_> = rows.iter().map(|row| row.adam_id).collect();
    ensure!(!ids.is_empty(), "Missing MAS candidates");
    let crate::executor::Executor::Wet(mut command) = RunType::Wet.execute(executable) else {
        unreachable!()
    };
    let output = super::capture(
        command.args(["list", "--json"]).args(ids.iter().map(u64::to_string)),
        Duration::from_secs(10),
        super::DATA_LIMIT,
    )?;
    std::io::stderr().write_all(&output.err)?;
    ensure!(
        output.status.success(),
        "MAS installed inventory unavailable ({})",
        output.status
    );
    let mut versions = std::collections::BTreeMap::new();
    for line in std::str::from_utf8(&output.out)?.lines() {
        let app: Installed = crate::strict_json::decode(line.as_bytes())?;
        ensure!(
            ids.contains(&app.id) && !app.version.trim().is_empty() && versions.insert(app.id, app.version).is_none(),
            "Unexpected or duplicate MAS installation record"
        );
    }
    Ok(versions)
}

fn mas_disconnected_result(executable: &Path, rows: &[MasRow], after_upgrade: bool) -> Result<()> {
    ensure!(!crate::ctrlc::interrupted(), "MAS verification interrupted");
    let installed = mas_installed(executable, rows).unwrap_or_else(|error| {
        eprintln!("MAS: {error:#}");
        Default::default()
    });
    ensure!(!crate::ctrlc::interrupted(), "MAS verification interrupted");
    let mut matched = 0;
    for row in rows {
        let current = installed.get(&row.adam_id);
        if current == Some(&row.new_version) {
            matched += 1;
            println!(
                "MAS: confirmed installed target {} ({:?})",
                row.adam_id, row.new_version
            );
            continue;
        }
        println!(
            "MAS candidate {:?} ({}): {:?} -> {:?}, local readback: {:?}",
            row.name.as_deref().unwrap_or("Unknown app"),
            row.adam_id,
            row.version,
            row.new_version,
            current.map_or("unconfirmed", String::as_str)
        );
    }
    if !rows.is_empty() && matched == rows.len() && after_upgrade {
        println!("MAS: {CommerceKitDisconnected}. All accurately selected target versions verified locally.");
        return Ok(());
    }
    let preference = super::capture(
        super::command(Path::new("/usr/bin/plutil")).args([
            "-extract",
            "AutoUpdate",
            "raw",
            "/Library/Preferences/com.apple.commerce.plist",
        ]),
        Duration::from_secs(2),
        128,
    );
    let advice = match preference
        .as_ref()
        .ok()
        .filter(|p| p.status.success())
        .map(|p| p.out.trim_ascii())
    {
        Some(b"true") => "App Store automatic updates are enabled.",
        Some(b"false") => "App Store automatic updates are disabled.",
        _ => "Automatic update setting unavailable.",
    };
    let action = if after_upgrade {
        "Upgrade ran. Verify installation before retrying."
    } else {
        "No upgrade attempted."
    };
    Err(crate::error::PartialStep(format!(
        "{CommerceKitDisconnected}. {action} Local targets confirmed: {matched}/{}. {advice} Check App Store > Updates.",
        rows.len()
    )).into())
}

fn mas_verified(executable: &Path, mode: RunType, krita_updates: bool) -> Result<()> {
    if mode.dry() {
        println!("Dry running: mas_verified");
        if !krita_updates {
            println!("MAS: {}", crate::krita_policy::FROZEN);
        }
        return Ok(());
    }
    let mut rows = mas_query_at(executable, "--inaccurate", None, false, MAS_TIMEOUT).wrap_err(
        crate::error::NoAutomaticRetry("MAS inventory unavailable, no upgrade attempted".into()),
    )?;
    if rows.is_empty() {
        println!("MAS: current (inaccurate catalog found no candidates)");
        return Ok(());
    }
    // Filter before the first accurate query, including its failure/readback path.
    if !krita_updates && rows.iter().any(|row| row.adam_id == KRITA_ADAM_ID) {
        println!("MAS: {}", crate::krita_policy::FROZEN);
        rows.retain(|row| row.adam_id != KRITA_ADAM_ID);
        if rows.is_empty() {
            return Ok(());
        }
    }
    let candidates: Vec<_> = rows.iter().map(|row| row.adam_id).collect();
    // Accurate lookup can initiate a download and show an authorization dialog.
    println!(
        "MAS: verifying {} candidate(s). Check App Store for a pending dialog.",
        candidates.len()
    );
    let targets = match mas_query_at(executable, "--accurate", Some(&candidates), false, MAS_TIMEOUT) {
        Err(error) if error.downcast_ref::<CommerceKitDisconnected>().is_some() => {
            return mas_disconnected_result(executable, &rows, false);
        }
        result => result.wrap_err(crate::error::NoAutomaticRetry(
            "MAS accurate check failed before installation, check App Store before retrying".into(),
        ))?,
    };
    if targets.is_empty() {
        println!("MAS: current after accurate App Store verification");
        return Ok(());
    }
    let verified: Vec<_> = targets.iter().map(|row| row.adam_id).collect();
    println!("MAS: accurately confirmed update candidates: {verified:?}");
    std::io::stdout().flush()?;
    crate::error::run_package_batch(
        || {
            mode.execute(executable)
                .args(["upgrade", "--accurate"])
                .args(verified.iter().map(u64::to_string))
                .status_checked()?;
            Ok(())
        },
        || {
            let remaining = match mas_query_at(executable, "--accurate", Some(&verified), true, MAS_TIMEOUT) {
                Err(error) if error.downcast_ref::<CommerceKitDisconnected>().is_some() => {
                    return mas_disconnected_result(executable, &targets, true);
                }
                result => result?,
            };
            ensure!(
                remaining.is_empty(),
                "MAS exited successfully but updates remain for IDs: {:?}",
                remaining.iter().map(|row| row.adam_id).collect::<Vec<_>>()
            );
            Ok(())
        },
    )?;
    println!("MAS: verified after accurate update");
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mas_freeze_precedes_accurate_lookup_and_never_upgrades_an_empty_selection() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("mas");
        let calls = dir.path().join("calls");
        fs::write(
            &script,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo "$*" >> calls
case "$*" in
  "outdated --help") echo "mas outdated --accurate --inaccurate --json" ;;
  "outdated --inaccurate --json") cat catalog ;;
  "outdated --accurate --json 42"|"outdated --accurate --json 1594607976") cat selected ;;
  "upgrade --accurate 42"|"upgrade --accurate 1594607976") : > selected ;;
  *) exit 42 ;;
esac
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let krita = r#"{"adamID":1594607976,"name":"Localized","version":"1","newVersion":"2"}"#;
        let neighbor = r#"{"adamID":42,"name":"Krita Companion","version":"1","newVersion":"2"}"#;
        let catalog = dir.path().join("catalog");
        let selected = dir.path().join("selected");
        let fast = "outdated --inaccurate --json\n";
        fs::write(&catalog, format!("{krita}\n{neighbor}"))?;
        fs::write(&selected, neighbor)?;
        run_mas(&script, RunType::Wet, false)?;
        let check = "outdated --accurate --json 42\n";
        assert_eq!(
            fs::read_to_string(&calls)?,
            format!("outdated --help\n{fast}{check}upgrade --accurate 42\n{check}")
        );

        // Reject a client returning the protected ID for a different selection.
        fs::write(&calls, "")?;
        fs::write(&selected, krita)?;
        assert!(mas_verified(&script, RunType::Wet, false).is_err());
        assert_eq!(fs::read_to_string(&calls)?, format!("{fast}{check}"));

        fs::write(&catalog, krita)?;
        fs::write(&calls, "")?;
        mas_verified(&script, RunType::Wet, false)?;
        assert_eq!(fs::read_to_string(&calls)?, fast);
        fs::write(&calls, "")?;
        mas_verified(&script, RunType::Wet, true)?;
        let check = "outdated --accurate --json 1594607976\n";
        assert_eq!(
            fs::read_to_string(&calls)?,
            format!("{fast}{check}upgrade --accurate 1594607976\n{check}")
        );
        Ok(())
    }

    #[test]
    fn legacy_mas_never_falls_back_to_a_bulk_upgrade_while_frozen() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("mas");
        let calls = dir.path().join("calls");
        fs::write(
            &script,
            "#!/bin/sh\ncd \"$(dirname \"$0\")\" || exit 1\necho \"$@\" >> calls\necho 'mas outdated'\n",
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let error = run_mas(&script, RunType::Wet, false).unwrap_err();
        assert!(error.downcast_ref::<crate::error::PartialStep>().is_some());
        assert_eq!(fs::read_to_string(&calls)?, "outdated --help\n");
        run_mas(&script, RunType::Wet, true)?;
        assert_eq!(
            fs::read_to_string(&calls)?,
            "outdated --help\noutdated --help\nupgrade\n"
        );
        Ok(())
    }

    #[test]
    fn disconnected_mas_does_not_upgrade_and_recovers_on_the_next_run() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("mas");
        fs::write(
            &script,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo "$@" >> calls
case "$*" in
  "outdated --help") echo "mas outdated --accurate --inaccurate --json" ;;
  "outdated --inaccurate --json") cat candidates ;;
  "outdated --accurate --json 42")
    if [ -f disconnected ]; then
      cat candidates
      for svc in com.apple.storedownloadd com.apple.CommerceKit.TransactionService; do
        echo "Error from $svc - Error Domain=NSCocoaErrorDomain Code=4097" >&2
      done
      exit "$(cat disconnected)"
    fi
    cat candidates ;;
  "list --json 42") echo '{"adamID":42,"version":"1"}' ;;
  "upgrade --accurate 42") : > candidates ;;
  *) exit 42 ;;
esac
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let calls = dir.path().join("calls");
        let disconnected = dir.path().join("disconnected");
        fs::write(&disconnected, "1")?;
        fs::write(
            dir.path().join("candidates"),
            r#"{"adamID":42,"name":"Example","version":"1","newVersion":"2"}"#,
        )?;
        run_mas(&script, RunType::Dry, false)?;
        assert!(!calls.exists());
        let error = run_mas(&script, RunType::Wet, false).unwrap_err();
        assert!(error.downcast_ref::<crate::error::PartialStep>().is_some(), "{error:#}");
        let probe = "outdated --help\noutdated --inaccurate --json\noutdated --accurate --json 42\n";
        assert_eq!(fs::read_to_string(&calls)?, format!("{probe}list --json 42\n"));
        assert!(error.to_string().contains("0/1"));
        // A successful exit cannot turn a failed check's partial stdout into an upgrade.
        fs::write(&disconnected, "0")?;
        let error = mas_verified(&script, RunType::Wet, false).unwrap_err();
        assert!(error.downcast_ref::<crate::error::PartialStep>().is_some());
        assert_eq!(
            fs::read_to_string(&calls)?,
            format!(
                "{probe}list --json 42\noutdated --inaccurate --json\noutdated --accurate --json 42\nlist --json 42\n"
            )
        );
        fs::write(&calls, "")?;
        fs::remove_file(disconnected)?;
        run_mas(&script, RunType::Wet, false)?;
        mas_verified(&script, RunType::Wet, false)?;
        assert_eq!(
            fs::read_to_string(&calls)?,
            format!("{probe}upgrade --accurate 42\noutdated --accurate --json 42\noutdated --inaccurate --json\n")
        );
        Ok(())
    }

    #[test]
    fn disconnected_readback_requires_every_exact_target_and_never_replays_install() -> Result<()> {
        use std::{fs, os::unix::fs::PermissionsExt};
        let dir = tempfile::tempdir()?;
        let script = dir.path().join("mas");
        fs::write(
            &script,
            r#"#!/bin/sh
cd "$(dirname "$0")" || exit 1
echo "$@" >> calls
case "$*" in
  "outdated --inaccurate --json") cat candidates ;;
  "outdated --accurate --json 42 43")
    if [ ! -e upgraded ]; then cat candidates; exit 0; fi
    for svc in com.apple.storedownloadd com.apple.CommerceKit.TransactionService; do
      echo "Error from $svc - Error Domain=NSCocoaErrorDomain Code=4097" >&2
    done
    exit 1 ;;
  "upgrade --accurate 42 43") touch upgraded ;;
  "list --json 42 43") cat installed; exit "$(cat status)" ;;
  *) exit 42 ;;
esac
"#,
        )?;
        fs::set_permissions(&script, fs::Permissions::from_mode(0o700))?;
        let candidates = r#"{"adamID":42,"version":"1","newVersion":"2"}
{"adamID":43,"version":"2","newVersion":"3"}"#;
        let rows = mas_rows(candidates, None)?;
        let first = r#"{"adamID":42,"version":"2"}"#;
        let both = format!("{first}\n{}", r#"{"adamID":43,"version":"3"}"#);
        fs::write(dir.path().join("candidates"), candidates)?;
        let installed = dir.path().join("installed");
        let status = dir.path().join("status");
        fs::write(&status, "0")?;
        fs::write(&installed, &both)?;
        mas_verified(&script, RunType::Wet, false)?;
        assert_eq!(
            fs::read_to_string(dir.path().join("calls"))?,
            "outdated --inaccurate --json\noutdated --accurate --json 42 43\nupgrade --accurate 42 43\noutdated --accurate --json 42 43\nlist --json 42 43\n"
        );
        assert!(mas_disconnected_result(&script, &rows, false).is_err());
        for bad in [
            first.to_owned(),
            both.replace("43", "44"),
            both.replace("43", "42"),
            both.replace("\"3\"", "\"2\""),
            "invalid".into(),
        ] {
            fs::write(&installed, bad)?;
            let error = mas_disconnected_result(&script, &rows, true).unwrap_err();
            assert!(error.downcast_ref::<crate::error::PartialStep>().is_some());
        }
        fs::write(&installed, both)?;
        fs::write(status, "1")?;
        assert!(mas_disconnected_result(&script, &rows, true).is_err());
        Ok(())
    }

    #[test]
    fn one_interruption_or_an_unrelated_error_is_not_a_commercekit_outage() {
        let download = "Error from com.apple.storedownloadd - Error Domain=NSCocoaErrorDomain Code=4097";
        let purchase =
            "Error from com.apple.CommerceKit.TransactionService - Error Domain=NSCocoaErrorDomain Code=4097";
        assert!(!commercekit_disconnected(download));
        assert!(!commercekit_disconnected(&format!("{download}\n{download}")));
        assert!(!commercekit_disconnected(&format!(
            "{download}\n{}",
            purchase.replace("4097", "4099")
        )));
        assert!(commercekit_disconnected(&format!("{download}\n{purchase}")));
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
