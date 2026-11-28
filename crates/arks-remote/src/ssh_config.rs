//! Pure-Rust `~/.ssh/config` resolver (`Host`, `HostName`, `User`, `Port`, `IdentityFile`)
//! for drop-in SSH remote alias compatibility.

use std::path::{Path, PathBuf};

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SshHostConfig {
    pub host_name: Option<String>,
    pub user: Option<String>,
    pub port: Option<u16>,
    pub identity_file: Option<PathBuf>,
}

/// Parse OpenSSH config text and resolve the effective settings for `target_host`
/// (first-match wins per OpenSSH `ssh_config(5)` semantics).
pub fn resolve_ssh_host_config(config_text: &str, target_host: &str, home: &Path) -> SshHostConfig {
    let mut cfg = SshHostConfig::default();
    let mut active = true; // global defaults before first `Host` block

    for raw in config_text.lines() {
        let line = raw.split('#').next().unwrap_or("").trim();
        if line.is_empty() {
            continue;
        }
        let mut parts = line.splitn(2, |c: char| c.is_whitespace() || c == '=');
        let Some(key) = parts.next() else { continue };
        let Some(val) = parts.next() else { continue };
        let val = val.trim().trim_start_matches('=').trim().trim_matches('"');

        if key.eq_ignore_ascii_case("host") {
            active = val
                .split_whitespace()
                .any(|pat| wildcard_match(pat, target_host));
            continue;
        }
        if !active {
            continue;
        }
        if key.eq_ignore_ascii_case("hostname") && cfg.host_name.is_none() {
            cfg.host_name = Some(val.to_string());
        } else if key.eq_ignore_ascii_case("user") && cfg.user.is_none() {
            cfg.user = Some(val.to_string());
        } else if key.eq_ignore_ascii_case("port") && cfg.port.is_none() {
            if let Ok(p) = val.parse::<u16>() {
                cfg.port = Some(p);
            }
        } else if key.eq_ignore_ascii_case("identityfile") && cfg.identity_file.is_none() {
            let expanded = if let Some(rest) = val.strip_prefix("~/") {
                home.join(rest)
            } else {
                PathBuf::from(val)
            };
            cfg.identity_file = Some(expanded);
        }
    }
    cfg
}

fn wildcard_match(pattern: &str, text: &str) -> bool {
    if pattern == "*" {
        return true;
    }
    if let Some(prefix) = pattern.strip_suffix('*') {
        return text.starts_with(prefix);
    }
    if let Some(suffix) = pattern.strip_prefix('*') {
        return text.ends_with(suffix);
    }
    pattern == text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn resolves_host_alias_port_user_and_tilde_identity() {
        let cfg = r#"
# Work alias
Host github-work
    HostName github.com
    User git
    Port 2222
    IdentityFile ~/.ssh/id_ed25519_work

Host *
    User fallback
    Port 22
"#;
        let home = Path::new("mock-home");
        let resolved = resolve_ssh_host_config(cfg, "github-work", home);
        assert_eq!(resolved.host_name.as_deref(), Some("github.com"));
        assert_eq!(resolved.user.as_deref(), Some("git"));
        assert_eq!(resolved.port, Some(2222));
        assert_eq!(
            resolved.identity_file.as_deref(),
            Some(home.join(".ssh/id_ed25519_work").as_path())
        );

        let other = resolve_ssh_host_config(cfg, "other.example.com", home);
        assert_eq!(other.host_name, None);
        assert_eq!(other.user.as_deref(), Some("fallback"));
        assert_eq!(other.port, Some(22));
    }
}
