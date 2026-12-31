//! The maintenance engine shared with the Topgrade desktop app. It does not load Topgrade configuration.

#[cfg(test)]
use std::collections::BTreeMap;
use std::env;
use std::fs::{self, File, OpenOptions};
use std::io::{self, Read, Write};
use std::os::fd::{AsRawFd, FromRawFd, RawFd};
use std::os::unix::fs::{MetadataExt, OpenOptionsExt};
use std::os::unix::process::{CommandExt as _, ExitStatusExt};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, ExitStatus, Stdio};
use std::sync::{Arc, mpsc};
use std::thread;
use std::time::{Duration, Instant};

use color_eyre::eyre::{Context, ContextCompat, Result, bail, ensure};
use nix::errno::Errno;
use nix::libc::{self, F_GETFD, F_SETFD, FD_CLOEXEC};
use nix::sys::signal::{Signal, killpg};
use nix::unistd::{Pid, User, geteuid, getuid};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::command::CommandExt as _;

use crate::execution_context::RunType;
use crate::maintenance::lock;

mod diagnostics;
pub(crate) use diagnostics::run_versions;
mod github_skills;
mod gradle;
mod headsync;
use crate::helm;
mod inventory;
mod llvm;
mod npm_guard;
mod preview;
mod proxy;
mod rolling;
mod skills_profile;
mod sqlite;
mod terminal_profile;
pub(crate) use terminal_profile::{run_mas, run_verified_mas};
#[cfg(test)]
mod tests;
use crate::tldr;
mod xcode;

const SCHEMA: u32 = 1;
use studio_core::locking::MAC_STATE as STATE;
const MARKER: &str = "maintenance-active.json";
const ENGINE_BIN: &str = ".local/bin/topgrade";
const ACTIVATION_PENDING: &str = ".local/share/topgrade-rustup-head/studio-activation.pending.json";
const TOOLS_PATH: &str = "/opt/homebrew/bin:/opt/homebrew/sbin:/usr/bin:/bin:/usr/sbin:/sbin";
#[cfg(test)]
const REQUIRED_ASSETS: &[&str] = &studio_maintenance_protocol::ENGINE_ASSETS;
const MAX_JSON: u64 = 256 * 1024;
const MAX_ASSET: u64 = 512 * 1024 * 1024;
const STEP_TIMEOUT: Duration = Duration::from_secs(15 * 60);
const GRACE: Duration = Duration::from_secs(5);
const POLL: Duration = Duration::from_millis(100);
const WORKER_START: u8 = 1;

use studio_maintenance_protocol::{Request, Step, valid_hex as is_hex, valid_run_id};

trait ExecuteStep {
    fn run(self) -> Result<()>;
}

impl ExecuteStep for Step {
    fn run(self) -> Result<()> {
        match self {
            Self::BrewLinkageAudit => diagnostics::run_linkage(),
            Self::CliVersions => run_versions().map(|_| ()),
            Self::GithubCliExtensions => tool_command(&resolve_tool("gh")?)?
                .args(["extension", "upgrade", "--all"])
                .status_checked(),
            Self::GithubCliSkills => github_skills::run(),
            Self::Helm => helm::run(),
            Self::LlvmHead | Self::LlvmStable => bail!("LLVM changes require a dedicated Studio review"),
            Self::Tldr => {
                let tool = resolve_tool("tldr")?;
                let home = account_home()?;
                tldr::update(&home.join(".config"), &home.join("Library/Caches"), || {
                    Ok(crate::executor::Executor::Wet(tool_command(&tool)?))
                })
            }
        }
    }
}

pub(crate) fn run_native_profile(
    id: &str,
    run_type: RunType,
    skipped: &[crate::maintenance::tool_updates::ToolUpdate],
) -> Result<()> {
    match (Step::find(id), run_type) {
        (None, _) => terminal_profile::run(id, run_type, skipped),
        (Some(step), _) if step.manual_llvm() => {
            bail!("LLVM changes require a dedicated Studio review")
        }
        (Some(step), RunType::Dry) => {
            println!("Dry running: {}", step.label());
            Ok(())
        }
        (Some(step), RunType::Wet) => step.run(),
        (Some(step), RunType::Damp) => {
            println!("Executing: {}", step.label());
            step.run()
        }
    }
}

