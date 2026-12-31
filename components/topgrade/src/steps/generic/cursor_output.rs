pub(super) fn compact_notice(stderr: &mut Vec<u8>, compact: bool) {
    if compact && only_url_notice(stderr) {
        *stderr = b"Cursor CLI uses deprecated url.parse() (DEP0169). Use --verbose for details.\n".to_vec();
    }
}

const NOTICE: &str = "[DEP0169] DeprecationWarning: `url.parse()` behavior is not standardized and prone to errors that have security implications. Use the WHATWG URL API instead. CVEs are not issued for `url.parse()` vulnerabilities.";
const TRACE: &str = "(Use `Cursor --trace-deprecation ...` to show where the warning was created)";

// Only shorten Cursor's complete, standalone diagnostic. Mixed or changed output is replayed verbatim.
fn only_url_notice(stderr: &[u8]) -> bool {
    let Ok(text) = std::str::from_utf8(stderr) else {
        return false;
    };
    let mut lines = text.lines();
    let Some((pid, message)) = lines.next().and_then(|s| s.strip_prefix("(node:")?.split_once(") ")) else {
        return false;
    };
    !pid.is_empty()
        && pid.bytes().all(|b| b.is_ascii_digit())
        && message == NOTICE
        && lines.next() == Some(TRACE)
        && lines.next().is_none()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn recognizes_only_the_standalone_cursor_notice() {
        let notice = format!("(node:123) {NOTICE}\r\n{TRACE}\r\n");
        assert!(only_url_notice(notice.as_bytes()));
        let mut stderr = notice.as_bytes().to_vec();
        compact_notice(&mut stderr, false);
        assert_eq!(stderr, notice.as_bytes());
        compact_notice(&mut stderr, true);
        assert!(stderr.starts_with(b"Cursor CLI uses deprecated"));
        assert!(only_url_notice(notice.replace("\r\n", "\n").as_bytes()));
        assert!(!only_url_notice(format!("{notice}another warning").as_bytes()));
        assert!(!only_url_notice(notice.replace("Cursor", "Code").as_bytes()));
        assert!(!only_url_notice(notice.replace("DEP0169", "DEP9999").as_bytes()));
        assert!(!only_url_notice(b"\xff"));
    }
}
