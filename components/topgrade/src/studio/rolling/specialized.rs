use std::{collections::BTreeMap, fs::File, io::Write, path::Path, time::Duration};

use crate::maintenance::{
    docker::{self, RegistryFailure, rewrite_docker},
    zig::zig_dependencies,
};
use color_eyre::eyre::Result;

use super::{Status, files, plan::Specialized, process};

mod gradle;

pub(super) fn run(kind: Specialized, root: &Path, edge: bool, log: &mut File) -> Result<(Status, Vec<String>)> {
    match kind {
        Specialized::Zig => zig(root, edge, log),
        Specialized::Docker => docker(root, edge, log),
        Specialized::Gradle => gradle::run(root, edge, log),
    }
}

fn zig(root: &Path, edge: bool, log: &mut File) -> Result<(Status, Vec<String>)> {
    if !edge {
        return Ok((
            Status::PolicySkipped,
            vec!["Zig GitHub HEAD rolling is disabled by compatible policy".into()],
        ));
    }
    let manifest = files::read(&root.join("build.zig.zon"), 1024 * 1024)?;
    let (updates, unsupported) = zig_dependencies(std::str::from_utf8(&manifest.bytes)?)?;
    let (status, notes) = if unsupported > 0 {
        (
            Status::Discovered,
            vec![format!(
                "{unsupported} Zig dependency URLs have no supported GitHub HEAD form"
            )],
        )
    } else {
        (Status::Current, Vec::new())
    };
    if updates.is_empty() {
        return Ok((status, notes));
    }
    let Some(zig) = process::find_tool("zig")? else {
        return Ok((Status::Skipped, vec!["missing command: zig".into()]));
    };
    for (name, target) in updates {
        writeln!(log, "zig fetch --save={name} {target}")?;
        let mut command = process::command(&zig, root);
        command.args(["fetch", &format!("--save={name}"), &target]);
        let output = process::capture(command, process::UPDATE_TIMEOUT)?;
        if !output.status.success() {
            return Ok((
                Status::Failed,
                vec![format!("Zig fetch for {name} → {}", output.status)],
            ));
        }
    }
    Ok((status, notes))
}

fn crane(
    executable: &Path,
    root: &Path,
    args: &[&str],
    anonymous: Option<&studio_core::output::Workspace>,
) -> Result<std::result::Result<String, RegistryFailure>> {
    crane_with_timeout(executable, root, args, anonymous, process::QUERY_TIMEOUT)
}

fn crane_with_timeout(
    executable: &Path,
    root: &Path,
    args: &[&str],
    anonymous: Option<&studio_core::output::Workspace>,
    timeout: Duration,
) -> Result<std::result::Result<String, RegistryFailure>> {
    docker::registry_read(|attempt| {
        let mut command = process::command(executable, root);
        command.args(args);
        if let Some(config) = anonymous {
            docker::anonymous_command(&mut command, config)?;
        }
        let result = process::capture(command, timeout);
        if let Some(config) = anonymous {
            docker::verify_config(config)?;
        }
        match result {
            Ok(output) => Ok(Some((output.status.success(), output.stdout, output.stderr))),
            Err(error) if error.is::<process::CommandTimeout>() => {
                eprintln!("crane {} timed out after {timeout:?} (attempt {attempt}/3)", args[0]);
                Ok(None)
            }
            Err(error) => Err(error),
        }
    })
}

fn resolve_image(
    executable: &Path,
    root: &Path,
    value: &str,
    edge: bool,
    public_config: &studio_core::output::Workspace,
) -> docker::Query {
    docker::resolve_image(value, edge, |args, anonymous| {
        crane(executable, root, args, anonymous.then_some(public_config))
    })
}

