use std::collections::HashSet;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Output, Stdio};

use color_eyre::eyre::Context;
use color_eyre::eyre::{Result, eyre};
use console::style;
use futures_util::stream::{StreamExt, iter};
use glob::{MatchOptions, Pattern};
use tokio::process::Command as AsyncCommand;
use tokio::runtime;
use tracing::{debug, error};

use crate::command::CommandExt;
use crate::error::NoAutomaticRetry;
use crate::execution_context::ExecutionContext;
use crate::executor::Executor;
use crate::project_cache::{CacheBoundary, redirected, skip_directory};
use crate::revision::Revision;
use crate::step::Step;
use crate::steps::emacs::Emacs;
use crate::terminal::print_separator;
use crate::utils::require;
use crate::{HOME_DIR, error::SkipStep, terminal::print_warning};
use etcetera::base_strategy::BaseStrategy;
use rust_i18n::t;

#[cfg(unix)]
use crate::XDG_DIRS;

#[cfg(windows)]
use crate::WINDOWS_DIRS;

pub(crate) fn scope_command(command: &mut std::process::Command) {
    for key in studio_core::git::repository_keys() {
        command.env_remove(key);
    }
}

/// Apply removals before .always(), which can promote a dry probe to a real one.
pub(crate) fn project_command(ctx: &ExecutionContext, program: &Path) -> Executor {
    scoped_executor(ctx.execute(program))
}

pub(crate) fn scoped_executor(mut child: Executor) -> Executor {
    for key in studio_core::git::repository_keys() {
        child.env_remove(key);
    }
    child
}

pub fn run_git_pull_or_fetch(ctx: &ExecutionContext) -> Result<()> {
    color_eyre::eyre::ensure!(
        ctx.config().git_concurrency_limit() != Some(0),
        "git.max_concurrency must be greater than zero"
    );
    let mut repos = RepoStep::try_new()?;
    let config = ctx.config();

    // handle built-in repos
    if config.use_predefined_git_repos() {
        // should be executed on all the platforms
        {
            if config.should_run(Step::Emacs) {
                let emacs = Emacs::new();
                if !emacs.is_doom()
                    && let Some(directory) = emacs.directory()
                {
                    repos.insert_if_repo(ctx, directory);
                }
                repos.insert_if_repo(ctx, HOME_DIR.join(".doom.d"));
            }

            if config.should_run(Step::Vim) {
                repos.insert_if_repo(ctx, HOME_DIR.join(".vim"));
                repos.insert_if_repo(ctx, HOME_DIR.join(".config/nvim"));
            }

            repos.insert_if_repo(ctx, HOME_DIR.join(".ideavimrc"));
            repos.insert_if_repo(ctx, HOME_DIR.join(".intellimacs"));

            if config.should_run(Step::Rcm) {
                repos.insert_if_repo(ctx, HOME_DIR.join(".dotfiles"));
            }

            if let Some(powershell) = ctx.opt_powershell()?
                && let Some(profile) = powershell.profile()
            {
                repos.insert_if_repo(ctx, profile);
            }
        }

        #[cfg(unix)]
        {
            repos.insert_if_repo(ctx, crate::steps::zsh::zshrc());
            if config.should_run(Step::Tmux) {
                repos.insert_if_repo(ctx, HOME_DIR.join(".tmux"));
            }
            repos.insert_if_repo(ctx, HOME_DIR.join(".config/fish"));
            repos.insert_if_repo(ctx, XDG_DIRS.config_dir().join("openbox"));
            repos.insert_if_repo(ctx, XDG_DIRS.config_dir().join("bspwm"));
            repos.insert_if_repo(ctx, XDG_DIRS.config_dir().join("i3"));
            repos.insert_if_repo(ctx, XDG_DIRS.config_dir().join("sway"));
        }

        #[cfg(windows)]
        {
            repos.insert_if_repo(
                ctx,
                WINDOWS_DIRS
                    .cache_dir()
                    .join("Packages/Microsoft.WindowsTerminal_8wekyb3d8bbwe/LocalState"),
            );

            super::os::windows::insert_startup_scripts(ctx, &mut repos).ok();
        }
    }

    // Handle user-defined repos
    if let Some(custom_git_repos) = config.git_repos() {
        for git_repo in custom_git_repos {
            crate::ctrlc::check()?;
            repos.glob_insert(ctx, &shellexpand::full(git_repo)?);
        }
    }

    // Warn the user about the bad patterns.
    //
    // NOTE: this should be executed **before** skipping the Git step or the
    // user won't receive this warning in the cases where all the paths configured
    // are bad patterns.
    repos.bad_patterns.iter().for_each(|pattern| {
        print_warning(t!(
            "Path {pattern} did not contain any git repositories",
            pattern = pattern
        ));
    });

    if repos.is_repos_empty() {
        return Err(SkipStep(t!("No repositories to pull").to_string()).into());
    }

    print_separator(t!("Git repositories"));

    crate::ctrlc::check()?;
    repos.pull_or_fetch_repos(ctx)
}

