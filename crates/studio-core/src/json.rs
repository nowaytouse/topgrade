//! Reject duplicate JSON keys including escaped names at every depth.
//! The caller still chooses the byte limit, shape checks and typed schema.
use serde::{
    Deserialize,
    de::{self, DeserializeOwned, MapAccess, SeqAccess, Visitor},
};
use serde_json::{Map, Value};
use std::collections::BTreeMap;

pub fn parse<const MAX_LIST: usize>(input: &[u8]) -> serde_json::Result<Value> {
    serde_json::from_slice::<UniqueValue<MAX_LIST>>(input).map(|value| value.0)
}

pub fn decode<T: DeserializeOwned>(input: &[u8]) -> serde_json::Result<T> {
    serde_json::from_value(parse::<{ usize::MAX }>(input)?)
}

/// Some CLIs (notably WinGet) emit consecutive top-level documents.
/// Callers must consume the complete stream before acting on any entry.
pub fn documents<T: DeserializeOwned>(
    input: &[u8],
) -> impl Iterator<Item = serde_json::Result<T>> + '_ {
    serde_json::Deserializer::from_slice(input)
        .into_iter::<UniqueValue<{ usize::MAX }>>()
        .map(|value| serde_json::from_value(value?.0))
}

/// Split once. A live observer may defer the tail, a final report must
/// reject it, and recovery may discard only an independently verified tail.
pub fn complete_lines(bytes: &[u8]) -> (&[u8], &[u8]) {
    bytes.split_at(bytes.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1))
}

pub fn line(value: &impl serde::Serialize) -> serde_json::Result<Vec<u8>> {
    let mut bytes = serde_json::to_vec(value)?;
    bytes.push(b'\n');
    Ok(bytes)
}

/// The caller owns the log and serializes writers. Refuse a stale cursor,
/// a second record, or an overrun before writing. A failed sync or length
/// check is terminal for this writer and cannot authorize another action.
pub fn append_line(file: &mut std::fs::File, bytes: &[u8], limit: u64) -> std::io::Result<()> {
    use std::io::{Error, Seek, Write};
    if !bytes
        .strip_suffix(b"\n")
        .is_some_and(|line| !line.is_empty() && !line.contains(&b'\n'))
    {
        return Err(Error::other("Expected one newline-terminated record"));
    }
    let start = file.stream_position()?;
    let end = start
        .checked_add(bytes.len() as u64)
        .filter(|length| *length <= limit)
        .ok_or_else(|| Error::other("Log exceeds the configured size limit"))?;
    let before = file.metadata()?;
    if !before.is_file() || crate::input::is_link(&before) || before.len() != start {
        return Err(Error::other("Log changed before append"));
    }
    file.write_all(bytes)?;
    file.sync_all()?;
    if file.stream_position()? != end || file.metadata()?.len() != end {
        return Err(Error::other("Log length changed during append"));
    }
    Ok(())
}

/// Validate a complete, stable document before applying the caller's schema.
pub fn read<T: DeserializeOwned>(path: &std::path::Path, limit: u64) -> anyhow::Result<T> {
    let bytes = crate::input::read_regular(path, limit)?;
    Ok(decode(&bytes)?)
}

// Use a typed map visitor when the containing protocol is already typed.
// Refuse a duplicate or excessive key before consuming its value.
pub fn unique_map<'de, D: de::Deserializer<'de>, V: Deserialize<'de>, const MAX: usize>(
    input: D,
) -> Result<BTreeMap<String, V>, D::Error> {
    struct Entries<V, const MAX: usize>(std::marker::PhantomData<V>);
    impl<'de, V: Deserialize<'de>, const MAX: usize> Visitor<'de> for Entries<V, MAX> {
        type Value = BTreeMap<String, V>;
        fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
            f.write_str("a bounded map of distinct names")
        }
        fn visit_map<M: MapAccess<'de>>(self, mut input: M) -> Result<Self::Value, M::Error> {
            let mut result = BTreeMap::new();
            while let Some(key) = input.next_key::<String>()? {
                if result.len() >= MAX || result.contains_key(&key) {
                    return Err(de::Error::custom("duplicate key or object limit"));
                }
                result.insert(key, input.next_value()?);
            }
            Ok(result)
        }
    }
    input.deserialize_map(Entries::<V, MAX>(std::marker::PhantomData))
}

