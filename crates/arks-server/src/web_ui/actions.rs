//! Opt-in local Actions workflow runner and run log viewer for `arks serve` Web UI.
//!
//! Security model: execution is **fail-closed by default** (`403 Forbidden`) unless the
//! operator explicitly enables `--allow-local-actions` or `ARKS_SERVE_ALLOW_LOCAL_ACTIONS=1`.
//! Materializes HEAD's tree purely from `arks-repo`'s object store (zero `git` subprocess).

use super::store::{ForgeStore, now_unix, parse_form_urlencoded};
use super::{
    ActiveTab, RepoContext, format_timestamp, html_escape, load_blob, load_commit, render_page,
    resolve_rev_oid,
};
use crate::http::{HttpRequest, HttpResponse};
use arks_object::TreeMode;
use arks_oid::Oid;
use arks_repo::{Repository, commit_tree_map};
use std::fs;
use std::path::Path;
use std::process::Command;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct WorkflowStep {
    pub name: String,
    pub run: String,
    pub working_directory: Option<String>,
    pub continue_on_error: bool,
    pub env: std::collections::BTreeMap<String, String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedWorkflow {
    pub name: String,
    pub steps: Vec<WorkflowStep>,
}

/// Lightweight, dependency-free parser for GitHub/Arks Actions workflow YAML `run:` steps,
/// supporting `working-directory:`, `continue-on-error:`, and `env:`.
pub fn parse_workflow_yaml(fallback_name: &str, yaml: &str) -> ParsedWorkflow {
    let mut wf_name = fallback_name.to_string();
    let mut steps = Vec::new();
    let mut pending_name: Option<String> = None;
    let mut pending_wd: Option<String> = None;
    let mut pending_coe = false;
    let mut pending_env = std::collections::BTreeMap::new();

    let lines: Vec<&str> = yaml.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i];
        let trimmed = line.trim();
        let indent = line.len() - line.trim_start().len();

        if indent == 0 {
            if let Some(rest) = trimmed.strip_prefix("name:") {
                let v = rest.trim().trim_matches('"').trim_matches('\'');
                if !v.is_empty() {
                    wf_name = v.to_string();
                }
            }
            i += 1;
            continue;
        }

        let item_body = trimmed.strip_prefix("- ").map(str::trim).unwrap_or(trimmed);
        if let Some(rest) = item_body.strip_prefix("name:") {
            let v = rest.trim().trim_matches('"').trim_matches('\'');
            if !v.is_empty() {
                pending_name = Some(v.to_string());
            }
            i += 1;
            continue;
        }
        if let Some(rest) = item_body.strip_prefix("working-directory:") {
            let v = strip_outer_quotes(rest.trim());
            if !v.is_empty() {
                pending_wd = Some(v.to_string());
            }
            i += 1;
            continue;
        }
        if let Some(rest) = item_body.strip_prefix("continue-on-error:") {
            pending_coe = rest.trim().eq_ignore_ascii_case("true");
            i += 1;
            continue;
        }
        if item_body == "env:" {
            let base_indent = indent;
            i += 1;
            while i < lines.len() {
                let el = lines[i];
                if el.trim().is_empty() {
                    i += 1;
                    continue;
                }
                let e_indent = el.len() - el.trim_start().len();
                if e_indent <= base_indent {
                    break;
                }
                if let Some((k, v)) = el.trim().split_once(':') {
                    let key = k.trim();
                    let val = strip_outer_quotes(v.trim());
                    if !key.is_empty() {
                        pending_env.insert(key.to_string(), val.to_string());
                    }
                }
                i += 1;
            }
            continue;
        }

        if let Some(rest) = item_body.strip_prefix("run:") {
            let val = rest.trim();
            let cmd = if val == "|" || val == "|-" || val == ">" || val == ">-" {
                let mut block = Vec::new();
                let base_indent = indent;
                i += 1;
                while i < lines.len() {
                    let bl = lines[i];
                    if bl.trim().is_empty() {
                        block.push("");
                        i += 1;
                        continue;
                    }
                    let b_indent = bl.len() - bl.trim_start().len();
                    if b_indent <= base_indent {
                        break;
                    }
                    block.push(bl.trim());
                    i += 1;
                }
                block.join("\n").trim().to_string()
            } else {
                i += 1;
                strip_outer_quotes(val).to_string()
            };
            if !cmd.is_empty() {
                let step_name = pending_name
                    .take()
                    .unwrap_or_else(|| format!("Step {}", steps.len() + 1));
                steps.push(WorkflowStep {
                    name: step_name,
                    run: cmd,
                    working_directory: pending_wd.take(),
                    continue_on_error: std::mem::take(&mut pending_coe),
                    env: std::mem::take(&mut pending_env),
                });
            }
            continue;
        }
        i += 1;
    }

    ParsedWorkflow {
        name: wf_name,
        steps,
    }
}

