use crate::backup::{self, Package};
use anyhow::Context;
use anyhow::ensure;
use serde::{Deserialize, Serialize};
use std::{collections::BTreeMap, path::Path};
use std::{
    collections::BTreeSet,
    sync::{Arc, atomic::AtomicBool},
};

use std::time::Duration;

const MAX_REQUEST_BYTES: usize = 1024 * 1024;

const COMMAND_TIMEOUT: Duration = Duration::from_secs(30 * 60);
const REGISTRY: &str = "https://registry.npmjs.org/";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    /// Packages must come from a complete, saved local inventory.
    pub packages: Vec<Package>,
    /// An empty value restores the recorded versions; a value selects an npm dist-tag.
    pub tag: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PackageResult {
    pub name: String,
    pub requested: String,
    pub installed: Option<String>,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub requested: usize,
    pub verified: bool,
    pub cancelled: bool,
    pub packages: Vec<PackageResult>,
    pub detail: String,
}

pub fn validate(request: &Request) -> anyhow::Result<()> {
    ensure!(
        !request.packages.is_empty() && request.packages.len() <= backup::MAX_PACKAGES,
        "Select between 1 and {} packages",
        backup::MAX_PACKAGES
    );
    let mut names = BTreeSet::new();
    for package in &request.packages {
        ensure!(
            backup::valid_name("npm", &package.name) && valid_version(&package.version),
            "Invalid npm package identity or version"
        );
        ensure!(
            names.insert(package.name.to_ascii_lowercase()),
            "Duplicate npm package identity"
        );
    }
    if let Some(tag) = &request.tag {
        ensure!(valid_tag(tag), "Invalid npm dist-tag");
    }
    ensure!(
        serde_json::to_vec(request)?.len() <= MAX_REQUEST_BYTES,
        "npm request exceeds 1 MiB"
    );
    Ok(())
}

fn valid_tag(tag: &str) -> bool {
    !tag.is_empty()
        && tag.len() <= 64
        && tag.as_bytes()[0].is_ascii_alphabetic()
        && !matches!(tag.as_bytes()[0], b'v' | b'V')
        && tag
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"._-".contains(&byte))
}

#[derive(serde::Deserialize)]
struct NpmList {
    path: String,
    #[serde(default)]
    dependencies: BTreeMap<String, NpmPackage>,
    #[serde(default)]
    problems: Vec<String>,
    #[serde(default)]
    error: Option<serde_json::Value>,
    #[serde(default)]
    invalid: Option<serde_json::Value>,
    #[serde(default)]
    missing: bool,
}
#[derive(serde::Deserialize)]
struct NpmPackage {
    name: String,
    version: String,
    path: String,
    #[serde(default)]
    resolved: Option<String>,
    #[serde(default)]
    link: bool,
    #[serde(default)]
    problems: Vec<String>,
    #[serde(default)]
    error: Option<serde_json::Value>,
    #[serde(default)]
    invalid: Option<serde_json::Value>,
    #[serde(default)]
    missing: bool,
}

fn path_matches(actual: &str, expected: &str, windows: bool) -> bool {
    if windows {
        actual
            .replace('\\', "/")
            .trim_end_matches('/')
            .eq_ignore_ascii_case(expected.replace('\\', "/").trim_end_matches('/'))
    } else {
        actual.trim_end_matches('/') == expected.trim_end_matches('/')
    }
}

pub(crate) fn parse_inventory(text: &str, root: &Path) -> anyhow::Result<Vec<Package>> {
    ensure!(
        text.len() <= 1024 * 1024 && !text.contains('\u{fffd}'),
        "Incomplete npm inventory"
    );
    let root = root.to_str().context("npm requires a Unicode prefix")?;
    let list: NpmList = studio_core::json::decode(text.as_bytes())
        .context("Parse complete npm ls --json --long output")?;
    ensure!(
        path_matches(&list.path, root, cfg!(windows)),
        "npm inspected a different global prefix"
    );
    ensure!(
        list.error.is_none()
            && list.invalid.is_none()
            && !list.missing
            && list.problems.is_empty()
            && list.dependencies.len() <= backup::MAX_PACKAGES,
        "npm reported an incomplete or invalid installed-package tree"
    );
    let mut packages = Vec::with_capacity(list.dependencies.len());
    for (id, package) in list.dependencies {
        ensure!(
            backup::valid_name("npm", &id)
                && package.name == id
                && valid_version(&package.version)
                && path_matches(
                    &package.path,
                    &format!("{}/node_modules/{id}", root.trim_end_matches('/')),
                    cfg!(windows)
                )
                && !package.link
                && package
                    .resolved
                    .as_deref()
                    .is_none_or(|url| url.starts_with("https://"))
                && package.error.is_none()
                && package.invalid.is_none()
                && !package.missing
                && package.problems.is_empty(),
            "npm returned an incomplete, invalid or mismatched installed-package identity"
        );
        packages.push(Package {
            name: id,
            version: package.version,
        });
    }
    Ok(packages)
}

