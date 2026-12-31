use super::*;
use archive::{Files, LINKS, MANIFEST, MIME, ORIGINAL};
use tempfile::tempdir;

fn bundle(items: &[(&str, &str)]) -> Files {
    let mut xml = String::from(
        r#"<m:manifest xmlns:m="urn:oasis:names:tc:opendocument:xmlns:manifest:1.0"><m:file-entry m:full-path="/"/>"#,
    );
    let mut out = Files::from([("mimetype".into(), MIME.to_vec())]);
    for (key, data) in items {
        let md5 = md5::compute(data.as_bytes());
        xml.push_str(&format!(
            r#"<m:file-entry m:full-path="{key}" m:md5sum="{md5:x}"><m:tags><m:tag>art</m:tag></m:tags></m:file-entry>"#
        ));
        out.insert((*key).to_string(), data.as_bytes().to_vec());
    }
    xml.push_str("</m:manifest>");
    out.insert(MANIFEST.into(), xml.into_bytes());
    out
}

#[test]
fn mac_fingerprint_includes_escaped_surrogates() {
    let map = Map::from([("中文/🖋.kpp".into(), "aa".into()), ("a".into(), "bb".into())]);
    assert_eq!(
        fingerprint(&map),
        "cde44eee07076dd1ddccdeda5f857a390f023d2a09c9228a22761610ec67728e"
    );
}
#[test]
fn windows_archive_boundaries() {
    for input in [
        "/root",
        "../abc",
        "brushes/../x",
        "C:/bad",
        "x\\y",
        "x:stream",
        "nul.py",
        "COM1",
        "lpt2.zip",
        "a/b. ",
        "x//b",
    ] {
        assert!(!archive::safe(input), "{input}");
    }
    assert!(archive::safe("brushes/示例.gbr"));
}
#[test]
fn publisher_hashes_belong_to_one_attachment() -> Result<()> {
    let row = format!(
        r#"<li class="a"><a href="/nowaytouse/krita-plugins/releases/download/v1.0.0/foo-fork.zip">x</a><span>sha256:{}</span></li>"#,
        "a".repeat(64)
    );
    let map = remote::parse_assets("v1.0.0", &row)?;
    assert_eq!(map["foo-fork.zip"], "a".repeat(64));
    assert!(remote::parse_assets("v1.0.0", &row.repeat(2)).is_err());
    assert!(remote::parse_assets("v1.0.1", &row)?.is_empty());
    Ok(())
}
#[test]
fn plugin_metadata_and_local_edits_are_checked() -> Result<()> {
    use std::io::Write;
    let tmp = tempdir()?;
    let path = tmp.path().join("test.zip");
    let mut z = zip::ZipWriter::new(fs::File::create(&path)?);
    for (key, data) in [
        ("ORIGIN.txt", "Channel: fork\n"),
        ("ink.desktop", "[Desktop Entry]\nX-KDE-Library=ink\n"),
        ("ink/__init__.py", "# test"),
    ] {
        z.start_file(key, zip::write::SimpleFileOptions::default())?;
        z.write_all(data.as_bytes())?;
    }
    z.finish()?;
    let out = tmp.path().join("test");
    archive::unpack(&path, "ink", &out)?;
    assert!(archive::unpack(&path, "other", &tmp.path().join("wrong")).is_err());
    let folder = out.join("ink");
    let old = plugin_files(&folder)?;
    fs::create_dir(folder.join("__pycache__"))?;
    fs::write(folder.join("__pycache__/ignored.pyc"), b"compiled")?;
    assert_eq!(old, plugin_files(&folder)?);
    fs::write(out.join("ink.desktop"), b"local")?;
    assert_ne!(old, plugin_files(&folder)?);
    Ok(())
}
#[test]
fn replacements_are_additive_and_tags_are_preserved() -> Result<()> {
    let old = bundle(&[("paintoppresets/a.kpp", "a")]);
    let next = bundle(&[("paintoppresets/a.kpp", "a"), ("brushes/b.gbr", "b")]);
    archive::validate(&old, &next)?;
    for mut bad in [
        bundle(&[]),
        bundle(&[("paintoppresets/a.kpp", "changed")]),
        next.clone(),
    ] {
        if bad == next {
            bad.insert("brushes/b.gbr".into(), b"tampered".to_vec());
        }
        assert!(archive::validate(&old, &bad).is_err());
    }
    let mut changed = next.clone();
    changed.insert(
        MANIFEST.into(),
        String::from_utf8(next[MANIFEST].clone())?
            .replace(">art<", ">other<")
            .into_bytes(),
    );
    assert!(archive::validate(&old, &changed).is_err());
    let mut injected = next.clone();
    injected.insert("tools/helper.PY".into(), vec![]);
    assert!(archive::validate(&old, &injected).is_err());
    Ok(())
}
#[test]
fn shared_bundle_round_trip_and_corruption() -> Result<()> {
    let mut pool = bundle(&[("brushes/old.gbr", "tip"), ("brushes/orphan.gbr", "unused")]);
    let old = bundle(&[("paintoppresets/a.kpp", "a"), ("brushes/old.gbr", "tip")]);
    let mut prior = bundle(&[("paintoppresets/a.kpp", "a")]);
    prior.insert(ORIGINAL.into(), old[MANIFEST].clone());
    prior.insert(
        LINKS.into(),
        serde_json::to_vec(&json!({"brushes/old.gbr":digest(b"tip")}))?,
    );
    assert_eq!(shared::restore(&prior, Some(&pool))?, old);
    let new = bundle(&[
        ("paintoppresets/a.kpp", "a"),
        ("brushes/old.gbr", "tip"),
        ("brushes/extra.gbr", "extra"),
    ]);
    let updated = shared::rebuild(&prior, &new, &mut pool)?;
    assert!(!updated.contains_key("brushes/extra.gbr"));
    assert_eq!(pool["brushes/orphan.gbr"], b"unused");
    assert_eq!(shared::restore(&updated, Some(&pool))?, new);
    pool.insert("brushes/old.gbr".into(), vec![]);
    assert!(shared::restore(&updated, Some(&pool)).is_err());
    Ok(())
}
#[test]
fn reject_collisions_in_other_packs_and_nested_loose_files() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let added = BTreeSet::from([("brushes".into(), "tip.gbr".into())]);
    brushes::check_collisions(root, &added)?;
    fs::create_dir_all(root.join("brushes/nested"))?;
    fs::write(root.join("brushes/nested/TIP.gbr"), "test")?;
    assert!(brushes::check_collisions(root, &added).is_err());
    fs::remove_file(root.join("brushes/nested/TIP.gbr"))?;
    archive::write(&root.join("other.bundle"), &bundle(&[("brushes/tip.gbr", "existing")]))?;
    assert!(brushes::check_collisions(root, &added).is_err());
    Ok(())
}
#[test]
fn rollback_restores_directory_and_removes_first_receipt() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let dest = root.join("plugin");
    let staged = root.join("new");
    fs::create_dir(&dest)?;
    fs::create_dir(&staged)?;
    fs::write(dest.join("data"), "before")?;
    fs::write(staged.join("data"), "after")?;
    let record = root.join(RECORD);
    let new_record = root.join("receipt");
    fs::write(&new_record, "{}")?;
    let changes = [
        Change::new(dest.clone(), staged, Some(stamp(&dest)?))?,
        Change::new(record.clone(), new_record, None)?,
    ];
    assert!(transaction::apply(root, &changes, || Ok(()), || bail!("readback fault")).is_err());
    assert_eq!(fs::read(dest.join("data"))?, b"before");
    assert!(!record.exists() && !root.join(PENDING).exists());
    transaction::apply(root, &changes, || Ok(()), || Ok(()))?;
    assert_eq!(fs::read(dest.join("data"))?, b"after");
    assert!(record.exists());
    Ok(())
}
#[test]
fn stale_plan_and_pending_journal_block_writes() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let path = root.join("installed");
    let other = root.join("new");
    fs::write(&path, "one")?;
    fs::write(&other, "two")?;
    let changes = [Change::new(path.clone(), other, Some(stamp(&path)?))?];
    fs::create_dir(root.join(PENDING))?;
    assert!(transaction::apply(root, &changes, || Ok(()), || Ok(())).is_err());
    fs::remove_dir(root.join(PENDING))?;
    fs::write(&path, "local")?;
    assert!(transaction::apply(root, &changes, || Ok(()), || Ok(())).is_err());
    assert_eq!(fs::read(path)?, b"local");
    Ok(())
}

