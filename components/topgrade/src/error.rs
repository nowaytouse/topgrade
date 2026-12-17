use std::{fmt::Display, process::ExitStatus};

use rust_i18n::t;
use thiserror::Error;

use crate::sudo::SudoKind;

#[derive(Error, Debug, PartialEq, Eq)]
pub enum TopgradeError {
    ProcessFailed(String, ExitStatus),

    ProcessFailedWithOutput(String, ExitStatus, String),

    #[cfg(target_os = "linux")]
    UnknownLinuxDistribution,

    #[cfg(target_os = "linux")]
    EmptyOSReleaseFile,

    #[cfg(target_os = "linux")]
    FailedGettingPackageManager,
}

impl Display for TopgradeError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            TopgradeError::ProcessFailed(process, exit_status) => {
                write!(
                    f,
                    "{}",
                    t!(
                        "`{process}` failed: {exit_status}",
                        process = process,
                        exit_status = exit_status
                    )
                )
            }
            TopgradeError::ProcessFailedWithOutput(process, exit_status, output) => {
                write!(
                    f,
                    "{}",
                    t!(
                        "`{process}` failed: {exit_status} with {output}",
                        process = process,
                        exit_status = exit_status,
                        output = output
                    )
                )
            }
            #[cfg(target_os = "linux")]
            TopgradeError::UnknownLinuxDistribution => write!(f, "{}", t!("Unknown Linux Distribution")),
            #[cfg(target_os = "linux")]
            TopgradeError::EmptyOSReleaseFile => {
                write!(f, "{}", t!("File \"/etc/os-release\" does not exist or is empty"))
            }
            #[cfg(target_os = "linux")]
            TopgradeError::FailedGettingPackageManager => {
                write!(f, "{}", t!("Failed getting the system package manager"))
            }
        }
    }
}

#[derive(Error, Debug)]
pub struct StepFailed;

impl Display for StepFailed {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", t!("A step failed"))
    }
}

#[derive(Error, Debug)]
pub struct UnsupportedSudo<'a> {
    pub sudo_kind: SudoKind,
    pub option: &'a str,
}

impl Display for UnsupportedSudo<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{}",
            t!(
                "{sudo_kind} does not support the {option} option",
                sudo_kind = self.sudo_kind,
                option = self.option
            )
        )
    }
}

#[derive(Error, Debug)]
pub struct MissingSudo();

impl Display for MissingSudo {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", t!("Could not find sudo"))
    }
}

#[derive(Error, Debug)]
pub struct DryRun();

impl Display for DryRun {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", t!("Dry running"))
    }
}

/// The step has exhausted its safe retries or may already have made changes.
#[derive(Error, Debug)]
#[error("{0}")]
pub struct NoAutomaticRetry(pub String);

/// Refresh sources before entering this boundary. Repeating a package batch
/// after a failed installer, inventory query or cleanup can repeat real writes.
#[cfg(any(windows, target_os = "macos", test))]
pub fn run_package_batch(
    update: impl FnOnce() -> color_eyre::Result<()>,
    finish: impl FnOnce() -> color_eyre::Result<()>,
) -> color_eyre::Result<()> {
    use color_eyre::eyre::Context;
    update().wrap_err(NoAutomaticRetry("Package upgrade may have made changes".into()))?;
    finish().wrap_err(NoAutomaticRetry(
        "Package upgrade finished; verifying the result or running cleanup".into(),
    ))
}

#[derive(Error, Debug)]
#[error("{0}")]
pub struct PartialStep(pub String);

#[derive(Error, Debug, Clone)]
pub struct SkipStep(pub String);

impl Display for SkipStep {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}", self.0)
    }
}

#[cfg(test)]
mod batch_tests {
    use super::*;
    use color_eyre::eyre::{Result, eyre};

    #[test]
    fn failed_package_batch_never_runs_cleanup_or_invites_an_automatic_replay() {
        let err = run_package_batch(
            || Err(eyre!("installer failed after writing")),
            || panic!("unexpected verification"),
        )
        .unwrap_err();
        assert!(err.downcast_ref::<NoAutomaticRetry>().is_some());
        assert!(format!("{err:#}").contains("installer failed after writing"));
    }

    #[test]
    fn failed_readback_keeps_the_original_diagnosis_and_replay_boundary() {
        for result in [
            Err(eyre!("source offline")),
            Result::Err(PartialStep("one package still pending".into()).into()),
        ] {
            let partial = result.as_ref().unwrap_err().downcast_ref::<PartialStep>().is_some();
            let message = result.as_ref().unwrap_err().to_string();
            let err = run_package_batch(|| Ok(()), || result).unwrap_err();
            assert!(err.downcast_ref::<NoAutomaticRetry>().is_some());
            assert_eq!(err.downcast_ref::<PartialStep>().is_some(), partial);
            assert!(format!("{err:#}").contains(&message));
        }
    }
}
