//! Only existing supervised macOS tasks opt into a local connectivity probe.
use std::{env, net::TcpStream, process::Command, time::Duration};
use studio_core::network::LocalFallback;

pub(super) struct Route(Option<LocalFallback>);

impl Route {
    pub(super) fn detect() -> Self {
        Self::probe(Duration::from_secs(1), false)
    }
    pub(super) fn rolling() -> Self {
        Self::probe(Duration::from_millis(200), true)
    }

    fn probe(timeout: Duration, ipv6_literal: bool) -> Self {
        let bypass = LocalFallback::probe(
            |key| env::var_os(key),
            |address| {
                TcpStream::connect_timeout(&address, timeout).is_err_and(|error| {
                    matches!(
                        error.kind(),
                        std::io::ErrorKind::ConnectionRefused | std::io::ErrorKind::TimedOut
                    )
                })
            },
            ipv6_literal,
        );
        if bypass.is_some() {
            eprintln!("Configured loopback proxies are offline, checking for unchanged routes");
        }
        Self(bypass)
    }

    pub(super) fn apply(&self, command: &mut Command) {
        if self
            .0
            .as_ref()
            .is_some_and(|offline| offline.clear_if_unchanged(command))
        {
            command.env("PROXY_AUTO_FALLBACK", "direct");
        }
    }
}
