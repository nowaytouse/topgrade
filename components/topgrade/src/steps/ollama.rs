//! Update installed models only. A pull may change local content even on
//! failure, so neither diagnostics nor automatic retry may repeat a write.
use crate::{
    command::CommandExt,
    ctrlc,
    error::{NoAutomaticRetry, SkipStep},
    execution_context::ExecutionContext,
    executor::{Executor, ExecutorChild, ExecutorOutput},
    output_changed_message,
    terminal::print_separator,
    utils::require,
};
use color_eyre::eyre::{Context, Result, ensure, eyre};
use std::{
    collections::BTreeSet,
    io,
    path::Path,
    process::{Child, Output, Stdio},
    time::{Duration, Instant},
};
use tracing::{debug, warn};

const STARTUP_TIMEOUT: Duration = Duration::from_secs(15);

/// Only a server we actually spawned may be stopped.
pub(crate) struct Server(Child);

impl Server {
    pub(crate) fn start(command: &mut Executor) -> Result<Self> {
        ctrlc::check()?;
        let ExecutorChild::Wet(child) = command
            .arg("serve")
            .stdin(Stdio::null())
            .spawn()
            .context("Failed to start Ollama server")?
        else {
            return Err(eyre!("Unexpected dry-run server"));
        };
        Ok(Self(child))
    }

