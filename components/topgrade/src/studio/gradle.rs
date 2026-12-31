//! macOS Gradle Nightly updater with an independently verified local launcher.
mod archive;
mod transport;

use color_eyre::eyre::{Context, Result, ensure, eyre};
use nix::libc;
use std::{
    fs::{self, File},
    io::{self, Read},
    os::unix::{fs::MetadataExt, process::CommandExt as _},
    path::{Path, PathBuf},
    process::Stdio,
    sync::mpsc,
    thread,
    time::Duration,
};

use super::{account_home, check_dir, command, open_file, user_only};
use crate::command::CommandExt as _;
use crate::maintenance::state::{directory_id, publish_runtime};
use transport::{Failure, Transport};

use crate::maintenance::gradle::{API, Nightly, VERSION, valid_version};
const MAX_LAUNCHER: u64 = 8192;
fn lock(root: &Path) -> Result<File> {
    let path = root.join(".update.lock");
    studio_core::locking::lock_legacy_empty(&path).wrap_err("Cannot acquire the Gradle Nightly update lock")
}

fn java_home() -> Result<PathBuf> {
    for prefix in ["/opt/homebrew", "/usr/local"] {
        let path = Path::new(prefix).join("opt/openjdk/libexec/openjdk.jdk/Contents/Home");
        let executable = match path.join("bin/java").canonicalize() {
            Ok(executable) => executable,
            Err(error) if error.kind() == io::ErrorKind::NotFound => continue,
            Err(error) => return Err(error.into()),
        };
        let metadata = executable.metadata()?;
        ensure!(
            executable.starts_with(Path::new(prefix).join("Cellar/openjdk"))
                && metadata.is_file()
                && metadata.mode() & 0o111 != 0
                && metadata.mode() & 0o022 == 0,
            "Homebrew OpenJDK executable could not be trusted"
        );
        return Ok(path);
    }
    Err(eyre!("Homebrew OpenJDK was not found"))
}

fn read_launcher(path: &Path) -> Result<Option<Vec<u8>>> {
    match fs::symlink_metadata(path) {
        Ok(metadata) => ensure!(
            metadata.is_file() && metadata.mode() & 0o111 != 0,
            "Unsafe Gradle Nightly launcher"
        ),
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(error) => return Err(error.into()),
    }
    let (bytes, metadata) = crate::studio::owned_snapshot(path, false, MAX_LAUNCHER)?;
    ensure!(metadata.mode() & 0o111 != 0, "Unsafe Gradle Nightly launcher");
    Ok(Some(bytes))
}

fn quote(path: &Path) -> Result<String> {
    let path = path
        .to_str()
        .ok_or_else(|| eyre!("Gradle launcher path is not UTF-8"))?;
    ensure!(!path.chars().any(char::is_control), "Invalid Gradle launcher path");
    let mut quoted = String::from("\"");
    for character in path.chars() {
        if matches!(character, '\\' | '\"' | '$' | '`') {
            quoted.push('\\');
        }
        quoted.push(character);
    }
    quoted.push('"');
    Ok(quoted)
}

fn launcher_contents(binary: &Path, java: &Path) -> Result<Vec<u8>> {
    Ok(format!(
        "#!/bin/sh\nset -eu\n\nif [ -z \"${{JAVA_HOME:-}}\" ]; then\n    export JAVA_HOME={}\nfi\n\nexport PATH=\"$JAVA_HOME/bin:$PATH\"\n\nexec {} \"$@\"\n",
        quote(java)?,
        quote(binary)?
    )
    .into_bytes())
}

fn launcher_version(bytes: &[u8], root: &Path, java: &Path) -> Result<String> {
    let text = std::str::from_utf8(bytes)?;
    let exec = text
        .lines()
        .last()
        .ok_or_else(|| eyre!("Empty Gradle Nightly launcher"))?;
    for candidate in VERSION.find_iter(exec) {
        let version = candidate.as_str();
        if valid_version(version) && bytes == launcher_contents(&root.join(version).join("bin/gradle"), java)? {
            return Ok(version.to_owned());
        }
    }
    Err(eyre!(
        "Existing Gradle Nightly launcher differs from the managed layout; it was preserved"
    ))
}

