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

pub mod h2;
pub mod ipv6;
pub mod proxy;

use arks_config::ConfigSet;
use std::env;
use std::fs::File;
use std::io::BufReader;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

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
        if let Some(p) = env_nonempty("SSL_CERT_FILE").map(PathBuf::from)
            && !ca_files.contains(&p)
        {
            ca_files.push(p);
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

    /// Build a `ureq` 3.5 `ConfigBuilder` configured with this policy's trust anchors,
    /// proxy (explicitly cleared when `no_proxy` excludes `host`), and
    /// `http_status_as_error(false)`.
    pub fn agent_config_builder(
        &self,
        host: &str,
    ) -> Result<ureq::config::ConfigBuilder<ureq::typestate::AgentScope>, String> {
        let base = ureq::Agent::config_builder().http_status_as_error(false);
        self.apply(base, host)
    }

    /// Apply trust anchors and proxy for `host` onto a `ureq` 3.5 `ConfigBuilder`.
    pub fn apply(
        &self,
        mut builder: ureq::config::ConfigBuilder<ureq::typestate::AgentScope>,
        host: &str,
    ) -> Result<ureq::config::ConfigBuilder<ureq::typestate::AgentScope>, String> {
        if !self.ca_files.is_empty() {
            let operator_certs = self.load_ureq_ca_certs()?;
            let webpki_certs = webpki_root_certificates();
            let mut combined = Vec::with_capacity(webpki_certs.len() + operator_certs.len());
            combined.extend_from_slice(webpki_certs);
            combined.extend(operator_certs);
            let tls = ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::new_with_certs(&combined))
                .build();
            builder = builder.tls_config(tls);
        }
        if let Some(p) = self.proxy_for(host) {
            let proxy = ureq::Proxy::new(&p).map_err(|e| format!("http.proxy {p}: {e}"))?;
            builder = builder.proxy(Some(proxy));
        } else {
            builder = builder.proxy(None);
        }
        Ok(builder)
    }

    /// Construct a ready-to-use `ureq::Agent` for `host` with optional global `timeout`.
    pub fn build_agent(
        &self,
        host: &str,
        timeout: Option<Duration>,
    ) -> Result<ureq::Agent, String> {
        let mut builder = self
            .agent_config_builder(host)?
            .timeout_connect(Some(Duration::from_secs(15)));
        if let Some(t) = timeout {
            builder = builder.timeout_global(Some(t));
        }
        Ok(builder.build().new_agent())
    }

    /// Build a `rustls::ClientConfig` trusting built-in web roots plus configured
    /// operator CA bundles, advertising the requested ALPN protocol list (e.g. `h2`).
    pub fn rustls_client_config_with_alpn(
        &self,
        alpn: Vec<Vec<u8>>,
    ) -> Result<Arc<rustls::ClientConfig>, String> {
        let mut roots = rustls::RootCertStore::empty();
        roots.extend(webpki_roots::TLS_SERVER_ROOTS.iter().cloned());
        if !self.ca_files.is_empty() {
            let mut added = 0usize;
            for f in &self.ca_files {
                added += add_pem_file(&mut roots, f)?;
            }
            if added == 0 {
                return Err("CA bundle contains no certificates".into());
            }
        }
        // arks uses rustls's ring provider intentionally for zero-CMake/NASM 8-target portability.
        #[allow(deprecated)]
        let provider = Arc::new(rustls::crypto::ring::default_provider());
        let mut cfg = rustls::ClientConfig::builder_with_provider(provider)
            .with_safe_default_protocol_versions()
            .map_err(|e| format!("tls: {e}"))?
            .with_root_certificates(roots)
            .with_no_client_auth();
        cfg.alpn_protocols = alpn;
        Ok(Arc::new(cfg))
    }

    fn load_ureq_ca_certs(&self) -> Result<Vec<ureq::tls::Certificate<'static>>, String> {
        use rustls::pki_types::CertificateDer;
        use rustls::pki_types::pem::PemObject;
        let mut probe = rustls::RootCertStore::empty();
        let mut certs = Vec::new();
        for path in &self.ca_files {
            let f = File::open(path).map_err(|e| format!("CA file {}: {e}", path.display()))?;
            let mut rd = BufReader::new(f);
            for cert in CertificateDer::pem_reader_iter(&mut rd) {
                let cert = cert.map_err(|e| format!("CA file {}: {e}", path.display()))?;
                // Bundles may carry certs rustls rejects (e.g. legacy encodings); skip those.
                let der = cert.as_ref().to_vec();
                if probe.add(cert).is_ok() {
                    certs.push(ureq::tls::Certificate::from_der(&der).to_owned());
                }
            }
        }
        if certs.is_empty() {
            return Err("CA bundle contains no certificates".into());
        }
        Ok(certs)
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