fn offline_remote() -> Result<Remote> {
    Ok(Remote {
        client: reqwest::blocking::Client::builder().https_only(true).build()?,
        version: Version::new(1, 0, 0),
        hashes: Map::new(),
        revision: "fixture".into(),
        catalog: BTreeMap::new(),
    })
}

#[test]
fn source_changes_are_never_followed() -> Result<()> {
    let catalog: BTreeMap<String, Value> = serde_json::from_str(include_str!("sources.json"))?;
    for (name, item) in &catalog {
        assert!(archive::safe(name));
        if item["kind"] == "shipped" {
            continue;
        }
        brushes::trusted(&catalog, name, item)?;
        let mut other = item.clone();
        other["url"] = json!("https://example.invalid/");
        assert!(brushes::trusted(&catalog, name, &other).is_err());
    }
    Ok(())
}

#[test]
fn manual_inbox_only_updates_existing_resources_once() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path().join("krita");
    let state = tmp.path().join("state");
    let inbox = state.join("incoming");
    fs::create_dir(&root)?;
    fs::create_dir_all(&inbox)?;
    let path = root.join("ink.bundle");
    let old = bundle(&[("paintoppresets/ink.kpp", "stroke")]);
    let new = bundle(&[("paintoppresets/ink.kpp", "stroke"), ("brushes/nib.gbr", "tip")]);
    archive::write(&path, &old)?;
    archive::write(&inbox.join("ink.bundle"), &new)?;
    archive::write(&inbox.join("uninstalled.bundle"), &new)?;
    let mut receipt = Receipt::default();
    let mut plan = Plan::default();
    let remote = offline_remote()?;
    let staged = tempfile::tempdir_in(&state)?;
    brushes::prepare(&root, &state, &remote, &mut receipt, staged.path(), &mut plan)?;
    assert_eq!(plan.updates, ["ink.bundle"]);
    assert_eq!(archive::load(&path)?, old);
    transaction::apply(&state, &plan.changes, || Ok(()), || Ok(()))?;
    assert_eq!(archive::load(&path)?, new);
    assert!(!root.join("uninstalled.bundle").exists());
    let mut retry = Plan::default();
    brushes::prepare(
        &root,
        &state,
        &remote,
        &mut receipt,
        tempfile::tempdir_in(&state)?.path(),
        &mut retry,
    )?;
    assert!(retry.changes.is_empty());
    Ok(())
}

