//! `[remote "<name>"]` sections in a Git config file.
//!
//! Claimed subset: `url` and `fetch` keys written by `remote add`.
//! Primary: <https://git-scm.com/docs/git-config>

use crate::error::RemoteError;
use crate::url::{GitDaemonUrl, HttpRemoteUrl, LocalRemoteUrl, SshRemoteUrl};
use std::fs;
use std::path::Path;

/// One `[remote "<name>"]` section the client will use.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteConfig {
    pub name: String,
    pub url: String,
    pub fetch: Vec<String>,
}

/// Fetch refspec `remote add` writes for `name`.
pub fn default_fetch_spec(name: &str) -> String {
    format!("+refs/heads/*:refs/remotes/{name}/*")
}

/// Read remote sections from a config file path (`.git/config`).
///
/// A missing file is an empty remote list.
pub fn list_remotes(config_file: &Path) -> Result<Vec<RemoteConfig>, RemoteError> {
    let text = match fs::read_to_string(config_file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(RemoteError::Config(e.to_string())),
    };
    Ok(parse_remotes(&text))
}

/// Append a remote section. Accepts http(s), SSH, `git://`, and local/file:// URLs.
pub fn add_remote(config_file: &Path, name: &str, url: &str) -> Result<(), RemoteError> {
    validate_name(name)?;
    let url = url.trim();
    if HttpRemoteUrl::parse(url).is_err()
        && SshRemoteUrl::parse(url).is_err()
        && GitDaemonUrl::parse(url).is_err()
        && LocalRemoteUrl::parse(url).is_err()
    {
        return Err(RemoteError::UnsupportedUrl(url.to_string()));
    }
    let existing = list_remotes(config_file)?;
    if existing.iter().any(|r| r.name == name) {
        return Err(RemoteError::Config(format!(
            "remote '{name}' already exists"
        )));
    }
    // Preserve non-remote lines by appending a new section.
    let mut text = match fs::read_to_string(config_file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(RemoteError::Config(e.to_string())),
    };
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    let encoded_url = encode_config_value(url);
    text.push_str(&format!(
        "[remote \"{name}\"]\n\turl = {encoded_url}\n\tfetch = {}\n",
        default_fetch_spec(name)
    ));
    fs::write(config_file, text).map_err(|e| RemoteError::Config(e.to_string()))?;
    Ok(())
}

/// Set `core.repositoryformatversion=1`, `extensions.partialClone=<remote>`,
/// `remote.<remote>.promisor=true`, and (when provided) `remote.<remote>.partialclonefilter=<spec>`.
///
/// Cite: [partial-clone](https://git-scm.com/docs/partial-clone),
/// [git-config](https://git-scm.com/docs/git-config) `extensions.partialClone`,
/// `remote.<name>.promisor`, `remote.<name>.partialclonefilter`.
pub fn enable_partial_clone(
    git_dir: &Path,
    remote_name: &str,
    filter: Option<&str>,
) -> Result<(), RemoteError> {
    let config_file = git_dir.join("config");
    let mut text = match fs::read_to_string(&config_file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(RemoteError::Config(e.to_string())),
    };
    text = upsert_config_key(&text, "core", "repositoryformatversion", "1");
    text = upsert_config_key(&text, "extensions", "partialClone", remote_name);
    let remote_section = format!("remote \"{remote_name}\"");
    text = upsert_config_key(&text, &remote_section, "promisor", "true");
    if let Some(spec) = filter {
        text = upsert_config_key(&text, &remote_section, "partialclonefilter", spec);
    }
    if !text.ends_with('\n') {
        text.push('\n');
    }
    fs::write(&config_file, text).map_err(|e| RemoteError::Config(e.to_string()))?;
    Ok(())
}

fn section_header_matches(header_inner: &str, target: &str) -> bool {
    let h = header_inner.trim();
    let t = target.trim();
    match (h.find(char::is_whitespace), t.find(char::is_whitespace)) {
        (Some(hi), Some(ti)) => {
            h[..hi].eq_ignore_ascii_case(&t[..ti]) && h[hi..].trim() == t[ti..].trim()
        }
        (None, None) => h.eq_ignore_ascii_case(t),
        _ => false,
    }
}

