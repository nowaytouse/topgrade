//! Stage the reviewed Scoop release. Installing buckets and writing
//! user shims are separate, explicitly selected Windows operations.
use crate::process::{self, Invocation};
use anyhow::{Context, Result, ensure};
#[cfg(test)]
use std::fs;
use std::{
    path::Path,
    sync::{Arc, atomic::AtomicBool},
    time::Duration,
};
use studio_core::{
    output::{Directories, Workspace, prepare_user_root, user_directories},
    revision::Revision,
};

const SOURCE: &str = "https://github.com/ScoopInstaller/Scoop.git";
const RELEASE: &str = "v0.6.0";
const COMMIT: &str = "e6aa3b366bdee8ed138c1e0f7b85192ebdd35d0f";

pub fn prepare_repository(root: &Path, cancel: &Arc<AtomicBool>) -> Result<()> {
    ensure!(cfg!(windows), "Scoop installation requires Windows");
    process::check_running(cancel)?;
    let git = process::git_program(false)?;
    let mut home = Workspace::new("scoop-git-")?;
    let mut runner = process::git_source_runner(&git, Duration::from_secs(300), home.path())?;
    stage(root, SOURCE, COMMIT, cancel, |args| {
        home.verify()?;
        let command = Invocation {
            program: git.clone(),
            args: args.iter().map(|v| (*v).to_owned()).collect(),
            npm_node: false,
            vscode_node: false,
        };
        let output = process::checked_step(&mut runner, &command, cancel, "Scoop source")?;
        home.verify()?;
        Ok(output.stdout)
    })?;
    home.cleanup()?;
    Ok(())
}

fn stage(
    root: &Path,
    source: &str,
    commit: &str,
    cancel: &AtomicBool,
    mut git: impl FnMut(&[&str]) -> Result<String>,
) -> Result<()> {
    let expected = Revision::full(commit)?;
    process::check_running(cancel)?;
    prepare_user_root(root)?;
    let parent = user_directories(root, Path::new("apps/scoop"), Directories::Create)?;
    let current = parent.join("current");
    ensure_vacant(&current)?;
    let mut workspace = Workspace::within(&parent, "scoop-stage-")?;
    let repo = workspace.path().join("source");
    let path = repo.to_str().context("Git requires a Unicode Scoop path")?;
    let mut checked = |args: &[&str]| -> Result<String> {
        workspace.verify()?;
        process::check_running(cancel)?;
        let text = git(args)?;
        process::check_running(cancel)?;
        workspace.verify()?;
        Ok(text)
    };
    checked(&[
        "clone",
        "--no-local",
        "--template=",
        "--no-checkout",
        "--depth=1",
        "--no-single-branch",
        "--branch",
        RELEASE,
        "--",
        source,
        path,
    ])?;
    studio_core::input::check_directory(&repo)?;
    let inspect = ["-C", path, "rev-parse", "--verify", "HEAD^{commit}"];
    ensure!(
        expected.matches(Revision::full(checked(&inspect)?.trim())?),
        "Unexpected Scoop release commit"
    );
    // Keep a normal tracking branch for later user-requested updates.
    checked(&["-C", path, "checkout", "-b", "master", commit])?;
    checked(&[
        "-C",
        path,
        "branch",
        "--set-upstream-to=origin/master",
        "master",
    ])?;
    ensure!(
        expected.matches(Revision::full(checked(&inspect)?.trim())?)
            && checked(&["-C", path, "status", "--porcelain", "--untracked-files=all"])?.is_empty(),
        "Scoop checkout does not match its reviewed release"
    );
    studio_core::input::check_directory(&repo.join("bin"))?;
    studio_core::input::open_program_source(&repo.join("bin/scoop.ps1"))?;
    workspace.verify()?;
    user_directories(root, Path::new("apps/scoop"), Directories::Require)?;
    ensure_vacant(&current)?;
    process::check_running(cancel)?;
    studio_core::output::move_exclusive(&repo, &current)?;
    workspace.cleanup()?;
    Ok(())
}

fn ensure_vacant(path: &Path) -> Result<()> {
    match path.symlink_metadata() {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(error) => Err(error.into()),
        Ok(_) => anyhow::bail!("Existing Scoop directory requires review"),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::process::Command;

    #[test]
    fn real_git_stages_only_the_pinned_tag_and_keeps_the_update_branch() -> Result<()> {
        let test = Workspace::new("scoop-local-")?;
        let native = std::env::temp_dir().join(test.path().file_name().unwrap());
        let dir = native.as_path();
        assert_eq!(dir.canonicalize()?, test.path());
        let git = |args: &[&str]| -> Result<String> {
            let out = Command::new("git")
                .args(args)
                .current_dir(dir)
                .env("GIT_ALLOW_PROTOCOL", "file")
                .env("GIT_TERMINAL_PROMPT", "0")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .env("GIT_CONFIG_GLOBAL", dir.join("empty"))
                .env_remove("GIT_DIR")
                .env_remove("GIT_WORK_TREE")
                .env_remove("GIT_INDEX_FILE")
                .env_remove("GIT_CONFIG_COUNT")
                .env_remove("GIT_CONFIG_PARAMETERS")
                .env("GIT_AUTHOR_NAME", "Fixture")
                .env("GIT_COMMITTER_NAME", "Fixture")
                .env("GIT_AUTHOR_EMAIL", "fixture@example.invalid")
                .env("GIT_COMMITTER_EMAIL", "fixture@example.invalid")
                .output()?;
            ensure!(
                out.status.success(),
                "Fixture Git failed: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            Ok(String::from_utf8(out.stdout)?)
        };
        git(&["init", "--initial-branch=master", "--template=", "origin"])?;
        let source = dir.join("origin");
        let source_path = source.to_str().unwrap();
        fs::create_dir(source.join("bin"))?;
        let script = source.join("bin/scoop.ps1");
        fs::write(&script, b"fixture reviewed")?;
        git(&["-C", "origin", "add", "bin"])?;
        git(&["-C", "origin", "commit", "-m", "reviewed"])?;
        let commit = git(&["-C", "origin", "rev-parse", "HEAD"])?;
        git(&["-C", "origin", "tag", RELEASE])?;
        fs::write(&script, b"newer branch")?;
        git(&["-C", "origin", "commit", "-am", "newer"])?;
        let newer = git(&["-C", "origin", "rev-parse", "HEAD"])?;
        let cancel = AtomicBool::new(false);
        let root = dir.join("安装 root");
        let checkout = root.join("apps/scoop/current");
        assert!(stage(&root, source_path, newer.trim(), &cancel, git).is_err());
        assert!(!checkout.exists());
        assert_eq!(fs::read_dir(root.join("apps/scoop"))?.count(), 0);
        stage(&root, source_path, commit.trim(), &cancel, git)?;
        let selected = checkout.join("bin/scoop.ps1");
        assert_eq!(fs::read(&selected)?, b"fixture reviewed");
        assert_eq!(
            git(&[
                "-C",
                checkout.to_str().unwrap(),
                "rev-parse",
                "--abbrev-ref",
                "@{upstream}"
            ])?
            .trim(),
            "origin/master"
        );
        assert!(
            stage(&root, source_path, commit.trim(), &cancel, |_| panic!(
                "must not replace"
            ))
            .is_err()
        );
        assert_eq!(fs::read(&selected)?, b"fixture reviewed");
        let cancel = AtomicBool::new(true);
        let alt = dir.join("cancel");
        assert!(
            stage(&alt, source_path, commit.trim(), &cancel, |_| panic!(
                "already cancelled"
            ))
            .is_err()
        );
        assert!(!alt.exists());
        Ok(())
    }
}
