//! Managed Homebrew HEAD updates and recoverable repairs of stale consumer linkage.
use std::{
    collections::{BTreeMap, BTreeSet},
    env,
    ffi::OsStr,
    fs,
    io::{self, Write},
    os::fd::{AsRawFd, OwnedFd},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{
        OnceLock,
        atomic::{AtomicI32, Ordering},
    },
};

use color_eyre::eyre::{Context, ContextCompat, Result, bail, ensure};
use nix::sys::signal::{SaFlags, SigAction, SigHandler, SigSet, Signal, sigaction};
use serde::Deserialize;

use crate::{
    command::CommandExt as _,
    ctrlc,
    error::{PartialStep, TopgradeError},
    maintenance::tool_updates::ToolUpdate,
};

mod activation;
mod journal;
mod llvm_pin;
#[cfg(test)]
mod tests;
mod zvbi;

const LLAMA_REMOTE: &str = "https://github.com/ggml-org/llama.cpp.git";
const REF: &str = "refs/heads/master";
const PAIR: [&str; 2] = ["ggml", "llama.cpp"];
const MEDIA_FORMULAE: &[&str] = &[
    "ffmpeg",
    "jpeg-xl",
    "jpeg-turbo",
    "libavif",
    "imagemagick",
    "opencv",
    "yt-dlp",
    "exiftool",
];
const JPEG_JOURNAL: &str = "jpeg-xl-active.json";
const PROTOBUF_JOURNAL: &str = "protobuf-active.json";
const PAIR_JOURNAL: &str = "ggml-llama-active.json";
const PAIR_UPGRADE_JOURNAL: &str = "ggml-llama-upgrade-active.json";
static DEFERRED_SIGNAL: AtomicI32 = AtomicI32::new(0);
static SIGNAL_WAKE_ERROR: AtomicI32 = AtomicI32::new(0);
// Retain these descriptors for the process lifetime: a concurrent signal handler
// must never write to a closed descriptor that has been reused for another file.
static SIGNAL_PIPE: OnceLock<[OwnedFd; 2]> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Mode {
    Upgrade,
    Recover,
    Cleanup,
}

pub(super) fn run(mode: Mode, skipped: &[ToolUpdate]) -> Result<()> {
    super::user_only()?;
    let state = match env::var_os("XDG_STATE_HOME").filter(|value| !value.is_empty()) {
        Some(value) => PathBuf::from(value),
        None => env::home_dir()
            .context("HEAD-sync home directory is unavailable")?
            .join(".local/state"),
    };
    ensure!(state.is_absolute(), "HEAD-sync state must be an absolute path");
    Headsync {
        brew: super::resolve_tool("brew")?,
        state: state.join("brew-headsync"),
        git_config_index: None,
        rolling_z3_for_llvm: false,
    }
    .run(mode, skipped)
}

struct Headsync {
    brew: PathBuf,
    state: PathBuf,
    git_config_index: Option<usize>,
    rolling_z3_for_llvm: bool,
}

struct CatalogRefresh {
    deferred: Vec<String>,
    errors: Vec<String>,
}

struct TapCheckout {
    name: String,
    path: PathBuf,
    needs_guarded_refresh: bool,
}

