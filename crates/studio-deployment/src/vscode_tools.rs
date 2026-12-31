use std::collections::{BTreeMap, BTreeSet};
#[cfg(test)]
use std::fs;
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
#[cfg(test)]
use std::sync::atomic::Ordering;
use std::time::Duration;

use anyhow::{Context, ensure};
use serde::{Deserialize, Serialize};

const MAX_REQUEST_BYTES: u64 = 64 * 1024;
const MAX_EXTENSIONS: usize = 256;
const COMMAND_TIMEOUT: Duration = Duration::from_secs(20 * 60);

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionRequest {
    pub id: String,
    #[serde(default)]
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: u32,
    pub extensions: Vec<ExtensionRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ExtensionResult {
    pub id: String,
    pub requested_version: Option<String>,
    pub installed_version: Option<String>,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub requested: usize,
    pub verified: bool,
    pub cancelled: bool,
    pub extensions: Vec<ExtensionResult>,
    pub detail: String,
}

pub fn validate(request: &Request) -> anyhow::Result<()> {
    ensure!(
        request.schema_version == 1,
        "Unsupported VS Code request schema"
    );
    ensure!(
        !request.extensions.is_empty() && request.extensions.len() <= MAX_EXTENSIONS,
        "Select 1 to 256 VS Code extensions"
    );
    let mut ids = BTreeSet::new();
    for extension in &request.extensions {
        ensure!(
            crate::developer_ids::valid("vscode", &extension.id),
            "Invalid VS Code extension identity"
        );
        ensure!(
            ids.insert(extension.id.to_ascii_lowercase()),
            "Duplicate VS Code extension identity"
        );
        if let Some(version) = &extension.version {
            ensure!(
                valid_version(version),
                "Invalid exact VS Code extension version"
            );
        }
    }
    Ok(())
}

fn valid_version(version: &str) -> bool {
    version.len() <= 128 && semver::Version::parse(version).is_ok()
}

pub fn save(request: &Request, path: &Path) -> anyhow::Result<()> {
    validate(request)?;
    studio_core::export_document(request, path)
}

pub fn load(path: &Path) -> anyhow::Result<Request> {
    let request = studio_core::json::read(path, MAX_REQUEST_BYTES)
        .context("Read VS Code extension request as JSON within the 64 KiB limit")?;
    validate(&request)?;
    Ok(request)
}

pub fn parse_inventory(text: &str) -> anyhow::Result<Vec<crate::backup::Package>> {
    ensure!(
        text.len() <= 1024 * 1024 && !text.contains('\u{fffd}'),
        "Incomplete VS Code inventory"
    );
    let mut packages = BTreeMap::new();
    for line in text.lines().map(str::trim).filter(|line| !line.is_empty()) {
        let (id, version) = line
            .rsplit_once('@')
            .context("VS Code returned an extension without a version")?;
        ensure!(
            crate::developer_ids::valid("vscode", id) && valid_version(version),
            "VS Code returned an invalid extension identity or version"
        );
        ensure!(
            packages
                .insert(
                    id.to_ascii_lowercase(),
                    crate::backup::Package {
                        name: id.to_owned(),
                        version: version.to_owned()
                    }
                )
                .is_none(),
            "VS Code returned a duplicate extension identity"
        );
    }
    ensure!(
        packages.len() <= crate::backup::MAX_PACKAGES,
        "VS Code extension list exceeds count limit"
    );
    Ok(packages.into_values().collect())
}

fn cli_path(cli: &Path) -> anyhow::Result<String> {
    ensure!(cli.is_absolute(), "VS Code CLI path must be absolute");
    Ok(cli
        .to_str()
        .context("VS Code CLI path must be Unicode")?
        .into())
}

pub(crate) fn list_args(cli: &Path) -> anyhow::Result<Vec<String>> {
    Ok(vec![
        cli_path(cli)?,
        "--list-extensions".into(),
        "--show-versions".into(),
    ])
}

pub(crate) fn install_args(
    cli: &Path,
    id: &str,
    version: Option<&str>,
    force: bool,
) -> anyhow::Result<Vec<String>> {
    ensure!(
        crate::developer_ids::valid("vscode", id) && version.is_none_or(valid_version),
        "Invalid VS Code extension target"
    );
    let target = version.map_or_else(|| id.into(), |v| format!("{id}@{v}"));
    let mut args = vec![cli_path(cli)?, "--install-extension".into(), target];
    if force {
        args.push("--force".into());
    }
    Ok(args)
}

fn invocation(electron: &Path, args: Vec<String>) -> crate::process::Invocation {
    crate::process::Invocation {
        program: electron.to_path_buf(),
        args,
        vscode_node: true,
        npm_node: false,
    }
}

fn step(
    runner: &mut impl crate::process::Runner,
    electron: &Path,
    args: Vec<String>,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<crate::process::Output> {
    ensure!(electron.is_absolute(), "VS Code paths must be absolute");
    crate::process::checked_step(runner, &invocation(electron, args), cancel, "VS Code")
}

fn inventory(
    runner: &mut impl crate::process::Runner,
    electron: &Path,
    cli: &Path,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<Vec<crate::backup::Package>> {
    let output = step(runner, electron, list_args(cli)?, cancel)?;
    ensure!(
        output.stderr.trim().is_empty(),
        "Unexpected VS Code extension list diagnostic"
    );
    parse_inventory(&output.stdout)
}

fn run_recorded(
    runner: &mut impl crate::process::Runner,
    electron: &Path,
    cli: &Path,
    request: &Request,
    cancel: &Arc<AtomicBool>,
    evidence_path: &Path,
    persist: &mut impl FnMut(&str, &serde_json::Value) -> anyhow::Result<()>,
) -> anyhow::Result<Report> {
    validate(request)?;
    let before = inventory(runner, electron, cli, cancel)?;
    crate::environment::record_start(
        persist,
        "vscode-default-profile",
        serde_json::json!({
            "extensions": before,
            "scope": "The default stable Visual Studio Code user profile only. Extension packages and settings are not byte-identical machine backups."
        }),
        serde_json::json!({
            "request": request,
        }),
    )?;

    let existing: BTreeMap<_, _> = before
        .iter()
        .map(|package| (package.name.to_ascii_lowercase(), package.version.as_str()))
        .collect();
    let attempt = (|| {
        for extension in &request.extensions {
            crate::process::check_running(cancel)?;
            if extension.version.as_deref().is_some_and(|version| {
                existing
                    .get(&extension.id.to_ascii_lowercase())
                    .is_some_and(|installed| *installed == version)
            }) {
                continue;
            }
            step(
                runner,
                electron,
                install_args(cli, &extension.id, extension.version.as_deref(), true)?,
                cancel,
            )
            .with_context(|| format!("Install selected VS Code extension {}", extension.id))?;
        }
        Ok(())
    })();
    let (deployment, after) = crate::environment::post_inventory(
        attempt,
        cancel,
        || inventory(runner, electron, cli, cancel),
        |installed| {
            let observed: BTreeMap<_, _> = installed
                .iter()
                .map(|package| (package.name.to_ascii_lowercase(), package.version.as_str()))
                .collect();
            for extension in &request.extensions {
                let version = observed
                    .get(&extension.id.to_ascii_lowercase())
                    .context("A selected VS Code extension is missing after deployment")?;
                if let Some(requested) = &extension.version {
                    ensure!(
                        *version == requested,
                        "Installed VS Code extension version does not match the exact request"
                    );
                }
            }
            Ok(())
        },
    );
    let cancelled = crate::environment::cancelled(&deployment);
    let missing_post_state = after.is_none() && !cancelled;
    if let Some(packages) = &after {
        persist(
            "after.json",
            &serde_json::json!({
                "schema_version": 1,
                "provider": "vscode-default-profile",
                "extensions": packages
            }),
        )
        .context("Persist VS Code extension post-deployment inventory")?;
    }
    let observed: BTreeMap<_, _> = after
        .as_ref()
        .into_iter()
        .flatten()
        .map(|package| (package.name.to_ascii_lowercase(), package.version.as_str()))
        .collect();
    let extensions = request
        .extensions
        .iter()
        .map(|extension| {
            let installed_version = observed
                .get(&extension.id.to_ascii_lowercase())
                .map(|value| (*value).to_owned());
            let action = match (&extension.version, &installed_version) {
                _ if after.is_none() => "not verified",
                (Some(requested), Some(installed)) if requested == installed => {
                    if existing
                        .get(&extension.id.to_ascii_lowercase())
                        .is_some_and(|value| *value == requested)
                    {
                        "already satisfied"
                    } else {
                        "installed exact version"
                    }
                }
                (Some(_), Some(_)) => "version mismatch",
                (Some(_), None) | (None, None) => "not installed",
                (None, Some(_)) => "observed after rolling request",
            };
            ExtensionResult {
                id: extension.id.clone(),
                requested_version: extension.version.clone(),
                installed_version,
                action: action.into(),
            }
        })
        .collect::<Vec<_>>();
    let mut detail = if deployment.is_ok() {
        "Selected extension identities were read back from the default stable Visual Studio Code profile; exact versions matched. Rolling versions are reported as observed. Extensions run with VS Code's privileges. No automatic rollback is available.".to_owned()
    } else {
        format!(
            "Deployment did not finish with a verified extension state. Partial changes may remain. {}{}No automatic rollback is available.",
            if cancelled {
                "The operation was cancelled. No post-state was collected. "
            } else {
                ""
            },
            if missing_post_state {
                "Post-deployment inventory is unavailable. "
            } else {
                ""
            }
        )
    };
    detail.push_str(&format!(" Evidence: {}", evidence_path.display()));
    let report = Report {
        requested: request.extensions.len(),
        verified: deployment.is_ok(),
        cancelled,
        extensions,
        detail,
    };
    crate::environment::record_finish(persist, "vscode-default-profile", report, deployment)
}

pub fn configure(request: Request, cancel: Arc<AtomicBool>) -> anyhow::Result<Report> {
    validate(&request)?;
    crate::process::check_running(&cancel)?;
    let (electron, cli) = crate::backup::vscode_cli_paths()?;
    configure_at(&electron, &cli, request, cancel)
}

pub(crate) fn configure_at(
    electron: &Path,
    cli: &Path,
    request: Request,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<Report> {
    ensure!(
        crate::environment::NATIVE_RUNTIMES,
        "Unsupported VS Code host"
    );
    validate(&request)?;
    crate::process::check_running(&cancel)?;
    let work = studio_core::output::Workspace::new("studio-code-")?;
    let mut runner =
        crate::process::javascript_runner(electron, cli, COMMAND_TIMEOUT, &work, false)?;
    let history = crate::environment::deployment_history(&cancel)?;
    run_recorded(&mut runner,electron,cli,&request,&cancel,&history,&mut |name,value|
        studio_core::export_document(value,&history.join(name)))
    .with_context(||format!("VS Code extension deployment evidence: {}. Selected extensions may be partly changed. Inspect before retrying.",history.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::atomic::AtomicU64;

    static SEQUENCE: AtomicU64 = AtomicU64::new(0);

    fn request(extensions: Vec<ExtensionRequest>) -> Request {
        Request {
            schema_version: 1,
            extensions,
        }
    }

    fn extension(id: &str, version: Option<&str>) -> ExtensionRequest {
        ExtensionRequest {
            id: id.into(),
            version: version.map(str::to_owned),
        }
    }

    #[test]
    fn requests_are_opt_in_unique_and_accept_exact_prereleases() {
        assert!(
            validate(&request(vec![
                extension("rust-lang.rust-analyzer", Some("0.4.2100-beta.1")),
                extension("ms-python.python", None),
            ]))
            .is_ok()
        );
        assert!(validate(&request(Vec::new())).is_err());
        assert!(
            validate(&request(vec![
                extension("publisher.extension", None),
                extension("publisher.extension", None),
            ]))
            .is_err()
        );
        assert!(
            validate(&request(vec![extension(
                "publisher.extension",
                Some("1.2.3;--force"),
            )]))
            .is_err()
        );
        assert!(validate(&request(vec![extension("bad/id", None)])).is_err());
    }

    #[test]
    fn inventory_parser_requires_valid_unique_versioned_ids() {
        let parsed =
            parse_inventory("rust-lang.rust-analyzer@0.4.2100\nms-python.python@2026.1.0\n")
                .unwrap();
        assert_eq!(parsed.len(), 2);
        assert_eq!(parsed[0].name, "ms-python.python");
        assert!(parse_inventory("publisher.extension\n").is_err());
        assert!(parse_inventory("publisher.extension@1.0\n").is_err());
        assert!(parse_inventory("publisher.extension@1.0.0\nPublisher.Extension@2.0.0\n").is_err());
        assert!(
            validate(&request(vec![
                extension("publisher.extension", None),
                extension("Publisher.Extension", None)
            ]))
            .is_err()
        );
        assert!(parse_inventory("publisher.extension@1.0.0\npublisher.extension@1.0.0\n").is_err());
    }

    #[test]
    fn request_save_load_is_validated_and_never_overwrites() -> anyhow::Result<()> {
        let sequence = SEQUENCE.fetch_add(1, Ordering::Relaxed);
        let directory = std::env::temp_dir().join(format!("devenv-vscode-request-{sequence}"));
        fs::create_dir(&directory)?;
        let path = directory.join("extensions.json");
        let request = request(vec![extension("rust-lang.rust-analyzer", Some("0.4.2100"))]);
        save(&request, &path)?;
        assert_eq!(load(&path)?, request);
        assert!(save(&request, &path).is_err());
        fs::remove_dir_all(directory)?;
        Ok(())
    }

    struct FakeRunner {
        installed: BTreeMap<String, String>,
        installs: Vec<String>,
        fail_install: bool,
    }

    impl FakeRunner {
        fn new(installed: &[(&str, &str)]) -> Self {
            Self {
                installed: installed
                    .iter()
                    .map(|(id, version)| ((*id).into(), (*version).into()))
                    .collect(),
                installs: Vec::new(),
                fail_install: false,
            }
        }
    }

    impl crate::process::Runner for FakeRunner {
        fn run(
            &mut self,
            invocation: &crate::process::Invocation,
            _cancel: &Arc<AtomicBool>,
        ) -> anyhow::Result<crate::process::Output> {
            let (code, stdout) = match invocation.args.get(1).map(String::as_str) {
                Some("--list-extensions") => (
                    0,
                    self.installed
                        .iter()
                        .map(|(id, version)| format!("{id}@{version}\n"))
                        .collect(),
                ),
                Some("--install-extension") => {
                    let target = invocation
                        .args
                        .get(2)
                        .context("missing extension target")?
                        .clone();
                    self.installs.push(target.clone());
                    if self.fail_install {
                        (1, String::new())
                    } else {
                        let (id, version) = target
                            .rsplit_once('@')
                            .map(|(id, version)| (id, version.to_owned()))
                            .unwrap_or((target.as_str(), "9.9.9".into()));
                        self.installed.insert(id.into(), version);
                        (0, String::new())
                    }
                }
                _ => anyhow::bail!("unexpected fake VS Code invocation"),
            };
            Ok(crate::process::Output {
                code,
                stdout,
                stderr: String::new(),
                cancelled: false,
                timed_out: false,
            })
        }
    }

    fn run_recorded_for_test(
        runner: &mut FakeRunner,
        request: &Request,
        evidence: &mut BTreeMap<String, serde_json::Value>,
    ) -> anyhow::Result<Report> {
        let cancel = Arc::new(AtomicBool::new(false));
        let root = std::env::temp_dir().join("devenv-studio-vscode-fixture");
        let electron = root.join("Visual Studio Code.app/Contents/MacOS/Electron");
        let cli = root.join("Visual Studio Code.app/Contents/Resources/app/out/cli.js");
        run_recorded(
            runner,
            &electron,
            &cli,
            request,
            &cancel,
            &root.join("history"),
            &mut |name, value| {
                evidence.insert(name.into(), value.clone());
                Ok(())
            },
        )
    }

    #[test]
    fn exact_and_rolling_installations_are_read_back_before_success() -> anyhow::Result<()> {
        let mut runner = FakeRunner::new(&[]);
        let request = request(vec![
            extension("rust-lang.rust-analyzer", Some("0.4.2100-beta.1")),
            extension("ms-python.python", None),
        ]);
        let mut evidence = BTreeMap::new();
        let report = run_recorded_for_test(&mut runner, &request, &mut evidence)?;
        assert!(report.verified);
        assert_eq!(
            runner.installs,
            [
                "rust-lang.rust-analyzer@0.4.2100-beta.1",
                "ms-python.python"
            ]
        );
        assert_eq!(
            report.extensions[0].installed_version.as_deref(),
            Some("0.4.2100-beta.1")
        );
        assert_eq!(
            report.extensions[1].installed_version.as_deref(),
            Some("9.9.9")
        );
        assert_eq!(evidence["result.json"]["status"], "verified");
        Ok(())
    }

    #[test]
    fn already_satisfied_exact_extension_is_not_reinstalled() -> anyhow::Result<()> {
        let mut runner = FakeRunner::new(&[("rust-lang.rust-analyzer", "0.4.2100")]);
        let request = request(vec![extension("rust-lang.rust-analyzer", Some("0.4.2100"))]);
        let mut evidence = BTreeMap::new();
        let report = run_recorded_for_test(&mut runner, &request, &mut evidence)?;
        assert!(report.verified);
        assert!(runner.installs.is_empty());
        assert_eq!(report.extensions[0].action, "already satisfied");
        Ok(())
    }

    #[test]
    fn install_failure_records_partial_state_and_never_claims_success() {
        let mut runner = FakeRunner::new(&[]);
        runner.fail_install = true;
        let request = request(vec![extension("ms-python.python", None)]);
        let mut evidence = BTreeMap::new();
        assert!(run_recorded_for_test(&mut runner, &request, &mut evidence).is_err());
        assert_eq!(evidence["result.json"]["status"], "failed");
        assert_eq!(evidence["result.json"]["report"]["verified"], false);
        assert!(evidence.contains_key("after.json"));
    }
}
