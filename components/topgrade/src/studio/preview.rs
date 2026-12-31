//! Terminal-only updates for reviewed macOS preview channels.

mod betterdisplay;
mod krita;
mod tourbox;
mod xcode_beta;

pub(super) use betterdisplay::betterdisplay;
pub(super) use krita::krita_next;
pub(super) use tourbox::tourbox_beta;
pub(super) use xcode_beta::xcode_beta;

use color_eyre::eyre::{Context, ContextCompat, Result, bail, ensure};
use serde_json::Value;
use std::{
    fs::{self, File},
    path::{Path, PathBuf},
    process::{Command, ExitStatus},
    time::{Duration, Instant},
};

use super::{PLIST_LIMIT, tool_command};
use crate::command::CommandExt as _;

const APPLICATIONS: &str = "/Applications";

use studio_core::network::{checked_redirect, trusted_https};

fn retry_window(max_time: u64) -> u64 {
    (max_time * 2).min(180)
}

fn transfer_budget(curl: &mut Command, max_time: u64) -> Duration {
    // Only retry early stalls on large archives. Don't restart a long download from zero.
    if max_time > 60 {
        curl.args(["--speed-limit", "16384", "--speed-time", "60"]);
    }
    Duration::from_secs(max_time + retry_window(max_time) + 20)
}

#[test]
fn archive_stalls_are_bounded_without_cutting_short_healthy_transfers() {
    let mut curl = super::command(Path::new("/usr/bin/curl"));
    assert_eq!(transfer_budget(&mut curl, 1200), Duration::from_secs(1400));
    assert!(curl.get_args().any(|arg| arg == "--speed-time"));
    let mut listing = super::command(Path::new("/usr/bin/curl"));
    assert_eq!(transfer_budget(&mut listing, 30), Duration::from_secs(110));
    assert!(!listing.get_args().any(|arg| arg == "--speed-time"));
}

fn retry_delay(report: &str, retry: u32) -> Option<Duration> {
    let backoff = Duration::from_secs(1u64.checked_shl(retry)?);
    // The single %header field hides a second Retry-After. Curl's
    // header_json keeps every value and is available in the same versions.
    let raw = report.splitn(5, '\n').nth(4).unwrap_or_default();
    if raw.trim().is_empty() && report.starts_with("000\n") {
        return Some(backoff);
    }
    let headers: std::collections::BTreeMap<String, Vec<String>> = studio_core::json::decode(raw.as_bytes()).ok()?;
    let mut delay = None;
    for (name, values) in headers {
        if name.eq_ignore_ascii_case("content-range") || name.eq_ignore_ascii_case("location") {
            return None;
        }
        if name.eq_ignore_ascii_case("retry-after") {
            let [value] = values.as_slice() else {
                return None;
            };
            if delay.is_some() {
                return None;
            }
            delay = Some(studio_core::https::retry_after(value, std::time::SystemTime::now())?);
        }
    }
    Some(delay.unwrap_or_default().max(backoff))
}

