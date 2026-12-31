//! Shared endpoint and routing rules. No DNS lookups or environment writes.
//! A caller must explicitly opt into probing an inherited local route.
use anyhow::{Context, Result, ensure};
use std::{
    collections::BTreeSet,
    ffi::OsString,
    net::{Ipv4Addr, Ipv6Addr, SocketAddr},
    process::Command,
};

/// Provider-specific timeout hints must never override a trust failure,
/// rejected credential, corrupt artifact or cancellation on either stream.
pub fn transport_retry_blocked(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    [
        "certificate",
        "invalid peer",
        "unauthorized",
        "forbidden",
        "authentication",
        "denied",
        "checksum",
        "hash mismatch",
        "hash did not match",
        "integrity check failed",
        "cancelled",
        "canceled",
    ]
    .iter()
    .any(|term| lower.contains(term))
}

/// Only explicit transient Git transport diagnostics permit a guarded fetch retry.
/// A failed process exit alone is not evidence of a transient condition.
pub fn git_fetch_retryable(message: &str) -> bool {
    let lower = message.to_ascii_lowercase();
    !transport_retry_blocked(message)
        && ![
            "couldn't find remote ref",
            "repository not found",
            "non-fast-forward",
            "could not read username",
        ]
        .iter()
        .any(|term| lower.contains(term))
        && [
            "tls connect error",
            "ssl_error_syscall",
            "connection reset by peer",
            "connection timed out",
            "early eof",
            "http 502",
            "http 503",
            "http 504",
        ]
        .iter()
        .any(|term| lower.contains(term))
}

#[test]
fn git_fetch_retry_requires_explicit_transient_transport_without_trust_or_ref_errors() {
    for message in [
        "fatal: TLS connect error",
        "SSL_ERROR_SYSCALL",
        "connection reset by peer",
        "HTTP 503",
    ] {
        assert!(git_fetch_retryable(message), "{message}");
    }
    for message in [
        "exit status 128",
        "TLS connect error: certificate expired",
        "HTTP 503 authentication denied",
        "TLS connect error: couldn't find remote ref master",
        "TLS connect error: non-fast-forward",
        "TLS connect error: cancelled",
    ] {
        assert!(!git_fetch_retryable(message), "{message}");
    }
}

pub const HTTP_KEYS: [&str; 4] = ["HTTP_PROXY", "HTTPS_PROXY", "http_proxy", "https_proxy"];
pub const ALL_KEYS: [&str; 2] = ["ALL_PROXY", "all_proxy"];
pub const NO_PROXY_KEYS: [&str; 2] = ["NO_PROXY", "no_proxy"];

pub fn proxy_keys() -> impl Iterator<Item = &'static str> {
    HTTP_KEYS.into_iter().chain(ALL_KEYS)
}

pub fn routing_keys() -> impl Iterator<Item = &'static str> {
    proxy_keys().chain(NO_PROXY_KEYS)
}

/// Snapshot before env_clear. An explicit removal must not be undone by
/// a fallback to the parent process.
pub fn inherited_value(command: &Command, key: &str) -> Option<OsString> {
    match command.get_envs().find(|(name, _)| {
        if cfg!(windows) {
            name.eq_ignore_ascii_case(std::ffi::OsStr::new(key))
        } else {
            *name == key
        }
    }) {
        Some((_, value)) => value.map(ToOwned::to_owned),
        None => std::env::var_os(key),
    }
}

fn safe_url(text: &str) -> Result<()> {
    ensure!(
        !text.is_empty()
            && text.len() <= 2048
            && text.is_ascii()
            && text
                .bytes()
                .all(|c| !c.is_ascii_control() && !c.is_ascii_whitespace())
            && !text.bytes().any(|c| b"@?#\\%\"'$\x60".contains(&c)),
        "Network URLs must be ASCII and contain no credentials, escapes, query, fragment or shell expansion"
    );
    Ok(())
}

