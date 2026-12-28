//! LFS over ssh: `git-lfs-authenticate` names the HTTP address of a repository and a header for
//! it, and the LFS requests take that header.
//!
//! Source: https://github.com/git-lfs/git-lfs/blob/main/docs/api/server-discovery.md

use crate::http::HttpRequest;
use crate::lfs::{is_lfs_path, is_lfs_write_request};
use arks_repo::Repository;
use ring::rand::{SecureRandom, SystemRandom};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;

/// Prefix for ephemeral Bearer tokens minted by SSH `git-lfs-authenticate`.
const SSH_LFS_TOKEN_PREFIX: &str = "arks_lfs_";
/// Lifetime in seconds for ephemeral `git-lfs-authenticate` Bearer tokens.
const SSH_LFS_TOKEN_TTL_SECS: u64 = 3600;
/// Upper bound on tracked in-memory SSH LFS tokens to prevent unbounded growth.
const MAX_SSH_LFS_TOKENS: usize = 4096;

struct LfsScopedToken {
    repo_dir: PathBuf,
    op_upload: bool,
    expires_at: Instant,
    user: String,
}

static SSH_LFS_TOKENS: OnceLock<Mutex<HashMap<String, LfsScopedToken>>> = OnceLock::new();

fn ssh_lfs_token_registry() -> &'static Mutex<HashMap<String, LfsScopedToken>> {
    SSH_LFS_TOKENS.get_or_init(|| Mutex::new(HashMap::new()))
}

pub(crate) fn canonical_repo_key(repo_dir: &Path) -> PathBuf {
    fs::canonicalize(repo_dir).unwrap_or_else(|_| repo_dir.to_path_buf())
}

fn extract_ssh_lfs_bearer_token(auth_header: Option<&str>) -> Option<&str> {
    let raw = auth_header?.trim();
    let scheme = raw.get(..7)?;
    if !scheme.eq_ignore_ascii_case("bearer ") {
        return None;
    }
    let token = raw[7..].trim();
    if token.is_empty() || !token.starts_with(SSH_LFS_TOKEN_PREFIX) {
        return None;
    }
    Some(token)
}

/// Returns `true` if `auth_header` carries a `Bearer arks_lfs_...` token.
pub(crate) fn is_ssh_lfs_bearer_header(auth_header: &str) -> bool {
    extract_ssh_lfs_bearer_token(Some(auth_header)).is_some()
}

/// Register a short-lived SSH `git-lfs-authenticate` Bearer token scoped to
/// `canonical_repo_dir` and operation (`op_upload == true` allows upload + download;
/// `op_upload == false` is strictly read-only) for the resolved SSH user.
pub(crate) fn register_ssh_lfs_token_for_user(
    token: impl Into<String>,
    canonical_repo_dir: &Path,
    op_upload: bool,
    ttl_secs: u64,
    user: Option<&str>,
) {
    let token = token.into();
    if ttl_secs == 0 || !token.starts_with(SSH_LFS_TOKEN_PREFIX) {
        return;
    }
    let now = Instant::now();
    let expires_at = now
        .checked_add(Duration::from_secs(ttl_secs))
        .unwrap_or(now);
    let entry = LfsScopedToken {
        repo_dir: canonical_repo_key(canonical_repo_dir),
        op_upload,
        expires_at,
        user: user
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or("ssh-lfs")
            .to_string(),
    };
    let mut map = ssh_lfs_token_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| v.expires_at > now);
    if map.len() >= MAX_SSH_LFS_TOKENS
        && !map.contains_key(&token)
        && let Some(evict_key) = map
            .iter()
            .min_by_key(|(_, v)| v.expires_at)
            .map(|(k, _)| k.clone())
    {
        map.remove(&evict_key);
    }
    map.insert(token, entry);
}

/// Verify an `Authorization: Bearer arks_lfs_...` header against the in-memory SSH LFS
/// token registry, enforcing expiry, repository scope, and write/read scope using
/// constant-time token comparison. Returns the bound username on success.
pub(crate) fn verify_ssh_lfs_bearer(
    auth_header: Option<&str>,
    repo_common_dir: &Path,
    is_write_request: bool,
) -> Option<String> {
    let presented = extract_ssh_lfs_bearer_token(auth_header)?;
    let target_repo = canonical_repo_key(repo_common_dir);
    let now = Instant::now();
    let mut map = ssh_lfs_token_registry()
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    map.retain(|_, v| v.expires_at > now);

    let mut matched: Option<(PathBuf, bool, String)> = None;
    for (stored_token, entry) in map.iter() {
        let same_token = stored_token.len() == presented.len()
            && bool::from(stored_token.as_bytes().ct_eq(presented.as_bytes()));
        if same_token {
            matched = Some((entry.repo_dir.clone(), entry.op_upload, entry.user.clone()));
        }
    }
    let (token_repo, op_upload, user) = matched?;
    if token_repo != target_repo {
        return None;
    }
    if is_write_request && !op_upload {
        return None;
    }
    Some(user)
}

