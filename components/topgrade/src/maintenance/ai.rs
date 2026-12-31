//! One explicitly selected, existing venv. Resolve the five wheels once,
//! compare the entire environment, and never replay an install as a probe.
use super::profile::{Recovery, output_with_input, program};
use crate::{ctrlc, execution_context::RunType, executor::Executor};
use color_eyre::eyre::{Context, ContextCompat, Result, ensure, eyre};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    fs::File,
    io::{Seek, Write},
    path::{Path, PathBuf},
};
use studio_core::{
    input::{self, SelectedFile},
    output::{Directories, Policy, user_directories},
};

type Pins = BTreeMap<String, String>;
const NAMES: [&str; 5] = ["onnx", "onnxruntime", "openvino", "opencv-contrib-python", "numpy"];
const REQUEST: &str = "onnx\nonnxruntime\nopenvino\nopencv-contrib-python\nnumpy<2.5\n";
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
const ENVIRONMENT: &str = r#"import importlib.metadata as m, json, sys
print(json.dumps([sys.prefix,sys.base_prefix,sys.executable,[[p.metadata['Name'],p.version] for p in m.distributions()]]))"#;

fn exact_pins(text: &str) -> Result<Pins> {
    studio_core::uv::exact_pins(text).map_err(|error| eyre!(error))
}

fn complete(text: &str) -> Result<Pins> {
    let pins = exact_pins(text)?;
    require_runtime(&pins)?;
    Ok(pins)
}
fn require_runtime(pins: &Pins) -> Result<()> {
    ensure!(
        NAMES.iter().all(|key| pins.contains_key(*key)),
        "The AI environment is incomplete"
    );
    Ok(())
}

fn safe_to_restore(before: &Pins, plan: &Pins, current: &Pins) -> bool {
    // A partial operation may have removed or changed a selected target.
    // Do not remove an unrelated addition or replace another version.
    !current.is_empty()
        && current
            .iter()
            .all(|(k, v)| before.get(k) == Some(v) || plan.get(k) == Some(v))
        && before.keys().all(|k| current.contains_key(k) || plan.contains_key(k))
}

fn feed(text: &str) -> Result<File> {
    let mut file = tempfile::tempfile()?;
    file.write_all(text.as_bytes())?;
    file.rewind()?;
    Ok(file)
}

fn dedicated(bytes: &[u8]) -> Result<()> {
    let mut options = std::str::from_utf8(bytes)?
        .lines()
        .filter_map(|line| line.split_once('='))
        .filter(|(name, _)| name.trim().eq_ignore_ascii_case("include-system-site-packages"));
    ensure!(
        options
            .next()
            .is_some_and(|(_, value)| value.trim().eq_ignore_ascii_case("false"))
            && options.next().is_none(),
        "The selected environment must exclude system packages"
    );
    Ok(())
}

struct Tools<'a> {
    mode: RunType,
    root: &'a Path,
    index: &'a str,
    cfg: SelectedFile,
    python: PathBuf,
    runtime: SelectedFile,
    uv: PathBuf,
    selected: SelectedFile,
}

impl<'a> Tools<'a> {
    fn select(mode: RunType, root: &'a Path, index: &'a str) -> Result<Self> {
        studio_core::network::source_url(index).map_err(|error| eyre!(error))?;
        input::absolute_directory_path(root)?;
        input::user_directory(root, false)?;
        let path = root.join("pyvenv.cfg");
        let cfg = SelectedFile::source(&path)?;
        dedicated(&input::read_regular(&path, 64 << 10)?)?;
        cfg.check(&path)?;
        let (folder, exe) = if cfg!(windows) {
            ("Scripts", "python.exe")
        } else {
            ("bin", "python")
        };
        let python = user_directories(root, Path::new(folder), Directories::Require)?.join(exe);
        // POSIX venv launchers commonly point at a versioned interpreter. Hold
        // that file, but invoke the original path so Python selects this venv.
        let runtime = SelectedFile::exact_program(&python.canonicalize()?)?;
        let uv = program("uv")?;
        let selected = SelectedFile::program(&uv)?;
        Ok(Self {
            mode,
            root,
            index,
            cfg,
            python,
            runtime,
            uv,
            selected,
        })
    }

    fn check(&self) -> Result<()> {
        ctrlc::check()?;
        input::user_directory(self.root, false)?;
        input::user_directory(self.python.parent().context("Missing Python directory")?, false)?;
        self.cfg.check(&self.root.join("pyvenv.cfg"))?;
        self.selected.check(&self.uv)?;
        self.runtime.check(&self.python.canonicalize()?)?;
        Ok(())
    }

