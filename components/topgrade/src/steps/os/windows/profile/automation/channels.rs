use super::super::scoop_root;
use super::*;
use crate::command::CommandExt;
use regex::Regex;

const NVIM: &str = "https://github.com/neovim/neovim/releases/download/nightly/nvim-win64.zip";
fn nightly(page: &str, assets: &str) -> Result<(String, String)> {
    let c = Regex::new(r"NVIM v(\d+\.\d+\.\d+)-dev-(\d+)\+g[0-9a-f]+")?
        .captures(page)
        .ok_or_else(|| color_eyre::eyre::eyre!("Missing Neovim nightly revision"))?;
    let (_, asset) = assets
        .split_once("href=\"/neovim/neovim/releases/download/nightly/nvim-win64.zip\"")
        .ok_or_else(|| color_eyre::eyre::eyre!("Missing nvim-win64.zip"))?;
    let section = asset.split("</li>").next().unwrap_or_default();
    let hash = Regex::new(r"\bsha256:([a-f0-9]{64})\b")?
        .captures(section)
        .ok_or_else(|| color_eyre::eyre::eyre!("No published SHA-256 for nvim-win64.zip"))?;
    Ok((format!("{}-{}", &c[1], &c[2]), hash[1].to_string()))
}
pub(super) fn neovim(ctx: &ExecutionContext, dir: &Path, check: bool) -> Result<Value> {
    let path = dir.join("manifests/neovim-nightly.json");
    let scoop = scoop_root()?;
    let installed = scoop.join("apps/neovim-nightly/current");
    let owner = read_json(&installed.join("scoop-install.json"))?;
    ensure!(
        owner["architecture"] == "64bit"
            && Path::new(field(&owner, "url")?) == path
            && owner["hold"] != true
            && owner["bucket"].is_null(),
        "Expected an unheld x64 local-manifest Neovim nightly install"
    );
    let previous = read_json(&path)?;
    let web = client()?;
    let get = |u: &str| limited(web.get(u).send()?);
    let (version, hash) = nightly(
        &get("https://github.com/neovim/neovim/releases/tag/nightly")?,
        &get("https://github.com/neovim/neovim/releases/expanded_assets/nightly")?,
    )?;
    let manifest = json!({"version":version,"license":"Apache-2.0","homepage":"https://neovim.io","url":NVIM,"hash":hash,"extract_dir":"nvim-win64","bin":"bin\\nvim.exe"});
    let current = read_json(&installed.join("scoop-manifest.json"))?;
    ensure!(
        current["url"] == NVIM && previous["url"] == NVIM,
        "Unexpected Neovim channel"
    );
    let numeric = |s: &str| {
        s.replace('-', ".")
            .split('.')
            .map(str::parse::<u32>)
            .collect::<std::result::Result<Vec<_>, _>>()
    };
    ensure!(
        numeric(&version)? >= numeric(field(&current, "version")?)?,
        "Neovim release metadata went backwards"
    );
    if current["version"] != version || current["hash"] != hash {
        if check {
            return Ok(json!({"summary":format!("Update available: Neovim {version}")}));
        }
        write_report(&path, &manifest)?;
        let force = current["version"] == version;
        let args = if force {
            vec!["update", "--force", "neovim-nightly"]
        } else {
            vec!["update", "neovim-nightly"]
        };
        if let Err(e) = super::super::super::scoop::dispatch(ctx, &scoop.join("shims/scoop.ps1"), &args) {
            write_report(&path, &previous)?;
            return Err(e);
        }
    }
    let updated = read_json(&installed.join("scoop-manifest.json"))?;
    let actual = output(ctx.execute(installed.join("bin/nvim.exe")).arg("--version"))?;
    ensure!(
        updated["hash"] == hash
            && updated["version"] == version
            && actual.starts_with(&format!("NVIM v{}+", version.replace('-', "-dev-"))),
        "Neovim digest or runtime mismatch"
    );
    Ok(json!({"summary":format!("Verified Neovim {version}"),"sha256":hash,"url":NVIM}))
}
const AI_TEST: &str = r#"import json, cv2, numpy as np, onnx, onnxruntime as ort, openvino as ov
from onnx import TensorProto, helper as h
x=np.array([2.],dtype=np.float32)
graph=h.make_graph([h.make_node('Identity',['x'],['y'])],'test',[h.make_tensor_value_info('x',TensorProto.FLOAT,[1])],[h.make_tensor_value_info('y',TensorProto.FLOAT,[1])])
m=h.make_model(graph,opset_imports=[h.make_opsetid('',17)],ir_version=8)
onnx.checker.check_model(m)
s=ort.InferenceSession(m.SerializeToString(),providers=['CPUExecutionProvider'])
assert np.array_equal(s.run(None,{'x':x})[0],x)
core=ov.Core()
model=core.compile_model(core.read_model(m.SerializeToString()),'CPU')
assert np.array_equal(model([x])[0],x)
assert cv2.resize(np.zeros((2,2),np.uint8),(3,3)).shape==(3,3)
print(json.dumps([onnx.__version__,ort.__version__,ov.__version__,cv2.__version__]))"#;
pub(super) fn ai(ctx: &ExecutionContext, settings: &Settings, check: bool) -> Result<Value> {
    let root = settings
        .ai
        .as_ref()
        .ok_or_else(|| color_eyre::eyre::eyre!("Specify ai in windows-maintenance.toml"))?;
    ensure!(
        root.is_absolute() && root.join("pyvenv.cfg").is_file(),
        "Expected dedicated virtual environment"
    );
    let python = root.join("Scripts/python.exe");
    let uv = require("uv")?;
    let index = settings.ai_index.as_deref().unwrap_or("https://pypi.org/simple");
    ensure!(
        index.starts_with("https://") && !index.contains('@'),
        "Expected HTTPS package index"
    );
    let probe = || {
        output(
            ctx.execute(&python)
                .env("OPENVINO_TELEMETRY_DISABLED", "1")
                .args(["-I", "-B", "-c", AI_TEST]),
        )
    };
    let mut verified = None;
    if !check {
        let freeze = output(ctx.execute(&uv).args(["pip", "freeze", "--python"]).arg(&python))?;
        ensure!(
            !freeze.is_empty()
                && freeze
                    .lines()
                    .all(|s| s.contains("==") && !s.contains(['@', '/', '\\'])),
            "Expected only pinned public packages"
        );
        let saved = root.join("previous.txt");
        fs::write(&saved, &freeze)?;
        let upgrade = ctx
            .execute(&uv)
            .args(["pip", "install", "--python"])
            .arg(&python)
            .args([
                "--only-binary",
                ":all:",
                "--prerelease",
                "allow",
                "--upgrade",
                "--link-mode=copy",
                "--index-url",
                index,
                "onnx",
                "onnxruntime",
                "openvino",
                "opencv-contrib-python",
                "numpy<2.5",
            ])
            .status_checked();
        if let Err(error) = upgrade.and_then(|_| probe().map(|result| verified = Some(result))) {
            ctx.execute(&uv)
                .args([
                    "pip",
                    "sync",
                    "--link-mode=copy",
                    "--index-url",
                    index,
                    "--only-binary",
                    ":all:",
                    "--python",
                ])
                .arg(&python)
                .arg(&saved)
                .status_checked()
                .wrap_err("AI rollback failed")?;
            probe().wrap_err("Restored AI environment failed validation")?;
            return Err(error.wrap_err("AI upgrade failed, restored prior packages"));
        }
    }
    let versions = match verified {
        Some(v) => v,
        None => probe()?,
    };
    Ok(json!({"summary":format!("ONNX, CPU inference and OpenCV verified {versions}")}))
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn digest_cannot_come_from_another_asset() {
        let page = "NVIM v0.14.0-dev-37+g4c64";
        let href = "href=\"/neovim/neovim/releases/download/nightly/nvim-win64.zip\"";
        let hash = "a".repeat(64);
        assert!(nightly(page, &format!("{href}</li><li>sha256:{hash}")).is_err());
        assert_eq!(
            nightly(page, &format!("{href}sha256:{hash}</li>")).unwrap(),
            ("0.14.0-37".into(), hash)
        );
    }
}
