//! Exercise the production capture/configure paths without ambient provider
//! discovery. The child sees only a unique account populated with local binaries.
use crate::{mise_tools as mise, python_tools as uv, toolchains as rust};
use std::{
    env, fs,
    path::{Path, PathBuf},
    process::Command,
    sync::{Arc, atomic::AtomicBool},
};

fn program(home: &Path, name: &str) -> PathBuf {
    home.join(if matches!(name, "rustup" | "cargo") {
        ".cargo/bin"
    } else {
        ".local/bin"
    })
    .join(format!("{name}{}", env::consts::EXE_SUFFIX))
}

#[test]
fn native_runtime_round_trip() {
    if let Some(home) = env::var_os("STUDIO_TEST_RUNTIME_CHILD") {
        let root = PathBuf::from(home);
        assert_eq!(
            fs::read_to_string(root.join("synthetic")).unwrap(),
            "native fixture"
        );
        assert_eq!(
            root.canonicalize().unwrap(),
            env::current_dir().unwrap().canonicalize().unwrap()
        );
        assert_eq!(crate::process::user_home().unwrap(), root);
        exercise(&root);
        return;
    }
    let mut temp = studio_core::output::Workspace::new("studio-runtime-test-").unwrap();
    let root = temp.path().join("合成 account");
    let exe = temp.path().join("test-runtime.exe");
    let status = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(["--edition=2024", "tests/fixtures/runtime_tool.rs", "-o"])
        .arg(&exe)
        .status()
        .unwrap();
    assert!(status.success());
    for name in [
        "rustup",
        "uv",
        "mise",
        "cargo",
        "git",
        "node",
        code_program(),
    ] {
        let path = program(&root, name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::copy(&exe, &path).unwrap();
    }
    for name in ["temp", "data", "state", "config", "roaming", "local"] {
        fs::create_dir(root.join(name)).unwrap();
    }
    fs::write(root.join("synthetic"), "native fixture").unwrap();
    let mut child = Command::new(env::current_exe().unwrap());
    child
        .env_clear()
        .current_dir(&root)
        .args([
            "--exact",
            "runtime_tests::native_runtime_round_trip",
            "--nocapture",
        ])
        .env("STUDIO_TEST_RUNTIME_CHILD", &root)
        .env("RUNTIME_FIXTURE", &root)
        .env("PATH", root.join(".local/bin"))
        .env("USERPROFILE", &root)
        .env("HOME", &root)
        .env("APPDATA", root.join("roaming"))
        .env("LOCALAPPDATA", root.join("local"))
        .env("XDG_DATA_HOME", root.join("data"))
        .env("XDG_CONFIG_HOME", root.join("config"))
        .env("XDG_STATE_HOME", root.join("state"));
    for key in ["TMP", "TMPDIR", "TEMP"] {
        child.env(key, root.join("temp"));
    }
    for key in [
        "TEST_API_KEY",
        "NODE_OPTIONS",
        "NODE_PATH",
        "VSCODE_PORTABLE",
        "ELECTRON_RUN_AS_NODE",
        "Npm_Config_Registry",
        "NPM_CONFIG_CACHE",
        "CARGO_HOME",
        "GIT_CONFIG_COUNT",
        "RUSTC_WRAPPER",
        "RUSTUP_HOME",
        "UV_TOOL_DIR",
        "PYTHONPATH",
        "MISE_TRUSTED_CONFIG_PATHS",
    ] {
        child.env(key, "synthetic-only");
    }
    if let Some(system) = env::var_os("SystemRoot") {
        child.env("SystemRoot", system);
    }
    let output = child.output().unwrap();
    assert!(
        output.status.success(),
        "{}",
        String::from_utf8_lossy(&output.stderr)
    );
    assert_eq!(fs::read_to_string(root.join("complete")).unwrap(), "ok");
    temp.cleanup().unwrap();
}

#[test]
fn substituted_runtime_cannot_start() {
    use crate::process::{Invocation, Runner, runtime};
    let temp = studio_core::output::Workspace::new("studio-tool-guard-").unwrap();
    let tool = temp.path().join("tool.exe");
    fs::write(&tool, b"inert").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o777)).unwrap();
        assert!(studio_core::input::open_program(&tool).is_err());
        fs::set_permissions(&tool, fs::Permissions::from_mode(0o700)).unwrap();
    }
    let mut runner = runtime(&tool, std::time::Duration::from_secs(1), None, |_| {
        panic!("changed tool launched")
    })
    .unwrap();
    let other = temp.path().join("other.exe");
    fs::copy(&tool, &other).unwrap();
    let command = Invocation {
        program: other,
        args: vec![],
        vscode_node: false,
        npm_node: false,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    assert!(runner.run(&command, &cancel).is_err());
    #[cfg(unix)]
    {
        fs::rename(&command.program, &tool).unwrap();
        assert!(
            runner
                .run(
                    &Invocation {
                        program: tool,
                        ..command
                    },
                    &cancel
                )
                .is_err()
        );
    }
    #[cfg(windows)]
    assert!(fs::write(&tool, b"replacement").is_err());
}

