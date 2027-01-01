//! Local project dependency maintenance. Package managers receive explicit arguments.
mod files;
mod plan;
mod process;
mod receipt;
mod specialized;

use std::{
    collections::BTreeSet,
    fs::{File, OpenOptions},
    io::{Seek, SeekFrom, Write},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
    thread,
    time::Instant,
};

use chrono::Local;
use color_eyre::eyre::{Context, ContextCompat, Result, ensure};
use nix::libc::{O_NOFOLLOW, O_NONBLOCK};
use serde::{Deserialize, Serialize};

use self::plan::{Action, Surface};
use crate::error::PartialStep;

static CARGO_LOCK: Mutex<()> = Mutex::new(());

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Config {
    roots: Vec<PathBuf>,
    max_depth: usize,
    policy: Option<String>,
    execution: Execution,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            roots: vec!["~/Downloads/GitHub".into()],
            max_depth: 4,
            policy: None,
            execution: Execution::default(),
        }
    }
}

#[derive(Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Execution {
    jobs: usize,
}

impl Default for Execution {
    fn default() -> Self {
        Self { jobs: 3 }
    }
}

impl Config {
    fn read(home: &Path) -> Result<Self> {
        let path = home.join(".config/project-deps.json");
        let config: Self = if super::exists(&path)? {
            crate::strict_json::decode(&files::read(&path, 32 * 1024)?.bytes)
                .wrap_err("Invalid project-deps.json configuration")?
        } else {
            Self::default()
        };
        ensure!(
            config.roots.len() <= 64
                && config.max_depth <= 32
                && (1..=32).contains(&config.execution.jobs)
                && matches!(config.policy.as_deref(), None | Some("edge" | "compatible")),
            "Invalid rolling dependency policy or scan limits"
        );
        Ok(config)
    }

    fn repos(&self, home: &Path) -> Result<Vec<PathBuf>> {
        let mut repos = BTreeSet::new();
        for configured in &self.roots {
            let root = if let Ok(rest) = configured.strip_prefix("~") {
                home.join(rest)
            } else {
                ensure!(
                    configured.is_absolute(),
                    "Dependency roots must be absolute paths or relative to ~/."
                );
                configured.clone()
            };
            if !super::exists(&root)? {
                continue;
            }
            repos.extend(files::discover(&root.canonicalize()?, self.max_depth)?);
        }
        Ok(repos.into_iter().collect())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "SCREAMING_SNAKE_CASE")]
enum Status {
    Current,
    Rolled,
    Failed,
    Partial,
    Breaking,
    Discovered,
    UpstreamMissing,
    Retryable,
    PendingReview,
    PolicySkipped,
    Skipped,
}

impl Status {
    fn failed(self) -> bool {
        matches!(self, Self::Failed | Self::Partial | Self::Breaking | Self::Retryable)
    }

    fn deferred(self) -> bool {
        matches!(
            self,
            Self::PendingReview | Self::Discovered | Self::Skipped | Self::UpstreamMissing
        )
    }

    fn label(self) -> &'static str {
        match self {
            Self::Current => "CURRENT",
            Self::Rolled => "ROLLED",
            Self::Failed => "FAILED",
            Self::Partial => "PARTIAL",
            Self::Breaking => "BREAKING",
            Self::Discovered => "DISCOVERY NEEDS REVIEW",
            Self::UpstreamMissing => "UPSTREAM_MISSING",
            Self::Retryable => "RETRYABLE",
            Self::PendingReview => "PENDING REVIEW",
            Self::PolicySkipped => "SKIPPED BY POLICY",
            Self::Skipped => "SKIPPED",
        }
    }
}

#[derive(Serialize)]
struct Record<'a> {
    time: String,
    run: &'a str,
    repo: &'a Path,
    surface: &'static str,
    level: &'static str,
    status: Status,
    changed: Vec<PathBuf>,
    failures: Vec<String>,
    duration_s: f64,
}

impl Record<'_> {
    fn persist(&self, history: &Mutex<File>) -> Result<()> {
        let mut history = history
            .lock()
            .map_err(|_| color_eyre::eyre::eyre!("Rolling history lock was poisoned"))?;
        let entry = studio_core::json::line(self)?;
        studio_core::json::append_line(&mut history, &entry, u64::MAX)?;
        Ok(())
    }
}

