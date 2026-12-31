//! Explicit, offline evidence for a single clean Gradle build. No Gradle
//! invocation, project code, automatic discovery of cached reports or fetches.
use super::{Revision, dependencies, eligible, read_regular};
use crate::maintenance::gradle::{WRAPPER, rewrite_report, rewrite_wrapper};
use color_eyre::eyre::{ContextCompat, Result, ensure};
use std::{
    collections::BTreeMap,
    fs,
    path::{Path, PathBuf},
};

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(crate) struct GradleReview {
    head: String,
    report: Option<PathBuf>,
    nightly: Option<PathBuf>,
}

impl GradleReview {
    pub(super) fn selects(&self, path: &str) -> bool {
        eligible(path)
            && ((self.report.is_some() && dependencies::gradle_source(Path::new(path)))
                || (self.nightly.is_some() && path == WRAPPER))
    }

    pub(super) fn propose(
        &self,
        head: &str,
        dir: &Path,
        mut files: BTreeMap<PathBuf, String>,
        mut evidence: impl FnMut(&Path, u64) -> Result<Vec<u8>>,
    ) -> Result<()> {
        ensure!(
            Revision::full(&self.head)?.matches(Revision::full(head)?),
            "Gradle review targets a different commit"
        );
        ensure!(
            self.report.is_some() || self.nightly.is_some(),
            "Specify Gradle review evidence"
        );
        let wrapper = dir.join(WRAPPER);
        let prior = files.remove(&wrapper);
        if let Some(path) = &self.report {
            ensure!(
                [
                    "build.gradle",
                    "build.gradle.kts",
                    "settings.gradle",
                    "settings.gradle.kts"
                ]
                .iter()
                .any(|name| files.contains_key(&dir.join(name))),
                "Gradle report requires a tracked root build"
            );
            ensure!(
                !files.keys().any(|file| file.parent() != Some(dir)
                    && matches!(dependencies::name(file), "settings.gradle" | "settings.gradle.kts")),
                "A single Gradle report cannot cover nested builds"
            );
            let report = evidence(path, 8 * 1024 * 1024)?;
            let notes = rewrite_report(&report, &mut files, false)?;
            ensure!(notes.is_empty(), "Gradle report includes ambiguous declarations");
        }
        if let Some(path) = &self.nightly {
            let old = prior.context("Missing tracked wrapper properties")?;
            let metadata = evidence(path, 256 * 1024)?;
            files.insert(wrapper, rewrite_wrapper(&old, &metadata)?);
        }
        for (path, updated) in files {
            crate::ctrlc::check()?;
            let original = read_regular(&path, crate::project_cache::MAX_DEPENDENCY_BYTES)?;
            if original != updated.as_bytes() {
                ensure!(
                    !studio_core::diagnostics::sensitive(&updated),
                    "Refusing a Gradle patch with sensitive fields"
                );
                fs::write(path, updated)?;
            }
        }
        Ok(())
    }
}
