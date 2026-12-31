//! Update the official standalone Linux bundle. The selected launcher and
//! desktop entry stay in place. Never execute a downloaded install script.
use crate::{
    ctrlc,
    error::{NoAutomaticRetry, SkipStep},
    execution_context::RunType,
    executor::{Executor, ExecutorOutput},
    maintenance::{https, state, tar},
    terminal::print_separator,
    utils::require,
};
use color_eyre::eyre::{Context, ContextCompat, Result, bail, ensure};
use semver::Version;
use std::{
    collections::BTreeSet,
    fs::{self, File},
    io::{BufRead, BufReader, Read, Seek},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    time::Duration,
};
use studio_core::{
    input::{SelectedFile, open_program, user_directory},
    output::{Directories, user_directories},
};

const REPO: &str = "zed-industries/zed";
const DOWNLOAD: u64 = 512 << 20;
const EXPANDED: u64 = 2 << 30;

#[derive(Clone, Copy, PartialEq, Debug)]
enum Channel {
    Stable,
    Preview,
}
impl Channel {
    fn name(self) -> &'static str {
        match self {
            Self::Stable => "stable",
            Self::Preview => "preview",
        }
    }
    fn bundle(self) -> &'static str {
        match self {
            Self::Stable => "zed.app",
            Self::Preview => "zed-preview.app",
        }
    }
    fn tag(self, version: &Version) -> String {
        match self {
            Self::Stable => format!("v{version}"),
            Self::Preview => format!("v{version}-pre"),
        }
    }
}

fn version(value: &str) -> Result<Version> {
    let version = Version::parse(value)?;
    ensure!(
        version.pre.is_empty() && version.build.is_empty() && version.to_string() == value,
        "Invalid Zed release version"
    );
    Ok(version)
}

fn reported(channel: Channel, stdout: &str, editor: &Path) -> Result<Version> {
    ensure!(
        stdout.lines().count() == 1 && !stdout.contains('\0'),
        "Incomplete Zed version probe"
    );
    let (info, path) = stdout
        .strip_suffix('\n')
        .unwrap_or(stdout)
        .split_once(" – ")
        .context("Incomplete Zed version or editor path")?;
    ensure!(editor.to_str() == Some(path), "Zed reported a different editor");
    let mut words = info.split_whitespace();
    ensure!(words.next() == Some("Zed"), "Unexpected Zed CLI");
    if channel == Channel::Preview {
        ensure!(words.next() == Some("preview"), "Zed channel changed");
    }
    let found = version(words.next().context("Missing Zed version")?)?;
    if let Some(commit) = words.next() {
        ensure!(
            (7..=40).contains(&commit.len())
                && studio_core::revision::valid_hex(commit, commit.len())
                && words.next().is_none(),
            "Unexpected Zed build identity"
        );
    }
    Ok(found)
}

struct Target {
    version: Version,
    tag: String,
    file: String,
    url: String,
}

fn target(channel: Channel, arch: &str, bytes: &[u8]) -> Result<Target> {
    #[derive(serde::Deserialize)]
    struct Release {
        version: String,
        url: String,
    }
    let release: Release = crate::strict_json::decode(bytes)?;
    let version = version(&release.version)?;
    let tag = channel.tag(&version);
    ensure!(matches!(arch, "x86_64" | "aarch64"), "Unsupported Zed architecture");
    let file = format!("zed-linux-{arch}.tar.gz");
    let url = format!("https://github.com/{REPO}/releases/download/{tag}/{file}");
    ensure!(release.url == url, "Unexpected Zed asset for this platform or channel");
    Ok(Target {
        version,
        tag,
        file,
        url,
    })
}

struct Bundle {
    cli: SelectedFile,
    editor: SelectedFile,
}

fn native(path: &Path) -> Result<()> {
    let mut header = [0u8; 20];
    open_program(path)?.read_exact(&mut header)?;
    let arch = match std::env::consts::ARCH {
        "x86_64" => 62,
        "aarch64" => 183,
        _ => bail!("Unsupported Zed architecture"),
    };
    ensure!(
        &header[..7] == b"\x7fELF\x02\x01\x01"
            && matches!(u16::from_le_bytes([header[16], header[17]]), 2 | 3)
            && u16::from_le_bytes([header[18], header[19]]) == arch,
        "Expected a native Linux Zed executable"
    );
    Ok(())
}

