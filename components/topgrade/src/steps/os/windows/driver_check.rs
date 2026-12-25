//! Windows driver health, without installers, scripts, or localized command output.
mod native;
#[cfg(test)]
mod tests;

use color_eyre::eyre::{Context, Result, ensure};
use etcetera::base_strategy::BaseStrategy;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{
    collections::HashSet,
    fs,
    io::Write,
    path::{Component, Path},
};

use crate::{error::PartialStep, execution_context::ExecutionContext, terminal::print_separator};

#[derive(Default)]
struct Device {
    id: String,
    name: String,
    problem: Option<u32>,
    parent: String,
    provider: String,
    version: String,
    inf: String,
    matching: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Baseline {
    checks: Vec<Watch>,
    #[serde(default)]
    backup: Vec<Backup>,
    #[serde(default)]
    driver_booster: bool,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Backup {
    file: String,
    hash: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Watch {
    label: String,
    key: String,
    provider: String,
    inf: String,
    version: String,
    matching: String,
    sha: String,
    parent: Option<String>,
    #[serde(default)]
    require_ignore: bool,
}

#[derive(Default)]
struct Report {
    lines: Vec<String>,
    reviews: usize,
}

impl Report {
    fn info(&mut self, line: String) {
        self.lines.push(line.chars().filter(|c| !c.is_control()).collect());
    }
    fn review(&mut self, line: String) {
        self.reviews += 1;
        self.info(format!("[review] {line}"));
    }
    fn save(&self, dir: &Path) -> Result<()> {
        ensure!(
            dir.is_absolute() && !dir.components().any(|c| c == Component::ParentDir),
            "Expected an absolute driver report directory without parent traversal"
        );
        fs::create_dir_all(dir).wrap_err("Cannot create driver report directory")?;
        let mut tmp = tempfile::NamedTempFile::new_in(dir)?;
        writeln!(tmp, "{}", self.lines.join("\n"))?;
        tmp.as_file().sync_all()?;
        tmp.persist(dir.join("driver-check.txt"))?;
        Ok(())
    }
}

fn filename(s: &str) -> bool {
    !s.is_empty() && !s.contains(['/', '\\', ':']) && s != "." && s != ".."
}

fn digest(path: &Path) -> Result<String> {
    let mut h = Sha256::new();
    std::io::copy(&mut fs::File::open(path)?, &mut h)?;
    Ok(format!("{:x}", h.finalize()))
}

fn matches_key(id: &str, key: &str) -> bool {
    id.rsplit_once('\\')
        .is_some_and(|(prefix, _)| prefix.eq_ignore_ascii_case(key))
}

fn unique<'a>(devices: &'a [Device], key: &str) -> Option<&'a Device> {
    let mut found = devices.iter().filter(|d| matches_key(&d.id, key));
    let one = found.next()?;
    found.next().is_none().then_some(one)
}

fn load(path: &Path) -> Result<Baseline> {
    ensure!(path.is_absolute(), "Use an absolute driver baseline path");
    let text = fs::read_to_string(path).wrap_err("Cannot read driver baseline")?;
    let baseline: Baseline = serde_json::from_str(text.trim_start_matches('\u{feff}'))?;
    ensure!(!baseline.checks.is_empty(), "Empty driver baseline");
    let mut keys = HashSet::new();
    for watch in &baseline.checks {
        ensure!(
            keys.insert(watch.key.to_ascii_uppercase())
                && !watch.label.trim().is_empty()
                && !watch.key.trim().is_empty(),
            "Duplicate or invalid driver key"
        );
        ensure!(
            watch.sha.len() == 64 && watch.sha.bytes().all(|b| b.is_ascii_hexdigit()),
            "Invalid INF digest"
        );
        ensure!(
            !watch.require_ignore || baseline.driver_booster,
            "Ignore verification requires driver_booster"
        );
    }
    Ok(baseline)
}

fn check_backup(root: &Path, files: &[Backup], report: &mut Report) -> Result<()> {
    let mut verified = 0;
    for item in files {
        let path = Path::new(&item.file);
        ensure!(
            !item.file.contains(':')
                && path.components().all(|p| matches!(p, Component::Normal(_)))
                && !item.file.is_empty(),
            "Expected relative backup file under baseline directory"
        );
        let file = root.join(path);
        let valid = file.canonicalize().is_ok_and(|p| p.starts_with(root))
            && digest(&file).is_ok_and(|hash| hash.eq_ignore_ascii_case(&item.hash));
        if valid {
            verified += 1;
        } else {
            report.review(format!("Missing or changed backup: {}", item.file));
        }
    }
    if !files.is_empty() {
        report.info(format!("Backup SHA-256: {verified}/{}", files.len()));
    }
    Ok(())
}

fn check_booster(text: &str, ignored: &[&str], report: &mut Report) {
    let mut section = "";
    let mut auto = None;
    let mut entries = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.starts_with('[') {
            section = line;
        } else if let Some((key, value)) = line.split_once('=') {
            if section.eq_ignore_ascii_case("[Drivers]") && key.eq_ignore_ascii_case("AutoInst") {
                auto = Some(value.trim());
            }
            if section.eq_ignore_ascii_case("[IgnoreList]") && key.starts_with('_') {
                entries.push(value.trim());
            }
        }
    }
    if auto != Some("0") {
        report.review("Driver Booster auto-install enabled or unknown".into());
    }
    for id in ignored {
        if !entries.iter().any(|entry| entry.eq_ignore_ascii_case(id)) {
            report.review("Driver Booster ignored device changed or missing".into());
        }
    }
}

