use crate::{
    Capability, DeploymentEvent, DeploymentPlan, DeploymentReport, Detection, ProviderCapability,
    engine::{self, DeveloperTool, History, Tools},
    process::{Invocation, Runner, TASK_TIMEOUT},
};
use anyhow::{Context, Result, ensure};
use std::{
    fs::{self, File},
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::Sender,
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};
use winreg::{
    RegKey,
    enums::{HKEY_LOCAL_MACHINE, KEY_READ, KEY_WOW64_64KEY},
};

#[link(name = "shell32")]
unsafe extern "system" {
    fn IsUserAnAdmin() -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetVolumePathNameW(file: *const u16, volume: *mut u16, size: u32) -> i32;
    fn GetVolumeNameForVolumeMountPointW(mount: *const u16, name: *mut u16, size: u32) -> i32;
}
pub(crate) use studio_platform::local_app_data;
use studio_platform::{program_files, roaming_app_data, user_profile};
use studio_platform::{system_tool, windows_directory};
fn system_volume() -> Result<String> {
    let path: Vec<u16> = windows_directory()?
        .as_os_str()
        .encode_wide()
        .chain(Some(0))
        .collect();
    let mut mount = [0u16; 32768];
    // SAFETY: both API outputs are bounded, writable UTF-16 buffers.
    ensure!(
        unsafe { GetVolumePathNameW(path.as_ptr(), mount.as_mut_ptr(), mount.len() as u32) } != 0,
        "Resolve Windows system mount point: {}",
        std::io::Error::last_os_error()
    );
    ensure!(
        mount.contains(&0),
        "Windows volume mount point is not terminated"
    );
    let mut name = [0u16; 50];
    ensure!(
        unsafe {
            GetVolumeNameForVolumeMountPointW(mount.as_ptr(), name.as_mut_ptr(), name.len() as u32)
        } != 0,
        "Resolve Windows system volume GUID: {}",
        std::io::Error::last_os_error()
    );
    let len = name
        .iter()
        .position(|&unit| unit == 0)
        .context("Windows volume GUID is not terminated")?;
    let volume =
        String::from_utf16(&name[..len]).context("Windows volume GUID is not valid UTF-16")?;
    ensure!(
        crate::storage::valid_volume_guid(&volume),
        "Windows returned an invalid volume GUID path"
    );
    Ok(volume)
}
pub(super) fn storage_status(cancel: Arc<AtomicBool>) -> Result<crate::StorageStatus> {
    let detected = studio_platform::host();
    ensure!(
        detected.can_apply && detected.target.is_some(),
        "Storage policy inspection requires a supported Windows LTSC host: {}",
        detected.explanation
    );
    ensure!(
        unsafe { IsUserAnAdmin() } != 0,
        "Reading fsutil policy requires an already elevated administrator process. No elevation was attempted."
    );
    let command = Invocation {
        program: system_tool("fsutil.exe")?,
        args: vec![
            "behavior".into(),
            "query".into(),
            "DisableDeleteNotify".into(),
        ],
        vscode_node: false,
        npm_node: false,
    };
    let mut runner = DeadlineRunner {
        deadline: Instant::now() + Duration::from_secs(45),
    };
    crate::storage::inspect_with_runner(&command, &mut runner, &cancel)
}
pub(crate) fn winget_path() -> Result<PathBuf> {
    Ok(studio_platform::WinGetAlias::required()?.path().to_owned())
}

