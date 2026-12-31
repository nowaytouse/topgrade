//! Cache boundaries used before project discovery and inventory reads.
use color_eyre::eyre::Result;
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
};

#[cfg(any(windows, target_os = "linux", target_os = "macos"))]
pub(crate) const MAX_DEPENDENCY_BYTES: u64 = 32 * 1024 * 1024;
const SKIP_DIRS: &[&str] = &[
    ".git",
    ".hg",
    ".svn",
    "node_modules",
    "target",
    ".venv",
    "venv",
    "__pycache__",
    ".tox",
    ".nox",
    ".pytest_cache",
    ".mypy_cache",
    "dist",
    "build",
    ".gradle",
    ".idea",
    ".vscode",
    "DerivedData",
    ".next",
    ".turbo",
    ".cache",
    ".dart_tool",
    "Pods",
];
/// A literal segment can deliberately name a build directory. Never
/// descend through an internal Git directory while expanding a pattern.
pub(crate) fn skip_directory(name: &std::ffi::OsStr, literal: bool) -> bool {
    SKIP_DIRS.iter().any(|item| {
        (!literal || *item == ".git")
            && if cfg!(windows) {
                name.eq_ignore_ascii_case(std::ffi::OsStr::new(item))
            } else {
                name == *item
            }
    })
}

/// Git's -z formats preserve spaces and newlines in the name. Truncated,
/// duplicated or ambiguous records cannot authorize a review or recovery.
#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
pub(crate) fn git_records(input: &str) -> Result<impl Iterator<Item = &str>> {
    color_eyre::eyre::ensure!(
        input.is_empty() || input.ends_with('\0'),
        "Incomplete Git file inventory"
    );
    Ok(input.split_terminator('\0'))
}

#[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
pub(crate) fn new_git_path<'a>(name: &'a str, seen: &mut std::collections::BTreeSet<&'a str>) -> bool {
    !name.contains(['\0', '\u{fffd}'])
        && (!cfg!(windows) || !name.contains(['\\', ':']))
        && name.split('/').all(|s| !matches!(s, "" | "." | ".."))
        && Path::new(name)
            .components()
            .all(|part| matches!(part, std::path::Component::Normal(_)))
        && seen.insert(name)
}

#[cfg(windows)]
fn default_uv_cache() -> Option<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("uv/cache"))
}

#[cfg(unix)]
fn default_uv_cache() -> Option<PathBuf> {
    std::env::var_os("XDG_CACHE_HOME")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("uv"))
        .or_else(|| std::env::home_dir().map(|home| home.join(".cache/uv")))
}

pub(crate) use crate::input::is_link as redirected;

#[cfg(target_os = "macos")]
fn open_tag(path: &Path) -> Result<fs::File> {
    crate::studio::open_file(path, false, u64::MAX)
}

#[cfg(not(target_os = "macos"))]
use crate::input::open_regular as open_tag;

// uv creates an empty .git in its sdist cache to stop Git discovery.
// A gitfile is also a valid worktree marker, so prune caches first.
pub(crate) struct CacheBoundary {
    uv: Option<PathBuf>,
    scratch: Option<PathBuf>,
}

impl CacheBoundary {
    pub(crate) fn configured(root: &Path) -> Result<Self> {
        let path = std::env::var_os("UV_CACHE_DIR")
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(default_uv_cache);
        Self::new(root, path, &std::env::temp_dir())
    }

    pub(crate) fn new(root: &Path, path: Option<PathBuf>, temp: &Path) -> Result<Self> {
        // uv runs in the project directory. Topgrade itself is in a temporary cwd.
        let uv = path
            .map(|path| root.join(path))
            .map(|path| match path.canonicalize() {
                Ok(actual) => Ok(actual),
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::path::absolute(path),
                Err(e) => Err(e),
            })
            .transpose()?;
        // Respect an explicit root inside a temporary directory. Only prune a
        // temporary directory nested under the scan, never folders named "tmp".
        let scratch = temp
            .canonicalize()
            .ok()
            .filter(|dir| dir != root && dir.starts_with(root));
        Ok(Self { uv, scratch })
    }

