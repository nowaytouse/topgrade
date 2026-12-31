//! Exercise the public entry points in a synthetic account.
use anyhow::Result;
use std::{
    fs,
    path::Path,
    process::{Command, Output},
};
use studio_core::{MAX_INPUT_BYTES, Profile, SCHEMA_VERSION, Target};

fn isolated(program: &Path, home: &Path) -> Command {
    let mut command = Command::new(program);
    command.current_dir(home).env_clear();
    for key in [
        "USERPROFILE",
        "HOME",
        "APPDATA",
        "LOCALAPPDATA",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
        "TMPDIR",
        "TMP",
        "TEMP",
    ] {
        command.env(key, home);
    }
    #[cfg(windows)]
    if let Some(system) = std::env::var_os("SystemRoot") {
        command.env("SystemRoot", system);
    }
    command
}

fn run(home: &Path, args: &[&str]) -> Result<Output> {
    Ok(
        isolated(Path::new(env!("CARGO_BIN_EXE_devenv-studio")), home)
            .args(args)
            .output()?,
    )
}

#[test]
fn plan_validates_profiles_before_creating_an_exclusive_output() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let name = "设置 profile.json";
    let profile = Profile {
        schema_version: SCHEMA_VERSION,
        target: Target::Win11Ltsc2024,
        selected: ["explorer-extensions".into()].into(),
    };
    let bytes = serde_json::to_vec(&profile)?;
    let path = root.join(name);
    fs::write(&path, &bytes)?;
    let args = ["plan", "--profile", name, "--output", "planned.json"];
    let output = run(root, &args)?;
    assert!(output.status.success(), "{:?}", output.stderr);
    let plan = serde_json::from_slice::<serde_json::Value>(&fs::read(root.join("planned.json"))?)?;
    assert_eq!(plan["settings"]["actions"][0]["id"], "explorer-extensions");
    assert_eq!(fs::read(&path)?, bytes);
    fs::write(root.join("planned.json"), b"keep")?;
    assert!(!run(root, &args)?.status.success());
    assert_eq!(fs::read(root.join("planned.json"))?, b"keep");
    let reject = ["plan", "--profile", name, "--output", "rejected.json"];
    let mut ambiguous = br#"{"s\u0063hema_version":1,"#.to_vec();
    ambiguous.extend_from_slice(&bytes[1..]);
    fs::write(&path, &ambiguous)?;
    assert!(!run(root, &reject)?.status.success());
    fs::File::create(&path)?.set_len(MAX_INPUT_BYTES + 1)?;
    assert!(!run(root, &reject)?.status.success());
    #[cfg(unix)]
    {
        fs::write(root.join("valid.json"), &bytes)?;
        fs::remove_file(&path)?;
        std::os::unix::fs::symlink(root.join("valid.json"), &path)?;
        assert!(!run(root, &reject)?.status.success());
    }
    assert!(!root.join("rejected.json").try_exists()?);
    Ok(())
}

#[test]
fn concurrent_cli_exports_claim_a_new_file_once_and_leave_no_staging_entries() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let profile = Profile {
        schema_version: SCHEMA_VERSION,
        target: Target::Win11Ltsc2024,
        selected: ["explorer-extensions".into()].into(),
    };
    let source = serde_json::to_vec(&profile)?;
    fs::write(root.join("审阅.json"), &source)?;
    let args = ["plan", "--profile", "审阅.json", "--output", "维护.json"];
    let barrier = std::sync::Barrier::new(2);
    let publish = || {
        barrier.wait();
        run(root, &args)
    };
    let [first, second] = std::thread::scope(|scope| {
        let other = scope.spawn(publish);
        [publish(), other.join().expect("export worker panicked")]
    });
    let (first, second) = (first?, second?);
    assert_ne!(
        first.status.success(),
        second.status.success(),
        "{first:?} {second:?}"
    );
    let report = fs::read(root.join("维护.json"))?;
    let plan = serde_json::from_slice::<serde_json::Value>(&report)?;
    assert_eq!(plan["settings"]["actions"][0]["id"], "explorer-extensions");
    assert!(report.ends_with(b"\n"));
    assert_eq!(fs::read(root.join("审阅.json"))?, source);
    for entry in fs::read_dir(root)? {
        assert!(
            !entry?
                .file_name()
                .to_string_lossy()
                .starts_with(".topgrade-")
        );
    }
    Ok(())
}

