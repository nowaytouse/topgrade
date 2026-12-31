//! Compiled explicitly by the isolated native runtime regression.
use std::{env, fs, io::Write, path::PathBuf};

fn main() {
    let root = PathBuf::from(env::var_os("RUNTIME_FIXTURE").unwrap());
    assert!(root.join("synthetic").is_file());
    let tool = env::current_exe()
        .unwrap()
        .file_stem()
        .unwrap()
        .to_str()
        .unwrap()
        .to_owned();
    if tool != "git" {
        assert_eq!(env::var_os("HOME").unwrap(), root.as_os_str());
    }
    let args: Vec<_> = env::args().skip(1).collect();
    let items: Vec<_> = args.iter().map(String::as_str).collect();
    let mode = fs::read_to_string(root.join("scenario")).unwrap();
    assert!(env::var_os("TEST_API_KEY").is_none());
    assert!(env::var_os("NODE_OPTIONS").is_none());
    writeln!(
        fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(root.join("calls"))
            .unwrap(),
        "{} {}",
        tool,
        args.join(" ")
    )
    .unwrap();
    match tool.as_str() {
        "cargo" | "git" => cargo_tools(&root, &tool, &items, &mode),
        "node" | "Code" | "code" | "Electron" => javascript(&root, &tool, &items, &mode),
        "rustup" => {
            assert_eq!(env::var("RUSTUP_AUTO_INSTALL").unwrap(), "0");
            assert!(env::var_os("RUSTUP_HOME").is_none() && env::var_os("CARGO_HOME").is_none());
            let host = match env::consts::OS {
                "windows" => "x86_64-pc-windows-msvc",
                "macos" => "aarch64-apple-darwin",
                _ => "x86_64-unknown-linux-gnu",
            };
            match items.as_slice() {
                ["toolchain", "list"] => {
                    println!("stable-{host} (default)");
                    println!("custom");
                    println!("nightly-x86_64-unknown-freebsd");
                    if root.join("rust-installed").exists() {
                        println!("1.92.1-{host}");
                    }
                }
                ["default"] => println!("stable-{host} (default)"),
                [
                    "toolchain",
                    "install",
                    "1.92.1",
                    "--profile",
                    "minimal",
                    "--no-self-update",
                ] => {
                    fs::write(root.join("rust-installed"), []).unwrap();
                }
                ["run", "1.92.1", "rustc", "--version", "--verbose"] => {
                    let host = if mode == "wrong-host" {
                        "x86_64-unknown-freebsd"
                    } else {
                        host
                    };
                    println!(
                        "rustc 1.92.1 (fixture)\nhost: {host}\nrelease: 1.92.1\ncommit-hash: 0123456789abcdef0123456789abcdef01234567\ncommit-date: 2026-01-21"
                    );
                }
                _ => panic!("unexpected rustup invocation"),
            }
        }
        "uv" => {
            assert_eq!(env::var("UV_NO_CONFIG").unwrap(), "1");
            assert_eq!(env::var("UV_PYTHON_DOWNLOADS").unwrap(), "never");
            assert!(env::var_os("UV_TOOL_DIR").is_none() && env::var_os("PYTHONPATH").is_none());
            match items.as_slice() {
                [
                    "tool",
                    "list",
                    "--no-config",
                    "--no-progress",
                    "--color",
                    "never",
                ] => {
                    assert_eq!(env::var("UV_OFFLINE").unwrap(), "1");
                    if root.join("uv-installed").exists() {
                        if mode == "bad-version" {
                            println!("fixture v1.2.2");
                        } else {
                            println!("fixture v1.2.3");
                        }
                    }
                }
                [
                    "tool",
                    "install",
                    "--force",
                    "--no-config",
                    "--no-progress",
                    "--color",
                    "never",
                    "--no-python-downloads",
                    "fixture==1.2.3",
                ] => {
                    assert!(env::var_os("UV_OFFLINE").is_none());
                    fs::write(root.join("uv-installed"), []).unwrap();
                }
                _ => panic!("unexpected uv invocation"),
            }
        }
        "mise" => {
            assert_eq!(env::var("MISE_NO_ENV").unwrap(), "1");
            assert_eq!(env::var("MISE_NO_HOOKS").unwrap(), "1");
            assert!(env::var_os("MISE_TRUSTED_CONFIG_PATHS").is_none());
            let cwd = env::current_dir().unwrap().canonicalize().unwrap();
            assert!(cwd.starts_with(root.join("temp").canonicalize().unwrap()));
            assert_eq!(
                PathBuf::from(env::var_os("MISE_CONFIG_DIR").unwrap())
                    .canonicalize()
                    .unwrap(),
                cwd.join("global-config")
            );
            let has = |arg: &str| items.contains(&arg);
            if has("ls") {
                assert!(has("--installed") && has("core") && has("--no-config"));
                if root.join("mise-installed").exists() {
                    println!(
                        "{{\"node\":[{{\"version\":\"24.11.0\",\"installed\":true,\"scheduled_for_pruning\":{}}}]}}",
                        mode == "pruning"
                    );
                } else {
                    println!("{{}}");
                }
            } else if has("latest") {
                assert!(has("core:node@latest"));
                println!("24.11.0");
            } else if has("lock") {
                assert!(has("--no-hooks") && has("--platform"));
                let platforms = items.last().unwrap().split(',').collect::<Vec<_>>();
                for host in ["macos-arm64", "macos-x64", "windows-x64"] {
                    assert!(platforms.contains(&host));
                }
                if cfg!(target_os = "linux") {
                    assert!(platforms.contains(&if cfg!(target_arch = "aarch64") {
                        "linux-arm64"
                    } else {
                        "linux-x64"
                    }));
                }
                assert!(fs::read_to_string("mise.toml").unwrap().contains("24.11.0"));
                fs::write(
                    "mise.lock",
                    if mode == "empty" {
                        ""
                    } else {
                        "lockfile_version = 3\n"
                    },
                )
                .unwrap();
                if mode == "manifest" {
                    fs::write("mise.toml", "changed").unwrap();
                }
            } else if has("install") {
                assert!(has("--no-hooks") && has("--locked") && has("--yes"));
                assert_eq!(
                    fs::read_to_string("mise.lock").unwrap(),
                    "lockfile_version = 3\n"
                );
                fs::write(root.join("mise-installed"), []).unwrap();
                if mode == "tamper" {
                    fs::write("mise.lock", "changed").unwrap();
                }
            } else {
                panic!("unexpected mise invocation");
            }
        }
        _ => panic!("unexpected tool"),
    }
}