fn der_tlv(tag: u8, content: &[u8]) -> Vec<u8> {
    let len = content.len();
    let mut out = Vec::with_capacity(1 + 5 + len);
    out.push(tag);
    if len < 0x80 {
        out.push(len as u8);
    } else if len <= 0xff {
        out.push(0x81);
        out.push(len as u8);
    } else if len <= 0xffff {
        out.push(0x82);
        out.push((len >> 8) as u8);
        out.push((len & 0xff) as u8);
    } else if len <= 0xff_ffff {
        out.push(0x83);
        out.push((len >> 16) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push((len & 0xff) as u8);
    } else {
        out.push(0x84);
        out.push((len >> 24) as u8);
        out.push(((len >> 16) & 0xff) as u8);
        out.push(((len >> 8) & 0xff) as u8);
        out.push((len & 0xff) as u8);
    }
    out.extend_from_slice(content);
    out
}

/// Wrap an RFC 5280 `TrustAnchor` (subject, SPKI, optional nameConstraints) into a
/// minimal DER-encoded X.509 v3 certificate so `ureq::tls::RootCerts::Specific`
/// preserves every built-in WebPKI anchor losslessly alongside operator PEM CAs.
fn trust_anchor_to_x509_der(anchor: &rustls::pki_types::TrustAnchor<'_>) -> Vec<u8> {
    // SEQUENCE { OID 1.2.840.113549.1.1.11 (sha256WithRSAEncryption), NULL }
    const SIG_ALG_SEQ: &[u8] = &[
        0x30, 0x0d, 0x06, 0x09, 0x2a, 0x86, 0x48, 0x86, 0xf7, 0x0d, 0x01, 0x01, 0x0b, 0x05, 0x00,
    ];
    // SEQUENCE { UTCTime "700101000000Z", UTCTime "491231235959Z" }
    const VALIDITY_SEQ: &[u8] = &[
        0x30, 0x1e, 0x17, 0x0d, b'7', b'0', b'0', b'1', b'0', b'1', b'0', b'0', b'0', b'0', b'0',
        b'0', b'Z', 0x17, 0x0d, b'4', b'9', b'1', b'2', b'3', b'1', b'2', b'3', b'5', b'9', b'5',
        b'9', b'Z',
    ];
    // BasicConstraints (2.5.29.19), critical=TRUE, SEQUENCE { cA=TRUE }
    const BASIC_CONSTRAINTS_EXT: &[u8] = &[
        0x30, 0x0f, 0x06, 0x03, 0x55, 0x1d, 0x13, 0x01, 0x01, 0xff, 0x04, 0x05, 0x30, 0x03, 0x01,
        0x01, 0xff,
    ];

    let subject_seq = der_tlv(0x30, anchor.subject.as_ref());
    let spki_seq = der_tlv(0x30, anchor.subject_public_key_info.as_ref());

    let mut exts = Vec::from(BASIC_CONSTRAINTS_EXT);
    if let Some(nc) = &anchor.name_constraints {
        let nc_seq = der_tlv(0x30, nc.as_ref());
        let nc_octet = der_tlv(0x04, &nc_seq);
        let mut ext_body = Vec::with_capacity(8 + nc_octet.len());
        // OID 2.5.29.30 (id-ce-nameConstraints), critical=TRUE
        ext_body.extend_from_slice(&[0x06, 0x03, 0x55, 0x1d, 0x1e, 0x01, 0x01, 0xff]);
        ext_body.extend_from_slice(&nc_octet);
        exts.extend_from_slice(&der_tlv(0x30, &ext_body));
    }
    let exts_seq = der_tlv(0x30, &exts);
    let exts_tagged = der_tlv(0xa3, &exts_seq);

    let mut tbs_body = Vec::with_capacity(
        5 + 3
            + SIG_ALG_SEQ.len()
            + subject_seq.len() * 2
            + VALIDITY_SEQ.len()
            + spki_seq.len()
            + exts_tagged.len(),
    );
    // [0] EXPLICIT INTEGER 2 (X.509 v3)
    tbs_body.extend_from_slice(&[0xa0, 0x03, 0x02, 0x01, 0x02]);
    // serialNumber INTEGER 1
    tbs_body.extend_from_slice(&[0x02, 0x01, 0x01]);
    tbs_body.extend_from_slice(SIG_ALG_SEQ);
    tbs_body.extend_from_slice(&subject_seq);
    tbs_body.extend_from_slice(VALIDITY_SEQ);
    tbs_body.extend_from_slice(&subject_seq);
    tbs_body.extend_from_slice(&spki_seq);
    tbs_body.extend_from_slice(&exts_tagged);

    let tbs_seq = der_tlv(0x30, &tbs_body);
    let mut cert_body = Vec::with_capacity(tbs_seq.len() + SIG_ALG_SEQ.len() + 4);
    cert_body.extend_from_slice(&tbs_seq);
    cert_body.extend_from_slice(SIG_ALG_SEQ);
    // signatureValue BIT STRING (0 unused bits, 1 zero byte)
    cert_body.extend_from_slice(&[0x03, 0x02, 0x00, 0x00]);
    der_tlv(0x30, &cert_body)
}

fn webpki_root_certificates() -> &'static [ureq::tls::Certificate<'static>] {
    static WEBPKI_CERTS: OnceLock<Vec<ureq::tls::Certificate<'static>>> = OnceLock::new();
    WEBPKI_CERTS.get_or_init(|| {
        webpki_roots::TLS_SERVER_ROOTS
            .iter()
            .map(|ta| {
                let der = trust_anchor_to_x509_der(ta);
                ureq::tls::Certificate::from_der(&der).to_owned()
            })
            .collect()
    })
}

