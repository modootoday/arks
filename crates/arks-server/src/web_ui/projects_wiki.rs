//! Interactive Projects Kanban board and Wiki CRUD pages for `arks serve` Web UI.

use super::code::render_safe_markdown;
use super::store::{ForgeStore, PROJECT_COLUMNS, parse_form_urlencoded};
use super::{
    ActiveTab, RepoContext, format_timestamp, html_escape, redirect_see_other, render_page,
};
use crate::http::{HttpRequest, HttpResponse};
use arks_repo::Repository;

/// Render `/projects` — 4-column interactive Kanban board backed by `ForgeStore`.
pub fn render_projects(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let store = ForgeStore::load(repo.common_dir());

    let mut cols_html = String::new();
    for (col_key, col_label) in PROJECT_COLUMNS {
        let cards: Vec<_> = store
            .project_cards
            .iter()
            .filter(|c| c.column == *col_key)
            .collect();
        let mut cards_html = String::new();
        for card in &cards {
            let issue_link = card
                .issue_id
                .map(|id| format!("<a class=\"badge\" href=\"/issues/{id}\">#{id}</a> "))
                .unwrap_or_default();
            let assignee_badge = card
                .assignee
                .as_deref()
                .map(|a| format!("<span class=\"badge\">@{}</span>", html_escape(a)))
                .unwrap_or_default();

            let mut move_options = String::new();
            for (target_key, target_label) in PROJECT_COLUMNS {
                if target_key != col_key {
                    move_options.push_str(&format!(
                        "<option value=\"{target_key}\">Move → {target_label}</option>"
                    ));
                }
            }

            cards_html.push_str(&format!(
                "<div class=\"card\" style=\"margin-bottom:8px\">\
                 <div class=\"card-body\" style=\"padding:10px\">\
                   <div style=\"font-weight:600;margin-bottom:6px\">{issue_link}{}</div>\
                   <div style=\"display:flex;gap:6px;flex-wrap:wrap;margin-bottom:8px\">{assignee_badge}\
                     <span class=\"muted\" style=\"font-size:11px\">#{} · {}</span>\
                   </div>\
                   <div style=\"display:flex;gap:6px;align-items:center;flex-wrap:wrap\">\
                     <form method=\"post\" action=\"/projects/cards/{}/move\" style=\"display:flex;gap:4px;flex:1\">\
                       <select class=\"input\" name=\"column\" style=\"padding:2px 6px;font-size:12px\">{move_options}</select>\
                       <button class=\"btn\" type=\"submit\" style=\"padding:2px 8px;font-size:12px\">Move</button>\
                     </form>\
                     <form method=\"post\" action=\"/projects/cards/{}/delete\">\
                       <button class=\"btn\" type=\"submit\" style=\"padding:2px 8px;font-size:12px\">×</button>\
                     </form>\
                   </div>\
                 </div></div>",
                html_escape(&card.title),
                card.id,
                html_escape(&format_timestamp(card.created_at)),
                card.id,
                card.id,
            ));
        }
        if cards_html.is_empty() {
            cards_html =
                "<div class=\"muted\" style=\"padding:8px;font-size:12px\">No cards</div>".into();
        }
        cols_html.push_str(&format!(
            "<div class=\"card\" style=\"flex:1;min-width:220px\">\
             <div class=\"card-header\"><strong>{col_label}</strong><span class=\"counter\">{}</span></div>\
             <div class=\"card-body\" style=\"padding:8px\">{cards_html}</div></div>",
            cards.len()
        ));
    }

    let body = format!(
        "<div class=\"toolbar\"><div class=\"toolbar-group\">\
         <strong>Projects Kanban Board</strong>\
         <span class=\"badge badge-green\">{} cards</span>\
         </div></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Add Card</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/projects/cards\" style=\"display:flex;gap:8px;flex-wrap:wrap\">\
           <input class=\"input\" type=\"text\" name=\"title\" placeholder=\"Card title\" required style=\"flex:2;min-width:180px\" />\
           <select class=\"input\" name=\"column\">\
             <option value=\"backlog\">Backlog</option>\
             <option value=\"in_progress\">In Progress</option>\
             <option value=\"review\">Review</option>\
             <option value=\"done\">Done</option>\
           </select>\
           <input class=\"input\" type=\"number\" name=\"issue_id\" placeholder=\"Issue # (opt)\" style=\"width:120px\" />\
           <input class=\"input\" type=\"text\" name=\"assignee\" placeholder=\"Assignee (opt)\" style=\"width:130px\" />\
           <button class=\"btn btn-primary\" type=\"submit\">Add Card</button>\
         </form></div>\
         <div style=\"display:flex;gap:12px;align-items:flex-start;overflow-x:auto\">{cols_html}</div>",
        store.project_cards.len()
    );
    render_page(
        200,
        ctx,
        ActiveTab::Projects,
        &format!("Projects — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /projects/cards`.
pub fn handle_create_card(repo: &Repository, ctx: &RepoContext, req: &HttpRequest) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let title = form.get("title").map(|s| s.trim()).unwrap_or("");
    if title.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Projects,
            "Invalid card",
            "<div class=\"card\"><div class=\"card-body\">Card title is required.</div></div>",
        );
    }
    let column = form
        .get("column")
        .cloned()
        .unwrap_or_else(|| "backlog".into());
    let issue_id = form
        .get("issue_id")
        .and_then(|s| s.trim().parse::<u64>().ok());
    let assignee = form
        .get("assignee")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .map(String::from);

    let mut store = ForgeStore::load(repo.common_dir());
    store.create_card(title.to_string(), column, issue_id, assignee);
    if let Err(e) = store.save(repo.common_dir()) {
        return render_page(
            500,
            ctx,
            ActiveTab::Projects,
            "Store error",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">Failed to save card: {}</div></div>",
                html_escape(&e.to_string())
            ),
        );
    }
    redirect_see_other("/projects")
}

