//! Verify an in-memory database and its full SQLite source identity.
//! Only managed builds also bind the result to a clean, pinned checkout.
use crate::{
    execution_context::ExecutionContext,
    executor::{Executor, ExecutorOutput},
};
use chrono::NaiveDateTime;
use color_eyre::eyre::{Result, bail, ensure};
use serde_json::{Value, json};

const SQL: &str = "CREATE TABLE t(id INTEGER PRIMARY KEY); INSERT INTO t VALUES(1); SELECT id FROM t; PRAGMA quick_check; SELECT sqlite_source_id();";
const NULL_DEVICE: &str = if cfg!(windows) { "NUL" } else { "/dev/null" };

use crate::input::lower_hex_256 as valid_fossil;

fn verified_source_id(stdout: &str, expected: Option<&str>) -> Result<String> {
    let mut lines = stdout.lines();
    let (Some("1"), Some("ok"), Some(id), None) = (lines.next(), lines.next(), lines.next(), lines.next()) else {
        bail!("SQLite failed SQL or quick-check verification");
    };
    let Some((stamp, fossil)) = id.rsplit_once(' ') else {
        bail!("Missing SQLite source identity");
    };
    ensure!(
        stamp.len() == 19
            && NaiveDateTime::parse_from_str(stamp, "%Y-%m-%d %H:%M:%S").is_ok_and(|date| date.to_string() == stamp)
            && valid_fossil(fossil)
            && expected.is_none_or(|pin| pin == fossil),
        "SQLite failed exact Fossil source verification"
    );
    Ok(id.to_owned())
}

pub(crate) fn verify_cli(mut command: Executor, expected: Option<&str>) -> Result<String> {
    if let Some(pin) = expected {
        ensure!(valid_fossil(pin), "Invalid SQLite Fossil source identity");
    }
    crate::ctrlc::check()?;
    let ExecutorOutput::Wet(result) = command
        .args(["-batch", "-bail", "-noheader", "-init", NULL_DEVICE, ":memory:", SQL])
        .bounded_output(std::time::Duration::from_secs(30))?
    else {
        bail!("SQLite verification did not run");
    };
    crate::ctrlc::check()?;
    ensure!(
        result.status.success(),
        "SQLite verification exited with {}",
        result.status
    );
    ensure!(
        result.stderr.is_empty(),
        "SQLite CLI produced unexpected diagnostic output"
    );
    verified_source_id(std::str::from_utf8(&result.stdout)?, expected)
}