fn exercise(root: &Path) {
    let cancel = Arc::new(AtomicBool::new(false));
    let mode = |value: &str| fs::write(root.join("scenario"), value).unwrap();
    mode("capture");
    assert_eq!(rust::capture(cancel.clone()).unwrap(), ["stable"]);
    assert!(mise::capture(cancel.clone()).unwrap().is_empty());
    // Windows resolves the account with Known Folders, which ignores USERPROFILE.
    // Supply the fixture directly there. Never probe the real account from this test.
    #[cfg(windows)]
    let uv_capture = || uv::capture_at(program(root, "uv"), cancel.clone());
    #[cfg(not(windows))]
    let uv_capture = || {
        assert_eq!(crate::backup::uv_program().unwrap(), program(root, "uv"));
        uv::capture(cancel.clone())
    };
    assert!(uv_capture().unwrap().is_empty());
    let rust_request = || rust::RustRequest {
        channel: "1.92.1".into(),
    };
    let uv_request = || uv::Request {
        schema_version: 1,
        tools: vec![uv::PythonTool {
            name: "fixture".into(),
            version: Some("1.2.3".into()),
        }],
    };
    #[cfg(windows)]
    let install_uv = || uv::configure_at(program(root, "uv"), uv_request(), cancel.clone());
    #[cfg(not(windows))]
    let install_uv = || uv::configure(uv_request(), cancel.clone());
    let mise_request = || mise::Request {
        schema_version: 1,
        runtimes: vec![mise::RuntimeRequest {
            name: "node".into(),
            version: "latest".into(),
        }],
    };
    mode("normal");
    assert!(
        rust::configure(rust_request(), cancel.clone())
            .unwrap()
            .verified
    );
    assert!(install_uv().unwrap().verified);
    assert_eq!(install_uv().unwrap().tools[0].action, "already satisfied");
    assert!(
        mise::configure(mise_request(), cancel.clone())
            .unwrap()
            .verified
    );
    let calls = || fs::read_to_string(root.join("calls")).unwrap();
    assert_eq!(calls().matches("uv tool install").count(), 1);
    let before = calls();
    assert!(rust::configure(rust_request(), Arc::new(AtomicBool::new(true))).is_err());
    assert_eq!(calls(), before);

    mode("wrong-host");
    assert!(rust::configure(rust_request(), cancel.clone()).is_err());
    mode("bad-version");
    assert!(install_uv().is_err());
    for scenario in ["empty", "manifest", "tamper", "pruning"] {
        mode(scenario);
        let attempts = calls().matches(" install --yes --locked").count();
        assert!(
            mise::configure(mise_request(), cancel.clone()).is_err(),
            "{scenario}"
        );
        let executions = usize::from(matches!(scenario, "tamper" | "pruning"));
        assert_eq!(
            calls().matches(" install --yes --locked").count(),
            attempts + executions
        );
    }
    exercise_cargo(root);
    exercise_javascript(root).unwrap();
    let data = studio_platform::data_directory().unwrap();
    assert!(data.starts_with(root));
    let mut statuses = Vec::new();
    for entry in fs::read_dir(data.join("environment-history")).unwrap() {
        let path = entry.unwrap().path();
        for doc in ["network.json", "before.json", "request.json", "result.json"] {
            let bytes = fs::read(path.join(doc)).unwrap();
            let value: serde_json::Value = studio_core::json::decode(&bytes).unwrap();
            assert!(!String::from_utf8_lossy(&bytes).contains("synthetic-only"));
            if doc == "result.json" {
                statuses.push(value["status"].as_str().unwrap().to_string());
            }
        }
    }
    assert_eq!(
        statuses.iter().filter(|v| *v == "verified").count(),
        4 + 4 + 5
    );
    assert_eq!(
        statuses.iter().filter(|v| *v == "failed").count(),
        6 + 3 + 4
    );
    assert!(fs::read_dir(root.join("temp")).unwrap().next().is_none());
    fs::write(root.join("complete"), "ok").unwrap();
}

