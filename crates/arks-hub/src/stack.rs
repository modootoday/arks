//! Forge-agnostic Stacked Pull Request orchestration (`arks stack submit|sync|status`)
//! and live PR/review/CI badge queries (`arks sl --live`).
//!
//! Supports three providers natively in pure Rust (zero `gh`/`git` spawns):
//! - **`ArksServe`**: first-class native `StackRecord` API (`/api/v1/kinetic/stacks`, `/badges`).
//! - **`GitHub`**: standard GitHub REST v3 `/repos/{owner}/{repo}/pulls` with cascading
//!   `arks/stack/<short-uid>` branches, synchronized markdown stack navigation tables, and
//!   automatic base retargeting when bottom PRs merge.
//! - **`GitLab`**: standard GitLab REST v4 `/api/v4/projects/{id}/merge_requests` with
//!   cascading `source_branch`/`target_branch`, synchronized stack tables, and auto-retargeting.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.2, §8.2.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fmt::Write as _;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

const STACK_TABLE_START: &str = "<!-- arks-stack-table-start -->";
const STACK_TABLE_END: &str = "<!-- arks-stack-table-end -->";
const MAX_FORGE_PAGES: usize = 20;
const FORGE_PER_PAGE: usize = 100;
const MAX_HTTP_BODY_BYTES: usize = 4 * 1024 * 1024;
const ARKS_USER_AGENT: &str = "arks/2.0";
const GITHUB_API_ACCEPT: &str = "application/vnd.github+json";
const GITHUB_API_VERSION: &str = "2022-11-28";

/// Supported forge backend for Stacked PR orchestration.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum StackForgeProvider {
    ArksServe,
    GitHub,
    GitLab,
}

impl StackForgeProvider {
    pub fn parse(raw: &str) -> Result<Self, String> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "arks" | "arks-serve" | "serve" => Ok(Self::ArksServe),
            "github" | "gh" => Ok(Self::GitHub),
            "gitlab" | "gl" => Ok(Self::GitLab),
            other => Err(format!(
                "unknown stack forge provider `{other}` (expected arks|github|gitlab)"
            )),
        }
    }

    pub fn detect_from_url(url: &str) -> Self {
        let lower = url.to_ascii_lowercase();
        if lower.contains("github.com") || lower.contains("api.github.") {
            Self::GitHub
        } else if lower.contains("gitlab.com") || lower.contains("gitlab.") {
            Self::GitLab
        } else {
            Self::ArksServe
        }
    }

    pub fn as_str(&self) -> &'static str {
        match self {
            Self::ArksServe => "arks",
            Self::GitHub => "github",
            Self::GitLab => "gitlab",
        }
    }
}

/// Input commit specification for one layer of a stack (ordered bottom-to-top).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackCommitSpec {
    pub change_uid: String,
    pub commit_oid: String,
    pub branch: String,
    pub title: String,
    pub body: String,
}

/// Resulting PR/MR descriptor for one stack item.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SubmittedStackItem {
    pub change_uid: String,
    pub commit_oid: String,
    pub branch: String,
    pub base_branch: String,
    pub pr_number: u64,
    pub state: String,
    pub title: String,
    pub url: String,
}

/// Summary returned by `submit_stack`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackSubmitOutcome {
    pub provider: StackForgeProvider,
    pub stack_id: Option<u64>,
    pub trunk: String,
    pub items: Vec<SubmittedStackItem>,
}

/// Summary returned by `sync_stack_with_forge`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StackSyncOutcome {
    pub provider: StackForgeProvider,
    pub merged_change_uids: Vec<String>,
    pub merged_branches: Vec<String>,
    pub retargeted_prs: Vec<(u64, String)>,
    pub open_items: Vec<SubmittedStackItem>,
}

/// Live PR/MR + review + CI badge rendered by `arks sl --live`.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct LivePrBadge {
    pub change_uid: String,
    pub branch: String,
    pub pr_number: u64,
    pub pr_state: String,
    pub base_branch: String,
    pub review_state: String,
    pub ci_status: String,
    pub stack_id: Option<u64>,
}

struct RemoteUrlParts {
    scheme: &'static str,
    host: String,
    port: Option<u16>,
    path: String,
}

impl RemoteUrlParts {
    fn http_origin(&self) -> String {
        match self.scheme {
            "http" => match self.port {
                Some(p) => format!("http://{}:{p}", self.host),
                None => format!("http://{}", self.host),
            },
            "https" => match self.port {
                Some(p) => format!("https://{}:{p}", self.host),
                None => format!("https://{}", self.host),
            },
            // SSH / git:// remotes never carry SSH port numbers into HTTPS API bases.
            _ => format!("https://{}", self.host),
        }
    }
}

fn clean_repo_path(raw: &str) -> String {
    let without_query = raw
        .split(['?', '#'])
        .next()
        .unwrap_or(raw)
        .trim()
        .trim_matches('/');
    without_query
        .strip_suffix(".git")
        .unwrap_or(without_query)
        .trim_matches('/')
        .to_string()
}

fn split_host_port(authority: &str) -> Option<(String, Option<u16>)> {
    let hostport = authority
        .rsplit_once('@')
        .map(|(_, h)| h)
        .unwrap_or(authority)
        .trim();
    if hostport.is_empty() {
        return None;
    }
    if hostport.starts_with('[') {
        let end = hostport.find(']')?;
        let host = hostport[..=end].to_string();
        let rest = &hostport[end + 1..];
        let port = if let Some(p) = rest.strip_prefix(':') {
            Some(p.parse::<u16>().ok()?)
        } else if rest.is_empty() {
            None
        } else {
            return None;
        };
        return Some((host, port));
    }
    if let Some((h, p)) = hostport.rsplit_once(':') {
        if let Ok(port) = p.parse::<u16>() {
            if h.is_empty() {
                return None;
            }
            return Some((h.to_string(), Some(port)));
        }
    }
    Some((hostport.to_string(), None))
}

fn parse_remote_url_parts(raw: &str) -> Option<RemoteUrlParts> {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    for (prefix, scheme) in [
        ("https://", "https"),
        ("http://", "http"),
        ("ssh://", "ssh"),
        ("git://", "git"),
    ] {
        if let Some(rest) = trimmed.strip_prefix(prefix) {
            let (authority, raw_path) = rest.split_once('/').unwrap_or((rest, ""));
            let (host, port) = split_host_port(authority)?;
            return Some(RemoteUrlParts {
                scheme,
                host,
                port,
                path: clean_repo_path(raw_path),
            });
        }
    }
    // SCP-like SSH remote: `[user@]host:owner/repo[.git]` (exclude Windows drive letters).
    if !trimmed.contains("://") {
        if let Some((left, raw_path)) = trimmed.split_once(':') {
            if left.len() > 1 && !left.contains('/') && !left.contains('\\') {
                let host = left.rsplit_once('@').map(|(_, h)| h).unwrap_or(left).trim();
                if !host.is_empty() {
                    return Some(RemoteUrlParts {
                        scheme: "ssh",
                        host: host.to_string(),
                        port: None,
                        path: clean_repo_path(raw_path),
                    });
                }
            }
        }
    }
    None
}

fn detect_provider_from_host(host: &str) -> Option<StackForgeProvider> {
    let lower = host.to_ascii_lowercase();
    if lower == "github.com"
        || lower == "api.github.com"
        || lower.starts_with("github.")
        || lower.ends_with(".github.com")
    {
        Some(StackForgeProvider::GitHub)
    } else if lower == "gitlab.com"
        || lower.starts_with("gitlab.")
        || lower.ends_with(".gitlab.com")
    {
        Some(StackForgeProvider::GitLab)
    } else {
        None
    }
}

/// Derive `(provider, api_base, repo_slug)` from a Git remote URL plus optional overrides.
///
/// Handles HTTPS, SCP-style SSH (`git@host:path`), `ssh://` URLs, GitLab nested subgroups,
/// and loopback/custom `arks serve` HTTP origins cleanly.
pub fn derive_forge_endpoint_from_remote(
    remote_url: &str,
    provider_override: Option<StackForgeProvider>,
    api_base_override: Option<&str>,
    slug_override: Option<&str>,
) -> Result<(StackForgeProvider, String, String), String> {
    let remote = remote_url.trim();
    let api_override = api_base_override.map(str::trim).filter(|s| !s.is_empty());
    let clean_slug_override = slug_override.map(clean_repo_path).filter(|s| !s.is_empty());

    let remote_parts = parse_remote_url_parts(remote);
    let api_override_parts = api_override.and_then(parse_remote_url_parts);

    let provider = if let Some(p) = provider_override {
        p
    } else if let Some(ref parts) = remote_parts {
        if let Some(detected) = detect_provider_from_host(&parts.host) {
            detected
        } else if let Some(ab) = api_override {
            StackForgeProvider::detect_from_url(ab)
        } else {
            StackForgeProvider::ArksServe
        }
    } else if let Some(ab) = api_override {
        StackForgeProvider::detect_from_url(ab)
    } else {
        StackForgeProvider::detect_from_url(remote)
    };

    let api_base = if let Some(ab) = api_override {
        normalize_base(ab)
    } else if let Some(ref parts) = remote_parts {
        let host_lower = parts.host.to_ascii_lowercase();
        match provider {
            StackForgeProvider::GitHub => {
                if host_lower == "github.com" || host_lower == "api.github.com" {
                    "https://api.github.com".to_string()
                } else {
                    parts.http_origin()
                }
            }
            StackForgeProvider::GitLab => {
                if host_lower == "gitlab.com" {
                    "https://gitlab.com".to_string()
                } else {
                    parts.http_origin()
                }
            }
            StackForgeProvider::ArksServe => parts.http_origin(),
        }
    } else {
        return Err(
            "unable to determine forge API URL; pass `--api-base <url>` or configure `origin`"
                .to_string(),
        );
    };

    let repo_slug = if let Some(slug) = clean_slug_override {
        slug
    } else if let Some(ref parts) = remote_parts {
        if !parts.path.is_empty() {
            parts.path.clone()
        } else if let Some(ref ap) = api_override_parts {
            if ap.path.contains('/') {
                ap.path.clone()
            } else {
                String::new()
            }
        } else {
            String::new()
        }
    } else if let Some(ref ap) = api_override_parts {
        if ap.path.contains('/') {
            ap.path.clone()
        } else {
            String::new()
        }
    } else {
        String::new()
    };

    let final_slug = match provider {
        StackForgeProvider::ArksServe => {
            if repo_slug.is_empty() {
                "local/repo".to_string()
            } else {
                repo_slug
            }
        }
        StackForgeProvider::GitHub => {
            if repo_slug.is_empty() || !repo_slug.contains('/') {
                return Err(format!(
                    "unable to derive GitHub `owner/repo` slug from `{remote}`; pass `--repo owner/name`"
                ));
            }
            repo_slug
        }
        StackForgeProvider::GitLab => {
            if repo_slug.is_empty() || !repo_slug.contains('/') {
                return Err(format!(
                    "unable to derive GitLab `group/project` slug from `{remote}`; pass `--repo group/project`"
                ));
            }
            repo_slug
        }
    };

    Ok((provider, api_base, final_slug))
}

/// Compute a deterministic SHA-256 hex fingerprint over added, modified, and deleted
/// path diffs between a parent tree and a commit tree (ignoring untouched paths).
///
/// Used by `arks stack sync` to detect squash-merged commits on trunk even when
/// `arks.history.trailer = never` or the forge rewrote commit messages.
pub fn compute_tree_patch_fingerprint(
    parent_tree_entries: &[(String, String)],
    commit_tree_entries: &[(String, String)],
) -> String {
    let parent_map: BTreeMap<&str, &str> = parent_tree_entries
        .iter()
        .map(|(p, v)| (p.as_str(), v.as_str()))
        .collect();
    let commit_map: BTreeMap<&str, &str> = commit_tree_entries
        .iter()
        .map(|(p, v)| (p.as_str(), v.as_str()))
        .collect();

    let mut all_paths: BTreeSet<&str> = BTreeSet::new();
    all_paths.extend(parent_map.keys().copied());
    all_paths.extend(commit_map.keys().copied());

    let mut hasher = Sha256::new();
    hasher.update(b"arks-tree-patch-fp-v1\0");
    for path in all_paths {
        match (parent_map.get(path), commit_map.get(path)) {
            (None, Some(new_val)) => {
                hasher.update(b"A\0");
                hasher.update(path.as_bytes());
                hasher.update(b"\0");
                hasher.update(new_val.as_bytes());
                hasher.update(b"\0");
            }
            (Some(old_val), None) => {
                hasher.update(b"D\0");
                hasher.update(path.as_bytes());
                hasher.update(b"\0");
                hasher.update(old_val.as_bytes());
                hasher.update(b"\0");
            }
            (Some(old_val), Some(new_val)) if old_val != new_val => {
                hasher.update(b"M\0");
                hasher.update(path.as_bytes());
                hasher.update(b"\0");
                hasher.update(old_val.as_bytes());
                hasher.update(b"\0");
                hasher.update(new_val.as_bytes());
                hasher.update(b"\0");
            }
            _ => {}
        }
    }

    let digest = hasher.finalize();
    let mut hex = String::with_capacity(64);
    for b in digest {
        let _ = write!(hex, "{b:02x}");
    }
    hex
}

/// Render a deterministic synchronized markdown stack navigation table for PR/MR bodies.
pub fn render_stack_table(trunk: &str, items: &[SubmittedStackItem], current_idx: usize) -> String {
    let mut out = String::new();
    out.push_str(STACK_TABLE_START);
    out.push_str(&format!("\n### Stacked PRs (base: `{trunk}`)\n"));
    for (idx, item) in items.iter().enumerate() {
        let marker = if idx == current_idx {
            " <- **current**"
        } else {
            ""
        };
        let short_uid: String = item.change_uid.chars().take(8).collect();
        out.push_str(&format!(
            "- #{} [`k-{short_uid}`] `{}` -> `{}` ({}) — {}{marker}\n",
            item.pr_number, item.branch, item.base_branch, item.state, item.title
        ));
    }
    out.push_str(STACK_TABLE_END);
    out
}

const PR_ARKS_META_PREFIX: &str = "<!-- arks:meta ";
const PR_ARKS_META_MARKER_HEAD: &str = "<!-- arks:meta";
const PR_ARKS_META_SUFFIX: &str = " -->";

/// Machine-readable arks lineage metadata embedded in GitHub/GitLab PR/MR bodies
/// as `<!-- arks:meta {"schema":1,"change_uid":...} -->` for Squash & Merge survival.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrArksMeta {
    pub schema: u32,
    pub change_uid: String,
    pub commit_oid: String,
    #[serde(default)]
    pub stack: Vec<String>,
}

