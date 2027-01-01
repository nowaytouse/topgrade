use super::{Headsync, names, outdated_formulae};
use std::{env, path::Path, process::Command};

#[test]
fn formula_names_are_exact_and_cannot_be_options() {
    let qualified = "nyamiiko/headfixes/libsndfile";
    assert_eq!(
        names(&format!("llvm@23\n{qualified}\n")).unwrap(),
        ["llvm@23", qualified]
    );
    for invalid in ["--formula", "bad formula", "foo//bar", "foo/../bar", "llvm\nllvm"] {
        assert!(names(invalid).is_err(), "{invalid}");
    }
    let output = format!(r#"{{"formulae":[{{"name":"{qualified}","pinned":false}}],"casks":[]}}"#);
    assert_eq!(
        outdated_formulae(output.as_bytes(), true, &[qualified]).unwrap()[0].name,
        qualified
    );
    assert!(outdated_formulae(output.as_bytes(), true, &["libsndfile"]).is_err());
    assert!(outdated_formulae(output.as_bytes(), false, &[qualified]).is_err());
}

#[test]
fn only_a_new_target_after_a_verified_git_install_can_be_deferred() {
    let row = |installed: &str, target: &str| super::OutdatedFormula {
        name: "tap/media/ffmpeg".into(),
        pinned: false,
        current_version: target.into(),
        installed_versions: vec![installed.into()],
    };
    let mut initial = row("HEAD-1111111", "HEAD-2222222");
    let sha = "2".repeat(40);
    let active = "HEAD-2222222";
    let latest = row(active, "HEAD-3333333");
    assert!(initial.git_head() && latest.moved_after_install(&initial, active, &sha));
    let (_, changes) = crate::summary::capture(|| {
        initial.report_installed_change(active, &sha);
        initial.report_installed_change("HEAD-3333333", &sha);
        initial.report_installed_change(active, &sha[..7]);
        initial.report_installed_change("HEAD-11111111111", &"1".repeat(40));
        latest.report_installed_change(active, &sha);
    });
    assert_eq!(
        changes.lines().collect::<Vec<_>>(),
        ["Updated  tap/media/ffmpeg HEAD-1111111 → HEAD-2222222"]
    );
    for target in [
        "HEAD-1111111",
        "HEAD-2222222",
        "HEAD",
        "9.0",
        "HEAD-unknown",
        "HEAD-2222222_1",
        "HEAD-3333333_1",
        "HEAD-3333333_bad",
        "HEAD-3333333_+1",
        "HEAD-22222222222",
    ] {
        assert!(
            !row(active, target).moved_after_install(&initial, active, &sha),
            "{target}"
        );
    }
    assert!(!latest.moved_after_install(&initial, active, &sha[..7]));
    assert!(!latest.moved_after_install(&initial, active, &"a".repeat(40)));
    assert!(!latest.moved_after_install(&initial, "HEAD-1111111", &"1".repeat(40)));
    initial.installed_versions.push("HEAD-2222222222".to_owned());
    let (_, ambiguous) = crate::summary::capture(|| initial.report_installed_change("HEAD-3333333", &"3".repeat(40)));
    assert_eq!(ambiguous.lines().count(), 0);
    assert!(!latest.moved_after_install(&initial, active, &sha));
}

#[test]
fn bare_head_needs_proof_for_the_same_formula_and_installed_revision() {
    let mut row = super::OutdatedFormula {
        name: "example".into(),
        pinned: false,
        current_version: "HEAD".into(),
        installed_versions: vec!["HEAD-1234567".into(), "HEAD-abcdef0_1".into()],
    };
    let mut proof = super::HeadMetadata {
        name: "example".into(),
        active: "HEAD-abcdef0_1".into(),
        revision: format!("abcdef0{}", "1".repeat(33)),
        installed_stable: "3.2.1".into(),
        current_stable: "3.2.2".into(),
    };
    assert!(row.needs_head_check() && proof.matches(&row));
    proof.active = "HEAD-1234567".into();
    assert!(!proof.matches(&row));
    proof.active = "HEAD-abcdef0".into();
    assert!(!proof.matches(&row));
    proof.active = "HEAD-abcdef0_1".into();
    proof.revision.truncate(7);
    assert!(!proof.matches(&row));
    for name in ["jpeg-xl", "llvm", "owner/tap/example"] {
        row.name = name.into();
        assert!(!row.needs_head_check());
    }
    row.name = "example".into();
    row.current_version = "HEAD-7654321".into();
    assert!(!row.needs_head_check());
}

#[test]
fn ambiguous_head_is_retained_on_probe_failure_and_real_updates_still_run() -> color_eyre::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir()?;
    let sync = Headsync {
        brew: root.path().join("brew"),
        state: root.path().to_owned(),
        git_config_index: None,
        rolling_z3_for_llvm: false,
    };
    fs::write(
        &sync.brew,
        r#"#!/bin/sh
if [ "$1" = outdated ]; then
    echo '{"formulae":[{"name":"example","pinned":false,"current_version":"HEAD","installed_versions":["HEAD-1234567","HEAD-abcdef0"]},{"name":"other","pinned":false,"current_version":"2.0"}],"casks":[]}'
    exit 1
fi
[ "$1" = ruby ] && [ "$5" = example ] || exit 2
file="$(dirname "$0")/proof"
[ -f "$file" ] || exit 1
cat "$file"
"#,
    )?;
    fs::set_permissions(&sync.brew, fs::Permissions::from_mode(0o755))?;
    let proof = root.path().join("proof");
    let scan = || sync.outdated(&["example", "other"]);
    assert_eq!(scan()?, ["example", "other"]);
    for response in ["null", "invalid JSON"] {
        fs::write(&proof, response)?;
        assert_eq!(scan()?, ["example", "other"]);
    }
    fs::write(
        proof,
        r#"{"name":"example","active":"HEAD-abcdef0","revision":"abcdef0123456789abcdef0123456789abcdef01","installed_stable":"1.0","current_stable":"1.1"}"#,
    )?;
    assert_eq!(scan()?, ["other"]);
    Ok(())
}

