//! Native equivalents of the managed linkage audit and tool-version report.
use super::{account_home, command};
use crate::{command::CommandExt, error::NoAutomaticRetry, utils::which};
use color_eyre::eyre::{Context, Result, bail, ensure};
use std::{
    path::{Path, PathBuf},
    process::{Command, Output},
};

const BREW: &str = "/opt/homebrew/bin/brew";

fn probe(executable: &Path, args: &[&str]) -> Result<Output> {
    crate::executor::probe(
        command(executable)
            .args(args)
            .env("HOME", account_home()?)
            .env("LANG", "C")
            .env("LC_ALL", "C")
            .env("HOMEBREW_NO_AUTO_UPDATE", "1"),
        std::time::Duration::from_secs(30),
        studio_core::process::OUTPUT_LIMIT as u64,
        None,
        crate::ctrlc::interrupted,
    )
    .wrap_err_with(|| format!("Run {}", executable.display()))
}

fn linkage_prefix(output: &Output, prefix: &str) -> bool {
    [&output.stdout, &output.stderr].into_iter().any(|stream| {
        String::from_utf8_lossy(stream)
            .lines()
            .any(|line| line.trim_start().starts_with(prefix))
    })
}

pub(super) fn linkage_failed(output: &Output) -> bool {
    !output.status.success() || linkage_findings(output)
}

fn linkage_findings(output: &Output) -> bool {
    [
        "Missing libraries:",
        "Broken dependencies:",
        "Undeclared dependencies with linkage:",
        "Unwanted system libraries:",
        "Conflicting libraries:",
        "Indirect dependencies with linkage:",
        "Unexpected linkage for no_linkage dependencies:",
    ]
    .iter()
    .any(|section| linkage_prefix(output, section))
}

pub(super) fn run_linkage() -> Result<()> {
    let mut brew = command(Path::new(BREW));
    brew.env("HOME", account_home()?);
    audit_linkage(brew)
}

pub(super) fn audit_linkage(mut brew: Command) -> Result<()> {
    let output = brew
        .args(["linkage", "--test"])
        .envs([
            ("HOMEBREW_NO_INSTALL_FROM_API", "1"),
            ("HOMEBREW_NO_AUTO_UPDATE", "1"),
            ("LANG", "C"),
            ("LC_ALL", "C"),
        ])
        .output_checked_with(|_| Ok(()))?;
    verify_linkage(output)
}

fn linkage_details(text: &str) -> String {
    let mut heading = None;
    let mut details = String::new();
    for line in text.lines() {
        if line.starts_with("==> Checking ") && line.ends_with(" linkage") {
            heading = Some(line);
        } else if !line.trim().is_empty() {
            if let Some(heading) = heading.take() {
                details.push_str(heading);
                details.push('\n');
            }
            details.push_str(line);
            details.push('\n');
        }
    }
    details
}

pub(super) fn verify_linkage(output: Output) -> Result<()> {
    let stdout = linkage_details(&String::from_utf8_lossy(&output.stdout));
    let stderr = linkage_details(&String::from_utf8_lossy(&output.stderr));
    if linkage_failed(&output) {
        print!("{stdout}");
        eprint!("{stderr}");
        if linkage_findings(&output) {
            if linkage_prefix(&output, "Undeclared dependencies with linkage:") {
                eprintln!(
                    "For a bottled formula, compare its installed .brew formula with the local catalog: a newer bottle rebuild can keep the same package version."
                );
            }
            return Err(NoAutomaticRetry(format!(
                "Homebrew linkage audit found unresolved dependencies ({})",
                output.status
            ))
            .into());
        }
        bail!("Homebrew linkage audit failed ({})", output.status);
    }
    print!("{stdout}");
    eprint!("{stderr}");
    println!("PASS: No missing or broken Homebrew libraries");
    Ok(())
}

use crate::maintenance::versions::{VERSION_TOOLS, VersionReport, reported};

fn resolve(home: &Path, tool: &str) -> Result<Option<PathBuf>> {
    match tool {
        "topgrade" => Ok(Some(std::env::current_exe()?)),
        "codex" => {
            let embedded = PathBuf::from(
                "/Applications/ChatGPT.app/Contents/Resources/codex-cli/CodexCLI.app/Contents/MacOS/codex",
            );
            if embedded.is_file() {
                Ok(Some(embedded))
            } else {
                which(tool)
            }
        }
        "rustc" | "cargo" => Ok(which(tool)?.or_else(|| {
            let shim = home.join(".cargo/bin").join(tool);
            shim.is_file().then_some(shim)
        })),
        _ => which(tool),
    }
}

