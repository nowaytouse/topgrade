//! Bounded capture of both pipes. No shell, downloaded script or inherited stdin.
use anyhow::{Context, Result, ensure};
use std::path::Path;
use std::{
    path::PathBuf,
    process::Command,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
#[cfg(windows)]
pub(crate) const TASK_TIMEOUT: Duration = Duration::from_secs(90 * 60);
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Invocation {
    pub program: PathBuf,
    pub args: Vec<String>,
    pub vscode_node: bool,
    pub npm_node: bool,
}
#[derive(Debug, Clone)]
pub(crate) struct Output {
    pub code: u32,
    pub stdout: String,
    pub stderr: String,
    pub cancelled: bool,
    pub timed_out: bool,
}
#[cfg(any(windows, test))]
impl Output {
    pub fn diagnostic(&self) -> String {
        format!(
            "exit=0x{:08X}; cancelled={}; timed_out={}\nstdout:\n{}\nstderr:\n{}",
            self.code,
            self.cancelled,
            self.timed_out,
            studio_core::diagnostics::text(&self.stdout),
            studio_core::diagnostics::text(&self.stderr)
        )
    }
}
pub(crate) trait Runner {
    fn run(&mut self, invocation: &Invocation, cancel: &Arc<AtomicBool>) -> Result<Output>;
}

/// Explicit cancellation is a separate result from a failed installation.
#[derive(Debug)]
pub(crate) struct Cancelled;
impl std::fmt::Display for Cancelled {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Deployment was cancelled")
    }
}
impl std::error::Error for Cancelled {}

pub(crate) fn check_running(cancel: &AtomicBool) -> Result<()> {
    if cancel.load(Ordering::Acquire) {
        return Err(Cancelled.into());
    }
    Ok(())
}

/// Only for providers whose command contract requires exit zero. OS servicing
/// and package-specific absence/reboot codes are interpreted by their adapters.
pub(crate) fn checked_step(
    runner: &mut impl Runner,
    invocation: &Invocation,
    cancel: &Arc<AtomicBool>,
    label: &'static str,
) -> Result<Output> {
    ensure!(
        invocation.program.is_absolute(),
        "{label} executable must be absolute"
    );
    check_running(cancel)?;
    let output = runner.run(invocation, cancel);
    check_running(cancel)?;
    let output = output?;
    if output.cancelled {
        return Err(Cancelled.into());
    }
    ensure!(
        !output.timed_out,
        "{label} command timed out. Installed state is unverified."
    );
    // Never include stderr, stdout or the command line in installer failure records.
    ensure!(
        output.code == 0,
        "{label} command failed (exit code {}). {}",
        output.code,
        if output.stderr.is_empty() {
            "No error output."
        } else {
            "Error output was omitted."
        }
    );
    Ok(output)
}

#[test]
fn checked_step_respects_cancellation_at_launch_and_on_runner_error() {
    struct Racing {
        calls: usize,
    }
    impl Runner for Racing {
        fn run(&mut self, _: &Invocation, cancel: &Arc<AtomicBool>) -> Result<Output> {
            self.calls += 1;
            cancel.store(true, Ordering::Release);
            anyhow::bail!("private process details")
        }
    }
    let mut runner = Racing { calls: 0 };
    let mut command = Invocation {
        program: "relative".into(),
        args: vec![],
        vscode_node: false,
        npm_node: false,
    };
    let cancel = Arc::new(AtomicBool::new(false));
    assert!(checked_step(&mut runner, &command, &cancel, "test").is_err());
    assert_eq!(runner.calls, 0);
    command.program = std::env::current_exe().unwrap();
    for _ in 0..2 {
        let error = checked_step(&mut runner, &command, &cancel, "test").unwrap_err();
        assert!(error.is::<Cancelled>());
        assert!(!format!("{error:#}").contains("private"));
    }
    assert_eq!(runner.calls, 1);
}

fn configure_npm(command: &mut Command) {
    // npm CLI options pin behavior; remove environment overrides, credentials and Node preloads.
    for (name, _) in std::env::vars_os() {
        if npm_environment_override(&name.to_string_lossy()) {
            command.env_remove(name);
        }
    }
}
fn npm_environment_override(name: &str) -> bool {
    let name = name.to_ascii_uppercase();
    name.starts_with("NPM_CONFIG_") || matches!(name.as_str(), "NODE_OPTIONS" | "NODE_PATH")
}
#[cfg(any(windows, test))]
fn configure_pip(command: &mut Command) -> Result<()> {
    crate::pip::check_environment()?;
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("PIP_") || upper.starts_with("PYTHON") {
            command.env_remove(name);
        }
    }
    let null = if cfg!(windows) { "nul" } else { "/dev/null" };
    command.env("PIP_CONFIG_FILE", null).env("NETRC", null);
    Ok(())
}
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn brew_read_only(command: &mut Command) {
    command
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .env("HOMEBREW_NO_ANALYTICS", "1")
        .env("HOMEBREW_NO_INSTALL_CLEANUP", "1")
        .env("HOMEBREW_NO_ENV_HINTS", "1")
        .env("HOMEBREW_NO_INSTALL_FROM_API", "1");
}

#[cfg(target_os = "macos")]
fn configure_macos_inventory(command: &mut Command) {
    // Inventory must not inherit auto-update, runtime injection or alternate store overrides.
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if ["HOMEBREW_", "CARGO_", "RUSTUP_", "UV_", "DYLD_", "VSCODE_"]
            .iter()
            .any(|prefix| upper.starts_with(prefix))
            || matches!(
                upper.as_str(),
                "RUBYOPT"
                    | "RUBYLIB"
                    | "BASH_ENV"
                    | "ENV"
                    | "NODE_OPTIONS"
                    | "NODE_PATH"
                    | "XDG_CONFIG_HOME"
                    | "XDG_DATA_HOME"
            )
        {
            command.env_remove(name);
        }
    }
    brew_read_only(command);
    command
        .env("UV_OFFLINE", "1")
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("LC_ALL", "C")
        .env("LANG", "C");
}

fn network_provider(invocation: &Invocation) -> Option<&'static str> {
    if invocation.npm_node {
        return Some("npm");
    }
    #[cfg(any(windows, test))]
    if crate::pip::is_invocation(invocation) {
        return Some("pip");
    }
    let name = invocation
        .program
        .file_name()?
        .to_str()?
        .trim_end_matches(".exe");
    match name {
        "brew" => Some("brew"),
        "rustup" => Some("rustup"),
        "cargo" => Some("cargo"),
        "git" => Some("git"),
        "uv" => Some("uv"),
        "mise" => Some("mise"),
        _ => None,
    }
}

