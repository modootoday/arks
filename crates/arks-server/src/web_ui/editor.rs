//! Browser Web File Editor (`GET/POST /edit/<rev>/<path>`, `GET/POST /new/<rev>`)
//! and `@mention` Notifications Inbox (`GET /notifications`) for `arks serve` Web UI.
//!
//! Writes Git blob, tree, and commit objects directly via `arks-repo` with atomic CAS
//! ref updates (zero `git` subprocess).

use super::merge::write_nested_tree;
use super::store::{ForgeStore, now_unix, parse_form_urlencoded};
use super::{
    ActiveTab, RepoContext, format_timestamp, html_escape, load_blob, redirect_see_other,
    render_page, resolve_rev_oid,
};
use crate::http::{HttpRequest, HttpResponse};
use arks_object::{Commit, ObjectKind, RawObject, Signature, TreeMode};
use arks_repo::{Repository, commit_tree_map};
use arks_store::ObjectStore;
use std::collections::BTreeMap;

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

    let body = format!(
        "<div class=\"toolbar\">\
           <div class=\"toolbar-group\"><a href=\"/blob/{}/{}\">← Cancel</a> \
           <strong>Edit {}</strong> <span class=\"badge\">{}</span></div>\
         </div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Web File Editor</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/edit/{}/{}\" style=\"display:flex;flex-direction:column;gap:10px\">\
           <textarea class=\"input mono\" name=\"content\" rows=\"18\" style=\"font-family:monospace\">{}</textarea>\
           <div style=\"display:flex;gap:8px;flex-wrap:wrap\">\
             <input class=\"input\" type=\"text\" name=\"message\" placeholder=\"Commit message (default: Update file)\" style=\"flex:2\" />\
             <input class=\"input\" type=\"text\" name=\"author\" placeholder=\"Author (default: operator)\" style=\"flex:1\" />\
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
    let body = format!(
        "<div class=\"toolbar\">\
           <div class=\"toolbar-group\"><a href=\"/tree/{}\">← Cancel</a> \
           <strong>New File on {}</strong></div>\
         </div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Create File</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/new/{}\" style=\"display:flex;flex-direction:column;gap:10px\">\
           <input class=\"input mono\" type=\"text\" name=\"path\" placeholder=\"Relative path (e.g. docs/notes.md)\" required />\
           <textarea class=\"input mono\" name=\"content\" rows=\"16\" placeholder=\"File contents...\"></textarea>\
           <div style=\"display:flex;gap:8px;flex-wrap:wrap\">\
             <input class=\"input\" type=\"text\" name=\"message\" placeholder=\"Commit message\" style=\"flex:2\" />\
             <input class=\"input\" type=\"text\" name=\"author\" placeholder=\"Author (default: operator)\" style=\"flex:1\" />\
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
    commit_single_file(repo, ctx, rev, subpath, &content, &msg, &author)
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
    commit_single_file(repo, ctx, rev, path, &content, &msg, &author)
}

fn commit_single_file(
    repo: &mut Repository,
    ctx: &RepoContext,
    branch: &str,
    rel_path: &str,
    content: &str,
    message: &str,
    author_name: &str,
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
    let Ok(existing) = commit_tree_map(repo, &base_oid) else {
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

    let mut files: BTreeMap<String, (TreeMode, arks_oid::Oid)> = existing
        .into_iter()
        .map(|(p, oid)| (p, (TreeMode::File, oid)))
        .collect();
    files.insert(rel_path.to_string(), (TreeMode::File, blob_oid));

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
    if let Err(e) = repo.refs_mut().update(&full_ref, &new_oid, Some(&base_oid)) {
        return render_page(
            409,
            ctx,
            ActiveTab::Code,
            "Ref update conflict",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">Branch updated concurrently: {}</div></div>",
                html_escape(&e.to_string())
            ),
        );
    }
    redirect_see_other(&format!("/blob/{branch}/{rel_path}"))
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
    let store = ForgeStore::load(repo.common_dir());
    let params = parse_form_urlencoded(query.as_bytes());
    let user_filter = params
        .get("user")
        .map(|s| s.trim().trim_start_matches('@').to_string())
        .filter(|s| !s.is_empty());

    let mut items = Vec::new();
    for issue in &store.issues {
        for m in extract_mentions(&format!("{} {}", issue.title, issue.body)) {
            if user_filter
                .as_deref()
                .is_none_or(|u| u.eq_ignore_ascii_case(&m))
            {
                items.push((
                    issue.created_at,
                    m,
                    format!("/issues/{}", issue.id),
                    format!("Issue #{}: {}", issue.id, issue.title),
                    issue.author.clone(),
                ));
            }
        }
        for c in &issue.comments {
            for m in extract_mentions(&c.body) {
                if user_filter
                    .as_deref()
                    .is_none_or(|u| u.eq_ignore_ascii_case(&m))
                {
                    items.push((
                        c.created_at,
                        m,
                        format!("/issues/{}", issue.id),
                        format!("Comment on Issue #{}", issue.id),
                        c.author.clone(),
                    ));
                }
            }
        }
    }
    for prc in &store.pr_comments {
        for m in extract_mentions(&prc.body) {
            if user_filter
                .as_deref()
                .is_none_or(|u| u.eq_ignore_ascii_case(&m))
            {
                items.push((
                    prc.created_at,
                    m,
                    format!("/pulls/{}", prc.branch),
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
           <form method=\"get\" action=\"/notifications\" style=\"display:flex;gap:6px\">\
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