/// Embed or idempotently update an `<!-- arks:meta {...} -->` HTML comment in a PR/MR body,
/// preserving surrounding human-edited prose and stack navigation tables.
pub fn inject_pr_arks_meta(
    body: &str,
    change_uid: &str,
    stack_change_uids: &[String],
    commit_oid: &str,
) -> String {
    let meta = PrArksMeta {
        schema: 1,
        change_uid: change_uid.to_string(),
        commit_oid: commit_oid.to_string(),
        stack: stack_change_uids.to_vec(),
    };
    let raw_json = serde_json::to_string(&meta).unwrap_or_default();
    let safe_json = raw_json.replace("-->", "--\\u003e");
    let marker = format!("{PR_ARKS_META_PREFIX}{safe_json}{PR_ARKS_META_SUFFIX}");

    // Pass 1: prefer replacing an existing valid `PrArksMeta` JSON marker in place.
    // Pass 2: only fall back to replacing a malformed `<!-- arks:meta {... -->` marker
    // when no valid marker exists anywhere in the body.
    let mut valid_span: Option<(usize, usize)> = None;
    let mut malformed_span: Option<(usize, usize)> = None;

    let mut search_from = 0usize;
    while search_from < body.len() {
        let Some(rel_start) = body[search_from..].find(PR_ARKS_META_MARKER_HEAD) else {
            break;
        };
        let start = search_from + rel_start;
        let after_head = start + PR_ARKS_META_MARKER_HEAD.len();
        if let Some(rel_end) = body[after_head..].find("-->") {
            let candidate = body[after_head..after_head + rel_end].trim();
            let end = after_head + rel_end + 3;
            if let Ok(existing) = serde_json::from_str::<PrArksMeta>(candidate) {
                if existing.schema >= 1 {
                    valid_span = Some((start, end));
                    break;
                }
            }
            if malformed_span.is_none() && candidate.starts_with('{') && !candidate.contains("<!--")
            {
                malformed_span = Some((start, end));
            }
        }
        search_from = after_head;
    }

    if let Some((start, end)) = valid_span.or(malformed_span) {
        let mut rebuilt = String::with_capacity(body.len() + marker.len());
        rebuilt.push_str(&body[..start]);
        rebuilt.push_str(&marker);
        rebuilt.push_str(&body[end..]);
        return rebuilt;
    }

    if body.trim().is_empty() {
        marker
    } else {
        format!("{}\n\n{marker}", body.trim_end())
    }
}

/// Extract the first valid `<!-- arks:meta {...} -->` payload from a PR/MR body or
/// Squash & Merge commit message, tolerating UTF-8 prose and malformed markers safely.
pub fn extract_pr_arks_meta(body: &str) -> Option<PrArksMeta> {
    let mut search_from = 0usize;
    while search_from < body.len() {
        let rel_start = body[search_from..].find(PR_ARKS_META_MARKER_HEAD)?;
        let start = search_from + rel_start;
        let after_head = start + PR_ARKS_META_MARKER_HEAD.len();
        if let Some(rel_end) = body[after_head..].find("-->") {
            let candidate = body[after_head..after_head + rel_end].trim();
            if let Ok(meta) = serde_json::from_str::<PrArksMeta>(candidate) {
                if meta.schema >= 1 {
                    return Some(meta);
                }
            }
        }
        search_from = after_head;
    }
    None
}

/// Upsert the stack navigation table block into an existing PR/MR body cleanly.
pub fn upsert_stack_table_in_body(existing_body: &str, table: &str) -> String {
    if let (Some(s), Some(e)) = (
        existing_body.find(STACK_TABLE_START),
        existing_body.find(STACK_TABLE_END),
    ) {
        if s <= e {
            let mut rebuilt = String::new();
            rebuilt.push_str(existing_body[..s].trim_end());
            if !rebuilt.is_empty() {
                rebuilt.push_str("\n\n");
            }
            rebuilt.push_str(table);
            let tail = existing_body[e + STACK_TABLE_END.len()..].trim_start();
            if !tail.is_empty() {
                rebuilt.push_str("\n\n");
                rebuilt.push_str(tail);
            }
            return rebuilt;
        }
    }
    if existing_body.trim().is_empty() {
        table.to_string()
    } else {
        format!("{}\n\n{table}", existing_body.trim_end())
    }
}

fn url_encode_project_path(repo_slug: &str) -> String {
    let trimmed = repo_slug.trim().trim_matches('/');
    let mut out = String::with_capacity(trimmed.len() + 16);
    for b in trimmed.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            let _ = write!(out, "%{b:02X}");
        }
    }
    out
}

fn normalize_base(api_base: &str) -> String {
    let trimmed = api_base.trim().trim_end_matches('/');
    trimmed.strip_suffix(".git").unwrap_or(trimmed).to_string()
}

struct ForgeHttpResponse {
    status: u16,
    headers: Vec<(String, String)>,
    body: String,
}

fn format_auth_header(token: Option<&str>) -> Option<String> {
    let tok = token?.trim();
    if tok.is_empty() {
        None
    } else if tok.starts_with("Bearer ") || tok.starts_with("token ") {
        Some(tok.to_string())
    } else {
        Some(format!("Bearer {tok}"))
    }
}

fn accept_header_for(provider: StackForgeProvider) -> &'static str {
    match provider {
        StackForgeProvider::GitHub => GITHUB_API_ACCEPT,
        StackForgeProvider::GitLab | StackForgeProvider::ArksServe => "application/json",
    }
}

fn stack_https_policy() -> arks_net::HttpsPolicy {
    let mut policy = arks_net::HttpsPolicy::from_environment();
    if let Ok(p) = env::var("ARKS_HUB_CA_FILE") {
        if !p.trim().is_empty() {
            policy.add_ca_file(p.into());
        }
    }
    policy
}

fn decode_chunked_body(raw: &[u8]) -> Result<Vec<u8>, String> {
    let mut out = Vec::new();
    let mut pos = 0usize;
    while pos < raw.len() {
        let Some(rel_end) = raw[pos..].windows(2).position(|w| w == b"\r\n") else {
            return Err("malformed chunked HTTP response".into());
        };
        let size_line = String::from_utf8_lossy(&raw[pos..pos + rel_end]);
        let size_hex = size_line.split(';').next().unwrap_or("").trim();
        let chunk_len = usize::from_str_radix(size_hex, 16)
            .map_err(|_| format!("invalid chunk length `{size_hex}`"))?;
        pos += rel_end + 2;
        if chunk_len == 0 {
            break;
        }
        if pos + chunk_len > raw.len() {
            return Err("truncated chunked HTTP response".into());
        }
        if out.len().saturating_add(chunk_len) > MAX_HTTP_BODY_BYTES {
            return Err("HTTP response body exceeds 4MiB cap".into());
        }
        out.extend_from_slice(&raw[pos..pos + chunk_len]);
        pos += chunk_len;
        if raw.get(pos..pos + 2) == Some(b"\r\n") {
            pos += 2;
        }
    }
    Ok(out)
}

fn parse_http_url_for_tcp(url: &str) -> Result<(String, u16, String), String> {
    let rest = url
        .strip_prefix("http://")
        .ok_or_else(|| format!("expected http:// or https:// forge URL (got {url})"))?;
    let (hostport, path) = rest
        .split_once('/')
        .map(|(h, p)| (h, format!("/{p}")))
        .unwrap_or((rest, "/".to_string()));
    let (host, port) =
        split_host_port(hostport).ok_or_else(|| format!("invalid host in URL `{url}`"))?;
    let connect_host = host
        .strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(&host)
        .to_string();
    Ok((connect_host, port.unwrap_or(80), path))
}

fn forge_http_exchange(
    provider: StackForgeProvider,
    base: &str,
    method: &str,
    path_or_url: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> Result<ForgeHttpResponse, String> {
    let url = if path_or_url.starts_with("http://") || path_or_url.starts_with("https://") {
        path_or_url.to_string()
    } else {
        format!("{}{path_or_url}", base.trim_end_matches('/'))
    };
    let accept = accept_header_for(provider);
    let auth = format_auth_header(token);

    if url.starts_with("https://") {
        let agent = stack_https_policy()
            .agent_config_builder(arks_net::url_host(&url))?
            .timeout_connect(Some(Duration::from_secs(10)))
            .timeout_per_read(Some(Duration::from_secs(30)))
            .timeout_per_write(Some(Duration::from_secs(30)))
            .max_redirects(4)
            .user_agent(ARKS_USER_AGENT)
            .http_status_as_error(false)
            .build()
            .new_agent();
        let mut req_builder = ureq::http::Request::builder()
            .method(method)
            .uri(&url)
            .header("Accept", accept)
            .header("Accept-Encoding", "identity")
            .header("User-Agent", ARKS_USER_AGENT);
        if provider == StackForgeProvider::GitHub {
            req_builder = req_builder.header("X-GitHub-Api-Version", GITHUB_API_VERSION);
        }
        if let Some(ref a) = auth {
            req_builder = req_builder.header("Authorization", a.as_str());
        }
        let resp = if let Some(b) = body {
            if b.len() > 1024 * 1024 {
                return Err(format!("HTTPS request body {} exceeds 1MiB cap", b.len()));
            }
            let req = req_builder
                .header("Content-Type", "application/json")
                .body(b)
                .map_err(|e| format!("HTTPS request build error: {e}"))?;
            agent
                .run(req)
                .map_err(|e| format!("HTTPS transport error: {e}"))?
        } else {
            let req = req_builder
                .body(())
                .map_err(|e| format!("HTTPS request build error: {e}"))?;
            agent
                .run(req)
                .map_err(|e| format!("HTTPS transport error: {e}"))?
        };
        let status = resp.status().as_u16();
        let mut headers = Vec::new();
        for (name, val) in resp.headers() {
            if let Ok(s) = val.to_str() {
                headers.push((name.as_str().to_string(), s.to_string()));
            }
        }
        let mut bytes = Vec::new();
        resp.into_body()
            .into_reader()
            .take((MAX_HTTP_BODY_BYTES as u64) + 1)
            .read_to_end(&mut bytes)
            .map_err(|e| format!("HTTPS body read failed: {e}"))?;
        if bytes.len() > MAX_HTTP_BODY_BYTES {
            return Err("HTTPS response body exceeds 4MiB cap".into());
        }
        return Ok(ForgeHttpResponse {
            status,
            headers,
            body: String::from_utf8_lossy(&bytes).into_owned(),
        });
    }

    let (host, port, req_path) = parse_http_url_for_tcp(&url)?;
    let mut stream = TcpStream::connect((host.as_str(), port))
        .map_err(|e| format!("connect {host}:{port}: {e}"))?;
    let _ = stream.set_read_timeout(Some(Duration::from_secs(30)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(30)));

    let host_hdr = if host.contains(':') {
        format!("[{host}]:{port}")
    } else {
        format!("{host}:{port}")
    };
    let body_bytes = body.map(str::as_bytes).unwrap_or(&[]);
    let mut req = format!(
        "{method} {req_path} HTTP/1.1\r\nHost: {host_hdr}\r\nUser-Agent: {ARKS_USER_AGENT}\r\nAccept: {accept}\r\nConnection: close\r\n"
    );
    if provider == StackForgeProvider::GitHub {
        req.push_str(&format!("X-GitHub-Api-Version: {GITHUB_API_VERSION}\r\n"));
    }
    if let Some(ref a) = auth {
        req.push_str(&format!("Authorization: {a}\r\n"));
    }
    if !body_bytes.is_empty() {
        req.push_str("Content-Type: application/json\r\n");
        req.push_str(&format!("Content-Length: {}\r\n", body_bytes.len()));
    } else {
        req.push_str("Content-Length: 0\r\n");
    }
    req.push_str("\r\n");
    stream
        .write_all(req.as_bytes())
        .map_err(|e| e.to_string())?;
    if !body_bytes.is_empty() {
        stream.write_all(body_bytes).map_err(|e| e.to_string())?;
    }
    stream.flush().map_err(|e| e.to_string())?;

    let mut buf = Vec::new();
    stream
        .take((MAX_HTTP_BODY_BYTES as u64) + 65_536)
        .read_to_end(&mut buf)
        .map_err(|e| e.to_string())?;
    let sep = buf
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| "http response missing header separator".to_string())?;
    let head = String::from_utf8_lossy(&buf[..sep]);
    let mut lines = head.split("\r\n");
    let status: u16 = lines
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    let mut headers = Vec::new();
    let mut is_chunked = false;
    for line in lines {
        if let Some((k, v)) = line.split_once(':') {
            let key = k.trim().to_string();
            let val = v.trim().to_string();
            if key.eq_ignore_ascii_case("transfer-encoding")
                && val.to_ascii_lowercase().contains("chunked")
            {
                is_chunked = true;
            }
            headers.push((key, val));
        }
    }
    let raw_body = &buf[sep + 4..];
    let decoded_body = if is_chunked {
        decode_chunked_body(raw_body)?
    } else {
        if raw_body.len() > MAX_HTTP_BODY_BYTES {
            return Err("HTTP response body exceeds 4MiB cap".into());
        }
        raw_body.to_vec()
    };
    Ok(ForgeHttpResponse {
        status,
        headers,
        body: String::from_utf8_lossy(&decoded_body).into_owned(),
    })
}

fn same_origin(base: &str, candidate: &str) -> bool {
    let (Some(a), Some(b)) = (
        parse_remote_url_parts(base),
        parse_remote_url_parts(candidate),
    ) else {
        return false;
    };
    let default_port = |scheme: &str| match scheme {
        "http" => Some(80),
        "https" => Some(443),
        _ => None,
    };
    a.scheme == b.scheme
        && a.host.eq_ignore_ascii_case(&b.host)
        && a.port.or_else(|| default_port(a.scheme)) == b.port.or_else(|| default_port(b.scheme))
}

fn parse_github_link_next(headers: &[(String, String)], expected_base: &str) -> Option<String> {
    for (k, v) in headers {
        if !k.eq_ignore_ascii_case("link") {
            continue;
        }
        for part in v.split(',') {
            let mut segs = part.split(';');
            let url_part = segs.next().unwrap_or("").trim();
            let has_next = segs.any(|p| {
                let t = p.trim();
                t.eq_ignore_ascii_case("rel=\"next\"") || t.eq_ignore_ascii_case("rel=next")
            });
            if !has_next {
                continue;
            }
            if let Some(inner) = url_part
                .strip_prefix('<')
                .and_then(|s| s.strip_suffix('>'))
                .map(str::trim)
            {
                if inner.starts_with('/') || same_origin(expected_base, inner) {
                    return Some(inner.to_string());
                }
            }
        }
    }
    None
}

