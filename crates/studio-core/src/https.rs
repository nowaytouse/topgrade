//! Trusted public GETs and metadata. Both asynchronous installers and
//! blocking CLI probes supply their own deadlines, destinations and cancellation.
use reqwest::{StatusCode, redirect::Policy};
use std::{io, time::Duration};

pub const GITHUB_ASSETS: &[&str] = &[
    "github.com",
    "release-assets.githubusercontent.com",
    "objects.githubusercontent.com",
];

/// GitHub repeats each digest in the label and copy controls. Bind
/// identical copies to one attachment in one closed list item. Never
/// pair a missing digest with the following asset or pick a duplicate.
pub fn github_page_digests(
    repository: &str,
    tag: &str,
    page: &str,
) -> io::Result<std::collections::BTreeMap<String, String>> {
    let invalid = || {
        io::Error::new(
            io::ErrorKind::InvalidData,
            "Missing or ambiguous GitHub release asset identity",
        )
    };
    let segment = |value: &str| {
        crate::input::portable_component(value)
            && value
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b"_-.+".contains(&b))
    };
    if !segment(tag)
        || repository.split('/').count() != 2
        || !repository.split('/').all(segment)
        || page.len() > 5_000_000
    {
        return Err(invalid());
    }
    let prefix = format!("href=\"/{repository}/releases/download/{tag}/");
    let mut output = std::collections::BTreeMap::new();
    for item in page.split_inclusive("</li>") {
        let Some((before, rest)) = item.split_once(&prefix) else {
            continue;
        };
        let (_, row) = before.rsplit_once("<li").ok_or_else(invalid)?;
        let (_, anchor) = row.rsplit_once("<a").ok_or_else(invalid)?;
        if !item.ends_with("</li>")
            || !(row.starts_with('>') || row.starts_with(char::is_whitespace))
            || !anchor.starts_with(char::is_whitespace)
            || !anchor.ends_with(char::is_whitespace)
            || anchor.contains(['<', '>'])
            || !rest.contains("</a>")
            || before.contains("/releases/download/")
            || rest.contains("<li")
            || rest.contains("/releases/download/")
        {
            return Err(invalid());
        }
        let (name, body) = rest.split_once('"').ok_or_else(invalid)?;
        if !segment(name) {
            return Err(invalid());
        }
        let mut digest = None;
        for (index, _) in body.match_indices("sha256:") {
            let text = &body[index + 7..];
            let hash = text.get(..64).ok_or_else(invalid)?;
            if !crate::revision::valid_hex(hash, 64)
                || text
                    .as_bytes()
                    .get(64)
                    .is_some_and(|b| b.is_ascii_alphanumeric() || *b == b'_')
                || body[..index]
                    .bytes()
                    .next_back()
                    .is_some_and(|b| b.is_ascii_alphanumeric() || b == b'_')
                || digest.replace(hash).is_some_and(|old| old != hash)
            {
                return Err(invalid());
            }
        }
        if output
            .insert(name.to_owned(), digest.ok_or_else(invalid)?.to_owned())
            .is_some()
        {
            return Err(invalid());
        }
    }
    Ok(output)
}

#[test]
fn github_hashes_belong_to_exactly_one_file_and_tag() {
    let a = "a".repeat(64);
    let b = "b".repeat(64);
    let link = "<li><a href=\"/owner/repo/releases/download/v1/demo.zip\">file</a>";
    let row =
        format!("{link}<b>sha256:{a}</b><button value=\"sha256:{a}\">sha256:{a}</button></li>");
    let parse = |data: &str| github_page_digests("owner/repo", "v1", data);
    assert_eq!(parse(&row).unwrap()["demo.zip"], a);
    assert!(
        github_page_digests("owner/repo", "v2", &row)
            .unwrap()
            .is_empty()
    );
    for invalid in [
        row.repeat(2),
        row.replacen(&a, &b, 1),
        row.replace("</li>", ""),
        row.replace("demo.zip", "../demo"),
        row.replace("href", "data-href"),
        row.replace(&a, &format!("{a}0")),
        row.replace(&a, &a[..63]),
        format!("{link}</li><li>sha256:{a}</li>"),
        format!("{link}<li>sha256:{a}</li>"),
        format!("{link}{row}"),
        row.replace("<li>", ""),
        row.replace("</a>", ""),
        row.replace("<a ", "<div "),
    ] {
        assert!(parse(&invalid).is_err(), "{invalid}");
    }
}

