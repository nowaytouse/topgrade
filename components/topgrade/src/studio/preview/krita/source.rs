use super::super::{bounded_output, download_to, tool_command, trusted_https};
#[cfg(test)]
use crate::maintenance::krita::relation_from_base;
use crate::maintenance::krita::{self, CDN_HOSTS, MAX_LISTING};
pub(super) use crate::maintenance::krita::{MAC as CDN, Relation, Release, valid_next_version, valid_sha};
use color_eyre::eyre::{Context, ContextCompat, Result, bail, ensure};
use std::{collections::BTreeMap, fs, path::Path, process::Command, time::Duration};

pub(super) const CHANNEL: &str = "master/macos-universal";
const GIT: &str = "https://invent.kde.org/graphics/krita.git";
const INVENT: &[&str] = &["invent.kde.org"];
pub(super) const MAX_IMAGE: u64 = 1_500_000_000;

fn releases(html: &str) -> Result<Vec<Release>> {
    krita::listing(html, CDN)
}

pub(super) fn release(workspace: &Path) -> Result<Release> {
    let html = workspace.join("krita-index.html");
    download_to(CDN, CDN_HOSTS, &html, MAX_LISTING, 30, false, true)?;
    let candidates = releases(std::str::from_utf8(&crate::input::read_regular(&html, MAX_LISTING)?)?)?;
    let mut by_date = BTreeMap::new();
    let headers = workspace.join("krita-headers");
    for mut release in candidates {
        let modified = download_to(&release.url, CDN_HOSTS, &headers, 64 * 1024, 25, true, false)?;
        let date = chrono::DateTime::parse_from_rfc2822(&modified)
            .wrap_err("Cannot verify official Krita publication without valid Last-Modified")?;
        release.modified_utc = Some(date.with_timezone(&chrono::Utc).to_rfc3339());
        ensure!(
            by_date.insert(date, release).is_none(),
            "Multiple Krita snapshots share one modification time"
        );
    }
    Ok(by_date.pop_last().expect("nonempty release candidates").1)
}

pub(super) fn image(release: &Release, target: &Path) -> Result<()> {
    ensure!(
        release.url == format!("{CDN}{}", release.name),
        "Krita image does not match its official name"
    );
    download_to(&release.url, CDN_HOSTS, target, MAX_IMAGE, 1200, false, false)?;
    ensure!(
        fs::metadata(target)?.len() >= 1_000_000,
        "Krita image is unexpectedly small"
    );
    Ok(())
}

fn official_relation(local: &str, remote: &str, workspace: &Path) -> Result<Relation> {
    let url = krita::merge_url(local, remote)?;
    let response = workspace.join("krita-merge-base.json");
    download_to(&url, INVENT, &response, 32 * 1024, 25, false, true)?;
    krita::merge_relation(local, remote, &crate::input::read_regular(&response, 32 * 1024)?)
}

fn git(workspace: &Path) -> Result<Command> {
    let mut command = tool_command(&super::super::super::resolve_tool("git")?)?;
    studio_core::git::anonymous(&mut command, workspace);
    command.args(["-c", "http.sslVerify=true", "-c", "http.followRedirects=false"]);
    Ok(command)
}

fn git_status(command: &mut Command) -> Result<i32> {
    let (status, _, _) = bounded_output(command, Duration::from_secs(90), 512 * 1024)?;
    status.code().context("KDE Git command ended by signal")
}

