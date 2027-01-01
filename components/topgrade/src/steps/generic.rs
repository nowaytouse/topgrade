use color_eyre::eyre::Context;
use color_eyre::eyre::Result;
use color_eyre::eyre::{OptionExt, bail, eyre};
#[cfg(unix)]
use etcetera::BaseStrategy;
use itertools::Itertools;
use jetbrains_toolbox_updater::{FindError, find_jetbrains_toolbox, update_jetbrains_toolbox};
use regex::bytes::Regex;
use rust_i18n::t;
use semver::Version;
use serde::Deserialize;
use std::collections::{BTreeMap, HashSet};
use std::env;
use std::ffi::{OsStr, OsString};
#[cfg(unix)]
use std::fs::remove_dir_all;
use std::iter::once;
use std::path::{Path, PathBuf};
use std::sync::LazyLock;
use std::{fs, io::Write};
use studio_core::input::portable_component as is_safe_obsolete_extension_name;
use sysinfo::{ProcessRefreshKind, RefreshKind, System, UpdateKind};
#[cfg(test)]
use tempfile::tempdir;
use tempfile::tempfile_in;
use tracing::{debug, error, warn};

use crate::HOME_DIR;
#[cfg(unix)]
use crate::XDG_DIRS;
use crate::command::{CommandExt, Utf8Output};
use crate::config::SkillsPackageManager;
use crate::execution_context::{ExecutionContext, RunType};
use crate::executor::ExecutorOutput;
use crate::output_changed_message;
use crate::step::Step;
use crate::sudo::SudoExecuteOpts;
use crate::terminal::{print_info, print_separator, shell};
use crate::utils::{
    PathExt, check_is_python_2_or_shim, is_installed_via_homebrew, require, require_one, require_option, which,
};
use crate::{
    error::{PartialStep, SkipStep, StepFailed, TopgradeError},
    terminal::print_warning,
};

#[cfg(target_os = "macos")]
mod cargo_linkage;
mod cargo_output;
mod cursor_output;
mod editor_update;

#[cfg(target_os = "linux")]
pub static IS_WSL: LazyLock<bool> = LazyLock::new(|| {
    let output = std::fs::read_to_string("/proc/version").unwrap_or_default();
    debug!("Proc version output: {}", output);
    output.to_lowercase().contains("microsoft")
});

#[cfg(not(target_os = "linux"))]
pub static IS_WSL: LazyLock<bool> = LazyLock::new(|| false);

pub fn run_cargo_update(ctx: &ExecutionContext) -> Result<()> {
    let cargo_dir = env::var_os("CARGO_HOME")
        .map_or_else(|| HOME_DIR.join(".cargo"), PathBuf::from)
        .require()?;
    let cargo = require("cargo").or_else(|_| {
        require_option(
            cargo_dir.join("bin/cargo").if_exists(),
            String::from("No cargo detected"),
        )
    })?;

    let toml_file = cargo_dir.join(".crates.toml").require()?;

    if fs::metadata(&toml_file)?.len() == 0 {
        return Err(SkipStep(format!("{} exists but is empty", toml_file.display())).into());
    }

    print_separator("Cargo");
    let cargo_update = require("cargo-install-update")
        .ok()
        .or_else(|| cargo_dir.join("bin/cargo-install-update").if_exists());

    let Some(cargo_update) = cargo_update else {
        let message = String::from(
            "cargo-update isn't installed so Topgrade can't upgrade cargo packages.\nInstall cargo-update by running `cargo install cargo-update`",
        );
        print_warning(&message);
        return Err(SkipStep(message).into());
    };

    #[cfg(target_os = "macos")]
    cargo_linkage::repair(ctx, &cargo, &cargo_dir, &cargo_update)?;
    #[cfg(not(target_os = "macos"))]
    let _ = cargo;

    let mut command = ctx.execute(cargo_update);
    #[cfg(target_os = "macos")]
    command.env("LIBGIT2_NO_PKG_CONFIG", "1");
    command
        .args(["install-update", "--all"])
        .arg_if(ctx.config().cargo_update_git(), "--git")
        .arg_if(ctx.config().cargo_update_quiet(), "--quiet")
        .arg_if(ctx.config().cargo_update_locked(), "--locked");
    if ctx.config().cargo_update_git() && !ctx.config().cargo_update_quiet() {
        cargo_output::run(&mut command)?;
    } else {
        command.status_checked()?;
    }

    if ctx.config().cleanup() {
        let cargo_cache = require("cargo-cache")
            .ok()
            .or_else(|| cargo_dir.join("bin/cargo-cache").if_exists());
        if let Some(e) = cargo_cache {
            ctx.execute(e).args(["-a"]).status_checked()?;
        } else {
            let message = String::from(
                "cargo-cache isn't installed so Topgrade can't cleanup cargo packages.\nInstall cargo-cache by running `cargo install cargo-cache`",
            );
            print_warning(message);
        }
    }

    Ok(())
}

pub fn run_flutter_upgrade(ctx: &ExecutionContext) -> Result<()> {
    let flutter = require("flutter")?;

    print_separator("Flutter");

    ctx.execute(flutter)
        .arg("upgrade")
        .arg_if(ctx.config().flutter_force(), "--force")
        .status_checked()
}

pub fn run_gem(ctx: &ExecutionContext) -> Result<()> {
    let gem = require("gem")?;
    HOME_DIR.join(".gem").require()?;

    print_separator("Gems");

    if env::var_os("RBENV_SHELL").is_some() {
        debug!("Detected rbenv. Avoiding --user-install");
    }

    ctx.execute(gem)
        .arg("update")
        .arg_if(env::var_os("RBENV_SHELL").is_none(), "--user-install")
        .status_checked()
}

pub fn run_rubygems(ctx: &ExecutionContext) -> Result<()> {
    HOME_DIR.join(".gem").require()?;
    let gem = require("gem")?;

    if is_installed_via_homebrew(&gem) {
        return Err(SkipStep("RubyGems is managed by Homebrew".to_string()).into());
    }

    let gem_path_str = gem.display().to_string();
    if gem_path_str.contains("asdf")
        || gem_path_str.contains("mise")
        || gem_path_str.contains(".rbenv")
        || gem_path_str.contains(".rvm")
        || gem_path_str.contains(".rubies")
    {
        print_separator("RubyGems");
        ctx.execute(gem).args(["update", "--system"]).status_checked()?;
    } else if cfg!(target_os = "macos") && (gem.starts_with("/usr/bin") || gem.starts_with("/System")) {
        return Err(SkipStep("RubyGems is managed by the operating system".to_string()).into());
    } else if !Path::new("/usr/lib/ruby/vendor_ruby/rubygems/defaults/operating_system.rb").exists() {
        let sudo = ctx.require_sudo()?;
        print_separator("RubyGems");
        sudo.execute_opts(ctx, &gem, SudoExecuteOpts::new().preserve_env().set_home())?
            .args(["update", "--system"])
            .status_checked()?;
    } else {
        return Err(SkipStep("Rubygems is managed by the operating system".to_string()).into());
    }

    Ok(())
}

pub fn run_haxelib_update(ctx: &ExecutionContext) -> Result<()> {
    let haxelib = require("haxelib")?;

    let haxelib_dir = PathBuf::from(
        std::str::from_utf8(&ctx.execute(&haxelib).always().arg("config").output_checked()?.stdout)?.trim(),
    )
    .require()?;

    let directory_writable = tempfile_in(&haxelib_dir).is_ok();
    debug!("{:?} writable: {}", haxelib_dir, directory_writable);

    print_separator("haxelib");

    let mut command = if directory_writable {
        ctx.execute(&haxelib)
    } else {
        let sudo = ctx.require_sudo()?;
        sudo.execute(ctx, &haxelib)?
    };

    command.arg("update").status_checked()
}

pub fn run_getnf_update(ctx: &ExecutionContext) -> Result<()> {
    let getnf = require("getnf")?;

    print_separator("getnf");

    ctx.execute(getnf).args(["-U"]).status_checked()
}

pub fn run_sheldon(ctx: &ExecutionContext) -> Result<()> {
    let sheldon = require("sheldon")?;

    print_separator("Sheldon");

    ctx.execute(sheldon)
        .arg_if(ctx.config().sheldon_quiet(), "--quiet")
        .arg_if(ctx.config().sheldon_verbose(), "--verbose")
        .arg_if(ctx.config().yes(Step::Sheldon), "--non-interactive")
        .args(["lock", "--update"])
        .status_checked()?;
    Ok(())
}

pub fn run_fossil(ctx: &ExecutionContext) -> Result<()> {
    let fossil = require("fossil")?;

    print_separator("Fossil");

    ctx.execute(fossil).args(["all", "sync"]).status_checked()
}

pub fn run_micro(ctx: &ExecutionContext) -> Result<()> {
    let micro = require("micro")?;

    print_separator("micro");

    let stdout = ctx
        .execute(micro)
        .args(["-plugin", "update"])
        .output_checked_utf8()?
        .stdout;
    std::io::stdout().write_all(stdout.as_bytes())?;

    if stdout.contains("Nothing to install / update") || stdout.contains("One or more plugins installed") {
        Ok(())
    } else {
        Err(eyre!("micro output does not indicate success: {}", stdout))
    }
}

#[cfg(not(any(
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
enum Apm {
    AtomPackageManager(PathBuf),
    Other,
}

#[cfg(not(any(
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
impl Apm {
    fn atom_package_manager(self) -> Result<PathBuf> {
        match self {
            Self::AtomPackageManager(apm) => Ok(apm),
            Self::Other => {
                Err(SkipStep(t!("Command `apm` does not appear to be the Atom Package Manager").to_string()).into())
            }
        }
    }

    fn get(ctx: &ExecutionContext) -> Result<Self> {
        let apm = require("apm")?;
        let output = ctx.execute(&apm).always().arg("--help").output_checked_utf8()?;

        if output
            .stdout
            .split(|character: char| !character.is_alphanumeric())
            .any(|word| word.eq_ignore_ascii_case("atom"))
        {
            debug!("Detected `apm` as Atom Package Manager");
            Ok(Self::AtomPackageManager(apm))
        } else {
            debug!("Detected `apm` as another package manager");
            Ok(Self::Other)
        }
    }
}

#[cfg(not(any(
    target_os = "freebsd",
    target_os = "openbsd",
    target_os = "netbsd",
    target_os = "dragonfly"
)))]
pub fn run_apm(ctx: &ExecutionContext) -> Result<()> {
    let apm = Apm::get(ctx)?.atom_package_manager()?;

    print_separator("Atom Package Manager");

    ctx.execute(apm).args(["upgrade", "--confirm=false"]).status_checked()
}

enum Aqua {
    JetBrainsAqua(PathBuf),
    AquaCLI(PathBuf),
}

impl Aqua {
    fn aqua_cli(self) -> Result<PathBuf> {
        match self {
            Aqua::AquaCLI(aqua) => Ok(aqua),
            Aqua::JetBrainsAqua(_) => {
                Err(SkipStep("Command `aqua` probably points to JetBrains Aqua".to_string()).into())
            }
        }
    }

    fn jetbrains_aqua(self) -> Result<PathBuf> {
        match self {
            Aqua::JetBrainsAqua(path) => Ok(path),
            Aqua::AquaCLI(_) => Err(SkipStep("Command `aqua` probably points to Aqua CLI".to_string()).into()),
        }
    }

    fn get(ctx: &ExecutionContext) -> Result<Self> {
        let aqua = require("aqua")?;

        // Check if `aqua --help` mentions "aqua". JetBrains Aqua does not, Aqua CLI does.
        let output = ctx.execute(&aqua).always().arg("--help").output_checked()?;

        if String::from_utf8(output.stdout)?.contains("aqua") {
            debug!("Detected `aqua` as Aqua CLI");
            Ok(Self::AquaCLI(aqua))
        } else {
            debug!("Detected `aqua` as JetBrains Aqua");
            Ok(Self::JetBrainsAqua(aqua))
        }
    }
}

pub fn run_aqua(ctx: &ExecutionContext) -> Result<()> {
    let aqua = Aqua::get(ctx)?.aqua_cli()?;

    print_separator("Aqua");

    ctx.execute(&aqua).arg("update-aqua").status_checked()?;

    // Don't run plain `aqua update` because it uses the current directory by default.
    if let Ok(path) = env::var("AQUA_GLOBAL_CONFIG") {
        ctx.execute(&aqua)
            .args(["update", "--config", &path])
            .status_checked()?;
    }

    Ok(())
}

pub fn run_rustup(ctx: &ExecutionContext) -> Result<()> {
    let rustup = require("rustup")?;

    print_separator("rustup");

    ctx.execute(rustup)
        .arg("update")
        .args(ctx.config().rustup_channels())
        .status_checked()
}

pub fn run_rye(ctx: &ExecutionContext) -> Result<()> {
    let rye = require("rye")?;

    print_separator("Rye");
    ctx.execute(rye).args(["self", "update"]).status_checked()
}

pub fn run_elan(ctx: &ExecutionContext) -> Result<()> {
    let elan = require("elan")?;

    print_separator("elan");

    let version_output = ctx.execute(&elan).always().arg("--version").output_checked_utf8()?;
    let version_string = version_output.stdout.split_whitespace().nth(1).ok_or_else(|| {
        eyre!(output_changed_message!(
            "elan --version",
            "Expected version after 'elan '"
        ))
    })?;
    let version = Version::parse(version_string)
        .wrap_err_with(|| output_changed_message!("elan --version", "Invalid version"))?;
    debug!("Detected elan version as: {}", version);

    let disabled_error_msg = "self-update is disabled";
    let executor_output = ctx.execute(&elan).args(["self", "update"]).output()?;
    match executor_output {
        ExecutorOutput::Wet(command_output) => {
            if command_output.status.success() {
                // Flush the captured output
                std::io::stdout().lock().write_all(&command_output.stdout)?;
                std::io::stderr().lock().write_all(&command_output.stderr)?;
            } else {
                let stderr_as_str = std::str::from_utf8(&command_output.stderr)
                    .wrap_err_with(|| output_changed_message!("elan self update", "output is non-UTF-8"))?;
                if stderr_as_str.contains(disabled_error_msg) {
                    // `elan` is externally managed, we cannot do the update. Users
                    // won't see any error message because Topgrade captures them
                    // all.
                } else {
                    // `elan` is NOT externally managed, `elan self update` can
                    // be performed, but the invocation failed, so we report the
                    // error to the user and error out.
                    std::io::stdout().lock().write_all(&command_output.stdout)?;
                    std::io::stderr().lock().write_all(&command_output.stderr)?;

                    return Err(StepFailed.into());
                }
            }
        }
        ExecutorOutput::Dry => { /* nothing needed because in a dry run */ }
    }

    // In elan 4.0.0, `elan update` was removed, as toolchains are now updated automatically
    if version < Version::new(4, 0, 0) {
        ctx.execute(&elan).arg("update").status_checked()?;
    }

    Ok(())
}

pub fn run_juliaup(ctx: &ExecutionContext) -> Result<()> {
    let juliaup = require("juliaup")?;

    print_separator("juliaup");

    if juliaup.canonicalize().is_ok_and(|p| p.is_descendant_of(&HOME_DIR)) {
        ctx.execute(&juliaup).args(["self", "update"]).status_checked()?;
    }

    ctx.execute(&juliaup).arg("update").status_checked()?;

    if ctx.config().cleanup() {
        ctx.execute(&juliaup).arg("gc").status_checked()?;
    }

    Ok(())
}

pub fn run_choosenim(ctx: &ExecutionContext) -> Result<()> {
    let choosenim = require("choosenim")?;

    print_separator("choosenim");

    ctx.execute(&choosenim).args(["update", "self"]).status_checked()?;
    ctx.execute(&choosenim).args(["update", "stable"]).status_checked()
}

pub fn run_krew_upgrade(ctx: &ExecutionContext) -> Result<()> {
    let krew = require("kubectl-krew")?;

    print_separator("Krew");

    ctx.execute(krew).args(["upgrade"]).status_checked()
}

mod gcloud;

pub fn run_gcloud_components_update(ctx: &ExecutionContext) -> Result<()> {
    gcloud::update(ctx.run_type())
}

pub fn run_jetpack(ctx: &ExecutionContext) -> Result<()> {
    let jetpack = require("jetpack")?;

    print_separator("Jetpack");

    ctx.execute(jetpack).args(["global", "update"]).status_checked()
}

pub fn run_rtcl(ctx: &ExecutionContext) -> Result<()> {
    let rupdate = require("rupdate")?;

    print_separator("rtcl");

    ctx.execute(rupdate).status_checked()
}

pub fn run_opam_update(ctx: &ExecutionContext) -> Result<()> {
    let opam = require("opam")?;

    print_separator("OCaml Package Manager");

    ctx.execute(&opam).arg("update").status_checked()?;

    ctx.execute(&opam)
        .arg("upgrade")
        .arg_if(ctx.config().yes(Step::Opam), "--yes")
        .status_checked()?;

    if ctx.config().cleanup() {
        ctx.execute(&opam).arg("clean").status_checked()?;
    }

    Ok(())
}

