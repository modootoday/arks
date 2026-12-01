//! Self-hosted forge tabs (`Issues`, `Pull Requests`, `Actions`, `Projects`, `Wiki`,
//! `Security`, `Insights`, `Settings`) surfacing live repository state cleanly.

use super::diff::render_diff_between_commits;
use super::merge::{MergeError, MergeStrategy, delete_branch_as, execute_pr_merge_as, is_ancestor};
use super::store::{ForgeStore, parse_form_urlencoded, parse_labels_csv};
use super::{
    ActiveTab, RepoContext, collect_recent_commits, format_timestamp, html_escape, render_page,
    resolve_rev_oid,
};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;
use std::collections::BTreeMap;

/// Render `/issues` backed by persistent `<git_dir>/arks/forge/store.json` with filter bar and New Issue form.
pub fn render_issues(repo: &Repository, ctx: &RepoContext, query: &str) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let params = parse_form_urlencoded(query.as_bytes());
    let state_filter = params
        .get("state")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| s == "open" || s == "closed");
    let label_filter = params
        .get("label")
        .map(|s| s.trim().to_string())
        .filter(|s| !s.is_empty());
    let text_filter = params
        .get("q")
        .map(|s| s.trim().to_ascii_lowercase())
        .filter(|s| !s.is_empty());

    let open_count = store.issues.iter().filter(|i| i.state == "open").count();
    let closed_count = store.issues.len().saturating_sub(open_count);

    let mut rows = String::new();
    for issue in store.issues.iter().rev() {
        if let Some(ref st) = state_filter {
            if &issue.state != st {
                continue;
            }
        }
        if let Some(ref lbl) = label_filter {
            if !issue.labels.iter().any(|l| l.eq_ignore_ascii_case(lbl)) {
                continue;
            }
        }
        if let Some(ref q) = text_filter {
            let hay =
                format!("{} {} {}", issue.title, issue.body, issue.author).to_ascii_lowercase();
            if !hay.contains(q) {
                continue;
            }
        }

        let badge = if issue.state == "open" {
            "<span class=\"badge badge-green\">open</span>"
        } else {
            "<span class=\"badge badge-purple\">closed</span>"
        };
        let mut meta_badges = String::new();
        for lbl in &issue.labels {
            meta_badges.push_str(&format!(
                " <a class=\"badge\" href=\"{m}/issues?label={}\">{}</a>",
                html_escape(lbl),
                html_escape(lbl)
            ));
        }
        if let Some(ref assignee) = issue.assignee {
            meta_badges.push_str(&format!(
                " <span class=\"badge\">@{}</span>",
                html_escape(assignee)
            ));
        }

        rows.push_str(&format!(
            "<tr><td>{badge} <a href=\"{m}/issues/{}\"><strong>#{} {}</strong></a>{meta_badges}\
             <div class=\"muted\">opened by {} · {} · {} comment(s)</div></td>\
             <td class=\"u-right\"><a class=\"btn\" href=\"{m}/issues/{}\">Open</a></td></tr>",
            issue.id,
            issue.id,
            html_escape(&issue.title),
            html_escape(&issue.author),
            html_escape(&format_timestamp(issue.created_at)),
            issue.comments.len(),
            issue.id
        ));
    }
    if rows.is_empty() {
        rows.push_str(
            "<tr><td colspan=\"2\" class=\"muted\">No matching issues. Use the form below to open an issue.</td></tr>",
        );
    }

    let q_val = params.get("q").map(|s| html_escape(s)).unwrap_or_default();
    let l_val = label_filter.as_deref().map(html_escape).unwrap_or_default();
    let tpl_body = params
        .get("template")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .and_then(|wanted| {
            super::forge_extras::list_issue_templates(repo, &ctx.default_branch)
                .into_iter()
                .find(|(path, _)| {
                    let fname = path.rsplit_once('/').map(|(_, f)| f).unwrap_or(path);
                    fname.eq_ignore_ascii_case(wanted) || path.eq_ignore_ascii_case(wanted)
                })
                .map(|(_, content)| content)
        })
        .unwrap_or_default();
    let body = format!(
        "<div class=\"toolbar\"><div class=\"toolbar-group\">\
         <a class=\"badge badge-green\" href=\"{m}/issues?state=open\">{open_count} Open</a>\
         <a class=\"badge badge-purple\" href=\"{m}/issues?state=closed\">{closed_count} Closed</a>\
         <a class=\"badge\" href=\"{m}/issues\">All</a></div>\
         <form method=\"get\" action=\"{m}/issues\" class=\"u-flex u-gap-1\">\
           <input class=\"input\" type=\"text\" name=\"q\" value=\"{q_val}\" placeholder=\"Filter text...\" />\
           <input class=\"input u-w-sm\" type=\"text\" name=\"label\" value=\"{l_val}\" placeholder=\"Label...\" />\
           <button class=\"btn\" type=\"submit\">Filter</button>\
         </form></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Issues</strong></div>\
         <table class=\"tree-table\">{rows}</table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>New Issue</strong></div>\
         <form class=\"card-body u-stack u-gap-25\" method=\"post\" action=\"{m}/issues\">\
           {csrf}\
           <input class=\"input\" type=\"text\" name=\"title\" placeholder=\"Issue title\" required />\
           <textarea class=\"input\" name=\"body\" rows=\"4\" placeholder=\"Describe the issue...\">{}</textarea>\
           <div class=\"u-flex u-gap-2 u-wrap u-items-center\">\
             <input class=\"input\" type=\"text\" name=\"author\" placeholder=\"Author (default: operator)\" />\
             <input class=\"input\" type=\"text\" name=\"labels\" placeholder=\"Labels (e.g. bug, ui)\" />\
             <input class=\"input\" type=\"text\" name=\"assignee\" placeholder=\"Assignee (optional)\" />\
             <button class=\"btn btn-primary\" type=\"submit\">Create Issue</button>\
           </div>\
         </form></div>",
        html_escape(&tpl_body),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Issues,
        &format!("Issues — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /issues` creating a persistent issue and redirecting `303` to `/issues/<id>`.
pub fn handle_create_issue(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let title = form.get("title").map(|s| s.trim()).unwrap_or("");
    if title.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Issues,
            "Invalid issue",
            "<div class=\"card\"><div class=\"card-body\">Issue title is required.</div></div>",
        );
    }
    let body = form.get("body").cloned().unwrap_or_default();
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("operator")
        .to_string();
    let labels = form
        .get("labels")
        .map(|s| parse_labels_csv(s))
        .unwrap_or_default();
    let assignee = form
        .get("assignee")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from);

    let id = match ForgeStore::update(repo.common_dir(), |store| {
        store.create_issue(title.to_string(), body, author, labels, assignee)
    }) {
        Ok(id) => id,
        Err(e) => {
            return render_page(
                500,
                ctx,
                ActiveTab::Issues,
                "Store error",
                &format!(
                    "<div class=\"card\"><div class=\"card-body\">Failed to save issue: {}</div></div>",
                    html_escape(&e.to_string())
                ),
            );
        }
    };
    super::forge_extras::dispatch_webhook_event(
        repo.common_dir(),
        "issues",
        &format!(
            "{{\"event\":\"issues\",\"action\":\"opened\",\"id\":{id},\"title\":\"{}\"}}",
            title.replace('"', "")
        ),
    );
    ctx.redirect(&format!("/issues/{id}"))
}