/// Handle `POST /projects/cards/<id>/move`.
pub fn handle_move_card(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    req: &HttpRequest,
) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return render_page(
            404,
            ctx,
            ActiveTab::Projects,
            "Not found",
            "Invalid card ID.",
        );
    };
    let form = parse_form_urlencoded(&req.body);
    let column = form.get("column").map(|s| s.trim()).unwrap_or("");
    let mut store = ForgeStore::load(repo.common_dir());
    if !store.move_card(id, column) {
        return render_page(
            400,
            ctx,
            ActiveTab::Projects,
            "Move failed",
            "<div class=\"card\"><div class=\"card-body\">Invalid card ID or column.</div></div>",
        );
    }
    let _ = store.save(repo.common_dir());
    redirect_see_other("/projects")
}

/// Handle `POST /projects/cards/<id>/delete`.
pub fn handle_delete_card(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return render_page(
            404,
            ctx,
            ActiveTab::Projects,
            "Not found",
            "Invalid card ID.",
        );
    };
    let mut store = ForgeStore::load(repo.common_dir());
    store.delete_card(id);
    let _ = store.save(repo.common_dir());
    redirect_see_other("/projects")
}

/// Render `/wiki` index with saved Wiki pages + New Page form.
pub fn render_wiki(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let store = ForgeStore::load(repo.common_dir());
    let mut pages_list = String::new();
    for page in &store.wiki_pages {
        pages_list.push_str(&format!(
            "<div class=\"list-row\"><div><a href=\"/wiki/{}\"><strong>{}</strong></a>\
             <div class=\"muted\">/{} · updated by {} · {}</div></div>\
             <a class=\"btn\" href=\"/wiki/{}\">Open</a></div>",
            html_escape(&page.slug),
            html_escape(&page.title),
            html_escape(&page.slug),
            html_escape(&page.author),
            html_escape(&format_timestamp(page.updated_at)),
            html_escape(&page.slug),
        ));
    }
    if pages_list.is_empty() {
        pages_list =
            "<div class=\"card-body muted\">No wiki pages yet. Create your first page below.</div>"
                .into();
    }

    let body = format!(
        "<div class=\"toolbar\"><div class=\"toolbar-group\">\
         <strong>Repository Wiki</strong>\
         <span class=\"badge badge-green\">{} pages</span>\
         </div></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Pages</strong></div>{pages_list}</div>\
         <div class=\"card\"><div class=\"card-header\"><strong>New Wiki Page</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/wiki\" style=\"display:flex;flex-direction:column;gap:10px\">\
           <div style=\"display:flex;gap:8px\">\
             <input class=\"input\" type=\"text\" name=\"title\" placeholder=\"Page title (e.g. Architecture)\" required style=\"flex:2\" />\
             <input class=\"input\" type=\"text\" name=\"slug\" placeholder=\"Slug (optional)\" style=\"flex:1\" />\
           </div>\
           <textarea class=\"input\" name=\"body\" rows=\"6\" placeholder=\"Write GitHub-Flavored Markdown...\" required></textarea>\
           <div style=\"display:flex;gap:8px\">\
             <input class=\"input\" type=\"text\" name=\"author\" placeholder=\"Author (default: operator)\" />\
             <button class=\"btn btn-primary\" type=\"submit\">Create Page</button>\
           </div>\
         </form></div>",
        store.wiki_pages.len()
    );
    render_page(
        200,
        ctx,
        ActiveTab::Wiki,
        &format!("Wiki — {}", ctx.name),
        &body,
    )
}