fn valid_version(value: &str) -> bool {
    value.len() <= 128 && semver::Version::parse(value).is_ok()
}

pub(crate) fn inventory_root(prefix: &Path) -> std::path::PathBuf {
    if cfg!(windows) {
        prefix.to_path_buf()
    } else {
        prefix.join("lib")
    }
}

pub fn check_prefix(prefix: &Path) -> anyhow::Result<()> {
    use studio_core::input::regular_directory_if_present;
    ensure!(prefix.is_absolute(), "Expected an absolute npm prefix");
    regular_directory_if_present(prefix)?;
    if !cfg!(windows) {
        regular_directory_if_present(&prefix.join("bin"))?;
        regular_directory_if_present(&prefix.join("lib"))?;
    }
    regular_directory_if_present(&inventory_root(prefix).join("node_modules"))?;
    Ok(())
}

fn base_args(cli: &Path, prefix: &Path, command: &str) -> anyhow::Result<Vec<String>> {
    ensure!(
        cli.is_absolute() && prefix.is_absolute(),
        "npm CLI and user prefix must be absolute"
    );
    // npm rejects two config sources with the same path.
    let null = if cfg!(windows) { "NUL" } else { "/dev/null" };
    Ok(vec![
        cli.to_str().context("npm CLI path must be Unicode")?.into(),
        command.into(),
        "--global".into(),
        "--prefix".into(),
        prefix
            .to_str()
            .context("npm prefix must be Unicode")?
            .into(),
        format!("--registry={REGISTRY}"),
        format!("--userconfig={null}"),
        format!("--globalconfig={null}.ltsc-global"),
        "--no-audit".into(),
        "--no-fund".into(),
        "--no-update-notifier".into(),
        "--no-progress".into(),
        "--color=false".into(),
        "--ignore-scripts".into(),
        "--strict-ssl=true".into(),
    ])
}

pub(crate) fn list_args(cli: &Path, prefix: &Path) -> anyhow::Result<Vec<String>> {
    let mut args = base_args(cli, prefix, "ls")?;
    args.extend(["--json", "--depth=0", "--long", "--offline"].map(str::to_owned));
    Ok(args)
}

pub(crate) fn install_args(
    cli: &Path,
    prefix: &Path,
    id: &str,
    version: Option<&str>,
) -> anyhow::Result<Vec<String>> {
    ensure!(
        backup::valid_name("npm", id) && version.is_none_or(valid_version),
        "Invalid npm target"
    );
    let mut args = base_args(cli, prefix, "install")?;
    args.extend([
        "--no-save".into(),
        "--".into(),
        version.map_or_else(|| id.into(), |v| format!("{id}@{v}")),
    ]);
    Ok(args)
}

fn invocation(node: &Path, args: Vec<String>) -> crate::process::Invocation {
    crate::process::Invocation {
        program: node.to_path_buf(),
        args,
        vscode_node: false,
        npm_node: true,
    }
}

#[derive(Clone, Copy)]
struct NpmPaths<'a> {
    node: &'a Path,
    cli: &'a Path,
    prefix: &'a Path,
}

