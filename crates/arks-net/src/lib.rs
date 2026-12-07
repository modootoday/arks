//! HTTPS client policy shared by `arks-remote` and `arks-hub`.
//!
//! Trust anchors: built-in web roots **plus** PEM bundles named by
//! `GIT_SSL_CAINFO` (env, wins) or `http.sslCAInfo`, and `SSL_CERT_FILE`.
//! Proxy: `http.proxy` config, else `https_proxy` / `HTTPS_PROXY` /
//! `all_proxy` / `ALL_PROXY` env; `no_proxy` / `NO_PROXY` exclusions.
//! HTTPS travels through HTTP `CONNECT`.
//!
//! Primary: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpproxy>,
//! <https://git-scm.com/docs/git-config#Documentation/git-config.txt-httpsslCAInfo>,
//! <https://git-scm.com/docs/git#_environment_variables> (`GIT_SSL_CAINFO`).
//! Cite: `.spec/sot/cloud-agent-dropin.sot.md` §T.

#![forbid(unsafe_code)]

use arks_config::ConfigSet;
use std::env;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// Resolved HTTPS policy for one process.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpsPolicy {
    pub ca_files: Vec<PathBuf>,
    pub proxy: Option<String>,
    pub no_proxy: Vec<String>,
}

impl HttpsPolicy {
    /// Resolve from merged config + environment.
    pub fn resolve(cfg: &ConfigSet) -> Self {
        let mut ca_files = Vec::new();
        if let Some(p) = env_nonempty("GIT_SSL_CAINFO")
            .map(PathBuf::from)
            .or_else(|| cfg.get_path("http.sslcainfo"))
        {
            ca_files.push(p);
        }
        if let Some(p) = env_nonempty("SSL_CERT_FILE").map(PathBuf::from) {
            if !ca_files.contains(&p) {
                ca_files.push(p);
            }
        }
        let proxy = cfg
            .get("http.proxy")
            .filter(|v| !v.trim().is_empty())
            .or_else(|| {
                ["https_proxy", "HTTPS_PROXY", "all_proxy", "ALL_PROXY"]
                    .iter()
                    .find_map(|k| env_nonempty(k))
            });
        let no_proxy = ["no_proxy", "NO_PROXY"]
            .iter()
            .find_map(|k| env_nonempty(k))
            .map(|v| {
                v.split(',')
                    .map(|s| s.trim().to_ascii_lowercase())
                    .filter(|s| !s.is_empty())
                    .collect()
            })
            .unwrap_or_default();
        Self {
            ca_files,
            proxy,
            no_proxy,
        }
    }

    /// Resolve from config discovered at the current directory.
    pub fn from_environment() -> Self {
        let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self::resolve(&ConfigSet::load_discovered(&cwd))
    }

    pub fn add_ca_file(&mut self, p: PathBuf) {
        if !self.ca_files.contains(&p) {
            self.ca_files.push(p);
        }
    }

    /// Proxy URL to use for `host`, honoring `no_proxy`.
    pub fn proxy_for(&self, host: &str) -> Option<String> {
        let proxy = self.proxy.as_ref()?;
        let host = host
            .trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase();
        let excluded = self.no_proxy.iter().any(|pat| {
            if pat == "*" {
                return true;
            }
            let pat = pat.trim_start_matches("*.").trim_start_matches('.');
            let pat = pat.split('/').next().unwrap_or(pat);
            host == pat || host.ends_with(&format!(".{pat}"))
        });
        if excluded {
            return None;
        }
        Some(if proxy.contains("://") {
            proxy.clone()
        } else {
            format!("http://{proxy}")
        })
    }

    /// Apply trust anchors and proxy for `host` onto `builder`.
    pub fn apply(
        &self,
        mut builder: ureq::AgentBuilder,
        host: &str,
    ) -> Result<ureq::AgentBuilder, String> {
        if !self.ca_files.is_empty() {
            builder = builder.tls_config(self.tls_config()?);
        }
        if let Some(p) = self.proxy_for(host) {
            let proxy = ureq::Proxy::new(&p).map_err(|e| format!("http.proxy {p}: {e}"))?;
            builder = builder.proxy(proxy);
        }
        Ok(builder)
    }