impl Bundle {
    fn inspect(app: &Path) -> Result<Self> {
        user_directory(app, false)?;
        let select = |folder: &str, name: &str| -> Result<SelectedFile> {
            let file = user_directories(app, Path::new(folder), Directories::Require)?.join(name);
            let selected = SelectedFile::exact_program(&file)?;
            native(&file)?;
            selected.check(&file)?;
            Ok(selected)
        };
        Ok(Self {
            cli: select("bin", "zed")?,
            editor: select("libexec", "zed-editor")?,
        })
    }

    fn check(&self, app: &Path) -> Result<()> {
        self.cli.check(&app.join("bin/zed"))?;
        self.editor.check(&app.join("libexec/zed-editor"))?;
        Ok(())
    }

    fn probe(&self, app: &Path, channel: Channel) -> Result<Version> {
        self.check(app)?;
        ctrlc::check()?;
        let mut cmd = RunType::Wet.execute(self.cli.path());
        if let Executor::Wet(raw) = &mut cmd {
            raw.env_clear()
                .env("PATH", "/usr/bin:/bin")
                .env("HOME", app)
                .current_dir(app);
        }
        let ExecutorOutput::Wet(output) =
            cmd.arg("--version")
                .limited_output(Duration::from_secs(20), 16 * 1024, None)?
        else {
            bail!("Zed version check did not run")
        };
        self.check(app)?;
        ctrlc::check()?;
        ensure!(
            output.status.success() && output.stderr.is_empty(),
            "Zed version check failed ({})",
            output.status
        );
        reported(channel, std::str::from_utf8(&output.stdout)?, self.editor.path())
    }
}

fn linked(link: &Path, app: &Path) -> Result<()> {
    let raw = fs::read_link(link)?;
    ensure!(
        raw == app.join("bin/zed")
            || raw
                == Path::new("..")
                    .join(app.file_name().context("Missing app name")?)
                    .join("bin/zed"),
        "Zed launcher changed"
    );
    ensure!(
        link.canonicalize()? == app.join("bin/zed").canonicalize()?,
        "Unexpected Zed launcher target"
    );
    Ok(())
}

fn extract(file: &File, stage: &Path, channel: Channel) -> Result<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let mut decoder = flate2::bufread::GzDecoder::new(BufReader::new(file));
    let mut archive = ::tar::Archive::new(&mut decoder);
    let mut seen = BTreeSet::new();
    let mut remaining = EXPANDED;
    let bundle = channel.bundle();
    // Official bundles use short ordinary names. Process headers raw so
    // no extension can request an unbounded allocation or replace a name.
    for entry in archive.entries()?.raw(true) {
        ctrlc::check()?;
        let entry = entry?;
        let name = tar::inspect(&entry, &mut seen, 4096)?;
        let path = Path::new(&name);
        ensure!(path.starts_with(bundle), "Different top-level Zed application");
        if entry.header().entry_type().is_dir() {
            user_directories(stage, path, Directories::Create)?;
            continue;
        }
        ensure!(name != bundle, "Expected a Zed bundle directory");
        let parent = user_directories(
            stage,
            path.parent().context("Missing Zed member parent")?,
            Directories::Create,
        )?;
        let target = parent.join(path.file_name().context("Missing Zed member")?);
        let mode = if entry.header().mode()? & 0o111 == 0 {
            0o644
        } else {
            0o755
        };
        let mut output = File::options().create_new(true).write(true).mode(0o600).open(&target)?;
        let size = entry.size();
        studio_core::archive::copy_exact(entry, size, &mut output, &mut remaining, ctrlc::interrupted)?;
        output.set_permissions(fs::Permissions::from_mode(mode))?;
        output.sync_all()?;
    }
    // Drain the normal zero padding and verify the gzip footer. Refuse a
    // second stream, truncated end blocks or a hidden second archive.
    let mut tail = Vec::new();
    decoder.by_ref().take(65537).read_to_end(&mut tail)?;
    ensure!(
        (512..=65536).contains(&tail.len())
            && tail.len().is_multiple_of(512)
            && tail.iter().all(|b| *b == 0)
            && decoder.into_inner().fill_buf()?.is_empty(),
        "Invalid Zed archive ending"
    );
    Ok(stage.join(bundle))
}