fn exercise_cargo(root: &Path) {
    use crate::cargo_tools::{Request, ToolRequest, configure_at};
    let deploy = |git_head: bool, cancelled: bool| {
        configure_at(
            program(root, "cargo"),
            git_head.then(|| program(root, "git")),
            root.join(".cargo"),
            Request {
                schema_version: 1,
                tools: vec![ToolRequest {
                    name: "ripgrep".into(),
                    git_head,
                    version: (!git_head).then(|| "15.2.0".to_owned()),
                }],
            },
            Arc::new(AtomicBool::new(cancelled)),
        )
    };
    let mode = |scenario: &str| fs::write(root.join("scenario"), scenario).unwrap();
    let calls = || fs::read_to_string(root.join("calls")).unwrap();
    mode("normal");
    let first = deploy(true, false).unwrap();
    assert!(first.verified);
    assert_eq!(
        first.tools[0].source_revision.as_deref(),
        Some("0123456789abcdef0123456789abcdef01234567")
    );
    assert_eq!(
        deploy(true, false).unwrap().tools[0].action,
        "already satisfied"
    );
    assert_eq!(calls().matches("git ls-remote").count(), 2);
    assert_eq!(calls().matches("--force --git").count(), 1);
    // A registry copy of the same version must not inherit a Git receipt.
    let exact = deploy(false, false).unwrap();
    assert!(exact.verified && exact.tools[0].source_revision.is_none());
    assert_eq!(
        deploy(false, false).unwrap().tools[0].action,
        "already satisfied"
    );
    assert_eq!(calls().matches("--registry crates-io --version").count(), 1);
    mode("wrong-receipt");
    assert!(deploy(true, false).is_err());
    // The short ID and visible semver still agree. Never rebuild to hide the conflict.
    mode("normal");
    assert!(deploy(true, false).is_err());
    mode("ambiguous-head");
    assert!(deploy(true, false).is_err());
    assert_eq!(calls().matches("--force --git").count(), 2);
    assert_eq!(calls().matches("git ls-remote").count(), 5);
    let before = calls();
    assert!(deploy(true, true).is_err());
    assert_eq!(calls(), before);
}

fn code_program() -> &'static str {
    if cfg!(windows) {
        "Code"
    } else if cfg!(target_os = "macos") {
        "Electron"
    } else {
        "code"
    }
}

