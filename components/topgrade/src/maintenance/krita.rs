//! KDE CI release identity shared by the DMG and Windows installer paths.
//! Listing order and lexicographic Git IDs are not evidence of freshness.
use crate::revision::Revision;
use color_eyre::eyre::{Result, bail, ensure};
use regex::Regex;
use std::{collections::BTreeMap, sync::LazyLock};

pub(crate) const MAC: &str = "https://cdn.kde.org/ci-builds/graphics/krita/master/macos-universal/";
pub(crate) const WINDOWS: &str = "https://cdn.kde.org/ci-builds/graphics/krita/master/windows/";
pub(crate) const CDN_HOSTS: &[&str] = &["cdn.kde.org", "origin.cdn.kde.org"];
pub(crate) const MAX_LISTING: u64 = 8 * 1024 * 1024;

#[derive(Debug)]
pub(crate) struct Release {
    pub(crate) name: String,
    pub(crate) version: String,
    pub(crate) sha: String,
    pub(crate) url: String,
    #[cfg(target_os = "macos")]
    pub(crate) modified_utc: Option<String>,
}

pub(crate) fn valid_next_version(version: &str) -> bool {
    static VERSION: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\A(?:[6-9]|[1-9][0-9]+)\.[0-9]+\.[0-9]+(?:[-+][a-zA-Z0-9][a-zA-Z0-9.+_-]*)?\z")
            .expect("valid Krita Next version pattern")
    });
    VERSION.is_match(version)
}

pub(crate) fn listing(html: &str, channel: &str) -> Result<Vec<Release>> {
    ensure!(
        html.len() as u64 <= MAX_LISTING,
        "KDE CI listing exceeds its size limit"
    );
    static LINK: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?i)<a[ \t\r\n]+([^<>]+)>[^<]*</a>"#).expect("KDE artifact anchor"));
    // Only quoted attributes are part of the directory listing format. Skip
    // attributes as complete values so text, title and data-href cannot be links.
    static ATTRIBUTE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"\A([a-zA-Z_:][a-zA-Z0-9_:.-]*)\s*=\s*(?:"([^"]*)"|'([^']*)')(?:\s+|\z)"#)
            .expect("KDE artifact attributes")
    });
    static DMG: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"(?i)\Akrita-([a-z0-9][a-z0-9.+_-]{0,96})-([a-f0-9]{7,40})\.dmg\z").expect("KDE DMG")
    });
    static EXE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\Akrita-x64-([0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.]+)?)-([a-f0-9]{7,40})-setup\.exe\z")
            .expect("KDE x64 installer")
    });
    let (pattern, maximum) = match channel {
        MAC => (&*DMG, 20),
        WINDOWS => (&*EXE, 1),
        _ => bail!("Unsupported KDE CI channel"),
    };
    let mut candidates = BTreeMap::new();
    'links: for tag in LINK.captures_iter(html) {
        let mut attrs = tag.get(1).expect("KDE artifact attributes").as_str();
        let mut link = None;
        while !attrs.is_empty() {
            let Some(pair) = ATTRIBUTE.captures(attrs) else {
                continue 'links;
            };
            if pair[1].eq_ignore_ascii_case("href") {
                ensure!(link.is_none(), "Ambiguous KDE CI anchor");
                link = pair.get(2).or_else(|| pair.get(3)).map(|m| m.as_str());
            }
            attrs = &attrs[pair[0].len()..];
        }
        let Some(href) = link else { continue };
        let name = href.strip_prefix(channel).unwrap_or(href);
        let Some(parts) = pattern.captures(name) else { continue };
        if name.len() > 180 || name.contains("..") || (channel == MAC && !valid_next_version(&parts[1])) {
            continue;
        }
        base_version(&parts[1])?;
        let sha = parts[2].to_ascii_lowercase();
        ensure!(valid_sha(&sha), "Invalid KDE build ID");
        let url = format!("{channel}{name}");
        ensure!(
            studio_core::network::trusted_https(&url, CDN_HOSTS),
            "Untrusted KDE release URL"
        );
        candidates.entry(name).or_insert_with(|| Release {
            name: name.into(),
            version: parts[1].into(),
            sha,
            url,
            #[cfg(target_os = "macos")]
            modified_utc: None,
        });
        ensure!(candidates.len() <= maximum, "Ambiguous KDE CI listing");
    }
    ensure!(!candidates.is_empty(), "No matching official Krita Next artifact");
    Ok(candidates.into_values().collect())
}