#[cfg(windows)]
static PATH_PREFIX: &str = "\\\\?\\";

pub struct RepoStep {
    git: PathBuf,
    repos: HashSet<PathBuf>,
    glob_match_options: MatchOptions,
    bad_patterns: Vec<String>,
}

#[track_caller]
fn output_checked_utf8(output: Output) -> Result<()> {
    if !(output.status.success()) {
        let stderr = String::from_utf8_lossy(&output.stderr);
        let stderr = studio_core::diagnostics::text(stderr.trim());
        Err(eyre!("{stderr}"))
    } else {
        Ok(())
    }
}

fn get_revision<P: AsRef<Path>>(ctx: &ExecutionContext, git: &Path, repo: P, revision: &str) -> Option<String> {
    project_command(ctx, git)
        .always()
        .stdin(Stdio::null())
        .current_dir(repo.as_ref())
        .args([
            "rev-parse",
            "--verify",
            "--end-of-options",
            &format!("{revision}^{{commit}}"),
        ])
        .output_checked_utf8()
        .map(|output| output.stdout.trim().to_string())
        .and_then(|id| {
            Revision::full(&id)?;
            Ok(id)
        })
        .map_err(|e| {
            error!("Error getting revision for {}: {e}", repo.as_ref().display(),);

            e
        })
        .ok()
}

fn verify_fetched_branch(fetched: Option<&str>, active: Option<&str>) -> Result<()> {
    let target = Revision::full(fetched.unwrap_or_default())?;
    let observed = Revision::full(active.unwrap_or_default())?;
    color_eyre::eyre::ensure!(target.matches(observed), "Local branch does not match FETCH_HEAD");
    Ok(())
}

/// Get the current branch of `repo`, or `None` when it is in a detached HEAD state.
fn get_current_branch<P: AsRef<Path>>(ctx: &ExecutionContext, git: &Path, repo: P) -> Option<String> {
    project_command(ctx, git)
        .always()
        .stdin(Stdio::null())
        .current_dir(repo.as_ref())
        // `--quiet` exits non-zero (instead of erroring) on a detached HEAD.
        .args(["symbolic-ref", "--quiet", "--short", "HEAD"])
        .output_checked_utf8()
        .ok()
        .map(|output| output.stdout.trim().to_string())
        .filter(|branch| !branch.is_empty())
}

/// Decide whether the fallback should fetch the default branch instead of the
/// normal pull/fetch: true when the repo is not currently on its default branch
/// (a different branch, or a detached HEAD where `current_branch` is `None`).
fn should_fetch_default(current_branch: Option<&str>, default_branch: &str) -> bool {
    current_branch != Some(default_branch)
}

/// A generated directory must be named at the correct position in the
/// pattern. For example **/tests/target may not enter target/tests/target.
/// Track reachable pattern positions only when considering such a directory.
fn explicitly_selected(parts: &[Pattern], relative: &Path, options: MatchOptions) -> bool {
    let mut active = vec![0];
    for name in relative.iter() {
        let literal_only = skip_directory(name, false);
        if literal_only && skip_directory(name, true) {
            return false;
        }
        let mut next = Vec::new();
        for mut pos in active {
            while let Some(part) = parts.get(pos) {
                if part.as_str() == "**" {
                    if !literal_only {
                        next.push(pos);
                    }
                    pos += 1;
                    continue;
                }
                if (!literal_only || !part.as_str().contains(['*', '?', '[']))
                    && part.matches_path_with(Path::new(name), options)
                {
                    next.push(pos + 1);
                }
                break;
            }
        }
        if next.is_empty() {
            return false;
        }
        next.sort_unstable();
        next.dedup();
        active = next;
    }
    true
}