impl Headsync {
    #[expect(
        clippy::disallowed_methods,
        reason = "HEAD-sync preserves the managed terminal environment and scopes Homebrew/Git settings to children"
    )]
    fn command(&self, executable: impl AsRef<OsStr>) -> Command {
        let mut command = Command::new(executable);
        command.envs([
            ("HOMEBREW_NO_ASK", "1"),
            ("HOMEBREW_NO_AUTO_UPDATE", "1"),
            ("HOMEBREW_NO_INSTALL_FROM_API", "1"),
            ("HOMEBREW_NO_INSTALL_CLEANUP", "1"),
        ]);
        if let Some(index) = self.git_config_index {
            command
                .env("GIT_CONFIG_COUNT", (index + 1).to_string())
                .env(
                    format!("GIT_CONFIG_KEY_{index}"),
                    "url.https://github.com/exiftool/exiftool.git.insteadOf",
                )
                .env(
                    format!("GIT_CONFIG_VALUE_{index}"),
                    "https://git.code.sf.net/p/exiftool/code.git",
                );
        }
        command
    }

    fn brew(&self, args: &[&str]) -> Command {
        let mut command = self.command(&self.brew);
        command.args(args);
        command
    }

    fn run(mut self, mode: Mode, skipped: &[ToolUpdate]) -> Result<()> {
        let mut signals = DeferredSignals::install()?;
        let result = self.run_locked(mode, skipped);
        signals.restore()?;
        let signal = DEFERRED_SIGNAL.swap(0, Ordering::Relaxed);
        if signal != 0 {
            if let Err(error) = result {
                eprintln!("{error:#}");
            }
            std::process::exit(128 + signal);
        }
        result
    }

    fn run_locked(&mut self, mode: Mode, skipped: &[ToolUpdate]) -> Result<()> {
        let _lock = journal::lock(&self.state)?;
        // Restore pre-existing formula overlays and ordinary ABI journals
        // before touching LLVM. In particular, a pending JPEG XL or consumer
        // repair must be recovered before any unrelated Homebrew probe.
        if self.abi_pending("whisper-formula-active")? {
            let core = command_path(self.brew(&["--repo", "homebrew/core"]))?.canonicalize()?;
            journal::Journal::new(self.state.canonicalize()?, core)?
                .whisper()
                .recover()?;
        }
        // An interrupted provider upgrade can leave the LLVM pin suspended.
        // Restore that pin *before* replaying its provider-keg transaction.
        if self.abi_pending(PAIR_UPGRADE_JOURNAL)? {
            let brew_prefix = command_path(self.brew(&["--prefix"]))?;
            llvm_pin::recover(&brew_prefix)?;
            self.abi_transaction("pair-upgrade-recover", PAIR_UPGRADE_JOURNAL, &[])?;
        }
        for (journal, mode) in [
            (PAIR_JOURNAL, "pair-recover"),
            (JPEG_JOURNAL, "recover"),
            (PROTOBUF_JOURNAL, "protobuf-recover"),
        ] {
            if self.abi_pending(journal)? {
                self.abi_transaction(mode, journal, &[])?;
            }
        }
        // A crash after pin suspension but before a provider journal is also
        // recoverable. Never refresh catalogs or upgrade while it remains held.
        let brew_prefix = command_path(self.brew(&["--prefix"]))?;
        llvm_pin::recover(&brew_prefix)?;
        let core = command_path(self.brew(&["--repo", "homebrew/core"]))?.canonicalize()?;
        let txn = journal::Journal::new(self.state.canonicalize()?, core)?;
        txn.recover()?;
        for step in [super::Step::LlvmStable, super::Step::LlvmHead] {
            super::llvm::automatic_journal(&self.state.canonicalize()?, step)?;
        }
        self.finish_activation(&brew_prefix)
            .wrap_err(crate::error::NoAutomaticRetry(
                "Verify activation from the previous Homebrew batch before starting another".into(),
            ))?;

        if mode == Mode::Recover {
            println!("Homebrew recovery checks complete. No new upgrades requested.");
            return Ok(());
        }

        if mode == Mode::Cleanup {
            self.core_clean(txn.core(), "before cleanup")?;
            self.pins()?;
            let installed = names(&command_text(self.brew(&["list", "--formula", "--full-name"]))?)?;
            self.rolling_z3_for_llvm = installed.iter().any(|f| matches!(basename(f), "llvm" | "llvm-head"));
            self.verify_runtime(&self.verify_installed_pair(None)?)?;
            self.verify_linkage()?;
            self.verify_no_missing_dependencies()?;
            return self
                .prune_history(&brew_prefix, &installed)
                .wrap_err(crate::error::NoAutomaticRetry("Verified cleanup interrupted".into()));
        }

        let result = self.upgrade(&txn, skipped);
        if result.is_ok() {
            println!("\n== Restore official Homebrew formulae ==");
        }
        let (incomplete, installed) = match (result, txn.recover()) {
            (Ok(incomplete), Ok(())) => incomplete,
            (Err(error), Ok(())) => return Err(error),
            (Ok(_), Err(error)) => {
                return Err(error.wrap_err(crate::error::NoAutomaticRetry(
                    "HEAD-sync transaction recovery failed".into(),
                )));
            }
            (Err(operation), Err(recovery)) => {
                return Err(operation.wrap_err(crate::error::NoAutomaticRetry(format!(
                    "HEAD-sync transaction recovery failed: {recovery:#}"
                ))));
            }
        };
        self.core_clean(txn.core(), "after transaction recovery")
            .wrap_err(crate::error::NoAutomaticRetry(
                "Homebrew finished its update attempt; review the recovered core checkout".into(),
            ))?;
        println!("homebrew/core: CLEAN\nHEAD sync transaction: OK");
        if !incomplete.is_empty() {
            return Err(PartialStep(incomplete.join(" | ")).into());
        }
        self.prune_history(&brew_prefix, &installed)
            .wrap_err(crate::error::NoAutomaticRetry(
                "Homebrew upgrades succeeded but old keg cleanup or its verification failed".into(),
            ))
    }

    fn prune_history(&self, prefix: &Path, installed: &[String]) -> Result<()> {
        let mut candidates = Vec::new();
        for formula in installed {
            let name = basename(formula);
            if (managed_formula(name) && !PAIR.contains(&name) && name != "zvbi")
                || (self.rolling_z3_for_llvm && name == "z3")
            {
                continue;
            }
            let rack = prefix.join("Cellar").join(name);
            if rack.try_exists()? && fs::read_dir(rack)?.nth(1).transpose()?.is_some() {
                candidates.push(formula);
            }
        }
        if !candidates.is_empty() {
            println!("\n== Check inactive Homebrew kegs ==");
            let script = concat!(include_str!("headsync/prune.rb"), "\nKegPrune.run(ARGV, apply: true)");
            status(self.brew(&["ruby", "-e", script, "--"]).args(candidates))?;
            self.verify_linkage()?;
            self.verify_no_missing_dependencies()?;
        }
        println!("\n== Check obsolete bottles and Cargo debug artifacts ==");
        let script = concat!(
            include_str!("headsync/prune.rb"),
            "\n",
            include_str!("headsync/cache.rb"),
            "\nCachePrune.run(ARGV, apply: true)"
        );
        status(
            self.brew(&["ruby", "-e", script, "--"])
                .args(super::rolling::cleanup_repos()?),
        )
    }

    fn abi_pending(&self, journal: &str) -> Result<bool> {
        match fs::symlink_metadata(self.state.join(journal)) {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error.into()),
        }
    }

    fn abi_command(&self, script: &Path, mode: &str, formulae: &[String]) -> Result<Command> {
        let mut command = self.brew(&["ruby"]);
        command
            .arg(script)
            .arg(mode)
            .arg(self.state.canonicalize()?)
            .args(formulae)
            .envs([
                ("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK", "1"),
                ("HOMEBREW_NO_AUTOREMOVE", "1"),
                ("LANG", "C"),
                ("LC_ALL", "C"),
            ]);
        Ok(command)
    }

    fn abi_script(&self) -> Result<tempfile::NamedTempFile> {
        let mut script = tempfile::Builder::new()
            .prefix(".homebrew-abi-")
            .suffix(".rb")
            .tempfile_in(self.state.canonicalize()?)?;
        script.write_all(include_bytes!("headsync/jpeg_xl.rb"))?;
        Ok(script)
    }

    fn abi_transaction(&self, mode: &str, journal: &str, formulae: &[String]) -> Result<()> {
        let script = self.abi_script()?;
        let mut command = self.abi_command(script.path(), mode, formulae)?;
        let result = if mode == "pair-upgrade" {
            pair_upgrade_status(&mut command)
        } else {
            status(&mut command)
        };
        if let Err(error) = result {
            let exited = matches!(
                error.downcast_ref::<TopgradeError>(),
                Some(TopgradeError::ProcessFailed(_, status)) if status.code().is_some_and(|code| code < 128)
            );
            if !mode.ends_with("recover") && exited && interrupted().is_ok() && self.abi_pending(journal)? {
                let recovery = match journal {
                    PAIR_UPGRADE_JOURNAL => "pair-upgrade-recover",
                    PAIR_JOURNAL => "pair-recover",
                    PROTOBUF_JOURNAL => "protobuf-recover",
                    _ => "recover",
                };
                self.abi_transaction(recovery, journal, &[])
                    .wrap_err_with(|| format!("{error:#}; immediate recovery of {journal} also failed"))?;
            }
            return Err(error);
        }
        ensure!(
            !self.abi_pending(journal)?,
            "Homebrew ABI transaction left a pending journal: {journal}"
        );
        Ok(())
    }

    fn upgrade(&mut self, txn: &journal::Journal, skipped: &[ToolUpdate]) -> Result<(Vec<String>, Vec<String>)> {
        let inherited = env::var_os("GIT_CONFIG_COUNT").unwrap_or_default();
        let inherited = inherited.to_str().context("malformed inherited GIT_CONFIG_COUNT")?;
        ensure!(
            inherited.len() <= 4 && inherited.bytes().all(|byte| byte.is_ascii_digit()),
            "malformed inherited GIT_CONFIG_COUNT"
        );
        self.git_config_index = Some(if inherited.is_empty() { 0 } else { inherited.parse()? });

        self.core_clean(txn.core(), "before Homebrew update")?;
        self.pins()?;
        let installed = names(
            &command_text(self.brew(&["list", "--formula", "--full-name"]))
                .wrap_err("unable to enumerate installed Homebrew formulae")?,
        )?;
        let has_compatibility_llvm = installed
            .iter()
            .any(|name| matches!(name.as_str(), "llvm" | "homebrew/core/llvm"));
        let prefix = command_path(self.brew(&["--prefix"]))?;
        ensure!(
            has_compatibility_llvm == llvm_pin::present(&prefix)?,
            "Homebrew LLVM inventory disagrees with the compatibility keg, opt link or pin"
        );
        if !has_compatibility_llvm {
            self.verify_no_missing_dependencies()?;
        }
        if (has_compatibility_llvm || installed.iter().any(|f| f == "nyamiiko/tools/llvm-head"))
            && installed
                .iter()
                .any(|f| matches!(f.as_str(), "z3" | "homebrew/core/z3"))
        {
            self.rolling_z3_for_llvm = match fs::read_link(prefix.join("opt/z3")) {
                Ok(target) => target
                    .file_name()
                    .and_then(OsStr::to_str)
                    .is_some_and(|v| v.starts_with("HEAD-")),
                Err(error) if error.kind() == io::ErrorKind::NotFound => false,
                Err(error) => return Err(error).wrap_err("Inspect active Z3 keg before LLVM maintenance"),
            };
        }
        if self.rolling_z3_for_llvm {
            // Recover first: Homebrew Rust itself can need the previous Z3 ABI through LLVM.
            self.restore_z3_runtime(&prefix)?;
        }
        let catalogs = self.refresh_catalogs(txn.core())?;
        let pins = self.pins()?;
        self.upgrade_formulae(txn, &installed, &pins, has_compatibility_llvm, catalogs, skipped)
            .map(|incomplete| (incomplete, installed))
            .wrap_err(crate::error::NoAutomaticRetry(
                "Homebrew formula maintenance may have changed installed kegs; inspect the failure before retrying"
                    .into(),
            ))
    }

    fn upgrade_formulae(
        &self,
        txn: &journal::Journal,
        installed: &[String],
        pins: &[String],
        has_compatibility_llvm: bool,
        catalogs: CatalogRefresh,
        skipped: &[ToolUpdate],
    ) -> Result<Vec<String>> {
        // HEAD revision equality does not establish that its linked provider
        // still exports the dylib names the binary was built against.
        self.repair_protobuf_consumers(installed)?;
        self.prepare_libgit2(installed, pins)?;
        // Normalize the active provider before any managed consumer can be
        // rebuilt. Install an outdated zvbi separately, never in the same
        // batch as FFmpeg: Homebrew otherwise starts configure immediately.
        self.prepare_zvbi(installed, pins)?;
        if has_compatibility_llvm {
            self.update_llvm(super::Step::LlvmStable)?;
        }
        ensure!(
            self.pins()? == pins,
            "Homebrew pin set changed during the stable LLVM update"
        );
        let revision = self.target_revision()?;
        println!("\nTarget llama.cpp snapshot:\n  {revision}");

        let active = if let Ok(active) = self.verify_pair(&revision) {
            println!("Synchronized ggml and llama.cpp are already installed at the full target revision");
            active
        } else {
            txn.prepare(&revision, |file| {
                status(self.command("ruby").arg("-c").arg(file).stdout(Stdio::null()))
            })?;
            println!("HEAD-sync transaction prepared and applied");
            let prefix = command_path(self.brew(&["--prefix"]))?;
            let suspended = llvm_pin::suspend_if_required(&prefix, has_compatibility_llvm)?;
            let operation = (|| -> Result<()> {
                println!("\n== Check upgrade requirements for both synchronized formulae ==");
                let output = self
                    .brew(&["upgrade", "--dry-run", "--formula", "--fetch-HEAD"])
                    .args(PAIR)
                    .output_checked_with(|_| Ok(()))?;
                io::stdout().write_all(&output.stdout)?;
                io::stderr().write_all(&output.stderr)?;
                ensure!(
                    output.status.success(),
                    "Synchronized formula preflight failed before either keg was upgraded"
                );
                let plan = format!(
                    "{}\n{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                );
                check_managed_plan(&plan, &PAIR, self.rolling_z3_for_llvm)?;
                self.abi_transaction("pair-upgrade", PAIR_UPGRADE_JOURNAL, std::slice::from_ref(&revision))
                    .wrap_err("Synchronized provider upgrade or exact-keg link repair failed")
            })();
            let restored = suspended.map_or(Ok(()), llvm_pin::Suspension::restore);
            match (operation, restored) {
                (Ok(()), Ok(())) => {}
                (Err(error), Ok(())) | (Ok(()), Err(error)) => return Err(error),
                (Err(operation), Err(recovery)) => {
                    bail!("{operation:#}; LLVM pin restoration failed: {recovery:#}");
                }
            }
            self.pins()?;
            let active = self.verify_pair(&revision)?;
            txn.recover()?;
            active
        };
        self.verify_runtime(&active)?;
        self.repair_pair_consumers(txn)?;
        let residual = self.remaining(txn, installed, pins, has_compatibility_llvm)?;
        self.verify_runtime(&self.verify_pair(&revision)?)?;
        self.verify_linkage()?;
        ensure!(
            self.pins()? == pins,
            "Homebrew pin set changed during formula maintenance"
        );
        self.verify_no_missing_dependencies()?;
        ensure!(
            catalogs.errors.is_empty(),
            "Some Homebrew tap catalogs could not be refreshed:\n{}",
            catalogs.errors.join("\n")
        );
        let mut incomplete = Vec::new();
        if !catalogs.deferred.is_empty() {
            incomplete.push(format!(
                "Homebrew catalog refresh deferred for: {}",
                catalogs.deferred.join(", ")
            ));
        }
        if !residual.is_empty() {
            incomplete.push(format!(
                "Homebrew still reports outdated formulae: {}",
                residual.join(", ")
            ));
        }
        if installed.iter().any(|formula| formula == "nyamiiko/tools/llvm-head")
            && let Err(error) = ToolUpdate::LlvmHead.run_if_enabled(skipped, || self.update_llvm(super::Step::LlvmHead))
        {
            if let Some(partial) = error.downcast_ref::<PartialStep>() {
                incomplete.push(partial.0.clone());
            } else {
                return Err(error);
            }
        }
        Ok(incomplete)
    }

    fn prepare_libgit2(&self, installed: &[String], pins: &[String]) -> Result<()> {
        if !installed.iter().any(|name| basename(name) == "libgit2") {
            return Ok(());
        }
        // Upgrade consumers first so a libgit2 ABI change cannot strand brewed Cargo.
        let consumers = names(&command_text(self.brew(&[
            "uses",
            "--installed",
            "--formula",
            "libgit2",
        ]))?)?;
        if consumers.is_empty() {
            return Ok(());
        }
        let candidates: Vec<_> = consumers.iter().map(String::as_str).collect();
        let pending = self.outdated(&candidates)?;
        ensure!(
            !pending
                .iter()
                .any(|name| pins.iter().any(|pin| basename(pin) == basename(name))),
            "A pinned libgit2 consumer needs an update before Homebrew maintenance"
        );
        if !pending.is_empty() {
            println!(
                "Updating libgit2 consumers before Homebrew providers: {}",
                pending.join(", ")
            );
            let prefix = command_path(self.brew(&["--prefix"]))?;
            self.prefetch_formulae(&prefix, &pending)?;
            let batch: Vec<_> = pending.iter().map(String::as_str).collect();
            self.apply_formula_batch(
                &prefix,
                &batch,
                &[
                    ("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK", "1"),
                    ("HOMEBREW_NO_AUTOREMOVE", "1"),
                ],
                || {},
            )?;
        }
        let linkage = self
            .brew(&["linkage", "--test"])
            .args(&consumers)
            .envs([("LANG", "C"), ("LC_ALL", "C")])
            .output_checked_with(|_| Ok(()))?;
        ensure!(
            !super::diagnostics::linkage_failed(&linkage),
            "libgit2 consumers still have broken linkage; repair them before upgrading providers"
        );
        Ok(())
    }

    fn prepare_zvbi(&self, installed: &[String], pins: &[String]) -> Result<()> {
        let mut providers = installed.iter().filter(|formula| basename(formula) == "zvbi");
        let Some(provider) = providers.next() else {
            return Ok(());
        };
        ensure!(
            providers.next().is_none() && matches!(provider.as_str(), "zvbi" | "homebrew/core/zvbi"),
            "Ambiguous or unsupported installed zvbi formula identity"
        );
        let prefix = command_path(self.brew(&["--prefix"]))?;
        self.repair_zvbi(&prefix)?;
        if pins.iter().any(|pin| basename(pin) == "zvbi") {
            println!("Skipping pinned zvbi upgrade");
            return Ok(());
        }
        let pending = self.outdated(&[provider])?;
        if pending.is_empty() {
            return Ok(());
        }
        println!("Updating zvbi separately before dependent formulae");
        self.prefetch_formulae(&prefix, &pending)?;
        self.apply_formula_batch(
            &prefix,
            &[provider],
            &[
                ("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK", "1"),
                ("HOMEBREW_NO_AUTOREMOVE", "1"),
            ],
            || {},
        )?;
        self.repair_zvbi(&prefix)?;
        ensure!(
            self.outdated(&[provider])?.is_empty(),
            "zvbi remains outdated after its managed upgrade"
        );
        Ok(())
    }

    fn repair_zvbi(&self, prefix: &Path) -> Result<()> {
        let changed = zvbi::repair(prefix, &self.state)?;
        let pkg_config = prefix.join("bin/pkg-config");
        // Recheck even after a previous successful atomic replacement. An
        // interrupted run must not skip verification on the next invocation.
        if !pkg_config.is_file() && !changed {
            return Ok(()); // a build without pkg-config will check its own dependency
        }
        let mut cmd = self.command(pkg_config);
        cmd.args(["--libs", "zvbi-0.2"])
            .env("PKG_CONFIG_LIBDIR", prefix.join("opt/zvbi/lib/pkgconfig"))
            .env_remove("PKG_CONFIG_PATH")
            .env_remove("PKG_CONFIG_SYSROOT_DIR");
        zvbi::verify_flags(&command_text(cmd)?, changed)
    }

    fn restore_z3_runtime(&self, prefix: &Path) -> Result<()> {
        super::llvm::restore_z3_runtime(&self.brew, prefix, &self.state, |exe| Ok(self.command(exe)))
    }

    fn update_llvm(&self, step: super::Step) -> Result<()> {
        println!(
            "\n== Update {} ==",
            if step == super::Step::LlvmStable {
                "Homebrew LLVM compatibility dependency"
            } else {
                "Rolling LLVM (official main)"
            }
        );
        let prefix = command_path(self.brew(&["--prefix"]))?;
        super::llvm::automatic(
            step,
            &self.brew,
            &prefix,
            &self.state,
            |executable| Ok(self.command(executable)),
            status,
        )
    }

    fn refresh_catalogs(&self, core: &Path) -> Result<CatalogRefresh> {
        let taps = self.tap_checkouts()?;
        let mut refresh = CatalogRefresh {
            deferred: Vec::new(),
            errors: Vec::new(),
        };
        if taps.iter().all(|tap| !tap.needs_guarded_refresh) {
            println!("\n== Homebrew update ==");
            status(&mut self.brew(&["update"]))?;
            self.core_clean(core, "after Homebrew update")?;
            self.tap_checkouts()?;
            return Ok(refresh);
        }

        // Homebrew may stash worktree changes or rebase local tap commits.
        println!("\n== Refresh Homebrew catalogs (Git fast-forward only) ==");
        ensure!(
            self.refresh_checkout("homebrew/core", core, false)?,
            "Cannot safely refresh homebrew/core"
        );
        self.core_clean(core, "after Homebrew catalog refresh")?;
        // Guarded tap refresh must also advance Homebrew itself: `brew update`
        // normally updates this checkout, but is unsafe with modified taps.
        let brew_repo = command_path(self.brew(&["--repo"]))?;
        match self.refresh_checkout("homebrew/brew", &brew_repo, true) {
            Ok(true) => {}
            Ok(false) => refresh.deferred.push("homebrew/brew".into()),
            Err(error) => {
                interrupted()?;
                refresh.errors.push(format!("{error:#}"));
            }
        }
        for tap in taps {
            match self.refresh_checkout(&tap.name, &tap.path, true) {
                Ok(true) => {}
                Ok(false) => refresh.deferred.push(tap.name),
                Err(error) => {
                    interrupted()?;
                    refresh.errors.push(format!("{error:#}"));
                }
            }
        }
        Ok(refresh)
    }

    fn refresh_checkout(&self, tap: &str, path: &Path, allow_local_changes: bool) -> Result<bool> {
        let refresh = || -> Result<bool> {
            let branch = command_text(self.git(path, &["branch", "--show-current"]))?;
            let tracked_upstream = || -> Result<String> {
                if branch.is_empty() {
                    Ok(String::new())
                } else {
                    command_text(self.git(
                        path,
                        &[
                            "for-each-ref",
                            "--format=%(upstream)%09%(upstream:remotename)%09%(upstream:remoteref)",
                            &format!("refs/heads/{branch}"),
                        ],
                    ))
                }
            };
            let upstream = tracked_upstream()?;
            if upstream.is_empty() || upstream == "\t\t" {
                ensure!(tap != "homebrew/core", "homebrew/core has no tracked upstream branch");
                // A self-remote is an explicitly local catalog, not a pending upstream refresh.
                if command_text(self.git(path, &["remote"]))? == "origin"
                    && command_text(self.git(path, &["remote", "get-url", "origin"]))? == "."
                {
                    println!("Preserving {tap}: local-only catalog");
                    return Ok(true);
                }
                println!("Preserving {tap}: no tracked upstream branch");
                return Ok(false);
            }
            let fields: Vec<_> = upstream.split('\t').collect();
            let [tracking, remote, source] = fields.as_slice() else {
                bail!("Invalid tracked upstream for {tap}");
            };
            ensure!(
                tracking.starts_with("refs/remotes/") && !remote.is_empty() && source.starts_with("refs/heads/"),
                "Invalid remote branch for {tap}"
            );
            let head = command_text(self.git(path, &["rev-parse", "--verify", "HEAD"]))?;
            let changes = self.catalog_changes(path)?;
            ensure!(
                allow_local_changes || changes.is_empty(),
                "{tap} changed during catalog refresh"
            );
            println!("Refreshing {tap}");
            let remote_url = command_text(self.git(path, &["remote", "get-url", remote]))?;
            // A missing local tracking ref is not an obstacle to the first fetch,
            // but we will not retry without a concrete unchanged reference.
            let prior_tracking = command_text(self.git(path, &["rev-parse", "--verify", tracking])).ok();
            let unchanged = || -> Result<bool> {
                Ok(command_text(self.git(path, &["branch", "--show-current"]))? == branch
                    && command_text(self.git(path, &["rev-parse", "--verify", "HEAD"]))? == head
                    && self.catalog_changes(path)? == changes
                    && tracked_upstream()? == upstream
                    && command_text(self.git(path, &["remote", "get-url", remote]))? == remote_url)
            };
            let fetch = || -> Result<()> {
                interrupted()?;
                let output = self
                    .git(
                        path,
                        &[
                            "fetch",
                            "--no-tags",
                            "--no-recurse-submodules",
                            "--no-write-fetch-head",
                            "--",
                            remote,
                            &format!("{source}:{tracking}"),
                        ],
                    )
                    .output_checked()?;
                io::stdout().write_all(&output.stdout)?;
                io::stderr().write_all(&output.stderr)?;
                interrupted()
            };
            if let Err(first) = fetch() {
                interrupted()?;
                let transient = matches!(
                    first.downcast_ref::<TopgradeError>(),
                    Some(TopgradeError::ProcessFailedWithOutput(_, _, stderr))
                        if studio_core::network::git_fetch_retryable(stderr)
                            && studio_core::network::git_fetch_retryable(&format!("{first:#}"))
                );
                let mut available = true;
                if !crate::runner::retry_unchanged(&mut available, transient, || {
                    Ok(unchanged()?
                        && prior_tracking.as_ref().is_some_and(|prior| {
                            command_text(self.git(path, &["rev-parse", "--verify", tracking]))
                                .ok()
                                .as_ref()
                                == Some(prior)
                        }))
                })? {
                    return Err(first);
                }
                println!("Retrying {tap} catalog fetch once after transient transport failure");
                fetch().wrap_err_with(|| format!("First fetch failed: {first:#}"))?;
            }
            ensure!(unchanged()?, "{tap} changed during catalog refresh");
            let target = command_text(self.git(path, &["rev-parse", "--verify", tracking]))?;
            if self.is_ancestor(path, &target, &head)? {
                println!("Current {tap}: contains tracked upstream {target}");
                return Ok(true);
            }
            if !self.is_ancestor(path, &head, &target)? {
                println!("Preserving {tap}: tracked upstream diverged");
                return Ok(false);
            }
            if !changes.is_empty() {
                let touched = self.git_bytes(
                    path,
                    &["diff", "--name-only", "--no-renames", "-z", &head, &target, "--"],
                )?;
                for entry in changes.split(|byte| *byte == 0).filter(|entry| !entry.is_empty()) {
                    let local = entry.get(3..).context("Malformed Git status entry")?;
                    if touched.split(|byte| *byte == 0).any(|remote| overlaps(local, remote)) {
                        println!("Preserving {tap}: incoming paths overlap local changes");
                        return Ok(false);
                    }
                }
            }
            status(&mut self.git(
                path,
                &[
                    "merge",
                    "--ff-only",
                    "--no-autostash",
                    "--no-squash",
                    "--no-overwrite-ignore",
                    "--",
                    &target,
                ],
            ))?;
            ensure!(
                command_text(self.git(path, &["branch", "--show-current"]))? == branch
                    && command_text(self.git(path, &["rev-parse", "--verify", "HEAD"]))? == target
                    && self.catalog_changes(path)? == changes,
                "{tap} could not be verified after catalog fast-forward"
            );
            println!("Updated {tap}: {head} -> {target}");
            Ok(true)
        };
        refresh().wrap_err_with(|| format!("Cannot refresh Homebrew tap {tap}"))
    }

    fn git_bytes(&self, path: &Path, args: &[&str]) -> Result<Vec<u8>> {
        interrupted()?;
        let output = self.git(path, args).env("GIT_OPTIONAL_LOCKS", "0").output_checked()?;
        io::stderr().write_all(&output.stderr)?;
        interrupted()?;
        Ok(output.stdout)
    }

    fn catalog_changes(&self, path: &Path) -> Result<Vec<u8>> {
        self.git_bytes(
            path,
            &[
                "status",
                "--porcelain=v1",
                "--untracked-files=all",
                "--no-renames",
                "-z",
            ],
        )
    }

    fn is_ancestor(&self, path: &Path, ancestor: &str, descendant: &str) -> Result<bool> {
        interrupted()?;
        let output = self
            .git(path, &["merge-base", "--is-ancestor", ancestor, descendant])
            .output_checked_with(|output| matches!(output.status.code(), Some(0 | 1)).then_some(()).ok_or(()))?;
        io::stderr().write_all(&output.stderr)?;
        interrupted()?;
        Ok(output.status.success())
    }

    fn git(&self, path: &Path, args: &[&str]) -> Command {
        let mut command = self.command("git");
        command.arg("-C").arg(path).args(args);
        command
    }

    fn worktree_changes(&self, path: &Path) -> Result<String> {
        let mut command = self.git(path, &["status", "--porcelain=v1", "--untracked-files=all"]);
        command.env("GIT_OPTIONAL_LOCKS", "0");
        command_text(command)
    }

    fn tap_checkouts(&self) -> Result<Vec<TapCheckout>> {
        let mut taps = Vec::new();
        for tap in names(&command_text(self.brew(&["tap"]))?)? {
            ensure!(tap.split('/').count() == 2, "Unexpected Homebrew tap identifier");
            if tap == "homebrew/core" {
                continue;
            }
            let path = command_path(self.brew(&["--repo", &tap]))?;
            let mut command = self.git(
                &path,
                &["status", "--porcelain=v2", "--branch", "--untracked-files=all"],
            );
            command.env("GIT_OPTIONAL_LOCKS", "0");
            let status = command_text(command).wrap_err_with(|| format!("Cannot inspect Homebrew tap {tap}"))?;
            ensure!(
                !status.lines().any(|line| line.starts_with("u ")),
                "Homebrew tap {tap} has unresolved Git conflicts. Resolve them before HEAD-sync"
            );
            taps.push(TapCheckout {
                name: tap,
                path,
                needs_guarded_refresh: status.lines().any(|line| !line.starts_with("# "))
                    || !status.lines().any(|line| line.starts_with("# branch.ab +0 ")),
            });
        }
        Ok(taps)
    }

    fn core_clean(&self, core: &Path, phase: &str) -> Result<()> {
        let changes = self
            .worktree_changes(core)
            .wrap_err_with(|| format!("cannot inspect homebrew/core status ({phase})"))?;
        ensure!(changes.is_empty(), "homebrew/core is dirty ({phase}):\n{changes}");
        Ok(())
    }

    fn pins(&self) -> Result<Vec<String>> {
        let pinned = names(
            &command_text(self.brew(&["list", "--formula", "--pinned"]))
                .wrap_err("unable to enumerate pinned Homebrew formulae")?,
        )?;
        ensure!(
            !pinned.iter().any(|name| PAIR.contains(&basename(name))),
            "The synchronized ggml/llama.cpp pair cannot be upgraded while either formula is pinned"
        );
        let prefix = command_path(self.brew(&["--prefix"]))?;
        let llvm_pinned = pinned
            .iter()
            .any(|name| matches!(name.as_str(), "llvm" | "homebrew/core/llvm"));
        if !llvm_pinned {
            ensure!(
                !llvm_pin::present(&prefix)?,
                "Homebrew llvm must remain pinned to preserve the Rust runtime"
            );
            return Ok(pinned);
        }
        let opt = prefix.join("opt/llvm");
        let pin = prefix.join("var/homebrew/pinned/llvm");
        for link in [&opt, &pin] {
            ensure!(
                link.symlink_metadata()
                    .wrap_err_with(|| format!("cannot inspect LLVM link {}", link.display()))?
                    .is_symlink(),
                "LLVM opt and pin must be valid symlinks"
            );
        }
        let active = opt.canonicalize().wrap_err("cannot resolve active LLVM keg")?;
        let pinned_keg = pin.canonicalize().wrap_err("cannot resolve pinned LLVM keg")?;
        let cellar = command_path(self.brew(&["--cellar", "llvm"]))?.canonicalize()?;
        ensure!(
            active.is_dir() && active == pinned_keg && active.parent() == Some(cellar.as_path()),
            "LLVM pin and opt must resolve to the same LLVM Cellar keg"
        );
        let name = active
            .file_name()
            .and_then(OsStr::to_str)
            .context("invalid LLVM keg name")?;
        ensure!(
            name.as_bytes().first().is_some_and(u8::is_ascii_digit),
            "LLVM must be pinned to a stable keg, not HEAD"
        );
        let receipt_path = active.join("INSTALL_RECEIPT.json");
        let receipt_bytes = super::read_json_bytes(&receipt_path, false).wrap_err("cannot read pinned LLVM receipt")?;
        let receipt: serde_json::Value =
            crate::strict_json::decode(&receipt_bytes).wrap_err("invalid pinned LLVM receipt")?;
        ensure!(
            receipt.pointer("/source/spec").and_then(serde_json::Value::as_str) == Some("stable"),
            "LLVM must be pinned to a stable keg, not HEAD"
        );
        Ok(pinned)
    }

    fn target_revision(&self) -> Result<String> {
        let mut command = self.command("git");
        command.args(["ls-remote", LLAMA_REMOTE, REF]);
        let output = command_text(command)?;
        let (revision, reference) = output
            .split_once('\t')
            .context("unable to resolve llama.cpp master SHA")?;
        ensure!(
            super::is_hex(revision, 40) && reference == REF,
            "unable to resolve llama.cpp master SHA"
        );
        Ok(revision.to_owned())
    }

    fn remaining(
        &self,
        txn: &journal::Journal,
        installed: &[String],
        pinned: &[String],
        has_compatibility_llvm: bool,
    ) -> Result<Vec<String>> {
        println!("\n== Upgrade remaining formulae ==");
        let candidates: Vec<&str> = installed
            .iter()
            .filter_map(|formula| {
                if (managed_formula(basename(formula)) && basename(formula) != "jpeg-xl")
                    || pinned.iter().any(|pin| basename(pin) == basename(formula))
                {
                    crate::summary::protected();
                    println!("Skipping protected formula: {formula}");
                    None
                } else {
                    Some(formula.as_str())
                }
            })
            .collect();
        let mut jpeg = installed.iter().filter(|formula| basename(formula) == "jpeg-xl");
        let provider = jpeg.next();
        ensure!(jpeg.next().is_none(), "Ambiguous installed JPEG XL formula identity");
        println!("\n== Media update checks (Homebrew --fetch-HEAD) ==");
        for formula in installed
            .iter()
            .filter(|formula| MEDIA_FORMULAE.contains(&basename(formula)))
        {
            if candidates.contains(&formula.as_str()) {
                println!("CHECKING {formula}");
            } else {
                println!("SKIPPED {formula}: protected or pinned");
            }
        }
        let initial = if candidates.is_empty() {
            println!("No eligible installed formulae; skipping outdated scan");
            Vec::new()
        } else {
            self.scan_outdated(&candidates).inspect_err(|_| {
                eprintln!("FAILED formula update checks: Homebrew --fetch-HEAD scan did not complete");
            })?
        };
        let requested: Vec<_> = initial.iter().map(|row| row.name.as_str()).collect();
        let mut outdated: Vec<_> = initial.iter().map(|row| row.name.clone()).collect();
        for formula in candidates
            .iter()
            .filter(|formula| MEDIA_FORMULAE.contains(&basename(formula)))
        {
            let status = if requested.contains(formula) {
                "UPDATE_PENDING"
            } else {
                "CURRENT"
            };
            println!("{status} {formula}");
        }
        let mut rebuilt = BTreeMap::new();
        if let Some(index) = outdated.iter().position(|formula| basename(formula) == "jpeg-xl") {
            let jxl = outdated.remove(index);
            let group = self.jpeg_group(&jxl)?;
            // An already-broken consumer must be repaired before changing its provider.
            self.abi_transaction("repair", JPEG_JOURNAL, &group)
                .wrap_err("JPEG XL linkage repair before coordinated upgrade failed")?;
            self.abi_transaction("run", JPEG_JOURNAL, &group)
                .wrap_err("Coordinated JPEG XL upgrade failed")?;
            // An ABI rebuild can already have installed the requested HEAD. Check the
            // activation before queuing an ordinary upgrade against a newer target.
            if !outdated.is_empty() {
                let pending: Vec<&str> = outdated.iter().map(String::as_str).collect();
                let refreshed = self.scan_outdated(&pending)?;
                let prefix = command_path(self.brew(&["--prefix"]))?;
                outdated.clear();
                for row in refreshed {
                    if group[1..].contains(&row.name)
                        && let Some(prior) = initial.iter().find(|p| p.name == row.name && p.git_head())
                        && let Some((version, revision)) = activation::active_git_head(&prefix, &row.name)?
                        && row.moved_after_install(prior, &version, &revision)
                    {
                        rebuilt.insert(row.name, (version, revision));
                    } else {
                        outdated.push(row.name);
                    }
                }
            }
        }
        let repair_consumers = || {
            // Check even after a partially successful brew invocation and
            // when the outdated scan contains no consumer needing an update.
            self.repair_protobuf_consumers(installed)?;
            if !outdated.is_empty() {
                self.repair_pair_consumers(txn)?;
            }
            if let Some(provider) = provider {
                self.abi_transaction("repair", JPEG_JOURNAL, &self.jpeg_group(provider)?)
                    .wrap_err("JPEG XL dependent linkage repair failed")?;
            }
            Ok(())
        };
        if outdated.is_empty() {
            repair_consumers()?;
        } else {
            self.upgrade_remaining(&outdated, has_compatibility_llvm, repair_consumers)?;
        }
        if requested.is_empty() {
            println!("No remaining outdated formulae");
            return Ok(Vec::new());
        }
        println!("\n== Verify requested formula upgrades ==");
        let remaining = self
            .scan_outdated(&requested)
            .wrap_err("Homebrew --fetch-HEAD verification failed")?;
        // --fetch-HEAD checks freshness. It does not pin the revision Brew will
        // stage, and a second upgrade can race the same moving branch again.
        let prefix = command_path(self.brew(&["--prefix"]))?;
        let mut deferred = BTreeSet::new();
        for prior in initial
            .iter()
            .filter(|row| (outdated.contains(&row.name) || rebuilt.contains_key(&row.name)) && row.git_head())
        {
            let active = activation::active_git_head(&prefix, &prior.name)?;
            if let Some(expected) = rebuilt.get(&prior.name) {
                ensure!(
                    active.as_ref() == Some(expected),
                    "Rebuilt {} changed before verification",
                    prior.name
                );
            }
            let Some((version, revision)) = active else {
                continue;
            };
            println!("VERIFIED_HEAD {} {revision}", prior.name);
            let pending = remaining.iter().find(|row| row.name == prior.name);
            if let Some(row) = pending
                && row.moved_after_install(prior, &version, &revision)
            {
                println!("DEFERRED_HEAD {} {} (next run)", row.name, row.current_version);
                crate::summary::deferred(format!(
                    "{} installed {revision}, next run {}",
                    prior.name, row.current_version
                ));
                deferred.insert(prior.name.as_str());
            }
            if pending.is_none() || deferred.contains(prior.name.as_str()) {
                prior.report_installed_change(&version, &revision);
            }
        }
        let residual: Vec<_> = remaining
            .into_iter()
            .map(|row| row.name)
            .filter(|name| !deferred.contains(name.as_str()))
            .collect();
        for formula in requested
            .iter()
            .filter(|formula| MEDIA_FORMULAE.contains(&basename(formula)))
        {
            if deferred.contains(formula) {
                continue;
            }
            let status = if residual.iter().any(|pending| pending == formula) {
                "STILL_OUTDATED"
            } else {
                "UPDATED"
            };
            println!("{status} {formula}");
        }
        Ok(residual)
    }

    fn repair_protobuf_consumers(&self, installed: &[String]) -> Result<()> {
        let mut providers = installed.iter().filter(|formula| basename(formula) == "protobuf");
        let Some(provider) = providers.next() else {
            return Ok(());
        };
        ensure!(
            providers.next().is_none() && matches!(provider.as_str(), "protobuf" | "homebrew/core/protobuf"),
            "Ambiguous or unsupported installed protobuf formula identity"
        );
        let mut group = self.abi_consumers(provider)?;
        if group.is_empty() {
            return Ok(());
        }
        group.insert(0, provider.clone());
        self.abi_transaction("protobuf-repair", PROTOBUF_JOURNAL, &group)
            .wrap_err("protobuf consumer linkage repair failed")
    }

    fn repair_pair_consumers(&self, txn: &journal::Journal) -> Result<()> {
        let mut consumers = BTreeSet::new();
        for provider in PAIR {
            consumers.extend(
                self.abi_consumers(provider)?
                    .into_iter()
                    .filter(|formula| !PAIR.contains(&basename(formula))),
            );
        }
        if !consumers.is_empty() {
            let formulae: Vec<_> = PAIR.into_iter().map(str::to_owned).chain(consumers).collect();
            let whisper = txn.whisper();
            let result = (|| {
                let script = self.abi_script()?;
                let plan = command_text(self.abi_command(script.path(), "pair-plan", &formulae)?)?;
                ensure!(
                    matches!(plan.as_str(), "current" | "repair" | "whisper-compat"),
                    "Unexpected ggml/llama.cpp repair plan: {plan}"
                );
                if plan == "current" {
                    return Ok(());
                }
                if plan == "whisper-compat" {
                    self.core_clean(txn.core(), "before Whisper compatibility patch")?;
                    whisper.prepare_whisper(|file| {
                        status(self.command("ruby").arg("-c").arg(file).stdout(Stdio::null()))
                    })?;
                }
                self.abi_transaction("pair-repair", PAIR_JOURNAL, &formulae)
                    .wrap_err("ggml/llama.cpp consumer linkage repair failed")
            })();
            let recovered = if whisper.pending()? { whisper.recover() } else { Ok(()) };
            match (result, recovered) {
                (Ok(()), Ok(())) => {}
                (Err(error), Ok(())) | (Ok(()), Err(error)) => return Err(error),
                (Err(error), Err(recovery)) => {
                    bail!("{error:#}; Whisper formula recovery failed: {recovery:#}")
                }
            }
        }
        Ok(())
    }

    fn jpeg_group(&self, provider: &str) -> Result<Vec<String>> {
        let mut group = self.abi_consumers(provider)?;
        group.insert(0, provider.to_owned());
        Ok(group)
    }

    fn abi_consumers(&self, provider: &str) -> Result<Vec<String>> {
        names(
            &command_text(self.brew(&[
                "uses",
                "--installed",
                "--recursive",
                "--include-implicit",
                "--include-optional",
                "--formula",
                provider,
            ]))
            .wrap_err_with(|| format!("Unable to verify installed consumers of {provider}"))?,
        )
    }

    fn outdated(&self, candidates: &[&str]) -> Result<Vec<String>> {
        Ok(self
            .scan_outdated(candidates)?
            .into_iter()
            .map(|row| row.name)
            .collect())
    }

    fn scan_outdated(&self, candidates: &[&str]) -> Result<Vec<OutdatedFormula>> {
        interrupted()?;
        let output = self
            .brew(&["outdated", "--formula", "--fetch-HEAD", "--json=v2"])
            .args(candidates)
            .output_checked_with(|output| match output.status.code() {
                Some(0 | 1) => Ok(()),
                _ => Err(()),
            })
            .wrap_err("unable to enumerate outdated formulae")?;
        io::stderr().write_all(&output.stderr)?;
        ensure!(
            !output.stdout.is_empty(),
            "Homebrew returned no formula inventory (exit {:?}); inspect its diagnostic above",
            output.status.code()
        );
        let mut pending = outdated_formulae(&output.stdout, output.status.code() == Some(1), candidates)
            .wrap_err("invalid Homebrew outdated result")?;
        // A bare HEAD is ambiguous. Never infer the active commit from the list of historical kegs.
        pending.retain(|row| {
            if !row.needs_head_check() {
                return true;
            }
            match self.head_metadata(row) {
                Ok(Some(proof)) => {
                    println!(
                        "Verified {} active {} matches upstream {}. Stable metadata {} -> {}, HEAD build inputs unchanged.",
                        row.name, proof.active, proof.revision, proof.installed_stable, proof.current_stable
                    );
                    false
                }
                Ok(None) => true,
                Err(error) => {
                    eprintln!("Cannot verify {} HEAD metadata, keeping upgrade pending: {error:#}", row.name);
                    true
                }
            }
        });
        interrupted()?;
        Ok(pending)
    }

    fn head_metadata(&self, row: &OutdatedFormula) -> Result<Option<HeadMetadata>> {
        let script = concat!(
            include_str!("headsync/head_metadata.rb"),
            "\nrequire \"formula\"\nputs JSON.generate(HeadMetadata.check(Formulary.factory(ARGV.fetch(0), :head)))"
        );
        let mut command = self.brew(&["ruby", "-e", script, "--", &row.name]);
        let output = super::capture(&mut command, std::time::Duration::from_secs(60), 64 * 1024)?;
        io::stderr().write_all(&output.err)?;
        ensure!(
            output.status.success(),
            "Homebrew HEAD check failed ({})",
            output.status
        );
        let proof: Option<HeadMetadata> = crate::strict_json::decode(&output.out)?;
        Ok(proof.filter(|proof| proof.matches(row)))
    }

    fn prefetch_formulae<'a>(&self, prefix: &Path, outdated: &'a [String]) -> Result<Vec<&'a str>> {
        // A stable release bump can mark a HEAD keg outdated before Brew refreshes its
        // cached checkout. Plan in a fresh Brew process after fetching the selected HEADs.
        let mut heads = Vec::new();
        let mut tap_releases = Vec::new();
        let mut core_releases = Vec::new();
        for formula in outdated {
            match fs::read_link(prefix.join("opt").join(basename(formula))) {
                Ok(target)
                    if target
                        .file_name()
                        .and_then(OsStr::to_str)
                        .is_some_and(|v| v.starts_with("HEAD-")) =>
                {
                    heads.push(formula.as_str());
                }
                Ok(_) if formula.contains('/') && !formula.starts_with("homebrew/core/") => {
                    tap_releases.push(formula.as_str());
                }
                Ok(_) => core_releases.push(formula.as_str()),
                Err(error) if error.kind() == io::ErrorKind::NotFound => {}
                Err(error) => return Err(error).wrap_err_with(|| format!("Inspect active Homebrew keg for {formula}")),
            }
        }
        if !heads.is_empty() {
            status(self.brew(&["fetch", "--formula", "--HEAD"]).args(&heads))
                .wrap_err("Fetch active HEAD sources before planning formula upgrades")?;
        }
        // Warm direct tap downloads before the bulk upgrade can contend for
        // the same .incomplete file. Only fetch may retry, never the upgrade.
        if !tap_releases.is_empty() {
            interrupted()?;
            status(
                self.brew(&["fetch", "--formula", "--retry"])
                    .env("HOMEBREW_DOWNLOAD_CONCURRENCY", "1")
                    .args(&tap_releases),
            )
            .wrap_err("Prefetch third-party releases before formula upgrades")?;
        }
        // A transient GHCR TLS failure during a mixed install otherwise
        // leaves a partially committed set of providers and consumers.
        // Retry only downloads, with one worker, before any keg is touched.
        if !core_releases.is_empty() {
            interrupted()?;
            status(
                self.brew(&["fetch", "--formula", "--retry"])
                    .env("HOMEBREW_DOWNLOAD_CONCURRENCY", "1")
                    .args(&core_releases),
            )
            .wrap_err("Prefetch Homebrew core releases before formula upgrades")?;
        }
        Ok(heads)
    }

    fn upgrade_remaining(
        &self,
        outdated: &[String],
        has_compatibility_llvm: bool,
        repair: impl FnOnce() -> Result<()>,
    ) -> Result<()> {
        let dependents = names(
            &command_text(self.brew(&["uses", "--installed", "--include-build", "--formula", "rust"]))
                .wrap_err("unable to identify installed Homebrew Rust dependents")?,
        )?;
        if let Some(formula) = outdated.iter().find(|formula| {
            dependents
                .iter()
                .any(|dependent| basename(dependent) == basename(formula))
        }) {
            interrupted()?;
            self.brew(&["linkage", "--test", "rust"])
                .envs([("LANG", "C"), ("LC_ALL", "C")])
                .output_checked_with(|output| {
                    if super::diagnostics::linkage_failed(output) { Err(()) } else { Ok(()) }
                })
                .wrap_err_with(|| format!(
                    "outdated formula directly depends on Homebrew Rust: {formula}. Repair Homebrew Rust before upgrading; Rustup PATH does not override Homebrew dependencies"
                ))?;
            let prefix = command_path(self.brew(&["--prefix", "rust"]))?;
            status(
                self.command(prefix.join("bin/rustc"))
                    .arg("--version")
                    .stdout(Stdio::null()),
            )
            .wrap_err_with(|| format!("Homebrew Rust cannot run; required by {formula}"))?;
        }
        // Homebrew considers an installed HEAD keg when checking whether the
        // simultaneously installed, current stable LLVM satisfies dependencies.
        // Its pin must therefore be suspended for the *remaining* formulae as
        // well as the ggml/llama provider pair. The exact stable pin is held
        // durably and restored on every exit path (including an interrupted
        // upgrade); a subsequent run recovers it before doing any other work.
        let prefix = command_path(self.brew(&["--prefix"]))?;
        let serial_heads: Vec<_> = self
            .prefetch_formulae(&prefix, outdated)?
            .into_iter()
            .filter(|f| {
                matches!(
                    *f,
                    "zsh" | "homebrew/core/zsh" | "miniupnpc" | "homebrew/core/miniupnpc"
                )
            })
            .collect();
        let z3 = outdated
            .iter()
            .map(String::as_str)
            .find(|f| self.rolling_z3_for_llvm && basename(f) == "z3");
        let suspended = llvm_pin::suspend_if_required(&prefix, has_compatibility_llvm)?;
        let mut attempted = false;
        let operation = (|| -> Result<()> {
            let others: Vec<_> = outdated
                .iter()
                .map(String::as_str)
                .filter(|f| !serial_heads.contains(f) && Some(*f) != z3)
                .collect();
            if outdated.len() > 1 && (z3.is_some() || !serial_heads.is_empty()) {
                self.preflight_remaining(&outdated.iter().map(String::as_str).collect::<Vec<_>>(), &[])?;
            }
            if let Some(z3) = z3 {
                let result = self.apply_formula_batch(
                    &prefix,
                    &[z3],
                    &[("HOMEBREW_NO_INSTALLED_DEPENDENTS_CHECK", "1")],
                    || attempted = true,
                );
                if attempted {
                    let recovery = self.restore_z3_runtime(&prefix);
                    if let (Err(upgrade), Err(repair)) = (&result, &recovery) {
                        bail!("{upgrade:#}; LLVM Z3 runtime repair failed: {repair:#}");
                    }
                    recovery?;
                }
                result?;
            }
            // Zsh races over Src/sigtmp.out. miniupnpc rewrites its header while compiling it.
            for formula in serial_heads {
                println!("Building {formula} HEAD with one make job");
                self.apply_formula_batch(&prefix, &[formula], &[("HOMEBREW_MAKE_JOBS", "1")], || attempted = true)?;
            }
            if !others.is_empty() {
                self.apply_formula_batch(&prefix, &others, &[], || attempted = true)?;
            }
            Ok(())
        })();
        let restored = suspended.map_or(Ok(()), llvm_pin::Suspension::restore);
        let recovery = restored.and_then(|()| {
            if attempted {
                interrupted()?;
                self.pins()?;
                // Brew may have installed a bottled consumer before another formula failed.
                repair()?;
            }
            Ok(())
        });
        match (operation, recovery) {
            (Err(operation), Err(recovery)) => Err(color_eyre::eyre::eyre!(
                "{operation:#}; post-upgrade recovery failed: {recovery:#}"
            )),
            (operation, recovery) => operation.and(recovery),
        }
    }

    fn finish_activation(&self, prefix: &Path) -> Result<()> {
        activation::finish(&self.state, prefix, |keg| {
            // Never ask brew link to choose the newest keg. An interrupted
            // installation can have a newer receipt but no installed formula.
            let ruby = r#"
                require "keg"
                path = Pathname(ARGV.fetch(0))
                keg = Keg.new(path)
                keg.lock do
                  linked = HOMEBREW_PREFIX/"var/homebrew/linked"/keg.name
                  abort "Homebrew selection changed" unless keg.optlinked? && !linked.exist? && !linked.symlink?
                  keg.link(overwrite: false)
                end
            "#;
            status(self.brew(&["ruby", "-e", ruby, "--"]).arg(keg))
        })
    }

    fn apply_formula_batch(
        &self,
        prefix: &Path,
        batch: &[&str],
        settings: &[(&str, &str)],
        on_start: impl FnOnce(),
    ) -> Result<()> {
        self.preflight_remaining(batch, settings)?;
        activation::prepare(&self.state, prefix, batch)?;
        on_start();
        let upgrade = status(
            self.brew(&["upgrade", "--formula", "--fetch-HEAD"])
                .args(batch)
                .envs(settings.iter().copied()),
        );
        let verify = self.finish_activation(prefix);
        match (upgrade, verify) {
            (Err(upgrade), Err(verify)) => bail!("{upgrade:#}; {verify:#}"),
            (upgrade, verify) => upgrade.and(verify),
        }
    }

    fn preflight_remaining(&self, outdated: &[&str], settings: &[(&str, &str)]) -> Result<()> {
        println!("\n== Check remaining formula upgrade requirements ==");
        let output = self
            .brew(&["upgrade", "--dry-run", "--formula", "--fetch-HEAD"])
            .args(outdated)
            .envs(settings.iter().copied())
            .output_checked_with(|_| Ok(()))?;
        io::stdout().write_all(&output.stdout)?;
        io::stderr().write_all(&output.stderr)?;
        ensure!(
            output.status.success(),
            "Remaining formula preflight failed before modifying installed formulae"
        );
        let plan = format!(
            "{}\n{}",
            String::from_utf8_lossy(&output.stdout),
            String::from_utf8_lossy(&output.stderr)
        );
        let allowed: Vec<_> = ["z3", "zvbi"]
            .into_iter()
            .filter(|&name| {
                outdated
                    .iter()
                    .any(|&f| f == name || f.strip_prefix("homebrew/core/") == Some(name))
            })
            .collect();
        check_managed_plan(&plan, &allowed, self.rolling_z3_for_llvm)
    }

    fn verify_no_missing_dependencies(&self) -> Result<()> {
        let missing = command_text(self.brew(&["missing"]))?;
        ensure!(missing.is_empty(), "Homebrew dependencies are missing:\n{missing}");
        Ok(())
    }

    fn verify_linkage(&self) -> Result<()> {
        super::diagnostics::audit_linkage(self.brew(&[])).wrap_err("Linkage check at the end of Homebrew maintenance")
    }

    fn verify_pair(&self, revision: &str) -> Result<Vec<PathBuf>> {
        self.verify_installed_pair(Some(revision))
    }

    fn verify_installed_pair(&self, expected: Option<&str>) -> Result<Vec<PathBuf>> {
        let mut target = expected.map(str::to_owned);
        let prefix = command_path(self.brew(&["--prefix"]))?;
        let mut active = Vec::with_capacity(PAIR.len());
        for formula in PAIR {
            let opt = command_path(self.brew(&["--prefix", formula]))?;
            ensure!(
                opt.symlink_metadata()?.is_symlink() && opt.is_dir(),
                "active {formula} opt link is missing or invalid: {}",
                opt.display()
            );
            let keg = opt.canonicalize()?;
            let cellar = command_path(self.brew(&["--cellar", formula]))?.canonicalize()?;
            ensure!(
                keg.parent() == Some(cellar.as_path()),
                "active {formula} points outside its Homebrew cellar: {}",
                keg.display()
            );
            let name = keg
                .file_name()
                .and_then(OsStr::to_str)
                .context("Invalid active keg name")?;
            let check_name = |revision: &str| -> Result<()> {
                ensure!(super::is_hex(revision, 40), "Expected a full target HEAD revision");
                let expected_keg = format!("HEAD-{}", &revision[..7]);
                ensure!(
                    name.split('_').next() == Some(expected_keg.as_str()),
                    "{formula} did not land on target snapshot"
                );
                Ok(())
            };
            if let Some(revision) = target.as_deref() {
                check_name(revision)?;
            }
            let receipt_path = keg.join("INSTALL_RECEIPT.json");
            let receipt: Receipt = crate::strict_json::decode(&super::read_json_bytes(&receipt_path, false)?)
                .wrap_err_with(|| format!("cannot read {formula} full revision from its receipt"))?;
            if target.is_none() {
                check_name(&receipt.source.scm_revision)?;
                target = Some(receipt.source.scm_revision.clone());
            }
            ensure!(
                receipt.source.spec == "head" && target.as_ref() == Some(&receipt.source.scm_revision),
                "{formula} full revision does not match target"
            );
            verify_keg_links(&prefix, formula, &keg)?;
            active.push(keg);
        }
        println!(
            "Both active receipts record full revision {}",
            target.context("No active pair")?
        );
        Ok(active)
    }

    fn verify_runtime(&self, active: &[PathBuf]) -> Result<()> {
        println!("\n== Verify matched runtime ==");
        const SYMBOL: &str = "ggml_backend_sched_set_copy_callback";
        ensure!(
            fs::read_to_string(active[0].join("include/ggml-backend.h"))?.contains(SYMBOL),
            "Missing ggml backend declaration {SYMBOL}"
        );
        let mut nm = self.command("nm");
        nm.arg("-gU").arg(active[0].join("lib/libggml-base.dylib"));
        ensure!(
            command_text(nm)?.lines().any(|line| line
                .split_whitespace()
                .next_back()
                .is_some_and(|symbol| symbol.trim_start_matches('_') == SYMBOL)),
            "Missing ggml backend symbol {SYMBOL}"
        );
        status(self.command(active[1].join("bin/llama-cli")).arg("--version"))?;
        let unified = active[1].join("bin/llama");
        if unified.try_exists()? {
            status(self.command(unified).arg("--version"))?;
        }
        Ok(())
    }
}

