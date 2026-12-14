use std::{
    io::{self, BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt as _,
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

use super::cursor_output::{compact_notice, extension_error};

fn relay(
    reader: impl Read + Send + 'static,
    mut sink: impl Write + Send + 'static,
    mut probe: bool,
) -> mpsc::Receiver<Result<(bool, Vec<u8>)>> {
    let (sender, receiver) = mpsc::channel();
    thread::spawn(move || {
        let result = (|| {
            let mut reader = BufReader::new(reader);
            let mut line = Vec::new();
            let mut failed = false;
            let mut pending = Vec::new();
            loop {
                let count = (&mut reader).take(65_537).read_until(b'\n', &mut line)?;
                if count == 0 {
                    return Ok((failed, pending));
                }
                ensure!(count <= 65_536, "Cursor produced an oversized output line");
                failed |= extension_error(&line);
                // Only hold a possible Node notice until the exit status is known.
                if probe && pending.len() + count <= 1024 && (line.starts_with(b"(node:") || !pending.is_empty()) {
                    pending.extend_from_slice(&line);
                } else {
                    probe = false;
                    sink.write_all(&pending)?;
                    pending.clear();
                    sink.write_all(&line)?;
                    sink.flush()?;
                }
                line.clear();
            }
        })();
        let _ = sender.send(result);
    });
    receiver
}

pub(super) fn run(command: &mut Executor, timeout: Duration, verbose: bool) -> Result<()> {
    if let Executor::Wet(child) | Executor::Damp(child) = command {
        child.process_group(0).stdout(Stdio::piped()).stderr(Stdio::piped());
    }
    let ExecutorChild::Wet(mut child) = command.spawn_checked()? else {
        return Ok(());
    };
    let group = i32::try_from(child.id())?;
    let result = (|| {
        let stdout = relay(
            child.stdout.take().ok_or_eyre("Missing Cursor stdout")?,
            io::stdout(),
            false,
        );
        let stderr = relay(
            child.stderr.take().ok_or_eyre("Missing Cursor stderr")?,
            io::stderr(),
            !verbose,
        );
        let deadline = Instant::now() + timeout;
        let status = loop {
            if let Some(status) = child.try_wait()? {
                break status;
            }
            ensure!(
                !crate::ctrlc::interrupted() && Instant::now() < deadline,
                "Cursor extension update interrupted or exceeded {} seconds",
                timeout.as_secs_f64()
            );
            thread::sleep(Duration::from_millis(50));
        };
        let drain = Instant::now() + Duration::from_secs(2);
        let (out_failed, _) = stdout.recv_timeout(drain.saturating_duration_since(Instant::now()))??;
        let (err_failed, mut pending) = stderr.recv_timeout(drain.saturating_duration_since(Instant::now()))??;
        compact_notice(&mut pending, status.success() && !out_failed && !err_failed);
        io::stderr().write_all(&pending)?;
        ensure!(status.success(), "Cursor extension update failed ({status})");
        ensure!(
            !out_failed && !err_failed,
            "Cursor reported an extension update failure"
        );
        Ok(())
    })();
    if let Err(error) = result {
        crate::studio::terminate_group(&mut child, group)
            .wrap_err_with(|| format!("{error:#}; unable to stop the Cursor updater"))?;
        return Err(error);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::execution_context::RunType;

    #[test]
    fn rejects_cursor_failure_even_when_cli_exits_zero() {
        let mut command = RunType::Wet.execute("/bin/sh");
        command.args(["-c", "echo 'Error while updating extension example.test: aborted' >&2"]);
        let error = run(&mut command, Duration::from_secs(2), false).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("Cursor reported an extension update failure")
        );
    }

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
        let error = run(&mut command, Duration::from_secs(1), false).unwrap_err();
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