pub(super) fn winget_capability() -> Capability {
    match winget_path() {
        Ok(path) => Capability {
            available: true,
            detail: format!(
                "Microsoft App Installer execution alias: {}. A working source and any required agreements are checked at execution; no package-manager bootstrap is performed.",
                path.display()
            ),
        },
        Err(error) => Capability {
            available: false,
            detail: format!(
                "WinGet prerequisite unavailable: {error:#}. Install/register Microsoft's App Installer and enable its WinGet execution alias. Official guidance: https://learn.microsoft.com/windows/package-manager/winget/ . Topgrade never downloads a bootstrap script."
            ),
        },
    }
}
fn installed_file(path: &Path) -> Result<bool> {
    ensure!(
        path.is_absolute(),
        "Installed provider path must be absolute"
    );
    match fs::symlink_metadata(path) {
        Ok(metadata) => {
            ensure!(
                !studio_core::input::is_link(&metadata) && metadata.is_file(),
                "Installed provider must be a regular executable, not a reparse point: {}",
                path.display()
            );
            Ok(true)
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(error) => {
            Err(error).with_context(|| format!("Inspect installed provider {}", path.display()))
        }
    }
}
use studio_core::input::regular_directory_if_present;

fn winget_uv(root: &Path) -> Result<Option<PathBuf>> {
    let link = root.join("Links/uv.exe");
    match fs::symlink_metadata(&link) {
        Ok(_) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error).context("Inspect WinGet uv link"),
    }
    let target = link
        .canonicalize()
        .context("Resolve installed WinGet uv link")?;
    let packages = root
        .join("Packages")
        .canonicalize()
        .context("Resolve installed WinGet package directory")?;
    let relative = target
        .strip_prefix(&packages)
        .context("WinGet uv target is outside its package directory")?;
    let package = relative
        .components()
        .next()
        .context("WinGet uv package component missing")?
        .as_os_str()
        .to_string_lossy();
    ensure!(
        package.starts_with("astral-sh.uv_")
            && target.file_name().is_some_and(|name| name == "uv.exe"),
        "WinGet uv link does not identify the expected package"
    );
    ensure!(installed_file(&target)?, "WinGet uv executable is missing");
    Ok(Some(target))
}
pub(crate) fn pip_layout() -> Result<crate::pip::Layout> {
    use winreg::enums::HKEY_CURRENT_USER;
    crate::pip::check_environment()?;
    let user_python = local_app_data()?.join("Programs/Python");
    let system_python = program_files()?;
    let user_base = roaming_app_data()?.join("Python");
    for minor in (11..=14).rev() {
        let tag = format!(r"SOFTWARE\Python\PythonCore\3.{minor}");
        for (hive, expected) in [
            (
                HKEY_CURRENT_USER,
                user_python.join(format!("Python3{minor}")),
            ),
            (
                HKEY_LOCAL_MACHINE,
                system_python.join(format!("Python3{minor}")),
            ),
        ] {
            let key = match RegKey::predef(hive)
                .open_subkey_with_flags(&tag, KEY_READ | KEY_WOW64_64KEY)
            {
                Ok(key) => key,
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
                Err(error) => return Err(error).context("Read registered CPython installation"),
            };
            // HKCU shadows the same HKLM tag even when its registration is unusable.
            let version: String = key
                .get_value("SysVersion")
                .context("Read CPython SysVersion")?;
            let architecture: String = key
                .get_value("SysArchitecture")
                .context("Read CPython SysArchitecture")?;
            ensure!(
                version == format!("3.{minor}") && architecture == "64bit",
                "Registered PythonCore candidate is not supported stable 64-bit CPython"
            );
            let install = key
                .open_subkey_with_flags("InstallPath", KEY_READ | KEY_WOW64_64KEY)
                .context("Read CPython InstallPath")?;
            let root = PathBuf::from(
                install
                    .get_value::<String, _>("")
                    .context("Read CPython install root")?,
            );
            ensure!(
                root.is_absolute()
                    && root
                        .to_string_lossy()
                        .trim_end_matches(['\\', '/'])
                        .eq_ignore_ascii_case(&expected.to_string_lossy()),
                "CPython registration points outside its supported standard install location"
            );
            match install.get_value::<String, _>("ExecutableArguments") {
                Ok(value) => ensure!(
                    value.is_empty(),
                    "Custom Python executable arguments are not supported"
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("Read CPython executable arguments"),
            }
            let layout = crate::pip::Layout::new(expected, minor, user_base.clone())?;
            match install.get_value::<String, _>("ExecutablePath") {
                Ok(value) => ensure!(
                    value.eq_ignore_ascii_case(&layout.program.to_string_lossy()),
                    "Registered Python executable differs from its standard root"
                ),
                Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).context("Read registered CPython executable"),
            }
            for path in [
                &layout.root,
                &layout.root.join("Lib"),
                &layout.root.join("Lib/site-packages"),
                &layout.root.join("Lib/site-packages/pip"),
                &layout.user_base,
                &layout.user_base.join(format!("Python3{minor}")),
                &layout.user_site,
                &layout.scripts,
            ] {
                regular_directory_if_present(path)?;
            }
            ensure!(
                installed_file(&layout.program)?
                    && installed_file(&layout.root.join("Lib/site-packages/pip/__init__.py"))?,
                "Selected standard CPython/pip is missing; install or repair it manually. No bootstrap was attempted"
            );
            for name in [
                "pyvenv.cfg".into(),
                "python._pth".into(),
                format!("python3{minor}._pth"),
            ] {
                ensure!(
                    !layout.root.join(name).try_exists()?,
                    "Embedded, free-threaded and virtual-environment Python layouts are not supported"
                );
            }
            return Ok(layout);
        }
    }
    Err(crate::backup::MissingProvider).context(
        "Pip requires registered standard 64-bit CPython 3.11–3.14 with bundled pip. WindowsApps, portable and custom/version-manager installations are not searched; no Python/pip bootstrap was attempted"
    )
}
/// Missing known folders are independent. A missing system directory must
/// not hide a user's supported Git installation.
pub(crate) fn git_candidates() -> Vec<PathBuf> {
    [
        program_files().map(|dir| dir.join("Git/cmd/git.exe")),
        local_app_data().map(|dir| dir.join("Programs/Git/cmd/git.exe")),
        user_profile().map(|dir| dir.join("scoop/apps/git/current/cmd/git.exe")),
    ]
    .into_iter()
    .flatten()
    .collect()
}