#[test]
fn generated_directory_opt_ins_respect_the_entire_glob_prefix() {
    let selected = |pattern: &str, path: &str| {
        let parts = pattern
            .split('/')
            .map(|part| Pattern::new(part).unwrap())
            .collect::<Vec<_>>();
        explicitly_selected(&parts, Path::new(path), MatchOptions::new())
    };
    for path in ["tests/target", "src/tests/target", "a/b/tests/target"] {
        assert!(selected("**/tests/target/*", path), "{path}");
    }
    for path in [
        "target",
        "src/target",
        "target/tests/target",
        "tests/target/target",
        "a/node_modules/tests/target",
    ] {
        assert!(!selected("**/tests/target/*", path), "{path}");
    }
    assert!(selected("**/target/**/tests/target", "target/a/b/tests/target"));
    assert!(!selected("**/target/**/tests/target", "target/target/a/tests/target"));
    assert!(!selected("*/.git/*", "src/.git"));
    assert!(!selected("**/targe?/*", "src/target"));
}

/// Expand wildcard paths one directory at a time. Filtering glob results
/// afterwards would still descend into every cache and temporary checkout.
/// Literal paths stay explicit opt-ins, including linked worktrees.
fn visit_repositories(pattern: &str, mut options: MatchOptions, mut insert: impl FnMut(&Path) -> bool) -> Result<bool> {
    use std::{fs, path::Component};

    let path = Path::new(pattern);
    let root = path
        .components()
        .take_while(|part| !matches!(part, Component::Normal(name) if name.to_string_lossy().contains(['*', '?', '['])))
        .collect::<PathBuf>();
    let tail = path.strip_prefix(&root)?;
    if tail.as_os_str().is_empty() {
        return Ok(insert(path));
    }
    let root = if root.as_os_str().is_empty() {
        Path::new(".")
    } else {
        &root
    }
    .canonicalize()?;
    let cache = CacheBoundary::configured(&root)?;
    if cache.excludes(&root)? {
        return Ok(false);
    }
    let matcher = Pattern::new(&tail.to_string_lossy())?;
    options.require_literal_separator = true;
    let parts = tail
        .iter()
        .map(|s| Pattern::new(&s.to_string_lossy()))
        .collect::<Result<Vec<_>, _>>()?;
    let recursive = parts.iter().position(|part| part.as_str() == "**");
    let dirs_only = pattern.ends_with(std::path::is_separator) || parts.last().is_some_and(|p| p.as_str() == "**");
    let mut pending = vec![(root.clone(), 0)];
    let mut found = false;
    while let Some((dir, depth)) = pending.pop() {
        crate::ctrlc::check()?;
        let children = match fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) => {
                error!("Cannot read {}: {e}", dir.display());
                continue;
            }
        };
        for entry in children {
            crate::ctrlc::check()?;
            let entry = match entry {
                Ok(entry) => entry,
                Err(e) => {
                    error!("Cannot inspect an entry in {}: {e}", dir.display());
                    continue;
                }
            };
            let path = entry.path();
            if depth < recursive.unwrap_or(parts.len())
                && !parts[depth].matches_path_with(Path::new(&entry.file_name()), options)
            {
                continue;
            }
            let meta = match fs::symlink_metadata(&path) {
                Ok(meta) => meta,
                Err(e) => {
                    error!("Cannot inspect {}: {e}", path.display());
                    continue;
                }
            };
            if redirected(&meta) || (dirs_only && !meta.is_dir()) {
                continue;
            }
            if meta.is_dir()
                && ((skip_directory(&entry.file_name(), false)
                    && !explicitly_selected(&parts, path.strip_prefix(&root)?, options))
                    || cache.excludes(&path).unwrap_or_else(|e| {
                        error!("Cannot check cache boundary {}: {e}", path.display());
                        true
                    }))
            {
                continue;
            }
            if matcher.matches_path_with(path.strip_prefix(&root)?, options) && insert(&path) {
                found = true;
                continue;
            }
            if meta.is_dir() && (recursive.is_some() || depth + 1 < parts.len()) {
                pending.push((path, depth + 1));
            }
        }
    }
    Ok(found)
}

impl RepoStep {
    /// Try to create a `RepoStep`, fail if `git` is not found.
    pub fn try_new() -> Result<Self> {
        let git = require("git")?;
        let mut glob_match_options = MatchOptions::new();

        if cfg!(windows) {
            glob_match_options.case_sensitive = false;
        }

        Ok(Self {
            git,
            repos: HashSet::new(),
            bad_patterns: Vec::new(),
            glob_match_options,
        })
    }