fn exercise_javascript(root: &Path) -> anyhow::Result<()> {
    use crate::process::{Invocation, Runner};
    use std::time::Duration;
    let cancel = Arc::new(AtomicBool::new(false));
    let prefix = root.join(".local");
    let npm = prefix.join("lib/node_modules/npm/bin/npm-cli.js");
    let vscode = root.join(".local/share/code/resources/app/out/cli.js");
    for entry in [&npm, &vscode] {
        fs::create_dir_all(entry.parent().unwrap())?;
        fs::write(entry, b"fixture CLI")?;
    }
    let mode = |value: &str| fs::write(root.join("scenario"), value);
    let npm_root = crate::npm_tools::inventory_root(&prefix);
    let list = serde_json::json!({"path":npm_root,"dependencies":{"@scope/tool":{"name":"@scope/tool","version":"1.2.3","path":npm_root.join("node_modules/@scope/tool")}}});
    fs::write(root.join("npm.json"), list.to_string())?;
    mode("js-inventory")?;
    let command = Invocation {
        program: program(root, "node"),
        args: crate::npm_tools::list_args(&npm, &prefix)?,
        npm_node: true,
        vscode_node: false,
    };
    let timeout = Duration::from_secs(10);
    let result = crate::process::run_inventory(&command, &cancel, timeout)?;
    assert_eq!(result.code, 0, "{}", result.stderr);
    assert_eq!(
        crate::npm_tools::parse_inventory(&result.stdout, &npm_root)?[0].name,
        "@scope/tool"
    );
    let mut code = Invocation {
        program: program(root, code_program()),
        args: crate::vscode_tools::list_args(&vscode)?,
        npm_node: false,
        vscode_node: true,
    };
    let output = crate::process::run_inventory(&code, &cancel, timeout)?;
    assert_eq!(output.code, 0, "{}", output.stderr);
    assert_eq!(
        crate::vscode_tools::parse_inventory(&output.stdout)?[0].name,
        "publisher.example"
    );
    let work = studio_core::output::Workspace::new("js-test-")?;
    let mut runner =
        crate::process::javascript_runner(&command.program, &npm, timeout, &work, true)?;
    let calls = fs::read(root.join("calls"))?;
    code.args[0] = npm.to_str().unwrap().into();
    assert!(runner.run(&code, &cancel).is_err());
    let mut changed = command.clone();
    let other = root.join("npm-cli.js");
    fs::copy(&npm, &other)?;
    changed.args[0] = other.to_str().unwrap().into();
    assert!(runner.run(&changed, &cancel).is_err());
    assert_eq!(fs::read(root.join("calls"))?, calls);
    #[cfg(windows)]
    assert!(fs::write(&npm, b"tamper").is_err());
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        mode("js-tamper")?;
        assert!(runner.run(&command, &cancel).is_err());
        assert_eq!(fs::read(&npm)?, b"tamper");
        fs::write(&npm, b"fixture CLI")?;
        fs::set_permissions(&npm, fs::Permissions::from_mode(0o666))?;
        assert!(studio_core::input::open_program_source(&npm).is_err());
        fs::set_permissions(&npm, fs::Permissions::from_mode(0o600))?;
        assert!(studio_core::input::open_program_source(&npm).is_ok());
        assert!(studio_core::input::open_program(&npm).is_err());
    }
    drop(runner);
    exercise_js_deployment(root, &prefix, &npm, &vscode, &list)?;
    Ok(())
}

