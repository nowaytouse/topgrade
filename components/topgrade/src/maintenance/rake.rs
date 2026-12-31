//! Check Rake without refreshing RubyGems' full index or retrying a mutating command.
use super::https;
use crate::{
    command::CommandExt,
    execution_context::RunType,
    executor::{Executor, ExecutorOutput},
    input::read_regular,
};
use color_eyre::eyre::{Context, Result, bail, ensure};
use reqwest::blocking::Client;
use semver::Version;
use serde::Deserialize;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
use studio_core::{input::SelectedFile, output::Workspace};
const METADATA_LIMIT: u64 = 128 * 1024;
const ARCHIVE_LIMIT: u64 = 8 * 1024 * 1024;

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
    https::retry_read::<Vec<u8>>(|| https::bytes(client.get(url).send(), limit), crate::ctrlc::backoff)
}

fn ruby_command(mode: RunType, ruby: &SelectedFile) -> Executor {
    let mut command = mode.execute(ruby.path());
    command.arg("--disable=rubyopt");
    for key in ["RUBYOPT", "RUBYLIB", "RUBYGEMS_GEMDEPS", "BUNDLE_GEMFILE"] {
        command.env_remove(key);
    }
    command
}

fn verify_staged(dir: &Workspace, path: &Path, release: &Release) -> Result<()> {
    dir.verify()?;
    release.verify(&read_regular(path, ARCHIVE_LIMIT)?)
}

// The metadata GET chooses one immutable artifact. Never retry the install
// or use a subsequent catalog response to justify what was installed.
fn install(
    release: &Release,
    before: &Version,
    fetch_archive: impl FnOnce(&str) -> Result<Vec<u8>>,
    mut probe: impl FnMut() -> Result<Version>,
    apply: impl FnOnce(&Path) -> Result<()>,
) -> Result<Version> {
    let latest = release.validate()?;
    ensure!(before < &latest, "A Rake install must advance the installed version");
    crate::ctrlc::check()?;
    let bytes = fetch_archive(&release.gem_uri)?;
    release.verify(&bytes)?;
    let dir = Workspace::new("topgrade-rake-")?;
    let path = dir.path().join(format!("rake-{latest}.gem"));
    super::state::publish(&path, &bytes, false)?;
    crate::ctrlc::check()?;
    ensure!(&probe()? == before, "Rake changed during download");
    dir.verify()?;
    // Retain the inspected archive through RubyGems' local install. Windows
    // denies writers. On Unix compare the path and file identity afterwards.
    let held = studio_core::input::open(&path, ARCHIVE_LIMIT, studio_core::input::Access::Snapshot)?;
    let stamp = held.metadata()?;
    ensure!(
        studio_core::input::hash_snapshot(&path, &held)?.eq_ignore_ascii_case(&release.sha),
        "Rake archive changed before installation"
    );
    crate::ctrlc::check()?;
    apply(&path)?;
    crate::ctrlc::check()?;
    ensure!(
        studio_core::input::unchanged(&stamp, &path.symlink_metadata()?)?,
        "Rake archive changed during installation"
    );
    verify_staged(&dir, &path, release)?;
    let current = probe()?;
    ensure!(
        current == latest,
        "Expected Rake {latest}, found {current} after installation"
    );
    Ok(current)
}

