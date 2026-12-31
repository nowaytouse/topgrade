//! Git environment boundaries. Selected checkouts may use user settings.
//! A public source must not follow a user-configured rewrite or prompt.
use std::{
    env,
    ffi::{OsStr, OsString},
    path::Path,
    process::Command,
};
// Repository-local Git environment, based on git rev-parse --local-env-vars.
// Keep system/global config, protocol restrictions, and GIT_NO_REPLACE_OBJECTS.
// A parent checkout must not redirect an independently selected checkout.
const REPO_ENV: &[&str] = &[
    "GIT_ALTERNATE_OBJECT_DIRECTORIES",
    "GIT_CONFIG",
    "GIT_CONFIG_PARAMETERS",
    "GIT_CONFIG_COUNT",
    "GIT_OBJECT_DIRECTORY",
    "GIT_DIR",
    "GIT_WORK_TREE",
    "GIT_IMPLICIT_WORK_TREE",
    "GIT_GRAFT_FILE",
    "GIT_INDEX_FILE",
    "GIT_REPLACE_REF_BASE",
    "GIT_PREFIX",
    "GIT_SHALLOW_FILE",
    "GIT_COMMON_DIR",
    "GIT_NAMESPACE",
    "GIT_INTERNAL_SUPER_PREFIX",
    "GIT_SSL_NO_VERIFY",
];

/// Also drop the payload of command-scoped config. Removing COUNT alone
/// would still pass e.g. authentication headers to unrelated build tools.
pub fn repository_keys() -> impl Iterator<Item = OsString> {
    REPO_ENV
        .iter()
        .map(OsString::from)
        .chain(env::vars_os().filter_map(|(name, _)| {
            let upper = name.to_string_lossy().to_ascii_uppercase();
            (upper.starts_with("GIT_CONFIG_KEY_") || upper.starts_with("GIT_CONFIG_VALUE_"))
                .then_some(name)
        }))
}

fn permits_https(value: &OsStr) -> bool {
    value
        .as_encoded_bytes()
        .split(|b| *b == b':')
        .any(|part| part == b"https")
}

/// Use only in a selected source directory or a fresh workspace. Deliberately
/// retain platform PATH and transport choices, never inherited Git helpers.
/// Do not expand a caller's stricter transport allow-list.
pub fn public_source(command: &mut Command, workspace: &Path) {
    let https = env::var_os("GIT_ALLOW_PROTOCOL")
        .as_deref()
        .is_none_or(permits_https)
        && crate::network::inherited_value(command, "GIT_ALLOW_PROTOCOL")
            .as_deref()
            .is_none_or(permits_https);
    let keys: Vec<_> = env::vars_os()
        .map(|(name, _)| name)
        .chain(command.get_envs().map(|(name, _)| name.to_owned()))
        .filter(|name| {
            let name = name.to_string_lossy().to_ascii_uppercase();
            name.starts_with("GIT_") || name == "SSH_ASKPASS"
        })
        .collect();
    for name in keys {
        command.env_remove(name);
    }
    command
        .current_dir(workspace)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env(
            "GIT_CONFIG_GLOBAL",
            if cfg!(windows) { "NUL" } else { "/dev/null" },
        )
        .env(
            "GIT_CEILING_DIRECTORIES",
            workspace.parent().unwrap_or(workspace),
        )
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .env("GIT_ALLOW_PROTOCOL", if https { "https" } else { "!" });
    #[cfg(unix)]
    command
        .env("GIT_ASKPASS", "/usr/bin/false")
        .env("SSH_ASKPASS", "/usr/bin/false");
}

/// Anonymous ref queries and staged Git downloads have a disposable HOME.
/// Cargo and managed checkouts use the Git policy above but retain a
/// platform-selected toolchain or account home.
pub fn anonymous(command: &mut Command, workspace: &Path) {
    public_source(command, workspace);
    command
        .env("HOME", workspace)
        .env("USERPROFILE", workspace)
        .env("XDG_CONFIG_HOME", workspace);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn honors_protocol_boundaries() {
        for s in ["https", "file:https:ssh", ":https:"] {
            assert!(permits_https(OsStr::new(s)));
        }
        for s in [
            "",
            "file",
            "https-extra",
            "nonhttps",
            "http:HTTPS",
            " https",
        ] {
            assert!(!permits_https(OsStr::new(s)));
        }
    }

    #[test]
    fn public_lookup_drops_redirects_and_keeps_transport_restrictions() {
        let dir = tempfile::tempdir().unwrap();
        let mut cmd = Command::new("git");
        cmd.env("GIT_CONFIG_COUNT", "1")
            .env("GIT_CONFIG_KEY_0", "url.other.insteadOf")
            .env("GIT_CONFIG_VALUE_0", "https://github.com/")
            .env("GIT_DIR", "other")
            .env("GIT_WORK_TREE", "elsewhere")
            .env("GIT_SSL_NO_VERIFY", "1")
            .env("GIT_ASKPASS", "private")
            .env("GIT_ALLOW_PROTOCOL", "file")
            .env("HTTPS_PROXY", "https://proxy.invalid/");
        anonymous(&mut cmd, dir.path());
        assert_eq!(cmd.get_current_dir(), Some(dir.path()));
        let value = |key: &str| {
            cmd.get_envs()
                .find(|(k, _)| k.eq_ignore_ascii_case(OsStr::new(key)))
                .and_then(|(_, v)| v)
        };
        for key in [
            "GIT_DIR",
            "GIT_WORK_TREE",
            "GIT_SSL_NO_VERIFY",
            "GIT_CONFIG_COUNT",
            "GIT_CONFIG_KEY_0",
            "GIT_CONFIG_VALUE_0",
        ] {
            assert_eq!(value(key), None);
        }
        assert_ne!(value("GIT_ASKPASS"), Some(OsStr::new("private")));
        assert_eq!(value("HOME"), Some(dir.path().as_os_str()));
        assert_eq!(
            value("HTTPS_PROXY"),
            Some(OsStr::new("https://proxy.invalid/"))
        );
        assert_eq!(value("GIT_ALLOW_PROTOCOL"), Some(OsStr::new("!")));
        assert_eq!(value("GIT_TERMINAL_PROMPT"), Some(OsStr::new("0")));
        assert_eq!(value("GIT_CONFIG_NOSYSTEM"), Some(OsStr::new("1")));
    }
}