fn authority(text: &str, require_port: bool) -> Result<(String, Option<u16>)> {
    ensure!(!text.is_empty(), "Network URL host is required");
    let (host, port) = if let Some(ipv6) = text.strip_prefix('[') {
        let (address, tail) = ipv6
            .split_once(']')
            .context("Invalid bracketed IPv6 host")?;
        address.parse::<Ipv6Addr>().context("Invalid IPv6 host")?;
        let port = if tail.is_empty() {
            None
        } else {
            Some(tail.strip_prefix(':').context("Invalid IPv6 host suffix")?)
        };
        (format!("[{address}]"), port)
    } else {
        let (host, port) = match text.split_once(':') {
            Some((host, port)) => (host, Some(port)),
            None => (text, None),
        };
        ensure!(
            host.len() <= 253 && !host.is_empty(),
            "Invalid DNS host length"
        );
        if host.bytes().all(|c| c.is_ascii_digit() || c == b'.') {
            host.parse::<Ipv4Addr>().context("Invalid IPv4 host")?;
        } else {
            ensure!(
                host.split('.').all(|label| {
                    !label.is_empty()
                        && label.len() <= 63
                        && label.as_bytes()[0].is_ascii_alphanumeric()
                        && label.as_bytes()[label.len() - 1].is_ascii_alphanumeric()
                        && label
                            .bytes()
                            .all(|c| c.is_ascii_alphanumeric() || c == b'-')
                }),
                "Invalid ASCII DNS host"
            );
        }
        (host.to_string(), port)
    };
    let port = port
        .map(|port| -> Result<u16> {
            ensure!(
                !port.is_empty() && port.bytes().all(|c| c.is_ascii_digit()),
                "Invalid port"
            );
            let value: u16 = port.parse().context("Port must be between 1 and 65535")?;
            ensure!(value != 0, "Port must be between 1 and 65535");
            Ok(value)
        })
        .transpose()?;
    ensure!(
        !require_port || port.is_some(),
        "Proxy must include an explicit port"
    );
    Ok((host, port))
}

/// HTTP CONNECT proxy endpoint, with no authentication, PAC, path or implicit port.
pub fn parse_proxy_endpoint(text: &str) -> Result<(String, u16)> {
    let (host, port) = http_proxy(text, true)?;
    Ok((host, port.context("Proxy port is required")?))
}

/// An inherited JVM route can omit port 80 and use a single trailing slash.
/// Profiles saved by Studio still require an explicit port and no path.
pub fn inherited_http_proxy(text: &str) -> Result<(String, u16)> {
    let (host, port) = http_proxy(text.strip_suffix('/').unwrap_or(text), false)?;
    Ok((host.trim_matches(['[', ']']).to_owned(), port.unwrap_or(80)))
}

fn http_proxy(text: &str, require_port: bool) -> Result<(String, Option<u16>)> {
    safe_url(text)?;
    let endpoint = text
        .strip_prefix("http://")
        .context("Proxy must start with http://")?;
    ensure!(
        !endpoint.contains('/'),
        "Proxy must contain only a host and port"
    );
    authority(endpoint, require_port)
}

pub fn source_url(text: &str) -> Result<()> {
    safe_url(text)?;
    let endpoint = text
        .strip_prefix("https://")
        .context("Package sources must use https://")?;
    let (host, path) = endpoint.split_once('/').unwrap_or((endpoint, ""));
    authority(host, false)?;
    ensure!(
        path.split('/').all(|segment| {
            segment != "."
                && segment != ".."
                && segment
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.~".contains(&c))
        }),
        "Package source path contains an unsupported character or traversal"
    );
    Ok(())
}

// Parse only literal loopback routes, without resolving DNS. Classification
// alone never permits bypassing an authenticated proxy.
fn loopback(value: &str) -> Option<Vec<SocketAddr>> {
    let endpoint = match value.split_once("://") {
        Some(("http" | "https" | "socks5" | "socks5h" | "socks4" | "socks4a", endpoint)) => {
            endpoint
        }
        Some(_) => return None,
        None => value,
    };
    let endpoint = endpoint.strip_suffix('/').unwrap_or(endpoint);
    let endpoint = endpoint.rsplit('@').next()?;
    safe_url(endpoint).ok()?;
    let (host, port) = authority(endpoint, true).ok()?;
    let port = port?;
    let v4 = SocketAddr::from((Ipv4Addr::LOCALHOST, port));
    let v6 = SocketAddr::from((Ipv6Addr::LOCALHOST, port));
    match host.to_ascii_lowercase().as_str() {
        "127.0.0.1" => Some(vec![v4]),
        "[::1]" => Some(vec![v6]),
        "localhost" => Some(vec![v4, v6]),
        _ => None,
    }
}

