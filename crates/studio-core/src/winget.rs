//! WinGet's exact-query protocol. The host owns execution, elevation,
//! localization and whether a reboot can complete a specific task.
use anyhow::{Context, Result, ensure};

pub const NO_APPLICATIONS_FOUND: u32 = 0x8a15_0014;
pub const UPDATE_NOT_APPLICABLE: u32 = 0x8a15_002b;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum Source {
    Community,
    Store,
}
impl Source {
    fn name(self) -> &'static str {
        match self {
            Self::Community => "winget",
            Self::Store => "msstore",
        }
    }

    pub fn exact(self, id: &str, install: bool) -> Vec<&str> {
        let mut args = vec![
            if install { "install" } else { "list" },
            "--id",
            id,
            "--exact",
            "--source",
            self.name(),
            "--disable-interactivity",
        ];
        if install {
            args.extend(["--silent", "--no-upgrade"]);
        }
        args
    }
}

pub fn table_separator(line: &str) -> bool {
    let line = line.trim();
    line.len() >= 8 && line.bytes().all(|b| b == b'-')
}

fn version(value: &str) -> bool {
    (1..=128).contains(&value.len())
        && !value.contains("..")
        && !value.ends_with('.')
        && value
            .strip_prefix(['v', 'V'])
            .unwrap_or(value)
            .as_bytes()
            .first()
            .is_some_and(u8::is_ascii_digit)
        && value
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b".+_-~".contains(&b))
}

#[derive(Debug, PartialEq, Eq)]
pub struct Installed {
    pub id: String,
    pub version: String,
}

/// Only NO_APPLICATIONS_FOUND with no conflicting evidence means absent.
/// Require a single row below the separator. Never infer an installation
/// from a diagnostic, a prefix, a truncated ID or the requested display name.
pub fn listed(
    source: Source,
    id: &str,
    code: u32,
    stdout: &str,
    stderr: &str,
) -> Result<Option<Installed>> {
    ensure!(
        stderr.trim().is_empty()
            && stdout.len() <= crate::MAX_INPUT_BYTES as usize
            && !stdout.contains(['\u{fffd}', '\0'])
            && !id.is_empty(),
        "Incomplete WinGet inventory or source diagnostics"
    );
    let text = crate::diagnostics::without_ansi(stdout);
    if code == NO_APPLICATIONS_FOUND {
        ensure!(
            !text.lines().any(table_separator)
                && !text.split_whitespace().any(|t| t.eq_ignore_ascii_case(id)),
            "Conflicting WinGet absence evidence"
        );
        return Ok(None);
    }
    ensure!(code == 0, "WinGet inspection failed (0x{code:08x})");
    let mut lines = text.lines();
    let mut columns = 0;
    lines
        .find(|line| {
            if table_separator(line) {
                return true;
            }
            if !line.trim().is_empty() {
                columns = line.split_whitespace().count();
            }
            false
        })
        .context("Missing WinGet list table")?;
    ensure!(columns >= 3, "Missing WinGet list headings");
    let mut selected = None;
    for line in lines {
        ensure!(!table_separator(line), "Multiple WinGet result tables");
        let fields = line.split_whitespace().collect::<Vec<_>>();
        if fields.is_empty() {
            continue;
        }
        let index = fields
            .iter()
            .rposition(|value| value.eq_ignore_ascii_case(id))
            .context("Unexpected WinGet list row")?;
        let rest = &fields[index + 1..];
        let versions = if rest
            .last()
            .is_some_and(|value| value.eq_ignore_ascii_case(source.name()))
        {
            &rest[..rest.len() - 1]
        } else {
            rest
        };
        ensure!(
            index != 0 && matches!(versions.len(), 1 | 2) && versions.iter().all(|v| version(v)),
            "Missing WinGet package version or mismatched source"
        );
        // With two trailing fields the requested token could be the end
        // of the display name, followed by a digit-leading ID (7zip.7zip).
        // Require a numeric release prefix here, not for a lone version.
        if let [installed, _] = versions {
            let release = installed.strip_prefix(['v', 'V']).unwrap_or(installed);
            let major = release
                .split(['.', '+', '-', '_', '~'])
                .next()
                .unwrap_or_default();
            ensure!(
                major.bytes().all(|b| b.is_ascii_digit()),
                "Ambiguous WinGet package ID and version"
            );
        }
        ensure!(
            selected
                .replace(Installed {
                    id: fields[index].to_owned(),
                    version: versions[0].to_owned()
                })
                .is_none(),
            "Multiple WinGet package matches"
        );
    }
    Ok(Some(
        selected.context("WinGet list omitted the exact package ID")?,
    ))
}

