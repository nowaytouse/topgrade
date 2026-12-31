use std::{collections::HashSet, path::Path};

use color_eyre::eyre::{Result, WrapErr, ensure};
use serde::Deserialize;

use crate::{
    command::{CommandExt as _, display_output},
    error::{NoAutomaticRetry, PartialStep},
    execution_context::ExecutionContext,
    executor::ExecutorOutput,
};

const SINGLE_FAILURE: &str = "1 marketplace could not be refreshed (see --debug): ";
const MULTIPLE_FAILURES: &str = " marketplaces could not be refreshed (see --debug): ";

const DIRECTORY_SKIPPED: &str = "Anthropic Directory (built in) could not be refreshed and was skipped (see --debug)";

fn directory_skipped(stdout: &str, stderr: &str) -> bool {
    stdout
        .lines()
        .chain(stderr.lines())
        .map(str::trim)
        .any(|line| line.strip_prefix("Updating marketplaces...").unwrap_or(line).trim() == DIRECTORY_SKIPPED)
}

fn reports_configured_incomplete(stdout: &str, stderr: &str) -> bool {
    stdout.lines().chain(stderr.lines()).any(|line| {
        line.contains("marketplace could not be refreshed")
            || line.contains("marketplaces could not be refreshed")
            || line.contains("marketplaces, but not all")
    })
}

fn reports_incomplete(stdout: &str, stderr: &str) -> bool {
    reports_configured_incomplete(stdout, stderr) || directory_skipped(stdout, stderr)
}

fn retry_targets<'a>(
    stdout: &'a str,
    stderr: &'a str,
    code: Option<i32>,
    configured: &HashSet<String>,
) -> Option<Vec<&'a str>> {
    if code != Some(1) {
        return None;
    }
    let mut targets = None;
    for line in stdout.lines().chain(stderr.lines()).map(str::trim) {
        let line = line.strip_prefix("Updating marketplaces...").unwrap_or(line).trim();
        if line.is_empty()
            || line == DIRECTORY_SKIPPED
            || line
                .strip_prefix("✘ Updated ")
                .and_then(|s| s.strip_suffix(" marketplaces, but not all"))
                .is_some_and(|n| n.parse::<u32>().is_ok())
        {
            continue;
        }
        let (count, names) = if let Some(name) = line.strip_prefix(SINGLE_FAILURE) {
            (1, name)
        } else {
            let (count, names) = line.split_once(MULTIPLE_FAILURES)?;
            let count = count.parse::<usize>().ok()?;
            if count < 2 {
                return None;
            }
            (count, names)
        };
        if targets.is_some() || count > configured.len() {
            return None;
        }
        let mut seen = HashSet::new();
        let names: Vec<_> = names.split(',').map(str::trim).collect();
        if names.len() != count
            || names.iter().any(|&name| {
                name.is_empty()
                    || name.len() > 128
                    || !name.as_bytes()[0].is_ascii_alphanumeric()
                    || !name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
                    || !configured.contains(name)
                    || !seen.insert(name)
            })
        {
            return None;
        }
        targets = Some(names);
    }
    targets
}

