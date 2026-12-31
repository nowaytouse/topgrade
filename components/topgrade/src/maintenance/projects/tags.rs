//! Resolve reviewed, annotated SHA pins without spending unauthenticated GitHub API quota.
//! No tags for a repository are executed. Changes only go into the review copy.
use color_eyre::eyre::{Result, ensure, eyre};
use regex::Regex;
use std::collections::BTreeMap;

type Tags = BTreeMap<String, String>;
fn stable(tag: &str) -> Option<Vec<u32>> {
    use studio_core::revision::numeric_version;
    let text = tag.strip_prefix('v').unwrap_or(tag);
    let parts = match text.matches('.').count() {
        2 => numeric_version::<3>(text)?.to_vec(),
        3 => numeric_version::<4>(text)?.to_vec(),
        _ => return None,
    };
    parts.into_iter().map(|n| u32::try_from(n).ok()).collect()
}

fn parse(list: &str) -> Result<Tags> {
    let mut tags = Tags::new();
    for (tag, entry) in studio_core::revision::tag_refs(list)? {
        if stable(tag).is_some() {
            // Actions may use lightweight tags. Prefer the commit for an
            // annotated tag. The Studio upstream pin requires both IDs.
            tags.insert(tag.to_owned(), entry.peeled.unwrap_or(entry.object).to_owned());
        }
    }
    Ok(tags)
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
            cache.insert(repo.into(), parse(&load(repo)?)?);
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
    fn ambiguous_tag_lists_leave_no_cached_choice_or_patch() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let c = "c".repeat(40);
        let current = format!("{a}\trefs/tags/v1.0.0");
        let next = format!("{b}\trefs/tags/v1.1.0");
        let peeled = format!("{c}\trefs/tags/v1.1.0^{{}}");
        let line = format!("- uses: org/repo@{a} # v1.0.0\n");
        let mut cache = BTreeMap::new();
        for list in [
            format!("{current}\n{next}\n{c}\trefs/tags/v1.1.0"),
            format!("{current}\n{peeled}"),
            format!("{current}\n{next}\n{peeled}\n{peeled}"),
            format!("{current}\n{next}\npartial"),
        ] {
            assert!(refresh(&line, &mut cache, |_| Ok(list.clone())).is_err());
            assert!(cache.is_empty());
        }
        let reviewed = refresh(&line.repeat(2), &mut cache, |_| {
            Ok(format!("{current}\n{next}\n{peeled}"))
        })
        .unwrap();
        assert_eq!(reviewed, format!("- uses: org/repo@{c} # v1.1.0\n").repeat(2));
        assert_eq!(
            refresh(&line.repeat(2), &mut cache, |_| panic!("second lookup")).unwrap(),
            reviewed
        );
    }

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
