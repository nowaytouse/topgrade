use super::*;

fn app(path: &Path, version: &str) -> Result<()> {
    let contents = path.join("Contents");
    fs::create_dir_all(contents.join("MacOS"))?;
    fs::write(contents.join("MacOS/krita"), format!("#!/bin/sh\n# {version}\n"))?;
    fs::write(
        contents.join("Info.plist"),
        format!(
            r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0"><dict>
<key>CFBundleIdentifier</key><string>org.krita</string>
<key>CFBundleExecutable</key><string>krita</string>
<key>CFBundleShortVersionString</key><string>{version}</string>
<key>CFBundleVersion</key><string>{version}</string>
</dict></plist>"#
        ),
    )?;
    Ok(())
}

#[derive(Clone, Copy)]
enum Scenario {
    Committed,
    Abandoned,
    Rollback,
    UnknownSibling,
    ChangedApp,
    PartialBundle,
    RemovedStage,
    ReplacedBundle,
    ReplacedStage,
}

fn fixture(scenario: Scenario) -> Result<()> {
    let scratch = tempfile::tempdir()?;
    let root = scratch.path().canonicalize()?;
    let installed = root.join("krita.app");
    let stage = root.join(".krita.preview-Qatest");
    fs::create_dir(&stage)?;
    fs::set_permissions(&stage, Permissions::from_mode(0o700))?;
    let staged = stage.join("Krita.app");
    app(&installed, "1.0")?;
    app(&staged, "2.0")?;
    if matches!(scenario, Scenario::Committed) {
        fs::write(stage.join(".DS_Store"), b"\0\0\0\x01Bud1fixture")?;
    } else if matches!(scenario, Scenario::UnknownSibling) {
        fs::write(stage.join(".DS_Store"), b"user content")?;
    }
    let before = fingerprint(&installed)?;
    let next = fingerprint(&staged)?;
    let state = root.join("state.json");
    let journal = root.join("journal.json");
    let before_state = b"before";
    let next_state = b"next";
    let committed = !matches!(scenario, Scenario::Abandoned | Scenario::Rollback);
    write_private(
        &state,
        if committed {
            next_state.as_slice()
        } else {
            before_state.as_slice()
        },
        false,
    )?;
    let mut legacy = serde_json::json!({
        "before": before,
        "next": next,
        "staged": staged,
        "before_state": state_digest(before_state)?,
        "next_state": state_digest(next_state)?,
    });
    if !matches!(scenario, Scenario::Abandoned) {
        swap(&installed, &staged)?;
    }
    if matches!(scenario, Scenario::UnknownSibling | Scenario::ChangedApp) {
        fs::write(stage.join("unknown"), b"preserve")?;
    }
    if matches!(
        scenario,
        Scenario::PartialBundle | Scenario::RemovedStage | Scenario::ReplacedBundle | Scenario::ReplacedStage
    ) {
        let metadata = fs::metadata(&stage)?;
        legacy["cleanup"] = serde_json::json!({"device": metadata.dev(), "directory_inode": metadata.ino()});
    }
    write_private(&journal, &serde_json::to_vec(&legacy)?, false)?;
    match scenario {
        Scenario::ChangedApp => fs::write(installed.join("Contents/MacOS/krita"), b"changed")?,
        Scenario::PartialBundle => fs::remove_file(staged.join("Contents/Info.plist"))?,
        Scenario::RemovedStage => fs::remove_dir_all(&stage)?,
        Scenario::ReplacedBundle => {
            fs::rename(&staged, stage.join("original"))?;
            fs::create_dir(&staged)?;
            fs::write(staged.join("unknown"), b"preserve")?;
        }
        Scenario::ReplacedStage => {
            fs::rename(&stage, root.join("original-stage"))?;
            fs::create_dir(&stage)?;
            fs::set_permissions(&stage, Permissions::from_mode(0o700))?;
            fs::create_dir(&staged)?;
            fs::write(staged.join("unknown"), b"preserve")?;
        }
        _ => (),
    }
    if matches!(
        scenario,
        Scenario::ChangedApp | Scenario::ReplacedBundle | Scenario::ReplacedStage
    ) {
        assert!(recover_with_probe(&installed, &state, &journal, || Ok(false)).is_err());
        assert!(journal.is_file());
        assert!(staged.is_dir());
        if !matches!(scenario, Scenario::ChangedApp) {
            assert_eq!(fs::read(staged.join("unknown"))?, b"preserve");
        }
    } else {
        if matches!(scenario, Scenario::Rollback) {
            let error = recover_with_probe(&installed, &state, &journal, || Ok(true)).unwrap_err();
            assert!(error.to_string().contains("Close Krita"));
            assert!(journal.is_file());
            assert_eq!(fingerprint(&installed)?, next);
            assert_eq!(fingerprint(&staged)?, before);
        }
        recover_with_probe(&installed, &state, &journal, || Ok(false))?;
        assert!(!journal.exists());
        assert!(!staged.exists());
        assert_eq!(fingerprint(&installed)?, if committed { next } else { before });
        if !matches!(scenario, Scenario::UnknownSibling) {
            assert!(!stage.exists());
        }
    }
    if matches!(scenario, Scenario::UnknownSibling) {
        assert_eq!(fs::read(stage.join(".DS_Store"))?, b"user content");
    }
    if matches!(scenario, Scenario::UnknownSibling | Scenario::ChangedApp) {
        assert_eq!(fs::read(stage.join("unknown"))?, b"preserve");
    }
    Ok(())
}

#[test]
fn legacy_committed_journal_cleans_backup() -> Result<()> {
    fixture(Scenario::Committed)
}

#[test]
fn legacy_uncommitted_journals_restore_and_clean() -> Result<()> {
    fixture(Scenario::Abandoned)?;
    fixture(Scenario::Rollback)
}

#[test]
fn cleanup_preserves_unknown_siblings() -> Result<()> {
    fixture(Scenario::UnknownSibling)
}

#[test]
fn mismatched_app_preserves_stage_and_journal() -> Result<()> {
    fixture(Scenario::ChangedApp)
}

#[test]
fn cleanup_restarts_after_partial_or_completed_deletion() -> Result<()> {
    fixture(Scenario::PartialBundle)?;
    fixture(Scenario::RemovedStage)
}

#[test]
fn cleanup_rejects_replaced_bundle_or_stage() -> Result<()> {
    fixture(Scenario::ReplacedBundle)?;
    fixture(Scenario::ReplacedStage)
}

#[test]
fn journal_creation_conflict_does_not_leave_an_unowned_stage() -> Result<()> {
    let root = tempfile::tempdir()?;
    let stage = tempfile::tempdir_in(root.path())?;
    let path = stage.path().to_path_buf();
    let journal = root.path().join("pending");
    fs::write(&journal, b"earlier transaction")?;
    assert!(create_journal(&journal, b"new", stage).is_err());
    assert!(!path.exists());
    assert_eq!(fs::read(journal)?, b"earlier transaction");
    Ok(())
}
