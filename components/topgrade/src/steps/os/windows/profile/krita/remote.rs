//! Fetch only public, versioned releases and commit-addressed brush catalogs.
//! The GitHub HTML endpoints also work without an API token or remaining API quota.
use super::*;
use crate::maintenance::https;
use regex::Regex;
use reqwest::blocking::Client;
use std::time::Duration;

const HUB: &str = "https://github.com/nowaytouse/krita-plugins";
pub(super) struct Remote {
    pub(super) client: Client,
    pub version: Version,
    pub hashes: Map,
    pub revision: String,
    pub catalog: BTreeMap<String, Value>,
}
fn transient_metadata_status(status: reqwest::StatusCode) -> bool {
    matches!(
        status,
        reqwest::StatusCode::BAD_GATEWAY
            | reqwest::StatusCode::SERVICE_UNAVAILABLE
            | reqwest::StatusCode::GATEWAY_TIMEOUT
    )
}

fn text(client: &Client, url: &str) -> Result<(String, String)> {
    let mut attempts = 0;
    let response = loop {
        crate::ctrlc::check()?;
        let response = client.get(url).send().map_err(reqwest::Error::without_url)?;
        if transient_metadata_status(response.status()) && attempts < 2 {
            let wait = Duration::from_secs(1 << attempts);
            studio_core::https::check_backoff(response.status(), response.headers(), wait)?;
            drop(response);
            crate::ctrlc::backoff(wait);
            attempts += 1;
            continue;
        }
        break response;
    };
    let location = response.url().to_string();
    let body = String::from_utf8(crate::maintenance::https::bytes(Ok(response), 5_000_000)?)?;
    Ok((location, body))
}
pub(super) fn parse_assets(tag: &str, page: &str) -> Result<Map> {
    Ok(studio_core::https::github_page_digests(
        "nowaytouse/krita-plugins",
        tag,
        page,
    )?)
}

const TIMEOUT: Duration = Duration::from_secs(300);

fn client(redirects: &'static [&'static str]) -> reqwest::blocking::ClientBuilder {
    reqwest::blocking::ClientBuilder::from(studio_core::https::builder(TIMEOUT, redirects))
        .user_agent("Topgrade Krita resources")
        .connect_timeout(Duration::from_secs(15))
        .timeout(TIMEOUT)
}

