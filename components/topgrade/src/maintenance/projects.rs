//! Never edit the caller's checkout. Generate reviewable changes from tracked manifests in a scratch directory.
use super::dependencies::{self, Action, GIT_HEAD, GIT_INSPECT, GIT_STATUS, Specialized};
use super::{
    profile::output,
    state::{self, read_json, write_report},
};
use crate::executor::{Executor, ExecutorOutput};
use crate::project_cache::{CacheBoundary, MAX_DEPENDENCY_BYTES, git_records, new_git_path};
use crate::revision::Revision;
use crate::steps::git::project_command;
use crate::{
    error::PartialStep,
    execution_context::ExecutionContext,
    input::{exists, is_link, read_regular},
};
use color_eyre::eyre::{ContextCompat, Result, bail, ensure};
use serde_json::{Value, json};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::{
    fs,
    path::{Path, PathBuf},
};
mod gradle;
mod images;
pub(super) use gradle::GradleReview;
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
fn tool(name: &str) -> Result<PathBuf> {
    dependencies::find_tool(name)?.with_context(|| format!("Missing dependency tool: {name}"))
}

fn git(ctx: &ExecutionContext, root: &Path, args: &[&str]) -> Result<String> {
    crate::ctrlc::check()?;
    output(
        project_command(ctx, &tool("git")?)
            .args(GIT_INSPECT)
            .current_dir(root)
            .args(args),
    )
}
fn snapshot(ctx: &ExecutionContext, root: &Path) -> Result<(String, Vec<(String, String)>)> {
    let canonical = root.canonicalize()?;
    let cache = CacheBoundary::configured(&canonical)?;
    ensure!(
        !is_link(&root.symlink_metadata()?) && !cache.excludes(&canonical)?,
        "Unsafe project root or cache"
    );
    let top = git(ctx, root, &["rev-parse", "--show-toplevel"])?;
    ensure!(
        Path::new(&top).canonicalize()? == root.canonicalize()?,
        "Not the checkout root"
    );
    let head = git(ctx, root, GIT_HEAD)?;
    Revision::full(&head)?;
    let files = git(ctx, root, &["ls-tree", "-rz", &head])?;
    let mut seen = std::collections::BTreeSet::new();
    let mut rows = Vec::new();
    let mut parents = BTreeMap::new();
    for line in git_records(&files)? {
        let (meta, name) = line
            .split_once('\t')
            .ok_or_else(|| color_eyre::eyre::eyre!("Unexpected Git tree entry"))?;
        let mut columns = meta.split_ascii_whitespace();
        let mode = columns.next().context("Missing tree mode")?;
        let kind = columns.next().context("Missing object type")?;
        let oid = columns.next().context("Missing object identity")?;
        Revision::full(oid)?;
        ensure!(
            columns.next().is_none() && new_git_path(name, &mut seen),
            "Invalid Git tree entry"
        );
        if matches!(mode, "100644" | "100755")
            && kind == "blob"
            && eligible(name)
            && cache.includes_tracked(&canonical, Path::new(name), &mut parents)?
        {
            rows.push((name.to_owned(), oid.to_owned()));
        }
    }
    Ok((head, rows))
}
fn verify_checkout(ctx: &ExecutionContext, root: &Path, head: &str) -> Result<()> {
    ensure!(
        git(ctx, root, GIT_HEAD)? == head && git(ctx, root, GIT_STATUS)?.is_empty(),
        "Project checkout changed or has uncommitted changes"
    );
    Ok(())
}

