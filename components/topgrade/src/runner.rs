use color_eyre::eyre::{Result, WrapErr};
use rust_i18n::t;
use std::borrow::Cow;
use std::fmt::Debug;
use std::io;
use tracing::debug;

use crate::ctrlc;
use crate::error::{DryRun, MissingSudo, NoAutomaticRetry, PartialStep, SkipStep};
use crate::execution_context::ExecutionContext;
use crate::step::Step;
use crate::terminal::{ShouldRetry, Status, print_error, print_warning, report_status, should_retry};

pub enum StepResult {
    Success,
    DryRun,
    Partial(String),
    Deferred(String),
    Failure,
    Ignored,
    SkippedMissingSudo,
    Skipped(String),
}

impl StepResult {
    pub fn failed(&self) -> bool {
        use StepResult::*;

        match self {
            Success | DryRun | Ignored | Skipped(_) => false,
            Failure | Partial(_) | Deferred(_) | SkippedMissingSudo => true,
        }
    }
}

pub(crate) use studio_core::network::transport_retry_blocked;

/// Cargo and uv can retry one transient failure only after proving the
/// original inputs are still intact. Re-read *after* waiting, not before.
pub(crate) fn retry_unchanged(
    available: &mut bool,
    transient: bool,
    unchanged: impl FnOnce() -> Result<bool>,
) -> Result<bool> {
    if !transient || !std::mem::take(available) {
        return Ok(false);
    }
    retry_after(
        || {
            ctrlc::backoff(std::time::Duration::from_secs(1));
            true
        },
        unchanged,
    )
}

/// Wait for a provider-specific backoff or a successful connectivity probe.
/// Cancellation closes both the wait and the final snapshot-check window.
pub(crate) fn retry_after(ready: impl FnOnce() -> bool, unchanged: impl FnOnce() -> Result<bool>) -> Result<bool> {
    ctrlc::check()?;
    let ready = ready();
    ctrlc::check()?;
    let safe = ready && unchanged()?;
    ctrlc::check()?;
    Ok(safe)
}

enum RetryDecision {
    Retry,
    Quit,
    Continue(StepResult),
}

pub(crate) type Report<'a> = Vec<(Cow<'a, str>, StepResult, crate::summary::Facts)>;

pub struct Runner<'a> {
    ctx: &'a ExecutionContext<'a>,
    report: Report<'a>,
}