#[test]
fn preserve_local_plugins_and_fail_closed_for_reissued_tags() -> Result<()> {
    let tmp = tempdir()?;
    let folder = tmp.path().join("pykrita/pigment_o");
    fs::create_dir_all(&folder)?;
    fs::write(folder.join("__init__.py"), "local")?;
    fs::write(folder.with_extension("desktop"), "metadata")?;
    let mut remote = offline_remote()?;
    remote.hashes.insert("pigment_o-fork.zip".into(), "b".repeat(64));
    let mut receipt = Receipt::default();
    receipt.plugins.insert(
        "pigment_o".into(),
        Plugin {
            files: "custom".into(),
            zip: "a".repeat(64),
            version: "1.0.0".into(),
        },
    );
    let mut plan = Plan::default();
    prepare_plugins(tmp.path(), &remote, &mut receipt, tmp.path(), &mut plan)?;
    assert_eq!(plan.local, 1);
    assert!(plan.changes.is_empty());
    receipt.plugins.get_mut("pigment_o").unwrap().files = plugin_files(&folder)?;
    let err = prepare_plugins(tmp.path(), &remote, &mut receipt, tmp.path(), &mut plan).unwrap_err();
    assert!(err.to_string().contains("same-tag"));
    remote.hashes.clear();
    let err = prepare_plugins(tmp.path(), &remote, &mut receipt, tmp.path(), &mut plan).unwrap_err();
    assert!(err.to_string().contains("missing"));
    Ok(())
}
#[test]
fn opening_krita_mid_transaction_restores_all_originals() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let mut changes = Vec::new();
    for name in ["a", "b"] {
        let path = root.join(name);
        let new = path.with_extension("new");
        fs::write(&path, "before")?;
        fs::write(&new, "after")?;
        changes.push(Change::new(path.clone(), new, Some(stamp(&path)?))?);
    }
    let guard = || {
        ensure!(fs::read(root.join("a"))? == b"before", "Krita started");
        Ok(())
    };
    assert!(transaction::apply(root, &changes, guard, || Ok(())).is_err());
    for name in ["a", "b"] {
        assert_eq!(fs::read(root.join(name))?, b"before");
    }
    Ok(())
}