fn sensitive_environment_name(name: &std::ffi::OsStr) -> bool {
    let upper = name.to_string_lossy().to_ascii_uppercase();
    matches!(
        upper.as_str(),
        "TOKEN" | "PASSWORD" | "PASSWD" | "SSH_AUTH_SOCK" | "GPG_AGENT_INFO"
    ) || upper.contains("_ACCESS_KEY")
        || [
            "_TOKEN",
            "_SECRET",
            "_PASSWORD",
            "_PASSWD",
            "_API_KEY",
            "_ACCESS_KEY",
            "_CREDENTIALS",
            "_AUTH",
        ]
        .iter()
        .any(|suffix| upper.ends_with(suffix))
}
fn network_arguments(
    invocation: &Invocation,
    profile: &crate::network::NetworkProfile,
) -> Result<Vec<String>> {
    use crate::network::ProxyMode;
    crate::network::validate(profile)?;
    let mut args = invocation.args.clone();
    let Some(provider) = network_provider(invocation) else {
        return Ok(args);
    };
    let mut options = Vec::new();
    match provider {
        "npm" => {
            for arg in &mut args {
                if arg.starts_with("--registry=") {
                    *arg = format!("--registry={}", profile.npm_registry);
                }
            }
            if !args.iter().any(|arg| arg == "--strict-ssl=true") {
                options.push("--strict-ssl=true".into());
            }
            match profile.mode {
                ProxyMode::Manual => options.extend([
                    format!("--proxy={}", profile.proxy_url),
                    format!("--https-proxy={}", profile.proxy_url),
                    "--noproxy=".into(),
                ]),
                ProxyMode::Direct => options.extend([
                    "--proxy=null".into(),
                    "--https-proxy=null".into(),
                    "--noproxy=*".into(),
                ]),
                ProxyMode::Inherit => {}
            }
        }
        "pip" => {
            for arg in &mut args {
                if arg.starts_with("--index-url=") {
                    *arg = format!("--index-url={}", profile.python_index);
                }
            }
            if profile.mode == ProxyMode::Manual {
                options.push(format!("--proxy={}", profile.proxy_url));
            }
        }
        "uv" if args.first().is_some_and(|a| a == "tool")
            && args
                .get(1)
                .is_some_and(|a| matches!(a.as_str(), "install" | "upgrade")) =>
        {
            options.push(format!("--default-index={}", profile.python_index));
        }
        "cargo" if profile.cargo_index != crate::network::NetworkProfile::default().cargo_index => {
            // CLI source replacement preserves Cargo's checksum validation and existing --locked policy.
            options.extend([
                "--config".into(),
                "source.crates-io.replace-with=\"ltsc-studio\"".into(),
                "--config".into(),
                format!("source.ltsc-studio.registry=\"{}\"", profile.cargo_index),
            ]);
            options.extend(args);
            return Ok(options);
        }
        _ => {}
    }
    let insert = args.iter().position(|a| a == "--").unwrap_or(args.len());
    args.splice(insert..insert, options);
    Ok(args)
}
fn configure_network(
    command: &mut Command,
    invocation: &Invocation,
    profile: &crate::network::NetworkProfile,
) -> Result<()> {
    use crate::network::ProxyMode;
    crate::network::validate(profile)?;
    let Some(provider) = network_provider(invocation) else {
        return Ok(());
    };
    if provider == "uv" {
        for (name, _) in std::env::vars_os() {
            let name_text = name.to_string_lossy().to_ascii_uppercase();
            if name_text.starts_with("UV_INDEX")
                || matches!(
                    name_text.as_str(),
                    "UV_DEFAULT_INDEX"
                        | "UV_EXTRA_INDEX_URL"
                        | "UV_FIND_LINKS"
                        | "UV_NO_INDEX"
                        | "UV_INSECURE_HOST"
                        | "UV_NATIVE_TLS"
                        | "UV_NO_VERIFY_HASHES"
                )
            {
                command.env_remove(name);
            }
        }
    }
    if profile.mode == ProxyMode::Inherit {
        return Ok(());
    }
    for (name, _) in std::env::vars_os() {
        if matches!(
            name.to_string_lossy().to_ascii_uppercase().as_str(),
            "HTTP_PROXY" | "HTTPS_PROXY" | "ALL_PROXY" | "NO_PROXY" | "PROXY" | "CARGO_HTTP_PROXY"
        ) {
            command.env_remove(name);
        }
    }
    command.env_remove("PROXY").env_remove("proxy");
    let proxy = if profile.mode == ProxyMode::Manual {
        profile.proxy_url.as_str()
    } else {
        ""
    };
    let bypass = if profile.mode == ProxyMode::Direct {
        "*"
    } else {
        ""
    };
    for name in studio_core::network::HTTP_KEYS {
        command.env(name, proxy);
    }
    for name in studio_core::network::ALL_KEYS {
        command.env(name, "");
    }
    for name in studio_core::network::NO_PROXY_KEYS {
        command.env(name, bypass);
    }
    command.env("CARGO_HTTP_PROXY", proxy);
    Ok(())
}

fn decode(bytes: Vec<u8>) -> String {
    const UTF16_LE_BOM: &[u8] = &[0xff, 0xfe];
    if bytes.starts_with(UTF16_LE_BOM) || (bytes.len() > 3 && bytes[1] == 0 && bytes[3] == 0) {
        let bytes = bytes.trim_prefix(UTF16_LE_BOM);
        let (words, trailing) = bytes.as_chunks::<2>();
        char::decode_utf16(words.iter().copied().map(u16::from_le_bytes))
            .map(|character| character.unwrap_or(char::REPLACEMENT_CHARACTER))
            .chain((!trailing.is_empty()).then_some(char::REPLACEMENT_CHARACTER))
            .collect()
    } else {
        String::from_utf8(bytes)
            .unwrap_or_else(|error| String::from_utf8_lossy(error.as_bytes()).into_owned())
    }
}
#[cfg(any(windows, target_os = "macos", test))]
pub(crate) fn run_bounded(
    invocation: &Invocation,
    cancel: &Arc<AtomicBool>,
    timeout: Duration,
) -> Result<Output> {
    if invocation.npm_node || invocation.vscode_node {
        return run_javascript(invocation, cancel, timeout, false);
    }
    run_configured(invocation, cancel, timeout, |_| {})
}
#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
pub(crate) fn run_inventory(
    invocation: &Invocation,
    cancel: &Arc<AtomicBool>,
    timeout: Duration,
) -> Result<Output> {
    if invocation.npm_node || invocation.vscode_node {
        return run_javascript(invocation, cancel, timeout, true);
    }
    if invocation
        .args
        .starts_with(&["install".into(), "--list".into()])
        || invocation.args == crate::python_tools::list_args()
    {
        return runtime(&invocation.program, timeout, None, configure_inventory)?
            .run(invocation, cancel);
    }
    run_configured(invocation, cancel, timeout, configure_inventory)
}
/// Never interpret a warning or a partial list as proof of absence.
/// uv 0.14 writes its successful empty-list message on the error stream.
pub(crate) fn clean_inventory(kind: &str, args: &[String], output: &Output) -> bool {
    output.stderr.trim().is_empty()
        || (kind == "uv"
            && args == crate::python_tools::list_args()
            && studio_core::uv::explicit_empty(&output.stdout, &output.stderr))
}