use studio_maintenance_protocol::EngineReceipt as Receipt;

#[derive(Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
struct Interruption {
    schema_version: u32,
    run_id: String,
    step: Step,
    child_pgid: Option<i32>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq, Serialize)]
#[serde(rename_all = "snake_case")]
enum Outcome {
    Success,
    Failed,
    Cancelled,
    Timeout,
}

struct Events<'a> {
    file: File,
    run_id: &'a str,
    seq: u32,
}

impl Events<'_> {
    fn write(&mut self, kind: &str, step: Option<Step>, status: Option<Outcome>) -> Result<()> {
        self.seq += 1;
        let event = serde_json::json!({
            "schema_version": SCHEMA,
            "run_id": self.run_id,
            "seq": self.seq,
            "kind": kind,
            "step": step,
            "status": status,
        });
        let record = studio_core::json::line(&event)?;
        studio_core::json::append_line(&mut self.file, &record, studio_maintenance_protocol::EVENT_LIMIT)?;
        Ok(())
    }
}

pub fn dispatch() -> Option<Result<bool>> {
    let mut args = env::args_os().skip(1);
    let first = args.next()?;
    if first == "--studio-inventory" {
        return Some(if args.next().is_none() {
            inventory::write().map(|()| true)
        } else {
            Err(color_eyre::eyre::eyre!("Usage: topgrade --studio-inventory"))
        });
    }
    if first == "--studio-run" {
        return Some(match (args.next(), args.next()) {
            (Some(dir), None) => run(Path::new(&dir)),
            _ => Err(color_eyre::eyre::eyre!(
                "Usage: topgrade --studio-run <absolute run directory>"
            )),
        });
    }
    if first == "--studio-llvm-plan" {
        return Some(match (args.next(), args.next()) {
            (Some(id), None) => llvm::plan(&id).map(|()| true),
            _ => Err(color_eyre::eyre::eyre!(
                "Usage: topgrade --studio-llvm-plan <llvm_head|llvm_stable>"
            )),
        });
    }
    if first == "--studio-worker" {
        return Some(match (args.next(), args.next(), args.next(), args.next()) {
            (Some(dir), Some(step), Some(fd), None) => worker(Path::new(&dir), &step, &fd).map(|()| true),
            _ => Err(color_eyre::eyre::eyre!("Invalid private Studio worker invocation")),
        });
    }
    if first == "--studio-acknowledge-interruption" {
        return Some(if args.next().is_none() {
            acknowledge().map(|()| true)
        } else {
            Err(color_eyre::eyre::eyre!(
                "Usage: topgrade --studio-acknowledge-interruption"
            ))
        });
    }
    None
}

pub(crate) fn maintenance_paths() -> Result<(PathBuf, PathBuf)> {
    let home = account_home()?;
    Ok((state_dir(&home)?, home.join(".config/topgrade/maintenance.toml")))
}

fn account_home() -> Result<PathBuf> {
    let user = User::from_uid(getuid())?.ok_or_else(|| color_eyre::eyre::eyre!("Account home unavailable"))?;
    Ok(user.dir.canonicalize()?)
}

fn user_only() -> Result<()> {
    ensure!(
        !getuid().is_root() && getuid() == geteuid(),
        "Run Studio maintenance as the signed-in user"
    );
    Ok(())
}

use crate::input::check_dir;

fn state_dir(home: &Path) -> Result<PathBuf> {
    crate::input::owned_directories(home, Path::new(STATE), true)
}

fn check_file(file: &File, path: &Path, private: bool, limit: u64) -> Result<()> {
    let metadata = file.metadata()?;
    let mask = if private { 0o077 } else { 0o022 };
    ensure!(
        metadata.is_file()
            && metadata.uid() == getuid().as_raw()
            && metadata.mode() & mask == 0
            && metadata.nlink() == 1
            && metadata.len() <= limit,
        "Unsafe file: {}",
        path.display()
    );
    Ok(())
}

