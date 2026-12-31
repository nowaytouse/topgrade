//! Parse only complete distribution metadata. Python discovery and execution
//! are local to the caller and are never triggered by inventory inspection.
use crate::normalize_pip_id;
use anyhow::{Context, Result, ensure};
use serde::Deserialize;
use std::collections::BTreeSet;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Distribution {
    name: String,
    version: String,
    #[serde(default)]
    editable_project_location: Option<String>,
}
fn distributions(text: &str) -> Result<Vec<Distribution>> {
    ensure!(
        text.len() <= studio_core::MAX_INPUT_BYTES as usize && !text.contains('\u{fffd}'),
        "Incomplete Pip metadata"
    );
    let mut entries: Vec<Distribution> =
        studio_core::json::decode(text.as_bytes()).context("Invalid complete pip list JSON")?;
    ensure!(entries.len() <= 16384, "Pip metadata list is too large");
    let mut names = BTreeSet::new();
    for entry in &mut entries {
        let name =
            normalize_pip_id(&entry.name).context("Invalid distribution name in Pip metadata")?;
        ensure!(
            names.insert(name.clone()),
            "Duplicate normalized distribution in Pip metadata"
        );
        ensure!(
            !entry.version.is_empty()
                && entry.version.len() <= 128
                && !entry.version.chars().any(char::is_control),
            "Invalid distribution version in Pip metadata"
        );
        if let Some(path) = &entry.editable_project_location {
            ensure!(
                !path.is_empty() && !path.contains('\0'),
                "Invalid editable distribution metadata"
            );
        }
        entry.name = name;
    }
    Ok(entries)
}
pub(crate) fn listed(text: &str, requested: &str) -> Result<bool> {
    let entries = distributions(text)?;
    for entry in &entries {
        ensure!(
            entry.name != requested || entry.editable_project_location.is_none(),
            "Requested Pip distribution is editable in a project; no installation or project change was attempted"
        );
    }
    Ok(entries.iter().any(|entry| entry.name == requested))
}
#[cfg(any(windows, test))]
pub(crate) fn inventory_packages(text: &str) -> Result<Vec<crate::backup::Package>> {
    distributions(text)?
        .into_iter()
        .map(|entry| {
            ensure!(
                entry.editable_project_location.is_none(),
                "Editable project distributions cannot be captured as restorable package identities"
            );
            ensure!(
                crate::backup::valid_version(&entry.version),
                "Unsupported distribution version"
            );
            Ok(crate::backup::Package {
                name: entry.name,
                version: entry.version,
            })
        })
        .collect()
}