    /// Try to get the root of the repo specified in `path`.
    pub fn get_repo_root<P: AsRef<Path>>(&self, ctx: &ExecutionContext, path: P) -> Option<PathBuf> {
        match path.as_ref().canonicalize() {
            Ok(mut path) => {
                debug_assert!(path.exists());

                if path.is_file() {
                    debug!("{} is a file. Checking {}", path.display(), path.parent()?.display());
                    path = path.parent()?.to_path_buf();
                }

                debug!("Checking if {} is a git repository", path.display());

                #[cfg(windows)]
                let path = {
                    let mut path_string = path.into_os_string().to_string_lossy().into_owned();
                    if path_string.starts_with(PATH_PREFIX) {
                        path_string.replace_range(0..PATH_PREFIX.len(), "");
                    }

                    debug!("Transformed path to {}", path_string);

                    path_string
                };

                let output = project_command(ctx, &self.git)
                    .always()
                    .stdin(Stdio::null())
                    .current_dir(path)
                    .args(["rev-parse", "--show-toplevel"])
                    .output_checked_utf8()
                    .ok()
                    // trim the last newline char
                    .map(|output| PathBuf::from(output.stdout.trim()));

                return output;
            }
            Err(e) => {
                if e.kind() == io::ErrorKind::NotFound {
                    debug!("{} does not exist", path.as_ref().display());
                } else {
                    error!("Error looking for {}: {e}", path.as_ref().display());
                }
            }
        }

        None
    }

    /// Check if `path` is a git repo, if yes, add it to `self.repos`.
    ///
    /// Return the check result.
    pub fn insert_if_repo<P: AsRef<Path>>(&mut self, ctx: &ExecutionContext, path: P) -> bool {
        if let Some(repo) = self.get_repo_root(ctx, path) {
            self.repos.insert(repo);
            true
        } else {
            false
        }
    }

    /// Check if `repo` has a remote.
    fn has_remotes<P: AsRef<Path>>(&self, ctx: &ExecutionContext, repo: P) -> Result<bool> {
        let res = project_command(ctx, &self.git)
            .always()
            .stdin(Stdio::null())
            .current_dir(repo.as_ref())
            .args(["remote", "-v"])
            .output_checked_utf8();

        res.map(|output| {
            output
                .stdout
                .lines()
                // remote lines always have: "<name>\t<url> (<fetch|push>)"
                .any(|line| {
                    // split into at least 2 fields: name + url
                    let mut parts = line.split_whitespace();
                    let name = parts.next();
                    let url = parts.next();

                    // Has both name AND url → configured remote
                    name.is_some() && url.is_some()
                })
        })
        .wrap_err_with(|| format!("Error getting remotes for {}", repo.as_ref().display()))
    }

    /// Resolve the remote to track and its default branch for `repo`.
    ///
    /// The remote is taken from the repo's configured remotes, preferring
    /// `origin`. The default branch is read from `refs/remotes/<remote>/HEAD`
    /// when known locally, otherwise queried from the remote with `ls-remote`.
    /// Returns `None` when neither can be determined.
    fn resolve_default_branch<P: AsRef<Path>>(&self, ctx: &ExecutionContext, repo: P) -> Option<(String, String)> {
        let remotes = project_command(ctx, &self.git)
            .always()
            .stdin(Stdio::null())
            .current_dir(repo.as_ref())
            .args(["remote"])
            .output_checked_utf8()
            .ok()?;
        let remotes: Vec<&str> = remotes
            .stdout
            .lines()
            .map(str::trim)
            .filter(|r| !r.is_empty())
            .collect();
        let remote = remotes
            .iter()
            .find(|r| **r == "origin")
            .or_else(|| remotes.first())?
            .to_string();

        // Prefer the locally-known default branch (no network access).
        let local_head = project_command(ctx, &self.git)
            .always()
            .stdin(Stdio::null())
            .current_dir(repo.as_ref())
            .args(["symbolic-ref", "--short", &format!("refs/remotes/{remote}/HEAD")])
            .output_checked_utf8()
            .ok()
            .and_then(|output| {
                output
                    .stdout
                    .trim()
                    .strip_prefix(&format!("{remote}/"))
                    .map(str::to_string)
            });
        if let Some(default_branch) = local_head {
            return Some((remote, default_branch));
        }

        // Fall back to asking the remote when its HEAD is not set locally.
        let symref = project_command(ctx, &self.git)
            .always()
            .stdin(Stdio::null())
            .current_dir(repo.as_ref())
            .args(["ls-remote", "--symref", &remote, "HEAD"])
            .output_checked_utf8()
            .ok()?;
        let default_branch = symref.stdout.lines().find_map(|line| {
            // line: "ref: refs/heads/<branch>\tHEAD"
            line.strip_prefix("ref: ")?
                .split_whitespace()
                .next()?
                .strip_prefix("refs/heads/")
                .map(str::to_string)
        })?;

        Some((remote, default_branch))
    }

