//! Browser Web File Editor (`GET/POST /edit/<rev>/<path>`, `GET/POST /new/<rev>`)
//! and `@mention` Notifications Inbox (`GET /notifications`) for `arks serve` Web UI.
//!
//! Writes Git blob, tree, and commit objects directly via `arks-repo` with atomic CAS
//! ref updates (zero `git` subprocess).

use super::auth_api::pusher_from_http;
use super::merge::write_nested_tree;
use super::store::{now_unix, parse_form_urlencoded};
use super::{
    ActiveTab, RepoContext, format_timestamp, html_escape, load_blob, render_page, resolve_rev_oid,
};
use crate::http::{HttpRequest, HttpResponse};
use crate::ref_gate::{GatedRefUpdate, apply_gated_ref_update_interactive};
use arks_object::{Commit, ObjectKind, RawObject, Signature, TreeMode};
use arks_repo::{PathEntries, Repository, commit_entries, commit_tree_map};
use arks_store::ObjectStore;

fn is_safe_repo_path(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && !path.ends_with('/')
        && !path.contains('\\')
        && !path
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == ".." || seg == ".git")
}

/// Render `GET /edit/<rev>/<path>` with current file contents and commit form.
pub fn render_edit_file(
    repo: &Repository,
    ctx: &RepoContext,
    rev: &str,
    subpath: &str,
) -> HttpResponse {
    if !is_safe_repo_path(subpath) {
        return render_page(
            400,
            ctx,
            ActiveTab::Code,
            "Invalid path",
            "Invalid file path.",
        );
    }
    let Some(commit_oid) = resolve_rev_oid(repo, rev) else {
        return render_page(404, ctx, ActiveTab::Code, "Not found", "Branch not found.");
    };
    let Ok(tree_map) = commit_tree_map(repo, &commit_oid) else {
        return render_page(500, ctx, ActiveTab::Code, "Error", "Failed to read tree.");
    };
    let current_text = tree_map
        .get(subpath)
        .and_then(|oid| load_blob(repo, oid))
        .map(|b| String::from_utf8_lossy(&b).into_owned())
        .unwrap_or_default();

    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let body = format!(
        "<div class=\"toolbar\">\
           <div class=\"toolbar-group\"><a href=\"{m}/blob/{}/{}\">← Cancel</a> \
           <strong>Edit {}</strong> <span class=\"badge\">{}</span></div>\
         </div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Web File Editor</strong></div>\
         <form class=\"card-body u-stack u-gap-25\" method=\"post\" action=\"{m}/edit/{}/{}\">\
           {csrf}\
           <textarea class=\"input mono\" name=\"content\" rows=\"18\">{}</textarea>\
           <div class=\"u-flex u-gap-2 u-wrap\">\
             <input class=\"input u-grow-2\" type=\"text\" name=\"message\" placeholder=\"Commit message (default: Update file)\" />\
             <input class=\"input u-grow\" type=\"text\" name=\"author\" placeholder=\"Author (default: operator)\" />\
             <button class=\"btn btn-primary\" type=\"submit\">Commit changes</button>\
           </div>\
         </form></div>",
        html_escape(rev),
        html_escape(subpath),
        html_escape(subpath),
        html_escape(rev),
        html_escape(rev),
        html_escape(subpath),
        html_escape(&current_text),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Code,
        &format!("Edit {subpath} — {}", ctx.name),
        &body,
    )
}