pub(crate) fn open_file(path: &Path, private: bool, limit: u64) -> Result<File> {
    let file = studio_core::input::open(path, limit, studio_core::input::Access::Snapshot)
        .wrap_err_with(|| format!("Could not open {}", path.display()))?;
    check_file(&file, path, private, limit)?;
    ensure!(
        path.canonicalize()? == path,
        "Non-canonical file path: {}",
        path.display()
    );
    Ok(file)
}

fn create_file(path: &Path) -> Result<File> {
    Ok(OpenOptions::new().write(true).create_new(true).mode(0o600).open(path)?)
}

use crate::input::exists;

fn check_admission(home: &Path, state: &Path) -> Result<()> {
    ensure!(
        !exists(&state.join(MARKER))?,
        "Previous Studio maintenance needs review. Inspect its logs and affected state, then run topgrade --studio-acknowledge-interruption."
    );
    let pending = home.join(ACTIVATION_PENDING);
    ensure!(
        !exists(&pending)?,
        "Pending Topgrade activation needs review before maintenance: {}",
        pending.display()
    );
    Ok(())
}

pub fn lock_cli_run() -> Result<File> {
    let home = account_home()?;
    let state = state_dir(&home)?;
    let lock = lock(&state)?;
    check_admission(&home, &state)?;
    Ok(lock)
}

fn owned_snapshot(path: &Path, private: bool, limit: u64) -> Result<(Vec<u8>, fs::Metadata)> {
    let file = open_file(path, private, limit)?;
    let before = file.metadata()?;
    let data = studio_core::input::read_named(path, &file, limit)?;
    check_file(&file, path, private, limit)?;
    ensure!(
        path.canonicalize()? == path && studio_core::input::unchanged(&before, &path.symlink_metadata()?)?,
        "Studio input changed while reading"
    );
    Ok((data, before))
}

fn read_owned(path: &Path, private: bool, limit: u64) -> Result<Vec<u8>> {
    Ok(owned_snapshot(path, private, limit)?.0)
}

fn read_json_bytes(path: &Path, private: bool) -> Result<Vec<u8>> {
    read_owned(path, private, MAX_JSON).wrap_err("Studio JSON exceeds its size limit or cannot be read")
}

fn request(dir: &Path) -> Result<Request> {
    ensure!(
        dir.is_absolute() && dir.canonicalize()? == dir,
        "Expected an absolute canonical run directory"
    );
    check_dir(dir, true)?;
    let request: Request = crate::strict_json::decode(&read_json_bytes(&dir.join("request.json"), true)?)?;
    let run_id = dir
        .file_name()
        .and_then(|name| name.to_str())
        .context("Missing Studio run ID")?;
    request.validate(run_id).map_err(|err| color_eyre::eyre::eyre!(err))?;
    Ok(request)
}

#[expect(
    clippy::disallowed_methods,
    reason = "Studio uses fixed executables without a Topgrade configuration context"
)]
fn command(executable: &Path) -> Command {
    let mut command = Command::new(executable);
    command.env_clear().env("PATH", TOOLS_PATH);
    command
}

pub(crate) fn resolve_tool(name: &str) -> Result<PathBuf> {
    for root in TOOLS_PATH.split(':').map(Path::new) {
        let link = root.join(name);
        if !exists(&link)? {
            continue;
        }
        let path = link.canonicalize()?;
        let metadata = path.metadata()?;
        ensure!(
            ["/opt/homebrew", "/usr/bin", "/bin", "/usr/sbin", "/sbin"]
                .iter()
                .any(|root| path.starts_with(root))
                && metadata.is_file()
                && metadata.mode() & 0o111 != 0
                && metadata.mode() & 0o022 == 0,
            "Untrusted executable for {name}"
        );
        return Ok(path);
    }
    bail!("Required tool {name} is unavailable in the maintenance PATH")
}

pub(crate) fn tool_command(executable: &Path) -> Result<Command> {
    let mut command = command(executable);
    command
        .env("HOME", account_home()?)
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("GH_PROMPT_DISABLED", "1")
        .stdin(Stdio::null());
    // Preserve explicit terminal transport and repository choices. The
    // supervisor starts Studio workers with a clean environment.
    for name in studio_core::network::routing_keys().chain([
        "HELM_REPOSITORY_CONFIG",
        "HELM_REPOSITORY_CACHE",
        "HELM_CACHE_HOME",
        "HELM_CONFIG_HOME",
        "HELM_DATA_HOME",
    ]) {
        if let Some(value) = env::var_os(name) {
            command.env(name, value);
        }
    }
    Ok(command)
}

