//! Facts from the current attempt only. Providers supply completed readbacks,
//! never candidate versions, previous reports or parsed terminal output.
use std::cell::RefCell;

use crate::runner::StepResult;
use crate::terminal::{print_info, print_result};

#[derive(Default)]
pub(crate) struct Facts {
    updates: Vec<String>,
    current: usize,
    protected: usize,
    configured_skips: Vec<&'static str>,
    pub(crate) held_before_changes: bool,
    deferred: Vec<String>,
    unknown: Vec<String>,
}

// Runner invokes a provider synchronously. Keep the bridge scoped to that
// invocation, including when tests or an embedded command run on another thread.
thread_local! {
    static ATTEMPT: RefCell<Option<Facts>> = const { RefCell::new(None) };
}

pub(crate) fn capture<T>(run: impl FnOnce() -> T) -> (T, Facts) {
    struct Restore(Option<Facts>);
    impl Drop for Restore {
        fn drop(&mut self) {
            ATTEMPT.set(self.0.take());
        }
    }
    let _restore = Restore(ATTEMPT.replace(Some(Facts::default())));
    let result = run();
    (result, ATTEMPT.take().unwrap_or_default())
}

fn record(action: impl FnOnce(&mut Facts)) {
    ATTEMPT.with_borrow_mut(|slot| {
        if let Some(facts) = slot {
            action(facts);
        }
    });
}

pub(crate) fn verified(name: &str, before: &str, installed: &str) {
    record(|facts| {
        if before == installed {
            facts.current += 1;
        } else {
            facts.updates.push(format!("{name} {before} → {installed}"));
        }
    });
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn protected() {
    record(|facts| facts.protected += 1);
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn configured_skip(tool: &'static str) {
    record(|facts| {
        facts.configured_skips.push(tool);
        facts.protected += 1;
    });
}

#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn deferred(note: String) {
    record(|facts| facts.deferred.push(note));
}

// Local to recorded(): do not propagate the whole-operation disposition
// when composing facts from multiple independent providers.
#[cfg(any(windows, test))]
pub(crate) fn held_before_changes() {
    record(|facts| facts.held_before_changes = true);
}

#[cfg(any(windows, test))]
pub(crate) fn unknown(note: String) {
    record(|facts| facts.unknown.push(note));
}

pub(crate) fn publish(facts: Facts) {
    record(|outer| outer.merge(facts));
}

impl Facts {
    fn merge(&mut self, other: Self) {
        self.updates.extend(other.updates);
        self.current += other.current;
        self.protected += other.protected;
        self.configured_skips.extend(other.configured_skips);
        self.deferred.extend(other.deferred);
        self.unknown.extend(other.unknown);
    }

    pub(crate) fn lines(&self) -> impl Iterator<Item = String> + '_ {
        self.updates
            .iter()
            .map(|s| format!("Updated  {s}"))
            .chain(
                self.configured_skips
                    .iter()
                    .map(|id| format!("Skipped  {id} (configured)")),
            )
            .chain(self.deferred.iter().map(|s| format!("Deferred  {s}")))
            .chain(self.unknown.iter().map(|s| format!("UNVERIFIED  {s}")))
    }

    fn withheld(&self) -> bool {
        !self.unknown.is_empty()
            || (self.updates.is_empty() && (!self.deferred.is_empty() || (self.protected > 0 && self.current == 0)))
    }
}

// The original verdict remains authoritative for retries, notifications and
// exit codes. A protected or unverifiable tool isn't itself a successful update.
pub(crate) fn print(report: &crate::runner::Report<'_>, verbose: bool, show_skipped: bool) {
    let mut totals = Totals::default();
    for (key, result, facts) in report {
        totals.observe(result, facts);
        for line in facts.lines() {
            print_info(line);
        }
        match result {
            StepResult::Success if !verbose || facts.withheld() => {}
            StepResult::Skipped(_) if !(verbose || show_skipped) => {}
            _ => print_result(key, result),
        }
    }
    for line in totals.lines() {
        print_info(line);
    }
}

#[derive(Default)]
struct Totals {
    ok: usize,
    skipped: usize,
    deferred: usize,
    partial: usize,
    failed: usize,
    ignored: usize,
    missing_sudo: usize,
    dry_run: usize,
    updated: usize,
    current: usize,
    protected: usize,
    pending: usize,
    unverified: usize,
}

