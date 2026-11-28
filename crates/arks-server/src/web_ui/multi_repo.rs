//! Multi-repository self-hosting handler (`arks serve --root <repos_dir>`).
//!
//! Serves a Forge Dashboard at `/`, creates bare repositories via `POST /new-repo`
//! (zero `git` subprocess), and routes `/<repo>/...` for both the embedded Web UI
//! and Git Smart HTTP (`/<repo>.git/info/refs`, `git-upload-pack`, `git-receive-pack`).

use super::store::parse_form_urlencoded;
use super::{WEB_UI_CSP, handle_web_ui_with_actions, html_escape, redirect_see_other};
use crate::http::{HttpRequest, HttpResponse, handle_smart_http_auth_opts};
use crate::serve::PageHandler;
use arks_repo::Repository;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn is_valid_repo_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 80
        && !name.starts_with('.')
        && !name.contains("..")
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

fn resolve_repo_git_dir(root: &Path, name: &str) -> Option<PathBuf> {
    let bare_name = name.trim_end_matches(".git");
    if !is_valid_repo_name(bare_name) {
        return None;
    }
    let bare = root.join(format!("{bare_name}.git"));
    if bare.join("HEAD").is_file() {
        return Some(bare);
    }
    let non_bare = root.join(bare_name).join(".git");
    if non_bare.join("HEAD").is_file() {
        return Some(non_bare);
    }
    let direct = root.join(bare_name);
    if direct.join("HEAD").is_file() {
        return Some(direct);
    }
    None
}

fn list_repos(root: &Path) -> Vec<(String, PathBuf, String)> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(root) else {
        return out;
    };
    for ent in rd.flatten() {
        let path = ent.path();
        if !path.is_dir() {
            continue;
        }
        let raw_name = ent.file_name().to_string_lossy().into_owned();
        if raw_name.starts_with('.') {
            continue;
        }
        let git_dir = if path.join("HEAD").is_file() {
            path.clone()
        } else if path.join(".git").join("HEAD").is_file() {
            path.join(".git")
        } else {
            continue;
        };
        let display = raw_name.trim_end_matches(".git").to_string();
        let desc = fs::read_to_string(git_dir.join("description"))
            .ok()
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty() && !s.starts_with("Unnamed repository"))
            .unwrap_or_else(|| "Self-hosted Git repository".into());
        out.push((display, git_dir, desc));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Initialize a standards-compliant bare Git repository purely in Rust (zero `git` spawn).
pub fn init_bare_repo(root: &Path, name: &str, description: &str) -> Result<PathBuf, String> {
    let clean = name.trim().trim_end_matches(".git");
    if !is_valid_repo_name(clean) {
        return Err("Invalid repository name (use alphanumeric, '-', '_', '.')".into());
    }
    let target = root.join(format!("{clean}.git"));
    if target.exists() {
        return Err(format!("Repository '{clean}' already exists"));
    }
    fs::create_dir_all(target.join("objects").join("info")).map_err(|e| e.to_string())?;
    fs::create_dir_all(target.join("objects").join("pack")).map_err(|e| e.to_string())?;
    fs::create_dir_all(target.join("refs").join("heads")).map_err(|e| e.to_string())?;
    fs::create_dir_all(target.join("refs").join("tags")).map_err(|e| e.to_string())?;
    fs::write(target.join("HEAD"), "ref: refs/heads/main\n").map_err(|e| e.to_string())?;
    fs::write(
        target.join("config"),
        "[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = true\n[http]\n\treceivepack = true\n",
    )
    .map_err(|e| e.to_string())?;
    let desc = if description.trim().is_empty() {
        format!("{clean} — served by arks")
    } else {
        description.trim().to_string()
    };
    fs::write(target.join("description"), format!("{desc}\n")).map_err(|e| e.to_string())?;
    Ok(target)
}

/// Build a [`PageHandler`] serving multiple Git repositories under `root_dir`.
pub fn multi_repo_page_handler(
    root_dir: impl Into<PathBuf>,
    allow_local_actions: bool,
) -> PageHandler {
    let root = root_dir.into();
    Arc::new(move |req: &HttpRequest| handle_multi_repo(&root, req, allow_local_actions))
}