/// Render `GET /new/<rev>` form to create a new file directly on branch `rev`.
pub fn render_new_file(_repo: &Repository, ctx: &RepoContext, rev: &str) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let body = format!(
        "<div class=\"toolbar\">\
           <div class=\"toolbar-group\"><a href=\"{m}/tree/{}\">← Cancel</a> \
           <strong>New File on {}</strong></div>\
         </div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Create File</strong></div>\
         <form class=\"card-body u-stack u-gap-25\" method=\"post\" action=\"{m}/new/{}\">\
           {csrf}\
           <input class=\"input mono\" type=\"text\" name=\"path\" placeholder=\"Relative path (e.g. docs/notes.md)\" required />\
           <textarea class=\"input mono\" name=\"content\" rows=\"16\" placeholder=\"File contents...\"></textarea>\
           <div class=\"u-flex u-gap-2 u-wrap\">\
             <input class=\"input u-grow-2\" type=\"text\" name=\"message\" placeholder=\"Commit message\" />\
             <input class=\"input u-grow\" type=\"text\" name=\"author\" placeholder=\"Author (default: operator)\" />\
             <button class=\"btn btn-primary\" type=\"submit\">Create &amp; Commit</button>\
           </div>\
         </form></div>",
        html_escape(rev),
        html_escape(rev),
        html_escape(rev),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Code,
        &format!("New file — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /edit/<rev>/<path>` committing updated file contents to `refs/heads/<rev>`.
pub fn handle_save_file(
    repo: &mut Repository,
    ctx: &RepoContext,
    rev: &str,
    subpath: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let content = form.get("content").cloned().unwrap_or_default();
    let msg = form
        .get("message")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("{s}\n"))
        .unwrap_or_else(|| format!("Update {subpath}\n"));
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("operator")
        .to_string();
    commit_single_file(repo, ctx, rev, subpath, &content, &msg, &author, req)
}

/// Handle `POST /new/<rev>` creating a new file and committing it to `refs/heads/<rev>`.
pub fn handle_create_file(
    repo: &mut Repository,
    ctx: &RepoContext,
    rev: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let path = form.get("path").map(|s| s.trim()).unwrap_or("");
    let content = form.get("content").cloned().unwrap_or_default();
    let msg = form
        .get("message")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(|s| format!("{s}\n"))
        .unwrap_or_else(|| format!("Create {path}\n"));
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("operator")
        .to_string();
    commit_single_file(repo, ctx, rev, path, &content, &msg, &author, req)
}

/// Put `content` at `path`. An executable file stays executable.
fn put_file(files: &mut PathEntries, path: &str, content: arks_oid::Oid) {
    let mode = match files.get(path) {
        Some((TreeMode::Executable, _)) => TreeMode::Executable,
        _ => TreeMode::File,
    };
    files.insert(path.to_string(), (mode, content));
}

#[allow(clippy::too_many_arguments)]
fn commit_single_file(
    repo: &mut Repository,
    ctx: &RepoContext,
    branch: &str,
    rel_path: &str,
    content: &str,
    message: &str,
    author_name: &str,
    req: &HttpRequest,
) -> HttpResponse {
    if !is_safe_repo_path(rel_path) {
        return render_page(
            400,
            ctx,
            ActiveTab::Code,
            "Invalid path",
            "<div class=\"card\"><div class=\"card-body\">Invalid repository file path.</div></div>",
        );
    }
    let full_ref = format!("refs/heads/{branch}");
    let Ok(base_oid) = repo.refs().resolve(&full_ref) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Code,
            "Branch not found",
            "<div class=\"card\"><div class=\"card-body\">Target branch not found.</div></div>",
        );
    };
    let Ok(mut files) = commit_entries(repo, &base_oid) else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Tree error",
            "<div class=\"card\"><div class=\"card-body\">Failed to load branch tree.</div></div>",
        );
    };

    let fmt = repo.object_format();
    let blob_raw = RawObject {
        kind: ObjectKind::Blob,
        payload: content.as_bytes().to_vec(),
    };
    let Ok(blob_oid) = repo.store_mut().put(fmt, &blob_raw) else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Write error",
            "<div class=\"card\"><div class=\"card-body\">Failed to write blob object.</div></div>",
        );
    };

    put_file(&mut files, rel_path, blob_oid);

    let Ok(tree_oid) = write_nested_tree(repo, &files) else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Tree write error",
            "<div class=\"card\"><div class=\"card-body\">Failed to write updated tree.</div></div>",
        );
    };

    let sig = Signature {
        name: author_name.to_string(),
        email: format!("{}@example.com", author_name.replace(' ', ".")),
        timestamp: now_unix(),
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: vec![base_oid],
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: message.to_string(),
    };
    let Ok(commit_bytes) = commit.encode() else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Commit encode error",
            "Failed to encode commit.",
        );
    };
    let commit_raw = RawObject {
        kind: ObjectKind::Commit,
        payload: commit_bytes,
    };
    let Ok(new_oid) = repo.store_mut().put(fmt, &commit_raw) else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Commit write error",
            "Failed to write commit object.",
        );
    };
    let store = ctx.forge_store(repo.common_dir());
    let pusher = pusher_from_http(&store, req);
    let upd = GatedRefUpdate {
        refname: full_ref,
        old_oid: Some(base_oid),
        new_oid: Some(new_oid),
        allow_non_ff: false,
        pusher,
        allow_internal_arks_ref: false,
        trigger_ci: true,
    };
    if let Err(rej) = apply_gated_ref_update_interactive(repo, &upd) {
        return render_page(
            rej.http_status(),
            ctx,
            ActiveTab::Code,
            "Ref update refused",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(rej.message())
            ),
        );
    }
    ctx.redirect(&format!("/blob/{branch}/{rel_path}"))
}