/// Render `/issues/<id>` detail view with labels, assignee, comments, close/reopen button, and forms.
pub fn render_issue_detail(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return render_page(
            404,
            ctx,
            ActiveTab::Issues,
            "Not found",
            "Invalid issue ID.",
        );
    };
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let Some(issue) = store.issues.iter().find(|i| i.id == id) else {
        return render_page(404, ctx, ActiveTab::Issues, "Not found", "Issue not found.");
    };
    let badge = if issue.state == "open" {
        "<span class=\"badge badge-green\">open</span>"
    } else {
        "<span class=\"badge badge-purple\">closed</span>"
    };
    let toggle_label = if issue.state == "open" {
        "Close issue"
    } else {
        "Reopen issue"
    };

    let mut meta_badges = String::new();
    for lbl in &issue.labels {
        meta_badges.push_str(&format!(
            " <a class=\"badge\" href=\"{m}/issues?label={}\">{}</a>",
            html_escape(lbl),
            html_escape(lbl)
        ));
    }
    if let Some(ref assignee) = issue.assignee {
        meta_badges.push_str(&format!(
            " <span class=\"badge\">@{}</span>",
            html_escape(assignee)
        ));
    }

    let mut comments_html = String::new();
    for (idx, c) in issue.comments.iter().enumerate() {
        comments_html.push_str(&format!(
            "<div class=\"card\"><div class=\"card-header\">\
             <span><strong>{}</strong> <span class=\"muted\">commented · {}</span></span>\
             <form method=\"post\" action=\"{m}/issues/{}/comments/{idx}/delete\" class=\"u-inline-form\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">Delete</button></form></div>\
             <div class=\"card-body\"><pre class=\"u-m-0 u-pre-wrap\">{}</pre>\
             <details class=\"u-mt-2\"><summary class=\"muted\">Edit comment</summary>\
               <form method=\"post\" action=\"{m}/issues/{}/comments/{idx}/edit\" class=\"u-flex u-gap-1 u-mt-1\">\
                 {csrf}\
                 <input class=\"input u-grow\" type=\"text\" name=\"body\" value=\"{}\" required />\
                 <button class=\"btn\" type=\"submit\">Save</button>\
               </form></details></div></div>",
            html_escape(&c.author),
            html_escape(&format_timestamp(c.created_at)),
            issue.id,
            html_escape(&c.body),
            issue.id,
            html_escape(&c.body),
        ));
    }

    let mut reactions_bar = String::new();
    for (code, label) in [
        ("+1", "👍"),
        ("heart", "❤️"),
        ("rocket", "🚀"),
        ("eyes", "👀"),
    ] {
        let count = issue.reactions.get(code).map(|v| v.len()).unwrap_or(0);
        reactions_bar.push_str(&format!(
            "<form method=\"post\" action=\"{m}/issues/{}/react\" class=\"u-inline-form\">\
             {csrf}\
             <input type=\"hidden\" name=\"emoji\" value=\"{code}\" />\
             <button class=\"btn\" type=\"submit\">{label} {count}</button></form> ",
            issue.id
        ));
    }

    let labels_csv = html_escape(&issue.labels.join(", "));
    let assignee_val = issue
        .assignee
        .as_deref()
        .map(html_escape)
        .unwrap_or_default();

    let body = format!(
        "<div class=\"toolbar\">\
           <div class=\"toolbar-group\"><a href=\"{m}/issues\">← Issues</a> {badge} \
           <strong>#{} {}</strong>{meta_badges}</div>\
           <div class=\"toolbar-group\">\
             <form method=\"post\" action=\"{m}/issues/{}/state\" class=\"u-inline-form\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">{toggle_label}</button>\
             </form>\
             <form method=\"post\" action=\"{m}/issues/{}/delete\" class=\"u-inline-form\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">Delete Issue</button>\
             </form>\
           </div></div>\
         <div class=\"card\"><div class=\"card-header\">\
           <span><strong>{}</strong> <span class=\"muted\">opened · {}</span></span></div>\
           <div class=\"card-body\"><pre class=\"u-m-0 u-pre-wrap\">{}</pre>\
           <div class=\"u-mt-25\">{reactions_bar}</div></div></div>\
         <details class=\"card\"><summary class=\"card-header u-pointer\"><strong>Edit Issue</strong></summary>\
         <form class=\"card-body u-stack u-gap-2\" method=\"post\" action=\"{m}/issues/{}/edit\">\
           {csrf}\
           <input class=\"input\" type=\"text\" name=\"title\" value=\"{}\" required />\
           <textarea class=\"input\" name=\"body\" rows=\"3\">{}</textarea>\
           <button class=\"btn\" type=\"submit\">Save Changes</button>\
         </form></details>\
         <div class=\"card\"><div class=\"card-header\"><strong>Labels &amp; Assignee</strong></div>\
         <form class=\"card-body u-flex u-gap-2 u-wrap\" method=\"post\" action=\"{m}/issues/{}/meta\">\
           {csrf}\
           <input class=\"input u-grow-2\" type=\"text\" name=\"labels\" value=\"{labels_csv}\" placeholder=\"Labels (comma-separated)\" />\
           <input class=\"input u-grow\" type=\"text\" name=\"assignee\" value=\"{assignee_val}\" placeholder=\"Assignee\" />\
           <button class=\"btn\" type=\"submit\">Update Metadata</button>\
         </form></div>\
         {comments_html}\
         <div class=\"card\"><div class=\"card-header\"><strong>Add Comment</strong></div>\
         <form class=\"card-body u-stack u-gap-25\" method=\"post\" action=\"{m}/issues/{}/comment\">\
           {csrf}\
           <textarea id=\"comment-body\" class=\"input\" name=\"body\" rows=\"3\" placeholder=\"Write a comment...\" required></textarea>\
           <div id=\"comment-preview\" class=\"muted\"></div>\
           <div class=\"u-flex u-gap-2\">\
             <input class=\"input\" type=\"text\" name=\"author\" placeholder=\"Author (default: operator)\" />\
             <button class=\"btn\" type=\"button\" hx-post=\"{m}/markdown/preview\" hx-include=\"#comment-body\" hx-target=\"#comment-preview\">Preview</button>\
             <button class=\"btn btn-primary\" type=\"submit\">Comment</button>\
           </div>\
         </form></div>",
        issue.id,
        html_escape(&issue.title),
        issue.id,
        issue.id,
        html_escape(&issue.author),
        html_escape(&format_timestamp(issue.created_at)),
        html_escape(&issue.body),
        issue.id,
        html_escape(&issue.title),
        html_escape(&issue.body),
        issue.id,
        issue.id
    );
    render_page(
        200,
        ctx,
        ActiveTab::Issues,
        &format!("#{} {} — {}", issue.id, issue.title, ctx.name),
        &body,
    )
}

