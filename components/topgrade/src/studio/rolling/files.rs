use std::{
    collections::{BTreeMap, BTreeSet},
    fs::{self, DirBuilder, File},
    io::Write,
    os::unix::fs::{DirBuilderExt, MetadataExt},
    path::{Path, PathBuf},
};

use color_eyre::eyre::{Context, ContextCompat, Result, bail, ensure};
use serde::Serialize;
use sha2::{Digest, Sha256};

use super::process;
use crate::project_cache::CacheBoundary;

use crate::maintenance::dependencies::{GIT_HEAD, GIT_INSPECT, GIT_STATUS, watched};
pub(super) use crate::maintenance::dependencies::{dockerfile, gradle_source, name};
use crate::project_cache::{MAX_DEPENDENCY_BYTES, git_records, new_git_path, skip_directory};

impl CacheBoundary {
    // Test the directory before opening it. Both Git discovery and
    // before/after snapshots must use the same boundary.
    fn scan(&self, root: &Path, mode: Inventory) -> Result<Vec<PathBuf>> {
        let mut pending = vec![(root.to_owned(), 0)];
        let mut found = Vec::new();
        while let Some((dir, depth)) = pending.pop() {
            if self.excludes(&dir)? {
                continue;
            }
            if let Inventory::Repositories(max_depth) = mode {
                let marker = dir.join(".git");
                match fs::symlink_metadata(&marker) {
                    Ok(meta) => {
                        ensure!(
                            meta.is_file() || meta.is_dir(),
                            "Invalid Git marker: {}",
                            marker.display()
                        );
                        found.push(dir);
                        continue;
                    }
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                    Err(e) => return Err(e.into()),
                }
                if depth == max_depth {
                    continue;
                }
            }
            for entry in fs::read_dir(&dir)? {
                let entry = entry?;
                if entry.file_type()?.is_dir() {
                    if !skip_directory(&entry.file_name(), false) {
                        pending.push((entry.path(), depth + 1));
                    }
                } else if matches!(mode, Inventory::Files) {
                    found.push(entry.path());
                }
            }
        }
        found.sort_unstable();
        Ok(found)
    }
}

enum Inventory {
    Repositories(usize),
    Files,
}

pub(super) fn discover(root: &Path, max_depth: usize) -> Result<Vec<PathBuf>> {
    ensure!(root.is_dir(), "Dependency root is not a directory: {}", root.display());
    CacheBoundary::configured(root)?.scan(root, Inventory::Repositories(max_depth))
}

pub(super) fn walk(repo: &Path) -> Result<Vec<PathBuf>> {
    CacheBoundary::configured(repo)?.scan(repo, Inventory::Files)
}

pub(super) fn tracked(root: &Path) -> Result<Vec<PathBuf>> {
    let cache = CacheBoundary::configured(root)?;
    if cache.excludes(root)? {
        return Ok(Vec::new());
    }
    let listing = git(
        root,
        &["ls-files", "--cached", "--deduplicate", "-z"],
        "tracked dependency inputs",
    )?;
    let mut parents = BTreeMap::new();
    let mut paths = Vec::new();
    let mut seen = BTreeSet::new();
    for relative in git_records(&listing)? {
        let path = Path::new(relative);
        ensure!(
            new_git_path(relative, &mut seen),
            "Invalid path in Git dependency inventory for {}",
            root.display()
        );
        if !cache.includes_tracked(root, path, &mut parents)? {
            continue;
        }
        let path = root.join(path);
        match fs::symlink_metadata(&path) {
            Ok(info) if info.is_file() && path.canonicalize()? == path => paths.push(path),
            Ok(_) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
        }
    }
    Ok(paths)
}

#[derive(Debug, PartialEq, Eq, Serialize)]
pub(super) struct Stamp {
    sha256: String,
    size: usize,
    mode: u32,
    mtime_ns: i64,
}

#[derive(Debug, PartialEq, Eq, Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Fingerprint {
    sha256: String,
    mode: u32,
}

impl Stamp {
    pub(super) fn fingerprint(&self) -> Fingerprint {
        Fingerprint {
            sha256: self.sha256.clone(),
            mode: self.mode,
        }
    }
}