/// Extract `@username` mentions from free text.
pub fn extract_mentions(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    for word in text.split_whitespace() {
        if let Some(rest) = word.strip_prefix('@') {
            let clean: String = rest
                .chars()
                .take_while(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                .collect();
            if !clean.is_empty() && !out.iter().any(|m: &String| m.eq_ignore_ascii_case(&clean)) {
                out.push(clean);
            }
        }
    }
    out
}

/// Render `GET /notifications` listing `@mentions` across Issues, comments, and PR reviews.
pub fn render_notifications(repo: &Repository, ctx: &RepoContext, query: &str) -> HttpResponse {
    let m = ctx.mount_prefix();
    let store = ctx.forge_store(repo.common_dir());
    let params = parse_form_urlencoded(query.as_bytes());
    let user_filter = params
        .get("user")
        .map(|s| s.trim().trim_start_matches('@').to_string())
        .filter(|s| !s.is_empty());

    let mut items = Vec::new();
    for issue in &store.issues {
        for mention in extract_mentions(&format!("{} {}", issue.title, issue.body)) {
            if user_filter
                .as_deref()
                .is_none_or(|u| u.eq_ignore_ascii_case(&mention))
            {
                items.push((
                    issue.created_at,
                    mention,
                    format!("{m}/issues/{}", issue.id),
                    format!("Issue #{}: {}", issue.id, issue.title),
                    issue.author.clone(),
                ));
            }
        }
        for c in &issue.comments {
            for mention in extract_mentions(&c.body) {
                if user_filter
                    .as_deref()
                    .is_none_or(|u| u.eq_ignore_ascii_case(&mention))
                {
                    items.push((
                        c.created_at,
                        mention,
                        format!("{m}/issues/{}", issue.id),
                        format!("Comment on Issue #{}", issue.id),
                        c.author.clone(),
                    ));
                }
            }
        }
    }
    for prc in &store.pr_comments {
        for mention in extract_mentions(&prc.body) {
            if user_filter
                .as_deref()
                .is_none_or(|u| u.eq_ignore_ascii_case(&mention))
            {
                items.push((
                    prc.created_at,
                    mention,
                    format!("{m}/pulls/{}", prc.branch),
                    format!("PR review on {}", prc.branch),
                    prc.author.clone(),
                ));
            }
        }
    }
    items.sort_by_key(|a| std::cmp::Reverse(a.0));

    let mut rows = String::new();
    for (ts, mentioned, href, label, by) in &items {
        rows.push_str(&format!(
            "<tr><td><span class=\"badge\">@{}</span> <a href=\"{}\"><strong>{}</strong></a>\
             <div class=\"muted\">mentioned by {} · {}</div></td></tr>",
            html_escape(mentioned),
            html_escape(href),
            html_escape(label),
            html_escape(by),
            html_escape(&format_timestamp(*ts)),
        ));
    }
    if rows.is_empty() {
        rows.push_str(
            "<tr><td class=\"muted\">No @mentions found yet. Mention someone with <code>@username</code> in any issue or PR comment.</td></tr>",
        );
    }

    let u_val = user_filter.as_deref().map(html_escape).unwrap_or_default();
    let body = format!(
        "<div class=\"toolbar\">\
           <div class=\"toolbar-group\"><strong>Notifications &amp; Mentions</strong>\
           <span class=\"badge badge-green\">{}</span></div>\
           <form method=\"get\" action=\"{m}/notifications\" class=\"u-flex u-gap-1\">\
             <input class=\"input\" type=\"text\" name=\"user\" value=\"{u_val}\" placeholder=\"Filter @user...\" />\
             <button class=\"btn\" type=\"submit\">Filter</button>\
           </form></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Inbox</strong></div>\
         <table class=\"tree-table\">{rows}</table></div>",
        items.len()
    );
    render_page(
        200,
        ctx,
        ActiveTab::Code,
        &format!("Notifications — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /delete/<rev>/<path>` removing a file purely via `arks-repo` object store + CAS ref update.
pub fn handle_delete_file(
    repo: &mut Repository,
    ctx: &RepoContext,
    rev: &str,
    rel_path: &str,
    req: &HttpRequest,
) -> HttpResponse {
    if !is_safe_repo_path(rel_path) {
        return render_page(
            400,
            ctx,
            ActiveTab::Code,
            "Invalid path",
            "Unsafe file path.",
        );
    }
    let form = parse_form_urlencoded(&req.body);
    let msg = form
        .get("message")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("Delete {rel_path}"));
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("Web Editor");
    let ref_name = format!("refs/heads/{rev}");
    let Ok(parent_oid) = repo.refs().resolve(&ref_name) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Code,
            "Branch not found",
            "Target branch not found.",
        );
    };
    let Ok(mut files) = commit_entries(repo, &parent_oid) else {
        return render_page(500, ctx, ActiveTab::Code, "Error", "Failed to read tree.");
    };
    if files.remove(rel_path).is_none() {
        return render_page(
            404,
            ctx,
            ActiveTab::Code,
            "Not found",
            "File not found in branch.",
        );
    }
    let Ok(new_tree) = write_nested_tree(repo, &files) else {
        return render_page(500, ctx, ActiveTab::Code, "Error", "Failed to write tree.");
    };
    let sig = Signature {
        name: author.to_string(),
        email: "webeditor@example.com".into(),
        timestamp: now_unix(),
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: new_tree,
        parents: vec![parent_oid],
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: format!("{msg}\n"),
    };
    let fmt = repo.object_format();
    let Ok(commit_bytes) = commit.encode() else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Error",
            "Failed to encode commit.",
        );
    };
    let Ok(new_commit) = repo.store_mut().put(
        fmt,
        &RawObject {
            kind: ObjectKind::Commit,
            payload: commit_bytes,
        },
    ) else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Error",
            "Failed to write commit.",
        );
    };
    let store = ctx.forge_store(repo.common_dir());
    let pusher = pusher_from_http(&store, req);
    let upd = GatedRefUpdate {
        refname: ref_name,
        old_oid: Some(parent_oid),
        new_oid: Some(new_commit),
        allow_non_ff: false,
        pusher,
        allow_internal_arks_ref: false,
        trigger_ci: true,
    };
    if let Err(rej) = apply_gated_ref_update_interactive(repo, &upd) {
        return render_page(
            rej.http_status(),
            ctx,
            ActiveTab::Code,
            "Ref update refused",
            &html_escape(rej.message()),
        );
    }
    ctx.redirect(&format!("/tree/{rev}"))
}

