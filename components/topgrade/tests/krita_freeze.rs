#![cfg(any(windows, target_os = "macos", target_os = "linux"))]

use std::{fs, process::Command};

fn run(config: &str, extra: &[&str]) -> String {
    let dir = tempfile::tempdir().unwrap();
    let file = dir.path().join("topgrade.toml");
    fs::write(&file, config).unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "exercise the public CLI in an isolated directory"
    )]
    let output = Command::new(env!("CARGO_BIN_EXE_topgrade"))
        .current_dir(dir.path())
        .env("HOME", dir.path())
        .env("APPDATA", dir.path())
        .env("LOCALAPPDATA", dir.path())
        .env("XDG_CONFIG_HOME", dir.path())
        .env("XDG_STATE_HOME", dir.path())
        .env("TOPGRADE_NO_SELF_UPGRADE", "1")
        .env("TOPGRADE_SKIP_BRKC_NOTIFY", "true")
        .arg("--allow-root")
        .args(["--no-ask-retry", "--show-skipped", "--notify-end", "never", "--config"])
        .arg(&file)
        .args(extra)
        .output()
        .unwrap();
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    assert!(output.status.success(), "{log}");
    log
}

#[cfg(target_os = "macos")]
#[test]
fn old_profile_freezes_renamed_pre_main_post_commands_without_skipping_neighbours() {
    let profile = r#"
[misc]
only = ["custom_commands"]
[pre_commands]
before = "@studio:krita_next"
[commands]
renamed = "@studio:krita_next"
legacy = '"$HOME/.local/bin/update-preview-apps" --topgrade'
other = "@studio:tourbox_beta"
[post_commands]
after = "@studio:krita_next"
"#;
    let log = run(profile, &["--dry-run"]);
    assert_eq!(log.matches("Krita updates frozen").count(), 4, "{log}");
    assert!(log.contains("Dry running: tourbox_beta"), "{log}");
    assert!(
        !log.contains("Dry running: krita_next") && !log.contains("update-preview-apps"),
        "{log}"
    );
    let enabled = profile.replace("[misc]", "[misc]\nkrita_updates = true");
    let log = run(&enabled, &["--only", "custom_commands", "--dry-run"]);
    assert!(
        log.contains("Dry running: krita_next") && log.contains("update-preview-apps"),
        "{log}"
    );
}

#[cfg(windows)]
#[test]
fn selected_windows_krita_steps_require_opt_in_and_allow_read_only_checks() {
    let profile = "[misc]\n[windows]\nprofile_steps=['windows_krita_next','windows_krita_resources']";
    let args = [
        "--only",
        "windows_krita_next",
        "windows_krita_resources",
        "--yes",
        "--dry-run",
    ];
    let frozen = run(profile, &args);
    assert_eq!(frozen.matches("Krita updates frozen").count(), 2, "{frozen}");
    assert!(!frozen.contains("Would inspect the installed"), "{frozen}");
    let enabled = profile.replace("[misc]", "[misc]\nkrita_updates = true");
    let mut preview = args.to_vec();
    preview.push("--windows-profile-check-only");
    for log in [run(&enabled, &args), run(profile, &preview)] {
        assert_eq!(log.matches("Would inspect the installed").count(), 2, "{log}");
    }
}

#[cfg(not(target_os = "macos"))]
#[test]
fn no_automatic_confirmation_unfreezes_the_managed_channel() {
    let config = r#"
[misc]
only = ["custom_commands"]
auto_retry = 3
[pre_commands]
before = "@studio:krita_next"
[commands]
renamed = "@studio:krita_next"
[post_commands]
after = "@studio:krita_next"
"#;
    for args in [&["--yes", "--dry-run"][..], &["--yes"][..]] {
        let log = run(config, args);
        assert_eq!(log.matches("Krita updates frozen").count(), 3, "{log}");
        assert!(
            !log.contains("Krita Next channel") && !log.contains("Unsupported native maintenance command"),
            "{log}"
        );
    }
}
