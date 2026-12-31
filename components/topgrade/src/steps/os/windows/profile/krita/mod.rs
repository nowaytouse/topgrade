//! Native Windows counterpart of nowaytouse/krita-plugins v0.2.0 and the
//! brush catalog at 588a97b82c4a84682f962cd9b3a4a6ffb921f6eb (GPL-3.0).
use super::{
    creative::{krita_closed, krita_running, plain, verified_krita},
    env_path, field, sha,
};
use color_eyre::eyre::{ContextCompat, Result, bail, ensure};
use remote::Remote;
use semver::Version;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    path::{Path, PathBuf},
};
use transaction::{Change, exists, stamp};

mod archive;
mod brushes;
mod remote;
mod shared;
#[cfg(test)]
mod tests;
mod transaction;

type Map = BTreeMap<String, String>;
const PENDING: &str = "pending-update";
const RECORD: &str = "installed.json";
const MODULES: [&str; 8] = [
    "ai_diffusion",
    "blender_layer2",
    "brush_variants",
    "comics_preview_docker",
    "krita-redesign",
    "pigment_o",
    "shortcut_composer",
    "timer_watch",
];

#[derive(Serialize, Deserialize, Clone, PartialEq)]
struct Plugin {
    zip: String,
    files: String,
    version: String,
}

#[derive(Default, Serialize, Deserialize, Clone, PartialEq)]
struct Receipt {
    version: Option<String>,
    plugins: BTreeMap<String, Plugin>,
    brushes: Map,
    incoming: Map,
}

#[derive(Default)]
struct Plan {
    changes: Vec<Change>,
    current: usize,
    local: usize,
    manual: usize,
    updates: Vec<String>,
}
fn digest(bytes: &[u8]) -> String {
    format!("{:x}", Sha256::digest(bytes))
}

// Match the Mac catalog's sorted json.dumps(..., ensure_ascii=True), including
// whitespace and escaped surrogate pairs. Values are lower-case SHA-256 hex.
fn fingerprint(entries: &Map) -> String {
    let mut body = String::from("{");
    for (i, (name, hash)) in entries.iter().enumerate() {
        if i > 0 {
            body.push_str(", ");
        }
        for ch in json!(name).to_string().chars() {
            if (' '..='~').contains(&ch) {
                body.push(ch)
            } else {
                for u in ch.encode_utf16(&mut [0; 2]) {
                    body.push_str(&format!("\\u{u:04x}"));
                }
            }
        }
        body.push_str(&format!(": \"{hash}\""));
    }
    body.push('}');
    digest(body.as_bytes())
}
fn plugin_files(folder: &Path) -> Result<String> {
    let mut entries = transaction::files(folder)?;
    let desktop = folder.with_extension("desktop");
    plain(&desktop)?;
    entries.insert("/desktop".into(), sha(&desktop)?);
    Ok(fingerprint(&entries))
}

fn prepare_plugins(root: &Path, remote: &Remote, next: &mut Receipt, work: &Path, plan: &mut Plan) -> Result<()> {
    let folder = root.join("pykrita");
    if !exists(&folder)? {
        return Ok(());
    }
    for name in MODULES {
        let path = folder.join(name);
        if !exists(&path)? {
            continue;
        }
        let zip = format!("{name}-fork.zip");
        let previous = next.plugins.get(name);
        let Some(hash) = remote.hashes.get(&zip) else {
            ensure!(previous.is_none(), "Previously published plugin missing: {name}");
            plan.local += 1;
            continue;
        };
        if !exists(&path.with_extension("desktop"))? {
            plan.local += 1;
            continue;
        }
        let current = plugin_files(&path)?;
        if let Some(old) = previous {
            if old.files != current {
                plan.local += 1;
                continue;
            }
            if &old.zip == hash {
                next.plugins.get_mut(name).unwrap().version = remote.version.to_string();
                plan.current += 1;
                continue;
            }
            ensure!(
                remote.version > Version::parse(&old.version)?,
                "Refusing same-tag plugin replacement: {name}"
            );
        }
        let package = work.join(&zip);
        println!("Verifying {name} v{}", remote.version);
        remote.plugin(&zip, &package)?;
        archive::unpack(&package, name, work)?;
        let new = work.join(name);
        let expected = plugin_files(&new)?;
        if expected == current {
            plan.current += 1;
        } else if previous.is_some() {
            let old_dir = stamp(&path)?;
            let old_file = stamp(&path.with_extension("desktop"))?;
            ensure!(plugin_files(&path)? == current, "Plugin changed during staging");
            plan.changes
                .push(Change::new(path.clone(), new.clone(), Some(old_dir))?);
            plan.changes.push(Change::new(
                path.with_extension("desktop"),
                new.with_extension("desktop"),
                Some(old_file),
            )?);
            plan.updates.push(name.to_owned());
        } else {
            plan.local += 1;
            continue;
        }
        next.plugins.insert(
            name.to_owned(),
            Plugin {
                files: expected,
                zip: hash.clone(),
                version: remote.version.to_string(),
            },
        );
    }
    Ok(())
}