/// Handle `POST /upload/<rev>` uploading a file (plain text or base64 content) directly into `arks-repo`.
pub fn handle_upload_file(
    repo: &mut Repository,
    ctx: &RepoContext,
    rev: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let rel_path = form.get("path").map(|s| s.trim()).unwrap_or("");
    if !is_safe_repo_path(rel_path) {
        return render_page(
            400,
            ctx,
            ActiveTab::Code,
            "Invalid path",
            "Unsafe upload path.",
        );
    }
    let raw_bytes = if let Some(b64) = form.get("content_base64").filter(|s| !s.trim().is_empty()) {
        decode_simple_base64(b64.trim()).unwrap_or_default()
    } else {
        form.get("content")
            .cloned()
            .unwrap_or_default()
            .into_bytes()
    };
    let msg = form
        .get("message")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| format!("Upload {rel_path}"));
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("Web Uploader");
    let ref_name = format!("refs/heads/{rev}");
    let parent_oid = repo.refs().resolve(&ref_name).ok();
    let files = parent_oid.map(|parent| commit_entries(repo, &parent));
    let Ok(mut files) = files.unwrap_or_else(|| Ok(PathEntries::new())) else {
        return render_page(500, ctx, ActiveTab::Code, "Error", "Failed to read tree.");
    };
    let fmt = repo.object_format();
    let Ok(blob_oid) = repo.store_mut().put(
        fmt,
        &RawObject {
            kind: ObjectKind::Blob,
            payload: raw_bytes,
        },
    ) else {
        return render_page(500, ctx, ActiveTab::Code, "Error", "Failed to write blob.");
    };
    put_file(&mut files, rel_path, blob_oid);
    let Ok(new_tree) = write_nested_tree(repo, &files) else {
        return render_page(500, ctx, ActiveTab::Code, "Error", "Failed to write tree.");
    };
    let sig = Signature {
        name: author.to_string(),
        email: "webeditor@example.com".into(),
        timestamp: now_unix(),
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: new_tree,
        parents: parent_oid.into_iter().collect(),
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: format!("{msg}\n"),
    };
    let Ok(commit_bytes) = commit.encode() else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Error",
            "Failed to encode commit.",
        );
    };
    let Ok(new_commit) = repo.store_mut().put(
        fmt,
        &RawObject {
            kind: ObjectKind::Commit,
            payload: commit_bytes,
        },
    ) else {
        return render_page(
            500,
            ctx,
            ActiveTab::Code,
            "Error",
            "Failed to write commit.",
        );
    };
    let store = ctx.forge_store(repo.common_dir());
    let pusher = pusher_from_http(&store, req);
    let upd = GatedRefUpdate {
        refname: ref_name,
        old_oid: parent_oid,
        new_oid: Some(new_commit),
        allow_non_ff: false,
        pusher,
        allow_internal_arks_ref: false,
        trigger_ci: true,
    };
    if let Err(rej) = apply_gated_ref_update_interactive(repo, &upd) {
        return render_page(
            rej.http_status(),
            ctx,
            ActiveTab::Code,
            "Ref update refused",
            &html_escape(rej.message()),
        );
    }
    ctx.redirect(&format!("/blob/{rev}/{rel_path}"))
}

