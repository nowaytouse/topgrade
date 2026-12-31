use crate::config::*;
use crate::platform::{
    RegistryHive, get_registry_dword, prepend_user_path, set_registry_dword, set_user_environment,
};
use crate::rollback::{RollbackAction, RollbackJournal};
use crate::utils::{
    CancellationToken, CommandResult, CommandState, LogLevel, LogMessage, run_native_cmd,
    run_native_cmd_timeout, update_managed_block, upsert_ini_values,
};
use std::cell::{Cell, RefCell};
use std::path::{Path, PathBuf};
use std::sync::mpsc::SyncSender as Sender;
use std::time::{Duration, Instant};
use studio_core::winget::{self, Source};
use studio_deployment::backup::scoop::{Inventory as ScoopInventory, parse_export};

// There is no reliable "did nothing" signal on a failed install.
// Probe once before it and require a positive inspection afterwards.
fn ensure_winget_package(
    id: &str,
    source: Source,
    mut run: impl FnMut(&[&str], u64) -> CommandResult,
) -> anyhow::Result<bool> {
    use anyhow::{Context, ensure};
    fn exit(result: &CommandResult) -> anyhow::Result<u32> {
        ensure!(
            result.state == CommandState::Exited,
            "WinGet did not complete ({:?})",
            result.state
        );
        Ok(result.exit_code.context("Missing WinGet exit code")? as u32)
    }
    let inspect =
        |result: CommandResult| winget::listed(source, id, exit(&result)?, &result.output, "");
    let query = source.exact(id, false);
    if inspect(run(&query, 90))?.is_some() {
        return Ok(false);
    }
    let code = exit(&run(&source.exact(id, true), 1_200))?;
    ensure!(
        code == 0 || winget::already_installed(code),
        "WinGet install failed (0x{code:08x})"
    );
    ensure!(
        inspect(run(&query, 90))?.is_some(),
        "WinGet could not confirm the installed package"
    );
    Ok(true)
}

// A successful write consumes the old inventory. A failed write may
// have partially installed a package. Stop this provider without replay.
fn install_missing(
    packages: &[String],
    mut inventory: impl FnMut() -> anyhow::Result<String>,
    listed: impl Fn(&str, &str) -> anyhow::Result<bool>,
    mut install: impl FnMut(&str) -> anyhow::Result<()>,
    mut confirmed: impl FnMut(usize, &str, bool) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    if packages.is_empty() {
        return Ok(());
    }
    let mut current = inventory()?;
    let mut last_write = None;
    for (index, name) in packages.iter().enumerate() {
        let missing = !listed(name, &current)?;
        if missing {
            install(name)?;
            current = inventory()?;
            anyhow::ensure!(
                listed(name, &current)?,
                "Installed package {name} was not found after the command"
            );
            last_write = Some(index);
        }
        confirmed(index, name, missing)?;
    }
    if let Some(last) = last_write {
        for prior in &packages[..last] {
            anyhow::ensure!(
                listed(prior, &current)?,
                "Earlier package {prior} disappeared during installation"
            );
        }
    }
    Ok(())
}

const BUCKETS: [&str; 3] = ["main", "extras", "versions"];

fn ensure_buckets(
    mut read: impl FnMut() -> anyhow::Result<ScoopInventory>,
    mut add: impl FnMut(&str) -> anyhow::Result<()>,
) -> anyhow::Result<()> {
    use anyhow::ensure;
    let mut state = read()?;
    for name in BUCKETS {
        state.official_bucket(name)?;
    }
    for name in BUCKETS {
        if !state.official_bucket(name)? {
            add(name)?;
            state = read()?;
            ensure!(
                state.official_bucket(name)?,
                "Scoop did not register the official {name} bucket"
            );
        }
    }
    for name in BUCKETS {
        ensure!(
            state.official_bucket(name)?,
            "Scoop bucket {name} changed while adding another bucket"
        );
    }
    Ok(())
}

// A bare profile ID is only installable from a unique local official
// manifest. Never rely on Scoop's search order for custom buckets.
fn scoop_selection(state: &ScoopInventory, root: &Path, app: &str) -> anyhow::Result<String> {
    use anyhow::{Context, ensure};
    use studio_core::input::{absolute_directory_path, open_regular, regular_directory_if_present};
    ensure!(!app.contains('/'), "Expected a bare Scoop app");
    if let Some(existing) = state.selected(app, None)? {
        return Ok(existing.name.clone());
    }
    absolute_directory_path(root)?;
    regular_directory_if_present(root)?;
    let mut selected = None;
    for name in BUCKETS {
        if !state.official_bucket(name)? {
            continue;
        }
        let mut dir = root.to_owned();
        for component in ["buckets", name, "bucket"] {
            dir.push(component);
            regular_directory_if_present(&dir)?;
        }
        match open_regular(&dir.join(format!("{app}.json"))) {
            Ok(_) => {
                ensure!(
                    selected.replace(format!("{name}/{app}")).is_none(),
                    "Multiple official Scoop manifests match {app}"
                );
            }
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
        }
    }
    selected.with_context(|| format!("No unique standard official Scoop manifest for {app}"))
}

fn scoop_installed(root: &Path) -> anyhow::Result<bool> {
    use studio_core::input::regular_directory_if_present;
    if studio_deployment::scoop_tools::installed_script(root)?.is_some() {
        return Ok(true);
    }
    regular_directory_if_present(&root.join("shims"))?;
    for path in [
        "apps/scoop/current",
        "shims/scoop.cmd",
        "shims/scoop.ps1",
        "shims/scoop.exe",
    ] {
        match root.join(path).symlink_metadata() {
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(err.into()),
            Ok(_) => anyhow::bail!("An incomplete Scoop installation requires review"),
        }
    }
    Ok(false)
}

// Extension deployment can add a selected model. Unlike maintenance the
// complete set of installed models is not expected to remain unchanged.
fn model_installed(request: &str, result: &CommandResult) -> bool {
    fn normalized(name: &str) -> (&str, &str) {
        let name = name.strip_prefix("library/").unwrap_or(name);
        name.split_once(':').unwrap_or((name, "latest"))
    }
    result.succeeded()
        && studio_core::ollama::parse_list(&result.output).is_ok_and(|names| {
            names
                .iter()
                .any(|name| normalized(name) == normalized(request))
        })
}

const MANAGED_START: &str = "# >>> LTSC Tools managed >>>";
const MANAGED_END: &str = "# <<< LTSC Tools managed <<<";

#[derive(Debug, Clone)]
pub enum SetupEvent {
    Log(LogMessage),
    Progress(f32),
    Finished(SetupSummary),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SetupOutcome {
    Succeeded,
    CompletedWithErrors,
    Cancelled,
    Crashed,
}

impl SetupOutcome {
    pub fn label(self) -> &'static str {
        match self {
            Self::Succeeded => "已完成",
            Self::CompletedWithErrors => "完成，但有失败项",
            Self::Cancelled => "已取消",
            Self::Crashed => "异常终止",
        }
    }
}

#[derive(Debug, Clone)]
pub struct SetupSummary {
    pub outcome: SetupOutcome,
    pub errors: usize,
    pub warnings: usize,
    pub elapsed: Duration,
}

impl SetupSummary {
    pub fn crashed(elapsed: Duration) -> Self {
        Self {
            outcome: SetupOutcome::Crashed,
            errors: 1,
            warnings: 0,
            elapsed,
        }
    }
}

pub fn run_setup_worker(
    tx: Sender<SetupEvent>,
    config: SetupConfig,
    cancellation: CancellationToken,
) {
    let started = Instant::now();
    let config = match config.resolved() {
        Ok(config) => config,
        Err(error) => {
            let _ = tx.send(SetupEvent::Log(LogMessage::new(
                LogLevel::Error,
                format!("部署计划无法生成：{error}"),
            )));
            let _ = tx.send(SetupEvent::Finished(SetupSummary {
                outcome: SetupOutcome::CompletedWithErrors,
                errors: 1,
                warnings: 0,
                elapsed: started.elapsed(),
            }));
            return;
        }
    };
    let engine_tx = tx.clone();
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        SetupEngine::new(engine_tx, config, cancellation).run()
    }));
    let summary = match result {
        Ok(summary) => summary,
        Err(payload) => {
            let message = panic_payload_message(payload);
            let _ = tx.send(SetupEvent::Log(LogMessage::new(
                LogLevel::Error,
                format!("部署线程异常终止：{message}"),
            )));
            SetupSummary::crashed(started.elapsed())
        }
    };
    let _ = tx.send(SetupEvent::Finished(summary));
}

#[derive(Debug, Clone, Copy, Default)]
struct ManagerAvailability {
    winget: bool,
    scoop: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScoopGitAction {
    UseExisting,
    InstallWithWinget,
    WingetRequired,
}

fn package_manager_needs(config: &SetupConfig) -> (bool, bool) {
    let packages = &config.profile.packages;
    (
        (config.include_curated_extras
            && (!packages.winget_core.is_empty() || !packages.store_apps.is_empty()))
            || (config.include_dev_tools && !packages.winget_dev.is_empty()),
        config.include_dev_tools && !packages.scoop_tools.is_empty(),
    )
}

fn git_unset_succeeded(result: &CommandResult) -> bool {
    result.state == CommandState::Exited && matches!(result.exit_code, Some(0 | 5))
}

fn scoop_git_action(git_available: bool, winget_available: bool) -> ScoopGitAction {
    if git_available {
        ScoopGitAction::UseExisting
    } else if winget_available {
        ScoopGitAction::InstallWithWinget
    } else {
        ScoopGitAction::WingetRequired
    }
}

pub struct SetupEngine {
    tx: Sender<SetupEvent>,
    config: SetupConfig,
    cancellation: CancellationToken,
    errors: Cell<usize>,
    warnings: Cell<usize>,
    cancellation_reported: Cell<bool>,
    rollback: RefCell<Option<RollbackJournal>>,
}

impl SetupEngine {
    pub fn new(
        tx: Sender<SetupEvent>,
        config: SetupConfig,
        cancellation: CancellationToken,
    ) -> Self {
        Self {
            tx,
            config,
            cancellation,
            errors: Cell::new(0),
            warnings: Cell::new(0),
            cancellation_reported: Cell::new(false),
            rollback: RefCell::new(None),
        }
    }