fn swift_dependencies_empty(manifest: &str) -> bool {
    #[derive(Deserialize)]
    struct Manifest {
        dependencies: Vec<serde_json::Value>,
    }
    crate::strict_json::decode::<Manifest>(manifest.as_bytes()).is_ok_and(|parsed| parsed.dependencies.is_empty())
}

fn cargo_failure(output: &process::Output) -> (Status, &'static str) {
    use crate::maintenance::dependencies::{self, CargoFailure};
    let (class, reason) = dependencies::cargo_failure(&output.stdout, &output.stderr);
    let status = match class {
        CargoFailure::Conflict => Status::Breaking,
        CargoFailure::Fatal => Status::Failed,
        CargoFailure::Transient => Status::Retryable,
    };
    (status, reason)
}

fn cargo_git_names(lock: &str) -> Result<BTreeSet<String>> {
    let lock: toml::Value = toml::from_str(lock).wrap_err("Invalid Cargo lockfile")?;
    let packages = lock
        .get("package")
        .and_then(toml::Value::as_array)
        .context("Missing Cargo packages")?;
    let mut names = BTreeSet::new();
    for package in packages {
        if package
            .get("source")
            .and_then(toml::Value::as_str)
            .is_some_and(|s| s.starts_with("git+"))
        {
            let name = package
                .get("name")
                .and_then(toml::Value::as_str)
                .context("Missing Cargo package name")?;
            ensure!(
                !name.is_empty()
                    && !name.starts_with('-')
                    && name
                        .bytes()
                        .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_'),
                "Invalid Cargo package name"
            );
            names.insert(name.to_owned());
        }
    }
    Ok(names)
}

fn run_cargo(
    executable: &Path,
    root: &Path,
    args: &[String],
    log: &mut File,
    unchanged: impl Fn() -> Result<bool>,
) -> Result<Option<(Status, String)>> {
    let _guard = CARGO_LOCK
        .lock()
        .map_err(|_| color_eyre::eyre::eyre!("Cargo update lock was poisoned"))?;
    let lock = root.join("Cargo.lock");
    let edge = args.windows(2).any(|pair| pair == ["--recursive", "true"]);
    if edge && lock.try_exists()? {
        let content = files::read(&lock, crate::project_cache::MAX_DEPENDENCY_BYTES)?;
        let names = cargo_git_names(std::str::from_utf8(&content.bytes)?)?;
        let mut upgrade = args.to_vec();
        // cargo-edit's recursive update can confuse Git and registry packages with the same name.
        let recursive = upgrade
            .iter()
            .position(|arg| arg == "--recursive")
            .context("Missing recursive flag")?;
        upgrade[recursive + 1] = "false".into();
        for name in names.iter().filter(|name| name.as_str() != "bincode") {
            upgrade.extend(["--exclude".into(), name.clone()]);
        }
        if let Some(failure) = run_cargo_command(executable, root, &upgrade, log, &unchanged)? {
            return Ok(Some(failure));
        }
        writeln!(log, "Updating Cargo.lock with Cargo's full resolver")?;
        return run_cargo_command(executable, root, &["update".into()], log, &unchanged);
    }
    run_cargo_command(executable, root, args, log, &unchanged)
}

fn run_cargo_command(
    executable: &Path,
    root: &Path,
    args: &[String],
    log: &mut File,
    unchanged: impl Fn() -> Result<bool>,
) -> Result<Option<(Status, String)>> {
    let mut can_retry = true;
    loop {
        crate::ctrlc::check()?;
        let mut child = process::command(executable, root);
        child.args(args);
        let output = process::capture(child, process::UPDATE_TIMEOUT)?;
        writeln!(log, "[exit {}]", output.status)?;
        if output.status.success() {
            return Ok(None);
        }
        let (status, reason) = cargo_failure(&output);
        eprintln!("Cargo: {reason} ({})", output.status);
        if crate::runner::retry_unchanged(&mut can_retry, status == Status::Retryable, &unchanged)? {
            writeln!(log, "{reason}, retrying unchanged Cargo command once")?;
            log.sync_data()?;
            continue;
        }
        return Ok(Some((status, format!("{reason} → {}", output.status))));
    }
}

