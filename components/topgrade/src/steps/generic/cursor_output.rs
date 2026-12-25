#[cfg(windows)]
use std::process::Output;

#[cfg(windows)]
use color_eyre::eyre::{Result, ensure};

#[cfg(windows)]
use crate::command::display_output;
#[cfg(windows)]
use crate::error::TopgradeError;
#[cfg(windows)]
use crate::executor::{Executor, ExecutorOutput};

#[cfg(windows)]
pub(super) fn run(command: &mut Executor, verbose: bool) -> Result<()> {
    let ExecutorOutput::Wet(mut output) = command.output()? else {
        return Ok(());
    };
    let result = check_update(&output);
    compact_notice(&mut output.stderr, !verbose && result.is_ok());
    display_output(&output)?;
    result
}

#[cfg(windows)]
fn check_update(output: &Output) -> Result<()> {
    if !output.status.success() {
        return Err(TopgradeError::ProcessFailed("Cursor --update-extensions".into(), output.status).into());
    }
    // Like the macOS CLI, Cursor can report a per-extension failure and still exit zero.
    for stream in [&output.stdout, &output.stderr] {
        ensure!(
            !stream.split(|&byte| byte == b'\n').any(extension_error),
            "Cursor reported an extension update failure"
        );
    }
    Ok(())
}

pub(super) fn extension_error(line: &[u8]) -> bool {
    line.trim_ascii_start().starts_with(b"Error while updating extension ")
}

pub(super) fn compact_notice(stderr: &mut Vec<u8>, compact: bool) {
    if compact && only_url_notice(stderr) {
        *stderr = b"Cursor CLI uses deprecated url.parse() (DEP0169). Use --verbose for details.\n".to_vec();
    }
}

const NOTICE: &str = "[DEP0169] DeprecationWarning: `url.parse()` behavior is not standardized and prone to errors that have security implications. Use the WHATWG URL API instead. CVEs are not issued for `url.parse()` vulnerabilities.";
const TRACE: &str = "(Use `Cursor --trace-deprecation ...` to show where the warning was created)";

// Only shorten Cursor's complete, standalone diagnostic. Mixed or changed output is replayed verbatim.
fn only_url_notice(stderr: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(stderr) else {
        return false;
    };
    let mut lines = text.lines();
    let Some((pid, message)) = lines.next().and_then(|s| s.strip_prefix("(node:")?.split_once(") ")) else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && message == NOTICE
        && lines.next() == Some(TRACE)
        && lines.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[cfg(windows)]
    use std::os::windows::process::ExitStatusExt;
    #[cfg(windows)]
    use std::process::ExitStatus;

    #[test]
    fn recognizes_only_the_standalone_cursor_notice() {
        let notice = format!("(node:123) {NOTICE}\r\n{TRACE}\r\n");
        assert!(only_url_notice(notice.as_bytes()));
        let mut stderr = notice.as_bytes().to_vec();
        compact_notice(&mut stderr, false);
        assert_eq!(stderr, notice.as_bytes());
        compact_notice(&mut stderr, true);
        assert!(stderr.starts_with(b"Cursor CLI uses deprecated"));
        assert!(only_url_notice(notice.replace("\r\n", "\n").as_bytes()));
        assert!(!only_url_notice(format!("{notice}another warning").as_bytes()));
        assert!(!only_url_notice(notice.replace("Cursor", "Code").as_bytes()));
        assert!(!only_url_notice(notice.replace("DEP0169", "DEP9999").as_bytes()));
        assert!(!only_url_notice(b"\xff"));
    }

    #[cfg(windows)]
    #[test]
    fn checks_exit_status_and_both_streams_for_extension_errors() {
        let mut output = Output {
            status: ExitStatus::from_raw(0),
            stdout: b"No extension to update\n".to_vec(),
            stderr: format!("(node:123) {NOTICE}\n{TRACE}\n").into_bytes(),
        };
        assert!(check_update(&output).is_ok());
        let error = b"progress\r\n  Error while updating extension example.test: aborted\n";
        output.stdout = error.to_vec();
        assert!(check_update(&output).is_err());
        output.stdout.clear();
        output.stderr = error.to_vec();
        assert!(check_update(&output).is_err());
        output.stderr.clear();
        output.status = ExitStatus::from_raw(1);
        assert!(check_update(&output).is_err());
    }
}