    fn command(&self, exe: &Path) -> Executor {
        let mut cmd = self.mode.execute(exe);
        cmd.current_dir(self.root);
        for (name, _) in std::env::vars_os() {
            let key = name.to_string_lossy().to_ascii_uppercase();
            if (key.starts_with("UV_")
                && !matches!(
                    key.as_str(),
                    "UV_OFFLINE" | "UV_NO_INDEX" | "UV_NO_CACHE" | "UV_CACHE_DIR" | "UV_SYSTEM_CERTS" | "UV_NATIVE_TLS"
                ))
                || key.starts_with("PIP_")
                || key.starts_with("PYTHON")
                || matches!(key.as_str(), "VIRTUAL_ENV" | "CONDA_PREFIX")
            {
                cmd.env_remove(name);
            }
        }
        cmd
    }

    fn output(&self, cmd: &mut Executor, data: Option<&str>) -> Result<String> {
        let input = data.map(feed).transpose()?;
        self.check()?;
        let outcome = output_with_input(cmd, input);
        self.check()?;
        outcome
    }

    fn pip(&self, action: &str) -> Executor {
        let mut cmd = self.command(&self.uv);
        cmd.args([
            "pip",
            action,
            "--no-config",
            "--no-python-downloads",
            "--quiet",
            "--python",
        ])
        .arg(&self.python);
        if matches!(action, "freeze" | "check" | "uninstall") {
            cmd.arg("--offline");
        } else {
            cmd.args(["--only-binary", ":all:", "--no-sources", "--index-url", self.index]);
            if action != "compile" {
                cmd.args(["--link-mode=copy", "--strict"]);
            }
        }
        cmd
    }

    fn python(&self, code: &str) -> Result<String> {
        let mut cmd = self.command(&self.python);
        cmd.env("OPENVINO_TELEMETRY_DISABLED", "1")
            .args(["-I", "-B", "-c", code]);
        self.output(&mut cmd, None)
    }

    fn inventory(&self) -> Result<Pins> {
        let text = self.python(ENVIRONMENT)?;
        let (root, base, executable, packages): (PathBuf, PathBuf, PathBuf, Vec<(String, String)>) =
            crate::strict_json::decode(text.as_bytes())?;
        let expected = self.root.canonicalize()?;
        ensure!(
            root.canonicalize()? == expected
                && base.canonicalize()? != expected
                && executable.canonicalize()? == self.runtime.path(),
            "Python selected a different environment"
        );
        ensure!(packages.len() <= 10_000, "Too many Python distributions");
        let mut entries = String::new();
        for (name, version) in packages {
            ensure!(
                !name.contains(['\r', '\n', '=']) && !version.contains(['\r', '\n', '=']),
                "Invalid distribution metadata"
            );
            entries.push_str(&name);
            entries.push_str("==");
            entries.push_str(&version);
            entries.push('\n');
        }
        exact_pins(&entries)
    }

    fn probe(&self) -> Result<[String; 4]> {
        let versions: [String; 4] = crate::strict_json::decode(self.python(AI_TEST)?.as_bytes())?;
        ensure!(
            versions
                .iter()
                .all(|v| !v.trim().is_empty() && v.len() <= 256 && !v.chars().any(char::is_control)),
            "Invalid AI runtime versions"
        );
        Ok(versions)
    }

    fn freeze(&self) -> Result<(String, Pins)> {
        let text = self.output(&mut self.pip("freeze"), None)?;
        let pinned = exact_pins(&text)?;
        ensure!(
            pinned == self.inventory()?,
            "Python and uv disagree on the installed distributions"
        );
        Ok((text, pinned))
    }

    fn verify(&self, expected: &Pins) -> Result<[String; 4]> {
        ensure!(
            self.freeze()?.1 == *expected,
            "Unexpected AI environment before the runtime check"
        );
        self.output(&mut self.pip("check"), None)?;
        let versions = self.probe()?;
        ensure!(
            self.freeze()?.1 == *expected,
            "Unexpected AI environment after the runtime check"
        );
        Ok(versions)
    }

    fn install(&self, pins: &str) -> Result<()> {
        self.output(self.pip("install").args(["--no-deps", "-r", "-"]), Some(pins))?;
        Ok(())
    }

    fn restore(&self, prior: &str, before: &Pins, plan: &Pins, versions: &[String; 4]) -> Result<()> {
        let (_, mut current) = self.freeze()?;
        ensure!(
            safe_to_restore(before, plan, &current),
            "Unexpected package changes, automatic recovery stopped"
        );
        self.check_backup(prior)?;
        if current != *before {
            // Only restore the original pins. Never sweep the entire environment
            // with sync, which could uninstall a concurrent unrelated addition.
            self.install(prior)?;
            current.extend(before.clone());
            let observed = self.freeze()?.1;
            ensure!(current == observed, "Package list changed during recovery");
            let added: Vec<_> = observed.keys().filter(|key| !before.contains_key(*key)).collect();
            if !added.is_empty() {
                self.check_backup(prior)?;
                self.output(self.pip("uninstall").args(added), None)?;
            }
        }
        ensure!(
            self.verify(before)? == *versions,
            "Restored AI runtime version mismatch"
        );
        self.check_backup(prior)
    }