fn plan(ctx: &ExecutionContext, root: &Path, head: &str, files: &[(String, String)]) -> Result<Vec<Value>> {
    verify_checkout(ctx, root, head)?;
    let repo = root.canonicalize()?;
    let mut inputs = BTreeSet::new();
    for (path, _) in files.iter().filter(|(p, _)| dependencies::watched(Path::new(p))) {
        crate::ctrlc::check()?;
        let path = repo.join(path);
        let meta = path.symlink_metadata()?;
        ensure!(
            meta.is_file() && !is_link(&meta) && path.canonicalize()? == path,
            "Non-local dependency file"
        );
        inputs.insert(path);
    }
    let paths: Vec<_> = inputs.iter().cloned().collect();
    let surfaces = dependencies::detect(
        &repo,
        &paths,
        false,
        |tool| Ok(dependencies::find_tool(tool)?.is_some()),
        |path| inputs.contains(path),
        |path, limit| {
            ensure!(
                inputs.contains(path) && path.canonicalize()? == path,
                "Untracked dependency input"
            );
            Ok(read_regular(path, limit)?)
        },
    )?;
    let mut result = Vec::new();
    for surface in surfaces {
        let relative = surface.root.strip_prefix(&repo)?;
        let location = if relative.as_os_str().is_empty() {
            Path::new(".")
        } else {
            relative
        };
        let action = match surface.action {
            Action::Commands(steps) => json!({"commands":steps.len()}),
            Action::Specialized(kind, edge) => {
                let mut action = json!({"handler":kind.to_string(),"edge":edge});
                match kind {
                    Specialized::Zig => {
                        let manifest = surface.root.join("build.zig.zon");
                        ensure!(inputs.contains(&manifest), "Untracked Zig manifest");
                        let bytes = read_regular(&manifest, 1024 * 1024)?;
                        let (updates, unsupported) = super::zig::zig_dependencies(std::str::from_utf8(&bytes)?)?;
                        action["github_candidates"] = json!(updates.len());
                        action["unsupported_urls"] = json!(unsupported);
                    }
                    Specialized::Docker => {
                        let mut images = BTreeSet::new();
                        let mut other = 0;
                        for path in paths
                            .iter()
                            .filter(|path| path.starts_with(&surface.root) && dependencies::dockerfile(path))
                        {
                            crate::ctrlc::check()?;
                            let bytes = read_regular(path, 1024 * 1024)?;
                            other += images::inventory(std::str::from_utf8(&bytes)?, &mut images)?;
                        }
                        action["official_tags"] = json!(images.len());
                        action["unresolved_or_external"] = json!(other);
                    }
                    Specialized::Gradle => {
                        let wrapper = surface.root.join(super::gradle::WRAPPER);
                        let status = if inputs.contains(&wrapper) {
                            let bytes = read_regular(&wrapper, 128 * 1024)?;
                            match super::gradle::wrapper_distribution(std::str::from_utf8(&bytes)?) {
                                Ok(true) => "pinned",
                                Ok(false) => "unpinned",
                                Err(_) => "unverified",
                            }
                        } else {
                            "not_tracked"
                        };
                        action["wrapper"] = json!(status);
                        action["source_files"] = json!(
                            paths
                                .iter()
                                .filter(|p| p.starts_with(&surface.root) && dependencies::gradle_source(p))
                                .count()
                        );
                    }
                }
                action
            }
        };
        result.push(json!({"name":surface.name,"root":location,"level":surface.level,"action":action}));
    }
    verify_checkout(ctx, root, head)?;
    Ok(result)
}

// Retry only the one failed command. A partial lockfile, a new file or a
// changed checkout invalidates the authorization to replay the command.
fn staged_files(dir: &Path) -> Result<BTreeMap<PathBuf, [u8; 32]>> {
    let mut files = BTreeMap::new();
    for entry in walkdir::WalkDir::new(dir) {
        crate::ctrlc::check()?;
        let entry = entry?;
        let info = entry.path().symlink_metadata()?;
        ensure!(
            !is_link(&info) && (info.is_file() || info.is_dir()),
            "Unexpected object in staged dependencies"
        );
        if info.is_file() {
            files.insert(
                entry.path().to_path_buf(),
                Sha256::digest(read_regular(entry.path(), MAX_DEPENDENCY_BYTES)?).into(),
            );
        }
    }
    Ok(files)
}