// Some Mac probes run after a switch or during restoration. Finish those
// bounded readbacks even when cancellation is pending. Their transactions
// own cancellation between operations, just as the worker owns its group.
fn readback(
    command: &mut Command,
    timeout: Duration,
    limit: u64,
    input: Option<File>,
) -> Result<crate::command::Utf8Output> {
    crate::executor::probe(command, timeout, limit, input, || false)?.try_into()
}

const PLIST_LIMIT: u64 = 4 * 1024 * 1024;
fn plist_output(path: &Path, args: &[&str]) -> Result<String> {
    use studio_core::input::{Access, open, unchanged};
    let file = open(path, PLIST_LIMIT, Access::Snapshot)?;
    let before = file.metadata()?;
    ensure!(
        path.canonicalize()? == path,
        "Unsafe application property list: {}",
        path.display()
    );
    let output = readback(
        tool_command(Path::new("/usr/bin/plutil"))?.args(args).args(["--", "-"]),
        Duration::from_secs(15),
        PLIST_LIMIT,
        Some(file.try_clone()?),
    )?;
    ensure!(
        output.status.success(),
        "Application property list is invalid: {}",
        path.display()
    );
    ensure!(
        unchanged(&before, &file.metadata()?)?
            && unchanged(&before, &path.symlink_metadata()?)?
            && path.canonicalize()? == path,
        "Property list changed while reading"
    );
    Ok(output.stdout)
}

use crate::input::sha256;

fn bounded(reader: impl Read, limit: u64) -> Result<Vec<u8>> {
    Ok(crate::input::bounded(reader, limit)?)
}

fn verify_file(path: &Path, digest: &str) -> Result<()> {
    ensure!(
        is_hex(digest, 64) && sha256(open_file(path, false, MAX_ASSET)?)? == digest,
        "Managed file changed: {}",
        path.display()
    );
    Ok(())
}

fn verify_assets(home: &Path, receipt: &Receipt) -> Result<()> {
    receipt
        .validate()
        .map_err(|_| color_eyre::eyre::eyre!("Engine receipt contains an unexpected managed asset set"))?;
    for (required, digest) in &receipt.assets {
        verify_file(&home.join(required), digest)?;
    }
    Ok(())
}

fn verify_engine(home: &Path, executable: &Path, reviewed_digest: &str) -> Result<Receipt> {
    ensure!(
        executable == home.join(ENGINE_BIN),
        "Engine is outside the managed installation"
    );
    let file = open_file(executable, false, MAX_ASSET)?;
    let mut bytes = vec![0_u8; studio_maintenance_protocol::ENGINE_RECEIPT_LIMIT];
    // Read the receipt from the same opened executable we verify below.
    let size = unsafe {
        libc::fgetxattr(
            file.as_raw_fd(),
            studio_maintenance_protocol::ENGINE_RECEIPT_XATTR.as_ptr(),
            bytes.as_mut_ptr().cast(),
            bytes.len(),
            0,
            0,
        )
    };
    let size = usize::try_from(size).map_err(|_| io::Error::last_os_error())?;
    let bytes = &bytes[..size];
    ensure!(
        format!("{:x}", Sha256::digest(bytes)) == reviewed_digest,
        "Reviewed engine receipt has changed"
    );
    let receipt = Receipt::decode(bytes)
        .map_err(|_| color_eyre::eyre::eyre!("Invalid engine receipt provenance or asset set"))?;
    ensure!(sha256(file)? == receipt.binary_sha256, "Managed engine bytes changed");
    verify_assets(home, &receipt)?;
    Ok(receipt)
}

fn persist_marker(state: &Path, marker: &Interruption) -> Result<()> {
    crate::maintenance::state::publish(
        &state.join(MARKER),
        &serde_json::to_vec(marker)?,
        marker.child_pgid.is_some(),
    )
}

fn clear_marker(state: &Path) -> Result<()> {
    fs::remove_file(state.join(MARKER))?;
    File::open(state)?.sync_all()?;
    Ok(())
}