pub(crate) fn base_version(version: &str) -> Result<Vec<u32>> {
    let base = version.split_once('-').map_or(version, |(base, _)| base);
    let base = base
        .split(|character: char| !character.is_ascii_digit() && character != '.')
        .next()
        .unwrap_or_default();
    let parts = crate::revision::version_numbers(base)?;
    ensure!((2..=4).contains(&parts.len()), "Invalid Krita base version");
    Ok(parts)
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Relation {
    Same,
    Newer,
    Older,
    Diverged,
}

pub(crate) fn valid_sha(sha: &str) -> bool {
    (7..=40).contains(&sha.len()) && sha.bytes().all(|byte| byte.is_ascii_hexdigit())
}

pub(crate) fn merge_url(local: &str, remote: &str) -> Result<String> {
    ensure!(valid_sha(local) && valid_sha(remote), "Invalid Krita revision");
    Ok(format!(
        "https://invent.kde.org/api/v4/projects/graphics%2Fkrita/repository/merge_base?refs%5B%5D={local}&refs%5B%5D={remote}"
    ))
}

pub(crate) fn merge_relation(local: &str, remote: &str, bytes: &[u8]) -> Result<Relation> {
    #[derive(serde::Deserialize)]
    struct Base {
        id: String,
    }
    let base: Base = crate::strict_json::decode(bytes)?;
    relation_from_base(local, remote, &base.id)
}

pub(crate) fn relation_from_base(local: &str, remote: &str, base: &str) -> Result<Relation> {
    ensure!(
        base.len() == 40 && valid_sha(base) && valid_sha(local) && valid_sha(remote),
        "Invalid KDE merge-base evidence"
    );
    let base = base.to_ascii_lowercase();
    let base = Revision::full(&base)?;
    let matches = |id: &str| Revision::advertised(&id.to_ascii_lowercase()).is_ok_and(|value| value.matches(base));
    Ok(match (matches(local), matches(remote)) {
        (true, true) => Relation::Same,
        (true, false) => Relation::Newer,
        (false, true) => Relation::Older,
        (false, false) => Relation::Diverged,
    })
}

#[cfg(any(windows, test))]
pub(crate) fn windows_build<'a>(product: &'a str, selected: &Release) -> Result<(&'a str, bool)> {
    static VERSION: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r"\A[0-9]+\.[0-9]+\.[0-9]+(?:-[A-Za-z0-9.]+)?\z").expect("KDE ProductVersion"));
    let (version, build) = product
        .split_once(' ')
        .ok_or_else(|| color_eyre::eyre::eyre!("Expected Krita ProductVersion with one Git build"))?;
    ensure!(
        VERSION.is_match(version) && !version.contains(".."),
        "Invalid Krita ProductVersion"
    );
    let build = build
        .strip_prefix('(')
        .and_then(|s| s.strip_suffix(')'))
        .unwrap_or(build);
    let id = build
        .strip_prefix("git ")
        .filter(|s| valid_sha(s))
        .ok_or_else(|| color_eyre::eyre::eyre!("Invalid or ambiguous Krita build ID"))?;
    let installed = base_version(version)?;
    let target = base_version(&selected.version)?;
    ensure!(
        installed.len() == 3 && installed <= target,
        "Invalid or newer installed Krita version"
    );
    let observed = id.to_ascii_lowercase();
    let installed_id = Revision::advertised(&observed)?;
    let selected_id = Revision::advertised(&selected.sha)?;
    let matched = selected_id.matches(installed_id);
    ensure!(
        !(matched || installed_id.matches(selected_id)) || installed == target,
        "Installed Krita version disagrees with selected build"
    );
    Ok((id, matched))
}

