//! Ollama inventories describe locally installed names, not registry digests.
use anyhow::{Result, ensure};
use std::collections::HashSet;

/// A registry may have a host, port and path. Reject option-like names,
/// traversal and ambiguous components before preparing any pull.
pub fn valid_reference(name: &str) -> bool {
    name.len() <= 256
        && name
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b"._:/@+-".contains(&b))
        && name
            .split(['/', ':', '@'])
            .all(|s| !matches!(s, "" | "." | ".."))
}

/// Keep the order shown to the operator. Never issue a second write for a
/// duplicate row. Explicit installation profiles may impose stricter rules.
pub fn model_names<'a>(names: impl IntoIterator<Item = &'a str>) -> Result<Vec<String>> {
    let mut seen = HashSet::new();
    let mut models = Vec::new();
    for name in names {
        ensure!(valid_reference(name), "Invalid installed Ollama model name");
        if seen.insert(name) {
            models.push(name.to_owned())
        }
    }
    Ok(models)
}

pub fn parse_list(output: &str) -> Result<Vec<String>> {
    let mut lines = output.lines().filter(|line| !line.trim().is_empty());
    ensure!(
        lines.next().is_some_and(|header| header
            .split_whitespace()
            .eq(["NAME", "ID", "SIZE", "MODIFIED"])),
        "Unexpected Ollama model table header"
    );
    let mut names = Vec::new();
    for line in lines {
        let mut columns = line.split_whitespace();
        let name = columns.next().unwrap_or_default();
        ensure!(
            columns
                .next()
                .is_some_and(|id| id.bytes().all(|b| b.is_ascii_hexdigit()))
                && columns.nth(1).is_some(),
            "Incomplete or malformed Ollama model row"
        );
        names.push(name);
    }
    model_names(names)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn inventory_preserves_order_but_rejects_unsafe_or_partial_lists() {
        let a = "hf.co/ggml-org/Qwen3-ASR-1.7B-GGUF:Q8_0";
        let b = "server:5000/team/model:beta";
        assert_eq!(model_names([a, b, a]).unwrap(), [a, b]);
        for bad in [
            "", "--remote", "../bad", "ok/../x", "x/./y", "a:b/..", "a//b", "x:", "a b", "a\n",
            "test\\x", "a;rm", "@invalid",
        ] {
            assert!(model_names([a, bad]).is_err(), "{bad}");
        }
        assert!(model_names(["x".repeat(257).as_str()]).is_err());
        for row in [
            "x",
            "x 1234",
            "x 1234 2",
            "x id 2 GB now",
            "--flag abcdef 2 GB now",
        ] {
            assert!(
                parse_list(&format!("NAME ID SIZE MODIFIED\nok 123456 2 GB now\n{row}")).is_err()
            );
        }
    }
}
