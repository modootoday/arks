//! `arks ui`: Single-binary Zero-Node local interactive Kinetic Graph server.
//!
//! Binds strictly to loopback (`127.0.0.1`) by default, enforces a per-process
//! 192-bit CSPRNG CSRF token on every state-mutating request, and serves `/graph`,
//! `/agents/topology`, `/stacks`, `/api/v1/kinetic/status`, `/api/v1/kinetic/lanes`,
//! and `/api/v1/kinetic/*` without Node.js or CDNs.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.1 (OD-4)
//! and `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.4.

use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_kinetic::cow_ws::load_workspace_share_cache;
use arks_kinetic::{is_kinetic_enabled, list_lanes, list_workspace_records};
use arks_repo::Repository;
use arks_server::{
    HttpRequest, HttpResponse, PageHandler, ServeHttpOptions, generate_local_ui_csrf_token,
    local_kinetic_ui_page_handler, serve_http_with_opts,
};
use serde::Serialize;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::path::Path;
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

#[derive(Debug, Serialize)]
struct ConcurrencyWorkspaceDto {
    workspace_id: String,
    tier: String,
    current_commit_oid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    profile: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    root_path: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    shared_cache_paths: Vec<String>,
}

#[derive(Debug, Serialize)]
struct ConcurrencyInventory {
    kinetic_enabled: bool,
    virtual_lanes: Vec<arks_kinetic::LaneRecord>,
    physical_worktrees: Vec<crate::cmd::worktree::LinkedWorktreeSummary>,
    workspaces: Vec<ConcurrencyWorkspaceDto>,
}

fn collect_concurrency_inventory(common_dir: &Path) -> ConcurrencyInventory {
    let kinetic_enabled = is_kinetic_enabled(common_dir);
    let virtual_lanes = if kinetic_enabled {
        list_lanes(common_dir).unwrap_or_default()
    } else {
        Vec::new()
    };
    let physical_worktrees = Repository::open(common_dir)
        .map(|repo| crate::cmd::worktree::list_linked_worktrees(&repo))
        .unwrap_or_default();
    let workspaces = if kinetic_enabled {
        list_workspace_records(common_dir)
            .unwrap_or_default()
            .into_iter()
            .map(|w| {
                let shared_cache_paths = load_workspace_share_cache(common_dir, &w.workspace_id)
                    .ok()
                    .flatten()
                    .map(|m| m.shared_cache_paths)
                    .unwrap_or_default();
                ConcurrencyWorkspaceDto {
                    workspace_id: w.workspace_id,
                    tier: format!("{:?}", w.tier).to_ascii_lowercase(),
                    current_commit_oid: w.current_commit_oid,
                    profile: w.profile,
                    root_path: w.root_path,
                    shared_cache_paths,
                }
            })
            .collect()
    } else {
        Vec::new()
    };
    ConcurrencyInventory {
        kinetic_enabled,
        virtual_lanes,
        physical_worktrees,
        workspaces,
    }
}

fn html_escape(raw: &str) -> String {
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        match ch {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' => out.push_str("&quot;"),
            '\'' => out.push_str("&#39;"),
            _ => out.push(ch),
        }
    }
    out
}