/// Substitute `${{ secrets.NAME }}` expressions using the repository's stored secrets.
pub fn substitute_secrets(
    input: &str,
    secrets: &std::collections::BTreeMap<String, String>,
) -> String {
    let mut out = input.to_string();
    for (k, v) in secrets {
        out = out.replace(&format!("${{{{ secrets.{k} }}}}"), v);
        out = out.replace(&format!("${{{{secrets.{k}}}}}"), v);
    }
    out
}

/// Mask all configured secret values as `***` before persisting or displaying Actions logs.
pub fn redact_secrets(log: &str, secrets: &std::collections::BTreeMap<String, String>) -> String {
    let mut out = log.to_string();
    for v in secrets.values() {
        if !v.is_empty() {
            out = out.replace(v, "***");
        }
    }
    out
}

/// Render `GET /settings/secrets` — self-hosted Actions Secrets management (values never echoed).
pub fn render_secrets_settings(repo: &Repository, ctx: &RepoContext) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let mut rows = String::new();
    for name in store.action_secrets.keys() {
        rows.push_str(&format!(
            "<tr><td class=\"mono\"><strong>{}</strong></td>\
             <td class=\"muted\">••••••••</td>\
             <td class=\"u-right\"><form method=\"post\" action=\"{m}/settings/secrets/{}/delete\">\
               {csrf}\
               <button class=\"btn\" type=\"submit\">Delete</button></form></td></tr>",
            html_escape(name),
            html_escape(name),
        ));
    }
    if rows.is_empty() {
        rows.push_str(
            "<tr><td colspan=\"3\" class=\"muted\">No Actions secrets configured yet.</td></tr>",
        );
    }
    let body = format!(
        "<div class=\"toolbar\"><a href=\"{m}/settings\">← Settings</a> <strong>Actions Secrets</strong></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Configured Secrets</strong></div>\
         <table class=\"tree-table\">{rows}</table></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Add / Update Secret</strong></div>\
         <form class=\"card-body u-flex u-gap-2 u-wrap\" method=\"post\" action=\"{m}/settings/secrets\">\
           {csrf}\
           <input class=\"input mono\" type=\"text\" name=\"name\" placeholder=\"SECRET_NAME\" required />\
           <input class=\"input\" type=\"password\" name=\"value\" placeholder=\"Secret value\" required />\
           <button class=\"btn btn-primary\" type=\"submit\">Save Secret</button>\
         </form></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Settings,
        &format!("Actions Secrets — {}", ctx.name),
        &body,
    )
}

/// Handle `POST /settings/secrets` — upserts an Actions secret.
pub fn handle_upsert_secret(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
) -> HttpResponse {
    let form = parse_form_urlencoded(&req.body);
    let name = form.get("name").map(|s| s.trim()).unwrap_or("");
    let value = form.get("value").cloned().unwrap_or_default();
    if let Err(err) = crate::web_ui::sqlite_store::validate_secret_name(name) {
        let m = ctx.mount_prefix();
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid secret name",
            &format!(
                "<div class=\"toolbar\"><a href=\"{m}/settings/secrets\">← Actions Secrets</a> \
                 <strong>Invalid Secret Name</strong></div>\
                 <div class=\"card\"><div class=\"card-body\">{}</div></div>",
                html_escape(&err)
            ),
        );
    }
    if value.is_empty() {
        let m = ctx.mount_prefix();
        return render_page(
            400,
            ctx,
            ActiveTab::Settings,
            "Invalid secret value",
            &format!(
                "<div class=\"toolbar\"><a href=\"{m}/settings/secrets\">← Actions Secrets</a> \
                 <strong>Invalid Secret Value</strong></div>\
                 <div class=\"card\"><div class=\"card-body\">Secret value must not be empty.</div></div>"
            ),
        );
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    store.action_secrets.insert(name.to_string(), value);
    if let Err(err) = store.commit() {
        let m = ctx.mount_prefix();
        return render_page(
            500,
            ctx,
            ActiveTab::Settings,
            "Failed to save secret",
            &format!(
                "<div class=\"toolbar\"><a href=\"{m}/settings/secrets\">← Actions Secrets</a> \
                 <strong>Failed to Save Secret</strong></div>\
                 <div class=\"card\"><div class=\"card-body\">Failed to persist secret: {}</div></div>",
                html_escape(&err.to_string())
            ),
        );
    }
    ctx.redirect("/settings/secrets")
}

/// Handle `POST /settings/secrets/<name>/delete` — removes an Actions secret.
pub fn handle_delete_secret(repo: &Repository, ctx: &RepoContext, name: &str) -> HttpResponse {
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    store.action_secrets.remove(name);
    let _ = store.commit();
    ctx.redirect("/settings/secrets")
}

fn strip_outer_quotes(s: &str) -> &str {
    if s.len() >= 2
        && ((s.starts_with('"') && s.ends_with('"')) || (s.starts_with('\'') && s.ends_with('\'')))
    {
        &s[1..s.len() - 1]
    } else {
        s
    }
}