#[cfg(any(windows, test))]
pub(crate) fn windows_update(
    product: &str,
    selected: &Release,
    lookup: impl FnOnce(&str) -> Result<Vec<u8>>,
) -> Result<bool> {
    let (installed, current) = windows_build(product, selected)?;
    if current {
        return Ok(false);
    }
    let installed = installed.to_ascii_lowercase();
    let response = lookup(&merge_url(&installed, &selected.sha)?)?;
    ensure!(response.len() <= 32 * 1024, "Oversized KDE merge-base response");
    match merge_relation(&installed, &selected.sha, &response)? {
        Relation::Same => Ok(false),
        Relation::Newer => Ok(true),
        _ => bail!("The selected Krita build is not a verified descendant of the installed build"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    const MAC_FILE: &str = "krita-6.1.0-prealpha-32bfa3f.dmg";
    const WIN_FILE: &str = "krita-x64-6.1.0-prealpha-32bfa3fd-setup.exe";
    fn anchor(href: &str) -> String {
        format!(r#"<a class="dl" href='{href}'>download</a>"#)
    }

    #[test]
    fn each_channel_accepts_only_its_own_unambiguous_packages() -> Result<()> {
        let mixed = format!(
            "{}{}{}{}",
            anchor(MAC_FILE),
            anchor(WIN_FILE),
            anchor(&format!("{MAC}{MAC_FILE}")),
            anchor(&format!("{WINDOWS}{WIN_FILE}"))
        );
        let mac = listing(&mixed, MAC)?;
        let win = listing(&mixed, WINDOWS)?;
        assert_eq!(mac.len(), 1);
        assert_eq!(win.len(), 1);
        assert_eq!(mac[0].name, MAC_FILE);
        assert_eq!(win[0].url, format!("{WINDOWS}{WIN_FILE}"));
        assert_eq!(mac[0].version, win[0].version);
        assert!(listing(&mixed, "https://outside.invalid/").is_err());
        for entry in [
            anchor(&format!("{MAC}{WIN_FILE}")),
            anchor(&format!("https://outside.invalid/{WIN_FILE}")),
            anchor(&format!("../{WIN_FILE}")),
            anchor(&format!("{WIN_FILE}?sig=fixture")),
            format!("<a data-href='{WIN_FILE}'>no link</a>"),
            format!(r#"<a title=" href='{WIN_FILE}'">no link</a>"#),
            format!("<a href='{WIN_FILE}' href='{WIN_FILE}'>ambiguous</a>"),
            anchor(&WIN_FILE.replace("x64", "arm64")),
            anchor(&WIN_FILE.replace("32bfa3fd", "abcdef")),
            format!(
                "{}{}",
                anchor(WIN_FILE),
                anchor(&WIN_FILE.replace("32bfa3fd", "fffffff"))
            ),
        ] {
            assert!(listing(&entry, WINDOWS).is_err(), "{entry}");
        }
        assert!(listing(&anchor("krita-5.4.0-prealpha-123abcd.dmg"), MAC).is_err());
        let many: String = (0..=20)
            .map(|id| anchor(&format!("krita-6.1.0-{id:08x}.dmg")))
            .collect();
        assert!(listing(&many, MAC).is_err());
        assert!(listing(&"x".repeat(MAX_LISTING as usize + 1), MAC).is_err());
        Ok(())
    }

    #[test]
    fn no_release_can_be_newer_from_hash_order_alone() -> Result<()> {
        let old = "f".repeat(40);
        let new = "1".repeat(40);
        assert!(merge_url("branch/main", &new).is_err());
        assert!(merge_url(&old, &new)?.ends_with(&new));
        let proof = |id: &str| format!(r#"{{"id":"{id}"}}"#);
        assert_eq!(merge_relation(&old, &new, proof(&old).as_bytes())?, Relation::Newer);
        assert_eq!(merge_relation(&old, &new, proof(&new).as_bytes())?, Relation::Older);
        assert_eq!(
            merge_relation(&old, &new, proof(&"8".repeat(40)).as_bytes())?,
            Relation::Diverged
        );
        assert_eq!(merge_relation(&old, &old[..7], proof(&old).as_bytes())?, Relation::Same);
        let duplicate = format!(r#"{{"id":"{old}","id":"{new}"}}"#);
        assert!(merge_relation(&old, &new, duplicate.as_bytes()).is_err());
        assert!(merge_relation(&old, &new, proof(&old[..7]).as_bytes()).is_err());
        Ok(())
    }

    #[test]
    fn the_selected_windows_version_and_full_advertised_id_must_survive_readback() -> Result<()> {
        let win = listing(&anchor(WIN_FILE), WINDOWS)?.pop().unwrap();
        assert!(!windows_update("6.1.0-prealpha (git 32bfa3fd)", &win, |_| panic!(
            "no repeated lookup"
        ))?);
        let prior = "6.0.1 (git 1234567)";
        let evidence = |id: &str| format!(r#"{{"id":"{id:0<40}"}}"#).into_bytes();
        assert!(windows_update(prior, &win, |url| {
            assert!(url.ends_with("refs%5B%5D=1234567&refs%5B%5D=32bfa3fd"));
            Ok(evidence("1234567"))
        })?);
        for id in ["32bfa3fd", "ffffff0"] {
            assert!(windows_update(prior, &win, |_| Ok(evidence(id))).is_err());
        }
        assert!(windows_update(prior, &win, |_| bail!("network unavailable")).is_err());
        assert!(windows_build("6.1.0-prealpha (git 32bfa3fd)", &win)?.1);
        assert!(windows_build("6.1.0 git 32BFA3FD1", &win)?.1);
        assert!(!windows_build("6.0.1 (git 1234567)", &win)?.1);
        let shorter = "6.1.0 (git 32bfa3f)";
        assert!(!windows_build(shorter, &win)?.1);
        assert!(!windows_update(shorter, &win, |url| {
            assert!(url.ends_with("refs%5B%5D=32bfa3f&refs%5B%5D=32bfa3fd"));
            Ok(evidence("32bfa3fd"))
        })?);
        assert!(windows_update(shorter, &win, |_| bail!("network unavailable")).is_err());
        assert!(windows_update(shorter, &win, |_| Ok(evidence("ffffff0"))).is_err());
        for value in [
            "6.0.0 (git 32bfa3f)",
            "6.1.0 git 32bfa3fd git 1234567",
            "6.1.0 git 32bfa3fd-dirty",
            "6.0.0 git 32bfa3fd",
            "6.2.0 git 1234567",
            "6.1.0",
            "6.1.0unrelated git 32bfa3fd",
        ] {
            assert!(windows_build(value, &win).is_err(), "{value}");
        }
        Ok(())
    }
}