    pub fn run(&self) -> SetupSummary {
        let started = Instant::now();
        self.emit(
            LogLevel::Start,
            format!(
                "开始“{}”；配置版本 {}",
                self.config.target_mode.label(),
                self.config.profile.profile_version
            ),
        );

        if matches!(
            self.config.target_mode,
            ExecutionTarget::RollbackLatest | ExecutionTarget::AgentSkillsOnly
        ) {
            self.log(
                LogLevel::Error,
                "旧 Agent 资源和未认证回滚命令不可执行；请审阅保留的源历史。",
            );
        } else {
            match self.config.profile.validate() {
                Ok(()) => {
                    if !self.stopped() {
                        self.begin_rollback_journal();
                        match self.config.target_mode {
                            ExecutionTarget::FullSetup => self.run_all_steps(),
                            ExecutionTarget::NetworkOnly => self.step_network(),
                            ExecutionTarget::StorageOnly => self.step_storage(),
                            ExecutionTarget::WindowsFeaturesOnly => self.step_windows_features(),
                            ExecutionTarget::AgentSkillsOnly => self.step_agent_skills(),
                            ExecutionTarget::DevToolsOnly => self.run_dev_tools_only(),
                            ExecutionTarget::VSCodeExtensionsOnly => {
                                if self.config.include_npmrc_config {
                                    self.step_environment_mirrors();
                                }
                                if !self.stopped() {
                                    self.step_vscode_and_tools_config(0.1, 0.95);
                                }
                            }
                            ExecutionTarget::SystemTweaksOnly => self.step_deep_win_tweaks(),
                            ExecutionTarget::RollbackLatest => unreachable!(),
                        }
                    }
                }
                Err(error) => self.log(LogLevel::Error, format!("配置校验失败：{error}")),
            }
        }

        self.finish_rollback_journal();

        let cancelled = self.cancellation.is_cancelled();
        if !cancelled {
            self.progress(1.0);
        }
        let outcome = if cancelled {
            SetupOutcome::Cancelled
        } else if self.errors.get() == 0 {
            SetupOutcome::Succeeded
        } else {
            SetupOutcome::CompletedWithErrors
        };
        let summary = SetupSummary {
            outcome,
            errors: self.errors.get(),
            warnings: self.warnings.get(),
            elapsed: started.elapsed(),
        };

        match outcome {
            SetupOutcome::Succeeded => self.emit(
                LogLevel::End,
                "任务完成；需要重启的系统设置会在下次启动后生效。",
            ),
            SetupOutcome::CompletedWithErrors => self.emit(
                LogLevel::Error,
                format!(
                    "任务已结束：{} 项失败，{} 项警告。失败不会再让 GUI 卡在运行状态。",
                    summary.errors, summary.warnings
                ),
            ),
            SetupOutcome::Cancelled => {
                self.emit(LogLevel::Warn, "任务已取消，当前子进程树已终止。")
            }
            SetupOutcome::Crashed => {}
        }
        summary
    }

    fn begin_rollback_journal(&self) {
        if !self.config.profile.system_tweaks.create_rollback_journal
            || !matches!(
                self.config.target_mode,
                ExecutionTarget::FullSetup
                    | ExecutionTarget::NetworkOnly
                    | ExecutionTarget::StorageOnly
                    | ExecutionTarget::SystemTweaksOnly
            )
        {
            return;
        }
        match RollbackJournal::create(&self.config.profile.profile_version) {
            Ok(journal) => {
                self.emit(
                    LogLevel::Ok,
                    format!("回滚账本：{}", journal.path().display()),
                );
                *self.rollback.borrow_mut() = Some(journal);
            }
            Err(error) => {
                self.log(
                    LogLevel::Error,
                    format!("无法创建回滚账本，已停止系统调优：{error}"),
                );
                self.cancellation.cancel();
            }
        }
    }

    fn finish_rollback_journal(&self) {
        let mut rollback = self.rollback.borrow_mut();
        let Some(journal) = rollback.as_mut() else {
            return;
        };
        match journal.finish() {
            Ok(()) => self.emit(
                LogLevel::Ok,
                format!("回滚账本已封存：{}", journal.path().display()),
            ),
            Err(error) => self.log(LogLevel::Error, format!("回滚账本封存失败：{error}")),
        }
    }

    fn record_rollback(&self, action: RollbackAction) -> bool {
        let mut rollback = self.rollback.borrow_mut();
        let Some(journal) = rollback.as_mut() else {
            return true;
        };
        match journal.record(action) {
            Ok(_) => true,
            Err(error) => {
                self.log(
                    LogLevel::Error,
                    format!("回滚账本写入失败，已停止后续系统变更：{error}"),
                );
                self.cancellation.cancel();
                false
            }
        }
    }

    fn run_all_steps(&self) {
        let managers = if self.config.include_dev_tools || self.config.include_curated_extras {
            self.step_package_managers()
        } else {
            ManagerAvailability::default()
        };
        if self.stopped() {
            return;
        }
        if self.config.include_docker_wsl {
            self.step_windows_features();
        }
        if self.stopped() {
            return;
        }
        if self.config.include_npmrc_config {
            self.step_environment_mirrors();
        }
        if self.stopped() {
            return;
        }
        if self.config.include_curated_extras {
            self.step_core_apps(managers.winget, 0.1, 0.2);
        }
        if self.stopped() {
            return;
        }
        if self.config.include_dev_tools {
            self.step_dev_suite(managers, 0.2, 0.7);
        }
        if self.stopped() {
            return;
        }
        if self.config.include_curated_extras {
            self.step_uwp_apps(managers.winget, 0.7, 0.76);
        }
        if self.stopped() {
            return;
        }
        if self.config.include_git_shell_configs {
            self.step_git_shell_configs();
        }
        if self.stopped() {
            return;
        }
        if self.config.include_vscode_extensions || self.config.include_npmrc_config {
            self.step_vscode_and_tools_config(0.76, 0.84);
        }
        if self.stopped() {
            return;
        }
        if self.config.include_ollama_models {
            self.step_ollama_models();
        }
        if self.stopped() {
            return;
        }
        if self.config.include_storage_optimization {
            self.step_storage();
        }
        if self.stopped() {
            return;
        }
        if self.config.include_deep_win_tweaks {
            self.step_deep_win_tweaks();
        }
        self.progress(0.99);
    }

    fn run_dev_tools_only(&self) {
        let managers = self.step_package_managers();
        if self.stopped() {
            return;
        }
        if self.config.include_curated_extras {
            self.step_core_apps(managers.winget, 0.1, 0.2);
        }
        if self.stopped() {
            return;
        }
        if self.config.include_dev_tools {
            self.step_dev_suite(managers, 0.2, 0.9);
        }
        if self.stopped() {
            return;
        }
        if self.config.include_curated_extras {
            self.step_uwp_apps(managers.winget, 0.9, 0.99);
        }
    }

    fn emit(&self, level: LogLevel, message: impl Into<String>) {
        let _ = self
            .tx
            .send(SetupEvent::Log(LogMessage::new(level, message)));
    }

    fn log(&self, level: LogLevel, message: impl Into<String>) {
        match level {
            LogLevel::Error => self.errors.set(self.errors.get() + 1),
            LogLevel::Warn => self.warnings.set(self.warnings.get() + 1),
            _ => {}
        }
        self.emit(level, message);
    }

    fn progress(&self, value: f32) {
        let _ = self.tx.send(SetupEvent::Progress(value.clamp(0.0, 1.0)));
    }

    fn stopped(&self) -> bool {
        if !self.cancellation.is_cancelled() {
            return false;
        }
        if !self.cancellation_reported.replace(true) {
            self.log(LogLevel::Warn, "收到取消请求，正在停止当前任务…");
        }
        true
    }

    fn command(&self, program: &str, args: &[&str], timeout_secs: u64) -> CommandResult {
        run_native_cmd_timeout(program, args, timeout_secs, &self.cancellation)
    }

    fn execute(&self, label: &str, program: &str, args: &[&str], timeout_secs: u64) -> bool {
        if self.stopped() {
            return false;
        }
        self.log(
            LogLevel::Info,
            format!("[CMD] {label} · {} {}", program, args.join(" ")),
        );
        let result = self.command(program, args, timeout_secs);
        if result.succeeded() {
            self.log(LogLevel::Ok, format!("{label}：完成"));
            true
        } else if result.cancelled() {
            self.stopped();
            false
        } else {
            self.log(
                LogLevel::Error,
                format!("{label}：失败（{}）", result.diagnostic()),
            );
            false
        }
    }

    fn step_network(&self) {
        self.log(
            LogLevel::Start,
            format!("网络设置 · {}", self.config.network_mode),
        );
        if self.config.network_mode != NetworkMode::Basic {
            self.snapshot_netsh_tcp();
            if self.stopped() {
                return;
            }
        }
        if !self.execute("刷新 DNS 缓存", "ipconfig.exe", &["/flushdns"], 45) {
            return;
        }

        if matches!(
            self.config.network_mode,
            NetworkMode::Optimized | NetworkMode::Extreme
        ) && !self.execute(
            "启用 TCP 自动调优",
            "netsh.exe",
            &[
                "interface",
                "tcp",
                "set",
                "global",
                "autotuninglevel=normal",
            ],
            45,
        ) {
            return;
        }

        if self.config.network_mode == NetworkMode::Extreme {
            if !self.execute(
                "启用 RSS/RSC 与 TCP Fast Open",
                "netsh.exe",
                &[
                    "interface",
                    "tcp",
                    "set",
                    "global",
                    "rss=enabled",
                    "rsc=enabled",
                    "fastopen=enabled",
                ],
                45,
            ) {
                return;
            }
            if !self.execute(
                "设置 Internet 模板为 CTCP",
                "netsh.exe",
                &[
                    "interface",
                    "tcp",
                    "set",
                    "supplemental",
                    "template=internet",
                    "congestionprovider=ctcp",
                ],
                45,
            ) {
                return;
            }
            self.execute(
                "启用 ECN",
                "netsh.exe",
                &["interface", "tcp", "set", "global", "ecncapability=enabled"],
                45,
            );
        }
    }

    fn snapshot_netsh_tcp(&self) {
        let path = {
            let rollback = self.rollback.borrow();
            rollback
                .as_ref()
                .map(|journal| journal.path().with_extension("netsh.txt"))
        };
        let Some(path) = path else {
            return;
        };
        let snapshot = self.command("netsh.exe", &["interface", "tcp", "dump"], 45);
        if !snapshot.succeeded() || snapshot.output.trim().is_empty() {
            self.log(
                LogLevel::Error,
                format!("无法备份 TCP 设置：{}", snapshot.diagnostic()),
            );
            self.cancellation.cancel();
            return;
        }
        if let Err(error) = crate::utils::write_preserving(&path, snapshot.output.as_bytes()) {
            self.log(LogLevel::Error, format!("TCP 备份写入失败：{error}"));
            self.cancellation.cancel();
            return;
        }
        self.record_rollback(RollbackAction::Command {
            label: "恢复 TCP 设置".into(),
            program: "netsh.exe".into(),
            args: vec!["exec".into(), path.to_string_lossy().into_owned()],
        });
    }

    fn step_package_managers(&self) -> ManagerAvailability {
        self.log(LogLevel::Start, "包管理器预检与原生引导");
        let (need_winget, need_scoop) = package_manager_needs(&self.config);
        let winget = need_winget && self.ensure_winget();
        let git_selected = self.config.include_dev_tools
            && self
                .config
                .profile
                .packages
                .winget_dev
                .iter()
                .any(|app| app.id.eq_ignore_ascii_case("Git.Git"));
        let scoop = need_scoop && self.ensure_scoop(winget && git_selected);
        ManagerAvailability { winget, scoop }
    }

    #[cfg(not(windows))]
    fn ensure_winget(&self) -> bool {
        false
    }

    #[cfg(windows)]
    fn ensure_winget(&self) -> bool {
        match studio_platform::WinGetAlias::inspect() {
            Ok(None) => {}
            Ok(Some(alias)) => {
                // The launcher obtains its own guard through CreateProcess.
                drop(alias);
                let current = self.command("winget.exe", &["--version"], 30);
                if current.succeeded() && !current.output.trim().is_empty() {
                    self.log(
                        LogLevel::Ok,
                        format!("WinGet 已就绪：{}", current.output.trim()),
                    );
                    return true;
                }
                if !self.stopped() {
                    self.log(
                        LogLevel::Error,
                        format!(
                            "WinGet 版本检查失败，已停止自动安装。{}",
                            current.diagnostic()
                        ),
                    );
                }
                return false;
            }
            Err(error) => {
                self.log(
                    LogLevel::Error,
                    format!("无法验证 WinGet 应用执行别名，已停止自动安装。{error:#}"),
                );
                return false;
            }
        }
        if self.stopped() {
            return false;
        }

        self.log(
            LogLevel::Warn,
            "未发现 WinGet；下载官方安装包和依赖，为当前用户安装。",
        );
        let selected = match self.bootstrap_winget() {
            Ok(selected) => selected,
            Err(error) => {
                if !self.stopped() {
                    self.log(LogLevel::Error, format!("WinGet 原生引导失败：{error:#}"));
                }
                return false;
            }
        };
        if self.stopped() {
            return false;
        }
        let verified = self.command("winget.exe", &["--version"], 45);
        if crate::winget_bootstrap::verified_version(&selected, &verified) {
            self.log(
                LogLevel::Ok,
                format!("WinGet 已安装：{}", verified.output.trim()),
            );
            true
        } else {
            self.log(
                LogLevel::Error,
                format!(
                    "WinGet 部署后未能验证所选版本 {selected}：{}",
                    verified.diagnostic()
                ),
            );
            false
        }
    }

