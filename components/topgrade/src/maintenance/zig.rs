//! Read a reviewed Zig manifest without executing its build script.
use color_eyre::eyre::{ContextCompat, Result, ensure};
use regex::Regex;
use std::sync::LazyLock;
fn block(text: &str, open: usize) -> Option<&str> {
    let bytes = text.as_bytes();
    let mut cursor = open;
    let mut depth = 0_u32;
    let mut quoted = false;
    while let Some(&byte) = bytes.get(cursor) {
        match byte {
            b'\\' if quoted => cursor += 1,
            b'"' => quoted = !quoted,
            b'{' if !quoted => depth += 1,
            b'}' if !quoted => {
                depth = depth.checked_sub(1)?;
                if depth == 0 {
                    return Some(&text[open + 1..cursor]);
                }
            }
            b'/' if !quoted && bytes.get(cursor + 1) == Some(&b'/') => {
                cursor += bytes[cursor..].iter().position(|&value| value == b'\n')?;
            }
            _ => {}
        }
        cursor += 1;
    }
    None
}

fn github_zig_url(value: &str) -> Option<String> {
    let path = if let Some(path) = value.strip_prefix("git+https://github.com/") {
        path.split(['?', '#']).next()?
    } else {
        value.strip_prefix("https://github.com/")?.split_once("/archive/")?.0
    };
    let (owner, repo) = path.split_once('/')?;
    let repo = repo.strip_suffix(".git").unwrap_or(repo);
    let safe = |part: &str| {
        !part.is_empty()
            && !matches!(part, "." | "..")
            && part
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    };
    (safe(owner) && safe(repo)).then(|| format!("git+https://github.com/{owner}/{repo}.git"))
}

pub(crate) fn zig_dependencies(text: &str) -> Result<(Vec<(String, String)>, usize)> {
    static DEPS: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"(?m)^[ \t]*\.dependencies\s*=\s*\.\{").unwrap());
    static ENTRY: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r#"(?m)^[ \t]*\.(?:@"([^"\r\n]+)"|([A-Za-z_][A-Za-z0-9_]*))[ \t]*=[ \t]*\.\{"#).unwrap()
    });
    static URL: LazyLock<Regex> = LazyLock::new(|| Regex::new(r#"(?m)^[ \t]*\.url\s*=\s*"([^"\r\n]+)""#).unwrap());
    let Some(outer) = DEPS.find(text) else {
        return Ok((Vec::new(), 0));
    };
    let body = block(text, outer.end() - 1).context("Unterminated Zig dependency block")?;
    let mut remaining = body;
    let mut updates = Vec::new();
    let mut unsupported = 0;
    while let Some(entry) = ENTRY.captures(remaining) {
        let start = entry.get(0).context("Missing Zig dependency entry")?.end();
        let name = entry
            .get(1)
            .or_else(|| entry.get(2))
            .context("Missing Zig dependency name")?
            .as_str();
        let declaration = block(remaining, start - 1).context("Unterminated Zig dependency entry")?;
        if let Some(url) = URL.captures(declaration) {
            ensure!(!name.contains(char::is_control), "Invalid Zig dependency name");
            if let Some(target) = github_zig_url(&url[1]) {
                updates.push((name.to_owned(), target));
            } else {
                unsupported += 1;
            }
        }
        remaining = &remaining[start + declaration.len() + 1..];
    }
    Ok((updates, unsupported))
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_supported_zig_urls_are_rewritten() -> Result<()> {
        let source = r#".{
    .dependencies = .{
        .@"reviewed-tool" = .{
            // Ignore braces in comments: }
            .url = "https://github.com/example/zig-tool/archive/abc.tar.gz",
        },
        .other = .{
            .url = "https://github.com.example.net/repo/file",
        },
    },
}"#;
        let (plans, skipped) = zig_dependencies(source)?;
        assert_eq!(
            plans,
            [(
                "reviewed-tool".into(),
                "git+https://github.com/example/zig-tool.git".into()
            )]
        );
        assert_eq!(skipped, 1);
        assert!(github_zig_url("git+https://github.com/example/repo/subpath").is_none());
        Ok(())
    }
}
