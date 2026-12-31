use std::io::Write;
use std::path::Path;
use std::process::Output;

use color_eyre::eyre::{Context, Result, bail};
use serde::Deserialize;

use crate::error::{DeferredStep, PartialStep, TopgradeError};
use crate::execution_context::{ExecutionContext, RunType};
use crate::executor::ExecutorOutput;

pub(super) use studio_core::winget::UPDATE_NOT_APPLICABLE;
use studio_core::winget::{NO_APPLICATIONS_FOUND, Source, listed, table_separator};

// A user-scoped portable installer rejects an elevated WinGet process.
fn upgrade_scopes(use_sudo: bool) -> &'static [Option<&'static str>] {
    if use_sudo {
        &[Some("user"), Some("machine")]
    } else {
        &[None]
    }
}

pub(super) fn upgrade_packages(ctx: &ExecutionContext, winget: &Path) -> Result<()> {
    // A bulk operation cannot exclude a package or prove which scope or
    // channel its installer will replace. Check the same unscoped inventory
    // before either user or elevated package writes. Do not change pins.
    guard_candidates(!ctx.config().krita_updates(), |args| {
        ctx.execute(winget).args(args).output()
    })?;
    for &scope in upgrade_scopes(ctx.config().winget_use_sudo()) {
        let mut command = if scope == Some("machine") {
            ctx.require_sudo()?.execute(ctx, winget)?
        } else {
            ctx.execute(winget)
        };
        command.args(["upgrade", "--all"]);
        if let Some(scope) = scope {
            command.args(["--scope", scope]);
        }
        command.arg_if(ctx.config().winget_silent_install(), "--silent");
        command.status_checked_with_codes(&[UPDATE_NOT_APPLICABLE as i32, NO_APPLICATIONS_FOUND as i32])?;
    }
    Ok(())
}

fn guard_candidates(freeze_krita: bool, mut query: impl FnMut(&[&str]) -> Result<ExecutorOutput>) -> Result<()> {
    if freeze_krita {
        let ExecutorOutput::Wet(output) = query(&[
            "list",
            "--name",
            "Krita",
            "--upgrade-available",
            "--disable-interactivity",
        ])?
        else {
            println!("Would check frozen Krita and review-only WinGet packages before any package upgrades");
            return Ok(());
        };
        require_no_krita_candidate(&output)?;
    }
    // These identities need independent migration decisions. A matching
    // UpgradeCode cannot establish the installed Epic channel. Miniforge
    // user and machine upgrades can deny or remove a prior installation.
    for (id, reason) in [
        (
            "CondaForge.Miniforge3",
            "review user and machine scope and migration before replacing the installation",
        ),
        (
            "EpicGames.EpicGamesLauncher",
            "confirm the installed and target launcher channels before upgrading",
        ),
    ] {
        let ExecutorOutput::Wet(output) = query(&[
            "list",
            "--id",
            id,
            "--exact",
            "--upgrade-available",
            "--disable-interactivity",
        ])?
        else {
            println!("Would check review-only WinGet packages before any package upgrades");
            return Ok(());
        };
        require_no_candidate(&output, id, reason)?;
    }
    Ok(())
}

// WinGet NoInstalledPackageFound, UpdateNotApplicable and UpdateNoPackagesFound
// (microsoft/winget-cli, Localization/Resources and the en-us winget.resw).
fn negative_probe(message: &str) -> bool {
    matches!(
        message,
        "No installed package found matching input criteria."
            | "No applicable upgrade found."
            | "No available upgrade found."
            | "没有可用的升级。"
            | "找不到与输入条件匹配的已安装程序包。"
            | "找不到适用的升级。"
            | "找不到可用的升级。"
            | "未找到符合輸入條件的已安裝套件。"
            | "找不到適用的升級。"
            | "找不到可用的升級。"
            | "入力条件に一致するインストール済みのパッケージが見つかりませんでした。"
            | "適用可能なアップグレードは見つかりませんでした。"
            | "利用可能なアップグレードが見つかりませんでした。"
    )
}