impl Remote {
    pub fn fetch() -> Result<Self> {
        let metadata = client(&[]).build()?;
        let (location, _) = text(&client(&["github.com"]).build()?, &format!("{HUB}/releases/latest"))?;
        let client = client(https::GITHUB_ASSETS).build()?;
        let tag = location
            .strip_prefix(&format!("{HUB}/releases/tag/"))
            .context("Unexpected Krita release location")?;
        let version = Version::parse(tag.strip_prefix('v').context("Invalid release tag")?)?;
        ensure!(
            version.pre.is_empty() && version.build.is_empty(),
            "Expected a stable plugin release"
        );
        let (_, page) = text(&metadata, &format!("{HUB}/releases/expanded_assets/{tag}"))?;
        let mut hashes = parse_assets(tag, &page)?;
        let (_, sums) = text(&client, &format!("{HUB}/releases/download/{tag}/SHA256SUMS"))?;
        ensure!(
            hashes.get("SHA256SUMS") == Some(&digest(sums.as_bytes())),
            "Unverified SHA256SUMS"
        );
        let mut seen = BTreeSet::new();
        for line in sums.lines() {
            let (hash, name) = line.split_once("  ").context("Malformed plugin checksums")?;
            ensure!(seen.insert(name), "Duplicate checksum");
            if name.ends_with("-fork.zip") {
                ensure!(
                    hashes.get(name).map(String::as_str) == Some(hash),
                    "Release checksum disagreement for {name}"
                );
            }
        }
        ensure!(
            hashes
                .keys()
                .filter(|k| k.ends_with("-fork.zip"))
                .all(|k| seen.contains(k.as_str())),
            "Missing release checksum"
        );
        hashes.retain(|name, _| name.ends_with("-fork.zip"));
        ensure!(!hashes.is_empty(), "No verified Krita forks");
        let (_, page) = text(&metadata, HUB)?;
        ensure!(page.contains(r#""defaultBranch":"main""#), "Unexpected Krita branch");
        let revision = Regex::new(r#""currentOid":"([a-f0-9]{40})""#)?
            .captures(&page)
            .context("Cannot pin brush catalog")?[1]
            .to_owned();
        let (_, data) = text(
            &metadata,
            &format!("https://raw.githubusercontent.com/nowaytouse/krita-plugins/{revision}/brushes.json"),
        )?;
        Ok(Self {
            client,
            version,
            hashes,
            revision,
            catalog: crate::strict_json::decode(data.as_bytes())?,
        })
    }

    fn download(client: &Client, url: &str, path: &Path, limit: u64) -> Result<()> {
        let mut file = fs::File::create_new(path)?;
        let resp = https::checked(client.get(url).send(), limit)?;
        https::copy_response(resp, &mut file, limit)?;
        file.sync_all()?;
        Ok(())
    }
    pub fn plugin(&self, name: &str, dest: &Path) -> Result<()> {
        Self::download(
            &self.client,
            &format!("{HUB}/releases/download/v{}/{name}", self.version),
            dest,
            512 << 20,
        )?;
        ensure!(sha(dest)? == self.hashes[name], "Plugin checksum mismatch");
        Ok(())
    }

    pub fn brush(&self, name: &str, source: &Value, item: &Value, dest: &Path) -> Result<()> {
        // The local snapshot, never a feed value, selects the download host, repository and member.
        let kind = field(source, "kind")?;
        let url = match kind {
            "head" => {
                let rev = field(item, "revision")?;
                ensure!(
                    rev.len() == 40 && rev.bytes().all(|b| b.is_ascii_hexdigit()),
                    "Invalid brush revision"
                );
                format!(
                    "https://raw.githubusercontent.com/{}/{rev}/{name}",
                    field(source, "repo")?
                )
            }
            "release" => {
                let tag = field(item, "tag")?;
                ensure!(
                    !tag.is_empty() && tag.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-".contains(&c)),
                    "Invalid release tag"
                );
                format!(
                    "https://github.com/{}/releases/download/{tag}/{name}",
                    field(source, "repo")?
                )
            }
            "web" => {
                let base = field(source, "download")?;
                let cache = dest.with_file_name(digest(base.as_bytes()));
                if !cache.exists() {
                    // Only the reviewed author links need provider-specific
                    // CDN redirects. Never reuse this client for GitHub.
                    let web = client(&[]).redirect(reqwest::redirect::Policy::limited(10)).build()?;
                    let url = if base.starts_with("https://www.dropbox.com/scl/") {
                        let (_, html) = text(&web, field(source, "url")?)?;
                        html.split("href=\"")
                            .filter_map(|s| s.split_once('"'))
                            .map(|(link, _)| link)
                            .find(|s| s.strip_prefix(base).is_some_and(|tail| tail.starts_with('?')))
                            .context("Missing author's Dropbox link")?
                            .replace("&amp;", "&")
                            .replace("dl=0", "dl=1")
                    } else {
                        base.to_owned()
                    };
                    Self::download(&web, &url, &cache, 256 << 20)?;
                }
                let member = field(source, "member")?;
                if member.is_empty() {
                    fs::copy(cache, dest)?;
                } else {
                    use crate::maintenance::archive as package;
                    let mut zip = package::open(crate::input::open_regular(&cache)?, 50_000)?;
                    let mut file = zip.by_name(member)?;
                    let mut limit = 128 << 20;
                    ensure!(
                        package::inspect(&mut file)? == member
                            && member.ends_with(".bundle")
                            && !file.is_dir()
                            && file.size() <= limit,
                        "Unexpected bundle member"
                    );
                    let mut out = fs::File::create_new(dest)?;
                    package::copy(file, &mut out, &mut limit, crate::ctrlc::interrupted)?;
                }
                return Ok(());
            }
            _ => bail!("Unsupported brush channel"),
        };
        if kind == "head" {
            Self::download(&client(&[]).build()?, &url, dest, 512 << 20)
        } else {
            Self::download(&self.client, &url, dest, 512 << 20)
        }
    }
}
