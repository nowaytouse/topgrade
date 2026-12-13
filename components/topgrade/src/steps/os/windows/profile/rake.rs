//! Check Rake without refreshing RubyGems' full index or retrying a mutating command.
use super::output;
use crate::{command::CommandExt, execution_context::RunType, utils::require};
use color_eyre::eyre::{Context, Result, bail, ensure};
use reqwest::{StatusCode, blocking::Client};
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{fs, io::Read, thread, time::Duration};

const API: &str = "https://rubygems.org/api/v1/gems/rake.json";
const PROBE: &str = r#"
abort 'Expected RubyGems.org as the only source' unless Gem.sources.to_a == ['https://rubygems.org/']
gem 'rake'
require 'rake'
puts Rake::VERSION
"#;

#[derive(Deserialize)]
struct Release {
    name: String,
    version: String,
    sha: String,
    platform: String,
    yanked: bool,
    gem_uri: String,
}

fn stable(text: &str) -> Result<Version> {
    let v = Version::parse(text)?;
    ensure!(v.pre.is_empty() && v.build.is_empty(), "Expected a stable Rake version");
    Ok(v)
}

impl Release {
    fn validate(&self) -> Result<Version> {
        let version = stable(&self.version)?;
        ensure!(
            self.name == "rake"
                && self.platform == "ruby"
                && !self.yanked
                && self.gem_uri == format!("https://rubygems.org/gems/rake-{version}.gem")
                && self.sha.len() == 64
                && self.sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid RubyGems Rake release"
        );
        Ok(version)
    }

    fn verify(&self, bytes: &[u8]) -> Result<()> {
        ensure!(
            !bytes.is_empty() && self.sha.eq_ignore_ascii_case(&format!("{:x}", Sha256::digest(bytes))),
            "Rake package SHA-256 mismatch"
        );
        Ok(())
    }
}

fn fetch(client: &Client, url: &str, limit: u64) -> Result<Vec<u8>> {
    retry_read(
        || {
            let response = client.get(url).send()?.error_for_status()?;
            ensure!(response.status() == StatusCode::OK, "Unexpected RubyGems response");
            let mut bytes = Vec::new();
            response.take(limit + 1).read_to_end(&mut bytes)?;
            ensure!(bytes.len() as u64 <= limit, "Oversized RubyGems response");
            Ok(bytes)
        },
        thread::sleep,
    )
}

fn retry_read(mut get: impl FnMut() -> Result<Vec<u8>>, wait: impl Fn(Duration)) -> Result<Vec<u8>> {
    for attempt in 1..=3 {
        let result = get();
        let Err(err) = &result else { return result };
        let transient = err.downcast_ref::<reqwest::Error>().is_some_and(|e| {
            e.is_connect()
                || e.is_timeout()
                || e.is_body()
                || e.status()
                    .is_some_and(|s| s.is_server_error() || s == StatusCode::REQUEST_TIMEOUT)
        }) || err.downcast_ref::<std::io::Error>().is_some();
        if !transient || attempt == 3 {
            return result;
        }
        eprintln!("RubyGems read {attempt}/3 failed ({err:#}), retrying the GET.");
        wait(Duration::from_secs(attempt));
    }
    unreachable!()
}

pub(super) fn update(mode: RunType, check: bool) -> Result<Value> {
    let ruby = require("ruby")?;
    let probe = || -> Result<Version> {
        let text = output(mode.execute(&ruby).args(["-rrubygems", "-e", PROBE]))?;
        stable(&text).wrap_err("Could not verify the Rake version")
    };
    let before = probe()?;
    let client = Client::builder()
        .user_agent("Topgrade Windows Rake updater")
        .https_only(true)
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(20))
        .build()?;
    let release: Release = serde_json::from_slice(&fetch(&client, API, 128 * 1024)?)?;
    let latest = release.validate()?;
    println!("Rake {before} (RubyGems.org {latest})");
    let mut current = before.clone();
    let status = if before > latest {
        bail!("RubyGems release is older than installed Rake {before}");
    } else if before == latest {
        "Current"
    } else if check {
        "UpdateAvailable"
    } else {
        let bytes = fetch(&client, &release.gem_uri, 8 * 1024 * 1024)?;
        release.verify(&bytes)?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join(format!("rake-{latest}.gem"));
        fs::write(&path, bytes)?;
        ensure!(probe()? == before, "Rake changed during download");
        // Use the same Ruby for both probes and the install. --local prevents a second network lookup.
        mode.execute(&ruby)
            .args(["-rrubygems/gem_runner", "-e", "Gem::GemRunner.new.run(ARGV)", "--"])
            .args(["install", "--norc", "--local", "--no-document"])
            .arg(path)
            .status_checked()?;
        current = probe()?;
        ensure!(
            current == latest,
            "Expected Rake {latest}, found {current} after installation"
        );
        "Updated"
    };
    Ok(
        json!({"status":status, "before":before.to_string(), "current":current.to_string(),
              "latest":latest.to_string(), "source":API, "sha256":release.sha}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_reads_recover_but_stop_after_three_attempts() {
        let mut attempts = 0;
        let result = retry_read(
            || {
                attempts += 1;
                if attempts < 3 {
                    return Err(std::io::Error::from(std::io::ErrorKind::UnexpectedEof).into());
                }
                Ok(vec![1])
            },
            |_| {},
        );
        assert_eq!(result.unwrap(), [1]);
        assert_eq!(attempts, 3);
        let mut failures = 0;
        let result = retry_read(
            || {
                failures += 1;
                Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into())
            },
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(failures, 3);
        assert!(retry_read(|| bail!("unexpected response"), |_| panic!("unexpected retry")).is_err());
    }

    fn release() -> Release {
        Release {
            name: "rake".into(),
            version: "13.4.2".into(),
            platform: "ruby".into(),
            yanked: false,
            gem_uri: "https://rubygems.org/gems/rake-13.4.2.gem".into(),
            sha: format!("{:x}", Sha256::digest(b"fixture")),
        }
    }

    #[test]
    fn checks_package_bytes_before_installing() {
        let mut r = release();
        assert!(r.validate().is_ok());
        assert!(r.verify(b"fixture").is_ok());
        assert!(r.verify(b"modified").is_err());
        r.sha = "0".repeat(63);
        assert!(r.validate().is_err());
    }

    #[test]
    fn rejects_unexpected_release_metadata() {
        for r in [
            Release {
                yanked: true,
                ..release()
            },
            Release {
                name: "another".into(),
                ..release()
            },
            Release {
                platform: "other".into(),
                ..release()
            },
            Release {
                version: "13.4.3".into(),
                ..release()
            },
            Release {
                gem_uri: "https://example.invalid/rake.gem".into(),
                ..release()
            },
        ] {
            assert!(r.validate().is_err());
        }
        assert!(stable("13.4.2-beta.1").is_err());
        assert!(stable("13.4.2+other").is_err());
    }
}
