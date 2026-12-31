//! Dependency inventory, root selection and upgrade policy. Does not launch a package manager.
use std::{
    collections::BTreeSet,
    path::{Path, PathBuf},
};

use color_eyre::eyre::{Context, Result, ensure};

pub(crate) const GIT_INSPECT: &[&str] = &[
    "--no-optional-locks",
    "--no-replace-objects",
    "-c",
    "core.fsmonitor=false",
];
pub(crate) const GIT_HEAD: &[&str] = &["rev-parse", "--verify", "HEAD^{commit}"];
pub(crate) const GIT_STATUS: &[&str] = &[
    "status",
    "--porcelain=v1",
    "-z",
    "--untracked-files=all",
    "--no-renames",
];

#[expect(
    clippy::disallowed_methods,
    reason = "dependency discovery must never start tool shims"
)]
pub(crate) fn find_tool(name: &str) -> Result<Option<PathBuf>> {
    let executable = match which_crate::which(name) {
        Ok(path) => path,
        Err(which_crate::Error::CannotFindBinaryPath) => return Ok(None),
        Err(error) => return Err(error).wrap_err_with(|| format!("Cannot resolve dependency tool {name}")),
    };
    let target = executable.canonicalize()?;
    let metadata = target.metadata()?;
    ensure!(
        executable.is_absolute() && metadata.is_file(),
        "Unsafe dependency tool: {name}"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        ensure!(
            metadata.mode() & 0o111 != 0 && metadata.mode() & 0o022 == 0,
            "Unsafe dependency tool: {name}"
        );
    }
    // Use the invocation path so tools such as rustup keep their shim names.
    Ok(Some(executable))
}

const NAMES: &[&str] = &[
    ".topgrade-dependencies.json",
    "Cargo.toml",
    "Cargo.lock",
    "rust-toolchain",
    "rust-toolchain.toml",
    "pyproject.toml",
    "uv.lock",
    "poetry.lock",
    "pdm.lock",
    "Pipfile",
    "Pipfile.lock",
    "pixi.toml",
    "pixi.lock",
    "environment.yml",
    "environment.yaml",
    "package.json",
    "package-lock.json",
    "npm-shrinkwrap.json",
    "pnpm-lock.yaml",
    "pnpm-workspace.yaml",
    "yarn.lock",
    "bun.lock",
    "bun.lockb",
    "deno.json",
    "deno.jsonc",
    "deno.lock",
    "go.mod",
    "go.sum",
    "build.zig",
    "build.zig.zon",
    "Package.swift",
    "Package.resolved",
    "Podfile",
    "Podfile.lock",
    "pom.xml",
    "settings.gradle",
    "settings.gradle.kts",
    "build.gradle",
    "build.gradle.kts",
    "libs.versions.toml",
    "Directory.Packages.props",
    "packages.lock.json",
    "composer.json",
    "composer.lock",
    "Gemfile",
    "Gemfile.lock",
    "conanfile.py",
    "conanfile.txt",
    "conan.lock",
    "vcpkg.json",
    "vcpkg-configuration.json",
    "mix.exs",
    "mix.lock",
    "rebar.config",
    "rebar.lock",
    "stack.yaml",
    "cabal.project",
    "cabal.project.freeze",
    "Project.toml",
    "Manifest.toml",
    "renv.lock",
    "deps.edn",
    "project.clj",
    "build.sbt",
    "flake.nix",
    "flake.lock",
    "gradle.properties",
    "gradle-wrapper.properties",
    "action.yml",
    "action.yaml",
    ".pre-commit-config.yaml",
    ".pre-commit-config.yml",
    ".gitmodules",
    ".terraform.lock.hcl",
    "mise.toml",
    ".tool-versions",
];
const SUFFIXES: &[&str] = &["csproj", "fsproj", "vbproj", "sln", "cabal", "opam", "rockspec", "tf"];

pub(crate) fn name(path: &Path) -> &str {
    path.file_name().and_then(|name| name.to_str()).unwrap_or_default()
}

pub(crate) fn dockerfile(path: &Path) -> bool {
    let name = name(path);
    name == "Dockerfile" || name.starts_with("Dockerfile.")
}

pub(crate) fn actions(relative: &Path) -> bool {
    relative.starts_with(".github/workflows")
        && matches!(
            relative.extension().and_then(|value| value.to_str()),
            Some("yml" | "yaml")
        )
}

pub(crate) fn watched(path: &Path) -> bool {
    NAMES.contains(&name(path))
        || path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|extension| SUFFIXES.contains(&extension))
        || dockerfile(path)
        || actions(path)
        || gradle_source(path)
}

