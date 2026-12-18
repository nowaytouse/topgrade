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
fn catch_up_requires_a_new_head_after_installing_the_original_target() {
    let row = |installed: &str, target: &str| super::OutdatedFormula {
        name: "tap/media/ffmpeg".into(),
        pinned: false,
        current_version: target.into(),
        installed_versions: vec![installed.into()],
    };
    let initial = [row("HEAD-1111111", "HEAD-2222222")];
    assert!(row("HEAD-2222222", "HEAD-3333333").advanced_since(&initial));
    for (installed, target) in [
        ("HEAD-1111111", "HEAD-3333333"),
        ("HEAD-2222222", "HEAD-2222222"),
        ("HEAD-2222222", "HEAD"),
        ("HEAD-2222222", "9.0"),
        ("HEAD-2222222", "HEAD-unknown"),
        ("HEAD-2222222", "HEAD-2222222_1"),
        ("HEAD-2222222", "HEAD-3333333_bad"),
    ] {
        assert!(!row(installed, target).advanced_since(&initial));
    }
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
    .run(super::Mode::Upgrade)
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