fn step(
    runner: &mut impl crate::process::Runner,
    node: &Path,
    cli: &Path,
    prefix: &Path,
    args: Vec<String>,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<crate::process::Output> {
    ensure!(
        node.is_absolute() && cli.is_absolute() && prefix.is_absolute(),
        "npm paths must be absolute"
    );
    crate::process::checked_step(runner, &invocation(node, args), cancel, "npm")
}

fn inventory(
    runner: &mut impl crate::process::Runner,
    node: &Path,
    cli: &Path,
    prefix: &Path,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<Vec<Package>> {
    let args = list_args(cli, prefix)?;
    let output = step(runner, node, cli, prefix, args, cancel)?;
    ensure!(
        output.stderr.trim().is_empty(),
        "npm emitted diagnostics; installed package state is incomplete"
    );
    parse_inventory(&output.stdout, &inventory_root(prefix))
}

/// npm 11 may emit an object, while npm 12 may wrap one record in a
/// list. In both cases require the exact identity and a single tag map.
fn tagged_version(text: &str, id: &str, tag: &str) -> anyhow::Result<String> {
    #[derive(Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Metadata {
        name: String,
        #[serde(rename = "dist-tags")]
        tags: BTreeMap<String, String>,
    }
    ensure!(
        text.len() <= 1024 * 1024 && !text.contains('\u{fffd}'),
        "Incomplete npm dist-tag metadata"
    );
    let data = studio_core::json::parse::<4096>(text.as_bytes())
        .map_err(|_| anyhow::anyhow!("Invalid npm metadata"))?;
    let value = match data {
        serde_json::Value::Array(mut entries) if entries.len() == 1 => entries.pop().unwrap(),
        other => other,
    };
    let doc: Metadata = serde_json::from_value(value)
        .map_err(|_| anyhow::anyhow!("Expected one npm dist-tag record"))?;
    ensure!(doc.name == id, "npm returned a different package identity");
    let selected = doc
        .tags
        .get(tag)
        .context("The selected npm dist-tag is unavailable")?;
    ensure!(valid_version(selected), "Invalid npm dist-tag version");
    Ok(selected.clone())
}

fn resolve(
    runner: &mut impl crate::process::Runner,
    paths: NpmPaths<'_>,
    id: &str,
    tag: &str,
    cancel: &Arc<AtomicBool>,
) -> anyhow::Result<String> {
    let mut args = base_args(paths.cli, paths.prefix, "view")?;
    args.extend(["--json", "--", id, "name", "dist-tags"].map(str::to_owned));
    let output = step(runner, paths.node, paths.cli, paths.prefix, args, cancel)?;
    ensure!(
        output.stderr.trim().is_empty(),
        "Unexpected npm registry diagnostic"
    );
    tagged_version(&output.stdout, id, tag)
}

/// Global installs may replace their own command-line entry point. Refuse
/// that target before changing any package in the selected batch.
fn check_target(paths: NpmPaths<'_>, id: &str) -> anyhow::Result<()> {
    ensure!(backup::valid_name("npm", id), "Invalid npm identity");
    check_prefix(paths.prefix)?;
    let modules = inventory_root(paths.prefix).join("node_modules");
    if let Some((scope, _)) = id.split_once('/') {
        studio_core::input::regular_directory_if_present(&modules.join(scope))?;
    }
    let package = modules.join(id);
    studio_core::input::regular_directory_if_present(&package)?;
    ensure!(
        !paths.cli.starts_with(&package)
            && !paths.node.starts_with(&package)
            && !(id == "node" && paths.node.starts_with(paths.prefix.join("bin"))),
        "Cannot replace the active Node or npm runtime during a package deployment"
    );
    Ok(())
}

fn run_recorded(
    runner: &mut impl crate::process::Runner,
    paths: NpmPaths<'_>,
    request: &Request,
    cancel: &Arc<AtomicBool>,
    evidence_path: &Path,
    persist: &mut impl FnMut(&str, &serde_json::Value) -> anyhow::Result<()>,
) -> anyhow::Result<Report> {
    let NpmPaths { node, cli, prefix } = paths;
    validate(request)?;
    let before = inventory(runner, node, cli, prefix, cancel)?;
    crate::environment::record_start(
        persist,
        "npm-global",
        serde_json::json!({
            "prefix": prefix,
            "packages": before,
            "scope": "The selected local npm prefix only. Packages and binaries are not byte-identical backups."
        }),
        serde_json::json!({
            "request": request,
            "install_scripts": "disabled",
        }),
    )?;

    let existing: BTreeMap<_, _> = before
        .iter()
        .map(|package| (package.name.as_str(), package.version.as_str()))
        .collect();
    let mut targets = BTreeMap::new();
    let attempt = (|| {
        for package in &request.packages {
            crate::process::check_running(cancel)?;
            let version = match request.tag.as_deref() {
                Some(tag) => resolve(runner, paths, &package.name, tag, cancel)?,
                None => package.version.clone(),
            };
            if existing
                .get(package.name.as_str())
                .is_none_or(|current| *current != version)
            {
                check_target(paths, &package.name)?;
            }
            targets.insert(package.name.clone(), version);
        }
        persist("resolved.json",&serde_json::json!({"schema_version":1,"provider":"npm-global","tag":request.tag,"versions":targets}))
            .context("Persist selected npm versions before installation")?;
        for package in &request.packages {
            crate::process::check_running(cancel)?;
            let pinned = targets.get(&package.name).context("Missing npm target")?;
            if existing
                .get(package.name.as_str())
                .is_some_and(|v| *v == pinned)
            {
                continue;
            }
            check_target(paths, &package.name)?;
            let args = install_args(cli, prefix, &package.name, Some(pinned))?;
            step(runner, node, cli, prefix, args, cancel)
                .with_context(|| format!("Install selected npm package {}", package.name))?;
        }
        Ok(())
    })();
    let (deployment, after) = crate::environment::post_inventory(
        attempt,
        cancel,
        || inventory(runner, node, cli, prefix, cancel),
        |installed| {
            let observed: BTreeMap<_, _> = installed
                .iter()
                .map(|package| (package.name.as_str(), package.version.as_str()))
                .collect();
            for package in &request.packages {
                let version = observed
                    .get(package.name.as_str())
                    .context("A selected npm package is missing after deployment")?;
                ensure!(
                    targets
                        .get(&package.name)
                        .is_some_and(|target| *version == target),
                    "Installed npm package version does not match this deployment's target"
                );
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
                "provider": "npm-global",
                "prefix": prefix,
                "packages": packages
            }),
        )
        .context("Persist npm global package post-deployment inventory")?;
    }
    let observed: BTreeMap<_, _> = after
        .as_ref()
        .into_iter()
        .flatten()
        .map(|package| (package.name.as_str(), package.version.as_str()))
        .collect();
    let packages = request
        .packages
        .iter()
        .map(|package| {
            let installed = observed
                .get(package.name.as_str())
                .map(|version| (*version).to_owned());
            let requested = request
                .tag
                .clone()
                .unwrap_or_else(|| package.version.clone());
            let action = match (&installed, targets.get(&package.name)) {
                _ if after.is_none() => "not verified",
                (None, _) => "not installed",
                (_, None) => "unresolved",
                (Some(version), Some(target)) if version == target => {
                    if existing
                        .get(package.name.as_str())
                        .is_some_and(|before| *before == target)
                    {
                        "already satisfied"
                    } else if deployment.is_err() {
                        "observed after failure"
                    } else {
                        "installed exact version"
                    }
                }
                _ => "version mismatch",
            };
            PackageResult {
                name: package.name.clone(),
                requested,
                installed,
                action: action.into(),
            }
        })
        .collect::<Vec<_>>();
    let mut detail = if deployment.is_ok() {
        if let Some(tag) = &request.tag {
            format!(
                "Selected package identities and pinned versions matched the {tag} dist-tag snapshot in the local npm prefix. "
            )
        } else {
            "Selected package identities and exact saved versions were read back from the selected local npm prefix. ".into()
        }
    } else {
        format!(
            "Deployment did not finish with a verified package state. Partial changes may remain. {}{}",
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
    detail.push_str(
        " npm lifecycle scripts were disabled; packages that require install scripts may not work. No automatic rollback is available.",
    );
    detail.push_str(&format!(" Evidence: {}.", evidence_path.display()));
    let report = Report {
        requested: request.packages.len(),
        verified: deployment.is_ok(),
        cancelled,
        packages,
        detail,
    };
    crate::environment::record_finish(persist, "npm-global", report, deployment)
}

pub fn configure(request: Request, cancel: Arc<AtomicBool>) -> anyhow::Result<Report> {
    validate(&request)?;
    crate::process::check_running(&cancel)?;
    let (node, cli, prefix) = backup::npm_cli_paths()?;
    configure_at(&node, &cli, &prefix, request, cancel)
}

pub(crate) fn configure_at(
    node: &Path,
    cli: &Path,
    prefix: &Path,
    request: Request,
    cancel: Arc<AtomicBool>,
) -> anyhow::Result<Report> {
    ensure!(
        crate::environment::NATIVE_RUNTIMES,
        "Unsupported npm deployment host"
    );
    validate(&request)?;
    crate::process::check_running(&cancel)?;
    let work = studio_core::output::Workspace::new("studio-npm-")?;
    let mut runner = crate::process::javascript_runner(node, cli, COMMAND_TIMEOUT, &work, false)?;
    let profile = crate::network::active_profile().map_or_else(crate::network::load_current, Ok)?;
    crate::network::with_profile(&profile, || {
        let history = crate::environment::deployment_history(&cancel)?;
        run_recorded(&mut runner,NpmPaths{node,cli,prefix},&request,&cancel,&history,
            &mut |name,value|studio_core::export_document(value,&history.join(name)))
            .with_context(||format!("npm redeployment evidence: {}. Selected packages may be partly changed. Inspect before retrying.",history.display()))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{Invocation, Output, Runner};
    use std::{collections::VecDeque, sync::atomic::AtomicBool};

    struct FakeRunner {
        outputs: VecDeque<Output>,
        calls: Vec<Invocation>,
    }

    impl Runner for FakeRunner {
        fn run(
            &mut self,
            invocation: &Invocation,
            _cancel: &Arc<AtomicBool>,
        ) -> anyhow::Result<Output> {
            self.calls.push(invocation.clone());
            self.outputs
                .pop_front()
                .context("Unexpected npm command in test")
        }
    }

    fn test_paths(prefix: &Path) -> NpmPaths<'_> {
        NpmPaths {
            node: Path::new(if cfg!(windows) {
                r"C:\tools\node.exe"
            } else {
                "/opt/homebrew/bin/node"
            }),
            cli: Path::new(if cfg!(windows) {
                r"C:\tools\npm-cli.js"
            } else {
                "/opt/homebrew/lib/node_modules/npm/bin/npm-cli.js"
            }),
            prefix,
        }
    }

    fn result(code: u32, stdout: String) -> Output {
        Output {
            code,
            stdout,
            stderr: String::new(),
            cancelled: false,
            timed_out: false,
        }
    }

    fn listing(prefix: &Path, packages: &[(&str, &str)]) -> String {
        let dependencies: serde_json::Map<_, _> = packages
            .iter()
            .map(|(name, version)| {
                (
                    (*name).to_owned(),
                    serde_json::json!({ "name": name,"version": version,"path":inventory_root(prefix).join("node_modules").join(name) }),
                )
            })
            .collect();
        serde_json::json!({
            "path":inventory_root(prefix),
            "dependencies": dependencies,
        })
        .to_string()
    }

    fn request(tag: Option<&str>) -> Request {
        Request {
            packages: vec![Package {
                name: "@scope/tool".into(),
                version: "1.2.3-beta.1".into(),
            }],
            tag: tag.map(str::to_owned),
        }
    }

    #[test]
    fn inventory_uses_host_path_rules_and_rejects_nested_duplicate_fields() {
        assert!(path_matches(
            r"C:\Users\User\AppData\Roaming\npm",
            "c:/users/user/appdata/roaming/npm/",
            true
        ));
        assert!(!path_matches("/users/Foo", "/users/foo", false));
        assert!(!path_matches(r"/users\Foo", "/users/Foo", false));
        let root = std::env::temp_dir().join("NPM Root");
        let valid = listing(&root, &[("@scope/tool", "1.2.3-beta.1")]);
        let check = |text: &str| parse_inventory(text, &inventory_root(&root));
        assert!(check(&valid).is_ok());
        let mut document: serde_json::Value = serde_json::from_str(&valid).unwrap();
        for (key, value) in [
            ("version", "1.2"),
            ("version", "01.0.0"),
            ("name", "another"),
            ("path", "/wrong/node_modules/tool"),
            ("resolved", "../local"),
            ("resolved", "link:../local"),
            ("resolved", "file:///private"),
        ] {
            let mut changed = document.clone();
            changed["dependencies"]["@scope/tool"][key] = value.into();
            assert!(check(&changed.to_string()).is_err(), "{key}");
        }
        document["dependencies"]["@scope/tool"]["hidden"] = serde_json::json!({"x":1});
        let repeated = document
            .to_string()
            .replace(r#""x":1"#, r#""x":1,"\u0078":2"#);
        assert!(check(&repeated).is_err());
    }

    #[test]
    fn request_requires_inventory_identities_and_safe_dist_tags() {
        assert!(validate(&request(Some("beta"))).is_ok());
        assert!(validate(&request(Some("nightly-2026-03"))).is_ok());
        assert!(validate(&request(Some("latest"))).is_ok());
        assert!(validate(&request(Some("v1.4"))).is_err());
        assert!(validate(&request(Some("1.4"))).is_err());
        let mut invalid = request(Some("../registry"));
        assert!(validate(&invalid).is_err());
        invalid = request(None);
        invalid.packages[0].name = "@scope/tool;touch".into();
        assert!(validate(&invalid).is_err());
        invalid = request(None);
        invalid.packages.push(invalid.packages[0].clone());
        assert!(validate(&invalid).is_err());
    }

    #[test]
    fn exact_saved_version_skips_matching_packages_and_is_read_back() {
        let prefix = std::env::temp_dir().join("devenv-studio-npm-fixture");
        let prefix = prefix.as_path();
        let inventory = listing(prefix, &[("@scope/tool", "1.2.3-beta.1")]);
        let mut runner = FakeRunner {
            outputs: [result(0, inventory.clone()), result(0, inventory)]
                .into_iter()
                .collect(),
            calls: vec![],
        };
        let mut evidence: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        let report = run_recorded(
            &mut runner,
            test_paths(prefix),
            &request(None),
            &Arc::new(AtomicBool::new(false)),
            &prefix.join("history"),
            &mut |name, value| {
                evidence.insert(name.into(), value.clone());
                Ok(())
            },
        )
        .unwrap();
        assert!(report.verified);
        assert_eq!(runner.calls.len(), 2);
        assert_eq!(evidence["result.json"]["status"], "verified");
        assert_eq!(report.packages[0].action, "already satisfied");
    }

    #[test]
    fn dist_tag_install_is_safe_and_requires_post_install_readback() {
        let prefix = std::env::temp_dir().join("devenv-studio-npm-fixture");
        let prefix = prefix.as_path();
        let before = listing(prefix, &[("@scope/tool", "1.2.3")]);
        let after = listing(prefix, &[("@scope/tool", "2.0.0-beta.1")]);
        let mut runner = FakeRunner {
            outputs: [
                result(0, before),
                result(
                    0,
                    r#"[{"name":"@scope/tool","dist-tags":{"beta":"2.0.0-beta.1"}}]"#.into(),
                ),
                result(0, String::new()),
                result(0, after),
            ]
            .into_iter()
            .collect(),
            calls: vec![],
        };
        let report = run_recorded(
            &mut runner,
            test_paths(prefix),
            &request(Some("beta")),
            &Arc::new(AtomicBool::new(false)),
            &prefix.join("history"),
            &mut |_, _| Ok(()),
        )
        .unwrap();
        assert!(report.verified);
        assert_eq!(
            report.packages[0].installed.as_deref(),
            Some("2.0.0-beta.1")
        );
        assert_eq!(runner.calls.len(), 4);
        assert_eq!(runner.calls[1].args[1], "view");
        let args = &runner.calls[2].args;
        assert!(args.iter().any(|arg| arg == "--ignore-scripts"));
        assert!(
            args.iter()
                .any(|arg| arg == "--registry=https://registry.npmjs.org/")
        );
        assert!(args.iter().any(|arg| arg == "@scope/tool@2.0.0-beta.1"));
        assert!(args.iter().any(|arg| arg == "--"));
    }

    #[test]
    fn tag_metadata_must_be_unique_and_for_the_requested_package() {
        let parse = |text: &str| tagged_version(text, "@scope/tool", "beta");
        let valid = r#"{"name":"@scope/tool","dist-tags":{"beta":"1.2.3","latest":"2.0.1"}}"#;
        assert_eq!(parse(valid).unwrap(), "1.2.3");
        assert_eq!(parse(&format!("[{valid}]")).unwrap(), "1.2.3");
        for bad in [
            format!("[{valid},{valid}]"),
            valid.replace("tool", "other"),
            valid.replace("beta", "Beta"),
            valid.replace("1.2.3", "latest"),
            valid.replace("1.2.3", "git+ssh://private"),
            valid.replace("latest", "beta"),
            valid.replace("latest", r#"b\u0065ta"#),
            valid.replace("dist-tags", "versions"),
            "[]".into(),
        ] {
            assert!(parse(&bad).is_err());
        }
    }

    #[test]
    fn active_tools_and_linked_package_destinations_cannot_be_overwritten() -> anyhow::Result<()> {
        let work = studio_core::output::Workspace::new("npm-target-")?;
        let prefix = work.path();
        let root = inventory_root(prefix).join("node_modules");
        let cli = root.join("npm/bin/npm-cli.js");
        let node = prefix.join("bin/node");
        let paths = NpmPaths {
            node: &node,
            cli: &cli,
            prefix,
        };
        assert!(check_target(paths, "npm").is_err());
        assert!(check_target(paths, "node").is_err());
        assert!(check_target(paths, "typescript").is_ok());
        std::fs::create_dir_all(&root)?;
        std::fs::write(root.join("invalid"), b"fixture")?;
        assert!(check_target(paths, "invalid").is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(prefix, root.join("@scope"))?;
            assert!(check_target(paths, "@scope/tool").is_err());
        }
        Ok(())
    }

    #[test]
    fn every_selected_tag_and_its_record_are_required_before_installation() {
        let prefix = std::env::temp_dir().join("npm-batch");
        for reject_record in [false, true] {
            let mut selected = request(Some("beta"));
            selected.packages.push(Package {
                name: "second".into(),
                version: "1.0.0".into(),
            });
            let mut runner = FakeRunner {
                calls: vec![],
                outputs: [
                    result(0, listing(&prefix, &[])),
                    result(
                        0,
                        r#"{"name":"@scope/tool","dist-tags":{"beta":"3.0.0"}}"#.into(),
                    ),
                    result(
                        0,
                        if reject_record {
                            r#"{"name":"second","dist-tags":{"beta":"2.0.0"}}"#
                        } else {
                            r#"{"name":"second","dist-tags":{"latest":"1.2.0"}}"#
                        }
                        .into(),
                    ),
                    result(0, listing(&prefix, &[])),
                ]
                .into_iter()
                .collect(),
            };
            let mut events = Vec::new();
            let attempt = run_recorded(
                &mut runner,
                test_paths(&prefix),
                &selected,
                &Arc::new(AtomicBool::new(false)),
                &prefix,
                &mut |name, value| {
                    events.push(name.to_owned());
                    if name == "resolved.json" {
                        assert!(reject_record);
                        assert_eq!(value["versions"]["@scope/tool"], "3.0.0");
                        assert_eq!(value["versions"]["second"], "2.0.0");
                        anyhow::bail!("cannot publish");
                    }
                    if name == "result.json" {
                        assert_eq!(value["status"], "failed");
                    }
                    Ok(())
                },
            );
            assert!(attempt.is_err());
            assert_eq!(events.last().unwrap(), "result.json");
            assert_eq!(
                events.iter().any(|name| name == "resolved.json"),
                reject_record
            );
            assert_eq!(
                runner
                    .calls
                    .iter()
                    .map(|cmd| cmd.args[1].as_str())
                    .collect::<Vec<_>>(),
                ["ls", "view", "view", "ls"]
            );
        }
    }

    #[test]
    fn failed_install_records_observed_partial_state_and_never_claims_success() {
        let prefix = std::env::temp_dir().join("devenv-studio-npm-fixture");
        let prefix = prefix.as_path();
        let inventory = listing(prefix, &[("@scope/tool", "1.2.3")]);
        let mut runner = FakeRunner {
            outputs: [
                result(0, inventory.clone()),
                result(
                    0,
                    r#"{"name":"@scope/tool","dist-tags":{"next":"1.3.0"}}"#.into(),
                ),
                result(1, String::new()),
                result(0, inventory),
            ]
            .into_iter()
            .collect(),
            calls: vec![],
        };
        let mut evidence: BTreeMap<String, serde_json::Value> = BTreeMap::new();
        assert!(
            run_recorded(
                &mut runner,
                test_paths(prefix),
                &request(Some("next")),
                &Arc::new(AtomicBool::new(false)),
                &prefix.join("history"),
                &mut |name, value| {
                    evidence.insert(name.into(), value.clone());
                    Ok(())
                },
            )
            .is_err()
        );
        assert_eq!(evidence["result.json"]["status"], "failed");
        assert!(evidence.contains_key("after.json"));
    }
}