fn head_revision(value: &str) -> String {
    if let Some((head, revision)) = value.rsplit_once('_')
        && let Some(hash) = head.strip_prefix("HEAD-")
        && !hash.is_empty()
        && hash.bytes().all(|b| b.is_ascii_hexdigit())
        && !revision.is_empty()
        && revision.bytes().all(|b| b.is_ascii_digit())
    {
        return format!("{head} (rev {revision})");
    }
    value.into()
}

fn brew_version(formula: &str) -> Option<String> {
    let path = |flag| {
        let output = probe(Path::new(BREW), &[flag, formula]).ok()?;
        let path = PathBuf::from(String::from_utf8(output.stdout).ok()?.trim());
        (output.status.success() && path.is_absolute()).then_some(path)
    };
    let prefix = path("--prefix")?;
    if !prefix.is_symlink() || !prefix.is_dir() {
        return None;
    }
    let keg = prefix.canonicalize().ok()?;
    let rack = path("--cellar")?.canonicalize().ok()?;
    if keg.parent()? != rack {
        return None;
    }
    let version = keg.file_name()?.to_str()?;
    if version.chars().any(char::is_control) || studio_core::diagnostics::sensitive(version) {
        return None;
    }
    Some(head_revision(version))
}

pub(crate) fn run_versions() -> Result<VersionReport> {
    let home = account_home()?;
    collect_versions(
        |program, arg| {
            let Some(path) = resolve(&home, program)? else {
                return Ok(None);
            };
            let args = [arg];
            probe(&path, if arg.is_empty() { &[] } else { &args }).map(Some)
        },
        brew_version,
    )
}

