//! Isolated SQLite CLI and Python DLL. Only binaries built and tested together can be promoted.
use super::*;
use crate::{
    command::CommandExt,
    executor::Executor,
    input::{check_dir, exists, open_regular, read_regular, sha256},
    maintenance::{
        sqlite::{
            source::{self, OFFICIAL},
            verify_cli,
        },
        state::move_exclusive,
    },
    revision::Revision,
};

const PY: &str = r#"import ctypes,sys
dll=ctypes.WinDLL(sys.argv[1])
import sqlite3
db=sqlite3.connect(':memory:')
db.executescript('CREATE TABLE t(x); INSERT INTO t VALUES(1);')
if db.execute('select x from t').fetchone()!=(1,): raise SystemExit(1)
if db.execute('pragma quick_check').fetchone()!=('ok',): raise SystemExit(1)
print(db.execute('select sqlite_source_id()').fetchone()[0])"#;

fn checkout(mut git: impl FnMut() -> Executor, source: &Path, commit: &str) -> Result<String> {
    let manifest = read_regular(&source.join("manifest.uuid"), 128)?;
    source::check(commit, &manifest, |args| output(git().current_dir(source).args(args)))
}

// Keep both read handles alive across the probes to deny replacement.
fn verify(ctx: &ExecutionContext, bin: &Path, expected: Option<&Value>) -> Result<Value> {
    check_dir(bin, false)?;
    let receipt = read_json(&bin.join("build.json"))?;
    ensure!(
        expected.is_none_or(|pin| pin == &receipt),
        "SQLite receipt differs from the selected build"
    );
    let revision = field(&receipt, "commit")?;
    ensure!(revision.len() == 40, "Invalid SQLite receipt revision");
    Revision::full(revision)?;
    let cli = bin.join("sqlite3.exe");
    let dll = bin.join("sqlite3.dll");
    let cli_file = open_regular(&cli)?;
    let dll_file = open_regular(&dll)?;
    ensure!(
        sha256(cli_file.try_clone()?)? == field(&receipt, "cli")?
            && sha256(dll_file.try_clone()?)? == field(&receipt, "dll")?,
        "SQLite checksum mismatch"
    );
    let check = verify_cli(ctx.execute(cli), Some(field(&receipt, "source")?))?;
    let py = ctx
        .execute(require("python")?)
        .args(["-I", "-B", "-c", PY])
        .arg(dll)
        .output_checked()?;
    crate::ctrlc::check()?;
    ensure!(
        py.stderr.is_empty() && std::str::from_utf8(&py.stdout)?.lines().eq([check.as_str()]),
        "SQLite CLI and Python source verification failed"
    );
    ensure!(
        read_json(&bin.join("build.json"))? == receipt,
        "SQLite receipt changed during verification"
    );
    Ok(receipt)
}

