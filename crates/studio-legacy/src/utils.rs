use chrono::Local;
use std::collections::VecDeque;
use std::io::Read;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, channel};
use std::thread;
use std::time::{Duration, Instant};

const MAX_CAPTURE_BYTES: usize = 512 * 1024;

pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    studio_core::write_atomic(path, bytes)
}

#[derive(Debug, Clone, Default)]
pub struct CancellationToken(Arc<AtomicBool>);

impl CancellationToken {
    pub fn from_shared(cancel: Arc<AtomicBool>) -> Self {
        Self(cancel)
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
    }

    pub fn shared(&self) -> &Arc<AtomicBool> {
        &self.0
    }
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CommandState {
    Exited,
    TimedOut,
    Cancelled,
    SpawnFailed,
    WaitFailed,
    OutputFailed,
}

#[derive(Debug, Clone)]
pub struct CommandResult {
    pub state: CommandState,
    pub exit_code: Option<i32>,
    pub output: String,
}

impl CommandResult {
    pub fn succeeded(&self) -> bool {
        self.state == CommandState::Exited && self.exit_code == Some(0)
    }

    pub fn succeeded_or_reboot_required(&self) -> bool {
        self.state == CommandState::Exited && matches!(self.exit_code, Some(0 | 3010))
    }

    pub fn cancelled(&self) -> bool {
        self.state == CommandState::Cancelled
    }

    pub fn diagnostic(&self) -> &str {
        studio_core::diagnostics::text(&self.output)
            .trim()
            .lines()
            .last()
            .unwrap_or("无诊断输出")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LogLevel {
    Info,
    Ok,
    Warn,
    Error,
    Start,
    End,
}

#[derive(Debug, Clone)]
pub struct LogMessage {
    pub time: String,
    pub level: LogLevel,
    pub message: String,
}

impl LogMessage {
    pub fn new(level: LogLevel, message: impl Into<String>) -> Self {
        Self {
            time: Local::now().format("%H:%M:%S").to_string(),
            level,
            message: studio_core::diagnostics::text(&message.into()).to_owned(),
        }
    }
}

pub fn is_admin() -> bool {
    #[cfg(target_os = "windows")]
    {
        use winreg::RegKey;
        use winreg::enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WRITE};

        RegKey::predef(HKEY_LOCAL_MACHINE)
            .open_subkey_with_flags("SOFTWARE", KEY_READ | KEY_WRITE)
            .is_ok()
    }

    #[cfg(not(target_os = "windows"))]
    {
        true
    }
}

pub fn run_native_cmd(
    program: &str,
    args: &[&str],
    cancellation: &CancellationToken,
) -> CommandResult {
    run_native_cmd_timeout(program, args, 60, cancellation)
}

pub fn run_native_cmd_timeout(
    program: &str,
    args: &[&str],
    timeout_secs: u64,
    cancellation: &CancellationToken,
) -> CommandResult {
    captured_command(program, args, timeout_secs, cancellation, false)
}

/// Keep the existing process group, bounded drain, timeout and cancellation
/// rules. Only stdout can provide an installation or absence decision.
pub(crate) fn inventory_command(
    program: &str,
    args: &[&str],
    timeout_secs: u64,
    cancellation: &CancellationToken,
) -> CommandResult {
    captured_command(program, args, timeout_secs, cancellation, true)
}

fn captured_command(
    program: &str,
    args: &[&str],
    timeout_secs: u64,
    cancellation: &CancellationToken,
    inventory: bool,
) -> CommandResult {
    if cancellation.is_cancelled() {
        return CommandResult {
            state: CommandState::Cancelled,
            exit_code: None,
            output: "操作已取消".to_string(),
        };
    }

    let (mut command, launch_guard) = match command_with_tool_paths(program) {
        Ok(command) => command,
        Err(error) => {
            return CommandResult {
                state: CommandState::SpawnFailed,
                exit_code: None,
                output: format!("无法构造 {program} 子进程环境：{error}"),
            };
        }
    };
    command
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }

    let mut child = match studio_core::process::spawn_guarded(&mut command, launch_guard) {
        Ok(child) => child,
        Err(error) => {
            return CommandResult {
                state: CommandState::SpawnFailed,
                exit_code: None,
                output: format!("无法启动 {program}: {error}"),
            };
        }
    };

    let stdout = child.stdout.take().map(spawn_pipe_reader);
    let stderr = child.stderr.take().map(spawn_pipe_reader);
    use studio_core::process::{Wait, wait_child};
    let (state, exit_code, wait_error) = match wait_child(
        &mut child,
        Duration::from_secs(timeout_secs),
        Duration::from_millis(75),
        || cancellation.is_cancelled(),
    ) {
        Ok(Wait::Exited(status)) => (CommandState::Exited, status.code(), None),
        Ok(Wait::Interrupted {
            cancelled: true, ..
        }) => {
            terminate_process_tree(&mut child);
            (
                CommandState::Cancelled,
                None,
                Some("操作已取消".to_string()),
            )
        }
        Ok(Wait::Interrupted { .. }) => {
            terminate_process_tree(&mut child);
            (
                CommandState::TimedOut,
                None,
                Some(format!("执行超时（{timeout_secs} 秒），已请求终止进程树")),
            )
        }
        Err(error) => {
            terminate_process_tree(&mut child);
            (CommandState::WaitFailed, None, Some(error.to_string()))
        }
    };