fn signal_group(pgid: i32, signal: Option<Signal>) -> Result<bool> {
    ensure!(pgid > 1, "Invalid Studio helper process group");
    match killpg(Pid::from_raw(pgid), signal) {
        Ok(()) => Ok(true),
        Err(Errno::ESRCH) => Ok(false),
        Err(error) => Err(error.into()),
    }
}

const DATA_LIMIT: u64 = 16 * 1024 * 1024;

struct Captured {
    status: ExitStatus,
    out: Vec<u8>,
    err: Vec<u8>,
}

fn capture(command: &mut Command, timeout: Duration, limit: u64) -> Result<Captured> {
    capture_with(command, timeout, limit, |reader, limit, _| bounded(reader, limit))
}

fn capture_with(
    command: &mut Command,
    timeout: Duration,
    limit: u64,
    read: impl Fn(&mut dyn Read, u64, bool) -> Result<Vec<u8>> + Send + Sync + 'static,
) -> Result<Captured> {
    capture_observed(command, timeout, limit, read, |_, _| Ok(()))
}

fn capture_observed(
    command: &mut Command,
    timeout: Duration,
    limit: u64,
    read: impl Fn(&mut dyn Read, u64, bool) -> Result<Vec<u8>> + Send + Sync + 'static,
    mut observe: impl FnMut(i32, Duration) -> Result<()>,
) -> Result<Captured> {
    fn pipe(
        mut reader: impl Read + Send + 'static,
        read: impl FnOnce(&mut dyn Read) -> Result<Vec<u8>> + Send + 'static,
    ) -> mpsc::Receiver<Result<Vec<u8>>> {
        let (sender, receiver) = mpsc::channel();
        thread::spawn(move || {
            let _ = sender.send(read(&mut reader));
        });
        receiver
    }

    let mut child = command
        .process_group(0)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn_checked()?;
    let pgid = i32::try_from(child.id())?;
    let result = (|| {
        let read = Arc::new(read);
        let stdout = Arc::clone(&read);
        let out = pipe(child.stdout.take().context("Missing command stdout")?, move |reader| {
            stdout(reader, limit, false)
        });
        let err = pipe(child.stderr.take().context("Missing command stderr")?, move |reader| {
            read(reader, DATA_LIMIT, true)
        });
        use studio_core::process::{Wait, wait_observed};
        let status = match wait_observed(
            &mut child,
            timeout,
            Duration::from_millis(50),
            crate::ctrlc::interrupted,
            |elapsed| observe(pgid, elapsed),
        )? {
            Wait::Exited(status) => status,
            Wait::Interrupted { cancelled: true, .. } => color_eyre::eyre::bail!("Command interrupted"),
            Wait::Interrupted { .. } => color_eyre::eyre::bail!("Command timed out after {timeout:?}"),
        };
        let deadline = Instant::now() + Duration::from_secs(2);
        Ok(Captured {
            status,
            out: out.recv_timeout(deadline.saturating_duration_since(Instant::now()))??,
            err: err.recv_timeout(deadline.saturating_duration_since(Instant::now()))??,
        })
    })();
    if result.is_err() {
        terminate_group(&mut child, pgid)?;
    }
    result
}

fn wait_until(child: &mut Child, deadline: Instant) -> Result<Option<ExitStatus>> {
    use studio_core::process::{Wait, wait_child};
    // The worker checks its durable cancellation request at a safe step boundary.
    Ok(
        match wait_child(child, deadline.saturating_duration_since(Instant::now()), POLL, || {
            false
        })? {
            Wait::Exited(status) => Some(status),
            Wait::Interrupted { .. } => None,
        },
    )
}

pub(crate) fn terminate_group(child: &mut Child, pgid: i32) -> Result<()> {
    for signal in [Signal::SIGTERM, Signal::SIGKILL] {
        signal_group(pgid, Some(signal))?;
        let deadline = Instant::now() + GRACE;
        loop {
            if child.try_wait()?.is_some() && !signal_group(pgid, None)? {
                return Ok(());
            }
            if Instant::now() >= deadline {
                break;
            }
            thread::sleep(POLL);
        }
    }
    bail!("Studio helper group {pgid} is still present after termination");
}