    fn tls_config(&self) -> Result<Arc<rustls::ClientConfig>, String> {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        let mut added = 0usize;
        for f in &self.ca_files {
            added += add_pem_file(&mut roots, f)?;
        }
        if added == 0 {
            return Err("CA bundle contains no certificates".into());
        }
        // arks uses rustls's ring provider intentionally for zero-CMake/NASM 8-target portability.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("tls: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        Ok(Arc::new(cfg))
    }
}

fn env_nonempty(k: &str) -> Option<String> {
    env::var(k).ok().filter(|v| !v.trim().is_empty())
}

fn add_pem_file(roots: &mut rustls::RootCertStore, path: &Path) -> Result<usize, String> {
    use rustls::pki_types::CertificateDer;
    use rustls::pki_types::pem::PemObject;
    let f = File::open(path).map_err(|e| format!("CA file {}: {e}", path.display()))?;
    let mut rd = BufReader::new(f);
    let mut n = 0;
    for cert in CertificateDer::pem_reader_iter(&mut rd) {
        let cert = cert.map_err(|e| format!("CA file {}: {e}", path.display()))?;
        // Bundles may carry certs rustls rejects (e.g. legacy encodings); skip those.
        if roots.add(cert).is_ok() {
            n += 1;
        }
    }
    Ok(n)
}

/// Host part of an `https://` / `http://` URL (no userinfo, no port).
pub fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if hostport.starts_with('[') {
        return hostport
            .split_once(']')
            .map(|(h, _)| &h[1..])
            .unwrap_or(hostport);
    }
    hostport.split(':').next().unwrap_or(hostport)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ParsedUrlScope {
    scheme: Option<String>,
    user: Option<String>,
    host: String,
    port: Option<u16>,
    path: String,
}

fn parse_url_scope(raw: &str) -> Option<ParsedUrlScope> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    let (scheme, rest) = if let Some((s, r)) = trimmed.split_once("://") {
        (Some(s.to_ascii_lowercase()), r)
    } else {
        (None, trimmed)
    };
    let rest = rest.split(['?', '#']).next().unwrap_or(rest);
    let (authority, path) = match rest.find('/') {
        Some(idx) => (&rest[..idx], &rest[idx..]),
        None => (rest, ""),
    };
    let (user, hostport) = match authority.rsplit_once('@') {
        Some((u, hp)) if !hp.is_empty() => (Some(u.split(':').next().unwrap_or(u).to_string()), hp),
        _ => (None, authority),
    };
    let (host, port) = if let Some(inner) = hostport.strip_prefix('[') {
        let (h, after) = inner.split_once(']')?;
        let port = after.strip_prefix(':').and_then(|p| p.parse::<u16>().ok());
        (h.to_ascii_lowercase(), port)
    } else if let Some((h, p)) = hostport.rsplit_once(':') {
        if let Ok(port_num) = p.parse::<u16>() {
            (h.to_ascii_lowercase(), Some(port_num))
        } else {
            (hostport.to_ascii_lowercase(), None)
        }
    } else {
        (hostport.to_ascii_lowercase(), None)
    };
    if host.is_empty() {
        return None;
    }
    Some(ParsedUrlScope {
        scheme,
        user,
        host,
        port,
        path: path.to_string(),
    })
}

fn effective_port(scheme: Option<&str>, port: Option<u16>) -> Option<u16> {
    port.or(match scheme {
        Some("http") => Some(80),
        Some("https") => Some(443),
        Some("ssh") => Some(22),
        Some("git") => Some(9418),
        _ => None,
    })
}