/// Handle `POST /issues/<id>/meta` updating labels and assignee.
pub fn handle_issue_meta(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return render_page(
            404,
            ctx,
            ActiveTab::Issues,
            "Not found",
            "Invalid issue ID.",
        );
    };
    let form = parse_form_urlencoded(&req.body);
    let labels = form
        .get("labels")
        .map(|s| parse_labels_csv(s))
        .unwrap_or_default();
    let assignee = form
        .get("assignee")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from);
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if !store.update_issue_meta(id, labels, assignee) {
        return render_page(404, ctx, ActiveTab::Issues, "Not found", "Issue not found.");
    }
    let _ = store.commit();
    ctx.redirect(&format!("/issues/{id}"))
}

/// Handle `POST /issues/<id>/comment`.
pub fn handle_issue_comment(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return render_page(
            404,
            ctx,
            ActiveTab::Issues,
            "Not found",
            "Invalid issue ID.",
        );
    };
    let form = parse_form_urlencoded(&req.body);
    let body = form.get("body").map(|s| s.trim()).unwrap_or("");
    if body.is_empty() {
        return ctx.redirect(&format!("/issues/{id}"));
    }
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("operator")
        .to_string();
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if !store.add_issue_comment(id, author, body.to_string()) {
        return render_page(404, ctx, ActiveTab::Issues, "Not found", "Issue not found.");
    }
    let _ = store.commit();
    ctx.redirect(&format!("/issues/{id}"))
}

/// Handle `POST /issues/<id>/state` toggling open <-> closed.
pub fn handle_issue_state(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return render_page(
            404,
            ctx,
            ActiveTab::Issues,
            "Not found",
            "Invalid issue ID.",
        );
    };
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if store.toggle_issue_state(id).is_none() {
        return render_page(404, ctx, ActiveTab::Issues, "Not found", "Issue not found.");
    }
    let _ = store.commit();
    ctx.redirect(&format!("/issues/{id}"))
}

/// Render `/pulls` listing active non-default branches linking to the PR Review Workbench.
pub fn render_pulls(_repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let mut rows = String::new();
    let mut open_prs = 0usize;
    for (branch, oid) in &ctx.branches {
        if branch == &ctx.default_branch {
            continue;
        }
        open_prs += 1;
        let pr_href = format!("{m}/pulls/{}", html_escape(branch));
        rows.push_str(&format!(
            "<tr><td><span class=\"badge badge-green\">open</span> \
             <a href=\"{pr_href}\"><strong>{} ← {}</strong></a>\
             <div class=\"muted mono\">tip {}</div></td>\
             <td class=\"u-right\"><a class=\"btn btn-primary\" href=\"{pr_href}\">Review &amp; Merge</a></td></tr>",
            html_escape(&ctx.default_branch),
            html_escape(branch),
            html_escape(&oid.to_hex()[..7])
        ));
    }
    if rows.is_empty() {
        rows.push_str(
            "<tr><td colspan=\"2\" class=\"muted\">No feature branches ahead of default branch. \
             Push a branch or run <code>arks pr list</code>.</td></tr>",
        );
    }
    let body = format!(
        "<div class=\"toolbar\"><div class=\"toolbar-group\">\
         <span class=\"badge badge-green\">{open_prs} Active Branches</span>\
         <span class=\"muted\">Click any branch to open the PR Review &amp; Merge Workbench</span></div>\
         <a class=\"btn\" href=\"{m}/compare\">Compare Refs</a></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Pull Requests</strong>\
         <span class=\"muted\">Synced with <code>arks pr</code></span></div>\
         <table class=\"tree-table\">{rows}</table></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Pulls,
        &format!("Pull Requests — {}", ctx.name),
        &body,
    )
}