fn is_valid_workflow_path(path: &str) -> bool {
    if path.contains("..") || path.starts_with('/') || path.contains('\\') {
        return false;
    }
    let in_dir = path.starts_with(".arks/workflows/") || path.starts_with(".github/workflows/");
    let is_yaml = path.ends_with(".yml") || path.ends_with(".yaml");
    in_dir && is_yaml
}

fn collect_workflow_files(repo: &Repository, default_branch: &str) -> Vec<String> {
    let mut workflows = Vec::new();
    let Some(head_oid) = resolve_rev_oid(repo, default_branch) else {
        return workflows;
    };
    let Some(commit) = load_commit(repo, &head_oid) else {
        return workflows;
    };
    let mut seen_names = std::collections::BTreeSet::new();
    for dir_path in [".arks/workflows", ".github/workflows"] {
        let mut dir_entries = Vec::new();
        collect_dir_names(repo, commit.tree, dir_path, &mut dir_entries);
        for full in dir_entries {
            if !(full.ends_with(".yml") || full.ends_with(".yaml")) {
                continue;
            }
            let file_name = full
                .rsplit_once('/')
                .map(|(_, f)| f)
                .unwrap_or(full.as_str())
                .to_string();
            if seen_names.insert(file_name) {
                workflows.push(full);
            }
        }
    }
    workflows.sort();
    workflows
}

/// Resolve a local reusable composite action referenced by `uses:` (such as
/// `./.arks/actions/<name>`, `./.github/actions/<name>`, or `<name>`) using strict
/// `.arks/` -> `.github/` -> root precedence.
#[allow(dead_code)]
pub fn resolve_local_action(
    repo: &Repository,
    rev: &str,
    uses_ref: &str,
) -> Option<(String, String)> {
    let trimmed = uses_ref.trim().trim_start_matches("./");
    let action_name = trimmed
        .strip_prefix(".arks/actions/")
        .or_else(|| trimmed.strip_prefix(".github/actions/"))
        .or_else(|| trimmed.strip_prefix("actions/"))
        .unwrap_or(trimmed);
    super::forge_extras::resolve_local_composite_action_at_rev(repo, rev, action_name)
}

fn collect_dir_names(repo: &Repository, root_tree: Oid, dir_path: &str, out: &mut Vec<String>) {
    let mut cur_tree = root_tree;
    for part in dir_path.split('/').filter(|s| !s.is_empty()) {
        let Some(t) = super::load_tree(repo, &cur_tree) else {
            return;
        };
        let Some(entry) = t
            .entries
            .into_iter()
            .find(|e| e.name == part && e.mode == TreeMode::Tree)
        else {
            return;
        };
        cur_tree = entry.oid;
    }
    if let Some(t) = super::load_tree(repo, &cur_tree) {
        for e in t.entries {
            if e.mode != TreeMode::Tree {
                out.push(format!("{dir_path}/{}", e.name));
            }
        }
    }
}