pub fn run_vcpkg_update(ctx: &ExecutionContext) -> Result<()> {
    let vcpkg = require("vcpkg")?;
    print_separator("vcpkg");

    #[cfg(unix)]
    let is_root_install = !&vcpkg.starts_with("/home");

    #[cfg(not(unix))]
    let is_root_install = false;

    let mut command = if is_root_install {
        let sudo = ctx.require_sudo()?;
        sudo.execute(ctx, &vcpkg)?
    } else {
        ctx.execute(&vcpkg)
    };

    command.args(["upgrade", "--no-dry-run"]).status_checked()
}

enum VSCodeVariant {
    Antigravity,
    AntigravityIde,
    Code,
    CodeInsiders,
    Codium,
    CodiumInsiders,
    Cursor,
    Windsurf,
}

impl VSCodeVariant {
    fn name(&self) -> &'static str {
        match self {
            VSCodeVariant::Antigravity => "Antigravity",
            VSCodeVariant::AntigravityIde => "Antigravity IDE",
            VSCodeVariant::Code => "VSCode",
            VSCodeVariant::CodeInsiders => "VSCode Insiders",
            VSCodeVariant::Codium => "VSCodium",
            VSCodeVariant::CodiumInsiders => "VSCodium Insiders",
            VSCodeVariant::Cursor => "Cursor",
            VSCodeVariant::Windsurf => "Windsurf",
        }
    }

    fn bin_name(&self) -> &'static str {
        match self {
            VSCodeVariant::Antigravity => "antigravity",
            VSCodeVariant::AntigravityIde => "antigravity-ide",
            VSCodeVariant::Code => "code",
            VSCodeVariant::CodeInsiders => "code-insiders",
            VSCodeVariant::Codium => "codium",
            VSCodeVariant::CodiumInsiders => "codium-insiders",
            VSCodeVariant::Cursor => "cursor",
            VSCodeVariant::Windsurf => "windsurf",
        }
    }

    fn display_name(&self) -> &'static str {
        match self {
            VSCodeVariant::Antigravity => "Antigravity extensions",
            VSCodeVariant::AntigravityIde => "Antigravity IDE extensions",
            VSCodeVariant::Code => "Visual Studio Code extensions",
            VSCodeVariant::CodeInsiders => "Visual Studio Code Insiders extensions",
            VSCodeVariant::Codium => "VSCodium extensions",
            VSCodeVariant::CodiumInsiders => "VSCodium Insiders extensions",
            VSCodeVariant::Cursor => "Cursor extensions",
            VSCodeVariant::Windsurf => "Windsurf extensions",
        }
    }

    fn supports_profiles(&self) -> bool {
        match self {
            VSCodeVariant::Antigravity
            | VSCodeVariant::AntigravityIde
            | VSCodeVariant::Code
            | VSCodeVariant::CodeInsiders
            | VSCodeVariant::Cursor => true,
            VSCodeVariant::Codium | VSCodeVariant::CodiumInsiders | VSCodeVariant::Windsurf => false,
        }
    }

    fn requires_hub_check(&self) -> bool {
        matches!(self, VSCodeVariant::Antigravity)
    }

    fn extensions_root(&self, home_dir: &Path, configured_root: Option<&OsStr>) -> PathBuf {
        if let Some(configured_root) = configured_root.filter(|root| !root.is_empty()) {
            return PathBuf::from(configured_root);
        }

        let directory = match self {
            VSCodeVariant::Antigravity => ".antigravity",
            VSCodeVariant::AntigravityIde => ".antigravity-ide",
            VSCodeVariant::Code => ".vscode",
            VSCodeVariant::CodeInsiders => ".vscode-insiders",
            VSCodeVariant::Codium => ".vscode-oss",
            VSCodeVariant::CodiumInsiders => ".vscodium-insiders",
            VSCodeVariant::Cursor => ".cursor",
            VSCodeVariant::Windsurf => ".windsurf",
        };

        home_dir.join(directory).join("extensions")
    }

    fn process_names(&self) -> &'static [&'static str] {
        match self {
            VSCodeVariant::Antigravity => &["antigravity", "Antigravity"],
            VSCodeVariant::AntigravityIde => &["antigravity-ide", "Antigravity IDE"],
            VSCodeVariant::Code => &["code", "Code"],
            VSCodeVariant::CodeInsiders => &["code-insiders", "Code - Insiders"],
            VSCodeVariant::Codium => &["codium", "VSCodium"],
            VSCodeVariant::CodiumInsiders => &["codium-insiders", "VSCodium - Insiders", "VSCodiumInsiders"],
            VSCodeVariant::Cursor => &["cursor", "Cursor"],
            VSCodeVariant::Windsurf => &["windsurf", "Windsurf"],
        }
    }

    fn app_bundle_name(&self) -> &'static str {
        match self {
            VSCodeVariant::Antigravity => "Antigravity.app",
            VSCodeVariant::AntigravityIde => "Antigravity IDE.app",
            VSCodeVariant::Code => "Visual Studio Code.app",
            VSCodeVariant::CodeInsiders => "Visual Studio Code - Insiders.app",
            VSCodeVariant::Codium => "VSCodium.app",
            VSCodeVariant::CodiumInsiders => "VSCodium - Insiders.app",
            VSCodeVariant::Cursor => "Cursor.app",
            VSCodeVariant::Windsurf => "Windsurf.app",
        }
    }

    fn matches_process(&self, process_name: &OsStr, executable: Option<&Path>) -> bool {
        let matches_name = |name: &OsStr| {
            let name = name.to_string_lossy();
            let name = name.strip_suffix(".exe").unwrap_or(&name);
            self.process_names()
                .iter()
                .any(|expected| name.eq_ignore_ascii_case(expected))
        };

        matches_name(process_name)
            || executable.is_some_and(|path| {
                path.file_stem().is_some_and(matches_name)
                    || path.components().any(|component| {
                        component
                            .as_os_str()
                            .to_string_lossy()
                            .eq_ignore_ascii_case(self.app_bundle_name())
                    })
            })
    }

    fn is_running(&self) -> Result<bool> {
        let system = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing().with_exe(UpdateKind::Always)),
        )
        .wrap_err_with(|| format!("Failed to inspect running {} processes", self.name()))?;

        Ok(system
            .processes()
            .values()
            .any(|process| self.matches_process(process.name(), process.exe())))
    }
}

/// Whether `bin` belongs to the Antigravity 2.0 app, which ships under the same `antigravity`
/// name as the VSCode-based IDE. Its marker sits at `<root>/resources/app.asar` (the standard
/// Electron layout; measured on the Linux 2.26.0 tarball) and at
/// `<App>.app/Contents/Resources/app.asar` in a macOS bundle.
///
/// `app.asar` positively identifies the Electron hub; VSCode-based installs
/// (`resources/app/out/cli.js`) and anything unrecognized must keep running, so this check only
/// ever skips on the hub marker.
///
/// Consequence: a hub reached through a wrapper script outside its install tree is not
/// recognized, and its `--version` still opens the GUI. Closing that gap means resolving wrapper
/// targets, which is what skips the wrapper-launched VSCode IDE installs this check exists to keep
/// updating.
fn is_antigravity_hub(bin: &Path) -> bool {
    let bin = fs::canonicalize(bin).unwrap_or_else(|_| bin.to_path_buf());
    bin.ancestors().any(|dir| {
        dir.join("resources").join("app.asar").is_file()
            || dir.join("Contents").join("Resources").join("app.asar").is_file()
    })
}

fn cleanup_obsolete_extensions(extension_root: &Path, dry_run: bool) -> Result<()> {
    let obsolete_path = extension_root.join(".obsolete");
    studio_core::input::regular_directory_if_present(extension_root)?;
    let list = match studio_core::input::open(&obsolete_path, INVENTORY_LIMIT, studio_core::input::Access::Snapshot) {
        Ok(obsolete) => obsolete,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => {
            return Err(error).wrap_err(format!("Failed to read {}", obsolete_path.display()));
        }
    };
    let stamp = list.metadata()?;
    let bytes = studio_core::input::read_snapshot(&list, INVENTORY_LIMIT)?;
    let obsolete: BTreeMap<String, bool> =
        crate::strict_json::decode(&bytes).wrap_err_with(|| format!("Failed to parse {}", obsolete_path.display()))?;

    // A retained extension must not also be marked for deletion by a
    // case variant of its name on a case-insensitive file system.
    let mut names = HashSet::new();
    if !obsolete.keys().all(|key| names.insert(key.to_lowercase())) {
        bail!("Ambiguous extension names in {}", obsolete_path.display());
    }

    for (extension, should_remove) in &obsolete {
        crate::ctrlc::check()?;
        if !should_remove {
            continue;
        }

        if !is_safe_obsolete_extension_name(extension) {
            warn!(
                extension,
                "Ignoring unsafe extension name in {}",
                obsolete_path.display()
            );
            continue;
        }

        let extension_path = extension_root.join(extension);
        let metadata = match fs::symlink_metadata(&extension_path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(error).wrap_err(format!("Failed to inspect {}", extension_path.display()));
            }
        };

        if crate::input::is_link(&metadata) {
            warn!(
                path = %extension_path.display(),
                "Ignoring obsolete extension path because it is a symbolic link"
            );
            continue;
        }
        if !metadata.is_dir() {
            warn!(
                path = %extension_path.display(),
                "Ignoring obsolete extension path because it is not a directory"
            );
            continue;
        }

        let path = extension_path.display().to_string();
        if dry_run {
            print_info(t!("Would remove obsolete extension directory: {path}", path = path));
        } else {
            studio_core::input::check_directory(extension_root)?;
            if !studio_core::input::unchanged(&stamp, &obsolete_path.symlink_metadata()?)? {
                bail!("Extension cleanup list changed during the operation");
            }
            fs::remove_dir_all(&extension_path)
                .wrap_err_with(|| format!("Failed to remove {}", extension_path.display()))?;
            print_info(t!("Removed obsolete extension directory: {path}", path = path));
        }
    }

    Ok(())
}

/// Runs extension updates for VSCode-compatible editors (VSCode, VSCode Insiders, VSCodium,
/// VSCodium Insiders, Cursor, Windsurf, Antigravity, Antigravity IDE), as the process is the same
/// for all.
fn run_vscode_compatible(variant: VSCodeVariant, ctx: &ExecutionContext) -> Result<()> {
    // Calling VSCode/VSCodium in WSL may install a server instead of updating extensions (https://github.com/topgrade-rs/topgrade/issues/594#issuecomment-1782157367)
    if *IS_WSL {
        return Err(SkipStep(String::from("Should not run in WSL")).into());
    }

    let name = variant.name();
    let bin_name = variant.bin_name();
    let bin = require(bin_name)?;

    // `--version` on the Antigravity 2.0 app opens its GUI and blocks until the window closes or
    // the process is interrupted; with no display it exits 1 with `Missing X server or $DISPLAY`.
    if variant.requires_hub_check() && is_antigravity_hub(&bin) {
        return Err(SkipStep(
            t!(
                "The antigravity binary at {path} is the Antigravity 2.0 app, which has no extensions",
                path = bin.display()
            )
            .to_string(),
        )
        .into());
    }

    // Some launchers (e.g. Snap) select the app by argv[0]. Check the
    // resolved target throughout, but execute via the original alias.
    let launcher = studio_core::input::SelectedFile::program(&bin.canonicalize()?)?;
    launcher.check(&bin)?;
    // VSCode has an update command only since version 1.86 ("January 2024" update); disable the update for prior versions
    //
    // The output of `code --version` has two possible formats:
    // 1. 3 lines: version, git commit, instruction set. We parse only the first one
    //    This is confirmed on an install from the apt repository
    // 2. 1 line: 'bin-name 1.2.3 (commit 123abc)', example: `code-insiders 1.106.0 (commit 48cdf17f0e856e1daca2ad2747814085a2453df0)`
    //    See https://github.com/topgrade-rs/topgrade/issues/1605, confirmed from Microsoft website
    //    The bin-name can also be `code` on `code-insiders`.
    // This should apply to VSCodium as well.

    let ExecutorOutput::Wet(output) = ctx
        .execute(&bin)
        .always()
        .arg("--version")
        .bounded_output(std::time::Duration::from_secs(60))?
    else {
        bail!("Missing version probe for {name}");
    };
    if !output.status.success() {
        return Err(TopgradeError::ProcessFailed(format!("{bin_name} --version"), output.status).into());
    }
    let version_output = Utf8Output::try_from(output)?;

    debug!("{}", studio_core::diagnostics::text(&version_output.stdout));

    let line = version_output.stdout.lines().next().ok_or_else(|| {
        eyre!(output_changed_message!(
            &format!("{bin_name} --version"),
            "No first line"
        ))
    })?;

    let mut fields = line.split_whitespace();
    let version_string = match fields.next() {
        Some(prefix) if prefix == bin_name || prefix == "code" => fields.next().ok_or_else(|| {
            eyre!(output_changed_message!(
                &format!("{bin_name} --version"),
                format!("No version after '{prefix}'")
            ))
        })?,
        _ => line,
    };
    // VSCodium can pad numeric fields. Keep a single zero, but do not
    // turn an empty field into a valid version.
    let version_string = version_string
        .strip_suffix("-insider")
        .unwrap_or(version_string)
        .split('.')
        .map(|s| match s.trim_start_matches('0') {
            "" if !s.is_empty() => "0",
            number => number,
        })
        .join(".");

    let version = Version::parse(&version_string)
        // Raise any errors in parsing the version
        //  The benefit of handling VSCodium versions so old that the version format is something
        //  unexpected is outweighed by the benefit of failing fast on new breaking versions
        .wrap_err_with(|| output_changed_message!(&format!("{bin_name} --version"), "Invalid version"))?;

    debug!("Detected {name} version as: {version}");

    if version < Version::new(1, 86, 0) {
        return Err(SkipStep(format!(
            "The {name} version is too old to have the update extensions command"
        ))
        .into());
    }

    print_separator(variant.display_name());

    let profile = ctx.config().vscode_profile().filter(|_| variant.supports_profiles());
    if profile.is_some_and(|name| {
        name.trim().is_empty() || name.trim_start().starts_with('-') || name.chars().any(char::is_control)
    }) {
        return Err(crate::error::NoAutomaticRetry("Invalid editor profile name".into()).into());
    }
    let mut command = ctx.execute(&bin);
    command
        .args_if_some(profile, |profile| ["--profile", profile])
        .arg("--update-extensions");
    let timeout = if matches!(variant, VSCodeVariant::Cursor) {
        std::time::Duration::from_secs(360)
    } else {
        std::time::Duration::MAX
    };
    crate::error::run_package_batch(
        || {
            launcher.check(&bin)?;
            editor_update::run(&mut command, name, timeout, ctx.config().verbose())
                .inspect_err(|error| eprintln!("{name} extensions: {error:#}"))
        },
        || {
            launcher.check(&bin)?;
            finish_editor_update(&variant, ctx)
        },
    )
}

fn finish_editor_update(variant: &VSCodeVariant, ctx: &ExecutionContext) -> Result<()> {
    let name = variant.name();
    if !ctx.config().vscode_cleanup_obsolete_extensions() {
        return Ok(());
    }

    if variant.is_running()? {
        let message = t!(
            "{editor} is running; skipping obsolete extension cleanup",
            editor = name
        );
        warn!("{message}");
        print_warning(message);
        return Ok(());
    }

    let dry_run = ctx.run_type().dry();
    let configured_root = env::var_os("VSCODE_EXTENSIONS");
    cleanup_obsolete_extensions(
        &variant.extensions_root(HOME_DIR.as_path(), configured_root.as_deref()),
        dry_run,
    )
    .wrap_err_with(|| format!("Failed to clean obsolete {name} extensions"))?;

    Ok(())
}

/// Make VSCodium a separate step because:
///
/// 1. Users could use both VSCode and VSCodium
/// 2. Just in case, VSCodium could have incompatible changes with VSCode
pub fn run_vscodium_extensions_update(ctx: &ExecutionContext) -> Result<()> {
    run_vscode_compatible(VSCodeVariant::Codium, ctx)
}

pub fn run_vscode_extensions_update(ctx: &ExecutionContext) -> Result<()> {
    run_vscode_compatible(VSCodeVariant::Code, ctx)
}

pub fn run_vscode_insiders_extensions_update(ctx: &ExecutionContext) -> Result<()> {
    run_vscode_compatible(VSCodeVariant::CodeInsiders, ctx)
}

pub fn run_vscodium_insiders_extensions_update(ctx: &ExecutionContext) -> Result<()> {
    run_vscode_compatible(VSCodeVariant::CodiumInsiders, ctx)
}

pub fn run_cursor_extensions_update(ctx: &ExecutionContext) -> Result<()> {
    run_vscode_compatible(VSCodeVariant::Cursor, ctx)
}

pub fn run_windsurf_extensions_update(ctx: &ExecutionContext) -> Result<()> {
    run_vscode_compatible(VSCodeVariant::Windsurf, ctx)
}

pub fn run_antigravity_extensions_update(ctx: &ExecutionContext) -> Result<()> {
    run_vscode_compatible(VSCodeVariant::Antigravity, ctx)
}

pub fn run_antigravity_ide_extensions_update(ctx: &ExecutionContext) -> Result<()> {
    run_vscode_compatible(VSCodeVariant::AntigravityIde, ctx)
}

