//! Wave 4 Self-Hosted Forge features:
//! - PR Creation (`GET/POST /pulls/new`) & Inline Line-by-Line Code Review Comments
//! - Self-Hosted Releases & Binary Asset Upload/Download with SHA-256
//! - Webhooks with Pure-Rust HMAC-SHA256 Signing (`X-Arks-Signature-256`) & Delivery Logs
//! - Branch Protection Rules UI & Live Delete Protection Enforcement

use super::code::render_safe_markdown_with_mount;
use super::store::{
    BranchRule, ForgeStore, InlineComment, PullRequestRecord, ReleaseAsset, ReleaseRecord,
    WebhookDelivery, WebhookRecord, now_unix, parse_form_urlencoded,
};
use super::{ActiveTab, RepoContext, format_timestamp, html_escape, render_page};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use sha2::{Digest, Sha256};
use std::fs;
use std::net::ToSocketAddrs;

fn sha256_hex(data: &[u8]) -> String {
    let d = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
}

/// Pure-Rust RFC 2104 HMAC-SHA256 hex digest (zero external crates).
pub fn hmac_sha256_hex(secret: &[u8], message: &[u8]) -> String {
    const BLOCK: usize = 64;
    let mut key = [0u8; BLOCK];
    if secret.len() > BLOCK {
        let h = Sha256::digest(secret);
        key[..32].copy_from_slice(&h);
    } else {
        key[..secret.len()].copy_from_slice(secret);
    }
    let mut ipad = [0x36u8; BLOCK];
    let mut opad = [0x5cu8; BLOCK];
    for i in 0..BLOCK {
        ipad[i] ^= key[i];
        opad[i] ^= key[i];
    }
    let mut inner = Sha256::new();
    inner.update(ipad);
    inner.update(message);
    let inner_hash = inner.finalize();

    let mut outer = Sha256::new();
    outer.update(opad);
    outer.update(inner_hash);
    let digest = outer.finalize();
    let mut out = String::with_capacity(64);
    for b in digest {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

/// Render `GET /pulls/new` form to open a Pull Request with title, body, head/base, and draft toggle.
pub fn render_new_pr(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let mut branch_opts = String::new();
    for (b, _) in &ctx.branches {
        branch_opts.push_str(&format!(
            "<option value=\"{}\">{}</option>",
            html_escape(b),
            html_escape(b)
        ));
    }
    let pr_tpl = resolve_pull_request_template(repo, &ctx.default_branch)
        .map(|(_, content)| content)
        .unwrap_or_default();
    let body = format!(
        "<div class=\"toolbar\"><a href=\"{m}/pulls\">← Pull Requests</a> <strong>New Pull Request</strong></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Open Pull Request</strong></div>\
         <form class=\"card-body u-stack u-gap-25\" method=\"post\" action=\"{m}/pulls/new\">\
           {csrf}\
           <div class=\"u-flex u-gap-2 u-wrap\">\
             <label>Base: <select class=\"input\" name=\"base_branch\">{branch_opts}</select></label>\
             <label>Compare: <select class=\"input\" name=\"head_branch\">{branch_opts}</select></label>\
             <label class=\"u-flex u-items-center u-gap-xs\"><input type=\"checkbox\" name=\"draft\" value=\"1\" /> Draft PR</label>\
           </div>\
           <input class=\"input\" type=\"text\" name=\"title\" placeholder=\"Pull request title\" required />\
           <textarea class=\"input\" name=\"body\" rows=\"5\" placeholder=\"Describe your changes...\">{}</textarea>\
           <div class=\"u-flex u-gap-2\">\
             <input class=\"input\" type=\"text\" name=\"author\" placeholder=\"Author (default: operator)\" />\
             <button class=\"btn btn-primary\" type=\"submit\">Create Pull Request</button>\
           </div>\
         </form></div>",
        html_escape(&pr_tpl),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Pulls,
        &format!("New Pull Request — {}", ctx.name),
        &body,
    )
}

fn normalize_symmetric_rel(raw: &str) -> Option<String> {
    let trimmed_ws = raw.trim();
    if trimmed_ws.starts_with('/') {
        return None;
    }
    let trimmed = trimmed_ws.trim_end_matches('/');
    if trimmed.is_empty()
        || trimmed.contains('\\')
        || trimmed.contains('\0')
        || trimmed
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    Some(trimmed.to_string())
}

/// Resolve a declarative repository file at `rev` in strict precedence order:
/// 1. `.arks/<rel>`
/// 2. `.github/<rel>`
/// 3. `<rel>` (repository root)
///
/// Returns `(matched_path, utf8_content)`.
pub fn resolve_symmetric_repo_file_at_rev(
    repo: &Repository,
    rev: &str,
    rel: &str,
) -> Option<(String, String)> {
    let clean = normalize_symmetric_rel(rel)?;
    let oid = super::resolve_rev_oid(repo, rev)?;
    let tree_map = arks_repo::commit_tree_map(repo, &oid).ok()?;
    let candidates = [format!(".arks/{clean}"), format!(".github/{clean}"), clean];
    for path in candidates {
        if let Some(blob_oid) = tree_map.get(&path) {
            if let Some(bytes) = super::load_blob(repo, blob_oid) {
                return Some((path, String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
    }
    None
}

/// Resolve a declarative repository file from the repository `HEAD` commit tree
/// in strict precedence order: `.arks/<rel>` -> `.github/<rel>` -> `<rel>`.
///
/// Returns `(matched_path, utf8_content)`.
pub fn resolve_symmetric_repo_file(repo: &Repository, rel: &str) -> Option<(String, String)> {
    resolve_symmetric_repo_file_at_rev(repo, "HEAD", rel)
}

/// List entries under `.arks/<dir_rel>` merged with `.github/<dir_rel>` (and root
/// `<dir_rel>` if present) at `rev`, with `.arks/` winning on filename collision.
///
/// Returns `(matched_repo_path, utf8_content)` sorted deterministically by relative child path.
pub fn list_symmetric_repo_dir_at_rev(
    repo: &Repository,
    rev: &str,
    dir_rel: &str,
) -> Vec<(String, String)> {
    let Some(clean_dir) = normalize_symmetric_rel(dir_rel) else {
        return Vec::new();
    };
    let Some(oid) = super::resolve_rev_oid(repo, rev) else {
        return Vec::new();
    };
    let Ok(tree_map) = arks_repo::commit_tree_map(repo, &oid) else {
        return Vec::new();
    };
    let mut merged: std::collections::BTreeMap<String, (String, String)> =
        std::collections::BTreeMap::new();
    let prefixes = [
        format!(".arks/{clean_dir}/"),
        format!(".github/{clean_dir}/"),
        format!("{clean_dir}/"),
    ];
    for prefix in prefixes {
        for (repo_path, blob_oid) in &tree_map {
            let Some(child_rel) = repo_path.strip_prefix(&prefix) else {
                continue;
            };
            if child_rel.is_empty() || merged.contains_key(child_rel) {
                continue;
            }
            if let Some(bytes) = super::load_blob(repo, blob_oid) {
                merged.insert(
                    child_rel.to_string(),
                    (
                        repo_path.clone(),
                        String::from_utf8_lossy(&bytes).into_owned(),
                    ),
                );
            }
        }
    }
    merged.into_values().collect()
}

/// List entries under `.arks/<dir_rel>` merged with `.github/<dir_rel>` (and root
/// `<dir_rel>` if present) from the repository `HEAD` commit tree, with `.arks/`
/// winning on filename collision.
pub fn list_symmetric_repo_dir(repo: &Repository, dir_rel: &str) -> Vec<(String, String)> {
    list_symmetric_repo_dir_at_rev(repo, "HEAD", dir_rel)
}

/// Resolve the default Pull Request template at `rev`, checking single-file
/// `PULL_REQUEST_TEMPLATE.md` first (`.arks/` -> `.github/` -> root) and then
/// directory entries `PULL_REQUEST_TEMPLATE/*.md` (`.arks/` -> `.github/` -> root).
pub fn resolve_pull_request_template(repo: &Repository, rev: &str) -> Option<(String, String)> {
    if let Some(found) = resolve_symmetric_repo_file_at_rev(repo, rev, "PULL_REQUEST_TEMPLATE.md") {
        return Some(found);
    }
    list_symmetric_repo_dir_at_rev(repo, rev, "PULL_REQUEST_TEMPLATE")
        .into_iter()
        .find(|(path, _)| path.ends_with(".md"))
}

/// List all Pull Request templates (`PULL_REQUEST_TEMPLATE.md` and `PULL_REQUEST_TEMPLATE/*.md`)
/// at `rev` with strict `.arks/` -> `.github/` -> root precedence.
pub fn list_pull_request_templates(repo: &Repository, rev: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if let Some(single) = resolve_symmetric_repo_file_at_rev(repo, rev, "PULL_REQUEST_TEMPLATE.md")
    {
        out.push(single);
    }
    for (path, body) in list_symmetric_repo_dir_at_rev(repo, rev, "PULL_REQUEST_TEMPLATE") {
        if path.ends_with(".md") {
            out.push((path, body));
        }
    }
    out
}

/// List all Issue templates under `ISSUE_TEMPLATE/{*.md,*.yml,*.yaml,config.yml}` at `rev`,
/// merging `.arks/ISSUE_TEMPLATE/` and `.github/ISSUE_TEMPLATE/` with `.arks/` winning on collision.
pub fn list_issue_templates(repo: &Repository, rev: &str) -> Vec<(String, String)> {
    list_symmetric_repo_dir_at_rev(repo, rev, "ISSUE_TEMPLATE")
        .into_iter()
        .filter(|(path, _)| {
            path.ends_with(".md") || path.ends_with(".yml") || path.ends_with(".yaml")
        })
        .collect()
}

/// Resolve repository `CODEOWNERS` in strict `.arks/` -> `.github/` -> root precedence.
pub fn resolve_codeowners(repo: &Repository) -> Option<(String, String)> {
    resolve_symmetric_repo_file(repo, "CODEOWNERS")
}

/// Resolve repository `SECURITY.md` in strict `.arks/` -> `.github/` -> root precedence.
pub fn resolve_security_policy(repo: &Repository) -> Option<(String, String)> {
    resolve_symmetric_repo_file(repo, "SECURITY.md")
}

/// Resolve repository `CONTRIBUTING.md` in strict `.arks/` -> `.github/` -> root precedence.
pub fn resolve_contributing_guide(repo: &Repository) -> Option<(String, String)> {
    resolve_symmetric_repo_file(repo, "CONTRIBUTING.md")
}

/// Resolve repository `FUNDING.yml` in strict `.arks/` -> `.github/` -> root precedence.
pub fn resolve_funding_config(repo: &Repository) -> Option<(String, String)> {
    resolve_symmetric_repo_file(repo, "FUNDING.yml")
}

/// Resolve a local reusable composite action (`actions/<name>/action.{yml,yaml}`) at `rev`
/// in strict `.arks/` -> `.github/` -> root precedence.
pub fn resolve_local_composite_action_at_rev(
    repo: &Repository,
    rev: &str,
    action_name: &str,
) -> Option<(String, String)> {
    let clean = normalize_symmetric_rel(action_name)?;
    let oid = super::resolve_rev_oid(repo, rev)?;
    let tree_map = arks_repo::commit_tree_map(repo, &oid).ok()?;
    let candidates = [
        format!(".arks/actions/{clean}/action.yml"),
        format!(".arks/actions/{clean}/action.yaml"),
        format!(".github/actions/{clean}/action.yml"),
        format!(".github/actions/{clean}/action.yaml"),
        format!("actions/{clean}/action.yml"),
        format!("actions/{clean}/action.yaml"),
    ];
    for path in candidates {
        if let Some(blob_oid) = tree_map.get(&path) {
            if let Some(bytes) = super::load_blob(repo, blob_oid) {
                return Some((path, String::from_utf8_lossy(&bytes).into_owned()));
            }
        }
    }
    None
}

/// Resolve a local reusable composite action (`actions/<name>/action.{yml,yaml}`) from `HEAD`
/// in strict `.arks/` -> `.github/` -> root precedence.
pub fn resolve_local_composite_action(
    repo: &Repository,
    action_name: &str,
) -> Option<(String, String)> {
    resolve_local_composite_action_at_rev(repo, "HEAD", action_name)
}

/// Handle `POST /pulls/new`.
pub fn handle_create_pr(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let title = form.get("title").map(|s| s.trim()).unwrap_or("");
    let head = form.get("head_branch").map(|s| s.trim()).unwrap_or("");
    let base = form
        .get("base_branch")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&ctx.default_branch);
    if title.is_empty() || head.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Pulls,
            "Invalid PR",
            "Title and head branch are required.",
        );
    }
    let body = form.get("body").cloned().unwrap_or_default();
    let draft = form.get("draft").map(String::as_str) == Some("1");
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("operator")
        .to_string();

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let num = store.next_pr_number.max(1);
    store.next_pr_number = num + 1;
    store.pull_requests.push(PullRequestRecord {
        number: num,
        title: title.to_string(),
        body,
        head_branch: head.to_string(),
        base_branch: base.to_string(),
        draft,
        state: "open".into(),
        author,
        created_at: now_unix(),
        inline_comments: Vec::new(),
        reviewers: Vec::new(),
    });
    let _ = store.commit();
    ctx.redirect(&format!("/pulls/{head}"))
}

/// Handle `POST /pulls/<branch>/inline-comment` attaching a line-specific review comment.
pub fn handle_inline_comment(
    repo: &Repository,
    ctx: &RepoContext,
    branch: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let file_path = form.get("path").map(|s| s.trim()).unwrap_or("");
    let line: usize = form
        .get("line")
        .and_then(|s| s.trim().parse().ok())
        .unwrap_or(1);
    let body = form.get("body").map(|s| s.trim()).unwrap_or("");
    if file_path.is_empty() || body.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Pulls,
            "Invalid inline comment",
            "Path and comment body are required.",
        );
    }
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("operator")
        .to_string();

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if !store.pull_requests.iter().any(|p| p.head_branch == branch) {
        let num = store.next_pr_number.max(1);
        store.next_pr_number = num + 1;
        store.pull_requests.push(PullRequestRecord {
            number: num,
            title: format!("Merge {branch} into {}", ctx.default_branch),
            body: String::new(),
            head_branch: branch.to_string(),
            base_branch: ctx.default_branch.clone(),
            draft: false,
            state: "open".into(),
            author: author.clone(),
            created_at: now_unix(),
            inline_comments: Vec::new(),
            reviewers: Vec::new(),
        });
    }
    if let Some(pr) = store
        .pull_requests
        .iter_mut()
        .find(|p| p.head_branch == branch)
    {
        let next_id = pr.inline_comments.iter().map(|c| c.id).max().unwrap_or(0) + 1;
        pr.inline_comments.push(InlineComment {
            id: next_id,
            path: file_path.to_string(),
            line,
            author,
            body: body.to_string(),
            resolved: false,
            created_at: now_unix(),
        });
    }
    let _ = store.commit();
    ctx.redirect(&format!("/pulls/{branch}"))
}

/// Handle `POST /pulls/<branch>/inline-comment/<id>/resolve`.
pub fn handle_resolve_inline(
    repo: &Repository,
    ctx: &RepoContext,
    branch: &str,
    id_str: &str,
) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let mut store = ForgeStore::lock_mut(repo.common_dir());
        if let Some(pr) = store
            .pull_requests
            .iter_mut()
            .find(|p| p.head_branch == branch)
        {
            if let Some(c) = pr.inline_comments.iter_mut().find(|c| c.id == id) {
                c.resolved = !c.resolved;
            }
        }
        let _ = store.commit();
    }
    ctx.redirect(&format!("/pulls/{branch}"))
}