/// Render `/pulls/<branch>` PR Review Workbench (Fast-Forward / Squash / 3-Way Merge, Branch Delete, Review Comments, Dual-Line Diff).
pub fn render_pr_detail(repo: &Repository, ctx: &RepoContext, branch: &str) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let Some(base_oid) = resolve_rev_oid(repo, &ctx.default_branch) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Pulls,
            "Not found",
            "Default branch not found.",
        );
    };
    let Some(head_oid) = resolve_rev_oid(repo, branch) else {
        return render_page(404, ctx, ActiveTab::Pulls, "Not found", "Branch not found.");
    };

    let already_merged = base_oid == head_oid;
    let ff_ok = !already_merged && is_ancestor(repo, &base_oid, &head_oid);
    let escaped_branch = html_escape(branch);

    let merge_widget = if already_merged {
        format!(
            "<div class=\"u-flex u-gap-2 u-items-center\">\
             <span class=\"badge badge-purple\">Merged · Up to date</span>\
             <form method=\"post\" action=\"{m}/pulls/{escaped_branch}/delete-branch\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">Delete branch</button>\
             </form></div>"
        )
    } else {
        let ff_opt = if ff_ok {
            "<option value=\"ff\">Fast-forward merge</option>"
        } else {
            ""
        };
        format!(
            "<div class=\"u-flex u-gap-2 u-items-center u-wrap\">\
             <form method=\"post\" action=\"{m}/pulls/{escaped_branch}/merge\" class=\"u-flex u-gap-1 u-items-center u-wrap\">\
               {csrf}\
               <select class=\"input\" name=\"strategy\">\
                 {ff_opt}\
                 <option value=\"squash\">Squash and merge</option>\
                 <option value=\"merge\">Create a merge commit (3-way)</option>\
               </select>\
               <input class=\"input\" type=\"text\" name=\"message\" placeholder=\"Commit message (optional)\" />\
               <button class=\"btn btn-primary\" type=\"submit\">Merge pull request</button>\
             </form>\
             <form method=\"post\" action=\"{m}/pulls/{escaped_branch}/delete-branch\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">Delete branch</button>\
             </form></div>"
        )
    };

    let store = ctx.forge_store(repo.common_dir());
    let mut inline_html = String::new();
    if let Some(pr) = store.pull_requests.iter().find(|p| p.head_branch == branch) {
        for ic in &pr.inline_comments {
            let status_badge = if ic.resolved {
                "<span class=\"badge badge-purple\">resolved</span>"
            } else {
                "<span class=\"badge badge-green\">open</span>"
            };
            inline_html.push_str(&format!(
                "<div class=\"card\"><div class=\"card-header\">\
                 <span>{status_badge} <code>{}:L{}</code> · <strong>{}</strong></span>\
                 <form method=\"post\" action=\"{m}/pulls/{escaped_branch}/inline-comment/{}/resolve\">\
                   {csrf}\
                   <button class=\"btn\" type=\"submit\">Toggle Resolve</button>\
                 </form></div>\
                 <div class=\"card-body\"><pre class=\"u-m-0 u-pre-wrap\">{}</pre></div></div>",
                html_escape(&ic.path),
                ic.line,
                html_escape(&ic.author),
                ic.id,
                html_escape(&ic.body),
            ));
        }
    }
    let mut comments_html = String::new();
    for c in store.pr_comments.iter().filter(|c| c.branch == branch) {
        comments_html.push_str(&format!(
            "<div class=\"card\"><div class=\"card-header\">\
             <span><strong>{}</strong> <span class=\"muted\">reviewed · {}</span></span></div>\
             <div class=\"card-body\"><pre class=\"u-m-0 u-pre-wrap\">{}</pre></div></div>",
            html_escape(&c.author),
            html_escape(&format_timestamp(c.created_at)),
            html_escape(&c.body)
        ));
    }

    let (approved_cnt, changes_cnt) = super::forge_extras::pr_approval_summary(&store, branch);
    let required_cnt =
        super::forge_extras::required_reviews_for_branch(&store, &ctx.default_branch);
    let review_badge = if changes_cnt > 0 {
        format!("<span class=\"badge u-text-red\">{changes_cnt} Changes Requested</span>")
    } else if approved_cnt > 0 {
        format!("<span class=\"badge badge-green\">{approved_cnt} Approved</span>")
    } else {
        "<span class=\"badge\">Review Pending</span>".to_string()
    };
    let req_note = if required_cnt > 0 {
        format!(" <span class=\"muted\">(requires {required_cnt} approval(s))</span>")
    } else {
        String::new()
    };
    let mut verdicts_html = String::new();
    for rv in store.pr_reviews.iter().filter(|r| r.branch == branch) {
        let v_badge = match rv.state.as_str() {
            "approved" => "<span class=\"badge badge-green\">Approved</span>",
            "changes_requested" => "<span class=\"badge u-text-red\">Changes Requested</span>",
            _ => "<span class=\"badge\">Commented</span>",
        };
        verdicts_html.push_str(&format!(
            "<div class=\"card\"><div class=\"card-header\">\
             <span><strong>{}</strong> {v_badge} <span class=\"muted\">{}</span></span></div>\
             <div class=\"card-body\">{}</div></div>",
            html_escape(&rv.author),
            html_escape(&format_timestamp(rv.created_at)),
            html_escape(&rv.body)
        ));
    }

    let check_badge = super::actions::latest_commit_check_badge(&store, m);
    let diff_html = render_diff_between_commits(repo, base_oid, head_oid);
    let body = format!(
        "<div class=\"toolbar\">\
           <div class=\"toolbar-group\"><a href=\"{m}/pulls\">← Pull Requests</a> \
           <strong>{} ← {escaped_branch}</strong> {review_badge}{req_note} {check_badge} \
           <a class=\"btn\" href=\"{m}/pulls/{escaped_branch}.patch\">.patch</a> \
           <a class=\"btn\" href=\"{m}/pulls/{escaped_branch}.diff\">.diff</a></div>\
           {merge_widget}</div>\
         <div class=\"toolbar u-mt-1\">\
           <div class=\"toolbar-group\">\
             <form method=\"post\" action=\"{m}/pulls/{escaped_branch}/draft\" class=\"u-inline-form\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">Toggle Draft</button></form>\
             <form method=\"post\" action=\"{m}/pulls/{escaped_branch}/state\" class=\"u-inline-form\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">Close / Reopen PR</button></form>\
           </div>\
           <form method=\"post\" action=\"{m}/pulls/{escaped_branch}/reviewers\" class=\"u-inline-flex u-gap-1\">\
             {csrf}\
             <input class=\"input\" type=\"text\" name=\"reviewers\" placeholder=\"Assign reviewers (csv)\" />\
             <button class=\"btn\" type=\"submit\">Assign Reviewers</button></form>\
         </div>\
         <details class=\"card u-mt-2\"><summary class=\"card-header\"><strong>Edit Pull Request</strong></summary>\
           <form class=\"card-body u-stack u-gap-2\" method=\"post\" action=\"{m}/pulls/{escaped_branch}/edit\">\
             {csrf}\
             <input class=\"input\" type=\"text\" name=\"title\" placeholder=\"New PR title\" />\
             <textarea class=\"input\" name=\"body\" rows=\"3\" placeholder=\"New PR description\"></textarea>\
             <button class=\"btn\" type=\"submit\">Save PR</button>\
           </form></details>\
         {diff_html}\
         {inline_html}\
         <div class=\"card\"><div class=\"card-header\"><strong>Submit Review Verdict</strong></div>\
         <form class=\"card-body u-stack u-gap-2\" method=\"post\" action=\"{m}/pulls/{escaped_branch}/review\">\
           {csrf}\
           <textarea class=\"input\" name=\"body\" rows=\"2\" placeholder=\"Review summary (optional)...\"></textarea>\
           <div class=\"u-flex u-gap-2 u-wrap\">\
             <input class=\"input\" type=\"text\" name=\"author\" placeholder=\"Reviewer (default: signed-in user)\" />\
             <button class=\"btn btn-primary\" type=\"submit\" name=\"state\" value=\"approved\">Approve</button>\
             <button class=\"btn\" type=\"submit\" name=\"state\" value=\"changes_requested\">Request Changes</button>\
             <button class=\"btn\" type=\"submit\" name=\"state\" value=\"commented\">Comment</button>\
           </div>\
         </form></div>\
         {verdicts_html}\
         <div class=\"card\"><div class=\"card-header\"><strong>Add Inline Line Review Comment</strong></div>\
         <form class=\"card-body u-flex u-gap-2 u-wrap\" method=\"post\" action=\"{m}/pulls/{escaped_branch}/inline-comment\">\
           {csrf}\
           <input class=\"input u-grow-2\" type=\"text\" name=\"path\" placeholder=\"File path (e.g. src/lib.rs)\" required />\
           <input class=\"input u-w-num\" type=\"number\" name=\"line\" value=\"1\" min=\"1\" />\
           <input class=\"input u-grow-3\" type=\"text\" name=\"body\" placeholder=\"Line review comment...\" required />\
           <button class=\"btn\" type=\"submit\">Add Inline Comment</button>\
         </form></div>\
         {comments_html}\
         <div class=\"card\"><div class=\"card-header\"><strong>Add Review Comment</strong></div>\
         <form class=\"card-body u-stack u-gap-25\" method=\"post\" action=\"{m}/pulls/{escaped_branch}/comment\">\
           {csrf}\
           <textarea class=\"input\" name=\"body\" rows=\"3\" placeholder=\"Leave a review comment...\" required></textarea>\
           <div class=\"u-flex u-gap-2\">\
             <input class=\"input\" type=\"text\" name=\"author\" placeholder=\"Reviewer (default: operator)\" />\
             <button class=\"btn btn-primary\" type=\"submit\">Submit Comment</button>\
           </div>\
         </form></div>",
        html_escape(&ctx.default_branch),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Pulls,
        &format!("PR {branch} — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /pulls/<branch>/comment`.
pub fn handle_pr_comment(
    repo: &Repository,
    ctx: &RepoContext,
    branch: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let body = form.get("body").map(|s| s.trim()).unwrap_or("");
    if !body.is_empty() {
        let author = form
            .get("author")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
            .unwrap_or("operator")
            .to_string();
        let mut store = ForgeStore::lock_mut(repo.common_dir());
        store.add_pr_comment(branch.to_string(), author, body.to_string());
        let _ = store.commit();
    }
    ctx.redirect(&format!("/pulls/{branch}"))
}

/// Handle `POST /pulls/<branch>/merge` supporting `ff`, `squash`, and `merge` (3-way) strategies.
pub fn handle_pr_merge(
    repo: &mut Repository,
    ctx: &RepoContext,
    branch: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let store = ctx.forge_store(repo.common_dir());
    if store.corrupt {
        return super::auth_api::corrupt_store_response();
    }
    if store
        .pull_requests
        .iter()
        .any(|p| p.head_branch == branch && p.draft)
    {
        return render_page(
            409,
            ctx,
            ActiveTab::Pulls,
            "Draft Pull Request",
            "<div class=\"card\"><div class=\"card-body\">Draft pull requests cannot be merged until marked ready for review.</div></div>",
        );
    }
    let base_branch = store
        .pull_requests
        .iter()
        .find(|p| p.head_branch == branch && p.state == "open")
        .or_else(|| store.pull_requests.iter().find(|p| p.head_branch == branch))
        .map(|p| p.base_branch.trim())
        .filter(|b| !b.is_empty())
        .unwrap_or(ctx.default_branch.as_str())
        .to_string();

    let required = super::forge_extras::required_reviews_for_branch(&store, &base_branch);
    let (approved, changes_requested) = super::forge_extras::pr_approval_summary(&store, branch);
    if required > 0 && ((approved as u32) < required || changes_requested > 0) {
        return render_page(
            409,
            ctx,
            ActiveTab::Pulls,
            "Branch protection rule",
            &format!(
                "<div class=\"card\"><div class=\"card-header\"><strong>Merge Blocked by Branch Protection</strong></div>\
                 <div class=\"card-body\">Target branch <code>{}</code> requires at least <strong>{}</strong> approval(s) with 0 changes requested (current: {} approved, {} changes requested).</div></div>",
                html_escape(&base_branch),
                required,
                approved,
                changes_requested,
            ),
        );
    }

    if super::forge_extras::is_attestation_required_for_branch(&store, &base_branch) {
        let head_ref = format!("refs/heads/{branch}");
        let head_ok = repo
            .refs()
            .resolve(&head_ref)
            .ok()
            .is_some_and(|oid| crate::ref_gate::has_valid_passing_attestation(repo, &oid));
        if !head_ok {
            return render_page(
                412,
                ctx,
                ActiveTab::Pulls,
                "Attestation required",
                &format!(
                    "<div class=\"card\"><div class=\"card-header\"><strong>Merge Blocked: Attestation Required</strong></div>\
                     <div class=\"card-body\">Target branch <code>{}</code> requires a valid passing attestation bound to the head commit tree.</div></div>",
                    html_escape(&base_branch),
                ),
            );
        }
    }

    let pusher = super::auth_api::pusher_from_http(&store, req);
    drop(store);

    let form = parse_form_urlencoded(&req.body);
    let strategy = form
        .get("strategy")
        .map(|s| MergeStrategy::parse(s))
        .unwrap_or(MergeStrategy::FastForward);
    let custom_message = form.get("message").map(String::as_str);

    match execute_pr_merge_as(
        repo,
        &base_branch,
        branch,
        strategy,
        custom_message,
        &pusher,
    ) {
        Ok(_) => {
            let _ = ForgeStore::update(repo.common_dir(), |st| {
                for pr in &mut st.pull_requests {
                    if pr.head_branch == branch && pr.state == "open" {
                        pr.state = "merged".into();
                    }
                }
                for stack in &mut st.stacks {
                    for item in &mut stack.items {
                        if item.branch == branch && item.state == "open" {
                            item.state = "merged".into();
                        }
                    }
                }
            });
            super::forge_extras::dispatch_webhook_event(
                repo.common_dir(),
                "pull_request",
                &format!(
                    "{{\"event\":\"pull_request\",\"action\":\"merged\",\"branch\":\"{}\",\"base\":\"{}\"}}",
                    branch.replace('"', ""),
                    base_branch.replace('"', ""),
                ),
            );
            ctx.redirect(&format!("/pulls/{branch}"))
        }
        Err(MergeError::NotFound(msg)) => render_page(
            404,
            ctx,
            ActiveTab::Pulls,
            "Not found",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&msg)
            ),
        ),
        Err(MergeError::Forbidden(msg)) => render_page(
            403,
            ctx,
            ActiveTab::Pulls,
            "Merge forbidden",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&msg)
            ),
        ),
        Err(MergeError::PreconditionFailed(msg)) => render_page(
            412,
            ctx,
            ActiveTab::Pulls,
            "Attestation required",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&msg)
            ),
        ),
        Err(MergeError::NonFastForward) => render_page(
            409,
            ctx,
            ActiveTab::Pulls,
            "Merge conflict",
            "<div class=\"card\"><div class=\"card-body\">Fast-forward merge refused: branches have diverged. Select Squash or 3-way Merge Commit instead.</div></div>",
        ),
        Err(MergeError::Conflict(paths)) => {
            let list = paths
                .iter()
                .map(|p| format!("<li><code>{}</code></li>", html_escape(p)))
                .collect::<String>();
            let base_esc = html_escape(&base_branch);
            let br_esc = html_escape(branch);
            render_page(
                409,
                ctx,
                ActiveTab::Pulls,
                "Merge conflict",
                &format!(
                    "<div class=\"card\"><div class=\"card-header\"><strong>3-Way Merge Conflict</strong></div>\
                     <div class=\"card-body\"><p>Both branches modified the following paths:</p><ul>{list}</ul>\
                     <p><strong>Resolve locally:</strong></p>\
                     <pre class=\"mono\">arks fetch origin\narks checkout {base_esc}\narks merge {br_esc}\n# resolve conflict markers, then:\narks add . &amp;&amp; arks commit &amp;&amp; arks push origin {base_esc}</pre>\
                     </div></div>"
                ),
            )
        }
        Err(MergeError::Failed(msg)) => render_page(
            409,
            ctx,
            ActiveTab::Pulls,
            "Merge failed",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&msg)
            ),
        ),
    }
}

