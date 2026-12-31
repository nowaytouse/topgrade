use color_eyre::eyre::{Context, Result};
use serde_json::Value;

pub(crate) fn parse(input: &[u8]) -> Result<Value> {
    studio_core::json::parse::<{ usize::MAX }>(input).wrap_err("Invalid or ambiguous JSON")
}

pub(crate) fn decode<T: serde::de::DeserializeOwned>(input: &[u8]) -> Result<T> {
    studio_core::json::decode(input).wrap_err("Invalid or ambiguous JSON")
}

#[test]
fn rejects_hidden_duplicate_keys_before_typed_conversion() {
    use std::collections::BTreeMap;
    assert!(decode::<Value>(br#"{"a":[{"key":"one","k\u0065y":"two"}]}"#).is_err());
    assert!(decode::<BTreeMap<String, String>>(br#"{"PATH":"a","PATH":"b"}"#).is_err());
    assert!(decode::<Value>(br#"{} []"#).is_err());
    assert_eq!(
        decode::<Value>("[true,null,{\"包\":\"值\"}]".as_bytes()).unwrap()[2]["包"],
        "值"
    );
}