fn verify_keg_links(prefix: &Path, formula: &str, keg: &Path) -> Result<()> {
    let linked = prefix.join("var/homebrew/linked").join(formula);
    ensure!(
        linked.symlink_metadata()?.is_symlink() && linked.canonicalize()? == keg,
        "{formula} linked-keg record does not select {}",
        keg.display()
    );
    let bin = keg.join("bin");
    let entries = match fs::read_dir(&bin) {
        Ok(entries) => entries,
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).wrap_err_with(|| format!("Cannot inspect {}", bin.display()));
        }
    };
    for entry in entries {
        let entry = entry?;
        let source = entry.path();
        if source.is_dir() {
            continue;
        }
        let destination = prefix.join("bin").join(entry.file_name());
        ensure!(
            destination.symlink_metadata()?.is_symlink() && destination.canonicalize()? == source.canonicalize()?,
            "{} does not resolve to the exact active {formula} executable {}",
            destination.display(),
            source.display()
        );
    }
    Ok(())
}

fn managed_formula(name: &str) -> bool {
    name.eq_ignore_ascii_case("llvm")
        || name.starts_with("llvm@")
        || PAIR.contains(&name)
        || matches!(name, "llvm-head" | "topgrade" | "jpeg-xl" | "zvbi")
}

fn check_managed_plan(plan: &str, allowed: &[&str], rolling_z3_for_llvm: bool) -> Result<()> {
    for token in plan.split(|ch: char| !ch.is_ascii_alphanumeric() && !"@.+_/-".contains(ch)) {
        let name = basename(token);
        if (managed_formula(name) || (rolling_z3_for_llvm && name == "z3"))
            && !(allowed.contains(&name) && (token == name || token.strip_prefix("homebrew/core/") == Some(name)))
        {
            bail!("Homebrew preflight would modify protected formula {token} outside its managed update");
        }
    }
    Ok(())
}