struct Installation {
    root: PathBuf,
    link: PathBuf,
    channel: Channel,
    current: Bundle,
    previous: (u64, u64),
}

impl Installation {
    fn select(root: PathBuf, link: PathBuf) -> Result<Self> {
        let unmanaged = || SkipStep("Not a supported standalone stable or preview Zed launcher".into());
        if link != root.join("bin/zed") || !link.is_symlink() {
            return Err(unmanaged().into());
        }
        user_directories(&root, Path::new("bin"), Directories::Require)?;
        let channel = [Channel::Stable, Channel::Preview]
            .into_iter()
            .find(|channel| linked(&link, &root.join(channel.bundle())).is_ok())
            .ok_or_else(unmanaged)?;
        let app = root.join(channel.bundle());
        Ok(Self {
            root,
            link,
            channel,
            current: Bundle::inspect(&app)?,
            previous: state::directory_id(&app)?,
        })
    }

    fn install(&self, mut file: File, expected: &str, wanted: &Version) -> Result<()> {
        use std::os::unix::fs::PermissionsExt;
        let app = self.root.join(self.channel.bundle());
        let size = file.metadata()?.len();
        ensure!((1..=DOWNLOAD).contains(&size), "Unexpected Zed archive size");
        file.rewind()?;
        ensure!(
            studio_core::input::sha256(&file, size)? == expected,
            "Zed release SHA-256 mismatch"
        );
        file.rewind()?;
        ctrlc::check()?;
        user_directory(&self.root, false)?;
        let stage = tempfile::Builder::new()
            .prefix(".topgrade-zed-")
            .permissions(fs::Permissions::from_mode(0o700))
            .tempdir_in(&self.root)?;
        let candidate = extract(&file, stage.path(), self.channel)?;
        let staged = Bundle::inspect(&candidate)?;
        let cli = staged.cli.path().symlink_metadata()?;
        let editor = staged.editor.path().symlink_metadata()?;
        ensure!(
            staged.probe(&candidate, self.channel)? == *wanted,
            "Unexpected staged Zed version"
        );
        self.current.check(&app)?;
        linked(&self.link, &app)?;
        ctrlc::check()?;
        state::publish_runtime("Zed", stage, &candidate, &app, Some(self.previous), || {
            linked(&self.link, &app)?;
            let active = Bundle::inspect(&app)?;
            ensure!(
                studio_core::input::unchanged(&cli, &active.cli.path().symlink_metadata()?)?
                    && studio_core::input::unchanged(&editor, &active.editor.path().symlink_metadata()?)?,
                "Zed executables changed during activation"
            );
            ensure!(
                active.probe(&app, self.channel)? == *wanted,
                "Unexpected installed Zed version"
            );
            linked(&self.link, &app)
        })
    }