fn render_concurrency_card(inv: &ConcurrencyInventory) -> String {
    let mut lane_rows = String::new();
    for l in &inv.virtual_lanes {
        let state = if l.applied { "applied" } else { "unapplied" };
        lane_rows.push_str(&format!(
            "<tr><td><strong>{}</strong></td><td><span class=\"badge\">{state}</span></td>\
             <td class=\"mono\">{}</td><td>{} file(s), {} hunk(s)</td><td class=\"mono\">{}</td></tr>",
            html_escape(&l.name),
            html_escape(&l.head_commit_oid[..10.min(l.head_commit_oid.len())]),
            l.owned_files.len(),
            l.owned_hunks.len(),
            html_escape(l.bookmark.as_deref().unwrap_or("-")),
        ));
    }
    if lane_rows.is_empty() {
        lane_rows.push_str(
            "<tr><td colspan=\"5\" class=\"muted\">0 virtual lanes (`arks lane create`).</td></tr>",
        );
    }

    let mut wt_rows = String::new();
    for wt in &inv.physical_worktrees {
        let role = if wt.is_main { "main" } else { "linked" };
        wt_rows.push_str(&format!(
            "<tr><td><strong>{}</strong></td><td><span class=\"badge\">{role}</span></td>\
             <td class=\"mono\">{}</td><td class=\"mono\">{}</td><td class=\"mono\">{}</td></tr>",
            html_escape(&wt.id),
            html_escape(&wt.head_oid[..10.min(wt.head_oid.len())]),
            html_escape(wt.branch.as_deref().unwrap_or("(detached)")),
            html_escape(&wt.path),
        ));
    }
    if wt_rows.is_empty() {
        wt_rows.push_str("<tr><td colspan=\"5\" class=\"muted\">0 worktrees.</td></tr>");
    }

    format!(
        "<div class=\"card u-mb-35\">\
           <div class=\"card-header\"><strong>Virtual Lanes &amp; Physical Worktrees</strong> \
             <span class=\"muted\">{} lane(s) · {} worktree(s) · {} workspace(s)</span>\
           </div>\
           <table class=\"tree-table\"><thead><tr><th>Lane</th><th>State</th><th>Head</th><th>Pending</th><th>Bookmark</th></tr></thead>\
           <tbody>{lane_rows}</tbody></table>\
           <table class=\"tree-table\"><thead><tr><th>Worktree</th><th>Role</th><th>Head</th><th>Branch</th><th>Path</th></tr></thead>\
           <tbody>{wt_rows}</tbody></table>\
         </div>",
        inv.virtual_lanes.len(),
        inv.physical_worktrees.len(),
        inv.workspaces.len(),
    )
}

fn unified_ui_page_handler(common_dir: std::path::PathBuf, csrf: String) -> PageHandler {
    let inner = local_kinetic_ui_page_handler(common_dir.clone(), csrf);
    Arc::new(move |req: &HttpRequest| {
        if req.method == "GET"
            && (req.path == "/api/v1/kinetic/status" || req.path == "/api/v1/kinetic/lanes")
        {
            let inv = collect_concurrency_inventory(&common_dir);
            let body = serde_json::to_vec_pretty(&serde_json::json!({
                "ok": true,
                "kinetic_enabled": inv.kinetic_enabled,
                "virtual_lanes": inv.virtual_lanes,
                "physical_worktrees": inv.physical_worktrees,
                "workspaces": inv.workspaces,
            }))
            .unwrap_or_else(|_| b"{}".to_vec());
            return Some(HttpResponse {
                status: 200,
                content_type: "application/json; charset=utf-8".into(),
                body,
                www_authenticate: None,
                extra_headers: vec![("Cache-Control".into(), "no-store".into())],
            });
        }

        let mut resp = inner(req)?;
        if req.method == "GET" && resp.status == 200 && req.path == "/api/v1/kinetic/topology" {
            if let Ok(mut val) = serde_json::from_slice::<serde_json::Value>(&resp.body)
                && let Some(obj) = val.as_object_mut()
            {
                let inv = collect_concurrency_inventory(&common_dir);
                if let Ok(v) = serde_json::to_value(&inv.virtual_lanes) {
                    obj.insert("virtual_lanes".into(), v);
                }
                if let Ok(v) = serde_json::to_value(&inv.physical_worktrees) {
                    obj.insert("physical_worktrees".into(), v);
                }
                if let Ok(v) = serde_json::to_value(&inv.workspaces) {
                    obj.insert("unified_workspaces".into(), v);
                }
                if let Ok(bytes) = serde_json::to_vec(&val) {
                    resp.body = bytes;
                }
            }
            return Some(resp);
        }

        if req.method == "GET"
            && resp.status == 200
            && resp.content_type.contains("text/html")
            && matches!(req.path.as_str(), "/agents/topology" | "/graph" | "/stacks")
            && let Ok(html) = String::from_utf8(resp.body.clone())
        {
            let inv = collect_concurrency_inventory(&common_dir);
            let card = render_concurrency_card(&inv);
            if let Some(pos) = html.rfind("</main>") {
                let mut patched = String::with_capacity(html.len() + card.len());
                patched.push_str(&html[..pos]);
                patched.push_str(&card);
                patched.push_str(&html[pos..]);
                resp.body = patched.into_bytes();
            } else if let Some(pos) = html.rfind("</body>") {
                let mut patched = String::with_capacity(html.len() + card.len());
                patched.push_str(&html[..pos]);
                patched.push_str(&card);
                patched.push_str(&html[pos..]);
                resp.body = patched.into_bytes();
            }
        }
        Some(resp)
    })
}