#[test]
fn plans_respect_the_owner_of_implicit_dependencies() {
    for protected in [
        "llvm",
        "homebrew/core/llvm@22",
        "example/tools/llvm-head",
        "jpeg-xl",
        "z3",
        "zvbi",
        "topgrade",
        "ggml",
        "llama.cpp",
    ] {
        assert!(check_managed_plan(&format!("==> Would upgrade dependency:\n{protected} 1 -> 2"), &[], true).is_err());
    }
    assert!(
        check_managed_plan(
            "ggml HEAD-abc -> HEAD-def\nhomebrew/core/llama.cpp HEAD-abc -> HEAD-def",
            &PAIR,
            true
        )
        .is_ok()
    );
    assert!(check_managed_plan("third/tap/ggml", &PAIR, true).is_err());
    assert!(check_managed_plan("homebrew/core/zvbi 0.2.46 -> 0.2.47", &["zvbi"], true).is_ok());
    assert!(check_managed_plan("third/tap/zvbi", &["zvbi"], true).is_err());
    assert!(check_managed_plan("llama.cpp-tools --with-ggml jpeg-xl-helper", &[], true).is_ok());
}

fn overlaps(left: &[u8], right: &[u8]) -> bool {
    left == right
        || left.strip_prefix(right).is_some_and(|suffix| suffix.starts_with(b"/"))
        || right.strip_prefix(left).is_some_and(|suffix| suffix.starts_with(b"/"))
}