#[test]
fn last_moment_edits_and_occupied_backup_slots_never_get_overwritten() -> Result<()> {
    for which in [
        "original",
        "stage",
        "backup",
        "extra",
        "staging-slot",
        "verified",
        "changed-backup",
    ] {
        let tmp = tempdir()?;
        let root = tmp.path();
        let original = root.join("plugin");
        let stage = root.join("candidate");
        let pending = root.join(PENDING);
        let backup = pending.join("0");
        let extra = pending.join("other");
        fs::write(&original, b"old")?;
        fs::write(&stage, b"new")?;
        let changes = [Change::new(original.clone(), stage.clone(), Some(stamp(&original)?))?];
        let guard = || {
            match which {
                "original" => fs::write(&original, b"user")?,
                "stage" => fs::write(&stage, b"user")?,
                "backup" => fs::write(&backup, b"user")?,
                "extra" => fs::write(&extra, b"user")?,
                _ => {}
            }
            Ok(())
        };
        let verify = || {
            match which {
                "staging-slot" => fs::write(&stage, b"user")?,
                "verified" => fs::write(&original, b"user")?,
                "changed-backup" => fs::write(&backup, b"user")?,
                _ => {}
            }
            Ok(())
        };
        assert!(transaction::apply(root, &changes, guard, verify).is_err(), "{which}");
        let file = match which {
            "original" | "verified" => &original,
            "stage" | "staging-slot" => &stage,
            "backup" | "changed-backup" => &backup,
            "extra" => &extra,
            _ => unreachable!(),
        };
        assert_eq!(fs::read(file)?, b"user", "{which}");
        if !matches!(which, "original" | "stage") {
            assert!(pending.join("journal.json").is_file(), "{which}");
        }
        if matches!(which, "stage" | "backup") {
            assert_eq!(fs::read(original)?, b"old");
        }
    }
    Ok(())
}

#[test]
fn catalog_exclusions_do_not_hide_transaction_changes() -> Result<()> {
    let tmp = tempdir()?;
    let root = tmp.path();
    let original = root.join("blender_layer2");
    let stage = root.join("new");
    fs::create_dir(&original)?;
    fs::create_dir(&stage)?;
    fs::write(original.join("blender_layer2.action"), "old")?;
    fs::write(stage.join("data"), "new")?;
    let old = stamp(&original)?;
    let changes = [Change::new(original.clone(), stage, Some(old.clone()))?];
    let guard = || {
        fs::create_dir(original.join("empty"))?;
        Ok(())
    };
    assert!(transaction::apply(root, &changes, guard, || Ok(())).is_err());
    assert!(original.join("empty").is_dir());
    fs::remove_dir(original.join("empty"))?;
    assert_eq!(stamp(&original)?, old);
    let after = || {
        let backup = root.join(PENDING).join("0");
        fs::create_dir(backup.join("__pycache__"))?;
        fs::write(backup.join("__pycache__/extra.pyc"), b"keep")?;
        Ok(())
    };
    assert!(transaction::apply(root, &changes, || Ok(()), after).is_err());
    let backup = root.join(PENDING).join("0");
    assert_eq!(fs::read(backup.join("__pycache__/extra.pyc"))?, b"keep");
    assert_eq!(fs::read(backup.join("blender_layer2.action"))?, b"old");
    Ok(())
}
