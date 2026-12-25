//! Explicit Windows counterparts of the native profile commands. No implicit project discovery.
use super::{env_path, field, output, read_json, write_report};
use crate::{
    error::{NoAutomaticRetry, PartialStep},
    execution_context::ExecutionContext,
    utils::require,
};
use color_eyre::eyre::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Duration,
};

mod channels;
mod projects;
mod sqlite;

#[derive(serde::Deserialize, Default)]
#[serde(default, deny_unknown_fields)]
struct Settings {
    projects: Vec<PathBuf>,
    ai: Option<PathBuf>,
    ai_index: Option<String>,
    sqlite: Option<PathBuf>,
    vcvars: Option<PathBuf>,
}
fn client() -> Result<reqwest::blocking::Client> {
    Ok(reqwest::blocking::Client::builder()
        .user_agent("Topgrade Windows maintenance")
        .https_only(true)
        .timeout(Duration::from_secs(40))
        .redirect(reqwest::redirect::Policy::none())
        .build()?)
}
fn limited(reply: reqwest::blocking::Response) -> Result<String> {
    let mut data = String::new();
    reply.error_for_status()?.take(4_194_305).read_to_string(&mut data)?;
    ensure!(data.len() <= 4_194_304, "Response too large");
    Ok(data)
}
pub(crate) fn run(ctx: &ExecutionContext, id: &str) -> Result<()> {
    ensure!(
        matches!(
            id,
            "project_indexes"
                | "rolling_projects"
                | "skills_coverage"
                | "npm_bundled_security"
                | "sqlite_trunk"
                | "neovim_nightly"
                | "ai_preview"
                | "cli_versions"
        ),
        "Unsupported native Windows command {id}"
    );
    if ctx.run_type().dry() {
        println!("Would run Windows maintenance: {id}");
        return Ok(());
    }
    let dir = env_path("LOCALAPPDATA")?.join("Topgrade");
    let path = dir.join("windows-maintenance.toml");
    let settings = if path.try_exists()? {
        toml::from_str(&fs::read_to_string(path)?)?
    } else {
        Settings::default()
    };
    let check = ctx.config().windows_profile_check_only();
    fs::create_dir_all(&dir)?;
    let lock = fs::OpenOptions::new()
        .create(true)
        .truncate(false)
        .write(true)
        .read(true)
        .open(dir.join("maintenance.lock"))?;
    lock.try_lock()
        .wrap_err("Another Windows profile operation is active")?;
    let result = match id {
        "project_indexes" | "rolling_projects" => projects::run(ctx, &settings, id == "rolling_projects", check),
        "skills_coverage" => skills(ctx, check),
        "npm_bundled_security" => npm(ctx),
        "neovim_nightly" => channels::neovim(ctx, &dir, check),
        "ai_preview" => channels::ai(ctx, &settings, check),
        "sqlite_trunk" => sqlite::run(ctx, &settings, check),
        "cli_versions" => versions(ctx),
        _ => unreachable!(),
    };
    let report = match &result {
        Ok(v) => json!({"success":true,"result":v}),
        Err(e) => json!({"success":false,"error":e.to_string()}),
    };
    let mut report = report;
    report["checked"] = json!(chrono::Utc::now().to_rfc3339());
    report["check_only"] = json!(check);
    write_report(
        &super::desktop()?.join(super::LOG).join(format!("{id}-latest.json")),
        &report,
    )
    .wrap_err(NoAutomaticRetry("Windows profile report write failed".into()))?;
    match result {
        Ok(data) => {
            println!("{}", field(&data, "summary")?);
            Ok(())
        }
        Err(error) if error.downcast_ref::<PartialStep>().is_some() => Err(error),
        Err(error) => Err(error.wrap_err(NoAutomaticRetry(format!("Windows profile {id} stopped")))),
    }
}

fn versions(ctx: &ExecutionContext) -> Result<Value> {
    let mut tools = serde_json::Map::new();
    for (tool, args) in [
        ("rustc", &["--version"][..]),
        ("cargo", &["--version"]),
        ("cargo-about", &["--version"]),
        ("cargo-cyclonedx", &["cyclonedx", "--version"]),
        ("pinact", &["--version"]),
        ("protoc", &["--version"]),
        ("z3", &["--version"]),
        ("node", &["--version"]),
        ("npm", &["--version"]),
        ("uv", &["--version"]),
        ("python", &["--version"]),
        ("clang", &["--version"]),
    ] {
        if let Some(exe) = crate::utils::which(tool)? {
            let text = output(ctx.execute(exe).args(args))?;
            let v = text
                .lines()
                .next()
                .ok_or_else(|| color_eyre::eyre::eyre!("No version for {tool}"))?;
            println!("{tool} {v}");
            tools.insert(tool.into(), json!(v));
        }
    }
    ensure!(!tools.is_empty(), "No CLI versions available");
    Ok(json!({"summary":format!("Verified {} command versions",tools.len()),"tools":tools}))
}