#[test]
fn curl_retains_all_server_delay_values() {
    let check = |json: &str| retry_delay(&format!("503\n0\n\n\n{json}\n"), 1);
    assert_eq!(check("{}"), Some(Duration::from_secs(2)));
    assert_eq!(check(r#"{"retry-after":["3"]}"#), Some(Duration::from_secs(3)));
    for invalid in [
        "",
        "{",
        r#"{"retry-after":["1","3"]}"#,
        r#"{"Retry-After":["1"],"retry-after":["3"]}"#,
        r#"{"retry-after":["1"],"retry-after":["3"]}"#,
        r#"{"retry-after":[]}"#,
        r#"{"content-range":["bytes 0-1/2"]}"#,
        r#"{"location":["https://example.invalid"]}"#,
    ] {
        assert_eq!(check(invalid), None, "{invalid}");
    }
}

// One curl process per attempt. macOS can mask a failure with exit 0, while
// curl's built-in retries mix earlier failures into the last attempt's stderr.
fn preview_transfer(
    host: &str,
    retry_available: &mut bool,
    retry_until: Instant,
    mut attempt: impl FnMut(bool) -> Result<(ExitStatus, String, String)>,
) -> Result<String> {
    let mut fallback = false;
    let mut fallback_retried = false;
    let mut retries = 0;
    loop {
        ensure!(!crate::ctrlc::interrupted(), "Preview download interrupted");
        let (status, report, diagnostic) = attempt(fallback)?;
        ensure!(
            !crate::runner::transport_retry_blocked(&diagnostic),
            "Preview download rejected at {host}"
        );
        let mut lines = report.lines();
        let http = lines.next().unwrap_or_default();
        let bytes = lines.next();
        let code = status.code().filter(|&code| code != 0).or_else(|| {
            diagnostic
                .lines()
                .rev()
                .find_map(|line| line.strip_prefix("curl: (")?.split_once(')')?.0.parse::<i32>().ok())
        });
        ensure!(!crate::ctrlc::interrupted(), "Preview download interrupted");
        let transient = (code == Some(28) && bytes == Some("0"))
            || (code.is_none()
                && http.len() == 3
                && http.as_bytes().iter().all(u8::is_ascii_digit)
                && http.parse::<u16>().is_ok_and(studio_core::https::temporary_status));
        let early_transport_failure = http == "000"
            && bytes == Some("0")
            && status.code().is_some()
            && matches!(code, Some(35 | 52 | 55 | 56 | 92));
        // A protocol fallback can hit the same temporary handshake failure.
        // Permit one delayed retry on the same verified HTTPS route, only before
        // any data arrived; never retry certificate errors or partial transfers.
        let retry_fallback = fallback && early_transport_failure && !fallback_retried;
        if ((!fallback && transient && retries < 2) || retry_fallback) && status.code().is_some() {
            let delay = retry_delay(&report, retries);
            if let Some(next) = delay
                .and_then(|delay| Instant::now().checked_add(delay))
                .filter(|t| *t < retry_until)
            {
                crate::ctrlc::backoff(next.saturating_duration_since(Instant::now()));
                crate::ctrlc::check()?;
                if Instant::now() < retry_until {
                    if retry_fallback {
                        fallback_retried = true;
                        eprintln!(
                            "Preview: {host} HTTP/1.1 connection failed before receiving data; retrying once after backoff"
                        );
                    } else {
                        retries += 1;
                    }
                    continue;
                }
            }
        }
        if status.success() && code.is_none() && http != "000" && !http.is_empty() {
            return Ok(report);
        }
        if http == "000"
            && bytes == Some("0")
            && *retry_available
            && status.code().is_some()
            && let Some(cause @ (35 | 52 | 55 | 56 | 92)) = code
            && !crate::ctrlc::interrupted()
        {
            *retry_available = false;
            fallback = true;
            eprintln!(
                "Preview: {host} connection failed before receiving data (curl {cause}), retrying once over HTTP/1.1"
            );
            continue;
        }
        match code {
            Some(28) => bail!("Preview download timed out or stalled at {host}"),
            Some(35) => bail!("Preview TLS handshake failed at {host} (curl 35)"),
            Some(code) => bail!("Preview download failed at {host} (curl {code})"),
            None => bail!("Preview download received no HTTP response from {host} ({status})"),
        }
    }
}

#[test]
fn preview_retries_a_masked_handshake_failure_only_once_across_redirects() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;

    let mut available = true;
    let mut attempts = Vec::new();
    let handshake = || {
        (
            ExitStatus::from_raw(0),
            "000\n0\n\n\n".into(),
            "curl: (35) TLS connect error: private detail".into(),
        )
    };
    let report = preview_transfer("example.test", &mut available, Instant::now(), |fallback| {
        attempts.push(fallback);
        Ok(if fallback {
            (
                ExitStatus::from_raw(0),
                "302\n0\nhttps://cdn.test/file\n\n".into(),
                String::new(),
            )
        } else {
            handshake()
        })
    })?;
    assert_eq!(attempts, [false, true]);
    assert_eq!(report.lines().nth(2), Some("https://cdn.test/file"));
    let error = preview_transfer("cdn.test", &mut available, Instant::now(), |fallback| {
        assert!(!fallback);
        Ok(handshake())
    })
    .unwrap_err();
    assert_eq!(error.to_string(), "Preview TLS handshake failed at cdn.test (curl 35)");
    Ok(())
}

#[test]
fn preview_retries_one_persisting_early_handshake_after_http1_fallback() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    let mut attempts = Vec::new();
    let mut available = true;
    let report = preview_transfer(
        "example.test",
        &mut available,
        Instant::now() + Duration::from_secs(5),
        |fallback| {
            attempts.push(fallback);
            Ok(if attempts.len() < 3 {
                (
                    ExitStatus::from_raw(35 << 8),
                    "000\n0\n\n\n".into(),
                    "curl: (35) TLS handshake error".into(),
                )
            } else {
                (ExitStatus::from_raw(0), "200\n5\n\n\n".into(), String::new())
            })
        },
    )?;
    assert_eq!(attempts, [false, true, true]);
    assert!(report.starts_with("200\n5\n"));
    assert!(!available);
    Ok(())
}

#[test]
fn preview_fallback_retry_is_bounded_and_never_retries_certificate_errors() {
    use std::os::unix::process::ExitStatusExt;
    for (fallback_code, expected_attempts) in [(35, 3), (60, 2)] {
        let mut calls = 0;
        let mut available = true;
        let result = preview_transfer(
            "example.test",
            &mut available,
            Instant::now() + Duration::from_secs(5),
            |fallback| {
                calls += 1;
                let code = if fallback { fallback_code } else { 35 };
                Ok((ExitStatus::from_raw(code << 8), "000\n0\n\n\n".into(), String::new()))
            },
        );
        assert!(result.is_err());
        assert_eq!(calls, expected_attempts);
    }
}