pub(crate) fn gradle_source(path: &Path) -> bool {
    let name = name(path);
    name.ends_with(".gradle")
        || name.ends_with(".gradle.kts")
        || matches!(name, "gradle.properties" | "libs.versions.toml")
}

// Persist classifications, never raw Cargo diagnostics (which can contain registry credentials).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum CargoFailure {
    Conflict,
    Fatal,
    Transient,
}

pub(crate) fn cargo_failure(stdout: &str, stderr: &str) -> (CargoFailure, &'static str) {
    let streams = [stdout.to_ascii_lowercase(), stderr.to_ascii_lowercase()];
    let contains = |tokens: &[&str]| streams.iter().any(|s| tokens.iter().any(|token| s.contains(token)));
    if contains(&["failed to select a version", "could not resolve this conflict"]) {
        (CargoFailure::Conflict, "dependency resolution conflict")
    } else if streams.iter().any(|text| crate::runner::transport_retry_blocked(text)) {
        (
            CargoFailure::Fatal,
            "registry trust, authentication or integrity failure",
        )
    } else if contains(&["failed to parse manifest", "invalid manifest", "invalid type:"]) {
        (CargoFailure::Fatal, "invalid manifest")
    } else if contains(&[
        "timed out",
        "timeout was reached",
        "connection reset",
        "unexpected eof",
        "could not resolve host",
        "temporary failure",
        "502 bad gateway",
        "503 service unavailable",
        "504 gateway timeout",
    ]) {
        (CargoFailure::Transient, "transient registry or Git transport failure")
    } else {
        (CargoFailure::Fatal, "unclassified Cargo error")
    }
}

const CARGO_EDGE_UPGRADE: &[&str] = &[
    "cargo",
    "upgrade",
    "--incompatible",
    "allow",
    "--pinned",
    "ignore",
    "--recursive",
    "true",
    "--exclude",
    "bincode",
];

#[derive(Clone, Copy)]
pub(crate) enum Specialized {
    Zig,
    Docker,
    Gradle,
}

impl std::fmt::Display for Specialized {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Zig => "Zig",
            Self::Docker => "Docker",
            Self::Gradle => "Gradle",
        })
    }
}

pub(crate) enum Action {
    Commands(Vec<Vec<String>>),
    Specialized(Specialized, bool),
}

pub(crate) struct Surface {
    pub(crate) name: &'static str,
    pub(crate) root: PathBuf,
    pub(crate) level: &'static str,
    pub(crate) action: Action,
}

impl Surface {
    fn commands(name: &'static str, root: PathBuf, level: &'static str, commands: &[&[&str]]) -> Self {
        Self {
            name,
            root,
            level,
            action: Action::Commands(
                commands
                    .iter()
                    .map(|command| command.iter().map(ToString::to_string).collect())
                    .collect(),
            ),
        }
    }

    fn special(name: &'static str, root: PathBuf, level: &'static str, kind: Specialized, edge: bool) -> Self {
        Self {
            name,
            root,
            level,
            action: Action::Specialized(kind, edge),
        }
    }
}

fn topmost(paths: &[PathBuf], matches: impl Fn(&Path) -> bool) -> Vec<PathBuf> {
    let unique: BTreeSet<_> = paths
        .iter()
        .filter(|path| matches(path))
        .filter_map(|path| path.parent())
        .collect();
    let mut candidates: Vec<_> = unique.into_iter().collect();
    candidates.sort_unstable_by_key(|path| (path.components().count(), *path));
    let mut roots = Vec::new();
    for root in candidates {
        if !roots.iter().any(|parent: &PathBuf| root.starts_with(parent)) {
            roots.push(root.to_path_buf());
        }
    }
    roots
}

