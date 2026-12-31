//! Display copies only. Parsers, the actual invocation, and private raw logs
//! must never be reconstructed from a filtered diagnostic.
use regex::Regex;
use std::{borrow::Cow, ffi::OsStr, sync::LazyLock};

const MASK: &str = "<redacted>";

pub fn without_ansi(text: &str) -> Cow<'_, str> {
    static ANSI: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(r"\x1b\[[0-?]*[ -/]*[@-~]|\x1b\](?:[^\x07\x1b]|\x1b[^\\])*(?:\x07|\x1b\\)")
            .expect("static terminal escape pattern")
    });
    if !text.contains('\x1b') {
        return Cow::Borrowed(text);
    }
    ANSI.replace_all(text, "")
}

/// Best effort for common credential fields, headers and URL forms. Inspect
/// raw hyperlinks as well as text split by terminal formatting. A match
/// suppresses the whole block, including multiline keys and continuations.
pub fn sensitive(value: &str) -> bool {
    static SENSITIVE: LazyLock<Regex> = LazyLock::new(|| {
        Regex::new(
            r#"(?ix)
        (?:authorization|cookie|password|passwd|token|secret|api[_-]?key|access[_-]?key|
           credential|private[_-]?key|client[_-]?secret|_auth|passphrase|proxy[_-]?auth)
           (?:["']?\s*[:=]|\s+|$)
        | ://[^\s]*[@?]
        | (?:^|\s)--(?:header|user|proxy-user|data(?:-binary|-raw|-urlencode)?|env)(?:=|\s|$)
        | (?:^|\s)-(?:encodedcommand|enc)(?:[:=]|\s|$)
        | (?:^|\s)-(?-i:[HudU])\s
        | -----BEGIN[^\r\n]*PRIVATE\s+KEY-----
        | \bbearer\s+\S+"#,
        )
        .expect("static diagnostic pattern")
    });
    SENSITIVE.is_match(value)
        || (value.contains('\x1b') && SENSITIVE.is_match(&without_ansi(value)))
}

pub fn text(value: &str) -> &str {
    if sensitive(value) { MASK } else { value }
}

/// Keep ordinary error chains intact, but suppress values in a nested cause.
pub fn error_chain(error: &anyhow::Error) -> String {
    let message = format!("{error:#}");
    if sensitive(&message) {
        MASK.into()
    } else {
        message
    }
}

/// Keep one display entry per argument. A hidden value can itself be a
/// second option, so it must still update the state for the next argument.
pub fn arguments(args: impl IntoIterator<Item = impl AsRef<OsStr>>) -> Vec<String> {
    let mut hide_next = false;
    args.into_iter()
        .map(|arg| {
            let value = arg.as_ref().to_string_lossy();
            let plain = without_ansi(&value);
            let short = ["-H", "-u", "-d", "-U"]
                .into_iter()
                .any(|flag| plain.starts_with(flag));
            let named = sensitive(&value);
            let marked = short || named;
            let option = marked
                && plain.starts_with('-')
                && plain
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b"-_.".contains(&c))
                && (named || plain.len() == 2);
            let hidden = std::mem::replace(&mut hide_next, option);
            if hidden || (marked && (!option || plain != value || (short && plain.len() > 2))) {
                MASK.to_owned()
            } else {
                value.into_owned()
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn argv_masks_adjacent_flags_attached_values_and_raw_hyperlinks() {
        let args = [
            "--token",
            "--password",
            "fixture1",
            "-Hfixture2",
            "-ufixture3",
            "-dfoo=fixture4",
            "-EncodedCommand",
            "fixture5",
            "--api_key=fixture6",
            "--header",
            "fixture7",
            "-Ufixture8",
            "\x1b]8;;https://host.invalid/?sig=fixture9\x07URL\x1b]8;;\x07",
            "--dry-run",
            "目录 用户",
            "--user-data-dir",
            "C:\\用户\\App Data",
        ];
        let display = arguments(args);
        assert_eq!(display.len(), args.len());
        assert!(!display.join(" ").contains("fixture"), "{display:?}");
        assert_eq!(&display[13..], &args[13..]);
        assert_eq!(args[2], "fixture1");
        assert!(
            !arguments([
                "-UserToken",
                "fixture",
                "-Hsecret",
                "private",
                "--token",
                "--token",
                "fixture"
            ])
            .join(" ")
            .contains("fixture")
        );
    }
    #[test]
    fn diagnostics_cover_multiline_and_split_keys_without_rewriting_clean_output() {
        for sample in [
            "-----BEGIN RSA PRIVATE KEY-----\nfixture",
            "Proxy-Authorization: Basic fixture",
            "autho\x1b[31mrization:\x1b[0m fixture",
            "COOKIE=\r\nfixture",
            "npm:_authToken=fixture",
            r#"{"access_token": "fixture"}"#,
            "Bearer fixture",
            "https://user:fixture@host.invalid",
            "https://host.invalid/path?sig=fixture",
            "tool --data-binary fixture",
        ] {
            assert_eq!(text(sample), MASK);
        }
        for sample in [
            "1.0.0-beta.1",
            "文件夹/パス",
            "更新失败\r\n\x1b[31méchec\x1b[0m",
            "D:\\Projects\\tokens\\Cargo.toml",
        ] {
            assert_eq!(text(sample), sample);
        }
        assert_eq!(
            without_ansi("\x1b[32m合成\x1b[0m \x1b]8;;https://test.invalid/\x1b\\link\x1b]8;;\x07"),
            "合成 link"
        );
    }
}