#[test]
fn preview_never_retries_certificate_errors_or_partial_downloads() {
    use std::os::unix::process::ExitStatusExt;

    for (exit, report, stderr) in [
        (60, "000\n0\n", ""),
        (35, "000\n0\n", "curl: (35) invalid peer certificate"),
        (28, "000\n0\n", "curl: (28) forbidden after timeout"),
        (56, "000\n42\n", ""),
        (0, "200\n42\n", "curl: (18) partial file"),
    ] {
        let mut available = true;
        let result = preview_transfer("example.test", &mut available, Instant::now(), |fallback| {
            assert!(!fallback);
            Ok((ExitStatus::from_raw(exit << 8), report.into(), stderr.into()))
        });
        assert!(result.is_err());
        assert!(available);
    }
}

#[test]
fn preview_discards_only_errors_from_separate_failed_attempts() -> Result<()> {
    use std::os::unix::process::ExitStatusExt;
    for (report, error) in [
        ("000\n0\n\n\n\n", "curl: (28) timed out"),
        ("503\n0\n\n\n{\"retry-after\":[\"0\"]}\n", ""),
    ] {
        let mut calls = 0;
        let result = preview_transfer(
            "example.test",
            &mut true,
            Instant::now() + Duration::from_secs(10),
            |fallback| {
                assert!(!fallback);
                calls += 1;
                Ok(if calls == 1 {
                    (ExitStatus::from_raw(0), report.into(), error.into())
                } else {
                    (ExitStatus::from_raw(0), "200\n5\n\n\n\n".into(), String::new())
                })
            },
        )?;
        assert_eq!(calls, 2);
        assert!(result.starts_with("200\n5\n"));
    }
    Ok(())
}

#[test]
fn preview_never_exceeds_retry_window_or_restarts_partial_transfers() {
    use std::os::unix::process::ExitStatusExt;
    for (report, error) in [
        ("200\n42\n\n\n\n", "curl: (28) stalled"),
        ("503\n0\n\n\n{\"retry-after\":[\"3600\"]}\n", ""),
        ("503\n0\n\n\n{\"retry-after\":[\"later\"]}\n", ""),
        ("503\n0\n\n\n{\"retry-after\":[\"1,2\"]}\n", ""),
    ] {
        let mut calls = 0;
        let result = preview_transfer(
            "example.test",
            &mut true,
            Instant::now() + Duration::from_secs(10),
            |_| {
                calls += 1;
                Ok((ExitStatus::from_raw(0), report.into(), error.into()))
            },
        );
        assert_eq!(calls, 1);
        if error.is_empty() {
            assert!(result.unwrap().starts_with("503\n"));
        } else {
            assert!(result.is_err());
        }
    }
}

fn download_to(
    source: &str,
    hosts: &[&str],
    path: &Path,
    limit: u64,
    max_time: u64,
    head: bool,
    compressed: bool,
) -> Result<String> {
    let mut url = source.to_owned();
    let mut retry_available = true;
    for _ in 0..4 {
        ensure!(
            trusted_https(&url, hosts),
            "Preview download left its official HTTPS origin"
        );
        let mut curl = tool_command(Path::new("/usr/bin/curl"))?;
        curl.args([
            "--disable",
            "--globoff",
            "--no-location",
            "--silent",
            "--show-error",
            "--proto",
            "=https",
            "--connect-timeout",
            "20",
            "--max-time",
        ])
        .arg(max_time.to_string())
        .args(["--user-agent", "PreviewAppsWorkflow", "--output"])
        .arg(path)
        .args([
            "--write-out",
            "%{http_code}\n%{size_download}\n%{redirect_url}\n%header{last-modified}\n%{header_json}\n",
        ]);
        if head {
            // HEAD advertises artifact bytes; limit still bounds the saved header file.
            curl.arg("--head");
        } else {
            curl.arg("--max-filesize").arg(limit.to_string());
            if compressed {
                curl.arg("--compressed");
            }
        }
        let budget = transfer_budget(&mut curl, max_time);
        curl.args(["--url", &url]);
        let start = Instant::now();
        let deadline = start + budget;
        let retry_until = start + Duration::from_secs(retry_window(max_time));
        let host = url.split('/').nth(2).unwrap_or_default();
        let report = preview_transfer(host, &mut retry_available, retry_until, |fallback| {
            if fallback && !curl.get_args().any(|arg| arg == "--http1.1") {
                curl.arg("--http1.1");
            }
            let remaining = deadline
                .checked_duration_since(Instant::now())
                .context("Preview transfer deadline exceeded")?;
            bounded_output(&mut curl, remaining, 64 * 1024)
        })?;
        let mut lines = report.split('\n');
        let status = lines.next().unwrap_or_default();
        let bytes = lines.next().context("Missing preview transfer size")?.parse::<u64>()?;
        let redirect = lines.next().unwrap_or_default();
        let modified = lines.next().unwrap_or_default();
        if let Some(next) = checked_redirect(status, redirect, hosts)? {
            url = next.to_owned();
            continue;
        }
        let downloaded = fs::symlink_metadata(path)?;
        ensure!(
            downloaded.is_file() && downloaded.len() > 0 && downloaded.len() <= limit,
            "Preview download has an invalid length or type"
        );
        if !head {
            ensure!(
                bytes > 0 && (compressed || bytes == downloaded.len()),
                "Inconsistent preview transfer size"
            );
        }
        return Ok(modified.to_owned());
    }
    bail!("Too many preview download redirects")
}

