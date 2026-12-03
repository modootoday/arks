//! Helpers shared by the gh-symmetric client leaves: API calls with raw bodies,
//! `@me`, `[HOST/]OWNER/REPO` and URL arguments, the local repository the command
//! runs in (read in-process with the arks Git crates; never spawns git), body and
//! editor input, and gh's non-TTY text conventions.

use super::{Args, Ctx, Fail, read_input, usage};
use crate::forge::git::GitRepo;
use crate::http_min::http_exchange_bytes;
use serde_json::Value;
use std::path::PathBuf;

/// True when a repository owner or name segment is safe to interpolate into API paths.
fn is_valid_slug_part(part: &str) -> bool {
    !part.is_empty()
        && part != "."
        && part != ".."
        && part
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
}

fn host_to_api_base(scheme: Option<&str>, host: &str) -> Option<String> {
    let host = host.trim();
    if host.is_empty()
        || host
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '?' | '#' | '@' | '/'))
    {
        return None;
    }
    let lower = host.to_ascii_lowercase();
    if lower == "github.com" || lower == "api.github.com" {
        return Some("https://api.github.com".into());
    }
    if let Some(sc) = scheme {
        return Some(format!("{sc}://{host}"));
    }
    if lower.starts_with("127.0.0.1")
        || lower.starts_with("localhost")
        || lower.starts_with("[::1]")
    {
        return Some(format!("http://{host}"));
    }
    Some(format!("https://{host}/api/v3"))
}

/// `(optional_api_base, owner, name)` from `owner/name`, `host/owner/name`, or a forge URL.
pub(crate) fn parse_slug_with_host(s: &str) -> Option<(Option<String>, String, String)> {
    let s = s.trim().trim_end_matches('/').trim_end_matches(".git");
    if s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let (api_base, rest, has_scheme) = if let Some((scheme, after)) = s.split_once("://") {
        let (host, path) = after.split_once('/')?;
        let base = host_to_api_base(Some(scheme), host)?;
        (Some(base), path, true)
    } else {
        (None, s, false)
    };
    let parts: Vec<&str> = rest.split('/').filter(|p| !p.is_empty()).collect();
    let (base, o, n) = match parts.as_slice() {
        [o, n] => (api_base, *o, *n),
        [host, o, n] if !has_scheme => (host_to_api_base(None, host), *o, *n),
        [o, n, ..] => (api_base, *o, *n),
        _ => return None,
    };
    if !is_valid_slug_part(o) || !is_valid_slug_part(n) {
        return None;
    }
    Some((base, o.to_string(), n.to_string()))
}

/// `owner/name` from `owner/name`, `host/owner/name` or a forge URL.
pub(crate) fn parse_slug(s: &str) -> Option<(String, String)> {
    parse_slug_with_host(s).map(|(_, o, n)| (o, n))
}

/// Number from `123`, `#123`, or a URL ending in `/<kind>/123[...]`.
pub(crate) fn parse_number(s: &str) -> Option<u64> {
    let s = s.trim().trim_start_matches('#');
    if let Ok(n) = s.parse() {
        return Some(n);
    }
    let parts: Vec<&str> = s.split(['/', '#', '?']).collect();
    parts
        .windows(2)
        .find(|w| matches!(w[0], "pull" | "pulls" | "issues" | "discussions"))
        .and_then(|w| w[1].parse().ok())
}

/// Repository named in a URL argument (`…/owner/name/pull/1`).
pub(crate) fn url_repo(s: &str) -> Option<(String, String)> {
    let s = s.trim();
    if !s.contains("://") || s.chars().any(|c| c.is_control() || c.is_whitespace()) {
        return None;
    }
    let path = s.split_once("://")?.1.split_once('/')?.1;
    let parts: Vec<&str> = path.split('/').collect();
    match parts.as_slice() {
        [o, n, kind, ..]
            if matches!(*kind, "pull" | "issues" | "releases" | "discussions")
                && is_valid_slug_part(o)
                && is_valid_slug_part(n) =>
        {
            Some((o.to_string(), n.to_string()))
        }
        _ => None,
    }
}