pub fn builder(timeout: Duration, redirects: &'static [&'static str]) -> reqwest::ClientBuilder {
    let policy = if redirects.is_empty() {
        Policy::none()
    } else {
        Policy::custom(move |attempt| {
            if attempt.previous().len() <= 3
                && matches!(
                    crate::network::checked_redirect(
                        attempt.status().as_str(),
                        attempt.url().as_str(),
                        redirects
                    ),
                    Ok(Some(_))
                )
            {
                attempt.follow()
            } else {
                attempt.error("Untrusted or excessive release redirect")
            }
        })
    };
    reqwest::Client::builder()
        .user_agent("Topgrade maintenance")
        .https_only(true)
        .connect_timeout(timeout.min(Duration::from_secs(20)))
        .timeout(timeout)
        .referer(false)
        .retry(reqwest::retry::never())
        .redirect(policy)
}

pub fn admit(
    status: StatusCode,
    partial: bool,
    location: bool,
    length: Option<u64>,
    limit: u64,
) -> io::Result<()> {
    if status != StatusCode::OK || partial || location {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected HTTP status, partial response or redirect",
        ));
    }
    if length.is_some_and(|n| n > limit) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Oversized public response",
        ));
    }
    Ok(())
}

/// The caller still decides which requests can be repeated. In particular
/// a 429 alone does not opt the blocking or async client into another GET.
pub fn temporary_status(status: u16) -> bool {
    matches!(status, 408 | 429 | 500 | 502 | 503 | 504)
}

/// Both curl adapters and reqwest accept delta-seconds or a GMT HTTP date.
/// Overflow, malformed dates and multiple values never shorten a cooldown.
pub fn retry_after(value: &str, now: std::time::SystemTime) -> Option<Duration> {
    let value = value.trim_matches([' ', '\t']);
    if value.is_empty() || value.len() > 128 || !value.is_ascii() {
        return None;
    }
    if value.bytes().all(|c| c.is_ascii_digit()) {
        return Some(Duration::from_secs(value.parse::<u64>().ok()?));
    }
    if !value.ends_with(" GMT") {
        return None;
    }
    let date = chrono::DateTime::parse_from_rfc2822(value).ok()?;
    let delay = date.signed_duration_since(chrono::DateTime::<chrono::Utc>::from(now));
    Some(delay.to_std().unwrap_or_default())
}

/// Inspect the headers before error_for_status consumes them. A provider
/// can decline a retry or wait longer but cannot shorten the server's wait.
pub fn check_backoff(
    status: StatusCode,
    headers: &reqwest::header::HeaderMap,
    available: Duration,
) -> io::Result<()> {
    use reqwest::header::{CONTENT_RANGE, LOCATION, RETRY_AFTER};
    if !temporary_status(status.as_u16()) {
        return Ok(());
    }
    if headers.contains_key(CONTENT_RANGE) || headers.contains_key(LOCATION) {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Unexpected partial response or location during retry",
        ));
    }
    let mut values = headers.get_all(RETRY_AFTER).iter();
    let Some(value) = values.next() else {
        return Ok(());
    };
    if values.next().is_some()
        || value
            .to_str()
            .ok()
            .and_then(|s| retry_after(s, std::time::SystemTime::now()))
            .is_none_or(|wait| wait > available)
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "Server retry delay is invalid or exceeds the request's retry budget",
        ));
    }
    Ok(())
}

