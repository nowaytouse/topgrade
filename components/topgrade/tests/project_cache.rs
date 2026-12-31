#![cfg(any(windows, target_os = "linux"))]
use std::{fs, process::Command};

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "fixture Git repositories and the public CLI only"
)]
fn wildcards_prune_cache_and_scratch_before_git_discovery() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let root = home.join("repositories");
    let scratch = root.join("build scratch");
    for name in [
        "tmp",
        "cache sibling",
        "cache",
        "build scratch",
        "tagged",
        "wrong tag",
        "target",
        "node_modules",
        ".cache",
        ".gradle",
        "venv",
    ] {
        let repo = root.join(name).join("fixture");
        fs::create_dir_all(&repo).unwrap();
        let init = Command::new("git")
            .current_dir(&repo)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", home.join("empty"))
            .args(["init", "--template=", "--quiet"])
            .output()
            .unwrap();
        assert!(init.status.success(), "{init:?}");
    }
    fs::write(
        root.join("tagged/CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc55\n# fixture",
    )
    .unwrap();
    fs::write(
        root.join("wrong tag/CACHEDIR.TAG"),
        "Signature: 8a477f597d28d172789f06886806bc56",
    )
    .unwrap();
    let config = home.join("fixture.toml");
    for pattern in [
        "*/fixture/",
        "**/fixture",
        "*/fixtur[ae]",
        "**",
        "target/fixture",
        "node_modules/*",
    ] {
        fs::write(
            &config,
            format!(
                "[git]\npull_predefined = false\nrepos = ['{}/{pattern}']\n",
                root.display()
            ),
        )
        .unwrap();
        let out = Command::new(env!("CARGO_BIN_EXE_topgrade"))
            .current_dir(home)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("APPDATA", home)
            .env("LOCALAPPDATA", home)
            .env("XDG_CONFIG_HOME", home)
            .env("XDG_STATE_HOME", home)
            .env("UV_CACHE_DIR", "cache")
            .env("TEMP", &scratch)
            .env("TMP", &scratch)
            .env("TMPDIR", &scratch)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", home.join("empty"))
            .env("TOPGRADE_NO_SELF_UPGRADE", "1")
            .args([
                "--only",
                "git_repos",
                "--allow-root",
                "--dry-run",
                "--no-ask-retry",
                "--notify-end",
                "never",
                "--config",
            ])
            .arg(&config)
            .output()
            .unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        )
        .replace('\\', "/");
        let planned: Vec<_> = log.lines().filter(|s| s.contains("Would pull")).collect();
        let selected: &[&str] = match pattern {
            "target/fixture" => &["target"],
            "node_modules/*" => &["node_modules"],
            _ => &["tmp", "cache sibling", "wrong tag"],
        };
        assert!(
            out.status.success() && planned.len() == selected.len(),
            "{pattern}: {log}"
        );
        for name in selected {
            assert!(
                planned.iter().any(|s| s.contains(&format!("/{name}/fixture"))),
                "{pattern}: {log}"
            );
        }
    }
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "real local repositories and the public CLI only"
)]
fn git_step_scopes_discovery_and_updates_to_the_selected_checkout() {
    use std::{env, path::Path};
    let tmp = tempfile::tempdir().unwrap();
    let home = tmp.path();
    let upstream = home.join("upstream");
    let selected = home.join("selected");
    let other = home.join("unrelated");
    let git = which_crate::which("git").unwrap();
    let command = |program: &Path| {
        let mut cmd = Command::new(program);
        cmd.env_clear().current_dir(home);
        for key in ["WINDIR", "SystemRoot", "COMSPEC", "PATHEXT", "SystemDrive"] {
            if let Some(value) = env::var_os(key) {
                cmd.env(key, value);
            }
        }
        for key in [
            "HOME",
            "USERPROFILE",
            "APPDATA",
            "LOCALAPPDATA",
            "XDG_CONFIG_HOME",
            "XDG_STATE_HOME",
            "XDG_DATA_HOME",
            "XDG_CACHE_HOME",
            "TEMP",
            "TMP",
            "TMPDIR",
        ] {
            cmd.env(key, home);
        }
        let tools = git.parent().unwrap();
        // The Linux git-submodule script also needs sed, basename and uname.
        #[cfg(target_os = "linux")]
        let tools = env::join_paths([tools, Path::new("/usr/bin"), Path::new("/bin")]).unwrap();
        cmd.env("PATH", tools)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", home.join("empty"))
            .env("GIT_TERMINAL_PROMPT", "0")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("TOPGRADE_NO_SELF_UPGRADE", "1")
            .env("TOPGRADE_SKIP_BRKC_NOTIFY", "true");
        cmd
    };
    let run = |cwd: &Path, args: &[&str]| {
        let out = command(&git)
            .current_dir(cwd)
            .args([
                "-c",
                "user.name=fixture",
                "-c",
                "user.email=qa@example.invalid",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .output()
            .unwrap();
        assert!(out.status.success(), "{out:?}");
        String::from_utf8(out.stdout).unwrap().trim().to_owned()
    };
    run(home, &["init", "--quiet", "--template=", "-b", "main", "upstream"]);
    let commit = |msg| run(&upstream, &["commit", "-q", "--allow-empty", "-m", msg]);
    commit("original");
    for name in ["selected", "unrelated", "offline"] {
        run(
            home,
            &["clone", "--template=", "--quiet", "--no-local", "upstream", name],
        );
    }
    let head = |cwd: &Path| run(cwd, &["rev-parse", "HEAD"]);
    let original = head(&selected);
    commit("first update");
    let target = head(&upstream);
    assert_ne!(original, target);
    let cfg = home.join("config.toml");
    let offline = home.join("offline");
    run(&offline, &["remote", "set-url", "origin", "../missing"]);
    let invoke = |parallel: Option<usize>, dry: bool, failed: Option<&Path>| {
        let extra = failed.map_or_else(String::new, |repo| format!(", '{}'", repo.display()));
        let limit = parallel.map_or_else(String::new, |n| format!("max_concurrency={n}"));
        fs::write(
            &cfg,
            format!(
                "[misc]\nonly=['git_repos']\n[git]\npull_predefined=false\nrepos=['{}'{extra}]\n{limit}\n",
                selected.display()
            ),
        )
        .unwrap();
        let mut cli = command(Path::new(env!("CARGO_BIN_EXE_topgrade")));
        if dry {
            cli.arg("--dry-run");
        }
        let result = cli
            .env("GIT_DIR", other.join(".git"))
            .env("GIT_WORK_TREE", &other)
            .env("GIT_INDEX_FILE", other.join(".git/index"))
            .env("GIT_OBJECT_DIRECTORY", other.join(".git/objects"))
            .args([
                "-y",
                "--allow-root",
                "--no-ask-retry",
                "--notify-end",
                "never",
                "--config",
            ])
            .arg(&cfg)
            .output()
            .unwrap();
        let log = format!(
            "{}{}",
            String::from_utf8_lossy(&result.stdout),
            String::from_utf8_lossy(&result.stderr)
        );
        assert_eq!(
            result.status.success(),
            parallel != Some(0) && failed.is_none(),
            "{log}"
        );
        assert_eq!(head(&other), original);
        assert!(!other.join(".git/FETCH_HEAD").exists());
        log
    };
    assert!(invoke(Some(0), false, None).contains("max_concurrency"));
    assert_eq!(head(&selected), original);
    let preview = invoke(Some(1), true, None);
    assert!(
        preview.contains("selected") && !preview.contains("unrelated"),
        "{preview}"
    );
    assert_eq!(head(&selected), original);
    let result = invoke(Some(1), false, None);
    assert_eq!(head(&selected), target, "{result}");
    assert_eq!(run(&selected, &["rev-parse", "FETCH_HEAD"]), target);

    for limit in [None, Some(1), Some(2)] {
        commit("next update");
        let log = invoke(limit, false, Some(&offline));
        assert!(log.contains("offline"), "{log}");
        assert_eq!(head(&offline), original, "{log}");
        assert_eq!(head(&selected), head(&upstream), "{log}");
    }
}