/// Render `GET /releases` with release notes, downloadable binary assets (SHA-256), and creation form.
pub fn render_releases(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let mut cards = String::new();
    for rel in store.releases.iter().rev() {
        let badges = format!(
            "{}{}",
            if rel.draft {
                " <span class=\"badge\">Draft</span>"
            } else {
                ""
            },
            if rel.prerelease {
                " <span class=\"badge badge-purple\">Pre-release</span>"
            } else {
                ""
            }
        );
        let mut asset_rows = String::new();
        for a in &rel.assets {
            asset_rows.push_str(&format!(
                "<tr><td><a href=\"{m}/releases/{}/assets/{}\"><strong>{}</strong></a></td>\
                 <td class=\"muted\">{} B</td>\
                 <td class=\"muted mono u-text-xs\">sha256:{}</td></tr>",
                rel.id,
                html_escape(&a.name),
                html_escape(&a.name),
                a.size,
                html_escape(&a.sha256[..16]),
            ));
        }
        if asset_rows.is_empty() {
            asset_rows.push_str(
                "<tr><td colspan=\"3\" class=\"muted\">No binary assets uploaded yet.</td></tr>",
            );
        }
        let notes_html = render_safe_markdown_with_mount(&rel.notes, m);
        cards.push_str(&format!(
            "<div class=\"card\"><div class=\"card-header\">\
               <span><span class=\"badge badge-green\">{}</span> <strong>{}</strong>{badges}</span>\
               <span class=\"muted\">by {} · {}</span></div>\
             <div class=\"card-body readme-body\">{notes_html}</div>\
             <table class=\"tree-table\">{asset_rows}</table>\
             <form class=\"card-body u-flex u-gap-2 u-wrap\" method=\"post\" action=\"{m}/releases/{}/assets\">\
               {csrf}\
               <input class=\"input\" type=\"text\" name=\"name\" placeholder=\"Asset filename (e.g. arks.tar.gz)\" required />\
               <input class=\"input u-grow-2\" type=\"text\" name=\"content\" placeholder=\"Asset payload\" required />\
               <button class=\"btn\" type=\"submit\">Upload Asset</button>\
             </form></div>",
            html_escape(&rel.tag),
            html_escape(&rel.title),
            html_escape(&rel.author),
            html_escape(&format_timestamp(rel.created_at)),
            rel.id,
        ));
    }
    if cards.is_empty() {
        cards = "<div class=\"card\"><div class=\"card-body muted\">No releases published yet.</div></div>".into();
    }

    let body = format!(
        "<div class=\"toolbar\"><strong>Releases &amp; Assets</strong>\
         <span class=\"badge badge-green\">{} releases</span></div>\
         {cards}\
         <div class=\"card\"><div class=\"card-header\"><strong>Draft a New Release</strong></div>\
         <form class=\"card-body u-stack u-gap-25\" method=\"post\" action=\"{m}/releases\">\
           {csrf}\
           <div class=\"u-flex u-gap-2 u-wrap\">\
             <input class=\"input\" type=\"text\" name=\"tag\" placeholder=\"Tag (e.g. v0.3.0)\" required />\
             <input class=\"input u-grow-2\" type=\"text\" name=\"title\" placeholder=\"Release title\" required />\
             <label><input type=\"checkbox\" name=\"prerelease\" value=\"1\" /> Pre-release</label>\
           </div>\
           <textarea class=\"input\" name=\"notes\" rows=\"4\" placeholder=\"Release notes (GFM Markdown)...\"></textarea>\
           <button class=\"btn btn-primary\" type=\"submit\">Publish Release</button>\
         </form></div>",
        store.releases.len()
    );
    render_page(
        200,
        ctx,
        ActiveTab::Code,
        &format!("Releases — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /releases`.
pub fn handle_create_release(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let tag = form.get("tag").map(|s| s.trim()).unwrap_or("");
    let title = form.get("title").map(|s| s.trim()).unwrap_or("");
    if tag.is_empty() || title.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Code,
            "Invalid release",
            "Tag and title are required.",
        );
    }
    let notes = form.get("notes").cloned().unwrap_or_default();
    let draft = form.get("draft").map(String::as_str) == Some("1");
    let prerelease = form.get("prerelease").map(String::as_str) == Some("1");
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("operator")
        .to_string();

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let id = store.next_release_id.max(1);
    store.next_release_id = id + 1;
    store.releases.push(ReleaseRecord {
        id,
        tag: tag.to_string(),
        title: title.to_string(),
        notes,
        draft,
        prerelease,
        author,
        created_at: now_unix(),
        assets: Vec::new(),
    });
    let _ = store.commit();
    ctx.redirect("/releases")
}

/// Handle `POST /releases/<id>/assets` uploading a release asset with SHA-256 checksum.
pub fn handle_upload_asset(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return render_page(
            404,
            ctx,
            ActiveTab::Code,
            "Not found",
            "Invalid release ID.",
        );
    };
    let form = parse_form_urlencoded(&req.body);
    let name = form.get("name").map(|s| s.trim()).unwrap_or("");
    if name.is_empty() || name.contains('/') || name.contains('\\') || name.contains("..") {
        return render_page(
            400,
            ctx,
            ActiveTab::Code,
            "Invalid filename",
            "Invalid asset filename.",
        );
    }
    let content = form.get("content").map(|s| s.as_bytes()).unwrap_or(&[]);
    let dir = super::store::forge_dir(repo.common_dir())
        .join("releases")
        .join(id.to_string());
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(dir.join(name), content);
    let sha = sha256_hex(content);

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if let Some(rel) = store.releases.iter_mut().find(|r| r.id == id) {
        rel.assets.retain(|a| a.name != name);
        rel.assets.push(ReleaseAsset {
            name: name.to_string(),
            size: content.len() as u64,
            sha256: sha,
            uploaded_at: now_unix(),
        });
        let _ = store.commit();
    }
    ctx.redirect("/releases")
}

