//! Utilities for running commands and providing user-friendly error messages.

use std::ffi::OsStr;
use std::fmt::Display;
use std::io::{self, Write as _};
use std::process::Child;
use std::process::{Command, ExitStatus, Output};

use color_eyre::eyre;
use color_eyre::eyre::Context;
use color_eyre::eyre::eyre;

use crate::error::TopgradeError;

use tracing::debug;

/// Normalize progress and color sequences only for interpreting diagnostics.
/// Child output sent to the terminal remains byte-for-byte unchanged.
pub(crate) fn diagnostic_lines(text: &str) -> String {
    studio_core::diagnostics::without_ansi(text).replace('\r', "\n")
}

/// Use for failures where both captured streams are diagnostics. Commands
/// which parse stderr as a protocol must continue to receive it verbatim.
pub(crate) fn output_error(output: &Output, command: &str) -> eyre::Report {
    output_error_with(output, command, String::from_utf8_lossy)
}

pub(crate) fn output_error_with<'a, T: AsRef<str>>(
    output: &'a Output,
    command: &str,
    decode: impl Fn(&'a [u8]) -> T,
) -> eyre::Report {
    let stdout = decode(&output.stdout);
    let stderr = decode(&output.stderr);
    let (out, err) = (stdout.as_ref(), stderr.as_ref());
    let mut details = String::with_capacity(out.len() + err.len() + 1);
    details.push_str(out);
    details.push_str(err);
    // Don't let unterminated stdout hide a leading option in stderr, or
    // separate a sensitive field that was already recognizable across streams.
    if !out.is_empty()
        && !err.is_empty()
        && !out.ends_with(['\n', '\r'])
        && !studio_core::diagnostics::sensitive(&details)
    {
        details.insert(out.len(), '\n');
    }
    TopgradeError::ProcessFailedWithOutput(command.into(), output.status, details).into()
}

/// For failure messages only. Live child streams go to display_output.
pub(crate) fn describe_output(output: &Output) -> String {
    format!(
        "{}; stdout: {}; stderr: {}",
        output.status,
        studio_core::diagnostics::text(&String::from_utf8_lossy(&output.stdout)),
        studio_core::diagnostics::text(&String::from_utf8_lossy(&output.stderr))
    )
}

/// Show the captured output before interpreting a command's update result.
pub fn display_output(output: &Output) -> io::Result<()> {
    let mut stdout = io::stdout().lock();
    stdout.write_all(&output.stdout)?;
    stdout.flush()?;
    let mut stderr = io::stderr().lock();
    stderr.write_all(&output.stderr)?;
    stderr.flush()
}

/// Like [`Output`], but UTF-8 decoded.
#[derive(Clone, PartialEq, Eq)]
pub struct Utf8Output {
    pub status: ExitStatus,
    pub stdout: String,
    pub stderr: String,
}

impl TryFrom<Output> for Utf8Output {
    type Error = eyre::Error;

    fn try_from(Output { status, stdout, stderr }: Output) -> Result<Self, Self::Error> {
        let stdout =
            String::from_utf8(stdout).map_err(|err| eyre!("Stdout contained invalid UTF-8: {}", err.utf8_error()))?;
        let stderr =
            String::from_utf8(stderr).map_err(|err| eyre!("Stderr contained invalid UTF-8: {}", err.utf8_error()))?;
        Ok(Utf8Output { status, stdout, stderr })
    }
}

impl TryFrom<&Output> for Utf8Output {
    type Error = eyre::Error;

    fn try_from(output: &Output) -> Result<Self, Self::Error> {
        output.clone().try_into()
    }
}

impl std::fmt::Debug for Utf8Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Utf8Output")
            .field("status", &self.status)
            .field("stdout", &studio_core::diagnostics::text(&self.stdout))
            .field("stderr", &studio_core::diagnostics::text(&self.stderr))
            .finish()
    }
}
impl Display for Utf8Output {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(studio_core::diagnostics::text(&self.stdout))
    }
}

/// Extension trait for [`Command`], adding helpers to gather output while checking the exit
/// status.
///
/// These also give us significantly better error messages, which include:
///
/// 1. The command and arguments that were executed, escaped with familiar `sh` syntax.
/// 2. The exit status of the command or the signal that killed it.
/// 3. If we were capturing the output of the command, rather than forwarding it to the user's
///    stdout/stderr, the error message includes the command's stdout and stderr output.
///
/// Additionally, executing commands with these methods will log the command at debug-level,
/// useful when gathering error reports.
pub trait CommandExt {
    type Child;

