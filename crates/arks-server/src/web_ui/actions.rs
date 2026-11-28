//! Opt-in local Actions workflow runner and run log viewer for `arks serve` Web UI.
//!
//! Security model: execution is **fail-closed by default** (`403 Forbidden`) unless the
//! operator explicitly enables `--allow-local-actions` or `ARKS_SERVE_ALLOW_LOCAL_ACTIONS=1`.
//! Materializes HEAD's tree purely from `arks-repo`'s object store (zero `git` subprocess).

use super::store::{ForgeStore, now_unix, parse_form_urlencoded};
use super::{
    ActiveTab, RepoContext, format_timestamp, html_escape, load_blob, load_commit,
    redirect_see_other, render_page, resolve_rev_oid,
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
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParsedWorkflow {
    pub name: String,
    pub steps: Vec<WorkflowStep>,
}

/// Lightweight, dependency-free parser for GitHub/Arks Actions workflow YAML `run:` steps.
pub fn parse_workflow_yaml(fallback_name: &str, yaml: &str) -> ParsedWorkflow {
    let mut wf_name = fallback_name.to_string();
    let mut steps = Vec::new();
    let mut pending_name: Option<String> = None;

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
    for dir_path in [".arks/workflows", ".github/workflows"] {
        collect_dir_names(repo, commit.tree, dir_path, &mut workflows);
    }
    workflows.retain(|p| p.ends_with(".yml") || p.ends_with(".yaml"));
    workflows.sort();
    workflows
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
    let workflows = collect_workflow_files(repo, &ctx.default_branch);
    let store = ForgeStore::load(repo.common_dir());

    let runner_badge = if allow_local_actions {
        "<span class=\"badge badge-green\">Local Runner Enabled</span>"
    } else {
        "<span class=\"badge\">Local Runner Disabled (--allow-local-actions)</span>"
    };

    let mut side = String::new();
    let mut wf_rows = String::new();
    for wf in &workflows {
        let href = format!(
            "/blob/{}/{}",
            html_escape(&ctx.default_branch),
            html_escape(wf)
        );
        side.push_str(&format!("<a href=\"{href}\">{}</a>", html_escape(wf)));
        let run_action = if allow_local_actions {
            format!(
                "<form method=\"post\" action=\"/actions/run\" style=\"display:inline\">\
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
             <td style=\"text-align:right\">{run_action}</td></tr>",
            html_escape(wf),
            html_escape(&ctx.default_branch),
        ));
    }
    if wf_rows.is_empty() {
        side.push_str(
            "<div class=\"muted\" style=\"padding:8px\">No workflow files detected</div>",
        );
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
            "<span class=\"badge\" style=\"color:var(--red)\">failed</span>"
        };
        let dur = (run.finished_at - run.started_at).max(0);
        run_rows.push_str(&format!(
            "<tr><td>{badge} <a href=\"/actions/runs/{}\"><strong>#{} {}</strong></a>\
             <div class=\"muted\">exit {} · {}s · {}</div></td>\
             <td style=\"text-align:right\"><a class=\"btn\" href=\"/actions/runs/{}\">Logs</a></td></tr>",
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
         <div style=\"display:flex;flex-direction:column;gap:12px\">\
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
    let store = ForgeStore::load(repo.common_dir());
    let Some(run) = store.workflow_runs.iter().find(|r| r.id == id) else {
        return render_page(
            404,
            ctx,
            ActiveTab::Actions,
            "Not found",
            "Workflow run not found.",
        );
    };
    let badge = if run.status == "success" {
        "<span class=\"badge badge-green\">success</span>"
    } else {
        "<span class=\"badge\" style=\"color:var(--red)\">failed</span>"
    };
    let dur = (run.finished_at - run.started_at).max(0);
    let body = format!(
        "<div class=\"toolbar\"><div class=\"toolbar-group\">\
         <a href=\"/actions\">← Actions</a> {badge} <strong>#{} {}</strong>\
         <span class=\"muted\">exit {} · {}s</span></div></div>\
         <div class=\"card\"><div class=\"card-header\"><strong>Run Log</strong>\
         <span class=\"muted\">{}</span></div>\
         <div class=\"card-body\"><pre class=\"mono\" style=\"margin:0;white-space:pre-wrap;overflow-x:auto\">{}</pre></div></div>",
        run.id,
        html_escape(&run.workflow),
        run.exit_code,
        dur,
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

/// Handle `POST /actions/run` — fail-closed `403` unless `allow_local_actions` is enabled.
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
    let workdir =
        std::env::temp_dir().join(format!("arks-action-{}-{}", std::process::id(), now_unix()));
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
    let mut log = format!("Workflow: {} ({wf_path})\n", parsed.name);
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

    let mut store = ForgeStore::load(repo.common_dir());
    let run_id = store.record_workflow_run(
        wf_path.to_string(),
        status,
        exit_code,
        log,
        started_at,
        finished_at,
    );
    let _ = store.save(repo.common_dir());
    redirect_see_other(&format!("/actions/runs/{run_id}"))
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

fn run_shell_step(script: &str, workdir: &Path) -> std::io::Result<std::process::Output> {
    #[cfg(windows)]
    {
        Command::new("cmd")
            .args(["/C", script])
            .current_dir(workdir)
            .output()
    }
    #[cfg(not(windows))]
    {
        Command::new("/bin/sh")
            .args(["-c", script])
            .current_dir(workdir)
            .output()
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
}