fn exercise_js_deployment(
    root: &Path,
    _prefix: &Path,
    _npm: &Path,
    _vscode: &Path,
    list: &serde_json::Value,
) -> anyhow::Result<()> {
    use crate::{npm_tools as npm, vscode_tools as code};
    let calls = || fs::read_to_string(root.join("calls")).unwrap();
    let mode = |value: &str| fs::write(root.join("scenario"), value);
    #[cfg(target_os = "linux")]
    fs::copy(
        program(root, code_program()),
        root.join(".local/share/code/code"),
    )?;
    let deploy_npm = |cancelled| {
        let request = npm::Request {
            packages: vec![crate::backup::Package {
                name: "@scope/tool".into(),
                version: "1.2.3".into(),
            }],
            tag: Some("beta".into()),
        };
        let cancel = Arc::new(AtomicBool::new(cancelled));
        #[cfg(target_os = "linux")]
        {
            npm::configure(request, cancel)
        }
        #[cfg(not(target_os = "linux"))]
        {
            npm::configure_at(&program(root, "node"), _npm, _prefix, request, cancel)
        }
    };
    let deploy_code = |exact: bool, cancelled| {
        let request = code::Request {
            schema_version: 1,
            extensions: vec![code::ExtensionRequest {
                id: "Publisher.Example".into(),
                version: exact.then(|| "2.0.0".into()),
            }],
        };
        let cancel = Arc::new(AtomicBool::new(cancelled));
        #[cfg(target_os = "linux")]
        {
            code::configure(request, cancel)
        }
        #[cfg(not(target_os = "linux"))]
        {
            code::configure_at(&program(root, code_program()), _vscode, request, cancel)
        }
    };
    let mut target = list.clone();
    target["dependencies"]["@scope/tool"]["version"] = "2.0.0-beta.1".into();
    fs::write(root.join("npm-target.json"), target.to_string())?;
    mode("js-tag")?;
    let first = deploy_npm(false)?;
    assert!(first.verified);
    assert_eq!(first.packages[0].installed.as_deref(), Some("2.0.0-beta.1"));
    assert_eq!(deploy_npm(false)?.packages[0].action, "already satisfied");
    assert_eq!(calls().matches("npm-cli.js view ").count(), 2);
    assert_eq!(calls().matches("npm-cli.js install ").count(), 1);
    for case in ["js-drift", "js-ambiguous", "js-failure"] {
        fs::write(root.join("npm.json"), list.to_string())?;
        mode(case)?;
        let old = calls();
        assert!(deploy_npm(false).is_err(), "{case}");
        let run = &calls()[old.len()..];
        assert_eq!(run.matches("npm-cli.js ls ").count(), 2);
        assert_eq!(run.matches("npm-cli.js view ").count(), 1);
        assert_eq!(
            run.matches("npm-cli.js install ").count(),
            usize::from(case != "js-ambiguous")
        );
    }
    mode("js-exact")?;
    assert!(deploy_code(true, false)?.verified);
    assert_eq!(
        deploy_code(true, false)?.extensions[0].action,
        "already satisfied"
    );
    assert_eq!(calls().matches("--install-extension").count(), 1);
    mode("js-rolling")?;
    let rolling = deploy_code(false, false)?;
    assert_eq!(
        rolling.extensions[0].installed_version.as_deref(),
        Some("3.0.0")
    );
    mode("js-drift")?;
    let old = calls();
    assert!(deploy_code(true, false).is_err());
    let run = &calls()[old.len()..];
    assert_eq!(run.matches("--list-extensions").count(), 2);
    assert_eq!(run.matches("--install-extension").count(), 1);
    let old = calls();
    assert!(deploy_code(true, true).is_err());
    assert!(deploy_npm(true).is_err());
    assert_eq!(calls(), old);
    let mut pinned = 0;
    for item in fs::read_dir(studio_platform::data_directory()?.join("environment-history"))? {
        let path = item?.path();
        let report: serde_json::Value =
            studio_core::json::decode(&fs::read(path.join("result.json"))?)?;
        let request: serde_json::Value =
            studio_core::json::decode(&fs::read(path.join("request.json"))?)?;
        if request["provider"] != "npm-global" {
            continue;
        }
        assert_eq!(request["request"]["tag"], "beta");
        assert_eq!(request["install_scripts"], "disabled");
        let selected = path.join("resolved.json");
        if selected.try_exists()? {
            let target: serde_json::Value = studio_core::json::decode(&fs::read(selected)?)?;
            assert_eq!(target["versions"]["@scope/tool"], "2.0.0-beta.1");
            pinned += 1;
        } else {
            assert_eq!(report["status"], "failed");
        }
    }
    assert_eq!(pinned, 4);
    Ok(())
}