/// Handle `POST /pulls/<branch>/delete-branch` with authenticated request identity.
pub fn handle_pr_delete_branch_with_req(
    repo: &mut Repository,
    ctx: &RepoContext,
    branch: &str,
    req: Option<&HttpRequest>,
) -> HttpResponse {
    if super::forge_extras::is_branch_delete_protected(repo, branch) {
        return render_page(
            409,
            ctx,
            ActiveTab::Pulls,
            "Branch protected",
            "<div class=\"card\"><div class=\"card-body\">Branch deletion refused by Branch Protection Rule.</div></div>",
        );
    }
    let pusher = match req {
        Some(r) => {
            let store = ctx.forge_store(repo.common_dir());
            super::auth_api::pusher_from_http(&store, r)
        }
        None => crate::push_policy::Pusher::local(),
    };
    match delete_branch_as(repo, &ctx.default_branch, branch, &pusher) {
        Ok(()) => ctx.redirect("/pulls"),
        Err(MergeError::NotFound(msg)) => render_page(
            404,
            ctx,
            ActiveTab::Pulls,
            "Not found",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&msg)
            ),
        ),
        Err(MergeError::Forbidden(msg)) => render_page(
            403,
            ctx,
            ActiveTab::Pulls,
            "Branch deletion forbidden",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&msg)
            ),
        ),
        Err(MergeError::PreconditionFailed(msg)) => render_page(
            412,
            ctx,
            ActiveTab::Pulls,
            "Precondition failed",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&msg)
            ),
        ),
        Err(MergeError::Failed(msg)) => render_page(
            409,
            ctx,
            ActiveTab::Pulls,
            "Cannot delete branch",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&msg)
            ),
        ),
        Err(MergeError::NonFastForward) | Err(MergeError::Conflict(_)) => render_page(
            409,
            ctx,
            ActiveTab::Pulls,
            "Cannot delete branch",
            "<div class=\"card\"><div class=\"card-body\">Cannot delete branch.</div></div>",
        ),
    }
}