    pub(crate) fn excludes(&self, dir: &Path) -> Result<bool> {
        if self.uv.iter().chain(&self.scratch).any(|cache| dir.starts_with(cache)) {
            return Ok(true);
        }
        const TAG: &[u8; 43] = b"Signature: 8a477f597d28d172789f06886806bc55";
        let path = dir.join("CACHEDIR.TAG");
        match fs::symlink_metadata(&path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(false),
            Err(e) => return Err(e.into()),
            Ok(m) if redirected(&m) || !m.is_file() || m.len() < TAG.len() as u64 => return Ok(false),
            Ok(_) => {}
        }
        let mut prefix = [0; TAG.len()];
        open_tag(&path)?.read_exact(&mut prefix)?;
        Ok(&prefix == TAG)
    }

    /// Validate each parent once per inventory. Never follow a directory
    /// link to collect inputs from outside the chosen working tree.
    #[cfg(any(windows, target_os = "macos", target_os = "linux", test))]
    pub(crate) fn includes_tracked(
        &self,
        root: &Path,
        path: &Path,
        parents: &mut std::collections::BTreeMap<PathBuf, bool>,
    ) -> Result<bool> {
        color_eyre::eyre::ensure!(
            !path.as_os_str().is_empty() && path.components().all(|p| matches!(p, std::path::Component::Normal(_))),
            "Expected a relative tracked path"
        );
        let mut dir = root.to_path_buf();
        for component in path.parent().into_iter().flatten() {
            if skip_directory(component, false) {
                return Ok(false);
            }
            dir.push(component);
            let skip = if let Some(skip) = parents.get(&dir) {
                *skip
            } else {
                let skip = match fs::symlink_metadata(&dir) {
                    Ok(m) => !m.is_dir() || redirected(&m) || self.excludes(&dir)?,
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => true,
                    Err(e) => return Err(e.into()),
                };
                parents.insert(dir.clone(), skip);
                skip
            };
            if skip {
                return Ok(false);
            }
        }
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn git_paths_are_unique_relative_records_without_normalization() -> Result<()> {
        use std::collections::BTreeSet;
        let mut seen = BTreeSet::new();
        assert_eq!(git_records("")?.count(), 0);
        assert!(git_records("truncated").is_err());
        for name in git_records("module/空 格.rs\0a\nb\0last \0")? {
            assert!(new_git_path(name, &mut seen));
        }
        for invalid in [
            "",
            "a\nb",
            "last ",
            "/root",
            "..",
            "../a",
            "a//b",
            "a/./b",
            "a/",
            "x/\u{fffd}",
            "x\0y",
        ] {
            assert!(!new_git_path(invalid, &mut seen), "{invalid:?}");
        }
        assert_eq!(seen.len(), 3);
        Ok(())
    }

    #[test]
    fn reserved_generated_directories_distinguish_wildcard_and_literal_selection() {
        for dir in ["target", "node_modules", ".cache", "build", "DerivedData", "Pods"] {
            assert!(skip_directory(dir.as_ref(), false));
            assert!(!skip_directory(dir.as_ref(), true));
        }
        assert!(skip_directory(".git".as_ref(), true));
        assert_eq!(skip_directory(".GIT".as_ref(), false), cfg!(windows));
        for name in ["tmp", "target-support", "cache sibling", "src"] {
            assert!(!skip_directory(name.as_ref(), false));
        }
    }

    #[test]
    fn tracked_inputs_cannot_escape_or_reenter_a_cache() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        for name in ["tool store", "tagged", "tmp", "build"] {
            fs::create_dir(root.join(name))?;
        }
        fs::write(
            root.join("tagged/CACHEDIR.TAG"),
            b"Signature: 8a477f597d28d172789f06886806bc55",
        )?;
        let cache = CacheBoundary::new(&root, Some("tool store".into()), &root)?;
        let mut parents = std::collections::BTreeMap::new();
        let mut keep = |s: &str| cache.includes_tracked(&root, Path::new(s), &mut parents);
        assert!(keep("tmp/Cargo.toml")? && keep("Cargo.lock")?);
        for name in [
            "tool store/Cargo.lock",
            "tagged/a.rs",
            "tagged/b.rs",
            "missing/Cargo.lock",
            "build/Cargo.lock",
        ] {
            assert!(!keep(name)?);
        }
        assert!(keep("../outside").is_err());
        assert!(keep("").is_err());
        Ok(())
    }
}
