//! Wave 4 Self-Hosted Forge features:
//! - PR Creation (`GET/POST /pulls/new`) & Inline Line-by-Line Code Review Comments
//! - Self-Hosted Releases & Binary Asset Upload/Download with SHA-256
//! - Webhooks with Pure-Rust HMAC-SHA256 Signing (`X-Arks-Signature-256`) & Delivery Logs
//! - Branch Protection Rules UI & Live Delete Protection Enforcement

#[cfg(test)]
mod tests;
mod webhooks;

pub use webhooks::{
    LoopbackWebhookGuard, allow_loopback_webhooks_for_repo, dispatch_webhook_event,
    handle_create_webhook, handle_delete_webhook, handle_test_webhook, is_ssrf_blocked_url,
    render_webhooks,
};
#[cfg(test)]
use webhooks::{hmac_sha256_hex, is_ssrf_blocked_url_strict};

use super::code::render_safe_markdown_with_mount;
use super::store::{
    BranchRule, ForgeStore, InlineComment, PullRequestRecord, ReleaseAsset, ReleaseRecord,
    now_unix, parse_form_urlencoded,
};
use super::{ActiveTab, RepoContext, format_timestamp, html_escape, render_page};
use crate::http::{HttpRequest, HttpResponse};
use crate::web::core::url_encode_component;
use arks_repo::Repository;
use sha2::{Digest, Sha256};
use std::fs;

fn sha256_hex(data: &[u8]) -> String {
    let d = Sha256::digest(data);
    let mut s = String::with_capacity(64);
    for b in d {
        s.push_str(&format!("{b:02x}"));
    }
    s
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
        if let Some(blob_oid) = tree_map.get(&path)
            && let Some(bytes) = super::load_blob(repo, blob_oid)
        {
            return Some((path, String::from_utf8_lossy(&bytes).into_owned()));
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
        if let Some(blob_oid) = tree_map.get(&path)
            && let Some(bytes) = super::load_blob(repo, blob_oid)
        {
            return Some((path, String::from_utf8_lossy(&bytes).into_owned()));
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
            && let Some(c) = pr.inline_comments.iter_mut().find(|c| c.id == id)
        {
            c.resolved = !c.resolved;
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

/// The pattern of a branch rule as part of an address; its slashes stay.
fn rule_address(pattern: &str) -> String {
    let parts: Vec<String> = pattern.split('/').map(url_encode_component).collect();
    parts.join("/")
}

/// Render `GET /settings/branches` — Branch Protection Rules UI.
pub fn render_branch_rules(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let mut rows = String::new();
    for r in &store.branch_rules {
        let signed_badge = if r.require_signed_attestation {
            format!(
                " <span class=\"badge badge-green\">Signed DSSE ({} keys)</span>",
                r.trusted_attestation_keys.len()
            )
        } else {
            String::new()
        };
        rows.push_str(&format!(
            "<tr><td><code>{}</code>{signed_badge}</td>\
             <td>require_pr={} · required_reviews={} · block_force_push={} · block_delete={} · require_attestation={} · require_signed_attestation={}</td>\
             <td class=\"u-right\"><form method=\"post\" action=\"{m}/settings/branches/{}/delete\">\
             {csrf}\
             <button class=\"btn\" type=\"submit\">Delete</button></form></td></tr>",
            html_escape(&r.pattern),
            r.require_pr,
            r.required_reviews,
            r.block_force_push,
            r.block_delete,
            r.require_attestation,
            r.require_signed_attestation,
            rule_address(&r.pattern),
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
           <label><input type=\"checkbox\" name=\"require_signed_attestation\" value=\"1\" /> Require signed DSSE attestation</label>\
           <textarea class=\"input\" name=\"trusted_attestation_keys\" rows=\"2\" placeholder=\"Trusted Ed25519 keys (comma or newline separated)\"></textarea>\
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
    let trusted_attestation_keys: Vec<String> = form
        .get("trusted_attestation_keys")
        .map(|raw| {
            let mut out = Vec::new();
            for part in raw.split([',', '\n', '\r']) {
                let trimmed = part.trim();
                if !trimmed.is_empty() && !out.iter().any(|k: &String| k == trimmed) {
                    out.push(trimmed.to_string());
                }
            }
            out
        })
        .unwrap_or_default();
    store.branch_rules.retain(|r| r.pattern != pattern);
    store.branch_rules.push(BranchRule {
        pattern: pattern.to_string(),
        require_pr: form.get("require_pr").map(String::as_str) == Some("1"),
        block_force_push: form.get("block_force_push").map(String::as_str) == Some("1"),
        block_delete: form.get("block_delete").map(String::as_str) == Some("1"),
        required_reviews,
        require_attestation: form.get("require_attestation").map(String::as_str) == Some("1"),
        require_signed_attestation: form.get("require_signed_attestation").map(String::as_str)
            == Some("1"),
        trusted_attestation_keys,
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