fn verified_target(stdout: &str, target: &str) -> bool {
    #[derive(Deserialize)]
    struct RefreshResult {
        command: String,
        outcome: String,
        marketplace: String,
    }

    stdout
        .lines()
        .rfind(|line| !line.trim().is_empty())
        .and_then(|line| crate::strict_json::decode::<RefreshResult>(line.as_bytes()).ok())
        .is_some_and(|report| {
            report.command == "marketplace-update" && report.outcome == "ok" && report.marketplace == target
        })
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub(super) struct Plugin {
    pub(super) id: String,
    pub(super) scope: String,
    #[serde(default)]
    pub(super) project_path: Option<std::path::PathBuf>,
}

pub(super) fn inventory(ctx: &ExecutionContext, claude: &Path, configured: &HashSet<String>) -> Result<Vec<Plugin>> {
    use std::io::Seek;
    crate::ctrlc::check()?;
    // CLI versions can truncate piped lists at 64 KiB. Keep the same anonymous
    // file open from creation through validation, including on Windows.
    // https://github.com/topgrade-rs/topgrade/pull/2062#issuecomment-4703754240
    let mut file = tempfile::tempfile()?;
    ctx.execute(claude)
        .args(["plugin", "list", "--json"])
        .stdin(std::process::Stdio::null())
        .stdout(file.try_clone()?)
        .status_checked()?;
    crate::ctrlc::check()?;
    file.rewind()?;
    let bytes = studio_core::input::read_snapshot(&file, super::INVENTORY_LIMIT)?;
    let mut plugins: Vec<Plugin> = crate::strict_json::decode(&bytes)?;
    // Plugins loaded from a local directory have no configured marketplace.
    plugins.retain(|p| {
        p.id.rsplit_once('@')
            .is_some_and(|(_, source)| configured.contains(source))
    });
    let mut seen = HashSet::new();
    for p in &plugins {
        ensure!(
            p.id.rsplit_once('@').is_some_and(|(name, _)| !name.is_empty())
                && [&p.id, &p.scope].into_iter().all(|s| {
                    !s.is_empty() && !s.starts_with('-') && !s.chars().any(|c| c.is_control() || c.is_whitespace())
                })
                && p.project_path.as_ref().is_none_or(|path| path.is_absolute())
                && seen.insert((&p.id, &p.scope, &p.project_path)),
            "Ambiguous or invalid Claude plugin target"
        );
    }
    Ok(plugins)
}

// Return true when the optional built-in directory was skipped. Configured
// plugin sources may still be updated, but the final summary must be partial.
pub(super) fn refresh(ctx: &ExecutionContext, claude: &Path, configured: &HashSet<String>) -> Result<bool> {
    crate::ctrlc::check()?;
    let ExecutorOutput::Wet(output) = ctx
        .execute(claude)
        .args(["plugin", "marketplace", "update"])
        .bounded_output(std::time::Duration::MAX)
        .wrap_err(NoAutomaticRetry("Could not capture the marketplace refresh".into()))?
    else {
        return Ok(false);
    };
    display_output(&output).wrap_err(NoAutomaticRetry(
        "Could not display the marketplace refresh result".into(),
    ))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    crate::ctrlc::check()?;
    let skipped = directory_skipped(&stdout, &stderr);
    if output.status.success() {
        if reports_configured_incomplete(&stdout, &stderr) {
            return Err(PartialStep("Claude reported an incomplete marketplace refresh despite exit 0".into()).into());
        }
        return Ok(skipped);
    }

    let targets = retry_targets(&stdout, &stderr, output.status.code(), configured)
        .ok_or_else(|| NoAutomaticRetry(format!("Claude marketplace refresh failed ({})", output.status)))?;
    let mut failed = Vec::new();
    for target in targets {
        crate::ctrlc::check()?;
        println!("Retrying Claude marketplace {target} individually");
        match ctx
            .execute(claude)
            .args(["plugin", "marketplace", "update", target, "--json"])
            .bounded_output(std::time::Duration::MAX)
            .and_then(|output| crate::command::Utf8Output::try_from(output.unwrap_wet()))
        {
            Ok(retry)
                if retry.status.success()
                    && verified_target(&retry.stdout, target)
                    && !reports_incomplete(&retry.stdout, &retry.stderr) =>
            {
                println!("Refreshed Claude marketplace {target}");
            }
            Ok(_) => failed.push(format!("Claude did not verify refresh of {target}")),
            Err(error) => failed.push(format!("Targeted refresh failed for {target}: {error:#}")),
        }
    }
    crate::ctrlc::check()?;
    ensure!(failed.is_empty(), NoAutomaticRetry(failed.join("; ")));
    Ok(skipped)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_partial_reports_in_either_stream() {
        assert!(reports_incomplete(
            "Updating marketplaces...1 marketplace could not be refreshed (see --debug): fixture",
            "",
        ));
        assert!(reports_incomplete("", "✘ Updated 12 marketplaces, but not all"));
        assert!(reports_incomplete(
            "",
            "2 marketplaces could not be refreshed (see --debug): a, b"
        ));
        assert!(reports_incomplete(
            "Updating marketplaces...Anthropic Directory (built in) could not be refreshed and was skipped (see --debug)",
            "✔ Successfully updated 12 marketplaces",
        ));
        assert!(!reports_incomplete("✓ Updated 12 marketplaces", ""));
    }

    #[test]
    fn built_in_directory_skip_is_not_a_configured_marketplace_failure() {
        let warning = format!("Updating marketplaces...{DIRECTORY_SKIPPED}");
        assert!(directory_skipped(&warning, "✔ Successfully updated 12 marketplaces"));
        assert!(!reports_configured_incomplete(&warning, ""));
        let configured = HashSet::from([String::from("fixture")]);
        let diagnostic = format!("{warning}\n{SINGLE_FAILURE}fixture");
        assert_eq!(
            retry_targets(
                &diagnostic,
                "✘ Updated 12 marketplaces, but not all",
                Some(1),
                &configured
            ),
            Some(vec!["fixture"])
        );
        assert!(retry_targets(&warning, "", Some(1), &configured).is_none());
    }

    #[test]
    fn retries_one_known_configured_name_from_a_complete_diagnostic() {
        let configured = HashSet::from([String::from("second.market"), String::from("--flag")]);
        let message = format!("Updating marketplaces...{SINGLE_FAILURE}second.market");
        assert_eq!(
            retry_targets(&message, "✘ Updated 12 marketplaces, but not all", Some(1), &configured),
            Some(vec!["second.market"])
        );
        for (out, err, code) in [
            (message.clone(), message.as_str(), Some(1)),
            (message.clone(), "other error", Some(1)),
            (message.clone(), "", Some(0)),
            (message.clone(), "", None),
            (message.replace("second.market", "unknown"), "", Some(1)),
            (message.replace("second.market", "--flag"), "", Some(1)),
            (message.replace("second.market", "a, b"), "", Some(1)),
        ] {
            assert!(retry_targets(&out, err, code, &configured).is_none());
        }
    }

    #[test]
    fn retries_multiple_known_marketplaces_from_a_complete_diagnostic() {
        let configured = HashSet::from([String::from("alpha"), String::from("beta")]);
        let diagnostic = "Updating marketplaces...2 marketplaces could not be refreshed (see --debug): alpha, beta";
        assert_eq!(
            retry_targets(
                diagnostic,
                "✘ Updated 11 marketplaces, but not all",
                Some(1),
                &configured
            ),
            Some(vec!["alpha", "beta"])
        );
        for invalid in [
            diagnostic.replace("alpha, beta", "alpha, alpha"),
            diagnostic.replace("alpha, beta", "alpha, unknown"),
            diagnostic.replace("2 marketplaces", "3 marketplaces"),
            diagnostic.replace("alpha, beta", "alpha"),
            diagnostic.replace("alpha, beta", "alpha, --flag"),
            format!("{diagnostic}\n{diagnostic}"),
        ] {
            assert!(retry_targets(&invalid, "", Some(1), &configured).is_none());
        }
    }

    #[test]
    fn needs_success_for_the_exact_marketplace_in_the_final_json_line() {
        let report = r#"{"command":"marketplace-update","outcome":"ok","marketplace":"fixture"}"#;
        assert!(verified_target(&format!("Refreshing…\n{report}\n"), "fixture"));
        assert!(!verified_target(&report.replace("ok", "failed"), "fixture"));
        assert!(!verified_target(report, "other"));
        assert!(!verified_target(
            r#"{"command":"marketplace-update","outcome":"ok","marketplace":"fixture","meta":{"x":1,"\u0078":2}}"#,
            "fixture"
        ));
        assert!(!verified_target(&format!("{report}\nnot a JSON result"), "fixture"));
    }
}