pub(crate) fn user_home() -> Result<PathBuf> {
    ensure!(
        crate::environment::NATIVE_RUNTIMES,
        "Unsupported native runtime host"
    );
    let name = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    let home = studio_core::input::env_directory(name)?;
    ensure!(home.is_dir(), "A standard absolute user home is required");
    Ok(home)
}

#[cfg(not(any(windows, target_os = "macos")))]
pub(crate) fn standard_tool(name: &str) -> Result<PathBuf> {
    let home = user_home()?;
    ensure!(matches!(name, "uv" | "mise"), "Unsupported tool");
    for base in [
        home.join(".local/bin"),
        PathBuf::from("/usr/local/bin"),
        PathBuf::from("/usr/bin"),
    ] {
        let path = base.join(name);
        match studio_core::input::open_program(&path) {
            Ok(_) => return Ok(path),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        }
    }
    #[cfg(target_os = "linux")]
    {
        Err(
            anyhow::Error::new(crate::backup::MissingProvider).context(format!(
                "Install {name} in a supported standard location first"
            )),
        )
    }
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("Unsupported native runtime host")
}

use studio_core::input::SelectedFile;

/// Pin the interpreter and the selected JS file together, including during
/// post-install inventory. The tool's transitive dependencies aren't pinned.
pub(crate) fn javascript_runner<'a>(
    program: &Path,
    cli: &Path,
    timeout: Duration,
    directory: &'a studio_core::output::Workspace,
    inventory: bool,
) -> Result<impl Runner + use<'a>> {
    struct Script<R> {
        runtime: R,
        entry: SelectedFile,
    }
    impl<R: Runner> Runner for Script<R> {
        fn run(&mut self, invocation: &Invocation, cancel: &Arc<AtomicBool>) -> Result<Output> {
            let cli = Path::new(invocation.args.first().context("Missing CLI entry point")?);
            let name = match (invocation.npm_node, invocation.vscode_node) {
                (true, false) => "npm-cli.js",
                (false, true) => "cli.js",
                _ => anyhow::bail!("Expected one JavaScript provider"),
            };
            ensure!(
                cli.is_absolute() && cli.file_name().is_some_and(|leaf| leaf == name),
                "Unexpected CLI entry point"
            );
            let check = || -> Result<()> {
                ensure!(
                    !studio_core::input::is_link(&cli.symlink_metadata()?),
                    "Linked CLI entry point"
                );
                self.entry.check(cli)?;
                if invocation.npm_node {
                    let prefix = invocation
                        .args
                        .windows(2)
                        .find(|args| args[0] == "--prefix")
                        .context("Missing npm prefix")?;
                    crate::npm_tools::check_prefix(Path::new(&prefix[1]))?;
                } else {
                    let profile = user_home()?.join(".vscode");
                    studio_core::input::regular_directory_if_present(&profile)?;
                    studio_core::input::regular_directory_if_present(&profile.join("extensions"))?;
                }
                Ok(())
            };
            check()?;
            let output = self.runtime.run(invocation, cancel)?;
            check()?;
            Ok(output)
        }
    }
    let runtime = runtime(program, timeout, Some(directory), move |command| {
        command.current_dir(directory.path());
        for (name, _) in std::env::vars_os() {
            let key = name.to_string_lossy().to_ascii_uppercase();
            if ["VSCODE_", "ELECTRON_", "NODE_", "NPM_"]
                .iter()
                .any(|prefix| key.starts_with(prefix))
                && key != "ELECTRON_RUN_AS_NODE"
            {
                command.env_remove(name);
            }
        }
        if command.get_args().next().is_some_and(|arg| {
            Path::new(arg)
                .file_name()
                .is_some_and(|leaf| leaf == "npm-cli.js")
        }) {
            command.env("NPM_CONFIG_CACHE", directory.path().join("cache"));
        }
        if inventory {
            configure_inventory(command);
        }
    })?;
    Ok(Script {
        runtime,
        entry: SelectedFile::source(cli)?,
    })
}

#[cfg(any(windows, target_os = "linux", target_os = "macos", test))]
fn run_javascript(
    invocation: &Invocation,
    cancel: &Arc<AtomicBool>,
    timeout: Duration,
    inventory: bool,
) -> Result<Output> {
    let cli = Path::new(invocation.args.first().context("Missing CLI entry point")?);
    let directory = studio_core::output::Workspace::new("studio-script-")?;
    javascript_runner(&invocation.program, cli, timeout, &directory, inventory)?
        .run(invocation, cancel)
}

/// Retain one selected executable across inventory, installation and readback.
/// Some package managers expose a symlink. Pin its target and reject a change
/// to either the selection or the executable before reporting success.
pub(crate) fn runtime<'a, F: Fn(&mut Command)>(
    program: &Path,
    timeout: Duration,
    directory: Option<&'a studio_core::output::Workspace>,
    configure: F,
) -> Result<impl Runner + use<'a, F>> {
    struct Native<'a, F> {
        directory: Option<&'a studio_core::output::Workspace>,
        program: SelectedFile,
        timeout: Duration,
        configure: F,
    }
    impl<F: Fn(&mut Command)> Runner for Native<'_, F> {
        fn run(&mut self, invocation: &Invocation, cancel: &Arc<AtomicBool>) -> Result<Output> {
            let check = || -> Result<()> {
                if let Some(work) = self.directory {
                    work.verify()?;
                }
                self.program.check(&invocation.program).map_err(Into::into)
            };
            check()?;
            let mut selected = invocation.clone();
            selected.program = self.program.path().to_owned();
            let output = run_configured(&selected, cancel, self.timeout, |command| {
                for (name, _) in std::env::vars_os() {
                    let key = name.to_string_lossy().to_ascii_uppercase();
                    if key.starts_with("DYLD_")
                        || key.starts_with("LD_")
                        || matches!(
                            key.as_str(),
                            "BASH_ENV" | "ENV" | "NODE_OPTIONS" | "NODE_PATH"
                        )
                        || sensitive_environment_name(&name)
                    {
                        command.env_remove(name);
                    }
                }
                (self.configure)(command);
            })?;
            check()?;
            Ok(output)
        }
    }
    Ok(Native {
        program: SelectedFile::program(program)?,
        timeout,
        directory,
        configure,
    })
}