fn parse_gitlab_next_page(headers: &[(String, String)]) -> Option<Option<usize>> {
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("x-next-page") {
            let trimmed = v.trim();
            if trimmed.is_empty() {
                return Some(None);
            }
            return Some(trimmed.parse::<usize>().ok());
        }
    }
    None
}

fn list_github_pulls(
    base: &str,
    slug: &str,
    token: Option<&str>,
) -> Result<Vec<serde_json::Value>, String> {
    let mut all = Vec::new();
    let mut next_target = Some(format!(
        "/repos/{slug}/pulls?state=all&per_page={FORGE_PER_PAGE}&page=1"
    ));
    let mut page = 1usize;

    while let Some(target) = next_target.take() {
        if page > MAX_FORGE_PAGES {
            break;
        }
        let resp = forge_http_exchange(
            StackForgeProvider::GitHub,
            base,
            "GET",
            &target,
            token,
            None,
        )?;
        if resp.status != 200 {
            return Err(format!(
                "GitHub list pulls failed (HTTP {}): {}",
                resp.status, resp.body
            ));
        }
        let batch: Vec<serde_json::Value> = serde_json::from_str(&resp.body)
            .map_err(|e| format!("invalid GitHub pulls JSON: {e}"))?;
        let batch_len = batch.len();
        all.extend(batch);

        if page < MAX_FORGE_PAGES {
            if let Some(link_next) = parse_github_link_next(&resp.headers, base) {
                next_target = Some(link_next);
                page += 1;
            } else if batch_len >= FORGE_PER_PAGE {
                page += 1;
                next_target = Some(format!(
                    "/repos/{slug}/pulls?state=all&per_page={FORGE_PER_PAGE}&page={page}"
                ));
            }
        }
    }
    Ok(all)
}

fn list_gitlab_mrs(
    base: &str,
    encoded_project: &str,
    token: Option<&str>,
) -> Result<Vec<serde_json::Value>, String> {
    let mut all = Vec::new();
    let mut page = 1usize;
    let mut pages_fetched = 0usize;

    while pages_fetched < MAX_FORGE_PAGES {
        pages_fetched += 1;
        let path = format!(
            "/api/v4/projects/{encoded_project}/merge_requests?state=all&per_page={FORGE_PER_PAGE}&page={page}"
        );
        let resp =
            forge_http_exchange(StackForgeProvider::GitLab, base, "GET", &path, token, None)?;
        if resp.status != 200 {
            return Err(format!(
                "GitLab list MRs failed (HTTP {}): {}",
                resp.status, resp.body
            ));
        }
        let batch: Vec<serde_json::Value> = serde_json::from_str(&resp.body)
            .map_err(|e| format!("invalid GitLab MRs JSON: {e}"))?;
        let batch_len = batch.len();
        all.extend(batch);

        match parse_gitlab_next_page(&resp.headers) {
            Some(Some(next_p)) if next_p > page => page = next_p,
            Some(_) => break,
            None if batch_len >= FORGE_PER_PAGE => page += 1,
            None => break,
        }
    }
    Ok(all)
}

/// Build the Kinetic API URL for an `arks serve` endpoint (single-repo or `--root` multi-repo).
///
/// - Empty slug or `"local/repo"` -> `{base}/api/v1/kinetic/{subpath}`.
/// - Two-segment `owner/repo` -> `{base}/api/v1/repos/{owner}/{repo}/kinetic/{subpath}`.
/// - Single-segment `repo` (or other path) -> `{base}/{repo_slug}/api/v1/kinetic/{subpath}`.
pub fn arks_serve_kinetic_url(api_base: &str, repo_slug: &str, subpath: &str) -> String {
    let base = normalize_base(api_base);
    let slug = clean_repo_path(repo_slug);
    let sub = subpath.trim_start_matches('/');
    if slug.is_empty() || slug == "local/repo" {
        return format!("{base}/api/v1/kinetic/{sub}");
    }
    if let Some((owner, repo)) = slug.split_once('/') {
        if !owner.is_empty() && !repo.is_empty() && !repo.contains('/') {
            return format!("{base}/api/v1/repos/{owner}/{repo}/kinetic/{sub}");
        }
    }
    format!("{base}/{slug}/api/v1/kinetic/{sub}")
}

fn arks_serve_kinetic_exchange(
    base: &str,
    repo_slug: &str,
    method: &str,
    subpath: &str,
    token: Option<&str>,
    body: Option<&str>,
) -> Result<ForgeHttpResponse, String> {
    let primary_url = arks_serve_kinetic_url(base, repo_slug, subpath);
    let fallback_url = arks_serve_kinetic_url(base, "", subpath);
    let resp = forge_http_exchange(
        StackForgeProvider::ArksServe,
        base,
        method,
        &primary_url,
        token,
        body,
    )?;
    if resp.status == 404 && primary_url != fallback_url {
        return forge_http_exchange(
            StackForgeProvider::ArksServe,
            base,
            method,
            &fallback_url,
            token,
            body,
        );
    }
    Ok(resp)
}

/// Submit or update a stack of commits as cascading Pull Requests / Merge Requests
/// (embedding `<!-- arks:meta {...} -->` lineage comments by default).
pub fn submit_stack(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSubmitOutcome, String> {
    submit_stack_opts(provider, api_base, repo_slug, trunk, token, items, true)
}

/// Submit or update a stack of commits with explicit control over embedding
/// `<!-- arks:meta {...} -->` metadata in GitHub/GitLab PR/MR bodies.
pub fn submit_stack_opts(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
    embed_pr_meta: bool,
) -> Result<StackSubmitOutcome, String> {
    if items.is_empty() {
        return Err("stack has no commits to submit".into());
    }
    let base = normalize_base(api_base);
    match provider {
        StackForgeProvider::ArksServe => {
            submit_stack_arks_serve(&base, repo_slug, trunk, token, items)
        }
        StackForgeProvider::GitHub => {
            submit_stack_github(&base, repo_slug, trunk, token, items, embed_pr_meta)
        }
        StackForgeProvider::GitLab => {
            submit_stack_gitlab(&base, repo_slug, trunk, token, items, embed_pr_meta)
        }
    }
}

fn submit_stack_arks_serve(
    base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSubmitOutcome, String> {
    let payload = serde_json::json!({
        "trunk_branch": trunk,
        "items": items.iter().map(|i| serde_json::json!({
            "change_uid": i.change_uid,
            "commit_oid": i.commit_oid,
            "branch": i.branch,
            "title": i.title,
            "body": i.body,
        })).collect::<Vec<_>>(),
    });
    let body_str = serde_json::to_string(&payload).map_err(|e| e.to_string())?;
    let resp =
        arks_serve_kinetic_exchange(base, repo_slug, "POST", "stacks", token, Some(&body_str))?;
    if resp.status != 200 && resp.status != 201 {
        return Err(format!(
            "arks serve stack submit failed (HTTP {}): {}",
            resp.status, resp.body
        ));
    }
    let parsed: serde_json::Value =
        serde_json::from_str(&resp.body).map_err(|e| format!("invalid arks serve JSON: {e}"))?;
    let stack = parsed
        .get("stack")
        .ok_or_else(|| "arks serve response missing `stack` field".to_string())?;
    let stack_id = stack.get("id").and_then(|v| v.as_u64());
    let raw_items = stack
        .get("items")
        .and_then(|v| v.as_array())
        .ok_or_else(|| "arks serve stack missing `items` array".to_string())?;
    let mut out_items = Vec::with_capacity(raw_items.len());
    for item in raw_items {
        let pr_number = item.get("pr_number").and_then(|v| v.as_u64()).unwrap_or(0);
        let branch = item
            .get("branch")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_string();
        out_items.push(SubmittedStackItem {
            change_uid: item
                .get("change_uid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            commit_oid: item
                .get("commit_oid")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            base_branch: item
                .get("base_branch")
                .and_then(|v| v.as_str())
                .unwrap_or(trunk)
                .to_string(),
            pr_number,
            state: item
                .get("state")
                .and_then(|v| v.as_str())
                .unwrap_or("open")
                .to_string(),
            title: item
                .get("title")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string(),
            url: format!("{base}/pulls/{branch}"),
            branch,
        });
    }
    Ok(StackSubmitOutcome {
        provider: StackForgeProvider::ArksServe,
        stack_id,
        trunk: trunk.to_string(),
        items: out_items,
    })
}

fn github_pr_effective_state(pr: &serde_json::Value) -> String {
    let merged = pr.get("merged_at").is_some_and(|v| !v.is_null())
        || pr.get("merged").and_then(|v| v.as_bool()).unwrap_or(false);
    if merged {
        "merged".to_string()
    } else {
        pr.get("state")
            .and_then(|v| v.as_str())
            .unwrap_or("open")
            .to_ascii_lowercase()
    }
}

fn submit_stack_github(
    base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
    embed_pr_meta: bool,
) -> Result<StackSubmitOutcome, String> {
    let slug = repo_slug.trim().trim_matches('/');
    if slug.is_empty() || !slug.contains('/') {
        return Err("GitHub stack submit requires `--repo owner/name`".into());
    }

    let existing = list_github_pulls(base, slug, token)?;
    let stack_change_uids: Vec<String> = items.iter().map(|i| i.change_uid.clone()).collect();

    let mut submitted = Vec::with_capacity(items.len());
    let mut remote_bodies = Vec::with_capacity(items.len());
    let mut prev_base = trunk.to_string();

    for spec in items {
        let base_branch = prev_base.clone();
        // Prefer matching an open PR for this head branch over a closed/merged one.
        let found = existing
            .iter()
            .find(|pr| {
                pr.get("head")
                    .and_then(|h| h.get("ref"))
                    .and_then(|r| r.as_str())
                    == Some(spec.branch.as_str())
                    && github_pr_effective_state(pr) == "open"
            })
            .or_else(|| {
                existing.iter().find(|pr| {
                    pr.get("head")
                        .and_then(|h| h.get("ref"))
                        .and_then(|r| r.as_str())
                        == Some(spec.branch.as_str())
                })
            });

        let (pr_number, state, url, remote_body) = if let Some(pr) = found {
            let num = pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
            let eff_state = github_pr_effective_state(pr);
            let existing_remote_body = pr
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // Never PATCH already closed or merged PRs.
            let final_remote_body = if eff_state == "open" {
                let patch = serde_json::json!({
                    "title": spec.title,
                    "base": base_branch,
                });
                let patch_str = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
                let patch_path = format!("/repos/{slug}/pulls/{num}");
                let presp = forge_http_exchange(
                    StackForgeProvider::GitHub,
                    base,
                    "PATCH",
                    &patch_path,
                    token,
                    Some(&patch_str),
                )?;
                if presp.status != 200 {
                    return Err(format!(
                        "GitHub PATCH PR #{num} failed (HTTP {}): {}",
                        presp.status, presp.body
                    ));
                }
                serde_json::from_str::<serde_json::Value>(&presp.body)
                    .ok()
                    .and_then(|v| v.get("body").and_then(|b| b.as_str()).map(String::from))
                    .unwrap_or(existing_remote_body)
            } else {
                existing_remote_body
            };

            let html_url = pr
                .get("html_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{slug}/pull/{num}"));
            (num, eff_state, html_url, final_remote_body)
        } else {
            let initial_body = if embed_pr_meta {
                inject_pr_arks_meta(
                    &spec.body,
                    &spec.change_uid,
                    &stack_change_uids,
                    &spec.commit_oid,
                )
            } else {
                spec.body.clone()
            };
            let create = serde_json::json!({
                "title": spec.title,
                "body": initial_body,
                "head": spec.branch,
                "base": base_branch,
            });
            let create_str = serde_json::to_string(&create).map_err(|e| e.to_string())?;
            let create_path = format!("/repos/{slug}/pulls");
            let cresp = forge_http_exchange(
                StackForgeProvider::GitHub,
                base,
                "POST",
                &create_path,
                token,
                Some(&create_str),
            )?;
            if cresp.status != 200 && cresp.status != 201 {
                return Err(format!(
                    "GitHub POST PR for `{}` failed (HTTP {}): {}",
                    spec.branch, cresp.status, cresp.body
                ));
            }
            let created: serde_json::Value = serde_json::from_str(&cresp.body)
                .map_err(|e| format!("invalid GitHub create PR JSON: {e}"))?;
            let num = created.get("number").and_then(|v| v.as_u64()).unwrap_or(0);
            let html_url = created
                .get("html_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{slug}/pull/{num}"));
            let created_body = created
                .get("body")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or(initial_body);
            (num, "open".to_string(), html_url, created_body)
        };

        let is_active =
            !state.eq_ignore_ascii_case("merged") && !state.eq_ignore_ascii_case("closed");
        submitted.push(SubmittedStackItem {
            change_uid: spec.change_uid.clone(),
            commit_oid: spec.commit_oid.clone(),
            branch: spec.branch.clone(),
            base_branch: base_branch.clone(),
            pr_number,
            state,
            title: spec.title.clone(),
            url,
        });
        remote_bodies.push(remote_body);
        if is_active {
            prev_base = spec.branch.clone();
        }
    }

    // Second pass: inject synchronized stack navigation table (and optional `<!-- arks:meta -->`)
    // into OPEN PR bodies only, preserving existing remote PR prose outside the markers.
    for (idx, (sub, existing_remote_body)) in submitted.iter().zip(remote_bodies.iter()).enumerate()
    {
        if sub.state != "open" || sub.pr_number == 0 {
            continue;
        }
        let table = render_stack_table(trunk, &submitted, idx);
        let mut merged_body = upsert_stack_table_in_body(existing_remote_body, &table);
        if embed_pr_meta {
            merged_body = inject_pr_arks_meta(
                &merged_body,
                &sub.change_uid,
                &stack_change_uids,
                &sub.commit_oid,
            );
        }
        let patch = serde_json::json!({ "body": merged_body });
        let patch_str = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
        let patch_path = format!("/repos/{slug}/pulls/{}", sub.pr_number);
        let _ = forge_http_exchange(
            StackForgeProvider::GitHub,
            base,
            "PATCH",
            &patch_path,
            token,
            Some(&patch_str),
        );
    }

    Ok(StackSubmitOutcome {
        provider: StackForgeProvider::GitHub,
        stack_id: None,
        trunk: trunk.to_string(),
        items: submitted,
    })
}

fn gitlab_mr_normalized_state(mr: &serde_json::Value) -> String {
    let raw = mr
        .get("state")
        .and_then(|v| v.as_str())
        .unwrap_or("opened")
        .to_ascii_lowercase();
    if raw == "opened" {
        "open".to_string()
    } else {
        raw
    }
}

fn submit_stack_gitlab(
    base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
    embed_pr_meta: bool,
) -> Result<StackSubmitOutcome, String> {
    let encoded_project = url_encode_project_path(repo_slug);
    if encoded_project.is_empty() {
        return Err("GitLab stack submit requires `--repo group/project`".into());
    }

    let existing = list_gitlab_mrs(base, &encoded_project, token)?;
    let stack_change_uids: Vec<String> = items.iter().map(|i| i.change_uid.clone()).collect();

    let mut submitted = Vec::with_capacity(items.len());
    let mut remote_descriptions = Vec::with_capacity(items.len());
    let mut prev_base = trunk.to_string();

    for spec in items {
        let target_branch = prev_base.clone();
        // Prefer matching an open MR over a closed/merged one.
        let found = existing
            .iter()
            .find(|mr| {
                mr.get("source_branch").and_then(|s| s.as_str()) == Some(spec.branch.as_str())
                    && gitlab_mr_normalized_state(mr) == "open"
            })
            .or_else(|| {
                existing.iter().find(|mr| {
                    mr.get("source_branch").and_then(|s| s.as_str()) == Some(spec.branch.as_str())
                })
            });

        let (iid, state, web_url, remote_desc) = if let Some(mr) = found {
            let iid = mr.get("iid").and_then(|v| v.as_u64()).unwrap_or(0);
            let norm_state = gitlab_mr_normalized_state(mr);
            let existing_desc = mr
                .get("description")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();

            // Never PUT already closed or merged MRs.
            let final_desc = if norm_state == "open" {
                let upd = serde_json::json!({
                    "title": spec.title,
                    "target_branch": target_branch,
                });
                let upd_str = serde_json::to_string(&upd).map_err(|e| e.to_string())?;
                let put_path = format!("/api/v4/projects/{encoded_project}/merge_requests/{iid}");
                let presp = forge_http_exchange(
                    StackForgeProvider::GitLab,
                    base,
                    "PUT",
                    &put_path,
                    token,
                    Some(&upd_str),
                )?;
                if presp.status != 200 {
                    return Err(format!(
                        "GitLab PUT MR !{iid} failed (HTTP {}): {}",
                        presp.status, presp.body
                    ));
                }
                serde_json::from_str::<serde_json::Value>(&presp.body)
                    .ok()
                    .and_then(|v| {
                        v.get("description")
                            .and_then(|d| d.as_str())
                            .map(String::from)
                    })
                    .unwrap_or(existing_desc)
            } else {
                existing_desc
            };

            let url = mr
                .get("web_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{repo_slug}/-/merge_requests/{iid}"));
            (iid, norm_state, url, final_desc)
        } else {
            let initial_desc = if embed_pr_meta {
                inject_pr_arks_meta(
                    &spec.body,
                    &spec.change_uid,
                    &stack_change_uids,
                    &spec.commit_oid,
                )
            } else {
                spec.body.clone()
            };
            let create = serde_json::json!({
                "title": spec.title,
                "description": initial_desc,
                "source_branch": spec.branch,
                "target_branch": target_branch,
            });
            let create_str = serde_json::to_string(&create).map_err(|e| e.to_string())?;
            let post_path = format!("/api/v4/projects/{encoded_project}/merge_requests");
            let cresp = forge_http_exchange(
                StackForgeProvider::GitLab,
                base,
                "POST",
                &post_path,
                token,
                Some(&create_str),
            )?;
            if cresp.status != 200 && cresp.status != 201 {
                return Err(format!(
                    "GitLab POST MR for `{}` failed (HTTP {}): {}",
                    spec.branch, cresp.status, cresp.body
                ));
            }
            let created: serde_json::Value = serde_json::from_str(&cresp.body)
                .map_err(|e| format!("invalid GitLab create MR JSON: {e}"))?;
            let iid = created.get("iid").and_then(|v| v.as_u64()).unwrap_or(0);
            let url = created
                .get("web_url")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or_else(|| format!("{base}/{repo_slug}/-/merge_requests/{iid}"));
            let created_desc = created
                .get("description")
                .and_then(|v| v.as_str())
                .map(String::from)
                .unwrap_or(initial_desc);
            (iid, "open".to_string(), url, created_desc)
        };

        let is_active =
            !state.eq_ignore_ascii_case("merged") && !state.eq_ignore_ascii_case("closed");
        submitted.push(SubmittedStackItem {
            change_uid: spec.change_uid.clone(),
            commit_oid: spec.commit_oid.clone(),
            branch: spec.branch.clone(),
            base_branch: target_branch.clone(),
            pr_number: iid,
            state,
            title: spec.title.clone(),
            url: web_url,
        });
        remote_descriptions.push(remote_desc);
        if is_active {
            prev_base = spec.branch.clone();
        }
    }

    // Second pass: inject synchronized stack table (and optional `<!-- arks:meta -->`)
    // into OPEN MR descriptions only, preserving remote MR prose outside the markers.
    for (idx, (sub, existing_remote_desc)) in
        submitted.iter().zip(remote_descriptions.iter()).enumerate()
    {
        if sub.state != "open" || sub.pr_number == 0 {
            continue;
        }
        let table = render_stack_table(trunk, &submitted, idx);
        let mut merged_desc = upsert_stack_table_in_body(existing_remote_desc, &table);
        if embed_pr_meta {
            merged_desc = inject_pr_arks_meta(
                &merged_desc,
                &sub.change_uid,
                &stack_change_uids,
                &sub.commit_oid,
            );
        }
        let upd = serde_json::json!({ "description": merged_desc });
        let upd_str = serde_json::to_string(&upd).map_err(|e| e.to_string())?;
        let put_path = format!(
            "/api/v4/projects/{encoded_project}/merge_requests/{}",
            sub.pr_number
        );
        let _ = forge_http_exchange(
            StackForgeProvider::GitLab,
            base,
            "PUT",
            &put_path,
            token,
            Some(&upd_str),
        );
    }

    Ok(StackSubmitOutcome {
        provider: StackForgeProvider::GitLab,
        stack_id: None,
        trunk: trunk.to_string(),
        items: submitted,
    })
}

