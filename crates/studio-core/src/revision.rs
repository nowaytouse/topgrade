//! A revision advertised for this run. Never resolve a moving branch a
//! second time to decide what the completed operation was meant to install.
use std::io::{Error, ErrorKind, Result};

/// Identifiers in maintenance receipts and pinned digests have a fixed
/// byte length and a canonical lower-case representation.
pub fn valid_hex(value: &str, length: usize) -> bool {
    value.len() == length && lower_hex(value)
}

fn lower_hex(value: &str) -> bool {
    value
        .bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Revision<'a>(&'a str);

impl<'a> Revision<'a> {
    /// Short IDs are only for providers that explicitly publish them.
    pub fn advertised(id: &'a str) -> Result<Self> {
        if !((7..=40).contains(&id.len()) || id.len() == 64) || !lower_hex(id) {
            return Err(Error::new(ErrorKind::InvalidData, "Invalid Git revision"));
        }
        Ok(Self(id))
    }

    pub fn full(id: &'a str) -> Result<Self> {
        if !matches!(id.len(), 40 | 64) {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Expected a full Git revision",
            ));
        }
        Self::advertised(id)
    }

    /// Never accept less evidence than the original target. Full Git object
    /// IDs must match exactly, including the object format.
    pub fn matches(self, observed: Self) -> bool {
        self == observed
            || (self.0.len() < 40 && observed.0.len() <= 40 && observed.0.starts_with(self.0))
    }
}

/// Canonical release components. The owner of the tag chooses its prefix,
/// component count and any narrower numeric limit.
pub fn numeric_version<const N: usize>(text: &str) -> Option<[u64; N]> {
    let mut parts = text.split('.');
    let mut version = [0; N];
    for part in &mut version {
        let raw = parts.next()?;
        if !raw.bytes().all(|byte| byte.is_ascii_digit()) || (raw.len() > 1 && raw.starts_with('0'))
        {
            return None;
        }
        *part = raw.parse().ok()?;
    }
    parts.next().is_none().then_some(version)
}

pub fn stable_version(tag: &str) -> Option<[u64; 3]> {
    numeric_version(tag.strip_prefix('v')?)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitTag<'a> {
    pub object: &'a str,
    pub peeled: Option<&'a str>,
}

/// One complete ls-remote --tags response for the SHA-1 repositories used
/// by these providers. Do not accept a second binding for a name, even when
/// equal, or an orphan peeled commit from a truncated response.
pub fn tag_refs(text: &str) -> Result<std::collections::BTreeMap<&str, GitTag<'_>>> {
    use std::collections::BTreeMap;
    let invalid = || {
        Error::new(
            ErrorKind::InvalidData,
            "Malformed or ambiguous Git tag snapshot",
        )
    };
    let mut tags = BTreeMap::new();
    let mut commits = BTreeMap::new();
    for line in text.lines() {
        let (id, reference) = line.split_once("\trefs/tags/").ok_or_else(invalid)?;
        let (tag, peeled) = reference
            .strip_suffix("^{}")
            .map_or((reference, false), |tag| (tag, true));
        if !valid_hex(id, 40)
            || tag.is_empty()
            || tag.contains(['^', ' '])
            || tag.chars().any(char::is_control)
        {
            return Err(invalid());
        }
        let duplicate = if peeled {
            commits.insert(tag, id).is_some()
        } else {
            tags.insert(
                tag,
                GitTag {
                    object: id,
                    peeled: None,
                },
            )
            .is_some()
        };
        if duplicate {
            return Err(invalid());
        }
    }
    for (tag, id) in commits {
        tags.get_mut(tag).ok_or_else(invalid)?.peeled = Some(id);
    }
    Ok(tags)
}

/// One pass over a provider's eligible candidates. Only a unique highest
/// rank can be selected. A later, higher rank supersedes earlier conflicts.
/// Each provider decides whether two records identify the same artifact.
pub struct Latest<K, T> {
    best: Option<(K, T)>,
    ambiguous: bool,
}

impl<K, T> Default for Latest<K, T> {
    fn default() -> Self {
        Self {
            best: None,
            ambiguous: false,
        }
    }
}

impl<K: Ord, T> Latest<K, T> {
    pub fn consider(&mut self, key: K, value: T, same: impl FnOnce(&T, &T) -> bool) {
        match &self.best {
            Some((rank, _)) if key < *rank => {}
            Some((rank, item)) if key == *rank => self.ambiguous |= !same(item, &value),
            _ => {
                self.best = Some((key, value));
                self.ambiguous = false;
            }
        }
    }