impl Ctx {
    pub fn get(&self, path: &str) -> Result<Value, Fail> {
        self.api("GET", path, None)
    }

    /// Raw exchange (asset bytes, archives, diffs); errors on HTTP ≥ 400.
    pub fn raw(
        &self,
        method: &str,
        path: &str,
        body: Option<&[u8]>,
        content_type: &str,
        accept: &str,
    ) -> Result<Vec<u8>, Fail> {
        let tok = self
            .token
            .as_deref()
            .ok_or_else(|| Fail::Auth("not logged in — arks auth login".into()))?;
        let (code, bytes) = http_exchange_bytes(
            &self.base,
            method,
            path,
            Some(tok),
            body,
            content_type,
            accept,
        )
        .map_err(Fail::Api)?;
        if code >= 400 {
            let v: Value = serde_json::from_slice(&bytes).unwrap_or(Value::Null);
            let msg = v
                .get("message")
                .and_then(Value::as_str)
                .unwrap_or("request failed");
            return Err(Fail::Api(format!("{msg} (HTTP {code})")));
        }
        Ok(bytes)
    }

    /// Login of the authenticated account.
    pub fn me(&self) -> Result<String, Fail> {
        let u = self.get("/user")?;
        Ok(u.get("login")
            .and_then(Value::as_str)
            .unwrap_or("")
            .to_string())
    }

    /// Replace `@me` with the authenticated login.
    pub fn who(&self, s: &str) -> Result<String, Fail> {
        if s == "@me" {
            self.me()
        } else {
            Ok(s.to_string())
        }
    }

    pub fn whos(&self, list: &[String]) -> Result<Vec<String>, Fail> {
        list.iter().map(|s| self.who(s)).collect()
    }

    /// Web URL for a forge path (`/owner/name/pull/1`).
    pub fn web_url(&self, path: &str) -> String {
        let trimmed = self.base.trim_end_matches('/');
        let web_base = if let Some(prefix) = trimmed.strip_suffix("/api/v3") {
            prefix.to_string()
        } else if let Some((scheme, rest)) = trimmed.split_once("://") {
            let (host, tail) = rest
                .split_once('/')
                .map(|(h, t)| (h, format!("/{t}")))
                .unwrap_or((rest, String::new()));
            if host.eq_ignore_ascii_case("api.github.com") {
                format!("{scheme}://github.com{tail}")
            } else {
                trimmed.to_string()
            }
        } else {
            trimmed.to_string()
        };
        format!("{web_base}{path}")
    }

    /// True when the configured API base targets GitHub.com (`api.github.com` or `github.com`).
    pub fn is_github_host(&self) -> bool {
        crate::normalize_forge_host(&self.base) == "github.com"
    }

    /// Execute a GraphQL query or mutation against `/graphql` (or `/api/graphql` on `/api/v3`).
    pub fn graphql(&self, query: &str, variables: Value) -> Result<Value, Fail> {
        let payload = serde_json::json!({ "query": query, "variables": variables });
        let base = self.base.trim_end_matches('/');
        let resp = if let Some(prefix) = base.strip_suffix("/api/v3") {
            let tok = self
                .token
                .as_deref()
                .ok_or_else(|| Fail::Auth("not logged in — arks auth login".into()))?;
            let body = payload.to_string();
            let (code, text) = crate::http_min::http_exchange(
                prefix,
                "POST",
                "/api/graphql",
                Some(tok),
                Some(&body),
            )
            .map_err(Fail::Api)?;
            let v: Value = if text.trim().is_empty() {
                Value::Null
            } else {
                serde_json::from_str(&text).unwrap_or(Value::String(text))
            };
            if code >= 400 {
                let msg = v
                    .get("message")
                    .and_then(Value::as_str)
                    .unwrap_or("request failed");
                return Err(Fail::Api(format!("{msg} (HTTP {code})")));
            }
            v
        } else {
            self.api("POST", "/graphql", Some(&payload))?
        };
        if let Some(errs) = resp.get("errors").and_then(Value::as_array) {
            if !errs.is_empty() {
                let msgs: Vec<&str> = errs
                    .iter()
                    .filter_map(|e| e.get("message").and_then(Value::as_str))
                    .collect();
                let detail = if msgs.is_empty() {
                    resp["errors"].to_string()
                } else {
                    msgs.join("; ")
                };
                return Err(Fail::Api(format!("GraphQL error: {detail}")));
            }
        }
        Ok(resp.get("data").cloned().unwrap_or(Value::Null))
    }
}

