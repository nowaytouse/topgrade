//! Bounded capture of a direct child for Studio and non-interactive CLI probes.
//! Callers supply a trusted command and handle provider-specific exit codes,
//! text encodings, environment, and process-group supervision separately.
use anyhow::{Context, Result, ensure};
use std::{
    io::{Read, Write},
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::mpsc,
    thread,
    time::{Duration, Instant},
};

pub const OUTPUT_LIMIT: usize = 1024 * 1024;

#[derive(Debug)]
pub struct Capture {
    /// No child is started for an already cancelled invocation.
    pub status: Option<ExitStatus>,
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    pub cancelled: bool,
    pub timed_out: bool,
}

/// Drain to EOF, including after a sink has reached its own capacity.
/// Each adapter decides whether to retain a prefix, keep the tail, or
/// publish a log fault while continuing to release backpressure.
pub fn drain_pipe(mut reader: impl Read, mut consume: impl FnMut(&[u8])) -> std::io::Result<()> {
    let mut buffer = [0u8; 8192];
    loop {
        match reader.read(&mut buffer) {
            Ok(0) => return Ok(()),
            Ok(n) => consume(&buffer[..n]),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

fn capture(reader: impl Read, limit: usize) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    let mut exceeded = false;
    drain_pipe(reader, |chunk| {
        let remaining = limit.saturating_sub(bytes.len());
        bytes.extend_from_slice(&chunk[..chunk.len().min(remaining)]);
        exceeded |= chunk.len() > remaining;
    })
    .context("Read command output pipe")?;
    ensure!(
        !exceeded,
        "Command output exceeded the {limit}-byte per-stream limit; output is incomplete"
    );
    Ok(bytes)
}
pub fn run(
    command: &mut Command,
    timeout: Duration,
    is_cancelled: impl Fn() -> bool,
) -> Result<Capture> {
    run_guarded(command, timeout, is_cancelled, ())
}

/// The selected program may have a deny-write or deny-delete handle.
/// Release it immediately after process creation so the child can update
/// its own installation. No additional handles are passed to the child.
pub fn spawn_guarded(
    command: &mut Command,
    guard: impl Sized,
) -> std::io::Result<std::process::Child> {
    let child = command.spawn();
    drop(guard);
    child
}

pub fn run_guarded(
    command: &mut Command,
    timeout: Duration,
    is_cancelled: impl Fn() -> bool,
    guard: impl Sized,
) -> Result<Capture> {
    run_with(
        command,
        timeout,
        None,
        is_cancelled,
        guard,
        |pipe| capture(pipe, OUTPUT_LIMIT),
        |pipe| capture(pipe, OUTPUT_LIMIT),
    )
}

/// Probe a direct child. Input is closed unless the adapter supplies an
/// already inspected file. Each stream has its own limit and both are
/// drained even after a limit is exceeded. Process groups stay with the host.
pub fn run_bounded(
    command: &mut Command,
    timeout: Duration,
    limit: u64,
    input: Option<std::fs::File>,
    is_cancelled: impl Fn() -> bool,
) -> Result<Capture> {
    let limit = usize::try_from(limit).context("Invalid command output limit")?;
    run_with(
        command,
        timeout,
        input,
        is_cancelled,
        (),
        move |pipe| capture(pipe, limit),
        move |pipe| capture(pipe, limit),
    )
}

/// Append a chunk without retaining more than the requested diagnostic tail.
/// Return true when current or preceding bytes had to be discarded.
pub fn append_tail(tail: &mut std::collections::VecDeque<u8>, chunk: &[u8], limit: usize) -> bool {
    let excess = (tail.len() + chunk.len()).saturating_sub(limit);
    if excess > 0 {
        tail.drain(..excess.min(tail.len()));
    }
    tail.extend(&chunk[chunk.len().saturating_sub(limit)..]);
    excess > 0
}

// Make live output available to the terminal or private log, retaining only
// a bounded suffix for the provider's exit diagnosis. A broken writer must
// not leave an active child blocked behind a full pipe.
fn stream(reader: impl Read, mut sink: impl Write) -> Result<Vec<u8>> {
    const LIMIT: usize = 16 * 1024;
    let mut tail = std::collections::VecDeque::with_capacity(LIMIT);
    let mut written = Ok(());
    drain_pipe(reader, |chunk| {
        if written.is_ok() {
            written = sink.write_all(chunk).and_then(|_| sink.flush());
        }
        append_tail(&mut tail, chunk, LIMIT);
    })
    .context("Read command output")?;
    written.context("Write command output")?;
    Ok(tail.into())
}

pub fn run_streamed(
    command: &mut Command,
    is_cancelled: impl Fn() -> bool,
    stdout: impl Write + Send + 'static,
    stderr: impl Write + Send + 'static,
) -> Result<Capture> {
    run_with(
        command,
        Duration::MAX,
        None,
        is_cancelled,
        (),
        move |pipe| stream(pipe, stdout),
        move |pipe| stream(pipe, stderr),
    )
}

/// A timeout or cancellation never implies that a child has been reaped.
/// Its owner decides whether to stop a process, signal a group, or preserve
/// a transactional worker until the operation reaches a safe boundary.
#[derive(Debug)]
pub enum Wait {
    Exited(ExitStatus),
    Interrupted { cancelled: bool, timed_out: bool },
}

pub fn wait_child(
    child: &mut std::process::Child,
    timeout: Duration,
    interval: Duration,
    is_cancelled: impl Fn() -> bool,
) -> std::io::Result<Wait> {
    wait_observed(child, timeout, interval, is_cancelled, |_| Ok(()))
}

/// Check for exit first, including after a failed progress observation.
/// A diagnostic can race a completed process and must not undo its result.
pub fn wait_observed<E: From<std::io::Error>>(
    child: &mut std::process::Child,
    timeout: Duration,
    interval: Duration,
    is_cancelled: impl Fn() -> bool,
    mut observe: impl FnMut(Duration) -> std::result::Result<(), E>,
) -> std::result::Result<Wait, E> {
    let started = Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(Wait::Exited(status));
        }
        let cancelled = is_cancelled();
        let elapsed = started.elapsed();
        let timed_out = elapsed >= timeout;
        if cancelled || timed_out {
            return Ok(Wait::Interrupted {
                cancelled,
                timed_out,
            });
        }
        if let Err(error) = observe(elapsed) {
            if let Some(status) = child.try_wait()? {
                return Ok(Wait::Exited(status));
            }
            return Err(error);
        }
        thread::sleep(interval.min(timeout.saturating_sub(started.elapsed())));
    }
}

