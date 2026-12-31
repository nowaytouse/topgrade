//! SQLite trunk updates for the managed macOS profile.
mod cli_transaction;
mod python;

use super::{account_home, check_dir, command, exists, is_hex, open_file, tool_command, user_only};
use crate::{
    command::CommandExt as _,
    executor::Executor,
    maintenance::sqlite::{
        source::{self, OFFICIAL},
        verify_cli,
    },
};
use color_eyre::eyre::{Context, Result, ensure};
use std::{
    fs::File,
    os::unix::fs::PermissionsExt,
    path::{Path, PathBuf},
    process::Command,
    sync::OnceLock,
};

const SOURCE: &str = "Developer/sqlite-git";
const BIN: &str = ".local/bin/sqlite3-trunk";
const STATE: &str = ".local/state/sqlite-trunk";
const FILE_LIMIT: u64 = 128 * 1024 * 1024;
static SYNCED: OnceLock<String> = OnceLock::new();

pub(super) fn run(python: bool) -> Result<()> {
    user_only()?;
    let home = account_home()?;
    let state = owned_directories(&home, Path::new(STATE), true)?;
    let bin_dir = owned_directories(&home, Path::new(".local/bin"), true)?;
    let lock_path = state.join("update.lock");
    let _lock = studio_core::locking::lock_empty(&lock_path).wrap_err("Cannot acquire the SQLite trunk update lock")?;
    cli_transaction::recover(&state, &bin_dir.join("sqlite3-trunk"))?;
    if python {
        python::run(&home, &state)?;
    } else {
        ensure_cli(&home, &state)?;
    }
    Ok(())
}

use crate::input::owned_directories;

fn read_small(path: &Path, limit: u64) -> Result<Vec<u8>> {
    crate::studio::read_owned(path, false, limit).wrap_err("SQLite state exceeds its limit or could not be read")
}

fn git(source: &Path) -> Result<Command> {
    let mut git = tool_command(Path::new("/usr/bin/git"))?;
    source::configure(&mut git, source);
    Ok(git)
}

fn git_text(source: &Path, args: &[&str]) -> Result<String> {
    Ok(git(source)?.args(args).output_checked_utf8()?.stdout.trim().to_owned())
}

fn clean_source(source: &Path) -> Result<()> {
    source::clean(|args| git_text(source, args))
}

fn checkout_fossil(dir: &Path, revision: &str) -> Result<String> {
    let manifest = read_small(&dir.join("manifest.uuid"), 128)?;
    source::check(revision, &manifest, |args| git_text(dir, args))
}

struct Source {
    dir: PathBuf,
    revision: String,
    fossil: String,
}

impl Source {
    fn check(&self) -> Result<()> {
        ensure!(
            checkout_fossil(&self.dir, &self.revision)? == self.fossil,
            "SQLite source changed during the update"
        );
        Ok(())
    }

    fn resolve(home: &Path) -> Result<Self> {
        let dir = owned_directories(home, Path::new(SOURCE), false)?;
        check_dir(&dir.join(".git"), false)?;
        clean_source(&dir)?;
        let revision = if let Some(revision) = SYNCED.get() {
            ensure!(
                git_text(&dir, &["rev-parse", "HEAD"])? == *revision,
                "SQLite source changed since this Topgrade run first verified it"
            );
            revision.clone()
        } else {
            git(&dir)?
                .args([
                    "fetch",
                    "--no-tags",
                    "--no-recurse-submodules",
                    OFFICIAL,
                    "refs/heads/master",
                ])
                .status_checked()?;
            let revision = git_text(&dir, &["rev-parse", "--verify", "FETCH_HEAD^{commit}"])?;
            ensure!(is_hex(&revision, 40), "Invalid SQLite Git revision");
            clean_source(&dir)?;
            git(&dir)?
                .args(["merge-base", "--is-ancestor", "HEAD", &revision])
                .status_checked()
                .wrap_err("SQLite master cannot fast-forward to the official revision")?;
            git(&dir)?.args(["merge", "--ff-only", &revision]).status_checked()?;
            clean_source(&dir)?;
            ensure!(
                git_text(&dir, &["rev-parse", "HEAD"])? == revision,
                "SQLite source revision drifted"
            );
            revision
        };
        let fossil = checkout_fossil(&dir, &revision)?;
        Ok(Self { dir, revision, fossil })
    }