/// Render `/wiki/<slug>` with safe GFM markdown preview and inline Edit / Delete forms.
pub fn render_wiki_page(repo: &Repository, ctx: &RepoContext, slug: &str) -> HttpResponse {
    let store = ForgeStore::load(repo.common_dir());
    let Some(page) = store.wiki_pages.iter().find(|p| p.slug == slug) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Wiki,
            "Wiki page not found",
            "<div class=\"card\"><div class=\"card-body\">Wiki page not found. <a href=\"/wiki\">Back to Wiki</a></div></div>",
        );
    };
    let rendered_md = render_safe_markdown(&page.body);
    let body = format!(
        "<div class=\"toolbar\">\
           <div class=\"toolbar-group\"><a href=\"/wiki\">← Wiki</a> <strong>{}</strong>\
           <span class=\"muted\">updated by {} · {}</span></div>\
           <form method=\"post\" action=\"/wiki/{}/delete\">\
             <button class=\"btn\" type=\"submit\">Delete page</button>\
           </form></div>\
         <div class=\"card\"><div class=\"card-body readme-body\">{rendered_md}</div></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Edit Page</strong></div>\
         <form class=\"card-body\" method=\"post\" action=\"/wiki/{}\" style=\"display:flex;flex-direction:column;gap:10px\">\
           <input class=\"input\" type=\"text\" name=\"title\" value=\"{}\" required />\
           <textarea class=\"input\" name=\"body\" rows=\"8\" required>{}</textarea>\
           <div style=\"display:flex;gap:8px\">\
             <input class=\"input\" type=\"text\" name=\"author\" value=\"{}\" />\
             <button class=\"btn btn-primary\" type=\"submit\">Save Changes</button>\
           </div>\
         </form></div>",
        html_escape(&page.title),
        html_escape(&page.author),
        html_escape(&format_timestamp(page.updated_at)),
        html_escape(&page.slug),
        html_escape(&page.slug),
        html_escape(&page.title),
        html_escape(&page.body),
        html_escape(&page.author),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Wiki,
        &format!("{} — Wiki — {}", page.title, ctx.name),
        &body,
    )
}

/// Handle `POST /wiki` (create) and `POST /wiki/<slug>` (edit).
pub fn handle_upsert_wiki(
    repo: &Repository,
    ctx: &RepoContext,
    slug_override: Option<&str>,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let title = form.get("title").map(|s| s.trim()).unwrap_or("");
    if title.is_empty() {
        return render_page(
            400,
            ctx,
            ActiveTab::Wiki,
            "Invalid wiki page",
            "<div class=\"card\"><div class=\"card-body\">Wiki page title is required.</div></div>",
        );
    }
    let body = form.get("body").cloned().unwrap_or_default();
    let author = form
        .get("author")
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
        .unwrap_or("operator")
        .to_string();
    let slug = slug_override
        .map(String::from)
        .unwrap_or_else(|| form.get("slug").cloned().unwrap_or_default());

    let mut store = ForgeStore::load(repo.common_dir());
    let final_slug = store.upsert_wiki_page(slug, title.to_string(), body, author);
    if let Err(e) = store.save(repo.common_dir()) {
        return render_page(
            500,
            ctx,
            ActiveTab::Wiki,
            "Store error",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">Failed to save wiki page: {}</div></div>",
                html_escape(&e.to_string())
            ),
        );
    }
    redirect_see_other(&format!("/wiki/{final_slug}"))
}

/// Handle `POST /wiki/<slug>/delete`.
pub fn handle_delete_wiki(repo: &Repository, _ctx: &RepoContext, slug: &str) -> HttpResponse {
    let mut store = ForgeStore::load(repo.common_dir());
    store.delete_wiki_page(slug);
    let _ = store.save(repo.common_dir());
    redirect_see_other("/wiki")
}