fn require_no_krita_candidate(output: &Output) -> Result<()> {
    require_no_candidate(output, "Krita", "Krita updates are frozen")
}

fn require_no_candidate(output: &Output, id: &str, reason: &str) -> Result<()> {
    let no_match = matches!(
        output.status.code().map(|v| v as u32),
        Some(NO_APPLICATIONS_FOUND | UPDATE_NOT_APPLICABLE)
    );
    if !output.status.success() && !no_match {
        return Err(crate::command::output_error(
            output,
            &format!("winget list (preflight for {id})"),
        ));
    }
    if !output.stderr.is_empty() {
        bail!("WinGet could not check {id} without source diagnostics; bulk upgrade deferred");
    }
    // Exit 0 alone might also mean a localized source warning. Accept only
    // an identified negative answer or a clean no-match HRESULT.
    let text = super::decode_text(&output.stdout);
    let plain = console::strip_ansi_codes(&text);
    if !(no_match && plain.trim().is_empty() || negative_probe(plain.trim())) {
        return Err(DeferredStep(format!(
            "WinGet could not exclude a pending {id} upgrade. Batch deferred without changing pins. {reason}."
        ))
        .into());
    }
    Ok(())
}

pub(super) fn verify_after_upgrade(ctx: &ExecutionContext, winget: &Path) -> Result<()> {
    verify_with_run_type(ctx.run_type(), winget, ctx.config().verbose())
}

pub(super) fn verify_exact_after_upgrade(ctx: &ExecutionContext, winget: &Path, id: &str) -> Result<()> {
    verify_exact_with_run_type(ctx.run_type(), winget, id)
}

fn verify_exact_with_run_type(run_type: RunType, winget: &Path, id: &str) -> Result<()> {
    let command = format!("winget list --id {id} --exact --source winget");
    let mut query = run_type.execute(winget);
    query.args(Source::Community.exact(id, false));
    let ExecutorOutput::Wet(installed) = query.output()? else {
        return Ok(());
    };
    std::io::stderr().lock().write_all(&installed.stderr)?;
    verify_installed(&installed, id, &command)?;
    // An empty upgrade-filtered list is meaningful only after confirming installation.
    let ExecutorOutput::Wet(pending) = query.arg("--upgrade-available").output()? else {
        unreachable!("a dry run returns before checking upgrades")
    };
    std::io::stderr().lock().write_all(&pending.stderr)?;
    match verify_query_output(&pending, &format!("{command} --upgrade-available")) {
        Ok(QueryEvidence::Clear) => {}
        Ok(QueryEvidence::Unverified) => {
            return Err(PartialStep(format!("WinGet could not verify remaining upgrades for {id}")).into());
        }
        Err(error) => {
            std::io::stdout().lock().write_all(&pending.stdout)?;
            return Err(error);
        }
    }
    println!("{id} is installed and WinGet lists no available upgrade.");
    Ok(())
}

fn verify_with_run_type(run_type: RunType, winget: &Path, verbose: bool) -> Result<()> {
    // A composite query can hide one failed source behind another source's
    // successful result. Inventory sources as JSON, then query each implicit
    // source separately. Explicit sources remain outside the default scope.
    // Ordinary executors ensure dry runs do not start these extra processes.
    let ExecutorOutput::Wet(inventory) = run_type.execute(winget).args(["source", "export"]).output()? else {
        return Ok(());
    };
    std::io::stderr().lock().write_all(&inventory.stderr)?;
    if !inventory.status.success() {
        return Err(TopgradeError::ProcessFailedWithOutput(
            "winget source export (verification)".into(),
            inventory.status,
            String::from_utf8_lossy(&inventory.stderr).into_owned(),
        )
        .into());
    }
    let sources = parse_sources(&inventory.stdout)?;
    verify_sources(&sources, !inventory.stderr.is_empty(), |name| {
        let ExecutorOutput::Wet(output) = run_type
            .execute(winget)
            .args(["upgrade", "--source", name, "--disable-interactivity"])
            .output()?
        else {
            unreachable!("a dry run returns before source verification")
        };
        if let Some(count) = unknown_version_notice(&output).filter(|_| !verbose) {
            println!(
                "No applicable upgrades. {count} unknown version(s) excluded. Review with: winget list --upgrade-available --include-unknown"
            );
        } else {
            crate::command::display_output(&output)?;
        }
        Ok(output)
    })
}