pub(super) fn run(check: bool) -> Result<Value> {
    let parent = env_path("APPDATA")?;
    plain(&parent)?;
    let root = parent.join("krita");
    ensure!(exists(&root)? && root.is_dir(), "Krita resource folder not found");
    let rc = env_path("LOCALAPPDATA")?.join("kritarc");
    if exists(&rc)? {
        let text = String::from_utf8(crate::input::read_regular(&rc, 16 << 20)?)?;
        if let Some(dir) = text
            .lines()
            .find_map(|line| line.strip_prefix("ResourceDirectory="))
            .filter(|s| !s.is_empty())
        {
            ensure!(
                fs::canonicalize(dir)? == fs::canonicalize(&root)?,
                "Custom Krita resource path; refusing to update another library"
            );
        }
    }
    let state = parent.join("krita-plugin-maintenance");
    if !exists(&state)? && !check {
        fs::create_dir(&state)?
    }
    ensure!(
        !exists(&state.join(PENDING))?,
        "Interrupted Krita update; inspect pending-update before proceeding"
    );
    let record = state.join(RECORD);
    let old = exists(&record)?
        .then(|| crate::input::read_regular(&record, 64 << 20))
        .transpose()?;
    let original: Receipt = old
        .as_deref()
        .map(crate::strict_json::decode)
        .transpose()?
        .unwrap_or_default();
    let work = if check {
        tempfile::tempdir()?
    } else {
        tempfile::tempdir_in(&state)?
    };
    let remote = Remote::fetch()?;
    if let Some(v) = &original.version {
        ensure!(
            remote.version >= Version::parse(v)?,
            "Refusing an older Krita fork release"
        );
    }
    let mut next = original.clone();
    let mut plan = Plan::default();
    prepare_plugins(&root, &remote, &mut next, work.path(), &mut plan)?;
    next.version = Some(remote.version.to_string());
    brushes::prepare(&root, &state, &remote, &mut next, work.path(), &mut plan)?;
    let pending = !plan.changes.is_empty();
    let open = krita_running()?;
    if !open {
        shared::verify(&root)?;
    }
    let mut status = if pending { "Available" } else { "Current" };
    if !check && (next != original || pending) && !(open && pending) {
        let path = work.path().join(RECORD);
        super::write_report(&path, &serde_json::to_value(&next)?)?;
        plan.changes
            .push(Change::new(record.clone(), path, old.as_deref().map(digest))?);
        let outcome = transaction::apply(
            &state,
            &plan.changes,
            || {
                if pending {
                    krita_closed()?;
                }
                Ok(())
            },
            || {
                ensure!(
                    crate::strict_json::decode::<Receipt>(&crate::input::read_regular(&record, 64 << 20)?)? == next,
                    "Krita receipt mismatch"
                );
                if pending {
                    shared::verify(&root)?;
                }
                Ok(())
            },
        );
        if let Err(error) = outcome {
            if state.join(PENDING).symlink_metadata().is_ok()
                || plan.changes.iter().any(|change| change.check().is_err())
            {
                let path = work.keep();
                return Err(error.wrap_err(format!("Krita stage retained for review in {}", path.display())));
            }
            return Err(error);
        }
        if pending {
            status = "Updated";
        }
    }
    println!(
        "Krita forks v{}: {} verified, {} pending/applied, {} locally modified, {} manual/untracked",
        remote.version,
        plan.current,
        plan.updates.len(),
        plan.local,
        plan.manual
    );
    let mut result = json!({
        "status": status,
        "release": remote.version.to_string(),
        "catalog": remote.revision,
        "current": plan.current,
        "updates": plan.updates,
        "manual": plan.manual,
        "local": plan.local,
        "krita_running": open
    });
    if pending && open && !check {
        result["status"] = json!("Partial");
        result["reason"] = json!("Close Krita and rerun to apply verified updates");
    }
    Ok(result)
}
