//! Rebuild a managed preset with its current links, moving new tips and
//! patterns to the shared pool. Never discard an unreferenced local asset.
use super::*;
use archive::{Files, LINKS, MANIFEST, ORIGINAL, POOL, index};

fn shareable(name: &str) -> bool {
    name.starts_with("brushes/") || name.starts_with("patterns/")
}

pub(super) fn restore(files: &Files, pool: Option<&Files>) -> Result<Files> {
    let mut original = files.clone();
    index(files)?;
    if let Some(data) = original.remove(LINKS) {
        let pool = pool.context("Missing Krita_Shared.bundle")?;
        let assets = index(pool)?;
        let links: Map = crate::strict_json::decode(&data)?;
        let manifest = original.remove(ORIGINAL).context("Missing original manifest")?;
        original.insert(MANIFEST.into(), manifest);
        for (name, hash) in links {
            ensure!(
                shareable(&name)
                    && assets.contains_key(&name)
                    && !original.contains_key(&name)
                    && digest(&pool[&name]) == hash,
                "Invalid shared brush reference"
            );
            original.insert(name.clone(), pool[&name].clone());
        }
        index(&original)?;
    } else {
        ensure!(!original.contains_key(ORIGINAL), "Missing shared brush links");
    }
    Ok(original)
}

pub(super) fn rebuild(prior: &Files, new: &Files, pool: &mut Files) -> Result<Files> {
    let mut links: Map = crate::strict_json::decode(&prior[LINKS])?;
    let mut result = new.clone();
    let mut xml = std::str::from_utf8(&new[MANIFEST])?.to_owned();
    let mut pool_xml = std::str::from_utf8(&pool[MANIFEST])?.to_owned();
    let mut remove = Vec::new();
    let old = index(prior)?;
    let mut additions = String::new();
    for (k, entry) in index(new)? {
        if !shareable(&k) || old.contains_key(&k) {
            continue;
        }
        let bytes = result.remove(&k).context("Missing tip")?;
        let hash = digest(&bytes);
        if let Some(existing) = links.get(&k) {
            ensure!(existing == &hash, "Existing shared dependency changed");
        } else {
            ensure!(!pool.contains_key(&k), "Shared brush collision");
            // XML namespaces may be declared on the source document only.
            let doc = roxmltree::Document::parse(&xml)?;
            let node = doc
                .root_element()
                .children()
                .find(|n| n.range() == entry.range)
                .context("Missing entry")?;
            let raw = &xml[entry.range.clone()];
            let end = raw.find([' ', '\n', '\r', '\t']).context("Invalid file entry")?;
            additions.push_str(&raw[..end]);
            for ns in node.namespaces() {
                let attr = ns
                    .name()
                    .map(|name| format!("xmlns:{name}"))
                    .unwrap_or_else(|| "xmlns".into());
                if !raw.contains(&format!("{attr}=")) {
                    ensure!(!ns.uri().contains(['"', '<', '&']), "Unsupported namespace");
                    additions.push_str(&format!(" {attr}=\"{}\"", ns.uri()));
                }
            }
            additions.push_str(&raw[end..]);
            pool.insert(k.clone(), bytes);
            links.insert(k, hash);
        }
        remove.push(entry.range);
    }
    remove.sort_by_key(|r| r.start);
    for range in remove.into_iter().rev() {
        xml.replace_range(range, "");
    }
    let end = pool_xml.rfind("</").context("Missing pool end")?;
    pool_xml.insert_str(end, &additions);
    pool.insert(MANIFEST.into(), pool_xml.into_bytes());
    result.insert(ORIGINAL.into(), new[MANIFEST].clone());
    result.insert(MANIFEST.into(), xml.into_bytes());
    result.insert(LINKS.into(), serde_json::to_vec(&links)?);
    ensure!(&restore(&result, Some(pool))? == new, "Shared preset round trip failed");
    Ok(result)
}

pub(super) fn verify(root: &Path) -> Result<()> {
    let path = root.join(POOL);
    if !exists(&path)? {
        return Ok(());
    }
    let pool = archive::load(&path)?;
    let mut managed = 0;
    for path in brushes::paths(root)? {
        if path.ends_with(POOL) {
            continue;
        }
        let zip = crate::maintenance::archive::open(crate::input::open_regular(&path)?, 50_000)?;
        if zip
            .file_names_raw()
            .any(|n| n == LINKS.as_bytes() || n == ORIGINAL.as_bytes())
        {
            restore(&archive::load(&path)?, Some(&pool))?;
            managed += 1;
        }
    }
    ensure!(managed > 0, "Orphaned shared library");
    let db = root.join("resourcecache.sqlite");
    plain(&db)?;
    let conn = rusqlite::Connection::open_with_flags(db, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut active = false;
    for row in conn
        .prepare("SELECT location FROM storages WHERE active")?
        .query_map([], |row| row.get::<_, String>(0))?
    {
        let name = row?;
        active |= name == POOL;
        if name.ends_with(".bundle") && !name.contains(['/', '\\']) {
            ensure!(
                archive::safe(&name) && exists(&root.join(name))?,
                "Missing indexed bundle"
            );
        }
    }
    ensure!(active, "Shared pool disabled or not indexed");
    let mut stmt=conn.prepare("SELECT t.name,r.filename FROM resources r JOIN resource_types t ON t.id=r.resource_type_id JOIN storages s ON s.id=r.storage_id WHERE s.location='' AND r.status AND s.active AND t.name IN ('brushes','patterns','paintoppresets')")?;
    let mut rows = stmt.query([])?;
    let mut count = 0;
    while let Some(row) = rows.next()? {
        let (kind, name): (String, String) = (row.get(0)?, row.get(1)?);
        let loose = root.join(kind).join(&name);
        ensure!(
            archive::safe(&name) && loose.is_file() && loose.canonicalize()?.starts_with(root.canonicalize()?),
            "Missing or external loose resource"
        );
        count += 1;
    }
    ensure!(count > 0, "No loose resources to verify");
    Ok(())
}