fn git_relation(local: &str, remote: &str, workspace: &Path) -> Result<Relation> {
    ensure!(trusted_https(GIT, INVENT), "Unexpected KDE Git origin");
    let repo = workspace.join("krita-history");
    ensure!(
        git_status(
            git(workspace)?
                .args([
                    "clone",
                    "--quiet",
                    "--no-checkout",
                    "--single-branch",
                    "--branch",
                    "master",
                    "--filter=blob:none",
                    "--depth=128",
                    GIT
                ])
                .arg(&repo)
        )? == 0,
        "Official KDE Git history could not be cloned"
    );
    for depth in [0, 384, 1536] {
        let mut command = git(workspace)?;
        command.arg("-C").arg(&repo);
        if depth != 0 {
            ensure!(
                git_status(command.args([
                    "fetch",
                    "--quiet",
                    "--no-tags",
                    &format!("--deepen={depth}"),
                    "origin",
                    "master"
                ]))? == 0,
                "Could not deepen official KDE Git history"
            );
        }
        let has_commit = |sha: &str| -> Result<bool> {
            Ok(git_status(
                git(workspace)?
                    .arg("-C")
                    .arg(&repo)
                    .args(["cat-file", "-e", &format!("{sha}^{{commit}}")]),
            )? == 0)
        };
        if !(has_commit(local)? && has_commit(remote)?) {
            continue;
        }
        let ancestor = |first: &str, second: &str| -> Result<bool> {
            match git_status(
                git(workspace)?
                    .arg("-C")
                    .arg(&repo)
                    .args(["merge-base", "--is-ancestor", first, second]),
            )? {
                0 => Ok(true),
                1 => Ok(false),
                _ => bail!("KDE Git ancestry could not be verified"),
            }
        };
        match (ancestor(local, remote)?, ancestor(remote, local)?) {
            (true, true) => return Ok(Relation::Same),
            (true, false) => return Ok(Relation::Newer),
            (false, true) => return Ok(Relation::Older),
            (false, false) => {}
        }
        // A negative shallow ancestry result is only final after the last depth.
        if depth == 1536 {
            return Ok(Relation::Diverged);
        }
    }
    bail!("Krita commits not found within bounded KDE Git history")
}

pub(super) fn relation(local: &str, remote: &str, workspace: &Path) -> Result<Relation> {
    ensure!(valid_sha(local) && valid_sha(remote), "Invalid Krita release SHA");
    let local = local.to_ascii_lowercase();
    let remote = remote.to_ascii_lowercase();
    official_relation(&local, &remote, workspace).or_else(|official| {
        git_relation(&local, &remote, workspace)
            .wrap_err_with(|| format!("Official KDE merge-base unavailable ({official:#}) and Git verification failed"))
    })
}

#[cfg(test)]
#[test]
fn official_listing_and_merge_base_do_not_guess_from_hash_order() -> Result<()> {
    let html = "<a href=\"krita-6.1.0-prealpha-32bfa3f.dmg\">artifact</a> 2026-10-03 14:11 <a href=\"https://lookalike.invalid/krita-6.2.0-ab12345.dmg\">other</a>";
    let found = releases(html)?;
    assert_eq!(found.len(), 1);
    assert_eq!(found[0].sha, "32bfa3f");
    assert!(found[0].modified_utc.is_none());
    let apache = "<tr><td><a href=\"krita-6.1.0-prealpha-2687e5d.dmg\">krita-6.1.0-prealpha-2687e5d.dmg</a></td><td align=\"right\">2026-10-24 02:22</td></tr>";
    assert_eq!(releases(apache)?[0].sha, "2687e5d");
    let mixed = format!(
        "{html} <a href=\"krita-5.4.0-prealpha-123abcd.dmg\">Qt5</a> \
         <a href=\"krita-6.2.0-prealpha-123abcd.dmg\">next series</a> \
         <a href=\"krita-7.0.0-prealpha-abcdef0.dmg\">future major</a> \
         <a href=\"../macos-universal-qt5/krita-7.0.0-1111111.dmg\">wrong feed</a>"
    );
    let versions: Vec<_> = releases(&mixed)?.into_iter().map(|release| release.version).collect();
    assert_eq!(versions, ["6.1.0-prealpha", "6.2.0-prealpha", "7.0.0-prealpha"]);
    assert!(releases("<a href=\"krita-5.4.0-prealpha-123abcd.dmg\">Qt5</a>").is_err());
    for version in ["6.1.0", "6.2.12-prealpha", "6.10.2+build.4", "7.0.0", "10.0.0-rc1"] {
        assert!(valid_next_version(version));
    }
    for version in ["6.1", "5.4.0", "6.1.0.1", "6.1.0other"] {
        assert!(!valid_next_version(version));
    }
    assert!(
        relation_from_base("32bfa3f", "ff12345", "32bfa3f000000000000000000000000000000000")
            .is_ok_and(|value| value == Relation::Newer)
    );
    assert!(relation_from_base("32bfa3f", "ff12345", "invalid").is_err());
    let full = "32bfa3f000000000000000000000000000000000";
    assert!(relation_from_base("32bfa3f", full, full).is_ok_and(|value| value == Relation::Same));
    Ok(())
}