/// True when `err` represents an HTTP 404 response across loopback or HTTPS transports.
pub(crate) fn is_http_404(err: &Fail) -> bool {
    matches!(err, Fail::Api(m) if m.contains("HTTP 404"))
}

/// True when `err` represents an HTTP 422 response across loopback or HTTPS transports.
pub(crate) fn is_http_422(err: &Fail) -> bool {
    matches!(err, Fail::Api(m) if m.contains("HTTP 422"))
}

/// The local Git repository the command runs in, read in-process.
pub(crate) struct Local {
    pub repo: GitRepo,
    pub git_dir: PathBuf,
}

impl Local {
    pub fn discover() -> Option<Self> {
        let d = arks_repo::discover(std::env::current_dir().ok()?).ok()?;
        let git_dir = d.git_dir.clone();
        Some(Self {
            repo: GitRepo::open(&git_dir).ok()?,
            git_dir,
        })
    }

    /// Current branch (`None` when detached or unborn without a name).
    pub fn branch(&self) -> Option<String> {
        let head = std::fs::read_to_string(self.git_dir.join("HEAD")).ok()?;
        head.trim()
            .strip_prefix("ref: refs/heads/")
            .map(str::to_string)
    }
}

/// `--body` / `--body-file` (`-` = stdin) → `Some(text)`.
pub(crate) fn body_of(a: &Args<'_>, body: &[&str], file: &[&str]) -> Result<Option<String>, Fail> {
    if let Some(b) = a.get(body) {
        return Ok(Some(b.to_string()));
    }
    match a.get(file) {
        Some(f) => read_input(Some(f)).map(Some),
        None => Ok(None),
    }
}

/// Run the configured editor (`GH_EDITOR`, `VISUAL`, `EDITOR`) on `initial`.
/// arks starts the user's editor only; it never spawns git or gh.
pub(crate) fn edit_text(initial: &str) -> Result<String, Fail> {
    let editor = ["ARKS_EDITOR", "GH_EDITOR", "VISUAL", "EDITOR"]
        .iter()
        .find_map(|k| std::env::var(k).ok().filter(|v| !v.trim().is_empty()))
        .ok_or_else(|| {
            Fail::Usage("--editor needs an editor: set GH_EDITOR, VISUAL or EDITOR".into())
        })?;
    let path = std::env::temp_dir().join(format!(
        "arks-edit-{}-{}.md",
        std::process::id(),
        crate::store::now_secs()
    ));
    std::fs::write(&path, initial)?;
    let mut parts = editor.split_whitespace();
    let prog = parts.next().unwrap_or("vi");
    let status = std::process::Command::new(prog)
        .args(parts)
        .arg(&path)
        .status()
        .map_err(|e| Fail::Usage(format!("could not start editor {prog:?}: {e}")))?;
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let _ = std::fs::remove_file(&path);
    if !status.success() {
        return usage(format!("editor {prog:?} exited with {status}"));
    }
    Ok(text)
}

/// Split editor text into title (first line) and body (the rest).
pub(crate) fn title_body(text: &str) -> (String, String) {
    let mut lines = text.lines();
    let title = lines.next().unwrap_or("").trim().to_string();
    let body = lines.collect::<Vec<_>>().join("\n").trim().to_string();
    (title, body)
}