    #[cfg(any(windows, test))]
    fn bootstrap_winget(&self) -> anyhow::Result<String> {
        let mut staging = studio_core::output::Workspace::new("ltsc-winget-")?;
        let root = staging.path();
        let result = (|| -> anyhow::Result<String> {
            let fetched =
                crate::winget_bootstrap::fetch(&staging, &self.cancellation, |version, name| {
                    self.log(
                        LogLevel::Info,
                        format!("正在下载 WinGet {version} · {name}（可取消）"),
                    );
                })?;
            self.log(LogLevel::Info, "正在展开 WinGet 依赖");
            staging.verify()?;
            let packages = crate::winget_bootstrap::packages(
                root,
                &fetched.bundle,
                &fetched.archive,
                &self.cancellation,
            )?;
            self.log(
                LogLevel::Info,
                format!(
                    "通过 Windows 部署接口安装 WinGet 和 {} 个依赖",
                    packages.paths.len()
                ),
            );
            staging.verify()?;
            anyhow::ensure!(!self.stopped(), "WinGet installation cancelled");
            crate::winget_bootstrap::install(&fetched.bundle, &packages.paths, &self.cancellation)?;
            Ok(fetched.tag)
        })();
        let root = root.to_owned();
        if let Err(error) = staging.cleanup() {
            self.log(
                LogLevel::Warn,
                format!("WinGet 临时下载目录未能清理（{}）：{error}", root.display()),
            );
        }
        result
    }

    fn ensure_scoop(&self, may_install_git: bool) -> bool {
        let scoop_root = match crate::platform::scoop_root() {
            Ok(path) => path,
            Err(error) => {
                self.log(LogLevel::Error, format!("Scoop 根目录不可用：{error}"));
                return false;
            }
        };
        if let Err(error) = crate::utils::reject_links(&scoop_root) {
            self.log(LogLevel::Error, format!("Scoop 根目录包含链接：{error}"));
            return false;
        }
        let present = match scoop_installed(&scoop_root) {
            Ok(value) => value,
            Err(error) => {
                self.log(LogLevel::Error, format!("Scoop 安装状态无法核实：{error}"));
                return false;
            }
        };
        if present {
            let current = self.command("scoop.cmd", &["--version"], 30);
            if !current.succeeded() {
                if !self.stopped() {
                    self.log(LogLevel::Error, "已安装 Scoop 的版本检查失败，保留原安装。");
                }
                return false;
            }
            if !self.configure_scoop_buckets() {
                return false;
            }
            self.log(
                LogLevel::Ok,
                format!(
                    "Scoop 已就绪：{}",
                    current.output.lines().next().unwrap_or("unknown")
                ),
            );
            return true;
        }
        if self.stopped() {
            return false;
        }
        self.log(
            LogLevel::Info,
            "Scoop 未安装；Rust 将直接部署官方仓库与 shim，不执行远程安装脚本。",
        );
        let git_probe = self.command("git", &["--version"], 30);
        match &git_probe.state {
            CommandState::Cancelled => {
                self.stopped();
                return false;
            }
            CommandState::TimedOut | CommandState::WaitFailed | CommandState::OutputFailed => {
                self.log(
                    LogLevel::Error,
                    format!("Git 状态检查未正常完成：{}", git_probe.diagnostic()),
                );
                return false;
            }
            CommandState::Exited if !git_probe.succeeded() => {
                self.log(
                    LogLevel::Error,
                    format!("Git 已启动但版本检查失败：{}", git_probe.diagnostic()),
                );
                return false;
            }
            CommandState::Exited | CommandState::SpawnFailed => {}
        }
        let git_available = git_probe.succeeded();
        match scoop_git_action(git_available, may_install_git) {
            ScoopGitAction::UseExisting => {
                self.log(LogLevel::Ok, "Scoop 引导使用现有 Git。");
            }
            ScoopGitAction::InstallWithWinget => {
                if !self.install_winget_app("Git.Git", "Git") {
                    if !self.stopped() {
                        self.log(LogLevel::Error, "无法安装 Git，Scoop 引导已停止。");
                    }
                    return false;
                }
                if !self.command("git", &["--version"], 30).succeeded() {
                    if !self.stopped() {
                        self.log(
                            LogLevel::Error,
                            "Git 安装完成但当前进程仍无法解析 git.exe；请重启后重试。",
                        );
                    }
                    return false;
                }
            }
            ScoopGitAction::WingetRequired => {
                if !self.stopped() {
                    self.log(
                        LogLevel::Error,
                        "Scoop 引导需要 Git；请先安装 Git，或显式选择 WinGet Git.Git 后重试。已停止该提供程序。",
                    );
                }
                return false;
            }
        }

        if let Err(error) = studio_deployment::scoop_tools::prepare_repository(
            &scoop_root,
            self.cancellation.shared(),
        ) {
            if !self.stopped() {
                self.log(LogLevel::Error, format!("Scoop 固定版本核验失败：{error}"));
            }
            return false;
        }
        if self.stopped() {
            return false;
        }
        let shims = match studio_core::output::user_directories(
            &scoop_root,
            Path::new("shims"),
            studio_core::output::Directories::Create,
        ) {
            Ok(path) => path,
            Err(error) => {
                self.log(LogLevel::Error, format!("无法创建 Scoop shims：{error}"));
                return false;
            }
        };
        let shim = shims.join("scoop.cmd");
        let shim_content = r#"@echo off
where pwsh.exe >nul 2>&1
if %errorlevel%==0 (
  pwsh.exe -NoLogo -NoProfile -File "%~dp0..\apps\scoop\current\bin\scoop.ps1" %*
) else (
  powershell.exe -NoLogo -NoProfile -File "%~dp0..\apps\scoop\current\bin\scoop.ps1" %*
)
"#;
        if let Err(error) = studio_core::export_bytes(shim_content.as_bytes(), &shim) {
            self.log(
                LogLevel::Error,
                format!("无法写入 Scoop shim {}：{error}", shim.display()),
            );
            return false;
        }
        if let Err(error) = set_user_environment("SCOOP", &scoop_root.to_string_lossy()) {
            self.log(LogLevel::Error, format!("无法保存 SCOOP 环境变量：{error}"));
            return false;
        }
        if let Err(error) = prepend_user_path(&shims) {
            self.log(LogLevel::Error, format!("无法更新用户 PATH：{error}"));
            return false;
        }

        let verified = self.command("scoop.cmd", &["--version"], 45);
        if !verified.succeeded() {
            self.log(
                LogLevel::Error,
                format!("Scoop 入口验证失败：{}", verified.diagnostic()),
            );
            return false;
        }
        if !self.configure_scoop_buckets() {
            return false;
        }
        self.log(LogLevel::Ok, "Scoop 官方仓库与 shim 已由 Rust 配置完成。");
        true
    }

    fn scoop_inventory(&self) -> anyhow::Result<String> {
        use anyhow::Context;
        let report =
            crate::utils::inventory_command("scoop.cmd", &["export"], 90, &self.cancellation);
        self.checked_list_output("Scoop", &report)
            .context("Incomplete Scoop export")?;
        Ok(report.output)
    }

    fn configure_scoop_buckets(&self) -> bool {
        let result = ensure_buckets(
            || parse_export(&self.scoop_inventory()?),
            |bucket| {
                let result = self.command("scoop.cmd", &["bucket", "add", bucket], 300);
                anyhow::ensure!(
                    result.succeeded(),
                    "Could not register {bucket} ({:?}, {:?})",
                    result.state,
                    result.exit_code
                );
                Ok(())
            },
        );
        if self.stopped() {
            return false;
        }
        if let Err(error) = result {
            self.log(LogLevel::Error, format!("Scoop bucket 核验失败：{error}"));
            return false;
        }
        true
    }

    fn install_scoop_packages(&self, names: &[String], start: f32, end: f32) -> anyhow::Result<()> {
        let root = crate::platform::scoop_root()?;
        let first = self.scoop_inventory()?;
        let state = parse_export(&first)?;
        let selected = names
            .iter()
            .map(|app| scoop_selection(&state, &root, app))
            .collect::<anyhow::Result<Vec<_>>>()?;
        let mut initial = Some(first);
        install_missing(
            &selected,
            || initial.take().map_or_else(|| self.scoop_inventory(), Ok),
            |name, output| Ok(parse_export(output)?.selected(name, None)?.is_some()),
            |name| {
                self.log(LogLevel::Info, format!("Scoop 安装：{name}"));
                let result =
                    self.command("scoop.cmd", &["install", "--no-update-scoop", name], 900);
                anyhow::ensure!(
                    result.succeeded(),
                    "Scoop install {name} failed ({:?}, {:?})",
                    result.state,
                    result.exit_code
                );
                Ok(())
            },
            |index, name, _| {
                anyhow::ensure!(!self.stopped(), "Cancelled");
                self.log(LogLevel::Ok, format!("Scoop 已核实安装：{name}"));
                self.progress(item_progress(start, end, index, selected.len()));
                Ok(())
            },
        )
    }

    fn settings_directories(&self) -> Option<(PathBuf, PathBuf)> {
        match crate::settings_directories() {
            Ok(roots) => Some(roots),
            Err(error) => {
                self.log(LogLevel::Error, format!("无法确认用户配置目录。{error}"));
                None
            }
        }
    }

    fn step_environment_mirrors(&self) {
        let mirrors = &self.config.profile.environment_mirrors;
        self.log(LogLevel::Start, "配置 Cargo、Pip 与 NPM 镜像");
        let Some((home, appdata)) = self.settings_directories() else {
            return;
        };

        let cargo_file = home.join(".cargo").join("config.toml");
        let result = update_cargo_mirror(&cargo_file, &mirrors.cargo_sparse_index);
        self.log_managed(&cargo_file, "Cargo 镜像", result);

        let pip_file = appdata.join("pip").join("pip.ini");
        match upsert_ini_values(
            &pip_file,
            "global",
            &[("index-url", mirrors.pip_index_url.as_str())],
        ) {
            Ok(true) => self.log(
                LogLevel::Ok,
                format!("Pip 镜像已更新：{}", pip_file.display()),
            ),
            Ok(false) => self.log(
                LogLevel::Ok,
                format!("Pip 镜像无需更改：{}", pip_file.display()),
            ),
            Err(error) => self.log(LogLevel::Error, format!("Pip 镜像写入失败：{error}")),
        }
    }