fn verify_runtime(root: &Path, version: &str, java: &Path) -> Result<()> {
    check_dir(root, false)?;
    check_dir(&root.join("bin"), false)?;
    check_dir(&root.join("lib"), false)?;
    let binary = root.join("bin/gradle");
    let metadata = open_file(&binary, false, 1024 * 1024)?.metadata()?;
    ensure!(
        metadata.mode() & 0o111 != 0,
        "Gradle Nightly launcher is not executable"
    );
    let probe = tempfile::tempdir()?;
    let mut child = command(&binary)
        .args(["--version"])
        .current_dir(probe.path())
        .env("HOME", account_home()?)
        .env("GRADLE_USER_HOME", probe.path())
        .env("JAVA_HOME", java)
        .env(
            "PATH",
            std::env::join_paths([
                java.join("bin"),
                "/usr/bin".into(),
                "/bin".into(),
                "/usr/sbin".into(),
                "/sbin".into(),
            ])?,
        )
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .process_group(0)
        .spawn_checked()?;
    let pipe = child.stdout.take().expect("piped Gradle stdout");
    let (tx, rx) = mpsc::channel();
    thread::spawn(move || {
        let mut bytes = Vec::new();
        let result = pipe.take(64 * 1024 + 1).read_to_end(&mut bytes).map(|_| bytes);
        let _ = tx.send(result);
    });
    let result = (|| -> Result<()> {
        use studio_core::process::{Wait, wait_child};
        // Finish the post-install probe before returning to the transaction.
        let Wait::Exited(status) =
            wait_child(&mut child, Duration::from_secs(90), Duration::from_millis(50), || false)?
        else {
            return Err(eyre!("Gradle runtime verification timed out"));
        };
        let output = rx
            .recv_timeout(Duration::from_secs(2))
            .wrap_err("Gradle runtime output did not close")??;
        let expected = format!("Gradle {version}");
        ensure!(
            status.success()
                && output.len() <= 64 * 1024
                && std::str::from_utf8(&output)?
                    .lines()
                    .any(|line| line.trim() == expected),
            "Installed Gradle runtime did not report its exact expected version"
        );
        Ok(())
    })();
    if result.is_err() {
        // A launcher's Java process may outlive the script.
        unsafe { libc::kill(-(child.id() as i32), libc::SIGKILL) };
        let _ = child.wait();
    }
    result
}

fn activate(link: &Path, before: Option<&[u8]>, contents: &[u8]) -> Result<()> {
    ensure!(
        read_launcher(link)?.as_deref() == before,
        "Gradle launcher changed during verification"
    );
    if before == Some(contents) {
        return Ok(());
    }
    use studio_core::output::{Policy, publish_unix};
    publish_unix(link, contents, Policy::Reviewed(before), 0o755, None, |_| {
        let current = read_launcher(link).map_err(|e| io::Error::other(e.to_string()))?;
        if current.as_deref() != before {
            return Err(io::Error::other("Gradle launcher changed before activation"));
        }
        Ok(())
    })?;
    Ok(())
}

fn run_update(root: &Path, link: &Path, transport: &Transport) -> std::result::Result<(), Failure> {
    let nightly = transport.metadata()?.validate()?;
    let java = java_home()?;
    let previous_launcher = read_launcher(link)?;
    if let Some(bytes) = &previous_launcher {
        launcher_version(bytes, root, &java)?;
    }
    let target = root.join(&nightly.version);
    let previous = match fs::symlink_metadata(&target) {
        Ok(_) => Some(directory_id(&target)?),
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(error) => return Err(error.into()),
    };
    let contents = launcher_contents(&target.join("bin/gradle"), &java)?;
    if previous.is_some() && verify_runtime(&target, &nightly.version, &java).is_ok() {
        activate(link, previous_launcher.as_deref(), &contents)?;
        println!("Gradle Nightly is current: {}", nightly.version);
        return Ok(());
    }

    let stage = tempfile::Builder::new().prefix(".gradle-nightly-").tempdir_in(root)?;
    let zip = transport.download(&nightly, stage.path())?;
    let candidate = archive::extract(zip, &stage.path().join("extracted"), &nightly.version)?;
    verify_runtime(&candidate, &nightly.version, &java).wrap_err("Staged Gradle runtime failed verification")?;
    publish_runtime("Gradle", stage, &candidate, &target, previous, || {
        File::open(root)?.sync_all()?;
        verify_runtime(&target, &nightly.version, &java).wrap_err("Installed Gradle runtime failed verification")?;
        activate(link, previous_launcher.as_deref(), &contents)
    })?;
    println!("Gradle Nightly ready: {}", nightly.version);
    Ok(())
}

