use super::super::scoop_root;
use super::*;
use crate::maintenance::{
    profile::Recovery,
    state::{publish_with, read_json_with_bytes, report_bytes},
};
use crate::revision::Revision;
use regex::Regex;
use studio_core::output::Policy;

const NVIM: &str = "https://github.com/neovim/neovim/releases/download/nightly/nvim-win64.zip";
#[derive(Debug, PartialEq)]
struct Nightly {
    version: String,
    hash: String,
    revision: String,
}

impl Nightly {
    fn verify_manifest(&self, manifest: &Value) -> Result<()> {
        ensure!(
            manifest["url"] == NVIM && manifest["hash"] == self.hash && manifest["version"] == self.version,
            "Neovim manifest mismatch"
        );
        Ok(())
    }
    fn verify(&self, manifest: &Value, runtime: &str) -> Result<()> {
        self.verify_manifest(manifest)?;
        let expected = format!("NVIM v{}+g", self.version.replace('-', "-dev-"));
        let observed = runtime
            .lines()
            .next()
            .and_then(|line| line.strip_prefix(&expected))
            .ok_or_else(|| color_eyre::eyre::eyre!("Unexpected Neovim runtime version"))?;
        ensure!(
            Revision::advertised(&self.revision)?.matches(Revision::advertised(observed)?),
            "Neovim runtime revision mismatch"
        );
        Ok(())
    }
}

fn nightly(page: &str, assets: &str) -> Result<Nightly> {
    let pattern = Regex::new(r"NVIM v(\d+\.\d+\.\d+)-dev-(\d+)\+g([0-9a-f]{7,40})\b")?;
    let mut versions = pattern.captures_iter(page);
    let c = versions
        .next()
        .ok_or_else(|| color_eyre::eyre::eyre!("Missing Neovim nightly revision"))?;
    ensure!(
        versions.all(|other| other[0] == c[0]),
        "Conflicting Neovim nightly revisions"
    );
    let hash = studio_core::https::github_page_digests("neovim/neovim", "nightly", assets)?
        .remove("nvim-win64.zip")
        .ok_or_else(|| color_eyre::eyre::eyre!("Missing verified nvim-win64.zip"))?;
    Ok(Nightly {
        version: format!("{}-{}", &c[1], &c[2]),
        hash,
        revision: c[3].to_owned(),
    })
}
fn apply_manifest(path: &Path, previous: &[u8], target: &Value, dispatch: impl FnOnce() -> Result<()>) -> Result<()> {
    let next = report_bytes(target)?;
    crate::ctrlc::check()?;
    publish_with(path, &next, Policy::Reviewed(Some(previous)))?;
    if let Err(error) = dispatch() {
        if let Err(restore) = publish_with(path, previous, Policy::Reviewed(Some(&next))) {
            let id = studio_core::input::sha256(previous, previous.len() as u64)?;
            let saved = path.with_file_name(format!("neovim-nightly-{id}.bak"));
            crate::maintenance::state::preserve(&saved, previous).map_err(|failure| {
                failure.wrap_err(Recovery(
                    "Scoop update failed. Could not restore or save the original Neovim manifest",
                ))
            })?;
            return Err(restore.wrap_err(Recovery(
                "Scoop update failed. Neovim manifest recovery unverified. Original saved alongside the local manifest",
            )));
        }
        return Err(error.wrap_err(Recovery(
            "Scoop update failed. Restored the original Neovim manifest. Check the installed application",
        )));
    }
    ensure!(
        crate::input::read_regular(path, next.len() as u64)? == next,
        "Neovim manifest changed while Scoop was running"
    );
    Ok(())
}

fn channel(installed: &Path, path: &Path) -> Result<(Value, Value)> {
    let owner = read_json(&installed.join("scoop-install.json"))?;
    ensure!(
        owner["architecture"] == "64bit"
            && Path::new(field(&owner, "url")?) == path
            && (owner["hold"].is_null() || owner["hold"] == false)
            && owner["bucket"].is_null(),
        "Expected an unheld x64 local-manifest Neovim nightly install"
    );
    let current = read_json(&installed.join("scoop-manifest.json"))?;
    ensure!(current["url"] == NVIM, "Unexpected Neovim channel");
    Ok((owner, current))
}