/// Host part of an `https://` / `http://` URL (no userinfo, no port, no IPv6 brackets).
pub fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map(|(_, r)| r).unwrap_or(url);
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority);
    if ipv6::parse_authority_host_port(hostport).is_ok() {
        if let Some(after_open) = hostport.strip_prefix('[')
            && let Some((host, _)) = after_open.split_once(']')
        {
            return host;
        }
        return hostport.split(':').next().unwrap_or(hostport);
    }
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
    if let Some(ref ps) = pat.scheme
        && tgt.scheme.as_deref() != Some(ps.as_str())
    {
        return false;
    }
    if let Some(ref pu) = pat.user
        && tgt.user.as_deref() != Some(pu.as_str())
    {
        return false;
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

/// Resolve `http.version` / `http.<url>.version` from `cfg`.
pub fn http_version_for_url_from_config(cfg: &ConfigSet, url: &str) -> Option<String> {
    let mut selected: Option<String> = None;
    for entry in cfg.entries() {
        let matches = if entry.key == "http.version" {
            true
        } else if let Some(rest) = entry.key.strip_prefix("http.") {
            rest.strip_suffix(".version")
                .is_some_and(|pat| url_scope_matches(pat, url))
        } else {
            false
        };
        if matches && let Some(val) = entry.value.as_deref() {
            selected = Some(val.trim().to_ascii_lowercase());
        }
    }
    selected
}

/// Resolve `http.version` / `http.<url>.version` from the current environment config.
pub fn http_version_for_url(url: &str) -> Option<String> {
    let cwd = env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    http_version_for_url_from_config(&ConfigSet::load_discovered(&cwd), url)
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
    if for_push && let Some((base, prefix)) = find_best("pushinsteadof") {
        return format!("{base}{}", &url[prefix.len()..]);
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
        assert!(p.agent_config_builder("x").is_err());
        assert!(p.build_agent("x", None).is_err());
        assert!(
            p.rustls_client_config_with_alpn(vec![b"h2".to_vec()])
                .is_err()
        );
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

    fn test_pem_encode_cert(der: &[u8]) -> String {
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut b64 = String::with_capacity(der.len().div_ceil(3) * 4);
        for chunk in der.chunks(3) {
            let b0 = u32::from(chunk[0]);
            let b1 = u32::from(*chunk.get(1).unwrap_or(&0));
            let b2 = u32::from(*chunk.get(2).unwrap_or(&0));
            let n = (b0 << 16) | (b1 << 8) | b2;
            b64.push(TABLE[((n >> 18) & 0x3f) as usize] as char);
            b64.push(TABLE[((n >> 12) & 0x3f) as usize] as char);
            b64.push(if chunk.len() > 1 {
                TABLE[((n >> 6) & 0x3f) as usize] as char
            } else {
                '='
            });
            b64.push(if chunk.len() > 2 {
                TABLE[(n & 0x3f) as usize] as char
            } else {
                '='
            });
        }
        let mut pem = String::from("-----BEGIN CERTIFICATE-----\n");
        for line in b64.as_bytes().chunks(64) {
            pem.push_str(std::str::from_utf8(line).unwrap());
            pem.push('\n');
        }
        pem.push_str("-----END CERTIFICATE-----\n");
        pem
    }

    #[test]
    fn webpki_trust_anchors_roundtrip_losslessly_into_rustls_root_store() {
        let certs = webpki_root_certificates();
        assert_eq!(certs.len(), webpki_roots::TLS_SERVER_ROOTS.len());
        let mut store = rustls::RootCertStore::empty();
        let (added, ignored) = store.add_parsable_certificates(
            certs
                .iter()
                .map(|c| rustls::pki_types::CertificateDer::from(c.der())),
        );
        assert_eq!(ignored, 0, "all WebPKI anchors must parse cleanly");
        assert_eq!(added, webpki_roots::TLS_SERVER_ROOTS.len());
        for (got, expected) in store
            .roots
            .iter()
            .zip(webpki_roots::TLS_SERVER_ROOTS.iter())
        {
            assert_eq!(got.subject.as_ref(), expected.subject.as_ref());
            assert_eq!(
                got.subject_public_key_info.as_ref(),
                expected.subject_public_key_info.as_ref()
            );
            assert_eq!(
                got.name_constraints.as_ref().map(|d| d.as_ref()),
                expected.name_constraints.as_ref().map(|d| d.as_ref())
            );
        }
    }

    #[test]
    fn apply_preserves_webpki_roots_alongside_custom_operator_ca() {
        // Synthesize a distinct custom operator CA subject (CN=arks-custom-test-ca)
        // reusing a valid SPKI from the first WebPKI anchor.
        let cn = b"arks-custom-test-ca";
        let attr_val = der_tlv(0x0c, cn); // UTF8String
        let mut atv = vec![0x06, 0x03, 0x55, 0x04, 0x03]; // OID 2.5.4.3 (CN)
        atv.extend_from_slice(&attr_val);
        let rdn = der_tlv(0x31, &der_tlv(0x30, &atv));
        let custom_anchor = rustls::pki_types::TrustAnchor {
            subject: rustls::pki_types::Der::from_slice(&rdn),
            subject_public_key_info: webpki_roots::TLS_SERVER_ROOTS[0]
                .subject_public_key_info
                .clone(),
            name_constraints: None,
        };
        let custom_der = trust_anchor_to_x509_der(&custom_anchor);
        let custom_pem = test_pem_encode_cert(&custom_der);

        let pem_path =
            std::env::temp_dir().join(format!("arks-net-custom-ca-{}.pem", std::process::id()));
        std::fs::write(&pem_path, custom_pem).unwrap();

        let policy = HttpsPolicy {
            ca_files: vec![pem_path.clone()],
            ..Default::default()
        };
        let cfg = policy
            .agent_config_builder("github.com")
            .expect("apply with custom CA must succeed")
            .build();
        let _ = std::fs::remove_file(&pem_path);

        let ureq::tls::RootCerts::Specific(certs) = cfg.tls_config().root_certs() else {
            panic!("expected RootCerts::Specific when custom CA file is configured");
        };
        assert_eq!(certs.len(), webpki_roots::TLS_SERVER_ROOTS.len() + 1);

        let mut store = rustls::RootCertStore::empty();
        let (added, ignored) = store.add_parsable_certificates(
            certs
                .iter()
                .map(|c| rustls::pki_types::CertificateDer::from(c.der())),
        );
        assert_eq!(ignored, 0);
        assert_eq!(added, webpki_roots::TLS_SERVER_ROOTS.len() + 1);
        assert!(
            store
                .roots
                .iter()
                .any(|r| r.subject.as_ref() == rdn.as_slice()),
            "custom operator CA must be trusted"
        );
        assert!(
            store.roots.iter().any(|r| {
                r.subject.as_ref() == webpki_roots::TLS_SERVER_ROOTS[0].subject.as_ref()
            }),
            "built-in WebPKI roots must remain trusted alongside custom CA"
        );
    }
}