fn run_with(
    command: &mut Command,
    timeout: Duration,
    input: Option<std::fs::File>,
    is_cancelled: impl Fn() -> bool,
    guard: impl Sized,
    read_stdout: impl FnOnce(std::process::ChildStdout) -> Result<Vec<u8>> + Send + 'static,
    read_stderr: impl FnOnce(std::process::ChildStderr) -> Result<Vec<u8>> + Send + 'static,
) -> Result<Capture> {
    ensure!(
        Path::new(command.get_program()).is_absolute(),
        "Command requires an absolute executable path"
    );
    if is_cancelled() {
        return Ok(Capture {
            status: None,
            stdout: Vec::new(),
            stderr: Vec::new(),
            cancelled: true,
            timed_out: false,
        });
    }
    command
        .stdin(input.map_or_else(Stdio::null, Stdio::from))
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = spawn_guarded(command, guard)
        .with_context(|| format!("Spawn {}", Path::new(command.get_program()).display()))?;
    let stdout = child.stdout.take().context("Missing command stdout pipe")?;
    let stderr = child.stderr.take().context("Missing command stderr pipe")?;
    let (out_tx, out_rx) = mpsc::channel();
    let (err_tx, err_rx) = mpsc::channel();
    let out_thread = thread::spawn(move || {
        let _ = out_tx.send(read_stdout(stdout));
    });
    let err_thread = thread::spawn(move || {
        let _ = err_tx.send(read_stderr(stderr));
    });
    let (status, cancelled, timed_out) = match wait_child(
        &mut child,
        timeout,
        Duration::from_millis(50),
        &is_cancelled,
    ) {
        Ok(Wait::Exited(status)) => (status, false, false),
        Ok(Wait::Interrupted {
            cancelled,
            timed_out,
        }) => {
            let killed = child.kill();
            let status = child.wait().with_context(|| {
                format!("Unable to reap cancelled/timed out command. kill={killed:?}")
            })?;
            if let Err(error) = killed
                && status.success()
            {
                anyhow::bail!(
                    "Command completed while termination failed: {error}. Completion is uncertain"
                );
            }
            (status, cancelled, timed_out)
        }
        Err(error) => {
            let killed = child.kill();
            let waited = child.wait();
            anyhow::bail!("Wait for command failed: {error}. kill={killed:?}, reap={waited:?}");
        }
    };
    // A descendant can retain an inherited pipe after the direct child exits.
    // Bound that wait and report incomplete capture rather than blocking shutdown.
    let capture_deadline = Instant::now() + Duration::from_secs(2);
    let primary = format!(
        "Command exit={:?}; cancelled={cancelled}; timed_out={timed_out}. Output capture incomplete",
        status.code()
    );
    let stdout = out_rx
        .recv_timeout(capture_deadline.saturating_duration_since(Instant::now()))
        .with_context(|| {
            format!("{primary}: stdout did not close; a descendant may still be running")
        })?
        .with_context(|| primary.clone())?;
    let stderr = err_rx
        .recv_timeout(capture_deadline.saturating_duration_since(Instant::now()))
        .with_context(|| {
            format!("{primary}: stderr did not close; a descendant may still be running")
        })?
        .with_context(|| primary.clone())?;
    out_thread
        .join()
        .map_err(|_| anyhow::anyhow!("stdout reader panicked"))?;
    err_thread
        .join()
        .map_err(|_| anyhow::anyhow!("stderr reader panicked"))?;
    Ok(Capture {
        status: Some(status),
        stdout,
        stderr,
        cancelled: cancelled || is_cancelled(),
        timed_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io;

    #[test]
    fn live_output_keeps_the_full_stream_and_only_a_bounded_diagnostic_tail() -> Result<()> {
        let mut tiny = std::collections::VecDeque::new();
        assert!(!append_tail(&mut tiny, b"xy", 3));
        assert!(append_tail(&mut tiny, b"abcdefgh", 3));
        assert_eq!(tiny.make_contiguous(), b"fgh");
        assert!(append_tail(&mut tiny, b"i", 3));
        assert_eq!(tiny.make_contiguous(), b"ghi");
        let mut raw = vec![b'x'; OUTPUT_LIMIT + 2];
        raw.extend_from_slice("更新完成".as_bytes());
        let mut actual = Vec::new();
        let tail = stream(raw.as_slice(), &mut actual)?;
        assert_eq!(actual, raw);
        assert_eq!(tail, &raw[raw.len() - 16 * 1024..]);
        let mut input = raw.as_slice();
        assert!(stream(&mut input, &mut [0u8; 1][..]).is_err());
        assert!(input.is_empty());
        Ok(())
    }
    struct Broken;
    impl Read for Broken {
        fn read(&mut self, _: &mut [u8]) -> io::Result<usize> {
            Err(io::Error::other("injected pipe error"))
        }
    }

    #[test]
    fn shared_drain_retries_interruption_and_retains_partial_failure_and_eof() {
        struct Pipe(usize);
        impl Read for Pipe {
            fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
                self.0 += 1;
                match self.0 {
                    1 | 3 => Err(io::ErrorKind::Interrupted.into()),
                    2 | 4 => {
                        buf[0] = self.0 as u8;
                        Ok(1)
                    }
                    _ => Err(io::ErrorKind::BrokenPipe.into()),
                }
            }
        }
        let mut chunks = Vec::new();
        let fault = drain_pipe(Pipe(0), |chunk| chunks.extend_from_slice(chunk)).unwrap_err();
        assert_eq!(fault.kind(), io::ErrorKind::BrokenPipe);
        assert_eq!(chunks, [2, 4]);
        let mut long = io::Cursor::new(vec![0u8; OUTPUT_LIMIT + 1]);
        assert!(capture(&mut long, OUTPUT_LIMIT).is_err());
        assert_eq!(long.position(), (OUTPUT_LIMIT + 1) as u64);
    }

    #[test]
    fn capture_failures_and_limits_are_errors() {
        assert!(capture(Broken, OUTPUT_LIMIT).is_err());
        assert!(capture(io::Cursor::new(vec![b'x'; OUTPUT_LIMIT + 1]), OUTPUT_LIMIT).is_err());
    }

    #[test]
    fn checked_file_input_and_provider_limits_survive_the_child_boundary() -> Result<()> {
        use std::io::Seek;
        const MODE: &str = "STUDIO_TEST_BOUNDED_FILE_INPUT";
        if let Ok(mode) = std::env::var(MODE) {
            let mut bytes = Vec::new();
            io::stdin().read_to_end(&mut bytes)?;
            ensure!(bytes == "合成输入".as_bytes(), "Unexpected probe input");
            if mode == "timeout" {
                thread::sleep(Duration::from_secs(4));
            }
            io::stdout().write_all(&vec![b'x'; OUTPUT_LIMIT + 2])?;
            io::stderr().write_all("诊断".as_bytes())?;
            return Ok(());
        }
        let run = |mode: &str, limit, timeout| {
            let mut file = tempfile::tempfile()?;
            file.write_all("合成输入".as_bytes())?;
            file.rewind()?;
            let mut child = Command::new(std::env::current_exe()?);
            child.args(["--exact","process::tests::checked_file_input_and_provider_limits_survive_the_child_boundary","--nocapture"])
                .env(MODE,mode);
            run_bounded(&mut child, timeout, limit, Some(file), || false)
        };
        let timeout = Duration::from_secs(20);
        let output = run("ok", 2 * 1024 * 1024, timeout)?;
        ensure!(
            output.status.is_some_and(|s| s.success()) && output.stdout.len() > OUTPUT_LIMIT,
            "Missing child output"
        );
        assert_eq!(output.stderr, "诊断".as_bytes());
        assert!(run("overflow", 64 * 1024, timeout).is_err());
        let timeout = run("timeout", 2 * 1024 * 1024, Duration::from_millis(250))?;
        assert!(timeout.status.is_some() && timeout.timed_out && !timeout.cancelled);
        Ok(())
    }

    #[test]
    fn shared_wait_leaves_cancellation_and_cleanup_with_the_child_owner() -> Result<()> {
        const KEY: &str = "STUDIO_TEST_WAIT_POLICY";
        if std::env::var_os(KEY).is_some() {
            let mut byte = [0u8];
            io::stdin().read_exact(&mut byte)?;
            assert_eq!(byte, [7]);
            return Ok(());
        }
        let mut child = Command::new(std::env::current_exe()?)
            .args([
                "--exact",
                "process::tests::shared_wait_leaves_cancellation_and_cleanup_with_the_child_owner",
            ])
            .env(KEY, "true")
            .stdin(Stdio::piped())
            .stdout(Stdio::null())
            .spawn()?;
        let interval = Duration::from_millis(10);
        let timeout = Duration::from_secs(8);
        assert!(matches!(
            wait_child(&mut child, timeout, interval, || true)?,
            Wait::Interrupted {
                cancelled: true,
                timed_out: false
            }
        ));
        assert!(matches!(
            wait_child(&mut child, Duration::ZERO, interval, || false)?,
            Wait::Interrupted {
                cancelled: false,
                timed_out: true
            }
        ));
        let mut count = 0;
        let error = wait_observed(
            &mut child,
            timeout,
            interval,
            || false,
            |_| {
                count += 1;
                if count == 2 {
                    Err(io::Error::other("observation failed"))
                } else {
                    Ok(())
                }
            },
        )
        .unwrap_err();
        assert_eq!(error.to_string(), "observation failed");
        assert!(child.try_wait()?.is_none());
        child.stdin.take().unwrap().write_all(&[7])?;
        assert!(
            matches!(wait_child(&mut child,timeout,interval,||false)?,Wait::Exited(s) if s.success())
        );
        assert!(
            matches!(wait_child(&mut child,Duration::ZERO,interval,||true)?,Wait::Exited(s) if s.success())
        );
        Ok(())
    }

    #[test]
    fn launch_guard_is_released_on_cancel_error_and_before_child_exit() -> Result<()> {
        const CHILD: &str = "STUDIO_LAUNCH_GUARD_TEST";
        if let Some(path) = std::env::var_os(CHILD) {
            let start = Instant::now();
            while Path::new(&path).exists() {
                ensure!(
                    start.elapsed() < Duration::from_secs(5),
                    "Parent held the guard through child execution"
                );
                thread::sleep(Duration::from_millis(10));
            }
            println!("launch guard released");
            return Ok(());
        }
        let timeout = Duration::from_secs(10);
        let root = tempfile::tempdir()?;
        let mut missing = Command::new(root.path().join("no-such-command"));
        for cancel in [true, false] {
            let guard = tempfile::NamedTempFile::new_in(root.path())?;
            let path = guard.path().to_owned();
            let result = run_guarded(&mut missing, timeout, || cancel, guard);
            if cancel {
                assert!(result?.cancelled);
            } else {
                assert!(result.is_err());
            }
            assert!(!path.exists());
        }
        let guard = tempfile::NamedTempFile::new_in(root.path())?;
        let mut child = Command::new(std::env::current_exe()?);
        child
            .args([
                "--exact",
                "process::tests::launch_guard_is_released_on_cancel_error_and_before_child_exit",
                "--nocapture",
            ])
            .env(CHILD, guard.path());
        let output = run_guarded(&mut child, timeout, || false, guard)?;
        assert!(output.status.is_some_and(|s| s.success()));
        assert!(String::from_utf8(output.stdout)?.contains("launch guard released"));
        Ok(())
    }

    #[test]
    fn cancellation_and_relative_commands_never_spawn() -> Result<()> {
        assert!(
            run(
                &mut Command::new("untrusted"),
                Duration::from_secs(1),
                || false
            )
            .is_err()
        );
        let mut missing =
            Command::new(std::env::current_exe()?.with_file_name("intentionally-absent"));
        let result = run(&mut missing, Duration::from_secs(1), || true)?;
        assert!(result.cancelled && !result.timed_out && result.status.is_none());
        assert!(run(&mut missing, Duration::from_secs(1), || false).is_err());
        Ok(())
    }
}