fn execute(surface: &Surface, log: &mut File, unchanged: impl Fn() -> Result<bool>) -> Result<(Status, Vec<String>)> {
    match &surface.action {
        Action::Commands(commands) => {
            for args in commands {
                let pretty = crate::command::display_arguments(args);
                writeln!(log, "$ {pretty}")?;
                let Some(executable) = process::find_tool(&args[0])? else {
                    return Ok((Status::Skipped, vec![format!("missing command: {}", args[0])]));
                };
                if surface.name == "SwiftPM" && !super::exists(&surface.root.join("Package.resolved"))? {
                    let mut inspect = process::command(&executable, &surface.root);
                    inspect.args(["package", "dump-package"]);
                    let manifest = process::capture(inspect, process::QUERY_TIMEOUT)?;
                    if manifest.status.success() && swift_dependencies_empty(&manifest.stdout) {
                        writeln!(log, "SwiftPM manifest declares no package dependencies")?;
                        continue;
                    }
                }
                if args[0] == "cargo" {
                    if let Some((status, reason)) = run_cargo(&executable, &surface.root, &args[1..], log, &unchanged)?
                    {
                        return Ok((status, vec![format!("{pretty}: {reason}")]));
                    }
                    continue;
                }
                let mut child = process::command(&executable, &surface.root);
                child.args(&args[1..]);
                if args[0] == "pinact" {
                    process::pinact_auth(&mut child, &surface.root)?;
                }
                let output = process::capture(child, process::UPDATE_TIMEOUT)?;
                writeln!(log, "[exit {}]", output.status)?;
                if !output.status.success() {
                    return Ok((Status::Failed, vec![format!("{pretty} → {}", output.status)]));
                }
            }
            Ok((Status::Current, Vec::new()))
        }
        Action::Specialized(kind, edge) => specialized::run(*kind, &surface.root, *edge, log),
    }
}

fn process_repo(
    repo: &Path,
    surfaces: &[Surface],
    run: &Path,
    run_id: &str,
    history: &Mutex<File>,
) -> Result<(bool, usize)> {
    if surfaces.is_empty() {
        return Ok((true, 0));
    }
    let stem = files::repo_stem(repo)?;
    let initial = files::git_status(repo, "initial")?;
    let before = if initial.is_empty() {
        let baseline = files::git_head(repo)?;
        let snapshot = files::snapshot(repo)?;
        (files::git_status(repo, "after dependency snapshot")?.is_empty() && files::git_head(repo)? == baseline)
            .then_some((baseline, snapshot))
    } else {
        None
    };
    let mut log = super::create_file(&run.join(format!("{stem}.log")))?;
    writeln!(log, "# initial worktree clean: {}", before.is_some())?;
    let Some((baseline, before)) = before else {
        let known = receipt::pending(repo, run, &stem, &initial)?;
        let (status, reason) = match known {
            Some(receipt) => (
                Status::PendingReview,
                format!("prior rolling update awaiting review; evidence: {}", receipt.display()),
            ),
            None => (Status::Skipped, "uncommitted project changes".into()),
        };
        writeln!(log, "# {} dependency surfaces deferred: {reason}", surfaces.len())?;
        println!("{}: {} — {reason}", repo.display(), status.label());
        log.sync_data()?;
        for surface in surfaces {
            Record {
                time: Local::now().to_rfc3339(),
                run: run_id,
                repo,
                surface: surface.name,
                level: surface.level,
                status,
                changed: Vec::new(),
                failures: vec![reason.clone()],
                duration_s: 0.0,
            }
            .persist(history)?;
        }
        return Ok((true, surfaces.len()));
    };
    let backup = files::backup(repo, &before, run, &stem)?;
    ensure!(
        files::git_head(repo)? == baseline && files::git_status(repo, "after dependency backup")?.is_empty(),
        "Git baseline changed before rolling update in {}",
        repo.display()
    );
    receipt::invalidate(run, &stem)?;
    writeln!(
        log,
        "# repository: {}\n# Git baseline: {baseline}\n# backup: {}",
        repo.display(),
        backup.display()
    )?;
    let mut current = files::snapshot(repo)?;
    ensure!(
        current == before,
        "Dependency files changed after backup in {}",
        repo.display()
    );
    let mut verified = true;
    let mut deferred = 0;
    for surface in surfaces {
        ensure!(
            !crate::ctrlc::interrupted(),
            "Rolling dependency maintenance interrupted"
        );
        ensure!(
            files::snapshot(repo)? == current,
            "Dependency files changed before starting {} in {}",
            surface.name,
            repo.display()
        );
        writeln!(
            log,
            "\n## {} @ {}\nlevel={}",
            surface.name,
            surface.root.display(),
            surface.level
        )?;
        log.sync_data()?;
        let started = Instant::now();
        let (mut status, failures) = execute(surface, &mut log, || {
            Ok(files::git_head(repo)? == baseline
                && files::git_status(repo, "before Cargo retry")?.is_empty()
                && files::snapshot(repo)? == current)
        })
        .unwrap_or_else(|error| (Status::Failed, vec![crate::maintenance::profile::failure(&error)]));
        let after = files::snapshot(repo)?;
        let changed = files::changed(&current, &after);
        current = after;
        if !changed.is_empty() {
            status = match status {
                Status::Current => Status::Rolled,
                Status::Failed
                | Status::Retryable
                | Status::Skipped
                | Status::PolicySkipped
                | Status::UpstreamMissing => Status::Partial,
                other => other,
            };
        }
        writeln!(log, "[{}; {} dependency files changed]", status.label(), changed.len())?;
        for failure in &failures {
            writeln!(log, "{failure}")?;
        }
        log.sync_data()?;
        println!(
            "{} / {}: {} [{}]",
            repo.display(),
            surface.name,
            status.label(),
            surface.level
        );
        Record {
            time: Local::now().to_rfc3339(),
            run: run_id,
            repo,
            surface: surface.name,
            level: surface.level,
            status,
            changed,
            failures,
            duration_s: started.elapsed().as_secs_f64(),
        }
        .persist(history)?;
        verified &= !status.failed();
        deferred += usize::from(status.deferred());
        if !verified {
            break;
        }
    }
    let status = files::git_status(repo, "final")?;
    verified &= files::git_head(repo)? == baseline;
    writeln!(log, "# final worktree clean: {}", status.is_empty())?;
    log.sync_all()?;
    receipt::save(repo, run, &stem, baseline, (&before, &current), &status, verified)?;
    Ok((verified, deferred))
}

