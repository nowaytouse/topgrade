#[cfg(test)]
use std::fs;
use std::{path::Path, process::Output};

use super::inventory::{read_manifest, validate_manifest};
use crate::input::sha256_path;
use regex::Regex;

#[cfg(windows)]
pub(super) fn update(
    manager: &Path,
    daily: Option<(&Path, &Path)>,
    run: impl FnMut() -> color_eyre::Result<Output>,
) -> color_eyre::Result<Output> {
    update_with_probe(manager, daily, run, reachable)
}

fn update_with_probe(
    manager: &Path,
    daily: Option<(&Path, &Path)>,
    mut run: impl FnMut() -> color_eyre::Result<Output>,
    mut probe: impl FnMut(&str) -> bool,
) -> color_eyre::Result<Output> {
    use color_eyre::eyre::WrapErr;
    let digest = sha256_path(manager).wrap_err("Cannot fingerprint dotnetup before update")?;
    let manifest = if let Some((install, path)) = daily {
        let bytes = read_manifest(path).wrap_err("Cannot read daily SDK manifest")?;
        let retryable = validate_manifest(&bytes, install)?;
        Some((path, bytes, retryable))
    } else {
        None
    };
    let first = run()?;
    if first.status.success() {
        return Ok(first);
    }
    let message = format!(
        "{}\n{}",
        String::from_utf8_lossy(&first.stdout),
        String::from_utf8_lossy(&first.stderr)
    );
    let normalized = message.split_whitespace().collect::<Vec<_>>().join(" ");
    let pattern = if daily.is_some() {
        r"\AFailed to update \.NET SDK daily\. Error: Failed to resolve daily channel via (https://aka\.ms/dotnet/[0-9]+\.[0-9]+/daily/dotnet-sdk-win-x64\.zip): The SSL connection could not be established, see inner exception\.\z"
    } else {
        r"\AError: Failed to resolve preview channel via (https://aka\.ms/dotnet/dotnetup/preview/dotnetup-win-x64\.exe): The SSL connection could not be established, see inner exception\.\z"
    };
    let Some(captures) = Regex::new(pattern).expect("constant regex").captures(&normalized) else {
        return Ok(first);
    };
    if manifest.as_ref().is_some_and(|(_, _, retryable)| !retryable) {
        return Ok(first);
    }
    eprintln!("dotnetup could not resolve its Microsoft channel. Checking connectivity with HEAD.");
    if !crate::runner::retry_after(
        || probe(&captures[1]),
        || {
            Ok(sha256_path(manager).ok() == Some(digest)
                && manifest.is_none_or(|(path, bytes, _)| read_manifest(path).ok() == Some(bytes)))
        },
    )? {
        return Ok(first);
    }
    eprintln!("dotnetup channel reachable again; retrying the same update once.");
    let retry = run().wrap_err_with(|| {
        format!(
            "First update failed ({}): {normalized}; could not start retry",
            first.status
        )
    })?;
    if !retry.status.success() {
        color_eyre::eyre::bail!(
            "First update failed ({}): {normalized}\nRetry failed ({}): {}{}",
            first.status,
            retry.status,
            String::from_utf8_lossy(&retry.stdout),
            String::from_utf8_lossy(&retry.stderr)
        );
    }
    Ok(retry)
}

#[cfg(any(windows, test))]
fn microsoft_redirect(
    current: &reqwest::Url,
    status: reqwest::StatusCode,
    headers: &reqwest::header::HeaderMap,
) -> Option<reqwest::Url> {
    use reqwest::header::{CONTENT_RANGE, LOCATION};
    if headers.contains_key(CONTENT_RANGE) {
        return None;
    }
    let mut locations = headers.get_all(LOCATION).iter();
    let location = locations.next()?.to_str().ok()?;
    if locations.next().is_some() || location.contains('\\') {
        return None;
    }
    let next = current.join(location).ok()?;
    studio_core::network::checked_redirect(
        status.as_str(),
        next.as_str(),
        &[
            "aka.ms",
            "ci.dot.net",
            "builds.dotnet.microsoft.com",
            "download.visualstudio.microsoft.com",
            "dotnetcli.blob.core.windows.net",
            "dotnetcli.azureedge.net",
        ],
    )
    .ok()??;
    Some(next)
}

#[test]
fn dotnet_channel_accepts_only_a_single_microsoft_location() {
    use reqwest::{
        StatusCode, Url,
        header::{CONTENT_RANGE, HeaderMap, LOCATION},
    };
    let url = Url::parse("https://aka.ms/dotnet/dotnetup/preview/dotnetup-win-x64.exe").unwrap();
    let mut headers = HeaderMap::new();
    let next = |h: &HeaderMap| microsoft_redirect(&url, StatusCode::MOVED_PERMANENTLY, h);
    for value in ["https://ci.dot.net/sdk/file.zip?token=fixture", "/dotnet/next"] {
        headers.insert(LOCATION, value.parse().unwrap());
        assert!(next(&headers).is_some());
    }
    headers.append(LOCATION, "https://ci.dot.net/second".parse().unwrap());
    assert!(next(&headers).is_none());
    for value in [
        "https://ci.dot.net.evil.invalid/path",
        "https://user@ci.dot.net/path",
        "http://ci.dot.net/path",
        "//untrusted.invalid/x",
        r"https:\\ci.dot.net\x",
    ] {
        headers.insert(LOCATION, value.parse().unwrap());
        assert!(next(&headers).is_none());
    }
    headers.insert(LOCATION, "https://ci.dot.net/ok".parse().unwrap());
    headers.insert(CONTENT_RANGE, "bytes 0-2/100".parse().unwrap());
    assert!(next(&headers).is_none());
}

