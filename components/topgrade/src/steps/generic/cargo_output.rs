use std::collections::BTreeSet;
use std::io::{self, BufRead, BufReader, Write};
use std::process::Stdio;
use std::sync::LazyLock;

use color_eyre::Result;
use color_eyre::eyre::WrapErr;
use regex::bytes::Regex;

use crate::error::{NoAutomaticRetry, PartialStep, TopgradeError};
use crate::executor::{Executor, ExecutorChild};

// cargo-update can exit successfully with a failed lookup in the Latest column.
// Preserve progress and leave stderr attached for Cargo's own diagnostics.
pub(super) fn run(command: &mut Executor) -> Result<()> {
    let ExecutorChild::Wet(mut child) = command.stdout(Stdio::piped()).spawn()? else {
        return Ok(());
    };
    let pipe = child.stdout.take().expect("piped cargo-update stdout");
    let result = forward(BufReader::new(pipe), io::stdout());
    let status = child
        .wait()
        .wrap_err(NoAutomaticRetry("Could not wait for cargo-update".into()))?;
    if !status.success() {
        return Err(TopgradeError::ProcessFailed("cargo install-update --all --git".into(), status).into());
    }
    report(result.wrap_err(NoAutomaticRetry("Could not read cargo-update output".into()))?)
}

fn forward(mut input: impl BufRead, mut output: impl Write) -> io::Result<BTreeSet<String>> {
    static FAILED: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"^[ \t]*([\w-]+)[ \t]+(?:[a-fA-F0-9]{40}|[a-fA-F0-9]{64})[ \t]+git error:").unwrap()
    });
    let mut failures = BTreeSet::new();
    let mut line = Vec::new();
    while input.read_until(b'\n', &mut line)? != 0 {
        output.write_all(&line)?;
        if let Some(row) = FAILED.captures(&line) {
            failures.insert(String::from_utf8_lossy(&row[1]).into_owned());
        }
        line.clear();
    }
    output.flush()?;
    Ok(failures)
}

fn report(failures: BTreeSet<String>) -> Result<()> {
    if failures.is_empty() {
        Ok(())
    } else {
        let names = failures.into_iter().collect::<Vec<_>>().join(", ");
        Err(PartialStep(format!("Could not verify Cargo Git updates for {names}")).into())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_exit_git_failures_are_reported_without_reprinting_remote_details() {
        let row = format!("tool-x  {}  git error: private-url  No\r\n", "a".repeat(40));
        let input = format!("{row}{row}No git packages need updating.\n");
        let mut out = Vec::new();
        let err = report(forward(input.as_bytes(), &mut out).unwrap()).unwrap_err();
        assert_eq!(out, input.as_bytes());
        assert_eq!(
            err.downcast_ref::<PartialStep>().unwrap().0,
            "Could not verify Cargo Git updates for tool-x"
        );
    }

    #[test]
    fn unrelated_warnings_and_successful_rows_pass_through() {
        let oid = "e".repeat(40);
        let input = format!("warning: git error: recovered\ncrate\t{oid}\t{oid}\tNo\nno updates");
        let mut out = Vec::new();
        report(forward(input.as_bytes(), &mut out).unwrap()).unwrap();
        assert_eq!(out, input.as_bytes());
    }
}