/// Render `/actions` with discovered workflows, opt-in run trigger, and run history.
pub fn render_actions(
    repo: &Repository,
    ctx: &RepoContext,
    allow_local_actions: bool,
) -> HttpResponse {
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let workflows = collect_workflow_files(repo, &ctx.default_branch);
    let store = ctx.forge_store(repo.common_dir());

    let runner_badge = if allow_local_actions {
        "<span class=\"badge badge-green\">Local Runner Enabled</span>"
    } else {
        "<span class=\"badge\">Local Runner Disabled (--allow-local-actions)</span>"
    };

    let mut side = String::new();
    let mut wf_rows = String::new();
    for wf in &workflows {
        let href = format!(
            "{m}/blob/{}/{}",
            html_escape(&ctx.default_branch),
            html_escape(wf)
        );
        side.push_str(&format!("<a href=\"{href}\">{}</a>", html_escape(wf)));
        let run_action = if allow_local_actions {
            format!(
                "<form method=\"post\" action=\"{m}/actions/run\" class=\"u-inline-form\">\
                 {csrf}\
                 <input type=\"hidden\" name=\"workflow\" value=\"{}\" />\
                 <button class=\"btn btn-primary\" type=\"submit\">Run workflow</button></form>",
                html_escape(wf)
            )
        } else {
            format!("<a class=\"btn\" href=\"{href}\">View YAML</a>")
        };
        wf_rows.push_str(&format!(
            "<tr><td><a href=\"{href}\"><strong>{}</strong></a></td>\
             <td class=\"muted mono\">{}</td>\
             <td class=\"u-right\">{run_action}</td></tr>",
            html_escape(wf),
            html_escape(&ctx.default_branch),
        ));
    }
    if wf_rows.is_empty() {
        side.push_str("<div class=\"muted u-pad-xs\">No workflow files detected</div>");
        wf_rows.push_str(
            "<tr><td colspan=\"3\" class=\"muted\">No <code>.arks/workflows/*.yml</code> or \
             <code>.github/workflows/*.yml</code> files in default branch.</td></tr>",
        );
    }

    let mut run_rows = String::new();
    for run in store.workflow_runs.iter().rev().take(25) {
        let badge = if run.status == "success" {
            "<span class=\"badge badge-green\">success</span>"
        } else {
            "<span class=\"badge u-text-red\">failed</span>"
        };
        let dur = (run.finished_at - run.started_at).max(0);
        run_rows.push_str(&format!(
            "<tr><td>{badge} <a href=\"{m}/actions/runs/{}\"><strong>#{} {}</strong></a>\
             <div class=\"muted\">exit {} · {}s · {}</div></td>\
             <td class=\"u-right\"><a class=\"btn\" href=\"{m}/actions/runs/{}\">Logs</a></td></tr>",
            run.id,
            run.id,
            html_escape(&run.workflow),
            run.exit_code,
            dur,
            html_escape(&format_timestamp(run.started_at)),
            run.id,
        ));
    }
    if run_rows.is_empty() {
        run_rows.push_str(
            "<tr><td colspan=\"2\" class=\"muted\">No local workflow runs recorded yet.</td></tr>",
        );
    }

    let body = format!(
        "<div class=\"toolbar\"><div class=\"toolbar-group\">\
         <strong>Actions &amp; Local Pipelines</strong> {runner_badge}</div>\
         <span class=\"muted\">CLI: <code>arks workflow</code> / <code>arks run</code></span></div>\
         <div class=\"layout-side\">\
         <aside class=\"card\"><div class=\"card-header\"><strong>Workflows</strong></div>\
         <div class=\"tree-sidebar-list\">{side}</div></aside>\
         <div class=\"u-stack u-gap-3\">\
           <div class=\"card\"><div class=\"card-header\"><strong>Discovered Workflows</strong></div>\
           <table class=\"tree-table\">{wf_rows}</table></div>\
           <div class=\"card\"><div class=\"card-header\"><strong>Workflow Runs</strong></div>\
           <table class=\"tree-table\">{run_rows}</table></div>\
         </div></div>"
    );
    render_page(
        200,
        ctx,
        ActiveTab::Actions,
        &format!("Actions — {}", ctx.name),
        &body,
    )
}

/// Render `/actions/runs/<id>` displaying escaped workflow run logs.
pub fn render_action_run(repo: &Repository, ctx: &RepoContext, id_str: &str) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return render_page(404, ctx, ActiveTab::Actions, "Not found", "Invalid run ID.");
    };
    let m = ctx.mount_prefix();
    let csrf = ctx.csrf_hidden();
    let store = ctx.forge_store(repo.common_dir());
    let Some(run) = store.workflow_runs.iter().find(|r| r.id == id) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Actions,
            "Not found",
            "Workflow run not found.",
        );
    };
    let badge = match run.status.as_str() {
        "success" => "<span class=\"badge badge-green\">success</span>",
        "running" => "<span class=\"badge\">running</span>",
        "cancelled" => "<span class=\"badge\">cancelled</span>",
        _ => "<span class=\"badge u-text-red\">failed</span>",
    };
    let dur = (run.finished_at - run.started_at).max(0);
    let cancel_btn = if run.status == "running" {
        format!(
            "<form method=\"post\" action=\"{m}/actions/runs/{}/cancel\" class=\"u-inline-form\">\
             {csrf}\
             <button class=\"btn\" type=\"submit\">Cancel Run</button></form>",
            run.id
        )
    } else {
        String::new()
    };
    let poll_attr = if run.status == "running" {
        format!(
            " hx-get=\"{m}/actions/runs/{}/log-partial\" hx-trigger=\"every 2s\" hx-swap=\"outerHTML\"",
            run.id
        )
    } else {
        String::new()
    };
    let body = format!(
        "<div class=\"toolbar\"><div class=\"toolbar-group\">\
         <a href=\"{m}/actions\">← Actions</a> {badge} <strong>#{} {}</strong>\
         <span class=\"muted\">exit {} · {}s</span></div>\
         <div class=\"toolbar-group\">{cancel_btn}\
         <form method=\"post\" action=\"{m}/actions/runs/{}/rerun\" class=\"u-inline-form\">\
           {csrf}\
           <button class=\"btn\" type=\"submit\">Re-run</button></form>\
         <a class=\"btn\" href=\"{m}/actions/runs/{}/stream\">Live Log Stream</a></div></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Run Log</strong>\
         <span class=\"muted\">{}</span></div>\
         <div id=\"run-log-box\" class=\"card-body\"{poll_attr}><pre class=\"mono u-m-0 u-pre-wrap u-overflow-x\">{}</pre></div></div>",
        run.id,
        html_escape(&run.workflow),
        run.exit_code,
        dur,
        run.id,
        run.id,
        html_escape(&format_timestamp(run.started_at)),
        html_escape(&run.log),
    );
    render_page(
        200,
        ctx,
        ActiveTab::Actions,
        &format!("Run #{} — {}", run.id, ctx.name),
        &body,
    )
}