/// Sync stack state against the forge, detect merged PRs/MRs, and automatically
/// retarget remaining open PRs/MRs onto `trunk` or the lowest remaining open base.
pub fn sync_stack_with_forge(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    trunk: &str,
    token: Option<&str>,
    items: &[StackCommitSpec],
) -> Result<StackSyncOutcome, String> {
    let base = normalize_base(api_base);
    let badges = fetch_live_pr_badges_inner(provider, &base, repo_slug, token, false)?;

    let mut merged_change_uids = Vec::new();
    let mut merged_branches = Vec::new();
    let mut open_specs: Vec<(StackCommitSpec, Option<LivePrBadge>)> = Vec::new();

    for spec in items {
        // Prefer an open badge if multiple historical PRs share a branch name.
        let badge = badges
            .iter()
            .find(|b| {
                ((!b.change_uid.is_empty() && b.change_uid == spec.change_uid)
                    || b.branch == spec.branch)
                    && b.pr_state.eq_ignore_ascii_case("open")
            })
            .or_else(|| {
                badges.iter().find(|b| {
                    (!b.change_uid.is_empty() && b.change_uid == spec.change_uid)
                        || b.branch == spec.branch
                })
            });
        if let Some(b) = badge {
            if b.pr_state.eq_ignore_ascii_case("merged") {
                merged_change_uids.push(spec.change_uid.clone());
                merged_branches.push(spec.branch.clone());
                continue;
            }
        }
        open_specs.push((spec.clone(), badge.cloned()));
    }

    // Retarget cascading base branches of remaining OPEN PRs/MRs only.
    let mut retargeted_prs = Vec::new();
    let mut open_items = Vec::new();
    let mut expected_base = trunk.to_string();

    for (spec, badge_opt) in &open_specs {
        if let Some(b) = badge_opt {
            let is_active = !b.pr_state.eq_ignore_ascii_case("merged")
                && !b.pr_state.eq_ignore_ascii_case("closed");
            if b.pr_state.eq_ignore_ascii_case("open")
                && b.base_branch != expected_base
                && b.pr_number > 0
            {
                match provider {
                    StackForgeProvider::GitHub => {
                        let slug = repo_slug.trim().trim_matches('/');
                        let patch = serde_json::json!({ "base": expected_base });
                        let body = serde_json::to_string(&patch).map_err(|e| e.to_string())?;
                        let path = format!("/repos/{slug}/pulls/{}", b.pr_number);
                        let resp = forge_http_exchange(
                            StackForgeProvider::GitHub,
                            &base,
                            "PATCH",
                            &path,
                            token,
                            Some(&body),
                        )?;
                        if resp.status != 200 {
                            return Err(format!(
                                "GitHub retarget PR #{} failed (HTTP {}): {}",
                                b.pr_number, resp.status, resp.body
                            ));
                        }
                        retargeted_prs.push((b.pr_number, expected_base.clone()));
                    }
                    StackForgeProvider::GitLab => {
                        let proj = url_encode_project_path(repo_slug);
                        let upd = serde_json::json!({ "target_branch": expected_base });
                        let body = serde_json::to_string(&upd).map_err(|e| e.to_string())?;
                        let path =
                            format!("/api/v4/projects/{proj}/merge_requests/{}", b.pr_number);
                        let resp = forge_http_exchange(
                            StackForgeProvider::GitLab,
                            &base,
                            "PUT",
                            &path,
                            token,
                            Some(&body),
                        )?;
                        if resp.status != 200 {
                            return Err(format!(
                                "GitLab retarget MR !{} failed (HTTP {}): {}",
                                b.pr_number, resp.status, resp.body
                            ));
                        }
                        retargeted_prs.push((b.pr_number, expected_base.clone()));
                    }
                    StackForgeProvider::ArksServe => {
                        retargeted_prs.push((b.pr_number, expected_base.clone()));
                    }
                }
            }
            open_items.push(SubmittedStackItem {
                change_uid: spec.change_uid.clone(),
                commit_oid: spec.commit_oid.clone(),
                branch: spec.branch.clone(),
                base_branch: if b.pr_state.eq_ignore_ascii_case("open") {
                    expected_base.clone()
                } else {
                    b.base_branch.clone()
                },
                pr_number: b.pr_number,
                state: b.pr_state.clone(),
                title: spec.title.clone(),
                url: String::new(),
            });
            if is_active {
                expected_base = spec.branch.clone();
            }
        }
    }

    Ok(StackSyncOutcome {
        provider,
        merged_change_uids,
        merged_branches,
        retargeted_prs,
        open_items,
    })
}

fn compute_github_review_decision(reviews: &[serde_json::Value]) -> Option<&'static str> {
    let mut latest_by_user: BTreeMap<String, &'static str> = BTreeMap::new();
    let mut saw_valid_review_state = false;

    for (idx, rv) in reviews.iter().enumerate() {
        // Guard against naive prefix-matching mocks returning PR objects instead of reviews.
        if rv.get("head").is_some() && rv.get("base").is_some() {
            return None;
        }
        let Some(state_raw) = rv.get("state").and_then(|v| v.as_str()) else {
            continue;
        };
        let state_up = state_raw.to_ascii_uppercase();
        let reviewer = rv
            .get("user")
            .and_then(|u| u.get("login"))
            .and_then(|l| l.as_str())
            .map(String::from)
            .unwrap_or_else(|| format!("__anon_{idx}"));

        match state_up.as_str() {
            "APPROVED" => {
                saw_valid_review_state = true;
                latest_by_user.insert(reviewer, "APPROVED");
            }
            "CHANGES_REQUESTED" => {
                saw_valid_review_state = true;
                latest_by_user.insert(reviewer, "CHANGES_REQUESTED");
            }
            "DISMISSED" => {
                saw_valid_review_state = true;
                latest_by_user.remove(&reviewer);
            }
            "COMMENTED" | "PENDING" => {
                saw_valid_review_state = true;
            }
            _ => {}
        }
    }

    if !reviews.is_empty() && !saw_valid_review_state {
        return None;
    }
    if latest_by_user.values().any(|&s| s == "CHANGES_REQUESTED") {
        Some("CHANGES_REQUESTED")
    } else if latest_by_user.values().any(|&s| s == "APPROVED") {
        Some("APPROVED")
    } else {
        Some("REVIEW_REQUIRED")
    }
}

fn fetch_github_review_decision(
    base: &str,
    slug: &str,
    pr_number: u64,
    token: Option<&str>,
) -> Option<&'static str> {
    if pr_number == 0 {
        return None;
    }
    let path = format!("/repos/{slug}/pulls/{pr_number}/reviews?per_page=100");
    let resp =
        forge_http_exchange(StackForgeProvider::GitHub, base, "GET", &path, token, None).ok()?;
    if resp.status != 200 {
        return None;
    }
    let reviews: Vec<serde_json::Value> = serde_json::from_str(&resp.body).ok()?;
    compute_github_review_decision(&reviews)
}

fn compute_github_check_runs_status(runs: &[serde_json::Value]) -> &'static str {
    if runs.is_empty() {
        return "none";
    }
    let mut has_failure = false;
    let mut has_pending = false;
    let mut has_success = false;
    for run in runs {
        let status = run
            .get("status")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if status != "completed" {
            has_pending = true;
            continue;
        }
        let conclusion = run
            .get("conclusion")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        match conclusion.as_str() {
            "failure" | "timed_out" | "cancelled" | "action_required" => has_failure = true,
            "success" | "neutral" | "skipped" => has_success = true,
            _ => has_pending = true,
        }
    }
    if has_failure {
        "failure"
    } else if has_pending {
        "pending"
    } else if has_success {
        "success"
    } else {
        "none"
    }
}

fn fetch_github_check_runs_status(
    base: &str,
    slug: &str,
    head_sha: &str,
    token: Option<&str>,
) -> Option<&'static str> {
    let sha = head_sha.trim();
    if sha.is_empty() {
        return None;
    }
    let path = format!("/repos/{slug}/commits/{sha}/check-runs?per_page=100");
    let resp =
        forge_http_exchange(StackForgeProvider::GitHub, base, "GET", &path, token, None).ok()?;
    if resp.status != 200 {
        return None;
    }
    let val: serde_json::Value = serde_json::from_str(&resp.body).ok()?;
    let runs = val.get("check_runs").and_then(|v| v.as_array())?;
    Some(compute_github_check_runs_status(runs))
}

