//! Resolve reviewed, annotated SHA pins without spending unauthenticated GitHub API quota.
//! No tags for a repository are executed. Changes only go into the review copy.
use color_eyre::eyre::{Result, ensure, eyre};
use regex::Regex;
use std::collections::BTreeMap;

type Tags = BTreeMap<String, String>;
fn stable(tag: &str) -> Option<Vec<u32>> {
    let parts = tag
        .strip_prefix('v')
        .unwrap_or(tag)
        .split('.')
        .map(str::parse)
        .collect::<Result<Vec<u32>, _>>()
        .ok()?;
    (3..=4).contains(&parts.len()).then_some(parts)
}
fn parse(list: &str) -> Tags {
    let mut tags = Tags::new();
    for line in list.lines() {
        let Some((sha, reference)) = line.split_once("\trefs/tags/") else {
            continue;
        };
        if sha.len() != 40 || !sha.bytes().all(|b| b.is_ascii_hexdigit()) {
            continue;
        }
        let tag = reference.trim_end_matches("^{}");
        if stable(tag).is_some() && (tag != reference || !tags.contains_key(tag)) {
            tags.insert(tag.to_owned(), sha.to_owned());
        }
    }
    tags
}
pub(super) fn refresh(
    input: &str,
    cache: &mut BTreeMap<String, Tags>,
    mut load: impl FnMut(&str) -> Result<String>,
) -> Result<String> {
    let uses = Regex::new(
        r"(?m)^[ \t]*(?:-[ \t]*)?uses:[ \t]*([a-zA-Z0-9_-]+/[a-zA-Z0-9_.-]+)(?:/[a-zA-Z0-9_./-]+)?@([0-9a-f]{40})[ \t]+#[ \t]*(v?[0-9]+(?:\.[0-9]+){2,3})(?:[ \t\r]|$)",
    )?;
    let mut result = String::new();
    let mut pos = 0;
    for entry in uses.captures_iter(input) {
        let repo = &entry[1];
        let old = &entry[3];
        let ver = stable(old).ok_or_else(|| eyre!("Invalid version annotation for {repo}"))?;
        if !cache.contains_key(repo) {
            cache.insert(repo.into(), parse(&load(repo)?));
        }
        let tags = &cache[repo];
        ensure!(
            tags.get(old).is_some_and(|sha| sha == &entry[2]),
            "{repo}: tag {old} missing or moved, preserving pin"
        );
        let (tag, sha) = tags
            .iter()
            .filter(|(t, _)| t.starts_with('v') == old.starts_with('v') && t.split('.').count() == ver.len())
            .max_by_key(|(t, _)| stable(t))
            .ok_or_else(|| eyre!("Missing stable tag"))?;
        if stable(tag) <= Some(ver) {
            continue;
        }
        let hash = entry.get(2).unwrap();
        let label = entry.get(3).unwrap();
        result.push_str(&input[pos..hash.start()]);
        result.push_str(sha);
        result.push_str(&input[hash.end()..label.start()]);
        result.push_str(tag);
        pos = label.end();
    }
    result.push_str(&input[pos..]);
    Ok(result)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn peels_annotated_tags_and_never_tracks_beta_or_moved_tags() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let c = "c".repeat(40);
        let remote = format!(
            "{a}\trefs/tags/v1.8.0\n{a}\trefs/tags/v1.10.0\n{b}\trefs/tags/v1.10.0^{{}}\n{c}\trefs/tags/v2.0.0-beta"
        );
        let line = format!("  - uses: owner/repo/action@{a} # v1.8.0 (comment)\r\n");
        let actual = refresh(&line, &mut BTreeMap::new(), |_| Ok(remote.clone())).unwrap();
        assert_eq!(
            actual,
            format!("  - uses: owner/repo/action@{b} # v1.10.0 (comment)\r\n")
        );
        assert!(refresh(&line, &mut BTreeMap::new(), |_| Ok(format!("{c}\trefs/tags/v1.8.0"))).is_err());
    }
}
