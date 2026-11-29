//! `arks sl`: Concise Kinetic Smartlog renderer (supports `-r <revset>`, `--all`, `--json`, `--at-op`).

use crate::cmd::kinetic::{
    build_revset_ctx, commit_subject, current_wc_oid, load_view_and_dag, open_kinetic_and_sync,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{Visibility, verified_commit_and_change_sets};
use arks_object::Commit;
use arks_revset::evaluate;
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};

#[derive(Debug, Serialize)]
struct SmartlogRow {
    commit_oid: String,
    short_oid: String,
    change_uid: String,
    short_change_uid: String,
    is_working_copy: bool,
    is_trunk: bool,
    has_conflicts: bool,
    is_verified: bool,
    is_leased: bool,
    bookmarks: Vec<String>,
    parents: Vec<String>,
    subject: String,
}

pub fn cmd_sl(args: &[String]) -> CliResult<()> {
    let mut revset_arg: Option<String> = None;
    let mut show_all = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-r" | "--revset" if i + 1 < args.len() => {
                revset_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--all" => {
                show_all = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let (repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);

    let default_expr = if show_all {
        "all()"
    } else {
        "trunk() | mutable() | @"
    };
    let expr = revset_arg.as_deref().unwrap_or(default_expr);
    let oids = evaluate(expr, &ctx).map_err(|e| CliError::Msg(e.to_string()))?;

    let trunk_set: BTreeSet<String> = evaluate("trunk()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    let wc_hex = current_wc_oid(&view).map(|o| o.to_hex());
    let (v_commits, v_changes) =
        verified_commit_and_change_sets(kstore.common_dir()).unwrap_or_default();

    // Map commit OID -> bookmark/branch names.
    let mut bookmarks_by_oid: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for (rname, state) in &view.refs {
        if let Some(short) = rname.strip_prefix("refs/heads/") {
            for t in state.targets() {
                bookmarks_by_oid
                    .entry(t.to_string())
                    .or_default()
                    .push(short.to_string());
            }
        }
    }

    let mut rows = Vec::with_capacity(oids.len());
    for oid in &oids {
        let hex = oid.to_hex();
        let env = kstore
            .get_or_synth_envelope(&repo, oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let uid = env.change_uid.to_base32();
        let raw = repo.get_object(oid)?;
        let commit = Commit::decode(&raw.payload)?;
        let is_wc = wc_hex.as_deref() == Some(hex.as_str());
        let is_trunk = trunk_set.contains(&hex) || env.visibility == Visibility::Public;
        let is_verified = v_commits.contains(&hex) || v_changes.contains(&uid);
        let is_leased = ctx.active_leased_changes.contains(&uid);
        let bookmarks = bookmarks_by_oid.remove(&hex).unwrap_or_default();
        rows.push(SmartlogRow {
            short_oid: hex[..8.min(hex.len())].to_string(),
            commit_oid: hex,
            short_change_uid: format!("k-{}", &uid[..8.min(uid.len())]),
            change_uid: uid,
            is_working_copy: is_wc,
            is_trunk,
            has_conflicts: env.has_conflicts(),
            is_verified,
            is_leased,
            bookmarks,
            parents: commit.parents.iter().map(|p| p.to_hex()).collect(),
            subject: commit_subject(&commit.message),
        });
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&rows).map_err(|e| CliError::Msg(e.to_string()))?
        );
        return Ok(());
    }

    if rows.is_empty() {
        println!("(empty smartlog — create a draft with `arks draft` or commit)");
        return Ok(());
    }

    for (idx, row) in rows.iter().enumerate() {
        let glyph = if row.is_working_copy {
            "@"
        } else if row.is_trunk {
            "◆"
        } else {
            "○"
        };
        let mut badges = Vec::new();
        for b in &row.bookmarks {
            badges.push(format!("[{b}]"));
        }
        if row.has_conflicts {
            badges.push("[CONFLICT]".to_string());
        }
        if row.is_verified {
            badges.push("[VERIFIED]".to_string());
        }
        if row.is_leased {
            badges.push("[LEASED]".to_string());
        }
        let badge_str = if badges.is_empty() {
            String::new()
        } else {
            format!(" {}", badges.join(" "))
        };
        println!(
            "{glyph}  {} {}{} {}",
            row.short_change_uid, row.short_oid, badge_str, row.subject
        );
        if idx + 1 < rows.len() {
            println!("│");
        }
    }
    Ok(())
}