fn decode_simple_base64(input: &str) -> Option<Vec<u8>> {
    let bytes: Vec<u8> = input.bytes().filter(|b| !b.is_ascii_whitespace()).collect();
    if !bytes.len().is_multiple_of(4) {
        return None;
    }
    let val = |b: u8| -> Option<u8> {
        match b {
            b'A'..=b'Z' => Some(b - b'A'),
            b'a'..=b'z' => Some(b - b'a' + 26),
            b'0'..=b'9' => Some(b - b'0' + 52),
            b'+' => Some(62),
            b'/' => Some(63),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(bytes.len() * 3 / 4);
    for chunk in bytes.as_chunks::<4>().0 {
        let a = val(chunk[0])?;
        let b = val(chunk[1])?;
        out.push((a << 2) | (b >> 4));
        if chunk[2] != b'=' {
            let c = val(chunk[2])?;
            out.push((b << 4) | (c >> 2));
            if chunk[3] != b'=' {
                let d = val(chunk[3])?;
                out.push((c << 6) | d);
            }
        }
    }
    Some(out)
}

fn is_valid_ref_segment(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 120
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.contains("..")
        && !name.contains('\\')
        && !name.contains(' ')
        && !name.starts_with('-')
}

/// Handle `POST /branches/create` creating a new branch from an existing ref/branch.
pub fn handle_create_branch(
    repo: &mut Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let name = form.get("name").map(|s| s.trim()).unwrap_or("");
    let from = form
        .get("from")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&ctx.default_branch);
    if !is_valid_ref_segment(name) {
        return render_page(
            400,
            ctx,
            ActiveTab::Code,
            "Invalid branch",
            "Invalid branch name.",
        );
    }
    let Some(target_oid) = super::resolve_rev_oid(repo, from) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Code,
            "Base not found",
            "Base revision not found.",
        );
    };
    let ref_name = format!("refs/heads/{name}");
    if repo.refs().resolve(&ref_name).is_ok() {
        return render_page(
            409,
            ctx,
            ActiveTab::Code,
            "Branch exists",
            "Branch already exists.",
        );
    }
    let store = ctx.forge_store(repo.common_dir());
    let pusher = pusher_from_http(&store, req);
    let upd = GatedRefUpdate {
        refname: ref_name,
        old_oid: None,
        new_oid: Some(target_oid),
        allow_non_ff: false,
        pusher,
        allow_internal_arks_ref: false,
        trigger_ci: false,
    };
    if let Err(rej) = apply_gated_ref_update_interactive(repo, &upd) {
        return render_page(
            rej.http_status(),
            ctx,
            ActiveTab::Code,
            "Error",
            &html_escape(rej.message()),
        );
    }
    ctx.redirect("/branches")
}

