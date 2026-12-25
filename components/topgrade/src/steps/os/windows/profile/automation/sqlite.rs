//! Isolated SQLite CLI and Python DLL. Only binaries built and tested together can be promoted.
use super::super::sha;
use super::*;
use crate::command::CommandExt;

const REPO: &str = "https://github.com/sqlite/sqlite.git";
const TEST: &str =
    "CREATE TABLE t(x); INSERT INTO t VALUES(1); SELECT x FROM t; PRAGMA quick_check; SELECT sqlite_source_id();";
const PY: &str = r#"import ctypes,sys
dll=ctypes.WinDLL(sys.argv[1])
import sqlite3
db=sqlite3.connect(':memory:')
db.executescript('CREATE TABLE t(x); INSERT INTO t VALUES(1);')
assert db.execute('select x from t').fetchone()==(1,)
assert db.execute('pragma quick_check').fetchone()==('ok',)
print(db.execute('select sqlite_source_id()').fetchone()[0])"#;

fn identity(text: &str, id: &str) -> bool {
    let lines: Vec<_> = text.lines().collect();
    id.len() == 64
        && id.bytes().all(|c| c.is_ascii_hexdigit())
        && lines.len() == 3
        && lines[..2] == ["1", "ok"]
        && lines[2].split_whitespace().last() == Some(id)
}
fn verify(ctx: &ExecutionContext, bin: &Path) -> Result<Value> {
    let receipt = read_json(&bin.join("build.json"))?;
    let cli = bin.join("sqlite3.exe");
    let dll = bin.join("sqlite3.dll");
    ensure!(
        sha(&cli)? == field(&receipt, "cli")? && sha(&dll)? == field(&receipt, "dll")?,
        "SQLite checksum mismatch"
    );
    let check = output(ctx.execute(cli).args(["-init", "NUL", ":memory:", TEST]))?;
    let py = output(ctx.execute(require("python")?).args(["-I", "-B", "-c", PY]).arg(dll))?;
    ensure!(
        identity(&check, field(&receipt, "source")?) && check.lines().last() == Some(py.as_str()),
        "SQLite CLI and Python source verification failed"
    );
    Ok(receipt)
}
pub(super) fn run(ctx: &ExecutionContext, settings: &Settings, check: bool) -> Result<Value> {
    let base = settings
        .sqlite
        .as_ref()
        .ok_or_else(|| color_eyre::eyre::eyre!("Specify sqlite in windows-maintenance.toml"))?;
    ensure!(base.is_absolute(), "Expected absolute SQLite installation directory");
    let active = base.join("bin");
    let current = if active.try_exists()? {
        Some(verify(ctx, &active)?)
    } else {
        None
    };
    let git = require("git")?;
    let upstream = output(
        ctx.execute(&git)
            .args(["ls-remote", "--exit-code", REPO, "refs/heads/master"])
            .env("GIT_TERMINAL_PROMPT", "0"),
    )?;
    let (commit, branch) = upstream
        .split_once('\t')
        .ok_or_else(|| color_eyre::eyre::eyre!("Missing SQLite commit"))?;
    ensure!(
        branch == "refs/heads/master" && commit.len() == 40 && commit.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid SQLite commit"
    );
    if current.as_ref().is_some_and(|v| v["commit"] == commit) {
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
    let tmp = tempfile::tempdir_in(base)?;
    let root = tmp.path();
    let source = root.join("source");
    ctx.execute(&git)
        .env("GIT_TERMINAL_PROMPT", "0")
        .args([
            "clone",
            "-c",
            "core.autocrlf=false",
            "--depth",
            "1",
            "--branch",
            "master",
            REPO,
        ])
        .arg(&source)
        .status_checked()?;
    ensure!(
        output(ctx.execute(&git).current_dir(&source).args(["rev-parse", "HEAD"]))? == commit,
        "SQLite upstream changed during fetch"
    );
    let id = fs::read_to_string(source.join("manifest.uuid"))?;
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
    for file in ["sqlite3.exe", "sqlite3.dll"] {
        fs::copy(work.join(file), stage.join(file))?;
    }
    write_report(
        &stage.join("build.json"),
        &json!({"commit":commit,"source":id.trim(),"cli":sha(&stage.join("sqlite3.exe"))?,"dll":sha(&stage.join("sqlite3.dll"))?}),
    )?;
    verify(ctx, &stage)?;
    let backup = base.join("previous");
    if current.is_some() {
        if backup.try_exists()? {
            verify(ctx, &backup)?;
            fs::rename(&backup, root.join("retired"))?;
        }
        fs::rename(&active, &backup)?;
    }
    if let Err(err) = fs::rename(&stage, &active) {
        if current.is_some() {
            fs::rename(&backup, &active)?;
        }
        return Err(err.into());
    }
    match verify(ctx, &active) {
        Ok(build) => Ok(json!({"summary":format!("Updated SQLite CLI and Python: {commit}"),"build":build})),
        Err(err) => {
            fs::rename(&active, base.join(format!("failed-{commit}")))?;
            if current.is_some() {
                fs::rename(backup, active)?;
            }
            Err(err)
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reject_modified_source_and_failed_integrity() {
        let id = "1".repeat(64);
        assert!(identity(&format!("1\r\nok\r\ndate {id}"), &id));
        assert!(!identity(&format!("1\nok\ndate {id}alt1"), &id));
        assert!(!identity(&format!("1\nerror\ndate {id}"), &id));
    }
}