    pub(crate) fn stop(&mut self) -> Result<()> {
        if self.0.try_wait()?.is_none() {
            self.0.kill()?;
            self.0.wait()?;
        }
        Ok(())
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

/// Retry only connection readiness. A malformed list must fail closed.
pub(crate) fn wait_ready<T>(
    mut server: Option<&mut Server>,
    timeout: Duration,
    mut probe: impl FnMut(Duration) -> Result<Option<T>>,
) -> Result<T> {
    let started = Instant::now();
    loop {
        ctrlc::check()?;
        if let Some(server) = server.as_mut() {
            ensure!(
                server.0.try_wait()?.is_none(),
                "Temporary Ollama server exited before becoming ready"
            );
        }
        let left = timeout.saturating_sub(started.elapsed());
        ensure!(!left.is_zero(), "Local Ollama server startup timed out");
        if let Some(ready) = probe(left)? {
            return Ok(ready);
        }
        ctrlc::backoff(Duration::from_millis(200).min(timeout.saturating_sub(started.elapsed())));
    }
}

fn parse_ollama_list(output: &str) -> Result<Vec<String>> {
    studio_core::ollama::parse_list(output)
        .map_err(|error| eyre!(output_changed_message!("ollama list", error.to_string())))
}

fn list(ctx: &ExecutionContext, exe: &Path, timeout: Duration) -> Result<Option<Vec<String>>> {
    let ExecutorOutput::Wet(out) = ctx.execute(exe).always().arg("list").bounded_output(timeout)? else {
        return Err(eyre!("Ollama inventory was not inspected"));
    };
    if !out.status.success() && String::from_utf8_lossy(&out.stderr).contains("could not connect") {
        return Ok(None);
    }
    ensure!(
        out.status.success(),
        "Cannot list installed Ollama models ({})",
        out.status
    );
    std::str::from_utf8(&out.stdout)
        .wrap_err("Invalid UTF-8 in Ollama inventory")
        .and_then(parse_ollama_list)
        .map(Some)
        .wrap_err(NoAutomaticRetry("Ollama reported an invalid model list".into()))
}

pub(crate) fn pull_model(
    command: &mut Executor,
    name: &str,
    stdout: impl io::Write + Send + 'static,
    stderr: impl io::Write + Send + 'static,
) -> Result<Output> {
    let ExecutorOutput::Wet(out) = command.args(["pull", name]).streamed_output(stdout, stderr)? else {
        return Err(eyre!("Ollama model was not pulled"));
    };
    Ok(out)
}

pub(crate) fn pull_batch(
    models: &[String],
    mut inventory: impl FnMut() -> Result<Vec<String>>,
    mut pull: impl FnMut(usize, &str) -> Result<Output>,
    skip_missing: bool,
) -> Result<usize> {
    let snapshot: BTreeSet<_> = models.iter().cloned().collect();
    let mut verify = || -> Result<()> {
        ctrlc::check()?;
        ensure!(
            inventory()?.into_iter().collect::<BTreeSet<_>>() == snapshot,
            "Installed Ollama models changed during maintenance"
        );
        ctrlc::check()?;
        Ok(())
    };
    if models.is_empty() {
        return Ok(0);
    }
    verify()?;
    let mut updated = 0;
    for (index, model) in models.iter().enumerate() {
        let out = pull(index, model)?;
        ctrlc::check()?;
        match pull_outcome(out.status.success(), &String::from_utf8_lossy(&out.stderr)) {
            PullOutcome::Succeeded => updated += 1,
            PullOutcome::MissingManifest if skip_missing => {
                warn!("Ollama model {model:?} is not in the registry, skipping pull")
            }
            _ => return Err(eyre!("Installed Ollama model update failed ({})", out.status)),
        }
        // Also serves as the precondition for the next pull. Never chase
        // newly added names or silently skip a model that disappeared.
        verify()?;
    }
    Ok(updated)
}

#[cfg(windows)]
fn local_host(host: &str) -> bool {
    let address = host.trim().trim_end_matches('/').to_ascii_lowercase();
    matches!(
        address.as_str(),
        "" | "localhost"
            | "localhost:11434"
            | "127.0.0.1"
            | "127.0.0.1:11434"
            | "http://localhost:11434"
            | "http://127.0.0.1:11434"
    )
}

pub fn run(ctx: &ExecutionContext) -> Result<()> {
    const TIMEOUT: Duration = Duration::from_secs(30);
    // The Scoop profile owns the local endpoint when selected. A user
    // can still target a different server with the generic CLI step.
    #[cfg(windows)]
    if ctx.config().should_run(crate::step::Step::WindowsOllamaModels)
        && std::env::var_os("OLLAMA_HOST")
            .as_deref()
            .is_none_or(|host| host.to_str().is_some_and(local_host))
    {
        return Err(SkipStep("The local Ollama server is managed by the Windows profile".into()).into());
    }
    let exe = require("ollama")?;
    let mut server = None;
    let models = match list(ctx, &exe, TIMEOUT)? {
        Some(models) if models.is_empty() => return Err(SkipStep("No Ollama models to pull".to_string()).into()),
        Some(models) => models,
        None if ctx.run_type().dry() => return Err(SkipStep("Ollama server not running".to_string()).into()),
        None => {
            debug!("Ollama server not running, starting temporary server");
            server = Some(Server::start(&mut ctx.execute(&exe))?);
            // GPU discovery and cold initialization can exceed two seconds.
            // Match the existing Windows adapter's bounded startup window.
            wait_ready(server.as_mut(), STARTUP_TIMEOUT, |remaining| list(ctx, &exe, remaining))?
        }
    };
    print_separator("Ollama");
    if ctx.run_type().dry() {
        for model in &models {
            ctx.execute(&exe).args(["pull", model]).status_checked()?;
        }
        return Ok(());
    }
    let result = pull_batch(
        &models,
        || list(ctx, &exe, TIMEOUT)?.ok_or_else(|| eyre!("Lost connection to the Ollama server")),
        |_, model| pull_model(&mut ctx.execute(&exe), model, io::stdout(), io::stderr()),
        true,
    );
    result
        .and_then(|_| {
            if let Some(server) = server.as_mut() {
                server.stop()?;
            }
            Ok(())
        })
        .wrap_err(NoAutomaticRetry(
            "Ollama updates may already have changed local models".into(),
        ))
}

// ollama maps any registry 404 to this message (images.go:1177, 1676-1678 at v0.40.2), so it
// marks a name no registry can serve: a locally created model, or a tag deleted upstream.
fn is_missing_model_error(stderr: &str) -> bool {
    stderr.contains("pull model manifest: file does not exist")
}

enum PullOutcome {
    Succeeded,
    MissingManifest,
    Failed,
}

fn pull_outcome(success: bool, stderr: &str) -> PullOutcome {
    if success {
        PullOutcome::Succeeded
    } else if is_missing_model_error(stderr) {
        PullOutcome::MissingManifest
    } else {
        PullOutcome::Failed
    }
}

#[cfg(test)]
mod ollama_tests {
    use super::{PullOutcome, STARTUP_TIMEOUT, is_missing_model_error, parse_ollama_list, pull_outcome, wait_ready};
    use std::time::Duration;

    #[test]
    fn cold_start_can_take_longer_than_two_seconds() {
        let mut probes = 0;
        let value = wait_ready(None, STARTUP_TIMEOUT, |remaining| {
            probes += 1;
            if probes == 1 {
                assert!(remaining > Duration::from_secs(2));
                std::thread::sleep(Duration::from_millis(2100));
                return Ok(None);
            }
            Ok(Some(42))
        })
        .unwrap();
        assert_eq!(value, 42);
        assert_eq!(probes, 2);
    }

    #[test]
    fn parses_model_names_from_list_output() {
        let output = "NAME                                     ID              SIZE      MODIFIED\nllama3.2:1b                              baf6a787fdff    1.3 GB    2 days ago\nhf.co/ggml-org/Qwen3-ASR-1.7B-GGUF:Q8_0   58e22d0532d4    2.2 GB    3 days ago\nmylocal:latest                           58bab3232685    270 MB    5 minutes ago\n";

        assert_eq!(
            parse_ollama_list(output).unwrap(),
            vec![
                "llama3.2:1b",
                "hf.co/ggml-org/Qwen3-ASR-1.7B-GGUF:Q8_0",
                "mylocal:latest"
            ]
        );
    }

    #[test]
    fn list_parsing_requires_the_header() {
        assert!(parse_ollama_list("").is_err());
        assert!(parse_ollama_list("\n").is_err());
        assert!(
            parse_ollama_list("NAME    ID    SIZE    MODIFIED\n")
                .unwrap()
                .is_empty()
        );
    }

    #[test]
    fn list_parsing_rejects_an_unexpected_header() {
        assert!(parse_ollama_list("NAME    ID    UPDATED\nmylocal:latest  58bab3232685  now\n").is_err());
    }

    #[test]
    fn recognizes_the_registry_missing_manifest_error() {
        let stderr = "\u{1b}[?2026h\u{1b}[?25l\u{1b}[1Gpulling manifest \u{1b}[K\nError: pull model manifest: file does not exist\n";

        assert!(is_missing_model_error(stderr));
        assert!(!is_missing_model_error("Error: connection refused"));
        assert!(!is_missing_model_error(""));
    }

    #[test]
    fn classifies_the_first_pull() {
        let missing =
            "\u{1b}[?25l\u{1b}[1Gpulling manifest \u{1b}[K\nError: pull model manifest: file does not exist\n";

        assert!(matches!(pull_outcome(true, ""), PullOutcome::Succeeded));
        assert!(matches!(pull_outcome(false, missing), PullOutcome::MissingManifest));
        assert!(matches!(
            pull_outcome(false, "Error: connection refused"),
            PullOutcome::Failed
        ));
    }
}