fn interrupted() -> Result<()> {
    ensure!(
        !ctrlc::interrupted() && DEFERRED_SIGNAL.load(Ordering::Relaxed) == 0,
        "HEAD-sync interrupted"
    );
    Ok(())
}

extern "C" fn defer_signal(signal: i32) {
    if DEFERRED_SIGNAL
        .compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed)
        .is_err()
    {
        return;
    }
    if let Some(pipe) = SIGNAL_PIPE.get() {
        let saved_errno = nix::errno::Errno::last_raw();
        let byte = 1_u8;
        // POSIX write is async-signal-safe; this pipe is nonblocking. A full
        // pipe already wakes the waiter, so EAGAIN needs no second notification.
        loop {
            let written = unsafe { nix::libc::write(pipe[1].as_raw_fd(), (&byte as *const u8).cast(), 1) };
            let error = nix::errno::Errno::last_raw();
            if written == 1 || (written == -1 && error == nix::libc::EAGAIN) {
                break;
            }
            if written == -1 && error == nix::libc::EINTR {
                continue;
            }
            SIGNAL_WAKE_ERROR.store(if written == -1 { error } else { nix::libc::EIO }, Ordering::Relaxed);
            break;
        }
        nix::errno::Errno::set_raw(saved_errno);
    }
}

