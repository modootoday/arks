//! `arks ui`: Single-binary Zero-Node local interactive Kinetic Graph server.
//!
//! Binds strictly to loopback (`127.0.0.1`) by default, enforces a per-process
//! 192-bit CSPRNG CSRF token on every state-mutating request, and serves `/graph`,
//! `/agents/topology`, `/stacks`, and `/api/v1/kinetic/*` without Node.js or CDNs.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.1 (OD-4).

use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_server::{
    ServeHttpOptions, generate_local_ui_csrf_token, local_kinetic_ui_page_handler,
    serve_http_with_opts,
};
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;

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
            _ => i += 1,
        }
    }

    let repo = open_repo()?;
    let git_dir = repo.common_dir().to_path_buf();
    let csrf = generate_local_ui_csrf_token();
    let addr = SocketAddr::new(host, port);

    if check_only {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "ready": true,
                    "url": format!("http://{addr}/graph"),
                    "topology_url": format!("http://{addr}/agents/topology"),
                    "stacks_url": format!("http://{addr}/stacks"),
                    "repo": git_dir.display().to_string()
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "arks ui ready (zero-Node embedded strict-CSP graph): http://{addr}/graph (repo={})",
                git_dir.display()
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
        pages: Some(local_kinetic_ui_page_handler(&git_dir, csrf)),
        ..Default::default()
    };
    let stop = Arc::new(AtomicBool::new(false));
    serve_http_with_opts(&git_dir, addr, stop, opts).map_err(|e| CliError::Msg(e.to_string()))
}