    fn build(&self, work: &Path, target: &str) -> Result<()> {
        self.check()?;
        let configure = self.dir.join("configure");
        let file = open_file(&configure, false, FILE_LIMIT)?;
        ensure!(
            file.metadata()?.permissions().mode() & 0o111 != 0,
            "SQLite configure is not executable"
        );
        tool_command(&configure)?
            .arg("--enable-all")
            .current_dir(work)
            .status_checked()?;
        let jobs = std::thread::available_parallelism().map_or(4, std::num::NonZero::get);
        tool_command(Path::new("/usr/bin/make"))?
            .arg(format!("-j{jobs}"))
            .arg(target)
            .current_dir(work)
            .status_checked()?;
        self.check()
    }
}

fn cli_source_id(binary: &Path, fossil: &str) -> Result<String> {
    let file = open_file(binary, false, FILE_LIMIT)?;
    ensure!(
        file.metadata()?.permissions().mode() & 0o111 != 0,
        "SQLite CLI is not executable"
    );
    verify_cli(Executor::Wet(command(binary)), Some(fossil))
}

fn ensure_cli(home: &Path, state: &Path) -> Result<(Source, String)> {
    let binary = home.join(BIN);
    let receipt = state.join("revision");
    let source = Source::resolve(home)?;
    let expected = format!("{}\n", source.revision);
    let source_id = if exists(&receipt)? && read_small(&receipt, 128)? == expected.as_bytes() && exists(&binary)? {
        let source_id = cli_source_id(&binary, &source.fossil)?;
        println!("SQLite trunk is current and verified: {}", source.revision);
        source_id
    } else {
        println!("Building SQLite trunk: {}", source.revision);
        let work = tempfile::Builder::new()
            .prefix(".sqlite-build.")
            .tempdir_in(home.join("Developer"))?;
        source.build(work.path(), "sqlite3")?;
        let candidate = work.path().join("sqlite3");
        let source_id = cli_source_id(&candidate, &source.fossil)?;
        cli_transaction::install(state, &binary, &candidate, expected.as_bytes(), || {
            ensure!(
                cli_source_id(&binary, &source.fossil)? == source_id,
                "Installed SQLite source differs from the candidate"
            );
            ensure!(
                read_small(&receipt, 128)? == expected.as_bytes(),
                "SQLite revision receipt failed readback"
            );
            source.check()
        })?;
        println!("SQLite trunk installed and verified: {}", source.revision);
        source_id
    };
    let _ = SYNCED.set(source.revision.clone());
    Ok((source, source_id))
}

fn sync_dir(path: &Path) -> Result<()> {
    File::open(path)?.sync_all()?;
    Ok(())
}

#[cfg(test)]
#[test]
fn source_guard_rejects_drift_dirty_worktree_and_unapproved_origin() {
    let repo = tempfile::tempdir().unwrap();
    let dir = repo.path();
    git(dir)
        .unwrap()
        .args(["init", "-q", "-b", "master"])
        .status_checked()
        .unwrap();
    git(dir)
        .unwrap()
        .args(["remote", "add", "origin", OFFICIAL])
        .status_checked()
        .unwrap();
    clean_source(dir).unwrap();
    std::fs::write(dir.join("dirty"), "user changes").unwrap();
    assert!(
        clean_source(dir)
            .unwrap_err()
            .to_string()
            .contains("local modifications")
    );
    std::fs::remove_file(dir.join("dirty")).unwrap();
    git(dir)
        .unwrap()
        .args(["symbolic-ref", "HEAD", "refs/heads/other"])
        .status_checked()
        .unwrap();
    assert!(clean_source(dir).unwrap_err().to_string().contains("not on master"));
    git(dir)
        .unwrap()
        .args(["symbolic-ref", "HEAD", "refs/heads/master"])
        .status_checked()
        .unwrap();
    git(dir)
        .unwrap()
        .args(["remote", "set-url", "origin", "https://example.invalid/sqlite.git"])
        .status_checked()
        .unwrap();
    assert!(clean_source(dir).unwrap_err().to_string().contains("approved HTTPS"));
}