// Presentation only. Keep the original query for verification and never feed
// --include-unknown to an installer: an unknown version is not proof of an upgrade.
fn unknown_version_notice(output: &Output) -> Option<u32> {
    if !output.status.success() || !output.stderr.is_empty() {
        return None;
    }
    let mut lines = std::str::from_utf8(&output.stdout).ok()?.lines();
    if lines.next()? != "No installed package found matching input criteria." {
        return None;
    }
    let count = lines
        .next()?
        .strip_suffix(
            " package(s) have version numbers that cannot be determined. Use --include-unknown to see all results.",
        )?
        .parse::<u32>()
        .ok()?;
    (count > 0 && lines.next().is_none()).then_some(count)
}

#[derive(Deserialize)]
struct WinGetSource {
    #[serde(rename = "Name")]
    name: String,
    #[serde(rename = "Explicit", default)]
    explicit: bool,
}

#[derive(Deserialize)]
#[serde(untagged)]
enum SourceExport {
    Source(WinGetSource),
    Sources(Vec<WinGetSource>),
}

fn parse_sources(output: &[u8]) -> Result<Vec<WinGetSource>> {
    // WinGet emits one JSON object per source; also accept a JSON array.
    let mut sources = Vec::new();
    for item in studio_core::json::documents::<SourceExport>(output) {
        match item.wrap_err("Could not read WinGet's source inventory; upgrade verification is incomplete")? {
            SourceExport::Source(source) => sources.push(source),
            SourceExport::Sources(items) => sources.extend(items),
        }
    }
    let mut names = std::collections::HashSet::new();
    for source in &sources {
        if source.name.trim().is_empty() || !names.insert(source.name.to_lowercase()) {
            bail!("WinGet source inventory contains an empty or duplicate name; upgrade verification is incomplete");
        }
    }
    Ok(sources)
}

fn verify_sources(
    sources: &[WinGetSource],
    inventory_warning: bool,
    mut query: impl FnMut(&str) -> Result<Output>,
) -> Result<()> {
    let mut sources = sources.iter().filter(|source| !source.explicit).peekable();
    if sources.peek().is_none() {
        return Err(
            PartialStep("WinGet did not provide an implicit source to verify remaining upgrades".into()).into(),
        );
    }
    let mut pending = Vec::new();
    let mut unknown = Vec::new();
    let mut failure = None;
    for source in sources {
        println!("Checking remaining WinGet upgrades from {}", source.name);
        let command = format!(
            "winget upgrade --source {} --disable-interactivity (verification)",
            source.name
        );
        let result = query(&source.name)
            .wrap_err_with(|| command.clone())
            .and_then(|output| verify_query_output(&output, &command));
        match result {
            Ok(QueryEvidence::Clear) => {}
            Ok(QueryEvidence::Unverified) => unknown.push(source.name.as_str()),
            Err(error) if error.downcast_ref::<PartialStep>().is_some() => pending.push(source.name.as_str()),
            Err(error) if failure.is_none() => failure = Some(error),
            Err(error) => eprintln!("{error:#}"),
        }
    }
    if !unknown.is_empty() {
        crate::summary::unknown(format!(
            "WinGet exclusions or unconfirmed results from {}",
            unknown.join(", ")
        ));
    }
    if let Some(error) = failure {
        return Err(error);
    }
    if inventory_warning || !pending.is_empty() {
        let mut reasons = Vec::new();
        if inventory_warning {
            reasons.push("source inventory emitted diagnostics".to_owned());
        }
        if !pending.is_empty() {
            reasons.push(format!("pending or unverified sources: {}", pending.join(", ")));
        }
        return Err(PartialStep(format!("WinGet verification incomplete: {}", reasons.join("; "))).into());
    }
    // Keep the default-scope exit status without claiming a version change
    // or counting exclusions as Current.
    Ok(())
}