fn active_runs() -> &'static std::sync::Mutex<
    std::collections::HashMap<u64, std::sync::Arc<std::sync::atomic::AtomicBool>>,
> {
    static RUNS: std::sync::OnceLock<
        std::sync::Mutex<
            std::collections::HashMap<u64, std::sync::Arc<std::sync::atomic::AtomicBool>>,
        >,
    > = std::sync::OnceLock::new();
    RUNS.get_or_init(|| std::sync::Mutex::new(std::collections::HashMap::new()))
}

/// Handle `GET /actions/runs/<id>/stream` returning current status + incremental run log.
pub fn render_action_run_stream(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
) -> HttpResponse {
    let Ok(id) = id_str.parse::<u64>() else {
        return HttpResponse {
            status: 404,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Invalid run ID\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), super::WEB_UI_CSP.into())],
        };
    };
    let store = ctx.forge_store(repo.common_dir());
    let Some(run) = store.workflow_runs.iter().find(|r| r.id == id) else {
        return HttpResponse {
            status: 404,
            content_type: "text/plain; charset=utf-8".into(),
            body: b"Workflow run not found\n".to_vec(),
            www_authenticate: None,
            extra_headers: vec![("Content-Security-Policy".into(), super::WEB_UI_CSP.into())],
        };
    };
    let payload = format!(
        "event: status\ndata: status={} exit={}\n\n{}\n",
        run.status, run.exit_code, run.log
    );
    HttpResponse {
        status: 200,
        content_type: "text/plain; charset=utf-8".into(),
        body: payload.into_bytes(),
        www_authenticate: None,
        extra_headers: vec![
            ("Content-Security-Policy".into(), super::WEB_UI_CSP.into()),
            ("Cache-Control".into(), "no-cache".into()),
            ("X-Content-Type-Options".into(), "nosniff".into()),
        ],
    }
}

/// Handle `POST /actions/runs/<id>/cancel` — signals cooperative cancellation to an async run.
pub fn handle_cancel_workflow_run(
    repo: &Repository,
    ctx: &RepoContext,
    id_str: &str,
    allow_local_actions: bool,
) -> HttpResponse {
    if !allow_local_actions {
        return render_page(
            403,
            ctx,
            ActiveTab::Actions,
            "Local Actions Disabled",
            "<div class=\"card\"><div class=\"card-body\">Local Actions runner is disabled by default.</div></div>",
        );
    }
    let Ok(id) = id_str.parse::<u64>() else {
        return ctx.redirect("/actions");
    };
    if let Ok(map) = active_runs().lock()
        && let Some(flag) = map.get(&id)
    {
        flag.store(true, std::sync::atomic::Ordering::SeqCst);
    }
    let mut store = ForgeStore::lock_mut(repo.common_dir());
    if let Some(run) = store.workflow_runs.iter_mut().find(|r| r.id == id)
        && run.status == "running"
    {
        run.status = "cancelled".into();
        run.exit_code = 130;
        run.finished_at = now_unix();
        run.log.push_str("\n[Run cancelled by operator]\n");
        let _ = store.commit();
    }
    ctx.redirect(&format!("/actions/runs/{id}"))
}