fn set_close_on_exec(fd: RawFd, enabled: bool) -> io::Result<()> {
    // fcntl also checks whether the descriptor is valid before worker adoption.
    let flags = unsafe { libc::fcntl(fd, F_GETFD) };
    if flags == -1 {
        return Err(io::Error::last_os_error());
    }
    let flags = if enabled {
        flags | FD_CLOEXEC
    } else {
        flags & !FD_CLOEXEC
    };
    if unsafe { libc::fcntl(fd, F_SETFD, flags) } == -1 {
        return Err(io::Error::last_os_error());
    }
    Ok(())
}

fn worker_command(home: &Path, executable: &Path, lock: &File, dir: &Path, step: Step) -> Command {
    let fd = lock.as_raw_fd();
    let mut command = command(executable);
    command
        .arg("--studio-worker")
        .arg(dir)
        .arg(step.id())
        .arg(fd.to_string())
        .env("HOME", home)
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("GH_PROMPT_DISABLED", "1")
        .current_dir(dir);
    // After fork, change the descriptor's close-on-exec bit using fcntl only.
    // The worker restores it before launching tools, so they cannot retain the lock.
    unsafe {
        command.pre_exec(move || set_close_on_exec(fd, false));
    }
    command
}

fn worker(dir: &Path, id: &std::ffi::OsStr, raw: &std::ffi::OsStr) -> Result<()> {
    user_only()?;
    let step = id
        .to_str()
        .and_then(Step::find)
        .ok_or_else(|| color_eyre::eyre::eyre!("Invalid Studio worker step"))?;
    let fd: RawFd = raw
        .to_str()
        .and_then(|value| value.parse().ok())
        .filter(|fd| *fd >= 3)
        .ok_or_else(|| color_eyre::eyre::eyre!("Missing inherited Studio maintenance lock"))?;
    set_close_on_exec(fd, true).wrap_err("Missing inherited Studio maintenance lock")?;
    // This private worker takes ownership of the validated inherited descriptor.
    let lock = unsafe { File::from_raw_fd(fd) };
    let home = account_home()?;
    let state = home.join(STATE);
    let path = state.join("maintenance.lock");
    check_file(&lock, &path, true, 0)?;
    let opened = lock.metadata()?;
    let expected = fs::symlink_metadata(&path)?;
    ensure!(
        expected.is_file() && opened.dev() == expected.dev() && opened.ino() == expected.ino(),
        "Studio worker did not inherit the maintenance lock"
    );
    lock.try_lock()
        .wrap_err("Studio worker did not inherit the active maintenance lock")?;
    let mut start = [0];
    io::stdin()
        .read_exact(&mut start)
        .wrap_err("Studio supervisor did not authorize worker startup")?;
    ensure!(start == [WORKER_START], "Invalid Studio worker startup signal");
    let request = request(dir)?;
    let marker: Interruption = crate::strict_json::decode(&read_json_bytes(&state.join(MARKER), true)?)?;
    let pid = i32::try_from(std::process::id())?;
    ensure!(
        marker.schema_version == SCHEMA
            && marker.run_id == request.run_id
            && marker.step == step
            && marker.child_pgid == Some(pid)
            && unsafe { libc::getpgrp() } == pid
            && request.steps.contains(&step),
        "Studio worker did not match the authorized run and process group"
    );
    match request.llvm_plan_digest {
        Some(digest) => llvm::run(step, &digest, dir),
        None => step.run(),
    }
}