#[test]
fn migrate_refuses_escaped_nested_duplicates_before_any_publication() -> Result<()> {
    let home = tempfile::tempdir()?;
    let root = home.path();
    let name = "清单.json";
    let fixture = include_str!("../../../examples/winget-export.json");
    let args = [
        "migrate",
        "--target",
        "win11-ltsc-2024",
        "--input",
        name,
        "--output",
        "report.json",
    ];
    let path = root.join(name);
    let ambiguous = fixture.replacen(
        r#""Git.Git""#,
        r#""Git.Git","PackageIdentifi\u0065r":"Git.Git""#,
        1,
    );
    assert_ne!(fixture, ambiguous);
    fs::write(&path, &ambiguous)?;
    let rejected = run(root, &args)?;
    assert!(!rejected.status.success());
    assert!(String::from_utf8_lossy(&rejected.stderr).contains("duplicate-key migration JSON"));
    assert!(!root.join("report.json").try_exists()?);
    fs::write(&path, fixture)?;
    let result = run(root, &args)?;
    assert!(result.status.success(), "{:?}", result.stderr);
    let report = fs::read(root.join("report.json"))?;
    let document = serde_json::from_slice::<serde_json::Value>(&report)?;
    assert!(
        document["deployment"]
            .as_array()
            .unwrap()
            .iter()
            .any(|id| id == "software-git-git")
    );
    assert!(!run(root, &args)?.status.success());
    assert_eq!(fs::read(root.join("report.json"))?, report);
    assert_eq!(fs::read_to_string(path)?, fixture);
    Ok(())
}

