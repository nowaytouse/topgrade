//! Build the tracked Studio Topgrade component and atomically replace its only installation.
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod profile;
#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod upstream;

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod mac {
    use super::{profile, upstream};
    use anyhow::{Context, Result, bail, ensure};
    use std::{
        fs,
        io::{self, ErrorKind, Read, Seek},
        os::fd::AsRawFd,
        os::unix::fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
        path::{Path, PathBuf},
        process::{Command, Output},
        sync::atomic::{AtomicBool, Ordering},
    };
    use studio_core::revision::valid_hex as hexadecimal;
    use studio_deployment::maintenance::{
        account_home, acquire_engine_activation_lock, acquire_mutation_lock, sha256_file,
    };

    const PROFILE: &str = "profiles/macos";
    const NATIVE_TARGET: &str = "aarch64-apple-darwin";
    const LAST_STUDIO_COMMIT: &str = "83e12253e6d29317e95c02edb056ff48943d6825";
    const LAST_STUDIO_COMPONENT: &str = "1fd1b474e181a2ad14f0c7afd8222d89e0d04859";
    const FORK_HANDOVER: &str = "7c911563fbd7f27fd223d077c8406208ac3823a9";
    use studio_deployment::maintenance::{
        ENGINE_ASSETS as ASSETS, ENGINE_RECEIPT_LIMIT, ENGINE_RECEIPT_XATTR as RECEIPT_XATTR,
        EngineReceipt as Receipt,
    };
    static INTERRUPTED: AtomicBool = AtomicBool::new(false);

    struct Prepared {
        binary: PathBuf,
        receipt: Receipt,
        profile: Option<PathBuf>,
    }

    extern "C" fn signal(_: libc::c_int) {
        INTERRUPTED.store(true, Ordering::Relaxed);
    }

    fn interrupted() -> Result<()> {
        ensure!(
            !INTERRUPTED.load(Ordering::Relaxed),
            "Topgrade update interrupted"
        );
        Ok(())
    }

    fn handle_signals() -> Result<()> {
        // SAFETY: The handler only stores to a lock-free atomic flag.
        unsafe {
            for number in [libc::SIGINT, libc::SIGTERM, libc::SIGHUP] {
                let old = libc::signal(number, signal as *const () as libc::sighandler_t);
                ensure!(
                    old != libc::SIG_ERR,
                    "Could not watch for updater termination"
                );
            }
        }
        Ok(())
    }

    fn output(command: &mut Command, action: &str) -> Result<Output> {
        let result = command.output().with_context(|| action.to_owned())?;
        ensure!(
            result.status.success(),
            "{action} failed ({}): {}",
            result.status,
            String::from_utf8_lossy(&result.stderr).trim()
        );
        Ok(result)
    }

    fn status(command: &mut Command, action: &str) -> Result<()> {
        interrupted()?;
        ensure!(
            command
                .status()
                .with_context(|| action.to_owned())?
                .success(),
            "{action} failed"
        );
        interrupted()
    }

    fn git_command(checkout: &Path) -> Command {
        let mut command = Command::new("/usr/bin/git");
        command.current_dir(checkout).arg("--no-replace-objects");
        command
    }

    pub(super) fn git(checkout: &Path, args: &[&str]) -> Result<String> {
        let result = output(
            git_command(checkout).args(args),
            "Inspect Studio tracking branch",
        )?;
        Ok(String::from_utf8(result.stdout)?.trim().to_owned())
    }

    fn clean(checkout: &Path) -> Result<()> {
        ensure!(
            git(
                checkout,
                &["status", "--porcelain=v1", "--untracked-files=all"]
            )?
            .is_empty(),
            "The Studio checkout has local changes; preserve them before updating"
        );
        let state = git(
            checkout,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "MERGE_HEAD",
                "--git-path",
                "CHERRY_PICK_HEAD",
                "--git-path",
                "REVERT_HEAD",
                "--git-path",
                "rebase-merge",
                "--git-path",
                "rebase-apply",
                "--git-path",
                "sequencer",
            ],
        )?;
        for path in state.lines() {
            ensure!(
                entry(Path::new(path))?.is_none(),
                "The Studio checkout has an unfinished Git operation"
            );
        }
        Ok(())
    }

    fn tracked(checkout: &Path, refresh: bool) -> Result<(String, String)> {
        ensure!(
            checkout.is_absolute()
                && checkout.canonicalize()? == checkout
                && checkout.to_str()
                    == Some(git(checkout, &["rev-parse", "--show-toplevel"])?.as_str()),
            "Expected a canonical absolute Studio checkout"
        );
        clean(checkout)?;
        let branch = git(checkout, &["symbolic-ref", "--quiet", "HEAD"])?;
        let remote = git(
            checkout,
            &["for-each-ref", "--format=%(upstream:remotename)", &branch],
        )?;
        ensure!(
            !remote.is_empty() && !remote.starts_with('-'),
            "The Studio branch has no tracking remote"
        );
        let upstream = git(
            checkout,
            &["rev-parse", "--symbolic-full-name", "@{upstream}"],
        )?;
        let remote_ref = git(
            checkout,
            &["for-each-ref", "--format=%(upstream:remoteref)", &branch],
        )?;
        ensure!(
            remote_ref.starts_with("refs/heads/"),
            "Expected a tracked Studio branch"
        );
        let head = git(checkout, &["rev-parse", "HEAD^{commit}"])?;
        if refresh {
            status(
                git_command(checkout).args([
                    "fetch",
                    "--no-tags",
                    "--no-recurse-submodules",
                    &remote,
                    &remote_ref,
                ]),
                "Fetch the configured Studio tracking remote",
            )?;
            clean(checkout)?;
            ensure!(
                git(checkout, &["symbolic-ref", "--quiet", "HEAD"])? == branch
                    && git(
                        checkout,
                        &["rev-parse", "--symbolic-full-name", "@{upstream}"]
                    )? == upstream
                    && git(checkout, &["rev-parse", "HEAD^{commit}"])? == head,
                "The checkout or tracking branch changed during fetch"
            );
        }
        let revision = git(
            checkout,
            &["rev-parse", "--verify", &format!("{upstream}^{{commit}}")],
        )?;
        ensure!(hexadecimal(&revision, 40), "Invalid tracked Studio commit");
        if refresh {
            ensure!(
                git(checkout, &["rev-parse", "FETCH_HEAD^{commit}"])? == revision,
                "Configured tracking ref does not match the fetched Studio branch"
            );
        }
        output(
            git_command(checkout).args(["merge-base", "--is-ancestor", &head, &revision]),
            "Require the tracked Studio revision to be a fast-forward",
        )?;
        if refresh && head != revision {
            status(
                git_command(checkout).args(["merge", "--ff-only", "--no-autostash", &revision]),
                "Fast-forward the clean Studio checkout",
            )?;
            clean(checkout)?;
            ensure!(
                git(checkout, &["rev-parse", "HEAD"])? == revision,
                "Studio HEAD changed during update"
            );
        }
        let tree = git(
            checkout,
            &["rev-parse", &format!("{revision}:components/topgrade")],
        )?;
        ensure!(hexadecimal(&tree, 40), "Invalid Topgrade component tree");
        Ok((revision, tree))
    }

    fn entry(path: &Path) -> Result<Option<fs::Metadata>> {
        match path.symlink_metadata() {
            Ok(meta) => Ok(Some(meta)),
            Err(error) if error.kind() == ErrorKind::NotFound => Ok(None),
            Err(error) => Err(error.into()),
        }
    }

    fn checked_launcher(home: &Path) -> Result<PathBuf> {
        let uid = home.metadata()?.uid();
        let mut directory = home.to_path_buf();
        for name in [".local", "bin"] {
            directory.push(name);
            match fs::DirBuilder::new().mode(0o700).create(&directory) {
                Ok(()) => (),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => (),
                Err(error) => return Err(error.into()),
            }
            let metadata = directory.symlink_metadata()?;
            ensure!(
                metadata.is_dir()
                    && metadata.uid() == uid
                    && metadata.mode() & 0o022 == 0
                    && directory.canonicalize()? == directory,
                "Expected a real user-owned launcher directory: {}",
                directory.display()
            );
        }
        Ok(directory.join("topgrade"))
    }

    fn binary_file(path: &Path, uid: u32) -> Result<fs::File> {
        let file = studio_core::input::open_regular(path)?;
        let meta = file.metadata()?;
        ensure!(
            meta.is_file()
                && meta.uid() == uid
                && meta.nlink() == 1
                && meta.mode() & 0o111 != 0
                && meta.mode() & 0o022 == 0,
            "Unsafe Topgrade executable: {}",
            path.display()
        );
        Ok(file)
    }

    fn read_receipt(file: &fs::File) -> Result<Option<Receipt>> {
        let mut bytes = vec![0u8; ENGINE_RECEIPT_LIMIT];
        // SAFETY: The open descriptor and the writable buffer stay live for the syscall.
        let size = unsafe {
            libc::fgetxattr(
                file.as_raw_fd(),
                RECEIPT_XATTR.as_ptr(),
                bytes.as_mut_ptr().cast(),
                bytes.len(),
                0,
                0,
            )
        };
        if size < 0 {
            let error = io::Error::last_os_error();
            if error.raw_os_error() == Some(libc::ENOATTR) {
                return Ok(None);
            }
            return Err(error).context("Read Topgrade executable receipt");
        }
        bytes.truncate(usize::try_from(size)?);
        Ok(Some(
            Receipt::decode(&bytes).context("Invalid Topgrade executable receipt")?,
        ))
    }

    fn write_receipt(file: &fs::File, receipt: &Receipt) -> Result<()> {
        receipt.validate()?;
        let bytes = serde_json::to_vec(receipt)?;
        // SAFETY: The open descriptor and the immutable byte buffer stay live for the syscall.
        let result = unsafe {
            libc::fsetxattr(
                file.as_raw_fd(),
                RECEIPT_XATTR.as_ptr(),
                bytes.as_ptr().cast(),
                bytes.len(),
                0,
                libc::XATTR_CREATE,
            )
        };
        if result != 0 {
            return Err(io::Error::last_os_error())
                .context("Write staged Topgrade executable receipt");
        }
        ensure!(
            read_receipt(file)?.as_ref() == Some(receipt),
            "Staged Topgrade receipt failed readback"
        );
        Ok(())
    }

    fn receipt(binary: &Path, revision: &str, tree: &str, manifest: &Path) -> Result<Receipt> {
        let (profile_version, profile_sha256, assets) = profile::receipt_assets(manifest, &ASSETS)?;
        ensure!(
            sha256_file(manifest)? == profile_sha256,
            "Profile manifest changed after receipt inspection"
        );
        Ok(Receipt {
            schema_version: 1,
            studio_commit: revision.to_owned(),
            component_tree: tree.to_owned(),
            binary_sha256: sha256_file(binary)?,
            profile_sha256,
            profile_version,
            assets,
        })
    }

    fn export_tracked_source(checkout: &Path, revision: &str, stage: &Path) -> Result<PathBuf> {
        let source = stage.join("source");
        fs::create_dir(&source)?;
        let archive = stage.join("source.tar");
        status(
            git_command(checkout)
                .args(["archive", "--format=tar", "--output"])
                .arg(&archive)
                .arg(revision),
            "Export tested objects from the exact Studio commit",
        )?;
        status(
            Command::new("/usr/bin/tar")
                .arg("-xf")
                .arg(&archive)
                .arg("-C")
                .arg(&source),
            "Extract the tracked Studio source",
        )?;
        Ok(source)
    }

    // A configured Cargo target changes the layout even on a native build.
    // The private stage must contain a single release binary for this host.
    fn native_cli_output(target: &Path) -> Result<PathBuf> {
        const OUTPUT: &str = "topgrade-release/topgrade";
        let native = target.join(NATIVE_TARGET);
        let compiled = native.join(OUTPUT);
        ensure!(
            entry(&compiled)?.is_some_and(|meta| meta.is_file()),
            "Missing {NATIVE_TARGET} Topgrade output"
        );
        ensure!(
            entry(&target.join(OUTPUT))?.is_none(),
            "Unexpected host copy of Topgrade"
        );
        for dir in fs::read_dir(target)? {
            let dir = dir?;
            if dir.path() != native && dir.file_type()?.is_dir() {
                ensure!(
                    entry(&dir.path().join(OUTPUT))?.is_none(),
                    "Unexpected second target for Topgrade"
                );
            }
        }
        Ok(compiled)
    }

    // Cargo may hard-link its final binary to the artifact directory. The installable
    // copy must have its own inode so its receipt can never modify a build artifact.
    fn stage_compiler_output(compiled: &Path, binary: &Path) -> Result<()> {
        ensure!(
            compiled.canonicalize()? == compiled,
            "Unexpected compiler output path"
        );
        let mut input = studio_core::input::open(
            compiled,
            studio_deployment::maintenance::MAX_ENGINE_BYTES,
            studio_core::input::Access::Snapshot,
        )?;
        let before = input.metadata()?;
        ensure!(
            before.is_file()
                && before.mode() & 0o111 != 0
                && before.len() <= studio_deployment::maintenance::MAX_ENGINE_BYTES,
            "Invalid compiler output"
        );
        let mut dest = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(binary)?;
        let copied = io::copy(
            &mut Read::by_ref(&mut input).take(before.len() + 1),
            &mut dest,
        )?;
        input.rewind()?;
        let hash = studio_core::input::sha256(input, before.len())?;
        ensure!(
            copied == before.len()
                && same_entry(Some(&before), entry(compiled)?.as_ref())
                && hash == sha256_file(binary)?,
            "Staged Topgrade executable differs from the compiler output"
        );
        Ok(())
    }

    // Keep the activation lock throughout. The integration binaries take the
    // account-wide maintenance lock themselves, even with a disposable HOME.
    fn test_cli(
        maintenance: &mut fs::File,
        tests: impl FnOnce() -> Result<()>,
        reacquire: impl FnOnce() -> Result<fs::File>,
    ) -> Result<()> {
        maintenance
            .unlock()
            .context("Yield maintenance lock to CLI tests")?;
        tests()?;
        // Re-open and validate the current lock file and pending journals.
        // Contention or an interrupted run must prevent activation.
        *maintenance = reacquire().context("Recheck maintenance state after CLI tests")?;
        Ok(())
    }

    fn prepare(
        checkout: &Path,
        revision: &str,
        tree: &str,
        stage: &Path,
        home: &Path,
        maintenance: &mut fs::File,
    ) -> Result<Prepared> {
        let source = export_tracked_source(checkout, revision, stage)?;
        // Tests run as the installer user, but must not load their live profile.
        let sandbox = stage.join("test-home");
        fs::create_dir(&sandbox)?;
        let isolate = |cmd: &mut Command| {
            cmd.env("HOME", &sandbox)
                .env("XDG_CONFIG_HOME", sandbox.join(".config"))
                .env("XDG_CACHE_HOME", sandbox.join(".cache"))
                .env("XDG_DATA_HOME", sandbox.join(".local/share"))
                .env("XDG_STATE_HOME", sandbox.join(".local/state"));
            for (key, default) in [("RUSTUP_HOME", ".rustup"), ("CARGO_HOME", ".cargo")] {
                if std::env::var_os(key).is_none() {
                    cmd.env(key, home.join(default));
                }
            }
        };
        let mut brew = Command::new("/opt/homebrew/bin/brew");
        isolate(&mut brew);
        status(
            brew.current_dir(&source)
                .args(["ruby", "scripts/test_jpeg_xl_transaction.rb"])
                .env("HOMEBREW_NO_AUTO_UPDATE", "1")
                .env("HOMEBREW_NO_INSTALL_FROM_API", "1"),
            "Test the Homebrew dependency transaction",
        )?;
        let component = source.join("components/topgrade");
        let target = stage.join("target");
        let run_cargo = |args: &[&str], action| -> Result<()> {
            let mut cargo = Command::new(home.join(".cargo/bin/cargo"));
            isolate(&mut cargo);
            status(
                cargo
                    .current_dir(&source)
                    .arg("+nightly")
                    .args(args)
                    .args(["--target", NATIVE_TARGET])
                    .args(["--locked", "--package", "topgrade", "--target-dir"])
                    .arg(&target)
                    .env("CARGO_BUILD_BUILD_DIR", &target)
                    .env("HOMEBREW_NO_AUTO_UPDATE", "1"),
                action,
            )
        };
        run_cargo(&["test", "--no-run"], "Compile the tracked Topgrade tests")?;
        test_cli(
            maintenance,
            || run_cargo(&["test"], "Test the tracked Topgrade component"),
            acquire_mutation_lock,
        )?;
        run_cargo(
            &[
                "build",
                "--profile",
                "topgrade-release",
                "--bin",
                "topgrade",
            ],
            "Build Topgrade with Rustup Nightly",
        )?;
        let compiled = native_cli_output(&target)?;
        let binary = stage.join("topgrade");
        stage_compiler_output(&compiled, &binary)?;
        let profile = component.join(PROFILE);
        let manifest = profile.join("manifest.json");
        let blob = git(
            checkout,
            &["rev-parse", &format!("{tree}:{PROFILE}/manifest.json")],
        )?;
        ensure!(
            git(
                checkout,
                &[
                    "hash-object",
                    "--no-filters",
                    manifest.to_str().context("Invalid profile path")?
                ]
            )? == blob,
            "Staged profile manifest differs from the tracked component"
        );
        ensure!(
            tracked(checkout, false)? == (revision.to_owned(), tree.to_owned()),
            "Studio tracking state changed during the Topgrade build"
        );
        Ok(Prepared {
            receipt: receipt(&binary, revision, tree, &manifest)?,
            binary,
            profile: Some(profile),
        })
    }

    fn same_entry(old: Option<&fs::Metadata>, now: Option<&fs::Metadata>) -> bool {
        match (old, now) {
            (Some(a), Some(b)) => {
                a.dev() == b.dev()
                    && a.ino() == b.ino()
                    && a.mode() == b.mode()
                    && a.ctime() == b.ctime()
                    && a.ctime_nsec() == b.ctime_nsec()
            }
            (None, None) => true,
            _ => false,
        }
    }

    fn active_receipt(launcher: &Path, uid: u32) -> Result<Option<Receipt>> {
        if entry(launcher)?.is_none_or(|meta| meta.is_symlink()) {
            return Ok(None);
        }
        let file = binary_file(launcher, uid)?;
        let receipt = read_receipt(&file)?;
        if let Some(saved) = &receipt {
            ensure!(
                sha256_file(launcher)? == saved.binary_sha256,
                "Installed Topgrade does not match its recorded identity"
            );
        }
        Ok(receipt)
    }

    fn required_ancestor(receipt: &Receipt) -> Result<&str> {
        ensure!(
            hexadecimal(&receipt.studio_commit, 40),
            "Invalid installed Topgrade provenance"
        );
        // Private data was removed from the old Studio history before the fork handover.
        // Only the verified final installation may cross that boundary.
        if receipt.studio_commit == LAST_STUDIO_COMMIT {
            ensure!(
                receipt.component_tree == LAST_STUDIO_COMPONENT,
                "Unexpected final Studio component"
            );
            return Ok(FORK_HANDOVER);
        }
        Ok(&receipt.studio_commit)
    }

    #[derive(Clone, Copy)]
    enum ProfileAction<'a> {
        Apply(&'a str),
        Preserve(&'a Receipt),
    }

    fn install_rolling(
        home: &Path,
        revision: &str,
        tree: &str,
        profile: ProfileAction<'_>,
        build: impl FnOnce(&Path) -> Result<Prepared>,
    ) -> Result<bool> {
        let launcher = checked_launcher(home)?;
        let uid = home.metadata()?.uid();
        let original = entry(&launcher)?;
        ensure!(
            original
                .as_ref()
                .is_none_or(|meta| meta.uid() == uid && (meta.is_file() || meta.is_symlink())),
            "Unsafe installed Topgrade entry"
        );
        let active = active_receipt(&launcher, uid)?;
        let expected = match profile {
            ProfileAction::Apply(digest) => digest,
            ProfileAction::Preserve(saved) => {
                ensure!(
                    active.as_ref() == Some(saved) && saved.validate().is_ok(),
                    "CLI-only update requires an intact managed predecessor"
                );
                &saved.profile_sha256
            }
        };
        if active.is_some_and(|r| {
            r.studio_commit == revision && r.component_tree == tree && r.profile_sha256 == expected
        }) {
            fs::File::open(launcher.parent().context("Missing launcher parent")?)?.sync_all()?;
            return Ok(false);
        }

        let parent = launcher.parent().context("Missing launcher parent")?;
        let stage = tempfile::Builder::new()
            .prefix(".studio-topgrade-")
            .tempdir_in(parent)?;
        let mut prepared = build(stage.path())?;
        interrupted()?;
        if let ProfileAction::Preserve(saved) = profile {
            // Keep the old proof as-is. Only a full update can attest new settings.
            prepared
                .receipt
                .profile_sha256
                .clone_from(&saved.profile_sha256);
            prepared.receipt.profile_version = saved.profile_version;
            prepared.receipt.assets.clone_from(&saved.assets);
            prepared.profile = None;
        }
        let binary = &prepared.binary;
        ensure!(
            binary.starts_with(stage.path()) && binary.canonicalize()? == *binary,
            "Prepared executable is outside staging"
        );
        let file = binary_file(binary, uid)?;
        ensure!(
            prepared.receipt.schema_version == 1
                && prepared.receipt.studio_commit == revision
                && prepared.receipt.component_tree == tree
                && prepared.receipt.profile_sha256 == expected
                && sha256_file(binary)? == prepared.receipt.binary_sha256,
            "Staged Topgrade executable failed integrity verification"
        );
        let version = output(
            Command::new(binary).arg("--version"),
            "Verify candidate CLI version",
        )?;
        ensure!(
            version.stdout.starts_with(b"topgrade "),
            "Unexpected staged Topgrade version"
        );
        let reference = output(
            Command::new(binary).arg("--config-reference"),
            "Verify candidate CLI startup",
        )?;
        ensure!(
            !reference.stdout.is_empty(),
            "No configuration reference from staged Topgrade"
        );
        write_receipt(&file, &prepared.receipt)?;
        file.sync_all()?;
        let parent_directory = fs::File::open(parent)?;
        let verify_entry = || -> Result<()> {
            interrupted()?;
            ensure!(
                same_entry(original.as_ref(), entry(&launcher)?.as_ref()),
                "Topgrade entry changed during the update"
            );
            Ok(())
        };
        verify_entry()?;

        let profile = prepared.profile.as_deref();
        let transaction = if let Some(source) = profile {
            let applied = profile::execute(source, home, &["--apply"])?;
            match applied["status"].as_str() {
                Some("installed") => Some(
                    applied["transaction"]
                        .as_str()
                        .context("Missing installed profile transaction")?
                        .to_owned(),
                ),
                Some("already-current") => None,
                _ => bail!("Unexpected profile transaction status"),
            }
        } else {
            None
        };
        let activation = (|| -> Result<()> {
            if let Some(source) = profile {
                profile::verify_installed(source, home)?;
            }
            verify_entry()?;
            fs::rename(binary, &launcher).context("Atomically replace the Topgrade executable")
        })();
        if let Err(error) = activation {
            if let (Some(source), Some(id)) = (profile, transaction.as_deref())
                && let Err(recovery) = profile::execute(source, home, &["--rollback", id])
            {
                return Err(error.context(format!("Profile recovery {id} failed: {recovery:#}")));
            }
            return Err(error);
        }
        parent_directory.sync_all().context(
            "Topgrade is active but its directory sync failed. Rerun the update to confirm persistence",
        )?;
        Ok(true)
    }

    pub(super) fn execute(args: &[String]) -> Result<()> {
        if let Some((mode, snapshot)) = args.split_first()
            && mode == "record-upstream-snapshot"
        {
            return upstream::record_snapshot(snapshot);
        }
        let [mode, checkout] = args else {
            bail!(
                "Usage: devenv-studio topgrade-engine <plan|update|verify-current|update-cli|verify-cli|check-upstream|record-upstream|export-upstream-agent> <absolute checkout>"
            );
        };
        let checkout = Path::new(checkout);
        if matches!(
            mode.as_str(),
            "check-upstream" | "record-upstream" | "export-upstream-agent"
        ) {
            return upstream::execute(mode, checkout);
        }
        ensure!(
            matches!(
                mode.as_str(),
                "plan" | "update" | "verify-current" | "update-cli" | "verify-cli"
            ),
            "Unknown engine maintenance action"
        );
        let home = account_home()?;
        if mode == "plan" {
            let (revision, tree) = tracked(checkout, false)?;
            println!(
                "Tracked Studio commit {revision}, Topgrade tree {tree}; activation path: {}",
                home.join(".local/bin/topgrade").display()
            );
            return Ok(());
        }
        let profile_hash = || {
            sha256_file(
                &checkout
                    .join("components/topgrade")
                    .join(PROFILE)
                    .join("manifest.json"),
            )
        };
        if mode == "verify-current" || mode == "verify-cli" {
            let (revision, tree) = tracked(checkout, false)?;
            let launcher = home.join(".local/bin/topgrade");
            if mode == "verify-cli" {
                let _lock = acquire_engine_activation_lock()?;
                let receipt = active_receipt(&launcher, home.metadata()?.uid())?
                    .context("No managed Topgrade CLI")?;
                ensure!(
                    receipt.studio_commit == revision && receipt.component_tree == tree,
                    "Installed CLI does not match the tracked Topgrade commit"
                );
                println!(
                    "Verified CLI at {revision}, tree {tree}, SHA-256 {}. Profile not inspected.",
                    receipt.binary_sha256
                );
                return Ok(());
            }
            let identity = studio_deployment::maintenance::verified_engine(&home, &launcher)?;
            ensure!(
                identity.profile_sha256 == profile_hash()?,
                "Profile differs from the tracked manifest. Run a full update to apply it."
            );
            ensure!(
                identity.studio_commit == revision && identity.component_tree == tree,
                "Installed Topgrade differs from the tracked Studio commit"
            );
            println!(
                "Verified {} (Studio {revision}, tree {tree}, SHA-256 {})",
                launcher.display(),
                identity.binary_sha256
            );
            return Ok(());
        }
        handle_signals()?;
        let mut maintenance = acquire_mutation_lock()?;
        let _activation = acquire_engine_activation_lock()?;
        let pending = home.join(".local/share/topgrade-rustup-head/studio-activation.pending.json");
        ensure!(
            entry(&pending)?.is_none(),
            "Pending engine activation needs review at {}",
            pending.display()
        );
        let (revision, tree) = tracked(checkout, true)?;
        let launcher = checked_launcher(&home)?;
        let active = active_receipt(&launcher, home.metadata()?.uid())?;
        if let Some(active) = &active {
            output(
                git_command(checkout).args([
                    "merge-base",
                    "--is-ancestor",
                    required_ancestor(active)?,
                    &revision,
                ]),
                "Require the tracked Studio commit to descend from the installed engine",
            )?;
        }
        let digest;
        let profile = if mode == "update-cli" {
            ProfileAction::Preserve(
                active
                    .as_ref()
                    .context("CLI-only update requires an existing managed installation")?,
            )
        } else {
            digest = profile_hash()?;
            ProfileAction::Apply(&digest)
        };
        if install_rolling(&home, &revision, &tree, profile, |stage| {
            prepare(checkout, &revision, &tree, stage, &home, &mut maintenance)
        })? {
            println!(
                "Activated {} from Studio {revision}",
                home.join(".local/bin/topgrade").display()
            );
        } else if mode == "update-cli" {
            println!("Topgrade CLI is current at {revision}");
        } else {
            profile::verify_installed(&checkout.join("components/topgrade").join(PROFILE), &home)?;
            println!("Topgrade and its profile are current at Studio {revision}");
        }
        if mode == "update-cli" {
            println!(
                "Existing profile receipt preserved. Profile files were not inspected or changed."
            );
        }
        Ok(())
    }

    #[cfg(test)]
    mod tests;
}

pub(super) fn execute(args: &[String]) -> anyhow::Result<()> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    {
        mac::execute(args)
    }
    #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
    {
        let _ = args;
        anyhow::bail!("Topgrade engine maintenance is available on Apple Silicon macOS")
    }
}