fn docker(root: &Path, edge: bool, log: &mut File) -> Result<(Status, Vec<String>)> {
    let Some(crane_executable) = process::find_tool("crane")? else {
        return Ok((Status::Skipped, vec!["missing command: crane".into()]));
    };
    let mut public_config = docker::anonymous_config()?;
    let mut resolutions = BTreeMap::new();
    let mut failures = Vec::new();
    let mut edits = Vec::new();
    for path in files::tracked(root)?.into_iter().filter(|path| files::dockerfile(path)) {
        let original = files::read(&path, 1024 * 1024)?;
        let (updated, problems) = rewrite_docker(std::str::from_utf8(&original.bytes)?, |reference| {
            let Some((repo, tag)) = docker::channel(reference)? else {
                return Ok(Err(RegistryFailure::Other));
            };
            let key = format!("{repo}:{tag}");
            if let Some(cached) = resolutions.get(&key) {
                return Ok(<std::result::Result<String, RegistryFailure>>::clone(cached));
            }
            let result = resolve_image(&crane_executable, root, reference, edge, &public_config)?;
            resolutions.insert(key, result.clone());
            Ok(result)
        })?;
        failures.extend(problems);
        edits.push((path, original, updated));
    }
    public_config.cleanup()?;
    let status = if failures.iter().any(|failure| matches!(failure, RegistryFailure::Other)) {
        Status::Failed
    } else if failures
        .iter()
        .any(|failure| matches!(failure, RegistryFailure::Retryable))
    {
        Status::Retryable
    } else if failures
        .iter()
        .any(|failure| matches!(failure, RegistryFailure::Missing | RegistryFailure::Unpublished))
    {
        Status::UpstreamMissing
    } else {
        Status::Current
    };
    for (path, original, updated) in edits {
        if updated.as_bytes() != original.bytes {
            files::rewrite(&path, &original, updated.as_bytes())?;
            writeln!(log, "Pinned image references: {}", path.strip_prefix(root)?.display())?;
        }
    }
    let notes = if failures.is_empty() {
        Vec::new()
    } else {
        vec![format!("{} Docker FROM references did not resolve", failures.len())]
    };
    Ok((status, notes))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::maintenance::docker::has_image_manifest;

    #[test]
    fn registry_read_recovers_after_timeout_but_does_not_retry_denied_requests() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let query = |script| {
            crane_with_timeout(
                Path::new("/bin/sh"),
                root,
                &["-c", script],
                None,
                Duration::from_millis(500),
            )
        };
        let result = query("if ! test -f first; then touch first; exec /bin/sleep 15; fi; echo ok")?;
        assert!(matches!(result, Ok(text) if text.trim() == "ok"));
        let result = query("echo attempt >> count; echo denied >&2; exit 1")?;
        assert!(matches!(result, Err(RegistryFailure::Other)));
        assert_eq!(std::fs::read_to_string(root.join("count"))?, "attempt\n");
        Ok(())
    }

    #[test]
    fn docker_defers_unpublished_images_without_replacing_the_previous_pin() -> Result<()> {
        use serde_json::json;
        let image = json!({"mediaType":"application/vnd.oci.image.manifest.v1+json",
            "digest":format!("sha256:{}","b".repeat(64)), "platform":{"os":"linux","architecture":"arm64"}});
        let mut attestation = image.clone();
        attestation["platform"] = json!({"os":"unknown","architecture":"unknown"});
        let empty = json!({"schemaVersion":2,"mediaType":"application/vnd.oci.image.index.v1+json","manifests":[]});
        assert!(!has_image_manifest(&empty));
        assert!(!has_image_manifest(&json!({"manifests":[attestation]})));
        assert!(has_image_manifest(&json!({"manifests":[attestation, image]})));
        assert!(has_image_manifest(
            &json!({"schemaVersion":2,"config":{"digest":format!("sha256:{}","b".repeat(64))},"layers":[]})
        ));
        use std::os::unix::fs::PermissionsExt;
        let fixture = tempfile::tempdir()?;
        let root = fixture.path();
        let command = root.join("crane");
        let config = docker::anonymous_config()?;
        let store = |manifest: serde_json::Value| -> Result<String> {
            use sha2::{Digest, Sha256};
            let bytes = manifest.to_string();
            let digest = format!("sha256:{:x}", Sha256::digest(&bytes));
            let pinned = format!("docker.io/library/ubuntu:27.04@{digest}");
            std::fs::write(config.path().join("manifest.json"), bytes)?;
            std::fs::write(
                &command,
                format!(
                    "#!/bin/sh\ncase \"$1 $2\" in\n'ls docker.io/library/ubuntu') echo 27.04;;\n'digest docker.io/library/ubuntu:27.04') echo {digest};;\n'manifest {pinned}') /bin/cat manifest.json;;\n*) exit 2;;\nesac\n"
                ),
            )?;
            std::fs::set_permissions(&command, std::fs::Permissions::from_mode(0o700))?;
            Ok(pinned)
        };
        let original = "FROM ubuntu:26.10 AS base\nFROM base\n";
        let rewrite = || rewrite_docker(original, |r| resolve_image(&command, root, r, true, &config));
        store(empty)?;
        let (result, pending) = rewrite()?;
        assert_eq!(result, original);
        assert!(matches!(pending.as_slice(), [RegistryFailure::Unpublished]));
        let pinned = store(json!({"manifests":[image]}))?;
        let (result, pending) = rewrite()?;
        assert_eq!(result, format!("FROM {pinned} AS base\nFROM base\n"));
        assert!(pending.is_empty());
        Ok(())
    }
}