#[cfg(test)]
mod vscode_tests {
    use super::{VSCodeVariant, cleanup_obsolete_extensions, is_antigravity_hub, is_safe_obsolete_extension_name};
    use std::ffi::OsStr;
    use std::fs;
    use std::path::Path;
    use tempfile::tempdir;

    #[test]
    fn vscode_extension_root_respects_environment_override() {
        let custom_root = OsStr::new("custom/extensions");

        assert_eq!(
            VSCodeVariant::Code.extensions_root(Path::new("home"), Some(custom_root)),
            Path::new("custom/extensions")
        );
    }

    #[test]
    fn antigravity_hub_detected_next_to_electron_binary() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Antigravity");
        fs::create_dir_all(root.join("resources")).unwrap();
        fs::write(root.join("resources/app.asar"), "asar").unwrap();
        let bin = root.join("antigravity");
        fs::write(&bin, "bin").unwrap();

        assert!(is_antigravity_hub(&bin));
    }

    #[test]
    fn antigravity_hub_detected_from_bin_wrapper() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Antigravity");
        fs::create_dir_all(root.join("resources")).unwrap();
        fs::write(root.join("resources/app.asar"), "asar").unwrap();
        let bin = root.join("bin/antigravity");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "#!/bin/sh\n").unwrap();

        assert!(is_antigravity_hub(&bin));
    }

    #[test]
    fn antigravity_hub_detected_in_macos_bundle() {
        let dir = tempdir().unwrap();
        let app = dir.path().join("Antigravity.app");
        fs::create_dir_all(app.join("Contents/Resources")).unwrap();
        fs::write(app.join("Contents/Resources/app.asar"), "asar").unwrap();
        let bin = app.join("Contents/MacOS/Electron");
        fs::create_dir_all(bin.parent().unwrap()).unwrap();
        fs::write(&bin, "bin").unwrap();

        assert!(is_antigravity_hub(&bin));
    }

    #[test]
    fn antigravity_hub_detected_with_stale_vscode_marker() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("Antigravity");
        fs::create_dir_all(root.join("resources/app/out")).unwrap();
        fs::write(root.join("resources/app.asar"), "asar").unwrap();
        fs::write(root.join("resources/app/out/cli.js"), "stale").unwrap();
        let bin = root.join("antigravity");
        fs::write(&bin, "bin").unwrap();

        assert!(is_antigravity_hub(&bin));
    }

    #[test]
    fn antigravity_hub_absent_for_vscode_install() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("antigravity");
        fs::create_dir_all(root.join("resources/app/out")).unwrap();
        fs::write(root.join("resources/app/out/cli.js"), "cli").unwrap();
        let bin = root.join("antigravity");
        fs::write(&bin, "bin").unwrap();

        assert!(!is_antigravity_hub(&bin));
    }

    #[cfg(unix)]
    #[test]
    fn antigravity_hub_detected_through_symlinked_binary() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("opt/Antigravity");
        fs::create_dir_all(root.join("resources")).unwrap();
        fs::write(root.join("resources/app.asar"), "asar").unwrap();
        let target = root.join("antigravity");
        fs::write(&target, "bin").unwrap();
        let link = dir.path().join("antigravity");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        assert!(is_antigravity_hub(&link));
    }

    #[test]
    fn antigravity_hub_absent_for_out_of_tree_launcher() {
        let dir = tempdir().unwrap();
        let root = dir.path().join("opt/Antigravity");
        fs::create_dir_all(root.join("resources/app/out")).unwrap();
        fs::write(root.join("resources/app/out/cli.js"), "cli").unwrap();
        let target = root.join("bin/antigravity");
        fs::create_dir_all(target.parent().unwrap()).unwrap();
        fs::write(&target, "#!/bin/sh\n").unwrap();
        let launcher = dir.path().join("usr/bin/antigravity");
        fs::create_dir_all(launcher.parent().unwrap()).unwrap();
        fs::write(&launcher, format!("#!/bin/sh\nexec {} \"$@\"\n", target.display())).unwrap();

        assert!(!is_antigravity_hub(&launcher));
    }

    #[test]
    fn obsolete_extension_names_must_be_direct_children() {
        assert!(is_safe_obsolete_extension_name("publisher.extension-1.2.3"));
        assert!(!is_safe_obsolete_extension_name(""));
        assert!(!is_safe_obsolete_extension_name("."));
        assert!(!is_safe_obsolete_extension_name(".."));
        assert!(!is_safe_obsolete_extension_name("../outside"));
        assert!(!is_safe_obsolete_extension_name("nested/extension"));
        assert!(!is_safe_obsolete_extension_name("/absolute"));
    }

    #[test]
    fn cleanup_removes_only_listed_extension_directories() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("extensions");
        let obsolete = root.join("publisher.old-1.0.0");
        let current = root.join("publisher.current-2.0.0");
        let retained = root.join("publisher.retained-1.0.0");
        fs::create_dir_all(obsolete.join("nested")).unwrap();
        fs::create_dir_all(&current).unwrap();
        fs::create_dir_all(&retained).unwrap();
        fs::write(obsolete.join("nested/file"), "old").unwrap();
        fs::write(
            root.join(".obsolete"),
            r#"{"publisher.old-1.0.0":true,"publisher.missing-0.1.0":true,"publisher.retained-1.0.0":false}"#,
        )
        .unwrap();

        cleanup_obsolete_extensions(&root, false).unwrap();

        assert!(!obsolete.exists());
        assert!(current.is_dir());
        assert!(retained.is_dir());
        assert!(root.join(".obsolete").is_file());
    }

    #[test]
    fn cleanup_rejects_path_traversal_entries() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("extensions");
        let outside = temp.path().join("outside");
        let nested = root.join("nested/extension");
        fs::create_dir_all(&outside).unwrap();
        fs::create_dir_all(&nested).unwrap();
        fs::write(root.join(".obsolete"), r#"{"../outside":true,"nested/extension":true}"#).unwrap();

        cleanup_obsolete_extensions(&root, false).unwrap();

        assert!(outside.is_dir());
        assert!(nested.is_dir());
    }

    #[cfg(unix)]
    #[test]
    fn cleanup_skips_symlinked_directories() {
        use std::os::unix::fs::symlink;

        let temp = tempdir().unwrap();
        let root = temp.path().join("extensions");
        let outside = temp.path().join("outside");
        fs::create_dir_all(&root).unwrap();
        fs::create_dir_all(&outside).unwrap();
        symlink(&outside, root.join("linked-extension")).unwrap();
        fs::write(root.join(".obsolete"), r#"{"linked-extension":true}"#).unwrap();

        cleanup_obsolete_extensions(&root, false).unwrap();

        assert!(outside.is_dir());
        assert!(fs::symlink_metadata(root.join("linked-extension")).is_ok());
    }

    #[test]
    fn cleanup_dry_run_does_not_remove_directories() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("extensions");
        let obsolete = root.join("publisher.old-1.0.0");
        fs::create_dir_all(&obsolete).unwrap();
        fs::write(root.join(".obsolete"), r#"{"publisher.old-1.0.0":true}"#).unwrap();

        cleanup_obsolete_extensions(&root, true).unwrap();

        assert!(obsolete.is_dir());
        assert!(root.join(".obsolete").is_file());
    }

    #[test]
    fn ambiguous_or_redirected_obsolete_list_cannot_authorize_removal() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("extensions");
        let target = root.join("old");
        fs::create_dir_all(&target).unwrap();
        let file = root.join(".obsolete");
        fs::write(&file, r#"{"old":false,"\u006fld":true}"#).unwrap();
        assert!(cleanup_obsolete_extensions(&root, false).is_err());
        assert!(target.is_dir());
        fs::write(&file, r#"{"old":true,"OLD":false}"#).unwrap();
        assert!(cleanup_obsolete_extensions(&root, false).is_err());
        assert!(target.is_dir());
        fs::File::create(&file).unwrap().set_len(16 * 1024 * 1024 + 1).unwrap();
        assert!(cleanup_obsolete_extensions(&root, false).is_err());
        assert!(target.is_dir());
        for unsafe_name in [
            "../outside",
            "old/",
            "old.",
            "old ",
            "dir\\old",
            "old:stream",
            "con",
            "LPT².log",
            "extension?",
        ] {
            assert!(!is_safe_obsolete_extension_name(unsafe_name));
        }
        #[cfg(unix)]
        {
            fs::remove_file(&file).unwrap();
            let away = temp.path().join("away");
            fs::write(&away, r#"{"old":true}"#).unwrap();
            std::os::unix::fs::symlink(&away, &file).unwrap();
            assert!(cleanup_obsolete_extensions(&root, false).is_err());
            fs::remove_file(&file).unwrap();
            fs::write(&file, r#"{"old":true}"#).unwrap();
            let alias = temp.path().join("alias");
            std::os::unix::fs::symlink(&root, &alias).unwrap();
            assert!(cleanup_obsolete_extensions(&alias, false).is_err());
            assert!(target.is_dir());
        }
    }

    #[test]
    fn malformed_obsolete_file_does_not_delete_anything() {
        let temp = tempdir().unwrap();
        let root = temp.path().join("extensions");
        let obsolete = root.join("publisher.old-1.0.0");
        fs::create_dir_all(&obsolete).unwrap();
        fs::write(root.join(".obsolete"), "not json").unwrap();

        let error = cleanup_obsolete_extensions(&root, false).unwrap_err();

        assert!(error.to_string().contains("Failed to parse"));
        assert!(obsolete.is_dir());
        assert!(root.join(".obsolete").is_file());
    }

    #[test]
    fn running_editor_matching_handles_platform_process_names() {
        assert!(VSCodeVariant::Cursor.matches_process(OsStr::new("Cursor.exe"), None));
        assert!(!VSCodeVariant::Code.matches_process(OsStr::new("Code Helper"), None));
        assert!(VSCodeVariant::Code.matches_process(
            OsStr::new("Electron"),
            Some(Path::new(
                "/Applications/Visual Studio Code.app/Contents/MacOS/Electron"
            ))
        ));
        assert!(!VSCodeVariant::Code.matches_process(
            OsStr::new("Electron"),
            Some(Path::new(
                "/Applications/Visual Studio Code - Insiders.app/Contents/MacOS/Electron"
            ))
        ));
        assert!(VSCodeVariant::CodeInsiders.matches_process(
            OsStr::new("Electron"),
            Some(Path::new(
                "/Applications/Visual Studio Code - Insiders.app/Contents/MacOS/Electron"
            ))
        ));
    }
}

pub fn run_pi(ctx: &ExecutionContext) -> Result<()> {
    let pi = require("pi")?;

    print_separator("pi");

    // Newer Pi versions expose explicit update targets. Feature-detect those flags
    // so Topgrade updates Pi itself and global extensions, while older Pi versions
    // keep the previous combined `pi update` behavior.
    let pi_update_help = ctx
        .execute(&pi)
        .always()
        .args(["update", "--help"])
        .output_checked_utf8()?;

    let supports_explicit_update_targets =
        pi_update_help.stdout.contains("--self") && pi_update_help.stdout.contains("--extensions");

    // `pi update --self` errors when PI_SKIP_VERSION_CHECK is set. Homebrew sets it when it runs.
    let pi_skip_version_check_env = std::env::var("PI_SKIP_VERSION_CHECK").is_ok();
    let pi_installed_through_homebrew = is_installed_via_homebrew(&pi);

    if supports_explicit_update_targets {
        if pi_skip_version_check_env {
            debug!("Skipping `pi update --self`: PI_SKIP_VERSION_CHECK is set");
        } else if pi_installed_through_homebrew {
            debug!("Skipping `pi update --self`: pi is installed via Homebrew");
        } else {
            ctx.execute(&pi).args(["update", "--self"]).status_checked()?;
        }

        ctx.execute(&pi).args(["update", "--extensions"]).status_checked()
    } else {
        ctx.execute(&pi).arg("update").status_checked()
    }
}

pub fn run_pipx_update(ctx: &ExecutionContext) -> Result<()> {
    let pipx = require("pipx")?;
    print_separator("pipx");

    let mut command_args = vec!["upgrade-all", "--include-injected"];

    // pipx version 1.4.0 introduced a new command argument `pipx upgrade-all --quiet`
    // (see https://pipx.pypa.io/stable/docs/#pipx-upgrade-all)
    let version_str = ctx
        .execute(&pipx)
        .always()
        .args(["--version"])
        .output_checked_utf8()
        .map(|s| s.stdout.trim().to_owned());
    let version = Version::parse(&version_str?);
    if let Ok(version) = version
        && version >= Version::new(1, 4, 0)
    {
        command_args.push("--quiet");
    }

    ctx.execute(pipx)
        .args(command_args)
        .status_checked()
        .wrap_err(crate::error::NoAutomaticRetry(
            "pipx upgrade may have changed packages; review the failure before retrying".into(),
        ))
}

pub fn run_pipxu_update(ctx: &ExecutionContext) -> Result<()> {
    let pipxu = require("pipxu")?;
    print_separator("pipxu");

    ctx.execute(pipxu).args(["upgrade", "--all"]).status_checked()
}

pub fn run_conda_update(ctx: &ExecutionContext) -> Result<()> {
    let conda = require("conda")?;

    let output = ctx
        .execute(&conda)
        .always()
        .args(["config", "--show", "auto_activate"])
        .output_checked_utf8()?;
    debug!("Conda output: {}", studio_core::diagnostics::text(&output.stdout));
    if output.stdout.contains("False") {
        return Err(SkipStep("auto_activate is set to False".to_string()).into());
    }

    print_separator("Conda");

    // Update named environments, starting with the always-present "base"
    let base_env_name = "base".to_string();
    let addl_env_names = ctx.config().conda_env_names().into_iter().flatten();
    let env_names = once(&base_env_name).chain(addl_env_names);

    for env_name in env_names {
        ctx.execute(&conda)
            .args(["update", "--all", "-n", env_name])
            .arg_if(ctx.config().yes(Step::Conda), "--yes")
            .status_checked()?;
    }

    // Update any environments given by path
    if let Some(env_paths) = ctx.config().conda_env_paths() {
        for env_path in env_paths.iter() {
            ctx.execute(&conda)
                .args(["update", "--all", "-p", env_path])
                .arg_if(ctx.config().yes(Step::Conda), "--yes")
                .status_checked()?;
        }
    }

    // Cleanup (conda clean) is global (not tied to a particular environment)
    if ctx.config().cleanup() {
        ctx.execute(conda)
            .args(["clean", "--all"])
            .arg_if(ctx.config().yes(Step::Conda), "--yes")
            .status_checked()?;
    }

    Ok(())
}

pub fn run_pixi_update(ctx: &ExecutionContext) -> Result<()> {
    let pixi = require("pixi")?;
    print_separator("Pixi");

    // Check if `pixi --help` mentions self-update, if yes, self-update must be enabled.
    // pixi self-update --help works regardless of whether the feature is enabled.
    let top_level_help_output = ctx.execute(&pixi).always().arg("--help").output_checked_utf8()?;

    if top_level_help_output.stdout.contains("self-update") {
        let self_update_help_output = ctx
            .execute(&pixi)
            .always()
            .args(["self-update", "--help"])
            .output_checked_utf8()?;
        ctx.execute(&pixi)
            .arg("self-update")
            // check if help mentions --no-release-note to check if it is supported
            .arg_if(
                self_update_help_output.stdout.contains("--no-release-note") && !ctx.config().show_pixi_release_notes(),
                "--no-release-note",
            )
            .status_checked()?;
    }

    ctx.execute(&pixi).args(["global", "update"]).status_checked()
}

pub fn run_mamba_update(ctx: &ExecutionContext) -> Result<()> {
    let mamba = require("mamba")?;

    print_separator("Mamba");

    ctx.execute(&mamba)
        .args(["update", "--all", "-n", "base"])
        .arg_if(ctx.config().yes(Step::Mamba), "--yes")
        .status_checked()?;

    if ctx.config().cleanup() {
        ctx.execute(&mamba)
            .args(["clean", "--all"])
            .arg_if(ctx.config().yes(Step::Mamba), "--yes")
            .status_checked()?;
    }

    Ok(())
}

pub fn run_miktex_packages_update(ctx: &ExecutionContext) -> Result<()> {
    let miktex = require("miktex")?;
    print_separator("MiKTeX");

    ctx.execute(miktex).args(["packages", "update"]).status_checked()
}

pub fn run_pip3_update(ctx: &ExecutionContext) -> Result<()> {
    let py = require("python").and_then(|p| check_is_python_2_or_shim(ctx, p));
    let py3 = require("python3").and_then(|p| check_is_python_2_or_shim(ctx, p));

    let python3 = match (py, py3) {
        // prefer `python` if it is available and is a valid Python 3.
        (Ok(py), _) => py,
        (Err(_), Ok(py3)) => py3,
        (Err(py_err), Err(py3_err)) => {
            return Err(SkipStep(format!("Skip due to the following reasons: {py_err} {py3_err}")).into());
        }
    };

    ctx.execute(&python3)
        .always()
        .args(["-m", "pip"])
        .output_checked_utf8()
        .map_err(|_| SkipStep("pip does not exist".to_string()))?;

    if cfg!(target_os = "android") {
        return Err(SkipStep("pip is managed by termux".to_string()).into());
    }

    let check_extern_managed_script = "import sysconfig; from os import path; print('Y') if path.isfile(path.join(sysconfig.get_path('stdlib'), 'EXTERNALLY-MANAGED')) else print('N')";
    let output = ctx
        .execute(&python3)
        .always()
        .args(["-c", check_extern_managed_script])
        .output_checked_utf8()?;
    let stdout = output.stdout.trim();
    let extern_managed = match stdout {
        "N" => false,
        "Y" => true,
        _ => {
            return Err(eyre!(output_changed_message!(
                format!(r#"python3 -c "{check_extern_managed_script}""#),
                "expected 'Y' or 'N'"
            )));
        }
    };

    let allow_break_sys_pkg = match ctx
        .execute(&python3)
        .always()
        .args(["-m", "pip", "config", "get", "global.break-system-packages"])
        .output_checked_utf8()
    {
        Ok(output) => {
            let stdout = output.stdout.trim();
            stdout.parse::<bool>().wrap_err_with(|| {
                output_changed_message!(
                    "pip config get global.break-system-packages",
                    "unexpected output that is not `true` or `false`"
                )
            })?
        }
        // it can fail because this key may not be set
        //
        // ```sh
        // $ pip --version
        // pip 23.0.1 from /usr/lib/python3/dist-packages/pip (python 3.11)
        //
        // $ pip config get global.break-system-packages
        // ERROR: No such key - global.break-system-packages
        //
        // $ echo $?
        // 1
        // ```
        Err(_) => false,
    };

    debug!("pip3 externally managed: {} ", extern_managed);
    debug!("pip3 global.break-system-packages: {}", allow_break_sys_pkg);

    // Even though pip3 is externally managed, we should still update it if
    // `global.break-system-packages` is true.
    if extern_managed && !allow_break_sys_pkg {
        return Err(SkipStep(
            "Skip pip3 update as it is externally managed and global.break-system-packages is not true".to_string(),
        )
        .into());
    }

    print_separator("pip3");
    if env::var("VIRTUAL_ENV").is_ok() {
        print_warning("This step is skipped when running inside a virtual environment");
        return Err(SkipStep("Does not run inside a virtual environment".to_string()).into());
    }

    ctx.execute(&python3)
        .args(["-m", "pip", "install", "--upgrade", "--user", "pip"])
        .status_checked()
}

pub fn run_pip_review_update(ctx: &ExecutionContext) -> Result<()> {
    let pip_review = require("pip-review")?;

    print_separator("pip-review");

    if !ctx.config().enable_pip_review() {
        print_warning(
            "Pip-review is disabled by default. Enable it by setting enable_pip_review=true in the configuration.",
        );
        return Err(SkipStep(String::from("Pip-review is disabled by default")).into());
    }
    ctx.execute(pip_review).arg("--auto").status_checked_with_codes(&[1])?;

    Ok(())
}

pub fn run_pip_review_local_update(ctx: &ExecutionContext) -> Result<()> {
    let pip_review = require("pip-review")?;

    print_separator("pip-review (local)");

    if !ctx.config().enable_pip_review_local() {
        print_warning(
            "Pip-review (local) is disabled by default. Enable it by setting enable_pip_review_local=true in the configuration.",
        );
        return Err(SkipStep(String::from("Pip-review (local) is disabled by default")).into());
    }
    ctx.execute(pip_review)
        .arg("--local")
        .arg("--auto")
        .status_checked_with_codes(&[1])?;

    Ok(())
}

pub fn run_pipupgrade_update(ctx: &ExecutionContext) -> Result<()> {
    let pipupgrade = require("pipupgrade")?;

    print_separator("pipupgrade");
    if !ctx.config().enable_pipupgrade() {
        print_warning(
            "pipupgrade is disabled by default. Enable it by setting enable_pipupgrade=true in the configuration.",
        );
        return Err(SkipStep(String::from("pipupgrade is disabled by default")).into());
    }
    ctx.execute(pipupgrade)
        .args(ctx.config().pipupgrade_arguments().split_whitespace())
        .status_checked()?;

    Ok(())
}

pub fn run_stack_update(ctx: &ExecutionContext) -> Result<()> {
    if require("ghcup").is_ok() {
        // `ghcup` is present and probably(?) being used to install `stack`.
        // Don't upgrade `stack`, let `ghcup` handle it. Per `ghcup install stack`:
        // !!! Additionally, you should upgrade stack only through ghcup and not use 'stack upgrade' !!!
        return Ok(());
    }

    let stack = require("stack")?;
    print_separator("Stack");

    ctx.execute(stack).arg("upgrade").status_checked()
}

pub fn run_ghcup_update(ctx: &ExecutionContext) -> Result<()> {
    let ghcup = require("ghcup")?;
    print_separator("GHCup");

    ctx.execute(ghcup).arg("upgrade").status_checked()
}

pub fn run_tldr(ctx: &ExecutionContext) -> Result<()> {
    let tldr = require("tldr")?;

    print_separator("tldr");

    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    if !ctx.run_type().dry()
        && let Some((config, cache)) = crate::tldr::roots()
    {
        return crate::tldr::update(&config, &cache, || Ok(ctx.execute(&tldr)));
    }
    ctx.execute(tldr).arg("--update").status_checked()
}

pub fn run_tlmgr_update(ctx: &ExecutionContext) -> Result<()> {
    if cfg!(any(target_os = "linux", target_os = "android")) && !ctx.config().enable_tlmgr_linux() {
        return Err(SkipStep(String::from(
            "tlmgr must be explicitly enabled in the configuration to run in Android/Linux",
        ))
        .into());
    }

    let tlmgr = require("tlmgr")?;
    let kpsewhich = require("kpsewhich")?;
    let tlmgr_directory = {
        let mut d = PathBuf::from(
            ctx.execute(kpsewhich)
                .always()
                .arg("-var-value=SELFAUTOPARENT")
                .output_checked_utf8()?
                .stdout
                .trim(),
        );
        d.push("tlpkg");
        d
    }
    .require()?;

    let directory_writable = tempfile_in(&tlmgr_directory).is_ok();
    debug!("{:?} writable: {}", tlmgr_directory, directory_writable);

    print_separator("TeX Live package manager");

    let mut command = if directory_writable {
        ctx.execute(&tlmgr)
    } else {
        let sudo = ctx.require_sudo()?;
        sudo.execute(ctx, &tlmgr)?
    };
    command.args(["update", "--self", "--all"]);

    command.status_checked()
}

pub fn run_chezmoi_update(ctx: &ExecutionContext) -> Result<()> {
    let chezmoi = require("chezmoi")?;

    PathBuf::from(
        ctx.execute(&chezmoi)
            .always()
            .arg("source-path")
            .output_checked_utf8()?
            .stdout
            .trim(),
    )
    .require()?;

    print_separator("chezmoi");

    ctx.execute(&chezmoi)
        .arg("update")
        .arg_if(ctx.config().chezmoi_exclude_encrypted(), "--exclude=encrypted")
        .status_checked()
}

pub fn run_myrepos_update(ctx: &ExecutionContext) -> Result<()> {
    let myrepos = require("mr")?;
    HOME_DIR.join(".mrconfig").require()?;

    print_separator("myrepos");

    ctx.execute(&myrepos)
        .arg("--directory")
        .arg(&*HOME_DIR)
        .arg("checkout")
        .status_checked()?;
    ctx.execute(&myrepos)
        .arg("--directory")
        .arg(&*HOME_DIR)
        .arg("update")
        .status_checked()
}

// A terminal can pass pwsh's built-in modules through an intermediate shell
// (e.g. Nushell). Windows PowerShell then fails to import its own Utility module.
#[cfg(windows)]
fn filter_pwsh_modules(shell: &Path, inherited: &OsStr) -> Result<Option<OsString>> {
    if !shell
        .file_stem()
        .is_some_and(|name| name.eq_ignore_ascii_case("powershell"))
    {
        return Ok(None);
    }
    let mut changed = false;
    let paths: Vec<_> = env::split_paths(inherited)
        .filter(|dir| {
            let foreign = dir.is_absolute()
                && dir.file_name().is_some_and(|name| name.eq_ignore_ascii_case("Modules"))
                && dir.parent().is_some_and(|root| root.join("pwsh.exe").is_file());
            changed |= foreign;
            !foreign
        })
        .collect();
    if changed {
        Ok(Some(env::join_paths(paths)?))
    } else {
        Ok(None)
    }
}

#[cfg(all(test, windows))]
#[test]
fn windows_shell_isolates_pwsh_runtime_without_losing_custom_modules() -> Result<()> {
    let root = tempdir()?;
    let foreign = root.path().join("preview").join("Modules");
    fs::create_dir_all(&foreign)?;
    fs::write(root.path().join("preview/pwsh.exe"), [])?;
    let native = root.path().join("WindowsPowerShell/v1.0/Modules");
    let custom = root.path().join("User Modules");
    let old = env::join_paths([&custom, &foreign, &native])?;
    let ps = Path::new(r"C:\Windows\System32\WindowsPowerShell\v1.0\PowerShell.EXE");
    let clean = env::join_paths([&custom, &native])?;
    assert_eq!(filter_pwsh_modules(ps, &old)?, Some(clean.clone()));
    assert_eq!(filter_pwsh_modules(ps, &clean)?, None);
    assert_eq!(filter_pwsh_modules(Path::new("pwsh.exe"), &old)?, None);
    assert_eq!(filter_pwsh_modules(ps, foreign.as_os_str())?, Some(OsString::new()));
    Ok(())
}

pub fn run_custom_command(name: &str, command: &str, ctx: &ExecutionContext) -> Result<()> {
    print_separator(name);

    if !ctx.config().krita_updates() && crate::krita_policy::managed_command(command) {
        return Err(SkipStep(crate::krita_policy::FROZEN.to_owned()).into());
    }

    if command == "@studio:gcloud_verified" {
        return run_gcloud_components_update(ctx);
    }
    #[cfg(target_os = "macos")]
    // Older managed profiles called the pre-freeze helper directly. Only recognize
    // the shipped binding here, leaving arbitrary shell commands to the user.
    if matches!(
        command.trim(),
        "@studio:mas_verified" | "$HOME/.local/bin/topgrade-mas-verified"
    ) {
        return crate::studio::run_verified_mas(ctx.run_type(), ctx.config().krita_updates());
    }
    if command == "@studio:helm" {
        return run_verified_helm(ctx.run_type());
    }
    if let Some(id) = command.strip_prefix("@studio:") {
        #[cfg(target_os = "macos")]
        if !crate::maintenance::profile::supported(id) {
            return crate::studio::run_native_profile(id, ctx.run_type(), ctx.config().skip_tool_updates());
        }
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        return crate::maintenance::profile::run(ctx, id);
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        bail!("Studio native task {id} is unavailable on this platform");
    }

    #[cfg(unix)]
    let (command, put_i) = if let Some(new_command) = command.strip_prefix("-i ") {
        (new_command, true)
    } else {
        (command, false)
    };
    #[cfg(not(unix))]
    let put_i = false;

    let shell = shell()?;
    let mut child = ctx.execute(&shell);
    #[cfg(windows)]
    if let Some(paths) = env::var_os("PSModulePath")
        && let Some(filtered) = filter_pwsh_modules(&shell, &paths)?
    {
        if filtered.is_empty() {
            child.env_remove("PSModulePath");
        } else {
            child.env("PSModulePath", filtered);
        }
    }

    child
        .arg_if(put_i, "-i")
        .env_if(ctx.config().yes(Step::CustomCommands), "TOPGRADE_YES", "1")
        .env_if(ctx.config().cleanup(), "TOPGRADE_CLEANUP", "1")
        .arg("-c")
        .arg(command)
        .status_checked()
}

pub fn run_composer_update(ctx: &ExecutionContext) -> Result<()> {
    let composer = require("composer")?;
    let composer_home = ctx
        .execute(&composer)
        .always()
        .args(["global", "config", "--absolute", "--quiet", "home"])
        .output_checked_utf8()
        .map_err(|e| SkipStep(t!("Error getting the Composer directory: {error}", error = e).to_string()))
        .map(|s| PathBuf::from(s.stdout.trim()))?
        .require()?;

    if !composer_home.is_descendant_of(&HOME_DIR) {
        return Err(SkipStep(
            t!(
                "Composer directory {composer_home} isn't a descendant of the user's home directory",
                composer_home = composer_home.display()
            )
            .to_string(),
        )
        .into());
    }

    print_separator(t!("Composer"));

    if ctx.config().composer_self_update() {
        if cfg!(unix) {
            // If self-update fails without sudo then there's probably an update
            let has_update = match ctx.execute(&composer).arg("self-update").output()? {
                ExecutorOutput::Wet(output) => !output.status.success(),
                _ => false,
            };

            if has_update {
                let sudo = ctx.require_sudo()?;
                sudo.execute(ctx, &composer)?.arg("self-update").status_checked()?;
            }
        } else {
            ctx.execute(&composer).arg("self-update").status_checked()?;
        }
    }

    let output = ctx.execute(&composer).args(["global", "update"]).output()?;
    if let ExecutorOutput::Wet(output) = output {
        let output: Utf8Output = output.try_into()?;
        print!("{}\n{}", output.stdout, output.stderr);
        if (output.stdout.contains("valet") || output.stderr.contains("valet"))
            && let Some(valet) = which("valet")?
        {
            ctx.execute(valet).arg("install").status_checked()?;
        }
    }

    Ok(())
}

pub fn run_dotnet_upgrade(ctx: &ExecutionContext) -> Result<()> {
    let dotnet = require("dotnet")?;

    // Skip when the `dotnet tool list` subcommand fails.
    // (This is expected when a dotnet runtime is installed but no SDK.)
    let output = match ctx
        .execute(&dotnet)
        .always()
        .args(["tool", "list", "--global"])
        // dotnet will print a greeting message on its first run, from this question:
        // https://stackoverflow.com/q/70493706/14092446
        // Setting `DOTNET_NOLOGO` to `true` should disable it
        .env("DOTNET_NOLOGO", "true")
        .output_checked_utf8()
    {
        Ok(output) => output,
        Err(_) => {
            return Err(SkipStep(
                t!("Error running `dotnet tool list`. This is expected when a dotnet runtime is installed but no SDK.")
                    .to_string(),
            )
            .into());
        }
    };

    let mut in_header = true;
    let mut packages = output
        .stdout
        .lines()
        // Skip the header:
        //
        // Package Id      Version      Commands
        // -------------------------------------
        .skip_while(|line| {
            // The .NET SDK respects locale, so the header can be printed
            // in languages other than English. The separator should hopefully
            // always be at least 10 -'s long.
            if in_header && line.starts_with("----------") {
                in_header = false;
                true
            } else {
                in_header
            }
        })
        .filter(|line| !line.is_empty())
        .peekable();

    if packages.peek().is_none() {
        return Err(SkipStep(t!("No dotnet global tools installed").to_string()).into());
    }

    print_separator(".NET");

    for package in packages {
        let package_name = package.split_whitespace().next().ok_or_else(|| {
            eyre!(output_changed_message!(
                "dotnet tool list --global",
                "package entry is empty or only whitespace"
            ))
        })?;
        ctx.execute(&dotnet)
            .args(["tool", "update", package_name, "--global"])
            .status_checked()
            .with_context(|| format!("Failed to update .NET package {package_name:?}"))?;
    }

    Ok(())
}

pub fn run_powershell(ctx: &ExecutionContext) -> Result<()> {
    let powershell = ctx.require_powershell()?;

    print_separator(t!("PowerShell Modules Update"));

    // For PowerShell Core, run without sudo (defaults to CurrentUser scope).
    // For Windows PowerShell, use sudo (defaults to AllUsers scope).
    let use_sudo = !powershell.is_pwsh();

    if !powershell.has_command(ctx, "Update-Module", use_sudo)? {
        let message = t!(
            "PowerShellGet Update-Module is unavailable or could not be loaded. Skipping PowerShell module updates."
        )
        .to_string();
        print_warning(&message);
        return Err(SkipStep(message).into());
    }

    let cmd = powershell_update_modules_command(ctx.config().yes(Step::Powershell));

    println!("{}", t!("Updating modules..."));

    powershell.build_command(ctx, &cmd, use_sudo)?.status_checked()
}

fn powershell_update_modules_command(assume_yes: bool) -> String {
    let mut cmd = "$params = @{};".to_string();
    cmd.push_str(" $updateModule = Get-Command Update-Module -ErrorAction Stop;");

    if assume_yes {
        // Avoid -Force here: PowerShellGet uses it to reinstall already-current modules,
        // which can lock PackageManagement in the running Windows PowerShell session.
        cmd.push_str(" $params['Confirm'] = $false;");
        cmd.push_str(
            " if ($updateModule.Parameters.ContainsKey('AcceptLicense')) { $params['AcceptLicense'] = $true; }",
        );
    }

    cmd.push_str(" & $updateModule @params");
    cmd
}

#[cfg(test)]
mod powershell_tests {
    use super::powershell_update_modules_command;

    #[test]
    fn assume_yes_suppresses_confirmation_without_force() {
        let cmd = powershell_update_modules_command(true);

        assert!(cmd.contains("$params['Confirm'] = $false"));
        assert!(cmd.contains("$updateModule.Parameters.ContainsKey('AcceptLicense')"));
        assert!(cmd.contains("$params['AcceptLicense'] = $true"));
        assert!(cmd.contains("Get-Command Update-Module -ErrorAction Stop"));
        assert!(cmd.contains("& $updateModule @params"));
        assert!(!cmd.contains("-Force"));
        assert!(!cmd.contains("exit 0"));
        assert!(!cmd.contains("topgradeUpdateModule"));
    }
}

enum Hx {
    Helix(PathBuf),
    HxHexdump,
}

impl Hx {
    fn helix(self) -> Result<PathBuf> {
        match self {
            Hx::Helix(hx) => Ok(hx),
            Hx::HxHexdump => {
                Err(SkipStep("Command `hx` probably points to hx (hexdump alternative)".to_string()).into())
            }
        }
    }

    fn get(ctx: &ExecutionContext) -> Result<Self> {
        let hx = require("hx")?;

        // Check if `hx --help` mentions "helix". Helix does, hx (hexdump alternative) doesn't.
        let output = ctx.execute(&hx).always().arg("--help").output_checked()?;

        if String::from_utf8(output.stdout)?.contains("helix") {
            debug!("Detected `hx` as Helix");
            Ok(Self::Helix(hx))
        } else {
            debug!("Detected `hx` as hx (hexdump alternative)");
            Ok(Self::HxHexdump)
        }
    }
}

enum Helix {
    HelixEditor(PathBuf),
    HelixDB(PathBuf),
}

impl Helix {
    fn helix_editor(self) -> Result<PathBuf> {
        match self {
            Helix::HelixEditor(hx) => Ok(hx),
            Helix::HelixDB(_) => Err(SkipStep("Command `helix` probably points to Helix DB".to_string()).into()),
        }
    }

    fn helix_db(self) -> Result<PathBuf> {
        match self {
            Helix::HelixDB(hx) => Ok(hx),
            Helix::HelixEditor(_) => {
                Err(SkipStep("Command `helix` points to Helix Editor, not HelixDB".to_string()).into())
            }
        }
    }

    fn get(ctx: &ExecutionContext) -> Result<Self> {
        let helix = require("helix")?;

        let output = ctx.execute(&helix).always().arg("--help").output_checked()?;
        let stdout = String::from_utf8(output.stdout)?;

        // Helix Editor's `--help` mentions "--grammar", HelixDB's mentions "helix.toml".
        if stdout.contains("--grammar") {
            debug!("Detected `helix` as Helix Editor");
            Ok(Self::HelixEditor(helix))
        } else if stdout.contains("helix.toml") {
            debug!("Detected `helix` as Helix DB");
            Ok(Self::HelixDB(helix))
        } else {
            Err(SkipStep("Command `helix` is neither Helix Editor nor HelixDB".to_string()).into())
        }
    }
}

pub fn run_helix_grammars(ctx: &ExecutionContext) -> Result<()> {
    let helix = Hx::get(ctx)
        .and_then(|hx| hx.helix())
        .or_else(|_| Helix::get(ctx).and_then(|h| h.helix_editor()))
        .map_err(|_| SkipStep(t!("Neither `hx` nor `helix` command points to Helix Editor").to_string()))?;

    print_separator("Helix");

    ctx.execute(&helix)
        .args(["--grammar", "fetch"])
        .status_checked()
        .with_context(|| "Failed to download helix grammars!")?;

    ctx.execute(&helix)
        .args(["--grammar", "build"])
        .status_checked()
        .with_context(|| "Failed to build helix grammars!")?;

    Ok(())
}

pub fn run_helix_db(ctx: &ExecutionContext) -> Result<()> {
    let helix = Helix::get(ctx)?.helix_db()?;

    print_separator("HelixDB");

    ctx.execute(helix).arg("update").status_checked()
}

pub fn run_raco_update(ctx: &ExecutionContext) -> Result<()> {
    let raco = require("raco")?;

    print_separator(t!("Racket Package Manager"));

    ctx.execute(raco).args(["pkg", "update", "--all"]).status_checked()
}

pub fn bin_update(ctx: &ExecutionContext) -> Result<()> {
    let bin = require("bin")?;

    print_separator("bin");
    ctx.execute(bin)
        .arg("update")
        .arg_if(ctx.config().yes(Step::Bin), "--yes")
        .status_checked()
}

pub fn spicetify_upgrade(ctx: &ExecutionContext) -> Result<()> {
    // As of 04-07-2023 NixOS packages Spicetify with the `spicetify-cli` binary name
    let spicetify = require("spicetify").or(require("spicetify-cli"))?;

    print_separator("Spicetify");
    ctx.execute(spicetify).arg("upgrade").status_checked()
}

pub fn run_crowdsec_hub_upgrade(ctx: &ExecutionContext) -> Result<()> {
    let cscli = require("cscli")?;

    print_separator("CrowdSec Hub");
    let sudo = ctx.require_sudo()?;
    sudo.execute(ctx, &cscli)?.args(["hub", "update"]).status_checked()?;
    sudo.execute(ctx, &cscli)?.args(["hub", "upgrade"]).status_checked()
}

fn github_supports(ctx: &ExecutionContext, gh: &Path, args: &[&str]) -> Result<bool> {
    let ExecutorOutput::Wet(output) = ctx
        .execute(gh)
        .always()
        .args(args)
        .bounded_output(std::time::Duration::from_secs(60))?
    else {
        unreachable!("explicit read-only probe")
    };
    Ok(output.status.success() && crate::command::Utf8Output::try_from(output).is_ok())
}

pub fn run_ghcli_extensions_upgrade(ctx: &ExecutionContext) -> Result<()> {
    let gh = require("gh")?;
    if !github_supports(ctx, &gh, &["extensions", "list"])? {
        debug!("GitHub CLI extension command probe failed");
        return Err(SkipStep(t!("GH failed").to_string()).into());
    }

    print_separator(t!("GitHub CLI Extensions"));
    ctx.execute(&gh)
        .args(["extension", "upgrade", "--all"])
        .status_checked()
}

pub fn run_ghcli_skills_upgrade(ctx: &ExecutionContext) -> Result<()> {
    if ctx.config().github_cli_skills_native() {
        if ctx.config().github_cli_skills_updater().is_some() {
            bail!("Choose skills_native or skills_updater, not both");
        }
        #[cfg(target_os = "macos")]
        {
            print_separator("GitHub CLI Skills");
            return crate::studio::run_native_profile(
                "github_cli_skills",
                ctx.run_type(),
                ctx.config().skip_tool_updates(),
            );
        }
        #[cfg(any(windows, target_os = "linux"))]
        {
            print_separator("GitHub CLI Skills");
            return github_batch(ctx.run_type(), &require("gh")?, true).wrap_err(crate::error::NoAutomaticRetry(
                "GitHub CLI skills verification stopped".into(),
            ));
        }
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        bail!("Native GitHub CLI skill verification is unavailable on this platform");
    }
    let gh = require("gh")?;

    // `gh skill` only exists in recent versions of the GitHub CLI.
    if !github_supports(ctx, &gh, &["skill", "--help"])? {
        debug!("GitHub CLI skill command probe failed");
        return Err(SkipStep("GitHub CLI has no skill command".to_string()).into());
    }

    print_separator("GitHub CLI Skills");
    update_github_cli_skills(ctx.run_type(), &gh, ctx.config().github_cli_skills_updater())
}

fn update_github_cli_skills(run_type: RunType, gh: &Path, updater: Option<&Path>) -> Result<()> {
    if let Some(updater) = updater {
        let updater = updater
            .to_str()
            .ok_or_else(|| eyre!("GitHub CLI skills updater path must be valid UTF-8"))?;
        return run_type
            .execute(shellexpand::tilde(updater).into_owned())
            .status_checked();
    }

    github_batch(run_type, gh, false).wrap_err(crate::error::NoAutomaticRetry(
        "GitHub CLI skills update stopped".into(),
    ))
}

pub(crate) const SKILL_OUTPUT_LIMIT: u64 = 16 * 1024 * 1024;

fn github_batch(run_type: RunType, gh: &Path, strict: bool) -> Result<()> {
    if run_type.dry() {
        return run_type.execute(gh).args(["skill", "update", "--all"]).status_checked();
    }

    let (skills, inventory_warnings) = github_inventory(run_type, gh, strict)?;
    if strict {
        verify_github_cli_skills_coverage(0, inventory_warnings)?;
        if skills.iter().any(|skill| skill.source_url.trim().is_empty()) {
            bail!("Untracked GitHub skill installation");
        }
    }
    let (untracked, tracked) = skills
        .iter()
        .filter(|skill| !skill.pinned)
        .fold((0, 0), |(missing, tracked), skill| {
            if skill.source_url.trim().is_empty() {
                (missing + 1, tracked)
            } else {
                (missing, tracked + 1)
            }
        });
    for skill in skills
        .iter()
        .filter(|skill| !skill.pinned && skill.source_url.trim().is_empty())
    {
        println!("Unverified skill: {}", skill.name.escape_debug());
    }
    if tracked == 0 {
        verify_github_cli_skills_coverage(untracked, inventory_warnings)?;
        println!("No unpinned GitHub-tracked skills to update.");
        return Ok(());
    }

    crate::ctrlc::check()?;
    let ExecutorOutput::Wet(output) = run_type.execute(gh).args(["skill", "update", "--all"]).limited_output(
        std::time::Duration::MAX,
        SKILL_OUTPUT_LIMIT,
        None,
    )?
    else {
        unreachable!()
    };
    crate::command::display_output(&output)?;
    crate::ctrlc::check()?;
    verify_github_cli_skills_output(&output, untracked, inventory_warnings)?;
    if strict {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        crate::maintenance::skills::github_confirmed(
            &String::from_utf8_lossy(&output.stdout),
            &String::from_utf8_lossy(&output.stderr),
            |name| skills.iter().any(|row| !row.pinned && row.name == name),
        )?;
        let (after, warnings) = github_inventory(run_type, gh, true)?;
        verify_github_cli_skills_coverage(0, warnings)?;
        if skills != after {
            return Err(
                PartialStep("GitHub skill tracking, paths or pin state changed during the update".into()).into(),
            );
        }
    }
    Ok(())
}

pub(crate) fn github_inventory(
    run_type: RunType,
    gh: &Path,
    include_paths: bool,
) -> Result<(Vec<GithubCliSkillTracking>, usize)> {
    crate::ctrlc::check()?;
    let fields = if include_paths {
        "skillName,path,sourceURL,pinned"
    } else {
        "skillName,sourceURL,pinned"
    };
    // JSON describes GitHub tracking, not ownership by another installer. Do not
    // infer a repository or inject metadata into copies managed by another tool.
    let ExecutorOutput::Wet(inventory) = run_type
        .execute(gh)
        .args(["skill", "list", "--json", fields])
        .limited_output(std::time::Duration::from_secs(600), SKILL_OUTPUT_LIMIT, None)?
    else {
        unreachable!("inventory only runs for a live maintenance command");
    };
    std::io::stderr().lock().write_all(&inventory.stderr)?;
    if !inventory.status.success() {
        std::io::stdout().lock().write_all(&inventory.stdout)?;
        return Err(crate::command::output_error(&inventory, "gh skill list"));
    }
    let mut skills: Vec<GithubCliSkillTracking> = crate::strict_json::decode(&inventory.stdout)
        .wrap_err("Could not verify GitHub CLI skill tracking from JSON")?;
    if include_paths {
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        {
            use crate::maintenance::skills::{discovery, repository};
            discovery(
                skills
                    .iter()
                    .map(|row| (row.name.as_str(), Path::new(row.path.as_deref().unwrap_or_default()))),
            )?;
            for row in &skills {
                if !row.source_url.is_empty() {
                    repository(&row.source_url)?;
                }
            }
        }
        skills.sort_unstable();
    }
    crate::ctrlc::check()?;
    Ok((skills, github_cli_skills_warning_count(&inventory.stderr)))
}

#[derive(Deserialize, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct GithubCliSkillTracking {
    pub(crate) path: Option<String>,
    #[serde(rename = "skillName")]
    pub(crate) name: String,
    #[serde(rename = "sourceURL")]
    pub(crate) source_url: String,
    pinned: bool,
}

fn github_cli_skills_warning_count(output: &[u8]) -> usize {
    crate::command::diagnostic_lines(&String::from_utf8_lossy(output))
        .lines()
        .filter(|line| {
            let line = line.trim().to_ascii_lowercase();
            line.contains("has no github metadata")
                || line.starts_with("skipping ")
                || line.starts_with(['!', '⚠', '✗', '✘'])
                || line.starts_with("warning:")
                || line.starts_with("error:")
        })
        .count()
}

fn verify_github_cli_skills_output(
    output: &std::process::Output,
    untracked: usize,
    inventory_warnings: usize,
) -> Result<()> {
    // A real process failure must remain a failure, even if it also printed
    // metadata warnings or an optimistic "up to date" message.
    if !output.status.success() {
        return Err(crate::command::output_error(output, "gh skill update --all"));
    }
    let warnings = inventory_warnings
        + github_cli_skills_warning_count(&output.stdout)
        + github_cli_skills_warning_count(&output.stderr);
    verify_github_cli_skills_coverage(untracked, warnings)
}

fn verify_github_cli_skills_coverage(untracked: usize, warnings: usize) -> Result<()> {
    if untracked > 0 || warnings > 0 {
        let guidance = if untracked > 0 {
            " Run `gh skill list --json skillName,path,sourceURL,pinned` to identify affected unpinned entries \
             and verify which tool manages each before updating it."
        } else {
            ""
        };
        return Err(PartialStep(format!(
            "GitHub CLI skills update is incomplete: {untracked} unpinned skill(s) without GitHub metadata remain unverified; \
             {warnings} warning line(s) were reported.{guidance}"
        ))
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod github_cli_skills_output_tests {
    use super::{GithubCliSkillTracking, update_github_cli_skills, verify_github_cli_skills_output};
    use crate::error::{PartialStep, TopgradeError};
    use crate::execution_context::RunType;
    use std::path::Path;
    use std::process::{ExitStatus, Output};

    fn output(code: u32, stdout: &str, stderr: &str) -> Output {
        #[cfg(unix)]
        let status = {
            use std::os::unix::process::ExitStatusExt;
            ExitStatus::from_raw((code as i32) << 8)
        };
        #[cfg(windows)]
        let status = {
            use std::os::windows::process::ExitStatusExt;
            ExitStatus::from_raw(code)
        };
        Output {
            status,
            stdout: stdout.as_bytes().to_vec(),
            stderr: stderr.as_bytes().to_vec(),
        }
    }

    #[test]
    fn missing_metadata_and_up_to_date_are_partial_despite_exit_zero() {
        let output = output(
            0,
            "",
            "\u{1b}[33m!\u{1b}[0m example has no GitHub metadata\nAll skills are up to date.\n",
        );
        let error = verify_github_cli_skills_output(&output, 56, 0).unwrap_err();
        assert!(error.downcast_ref::<PartialStep>().is_some());
        assert!(error.to_string().contains("56 unpinned skill(s)"));
        assert!(error.to_string().contains("1 warning line(s)"));
        assert!(
            error
                .to_string()
                .contains("gh skill list --json skillName,path,sourceURL,pinned")
        );
        assert!(error.to_string().contains("verify which tool manages each"));
    }

    #[test]
    fn json_tracking_gaps_are_partial_even_without_a_text_warning() {
        let skills: Vec<GithubCliSkillTracking> =
            serde_json::from_str(r#"[{"skillName":"unknown-owner","sourceURL":"","pinned":false},{"skillName":"pinned","sourceURL":"","pinned":true}]"#).unwrap();
        let untracked = skills
            .iter()
            .filter(|skill| !skill.pinned && skill.source_url.trim().is_empty())
            .count();
        assert_eq!(untracked, 1);
        assert_eq!(skills[0].name, "unknown-owner");
        assert_eq!(skills[1].name, "pinned");
        assert!(
            verify_github_cli_skills_output(&output(0, "", "All skills are up to date.\n"), untracked, 0)
                .unwrap_err()
                .downcast_ref::<PartialStep>()
                .is_some()
        );
    }

    #[test]
    fn skipping_or_inventory_warning_prevents_clean_success() {
        for (stderr, inventory_warnings) in [("! Skipping example: could not resolve source\n", 0), ("", 1)] {
            assert!(
                verify_github_cli_skills_output(
                    &output(0, "All skills are up to date.\n", stderr),
                    0,
                    inventory_warnings
                )
                .unwrap_err()
                .downcast_ref::<PartialStep>()
                .is_some()
            );
        }
    }

    #[test]
    fn native_nonzero_preserves_failure_and_diagnostics() {
        let error = verify_github_cli_skills_output(&output(23, "partial progress\n", "! metadata warning\n"), 56, 0)
            .unwrap_err();
        match error.downcast_ref::<TopgradeError>().unwrap() {
            TopgradeError::ProcessFailedWithOutput(command, status, diagnostics) => {
                assert_eq!(command, "gh skill update --all");
                assert_eq!(status.code(), Some(23));
                assert!(diagnostics.contains("partial progress"));
                assert!(diagnostics.contains("metadata warning"));
            }
            other => panic!("Unexpected error: {other:?}"),
        }
    }

    #[test]
    fn clean_success_and_intentional_pins_remain_successful() {
        for text in [
            "All skills are up to date.\n",
            "Updated example\n",
            "Updated my-skipping-helper\n",
            "⊘ example is pinned to v1 (skipped)\nAll skills are up to date.\n",
        ] {
            verify_github_cli_skills_output(&output(0, "", text), 0, 0).unwrap();
        }
    }

    #[test]
    fn dry_run_never_starts_a_native_command_or_updater() {
        let missing_gh = Path::new("nonexistent-gh-skill-test-command");
        let missing_updater = Path::new("nonexistent-gh-skill-test-updater");
        for updater in [None, Some(missing_updater)] {
            update_github_cli_skills(RunType::Dry, missing_gh, updater).unwrap();
        }
    }
}

pub fn update_julia_packages(ctx: &ExecutionContext) -> Result<()> {
    let julia = require("julia")?;

    print_separator(t!("Julia Packages"));

    ctx.execute(julia)
        .arg(if ctx.config().julia_use_startup_file() {
            "--startup-file=yes"
        } else {
            "--startup-file=no"
        })
        .args(["-e", "using Pkg; Pkg.update()"])
        .status_checked()
}

pub fn run_helm_repo_update(ctx: &ExecutionContext) -> Result<()> {
    if ctx.config().helm_repository_native() {
        if ctx.config().helm_repository_updater().is_some() {
            bail!("Choose repository_native or repository_updater, not both");
        }
        print_separator("Helm");
        return run_verified_helm(ctx.run_type());
    }
    let helm = require("helm")?;
    print_separator("Helm");
    update_helm_repositories(ctx.run_type(), &helm, ctx.config().helm_repository_updater()).wrap_err(
        crate::error::NoAutomaticRetry("Helm repository update may have made changes".into()),
    )
}

fn run_verified_helm(run_type: RunType) -> Result<()> {
    if run_type.dry() {
        println!("Would verify Helm repository indexes");
        return Ok(());
    }
    crate::helm::run().wrap_err(crate::error::NoAutomaticRetry(
        "Helm repository verification stopped".into(),
    ))
}

fn update_helm_repositories(run_type: RunType, helm: &Path, updater: Option<&Path>) -> Result<()> {
    if let Some(updater) = updater {
        let updater = updater
            .to_str()
            .ok_or_else(|| eyre!("Helm repository updater path must be valid UTF-8"))?;
        return run_type
            .execute(shellexpand::tilde(updater).into_owned())
            .status_checked();
    }

    let output = run_type
        .execute(helm)
        .args(["repo", "update"])
        .output_checked_with(|output| {
            if output.status.success() || crate::helm::empty(output, true) {
                Ok(())
            } else {
                Err(())
            }
        })?;
    if crate::helm::empty(&output, true) {
        return Ok(());
    }
    crate::helm::verify_update(&output)
}

#[cfg(all(test, unix))]
mod helm_tests {
    use super::{update_github_cli_skills, update_helm_repositories};
    use crate::error::{DryRun, TopgradeError};
    use crate::execution_context::RunType;
    use std::fs;
    use std::os::unix::fs::PermissionsExt;
    use std::path::{Path, PathBuf};
    use tempfile::{TempDir, tempdir};

    fn fake_helm(body: &str) -> (TempDir, PathBuf, PathBuf) {
        let dir = tempdir().unwrap();
        let helm = dir.path().join("helm updater;literal");
        let calls = dir.path().join("calls");
        fs::write(
            &helm,
            format!("#!/bin/sh\nprintf x >> \"$(dirname \"$0\")/calls\"\n{body}\n"),
        )
        .unwrap();
        fs::set_permissions(&helm, fs::Permissions::from_mode(0o755)).unwrap();
        (dir, helm, calls)
    }

    fn call_count(path: &Path) -> usize {
        if path.try_exists().unwrap() {
            fs::read(path).unwrap().len()
        } else {
            0
        }
    }

    #[test]
    fn github_cli_native_skills_update_keeps_all_arguments() {
        let (_dir, gh, calls) = fake_helm(
            r#"test "$1" = skill || exit 99
case "$2" in
list)
  test "$#" = 4 && test "$3" = --json && test "$4" = skillName,sourceURL,pinned || exit 99
  printf '[{"skillName":"example","sourceURL":"https://github.com/example/skills","pinned":false}]\n'
  ;;
update)
  test "$#" = 3 && test "$3" = --all || exit 99
  printf 'All skills are up to date.\n' >&2
  ;;
*) exit 99 ;;
esac"#,
        );
        update_github_cli_skills(RunType::Wet, &gh, None).unwrap();
        assert_eq!(call_count(&calls), 2);
    }

    #[test]
    fn github_cli_skills_skips_native_update_when_no_tracked_skill_is_eligible() {
        for (inventory, partial) in [
            (r#"[]"#, false),
            (
                r#"[{"skillName":"example","sourceURL":"https://github.com/example/skills","pinned":true}]"#,
                false,
            ),
            (r#"[{"skillName":"unknown-owner","sourceURL":"","pinned":false}]"#, true),
        ] {
            let script = format!("test \"$2\" = list || exit 99\nprintf '%s\\n' '{inventory}'");
            let (_dir, gh, calls) = fake_helm(&script);
            let result = update_github_cli_skills(RunType::Wet, &gh, None);
            if partial {
                assert!(
                    result
                        .unwrap_err()
                        .downcast_ref::<crate::error::PartialStep>()
                        .is_some()
                );
            } else {
                result.unwrap();
            }
            assert_eq!(call_count(&calls), 1);
        }
    }

    #[test]
    fn github_cli_skills_inventory_failure_does_not_start_an_update() {
        let (_dir, gh, calls) = fake_helm("echo 'inventory unavailable' >&2\nexit 23");
        let error = update_github_cli_skills(RunType::Wet, &gh, None).unwrap_err();
        match error.downcast_ref::<TopgradeError>().unwrap() {
            TopgradeError::ProcessFailedWithOutput(_, status, diagnostics) => {
                assert_eq!(status.code(), Some(23));
                assert!(diagnostics.contains("inventory unavailable"));
            }
            other => panic!("Unexpected error: {other:?}"),
        }
        assert_eq!(call_count(&calls), 1);
    }

    #[test]
    fn github_cli_skills_updater_is_literal_and_failure_never_falls_back() {
        let (_native_dir, gh, native_calls) = fake_helm("exit 99");
        for code in [0, 23] {
            let (_dir, updater, calls) = fake_helm(&format!("test \"$#\" = 0 || exit 99\nexit {code}"));
            let result = update_github_cli_skills(RunType::Wet, &gh, Some(&updater));
            assert_eq!(result.is_ok(), code == 0);
            if let Err(error) = result {
                match error.downcast_ref::<TopgradeError>().unwrap() {
                    TopgradeError::ProcessFailed(_, status) => assert_eq!(status.code(), Some(code)),
                    other => panic!("Unexpected error: {other:?}"),
                }
            }
            assert_eq!(call_count(&calls), 1);
            assert_eq!(call_count(&native_calls), 0);
        }
    }

    #[test]
    fn github_cli_missing_skills_updater_never_falls_back() {
        let (dir, gh, native_calls) = fake_helm("exit 99");
        let missing = dir.path().join("missing updater;literal");
        assert!(update_github_cli_skills(RunType::Wet, &gh, Some(&missing)).is_err());
        assert_eq!(call_count(&native_calls), 0);
    }

    #[test]
    fn github_cli_skills_dry_run_executes_neither_native_nor_updater() {
        let (_native_dir, gh, native_calls) = fake_helm("exit 99");
        let (_dir, updater, calls) = fake_helm("exit 23");
        for path in [None, Some(updater.as_path())] {
            update_github_cli_skills(RunType::Dry, &gh, path).unwrap();
        }
        assert_eq!(call_count(&calls), 0);
        assert_eq!(call_count(&native_calls), 0);
    }

    #[test]
    fn native_success_executes_once_with_repository_arguments() {
        let (_dir, helm, calls) = fake_helm(
            r#"test "$#" = 2 && test "$1" = repo && test "$2" = update || exit 99
printf 'repositories updated\n'"#,
        );
        update_helm_repositories(RunType::Wet, &helm, None).unwrap();
        assert_eq!(call_count(&calls), 1);
    }

    #[test]
    fn native_failure_executes_once_and_preserves_diagnostics() {
        let (_dir, helm, calls) = fake_helm("echo 'unexpected EOF' >&2\nexit 23");
        let error = update_helm_repositories(RunType::Wet, &helm, None).unwrap_err();
        assert_eq!(call_count(&calls), 1);
        assert!(format!("{error:?}").contains("unexpected EOF"));
        match error.downcast_ref::<TopgradeError>().unwrap() {
            TopgradeError::ProcessFailedWithOutput(_, status, stderr) => {
                assert_eq!(status.code(), Some(23));
                assert!(stderr.contains("unexpected EOF"));
            }
            other => panic!("Unexpected error: {other:?}"),
        }
    }

    #[test]
    fn no_repositories_is_a_single_noop() {
        for body in [
            "echo 'Error: no repositories found. You must add one before updating' >&2\nexit 1",
            "echo 'no repositories found'\nexit 1",
        ] {
            let (_dir, helm, calls) = fake_helm(body);
            update_helm_repositories(RunType::Wet, &helm, None).unwrap();
            assert_eq!(call_count(&calls), 1);
        }
    }

    #[test]
    fn native_dry_run_does_not_execute() {
        let (_dir, helm, calls) = fake_helm("exit 23");
        let error = update_helm_repositories(RunType::Dry, &helm, None).unwrap_err();
        assert!(error.downcast_ref::<DryRun>().is_some());
        assert_eq!(call_count(&calls), 0);
    }

    #[test]
    fn configured_updater_is_a_literal_executable_without_shell_or_native_fallback() {
        let (_native_dir, helm, native_calls) = fake_helm("exit 99");
        for code in [0, 23] {
            let (_dir, updater, calls) = fake_helm(&format!("test \"$#\" = 0 || exit 99\nexit {code}"));
            let result = update_helm_repositories(RunType::Wet, &helm, Some(&updater));
            assert_eq!(result.is_ok(), code == 0);
            assert_eq!(call_count(&calls), 1);
            assert_eq!(call_count(&native_calls), 0);
        }
    }

    #[test]
    fn configured_updater_dry_run_does_not_execute() {
        let (_dir, updater, calls) = fake_helm("exit 23");
        update_helm_repositories(RunType::Dry, Path::new("helm"), Some(&updater)).unwrap();
        assert_eq!(call_count(&calls), 0);
    }
}

pub fn run_stew(ctx: &ExecutionContext) -> Result<()> {
    let stew = require("stew")?;

    print_separator("stew");
    ctx.execute(stew).args(["upgrade", "--all"]).status_checked()
}

pub fn run_bob(ctx: &ExecutionContext) -> Result<()> {
    let bob = require("bob")?;

    print_separator("Bob");

    ctx.execute(bob).args(["update", "--all"]).status_checked()
}

pub fn run_certbot(ctx: &ExecutionContext) -> Result<()> {
    let certbot = require("certbot")?;

    print_separator("Certbot");

    let sudo = ctx.require_sudo()?;
    sudo.execute(ctx, &certbot)?.arg("renew").status_checked()
}

/// Run `$ freshclam` to update ClamAV signature database
///
/// doc: https://docs.clamav.net/manual/Usage/SignatureManagement.html#freshclam
pub fn run_freshclam(ctx: &ExecutionContext) -> Result<()> {
    let freshclam = require("freshclam")?;

    #[cfg(target_os = "linux")]
    if let Ok(systemctl) = require("systemctl") {
        for unit in ["clamav-freshclam.service", "clamav-freshclam-once.timer"] {
            if ctx
                .execute(&systemctl)
                .always()
                .args(["is-active", "--quiet", unit])
                .status_checked()
                .is_ok()
            {
                return Err(SkipStep("ClamAV freshclam autoupdate is active via systemd".to_string()).into());
            }
        }
    }

    print_separator(t!("Update ClamAV Database (FreshClam)"));

    #[cfg(windows)]
    if ctx.config().clamav_user_config() {
        let config = freshclam_user_config_arg(env::var_os("LOCALAPPDATA").map(PathBuf::from))?;
        return ctx.execute(&freshclam).arg(config).status_checked();
    }

    let output = ctx.execute(&freshclam).output()?;
    let output = match output {
        ExecutorOutput::Wet(output) => output,
        ExecutorOutput::Dry => return Ok(()), // In a dry run, just exit after running without sudo
    };

    // Check if running without sudo was successful
    if output.status.success() {
        // Success, so write the output and exit
        std::io::stdout().lock().write_all(&output.stdout)?;
        std::io::stderr().lock().write_all(&output.stderr)?;
        return Ok(());
    }

    // Since running without sudo failed (hopefully due to permission errors), try running with sudo.
    debug!(
        "`freshclam` (without sudo) resulted in error: {}",
        crate::command::describe_output(&output)
    );
    let sudo = ctx.require_sudo()?;

    match sudo.execute(ctx, freshclam)?.status_checked() {
        Ok(()) => Ok(()), // Success! The output of only the sudo'ed process is written.
        Err(err) => {
            // Error! We add onto the error the output of running without sudo for more information.
            Err(err.wrap_err(format!(
                "Running `freshclam` with sudo failed as well as running without sudo. Output without sudo: {}",
                crate::command::describe_output(&output)
            )))
        }
    }
}

#[cfg(any(windows, test))]
fn freshclam_user_config_arg(local_app_data: Option<PathBuf>) -> Result<OsString> {
    let local_app_data = local_app_data
        .filter(|path| path.is_absolute())
        .ok_or_eyre("ClamAV user configuration requires an absolute LOCALAPPDATA")?;
    let directory = local_app_data.join("ClamAV");
    let config = directory.join("freshclam.conf");
    for (path, is_directory) in [(&directory, true), (&config, false)] {
        let metadata = fs::symlink_metadata(path).wrap_err("Could not inspect the per-user FreshClam configuration")?;
        #[cfg(windows)]
        {
            use std::os::windows::fs::MetadataExt as _;
            const REPARSE_POINT: u32 = 0x400;
            if metadata.file_attributes() & REPARSE_POINT != 0 {
                bail!("The ClamAV directory and FreshClam configuration must not be reparse points");
            }
        }
        let regular = if is_directory {
            metadata.is_dir()
        } else {
            metadata.is_file()
        };
        if !regular {
            bail!("Expected a regular ClamAV directory and FreshClam configuration file");
        }
    }
    let mut arg = OsString::from("--config-file=");
    arg.push(config);
    Ok(arg)
}

#[test]
fn freshclam_user_config_validates_the_file_and_keeps_spaces_in_one_arg() -> Result<()> {
    let local_app_data = tempfile::Builder::new().prefix("synthetic local data ").tempdir()?;
    let path = local_app_data.path().to_path_buf();
    let directory = path.join("ClamAV");
    let config = directory.join("freshclam.conf");
    assert!(freshclam_user_config_arg(None).is_err());
    assert!(freshclam_user_config_arg(Some(PathBuf::from("relative"))).is_err());
    assert!(freshclam_user_config_arg(Some(path.clone())).is_err());
    fs::create_dir_all(&config)?;
    assert!(freshclam_user_config_arg(Some(path.clone())).is_err());
    fs::remove_dir(&config)?;
    fs::write(&config, "# Synthetic test configuration\n")?;
    let mut expected = OsString::from("--config-file=");
    expected.push(config);
    assert_eq!(freshclam_user_config_arg(Some(path))?, expected);
    Ok(())
}

#[cfg(unix)]
#[test]
fn freshclam_user_config_rejects_linked_directory_and_file() -> Result<()> {
    use std::os::unix::fs::symlink;

    let home = tempdir()?;
    let path = home.path();
    let directory = path.join("ClamAV");
    let target = path.join("fixture");
    fs::create_dir(&target)?;
    fs::write(target.join("freshclam.conf"), "# Synthetic test configuration\n")?;
    symlink(&target, &directory)?;
    assert!(freshclam_user_config_arg(Some(path.to_path_buf())).is_err());

    fs::remove_file(&directory)?;
    fs::create_dir(&directory)?;
    symlink(target.join("freshclam.conf"), directory.join("freshclam.conf"))?;
    assert!(freshclam_user_config_arg(Some(path.to_path_buf())).is_err());
    Ok(())
}

/// Involve `pio upgrade` to update PlatformIO core.
pub fn run_platform_io(ctx: &ExecutionContext) -> Result<()> {
    // We check the full path, because by default the binary is not in `PATH`:
    // https://github.com/topgrade-rs/topgrade/issues/754#issuecomment-2020537559
    // We still use the PATH version if available, because the python executable used can differ
    //  based on which is used.
    #[cfg(unix)]
    fn bin_path() -> PathBuf {
        HOME_DIR.join(".platformio/penv/bin/pio")
    }
    #[cfg(windows)]
    fn bin_path() -> PathBuf {
        HOME_DIR.join(".platformio/penv/Scripts/pio.exe")
    }

    let bin_path = require("pio").or_else(|_| require(bin_path()))?;

    print_separator("PlatformIO Core");

    ctx.execute(bin_path).arg("upgrade").status_checked()
}

/// Run `lensfun-update-data` to update lensfun database.
///
/// `sudo` will be used if `use_sudo` configuration entry is set to true.
pub fn run_lensfun_update_data(ctx: &ExecutionContext) -> Result<()> {
    const EXIT_CODE_WHEN_NO_UPDATE: i32 = 1;

    let lensfun_update_data = require("lensfun-update-data")?;

    print_separator("Lensfun's database update");

    if ctx.config().lensfun_use_sudo() {
        let sudo = ctx.require_sudo()?;
        sudo.execute(ctx, &lensfun_update_data)?
            // `lensfun-update-data` returns 1 when there is no update available
            // which should be considered success
            .status_checked_with_codes(&[EXIT_CODE_WHEN_NO_UPDATE])
    } else {
        ctx.execute(lensfun_update_data)
            .status_checked_with_codes(&[EXIT_CODE_WHEN_NO_UPDATE])
    }
}

pub fn run_pre_commit_gc(ctx: &ExecutionContext) -> Result<()> {
    let pre_commit = require("pre-commit")?;

    if !ctx.config().cleanup() {
        return Err(SkipStep("Cleanup is disabled".to_string()).into());
    }

    print_separator("pre-commit gc");

    ctx.execute(pre_commit).arg("gc").status_checked()
}

pub fn run_poetry(ctx: &ExecutionContext) -> Result<()> {
    let poetry = require("poetry")?;

    #[cfg(unix)]
    fn get_interpreter(poetry: &PathBuf) -> Result<(PathBuf, Option<OsString>)> {
        // Parse the standard Unix shebang line: #!interpreter [optional-arg]
        // Spaces and tabs on either side of interpreter are ignored.

        use std::ffi::OsStr;
        use std::os::unix::ffi::OsStrExt;

        static SHEBANG_REGEX: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r"^#![ \t]*([^ \t\n]+)(?:[ \t]+([^\n]+)?)?").unwrap());

        let script = fs::read(poetry)?;
        if let Some(c) = SHEBANG_REGEX.captures(&script) {
            let interpreter = OsStr::from_bytes(&c[1]).into();
            let args = c.get(2).map(|args| OsStr::from_bytes(args.as_bytes()).into());
            return Ok((interpreter, args));
        }

        Err(eyre!("Could not find shebang"))
    }
    #[cfg(windows)]
    fn get_interpreter(poetry: &PathBuf) -> Result<(PathBuf, Option<OsString>)> {
        // Parse the shebang line from scripts using https://bitbucket.org/vinay.sajip/simple_launcher,
        // such as those created by pip. In contrast to Unix shebang lines, interpreter paths can
        // contain spaces, if they are double-quoted.

        use std::str;

        static SHEBANG_REGEX: LazyLock<Regex> =
            LazyLock::new(|| Regex::new(r#"^#![ \t]*(?:"([^"\n]+)"|([^" \t\n]+))(?:[ \t]+([^\n]+)?)?"#).unwrap());

        let data = fs::read(poetry)?;

        let pos = match data.windows(4).rposition(|b| b == b"PK\x05\x06") {
            Some(i) => i,
            None => bail!("Not a ZIP archive"),
        };

        let cdr_size = match data.get(pos + 12..pos + 16) {
            Some(b) => u32::from_le_bytes(b.try_into().unwrap()) as usize,
            None => bail!("Invalid CDR size"),
        };
        let cdr_offset = match data.get(pos + 16..pos + 20) {
            Some(b) => u32::from_le_bytes(b.try_into().unwrap()) as usize,
            None => bail!("Invalid CDR offset"),
        };
        if pos < cdr_size + cdr_offset {
            bail!("Invalid ZIP archive");
        }
        let arc_pos = pos - cdr_size - cdr_offset;
        match data[..arc_pos].windows(2).rposition(|b| b == b"#!") {
            Some(l) => {
                let line = &data[l..arc_pos - 1];
                if let Some(c) = SHEBANG_REGEX.captures(line) {
                    let interpreter = c.get(1).or_else(|| c.get(2)).unwrap();
                    // shebang line should be valid utf8
                    let interpreter = str::from_utf8(interpreter.as_bytes())?.into();
                    let args = match c.get(3) {
                        Some(args) => Some(str::from_utf8(args.as_bytes())?.into()),
                        None => None,
                    };
                    Ok((interpreter, args))
                } else {
                    Err(eyre!("Invalid shebang line"))
                }
            }
            None => Err(eyre!("Could not find shebang")),
        }
    }

    if ctx.config().poetry_force_self_update() {
        debug!("forcing poetry self update");
    } else {
        let (interp, interp_args) = get_interpreter(&poetry)
            .map_err(|e| SkipStep(format!("Could not find interpreter for {}: {}", poetry.display(), e)))?;
        debug!(
            "poetry interpreter: {:?}, args: {:?}",
            interp,
            studio_core::diagnostics::arguments(&interp_args)
        );

        let check_official_install_script = "import sys; from os import path; print('Y') if path.isfile(path.join(sys.prefix, 'poetry_env')) else print('N')";

        let output = ctx
            .execute(&interp)
            .always()
            .arg_if_some(interp_args, |args| args)
            .args(["-c", check_official_install_script])
            .output_checked_utf8()?;

        let stdout = output.stdout.trim();
        let official_install = match stdout {
            "N" => false,
            "Y" => true,
            _ => {
                return Err(eyre!(output_changed_message!(
                    format!(r#"<poetry interpreter> -c "{check_official_install_script}""#),
                    "expected 'Y' or 'N'"
                )));
            }
        };

        debug!("poetry is official install: {}", official_install);

        if !official_install {
            return Err(SkipStep("Not installed with the official script".to_string()).into());
        }
    }

    print_separator("Poetry");
    ctx.execute(&poetry).args(["self", "update"]).status_checked()
}

mod uv;
pub use uv::run_uv;

/// Involve `zvm upgrade` to update ZVM
pub fn run_zvm(ctx: &ExecutionContext) -> Result<()> {
    let zvm = require("zvm")?;

    print_separator("ZVM");

    ctx.execute(zvm).arg("upgrade").status_checked()
}

fn bun_is_canary(revision: &str) -> Result<bool> {
    let version = Version::parse(revision.trim()).wrap_err("Invalid bun --revision output")?;
    Ok(version.pre.as_str().split('.').next() == Some("canary"))
}

fn verify_bun_channel(before: &str, after: &str) -> Result<()> {
    if bun_is_canary(before)? != bun_is_canary(after)? {
        bail!("Bun changed release channel during upgrade: {before} -> {after}");
    }
    Ok(())
}

pub fn run_bun(ctx: &ExecutionContext) -> Result<()> {
    let bun = require("bun")?;

    // From the official install script (both install.sh and install.ps1), Bun uses
    // the path set in this variable as the install root, and it defaults to
    // `$HOME/.bun`
    //
    // UNIX: https://bun.sh/install.sh
    // Windows: https://bun.sh/install.ps1
    let bun_install_env = env::var("BUN_INSTALL")
        .map(PathBuf::from)
        .unwrap_or(HOME_DIR.join(".bun"));

    // If `bun` is a descendant of `bun_install_env`, then Bun is installed
    // through the official script
    if bun_install_env.as_os_str().is_empty() || !bun.starts_with(&bun_install_env) {
        return Err(SkipStep("Not installed through the official script".to_string()).into());
    }
    print_separator("Bun");
    let revision = || -> Result<String> {
        let output = ctx.execute(&bun).always().arg("--revision").output_checked_utf8()?;
        Ok(output.stdout.trim().to_owned())
    };
    let before = revision()?;
    let mut upgrade = ctx.execute(&bun);
    upgrade.arg("upgrade");
    if bun_is_canary(&before)? {
        upgrade.arg("--canary");
    }
    upgrade.status_checked()?;
    if !ctx.run_type().dry() {
        let after = revision()?;
        verify_bun_channel(&before, &after)?;
        crate::summary::verified("Bun", &before, &after);
        println!("Bun: {after}");
    }
    Ok(())
}

#[cfg(test)]
mod bun_tests {
    use super::*;

    #[test]
    fn channel_is_determined_by_prerelease_not_build_metadata() -> Result<()> {
        assert!(bun_is_canary("1.5.0-canary.1+abc1234\r\n")?);
        assert!(!bun_is_canary("1.4.5+canary")?);
        assert!(!bun_is_canary("1.4.5-canaryish")?);
        assert!(bun_is_canary("unknown").is_err());
        Ok(())
    }

    #[test]
    fn channel_check_allows_new_commits_and_detects_channel_switches() -> Result<()> {
        let preview = "1.5.0-canary.1+abc1234";
        verify_bun_channel(preview, "1.5.0-canary.1+ffeedd0")?;
        verify_bun_channel("1.4.4+abc1234", "1.4.5")?;
        assert!(verify_bun_channel(preview, "1.4.5").is_err());
        assert!(verify_bun_channel("1.4.5", preview).is_err());
        assert!(verify_bun_channel(preview, "").is_err());
        Ok(())
    }
}

pub fn run_zigup(ctx: &ExecutionContext) -> Result<()> {
    let zigup = require("zigup")?;
    let config = ctx.config();

    print_separator("zigup");

    let mut path_args = Vec::new();
    if let Some(path) = config.zigup_path_link() {
        path_args.push("--path-link".to_owned());
        path_args.push(shellexpand::tilde(path).into_owned());
    }
    if let Some(path) = config.zigup_install_dir() {
        path_args.push("--install-dir".to_owned());
        path_args.push(shellexpand::tilde(path).into_owned());
    }

    for zig_version in config.zigup_target_versions() {
        ctx.execute(&zigup)
            .args(&path_args)
            .arg("fetch")
            .arg(&zig_version)
            .status_checked()?;

        if config.zigup_cleanup() {
            ctx.execute(&zigup)
                .args(&path_args)
                .arg("keep")
                .arg(&zig_version)
                .status_checked()?;
        }
    }

    if config.zigup_cleanup() {
        ctx.execute(zigup).args(&path_args).arg("clean").status_checked()?;
    }

    Ok(())
}

pub fn run_jetbrains_toolbox(ctx: &ExecutionContext) -> Result<()> {
    let installation = find_jetbrains_toolbox();
    let installation = match installation {
        Err(FindError::NotFound) => {
            // Skip
            return Err(SkipStep(format!("{}", t!("No JetBrains Toolbox installation found"))).into());
        }
        Err(FindError::NoDesktopFile(_)) => {
            // Skip: the JetBrains/Toolbox directory exists but no Toolbox binary or desktop
            // file is present. This can happen when Toolbox running on another machine remotely
            // installed an IDE here, leaving the directory behind without a local Toolbox.
            return Err(SkipStep(format!("{}", t!("No JetBrains Toolbox installation found"))).into());
        }
        Err(FindError::UnsupportedOS(os)) => {
            // Skip
            return Err(SkipStep(format!("{}", t!("Unsupported operating system {os}", os = os))).into());
        }
        Err(e) => {
            // Unexpected error
            println!(
                "{}",
                t!("jetbrains-toolbox-updater encountered an unexpected error during finding:")
            );
            println!("{e:?}");
            return Err(StepFailed.into());
        }
        Ok(installation) => installation,
    };

    print_separator("JetBrains Toolbox");

    if ctx.run_type().dry() {
        println!("Dry running jetbrains-toolbox-updater");
        return Ok(());
    }

    if let Err(e) = update_jetbrains_toolbox(installation) {
        // Unexpected error
        println!(
            "{}",
            t!("jetbrains-toolbox-updater encountered an unexpected error during updating:")
        );
        println!("{e:?}");
        return Err(StepFailed.into());
    }

    #[cfg(unix)]
    if ctx.config().cleanup() {
        let path = XDG_DIRS.cache_dir().join("JetBrains/Toolbox/download");
        if path.exists() {
            println!("Removing download cache at {}", path.display());
            remove_dir_all(&path)?;
        }
    }

    Ok(())
}

fn run_jetbrains_ide_generic<const IS_JETBRAINS: bool>(ctx: &ExecutionContext, bin: PathBuf, name: &str) -> Result<()> {
    let prefix = if IS_JETBRAINS { "JetBrains " } else { "" };
    print_separator(format!("{prefix}{name} plugins"));

    // The `update` command is undocumented, but tested on all of the below.
    let output = ctx.execute(&bin).arg("update").output()?;
    let output = match output {
        ExecutorOutput::Dry => return Ok(()),
        ExecutorOutput::Wet(output) => output,
    };
    // Write the output which we swallowed in all cases
    std::io::stdout().lock().write_all(&output.stdout)?;
    std::io::stderr().lock().write_all(&output.stderr)?;

    let stdout = String::from_utf8(output.stdout.clone()).wrap_err("Expected valid UTF-8 output")?;

    // "Only one instance of RustRover can be run at a time."
    if stdout.contains("Only one instance of ") && stdout.contains(" can be run at a time.") {
        // It's always paired with status code 1
        let status_code = output
            .status
            .code()
            .ok_or_eyre("Failed to get status code; was killed with signal")?;
        if status_code != 1 {
            bail!(
                "Expected status code 1 ('Only one instance of <IDE> can be run at a time.'), but found status code {}. Output: {}",
                status_code,
                crate::command::describe_output(&output)
            );
        }
        // Don't crash, but don't be silent either
        warn!("{name} is already running, can't update it now.");
        Err(SkipStep(format!("{name} is already running, can't update it now.")).into())
    } else if !output.status.success() {
        // Unknown failure
        Err(eyre!(
            "Running `{bin:?} update` failed. Output: {}",
            crate::command::describe_output(&output)
        ))
    } else {
        // Success. Output was already written above
        Ok(())
    }
}

fn run_jetbrains_ide(ctx: &ExecutionContext, bin: PathBuf, name: &str) -> Result<()> {
    run_jetbrains_ide_generic::<true>(ctx, bin, name)
}

enum Studio {
    AndroidStudio(PathBuf),
    WordPressStudio(PathBuf),
}

impl Studio {
    fn android_studio(self) -> Result<PathBuf> {
        match self {
            Studio::AndroidStudio(studio) => Ok(studio),
            Studio::WordPressStudio(studio) => Err(SkipStep(format!(
                "Command `{}` points to WordPress Studio CLI, not Android Studio",
                studio.display()
            ))
            .into()),
        }
    }

    fn get(ctx: &ExecutionContext) -> Result<Self> {
        let studio = require("studio")?;

        // Check if `studio --help` mentions "WordPress Studio". Android Studio does not, WordPress Studio does.
        let output = ctx.execute(&studio).always().arg("--help").output_checked_utf8()?;

        if output.stdout.contains("WordPress Studio") {
            debug!("Detected `studio` as WordPress Studio");
            Ok(Self::WordPressStudio(studio))
        } else {
            debug!("Detected `studio` as Android Studio");
            Ok(Self::AndroidStudio(studio))
        }
    }
}

pub fn run_android_studio(ctx: &ExecutionContext) -> Result<()> {
    let studio = Studio::get(ctx)
        .and_then(|x| x.android_studio())
        .or_else(|_| require_one(["android-studio", "android-studio-beta", "android-studio-canary"]))?;

    // We don't use `run_jetbrains_ide` here because that would print "JetBrains Android Studio",
    //  which is incorrect as Android Studio is made by Google. Just "Android Studio" is fine.
    run_jetbrains_ide_generic::<false>(ctx, studio, "Android Studio")
}

pub fn run_jetbrains_aqua(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, Aqua::get(ctx)?.jetbrains_aqua()?, "Aqua")
}

pub fn run_jetbrains_clion(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require_one(["clion", "clion-eap"])?, "CLion")
}

pub fn run_jetbrains_datagrip(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require_one(["datagrip", "datagrip-eap"])?, "DataGrip")
}

pub fn run_jetbrains_dataspell(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require_one(["dataspell", "dataspell-eap"])?, "DataSpell")
}

pub fn run_jetbrains_gateway(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(
        ctx,
        require_one(["gateway", "jetbrains-gateway", "jetbrains-gateway-eap"])?,
        "Gateway",
    )
}

pub fn run_jetbrains_goland(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require_one(["goland", "goland-eap"])?, "GoLand")
}

pub fn run_jetbrains_idea(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(
        ctx,
        require_one([
            "idea",
            "intellij-idea-ultimate-edition",
            "intellij-idea-ultimate",
            "intellij-idea-community-edition",
            "intellij-idea-community",
        ])?,
        "IntelliJ IDEA",
    )
}

pub fn run_jetbrains_mps(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require_one(["mps", "jetbrains-mps"])?, "MPS")
}

pub fn run_jetbrains_phpstorm(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require("phpstorm")?, "PhpStorm")
}