fn verify_installed(output: &Output, id: &str, command: &str) -> Result<()> {
    if !output.status.success() && output.status.code().map(|code| code as u32) != Some(NO_APPLICATIONS_FOUND) {
        return Err(crate::command::output_error(output, command));
    }
    let version = listed(
        Source::Community,
        id,
        output.status.code().unwrap_or(-1) as u32,
        &String::from_utf8_lossy(&output.stdout),
        &String::from_utf8_lossy(&output.stderr),
    );
    if let Ok(Some(package)) = version
        && package
            .version
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_digit()))
    {
        return Ok(());
    }
    Err(PartialStep(format!(
        "WinGet could not verify the installed version of {id} in its exact package list"
    ))
    .into())
}

#[derive(Debug, PartialEq, Eq)]
enum QueryEvidence {
    Clear,
    Unverified,
}

fn verify_query_output(output: &Output, command: &str) -> Result<QueryEvidence> {
    let no_candidates = matches!(
        output.status.code().map(|code| code as u32),
        Some(UPDATE_NOT_APPLICABLE | NO_APPLICATIONS_FOUND)
    );
    if !output.status.success() && !no_candidates {
        return Err(crate::command::output_error(output, command));
    }

    let stdout = String::from_utf8_lossy(&output.stdout);
    if !output.stderr.is_empty()
        || stdout.contains(['\u{fffd}', '\0'])
        || (!no_candidates && console::strip_ansi_codes(&stdout).trim().is_empty())
    {
        return Err(PartialStep("WinGet verification emitted diagnostics or incomplete output".into()).into());
    }
    if contains_upgrade_table(&output.stdout) {
        return Err(PartialStep(
            "WinGet still lists upgrade candidates after the update command. \
             The update is incomplete; review the package table above. \
             User pins and packages with unknown versions retain WinGet's default exclusions."
                .into(),
        )
        .into());
    }
    let plain = console::strip_ansi_codes(&stdout);
    if plain.lines().any(table_separator) {
        return Err(PartialStep("WinGet verification returned an incomplete table".into()).into());
    }
    // Do not promote localized exclusions, pins or an unfamiliar diagnostic
    // to evidence that all packages are current.
    if (no_candidates && plain.trim().is_empty()) || negative_probe(plain.trim()) {
        Ok(QueryEvidence::Clear)
    } else {
        Ok(QueryEvidence::Unverified)
    }
}