/// Query live PR/MR numbers, states, review verdicts, and CI status for `arks sl --live`.
pub fn fetch_live_pr_badges(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    token: Option<&str>,
) -> Result<Vec<LivePrBadge>, String> {
    fetch_live_pr_badges_inner(provider, api_base, repo_slug, token, true)
}

fn fetch_live_pr_badges_inner(
    provider: StackForgeProvider,
    api_base: &str,
    repo_slug: &str,
    token: Option<&str>,
    include_github_subqueries: bool,
) -> Result<Vec<LivePrBadge>, String> {
    let base = normalize_base(api_base);
    match provider {
        StackForgeProvider::ArksServe => {
            let resp = arks_serve_kinetic_exchange(&base, repo_slug, "GET", "badges", token, None)?;
            if resp.status != 200 {
                return Err(format!(
                    "arks serve badges failed (HTTP {}): {}",
                    resp.status, resp.body
                ));
            }
            let val: serde_json::Value = serde_json::from_str(&resp.body)
                .map_err(|e| format!("invalid badges JSON: {e}"))?;
            serde_json::from_value(
                val.get("badges")
                    .cloned()
                    .unwrap_or_else(|| serde_json::Value::Array(Vec::new())),
            )
            .map_err(|e| format!("decode badges: {e}"))
        }
        StackForgeProvider::GitHub => {
            let slug = repo_slug.trim().trim_matches('/');
            let prs = list_github_pulls(&base, slug, token)?;
            let mut out = Vec::with_capacity(prs.len());
            for pr in prs {
                let branch = pr
                    .get("head")
                    .and_then(|h| h.get("ref"))
                    .and_then(|r| r.as_str())
                    .unwrap_or("")
                    .to_string();
                let head_sha = pr
                    .get("head")
                    .and_then(|h| h.get("sha"))
                    .and_then(|s| s.as_str())
                    .unwrap_or("");
                let base_branch = pr
                    .get("base")
                    .and_then(|b| b.get("ref"))
                    .and_then(|r| r.as_str())
                    .unwrap_or("")
                    .to_string();
                let pr_state = github_pr_effective_state(&pr);
                let pr_number = pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0);

                let review_state = match pr
                    .get("review_decision")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(rd) => rd.to_ascii_lowercase(),
                    None if include_github_subqueries => {
                        fetch_github_review_decision(&base, slug, pr_number, token)
                            .map(str::to_ascii_lowercase)
                            .unwrap_or_else(|| "pending".to_string())
                    }
                    None => "pending".to_string(),
                };

                let ci_status = match pr
                    .get("ci_status")
                    .and_then(|v| v.as_str())
                    .filter(|s| !s.trim().is_empty())
                {
                    Some(ci) => ci.to_ascii_lowercase(),
                    None if include_github_subqueries => {
                        fetch_github_check_runs_status(&base, slug, head_sha, token)
                            .unwrap_or("none")
                            .to_string()
                    }
                    None => "none".to_string(),
                };

                out.push(LivePrBadge {
                    change_uid: extract_uid_from_stack_branch(&branch).unwrap_or_default(),
                    branch,
                    pr_number,
                    pr_state,
                    base_branch,
                    review_state,
                    ci_status,
                    stack_id: None,
                });
            }
            Ok(out)
        }
        StackForgeProvider::GitLab => {
            let proj = url_encode_project_path(repo_slug);
            let mrs = list_gitlab_mrs(&base, &proj, token)?;
            let mut out = Vec::with_capacity(mrs.len());
            for mr in mrs {
                let branch = mr
                    .get("source_branch")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let base_branch = mr
                    .get("target_branch")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .to_string();
                let pr_state = gitlab_mr_normalized_state(&mr);
                out.push(LivePrBadge {
                    change_uid: extract_uid_from_stack_branch(&branch).unwrap_or_default(),
                    branch,
                    pr_number: mr.get("iid").and_then(|v| v.as_u64()).unwrap_or(0),
                    pr_state,
                    base_branch,
                    review_state: mr
                        .get("detailed_merge_status")
                        .and_then(|v| v.as_str())
                        .unwrap_or("pending")
                        .to_ascii_lowercase(),
                    ci_status: mr
                        .get("head_pipeline")
                        .and_then(|p| p.get("status"))
                        .and_then(|v| v.as_str())
                        .unwrap_or("none")
                        .to_ascii_lowercase(),
                    stack_id: None,
                });
            }
            Ok(out)
        }
    }
}

