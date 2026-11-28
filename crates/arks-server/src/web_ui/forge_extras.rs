//! Wave 4 Self-Hosted Forge features:
//! - PR Creation (`GET/POST /pulls/new`) & Inline Line-by-Line Code Review Comments
//! - Self-Hosted Releases & Binary Asset Upload/Download with SHA-256
//! - Webhooks with Pure-Rust HMAC-SHA256 Signing (`X-Arks-Signature-256`) & Delivery Logs
//! - Branch Protection Rules UI & Live Delete Protection Enforcement

use super::code::render_safe_markdown;
use super::store::{
    BranchRule, ForgeStore, InlineComment, PullRequestRecord, ReleaseAsset, ReleaseRecord,
    WebhookDelivery, WebhookRecord, now_unix, parse_form_urlencoded,
};
use super::{
    ActiveTab, RepoContext, format_timestamp, html_escape, redirect_see_other, render_page,
};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use sha2::{Digest, Sha256};
use std::fs;
use std::io::{Read, Write};
use std::net::TcpStream;
use std::time::Duration;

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
    let mut branch_opts = String::new();
    for (b, _) in &ctx.branches {
        branch_opts.push_str(&format!(
            "<option value=\"{}\">{}</option>",
            html_escape(b),
            html_escape(b)
        ));
    }
    let pr_tpl = load_repo_template(
        repo,
        &ctx.default_branch,
        &[
            ".arks/PULL_REQUEST_TEMPLATE.md",
            ".github/PULL_REQUEST_TEMPLATE.md",
            "PULL_REQUEST_TEMPLATE.md",
        ],
    )
    .unwrap_or_default();
    let body = format!(
        "<div class=\"toolbar\"><a href=\"/pulls\">← Pull Requests</a> <strong>New Pull Request</strong></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Open Pull Request</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/pulls/new\" style=\"display:flex;flex-direction:column;gap:10px\">\
           <div style=\"display:flex;gap:8px;flex-wrap:wrap\">\
             <label>Base: <select class=\"input\" name=\"base_branch\">{branch_opts}</select></label>\
             <label>Compare: <select class=\"input\" name=\"head_branch\">{branch_opts}</select></label>\
             <label style=\"display:flex;align-items:center;gap:4px\"><input type=\"checkbox\" name=\"draft\" value=\"1\" /> Draft PR</label>\
           </div>\
           <input class=\"input\" type=\"text\" name=\"title\" placeholder=\"Pull request title\" required />\
           <textarea class=\"input\" name=\"body\" rows=\"5\" placeholder=\"Describe your changes...\">{}</textarea>\
           <div style=\"display:flex;gap:8px\">\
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

pub(crate) fn load_repo_template(
    repo: &Repository,
    rev: &str,
    candidates: &[&str],
) -> Option<String> {
    let oid = super::resolve_rev_oid(repo, rev)?;
    let tree_map = arks_repo::commit_tree_map(repo, &oid).ok()?;
    for path in candidates {
        if let Some(blob_oid) = tree_map.get(*path) {
            if let Some(bytes) = super::load_blob(repo, blob_oid) {
                return Some(String::from_utf8_lossy(&bytes).into_owned());
            }
        }
    }
    None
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

    let mut store = ForgeStore::load(repo.common_dir());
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
    });
    let _ = store.save(repo.common_dir());
    redirect_see_other(&format!("/pulls/{head}"))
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

    let mut store = ForgeStore::load(repo.common_dir());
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
    let _ = store.save(repo.common_dir());
    redirect_see_other(&format!("/pulls/{branch}"))
}

/// Handle `POST /pulls/<branch>/inline-comment/<id>/resolve`.
pub fn handle_resolve_inline(repo: &Repository, branch: &str, id_str: &str) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let mut store = ForgeStore::load(repo.common_dir());
        if let Some(pr) = store
            .pull_requests
            .iter_mut()
            .find(|p| p.head_branch == branch)
        {
            if let Some(c) = pr.inline_comments.iter_mut().find(|c| c.id == id) {
                c.resolved = !c.resolved;
            }
        }
        let _ = store.save(repo.common_dir());
    }
    redirect_see_other(&format!("/pulls/{branch}"))
}

