//! Parse the output of uv tool list without accepting URLs or command
//! arguments. Preserve spelling for display, compare distribution names
//! using the same Python identity in the CLI, backups and restores.
use anyhow::{Context, Result, ensure};
use std::collections::{BTreeMap, BTreeSet};

/// A bare distribution identity, never a requirement, URL, path or option.
pub fn normalize_pip_id(value: &str) -> Option<String> {
    if value.len() > 128
        || !(value
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_alphanumeric)
            && value
                .as_bytes()
                .last()
                .is_some_and(u8::is_ascii_alphanumeric))
        || !value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
    {
        return None;
    }
    let mut result = String::with_capacity(value.len());
    let mut separator = false;
    for byte in value.bytes() {
        if b"-_.".contains(&byte) {
            if !separator {
                result.push('-');
            }
            separator = true;
        } else {
            result.push(char::from(byte.to_ascii_lowercase()));
            separator = false;
        }
    }
    Some(result)
}

fn valid_version(version: &str) -> bool {
    version.len() <= 128
        && version.as_bytes().first().is_some_and(u8::is_ascii_digit)
        && version
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".!+_-".contains(&b))
}

/// Only exact public distribution pins can authorize a restore. A URL,
/// editable, marker, option, or second spelling of one project is ambiguous.
pub fn exact_pins(text: &str) -> Result<BTreeMap<String, String>> {
    ensure!(
        !text.is_empty() && text.len() <= crate::MAX_INPUT_BYTES as usize,
        "Expected a bounded Python package list"
    );
    let mut entries = BTreeMap::new();
    for line in text.lines() {
        let (name, version) = line
            .split_once("==")
            .context("Expected exact Python package pins")?;
        let id = normalize_pip_id(name).context("Invalid Python package identity")?;
        ensure!(
            valid_version(version)
                && version
                    .as_bytes()
                    .last()
                    .is_some_and(u8::is_ascii_alphanumeric),
            "Unsafe Python package version"
        );
        ensure!(
            entries.len() < 10_000 && entries.insert(id, version.to_owned()).is_none(),
            "Duplicate or excessive Python pins"
        );
    }
    ensure!(!entries.is_empty(), "Missing Python package pins");
    Ok(entries)
}

#[test]
fn exact_pins_cannot_change_sources_or_hide_duplicates() -> Result<()> {
    let pins = exact_pins("A_b==1!2.0rc1+cpu.3\r\nother==1.0.post2.dev3\r\n")?;
    assert_eq!(pins["a-b"], "1!2.0rc1+cpu.3");
    for invalid in [
        "",
        "\n",
        "x==1\n\n",
        "x ==1",
        "--index-url==1",
        "x==1#fake",
        "x==1; python_version<'3'",
        "x==1.0 *",
        "x==1.*",
        "x===1",
        "x==1==2",
        "x==1 @ https://invalid",
        "X_b==1\nx..b==1",
        "x==1\n-l==2",
        "a==1\\\n",
        "x==/old",
        "x==1\0",
        "x==1.",
    ] {
        assert!(exact_pins(invalid).is_err(), "Unexpected pin {invalid:?}");
    }
    Ok(())
}

pub fn explicit_empty(stdout: &str, stderr: &str) -> bool {
    stdout.is_empty()
        && matches!(
            stderr,
            "No tools installed" | "No tools installed\n" | "No tools installed\r\n"
        )
}

/// The caller checks status and stderr. Some uv versions emit a silent
/// empty list. The CLI requires positive confirmation before updating.
pub fn parse_tools(stdout: &str) -> Result<BTreeMap<String, String>> {
    ensure!(
        stdout.len() <= crate::MAX_INPUT_BYTES as usize && !stdout.contains('\u{fffd}'),
        "Incomplete uv tool inventory"
    );
    let mut tools = BTreeMap::new();
    let mut identities = BTreeSet::new();
    for line in stdout.lines().filter(|line| !line.is_empty()) {
        if let Some(bin) = line.strip_prefix("- ") {
            ensure!(
                !tools.is_empty()
                    && !matches!(bin, "" | "." | "..")
                    && bin
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b)),
                "Invalid uv executable"
            );
            continue;
        }
        let (name, version) = line
            .split_once(" v")
            .context("Unexpected uv tool list row")?;
        let identity = normalize_pip_id(name).context("Invalid uv tool identity")?;
        ensure!(valid_version(version), "Invalid uv tool version");
        ensure!(identities.insert(identity), "Duplicate uv tool identity");
        ensure!(tools.len() < 10_000, "Too many uv tools");
        tools.insert(name.to_owned(), version.to_owned());
    }
    Ok(tools)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_tool_cannot_be_addressed_by_multiple_pypi_aliases() {
        let tools = parse_tools("Example_Tool v1!2.0+cpu\r\n- example.exe\r\n").unwrap();
        assert_eq!(tools["Example_Tool"], "1!2.0+cpu");
        for output in [
            "Foo_Bar v1.2\nfoo-bar v1.2",
            "a.b v2\nA_-.B v3",
            "--temp v1.0",
            "demo v1.0\n- ../outside",
            "demo v1.0 (from git)",
            "demo v1.0\nwarning: incomplete",
            "- orphan",
            "demo v1.0\n- ..",
        ] {
            assert!(parse_tools(output).is_err(), "{output}");
        }
        assert!(parse_tools(&format!("{} v1.0", "x".repeat(129))).is_err());
        assert!(parse_tools(&format!("x v{}", "1".repeat(129))).is_err());
        assert!(parse_tools(&"\n".repeat(1024 * 1024 + 1)).is_err());
    }
}