    fn check_backup(&self, prior: &str) -> Result<()> {
        self.check()?;
        ensure!(
            input::read_regular(&self.root.join("previous.txt"), studio_core::MAX_INPUT_BYTES)? == prior.as_bytes(),
            "Previous AI package inventory changed"
        );
        Ok(())
    }
}

fn backup_at(path: &Path) -> Result<Option<Vec<u8>>> {
    if !crate::input::exists(path)? {
        return Ok(None);
    }
    let bytes = input::read_regular(path, studio_core::MAX_INPUT_BYTES)?;
    complete(std::str::from_utf8(&bytes)?).wrap_err("Unrecognized AI package backup")?;
    Ok(Some(bytes))
}

fn report(status: &str, versions: &[String; 4]) -> Result<Value> {
    Ok(
        json!({"summary":format!("ONNX, CPU inference and OpenCV verified {}",serde_json::to_string(versions)?),"status":status}),
    )
}

pub(super) fn run(mode: RunType, check: bool, root: Option<&Path>, index: Option<&str>) -> Result<Value> {
    let root = root.context("Specify ai in the maintenance settings")?;
    let tools = Tools::select(mode, root, index.unwrap_or("https://pypi.org/simple"))?;
    let (prior, before) = tools.freeze()?;
    require_runtime(&before)?;
    let versions = tools
        .verify(&before)
        .wrap_err("Cannot verify the previous AI environment")?;
    if check {
        return report("ReviewOnly", &versions);
    }

    let saved = root.join("previous.txt");
    let old = backup_at(&saved)?;
    let text = tools.output(
        tools.pip("compile").args([
            "--prerelease",
            "allow",
            "--upgrade",
            "--no-header",
            "--no-annotate",
            "-",
        ]),
        Some(REQUEST),
    )?;
    let plan = complete(&text)?;
    let mut expected = before.clone();
    expected.extend(plan.clone());
    ensure!(
        tools.freeze()?.1 == before,
        "AI environment changed while resolving wheels"
    );
    if expected == before {
        return report("Current", &versions);
    }

    studio_core::output::publish(&saved, prior.as_bytes(), Policy::Reviewed(old.as_deref()), |_| {
        ctrlc::check()?;
        input::user_directory(root, false)
    })?;
    tools.check_backup(&prior)?;
    match tools.install(&text).and_then(|_| tools.verify(&expected)) {
        Ok(result) => {
            tools.check_backup(&prior)?;
            report("Verified", &result)
        }
        Err(error) => {
            tools.restore(&prior, &before, &plan, &versions).wrap_err(Recovery(
                "AI upgrade failed, recovery unverified. Check previous.txt before continuing",
            ))?;
            Err(error.wrap_err(Recovery("AI upgrade failed, restored prior packages")))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recovery_rejects_additions_incomplete_unrelated_sets_and_other_versions() -> Result<()> {
        let before = exact_pins("a==1\nb==1")?;
        let plan = exact_pins("a==2\nc==1")?;
        for text in ["a==1\nb==1", "a==2\nb==1\nc==1", "b==1", "b==1\nc==1"] {
            assert!(safe_to_restore(&before, &plan, &exact_pins(text)?), "{text}");
        }
        for text in ["a==3\nb==1", "b==1\nx==4", "a==1\nc==1", "a==2\nb==2", "b==1\nc==7"] {
            assert!(!safe_to_restore(&before, &plan, &exact_pins(text)?), "{text}");
        }
        assert!(!safe_to_restore(&before, &plan, &Pins::new()));
        Ok(())
    }

    #[test]
    fn runtime_and_review_must_be_complete_before_resolving_wheels() -> Result<()> {
        dedicated(b"home=/usr/bin\ninclude-system-site-packages = false\r\n")?;
        for text in [
            "",
            "include-system-site-packages=true",
            "include-system-site-packages=false\ninclude-system-site-packages=FALSE",
        ] {
            assert!(dedicated(text.as_bytes()).is_err());
        }
        let root = tempfile::tempdir()?;
        let file = root.path().join("previous.txt");
        assert!(backup_at(&file)?.is_none());
        for text in ["x==1\n", "numpy==1\nonnx==1\n", "--index-url x\n", "editable"] {
            std::fs::write(&file, text)?;
            assert!(backup_at(&file).is_err());
            assert_eq!(std::fs::read_to_string(&file)?, text);
        }
        let full = REQUEST
            .replace("<2.5", "")
            .lines()
            .map(|s| format!("{s}==1"))
            .collect::<Vec<_>>()
            .join("\n");
        std::fs::write(&file, &full)?;
        let old = backup_at(&file)?.unwrap();
        std::fs::write(&file, "changed")?;
        assert!(studio_core::output::publish(&file, b"new", Policy::Reviewed(Some(&old)), |_| Ok(())).is_err());
        assert_eq!(std::fs::read_to_string(&file)?, "changed");
        Ok(())
    }
}