fn review_cargo(ctx: &ExecutionContext, dir: &Path, check: bool, unchanged: impl Fn() -> Result<()>) -> Result<()> {
    let executable = tool("cargo")?;
    let baseline = staged_files(dir)?;
    let mut available = true;
    loop {
        crate::ctrlc::check()?;
        let mut cargo = project_command(ctx, &executable);
        cargo
            .current_dir(dir)
            .env("CARGO_NET_RETRY", "2")
            .env("CARGO_HTTP_TIMEOUT", "35")
            .arg("update");
        if check {
            cargo.arg("--dry-run");
        }
        let ExecutorOutput::Wet(result) = cargo.limited_output(std::time::Duration::MAX, MAX_DEPENDENCY_BYTES, None)?
        else {
            unreachable!()
        };
        crate::ctrlc::check()?;
        if result.status.success() {
            let mut actual = staged_files(dir)?;
            if !check {
                let lock = dir.join("Cargo.lock");
                ensure!(actual.contains_key(&lock), "Cargo removed the staged lockfile");
                let before = baseline.get(&lock).context("Missing staged Cargo.lock")?;
                actual.insert(lock, *before);
            }
            ensure!(actual == baseline, "Cargo changed unrelated staged inputs");
            return Ok(());
        }
        let (issue, reason) = dependencies::cargo_failure(
            &String::from_utf8_lossy(&result.stdout),
            &String::from_utf8_lossy(&result.stderr),
        );
        if !crate::runner::retry_unchanged(&mut available, issue == dependencies::CargoFailure::Transient, || {
            unchanged()?;
            Ok(staged_files(dir)? == baseline)
        })? {
            bail!("Cargo: {reason} ({})", result.status);
        }
        eprintln!("Cargo: {reason}, retrying unchanged command once");
    }
}