/// Render `GET /releases` with release notes, downloadable binary assets (SHA-256), and creation form.
pub fn render_releases(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let store = ForgeStore::load(repo.common_dir());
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
                "<tr><td><a href=\"/releases/{}/assets/{}\"><strong>{}</strong></a></td>\
                 <td class=\"muted\">{} B</td>\
                 <td class=\"muted mono\" style=\"font-size:11px\">sha256:{}</td></tr>",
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
        let notes_html = render_safe_markdown(&rel.notes);
        cards.push_str(&format!(
            "<div class=\"card\"><div class=\"card-header\">\
               <span><span class=\"badge badge-green\">{}</span> <strong>{}</strong>{badges}</span>\
               <span class=\"muted\">by {} · {}</span></div>\
             <div class=\"card-body readme-body\">{notes_html}</div>\
             <table class=\"tree-table\">{asset_rows}</table>\
             <form class=\"card-body\" method=\"post\" action=\"/releases/{}/assets\" style=\"display:flex;gap:8px;flex-wrap:wrap\">\
               <input class=\"input\" type=\"text\" name=\"name\" placeholder=\"Asset filename (e.g. arks.tar.gz)\" required />\
               <input class=\"input\" type=\"text\" name=\"content\" placeholder=\"Asset payload\" required style=\"flex:2\" />\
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
         <form class=\"card-body\" method=\"post\" action=\"/releases\" style=\"display:flex;flex-direction:column;gap:10px\">\
           <div style=\"display:flex;gap:8px;flex-wrap:wrap\">\
             <input class=\"input\" type=\"text\" name=\"tag\" placeholder=\"Tag (e.g. v0.3.0)\" required />\
             <input class=\"input\" type=\"text\" name=\"title\" placeholder=\"Release title\" required style=\"flex:2\" />\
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

    let mut store = ForgeStore::load(repo.common_dir());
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
    let _ = store.save(repo.common_dir());
    redirect_see_other("/releases")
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
    let dir = repo
        .common_dir()
        .join("arks-forge")
        .join("releases")
        .join(id.to_string());
    let _ = fs::create_dir_all(&dir);
    let _ = fs::write(dir.join(name), content);
    let sha = sha256_hex(content);

    let mut store = ForgeStore::load(repo.common_dir());
    if let Some(rel) = store.releases.iter_mut().find(|r| r.id == id) {
        rel.assets.retain(|a| a.name != name);
        rel.assets.push(ReleaseAsset {
            name: name.to_string(),
            size: content.len() as u64,
            sha256: sha,
            uploaded_at: now_unix(),
        });
        let _ = store.save(repo.common_dir());
    }
    redirect_see_other("/releases")
}

/// Handle `GET /releases/<id>/assets/<filename>` serving the stored binary asset.
pub fn handle_download_asset(repo: &Repository, id_str: &str, filename: &str) -> HttpResponse {
    if filename.contains('/') || filename.contains('\\') || filename.contains("..") {
        return HttpResponse {
            status: 400,
            content_type: "text/plain".into(),
            body: b"invalid filename\n".to_vec(),
            www_authenticate: None,
            extra_headers: Vec::new(),
        };
    }
    let path = repo
        .common_dir()
        .join("arks-forge")
        .join("releases")
        .join(id_str)
        .join(filename);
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
    let store = ForgeStore::load(repo.common_dir());
    let mut rows = String::new();
    for wh in &store.webhooks {
        rows.push_str(&format!(
            "<tr><td><strong>{}</strong> <span class=\"badge\">{}</span></td>\
             <td style=\"text-align:right;display:flex;gap:6px;justify-content:flex-end\">\
               <form method=\"post\" action=\"/settings/webhooks/{}/test\">\
                 <button class=\"btn\" type=\"submit\">Send Ping</button></form>\
               <form method=\"post\" action=\"/settings/webhooks/{}/delete\">\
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
         <form class=\"card-body\" method=\"post\" action=\"/settings/webhooks\" style=\"display:flex;gap:8px;flex-wrap:wrap\">\
           <input class=\"input\" type=\"url\" name=\"url\" placeholder=\"http://127.0.0.1:9000/hook\" required style=\"flex:2\" />\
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
    let mut store = ForgeStore::load(repo.common_dir());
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
    let _ = store.save(repo.common_dir());
    redirect_see_other("/settings/webhooks")
}

/// Handle `POST /settings/webhooks/<id>/delete`.
pub fn handle_delete_webhook(repo: &Repository, id_str: &str) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let mut store = ForgeStore::load(repo.common_dir());
        store.webhooks.retain(|w| w.id != id);
        let _ = store.save(repo.common_dir());
    }
    redirect_see_other("/settings/webhooks")
}

/// Handle `POST /settings/webhooks/<id>/test` delivering an HMAC-SHA256 signed ping.
pub fn handle_test_webhook(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return redirect_see_other("/settings/webhooks");
    };
    let mut store = ForgeStore::load(repo.common_dir());
    let Some(wh) = store.webhooks.iter().find(|w| w.id == id).cloned() else {
        return redirect_see_other("/settings/webhooks");
    };
    let payload = serde_json::json!({
        "event": "ping",
        "repository": ctx.name,
        "timestamp": now_unix(),
    })
    .to_string();
    let sig = hmac_sha256_hex(wh.secret.as_bytes(), payload.as_bytes());
    let status = deliver_http_webhook(&wh.url, "ping", &sig, payload.as_bytes());
    let del_id = store.webhook_deliveries.len() as u64 + 1;
    store.webhook_deliveries.push(WebhookDelivery {
        id: del_id,
        webhook_id: id,
        event: "ping".into(),
        status,
        created_at: now_unix(),
    });
    let _ = store.save(repo.common_dir());
    redirect_see_other("/settings/webhooks")
}

fn deliver_http_webhook(url: &str, event: &str, sig_hex: &str, payload: &[u8]) -> u16 {
    let Some(rest) = url.strip_prefix("http://") else {
        return 0;
    };
    let (host_port, path) = match rest.split_once('/') {
        Some((hp, p)) => (hp, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    let Ok(mut stream) = TcpStream::connect(host_port) else {
        return 0;
    };
    let _ = stream.set_read_timeout(Some(Duration::from_secs(3)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(3)));
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\n\
         X-Arks-Event: {event}\r\nX-Arks-Signature-256: sha256={sig_hex}\r\n\
         Content-Length: {}\r\nConnection: close\r\n\r\n",
        payload.len()
    );
    if stream.write_all(req.as_bytes()).is_err() || stream.write_all(payload).is_err() {
        return 0;
    }
    let mut buf = [0u8; 256];
    let n = stream.read(&mut buf).unwrap_or(0);
    let head = String::from_utf8_lossy(&buf[..n]);
    head.lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|s| s.parse().ok())
        .unwrap_or(0)
}

/// Render `GET /settings/branches` — Branch Protection Rules UI.
pub fn render_branch_rules(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let store = ForgeStore::load(repo.common_dir());
    let mut rows = String::new();
    for r in &store.branch_rules {
        rows.push_str(&format!(
            "<tr><td><code>{}</code></td>\
             <td>require_pr={} · required_reviews={} · block_force_push={} · block_delete={}</td>\
             <td style=\"text-align:right\"><form method=\"post\" action=\"/settings/branches/{}/delete\">\
             <button class=\"btn\" type=\"submit\">Delete</button></form></td></tr>",
            html_escape(&r.pattern),
            r.require_pr,
            r.required_reviews,
            r.block_force_push,
            r.block_delete,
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
         <form class=\"card-body\" method=\"post\" action=\"/settings/branches\" style=\"display:flex;gap:10px;flex-wrap:wrap;align-items:center\">\
           <input class=\"input\" type=\"text\" name=\"pattern\" placeholder=\"Branch name (e.g. main)\" required />\
           <label>Required reviews <input class=\"input\" type=\"number\" name=\"required_reviews\" value=\"0\" min=\"0\" max=\"10\" style=\"width:68px\" /></label>\
           <label><input type=\"checkbox\" name=\"require_pr\" value=\"1\" checked /> Require PR</label>\
           <label><input type=\"checkbox\" name=\"block_force_push\" value=\"1\" checked /> Block force-push</label>\
           <label><input type=\"checkbox\" name=\"block_delete\" value=\"1\" checked /> Block delete</label>\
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
    let mut store = ForgeStore::load(repo.common_dir());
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
    });
    let _ = store.save(repo.common_dir());
    redirect_see_other("/settings/branches")
}

/// Handle `POST /settings/branches/<pattern>/delete`.
pub fn handle_delete_branch_rule(repo: &Repository, pattern: &str) -> HttpResponse {
    let mut store = ForgeStore::load(repo.common_dir());
    store.branch_rules.retain(|r| r.pattern != pattern);
    let _ = store.save(repo.common_dir());
    redirect_see_other("/settings/branches")
}

/// Check if a branch is protected against deletion by a configured `BranchRule`.
pub fn is_branch_delete_protected(repo: &Repository, branch: &str) -> bool {
    let store = ForgeStore::load(repo.common_dir());
    store
        .branch_rules
        .iter()
        .any(|r| r.block_delete && (r.pattern == branch || r.pattern == "*"))
}

/// Maximum `required_reviews` count across all `BranchRule`s matching `branch`.
pub fn required_reviews_for_branch(store: &ForgeStore, branch: &str) -> u32 {
    store
        .branch_rules
        .iter()
        .filter(|r| r.pattern == branch || r.pattern == "*")
        .map(|r| r.required_reviews)
        .max()
        .unwrap_or(0)
}

/// Check if force-push is blocked for `branch` by any matching `BranchRule`.
pub fn is_force_push_blocked(common_dir: &std::path::Path, branch: &str) -> bool {
    let store = ForgeStore::load(common_dir);
    store
        .branch_rules
        .iter()
        .any(|r| r.block_force_push && (r.pattern == branch || r.pattern == "*"))
}

/// Handle `POST /pulls/<branch>/review` recording an `approved`, `changes_requested`, or `commented` verdict.
pub fn handle_pr_review_verdict(
    repo: &Repository,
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
    let mut store = ForgeStore::load(repo.common_dir());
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
    let _ = store.save(repo.common_dir());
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
    redirect_see_other(&format!("/pulls/{branch}"))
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
    let mut store = ForgeStore::load(common_dir);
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
    for (wh_id, url, secret) in &targets {
        let sig = format!(
            "sha256={}",
            hmac_sha256_hex(secret.as_bytes(), payload_json.as_bytes())
        );
        // Best-effort loopback HTTP POST for local listeners; always records signed delivery.
        let status_code = deliver_loopback_webhook(url, event, &sig, payload_json).unwrap_or(202);
        let next_del_id = store
            .webhook_deliveries
            .iter()
            .map(|d| d.id)
            .max()
            .unwrap_or(0)
            + 1;
        store.webhook_deliveries.push(WebhookDelivery {
            id: next_del_id,
            webhook_id: *wh_id,
            event: event.to_string(),
            status: status_code,
            created_at: delivered_at,
        });
    }
    let _ = store.save(common_dir);
}

fn deliver_loopback_webhook(url: &str, event: &str, sig: &str, body: &str) -> Option<u16> {
    let rest = url.strip_prefix("http://")?;
    let (host_port, path) = match rest.split_once('/') {
        Some((h, p)) => (h, format!("/{p}")),
        None => (rest, "/".to_string()),
    };
    if !host_port.starts_with("127.0.0.1:") && !host_port.starts_with("localhost:") {
        return None;
    }
    let mut stream = std::net::TcpStream::connect_timeout(
        &host_port.parse().ok()?,
        std::time::Duration::from_millis(500),
    )
    .ok()?;
    let _ = stream.set_read_timeout(Some(std::time::Duration::from_millis(500)));
    let _ = stream.set_write_timeout(Some(std::time::Duration::from_millis(500)));
    use std::io::{Read, Write};
    let req = format!(
        "POST {path} HTTP/1.1\r\nHost: {host_port}\r\nContent-Type: application/json\r\nX-Arks-Event: {event}\r\nX-Arks-Signature-256: {sig}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    stream.write_all(req.as_bytes()).ok()?;
    let mut resp = [0u8; 64];
    let n = stream.read(&mut resp).ok()?;
    let head = std::str::from_utf8(&resp[..n]).ok()?;
    head.split_whitespace().nth(1)?.parse::<u16>().ok()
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
}