    /// Similar to `insert_if_repo`, with glob support.
    pub fn glob_insert(&mut self, ctx: &ExecutionContext, pattern: &str) {
        match visit_repositories(pattern, self.glob_match_options, |path| self.insert_if_repo(ctx, path)) {
            Ok(true) => (),
            Ok(false) => self.bad_patterns.push(pattern.to_owned()),
            Err(e) => error!("Could not scan Git pattern {pattern}: {e}"),
        }
    }

    /// True if `self.repos` is empty.
    pub fn is_repos_empty(&self) -> bool {
        self.repos.is_empty()
    }

    /// Remove `path` from `self.repos`.
    ///
    // `cfg(unix)` because it is only used in the oh-my-zsh step.
    #[cfg(unix)]
    pub fn remove<P: AsRef<Path>>(&mut self, path: P) {
        let _removed = self.repos.remove(path.as_ref());
        debug_assert!(_removed);
    }

    /// Try to pull a repo, or fetch it if `fetch_only` is enabled.
    async fn pull_or_fetch_repo<P: AsRef<Path>>(&self, ctx: &ExecutionContext<'_>, repo: P) -> Result<()> {
        let is_fetch_only = ctx.config().git_fetch_only();

        // When enabled and the repo is not on its default branch, fetch the
        // default branch into its local ref instead of running a pull/fetch that
        // would fail. `None` keeps the normal behavior.
        let fallback = if ctx.config().git_fallback_to_fetch_default() {
            self.resolve_default_branch(ctx, &repo).filter(|(_, default_branch)| {
                let current_branch = get_current_branch(ctx, &self.git, &repo);
                should_fetch_default(current_branch.as_deref(), default_branch)
            })
        } else {
            None
        };

        // The fallback advances the default branch ref while HEAD stays put, so
        // track that ref to report its incoming commits; otherwise track HEAD.
        let tracked_revision = match &fallback {
            Some((_, default_branch)) => default_branch.as_str(),
            None => "HEAD",
        };
        let before_revision = get_revision(ctx, &self.git, &repo, tracked_revision);

        let fetching = is_fetch_only || fallback.is_some();

        if ctx.config().verbose() {
            let action = if fetching { t!("Fetching") } else { t!("Pulling") };
            println!("{} {}", style(action).cyan().bold(), repo.as_ref().display());
        }

        let mut command = AsyncCommand::new(&self.git);
        scope_command(command.as_std_mut());
        command.stdin(Stdio::null()).current_dir(&repo);

        if let Some((remote, default_branch)) = &fallback {
            // `<branch>:<branch>` updates the local branch fast-forward-only, so a
            // diverged local default fails instead of being force-overwritten.
            let refspec = format!("{default_branch}:{default_branch}");
            command.args(["fetch", "--recurse-submodules", remote, &refspec]);
        } else if is_fetch_only {
            command.args(["fetch", "--recurse-submodules"]);
        } else {
            command.args(["pull", "--ff-only", "--recurse-submodules"]);
        }

        if let Some(extra_arguments) = ctx.config().git_arguments() {
            command.args(extra_arguments.split_whitespace());
        }

        crate::ctrlc::check()?;
        let output = command.output().await?;
        let result = output_checked_utf8(output).wrap_err_with(|| {
            let action = if fetching { "fetch" } else { "pull" };
            format!("Failed to {} {}", action, repo.as_ref().display())
        });

        if result.is_err() {
            let action = if fetching { t!("fetching") } else { t!("pulling") };
            println!(
                "{} {} {}",
                style(t!("Failed")).red().bold(),
                action,
                repo.as_ref().display()
            );
        } else {
            let after_revision = get_revision(ctx, &self.git, repo.as_ref(), tracked_revision);
            if after_revision.is_none() && (before_revision.is_some() || !fetching) {
                return Err(NoAutomaticRetry(format!(
                    "Could not verify {tracked_revision} after Git update of {}",
                    repo.as_ref().display()
                ))
                .into());
            }
            // Our single-ref fallback must publish exactly the fetched commit.
            // Custom arguments may change refspecs or disable FETCH_HEAD.
            if fallback.is_some() && ctx.config().git_arguments().is_none_or(|args| args.trim().is_empty()) {
                let fetched = get_revision(ctx, &self.git, repo.as_ref(), "FETCH_HEAD");
                verify_fetched_branch(fetched.as_deref(), after_revision.as_deref()).wrap_err(NoAutomaticRetry(
                    format!(
                        "Could not verify fetched {tracked_revision} for {}",
                        repo.as_ref().display()
                    ),
                ))?;
            }

            match (&before_revision, &after_revision) {
                (Some(before), Some(after)) if before != after => {
                    println!("{} {}", style(t!("Changed")).yellow().bold(), repo.as_ref().display());

                    project_command(ctx, &self.git)
                        .always()
                        .stdin(Stdio::null())
                        .current_dir(&repo)
                        .args([
                            "--no-pager",
                            "log",
                            "--no-decorate",
                            "--oneline",
                            &format!("{before}..{after}"),
                        ])
                        .status_checked()?;
                    println!();
                }
                _ => {
                    if ctx.config().verbose() {
                        println!("{} {}", style(t!("Up-to-date")).green().bold(), repo.as_ref().display());
                    }
                }
            }
        }

        result
    }