pub(crate) fn configure_toolchain(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("RUSTUP_") || upper.starts_with("CARGO_") {
            command.env_remove(name);
        }
    }
    command.env("RUSTUP_AUTO_INSTALL", "0");
}

pub(crate) fn mise_runner(
    program: &Path,
    timeout: Duration,
    directory: &studio_core::output::Workspace,
) -> Result<impl Runner> {
    let workspace = directory.path();
    ensure!(
        workspace.is_absolute() && workspace.is_dir(),
        "Mise requires an absolute isolated workspace"
    );
    runtime(program, timeout, Some(directory), move |command| {
        for (name, _) in std::env::vars_os() {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            if upper.starts_with("MISE_")
                || matches!(
                    upper.as_str(),
                    "XDG_CONFIG_HOME" | "XDG_DATA_HOME" | "XDG_CACHE_HOME" | "XDG_STATE_HOME"
                )
            {
                command.env_remove(name);
            }
        }
        command
            .current_dir(workspace)
            .env("MISE_CONFIG_DIR", workspace.join("global-config"))
            .env(
                "MISE_SYSTEM_CONFIG_FILE",
                workspace.join("system-config.toml"),
            )
            .env("MISE_CEILING_PATHS", workspace)
            .env("MISE_NO_ENV", "1")
            .env("MISE_NO_HOOKS", "1")
            .env("MISE_JOBS", "1")
            .env("NO_COLOR", "1");
    })
}
/// Pin both executables before starting a deployment. Only these adapters
/// may query the reviewed upstream or install to a selected Cargo root.
pub(crate) fn cargo_runner(
    program: &Path,
    timeout: Duration,
    workspace: &Path,
) -> Result<impl Runner + use<>> {
    ensure!(
        program
            .file_name()
            .is_some_and(|name| name == if cfg!(windows) { "cargo.exe" } else { "cargo" }),
        "Expected the supported Cargo executable"
    );
    let workspace = workspace.to_owned();
    runtime(program, timeout, None, move |command| {
        studio_core::git::public_source(command, &workspace);
        isolate_build_tools(command);
        command
            .env("CARGO_HOME", &workspace)
            .env("CARGO_TERM_COLOR", "never")
            .env("RUSTUP_AUTO_INSTALL", "0");
        if command.get_args().any(|arg| arg == "--list") {
            command.env("CARGO_NET_OFFLINE", "true");
        }
    })
}

pub(crate) fn git_source_runner(
    program: &Path,
    timeout: Duration,
    workspace: &Path,
) -> Result<impl Runner + use<>> {
    ensure!(
        program
            .file_name()
            .is_some_and(|name| name == if cfg!(windows) { "git.exe" } else { "git" }),
        "Expected the supported Git executable"
    );
    let workspace = workspace.to_owned();
    runtime(program, timeout, None, move |command| {
        studio_core::git::anonymous(command, &workspace);
        isolate_build_tools(command);
    })
}

fn isolate_build_tools(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let key = name.to_string_lossy().to_ascii_uppercase();
        if ["CARGO_", "RUSTUP_", "RUSTC_"]
            .iter()
            .any(|prefix| key.starts_with(prefix))
            || matches!(
                key.as_str(),
                "RUSTFLAGS" | "RUSTC" | "RUSTDOC" | "RUSTDOCFLAGS" | "RUSTC_BOOTSTRAP"
            )
        {
            command.env_remove(name);
        }
    }
}

/// Source resolution is limited to the supported installation paths.
/// User-reviewed Git settings retain their existing PATH lookup.
pub(crate) fn git_program(allow_path: bool) -> Result<PathBuf> {
    #[cfg(windows)]
    let mut candidates = crate::windows::git_candidates();
    #[cfg(not(windows))]
    let mut candidates = if cfg!(target_os = "macos") {
        vec![
            PathBuf::from("/opt/homebrew/bin/git"),
            PathBuf::from("/usr/local/bin/git"),
            PathBuf::from("/Library/Developer/CommandLineTools/usr/bin/git"),
            PathBuf::from("/Applications/Xcode.app/Contents/Developer/usr/bin/git"),
        ]
    } else {
        vec![
            PathBuf::from("/usr/local/bin/git"),
            PathBuf::from("/usr/bin/git"),
        ]
    };
    #[cfg(target_os = "linux")]
    candidates.insert(0, user_home()?.join(".local/bin/git"));
    if allow_path && let Some(path) = std::env::var_os("PATH") {
        let executable = if cfg!(windows) { "git.exe" } else { "git" };
        candidates.extend(
            std::env::split_paths(&path)
                .filter(|path| path.is_absolute())
                .map(|path| path.join(executable)),
        );
    }
    for candidate in candidates {
        match candidate.symlink_metadata() {
            Ok(metadata) => {
                #[cfg(windows)]
                ensure!(
                    !studio_core::input::is_link(&metadata) && metadata.is_file(),
                    "Expected a regular Git executable"
                );
                #[cfg(not(windows))]
                ensure!(
                    metadata.is_file() || metadata.is_symlink(),
                    "Expected a Git executable"
                );
                return Ok(candidate);
            }
            Err(error)
                if matches!(
                    error.kind(),
                    std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory
                ) =>
            {
                continue;
            }
            Err(error) => return Err(error.into()),
        }
    }
    anyhow::bail!("Install Git in a supported standard location first")
}

fn validate_git_location(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute(),
        "Git configuration paths must be absolute"
    );
    // Git for Windows returns "key missing" for some verbatim paths,
    // even if the file exists. Don't translate a device path to a possibly
    // different destination or treat the profile as empty.
    #[cfg(windows)]
    {
        use std::path::{Component, Prefix};
        ensure!(
            matches!(path.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)|Prefix::UNC(..))),
            "Git requires a standard drive or UNC path for global settings"
        );
    }
    Ok(())
}