/// Handle `POST /actions/run` — fail-closed `403` unless `allow_local_actions` is enabled.
/// Supports synchronous execution (default) or background thread execution (`mode=async`).
pub fn handle_run_workflow(
    repo: &Repository,
    ctx: &RepoContext,
    req: &HttpRequest,
    allow_local_actions: bool,
) -> HttpResponse {
    if !allow_local_actions {
        return render_page(
            403,
            ctx,
            ActiveTab::Actions,
            "Local Actions Disabled",
            "<div class=\"card\"><div class=\"card-body\">Local Actions runner is disabled by default for security. Start <code>arks serve --allow-local-actions</code> (or set <code>ARKS_SERVE_ALLOW_LOCAL_ACTIONS=1</code>) to enable local execution.</div></div>",
        );
    }

    let form = parse_form_urlencoded(&req.body);
    let wf_path = form.get("workflow").map(|s| s.trim()).unwrap_or("");
    // Default to non-blocking background execution so long builds never block HTTP workers.
    let is_async = form.get("mode").map(|s| s.trim()) != Some("sync");
    if !is_valid_workflow_path(wf_path) {
        return render_page(
            400,
            ctx,
            ActiveTab::Actions,
            "Invalid workflow path",
            "<div class=\"card\"><div class=\"card-body\">Workflow path must be under <code>.arks/workflows/</code> or <code>.github/workflows/</code>.</div></div>",
        );
    }

    let Some(head_oid) = resolve_rev_oid(repo, &ctx.default_branch) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Actions,
            "Not found",
            "Default branch not found.",
        );
    };
    let Ok(tree_map) = commit_tree_map(repo, &head_oid) else {
        return render_page(
            500,
            ctx,
            ActiveTab::Actions,
            "Repository error",
            "Failed to read default branch tree.",
        );
    };
    let Some(wf_oid) = tree_map.get(wf_path) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Actions,
            "Workflow not found",
            "Workflow file not found in default branch.",
        );
    };
    let Some(wf_bytes) = load_blob(repo, wf_oid) else {
        return render_page(
            500,
            ctx,
            ActiveTab::Actions,
            "Workflow unreadable",
            "Failed to read workflow blob.",
        );
    };
    let parsed = parse_workflow_yaml(wf_path, &String::from_utf8_lossy(&wf_bytes));

    // Materialize HEAD tree into an isolated temporary checkout directory (zero `git` spawn).
    static WORKDIR_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(1);
    let seq = WORKDIR_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let workdir = std::env::temp_dir().join(format!(
        "arks-action-{}-{}-{seq}",
        std::process::id(),
        now_unix()
    ));
    let _ = fs::remove_dir_all(&workdir);
    if let Err(e) = materialize_tree(repo, &tree_map, &workdir) {
        return render_page(
            500,
            ctx,
            ActiveTab::Actions,
            "Checkout failed",
            &format!(
                "<div class=\"card\"><div class=\"card-body\">Failed to materialize workspace: {}</div></div>",
                html_escape(&e)
            ),
        );
    }

    let started_at = now_unix();
    let initial_log = format!("Workflow: {} ({wf_path})\n", parsed.name);

    if is_async {
        let mut store = ForgeStore::lock_mut(repo.common_dir());
        let run_id = store.record_workflow_run(
            wf_path.to_string(),
            "running".into(),
            0,
            initial_log.clone(),
            started_at,
            started_at,
        );
        let secrets = store.action_secrets.clone();
        let _ = store.commit();
        let cancel = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        if let Ok(mut map) = active_runs().lock() {
            map.insert(run_id, cancel.clone());
        }
        let common_dir = repo.common_dir().to_path_buf();
        std::thread::spawn(move || {
            let mut log = initial_log;
            let mut exit_code = 0i32;
            let mut cancelled = false;
            for (idx, step) in parsed.steps.iter().enumerate() {
                if cancel.load(std::sync::atomic::Ordering::SeqCst) {
                    cancelled = true;
                    break;
                }
                log.push_str(&format!("\n=== Step {}: {} ===\n", idx + 1, step.name));
                let step_dir = match &step.working_directory {
                    Some(rel) if !rel.contains("..") => {
                        let p = workdir.join(rel);
                        if p.is_dir() { p } else { workdir.clone() }
                    }
                    _ => workdir.clone(),
                };
                let resolved_cmd = substitute_secrets(&step.run, &secrets);
                let resolved_env: std::collections::BTreeMap<String, String> = step
                    .env
                    .iter()
                    .map(|(k, v)| (k.clone(), substitute_secrets(v, &secrets)))
                    .collect();
                match run_shell_step_env(&resolved_cmd, &step_dir, &resolved_env) {
                    Ok(out) => {
                        if !out.stdout.is_empty() {
                            log.push_str(&redact_secrets(
                                &String::from_utf8_lossy(&out.stdout),
                                &secrets,
                            ));
                        }
                        if !out.stderr.is_empty() {
                            log.push_str(&redact_secrets(
                                &String::from_utf8_lossy(&out.stderr),
                                &secrets,
                            ));
                        }
                        let code = out.status.code().unwrap_or(1);
                        if !out.status.success() {
                            if step.continue_on_error {
                                log.push_str(&format!(
                                    "\n[Step exited {code}, continuing due to continue-on-error]\n"
                                ));
                            } else {
                                exit_code = code;
                                log.push_str(&format!("\n[Step failed with exit code {code}]\n"));
                                break;
                            }
                        }
                    }
                    Err(e) => {
                        if step.continue_on_error {
                            log.push_str(&format!(
                                "[Step error ({e}), continuing due to continue-on-error]\n"
                            ));
                        } else {
                            exit_code = 127;
                            log.push_str(&format!("[Failed to execute step: {e}]\n"));
                            break;
                        }
                    }
                }
                // Flush incremental log after each step for live `/stream` polling.
                let mut st = ForgeStore::lock_mut(&common_dir);
                if let Some(r) = st.workflow_runs.iter_mut().find(|r| r.id == run_id) {
                    r.log = log.clone();
                    let _ = st.commit();
                }
            }
            let _ = fs::remove_dir_all(&workdir);
            if let Ok(mut map) = active_runs().lock() {
                map.remove(&run_id);
            }
            let logs_dir = super::store::forge_dir(&common_dir).join("logs");
            let _ = fs::create_dir_all(&logs_dir);
            let _ = fs::write(logs_dir.join(format!("run-{run_id}.log")), &log);
            let mut st = ForgeStore::lock_mut(&common_dir);
            if let Some(r) = st.workflow_runs.iter_mut().find(|r| r.id == run_id) {
                if cancelled || r.status == "cancelled" {
                    r.status = "cancelled".into();
                    r.exit_code = 130;
                } else {
                    r.status = if exit_code == 0 { "success" } else { "failed" }.into();
                    r.exit_code = exit_code;
                }
                r.log = log;
                r.finished_at = now_unix();
                let _ = st.commit();
            }
        });
        return ctx.redirect(&format!("/actions/runs/{run_id}"));
    }

    let mut log = initial_log;
    let mut exit_code = 0i32;

    if parsed.steps.is_empty() {
        log.push_str("No `run:` steps found in workflow YAML.\n");
    } else {
        for (idx, step) in parsed.steps.iter().enumerate() {
            log.push_str(&format!("\n=== Step {}: {} ===\n", idx + 1, step.name));
            let output = run_shell_step(&step.run, &workdir);
            match output {
                Ok(out) => {
                    if !out.stdout.is_empty() {
                        log.push_str(&String::from_utf8_lossy(&out.stdout));
                    }
                    if !out.stderr.is_empty() {
                        log.push_str(&String::from_utf8_lossy(&out.stderr));
                    }
                    let code = out.status.code().unwrap_or(1);
                    if !out.status.success() {
                        exit_code = code;
                        log.push_str(&format!("\n[Step failed with exit code {code}]\n"));
                        break;
                    }
                }
                Err(e) => {
                    exit_code = 127;
                    log.push_str(&format!("[Failed to execute step: {e}]\n"));
                    break;
                }
            }
        }
    }

    let _ = fs::remove_dir_all(&workdir);
    let finished_at = now_unix();
    let status = if exit_code == 0 {
        "success".to_string()
    } else {
        "failed".to_string()
    };

    let mut store = ForgeStore::lock_mut(repo.common_dir());
    let run_id = store.record_workflow_run(
        wf_path.to_string(),
        status,
        exit_code,
        log,
        started_at,
        finished_at,
    );
    let _ = store.commit();
    ctx.redirect(&format!("/actions/runs/{run_id}"))
}