/// The user of a request that has the header from `git-lfs-authenticate`, when the header is
/// good for the repository in `git_dir` and for what the request asks.
pub(crate) fn ssh_lfs_user(req: &HttpRequest, git_dir: &Path) -> Option<String> {
    if !takes_ssh_lfs_header(&req.path) {
        return None;
    }
    let auth = req.authorization.as_deref();
    if !auth.is_some_and(is_ssh_lfs_bearer_header) {
        return None;
    }
    // The header belongs to the common directory; a linked work tree has another `git_dir`.
    let common = Repository::open(git_dir).map(|r| r.common_dir().to_path_buf());
    let common = common.as_deref().unwrap_or(git_dir);
    verify_ssh_lfs_bearer(auth, common, is_lfs_write_request(req))
}

/// Whether a request to `path` may have the header from `git-lfs-authenticate`. The lock
/// requests ask for an account.
pub(crate) fn takes_ssh_lfs_header(path: &str) -> bool {
    is_lfs_path(path) && !path.contains("/info/lfs/locks")
}

fn is_valid_repo_seg(seg: &str) -> bool {
    !seg.is_empty()
        && seg.len() <= 80
        && !seg.starts_with('.')
        && !seg.contains("..")
        && seg
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn find_repo_dir_in(base: &Path, name: &str) -> Option<PathBuf> {
    let clean = name.trim_end_matches(".git");
    if !is_valid_repo_seg(clean) {
        return None;
    }
    [
        base.join(format!("{clean}.git")),
        base.join(clean).join(".git"),
        base.join(clean),
    ]
    .into_iter()
    .find(|cand| cand.join("HEAD").is_file())
}

pub(crate) fn resolve_lfs_stream_repo_dir(
    git_dir: &Path,
    repo_prefix: &str,
    multi_repo_root: bool,
) -> Option<PathBuf> {
    if !multi_repo_root {
        return Some(git_dir.to_path_buf());
    }
    let trimmed = repo_prefix.trim_matches('/');
    if trimmed.is_empty() || trimmed.contains('\\') {
        return None;
    }
    let segs: Vec<&str> = trimmed.split('/').collect();
    match segs.as_slice() {
        [repo] => find_repo_dir_in(git_dir, repo),
        [owner, repo] if is_valid_repo_seg(owner) => find_repo_dir_in(&git_dir.join(owner), repo),
        _ => None,
    }
}

/// Whether `req` has a header from `git-lfs-authenticate` that is good for its repository.
pub(crate) fn has_ssh_lfs_header(req: &HttpRequest, git_dir: &Path, multi_repo_root: bool) -> bool {
    let Some((repo_prefix, _)) = req.path.split_once("/info/lfs/") else {
        return false;
    };
    resolve_lfs_stream_repo_dir(git_dir, repo_prefix, multi_repo_root)
        .is_some_and(|dir| ssh_lfs_user(req, &dir).is_some())
}

/// Split simple shell-quoted words from an SSH `exec` command string (rejecting NUL bytes).
fn split_ssh_exec_args(cmd: &str) -> Result<Vec<String>, String> {
    if cmd.contains('\0') {
        return Err("invalid ssh exec command: NUL byte rejected".into());
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;
    for ch in cmd.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => {
                cur.push(ch);
            }
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                in_token = true;
            }
            None if ch.is_whitespace() => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            None => {
                cur.push(ch);
                in_token = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in ssh exec command".into());
    }
    if in_token {
        out.push(cur);
    }
    Ok(out)
}

/// Parse `git-lfs-authenticate <repo> <upload|download>` into `(repo_arg, operation)`.
pub(crate) fn parse_lfs_authenticate_args(cmd: &str) -> Result<(String, &'static str), String> {
    let args = split_ssh_exec_args(cmd)?;
    if args.len() != 3 {
        return Err(format!(
            "git-lfs-authenticate expects 2 arguments (<repo> <upload|download>), got {}",
            args.len().saturating_sub(1)
        ));
    }
    let repo_arg = args[1].clone();
    let op = match args[2].as_str() {
        "upload" => "upload",
        "download" => "download",
        other => {
            return Err(format!(
                "git-lfs-authenticate unsupported operation '{other}' (expected upload|download)"
            ));
        }
    };
    Ok((repo_arg, op))
}

/// Strictly validate and sanitize `<repo>` passed to `git-lfs-authenticate` in both
/// single-repo and multi-repo modes. Rejects path traversal (`..`), backslashes (`\`),
/// query/fragment delimiters (`?`, `#`), whitespace, control characters, empty segments,
/// and hidden dot-segments. In single-repo mode, `.` or an empty/`/` path omits the
/// repository path segment (`None` -> `{base}/info/lfs`).
fn sanitize_lfs_repo_arg(repo_arg: &str, is_single_repo: bool) -> Result<Option<String>, String> {
    if repo_arg.contains("..")
        || repo_arg
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#'))
    {
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    let rel = repo_arg.trim_matches('/');
    if rel.is_empty() || rel == "." {
        if is_single_repo {
            return Ok(None);
        }
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    if rel.contains("//") {
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') {
            return Err(format!(
                "invalid git-lfs-authenticate repo path: {repo_arg}"
            ));
        }
    }
    Ok(Some(rel.to_string()))
}

/// Generate a Git LFS SSH authenticate JSON line and register the ephemeral scoped
/// Bearer token for HTTP verification:
/// `{"href":"...","header":{"Authorization":"Bearer ..."},"expires_in":3600}\n`.
pub(crate) fn build_lfs_authenticate_json(
    repo_arg: &str,
    is_single_repo: bool,
    repo_common_dir: &Path,
    op_upload: bool,
    effective_user: Option<&str>,
    reached: Option<std::net::IpAddr>,
) -> Result<String, String> {
    let sanitized_rel = sanitize_lfs_repo_arg(repo_arg, is_single_repo)?;
    let base_raw = std::env::var("ARKS_SERVE_LFS_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("ARKS_SERVE_PUBLIC_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| crate::serve::http_base_url(reached));
    let base = base_raw.trim().trim_end_matches('/');
    let href = match sanitized_rel {
        Some(rel) => format!("{base}/{rel}/info/lfs"),
        None => format!("{base}/info/lfs"),
    };

    let rng = SystemRandom::new();
    let mut raw_token = [0u8; 32];
    rng.fill(&mut raw_token)
        .map_err(|_| "CSPRNG failure generating LFS bearer token".to_string())?;
    let mut token = String::with_capacity(9 + 64);
    token.push_str(SSH_LFS_TOKEN_PREFIX);
    for byte in raw_token {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{byte:02x}");
    }
    register_ssh_lfs_token_for_user(
        token.clone(),
        repo_common_dir,
        op_upload,
        SSH_LFS_TOKEN_TTL_SECS,
        effective_user,
    );
    let payload = serde_json::json!({
        "href": href,
        "header": {
            "Authorization": format!("Bearer {token}")
        },
        "expires_in": SSH_LFS_TOKEN_TTL_SECS,
    });
    Ok(format!("{payload}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ssh_lfs_bearer_registry_enforces_repo_op_and_expiry() {
        let dir = tempfile::tempdir().unwrap();
        let repo_a = dir.path().join("repo-a.git");
        let repo_b = dir.path().join("repo-b.git");
        fs::create_dir_all(&repo_a).unwrap();
        fs::create_dir_all(&repo_b).unwrap();

        let dl_tok = format!("arks_lfs_unit_dl_{}", std::process::id());
        let ul_tok = format!("arks_lfs_unit_ul_{}", std::process::id());
        let exp_tok = format!("arks_lfs_unit_exp_{}", std::process::id());
        register_ssh_lfs_token_for_user(dl_tok.clone(), &repo_a, false, 60, Some("reader"));
        register_ssh_lfs_token_for_user(ul_tok.clone(), &repo_a, true, 60, Some("admin"));
        register_ssh_lfs_token_for_user(exp_tok.clone(), &repo_a, true, 0, None);

        let dl_hdr = format!("Bearer {dl_tok}");
        let ul_hdr = format!("Bearer {ul_tok}");
        let exp_hdr = format!("Bearer {exp_tok}");

        // Download token: allowed for read on repo_a, rejected for write and for repo_b.
        assert_eq!(
            verify_ssh_lfs_bearer(Some(&dl_hdr), &repo_a, false).as_deref(),
            Some("reader")
        );
        assert_eq!(verify_ssh_lfs_bearer(Some(&dl_hdr), &repo_a, true), None);
        assert_eq!(verify_ssh_lfs_bearer(Some(&dl_hdr), &repo_b, false), None);

        // Upload token: allowed for read and write on repo_a, rejected on repo_b.
        assert_eq!(
            verify_ssh_lfs_bearer(Some(&ul_hdr), &repo_a, false).as_deref(),
            Some("admin")
        );
        assert_eq!(
            verify_ssh_lfs_bearer(Some(&ul_hdr), &repo_a, true).as_deref(),
            Some("admin")
        );
        assert_eq!(verify_ssh_lfs_bearer(Some(&ul_hdr), &repo_b, true), None);

        // Zero-TTL token and bogus token rejected.
        assert_eq!(verify_ssh_lfs_bearer(Some(&exp_hdr), &repo_a, false), None);
        assert_eq!(
            verify_ssh_lfs_bearer(Some("Bearer arks_lfs_unknown"), &repo_a, false),
            None
        );
        assert_eq!(
            verify_ssh_lfs_bearer(Some("Basic dXNlcjpwYXNz"), &repo_a, false),
            None
        );

        // Write-request classifier checks.
        let get_req = HttpRequest::new("GET", "/repo.git/info/lfs/objects/abc", "", Vec::new());
        assert!(!is_lfs_write_request(&get_req));
        let put_req = HttpRequest::new("PUT", "/repo.git/info/lfs/objects/abc", "", Vec::new());
        assert!(is_lfs_write_request(&put_req));
        let verify_req = HttpRequest::new("POST", "/repo.git/info/lfs/verify", "", Vec::new());
        assert!(is_lfs_write_request(&verify_req));
        let batch_dl = HttpRequest::new(
            "POST",
            "/repo.git/info/lfs/objects/batch",
            "",
            br#"{"operation":"download","objects":[]}"#.to_vec(),
        );
        assert!(!is_lfs_write_request(&batch_dl));
        let batch_ul = HttpRequest::new(
            "POST",
            "/repo.git/info/lfs/objects/batch",
            "",
            br#"{"operation":"upload","objects":[]}"#.to_vec(),
        );
        assert!(is_lfs_write_request(&batch_ul));
        let batch_bad = HttpRequest::new(
            "POST",
            "/repo.git/info/lfs/objects/batch",
            "",
            b"not-json".to_vec(),
        );
        assert!(is_lfs_write_request(&batch_bad));
    }

    #[test]
    fn sanitize_lfs_repo_arg_hardens_single_and_multi_repo_modes() {
        // Single-repo omits path segment for `.` / empty / `/`.
        assert_eq!(sanitize_lfs_repo_arg(".", true).unwrap(), None);
        assert_eq!(sanitize_lfs_repo_arg("", true).unwrap(), None);
        assert_eq!(sanitize_lfs_repo_arg("/", true).unwrap(), None);
        assert_eq!(
            sanitize_lfs_repo_arg("/demo.git", true).unwrap().as_deref(),
            Some("demo.git")
        );

        // Multi-repo rejects empty or `.`.
        assert!(sanitize_lfs_repo_arg(".", false).is_err());
        assert!(sanitize_lfs_repo_arg("", false).is_err());
        assert_eq!(
            sanitize_lfs_repo_arg("/org/demo.git", false)
                .unwrap()
                .as_deref(),
            Some("org/demo.git")
        );

        // Both single-repo and multi-repo reject traversal, query, fragment, backslash, whitespace, control chars.
        for bad in [
            "../secret.git",
            "repo/../secret",
            "repo\\evil",
            "repo?foo=bar",
            "repo#frag",
            "repo name",
            "repo\tname",
            "repo\r\n",
            "repo\0x",
            ".hidden.git",
            "org/.hidden",
            "a//b",
        ] {
            assert!(
                sanitize_lfs_repo_arg(bad, true).is_err(),
                "single-repo must reject {bad:?}"
            );
            assert!(
                sanitize_lfs_repo_arg(bad, false).is_err(),
                "multi-repo must reject {bad:?}"
            );
        }
    }
}
