//! `arks undo [N] [--preview|-i] [--json]`, `arks redo [--json]`, and `arks op log|restore|revert [--json]`.

use crate::cmd::kinetic::{
    current_wc_oid, default_actor, default_workspace_id, emit_kinetic_disabled_notice,
    materialize_commit_to_worktree, open_kinetic_and_sync, open_kinetic_if_enabled,
    wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use std::io::{self, Write};

const OP_HELP: &str = "\
Usage: arks op <log|restore|revert> [<args>]

Inspect or travel through immutable K-Journal operation history (also `arks kinetic op`).

Subcommands:
  log     [-n|--limit <N>] [--json]        Show recent K-Journal operations
  restore <op-id-prefix> [--json]          Restore repository state to a historical operation
  revert  <op-id-prefix> [--json]          Revert the effect of a specific operation";

pub fn cmd_undo(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks undo [<N>] [--preview] [-i|--interactive] [--json]\n\n\
             Atomically undo the last N K-Journal operations (default: 1; also `arks kinetic undo`)."
        );
        return Ok(());
    }
    let mut steps: usize = 1;
    let mut preview = false;
    let mut interactive = false;
    let mut json_out = false;

    for a in args {
        match a.as_str() {
            "--preview" => preview = true,
            "-i" | "--interactive" => interactive = true,
            "--json" => json_out = true,
            s if !s.starts_with('-') => {
                steps = s
                    .parse()
                    .map_err(|_| CliError::Usage(format!("invalid undo step count `{s}`")))?;
            }
            _ => {}
        }
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (_, cur_view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = current_wc_oid(&cur_view);

    let p = kstore
        .journal()
        .preview_undo(steps)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if preview || interactive {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&p).map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Undo preview ({steps} step(s)): target op {} ({})",
                &p.target_op_id[..12.min(p.target_op_id.len())],
                p.target_description
            );
            println!("  refs changed:   {}", p.refs_changed.len());
            println!("  heads added:    {}", p.heads_added.len());
            println!("  heads removed:  {}", p.heads_removed.len());
            for (rname, _, _) in &p.refs_changed {
                println!("    ~ ref {rname}");
            }
            for h in &p.heads_added {
                println!("    + head {}", &h[..8.min(h.len())]);
            }
            for h in &p.heads_removed {
                println!("    - head {}", &h[..8.min(h.len())]);
            }
        }
        if preview {
            return Ok(());
        }
        print!("Apply undo? [y/N]: ");
        let _ = io::stdout().flush();
        let mut line = String::new();
        let _ = io::stdin().read_line(&mut line);
        if !matches!(line.trim().to_ascii_lowercase().as_str(), "y" | "yes") {
            println!("Aborted.");
            return Ok(());
        }
    }

    let (op, restored_view) = kstore
        .journal()
        .undo(steps, default_actor(), default_workspace_id())
        .map_err(|e| CliError::Msg(e.to_string()))?;

    sync_git_refs_and_worktree(&mut repo, &restored_view, prev_wc.as_ref())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "steps": steps,
                "op_id": op.op_id,
                "target_op_id": p.target_op_id,
                "working_copy_oid": current_wc_oid(&restored_view).map(|o| o.to_hex())
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Undid {steps} operation(s) -> op {}",
            &op.op_id[..12.min(op.op_id.len())]
        );
    }
    Ok(())
}

pub fn cmd_redo(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks redo [--json]\n\n\
             Redo the most recent undo operation in the K-Journal (also `arks kinetic redo`)."
        );
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (_, cur_view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = current_wc_oid(&cur_view);
    let log = kstore
        .journal()
        .op_log(2)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let Some(latest) = log.first() else {
        return Err(CliError::Msg("nothing to redo".into()));
    };
    if !latest.description.starts_with("undo") && !latest.command.iter().any(|a| a == "undo") {
        return Err(CliError::Msg(
            "latest operation is not an `undo`; use `arks op restore <op>` instead".into(),
        ));
    }
    let (op, restored_view) = kstore
        .journal()
        .undo(1, default_actor(), default_workspace_id())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    sync_git_refs_and_worktree(&mut repo, &restored_view, prev_wc.as_ref())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "op_id": op.op_id,
                "working_copy_oid": current_wc_oid(&restored_view).map(|o| o.to_hex())
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Redid operation -> op {}",
            &op.op_id[..12.min(op.op_id.len())]
        );
    }
    Ok(())
}

