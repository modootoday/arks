//! `arks kinetic` — canonical Kinetic VCS v2.0 umbrella namespace.
//!
//! Owns lifecycle & maintenance (`enable`, `status`, `gc-journal`), forwards `lease`
//! to unified `arks lease`, and transparently forwards all Kinetic workflow and
//! multi-agent verbs (`sl`, `draft`, `amend`, `absorb`, `undo`, `workspace`/`ws`,
//! `sandbox`, `swarm`, `stack`, `ui`, `compose`, `converge`, `fabric`, …).

use crate::cmd::kinetic::{
    current_wc_oid, default_workspace_id, load_view_and_dag, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use crate::factory::core::{CommandContext, cli_result_to_exit};
use crate::factory::help_render;
use crate::util::open_repo;
use arks_kinetic::{KineticStore, is_kinetic_enabled};
use arks_lease::IntentLeaseStore;
use std::process::ExitCode;

pub fn cmd_kinetic(ctx: &CommandContext<'_>, args: &[String]) -> ExitCode {
    let Some(sub) = args.first().map(String::as_str) else {
        help_render::print_kinetic_help(ctx.registry);
        return ExitCode::SUCCESS;
    };
    if matches!(sub, "-h" | "--help" | "help") {
        if sub == "help" {
            if let Some(target) = args.get(1).map(String::as_str) {
                return dispatch_umbrella(ctx, target, &["--help".to_string()]);
            }
        }
        help_render::print_kinetic_help(ctx.registry);
        return ExitCode::SUCCESS;
    }
    dispatch_umbrella(ctx, sub, &args[1..])
}

fn dispatch_umbrella(ctx: &CommandContext<'_>, sub: &str, rest: &[String]) -> ExitCode {
    match sub {
        "enable" => cli_result_to_exit(cmd_enable(rest)),
        "status" => cli_result_to_exit(cmd_status(rest)),
        "gc-journal" => cli_result_to_exit(cmd_gc_journal(rest)),
        other => {
            if let Some(cmd) = ctx.registry.resolve_umbrella(other) {
                let child = ctx.child(other, true);
                return cmd.execute(&child, rest);
            }
            cli_result_to_exit(Err(CliError::Usage(format!(
                "unknown `arks kinetic` subcommand `{other}` (run `arks kinetic --help` to list all v2.0 commands)"
            ))))
        }
    }
}

fn cmd_enable(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic enable [--json]\n\n\
             Initialize `.git/arks/v2/` Kinetic mode in the current Git repository without altering `.git/objects`."
        );
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let repo = open_repo()?;
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let report = kstore
        .reconcile_external_git(&repo, default_workspace_id())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "enabled": true,
                "common_dir": repo.common_dir().display().to_string(),
                "imported_refs": report.changed_refs.len()
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Kinetic mode enabled (common_dir={}, imported_refs={})",
            repo.common_dir().display(),
            report.changed_refs.len()
        );
    }
    Ok(())
}

fn cmd_status(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic status [--json]\n\n\
             Show Kinetic mode status, working copy `@`, journal heads, K-DAG size, and active leases."
        );
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let repo = open_repo()?;
    let enabled = is_kinetic_enabled(repo.common_dir());
    if !enabled {
        if json_out {
            println!("{}", serde_json::json!({ "enabled": false }));
        } else {
            println!("Kinetic mode: disabled (run `arks kinetic enable` to opt in)");
        }
        return Ok(());
    }
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let (heads, view, dag) = load_view_and_dag(&repo, &kstore)?;
    let wc = current_wc_oid(&view).map(|o| o.to_hex());
    let leases = IntentLeaseStore::open(repo.common_dir())
        .map(|s| s.list_active())
        .unwrap_or_default();
    let divergent = view.divergent_changes().len();
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "enabled": true,
                "working_copy_oid": wc,
                "journal_heads": heads,
                "dag_nodes": dag.len(),
                "lease_epoch": view.lease_epoch,
                "active_intent_leases": leases.len(),
                "divergent_changes": divergent,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Kinetic mode: enabled");
        println!("Working copy (@): {}", wc.as_deref().unwrap_or("(unborn)"));
        println!("Journal heads: {}", heads.len());
        println!("Indexed commits (K-DAG): {}", dag.len());
        println!("Lease epoch: {}", view.lease_epoch);
        println!("Active intent leases: {}", leases.len());
        println!("Divergent changes: {divergent}");
    }
    Ok(())
}

fn cmd_gc_journal(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks kinetic gc-journal [--retain <N>] [--json]\n\n\
             Compact old K-Journal operation records and views while retaining the most recent N operations (default: 64)."
        );
        return Ok(());
    }
    let mut retain: usize = 64;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--retain" && i + 1 < args.len() {
            retain = args[i + 1]
                .parse()
                .map_err(|_| CliError::Usage("invalid --retain value".into()))?;
            i += 2;
        } else if args[i] == "--json" {
            json_out = true;
            i += 1;
        } else {
            i += 1;
        }
    }
    let repo = open_repo()?;
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let rep = kstore
        .journal()
        .gc_journal(retain)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "retain": retain,
                "retained_ops": rep.retained_ops,
                "pruned_ops": rep.pruned_ops,
                "pruned_views": rep.pruned_views
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "K-Journal GC complete: retained_ops={} pruned_ops={} pruned_views={}",
            rep.retained_ops, rep.pruned_ops, rep.pruned_views
        );
    }
    Ok(())
}
