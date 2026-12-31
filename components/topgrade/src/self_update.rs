use std::env;
#[cfg(unix)]
use std::os::unix::process::CommandExt as _;
#[cfg(windows)]
use std::path::Path;
use std::process::Command;
#[cfg(windows)]
use std::process::exit;

#[cfg(windows)]
use crate::error::SkipStep;
use crate::step::Step;
use color_eyre::eyre::Result;
#[cfg(unix)]
use color_eyre::eyre::bail;
use rust_i18n::t;
use self_update_crate::backends::github::Update;

use super::terminal::{print_info, print_separator};
use crate::execution_context::ExecutionContext;

pub fn self_update(ctx: &ExecutionContext) -> Result<()> {
    // WinGet won't upgrade a portable package once its binary has been replaced,
    // so leave updating Topgrade to the WinGet step.
    #[cfg(windows)]
    if env::current_exe().is_ok_and(|exe| is_winget_install(&exe)) {
        return Err(SkipStep(t!("Topgrade was installed with WinGet").to_string()).into());
    }

    print_separator(t!("Self update"));

    if ctx.run_type().dry() {
        println!("{}", t!("Would self-update"));
        Ok(())
    } else {
        let assume_yes = ctx.config().yes(Step::SelfUpdate);
        let current_exe = env::current_exe();

        let target = self_update_crate::get_target();
        let current_version = self_update_crate::cargo_crate_version!();
        let result = Update::configure()
            .repo_owner("nowaytouse")
            .repo_name("topgrade")
            .target(target)
            .bin_name(if cfg!(windows) { "topgrade.exe" } else { "topgrade" })
            .show_output(true)
            .show_download_progress(true)
            .current_version(current_version)
            .no_confirm(assume_yes)
            .build()?
            .update_extended()?;

        if let Some(release) = result.updated_release() {
            println!(
                "{}",
                t!(
                    "Topgrade upgraded from {from_version} to {to_version}:\n",
                    from_version = current_version,
                    to_version = release.version()
                )
            );
            if let Some(body) = release.body() {
                println!("{body}");
            }
        } else {
            println!("{}", t!("Topgrade is up-to-date"));
        }

        {
            if result.is_updated() {
                print_info(t!("Respawning..."));
                #[expect(clippy::disallowed_methods)]
                let mut command = Command::new(current_exe?);
                command.args(env::args().skip(1)).env("TOPGRADE_NO_SELF_UPGRADE", "");

                #[cfg(unix)]
                {
                    let err = command.exec();
                    bail!(err);
                }

                #[cfg(windows)]
                {
                    // Windows waits for a new process instead of exec. Hand off
                    // before spawning and never resume this run without its lock.
                    ctx.maintenance_lock()?.release_for_restart()?;
                    #[expect(clippy::disallowed_methods)]
                    match command.status() {
                        Ok(status) => exit(status.code().unwrap_or(1)),
                        Err(error) => {
                            eprintln!("Could not restart Topgrade: {error}");
                            exit(1);
                        }
                    }
                }
            }
        }

        Ok(())
    }
}

/// Whether `exe` is in a WinGet packages directory, where WinGet puts portable
/// packages: `%LOCALAPPDATA%\Microsoft\WinGet\Packages` for user installs and
/// `%ProgramFiles%\WinGet\Packages` for machine-wide ones.
#[cfg(windows)]
fn is_winget_install(exe: &Path) -> bool {
    let mut parts = exe.components().rev().map(|part| part.as_os_str());
    parts
        .next()
        .is_some_and(|name| name.eq_ignore_ascii_case("topgrade.exe"))
        && parts.next().is_some()
        && parts.next().is_some_and(|name| name.eq_ignore_ascii_case("Packages"))
        && parts.next().is_some_and(|name| name.eq_ignore_ascii_case("WinGet"))
}

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn detects_winget_installs() {
        assert!(is_winget_install(Path::new(
            r"C:\Users\user\AppData\Local\Microsoft\WinGet\Packages\topgrade-rs.topgrade_Microsoft.Winget.Source_8wekyb3d8bbwe\topgrade.exe"
        )));
        assert!(is_winget_install(Path::new(
            r"C:\Program Files\WinGet\Packages\topgrade-rs.topgrade_Microsoft.Winget.Source_8wekyb3d8bbwe\topgrade.exe"
        )));
    }

    #[test]
    fn ignores_other_installs() {
        assert!(!is_winget_install(Path::new(
            r"D:/WinGet/Packages/source/target/release/topgrade.exe"
        )));
        assert!(!is_winget_install(Path::new(r"C:\Users\user\.cargo\bin\topgrade.exe")));
        assert!(!is_winget_install(Path::new(
            r"C:\Users\user\scoop\apps\topgrade\current\topgrade.exe"
        )));
        assert!(!is_winget_install(Path::new(
            r"C:\Users\user\Downloads\winget\topgrade.exe"
        )));
    }
}
