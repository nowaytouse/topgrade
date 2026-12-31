//! Pin one stable release before fetching either Windows deployment artifact.
use super::{CancellationToken, MAX_BUNDLE, MAX_DEPENDENCIES};
use anyhow::{Context, Result, ensure};
use reqwest::{
    Response,
    header::{CONTENT_RANGE, LOCATION},
};
use std::{
    fs::File,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use studio_core::{
    https::{self, BodySize},
    input::{self, Access},
    output::Workspace,
};

const API: &str = "https://api.github.com/repos/microsoft/winget-cli/releases/latest";
const BUNDLE: &str = "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle";
const ARCHIVE: &str = "DesktopAppInstaller_Dependencies.zip";
const MAX_METADATA: u64 = 2 * 1024 * 1024;

struct Asset {
    name: &'static str,
    url: String,
    digest: String,
    size: u64,
}
struct Release {
    tag: String,
    bundle: Asset,
    archive: Asset,
}

fn select(bytes: &[u8]) -> Result<Release> {
    ensure!(
        bytes.len() as u64 <= MAX_METADATA,
        "Oversized WinGet release metadata"
    );
    let metadata: serde_json::Value = studio_core::json::decode(bytes)?;
    ensure!(
        metadata["draft"] == false && metadata["prerelease"] == false,
        "Expected a stable WinGet release"
    );
    let tag = metadata["tag_name"]
        .as_str()
        .context("Missing WinGet release tag")?;
    ensure!(
        studio_core::revision::stable_version(tag)
            .is_some_and(|parts| parts.into_iter().all(|value| u32::try_from(value).is_ok())),
        "Invalid WinGet release version"
    );
    let assets = metadata["assets"]
        .as_array()
        .context("Missing WinGet release assets")?;
    let pick = |name: &'static str, limit| -> Result<Asset> {
        let mut matching = assets.iter().filter(|asset| {
            asset["name"]
                .as_str()
                .is_some_and(|n| n.eq_ignore_ascii_case(name))
        });
        let asset = matching
            .next()
            .with_context(|| format!("Missing WinGet asset {name}"))?;
        ensure!(matching.next().is_none(), "Ambiguous WinGet asset {name}");
        let url = format!("https://github.com/microsoft/winget-cli/releases/download/{tag}/{name}");
        let (size, digest) = https::github_asset(asset, &url, limit)?;
        ensure!(size >= 1024, "Unexpectedly small WinGet download");
        Ok(Asset {
            name,
            url,
            size,
            digest: digest.to_owned(),
        })
    };
    Ok(Release {
        tag: tag.to_owned(),
        bundle: pick(BUNDLE, MAX_BUNDLE)?,
        archive: pick(ARCHIVE, MAX_DEPENDENCIES)?,
    })
}

pub(crate) struct Fetched {
    pub tag: String,
    pub bundle: PathBuf,
    pub archive: PathBuf,
    _held: [File; 2],
}

async fn response(
    url: &str,
    limit: u64,
    timeout: Duration,
    redirects: &'static [&'static str],
) -> Result<Response> {
    let client = https::builder(timeout, redirects).build()?;
    for attempt in 1..=3 {
        let requested = client.get(url).send().await;
        if let Ok(reply) = &requested {
            https::check_backoff(
                reply.status(),
                reply.headers(),
                Duration::from_secs(attempt),
            )?;
        }
        let requested = requested
            .and_then(Response::error_for_status)
            .map_err(reqwest::Error::without_url);
        match requested {
            Ok(reply) => {
                https::admit(
                    reply.status(),
                    reply.headers().contains_key(CONTENT_RANGE),
                    reply.headers().contains_key(LOCATION),
                    reply.content_length(),
                    limit,
                )?;
                return Ok(reply);
            }
            Err(error) => {
                let Some(delay) = https::retry_delay(attempt, &error) else {
                    return Err(error.into());
                };
                tokio::time::sleep(delay).await;
            }
        }
    }
    unreachable!()
}

async fn body(
    mut response: Response,
    target: &mut impl Write,
    limit: u64,
    cancel: &CancellationToken,
) -> Result<()> {
    let mut size = BodySize::new(response.content_length(), limit);
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(reqwest::Error::without_url)?
    {
        ensure!(!cancel.is_cancelled(), "WinGet download cancelled");
        size.accept(&chunk)?;
        target.write_all(&chunk)?;
    }
    size.finish()?;
    Ok(())
}

impl Asset {
    fn verified(&self, path: &Path) -> Result<File> {
        let file = input::open(path, self.size, Access::Snapshot)?;
        ensure!(
            file.metadata()?.len() == self.size
                && input::hash_snapshot(path, &file)? == self.digest,
            "WinGet {} size or checksum mismatch",
            self.name
        );
        Ok(file)
    }

    async fn download(
        &self,
        workspace: &Workspace,
        cancel: &CancellationToken,
    ) -> Result<(PathBuf, File)> {
        ensure!(!cancel.is_cancelled(), "WinGet download cancelled");
        // Finish any safe GET retry before creating the destination.
        let reply = response(
            &self.url,
            self.size,
            Duration::from_secs(600),
            https::GITHUB_ASSETS,
        )
        .await?;
        ensure!(
            reply.content_length().is_none_or(|n| n == self.size),
            "Changed WinGet asset length"
        );
        workspace.verify()?;
        let path = workspace.path().join(self.name);
        let mut file = File::create_new(&path)?;
        body(reply, &mut file, self.size, cancel).await?;
        file.sync_all()?;
        drop(file);
        workspace.verify()?;
        let verified = self.verified(&path)?;
        Ok((path, verified))
    }
}

