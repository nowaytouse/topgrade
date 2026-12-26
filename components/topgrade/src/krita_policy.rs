//! Topgrade-owned update routes. Do not parse or rewrite arbitrary user scripts.
pub(crate) const FROZEN: &str = "Krita updates frozen (opt in with [misc] krita_updates = true)";

pub(crate) fn managed_command(command: &str) -> bool {
    if command.trim() == "@studio:krita_next" {
        return true;
    }
    if !command.contains("update-preview-apps") {
        return false;
    }
    let Ok(words) = shell_words::split(command.trim_start().strip_prefix("-i ").unwrap_or(command)) else {
        return false;
    };
    let Some((program, args)) = words.split_first() else {
        return false;
    };
    fn basename(path: &str) -> &str {
        path.rsplit('/').next().unwrap_or(path)
    }
    let launcher = basename(program);
    let helper = matches!(launcher, "update-preview-apps" | "update-preview-apps.py")
        || (launcher.starts_with("python3") && args.first().is_some_and(|s| basename(s) == "update-preview-apps.py"));
    helper
        && args.iter().any(|s| {
            matches!(
                s.as_str(),
                "--topgrade" | "--apply" | "--bootstrap-krita" | "--initialize"
            )
        })
}

// Exact distribution identifiers, never display-name substrings.
#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
pub(crate) fn package(id: &str) -> bool {
    matches!(
        id.to_ascii_lowercase().as_str(),
        "krita"
            | "krita-next"
            | "krita-nightly"
            | "krita-plus"
            | "krita-portable"
            | "krita@next"
            | "krita@nightly"
            | "krita@plus"
            | "krita@beta"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn no_substring_package_exclusions() {
        for id in ["krita", "Krita", "krita@next", "krita-nightly", "Krita-Portable"] {
            assert!(package(id));
        }
        for id in ["krita-tools", "not-krita", "krita-plugin", "krita-beta-tester"] {
            assert!(!package(id));
        }
    }

    #[test]
    fn native_and_legacy_update_bindings_are_matched_by_action_not_label() {
        for command in [
            "@studio:krita_next",
            "update-preview-apps --topgrade",
            "update-preview-apps --apply",
            "update-preview-apps --bootstrap-krita",
            r#"-i "$HOME/.local/bin/update-preview-apps" --topgrade"#,
            r#"python3.15 "/tmp/test path/update-preview-apps.py" --topgrade --apply"#,
        ] {
            assert!(managed_command(command), "{command}");
        }
        for command in [
            "@studio:tourbox_beta",
            "update-preview-apps --apply-tourbox",
            "update-preview-apps --check",
            "other-update-preview-apps --topgrade",
            "echo update-preview-apps --topgrade",
        ] {
            assert!(!managed_command(command), "{command}");
        }
    }
}