    fn step_uwp_apps(&self, winget_available: bool, start: f32, end: f32) {
        let apps = &self.config.profile.packages.store_apps;
        if apps.is_empty() {
            self.progress(end);
            return;
        }
        if !winget_available {
            self.log(
                LogLevel::Error,
                "WinGet 不可用，无法安装选定的 Store 应用。",
            );
            self.progress(end);
            return;
        }
        self.log(
            LogLevel::Start,
            format!("安装 {} 个选定的 Store 应用", apps.len()),
        );
        for (index, app) in apps.iter().enumerate() {
            if self.stopped() {
                break;
            }
            self.install_store_app(&app.id, &app.name);
            self.progress(item_progress(start, end, index, apps.len()));
        }
    }

    fn step_windows_features(&self) {
        let features = &self.config.profile.windows_features;
        self.log(LogLevel::Start, "检测并启用 Windows 可选功能");

        if features.enable_wsl2 {
            for feature in [
                "VirtualMachinePlatform",
                "Microsoft-Windows-Subsystem-Linux",
            ] {
                if !self.enable_windows_feature(feature, true) {
                    return;
                }
            }
        }
        if features.enable_netfx3 {
            self.enable_windows_feature("NetFx3", false);
        }
        if features.enable_windows_sandbox {
            self.enable_windows_feature("Containers-DisposableClientVM", false);
        }
        if features.enable_hyper_v {
            self.enable_windows_feature("Microsoft-Hyper-V", false);
        }

        if features.enable_wsl2 && !self.stopped() {
            let result = self.command("wsl.exe", &["--set-default-version", "2"], 90);
            if result.succeeded() {
                self.log(LogLevel::Ok, "WSL 默认版本已设置为 2");
            } else if !result.cancelled() {
                self.log(
                    LogLevel::Warn,
                    format!(
                        "WSL 可能需要重启后才能完成默认版本设置：{}",
                        result.diagnostic()
                    ),
                );
            }
        }
    }

    fn enable_windows_feature(&self, feature: &str, required: bool) -> bool {
        if self.stopped() {
            return false;
        }
        let feature_arg = format!("/FeatureName:{feature}");
        let result = self.command(
            "dism.exe",
            &[
                "/Online",
                "/Enable-Feature",
                &feature_arg,
                "/All",
                "/NoRestart",
            ],
            900,
        );
        if result.succeeded_or_reboot_required() {
            self.log(LogLevel::Ok, format!("Windows 功能已启用：{feature}"));
            true
        } else if result.cancelled() {
            self.stopped();
            false
        } else if required {
            self.log(
                LogLevel::Error,
                format!(
                    "必要 Windows 功能 {feature} 启用失败：{}",
                    result.diagnostic()
                ),
            );
            false
        } else {
            self.log(
                LogLevel::Warn,
                format!(
                    "当前 LTSC 版本或硬件不支持可选功能 {feature}：{}",
                    result.diagnostic()
                ),
            );
            true
        }
    }

    fn step_agent_skills(&self) {
        self.log(
            LogLevel::Error,
            "旧内置 Agent payload 未迁移为受信资源，未写入任何插件或 MCP 配置。",
        );
    }

    fn step_git_shell_configs(&self) {
        let git = &self.config.profile.git_config;
        let shell = &self.config.profile.powershell_profile;
        self.log(LogLevel::Start, "同步 Git 与 PowerShell 7 Profile");

        let Some((home, _)) = self.settings_directories() else {
            return;
        };
        let ignore_file = home.join(".config").join("git").join("ignore");
        self.write_managed(
            &ignore_file,
            &git.global_gitignore_rules.join("\n"),
            "Git 全局忽略规则",
        );

        if !git.user_name.is_empty() {
            self.git_config(&home, "user.name", &git.user_name);
        }
        if !git.user_email.is_empty() {
            self.git_config(&home, "user.email", &git.user_email);
        }
        self.git_config(&home, "http.postBuffer", &git.post_buffer_bytes.to_string());
        if git.safe_directory.trim().is_empty() {
            let config_path = home.join(".gitconfig");
            if crate::utils::reject_links(&config_path).is_err() {
                self.log(LogLevel::Error, "Git 配置路径包含链接");
                return;
            }
            let Some(config_path) = config_path.to_str() else {
                self.log(LogLevel::Error, "Git 配置路径不是有效 Unicode");
                return;
            };
            let result = run_native_cmd(
                "git",
                &[
                    "config",
                    "--file",
                    config_path,
                    "--unset-all",
                    "safe.directory",
                    "^\\*$",
                ],
                &self.cancellation,
            );
            if git_unset_succeeded(&result) {
                self.log(LogLevel::Ok, "Git safe.directory 未使用全局通配符");
            } else if result.cancelled() {
                self.stopped();
                return;
            } else {
                self.log(
                    LogLevel::Error,
                    format!("Git safe.directory 清理失败：{}", result.diagnostic()),
                );
                return;
            }
        } else {
            self.git_config(&home, "safe.directory", &git.safe_directory);
        }
        self.git_config(
            &home,
            "core.longpaths",
            if git.enable_long_paths {
                "true"
            } else {
                "false"
            },
        );
        self.git_config(
            &home,
            "core.autocrlf",
            if git.enable_autocrlf { "true" } else { "false" },
        );
        self.git_config(&home, "core.excludesfile", "~/.config/git/ignore");
        self.git_config(&home, "filter.lfs.required", "true");

        let mut body = String::new();
        if shell.enable_utf8_encoding {
            body.push_str("[Console]::OutputEncoding = [System.Text.Encoding]::UTF8\n");
        }
        if shell.init_starship {
            body.push_str(
                "if (Get-Command starship -ErrorAction SilentlyContinue) { Invoke-Expression (&starship init powershell) }\n",
            );
        }
        if shell.init_zoxide {
            body.push_str(
                "if (Get-Command zoxide -ErrorAction SilentlyContinue) { Invoke-Expression (& { (zoxide init powershell | Out-String) }) }\n",
            );
        }
        for (name, value) in &shell.aliases {
            body.push_str(&format!(
                "Set-Alias -Name '{}' -Value '{}' -ErrorAction SilentlyContinue\n",
                ps_escape(name),
                ps_escape(value)
            ));
        }
        let profile = home
            .join("Documents")
            .join("PowerShell")
            .join("Microsoft.PowerShell_profile.ps1");
        self.write_managed(&profile, &body, "PowerShell 7 Profile");
    }

    fn git_config(&self, home: &Path, key: &str, value: &str) {
        let path = home.join(".gitconfig");
        if let Err(error) = crate::utils::reject_links(&path) {
            self.log(LogLevel::Error, format!("Git 配置路径不可用：{error}"));
            return;
        }
        let Some(path) = path.to_str() else {
            self.log(LogLevel::Error, "Git 配置路径不是有效 Unicode");
            return;
        };
        let result = run_native_cmd(
            "git",
            &["config", "--file", path, key, value],
            &self.cancellation,
        );
        if result.succeeded() {
            self.log(
                LogLevel::Ok,
                format!("git config {key} 已写入（原文件保留在本次历史）"),
            );
        } else if !result.cancelled() {
            self.log(
                LogLevel::Error,
                format!("git config {key} 失败：{}", result.diagnostic()),
            );
        }
    }

    fn step_vscode_and_tools_config(&self, start: f32, end: f32) {
        let profile = &self.config.profile;
        self.log(LogLevel::Start, "合并 IDE 设置并同步扩展");
        let Some((home, appdata)) = self.settings_directories() else {
            return;
        };

        if self.config.include_npmrc_config {
            let npmrc = home.join(".npmrc");
            let body = format!(
                "registry={}\nignore-scripts=true",
                profile.environment_mirrors.npm_registry
            );
            self.write_managed(&npmrc, &body, "NPM 配置");
        }
        if !self.config.include_vscode_extensions {
            return;
        }

        for (label, directory) in [
            ("VS Code", appdata.join("Code").join("User")),
            ("Cursor", appdata.join("Cursor").join("User")),
        ] {
            let path = directory.join("settings.json");
            match merge_json_file(&path, &profile.vscode_config.user_settings) {
                Ok(()) => self.log(
                    LogLevel::Ok,
                    format!("{label} 设置已合并：{}", path.display()),
                ),
                Err(error) => self.log(LogLevel::Error, format!("{label} 设置未覆盖：{error}")),
            }
        }

        let code_available = self.command("code.cmd", &["--version"], 20).succeeded();
        let cursor_available = self.command("cursor.cmd", &["--version"], 20).succeeded();
        if !code_available && !cursor_available {
            self.log(
                LogLevel::Error,
                "未发现 code 或 cursor 命令；IDE 扩展同步已停止。",
            );
            self.progress(end);
            return;
        }

        let extensions = &profile.vscode_config.extensions;
        for (index, extension) in extensions.iter().enumerate() {
            if self.stopped() {
                break;
            }
            for (label, command, available) in [
                ("VS Code", "code.cmd", code_available),
                ("Cursor", "cursor.cmd", cursor_available),
            ] {
                if available && !self.stopped() {
                    let result =
                        self.command(command, &["--install-extension", extension, "--force"], 120);
                    let inventory = result.succeeded().then(|| {
                        crate::utils::inventory_command(
                            command,
                            &["--list-extensions", "--show-versions"],
                            90,
                            &self.cancellation,
                        )
                    });
                    self.record_extension_result(label, extension, &result, inventory.as_ref());
                }
            }
            self.progress(item_progress(start, end, index, extensions.len()));
        }
    }

    fn unavailable_provider(&self, provider: &str) {
        self.log(
            LogLevel::Error,
            format!("{provider} 不可用，无法安装选定的工具。"),
        );
    }