fn compare(d: &Device, watch: &Watch, devices: &[Device], report: &mut Report) {
    for (field, expected, current) in [
        ("provider", &watch.provider, &d.provider),
        ("INF", &watch.inf, &d.inf),
        ("matching ID", &watch.matching, &d.matching),
    ] {
        if !current.eq_ignore_ascii_case(expected) {
            report.review(format!("{}: {field} changed", watch.label));
        }
    }
    if d.version != watch.version {
        report.info(format!("{}: previous version {}", watch.label, watch.version));
    }
    if let Some(parent) = &watch.parent
        && !unique(devices, parent).is_some_and(|p| d.parent.eq_ignore_ascii_case(&p.id))
    {
        report.review(format!("{}: unexpected parent", watch.label));
    }
}

// A precision touchpad's standard HID usage is more reliable than a localized name.
fn touchpad_chain(devices: &[Device]) -> HashSet<&str> {
    let mut ids = HashSet::new();
    for d in devices
        .iter()
        .filter(|d| d.matching.eq_ignore_ascii_case("HID_DEVICE_UP:000D_U:0005"))
    {
        let mut current = d;
        for _ in 0..3 {
            if !ids.insert(current.id.as_str()) {
                break;
            }
            let Some(parent) = devices.iter().find(|p| p.id.eq_ignore_ascii_case(&current.parent)) else {
                break;
            };
            current = parent;
        }
    }
    ids
}

fn inspect(devices: &[Device], base: Option<&Baseline>, inventory: bool, report: &mut Report) -> Result<()> {
    let mut watched = touchpad_chain(devices);
    let mut ignored = Vec::new();
    let mut refs = std::collections::HashMap::new();
    if let Some(base) = base {
        for w in &base.checks {
            if let Some(d) = unique(devices, &w.key) {
                compare(d, w, devices, report);
                watched.insert(&d.id);
                refs.insert(d.id.as_str(), w);
                if w.require_ignore {
                    ignored.push(d.id.as_str());
                }
            } else {
                report.review(format!("{}: missing or ambiguous device", w.label));
            }
        }
        if base.driver_booster {
            let file = crate::WINDOWS_DIRS.config_dir().join("IObit/Driver Booster/Config.ini");
            if let Ok(bytes) = fs::read(file) {
                check_booster(&super::decode_text(&bytes), &ignored, report);
            } else {
                report.review("Cannot read optional Driver Booster settings".into());
            }
        }
    }
    let problems = devices.iter().filter(|d| d.problem.is_some()).count();
    report.info(format!(
        "{} devices present, {problems} with problem codes, {} tracked",
        devices.len(),
        watched.len()
    ));
    for d in devices {
        if let Some(code) = d.problem {
            if code == 22 {
                report.info(format!("Disabled: {} (code 22)", d.name));
            } else {
                report.review(format!("{}: device problem code {code}", d.name));
            }
        }
        let tracked = watched.contains(d.id.as_str());
        if tracked || (inventory && !d.inf.is_empty()) {
            report.info(format!("{} | {} | {} | {}", d.name, d.provider, d.inf, d.version));
        }
        if !tracked {
            continue;
        }
        if d.inf.is_empty() {
            report.review(format!("{}: missing driver INF", d.name));
            continue;
        }
        let (path, signed) = native::inf(&d.inf)?;
        if !signed {
            report.review(format!("{}: unable to verify INF signature", d.name));
        }
        if let Some(w) = refs.get(d.id.as_str())
            && !digest(&path)?.eq_ignore_ascii_case(&w.sha)
        {
            report.review(format!("{}: INF content changed", w.label));
        }
    }
    Ok(())
}

pub(crate) fn run(ctx: &ExecutionContext) -> Result<()> {
    print_separator("DriverCheck");
    let (online, baseline, dir) = ctx.config().driver_check_options();
    if ctx.run_type().dry() {
        println!("Would check present Windows devices (online: {online}); no driver installation.");
        return Ok(());
    }
    let mut report = Report::default();
    report.info(format!(
        "{} | {}",
        chrono::Local::now().to_rfc3339(),
        if online {
            "Windows Update search requested"
        } else {
            "local inspection"
        }
    ));
    let result = (|| -> Result<()> {
        let devices = native::devices()?;
        let base = baseline.map(load).transpose()?;
        inspect(
            &devices,
            base.as_ref(),
            ctx.config().driver_check_inventory(),
            &mut report,
        )?;
        if let (Some(path), Some(base)) = (baseline, base) {
            check_backup(
                &path.parent().expect("absolute file").canonicalize()?,
                &base.backup,
                &mut report,
            )?;
        }
        if online {
            let titles = native::candidates().wrap_err("Windows Update driver search incomplete")?;
            report.info(format!("{} driver candidates (information only)", titles.len()));
            for title in titles {
                report.info(format!("  {title}"));
            }
        }
        Ok(())
    })();
    if let Err(e) = &result {
        report.info(format!("Check incomplete: {e:#}"));
    }
    if result.is_ok() {
        report.info(format!("{} item(s) to review. No drivers changed.", report.reviews));
    }
    for line in &report.lines {
        println!("{line}");
    }
    if let Some(dir) = dir {
        report.save(dir).wrap_err("Cannot save driver report")?;
    }
    result?;
    if report.reviews > 0 {
        return Err(PartialStep(format!("{} driver checks need review; no changes made", report.reviews)).into());
    }
    Ok(())
}