/// Match a Git config URL subsection (`[http "<pattern>"]` or `[credential "<pattern>"]`)
/// against `target_url` per `git-config(1)` and `gitcredentials(7)`.
pub fn url_scope_matches(pattern: &str, target_url: &str) -> bool {
    let Some(pat) = parse_url_scope(pattern) else {
        return false;
    };
    let Some(tgt) = parse_url_scope(target_url) else {
        return false;
    };
    if let Some(ref ps) = pat.scheme {
        if tgt.scheme.as_deref() != Some(ps.as_str()) {
            return false;
        }
    }
    if let Some(ref pu) = pat.user {
        if tgt.user.as_deref() != Some(pu.as_str()) {
            return false;
        }
    }
    let host_ok = if let Some(suffix) = pat.host.strip_prefix("*.") {
        tgt.host.len() > suffix.len()
            && tgt.host.ends_with(suffix)
            && tgt.host.as_bytes()[tgt.host.len() - suffix.len() - 1] == b'.'
    } else {
        tgt.host == pat.host
    };
    if !host_ok {
        return false;
    }
    if pat.port.is_some() {
        let p_eff = effective_port(pat.scheme.as_deref(), pat.port);
        let t_eff = effective_port(tgt.scheme.as_deref(), tgt.port);
        if p_eff != t_eff {
            return false;
        }
    }
    let pat_path = pat.path.trim_end_matches('/');
    if pat_path.is_empty() {
        return true;
    }
    let tgt_path = tgt.path.trim_end_matches('/');
    tgt_path == pat_path
        || (tgt_path.len() > pat_path.len()
            && tgt_path.starts_with(pat_path)
            && tgt_path.as_bytes()[pat_path.len()] == b'/')
}

/// Resolve `http.extraHeader` and matching `http.<url>.extraHeader` entries from `cfg`
/// in precedence order per `git-config(1)` (`""` resets previously accumulated headers).
pub fn extra_headers_for_url_from_config(cfg: &ConfigSet, url: &str) -> Vec<(String, String)> {
    let mut headers: Vec<(String, String)> = Vec::new();
    for entry in cfg.entries() {
        let matches = if entry.key == "http.extraheader" {
            true
        } else if let Some(rest) = entry.key.strip_prefix("http.") {
            rest.strip_suffix(".extraheader")
                .is_some_and(|pat| url_scope_matches(pat, url))
        } else {
            false
        };
        if !matches {
            continue;
        }
        let val = entry.value.as_deref().unwrap_or("").trim();
        if val.is_empty() {
            headers.clear();
            continue;
        }
        if val.contains('\r') || val.contains('\n') {
            continue;
        }
        if let Some((name, value)) = val.split_once(':') {
            let name = name.trim();
            if !name.is_empty() {
                headers.push((name.to_string(), value.trim().to_string()));
            }
        }
    }
    headers
}

/// Resolve `http.extraHeader` / `http.<url>.extraHeader` from the current environment config.
pub fn extra_headers_for_url(url: &str) -> Vec<(String, String)> {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    extra_headers_for_url_from_config(&ConfigSet::load_discovered(&cwd), url)
}

/// Rewrite `url` using longest-prefix `url.<base>.insteadOf` (and `url.<base>.pushInsteadOf`
/// when `for_push` is true) per `git-config(1)`.
pub fn rewrite_url_instead_of_from_config(cfg: &ConfigSet, url: &str, for_push: bool) -> String {
    let find_best = |key_name: &str| -> Option<(String, String)> {
        let mut best: Option<(String, String)> = None;
        for (base, prefix) in cfg.subsections("url", key_name) {
            if prefix.is_empty() || !url.starts_with(&prefix) {
                continue;
            }
            let replace = match &best {
                None => true,
                Some((_, prev_prefix)) => prefix.len() >= prev_prefix.len(),
            };
            if replace {
                best = Some((base, prefix));
            }
        }
        best
    };
    if for_push {
        if let Some((base, prefix)) = find_best("pushinsteadof") {
            return format!("{base}{}", &url[prefix.len()..]);
        }
    }
    if let Some((base, prefix)) = find_best("insteadof") {
        return format!("{base}{}", &url[prefix.len()..]);
    }
    url.to_string()
}