    /// Pulls or fetches the repositories specified in `self.repos`, depending on `fetch_only`.
    ///
    /// # NOTE
    /// This function will create an async runtime and do the real job so the
    /// function itself is not async.
    fn pull_or_fetch_repos(&self, ctx: &ExecutionContext) -> Result<()> {
        let is_fetch_only = ctx.config().git_fetch_only();

        if ctx.run_type().dry() {
            let fallback_enabled = ctx.config().git_fallback_to_fetch_default();
            self.repos.iter().for_each(|repo| {
                // A repo off its default branch would be fetched, not pulled.
                let would_fetch = is_fetch_only
                    || (fallback_enabled
                        && self
                            .resolve_default_branch(ctx, repo)
                            .is_some_and(|(_, default_branch)| {
                                let current_branch = get_current_branch(ctx, &self.git, repo);
                                should_fetch_default(current_branch.as_deref(), &default_branch)
                            }));
                let message = if would_fetch {
                    t!("Would fetch {repo}", repo = repo.display())
                } else {
                    t!("Would pull {repo}", repo = repo.display())
                };
                println!("{}", message);
            });

            return Ok(());
        }

        if !ctx.config().verbose() {
            println!(
                "\n{} {}\n",
                style(t!("Only")).green().bold(),
                t!("updated repositories will be shown...")
            );
        }

        let futures_iterator = self.repos.iter().map(|repo| async move {
            crate::ctrlc::check()?;
            if !self.has_remotes(ctx, repo)? {
                println!(
                    "{} {} {}",
                    style(t!("Skipping")).yellow().bold(),
                    repo.display(),
                    t!("because it has no remotes")
                );
                return Ok(());
            }
            self.pull_or_fetch_repo(ctx, repo).await
        });

        // Git runs in child processes. One driver can wait on all of them.
        // Drain the batch even after a failure: other checkouts may have moved.
        let limit = ctx.config().git_concurrency_limit().unwrap_or(self.repos.len());
        let updates = iter(futures_iterator).buffer_unordered(limit);
        let result = runtime::Builder::new_current_thread()
            .enable_all()
            .build()?
            .block_on(updates.fold(Ok(()), |first, next| std::future::ready(first.and(next))));
        match result {
            Err(error) if !error.is::<NoAutomaticRetry>() => {
                let message = format!("{error}. Inspect the affected checkouts before retrying.");
                Err(error).wrap_err(NoAutomaticRetry(message))
            }
            result => result,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{should_fetch_default, verify_fetched_branch};

    #[test]
    fn fallback_requires_the_exact_fetched_commit() {
        let target = "1".repeat(40);
        let moved = "2".repeat(40);
        assert!(verify_fetched_branch(Some(&target), Some(&target)).is_ok());
        for observed in [None, Some(moved.as_str()), Some(&target[..7])] {
            assert!(verify_fetched_branch(Some(&target), observed).is_err());
        }
        assert!(verify_fetched_branch(None, Some(&target)).is_err());
    }

    #[test]
    fn fetches_when_on_a_different_branch() {
        assert!(should_fetch_default(Some("feature"), "main"));
    }

    #[test]
    fn fetches_when_head_is_detached() {
        assert!(should_fetch_default(None, "main"));
    }

    #[test]
    fn skips_when_already_on_the_default_branch() {
        assert!(!should_fetch_default(Some("main"), "main"));
    }
}