pub(super) fn run(ctx: &ExecutionContext, settings: &Settings, check: bool) -> Result<Value> {
    let base = settings
        .sqlite
        .as_ref()
        .ok_or_else(|| color_eyre::eyre::eyre!("Specify sqlite in windows-maintenance.toml"))?;
    ensure!(base.is_absolute(), "Expected absolute SQLite installation directory");
    if exists(base)? {
        check_dir(base, false)?;
        ready(base)?;
    }
    let active = base.join("bin");
    let current = if exists(&active)? {
        Some(verify(ctx, &active, None)?)
    } else {
        None
    };
    let program = require("git")?;
    let refs = studio_core::output::Workspace::new("topgrade-sqlite-refs-")?;
    let git = || {
        let mut git = ctx.execute(&program);
        if let Executor::Wet(raw) | Executor::Damp(raw) = &mut git {
            source::configure(raw, refs.path());
            raw.env("HOME", refs.path())
                .env("USERPROFILE", refs.path())
                .env("XDG_CONFIG_HOME", refs.path());
        }
        git.args(["-c", "core.autocrlf=false"]);
        git
    };
    ensure!(
        output(git().args(["ls-remote", "--get-url", OFFICIAL]))? == OFFICIAL,
        "SQLite source origin is not the approved HTTPS mirror"
    );
    let upstream = output(git().args(["ls-remote", "--exit-code", OFFICIAL, "refs/heads/master"]))?;
    refs.verify()?;
    let (commit, branch) = upstream
        .split_once('\t')
        .ok_or_else(|| color_eyre::eyre::eyre!("Missing SQLite commit"))?;
    ensure!(
        branch == "refs/heads/master" && commit.len() == 40 && Revision::full(commit).is_ok(),
        "Invalid SQLite commit"
    );
    if current.as_ref().is_some_and(|v| v["commit"] == commit) {
        crate::summary::verified("SQLite (managed build)", commit, commit);
        return Ok(json!({"summary":format!("SQLite CLI and Python current: {commit}"),"build":current}));
    }
    if check {
        return Ok(json!({"summary":format!("SQLite update available: {commit}"),"build":current}));
    }
    let vs = settings
        .vcvars
        .as_ref()
        .ok_or_else(|| color_eyre::eyre::eyre!("Specify vcvars64.bat in windows-maintenance.toml"))?;
    ensure!(
        vs.is_absolute() && vs.is_file() && vs.ends_with("vcvars64.bat"),
        "Missing Visual Studio toolchain"
    );
    fs::create_dir_all(base)?;
    check_dir(base, false)?;
    let tmp = tempfile::tempdir_in(base)?;
    let root = tmp.path();
    let source = root.join("source");
    crate::ctrlc::check()?;
    // Fetch the exact advertisement once even if master moves during this run.
    git()
        .args(["init", "--template=", "-b", "master"])
        .arg(&source)
        .status_checked()?;
    for args in [
        &["remote", "add", "origin", OFFICIAL][..],
        &[
            "fetch",
            "--depth=1",
            "--no-tags",
            "--no-recurse-submodules",
            OFFICIAL,
            commit,
        ],
        &["checkout", "--no-recurse-submodules", "-B", "master", commit],
    ] {
        crate::ctrlc::check()?;
        git().current_dir(&source).args(args).status_checked()?;
    }
    let id = checkout(git, &source, commit)?;
    crate::ctrlc::check()?;
    let work = root.join("work");
    let stage = root.join("bin");
    fs::create_dir(&work)?;
    fs::create_dir(&stage)?;
    fs::write(
        work.join("build.cmd"),
        "@echo off\r\ncall \"%TG_VCVARS%\" || exit /b 1\r\nnmake /nologo /F ..\\source\\Makefile.msc TOP=..\\source sqlite3.exe sqlite3.dll\r\nexit /b %errorlevel%\r\n",
    )?;
    output(
        ctx.execute(env_path("SystemRoot")?.join("System32").join("cmd.exe"))
            .current_dir(&work)
            .env("TG_VCVARS", vs)
            .args(["/d", "/c", "build.cmd"]),
    )?;
    crate::ctrlc::check()?;
    ensure!(
        checkout(git, &source, commit)? == id,
        "SQLite source changed during the build"
    );
    for file in ["sqlite3.exe", "sqlite3.dll"] {
        fs::copy(work.join(file), stage.join(file))?;
    }
    let candidate = json!({
        "commit":commit,"source":id,
        "cli":sha256(open_regular(&stage.join("sqlite3.exe"))?)?,
        "dll":sha256(open_regular(&stage.join("sqlite3.dll"))?)?
    });
    write_report(&stage.join("build.json"), &candidate)?;
    verify(ctx, &stage, Some(&candidate))?;
    crate::ctrlc::check()?;
    let build = promote(base, &stage, current.as_ref(), &candidate, |bin, pin| {
        verify(ctx, bin, pin)
    })?;
    // The managed CLI and DLL were checked by absolute path. This says
    // nothing about another sqlite3 that might appear earlier on PATH.
    if let Some(before) = &current {
        crate::summary::verified(
            "SQLite (managed build)",
            field(before, "commit")?,
            field(&build, "commit")?,
        );
    }
    Ok(json!({"summary":format!("Updated SQLite CLI and Python: {commit}"),"build":build}))
}

fn ready(base: &Path) -> Result<()> {
    let pending = base.join(".sqlite-pending");
    ensure!(
        !exists(&pending)?,
        "Review interrupted SQLite replacement at {}",
        pending.display()
    );
    Ok(())
}