fn running(app: &Path, executable_suffix: &str) -> Result<bool> {
    let prefix = format!("{}/", app.to_string_lossy().to_ascii_lowercase());
    let (status, stdout, _) = bounded_output(
        tool_command(Path::new("/bin/ps"))?.args(["-awwxo", "comm="]),
        Duration::from_secs(15),
        4 * 1024 * 1024,
    )?;
    ensure!(status.success(), "Could not check for a running preview application");
    Ok(stdout.lines().any(|line| {
        let command = line.trim().to_ascii_lowercase();
        command.starts_with(&prefix) || command.ends_with(executable_suffix)
    }))
}

fn private_path(home: &Path, relative: &str) -> Result<PathBuf> {
    let path = crate::input::owned_directories(home, Path::new(relative), true)?;
    ensure!(
        path.canonicalize()? == path,
        "Preview updater directory is not canonical"
    );
    Ok(path)
}

fn lock(home: &Path, name: &str) -> Result<File> {
    let path = private_path(home, ".cache")?.join(name);
    // Earlier updaters created these empty lock files with the account's umask.
    studio_core::locking::lock_legacy_empty(&path).wrap_err("Cannot acquire the preview update lock")
}

fn bounded_output(command: &mut Command, timeout: Duration, limit: u64) -> Result<(ExitStatus, String, String)> {
    let output = super::readback(command, timeout, limit, None)?;
    Ok((output.status, output.stdout, output.stderr))
}

fn plist(path: &Path) -> Result<Value> {
    let text = super::plist_output(path, &["-convert", "json", "-o", "-"])?;
    crate::strict_json::parse(text.as_bytes())
}

fn field(info: &Value, key: &str) -> Result<String> {
    let value = match &info[key] {
        Value::String(value) => value.clone(),
        Value::Number(value) => value.to_string(),
        _ => bail!("Missing or malformed application field {key}"),
    };
    ensure!(
        !value.is_empty() && value.len() <= 256 && !value.chars().any(char::is_control),
        "Invalid application field {key}"
    );
    Ok(value)
}

fn bundle(app: &Path, expected: &str) -> Result<Value> {
    ensure!(
        fs::symlink_metadata(app)?.is_dir() && app.canonicalize()? == app,
        "Unsafe application path: {}",
        app.display()
    );
    let info = plist(&app.join("Contents/Info.plist"))?;
    ensure!(
        info["CFBundleIdentifier"].as_str() == Some(expected),
        "Unexpected bundle identifier"
    );
    Ok(info)
}

fn signature(app: &Path, requirement: Option<&str>) -> Result<()> {
    let mut command = tool_command(Path::new("/usr/bin/codesign"))?;
    // Level 1 identifies added or modified resources without dumping nested signatures.
    command.args(["--verify", "--deep", "--strict", "--verbose=1"]);
    if let Some(requirement) = requirement {
        command.args(["-R", requirement]);
    }
    command.arg(app).status_checked()
}

fn team(app: &Path) -> Result<String> {
    let (status, stdout, stderr) = bounded_output(
        tool_command(Path::new("/usr/bin/codesign"))?
            .args(["-dv", "--verbose=4"])
            .arg(app),
        Duration::from_secs(30),
        64 * 1024,
    )?;
    ensure!(status.success(), "Could not read application signing identity");
    let teams: Vec<_> = stdout
        .lines()
        .chain(stderr.lines())
        .filter_map(|line| line.strip_prefix("TeamIdentifier="))
        .collect();
    ensure!(
        matches!(teams.as_slice(), [team] if team.len() == 10
            && team.bytes().all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit())),
        "Application has no unambiguous Developer ID team"
    );
    Ok(teams[0].into())
}

pub(super) use crate::maintenance::state::move_exclusive;