fn signal_pipe() -> Result<&'static [OwnedFd; 2]> {
    if let Some(pipe) = SIGNAL_PIPE.get() {
        return Ok(pipe);
    }
    let (read, write) = nix::unistd::pipe().wrap_err("Could not create the HEAD-sync signal pipe")?;
    for descriptor in [&read, &write] {
        for (operation, flags) in [
            (nix::libc::F_SETFD, nix::libc::FD_CLOEXEC),
            (nix::libc::F_SETFL, nix::libc::O_NONBLOCK),
        ] {
            if unsafe { nix::libc::fcntl(descriptor.as_raw_fd(), operation, flags) } == -1 {
                return Err(io::Error::last_os_error()).wrap_err("Could not configure the HEAD-sync signal pipe");
            }
        }
    }
    if let Err(unused) = SIGNAL_PIPE.set([read, write]) {
        // Another initializer installed the shared pipe; close only our unused pair.
        drop(unused);
    }
    SIGNAL_PIPE.get().context("HEAD-sync signal pipe was not initialized")
}

fn drain_signal_pipe(pipe: &[OwnedFd; 2]) -> Result<()> {
    let mut bytes = [0_u8; 64];
    loop {
        let count = unsafe { nix::libc::read(pipe[0].as_raw_fd(), bytes.as_mut_ptr().cast(), bytes.len()) };
        if count > 0 {
            continue;
        }
        let error = io::Error::last_os_error();
        if count == -1 && error.kind() == io::ErrorKind::Interrupted {
            continue;
        }
        if count == -1 && error.kind() == io::ErrorKind::WouldBlock {
            return Ok(());
        }
        ensure!(count != 0, "HEAD-sync signal pipe closed unexpectedly");
        return Err(error).wrap_err("Could not read the HEAD-sync signal pipe");
    }
}

