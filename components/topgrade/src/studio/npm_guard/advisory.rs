use super::{REGISTRY, bytes};
use crate::{
    command::CommandExt as _,
    maintenance::npm::{self, ENDPOINT, LIMIT},
};
use color_eyre::eyre::{Context, ContextCompat, Result, ensure};
use std::{io::Write, path::Path};

pub(super) fn audit(root: &Path, network: &super::super::proxy::Route) -> Result<[String; 3]> {
    let (versions, _) = npm::audit(
        root,
        |file, limit| {
            super::check_dir(file.parent().context("Missing npm package directory")?, false)?;
            bytes(file, limit)
        },
        |_, payload| {
            let workspace = tempfile::tempdir()?;
            let directory = workspace.path().canonicalize()?;
            let reply = directory.join("response.json");
            let mut body = tempfile::NamedTempFile::new_in(directory)?;
            serde_json::to_writer(&mut body, payload)?;
            body.flush()?;
            let request = format!("@{}", body.path().display());
            let mut command = super::tool_command(Path::new("/usr/bin/curl"))?;
            network.apply(&mut command);
            let output = command
                .args([
                    "--disable",
                    "--silent",
                    "--show-error",
                    "--fail",
                    "--proto",
                    "=https",
                    "--max-time",
                    "20",
                    "--max-filesize",
                    "1048576",
                    "--header",
                    "Content-Type: application/json",
                    "--data-binary",
                    &request,
                    "--output",
                ])
                .arg(&reply)
                .args(["--write-out", "%{http_code}", "--", ENDPOINT])
                .output_checked_utf8()
                .wrap_err_with(|| format!("Query {REGISTRY} npm advisories"))?;
            ensure!(
                output.stdout == "200",
                "Unexpected npm advisory HTTP status or redirect"
            );
            bytes(&reply, LIMIT)
        },
    )?;
    Ok(versions)
}