fn upsert_config_key(text: &str, section: &str, key: &str, value: &str) -> String {
    let mut out = String::with_capacity(text.len() + 64);
    let mut in_section = false;
    let mut section_seen = false;
    let mut key_written = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') && trimmed.ends_with(']') {
            if in_section && !key_written {
                out.push_str(&format!("\t{key} = {value}\n"));
                key_written = true;
            }
            let inner = &trimmed[1..trimmed.len() - 1];
            in_section = section_header_matches(inner, section);
            if in_section {
                section_seen = true;
            }
            out.push_str(line);
            continue;
        }
        if in_section {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case(key) {
                    out.push_str(&format!("\t{key} = {value}\n"));
                    key_written = true;
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    if in_section && !key_written {
        out.push_str(&format!("\t{key} = {value}\n"));
        key_written = true;
    }
    if !section_seen {
        if !out.is_empty() && !out.ends_with('\n') {
            out.push('\n');
        }
        out.push_str(&format!("[{section}]\n\t{key} = {value}\n"));
        let _ = key_written;
    } else if !key_written {
        out.push_str(&format!("[{section}]\n\t{key} = {value}\n"));
    }
    out
}

/// Look up one remote by name (None if missing).
pub fn get_remote(config_file: &Path, name: &str) -> Result<Option<RemoteConfig>, RemoteError> {
    Ok(list_remotes(config_file)?
        .into_iter()
        .find(|r| r.name == name))
}

/// Replace the primary `url` for an existing remote (git `remote set-url` subset).
pub fn set_remote_url(config_file: &Path, name: &str, url: &str) -> Result<(), RemoteError> {
    validate_name(name)?;
    let url = url.trim();
    if HttpRemoteUrl::parse(url).is_err()
        && SshRemoteUrl::parse(url).is_err()
        && GitDaemonUrl::parse(url).is_err()
        && LocalRemoteUrl::parse(url).is_err()
    {
        return Err(RemoteError::UnsupportedUrl(url.to_string()));
    }
    let text = fs::read_to_string(config_file).map_err(|e| RemoteError::Config(e.to_string()))?;
    let encoded_url = encode_config_value(url);
    let mut out = String::with_capacity(text.len() + encoded_url.len());
    let mut in_remote = false;
    let mut found = false;
    let mut url_written = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if in_remote && !url_written {
                out.push_str(&format!("\turl = {encoded_url}\n"));
                url_written = true;
            }
            in_remote = remote_header_name(trimmed).as_deref() == Some(name);
            if in_remote {
                found = true;
                url_written = false;
            }
            out.push_str(line);
            continue;
        }
        if in_remote {
            if let Some((k, _)) = trimmed.split_once('=') {
                if k.trim().eq_ignore_ascii_case("url") && !url_written {
                    out.push_str(&format!("\turl = {encoded_url}\n"));
                    url_written = true;
                    continue;
                }
            }
        }
        out.push_str(line);
    }
    if in_remote && !url_written {
        out.push_str(&format!("\turl = {encoded_url}\n"));
        url_written = true;
    }
    if !found {
        return Err(RemoteError::Config(format!("No such remote: '{name}'")));
    }
    let _ = url_written;
    fs::write(config_file, out).map_err(|e| RemoteError::Config(e.to_string()))?;
    Ok(())
}

/// Delete the `[remote "<name>"]` section. Other sections stay byte-stable aside from that cut.
pub fn remove_remote(config_file: &Path, name: &str) -> Result<(), RemoteError> {
    validate_name(name)?;
    let text = fs::read_to_string(config_file).map_err(|e| RemoteError::Config(e.to_string()))?;
    let mut out = String::new();
    let mut skipping = false;
    let mut found = false;
    for line in text.split_inclusive('\n') {
        let trimmed = line.trim();
        if trimmed.starts_with('[') {
            if remote_header_name(trimmed).as_deref() == Some(name) {
                skipping = true;
                found = true;
                continue;
            }
            skipping = false;
        }
        if !skipping {
            out.push_str(line);
        }
    }
    if !found {
        return Err(RemoteError::Config(format!("no such remote '{name}'")));
    }
    fs::write(config_file, out).map_err(|e| RemoteError::Config(e.to_string()))
}

pub(crate) fn fetch_specs_for(config_file: &Path, remote_name: &str) -> Vec<String> {
    list_remotes(config_file)
        .ok()
        .and_then(|list| list.into_iter().find(|r| r.name == remote_name))
        .map(|r| {
            if r.fetch.is_empty() {
                vec![default_fetch_spec(remote_name)]
            } else {
                r.fetch
            }
        })
        .unwrap_or_else(|| vec![default_fetch_spec(remote_name)])
}

