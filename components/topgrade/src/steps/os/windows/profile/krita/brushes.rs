use super::*;
use archive::POOL;

fn alias(key: &str) -> Option<(String, String)> {
    let (kind, file) = key.split_once('/')?;
    if kind.eq_ignore_ascii_case("META-INF") || file.ends_with('/') {
        return None;
    }
    Some((kind.to_lowercase(), file.rsplit('/').next()?.to_lowercase()))
}

pub(super) fn check_collisions(root: &Path, added: &BTreeSet<(String, String)>) -> Result<()> {
    if added.is_empty() {
        return Ok(());
    }
    for kind in added.iter().map(|(k, _)| k).collect::<BTreeSet<_>>() {
        let folder = root.join(kind);
        if !exists(&folder)? {
            continue;
        }
        for file in walkdir::WalkDir::new(folder) {
            let file = file?;
            plain(file.path())?;
            ensure!(
                !added.contains(&(kind.clone(), file.file_name().to_string_lossy().to_lowercase())),
                "Loose brush collision"
            );
        }
    }
    for path in paths(root)? {
        let zip = crate::maintenance::archive::open(crate::input::open_regular(&path)?, 50_000)?;
        for file in zip.file_names_raw() {
            ensure!(
                !alias(std::str::from_utf8(file)?).is_some_and(|key| added.contains(&key)),
                "Brush shadows another bundle"
            );
        }
    }
    Ok(())
}

pub(super) fn paths(root: &Path) -> Result<Vec<PathBuf>> {
    let mut paths = Vec::new();
    for entry in fs::read_dir(root)? {
        let path = entry?.path();
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("bundle")) {
            plain(&path)?;
            ensure!(path.is_file(), "Expected a regular brush file");
            paths.push(path);
        }
    }
    paths.sort();
    Ok(paths)
}
pub(super) fn trusted<'a>(catalog: &'a BTreeMap<String, Value>, name: &str, source: &Value) -> Result<&'a Value> {
    let item = catalog.get(name).context("Brush removed from catalog")?;
    ensure!(
        ["kind", "repo", "url", "download", "member"]
            .iter()
            .all(|key| item.get(key) == source.get(key)),
        "Brush source changed; review before updating {name}"
    );
    let expected = field(item, "sha256")?;
    ensure!(
        expected.len() == 64 && expected.bytes().all(|b| b.is_ascii_hexdigit()),
        "Invalid brush digest"
    );
    Ok(item)
}

pub(super) fn prepare(
    root: &Path,
    state: &Path,
    remote: &Remote,
    receipt: &mut Receipt,
    work: &Path,
    plan: &mut Plan,
) -> Result<()> {
    let sources: BTreeMap<String, Value> = serde_json::from_str(include_str!("sources.json"))?;
    let inbox = state.join("incoming");
    exists(&inbox)?;
    let pool_path = root.join(POOL);
    ensure!(!exists(&inbox.join(POOL))?, "Do not supply a replacement shared pool");
    let mut pool = if exists(&pool_path)? {
        Some((sha(&pool_path)?, archive::load(&pool_path)?))
    } else {
        None
    };
    let rebuilt = work.join("rebuilt");
    fs::create_dir(&rebuilt)?;
    let mut pool_changed = false;
    let mut additions = BTreeSet::new();
    let mut shipped = None;
    for path in paths(root)? {
        let name = path
            .file_name()
            .and_then(|s| s.to_str())
            .context("Invalid brush name")?;
        if name.eq_ignore_ascii_case(POOL) {
            continue;
        }
        ensure!(archive::safe(name), "Unsafe bundle name");
        let supplied = inbox.join(name);
        let offer = exists(&supplied)?
            .then(|| sha(&supplied))
            .transpose()?
            .filter(|h| receipt.incoming.get(name) != Some(h));
        let source = sources.get(name);
        if offer.is_none() && source.is_none() {
            plan.manual += 1;
            continue;
        }
        let current = sha(&path)?;
        let new = work.join(name);
        let mut prior = None;
        let mut web_content = None;
        let expected = if let Some(incoming) = offer {
            fs::copy(&supplied, &new)?;
            receipt.incoming.insert(name.to_owned(), incoming.clone());
            incoming
        } else {
            let source = source.context("Missing brush source")?;
            let kind = field(source, "kind")?;
            let (hash, local) = if kind == "shipped" {
                if shipped.is_none() {
                    shipped = Some(verified_krita()?.join("share/krita/bundles"));
                }
                let folder = shipped.as_ref().unwrap();
                plain(folder)?;
                let src = folder.join(name);
                plain(&src)?;
                (sha(&src)?, Some(src))
            } else {
                let item = trusted(&remote.catalog, name, source)?;
                (field(item, "sha256")?.to_owned(), None)
            };
            let mut owned = receipt
                .brushes
                .get(name)
                .map(String::as_str)
                .unwrap_or(field(source, "sha256")?)
                == current;
            if current == hash {
                receipt.brushes.insert(name.to_owned(), current);
                plan.current += 1;
                continue;
            }
            if kind == "web" {
                let files = archive::load(&path)?;
                let restored = shared::restore(&files, pool.as_ref().map(|(_, files)| files))?;
                let content = archive::content(&restored);
                let goal = field(&remote.catalog[name], "content")?;
                if content == goal {
                    receipt.brushes.insert(name.to_owned(), current);
                    plan.current += 1;
                    continue;
                }
                owned |= content == field(source, "content")?;
                web_content = Some(goal);
                prior = Some(files);
            }
            if !owned {
                plan.local += 1;
                continue;
            }
            if let Some(src) = local {
                fs::copy(src, &new)?;
            } else {
                remote.brush(name, source, &remote.catalog[name], &new)?;
            }
            hash
        };
        ensure!(sha(&new)? == expected, "Brush checksum mismatch for {name}");
        if current == expected {
            plan.current += 1;
            continue;
        }
        let current_files = match prior {
            Some(files) => files,
            None => archive::load(&path)?,
        };
        let old = shared::restore(&current_files, pool.as_ref().map(|(_, files)| files))?;
        let fresh = archive::load(&new)?;
        if let Some(goal) = web_content {
            ensure!(archive::content(&fresh) == goal, "Unexpected web bundle content");
        }
        archive::validate(&old, &fresh)?;
        for key in fresh.keys().filter(|k| !old.contains_key(*k)).filter_map(|k| alias(k)) {
            ensure!(additions.insert(key), "Conflicting new brush filenames");
        }
        let replacement = if current_files.contains_key(archive::LINKS) {
            let pool = &mut pool.as_mut().context("Missing brush pool")?.1;
            let split = shared::rebuild(&current_files, &fresh, pool)?;
            pool_changed = true;
            let staged = rebuilt.join(name);
            archive::write(&staged, &split)?;
            staged
        } else {
            new
        };
        receipt.brushes.insert(name.to_string(), sha(&replacement)?);
        plan.changes
            .push(Change::new(path.clone(), replacement, Some(current))?);
        plan.updates.push(name.to_string());
    }
    check_collisions(root, &additions)?;
    if let Some((before, files)) = pool.filter(|_| pool_changed) {
        let staged = work.join(POOL);
        archive::write(&staged, &files)?;
        receipt.brushes.insert(POOL.into(), sha(&staged)?);
        plan.changes.push(Change::new(pool_path, staged, Some(before))?);
    }
    Ok(())
}