/// Handle `POST /pulls/<branch>/delete-branch` deleting a non-default, unprotected feature branch.
#[allow(dead_code)]
pub fn handle_pr_delete_branch(
    repo: &mut Repository,
    ctx: &RepoContext,
    branch: &str,
) -> HttpResponse {
    handle_pr_delete_branch_with_req(repo, ctx, branch, None)
}

/// Render `/security` showing real commit signature coverage and repository transport posture.
pub fn render_security(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let commits = resolve_rev_oid(repo, &ctx.default_branch)
        .map(|o| collect_recent_commits(repo, o, 50))
        .unwrap_or_default();
    let total = commits.len();
    let signed = commits
        .iter()
        .filter(|(_, c)| super::commit_has_sig(c))
        .count();
    let pct = if total == 0 {
        0.0
    } else {
        (signed as f64 / total as f64) * 100.0
    };

    let policy_card = super::forge_extras::resolve_symmetric_repo_file_at_rev(
        repo,
        &ctx.default_branch,
        "SECURITY.md",
    )
    .map(|(matched_path, content)| {
        format!(
            "<div class=\"card\"><div class=\"card-header\"><strong>Security Policy</strong> \
             <span class=\"muted mono\">{}</span></div>\
             <div class=\"card-body readme-body\">{}</div></div>",
            html_escape(&matched_path),
            super::code::render_safe_markdown_with_mount(&content, ctx.mount_prefix()),
        )
    })
    .unwrap_or_default();

    let body = format!(
        "<div class=\"stat-grid\">\
           <div class=\"stat-card\"><div class=\"muted\">Commits with a signature header (recent {total})</div>\
             <div class=\"stat-val\">{signed} / {total} ({pct:.0}%)</div>\
             <div class=\"muted\">Signatures are present but not verified by the Web UI</div></div>\
           <div class=\"stat-card\"><div class=\"muted\">Web UI CSP Policy</div>\
             <div class=\"stat-val u-text-md u-mt-2 mono\">default-src 'self'</div>\
             <div class=\"muted\">Zero external CDN · strict HTML escaping</div></div>\
           <div class=\"stat-card\"><div class=\"muted\">Native Git LFS Store</div>\
             <div class=\"stat-val\">{}</div>\
             <div class=\"muted\">SHA-256 verified transfer</div></div>\
         </div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Security Posture</strong></div>\
         <div class=\"card-body muted\">Verify commit signatures locally with <code>arks log --show-signature</code> \
         or <code>arks verify-commit HEAD</code>. Configure TLS and HTTP Basic/SSH auth via <code>arks serve config</code>.</div></div>\
         {policy_card}",
        if ctx.has_lfs { "Active" } else { "Standby" }
    );
    render_page(
        200,
        ctx,
        ActiveTab::Security,
        &format!("Security — {}", ctx.name),
        &body,
    )
}