pub(super) fn cleanup_repos() -> Result<Vec<PathBuf>> {
    // The HEAD-sync child runs under the real uid even in an isolated HOME.
    // Never discover the account's projects from the mock cleanup command.
    #[cfg(test)]
    let home = {
        use color_eyre::eyre::ContextCompat;
        let root = std::env::var_os("TEST_ROOT").context("Missing HEAD-sync fixture root")?;
        let path = PathBuf::from(root).join("home");
        ensure!(
            path.is_absolute() && std::env::var_os("HOME").as_deref() == Some(path.as_os_str()),
            "Expected an isolated HEAD-sync fixture home"
        );
        path
    };
    #[cfg(not(test))]
    let home = super::account_home()?;
    Config::read(&home)?.repos(&home)
}

pub(super) fn run(dry_run: bool) -> Result<()> {
    super::user_only()?;
    let home = super::account_home()?;
    let config = Config::read(&home)?;
    let mut planned = Vec::new();
    for repo in config.repos(&home)? {
        let edge = files::repository_edge(&repo, config.policy.as_deref() != Some("compatible"))?;
        let surfaces = plan::detect(&repo, edge)?;
        if dry_run {
            for surface in &surfaces {
                println!("{} / {}: DRY-RUN [{}]", repo.display(), surface.name, surface.level);
                if let Action::Commands(commands) = &surface.action {
                    for command in commands {
                        println!("  {}", crate::command::display_arguments(command));
                    }
                }
            }
        }
        planned.push((repo, surfaces));
    }
    if dry_run || planned.iter().all(|(_, surfaces)| surfaces.is_empty()) {
        println!("Rolling Project Dependencies: {} repositories inspected", planned.len());
        return Ok(());
    }

    let cache = files::cache_dir(&home)?;
    let lock_path = cache.join("native.lock");
    let _lock = studio_core::locking::lock_empty(&lock_path).wrap_err("Cannot acquire the rolling dependency lock")?;
    let history_path = cache.join("history.jsonl");
    let mut history = OpenOptions::new()
        .append(true)
        .create(true)
        .mode(0o600)
        .custom_flags(O_NOFOLLOW | O_NONBLOCK)
        .open(&history_path)?;
    super::check_file(&history, &history_path, false, u64::MAX)?;
    history.seek(SeekFrom::End(0))?;
    let history = Mutex::new(history);
    let run_id = format!("{}-{}", Local::now().format("%Y%m%d-%H%M%S"), std::process::id());
    let run = cache.join(&run_id);
    files::create_private_dir(&run)?;
    File::open(&cache)?.sync_all()?;
    let mut verified = true;
    let mut deferred = Vec::new();
    for chunk in planned.chunks(config.execution.jobs) {
        let outcomes = thread::scope(|scope| {
            let handles = chunk
                .iter()
                .map(|(repo, surfaces)| {
                    let (run, run_id, history) = (&run, &run_id, &history);
                    scope.spawn(move || process_repo(repo, surfaces, run, run_id, history))
                })
                .collect::<Vec<_>>();
            handles.into_iter().map(|handle| handle.join()).collect::<Vec<_>>()
        });
        for ((repo, _), outcome) in chunk.iter().zip(outcomes) {
            match outcome {
                Ok(Ok((ok, pending))) => {
                    verified &= ok;
                    if pending > 0 {
                        deferred.push((repo, pending));
                    }
                }
                Ok(Err(error)) => {
                    verified = false;
                    eprintln!("{}: {error:#}", repo.display());
                }
                Err(_) => {
                    verified = false;
                    eprintln!("{}: rolling dependency worker panicked", repo.display());
                }
            }
        }
        if crate::ctrlc::interrupted() {
            break;
        }
    }
    println!("Rolling Project Dependencies evidence: {}", run.display());
    if !verified || crate::ctrlc::interrupted() {
        return Err(crate::error::NoAutomaticRetry(format!(
            "Rolling dependency updates did not complete. Review the first run at {} before retrying.",
            run.display()
        ))
        .into());
    }
    if !deferred.is_empty() {
        let total: usize = deferred.iter().map(|(_, count)| count).sum();
        let projects = deferred
            .iter()
            .map(|(repo, count)| format!("{} ({count})", repo.display()))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(PartialStep(format!(
            "{total} dependency surfaces were deferred across {} repositories: {projects}. See the rolling evidence above.",
            deferred.len()
        ))
        .into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn discovery_needing_review_counts_as_deferred_and_allows_other_surfaces_to_run() {
        assert!(Status::Discovered.deferred());
        assert!(!Status::Discovered.failed());
    }

    #[test]
    fn swift_manifest_must_confirm_an_empty_dependency_graph() {
        assert!(swift_dependencies_empty(
            r#"{"dependencies":[],"targets":[{"type":"binary"}]}"#
        ));
        for manifest in [
            "",
            "{}",
            r#"{"dependencies":null}"#,
            r#"{"dependencies":[{"fileSystem":[]}]}"#,
        ] {
            assert!(!swift_dependencies_empty(manifest));
        }
    }

    #[test]
    fn cargo_retries_only_transient_failures_without_changes() -> Result<()> {
        for (unchanged, attempts) in [(true, "12"), (false, "1")] {
            let temp = tempfile::tempdir()?;
            let mut log = tempfile::tempfile()?;
            let script = "if test -f count; then printf 2 >> count; exit 0; fi; printf 1 > count; echo 'connection reset' >&2; exit 1";
            let result = run_cargo(
                Path::new("/bin/sh"),
                temp.path(),
                &["-c".into(), script.into()],
                &mut log,
                || Ok(unchanged),
            )?;
            assert_eq!(result.is_none(), unchanged);
            assert_eq!(std::fs::read_to_string(temp.path().join("count"))?, attempts);
        }
        Ok(())
    }

    #[test]
    fn cargo_git_names_exclude_registry_packages_and_reject_invalid_names() -> Result<()> {
        let lock = r#"
            [[package]]
            name = "anyhow"
            version = "1.0.0"
            source = "git+https://example.invalid/anyhow#012345"
            [[package]]
            name = "anyhow"
            version = "1.0.0"
            source = "registry+https://example.invalid/index"
            [[package]]
            name = "bincode"
            version = "1.0.0"
        "#;
        assert_eq!(cargo_git_names(lock)?, BTreeSet::from(["anyhow".to_owned()]));
        assert!(cargo_git_names("[[package]]\nname = '--bad'\nsource = 'git+example'").is_err());
        Ok(())
    }

    #[test]
    fn cargo_diagnostics_classify_failures_without_persisting_credentials() -> Result<()> {
        let temp = tempfile::tempdir()?;
        for (detail, expected) in [
            ("connection reset by peer", Status::Retryable),
            ("timed out then certificate rejected", Status::Failed),
            ("failed to select a version", Status::Breaking),
            ("failed to parse manifest", Status::Failed),
            ("unexpected non-network failure", Status::Failed),
        ] {
            let mut command = process::command(Path::new("/bin/sh"), temp.path());
            command.args(["-c", r#"echo "private-fixture $1" >&2; exit 1"#, "test", detail]);
            let output = process::capture(command, process::QUERY_TIMEOUT)?;
            let (status, reason) = cargo_failure(&output);
            assert_eq!(status, expected);
            assert!(!reason.contains("private-fixture"));
        }
        Ok(())
    }

    #[test]
    fn subprocess_failure_retains_auditable_before_and_after_state() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let repo = root.join("fixture");
        let run = root.join("run");
        files::create_private_dir(&repo)?;
        files::create_private_dir(&run)?;
        let git =
            process::find_tool("git")?.ok_or_else(|| color_eyre::eyre::eyre!("Git fixture dependency missing"))?;
        let mut initialize = process::command(&git, &repo);
        initialize.args(["init", "--quiet"]);
        ensure!(
            process::capture(initialize, process::QUERY_TIMEOUT)?.status.success(),
            "Could not initialize fixture Git repository"
        );
        std::fs::write(repo.join("Cargo.lock"), b"initial")?;
        std::fs::write(repo.join("notes.txt"), b"unrelated local work")?;
        for args in [
            &["add", "--", "Cargo.lock", "notes.txt"][..],
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=fixture@example.test",
                "-c",
                "core.hooksPath=/dev/null",
                "commit",
                "--quiet",
                "-m",
                "fixture",
            ][..],
        ] {
            let mut prepare = process::command(&git, &repo);
            prepare.args(args);
            ensure!(
                process::capture(prepare, process::QUERY_TIMEOUT)?.status.success(),
                "Could not prepare Git fixture"
            );
        }
        let history_path = root.join("history.jsonl");
        let history = Mutex::new(super::super::create_file(&history_path)?);
        let surface = |name, fixture| Surface {
            name,
            root: repo.clone(),
            level: "fixture",
            action: Action::Commands(vec![vec!["/bin/sh".into(), "-c".into(), String::from(fixture)]]),
        };
        let missing_run = root.join("missing-tool");
        files::create_private_dir(&missing_run)?;
        let missing = Surface {
            name: "missing tool",
            root: repo.clone(),
            level: "fixture",
            action: Action::Commands(vec![vec![root.join("nonexistent-tool").to_string_lossy().into_owned()]]),
        };
        assert_eq!(
            process_repo(&repo, &[missing], &missing_run, "missing-tool-fixture", &history)?,
            (true, 1)
        );
        let successful = root.join("successful");
        files::create_private_dir(&successful)?;
        assert_eq!(
            process_repo(
                &repo,
                &[surface("update fixture", "printf generated > Cargo.lock")],
                &successful,
                "successful",
                &history
            )?,
            (true, 0)
        );
        let stem = files::repo_stem(&repo)?;
        let evidence = successful.join(format!("{stem}.receipt.json"));
        let payload: serde_json::Value = serde_json::from_slice(&std::fs::read(&evidence)?)?;
        assert_eq!(payload["baseline"], files::git_head(&repo)?);
        assert_ne!(
            payload["changes"]["Cargo.lock"]["before"],
            payload["changes"]["Cargo.lock"]["after"]
        );
        let pending = root.join("pending");
        files::create_private_dir(&pending)?;
        assert_eq!(
            process_repo(
                &repo,
                &[surface("must defer", "printf should-not-run > notes.txt")],
                &pending,
                "pending",
                &history
            )?,
            (true, 1)
        );
        assert_eq!(std::fs::read(repo.join("Cargo.lock"))?, b"generated");
        std::fs::write(repo.join("Cargo.lock"), b"user edit")?;
        let edited = root.join("edited");
        files::create_private_dir(&edited)?;
        assert_eq!(
            process_repo(
                &repo,
                &[surface("must defer", "printf should-not-run > notes.txt")],
                &edited,
                "edited",
                &history
            )?,
            (true, 1)
        );
        assert_eq!(std::fs::read(repo.join("Cargo.lock"))?, b"user edit");
        std::fs::write(repo.join("Cargo.lock"), b"initial")?;
        let surfaces = [
            surface("partial fixture", "printf changed > Cargo.lock; exit 42"),
            surface("next fixture", "printf should-not-run > notes.txt"),
        ];
        assert_eq!(
            process_repo(&repo, &surfaces, &run, "fixture-run", &history)?,
            (false, 0)
        );
        assert_eq!(std::fs::read(repo.join("Cargo.lock"))?, b"changed");
        assert_eq!(std::fs::read(repo.join("notes.txt"))?, b"unrelated local work");
        let backup = run.join("before").join(files::repo_stem(&repo)?);
        assert_eq!(std::fs::read(backup.join("files/Cargo.lock"))?, b"initial");
        let retry = root.join("retry");
        files::create_private_dir(&retry)?;
        let unrelated_dependency = repo.join("Package.resolved");
        std::os::unix::fs::symlink(root.join("missing"), &unrelated_dependency)?;
        assert!(files::snapshot(&repo).is_err());
        assert_eq!(
            process_repo(&repo, &surfaces[1..], &retry, "dirty-fixture", &history)?,
            (true, 1)
        );
        assert_eq!(std::fs::read(repo.join("notes.txt"))?, b"unrelated local work");
        assert!(!retry.join("before").exists());
        assert!(
            std::fs::symlink_metadata(&unrelated_dependency)?
                .file_type()
                .is_symlink()
        );
        let history = std::fs::read_to_string(history_path)?;
        let records = history
            .lines()
            .map(serde_json::from_str::<serde_json::Value>)
            .collect::<std::result::Result<Vec<_>, _>>()?;
        let [missing, successful, pending, edited, record, dirty] = records.as_slice() else {
            panic!("Expected a missing-tool, a partial-write and a dirty-worktree record")
        };
        assert_eq!(missing["run"], "missing-tool-fixture");
        assert_eq!(missing["status"], "SKIPPED");
        assert_eq!(successful["status"], "ROLLED");
        assert_eq!(pending["status"], "PENDING_REVIEW");
        assert!(
            pending["failures"][0]
                .as_str()
                .is_some_and(|value| value.contains(&*evidence.to_string_lossy()))
        );
        assert_eq!(edited["status"], "SKIPPED");
        assert_eq!(dirty["run"], "dirty-fixture");
        assert_eq!(dirty["status"], "SKIPPED");
        assert_eq!(dirty["failures"], serde_json::json!(["uncommitted project changes"]));
        assert_eq!(record["run"], "fixture-run");
        assert_eq!(record["status"], "PARTIAL");
        assert_eq!(record["changed"], serde_json::json!(["Cargo.lock"]));
        assert!(
            record["failures"][0]
                .as_str()
                .is_some_and(|failure| failure.ends_with("42"))
        );
        Ok(())
    }

    #[test]
    fn unsafe_dependency_path_stops_before_subprocess_or_history_write() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        let repo = root.join("fixture");
        let run = root.join("run");
        files::create_private_dir(&repo)?;
        files::create_private_dir(&run)?;
        let outside = root.join("outside");
        std::fs::write(&outside, b"preserve")?;
        std::os::unix::fs::symlink(&outside, repo.join("Cargo.lock"))?;
        assert!(files::snapshot(&repo).is_err());
        let history_path = root.join("history.jsonl");
        let history = Mutex::new(super::super::create_file(&history_path)?);
        let surface = Surface {
            name: "must not start",
            root: repo.clone(),
            level: "fixture",
            action: Action::Commands(vec![vec![
                "/bin/sh".into(),
                "-c".into(),
                "printf changed > Cargo.lock".into(),
            ]]),
        };
        assert!(process_repo(&repo, &[surface], &run, "fixture-run", &history).is_err());
        assert_eq!(std::fs::read(outside)?, b"preserve");
        assert_eq!(std::fs::metadata(history_path)?.len(), 0);
        assert_eq!(std::fs::read_dir(run)?.count(), 0);
        Ok(())
    }
}