fn wait_for_pair_signal(pipe: &[OwnedFd; 2]) -> Result<()> {
    let mut descriptor = nix::libc::pollfd {
        fd: pipe[0].as_raw_fd(),
        events: nix::libc::POLLIN,
        revents: 0,
    };
    let ready = unsafe { nix::libc::poll(&mut descriptor, 1, 100) };
    if ready == -1 {
        let error = io::Error::last_os_error();
        if error.kind() == io::ErrorKind::Interrupted {
            return Ok(());
        }
        return Err(error).wrap_err("Could not wait for a HEAD-sync signal");
    }
    ensure!(
        descriptor.revents & (nix::libc::POLLERR | nix::libc::POLLHUP | nix::libc::POLLNVAL) == 0,
        "HEAD-sync signal pipe became unavailable"
    );
    if ready > 0 {
        drain_signal_pipe(pipe)?;
    }
    Ok(())
}

struct DeferredSignals(Vec<(Signal, SigAction)>);

impl DeferredSignals {
    fn install() -> Result<Self> {
        drain_signal_pipe(signal_pipe()?)?;
        SIGNAL_WAKE_ERROR.store(0, Ordering::Relaxed);
        DEFERRED_SIGNAL.store(0, Ordering::Relaxed);
        let mut guard = Self(Vec::new());
        let handler = SigAction::new(SigHandler::Handler(defer_signal), SaFlags::SA_RESTART, SigSet::empty());
        // Keep the lock until any running child exits and formula recovery finishes.
        for signal in [Signal::SIGINT, Signal::SIGTERM, Signal::SIGHUP] {
            guard.0.push((signal, unsafe { sigaction(signal, &handler) }?));
        }
        Ok(guard)
    }

    fn restore(&mut self) -> Result<()> {
        let mut result = Ok(());
        for (signal, previous) in self.0.drain(..).rev() {
            if let Err(error) = unsafe { sigaction(signal, &previous) } {
                result =
                    Err(error).wrap_err_with(|| format!("Could not restore HEAD-sync signal handler for {signal}"));
            }
        }
        result
    }
}

impl Drop for DeferredSignals {
    fn drop(&mut self) {
        if let Err(error) = self.restore() {
            eprintln!("{error:#}");
        }
    }
}

fn status(command: &mut Command) -> Result<()> {
    interrupted()?;
    command.status_checked()?;
    interrupted()
}