fn cargo_tools(root: &std::path::Path, tool: &str, args: &[&str], mode: &str) {
    const REV: &str = "0123456789abcdef0123456789abcdef01234567";
    const REPO: &str = "https://github.com/BurntSushi/ripgrep.git";
    let work = env::current_dir().unwrap().canonicalize().unwrap();
    assert!(work.starts_with(root.join("temp").canonicalize().unwrap()));
    assert_eq!(env::var("GIT_CONFIG_NOSYSTEM").unwrap(), "1");
    assert_eq!(env::var("GIT_TERMINAL_PROMPT").unwrap(), "0");
    assert_eq!(env::var("GIT_ALLOW_PROTOCOL").unwrap(), "https");
    for key in ["GIT_CONFIG_COUNT", "RUSTC_WRAPPER", "RUSTUP_HOME"] {
        assert!(env::var_os(key).is_none());
    }
    if tool == "git" {
        assert_eq!(args, ["ls-remote", "--symref", REPO, "HEAD"]);
        assert_eq!(
            PathBuf::from(env::var_os("HOME").unwrap())
                .canonicalize()
                .unwrap(),
            work
        );
        println!("ref: refs/heads/main\tHEAD\n{REV}\tHEAD");
        if mode == "ambiguous-head" {
            println!("{REV}\tHEAD");
        }
        return;
    }
    assert_eq!(
        PathBuf::from(env::var_os("CARGO_HOME").unwrap())
            .canonicalize()
            .unwrap(),
        work
    );
    assert_eq!(env::var("RUSTUP_AUTO_INSTALL").unwrap(), "0");
    let cargo = root.join(".cargo");
    let rg = format!("rg{}", env::consts::EXE_SUFFIX);
    let which = cargo.join("fixture-source");
    let check_root = |path: &str| assert_eq!(PathBuf::from(path), cargo);
    let (source, git) = match args {
        ["install", "--list", "--root", path] => {
            check_root(path);
            assert_eq!(env::var("CARGO_NET_OFFLINE").unwrap(), "true");
            if let Ok(source) = fs::read_to_string(&which) {
                let origin = if source == "git" {
                    format!(" ({REPO}?rev={REV}#01234567)")
                } else {
                    String::new()
                };
                println!("ripgrep v15.2.0{origin}:\n    {rg}");
            }
            return;
        }
        [
            "install",
            "--root",
            path,
            "--locked",
            "--force",
            "--git",
            REPO,
            "--rev",
            REV,
            "ripgrep",
        ] => {
            check_root(path);
            let actual = if mode == "wrong-receipt" {
                "0123456789abcdef0123456789abcdef01234568"
            } else {
                REV
            };
            (format!("git+{REPO}?rev={REV}#{actual}"), true)
        }
        [
            "install",
            "--root",
            path,
            "--locked",
            "--registry",
            "crates-io",
            "--version",
            "15.2.0",
            "ripgrep",
        ] => {
            check_root(path);
            (
                "registry+https://github.com/rust-lang/crates.io-index".into(),
                false,
            )
        }
        _ => panic!("Unexpected Cargo invocation"),
    };
    assert!(env::var_os("CARGO_NET_OFFLINE").is_none());
    let path = cargo.join("bin").join(&rg);
    fs::write(&path, b"inert").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(which, if git { "git" } else { "registry" }).unwrap();
    let target = match env::consts::OS {
        "windows" => "x86_64-pc-windows-msvc",
        "macos" => "aarch64-apple-darwin",
        _ => "x86_64-unknown-linux-gnu",
    };
    let doc = r#"{"installs":{"ripgrep 15.2.0 (SOURCE)":{"bins":["EXECUTABLE"],"profile":"release","target":"TARGET","features":[],"all_features":false,"no_default_features":false,"version_req":null,"rustc":"synthetic"}}}"#
        .replace("TARGET",target)
        .replace("SOURCE", &source)
        .replace("EXECUTABLE", &rg);
    fs::write(cargo.join(".crates2.json"), doc).unwrap();
}