    /// Like [`Command::output`], but checks the exit status and provides nice error messages.
    ///
    /// Returns an `Err` if the command failed to execute or returned a non-zero exit code.
    #[track_caller]
    fn output_checked(&mut self) -> eyre::Result<Output> {
        self.output_checked_with(|output: &Output| if output.status.success() { Ok(()) } else { Err(()) })
    }

    /// Like [`output_checked`], but also decodes Stdout and Stderr as UTF-8.
    ///
    /// Returns an `Err` if the command failed to execute, returned a non-zero exit code, or if the
    /// output contains invalid UTF-8.
    #[track_caller]
    fn output_checked_utf8(&mut self) -> eyre::Result<Utf8Output> {
        let output = self.output_checked()?;
        output.try_into()
    }

    /// Like [`output_checked`] but a closure determines if the command failed instead of
    /// [`ExitStatus::success`].
    ///
    /// Returns an `Err` if the command failed to execute or if `succeeded` returns an `Err`.
    /// (This lets the caller substitute their own notion of "success" instead of assuming
    /// non-zero exit codes indicate success.)
    #[track_caller]
    fn output_checked_with(&mut self, succeeded: impl Fn(&Output) -> Result<(), ()>) -> eyre::Result<Output>;

    /// Like [`Command::status`], but gives a nice error message if the status is unsuccessful
    /// rather than returning the [`ExitStatus`].
    ///
    /// Returns `Ok` if the command executes successfully, returns `Err` if the command fails to
    /// execute or returns a non-zero exit code.
    #[track_caller]
    fn status_checked(&mut self) -> eyre::Result<()> {
        self.status_checked_with(|status| if status.success() { Ok(()) } else { Err(()) })
    }

    /// Like [`status_checked`], but gives a nice error message if the status is unsuccessful
    /// rather than returning the [`ExitStatus`].
    ///
    /// Returns `Ok` if the command executes successfully, returns `Err` if the command fails to
    /// execute or if `succeeded` returns an `Err`.
    /// (This lets the caller substitute their own notion of "success" instead of assuming
    /// non-zero exit codes indicate success.)
    #[track_caller]
    fn status_checked_with(&mut self, succeeded: impl Fn(ExitStatus) -> Result<(), ()>) -> eyre::Result<()>;

    /// Like [`Command::spawn`], but gives a nice error message if the command fails to
    /// execute.
    #[track_caller]
    #[allow(dead_code)]
    fn spawn_checked(&mut self) -> eyre::Result<Self::Child>;
}

impl CommandExt for Command {
    type Child = Child;

    fn output_checked_with(&mut self, succeeded: impl Fn(&Output) -> Result<(), ()>) -> eyre::Result<Output> {
        let command = log(self);

        // This is where we implement `output_checked`, which is what we prefer to use instead of
        // `output`, so we allow `Command::output` here.
        #[expect(clippy::disallowed_methods)]
        let output = self
            .output()
            .with_context(|| format!("Failed to execute `{command}`"))?;

        if succeeded(&output).is_ok() {
            Ok(output)
        } else {
            let mut message = format!("Command failed: `{command}`");
            let stderr = String::from_utf8_lossy(&output.stderr);
            let stdout = String::from_utf8_lossy(&output.stdout);

            let stdout_trimmed = studio_core::diagnostics::text(stdout.trim());
            if !stdout_trimmed.is_empty() {
                message.push_str(&format!("\n\nStdout:\n{stdout_trimmed}"));
            }
            let stderr_trimmed = studio_core::diagnostics::text(stderr.trim());
            if !stderr_trimmed.is_empty() {
                message.push_str(&format!("\n\nStderr:\n{stderr_trimmed}"));
            }

            let (program, _) = get_program_and_args(self);
            let err = TopgradeError::ProcessFailedWithOutput(program, output.status, stderr.into_owned());

            let ret = Err(err).with_context(|| message);
            debug!("Command failed: {command} ({})", output.status);
            ret
        }
    }

    fn status_checked_with(&mut self, succeeded: impl Fn(ExitStatus) -> Result<(), ()>) -> eyre::Result<()> {
        let command = log(self);
        let message = format!("Failed to execute `{command}`");

        // This is where we implement `status_checked`, which is what we prefer to use instead of
        // `status`, so we allow `Command::status` here.
        #[expect(clippy::disallowed_methods)]
        let status = self.status().with_context(|| message.clone())?;

        if succeeded(status).is_ok() {
            Ok(())
        } else {
            let (program, _) = get_program_and_args(self);
            let err = TopgradeError::ProcessFailed(program, status);
            let ret = Err(err).with_context(|| format!("Command failed: `{command}`"));
            debug!("Command failed: {command} ({status})");
            ret
        }
    }