fn contains_upgrade_table(output: &[u8]) -> bool {
    let decoded = String::from_utf8_lossy(output);
    let plain = console::strip_ansi_codes(&decoded);
    let mut previous = "";
    for line in plain.lines() {
        let line = line.trim();
        // WinGet's candidate table uses a full-width ASCII separator below its
        // four/five column headings. Detect the layout, not translated headings,
        // warning text, package names, or localized "unknown version" labels.
        if table_separator(line) && previous.split_whitespace().count() >= 4 {
            return true;
        }
        if !line.is_empty() {
            previous = line;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::{
        NO_APPLICATIONS_FOUND, UPDATE_NOT_APPLICABLE, parse_sources, verify_exact_with_run_type, verify_sources,
        verify_with_run_type,
    };
    use crate::error::{PartialStep, TopgradeError};
    use crate::execution_context::RunType;
    use std::os::windows::process::ExitStatusExt;
    use std::path::Path;
    use std::process::{ExitStatus, Output};

    fn output(code: u32, stdout: &str, stderr: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(code),
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    fn verify_query_output(output: &Output) -> color_eyre::eyre::Result<super::QueryEvidence> {
        super::verify_query_output(output, "test source verification")
    }

    #[test]
    fn only_a_conclusive_negative_probe_allows_the_frozen_batch() {
        use super::require_no_krita_candidate;
        assert!(require_no_krita_candidate(&output(NO_APPLICATIONS_FOUND, "", "")).is_ok());
        assert!(require_no_krita_candidate(&output(NO_APPLICATIONS_FOUND, "", "source error")).is_err());
        assert!(require_no_krita_candidate(&output(1, "", "unavailable")).is_err());
        assert!(require_no_krita_candidate(&output(0, "没有可用的升级。", "")).is_ok());
        assert!(require_no_krita_candidate(&output(0, "", "")).is_err());
        assert!(
            require_no_krita_candidate(&output(
                0,
                "名称 ID 版本 可用\n----------------\nKri… KDE.Kri… 5.1 6.0",
                ""
            ))
            .is_err()
        );
        assert!(
            require_no_krita_candidate(&output(0, "Krita KDE.Krita 5.1 6.0", ""))
                .unwrap_err()
                .downcast_ref::<super::DeferredStep>()
                .is_some()
        );
    }

    #[test]
    fn bulk_preflight_excludes_ambiguous_installer_changes_before_either_scope() {
        use super::ExecutorOutput::Wet;
        let mini = "CondaForge.Miniforge3";
        let epic = "EpicGames.EpicGamesLauncher";
        for (id, evidence, explanation) in [
            (mini, "user x64 deny", "scope"),
            (mini, "machine x64 uninstallPrevious", "migration"),
            (mini, "user and machine", "scope"),
            (mini, "unknown architecture and scope", "scope"),
            (epic, "Legacy shared UpgradeCode", "channel"),
            (epic, "channel unavailable", "channel"),
        ] {
            let mut ids = Vec::new();
            let error = super::guard_candidates(false, |args| {
                assert_eq!(args[0], "list");
                assert!(args.contains(&"--exact") && args.contains(&"--upgrade-available"));
                assert!(!args.contains(&"--scope") && !args.contains(&"--include-unknown"));
                ids.push(args[2].to_owned());
                if args[2] == id {
                    return Ok(Wet(output(0, &format!("{id} {evidence}"), "")));
                }
                Ok(Wet(output(NO_APPLICATIONS_FOUND, "", "")))
            })
            .unwrap_err();
            assert_eq!(ids.last().unwrap(), id);
            assert!(error.downcast_ref::<super::DeferredStep>().is_some());
            assert!(error.to_string().contains(explanation));
        }
        for frozen in [true, false] {
            let mut checked = Vec::new();
            super::guard_candidates(frozen, |args| {
                checked.push(args[2].to_owned());
                Ok(Wet(output(0, "No available upgrade found.", "")))
            })
            .unwrap();
            if frozen {
                assert_eq!(checked.remove(0), "Krita");
            }
            assert_eq!(checked, [mini, epic]);
        }
    }

    #[test]
    fn elevation_splits_the_batch_by_installed_scope() {
        assert_eq!(super::upgrade_scopes(true), &[Some("user"), Some("machine")]);
        assert_eq!(super::upgrade_scopes(false), &[None]);
    }

    #[test]
    fn remaining_candidates_are_partial_even_when_the_query_exits_zero() {
        let output = output(
            0,
            "Name Id Version Available Source\n-----------------------------------\nExample Example.Tool 1.0 2.0 winget\n",
            "",
        );
        assert!(
            verify_query_output(&output)
                .unwrap_err()
                .downcast_ref::<PartialStep>()
                .is_some()
        );
    }

    #[test]
    fn translated_headings_and_ansi_do_not_hide_a_remaining_table() {
        for headings in [
            "名称 标识符 版本 可用版本 源",
            "Nom Identifiant Version Disponible Source",
        ] {
            let stdout = format!(
                "\u{1b}[32m{headings}\u{1b}[0m\n-----------------------------------\nExample Example.Tool 1.0 2.0 winget\n"
            );
            assert!(
                verify_query_output(&output(0, &stdout, ""))
                    .unwrap_err()
                    .downcast_ref::<PartialStep>()
                    .is_some()
            );
        }
    }

    #[test]
    fn inconclusive_and_deferred_queries_cannot_be_mistaken_for_current() {
        let source = parse_sources(br#"{"Name":"demo"}"#).unwrap();
        let unknown = || output(0, "2 packages excluded. Review --include-unknown", "");
        let (result, facts) = crate::summary::capture(|| verify_sources(&source, false, |_| Ok(unknown())));
        result.unwrap();
        assert_eq!(
            facts.lines().collect::<Vec<_>>(),
            ["UNVERIFIED  WinGet exclusions or unconfirmed results from demo"]
        );
        assert!(
            verify_sources(&source, true, |_| Ok(unknown()))
                .unwrap_err()
                .downcast_ref::<PartialStep>()
                .is_some()
        );
        for warning in [false, true] {
            let error = verify_sources(&source, warning, |_| Ok(output(0, "  ", ""))).unwrap_err();
            assert!(error.downcast_ref::<PartialStep>().is_some());
        }
        let error = verify_sources(&source, true, |_| Ok(output(NO_APPLICATIONS_FOUND, "", ""))).unwrap_err();
        assert!(error.downcast_ref::<PartialStep>().is_some());
        let error = verify_sources(&source, true, |_| Ok(output(5, "", "failed"))).unwrap_err();
        assert!(error.downcast_ref::<TopgradeError>().is_some());
        for message in [
            "警告：无法刷新源",
            "No applicable upgrade found.\nWarning",
            "unrecognized",
        ] {
            let error = super::require_no_krita_candidate(&output(0, message, "")).unwrap_err();
            assert!(error.downcast_ref::<super::DeferredStep>().is_some());
        }
        for message in [
            "找不到适用的升级。",
            "找不到可用的升級。",
            "利用可能なアップグレードが見つかりませんでした。",
        ] {
            assert!(super::require_no_krita_candidate(&output(0, message, "")).is_ok());
        }
    }

    #[test]
    fn normal_exclusions_without_candidates_do_not_require_translation() {
        for message in [
            "未知版本项目按原设置保留。\n用户的版本限制继续生效。\n",
            "No available upgrade found.\nWarning: source unavailable",
            "2 packages excluded. Review --include-unknown",
        ] {
            assert_eq!(
                verify_query_output(&output(0, message, "")).unwrap(),
                super::QueryEvidence::Unverified
            );
        }
        assert_eq!(
            verify_query_output(&output(0, "No available upgrade found.", "")).unwrap(),
            super::QueryEvidence::Clear
        );
        assert!(verify_query_output(&output(0, "----------\nTruncated", "")).is_err());
    }

    #[test]
    fn warnings_or_invalid_bytes_cannot_confirm_a_clean_query() {
        for code in [0, UPDATE_NOT_APPLICABLE, NO_APPLICATIONS_FOUND] {
            assert!(verify_query_output(&output(code, "", "source failed")).is_err());
            let mut incomplete = output(code, "", "");
            incomplete.stdout.push(0xff);
            assert!(verify_query_output(&incomplete).is_err());
        }
    }
    #[test]
    fn documented_empty_query_results_are_not_process_failures() {
        for code in [UPDATE_NOT_APPLICABLE, NO_APPLICATIONS_FOUND] {
            assert!(verify_query_output(&output(code, "", "")).is_ok());
        }
    }

    #[test]
    fn a_failed_query_keeps_the_exit_status_and_diagnostics() {
        let error = verify_query_output(&output(5, "", "source unavailable")).unwrap_err();
        match error.downcast_ref::<TopgradeError>() {
            Some(TopgradeError::ProcessFailedWithOutput(_, status, details)) => {
                assert_eq!(status.code(), Some(5));
                assert!(details.contains("source unavailable"));
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[test]
    fn dry_run_does_not_execute_the_verification_query() {
        assert!(
            verify_with_run_type(
                RunType::Dry,
                Path::new("nonexistent-winget-verification-fixture.exe"),
                false
            )
            .is_ok()
        );
        assert!(
            verify_exact_with_run_type(
                RunType::Dry,
                Path::new("nonexistent-winget-verification-fixture.exe"),
                "Microsoft.WSL"
            )
            .is_ok()
        );
    }

    #[test]
    fn source_inventory_accepts_json_streams_and_preserves_explicit_scope() {
        let sources =
            parse_sources(b"{\"Name\":\"community\",\"Explicit\":false}\n{\"Name\":\"opt-in\",\"Explicit\":true}\n")
                .unwrap();
        let mut queried = Vec::new();
        verify_sources(&sources, false, |name| {
            queried.push(name.to_owned());
            Ok(output(NO_APPLICATIONS_FOUND, "", ""))
        })
        .unwrap();
        assert_eq!(queried, ["community"]);
        assert_eq!(parse_sources(b"[{\"Name\":\"community\"}]").unwrap().len(), 1);
    }

    #[test]
    fn checks_all_sources_and_prefers_a_hard_failure_to_incomplete_upgrades() {
        let sources =
            parse_sources(b"[{\"Name\":\"pending\"},{\"Name\":\"unavailable\"},{\"Name\":\"healthy\"}]").unwrap();
        let mut checked = Vec::new();
        let result = verify_sources(&sources, false, |name| {
            checked.push(name.to_owned());
            Ok(match name {
                "pending" => output(
                    0,
                    "Name Id Version Available\n-----------------------------\nExample Example.Tool 1 2\n",
                    "",
                ),
                "unavailable" => output(5, "", "source failure"),
                _ => output(NO_APPLICATIONS_FOUND, "", ""),
            })
        });
        let error = result.unwrap_err();
        assert!(error.downcast_ref::<TopgradeError>().is_some());
        assert!(error.to_string().contains("unavailable"));
        assert_eq!(checked, ["pending", "unavailable", "healthy"]);
    }

    #[test]
    fn exact_query_requires_an_installed_match() {
        let command = "winget list --id Microsoft.WSL --exact --source winget (verification)";
        let id = "Microsoft.WSL";
        let table = "名称 标识符 版本 源\n-----------------------------------\n";
        for (code, row) in [
            (0, "No installed package found matching input criteria."),
            (0, "WSL Microsoft.WSL.Preview 2.6.2 winget"),
            (0, "WSL Microsoft.WSL Unknown winget"),
            (NO_APPLICATIONS_FOUND, ""),
        ] {
            let error = super::verify_installed(&output(code, &format!("{table}{row}"), ""), id, command).unwrap_err();
            assert!(error.downcast_ref::<PartialStep>().is_some());
        }
        assert!(
            super::verify_installed(
                &output(
                    0,
                    &format!("{table}Windows Subsystem for Linux Microsoft.WSL 2.6.2.0 winget"),
                    ""
                ),
                id,
                command
            )
            .is_ok()
        );
        assert!(
            super::verify_installed(&output(5, "", "source unavailable"), id, command)
                .unwrap_err()
                .downcast_ref::<TopgradeError>()
                .is_some()
        );
    }

    #[test]
    fn unknown_versions_are_only_summarized_for_clean_empty_queries() {
        let notice = "No installed package found matching input criteria.\r\n2 package(s) have version numbers that cannot be determined. Use --include-unknown to see all results.\r\n";
        assert_eq!(super::unknown_version_notice(&output(0, notice, "")), Some(2));
        assert_eq!(super::unknown_version_notice(&output(5, notice, "")), None);
        assert_eq!(super::unknown_version_notice(&output(0, notice, "warning")), None);
        let extra = format!("{notice}Name Id Version Available\n--------------------------\n");
        let pending = output(0, &extra, "");
        assert_eq!(super::unknown_version_notice(&pending), None);
        assert!(verify_query_output(&pending).is_err());
    }

    #[test]
    fn missing_or_ambiguous_source_inventory_is_not_reported_complete() {
        assert!(parse_sources(b"not JSON").is_err());
        assert!(parse_sources(br#"{"Name":"ok"}{"Name":"edge","extra":{"x":1,"\u0078":2}}"#).is_err());
        assert!(parse_sources(br#"[{"Name":"edge","Explicit":true,"\u0045xplicit":false}]"#).is_err());
        assert!(parse_sources(b"[{\"Name\":\"same\"},{\"Name\":\"SAME\"}]").is_err());
        assert!(parse_sources(b"[{\"Name\":\"\"}]").is_err());
        assert!(verify_sources(&[], false, |_| panic!("no source may be queried")).is_err());
    }
}
