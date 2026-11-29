//! `arks kinetic enable|status|gc-journal|lease` subcommands.

use crate::cmd::kinetic::{current_wc_oid, default_actor, default_workspace_id, load_view_and_dag};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_kinetic::{KineticStore, is_kinetic_enabled};
use arks_lease::{IntentLeaseStore, intent_change, intent_path};
use std::time::Duration;

pub fn cmd_kinetic(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!(
            "usage: arks kinetic <enable|status|gc-journal|lease> [<args>]\n\n\
             Subcommands:\n\
               enable        Initialize `.git/arks/v2/` Kinetic mode in this repository\n\
               status        Show Kinetic mode status, workspace `@`, heads, and active leases\n\
               gc-journal    Compact K-Journal history (`--retain <N>`, default 64)\n\
               lease         Manage v2 Scoped Intent Leases (`acquire|release|list|check`)"
        );
        return Ok(());
    };
    let rest = &args[1..];
    match sub {
        "enable" => cmd_enable(),
        "status" => cmd_status(rest),
        "gc-journal" => cmd_gc_journal(rest),
        "lease" => cmd_lease(rest),
        other => Err(CliError::Usage(format!(
            "unknown `arks kinetic` subcommand `{other}`"
        ))),
    }
}

fn cmd_enable() -> CliResult<()> {
    let repo = open_repo()?;
    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let report = kstore
        .reconcile_external_git(&repo, default_workspace_id())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    println!(
        "Kinetic mode enabled (common_dir={}, imported_refs={})",
        repo.common_dir().display(),
        report.changed_refs.len()
    );
    Ok(())
}

fn cmd_status(args: &[String]) -> CliResult<()> {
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
    let mut retain: usize = 64;
    let mut i = 0;
    while i < args.len() {
        if args[i] == "--retain" && i + 1 < args.len() {
            retain = args[i + 1]
                .parse()
                .map_err(|_| CliError::Usage("invalid --retain value".into()))?;
            i += 2;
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
    println!(
        "K-Journal GC complete: retained_ops={} pruned_ops={} pruned_views={}",
        rep.retained_ops, rep.pruned_ops, rep.pruned_views
    );
    Ok(())
}

fn cmd_lease(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(CliError::Usage(
            "usage: arks kinetic lease <acquire|release|list|check> ...".into(),
        ));
    };
    let rest = &args[1..];
    let repo = open_repo()?;
    let mut store =
        IntentLeaseStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;

    match sub {
        "acquire" => {
            let mut path_arg: Option<String> = None;
            let mut change_arg: Option<String> = None;
            let mut holder = default_actor();
            let mut ttl_secs: u64 = 300;
            let mut summary = String::new();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--path" if i + 1 < rest.len() => {
                        path_arg = Some(rest[i + 1].clone());
                        i += 2;
                    }
                    "--change" if i + 1 < rest.len() => {
                        change_arg = Some(rest[i + 1].clone());
                        i += 2;
                    }
                    "--holder" if i + 1 < rest.len() => {
                        holder = rest[i + 1].clone();
                        i += 2;
                    }
                    "--ttl" if i + 1 < rest.len() => {
                        ttl_secs = rest[i + 1]
                            .parse()
                            .map_err(|_| CliError::Usage("invalid --ttl seconds".into()))?;
                        i += 2;
                    }
                    "--intent" if i + 1 < rest.len() => {
                        summary = rest[i + 1].clone();
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            let kstore =
                KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
            let (heads, mut view) = kstore
                .journal()
                .current_view()
                .map_err(|e| CliError::Msg(e.to_string()))?;
            let next_epoch = view.lease_epoch.saturating_add(1);
            let rec = if let Some(p) = path_arg {
                store
                    .acquire_path(
                        &p,
                        &holder,
                        default_workspace_id(),
                        next_epoch,
                        Duration::from_secs(ttl_secs),
                        summary,
                    )
                    .map_err(|e| CliError::Msg(e.to_string()))?
            } else if let Some(c) = change_arg {
                store
                    .acquire_change(
                        &c,
                        &holder,
                        default_workspace_id(),
                        next_epoch,
                        Duration::from_secs(ttl_secs),
                        summary,
                    )
                    .map_err(|e| CliError::Msg(e.to_string()))?
            } else {
                return Err(CliError::Usage(
                    "specify `--path <prefix>` or `--change <uid>`".into(),
                ));
            };
            store.save().map_err(|e| CliError::Msg(e.to_string()))?;
            view.lease_epoch = next_epoch;
            let _ = kstore.journal().commit_op(
                heads,
                &view,
                &holder,
                default_workspace_id(),
                vec!["arks".into(), "kinetic".into(), "lease".into()],
                format!("acquire intent lease {}", rec.resource_id),
            );
            println!(
                "Granted intent lease {} to {} (epoch={})",
                rec.resource_id, rec.holder, rec.journal_epoch
            );
            Ok(())
        }
        "release" => {
            let mut resource: Option<String> = None;
            let mut holder = default_actor();
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--path" if i + 1 < rest.len() => {
                        resource = Some(intent_path(&rest[i + 1]));
                        i += 2;
                    }
                    "--change" if i + 1 < rest.len() => {
                        resource = Some(intent_change(&rest[i + 1]));
                        i += 2;
                    }
                    "--holder" if i + 1 < rest.len() => {
                        holder = rest[i + 1].clone();
                        i += 2;
                    }
                    s if !s.starts_with('-') && resource.is_none() => {
                        resource = Some(s.to_string());
                        i += 1;
                    }
                    _ => i += 1,
                }
            }
            let res_id = resource.ok_or_else(|| {
                CliError::Usage(
                    "specify `--path <prefix>`, `--change <uid>`, or resource id".into(),
                )
            })?;
            store
                .release(&res_id, &holder)
                .map_err(|e| CliError::Msg(e.to_string()))?;
            store.save().map_err(|e| CliError::Msg(e.to_string()))?;
            println!("Released intent lease {res_id}");
            Ok(())
        }
        "list" => {
            let json_out = rest.iter().any(|a| a == "--json");
            let active = store.list_active();
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&active)
                        .map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else if active.is_empty() {
                println!("No active intent leases.");
            } else {
                for r in active {
                    println!(
                        "{}\tholder={}\tepoch={}\t{}",
                        r.resource_id, r.holder, r.journal_epoch, r.intent_summary
                    );
                }
            }
            Ok(())
        }
        "check" => {
            let mut holder = default_actor();
            let mut paths = Vec::new();
            let mut change: Option<String> = None;
            let mut i = 0;
            while i < rest.len() {
                match rest[i].as_str() {
                    "--holder" if i + 1 < rest.len() => {
                        holder = rest[i + 1].clone();
                        i += 2;
                    }
                    "--path" if i + 1 < rest.len() => {
                        paths.push(rest[i + 1].clone());
                        i += 2;
                    }
                    "--change" if i + 1 < rest.len() => {
                        change = Some(rest[i + 1].clone());
                        i += 2;
                    }
                    _ => i += 1,
                }
            }
            store
                .check_conflicts_at(&holder, &paths, change.as_deref(), arks_lease::now_ms())
                .map_err(|e| CliError::Msg(e.to_string()))?;
            println!("OK: no conflicting intent leases");
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "unknown `arks kinetic lease` subcommand `{other}`"
        ))),
    }
}