/// Render a concise Commit Status check badge from the latest recorded workflow run.
pub fn latest_commit_check_badge(store: &ForgeStore, mount: &str) -> String {
    match store.workflow_runs.last() {
        Some(r) if r.status == "success" => {
            format!(
                "<a class=\"badge badge-green\" href=\"{mount}/actions/runs/{}\">Checks: passing</a>",
                r.id
            )
        }
        Some(r) if r.status == "running" => {
            format!(
                "<a class=\"badge\" href=\"{mount}/actions/runs/{}\">Checks: running</a>",
                r.id
            )
        }
        Some(r) => {
            format!(
                "<a class=\"badge u-text-red\" href=\"{mount}/actions/runs/{}\">Checks: {}</a>",
                r.id,
                html_escape(&r.status)
            )
        }
        None => String::new(),
    }
}

/// Auto-trigger opt-in local workflows matching `event` (e.g. `push` or `pull_request`)
/// when `ARKS_SERVE_ALLOW_LOCAL_ACTIONS=1` is set.
pub fn trigger_event_workflows(common_dir: &Path, event: &str) {
    if std::env::var("ARKS_SERVE_ALLOW_LOCAL_ACTIONS")
        .ok()
        .as_deref()
        != Some("1")
    {
        return;
    }
    let Ok(repo) = Repository::open(common_dir) else {
        return;
    };
    let default_branch = super::head_branch_label(&repo);
    let workflows = collect_workflow_files(&repo, &default_branch);
    let Some(head_oid) = resolve_rev_oid(&repo, &default_branch) else {
        return;
    };
    let Ok(tree_map) = commit_tree_map(&repo, &head_oid) else {
        return;
    };
    for wf in workflows {
        let Some(oid) = tree_map.get(&wf) else {
            continue;
        };
        let Some(bytes) = load_blob(&repo, oid) else {
            continue;
        };
        let yaml = String::from_utf8_lossy(&bytes);
        if !yaml.contains(event) {
            continue;
        }
        let ctx = RepoContext::from_repo(&repo, None);
        let body = format!("workflow={}&mode=async", wf.replace('/', "%2F"));
        let fake_req = HttpRequest::new("POST", "/actions/run", "", body.into_bytes());
        let _ = handle_run_workflow(&repo, &ctx, &fake_req, true);
    }
}

fn materialize_tree(
    repo: &Repository,
    tree_map: &std::collections::HashMap<String, Oid>,
    workdir: &Path,
) -> Result<(), String> {
    fs::create_dir_all(workdir).map_err(|e| e.to_string())?;
    for (rel_path, oid) in tree_map {
        if rel_path.contains("..") || rel_path.starts_with('/') {
            continue;
        }
        let target = workdir.join(rel_path);
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent).map_err(|e| e.to_string())?;
        }
        if let Some(bytes) = load_blob(repo, oid) {
            fs::write(&target, bytes).map_err(|e| e.to_string())?;
        }
    }
    Ok(())
}

