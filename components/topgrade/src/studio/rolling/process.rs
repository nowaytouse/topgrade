use std::{
    env,
    io::{self, Read},
    os::unix::process::CommandExt as _,
    path::Path,
    process::{Command, ExitStatus, Stdio},
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};

use color_eyre::eyre::{Context, ContextCompat, Result};
use nix::{
    sys::signal::{Signal, killpg},
    unistd::Pid,
};

use crate::command::CommandExt as _;

pub(super) const QUERY_TIMEOUT: Duration = Duration::from_secs(30);
pub(super) const UPDATE_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const MAX_OUTPUT: u64 = 8 * 1024 * 1024;
pub(super) use crate::maintenance::dependencies::find_tool;
use crate::studio::proxy::Route;

#[expect(
    clippy::disallowed_methods,
    reason = "trusted terminal package managers need the user's PATH and language toolchain settings"
)]
pub(super) fn command(executable: &Path, root: &Path) -> Command {
    let mut command = Command::new(executable);
    command
        .current_dir(root)
        .process_group(0)
        .stdin(Stdio::null())
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0");
    crate::steps::git::scope_command(&mut command);
    static ROUTE: OnceLock<Route> = OnceLock::new();
    ROUTE.get_or_init(Route::rolling).apply(&mut command);
    command
}

pub(super) fn pinact_auth(command: &mut Command, repo: &Path) -> Result<()> {
    if env::var_os("PINACT_GITHUB_TOKEN").is_none()
        && env::var_os("GITHUB_TOKEN").is_none()
        && let Some(gh) = find_tool("gh")?
    {
        let mut auth = self::command(&gh, repo);
        auth.args(["auth", "token"]).env("GH_PROMPT_DISABLED", "1");
        let auth = capture(auth, QUERY_TIMEOUT)?;
        let token = auth.stdout.trim();
        if auth.status.success() && !token.is_empty() && !token.contains(char::is_whitespace) {
            command.env("PINACT_GITHUB_TOKEN", token);
        }
    }
    Ok(())
}

pub(super) struct Output {
    pub(super) status: ExitStatus,
    pub(super) stdout: String,
    pub(super) stderr: String,
}

impl Output {
    pub(super) fn contains_any(&self, tokens: &[&str]) -> bool {
        [&self.stdout, &self.stderr]
            .into_iter()
            .map(|stream| stream.to_ascii_lowercase())
            .any(|stream| tokens.iter().any(|token| stream.contains(token)))
    }
}

fn read_pipe(pipe: impl Read + Send + 'static) -> mpsc::Receiver<Result<String>> {
    let (send, receive) = mpsc::sync_channel(1);
    thread::spawn(move || {
        let read = || -> Result<String> {
            let bytes = studio_core::input::bounded(pipe, MAX_OUTPUT)
                .wrap_err("Dependency command exceeded its output limit or its pipe failed")?;
            Ok(String::from_utf8_lossy(&bytes).into_owned())
        };
        let _ = send.send(read());
    });
    receive
}

#[derive(Debug, thiserror::Error)]
#[error("Dependency command exceeded its time limit ({0:?})")]
pub(super) struct CommandTimeout(Duration);

pub(super) fn capture(mut command: Command, timeout: Duration) -> Result<Output> {
    command.stdout(Stdio::piped()).stderr(Stdio::piped());
    let mut child = command.spawn_checked()?;
    let pgid = Pid::from_raw(i32::try_from(child.id())?);
    let stop_group = || {
        if let Err(error) = killpg(pgid, Signal::SIGKILL)
            && error != nix::errno::Errno::ESRCH
        {
            return Err(io::Error::from_raw_os_error(error as i32));
        }
        Ok(())
    };
    let result = (|| {
        let stdout = read_pipe(child.stdout.take().context("Missing dependency command stdout")?);
        let stderr = read_pipe(child.stderr.take().context("Missing dependency command stderr")?);
        use studio_core::process::{Wait, wait_child};
        let status = match wait_child(
            &mut child,
            timeout,
            Duration::from_millis(100),
            crate::ctrlc::interrupted,
        )? {
            Wait::Exited(status) => status,
            Wait::Interrupted { cancelled: true, .. } => color_eyre::eyre::bail!("Dependency command interrupted"),
            Wait::Interrupted { .. } => return Err(CommandTimeout(timeout).into()),
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        Ok(Output {
            status,
            stdout: stdout
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .wrap_err("Dependency command stdout did not close")??,
            stderr: stderr
                .recv_timeout(deadline.saturating_duration_since(Instant::now()))
                .wrap_err("Dependency command stderr did not close")??,
        })
    })();
    if result.is_err() {
        let termination = stop_group();
        let wait = child.wait();
        termination?;
        wait?;
    }
    result
}