pub fn run_jetbrains_pycharm(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(
        ctx,
        require_one(["pycharm", "pycharm-professional", "pycharm-eap"])?,
        "PyCharm",
    )
}

pub fn run_jetbrains_rider(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require_one(["rider", "rider-eap"])?, "Rider")
}

pub fn run_jetbrains_rubymine(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(
        ctx,
        require_one(["rubymine", "jetbrains-rubymine", "rubymine-eap"])?,
        "RubyMine",
    )
}

pub fn run_jetbrains_rustrover(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require_one(["rustrover", "rustrover-eap"])?, "RustRover")
}

pub fn run_jetbrains_webstorm(ctx: &ExecutionContext) -> Result<()> {
    run_jetbrains_ide(ctx, require_one(["webstorm", "webstorm-eap"])?, "WebStorm")
}

pub fn run_yazi(ctx: &ExecutionContext) -> Result<()> {
    let ya = require("ya")?;

    print_separator("Yazi packages");

    ctx.execute(ya).args(["pkg", "upgrade"]).status_checked()
}

const INVENTORY_LIMIT: u64 = 16 * 1024 * 1024;

/// An inspection cannot authorize a write with a partial or ambiguous document.
/// Only the caller knows which non-zero statuses still describe a complete inventory.
fn json_probe<T: serde::de::DeserializeOwned>(
    command: &mut crate::executor::Executor,
    name: &str,
    codes: &[i32],
) -> Result<T> {
    let ExecutorOutput::Wet(output) =
        command.limited_output(std::time::Duration::from_secs(60), INVENTORY_LIMIT, None)?
    else {
        return Err(crate::error::DryRun().into());
    };
    if !output.status.code().is_some_and(|code| codes.contains(&code)) {
        bail!("{name} failed ({})", output.status);
    }
    crate::strict_json::decode(&output.stdout).map_err(|_| {
        crate::error::NoAutomaticRetry(format!("{name} returned invalid, ambiguous or incomplete JSON")).into()
    })
}