pub(super) fn fingerprint(path: &Path) -> Result<Fingerprint> {
    Ok(read(path, MAX_DEPENDENCY_BYTES)?.stamp().fingerprint())
}

pub(super) struct Content {
    pub(super) bytes: Vec<u8>,
    pub(super) mode: u32,
    mtime_ns: i64,
}

impl Content {
    fn stamp(&self) -> Stamp {
        Stamp {
            sha256: format!("{:x}", Sha256::digest(&self.bytes)),
            size: self.bytes.len(),
            mode: self.mode,
            mtime_ns: self.mtime_ns,
        }
    }
}

pub(super) fn read(path: &Path, limit: u64) -> Result<Content> {
    let (bytes, before) = crate::studio::owned_snapshot(path, false, limit)
        .wrap_err_with(|| format!("Dependency changed while reading: {}", path.display()))?;
    Ok(Content {
        bytes,
        mode: before.mode() & 0o7777,
        mtime_ns: before
            .mtime()
            .checked_mul(1_000_000_000)
            .and_then(|seconds| seconds.checked_add(before.mtime_nsec()))
            .ok_or_else(|| color_eyre::eyre::eyre!("Dependency modification time exceeds supported range"))?,
    })
}

pub(super) fn repository_edge(repo: &Path, edge: bool) -> Result<bool> {
    #[derive(serde::Deserialize)]
    #[serde(deny_unknown_fields)]
    struct Policy {
        allow_incompatible: bool,
    }
    let path = repo.join(".topgrade-dependencies.json");
    if !super::super::exists(&path)? {
        return Ok(edge);
    }
    let content = read(&path, 1024)?;
    let policy: Policy = crate::strict_json::decode(&content.bytes)
        .wrap_err_with(|| format!("Invalid repository dependency policy at {}", path.display()))?;
    ensure!(
        !policy.allow_incompatible,
        "Repository policy may only disable incompatible updates"
    );
    Ok(false)
}

pub(super) fn snapshot(repo: &Path) -> Result<BTreeMap<PathBuf, Stamp>> {
    let mut entries = BTreeMap::new();
    for path in walk(repo)? {
        let relative = path.strip_prefix(repo)?;
        if watched(relative) {
            entries.insert(relative.to_path_buf(), read(&path, MAX_DEPENDENCY_BYTES)?.stamp());
        }
    }
    Ok(entries)
}

pub(super) fn changed(before: &BTreeMap<PathBuf, Stamp>, after: &BTreeMap<PathBuf, Stamp>) -> Vec<PathBuf> {
    before
        .keys()
        .chain(after.keys())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .filter(|&path| {
            before.get(path).map(|stamp| (&stamp.sha256, stamp.mode))
                != after.get(path).map(|stamp| (&stamp.sha256, stamp.mode))
        })
        .cloned()
        .collect()
}

pub(super) fn rewrite(path: &Path, original: &Content, bytes: &[u8]) -> Result<()> {
    if bytes == original.bytes {
        return Ok(());
    }
    ensure!(
        original.mode & !0o777 == 0,
        "Refusing to rewrite dependency with special file mode: {}",
        path.display()
    );
    use studio_core::output::{Policy, publish_unix};
    publish_unix(
        path,
        bytes,
        Policy::Reviewed(Some(&original.bytes)),
        original.mode,
        None,
        |_| {
            let current = read(path, MAX_DEPENDENCY_BYTES).map_err(|e| std::io::Error::other(e.to_string()))?;
            if current.stamp() != original.stamp() {
                return Err(std::io::Error::other(format!(
                    "Dependency changed before replacement: {}",
                    path.display()
                )));
            }
            Ok(())
        },
    )?;
    let installed = read(path, MAX_DEPENDENCY_BYTES)?;
    ensure!(
        installed.bytes == bytes && installed.mode == original.mode,
        "Dependency replacement failed readback: {}",
        path.display()
    );
    Ok(())
}

