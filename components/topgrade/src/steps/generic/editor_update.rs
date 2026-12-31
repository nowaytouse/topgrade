use std::{
    io::{self, Read, Write},
    process::Stdio,
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

use color_eyre::eyre::{Context, OptionExt, Result, ensure};

use crate::{
    command::CommandExt as _,
    executor::{Executor, ExecutorChild},
};

use super::cursor_output::compact_notice;
#[cfg(target_os = "macos")]
use std::os::unix::process::CommandExt as _;

fn extension_error(line: &[u8]) -> bool {
    // Only interpret a display copy. Preserve every original output byte.
    studio_core::diagnostics::without_ansi(&String::from_utf8_lossy(line))
        .split('\r')
        .any(|part| part.trim_ascii_start().starts_with("Error while updating extension "))
}

fn check_update(name: &str, status: std::process::ExitStatus, failed: bool) -> Result<()> {
    if !status.success() {
        return Err(crate::error::TopgradeError::ProcessFailed(format!("{name} --update-extensions"), status).into());
    }
    ensure!(!failed, "{name} reported an extension update failure");
    Ok(())
}

fn relay(
    reader: impl Read + Send + 'static,
    mut sink: impl Write + Send + 'static,
    mut probe: bool,
) -> mpsc::Receiver<Result<(bool, Vec<u8>)>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let result = (|| {
            let mut line = Vec::new();
            let mut failed = false;
            let mut pending = Vec::new();
            let mut verdict = Ok(());
            {
                let mut emit = |line: &[u8]| -> io::Result<()> {
                    failed |= extension_error(line);
                    // Delay only a possible Cursor notice until both pipes and
                    // the exit status are known. Mixed diagnostics stay intact.
                    if probe
                        && pending.len() + line.len() <= 1024
                        && (line.starts_with(b"(node:") || !pending.is_empty())
                    {
                        pending.extend_from_slice(line);
                    } else {
                        probe = false;
                        sink.write_all(&pending)?;
                        pending.clear();
                        sink.write_all(line)?;
                        sink.flush()?;
                    }
                    Ok(())
                };
                // Drain both streams to EOF even if the sink fails or a line
                // exceeds the limit. Never report truncated output as success.
                studio_core::process::drain_pipe(reader, |chunk| {
                    for part in chunk.split_inclusive(|&b| b == b'\n') {
                        if verdict.is_err() {
                            break;
                        }
                        if line.len() + part.len() > 65_536 {
                            verdict = Err(io::Error::other("Editor produced an oversized output line"));
                            break;
                        }
                        line.extend_from_slice(part);
                        if line.ends_with(b"\n") {
                            verdict = emit(&line);
                            line.clear();
                        }
                    }
                })?;
                verdict?;
                if !line.is_empty() {
                    emit(&line)?;
                }
            }
            Ok((failed, pending))
        })();
        let _ = sender.send(result);
    });
    receiver
}

pub(super) fn run(command: &mut Executor, name: &str, timeout: Duration, verbose: bool) -> Result<()> {
    let cursor = name == "Cursor";
    if let Executor::Wet(child) | Executor::Damp(child) = command {
        #[cfg(target_os = "macos")]
        if cursor {
            child.process_group(0);
        }
        child.stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let ExecutorChild::Wet(mut child) = command.spawn_checked()? else {
        return Ok(());
    };
    let result = (|| {
        let stdout = relay(
            child.stdout.take().ok_or_eyre("Missing editor stdout")?,
            io::stdout(),
            false,
        );
        let stderr = relay(
            child.stderr.take().ok_or_eyre("Missing editor stderr")?,
            io::stderr(),
            cursor && !verbose,
        );
        use studio_core::process::{Wait, wait_child};
        let status = match wait_child(
            &mut child,
            timeout,
            Duration::from_millis(50),
            crate::ctrlc::interrupted,
        )? {
            Wait::Exited(status) => status,
            Wait::Interrupted { cancelled: true, .. } => color_eyre::eyre::bail!("{name} extension update interrupted"),
            Wait::Interrupted { .. } => {
                color_eyre::eyre::bail!("{name} extension update exceeded {} seconds", timeout.as_secs_f64())
            }
        };
        let drain = Instant::now() + Duration::from_secs(2);
        let (out_failed, _) = stdout.recv_timeout(drain.saturating_duration_since(Instant::now()))??;
        let (err_failed, mut pending) = stderr.recv_timeout(drain.saturating_duration_since(Instant::now()))??;
        compact_notice(&mut pending, status.success() && !out_failed && !err_failed);
        io::stderr().write_all(&pending)?;
        check_update(name, status, out_failed || err_failed)
    })();
    if let Err(error) = result {
        #[cfg(target_os = "macos")]
        if cursor {
            let group = i32::try_from(child.id())?;
            crate::studio::terminate_group(&mut child, group)
                .wrap_err_with(|| format!("{error:#}. Unable to stop the Cursor updater"))?;
            return Err(error);
        }
        // Other editors may open an application outside the CLI. Only stop
        // the direct child that Topgrade started, and always reap it.
        if child.try_wait()?.is_none() {
            let killed = child.kill();
            child
                .wait()
                .wrap_err_with(|| format!("{error:#}. Unable to reap {name} updater ({killed:?})"))?;
        }
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(unix)]
    use crate::execution_context::RunType;

    #[test]
    fn checks_exit_status_and_both_streams_for_extension_errors() {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        use std::process::ExitStatus;

        let valid = ExitStatus::from_raw(0);
        assert!(check_update("Cursor", valid, false).is_ok());
        assert!(check_update("Cursor", ExitStatus::from_raw(1), false).is_err());
        for probe in [false, true] {
            for line in [
                "progress\r\n  Error while updating extension example.test: aborted\n",
                "progress\r\x1b[33mError while updating exte\x1b[0mnsion example.test: aborted",
            ] {
                let (failed, _) = relay(io::Cursor::new(line), io::sink(), probe).recv().unwrap().unwrap();
                assert!(check_update("Cursor", valid, failed).is_err());
            }
        }
        assert!(!extension_error(b"No Error while updating extension user.tool\n"));
    }

    #[cfg(unix)]
    #[test]
    fn rejects_cursor_failure_even_when_cli_exits_zero() {
        let mut command = RunType::Wet.execute("/bin/sh");
        command.args(["-c", "echo 'Error while updating extension example.test: aborted' >&2"]);
        let error = run(&mut command, "Cursor", Duration::from_secs(2), false).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Cursor reported an extension update failure")
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn stops_a_stalled_cursor_process_group() {
        let ready = tempfile::NamedTempFile::new().unwrap();
        let mut command = RunType::Wet.execute("/bin/sh");
        // Let the fixture reap its own child instead of waiting for launchd.
        command
            .args([
                "-c",
                r#"trap 'wait "$worker"; exit 0' TERM
/bin/sleep 20 &
worker=$!
printf '%s\n' "$worker" > "$1"
wait "$worker""#,
                "cursor-fixture",
            ])
            .arg(ready.path());
        let error = run(&mut command, "Cursor", Duration::from_secs(1), false).unwrap_err();
        let worker = std::fs::read_to_string(ready.path()).unwrap();
        assert!(
            worker.trim().parse::<u32>().is_ok(),
            "fixture failed to start its child"
        );
        let message = error.to_string();
        assert!(
            message.contains("exceeded") && !message.contains("unable to stop"),
            "{error:#}"
        );
    }
}