// Windows cannot exchange two directories atomically. Keep the saved tree
// outside the disposable build directory until readback and rotation finish.
fn promote(
    base: &Path,
    stage: &Path,
    current: Option<&Value>,
    candidate: &Value,
    mut inspect: impl FnMut(&Path, Option<&Value>) -> Result<Value>,
) -> Result<Value> {
    ready(base)?;
    let active = base.join("bin");
    let saved = base.join(".sqlite-pending");
    let previous = base.join("previous");
    let backup = |dir: &Path, receipt: Value| -> Result<Value> {
        for item in fs::read_dir(dir)? {
            let item = item?;
            ensure!(
                item.file_type()?.is_file()
                    && matches!(
                        item.file_name().to_str(),
                        Some("build.json" | "sqlite3.exe" | "sqlite3.dll")
                    ),
                "Review additional files in the previous SQLite installation"
            );
        }
        Ok(receipt)
    };
    let before = if current.is_some() && exists(&previous)? {
        Some(backup(&previous, inspect(&previous, None)?)?)
    } else {
        None
    };
    let failure = tempfile::Builder::new().prefix("failed-sqlite-").tempdir_in(base)?;
    if let Some(original) = current {
        ensure!(
            &inspect(&active, Some(original))? == original,
            "Active SQLite changed during the build"
        );
        crate::ctrlc::check()?;
        move_exclusive(&active, &saved)?;
    } else {
        crate::ctrlc::check()?;
    }
    if let Err(error) = move_exclusive(stage, &active) {
        if current.is_some() {
            move_exclusive(&saved, &active)?;
        }
        return Err(error);
    }
    let verified = inspect(&active, Some(candidate)).and_then(|build| {
        ensure!(&build == candidate, "Installed SQLite differs from the staged build");
        Ok(build)
    });
    let build = match verified {
        Ok(build) => build,
        Err(error) => {
            let failed = failure.keep();
            move_exclusive(&active, &failed.join("bin"))?;
            if current.is_some() {
                move_exclusive(&saved, &active)?;
            }
            return Err(error.wrap_err(format!("Unverified SQLite retained at {}", failed.display())));
        }
    };
    if current.is_some() {
        if let Some(original) = before {
            // The retirement directory is not disposable until the former
            // backup is positively identified in its new location.
            let retired = tempfile::Builder::new().prefix(".sqlite-retired-").tempdir_in(base)?;
            let old = retired.path().join("bin");
            move_exclusive(&previous, &old)?;
            if !inspect(&old, Some(&original))
                .and_then(|receipt| backup(&old, receipt))
                .is_ok_and(|value| value == original)
            {
                let path = retired.keep();
                bail!("SQLite backup changed during replacement. Review {}", path.display());
            }
            retired.close()?;
        }
        move_exclusive(&saved, &previous)?;
    }
    Ok(build)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activation_rotates_only_verified_trees_and_preserves_evidence() -> Result<()> {
        for case in [
            "ok",
            "active-drift",
            "candidate-drift",
            "probe-error",
            "occupied",
            "extra",
            "backup-drift",
            "interrupted",
            "no-stage",
        ] {
            let dir = tempfile::tempdir()?;
            let base = dir.path();
            let stage = base.join("build");
            let active = base.join("bin");
            let previous = base.join("previous");
            let pending = base.join(".sqlite-pending");
            let set = |dir: &Path, id: &str| -> Result<()> {
                fs::create_dir_all(dir)?;
                fs::write(dir.join("build.json"), serde_json::to_vec(&json!(id))?)?;
                Ok(())
            };
            let load = |dir: &Path| read_json(&dir.join("build.json"));
            set(&active, if case == "active-drift" { "external" } else { "old" })?;
            set(&previous, "older")?;
            if case != "no-stage" {
                set(&stage, if case == "candidate-drift" { "other" } else { "new" })?;
            }
            if case == "interrupted" {
                set(&pending, "recover")?;
            }
            if case == "extra" {
                fs::write(previous.join("private.txt"), "unmanaged")?;
            }
            let current = (case != "occupied").then(|| json!("old"));
            let promoted = promote(base, &stage, current.as_ref(), &json!("new"), |dir, expected| {
                ensure!(
                    expected.is_none_or(|value| load(dir).is_ok_and(|v| &v == value)),
                    "unexpected receipt"
                );
                let result = load(dir)?;
                if dir == active && result == "new" {
                    if case == "probe-error" {
                        bail!("Failed probe");
                    }
                    if case == "backup-drift" {
                        set(&previous, "changed")?;
                    }
                }
                Ok(result)
            });
            if case == "ok" {
                assert_eq!(promoted?, json!("new"));
                assert_eq!(load(&active)?, "new");
                assert_eq!(load(&previous)?, "old");
                assert!(!exists(&pending)?);
            } else {
                assert!(promoted.is_err(), "{case}");
                match case {
                    "interrupted" => assert_eq!(load(&pending)?, "recover"),
                    "active-drift" => assert_eq!(load(&active)?, "external"),
                    "backup-drift" => {
                        assert_eq!(load(&active)?, "new");
                        assert_eq!(load(&pending)?, "old");
                        assert!(ready(base).is_err());
                        assert!(fs::read_dir(base)?.flatten().any(|item| {
                            item.file_name().to_string_lossy().starts_with(".sqlite-retired-")
                                && load(&item.path().join("bin")).is_ok_and(|value| value == "changed")
                        }));
                    }
                    _ => {
                        assert_eq!(load(&active)?, "old");
                        assert_eq!(load(&previous)?, "older");
                        assert!(!exists(&pending)?);
                        if case == "extra" {
                            assert_eq!(fs::read(previous.join("private.txt"))?, b"unmanaged");
                        }
                        if matches!(case, "probe-error" | "candidate-drift") {
                            assert!(fs::read_dir(base)?.flatten().any(|item| {
                                item.file_name().to_string_lossy().starts_with("failed-sqlite-")
                                    && item.path().join("bin/build.json").is_file()
                            }));
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