    fn update(&self, mode: RunType, arch: &str) -> Result<()> {
        let channel = self.channel;
        let installed = self.current.probe(&self.root.join(channel.bundle()), channel)?;
        if mode.dry() {
            println!(
                "Would check the Zed {} channel for updates to {installed} ({arch})",
                channel.name()
            );
            return Ok(());
        }
        let web = https::client(Duration::from_secs(30), &[])?;
        let get = |url: &str, limit| https::retry_read(|| https::bytes(web.get(url).send(), limit), ctrlc::backoff);
        let metadata = get(
            &format!(
                "https://cloud.zed.dev/releases/{}/latest/asset?asset=zed&os=linux&arch={arch}",
                channel.name()
            ),
            16 * 1024,
        )?;
        let selected = target(channel, arch, &metadata)?;
        if installed >= selected.version {
            self.current.check(&self.root.join(channel.bundle()))?;
            println!("Zed is up-to-date ({installed})");
            return Ok(());
        }
        let page = get(
            &format!("https://github.com/{REPO}/releases/expanded_assets/{}", selected.tag),
            4 << 20,
        )?;
        let hashes = studio_core::https::github_page_digests(REPO, &selected.tag, std::str::from_utf8(&page)?)?;
        let hash = hashes.get(&selected.file).context("Missing Zed release SHA-256")?;
        let releases = https::client(Duration::from_secs(300), studio_core::https::GITHUB_ASSETS)?;
        let mut file = tempfile::tempfile_in(&self.root)?;
        ctrlc::check()?;
        let response = https::checked(releases.get(&selected.url).send(), DOWNLOAD)?;
        https::copy_response(response, &mut file, DOWNLOAD)?;
        file.sync_all()?;
        self.install(file, hash, &selected.version)?;
        println!("Verified Zed {} {}", channel.name(), selected.version);
        Ok(())
    }
}

pub(super) fn run(mode: RunType) -> Result<()> {
    let arch = std::env::consts::ARCH;
    if !matches!(arch, "x86_64" | "aarch64") {
        return Err(SkipStep(format!("No Zed build for the {arch} architecture")).into());
    }
    let selected = Installation::select(crate::HOME_DIR.join(".local"), require("zed")?)?;
    print_separator("Zed");
    selected
        .update(mode, arch)
        .wrap_err(NoAutomaticRetry("Zed update failed".into()))
}

#[cfg(test)]
mod tests {
    use super::*;
    use flate2::{Compression, write::GzEncoder};
    use std::{env, os::unix::fs::symlink};