pub(super) fn repo_stem(repo: &Path) -> Result<String> {
    let name = repo
        .file_name()
        .and_then(|name| name.to_str())
        .context("Invalid repository basename")?;
    let digest = format!("{:x}", Sha256::digest(repo.as_os_str().as_encoded_bytes()));
    Ok(format!("{name}-{}", &digest[..16]))
}

pub(super) fn create_private_dir(path: &Path) -> Result<()> {
    DirBuilder::new().mode(0o700).create(path)?;
    super::super::check_dir(path, true)
}

fn ensure_dir(path: &Path) -> Result<()> {
    match create_private_dir(path) {
        Ok(()) => Ok(()),
        Err(error)
            if error
                .downcast_ref::<std::io::Error>()
                .is_some_and(|cause| cause.kind() == std::io::ErrorKind::AlreadyExists) =>
        {
            super::super::check_dir(path, false)
        }
        Err(error) => Err(error),
    }
}

pub(super) fn cache_dir(home: &Path) -> Result<PathBuf> {
    let parent = home.join(".cache");
    let root = parent.join("rolling-deps");
    ensure_dir(&parent)?;
    ensure_dir(&root)?;
    Ok(root)
}

pub(super) fn backup(repo: &Path, before: &BTreeMap<PathBuf, Stamp>, run: &Path, stem: &str) -> Result<PathBuf> {
    ensure!(
        !run.starts_with(repo),
        "Dependency backup must be outside the repository"
    );
    let root = run.join("before");
    ensure_dir(&root)?;
    let backup = root.join(stem);
    create_private_dir(&backup)?;
    let files = backup.join("files");
    create_private_dir(&files)?;
    let mut dirs = BTreeSet::from([run.to_path_buf(), root, backup.clone(), files.clone()]);
    for (relative, stamp) in before {
        let data = read(&repo.join(relative), MAX_DEPENDENCY_BYTES)?;
        ensure!(
            data.stamp() == *stamp,
            "Dependency changed during backup: {}",
            relative.display()
        );
        let mut parent = files.clone();
        for component in relative.parent().context("Invalid dependency path")? {
            parent.push(component);
            if dirs.insert(parent.clone()) {
                create_private_dir(&parent)?;
            }
        }
        let mut out = super::super::create_file(&files.join(relative))?;
        out.write_all(&data.bytes)?;
        out.sync_all()?;
    }
    ensure!(
        snapshot(repo)? == *before,
        "Dependency set changed during backup: {}",
        repo.display()
    );
    let mut receipt = super::super::create_file(&backup.join("manifest.json"))?;
    serde_json::to_writer_pretty(&mut receipt, &serde_json::json!({ "repo": repo, "files": before }))?;
    receipt.write_all(b"\n")?;
    receipt.sync_all()?;
    let mut dirs = dirs.into_iter().collect::<Vec<_>>();
    dirs.sort_unstable_by_key(|dir| std::cmp::Reverse(dir.components().count()));
    for dir in dirs {
        File::open(dir)?.sync_all()?;
    }
    Ok(backup)
}

fn git(repo: &Path, args: &[&str], operation: &str) -> Result<String> {
    let Some(git) = process::find_tool("git")? else {
        bail!("Missing Git executable for dependency verification");
    };
    let mut git = process::command(&git, repo);
    git.args(GIT_INSPECT).args(args);
    let output = process::capture(git, process::QUERY_TIMEOUT)?;
    ensure!(
        output.status.success(),
        "Cannot read {operation} for {}",
        repo.display()
    );
    Ok(output.stdout)
}

pub(super) fn git_status(repo: &Path, when: &str) -> Result<String> {
    git(repo, GIT_STATUS, &format!("{when} Git status"))
}

