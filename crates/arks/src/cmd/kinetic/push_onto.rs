//! `arks push --onto <branch>`: Server-side atomic in-memory `K-Merge` push-rebase.
//!
//! Strictly dispatched under `Personality::Arks` when `--onto` is supplied (`git push`
//! under `ARKS_PERSONALITY=git` remains 100% stock-Git compatible).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.3.

use crate::cmd::kinetic::{
    current_wc_oid, default_actor, load_view_and_dag, open_kinetic_and_sync, resolve_single_rev,
};
use crate::error::{CliError, CliResult};
use arks_object::Commit;
use arks_oid::Oid;
use arks_remote::{PushOntoClientRequest, build_pack_for_commits, encode_pack_b64, push_onto_http};
use arks_repo::Repository;

pub(crate) fn resolve_remote_url(
    repo: &Repository,
    remote_arg: Option<&str>,
) -> CliResult<(Option<String>, String)> {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let chosen = remote_arg
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .unwrap_or("origin");
    if chosen.starts_with("http://") || chosen.starts_with("https://") {
        return Ok((None, chosen.to_string()));
    }
    if let Some(url) = cfg.get(&format!("remote.{chosen}.url")) {
        return Ok((Some(chosen.to_string()), url));
    }
    Err(CliError::Msg(format!(
        "remote `{chosen}` not configured; pass an http(s) URL or configure `remote.{chosen}.url`"
    )))
}

pub(crate) fn auth_header_from_token(token: Option<&str>) -> Option<String> {
    let tok = token
        .map(String::from)
        .or_else(|| std::env::var("ARKS_HUB_TOKEN").ok())
        .or_else(|| std::env::var("ARKS_TOKEN").ok())?;
    let trimmed = tok.trim();
    if trimmed.is_empty() {
        None
    } else if trimmed.starts_with("Bearer ") || trimmed.starts_with("Basic ") {
        Some(trimmed.to_string())
    } else {
        Some(format!("Bearer {trimmed}"))
    }
}

/// Collect linear commit stack `(old_base, bottom..=tip)` walking first-parent from `tip`.
fn collect_stack_to_base(
    repo: &Repository,
    tip: Oid,
    stop_base: Option<Oid>,
) -> CliResult<(Option<Oid>, Vec<Oid>)> {
    let mut stack_rev = Vec::new();
    let mut cur = tip;
    let mut visited = std::collections::HashSet::new();
    let mut found_base = None;

    while visited.insert(cur) {
        if stop_base == Some(cur) {
            found_base = Some(cur);
            break;
        }
        let raw = repo.get_object(&cur)?;
        let commit = Commit::decode(&raw.payload)?;
        stack_rev.push(cur);
        match commit.parents.first().copied() {
            Some(parent) => {
                if stop_base.is_none() {
                    // Single-commit push when no explicit base or tracking ref is known.
                    found_base = Some(parent);
                    break;
                }
                cur = parent;
            }
            None => {
                found_base = None;
                break;
            }
        }
    }

    stack_rev.reverse();
    Ok((found_base, stack_rev))
}

