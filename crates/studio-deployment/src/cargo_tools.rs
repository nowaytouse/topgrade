use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};
use std::{path::PathBuf, time::Duration};
use studio_core::revision::Revision;
mod installed;
use installed::Installed;

const MAX_REQUEST_BYTES: u64 = 64 * 1024;
const MAX_TOOLS: usize = 8;
const CARGO_TIMEOUT: Duration = Duration::from_secs(45 * 60);
const GIT_TIMEOUT: Duration = Duration::from_secs(2 * 60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CargoTool {
    pub name: &'static str,
    pub repository: &'static str,
}

pub const TOOLS: [CargoTool; MAX_TOOLS] = [
    CargoTool {
        name: "ripgrep",
        repository: "https://github.com/BurntSushi/ripgrep.git",
    },
    CargoTool {
        name: "fd-find",
        repository: "https://github.com/sharkdp/fd.git",
    },
    CargoTool {
        name: "bat",
        repository: "https://github.com/sharkdp/bat.git",
    },
    CargoTool {
        name: "eza",
        repository: "https://github.com/eza-community/eza.git",
    },
    CargoTool {
        name: "zoxide",
        repository: "https://github.com/ajeetdsouza/zoxide.git",
    },
    CargoTool {
        name: "starship",
        repository: "https://github.com/starship/starship.git",
    },
    CargoTool {
        name: "just",
        repository: "https://github.com/casey/just.git",
    },
    CargoTool {
        name: "git-delta",
        repository: "https://github.com/dandavison/delta.git",
    },
];

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolRequest {
    pub name: String,
    #[serde(default)]
    pub version: Option<String>,
    #[serde(default)]
    pub git_head: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: u32,
    pub tools: Vec<ToolRequest>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResult {
    pub name: String,
    pub requested_version: Option<String>,
    pub installed_version: String,
    pub source_revision: Option<String>,
    pub action: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Report {
    pub requested: usize,
    pub verified: bool,
    pub cancelled: bool,
    pub tools: Vec<ToolResult>,
    pub detail: String,
}

pub fn validate(request: &Request) -> Result<()> {
    ensure!(
        request.schema_version == 1,
        "Unsupported Cargo tool request schema"
    );
    ensure!(
        !request.tools.is_empty() && request.tools.len() <= MAX_TOOLS,
        "Select 1 to 8 Cargo tools"
    );
    let mut names = BTreeSet::new();
    for tool in &request.tools {
        ensure!(
            TOOLS.iter().any(|allowed| allowed.name == tool.name),
            "Cargo tool is not in the reviewed catalog"
        );
        ensure!(
            names.insert(tool.name.as_str()),
            "Duplicate Cargo tool identity"
        );
        if let Some(version) = &tool.version {
            ensure!(
                !tool.git_head && valid_version(version),
                "Use an exact Cargo version or choose Git HEAD"
            );
        }
    }
    Ok(())
}

fn valid_version(version: &str) -> bool {
    version.len() <= 128 && semver::Version::parse(version).is_ok()
}

fn repository(name: &str) -> Result<&'static str> {
    TOOLS
        .iter()
        .find(|tool| tool.name == name)
        .map(|tool| tool.repository)
        .context("Cargo tool is not in the reviewed catalog")
}

pub fn save(request: &Request, path: &Path) -> Result<()> {
    validate(request)?;
    studio_core::export_document(request, path)
}

pub fn load(path: &Path) -> Result<Request> {
    let request = studio_core::json::read(path, MAX_REQUEST_BYTES)
        .context("Read Cargo tool request as JSON within the 64 KiB limit")?;
    validate(&request)?;
    Ok(request)
}

pub(crate) fn list_args(root: &Path) -> Result<Vec<String>> {
    ensure!(root.is_absolute(), "Cargo install root must be absolute");
    let path = root
        .to_str()
        .context("Cargo install root cannot be represented as text")?;
    Ok(vec![
        "install".into(),
        "--list".into(),
        "--root".into(),
        path.into(),
    ])
}

pub fn parse_inventory(text: &str) -> Result<Vec<crate::backup::Package>> {
    installed::parse(text).map(installed::packages)
}

pub(crate) fn install_args(
    root: &Path,
    name: &str,
    version: Option<&str>,
    revision: Option<&str>,
) -> Result<Vec<String>> {
    ensure!(
        root.is_absolute() && crate::developer_ids::valid("cargo", name),
        "Invalid Cargo root or tool name"
    );
    let path = root
        .to_str()
        .context("Cargo install root cannot be represented as text")?;
    let mut args = vec![
        "install".into(),
        "--root".into(),
        path.into(),
        "--locked".into(),
    ];
    if let Some(revision) = revision {
        ensure!(
            version.is_none(),
            "Choose a registry version or a Git revision"
        );
        Revision::full(revision)?;
        args.extend([
            "--force".into(),
            "--git".into(),
            repository(name)?.into(),
            "--rev".into(),
            revision.into(),
        ]);
    } else {
        args.extend(["--registry".into(), "crates-io".into()]);
        if let Some(version) = version {
            ensure!(valid_version(version), "Invalid exact Cargo version");
            args.extend(["--version".into(), version.into()]);
        }
    }
    args.push(name.to_owned());
    Ok(args)
}

fn invocation(program: &Path, args: &[String]) -> crate::process::Invocation {
    crate::process::Invocation {
        program: program.to_path_buf(),
        args: args.to_vec(),
        vscode_node: false,
        npm_node: false,
    }
}

fn step(
    runner: &mut impl crate::process::Runner,
    program: &Path,
    args: &[String],
    cancel: &Arc<AtomicBool>,
) -> Result<crate::process::Output> {
    crate::process::checked_step(runner, &invocation(program, args), cancel, "Cargo or Git")
}

fn inventory(
    runner: &mut impl crate::process::Runner,
    cargo: &Path,
    root: &Path,
    cancel: &Arc<AtomicBool>,
) -> Result<BTreeMap<String, Installed>> {
    let args = list_args(root)?;
    let output = step(runner, cargo, &args, cancel)?;
    ensure!(
        crate::process::clean_inventory("cargo", &args, &output),
        "Unexpected diagnostic in Cargo inventory"
    );
    installed::parse(&output.stdout)
}

fn git_revision(
    runner: &mut impl crate::process::Runner,
    git: &Path,
    repository: &str,
    cancel: &Arc<AtomicBool>,
) -> Result<String> {
    let args = vec![
        "ls-remote".into(),
        "--symref".into(),
        repository.into(),
        "HEAD".into(),
    ];
    let output = step(runner, git, &args, cancel)?;
    ensure!(
        output.stderr.trim().is_empty(),
        "Unexpected diagnostic while resolving Git HEAD"
    );
    let mut lines = output.stdout.lines();
    let mut line = lines.next().context("No Git HEAD advertised")?;
    if let Some(reference) = line.strip_prefix("ref: refs/heads/") {
        ensure!(
            reference
                .strip_suffix("\tHEAD")
                .is_some_and(|branch| !branch.is_empty() && !branch.contains(char::is_whitespace)),
            "Invalid advertised Git branch"
        );
        line = lines.next().context("Missing Git HEAD commit")?;
    }
    let revision = line
        .strip_suffix("\tHEAD")
        .context("Invalid Git HEAD record")?;
    ensure!(
        lines.next().is_none() && valid_revision(revision),
        "Git upstream did not return one full HEAD commit"
    );
    Ok(revision.to_owned())
}

fn valid_revision(value: &str) -> bool {
    Revision::full(value).is_ok()
}

struct RunPaths<'a> {
    cargo: &'a Path,
    git: Option<&'a Path>,
    root: &'a Path,
    evidence_path: &'a Path,
}

fn run_recorded<R: crate::process::Runner>(
    runner: &mut R,
    paths: RunPaths<'_>,
    request: &Request,
    cancel: &Arc<AtomicBool>,
    persist: &mut impl FnMut(&str, &serde_json::Value) -> Result<()>,
    cleanup: impl FnOnce(&mut R) -> Result<()>,
) -> Result<Report> {
    validate(request)?;
    let before = inventory(runner, paths.cargo, paths.root, cancel)?;
    crate::environment::record_start(
        persist,
        "cargo-install",
        serde_json::json!({
            "tools": before.values().map(|item|&item.package).collect::<Vec<_>>(),
            "scope": "Standard per-user Cargo install root; package source and build inputs are not a byte-identical environment snapshot."
        }),
        serde_json::json!({
            "request": request,
            "installation_root": paths.root,
        }),
    )?;

    let mut revisions = BTreeMap::new();
    let mut satisfied = BTreeSet::new();
    let attempt = (|| {
        for tool in request.tools.iter().filter(|tool| tool.git_head) {
            let git = paths
                .git
                .context("Git HEAD requires a local Git executable")?;
            let repository = repository(&tool.name)?;
            revisions.insert(
                tool.name.clone(),
                git_revision(runner, git, repository, cancel)?,
            );
        }
        persist(
            "resolved.json",
            &serde_json::json!({ "schema_version": 1, "git_head_revisions": revisions }),
        )
        .context("Persist resolved Cargo Git revisions before installation")?;

        for tool in &request.tools {
            crate::process::check_running(cancel)?;
            let revision = revisions.get(&tool.name).map(String::as_str);
            ensure!(
                tool.git_head == revision.is_some(),
                "Missing resolved Cargo Git revision"
            );
            if let Some(current) = before.get(&tool.name)
                && current.revision.as_deref() == revision
                && (tool.git_head
                    || tool.version.as_deref() == Some(current.package.version.as_str()))
            {
                // Never force a rebuild to paper over contradictory local records.
                current.verify(paths.root)?;
                satisfied.insert(&tool.name);
                continue;
            }
            let args = install_args(paths.root, &tool.name, tool.version.as_deref(), revision)?;
            step(runner, paths.cargo, &args, cancel)
                .with_context(|| format!("Deploy Cargo tool {}", tool.name))?;
        }

        Ok(())
    })();
    let (deployment, after) = crate::environment::post_inventory(
        attempt,
        cancel,
        || inventory(runner, paths.cargo, paths.root, cancel),
        |installed| {
            let mut tools = Vec::with_capacity(request.tools.len());
            for tool in &request.tools {
                crate::process::check_running(cancel)?;
                let observed = installed
                    .get(&tool.name)
                    .context("A selected Cargo tool is missing after deployment")?;
                ensure!(
                    observed.revision.as_ref() == revisions.get(&tool.name),
                    "Installed Cargo source differs from the selected target"
                );
                observed.verify(paths.root)?;
                let item = &observed.package;
                if let Some(version) = &tool.version {
                    ensure!(
                        item.version == *version,
                        "Installed Cargo tool version does not match the exact request"
                    );
                }
                tools.push(ToolResult {
                    name: tool.name.clone(),
                    requested_version: tool.version.clone(),
                    installed_version: item.version.clone(),
                    source_revision: observed.revision.clone(),
                    action: if satisfied.contains(&tool.name) {
                        "already satisfied".into()
                    } else if tool.git_head {
                        "installed from pinned upstream HEAD".into()
                    } else if tool.version.is_some() {
                        "installed exact version".into()
                    } else {
                        "deployed rolling crates.io request".into()
                    },
                });
            }
            crate::process::check_running(cancel)?;
            Ok(tools)
        },
    );
    let cancelled = crate::environment::cancelled(&deployment);
    let after = after.map(installed::packages);
    let missing_post_state = after.is_none() && !cancelled;
    if let Some(after) = &after {
        persist(
            "after.json",
            &serde_json::json!({ "schema_version": 1, "provider": "cargo-install", "tools": after }),
        )
        .context("Persist Cargo tool post-deployment inventory")?;
    }
    let cleanup_error = cleanup(runner).err().map(|error| format!("{error:#}"));
    let mut detail = if deployment.is_ok() {
        "Cargo listed the requested packages. Local installation records matched their source, version, and executable names. Git targets matched this run's full commit. This check does not authenticate binary contents. Build scripts run with user privileges. Changes are not automatically rolled back.".to_owned()
    } else {
        format!(
            "Deployment did not finish with a verified package state. {}{} No automatic rollback is available.",
            if cancelled {
                "The operation was cancelled; post-state was not read. "
            } else {
                "Partial changes may remain. "
            },
            if missing_post_state {
                "Post-deployment inventory is unavailable. "
            } else {
                ""
            }
        )
    };
    if let Some(error) = cleanup_error {
        detail.push_str(&format!(" Isolated Cargo cache cleanup failed: {error}."));
    }
    detail.push_str(&format!(" Evidence: {}", paths.evidence_path.display()));
    let report = match &deployment {
        Ok(tools) => Report {
            requested: request.tools.len(),
            verified: true,
            cancelled: false,
            tools: tools.clone(),
            detail,
        },
        Err(_) => Report {
            requested: request.tools.len(),
            verified: false,
            cancelled,
            tools: Vec::new(),
            detail,
        },
    };
    crate::environment::record_finish(persist, "cargo-install", report, deployment)
}

pub fn configure(request: Request, cancel: Arc<AtomicBool>) -> Result<Report> {
    validate(&request)?;
    crate::process::check_running(&cancel)?;
    #[cfg(windows)]
    let (cargo, root) = {
        let tool = crate::windows::developer_tool("cargo")?;
        (
            tool.program,
            tool.cargo_root
                .context("Missing fixed Cargo install root")?,
        )
    };
    #[cfg(not(windows))]
    let (cargo, root) = {
        let root = crate::process::user_home()?.join(".cargo");
        (root.join("bin/cargo"), root)
    };
    let git = request
        .tools
        .iter()
        .any(|tool| tool.git_head)
        .then(|| crate::process::git_program(false))
        .transpose()?;
    configure_at(cargo, git, root, request, cancel)
}

struct Native<C, G> {
    cargo: C,
    git: Option<(PathBuf, G)>,
    root: PathBuf,
    workspace: studio_core::output::Workspace,
}

impl<C: crate::process::Runner, G: crate::process::Runner> crate::process::Runner for Native<C, G> {
    fn run(
        &mut self,
        command: &crate::process::Invocation,
        cancel: &Arc<AtomicBool>,
    ) -> Result<crate::process::Output> {
        self.workspace.verify()?;
        installed::check_root(&self.root)?;
        let result = match &mut self.git {
            Some((path, git)) if *path == command.program => git.run(command, cancel),
            _ => self.cargo.run(command, cancel),
        };
        self.workspace.verify()?;
        installed::check_root(&self.root)?;
        result
    }
}

pub(crate) fn configure_at(
    cargo: PathBuf,
    git: Option<PathBuf>,
    root: PathBuf,
    request: Request,
    cancel: Arc<AtomicBool>,
) -> Result<Report> {
    validate(&request)?;
    crate::process::check_running(&cancel)?;
    installed::check_root(&root)?;
    let workspace = studio_core::output::Workspace::new("devenv-studio-cargo-")?;
    let mut runner = Native {
        cargo: crate::process::cargo_runner(&cargo, CARGO_TIMEOUT, workspace.path())?,
        git: git
            .as_ref()
            .map(|path| {
                crate::process::git_source_runner(path, GIT_TIMEOUT, workspace.path())
                    .map(|runner| (path.clone(), runner))
            })
            .transpose()?,
        root: root.clone(),
        workspace,
    };
    let history = crate::environment::deployment_history(&cancel)?;
    run_recorded(
        &mut runner,
        RunPaths {
            cargo: &cargo,
            git: git.as_deref(),
            root: &root,
            evidence_path: &history,
        },
        &request,
        &cancel,
        &mut |name, value| studio_core::export_document(value, &history.join(name)),
        |native| Ok(native.workspace.cleanup()?)
    )
    .with_context(|| format!("Cargo tool deployment evidence: {}. Selected packages may be partly changed. Inspect the records before retrying.", history.display()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::VecDeque;

    #[test]
    fn request_allows_latest_exact_prerelease_and_reviewed_git_head_only() {
        let request = Request {
            schema_version: 1,
            tools: vec![
                ToolRequest {
                    name: "ripgrep".into(),
                    version: None,
                    git_head: false,
                },
                ToolRequest {
                    name: "fd-find".into(),
                    version: Some("10.0.0-beta.1".into()),
                    git_head: false,
                },
                ToolRequest {
                    name: "bat".into(),
                    version: None,
                    git_head: true,
                },
            ],
        };
        assert!(validate(&request).is_ok());
        let mut invalid = request.clone();
        invalid.tools[0].name = "arbitrary-crate".into();
        assert!(validate(&invalid).is_err());
        let mut invalid = request.clone();
        invalid.tools[2].version = Some("1.2.3".into());
        assert!(validate(&invalid).is_err());
    }

    #[test]
    fn git_head_requires_one_full_commit_hash() {
        assert!(valid_revision(&"a".repeat(40)));
        assert!(valid_revision(&"b".repeat(64)));
        assert!(!valid_revision("deadbeef"));
        assert!(!valid_revision(&"z".repeat(40)));
    }

    #[derive(Default)]
    struct FakeRunner {
        outputs: VecDeque<String>,
        calls: Vec<crate::process::Invocation>,
    }

    impl crate::process::Runner for FakeRunner {
        fn run(
            &mut self,
            invocation: &crate::process::Invocation,
            _: &Arc<AtomicBool>,
        ) -> Result<crate::process::Output> {
            self.calls.push(invocation.clone());
            Ok(crate::process::Output {
                code: 0,
                stdout: self.outputs.pop_front().unwrap_or_default(),
                stderr: String::new(),
                cancelled: false,
                timed_out: false,
            })
        }
    }

    #[test]
    fn git_install_is_pinned_and_read_back_before_verified() {
        let revision = "0123456789abcdef0123456789abcdef01234567";
        let mut runner = FakeRunner {
            outputs: [
                "ripgrep v15.1.0:\n    rg\n".into(),
                format!("ref: refs/heads/master\\tHEAD\\n{revision}\\tHEAD\\n")
                    .replace("\\t", "\t")
                    .replace("\\n", "\n"),
                String::new(),
                pinned_list(revision),
            ]
            .into(),
            ..Default::default()
        };
        let request = Request {
            schema_version: 1,
            tools: vec![ToolRequest {
                name: "ripgrep".into(),
                version: None,
                git_head: true,
            }],
        };
        let cancel = Arc::new(AtomicBool::new(false));
        let mut evidence = BTreeMap::new();
        let workspace = fixture(revision);
        let root = workspace.path().to_owned();
        let report = run_recorded(
            &mut runner,
            RunPaths {
                cargo: &root.join("bin/cargo"),
                git: Some(&root.join("bin/git")),
                root: &root,
                evidence_path: &root.join("history"),
            },
            &request,
            &cancel,
            &mut |name, value| {
                evidence.insert(name.to_owned(), value.clone());
                Ok(())
            },
            |_| Ok(()),
        )
        .unwrap();
        assert!(report.verified);
        assert_eq!(report.tools[0].installed_version, "15.2.0");
        assert_eq!(report.tools[0].source_revision.as_deref(), Some(revision));
        let install = &runner.calls[2].args;
        assert!(install.windows(2).any(|pair| pair == ["--rev", revision]));
        assert!(evidence.contains_key("before.json"));
        assert!(evidence.contains_key("resolved.json"));
        assert!(evidence.contains_key("after.json"));
        assert!(evidence.contains_key("result.json"));
        assert_eq!(
            evidence["resolved.json"]["git_head_revisions"]["ripgrep"],
            revision
        );
        assert_eq!(evidence["after.json"]["tools"][0]["version"], "15.2.0");
        assert!(runner.outputs.is_empty());
        assert_eq!(
            runner
                .calls
                .iter()
                .filter(|inv| inv.args[0] == "ls-remote")
                .count(),
            1
        );
    }

    const REV: &str = "0123456789abcdef0123456789abcdef01234567";
    fn pinned_list(revision: &str) -> String {
        format!(
            "ripgrep v15.2.0 ({}?rev={revision}#{}):\n    rg{}\n",
            TOOLS[0].repository,
            &revision[..8],
            std::env::consts::EXE_SUFFIX
        )
    }

    fn fixture(revision: &str) -> studio_core::output::Workspace {
        use std::fs;
        let temp = studio_core::output::Workspace::new("cargo-verified-test-").unwrap();
        let root = temp.path();
        fs::create_dir(root.join("bin")).unwrap();
        let name = format!("rg{}", std::env::consts::EXE_SUFFIX);
        let path = root.join("bin").join(&name);
        fs::write(&path, b"inert").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&path, fs::Permissions::from_mode(0o700)).unwrap();
        }
        let key = format!(
            "ripgrep 15.2.0 (git+{}?rev={revision}#{revision})",
            TOOLS[0].repository
        );
        fs::write(
            root.join(".crates2.json"),
            serde_json::to_vec(
                &serde_json::json!({"installs":{(key):{"bins":[name],"profile":"release","target":crate::toolchains::hosts()[0],"features":[],"all_features":false,"no_default_features":false,"version_req":null,"rustc":"synthetic"}}}),
            )
            .unwrap(),
        )
        .unwrap();
        temp
    }

    #[test]
    fn only_exact_reviewed_sources_are_accepted_and_backup_discards_source_text() -> Result<()> {
        let valid = pinned_list(REV);
        let packages = parse_inventory(&valid)?;
        assert_eq!(packages[0].name, "ripgrep");
        assert_eq!(packages[0].version, "15.2.0");
        assert!(!serde_json::to_string(&packages)?.contains("github.com"));
        for bad in [
            valid.replace(TOOLS[0].repository, TOOLS[1].repository),
            valid.replace("github.com", "github.com.example"),
            valid.replace("https://", "https://user:private@"),
            valid.replace("?rev=", "?branch=main&rev="),
            valid.replace("#01234567", "#01234568"),
            valid.replace(REV, "01234567"),
            valid.replace("15.2.0", "1.this"),
            valid.replace("    rg", "    ../rg"),
            valid.replace("    rg", "    ../dir/rg"),
            valid.lines().next().unwrap().to_owned(),
            format!("{valid}{valid}"),
        ] {
            let err = parse_inventory(&bad).unwrap_err();
            assert!(!err.to_string().contains("private"));
        }
        for bad in ["1", "1.0", "v2.0.0", "1.2.3-01", "vnext1", "^1.2.3"] {
            assert!(
                install_args(std::env::temp_dir().as_path(), "ripgrep", Some(bad), None).is_err()
            );
        }
        Ok(())
    }

    #[test]
    fn a_matching_version_or_display_hash_alone_cannot_verify_installed_source() -> Result<()> {
        use std::fs;
        let temp = fixture(REV);
        let root = temp.path();
        let installed = installed::parse(&pinned_list(REV))?;
        let item = &installed["ripgrep"];
        item.verify(root)?;
        let receipt = root.join(".crates2.json");
        let valid = fs::read_to_string(&receipt)?;
        let name = format!("rg{}", std::env::consts::EXE_SUFFIX);
        for bad in [
            valid.replace(&format!("#{REV}"), &format!("#01234567{}", "a".repeat(32))),
            valid.replace(TOOLS[0].repository, TOOLS[1].repository),
            valid.replace("15.2.0", "15.2.1"),
            valid.replace(crate::toolchains::hosts()[0], "wasm32-unknown-unknown"),
            valid.replace("release", "dev"),
            valid.replace("\"features\":[]", "\"features\":[\"unexpected\"]"),
            valid.replace(&format!("\"{name}\""), "\"../other\""),
            valid.replace(&format!("\"{name}\""), &format!("\"{name}\",\"{name}\"")),
            valid.replace("\"installs\":", "\"installs\":{},\"installs\":"),
        ] {
            fs::write(&receipt, bad)?;
            assert!(item.verify(root).is_err());
        }
        fs::write(&receipt, valid)?;
        let path = root.join("bin").join(&name);
        fs::write(&path, [])?;
        assert!(item.verify(root).is_err());
        fs::remove_file(&path)?;
        assert!(item.verify(root).is_err());
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(std::env::current_exe()?, &path)?;
            assert!(item.verify(root).is_err());
        }
        Ok(())
    }

    #[test]
    fn actual_cargo_lists_a_synthetic_git_receipt_in_an_isolated_install_root() -> Result<()> {
        let temp = fixture(REV);
        let root = temp.path();
        let name = format!("rg{}", std::env::consts::EXE_SUFFIX);
        let source = format!("git+{}?rev={REV}#{REV}", TOOLS[0].repository);
        let metadata = format!("[v1]\n\"ripgrep 15.2.0 ({source})\" = [\"{name}\"]\n");
        std::fs::write(root.join(".crates.toml"), &metadata)?;
        // Cargo itself is the only external tool. No installation, network
        // request, user registry or user-owned installation directory.
        let cargo = Path::new(env!("CARGO"));
        let work = studio_core::output::Workspace::new("cargo-list-test-")?;
        let mut runner = crate::process::cargo_runner(cargo, Duration::from_secs(30), work.path())?;
        let items = inventory(&mut runner, cargo, root, &Arc::new(AtomicBool::new(false)))?;
        assert_eq!(items.len(), 1);
        assert_eq!(items["ripgrep"].revision.as_deref(), Some(REV));
        items["ripgrep"].verify(root)?;
        assert_eq!(
            std::fs::read_to_string(root.join(".crates.toml"))?,
            metadata
        );
        Ok(())
    }

    #[test]
    fn an_ambiguous_git_response_cannot_authorize_a_build() {
        for record in [
            format!("{REV}\tHEAD\n{REV}\tHEAD\n"),
            format!("unexpected\n{REV}\tHEAD\n"),
            format!("{REV}\trefs/heads/main\n"),
            format!("ref: refs/heads/\tHEAD\n{REV}\tHEAD\n"),
            format!("{}\tHEAD\n", REV.to_ascii_uppercase()),
        ] {
            let mut runner = FakeRunner {
                outputs: [record].into(),
                ..Default::default()
            };
            assert!(
                git_revision(
                    &mut runner,
                    &std::env::temp_dir().join("git"),
                    TOOLS[0].repository,
                    &Arc::new(AtomicBool::new(false))
                )
                .is_err()
            );
            assert_eq!(runner.calls.len(), 1);
        }
    }
}