pub(crate) fn fetch(
    workspace: &Workspace,
    cancel: &CancellationToken,
    progress: impl Fn(&str, &str),
) -> Result<Fetched> {
    ensure!(!cancel.is_cancelled(), "WinGet download cancelled");
    let runtime = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let result = runtime.block_on(async {
        let task = async {
            let mut bytes = Vec::new();
            let reply = tokio::time::timeout(
                Duration::from_secs(75),
                response(API, MAX_METADATA, Duration::from_secs(60), &[]),
            )
            .await??;
            body(reply, &mut bytes, MAX_METADATA, cancel).await?;
            let release = select(&bytes)?;
            progress(&release.tag, BUNDLE);
            let (bundle, first) = tokio::time::timeout(
                Duration::from_secs(630),
                release.bundle.download(workspace, cancel),
            )
            .await??;
            progress(&release.tag, ARCHIVE);
            let (archive, second) = tokio::time::timeout(
                Duration::from_secs(630),
                release.archive.download(workspace, cancel),
            )
            .await??;
            Ok(Fetched {
                tag: release.tag,
                bundle,
                archive,
                _held: [first, second],
            })
        };
        let mut task = std::pin::pin!(task);
        // Keep cancellation responsive even during DNS or a stalled read.
        loop {
            ensure!(!cancel.is_cancelled(), "WinGet download cancelled");
            if let Ok(result) = tokio::time::timeout(Duration::from_millis(75), &mut task).await {
                return result;
            }
        }
    });
    runtime.shutdown_timeout(Duration::from_secs(1));
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    // Projected public release fields only. No installer or network is required.
    const EXAMPLE:&[u8]=br#"
{
  "tag_name": "v1.30.320",
  "prerelease": false,
  "draft": false,
  "assets": [
    {
      "name": "DesktopAppInstaller_Dependencies.zip",
      "size": 97803581,
      "digest": "sha256:30201a7a84d2204ec2f22729794f86f726cde5c6f33437d1e54a2bc113b500a0",
      "state": "uploaded",
      "browser_download_url": "https://github.com/microsoft/winget-cli/releases/download/v1.30.320/DesktopAppInstaller_Dependencies.zip"
    },
    {
      "name": "Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle",
      "size": 219133260,
      "digest": "sha256:b2e5161a4e767b18965712a709ddb1b9c01e277a315deb0e125637fa2e627a3c",
      "state": "uploaded",
      "browser_download_url": "https://github.com/microsoft/winget-cli/releases/download/v1.30.320/Microsoft.DesktopAppInstaller_8wekyb3d8bbwe.msixbundle"
    }
  ]
}
"#;

    #[test]
    fn release_requires_both_exact_assets_from_one_stable_tag() -> Result<()> {
        let selected = select(EXAMPLE)?;
        assert_eq!(selected.tag, "v1.30.320");
        assert_eq!(selected.bundle.size, 219133260);
        assert_eq!(selected.archive.size, 97803581);
        assert_eq!(selected.bundle.name, BUNDLE);
        let source: Value = serde_json::from_slice(EXAMPLE)?;
        for (pointer, replacement) in [
            ("/draft", json!(true)),
            ("/prerelease", json!(true)),
            ("/tag_name", json!("v1.30.321")),
            ("/tag_name", json!("v1.30.320/../")),
            ("/assets/0/state", json!("open")),
            ("/assets/0/name", json!("another.zip")),
            ("/assets/1/digest", Value::Null),
            (
                "/assets/0/digest",
                json!(format!("sha256:{}", "x".repeat(64))),
            ),
            ("/assets/0/size", json!(MAX_DEPENDENCIES + 1)),
            ("/assets/1/size", json!(511)),
            (
                "/assets/1/browser_download_url",
                json!("https://github.com/other/repo/asset.msixbundle"),
            ),
        ] {
            let mut copy = source.clone();
            *copy.pointer_mut(pointer).unwrap() = replacement;
            assert!(select(&serde_json::to_vec(&copy)?).is_err(), "{pointer}");
        }
        let mut twice = source.clone();
        let mut duplicate = source["assets"][0].clone();
        duplicate["name"] = json!(ARCHIVE.to_ascii_lowercase());
        twice["assets"].as_array_mut().unwrap().push(duplicate);
        assert!(select(&serde_json::to_vec(&twice)?).is_err());
        let conflicting =
            std::str::from_utf8(EXAMPLE)?.replace(r#""draft":"#, r#""dra\u0066t":true,"draft":"#);
        assert!(select(conflicting.as_bytes()).is_err());
        Ok(())
    }

    #[test]
    fn cancelled_bootstrap_never_fetches_and_same_length_replacement_fails() -> Result<()> {
        let work = Workspace::new("winget-asset-")?;
        let token = CancellationToken::default();
        token.cancel();
        assert!(fetch(&work, &token, |_, _| panic!("unexpected download")).is_err());
        assert_eq!(std::fs::read_dir(work.path())?.count(), 0);
        let file = work.path().join(BUNDLE);
        let mut asset = select(EXAMPLE)?.bundle;
        asset.size = 7;
        asset.digest = input::sha256(&b"package"[..], 7)?;
        std::fs::write(&file, b"package")?;
        drop(asset.verified(&file)?);
        std::fs::write(&file, b"changed")?;
        assert!(asset.verified(&file).is_err());
        Ok(())
    }
}
