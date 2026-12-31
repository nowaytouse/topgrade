//! Real CLI, private homes and local stand-ins. No tool outside the fixture PATH should run.
#![cfg(any(windows, target_os = "linux"))]
use std::{env, fs, path::Path, process::Command};

fn stand_in() -> tempfile::TempDir {
    // Build the fixture outside the restricted child PATH. Keep the executable
    // in this test's temporary directory, including on Windows where the
    // program must be an actual .exe rather than a shell shim.
    let dir = tempfile::tempdir().unwrap();
    #[expect(clippy::disallowed_methods, reason = "compile the local offline fixture")]
    let status = Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
        .args(["--edition=2024", "tests/fixtures/maintenance_tool.rs", "-o"])
        .arg(dir.path().join("tool.exe"))
        .status()
        .unwrap();
    assert!(status.success());
    dir
}

fn run(tool: &Path, case: &str, config: &str, flags: &[&str]) -> (bool, String, String) {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().join("合成 profile");
    fs::create_dir_all(home.join("cache")).unwrap();
    fs::write(home.join("cache/bitnami-index.yaml"), b"test\n").unwrap();
    fs::write(home.join("config.yaml"), b"original").unwrap();
    if case.starts_with("tldr") {
        if case.starts_with("tldr-zip-") {
            use std::io::Write;
            use zip::{ZipWriter, write::SimpleFileOptions};
            let mut zip = ZipWriter::new(fs::File::create(home.join("fixture.zip")).unwrap());
            let opts = SimpleFileOptions::default();
            for name in ["pages/common/tar.md", "pages.zh/common/tar.md"] {
                zip.start_file(format!("tldr-main/{name}"), opts).unwrap();
                zip.write_all(b"tar").unwrap();
            }
            if case == "tldr-zip-link" {
                zip.add_symlink("tldr-main/LICENSE.md", "pages/common/tar.md", opts)
                    .unwrap();
            } else {
                zip.start_file("tldr-main/LICENSE.md", opts).unwrap();
                zip.write_all(b"fixture-license").unwrap();
            }
            if case == "tldr-zip-alias" {
                zip.start_file("tldr-main/pages.en/common/TAR.md", opts).unwrap();
                zip.write_all(b"shadow").unwrap();
            }
            zip.finish().unwrap();
        }
        fs::create_dir_all(home.join("tealdeer/tldr-pages")).unwrap();
        fs::write(home.join("tealdeer/tldr-pages/previous"), b"intact").unwrap();
        fs::write(
            home.join("tealdeer/config.toml"),
            "[updates]\ndownload_languages=['en','zh']\n",
        )
        .unwrap();
    }
    for name in ["helm", "curl", "pwsh", "bash", "sh", "zsh", "tldr"] {
        fs::copy(
            tool.join("tool.exe"),
            home.join(format!("{name}{}", env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    }
    if case.starts_with("audit-")
        || case.starts_with("version-")
        || case.starts_with("sqlite-")
        || case.starts_with("skill-")
        || case.starts_with("nu-")
        || case.starts_with("py-preview-")
        || case.starts_with("rake-")
    {
        #[cfg(windows)]
        let settings = home.join("Topgrade/windows-maintenance.toml");
        #[cfg(target_os = "linux")]
        let settings = home.join("topgrade/maintenance.toml");
        fs::create_dir_all(settings.parent().unwrap()).unwrap();
        fs::write(
            &settings,
            format!(
                "report_dir='{}'\ncheck_only={}\n",
                home.join("reports").display(),
                case.ends_with("-check")
            ),
        )
        .unwrap();
        let tools: &[&str] = if case.starts_with("rake-") {
            use std::io::Write;
            fs::create_dir_all(home.join("reports")).unwrap();
            fs::write(home.join("reports/Rake-latest.json"), b"legacy").unwrap();
            let receipt = home.join("reports/rake_profile-latest.json");
            match case {
                "rake-replace" | "rake-delete" | "rake-drift-fail" => fs::write(receipt, b"original").unwrap(),
                "rake-blocked" => fs::create_dir(receipt).unwrap(),
                _ => {}
            }
            let path = home.join("Ruby 发行清单.json");
            let mut input = serde_json::json!({"name":"rake","platform":"ruby","yanked":false,"version":"13.4.2","sha":"a".repeat(64),"gem_uri":"https://rubygems.org/gems/rake-13.4.2.gem"});
            if case == "rake-host" {
                input["gem_uri"] = serde_json::json!("https://example.invalid/rake-13.4.2.gem");
            }
            let mut bytes = input.to_string();
            if case == "rake-duplicate" {
                bytes = bytes.replace("\"name\":", "\"name\":\"other\",\"name\":");
            }
            fs::write(&path, bytes).unwrap();
            writeln!(
                fs::OpenOptions::new().append(true).open(&settings).unwrap(),
                "rake_release='{}'",
                path.display()
            )
            .unwrap();
            &["ruby"]
        } else if case.starts_with("py-preview-") {
            &["uv"]
        } else if case.starts_with("nu-") {
            let dir = home.join("Nu 配置");
            fs::create_dir_all(&dir).unwrap();
            if case != "nu-new" {
                fs::write(
                    dir.join("plugin.msgpackz"),
                    if case == "nu-fresh-check" {
                        b"ready".as_slice()
                    } else {
                        b"old".as_slice()
                    },
                )
                .unwrap();
            }
            &[
                "nu",
                "nu_plugin_polars",
                "nu_plugin_formats",
                "nu_plugin_query",
                "nu_plugin_gstat",
                "nu_plugin_inc",
            ]
        } else if case.starts_with("sqlite-") {
            if case != "sqlite-unpinned" {
                let pin = match case {
                    "sqlite-bad-pin" => "bad".to_owned(),
                    "sqlite-mismatch" => "b".repeat(64),
                    _ => "a".repeat(64),
                };
                let mut settings = fs::OpenOptions::new().append(true).open(&settings).unwrap();
                std::io::Write::write_all(&mut settings, format!("sqlite_source='{pin}'\n").as_bytes()).unwrap();
            }
            &["sqlite3"]
        } else if case.starts_with("audit-") {
            for (path, name) in [
                ("npm", "npm"),
                ("npm/node_modules/ip-address", "ip-address"),
                ("npm/node_modules/undici", "undici"),
            ] {
                let dir = home.join("global").join(path);
                fs::create_dir_all(&dir).unwrap();
                let version = if name == "undici" && case == "audit-invalid" {
                    "invalid"
                } else {
                    "1.2.3"
                };
                fs::write(
                    dir.join("package.json"),
                    serde_json::json!({"name":name,"version":version}).to_string(),
                )
                .unwrap();
            }
            &["npm"]
        } else if case.starts_with("version-") {
            &["rustc", "cargo-cyclonedx"]
        } else {
            fs::create_dir_all(home.join("state/skills")).unwrap();
            fs::create_dir_all(home.join(".agents/skills/example")).unwrap();
            fs::write(home.join(".agents/skills/example/SKILL.md"), "fixture").unwrap();
            let bytes = if case == "skill-duplicate" {
                r#"{"version":3,"skills":{},"skills":{}}"#
            } else {
                r#"{"version":3,"extra":"keep","skills":{"example":{"source":"original","updatedAt":"old","skillFolderHash":"abc"}}}"#
            };
            fs::write(home.join("state/skills/.skill-lock.json"), bytes).unwrap();
            if matches!(
                case,
                "skill-untracked-check" | "skill-local-check" | "skill-project-check"
            ) {
                fs::create_dir_all(home.join(".agents/skills/extra")).unwrap();
                fs::write(home.join(".agents/skills/extra/SKILL.md"), "fixture").unwrap();
            }
            if case == "skill-runner" {
                &["npx", "gh"]
            } else {
                &["skills", "gh"]
            }
        };
        for name in tools {
            fs::copy(
                tool.join("tool.exe"),
                home.join(format!("{name}{}", env::consts::EXE_SUFFIX)),
            )
            .unwrap();
        }
    }
    if let Some((name @ ("mise" | "typst" | "claude" | "vscode" | "cursor"), _)) = case.split_once('-') {
        let name = if name == "vscode" { "code" } else { name };
        fs::copy(
            tool.join("tool.exe"),
            home.join(format!("{name}{}", env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    }
    if case.starts_with("uv-") {
        fs::copy(
            tool.join("tool.exe"),
            home.join(format!("uv{}", env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    }
    if case.starts_with("ollama-") {
        fs::copy(
            tool.join("tool.exe"),
            home.join(format!("ollama{}", env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    }
    if case.starts_with("git-") {
        fs::copy(
            tool.join("tool.exe"),
            home.join(format!("git{}", env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    }
    if case.starts_with("github-") {
        fs::copy(
            tool.join("tool.exe"),
            home.join(format!("gh{}", env::consts::EXE_SUFFIX)),
        )
        .unwrap();
    }
    let cfg = home.join("topgrade.toml");
    fs::write(&cfg, format!("[misc]\nauto_retry = 3\n{config}")).unwrap();
    #[expect(clippy::disallowed_methods, reason = "exercise the CLI in an isolated home")]
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_topgrade"));
    cmd.current_dir(&home).env_clear();
    for key in ["SYSTEMROOT", "WINDIR", "SystemDrive", "PATHEXT", "COMSPEC"] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "PATH",
        "HOME",
        "USERPROFILE",
        "APPDATA",
        "LOCALAPPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
        "XDG_CONFIG_HOME",
        "XDG_STATE_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
    ] {
        cmd.env(key, &home);
    }
    // Keep XDG state separate from PATH: on Unix the executable itself
    // is named skills, without a Windows suffix.
    if case.starts_with("skill-") {
        cmd.env("XDG_STATE_HOME", home.join("state"));
    }
    cmd.env("TOPGRADE_NO_SELF_UPGRADE", "1")
        .env("TOPGRADE_SKIP_BRKC_NOTIFY", "true")
        .env("FIXTURE_CASE", case)
        .args([
            "-y",
            "--allow-root",
            "--no-ask-retry",
            "--notify-end",
            "never",
            "--config",
        ])
        .arg(&cfg)
        .args(flags);
    if case.starts_with("py-preview-") {
        for key in [
            "UV_PYTHON_DOWNLOADS_JSON_URL",
            "UV_PYTHON_INSTALL_MIRROR",
            "UV_INSECURE_HOST",
            "UV_CONFIG_FILE",
        ] {
            cmd.env(key, "fixture.invalid");
        }
    }
    if case.starts_with("rake-") {
        for key in ["RUBYOPT", "RUBYLIB", "RUBYGEMS_GEMDEPS", "BUNDLE_GEMFILE"] {
            cmd.env(key, "fixture.invalid");
        }
    }
    if case == "cursor-out" {
        let root = home.join("isolated extensions");
        fs::create_dir_all(root.join("old")).unwrap();
        fs::write(root.join(".obsolete"), r#"{"old":true}"#).unwrap();
        cmd.env("VSCODE_EXTENSIONS", root);
    }
    if case == "ollama-remote" {
        // The stand-in never contacts this endpoint.
        cmd.env("OLLAMA_HOST", "https://fixture.example.invalid");
    }
    if case == "studio-lock" {
        #[cfg(windows)]
        let state = home.join("Topgrade");
        #[cfg(target_os = "linux")]
        let state = studio_core::locking::linux_state(&home, &fs::metadata("/").unwrap());
        let held = studio_core::locking::maintenance(&state).unwrap();
        cmd.env("TOPGRADE_PREFIX", "Toolbx forged");
        #[expect(clippy::disallowed_methods, reason = "check the real child fails before any hook")]
        let denied = cmd.output().unwrap();
        assert!(!denied.status.success());
        let display = format!(
            "{}{}",
            String::from_utf8_lossy(&denied.stdout),
            String::from_utf8_lossy(&denied.stderr)
        );
        assert!(display.contains("maintenance operation is running"), "{display}");
        assert!(!home.join("calls").exists());
        held.unlock().unwrap();
    }
    #[expect(
        clippy::disallowed_methods,
        reason = "retain both diagnostic streams and exit status"
    )]
    let result = cmd.output().unwrap();
    if case == "cursor-out" {
        assert!(home.join("isolated extensions/old").is_dir());
    }
    let log = format!(
        "{}{}",
        String::from_utf8_lossy(&result.stdout),
        String::from_utf8_lossy(&result.stderr)
    );
    #[cfg(windows)]
    if case == "local-reports" {
        let reports = home.join("Topgrade/reports");
        assert!(!home.join("Desktop").exists(), "{log}");
        assert!(!home.join("Topgrade/rollback").exists(), "{log}");
        if flags.contains(&"--dry-run") {
            assert!(!reports.exists(), "{log}");
        } else {
            for (name, field, failure) in [
                ("DotnetDaily", "Success", serde_json::json!(false)),
                ("PythonLauncher", "status", serde_json::json!("Error")),
                ("cli_versions", "success", serde_json::json!(false)),
            ] {
                let path = reports.join(format!("{name}-latest.json"));
                let data = fs::read(&path).unwrap_or_else(|e| panic!("{}: {e} {log}", path.display()));
                assert_eq!(
                    serde_json::from_slice::<serde_json::Value>(&data).unwrap()[field],
                    failure,
                    "{log}"
                );
            }
        }
    }
    if case.starts_with("tldr") {
        let live = home.join("tealdeer/tldr-pages");
        if matches!(case, "tldr-good" | "tldr-zip-good") {
            for lang in ["en", "zh"] {
                assert_eq!(
                    fs::read(live.join(format!("pages.{lang}/common/tar.md"))).unwrap(),
                    b"tar"
                );
            }
            if case == "tldr-zip-good" {
                assert_eq!(fs::read(live.join("pages.zh/LICENSE.md")).unwrap(), b"fixture-license");
            }
            assert!(!live.join("previous").exists());
        } else {
            assert_eq!(fs::read(live.join("previous")).unwrap(), b"intact");
        }
    }
    if case.starts_with("py-preview-") {
        let path = home.join("reports/python_preview-latest.json");
        if flags.contains(&"--dry-run") {
            assert!(!path.exists());
        } else {
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap_or_else(|_| panic!("{log}"))).unwrap();
            assert_eq!(saved["success"], result.status.success(), "{log}");
            assert_eq!(saved["check_only"], true);
            assert!(!saved.to_string().contains("private-python") && !log.contains("private-python"));
            if result.status.success() {
                assert_eq!(saved["result"]["selected_version"], "3.16.0a2");
                assert_eq!(saved["result"]["status"], "CatalogOnly");
            }
        }
    }
    if case.starts_with("nu-") {
        let path = home.join("Nu 配置/plugin.msgpackz");
        let expected: &[u8] = match case {
            "nu-refresh" | "nu-new" | "nu-fresh-check" => b"ready",
            "nu-drift" => b"external",
            _ => b"old",
        };
        assert_eq!(fs::read(path).unwrap(), expected, "{case} {log}");
        let report = home.join("reports/nushell_plugins-latest.json");
        if flags.contains(&"--dry-run") {
            assert!(!report.exists());
        } else {
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(report).unwrap_or_else(|_| panic!("{log}"))).unwrap();
            assert_eq!(saved["success"], result.status.success(), "{log}");
            assert!(!saved.to_string().contains("private-nu"));
            if result.status.success() {
                assert_eq!(saved["result"]["version"], "0.118.0-nightly.1");
                assert_eq!(saved["result"]["changed"], case != "nu-fresh-check");
            }
        }
        #[cfg(windows)]
        let state = home.join("Topgrade");
        #[cfg(target_os = "linux")]
        let state = studio_core::locking::linux_state(&home, &fs::metadata("/").unwrap());
        let backups = state.join("nushell-backups");
        if case == "nu-refresh" {
            let digest = studio_core::input::sha256(&b"old"[..], 3).unwrap();
            assert_eq!(fs::read(backups.join(format!("{digest}.msgpackz"))).unwrap(), b"old");
        }
        if case == "nu-new" || case.ends_with("-check") || flags.contains(&"--dry-run") {
            assert!(!backups.exists());
        }
    }
    if case.starts_with("audit-")
        || case.starts_with("version-")
        || case.starts_with("sqlite-")
        || case.starts_with("rake-")
    {
        let id = if case.starts_with("rake-") {
            assert_eq!(fs::read(home.join("reports/Rake-latest.json")).unwrap(), b"legacy");
            "rake_profile"
        } else if case.starts_with("sqlite-") {
            "sqlite_verify"
        } else if case.starts_with("audit-") {
            "npm_bundled_security"
        } else {
            "cli_versions"
        };
        let path = home.join("reports").join(format!("{id}-latest.json"));
        if matches!(case, "rake-create" | "rake-replace" | "rake-drift-fail") {
            assert_eq!(
                fs::read(path).unwrap_or_else(|e| panic!("{case} {e} {log}")),
                b"external"
            );
        } else if case == "rake-blocked" {
            assert!(path.is_dir());
        } else if case == "rake-delete" || flags.contains(&"--dry-run") {
            assert!(!path.exists());
        } else {
            let saved: serde_json::Value =
                serde_json::from_slice(&fs::read(path).unwrap_or_else(|_| panic!("{log}"))).unwrap();
            assert_eq!(saved["success"], result.status.success(), "{log}");
            if case.starts_with("rake-") {
                assert_eq!(saved["check_only"], true);
                assert!(!saved.to_string().contains("private-ruby") && !log.contains("private-ruby"));
                if result.status.success() {
                    assert_eq!(saved["result"]["status"], "ReviewOnly");
                    assert_eq!(saved["result"]["current"], "13.4.1");
                    assert_eq!(saved["result"]["latest"], "13.4.2");
                }
            }
            if case.starts_with("sqlite-") {
                assert!(!saved.to_string().contains("private-sqlite"));
                if result.status.success() {
                    assert_eq!(
                        saved["result"]["source_id"],
                        format!("2026-12-07 14:18:39 {}", "a".repeat(64))
                    );
                    assert_eq!(saved["result"]["pinned"], case != "sqlite-unpinned");
                }
            }
            if case == "version-secret" {
                assert!(!saved.to_string().contains("private-version") && !log.contains("private-version"));
            }
            if case == "version-ok" {
                assert_eq!(saved["result"]["tools"]["rustc"], "rustc 1.2.3 合成");
                assert_eq!(saved["result"]["tools"]["cargo-cyclonedx"], "cyclonedx 4.5.6");
            }
        }
    }
    if case.starts_with("skill-") {
        let lock = concat!(
            r#"{"version":3,"extra":"keep","skills":{"example":{"source":"original","#,
            r#""updatedAt":"old","skillFolderHash":"abc"}}}"#
        );
        let has_evidence = walkdir::WalkDir::new(&home)
            .into_iter()
            .map(Result::unwrap)
            .any(|entry| {
                entry.file_type().is_file()
                    && entry.path().parent().unwrap().ends_with("skill-locks")
                    && fs::read_to_string(entry.path()).unwrap() == lock
            });
        let mutating = !case.ends_with("-check")
            && !matches!(case, "skill-duplicate" | "skill-dry")
            && (cfg!(windows) || !case.starts_with("skill-managed"));
        assert_eq!(has_evidence, mutating, "{log}");
        if case == "skill-log-check" {
            assert!(log.contains("private-fixture"));
            let report = fs::read_to_string(home.join("reports/skills_coverage-latest.json")).unwrap();
            assert!(!report.contains("private-fixture"));
        }
    }
    if case == "ollama-server" {
        let file = fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(home.join("server-owned"))
            .unwrap();
        file.try_lock()
            .expect("The owned server must have stopped before Topgrade returns");
    }
    let calls = fs::read_to_string(home.join("calls")).unwrap_or_default();
    assert_eq!(fs::read(home.join("cache/bitnami-index.yaml")).unwrap(), b"test\n");
    (result.status.success(), log, calls)
}

#[test]
fn uv_rejects_aliases_and_does_not_retry_a_failed_trust_check() {
    let tool = stand_in();
    for (case, expected, count) in [
        ("uv-empty", true, 0),
        ("uv-blank", false, 0),
        ("uv-epoch", true, 1),
        ("uv-alias", false, 0),
        ("uv-binary", false, 0),
        ("uv-trust", false, 1),
        ("uv-hash", false, 1),
    ] {
        let (ok, log, calls) = run(tool.path(), case, "only=['uv']\n", &[]);
        assert_eq!(ok, expected, "{case} {log} {calls}");
        assert_eq!(calls.matches("uv self update").count(), 1, "{case} {calls}");
        assert_eq!(calls.matches("uv tool upgrade").count(), count, "{case} {calls}");
        assert_eq!(
            calls.matches("uv python upgrade").count(),
            usize::from(expected),
            "{case} {calls}"
        );
    }
}

#[test]
fn ollama_checks_the_whole_inventory_and_never_repeats_writes_for_diagnostics() {
    let tool = stand_in();
    for (case, expected, count) in [
        ("ollama-empty", true, 0),
        ("ollama-duplicate", true, 2),
        ("ollama-server", true, 2),
        ("ollama-missing", true, 2),
        ("ollama-failed", false, 1),
        ("ollama-invalid", false, 0),
        ("ollama-invalid-bytes", false, 0),
        ("ollama-partial", false, 0),
        ("ollama-pre", false, 0),
        ("ollama-added", false, 1),
        ("ollama-removed", false, 1),
        ("ollama-final", false, 2),
        ("ollama-dry", true, 0),
        ("ollama-offline", true, 0),
    ] {
        let dry = matches!(case, "ollama-dry" | "ollama-offline");
        let (ok, log, calls) = run(
            tool.path(),
            case,
            "only=['ollama']\n",
            if dry { &["--dry-run"] } else { &[] },
        );
        assert_eq!(ok, expected, "{case} {log} {calls}");
        assert_eq!(
            calls.matches("ollama serve").count(),
            usize::from(case == "ollama-server"),
            "{case} {log} {calls}"
        );
        let pulls: Vec<_> = calls
            .lines()
            .filter_map(|line| line.strip_prefix("ollama pull "))
            .collect();
        assert_eq!(pulls, &["alpha:1", "beta:2"][..count], "{case} {log} {calls}");
        if case == "ollama-failed" {
            assert!(log.contains("测试故障：连接中断"), "{log}");
        }
        if dry || matches!(case, "ollama-invalid" | "ollama-invalid-bytes" | "ollama-partial") {
            assert_eq!(calls.matches("ollama list").count(), 1);
        }
    }
}

#[cfg(windows)]
#[test]
fn windows_profile_owns_local_models_but_keeps_an_explicit_remote_step() {
    let tool = stand_in();
    for (case, probes) in [("ollama-local", 0), ("ollama-remote", 1)] {
        let (ok, log, calls) = run(
            tool.path(),
            case,
            "only=['windows_ollama_models','ollama']\n",
            &["--dry-run"],
        );
        assert!(ok, "{log} {calls}");
        assert_eq!(calls.matches("ollama list").count(), probes, "{log} {calls}");
        assert!(!calls.contains("ollama pull") && !calls.contains("ollama serve"));
    }
}

#[test]
fn public_helm_step_verifies_before_writing_and_never_replays_failed_batches() {
    let tool = stand_in();
    let run = |case: &str, cfg: &str, args: &[&str]| run(tool.path(), case, cfg, args);
    let cfg = "only=['helm']\n[helm]\nrepository_native=true\n";
    for (case, expected, updates) in [
        ("same", true, 0),
        ("changed", true, 1),
        ("failure", false, 1),
        ("redirect", false, 0),
        ("hop-official", true, 0),
        ("hop-loop", false, 0),
        ("hop-via", false, 0),
        ("hop-http", false, 0),
        ("hop-auth", false, 0),
        ("hop-other", false, 0),
        ("certificate", false, 0),
        ("drift", false, 0),
        ("duplicate", false, 0),
        ("names", false, 0),
    ] {
        let (ok, log, calls) = run(case, cfg, &[]);
        assert_eq!(ok, expected, "{case}: {calls} {log}");
        assert_eq!(calls.matches("helm repo list").count(), 1, "{case}: {calls} {log}");
        assert_eq!(
            calls.matches("helm repo update").count(),
            updates,
            "{case}: {calls} {log}"
        );
        if case.starts_with("hop-") || case == "certificate" {
            let probes = match case {
                "hop-loop" => 4,
                "hop-via" | "hop-official" => 2,
                _ => 1,
            };
            assert_eq!(calls.matches("curl ").count(), probes, "{case} {log} {calls}");
            assert!(
                !calls.contains("lookalike.invalid") && !log.contains("test-secret"),
                "{case} {log} {calls}"
            );
            assert_eq!(calls.contains("helm search repo"), expected);
        }
        if case == "same" || case == "hop-official" {
            assert!(
                log.contains("CURRENT") && calls.contains("helm search repo"),
                "{log} {calls}"
            );
        }
    }
    for (case, expected) in [("failure", false), ("mixed", false), ("exit", false), ("empty", true)] {
        let (ok, log, calls) = run(case, "only=['helm']\n", &[]);
        assert_eq!(ok, expected, "{case}: {log}");
        assert_eq!(calls.lines().collect::<Vec<_>>(), ["helm repo update"], "{case}: {log}");
    }
    let (ok, log, calls) = run("dry", cfg, &["--dry-run"]);
    assert!(ok && calls.is_empty(), "{log} {calls}");
}

#[test]
fn git_invalid_inspection_and_partial_updates_never_replay_the_batch() {
    let tool = stand_in();
    for (case, success, pulls) in [
        ("git-empty", true, 0),
        ("git-inspect", false, 0),
        ("git-partial", false, 1),
        ("git-readback", false, 1),
    ] {
        let (ok, log, calls) = run(
            tool.path(),
            case,
            "only=['git_repos']\n[git]\npull_predefined=false\nrepos=['.']\nmax_concurrency=1\n",
            &["--verbose"],
        );
        assert_eq!(ok, success, "{case}: {log} {calls}");
        assert_eq!(calls.matches("git remote -v").count(), 1, "{case}: {log} {calls}");
        assert_eq!(calls.matches("git pull ").count(), pulls, "{case}: {log} {calls}");
        assert!(!log.contains("private-login"), "{case}: {log}");
        if case == "git-readback" {
            assert!(log.contains("Could not verify HEAD"), "{log}");
        }
    }
}

#[test]
fn diagnostics_hide_config_and_env_values_without_changing_child_input() {
    let tool = stand_in();
    let (ok, log, calls) = run(
        tool.path(),
        "secret",
        "only=['custom_commands']\n[commands]\nfixture='probe --token hidden-arg'\n",
        &["--verbose", "--env", "FIXTURE_TOKEN=hidden-value"],
    );
    assert!(
        ok && calls.contains("hidden-arg") && log.contains("保留输出"),
        "{log} {calls}"
    );
    assert!(!log.contains("hidden-value") && !log.contains("hidden-arg"), "{log}");
}

#[test]
fn tldr_replaces_only_a_complete_cache_for_the_same_configuration() {
    let tool = stand_in();
    for (case, expected) in [
        ("tldr-good", true),
        ("tldr-zip-good", true),
        ("tldr-zip-link", false),
        ("tldr-zip-alias", false),
        ("tldr-incomplete", false),
        ("tldr-changed", false),
        ("tldr-other", true),
    ] {
        let (ok, log, calls) = run(tool.path(), case, "only=['tldr']\n", &[]);
        assert_eq!(ok, expected, "{case}: {calls} {log}");
        assert_eq!(calls.matches("tldr --show-paths").count(), 1, "{log} {calls}");
        assert_eq!(calls.matches("--update").count(), 1, "{log} {calls}");
        assert_eq!(calls.contains("--override-config"), case != "tldr-other");
        assert_eq!(
            calls.matches("curl ").count(),
            usize::from(case.starts_with("tldr-zip-")),
            "{log} {calls}"
        );
    }
    let (ok, log, calls) = run(tool.path(), "tldr-dry", "only=['tldr']\n", &["--dry-run"]);
    assert!(ok && calls.is_empty(), "{log} {calls}");
}

#[expect(
    clippy::disallowed_methods,
    reason = "only local Git and a synthetic profile, no network or real package tools"
)]
fn project_command(home: &Path, repo: &Path, program: &Path) -> Command {
    let git = which_crate::which("git").unwrap();
    let path = env::join_paths([home, git.parent().unwrap()]).unwrap();

    let mut cmd = Command::new(program);
    cmd.env_clear().current_dir(repo);
    for key in ["WINDIR", "SystemRoot", "COMSPEC", "PATHEXT", "SystemDrive"] {
        if let Some(value) = env::var_os(key) {
            cmd.env(key, value);
        }
    }
    for key in [
        "HOME",
        "USERPROFILE",
        "LOCALAPPDATA",
        "APPDATA",
        "TEMP",
        "TMP",
        "TMPDIR",
        "XDG_STATE_HOME",
        "XDG_CONFIG_HOME",
        "XDG_CACHE_HOME",
        "XDG_DATA_HOME",
    ] {
        cmd.env(key, home);
    }
    cmd.env("PATH", &path)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", home.join("empty"))
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("TOPGRADE_NO_SELF_UPGRADE", "1")
        .env("TOPGRADE_SKIP_BRKC_NOTIFY", "true");
    cmd
}

#[expect(
    clippy::disallowed_methods,
    reason = "only local Git and a synthetic profile, no network or real package tools"
)]
fn project_git(home: &Path, repo: &Path, args: &[&str]) -> String {
    let git = which_crate::which("git").unwrap();

    let out = project_command(home, repo, &git)
        .args([
            "-c",
            "user.name=fixture",
            "-c",
            "user.email=qa@example.invalid",
            "-c",
            "commit.gpgsign=false",
            "-c",
            "core.autocrlf=false",
        ])
        .args(args)
        .output()
        .unwrap();
    assert!(out.status.success(), "{out:?}");
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

#[expect(
    clippy::disallowed_methods,
    reason = "negative CLI tests must inspect nonzero status and both streams"
)]
fn project_result(command: &mut Command, cfg: &Path) -> std::process::Output {
    command
        .args([
            "-y",
            "--allow-root",
            "--notify-end",
            "never",
            "--no-ask-retry",
            "--config",
        ])
        .arg(cfg)
        .output()
        .unwrap()
}

fn project_settings(home: &Path) -> (std::path::PathBuf, std::path::PathBuf) {
    #[cfg(windows)]
    let (state, config) = (home.join("Topgrade"), home.join("Topgrade/windows-maintenance.toml"));
    #[cfg(target_os = "linux")]
    let (state, config) = {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::metadata("/").unwrap();
        (
            home.join("topgrade").join(format!("{}-{}", meta.dev(), meta.ino())),
            home.join("topgrade/maintenance.toml"),
        )
    };
    fs::create_dir_all(config.parent().unwrap()).unwrap();
    (state, config)
}

#[test]
fn ai_preview_never_resolves_or_repairs_an_untrusted_environment() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let root = home.join("独立 venv");
    let reports = home.join("reports");
    let report = reports.join("ai_preview-latest.json");
    let backup = root.join("previous.txt");
    let cfg = home.join("topgrade.toml");
    let (_, settings) = project_settings(&home);
    fs::create_dir(&root).unwrap();
    fs::write(&backup, b"unrelated").unwrap();
    fs::write(root.join("pyvenv.cfg"), "include-system-site-packages = true\n").unwrap();
    fs::write(
        &cfg,
        "[misc]\nonly=['custom_commands']\nauto_retry=3\n[commands]\nai='@studio:ai_preview'\n",
    )
    .unwrap();
    let invoke = |dry: bool| {
        let mut command = project_command(&home, &home, Path::new(env!("CARGO_BIN_EXE_topgrade")));
        command.env("PATH", &home);
        if dry {
            command.arg("--dry-run");
        }
        project_result(&mut command, &cfg)
    };
    assert!(invoke(true).status.success());
    assert!(!report.exists());
    for (index, reason) in [
        ("https://user:secret@example.invalid/simple", "Network URLs"),
        ("https://example.invalid/simple", "exclude system packages"),
    ] {
        fs::write(
            &settings,
            format!(
                "ai='{}'\nai_index='{index}'\nreport_dir='{}'\n",
                root.display(),
                reports.display()
            ),
        )
        .unwrap();
        let result = invoke(false);
        assert!(!result.status.success());
        let data = fs::read_to_string(&report).unwrap();
        let value: serde_json::Value = serde_json::from_str(&data).unwrap();
        assert_eq!(value["success"], false);
        assert!(value["error"].as_str().unwrap().contains(reason), "{data}");
        assert!(!data.contains("secret"));
        assert_eq!(fs::read(&backup).unwrap(), b"unrelated");
    }
}

#[test]
fn project_index_and_review_verify_the_same_checkout_without_editing_it() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let repo = home.join("demo");
    let reports = home.join("reports");
    let tool = stand_in();
    fs::copy(
        tool.path().join("tool.exe"),
        home.join(format!("cargo{}", env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    fs::create_dir(&repo).unwrap();
    let command = |program: &Path| project_command(&home, &repo, program);
    let local = |args: &[&str]| project_git(&home, &repo, args);
    local(&["init", "--quiet", "--template="]);
    for (name, bytes) in [
        ("Cargo.toml", "[workspace]\n"),
        ("Cargo.lock", "old\n"),
        ("src/main.rs", "fn main() {}\n"),
        ("target/Cargo.toml", "ignored"),
        ("cache/CACHEDIR.TAG", "Signature: 8a477f597d28d172789f06886806bc55\n"),
        ("cache/Cargo.lock", "ignored"),
        ("private/Cargo.lock", "ignored"),
    ] {
        let file = repo.join(name);
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, bytes).unwrap();
    }
    local(&["add", "--all"]);
    local(&["commit", "--quiet", "-m", "fixture"]);
    let sha = local(&["rev-parse", "HEAD"]);
    let other = home.join("unrelated");
    local(&["init", "--quiet", "--template=", "../unrelated"]);
    let (state, config) = project_settings(&home);
    let invoke = |case: &str, id: &str, check: bool| {
        let images = if case == "images-tags-nopermission" {
            "review_newer_image_tags=true\n"
        } else if case.starts_with("images-tags-") {
            "review_official_images=true\nreview_newer_image_tags=true\n"
        } else if case.starts_with("images-") && case != "images-default" {
            "review_official_images=true\n"
        } else {
            ""
        };
        fs::write(home.join("image-case"), case).unwrap();
        fs::write(
            &config,
            format!(
                "projects=['{}']\nreport_dir='{}'\ncheck_only={check}\n{images}",
                repo.display(),
                reports.display()
            ),
        )
        .unwrap();
        let cfg = home.join("topgrade.toml");
        fs::write(
            &cfg,
            format!("[misc]\nonly=['custom_commands']\nauto_retry=3\n[commands]\nreview='@studio:{id}'\n"),
        )
        .unwrap();
        let result = project_result(
            command(Path::new(env!("CARGO_BIN_EXE_topgrade")))
                .env("GIT_DIR", other.join(".git"))
                .env("GIT_WORK_TREE", &other)
                .env("GIT_INDEX_FILE", other.join(".git/index"))
                .env("GIT_COMMON_DIR", other.join(".git"))
                .env("GIT_SSL_NO_VERIFY", "1")
                .env("GIT_CONFIG_COUNT", "1")
                .env("GIT_CONFIG_KEY_0", "http.extraHeader")
                .env("GIT_CONFIG_VALUE_0", "synthetic-only")
                .env("GIT_CONFIG_VALUE_42", "unused")
                .env("HTTPS_PROXY", "http://proxy.example.invalid:8080")
                .env("NO_PROXY", "localhost,127.0.0.1")
                .env("HTTP_PROXY", "http://127.0.0.1:28999")
                .env("DOCKER_AUTH_CONFIG", "private-registry")
                .env("REGISTRY_AUTH_FILE", other.join("private"))
                .env("FIXTURE_CASE", case),
            &cfg,
        );
        let record = fs::read(reports.join(format!("{id}-latest.json"))).unwrap_or_else(|_| panic!("{result:?}"));
        let saved: serde_json::Value = serde_json::from_slice(&record).unwrap();
        assert_eq!(saved["check_only"], check);
        assert_eq!(saved["success"], result.status.success(), "{result:?} {saved:?}");
        (
            result.status.success(),
            String::from_utf8_lossy(&result.stdout).into_owned() + &String::from_utf8_lossy(&result.stderr),
        )
    };
    let (ok, log) = invoke("preview", "project_plan", true);
    assert!(ok, "{log}");
    let plan: serde_json::Value =
        serde_json::from_slice(&fs::read(reports.join("project_plan-latest.json")).unwrap()).unwrap();
    let project = &plan["result"]["projects"][0];
    assert_eq!(project["head"], sha);
    assert_eq!(
        project["surfaces"],
        serde_json::json!([{"name":"Cargo","root":".","level":"compatible","action":{"commands":1}}])
    );
    assert!(!home.join("calls").exists());
    let (ok, log) = invoke("index", "project_indexes", false);
    assert!(ok, "{log}");
    let index = state.join("project-indexes/demo/latest.json");
    let data: serde_json::Value = serde_json::from_slice(&fs::read(&index).unwrap()).unwrap();
    assert_eq!(data["head"], sha);
    assert_eq!(data["files"].as_array().unwrap().len(), 3, "{data:?}");
    assert!(invoke("index-read", "project_indexes", true).0);
    fs::write(&index, b"{}").unwrap();
    assert!(!invoke("index-stale", "project_indexes", true).0);
    assert_eq!(fs::read(&index).unwrap(), b"{}");
    let patch = state.join("reviews/demo").join(&sha).join("review.patch");
    let (ok, log) = invoke("review-check", "rolling_projects", true);
    assert!(ok && !patch.exists(), "{log}");
    for (case, expected, attempts) in [
        ("review-retry", true, 2),
        ("review-changed", false, 1),
        ("review-auth", false, 1),
    ] {
        let count = || fs::read_to_string(home.join("calls")).unwrap().lines().count();
        let before = count();
        let (ok, log) = invoke(case, "project_review", true);
        assert_eq!(ok, expected, "{log}");
        assert!(!log.contains("private-fixture"));
        assert!(
            !fs::read_to_string(reports.join("project_review-latest.json"))
                .unwrap()
                .contains("private-fixture")
        );
        assert_eq!(count() - before, attempts);
        assert!(!patch.exists());
    }
    let (ok, log) = invoke("review-first", "project_review", false);
    assert!(!ok && log.contains("awaiting review"), "{log}");
    let before = fs::read_to_string(&patch).unwrap();
    assert!(before.contains("+review-first"));
    assert!(!invoke("review-second", "project_review", false).0);
    assert_eq!(fs::read_to_string(&patch).unwrap(), before);
    assert_eq!(fs::read(repo.join("Cargo.lock")).unwrap(), b"old\n");
    assert_eq!(local(&["rev-parse", "HEAD"]), sha);
    assert!(local(&["status", "--porcelain"]).is_empty());
    assert_eq!(fs::read_to_string(home.join("calls")).unwrap().lines().count(), 7);
    assert!(!other.join(".git/index").exists());
    assert!(!invoke("review-unrelated", "project_review", false).0);
    assert_eq!(fs::read_to_string(&patch).unwrap(), before);

    fs::copy(
        tool.path().join("tool.exe"),
        home.join(format!("crane{}", env::consts::EXE_SUFFIX)),
    )
    .unwrap();
    let dockerfile = repo.join("Dockerfile");
    let original = "FROM --platform=linux/amd64 rust:1.90 AS base\nFROM base\nFROM docker.io/library/rust:1.90\n";
    let count = || {
        fs::read_to_string(home.join("calls"))
            .unwrap()
            .lines()
            .filter(|line| line.starts_with("crane "))
            .count()
    };
    fs::write(&dockerfile, format!("{original}FROM registry.invalid/private:1\n")).unwrap();
    fs::write(
        repo.join("build.zig.zon"),
        r#".{
        .dependencies = .{
            .first = .{
                .url = "https://github.com/example/zig-tool/archive/test.tar.gz",
            },
            .other = .{
                .url = "https://private.invalid/example",
            },
        },
    }"#,
    )
    .unwrap();
    local(&["add", "Dockerfile", "build.zig.zon"]);
    local(&["commit", "-q", "-m", "mixed"]);
    let (ok, log) = invoke("images-plan", "project_plan", true);
    assert!(ok, "{log}");
    let preview = fs::read_to_string(reports.join("project_plan-latest.json")).unwrap();
    assert!(!preview.contains("private.invalid") && !preview.contains("registry.invalid"));
    let result: serde_json::Value = serde_json::from_str(&preview).unwrap();
    let actions = result["result"]["projects"][0]["surfaces"].as_array().unwrap();
    assert!(
        actions
            .iter()
            .any(|s| s["action"]["github_candidates"] == 1 && s["action"]["unsupported_urls"] == 1)
    );
    assert!(
        actions
            .iter()
            .any(|s| s["action"]["official_tags"] == 1 && s["action"]["unresolved_or_external"] == 1)
    );
    assert!(invoke("images-default", "project_review", false).0);
    assert!(!invoke("images-private", "project_review", false).0);
    assert_eq!(count(), 0);
    fs::write(&dockerfile, original).unwrap();
    local(&["add", "Dockerfile"]);
    local(&["commit", "-q", "-m", "official"]);
    let changes = state
        .join("reviews/demo")
        .join(local(&["rev-parse", "HEAD"]))
        .join("review.patch");
    for (case, check, n) in [
        ("images-tags-nopermission", false, 0),
        ("images-tags-ambiguous", false, 1),
        ("images-tags-check", true, 3),
        ("images-denied", false, 1),
        ("images-unpublished", false, 2),
        ("images-mismatch", false, 2),
        ("images-check", true, 2),
        ("images-retry", false, 3),
    ] {
        let before = count();
        let (ok, log) = invoke(case, "project_review", check);
        assert!(!ok && !log.contains("private-registry"), "{case}: {log}");
        assert_eq!(count() - before, n, "{case}: {log}");
        if case == "images-tags-check" {
            assert!(log.contains("awaiting review"), "{log}");
        }
        assert_eq!(changes.exists(), case == "images-retry", "{case}: {log}");
    }
    let proposal = fs::read_to_string(changes).unwrap();
    assert_eq!(
        proposal
            .matches("rust:1.90@sha256:9dafe9736ba8ab8fb20f05f3055721adfc56b9b8a011265f5a9b237608156f58")
            .count(),
        2
    );
    assert_eq!(fs::read_to_string(dockerfile).unwrap(), original);
    assert_eq!(fs::read_to_string(patch).unwrap(), before);
    assert!(local(&["status", "--porcelain"]).is_empty());
}

#[test]
fn gradle_review_uses_only_the_report_for_the_selected_commit_and_never_runs_the_wrapper() {
    let temp = tempfile::tempdir().unwrap();
    let home = temp.path().canonicalize().unwrap();
    let repo = home.join("demo");
    let reports = home.join("reports");
    let wrapper = repo.join("gradle/wrapper/gradle-wrapper.properties");
    fs::create_dir_all(wrapper.parent().unwrap()).unwrap();
    fs::write(
        &wrapper,
        "distributionUrl=https\\://services.gradle.org/distributions/gradle-9.4-bin.zip\n",
    )
    .unwrap();
    fs::write(repo.join("gradlew"), "#!/bin/sh\necho executed > invoked\nexit 21\n").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(repo.join("gradlew"), fs::Permissions::from_mode(0o700)).unwrap();
    }
    fs::write(repo.join("gradlew.bat"), "@echo executed > invoked\r\nexit /b 21\r\n").unwrap();
    fs::write(repo.join("settings.gradle.kts"), "rootProject.name = \"demo\"\n").unwrap();
    fs::write(repo.join("build.gradle.kts"), "implementation(\"example:core:1.1\")\n").unwrap();
    let local = |args: &[&str]| project_git(&home, &repo, args);
    local(&["init", "-q", "--template="]);
    local(&["add", "--all"]);
    local(&["commit", "-qm", "fixture"]);
    let sha = local(&["rev-parse", "HEAD"]);
    let (state, config) = project_settings(&home);
    let patch = state.join("reviews/demo").join(&sha).join("review.patch");
    let report = home.join("report.json");
    let nightly = home.join("nightly.json");
    let version = "9.10.0-20261104002831+0000";
    let url = format!("https://services.gradle.org/distributions-snapshots/gradle-{version}-bin.zip");
    let release = serde_json::json!({"version":version,"downloadUrl":url,"checksum":"b".repeat(64)});
    let valid = serde_json::json!({
        "outdated":{"count":1,"dependencies":[{"group":"example","name":"core","version":"1.1","available":{"release":"1.2","preRelease":"2.0-rc1"}}]},
        "unresolved":{"count":0,"dependencies":[]},"skipped":{"count":0,"configurations":[]},"gradle":{"enabled":false}
    });
    let invoke = |id: &str, head: &str, check: bool| {
        fs::write(&config,format!("projects=['{}']\nreport_dir='{}'\ncheck_only={check}\n[gradle_reviews.demo]\nhead='{head}'\nreport='{}'\nnightly='{}'\n",
            repo.display(),reports.display(),report.display(),nightly.display())).unwrap();
        let cfg = home.join("topgrade.toml");
        fs::write(
            &cfg,
            format!("[misc]\nonly=['custom_commands']\n[commands]\nprobe='@studio:{id}'\n"),
        )
        .unwrap();
        let out = project_result(
            &mut project_command(&home, &repo, Path::new(env!("CARGO_BIN_EXE_topgrade"))),
            &cfg,
        );
        assert!(!repo.join("invoked").exists());
        assert!(local(&["status", "--porcelain"]).is_empty());
        let doc: serde_json::Value = serde_json::from_slice(
            &fs::read(reports.join(format!("{id}-latest.json"))).unwrap_or_else(|_| panic!("{out:?}")),
        )
        .unwrap();
        assert_eq!(doc["success"], out.status.success());
        (out.status.success(), doc)
    };
    let (ok, plan) = invoke("project_plan", &sha, true);
    assert!(ok, "{plan}");
    let action = &plan["result"]["projects"][0]["surfaces"][0]["action"];
    assert_eq!(action["wrapper"], "unpinned");
    assert_eq!(action["source_files"], 2);
    fs::write(&report, valid.to_string()).unwrap();
    fs::write(&nightly, release.to_string()).unwrap();
    assert!(!invoke("project_review", &"0".repeat(40), false).0);
    assert!(!patch.exists());
    let mut incomplete = valid.clone();
    incomplete["outdated"]["count"] = 2.into();
    fs::write(&report, incomplete.to_string()).unwrap();
    assert!(!invoke("project_review", &sha, false).0);
    assert!(!patch.exists());
    fs::write(&report, valid.to_string()).unwrap();
    fs::write(
        &nightly,
        release.to_string().replace("services.gradle.org", "example.org"),
    )
    .unwrap();
    assert!(!invoke("project_review", &sha, false).0);
    assert!(!patch.exists());
    fs::write(&nightly, release.to_string()).unwrap();
    assert!(!invoke("project_review", &sha, true).0);
    assert!(!patch.exists());
    let (ok, doc) = invoke("project_review", &sha, false);
    assert!(!ok && patch.is_file(), "{doc}");
    let proposal = fs::read_to_string(&patch).unwrap();
    assert!(proposal.contains("example:core:1.2") && !proposal.contains("2.0-rc1"));
    assert!(proposal.contains(version) && proposal.contains(&format!("distributionSha256Sum={}", "b".repeat(64))));
    assert!(!proposal.contains("gradlew"));
    assert_eq!(proposal.matches("diff --git ").count(), 2);
    assert!(fs::read_to_string(wrapper).unwrap().contains("gradle-9.4"));
    assert!(
        fs::read_to_string(repo.join("build.gradle.kts"))
            .unwrap()
            .contains("core:1.1")
    );
}

#[test]
fn local_rake_metadata_can_never_authorize_an_install() {
    let tools = stand_in();
    let config = "only=['custom_commands']\n[commands]\nrake_review='@studio:rake'\n";
    for case in ["rake-ok", "rake-host", "rake-newer", "rake-untrusted", "rake-duplicate"] {
        let (ok, log, calls) = run(tools.path(), case, config, &[]);
        assert_eq!(ok, case == "rake-ok", "{case} {log} {calls}");
        assert_eq!(calls.matches("ruby ").count(), 1, "{case} {calls}");
        assert!(!calls.contains("GemRunner"), "{case} {calls}");
    }
    for case in [
        "rake-create",
        "rake-replace",
        "rake-delete",
        "rake-drift-fail",
        "rake-blocked",
    ] {
        let (ok, log, calls) = run(tools.path(), case, config, &[]);
        assert!(!ok, "{case} {log}");
        assert_eq!(
            calls.matches("ruby ").count(),
            usize::from(case != "rake-blocked"),
            "{case} {log}"
        );
    }
    let (ok, log, calls) = run(tools.path(), "rake-dry", config, &["--dry-run"]);
    assert!(ok && calls.is_empty(), "{log}");
}

#[test]
fn python_preview_only_reviews_the_offline_catalog() {
    let tool = stand_in();
    let config = "only=['custom_commands']\n[commands]\npreview='@studio:python_preview'\n";
    for case in [
        "py-preview-ok",
        "py-preview-cross",
        "py-preview-duplicate",
        "py-preview-field",
        "py-preview-error",
    ] {
        let (ok, log, calls) = run(tool.path(), case, config, &[]);
        assert_eq!(ok, case == "py-preview-ok", "{case} {log} {calls}");
        assert_eq!(
            calls.lines().collect::<Vec<_>>(),
            [
                "uv --version",
                "uv python list --only-downloads --all-versions --show-urls --output-format json --no-config --offline"
            ]
        );
    }
    let (ok, log, calls) = run(tool.path(), "py-preview-dry", config, &["--dry-run"]);
    assert!(ok && calls.is_empty(), "{log}");
}

#[cfg(windows)]
#[test]
fn native_and_custom_reports_use_the_locked_local_state() {
    // No dotnetup, Python or version tools in the synthetic home.
    let tools = stand_in();
    let config = "[commands]\nversions='@studio:cli_versions'\n";
    let mut flags = vec![
        "--only",
        "custom_commands",
        "windows_python_launcher",
        "dotnet_daily",
        "--dotnet-daily-check-only",
        "--windows-profile-check-only",
    ];
    for dry in [false, true] {
        if dry {
            flags.push("--dry-run");
        }
        let (ok, log, calls) = run(tools.path(), "local-reports", config, &flags);
        assert_eq!(ok, dry, "{log}");
        assert!(calls.is_empty(), "{calls}");
    }
}

#[test]
fn native_profiles_verify_actual_version_output_and_stop_before_network_on_inconsistent_npm() {
    let tools = stand_in();
    let profile = |id: &str| format!("only=['custom_commands']\n[commands]\naudit='@studio:{id}'\n");
    let versions = profile("cli_versions");
    let (ok, log, calls) = run(tools.path(), "version-ok", &versions, &[]);
    assert!(ok, "{log}");
    assert_eq!(
        calls.lines().collect::<Vec<_>>(),
        ["rustc --version", "cargo-cyclonedx cyclonedx --version"]
    );
    for case in ["version-empty", "version-exit", "version-secret"] {
        let (ok, log, calls) = run(tools.path(), case, &versions, &[]);
        assert!(!ok, "{log}");
        assert_eq!(calls.lines().collect::<Vec<_>>(), ["rustc --version"]);
    }
    let npm = profile("npm_bundled_security");
    for (case, count, reason) in [
        ("audit-invalid", 1, "Invalid installed package identity"),
        ("audit-mismatch", 2, "runtime and prefix differ"),
    ] {
        let (ok, log, calls) = run(tools.path(), case, &npm, &[]);
        assert!(!ok && log.contains(reason), "{log}");
        assert_eq!(calls.lines().count(), count, "{calls}");
    }
    let (ok, log, calls) = run(tools.path(), "audit-dry", &npm, &["--dry-run"]);
    assert!(ok && calls.is_empty(), "{log}");
}

#[test]
fn skills_keep_original_lock_and_refuse_replays_on_false_success_or_identity_drift() {
    let tools = stand_in();
    let native = "only=['skills']\n[skills]\nnative=true\n";
    for (case, expected, calls) in [
        ("skill-current", true, 1),
        ("skill-updated", true, 1),
        ("skill-changed", false, 1),
        ("skill-error", false, 1),
        ("skill-duplicate", false, 0),
        ("skill-unconfirmed", false, 1),
    ] {
        let (ok, log, actions) = run(tools.path(), case, native, &[]);
        assert_eq!(ok, expected, "{case}: {log}");
        assert_eq!(actions.lines().count(), calls, "{case}: {actions}");
    }
    let (ok, log, calls) = run(tools.path(), "skill-dry", native, &["--dry-run"]);
    assert!(ok && calls.is_empty(), "{log}");
    let (ok, log, calls) = run(tools.path(), "skill-runner", "only=['skills']\n", &[]);
    assert!(ok, "{log}");
    assert_eq!(calls.trim(), "npx --yes skills update --global");
    let coverage = "only=['custom_commands']\n[commands]\naudit='@studio:skills_coverage'\n";
    for case in ["skill-managed", "skill-managed-damaged"] {
        let (ok, log, calls) = run(tools.path(), case, coverage, &[]);
        let damaged = cfg!(windows) && case.ends_with("-damaged");
        assert_eq!(ok, !damaged, "{case}: {log}");
        let actions = calls.lines().collect::<Vec<_>>();
        if cfg!(windows) {
            assert_eq!(actions[0], "skills update --global");
            assert_eq!(actions.len(), if damaged { 1 } else { 2 });
        } else {
            assert_eq!(actions.len(), 1);
        }
        if !damaged {
            assert_eq!(
                actions.last(),
                Some(&"gh skill list --json skillName,path,sourceURL,pinned")
            );
        }
    }
    for (case, expected) in [
        ("skill-covered-check", true),
        ("skill-untracked-check", false),
        ("skill-local-check", true),
        ("skill-project-check", false),
        ("skill-log-check", false),
    ] {
        let (ok, log, calls) = run(tools.path(), case, coverage, &[]);
        assert_eq!(ok, expected, "{log}");
        assert_eq!(calls.trim(), "gh skill list --json skillName,path,sourceURL,pinned");
    }
}

#[test]
fn github_skills_verify_identity_after_one_batch_and_stop_before_ambiguous_updates() {
    let tools = stand_in();
    let config = "only=['github_cli_skills']\n[github_cli]\nskills_native=true\n";
    for (case, expected, sequence) in [
        ("github-ok", true, "list update list"),
        ("github-updated", true, "list update list"),
        ("github-split", false, "list"),
        ("github-oversize", false, "list"),
        ("github-oversize-after", false, "list update"),
        ("github-foreign", false, "list update"),
        ("github-fixed", false, "list update"),
        ("github-pin", false, "list update list"),
        ("github-source", false, "list update list"),
        ("github-path", false, "list update list"),
        ("github-unstable", false, "list update list"),
        ("github-warning", false, "list update"),
        ("github-exit", false, "list update"),
        ("github-missing", false, "list"),
        ("github-ambiguous", false, "list"),
        ("github-relative", false, "list"),
        ("github-unsafe", false, "list"),
        ("github-parent", false, "list"),
        ("github-pinned", true, "list"),
    ] {
        let (ok, log, actions) = run(tools.path(), case, config, &[]);
        assert_eq!(ok, expected, "{case}: {log}");
        let got = actions
            .lines()
            .map(|s| s.split_whitespace().nth(2).unwrap())
            .collect::<Vec<_>>()
            .join(" ");
        assert_eq!(got, sequence, "{case}: {actions} {log}");
        if case == "github-split" {
            // Only the original live stderr may print the stand-in value.
            assert_eq!(log.matches("fixture-split").count(), 1, "{log}");
            assert!(log.contains("合成目录") && log.contains("<redacted>"), "{log}");
        }
    }
    let (ok, log, actions) = run(tools.path(), "github-dry", config, &["--dry-run"]);
    assert!(ok && actions.is_empty(), "{log}");
}

#[test]
fn sqlite_uses_only_memory_checks_the_pin_and_never_replays_failed_probes() {
    let tools = stand_in();
    let config = "only=['custom_commands']\n[commands]\naudit='@studio:sqlite_verify'\n";
    for (case, expected) in [
        ("sqlite-check", true),
        ("sqlite-unpinned", true),
        ("sqlite-extra", false),
        ("sqlite-dirty", false),
        ("sqlite-forged", false),
        ("sqlite-error", false),
        ("sqlite-exit", false),
        ("sqlite-diagnostic", false),
        ("sqlite-mismatch", false),
    ] {
        let (ok, log, calls) = run(tools.path(), case, config, &[]);
        assert_eq!(ok, expected, "{case}: {log}");
        let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
        assert_eq!(
            calls,
            format!(
                "sqlite3 -batch -bail -noheader -init {null} :memory: CREATE TABLE t(id INTEGER PRIMARY KEY); INSERT INTO t VALUES(1); SELECT id FROM t; PRAGMA quick_check; SELECT sqlite_source_id();\n"
            )
        );
    }
    let (ok, log, calls) = run(tools.path(), "sqlite-bad-pin", config, &[]);
    assert!(!ok && calls.is_empty(), "{log}");
    let (ok, log, calls) = run(tools.path(), "sqlite-dry", config, &["--dry-run"]);
    assert!(ok && calls.is_empty(), "{log}");
}

#[test]
fn shared_studio_lock_refuses_cli_before_the_first_hook_until_released() {
    let tool = stand_in();
    let (ok, log, calls) = run(
        tool.path(),
        "studio-lock",
        "only=['custom_commands']\n[pre_commands]\nstart='hook-probe'\n",
        &[],
    );
    assert!(ok, "{log}");
    assert_eq!(calls.lines().count(), 1, "{calls}");
    assert!(calls.contains("hook-probe"));
}

#[test]
fn nushell_uses_the_selected_version_and_preserves_unrelated_plugins() {
    let tool = stand_in();
    let config = "only=['custom_commands']\n[commands]\nnu_test='@studio:nushell_plugins'\n";
    for (case, expected, adds) in [
        ("nu-refresh", true, 5),
        ("nu-new", true, 5),
        ("nu-fresh-check", true, 0),
        ("nu-stale-check", false, 0),
        ("nu-drift", false, 5),
        ("nu-foreign", false, 5),
        ("nu-unrelated", false, 5),
        ("nu-fail", false, 1),
        ("nu-duplicate", false, 0),
        ("nu-overflow", false, 0),
        ("nu-invalid", false, 0),
    ] {
        let (ok, log, calls) = run(tool.path(), case, config, &[]);
        assert_eq!(ok, expected, "{case} {log} {calls}");
        assert_eq!(calls.matches("plugin add ").count(), adds, "{case} {log} {calls}");
        assert_eq!(
            calls.matches("$nu.default-config-dir").count(),
            1,
            "{case} {log} {calls}"
        );
        assert!(!log.contains("private-nu"), "{log}");
    }
    let (ok, log, calls) = run(tool.path(), "nu-dry", config, &["--dry-run"]);
    assert!(ok && calls.is_empty(), "{log} {calls}");
}

#[test]
fn json_probes_stop_before_writes_and_failed_mutations_are_not_replayed() {
    let tool = stand_in();
    for (case, expected, writes) in [
        ("mise-malformed", false, 0),
        ("mise-unexpected", false, 0),
        ("mise-duplicate", false, 0),
        ("mise-available", true, 3),
        ("mise-legacy", true, 3),
        ("mise-failed", false, 2),
        ("mise-env-invalid", false, 2),
        ("mise-env-alias", !cfg!(windows), 2),
        ("mise-env-duplicate", false, 2),
        ("typst-good", true, 1),
        ("typst-off", true, 0),
        ("typst-duplicate", false, 0),
        ("typst-failed", false, 1),
        ("claude-duplicate", false, 0),
        ("claude-alias", false, 0),
        ("claude-good", true, 2),
        ("claude-retry-duplicate", false, 2),
        ("claude-retry-status", false, 2),
        ("claude-retry-ok", true, 3),
        ("claude-malformed", false, 1),
        ("claude-hidden", false, 1),
        ("claude-option", false, 1),
        ("claude-repeat", false, 1),
        ("claude-oversize", false, 1),
    ] {
        let step = match case.split_once('-').unwrap().0 {
            "claude" => "claude_code_plugins",
            name => name,
        };
        let (ok, log, calls) = run(tool.path(), case, &format!("only=['{step}']\n"), &[]);
        assert_eq!(ok, expected, "{case} {log} {calls}");
        assert!(
            !log.contains("private-fixture") && !log.contains("panicked"),
            "{case} {log}"
        );
        let mutations: Vec<_> = calls
            .lines()
            .filter(|c| {
                [
                    "mise plugins",
                    "mise self",
                    "mise upgrade",
                    "typst update",
                    "claude plugin marketplace update",
                    "claude plugin update",
                ]
                .iter()
                .any(|prefix| c.starts_with(prefix))
            })
            .collect();
        assert!(!calls.is_empty(), "{case} {log}");
        assert_eq!(mutations.len(), writes, "{case} {calls}");
        if case.starts_with("claude-retry-") {
            assert_eq!(mutations[0], "claude plugin marketplace update");
            assert_eq!(mutations[1], "claude plugin marketplace update local --json");
            assert_eq!(calls.contains("claude plugin list --json"), expected, "{calls}");
        }
        if case == "claude-good" {
            assert_eq!(
                mutations,
                [
                    "claude plugin marketplace update",
                    "claude plugin update example@local --scope user"
                ]
            );
        }
        if matches!(case, "mise-available" | "mise-legacy") {
            assert_eq!(
                mutations,
                ["mise plugins update", "mise self-update --yes", "mise upgrade --yes"]
            );
        }
    }
    let (ok, log, calls) = run(tool.path(), "mise-available", "only=['mise']\n", &["--dry-run"]);
    assert!(ok, "{log}");
    assert_eq!(calls, "mise doctor --json\n");
}

#[test]
fn editor_updates_check_both_streams_and_only_run_once_before_cleanup() {
    let tool = stand_in();
    for case in [
        "cursor-ok",
        "cursor-out",
        "cursor-err",
        "cursor-trailing",
        "cursor-progress",
        "cursor-ansi",
        "cursor-late",
        "cursor-exit",
        "cursor-notice",
        "cursor-verbose",
        "cursor-mixed",
        "cursor-both",
        #[cfg(target_os = "linux")]
        "cursor-drift",
        "cursor-oversize",
        "cursor-long",
        "cursor-insider",
        "cursor-other",
        "cursor-large-version",
        "cursor-option",
        "cursor-dry",
        "vscode-prefix",
        "vscode-err",
        "vscode-exit",
        "vscode-ansi",
        "vscode-out",
    ] {
        let step = case.split_once('-').unwrap().0;
        let profile = if case == "cursor-option" {
            "--install-extension=ignored"
        } else {
            "合成 profile"
        };
        let flags: &[&str] = match case {
            "cursor-verbose" => &["--verbose"],
            "cursor-dry" => &["--dry-run"],
            _ => &[],
        };
        let (ok, log, calls) = run(
            tool.path(),
            case,
            &format!(
                "only=['{step}']\n[vscode]\nprofile='{profile}'\ncleanup_obsolete_extensions={}\n",
                case == "cursor-out"
            ),
            flags,
        );
        let good = matches!(
            case,
            "cursor-ok"
                | "cursor-notice"
                | "cursor-verbose"
                | "cursor-mixed"
                | "cursor-long"
                | "cursor-insider"
                | "cursor-dry"
                | "vscode-prefix"
        );
        assert_eq!(ok, good, "{case} {calls}");
        assert!(!log.contains("panicked"), "{case} {calls}");
        assert_eq!(
            log.contains("Cursor CLI uses deprecated url.parse()"),
            case == "cursor-notice",
            "{case}"
        );
        assert_eq!(
            log.contains("[DEP0169] DeprecationWarning:"),
            matches!(case, "cursor-verbose" | "cursor-mixed" | "cursor-both"),
            "{case}"
        );
        if matches!(
            case,
            "cursor-ok" | "cursor-mixed" | "cursor-exit" | "vscode-prefix" | "vscode-exit"
        ) {
            assert!(log.contains("真实输出 fixture"), "{case}");
        }
        if case == "cursor-drift" {
            assert_eq!(calls.trim(), "cursor --version");
            assert!(log.contains("Selected tool changed"), "{log}");
        }
        let no_write = matches!(
            case,
            "cursor-drift" | "cursor-dry" | "cursor-option" | "cursor-large-version" | "cursor-other"
        );
        let mut updates = calls.lines().filter(|line| line.ends_with("--update-extensions"));
        if !no_write {
            assert!(
                updates
                    .next()
                    .unwrap()
                    .ends_with("--profile 合成 profile --update-extensions"),
                "{case} {calls}"
            );
        }
        assert!(updates.next().is_none(), "{case} {calls}");
    }
}