    fn checked_list_output<'a>(
        &self,
        provider: &str,
        result: &'a CommandResult,
    ) -> Option<&'a str> {
        if result.succeeded() {
            Some(&result.output)
        } else {
            if result.cancelled() {
                self.stopped();
            } else {
                self.log(
                    LogLevel::Error,
                    format!(
                        "{provider} 已安装清单读取失败：{:?} {:?}",
                        result.state, result.exit_code
                    ),
                );
            }
            None
        }
    }

    fn record_extension_result(
        &self,
        editor: &str,
        extension: &str,
        result: &CommandResult,
        inventory: Option<&CommandResult>,
    ) {
        if result.succeeded() {
            if self.stopped() {
                return;
            }
            if inventory.is_some_and(|check| {
                check.succeeded()
                    && matches!(
                        studio_deployment::backup::installed_developer(
                            "vscode",
                            extension,
                            &check.output
                        ),
                        Ok(true)
                    )
            }) {
                self.log(LogLevel::Ok, format!("{editor} 扩展：{extension}"));
            } else {
                self.log(
                    LogLevel::Error,
                    format!("{editor} 扩展未通过安装清单核验：{extension}"),
                );
            }
        } else if !result.cancelled() {
            self.log(
                LogLevel::Error,
                format!(
                    "{editor} 扩展安装失败：{extension}；{}",
                    result.diagnostic()
                ),
            );
        }
    }

    fn step_core_apps(&self, winget_available: bool, start: f32, end: f32) {
        if !winget_available {
            self.log(LogLevel::Warn, "WinGet 不可用，已跳过桌面软件。");
            self.progress(end);
            return;
        }
        let apps = &self.config.profile.packages.winget_core;
        self.log(
            LogLevel::Start,
            format!("安装 {} 款核心桌面软件", apps.len()),
        );
        for (index, app) in apps.iter().enumerate() {
            if self.stopped() {
                break;
            }
            self.install_winget_app(&app.id, &app.name);
            self.progress(item_progress(start, end, index, apps.len()));
        }
    }

    fn step_dev_suite(&self, managers: ManagerAvailability, start: f32, end: f32) {
        let packages = &self.config.profile.packages;
        self.log(LogLevel::Start, "同步开发工具矩阵");
        let span = end - start;
        let winget_end = start + span * 0.20;
        let scoop_end = start + span * 0.52;
        let cargo_end = start + span * 0.72;
        let npm_end = start + span * 0.86;
        let pip_end = start + span * 0.96;

        if managers.winget {
            for (index, app) in packages.winget_dev.iter().enumerate() {
                if self.stopped() {
                    return;
                }
                self.install_winget_app(&app.id, &app.name);
                self.progress(item_progress(
                    start,
                    winget_end,
                    index,
                    packages.winget_dev.len(),
                ));
            }
        } else if !packages.winget_dev.is_empty() {
            self.log(
                LogLevel::Error,
                "WinGet 不可用，无法安装选定的开发桌面应用。",
            );
            self.progress(winget_end);
        }

        if managers.scoop {
            if let Err(error) =
                self.install_scoop_packages(&packages.scoop_tools, winget_end, scoop_end)
            {
                if !self.stopped() {
                    self.log(LogLevel::Error, format!("Scoop 安装或核验失败：{error}"));
                }
                return;
            }
        } else if !packages.scoop_tools.is_empty() {
            self.unavailable_provider("Scoop");
            self.progress(scoop_end);
        }

        for (kind, names, left, right) in [
            ("cargo", &packages.cargo_packages, scoop_end, cargo_end),
            ("npm", &packages.npm_globals, cargo_end, npm_end),
            ("pip", &packages.pip_packages, npm_end, pip_end),
            ("uv", &packages.uv_tools, pip_end, end),
        ] {
            if self.stopped() {
                return;
            }
            if !names.is_empty() {
                if let Err(error) = self.install_developer_group(kind, names, left, right)
                    && !self.stopped()
                {
                    self.log(
                        LogLevel::Error,
                        format!("{kind} 安装或清单核验失败：{error}"),
                    );
                }
                self.progress(right);
            }
        }
    }

    fn install_developer_group(
        &self,
        kind: &str,
        packages: &[String],
        start: f32,
        end: f32,
    ) -> anyhow::Result<()> {
        use anyhow::{Context, ensure};
        use studio_deployment::{backup, python_tools};
        let (program, timeout, query) = match kind {
            "cargo" => ("cargo", 1_800, vec!["install".into(), "--list".into()]),
            "npm" => (
                "npm.cmd",
                900,
                [
                    "ls",
                    "--global",
                    "--json",
                    "--long",
                    "--depth=0",
                    "--offline",
                    "--no-progress",
                    "--color=false",
                    "--no-update-notifier",
                ]
                .map(String::from)
                .to_vec(),
            ),
            "pip" => {
                #[cfg(windows)]
                studio_deployment::check_python_environment()?;
                (
                    "python",
                    1_200,
                    [
                        "-E",
                        "-P",
                        "-m",
                        "pip",
                        "--disable-pip-version-check",
                        "--no-input",
                        "list",
                        "--format=json",
                    ]
                    .map(String::from)
                    .to_vec(),
                )
            }
            "uv" => ("uv", 900, python_tools::list_args()),
            _ => anyhow::bail!("Unknown developer provider"),
        };
        let prefix = if kind == "npm" {
            Some(
                crate::utils::npm_prefix()?
                    .to_str()
                    .context("Expected a Unicode npm prefix")?
                    .to_owned(),
            )
        } else {
            None
        };
        let query = query.iter().map(String::as_str).collect::<Vec<_>>();
        install_missing(
            packages,
            || {
                let result =
                    crate::utils::inventory_command(program, &query, 90, &self.cancellation);
                ensure!(
                    result.succeeded(),
                    "Inventory failed ({:?}, {:?})",
                    result.state,
                    result.exit_code
                );
                Ok(result.output)
            },
            |name, text| {
                if let Some(prefix) = &prefix {
                    backup::installed_npm(name, text, prefix)
                } else {
                    backup::installed_developer(kind, name, text)
                }
            },
            |name| {
                let uv;
                let args = match kind {
                    "cargo" => vec!["install", name, "--locked"],
                    "npm" => vec![
                        "install",
                        "--global",
                        "--ignore-scripts",
                        "--no-audit",
                        "--no-fund",
                        "--no-update-notifier",
                        "--loglevel=error",
                        "--",
                        name,
                    ],
                    "pip" => vec![
                        "-E",
                        "-P",
                        "-m",
                        "pip",
                        "--disable-pip-version-check",
                        "--no-input",
                        "install",
                        "--user",
                        "--only-binary=:all:",
                        "--quiet",
                        "--",
                        name,
                    ],
                    "uv" => {
                        uv = python_tools::install_args(name, None);
                        uv.iter().map(String::as_str).collect()
                    }
                    _ => unreachable!(),
                };
                self.log(LogLevel::Info, format!("{kind} 安装：{name}"));
                let result = self.command(program, &args, timeout);
                ensure!(
                    result.succeeded(),
                    "{name} failed ({:?}, {:?}): {}",
                    result.state,
                    result.exit_code,
                    result.diagnostic()
                );
                Ok(())
            },
            |index, name, changed| {
                ensure!(!self.stopped(), "Cancelled");
                let status = if changed {
                    "已核实安装结果"
                } else {
                    "已安装"
                };
                self.log(LogLevel::Ok, format!("{kind}：{name} {status}"));
                self.progress(item_progress(start, end, index, packages.len()));
                Ok(())
            },
        )
    }

    fn step_ollama_models(&self) {
        if !self.command("ollama", &["--version"], 30).succeeded() {
            self.log(LogLevel::Error, "ollama 不可用，无法拉取本地模型。");
            return;
        }
        for model in &self.config.profile.ollama_models {
            if self.stopped() {
                return;
            }
            self.log(
                LogLevel::Info,
                format!("拉取 Ollama 模型 {model}；可随时点击取消。"),
            );
            let result = self.command("ollama", &["pull", model], 1_800);
            if result.succeeded() {
                if self.stopped() {
                    return;
                }
                let inventory =
                    crate::utils::inventory_command("ollama", &["list"], 30, &self.cancellation);
                if inventory.cancelled() {
                    return;
                }
                if !model_installed(model, &inventory) {
                    self.log(
                        LogLevel::Error,
                        format!("Ollama 模型未通过本地清单复核：{model}"),
                    );
                    return;
                }
                self.log(LogLevel::Ok, format!("Ollama 模型：{model}"));
            } else if !result.cancelled() {
                self.log(
                    LogLevel::Error,
                    format!("Ollama 模型 {model} 拉取失败：{}", result.diagnostic()),
                );
            }
        }
    }

    fn step_storage(&self) {
        let tweaks = &self.config.profile.system_tweaks;
        self.log(
            LogLevel::Start,
            "存储优化 · Windows 按介质类型选择 TRIM/碎片整理策略",
        );
        if tweaks.enable_trim {
            let query = self.command(
                "fsutil.exe",
                &["behavior", "query", "DisableDeleteNotify"],
                45,
            );
            let Some(states) = query
                .succeeded()
                .then(|| parse_trim_states(&query.output))
                .flatten()
            else {
                self.log(
                    LogLevel::Error,
                    "无法分别确认 NTFS/ReFS 删除通知原值，已停止 TRIM 写入。",
                );
                return;
            };
            for (filesystem, previous) in states {
                if !self.record_rollback(RollbackAction::Command {
                    label: format!("恢复 {filesystem} TRIM 通知设置"),
                    program: "fsutil.exe".into(),
                    args: vec![
                        "behavior".into(),
                        "set".into(),
                        "DisableDeleteNotify".into(),
                        filesystem.into(),
                        previous.to_string(),
                    ],
                }) {
                    return;
                }
            }
            if self.stopped() {
                return;
            }
            for filesystem in ["NTFS", "ReFS"] {
                if !self.execute(
                    "启用删除通知（TRIM/UNMAP）",
                    "fsutil.exe",
                    &["behavior", "set", "DisableDeleteNotify", filesystem, "0"],
                    45,
                ) {
                    return;
                }
            }
            let verified = self.command(
                "fsutil.exe",
                &["behavior", "query", "DisableDeleteNotify"],
                45,
            );
            if !verified.succeeded()
                || parse_trim_states(&verified.output) != Some([("NTFS", 0), ("ReFS", 0)])
            {
                self.log(
                    LogLevel::Error,
                    "TRIM 写后校验失败；保留旧账本与原值，未标记成功。",
                );
                return;
            }
        }
        if tweaks.optimize_storage && !self.stopped() {
            self.execute(
                "按 SSD/HDD 类型优化所有固定卷",
                "defrag.exe",
                &["/C", "/O", "/U"],
                2_700,
            );
        }
    }

    fn step_deep_win_tweaks(&self) {
        let tweaks = &self.config.profile.system_tweaks;
        self.log(LogLevel::Start, "应用 Windows 原生注册表与电源设置");

        if tweaks.activate_ultimate_performance {
            self.activate_ultimate_performance();
        }
        if tweaks.disable_hibernation && !self.stopped() {
            match get_registry_dword(
                RegistryHive::LocalMachine,
                r"SYSTEM\CurrentControlSet\Control\Power",
                "HibernateEnabled",
            ) {
                Ok(Some(0)) => self.log(LogLevel::Ok, "休眠原本已关闭"),
                Ok(Some(_)) => {
                    if self.record_rollback(RollbackAction::Command {
                        label: "重新启用休眠".into(),
                        program: "powercfg.exe".into(),
                        args: vec!["/hibernate".into(), "on".into()],
                    }) {
                        self.execute(
                            "关闭休眠（同时关闭依赖休眠文件的快速启动）",
                            "powercfg.exe",
                            &["/hibernate", "off"],
                            45,
                        );
                    }
                }
                Ok(None) => self.log(
                    LogLevel::Warn,
                    "无法确认休眠原始状态，为避免错误回滚已跳过关闭休眠",
                ),
                Err(error) => self.log(
                    LogLevel::Warn,
                    format!("读取休眠状态失败，已跳过关闭休眠：{error}"),
                ),
            }
        }
        if tweaks.disable_telemetry {
            self.write_registry(
                RegistryHive::LocalMachine,
                r"SOFTWARE\Policies\Microsoft\Windows\DataCollection",
                "AllowTelemetry",
                0,
            );
        }
        if tweaks.disable_bing_search {
            self.write_registry(
                RegistryHive::CurrentUser,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Search",
                "BingSearchEnabled",
                0,
            );
            self.write_registry(
                RegistryHive::CurrentUser,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Search",
                "DisableSearchBoxSuggestions",
                1,
            );
        }
        if tweaks.disable_consumer_features {
            self.write_registry(
                RegistryHive::LocalMachine,
                r"SOFTWARE\Policies\Microsoft\Windows\CloudContent",
                "DisableWindowsConsumerFeatures",
                1,
            );
        }
        if tweaks.disable_advertising_id {
            self.write_registry(
                RegistryHive::CurrentUser,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\AdvertisingInfo",
                "Enabled",
                0,
            );
        }
        if tweaks.disable_activity_history {
            for (name, value) in [
                ("EnableActivityFeed", 0),
                ("PublishUserActivities", 0),
                ("UploadUserActivities", 0),
            ] {
                self.write_registry(
                    RegistryHive::LocalMachine,
                    r"SOFTWARE\Policies\Microsoft\Windows\System",
                    name,
                    value,
                );
            }
        }
        if tweaks.disable_feedback_prompts {
            self.write_registry(
                RegistryHive::CurrentUser,
                r"SOFTWARE\Microsoft\Siuf\Rules",
                "NumberOfSIUFInPeriod",
                0,
            );
        }
        if tweaks.explorer_open_to_this_pc {
            self.write_registry(
                RegistryHive::CurrentUser,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Advanced",
                "LaunchTo",
                1,
            );
        }
        if tweaks.explorer_show_file_extensions {
            self.write_registry(
                RegistryHive::CurrentUser,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Advanced",
                "HideFileExt",
                0,
            );
        }
        if tweaks.explorer_show_hidden_files {
            self.write_registry(
                RegistryHive::CurrentUser,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\Explorer\Advanced",
                "Hidden",
                1,
            );
        }
        if tweaks.enable_ntfs_long_paths {
            self.write_registry(
                RegistryHive::LocalMachine,
                r"SYSTEM\CurrentControlSet\Control\FileSystem",
                "LongPathsEnabled",
                1,
            );
        }
        if tweaks.enable_developer_mode {
            self.write_registry(
                RegistryHive::LocalMachine,
                r"SOFTWARE\Microsoft\Windows\CurrentVersion\AppModelUnlock",
                "AllowDevelopmentWithoutDevLicense",
                1,
            );
        }
        self.write_registry(
            RegistryHive::LocalMachine,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile",
            "SystemResponsiveness",
            tweaks.system_responsiveness,
        );
        self.write_registry(
            RegistryHive::LocalMachine,
            r"SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile",
            "NetworkThrottlingIndex",
            tweaks.network_throttling_index as u32,
        );
    }

    fn activate_ultimate_performance(&self) {
        const TEMPLATE: &str = "e9a42b02-d5df-448d-aa00-03f14749eb61";
        const MANAGED_NAME: &str = "LTSC Workspace Ultimate";
        let previous = self.command("powercfg.exe", &["/getactivescheme"], 30);
        let previous_guid = extract_guid(&previous.output);
        let listed = self.command("powercfg.exe", &["/list"], 30);
        let managed_guid = listed
            .output
            .lines()
            .find(|line| line.contains(MANAGED_NAME))
            .and_then(extract_guid);
        let duplicate = managed_guid
            .is_none()
            .then(|| self.command("powercfg.exe", &["/duplicatescheme", TEMPLATE], 60));
        let created_guid = duplicate
            .as_ref()
            .filter(|result| result.succeeded())
            .and_then(|result| extract_guid(&result.output));
        let guid = managed_guid.or_else(|| created_guid.clone());
        let Some(guid) = guid else {
            self.log(
                LogLevel::Warn,
                format!(
                    "未能创建卓越性能电源计划：{}",
                    duplicate
                        .as_ref()
                        .map_or("无命令结果", CommandResult::diagnostic)
                ),
            );
            return;
        };

        if created_guid.is_some() {
            let renamed = self.command("powercfg.exe", &["/changename", &guid, MANAGED_NAME], 45);
            if !renamed.succeeded() {
                self.log(
                    LogLevel::Warn,
                    format!("电源计划命名失败：{}", renamed.diagnostic()),
                );
            }
            if !self.record_rollback(RollbackAction::Command {
                label: "删除本次创建的卓越性能计划".into(),
                program: "powercfg.exe".into(),
                args: vec!["/delete".into(), guid.clone()],
            }) {
                return;
            }
        }
        if let Some(previous_guid) = previous_guid.filter(|previous| previous != &guid)
            && !self.record_rollback(RollbackAction::Command {
                label: "恢复原电源计划".into(),
                program: "powercfg.exe".into(),
                args: vec!["/setactive".into(), previous_guid],
            })
        {
            return;
        }

        if self.config.profile.system_tweaks.extreme_ac_power_settings {
            self.configure_extreme_ac_power(&guid);
        }
        if self.stopped() {
            return;
        }
        let result = self.command("powercfg.exe", &["-setactive", &guid], 45);
        if result.succeeded() {
            self.log(LogLevel::Ok, format!("卓越性能电源计划：{guid}"));
        } else if !result.cancelled() {
            self.log(
                LogLevel::Warn,
                format!("卓越性能电源计划未启用：{}", result.diagnostic()),
            );
        }
    }

    fn configure_extreme_ac_power(&self, scheme: &str) {
        const PROCESSOR: &str = "54533251-82be-4824-96c1-47b60b740d00";
        const PROCESSOR_MIN: &str = "893dee8e-2bef-41e0-89c6-b55d0929964c";
        const PROCESSOR_MAX: &str = "bc5038f7-23e0-4960-96da-33abaf5935ec";
        const DISK: &str = "0012ee47-9041-4b5d-9b77-535fba8b1442";
        const DISK_IDLE: &str = "6738e2c4-e8a5-4a42-b16a-e040e769756e";
        const SLEEP: &str = "238c9fa8-0aad-41ed-83f4-97be242c8f20";
        const STANDBY: &str = "29f6c1db-86da-48c5-9fdb-f2b67b1f44da";
        const HIBERNATE: &str = "9d7815a6-7ee4-497e-8888-515a05f02364";
        const USB: &str = "2a737441-1930-4402-8d77-b2bebba308a3";
        const USB_SELECTIVE: &str = "48e6b7a6-50f5-4782-a5d4-53bb8f07e226";
        const PCI: &str = "501a4d13-42af-4429-9fd1-a8218c268e20";
        const PCI_ASPM: &str = "ee12f906-d277-404b-b6da-e5fa1a576df5";

        self.log(
            LogLevel::Info,
            "极限电源仅修改接通电源（AC）参数，不改电池（DC）策略",
        );
        for (label, subgroup, setting, value) in [
            ("AC 处理器最低状态 100%", PROCESSOR, PROCESSOR_MIN, "100"),
            ("AC 处理器最高状态 100%", PROCESSOR, PROCESSOR_MAX, "100"),
            ("AC 磁盘不自动断电", DISK, DISK_IDLE, "0"),
            ("AC 不自动睡眠", SLEEP, STANDBY, "0"),
            ("AC 不自动休眠", SLEEP, HIBERNATE, "0"),
            ("AC 关闭 USB 选择性暂停", USB, USB_SELECTIVE, "0"),
            ("AC 关闭 PCIe 链路节能", PCI, PCI_ASPM, "0"),
        ] {
            if self.stopped() {
                return;
            }
            let result = self.command(
                "powercfg.exe",
                &["/setacvalueindex", scheme, subgroup, setting, value],
                45,
            );
            if result.succeeded() {
                self.log(LogLevel::Ok, label);
            } else if !result.cancelled() {
                self.log(
                    LogLevel::Warn,
                    format!("{label} 不受当前硬件支持：{}", result.diagnostic()),
                );
            }
        }
    }

    fn write_registry(&self, hive: RegistryHive, path: &str, name: &str, value: u32) {
        if self.stopped() {
            return;
        }
        match get_registry_dword(hive, path, name) {
            Ok(previous) => {
                if !self.record_rollback(RollbackAction::RegistryDword {
                    hive,
                    path: path.to_string(),
                    name: name.to_string(),
                    previous,
                }) {
                    return;
                }
            }
            Err(error) => {
                self.log(
                    LogLevel::Error,
                    format!("[REG] 无法备份 {hive:?}\\{path}\\{name}：{error}"),
                );
                self.cancellation.cancel();
                return;
            }
        }
        match set_registry_dword(hive, path, name, value) {
            Ok(()) => self.log(
                LogLevel::Ok,
                format!("[REG] {hive:?}\\{path}\\{name} = {value}"),
            ),
            Err(error) => self.log(
                LogLevel::Error,
                format!("[REG] {hive:?}\\{path}\\{name} 写入失败：{error}"),
            ),
        }
    }

    fn install_winget_app(&self, id: &str, name: &str) -> bool {
        self.install_winget_package(id, name, Source::Community)
    }

    fn install_store_app(&self, id: &str, name: &str) -> bool {
        self.install_winget_package(id, name, Source::Store)
    }

    fn install_winget_package(&self, id: &str, name: &str, source: Source) -> bool {
        let provider = match source {
            Source::Community => "WinGet",
            Source::Store => "Microsoft Store",
        };
        let result = ensure_winget_package(id, source, |args, secs| {
            if args[0] == "list" {
                crate::utils::inventory_command("winget.exe", args, secs, &self.cancellation)
            } else {
                self.log(LogLevel::Info, format!("{provider} 安装：{name}"));
                self.command("winget.exe", args, secs)
            }
        });
        match result {
            Ok(changed) => {
                let state = if changed {
                    "已核实安装结果"
                } else {
                    "已安装"
                };
                self.log(LogLevel::Ok, format!("{provider}：{name} {state}"));
                true
            }
            Err(_) if self.stopped() => false,
            Err(error) => {
                self.log(
                    LogLevel::Error,
                    format!("{provider} 安装或核验 {name} 失败：{error}"),
                );
                false
            }
        }
    }

    fn write_managed(&self, path: &Path, body: &str, label: &str) {
        self.log_managed(
            path,
            label,
            update_managed_block(path, MANAGED_START, MANAGED_END, body),
        );
    }

    fn log_managed(&self, path: &Path, label: &str, result: std::io::Result<bool>) {
        match result {
            Ok(true) => self.log(LogLevel::Ok, format!("{label} 已更新：{}", path.display())),
            Ok(false) => self.log(
                LogLevel::Ok,
                format!("{label} 无需更改：{}", path.display()),
            ),
            Err(error) => self.log(
                LogLevel::Error,
                format!("{label} 写入失败 {}：{error}", path.display()),
            ),
        }
    }
}