/// Handle `POST /tags/create` creating a new lightweight tag on an existing ref/branch.
pub fn handle_create_tag(
    repo: &mut Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let name = form.get("name").map(|s| s.trim()).unwrap_or("");
    let target = form
        .get("target")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or(&ctx.default_branch);
    if !is_valid_ref_segment(name) {
        return render_page(
            400,
            ctx,
            ActiveTab::Code,
            "Invalid tag",
            "Invalid tag name.",
        );
    }
    let Some(target_oid) = super::resolve_rev_oid(repo, target) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Code,
            "Target not found",
            "Target revision not found.",
        );
    };
    let ref_name = format!("refs/tags/{name}");
    if repo.refs().resolve(&ref_name).is_ok() {
        return render_page(
            409,
            ctx,
            ActiveTab::Code,
            "Tag exists",
            "Tag already exists.",
        );
    }
    let store = ctx.forge_store(repo.common_dir());
    let pusher = pusher_from_http(&store, req);
    let upd = GatedRefUpdate {
        refname: ref_name,
        old_oid: None,
        new_oid: Some(target_oid),
        allow_non_ff: false,
        pusher,
        allow_internal_arks_ref: false,
        trigger_ci: false,
    };
    if let Err(rej) = apply_gated_ref_update_interactive(repo, &upd) {
        return render_page(
            rej.http_status(),
            ctx,
            ActiveTab::Code,
            "Error",
            &html_escape(rej.message()),
        );
    }
    ctx.redirect("/tags")
}

#[cfg(test)]
mod tests {
    use super::super::merge::tests::{commit, entry, repository};
    use super::*;
    use TreeMode::{Executable, File, Gitlink, Symlink};

    fn context() -> RepoContext {
        RepoContext {
            name: "r".into(),
            description: String::new(),
            default_branch: "main".into(),
            branches: Vec::new(),
            tags: Vec::new(),
            clone_url: "http://127.0.0.1/".into(),
            has_lfs: false,
            mount: crate::web::core::ctx::MountPrefix::root(),
            session: None,
            csrf_override: None,
            htmx: crate::web::core::ctx::HtmxInfo::default(),
            store: None,
        }
    }

    #[test]
    fn an_empty_repository_takes_its_first_upload() {
        let (_dir, mut repo) = repository();
        let new = entry(&mut repo, File, "new");
        let body = b"path=d/f&content=new".to_vec();
        let req = HttpRequest::new("POST", "/", "", body);
        let response = handle_upload_file(&mut repo, &context(), "main", &req);
        assert_eq!(response.status, 303);
        let tip = repo.refs().resolve("refs/heads/main").unwrap();
        let entries = commit_entries(&repo, &tip).unwrap();
        assert_eq!(entries, PathEntries::from([("d/f".to_string(), new)]));
    }

    #[test]
    fn a_change_of_one_file_leaves_the_other_entries_alone() {
        let (_dir, mut repo) = repository();
        let link = entry(&mut repo, Symlink, "run");
        let run = entry(&mut repo, Executable, "x\n");
        let text = entry(&mut repo, File, "f\n");
        let sub = (Gitlink, arks_oid::Oid::from_hex(&"1".repeat(40)).unwrap());
        let start = [("l", link), ("run", run), ("d/f", text), ("sub", sub)];
        let start = commit(&mut repo, &[], &start);
        let ctx = context();
        let new = entry(&mut repo, File, "new").1;
        let before = commit_entries(&repo, &start).unwrap();
        for (action, path, after) in [
            ("save", "d/f", Some((File, new))),
            ("save", "run", Some((Executable, new))),
            ("upload", "run", Some((Executable, new))),
            ("upload", "d/g", Some((File, new))),
            ("delete", "d/f", None),
        ] {
            let main = "refs/heads/main";
            repo.refs_mut().update(main, &start, None).unwrap();
            let body = format!("path={path}&content=new");
            let req = HttpRequest::new("POST", "/", "", body.into_bytes());
            let response = match action {
                "save" => handle_save_file(&mut repo, &ctx, "main", path, &req),
                "upload" => handle_upload_file(&mut repo, &ctx, "main", &req),
                _ => handle_delete_file(&mut repo, &ctx, "main", path, &req),
            };
            assert_eq!(response.status, 303, "{action} {path}");
            let mut expected = before.clone();
            expected.remove(path);
            expected.extend(after.map(|entry| (path.to_string(), entry)));
            let tip = repo.refs().resolve(main).unwrap();
            let entries = commit_entries(&repo, &tip).unwrap();
            assert_eq!(entries, expected, "{action} {path}");
        }
    }
}