pub fn handle_multi_repo(
    root: &Path,
    req: &HttpRequest,
    allow_local_actions: bool,
) -> Option<HttpResponse> {
    let path = req.path.as_str();
    let host = req.host.as_deref().unwrap_or("127.0.0.1:8080");

    if req.method == "GET" && (path == "/" || path.is_empty()) {
        return Some(render_dashboard(root, host));
    }
    if req.method == "POST" && path == "/new-repo" {
        let form = parse_form_urlencoded(&req.body);
        let name = form.get("name").map(|s| s.trim()).unwrap_or("");
        let desc = form.get("description").map(|s| s.trim()).unwrap_or("");
        return match init_bare_repo(root, name, desc) {
            Ok(_) => {
                let clean = name.trim().trim_end_matches(".git");
                Some(redirect_see_other(&format!("/{clean}/")))
            }
            Err(e) => Some(HttpResponse {
                status: 400,
                content_type: "text/plain; charset=utf-8".into(),
                body: format!("Failed to create repository: {e}\n").into_bytes(),
                www_authenticate: None,
                extra_headers: vec![("Content-Security-Policy".into(), WEB_UI_CSP.into())],
            }),
        };
    }

    // Shared static assets at root (`/style.css`, `/assets/*`, `/favicon.svg`).
    if req.method == "GET" && path == "/style.css" {
        return Some(HttpResponse {
            status: 200,
            content_type: "text/css; charset=utf-8".into(),
            body: super::STYLESHEET.as_bytes().to_vec(),
            www_authenticate: None,
            extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
        });
    }
    if req.method == "GET" && path == "/favicon.svg" {
        return Some(HttpResponse {
            status: 200,
            content_type: "image/svg+xml".into(),
            body: super::FAVICON_SVG.as_bytes().to_vec(),
            www_authenticate: None,
            extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
        });
    }
    if req.method == "GET" && path.starts_with("/assets/") {
        if let Some((_, first_git, _)) = list_repos(root).into_iter().next() {
            return handle_web_ui_with_actions(&first_git, req, allow_local_actions);
        }
    }

    // Route `/<repo>[.git]/<subpath>` to the matching repository.
    let trimmed = path.strip_prefix('/').unwrap_or(path);
    let (repo_seg, rest) = match trimmed.split_once('/') {
        Some((r, p)) => (r, format!("/{p}")),
        None => (trimmed, "/".to_string()),
    };
    let git_dir = resolve_repo_git_dir(root, repo_seg)?;

    let mut sub_req = req.clone();
    sub_req.path = rest.clone();

    // Git Smart/Dumb HTTP & LFS traffic for `/<repo>.git/...`
    if rest.contains("/info/refs")
        || rest.contains("/info/lfs/")
        || rest.contains("/git-upload-pack")
        || rest.contains("/git-receive-pack")
        || rest.starts_with("/objects/")
        || rest == "/HEAD"
    {
        let is_write = rest.contains("/git-receive-pack")
            || (rest.contains("/info/refs") && sub_req.query.contains("git-receive-pack"));
        if let Err(denied) = super::auth_api::check_git_http_auth(&git_dir, &sub_req, is_write) {
            return Some(denied);
        }
        let Ok(mut repo) = Repository::open(&git_dir) else {
            return Some(HttpResponse {
                status: 500,
                content_type: "text/plain".into(),
                body: b"repository open failed\n".to_vec(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            });
        };
        return match handle_smart_http_auth_opts(&mut repo, &sub_req, None, true, "http") {
            Ok(resp) => Some(resp),
            Err(e) => Some(HttpResponse {
                status: 500,
                content_type: "text/plain".into(),
                body: format!("{e}\n").into_bytes(),
                www_authenticate: None,
                extra_headers: Vec::new(),
            }),
        };
    }

    let prefix = format!("/{}", repo_seg.trim_end_matches(".git"));
    handle_web_ui_with_actions(&git_dir, &sub_req, allow_local_actions)
        .map(|resp| rewrite_response_for_repo_prefix(resp, &prefix))
}

/// Rewrite root-relative links, forms, HTMX attributes, and `Location` redirects so every
/// intra-repository navigation stays scoped under `/<repo>/...` while root static assets
/// (`/style.css`, `/assets/*`, `/favicon.svg`) stay shared at `/`.
pub(crate) fn rewrite_response_for_repo_prefix(
    mut resp: HttpResponse,
    prefix: &str,
) -> HttpResponse {
    for (k, v) in &mut resp.extra_headers {
        if k.eq_ignore_ascii_case("location") {
            *v = rewrite_repo_prefix_location(v, prefix);
        }
    }
    if resp.content_type.starts_with("text/html") {
        if let Ok(html) = String::from_utf8(resp.body.clone()) {
            resp.body = rewrite_repo_prefix_html(&html, prefix).into_bytes();
        }
    }
    resp
}

fn is_shared_root_asset(path: &str) -> bool {
    path == "/style.css"
        || path == "/favicon.svg"
        || path.starts_with("/assets/")
        || path.starts_with("//")
}

pub(crate) fn rewrite_repo_prefix_location(loc: &str, prefix: &str) -> String {
    if !loc.starts_with('/')
        || is_shared_root_asset(loc)
        || loc.starts_with(&format!("{prefix}/"))
        || loc == prefix
    {
        return loc.to_string();
    }
    format!("{prefix}{loc}")
}

pub(crate) fn rewrite_repo_prefix_html(html: &str, prefix: &str) -> String {
    let mut out = html.to_string();
    for attr in ["href=\"/", "action=\"/", "hx-get=\"/", "hx-post=\"/"] {
        let mut rebuilt = String::with_capacity(out.len() + 256);
        let mut rest = out.as_str();
        while let Some(pos) = rest.find(attr) {
            rebuilt.push_str(&rest[..pos]);
            let after_quote = &rest[pos + attr.len() - 1..]; // starts with '/'
            let end_quote = after_quote.find('"').unwrap_or(after_quote.len());
            let target = &after_quote[..end_quote];
            let attr_prefix = &attr[..attr.len() - 1]; // e.g. `href="`
            rebuilt.push_str(attr_prefix);
            if is_shared_root_asset(target)
                || target == prefix
                || target.starts_with(&format!("{prefix}/"))
            {
                rebuilt.push_str(target);
            } else {
                rebuilt.push_str(prefix);
                rebuilt.push_str(target);
            }
            rest = &after_quote[end_quote..];
        }
        rebuilt.push_str(rest);
        out = rebuilt;
    }
    out
}

fn render_dashboard(root: &Path, host: &str) -> HttpResponse {
    let repos = list_repos(root);
    let mut rows = String::new();
    for (name, _, desc) in &repos {
        let clone_url = format!("http://{host}/{name}.git");
        rows.push_str(&format!(
            "<tr><td><a href=\"/{}/\"><strong>{}</strong></a>\
             <div class=\"muted\">{}</div></td>\
             <td class=\"mono\" style=\"font-size:12px\"><code>arks clone {}</code></td>\
             <td style=\"text-align:right\"><a class=\"btn\" href=\"/{}/\">Open</a></td></tr>",
            html_escape(name),
            html_escape(name),
            html_escape(desc),
            html_escape(&clone_url),
            html_escape(name),
        ));
    }
    if rows.is_empty() {
        rows.push_str(
            "<tr><td colspan=\"3\" class=\"muted\">No repositories yet. Create your first repository below.</td></tr>",
        );
    }
    let html = format!(
        "<!doctype html><html lang=\"en\" data-theme=\"dark\"><head><meta charset=\"utf-8\">\
         <meta name=\"viewport\" content=\"width=device-width,initial-scale=1\">\
         <title>arks Multi-Repo Forge</title>\
         <link rel=\"stylesheet\" href=\"/style.css\"></head><body>\
         <main style=\"max-width:960px;margin:24px auto;padding:0 16px\">\
           <h1>arks Multi-Repo Forge <span class=\"badge badge-green\">{} repos</span></h1>\
           <div class=\"card\"><div class=\"card-header\"><strong>Repositories</strong></div>\
           <table class=\"tree-table\">{rows}</table></div>\
           <div class=\"card\" style=\"margin-top:16px\"><div class=\"card-header\"><strong>New Repository</strong></div>\
           <form class=\"card-body\" method=\"post\" action=\"/new-repo\" style=\"display:flex;gap:8px;flex-wrap:wrap\">\
             <input class=\"input\" type=\"text\" name=\"name\" placeholder=\"Repository name (e.g. backend)\" required />\
             <input class=\"input\" type=\"text\" name=\"description\" placeholder=\"Description (optional)\" style=\"flex:2\" />\
             <button class=\"btn btn-primary\" type=\"submit\">Create Repository</button>\
           </form></div>\
         </main></body></html>",
        repos.len()
    );
    HttpResponse {
        status: 200,
        content_type: "text/html; charset=utf-8".into(),
        body: html.into_bytes(),
        www_authenticate: None,
        extra_headers: vec![
            ("Content-Security-Policy".into(), WEB_UI_CSP.into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
    }
}