/// gh upper-case state words (`OPEN`, `CLOSED`, `MERGED`, `DRAFT`).
pub(crate) fn upper(s: &str) -> String {
    s.to_ascii_uppercase()
}

/// `names` of a JSON array of `{name|login}` objects, joined by `", "`.
pub(crate) fn names(v: &Value, key: &str) -> String {
    v.get(key)
        .and_then(Value::as_array)
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    x.get("name")
                        .or_else(|| x.get("login"))
                        .and_then(Value::as_str)
                })
                .collect::<Vec<_>>()
                .join(", ")
        })
        .unwrap_or_default()
}

/// Write the failed input of a `create` to a file gh's `--recover` can read back.
pub(crate) fn save_recover(kind: &str, input: &Value) -> Option<PathBuf> {
    let path = std::env::temp_dir().join(format!(
        "arks-{kind}-create-{}.json",
        crate::store::now_secs()
    ));
    std::fs::write(&path, serde_json::to_vec_pretty(input).ok()?).ok()?;
    Some(path)
}

pub(crate) fn load_recover(path: &str) -> Result<Value, Fail> {
    let raw = std::fs::read_to_string(path)
        .map_err(|e| Fail::Usage(format!("failed to read {path}: {e}")))?;
    serde_json::from_str(&raw).map_err(|e| Fail::Usage(format!("invalid recover file {path}: {e}")))
}

/// Seconds since the epoch for an RFC 3339 UTC timestamp (`2026-01-02T03:04:05Z`).
pub(crate) fn iso_secs(s: &str) -> Option<u64> {
    let b = s.as_bytes();
    if b.len() < 19 {
        return None;
    }
    let num = |a: usize, z: usize| s.get(a..z)?.parse::<i64>().ok();
    let (y, m, d) = (num(0, 4)?, num(5, 7)?, num(8, 10)?);
    let (hh, mm, ss) = (num(11, 13)?, num(14, 16)?, num(17, 19)?);
    let y2 = if m <= 2 { y - 1 } else { y };
    let era = y2.div_euclid(400);
    let yoe = y2 - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    u64::try_from(days * 86_400 + hh * 3_600 + mm * 60 + ss).ok()
}

/// gh-named comment row (`issue view` / `pr view --json comments`) from a forge comment.
pub(crate) fn gh_comment(c: &Value) -> Value {
    serde_json::json!({
        "id": c["node_id"],
        "author": {"login": c["user"]["login"]},
        "authorAssociation": c["author_association"],
        "body": c["body"],
        "createdAt": c["created_at"],
        "url": c["html_url"],
    })
}

/// Add / remove lists of one `issue edit` or `pr edit` (labels, assignees, reviewers).
#[derive(Default)]
pub(crate) struct ListEdits {
    pub labels: (Vec<String>, Vec<String>),
    pub assignees: (Vec<String>, Vec<String>),
    pub reviewers: (Vec<String>, Vec<String>),
}

impl ListEdits {
    pub(crate) fn is_empty(&self) -> bool {
        [&self.labels, &self.assignees, &self.reviewers]
            .iter()
            .all(|(a, r)| a.is_empty() && r.is_empty())
    }

    /// Apply as server-side deltas under `base` (`/repos/o/r/issues/n` or
    /// `/repos/o/r/pulls/n`), removals first, so concurrent editors never drop each
    /// other's changes ([[sot:root/arks-hub-local-multi-agent-pr]] concurrency contract).
    pub(crate) fn apply(&self, ctx: &Ctx, base: &str) -> Result<(), Fail> {
        for name in &self.labels.1 {
            ctx.api("DELETE", &format!("{base}/labels/{}", seg(name)), None)?;
        }
        if !self.labels.0.is_empty() {
            let body = serde_json::json!({"labels": self.labels.0});
            ctx.api("POST", &format!("{base}/labels"), Some(&body))?;
        }
        for (path, key, (add, rm)) in [
            ("assignees", "assignees", &self.assignees),
            ("requested_reviewers", "reviewers", &self.reviewers),
        ] {
            for (method, who) in [("DELETE", rm), ("POST", add)] {
                if !who.is_empty() {
                    let body = serde_json::json!({ key: who });
                    ctx.api(method, &format!("{base}/{path}"), Some(&body))?;
                }
            }
        }
        Ok(())
    }