fn extract_uid_from_stack_branch(branch: &str) -> Option<String> {
    branch
        .strip_prefix("arks/stack/")
        .map(|s| s.strip_prefix("k-").unwrap_or(s).to_ascii_lowercase())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http_min::{read_http_request, write_http_response};
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};
    use std::thread;

    #[test]
    fn stack_table_upsert_is_idempotent() {
        let items = vec![
            SubmittedStackItem {
                change_uid: "0123456789abcdef".into(),
                commit_oid: "aaaa".into(),
                branch: "arks/stack/01234567".into(),
                base_branch: "main".into(),
                pr_number: 10,
                state: "open".into(),
                title: "Part 1".into(),
                url: String::new(),
            },
            SubmittedStackItem {
                change_uid: "fedcba9876543210".into(),
                commit_oid: "bbbb".into(),
                branch: "arks/stack/fedcba98".into(),
                base_branch: "arks/stack/01234567".into(),
                pr_number: 11,
                state: "open".into(),
                title: "Part 2".into(),
                url: String::new(),
            },
        ];
        let t1 = render_stack_table("main", &items, 0);
        let body1 = upsert_stack_table_in_body("Initial description", &t1);
        assert!(body1.contains("Initial description"));
        assert!(body1.contains("#10 [`k-01234567`]"));
        assert!(body1.contains("<- **current**"));

        let body2 = upsert_stack_table_in_body(&body1, &t1);
        assert_eq!(body1, body2, "table upsert must be strictly idempotent");
    }

    #[test]
    fn mock_github_and_gitlab_cascading_stack_submit_and_retarget() {
        // Spawn a dual-protocol loopback mock forge speaking both GitHub REST v3 and GitLab REST v4.
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock forge");
        let addr = listener.local_addr().expect("local addr");
        let gh_prs: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let gl_mrs: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let gh_srv = gh_prs.clone();
        let gl_srv = gl_mrs.clone();

        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let Ok(req) = read_http_request(&mut stream) else {
                    continue;
                };
                let body_str = String::from_utf8_lossy(&req.body).into_owned();
                let parsed: serde_json::Value = serde_json::from_str(&body_str).unwrap_or_default();

                // GitHub endpoints
                if req.path.starts_with("/repos/acme/demo/pulls") {
                    let mut list = gh_srv.lock().expect("lock gh");
                    if req.method == "GET" {
                        let out = serde_json::to_string(&*list).unwrap_or_default();
                        let _ = write_http_response(
                            &mut stream,
                            200,
                            "OK",
                            "application/json",
                            out.as_bytes(),
                        );
                    } else if req.method == "POST" {
                        let num = (list.len() as u64) + 1;
                        let pr = serde_json::json!({
                            "number": num,
                            "title": parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                            "body": parsed.get("body").and_then(|v| v.as_str()).unwrap_or(""),
                            "head": { "ref": parsed.get("head").and_then(|v| v.as_str()).unwrap_or("") },
                            "base": { "ref": parsed.get("base").and_then(|v| v.as_str()).unwrap_or("") },
                            "state": "open",
                            "merged_at": serde_json::Value::Null,
                            "html_url": format!("http://{addr}/acme/demo/pull/{num}")
                        });
                        list.push(pr.clone());
                        let out = serde_json::to_string(&pr).unwrap_or_default();
                        let _ = write_http_response(
                            &mut stream,
                            201,
                            "Created",
                            "application/json",
                            out.as_bytes(),
                        );
                    } else if req.method == "PATCH" {
                        let num: u64 = req
                            .path
                            .rsplit('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        if let Some(pr) = list
                            .iter_mut()
                            .find(|p| p.get("number").and_then(|v| v.as_u64()) == Some(num))
                        {
                            if let Some(b) = parsed.get("base").and_then(|v| v.as_str()) {
                                pr["base"]["ref"] = serde_json::json!(b);
                            }
                            if let Some(body) = parsed.get("body").and_then(|v| v.as_str()) {
                                pr["body"] = serde_json::json!(body);
                            }
                            if let Some(t) = parsed.get("title").and_then(|v| v.as_str()) {
                                pr["title"] = serde_json::json!(t);
                            }
                            let out = serde_json::to_string(pr).unwrap_or_default();
                            let _ = write_http_response(
                                &mut stream,
                                200,
                                "OK",
                                "application/json",
                                out.as_bytes(),
                            );
                        }
                    }
                    continue;
                }

                // GitLab endpoints
                if req
                    .path
                    .starts_with("/api/v4/projects/acme%2Fdemo/merge_requests")
                {
                    let mut list = gl_srv.lock().expect("lock gl");
                    if req.method == "GET" {
                        let out = serde_json::to_string(&*list).unwrap_or_default();
                        let _ = write_http_response(
                            &mut stream,
                            200,
                            "OK",
                            "application/json",
                            out.as_bytes(),
                        );
                    } else if req.method == "POST" {
                        let iid = (list.len() as u64) + 1;
                        let mr = serde_json::json!({
                            "iid": iid,
                            "title": parsed.get("title").and_then(|v| v.as_str()).unwrap_or(""),
                            "description": parsed.get("description").and_then(|v| v.as_str()).unwrap_or(""),
                            "source_branch": parsed.get("source_branch").and_then(|v| v.as_str()).unwrap_or(""),
                            "target_branch": parsed.get("target_branch").and_then(|v| v.as_str()).unwrap_or(""),
                            "state": "opened",
                            "web_url": format!("http://{addr}/acme/demo/-/merge_requests/{iid}")
                        });
                        list.push(mr.clone());
                        let out = serde_json::to_string(&mr).unwrap_or_default();
                        let _ = write_http_response(
                            &mut stream,
                            201,
                            "Created",
                            "application/json",
                            out.as_bytes(),
                        );
                    } else if req.method == "PUT" {
                        let iid: u64 = req
                            .path
                            .rsplit('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        if let Some(mr) = list
                            .iter_mut()
                            .find(|m| m.get("iid").and_then(|v| v.as_u64()) == Some(iid))
                        {
                            if let Some(tb) = parsed.get("target_branch").and_then(|v| v.as_str()) {
                                mr["target_branch"] = serde_json::json!(tb);
                            }
                            if let Some(desc) = parsed.get("description").and_then(|v| v.as_str()) {
                                mr["description"] = serde_json::json!(desc);
                            }
                            let out = serde_json::to_string(mr).unwrap_or_default();
                            let _ = write_http_response(
                                &mut stream,
                                200,
                                "OK",
                                "application/json",
                                out.as_bytes(),
                            );
                        }
                    }
                }
            }
        });

        let api_base = format!("http://{addr}");
        let specs = vec![
            StackCommitSpec {
                change_uid: "1111aaaa2222bbbb".into(),
                commit_oid: "0000000000000000000000000000000000000001".into(),
                branch: "arks/stack/1111aaaa".into(),
                title: "Layer 1".into(),
                body: "First layer".into(),
            },
            StackCommitSpec {
                change_uid: "3333cccc4444dddd".into(),
                commit_oid: "0000000000000000000000000000000000000002".into(),
                branch: "arks/stack/3333cccc".into(),
                title: "Layer 2".into(),
                body: "Second layer".into(),
            },
        ];

        // 1. GitHub submit -> cascading bases + synchronized stack table.
        let gh_out = submit_stack(
            StackForgeProvider::GitHub,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gh submit");
        assert_eq!(gh_out.items.len(), 2);
        assert_eq!(gh_out.items[0].base_branch, "main");
        assert_eq!(gh_out.items[1].base_branch, "arks/stack/1111aaaa");

        // Simulate merging PR #1 on GitHub, then run sync -> PR #2 auto-retargets to `main`!
        {
            let mut list = gh_prs.lock().expect("lock gh");
            assert!(
                list[1]["body"]
                    .as_str()
                    .unwrap_or("")
                    .contains("arks-stack-table-start")
            );
            list[0]["state"] = serde_json::json!("closed");
            list[0]["merged_at"] = serde_json::json!("2026-11-29T17:30:00Z");
        }
        let gh_sync = sync_stack_with_forge(
            StackForgeProvider::GitHub,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gh sync");
        assert_eq!(gh_sync.merged_change_uids, vec!["1111aaaa2222bbbb"]);
        assert_eq!(gh_sync.retargeted_prs, vec![(2, "main".to_string())]);
        assert_eq!(
            gh_prs.lock().expect("lock")[1]["base"]["ref"].as_str(),
            Some("main")
        );

        // 2. GitLab submit -> cascading target_branch + auto-retarget on merge.
        let gl_out = submit_stack(
            StackForgeProvider::GitLab,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gl submit");
        assert_eq!(gl_out.items[0].base_branch, "main");
        assert_eq!(gl_out.items[1].base_branch, "arks/stack/1111aaaa");
        {
            let mut list = gl_mrs.lock().expect("lock gl");
            list[0]["state"] = serde_json::json!("merged");
        }
        let gl_sync = sync_stack_with_forge(
            StackForgeProvider::GitLab,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gl sync");
        assert_eq!(gl_sync.merged_change_uids, vec!["1111aaaa2222bbbb"]);
        assert_eq!(gl_sync.retargeted_prs, vec![(2, "main".to_string())]);
        assert_eq!(
            gl_mrs.lock().expect("lock")[1]["target_branch"].as_str(),
            Some("main")
        );
    }

    fn write_http_response_with_headers(
        stream: &mut impl Write,
        status: u16,
        reason: &str,
        extra_headers: &[(&str, &str)],
        body: &[u8],
    ) {
        let mut head = format!(
            "HTTP/1.1 {status} {reason}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n",
            body.len()
        );
        for (k, v) in extra_headers {
            head.push_str(&format!("{k}: {v}\r\n"));
        }
        head.push_str("\r\n");
        let _ = stream.write_all(head.as_bytes());
        let _ = stream.write_all(body);
        let _ = stream.flush();
    }

    #[test]
    fn derive_forge_endpoint_parses_github_gitlab_ssh_and_arks_serve() {
        // GitHub HTTPS, SCP-style SSH, and ssh:// URLs -> https://api.github.com + owner/repo.
        assert_eq!(
            derive_forge_endpoint_from_remote(
                "https://github.com/owner/repo.git",
                None,
                None,
                None,
            )
            .expect("gh https"),
            (
                StackForgeProvider::GitHub,
                "https://api.github.com".to_string(),
                "owner/repo".to_string(),
            )
        );
        assert_eq!(
            derive_forge_endpoint_from_remote("git@github.com:owner/repo.git", None, None, None)
                .expect("gh scp"),
            (
                StackForgeProvider::GitHub,
                "https://api.github.com".to_string(),
                "owner/repo".to_string(),
            )
        );
        assert_eq!(
            derive_forge_endpoint_from_remote(
                "ssh://git@github.com:22/owner/repo.git",
                None,
                None,
                None,
            )
            .expect("gh ssh url"),
            (
                StackForgeProvider::GitHub,
                "https://api.github.com".to_string(),
                "owner/repo".to_string(),
            )
        );

        // GitLab nested subgroups over HTTPS and SSH -> https://gitlab.com + full subgroup path.
        assert_eq!(
            derive_forge_endpoint_from_remote(
                "https://gitlab.com/group/sub/repo.git",
                None,
                None,
                None,
            )
            .expect("gl https subgroup"),
            (
                StackForgeProvider::GitLab,
                "https://gitlab.com".to_string(),
                "group/sub/repo".to_string(),
            )
        );
        assert_eq!(
            derive_forge_endpoint_from_remote(
                "git@gitlab.com:group/sub/deep/repo.git",
                None,
                None,
                None,
            )
            .expect("gl scp subgroup"),
            (
                StackForgeProvider::GitLab,
                "https://gitlab.com".to_string(),
                "group/sub/deep/repo".to_string(),
            )
        );
        assert_eq!(
            url_encode_project_path("group/sub/repo"),
            "group%2Fsub%2Frepo"
        );

        // Local/custom arks serve HTTP origins preserve origin cleanly for g46/g47 compatibility.
        assert_eq!(
            derive_forge_endpoint_from_remote("http://127.0.0.1:8080/repo.git", None, None, None)
                .expect("arks serve with .git"),
            (
                StackForgeProvider::ArksServe,
                "http://127.0.0.1:8080".to_string(),
                "repo".to_string(),
            )
        );
        assert_eq!(
            derive_forge_endpoint_from_remote("http://127.0.0.1:8080", None, None, None)
                .expect("arks serve bare origin"),
            (
                StackForgeProvider::ArksServe,
                "http://127.0.0.1:8080".to_string(),
                "local/repo".to_string(),
            )
        );

        // Explicit api_base_override & slug_override take precedence cleanly.
        assert_eq!(
            derive_forge_endpoint_from_remote(
                "git@github.com:owner/repo.git",
                None,
                Some("http://127.0.0.1:9999/"),
                Some("custom/slug"),
            )
            .expect("overrides"),
            (
                StackForgeProvider::GitHub,
                "http://127.0.0.1:9999".to_string(),
                "custom/slug".to_string(),
            )
        );
    }

    #[test]
    fn github_headers_pagination_reviews_and_check_runs() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind gh mock");
        let addr = listener.local_addr().expect("local addr");
        type CapturedHeaders = Arc<Mutex<Vec<Vec<(String, String)>>>>;
        let seen_headers: CapturedHeaders = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = seen_headers.clone();

        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let Ok(req) = read_http_request(&mut stream) else {
                    continue;
                };
                seen_srv
                    .lock()
                    .expect("lock hdrs")
                    .push(req.headers.clone());

                if req.method == "GET" && req.path.starts_with("/repos/acme/demo/pulls?") {
                    if req.path.contains("page=2") {
                        let page2 = serde_json::json!([
                            {
                                "number": 2,
                                "state": "open",
                                "merged_at": serde_json::Value::Null,
                                "head": { "ref": "arks/stack/2222bbbb", "sha": "sha_pr2" },
                                "base": { "ref": "arks/stack/1111aaaa" }
                            },
                            {
                                "number": 3,
                                "state": "open",
                                "merged_at": serde_json::Value::Null,
                                "head": { "ref": "arks/stack/3333cccc", "sha": "sha_pr3_404" },
                                "base": { "ref": "arks/stack/2222bbbb" }
                            }
                        ]);
                        let body = serde_json::to_vec(&page2).expect("json");
                        write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                    } else {
                        let page1 = serde_json::json!([
                            {
                                "number": 1,
                                "state": "open",
                                "merged_at": serde_json::Value::Null,
                                "head": { "ref": "arks/stack/1111aaaa", "sha": "sha_pr1" },
                                "base": { "ref": "main" }
                            }
                        ]);
                        let next_link = format!(
                            "<http://{addr}/repos/acme/demo/pulls?state=all&per_page=100&page=2>; rel=\"next\""
                        );
                        let body = serde_json::to_vec(&page1).expect("json");
                        write_http_response_with_headers(
                            &mut stream,
                            200,
                            "OK",
                            &[("Link", &next_link)],
                            &body,
                        );
                    }
                } else if req.path.starts_with("/repos/acme/demo/pulls/1/reviews") {
                    // Reviewer approved after an earlier comment.
                    let reviews = serde_json::json!([
                        { "user": { "login": "alice" }, "state": "COMMENTED" },
                        { "user": { "login": "alice" }, "state": "APPROVED" }
                    ]);
                    let body = serde_json::to_vec(&reviews).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                } else if req.path.starts_with("/repos/acme/demo/pulls/2/reviews") {
                    // One approval and one changes_requested => changes_requested wins.
                    let reviews = serde_json::json!([
                        { "user": { "login": "alice" }, "state": "APPROVED" },
                        { "user": { "login": "bob" }, "state": "CHANGES_REQUESTED" }
                    ]);
                    let body = serde_json::to_vec(&reviews).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                } else if req.path.starts_with("/repos/acme/demo/pulls/3/reviews") {
                    // Empty reviews array => review_required.
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], b"[]");
                } else if req
                    .path
                    .starts_with("/repos/acme/demo/commits/sha_pr1/check-runs")
                {
                    let checks = serde_json::json!({
                        "total_count": 2,
                        "check_runs": [
                            { "name": "test", "status": "completed", "conclusion": "success" },
                            { "name": "lint", "status": "completed", "conclusion": "skipped" }
                        ]
                    });
                    let body = serde_json::to_vec(&checks).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                } else if req
                    .path
                    .starts_with("/repos/acme/demo/commits/sha_pr2/check-runs")
                {
                    let checks = serde_json::json!({
                        "total_count": 2,
                        "check_runs": [
                            { "name": "test", "status": "completed", "conclusion": "success" },
                            { "name": "clippy", "status": "completed", "conclusion": "failure" }
                        ]
                    });
                    let body = serde_json::to_vec(&checks).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                } else {
                    // PR #3 check-runs returns 404 to test graceful fallback!
                    write_http_response_with_headers(
                        &mut stream,
                        404,
                        "Not Found",
                        &[],
                        br#"{"message":"Not Found"}"#,
                    );
                }
            }
        });

        let api_base = format!("http://{addr}");
        let badges = fetch_live_pr_badges(
            StackForgeProvider::GitHub,
            &api_base,
            "acme/demo",
            Some("ghp_test"),
        )
        .expect("fetch badges across pages");

        assert_eq!(badges.len(), 3, "must aggregate page=1 and page=2 PRs");
        assert_eq!(badges[0].pr_number, 1);
        assert_eq!(badges[0].review_state, "approved");
        assert_eq!(badges[0].ci_status, "success");

        assert_eq!(badges[1].pr_number, 2);
        assert_eq!(badges[1].review_state, "changes_requested");
        assert_eq!(badges[1].ci_status, "failure");

        assert_eq!(badges[2].pr_number, 3);
        assert_eq!(badges[2].review_state, "review_required");
        assert_eq!(badges[2].ci_status, "none");

        // Verify GitHub REST v3 required headers were sent on every request.
        let captured = seen_headers.lock().expect("lock hdrs");
        assert!(!captured.is_empty());
        for req_hdrs in captured.iter() {
            let get_hdr = |name: &str| {
                req_hdrs
                    .iter()
                    .find(|(k, _)| k.eq_ignore_ascii_case(name))
                    .map(|(_, v)| v.as_str())
            };
            assert_eq!(get_hdr("Accept"), Some("application/vnd.github+json"));
            assert_eq!(get_hdr("X-GitHub-Api-Version"), Some("2022-11-28"));
            assert_eq!(get_hdr("User-Agent"), Some("arks/2.0"));
            assert_eq!(get_hdr("Authorization"), Some("Bearer ghp_test"));
        }
    }

    #[test]
    fn gitlab_subgroup_pagination_via_x_next_page() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind gl mock");
        let addr = listener.local_addr().expect("local addr");

        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let Ok(req) = read_http_request(&mut stream) else {
                    continue;
                };
                assert!(
                    req.path
                        .starts_with("/api/v4/projects/group%2Fsub%2Frepo/merge_requests"),
                    "unexpected GitLab subgroup path: {}",
                    req.path
                );
                if req.path.contains("page=2") {
                    let page2 = serde_json::json!([
                        {
                            "iid": 2,
                            "state": "opened",
                            "source_branch": "arks/stack/2222bbbb",
                            "target_branch": "arks/stack/1111aaaa",
                            "detailed_merge_status": "mergeable",
                            "head_pipeline": { "status": "running" }
                        }
                    ]);
                    let body = serde_json::to_vec(&page2).expect("json");
                    write_http_response_with_headers(
                        &mut stream,
                        200,
                        "OK",
                        &[("X-Next-Page", "")],
                        &body,
                    );
                } else {
                    let page1 = serde_json::json!([
                        {
                            "iid": 1,
                            "state": "merged",
                            "source_branch": "arks/stack/1111aaaa",
                            "target_branch": "main",
                            "detailed_merge_status": "not_open",
                            "head_pipeline": { "status": "success" }
                        }
                    ]);
                    let body = serde_json::to_vec(&page1).expect("json");
                    write_http_response_with_headers(
                        &mut stream,
                        200,
                        "OK",
                        &[("X-Next-Page", "2")],
                        &body,
                    );
                }
            }
        });

        let api_base = format!("http://{addr}");
        let badges = fetch_live_pr_badges(
            StackForgeProvider::GitLab,
            &api_base,
            "group/sub/repo",
            Some("glpat_test"),
        )
        .expect("gitlab subgroup badges");
        assert_eq!(badges.len(), 2);
        assert_eq!(badges[0].pr_number, 1);
        assert_eq!(badges[0].pr_state, "merged");
        assert_eq!(badges[1].pr_number, 2);
        assert_eq!(badges[1].pr_state, "open");
        assert_eq!(badges[1].ci_status, "running");
    }

    #[test]
    fn submit_preserves_remote_body_and_skips_closed_or_merged_prs() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind mock");
        let addr = listener.local_addr().expect("local addr");

        let gh_prs = Arc::new(Mutex::new(vec![
            serde_json::json!({
                "number": 10,
                "title": "Merged bottom",
                "body": "Merged prose",
                "head": { "ref": "arks/stack/1111aaaa" },
                "base": { "ref": "main" },
                "state": "closed",
                "merged_at": "2026-11-29T12:00:00Z",
                "html_url": format!("http://{addr}/acme/demo/pull/10")
            }),
            serde_json::json!({
                "number": 11,
                "title": "Closed middle",
                "body": "Closed prose",
                "head": { "ref": "arks/stack/2222bbbb" },
                "base": { "ref": "arks/stack/1111aaaa" },
                "state": "closed",
                "merged_at": serde_json::Value::Null,
                "html_url": format!("http://{addr}/acme/demo/pull/11")
            }),
            serde_json::json!({
                "number": 12,
                "title": "Open top",
                "body": "Hand-edited reviewer notes\n\n<!-- arks-stack-table-start -->\nold table\n<!-- arks-stack-table-end -->\n\n- [x] QA checklist",
                "head": { "ref": "arks/stack/3333cccc" },
                "base": { "ref": "arks/stack/2222bbbb" },
                "state": "open",
                "merged_at": serde_json::Value::Null,
                "html_url": format!("http://{addr}/acme/demo/pull/12")
            }),
        ]));
        let patched_nums: Arc<Mutex<Vec<u64>>> = Arc::new(Mutex::new(Vec::new()));

        let gh_srv = gh_prs.clone();
        let patched_srv = patched_nums.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let Ok(req) = read_http_request(&mut stream) else {
                    continue;
                };
                let body_str = String::from_utf8_lossy(&req.body).into_owned();
                let parsed: serde_json::Value = serde_json::from_str(&body_str).unwrap_or_default();
                let mut list = gh_srv.lock().expect("lock prs");
                if req.method == "GET" && req.path.starts_with("/repos/acme/demo/pulls") {
                    let out = serde_json::to_vec(&*list).expect("json");
                    write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
                } else if req.method == "PATCH" && req.path.starts_with("/repos/acme/demo/pulls/") {
                    let num: u64 = req
                        .path
                        .rsplit('/')
                        .next()
                        .and_then(|s| s.parse().ok())
                        .unwrap_or(0);
                    patched_srv.lock().expect("lock patched").push(num);
                    if let Some(pr) = list
                        .iter_mut()
                        .find(|p| p.get("number").and_then(|v| v.as_u64()) == Some(num))
                    {
                        if let Some(b) = parsed.get("base").and_then(|v| v.as_str()) {
                            pr["base"]["ref"] = serde_json::json!(b);
                        }
                        if let Some(body) = parsed.get("body").and_then(|v| v.as_str()) {
                            pr["body"] = serde_json::json!(body);
                        }
                        if let Some(t) = parsed.get("title").and_then(|v| v.as_str()) {
                            pr["title"] = serde_json::json!(t);
                        }
                        let out = serde_json::to_vec(pr).expect("json");
                        write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
                    }
                }
            }
        });

        let api_base = format!("http://{addr}");
        let specs = vec![
            StackCommitSpec {
                change_uid: "1111aaaa2222bbbb".into(),
                commit_oid: "0000000000000000000000000000000000000001".into(),
                branch: "arks/stack/1111aaaa".into(),
                title: "Merged bottom".into(),
                body: "Local commit body 1".into(),
            },
            StackCommitSpec {
                change_uid: "2222bbbb3333cccc".into(),
                commit_oid: "0000000000000000000000000000000000000002".into(),
                branch: "arks/stack/2222bbbb".into(),
                title: "Closed middle".into(),
                body: "Local commit body 2".into(),
            },
            StackCommitSpec {
                change_uid: "3333cccc4444dddd".into(),
                commit_oid: "0000000000000000000000000000000000000003".into(),
                branch: "arks/stack/3333cccc".into(),
                title: "Open top updated".into(),
                body: "Local commit body that MUST NOT clobber remote prose".into(),
            },
        ];

        let outcome = submit_stack(
            StackForgeProvider::GitHub,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("submit succeeds without patching closed/merged PRs");
        assert_eq!(outcome.items.len(), 3);

        let patched = patched_nums.lock().expect("lock patched");
        assert!(
            !patched.contains(&10),
            "merged PR #10 must NEVER be PATCHed: {patched:?}"
        );
        assert!(
            !patched.contains(&11),
            "closed PR #11 must NEVER be PATCHed: {patched:?}"
        );
        assert!(
            patched.contains(&12),
            "open PR #12 must be updated: {patched:?}"
        );

        let prs = gh_prs.lock().expect("lock prs");
        assert_eq!(
            outcome.items[2].base_branch, "main",
            "open PR #12 must NOT chain onto closed unmerged PR #11"
        );
        assert_eq!(
            prs[2]["base"]["ref"].as_str(),
            Some("main"),
            "open PR #12 remote base must be retargeted to main past closed PR #11"
        );
        let open_body = prs[2]["body"].as_str().expect("open PR body");
        assert!(
            open_body.contains("Hand-edited reviewer notes"),
            "prefix prose outside stack table must be preserved:\n{open_body}"
        );
        assert!(
            open_body.contains("- [x] QA checklist"),
            "suffix prose outside stack table must be preserved:\n{open_body}"
        );
        assert!(
            !open_body.contains("Local commit body that MUST NOT clobber remote prose"),
            "local commit body must not clobber existing remote PR body:\n{open_body}"
        );
        assert!(
            open_body.contains("#12 [`k-3333cccc`]"),
            "updated stack table must be rendered:\n{open_body}"
        );
    }

    #[test]
    fn render_stack_table_handles_multibyte_utf8_change_uid_safely() {
        let items = vec![SubmittedStackItem {
            change_uid: "αβγδεζηθικλ".into(),
            commit_oid: "aaaa".into(),
            branch: "arks/stack/utf8".into(),
            base_branch: "main".into(),
            pr_number: 7,
            state: "open".into(),
            title: "Unicode UID".into(),
            url: String::new(),
        }];
        let table = render_stack_table("main", &items, 0);
        assert!(
            table.contains("[`k-αβγδεζηθ`]"),
            "must take 8 UTF-8 chars without panicking:\n{table}"
        );
    }

    #[test]
    fn arks_serve_kinetic_url_and_multi_repo_routing_with_404_fallback() {
        assert_eq!(
            arks_serve_kinetic_url("http://127.0.0.1:8080/", "", "stacks"),
            "http://127.0.0.1:8080/api/v1/kinetic/stacks"
        );
        assert_eq!(
            arks_serve_kinetic_url("http://127.0.0.1:8080", "local/repo", "/badges"),
            "http://127.0.0.1:8080/api/v1/kinetic/badges"
        );
        assert_eq!(
            arks_serve_kinetic_url("http://127.0.0.1:8080", "acme/alpha.git", "stacks"),
            "http://127.0.0.1:8080/api/v1/repos/acme/alpha/kinetic/stacks"
        );
        assert_eq!(
            arks_serve_kinetic_url("http://127.0.0.1:8080", "alpha.git", "badges"),
            "http://127.0.0.1:8080/alpha/api/v1/kinetic/badges"
        );

        // Mock server exercising:
        // 1. Multi-repo `owner/repo` -> `/api/v1/repos/acme/alpha/kinetic/{stacks,badges}`
        // 2. Multi-repo single-segment -> `/beta/api/v1/kinetic/{stacks,badges}`
        // 3. Single-repo fallback when `/legacy/api/v1/kinetic/*` returns 404 -> `/api/v1/kinetic/*`
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind arks serve mock");
        let addr = listener.local_addr().expect("local addr");
        let seen_paths: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let seen_srv = seen_paths.clone();

        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let Ok(req) = read_http_request(&mut stream) else {
                    continue;
                };
                seen_srv.lock().expect("lock paths").push(req.path.clone());

                let stack_ok = serde_json::json!({
                    "stack": {
                        "id": 42,
                        "items": [{
                            "change_uid": "1111aaaa2222bbbb",
                            "commit_oid": "0000000000000000000000000000000000000001",
                            "branch": "arks/stack/1111aaaa",
                            "base_branch": "main",
                            "pr_number": 1,
                            "state": "open",
                            "title": "Layer 1"
                        }]
                    }
                });
                let badges_ok = serde_json::json!({
                    "badges": [{
                        "change_uid": "1111aaaa2222bbbb",
                        "branch": "arks/stack/1111aaaa",
                        "pr_number": 1,
                        "pr_state": "open",
                        "base_branch": "main",
                        "review_state": "approved",
                        "ci_status": "success",
                        "stack_id": 42
                    }]
                });

                match (req.method.as_str(), req.path.as_str()) {
                    (
                        "POST",
                        "/api/v1/repos/acme/alpha/kinetic/stacks"
                        | "/beta/api/v1/kinetic/stacks"
                        | "/api/v1/kinetic/stacks",
                    ) => {
                        let body = serde_json::to_vec(&stack_ok).expect("json");
                        write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                    }
                    (
                        "GET",
                        "/api/v1/repos/acme/alpha/kinetic/badges"
                        | "/beta/api/v1/kinetic/badges"
                        | "/api/v1/kinetic/badges",
                    ) => {
                        let body = serde_json::to_vec(&badges_ok).expect("json");
                        write_http_response_with_headers(&mut stream, 200, "OK", &[], &body);
                    }
                    _ => {
                        write_http_response_with_headers(
                            &mut stream,
                            404,
                            "Not Found",
                            &[],
                            br#"{"error":"not found"}"#,
                        );
                    }
                }
            }
        });

        let api_base = format!("http://{addr}");
        let specs = vec![StackCommitSpec {
            change_uid: "1111aaaa2222bbbb".into(),
            commit_oid: "0000000000000000000000000000000000000001".into(),
            branch: "arks/stack/1111aaaa".into(),
            title: "Layer 1".into(),
            body: "Body 1".into(),
        }];

        // 1. Two-segment owner/repo routes directly to `/api/v1/repos/{owner}/{repo}/kinetic/*`.
        let out_owner = submit_stack(
            StackForgeProvider::ArksServe,
            &api_base,
            "acme/alpha",
            "main",
            None,
            &specs,
        )
        .expect("owner/repo submit");
        assert_eq!(out_owner.stack_id, Some(42));
        let badges_owner =
            fetch_live_pr_badges(StackForgeProvider::ArksServe, &api_base, "acme/alpha", None)
                .expect("owner/repo badges");
        assert_eq!(badges_owner.len(), 1);

        // 2. Single-segment repo routes to `/{repo}/api/v1/kinetic/*`.
        let out_single = submit_stack(
            StackForgeProvider::ArksServe,
            &api_base,
            "beta",
            "main",
            None,
            &specs,
        )
        .expect("single-segment submit");
        assert_eq!(out_single.stack_id, Some(42));
        let badges_single =
            fetch_live_pr_badges(StackForgeProvider::ArksServe, &api_base, "beta", None)
                .expect("single-segment badges");
        assert_eq!(badges_single.len(), 1);

        // 3. Unrecognized repo prefix gets 404 and falls back to `/api/v1/kinetic/*`.
        let out_fallback = submit_stack(
            StackForgeProvider::ArksServe,
            &api_base,
            "legacy",
            "main",
            None,
            &specs,
        )
        .expect("fallback submit");
        assert_eq!(out_fallback.stack_id, Some(42));
        let badges_fallback =
            fetch_live_pr_badges(StackForgeProvider::ArksServe, &api_base, "legacy", None)
                .expect("fallback badges");
        assert_eq!(badges_fallback.len(), 1);

        let paths = seen_paths.lock().expect("lock paths");
        assert_eq!(
            *paths,
            vec![
                "/api/v1/repos/acme/alpha/kinetic/stacks",
                "/api/v1/repos/acme/alpha/kinetic/badges",
                "/beta/api/v1/kinetic/stacks",
                "/beta/api/v1/kinetic/badges",
                "/legacy/api/v1/kinetic/stacks",
                "/api/v1/kinetic/stacks",
                "/legacy/api/v1/kinetic/badges",
                "/api/v1/kinetic/badges",
            ]
        );
    }

    #[test]
    fn closed_unmerged_bottom_pr_does_not_trap_upper_open_prs_in_submit_or_sync() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind closed-pr mock");
        let addr = listener.local_addr().expect("local addr");

        // Bottom PR #1 / MR !1 is closed (unmerged); upper PR #2 / MR !2 is open on the closed branch.
        let gh_prs = Arc::new(Mutex::new(vec![
            serde_json::json!({
                "number": 1,
                "title": "Abandoned bottom",
                "body": "Closed without merging",
                "head": { "ref": "arks/stack/1111aaaa" },
                "base": { "ref": "main" },
                "state": "closed",
                "merged_at": serde_json::Value::Null,
                "html_url": format!("http://{addr}/acme/demo/pull/1")
            }),
            serde_json::json!({
                "number": 2,
                "title": "Active upper",
                "body": "Upper body",
                "head": { "ref": "arks/stack/2222bbbb" },
                "base": { "ref": "arks/stack/1111aaaa" },
                "state": "open",
                "merged_at": serde_json::Value::Null,
                "html_url": format!("http://{addr}/acme/demo/pull/2")
            }),
        ]));
        let gl_mrs = Arc::new(Mutex::new(vec![
            serde_json::json!({
                "iid": 1,
                "title": "Abandoned bottom",
                "description": "Closed without merging",
                "source_branch": "arks/stack/1111aaaa",
                "target_branch": "main",
                "state": "closed",
                "web_url": format!("http://{addr}/acme/demo/-/merge_requests/1")
            }),
            serde_json::json!({
                "iid": 2,
                "title": "Active upper",
                "description": "Upper desc",
                "source_branch": "arks/stack/2222bbbb",
                "target_branch": "arks/stack/1111aaaa",
                "state": "opened",
                "web_url": format!("http://{addr}/acme/demo/-/merge_requests/2")
            }),
        ]));

        let gh_srv = gh_prs.clone();
        let gl_srv = gl_mrs.clone();
        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let Ok(req) = read_http_request(&mut stream) else {
                    continue;
                };
                let body_str = String::from_utf8_lossy(&req.body).into_owned();
                let parsed: serde_json::Value = serde_json::from_str(&body_str).unwrap_or_default();

                if req.path.starts_with("/repos/acme/demo/pulls") {
                    let mut list = gh_srv.lock().expect("lock gh");
                    if req.method == "GET" {
                        let out = serde_json::to_vec(&*list).expect("json");
                        write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
                    } else if req.method == "PATCH" {
                        let num: u64 = req
                            .path
                            .rsplit('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        if let Some(pr) = list
                            .iter_mut()
                            .find(|p| p.get("number").and_then(|v| v.as_u64()) == Some(num))
                        {
                            if let Some(b) = parsed.get("base").and_then(|v| v.as_str()) {
                                pr["base"]["ref"] = serde_json::json!(b);
                            }
                            if let Some(body) = parsed.get("body").and_then(|v| v.as_str()) {
                                pr["body"] = serde_json::json!(body);
                            }
                            if let Some(t) = parsed.get("title").and_then(|v| v.as_str()) {
                                pr["title"] = serde_json::json!(t);
                            }
                            let out = serde_json::to_vec(pr).expect("json");
                            write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
                        }
                    }
                    continue;
                }

                if req
                    .path
                    .starts_with("/api/v4/projects/acme%2Fdemo/merge_requests")
                {
                    let mut list = gl_srv.lock().expect("lock gl");
                    if req.method == "GET" {
                        let out = serde_json::to_vec(&*list).expect("json");
                        write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
                    } else if req.method == "PUT" {
                        let iid: u64 = req
                            .path
                            .rsplit('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        if let Some(mr) = list
                            .iter_mut()
                            .find(|m| m.get("iid").and_then(|v| v.as_u64()) == Some(iid))
                        {
                            if let Some(tb) = parsed.get("target_branch").and_then(|v| v.as_str()) {
                                mr["target_branch"] = serde_json::json!(tb);
                            }
                            if let Some(desc) = parsed.get("description").and_then(|v| v.as_str()) {
                                mr["description"] = serde_json::json!(desc);
                            }
                            if let Some(t) = parsed.get("title").and_then(|v| v.as_str()) {
                                mr["title"] = serde_json::json!(t);
                            }
                            let out = serde_json::to_vec(mr).expect("json");
                            write_http_response_with_headers(&mut stream, 200, "OK", &[], &out);
                        }
                    }
                }
            }
        });

        let api_base = format!("http://{addr}");
        let specs = vec![
            StackCommitSpec {
                change_uid: "1111aaaa2222bbbb".into(),
                commit_oid: "0000000000000000000000000000000000000001".into(),
                branch: "arks/stack/1111aaaa".into(),
                title: "Abandoned bottom".into(),
                body: "Body 1".into(),
            },
            StackCommitSpec {
                change_uid: "2222bbbb3333cccc".into(),
                commit_oid: "0000000000000000000000000000000000000002".into(),
                branch: "arks/stack/2222bbbb".into(),
                title: "Active upper".into(),
                body: "Body 2".into(),
            },
        ];

        // 1. sync_stack_with_forge retargets open PR #2 / MR !2 off the closed bottom PR onto `main`.
        let gh_sync = sync_stack_with_forge(
            StackForgeProvider::GitHub,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gh sync past closed PR");
        assert!(gh_sync.merged_change_uids.is_empty());
        assert_eq!(gh_sync.retargeted_prs, vec![(2, "main".to_string())]);
        assert_eq!(
            gh_prs.lock().expect("lock gh")[1]["base"]["ref"].as_str(),
            Some("main")
        );

        let gl_sync = sync_stack_with_forge(
            StackForgeProvider::GitLab,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gl sync past closed MR");
        assert!(gl_sync.merged_change_uids.is_empty());
        assert_eq!(gl_sync.retargeted_prs, vec![(2, "main".to_string())]);
        assert_eq!(
            gl_mrs.lock().expect("lock gl")[1]["target_branch"].as_str(),
            Some("main")
        );

        // 2. Reset bases to the dead branch and verify submit_stack also chains onto `main`!
        gh_prs.lock().expect("lock gh")[1]["base"]["ref"] =
            serde_json::json!("arks/stack/1111aaaa");
        gl_mrs.lock().expect("lock gl")[1]["target_branch"] =
            serde_json::json!("arks/stack/1111aaaa");

        let gh_sub = submit_stack(
            StackForgeProvider::GitHub,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gh submit past closed PR");
        assert_eq!(gh_sub.items[1].base_branch, "main");
        assert_eq!(
            gh_prs.lock().expect("lock gh")[1]["base"]["ref"].as_str(),
            Some("main")
        );

        let gl_sub = submit_stack(
            StackForgeProvider::GitLab,
            &api_base,
            "acme/demo",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gl submit past closed MR");
        assert_eq!(gl_sub.items[1].base_branch, "main");
        assert_eq!(
            gl_mrs.lock().expect("lock gl")[1]["target_branch"].as_str(),
            Some("main")
        );
    }

    #[test]
    fn tree_patch_fingerprint_matches_squashed_pr_across_unrelated_trunk_changes() {
        // Local stack commit modified `src/lib.rs` and added `src/new.rs`.
        let local_parent = vec![
            ("README.md".to_string(), "100644:aaa".to_string()),
            ("src/lib.rs".to_string(), "100644:bbb".to_string()),
        ];
        let local_commit = vec![
            ("src/new.rs".to_string(), "100644:ddd".to_string()),
            ("README.md".to_string(), "100644:aaa".to_string()),
            ("src/lib.rs".to_string(), "100644:ccc".to_string()),
        ];

        // Trunk moved forward with an unrelated `docs/guide.md` file before PR was squash-merged.
        let trunk_parent = vec![
            ("docs/guide.md".to_string(), "100644:eee".to_string()),
            ("README.md".to_string(), "100644:aaa".to_string()),
            ("src/lib.rs".to_string(), "100644:bbb".to_string()),
        ];
        let trunk_squash = vec![
            ("README.md".to_string(), "100644:aaa".to_string()),
            ("src/lib.rs".to_string(), "100644:ccc".to_string()),
            ("docs/guide.md".to_string(), "100644:eee".to_string()),
            ("src/new.rs".to_string(), "100644:ddd".to_string()),
        ];

        let fp_local = compute_tree_patch_fingerprint(&local_parent, &local_commit);
        let fp_squash = compute_tree_patch_fingerprint(&trunk_parent, &trunk_squash);
        assert_eq!(fp_local.len(), 64);
        assert_eq!(
            fp_local, fp_squash,
            "patch fingerprint must match squashed commit across unrelated trunk changes and entry order"
        );

        // Deleting a file yields a distinct fingerprint from adding or modifying.
        let deleted_commit = vec![("README.md".to_string(), "100644:aaa".to_string())];
        let fp_deleted = compute_tree_patch_fingerprint(&local_parent, &deleted_commit);
        assert_ne!(fp_local, fp_deleted);
    }

    #[test]
    fn pr_arks_meta_inject_extract_idempotent_survives_edits_and_utf8_malformed_safety() {
        let stack = vec![
            "aaaa1111bbbb2222".to_string(),
            "cccc3333dddd4444".to_string(),
        ];
        let oid_v1 = "1111111111111111111111111111111111111111";
        let oid_v2 = "2222222222222222222222222222222222222222";

        // 1. Fresh injection on empty body and extraction round-trip.
        let bare = inject_pr_arks_meta("", "aaaa1111bbbb2222", &stack, oid_v1);
        assert!(bare.starts_with("<!-- arks:meta "));
        assert!(bare.ends_with(" -->"));
        let extracted = extract_pr_arks_meta(&bare).expect("extract bare meta");
        assert_eq!(
            extracted,
            PrArksMeta {
                schema: 1,
                change_uid: "aaaa1111bbbb2222".into(),
                commit_oid: oid_v1.into(),
                stack: stack.clone(),
            }
        );

        // 2. Idempotent re-injection produces identical output.
        let prose = "Summary: fix caf\u{00e9} parser \u{2713}\n\n- [x] Unit tests";
        let once = inject_pr_arks_meta(prose, "aaaa1111bbbb2222", &stack, oid_v1);
        let twice = inject_pr_arks_meta(&once, "aaaa1111bbbb2222", &stack, oid_v1);
        assert_eq!(once, twice, "inject_pr_arks_meta must be idempotent");
        assert_eq!(once.matches("<!-- arks:meta").count(), 1);

        // 3. Survives human edits before and after the marker, and updates commit_oid in place.
        let human_edited =
            format!("Prefix note\n\n{once}\n\nReviewer checklist: approved \u{1f680}");
        let updated = inject_pr_arks_meta(&human_edited, "aaaa1111bbbb2222", &stack, oid_v2);
        assert!(updated.contains("Prefix note"));
        assert!(updated.contains("Summary: fix caf\u{00e9} parser \u{2713}"));
        assert!(updated.contains("Reviewer checklist: approved \u{1f680}"));
        assert_eq!(updated.matches("<!-- arks:meta").count(), 1);
        let extracted_v2 = extract_pr_arks_meta(&updated).expect("extract updated meta");
        assert_eq!(extracted_v2.commit_oid, oid_v2);
        assert_eq!(extracted_v2.stack, stack);

        // 4. Malformed / unclosed / UTF-8 markers never panic and skip broken markers cleanly.
        assert_eq!(
            extract_pr_arks_meta("no marker here \u{00e9}\u{2603}"),
            None
        );
        assert_eq!(extract_pr_arks_meta("<!-- arks:meta {not json -->"), None);
        assert_eq!(extract_pr_arks_meta("<!-- arks:meta {\"schema\":1"), None);
        assert_eq!(
            extract_pr_arks_meta(
                "<!-- arks:meta {\"schema\":0,\"change_uid\":\"x\",\"commit_oid\":\"y\"} -->"
            ),
            None
        );

        // Broken earlier marker followed by valid marker extracts the valid marker safely.
        let mixed = format!("bad <!-- arks:meta {{broken -->\n\n{once}");
        assert_eq!(extract_pr_arks_meta(&mixed), Some(extracted.clone()));

        // Unclosed earlier marker followed by inject appends cleanly and extracts validly.
        let unclosed = "note <!-- arks:meta {unclosed \u{00e9}";
        let recovered = inject_pr_arks_meta(unclosed, "aaaa1111bbbb2222", &stack, oid_v1);
        assert_eq!(extract_pr_arks_meta(&recovered), Some(extracted));

        // 5. Payload containing `-->` cannot break out of HTML comment wrapper.
        let tricky = inject_pr_arks_meta("prose", "uid-->evil", &[], oid_v1);
        assert_eq!(tricky.matches("-->").count(), 1);
        let tricky_meta = extract_pr_arks_meta(&tricky).expect("extract escaped marker");
        assert_eq!(tricky_meta.change_uid, "uid-->evil");
    }

    #[test]
    fn inject_pr_arks_meta_prefers_valid_marker_over_malformed_prefix() {
        let stack = vec!["aaaa1111bbbb2222".to_string()];
        let oid_v1 = "1111111111111111111111111111111111111111";
        let oid_v2 = "2222222222222222222222222222222222222222";

        // 1. Malformed prefix followed by a valid later marker:
        //    Pass 1 must update the valid later marker in place and preserve the malformed prefix.
        let valid_v1 = inject_pr_arks_meta("", "aaaa1111bbbb2222", &stack, oid_v1);
        let body_with_malformed_prefix =
            format!("Example broken tag: <!-- arks:meta {{broken -->\n\n{valid_v1}");
        let updated = inject_pr_arks_meta(
            &body_with_malformed_prefix,
            "aaaa1111bbbb2222",
            &stack,
            oid_v2,
        );
        assert!(
            updated.starts_with("Example broken tag: <!-- arks:meta {broken -->\n\n"),
            "malformed prose prefix must be preserved verbatim: {updated}"
        );
        assert_eq!(
            updated.matches("<!-- arks:meta").count(),
            2,
            "must replace valid marker in place without duplicating: {updated}"
        );
        let extracted = extract_pr_arks_meta(&updated).expect("extract updated valid meta");
        assert_eq!(extracted.commit_oid, oid_v2);
        assert_eq!(extracted.change_uid, "aaaa1111bbbb2222");

        // 2. Unclosed prefix followed by a valid later marker:
        //    Pass 1 must still replace only the valid later marker.
        let body_with_unclosed_prefix = format!("Unclosed <!-- arks:meta {{oops\n\n{valid_v1}");
        let updated_unclosed = inject_pr_arks_meta(
            &body_with_unclosed_prefix,
            "aaaa1111bbbb2222",
            &stack,
            oid_v2,
        );
        assert!(
            updated_unclosed.starts_with("Unclosed <!-- arks:meta {oops\n\n"),
            "unclosed prefix must stay intact: {updated_unclosed}"
        );
        assert_eq!(
            extract_pr_arks_meta(&updated_unclosed)
                .expect("extract after unclosed")
                .commit_oid,
            oid_v2
        );

        // 3. Malformed closed marker alone (no valid marker anywhere):
        //    Pass 2 falls back to replacing the malformed marker in place.
        let malformed_only = "Header\n\n<!-- arks:meta {broken -->\n\nFooter";
        let repaired = inject_pr_arks_meta(malformed_only, "aaaa1111bbbb2222", &stack, oid_v2);
        assert!(repaired.starts_with("Header\n\n<!-- arks:meta "));
        assert!(repaired.ends_with("\n\nFooter"));
        assert_eq!(repaired.matches("<!-- arks:meta").count(), 1);
        assert_eq!(
            extract_pr_arks_meta(&repaired)
                .expect("extract repaired")
                .commit_oid,
            oid_v2
        );
    }

    #[test]
    fn submit_stack_opts_embeds_or_omits_pr_arks_meta_on_github_and_gitlab() {
        let gh_bodies: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let gl_descs: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let gh_bodies_bg = Arc::clone(&gh_bodies);
        let gl_descs_bg = Arc::clone(&gl_descs);

        let listener = TcpListener::bind("127.0.0.1:0").expect("bind meta mock");
        let addr = listener.local_addr().expect("local addr");
        let base = format!("http://{addr}");

        thread::spawn(move || {
            for stream in listener.incoming().flatten() {
                let mut stream = stream;
                let Ok(req) = read_http_request(&mut stream) else {
                    continue;
                };
                let p = req.path.split('?').next().unwrap_or(&req.path);
                let parsed: serde_json::Value =
                    serde_json::from_slice(&req.body).unwrap_or_default();
                let (status, reason, body) = if p == "/repos/acme/meta/pulls" && req.method == "GET"
                {
                    (200, "OK", "[]".to_string())
                } else if p == "/repos/acme/meta/pulls" && req.method == "POST" {
                    let body = parsed["body"].as_str().unwrap_or("").to_string();
                    gh_bodies_bg.lock().unwrap().push(body.clone());
                    (
                        201,
                        "Created",
                        serde_json::json!({
                            "number": 7,
                            "state": "open",
                            "body": body,
                            "html_url": "https://example.invalid/acme/meta/pull/7"
                        })
                        .to_string(),
                    )
                } else if p == "/repos/acme/meta/pulls/7" && req.method == "PATCH" {
                    if let Some(body) = parsed.get("body").and_then(|v| v.as_str()) {
                        gh_bodies_bg.lock().unwrap().push(body.to_string());
                    }
                    (
                        200,
                        "OK",
                        serde_json::json!({"number": 7, "state": "open"}).to_string(),
                    )
                } else if p == "/api/v4/projects/acme%2Fmeta/merge_requests" && req.method == "GET"
                {
                    (200, "OK", "[]".to_string())
                } else if p == "/api/v4/projects/acme%2Fmeta/merge_requests" && req.method == "POST"
                {
                    let desc = parsed["description"].as_str().unwrap_or("").to_string();
                    gl_descs_bg.lock().unwrap().push(desc.clone());
                    (
                        201,
                        "Created",
                        serde_json::json!({
                            "iid": 9,
                            "state": "opened",
                            "description": desc,
                            "web_url": "https://example.invalid/acme/meta/-/merge_requests/9"
                        })
                        .to_string(),
                    )
                } else if p == "/api/v4/projects/acme%2Fmeta/merge_requests/9"
                    && req.method == "PUT"
                {
                    if let Some(desc) = parsed.get("description").and_then(|v| v.as_str()) {
                        gl_descs_bg.lock().unwrap().push(desc.to_string());
                    }
                    (
                        200,
                        "OK",
                        serde_json::json!({"iid": 9, "state": "opened"}).to_string(),
                    )
                } else {
                    (404, "Not Found", "{}".to_string())
                };
                write_http_response_with_headers(&mut stream, status, reason, &[], body.as_bytes());
            }
        });

        let specs = vec![StackCommitSpec {
            change_uid: "9999aaaa8888bbbb".into(),
            commit_oid: "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa".into(),
            branch: "arks/stack/9999aaaa".into(),
            title: "feat: embed meta".into(),
            body: "Human PR description".into(),
        }];

        // Default `submit_stack` embeds `<!-- arks:meta {...} -->` on GitHub and GitLab.
        submit_stack(
            StackForgeProvider::GitHub,
            &base,
            "acme/meta",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("github submit");
        submit_stack(
            StackForgeProvider::GitLab,
            &base,
            "acme/meta",
            "main",
            Some("tok"),
            &specs,
        )
        .expect("gitlab submit");

        let gh_final = gh_bodies.lock().unwrap().last().cloned().expect("gh body");
        let gh_meta = extract_pr_arks_meta(&gh_final).expect("gh pr meta");
        assert_eq!(gh_meta.change_uid, "9999aaaa8888bbbb");
        assert_eq!(
            gh_meta.commit_oid,
            "aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"
        );
        assert_eq!(gh_meta.stack, vec!["9999aaaa8888bbbb".to_string()]);
        assert_eq!(gh_final.matches("<!-- arks:meta").count(), 1);

        let gl_final = gl_descs.lock().unwrap().last().cloned().expect("gl desc");
        let gl_meta = extract_pr_arks_meta(&gl_final).expect("gl mr meta");
        assert_eq!(gl_meta, gh_meta);
        assert_eq!(gl_final.matches("<!-- arks:meta").count(), 1);

        // `embed_pr_meta = false` omits `<!-- arks:meta ... -->`.
        gh_bodies.lock().unwrap().clear();
        submit_stack_opts(
            StackForgeProvider::GitHub,
            &base,
            "acme/meta",
            "main",
            Some("tok"),
            &specs,
            false,
        )
        .expect("github submit without meta");
        let gh_no_meta = gh_bodies.lock().unwrap().last().cloned().expect("gh body");
        assert_eq!(extract_pr_arks_meta(&gh_no_meta), None);
    }
}