fn javascript(root: &std::path::Path, tool: &str, items: &[&str], mode: &str) {
    let entry = std::path::Path::new(items[0]);
    assert!(entry.starts_with(root));
    assert_eq!(fs::read(entry).unwrap(), b"fixture CLI");
    for name in ["NODE_PATH", "VSCODE_PORTABLE", "Npm_Config_Registry"] {
        assert!(env::var_os(name).is_none(), "{name}");
    }
    let work = env::current_dir().unwrap().canonicalize().unwrap();
    assert!(work.starts_with(root.join("temp").canonicalize().unwrap()));
    if tool == "node" {
        assert!(env::var_os("ELECTRON_RUN_AS_NODE").is_none());
        assert_eq!(
            PathBuf::from(env::var_os("NPM_CONFIG_CACHE").unwrap()),
            work.join("cache")
        );
        assert_eq!(entry.file_name().unwrap(), "npm-cli.js");
        assert_eq!(&items[2..4], ["--global", "--prefix"]);
        assert_eq!(std::path::Path::new(items[4]), root.join(".local"));
        assert!(items.contains(&"--ignore-scripts"));
        assert_eq!(
            items
                .iter()
                .filter(|flag| **flag == "--strict-ssl=true")
                .count(),
            1
        );
        match items[1] {
            "ls" => {
                for flag in ["--offline", "--json", "--long", "--depth=0"] {
                    assert!(items.contains(&flag), "{flag}");
                }
                if mode == "js-tamper" {
                    fs::write(entry, b"tamper").unwrap();
                }
                println!("{}", fs::read_to_string(root.join("npm.json")).unwrap());
            }
            "view" => {
                assert!(items.contains(&"--json"));
                assert_eq!(
                    &items[items.len() - 4..],
                    ["--", "@scope/tool", "name", "dist-tags"]
                );
                if mode == "js-ambiguous" {
                    println!(
                        "{}",
                        r#"[{"name":"@scope/tool","dist-tags":{"beta":"2.0.0","beta":"2.1.0"}}]"#
                    );
                } else {
                    println!(
                        "{}",
                        r#"[{"name":"@scope/tool","dist-tags":{"beta":"2.0.0-beta.1","latest":"1.2.3"}}]"#
                    );
                }
            }
            "install" => {
                assert_eq!(
                    &items[items.len() - 2..],
                    ["--", "@scope/tool@2.0.0-beta.1"]
                );
                assert!(items.contains(&"--no-save"));
                if mode != "js-drift" {
                    fs::copy(root.join("npm-target.json"), root.join("npm.json")).unwrap();
                }
                if mode == "js-failure" {
                    std::process::exit(12);
                }
            }
            _ => panic!("unexpected npm invocation"),
        }
    } else {
        assert_eq!(entry.file_name().unwrap(), "cli.js");
        assert_eq!(env::var("ELECTRON_RUN_AS_NODE").unwrap(), "1");
        let state = root.join("extension");
        match &items[1..] {
            ["--list-extensions", "--show-versions"] => {
                let version = fs::read_to_string(&state).unwrap_or_else(|_| "1.2.3".into());
                println!("publisher.example@{version}");
            }
            ["--install-extension", "Publisher.Example@2.0.0", "--force"] => {
                if mode != "js-drift" {
                    fs::write(state, "2.0.0").unwrap();
                }
            }
            ["--install-extension", "Publisher.Example", "--force"] => {
                fs::write(state, "3.0.0").unwrap()
            }
            _ => panic!("unexpected VS Code invocation"),
        }
    }
}
