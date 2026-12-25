use super::{Item, Lock, hex};
use color_eyre::eyre::{Context, ContextCompat, Result, ensure};
use regex::Regex;
use serde::Deserialize;
use std::{
    collections::{BTreeMap, BTreeSet},
    fs,
    io::Read,
    path::{Path, PathBuf},
    sync::LazyLock,
};

const SKILL_LIMIT: u64 = 4 * 1024 * 1024;
const TREE_FILE_LIMIT: u64 = 32 * 1024 * 1024;
pub(in crate::studio) const CURSOR_NAMES: &[&str] = &[
    "automate",
    "autopilot",
    "canvas",
    "create-hook",
    "create-rule",
    "create-skill",
    "create-subagent",
    "deploy-with-vercel",
    "goal",
    "loop",
    "migrate-to-skills",
    "new-repo",
    "onboard",
    "origin",
    "rename-chat",
    "review",
    "review-bugbot",
    "review-security",
    "sdk",
    "share",
    "shell",
    "split-to-prs",
    "statusline",
    "update-cli-config",
    "update-cursor-settings",
    "visualize",
];
pub(in crate::studio) const USER_CONFIG: &[&str] = &[
    ".env",
    ".env.local",
    ".env.production",
    ".env.development",
    "settings.json",
    "settings.local.json",
    "config.json",
    "config.toml",
    "config.yaml",
    "config.yml",
    "secrets.json",
    "credentials.json",
];
const EMPTY_SHA256: &str = "e3b0c44298fc1c149afbf4c8996fb92427ae41e4649b934ca495991b7852b855";

#[derive(Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(super) struct Row {
    skill_name: String,
    #[serde(rename = "sourceURL")]
    source_url: String,
    path: PathBuf,
    pinned: bool,
    scope: String,
}

#[derive(Debug, PartialEq, Eq)]
pub(in crate::studio) struct Metadata {
    pub name: String,
    pub source: String,
    pub directory: String,
    pub tree: String,
    pub reference: Option<String>,
}

pub(in crate::studio) fn repository(url: &str) -> Result<String> {
    let path = url
        .strip_prefix("https://github.com/")
        .context("Skill source must be a canonical GitHub repository URL")?;
    let path = path.strip_suffix('/').unwrap_or(path);
    let (owner, repo) = path.split_once('/').context("Invalid GitHub repository URL")?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    ensure!(component(owner) && component(repo), "Invalid GitHub repository URL");
    Ok(format!("{owner}/{repo}").to_ascii_lowercase())
}