/// Existing opt-in fallback is only safe if *all* explicit proxies are
/// uncredentialed, local and unreachable. Mixed routes retain their settings.
pub struct LocalFallback(Vec<Option<OsString>>);

impl LocalFallback {
    pub fn probe(
        mut lookup: impl FnMut(&str) -> Option<OsString>,
        mut unreachable: impl FnMut(SocketAddr) -> bool,
        ipv6_literal: bool,
    ) -> Option<Self> {
        let mut snapshot = Vec::new();
        let mut addresses = BTreeSet::new();
        for key in proxy_keys() {
            let entry = lookup(key);
            snapshot.push(entry.clone());
            let Some(raw) = entry else { continue };
            if raw.is_empty() {
                continue;
            }
            let value = raw.to_str()?;
            if value.contains('@') {
                return None;
            }
            let local = loopback(value)?;
            if !ipv6_literal && local.iter().all(SocketAddr::is_ipv6) {
                return None;
            }
            addresses.extend(local);
        }
        (!addresses.is_empty() && addresses.into_iter().all(&mut unreachable))
            .then_some(Self(snapshot))
    }

    /// Never clear a command-specific route based on an earlier probe.
    pub fn clear_if_unchanged(&self, command: &mut Command) -> bool {
        if proxy_keys()
            .map(|key| inherited_value(command, key))
            .ne(self.0.iter().cloned())
        {
            return false;
        }
        for key in proxy_keys() {
            command.env_remove(key);
        }
        true
    }
}

/// Admission for public release transfers. Unlike package source URLs,
/// official CDNs may include a signed query. It must not enter diagnostics.
pub fn trusted_https(url: &str, hosts: &[&str]) -> bool {
    url.len() <= 2048
        && url
            .bytes()
            .all(|byte| byte.is_ascii_graphic() && !matches!(byte, b'\\' | b'#'))
        && url
            .strip_prefix("https://")
            .and_then(|rest| rest.split_once('/'))
            .is_some_and(|(host, _)| {
                hosts.contains(&host) && authority(host, false).is_ok() && !host.contains(':')
            })
}

