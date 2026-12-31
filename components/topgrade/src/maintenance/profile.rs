//! Explicit profile tasks share one report lifecycle. Each host chooses its
//! existing settings and lock scope. Never enumerate the user's projects.
#[cfg(windows)]
use crate::steps::os::windows::profile::automation;
use crate::{
    error::{DryRun, NoAutomaticRetry, PartialStep, TopgradeError},
    execution_context::ExecutionContext,
    executor::{Executor, ExecutorOutput},
    input::{exists, read_regular},
};
use color_eyre::eyre::{Context, ContextCompat, Result, ensure};
use serde_json::json;
use std::path::PathBuf;

#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
pub(crate) struct Settings {
    ai: Option<PathBuf>,
    ai_index: Option<String>,
    #[cfg(windows)]
    pub(crate) sqlite: Option<PathBuf>,
    #[cfg(windows)]
    pub(crate) vcvars: Option<PathBuf>,
    sqlite_source: Option<String>,
    rake_release: Option<PathBuf>,
    pub(super) projects: Vec<PathBuf>,
    pub(super) review_official_images: bool,
    pub(super) review_newer_image_tags: bool,
    pub(super) gradle_reviews: std::collections::BTreeMap<String, super::projects::GradleReview>,
    report_dir: Option<PathBuf>,
    check_only: bool,
}

pub(super) fn program(name: &str) -> Result<PathBuf> {
    #[cfg(target_os = "macos")]
    {
        crate::studio::resolve_tool(name)
    }
    #[cfg(not(target_os = "macos"))]
    {
        super::dependencies::find_tool(name)?.with_context(|| format!("Missing maintenance tool: {name}"))
    }
}

pub(crate) fn output(cmd: &mut Executor) -> Result<String> {
    output_with_input(cmd, None)
}

pub(super) fn output_with_input(cmd: &mut Executor, input: Option<std::fs::File>) -> Result<String> {
    // Git file inventories can exceed the default 1 MiB probe budget.
    // A long-running installer keeps its existing time policy.
    let ExecutorOutput::Wet(result) = cmd
        .limited_output(std::time::Duration::MAX, 32 * 1024 * 1024, input)
        .wrap_err_with(|| format!("Starting {:?}", cmd.get_program()))?
    else {
        return Err(DryRun().into());
    };
    if !result.status.success() {
        return Err(TopgradeError::ProcessFailedWithOutput(
            cmd.get_program(),
            result.status,
            crate::command::describe_output(&result),
        )
        .into());
    }
    Ok(String::from_utf8(result.stdout)?.trim().to_owned())
}

