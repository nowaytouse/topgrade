use super::{files, process};
pub(super) use crate::maintenance::dependencies::{Action, Specialized, Surface};
use color_eyre::eyre::Result;
use std::path::Path;

pub(super) fn detect(repo: &Path, edge: bool) -> Result<Vec<Surface>> {
    crate::maintenance::dependencies::detect(
        repo,
        &files::tracked(repo)?,
        edge,
        |tool| Ok(process::find_tool(tool)?.is_some()),
        |path| path.symlink_metadata().is_ok_and(|info| info.is_file()),
        |path, limit| Ok(files::read(path, limit)?.bytes),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compatible_keeps_existing_package_constraints_and_topmost_workspace() -> Result<()> {
        let temp = tempfile::tempdir()?;
        let root = temp.path().canonicalize()?;
        std::fs::write(root.join("Cargo.toml"), "")?;
        std::fs::create_dir(root.join("member"))?;
        std::fs::write(root.join("member/Cargo.toml"), "")?;
        std::fs::write(root.join("package.json"), "{}")?;
        std::fs::write(root.join("pnpm-lock.yaml"), "")?;
        std::fs::write(root.join(".gitignore"), "uv.lock\nlauncher_app/\npackage.json\n")?;
        std::fs::create_dir(root.join("misc"))?;
        std::fs::write(root.join("misc/pyproject.toml"), "")?;
        std::fs::create_dir(root.join("launcher_app"))?;
        std::fs::write(root.join("launcher_app/package.json"), "{}")?;
        std::fs::write(root.join("launcher_app/package-lock.json"), "{}")?;
        std::fs::write(root.join("uv.lock"), "")?;
        std::fs::write(root.join("misc/uv.lock"), "")?;
        let git =
            process::find_tool("git")?.ok_or_else(|| color_eyre::eyre::eyre!("Git fixture dependency missing"))?;
        for args in [
            &["init", "--quiet"][..],
            &[
                "add",
                "--",
                ".gitignore",
                "Cargo.toml",
                "member/Cargo.toml",
                "pnpm-lock.yaml",
                "misc/pyproject.toml",
            ][..],
            &["add", "--force", "--", "package.json"][..],
        ] {
            let mut command = process::command(&git, &root);
            command.args(args);
            assert!(process::capture(command, process::QUERY_TIMEOUT)?.status.success());
        }
        let plan = detect(&root, false)?;
        assert_eq!(
            plan.iter().map(|surface| surface.name).collect::<Vec<_>>(),
            ["Cargo", "uv", "pnpm"],
        );
        let Action::Commands(cargo) = &plan[0].action else {
            panic!("not Cargo commands")
        };
        assert_eq!(cargo, &[vec!["cargo", "update"]]);
        assert_eq!(plan[1].root, root.join("misc"));
        assert!(files::snapshot(&root)?.contains_key(Path::new("misc/uv.lock")));
        let Action::Commands(pnpm) = &plan[2].action else {
            panic!("not pnpm commands")
        };
        assert!(!pnpm[0].iter().any(|argument| argument == "--latest"));
        assert!(pnpm[0].iter().any(|argument| argument == "--ignore-scripts"));
        assert_eq!(plan[0].root, root);
        Ok(())
    }
}