// Parse exactly the candidate that will be published. A second review of a
// different file or a substring search cannot exclude conflicting tables.
fn update_cargo_mirror(path: &Path, registry: &str) -> std::io::Result<bool> {
    let body = format!(
        "[source.crates-io]\nreplace-with = 'ltsc-tools-mirror'\n\n[source.ltsc-tools-mirror]\nregistry = {registry:?}"
    );
    crate::utils::checked_managed_block(path, MANAGED_START, MANAGED_END, &body, |text| {
        let invalid = || std::io::Error::other("Cannot safely merge Cargo source configuration");
        let table = text.parse::<toml::Table>().map_err(|_| invalid())?;
        let source = table.get("source").ok_or_else(invalid)?;
        let field = |name: &str, key: &str| source.get(name)?.get(key)?.as_str();
        if field("crates-io", "replace-with") != Some("ltsc-tools-mirror")
            || field("ltsc-tools-mirror", "registry") != Some(registry)
        {
            return Err(invalid());
        }
        Ok(())
    })
}

fn item_progress(start: f32, end: f32, index: usize, total: usize) -> f32 {
    if total == 0 {
        end
    } else {
        start + (end - start) * ((index + 1) as f32 / total as f32)
    }
}

fn ps_escape(value: &str) -> String {
    value.replace('\'', "''")
}

fn panic_payload_message(payload: Box<dyn std::any::Any + Send>) -> String {
    if let Some(message) = payload.downcast_ref::<&str>() {
        (*message).to_string()
    } else if let Some(message) = payload.downcast_ref::<String>() {
        message.clone()
    } else {
        "未知 panic".to_string()
    }
}

fn extract_guid(text: &str) -> Option<String> {
    text.split(|character: char| !character.is_ascii_hexdigit() && character != '-')
        .find(|candidate| {
            candidate.len() == 36
                && candidate.chars().enumerate().all(|(index, character)| {
                    matches!(index, 8 | 13 | 18 | 23) == (character == '-')
                        && (character == '-' || character.is_ascii_hexdigit())
                })
        })
        .map(str::to_ascii_lowercase)
}

