//! Never edit the caller's checkout. Generate reviewable changes from tracked manifests in a scratch directory.
use super::*;
use crate::executor::ExecutorOutput;
use std::collections::{BTreeMap, BTreeSet};
mod tags;

fn eligible(path: &str) -> bool {
    !path.is_empty()
        && !path.contains(['\\', ':', '\n', '\r'])
        && path.split('/').all(|s| {
            let n = s.to_ascii_lowercase();
            !matches!(
                n.as_str(),
                "" | "."
                    | ".."
                    | ".git"
                    | ".ssh"
                    | ".agents"
                    | "vault"
                    | "vaults"
                    | "logs"
                    | "secrets"
                    | "private"
                    | "credentials"
            ) && !n.starts_with(".env")
                && !n.contains("token")
                && !n.contains("password")
                && !n.contains("subscription")
                && !n.ends_with(".log")
                && !n.ends_with(".pem")
                && !n.ends_with(".key")
        })
}
fn scope(path: &str) -> bool {
    eligible(path)
        && (matches!(path.rsplit('/').next(), Some("Cargo.toml" | "Cargo.lock"))
            || path.ends_with(".rs")
            || (path.starts_with(".github/workflows/") && (path.ends_with(".yml") || path.ends_with(".yaml"))))
}
fn git(ctx: &ExecutionContext, root: &Path, args: &[&str]) -> Result<String> {
    output(ctx.execute(require("git")?).current_dir(root).args(args))
}
fn snapshot(ctx: &ExecutionContext, root: &Path) -> Result<(String, Vec<(String, String)>)> {
    let top = git(ctx, root, &["rev-parse", "--show-toplevel"])?;
    ensure!(
        Path::new(&top).canonicalize()? == root.canonicalize()?,
        "Not the checkout root"
    );
    let head = git(ctx, root, &["rev-parse", "HEAD"])?;
    let files = git(ctx, root, &["ls-tree", "-rz", &head])?;
    let mut rows = Vec::new();
    for line in files.split_terminator('\0') {
        let (meta, name) = line
            .split_once('\t')
            .ok_or_else(|| color_eyre::eyre::eyre!("Unexpected Git tree entry"))?;
        if meta.starts_with("100") && eligible(name) {
            rows.push((
                name.to_owned(),
                meta.split_whitespace().last().unwrap_or_default().to_owned(),
            ));
        }
    }
    Ok((head, rows))
}
fn propose(
    ctx: &ExecutionContext,
    root: &Path,
    head: &str,
    files: &[(String, String)],
    out: &Path,
    check: bool,
) -> Result<usize> {
    ensure!(
        git(ctx, root, &["status", "--porcelain", "--untracked-files=normal"])?.is_empty(),
        "Uncommitted changes, review skipped"
    );
    let scratch = tempfile::tempdir()?;
    let dir = scratch.path();
    let old = dir.join("a");
    let new = dir.join("b");
    let mut targets = Vec::new();
    let mut workflows = false;
    for (path, _) in files.iter().filter(|(p, _)| scope(p)) {
        let target = new.join(path);
        fs::create_dir_all(target.parent().unwrap())?;
        if path.ends_with(".rs") {
            fs::File::create(target)?;
            continue;
        }
        let src = root.join(path);
        ensure!(
            src.canonicalize()?.starts_with(root.canonicalize()?) && src.symlink_metadata()?.is_file(),
            "Non-local manifest"
        );
        fs::copy(&src, &target)?;
        if path == "Cargo.lock" || path.starts_with(".github/") {
            workflows |= path.starts_with(".github/");
            let backup = old.join(path);
            fs::create_dir_all(backup.parent().unwrap())?;
            fs::copy(&target, &backup)?;
            targets.push(path);
        }
    }
    ensure!(!targets.is_empty(), "No supported dependency files");
    if new.join("Cargo.lock").is_file() {
        let mut cargo = ctx.execute(require("cargo")?);
        cargo
            .current_dir(&new)
            .env("CARGO_NET_RETRY", "2")
            .env("CARGO_HTTP_TIMEOUT", "35")
            .arg("update");
        if check {
            cargo.arg("--dry-run");
        }
        output(&mut cargo)?;
    }
    if workflows {
        let pin = require("pinact")?;
        if !check {
            let mut tags = BTreeMap::new();
            for file in targets.iter().filter(|p| p.starts_with(".github/")) {
                let path = new.join(file);
                let current = fs::read_to_string(&path)?;
                let updated = tags::refresh(&current, &mut tags, |repo| {
                    let git = require("git")?;
                    output(
                        ctx.execute(git)
                            .current_dir(dir)
                            .env("GIT_TERMINAL_PROMPT", "0")
                            .args([
                                "-c",
                                "http.lowSpeedLimit=256",
                                "-c",
                                "http.lowSpeedTime=25",
                                "ls-remote",
                                "--tags",
                            ])
                            .arg(format!("https://github.com/{repo}.git")),
                    )
                })?;
                if updated != current {
                    fs::write(&path, updated)?;
                }
            }
        }
        output(
            ctx.execute(pin)
                .current_dir(&new)
                .args(["run", "--fix=false", "--no-api"]),
        )?;
    }
    ensure!(
        git(ctx, root, &["rev-parse", "HEAD"])? == head && git(ctx, root, &["status", "--porcelain"])?.is_empty(),
        "Checkout changed while reviewing"
    );
    let mut patch = Vec::new();
    let mut count = 0;
    for path in targets {
        if fs::read(new.join(path))? == fs::read(old.join(path))? {
            continue;
        }
        let ExecutorOutput::Wet(diff) = ctx
            .execute(require("git")?)
            .current_dir(dir)
            .args([
                "diff",
                "--no-index",
                "--no-ext-diff",
                "--no-textconv",
                "--no-prefix",
                "--",
            ])
            .arg(format!("a/{path}"))
            .arg(format!("b/{path}"))
            .output()?
        else {
            unreachable!()
        };
        ensure!(
            diff.status.code() == Some(1) && !diff.stdout.is_empty(),
            "Cannot create review patch"
        );
        patch.extend(diff.stdout);
        count += 1;
    }
    if check {
        return Ok(count);
    }
    fs::create_dir_all(out)?;
    let path = out.join("review.patch");
    if count > 0 {
        if path.try_exists()? {
            ensure!(
                fs::read(&path)? == patch,
                "An earlier review is pending at {}",
                path.display()
            );
        } else {
            use std::io::Write;
            let mut tmp = tempfile::NamedTempFile::new_in(out)?;
            tmp.write_all(&patch)?;
            tmp.as_file().sync_all()?;
            git(
                ctx,
                root,
                &["apply", "--check", tmp.path().to_str().unwrap_or_default()],
            )?;
            tmp.persist_noclobber(&path).map_err(|e| e.error)?;
        }
        println!("Review {} before applying", path.display());
    } else if path.exists() {
        bail!("Earlier review still pending at {}", path.display())
    }
    write_report(
        &out.join("review.json"),
        &json!({"head":head,"files_changed":count,"checked":chrono::Utc::now().to_rfc3339()}),
    )?;
    Ok(count)
}
pub(super) fn run(ctx: &ExecutionContext, settings: &Settings, rolling: bool, check: bool) -> Result<Value> {
    ensure!(
        !settings.projects.is_empty(),
        "Specify the trusted project roots in windows-maintenance.toml"
    );
    let state = env_path("LOCALAPPDATA")?.join("Topgrade");
    let mut names = BTreeSet::new();
    let mut issues = Vec::new();
    let mut results = Vec::new();
    for path in &settings.projects {
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        ensure!(
            path.is_absolute() && eligible(name) && names.insert(name.to_ascii_lowercase()),
            "Specify unique absolute checkout directories"
        );
        let task = || -> Result<Value> {
            let (head, files) = snapshot(ctx, path)?;
            if rolling {
                let pending = propose(
                    ctx,
                    path,
                    &head,
                    &files,
                    &state.join("reviews").join(name).join(&head),
                    check,
                )?;
                println!("{name}: {pending} files pending review");
                if pending > 0 {
                    return Err(PartialStep(format!("{pending} files awaiting review")).into());
                }
            } else {
                let index = state.join("project-indexes").join(name).join("latest.json");
                if !check {
                    write_report(
                        &index,
                        &json!({"head":head,"generated_at":chrono::Utc::now().to_rfc3339(),"files":files}),
                    )?;
                }
                ensure!(read_json(&index)?["head"] == head, "Stale project index");
                println!("{name}: {head}, {} tracked files", files.len());
            }
            Ok(json!({"name":name,"head":head,"count":files.len()}))
        };
        match task() {
            Ok(v) => results.push(v),
            Err(e) => {
                eprintln!("{name}: {e:#}");
                issues.push(format!("{name}: {e}"))
            }
        }
    }
    if !issues.is_empty() {
        return Err(PartialStep(issues.join(", ")).into());
    }
    Ok(json!({"summary":format!("Verified {} projects",results.len()),"projects":results}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn scope_rejects_private_and_non_project_inputs() {
        for path in [
            "../Cargo.toml",
            "C:/Cargo.lock",
            "private/lib.rs",
            ".env",
            "logs/file.log",
            "vault/t.rs",
            "configs/subscriptions.yaml",
            "x\\Cargo.toml",
        ] {
            assert!(!eligible(path))
        }
        assert!(scope("crates/processor/Cargo.toml"));
        assert!(scope(".github/workflows/build.yml"));
        assert!(!scope(".cargo/config.toml"));
    }
}