#[derive(Deserialize)]
struct TypstInfo {
    build: TypstBuild,
}

#[derive(Deserialize)]
struct TypstBuild {
    settings: TypstSettings,
}

#[derive(Deserialize)]
#[serde(rename_all = "kebab-case")]
struct TypstSettings {
    self_update: bool,
}

pub fn run_typst(ctx: &ExecutionContext) -> Result<()> {
    let typst = require("typst")?;

    let info: TypstInfo = json_probe(
        ctx.execute(&typst).always().args(["info", "-f", "json"]),
        "typst info -f json",
        &[0],
    )?;
    if !info.build.settings.self_update {
        return Err(SkipStep("This build of typst does not have self-update enabled".to_string()).into());
    }

    print_separator("Typst");

    crate::ctrlc::check()?;
    ctx.execute(typst)
        .args(["update"])
        .status_checked()
        .wrap_err(crate::error::NoAutomaticRetry("Typst update failed".into()))
}

pub fn run_claude_code(ctx: &ExecutionContext) -> Result<()> {
    let claude = require("claude")?;

    print_separator("Claude Code");

    ctx.execute(&claude)
        .arg("update")
        .status_checked()
        .wrap_err(crate::error::NoAutomaticRetry(
            "Claude's native updater failed; see its diagnostic above".into(),
        ))
}