/// Handle `GET /releases/<id>/assets/<filename>` serving the stored binary asset.
pub fn handle_download_asset(repo: &Repository, id_str: &str, filename: &str) -> HttpResponse {
    if id_str.is_empty()
        || id_str.contains('/')
        || id_str.contains('\\')
        || id_str.contains("..")
        || filename.is_empty()
        || filename.contains('/')
        || filename.contains('\\')
        || filename.contains("..")
    {
        return HttpResponse {
            status: 400,
            content_type: "text/plain".into(),
            body: b"invalid filename\n".to_vec(),
            www_authenticate: None,
            extra_headers: Vec::new(),
        };
    }
    let rel = std::path::Path::new("releases").join(id_str).join(filename);
    let path = super::store::resolve_forge_file_for_read(repo.common_dir(), &rel);
    match fs::read(&path) {
        Ok(bytes) => HttpResponse {
            status: 200,
            content_type: "application/octet-stream".into(),
            body: bytes,
            www_authenticate: None,
            extra_headers: vec![("X-Content-Type-Options".into(), "nosniff".into())],
        },
        Err(_) => HttpResponse {
            status: 404,
            content_type: "text/plain".into(),
            body: b"asset not found\n".to_vec(),
            www_authenticate: None,
            extra_headers: Vec::new(),
        },
    }
}

/// Render `GET /settings/webhooks`.
pub fn render_webhooks(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let mut rows = String::new();
    for wh in &store.webhooks {
        rows.push_str(&format!(
            "<tr><td><strong>{}</strong> <span class=\"badge\">{}</span></td>\
             <td class=\"u-right u-flex u-gap-1 u-end\">\
               <form method=\"post\" action=\"{m}/settings/webhooks/{}/test\">\
                 {csrf}\
                 <button class=\"btn\" type=\"submit\">Send Ping</button></form>\
               <form method=\"post\" action=\"{m}/settings/webhooks/{}/delete\">\
                 {csrf}\
                 <button class=\"btn\" type=\"submit\">Delete</button></form></td></tr>",
            html_escape(&wh.url),
            html_escape(&wh.events.join(",")),
            wh.id,
            wh.id,
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"2\" class=\"muted\">No webhooks configured.</td></tr>");
    }
    let mut del_rows = String::new();
    for d in store.webhook_deliveries.iter().rev().take(15) {
        del_rows.push_str(&format!(
            "<tr><td>Hook #{} · <code>{}</code></td><td>HTTP {}</td><td class=\"muted\">{}</td></tr>",
            d.webhook_id,
            html_escape(&d.event),
            d.status,
            html_escape(&format_timestamp(d.created_at)),
        ));
    }
    if del_rows.is_empty() {
        del_rows.push_str("<tr><td colspan=\"3\" class=\"muted\">No deliveries yet.</td></tr>");
    }

    let body = format!(
        "<div class=\"toolbar\"><strong>Webhooks (HMAC-SHA256)</strong></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Configured Webhooks</strong></div>\
         <table class=\"tree-table\">{rows}</table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Add Webhook</strong></div>\
         <form class=\"card-body u-flex u-gap-2 u-wrap\" method=\"post\" action=\"{m}/settings/webhooks\">\
           {csrf}\
           <input class=\"input u-grow-2\" type=\"url\" name=\"url\" placeholder=\"http://127.0.0.1:9000/hook\" required />\
           <input class=\"input\" type=\"text\" name=\"secret\" placeholder=\"HMAC secret\" />\
           <input class=\"input\" type=\"text\" name=\"events\" value=\"push,issues,pull_request,release\" />\
           <button class=\"btn btn-primary\" type=\"submit\">Add Webhook</button>\
         </form></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Recent Deliveries</strong></div>\
         <table class=\"tree-table\">{del_rows}</table></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Webhooks — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/webhooks`.
pub fn handle_create_webhook(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let url = form.get("url").map(|s| s.trim()).unwrap_or("");
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid URL",
            "Webhook URL must start with http:// or https://",
        );
    }
    let secret = form.get("secret").cloned().unwrap_or_default();
    let events: Vec<String> = form
        .get("events")
        .map(|s| {
            s.split(',')
                .map(str::trim)
                .filter(|x| !x.is_empty())
                .map(String::from)
                .collect()
        })
        .unwrap_or_else(|| vec!["push".into()]);
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let id = store.next_webhook_id.max(1);
    store.next_webhook_id = id + 1;
    store.webhooks.push(WebhookRecord {
        id,
        url: url.to_string(),
        secret,
        events,
        active: true,
        created_at: now_unix(),
    });
    let _ = store.commit();
    ctx.redirect("/settings/webhooks")
}

/// Handle `POST /settings/webhooks/<id>/delete`.
pub fn handle_delete_webhook(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let mut store = ForgeStore::lock_mut(repo.common_dir());
        store.webhooks.retain(|w| w.id != id);
        let _ = store.commit();
    }
    ctx.redirect("/settings/webhooks")
}

