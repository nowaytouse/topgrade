//! One parser for CLI reports and managed diagnostics. Keep vendor-specific
//! paths, optional tool discovery and Homebrew revisions in their adapters.
use crate::execution_context::ExecutionContext;
use crate::executor::ExecutorOutput;
use color_eyre::eyre::{Result, ensure};
use serde_json::{Value, json};
use std::{collections::BTreeMap, process::Output};

pub(crate) type VersionProbe = (&'static str, &'static str, &'static str, &'static str);

pub(crate) const VERSION_TOOLS: &[VersionProbe] = &[
    ("Topgrade", "topgrade", "--version", "topgrade "),
    ("Rust", "rustc", "--version", "rustc "),
    ("Cargo", "cargo", "--version", "cargo "),
    ("uv", "uv", "--version", ""),
    ("Python", "python3", "--version", "Python "),
    ("Node.js", "node", "--version", ""),
    ("npm", "npm", "--version", ""),
    ("pnpm", "pnpm", "--version", ""),
    ("Yarn", "yarn", "--version", ""),
    ("Deno", "deno", "--version", ""),
    ("Git", "git", "--version", "git version "),
    ("GitHub CLI", "gh", "--version", "gh version "),
    ("Claude Code", "claude", "--version", ""),
    ("Codex", "codex", "--version", "codex-cli "),
    ("CMake", "cmake", "--version", "cmake version "),
    ("Ninja", "ninja", "--version", ""),
    ("Zig", "zig", "version", ""),
    ("Go", "go", "version", "go version "),
    ("yt-dlp", "yt-dlp", "--version", ""),
    ("ExifTool", "exiftool", "-ver", ""),
    ("ripgrep", "rg", "--version", "ripgrep "),
    ("sing-box", "sing-box", "version", "sing-box version "),
];

pub(crate) fn reported(result: &Output, prefix: &str, label: &str) -> Result<String> {
    ensure!(
        result.status.success(),
        "{label} version probe exited with {}",
        result.status
    );
    let stdout = crate::command::diagnostic_lines(&String::from_utf8_lossy(&result.stdout));
    let stderr = crate::command::diagnostic_lines(&String::from_utf8_lossy(&result.stderr));
    let line = stdout
        .lines()
        .chain(stderr.lines())
        .find(|line| !line.trim().is_empty())
        .ok_or_else(|| color_eyre::eyre::eyre!("{label} returned no version"))?;
    let value = line.strip_prefix(prefix).unwrap_or(line).trim();
    let value = match label {
        "Claude Code" => value.strip_suffix(" (Claude Code)").unwrap_or(value),
        "FFmpeg" | "FFprobe" => value.split(" Copyright (c)").next().unwrap_or(value),
        _ => value,
    };
    let value = if label == "ImageMagick" {
        let words = value
            .split_whitespace()
            .filter(|part| !part.starts_with("https://") && !part.starts_with("http://"))
            .collect::<Vec<_>>();
        let value = words.join(" ").replace("(Beta)", "Beta");
        let (base, embedded) = value.rsplit_once(' ').unwrap_or(("", &value));
        match embedded.split_once(':') {
            Some((hash, date))
                if hash.len() >= 7
                    && hash.bytes().all(|b| b.is_ascii_hexdigit())
                    && date.len() == 8
                    && date.bytes().all(|b| b.is_ascii_digit()) =>
            {
                format!("{base} | embedded {hash}@{date}")
            }
            _ => value,
        }
    } else {
        value.to_owned()
    };
    let value: String = value.chars().filter(|c| !c.is_control()).collect();
    ensure!(
        !value.trim().is_empty() && value.len() <= 4096 && !studio_core::diagnostics::sensitive(&value),
        "{label} returned an invalid version"
    );
    Ok(value)
}

#[derive(Default)]
pub(crate) struct VersionReport {
    pub(crate) tools: BTreeMap<String, String>,
    pub(crate) homebrew: BTreeMap<String, String>,
}

impl VersionReport {
    pub(crate) fn into_json(self) -> Result<Value> {
        ensure!(!self.tools.is_empty(), "No CLI versions available");
        let mut result = json!({
            "summary": format!("Verified {} command versions", self.tools.len()),
            "tools": self.tools,
        });
        if !self.homebrew.is_empty() {
            result["homebrew"] = json!(self.homebrew);
        }
        Ok(result)
    }
}

pub(super) fn run(ctx: &ExecutionContext) -> Result<Value> {
    #[cfg(target_os = "macos")]
    let mut report = crate::studio::run_versions()?;
    #[cfg(not(target_os = "macos"))]
    let mut report = VersionReport::default();
    let mut probe = |tool: &str, args: &[&str]| -> Result<()> {
        crate::ctrlc::check()?;
        if let Some(exe) = crate::utils::which(tool)? {
            let ExecutorOutput::Wet(result) = ctx
                .execute(exe)
                .args(args)
                .bounded_output(std::time::Duration::from_secs(30))?
            else {
                unreachable!()
            };
            crate::ctrlc::check()?;
            // Preserve existing CLI report keys and version prefixes.
            let v = reported(&result, "", tool)?;
            println!("{tool} {v}");
            report.tools.insert(tool.into(), v);
        }
        Ok(())
    };
    // The Mac adapter already checked these commands, including the Rust shims.
    #[cfg(not(target_os = "macos"))]
    for &(_, tool, arg, _) in VERSION_TOOLS {
        if matches!(tool, "rustc" | "cargo" | "node" | "npm" | "uv") {
            probe(tool, &[arg])?;
        }
    }
    for (tool, args) in [
        ("cargo-about", &["--version"][..]),
        ("cargo-cyclonedx", &["cyclonedx", "--version"]),
        ("pinact", &["--version"]),
        ("protoc", &["--version"]),
        ("z3", &["--version"]),
        ("python", &["--version"]),
        ("clang", &["--version"]),
    ] {
        probe(tool, args)?;
    }
    report.into_json()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn reads_first_nonempty_version_from_either_stream_and_rejects_ambiguous_status() -> Result<()> {
        #[cfg(unix)]
        use std::os::unix::process::ExitStatusExt;
        #[cfg(windows)]
        use std::os::windows::process::ExitStatusExt;
        let mut result = Output {
            status: std::process::ExitStatus::from_raw(0),
            stdout: Vec::new(),
            stderr: b"\r\nrustc 1.2.3\r\nignored".to_vec(),
        };
        assert_eq!(reported(&result, "rustc ", "Rust")?, "1.2.3");
        result.stdout = "工具 1.2.3\u{7} \n".as_bytes().to_vec();
        assert_eq!(reported(&result, "", "Rust")?, "工具 1.2.3");
        result.stdout = b"ffmpeg version 7.1 Copyright (c) title".to_vec();
        assert_eq!(reported(&result, "ffmpeg version ", "FFmpeg")?, "7.1");
        result.stdout = b"Version: ImageMagick 7 (Beta) 1234567:20261220 https://example.com".to_vec();
        assert_eq!(
            reported(&result, "Version: ImageMagick", "ImageMagick")?,
            "7 Beta | embedded 1234567@20261220"
        );
        result.stdout = vec![b'x'; 4097];
        assert!(reported(&result, "", "Rust").is_err());
        result.stdout.clear();
        result.status = std::process::ExitStatus::from_raw(256);
        assert!(reported(&result, "", "Rust").is_err());
        result.status = std::process::ExitStatus::from_raw(0);
        result.stderr.clear();
        assert!(reported(&result, "", "Rust").is_err());
        Ok(())
    }
}