fn step_timeout_secs() -> u64 {
    std::env::var("ARKS_ACTION_STEP_TIMEOUT_SECS")
        .ok()
        .and_then(|v| v.trim().parse::<u64>().ok())
        .filter(|&n| n > 0)
        .unwrap_or(300)
}

fn run_shell_step(script: &str, workdir: &Path) -> std::io::Result<std::process::Output> {
    run_shell_step_env(script, workdir, &std::collections::BTreeMap::new())
}

fn run_shell_step_env(
    script: &str,
    workdir: &Path,
    env: &std::collections::BTreeMap<String, String>,
) -> std::io::Result<std::process::Output> {
    use std::io::Read as _;
    use std::process::Stdio;
    let mut cmd = {
        #[cfg(windows)]
        {
            let mut c = Command::new("cmd");
            c.args(["/C", script]);
            c
        }
        #[cfg(not(windows))]
        {
            let mut c = Command::new("/bin/sh");
            c.args(["-c", script]);
            c
        }
    };
    cmd.envs(env);
    let mut child = cmd
        .current_dir(workdir)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let timeout = std::time::Duration::from_secs(step_timeout_secs());
    let start = std::time::Instant::now();
    loop {
        if let Some(status) = child.try_wait()? {
            let mut stdout = Vec::new();
            let mut stderr = Vec::new();
            if let Some(mut out) = child.stdout.take() {
                let _ = out.read_to_end(&mut stdout);
            }
            if let Some(mut err) = child.stderr.take() {
                let _ = err.read_to_end(&mut stderr);
            }
            return Ok(std::process::Output {
                status,
                stdout,
                stderr,
            });
        }
        if start.elapsed() >= timeout {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("step timed out after {}s", timeout.as_secs()),
            ));
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_single_and_multiline_workflow_steps() {
        let yaml = r#"
name: CI Pipeline
on: [push]
jobs:
  test:
    runs-on: ubuntu-latest
    steps:
      - name: Greet
        run: echo hello
      - name: Multi
        run: |
          echo line1
          echo line2
"#;
        let parsed = parse_workflow_yaml("ci.yml", yaml);
        assert_eq!(parsed.name, "CI Pipeline");
        assert_eq!(parsed.steps.len(), 2);
        assert_eq!(parsed.steps[0].name, "Greet");
        assert_eq!(parsed.steps[0].run, "echo hello");
        assert_eq!(parsed.steps[1].name, "Multi");
        assert!(parsed.steps[1].run.contains("echo line1"));
        assert!(parsed.steps[1].run.contains("echo line2"));
    }

    #[test]
    fn rejects_traversal_workflow_paths() {
        assert!(is_valid_workflow_path(".arks/workflows/ci.yml"));
        assert!(is_valid_workflow_path(".github/workflows/build.yaml"));
        assert!(!is_valid_workflow_path("../escape.yml"));
        assert!(!is_valid_workflow_path(".arks/workflows/../evil.yml"));
        assert!(!is_valid_workflow_path("README.md"));
    }

    #[test]
    fn handle_upsert_secret_validates_secret_name_and_rejects_invalid_with_400() {
        let dir = tempfile::TempDir::new().unwrap();
        let bare = crate::web_ui::init_bare_repo(dir.path(), "demo", "desc").unwrap();
        let repo = Repository::open(&bare).unwrap();
        let ctx = RepoContext::from_repo(&repo, None);

        let too_long = "A".repeat(129);
        for bad in [
            "",
            "1BAD",
            "BAD-DASH",
            "HAS%20SPACE",
            "..%2FTRAV",
            &too_long,
        ] {
            let body = format!("name={bad}&value=super-secret-value");
            let req = HttpRequest::new("POST", "/settings/secrets", "", body.into_bytes());
            let resp = handle_upsert_secret(&repo, &ctx, &req);
            assert_eq!(resp.status, 400, "invalid name '{bad}' must return 400");
            let html = String::from_utf8_lossy(&resp.body);
            assert!(html.contains("Invalid Secret Name"), "{html}");
            assert!(!html.contains("super-secret-value"));
        }
        assert!(
            ForgeStore::load_shared(repo.common_dir())
                .action_secrets
                .is_empty()
        );

        let empty_val = HttpRequest::new(
            "POST",
            "/settings/secrets",
            "",
            b"name=VALID_KEY&value=".to_vec(),
        );
        let empty_resp = handle_upsert_secret(&repo, &ctx, &empty_val);
        assert_eq!(empty_resp.status, 400);

        let ok_req = HttpRequest::new(
            "POST",
            "/settings/secrets",
            "",
            b"name=DEPLOY_TOKEN_1&value=super-secret-value".to_vec(),
        );
        let ok_resp = handle_upsert_secret(&repo, &ctx, &ok_req);
        assert_eq!(ok_resp.status, 303);
        assert_eq!(
            ForgeStore::load_shared(repo.common_dir())
                .action_secrets
                .get("DEPLOY_TOKEN_1")
                .map(String::as_str),
            Some("super-secret-value")
        );
    }
}
