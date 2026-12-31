#![cfg(unix)]
use std::{fs, os::unix::fs::PermissionsExt, process::Command};

// An isolated real CLI invocation. Never run the system uv or inspect the user's tools.
fn fixture(mode: &str, retries: u8, dry: bool) -> (bool, String, String) {
    // Each CLI process uses the same account-wide maintenance lock on macOS.
    #[cfg(target_os = "macos")]
    static CLI: std::sync::Mutex<()> = std::sync::Mutex::new(());
    #[cfg(target_os = "macos")]
    let _serial = CLI.lock().unwrap();
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path();
    let uv = root.join("uv");
    fs::write(
        &uv,
        r#"#!/bin/sh
set -eu
cd "$HOME"
echo "$*" >> calls
case "$*" in
  --version) echo "uv 0.14.0" ;;
  "self update") echo "error: uv was installed through an external package manager" >&2; exit 1 ;;
  "tool list")
    if test "$MODE" = "delta" && test -f upgraded; then echo "alpha v1.1"; else echo "alpha v1.0"; fi
    echo "- alpha"
    if test "$MODE" = "warning"; then echo "warning: invalid environment" >&2; fi
    if test -f attempted; then
      if test "$MODE" = "lost"; then exit 0; fi
      if test "$MODE" = "changed"; then echo "pre-commit v2.1"; exit 0; fi
    fi
    echo "pre-commit v2.0" ;;
  "tool upgrade alpha")
    if test "$MODE" = "delta"; then : > upgraded; echo "untrusted 7.0 -> 9.0" >&2; else echo "Nothing to upgrade" >&2; fi ;;
  "tool upgrade --all"|"tool upgrade pre-commit")
    if test "$MODE" = "delta"; then exit 0; fi
    if test -f attempted && test "$MODE" != "exhausted"; then echo "Nothing to upgrade" >&2; exit 0; fi
    : > attempted
    if test "$MODE" = "lost"; then exit 0; fi
    if test "$MODE" = "invalid"; then echo 'error: invalid dependency pytest-timeout' >&2; exit 1; fi
    echo 'error: Failed to upgrade pre-commit' >&2
    echo '  Caused by: connection timed out' >&2
    exit 1 ;;
  "python upgrade") ;;
  *) exit 20 ;;
esac
"#,
    )
    .unwrap();
    fs::set_permissions(&uv, fs::Permissions::from_mode(0o700)).unwrap();
    let config = root.join("probe.toml");
    fs::write(&config, format!("[misc]\nauto_retry={retries}\n")).unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "isolated public CLI with a synthetic uv executable"
    )]
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_topgrade"));
    cmd.current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("TMPDIR", root)
        .env("PATH", root)
        .env("XDG_CONFIG_HOME", root)
        .env("MODE", mode)
        .args([
            "--allow-root",
            "--only",
            "uv",
            "--no-ask-retry",
            "--notify-end",
            "never",
            "--config",
        ])
        .arg(config);
    if dry {
        cmd.arg("--dry-run");
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "the CLI must exit unsuccessfully for partial updates"
    )]
    let out = cmd.output().unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    (
        out.status.success(),
        log,
        fs::read_to_string(root.join("calls")).unwrap_or_default(),
    )
}

#[test]
fn timeout_retries_only_the_affected_unchanged_tool() {
    let (ok, log, calls) = fixture("retry", 3, false);
    assert!(ok, "{log}");
    assert_eq!(calls.matches("self update").count(), 1, "{calls}");
    assert_eq!(calls.matches("tool upgrade alpha").count(), 1, "{calls}");
    assert_eq!(calls.matches("tool upgrade pre-commit").count(), 2, "{calls}");
    assert_eq!(calls.matches("python upgrade").count(), 1, "{calls}");
    assert!(log.contains("VERIFIED pre-commit 2.0 -> 2.0"), "{log}");
    let summary = log.split_once("Summary").unwrap().1;
    assert!(
        summary.contains("Current 2") && !summary.contains("Updated"),
        "{summary}"
    );
}

#[test]
fn summary_shows_only_readback_deltas_and_groups_unchanged_tools() {
    let (ok, log, calls) = fixture("delta", 0, false);
    assert!(ok, "{log}");
    assert_eq!(calls.matches("tool list").count(), 2, "{calls}");
    let summary = log.split_once("Summary").unwrap().1;
    assert_eq!(summary.matches("alpha 1.0 → 1.1").count(), 1, "{summary}");
    assert!(summary.contains("Current 1") && summary.contains("OK 1"), "{summary}");
    assert!(
        !summary.contains("Updated  untrusted") && !summary.contains("Updated  pre-commit"),
        "{summary}"
    );
}

#[test]
fn missing_dirty_failed_or_unverified_tools_cannot_turn_green() {
    for (mode, retries, count) in [
        ("lost", 1, 1),
        ("warning", 1, 0),
        ("invalid", 2, 1),
        ("changed", 1, 1),
        ("exhausted", 3, 2),
        ("retry", 0, 1),
    ] {
        let (ok, log, calls) = fixture(mode, retries, false);
        assert!(!ok, "{mode} {log}");
        assert_eq!(
            calls.matches("tool upgrade pre-commit").count(),
            count,
            "{mode} {log} {calls}"
        );
        assert!(
            !calls.contains("python upgrade") && !log.lines().any(|s| s.starts_with("VERIFIED pre-commit")),
            "{mode} {log}"
        );
    }
    let (ok, log, calls) = fixture("dry", 1, true);
    assert!(ok && calls == "--version\n", "{log} {calls}");
}