fn verified_cached(root: &Path, link: &Path) -> Result<String> {
    let java = java_home()?;
    let launcher = read_launcher(link)?.ok_or_else(|| eyre!("No cached Gradle Nightly launcher"))?;
    let version = launcher_version(&launcher, root, &java)?;
    verify_runtime(&root.join(&version), &version, &java)?;
    ensure!(
        read_launcher(link)? == Some(launcher),
        "Cached Gradle Nightly launcher changed"
    );
    Ok(version)
}

pub(super) fn run() -> Result<()> {
    user_only()?;
    let home = account_home()?;
    let root = crate::input::owned_directories(&home, Path::new(".local/opt/gradle-nightly"), true)?;
    let bin = crate::input::owned_directories(&home, Path::new(".local/bin"), true)?;
    let _lock = lock(&root)?;
    let link = bin.join("gradle-nightly");
    match run_update(&root, &link, &Transport::new()) {
        Ok(()) => Ok(()),
        Err(Failure::Fatal(error)) => Err(error),
        Err(Failure::Retry(problem)) => {
            match verified_cached(&root, &link) {
                Ok(version) => eprintln!(
                    "Gradle: CACHED_FALLBACK — upstream check failed; verified local runtime {version} remains selected."
                ),
                Err(error) => eprintln!("Gradle: cached runtime could not be verified: {error:#}"),
            }
            Err(eyre!("Gradle Nightly: RETRYABLE after 3 attempts ({problem})"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const NIGHTLY: &str = "9.10.0-20261104002831+0000";

    #[test]
    fn launcher_preserves_legacy_shape_and_rejects_unmanaged_commands() -> Result<()> {
        let root = Path::new("/tmp/Gradle Test");
        let java = Path::new("/opt/homebrew/opt/openjdk/libexec/openjdk.jdk/Contents/Home");
        let bytes = launcher_contents(&root.join(NIGHTLY).join("bin/gradle"), java)?;
        assert_eq!(launcher_version(&bytes, root, java)?, NIGHTLY);
        assert!(launcher_version(b"#!/bin/sh\nexec /tmp/unreviewed", root, java).is_err());
        assert!(!valid_version("../9.10.0-20261104002831+0000"));
        Ok(())
    }

    #[test]
    fn launcher_activation_is_idempotent_and_detects_drift() -> Result<()> {
        let directory = tempfile::tempdir()?;
        let path = directory.path().canonicalize()?.join("gradle-nightly");
        activate(&path, None, b"first launcher")?;
        let inode = fs::metadata(&path)?.ino();
        activate(&path, Some(b"first launcher"), b"first launcher")?;
        assert_eq!(fs::metadata(&path)?.ino(), inode);
        assert!(activate(&path, Some(b"stale launcher"), b"replacement").is_err());
        assert_eq!(read_launcher(&path)?.as_deref(), Some(b"first launcher".as_slice()));
        Ok(())
    }

    #[test]
    fn atomic_same_version_repair_rolls_back_on_verification_failure() -> Result<()> {
        let root = tempfile::tempdir()?;
        let stage = tempfile::tempdir_in(root.path())?;
        let target = root.path().join(NIGHTLY);
        let candidate = stage.path().join("candidate");
        for (path, text) in [(&target, "previous"), (&candidate, "replacement")] {
            fs::create_dir(path)?;
            fs::write(path.join("version"), text)?;
        }
        let previous = directory_id(&target)?;
        let failed = publish_runtime("Gradle", stage, &candidate, &target, Some(previous), || {
            assert_eq!(fs::read_to_string(target.join("version"))?, "replacement");
            Err(eyre!("verification failed"))
        });
        assert!(failed.is_err());
        assert_eq!(directory_id(&target)?, previous);
        assert_eq!(fs::read_to_string(target.join("version"))?, "previous");
        Ok(())
    }
}