#[test]
fn archive_closes_staging_writers_before_snapshot_readback_and_never_replaces_files() -> Result<()>
{
    let home = tempfile::tempdir()?;
    #[cfg(unix)]
    let root = &home.path().canonicalize()?;
    #[cfg(not(unix))]
    let root = home.path();
    let config = ".config/topgrade.toml";
    fs::create_dir(root.join(".config"))?;
    let data = b"[misc]\r\nno_retry = true\r\n";
    fs::write(root.join(config), data)?;
    let file = root.join("包.json");
    let dest = root.join("review");
    let backup = ["topgrade-backup", "--output", file.to_str().unwrap()];
    let extract = [
        "topgrade-extract",
        "--input",
        file.to_str().unwrap(),
        "--output",
        dest.to_str().unwrap(),
        "--all",
    ];
    let saved = run(root, &backup)?;
    assert!(saved.status.success(), "{:?}", saved.stderr);
    let bytes = fs::read(&file)?;
    let restored = run(root, &extract)?;
    assert!(restored.status.success(), "{:?}", restored.stderr);
    assert_eq!(fs::read(dest.join(config))?, data);
    fs::write(root.join(config), b"updated")?;
    assert!(!run(root, &backup)?.status.success());
    assert!(!run(root, &extract)?.status.success());
    assert_eq!(fs::read(&file)?, bytes);
    assert_eq!(fs::read(root.join(config))?, b"updated");
    assert_eq!(fs::read(dest.join(config))?, data);
    Ok(())
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[test]
fn history_and_editor_settings_reject_unsafe_configured_roots_before_file_access() -> Result<()> {
    use std::{
        env,
        sync::{Arc, atomic::AtomicBool},
    };
    use studio_deployment::vscode_settings::{self as editor, EditorSettingsTarget};
    const KEY: &str = "TOPGRADE_UNSAFE_ROOT_TEST";
    if env::var_os(KEY).is_some() {
        assert_eq!(fs::read(".fixture")?, b"isolated roots");
        let cancel = Arc::new(AtomicBool::new(false));
        assert!(studio_platform::data_directory().is_err());
        for product in EditorSettingsTarget::ALL {
            assert!(editor::capture_settings(product, &cancel).is_err());
        }
        println!("checked unsafe directory");
        return Ok(());
    }
    let temp = tempfile::tempdir()?;
    let root = temp.path();
    fs::create_dir(root.join("base"))?;
    fs::write(root.join(".fixture"), b"isolated roots")?;
    for path in [
        Path::new("relative").to_path_buf(),
        root.join("base/../outside"),
    ] {
        let mut child = isolated(&env::current_exe()?, root);
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_CONFIG_HOME",
            "XDG_DATA_HOME",
        ] {
            child.env(key, &path);
        }
        let output = child
            .env(KEY, "1")
            .args([
                "--exact",
                "history_and_editor_settings_reject_unsafe_configured_roots_before_file_access",
                "--nocapture",
            ])
            .output()?;
        assert!(
            output.status.success()
                && String::from_utf8_lossy(&output.stdout).contains("checked unsafe directory"),
            "{} {}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        assert!(!root.join("relative").exists() && !root.join("outside").exists());
    }
    Ok(())
}

// Run the same capture/apply entry used by the desktop without changing the
// environment of concurrent tests or reaching any real editor configuration.
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[test]
fn editor_settings_and_history_stay_in_the_synthetic_account() -> Result<()> {
    use std::{
        env,
        path::PathBuf,
        sync::{Arc, atomic::AtomicBool},
    };
    use studio_deployment::vscode_settings::{self as editor, EditorSettingsTarget};
    const KEY: &str = "TOPGRADE_SYNTHETIC_SETTINGS_TEST";
    let Some(root) = env::var_os(KEY) else {
        let temp = tempfile::Builder::new()
            .prefix("topgrade-editor-")
            .tempdir()?;
        let root = temp.path();
        fs::write(root.join(".fixture"), b"settings")?;
        let result = isolated(&env::current_exe()?, root)
            .env(KEY, root)
            .args([
                "--exact",
                "editor_settings_and_history_stay_in_the_synthetic_account",
                "--nocapture",
            ])
            .output()?;
        assert!(
            result.status.success(),
            "{} {}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(fs::read(root.join(".completed"))?, b"3");
        return Ok(());
    };
    let root = PathBuf::from(root);
    assert!(
        root.file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("topgrade-editor-")
    );
    assert_eq!(root.canonicalize()?, env::current_dir()?.canonicalize()?);
    assert_eq!(fs::read(root.join(".fixture"))?, b"settings");
    for key in [
        "HOME",
        "APPDATA",
        "USERPROFILE",
        "LOCALAPPDATA",
        "XDG_CONFIG_HOME",
        "XDG_DATA_HOME",
    ] {
        assert_eq!(env::var_os(key).as_deref(), Some(root.as_os_str()));
    }
    let data = studio_platform::data_directory()?;
    assert!(data.starts_with(&root));
    #[cfg(target_os = "macos")]
    let config = root.join("Library/Application Support");
    #[cfg(not(target_os = "macos"))]
    let config = root.clone();
    let cancel = Arc::new(AtomicBool::new(false));
    let profile = root.join("设置.json");
    fs::write(
        &profile,
        br#"{"schema_version":1,"settings":{"editor.fontSize":17,"editor.\u0066ontSize":19}}"#,
    )?;
    assert!(editor::load_settings_profile(&profile).is_err());
    fs::write(
        &profile,
        br#"{"schema_version":1,"settings":{"editor.fontSize":17}}"#,
    )?;
    let target = editor::load_settings_profile(&profile)?;
    let mut histories = std::collections::BTreeSet::new();
    for (product, name) in
        EditorSettingsTarget::ALL
            .into_iter()
            .zip(["Code", "Code - Insiders", "Cursor"])
    {
        let dir = config.join(name).join("User");
        fs::create_dir_all(&dir)?;
        let path = dir.join("settings.json");
        let original =
            "{\n // 保留位置\n \"unknown\": \"fixture-private\", \"editor.fontSize\": 13,\n}\n";
        fs::File::create_new(&path)?;
        fs::write(&path, original)?;
        let current = editor::capture_settings(product, &cancel)?;
        assert_eq!(current.path(), path);
        let result = editor::apply_settings(
            &target,
            &["editor.fontSize".into()].into(),
            &current,
            &cancel,
        )?;
        assert!(
            result.report.verified && result.report.history_complete && !result.report.cancelled
        );
        let history = result.report.history;
        assert!(history.starts_with(&data) && histories.insert(history.clone()));
        for file in ["before.json", "request.json", "after.json", "result.json"] {
            let text = fs::read_to_string(history.join(file))?;
            assert!(!text.contains("fixture-private"));
            let _: serde_json::Value = serde_json::from_str(&text)?;
        }
        let text = fs::read_to_string(&path)?;
        assert!(text.contains("保留位置") && text.contains("fixture-private"));
        assert_eq!(
            editor::capture_settings(product, &cancel)?.settings["editor.fontSize"],
            17
        );
    }
    assert_eq!(histories.len(), 3);
    fs::write(root.join(".completed"), b"3")?;
    Ok(())
}

#[test]
fn migrate_linux_backup_limits_suggestions_to_reviewed_complete_packages() -> Result<()> {
    use serde_json::{Value, json};
    let home = tempfile::tempdir()?;
    let root = home.path();
    let mut source = json!({"platform":"linux","schema_version":1,"captured_at":"42","warnings":[],
      "providers":[
        {"kind":"cargo","status":"complete","detail":"Collected installed package identities and versions.",
         "packages":[{"name":"ripgrep","version":"14.1.0"},{"name":"unknown-package","version":"1.0"}]},
        {"kind":"uv","status":"complete","detail":"Collected installed package identities and versions.",
         "packages":[{"name":"ruff","version":"0.12.1"}]}
    ]});
    let file = root.join("清单.json");
    let args = [
        "migrate",
        "--input",
        "清单.json",
        "--target",
        "win11-ltsc-2024",
    ];
    let write = |value: &Value| -> Result<()> {
        fs::write(&file, serde_json::to_vec(value)?)?;
        Ok(())
    };
    let report = || -> Result<Value> {
        let result = run(root, &args)?;
        assert!(result.status.success(), "{result:?}");
        Ok(serde_json::from_slice(&result.stdout)?)
    };
    write(&source)?;
    let reviewed = report()?;
    assert_eq!(reviewed["source"], "studio_linux_backup");
    assert_eq!(reviewed["settings"], json!([]));
    assert_eq!(
        reviewed["deployment"],
        json!(["developer-cargo-ripgrep", "developer-uv-ruff"])
    );
    assert!(
        reviewed
            .to_string()
            .contains("Captured Linux version: 14.1.0")
    );
    assert!(!reviewed.to_string().contains("Captured macOS version"));
    assert_eq!(fs::read(&file)?, serde_json::to_vec(&source)?);
    source["providers"][0]["status"] = json!("failed");
    source["providers"][0]["detail"] = json!("Command failed; package list was not captured.");
    write(&source)?;
    assert!(!run(root, &args)?.status.success());
    source["providers"][0]["packages"] = json!([]);
    write(&source)?;
    assert_eq!(report()?["deployment"], json!(["developer-uv-ruff"]));
    for invalid in ["uv", "brew_formula", "npm"] {
        source["providers"][0]["kind"] = json!(invalid);
        write(&source)?;
        assert!(!run(root, &args)?.status.success());
    }
    Ok(())
}

#[cfg(target_os = "linux")]
#[test]
fn linux_native_backup_uses_fixed_paths_offline_and_never_inherits_credentials() -> Result<()> {
    use serde_json::json;
    use std::os::unix::fs::{PermissionsExt, symlink};
    let home = tempfile::tempdir()?;
    let root = home.path().join("用户 账户");
    let cargo = root.join(".cargo/bin/cargo");
    let uv = root.join(".local/bin/uv");
    let tool = |path: &Path, probe: &str| -> Result<()> {
        fs::create_dir_all(path.parent().unwrap())?;
        fs::write(
            path,
            format!(
                "#!/bin/sh\nset -eu\n[ -z \"${{STUDIO_API_KEY-}}\" ]\n[ \"$RUSTUP_AUTO_INSTALL\" = 0 ]\n[ \"$UV_OFFLINE\" = 1 ]\n{probe}\n"
            ),
        )?;
        fs::set_permissions(path, fs::Permissions::from_mode(0o700))?;
        Ok(())
    };
    tool(
        &cargo,
        r#"
[ "$#" = 4 ] && [ "$1 $2 $3" = "install --list --root" ] && [ "$4" = "$HOME/.cargo" ] || exit 7
[ "$CARGO_NET_OFFLINE" = true ]
[ -z "${CARGO_HOME-}" ]
printf 'ripgrep v14.1.0:\n    rg\n'
"#,
    )?;
    tool(
        &uv,
        r#"
[ "$*" = 'tool list --no-config --no-progress --color never' ]
[ "$UV_NO_CONFIG" = 1 ]
[ "$UV_PYTHON_DOWNLOADS" = never ]
[ -z "${UV_TOOL_DIR-}" ]
printf 'No tools installed\n' >&2
"#,
    )?;
    let node = root.join(".local/bin/node");
    let npm = root.join(".local/lib/node_modules/npm/bin/npm-cli.js");
    let code = root.join(".local/share/code/code");
    let vscode = root.join(".local/share/code/resources/app/out/cli.js");
    for entry in [&npm, &vscode] {
        fs::create_dir_all(entry.parent().unwrap())?;
        fs::write(entry, "fixture CLI")?;
    }
    tool(
        &node,
        r#"
[ "$1" = "$HOME/.local/lib/node_modules/npm/bin/npm-cli.js" ]
[ "$2 $3 $4" = 'ls --global --prefix' ]
[ "$5" = "$HOME/.local" ]
[ -z "${NPM_CONFIG_REGISTRY-}" ]
[ -z "${NODE_OPTIONS-}" ]
[ -z "${ELECTRON_RUN_AS_NODE-}" ]
case " $* " in *' --ignore-scripts '*) ;; *) exit 8 ;; esac
case " $* " in *' --offline '*) ;; *) exit 9 ;; esac
printf '{"path":"%s/lib","dependencies":{"@scope/probe":{"name":"@scope/probe","version":"1.2.3","path":"%s/lib/node_modules/@scope/probe"}}}\n' "$5" "$5"
"#,
    )?;
    tool(
        &code,
        r#"
[ "$1" = "$HOME/.local/share/code/resources/app/out/cli.js" ]
[ "$2 $3" = '--list-extensions --show-versions' ]
[ "$ELECTRON_RUN_AS_NODE" = 1 ]
[ -z "${VSCODE_PORTABLE-}" ]
[ -z "${NODE_OPTIONS-}" ]
printf 'publisher.test@4.5.6\n'
"#,
    )?;
    let backup = |name: &str| -> Result<Output> {
        Ok(
            isolated(Path::new(env!("CARGO_BIN_EXE_devenv-studio")), &root)
                .env("STUDIO_API_KEY", "private")
                .env("CARGO_HOME", "/unsupported")
                .env("NPM_CONFIG_REGISTRY", "https://private.invalid")
                .env("NODE_OPTIONS", "--require=/private")
                .env("ELECTRON_RUN_AS_NODE", "private")
                .env("VSCODE_PORTABLE", "/private")
                .env("UV_TOOL_DIR", "/unsupported")
                .args(["backup", "--output"])
                .arg(root.join(name))
                .output()?,
        )
    };
    let read = |name: &str| -> Result<serde_json::Value> {
        let output = backup(name)?;
        assert!(output.status.success(), "{output:?}");
        Ok(serde_json::from_slice(&fs::read(root.join(name))?)?)
    };
    let snapshot = read("初始.json")?;
    assert_eq!(snapshot["platform"], "linux");
    assert_eq!(snapshot["schema_version"], 2);
    assert_eq!(snapshot["providers"][2]["kind"], "npm");
    assert_eq!(
        snapshot["providers"][2]["packages"],
        json!([{"name":"@scope/probe","version":"1.2.3"}])
    );
    assert_eq!(snapshot["providers"][3]["kind"], "vscode");
    assert_eq!(
        snapshot["providers"][3]["packages"],
        json!([{"name":"publisher.test","version":"4.5.6"}])
    );
    assert!(!snapshot.to_string().contains("用户"));
    assert!(!snapshot.to_string().contains("private"));
    assert_eq!(snapshot["providers"][0]["packages"][0]["name"], "ripgrep");
    assert_eq!(snapshot["providers"][1]["status"], "complete");
    assert_eq!(snapshot["providers"][1]["packages"], serde_json::json!([]));
    assert!(!backup("初始.json")?.status.success());
    assert_eq!(
        serde_json::from_slice::<serde_json::Value>(&fs::read(root.join("初始.json"))?)?,
        snapshot
    );
    tool(&uv, "printf 'ruff v0.12.1\\n- ruff\\n'")?;
    fs::remove_file(&cargo)?;
    let partial = read("缺少.json")?;
    assert_eq!(partial["providers"][0]["status"], "unavailable");
    assert_eq!(partial["providers"][1]["packages"][0]["name"], "ruff");
    tool(
        &cargo,
        "printf 'ripgrep v14.0.0:\\n'; printf 'private\\n' >&2",
    )?;
    let failed = read("失败.json")?;
    assert_eq!(failed["providers"][0]["status"], "failed");
    assert!(!failed.to_string().contains("private"));
    fs::rename(&npm, root.join("other.js"))?;
    symlink(root.join("other.js"), &npm)?;
    fs::set_permissions(&vscode, fs::Permissions::from_mode(0o666))?;
    let refused = read("拒绝.json")?;
    for i in [2, 3] {
        assert_eq!(refused["providers"][i]["status"], "failed");
        assert_eq!(refused["providers"][i]["packages"], json!([]));
    }
    fs::rename(&uv, root.join("uv"))?;
    symlink(root.join("uv"), &uv)?;
    assert!(!backup("链接.json")?.status.success());
    assert!(!root.join("链接.json").try_exists()?);
    Ok(())
}