/// Handle `POST /settings/webhooks/<id>/test` delivering an HMAC-SHA256 signed ping.
pub fn handle_test_webhook(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return ctx.redirect("/settings/webhooks");
    };
    let wh = {
        let store = ctx.forge_store(repo.common_dir());
        store.webhooks.iter().find(|w| w.id == id).cloned()
    };
    let Some(wh) = wh else {
        return ctx.redirect("/settings/webhooks");
    };
    let payload = serde_json::json!({
        "event": "ping",
        "repository": ctx.name,
        "timestamp": now_unix(),
    })
    .to_string();
    let sig_header = format!(
        "sha256={}",
        hmac_sha256_hex(wh.secret.as_bytes(), payload.as_bytes())
    );
    let status =
        deliver_webhook_ureq_for(repo.common_dir(), &wh.url, "ping", &sig_header, &payload);
    let _ = ForgeStore::update(repo.common_dir(), |store| {
        let del_id = store
            .webhook_deliveries
            .iter()
            .map(|d| d.id)
            .max()
            .unwrap_or(0)
            + 1;
        store.webhook_deliveries.push(WebhookDelivery {
            id: del_id,
            webhook_id: id,
            event: "ping".into(),
            status,
            created_at: now_unix(),
        });
    });
    ctx.redirect("/settings/webhooks")
}

/// Render `GET /settings/branches` — Branch Protection Rules UI.
pub fn render_branch_rules(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let mut rows = String::new();
    for r in &store.branch_rules {
        rows.push_str(&format!(
            "<tr><td><code>{}</code></td>\
             <td>require_pr={} · required_reviews={} · block_force_push={} · block_delete={} · require_attestation={}</td>\
             <td class=\"u-right\"><form method=\"post\" action=\"{m}/settings/branches/{}/delete\">\
             {csrf}\
             <button class=\"btn\" type=\"submit\">Delete</button></form></td></tr>",
            html_escape(&r.pattern),
            r.require_pr,
            r.required_reviews,
            r.block_force_push,
            r.block_delete,
            r.require_attestation,
            html_escape(&r.pattern),
        ));
    }
    if rows.is_empty() {
        rows.push_str("<tr><td colspan=\"3\" class=\"muted\">No branch protection rules configured.</td></tr>");
    }
    let body = format!(
        "<div class=\"toolbar\"><strong>Branch Protection Rules</strong></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Active Rules</strong></div>\
         <table class=\"tree-table\">{rows}</table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Add Branch Protection Rule</strong></div>\
         <form class=\"card-body u-flex u-gap-25 u-wrap u-items-center\" method=\"post\" action=\"{m}/settings/branches\">\
           {csrf}\
           <input class=\"input\" type=\"text\" name=\"pattern\" placeholder=\"Branch name (e.g. main)\" required />\
           <label>Required reviews <input class=\"input u-w-xs\" type=\"number\" name=\"required_reviews\" value=\"0\" min=\"0\" max=\"10\" /></label>\
           <label><input type=\"checkbox\" name=\"require_pr\" value=\"1\" checked /> Require PR</label>\
           <label><input type=\"checkbox\" name=\"block_force_push\" value=\"1\" checked /> Block force-push</label>\
           <label><input type=\"checkbox\" name=\"block_delete\" value=\"1\" checked /> Block delete</label>\
           <label><input type=\"checkbox\" name=\"require_attestation\" value=\"1\" /> Require attestation</label>\
           <button class=\"btn btn-primary\" type=\"submit\">Save Rule</button>\
         </form></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Branch Protection — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/branches`.
pub fn handle_create_branch_rule(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let pattern = form.get("pattern").map(|s| s.trim()).unwrap_or("");
    if pattern.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid rule",
            "Branch pattern is required.",
        );
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let required_reviews = form
        .get("required_reviews")
        .and_then(|s| s.trim().parse::<u32>().ok())
        .unwrap_or(0);
    store.branch_rules.retain(|r| r.pattern != pattern);
    store.branch_rules.push(BranchRule {
        pattern: pattern.to_string(),
        require_pr: form.get("require_pr").map(String::as_str) == Some("1"),
        block_force_push: form.get("block_force_push").map(String::as_str) == Some("1"),
        block_delete: form.get("block_delete").map(String::as_str) == Some("1"),
        required_reviews,
        require_attestation: form.get("require_attestation").map(String::as_str) == Some("1"),
    });
    let _ = store.commit();
    ctx.redirect("/settings/branches")
}

/// Handle `POST /settings/branches/<pattern>/delete`.
pub fn handle_delete_branch_rule(
    repo: &Repository,
    ctx: &RepoContext,
    pattern: &str,
) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    store.branch_rules.retain(|r| r.pattern != pattern);
    let _ = store.commit();
    ctx.redirect("/settings/branches")
}

/// Check if a branch is protected against deletion by a configured `BranchRule`.
pub fn is_branch_delete_protected(repo: &Repository, branch: &str) -> bool {
    let store = ForgeStore::load_shared(repo.common_dir());
    store
        .branch_rules
        .iter()
        .any(|r| r.block_delete && crate::ref_gate::branch_rule_matches(&r.pattern, branch))
}

/// Maximum `required_reviews` count across all `BranchRule`s matching `branch`.
pub fn required_reviews_for_branch(store: &ForgeStore, branch: &str) -> u32 {
    store
        .branch_rules
        .iter()
        .filter(|r| crate::ref_gate::branch_rule_matches(&r.pattern, branch))
        .map(|r| r.required_reviews)
        .max()
        .unwrap_or(0)
}

/// Check if force-push is blocked for `branch` by any matching `BranchRule`.
pub fn is_force_push_blocked(common_dir: &std::path::Path, branch: &str) -> bool {
    let store = ForgeStore::load_shared(common_dir);
    store
        .branch_rules
        .iter()
        .any(|r| r.block_force_push && crate::ref_gate::branch_rule_matches(&r.pattern, branch))
}

/// Check if passing Kinetic verification attestation is required on `branch`.
pub fn is_attestation_required_for_branch(store: &ForgeStore, branch: &str) -> bool {
    store
        .branch_rules
        .iter()
        .any(|r| r.require_attestation && crate::ref_gate::branch_rule_matches(&r.pattern, branch))
}

/// Handle `POST /pulls/<branch>/review` recording an `approved`, `changes_requested`, or `commented` verdict.
pub fn handle_pr_review_verdict(
    repo: &Repository,
    ctx: &RepoContext,
    branch: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let raw_state = form
        .get("state")
        .map(|s| s.trim().to_ascii_lowercase())
        .unwrap_or_else(|| "commented".into());
    let state = match raw_state.as_str() {
        "approve" | "approved" => "approved",
        "request_changes" | "changes_requested" => "changes_requested",
        _ => "commented",
    };
    let body = form.get("body").map(|s| s.trim()).unwrap_or("").to_string();
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let author = super::auth_api::resolve_actor(&store, req)
        .map(|(u, _)| u)
        .or_else(|| {
            form.get("author")
                .map(|s| s.trim().to_string())
                .filter(|s| !s.is_empty())
        })
        .unwrap_or_else(|| "operator".into());
    let next_id = store.pr_reviews.iter().map(|r| r.id).max().unwrap_or(0) + 1;
    store.pr_reviews.push(super::store::PrReviewVerdict {
        id: next_id,
        branch: branch.to_string(),
        author: author.clone(),
        state: state.to_string(),
        body,
        created_at: now_unix(),
    });
    let _ = store.commit();
    dispatch_webhook_event(
        repo.common_dir(),
        "pull_request_review",
        &format!(
            "{{\"event\":\"pull_request_review\",\"branch\":\"{}\",\"author\":\"{}\",\"state\":\"{}\"}}",
            branch.replace('"', ""),
            author.replace('"', ""),
            state
        ),
    );
    ctx.redirect(&format!("/pulls/{branch}"))
}

/// Compute `(approved_count, changes_requested_count)` from the latest verdict per distinct reviewer.
pub fn pr_approval_summary(store: &ForgeStore, branch: &str) -> (usize, usize) {
    let mut latest_by_author: std::collections::BTreeMap<&str, &str> =
        std::collections::BTreeMap::new();
    for rv in store.pr_reviews.iter().filter(|r| r.branch == branch) {
        if rv.state == "approved" || rv.state == "changes_requested" {
            latest_by_author.insert(rv.author.as_str(), rv.state.as_str());
        }
    }
    let approved = latest_by_author
        .values()
        .filter(|&&s| s == "approved")
        .count();
    let changes = latest_by_author
        .values()
        .filter(|&&s| s == "changes_requested")
        .count();
    (approved, changes)
}

