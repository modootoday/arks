//! `arks conflict list [--json]` and `arks conflict inspect [<rev>] [--json]`:
//! structured algebraic conflict handoff for humans and conflict-resolver agents.

use crate::cmd::kinetic::{
    build_revset_ctx, load_view_and_dag, open_kinetic_and_sync, resolve_single_rev,
};
use crate::error::{CliError, CliResult};
use arks_revset::evaluate;
use serde::Serialize;

#[derive(Debug, Serialize)]
struct ConflictListItem {
    commit_oid: String,
    change_uid: String,
    conflict_id: String,
    conflicted_paths: Vec<String>,
}

pub fn cmd_conflict(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("usage: arks conflict <list|inspect> [<rev>] [--json]");
        return Ok(());
    };
    let rest = &args[1..];
    match sub {
        "list" => cmd_conflict_list(rest),
        "inspect" => cmd_conflict_inspect(rest),
        other => Err(CliError::Usage(format!(
            "unknown `arks conflict` subcommand `{other}`"
        ))),
    }
}

fn cmd_conflict_list(args: &[String]) -> CliResult<()> {
    let json_out = args.iter().any(|a| a == "--json");
    let (repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let oids = evaluate("conflicts()", &ctx).map_err(|e| CliError::Msg(e.to_string()))?;

    let mut items = Vec::new();
    for oid in oids {
        if let Some(env) = kstore
            .get_envelope(&oid)
            .map_err(|e| CliError::Msg(e.to_string()))?
        {
            if let Some(cid) = env.conflict_ref {
                let manifest = kstore
                    .get_conflict_manifest(&cid)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
                items.push(ConflictListItem {
                    commit_oid: oid.to_hex(),
                    change_uid: env.change_uid.to_base32(),
                    conflict_id: cid,
                    conflicted_paths: manifest.paths.into_iter().map(|p| p.path).collect(),
                });
            }
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&items).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if items.is_empty() {
        println!("No unresolved conflicts.");
    } else {
        for it in items {
            println!(
                "k-{} ({}): {} path(s): {}",
                &it.change_uid[..8.min(it.change_uid.len())],
                &it.commit_oid[..8.min(it.commit_oid.len())],
                it.conflicted_paths.len(),
                it.conflicted_paths.join(", ")
            );
        }
    }
    Ok(())
}

fn cmd_conflict_inspect(args: &[String]) -> CliResult<()> {
    let json_out = args.iter().any(|a| a == "--json");
    let rev_expr = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str)
        .unwrap_or("@");

    let (repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;
    let oid = resolve_single_rev(rev_expr, &repo, &kstore, &dag, &view)?;
    let env = kstore
        .get_or_synth_envelope(&repo, &oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let Some(cid) = env.conflict_ref else {
        if json_out {
            println!(
                "{}",
                serde_json::json!({
                    "commit_oid": oid.to_hex(),
                    "change_uid": env.change_uid.to_base32(),
                    "has_conflicts": false,
                    "paths": []
                })
            );
        } else {
            println!(
                "Revision {} has no unresolved conflicts.",
                &oid.to_hex()[..8]
            );
        }
        return Ok(());
    };
    let manifest = kstore
        .get_conflict_manifest(&cid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "commit_oid": oid.to_hex(),
                "change_uid": env.change_uid.to_base32(),
                "has_conflicts": true,
                "conflict_id": cid,
                "manifest": manifest,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Conflicts in k-{} ({}) [manifest={}]:",
            &env.change_uid.to_base32()[..8],
            &oid.to_hex()[..8],
            &cid[..12.min(cid.len())]
        );
        for p in &manifest.paths {
            println!(
                "  - {} [{}] (adds={}, removes={})",
                p.path,
                p.kind,
                p.expr.adds.len(),
                p.expr.removes.len()
            );
        }
    }
    Ok(())
}