#[test]
fn fixture_child() {
    if env::var_os("TEST_HEADSYNC_NATIVE_CHILD").as_deref() != Some("1".as_ref()) {
        return;
    }
    let root = std::path::PathBuf::from(env::var_os("TEST_ROOT").unwrap());
    assert!(root.join("bin/brew").is_file() && root.join("core").is_dir());
    Headsync {
        brew: root.join("bin/brew"),
        state: root.join("state/brew-headsync"),
        git_config_index: None,
        rolling_z3_for_llvm: false,
    }
    .run(super::Mode::Upgrade, &[])
    .unwrap_or_else(|error| {
        if env::var_os("TEST_REQUIRE_NO_REPLAY").is_some() {
            assert!(error.downcast_ref::<crate::error::NoAutomaticRetry>().is_some());
        }
        panic!("{error:#}");
    });
}

#[test]
#[ignore = "requires a Python interpreter and macOS command-line tools for the legacy parity fixtures"]
#[expect(
    clippy::disallowed_methods,
    reason = "Only this opt-in test launches the mock Homebrew fixture"
)]
fn legacy_fixture_parity() {
    let python = env::var_os("TOPGRADE_FIXTURE_PYTHON").unwrap_or_else(|| "python3.15".into());
    let path = Path::new("profiles/macos/tests/headsync_cases.py");
    let output = Command::new(python)
        .arg(path)
        .arg("--native")
        .arg(env::current_exe().unwrap())
        .args(["--exact", "studio::headsync::tests::fixture_child", "--nocapture"])
        .output()
        .unwrap();
    let stdout = String::from_utf8_lossy(&output.stdout);
    assert!(
        output.status.success() && stdout.lines().last() == Some("Native HEAD-sync suite passed"),
        "{stdout}\n{}",
        String::from_utf8_lossy(&output.stderr)
    );
}

#[test]
fn libgit2_repair_stops_for_pinned_or_broken_consumers() -> color_eyre::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};

    let root = tempfile::tempdir()?;
    let sync = Headsync {
        brew: root.path().join("brew"),
        state: root.path().to_owned(),
        git_config_index: None,
        rolling_z3_for_llvm: false,
    };
    fs::write(
        &sync.brew,
        r#"#!/bin/sh
set -eu
case "$1" in
    uses) printf '%s\n' rust ;;
    outdated)
        if [ -e "$(dirname "$0")/current" ]; then
            printf '%s\n' '{"formulae":[],"casks":[]}'
        else
            printf '%s\n' '{"formulae":[{"name":"rust","pinned":false,"current_version":"2","installed_versions":["1"]}],"casks":[]}'
            exit 1
        fi ;;
    linkage) printf '%s\n' 'Broken dependencies:'; exit 1 ;;
    *) exit 2 ;;
esac
"#,
    )?;
    fs::set_permissions(&sync.brew, fs::Permissions::from_mode(0o755))?;
    let installed = vec!["libgit2".into(), "rust".into()];
    assert!(sync.prepare_libgit2(&installed, &["rust".into()]).is_err());
    fs::write(root.path().join("current"), "")?;
    assert!(sync.prepare_libgit2(&installed, &[]).is_err());
    Ok(())
}

