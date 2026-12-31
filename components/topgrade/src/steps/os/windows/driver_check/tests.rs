use super::*;

fn fake(id: &str, parent: &str) -> Device {
    Device {
        id: id.into(),
        parent: parent.into(),
        name: "test device".into(),
        provider: "Vendor".into(),
        inf: "input.inf".into(),
        matching: "usage".into(),
        version: "1.0".into(),
        ..Default::default()
    }
}

#[test]
fn touchpad_walk_does_not_depend_on_friendly_names_or_a_specific_vendor() {
    let mut devices = [
        fake(r"HID\TEST\A", r"acpi\bridge\b"),
        fake(r"ACPI\BRIDGE\B", r"PCI\BUS\C"),
        fake(r"PCI\BUS\C", r"PCI\ROOT\D"),
        fake(r"PCI\ROOT\D", ""),
    ];
    assert!(touchpad_chain(&devices).is_empty());
    devices[0].matching = "hid_device_up:000d_u:0005".into();
    let found = touchpad_chain(&devices);
    assert_eq!(found.len(), 3);
    assert!(found.contains(devices[2].id.as_str()));
    devices[1].parent = devices[0].id.clone();
    assert_eq!(touchpad_chain(&devices).len(), 2);
}

#[test]
fn baseline_requires_exact_unambiguous_keys_and_matching_parents() {
    let devices = [fake(r"HID\INPUT\A", r"ACPI\CTRL\B"), fake(r"ACPI\CTRL\B", "")];
    assert!(unique(&devices, r"HID\IN").is_none());
    assert!(unique(&[fake(r"HID\INPUT\A", ""), fake(r"HID\INPUT\B", "")], r"HID\INPUT").is_none());
    let d = unique(&devices, r"hid\input").unwrap();
    let mut w = Watch {
        label: "input".into(),
        key: r"HID\INPUT".into(),
        version: "0.9".into(),
        parent: Some(r"ACPI\CTRL".into()),
        inf: "INPUT.INF".into(),
        provider: "Vendor".into(),
        matching: "usage".into(),
        sha: "0".repeat(64),
        require_ignore: false,
    };
    let mut r = Report::default();
    compare(d, &w, &devices, &mut r);
    assert_eq!(r.reviews, 0);
    w.provider = "Other".into();
    w.matching = "different".into();
    w.parent = Some(r"ACPI\OTHER".into());
    compare(d, &w, &devices, &mut r);
    assert_eq!(r.reviews, 3);
}

#[test]
fn strict_backup_paths_and_digest() {
    let temp = tempfile::tempdir().unwrap();
    let root = temp.path().canonicalize().unwrap();
    let file = root.join("sample.cat");
    fs::write(&file, b"sample").unwrap();
    let mut list = [Backup {
        file: "sample.cat".into(),
        hash: digest(&file).unwrap().to_ascii_uppercase(),
    }];
    let mut report = Report::default();
    check_backup(&root, &list, &mut report).unwrap();
    assert_eq!(report.reviews, 0);
    fs::write(&file, b"new").unwrap();
    check_backup(&root, &list, &mut report).unwrap();
    assert_eq!(report.reviews, 1);
    for invalid in [
        r"..\secret",
        r"C:\x",
        r"\\host\file",
        "file:stream",
        "nul.ini",
        "CONOUT$.txt",
        "COM².dll",
        "a?b",
    ] {
        list[0].file = invalid.into();
        assert!(check_backup(&root, &list, &mut report).is_err());
        assert!(!filename(invalid));
    }
}

#[test]
fn utf16_booster_settings_match_current_instance_only() {
    let mut report = Report::default();
    let ini = "\u{feff}[Drivers]\r\nAutoInst=0\r\n[IgnoreList]\r\n_X=HID\\INPUT\\A";
    let bytes: Vec<u8> = ini.encode_utf16().flat_map(u16::to_le_bytes).collect();
    let decoded = super::super::decode_text(&bytes);
    check_booster(&decoded, &[r"hid\input\a"], &mut report);
    assert_eq!(report.reviews, 0);
    check_booster(
        &decoded.replace("AutoInst=0", "AutoInst=1"),
        &[r"HID\INPUT\B"],
        &mut report,
    );
    assert_eq!(report.reviews, 2);
}

#[test]
fn disabled_is_informational_but_device_failure_requests_review() {
    let mut devices = [fake(r"ROOT\TEST\A", ""), fake(r"ROOT\TEST\B", "")];
    devices[0].problem = Some(22);
    devices[1].problem = Some(10);
    let mut report = Report::default();
    inspect(&devices, None, true, &mut report).unwrap();
    assert_eq!(report.reviews, 1);
    let text = report.lines.join("\n");
    assert!(text.contains("code 10") && text.contains("input.inf"));
    assert!(!text.contains("ROOT"));
}

#[test]
fn recreates_missing_report_directories_without_creating_a_baseline() {
    let root = tempfile::tempdir().unwrap();
    let dir = root.path().join("reports").join("driver check");
    let mut report = Report::default();
    report.info("verified".into());
    report.save(&dir).unwrap();
    assert_eq!(fs::read_to_string(dir.join("driver-check.txt")).unwrap(), "verified\n");
    assert_eq!(fs::read_dir(&dir).unwrap().count(), 1);
    assert!(report.save(Path::new("relative")).is_err());
    assert!(report.save(&dir.join("..").join("escape")).is_err());
    assert!(!root.path().join("reports/escape").exists());
    assert!(report.save(&dir.join("driver-check.txt")).is_err());
}

#[test]
fn rejects_empty_reference_and_replaces_only_the_latest_report() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("baseline.json");
    fs::write(&path, r#"{"checks":[]}"#).unwrap();
    assert!(load(&path).is_err());
    let mut r = Report::default();
    r.info("old".into());
    r.save(dir.path()).unwrap();
    r.lines.clear();
    r.info("new\n\u{1b}".into());
    r.save(dir.path()).unwrap();
    assert_eq!(
        fs::read_to_string(dir.path().join("driver-check.txt")).unwrap(),
        "new\n"
    );
    assert_eq!(fs::read_to_string(path).unwrap(), r#"{"checks":[]}"#);
}