/// A fixed recovery outcome can be saved without persisting subprocess output.
#[derive(Debug, thiserror::Error)]
#[error("{0}")]
pub(crate) struct Recovery(pub(crate) &'static str);

/// Keep the status but never copy raw child diagnostics into a saved report.
pub(crate) fn failure(error: &color_eyre::eyre::Report) -> String {
    if let Some(recovery) = error.downcast_ref::<Recovery>() {
        return recovery.to_string();
    }
    match error.downcast_ref::<TopgradeError>() {
        Some(TopgradeError::ProcessFailedWithOutput(_, status, _) | TopgradeError::ProcessFailed(_, status)) => {
            format!("Maintenance subprocess failed ({status})")
        }
        _ => studio_core::diagnostics::text(&error.to_string()).to_owned(),
    }
}

#[test]
fn saved_report_omits_even_unstructured_child_output() {
    let child = TopgradeError::ProcessFailedWithOutput(
        "fixture".into(),
        std::process::ExitStatus::default(),
        "child-private-diagnostic".into(),
    );
    let error = color_eyre::eyre::Report::new(child).wrap_err("wrapper");
    let saved = failure(&error);
    assert!(
        saved.starts_with("Maintenance subprocess failed") && !saved.contains("private"),
        "{saved}"
    );
    let restored = error.wrap_err(Recovery("Previous version restored"));
    assert_eq!(failure(&restored), "Previous version restored");
    let saved = failure(&color_eyre::eyre::eyre!(
        "测试路径\nAuthorization: Bearer private-value"
    ));
    assert!(!saved.contains("private"), "{saved}");
    assert_eq!(failure(&color_eyre::eyre::eyre!("测试路径")), "测试路径");
}

pub(crate) fn supported(id: &str) -> bool {
    matches!(
        id,
        "project_indexes"
            | "project_plan"
            | "project_review"
            | "cli_versions"
            | "sqlite_verify"
            | "nushell_plugins"
            | "python_preview"
            | "ai_preview"
            | "rake"
    ) || cfg!(any(windows, target_os = "linux"))
        && matches!(id, "rolling_projects" | "npm_bundled_security" | "skills_coverage")
        || cfg!(windows) && matches!(id, "sqlite_trunk" | "neovim_nightly")
}

#[cfg(target_os = "linux")]
fn linux_paths() -> Result<(PathBuf, PathBuf)> {
    use etcetera::BaseStrategy;
    let state = studio_core::locking::maintenance_dir()?;
    let config = crate::XDG_DIRS.config_dir();
    studio_core::input::absolute_directory_path(&config)?;
    Ok((state, config.join("topgrade/maintenance.toml")))
}

pub(super) fn paths(_ctx: &ExecutionContext) -> Result<(PathBuf, PathBuf)> {
    #[cfg(windows)]
    let maintenance = _ctx.maintenance_lock()?;
    #[cfg(windows)]
    let (dir, path) = (
        maintenance.dir.clone(),
        maintenance.dir.join("windows-maintenance.toml"),
    );
    #[cfg(target_os = "macos")]
    let (dir, path) = crate::studio::maintenance_paths()?;
    #[cfg(target_os = "linux")]
    let (dir, path) = linux_paths()?;

    Ok((dir, path))
}

pub(crate) fn run(ctx: &ExecutionContext, id: &str) -> Result<()> {
    ensure!(supported(id), "Unsupported native maintenance command {id}");
    if ctx.run_type().dry() {
        println!("Would run maintenance: {id}");
        return Ok(());
    }

    let (dir, path) = paths(ctx)?;
    let settings: Settings = if exists(&path)? {
        toml::from_str(std::str::from_utf8(&read_regular(&path, 1024 * 1024)?)?)?
    } else {
        Settings::default()
    };
    let check = settings.check_only;
    #[cfg(windows)]
    let check = check || ctx.config().windows_profile_check_only();

    let reports = match &settings.report_dir {
        Some(path) => path.clone(),
        None => super::state::reports(&dir)?,
    };
    ensure!(reports.is_absolute(), "Expected an absolute report directory");
    #[cfg(windows)]
    let _profile = automation::profile_lock(ctx.maintenance_lock()?, id)?;
    // Do not replace Windows' legacy Rake-latest.json with a wrapped report.
    let report_id = if id == "rake" { "rake_profile" } else { id };
    let path = reports.join(format!("{report_id}-latest.json"));
    let review_only = check || id == "python_preview" || (id == "rake" && settings.rake_release.is_some());
    recorded(id, &path, review_only, ReportLayout::Summary, || match id {
        "cli_versions" => super::versions::run(ctx),
        "python_preview" => super::python::plan(ctx.run_type()),
        "ai_preview" => super::ai::run(
            ctx.run_type(),
            check,
            settings.ai.as_deref(),
            settings.ai_index.as_deref(),
        ),
        "rake" => program("ruby")
            .and_then(|ruby| super::rake::update(ctx.run_type(), check, settings.rake_release.as_deref(), &ruby)),
        "nushell_plugins" => super::nushell::run(ctx.run_type(), check, &dir),
        "sqlite_verify" => super::sqlite::run(ctx, settings.sqlite_source.as_deref()),
        "project_indexes" | "project_plan" | "project_review" | "rolling_projects" => {
            super::projects::run(ctx, &settings, &dir, id, check)
        }
        #[cfg(any(windows, target_os = "linux"))]
        "npm_bundled_security" => super::npm::run(ctx),
        #[cfg(any(windows, target_os = "linux"))]
        "skills_coverage" => super::skills::coverage(ctx, check),
        #[cfg(windows)]
        _ => automation::run(ctx, id, &dir, &settings, check),
        #[cfg(unix)]
        _ => unreachable!("validated profile task"),
    })
}

/// Preserve both existing JSON layouts. Only provider-specific details live
/// inside the result. Topgrade owns the final status, timestamp and retry rule.
#[derive(Clone, Copy)]
pub(crate) enum ReportLayout {
    Summary,
    #[cfg(any(windows, test))]
    WindowsStatus,
}

pub(crate) fn recorded(
    label: &str,
    path: &std::path::Path,
    check: bool,
    layout: ReportLayout,
    execute: impl FnOnce() -> Result<serde_json::Value>,
) -> Result<()> {
    use super::state::{review_report, save_report};
    let previous = review_report(path).wrap_err(NoAutomaticRetry("Cannot prepare maintenance report".into()))?;
    crate::ctrlc::check()?;
    // Only publish typed readbacks after this attempt's report is durable.
    let (execution, facts) = crate::summary::capture(execute);
    let outcome = execution.and_then(|value| {
        let text = |field: &str| {
            value[field]
                .as_str()
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
        };
        if value["status"] == "Partial" {
            let reason = text("reason").context("Missing partial maintenance reason")?;
            return Ok((value, Err(PartialStep(reason))));
        }
        ensure!(
            value["success"] != false
                && !matches!(
                    value["status"].as_str(),
                    Some("Error" | "Failed" | "Failure" | "Cancelled")
                ),
            "Unsuccessful maintenance result"
        );
        let summary = match layout {
            ReportLayout::Summary => text("summary").context("Missing maintenance summary")?,
            #[cfg(any(windows, test))]
            ReportLayout::WindowsStatus => text("status").context("Missing Windows maintenance status")?,
        };
        Ok((value, Ok(summary)))
    });
    let (mut report, verdict) = match outcome {
        Ok((value, status)) => {
            let report = match layout {
                ReportLayout::Summary => json!({"result":value}),
                #[cfg(any(windows, test))]
                ReportLayout::WindowsStatus => value,
            };
            (report, status.map_err(color_eyre::eyre::Report::new))
        }
        Err(error) => {
            let report = match layout {
                ReportLayout::Summary => json!({"error":failure(&error)}),
                #[cfg(any(windows, test))]
                ReportLayout::WindowsStatus => json!({"status":"Error","error":failure(&error)}),
            };
            (report, Err(error))
        }
    };
    report["success"] = json!(verdict.is_ok());
    report["check_only"] = json!(check);
    report["checked"] = json!(chrono::Utc::now().to_rfc3339());
    save_report(path, &report, previous.as_deref())
        .wrap_err(NoAutomaticRetry("Maintenance report write failed".into()))?;
    // Keep the durable Partial report. Only an explicit no-write hold may
    // explain that incomplete result as Deferred in the terminal.
    if let Err(error) = &verdict
        && let Some(reason) = error.downcast_ref::<PartialStep>()
        && facts.held_before_changes
    {
        return Err(crate::error::DeferredStep(reason.0.clone()).into());
    }
    if verdict.is_ok()
        || verdict
            .as_ref()
            .is_err_and(|e| e.downcast_ref::<PartialStep>().is_some())
    {
        crate::summary::publish(facts);
    }
    match verdict {
        Ok(summary) => {
            println!("{summary}");
            Ok(())
        }
        Err(error)
            if error.downcast_ref::<PartialStep>().is_some()
                || error.downcast_ref::<crate::error::SkipStep>().is_some() =>
        {
            Err(error)
        }
        Err(error) => Err(error.wrap_err(NoAutomaticRetry(format!("Maintenance task {label} stopped")))),
    }
}

#[test]
fn a_verified_hold_keeps_the_incomplete_receipt_and_exit() -> Result<()> {
    let root = tempfile::tempdir()?;
    let path = root.path().join("held.json");
    let error = recorded("fixture", &path, false, ReportLayout::WindowsStatus, || {
        crate::summary::held_before_changes();
        Ok(json!({"status":"Partial","reason":"busy"}))
    })
    .unwrap_err();
    assert_eq!(error.downcast_ref::<crate::error::DeferredStep>().unwrap().0, "busy");
    let receipt = super::state::read_json(&path)?;
    assert_eq!(receipt["success"], false);
    assert_eq!(receipt["status"], "Partial");
    Ok(())
}

#[test]
fn both_report_layouts_preserve_conflicts_and_block_replays() -> Result<()> {
    use super::state::read_json;
    use std::fs;
    let root = tempfile::tempdir()?;
    let path = root.path().join("维护.json");
    for layout in [ReportLayout::Summary, ReportLayout::WindowsStatus] {
        let run = |value| recorded("fixture", &path, true, layout, || Ok(value));
        run(json!({"status":"Verified","summary":"Ready","version":2}))?;
        let data = read_json(&path)?;
        ensure!(
            data["success"] == true && data["check_only"] == true && data["checked"].is_string(),
            "Missing report outcome"
        );
        match layout {
            ReportLayout::Summary => assert_eq!(data["result"]["version"], 2),
            ReportLayout::WindowsStatus => assert_eq!(data["version"], 2),
        }
        let (result, facts) = crate::summary::capture(|| {
            recorded("fixture", &path, false, layout, || {
                crate::summary::verified("fixture", "3", "4");
                Ok(json!({"status":"Partial","reason":"close the editor","current":4}))
            })
        });
        assert_eq!(facts.lines().collect::<Vec<_>>(), ["Updated  fixture 3 → 4"]);
        let error = result.unwrap_err();
        assert!(error.downcast_ref::<PartialStep>().is_some());
        assert_eq!(read_json(&path)?["success"], false);
        for bad in [
            json!(null),
            json!({}),
            json!({"status":"Partial"}),
            json!({"status":"Error","summary":"invalid"}),
            json!({"summary":" ","status":""}),
        ] {
            let error = run(bad).unwrap_err();
            assert!(error.downcast_ref::<NoAutomaticRetry>().is_some());
            assert_eq!(read_json(&path)?["success"], false);
        }
        let error = recorded("fixture", &path, false, layout, || {
            Err(TopgradeError::ProcessFailedWithOutput(
                "fixture".into(),
                std::process::ExitStatus::default(),
                "sensitive child detail".into(),
            )
            .into())
        })
        .unwrap_err();
        assert!(error.downcast_ref::<NoAutomaticRetry>().is_some());
        assert!(!fs::read_to_string(&path)?.contains("sensitive child detail"));
        fs::write(&path, b"aaa")?;
        let (changed, facts) = crate::summary::capture(|| {
            recorded("fixture", &path, false, layout, || {
                crate::summary::verified("fixture", "1", "2");
                fs::write(&path, b"bbb")?;
                Ok(json!({"status":"Updated","summary":"Updated"}))
            })
        });
        let changed = changed.unwrap_err();
        assert_eq!(facts.lines().count(), 0);
        assert!(changed.downcast_ref::<NoAutomaticRetry>().is_some());
        assert_eq!(fs::read(&path)?, b"bbb");
        fs::remove_file(&path)?;
        fs::create_dir(&path)?;
        assert!(recorded("fixture", &path, false, layout, || panic!("unexpected call")).is_err());
        fs::remove_dir(&path)?;
    }
    Ok(())
}
