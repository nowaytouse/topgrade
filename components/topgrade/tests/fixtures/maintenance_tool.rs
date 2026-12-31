//! Offline stand-in. Only the child CLI receives this directory on PATH.
use std::{
    env,
    fs::{self, OpenOptions},
    io::Write,
    process,
};

fn main() {
    let invoked_at = env::current_dir().unwrap();
    let program = env::current_exe().unwrap();
    env::set_current_dir(program.parent().unwrap()).unwrap();
    let tool = program.file_stem().unwrap().to_str().unwrap();
    let args: Vec<_> = env::args().skip(1).collect();
    // The background server and its readiness probe can start together.
    let mut calls = OpenOptions::new()
        .create(true)
        .read(true)
        .append(true)
        .open("calls")
        .unwrap();
    calls.lock().unwrap();
    calls
        .write_all(format!("{tool} {}\n", args.join(" ")).as_bytes())
        .unwrap();
    drop(calls);
    if tool == "crane" {
        for key in ["FIXTURE_CASE", "REGISTRY_AUTH_FILE", "DOCKER_AUTH_CONFIG", "GIT_DIR"] {
            assert!(env::var_os(key).is_none(), "{key}");
        }
        assert_eq!(env::var("HTTPS_PROXY").unwrap(), "http://proxy.example.invalid:8080");
        assert_eq!(env::var("HTTP_PROXY").unwrap(), "http://127.0.0.1:28999");
        assert_eq!(env::var("NO_PROXY").unwrap(), "localhost,127.0.0.1");
        let dir = std::path::PathBuf::from(env::var_os("DOCKER_CONFIG").unwrap());
        assert_eq!(dir.canonicalize().unwrap(), invoked_at.canonicalize().unwrap());
        assert_eq!(env::var_os("HOME").unwrap(), dir.as_os_str());
        assert_eq!(fs::read(dir.join("config.json")).unwrap(), br#"{"auths":{}}"#);
        let case = fs::read_to_string("image-case").unwrap();
        let tag = if case == "images-tags-check" {
            "docker.io/library/rust:1.100"
        } else {
            "docker.io/library/rust:1.90"
        };
        let digest = if case == "images-unpublished" {
            "sha256:bc5857ac9458293d5111ab85c952172cd7f56bceb4e3014ddc4cafac8927b313"
        } else {
            "sha256:9dafe9736ba8ab8fb20f05f3055721adfc56b9b8a011265f5a9b237608156f58"
        };
        assert_eq!(args.len(), 2);
        match args[0].as_str() {
            "ls" => {
                assert_eq!(args[1], "docker.io/library/rust");
                assert!(case.starts_with("images-tags-"));
                println!("1.99\nv2.0\n2.0-test\n1.100\n1.100");
                if case == "images-tags-ambiguous" {
                    println!("1.0100");
                }
            }
            "digest" => {
                assert_eq!(args[1], tag);
                if case == "images-denied" {
                    eprintln!("denied: unexpected EOF private-registry");
                    process::exit(1)
                }
                if case == "images-retry" && !std::path::Path::new("retried-image").exists() {
                    fs::write("retried-image", "once").unwrap();
                    eprintln!("connection reset by peer");
                    process::exit(1)
                }
                println!("{digest}");
            }
            "manifest" => {
                assert_eq!(args[1], format!("{tag}@{digest}"));
                if case == "images-unpublished" {
                    println!(r#"{{"schemaVersion":2,"manifests":[]}}"#);
                } else {
                    let digest = format!("sha256:{}", "a".repeat(64));
                    if case == "images-mismatch" {
                        print!(" ");
                    }
                    println!(r#"{{"schemaVersion":2,"config":{{"digest":"{digest}"}},"layers":[]}}"#);
                }
            }
            _ => panic!("unsupported registry action"),
        }
        return;
    }
    let case = env::var("FIXTURE_CASE").unwrap();
    let cwd = env::current_dir().unwrap();
    match (tool, args.join(" ").as_str()) {
        ("cursor" | "code", "--version") => match case.as_str() {
            #[cfg(target_os = "linux")]
            "cursor-drift" => {
                fs::rename("cursor", "original").unwrap();
                fs::copy("original", "cursor").unwrap();
                println!("1.95.0");
            }
            "cursor-other" => println!("cursor-wrong 1.90.1 (commit 0102)"),
            "cursor-large-version" => print!("1.95.0\n{}", "v".repeat(1_048_576)),
            "cursor-insider" => println!("1.095.00-insider\n0102\nx64"),
            "vscode-prefix" => println!("code 1.95.0 (commit 0102)"),
            _ => println!("1.95.0\n0102\nx64"),
        },
        ("cursor" | "code", s) if s.ends_with("--update-extensions") => {
            const NOTICE: &str = "[DEP0169] DeprecationWarning: `url.parse()` behavior is not standardized and prone to errors that have security implications. Use the WHATWG URL API instead. CVEs are not issued for `url.parse()` vulnerabilities.";
            const TRACE: &str = "(Use `Cursor --trace-deprecation ...` to show where the warning was created)";
            const FAILED: &str = "Error while updating extension example.test: aborted";
            match case.as_str() {
                "cursor-out" | "vscode-out" => println!("  {FAILED}"),
                "cursor-trailing" => print!("{FAILED}"),
                "cursor-ansi" | "vscode-ansi" => {
                    eprintln!("\x1b[31mError while updating exte\x1b[0mnsion example.test: aborted")
                }
                "cursor-progress" => eprint!("progress ...\r  {FAILED}"),
                "cursor-err" | "vscode-err" => eprintln!("\t{FAILED}"),
                "cursor-late" => {
                    println!("{FAILED}");
                    for _ in 0..3300 {
                        println!("123456789abcdef");
                    }
                }
                "cursor-exit" | "vscode-exit" => {
                    eprintln!("真实输出 fixture 非零");
                    process::exit(23);
                }
                "cursor-notice" | "cursor-verbose" | "cursor-mixed" | "cursor-both" => {
                    eprint!("(node:123) {NOTICE}\r\n{TRACE}\r\n");
                    if case == "cursor-mixed" {
                        eprintln!("真实输出 fixture 其他");
                    }
                    if case == "cursor-both" {
                        println!("{FAILED}");
                    }
                }
                "cursor-oversize" => println!("{}", "a".repeat(65_536)),
                "cursor-long" => println!("{}", "a".repeat(65_535)),
                _ => println!("真实输出 fixture 正常"),
            }
        }
        ("mise", "doctor --json") => match case.as_str() {
            "mise-malformed" => print!("{{"),
            "mise-duplicate" => print!("{}", r#"{"self_update_available":true,"other":[{"x":1,"\u0078":2}]}"#),
            "mise-unexpected" => {
                print!("{}", r#"{"self_update_available":true}"#);
                process::exit(2)
            }
            "mise-legacy" => print!("{{}}"),
            "mise-available" => {
                print!("{}", r#"{"self_update_available":true}"#);
                process::exit(1)
            }
            _ => print!("{}", r#"{"self_update_available":false}"#),
        },
        ("mise", "--help") => println!("self-update"),
        ("mise", "plugins update" | "self-update --yes") => (),
        ("mise", "upgrade --yes") => {
            if case == "mise-failed" {
                process::exit(9);
            }
        }
        ("mise", "env --json") => print!(
            "{}",
            match case.as_str() {
                "mise-env-invalid" => r#"{"a":"valid","b":"private-fixture\u0000error"}"#,
                "mise-env-alias" => r#"{"Fixture":"first","FIXTURE":"second"}"#,
                "mise-env-duplicate" => r#"{"x":"first","\u0078":"second"}"#,
                _ => r#"{"FIXTURE":"合成=a"}"#,
            }
        ),
        ("typst", "info -f json") => print!(
            "{}",
            match case.as_str() {
                "typst-duplicate" => r#"{"build":{"settings":{"self-update":true,"extra":{"a":false,"\u0061":true}}}}"#,
                "typst-off" => r#"{"build":{"settings":{"self-update":false}}}"#,
                _ => r#"{"build":{"settings":{"self-update":true}}}"#,
            }
        ),
        ("typst", "update") => {
            if case == "typst-failed" {
                process::exit(12);
            }
        }
        ("claude", "plugin marketplace list --json") => print!(
            "{}",
            match case.as_str() {
                "claude-duplicate" => r#"[{"name":"local","metadata":{"x":1,"\u0078":2}}]"#,
                "claude-alias" => r#"[{"name":"local"},{"name":"local"}]"#,
                _ => r#"[{"name":"local"}]"#,
            }
        ),
        ("claude", "plugin marketplace update") => {
            if case.starts_with("claude-retry-") {
                eprintln!("1 marketplace could not be refreshed (see --debug): local");
                process::exit(1)
            }
        }
        ("claude", "plugin marketplace update local --json") => {
            if case == "claude-retry-duplicate" {
                println!(
                    "{}",
                    r#"{"command":"marketplace-update","outcome":"ok","marketplace":"local","extra":{"k":true,"\u006b":false}}"#
                );
            } else {
                println!(
                    "{}",
                    r#"{"command":"marketplace-update","outcome":"ok","marketplace":"local"}"#
                );
            }
            if case == "claude-retry-status" {
                process::exit(1)
            }
        }
        ("claude", "plugin list --json") => {
            let item = r#"{"id":"example@local","scope":"user"}"#;
            match case.as_str() {
                "claude-malformed" => print!("["),
                "claude-hidden" => print!(
                    "{}",
                    r#"[{"id":"example@local","scope":"user","extra":{"x":1,"\u0078":2}}]"#
                ),
                "claude-repeat" => print!("[{item},{item}]"),
                "claude-option" => print!("{}", r#"[{"id":"--test@local","scope":"user"}]"#),
                "claude-oversize" => print!("[{}{}]", " ".repeat(16 * 1024 * 1024), item),
                _ => print!("[{}{item}]", " ".repeat(96 * 1024)),
            }
        }
        ("claude", "plugin update example@local --scope user" | "plugin update --test@local --scope user") => (),
        ("ruby", _) if case.starts_with("rake-") => {
            assert_eq!(args.len(), 4);
            assert_eq!(&args[..3], ["--disable=rubyopt", "-rrubygems", "-e"]);
            assert!(args[3].contains("Rake::VERSION"));
            for key in ["RUBYOPT", "RUBYLIB", "RUBYGEMS_GEMDEPS", "BUNDLE_GEMFILE"] {
                assert!(env::var_os(key).is_none());
            }
            let path = "reports/rake_profile-latest.json";
            match case.as_str() {
                "rake-create" | "rake-replace" | "rake-drift-fail" => fs::write(path, b"external").unwrap(),
                "rake-delete" => fs::remove_file(path).unwrap(),
                _ => {}
            }
            if case == "rake-untrusted" || case == "rake-drift-fail" {
                eprintln!("private-ruby-diagnostic");
                process::exit(19);
            }
            if case == "rake-newer" {
                println!("13.5.0");
            } else {
                println!("13.4.1");
            }
        }
        (
            "uv",
            "python list --only-downloads --all-versions --show-urls --output-format json --no-config --offline",
        ) if case.starts_with("py-preview-") => {
            assert_eq!(env::var("UV_NO_CONFIG").as_deref(), Ok("1"));
            for key in [
                "UV_PYTHON_DOWNLOADS_JSON_URL",
                "UV_PYTHON_INSTALL_MIRROR",
                "UV_INSECURE_HOST",
                "UV_CONFIG_FILE",
            ] {
                assert!(env::var_os(key).is_none());
            }
            let os = env::consts::OS;
            let arch = env::consts::ARCH;
            let libc = if cfg!(windows) {
                "none"
            } else if cfg!(target_env = "musl") {
                "musl"
            } else {
                "gnu"
            };
            let triple = if cfg!(windows) {
                format!("{}-pc-windows-msvc", if arch == "x86" { "i686" } else { arch })
            } else {
                format!("{arch}-unknown-linux-{libc}")
            };
            let tag = if case == "py-preview-cross" { "another" } else { &triple };
            let row = format!(
                r#"{{"implementation":"cpython","variant":"default","version":"3.16.0a2","key":"cpython-3.16.0a2-{os}-{arch}-{libc}","os":"{os}","arch":"{arch}","libc":"{libc}","path":null,"symlink":null,"version_parts":{{"major":3,"minor":16,"patch":0}},"url":"https://releases.astral.sh/github/python-build-standalone/releases/download/20261211/cpython-3.16.0a2%2B20261211-{tag}-install_only_stripped.tar.gz"}}"#
            );
            match case.as_str() {
                "py-preview-duplicate" => println!("[{row},{row}]"),
                "py-preview-field" => println!("[{}]", row.replace("\"os\":", "\"os\":\"other\",\"os\":")),
                "py-preview-error" => {
                    println!("[{row}]");
                    eprintln!("private-python");
                }
                _ => println!("[{row}]"),
            }
        }
        ("uv", "--version") => println!("uv 0.13.15"),
        ("uv", "self update") => eprintln!("uv was installed through an external package manager"),
        ("uv", "tool list") => {
            assert_eq!(env::var("UV_OFFLINE").unwrap(), "1");
            match case.as_str() {
                "uv-empty" => eprintln!("No tools installed"),
                "uv-blank" => eprintln!("No tools installed\n"),
                "uv-alias" => println!("foo-bar v1.2\n- foo\nFoo._BAR v1.3\n- other"),
                "uv-binary" => println!("foo-bar v1.2\n- ../escape"),
                _ => println!("foo-bar v1!2.0+cpu\n- foo.exe"),
            }
        }
        ("uv", "tool upgrade foo-bar") => {
            if case == "uv-trust" {
                println!("Certificate verification failed");
                eprintln!("error: timeout");
                process::exit(20);
            }
            if case == "uv-hash" {
                eprintln!("checksum mismatch\nerror: timeout");
                process::exit(21);
            }
        }
        ("uv", "python upgrade") => {}
        ("ollama", "list") => {
            if matches!(case.as_str(), "ollama-offline" | "ollama-server") && !cwd.join("ready").exists() {
                eprintln!("could not connect to Ollama");
                process::exit(1);
            }
            println!("NAME ID SIZE MODIFIED");
            if case == "ollama-empty" {
                return;
            }
            if case == "ollama-invalid-bytes" {
                std::io::stdout().write_all(&[0xff, 10]).unwrap();
                return;
            }
            println!("alpha:1 abc123456789 2 MB now");
            println!("alpha:1 abc123456789 2 MB now");
            if case == "ollama-invalid" {
                println!("--remote abc123456789 2 MB now");
            }
            if case == "ollama-partial" {
                println!("gamma:1 def");
            }
            if case == "ollama-added" && cwd.join("pull-1").exists() {
                println!("gamma:3 abc123456789 2 MB now");
            }
            if case == "ollama-pre" && cwd.join("before").exists() {
                return;
            }
            fs::write("before", "listed").unwrap();
            if case != "ollama-removed" || !cwd.join("pull-1").exists() {
                println!("beta:2 abc123456789 2 MB now");
            }
            if case == "ollama-final" && cwd.join("pull-2").exists() {
                println!("last:3 abc123456789 2 MB now");
            }
        }
        ("ollama", "serve") if case == "ollama-server" => {
            let marker = fs::File::create_new("server-owned").unwrap();
            marker.try_lock().unwrap();
            fs::write("ready", "ok").unwrap();
            std::thread::sleep(std::time::Duration::from_secs(15));
        }
        ("ollama", "pull alpha:1") => {
            fs::File::create_new("pull-1").unwrap();
            if case == "ollama-missing" {
                eprintln!("Error: pull model manifest: file does not exist");
                process::exit(1);
            }
            if case == "ollama-failed" {
                eprintln!("测试故障：连接中断");
                process::exit(23);
            }
        }
        ("ollama", "pull beta:2") => {
            fs::File::create_new("pull-2").unwrap();
        }
        ("git", "rev-parse --show-toplevel") => println!("{}", invoked_at.display()),
        ("git", "remote -v") => match case.as_str() {
            "git-inspect" => {
                eprintln!("Cookie: private-login");
                process::exit(1)
            }
            "git-empty" => {}
            _ => println!("origin\tfile:///test (fetch)"),
        },
        ("git", "rev-parse --verify --end-of-options HEAD^{commit}") => {
            if case == "git-readback" {
                process::exit(1);
            }
            println!("{}", "1".repeat(40));
        }
        ("git", "pull --ff-only --recurse-submodules") => {
            if case == "git-partial" {
                eprintln!("https://test:private-login@example.invalid");
                process::exit(1);
            }
        }

        ("nu", _) if case.starts_with("nu-") => {
            assert_eq!(args[..3], ["--no-config-file", "--no-history", "--commands"]);
            let path = |p: &std::path::Path| p.to_str().unwrap().replace('\\', "\\\\").replace('"', "\\\"");
            let dir = cwd.join("Nu 配置");
            let version = "0.118.0-nightly.1";
            if args[3].starts_with("[$nu.default-config-dir") {
                if case == "nu-invalid" {
                    println!(r#""private-nu""#);
                    return;
                }
                if case == "nu-overflow" {
                    print!("private-nu{}", "a".repeat(1024 * 1024));
                    return;
                }
                println!(r#"["{}","{}","{version}"]"#, path(&dir), path(&program));
                return;
            }
            let registry = std::path::PathBuf::from(env::var_os("TOPGRADE_NU_REGISTRY").unwrap());
            assert!(registry.starts_with(&dir));
            if args[3].starts_with("plugin add ") {
                assert_ne!(registry, dir.join("plugin.msgpackz"));
                assert!(env::var_os("TOPGRADE_NU_PLUGIN").is_some());
                if case == "nu-fail" {
                    eprintln!("private-nu");
                    process::exit(7)
                }
                fs::write(registry, b"ready").unwrap();
                if case == "nu-drift" {
                    fs::write(dir.join("plugin.msgpackz"), b"external").unwrap();
                }
                return;
            }
            assert!(args[3].starts_with("plugin list ") && args[3].contains("--registry"));
            let ready = fs::read(registry).unwrap() == b"ready";
            let mut rows = Vec::new();
            if case != "nu-new" && !(ready && case == "nu-unrelated") {
                rows.push(r#"{"name":"custom","version":"1.0","filename":"private-nu"}"#.to_owned());
            }
            if case == "nu-duplicate" {
                rows.push(rows[0].clone())
            }
            if ready {
                for name in ["polars", "formats", "gstat", "query", "inc"] {
                    let file = if case == "nu-foreign" && name == "polars" {
                        program.clone()
                    } else {
                        cwd.join(format!("nu_plugin_{name}{}", env::consts::EXE_SUFFIX))
                    };
                    rows.push(format!(
                        r#"{{"name":"{name}","filename":"{}","version":"{version}","status":"added","shell":null}}"#,
                        path(&file)
                    ));
                }
            }
            println!("[{}]", rows.join(","));
        }
        ("sqlite3", _) if case.starts_with("sqlite-") => {
            let stamp = if case == "sqlite-forged" {
                "date"
            } else {
                "2026-12-07 14:18:39"
            };
            let fossil = if case == "sqlite-dirty" {
                format!("{}alt1", "a".repeat(60))
            } else {
                "a".repeat(64)
            };
            let integrity = if case == "sqlite-error" { "error" } else { "ok" };
            println!("1\n{integrity}\n{stamp} {fossil}");
            match case.as_str() {
                "sqlite-extra" => println!("private-sqlite"),
                "sqlite-exit" => process::exit(3),
                "sqlite-diagnostic" => eprintln!("private-sqlite"),
                _ => {}
            }
        }

        ("gh", "skill list --json skillName,path,sourceURL,pinned") if case.starts_with("github-") => {
            let after = cwd.join("ran").exists();
            if case == "github-split" {
                print!("合成目录");
                std::io::stdout().flush().unwrap();
                eprint!("--header fixture-split");
                process::exit(23);
            }
            if case == "github-oversize" {
                // Otherwise valid inventory; the truncated prefix must never authorize a write.
                std::io::stdout().write_all(&vec![b' '; 16 * 1024 * 1024 + 1]).unwrap();
            }
            let source = match case.as_str() {
                "github-missing" => "",
                "github-source" if after => "https://github.com/example/other",
                _ => "https://github.com/example/original",
            };
            let path = match case.as_str() {
                "github-ambiguous" => cwd.join("fixed"),
                "github-relative" => "demo".into(),
                "github-parent" => cwd.join("child/../demo"),
                "github-path" if after => cwd.join("changed"),
                _ => cwd.join("demo"),
            };
            let source = if case == "github-unsafe" {
                "https://github.com/example/../other"
            } else {
                source
            };
            let pinned = case == "github-pinned" || after && case == "github-pin";
            let demo = format!(
                r#"{{"skillName":"demo","path":{:?},"pinned":{pinned},"sourceURL":"{source}"}}"#,
                path.to_str().unwrap()
            );
            let fixed = format!(
                r#"{{"skillName":"fixed","path":{:?},"pinned":true,"sourceURL":"https://github.com/example/original"}}"#,
                cwd.join("fixed").to_str().unwrap()
            );
            if case == "github-unstable" && after {
                println!("[{demo}]");
            } else if after {
                println!("[{fixed},{demo}]");
            } else {
                println!("[{demo},{fixed}]");
            }
        }
        ("gh", "skill update --all") if case.starts_with("github-") => {
            fs::write(cwd.join("ran"), "1").unwrap();
            if case == "github-oversize-after" {
                std::io::stderr().write_all(&vec![b' '; 16 * 1024 * 1024 + 1]).unwrap();
            }
            if case == "github-updated" {
                eprintln!("\x1b[32mUpdated demo\x1b[0m");
            } else {
                println!("All skills are up to date.");
                if case == "github-foreign" {
                    println!("Updated other");
                }
                if case == "github-fixed" {
                    println!("Updated fixed");
                }
            }
            if case == "github-warning" {
                eprintln!("! Skipping changed");
            }
            if case == "github-exit" {
                process::exit(23);
            }
        }
        ("skills", "update --global") | ("npx", "--yes skills update --global") if case.starts_with("skill-") => {
            let path = cwd.join("state/skills/.skill-lock.json");
            let old = fs::read_to_string(&path).unwrap();
            match case.as_str() {
                "skill-updated" => fs::write(&path, old.replace("abc", "def").replace("old", "new")).unwrap(),
                "skill-changed" => fs::write(&path, old.replace("original", "changed")).unwrap(),
                "skill-error" => eprintln!("\x1b[31mFailed to update example\x1b[0m"),
                "skill-unconfirmed" => return,
                "skill-current" | "skill-runner" | "skill-managed" => {}
                "skill-managed-damaged" => fs::write(cwd.join(".agents/skills/example/SKILL.md"), "").unwrap(),
                _ => panic!("unexpected installer call"),
            }
            println!("All global skills are up to date");
        }
        ("gh", "skill list --json skillName,path,sourceURL,pinned") if case == "skill-log-check" => {
            eprintln!("private-fixture");
            process::exit(23);
        }
        ("gh", "skill list --json skillName,path,sourceURL,pinned")
            if case.ends_with("-check") || case.starts_with("skill-managed") =>
        {
            if matches!(case.as_str(), "skill-local-check" | "skill-project-check") {
                let dir = if case == "skill-local-check" {
                    cwd.clone()
                } else {
                    cwd.join("project")
                };
                let path = dir.join(".agents/skills/extra");
                println!(
                    r#"[{{"skillName":"extra","sourceURL":"https://github.com/org/repo","pinned":false,"path":{:?}}}]"#,
                    path.to_str().unwrap()
                );
            } else {
                println!("[]");
            }
        }
        ("npm", "root --global") if case.starts_with("audit-") => println!("{}", cwd.join("global").display()),
        ("npm", "--version") if case == "audit-mismatch" => println!("1.2.4"),
        ("rustc", "--version") if case == "version-ok" => eprintln!("\n\x1b[32mrustc 1.2.3 合成\x1b[0m\u{7}\nignored"),
        ("rustc", "--version") if case == "version-secret" => eprintln!("rustc 1.2.3 to\x1b[31mken=private-version"),
        ("rustc", "--version") if case == "version-empty" => println!("  "),
        ("rustc", "--version") if case == "version-exit" => {
            println!("rustc 1.2.3");
            process::exit(2);
        }
        ("cargo-cyclonedx", "cyclonedx --version") if case == "version-ok" => println!("cyclonedx 4.5.6"),
        ("cargo", "update" | "update --dry-run") if case.starts_with("review") || case.starts_with("images-") => {
            assert!(invoked_at.starts_with(&cwd) && !invoked_at.starts_with(cwd.join("demo")));
            for key in [
                "GIT_DIR",
                "GIT_WORK_TREE",
                "GIT_INDEX_FILE",
                "GIT_COMMON_DIR",
                "GIT_SSL_NO_VERIFY",
                "GIT_CONFIG_COUNT",
                "GIT_CONFIG_KEY_0",
                "GIT_CONFIG_VALUE_0",
                "GIT_CONFIG_VALUE_42",
            ] {
                assert!(env::var_os(key).is_none(), "{key}");
            }
            assert_eq!(env::var("GIT_ALLOW_PROTOCOL").unwrap(), "file");
            assert_eq!(env::var("GIT_CONFIG_NOSYSTEM").unwrap(), "1");
            assert_eq!(fs::read(invoked_at.join("Cargo.lock")).unwrap(), b"old\n");
            assert!(invoked_at.join("Cargo.toml").is_file());
            assert_eq!(fs::metadata(invoked_at.join("src/main.rs")).unwrap().len(), 0);
            for name in ["target", "cache", "private"] {
                assert!(!invoked_at.join(name).exists());
            }
            if case == "review-auth" {
                eprintln!("timeout was reached then CERTIFICATE failure private-fixture");
                process::exit(101);
            }
            if case == "review-changed" || case == "review-retry" && !cwd.join("retried").exists() {
                if case == "review-changed" {
                    fs::write(invoked_at.join("Cargo.lock"), "interrupted").unwrap();
                } else {
                    fs::write(cwd.join("retried"), "1").unwrap();
                }
                eprintln!("connection RESET by peer private-fixture");
                process::exit(101);
            }
            if case == "review-unrelated" {
                fs::write(invoked_at.join("Cargo.toml"), "unreviewed").unwrap();
            }
            if args.len() == 1 && !case.starts_with("images-") {
                fs::write(invoked_at.join("Cargo.lock"), format!("{case}\n")).unwrap();
            }
        }
        ("tldr", "--show-paths") => {
            println!(
                "Config path: {} (OS convention)",
                cwd.join("tealdeer/config.toml").display()
            );
            let base = if case == "tldr-other" { "other" } else { "tealdeer" };
            println!("Cache dir: {} (OS convention)", cwd.join(base).display());
        }
        ("tldr", "--update") if case == "tldr-other" => {}
        ("tldr", _) if args.len() == 3 && args[0] == "--override-config" && args[2] == "--update" => {
            if case.starts_with("tldr-zip-") {
                eprintln!(
                    "Could not download tldr pages from https://github.com/tldr-pages/tldr/releases/latest/download/tldr-pages.en.zip: Err(Io(Kind(UnexpectedEof)))"
                );
                process::exit(1);
            }
            let mut dirs = fs::read_dir("tealdeer")
                .unwrap()
                .flatten()
                .filter(|d| d.file_type().unwrap().is_dir() && d.file_name() != "tldr-pages");
            let stage = dirs.next().unwrap();
            assert!(dirs.next().is_none() && args[1].contains(stage.file_name().to_str().unwrap()));
            for lang in ["en", "zh"] {
                if lang == "zh" && case == "tldr-incomplete" {
                    break;
                }
                let pages = stage.path().join(format!("tldr-pages/pages.{lang}/common"));
                fs::create_dir_all(&pages).unwrap();
                fs::write(pages.join("tar.md"), b"tar").unwrap();
            }
            if case == "tldr-changed" {
                fs::write("tealdeer/config.toml", b"changed").unwrap();
            }
        }
        ("helm", "repo list --output json") => match case.as_str() {
            "duplicate" => println!(r#"[{{"name":"safe","name":"unsafe","url":""}}]"#),
            "names" => println!(r#"[{{"name":"repo","url":""}},{{"name":"REPO","url":""}}]"#),
            _ => println!(r#"[{{"name":"bitnami","url":"https://charts.bitnami.com/bitnami"}}]"#),
        },
        ("helm", "env HELM_REPOSITORY_CACHE") => println!("{}", cwd.join("cache").display()),
        ("helm", "env HELM_REPOSITORY_CONFIG") => println!("{}", cwd.join("config.yaml").display()),
        ("helm", "search repo --regexp ^bitnami/ --output json") => {
            println!("[]");
            if case == "drift" {
                fs::write("config.yaml", b"changed").unwrap();
            }
        }
        ("helm", "repo update" | "repo update bitnami") => match case.as_str() {
            "failure" => eprintln!("Unable to get an update from repository"),
            "empty" => {
                eprintln!("Error: no repositories found. You must add one before updating");
                process::exit(1)
            }
            "mixed" => {
                eprintln!("Error: no repositories found. You must add one before updating\nfatal");
                process::exit(1)
            }
            "exit" => {
                eprintln!("no repositories found");
                process::exit(9)
            }
            "changed" => println!("updated"),
            _ => process::exit(45),
        },
        ("curl", _) if case.starts_with("tldr-zip-") => {
            assert_eq!(
                args.last().unwrap(),
                "https://codeload.github.com/tldr-pages/tldr/zip/refs/heads/main"
            );
            let i = args.iter().position(|v| v == "--output").unwrap();
            let file = std::path::Path::new(&args[i + 1]);
            assert!(file.starts_with(cwd.join("tealdeer")) && file.ends_with("pages.zip"));
            fs::copy(cwd.join("fixture.zip"), file).unwrap();
        }
        ("curl", _) => {
            assert_eq!(args[0], "--disable");
            assert!(args.iter().any(|arg| arg == "--globoff"));
            assert!(args.iter().any(|arg| arg == "--no-location"));
            assert!(!args.iter().any(|arg| arg == "--location"));
            let first = "https://charts.bitnami.com/bitnami/index.yaml";
            let official = "https://repo.broadcom.com/bitnami-files/index.yaml";
            let url = args.last().unwrap().as_str();
            assert!(url == first || url == official);
            let host = url.split('/').nth(2).unwrap();
            if case == "certificate" {
                process::exit(60);
            }
            if case.starts_with("hop-") && url == first {
                let next = match case.as_str() {
                    "hop-loop" => first,
                    "hop-official" | "hop-via" => official,
                    "hop-other" => "https://lookalike.invalid/fake?sig=test-secret",
                    "hop-http" => "http://charts.bitnami.com/bitnami/index.yaml",
                    "hop-auth" => "https://user@repo.broadcom.com/bitnami-files/index.yaml",
                    _ => panic!("unknown fixture"),
                };
                eprint!("302\nhttps\n{host}\n{next}");
                println!("not an index");
                return;
            }
            if case == "hop-via" {
                eprint!("307\nhttps\n{host}\nhttps://lookalike.invalid/fake?sig=test-secret");
                return;
            }
            println!(
                "{}",
                if matches!(case.as_str(), "changed" | "failure") {
                    "changed"
                } else {
                    "test"
                }
            );
            eprint!(
                "200\nhttps\n{}\n",
                if case == "redirect" { "invalid.example" } else { host }
            );
        }
        ("pwsh" | "sh" | "bash" | "zsh", _) if case == "studio-lock" => {
            assert_eq!(args.last().unwrap(), "hook-probe");
        }
        ("pwsh" | "sh" | "bash" | "zsh", _) if case == "secret" => {
            assert_eq!(env::var("FIXTURE_TOKEN").unwrap(), "hidden-value");
            assert!(args.last().unwrap().contains("hidden-arg"));
            println!("保留输出");
        }
        _ => process::exit(90),
    }
}