#[cfg(windows)]
fn reachable(url: &str) -> bool {
    use std::time::Duration;
    let Ok(client) = crate::maintenance::https::client(Duration::from_secs(15), &[]) else {
        return false;
    };
    for attempt in 0..2 {
        if attempt > 0 {
            crate::ctrlc::backoff(Duration::from_secs(2));
        }
        let Ok(mut current) = reqwest::Url::parse(url) else {
            return false;
        };
        let start = std::time::Instant::now();
        for hop in 0..=10 {
            if crate::ctrlc::check().is_err() {
                return false;
            }
            let Some(remaining) = Duration::from_secs(15).checked_sub(start.elapsed()) else {
                break;
            };
            let host = current.host_str().unwrap_or_default();
            let response = match client.head(current.clone()).timeout(remaining).send() {
                Ok(response) => response,
                Err(error) => {
                    // Redirect URLs can contain signed query parameters.
                    let error = error.without_url();
                    eprintln!("Channel probe at {host} failed: {error}");
                    if studio_core::https::retry_delay(1, &error).is_none() {
                        return false;
                    }
                    break;
                }
            };
            let status = response.status();
            if status.is_redirection() {
                let Some(next) = microsoft_redirect(&current, status, response.headers()) else {
                    return false;
                };
                current = next;
                continue;
            }
            if studio_core::https::temporary_status(status.as_u16())
                && status != reqwest::StatusCode::TOO_MANY_REQUESTS
                && studio_core::https::check_backoff(status, response.headers(), Duration::from_secs(2)).is_ok()
            {
                break;
            }
            if status != reqwest::StatusCode::OK
                || response.headers().contains_key(reqwest::header::CONTENT_RANGE)
                || response.headers().contains_key(reqwest::header::LOCATION)
            {
                return false;
            }
            let html = response
                .headers()
                .get(reqwest::header::CONTENT_TYPE)
                .and_then(|v| v.to_str().ok())
                .is_some_and(|v| {
                    v.split(';')
                        .next()
                        .unwrap_or("")
                        .trim()
                        .eq_ignore_ascii_case("text/html")
                });
            if hop > 0 && current.host_str() != Some("aka.ms") && !html {
                return true;
            }
            eprintln!(
                "Channel probe at {host} returned {} without a usable download redirect.",
                status
            );
            return false;
        }
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    use std::process::ExitStatus;

    fn output(success: bool, message: &str) -> Output {
        Output {
            status: ExitStatus::from_raw(if success { 0 } else { 256 }),
            stdout: Vec::new(),
            stderr: message.as_bytes().to_vec(),
        }
    }

    const PREVIEW: &str = "Error: Failed to resolve preview channel via https://aka.ms/dotnet/dotnetup/preview/dotnetup-win-x64.exe: The SSL connection could not be established, see inner exception.";
    const DAILY: &str = "Failed to update .NET SDK daily. Error: Failed to resolve daily channel via https://aka.ms/dotnet/10.0/daily/dotnet-sdk-win-x64.zip: The SSL connection could not be established, see inner exception.";

    #[test]
    fn retry_only_exact_failure_and_preserve_original_on_failure() {
        let dir = tempfile::tempdir().unwrap();
        let manager = dir.path().join("manager");
        fs::write(&manager, "original").unwrap();
        for (message, reachable, retry_success, expected_calls) in [
            (PREVIEW, true, true, 2),
            (PREVIEW, false, true, 1),
            (PREVIEW, true, false, 2),
            ("unrelated TLS failure", true, true, 1),
        ] {
            let mut calls = 0;
            let result = update_with_probe(
                &manager,
                None,
                || {
                    calls += 1;
                    Ok(if calls == 1 {
                        output(false, message)
                    } else {
                        output(retry_success, "retry")
                    })
                },
                |_| reachable,
            );
            assert_eq!(calls, expected_calls);
            if expected_calls == 2 && !retry_success {
                let error = result.unwrap_err().to_string();
                assert!(error.contains(message) && error.contains("Retry failed") && error.ends_with("retry"));
                continue;
            }
            let result = result.unwrap();
            if expected_calls == 2 && retry_success {
                assert!(result.status.success());
            } else {
                assert_eq!(result.stderr, message.as_bytes());
            }
        }
    }

    #[test]
    fn rejects_unsafe_or_changed_daily_and_changed_manager() {
        let dir = tempfile::tempdir().unwrap();
        let manager = dir.path().join("manager");
        let manifest = dir.path().join("manifest");
        let install = dir.path().join("sdk");
        let valid = serde_json::json!({"dotnetRoots":[{"path":install.to_str().unwrap(),"architecture":"x64","installSpecs":[{"component":"SDK","versionOrChannel":"daily","installSource":"Explicit"}]}]}).to_string();
        for scenario in 0..4 {
            fs::write(&manager, "original").unwrap();
            let multi_spec = valid.replace(r#""installSpecs":["#, r#""installSpecs":[{"component":"Runtime"},"#);
            fs::write(&manifest, if scenario == 0 { &multi_spec } else { &valid }).unwrap();
            let mut calls = 0;
            let result = update_with_probe(
                &manager,
                Some((&install, &manifest)),
                || {
                    calls += 1;
                    Ok(if calls == 1 {
                        output(false, DAILY)
                    } else {
                        output(true, "ok")
                    })
                },
                |_| {
                    if scenario == 1 {
                        fs::write(&manager, "changed").unwrap();
                    }
                    if scenario == 2 {
                        fs::write(&manifest, "{}").unwrap();
                    }
                    true
                },
            )
            .unwrap();
            assert_eq!(calls, if scenario == 3 { 2 } else { 1 });
            assert_eq!(result.status.success(), scenario == 3);
        }
    }
}