/// Dispatch an HMAC-SHA256 signed webhook event to all active webhooks subscribed to `event` (or `*`),
/// recording each delivery in `ForgeStore`.
pub fn dispatch_webhook_event(common_dir: &std::path::Path, event: &str, payload_json: &str) {
    let store = ForgeStore::load_shared(common_dir);
    let targets: Vec<(u64, String, String)> = store
        .webhooks
        .iter()
        .filter(|w| {
            w.active && (w.events.iter().any(|e| e == "*" || e == event) || w.events.is_empty())
        })
        .map(|w| (w.id, w.url.clone(), w.secret.clone()))
        .collect();
    if targets.is_empty() {
        return;
    }
    let delivered_at = now_unix();
    let mut recorded = Vec::new();
    for (wh_id, url, secret) in &targets {
        let sig = format!(
            "sha256={}",
            hmac_sha256_hex(secret.as_bytes(), payload_json.as_bytes())
        );
        // Real HTTP/HTTPS POST delivery with HMAC-SHA256 signature; records honest HTTP status (0 on network error).
        let status_code = deliver_webhook_ureq_for(common_dir, url, event, &sig, payload_json);
        recorded.push((*wh_id, status_code));
    }
    let _ = ForgeStore::update(common_dir, |s| {
        for (wh_id, status_code) in recorded {
            let next_del_id = s.webhook_deliveries.iter().map(|d| d.id).max().unwrap_or(0) + 1;
            s.webhook_deliveries.push(WebhookDelivery {
                id: next_del_id,
                webhook_id: wh_id,
                event: event.to_string(),
                status: status_code,
                created_at: delivered_at,
            });
        }
    });
}

fn parse_http_host_and_port(url: &str) -> Option<(String, u16)> {
    let (rest, default_port) = if let Some(r) = url.strip_prefix("http://") {
        (r, 80u16)
    } else {
        (url.strip_prefix("https://")?, 443u16)
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    let host_port = authority.rsplit('@').next().unwrap_or(authority).trim();
    let (host, port_opt) = arks_net::ipv6::parse_authority_host_port(host_port).ok()?;
    Some((host.to_ascii_lowercase(), port_opt.unwrap_or(default_port)))
}

/// Returns `true` when `url` targets a forbidden scheme or private/metadata IP range (SSRF guard).
pub fn is_ssrf_blocked_url_strict(url: &str, allow_loopback: bool) -> bool {
    let Some((host, _)) = parse_http_host_and_port(url) else {
        return true;
    };
    if host.is_empty()
        || host.contains('%')
        || host == "metadata.google.internal"
        || host == "metadata"
        || host.ends_with(".internal")
    {
        return true;
    }
    if host == "localhost" || host.ends_with(".localhost") {
        return !allow_loopback;
    }
    if let Ok(ip) = host.parse::<std::net::IpAddr>() {
        return is_forbidden_ip(ip, allow_loopback);
    }
    false
}

fn is_forbidden_ip(ip: std::net::IpAddr, allow_loopback: bool) -> bool {
    arks_net::ipv6::is_forbidden_ssrf_ip(ip, false, allow_loopback)
}

/// Default SSRF check (fail-closed for loopback & private ranges unless explicitly allowed via
/// `ARKS_WEBHOOK_ALLOW_LOOPBACK=1` or `ARKS_WEBHOOK_ALLOW_PRIVATE=1`).
pub fn is_ssrf_blocked_url(url: &str) -> bool {
    if std::env::var("ARKS_WEBHOOK_ALLOW_PRIVATE").as_deref() == Ok("1") {
        return false;
    }
    let allow_loopback = std::env::var("ARKS_WEBHOOK_ALLOW_LOOPBACK").as_deref() == Ok("1");
    is_ssrf_blocked_url_strict(url, allow_loopback)
}

#[cfg(test)]
fn check_resolved_dns_ssrf(
    url: &str,
    allow_private: bool,
    allow_loopback: bool,
) -> Result<(), u16> {
    if allow_private {
        return Ok(());
    }
    if is_ssrf_blocked_url_strict(url, allow_loopback) {
        return Err(403);
    }
    let Some((host, port)) = parse_http_host_and_port(url) else {
        return Err(403);
    };
    let addrs: Vec<std::net::SocketAddr> = match (host.as_str(), port).to_socket_addrs() {
        Ok(it) => it.collect(),
        Err(_) => return Err(0),
    };
    if addrs.is_empty() {
        return Err(0);
    }
    if addrs
        .iter()
        .any(|addr| is_forbidden_ip(addr.ip(), allow_loopback))
    {
        return Err(403);
    }
    Ok(())
}

fn loopback_webhook_allowlist()
-> &'static std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, usize>> {
    static ALLOWLIST: std::sync::OnceLock<
        std::sync::Mutex<std::collections::BTreeMap<std::path::PathBuf, usize>>,
    > = std::sync::OnceLock::new();
    ALLOWLIST.get_or_init(|| std::sync::Mutex::new(std::collections::BTreeMap::new()))
}

fn canonical_webhook_repo_key(common_dir: &std::path::Path) -> std::path::PathBuf {
    std::fs::canonicalize(common_dir).unwrap_or_else(|_| common_dir.to_path_buf())
}

/// RAII guard permitting loopback webhook delivery strictly for a single repository `common_dir`
/// without mutating process-wide environment variables.
pub struct LoopbackWebhookGuard {
    key: std::path::PathBuf,
}

impl Drop for LoopbackWebhookGuard {
    fn drop(&mut self) {
        if let Ok(mut map) = loopback_webhook_allowlist().lock() {
            if let Some(count) = map.get_mut(&self.key) {
                if *count <= 1 {
                    map.remove(&self.key);
                } else {
                    *count -= 1;
                }
            }
        }
    }
}

/// Explicitly allow loopback webhook targets for `common_dir` while the returned guard is alive.
pub fn allow_loopback_webhooks_for_repo(common_dir: &std::path::Path) -> LoopbackWebhookGuard {
    let key = canonical_webhook_repo_key(common_dir);
    if let Ok(mut map) = loopback_webhook_allowlist().lock() {
        *map.entry(key.clone()).or_insert(0) += 1;
    }
    LoopbackWebhookGuard { key }
}

fn is_loopback_allowed_for_repo(common_dir: &std::path::Path) -> bool {
    let key = canonical_webhook_repo_key(common_dir);
    loopback_webhook_allowlist()
        .lock()
        .map(|map| map.get(&key).copied().unwrap_or(0) > 0)
        .unwrap_or(false)
}

fn deliver_webhook_ureq_for(
    common_dir: &std::path::Path,
    url: &str,
    event: &str,
    sig: &str,
    body: &str,
) -> u16 {
    let allow_private = std::env::var("ARKS_WEBHOOK_ALLOW_PRIVATE").as_deref() == Ok("1");
    let allow_loopback = allow_private
        || std::env::var("ARKS_WEBHOOK_ALLOW_LOOPBACK").as_deref() == Ok("1")
        || is_loopback_allowed_for_repo(common_dir);
    deliver_webhook_ureq_with_policy(url, event, sig, body, allow_private, allow_loopback)
}

fn std_socket_lookup(netloc: &str) -> std::io::Result<Vec<std::net::SocketAddr>> {
    netloc.to_socket_addrs().map(|it| it.collect())
}

struct SsrfGuardedResolver<F> {
    allow_private: bool,
    allow_loopback: bool,
    lookup: F,
}

impl<F> std::fmt::Debug for SsrfGuardedResolver<F> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SsrfGuardedResolver")
            .field("allow_private", &self.allow_private)
            .field("allow_loopback", &self.allow_loopback)
            .finish()
    }
}

impl<F> ureq::unversioned::resolver::Resolver for SsrfGuardedResolver<F>
where
    F: Fn(&str) -> std::io::Result<Vec<std::net::SocketAddr>> + Send + Sync + 'static,
{
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        _config: &ureq::config::Config,
        _timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let Some(scheme) = uri.scheme() else {
            return Err(ureq::Error::HostNotFound);
        };
        let Some(authority) = uri.authority() else {
            return Err(ureq::Error::HostNotFound);
        };
        let Some(netloc) =
            ureq::unversioned::resolver::DefaultResolver::host_and_port(scheme, authority)
        else {
            return Err(ureq::Error::HostNotFound);
        };
        let addrs = (self.lookup)(&netloc).map_err(ureq::Error::Io)?;
        if addrs.is_empty() {
            return Err(ureq::Error::HostNotFound);
        }
        if addrs.iter().any(|addr| {
            arks_net::ipv6::is_forbidden_ssrf_ip(addr.ip(), self.allow_private, self.allow_loopback)
        }) {
            return Err(ureq::Error::Io(std::io::Error::new(
                std::io::ErrorKind::PermissionDenied,
                "webhook target blocked by SSRF guard",
            )));
        }
        let mut resolved = self.empty();
        for addr in addrs.into_iter().take(16) {
            resolved.push(addr);
        }
        Ok(resolved)
    }
}