    pub fn finish(self) -> Result<Option<(K, T)>> {
        if self.ambiguous {
            return Err(Error::new(
                ErrorKind::InvalidData,
                "Conflicting candidates for the newest version",
            ));
        }
        Ok(self.best)
    }
}

/// Numeric provider labels can contain calendar fields such as 24.04.
/// Callers choose their own width, suffix grammar and supported ranges.
/// Stable Git releases instead use the stricter numeric_version function.
pub fn version_numbers(text: &str) -> Result<Vec<u32>> {
    text.split('.')
        .map(|part| {
            let invalid =
                || Error::new(ErrorKind::InvalidData, "Invalid numeric version component");
            if !part.bytes().all(|b| b.is_ascii_digit()) {
                return Err(invalid());
            }
            part.parse().map_err(|_| invalid())
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn selection_is_order_independent_and_ambiguity_belongs_to_the_highest_rank() -> Result<()> {
        for order in [
            [(1, "first"), (1, "other"), (2, "last")],
            [(2, "last"), (1, "first"), (1, "other")],
        ] {
            let mut latest = Latest::default();
            for (key, value) in order {
                latest.consider(key, value, PartialEq::eq);
            }
            assert_eq!(latest.finish()?, Some((2, "last")));
        }
        let mut latest = Latest::default();
        for value in ["2.10", "2.010", "2.10", "2.9"] {
            latest.consider(version_numbers(value)?, value, PartialEq::eq);
        }
        assert!(latest.finish().is_err());
        let mut latest = Latest::default();
        for _ in 0..2 {
            latest.consider(1, "same", |_, _| false);
        }
        assert!(latest.finish().is_err());
        assert_eq!(version_numbers("24.04")?, [24, 4]);
        for bad in ["", "1.", "1..0", "1.+2", "0.4294967296", "２.0"] {
            assert!(version_numbers(bad).is_err());
        }
        Ok(())
    }

    #[test]
    fn complete_git_tag_snapshots_are_order_independent_and_never_overwrite_refs() -> Result<()> {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let tag = format!("{a}\trefs/tags/v2.0.0");
        let peeled = format!("{b}\trefs/tags/v2.0.0^{{}}");
        for text in [
            format!("{tag}\n{peeled}\n"),
            format!("{peeled}\r\n{tag}\r\n"),
        ] {
            let entries = tag_refs(&text)?;
            assert_eq!(
                entries["v2.0.0"],
                GitTag {
                    object: &a,
                    peeled: Some(&b)
                }
            );
        }
        assert!(tag_refs(&tag)?["v2.0.0"].peeled.is_none());
        for bad in [
            format!("{tag}\n{tag}"),
            format!("{tag}\n{peeled}\n{peeled}"),
            format!("{tag}\n{b}\trefs/tags/v2.0.0"),
            peeled.clone(),
            format!("{peeled}^{{}}"),
            format!("{tag}\tother"),
            format!("{tag}\ninvalid"),
            "bad\trefs/tags/v1.0.0".to_owned(),
        ] {
            assert!(tag_refs(&bad).is_err());
        }
        assert_eq!(stable_version("v1.10.3"), Some([1, 10, 3]));
        assert_eq!(numeric_version("2026.1.2.0"), Some([2026, 1, 2, 0]));
        for bad in [
            "v1.01.0",
            "v1.+1.0",
            "v1.1.0.0",
            "1.1.0",
            "v1.1.0-rc",
            "v1.1.0+x",
            "v1..0",
        ] {
            assert!(stable_version(bad).is_none());
        }
        Ok(())
    }

    #[test]
    fn snapshots_never_accept_truncation_movement_or_a_different_object_format() -> Result<()> {
        let sha = "a".repeat(40);
        let full = Revision::full(&sha)?;
        let short = Revision::advertised(&sha[..7])?;
        assert!(short.matches(full));
        assert!(!full.matches(short));
        assert!(!short.matches(Revision::advertised("aaaaaab")?));
        assert!(!full.matches(Revision::full(&"a".repeat(64))?));
        assert!(Revision::full("aaaaaaa").is_err());
        for invalid in [
            "",
            "HEAD",
            "abcdef",
            "abcdefg",
            "abcdef0-dirty",
            "abcdef0\n",
            &"1".repeat(41),
        ] {
            assert!(Revision::advertised(invalid).is_err());
        }
        Ok(())
    }
}