    /// Apply PR label, assignee, and reviewer edits across local `arks serve` and GitHub REST.
    /// GitHub hosts expose labels and assignees under `/repos/{o}/{r}/issues/{n}` rather than `/pulls/{n}`.
    pub(crate) fn apply_pr(&self, ctx: &Ctx, o: &str, r: &str, num: u64) -> Result<(), Fail> {
        let issue_base = format!("/repos/{o}/{r}/issues/{num}");
        let pr_base = format!("/repos/{o}/{r}/pulls/{num}");
        let prefer_issue =
            ctx.is_github_host() || ctx.base.trim_end_matches('/').ends_with("/api/v3");

        let call_issue_or_pr =
            |method: &str, suffix: &str, body: Option<&Value>| -> Result<(), Fail> {
                if prefer_issue {
                    ctx.api(method, &format!("{issue_base}{suffix}"), body)?;
                    return Ok(());
                }
                match ctx.api(method, &format!("{pr_base}{suffix}"), body) {
                    Ok(_) => Ok(()),
                    Err(e) if is_http_404(&e) => {
                        ctx.api(method, &format!("{issue_base}{suffix}"), body)?;
                        Ok(())
                    }
                    Err(e) => Err(e),
                }
            };

        for name in &self.labels.1 {
            call_issue_or_pr("DELETE", &format!("/labels/{}", seg(name)), None)?;
        }
        if !self.labels.0.is_empty() {
            let body = serde_json::json!({"labels": self.labels.0});
            call_issue_or_pr("POST", "/labels", Some(&body))?;
        }
        for (method, who) in [("DELETE", &self.assignees.1), ("POST", &self.assignees.0)] {
            if !who.is_empty() {
                let body = serde_json::json!({ "assignees": who });
                call_issue_or_pr(method, "/assignees", Some(&body))?;
            }
        }
        for (method, who) in [("DELETE", &self.reviewers.1), ("POST", &self.reviewers.0)] {
            if !who.is_empty() {
                let body = serde_json::json!({ "reviewers": who });
                ctx.api(
                    method,
                    &format!("{pr_base}/requested_reviewers"),
                    Some(&body),
                )?;
            }
        }
        Ok(())
    }
}

/// Percent-encode a query value.
pub(crate) fn enc(s: &str) -> String {
    let mut out = String::new();
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || b"-_.~".contains(&b) {
            out.push(char::from(b));
        } else if b == b' ' {
            out.push('+');
        } else {
            out.push_str(&format!("%{b:02X}"));
        }
    }
    out
}