pub(super) fn run(_ctx: &ExecutionContext, expected: Option<&str>) -> Result<Value> {
    #[cfg(target_os = "macos")]
    let command = Executor::Wet(crate::studio::tool_command(&crate::studio::resolve_tool("sqlite3")?)?);
    #[cfg(not(target_os = "macos"))]
    let command = _ctx.execute(crate::utils::require("sqlite3")?);
    let id = verify_cli(command, expected)?;
    Ok(json!({"summary":format!("SQLite in-memory check passed: {id}"),"source_id":id,"pinned":expected.is_some()}))
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) mod source {
    use super::*;
    use crate::revision::Revision;
    pub(crate) const OFFICIAL: &str = "https://github.com/sqlite/sqlite.git";
    #[cfg(any(windows, target_os = "macos"))]
    const OPTIONS: &[&str] = &[
        "-c",
        "core.hooksPath=/dev/null",
        "--no-replace-objects",
        "-c",
        "protocol.allow=never",
        "-c",
        "protocol.https.allow=always",
        "-c",
        "core.fsmonitor=false",
        "-c",
        "http.sslVerify=true",
        "-c",
        "http.https://github.com/.sslVerify=true",
        "-c",
        "http.followRedirects=false",
        "-c",
        "http.https://github.com/.followRedirects=false",
    ];

    #[cfg(any(windows, target_os = "macos"))]
    pub(crate) fn configure(command: &mut std::process::Command, workspace: &std::path::Path) {
        studio_core::git::public_source(command, workspace);
        command
            .args(OPTIONS)
            .env("GIT_HTTP_LOW_SPEED_LIMIT", "1")
            .env("GIT_HTTP_LOW_SPEED_TIME", "30");
    }

    pub(crate) fn clean(mut read: impl FnMut(&[&str]) -> Result<String>) -> Result<()> {
        ensure!(
            read(&["symbolic-ref", "--quiet", "--short", "HEAD"])? == "master",
            "SQLite source is not on master"
        );
        ensure!(
            read(&["remote", "get-url", "origin"])? == OFFICIAL
                && read(&["ls-remote", "--get-url", OFFICIAL])? == OFFICIAL,
            "SQLite source origin is not the approved HTTPS mirror"
        );
        ensure!(
            read(&["status", "--porcelain=v1", "--untracked-files=all"])?.is_empty(),
            "SQLite source has local modifications; update stopped"
        );
        Ok(())
    }

    pub(crate) fn check(
        revision: &str,
        manifest: &[u8],
        mut read: impl FnMut(&[&str]) -> Result<String>,
    ) -> Result<String> {
        clean(&mut read)?;
        ensure!(
            revision.len() == 40 && Revision::full(revision)?.matches(Revision::full(&read(&["rev-parse", "HEAD"])?)?),
            "SQLite source revision drifted"
        );
        let fossil = read(&["show", "HEAD:manifest.uuid"])?;
        ensure!(
            valid_fossil(&fossil) && manifest == format!("{fossil}\n").as_bytes(),
            "SQLite manifest identity differs from the official revision"
        );
        Ok(fossil)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_verification_requires_all_sql_results_and_complete_source_id() -> Result<()> {
        let fossil = "f".repeat(64);
        let identity = format!("2026-11-03 20:30:33 {fossil}");
        let valid = format!("1\nok\n{identity}\n");
        assert_eq!(verified_source_id(&valid, Some(&fossil))?, identity);
        assert_eq!(verified_source_id(&valid.replace('\n', "\r\n"), None)?, identity);
        assert!(verified_source_id(&valid, Some(&"e".repeat(64))).is_err());
        for invalid in [
            valid.replace("ok", "wrong"),
            valid.replace("1\n", "0\n"),
            format!("{valid}extra\n"),
            format!("{valid}\n"),
            format!("1\nok\ndate {fossil}"),
            valid.replace("2026-11-03", "2026-02-31"),
            valid.replace("20:30:33", "25:30:33"),
            valid.replace("20:30:33", "20:30:33 extra"),
            valid.replace(&fossil, &"a".repeat(63)),
            valid.replace(&fossil, &"A".repeat(64)),
            valid.replace(&fossil, &format!("{fossil}a")),
            valid.replace(&fossil, &format!("{}alt1", &fossil[..60])),
        ] {
            assert!(verified_source_id(&invalid, None).is_err(), "{invalid}");
        }
        Ok(())
    }

    #[test]
    fn pin_matches_only_a_clean_approved_checkout_and_exact_manifest() -> Result<()> {
        let revision = "d".repeat(40);
        let fossil = "b".repeat(64);
        let manifest = format!("{fossil}\n");
        for case in [
            "valid", "modified", "origin", "rewrite", "branch", "moved", "short", "forged", "trailing",
        ] {
            let actual = if case == "trailing" {
                format!("{manifest}\n")
            } else {
                manifest.clone()
            };
            let result = source::check(&revision, actual.as_bytes(), |args| {
                Ok(match args[0] {
                    "symbolic-ref" if case == "branch" => "other",
                    "symbolic-ref" => "master",
                    "remote" if case == "origin" => "file:///other",
                    "ls-remote" if case == "rewrite" => "https://example.invalid",
                    "remote" | "ls-remote" => source::OFFICIAL,
                    "status" if case == "modified" => " M configure",
                    "status" => "",
                    "rev-parse" if case == "moved" => return Ok("a".repeat(40)),
                    "rev-parse" if case == "short" => &revision[..10],
                    "rev-parse" => &revision,
                    "show" if case == "forged" => return Ok("e".repeat(64)),
                    "show" => &fossil,
                    _ => panic!("Unexpected Git query"),
                }
                .to_owned())
            });
            if case == "valid" {
                assert_eq!(result?, fossil);
            } else {
                assert!(result.is_err(), "{case}");
            }
        }
        Ok(())
    }
}