/// Rewrite `url` via `url.<base>.insteadOf` / `pushInsteadOf` discovered from current config.
pub fn rewrite_url_instead_of(url: &str, for_push: bool) -> String {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    rewrite_url_instead_of_from_config(&ConfigSet::load_discovered(&cwd), url, for_push)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_config::ConfigScope;

    #[test]
    fn no_proxy_suffix_and_star() {
        let p = HttpsPolicy {
            ca_files: vec![],
            proxy: Some("127.0.0.1:8080".into()),
            no_proxy: vec![".svc.local".into(), "localhost".into(), "*.corp".into()],
        };
        assert_eq!(
            p.proxy_for("github.com").as_deref(),
            Some("http://127.0.0.1:8080")
        );
        assert!(p.proxy_for("a.svc.local").is_none());
        assert!(p.proxy_for("LOCALHOST").is_none());
        assert!(p.proxy_for("x.corp").is_none());
        let star = HttpsPolicy {
            no_proxy: vec!["*".into()],
            ..p
        };
        assert!(star.proxy_for("github.com").is_none());
    }

    #[test]
    fn host_extraction() {
        assert_eq!(url_host("https://u:p@github.com:443/a/b"), "github.com");
        assert_eq!(url_host("https://[::1]:8443/x"), "::1");
        assert_eq!(url_host("http://h"), "h");
    }

    #[test]
    fn empty_bundle_is_error() {
        let dir = std::env::temp_dir().join(format!("arks-net-empty-{}", std::process::id()));
        std::fs::write(&dir, "not a pem\n").unwrap();
        let p = HttpsPolicy {
            ca_files: vec![dir.clone()],
            ..Default::default()
        };
        assert!(p.apply(ureq::AgentBuilder::new(), "x").is_err());
        let _ = std::fs::remove_file(dir);
    }

    #[test]
    fn url_scope_matches_scheme_host_port_and_path() {
        assert!(url_scope_matches(
            "https://github.com",
            "https://github.com/modootoday/arks.git"
        ));
        assert!(!url_scope_matches(
            "https://github.com",
            "http://127.0.0.1:8080/repo.git"
        ));
        assert!(!url_scope_matches(
            "https://github.com/org",
            "https://github.com/org2/repo.git"
        ));
        assert!(url_scope_matches(
            "https://github.com/org/",
            "https://github.com/org/repo.git"
        ));
        assert!(url_scope_matches(
            "*.example.com",
            "https://git.example.com/a.git"
        ));
        assert!(!url_scope_matches(
            "*.example.com",
            "https://example.com/a.git"
        ));
    }

    #[test]
    fn extra_headers_honors_scope_and_empty_reset() {
        let mut cfg = ConfigSet::new();
        cfg.push(
            "http.extraHeader".into(),
            Some("X-Old: 1".into()),
            ConfigScope::Global,
        );
        cfg.push(
            "http.extraHeader".into(),
            Some(String::new()),
            ConfigScope::Local,
        );
        cfg.push(
            "http.https://github.com/.extraHeader".into(),
            Some("Authorization: Basic abc".into()),
            ConfigScope::Command,
        );
        cfg.push(
            "http.extraHeader".into(),
            Some("X-Global: yes".into()),
            ConfigScope::Command,
        );
        let gh = extra_headers_for_url_from_config(&cfg, "https://github.com/modootoday/arks.git");
        assert_eq!(
            gh,
            vec![
                ("Authorization".into(), "Basic abc".into()),
                ("X-Global".into(), "yes".into()),
            ]
        );
        let local = extra_headers_for_url_from_config(&cfg, "http://127.0.0.1:9000/r.git");
        assert_eq!(local, vec![("X-Global".into(), "yes".into())]);
    }

    #[test]
    fn instead_of_longest_prefix_and_push_override() {
        let mut cfg = ConfigSet::new();
        cfg.push(
            "url.https://github.com/.insteadOf".into(),
            Some("gh:".into()),
            ConfigScope::Global,
        );
        cfg.push(
            "url.https://mirror.local/org/.insteadOf".into(),
            Some("gh:org/".into()),
            ConfigScope::Local,
        );
        cfg.push(
            "url.ssh://git@github.com/.pushInsteadOf".into(),
            Some("gh:".into()),
            ConfigScope::Local,
        );
        assert_eq!(
            rewrite_url_instead_of_from_config(&cfg, "gh:other/repo.git", false),
            "https://github.com/other/repo.git"
        );
        assert_eq!(
            rewrite_url_instead_of_from_config(&cfg, "gh:org/repo.git", false),
            "https://mirror.local/org/repo.git"
        );
        assert_eq!(
            rewrite_url_instead_of_from_config(&cfg, "gh:org/repo.git", true),
            "ssh://git@github.com/org/repo.git"
        );
    }
}