fn run_step(state: &Path, run_id: &str, step: Step, mut command: Command) -> Result<Outcome> {
    let dir = command.get_current_dir().map(Path::to_owned);
    let mut marker = Interruption {
        schema_version: SCHEMA,
        run_id: run_id.to_owned(),
        step,
        child_pgid: None,
    };
    persist_marker(state, &marker)?;
    let mut child = match command
        .stdin(Stdio::piped())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit())
        .process_group(0)
        .spawn_checked()
    {
        Ok(child) => child,
        Err(error) => {
            clear_marker(state)?;
            return Err(error);
        }
    };
    let pgid = i32::try_from(child.id())?;
    marker.child_pgid = Some(pgid);
    let start: Result<()> = (|| {
        persist_marker(state, &marker)?;
        child
            .stdin
            .take()
            .ok_or_else(|| color_eyre::eyre::eyre!("Missing Studio worker startup pipe"))?
            .write_all(&[WORKER_START])?;
        Ok(())
    })();
    if let Err(error) = start {
        if let Err(cleanup) = terminate_group(&mut child, pgid) {
            eprintln!("Studio helper cleanup: {cleanup:#}");
        }
        return Err(error);
    }
    let timeout = if step == Step::LlvmHead {
        Duration::from_secs(4 * 60 * 60)
    } else {
        STEP_TIMEOUT
    };
    let Some(status) = wait_until(&mut child, Instant::now() + timeout)? else {
        if let Err(error) = terminate_group(&mut child, pgid) {
            eprintln!("Studio helper cleanup: {error:#}");
        }
        eprintln!("Studio step {step:?} timed out; review its state before acknowledging interruption");
        return Ok(Outcome::Timeout);
    };
    ensure!(
        status.signal().is_none() && !signal_group(pgid, None)?,
        "Studio step {step:?} did not finish cleanly ({status}); review the retained interruption marker"
    );
    if step.manual_llvm() {
        llvm::check_restoration(&dir.ok_or_else(|| color_eyre::eyre::eyre!("Missing LLVM run directory"))?)?;
    }
    clear_marker(state)?;
    if status.success() {
        Ok(Outcome::Success)
    } else {
        eprintln!("Studio step {step:?} exited with {status}");
        Ok(Outcome::Failed)
    }
}

fn execute(dir: &Path, request: &Request, events: &mut Events<'_>) -> Result<Outcome> {
    let home = account_home()?;
    let state = state_dir(&home)?;
    let lock = lock(&state)?;
    check_admission(&home, &state)?;
    let executable = env::current_exe()?.canonicalize()?;
    let receipt = verify_engine(&home, &executable, &request.review_digest)?;
    for (index, &step) in request.steps.iter().enumerate() {
        if exists(&dir.join("cancel"))? {
            return Ok(Outcome::Cancelled);
        }
        // A preceding helper must not invalidate the reviewed next entry point or its dependencies.
        if index > 0 {
            verify_assets(&home, &receipt)?;
        }
        events.write("started", Some(step), None)?;
        let command = worker_command(&home, &executable, &lock, dir, step);
        let outcome = run_step(&state, &request.run_id, step, command).unwrap_or_else(|error| {
            eprintln!("Topgrade Studio: {error:#}");
            Outcome::Failed
        });
        events.write("result", Some(step), Some(outcome))?;
        if outcome != Outcome::Success {
            return Ok(outcome);
        }
    }
    Ok(Outcome::Success)
}

fn run(dir: &Path) -> Result<bool> {
    user_only()?;
    let request = request(dir)?;
    let mut events = Events {
        file: studio_core::output::create_log(&dir.join("events.jsonl"))?,
        run_id: &request.run_id,
        seq: 0,
    };
    let outcome = execute(dir, &request, &mut events).unwrap_or_else(|error| {
        eprintln!("Topgrade Studio: {error:#}");
        Outcome::Failed
    });
    events.write("finished", None, Some(outcome))?;
    Ok(outcome == Outcome::Success)
}

fn acknowledge() -> Result<()> {
    user_only()?;
    let state = state_dir(&account_home()?)?;
    let _lock = lock(&state)?;
    let marker: Interruption = crate::strict_json::decode(&read_json_bytes(&state.join(MARKER), true)?)?;
    ensure!(
        marker.schema_version == SCHEMA && valid_run_id(&marker.run_id),
        "Invalid interruption marker; preserve it for manual review"
    );
    let Some(pgid) = marker.child_pgid else {
        bail!(
            "Helper group was never recorded. Review the run logs and affected Skills or Helm state, confirm there are no retained helpers or descendants, then archive {} before retrying.",
            state.join(MARKER).display()
        );
    };
    ensure!(
        !signal_group(pgid, None)?,
        "Studio helper group {pgid} is still present"
    );
    clear_marker(&state)?;
    println!(
        "Acknowledged Studio interruption for run {} ({:?})",
        marker.run_id, marker.step
    );
    Ok(())
}