/// Map `src` through one fetch refspec (gitrevisions / git-fetch
/// `<refspec>`): a glob such as `+refs/heads/*:refs/remotes/origin/*`, or an
/// exact pair such as `+refs/heads/main:refs/remotes/origin/main`. Negative
/// (`^…`) and destination-less refspecs map nothing.
pub(crate) fn map_refspec(spec: &str, src: &str) -> Option<String> {
    let spec = spec.strip_prefix('+').unwrap_or(spec);
    if spec.starts_with('^') {
        return None;
    }
    let (from, to) = spec.split_once(':')?;
    if to.is_empty() {
        return None;
    }
    match (from.strip_suffix('*'), to.strip_suffix('*')) {
        (Some(from_prefix), Some(to_prefix)) => {
            let rest = src.strip_prefix(from_prefix)?;
            if rest.contains('*') {
                return None;
            }
            Some(format!("{to_prefix}{rest}"))
        }
        (None, None) if !from.contains('*') && !to.contains('*') => {
            (from == src).then(|| to.to_string())
        }
        _ => None,
    }
}

fn parse_remotes(text: &str) -> Vec<RemoteConfig> {
    let mut out = Vec::new();
    let mut current: Option<RemoteConfig> = None;
    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') || trimmed.starts_with(';') {
            continue;
        }
        if trimmed.starts_with('[') {
            if let Some(cfg) = current.take() {
                if !cfg.url.is_empty() {
                    out.push(cfg);
                }
            }
            current = remote_header_name(trimmed).map(|name| RemoteConfig {
                name,
                url: String::new(),
                fetch: Vec::new(),
            });
            continue;
        }
        let Some(cfg) = current.as_mut() else {
            continue;
        };
        let Some((key, value)) = split_key(trimmed) else {
            continue;
        };
        if key == "url" && cfg.url.is_empty() {
            cfg.url = value;
        } else if key == "fetch" {
            cfg.fetch.push(value);
        }
    }
    if let Some(cfg) = current {
        if !cfg.url.is_empty() {
            out.push(cfg);
        }
    }
    out
}

fn remote_header_name(header: &str) -> Option<String> {
    let header = header.trim().trim_end_matches(']').trim();
    let rest = header.strip_prefix("[remote")?.trim();
    let name = rest.strip_prefix('"')?.strip_suffix('"')?;
    if name.is_empty() {
        None
    } else {
        Some(name.to_string())
    }
}

fn encode_config_value(v: &str) -> String {
    let quote = v.starts_with(|c: char| c.is_ascii_whitespace())
        || v.ends_with(|c: char| c.is_ascii_whitespace())
        || v.contains(';')
        || v.contains('#');
    let mut s = String::with_capacity(v.len() + 2);
    if quote {
        s.push('"');
    }
    for c in v.chars() {
        match c {
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            c => s.push(c),
        }
    }
    if quote {
        s.push('"');
    }
    s
}

fn decode_config_value(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    let mut pending_ws = String::new();
    let mut in_quote = false;
    let mut chars = raw.trim_start().chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                in_quote = !in_quote;
            }
            '\\' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('b') => out.push('\u{0008}'),
                    Some('"') => out.push('"'),
                    Some('\\') => out.push('\\'),
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => {}
                }
            }
            '#' | ';' if !in_quote => break,
            c if c.is_ascii_whitespace() && !in_quote => pending_ws.push(c),
            c => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                out.push(c);
            }
        }
    }
    out
}

fn split_key(line: &str) -> Option<(String, String)> {
    let (key, value) = line.split_once('=')?;
    let key = key.trim().to_ascii_lowercase();
    if key.is_empty() {
        return None;
    }
    Some((key, decode_config_value(value)))
}