mod claude_marketplace;

pub fn run_claude_code_plugins(ctx: &ExecutionContext) -> Result<()> {
    #[derive(Deserialize)]
    struct ClaudeMarketplace {
        name: String,
    }

    let claude = require("claude")?;

    print_separator("Claude Code Plugins");

    let entries: Vec<ClaudeMarketplace> = json_probe(
        ctx.execute(&claude).args(["plugin", "marketplace", "list", "--json"]),
        "claude plugin marketplace list --json",
        &[0],
    )?;
    let mut marketplaces = HashSet::new();
    for entry in entries {
        if entry.name.trim().is_empty() || !marketplaces.insert(entry.name) {
            return Err(crate::error::NoAutomaticRetry("Empty or duplicate Claude marketplace".into()).into());
        }
    }
    let directory_skipped = claude_marketplace::refresh(ctx, &claude, &marketplaces)?;
    let plugins = claude_marketplace::inventory(ctx, &claude, &marketplaces).wrap_err(
        crate::error::NoAutomaticRetry("Invalid Claude plugin inventory after marketplace refresh".into()),
    )?;

    let mut success = true;
    for plugin in &plugins {
        crate::ctrlc::check()?;
        let mut cmd = ctx.execute(&claude);
        cmd.args(["plugin", "update", &plugin.id, "--scope", &plugin.scope]);

        if let Some(path) = &plugin.project_path {
            // Claude Code keeps project installs of deleted projects (e.g. removed worktrees) in its list
            if !path.is_dir() {
                debug!(
                    "Skipping plugin {}: project {} no longer exists",
                    plugin.id,
                    path.display()
                );
                continue;
            }
            cmd.current_dir(path);
        }
        if let Err(e) = cmd.status_checked() {
            error!("Updating plugin {} failed: {e}", plugin.id);
            success = false;
        }
    }

    if success {
        if directory_skipped {
            Err(
                PartialStep("Claude plugins checked; Anthropic Directory (built in) could not be refreshed".into())
                    .into(),
            )
        } else {
            Ok(())
        }
    } else {
        Err(crate::error::NoAutomaticRetry(
            "One or more Claude plugins failed to update after the marketplaces were refreshed".into(),
        )
        .into())
    }
}