// Callers supply an already filtered Git inventory. A live rolling task may
// accept a local ignored lock alongside a tracked manifest. A portable
// preview must only use companions present in the selected commit.
pub(crate) fn detect(
    repo: &Path,
    paths: &[PathBuf],
    edge: bool,
    available: impl Fn(&str) -> Result<bool>,
    companion: impl Fn(&Path) -> bool,
    read: impl Fn(&Path, u64) -> Result<Vec<u8>>,
) -> Result<Vec<Surface>> {
    let dirs = |names: &[&str]| topmost(paths, |path| names.contains(&name(path)));
    let suffix_dirs = |suffixes: &[&str]| {
        topmost(paths, |path| {
            path.extension()
                .and_then(|extension| extension.to_str())
                .is_some_and(|extension| suffixes.contains(&extension))
        })
    };
    let mut surfaces = Vec::new();
    macro_rules! direct {
        ($name:literal, $files:expr, $level:expr, $($args:expr),+ $(,)?) => {
            for root in dirs($files) {
                surfaces.push(Surface::commands($name, root, $level, &[$($args),+]));
            }
        };
    }
    let compatible = |edge_label| if edge { edge_label } else { "compatible" };

    for root in dirs(&["Cargo.toml"]) {
        let mut commands: Vec<&[&str]> = Vec::new();
        if edge && available("cargo-upgrade")? {
            commands.push(CARGO_EDGE_UPGRADE);
        }
        commands.push(&["cargo", "update"]);
        surfaces.push(Surface::commands("Cargo", root, compatible("major+git"), &commands));
    }
    for root in topmost(paths, |path| {
        name(path) == "uv.lock" || (name(path) == "pyproject.toml" && companion(&path.with_file_name("uv.lock")))
    }) {
        surfaces.push(Surface::commands(
            "uv",
            root,
            "constraints+git",
            &[&["uv", "lock", "--upgrade"]],
        ));
    }
    direct!(
        "Poetry",
        &["poetry.lock"],
        "constraints",
        &["poetry", "update", "--lock"]
    );
    direct!(
        "PDM",
        &["pdm.lock"],
        compatible("major+prerelease"),
        if edge {
            &["pdm", "update", "--unconstrained", "--prerelease", "--no-sync"]
        } else {
            &["pdm", "update", "--no-sync"]
        }
    );
    direct!(
        "Pipenv",
        &["Pipfile", "Pipfile.lock"],
        "constraints",
        &["pipenv", "update"]
    );
    direct!(
        "Pixi",
        &["pixi.toml", "pixi.lock"],
        compatible("manifest+lock"),
        &["pixi", if edge { "upgrade" } else { "update" }, "--no-install"]
    );
    for root in dirs(&["environment.yml", "environment.yaml"]) {
        let file = if paths.contains(&root.join("environment.yml")) {
            "environment.yml"
        } else {
            "environment.yaml"
        };
        surfaces.push(Surface::commands(
            "Conda environment",
            root,
            "manifest-constraints",
            &[&["conda", "env", "update", "--file", file, "--prune"]],
        ));
    }

    for root in dirs(&["package.json"]) {
        let workspace = paths.contains(&root.join("pnpm-workspace.yaml"));
        if workspace || companion(&root.join("pnpm-lock.yaml")) {
            let mut command = vec!["pnpm", "up"];
            if edge {
                command.push("--latest");
            }
            if workspace {
                command.push("--recursive");
            }
            command.extend(["--include-github-actions", "--ignore-scripts"]);
            surfaces.push(Surface::commands(
                "pnpm",
                root,
                if edge { "major+actions" } else { "compatible+actions" },
                &[&command],
            ));
        } else if companion(&root.join("bun.lock")) || companion(&root.join("bun.lockb")) {
            let mut command = vec!["bun", "update", "--ignore-scripts"];
            if edge {
                command.push("--latest");
            }
            let manifest = read(&root.join("package.json"), 1024 * 1024)?;
            let package: serde_json::Value = crate::strict_json::parse(&manifest)?;
            if package.get("workspaces").is_some_and(|value| match value {
                serde_json::Value::Array(values) => !values.is_empty(),
                serde_json::Value::Object(values) => !values.is_empty(),
                _ => false,
            }) {
                command.push("--recursive");
            }
            surfaces.push(Surface::commands("Bun", root, compatible("major"), &[&command]));
        } else if companion(&root.join("yarn.lock")) {
            let lock = read(&root.join("yarn.lock"), 32 * 1024 * 1024)?;
            let classic = std::str::from_utf8(&lock)?
                .lines()
                .any(|line| line == "# yarn lockfile v1");
            let command: &[&str] = if classic && edge {
                &["yarn", "upgrade", "--latest", "--ignore-scripts"]
            } else if classic {
                &["yarn", "upgrade", "--ignore-scripts"]
            } else if edge {
                &["yarn", "up", "*", "--mode=skip-build"]
            } else {
                &["yarn", "up", "-R", "*", "--mode=skip-build"]
            };
            surfaces.push(Surface::commands("Yarn", root, compatible("major"), &[command]));
        } else if companion(&root.join("package-lock.json")) || companion(&root.join("npm-shrinkwrap.json")) {
            let mut commands: Vec<&[&str]> = Vec::new();
            let major = edge && available("ncu")?;
            if major {
                commands.push(&["ncu", "-u"]);
            }
            let npm = ["npm", if major { "install" } else { "update" }, "--ignore-scripts"];
            commands.push(&npm);
            surfaces.push(Surface::commands(
                "npm",
                root,
                if major { "major" } else { "compatible" },
                &commands,
            ));
        }
    }
    if paths
        .iter()
        .any(|path| path.strip_prefix(repo).is_ok_and(actions) || matches!(name(path), "action.yml" | "action.yaml"))
    {
        surfaces.push(Surface::commands(
            "GitHub Actions",
            repo.into(),
            "latest+sha-pin",
            &[&[
                "pinact",
                "run",
                "--update",
                "--branch-to-tag",
                "^main$",
                "--branch-to-tag",
                "^master$",
                "--branch-to-tag",
                "^stable$",
            ]],
        ));
    }
    direct!(
        "Deno",
        &["deno.json", "deno.jsonc"],
        compatible("major"),
        if edge {
            &["deno", "update", "--latest", "--recursive"]
        } else {
            &["deno", "update", "--recursive"]
        }
    );
    direct!(
        "Go Modules",
        &["go.mod"],
        "module-path edge",
        &["go", "get", "-u", "./..."],
        &["go", "mod", "tidy"]
    );
    for root in dirs(&["build.zig.zon"]) {
        surfaces.push(Surface::special(
            "Zig packages",
            root,
            compatible("github-head"),
            Specialized::Zig,
            edge,
        ));
    }
    direct!(
        "SwiftPM",
        &["Package.swift"],
        "constraints",
        &["swift", "package", "update"]
    );
    direct!("CocoaPods", &["Podfile"], "constraints", &["pod", "update"]);
    direct!(
        "Maven",
        &["pom.xml"],
        if edge { "major" } else { "releases" },
        if edge {
            &[
                "mvn",
                "-q",
                "versions:use-latest-versions",
                "versions:update-properties",
                "-DgenerateBackupPoms=false",
            ]
        } else {
            &[
                "mvn",
                "-q",
                "versions:use-latest-releases",
                "-DgenerateBackupPoms=false",
            ]
        }
    );
    for root in dirs(&[
        "settings.gradle",
        "settings.gradle.kts",
        "build.gradle",
        "build.gradle.kts",
    ]) {
        surfaces.push(Surface::special(
            "Gradle",
            root,
            compatible("integration+prerelease+nightly"),
            Specialized::Gradle,
            edge,
        ));
    }
    for root in suffix_dirs(&["csproj", "fsproj", "vbproj", "sln"]) {
        surfaces.push(Surface::commands(
            ".NET / NuGet",
            root,
            "highest-available",
            &[&["dotnet", "package", "update", "--project", "."]],
        ));
    }
    direct!(
        "Composer",
        &["composer.json"],
        "constraints",
        &[
            "composer",
            "update",
            "--with-all-dependencies",
            "--no-interaction",
            "--no-scripts",
            "--no-plugins"
        ]
    );
    direct!("Bundler", &["Gemfile"], "constraints", &["bundle", "update"]);
    direct!(
        "Conan",
        &["conanfile.py", "conanfile.txt"],
        "constraints",
        &["conan", "install", ".", "--update", "--build=missing"]
    );
    direct!(
        "vcpkg",
        &["vcpkg.json"],
        "baseline",
        &["vcpkg", "x-update-baseline", "--add-initial-baseline"]
    );
    direct!("Mix/Hex", &["mix.exs"], "constraints", &["mix", "deps.update", "--all"]);
    direct!("rebar3", &["rebar.config"], "constraints", &["rebar3", "upgrade"]);
    for root in dirs(&["Project.toml"]) {
        if companion(&root.join("Manifest.toml")) {
            surfaces.push(Surface::commands(
                "Julia",
                root,
                "constraints",
                &[&["julia", "--project=.", "-e", "using Pkg; Pkg.update()"]],
            ));
        }
    }
    direct!(
        "R/renv",
        &["renv.lock"],
        "constraints",
        &["Rscript", "-e", "renv::update(prompt = FALSE)"]
    );
    for root in topmost(paths, dockerfile) {
        surfaces.push(Surface::special(
            "Docker images",
            root,
            compatible("tag+digest-edge"),
            Specialized::Docker,
            edge,
        ));
    }
    if available("nix")? {
        direct!("Nix Flake", &["flake.lock"], "edge", &["nix", "flake", "update"]);
    }
    direct!(
        "pre-commit",
        &[".pre-commit-config.yaml", ".pre-commit-config.yml"],
        "edge",
        &["pre-commit", "autoupdate"]
    );
    if paths.contains(&repo.join(".gitmodules")) {
        surfaces.push(Surface::commands(
            "Git submodules",
            repo.into(),
            "remote-head",
            &[&[
                "git",
                "-c",
                "core.hooksPath=/dev/null",
                "submodule",
                "update",
                "--init",
                "--remote",
                "--recursive",
            ]],
        ));
    }
    for root in suffix_dirs(&["tf"]) {
        surfaces.push(Surface::commands(
            "Terraform",
            root,
            "provider/module constraints",
            &[&["terraform", "init", "-upgrade", "-backend=false"]],
        ));
    }
    if available("mise")? {
        direct!(
            "mise toolchains",
            &["mise.toml", ".tool-versions"],
            "edge",
            &["mise", "upgrade"]
        );
    }
    Ok(surfaces)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cargo_issues_never_log_registry_credentials_or_retry_trust_errors() {
        for (stdout, stderr, class) in [
            ("connection RESET", "", CargoFailure::Transient),
            ("Timed out", "CERTIFICATE rejected", CargoFailure::Fatal),
            ("hash mismatch", "unexpected EOF", CargoFailure::Fatal),
            ("connection reset", "cancelled", CargoFailure::Fatal),
            ("checksum failure", "503 Service unavailable", CargoFailure::Fatal),
            ("", "failed to select a version", CargoFailure::Conflict),
            ("invalid manifest", "temporary failure", CargoFailure::Fatal),
            ("", "other error", CargoFailure::Fatal),
        ] {
            let (issue, reason) = cargo_failure(stdout, &format!("{stderr} private-fixture"));
            assert_eq!(issue, class);
            assert!(!reason.contains("private-fixture"));
        }
    }

    #[test]
    fn edge_cargo_upgrade_respects_project_pins() {
        assert!(CARGO_EDGE_UPGRADE.windows(2).any(|args| args == ["--pinned", "ignore"]));
        assert!(
            CARGO_EDGE_UPGRADE
                .windows(2)
                .any(|args| args == ["--incompatible", "allow"])
        );
    }

    #[test]
    fn compatible_plan_uses_outer_roots_and_actual_companions() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let paths: Vec<_> = [
            "nested/Cargo.toml",
            "Cargo.toml",
            "js/package.json",
            "js/pnpm-workspace.yaml",
            "js/nested/package.json",
            "other/package.json",
            "misc/pyproject.toml",
            "uv/uv.lock",
            "Dockerfile.release",
            ".github/workflows/verify.yml",
            "flake.lock",
            "unrelated.txt",
        ]
        .into_iter()
        .map(|path| root.join(path))
        .collect();
        let surfaces = detect(
            root,
            &paths,
            false,
            |_| Ok(false),
            |path| paths.iter().any(|p| p == path),
            |_, _| unreachable!(),
        )?;
        assert_eq!(
            surfaces.iter().map(|s| s.name).collect::<Vec<_>>(),
            ["Cargo", "uv", "pnpm", "GitHub Actions", "Docker images"]
        );
        assert_eq!(surfaces[0].root, root);
        assert_eq!(surfaces[1].root, root.join("uv"));
        let Action::Commands(js) = &surfaces[2].action else {
            panic!("expected pnpm")
        };
        assert_eq!(
            js[0],
            [
                "pnpm",
                "up",
                "--recursive",
                "--include-github-actions",
                "--ignore-scripts"
            ]
        );
        assert!(matches!(
            surfaces[4].action,
            Action::Specialized(Specialized::Docker, false)
        ));
        Ok(())
    }

    #[test]
    fn edge_respects_tool_availability_and_rejects_ambiguous_manifests() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path();
        let paths = [
            root.join("Cargo.toml"),
            root.join("package.json"),
            root.join("flake.lock"),
        ];
        let surfaces = detect(
            root,
            &paths,
            true,
            |name| Ok(name != "ncu"),
            |path| name(path) == "package-lock.json",
            |_, _| unreachable!(),
        )?;
        let Action::Commands(cargo) = &surfaces[0].action else {
            panic!("expected cargo")
        };
        assert_eq!(cargo[0], CARGO_EDGE_UPGRADE);
        let Action::Commands(npm) = &surfaces[1].action else {
            panic!("expected npm")
        };
        assert_eq!(npm[0], ["npm", "update", "--ignore-scripts"]);
        assert_eq!(surfaces[2].name, "Nix Flake");
        assert!(
            detect(
                root,
                &paths,
                false,
                |_| Ok(false),
                |path| name(path) == "bun.lock",
                |_, _| Ok(br#"{"workspaces":[],"workspaces":{}}"#.to_vec())
            )
            .is_err()
        );
        Ok(())
    }
}
