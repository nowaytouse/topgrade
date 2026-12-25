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
use nix::libc::{O_NOFOLLOW, O_NONBLOCK};
use serde_json::Value;
use std::{
    ffi::CString,
    fs::{self, DirBuilder, File, OpenOptions},
    io::{self, Read, Seek},
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    process::{Command, ExitStatus, Stdio},
    time::{Duration, Instant},
};

use super::{check_dir, check_file, tool_command, wait_until};
use crate::command::CommandExt as _;

const APPLICATIONS: &str = "/Applications";
const PLIST_LIMIT: u64 = 4 * 1024 * 1024;

fn trusted_https(url: &str, hosts: &[&str]) -> bool {
    let Some(authority) = url
        .strip_prefix("https://")
        .and_then(|rest| rest.split_once('/').map(|(host, _)| host))
    else {
        return false;
    };
    hosts.contains(&authority)
        && url.len() <= 2048
        && url
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'#'))
}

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

fn retry_delay(report: &str, retry: u32) -> Duration {
    let backoff = Duration::from_secs(1 << retry);
    let value = report.split('\n').nth(4).unwrap_or_default().trim();
    let requested = value.parse::<u64>().ok().map(Duration::from_secs).or_else(|| {
        let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
        date.signed_duration_since(chrono::Utc::now()).to_std().ok()
    });
    requested.unwrap_or_default().max(backoff)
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
            || (code.is_none() && matches!(http, "408" | "429" | "500" | "502" | "503" | "504"));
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
            if let Some(next) = Instant::now().checked_add(delay).filter(|t| *t < retry_until) {
                while let Some(left) = next.checked_duration_since(Instant::now()) {
                    ensure!(!crate::ctrlc::interrupted(), "Preview download interrupted");
                    std::thread::sleep(left.min(Duration::from_millis(100)));
                }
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
    for (report, error) in [("000\n0\n\n\n\n", "curl: (28) timed out"), ("503\n0\n\n\n0\n", "")] {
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
    for (report, error) in [("200\n42\n\n\n\n", "curl: (28) stalled"), ("503\n0\n\n\n3600\n", "")] {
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
            "%{http_code}\n%{size_download}\n%{redirect_url}\n%header{last-modified}\n%header{retry-after}\n",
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
        if matches!(status, "301" | "302" | "303" | "307" | "308") {
            url = redirect.to_owned();
            continue;
        }
        ensure!(
            status == "200" && redirect.is_empty(),
            "Unexpected preview download HTTP status {status}"
        );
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
    let mut path = home.to_owned();
    for component in Path::new(relative).components() {
        let std::path::Component::Normal(name) = component else {
            bail!("Invalid preview updater directory");
        };
        path.push(name);
        if let Err(error) = DirBuilder::new().mode(0o700).create(&path)
            && error.kind() != io::ErrorKind::AlreadyExists
        {
            return Err(error.into());
        }
        check_dir(&path, false)?;
    }
    ensure!(
        path.canonicalize()? == path,
        "Preview updater directory is not canonical"
    );
    Ok(path)
}

fn lock(home: &Path, name: &str) -> Result<File> {
    let path = private_path(home, ".cache")?.join(name);
    let file = OpenOptions::new()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&path)?;
    // Earlier updaters created these empty lock files with the account's umask.
    check_file(&file, &path, false, 0)?;
    file.try_lock().wrap_err("Another preview update is running")?;
    Ok(file)
}

fn bounded_output(command: &mut Command, timeout: Duration, limit: u64) -> Result<(ExitStatus, String, String)> {
    let mut stdout = tempfile::tempfile()?;
    let mut stderr = tempfile::tempfile()?;
    let mut child = command
        .stdout(Stdio::from(stdout.try_clone()?))
        .stderr(Stdio::from(stderr.try_clone()?))
        .spawn_checked()?;
    let Some(status) = wait_until(&mut child, Instant::now() + timeout)? else {
        let _ = child.kill();
        child.wait().wrap_err("Reap timed-out preview updater probe")?;
        bail!("Preview updater probe timed out");
    };
    let read = |file: &mut File| -> Result<String> {
        ensure!(
            file.metadata()?.len() <= limit,
            "Preview updater output exceeds its limit"
        );
        file.rewind()?;
        let mut bytes = Vec::new();
        file.take(limit + 1).read_to_end(&mut bytes)?;
        ensure!(bytes.len() as u64 <= limit, "Preview updater output exceeds its limit");
        Ok(String::from_utf8(bytes)?)
    };
    Ok((status, read(&mut stdout)?, read(&mut stderr)?))
}

fn plist(path: &Path) -> Result<Value> {
    let file = OpenOptions::new()
        .read(true)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(path)?;
    ensure!(
        file.metadata()?.is_file() && file.metadata()?.len() <= PLIST_LIMIT && path.canonicalize()? == path,
        "Unsafe application property list: {}",
        path.display()
    );
    let (status, stdout, _) = bounded_output(
        tool_command(Path::new("/usr/bin/plutil"))?
            .args(["-convert", "json", "-o", "-", "--", "-"])
            .stdin(Stdio::from(file)),
        Duration::from_secs(15),
        PLIST_LIMIT,
    )?;
    ensure!(
        status.success(),
        "Application property list is invalid: {}",
        path.display()
    );
    Ok(serde_json::from_str(&stdout)?)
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

pub(super) fn move_exclusive(source: &Path, target: &Path) -> Result<()> {
    let source = CString::new(source.as_os_str().as_bytes())?;
    let target_name = CString::new(target.as_os_str().as_bytes())?;
    // Both paths are on the same volume, and Darwin commits the no-replace rename atomically.
    let result = unsafe { nix::libc::renamex_np(source.as_ptr(), target_name.as_ptr(), nix::libc::RENAME_EXCL) };
    ensure!(
        result == 0,
        "Could not move into {}: {}",
        target.display(),
        io::Error::last_os_error()
    );
    Ok(())
}