fn deliver_webhook_ureq_with_policy(
    url: &str,
    event: &str,
    sig: &str,
    body: &str,
    allow_private: bool,
    allow_loopback: bool,
) -> u16 {
    if !allow_private && is_ssrf_blocked_url_strict(url, allow_loopback) {
        return 403;
    }
    let resolver = SsrfGuardedResolver {
        allow_private,
        allow_loopback,
        lookup: std_socket_lookup,
    };
    deliver_webhook_ureq_with_resolver(url, event, sig, body, resolver)
}

/// Compute Standard Webhooks signature header (`v1,<base64(HMAC-SHA256(secret, "{id}.{ts}.{body}"))>`).
pub fn standard_webhook_signature(secret: &str, msg_id: &str, ts: i64, body: &str) -> String {
    use base64::Engine as _;
    let payload = format!("{msg_id}.{ts}.{body}");
    let mac_hex = hmac_sha256_hex(secret.as_bytes(), payload.as_bytes());
    let mut mac_bytes = [0u8; 32];
    for (i, slot) in mac_bytes.iter_mut().enumerate() {
        *slot = u8::from_str_radix(&mac_hex[i * 2..i * 2 + 2], 16).unwrap_or(0);
    }
    let b64 = base64::engine::general_purpose::STANDARD.encode(mac_bytes);
    format!("v1,{b64}")
}