fn pair_upgrade_status(command: &mut Command) -> Result<()> {
    interrupted()?;
    let pipe = signal_pipe()?;
    let mut child = command.spawn_checked()?;
    let result = (|| {
        let pid = nix::unistd::Pid::from_raw(i32::try_from(child.id())?);
        let mut forwarded = false;
        let exit = loop {
            if let Some(exit) = child.try_wait()? {
                break exit;
            }
            if !forwarded {
                let deferred = DEFERRED_SIGNAL.load(Ordering::Relaxed);
                let signal = if deferred != 0 {
                    Some(Signal::try_from(deferred)?)
                } else if ctrlc::interrupted() {
                    Some(Signal::SIGINT)
                } else {
                    None
                };
                if let Some(signal) = signal {
                    // Signal only the coordinating Ruby process. Its trap lets
                    // the current builder finish, then rolls back before the
                    // next provider. Retain the outer lock until it exits.
                    forwarded = true;
                    if let Err(error) = nix::sys::signal::kill(pid, signal)
                        && error != nix::errno::Errno::ESRCH
                    {
                        return Err(error).wrap_err("Could not forward interruption to the provider transaction");
                    }
                }
            }
            wait_for_pair_signal(pipe)?;
        };
        let wake_error = SIGNAL_WAKE_ERROR.load(Ordering::Relaxed);
        if wake_error != 0 {
            return Err(io::Error::from_raw_os_error(wake_error))
                .wrap_err("Could not notify the provider waiter of an interruption");
        }
        if !exit.success() {
            return Err(TopgradeError::ProcessFailed(
                command.get_program().to_string_lossy().into_owned(),
                exit,
            ))
            .wrap_err("Synchronized provider transaction subprocess failed");
        }
        interrupted()
    })();
    match result {
        Ok(()) => Ok(()),
        Err(error) => match child.wait() {
            Ok(_) => Err(error),
            Err(wait) => bail!("{error:#}; could not wait for the provider transaction: {wait}"),
        },
    }
}

fn command_text(mut command: Command) -> Result<String> {
    interrupted()?;
    let output = command.output_checked()?;
    io::stderr().write_all(&output.stderr)?;
    interrupted()?;
    Ok(String::from_utf8(output.stdout)?.trim_end_matches('\n').to_owned())
}

fn command_path(command: Command) -> Result<PathBuf> {
    let output = command_text(command)?;
    let path = PathBuf::from(&output);
    ensure!(
        path.is_absolute() && !output.chars().any(char::is_control),
        "Expected one absolute path from Homebrew"
    );
    Ok(path)
}

fn basename(formula: &str) -> &str {
    formula.rsplit('/').next().unwrap_or(formula)
}

fn names(output: &str) -> Result<Vec<String>> {
    let mut seen = BTreeSet::new();
    let mut names = Vec::new();
    for name in output.lines().filter(|name| !name.is_empty()) {
        ensure!(
            name.split('/').all(|part| {
                part.starts_with(|ch: char| ch.is_ascii_alphanumeric())
                    && part
                        .bytes()
                        .all(|ch| ch.is_ascii_alphanumeric() || b"@+_.-".contains(&ch))
            }) && seen.insert(name),
            "Unexpected or duplicate Homebrew formula identifier"
        );
        names.push(name.to_owned());
    }
    Ok(names)
}

#[derive(Deserialize)]
struct Outdated {
    formulae: Vec<OutdatedFormula>,
    casks: Vec<serde_json::Value>,
}

#[derive(Deserialize)]
struct OutdatedFormula {
    name: String,
    pinned: bool,
    #[serde(default)]
    current_version: String,
    #[serde(default)]
    installed_versions: Vec<String>,
}

#[derive(Deserialize)]
struct HeadMetadata {
    name: String,
    active: String,
    revision: String,
    installed_stable: String,
    current_stable: String,
}

impl HeadMetadata {
    fn matches(&self, row: &OutdatedFormula) -> bool {
        self.name == row.name
            && !self.installed_stable.is_empty()
            && !self.current_stable.is_empty()
            && self.installed_stable != self.current_stable
            && row.installed_versions.contains(&self.active)
            && super::is_hex(&self.revision, 40)
            && head_revision(&self.active).is_some_and(|sha| self.revision.starts_with(sha))
    }
}

fn head_revision(version: &str) -> Option<&str> {
    let head = version.strip_prefix("HEAD-")?;
    let sha = match head.split_once('_') {
        Some((sha, suffix)) if suffix.bytes().all(|b| b.is_ascii_digit()) && suffix.parse::<u32>().is_ok() => sha,
        _ => head,
    };
    ((7..=40).contains(&sha.len()) && super::is_hex(sha, sha.len())).then_some(sha)
}

impl OutdatedFormula {
    fn needs_head_check(&self) -> bool {
        self.current_version == "HEAD"
            && !self.name.contains('/')
            && !managed_formula(&self.name)
            && self.installed_versions.iter().any(|v| head_revision(v).is_some())
    }

    fn git_head(&self) -> bool {
        !managed_formula(basename(&self.name))
            && (self.current_version == "HEAD" || head_revision(&self.current_version).is_some())
            && self.installed_versions.iter().any(|v| head_revision(v).is_some())
    }

    // A selected target isn't proof of an install. Compare a unique old keg
    // with the linked keg and its receipt, never with the next upstream tip.
    fn report_installed_change(&self, active: &str, revision: &str) {
        if let [before] = self.installed_versions.as_slice()
            && let Some(old) = head_revision(before)
            && let Some(after) = head_revision(active)
            && super::is_hex(revision, 40)
            && revision.starts_with(after)
            && !revision.starts_with(old)
        {
            crate::summary::verified(&self.name, before, active);
        }
    }

    fn moved_after_install(&self, prior: &Self, active: &str, revision: &str) -> bool {
        let (Some(before), Some(next), Some(staged)) = (
            head_revision(&prior.current_version),
            head_revision(&self.current_version),
            head_revision(active),
        ) else {
            return false;
        };
        // Only defer a new Git target. A changed formula revision, an
        // unmodified keg, a historical selection or a bare HEAD stays pending.
        let recipe = |s: &str| s.split_once('_').and_then(|(_, r)| r.parse::<u32>().ok());
        let same = |a: &str, b: &str| {
            use crate::revision::Revision;
            match (Revision::advertised(a), Revision::advertised(b)) {
                (Ok(left), Ok(right)) => left.matches(right) || right.matches(left),
                _ => false,
            }
        };
        self.name == prior.name
            && !same(before, next)
            && !same(next, revision)
            && recipe(active) == recipe(&self.current_version)
            && recipe(active) == recipe(&prior.current_version)
            && revision.starts_with(staged)
            && super::is_hex(revision, 40)
            && self.installed_versions.iter().any(|v| v == active)
            && !prior
                .installed_versions
                .iter()
                .filter_map(|v| head_revision(v))
                .any(|old| same(old, revision) || same(old, next))
    }
}

fn outdated_formulae(bytes: &[u8], reports_outdated: bool, candidates: &[&str]) -> Result<Vec<OutdatedFormula>> {
    let output: Outdated = crate::strict_json::decode(bytes)?;
    ensure!(output.casks.is_empty(), "Unexpected casks in formula-only scan");
    ensure!(
        reports_outdated != output.formulae.is_empty(),
        "Exit status disagrees with outdated results"
    );
    let mut remaining: BTreeSet<_> = candidates.iter().copied().collect();
    output
        .formulae
        .into_iter()
        .map(|row| {
            ensure!(
                !row.pinned && remaining.remove(row.name.as_str()),
                "Unexpected, newly pinned, or duplicate formula"
            );
            Ok(row)
        })
        .collect()
}

#[derive(Deserialize)]
struct Receipt {
    source: ReceiptSource,
}

#[derive(Deserialize)]
struct ReceiptSource {
    spec: String,
    scm_revision: String,
}

#[cfg(test)]
mod pair_link_tests {
    use super::*;
    use std::os::unix::fs::{PermissionsExt, symlink};

    #[test]
    fn matched_receipts_still_require_the_exact_linked_record_and_prefix_binary() -> Result<()> {
        let stage = tempfile::tempdir()?;
        let prefix = stage.path();
        let revision = "0123456789abcdef0123456789abcdef01234567";
        let keg = prefix.join("Cellar/llama.cpp/HEAD-0123456");
        let previous = prefix.join("Cellar/llama.cpp/HEAD-fedcba9");
        for path in [
            keg.join("bin"),
            previous.join("bin"),
            prefix.join("bin"),
            prefix.join("opt"),
            prefix.join("var/homebrew/linked"),
        ] {
            fs::create_dir_all(path)?;
        }
        for formula in PAIR {
            let current = prefix.join("Cellar").join(formula).join("HEAD-0123456");
            fs::create_dir_all(&current)?;
            fs::write(
                current.join("INSTALL_RECEIPT.json"),
                format!(r#"{{"source":{{"spec":"head","scm_revision":"{revision}"}}}}"#),
            )?;
            symlink(&current, prefix.join("opt").join(formula))?;
        }
        symlink(
            prefix.join("Cellar/ggml/HEAD-0123456"),
            prefix.join("var/homebrew/linked/ggml"),
        )?;
        let brew = prefix.join("brew");
        fs::write(
            &brew,
            concat!(
                "#!/bin/sh\nprefix=${0%/brew}\n",
                "case \"$1:$2\" in\n",
                "  --prefix:) printf '%s\\n' \"$prefix\";;\n",
                "  --prefix:*) printf '%s\\n' \"$prefix/opt/$2\";;\n",
                "  --cellar:*) printf '%s\\n' \"$prefix/Cellar/$2\";;\n",
                "  *) exit 2;;\nesac\n",
            ),
        )?;
        fs::set_permissions(&brew, fs::Permissions::from_mode(0o700))?;
        let headsync = Headsync {
            brew,
            state: prefix.join("state"),
            git_config_index: None,
            rolling_z3_for_llvm: false,
        };
        fs::write(keg.join("bin/llama-cli"), "current")?;
        fs::write(previous.join("bin/llama-cli"), "previous")?;
        let linked = prefix.join("var/homebrew/linked/llama.cpp");
        let binary = prefix.join("bin/llama-cli");

        assert!(headsync.verify_pair(revision).is_err());
        symlink(&previous, &linked)?;
        symlink(previous.join("bin/llama-cli"), &binary)?;
        assert!(headsync.verify_pair(revision).is_err());
        fs::remove_file(&linked)?;
        symlink(&keg, &linked)?;
        assert!(headsync.verify_pair(revision).is_err());
        fs::remove_file(&binary)?;
        symlink(keg.join("bin/llama-cli"), &binary)?;
        headsync.verify_pair(revision)?;
        headsync.verify_installed_pair(None)?;
        fs::write(
            keg.join("INSTALL_RECEIPT.json"),
            r#"{"source":{"spec":"head","scm_revision":"0123456000000000000000000000000000000000"}}"#,
        )?;
        assert!(headsync.verify_installed_pair(None).is_err());
        Ok(())
    }
}