fn validate_name(name: &str) -> Result<(), RemoteError> {
    if name.is_empty()
        || !name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '.' || c == '_' || c == '-')
    {
        return Err(RemoteError::Config(format!("invalid remote name '{name}'")));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn add_list_remove_preserves_core() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("config");
        fs::write(
            &cfg,
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        add_remote(&cfg, "origin", "http://example.com/r.git").unwrap();
        let list = list_remotes(&cfg).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].name, "origin");
        assert_eq!(list[0].url, "http://example.com/r.git");
        assert_eq!(
            list[0].fetch,
            vec!["+refs/heads/*:refs/remotes/origin/*".to_string()]
        );
        let text = fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("[core]"));
        assert!(text.contains("repositoryformatversion"));
        remove_remote(&cfg, "origin").unwrap();
        assert!(list_remotes(&cfg).unwrap().is_empty());
        let text = fs::read_to_string(&cfg).unwrap();
        assert!(text.contains("[core]"));
        assert!(!text.contains("example.com"));
    }

    #[test]
    fn map_refspec_glob_exact_and_negative() {
        let glob = "+refs/heads/*:refs/remotes/origin/*";
        assert_eq!(
            map_refspec(glob, "refs/heads/main").as_deref(),
            Some("refs/remotes/origin/main")
        );
        assert_eq!(map_refspec(glob, "refs/tags/v1"), None);
        let exact = "+refs/heads/main:refs/remotes/origin/main";
        assert_eq!(
            map_refspec(exact, "refs/heads/main").as_deref(),
            Some("refs/remotes/origin/main")
        );
        assert_eq!(map_refspec(exact, "refs/heads/side"), None);
        assert_eq!(
            map_refspec("refs/tags/*:refs/tags/*", "refs/tags/v1").as_deref(),
            Some("refs/tags/v1")
        );
        assert_eq!(map_refspec("^refs/heads/side", "refs/heads/side"), None);
        assert_eq!(map_refspec("refs/heads/main:", "refs/heads/main"), None);
        assert_eq!(
            map_refspec("refs/heads/*:refs/remotes/origin/main", "refs/heads/x"),
            None
        );
    }

    #[test]
    fn ssh_url_accepted() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("config");
        fs::write(&cfg, "[core]\n").unwrap();
        add_remote(&cfg, "origin", "git@example.com:a/b.git").unwrap();
        let remotes = list_remotes(&cfg).unwrap();
        assert_eq!(remotes[0].url, "git@example.com:a/b.git");
        add_remote(&cfg, "daemon", "git://example.com/a.git").unwrap();
        let remotes = list_remotes(&cfg).unwrap();
        assert!(remotes.iter().any(|r| r.url == "git://example.com/a.git"));
        let err = add_remote(&cfg, "bad", "ftp://example.com/a.git").unwrap_err();
        assert!(matches!(err, RemoteError::UnsupportedUrl(_)));
    }

    #[test]
    fn refspec_maps_heads() {
        let spec = "+refs/heads/*:refs/remotes/origin/*";
        assert_eq!(
            map_refspec(spec, "refs/heads/main").as_deref(),
            Some("refs/remotes/origin/main")
        );
        assert!(map_refspec(spec, "refs/tags/v1").is_none());
    }

    #[test]
    fn get_and_set_url() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("config");
        fs::write(&cfg, "[core]\n").unwrap();
        add_remote(&cfg, "origin", "http://example.com/a.git").unwrap();
        let r = get_remote(&cfg, "origin").unwrap().unwrap();
        assert_eq!(r.url, "http://example.com/a.git");
        set_remote_url(&cfg, "origin", "git://example.com/b.git").unwrap();
        let r = get_remote(&cfg, "origin").unwrap().unwrap();
        assert_eq!(r.url, "git://example.com/b.git");
        assert!(get_remote(&cfg, "missing").unwrap().is_none());
        let err = set_remote_url(&cfg, "missing", "http://example.com/x.git").unwrap_err();
        assert!(matches!(err, RemoteError::Config(_)));
    }

    #[test]
    fn enable_partial_clone_writes_promisor_and_filter_under_remote_section() {
        let dir = TempDir::new().unwrap();
        let cfg = dir.path().join("config");
        fs::write(
            &cfg,
            "[core]\n\trepositoryformatversion = 0\n[remote \"Origin\"]\n\turl = http://example.com/other.git\n[remote \"origin\"]\n\turl = http://example.com/main.git\n\tfetch = +refs/heads/*:refs/remotes/origin/*\n",
        )
        .unwrap();
        enable_partial_clone(dir.path(), "origin", Some("blob:none")).unwrap();
        let out = fs::read_to_string(&cfg).unwrap();
        assert!(out.contains("repositoryformatversion = 1"), "{out}");
        assert!(out.contains("partialClone = origin"), "{out}");
        assert!(out.contains("\tpromisor = true\n"), "{out}");
        assert!(out.contains("\tpartialclonefilter = blob:none\n"), "{out}");
        // Case-sensitive subsection: [remote "Origin"] must not be modified.
        let origin_upper = out.split("[remote \"origin\"]").next().unwrap();
        assert!(
            !origin_upper.contains("promisor"),
            "uppercase subsection must stay untouched: {out}"
        );

        // Updating filter overwrites cleanly without duplicating [remote "origin"].
        enable_partial_clone(dir.path(), "origin", Some("tree:0")).unwrap();
        let out2 = fs::read_to_string(&cfg).unwrap();
        assert_eq!(out2.matches("[remote \"origin\"]").count(), 1, "{out2}");
        assert!(out2.contains("\tpartialclonefilter = tree:0\n"), "{out2}");
        assert!(!out2.contains("blob:none"), "{out2}");
    }
}