fn collect_versions(
    mut read: impl FnMut(&str, &str) -> Result<Option<Output>>,
    mut brew_version: impl FnMut(&str) -> Option<String>,
) -> Result<VersionReport> {
    let mut versions = VersionReport::default();
    let mut failed = Vec::new();
    let mut brew = |formula: &str| {
        if let Some(revision) = versions.homebrew.get(formula) {
            return Some(revision.clone());
        }
        let revision = brew_version(formula)?;
        versions.homebrew.insert(formula.to_owned(), revision.clone());
        Some(revision)
    };
    println!("{:<18} Installed / Reported", "Tool");
    let mut report =
        |label: &str, program: &str, arg, prefix, formula: Option<&str>, show_absent: bool| -> Result<()> {
            crate::ctrlc::check()?;
            let reading = read(program, arg).and_then(|output| {
                let Some(output) = output else { return Ok(None) };
                let display = reported(&output, prefix, label)?;
                // Keep raw CLI prefixes for Rust and Cargo, even when a shim omits them.
                let value = if matches!(program, "rustc" | "cargo") {
                    reported(&output, "", label)?
                } else {
                    display.clone()
                };
                versions.tools.insert(program.to_owned(), value);
                Ok(Some(display))
            });
            let reported = match reading {
                Ok(None) if !show_absent => return Ok(()),
                Ok(value) => value,
                Err(error) => {
                    eprintln!("{error:#}");
                    failed.push(label.to_owned());
                    None
                }
            };
            let version = match (formula.and_then(&mut brew), reported) {
                (Some(brew), Some(reported)) => format!("{brew} | {reported}"),
                (Some(value), None) | (None, Some(value)) => value,
                (None, None) => "—".into(),
            };
            println!("{label:<18} {version}");
            Ok(())
        };
    for &(label, program, arg, prefix) in VERSION_TOOLS {
        report(label, program, arg, prefix, None, program == "codex")?;
    }
    for (label, program, arg, prefix, formula, show_absent) in [
        ("FFmpeg", "ffmpeg", "-version", "ffmpeg version ", "ffmpeg", false),
        ("FFprobe", "ffprobe", "-version", "ffprobe version ", "ffmpeg", false),
        ("JPEG XL / cjxl", "cjxl", "--version", "cjxl ", "jpeg-xl", false),
        ("JPEG XL / djxl", "djxl", "--version", "djxl ", "jpeg-xl", false),
        ("libavif", "avifenc", "--version", "Version:", "libavif", true),
        (
            "ImageMagick",
            "magick",
            "--version",
            "Version: ImageMagick",
            "imagemagick",
            true,
        ),
        ("OpenCV", "opencv_version", "", "", "opencv", true),
        ("llama.cpp", "llama-cli", "--version", "version:", "llama.cpp", true),
    ] {
        report(label, program, arg, prefix, Some(formula), show_absent)?;
    }
    println!("{:<18} {}", "libssh2", brew("libssh2").as_deref().unwrap_or("—"));
    crate::ctrlc::check()?;
    ensure!(failed.is_empty(), "Version probes failed: {}", failed.join(", "));
    Ok(versions)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::{os::unix::process::ExitStatusExt, process::ExitStatus};

    #[test]
    fn mac_cli_reports_native_probes_and_replaces_stale_success_on_failure() -> Result<()> {
        use crate::maintenance::profile::{ReportLayout, recorded, supported};

        assert!(supported("cli_versions"));
        let temp = tempfile::tempdir()?;
        let path = temp.path().join("cli_versions-latest.json");
        for status in [0, 42, 0] {
            let mut media = Vec::new();
            let result = recorded("cli_versions", &path, false, ReportLayout::Summary, || {
                collect_versions(
                    |program, _| {
                        match program {
                            "ffmpeg" | "ffprobe" | "cjxl" | "djxl" | "magick" => media.push(program.to_owned()),
                            "rustc" => (),
                            _ => return Ok(None),
                        }
                        let code = if program == "ffmpeg" { status } else { 0 };
                        Ok(Some(Output {
                            status: ExitStatus::from_raw(code << 8),
                            stdout: format!("{program} 1.2.3").into_bytes(),
                            stderr: b"private fixture error".to_vec(),
                        }))
                    },
                    |formula| (formula == "ffmpeg").then(|| head_revision("HEAD-1234abcd_2")),
                )?
                .into_json()
            });
            assert_eq!(media, ["ffmpeg", "ffprobe", "cjxl", "djxl", "magick"]);
            let bytes = std::fs::read_to_string(&path)?;
            assert!(!bytes.contains("private fixture error"));
            let saved: serde_json::Value = serde_json::from_str(&bytes)?;
            assert_eq!(saved["success"], status == 0);
            if status == 0 {
                result?;
                assert_eq!(saved["result"]["tools"]["rustc"], "rustc 1.2.3");
                assert_eq!(saved["result"]["tools"]["ffprobe"], "ffprobe 1.2.3");
                assert_eq!(saved["result"]["homebrew"]["ffmpeg"], "HEAD-1234abcd (rev 2)");
            } else {
                assert!(format!("{:#}", result.unwrap_err()).contains("FFmpeg"));
                assert!(saved.get("result").is_none());
            }
        }
        Ok(())
    }

    #[test]
    fn brew_linkage_catches_success_with_broken_sections() {
        let mut output = Output {
            status: ExitStatus::from_raw(0),
            stdout: b"All linked libraries\n".to_vec(),
            stderr: vec![],
        };
        assert!(!linkage_failed(&output));
        output.stderr = b"   Missing libraries:\n".to_vec();
        assert!(linkage_failed(&output));
        output.stderr.clear();
        output.status = ExitStatus::from_raw(1 << 8);
        assert!(linkage_failed(&output));
        output.stdout = b"==> Checking mpv linkage\nUndeclared dependencies with linkage:\n  libdvdnav\n".to_vec();
        assert!(linkage_failed(&output));
        output.status = ExitStatus::from_raw(0);
        assert!(linkage_failed(&output));
        assert!(
            verify_linkage(output.clone())
                .unwrap_err()
                .downcast_ref::<NoAutomaticRetry>()
                .is_some()
        );
        output.stderr = b"   Missing libraries:\n".to_vec();
        assert!(linkage_failed(&output));
    }

    #[test]
    fn linkage_details_preserve_broken_formula_and_other_diagnostics() {
        let text = "==> Checking healthy linkage\n==> Checking vips linkage\nBroken dependencies:\n  libjxl.dylib\n==> Checking another linkage\n";
        assert_eq!(
            linkage_details(text),
            "==> Checking vips linkage\nBroken dependencies:\n  libjxl.dylib\n"
        );
        assert_eq!(linkage_details("Error: probe failed\n"), "Error: probe failed\n");
    }

    #[test]
    fn retains_active_keg_revision() {
        assert_eq!(head_revision("HEAD-20e3671_7"), "HEAD-20e3671 (rev 7)");
        assert_eq!(head_revision("23.1.4_1"), "23.1.4_1");
        assert_eq!(head_revision("HEAD-foo_1"), "HEAD-foo_1");
    }
}