pub fn cmd_push_onto(args: &[String]) -> CliResult<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: arks push --onto <branch> [<remote-or-url>] [-r|--rev <expr>] [--base <rev>] [--actor <id>] [--token <tok>] [--allow-conflicts] [--json]\n\
             \n\
             Server-side atomic in-memory push-rebase (K-Merge).\n\
             Requires Kinetic mode on the target arks forge/server."
        );
        return Ok(());
    }
    let mut target_branch: Option<String> = None;
    let mut rev_arg: Option<String> = None;
    let mut base_arg: Option<String> = None;
    let mut actor_arg: Option<String> = None;
    let mut token_arg: Option<String> = None;
    let mut allow_conflicts = false;
    let mut json_out = false;
    let mut positional: Vec<String> = Vec::new();

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--onto" && i + 1 < args.len() {
            target_branch = Some(args[i + 1].clone());
            i += 2;
        } else if let Some(v) = a.strip_prefix("--onto=") {
            target_branch = Some(v.to_string());
            i += 1;
        } else if (a == "--rev" || a == "-r") && i + 1 < args.len() {
            rev_arg = Some(args[i + 1].clone());
            i += 2;
        } else if a == "--base" && i + 1 < args.len() {
            base_arg = Some(args[i + 1].clone());
            i += 2;
        } else if a == "--actor" && i + 1 < args.len() {
            actor_arg = Some(args[i + 1].clone());
            i += 2;
        } else if a == "--token" && i + 1 < args.len() {
            token_arg = Some(args[i + 1].clone());
            i += 2;
        } else if a == "--allow-conflicts" {
            allow_conflicts = true;
            i += 1;
        } else if a == "--json" {
            json_out = true;
            i += 1;
        } else if !a.starts_with('-') {
            positional.push(args[i].clone());
            i += 1;
        } else {
            i += 1;
        }
    }

    let target = target_branch.ok_or_else(|| {
        CliError::Usage("`arks push --onto <branch>` requires a target branch name".into())
    })?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (remote_name, remote_url) =
        resolve_remote_url(&repo, positional.first().map(String::as_str))?;
    let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;

    let tip = if let Some(ref expr) = rev_arg {
        resolve_single_rev(expr, &repo, &kstore, &dag, &view)?
    } else if let Some(wc) = current_wc_oid(&view) {
        wc
    } else {
        repo.refs()
            .resolve("HEAD")
            .map_err(|_| CliError::Msg("cannot resolve tip commit (unborn HEAD)".into()))?
    };

    let explicit_base = match base_arg {
        Some(ref b) => Some(resolve_single_rev(b, &repo, &kstore, &dag, &view)?),
        None => {
            let short_target = target.strip_prefix("refs/heads/").unwrap_or(&target);
            remote_name
                .as_deref()
                .and_then(|rn| {
                    repo.refs()
                        .resolve(&format!("refs/remotes/{rn}/{short_target}"))
                        .ok()
                })
                .filter(|b| *b != tip && dag.is_ancestor(&b.to_hex(), &tip.to_hex()))
        }
    };

    let (old_base, stack_oids) = collect_stack_to_base(&repo, tip, explicit_base)?;
    if stack_oids.is_empty() {
        return Err(CliError::Msg(
            "nothing to push: target revision is already at base".into(),
        ));
    }

    // Client-side fail-closed conflict fence prior to network transfer.
    kstore
        .push_fence_check(&stack_oids, allow_conflicts)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let stop_oids: Vec<Oid> = old_base.into_iter().collect();
    let pack = build_pack_for_commits(&repo, &[tip], &stop_oids)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let pack_b64 = encode_pack_b64(&pack);

    let mut envelopes = Vec::with_capacity(stack_oids.len());
    for oid in &stack_oids {
        if let Ok(env) = kstore.get_or_synth_envelope(&repo, oid) {
            envelopes.push(env);
        }
    }

    let actor = actor_arg.unwrap_or_else(default_actor);
    let req = PushOntoClientRequest {
        target_ref: target.clone(),
        old_base_oid: old_base.map(|o| o.to_hex()),
        commit_oids: stack_oids.iter().map(|o| o.to_hex()).collect(),
        pack_b64,
        envelopes,
        actor: Some(actor),
        allow_conflicts,
    };

    let auth = auth_header_from_token(token_arg.as_deref());
    let (status, resp) = push_onto_http(&remote_url, &req, auth.as_deref())
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if status == 200 && resp.ok {
        if let (Some(rn), Some(new_tip_hex)) = (remote_name.as_deref(), resp.new_tip.as_deref()) {
            if let Ok(new_oid) = Oid::from_hex(new_tip_hex) {
                if repo.get_object(&new_oid).is_ok() {
                    let short_target = target.strip_prefix("refs/heads/").unwrap_or(&target);
                    let _ = repo.refs_mut().update(
                        &format!("refs/remotes/{rn}/{short_target}"),
                        &new_oid,
                        None,
                    );
                }
            }
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&resp).map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            let new_tip = resp.new_tip.as_deref().unwrap_or("unknown");
            let mode = if resp.rebased {
                "server-rebased"
            } else {
                "fast-forward"
            };
            println!(
                "Landed {} commit(s) onto {} ({mode}) -> {}",
                resp.rewritten.len(),
                resp.target_ref,
                &new_tip[..12.min(new_tip.len())]
            );
        }
        return Ok(());
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).map_err(|e| CliError::Msg(e.to_string()))?
        );
    }
    let detail = resp
        .message
        .unwrap_or_else(|| format!("push --onto failed with HTTP {status}"));
    if !resp.conflicts.is_empty() {
        let paths: Vec<&str> = resp.conflicts.iter().map(|c| c.path.as_str()).collect();
        return Err(CliError::Msg(format!(
            "{detail} (conflicted paths: {})",
            paths.join(", ")
        )));
    }
    Err(CliError::Msg(detail))
}