fn deliver_webhook_ureq_with_resolver(
    url: &str,
    event: &str,
    sig: &str,
    body: &str,
    resolver: impl ureq::unversioned::resolver::Resolver + 'static,
) -> u16 {
    let config = ureq::Agent::config_builder()
        .max_redirects(0)
        .http_status_as_error(false)
        .timeout_connect(Some(std::time::Duration::from_secs(3)))
        .timeout_global(Some(std::time::Duration::from_secs(5)))
        .build();
    let agent = ureq::Agent::with_parts(
        config,
        ureq::unversioned::transport::DefaultConnector::default(),
        resolver,
    );
    let ts = now_unix();
    let msg_id = format!("msg_{ts}_{}", body.len());
    let std_sig = standard_webhook_signature(sig, &msg_id, ts, body);
    let backoffs_ms = [0u64, 50, 150];
    let mut last_status = 0u16;
    for (attempt, delay_ms) in backoffs_ms.iter().enumerate() {
        if attempt > 0 && *delay_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(*delay_ms));
        }
        match agent
            .post(url)
            .header("Content-Type", "application/json")
            .header("User-Agent", "arks-webhook/1.0")
            .header("X-Arks-Event", event)
            .header("X-Arks-Signature-256", sig)
            .header("X-GitHub-Event", event)
            .header("X-GitHub-Delivery", &msg_id)
            .header("X-Hub-Signature-256", sig)
            .header("webhook-id", &msg_id)
            .header("webhook-timestamp", &ts.to_string())
            .header("webhook-signature", &std_sig)
            .send(body)
        {
            Ok(resp) => {
                let code = resp.status().as_u16();
                last_status = code;
                if code < 500 {
                    return code;
                }
            }
            Err(ureq::Error::Io(ref io_err))
                if io_err.kind() == std::io::ErrorKind::PermissionDenied =>
            {
                return 403;
            }
            Err(_) => {
                last_status = 0;
            }
        }
    }
    last_status
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hmac_sha256_matches_rfc_4231_test_vector_2() {
        // RFC 4231 Test Case 2: key = "Jefe", data = "what do ya want for nothing?"
        let mac = hmac_sha256_hex(b"Jefe", b"what do ya want for nothing?");
        assert_eq!(
            mac,
            "5bdcc146bf60754e6a042426089575c75a003f089d2739839dec58b964ec3843"
        );
    }

    #[test]
    fn webhook_ssrf_guard_blocks_metadata_private_and_non_http_schemes() {
        assert!(is_ssrf_blocked_url_strict(
            "http://169.254.169.254/latest/meta-data/",
            true
        ));
        assert!(is_ssrf_blocked_url_strict(
            "http://metadata.google.internal/computeMetadata/v1/",
            true
        ));
        assert!(is_ssrf_blocked_url_strict("http://10.0.0.5/hook", true));
        assert!(is_ssrf_blocked_url_strict("http://172.16.0.1/hook", true));
        assert!(is_ssrf_blocked_url_strict("http://192.168.1.10/hook", true));
        assert!(is_ssrf_blocked_url_strict("http://0.1.2.3/hook", true));
        assert!(is_ssrf_blocked_url_strict("http://[fc00::1]/hook", true));
        assert!(is_ssrf_blocked_url_strict("http://[fe80::1]/hook", true));
        assert!(is_ssrf_blocked_url_strict(
            "http://[::ffff:169.254.169.254]/latest",
            true
        ));
        assert!(is_ssrf_blocked_url_strict(
            "http://[::ffff:127.0.0.1]/hook",
            false
        ));
        assert!(is_ssrf_blocked_url_strict(
            "http://[::169.254.169.254]/latest",
            true
        ));
        assert!(is_ssrf_blocked_url_strict(
            "http://[::127.0.0.1]/hook",
            false
        ));
        assert!(is_ssrf_blocked_url_strict(
            "http://[fe80::1%eth0]/hook",
            true
        ));
        assert!(is_ssrf_blocked_url_strict("http://[::1%lo]/hook", false));
        assert!(is_ssrf_blocked_url_strict("http://[::1%lo]/hook", true));
        assert!(is_ssrf_blocked_url_strict(
            "http://[::ffff:169.254.169.254%25eth0]/latest",
            true
        ));
        assert!(is_ssrf_blocked_url_strict(
            "http://[64:ff9b:1::1]/hook",
            true
        ));
        assert!(is_ssrf_blocked_url_strict(
            "http://[2002:a9fe:a9fe::1]/latest",
            true
        ));
        assert!(is_ssrf_blocked_url_strict(
            "http://[::ffff:0:169.254.169.254]/latest",
            true
        ));
        assert!(is_ssrf_blocked_url_strict("http://[2001::1]/hook", true));
        assert!(is_ssrf_blocked_url_strict("http://198.18.0.1/hook", true));
        assert!(!is_ssrf_blocked_url_strict("http://[::1]:8080/hook", true));
        assert!(is_ssrf_blocked_url_strict("http://[::1]:8080/hook", false));
        assert!(is_ssrf_blocked_url_strict("file:///etc/passwd", true));
        assert!(is_ssrf_blocked_url_strict(
            "http://127.0.0.1:8080/hook",
            false
        ));
        assert!(is_ssrf_blocked_url_strict("http://localhost/hook", false));
        assert!(!is_ssrf_blocked_url_strict(
            "https://hooks.example.com/arks",
            false
        ));
    }

    #[test]
    fn webhook_ssrf_resolver_rejects_rebinding_and_special_ips_with_403() {
        use std::net::{SocketAddr, TcpListener};
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // Direct policy checks on 0.0.0.0/8 and IPv4-compatible IPv6 addresses.
        assert_eq!(
            deliver_webhook_ureq_with_policy(
                "http://0.1.2.3/hook",
                "ping",
                "sha256=abc",
                "{}",
                false,
                true
            ),
            403
        );
        assert_eq!(
            deliver_webhook_ureq_with_policy(
                "http://[::127.0.0.1]/hook",
                "ping",
                "sha256=abc",
                "{}",
                false,
                false
            ),
            403
        );
        assert_eq!(
            deliver_webhook_ureq_with_policy(
                "http://[::169.254.169.254]/latest",
                "ping",
                "sha256=abc",
                "{}",
                false,
                true
            ),
            403
        );

        // Connect-time resolver rejection prevents DNS-rebinding TOCTOU to loopback/metadata IPs.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        listener.set_nonblocking(true).unwrap();
        let hit = Arc::new(AtomicBool::new(false));
        let hit_bg = Arc::clone(&hit);
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                if listener.accept().is_ok() {
                    hit_bg.store(true, Ordering::SeqCst);
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });

        let rebind_loopback = SsrfGuardedResolver {
            allow_private: false,
            allow_loopback: false,
            lookup: move |_: &str| -> std::io::Result<Vec<SocketAddr>> { Ok(vec![addr]) },
        };
        let status_loopback = deliver_webhook_ureq_with_resolver(
            "http://rebind.example.invalid/hook",
            "push",
            "sha256=abc",
            "{}",
            rebind_loopback,
        );
        assert_eq!(status_loopback, 403);

        let rebind_zero_net = SsrfGuardedResolver {
            allow_private: false,
            allow_loopback: true,
            lookup: |_: &str| -> std::io::Result<Vec<SocketAddr>> {
                Ok(vec!["0.1.2.3:80".parse().unwrap()])
            },
        };
        assert_eq!(
            deliver_webhook_ureq_with_resolver(
                "http://rebind.example.invalid/hook",
                "push",
                "sha256=abc",
                "{}",
                rebind_zero_net,
            ),
            403
        );

        let rebind_v6_compat = SsrfGuardedResolver {
            allow_private: false,
            allow_loopback: true,
            lookup: |_: &str| -> std::io::Result<Vec<SocketAddr>> {
                Ok(vec!["[::169.254.169.254]:80".parse().unwrap()])
            },
        };
        assert_eq!(
            deliver_webhook_ureq_with_resolver(
                "http://rebind.example.invalid/hook",
                "push",
                "sha256=abc",
                "{}",
                rebind_v6_compat,
            ),
            403
        );

        stop.store(true, Ordering::SeqCst);
        handle.join().unwrap();
        assert!(
            !hit.load(Ordering::SeqCst),
            "SSRF-guarded resolver must block connection before TCP connect"
        );
    }

    #[test]
    fn webhook_ssrf_default_blocks_loopback_and_does_not_follow_redirects() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;
        use std::sync::Arc;
        use std::sync::atomic::{AtomicBool, Ordering};

        // Default policy blocks loopback (127.0.0.1 / localhost) with 403 without connecting.
        assert_eq!(
            deliver_webhook_ureq_with_policy(
                "http://127.0.0.1:9/hook",
                "ping",
                "sha256=abc",
                "{}",
                false,
                false
            ),
            403
        );
        assert_eq!(
            deliver_webhook_ureq_with_policy(
                "http://localhost:9/hook",
                "ping",
                "sha256=abc",
                "{}",
                false,
                false
            ),
            403
        );
        // Pre-connect DNS resolution check blocks localhost even if string check were bypassed.
        assert_eq!(
            check_resolved_dns_ssrf("http://localhost:80/hook", false, false),
            Err(403)
        );

        // Redirect non-following (.redirects(0)): 302 redirect to a forbidden second server
        // must NOT be followed!
        let target_hit = Arc::new(AtomicBool::new(false));
        let target_hit_bg = Arc::clone(&target_hit);
        let target_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let target_addr = target_listener.local_addr().unwrap();
        target_listener.set_nonblocking(true).unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let t_handle = std::thread::spawn(move || {
            while !stop_bg.load(Ordering::SeqCst) {
                if let Ok((mut s, _)) = target_listener.accept() {
                    target_hit_bg.store(true, Ordering::SeqCst);
                    let _ = s.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\n\r\nok");
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
        });

        let redir_listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let redir_addr = redir_listener.local_addr().unwrap();
        let r_handle = std::thread::spawn(move || {
            let (mut s, _) = redir_listener.accept().unwrap();
            let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut req = Vec::new();
            let mut buf = [0u8; 2048];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                match s.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        req.extend_from_slice(&buf[..n]);
                        if header_end.is_none() {
                            if let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n") {
                                header_end = Some(pos + 4);
                                let hdrs = String::from_utf8_lossy(&req[..pos]);
                                for line in hdrs.lines() {
                                    if let Some((k, v)) = line.split_once(':') {
                                        if k.trim().eq_ignore_ascii_case("content-length") {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                            }
                        }
                        if let Some(end) = header_end {
                            if req.len() >= end + content_len {
                                break;
                            }
                        }
                    }
                }
            }
            let resp = format!(
                "HTTP/1.1 302 Found\r\nLocation: http://{target_addr}/secret\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
            );
            let _ = s.write_all(resp.as_bytes());
            let _ = s.flush();
            let _ = s.shutdown(std::net::Shutdown::Write);
        });

        let status = deliver_webhook_ureq_with_policy(
            &format!("http://{redir_addr}/hook"),
            "ping",
            "sha256=abc",
            "{}",
            false,
            true,
        );
        r_handle.join().unwrap();
        stop.store(true, Ordering::SeqCst);
        t_handle.join().unwrap();

        assert_eq!(status, 302, "redirects(0) must return 302 directly");
        assert!(
            !target_hit.load(Ordering::SeqCst),
            "webhook client MUST NOT follow HTTP redirects to another host"
        );
    }

    #[test]
    fn handle_test_webhook_blocks_ssrf_and_records_403() {
        let tmp = tempfile::TempDir::new().unwrap();
        fs::create_dir_all(tmp.path().join("objects")).unwrap();
        fs::create_dir_all(tmp.path().join("refs/heads")).unwrap();
        fs::write(tmp.path().join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let repo = Repository::open(tmp.path()).unwrap();
        let ctx = RepoContext::from_repo(&repo, None);

        ForgeStore::update(repo.common_dir(), |s| {
            s.next_webhook_id = 2;
            s.webhooks.push(WebhookRecord {
                id: 1,
                url: "http://169.254.169.254/latest/meta-data/".into(),
                secret: "sec".into(),
                events: vec!["push".into()],
                active: true,
                created_at: 1,
            });
        })
        .unwrap();

        let resp = handle_test_webhook(&repo, &ctx, "1");
        assert_eq!(resp.status, 303);
        let st = ForgeStore::load_shared(repo.common_dir());
        assert_eq!(st.webhook_deliveries.len(), 1);
        assert_eq!(st.webhook_deliveries[0].status, 403);
    }

    fn seed_repo_with_files(files: &[(&str, &str)]) -> (tempfile::TempDir, Repository) {
        use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
        use arks_store::{ObjectFormat, ObjectStore as _};
        use std::collections::BTreeMap;

        #[derive(Default)]
        struct DirNode {
            files: BTreeMap<String, Vec<u8>>,
            dirs: BTreeMap<String, DirNode>,
        }

        fn insert_path(node: &mut DirNode, parts: &[&str], bytes: Vec<u8>) {
            if parts.len() == 1 {
                node.files.insert(parts[0].to_string(), bytes);
            } else {
                let child = node.dirs.entry(parts[0].to_string()).or_default();
                insert_path(child, &parts[1..], bytes);
            }
        }

        fn write_tree(repo: &mut Repository, node: &DirNode) -> arks_oid::Oid {
            let mut entries = Vec::new();
            for (name, bytes) in &node.files {
                let oid = repo
                    .store_mut()
                    .put(
                        ObjectFormat::Sha1,
                        &RawObject::new(ObjectKind::Blob, bytes.clone()),
                    )
                    .unwrap();
                entries.push(TreeEntry {
                    mode: TreeMode::File,
                    name: name.clone(),
                    oid,
                });
            }
            for (name, sub) in &node.dirs {
                let sub_oid = write_tree(repo, sub);
                entries.push(TreeEntry {
                    mode: TreeMode::Tree,
                    name: name.clone(),
                    oid: sub_oid,
                });
            }
            let tree = Tree::new(entries).unwrap();
            repo.store_mut()
                .put(
                    ObjectFormat::Sha1,
                    &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
                )
                .unwrap()
        }

        let tmp = tempfile::TempDir::new().unwrap();
        let git = tmp.path();
        fs::create_dir_all(git.join("objects")).unwrap();
        fs::create_dir_all(git.join("refs/heads")).unwrap();
        fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(
            git.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
        )
        .unwrap();
        let mut repo = Repository::open(git).unwrap();
        let mut root = DirNode::default();
        for (path, content) in files {
            let parts: Vec<&str> = path.split('/').collect();
            insert_path(&mut root, &parts, content.as_bytes().to_vec());
        }
        let tree_oid = write_tree(&mut repo, &root);
        let sig = Signature {
            name: "arks".into(),
            email: "arks@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: tree_oid,
            parents: Vec::new(),
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "seed symmetric repo\n".into(),
        };
        let commit_oid = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &commit_oid, None)
            .unwrap();
        (tmp, repo)
    }

    #[test]
    fn symmetric_repo_files_enforce_arks_over_github_over_root_precedence() {
        // 1. All three tiers present: `.arks/` strictly wins over `.github/` and root.
        let (_t1, repo_all) = seed_repo_with_files(&[
            (".arks/PULL_REQUEST_TEMPLATE.md", "arks pr tpl"),
            (".github/PULL_REQUEST_TEMPLATE.md", "github pr tpl"),
            ("PULL_REQUEST_TEMPLATE.md", "root pr tpl"),
            (".arks/PULL_REQUEST_TEMPLATE/release.md", "arks release pr"),
            (
                ".github/PULL_REQUEST_TEMPLATE/release.md",
                "github release pr",
            ),
            (
                ".github/PULL_REQUEST_TEMPLATE/hotfix.md",
                "github hotfix pr",
            ),
            (".arks/ISSUE_TEMPLATE/bug.md", "arks bug"),
            (".github/ISSUE_TEMPLATE/bug.md", "github bug"),
            (".github/ISSUE_TEMPLATE/feature.yml", "github feature yml"),
            (".arks/ISSUE_TEMPLATE/config.yml", "arks issue config"),
            (".github/ISSUE_TEMPLATE/config.yml", "github issue config"),
            (".arks/CODEOWNERS", "* @arks-team"),
            (".github/CODEOWNERS", "* @github-team"),
            ("CODEOWNERS", "* @root-team"),
            (".arks/SECURITY.md", "arks security"),
            (".github/SECURITY.md", "github security"),
            ("SECURITY.md", "root security"),
            (".arks/CONTRIBUTING.md", "arks contributing"),
            (".github/CONTRIBUTING.md", "github contributing"),
            ("CONTRIBUTING.md", "root contributing"),
            (
                ".arks/FUNDING.yml",
                "custom: [https://arks.example.invalid]",
            ),
            (".github/FUNDING.yml", "github: [octocat]"),
            ("FUNDING.yml", "custom: [https://root.example.invalid]"),
            (".arks/actions/setup/action.yaml", "name: arks-setup"),
            (".github/actions/setup/action.yml", "name: github-setup"),
            (".github/actions/lint/action.yml", "name: github-lint"),
        ]);

        assert_eq!(
            resolve_symmetric_repo_file(&repo_all, "PULL_REQUEST_TEMPLATE.md"),
            Some((
                ".arks/PULL_REQUEST_TEMPLATE.md".into(),
                "arks pr tpl".into()
            ))
        );
        assert_eq!(
            resolve_pull_request_template(&repo_all, "main"),
            Some((
                ".arks/PULL_REQUEST_TEMPLATE.md".into(),
                "arks pr tpl".into()
            ))
        );
        let pr_templates = list_pull_request_templates(&repo_all, "main");
        assert_eq!(
            pr_templates,
            vec![
                (
                    ".arks/PULL_REQUEST_TEMPLATE.md".into(),
                    "arks pr tpl".into()
                ),
                (
                    ".github/PULL_REQUEST_TEMPLATE/hotfix.md".into(),
                    "github hotfix pr".into()
                ),
                (
                    ".arks/PULL_REQUEST_TEMPLATE/release.md".into(),
                    "arks release pr".into()
                ),
            ]
        );

        let issue_templates = list_issue_templates(&repo_all, "main");
        assert_eq!(
            issue_templates,
            vec![
                (".arks/ISSUE_TEMPLATE/bug.md".into(), "arks bug".into()),
                (
                    ".arks/ISSUE_TEMPLATE/config.yml".into(),
                    "arks issue config".into()
                ),
                (
                    ".github/ISSUE_TEMPLATE/feature.yml".into(),
                    "github feature yml".into()
                ),
            ]
        );
        assert_eq!(
            list_symmetric_repo_dir(&repo_all, "ISSUE_TEMPLATE"),
            issue_templates
        );

        assert_eq!(
            resolve_codeowners(&repo_all),
            Some((".arks/CODEOWNERS".into(), "* @arks-team".into()))
        );
        assert_eq!(
            resolve_security_policy(&repo_all),
            Some((".arks/SECURITY.md".into(), "arks security".into()))
        );
        assert_eq!(
            resolve_contributing_guide(&repo_all),
            Some((".arks/CONTRIBUTING.md".into(), "arks contributing".into()))
        );
        assert_eq!(
            resolve_funding_config(&repo_all),
            Some((
                ".arks/FUNDING.yml".into(),
                "custom: [https://arks.example.invalid]".into()
            ))
        );
        assert_eq!(
            resolve_local_composite_action(&repo_all, "setup"),
            Some((
                ".arks/actions/setup/action.yaml".into(),
                "name: arks-setup".into()
            ))
        );
        assert_eq!(
            resolve_local_composite_action(&repo_all, "lint"),
            Some((
                ".github/actions/lint/action.yml".into(),
                "name: github-lint".into()
            ))
        );
        assert_eq!(
            super::super::actions::resolve_local_action(
                &repo_all,
                "main",
                "./.github/actions/setup"
            ),
            Some((
                ".arks/actions/setup/action.yaml".into(),
                "name: arks-setup".into()
            ))
        );

        // 2. `.github/` strictly wins over root when `.arks/` is absent.
        let (_t2, repo_gh) = seed_repo_with_files(&[
            (".github/PULL_REQUEST_TEMPLATE/default.md", "gh dir pr tpl"),
            (".github/CODEOWNERS", "* @gh-owners"),
            ("CODEOWNERS", "* @root-owners"),
            (".github/SECURITY.md", "gh security"),
            ("SECURITY.md", "root security"),
            (".github/CONTRIBUTING.md", "gh contributing"),
            ("CONTRIBUTING.md", "root contributing"),
            (".github/FUNDING.yml", "github: [ghuser]"),
            ("FUNDING.yml", "custom: [https://root.example.invalid]"),
            (".github/actions/build/action.yml", "name: gh-build"),
            ("actions/build/action.yml", "name: root-build"),
        ]);
        assert_eq!(
            resolve_pull_request_template(&repo_gh, "main"),
            Some((
                ".github/PULL_REQUEST_TEMPLATE/default.md".into(),
                "gh dir pr tpl".into()
            ))
        );
        assert_eq!(
            resolve_codeowners(&repo_gh),
            Some((".github/CODEOWNERS".into(), "* @gh-owners".into()))
        );
        assert_eq!(
            resolve_security_policy(&repo_gh),
            Some((".github/SECURITY.md".into(), "gh security".into()))
        );
        assert_eq!(
            resolve_contributing_guide(&repo_gh),
            Some((".github/CONTRIBUTING.md".into(), "gh contributing".into()))
        );
        assert_eq!(
            resolve_funding_config(&repo_gh),
            Some((".github/FUNDING.yml".into(), "github: [ghuser]".into()))
        );
        assert_eq!(
            resolve_local_composite_action(&repo_gh, "build"),
            Some((
                ".github/actions/build/action.yml".into(),
                "name: gh-build".into()
            ))
        );

        // 3. Repository root fallback when both `.arks/` and `.github/` are absent.
        let (_t3, repo_root) = seed_repo_with_files(&[
            ("PULL_REQUEST_TEMPLATE.md", "root pr"),
            ("CODEOWNERS", "* @root"),
            ("SECURITY.md", "root sec"),
            ("CONTRIBUTING.md", "root contrib"),
            ("FUNDING.yml", "custom: [https://root.example.invalid]"),
            ("actions/deploy/action.yml", "name: root-deploy"),
        ]);
        assert_eq!(
            resolve_pull_request_template(&repo_root, "main"),
            Some(("PULL_REQUEST_TEMPLATE.md".into(), "root pr".into()))
        );
        assert_eq!(
            resolve_codeowners(&repo_root),
            Some(("CODEOWNERS".into(), "* @root".into()))
        );
        assert_eq!(
            resolve_security_policy(&repo_root),
            Some(("SECURITY.md".into(), "root sec".into()))
        );
        assert_eq!(
            resolve_contributing_guide(&repo_root),
            Some(("CONTRIBUTING.md".into(), "root contrib".into()))
        );
        assert_eq!(
            resolve_funding_config(&repo_root),
            Some((
                "FUNDING.yml".into(),
                "custom: [https://root.example.invalid]".into()
            ))
        );
        assert_eq!(
            resolve_local_composite_action(&repo_root, "deploy"),
            Some((
                "actions/deploy/action.yml".into(),
                "name: root-deploy".into()
            ))
        );

        // Path traversal and leading-slash absolute inputs are rejected cleanly.
        assert_eq!(normalize_symmetric_rel("/CODEOWNERS"), None);
        assert_eq!(normalize_symmetric_rel(" /CODEOWNERS"), None);
        assert_eq!(resolve_symmetric_repo_file(&repo_all, "/CODEOWNERS"), None);
        assert_eq!(resolve_symmetric_repo_file(&repo_all, "../secret"), None);
        assert!(list_symmetric_repo_dir(&repo_all, "/ISSUE_TEMPLATE").is_empty());
        assert!(list_symmetric_repo_dir(&repo_all, "../escape").is_empty());
    }

    #[test]
    fn download_release_asset_resolves_canonical_and_legacy_paths() {
        let (_tmp, repo) = seed_repo_with_files(&[("README.md", "hi\n")]);
        let common = repo.common_dir();

        // 1. Legacy v1.x `arks-forge/releases/4/pkg.tar.gz` fallback when canonical absent.
        let legacy_path = common
            .join("arks-forge")
            .join("releases")
            .join("4")
            .join("pkg.tar.gz");
        fs::create_dir_all(legacy_path.parent().unwrap()).unwrap();
        fs::write(&legacy_path, b"legacy-tarball").unwrap();
        let resp_legacy = handle_download_asset(&repo, "4", "pkg.tar.gz");
        assert_eq!(resp_legacy.status, 200);
        assert_eq!(resp_legacy.body, b"legacy-tarball");

        // 2. Canonical `arks/forge/releases/4/pkg.tar.gz` takes precedence once present.
        let canonical_path = crate::web_ui::store::forge_dir(common)
            .join("releases")
            .join("4")
            .join("pkg.tar.gz");
        fs::create_dir_all(canonical_path.parent().unwrap()).unwrap();
        fs::write(&canonical_path, b"canonical-tarball").unwrap();
        let resp_canon = handle_download_asset(&repo, "4", "pkg.tar.gz");
        assert_eq!(resp_canon.status, 200);
        assert_eq!(resp_canon.body, b"canonical-tarball");
    }
}