pub fn cmd_op(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{OP_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{OP_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "log" => cmd_op_log(rest),
        "restore" => cmd_op_restore(rest),
        "revert" => cmd_op_revert(rest),
        other => Err(CliError::Usage(format!(
            "unknown `arks op` subcommand `{other}` (expected log|restore|revert)"
        ))),
    }
}

fn cmd_op_log(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks op log [-n|--limit <N>] [--json]");
        return Ok(());
    }
    let mut limit: usize = 30;
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-n" | "--limit" if i + 1 < args.len() => {
                limit = args[i + 1]
                    .parse()
                    .map_err(|_| CliError::Usage("invalid -n limit".into()))?;
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    let Some((_repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("op log", json_out);
    };
    let ops = kstore
        .journal()
        .op_log(limit)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&ops).map_err(|e| CliError::Msg(e.to_string()))?
        );
        return Ok(());
    }
    if ops.is_empty() {
        println!("(no operations recorded yet)");
        return Ok(());
    }
    for (idx, op) in ops.iter().enumerate() {
        let marker = if idx == 0 { "@" } else { "○" };
        println!(
            "{marker} {} [{}@{}] {}",
            &op.op_id[..12.min(op.op_id.len())],
            op.actor,
            op.workspace_id,
            op.description
        );
    }
    Ok(())
}

fn cmd_op_restore(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks op restore <op-id-prefix> [--json]");
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        return Err(CliError::Usage(
            "usage: arks op restore <op-id-prefix> [--json]".into(),
        ));
    };
    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (_, cur_view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = current_wc_oid(&cur_view);

    let (op, restored_view) = kstore
        .journal()
        .restore_op(target, default_actor(), default_workspace_id())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    sync_git_refs_and_worktree(&mut repo, &restored_view, prev_wc.as_ref())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "restored_target": target,
                "op_id": op.op_id,
                "working_copy_oid": current_wc_oid(&restored_view).map(|o| o.to_hex())
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Restored repository to op {} -> new op {}",
            target,
            &op.op_id[..12.min(op.op_id.len())]
        );
    }
    Ok(())
}

fn cmd_op_revert(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks op revert <op-id-prefix> [--json]");
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let Some(target) = args.iter().find(|a| !a.starts_with('-')) else {
        return Err(CliError::Usage(
            "usage: arks op revert <op-id-prefix> [--json]".into(),
        ));
    };
    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (_, cur_view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let prev_wc = current_wc_oid(&cur_view);

    let (op, reverted_view) = kstore
        .journal()
        .revert_op(target, default_actor(), default_workspace_id())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    sync_git_refs_and_worktree(&mut repo, &reverted_view, prev_wc.as_ref())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "reverted_target": target,
                "op_id": op.op_id,
                "working_copy_oid": current_wc_oid(&reverted_view).map(|o| o.to_hex())
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Reverted op {} -> new op {}",
            target,
            &op.op_id[..12.min(op.op_id.len())]
        );
    }
    Ok(())
}

fn sync_git_refs_and_worktree(
    repo: &mut arks_repo::Repository,
    target_view: &arks_kinetic::RepoView,
    prev_wc: Option<&Oid>,
) -> CliResult<()> {
    for (ref_name, state) in &target_view.refs {
        if !(ref_name.starts_with("refs/heads/") || ref_name.starts_with("refs/tags/")) {
            continue;
        }
        if let arks_kinetic::RefState::Resolved(hex) = state {
            if let Ok(oid) = Oid::from_hex(hex) {
                let _ = repo.refs_mut().update(ref_name, &oid, None);
            }
        }
    }
    if let Some(new_wc) = current_wc_oid(target_view) {
        materialize_commit_to_worktree(repo, &new_wc, prev_wc)?;
    }
    Ok(())
}