#[test]
fn protobuf_repair_is_scoped_to_the_installed_provider_and_consumer_names() -> color_eyre::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir()?;
    let sync = Headsync {
        brew: root.path().join("brew"),
        state: root.path().to_owned(),
        git_config_index: None,
        rolling_z3_for_llvm: false,
    };
    fs::write(
        &sync.brew,
        r#"#!/bin/sh
set -eu
if [ "$1" = uses ]; then
    [ "$7" = protobuf ] || [ "$7" = homebrew/core/protobuf ]
    printf '%s\n' 'owner/tap/opencv' 'onnx'
elif [ "$1" = ruby ]; then
    printf '%s\n' "$@" > "$(dirname "$0")/repair-args"
else
    exit 2
fi
"#,
    )?;
    fs::set_permissions(&sync.brew, fs::Permissions::from_mode(0o755))?;
    sync.repair_protobuf_consumers(&["opencv".into()])?;
    assert!(!root.path().join("repair-args").exists());
    assert!(sync.repair_protobuf_consumers(&["third/tap/protobuf".into()]).is_err());
    sync.repair_protobuf_consumers(&["protobuf".into(), "owner/tap/opencv".into(), "onnx".into()])?;
    let args = fs::read_to_string(root.path().join("repair-args"))?;
    let args: Vec<_> = args.lines().collect();
    assert_eq!(args[2], "protobuf-repair");
    assert_eq!(&args[4..], ["protobuf", "owner/tap/opencv", "onnx"]);
    Ok(())
}

#[test]
fn catalog_fetch_child() -> color_eyre::Result<()> {
    let Some(root) = env::var_os("TEST_CATALOG_FETCH_ROOT") else {
        return Ok(());
    };
    let root = std::path::PathBuf::from(root);
    let mode = env::var("TEST_CATALOG_FETCH_MODE")?;
    let sync = Headsync {
        brew: root.join("brew"),
        state: root.clone(),
        git_config_index: None,
        rolling_z3_for_llvm: false,
    };
    let result = sync.refresh_checkout("fixture/tap", &root, true);
    assert_eq!(result.is_ok(), mode == "recover", "{result:?}");
    if mode != "recover" {
        assert!(format!("{:#}", result.unwrap_err()).contains("Cannot refresh Homebrew tap fixture/tap"));
    }
    let calls = std::fs::read_to_string(root.join("calls"))?;
    assert_eq!(
        calls.lines().count(),
        if matches!(mode.as_str(), "recover" | "repeat") {
            2
        } else {
            1
        }
    );
    Ok(())
}

#[test]
#[expect(
    clippy::disallowed_methods,
    reason = "Launch a synthetic Git adapter in a child test process"
)]
fn catalog_fetch_retries_only_transient_errors_with_unchanged_ref() -> color_eyre::Result<()> {
    use std::{fs, os::unix::fs::PermissionsExt};
    let root = tempfile::tempdir()?;
    let git = root.path().join("git");
    fs::write(
        &git,
        r#"#!/bin/sh
shift 2
case "$1" in
    branch) echo master;;
    for-each-ref) printf 'refs/remotes/origin/master\torigin\trefs/heads/master\n';;
    remote) echo https://example.invalid/fixture;;
    status) :;;
    rev-parse)
        if [ "$3" = refs/remotes/origin/master ] && [ "$TEST_CATALOG_FETCH_MODE" = changed ] && [ -f "$TEST_CATALOG_FETCH_ROOT/calls" ]; then
            echo changed
        else
            echo unchanged
        fi;;
    fetch)
        if [ "$TEST_CATALOG_FETCH_MODE" = recover ] && [ -f "$TEST_CATALOG_FETCH_ROOT/calls" ]; then
            echo fetch >> "$TEST_CATALOG_FETCH_ROOT/calls"
            exit 0
        fi
        echo fetch >> "$TEST_CATALOG_FETCH_ROOT/calls"
        if [ "$TEST_CATALOG_FETCH_MODE" = missing ]; then
            echo "fatal: couldn't find remote ref master" >&2
        elif [ "$TEST_CATALOG_FETCH_MODE" = certificate ]; then
            echo 'fatal: TLS connect error: certificate expired' >&2
        else
            echo 'fatal: TLS connect error' >&2
        fi
        exit 128;;
    merge-base) exit 0;;
    *) exit 99;;
esac
"#,
    )?;
    fs::set_permissions(&git, fs::Permissions::from_mode(0o755))?;
    for mode in ["recover", "repeat", "changed", "missing", "certificate"] {
        let case = tempfile::tempdir()?;
        let output = Command::new(env::current_exe()?)
            .args(["--exact", "studio::headsync::tests::catalog_fetch_child", "--nocapture"])
            .env("PATH", root.path())
            .env("TEST_CATALOG_FETCH_ROOT", case.path())
            .env("TEST_CATALOG_FETCH_MODE", mode)
            .output()?;
        assert!(output.status.success(), "{mode}: {output:?}");
        assert!(case.path().join("calls").is_file(), "{mode}: child did not run");
    }
    Ok(())
}