/// Render `/insights` showing live commit velocity, top contributors, and ref backend stats.
pub fn render_insights(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let commits = resolve_rev_oid(repo, &ctx.default_branch)
        .map(|o| collect_recent_commits(repo, o, 100))
        .unwrap_or_default();
    let mut authors: BTreeMap<String, usize> = BTreeMap::new();
    for (_, c) in &commits {
        *authors.entry(c.author.name.clone()).or_insert(0) += 1;
    }
    let mut contrib_rows = String::new();
    let mut sorted: Vec<_> = authors.into_iter().collect();
    sorted.sort_by_key(|a| std::cmp::Reverse(a.1));
    for (name, count) in sorted.into_iter().take(15) {
        contrib_rows.push_str(&format!(
            "<tr><td><strong>{}</strong></td><td class=\"mono u-right\">{} commit(s)</td></tr>",
            html_escape(&name),
            count
        ));
    }
    if contrib_rows.is_empty() {
        contrib_rows.push_str("<tr><td colspan=\"2\" class=\"muted\">No commits yet.</td></tr>");
    }

    let latest_ts = commits
        .first()
        .map(|(_, c)| format_timestamp(c.author.timestamp))
        .unwrap_or_else(|| "—".into());

    let body = format!(
        "<div class=\"stat-grid\">\
           <div class=\"stat-card\"><div class=\"muted\">Sampled Commits</div><div class=\"stat-val\">{}</div></div>\
           <div class=\"stat-card\"><div class=\"muted\">Branches</div><div class=\"stat-val\">{}</div></div>\
           <div class=\"stat-card\"><div class=\"muted\">Tags</div><div class=\"stat-val\">{}</div></div>\
           <div class=\"stat-card\"><div class=\"muted\">Latest Activity</div><div class=\"stat-val u-text-md u-mt-2\">{}</div></div>\
         </div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Contributors (recent 100 commits)</strong></div>\
         <table class=\"tree-table\">{contrib_rows}</table></div>",
        commits.len(),
        ctx.branches.len(),
        ctx.tags.len(),
        html_escape(&latest_ts)
    );
    render_page(
        200,
        ctx,
        ActiveTab::Insights,
        &format!("Insights — {}", ctx.name),
        &body,
    )
}