#[cfg(test)]
fn parse_disable_delete_notify(text: &str) -> Option<u32> {
    text.lines().find_map(|line| {
        if !line.to_ascii_lowercase().contains("disabledeletenotify") {
            return None;
        }
        line.split(|character: char| !character.is_ascii_digit())
            .rfind(|part| !part.is_empty())
            .and_then(|value| value.parse().ok())
    })
}

fn parse_trim_states(text: &str) -> Option<[(&'static str, u32); 2]> {
    let mut ntfs = None;
    let mut refs = None;
    for line in text.lines() {
        let Some((key, value)) = line.split_once('=') else {
            continue;
        };
        let state = value.split_whitespace().next()?.parse::<u32>().ok()?;
        if state > 1 {
            return None;
        }
        let slot = if key.trim().eq_ignore_ascii_case("NTFS DisableDeleteNotify") {
            &mut ntfs
        } else if key.trim().eq_ignore_ascii_case("ReFS DisableDeleteNotify") {
            &mut refs
        } else {
            continue;
        };
        if slot.replace(state).is_some() {
            return None;
        }
    }
    Some([("NTFS", ntfs?), ("ReFS", refs?)])
}

fn merge_json_file(path: &Path, managed: &serde_json::Value) -> anyhow::Result<()> {
    let previous = crate::utils::prior_config(path)?;
    let mut existing = match previous.as_deref().filter(|s| !s.trim().is_empty()) {
        Some(content) => {
            studio_core::json::parse::<{ usize::MAX }>(content.as_bytes()).map_err(|error| {
                anyhow::anyhow!(
                    "{} 不是严格 JSON（可能含 JSONC 注释）；为避免破坏用户配置，已跳过：{}",
                    path.display(),
                    error
                )
            })?
        }
        None => serde_json::json!({}),
    };
    merge_json_value(&mut existing, managed);
    crate::utils::write_reviewed(
        path,
        &serde_json::to_vec_pretty(&existing)?,
        previous.as_deref().map(str::as_bytes),
    )?;
    Ok(())
}

fn merge_json_value(target: &mut serde_json::Value, managed: &serde_json::Value) {
    match (target, managed) {
        (serde_json::Value::Object(target), serde_json::Value::Object(managed)) => {
            for (key, value) in managed {
                merge_json_value(target.entry(key).or_insert(serde_json::Value::Null), value);
            }
        }
        (target, managed) => *target = managed.clone(),
    }
}

#[cfg(test)]
mod tests {
    use super::{
        ScoopGitAction, SetupEvent, SetupOutcome, extract_guid, item_progress, merge_json_value,
        parse_disable_delete_notify, run_setup_worker, scoop_git_action,
    };
    use crate::config::SetupConfig;
    use crate::utils::CancellationToken;

    #[test]
    fn exact_installs_require_an_unambiguous_before_and_after_without_a_blind_retry() {
        use super::{CommandResult, CommandState, Source, ensure_winget_package, winget};
        for (source, id, origin) in [
            (Source::Community, "Git.Git", "winget"),
            (Source::Store, "9TEST0000001", "msstore"),
        ] {
            let check = |responses: Vec<CommandResult>, expected_writes: usize| {
                let mut outputs = responses.into_iter();
                let mut writes = 0;
                let result = ensure_winget_package(id, source, |args, secs| {
                    let install = args[0] == "install";
                    assert_eq!(args, source.exact(id, install));
                    assert_eq!(secs, if install { 1_200 } else { 90 });
                    writes += usize::from(install);
                    outputs.next().expect("unexpected command")
                });
                assert!(outputs.next().is_none());
                assert_eq!(writes, expected_writes);
                result
            };
            let response = |code: u32, out: &str| CommandResult {
                state: CommandState::Exited,
                exit_code: Some(code as i32),
                output: out.into(),
            };
            let missing = || response(winget::NO_APPLICATIONS_FOUND, "没有软件包");
            let row = |name: &str| {
                response(
                    0,
                    &format!(
                        "Name ID Version Source\n------------------------\n工具 {name} 1.5 {origin}\n"
                    ),
                )
            };
            let found = || row(id);
            let unrelated = || row(&format!("{id}-LFS"));
            let ambiguous = || row(&format!("{id} 7zip.7zip"));
            assert!(check(vec![ambiguous()], 0).is_err());
            assert!(check(vec![missing(), response(0, ""), ambiguous()], 1).is_err());
            assert!(!check(vec![found()], 0).unwrap());
            for code in [0, 0x8a15_0061, 0x8a15_010d, winget::UPDATE_NOT_APPLICABLE] {
                assert!(check(vec![missing(), response(code, ""), found()], 1).unwrap());
                for after in [missing(), unrelated(), response(5, "error")] {
                    assert!(check(vec![missing(), response(code, ""), after], 1).is_err());
                }
            }
            for bad in [
                response(5, "failed"),
                response(3010, "reboot"),
                response(0, ""),
                unrelated(),
            ] {
                assert!(check(vec![bad], 0).is_err());
            }
            for code in [5, 3010] {
                assert!(check(vec![missing(), response(code, "")], 1).is_err());
            }
            for state in [
                CommandState::Cancelled,
                CommandState::TimedOut,
                CommandState::OutputFailed,
                CommandState::SpawnFailed,
                CommandState::WaitFailed,
            ] {
                let bad = CommandResult { state, ..missing() };
                assert!(check(vec![bad.clone()], 0).is_err());
                assert!(check(vec![missing(), bad], 1).is_err());
            }
        }
    }

    #[test]
    fn developer_packages_use_fresh_inventories_and_never_retry_writes() {
        use super::install_missing;
        use studio_deployment::backup::installed_developer;
        let both = "ruff v1.0.0\n- ruff\nsecond v2.0.0\n- second\n";
        let ruff = "ruff v1.0.0\n- ruff\n";
        let second = "second v2.0.0\n- second\n";
        let run = |slices: Vec<&str>, fail: bool, expected_writes: &[&str]| {
            let mut snapshots = slices.into_iter();
            let mut writes = Vec::new();
            let mut confirmed = Vec::new();
            let result = install_missing(
                &["ruff".into(), "second".into()],
                || Ok(snapshots.next().expect("unexpected inventory").to_owned()),
                |name, text| installed_developer("uv", name, text),
                |name| {
                    writes.push(name.to_string());
                    anyhow::ensure!(!fail, "partial install");
                    Ok(())
                },
                |_, name, changed| {
                    confirmed.push((name.to_owned(), changed));
                    Ok(())
                },
            );
            assert!(snapshots.next().is_none());
            assert_eq!(writes, expected_writes);
            if result.is_ok() {
                assert_eq!(confirmed.len(), 2);
            }
            result
        };
        assert!(run(vec![both], false, &[]).is_ok());
        assert!(run(vec!["", ruff, both], false, &["ruff", "second"]).is_ok());
        assert!(run(vec![ruff, both], false, &["second"]).is_ok());
        assert!(run(vec!["missing version"], false, &[]).is_err());
        assert!(run(vec![ruff], true, &["second"]).is_err());
        assert!(run(vec![ruff, ruff], false, &["second"]).is_err());
        assert!(run(vec![ruff, second], false, &["second"]).is_err());
        assert!(run(vec!["", "truncated"], false, &["ruff"]).is_err());
    }

    #[test]
    fn cargo_mirror_merge_requires_a_valid_unambiguous_result() {
        let directory = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "legacy-cargo-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("config.toml");
        let registry = "sparse+https://mirror.example.invalid/";
        for input in [
            "[source . 'crates-io']\nreplace-with='custom'\n",
            "[source.ltsc-tools-mirror]\nregistry='custom'\n",
            "[source]\ncrates-io={ replace-with='custom' }\n",
            "unrelated = \"\"\"\n# >>> LTSC Tools managed >>>\n# <<< LTSC Tools managed <<<\n\"\"\"",
        ] {
            std::fs::write(&path, input).unwrap();
            assert!(super::update_cargo_mirror(&path, registry).is_err());
            assert_eq!(std::fs::read_to_string(&path).unwrap(), input);
        }
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        std::fs::write(&path, "[build]\njobs=2\n").unwrap();
        assert!(super::update_cargo_mirror(&path, registry).unwrap());
        assert!(!super::update_cargo_mirror(&path, registry).unwrap());
        assert!(std::fs::read_to_string(&path).unwrap().contains("jobs=2"));
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn ambiguous_settings_are_never_merged_or_backed_up_as_a_valid_change() {
        let directory = std::env::temp_dir().canonicalize().unwrap().join(format!(
            "legacy-editor-{}-{}",
            std::process::id(),
            std::time::UNIX_EPOCH.elapsed().unwrap().as_nanos()
        ));
        std::fs::create_dir(&directory).unwrap();
        let path = directory.join("settings.json");
        let before = br#"{"editor":{"x":true,"\u0078":false}}"#;
        std::fs::write(&path, before).unwrap();
        let wanted = serde_json::json!({"editor.fontSize":14});
        assert!(super::merge_json_file(&path, &wanted).is_err());
        assert_eq!(std::fs::read(&path).unwrap(), before);
        assert_eq!(std::fs::read_dir(&directory).unwrap().count(), 1);
        let good = "{\r\n \"editor\": {\"text\":\"合成\"}\r\n}\r\n";
        std::fs::write(&path, good).unwrap();
        super::merge_json_file(&path, &wanted).unwrap();
        let content = std::fs::read_to_string(&path).unwrap();
        assert!(content.contains("合成") && content.contains("editor.fontSize"));
        let backup = std::fs::read_dir(&directory)
            .unwrap()
            .map(|e| e.unwrap().path())
            .find(|p| p != &path)
            .unwrap();
        assert_eq!(std::fs::read_to_string(backup).unwrap(), good);
        std::fs::remove_dir_all(directory).unwrap();
    }

    #[test]
    fn only_requested_providers_need_managers_and_failed_lists_never_prove_installed() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(64);
        let json = crate::request::selected_profile(
            &crate::default_profile_json().unwrap(),
            &std::collections::BTreeSet::new(),
        )
        .unwrap();
        let mut config = SetupConfig {
            include_curated_extras: true,
            profile: serde_json::from_str(&json).unwrap(),
            ..SetupConfig::default()
        };
        assert_eq!(super::package_manager_needs(&config), (false, false));
        config.profile.packages.scoop_tools.push("git-lfs".into());
        assert_eq!(super::package_manager_needs(&config), (false, true));
        config
            .profile
            .packages
            .store_apps
            .push(crate::config::WingetApp {
                id: "9WZDNCRFHVN5".into(),
                name: "Calculator".into(),
            });
        assert_eq!(super::package_manager_needs(&config), (true, true));
        let engine = super::SetupEngine::new(sender, config, CancellationToken::default());
        let success = crate::utils::CommandResult {
            state: crate::utils::CommandState::Exited,
            exit_code: Some(0),
            output: "tool v1.0".into(),
        };
        assert_eq!(
            engine.checked_list_output("Cargo", &success),
            Some("tool v1.0")
        );
        for state in [
            crate::utils::CommandState::Exited,
            crate::utils::CommandState::OutputFailed,
        ] {
            let failed = crate::utils::CommandResult {
                state,
                exit_code: Some(1),
                ..success.clone()
            };
            assert_eq!(engine.checked_list_output("Cargo", &failed), None);
        }
        engine.unavailable_provider("uv");
        assert_eq!(engine.errors.get(), 3);
        assert!(receiver.try_iter().any(|event| matches!(event, SetupEvent::Log(log) if log.level == crate::utils::LogLevel::Error && log.message.contains("uv"))));
    }

    #[test]
    fn one_editor_success_does_not_hide_another_editor_failure() {
        let (sender, receiver) = std::sync::mpsc::sync_channel(64);
        let engine =
            super::SetupEngine::new(sender, SetupConfig::default(), CancellationToken::default());
        let success = crate::utils::CommandResult {
            state: crate::utils::CommandState::Exited,
            exit_code: Some(0),
            output: String::new(),
        };
        let failure = crate::utils::CommandResult {
            exit_code: Some(1),
            output: "install refused".into(),
            ..success.clone()
        };
        let installed = crate::utils::CommandResult {
            output: "publisher.extension@1.2.3\n".into(),
            ..success.clone()
        };
        engine.record_extension_result(
            "VS Code",
            "publisher.extension",
            &success,
            Some(&installed),
        );
        engine.record_extension_result("Cursor", "publisher.extension", &failure, None);
        assert_eq!(engine.errors.get(), 1);
        let events: Vec<_> = receiver.try_iter().collect();
        assert!(events.iter().any(|event| matches!(event, SetupEvent::Log(log) if log.level == crate::utils::LogLevel::Error && log.message.contains("Cursor") && log.message.contains("install refused"))));
        engine.record_extension_result("Cursor", "publisher.extension", &success, Some(&success));
        engine.record_extension_result("VS Code", "publisher.other", &success, Some(&installed));
        assert_eq!(engine.errors.get(), 3);
        assert!(super::git_unset_succeeded(&success));
        assert!(!super::git_unset_succeeded(&failure));
        let missing = crate::utils::CommandResult {
            exit_code: Some(5),
            ..success.clone()
        };
        assert!(super::git_unset_succeeded(&missing));
        let failed_capture = crate::utils::CommandResult {
            state: crate::utils::CommandState::OutputFailed,
            ..missing
        };
        assert!(!super::git_unset_succeeded(&failed_capture));
    }

    #[test]
    fn package_list_match_is_exact_across_provider_formats() -> anyhow::Result<()> {
        use studio_deployment::backup::{installed_developer, installed_npm};
        let state = super::parse_export(
            r#"{"buckets":[{"Name":"main","Source":"https://github.com/ScoopInstaller/Main"}],"apps":[{"Name":"gitview","Version":"2.47","Source":"main"},{"Name":"git-filter-repo","Version":"2.53","Source":"main"}]}"#,
        )?;
        assert!(state.selected("gitview", None)?.is_some());
        assert!(state.selected("git", None)?.is_none());
        let cargo = "kimi-cli v1.49.0:\n    kimi.exe\n";
        assert!(installed_developer("cargo", "kimi-cli", cargo)?);
        assert!(!installed_developer("cargo", "kimi", cargo)?);
        assert!(!installed_developer(
            "cargo",
            "git",
            "gitview v1.0.0:\n   git.exe\n"
        )?);
        assert!(installed_developer("cargo", "kimi-cli", "kimi-cli v1.49.0:\n").is_err());
        let npm = r#"{"path":"/npm","dependencies":{"@scope/tool":{"name":"@scope/tool","path":"/npm/node_modules/@scope/tool","version":"2.0.0"}}}"#;
        assert!(installed_npm("@scope/tool", npm, "/npm")?);
        assert!(!installed_npm("@scope/too", npm, "/npm")?);
        assert!(installed_npm("@scope/tool", npm, "/elsewhere").is_err());
        assert!(installed_npm("@scope/tool", "├── @scope/tool@2.0", "/npm").is_err());
        Ok(())
    }

    #[test]
    fn scoop_requires_main_bucket_on_fresh_install() -> anyhow::Result<()> {
        use super::{ensure_buckets, parse_export};
        let export = |count: usize| {
            let buckets=super::BUCKETS[..count].iter().map(|name|serde_json::json!({"Name":name,"Source":format!("https://github.com/ScoopInstaller/{name}")})).collect::<Vec<_>>();
            serde_json::json!({"apps":[],"buckets":buckets}).to_string()
        };
        let mut input = [0, 1, 2, 3].into_iter();
        let mut adds = Vec::new();
        ensure_buckets(
            || parse_export(&export(input.next().unwrap())),
            |name| {
                adds.push(name.to_owned());
                Ok(())
            },
        )?;
        assert_eq!(adds, super::BUCKETS);
        assert!(input.next().is_none());
        let mut attempts = 0;
        assert!(
            ensure_buckets(
                || parse_export(&export(0)),
                |name| {
                    assert_eq!(name, "main");
                    attempts += 1;
                    Ok(())
                }
            )
            .is_err()
        );
        assert_eq!(attempts, 1);
        let foreign = export(3).replace("github.com", "foreign.invalid");
        assert!(
            ensure_buckets(
                || parse_export(&foreign),
                |_| panic!("Never overwrite a foreign source")
            )
            .is_err()
        );
        Ok(())
    }

    #[test]
    fn scoop_setup_does_not_override_an_incomplete_install_or_unqualified_manifest()
    -> anyhow::Result<()> {
        use super::{parse_export, scoop_installed, scoop_selection};
        use std::fs;
        let dir = studio_core::output::Workspace::new("scoop-state-")?;
        let root = dir.path();
        assert!(!scoop_installed(root)?);
        fs::create_dir(root.join("shims"))?;
        fs::write(root.join("shims/scoop.cmd"), b"fixture")?;
        assert!(scoop_installed(root).is_err());
        fs::create_dir_all(root.join("apps/scoop/current/bin"))?;
        fs::write(
            root.join("apps/scoop/current/bin/scoop.ps1"),
            b"not executed",
        )?;
        assert!(scoop_installed(root)?);
        let trusted = r#"{"apps":[],"buckets":[{"Name":"main","Source":"https://github.com/ScoopInstaller/Main.git"},{"Name":"extras","Source":"https://github.com/ScoopInstaller/Extras"}]}"#;
        let state = parse_export(trusted)?;
        assert!(scoop_selection(&state, root, "tool").is_err());
        assert!(scoop_selection(&state, root, "../tool").is_err());
        let add = |name: &str| -> anyhow::Result<()> {
            let path = root.join("buckets").join(name).join("bucket");
            fs::create_dir_all(&path)?;
            fs::write(path.join("tool.json"), b"{}")?;
            Ok(())
        };
        add("unknown")?;
        assert!(scoop_selection(&state, root, "tool").is_err());
        add("main")?;
        assert_eq!(scoop_selection(&state, root, "tool")?, "main/tool");
        add("extras")?;
        assert!(scoop_selection(&state, root, "tool").is_err());
        let foreign = trusted.replace("github.com", "foreign.invalid");
        assert!(scoop_selection(&parse_export(&foreign)?, root, "tool").is_err());
        Ok(())
    }

    #[test]
    fn scoop_uses_existing_git_without_winget_and_only_requires_winget_to_install_git() {
        assert_eq!(scoop_git_action(true, false), ScoopGitAction::UseExisting);
        assert_eq!(
            scoop_git_action(false, true),
            ScoopGitAction::InstallWithWinget
        );
        assert_eq!(
            scoop_git_action(false, false),
            ScoopGitAction::WingetRequired
        );
    }

    #[test]
    fn pip_names_compare_with_normalized_separators() -> anyhow::Result<()> {
        use studio_deployment::backup::installed_developer;
        let output =
            r#"[{"name":"opencv-python","version":"4.12"},{"name":"PyWavelets","version":"1.8"}]"#;
        for name in [
            "opencv_python",
            "opencv...python",
            "PyWavelets",
            "pywavelets",
        ] {
            assert!(installed_developer("pip", name, output)?);
        }
        assert!(!installed_developer("pip", "opencv", output)?);
        let editable =
            r#"[{"name":"opencv-python","version":"4.12","editable_project_location":"local"}]"#;
        assert!(installed_developer("pip", "opencv-python", editable).is_err());
        Ok(())
    }

    #[test]
    fn progress_handles_empty_and_non_empty_ranges() {
        assert_eq!(item_progress(0.2, 0.4, 0, 0), 0.4);
        assert_eq!(item_progress(0.2, 0.4, 1, 2), 0.4);
    }

    #[test]
    fn extracts_power_plan_guid() {
        let output =
            "Power Scheme GUID: 01234567-89AB-CDEF-0123-456789ABCDEF  (Ultimate Performance)";
        assert_eq!(
            extract_guid(output).as_deref(),
            Some("01234567-89ab-cdef-0123-456789abcdef")
        );
    }

    #[test]
    fn parses_trim_delete_notification_state() {
        assert_eq!(
            parse_disable_delete_notify("NTFS DisableDeleteNotify = 0 (Disabled)"),
            Some(0)
        );
        assert_eq!(
            parse_disable_delete_notify("ReFS DisableDeleteNotify = 1"),
            Some(1)
        );
    }

    #[test]
    fn model_success_requires_matching_inventory_and_a_successful_probe() {
        let mut inventory = crate::utils::CommandResult {
            state: crate::utils::CommandState::Exited,
            exit_code: Some(0),
            output: "NAME ID SIZE MODIFIED\nqwen2.5-coder:latest abcd12345678 2 GB now\n".into(),
        };
        assert!(super::model_installed("qwen2.5-coder", &inventory));
        assert!(super::model_installed("library/qwen2.5-coder", &inventory));
        assert!(!super::model_installed("qwen2.5-coder:beta", &inventory));
        assert!(!super::model_installed("team/qwen2.5-coder", &inventory));
        inventory.exit_code = Some(1);
        assert!(!super::model_installed("qwen2.5-coder", &inventory));
        inventory.exit_code = Some(0);
        inventory.output.push_str("--unsafe\n");
        assert!(!super::model_installed("qwen2.5-coder", &inventory));
    }

    #[test]
    fn trim_capture_requires_both_explicit_states_without_duplicates() {
        assert_eq!(
            super::parse_trim_states("NTFS DisableDeleteNotify = 1\nReFS DisableDeleteNotify = 0"),
            Some([("NTFS", 1), ("ReFS", 0)])
        );
        for output in [
            "NTFS DisableDeleteNotify = 0",
            "NTFS DisableDeleteNotify = 0\nNTFS DisableDeleteNotify = 1\nReFS DisableDeleteNotify = 0",
            "NTFS DisableDeleteNotify = 0\nReFS DisableDeleteNotify = (Not Currently Set)",
        ] {
            assert!(super::parse_trim_states(output).is_none());
        }
    }

    #[test]
    fn json_merge_preserves_unmanaged_keys() {
        let mut current = serde_json::json!({
            "editor.fontSize": 16,
            "nested": {"personal": true, "managed": false}
        });
        let managed = serde_json::json!({
            "editor.formatOnSave": true,
            "nested": {"managed": true}
        });

        merge_json_value(&mut current, &managed);

        assert_eq!(current["editor.fontSize"], 16);
        assert_eq!(current["editor.formatOnSave"], true);
        assert_eq!(current["nested"]["personal"], true);
        assert_eq!(current["nested"]["managed"], true);
    }

    #[test]
    fn validation_failure_still_emits_finished_event() {
        let mut config = SetupConfig::default();
        config.profile.profile_version.clear();
        let (sender, receiver) = std::sync::mpsc::sync_channel(64);

        run_setup_worker(sender, config, CancellationToken::default());

        let events: Vec<_> = receiver.try_iter().collect();
        let outcome = events.into_iter().find_map(|event| match event {
            SetupEvent::Finished(summary) => Some(summary.outcome),
            _ => None,
        });
        assert_eq!(outcome, Some(SetupOutcome::CompletedWithErrors));
    }
}