pub(crate) fn git_config_runner<'a>(
    git: &Path,
    timeout: Duration,
    directory: &'a studio_core::output::Workspace,
) -> Result<impl Runner + use<'a>> {
    ensure!(
        git.file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case(if cfg!(windows) {
                "git.exe"
            } else {
                "git"
            })),
        "Expected a Git executable"
    );
    // Relative overrides resolve against the subprocess directory. Refuse to
    // redirect an existing profile to the isolated working directory.
    if let Some(value) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        validate_git_location(Path::new(&value))?;
    } else {
        for name in ["HOME", "XDG_CONFIG_HOME"] {
            if let Some(value) = std::env::var_os(name).filter(|v| !v.is_empty()) {
                validate_git_location(Path::new(&value))?;
            }
        }
    }
    runtime(git, timeout, Some(directory), move |command| {
        for (name, _) in std::env::vars_os() {
            if should_remove_git_environment(&name) {
                command.env_remove(name);
            }
        }
        command
            .current_dir(directory.path())
            .env(
                "GIT_CEILING_DIRECTORIES",
                directory.path().parent().unwrap_or(directory.path()),
            )
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_TERMINAL_PROMPT", "0");
    })
}

fn should_remove_git_environment(name: &std::ffi::OsStr) -> bool {
    let upper = name.to_string_lossy().to_ascii_uppercase();
    upper.starts_with("GIT_") && upper != "GIT_CONFIG_GLOBAL"
}
pub(crate) fn configure_python_tools(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if upper.starts_with("UV_")
            || upper.starts_with("PYTHON")
            || matches!(
                upper.as_str(),
                "CONDA_PREFIX" | "VIRTUAL_ENV" | "XDG_DATA_HOME" | "XDG_BIN_HOME"
            )
        {
            command.env_remove(name);
        }
    }
    command
        .env_remove("UV_OFFLINE")
        .env("UV_NO_CONFIG", "1")
        .env("UV_PYTHON_DOWNLOADS", "never");
    if command.get_args().take(2).eq(["tool", "list"]) {
        command.env("UV_OFFLINE", "1");
    }
}
fn configure_inventory(command: &mut Command) {
    for (name, _) in std::env::vars_os() {
        let upper = name.to_string_lossy().to_ascii_uppercase();
        if ["CARGO_", "RUSTUP_", "UV_", "VSCODE_"]
            .iter()
            .any(|prefix| upper.starts_with(prefix))
            || matches!(upper.as_str(), "NODE_OPTIONS" | "NODE_PATH")
        {
            command.env_remove(name);
        }
    }
    if command.get_args().take(2).eq(["tool", "list"]) {
        configure_python_tools(command);
    }
    if command.get_args().take(2).eq(["install", "--list"]) {
        command.env("CARGO_NET_OFFLINE", "true");
    }
    command
        .env("RUSTUP_AUTO_INSTALL", "0")
        .env("UV_OFFLINE", "1")
        .env("UV_PYTHON_DOWNLOADS", "never");
}
pub(crate) fn run_configured(
    invocation: &Invocation,
    cancel: &AtomicBool,
    timeout: Duration,
    configure: impl FnOnce(&mut Command),
) -> Result<Output> {
    ensure!(
        invocation.program.is_absolute(),
        "Command must use a trusted absolute executable path"
    );
    if cancel.load(Ordering::Acquire) {
        return Ok(Output {
            code: u32::MAX,
            stdout: String::new(),
            stderr: String::new(),
            cancelled: true,
            timed_out: false,
        });
    }
    let network = crate::network::active_profile();
    let args = if let Some(profile) = &network {
        network_arguments(invocation, profile)?
    } else {
        invocation.args.clone()
    };
    let mut command = Command::new(&invocation.program);
    command.args(&args);
    if invocation.vscode_node {
        ensure!(
            invocation.program.file_name().is_some_and(|name| {
                (cfg!(windows) && name.eq_ignore_ascii_case("Code.exe"))
                    || (cfg!(target_os = "macos") && name == "Electron")
                    || (cfg!(target_os = "linux") && name == "code")
            }),
            "VS Code node environment is restricted to the supported Code executable"
        );
        command
            .env("ELECTRON_RUN_AS_NODE", "1")
            .env_remove("VSCODE_DEV")
            .env_remove("VSCODE_PORTABLE");
    }
    if invocation.npm_node {
        ensure!(
            !invocation.vscode_node
                && invocation.program.file_name().is_some_and(|name| {
                    (cfg!(windows) && name.eq_ignore_ascii_case("node.exe"))
                        || (cfg!(any(target_os = "macos", target_os = "linux")) && name == "node")
                }),
            "npm environment is restricted to the supported Node executable"
        );
        command.env_remove("ELECTRON_RUN_AS_NODE");
        configure_npm(&mut command);
    }
    #[cfg(any(windows, test))]
    if crate::pip::is_invocation(invocation) {
        configure_pip(&mut command)?;
    }
    #[cfg(target_os = "macos")]
    configure_macos_inventory(&mut command);
    if let Some(parent) = invocation.program.parent() {
        command.current_dir(parent);
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        command.creation_flags(0x08000000);
    }
    configure(&mut command);
    if let Some(profile) = &network {
        configure_network(&mut command, invocation, profile)?;
    }
    #[cfg(windows)]
    let guard = studio_platform::WinGetAlias::for_program(&invocation.program)?;
    #[cfg(not(windows))]
    let guard = None::<std::fs::File>;
    let result = studio_core::process::run_guarded(
        &mut command,
        timeout,
        || cancel.load(Ordering::Acquire),
        guard,
    )?;
    Ok(Output {
        code: result
            .status
            .and_then(|s| s.code())
            .map(|c| c as u32)
            .unwrap_or(u32::MAX),
        stdout: decode(result.stdout),
        stderr: decode(result.stderr),
        cancelled: result.cancelled,
        timed_out: result.timed_out,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{
        io::{self, Write},
        thread,
    };
    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn cargo_and_git_tools_use_isolated_working_directories() {
        use std::{fs, os::unix::fs::PermissionsExt, sync::atomic::AtomicU64};
        static NEXT: AtomicU64 = AtomicU64::new(0);

        let root = std::env::temp_dir().join(format!(
            "devenv-studio-isolated-cwd-{}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&root).expect("Create isolated process test directory");
        let cargo_home = root.join("cargo-home");
        let git_home = root.join("git-home");
        fs::create_dir(&cargo_home).unwrap();
        fs::create_dir(&git_home).unwrap();
        let cargo = root.join("cargo");
        let git = root.join("git");
        for executable in [&cargo, &git] {
            fs::write(executable, "#!/bin/sh\npwd\n").unwrap();
            let mut permissions = fs::metadata(executable).unwrap().permissions();
            permissions.set_mode(0o700);
            fs::set_permissions(executable, permissions).unwrap();
        }
        let cancel = Arc::new(AtomicBool::new(false));
        let invocation = |program: PathBuf| Invocation {
            program,
            args: Vec::new(),
            vscode_node: false,
            npm_node: false,
        };
        let cargo_output = cargo_runner(&cargo, Duration::from_secs(5), &cargo_home)
            .unwrap()
            .run(&invocation(cargo), &cancel)
            .unwrap();
        assert_eq!(
            cargo_output.stdout.trim(),
            fs::canonicalize(&cargo_home).unwrap().to_string_lossy()
        );
        let git_output = git_source_runner(&git, Duration::from_secs(5), &git_home)
            .unwrap()
            .run(&invocation(git), &cancel)
            .unwrap();
        assert_eq!(
            git_output.stdout.trim(),
            fs::canonicalize(&git_home).unwrap().to_string_lossy()
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn git_head_uses_fixed_https_arguments_and_scrubs_credentials() {
        use crate::network::{NetworkProfile, ProxyMode};
        let invocation = Invocation {
            program: PathBuf::from("/usr/bin/git"),
            args: vec![
                "ls-remote".into(),
                "--symref".into(),
                "https://github.com/BurntSushi/ripgrep.git".into(),
                "HEAD".into(),
            ],
            vscode_node: false,
            npm_node: false,
        };
        let profile = NetworkProfile {
            mode: ProxyMode::Manual,
            proxy_url: "http://127.0.0.1:7890".into(),
            cargo_index: "sparse+https://packages.example/crates/".into(),
            ..NetworkProfile::default()
        };
        assert_eq!(network_provider(&invocation), Some("git"));
        assert_eq!(
            network_arguments(&invocation, &profile).unwrap(),
            invocation.args
        );
        for name in [
            "GITHUB_TOKEN",
            "AWS_ACCESS_KEY_ID",
            "OPENAI_API_KEY",
            "DB_PASSWORD",
            "SSH_AUTH_SOCK",
        ] {
            assert!(sensitive_environment_name(std::ffi::OsStr::new(name)));
        }
        assert!(!sensitive_environment_name(std::ffi::OsStr::new("PATH")));
    }

    #[test]
    fn reviewed_network_rewrites_sources_and_proxy_before_package_delimiter() {
        use crate::network::{NetworkProfile, ProxyMode};
        let profile = NetworkProfile {
            mode: ProxyMode::Manual,
            proxy_url: "http://127.0.0.1:7890".into(),
            npm_registry: "https://packages.example/npm/".into(),
            python_index: "https://packages.example/simple/".into(),
            cargo_index: "sparse+https://packages.example/crates/".into(),
            ..NetworkProfile::default()
        };
        let make = |name: &str, args: &[&str]| Invocation {
            program: std::env::temp_dir().join(name),
            args: args.iter().map(|s| s.to_string()).collect(),
            npm_node: name == "node",
            vscode_node: false,
        };
        let npm = make(
            "node",
            &[
                "npm-cli.js",
                "install",
                "--registry=https://registry.npmjs.org/",
                "--ignore-scripts",
                "--",
                "typescript",
            ],
        );
        let args = network_arguments(&npm, &profile).unwrap();
        let delimiter = args.iter().position(|a| a == "--").unwrap();
        assert_eq!(&args[delimiter + 1..], ["typescript"]);
        assert!(args[..delimiter].contains(&"--registry=https://packages.example/npm/".into()));
        assert!(args[..delimiter].contains(&"--proxy=http://127.0.0.1:7890".into()));
        assert!(
            args.contains(&"--strict-ssl=true".into()) && args.contains(&"--ignore-scripts".into())
        );
        let uv = make(
            "uv",
            &[
                "tool",
                "install",
                "--no-config",
                "--no-python-downloads",
                "ruff",
            ],
        );
        assert!(
            network_arguments(&uv, &profile)
                .unwrap()
                .contains(&"--default-index=https://packages.example/simple/".into())
        );
        let uv_upgrade = make("uv", &["tool", "upgrade", "--no-config", "ruff"]);
        assert!(
            network_arguments(&uv_upgrade, &profile)
                .unwrap()
                .contains(&"--default-index=https://packages.example/simple/".into())
        );
        let cargo = make(
            "cargo",
            &["install", "--locked", "--registry", "crates-io", "ripgrep"],
        );
        let args = network_arguments(&cargo, &profile).unwrap();
        assert_eq!(args[0], "--config");
        assert!(args.contains(&"source.crates-io.replace-with=\"ltsc-studio\"".into()));
        assert!(args.contains(&"--locked".into()));
        let pip = make(
            "python.exe",
            &[
                "-E",
                "-P",
                "-m",
                "pip",
                "--isolated",
                "install",
                "--index-url=https://pypi.org/simple",
                "--only-binary=:all:",
                "--",
                "ruff",
            ],
        );
        let args = network_arguments(&pip, &profile).unwrap();
        assert!(args.contains(&"--index-url=https://packages.example/simple/".into()));
        assert!(
            args.contains(&"--only-binary=:all:".into()) && args.contains(&"--isolated".into())
        );
        let unsupported = make("winget.exe", &["install", "--id", "Git.Git"]);
        assert_eq!(
            network_arguments(&unsupported, &profile).unwrap(),
            unsupported.args
        );
    }

    #[test]
    fn direct_and_manual_network_environment_override_conflicting_routes_without_mutating_parent() {
        use crate::network::{NetworkProfile, ProxyMode};
        let invocation = Invocation {
            program: std::env::temp_dir().join("cargo"),
            args: vec![],
            vscode_node: false,
            npm_node: false,
        };
        let parent = std::env::var_os("HTTPS_PROXY");
        for mode in [ProxyMode::Direct, ProxyMode::Manual] {
            let profile = NetworkProfile {
                mode,
                proxy_url: if mode == ProxyMode::Manual {
                    "http://[::1]:7890".into()
                } else {
                    String::new()
                },
                ..NetworkProfile::default()
            };
            let mut command = Command::new("unused");
            command.env("PROXY", "http://old.invalid:80");
            configure_network(&mut command, &invocation, &profile).unwrap();
            let values: std::collections::BTreeMap<_, _> = command
                .get_envs()
                .map(|(k, v)| {
                    (
                        if cfg!(windows) {
                            k.to_string_lossy().to_ascii_uppercase()
                        } else {
                            k.to_string_lossy().into_owned()
                        },
                        v.map(|v| v.to_string_lossy().into_owned()),
                    )
                })
                .collect();
            assert_eq!(values["PROXY"], None);
            assert_eq!(
                values["CARGO_HTTP_PROXY"].as_deref(),
                Some(profile.proxy_url.as_str())
            );
            // Windows command environments merge differently cased names.
            let http_key = if cfg!(windows) {
                "HTTP_PROXY"
            } else {
                "http_proxy"
            };
            assert_eq!(values[http_key], values["HTTPS_PROXY"]);
            assert_eq!(
                values["NO_PROXY"].as_deref(),
                Some(if mode == ProxyMode::Direct { "*" } else { "" })
            );
        }
        assert_eq!(std::env::var_os("HTTPS_PROXY"), parent);
        let mut unsupported = Command::new("unused");
        let command = Invocation {
            program: std::env::temp_dir().join("winget.exe"),
            ..invocation
        };
        configure_network(&mut unsupported, &command, &NetworkProfile::default()).unwrap();
        assert_eq!(unsupported.get_envs().count(), 0);
    }

    #[test]
    fn child_fixture() {
        if let Ok(mode) = std::env::var("LTSC_DEPLOYMENT_CHILD") {
            if mode == "sleep" {
                thread::sleep(Duration::from_secs(60));
            } else {
                io::stdout().write_all(b"out-complete").unwrap();
                io::stderr().write_all(b"err-complete").unwrap();
            }
        }
    }
    #[test]
    fn standard_runner_captures_both_streams_and_spawn_failure() {
        // The child is this test binary, with one fixture selected. No shell or live system task.
        let exe = std::env::current_exe().unwrap();
        let inv = Invocation {
            vscode_node: false,
            npm_node: false,
            program: exe,
            args: vec![
                "--exact".into(),
                "process::tests::child_fixture".into(),
                "--nocapture".into(),
            ],
        };
        let out = run_configured(
            &inv,
            &Arc::new(AtomicBool::new(false)),
            Duration::from_secs(10),
            |c| {
                c.env("LTSC_DEPLOYMENT_CHILD", "output");
            },
        )
        .unwrap();
        assert_eq!(out.code, 0);
        assert!(!out.timed_out);
        assert!(out.stdout.contains("out-complete"));
        assert!(out.stderr.contains("err-complete"));
        let invalid = Invocation {
            vscode_node: false,
            npm_node: false,
            program: std::env::temp_dir().join("ltsc-does-not-exist.exe"),
            args: vec![],
        };
        assert!(
            run_bounded(
                &invalid,
                &Arc::new(AtomicBool::new(false)),
                Duration::from_millis(20)
            )
            .is_err()
        );
    }
    #[test]
    fn cancelled_before_spawn_and_relative_paths_fail() {
        let inv = Invocation {
            vscode_node: false,
            npm_node: false,
            program: std::env::current_exe().unwrap(),
            args: vec![],
        };
        assert!(
            run_bounded(
                &inv,
                &Arc::new(AtomicBool::new(true)),
                Duration::from_secs(1)
            )
            .unwrap()
            .cancelled
        );
        assert!(
            run_bounded(
                &Invocation {
                    vscode_node: false,
                    npm_node: false,
                    program: "dism.exe".into(),
                    args: vec![]
                },
                &Arc::new(AtomicBool::new(false)),
                Duration::from_secs(1)
            )
            .is_err()
        );
    }
    #[test]
    fn actual_child_timeout_and_cancellation_are_reaped() {
        let inv = Invocation {
            vscode_node: false,
            npm_node: false,
            program: std::env::current_exe().unwrap(),
            args: vec![
                "--exact".into(),
                "process::tests::child_fixture".into(),
                "--nocapture".into(),
            ],
        };
        let output = run_configured(
            &inv,
            &Arc::new(AtomicBool::new(false)),
            Duration::from_millis(150),
            |c| {
                c.env("LTSC_DEPLOYMENT_CHILD", "sleep");
            },
        )
        .unwrap();
        assert!(output.timed_out);
        assert!(!output.cancelled);
        let cancel = Arc::new(AtomicBool::new(false));
        let trigger = cancel.clone();
        let thread = thread::spawn(move || {
            thread::sleep(Duration::from_millis(150));
            trigger.store(true, Ordering::Release);
        });
        let output = run_configured(&inv, &cancel, Duration::from_secs(10), |c| {
            c.env("LTSC_DEPLOYMENT_CHILD", "sleep");
        })
        .unwrap();
        thread.join().unwrap();
        assert!(output.cancelled);
        assert!(!output.timed_out);
    }
    #[test]
    fn npm_configuration_removes_case_insensitive_overrides_and_node_preloads() {
        for name in [
            "npm_config_registry",
            "NPM_CONFIG_PREFIX",
            "npm_config_@scope:registry",
            "NODE_OPTIONS",
            "node_path",
        ] {
            assert!(npm_environment_override(name));
        }
        for name in ["PATH", "APPDATA", "USERPROFILE", "NODE_ENV"] {
            assert!(!npm_environment_override(name));
        }
    }
    #[test]
    fn pip_child_uses_exact_null_config_without_changing_parent_environment() {
        let parent = std::env::var_os("PIP_CONFIG_FILE");
        let mut command = Command::new(std::env::current_exe().unwrap());
        configure_pip(&mut command).unwrap();
        let variables: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        let expected = if cfg!(windows) { "nul" } else { "/dev/null" };
        assert_eq!(
            variables[std::ffi::OsStr::new("PIP_CONFIG_FILE")],
            Some(std::ffi::OsStr::new(expected))
        );
        assert_eq!(
            variables[std::ffi::OsStr::new("NETRC")],
            Some(std::ffi::OsStr::new(expected))
        );
        assert_eq!(std::env::var_os("PIP_CONFIG_FILE"), parent);
    }
    #[cfg(target_os = "macos")]
    #[test]
    fn mac_inventory_disables_bootstrap_network_and_updates_without_changing_parent() {
        let prior = std::env::var_os("RUSTUP_AUTO_INSTALL");
        let mut command = Command::new(std::env::current_exe().unwrap());
        configure_macos_inventory(&mut command);
        let variables: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        for (name, value) in [
            ("HOMEBREW_NO_AUTO_UPDATE", "1"),
            ("HOMEBREW_NO_ANALYTICS", "1"),
            ("HOMEBREW_NO_INSTALL_CLEANUP", "1"),
            ("HOMEBREW_NO_INSTALL_FROM_API", "1"),
            ("RUSTUP_AUTO_INSTALL", "0"),
            ("UV_OFFLINE", "1"),
            ("LC_ALL", "C"),
        ] {
            assert_eq!(
                variables[std::ffi::OsStr::new(name)],
                Some(std::ffi::OsStr::new(value))
            );
        }
        assert_eq!(std::env::var_os("RUSTUP_AUTO_INSTALL"), prior);
    }
    #[test]
    fn uv_deployment_clears_offline_and_inherited_package_configuration() {
        let inherited_uv: Vec<_> = std::env::vars_os()
            .filter(|(name, _)| {
                name.to_string_lossy()
                    .to_ascii_uppercase()
                    .starts_with("UV_")
            })
            .map(|(name, _)| name)
            .collect();
        let mut command = Command::new("unused");
        configure_python_tools(&mut command);
        let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        for name in inherited_uv {
            if !["UV_NO_CONFIG", "UV_PYTHON_DOWNLOADS"].contains(&name.to_string_lossy().as_ref()) {
                assert_eq!(env.get(name.as_os_str()), Some(&None), "{name:?}");
            }
        }
        assert_eq!(env.get(std::ffi::OsStr::new("UV_OFFLINE")), Some(&None));
        assert!(
            env.get(std::ffi::OsStr::new("UV_DEFAULT_INDEX"))
                .is_none_or(Option::is_none)
        );
        assert_eq!(
            env.get(std::ffi::OsStr::new("UV_NO_CONFIG")),
            Some(&Some(std::ffi::OsStr::new("1")))
        );
        assert_eq!(
            env.get(std::ffi::OsStr::new("UV_PYTHON_DOWNLOADS")),
            Some(&Some(std::ffi::OsStr::new("never")))
        );
    }

    #[test]
    fn uv_inventory_is_offline_and_uses_the_same_sanitized_store_paths_as_deployment() {
        let mut command = Command::new("unused");
        command.args(["tool", "list"]);
        configure_python_tools(&mut command);
        let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        assert_eq!(
            env.get(std::ffi::OsStr::new("UV_OFFLINE")),
            Some(&Some(std::ffi::OsStr::new("1")))
        );
        assert_eq!(
            env.get(std::ffi::OsStr::new("UV_NO_CONFIG")),
            Some(&Some(std::ffi::OsStr::new("1")))
        );
        assert_eq!(
            env.get(std::ffi::OsStr::new("UV_PYTHON_DOWNLOADS")),
            Some(&Some(std::ffi::OsStr::new("never")))
        );
        for name in [
            "UV_TOOL_DIR",
            "UV_TOOL_BIN_DIR",
            "XDG_DATA_HOME",
            "XDG_BIN_HOME",
        ] {
            assert!(
                env.get(std::ffi::OsStr::new(name))
                    .is_none_or(Option::is_none)
            );
        }
    }

    #[test]
    fn inventory_disables_runtime_bootstrap_and_network_without_mutating_parent() {
        let mut command = Command::new("unused");
        configure_inventory(&mut command);
        let env: std::collections::BTreeMap<_, _> = command.get_envs().collect();
        assert_eq!(
            env.get(std::ffi::OsStr::new("RUSTUP_AUTO_INSTALL")),
            Some(&Some(std::ffi::OsStr::new("0")))
        );
        assert_eq!(
            env.get(std::ffi::OsStr::new("UV_OFFLINE")),
            Some(&Some(std::ffi::OsStr::new("1")))
        );
        assert_eq!(
            env.get(std::ffi::OsStr::new("UV_PYTHON_DOWNLOADS")),
            Some(&Some(std::ffi::OsStr::new("never")))
        );
        let invocation = Invocation {
            program: "relative.exe".into(),
            args: vec![],
            vscode_node: false,
            npm_node: false,
        };
        assert!(
            run_inventory(
                &invocation,
                &Arc::new(AtomicBool::new(false)),
                Duration::from_secs(1)
            )
            .is_err()
        );
    }
    #[test]
    fn utf16_dism_output_is_decoded() {
        assert_eq!(
            decode(
                "State : Enabled"
                    .encode_utf16()
                    .flat_map(u16::to_le_bytes)
                    .collect()
            ),
            "State : Enabled"
        );
    }

    #[test]
    fn utf16_decode_strips_only_the_initial_bom_and_reports_incomplete_units() {
        let mut bytes: Vec<_> = [0xfeff, b'A' as u16, 0xfeff, 0xd800, b'B' as u16]
            .into_iter()
            .flat_map(u16::to_le_bytes)
            .collect();
        bytes.push(0x42);

        assert_eq!(decode(bytes), "A\u{feff}\u{fffd}B\u{fffd}");
    }

    #[test]
    fn utf8_decode_handles_valid_text_and_malformed_bytes() {
        assert_eq!(decode("部署完成".as_bytes().to_vec()), "部署完成");
        assert_eq!(decode(b"status: \xff".to_vec()), "status: \u{fffd}");
    }

    #[test]
    fn git_profile_locations_must_resolve_outside_the_working_directory() {
        assert!(validate_git_location(Path::new("relative/profile")).is_err());
        #[cfg(windows)]
        {
            assert!(validate_git_location(Path::new(r"D:\测试 用户\.gitconfig")).is_ok());
            assert!(validate_git_location(Path::new(r"\\server\files\profile")).is_ok());
            for path in [
                r"\\?\D:\测试\.gitconfig",
                r"\\.\pipe\config",
                r"\\?\UNC\server\files\profile",
                r"D:relative",
            ] {
                assert!(validate_git_location(Path::new(path)).is_err());
            }
        }
        #[cfg(unix)]
        assert!(validate_git_location(Path::new("/tmp/测试 用户/.gitconfig")).is_ok());
    }

    #[test]
    fn git_config_runner_keeps_only_the_active_global_file_override() {
        assert!(!should_remove_git_environment(std::ffi::OsStr::new(
            "GIT_CONFIG_GLOBAL"
        )));
        for removed in [
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
            "GIT_CONFIG_PARAMETERS",
            "GIT_DIR",
            "GIT_TRACE",
        ] {
            assert!(should_remove_git_environment(std::ffi::OsStr::new(removed)));
        }
        assert!(!should_remove_git_environment(std::ffi::OsStr::new("PATH")));
    }
}