fn component(value: &str) -> bool {
    !matches!(value, "" | "." | "..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || b"_.-".contains(&byte))
}

pub(in crate::studio) fn directory(value: &str) -> Result<&str> {
    if matches!(value, "" | ".") {
        return Ok("");
    }
    ensure!(
        !value.contains('\\')
            && !value.chars().any(char::is_control)
            && value.split('/').all(|part| !matches!(part, "" | "." | "..")),
        "Unsafe or ambiguous skill source directory"
    );
    Ok(value)
}

fn regular_directory(path: &Path) -> Result<()> {
    ensure!(
        path.is_absolute() && fs::symlink_metadata(path)?.is_dir() && path.canonicalize()? == path,
        "Expected a regular non-symlink skill directory: {}",
        path.display()
    );
    Ok(())
}

fn header(path: &Path) -> Result<String> {
    regular_directory(path)?;
    let file = super::super::open_file(&path.join("SKILL.md"), false, SKILL_LIMIT)?;
    let mut text = String::new();
    file.take(SKILL_LIMIT + 1).read_to_string(&mut text)?;
    ensure!(
        text.len() as u64 <= SKILL_LIMIT,
        "SKILL.md exceeds the verified input limit"
    );
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    normalized
        .strip_prefix("---\n")
        .and_then(|body| body.split_once("\n---\n"))
        .map(|(header, _)| header.to_owned())
        .context("Invalid SKILL.md frontmatter")
}

pub(in crate::studio) fn metadata(path: &Path) -> Result<Metadata> {
    let header = header(path).wrap_err_with(|| format!("Incomplete GitHub skill metadata: {}", path.display()))?;
    let value = |field: &str, nested: bool| -> Result<Option<String>> {
        let mut matches = header.lines().filter_map(|line| {
            let indented = line.starts_with([' ', '\t']);
            (indented == nested)
                .then(|| line.trim_start_matches([' ', '\t']))
                .and_then(|line| line.split_once(':'))
                .and_then(|(key, value)| (key == field).then_some(value))
        });
        let Some(first) = matches.next() else {
            return Ok(None);
        };
        ensure!(
            matches.next().is_none() && !first.trim().is_empty(),
            "Missing or duplicate GitHub skill metadata field {field}"
        );
        Ok(Some(first.trim().trim_matches(['\'', '"']).into()))
    };
    let result = Metadata {
        name: value("name", false)?.context("Missing name metadata")?,
        source: value("github-repo", true)?.context("Missing github-repo metadata")?,
        directory: value("github-path", true)?.context("Missing github-path metadata")?,
        tree: value("github-tree-sha", true)?.context("Missing github-tree-sha metadata")?,
        reference: value("github-ref", true)?,
    };
    ensure!(
        path.file_name().and_then(|name| name.to_str()) == Some(&result.name) && hex(&result.tree, 40),
        "Invalid GitHub skill identity/hash: {}",
        path.display()
    );
    repository(&result.source)?;
    directory(&result.directory)?;
    Ok(result)
}

pub(in crate::studio) fn name_matches(path: &Path, name: &str) -> Result<bool> {
    static NAME: LazyLock<Regex> =
        LazyLock::new(|| Regex::new(r#"(?m)^name:\s*['"]?([\w-]+)"#).expect("static skill name regex"));
    let header = header(path)?;
    let mut matches = NAME.captures_iter(&header);
    let first = matches
        .next()
        .and_then(|entry| entry.get(1))
        .map(|value| value.as_str());
    Ok(first == Some(name) && matches.next().is_none())
}

fn tree(root: &Path) -> Result<BTreeMap<PathBuf, String>> {
    regular_directory(root)?;
    let mut work = vec![(root.to_path_buf(), 0)];
    let mut files = BTreeMap::new();
    let mut seen = 0;
    while let Some((folder, depth)) = work.pop() {
        ensure!(depth <= 32, "Skill directory nesting exceeds its verification limit");
        regular_directory(&folder)?;
        for entry in fs::read_dir(folder)? {
            let path = entry?.path();
            seen += 1;
            ensure!(seen <= 4096, "Skill tree exceeds its verification entry limit");
            let file_type = fs::symlink_metadata(&path)?.file_type();
            if file_type.is_dir() {
                work.push((path, depth + 1));
            } else {
                ensure!(
                    file_type.is_file(),
                    "Unsupported file inside verified skill tree: {}",
                    path.display()
                );
                let file = super::super::open_file(&path, false, TREE_FILE_LIMIT)?;
                files.insert(path.strip_prefix(root)?.to_path_buf(), super::super::sha256(file)?);
            }
        }
    }
    ensure!(
        files.contains_key(Path::new("SKILL.md")),
        "Verified skill tree lacks SKILL.md"
    );
    Ok(files)
}

fn cursor_equivalent(native: &Path, shared: &Path, name: &str) -> Result<bool> {
    let native_files = tree(native)?;
    let shared_files = tree(shared)?;
    let config = |path: &Path| {
        path.file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| USER_CONFIG.contains(&name))
    };
    Ok(native_files
        .iter()
        .all(|(path, hash)| shared_files.get(path) == Some(hash) || config(path))
        && shared_files
            .keys()
            .all(|path| native_files.contains_key(path) || config(path))
        && name_matches(native, name)?)
}

pub(in crate::studio) const GROK_LEAN_CTX_HOST: &str = ".grok/skills/lean-ctx";

pub(in crate::studio) const LEAN_CTX_HOSTS: &[&str] = &[
    ".cursor/skills/lean-ctx",
    ".copilot/skills/lean-ctx",
    ".config/opencode/skills/lean-ctx",
    GROK_LEAN_CTX_HOST,
];

pub(in crate::studio) fn lean_ctx_mirror_path(home: &Path, path: &Path) -> bool {
    LEAN_CTX_HOSTS.iter().any(|relative| path == home.join(relative))
}

pub(in crate::studio) fn lean_ctx_owner(kind: &str, source: &str, url: &str, path: Option<&str>, hash: &str) -> bool {
    kind == "github"
        && source == "yvgude/lean-ctx"
        && repository(url).is_ok_and(|repo| repo == source)
        && path == Some("skills/lean-ctx/SKILL.md")
        && hex(hash, 40)
}

pub(in crate::studio) fn lean_ctx_link(canonical: &Path, mirror: &Path) -> Result<bool> {
    regular_directory(mirror.parent().context("Missing LeanCTX host directory")?)?;
    regular_directory(canonical)?;
    // Only the leaf may be a link. Reject a redirected parent or another intermediate link.
    let destination = fs::read_link(mirror)?;
    let mut base = mirror.parent().context("Missing LeanCTX host directory")?;
    let mut tail = destination.as_path();
    while let Ok(rest) = tail.strip_prefix("..") {
        base = base.parent().context("Invalid LeanCTX host link")?;
        tail = rest;
    }
    Ok(base.join(tail) == canonical)
}

pub(in crate::studio) fn lean_ctx_mirror(canonical: &Path, mirror: &Path) -> Result<bool> {
    if fs::symlink_metadata(mirror)?.is_symlink() {
        return Ok(lean_ctx_link(canonical, mirror)? && name_matches(canonical, "lean-ctx")?);
    }
    let reviewed = |path: &Path| -> Result<_> {
        let mut files = tree(path)?;
        files.remove(Path::new("SKILL.md.bak"));
        ensure!(
            files
                .remove(Path::new("SKILL.md.v4-migration.lock"))
                .is_none_or(|sha| sha == EMPTY_SHA256),
            "Nonempty LeanCTX migration lock: {}",
            path.display()
        );
        Ok(files)
    };
    let owner = reviewed(canonical)?;
    let host = reviewed(mirror)?;
    if mirror.ends_with(GROK_LEAN_CTX_HOST) {
        return Ok(host.len() == 1
            && owner.get(Path::new("SKILL.md")) == host.get(Path::new("SKILL.md"))
            && name_matches(canonical, "lean-ctx")?);
    }
    Ok(owner == host && name_matches(canonical, "lean-ctx")?)
}

#[derive(Default)]
pub(super) struct Delegated {
    pub npx: usize,
    pub cursor: usize,
    pub local: usize,
}

pub(in crate::studio) const REVIEWED_REX_SHA: &str = "8ceee7ec6e022deec6080f1dc03729e320eba969db28476c5922b2fbfae5cde4";

pub(in crate::studio) fn reviewed_local_rex(home: &Path, path: &Path, scope: &str, sha: &str) -> Result<bool> {
    let canonical = home.join(".agents/skills/rex");
    let mirror = home.join(".claude/skills/rex");
    // GH reports home-relative skills as project scope when invoked from home.
    if !matches!(scope, "user" | "project") || (path != canonical && path != mirror) {
        return Ok(false);
    }
    let reviewed = BTreeMap::from([(PathBuf::from("SKILL.md"), sha.to_owned())]);
    Ok(tree(&canonical)? == reviewed && tree(&mirror)? == reviewed)
}

pub(in crate::studio) const REVIEWED_LOCAL_SKILLS: &str = ".local/share/devenv-studio/reviewed-skills";

pub(in crate::studio) fn reviewed_local(home: &Path, path: &Path, scope: &str, name: &str) -> Result<bool> {
    if !matches!(scope, "user" | "project")
        || !component(name)
        || CURSOR_NAMES.contains(&name)
        || path != home.join(".agents/skills").join(name)
    {
        return Ok(false);
    }
    let root = home.join(REVIEWED_LOCAL_SKILLS);
    let source = root.join(name);
    if !super::super::exists(&source)? {
        return Ok(false);
    }
    super::super::check_dir(&root, true)?;
    super::super::check_dir(&source, true)?;
    ensure!(
        name_matches(&source, name)?,
        "Reviewed local skill identity mismatch: {}",
        source.display()
    );
    Ok(tree(&source)? == tree(path)?)
}

pub(super) fn preflight(rows: Vec<Row>, home: &Path, lock: &Lock) -> Result<(Vec<Item>, Delegated)> {
    ensure!(
        !rows.is_empty() && rows.len() <= 4096,
        "GH skill discovery did not provide a bounded inventory"
    );
    let mut seen = BTreeSet::new();
    let mut selected = Vec::new();
    let mut delegated = Delegated::default();
    let mut stale_cursor = Vec::new();
    for row in rows {
        let name = row
            .path
            .file_name()
            .and_then(|name| name.to_str())
            .context("Invalid skill directory name")?;
        ensure!(
            row.path.is_absolute()
                && component(name)
                && name
                    .as_bytes()
                    .first()
                    .is_some_and(|byte| byte.is_ascii_alphanumeric() || *byte == b'_'),
            "Unsafe skill directory name"
        );
        ensure!(
            !row.pinned && matches!(row.scope.as_str(), "user" | "project") && seen.insert(row.path.clone()),
            "Ambiguous, pinned or unsupported skill entry: {}",
            row.path.display()
        );
        let canonical = home.join(".agents/skills").join(name);
        if row.source_url.is_empty() && lean_ctx_mirror_path(home, &row.path) {
            ensure!(
                lock.lean_ctx_registered() && lean_ctx_mirror(&canonical, &row.path)?,
                "Registered LeanCTX copy differs from its canonical owner: {}",
                row.path.display()
            );
            delegated.npx += 1;
            continue;
        }
        regular_directory(&row.path)?;
        super::super::open_file(&row.path.join("SKILL.md"), false, SKILL_LIMIT)?;
        if !row.source_url.is_empty() {
            let meta = metadata(&row.path)?;
            let repo = repository(&row.source_url)?;
            ensure!(
                repository(&meta.source)? == repo,
                "GH source and installed metadata disagree: {}",
                row.path.display()
            );
            selected.push(Item {
                path: row.path,
                alias: row.skill_name,
                repo,
                meta,
                expected: String::new(),
                commit: String::new(),
            });
            continue;
        }
        let registered = lock.npx_registered(name);
        if row.path == canonical && registered && name_matches(&row.path, name)? {
            delegated.npx += 1;
        } else if row.path == canonical && CURSOR_NAMES.contains(&name) {
            let native = home.join(".cursor/skills-cursor").join(name);
            if !cursor_equivalent(&native, &row.path, name)? {
                ensure!(
                    !lock.has_entry(name) && name_matches(&native, name)? && name_matches(&row.path, name)?,
                    "Cursor native skill mirror ownership is not verified: {}",
                    row.path.display()
                );
                stale_cursor.push(name.to_owned());
            }
            delegated.cursor += 1;
        } else if (name == "rex" && reviewed_local_rex(home, &row.path, &row.scope, REVIEWED_REX_SHA)?)
            || reviewed_local(home, &row.path, &row.scope, name)?
        {
            delegated.local += 1;
        } else {
            color_eyre::eyre::bail!(
                "No verified updater owns this metadata-less skill: {}",
                row.path.display()
            );
        }
    }
    // Validate the complete inventory before changing any stale mirror. The
    // Cursor owner, not GH, performs the existing transactional reconciliation.
    super::super::skills_profile::cursor::repair_before_github(home, &stale_cursor)?;
    for name in &stale_cursor {
        ensure!(
            cursor_equivalent(
                &home.join(".cursor/skills-cursor").join(name),
                &home.join(".agents/skills").join(name),
                name
            )?,
            "Cursor native skill mirror is not verified after reconciliation: {name}"
        );
    }
    Ok((selected, delegated))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn local_rex_requires_reviewed_bytes_at_both_user_paths() -> Result<()> {
        let temporary = tempfile::tempdir()?;
        let home = temporary.path().canonicalize()?;
        let canonical = home.join(".agents/skills/rex");
        let mirror = home.join(".claude/skills/rex");
        let content = b"---\nname: rex\n---\nSynthetic local skill\n";
        for path in [&canonical, &mirror] {
            fs::create_dir_all(path)?;
            fs::write(path.join("SKILL.md"), content)?;
        }
        let sha = super::super::super::sha256(fs::File::open(canonical.join("SKILL.md"))?)?;
        assert!(reviewed_local_rex(&home, &canonical, "user", &sha)?);
        assert!(reviewed_local_rex(&home, &mirror, "project", &sha)?);
        assert!(!reviewed_local_rex(&home, &home.join("rex"), "project", &sha)?);
        fs::write(mirror.join("SKILL.md"), b"changed")?;
        assert!(!reviewed_local_rex(&home, &canonical, "user", &sha)?);
        Ok(())
    }

    #[test]
    fn local_source_requires_matching_private_copy_and_installation() -> Result<()> {
        use std::os::unix::fs::{DirBuilderExt as _, symlink};

        let fixture = tempfile::tempdir()?;
        let home = fixture.path().canonicalize()?;
        let name = "local-custom";
        let installed = home.join(".agents/skills").join(name);
        let source_root = home.join(REVIEWED_LOCAL_SKILLS);
        let source = source_root.join(name);
        fs::create_dir_all(&installed)?;
        let markdown = b"---\nname: local-custom\n---\noriginal\n";
        fs::write(installed.join("SKILL.md"), markdown)?;
        assert!(!reviewed_local(&home, &installed, "user", name)?);

        fs::DirBuilder::new().recursive(true).mode(0o700).create(&source)?;
        fs::write(source.join("SKILL.md"), markdown)?;
        assert!(reviewed_local(&home, &installed, "user", name)?);
        assert!(!reviewed_local(&home, &source, "user", name)?);
        assert!(!reviewed_local(&home, &installed, "repository", name)?);

        fs::write(installed.join("extra.txt"), b"changed")?;
        assert!(!reviewed_local(&home, &installed, "project", name)?);
        fs::remove_file(installed.join("extra.txt"))?;

        let file = source.join("SKILL.md");
        fs::remove_file(&file)?;
        symlink(installed.join("SKILL.md"), &file)?;
        assert!(reviewed_local(&home, &installed, "user", name).is_err());
        Ok(())
    }

    #[test]
    fn grok_host_accepts_skill_md_projection_of_canonical_owner() -> Result<()> {
        let fixture = tempfile::tempdir()?;
        let home = fixture.path().canonicalize()?;
        let canonical = home.join(".agents/skills/lean-ctx");
        let grok = home.join(GROK_LEAN_CTX_HOST);
        let cursor = home.join(".cursor/skills/lean-ctx");
        fs::create_dir_all(canonical.join("scripts"))?;
        fs::create_dir_all(&grok)?;
        fs::create_dir_all(&cursor)?;
        let skill = b"---\nname: lean-ctx\n---\nVerified content\n";
        fs::write(canonical.join("SKILL.md"), skill)?;
        fs::write(canonical.join("scripts/install.sh"), b"fixture\n")?;
        fs::write(grok.join("SKILL.md"), skill)?;
        fs::write(cursor.join("SKILL.md"), skill)?;
        assert!(lean_ctx_mirror(&canonical, &grok)?);
        assert!(!lean_ctx_mirror(&canonical, &cursor)?);
        fs::write(grok.join("SKILL.md"), b"---\nname: lean-ctx\n---\ndrift\n")?;
        assert!(!lean_ctx_mirror(&canonical, &grok)?);
        Ok(())
    }
}