/// A complete response has no further location. Validate the next hop
/// before a caller may send a second request, even on the same authority.
pub fn checked_redirect<'a>(
    status: &str,
    location: &'a str,
    hosts: &[&str],
) -> std::io::Result<Option<&'a str>> {
    match status {
        "200" if location.is_empty() => Ok(None),
        "301" | "302" | "303" | "307" | "308" if trusted_https(location, hosts) => {
            Ok(Some(location))
        }
        _ => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            "Unexpected HTTP status or untrusted release redirect",
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_public_transfer_hop_requires_an_exact_official_https_authority() {
        let hosts = &["cdn.example.org", "origin.example.org"];
        let uri = "https://origin.example.org/images/a.dmg?sig=private-ticket&part=4";
        for status in ["301", "302", "303", "307", "308"] {
            assert_eq!(checked_redirect(status, uri, hosts).unwrap(), Some(uri));
        }
        assert_eq!(checked_redirect("200", "", hosts).unwrap(), None);
        for status in [
            "", "000", "200", "201", "206", "300", "304", "305", "306", "429", "500",
        ] {
            assert!(
                !checked_redirect(status, uri, hosts)
                    .unwrap_err()
                    .to_string()
                    .contains("private-ticket")
            );
        }
        for url in [
            "",
            "http://cdn.example.org/x",
            "https://cdn.example.org@evil.example.org/x",
            "https://cdn.example.org:443/x",
            "https://cdn.example.org.evil/x",
            "https://cdn.example.org/x#fragment",
            "https://cdn.example.org\\@evil/x",
            "https://cdn.example.org/\nnext",
            "/artifact",
            "//cdn.example.org/x",
            "https://cdn.example.org/调试",
            "https://cdn.example.org/x y",
        ] {
            assert!(checked_redirect("302", url, hosts).is_err(), "{url}");
        }
        assert!(!trusted_https(
            &format!("https://cdn.example.org/{}", "a".repeat(2048)),
            hosts
        ));
    }
    fn offline_loopback(
        lookup: impl FnMut(&str) -> Option<OsString>,
        unreachable: impl FnMut(SocketAddr) -> bool,
        ipv6_literal: bool,
    ) -> bool {
        LocalFallback::probe(lookup, unreachable, ipv6_literal).is_some()
    }

    #[test]
    fn a_later_override_is_never_cleared_by_an_old_probe() {
        let local = "http://localhost:8123";
        let mut cmd = Command::new("unused");
        for key in proxy_keys() {
            cmd.env(key, local);
        }
        let fallback =
            LocalFallback::probe(|key| inherited_value(&cmd, key), |_| true, true).unwrap();
        cmd.env("HTTPS_PROXY", "http://remote.invalid:3456");
        assert!(!fallback.clear_if_unchanged(&mut cmd));
        assert_eq!(
            inherited_value(&cmd, "HTTPS_PROXY").unwrap(),
            "http://remote.invalid:3456"
        );
        assert_eq!(inherited_value(&cmd, "HTTP_PROXY").unwrap(), local);
        cmd.env("HTTPS_PROXY", local);
        assert!(fallback.clear_if_unchanged(&mut cmd));
        assert!(proxy_keys().all(|key| inherited_value(&cmd, key).is_none()));
    }
    #[test]
    fn literal_addresses_are_not_permission_to_bypass_credentials_or_mixed_routes() {
        assert!(loopback("http://localhost:7890").is_some());
        assert!(loopback("http://user:pass@[::1]:7890").is_some());
        assert!(loopback("http://127.0.0.1.evil.example:7890").is_none());
        assert!(loopback("https://example.com:7890").is_none());
        let local = "http://127.0.0.1:9000";
        for other in [
            "http://user@localhost:9000",
            "https://proxy.example:9000",
            "http://127.0.0.1.example:80",
            "http://127.0.0.1:9/path",
            "http://127.0.0.1:0",
            "http://127.0.0.1:+80",
            "fake://localhost:80",
            "127.0.0.1:9090?x",
        ] {
            assert!(!offline_loopback(
                |name| match name {
                    "http_proxy" => Some(local.into()),
                    "ALL_PROXY" => Some(other.into()),
                    _ => None,
                },
                |_| panic!("ambiguous routes must not be probed"),
                true
            ));
        }
        assert!(!offline_loopback(|_| None, |_| panic!(), true));
        assert!(!offline_loopback(
            |_| Some("[::1]:8080".into()),
            |_| panic!(),
            false
        ));
        assert!(offline_loopback(
            |_| Some("[::1]:8080".into()),
            |addr| addr.is_ipv6(),
            true
        ));
        let mut probed = Vec::new();
        assert!(!offline_loopback(
            |_| Some("http://localhost:8080".into()),
            |address| {
                probed.push(address);
                address.is_ipv4()
            },
            false
        ));
        assert_eq!(probed.len(), 2);
        assert!(offline_loopback(
            |_| Some(local.into()),
            |addr| addr.is_ipv4() && addr.port() == 9000,
            true
        ));
    }

    #[test]
    fn explicit_manual_routes_and_inherited_http_have_distinct_port_rules() -> Result<()> {
        assert_eq!(
            inherited_http_proxy("http://[::1]:7890/")?,
            ("::1".to_owned(), 7890)
        );
        assert_eq!(
            inherited_http_proxy("http://proxy.lan")?,
            ("proxy.lan".to_owned(), 80)
        );
        assert!(parse_proxy_endpoint("http://proxy.lan").is_err());
        assert!(parse_proxy_endpoint("http://[::1]:7890/").is_err());
        for input in [
            "http://user:secret@localhost:8080",
            "http://localhost:-80",
            "http://[example]:8000",
            "socks5://localhost:1080",
            "http://localhost:8080//",
        ] {
            assert!(parse_proxy_endpoint(input).is_err());
            assert!(inherited_http_proxy(input).is_err());
        }
        let mut cmd = Command::new("unused");
        cmd.env("HTTP_PROXY", "http://example.invalid:9999")
            .env_remove("HTTPS_PROXY");
        assert_eq!(
            inherited_value(&cmd, "HTTP_PROXY"),
            Some("http://example.invalid:9999".into())
        );
        assert_eq!(inherited_value(&cmd, "HTTPS_PROXY"), None);
        Ok(())
    }
}