pub fn cmd_ui(args: &[String]) -> CliResult<()> {
    let mut port: u16 = 3930;
    let mut host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mut no_open = false;
    let mut check_only = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--port" | "-p" if i + 1 < args.len() => {
                port = args[i + 1]
                    .parse::<u16>()
                    .map_err(|_| CliError::Usage(format!("invalid port `{}`", args[i + 1])))?;
                i += 2;
            }
            "--host" if i + 1 < args.len() => {
                host = args[i + 1]
                    .parse::<IpAddr>()
                    .map_err(|_| CliError::Usage(format!("invalid host `{}`", args[i + 1])))?;
                i += 2;
            }
            "--no-open" => {
                no_open = true;
                i += 1;
            }
            "--check" => {
                check_only = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "-h" | "--help" => {
                println!(
                    "Usage: arks ui [--port <port>] [--host <ip>] [--no-open] [--check] [--json]\n\n\
                     Launch the embedded single-binary Zero-Node Kinetic Graph browser UI\n\
                     (default http://127.0.0.1:3930/graph; also `arks kinetic ui`).\n\
                     Note: For the terminal interactive git-gui viewer, use `arks gui`."
                );
                return Ok(());
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks ui`"
                )));
            }
        }
    }

    let repo = open_repo()?;
    let git_dir = repo.common_dir().to_path_buf();
    let csrf = generate_local_ui_csrf_token();
    let addr = SocketAddr::new(host, port);

    if check_only {
        let inv = collect_concurrency_inventory(&git_dir);
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "ready": true,
                    "url": format!("http://{addr}/graph"),
                    "topology_url": format!("http://{addr}/agents/topology"),
                    "stacks_url": format!("http://{addr}/stacks"),
                    "status_api_url": format!("http://{addr}/api/v1/kinetic/status"),
                    "repo": git_dir.display().to_string(),
                    "virtual_lanes": inv.virtual_lanes,
                    "physical_worktrees": inv.physical_worktrees,
                    "workspaces": inv.workspaces,
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "arks ui ready (zero-Node embedded strict-CSP graph): http://{addr}/graph (repo={}, lanes={}, worktrees={}, workspaces={})",
                git_dir.display(),
                inv.virtual_lanes.len(),
                inv.physical_worktrees.len(),
                inv.workspaces.len()
            );
        }
        return Ok(());
    }

    let _ = no_open; // Never spawns external browser subprocesses in unattended/headless runs.
    println!("arks Kinetic Graph UI listening at http://{addr}/graph");
    println!("  Swarm Topology: http://{addr}/agents/topology");
    println!("  Stacked PRs:    http://{addr}/stacks");
    println!("  CSRF guard:     active (192-bit per-session token)");

    let opts = ServeHttpOptions {
        pages: Some(unified_ui_page_handler(git_dir.clone(), csrf)),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    serve_http_with_opts(&git_dir, addr, stop, opts).map_err(|e| CliError::Msg(e.to_string()))
}
