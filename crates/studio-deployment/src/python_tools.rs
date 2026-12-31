//! Explicit uv-managed Python command-tool redeployment.
use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;
#[cfg(test)]
use std::collections::VecDeque;
#[cfg(test)]
use std::fs;
use std::time::Duration;
use std::{
    collections::BTreeSet,
    path::Path,
    sync::{Arc, atomic::AtomicBool},
};

const MAX_TOOLS: usize = 512;

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PythonTool {
    pub name: String,
    /// An exact observed/requested PyPI version; None follows the current index release.
    pub version: Option<String>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Request {
    pub schema_version: u32,
    pub tools: Vec<PythonTool>,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ToolResult {
    pub name: String,
    pub requested_version: Option<String>,
    pub installed_version: String,
    pub action: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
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
        "Unsupported Python tool request schema"
    );
    ensure!(
        !request.tools.is_empty() && request.tools.len() <= MAX_TOOLS,
        "Select 1 to 512 Python tools"
    );
    let mut names = BTreeSet::new();
    for tool in &request.tools {
        let normalized =
            crate::normalize_pip_id(&tool.name).context("Invalid PyPI package name")?;
        ensure!(
            crate::developer_ids::valid("uv", &tool.name),
            "Invalid PyPI package name"
        );
        ensure!(names.insert(normalized), "Duplicate Python tool identity");
        if let Some(version) = &tool.version {
            ensure!(
                !version.is_empty()
                    && version.len() <= 128
                    && version
                        .as_bytes()
                        .first()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && version
                        .as_bytes()
                        .last()
                        .is_some_and(u8::is_ascii_alphanumeric)
                    && version.bytes().any(|byte| byte.is_ascii_digit())
                    && version
                        .bytes()
                        .all(|byte| { byte.is_ascii_alphanumeric() || b".+_!-".contains(&byte) }),
                "Use a plain exact PyPI version or select the rolling release"
            );
        }
    }
    Ok(())
}
pub fn save(request: &Request, path: &Path) -> Result<()> {
    validate(request)?;
    studio_core::export_document(request, path)
}
pub fn load(path: &Path) -> Result<Request> {
    let request = studio_core::json::read(path, studio_core::MAX_INPUT_BYTES)
        .context("Read Python tool request as JSON within the 1 MiB limit")?;
    validate(&request)?;
    Ok(request)
}
fn step(
    runner: &mut impl crate::process::Runner,
    program: &Path,
    args: &[String],
    cancel: &Arc<AtomicBool>,
) -> Result<String> {
    let output = crate::process::checked_step(
        runner,
        &crate::process::Invocation {
            program: program.to_path_buf(),
            args: args.to_vec(),
            vscode_node: false,
            npm_node: false,
        },
        cancel,
        "uv",
    )?;
    if args == list_args() {
        ensure!(
            crate::process::clean_inventory("uv", args, &output),
            "Unexpected diagnostic in uv tool inventory"
        );
    }
    Ok(output.stdout)
}
pub fn list_args() -> Vec<String> {
    [
        "tool",
        "list",
        "--no-config",
        "--no-progress",
        "--color",
        "never",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect()
}
pub fn install_args(name: &str, version: Option<&str>) -> Vec<String> {
    let mut args = vec!["tool".into(), "install".into()];
    if version.is_some() {
        args.push("--force".into());
    }
    args.extend(
        [
            "--no-config",
            "--no-progress",
            "--color",
            "never",
            "--no-python-downloads",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    args.push(match version {
        Some(version) => format!("{name}=={version}"),
        None => name.to_owned(),
    });
    args
}

fn inventory(
    runner: &mut impl crate::process::Runner,
    program: &Path,
    cancel: &Arc<AtomicBool>,
) -> Result<Vec<crate::backup::Package>> {
    crate::backup::parse_uv_output(&step(runner, program, &list_args(), cancel)?)
}
pub fn capture(cancel: Arc<AtomicBool>) -> Result<Vec<crate::backup::Package>> {
    capture_at(crate::backup::uv_program()?, cancel)
}

pub(crate) fn capture_at(
    program: std::path::PathBuf,
    cancel: Arc<AtomicBool>,
) -> Result<Vec<crate::backup::Package>> {
    inventory(
        &mut crate::process::runtime(
            &program,
            Duration::from_secs(60),
            None,
            crate::process::configure_python_tools,
        )?,
        &program,
        &cancel,
    )
}
pub fn configure(request: Request, cancel: Arc<AtomicBool>) -> Result<Report> {
    validate(&request)?;
    configure_at(crate::backup::uv_program()?, request, cancel)
}

pub(crate) fn configure_at(
    program: std::path::PathBuf,
    request: Request,
    cancel: Arc<AtomicBool>,
) -> Result<Report> {
    validate(&request)?;
    let history = crate::environment::deployment_history(&cancel)?;
    let mut runner = crate::process::runtime(
        &program,
        Duration::from_secs(45 * 60),
        None,
        crate::process::configure_python_tools,
    )?;
    let report = run_recorded(
        &mut runner,
        &program,
        &request,
        &cancel,
        &mut |name, value| studio_core::export_document(value, &history.join(name)),
        Some(&history),
    )
    .with_context(|| format!(
        "Python tool deployment evidence: {}. Selected tools may be partly changed; inspect before retrying.",
        history.display()
    ))?;
    Ok(report)
}
fn run_recorded(
    runner: &mut impl crate::process::Runner,
    program: &Path,
    request: &Request,
    cancel: &Arc<AtomicBool>,
    persist: &mut impl FnMut(&str, &serde_json::Value) -> Result<()>,
    evidence_path: Option<&Path>,
) -> Result<Report> {
    validate(request)?;
    let before = inventory(runner, program, cancel)?;
    crate::environment::record_start(
        persist,
        "uv-tool",
        serde_json::json!({
            "tools":before,
        "scope":"Only uv-managed command tools; pipx environments and project dependencies are separate."
        }),
        serde_json::json!({
            "request":request,
            "python_downloads":false,
        }),
    )?;

    let existing: BTreeMap<_, _> = before
        .iter()
        .map(|item| {
            (
                crate::normalize_pip_id(&item.name).unwrap_or_default(),
                item.version.as_str(),
            )
        })
        .collect();
    let attempt = (|| {
        for tool in &request.tools {
            crate::process::check_running(cancel)?;
            let current = existing
                .get(&crate::normalize_pip_id(&tool.name).unwrap_or_default())
                .copied();
            if let (Some(requested), Some(installed)) = (tool.version.as_deref(), current)
                && requested == installed
            {
                continue;
            }
            let args = install_args(&tool.name, tool.version.as_deref());
            step(runner, program, &args, cancel)
                .with_context(|| format!("Deploy selected Python tool {}", tool.name))?;
        }
        Ok(())
    })();
    let (deployment, after) = crate::environment::post_inventory(
        attempt,
        cancel,
        || inventory(runner, program, cancel),
        |installed| {
            let observed: BTreeMap<_, _> = installed
                .iter()
                .map(|item| {
                    (
                        crate::normalize_pip_id(&item.name).unwrap_or_default(),
                        item,
                    )
                })
                .collect();
            let mut results = Vec::with_capacity(request.tools.len());
            for tool in &request.tools {
                let item = observed
                    .get(&crate::normalize_pip_id(&tool.name).unwrap_or_default())
                    .context("A selected Python tool is missing after deployment")?;
                if let Some(version) = &tool.version {
                    ensure!(
                        item.version == *version,
                        "Installed Python tool version does not match the exact request"
                    );
                }
                let action = if tool.version.as_deref().is_some_and(|version| {
                    existing
                        .get(&crate::normalize_pip_id(&tool.name).unwrap_or_default())
                        .is_some_and(|installed| *installed == version)
                }) {
                    "already satisfied"
                } else if tool.version.is_some() {
                    "installed exact version"
                } else {
                    "deployed rolling request"
                };
                results.push(ToolResult {
                    name: tool.name.clone(),
                    requested_version: tool.version.clone(),
                    installed_version: item.version.clone(),
                    action: action.into(),
                });
            }
            Ok(results)
        },
    );
    let cancelled = crate::environment::cancelled(&deployment);
    let missing_post_state = after.is_none() && !cancelled;
    if let Some(packages) = after {
        persist(
            "after.json",
            &serde_json::json!({
                "schema_version":1,"provider":"uv-tool","tools":packages,
            }),
        )
        .context("Persist uv tool post-deployment inventory")?;
    }
    let mut report = match &deployment {
        Ok(tools) => Report {
            requested: request.tools.len(),
            verified: true,
            cancelled: false,
            tools: tools.clone(),
            detail: format!(
                "Selected uv tool identities were verified and fixed versions matched. Rolling requests resolve from the selected index at run time and may differ next run; project dependencies and bit-identical restoration were not verified.{}",
                evidence_path
                    .map(|path| format!(" Evidence: {}", path.display()))
                    .unwrap_or_default()
            ),
        },
        Err(_) => Report {
            requested: request.tools.len(),
            verified: false,
            cancelled,
            tools: Vec::new(),
            detail: format!(
                "Deployment did not complete with verified tool state. Partial changes may remain; no automatic rollback is available.{}",
                evidence_path
                    .map(|path| format!(" Evidence: {}", path.display()))
                    .unwrap_or_default()
            ),
        },
    };
    if missing_post_state {
        report
            .detail
            .push_str(" Post-deployment inventory is unavailable.");
    }
    crate::environment::record_finish(persist, "uv-tool", report, deployment)
}
#[cfg(test)]
mod tests {
    use super::*;
    use crate::process::{Invocation, Output, Runner};
    use std::path::PathBuf;

    struct Fake {
        calls: Vec<Invocation>,
        outputs: VecDeque<Output>,
    }
    impl Runner for Fake {
        fn run(&mut self, invocation: &Invocation, _: &Arc<AtomicBool>) -> Result<Output> {
            self.calls.push(invocation.clone());
            self.outputs.pop_front().context("Missing fake output")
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
    fn request() -> Request {
        Request {
            schema_version: 1,
            tools: vec![
                PythonTool {
                    name: "ruff".into(),
                    version: Some("0.14.0".into()),
                },
                PythonTool {
                    name: "mypy".into(),
                    version: None,
                },
                PythonTool {
                    name: "black".into(),
                    version: Some("25.0.0".into()),
                },
            ],
        }
    }
    #[test]
    fn request_accepts_exact_and_rolling_but_rejects_injection_duplicates_and_unknown_fields() {
        validate(&request()).unwrap();
        for name in [
            "",
            "../ruff",
            "-x",
            "ruff==1",
            "git+https://example.invalid/x",
            "ruff\n--help",
        ] {
            let request = Request {
                schema_version: 1,
                tools: vec![PythonTool {
                    name: name.into(),
                    version: None,
                }],
            };
            assert!(validate(&request).is_err(), "{name}");
        }
        for version in ["", "--help", "1.0;extra", "https://example.invalid"] {
            let request = Request {
                schema_version: 1,
                tools: vec![PythonTool {
                    name: "ruff".into(),
                    version: Some(version.into()),
                }],
            };
            assert!(validate(&request).is_err(), "{version}");
        }
        let duplicate = Request {
            schema_version: 1,
            tools: vec![
                PythonTool {
                    name: "friendly_name".into(),
                    version: None,
                },
                PythonTool {
                    name: "friendly.name".into(),
                    version: None,
                },
            ],
        };
        assert!(validate(&duplicate).is_err());
        assert!(
            serde_json::from_str::<Request>(r#"{"schema_version":1,"tools":[],"confirmed":true}"#)
                .is_err()
        );
    }
    #[test]
    fn request_roundtrip_preserves_exact_choices_and_export_is_no_clobber() -> Result<()> {
        struct Directory(PathBuf);
        impl Drop for Directory {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let directory = Directory(std::env::temp_dir().join(format!(
                "studio-python-request-{}-{}-{}",
                std::process::id(),
                std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)?
                    .as_nanos(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            )));
        fs::create_dir(&directory.0).context("Create isolated Python request test directory")?;
        let path = directory.0.join("request.json");
        save(&request(), &path)?;
        assert_eq!(load(&path)?, request());
        assert!(save(&request(), &path).is_err());
        Ok(())
    }
    #[test]
    fn selected_tools_use_uv_only_and_exact_or_rolling_deployments_are_verified() {
        let mut fake = Fake {
            calls: Vec::new(),
            outputs: VecDeque::from([
                output("ruff v0.14.0\n- ruff\nmypy v1.18.0\n- mypy\n"),
                output(""),
                output(""),
                output("ruff v0.14.0\n- ruff\nmypy v1.19.0\n- mypy\nblack v25.0.0\n- black\n"),
            ]),
        };
        let mut records: Vec<(String, serde_json::Value)> = Vec::new();
        let report = run_recorded(
            &mut fake,
            &std::env::temp_dir().join("uv"),
            &request(),
            &Arc::new(AtomicBool::new(false)),
            &mut |name, value| {
                records.push((name.into(), value.clone()));
                Ok(())
            },
            None,
        )
        .unwrap();
        assert!(report.verified);
        assert_eq!(
            report
                .tools
                .iter()
                .map(|item| item.installed_version.as_str())
                .collect::<Vec<_>>(),
            ["0.14.0", "1.19.0", "25.0.0"]
        );
        assert_eq!(fake.calls.len(), 4);
        assert_eq!(
            fake.calls[1].args,
            [
                "tool",
                "install",
                "--no-config",
                "--no-progress",
                "--color",
                "never",
                "--no-python-downloads",
                "mypy"
            ]
        );
        assert_eq!(
            fake.calls[2].args,
            [
                "tool",
                "install",
                "--force",
                "--no-config",
                "--no-progress",
                "--color",
                "never",
                "--no-python-downloads",
                "black==25.0.0"
            ]
        );
        assert_eq!(
            records
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            ["before.json", "request.json", "after.json", "result.json"]
        );
    }
    #[test]
    fn failure_is_persisted_as_unverified_and_never_claims_success() {
        let mut fake = Fake {
            calls: Vec::new(),
            outputs: VecDeque::from([
                output(""),
                Output {
                    code: 1,
                    ..output("")
                },
            ]),
        };
        let mut terminal = None;
        assert!(
            run_recorded(
                &mut fake,
                &std::env::temp_dir().join("uv"),
                &Request {
                    schema_version: 1,
                    tools: vec![PythonTool {
                        name: "ruff".into(),
                        version: None
                    }]
                },
                &Arc::new(AtomicBool::new(false)),
                &mut |name, value| {
                    if name == "result.json" {
                        terminal = Some(value.clone());
                    }
                    Ok(())
                },
                None,
            )
            .is_err()
        );
        let result = terminal.unwrap();
        assert_eq!(result["status"], "failed");
        assert!(
            result["report"]["detail"]
                .as_str()
                .unwrap()
                .contains("inventory is unavailable")
        );
        assert_eq!(fake.calls.len(), 3);
        assert_eq!(fake.calls[2].args, list_args());
    }
    #[test]
    fn failure_gets_only_one_offline_probe_and_cancellation_gets_none() {
        for cancelled in [false, true] {
            let mut fake = Fake {
                calls: vec![],
                outputs: VecDeque::from([
                    output(""),
                    Output {
                        code: 1,
                        cancelled,
                        ..output("")
                    },
                    output("ruff v0.14.0\n- ruff\n"),
                ]),
            };
            let mut evidence = BTreeMap::new();
            let result = run_recorded(
                &mut fake,
                &std::env::temp_dir().join("uv"),
                &Request {
                    schema_version: 1,
                    tools: vec![PythonTool {
                        name: "ruff".into(),
                        version: Some("0.14.0".into()),
                    }],
                },
                &Arc::new(AtomicBool::new(false)),
                &mut |name, value| {
                    evidence.insert(name.to_owned(), value.clone());
                    Ok(())
                },
                None,
            );
            let terminal = &evidence["result.json"];
            assert_eq!(terminal["report"]["verified"], false);
            if cancelled {
                assert!(result.unwrap().cancelled);
                assert_eq!(terminal["status"], "cancelled");
                assert!(!evidence.contains_key("after.json"));
                assert_eq!(fake.calls.len(), 2);
            } else {
                assert!(result.is_err());
                assert_eq!(terminal["status"], "failed");
                assert_eq!(evidence["after.json"]["tools"][0]["version"], "0.14.0");
                assert_eq!(fake.calls.len(), 3);
                assert_eq!(fake.calls[2].args, list_args());
            }
        }
    }

    #[test]
    fn exact_installed_version_is_left_untouched_but_still_read_back() {
        let mut fake = Fake {
            calls: Vec::new(),
            outputs: VecDeque::from([
                output("ruff v0.14.0\n- ruff\n"),
                output("ruff v0.14.0\n- ruff\n"),
            ]),
        };
        let report = run_recorded(
            &mut fake,
            &std::env::temp_dir().join("uv"),
            &Request {
                schema_version: 1,
                tools: vec![PythonTool {
                    name: "ruff".into(),
                    version: Some("0.14.0".into()),
                }],
            },
            &Arc::new(AtomicBool::new(false)),
            &mut |_, _| Ok(()),
            None,
        )
        .unwrap();
        assert!(report.verified);
        assert_eq!(fake.calls.len(), 2);
    }
}