    fn spawn_checked(&mut self) -> eyre::Result<Self::Child> {
        let command = log(self);
        let message = format!("Failed to execute `{command}`");

        // This is where we implement `spawn_checked`, which is what we prefer to use instead of
        // `spawn`, so we allow `Command::spawn` here.
        #[expect(clippy::disallowed_methods)]
        {
            self.spawn().with_context(|| message.clone())
        }
    }
}

fn get_program_and_args(cmd: &Command) -> (String, String) {
    // We're not doing anything weird with commands that are invalid UTF-8, so this is fine.
    let program = studio_core::diagnostics::text(&cmd.get_program().to_string_lossy()).to_owned();
    let args = display_arguments(cmd.get_args());
    (program, args)
}

pub(crate) fn format_program_and_args(cmd: &Command) -> String {
    let (program, args) = get_program_and_args(cmd);
    if args.is_empty() {
        program
    } else {
        format!("{program} {args}")
    }
}

fn log(cmd: &Command) -> String {
    let command = format_program_and_args(cmd);
    debug!("Executing command `{command}`");
    command
}

/// Render diagnostics only. The actual argv, environment and child streams
/// are never reconstructed from this deliberately lossy representation.
pub(crate) fn display_arguments(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> String {
    shell_words::join(studio_core::diagnostics::arguments(args))
}

#[test]
fn command_displays_keep_unicode_but_hide_credentials_and_headers() {
    let args = [
        "--version",
        "合成 目录",
        "--token",
        "fixture1",
        "Api_Key=fixture2",
        "-H",
        "If-Range: fixture3",
        "--header=fixture4",
        "https://user:fixture5@example.invalid/x",
        "https://example.invalid/data?signature=fixture6",
        "-c",
        "tool --Password fixture7",
    ];
    let log = display_arguments(args);
    assert!(!log.contains("fixture"), "{log}");
    assert!(log.contains("合成 目录") && log.contains("--version"));
    assert_eq!(args[3], "fixture1");
}

#[test]
fn combined_failures_keep_stream_boundaries_and_protect_split_fields() {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    for (out, err, combined, hide) in [
        ("目录", "--header fixture-value", "目录\n--header fixture-value", true),
        ("pass", "word=fixture-value", "password=fixture-value", true),
        ("目录\r\n", "警告", "目录\r\n警告", false),
        ("", "警告", "警告", false),
        ("目录", "", "目录", false),
    ] {
        let output = Output {
            status: ExitStatus::from_raw(256),
            stdout: out.as_bytes().to_vec(),
            stderr: err.as_bytes().to_vec(),
        };
        let error = output_error(&output, "probe");
        let Some(TopgradeError::ProcessFailedWithOutput(command, status, details)) =
            error.downcast_ref::<TopgradeError>()
        else {
            panic!("missing process outcome");
        };
        assert_eq!(command, "probe");
        assert_eq!(*status, output.status);
        assert_eq!(details, combined);
        let message = format!("{error:?} {error}");
        assert!(!message.contains("fixture-value"));
        assert_eq!(message.contains("<redacted>"), hide);
        assert_eq!(output.stdout, out.as_bytes());
        assert_eq!(output.stderr, err.as_bytes());
    }
}

#[test]
fn checked_failure_keeps_raw_status_and_parser_input_only() {
    #[cfg(unix)]
    use std::os::unix::process::ExitStatusExt;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    let output = Output {
        status: ExitStatus::from_raw(256),
        stdout: "目录 1.2.3".as_bytes().to_vec(),
        stderr: b"Authorization: Bearer fixture-key".to_vec(),
    };
    let details = describe_output(&output);
    assert!(!details.contains("fixture-key") && details.contains("目录 1.2.3"));
    let parsed = Utf8Output::try_from(&output).unwrap();
    assert!(!format!("{parsed:?}").contains("fixture-key"));
    let err = TopgradeError::ProcessFailedWithOutput("probe".into(), parsed.status, parsed.stderr);
    assert!(!format!("{err:?} {err}").contains("fixture-key"));
    let TopgradeError::ProcessFailedWithOutput(_, status, parser_input) = err else {
        unreachable!()
    };
    assert_eq!(parser_input.as_bytes(), output.stderr);
    assert_eq!(status, output.status);
    let bad = b"private-payload\xff".to_vec();
    for (stdout, stderr) in [(bad.clone(), vec![]), (vec![], bad)] {
        let invalid = Output { status, stdout, stderr };
        let error = Utf8Output::try_from(&invalid).unwrap_err().to_string();
        assert!(error.contains("UTF-8") && !error.contains("private-payload"));
        assert_eq!(error, Utf8Output::try_from(invalid).unwrap_err().to_string());
    }
}
