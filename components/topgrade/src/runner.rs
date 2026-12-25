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
            Failure | Partial(_) | SkippedMissingSudo => true,
        }
    }
}

enum RetryDecision {
    Retry,
    Quit,
    Continue(StepResult),
}

type Report<'a> = Vec<(Cow<'a, str>, StepResult)>;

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

    fn push_result(&mut self, key: Cow<'a, str>, result: StepResult) {
        debug_assert!(!self.report.iter().any(|(k, _)| k == &key), "{key} already reported");
        self.report.push((key, result));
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
            match func() {
                Ok(()) => {
                    self.push_result(key, self.completed());
                    break;
                }
                Err(e) if e.downcast_ref::<DryRun>().is_some() => {
                    self.push_result(key, StepResult::DryRun);
                    break;
                }
                Err(e) if e.downcast_ref::<PartialStep>().is_some() => {
                    self.push_result(key, StepResult::Partial(format!("{e:#}")));
                    break;
                }
                Err(e) if e.downcast_ref::<MissingSudo>().is_some() => {
                    print_warning(t!("Skipping step, sudo is required"));
                    self.push_result(key, StepResult::SkippedMissingSudo);
                    break;
                }
                Err(e) if e.downcast_ref::<SkipStep>().is_some() => {
                    if self.ctx.config().verbose() || self.ctx.config().show_skipped() {
                        self.push_result(key, StepResult::Skipped(e.to_string()));
                    }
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
                                self.push_result(key, StepResult::Failure);
                                return Err(io::Error::from(io::ErrorKind::Interrupted)).context("Update interrupted");
                            }
                            RetryDecision::Continue(result) => {
                                self.push_result(key, result);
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
                        );
                        break;
                    }
                }
            }
        }

        Ok(())
    }

    fn completed(&self) -> StepResult {
        if self.ctx.run_type().dry() {
            StepResult::DryRun
        } else {
            StepResult::Success
        }
    }

    pub fn record_post_command(&mut self, name: &str, result: Result<()>) {
        let key = format!("{}: {name}", rust_i18n::t!("Post-command"));
        let outcome = match result {
            Ok(()) => self.completed(),
            Err(error) if error.downcast_ref::<DryRun>().is_some() => StepResult::DryRun,
            Err(error) if error.downcast_ref::<PartialStep>().is_some() => StepResult::Partial(format!("{error:#}")),
            Err(error) if error.downcast_ref::<SkipStep>().is_some() => StepResult::Skipped(error.to_string()),
            Err(error) if error.downcast_ref::<MissingSudo>().is_some() => StepResult::SkippedMissingSudo,
            Err(error) => {
                print_error(&key, format!("{error:?}"));
                StepResult::Failure
            }
        };
        self.report.push((key.into(), outcome));
    }

    pub fn report(&self) -> &Report<'_> {
        &self.report
    }
}