impl<'a> Runner<'a> {
    pub fn new(ctx: &'a ExecutionContext) -> Runner<'a> {
        Runner {
            ctx,
            report: Vec::new(),
        }
    }

    fn handle_retry_prompt(
        &self,
        key: &str,
        error: &color_eyre::eyre::Error,
        ignore_failure: bool,
    ) -> Result<RetryDecision> {
        print_error(key, format!("{error:?}"));
        // An interrupted step reaches this path even when prompts are disabled.
        if !self.ctx.config().ask_retry() {
            return Ok(RetryDecision::Quit);
        }
        match should_retry(key)? {
            ShouldRetry::Yes => Ok(RetryDecision::Retry),
            ShouldRetry::Quit => Ok(RetryDecision::Quit),
            ShouldRetry::No => Ok(RetryDecision::Continue(if ignore_failure {
                StepResult::Ignored
            } else {
                StepResult::Failure
            })),
        }
    }

    fn push_result(&mut self, key: Cow<'a, str>, result: StepResult, facts: crate::summary::Facts) {
        debug_assert!(!self.report.iter().any(|(k, ..)| k == &key), "{key} already reported");
        self.report.push((key, result, facts));
    }

    pub fn execute<K, F>(&mut self, step: Step, key: K, func: F) -> Result<()>
    where
        K: Into<Cow<'a, str>> + Debug,
        F: Fn() -> Result<()>,
    {
        if !self.ctx.config().should_run(step) {
            return Ok(());
        }

        let key: Cow<'a, str> = key.into();
        debug!("Step {:?}", key);
        report_status(Status::Working, Some(t!("Running step {step_name}", step_name = key)));

        // alter the `func` to put it in a span
        let func = || {
            let span =
                tracing::span!(parent: tracing::Span::none(), tracing::Level::TRACE, "step", step = ?step, key = %key);
            let _guard = span.enter();
            func()
        };

        // Total max attempts = 1 (initial) + auto_retry count
        let max_attempts = self.ctx.config().auto_retry(step, &key).saturating_add(1);

        let mut attempt = 1;

        loop {
            // A child may finish successfully after Ctrl+C, or the signal may
            // arrive between steps. Neither is permission to start more work.
            if ctrlc::interrupted() {
                return self.stop(key, None);
            }
            let (attempt_result, facts) = crate::summary::capture(func);
            match self.outcome(attempt_result) {
                Ok(state) if ctrlc::interrupted() => return self.stop(key, Some(state)),
                Ok(state) => {
                    if matches!(state, StepResult::SkippedMissingSudo) {
                        print_warning(t!("Skipping step, sudo is required"));
                    }
                    self.push_result(key, state, facts);
                    break;
                }
                Err(e) => {
                    debug!("Step {:?} failed: {:?}", key, e);
                    let interrupted = ctrlc::interrupted();
                    if interrupted {
                        ctrlc::unset_interrupted();
                    }

                    let ignore_failure = self.ctx.config().ignore_failure(step);

                    // Decide whether to prompt the user
                    let has_auto_retries_left =
                        attempt < max_attempts && e.downcast_ref::<NoAutomaticRetry>().is_none();
                    let should_prompt = if interrupted {
                        // Resolve interruption before any automatic retry.
                        true
                    } else if has_auto_retries_left {
                        // If not interrupted, auto-retry if we want to
                        attempt += 1;
                        continue;
                    } else if ignore_failure {
                        // If ignore_failure, never prompt (except when interrupted)
                        false
                    } else {
                        // Otherwise, prompt when we are configured to prompt
                        self.ctx.config().ask_retry()
                    };

                    if should_prompt {
                        match self.handle_retry_prompt(&key, &e, ignore_failure)? {
                            RetryDecision::Retry => {
                                continue;
                            }
                            RetryDecision::Quit => {
                                self.push_result(key, StepResult::Failure, facts);
                                return Err(io::Error::from(io::ErrorKind::Interrupted)).context("Update interrupted");
                            }
                            RetryDecision::Continue(result) => {
                                self.push_result(key, result, facts);
                                break;
                            }
                        }
                    } else {
                        print_error(&key, format!("{e:?}"));
                        self.push_result(
                            key,
                            if ignore_failure {
                                StepResult::Ignored
                            } else {
                                StepResult::Failure
                            },
                            facts,
                        );
                        break;
                    }
                }
            }
        }

        Ok(())
    }

    fn stop(&mut self, key: Cow<'a, str>, previous: Option<StepResult>) -> Result<()> {
        ctrlc::unset_interrupted();
        let reason = match previous {
            Some(StepResult::Partial(reason) | StepResult::Deferred(reason)) => format!("Update interrupted. {reason}"),
            _ => "Update interrupted".to_owned(),
        };
        self.push_result(key, StepResult::Partial(reason), crate::summary::Facts::default());
        Err(io::Error::from(io::ErrorKind::Interrupted)).context("Update interrupted")
    }

    // Normal steps and post-commands share the same completion semantics.
    // Return operational errors to the caller's retry policy.
    fn outcome(&self, result: Result<()>) -> Result<StepResult> {
        Ok(match result {
            Ok(()) if self.ctx.run_type().dry() => StepResult::DryRun,
            Ok(()) => StepResult::Success,
            Err(error) if error.downcast_ref::<DryRun>().is_some() => StepResult::DryRun,
            // Report the specific deferral, not a surrounding batch retry guard.
            Err(ref error) if let Some(reason) = error.downcast_ref::<crate::error::DeferredStep>() => {
                StepResult::Deferred(reason.to_string())
            }
            Err(error) if error.downcast_ref::<PartialStep>().is_some() => StepResult::Partial(format!("{error:#}")),
            Err(error) if error.downcast_ref::<SkipStep>().is_some() => StepResult::Skipped(error.to_string()),
            Err(error) if error.downcast_ref::<MissingSudo>().is_some() => StepResult::SkippedMissingSudo,
            Err(error) => return Err(error),
        })
    }

    pub fn record_post_command(&mut self, name: &str, result: Result<()>, facts: crate::summary::Facts) {
        let key = format!("{}: {name}", rust_i18n::t!("Post-command"));
        let outcome = match self.outcome(result) {
            Ok(StepResult::Success | StepResult::DryRun) if ctrlc::interrupted() => {
                StepResult::Partial("Update interrupted".to_owned())
            }
            Ok(outcome) => outcome,
            Err(error) => {
                print_error(&key, format!("{error:?}"));
                StepResult::Failure
            }
        };
        self.report.push((key.into(), outcome, facts));
    }

    pub fn report(&self) -> &Report<'_> {
        &self.report
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_transient_failure_with_unchanged_inputs_can_retry_once() -> Result<()> {
        for unchanged in [true, false] {
            let mut available = true;
            assert!(!retry_unchanged(&mut available, false, || panic!("not transient"))?);
            assert!(available);
            assert_eq!(retry_unchanged(&mut available, true, || Ok(unchanged))?, unchanged);
            assert!(!retry_unchanged(&mut available, true, || panic!("exhausted"))?);
        }
        Ok(())
    }
}