/// Only a replayable public GET may ask for another attempt. Inspect every
/// cause before accepting a transient hint, including TLS errors wrapped in
/// connect errors. Unknown, overly deep or cyclic chains fail closed.
pub fn retry_delay(
    attempt: u64,
    mut error: &(dyn std::error::Error + 'static),
) -> Option<Duration> {
    if !(1..=2).contains(&attempt) {
        return None;
    }
    let mut transient = None;
    for _ in 0..32 {
        if crate::network::transport_retry_blocked(&error.to_string()) {
            return None;
        }
        if transient.is_none() {
            if let Some(e) = error.downcast_ref::<reqwest::Error>() {
                transient = Some(
                    e.is_connect()
                        || e.is_timeout()
                        || e.is_body()
                        || e.status().is_some_and(|status| {
                            temporary_status(status.as_u16())
                                && status != StatusCode::TOO_MANY_REQUESTS
                        }),
                );
            } else if let Some(e) = error.downcast_ref::<io::Error>() {
                use io::ErrorKind::*;
                transient = Some(matches!(
                    e.kind(),
                    UnexpectedEof
                        | ConnectionReset
                        | ConnectionAborted
                        | TimedOut
                        | BrokenPipe
                        | Interrupted
                        | NotConnected
                ));
            }
        }
        let Some(source) = error.source() else {
            return (transient == Some(true)).then(|| Duration::from_secs(attempt));
        };
        error = source;
    }
    None
}

#[test]
fn read_retry_has_a_fixed_budget_and_respects_inner_trust_failures() {
    let timeout = io::Error::new(io::ErrorKind::TimedOut, "slow server");
    for (attempt, expected) in [(0, None), (1, Some(1)), (2, Some(2)), (3, None)] {
        assert_eq!(
            retry_delay(attempt, &timeout),
            expected.map(Duration::from_secs)
        );
    }
    for reason in [
        "invalid peer certificate",
        "cancelled",
        "forbidden",
        "checksum failure",
    ] {
        let failure = io::Error::new(io::ErrorKind::ConnectionReset, reason);
        let wrapped = anyhow::Error::from(failure).context("reading release");
        assert_eq!(retry_delay(1, wrapped.as_ref()), None);
    }
    assert_eq!(retry_delay(1, &io::Error::other("invalid document")), None);
}

#[test]
fn server_delays_have_a_lower_bound_without_extending_a_provider_deadline() {
    use std::time::UNIX_EPOCH;
    let now = UNIX_EPOCH + Duration::from_secs(5);
    for (text, expected) in [
        ("0", 0),
        ("\t12 ", 12),
        ("Thu, 01 Jan 1970 00:00:07 GMT", 2),
        ("Thu, 01 Jan 1970 00:00:04 GMT", 0),
    ] {
        assert_eq!(retry_after(text, now), Some(Duration::from_secs(expected)));
    }
    for text in [
        "",
        "-1",
        "+1",
        "1.0",
        "1, 2",
        "18446744073709551616",
        "２０２６",
        "1\n",
        "Wed, 21 Oct 2015 07:28:00 PST",
        "1h",
        "later",
    ] {
        assert!(retry_after(text, now).is_none(), "{text}");
    }
}

#[test]
fn ambiguous_headers_and_partial_errors_never_authorize_another_get() {
    use reqwest::header::{CONTENT_RANGE, HeaderMap, LOCATION, RETRY_AFTER};
    for status in 100..=599 {
        assert_eq!(
            temporary_status(status),
            [408, 429, 500, 502, 503, 504].contains(&status)
        );
    }
    let mut headers = HeaderMap::new();
    let check =
        |h: &HeaderMap| check_backoff(StatusCode::SERVICE_UNAVAILABLE, h, Duration::from_secs(1));
    assert!(check(&headers).is_ok());
    headers.insert(RETRY_AFTER, "1".parse().unwrap());
    assert!(check(&headers).is_ok());
    headers.append(RETRY_AFTER, "1".parse().unwrap());
    assert!(check(&headers).is_err());
    for value in ["9999", "", "later", "0, 0", "-4"] {
        headers.insert(RETRY_AFTER, value.parse().unwrap());
        let error = check(&headers).unwrap_err();
        assert!(retry_delay(1, &error).is_none());
    }
    for name in [CONTENT_RANGE, LOCATION] {
        headers.clear();
        headers.insert(name, "unexpected".parse().unwrap());
        assert!(check(&headers).is_err());
    }
}

/// Account for bytes before a write. Reject a short body at EOF, including
/// an empty response with no declared length.
pub struct BodySize {
    expected: Option<u64>,
    limit: u64,
    received: u64,
}

impl BodySize {
    pub fn new(expected: Option<u64>, limit: u64) -> Self {
        Self {
            expected,
            limit: expected.unwrap_or(limit).min(limit),
            received: 0,
        }
    }
    pub fn accept(&mut self, bytes: &[u8]) -> io::Result<()> {
        if bytes.len() as u64 > self.limit - self.received {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Oversized public response",
            ));
        }
        self.received += bytes.len() as u64;
        Ok(())
    }
    pub fn finish(self) -> io::Result<()> {
        if self.received == 0 || self.expected.is_some_and(|n| n != self.received) {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                "Incomplete public response",
            ));
        }
        Ok(())
    }
}

/// Match the uploaded bytes to a URL derived by the caller from a trusted
/// repository, reviewed release tag and exact platform-specific file name.
pub fn github_asset<'a>(
    asset: &'a serde_json::Value,
    url: &str,
    limit: u64,
) -> io::Result<(u64, &'a str)> {
    let invalid = || io::Error::new(io::ErrorKind::InvalidData, "Invalid GitHub release asset");
    let length = asset["size"]
        .as_u64()
        .filter(|n| (1..=limit).contains(n))
        .ok_or_else(invalid)?;
    let sha = asset["digest"]
        .as_str()
        .and_then(|hash| hash.strip_prefix("sha256:"))
        .filter(|hash| crate::revision::valid_hex(hash, 64))
        .ok_or_else(invalid)?;
    if !crate::network::trusted_https(url, &["github.com"])
        || asset["state"] != "uploaded"
        || asset["browser_download_url"] != url
        || !asset["name"].as_str().is_some_and(|name| {
            crate::input::portable_component(name) && url.rsplit('/').next() == Some(name)
        })
    {
        return Err(invalid());
    }
    Ok((length, sha))
}
