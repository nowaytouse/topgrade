//! Installed Homebrew metadata from the fast, local list command.
use anyhow::Result;
use std::sync::{Arc, atomic::AtomicBool};

#[cfg(any(target_os = "linux", target_os = "macos"))]
use anyhow::Context;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use anyhow::ensure;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use serde::Deserialize;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Kind {
    Formula,
    Cask,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Package {
    pub kind: Kind,
    pub name: String,
    pub versions: Vec<String>,
    pub linked_version: Option<String>,
    pub opt_version: Option<String>,
    pub pinned_version: Option<String>,
}

#[derive(Debug, Clone)]
pub struct Inventory {
    pub packages: Vec<Package>,
    pub command: &'static str,
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
#[derive(Deserialize)]
struct List {
    formulae: Vec<Formula>,
    casks: Vec<Cask>,
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
#[derive(Deserialize)]
struct Formula {
    name: String,
    versions: Vec<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    linked_version: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    optlinked_version: Option<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pinned_version: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
#[derive(Deserialize)]
struct Cask {
    token: String,
    versions: Vec<String>,
    #[serde(deserialize_with = "Deserialize::deserialize")]
    pinned_version: Option<String>,
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn parse(text: &str, command: &'static str) -> Result<Inventory> {
    let list: List = studio_core::json::decode(text.as_bytes()).map_err(|_| {
        anyhow::anyhow!("Homebrew returned an unsupported installed-package response")
    })?;
    ensure!(
        list.formulae.len().saturating_add(list.casks.len()) <= crate::backup::MAX_PACKAGES,
        "Homebrew inventory exceeds the package count limit"
    );
    let mut packages: Vec<_> = list
        .formulae
        .into_iter()
        .map(|formula| Package {
            kind: Kind::Formula,
            name: formula.name,
            versions: formula.versions,
            linked_version: formula.linked_version,
            opt_version: formula.optlinked_version,
            pinned_version: formula.pinned_version,
        })
        .chain(list.casks.into_iter().map(|cask| Package {
            kind: Kind::Cask,
            name: cask.token,
            versions: cask.versions,
            linked_version: None,
            opt_version: None,
            pinned_version: cask.pinned_version,
        }))
        .collect();
    for package in &mut packages {
        let kind = match package.kind {
            Kind::Formula => "brew_formula",
            Kind::Cask => "brew_cask",
        };
        ensure!(
            crate::backup::valid_name(kind, &package.name),
            "Homebrew returned an invalid package name"
        );
        ensure!(
            !package.versions.is_empty()
                && package.versions.iter().all(|version| {
                    !version.is_empty()
                        && version.len() <= 256
                        && version.bytes().all(|byte| byte.is_ascii_graphic())
                }),
            "Homebrew returned an invalid installed version"
        );
        package.versions.sort_unstable();
        ensure!(
            !package.versions.windows(2).any(|pair| pair[0] == pair[1]),
            "Homebrew returned duplicate installed versions"
        );
        ensure!(
            [
                &package.linked_version,
                &package.opt_version,
                &package.pinned_version
            ]
            .into_iter()
            .flatten()
            .all(|version| package.versions.binary_search(version).is_ok()),
            "Homebrew link or pin metadata does not match the installed versions"
        );
    }
    packages.sort_unstable_by(|a, b| (a.kind, &a.name).cmp(&(b.kind, &b.name)));
    ensure!(
        !packages
            .windows(2)
            .any(|pair| pair[0].kind == pair[1].kind && pair[0].name == pair[1].name),
        "Homebrew returned duplicate installed package entries"
    );
    Ok(Inventory { packages, command })
}

#[cfg(target_os = "linux")]
fn linux_program(home: &std::path::Path) -> Result<(std::path::PathBuf, &'static str)> {
    use std::{io::ErrorKind, path::Path};
    use studio_core::output::{Directories, user_directories};

    let local = home.join(".linuxbrew");
    let (root, example) = match std::fs::symlink_metadata(&local) {
        Ok(_) => (
            local,
            r#"HOMEBREW_NO_AUTO_UPDATE=1 "$HOME/.linuxbrew/bin/brew" list --versions --json"#,
        ),
        Err(error) if error.kind() == ErrorKind::NotFound => (
            std::path::PathBuf::from("/home/linuxbrew/.linuxbrew"),
            "HOMEBREW_NO_AUTO_UPDATE=1 /home/linuxbrew/.linuxbrew/bin/brew list --versions --json",
        ),
        Err(error) => return Err(error.into()),
    };
    let program = user_directories(&root, Path::new("bin"), Directories::Require)?.join("brew");
    let resolved = program.canonicalize()?;
    ensure!(
        resolved == program || resolved == root.join("Homebrew/bin/brew"),
        "Unexpected Linuxbrew launcher"
    );
    Ok((program, example))
}

/// The backup reader needs separate, plain-text formula and cask lists.
/// Only those two lists and the desktop's JSON query are permitted here.
#[cfg(any(target_os = "macos", target_os = "linux"))]
pub(crate) fn run_list(
    home: &std::path::Path,
    invocation: &crate::process::Invocation,
    cancel: &AtomicBool,
    timeout: std::time::Duration,
) -> Result<crate::process::Output> {
    let args = invocation.args.as_slice();
    ensure!(
        !invocation.vscode_node
            && !invocation.npm_node
            && (args == ["list", "--versions", "--json"]
                || args == ["list", "--formula", "--versions"]
                || args == ["list", "--cask", "--versions"]),
        "Homebrew inventory requires the supported local list command"
    );
    #[cfg(target_os = "linux")]
    ensure!(
        linux_program(home)?.0 == invocation.program,
        "Linuxbrew launcher changed"
    );
    #[cfg(target_os = "macos")]
    ensure!(
        matches!(
            invocation.program.to_str(),
            Some("/opt/homebrew/bin/brew" | "/usr/local/bin/brew")
        ),
        "Unsupported Homebrew launcher"
    );
    let launcher = studio_core::input::SelectedFile::program(&invocation.program)?;
    let verify = || -> Result<()> {
        launcher.check(&invocation.program)?;
        ensure!(
            crate::backup::brew_runtime_ready(&invocation.program),
            "Homebrew's matching local runtime is required"
        );
        Ok(())
    };
    verify()?;
    let output = crate::process::run_configured(invocation, cancel, timeout, |command| {
        command
            .env_clear()
            .current_dir("/")
            .env("HOME", home)
            .env("PATH", "/usr/bin:/bin:/usr/sbin:/sbin")
            .env("LC_ALL", "C");
        crate::process::brew_read_only(command);
    })
    .context("Could not read the local Homebrew inventory")?;
    verify()?;
    Ok(output)
}

/// Inspect installed packages without refreshing Homebrew metadata. The
/// launcher must keep its original path because brew uses it as the prefix.
#[cfg(any(target_os = "macos", target_os = "linux"))]
fn read_local(home: &std::path::Path, cancel: &Arc<AtomicBool>) -> Result<Inventory> {
    use crate::process::Invocation;
    #[cfg(target_os = "macos")]
    let (program, command) = {
        let program = crate::backup::homebrew_program()
            .context("Homebrew or its local runtime was not found in a supported location")?;
        let command = if program == std::path::Path::new("/opt/homebrew/bin/brew") {
            "HOMEBREW_NO_AUTO_UPDATE=1 /opt/homebrew/bin/brew list --versions --json"
        } else {
            "HOMEBREW_NO_AUTO_UPDATE=1 /usr/local/bin/brew list --versions --json"
        };
        (program, command)
    };
    #[cfg(target_os = "linux")]
    let (program, command) =
        linux_program(home).context("A supported local Linuxbrew installation is required")?;
    let invocation = Invocation {
        program,
        args: ["list", "--versions", "--json"].map(str::to_owned).into(),
        vscode_node: false,
        npm_node: false,
    };
    let output = run_list(
        home,
        &invocation,
        cancel,
        std::time::Duration::from_secs(15),
    )?;
    ensure!(!output.cancelled, "Homebrew inventory was cancelled");
    ensure!(!output.timed_out, "Homebrew inventory timed out");
    ensure!(
        output.code == 0,
        "Homebrew could not list installed packages (exit {}). This view requires support for `brew list --versions --json` and jq.",
        output.code
    );
    parse(&output.stdout, command)
}

pub fn read(cancel: Arc<AtomicBool>) -> Result<Inventory> {
    #[cfg(target_os = "macos")]
    return read_local(&crate::maintenance::account_home()?, &cancel);
    #[cfg(target_os = "linux")]
    return read_local(&crate::process::user_home()?, &cancel);
    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    {
        let _ = cancel;
        anyhow::bail!("Homebrew inventory requires macOS or Linux")
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const INPUT: &str = r#"{
        "formulae": [
            {"name":"llvm","versions":["HEAD-123abcd","23.1.4"],"linked_version":null,
             "optlinked_version":"23.1.4","pinned_version":"23.1.4"},
            {"name":"same-name","versions":["1.2.3"],"linked_version":"1.2.3",
             "optlinked_version":"1.2.3","pinned_version":null}
        ],
        "casks": [{"token":"same-name","versions":["latest","1.0,123"],"pinned_version":"1.0,123"}]
    }"#;

    #[cfg(target_os = "linux")]
    #[test]
    fn linuxbrew_uses_the_fixed_launcher_only_after_an_offline_preflight() -> Result<()> {
        use std::{
            fs,
            os::unix::fs::{PermissionsExt, symlink},
        };
        let work = studio_core::output::Workspace::new("brew-offline-")?;
        let home = work.path().join("合成 home");
        let root = home.join(".linuxbrew");
        let repo = root.join("Homebrew");
        let vendor = repo.join("Library/Homebrew/vendor");
        let ruby = vendor.join("portable-ruby/4.0.1/bin/ruby");
        let path = root.join("bin/brew");
        let launcher = repo.join("bin/brew");
        let called = home.join("called");
        for file in [&ruby, &path, &launcher] {
            fs::create_dir_all(file.parent().unwrap())?;
        }
        symlink("../Homebrew/bin/brew", &path)?;
        fs::write(
            &launcher,
            r#"#!/bin/sh
set -eu
test "$PWD" = /
test "$0" = "$HOME/.linuxbrew/bin/brew"
test "$#" = 3
case "$*" in
 "list --versions --json") ;;
 "list --formula --versions"|"list --cask --versions") echo 'test 1.0'; exit 0 ;;
 *) exit 2 ;;
esac
test "$HOMEBREW_NO_AUTO_UPDATE$HOMEBREW_NO_ANALYTICS$HOMEBREW_NO_INSTALL_CLEANUP$HOMEBREW_NO_ENV_HINTS$HOMEBREW_NO_INSTALL_FROM_API" = 11111
test "$PATH" = /usr/bin:/bin:/usr/sbin:/sbin
test -z "${RUBYOPT-}${RUBYLIB-}${BASH_ENV-}"
printf x >> "$HOME/called"
/bin/cat "$HOME/list"
"#,
        )?;
        fs::set_permissions(&launcher, fs::Permissions::from_mode(0o755))?;
        fs::write(home.join("list"), INPUT)?;
        let read = |cancel| read_local(&home, &Arc::new(AtomicBool::new(cancel)));
        assert!(read(false).is_err());
        fs::write(&ruby, b"fixture")?;
        fs::set_permissions(&ruby, fs::Permissions::from_mode(0o755))?;
        fs::write(vendor.join("portable-ruby-version"), "4.0.1\n")?;
        symlink("4.0.1", vendor.join("portable-ruby/current"))?;
        assert!(read(true).is_err());
        assert!(!called.exists());
        let invoke = |args: [&str; 3]| {
            run_list(
                &home,
                &crate::process::Invocation {
                    program: path.clone(),
                    args: args.map(str::to_owned).into(),
                    vscode_node: false,
                    npm_node: false,
                },
                &AtomicBool::new(false),
                std::time::Duration::from_secs(15),
            )
        };
        for invalid in [
            ["install", "--formula", "--versions"],
            ["list", "--cask", "--json"],
            ["list", "--versions", "--debug"],
        ] {
            assert!(invoke(invalid).is_err());
        }
        for kind in ["--formula", "--cask"] {
            let output = invoke(["list", kind, "--versions"])?;
            assert_eq!((output.code, output.stdout.trim()), (0, "test 1.0"));
        }
        let inventory = read(false)?;
        assert_eq!(inventory.packages, parse(INPUT, "fixture")?.packages);
        assert!(inventory.command.contains("$HOME/.linuxbrew/bin/brew"));
        fs::write(home.join("list"), &INPUT[..INPUT.len() - 1])?;
        assert!(read(false).is_err());
        fs::write(vendor.join("portable-ruby-version"), "4.0.2\n")?;
        assert!(read(false).is_err());
        fs::remove_file(&path)?;
        fs::write(vendor.join("portable-ruby-version"), "4.0.1\n")?;
        symlink(home.join("brew"), &path)?;
        fs::copy(launcher, home.join("brew"))?;
        assert!(read(false).is_err());
        assert_eq!(fs::read(&called)?, b"xx");
        Ok(())
    }

    #[test]
    fn preserves_distinct_packages_and_actual_link_pin_metadata() -> Result<()> {
        let inventory = parse(INPUT, "brew command")?;
        assert_eq!(inventory.command, "brew command");
        assert_eq!(inventory.packages.len(), 3);
        let llvm = &inventory.packages[0];
        assert_eq!(llvm.kind, Kind::Formula);
        assert_eq!(llvm.versions, ["23.1.4", "HEAD-123abcd"]);
        assert_eq!(llvm.linked_version, None);
        assert_eq!(llvm.opt_version.as_deref(), Some("23.1.4"));
        assert_eq!(llvm.pinned_version.as_deref(), Some("23.1.4"));
        assert_eq!(inventory.packages[1].name, inventory.packages[2].name);
        let cask = &inventory.packages[2];
        assert_eq!(cask.kind, Kind::Cask);
        assert_eq!(cask.versions, ["1.0,123", "latest"]);
        assert_eq!(cask.linked_version, None);
        assert_eq!(cask.pinned_version.as_deref(), Some("1.0,123"));
        Ok(())
    }

    #[test]
    fn rejects_incomplete_or_conflicting_response() {
        assert!(
            parse(
                r#"{"formulae":[],"casks":[],"meta":[{"x":1,"\u0078":2}]}"#,
                ""
            )
            .is_err()
        );
        for input in [
            r#"{"formulae":[]}"#.to_owned(),
            INPUT.replace(r#""linked_version":null,"#, ""),
            INPUT.replace(r#""pinned_version":"23.1.4""#, r#""pinned_version":"999""#),
            INPUT.replace(r#""name":"same-name""#, r#""name":"llvm""#),
            INPUT.replace("same-name", r#"unsafe\u001b[31m"#),
            INPUT.replace("HEAD-123abcd", r#"version\u202e"#),
        ] {
            assert!(parse(&input, "").is_err(), "Accepted invalid inventory");
        }
    }
}