fn codex_is_app_bundle(path: &Path) -> bool {
    path.components()
        .any(|part| part.as_os_str() == OsStr::new("ChatGPT.app"))
}

#[cfg(test)]
#[test]
fn codex_desktop_bundle_is_not_a_standalone_installation() {
    assert!(codex_is_app_bundle(Path::new(
        "/Applications/ChatGPT.app/Contents/Resources/codex-cli/bin/codex"
    )));
    assert!(!codex_is_app_bundle(Path::new("/home/user/.local/bin/codex")));
    assert!(!codex_is_app_bundle(Path::new(
        "/home/user/.local/share/codex/bin/codex"
    )));
}

pub fn run_codex(ctx: &ExecutionContext) -> Result<()> {
    let codex = require("codex")?;

    // A launcher in ~/.local/bin may be a symlink into the independently
    // updated ChatGPT desktop app. Its bundled CLI cannot self-update.
    let resolved = fs::canonicalize(&codex).wrap_err("Resolve installed Codex launcher")?;
    if codex_is_app_bundle(&resolved) {
        return Err(SkipStep("Codex is bundled with ChatGPT; update the desktop app instead".into()).into());
    }

    // Standalone installations under ~/.local/bin can self-update.
    let local_bin = HOME_DIR.join(".local/bin");
    if !codex.starts_with(&local_bin) {
        return Err(SkipStep(format!(
            "codex is not installed under {}; update it via its package manager",
            local_bin.display()
        ))
        .into());
    }

    print_separator("Codex");
    ctx.execute(codex).arg("update").status_checked()
}