    // shortcut: inherited pipes can outlive this deadline; use cancellable I/O when supporting persistent descendants.
    let output_deadline = Instant::now() + Duration::from_secs(2);
    let stdout = receive_capture(stdout, output_deadline);
    let stderr = receive_capture(stderr, output_deadline);
    if inventory && state == CommandState::Exited {
        return finish_inventory(
            exit_code,
            stdout,
            stderr,
            program == "uv" && args.starts_with(&["tool", "list"]),
        );
    }
    finish_command(state, exit_code, wait_error, stdout, stderr)
}

fn finish_inventory(
    code: Option<i32>,
    stdout: PipeCapture,
    stderr: PipeCapture,
    uv: bool,
) -> CommandResult {
    if !stdout.truncated
        && !stderr.truncated
        && stdout.error.is_none()
        && stderr.error.is_none()
        && let (Ok(text), Ok(diagnostics)) = (
            String::from_utf8(stdout.bytes),
            String::from_utf8(stderr.bytes),
        )
        && !text.contains(['\0', '\u{fffd}'])
        && (diagnostics.trim().is_empty()
            || (uv && code == Some(0) && studio_core::uv::explicit_empty(&text, &diagnostics)))
    {
        return CommandResult {
            state: CommandState::Exited,
            exit_code: code,
            output: text,
        };
    }
    CommandResult {
        state: CommandState::OutputFailed,
        exit_code: code,
        output: "Provider inventory was incomplete or reported diagnostics".into(),
    }
}

#[test]
fn an_inventory_cannot_be_made_out_of_stderr_or_a_truncated_tail() {
    let pipe = |text: &[u8]| PipeCapture {
        bytes: text.to_vec(),
        ..Default::default()
    };
    let result = finish_inventory(
        Some(0),
        pipe(b"foo v1.2.3:\n    foo.exe\n"),
        pipe(b""),
        false,
    );
    assert!(result.succeeded());
    assert_eq!(result.output, "foo v1.2.3:\n    foo.exe\n");
    for (stdout, stderr) in [
        (pipe(b""), pipe(b"Git Git.Git 2.0 winget")),
        (pipe(b"\xff"), pipe(b"")),
        (pipe(b""), pipe(b"No tools installed\n")),
        (
            PipeCapture {
                truncated: true,
                ..pipe(b"git")
            },
            pipe(b""),
        ),
        (
            pipe(b""),
            PipeCapture {
                error: Some("read error".into()),
                ..Default::default()
            },
        ),
    ] {
        assert_eq!(
            finish_inventory(Some(0), stdout, stderr, false).state,
            CommandState::OutputFailed
        );
    }
    assert!(finish_inventory(Some(0), pipe(b""), pipe(b"No tools installed\n"), true).succeeded());
}

#[derive(Default)]
struct PipeCapture {
    bytes: Vec<u8>,
    truncated: bool,
    error: Option<String>,
}

fn receive_capture(reader: Option<Receiver<PipeCapture>>, deadline: Instant) -> PipeCapture {
    let result = match reader {
        Some(reader) => reader
            .recv_timeout(deadline.saturating_duration_since(Instant::now()))
            .map_err(|error| match error {
                std::sync::mpsc::RecvTimeoutError::Timeout => "等待输出读取超时".to_string(),
                std::sync::mpsc::RecvTimeoutError::Disconnected => {
                    "输出读取线程异常退出".to_string()
                }
            }),
        None => Err("无法取得输出管道".to_string()),
    };
    result.unwrap_or_else(|error| PipeCapture {
        error: Some(error),
        ..PipeCapture::default()
    })
}

fn spawn_pipe_reader(pipe: impl Read + Send + 'static) -> Receiver<PipeCapture> {
    let (sender, receiver) = channel();
    thread::spawn(move || {
        let mut kept = VecDeque::with_capacity(MAX_CAPTURE_BYTES);
        let mut truncated = false;
        let error = studio_core::process::drain_pipe(pipe, |bytes| {
            truncated |= studio_core::process::append_tail(&mut kept, bytes, MAX_CAPTURE_BYTES);
        })
        .err()
        .map(|error| error.to_string());

        let _ = sender.send(PipeCapture {
            bytes: kept.into_iter().collect(),
            truncated,
            error,
        });
    });
    receiver
}

fn finish_command(
    state: CommandState,
    exit_code: Option<i32>,
    wait_error: Option<String>,
    stdout: PipeCapture,
    stderr: PipeCapture,
) -> CommandResult {
    let capture_failed = stdout.error.is_some() || stderr.error.is_some();
    let truncated = stdout.truncated || stderr.truncated;
    let mut bytes = stdout.bytes;
    if !bytes.is_empty() && !stderr.bytes.is_empty() {
        bytes.push(b'\n');
    }
    bytes.extend(stderr.bytes);

    let mut output = String::from_utf8_lossy(&bytes).trim().to_string();
    if truncated {
        let notice = "[较早的命令输出已截断]";
        output = if output.is_empty() {
            notice.to_string()
        } else {
            format!("{notice}\n{output}")
        };
    }
    for (stream, error) in [("stdout", stdout.error), ("stderr", stderr.error)] {
        if let Some(error) = error {
            if !output.is_empty() {
                output.push('\n');
            }
            output.push_str(&format!("{stream} 读取失败：{error}"));
        }
    }
    if let Some(error) = wait_error {
        if !output.is_empty() {
            output.push('\n');
        }
        output.push_str(&error);
    }
    CommandResult {
        state: if state == CommandState::Exited && capture_failed {
            CommandState::OutputFailed
        } else {
            state
        },
        exit_code,
        output,
    }
}

fn terminate_process_tree(child: &mut Child) {
    #[cfg(target_os = "windows")]
    {
        let pid = child.id().to_string();
        use std::os::windows::process::CommandExt;
        if let Ok(program) = studio_platform::system_tool("taskkill.exe")
            && let Ok(mut killer) = Command::new(program)
                .creation_flags(0x0800_0000)
                .args(["/PID", &pid, "/T", "/F"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            && !matches!(
                studio_core::process::wait_child(
                    &mut killer,
                    Duration::from_secs(5),
                    Duration::from_millis(50),
                    || false
                ),
                Ok(studio_core::process::Wait::Exited(_))
            )
        {
            let _ = killer.kill();
            let _ = killer.wait();
        }
    }

    let _ = child.kill();
    let _ = studio_core::process::wait_child(
        child,
        Duration::from_secs(5),
        Duration::from_millis(50),
        || false,
    );
}

#[cfg(not(target_os = "windows"))]
fn command_with_tool_paths(program: &str) -> anyhow::Result<(Command, ())> {
    Ok((Command::new(program), ()))
}

/// Keep the fixed prefix out of cmd.exe argument parsing, including
/// non-ASCII profile names and paths with shell metacharacters.
pub(crate) fn npm_prefix() -> anyhow::Result<std::path::PathBuf> {
    let prefix = studio_core::input::env_directory("APPDATA")?.join("npm");
    if let Some(configured) = std::env::var_os("NPM_CONFIG_PREFIX") {
        let selected =
            studio_core::input::configured_directory("NPM_CONFIG_PREFIX", Some(configured))?;
        anyhow::ensure!(
            selected == prefix,
            "A custom npm prefix requires manual review"
        );
    }
    studio_deployment::npm_tools::check_prefix(&prefix)?;
    Ok(prefix)
}

#[cfg(target_os = "windows")]
fn command_with_tool_paths(
    program: &str,
) -> anyhow::Result<(Command, Option<studio_platform::WinGetAlias>)> {
    command_with_root(program, crate::platform::scoop_root()?)
}

#[cfg(windows)]
fn command_with_root(
    program: &str,
    scoop_root: std::path::PathBuf,
) -> anyhow::Result<(Command, Option<studio_platform::WinGetAlias>)> {
    let alias = studio_platform::WinGetAlias::for_program(Path::new(program))?;
    let lower = program.to_ascii_lowercase();
    let mut command = if let Some(verified) = &alias {
        Command::new(verified.path())
    } else if lower == "scoop.cmd" {
        let script = studio_deployment::scoop_tools::installed_script(&scoop_root)?
            .ok_or_else(|| anyhow::anyhow!("No installed Scoop script"))?;
        let mut command = Command::new(studio_platform::system_tool(
            "WindowsPowerShell/v1.0/powershell.exe",
        )?);
        command
            .args(["-NoLogo", "-NoProfile", "-NonInteractive", "-File"])
            .arg(script);
        command
    } else if lower.ends_with(".cmd") || lower.ends_with(".bat") {
        let mut command = Command::new(studio_platform::system_tool("cmd.exe")?);
        command.args(["/D", "/S", "/C", program]);
        command
    } else if matches!(
        lower.as_str(),
        "cmd.exe"
            | "netsh.exe"
            | "ipconfig.exe"
            | "dism.exe"
            | "powercfg.exe"
            | "fsutil.exe"
            | "defrag.exe"
            | "sfc.exe"
            | "wsl.exe"
            | "curl.exe"
            | "tar.exe"
    ) {
        Command::new(studio_platform::system_tool(&lower)?)
    } else {
        Command::new(program)
    };
    if lower == "npm.cmd" {
        command.env("NPM_CONFIG_PREFIX", npm_prefix()?);
    }
    let mut paths: Vec<_> = std::env::var_os("PATH")
        .map(|value| std::env::split_paths(&value).collect())
        .unwrap_or_default();

    let mut add = |base: Option<std::ffi::OsString>, suffix: &[&str]| {
        if let Some(base) = base {
            let path = suffix
                .iter()
                .fold(std::path::PathBuf::from(base), |path, part| path.join(part));
            if !paths.iter().any(|existing| {
                existing
                    .to_string_lossy()
                    .eq_ignore_ascii_case(&path.to_string_lossy())
            }) {
                paths.push(path);
            }
        }
    };

    add(
        std::env::var_os("LOCALAPPDATA"),
        &["Microsoft", "WindowsApps"],
    );
    add(
        std::env::var_os("LOCALAPPDATA"),
        &["Programs", "Microsoft VS Code", "bin"],
    );
    add(
        std::env::var_os("LOCALAPPDATA"),
        &["Programs", "cursor", "resources", "app", "bin"],
    );
    add(Some(scoop_root.join("shims").into_os_string()), &[]);
    command.env("SCOOP", &scoop_root);
    add(std::env::var_os("USERPROFILE"), &[".cargo", "bin"]);
    add(std::env::var_os("USERPROFILE"), &[".local", "bin"]);
    add(std::env::var_os("APPDATA"), &["npm"]);
    add(std::env::var_os("PROGRAMFILES"), &["Git", "cmd"]);
    add(std::env::var_os("PROGRAMFILES"), &["PowerShell", "7"]);
    add(std::env::var_os("PROGRAMFILES"), &["nodejs"]);
    add(
        std::env::var_os("PROGRAMFILES"),
        &["Microsoft VS Code", "bin"],
    );

    command.env("PATH", std::env::join_paths(paths)?);
    Ok((command, alias))
}

#[cfg(all(test, windows))]
#[test]
fn untrusted_winget_paths_are_rejected_before_any_spawn() -> anyhow::Result<()> {
    let dir = studio_core::output::Workspace::new("fake-winget-")?;
    let decoy = dir.path().join("WinGet.Exe");
    std::fs::write(&decoy, b"not an executable")?;
    assert!(command_with_tool_paths(decoy.to_str().unwrap()).is_err());
    assert!(command_with_tool_paths(r".\winget.exe").is_err());
    Ok(())
}

#[cfg(all(test, windows))]
#[test]
fn native_system_commands_and_batch_wrappers_do_not_use_path() -> anyhow::Result<()> {
    for name in ["cmd.exe", "netsh.exe", "ipconfig.exe", "powercfg.exe"] {
        let (command, _guard) = command_with_tool_paths(name)?;
        assert_eq!(
            Path::new(command.get_program()),
            studio_platform::system_tool(name)?
        );
    }
    for name in ["ignored.cmd", "ignored.BAT"] {
        let (command, _guard) = command_with_tool_paths(name)?;
        assert_eq!(
            Path::new(command.get_program()),
            studio_platform::system_tool("cmd.exe")?
        );
    }
    Ok(())
}

pub(crate) fn reject_links(path: &Path) -> std::io::Result<()> {
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Ok(metadata) => {
                if studio_core::input::is_link(&metadata) {
                    return Err(std::io::Error::other(format!(
                        "Configuration path contains a link: {}",
                        ancestor.display()
                    )));
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

pub(crate) const MAX_CONFIG_BYTES: u64 = 4 * 1024 * 1024;

pub(crate) fn read_bytes_bounded(path: &Path) -> std::io::Result<Vec<u8>> {
    reject_links(path)?;
    if !std::fs::symlink_metadata(path)?.is_file() {
        return Err(std::io::Error::other("Configuration is not a regular file"));
    }
    let bytes = studio_core::input::read_regular(path, MAX_CONFIG_BYTES)?;
    reject_links(path)?;
    Ok(bytes)
}

pub(crate) fn read_config(path: &Path) -> std::io::Result<String> {
    String::from_utf8(read_bytes_bounded(path)?)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))
}

pub(crate) fn prior_config(path: &Path) -> std::io::Result<Option<String>> {
    match read_config(path) {
        Ok(content) => Ok(Some(content)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn prior_bytes(path: &Path) -> std::io::Result<Option<Vec<u8>>> {
    match read_bytes_bounded(path) {
        Ok(bytes) => Ok(Some(bytes)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

pub(crate) fn write_preserving(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    let previous = prior_bytes(path)?;
    write_reviewed(path, bytes, previous.as_deref())
}

// The source of a merge must still be the document being replaced. Absence
// and an existing empty configuration are different review decisions.
pub(crate) fn write_reviewed(
    path: &Path,
    bytes: &[u8],
    previous: Option<&[u8]>,
) -> std::io::Result<()> {
    if bytes.len() as u64 > MAX_CONFIG_BYTES {
        return Err(std::io::Error::other("Updated configuration exceeds 4 MiB"));
    }
    if prior_bytes(path)?.as_deref() != previous {
        return Err(std::io::Error::other("Configuration changed after review"));
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    if let Some(original) = previous {
        if original == bytes {
            return Ok(());
        }
        static BACKUP_SEQUENCE: AtomicU64 = AtomicU64::new(0);
        let mut saved = false;
        for _ in 0..32 {
            let mut name = path
                .file_name()
                .ok_or_else(|| std::io::Error::other("Missing file name"))?
                .to_os_string();
            name.push(format!(
                ".devenv-original-{}-{}-{}",
                chrono::Utc::now().format("%Y%m%dT%H%M%S%fZ"),
                std::process::id(),
                BACKUP_SEQUENCE.fetch_add(1, Ordering::Relaxed)
            ));
            let backup = path.with_file_name(name);
            match studio_core::output::publish(
                &backup,
                original,
                studio_core::output::Policy::Create,
                |_| reject_links(&backup),
            ) {
                Ok(()) => {
                    saved = true;
                    break;
                }
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error),
            }
        }
        if !saved {
            return Err(std::io::Error::other(
                "Unable to reserve original-file backup",
            ));
        }
    }
    studio_core::output::publish(
        path,
        bytes,
        studio_core::output::Policy::Reviewed(previous),
        |_| reject_links(path),
    )
}

pub fn update_managed_block(
    path: &Path,
    start_marker: &str,
    end_marker: &str,
    body: &str,
) -> std::io::Result<bool> {
    checked_managed_block(path, start_marker, end_marker, body, |_| Ok(()))
}

pub(crate) fn checked_managed_block(
    path: &Path,
    start_marker: &str,
    end_marker: &str,
    body: &str,
    check: impl FnOnce(&str) -> std::io::Result<()>,
) -> std::io::Result<bool> {
    if start_marker == end_marker
        || [start_marker, end_marker].iter().any(|marker| {
            marker.is_empty() || marker.contains(['\n', '\r']) || body.contains(*marker)
        })
    {
        return Err(std::io::Error::other(
            "Invalid managed block markers or content",
        ));
    }
    let previous = prior_config(path)?;
    let existing = previous.as_deref().unwrap_or_default();
    let separate_line = |offset: usize, marker: &str| {
        let rest = &existing[offset + marker.len()..];
        (offset == 0 || existing[..offset].ends_with('\n'))
            && (rest.is_empty() || rest.starts_with('\n') || rest.starts_with("\r\n"))
    };
    let block = format!(
        "{}\n{}\n{}",
        start_marker,
        body.trim_matches(['\r', '\n']),
        end_marker
    );

    let updated = match (existing.find(start_marker), existing.find(end_marker)) {
        (Some(start), Some(end))
            if end >= start + start_marker.len()
                && existing.rfind(start_marker) == Some(start)
                && existing.rfind(end_marker) == Some(end)
                && separate_line(start, start_marker)
                && separate_line(end, end_marker) =>
        {
            let suffix_start = end + end_marker.len();
            format!(
                "{}{}{}",
                &existing[..start],
                block,
                &existing[suffix_start..]
            )
        }
        (None, None) if existing.trim().is_empty() => format!("{block}\n"),
        (None, None) => format!("{}\n\n{block}\n", existing.trim_end()),
        _ => {
            return Err(std::io::Error::other(
                "Ambiguous or incomplete managed block",
            ));
        }
    };

    check(&updated)?;
    if updated == existing {
        return Ok(false);
    }
    write_reviewed(
        path,
        updated.as_bytes(),
        previous.as_deref().map(str::as_bytes),
    )?;
    Ok(true)
}

pub fn upsert_ini_values(
    path: &Path,
    section: &str,
    values: &[(&str, &str)],
) -> std::io::Result<bool> {
    let previous = prior_config(path)?;
    let existing = previous.as_deref().unwrap_or_default();
    let mut lines: Vec<String> = existing.lines().map(str::to_string).collect();
    let header = format!("[{section}]");
    let mut sections = lines
        .iter()
        .enumerate()
        .filter(|(_, line)| line.trim().eq_ignore_ascii_case(&header));
    let section_start = sections.next().map(|(i, _)| i);
    if sections.next().is_some() {
        return Err(std::io::Error::other("Duplicate configuration section"));
    }

    let (start, mut end) = if let Some(start) = section_start {
        let end = lines
            .iter()
            .enumerate()
            .skip(start + 1)
            .find(|(_, line)| {
                let line = line.trim();
                line.starts_with('[') && line.ends_with(']')
            })
            .map(|(index, _)| index)
            .unwrap_or(lines.len());
        (start + 1, end)
    } else {
        if !lines.is_empty() && !lines.last().is_some_and(String::is_empty) {
            lines.push(String::new());
        }
        lines.push(header);
        (lines.len(), lines.len())
    };

    for (key, value) in values {
        let mut keys = lines[start..end].iter().enumerate().filter(|(_, line)| {
            line.split_once(['=', ':'])
                .is_some_and(|(candidate, _)| candidate.trim().eq_ignore_ascii_case(key))
        });
        let existing_key = keys.next().map(|(i, _)| i);
        if keys.next().is_some() {
            return Err(std::io::Error::other("Duplicate configuration key"));
        }
        let updated = format!("{key} = {value}");
        if let Some(relative_index) = existing_key {
            lines[start + relative_index] = updated;
        } else {
            lines.insert(end, updated);
            end += 1;
        }
    }

    let updated = if lines.is_empty() {
        String::new()
    } else {
        format!("{}\n", lines.join("\n"))
    };
    if updated == existing {
        return Ok(false);
    }
    write_reviewed(
        path,
        updated.as_bytes(),
        previous.as_deref().map(str::as_bytes),
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::{
        CancellationToken, CommandState, PipeCapture, finish_command, receive_capture,
        run_native_cmd_timeout, spawn_pipe_reader, update_managed_block, upsert_ini_values,
        write_atomic,
    };
    use std::time::{Duration, SystemTime};

    fn test_file(name: &str) -> std::path::PathBuf {
        let unique = SystemTime::now()
            .duration_since(SystemTime::UNIX_EPOCH)
            .unwrap()
            .as_nanos();
        std::env::temp_dir()
            .canonicalize()
            .unwrap()
            .join(format!("ltsc-tools-{name}-{}-{unique}", std::process::id()))
    }

    #[test]
    fn diagnostics_filter_before_selecting_the_last_line_and_leave_parsers_untouched() {
        let result = super::CommandResult {
            state: CommandState::Exited,
            exit_code: Some(1),
            output: "Authorization:\nfixture-value".into(),
        };
        assert_eq!(result.diagnostic(), "<redacted>");
        assert!(result.output.contains("fixture-value"));
        let entry = super::LogMessage::new(super::LogLevel::Error, result.output);
        assert_eq!(entry.message, "<redacted>");
        assert_eq!(
            super::LogMessage::new(super::LogLevel::Info, "路径无效").message,
            "路径无效"
        );
    }
    #[test]
    fn pipe_read_failure_preserves_partial_output_and_reports_error() {
        struct FailingReader;
        impl std::io::Read for FailingReader {
            fn read(&mut self, _buffer: &mut [u8]) -> std::io::Result<usize> {
                Err(std::io::Error::other("injected read failure"))
            }
        }
        use std::io::Read;
        let reader = std::io::Cursor::new(b"partial output").chain(FailingReader);
        let capture = spawn_pipe_reader(reader)
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        let result = finish_command(
            CommandState::Exited,
            Some(0),
            None,
            capture,
            PipeCapture::default(),
        );
        assert!(result.output.contains("partial output"));
        assert!(
            result
                .output
                .contains("stdout 读取失败：injected read failure")
        );
        assert_eq!(result.state, CommandState::OutputFailed);
        assert!(!result.succeeded());
        assert!(!result.succeeded_or_reboot_required());
    }

    #[test]
    fn interrupted_pipe_read_is_retried() {
        struct InterruptedOnce(bool);
        impl std::io::Read for InterruptedOnce {
            fn read(&mut self, buffer: &mut [u8]) -> std::io::Result<usize> {
                if !self.0 {
                    self.0 = true;
                    Err(std::io::ErrorKind::Interrupted.into())
                } else {
                    std::io::Read::read(&mut &b"complete"[..], buffer)
                }
            }
        }
        let reader = InterruptedOnce(false);
        use std::io::Read;
        let capture = spawn_pipe_reader(reader.take(8))
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        let result = finish_command(
            CommandState::Exited,
            Some(0),
            None,
            capture,
            PipeCapture::default(),
        );
        assert!(result.succeeded(), "{}", result.output);
        assert_eq!(result.output, "complete");
    }

    #[test]
    fn incomplete_output_cannot_be_success_even_with_a_success_exit_code() {
        for code in [0, 3010] {
            let (_sender, receiver) = std::sync::mpsc::channel();
            let capture = receive_capture(Some(receiver), std::time::Instant::now());
            let result = finish_command(
                CommandState::Exited,
                Some(code),
                None,
                PipeCapture::default(),
                capture,
            );
            assert_eq!(result.state, CommandState::OutputFailed);
            assert!(!result.succeeded_or_reboot_required());
            assert!(result.output.contains("stderr 读取失败：等待输出读取超时"));
        }
    }

    #[test]
    fn disconnected_output_preserves_timeout_and_cancellation_states() {
        for state in [
            CommandState::Cancelled,
            CommandState::TimedOut,
            CommandState::WaitFailed,
        ] {
            let (sender, receiver) = std::sync::mpsc::channel();
            drop(sender);
            let capture = receive_capture(Some(receiver), std::time::Instant::now());
            let result = finish_command(
                state.clone(),
                None,
                Some("primary failure".into()),
                capture,
                PipeCapture::default(),
            );
            assert_eq!(result.state, state);
            assert!(result.output.contains("输出读取线程异常退出"));
            assert_eq!(result.diagnostic(), "primary failure");
        }
    }

    #[test]
    fn empty_output_at_eof_is_still_a_success() {
        let capture = spawn_pipe_reader(std::io::Cursor::new(Vec::<u8>::new()))
            .recv_timeout(Duration::from_secs(2))
            .unwrap();
        let result = finish_command(
            CommandState::Exited,
            Some(0),
            None,
            capture,
            PipeCapture::default(),
        );
        assert!(result.succeeded(), "{}", result.output);
        assert!(result.output.is_empty());
    }

    #[test]
    fn atomic_write_replaces_whole_files_and_cleans_up_failed_staging() {
        let root = test_file("atomic");
        std::fs::create_dir_all(&root).unwrap();
        let destination = root.join("state.json");
        std::fs::write(&destination, b"old").unwrap();
        write_atomic(&destination, b"new state").unwrap();
        assert_eq!(std::fs::read(&destination).unwrap(), b"new state");

        let directory = root.join("directory");
        std::fs::create_dir(&directory).unwrap();
        assert!(write_atomic(&directory, b"must not replace a directory").is_err());
        assert_eq!(std::fs::read_dir(&root).unwrap().count(), 2);
        assert_eq!(std::fs::read(&destination).unwrap(), b"new state");
        std::fs::remove_dir_all(&root).unwrap();
    }

    #[test]
    fn drains_large_stdout_and_stderr_without_timing_out() {
        let executable = std::env::current_exe().unwrap();
        let executable = executable.to_str().unwrap();
        let args = [
            "--exact",
            "utils::tests::emit_large_output",
            "--ignored",
            "--nocapture",
        ];

        let result = run_native_cmd_timeout(executable, &args, 10, &CancellationToken::default());

        assert!(result.succeeded(), "child failed: {}", result.output);
        assert!(result.output.contains("large-output-complete"));
    }

    #[test]
    fn cancellation_terminates_running_command() {
        let executable = std::env::current_exe().unwrap();
        let executable = executable.to_str().unwrap().to_string();
        let cancellation = CancellationToken::default();
        let child_cancellation = cancellation.clone();
        let worker = std::thread::spawn(move || {
            run_native_cmd_timeout(
                &executable,
                &[
                    "--exact",
                    "utils::tests::wait_until_cancelled",
                    "--ignored",
                    "--nocapture",
                ],
                30,
                &child_cancellation,
            )
        });

        std::thread::sleep(Duration::from_millis(150));
        cancellation.cancel();
        let result = worker.join().unwrap();

        assert_eq!(result.state, CommandState::Cancelled);
    }

    #[cfg(windows)]
    #[test]
    fn tool_paths_are_injected_only_into_the_child_environment() {
        let before_path = std::env::var_os("PATH");
        let before_scoop = std::env::var_os("SCOOP");
        let temp = studio_core::output::Workspace::new("scoop-launch-test-").unwrap();
        let root = temp.path().join("合成 & tools");
        assert!(super::command_with_root("scoop.cmd", root.clone()).is_err());
        let script = root.join("apps/scoop/current/bin/scoop.ps1");
        std::fs::create_dir_all(script.parent().unwrap()).unwrap();
        std::fs::write(&script, b"fixture only").unwrap();
        let (command, _guard) = super::command_with_root("scoop.cmd", root.clone()).unwrap();
        assert_eq!(
            std::path::Path::new(command.get_program()),
            studio_platform::system_tool("WindowsPowerShell/v1.0/powershell.exe").unwrap()
        );
        assert_eq!(command.get_args().last(), Some(script.as_os_str()));
        assert_eq!(std::env::var_os("PATH"), before_path);
        assert_eq!(std::env::var_os("SCOOP"), before_scoop);
        let environment: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        assert_eq!(
            environment
                .get(std::ffi::OsStr::new("SCOOP"))
                .copied()
                .flatten(),
            Some(root.as_os_str())
        );
        let path = environment
            .get(std::ffi::OsStr::new("PATH"))
            .copied()
            .flatten()
            .unwrap();
        assert!(std::env::split_paths(path).any(|entry| entry == root.join("shims")));
    }

    #[test]
    fn scoop_shims_path_uses_custom_root_and_default_user_root() {
        let home = test_file("Scoop home");
        let custom = home.join("portable");
        let root = |scoop| {
            studio_core::input::scoop_root(scoop, Some(home.clone().into_os_string()))
                .map(|r| r.join("shims"))
        };
        assert_eq!(
            root(Some(custom.clone().into_os_string())).unwrap(),
            custom.join("shims")
        );
        assert_eq!(root(None).unwrap(), home.join("scoop/shims"));
        assert!(root(Some("".into())).is_err());
        assert!(root(Some("relative".into())).is_err());
        assert!(studio_core::input::scoop_root(None, None).is_err());
    }

    #[test]
    fn reviewed_merges_never_replace_newer_or_newly_created_files() {
        let directory = test_file("reviewed-config");
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("合成.json");
        std::fs::write(&path, b"").unwrap();
        assert!(super::write_reviewed(&path, b"new", None).is_err());
        assert!(super::write_reviewed(&path, b"new", Some(b"reviewed")).is_err());
        assert!(std::fs::read(&path).unwrap().is_empty());
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        super::write_reviewed(&path, b"new", Some(b"")).unwrap();
        let other = directory.join("other");
        assert!(super::write_reviewed(&other, b"new", Some(b"")).is_err());
        assert!(!other.exists());
        let too_large = vec![0; super::MAX_CONFIG_BYTES as usize + 1];
        assert!(super::write_reviewed(&path, &too_large, Some(b"new")).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), b"new");
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn preserving_write_saves_original_and_bounds_reads() {
        let directory = test_file("preserving-directory");
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("settings.json");
        std::fs::write(&path, b"original").unwrap();
        super::write_preserving(&path, b"updated").unwrap();
        assert_eq!(std::fs::read(&path).unwrap(), b"updated");
        let backups: Vec<_> = std::fs::read_dir(&directory)
            .unwrap()
            .map(|entry| entry.unwrap().path())
            .filter(|entry| entry != &path)
            .collect();
        assert_eq!(backups.len(), 1);
        assert_eq!(std::fs::read(&backups[0]).unwrap(), b"original");
        let oversized = directory.join("large");
        std::fs::File::create(&oversized)
            .unwrap()
            .set_len(4_194_305)
            .unwrap();
        assert!(super::read_bytes_bounded(&oversized).is_err());
        assert!(super::write_preserving(&oversized, b"replacement").is_err());
        assert_eq!(std::fs::metadata(&oversized).unwrap().len(), 4_194_305);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn preserving_write_rejects_dangling_and_parent_symlinks() {
        let directory = test_file("link-directory");
        std::fs::create_dir(&directory).unwrap();
        let target = directory.join("target");
        std::fs::create_dir(&target).unwrap();
        let parent_link = directory.join("linked-parent");
        std::os::unix::fs::symlink(&target, &parent_link).unwrap();
        assert!(super::write_preserving(&parent_link.join("config"), b"new").is_err());
        assert!(!target.join("config").exists());
        let dangling = directory.join("dangling");
        std::os::unix::fs::symlink(directory.join("absent"), &dangling).unwrap();
        assert!(super::write_preserving(&dangling, b"new").is_err());
        assert!(
            std::fs::symlink_metadata(&dangling)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn managed_block_preserves_unmanaged_content_and_updates_in_place() {
        let path = test_file("managed");
        std::fs::write(&path, "user setting\n").unwrap();

        assert!(update_managed_block(&path, "# start", "# end", "first").unwrap());
        assert!(update_managed_block(&path, "# start", "# end", "second").unwrap());
        assert!(!update_managed_block(&path, "# start", "# end", "second").unwrap());

        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.starts_with("user setting"));
        assert!(!content.contains("first"));
        assert_eq!(content.matches("# start").count(), 1);
        assert!(content.contains("second"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn ambiguous_config_markers_and_duplicate_ini_entries_remain_untouched() {
        let file = test_file("ambiguous");
        for content in [
            "# start\nx",
            "# end\n# start",
            "# start\n# start\n# end",
            "# start\n# end\n# end",
            "prefix # start\n# end",
            "# start\n# end suffix",
        ] {
            std::fs::write(&file, content).unwrap();
            assert!(update_managed_block(&file, "# start", "# end", "y").is_err());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
        }
        assert!(update_managed_block(&file, "# start", "# end", "y\n# end").is_err());
        for content in ["[global]\n[GLOBAL]", "[global]\nX: 2\nx=3"] {
            std::fs::write(&file, content).unwrap();
            assert!(upsert_ini_values(&file, "global", &[("x", "1")]).is_err());
            assert_eq!(std::fs::read_to_string(&file).unwrap(), content);
        }
        std::fs::remove_file(file).unwrap();
    }

    #[test]
    fn ini_upsert_reuses_existing_section() {
        let path = test_file("ini");
        std::fs::write(&path, "[global]\ntimeout = 30\n\n[install]\nquiet = true\n").unwrap();

        assert!(
            upsert_ini_values(
                &path,
                "global",
                &[
                    ("index-url", "https://example.test/simple"),
                    ("timeout", "60")
                ],
            )
            .unwrap()
        );
        let content = std::fs::read_to_string(&path).unwrap();
        assert_eq!(content.matches("[global]").count(), 1);
        assert!(content.contains("timeout = 60"));
        assert!(content.contains("[install]\nquiet = true"));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    #[ignore]
    fn emit_large_output() {
        for _ in 0..12_000 {
            println!("stdout-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
            eprintln!("stderr-xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
        }
        println!("large-output-complete");
    }

    #[test]
    #[ignore]
    fn wait_until_cancelled() {
        std::thread::sleep(Duration::from_secs(20));
    }
}