fn propose(
    ctx: &ExecutionContext,
    root: &Path,
    head: &str,
    files: &[(String, String)],
    out: &Path,
    check: bool,
    settings: &super::profile::Settings,
) -> Result<usize> {
    let name = root
        .file_name()
        .and_then(|name| name.to_str())
        .context("Missing project name")?;
    let gradle = settings.gradle_reviews.get(name);
    let review_official_images = settings.review_official_images;
    ensure!(
        !settings.review_newer_image_tags || review_official_images,
        "review_newer_image_tags requires review_official_images"
    );
    verify_checkout(ctx, root, head)?;
    let canonical = root.canonicalize()?;
    let cache = CacheBoundary::configured(&canonical)?;
    ensure!(!cache.excludes(&canonical)?, "Dependency review root is a cache");
    let mut parents = BTreeMap::new();
    let mut originals = BTreeMap::new();
    let scratch = studio_core::output::Workspace::new("topgrade-review-")?;
    let dir = scratch.path();
    let old = dir.join("a");
    let new = dir.join("b");
    let mut targets = Vec::new();
    let mut workflows = false;
    let mut dockerfiles = BTreeMap::new();
    let mut gradle_files = BTreeMap::new();
    let selected_gradle = |path: &str| gradle.is_some_and(|review| review.selects(path));
    let selected_image = |p: &str| review_official_images && eligible(p) && dependencies::dockerfile(Path::new(p));
    for (path, _) in files
        .iter()
        .filter(|(p, _)| scope(p) || selected_image(p) || selected_gradle(p))
    {
        if !cache.includes_tracked(&canonical, Path::new(path), &mut parents)? {
            continue;
        }
        crate::ctrlc::check()?;
        let target = new.join(path);
        fs::create_dir_all(target.parent().unwrap())?;
        if path.ends_with(".rs") && !selected_image(path) {
            fs::File::create(target)?;
            continue;
        }
        let src = root.join(path);
        ensure!(
            src.canonicalize()?.starts_with(root.canonicalize()?) && src.symlink_metadata()?.is_file(),
            "Non-local manifest"
        );
        let content = read_regular(&src, MAX_DEPENDENCY_BYTES)?;
        fs::write(&target, &content)?;
        originals.insert(src, Sha256::digest(&content));
        if selected_gradle(path) {
            ensure!(!selected_image(path), "Ambiguous project input");
            gradle_files.insert(target.clone(), String::from_utf8(content)?);
        } else if selected_image(path) {
            ensure!(content.len() <= 1024 * 1024, "Dockerfile is too large to review");
            dockerfiles.insert(target.clone(), String::from_utf8(content)?);
        }
        let workflow = dependencies::actions(Path::new(path)) && !selected_image(path);
        if path == "Cargo.lock" || workflow || selected_image(path) || selected_gradle(path) {
            workflows |= workflow;
            let backup = old.join(path);
            fs::create_dir_all(backup.parent().unwrap())?;
            fs::copy(&target, &backup)?;
            targets.push(path);
        }
    }
    ensure!(!targets.is_empty(), "No supported dependency files");
    if let Some(review) = gradle {
        review.propose(head, &new, gradle_files, |path, limit| {
            ensure!(
                path.is_absolute() && !path.canonicalize()?.starts_with(&canonical),
                "Gradle evidence must be external to the checkout"
            );
            let data = read_regular(path, limit)?;
            originals.insert(path.to_owned(), Sha256::digest(&data));
            Ok(data)
        })?;
    }
    let unchanged = || -> Result<()> {
        scratch.verify()?;
        verify_checkout(ctx, root, head)?;
        for (file, digest) in &originals {
            crate::ctrlc::check()?;
            ensure!(
                Sha256::digest(read_regular(file, MAX_DEPENDENCY_BYTES)?) == *digest,
                "Dependency input changed while preparing the review"
            );
        }
        Ok(())
    };
    if !dockerfiles.is_empty() {
        unchanged()?;
        images::review(ctx, dockerfiles, settings.review_newer_image_tags)?;
        unchanged()?;
    }
    if new.join("Cargo.lock").is_file() {
        review_cargo(ctx, &new, check, unchanged)?;
    }
    if workflows {
        crate::ctrlc::check()?;
        let pin = tool("pinact")?;
        if !check {
            let mut tags = BTreeMap::new();
            for file in targets
                .iter()
                .filter(|p| dependencies::actions(Path::new(p)) && !selected_image(p))
            {
                let path = new.join(file);
                let current = String::from_utf8(read_regular(&path, MAX_DEPENDENCY_BYTES)?)?;
                let updated = tags::refresh(&current, &mut tags, |repo| {
                    crate::ctrlc::check()?;
                    let git = tool("git")?;
                    let refs = studio_core::output::Workspace::new("topgrade-refs-")?;
                    let mut cmd = ctx.execute(&git);
                    let (Executor::Wet(raw) | Executor::Damp(raw)) = &mut cmd else {
                        return Err(crate::error::DryRun().into());
                    };
                    studio_core::git::anonymous(raw, refs.path());
                    let response = output(
                        cmd.args([
                            "-c",
                            "http.lowSpeedLimit=256",
                            "-c",
                            "http.lowSpeedTime=25",
                            "-c",
                            "http.followRedirects=false",
                            "-c",
                            "http.sslVerify=true",
                            "-c",
                            "credential.helper=",
                            "ls-remote",
                            "--tags",
                        ])
                        .arg(format!("https://github.com/{repo}.git")),
                    )?;
                    refs.verify()?;
                    Ok(response)
                })?;
                if updated != current {
                    fs::write(&path, updated)?;
                }
            }
        }
        let reviewed = staged_files(&new)?;
        output(
            project_command(ctx, &pin)
                .current_dir(&new)
                .args(["run", "--fix=false", "--no-api"]),
        )?;
        scratch.verify()?;
        ensure!(staged_files(&new)? == reviewed, "pinact changed reviewed files");
    }
    verify_checkout(ctx, root, head)?;
    let mut patch = Vec::new();
    let mut count = 0;
    for path in targets {
        crate::ctrlc::check()?;
        if read_regular(&new.join(path), MAX_DEPENDENCY_BYTES)? == read_regular(&old.join(path), MAX_DEPENDENCY_BYTES)?
        {
            continue;
        }
        let ExecutorOutput::Wet(diff) = project_command(ctx, &tool("git")?)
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
            .limited_output(std::time::Duration::from_secs(60), MAX_DEPENDENCY_BYTES, None)?
        else {
            unreachable!()
        };
        ensure!(
            diff.status.code() == Some(1) && !diff.stdout.is_empty(),
            "Cannot create review patch"
        );
        ensure!(
            patch.len().saturating_add(diff.stdout.len()) as u64 <= MAX_DEPENDENCY_BYTES,
            "Dependency patch exceeds size limit"
        );
        patch.extend(diff.stdout);
        count += 1;
    }
    unchanged()?;
    if check {
        return Ok(count);
    }
    let path = out.join("review.patch");
    if count > 0 {
        if exists(&path)? {
            ensure!(
                read_regular(&path, patch.len() as u64)? == patch,
                "An earlier review is pending at {}",
                path.display()
            );
        } else {
            // Git for Windows may reinterpret a canonical extended path
            // as //?/C:/... . Verify the same bytes through the open handle.
            use std::io::{Seek, Write};
            let mut tmp = tempfile::tempfile_in(dir)?;
            tmp.write_all(&patch)?;
            tmp.rewind()?;
            crate::ctrlc::check()?;
            super::profile::output_with_input(
                project_command(ctx, &tool("git")?)
                    .current_dir(root)
                    .args(GIT_INSPECT)
                    .args(["apply", "--check", "-"]),
                Some(tmp),
            )?;
            unchanged()?;
            crate::ctrlc::check()?;
            state::publish(&path, &patch, false)?;
        }
        println!("Review {} before applying", path.display());
    } else if exists(&path)? {
        bail!("Earlier review still pending at {}", path.display())
    }
    write_report(
        &out.join("review.json"),
        &json!({"head":head,"files_changed":count,"checked":chrono::Utc::now().to_rfc3339()}),
    )?;
    Ok(count)
}
fn verify_index(index: &Value, head: &str, files: &[(String, String)], active: &str) -> Result<()> {
    let expected = Revision::full(head)?;
    ensure!(
        expected.matches(Revision::full(active)?)
            && index["head"] == head
            && index["generated_at"]
                .as_str()
                .and_then(|s| chrono::DateTime::parse_from_rfc3339(s).ok())
                .is_some_and(|ts| ts.offset().local_minus_utc() == 0)
            && index["files"] == serde_json::to_value(files)?,
        "Stale or incomplete project index"
    );
    Ok(())
}