/// serde_json::Value normally retains the last duplicate object key. This visitor
/// rejects duplicates at every depth before any typed conversion.
struct UniqueValue<const MAX_LIST: usize>(Value);
impl<'de, const MAX_LIST: usize> Deserialize<'de> for UniqueValue<MAX_LIST> {
    fn deserialize<D: de::Deserializer<'de>>(
        deserializer: D,
    ) -> std::result::Result<Self, D::Error> {
        struct UniqueVisitor<const MAX_LIST: usize>;
        impl<'de, const MAX_LIST: usize> Visitor<'de> for UniqueVisitor<MAX_LIST> {
            type Value = UniqueValue<MAX_LIST>;
            fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                f.write_str("bounded JSON")
            }
            fn visit_bool<E: de::Error>(self, v: bool) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Bool(v)))
            }
            fn visit_i64<E: de::Error>(self, v: i64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(v.into()))
            }
            fn visit_u64<E: de::Error>(self, v: u64) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(v.into()))
            }
            fn visit_f64<E: de::Error>(self, v: f64) -> std::result::Result<Self::Value, E> {
                serde_json::Number::from_f64(v)
                    .map(|n| UniqueValue(Value::Number(n)))
                    .ok_or_else(|| E::custom("invalid number"))
            }
            fn visit_str<E: de::Error>(self, v: &str) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::String(v.into())))
            }
            fn visit_string<E: de::Error>(self, v: String) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::String(v)))
            }
            fn visit_unit<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Null))
            }
            fn visit_none<E: de::Error>(self) -> std::result::Result<Self::Value, E> {
                Ok(UniqueValue(Value::Null))
            }
            fn visit_seq<A: SeqAccess<'de>>(
                self,
                mut seq: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut values = Vec::new();
                while let Some(value) = seq.next_element::<UniqueValue<MAX_LIST>>()? {
                    if values.len() >= MAX_LIST {
                        return Err(de::Error::custom("list limit"));
                    }
                    values.push(value.0);
                }
                Ok(UniqueValue(Value::Array(values)))
            }
            fn visit_map<A: MapAccess<'de>>(
                self,
                mut map: A,
            ) -> std::result::Result<Self::Value, A::Error> {
                let mut values = Map::new();
                while let Some(key) = map.next_key::<String>()? {
                    if values.len() >= MAX_LIST || values.contains_key(&key) {
                        return Err(de::Error::custom("duplicate key or object limit"));
                    }
                    values.insert(key, map.next_value::<UniqueValue<MAX_LIST>>()?.0);
                }
                Ok(UniqueValue(Value::Object(values)))
            }
        }
        deserializer.deserialize_any(UniqueVisitor::<MAX_LIST>)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn applies_container_bounds_at_every_depth_and_preserves_escaped_key_identity() {
        assert!(parse::<1>(br#"{"a":[1,2]}"#).is_err());
        assert!(parse::<1>(br#"[{"a":1,"b":2}]"#).is_err());
        assert!(parse::<2>(br#"[{"a":1,"b":2}]"#).is_ok());
        assert!(decode::<Value>(br#"{"outer":[{"foo":1,"f\u006fo":2}]}"#).is_err());
        assert!(decode::<Value>(br#"{"outer":[]}{ }"#).is_err());
    }
    #[test]
    fn document_streams_reject_ambiguous_metadata_and_incomplete_tails() {
        #[derive(Deserialize)]
        struct Row {
            name: String,
        }
        let rows = |input: &[u8]| documents::<Row>(input).collect::<serde_json::Result<Vec<_>>>();
        let entries = rows(
            br#"{"name":"a"}{"name":"b"}
           {"name":"c"}"#,
        )
        .unwrap();
        assert_eq!(
            entries.iter().map(|e| e.name.as_str()).collect::<Vec<_>>(),
            ["a", "b", "c"]
        );
        assert!(rows(br#"{"name":"a"}{"name":"b","extra":[{"x":1,"\u0078":2}]}"#).is_err());
        assert!(rows(br#"{"name":"a"}{"name":"b""#).is_err());
        assert!(rows(br#"{"name":"a"} null"#).is_err());
        assert!(decode::<Row>(br#"{"name":"a"}{"name":"b"}"#).is_err());
    }

    #[test]
    fn complete_records_are_bounded_and_a_stale_writer_cannot_replace_history() -> anyhow::Result<()>
    {
        use std::io::{Read, Seek};
        let mut file = tempfile::tempfile()?;
        let first = line(&serde_json::json!({"text":"hello\nworld"}))?;
        let size = first.len() as u64;
        assert!(append_line(&mut file, &first, size - 1).is_err());
        assert!(append_line(&mut file, b"{}\n{}\n", size).is_err());
        assert!(append_line(&mut file, b"{}", size).is_err());
        assert_eq!(file.metadata()?.len(), 0);
        append_line(&mut file, &first, size)?;
        file.rewind()?;
        assert!(append_line(&mut file, b"{}\n", size + 3).is_err());
        let mut actual = Vec::new();
        file.read_to_end(&mut actual)?;
        assert_eq!(actual, first);
        actual.extend(b"{incomplete");
        assert_eq!(
            complete_lines(&actual),
            (first.as_slice(), b"{incomplete".as_slice())
        );
        assert_eq!(
            complete_lines(b"partial"),
            (b"".as_slice(), b"partial".as_slice())
        );
        Ok(())
    }

    #[test]
    fn typed_map_enforces_capacity_and_uniqueness() {
        let read =
            |text: &str| unique_map::<_, String, 1>(&mut serde_json::Deserializer::from_str(text));
        assert!(read(r#"{"x":"ok"}"#).is_ok());
        assert!(read(r#"{"x":"ok","y":"bad"}"#).is_err());
        assert!(read(r#"{"x":"ok","\u0078":"bad"}"#).is_err());
    }
}