/// Render `/settings` showing live repository configuration, clone endpoints, and server flags.
pub fn render_settings(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let reftable_active = repo.common_dir().join("reftable").is_dir();
    let ref_backend = if reftable_active { "reftable" } else { "files" };
    let body = format!(
        "<div class=\"card\"><div class=\"card-header\"><strong>Repository &amp; Server Settings</strong></div>\
         <table class=\"tree-table\">\
           <tr><td><strong>Repository Name</strong></td><td class=\"mono\">{}</td></tr>\
           <tr><td><strong>Default Branch</strong></td><td class=\"mono\">{}</td></tr>\
           <tr><td><strong>Clone Endpoint</strong></td><td class=\"mono\">{}</td></tr>\
           <tr><td><strong>Ref Storage Backend</strong></td><td class=\"mono\">{}</td></tr>\
           <tr><td><strong>Native Git LFS</strong></td><td>{}</td></tr>\
           <tr><td><strong>Embedded Web UI</strong></td><td><span class=\"badge badge-green\">Enabled</span> (opt-out: <code>--no-web-ui</code>)</td></tr>\
         </table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Self-Hosted Forge &amp; Access Controls</strong></div>\
         <table class=\"tree-table\">\
           <tr><td><a href=\"{m}/settings/repo\"><strong>Repository Settings &amp; Archive</strong></a></td><td class=\"muted\">Edit description, archive read-only mode, or delete repository</td></tr>\
           <tr><td><a href=\"{m}/settings/profile\"><strong>User Profile &amp; Sessions</strong></a></td><td class=\"muted\">Change password and revoke other active browser sessions</td></tr>\
           <tr><td><a href=\"{m}/settings/keys\"><strong>SSH Keys</strong></a></td><td class=\"muted\">Manage operator/user Ed25519 keys synced to <code>authorized_keys</code></td></tr>\
           <tr><td><a href=\"{m}/settings/tokens\"><strong>Personal Access Tokens</strong></a></td><td class=\"muted\">Create and revoke Bearer PATs for CLI &amp; <code>/api/v1/*</code></td></tr>\
           <tr><td><a href=\"{m}/settings/webhooks\"><strong>Webhooks</strong></a></td><td class=\"muted\">RFC 4231 HMAC-SHA256 signed event deliveries and test pings</td></tr>\
           <tr><td><a href=\"{m}/settings/branches\"><strong>Branch Protection Rules</strong></a></td><td class=\"muted\">Require reviews and block deletion of protected branches</td></tr>\
           <tr><td><a href=\"{m}/settings/secrets\"><strong>Actions Secrets</strong></a></td><td class=\"muted\">Store masked secrets for <code>${{ secrets.NAME }}</code> in local Actions workflows</td></tr>\
           <tr><td><a href=\"{m}/settings/2fa\"><strong>Two-Factor Authentication (2FA)</strong></a></td><td class=\"muted\">Auto-generated RFC 6238 TOTP secret, QR setup, and one-time recovery codes</td></tr>\
           <tr><td><a href=\"{m}/settings/access\"><strong>Visibility &amp; Collaborators</strong></a></td><td class=\"muted\">Organization, Public/Private access control, and collaborators</td></tr>\
           <tr><td><a href=\"{m}/agents\"><strong>Multi-Agent &amp; Lease Monitor</strong></a></td><td class=\"muted\">Inspect linked worktrees and force-unlock stale agent leases</td></tr>\
           <tr><td><a href=\"{m}/admin\"><strong>Admin Dashboard &amp; Audit Log</strong></a></td><td class=\"muted\">Manage user roles and export audit logs (CSV / JSONL)</td></tr>\
           <tr><td><a href=\"{m}/login\"><strong>Account &amp; RBAC</strong></a></td><td class=\"muted\">Sign in, register accounts, or approve OAuth Device Flow (<code>/login/device</code>)</td></tr>\
         </table></div>",
        html_escape(&ctx.name),
        html_escape(&ctx.default_branch),
        html_escape(&ctx.clone_url),
        ref_backend,
        if ctx.has_lfs {
            "<span class=\"badge badge-green\">Active</span>"
        } else {
            "<span class=\"badge\">Ready (no objects yet)</span>"
        }
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Settings — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /issues/<id>/edit` — updates an issue's title and/or body.
pub fn handle_edit_issue(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return ctx.redirect("/issues");
    };
    let form = parse_form_urlencoded(&req.body);
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if let Some(issue) = store.issues.iter_mut().find(|i| i.id == id) {
        if let Some(t) = form
            .get("title")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            issue.title = t.to_string();
        }
        if let Some(b) = form.get("body") {
            issue.body = b.clone();
        }
        let _ = store.commit();
    }
    ctx.redirect(&format!("/issues/{id}"))
}

/// Handle `POST /issues/<id>/delete` — permanently removes an issue.
pub fn handle_delete_issue(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    if let Ok(id) = id_str.parse::<u64>() {
        let mut store = ForgeStore::lock_mut(repo.common_dir());
        store.issues.retain(|i| i.id != id);
        let _ = store.commit();
    }
    ctx.redirect("/issues")
}

/// Handle `POST /issues/<id>/comments/<idx>/edit` — edits an existing issue comment.
pub fn handle_edit_issue_comment(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    idx_str: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let (Ok(id), Ok(idx)) = (id_str.parse::<u64>(), idx_str.parse::<usize>()) else {
        return ctx.redirect("/issues");
    };
    let form = parse_form_urlencoded(&req.body);
    let body = form.get("body").map(|s| s.trim()).unwrap_or("");
    if !body.is_empty() {
        let mut store = ForgeStore::lock_mut(repo.common_dir());
        if let Some(issue) = store.issues.iter_mut().find(|i| i.id == id) {
            if let Some(c) = issue.comments.get_mut(idx) {
                c.body = body.to_string();
                let _ = store.commit();
            }
        }
    }
    ctx.redirect(&format!("/issues/{id}"))
}

/// Handle `POST /issues/<id>/comments/<idx>/delete` — removes an issue comment.
pub fn handle_delete_issue_comment(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    idx_str: &str,
) -> HttpResponse {
    let (Ok(id), Ok(idx)) = (id_str.parse::<u64>(), idx_str.parse::<usize>()) else {
        return ctx.redirect("/issues");
    };
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if let Some(issue) = store.issues.iter_mut().find(|i| i.id == id) {
        if idx < issue.comments.len() {
            issue.comments.remove(idx);
            let _ = store.commit();
        }
    }
    ctx.redirect(&format!("/issues/{id}"))
}

/// Handle `POST /pulls/<branch>/edit` — updates a PR's title and/or body.
pub fn handle_edit_pr(
    repo: &Repository,
    ctx: &RepoContext,
    branch: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if let Some(pr) = store
        .pull_requests
        .iter_mut()
        .find(|p| p.head_branch == branch)
    {
        if let Some(t) = form
            .get("title")
            .map(|s| s.trim())
            .filter(|s| !s.is_empty())
        {
            pr.title = t.to_string();
        }
        if let Some(b) = form.get("body") {
            pr.body = b.clone();
        }
        let _ = store.commit();
    }
    ctx.redirect(&format!("/pulls/{branch}"))
}