pub(super) fn run(
    ctx: &ExecutionContext,
    settings: &super::profile::Settings,
    state: &Path,
    operation: &str,
    check: bool,
) -> Result<Value> {
    let projects = &settings.projects;
    ensure!(
        !projects.is_empty(),
        "Specify trusted project roots in the maintenance settings"
    );
    let mut names = BTreeSet::new();
    let mut issues = Vec::new();
    let mut results = Vec::new();
    for path in projects {
        crate::ctrlc::check()?;
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or_default();
        ensure!(
            path.is_absolute() && eligible(name) && names.insert(name.to_ascii_lowercase()),
            "Specify unique absolute checkout directories"
        );
    }
    ensure!(
        settings.gradle_reviews.keys().all(|key| projects
            .iter()
            .any(|path| path.file_name().and_then(|name| name.to_str()) == Some(key))),
        "Gradle review has no matching project"
    );
    for path in projects {
        crate::ctrlc::check()?;
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Missing project name")?;
        let task = || -> Result<Value> {
            let (head, files) = snapshot(ctx, path)?;
            if operation == "project_plan" {
                let surfaces = plan(ctx, path, &head, &files)?;
                println!("{name}: {} dependency groups, preview only", surfaces.len());
                return Ok(json!({"name":name,"head":head,"surfaces":surfaces}));
            }
            if matches!(operation, "project_review" | "rolling_projects") {
                let pending = propose(
                    ctx,
                    path,
                    &head,
                    &files,
                    &state::directory(state, &Path::new("reviews").join(name).join(&head), !check)?,
                    check,
                    settings,
                )?;
                println!("{name}: {pending} files pending review");
                if pending > 0 {
                    return Err(PartialStep(format!("{pending} files awaiting review")).into());
                }
            } else {
                let index =
                    state::directory(state, &Path::new("project-indexes").join(name), !check)?.join("latest.json");
                if !check {
                    ensure!(git(ctx, path, GIT_HEAD)? == head, "Checkout changed during indexing");
                    write_report(
                        &index,
                        &json!({"head":head,"generated_at":chrono::Utc::now().to_rfc3339(),"files":files}),
                    )?;
                }
                verify_index(&read_json(&index)?, &head, &files, &git(ctx, path, GIT_HEAD)?)?;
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
    fn index_requires_matching_target_and_complete_inventory() -> Result<()> {
        let head = "a".repeat(40);
        let rows = vec![("Cargo.toml".to_owned(), "b".repeat(40))];
        let index = json!({"head":head, "files":rows,"generated_at":"2026-01-02T00:00:00Z"});
        verify_index(&index, &head, &rows, &head)?;
        assert!(verify_index(&index, &head, &rows, &"c".repeat(40)).is_err());
        assert!(verify_index(&index, &head, &[], &head).is_err());
        assert!(verify_index(&json!({"head":head}), &head, &rows, &head).is_err());
        Ok(())
    }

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
