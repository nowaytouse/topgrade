use super::{env_path, field, legacy, output, scoop_root, sha};
use crate::execution_context::RunType;
use crate::maintenance::python::{ahead, catalog, command};
use color_eyre::eyre::{Result, ensure};
use regex::Regex;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use studio_core::input::SelectedFile;
use windows_registry::CURRENT_USER;

pub(super) fn optional<T>(v: windows_registry::Result<T>) -> Result<Option<T>> {
    match v {
        Ok(t) => Ok(Some(t)),
        Err(e) if matches!(e.code().0 as u32, 0x80070002 | 0x80070003) => Ok(None),
        Err(e) => Err(e.into()),
    }
}
pub(super) fn probe(mode: RunType, path: &Path) -> Result<Value> {
    let script = "import json,sys,ssl,sqlite3,venv,tomllib;print(json.dumps(dict(version=sys.version.split()[0],minor='%d.%d'%sys.version_info[:2],executable=sys.executable,bits=64 if sys.maxsize>2**32 else 32,ssl=ssl.OPENSSL_VERSION,sqlite=sqlite3.sqlite_version)))";
    crate::strict_json::parse(output(mode.execute(path).args(["-I", "-S", "-B", "-c", script]))?.as_bytes())
}
struct Managed {
    mode: RunType,
    uv: PathBuf,
    exe: PathBuf,
    root: PathBuf,
}
impl Managed {
    fn new(mode: RunType) -> Result<Self> {
        let scoop = scoop_root()?;
        let dir = |key, subpath| {
            if env::var_os(key).is_some() {
                env_path(key)
            } else {
                Ok(scoop.join(subpath))
            }
        };
        Ok(Self {
            mode,
            // Use the same manager as the uv step. A second Scoop copy can lag its catalog.
            uv: crate::maintenance::dependencies::find_tool("uv")?
                .unwrap_or_else(|| scoop.join("apps/uv/current/uv.exe")),
            exe: dir("UV_PYTHON_BIN_DIR", "persist/uv/python/shims")?.join("python.exe"),
            root: dir("UV_PYTHON_INSTALL_DIR", "persist/uv/python/versions")?,
        })
    }
    fn runtime(&self) -> Result<Value> {
        let runtime = probe(self.mode, &self.exe)?;
        let version = field(&runtime, "version")?;
        ensure!(
            Regex::new(r"^3\.\d+\.\d+(?:(?:a|b|rc)\d+)?$")?.is_match(version) && runtime["bits"] == 64,
            "Unexpected managed Python version or architecture"
        );
        let expected = self
            .root
            .join(format!("cpython-{version}-windows-x86_64-none/python.exe"));
        let actual = fs::canonicalize(field(&runtime, "executable")?)?;
        ensure!(
            actual.starts_with(fs::canonicalize(&self.root)?) && actual == fs::canonicalize(expected)?,
            "Runtime resolves outside the exact managed Python installation"
        );
        Ok(runtime)
    }
    fn install(&self, uv: &SelectedFile, version: &str) -> Result<()> {
        // A reviewed official catalog must not authorize installation from a custom mirror.
        ensure!(
            [
                "UV_PYTHON_DOWNLOADS_JSON_URL",
                "UV_PYTHON_INSTALL_MIRROR",
                "UV_INSECURE_HOST"
            ]
            .iter()
            .all(|name| env::var_os(name).is_none()),
            "Custom Python catalogs, mirrors or insecure hosts require manual review"
        );
        crate::ctrlc::check()?;
        uv.check(&self.uv)?;
        output(command(self.mode, uv).args([
            "python",
            "install",
            version,
            "--default",
            "--preview-features",
            "python-install-default",
            "--no-progress",
            "--no-config",
        ]))?;
        uv.check(&self.uv)?;
        crate::ctrlc::check()?;
        Ok(())
    }
    fn registered(&self, version: &str) -> Result<bool> {
        let Some(key) = optional(CURRENT_USER.open(format!(r"Software\Python\Astral\CPython{version}")))? else {
            return Ok(false);
        };
        if let Some(install) = optional(key.open("InstallPath"))?
            && let Some(path) = optional(install.get_string("ExecutablePath"))?
        {
            let expected = self
                .root
                .join(format!("cpython-{version}-windows-x86_64-none/python.exe"));
            ensure!(
                fs::canonicalize(&path)? == fs::canonicalize(expected)?,
                "Astral registration belongs to a different installation"
            );
            return Ok(optional(key.get_string("Version"))?.as_deref() == Some(version)
                && optional(key.get_string("SysArchitecture"))?.as_deref() == Some("64bit"));
        }
        Ok(false)
    }
}
pub(super) fn launcher(root: &Path, mode: RunType, check: bool) -> Result<Value> {
    let m = Managed::new(mode)?;
    let package = scoop_root()?.join("apps/python-beta");
    let legacy = if package.join("current/python.exe").try_exists()? {
        Some(legacy::maintain(root, mode, &package, check)?)
    } else {
        None
    };
    if !m.exe.try_exists()? {
        ensure!(legacy.is_some(), "No managed Python installation found");
        return Ok(json!({"status":"Healthy","legacy":legacy}));
    }
    let runtime = m.runtime()?;
    let version = field(&runtime, "version")?;
    if !m.registered(version)? {
        ensure!(!check, "Astral Python registration requires maintenance");
        let uv = SelectedFile::program(&m.uv)?;
        m.install(&uv, version)?;
        ensure!(
            m.registered(version)? && m.runtime()? == runtime,
            "Astral Python registration repair failed verification"
        );
    }
    Ok(json!({"status":"Healthy","runtime":runtime,"legacy":legacy}))
}
pub(super) fn preview(root: &Path, mode: RunType, check: bool) -> Result<Value> {
    ensure!(
        cfg!(target_arch = "x86_64"),
        "This managed launcher requires Windows x64"
    );
    let m = Managed::new(mode)?;
    let uv = SelectedFile::program(&m.uv)?;
    let target = catalog(mode, &uv, &m.uv)?;
    let manager = &target.manager;
    let version = target.version.as_str();
    let previous = if m.exe.try_exists()? { Some(m.runtime()?) } else { None };
    if let Some(installed) = previous.as_ref().and_then(|v| v["version"].as_str())
        && ahead(installed, version)?
    {
        let registration = launcher(root, mode, true)?;
        println!("{manager}: retained verified CPython {installed} (catalog lists {version})");
        return Ok(
            json!({"status":"AheadOfCatalog","manager":manager,"selected_version":installed,"catalog_version":version,"runtime":previous,"launcher":registration}),
        );
    }
    let pending = previous.as_ref().is_none_or(|v| v["version"] != version);
    if check && pending {
        return Ok(
            json!({"status":"UpdateAvailable","selected_version":version,"previous":previous,"manager":manager,"source":target.source,"key":target.key}),
        );
    }
    if !check {
        let registered = m.registered(version)?;
        if pending || !registered {
            target.install_if_unchanged(
                || catalog(mode, &uv, &m.uv),
                || {
                    let now = if m.exe.try_exists()? { Some(m.runtime()?) } else { None };
                    Ok(previous == now && m.registered(version)? == registered)
                },
                |pin| m.install(&uv, pin),
            )?;
        }
    }
    let runtime = m.runtime()?;
    ensure!(
        runtime["version"] == version,
        "uv default runtime differs from selected preview"
    );
    let registration = launcher(root, mode, true)?;
    println!("{manager}: CPython {version} (x64)");
    Ok(
        json!({"status":"Current","manager":manager,"source":target.source,"key":target.key,"selected_version":version,"runtime":runtime,"executable_sha256":sha(Path::new(field(&runtime,"executable")?))?,"launcher":registration}),
    )
}