pub(crate) fn developer_tool(kind: &str) -> Result<DeveloperTool> {
    let profile = user_profile()?;
    let missing = || match kind {
        "cargo" => {
            "Install Rustup/Cargo in the standard user-profile .cargo/bin location and configure a working Rust toolchain (https://rustup.rs). Cargo crates are compiled with --locked; native build tools may also be required."
        }
        "npm" => {
            "Install official Node.js LTS with bundled npm in the standard system Program Files/nodejs location (https://nodejs.org/en/download). Custom, portable and version-manager locations are not searched. npm uses the fixed user Roaming AppData/npm prefix, public npm registry, and disables package lifecycle scripts; installed identity is not a tool launch test."
        }
        "uv" => {
            "Install uv in the standard user-profile .local/bin or .cargo/bin, or through the explicit astral-sh.uv WinGet task (https://docs.astral.sh/uv/getting-started/installation/). Python must already be available; automatic Python downloads are disabled."
        }
        "scoop" => {
            "Install Scoop in the standard user-profile scoop directory or set an absolute SCOOP root. Only the installed local Scoop scripts are used; custom buckets and global installs are excluded."
        }
        _ => {
            "Install the official stable Visual Studio Code user/system package (https://code.visualstudio.com/docs/setup/windows). A standard installation with Code.exe and resources/app/out/cli.js is required; custom, portable and Insiders installs are not searched."
        }
    };
    match kind {
        "cargo" => {
            let root = profile.join(".cargo");
            let program = root.join("bin/cargo.exe");
            if !installed_file(&program)? {
                return Err(crate::backup::MissingProvider).context(missing());
            }
            Ok(DeveloperTool {
                program,
                cargo_root: Some(root),
                vscode_cli: None,
                npm_cli: None,
                npm_prefix: None,
                scoop_script: None,
            })
        }
        "uv" => {
            for path in [
                profile.join(".local/bin/uv.exe"),
                profile.join(".cargo/bin/uv.exe"),
            ] {
                if installed_file(&path)? {
                    return Ok(DeveloperTool {
                        program: path,
                        cargo_root: None,
                        vscode_cli: None,
                        npm_cli: None,
                        npm_prefix: None,
                        scoop_script: None,
                    });
                }
            }
            let mut roots = vec![local_app_data()?.join("Microsoft/WinGet")];
            if let Ok(files) = program_files() {
                roots.push(files.join("WinGet"));
            }
            for root in roots {
                if let Some(program) = winget_uv(&root)? {
                    return Ok(DeveloperTool {
                        program,
                        cargo_root: None,
                        vscode_cli: None,
                        npm_cli: None,
                        npm_prefix: None,
                        scoop_script: None,
                    });
                }
            }
            Err(crate::backup::MissingProvider).context(missing())
        }
        "npm" => {
            let root = program_files()?.join("nodejs");
            for directory in [
                &root,
                &root.join("node_modules"),
                &root.join("node_modules/npm"),
                &root.join("node_modules/npm/bin"),
            ] {
                regular_directory_if_present(directory)?;
            }
            let program = root.join("node.exe");
            let cli = root.join("node_modules/npm/bin/npm-cli.js");
            if !installed_file(&program)? || !installed_file(&cli)? {
                return Err(crate::backup::MissingProvider).context(missing());
            }
            let prefix = roaming_app_data()?.join("npm");
            regular_directory_if_present(&prefix)?;
            regular_directory_if_present(&prefix.join("node_modules"))?;
            Ok(DeveloperTool {
                program,
                cargo_root: None,
                vscode_cli: None,
                npm_cli: Some(cli),
                npm_prefix: Some(prefix),
                scoop_script: None,
            })
        }
        "scoop" => {
            let root = studio_core::input::scoop_root(
                std::env::var_os("SCOOP"),
                Some(profile.as_os_str().to_owned()),
            )?;
            let Some(script) = crate::scoop_tools::installed_script(&root)? else {
                return Err(crate::backup::MissingProvider).context(missing());
            };
            Ok(DeveloperTool {
                program: system_tool("WindowsPowerShell/v1.0/powershell.exe")?,
                cargo_root: None,
                vscode_cli: None,
                npm_cli: None,
                npm_prefix: None,
                scoop_script: Some(script),
            })
        }
        "vscode" => {
            let mut roots = vec![local_app_data()?.join("Programs/Microsoft VS Code")];
            if let Ok(files) = program_files() {
                roots.push(files.join("Microsoft VS Code"));
            }
            for root in roots {
                let program = root.join("Code.exe");
                let cli = root.join("resources/app/out/cli.js");
                if installed_file(&program)? && installed_file(&cli)? {
                    return Ok(DeveloperTool {
                        program,
                        cargo_root: None,
                        vscode_cli: Some(cli),
                        npm_cli: None,
                        npm_prefix: None,
                        scoop_script: None,
                    });
                }
            }
            Err(crate::backup::MissingProvider).context(missing())
        }
        _ => anyhow::bail!("Unknown developer provider {kind}"),
    }
}
pub(super) fn provider_capabilities() -> Vec<ProviderCapability> {
    let winget = winget_capability();
    let mut capabilities = vec![ProviderCapability {
        provider: "winget".into(),
        available: winget.available,
        detail: winget.detail,
    }];
    for provider in ["cargo", "uv", "vscode", "npm", "scoop"] {
        let (available, detail) = match developer_tool(provider) {
            Ok(tool) if provider == "npm" => match tool.npm_prefix {
                Some(prefix) => (
                    true,
                    format!(
                        "Installed Node/npm files: {}. Fixed user global prefix: {}. Public registry; npm lifecycle scripts disabled. Availability checks files only; installed identity does not verify a command can run.",
                        tool.program.display(),
                        prefix.display()
                    ),
                ),
                None => (false, "Missing fixed user npm prefix".into()),
            },
            Ok(tool) => (
                true,
                format!(
                    "Installed provider: {}. Availability is rechecked for each task after any explicitly selected prerequisites; no provider is bootstrapped automatically.",
                    tool.program.display()
                ),
            ),
            Err(error) => (false, format!("{error:#}")),
        };
        capabilities.push(ProviderCapability {
            provider: provider.into(),
            available,
            detail,
        });
    }
    let (available, detail) = match pip_layout() {
        Ok(layout) => (true, layout.detail()),
        Err(error) => (false, format!("{error:#}")),
    };
    capabilities.push(ProviderCapability {
        provider: "pip".into(),
        available,
        detail,
    });
    capabilities
}
fn tools(plan: &DeploymentPlan) -> Result<Tools> {
    let winget = plan
        .tasks
        .iter()
        .any(|task| task.kind == "package")
        .then(|| winget_path().with_context(|| winget_capability().detail))
        .transpose()?;
    let dism = plan
        .tasks
        .iter()
        .any(|task| {
            task.kind == "feature"
                || matches!(
                    task.id.as_str(),
                    "maintenance-check-health"
                        | "maintenance-scan-health"
                        | "maintenance-restore-health"
                )
        })
        .then(|| system_tool("dism.exe"))
        .transpose()?;
    let sfc = plan
        .tasks
        .iter()
        .any(|task| task.id == "maintenance-sfc-verify")
        .then(|| system_tool("sfc.exe"))
        .transpose()?;
    let defrag = plan
        .tasks
        .iter()
        .any(|task| crate::storage::is_task(&task.id))
        .then(|| system_tool("defrag.exe"))
        .transpose()?;
    let system_volume = plan
        .tasks
        .iter()
        .any(|task| crate::storage::is_task(&task.id) && task.id.ends_with("-system"))
        .then(system_volume)
        .transpose()?;
    Ok(Tools {
        winget,
        dism,
        sfc,
        defrag,
        system_volume,
        developer: developer_tool,
        pip: pip_layout,
    })
}
fn host(target: studio_core::Target) -> Result<()> {
    let host = studio_platform::host();
    ensure!(
        host.can_apply && host.target == Some(target),
        "Deployment requires the actual supported Windows LTSC target: {}",
        host.explanation
    );
    Ok(())
}
pub(super) fn inspect(plan: DeploymentPlan, cancel: Arc<AtomicBool>) -> Result<Vec<Detection>> {
    host(plan.target)?;
    let tools = tools(&plan)?;
    if plan.tasks.iter().any(|t| t.requires_admin) {
        ensure!(
            unsafe { IsUserAnAdmin() } != 0,
            "Inspecting selected features or system maintenance tasks requires an already elevated administrator process. No elevation was attempted."
        );
    }
    let mut runner = DeadlineRunner {
        deadline: Instant::now() + TASK_TIMEOUT,
    };
    let mut detections = Vec::new();
    for task in &plan.tasks {
        ensure!(!cancel.load(Ordering::Acquire), "Inspection cancelled");
        detections.push(engine::detect(task, &tools, &mut runner, &cancel)?);
    }
    Ok(detections)
}
struct DeadlineRunner {
    deadline: Instant,
}
impl Runner for DeadlineRunner {
    fn run(
        &mut self,
        command: &Invocation,
        cancel: &Arc<AtomicBool>,
    ) -> Result<crate::process::Output> {
        let remaining = self.deadline.saturating_duration_since(Instant::now());
        ensure!(
            remaining > Duration::ZERO,
            "The 90-minute deployment session limit was reached"
        );
        let timeout = if command
            .program
            .file_name()
            .is_some_and(|name| name.eq_ignore_ascii_case("defrag.exe"))
        {
            remaining.min(Duration::from_secs(45 * 60))
        } else {
            remaining
        };
        crate::process::run_bounded(command, cancel, timeout)
    }
}
struct FileHistory {
    file: File,
}
impl History for FileHistory {
    fn append(&mut self, value: &serde_json::Value) -> Result<()> {
        let bytes = studio_core::json::line(value)?;
        studio_core::json::append_line(&mut self.file,&bytes,crate::history::MAX_FILE_BYTES)
            .context("Deployment history write failed or exceeded 32 MiB; execution stopped before another command")?;
        Ok(())
    }
}
static SEQUENCE: AtomicU64 = AtomicU64::new(0);
fn directory(path: &Path) -> Result<()> {
    fs::create_dir_all(path)?;
    ensure!(
        fs::symlink_metadata(path)?.is_dir(),
        "Deployment data directory must be a real directory"
    );
    Ok(())
}
pub(super) fn execute(
    plan: DeploymentPlan,
    cancel: Arc<AtomicBool>,
    events: Option<Sender<DeploymentEvent>>,
) -> Result<DeploymentReport> {
    host(plan.target)?;
    if plan.tasks.iter().any(|t| t.requires_admin) {
        ensure!(
            unsafe { IsUserAnAdmin() } != 0,
            "Selected features/maintenance require an already elevated administrator process. No elevation was attempted; no task ran."
        );
    }
    // Match CLI and GUI package operations. Always take the maintenance
    // lock before the Windows registry/deployment lock.
    ensure!(
        !cancel.load(std::sync::atomic::Ordering::Acquire),
        "Deployment cancelled before acquiring the maintenance lock"
    );
    let _maintenance = crate::maintenance::acquire_mutation_lock()?;
    let tools = tools(&plan)?;
    let data = studio_platform::data_directory()?;
    directory(&data)?;
    let _lock = studio_core::locking::lock_empty(&data.join("mutation.lock"))
        .context("Cannot acquire the registry, deployment and restore lock")?;
    let history_dir = data.join("deployment-history");
    directory(&history_dir)?;
    let mut count = 0;
    for entry in fs::read_dir(&history_dir)? {
        let entry = entry?;
        if entry.path().extension().is_some_and(|s| s == "jsonl") {
            count += 1;
        }
        ensure!(
            count < 256,
            "Deployment history limit reached; archive reviewed history before running more tasks"
        );
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let history = history_dir.join(format!(
        "{now}-{}-{}.jsonl",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let file = studio_core::output::create_log(&history)
        .context("Create deployment history before running any command")?;
    crate::network::record_current(&history.with_extension("network.json"))?;
    let mut history_store = FileHistory { file };
    let mut runner = DeadlineRunner {
        deadline: Instant::now() + TASK_TIMEOUT,
    };
    let outcome=engine::run_plan(&plan,&tools,&mut runner,&mut history_store,&cancel,events.as_ref()).with_context(||format!("Deployment stopped because execution evidence could not be persisted; partial system changes may exist. History: {}",history.display()))?;
    let summary = format!(
        "部署{}：完成 {} / {} 项，失败 {} 项，{}。{} 执行历史：{}。执行历史不提供安装或系统修复回滚；取消后 Windows servicing/安装器子进程可能仍运行。",
        if outcome.cancelled {
            "已取消"
        } else if outcome.failed > 0 {
            "已停止"
        } else {
            "完成"
        },
        outcome.completed,
        plan.tasks.len(),
        outcome.failed,
        if outcome.restart_required {
            "需要重启"
        } else {
            "未收到明确重启要求"
        },
        outcome.detail,
        history.display()
    );
    Ok(DeploymentReport {
        summary,
        history,
        completed: outcome.completed,
        failed: outcome.failed,
        cancelled: outcome.cancelled,
        restart_required: outcome.restart_required,
    })
}