/// Percent-encode one path segment.
pub(crate) fn seg(s: &str) -> String {
    enc(s).replace('+', "%20")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs_and_numbers() {
        assert_eq!(parse_slug("o/r"), Some(("o".into(), "r".into())));
        assert_eq!(
            parse_slug_with_host("o/r"),
            Some((None, "o".into(), "r".into()))
        );
        assert_eq!(
            parse_slug_with_host("github.com/o/r"),
            Some((
                Some("https://api.github.com".into()),
                "o".into(),
                "r".into()
            ))
        );
        assert_eq!(
            parse_slug_with_host("host.example/o/r"),
            Some((
                Some("https://host.example/api/v3".into()),
                "o".into(),
                "r".into()
            ))
        );
        assert_eq!(
            parse_slug_with_host("http://127.0.0.1:9/o/r.git"),
            Some((Some("http://127.0.0.1:9".into()), "o".into(), "r".into()))
        );
        assert_eq!(parse_slug("nope"), None);
        assert_eq!(parse_number("#12"), Some(12));
        assert_eq!(parse_number("http://h/o/r/pull/7/files"), Some(7));
        assert_eq!(
            url_repo("http://h/o/r/issues/3"),
            Some(("o".into(), "r".into()))
        );
        assert_eq!(enc("a b/c"), "a+b%2Fc");
        assert_eq!(iso_secs("2023-11-14T22:13:20Z"), Some(1_700_000_000));
        assert_eq!(
            iso_secs(&crate::forge::iso8601(951_782_400)),
            Some(951_782_400)
        );
    }

    #[test]
    fn web_url_normalizes_github_and_ghes_bases() {
        let mk = |base: &str| Ctx {
            base: base.to_string(),
            token: None,
            default_repo: None,
        };
        assert_eq!(
            mk("https://api.github.com").web_url("/o/r/pull/591"),
            "https://github.com/o/r/pull/591"
        );
        assert_eq!(
            mk("https://api.github.com/").web_url("/o/r/pull/591"),
            "https://github.com/o/r/pull/591"
        );
        assert_eq!(
            mk("http://api.github.com").web_url("/o/r/pull/591"),
            "http://github.com/o/r/pull/591"
        );
        assert_eq!(
            mk("https://ghe.example.com/api/v3").web_url("/o/r/pull/591"),
            "https://ghe.example.com/o/r/pull/591"
        );
        assert_eq!(
            mk("http://127.0.0.1:3920").web_url("/o/r/pull/591"),
            "http://127.0.0.1:3920/o/r/pull/591"
        );
        assert!(mk("https://api.github.com").is_github_host());
        assert!(mk("https://github.com").is_github_host());
        assert!(!mk("http://127.0.0.1:3920").is_github_host());
    }

    #[test]
    fn is_http_404_matches_loopback_and_https_errors() {
        assert!(is_http_404(&Fail::Api("Not Found (HTTP 404)".into())));
        assert!(is_http_404(&Fail::Api(
            "https Partial request HTTP 404 for https://api.github.com/x".into()
        )));
        assert!(is_http_404(&Fail::Api(
            "HTTPS request HTTP 404 for https://api.github.com/x".into()
        )));
        assert!(!is_http_404(&Fail::Api(
            "Validation Failed (HTTP 422)".into()
        )));
    }

    #[test]
    fn parse_slug_and_url_repo_reject_traversal_and_header_injection() {
        for bad in [
            "../evil",
            "owner/..",
            "owner/.",
            "owner/repo?admin=true",
            "owner/repo#frag",
            "owner/repo\r\nX-Injected: 1",
            "owner/repo with space",
            "https://github.com/../../admin/pull/1",
            "https://github.com/owner/repo%2f../pull/1",
        ] {
            assert_eq!(parse_slug(bad), None, "parse_slug must reject {bad:?}");
            assert_eq!(url_repo(bad), None, "url_repo must reject {bad:?}");
        }
        assert_eq!(
            parse_slug("my_org/my-repo.rs"),
            Some(("my_org".into(), "my-repo.rs".into()))
        );
        assert_eq!(
            url_repo("https://github.com/modootoday/arks/pull/642"),
            Some(("modootoday".into(), "arks".into()))
        );

        // Verify loopback HTTP exchange rejects CRLF injection and never echoes token.
        let secret = "ghp_SUPERSECRETTOKEN\r\nX-Evil: 1";
        let err = crate::http_min::http_exchange_bytes(
            "http://127.0.0.1:9",
            "GET",
            "/repos/o/r",
            Some(secret),
            None,
            "application/json",
            "application/json",
        )
        .unwrap_err();
        assert!(err.contains("control character"), "{err}");
        assert!(
            !err.contains("SUPERSECRETTOKEN"),
            "token leaked in error: {err}"
        );
        let path_err = crate::http_min::http_exchange_bytes(
            "http://127.0.0.1:9",
            "GET",
            "/repos/o/r HTTP/1.1\r\nX-Smuggled: 1",
            Some("tok"),
            None,
            "application/json",
            "application/json",
        )
        .unwrap_err();
        assert!(path_err.contains("control character"), "{path_err}");
    }
}
