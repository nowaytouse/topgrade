#![cfg(any(windows, target_os = "linux"))]
use std::{fs, path::Path, process::Command};

fn run(root: &Path, config: &str, flags: &[&str], prefix: &str) -> (bool, String) {
    let file = root.join("topgrade.toml");
    // CLI --only disables hooks. Restrict the step list in the fixture instead.
    fs::write(&file, format!("[misc]\nonly = ['custom_commands']\n{config}")).unwrap();
    #[expect(
        clippy::disallowed_methods,
        reason = "run the public CLI against an isolated profile"
    )]
    let out = Command::new(env!("CARGO_BIN_EXE_topgrade"))
        .current_dir(root)
        .env("HOME", root)
        .env("USERPROFILE", root)
        .env("APPDATA", root)
        .env("LOCALAPPDATA", root)
        .env("XDG_CONFIG_HOME", root)
        .env("XDG_STATE_HOME", root)
        .env("TOPGRADE_PREFIX", prefix)
        .env("TOPGRADE_NO_SELF_UPGRADE", "1")
        .args(["--allow-root", "--no-ask-retry", "--notify-end", "never", "--config"])
        .arg(file)
        .args(flags)
        .output()
        .unwrap();
    (
        out.status.success(),
        format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        ),
    )
}

#[test]
fn concurrent_runs_stop_before_pre_commands_even_with_a_toolbx_prefix() {
    let dir = tempfile::tempdir().unwrap();
    let root = dir.path();
    #[cfg(windows)]
    let state = root.join("Topgrade");
    #[cfg(target_os = "linux")]
    let state = {
        use std::os::unix::fs::MetadataExt;
        let fs_root = fs::metadata("/").unwrap();
        root.join("topgrade")
            .join(format!("{}-{}", fs_root.dev(), fs_root.ino()))
    };
    let path = state.join("maintenance.lock");
    let empty = "[commands]\n";
    let (ok, log) = run(root, empty, &["--dry-run"], "");
    assert!(ok && !path.exists(), "{log}");
    let (ok, log) = run(root, empty, &[], "");
    assert!(ok && path.is_file(), "{log}");
    let guard = fs::OpenOptions::new().read(true).write(true).open(&path).unwrap();
    guard.try_lock().unwrap();

    // This deliberately unsupported built-in fails before any shell or
    // native maintenance action, including on Windows with a real Desktop.
    let probe = "[pre_commands]\nprobe = '@studio:lock_pre_hook_probe'\n";
    for prefix in ["", "Toolbx forged"] {
        let (ok, log) = run(root, probe, &[], prefix);
        assert!(
            !ok && log.contains("maintenance operation is running") && !log.contains("lock_pre_hook_probe"),
            "{log}"
        );
    }
    let (ok, log) = run(root, empty, &["--version"], "");
    assert!(ok, "{log}");
    drop(guard);
    let (ok, log) = run(root, probe, &[], "");
    assert!(
        !ok && log.contains("lock_pre_hook_probe") && !log.contains("maintenance operation is running"),
        "{log}"
    );
    let (ok, log) = run(root, empty, &[], "");
    assert!(ok, "{log}");
}