pub(super) fn neovim(ctx: &ExecutionContext, dir: &Path, check: bool) -> Result<Value> {
    let manifests = dir.join("manifests");
    studio_core::input::user_directory(&manifests, false)?;
    let path = manifests.join("neovim-nightly.json");
    let scoop = scoop_root()?;
    let installed = scoop.join("apps/neovim-nightly/current");
    let (previous, original) = read_json_with_bytes(&path)?;
    ensure!(original["url"] == NVIM, "Unexpected Neovim channel");
    let selected = channel(&installed, &path)?;
    let current = &selected.1;
    use crate::maintenance::https;
    let web = https::client(std::time::Duration::from_secs(40), &[])?;
    let get = |u: &str| -> Result<String> { Ok(String::from_utf8(https::bytes(web.get(u).send(), 4 * 1024 * 1024)?)?) };
    let target = nightly(
        &get("https://github.com/neovim/neovim/releases/tag/nightly")?,
        &get("https://github.com/neovim/neovim/releases/expanded_assets/nightly")?,
    )?;
    let (version, hash) = (target.version.as_str(), target.hash.as_str());
    let manifest = json!({"version":version,"license":"Apache-2.0","homepage":"https://neovim.io","url":NVIM,"hash":hash,"extract_dir":"nvim-win64","bin":"bin\\nvim.exe"});
    ensure!(
        channel(&installed, &path)? == selected
            && crate::input::read_regular(&path, previous.len() as u64)? == previous,
        "Neovim state changed during release discovery"
    );
    let numeric = |s: &str| crate::revision::version_numbers(&s.replace('-', "."));
    ensure!(
        numeric(version)? >= numeric(field(current, "version")?)?,
        "Neovim release metadata went backwards"
    );
    if current["version"] != version || current["hash"] != hash {
        if check {
            return Ok(json!({"summary":format!("Update available: Neovim {version}")}));
        }
        let force = current["version"] == version;
        let args = if force {
            vec!["update", "--force", "neovim-nightly"]
        } else {
            vec!["update", "neovim-nightly"]
        };
        apply_manifest(&path, &previous, &manifest, || {
            crate::ctrlc::check()?;
            ensure!(
                channel(&installed, &path)? == selected,
                "Neovim installation changed before dispatch"
            );
            super::super::super::scoop::dispatch(ctx, &scoop.join("shims/scoop.ps1"), &args)
        })?;
    }
    let (_, updated) = channel(&installed, &path)?;
    target.verify_manifest(&updated)?;
    let program = installed.join("bin/nvim.exe");
    let held = studio_core::input::SelectedFile::exact_program(&program)?;
    let actual = output(ctx.execute(&program).arg("--version"))?;
    held.check(&program)?;
    ensure!(
        channel(&installed, &path)?.1 == updated,
        "Neovim installation changed during runtime verification"
    );
    target.verify(&updated, &actual)?;
    Ok(json!({"summary":format!("Verified Neovim {version}"),"sha256":hash,"url":NVIM,"revision":target.revision}))
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn manifest_rollback_preserves_exact_bytes_and_concurrent_edits() -> Result<()> {
        let root = tempfile::tempdir()?;
        let path = root.path().join("nightly.json");
        let old = b"{  \"version\" : \"old\" }\r\n";
        let new = json!({"version":"next"});
        fs::write(&path, old)?;
        let error = apply_manifest(&path, old, &new, || {
            assert_eq!(read_json(&path)?, new);
            bail!("simulated failure")
        })
        .unwrap_err();
        assert!(error.to_string().contains("Restored the original"));
        assert_eq!(fs::read(&path)?, old);
        let changed = br#"{"version":"old"}"#;
        fs::write(&path, changed)?;
        assert!(apply_manifest(&path, old, &new, || panic!("stale original dispatched")).is_err());
        assert_eq!(fs::read(&path)?, changed);
        for fail in [false, true] {
            fs::write(&path, old)?;
            let error = apply_manifest(&path, old, &new, || {
                fs::write(&path, b"external")?;
                ensure!(!fail, "simulated failure");
                Ok(())
            })
            .unwrap_err();
            assert_eq!(fs::read(&path)?, b"external");
            assert!(!error.to_string().contains("Restored the original"));
            if fail {
                let id = studio_core::input::sha256(&old[..], old.len() as u64)?;
                assert_eq!(fs::read(root.path().join(format!("neovim-nightly-{id}.bak")))?, old);
            }
        }
        fs::write(&path, old)?;
        apply_manifest(&path, old, &new, || Ok(()))?;
        assert_eq!(read_json(&path)?, new);
        Ok(())
    }
    #[test]
    fn digest_cannot_come_from_another_asset() {
        let page = "NVIM v0.14.0-dev-37+g4c64abc";
        let href = "href=\"/neovim/neovim/releases/download/nightly/nvim-win64.zip\"";
        let hash = "a".repeat(64);
        let valid = format!("<li><a {href}></a>sha256:{hash}</li>");
        assert!(nightly(&format!("{page}\n{page}"), &valid).is_ok());
        assert!(nightly(&format!("{page}\nNVIM v0.14.0-dev-38+gaaaabbb"), &valid).is_err());
        assert!(nightly(page, &format!("{href}</li><li>sha256:{hash}")).is_err());
        assert!(nightly(page, &format!("<li><a {href}>file</a></li><li>sha256:{hash}</li>")).is_err());
        assert!(nightly(page, &format!("{href}sha256:{hash}</li>")).is_err());
        assert_eq!(
            nightly(page, &format!("<li><a {href}>file</a>sha256:{hash}</li>")).unwrap(),
            Nightly {
                version: "0.14.0-37".into(),
                hash,
                revision: "4c64abc".into()
            }
        );
    }

    #[test]
    fn nightly_checks_the_original_revision_even_when_versions_match() -> Result<()> {
        let target = Nightly {
            version: "0.14.0-37".into(),
            hash: "a".repeat(64),
            revision: "1234567".into(),
        };
        let mut manifest = json!({"version":target.version,"hash":target.hash,"url":NVIM});
        let actual = "NVIM v0.14.0-dev-37+g123456789\r\nBuild type: Release";
        target.verify(&manifest, actual)?;
        for bad in ["123456", "1234568", "1234567-dirty", "HEAD"] {
            assert!(
                target
                    .verify(&manifest, &format!("NVIM v0.14.0-dev-37+g{bad}"))
                    .is_err()
            );
        }
        assert!(target.verify(&manifest, &actual.replace("37+", "38+")).is_err());
        manifest["hash"] = json!("b".repeat(64));
        assert!(target.verify(&manifest, actual).is_err());
        Ok(())
    }
}
