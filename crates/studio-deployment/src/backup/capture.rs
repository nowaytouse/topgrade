use super::*;
#[cfg(any(target_os = "linux", target_os = "macos", windows, test))]
use crate::process::{Invocation, Output, Runner};
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::fs;
#[cfg(any(target_os = "linux", target_os = "macos", test))]
use std::{path::PathBuf, sync::atomic::Ordering};

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) struct Native;
#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
impl Runner for Native {
    fn run(&mut self, invocation: &Invocation, cancel: &Arc<AtomicBool>) -> Result<Output> {
        #[cfg(target_os = "macos")]
        if invocation
            .program
            .file_name()
            .is_some_and(|name| name == "brew")
        {
            return crate::maintenance::brew_inventory::run_list(
                &crate::maintenance::account_home()?,
                invocation,
                cancel,
                std::time::Duration::from_secs(60),
            );
        }
        crate::process::run_inventory(invocation, cancel, std::time::Duration::from_secs(60))
    }
}
#[cfg(any(target_os = "linux", target_os = "macos", test))]
struct Request {
    kind: &'static str,
    invocation: Option<Invocation>,
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn tool_requests(home: &Path, cargo: Option<PathBuf>, uv: Option<PathBuf>) -> Result<[Request; 2]> {
    let cargo = if let Some(program) = cargo {
        Some(Invocation {
            program,
            args: crate::cargo_tools::list_args(&home.join(".cargo"))?,
            vscode_node: false,
            npm_node: false,
        })
    } else {
        None
    };
    let uv = uv.map(|program| Invocation {
        program,
        args: crate::python_tools::list_args(),
        vscode_node: false,
        npm_node: false,
    });
    Ok([
        Request {
            kind: "cargo",
            invocation: cargo,
        },
        Request {
            kind: "uv",
            invocation: uv,
        },
    ])
}

#[cfg(any(target_os = "macos", test))]
fn invocation(program: PathBuf, args: &[&str]) -> Invocation {
    Invocation {
        program,
        args: args.iter().map(|arg| (*arg).into()).collect(),
        vscode_node: false,
        npm_node: false,
    }
}
#[cfg(any(target_os = "macos", test))]
fn first(paths: impl IntoIterator<Item = PathBuf>) -> Option<PathBuf> {
    paths
        .into_iter()
        .find(|path| path.is_absolute() && path.is_file())
}
#[cfg(any(target_os = "linux", target_os = "macos", test))]
pub(crate) fn brew_runtime_ready(brew: &Path) -> bool {
    let check = || -> Result<bool> {
        let executable = brew.canonicalize()?;
        let repository = executable
            .parent()
            .and_then(Path::parent)
            .context("Invalid Homebrew location")?;
        let vendor = repository.join("Library/Homebrew/vendor");
        let version = String::from_utf8(studio_core::input::read_regular(
            &vendor.join("portable-ruby-version"),
            65,
        )?)?;
        let version = version.trim();
        ensure!(
            version.len() <= 64 && valid_version(version),
            "Invalid Homebrew runtime version"
        );
        let current = vendor.join("portable-ruby/current").canonicalize()?;
        let expected = vendor.join("portable-ruby").join(version).canonicalize()?;
        let metadata = fs::metadata(current.join("bin/ruby"))?;
        #[cfg(unix)]
        let executable = {
            use std::os::unix::fs::PermissionsExt;
            metadata.permissions().mode() & 0o111 != 0
        };
        #[cfg(not(unix))]
        let executable = true;
        Ok(current == expected && metadata.is_file() && executable)
    };
    // Homebrew bootstraps/updates portable Ruby even for list; skip rather than trigger a download.
    check().unwrap_or(false)
}
#[cfg(any(target_os = "macos", test))]
pub(super) fn uv_program(home: &Path) -> Option<PathBuf> {
    first([
        home.join(".local/bin/uv"),
        home.join(".cargo/bin/uv"),
        "/opt/homebrew/bin/uv".into(),
        "/usr/local/bin/uv".into(),
    ])
}
#[cfg(any(target_os = "macos", test))]
pub(super) fn vscode_cli_paths(home: &Path) -> Option<(PathBuf, PathBuf)> {
    [
        PathBuf::from("/Applications/Visual Studio Code.app"),
        home.join("Applications/Visual Studio Code.app"),
    ]
    .into_iter()
    .find_map(|app| {
        let electron = app.join("Contents/MacOS/Electron");
        let cli = app.join("Contents/Resources/app/out/cli.js");
        (electron.is_file() && cli.is_file()).then_some((electron, cli))
    })
}

#[cfg(any(target_os = "macos", test))]
pub(crate) fn npm_cli_paths() -> Option<(PathBuf, PathBuf, PathBuf)> {
    ["/opt/homebrew", "/usr/local"]
        .into_iter()
        .find_map(|prefix| {
            let prefix = PathBuf::from(prefix);
            let node = prefix.join("bin/node");
            let cli = prefix.join("lib/node_modules/npm/bin/npm-cli.js");
            (node.is_file() && cli.is_file()).then_some((node, cli, prefix))
        })
}

#[cfg(any(target_os = "macos", test))]
fn requests(home: &Path) -> Result<Vec<Request>> {
    let brew = first([
        "/opt/homebrew/bin/brew".into(),
        "/usr/local/bin/brew".into(),
    ])
    .filter(|path| brew_runtime_ready(path));
    let cargo = first([home.join(".cargo/bin/cargo")]);
    let uv = uv_program(home);
    let [npm, vscode] = javascript_requests(npm_cli_paths(), vscode_cli_paths(home))?;
    let [cargo, uv] = tool_requests(home, cargo, uv)?;
    Ok(vec![
        Request {
            kind: "brew_formula",
            invocation: brew
                .clone()
                .map(|p| invocation(p, &["list", "--formula", "--versions"])),
        },
        Request {
            kind: "brew_cask",
            invocation: brew.map(|p| invocation(p, &["list", "--cask", "--versions"])),
        },
        cargo,
        uv,
        npm,
        vscode,
    ])
}

#[cfg(any(target_os = "linux", target_os = "macos", test))]
fn javascript_requests(
    npm: Option<(PathBuf, PathBuf, PathBuf)>,
    vscode: Option<(PathBuf, PathBuf)>,
) -> Result<[Request; 2]> {
    let npm = if let Some((program, cli, prefix)) = npm {
        Some(Invocation {
            program,
            args: crate::npm_tools::list_args(&cli, &prefix)?,
            npm_node: true,
            vscode_node: false,
        })
    } else {
        None
    };
    let vscode = if let Some((program, cli)) = vscode {
        Some(Invocation {
            program,
            args: crate::vscode_tools::list_args(&cli)?,
            npm_node: false,
            vscode_node: true,
        })
    } else {
        None
    };
    Ok([
        Request {
            kind: "npm",
            invocation: npm,
        },
        Request {
            kind: "vscode",
            invocation: vscode,
        },
    ])
}

#[cfg(target_os = "linux")]
fn linux_pair(
    pairs: impl IntoIterator<Item = (PathBuf, PathBuf)>,
) -> Result<Option<(PathBuf, PathBuf)>> {
    for (program, cli) in pairs {
        let present = |path: &Path| match path.symlink_metadata() {
            Ok(_) => Ok(true),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        };
        if present(&program)? && present(&cli)? {
            // Keep the supported pair together. If it is unsafe the runner
            // reports a failed capture, without trying an unrelated runtime.
            return Ok(Some((program, cli)));
        }
    }
    Ok(None)
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_npm_paths(home: &Path) -> Result<Option<(PathBuf, PathBuf, PathBuf)>> {
    let prefix = home.join(".local");
    let candidates = [
        (
            prefix.join("bin/node"),
            prefix.join("lib/node_modules/npm/bin/npm-cli.js"),
        ),
        (
            "/usr/local/bin/node".into(),
            "/usr/local/lib/node_modules/npm/bin/npm-cli.js".into(),
        ),
        (
            "/usr/bin/node".into(),
            "/usr/share/nodejs/npm/bin/npm-cli.js".into(),
        ),
        (
            "/usr/bin/node".into(),
            "/usr/lib/node_modules/npm/bin/npm-cli.js".into(),
        ),
    ];
    Ok(linux_pair(candidates)?.map(|(node, cli)| (node, cli, prefix)))
}

#[cfg(target_os = "linux")]
pub(crate) fn linux_vscode_paths(home: &Path) -> Result<Option<(PathBuf, PathBuf)>> {
    linux_pair(
        [
            home.join(".local/share/code"),
            PathBuf::from("/usr/share/code"),
        ]
        .into_iter()
        .map(|root| (root.join("code"), root.join("resources/app/out/cli.js"))),
    )
}

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(super) fn timestamp() -> Result<String> {
    Ok(std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .context("System clock precedes Unix epoch")?
        .as_secs()
        .to_string())
}

#[cfg(any(target_os = "linux", target_os = "macos"))]
pub(super) fn collect(cancel: Arc<AtomicBool>) -> Result<Snapshot> {
    let home = crate::process::user_home()?;
    #[cfg(target_os = "macos")]
    let commands = requests(&home)?;
    #[cfg(target_os = "linux")]
    let commands = {
        let path = home.join(".cargo/bin/cargo");
        let cargo = match path.symlink_metadata() {
            Ok(_) => Some(path),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
            Err(e) => return Err(e.into()),
        };
        let uv = match super::uv_program() {
            Ok(path) => Some(path),
            Err(e) if e.is::<MissingProvider>() => None,
            Err(e) => return Err(e),
        };
        let [cargo, uv] = tool_requests(&home, cargo, uv)?;
        let [npm, vscode] =
            javascript_requests(linux_npm_paths(&home)?, linux_vscode_paths(&home)?)?;
        vec![cargo, uv, npm, vscode]
    };
    collect_with(
        &mut Native,
        commands,
        cancel,
        timestamp()?,
        std::env::consts::OS,
    )
}
/// All command-backed inventory adapters use the same failure ordering.
/// The caller still chooses the executable, environment, and package parser.
#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
pub(super) fn collect_command(
    runner: &mut impl crate::process::Runner,
    command: &crate::process::Invocation,
    cancel: &Arc<AtomicBool>,
    provider: &mut ProviderSnapshot,
    parse: impl FnOnce(&str) -> Result<(Vec<Package>, bool)>,
) -> Result<()> {
    crate::process::check_running(cancel)?;
    provider.status = "failed".into();
    let output = runner.run(command, cancel);
    crate::process::check_running(cancel)?;
    provider.detail = match output {
        Err(_) => CAPTURE_FAILED,
        Ok(output) if output.cancelled => {
            anyhow::bail!("Developer environment collection was cancelled")
        }
        Ok(output) if output.timed_out => TIMED_OUT,
        Ok(output) if output.code != 0 => FAILED,
        Ok(output) if !crate::process::clean_inventory(&provider.kind, &command.args, &output) => {
            INVALID
        }
        Ok(output) => match parse(&output.stdout) {
            Err(_) => INVALID,
            Ok((packages, omitted)) => {
                provider.packages = packages;
                if omitted {
                    if provider.kind == "scoop" && !provider.packages.is_empty() {
                        provider.status = "partial".into();
                    }
                    OMITTED
                } else {
                    provider.status = "complete".into();
                    COMPLETE
                }
            }
        },
    }
    .into();
    Ok(())
}

#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
pub(super) fn finish(
    platform: &'static str,
    version: u32,
    captured_at: String,
    providers: Vec<ProviderSnapshot>,
    mut warnings: Vec<String>,
) -> Result<Snapshot> {
    if providers.iter().any(|p| p.status != "complete") {
        warnings.push(PARTIAL.into());
    }
    let snapshot = Snapshot {
        schema_version: version,
        platform: platform.into(),
        captured_at,
        providers,
        warnings,
    };
    validate(&snapshot)?;
    Ok(snapshot)
}

#[cfg(any(target_os = "macos", target_os = "linux", test))]
fn collect_with(
    runner: &mut impl Runner,
    requests: Vec<Request>,
    cancel: Arc<AtomicBool>,
    captured_at: String,
    platform: &'static str,
) -> Result<Snapshot> {
    let mut providers = Vec::new();
    for request in requests {
        ensure!(
            !cancel.load(Ordering::Acquire),
            "Developer environment collection was cancelled"
        );
        let mut provider = ProviderSnapshot {
            kind: request.kind.into(),
            status: "unavailable".into(),
            packages: vec![],
            detail: if request.kind.starts_with("brew_") {
                BREW_UNAVAILABLE
            } else {
                UNAVAILABLE
            }
            .into(),
        };
        if let Some(invocation) = request.invocation {
            collect_command(runner, &invocation, &cancel, &mut provider, |text| {
                let npm_root = invocation
                    .args
                    .windows(2)
                    .find(|pair| pair[0] == "--prefix")
                    .map(|pair| crate::npm_tools::inventory_root(Path::new(&pair[1])));
                parse_packages(request.kind, text, npm_root.as_deref())
            })?;
        }
        providers.push(provider);
    }
    ensure!(
        !cancel.load(Ordering::Acquire),
        "Developer environment collection was cancelled"
    );
    finish(
        platform,
        if platform == "linux" { 2 } else { 1 },
        captured_at,
        providers,
        vec![INVENTORY.into(), LOCATIONS.into()],
    )
}
fn package(kind: &str, name: &str, version: &str) -> Result<Package> {
    ensure!(
        valid_name(kind, name) && valid_version(version),
        "Unsupported package identity or version"
    );
    Ok(Package {
        name: name.into(),
        version: version.into(),
    })
}
pub(super) fn parse_packages(
    kind: &str,
    text: &str,
    npm_root: Option<&Path>,
) -> Result<(Vec<Package>, bool)> {
    ensure!(
        text.len() <= 1024 * 1024 && !text.contains('\u{fffd}'),
        "Incomplete or invalid command output"
    );
    let mut packages = Vec::new();
    let mut omitted = false;
    match kind {
        "brew_formula" | "brew_cask" => {
            for line in text.lines().filter(|line| !line.trim().is_empty()) {
                let fields: Vec<_> = line.split_whitespace().collect();
                ensure!(fields.len() >= 2, "Missing Homebrew version");
                if !valid_name(kind, fields[0]) || fields[1..].iter().any(|v| !valid_version(v)) {
                    omitted = true;
                    continue;
                }
                packages.push(package(kind, fields[0], &fields[1..].join(","))?);
            }
        }
        "cargo" => return Ok((crate::cargo_tools::parse_inventory(text)?, false)),
        "uv" => {
            for (name, version) in studio_core::uv::parse_tools(text)? {
                // A snapshot must also meet its existing version grammar.
                packages.push(package(kind, &name, &version)?);
            }
        }
        "vscode" => return Ok((crate::vscode_tools::parse_inventory(text)?, false)),
        "npm" => {
            return Ok((
                crate::npm_tools::parse_inventory(text, npm_root.context("Missing npm root")?)?,
                false,
            ));
        }
        _ => anyhow::bail!("Unsupported package provider"),
    }
    ensure!(
        packages.len() <= MAX_PACKAGES,
        "Package list exceeds count limit"
    );
    packages.sort_by_key(|package| package.name.to_ascii_lowercase());
    let mut names = BTreeSet::new();
    for package in &packages {
        ensure!(
            names.insert(identity_key(kind, &package.name)),
            "Duplicate package identity"
        );
    }
    Ok((packages, omitted))
}
#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;
    fn parse_packages(kind: &str, text: &str) -> Result<(Vec<Package>, bool)> {
        super::parse_packages(kind, text, Some(Path::new("/opt/homebrew/lib")))
    }
    struct Fake {
        outputs: VecDeque<Result<Output>>,
        calls: usize,
    }
    impl Runner for Fake {
        fn run(&mut self, _: &Invocation, _: &Arc<AtomicBool>) -> Result<Output> {
            self.calls += 1;
            self.outputs.pop_front().unwrap()
        }
    }
    fn output(text: &str) -> Output {
        Output {
            code: 0,
            stdout: text.into(),
            stderr: String::new(),
            cancelled: false,
            timed_out: false,
        }
    }
    fn fixture_requests() -> Vec<Request> {
        PROVIDERS
            .iter()
            .map(|kind| Request {
                kind,
                invocation: Some(invocation("/trusted/tool".into(), &[])),
            })
            .collect()
    }
    #[test]
    fn native_uv_empty_message_is_not_a_wildcard_for_stderr_or_unsuccessful_lists() -> Result<()> {
        for (kind, list, code, stdout, stderr, expected) in [
            ("uv", true, 0, "", "No tools installed\r\n", COMPLETE),
            ("uv", true, 0, "", "No tools installed\n", COMPLETE),
            ("uv", true, 0, "", "No tools installed", COMPLETE),
            ("uv", true, 0, "", "No tools installed\n\n", INVALID),
            ("uv", true, 0, "", "No tools installed\nprivate", INVALID),
            (
                "uv",
                true,
                0,
                "ruff v0.12.0\n",
                "No tools installed",
                INVALID,
            ),
            ("uv", true, 1, "", "No tools installed", FAILED),
            ("uv", false, 0, "", "No tools installed", INVALID),
            ("cargo", true, 0, "", "No tools installed", INVALID),
        ] {
            let mut command = invocation("/trusted/tool".into(), &[]);
            if list {
                command.args = crate::python_tools::list_args();
            }
            let mut provider = ProviderSnapshot {
                kind: kind.into(),
                status: String::new(),
                packages: vec![],
                detail: String::new(),
            };
            let mut fake = Fake {
                calls: 0,
                outputs: VecDeque::from([Ok(Output {
                    code,
                    stderr: stderr.into(),
                    ..output(stdout)
                })]),
            };
            collect_command(
                &mut fake,
                &command,
                &Arc::new(AtomicBool::new(false)),
                &mut provider,
                |text| parse_packages(kind, text),
            )?;
            assert_eq!(provider.detail, expected);
            assert_eq!(provider.status == "complete", expected == COMPLETE);
            assert!(provider.packages.is_empty());
            assert_eq!(fake.calls, 1);
        }
        Ok(())
    }
    #[test]
    fn parses_multiple_brew_versions_cargo_uv_and_extensions_without_private_metadata() {
        let (brew, omitted) = parse_packages(
            "brew_formula",
            "openssl@3 3.5.1 3.5.2\nprivate/tap/tool 1.0\n",
        )
        .unwrap();
        assert!(omitted);
        assert_eq!(
            brew,
            vec![Package {
                name: "openssl@3".into(),
                version: "3.5.1,3.5.2".into()
            }]
        );
        assert_eq!(
            parse_packages("brew_cask", "visual-studio-code 1.100.0\n")
                .unwrap()
                .0[0]
                .version,
            "1.100.0"
        );
        assert_eq!(
            parse_packages("cargo", "ripgrep v14.1.0:\n    rg\n")
                .unwrap()
                .0[0]
                .name,
            "ripgrep"
        );
        assert_eq!(
            parse_packages("uv", "ruff v0.12.0\n- ruff\n").unwrap().0[0].version,
            "0.12.0"
        );
        assert_eq!(
            parse_packages("vscode", "rust-lang.rust-analyzer@0.3.1\n")
                .unwrap()
                .0
                .len(),
            1
        );
        for (kind, text) in [
            ("cargo", "tool v1.0.0 (/Users/private/repo):\n"),
            ("uv", "tool v1.0.0 (from https://private.example)\n"),
            ("vscode", "publisher.tool@https://private.example\n"),
            ("cargo", "tool v1.0.0:\n    tool\ntool v1.0.1:\n    tool\n"),
            ("uv", "tool v1.0.0\nsecret\u{fffd}\n"),
            ("cargo", "    rg\n"),
            ("uv", "- ruff\n"),
            ("uv", "tool v1.2\n- ../outside\n"),
            ("uv", "foo-bar v1.0\nFoo._BAR v1.1\n"),
        ] {
            assert!(parse_packages(kind, text).is_err());
        }
    }
    #[test]
    fn npm_requires_versions_unique_names_exact_root_and_no_partial_metadata() {
        assert_eq!(parse_packages("npm", r#"{"path":"/opt/homebrew/lib","dependencies":{"typescript":{"name":"typescript","path":"/opt/homebrew/lib/node_modules/typescript","version":"5.9.2"},"@scope/tool":{"name":"@scope/tool","path":"/opt/homebrew/lib/node_modules/@scope/tool","version":"1.2.3"}}}"#).unwrap().0.len(), 2);
        assert!(
            parse_packages("npm", r#"{"path":"/opt/homebrew/lib"}"#)
                .unwrap()
                .0
                .is_empty()
        );
        for text in [
            r#"{}"#,
            r#"{"unrelated":true}"#,
            r#"{"path":"/wrong/lib","dependencies":{}}"#,
            r#"{"path":"/opt/homebrew/lib","dependencies":{"tool":{"version":"1.0"},"tool":{"version":"2.0"}}}"#,
            r#"{"path":"/opt/homebrew/lib","dependencies":{"tool":{"version":"file:/Users/private"}}}"#,
            r#"{"path":"/opt/homebrew/lib","dependencies":{"tool":{}}}"#,
            r#"{"path":"/opt/homebrew/lib","dependencies":{"tool":{"version":"1.0","missing":true}}}"#,
            r#"{"path":"/opt/homebrew/lib","problems":["bad"]}"#,
            r#"{"path":"/opt/homebrew/lib","dependencies":{},"dependencies":{}}"#,
        ] {
            assert!(parse_packages("npm", text).is_err());
        }
    }
    #[test]
    fn partial_failures_unavailable_and_cancel_are_explicit_and_sanitized() {
        let mut runner = Fake {
            calls: 0,
            outputs: VecDeque::from([
                Ok(output("rust 1.90.0\n")),
                Ok(Output {
                    code: 1,
                    stdout: "secret /Users/private".into(),
                    ..output("")
                }),
                Err(anyhow::anyhow!("secret /Users/private")),
                Ok(Output {
                    timed_out: true,
                    ..output("")
                }),
                Ok(output("not JSON /Users/private")),
            ]),
        };
        let mut requests = fixture_requests();
        requests[5].invocation = None;
        let snapshot = collect_with(
            &mut runner,
            requests,
            Arc::new(AtomicBool::new(false)),
            "123".into(),
            "macos",
        )
        .unwrap();
        assert_eq!(
            snapshot
                .providers
                .iter()
                .map(|p| p.status.as_str())
                .collect::<Vec<_>>(),
            [
                "complete",
                "failed",
                "failed",
                "failed",
                "failed",
                "unavailable"
            ]
        );
        assert!(
            !serde_json::to_string(&snapshot)
                .unwrap()
                .contains("/Users/")
        );
        let calls = runner.calls;
        assert!(
            collect_with(
                &mut runner,
                fixture_requests(),
                Arc::new(AtomicBool::new(true)),
                "123".into(),
                "macos"
            )
            .is_err()
        );
        assert_eq!(runner.calls, calls);
        let mut runner = Fake {
            calls: 0,
            outputs: VecDeque::from([Ok(Output {
                cancelled: true,
                ..output("")
            })]),
        };
        assert!(
            collect_with(
                &mut runner,
                fixture_requests(),
                Arc::new(AtomicBool::new(false)),
                "123".into(),
                "macos"
            )
            .is_err()
        );
        assert_eq!(runner.calls, 1);
    }
    #[cfg(unix)]
    #[test]
    fn homebrew_needing_runtime_bootstrap_is_not_invoked() {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let root = std::env::temp_dir().join(format!(
            "ltsc-brew-runtime-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let vendor = root.join("Library/Homebrew/vendor");
        fs::create_dir_all(root.join("bin")).unwrap();
        fs::create_dir_all(vendor.join("portable-ruby/4.0.1/bin")).unwrap();
        let brew = root.join("bin/brew");
        fs::write(&brew, b"fixture").unwrap();
        fs::write(vendor.join("portable-ruby-version"), b"4.0.1\n").unwrap();
        assert!(!brew_runtime_ready(&brew));
        fs::write(vendor.join("portable-ruby/4.0.1/bin/ruby"), b"fixture").unwrap();
        std::os::unix::fs::symlink("4.0.1", vendor.join("portable-ruby/current")).unwrap();
        assert!(!brew_runtime_ready(&brew));
        use std::os::unix::fs::PermissionsExt;
        fs::set_permissions(
            vendor.join("portable-ruby/4.0.1/bin/ruby"),
            fs::Permissions::from_mode(0o755),
        )
        .unwrap();
        assert!(brew_runtime_ready(&brew));
        fs::write(vendor.join("portable-ruby-version"), b"4.0.2\n").unwrap();
        assert!(!brew_runtime_ready(&brew));
        fs::remove_dir_all(root).unwrap();
    }
    #[test]
    fn discovery_uses_only_fixed_locations_and_never_path_or_shell() {
        let requests = requests(Path::new("/missing-home-ltsc-fixture")).unwrap();
        assert_eq!(requests.len(), 6);
        for request in requests {
            if let Some(inv) = request.invocation {
                assert!(inv.program.is_absolute());
                assert!(!inv.args.iter().any(|a| a == "-c" || a == "install"));
                if request.kind == "npm" {
                    assert!(inv.npm_node);
                    assert!(inv.args.iter().any(|a| a == "--ignore-scripts"));
                }
            }
        }
    }
}