fn skills(ctx: &ExecutionContext, check: bool) -> Result<Value> {
    let base = env_path("USERPROFILE")?.join(".agents");
    let path = base.join(".skill-lock.json");
    let mut total = 0;
    let skills = base.join("skills");
    let mut installed = std::collections::BTreeSet::new();
    if skills.try_exists()? {
        for child in fs::read_dir(&skills)? {
            let child = child?;
            if child.path().join("SKILL.md").is_file() {
                installed.insert(child.file_name().to_string_lossy().to_lowercase());
            }
        }
    }
    if path.try_exists()? {
        let lock = read_json(&path)?;
        ensure!(lock["version"] == 3, "Unsupported skills lock schema");
        let entries = lock["skills"]
            .as_object()
            .ok_or_else(|| color_eyre::eyre::eyre!("Invalid skills lock"))?;
        for (name, v) in entries {
            ensure!(
                !name.is_empty()
                    && name.bytes().all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                    && !name.starts_with('.')
                    && !field(v, "source")?.trim().is_empty(),
                "Invalid skill name or source"
            );
            ensure!(
                base.join("skills").join(name).join("SKILL.md").is_file(),
                "Managed skill is missing: {name}"
            );
        }
        installed.retain(|name| !entries.keys().any(|key| key.eq_ignore_ascii_case(name)));
        total = entries.len();
        if !check && total > 0 {
            let cli = require("skills")?;
            output(ctx.execute(&cli).arg("update").arg("--global"))?;
            let after = read_json(&path)?;
            for (name, v) in entries {
                ensure!(
                    after["skills"][name]["source"] == v["source"]
                        && base.join("skills").join(name).join("SKILL.md").is_file(),
                    "Skills source or install changed unexpectedly"
                );
            }
        }
    }
    let list = output(
        ctx.execute(require("gh")?)
            .args(["skill", "list", "--json", "skillName,sourceURL,pinned"]),
    )?;
    let gh: Vec<Value> = serde_json::from_str(&list)?;
    let missing = gh
        .iter()
        .filter(|v| v["sourceURL"].as_str().is_none_or(|s| s.trim().is_empty()))
        .count();
    installed.retain(|name| {
        !gh.iter().any(|v| {
            v["skillName"].as_str().is_some_and(|s| s.eq_ignore_ascii_case(name))
                && v["sourceURL"].as_str().is_some_and(|s| !s.trim().is_empty())
        })
    });
    if missing > 0 || !installed.is_empty() {
        return Err(PartialStep(format!(
            "{missing} GitHub entries without sources, {} local skills without tracking",
            installed.len()
        ))
        .into());
    }
    Ok(json!({"summary":format!("Verified {total} locked and {} GitHub skill entries",gh.len())}))
}

fn npm(ctx: &ExecutionContext) -> Result<Value> {
    let npm = require("npm")?;
    let root = PathBuf::from(output(ctx.execute(&npm).args(["root", "--global"]))?).join("npm");
    let read = |dir: &Path, name: &str| -> Result<String> {
        let pkg = read_json(&dir.join("package.json"))?;
        ensure!(pkg["name"] == name, "Unexpected npm package identity");
        let v = field(&pkg, "version")?;
        semver::Version::parse(v)?;
        Ok(v.to_owned())
    };
    let version = read(&root, "npm")?;
    ensure!(
        output(ctx.execute(npm).arg("--version"))? == version,
        "npm runtime and prefix differ"
    );
    let mut payload = serde_json::Map::new();
    for name in ["undici", "ip-address"] {
        payload.insert(name.into(), json!([read(&root.join("node_modules").join(name), name)?]));
    }
    let reply = client()?
        .post("https://registry.npmjs.org/-/npm/v1/security/advisories/bulk")
        .json(&payload)
        .send()?;
    let response: serde_json::Map<String, Value> = serde_json::from_str(&limited(reply)?)?;
    if !response.is_empty() {
        bail!(
            "npm {version} bundled dependencies returned advisories or unexpected entries. Update npm and repeat the audit"
        )
    }
    Ok(
        json!({"summary":format!("npm {version}: no registry advisories returned for undici or ip-address"),"checked":payload}),
    )
}