pub(crate) fn update(mode: RunType, check: bool, snapshot: Option<&Path>, selected: &Path) -> Result<Value> {
    ensure!(!mode.dry(), "A dry run cannot execute Ruby");
    ensure!(selected.is_absolute(), "Expected an absolute Ruby executable");
    // A distro's /usr/bin/ruby often names a versioned executable.
    let ruby = SelectedFile::program(&selected.canonicalize()?)?;
    #[cfg(windows)]
    ensure!(
        ruby.path().extension().is_some_and(|s| s.eq_ignore_ascii_case("exe")),
        "Rake requires a native Ruby executable"
    );
    let probe = || -> Result<Version> {
        crate::ctrlc::check()?;
        ruby.check(selected)?;
        let ExecutorOutput::Wet(result) = ruby_command(mode, &ruby)
            .args(["-rrubygems", "-e", PROBE])
            .bounded_output(Duration::from_secs(30))?
        else {
            bail!("Missing Rake probe")
        };
        ruby.check(selected)?;
        crate::ctrlc::check()?;
        ensure!(
            result.status.success() && result.stderr.is_empty(),
            "Rake source and version probe failed ({})",
            result.status
        );
        stable(std::str::from_utf8(&result.stdout)?.trim()).wrap_err("Could not verify the Rake version")
    };
    let before = probe()?;
    let bytes = if let Some(path) = snapshot {
        ensure!(path.is_absolute(), "Expected an absolute RubyGems metadata path");
        read_regular(path, METADATA_LIMIT)?
    } else {
        fetch(&https::client(Duration::from_secs(20), &[])?, API, METADATA_LIMIT)?
    };
    let release: Release = crate::strict_json::decode(&bytes)?;
    let latest = release.validate()?;
    ensure!(
        before <= latest,
        "RubyGems release is older than installed Rake {before}"
    );
    let mut current = before.clone();
    let status = if snapshot.is_some() {
        // Local metadata can help offline review but cannot authorize a write.
        "ReviewOnly"
    } else if before == latest {
        "Current"
    } else if check {
        "UpdateAvailable"
    } else {
        current = install(
            &release,
            &before,
            |url| fetch(&https::client(Duration::from_secs(20), &[])?, url, ARCHIVE_LIMIT),
            probe,
            |path| {
                ruby.check(selected)?;
                let mut command = ruby_command(mode, &ruby);
                command
                    .args(["-rrubygems/gem_runner", "-e", "Gem::GemRunner.new.run(ARGV)", "--"])
                    .args(["install", "--norc", "--local", "--no-document"]);
                #[cfg(unix)]
                command.arg("--user-install");
                command.arg(path).status_checked()?;
                ruby.check(selected)?;
                Ok(())
            },
        )?;
        "Updated"
    };
    ruby.check(selected)?;
    crate::ctrlc::check()?;
    if matches!(status, "Current" | "Updated") {
        crate::summary::verified("Rake", &before.to_string(), &current.to_string());
    }
    let summary = format!("Rake {current} ({status}, selected {latest})");
    Ok(
        json!({"summary":summary,"status":status,"before":before.to_string(),"current":current.to_string(),
        "latest":latest.to_string(),"source":if snapshot.is_some(){"Local review"}else{API},"sha256":release.sha}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn interrupted_reads_recover_but_stop_after_three_attempts() {
        let mut attempts = 0;
        let result = https::retry_read::<Vec<u8>>(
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
        let result = https::retry_read::<Vec<u8>>(
            || {
                failures += 1;
                Err(std::io::Error::from(std::io::ErrorKind::ConnectionReset).into())
            },
            |_| {},
        );
        assert!(result.is_err());
        assert_eq!(failures, 3);
        assert!(https::retry_read::<Vec<u8>>(|| bail!("unexpected response"), |_| panic!("unexpected retry")).is_err());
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
    fn only_transport_interruptions_can_repeat_a_public_get() {
        for kind in [std::io::ErrorKind::PermissionDenied, std::io::ErrorKind::InvalidData] {
            assert!(
                https::retry_read::<Vec<u8>>(
                    || Err(std::io::Error::from(kind).into()),
                    |_| panic!("unexpected retry")
                )
                .is_err()
            );
        }
        assert!(
            https::retry_read::<Vec<u8>>(
                || Err(std::io::Error::new(
                    std::io::ErrorKind::ConnectionReset,
                    "invalid peer certificate after timeout"
                )
                .into()),
                |_| panic!("trust failure")
            )
            .is_err()
        );
        assert!(crate::strict_json::decode::<Release>(br#"{"name":"rake","version":"13.4.2","sha":"a","sha":"b","platform":"ruby","yanked":false,"gem_uri":"not-used"}"#).is_err());
    }

    #[test]
    fn the_reviewed_archive_is_local_and_must_produce_the_exact_runtime() -> Result<()> {
        let initial = stable("13.4.1")?;
        let release = release();
        for (case, expected_probes, expected_installs) in [
            ("bad-hash", 0, 0),
            ("drift", 1, 0),
            ("failed", 1, 1),
            ("wrong-version", 2, 1),
            ("ok", 2, 1),
        ] {
            let mut probes = 0;
            let mut installs = 0;
            let result = install(
                &release,
                &initial,
                |url| {
                    assert_eq!(url, "https://rubygems.org/gems/rake-13.4.2.gem");
                    if case == "bad-hash" {
                        return Ok(vec![1]);
                    }
                    Ok(b"fixture".to_vec())
                },
                || {
                    probes += 1;
                    if (probes == 1 && case != "drift") || case == "wrong-version" {
                        Ok(initial.clone())
                    } else {
                        stable("13.4.2")
                    }
                },
                |path| {
                    installs += 1;
                    assert!(path.is_absolute() && path.ends_with("rake-13.4.2.gem"));
                    assert_eq!(std::fs::read(path)?, b"fixture");
                    if case == "failed" {
                        bail!("installation failed")
                    };
                    Ok(())
                },
            );
            assert_eq!(probes, expected_probes, "{case} {result:?}");
            assert_eq!(installs, expected_installs, "{case} {result:?}");
            assert_eq!(result.is_ok(), case == "ok", "{case} {result:?}");
        }
        assert!(
            install(
                &release,
                &stable("13.4.2")?,
                |_| panic!("download"),
                || panic!("probe"),
                |_| panic!("installation")
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn concurrent_writes_to_the_staged_package_are_blocked_or_detected() -> Result<()> {
        let mut installed = false;
        let mut probes = 0;
        let result = install(
            &release(),
            &stable("13.4.1")?,
            |_| Ok(b"fixture".to_vec()),
            || {
                probes += 1;
                stable(if probes == 1 { "13.4.1" } else { "13.4.2" })
            },
            |path| {
                installed = true;
                let change = std::fs::write(path, b"changed");
                #[cfg(windows)]
                assert!(change.is_err(), "Expected archive write exclusion");
                #[cfg(unix)]
                change?;
                Ok(())
            },
        );
        assert!(installed);
        #[cfg(windows)]
        assert_eq!(result?, stable("13.4.2")?);
        #[cfg(unix)]
        ensure!(result.unwrap_err().to_string().contains("archive changed"));
        Ok(())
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