pub fn run_lerd(ctx: &ExecutionContext) -> Result<()> {
    let lerd = require("lerd")?;

    // `lerd update` performs a self-update and only works for script/source
    // installs, which live under `~/.local/bin`; packaged installs (apt, dnf,
    // Homebrew) defer updates to the package manager.
    let local_bin = HOME_DIR.join(".local/bin");
    if !lerd.starts_with(&local_bin) {
        return Err(SkipStep(format!(
            "lerd is not installed under {}; update it via its package manager",
            local_bin.display()
        ))
        .into());
    }

    print_separator("Lerd");
    ctx.execute(lerd).arg("update").status_checked()
}

pub fn run_falconf(ctx: &ExecutionContext) -> Result<()> {
    let falconf = require("falconf")?;

    print_separator("falconf sync");

    ctx.execute(falconf).arg("sync").status_checked()
}

pub fn run_colima(ctx: &ExecutionContext) -> Result<()> {
    let colima = require("colima")?;

    print_separator("Colima");

    ctx.execute(colima).arg("update").status_checked()
}

pub fn run_cursor_agent(ctx: &ExecutionContext) -> Result<()> {
    let cursor_agent = require("cursor-agent")?;

    print_separator("Cursor Agent");

    ctx.execute(cursor_agent).arg("update").status_checked()
}

/// Prefer the lock the selected skills CLI will actually use. For a
/// non-default state directory never write back to the default lock.
pub(crate) fn skills_lock_path() -> PathBuf {
    match std::env::var_os("XDG_STATE_HOME").filter(|dir| !dir.is_empty()) {
        Some(state) => Path::new(&state).join("skills"),
        None => crate::HOME_DIR.join(".agents"),
    }
    .join(".skill-lock.json")
}

pub fn run_skills(ctx: &ExecutionContext) -> Result<()> {
    if ctx.config().skills_native() {
        #[cfg(target_os = "macos")]
        {
            print_separator("Skills");
            return crate::studio::run_native_profile(
                "skills_unattended",
                ctx.run_type(),
                ctx.config().skip_tool_updates(),
            );
        }
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        bail!("Native Skills updates are unavailable on this platform");
    }
    let skill_lock = skills_lock_path();
    if skill_lock
        .symlink_metadata()
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound)
    {
        return Err(SkipStep(format!("No skill lock file found at {}", skill_lock.display())).into());
    }

    let run = |command: &mut crate::executor::Executor| {
        #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
        return crate::maintenance::skills::update(ctx, command, &skill_lock, ctx.config().skills_native());
        #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
        command.status_checked()
    };

    // Prefer a locally installed skills binary over a package runner.
    if let Some(skills) = which("skills")? {
        print_separator("Skills");
        return run(ctx.execute(skills).args(["update", "--global"]));
    }
    #[cfg(any(windows, target_os = "linux"))]
    if ctx.config().skills_native() {
        return Err(SkipStep("Native skills verification requires a local skills executable".into()).into());
    }

    // Fall back to a package runner; only npx needs `--yes` to auto-confirm the download
    let (runner, runner_args, uses_yes_flag) = match ctx.config().skills_package_manager() {
        SkillsPackageManager::Npm => ("npx", &[][..], true),
        SkillsPackageManager::Pnpm => ("pnpx", &[][..], false),
        SkillsPackageManager::Bun => ("bunx", &[][..], false),
        SkillsPackageManager::Yarn => ("yarn", &["dlx"][..], false),
    };

    let runner = require(runner)?;
    print_separator("Skills");
    run(ctx
        .execute(runner)
        .arg_if(uses_yes_flag && ctx.config().yes(Step::Skills), "--yes")
        .args(runner_args)
        .args(["skills", "update", "--global"]))
}

pub fn run_opencode(ctx: &ExecutionContext) -> Result<()> {
    let opencode = require("opencode")?;

    // `opencode upgrade` can only self-update an official script install.
    let script_install_path = HOME_DIR.join(".opencode").join("bin");
    let can_self_upgrade = opencode
        .canonicalize()
        .is_ok_and(|p| p.is_descendant_of(&script_install_path));

    let version_output = ctx.execute(&opencode).always().arg("-v").output_checked_utf8()?;
    // Output will be something like: "opencode v2.X.Y\n" or "1.X.Y"
    let mut it = version_output.stdout.split_whitespace();
    let version = Version::parse(match (it.next(), it.next()) {
        (_, Some(version_string)) => version_string.trim_start_matches("v"),
        (Some(version_string), _) => version_string,
        (None, _) => return Err(eyre!(output_changed_message!("opencode -v", "No version found"))),
    })
    .wrap_err_with(|| output_changed_message!("opencode -v", "Invalid version"))?;

    let can_update_plugins = version >= Version::new(2, 0, 0);

    if !can_self_upgrade {
        debug!("Not installed via the official script, skipping self-upgrade");
    }
    if !can_update_plugins {
        debug!("OpenCode is older than 2.0.0, skipping plugin update");
    }

    if !can_self_upgrade && !can_update_plugins {
        return Err(SkipStep("Nothing to upgrade for OpenCode".to_string()).into());
    }

    print_separator("OpenCode");
    if can_self_upgrade {
        ctx.execute(&opencode).arg("upgrade").status_checked()?;
    }
    if can_update_plugins {
        ctx.execute(&opencode).args(["plugin", "update"]).status_checked()?;
    }

    Ok(())
}

#[derive(Deserialize)]
struct MiseDoctor {
    // Added in mise 2025.7.2
    self_update_available: Option<bool>,
}

/// Packagers can disable `mise self-update` without removing the subcommand (e.g. the APT package
/// ships a `mise-self-update-instructions.toml`), in which case it still shows up in `mise --help`
/// but fails when run. `mise doctor` reports whether self-update is actually available.
fn mise_supports_self_update(ctx: &ExecutionContext, mise: &Path) -> Result<bool> {
    // mise doctor can exit with 1 while providing a complete report of problems.
    let doctor: MiseDoctor = json_probe(
        ctx.execute(mise).always().args(["doctor", "--json"]),
        "mise doctor --json",
        &[0, 1],
    )?;
    if let Some(available) = doctor.self_update_available {
        return Ok(available);
    }

    // Older versions don't report it, but omit the subcommand when built without self-update.
    let output = ctx
        .execute(mise)
        .always()
        .arg("--help")
        .bounded_output(std::time::Duration::from_secs(30))?
        .unwrap_wet();
    if !output.status.success() {
        bail!("mise --help failed ({})", output.status);
    }
    Ok(Utf8Output::try_from(output)?
        .stdout
        .lines()
        .any(|line| line.split_whitespace().next() == Some("self-update")))
}

pub fn run_mise(ctx: &ExecutionContext) -> Result<()> {
    let mise = require("mise")?;

    print_separator("mise");

    let self_update = if is_installed_via_homebrew(&mise) {
        debug!("Mise is installed via Homebrew");
        false
    } else {
        mise_supports_self_update(ctx, &mise)?
    };
    // Replaying the whole step after an upgrade or environment failure
    // would also repeat successful updates of every plugin.
    update_mise(ctx, &mise, self_update).wrap_err(crate::error::NoAutomaticRetry("Mise update did not complete".into()))
}

fn update_mise(ctx: &ExecutionContext, mise: &Path, self_update: bool) -> Result<()> {
    crate::ctrlc::check()?;
    ctx.execute(mise).args(["plugins", "update"]).status_checked()?;
    crate::ctrlc::check()?;
    if self_update {
        ctx.execute(mise)
            .args(["self-update"])
            .arg_if(ctx.config().yes(Step::Mise), "--yes")
            .status_checked()?;
        crate::ctrlc::check()?;
    }

    ctx.execute(mise)
        .arg("upgrade")
        .arg_if(ctx.config().mise_interactive(), "--interactive")
        .arg_if(ctx.config().mise_bump(), "--bump")
        .arg_if(ctx.config().mise_silent(), "--silent")
        .arg_if(ctx.config().mise_quiet(), "--quiet")
        .arg_if(ctx.config().mise_verbose(), "--verbose")
        .arg_if(ctx.config().yes(Step::Mise), "--yes")
        .args_if_some(ctx.config().mise_jobs(), |jobs| {
            ["--jobs".to_string(), jobs.to_string()]
        })
        .status_checked()?;

    crate::ctrlc::check()?;
    if ctx.config().cleanup() {
        ctx.execute(mise)
            .arg("prune")
            .arg_if(ctx.config().yes(Step::Mise), "--yes")
            .status_checked()?;
    }

    crate::ctrlc::check()?;
    refresh_mise_env(ctx, mise)
}

/// Refresh the process environment after `mise upgrade` so later steps and binary
/// lookups resolve the upgraded mise-managed tools. `mise env --json` reports the
/// activated environment, which we apply to the `PATH`/vars that child commands inherit.
/// See <https://github.com/topgrade-rs/topgrade/issues/2041>.
fn refresh_mise_env(ctx: &ExecutionContext, mise: &Path) -> Result<()> {
    if ctx.run_type().dry() {
        return Ok(());
    }

    let vars: BTreeMap<String, String> =
        json_probe(ctx.execute(mise).args(["env", "--json"]), "mise env --json", &[0])?;
    // Validate the complete response before installing even the first variable.
    #[cfg(windows)]
    let mut names = HashSet::new();
    for (name, value) in &vars {
        crate::config::validate_environment_pair(name, value)?;
        #[cfg(windows)]
        if !names.insert(name.to_uppercase()) {
            bail!("Duplicate Windows environment variable");
        }
    }
    crate::ctrlc::check()?;
    for (key, value) in vars {
        // SAFETY: `set_var` is not thread-safe; this mirrors the existing `env::set_var`
        // calls in `main.rs` and `steps/zsh.rs`. Steps run sequentially, so the only
        // concurrent reader is the sudo keep-alive loop, the same pre-existing condition
        // those call sites already accept.
        unsafe { std::env::set_var(key, value) };
    }
    debug!("Refreshed process environment from mise");
    Ok(())
}

pub fn run_hermes_agent(ctx: &ExecutionContext) -> Result<()> {
    let hermes = require("hermes")?;

    print_separator("Hermes Agent");

    ctx.execute(hermes).arg("update").status_checked()
}

pub fn run_antigravity_cli(ctx: &ExecutionContext) -> Result<()> {
    let agy = require("agy")?;

    print_separator("Antigravity CLI");

    ctx.execute(agy).arg("update").status_checked()
}

pub fn run_lucidlink(ctx: &ExecutionContext) -> Result<()> {
    let lucidlink = require("lucid")?;

    print_separator("LucidLink");

    let sudo = ctx.require_sudo()?;
    sudo.execute(ctx, &lucidlink)?.arg("update").status_checked()
}

#[cfg(any(target_os = "windows", target_os = "macos"))]
pub fn run_tailscale(ctx: &ExecutionContext) -> Result<()> {
    let tailscale = require("tailscale")?;

    if tailscale.starts_with("/opt/homebrew/") {
        return Err(SkipStep("Tailscale is installed via homebrew".to_string()).into());
    }

    print_separator("Tailscale");

    let sudo = ctx.require_sudo()?;
    sudo.execute(ctx, &tailscale)?
        .arg("update")
        .arg_if(ctx.config().yes(Step::Tailscale), "--yes")
        .status_checked()
}
