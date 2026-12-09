//! Forge-agnostic Stacked Pull Request orchestration (`arks stack submit|sync|status`)
//! and live PR/review/CI badge queries (`arks sl --live`).
//!
//! Supports three providers natively in pure Rust (zero `gh`/`git` spawns):
//! - **`ArksServe`**: first-class native `StackRecord` API (`/api/v1/kinetic/stacks`, `/badges`).
//! - **`GitHub`**: GitHub GraphQL v4 batch queries (with automatic REST v3 fallback and
//!   `429`/secondary rate-limit backoff), cascading `arks/stack/<short-uid>` branches,
//!   synchronized markdown stack navigation tables, and automatic base retargeting.
//! - **`GitLab`**: GitLab REST v4 `/api/v4/projects/{id}/merge_requests` + MR metadata
//!   notes, cascading `source_branch`/`target_branch`, synchronized stack tables, and
//!   auto-retargeting.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §7.2, §8.2;
//! `.spec/sot/arks-v2-frontier-scale-vfs-agent-forge.sot.md` §9 (`G68`).

mod http;
mod providers;
#[cfg(test)]
mod tests;

pub use arks_lease::trailers::CloneFreeTrailers;
pub use providers::{fetch_live_pr_badges, submit_stack, submit_stack_opts, sync_stack_with_forge};

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

const STACK_TABLE_START: &str = "<!-- arks-stack-table-start -->";
const STACK_TABLE_END: &str = "<!-- arks-stack-table-end -->";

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
    if let Some((h, p)) = hostport.rsplit_once(':')
        && let Ok(port) = p.parse::<u16>()
    {
        if h.is_empty() {
            return None;
        }
        return Some((h.to_string(), Some(port)));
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
        if let Some(pfx) = trimmed.get(..prefix.len())
            && pfx.eq_ignore_ascii_case(prefix)
            && let Some(rest) = trimmed.get(prefix.len()..)
        {
            let (authority, raw_path) = match rest.find(['/', '?', '#', '\\']) {
                Some(idx) if rest.as_bytes().get(idx) == Some(&b'/') => {
                    (&rest[..idx], &rest[idx + 1..])
                }
                Some(idx) => (&rest[..idx], ""),
                None => (rest, ""),
            };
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
    if !trimmed.contains("://")
        && let Some((left, raw_path)) = trimmed.split_once(':')
        && left.len() > 1
        && !left.contains('/')
        && !left.contains('\\')
    {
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
            if let Ok(existing) = serde_json::from_str::<PrArksMeta>(candidate)
                && existing.schema >= 1
            {
                valid_span = Some((start, end));
                break;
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
            if let Ok(meta) = serde_json::from_str::<PrArksMeta>(candidate)
                && meta.schema >= 1
            {
                return Some(meta);
            }
        }
        search_from = after_head;
    }
    None
}

/// Extract clone-free `Arks-Change-Id`, `Change-Id`, and `Arks-Stack` trailers from
/// PR/MR prose or note text via `arks_lease::trailers::parse_clone_free_trailers`,
/// respecting CommonMark fenced code blocks, indented code blocks, blockquotes, and
/// HTML comments.
pub fn extract_pr_trailers(text: &str) -> CloneFreeTrailers {
    arks_lease::trailers::parse_clone_free_trailers(text)
}

/// Extract the logical change UID from PR/MR body or note text, preferring
/// `<!-- arks:meta {...} -->` and falling back clone-free to `Arks-Change-Id:` /
/// `Change-Id:` trailers via `arks_lease::trailers::parse_clone_free_trailers`.
pub fn extract_change_uid_from_pr_text(body: &str) -> Option<String> {
    if let Some(meta) = extract_pr_arks_meta(body) {
        let uid = meta.change_uid.trim();
        if !uid.is_empty() {
            return Some(uid.to_string());
        }
    }
    arks_lease::trailers::parse_clone_free_trailers(body).effective_change_id
}

/// Extract the clone-free `Arks-Stack: <id>` trailer from PR/MR body or note text,
/// ignoring fenced code blocks, indented code blocks, blockquotes, and HTML comments.
pub fn extract_stack_id_from_pr_text(body: &str) -> Option<String> {
    arks_lease::trailers::parse_clone_free_trailers(body).arks_stack
}

fn canonical_trailer_change_id(change_uid: &str) -> Option<String> {
    let trimmed = change_uid.trim();
    if arks_lease::trailers::is_valid_stable_change_id(trimmed) {
        return Some(trimmed.to_string());
    }
    let sanitized: String = trimmed
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '_' || *c == '-')
        .take(64)
        .collect();
    let prefixed = format!("arks-chg-{sanitized}");
    if arks_lease::trailers::is_valid_stable_change_id(&prefixed) {
        Some(prefixed)
    } else {
        None
    }
}

fn derive_stack_trailer_id(stack_change_uids: &[String]) -> Option<String> {
    let anchor = stack_change_uids.first()?.trim();
    let sanitized: String = anchor
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
        .take(16)
        .collect();
    if sanitized.is_empty() {
        return None;
    }
    let candidate = format!("stack-{sanitized}");
    if arks_lease::trailers::is_valid_stack_id(&candidate) {
        Some(candidate)
    } else {
        None
    }
}

/// Render an idempotent GitLab Merge Request stack metadata note combining
/// `<!-- arks:meta {...} -->` with clone-free `Arks-Change-Id:` and `Arks-Stack:` trailers.
pub fn render_gitlab_meta_note(
    change_uid: &str,
    stack_change_uids: &[String],
    commit_oid: &str,
) -> String {
    let meta_comment = inject_pr_arks_meta("", change_uid, stack_change_uids, commit_oid);
    let trailer_cid = canonical_trailer_change_id(change_uid);
    let stack_id = derive_stack_trailer_id(stack_change_uids);
    match arks_lease::trailers::format_clone_free_trailers(
        trailer_cid.as_deref(),
        stack_id.as_deref(),
        None,
    ) {
        Ok(trailers) if !trailers.is_empty() => format!("{meta_comment}\n\n{trailers}"),
        _ => meta_comment,
    }
}

pub(super) fn is_arks_meta_note(body: &str) -> bool {
    if extract_pr_arks_meta(body).is_some() {
        return true;
    }
    let trailers = extract_pr_trailers(body);
    trailers.arks_change_id.is_some() && trailers.arks_stack.is_some()
}

/// Upsert the stack navigation table block into an existing PR/MR body cleanly.
pub fn upsert_stack_table_in_body(existing_body: &str, table: &str) -> String {
    if let (Some(s), Some(e)) = (
        existing_body.find(STACK_TABLE_START),
        existing_body.find(STACK_TABLE_END),
    ) && s <= e
    {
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
    if let Some((owner, repo)) = slug.split_once('/')
        && !owner.is_empty()
        && !repo.is_empty()
        && !repo.contains('/')
    {
        return format!("{base}/api/v1/repos/{owner}/{repo}/kinetic/{sub}");
    }
    format!("{base}/{slug}/api/v1/kinetic/{sub}")
}