pub(super) fn git_head(repo: &Path) -> Result<String> {
    let output = git(repo, GIT_HEAD, "Git baseline")?;
    let head = output.trim();
    ensure!(
        crate::revision::Revision::full(head).is_ok(),
        "Invalid Git baseline for {}",
        repo.display()
    );
    Ok(head.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cache_boundaries_precede_git_markers_and_keep_real_worktrees() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let root = dir.path().canonicalize()?;
        let data = root.join("some tool").join("sdists-v11");
        let checkout = root.join("uv-cache");
        for p in [&data, &checkout] {
            fs::create_dir_all(p)?;
            fs::write(p.join(".git"), "gitdir: ../control/worktrees/test")?;
        }
        fs::write(data.join(".git"), "")?;
        let mark = "Signature: 8a477f597d28d172789f06886806bc55\n# Cache Directory Tag\n";
        fs::write(root.join("some tool/CACHEDIR.TAG"), mark)?;
        fs::write(checkout.join("CACHEDIR.TAG"), "Signature: not a cache")?;
        assert_eq!(discover(&root, 4)?, std::slice::from_ref(&checkout));
        let generated = checkout.join("objects");
        fs::create_dir(&generated)?;
        fs::write(generated.join("CACHEDIR.TAG"), mark)?;
        fs::write(generated.join("Cargo.lock"), "not a project")?;
        let before = snapshot(&checkout)?;
        assert!(before.is_empty());
        fs::write(checkout.join("uv.lock"), "new dependency")?;
        assert_eq!(changed(&before, &snapshot(&checkout)?), [PathBuf::from("uv.lock")]);
        fs::remove_file(generated.join("CACHEDIR.TAG"))?;
        std::os::unix::fs::symlink(root.join("some tool/CACHEDIR.TAG"), generated.join("CACHEDIR.TAG"))?;
        assert!(snapshot(&checkout)?.contains_key(Path::new("objects/Cargo.lock")));
        fs::remove_file(generated.join("Cargo.lock"))?;
        std::os::unix::fs::symlink("absent", generated.join("Cargo.lock"))?;
        assert!(snapshot(&checkout).is_err());
        Ok(())
    }

    #[test]
    fn configured_cache_is_a_directory_boundary_not_a_name_pattern() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().canonicalize()?;
        let cache = root.join("odd name");
        let sibling = root.join("odd name project");
        for dir in [&cache, &sibling] {
            fs::create_dir_all(dir.join("sdists-v11"))?;
            fs::write(dir.join("sdists-v11/.git"), "")?;
            fs::write(dir.join("sdists-v11/uv.lock"), "fixture")?;
        }
        let filter = CacheBoundary::new(&root, Some("odd name".into()), &root)?;
        assert!(filter.excludes(&cache)?);
        assert!(CacheBoundary::new(&root, Some(cache.clone()), &root)?.excludes(&cache)?);
        assert!(filter.scan(&cache, Inventory::Files)?.is_empty());
        assert!(filter.scan(&root, Inventory::Repositories(1))?.is_empty());
        assert_eq!(
            filter.scan(&root, Inventory::Repositories(2))?,
            [sibling.join("sdists-v11")]
        );
        let paths = filter.scan(&root, Inventory::Files)?;
        assert!(!paths.iter().any(|p| p.starts_with(cache.as_path())));
        assert!(paths.contains(&sibling.join("sdists-v11/uv.lock")));
        Ok(())
    }

    #[test]
    fn temporary_workspace_below_a_root_is_not_a_project_or_a_dependency_input() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let root = temporary.path().canonicalize()?;
        let scratch = root.join("build scratch");
        let project = root.join("tmp");
        for path in [&scratch, &project] {
            fs::create_dir(path)?;
            fs::write(path.join(".git"), "gitdir: ../other/worktrees/project")?;
            fs::write(path.join("Cargo.lock"), "fixture")?;
        }
        let filter = CacheBoundary::new(&root, None, &scratch)?;
        assert_eq!(
            filter.scan(&root, Inventory::Repositories(1))?,
            std::slice::from_ref(&project)
        );
        let files = filter.scan(&root, Inventory::Files)?;
        assert!(files.contains(&project.join("Cargo.lock")));
        assert!(!files.contains(&scratch.join("Cargo.lock")));
        let explicit = CacheBoundary::new(&scratch, None, &scratch)?;
        assert_eq!(explicit.scan(&scratch, Inventory::Repositories(0))?, [scratch]);
        Ok(())
    }

    #[test]
    fn gitfile_inventory_prunes_nested_cache_but_exposes_corrupt_git() -> Result<()> {
        let tmp = tempfile::tempdir()?;
        let root = tmp.path().canonicalize()?;
        let repo = root.join("source");
        let linked = root.join("linked");
        fs::create_dir_all(repo.join("vendor/staged"))?;
        fs::write(repo.join("pyproject.toml"), "[project]")?;
        fs::write(repo.join("vendor/staged/package.json"), "{}")?;
        fs::write(
            repo.join("vendor/CACHEDIR.TAG"),
            "Signature: 8a477f597d28d172789f06886806bc55",
        )?;
        for args in [
            &["init", "--template=", "--quiet"][..],
            &["add", "pyproject.toml", "vendor"],
            &[
                "-c",
                "user.name=Fixture",
                "-c",
                "user.email=test@example.invalid",
                "-c",
                "commit.gpgsign=false",
                "commit",
                "-qm",
                "fixture",
            ],
            &["worktree", "add", "-q", "--detach", "../linked"],
        ] {
            use crate::command::CommandExt as _;
            crate::execution_context::RunType::Wet
                .execute("git")
                .env("GIT_CONFIG_GLOBAL", "/dev/null")
                .env("GIT_CONFIG_NOSYSTEM", "1")
                .current_dir(&repo)
                .args(args)
                .status_checked()?;
        }
        assert!(linked.join(".git").is_file());
        assert_eq!(discover(&root, 2)?, [linked.clone(), repo]);
        assert_eq!(tracked(&linked)?, [linked.join("pyproject.toml")]);
        fs::remove_file(linked.join("vendor/CACHEDIR.TAG"))?;
        assert!(tracked(&linked)?.contains(&linked.join("vendor/staged/package.json")));
        let broken = root.join("broken");
        fs::create_dir(&broken)?;
        fs::write(broken.join(".git"), "")?;
        assert!(discover(&root, 2)?.contains(&broken));
        assert!(tracked(&broken).is_err());
        Ok(())
    }

    #[test]
    fn policy_cannot_escalate_edge_or_hide_invalid_entries() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let repo = temp.path().canonicalize()?;
        let policy = repo.join(".topgrade-dependencies.json");
        assert!(repository_edge(&repo, true)?);
        assert!(!repository_edge(&repo, false)?);
        fs::write(&policy, br#"{"allow_incompatible":false}"#)?;
        assert!(!repository_edge(&repo, true)?);
        for text in [
            r#"{"allow_incompatible":true}"#,
            r#"{"allow_incompatible":false,"allow_incompatible":false}"#,
            r#"{"allow_incompatible":false,"extra":0}"#,
            r#"{"allow_incompatible":0}"#,
            r#"{}"#,
        ] {
            fs::write(&policy, text)?;
            assert!(repository_edge(&repo, true).is_err());
        }
        fs::remove_file(&policy)?;
        std::os::unix::fs::symlink("somewhere", &policy)?;
        assert!(repository_edge(&repo, true).is_err());
        Ok(())
    }

    #[test]
    fn backup_records_bytes_mode_and_scope_before_writes() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let base = temp.path().canonicalize()?;
        let repo = base.join("project");
        let run = base.join("run");
        create_private_dir(&repo)?;
        create_private_dir(&run)?;
        fs::write(repo.join("Cargo.toml"), b"manifest")?;
        fs::create_dir(repo.join("node_modules"))?;
        fs::write(repo.join("node_modules/package.json"), b"excluded")?;
        let before = snapshot(&repo)?;
        let backup = backup(&repo, &before, &run, "project")?;
        assert_eq!(fs::read(backup.join("files/Cargo.toml"))?, b"manifest");
        assert!(before.contains_key(Path::new("Cargo.toml")));
        assert_eq!(before.len(), 1);
        assert!(backup.join("manifest.json").is_file());
        fs::write(repo.join("Cargo.toml"), b"changed")?;
        assert_eq!(changed(&before, &snapshot(&repo)?), [PathBuf::from("Cargo.toml")]);
        Ok(())
    }
}