impl Totals {
    fn observe(&mut self, result: &StepResult, facts: &Facts) {
        match result {
            StepResult::Success => {
                if !facts.withheld() {
                    self.ok += 1;
                }
            }
            StepResult::Skipped(_) => self.skipped += 1,
            StepResult::Deferred(_) => self.deferred += 1,
            StepResult::Partial(_) => self.partial += 1,
            StepResult::Failure => self.failed += 1,
            StepResult::Ignored => self.ignored += 1,
            StepResult::SkippedMissingSudo => self.missing_sudo += 1,
            StepResult::DryRun => self.dry_run += 1,
        }
        self.updated += facts.updates.len();
        self.current += facts.current;
        self.protected += facts.protected;
        self.pending += facts.deferred.len();
        self.unverified += facts.unknown.len();
    }

    fn lines(&self) -> impl Iterator<Item = String> {
        [
            counts(
                "Tools",
                &[
                    ("Updated", self.updated),
                    ("Current", self.current),
                    ("Skipped", self.protected),
                    ("Deferred", self.pending),
                    ("UNVERIFIED", self.unverified),
                ],
            ),
            counts(
                "Steps",
                &[
                    ("OK", self.ok),
                    ("Skipped", self.skipped),
                    ("Deferred", self.deferred),
                    ("PARTIAL", self.partial),
                    ("FAILED", self.failed),
                    ("Ignored", self.ignored),
                    ("Missing sudo", self.missing_sudo),
                    ("Dry run", self.dry_run),
                ],
            ),
        ]
        .into_iter()
        .flatten()
    }
}

fn counts(label: &str, rows: &[(&str, usize)]) -> Option<String> {
    let items: Vec<_> = rows
        .iter()
        .filter(|(_, n)| *n != 0)
        .map(|(kind, n)| format!("{kind} {n}"))
        .collect();
    (!items.is_empty()).then(|| format!("{label}  {}", items.join(" · ")))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unavailable_evidence_and_withheld_work_are_not_counted_as_ok() {
        let mut totals = Totals::default();
        assert!(totals.lines().next().is_none());
        let (_, skipped) = capture(protected);
        let mut protected_only = Totals::default();
        protected_only.observe(&StepResult::Success, &skipped);
        assert_eq!(protected_only.lines().collect::<Vec<_>>(), ["Tools  Skipped 1"]);
        let (_, excluded) = capture(|| unknown("unknown versions".into()));
        let (_, held) = capture(|| deferred("provider busy".into()));
        for facts in [&excluded, &held] {
            totals.observe(&StepResult::Success, facts);
        }
        totals.observe(&StepResult::Skipped("optional".into()), &Facts::default());
        totals.observe(&StepResult::Deferred("review".into()), &Facts::default());
        let (_, partial) = capture(|| {
            verified("a", "1", "2");
            verified("b", "1", "1");
            protected();
        });
        totals.observe(&StepResult::Partial("other failed".into()), &partial);
        for outcome in [
            StepResult::Failure,
            StepResult::Ignored,
            StepResult::SkippedMissingSudo,
            StepResult::DryRun,
        ] {
            totals.observe(&outcome, &Facts::default());
        }
        assert_eq!(
            totals.lines().collect::<Vec<_>>(),
            [
                "Tools  Updated 1 · Current 1 · Skipped 1 · Deferred 1 · UNVERIFIED 1",
                "Steps  Skipped 1 · Deferred 1 · PARTIAL 1 · FAILED 1 · Ignored 1 · Missing sudo 1 · Dry run 1",
            ]
        );
        totals.observe(&StepResult::Success, &Facts::default());
        assert_eq!(totals.ok, 1);
    }

    #[test]
    fn attempts_do_not_share_deltas_or_treat_a_future_target_as_installed() {
        verified("outside", "0", "3");
        let (_, stale) = capture(|| verified("stale", "1", "2"));
        let (_, good) = capture(|| {
            verified("alpha", "1.0", "1.1");
            let (_, nested) = capture(|| unknown("unproven package scope".into()));
            assert_eq!(
                nested.lines().collect::<Vec<_>>(),
                ["UNVERIFIED  unproven package scope"]
            );
            verified("same", "2", "2");
            deferred("example installed B, next C".into());
        });
        assert_eq!(stale.updates.len(), 1);
        assert_eq!(good.current, 1);
        assert_eq!(
            good.lines().collect::<Vec<_>>(),
            ["Updated  alpha 1.0 → 1.1", "Deferred  example installed B, next C"]
        );
        assert!(capture(|| ()).1.lines().next().is_none());
        assert_eq!(
            counts("Steps", &[("OK", 2), ("Skipped", 3), ("Deferred", 0)]).as_deref(),
            Some("Steps  OK 2 · Skipped 3")
        );
        assert!(counts("Tools", &[]).is_none());
    }
}
