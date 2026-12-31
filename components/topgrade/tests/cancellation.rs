#![cfg(unix)]
use std::{
    fs,
    process::{Command, Stdio},
    thread,
    time::{Duration, Instant},
};

use nix::{
    sys::signal::{Signal, kill},
    unistd::Pid,
};

#[test]
fn interrupt_stops_the_queue_even_when_the_child_succeeds() {
    for code in [0, 1] {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let config = root.join("fixture.toml");
        fs::write(
            &config,
            format!(
                r#"[misc]
auto_retry = 3
only = ["custom_commands"]
[commands]
a = 'echo a >> "$HOME/calls"; read -r release || exit 2; exit {code}'
b = 'echo b >> "$HOME/calls"'
[post_commands]
post = 'echo post >> "$HOME/calls"'
"#
            ),
        )
        .unwrap();
        #[expect(clippy::disallowed_methods, reason = "isolated CLI and synthetic commands")]
        let mut child = Command::new(env!("CARGO_BIN_EXE_topgrade"))
            .current_dir(root)
            .env_clear()
            .env("HOME", root)
            .env("XDG_CONFIG_HOME", root)
            .env("TMPDIR", root)
            .env("PATH", root)
            .env("SHELL", "/bin/sh")
            .args(["--allow-root", "--no-ask-retry", "--notify-end", "never", "--config"])
            .arg(config)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        let calls = root.join("calls");
        let start = Instant::now();
        while !calls.exists() && child.try_wait().unwrap().is_none() && start.elapsed() < Duration::from_secs(15) {
            thread::sleep(Duration::from_millis(10));
        }
        let running = calls.exists() && child.try_wait().unwrap().is_none();
        if running {
            use std::io::Write;
            kill(Pid::from_raw(child.id().try_into().unwrap()), Signal::SIGINT).unwrap();
            writeln!(child.stdin.take().unwrap(), "go").unwrap();
        }
        let out = child.wait_with_output().unwrap();
        assert!(running && !out.status.success(), "{out:?}");
        assert_eq!(fs::read_to_string(calls).unwrap(), "a\n", "{out:?}");
    }
}

#[cfg(target_os = "linux")]
#[test]
fn flatpak_interrupt_stops_before_cleanup_and_system_update() {
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    let flatpak = root.join("flatpak");
    fs::write(
        &flatpak,
        r#"#!/bin/sh
echo "$*" >> "$HOME/calls"
if [ "$*" = "update --user" ]; then
    kill -INT "$PPID" || exit 2
fi
exit 0
"#,
    )
    .unwrap();
    fs::set_permissions(&flatpak, fs::Permissions::from_mode(0o700)).unwrap();
    let config = root.join("fixture.toml");
    fs::write(&config, "[misc]\nonly = ['flatpak']\nauto_retry = 2\n").unwrap();
    #[expect(clippy::disallowed_methods, reason = "isolated CLI with synthetic Flatpak")]
    let out = Command::new(env!("CARGO_BIN_EXE_topgrade"))
        .current_dir(root)
        .env_clear()
        .env("HOME", root)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_STATE_HOME", root)
        .env("TMPDIR", root)
        .env("PATH", root)
        .env("SHELL", "/bin/sh")
        .args([
            "--allow-root",
            "--cleanup",
            "--no-ask-retry",
            "--notify-end",
            "never",
            "--config",
        ])
        .arg(config)
        .output()
        .unwrap();
    assert_eq!(out.status.code(), Some(1), "{out:?}");
    assert!(
        String::from_utf8_lossy(&out.stdout).contains("Flatpak: PARTIAL: Update interrupted"),
        "{out:?}"
    );
    assert_eq!(fs::read_to_string(root.join("calls")).unwrap(), "update --user\n");
}
