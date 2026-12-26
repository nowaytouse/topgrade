//! Fetch only public, versioned releases and commit-addressed brush catalogs.
//! The GitHub HTML endpoints also work without an API token or remaining API quota.
use super::*;
use regex::Regex;
use reqwest::blocking::Client;
use std::{
    io::{self, Read},
    time::Duration,
};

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
        let response = client.get(url).send()?;
        if transient_metadata_status(response.status()) && attempts < 2 {
            std::thread::sleep(Duration::from_secs(1 << attempts));
            attempts += 1;
            continue;
        }
        break response.error_for_status()?;
    };
    let location = response.url().to_string();
    let mut body = String::new();
    response.take(5_000_001).read_to_string(&mut body)?;
    ensure!(body.len() <= 5_000_000, "Oversize Krita metadata");
    Ok((location, body))
}
pub(super) fn parse_assets(tag: &str, page: &str) -> Result<Map> {
    let link = format!("/nowaytouse/krita-plugins/releases/download/{tag}/");
    let digest = Regex::new(r"sha256:([a-f0-9]{64})\b")?;
    let mut hashes = Map::new();
    for row in page.split("<li ") {
        let Some((_, rest)) = row.split_once(&format!("href=\"{link}")) else {
            continue;
        };
        let (name, _) = rest.split_once('"').context("Bad GitHub attachment")?;
        let Some(hash) = digest.captures(rest) else { continue };
        ensure!(
            hashes.insert(name.into(), hash[1].into()).is_none(),
            "Duplicate GitHub asset"
        );
    }
    Ok(hashes)
}
impl Remote {
    pub fn fetch() -> Result<Self> {
        let client = Client::builder()
            .https_only(true)
            .user_agent("Topgrade Krita resources")
            .connect_timeout(Duration::from_secs(15))
            .timeout(Duration::from_secs(300))
            .build()?;
        let (location, _) = text(&client, &format!("{HUB}/releases/latest"))?;
        let tag = location
            .strip_prefix(&format!("{HUB}/releases/tag/"))
            .context("Unexpected Krita release location")?;
        let version = Version::parse(tag.strip_prefix('v').context("Invalid release tag")?)?;
        ensure!(
            version.pre.is_empty() && version.build.is_empty(),
            "Expected a stable plugin release"
        );
        let (_, page) = text(&client, &format!("{HUB}/releases/expanded_assets/{tag}"))?;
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
        let (_, page) = text(&client, HUB)?;
        ensure!(page.contains(r#""defaultBranch":"main""#), "Unexpected Krita branch");
        let revision = Regex::new(r#""currentOid":"([a-f0-9]{40})""#)?
            .captures(&page)
            .context("Cannot pin brush catalog")?[1]
            .to_owned();
        let (_, data) = text(
            &client,
            &format!("https://raw.githubusercontent.com/nowaytouse/krita-plugins/{revision}/brushes.json"),
        )?;
        Ok(Self {
            client,
            version,
            hashes,
            revision,
            catalog: serde_json::from_str(&data)?,
        })
    }

    fn download(&self, url: &str, path: &Path, limit: u64) -> Result<()> {
        let mut file = fs::File::create_new(path)?;
        let resp = self
            .client
            .get(url)
            .send()
            .and_then(|r| r.error_for_status())
            .map_err(|e| e.without_url())?;
        ensure!(
            resp.content_length().unwrap_or(0) <= limit,
            "Oversize resource download"
        );
        let count = io::copy(&mut resp.take(limit + 1), &mut file)?;
        ensure!(count > 0 && count <= limit, "Invalid resource download size");
        Ok(())
    }
    pub fn plugin(&self, name: &str, dest: &Path) -> Result<()> {
        self.download(
            &format!("{HUB}/releases/download/v{}/{name}", self.version),
            dest,
            512 << 20,
        )?;
        ensure!(sha(dest)? == self.hashes[name], "Plugin checksum mismatch");
        Ok(())
    }

    pub fn brush(&self, name: &str, source: &Value, item: &Value, dest: &Path) -> Result<()> {
        // The local snapshot, never a feed value, selects the download host, repository and member.
        let url = match field(source, "kind")? {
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
                    let url = if base.starts_with("https://www.dropbox.com/scl/") {
                        let (_, html) = text(&self.client, field(source, "url")?)?;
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
                    self.download(&url, &cache, 256 << 20)?;
                }
                let member = field(source, "member")?;
                if member.is_empty() {
                    fs::copy(cache, dest)?;
                } else {
                    let mut zip = zip::ZipArchive::new(fs::File::open(cache)?)?;
                    zip.validate_header_consistency()?;
                    let file = zip.by_name(member)?;
                    ensure!(
                        !file.is_symlink() && member.ends_with(".bundle") && file.size() <= 128 << 20,
                        "Unexpected bundle member"
                    );
                    let mut out = fs::File::create_new(dest)?;
                    ensure!(
                        io::copy(&mut file.take((128 << 20) + 1), &mut out)? <= 128 << 20,
                        "Oversize brush member"
                    );
                }
                return Ok(());
            }
            _ => bail!("Unsupported brush channel"),
        };
        self.download(&url, dest, 512 << 20)
    }
}