    #[test]
    fn channel_and_asset_are_pinned_together() -> Result<()> {
        for (channel, tag, report) in [
            (Channel::Stable, "v1.2.3", "Zed 1.2.3 abcdef0  – /tmp/合成 editor"),
            (
                Channel::Preview,
                "v1.2.3-pre",
                "Zed preview 1.2.3 abcdef0  – /tmp/合成 editor",
            ),
        ] {
            for arch in ["aarch64", "x86_64"] {
                let json = format!(
                    r#"{{"version":"1.2.3","url":"https://github.com/{REPO}/releases/download/{tag}/zed-linux-{arch}.tar.gz"}}"#
                );
                let selected = target(channel, arch, json.as_bytes())?;
                let path = Path::new("/tmp/合成 editor");
                assert_eq!(selected.version, reported(channel, report, path)?);
                assert!(reported(channel, report, Path::new("/tmp/other")).is_err());
                assert!(reported(channel, &report.replace("abcdef0", "garbage"), path).is_err());
                for invalid in [
                    json.replace("1.2.3\",\"", "1.2.4\",\""),
                    json.replace(arch, "ppc"),
                    json.replace("github.com", "other.invalid"),
                    json.replace("url\"", r#"u\u0072l":"extra","url""#),
                    json.replace("v1.", "v2."),
                    json.replace(".gz", ".gz?token=fixture"),
                ] {
                    assert!(target(channel, arch, invalid.as_bytes()).is_err());
                }
            }
            for wrong in [
                "Zed nightly 1.2.3",
                "Zed dev 1.2.3",
                "Zed 1.2.3-pre",
                "Zed 1.2.3\nwarning",
                "Zed 1.2.3+extra",
            ] {
                assert!(reported(channel, &format!("{wrong} – /tmp/editor"), Path::new("/tmp/editor")).is_err());
            }
        }
        Ok(())
    }

    fn archive(members: &[(&str, &[u8])]) -> Result<File> {
        let mut builder = ::tar::Builder::new(GzEncoder::new(tempfile::tempfile()?, Compression::fast()));
        for &(path, contents) in members {
            let mut header = ::tar::Header::new_gnu();
            header.set_mode(0o755);
            header.set_size(contents.len() as u64);
            header.set_cksum();
            builder.append_data(&mut header, path, contents)?;
        }
        let mut file = builder.into_inner()?.finish()?;
        file.rewind()?;
        Ok(file)
    }

    #[test]
    fn extraction_requires_a_single_complete_regular_bundle() -> Result<()> {
        use std::io::Write;
        let fail = |input: &File| -> Result<()> {
            let root = tempfile::tempdir()?;
            assert!(extract(input, root.path(), Channel::Stable).is_err());
            Ok(())
        };
        let entry = ("zed.app/bin/zed", &b"binary"[..]);
        fail(&archive(&[entry, entry])?)?;
        fail(&archive(&[("zed-preview.app/bin/zed", b"binary")])?)?;
        let mut trailing = archive(&[entry])?;
        trailing.seek(std::io::SeekFrom::End(0))?;
        trailing.write_all(b"extra")?;
        trailing.rewind()?;
        fail(&trailing)?;
        let truncated = archive(&[entry])?;
        truncated.set_len(truncated.metadata()?.len() - 3)?;
        fail(&truncated)?;
        let mut links = ::tar::Builder::new(GzEncoder::new(tempfile::tempfile()?, Compression::fast()));
        let mut header = ::tar::Header::new_gnu();
        header.set_entry_type(::tar::EntryType::Symlink);
        header.set_size(0);
        links.append_link(&mut header, entry.0, "outside")?;
        let mut linked = links.into_inner()?.finish()?;
        linked.rewind()?;
        fail(&linked)?;
        Ok(())
    }

    #[test]
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
    fn local_bundle_rejects_corruption_and_rolls_back_a_false_success() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().join("合成 home/.local");
        let app = root.join("zed.app");
        let link = root.join("bin/zed");
        let cli = app.join("bin/zed");
        let editor = app.join("libexec/zed-editor");
        for path in [&link, &cli, &editor] {
            fs::create_dir_all(path.parent().unwrap())?;
        }
        #[expect(clippy::disallowed_methods, reason = "compile only the local Zed fixture")]
        let result = std::process::Command::new(env::var_os("RUSTC").unwrap_or_else(|| "rustc".into()))
            .args(["--edition=2024", "tests/fixtures/zed.rs", "-C", "strip=symbols", "-o"])
            .arg(&cli)
            .status()?;
        ensure!(result.success(), "Compiling Zed fixture failed");
        fs::copy(&cli, &editor)?;
        symlink(&cli, &link)?;
        fs::write(app.join("versions"), b"1.0.0 1.0.0")?;
        let selected = Installation::select(root.clone(), link.clone())?;
        let original = selected.previous;
        let exe = fs::read(&cli)?;
        let wanted = version("1.2.3")?;
        for (versions, good_hash, ok) in [
            ("1.2.3 1.2.3", false, false),
            ("1.2.2 1.2.3", true, false),
            ("1.2.3 1.2.4", true, false),
            ("1.2.3 1.2.3", true, true),
        ] {
            let file = archive(&[
                ("zed.app/bin/zed", &exe),
                ("zed.app/libexec/zed-editor", &exe),
                ("zed.app/versions", versions.as_bytes()),
            ])?;
            let digest = studio_core::input::sha256(&file, file.metadata()?.len())?;
            let result = selected.install(file, if good_hash { &digest } else { "bad" }, &wanted);
            assert_eq!(result.is_ok(), ok, "{versions} {result:?}");
            if !ok {
                assert_eq!(state::directory_id(&app)?, original);
                assert_eq!(fs::read(app.join("versions"))?, b"1.0.0 1.0.0");
            }
        }
        assert_eq!(fs::read(app.join("versions"))?, b"1.2.3 1.2.3");
        let retained = fs::read_dir(&root)?
            .flatten()
            .filter(|e| e.file_name().to_string_lossy().starts_with(".topgrade-zed-"))
            .collect::<Vec<_>>();
        assert_eq!(retained.len(), 1);
        assert_eq!(state::directory_id(&retained[0].path().join("zed.app"))?, original);
        assert_eq!(fs::read_link(link)?, cli);
        Ok(())
    }
}