pub fn already_installed(code: u32) -> bool {
    matches!(code, 0x8a15_0061 | 0x8a15_010d | UPDATE_NOT_APPLICABLE)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn a_negative_exact_query_must_be_explicit_and_uncontested() -> Result<()> {
        let query = |code, text: &str, stderr: &str| {
            listed(Source::Community, "Git.Git", code, text, stderr)
        };
        let table = "名称 标识符 版本 源\r\n------------------\r\n";
        assert_eq!(query(NO_APPLICATIONS_FOUND, "没有软件包", "")?, None);
        for (code, out, err) in [
            (NO_APPLICATIONS_FOUND, table, ""),
            (NO_APPLICATIONS_FOUND, "Git.Git", ""),
            (NO_APPLICATIONS_FOUND, "", "source warning"),
            (UPDATE_NOT_APPLICABLE, "", ""),
            (0, "No installed Git.Git package", ""),
            (0, "Git Git.Git 2.0 winget", ""),
            (5, "", "source failed"),
        ] {
            assert!(query(code, out, err).is_err());
        }
        for row in [
            "Git Git.GitLFS 2.0 winget",
            "Git Git.Git Unknown winget",
            "Git Git.Git VV1 winget",
            "Git Git.Git 1... winget",
            "Git Git.Git 2.0 winget\nTool Other.Tool 1.1 winget",
            "Git Git.Git 2.0 msstore",
            "Git Git.Git 2.0 winget\nGit Git.Git 2.0 winget",
            "Git.Git 2.0 winget",
            "Git Git.Git… 2.0 winget",
            "Git.Git Microsoft.Git 2.0 winget",
            "Not Git.Git Other.Tool2 2.0 winget",
            "Git Git.Git 2.0 winget\n------------",
        ] {
            assert!(query(0, &format!("{table}{row}"), "").is_err(), "{row}");
        }
        let row = format!("{table}Git for Windows \u{1b}[32mGit.Git\u{1b}[0m 2.50.0 2.51.0 winget");
        assert_eq!(
            query(0, &row, "")?.map(|item| item.version).as_deref(),
            Some("2.50.0")
        );
        assert!(query(0, &row, "warning").is_err());
        assert_eq!(
            listed(
                Source::Store,
                "9TEST0000001",
                0,
                &format!("{table}演示 9TEST0000001 1.2.3 msstore"),
                ""
            )?
            .map(|item| item.version)
            .as_deref(),
            Some("1.2.3")
        );
        Ok(())
    }

    #[test]
    fn a_display_name_cannot_supply_the_requested_id() -> Result<()> {
        let table =
            "Name          Id          Version Source\n----------------------------------------\n";
        let row = format!("{table}Demo Demo.App 7zip.7zip   1.2.3   winget");
        let query = |id, text: &str| listed(Source::Community, id, 0, text, "");
        assert!(query("Demo.App", &row).is_err());
        assert_eq!(query("7zip.7zip", &row)?.unwrap().version, "1.2.3");
        let update = "Name Id Version Available Source\n--------------------------------\nDemo Demo.App v1.2-rc1 1.2 winget";
        assert_eq!(query("Demo.App", update)?.unwrap().version, "v1.2-rc1");
        Ok(())
    }

    #[test]
    fn exact_install_keeps_its_source_and_does_not_change_agreements_or_upgrade() {
        for source in [Source::Community, Source::Store] {
            let list = source.exact("id", false);
            let install = source.exact("id", true);
            assert_eq!(
                &list[1..],
                [
                    "--id",
                    "id",
                    "--exact",
                    "--source",
                    source.name(),
                    "--disable-interactivity"
                ]
            );
            assert_eq!(&install[1..list.len()], &list[1..]);
            assert_eq!(&install[list.len()..], ["--silent", "--no-upgrade"]);
        }
    }
}
