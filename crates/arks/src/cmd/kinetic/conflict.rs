//! `arks conflict list [--json]`, `arks conflict inspect [<rev>] [--json]`, and
//! `arks conflict resolve [<rev>] [--ours|--theirs] [--message <msg>] [--json]`:
//! structured algebraic conflict handoff and resolution for humans and agents.

use crate::cmd::kinetic::{
    build_revset_ctx, colocated, default_actor, default_signature, emit_kinetic_disabled_notice,
    flatten_tree_local, load_view_and_dag, materialize_commit_to_worktree, open_kinetic_and_sync,
    open_kinetic_if_enabled, resolve_single_rev, set_workspace_head, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, work_tree};
use arks_kinetic::{
    KineticCommitSpec, MutationCause, MutationEdge, ResolverRegistry, is_kinetic_enabled,
    write_flat_tree,
};
use arks_object::{Commit, ObjectKind, RawObject, TreeMode};
use arks_oid::Oid;
use arks_revset::evaluate;
use arks_store::ObjectStore;
use serde::Serialize;
use std::collections::BTreeSet;
use std::fs;

#[derive(Debug, Serialize)]
struct ConflictListItem {
    commit_oid: String,
    change_uid: String,
    conflict_id: String,
    conflicted_paths: Vec<String>,
}

const CONFLICT_HELP: &str = "\
Usage: arks conflict <list|inspect|resolve> [<rev>] [options]

Inspect or resolve non-blocking algebraic conflict manifests stored under `.git/arks/kinetic/conflicts/`
and inspect classic Git unmerged index entries (also `arks kinetic conflict`).

Subcommands:
  list                                                      List unresolved Kinetic and classic index conflicts (`--json`)
  inspect [<rev>] [--json]                                  Inspect conflicted paths and sides for `<rev>` (default `@`)
  resolve [<rev>] [--ours|--theirs] [-m <msg>] [--json]     Resolve conflicts and propagate across descendants";

pub fn cmd_conflict(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{CONFLICT_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{CONFLICT_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "list" => cmd_conflict_list(rest),
        "inspect" => cmd_conflict_inspect(rest),
        "resolve" => cmd_conflict_resolve(rest),
        other => Err(CliError::Usage(format!(
            "unknown `arks conflict` subcommand `{other}` (expected list|inspect|resolve)"
        ))),
    }
}

fn cmd_conflict_list(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks conflict list [--json]");
        return Ok(());
    }
    crate::cmd::kinetic::reject_undeclared_args("conflict list", args, &["--json"], 0)?;
    let json_out = args.iter().any(|a| a == "--json");
    let pre_repo = open_repo()?;
    let classic_paths = colocated::list_classic_unmerged_paths(&pre_repo);
    let enabled = is_kinetic_enabled(pre_repo.common_dir());
    drop(pre_repo);

    if !enabled {
        if classic_paths.is_empty() {
            return emit_kinetic_disabled_notice("conflict list", json_out);
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "kinetic_enabled": false,
                    "kinetic_conflicts": [],
                    "classic_index_conflicts": classic_paths,
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "Classic Git index conflicts ({} path(s)): {}",
                classic_paths.len(),
                classic_paths.join(", ")
            );
        }
        return Ok(());
    }

    let Some((repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("conflict list", json_out);
    };
    let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let oids = evaluate("conflicts()", &ctx).map_err(|e| CliError::Msg(e.to_string()))?;
    let lane_items = lane_conflict_items(&repo);

    let mut items = Vec::new();
    for oid in oids {
        if let Some(env) = kstore
            .get_envelope(&oid)
            .map_err(|e| CliError::Msg(e.to_string()))?
            && let Some(cid) = env.conflict_ref
        {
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

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "kinetic_enabled": true,
                "kinetic_conflicts": items,
                "lane_conflicts": lane_items,
                "classic_index_conflicts": classic_paths,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if items.is_empty() && classic_paths.is_empty() && lane_items.is_empty() {
        println!("No unresolved conflicts.");
    } else {
        for it in &lane_items {
            let paths: Vec<&str> = it.paths.iter().map(|p| p.path.as_str()).collect();
            println!(
                "lane {} (applied onto {}): {} path(s): {}",
                it.lane,
                &it.onto_commit_oid[..8.min(it.onto_commit_oid.len())],
                paths.len(),
                paths.join(", ")
            );
        }
        for it in &items {
            println!(
                "k-{} ({}): {} path(s): {}",
                &it.change_uid[..8.min(it.change_uid.len())],
                &it.commit_oid[..8.min(it.commit_oid.len())],
                it.conflicted_paths.len(),
                it.conflicted_paths.join(", ")
            );
        }
        if !classic_paths.is_empty() {
            println!(
                "Classic Git index conflicts ({} path(s)): {}",
                classic_paths.len(),
                classic_paths.join(", ")
            );
        }
    }
    Ok(())
}

fn cmd_conflict_inspect(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!("Usage: arks conflict inspect [<rev>] [--json]");
        return Ok(());
    }
    let json_out = args.iter().any(|a| a == "--json");
    let rev_expr = args
        .iter()
        .find(|a| !a.starts_with('-'))
        .map(String::as_str)
        .unwrap_or("@");

    let Some((repo, kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("conflict inspect", json_out);
    };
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

#[derive(Clone, Copy, PartialEq, Eq)]
enum ResolveSide {
    Worktree,
    Ours,
    Theirs,
}

/// A lane applied with conflicts in this worktree (#982).
#[derive(Debug, Serialize)]
struct LaneConflictItem {
    lane: String,
    worktree: String,
    manifest_id: String,
    onto_commit_oid: String,
    paths: Vec<arks_kinetic::LaneApplyConflictPath>,
}

fn lane_conflict_items(repo: &arks_repo::Repository) -> Vec<LaneConflictItem> {
    let cur_wt = arks_kinetic::worktree_id_for_repo(repo);
    arks_kinetic::list_lanes(repo.common_dir())
        .unwrap_or_default()
        .into_iter()
        .filter(|l| l.is_applied_in(&cur_wt))
        .filter_map(|l| {
            let rec = l.apply_conflict?;
            Some(LaneConflictItem {
                lane: l.name,
                worktree: cur_wt.clone(),
                manifest_id: rec.manifest_id,
                onto_commit_oid: rec.onto_commit_oid,
                paths: rec.paths,
            })
        })
        .collect()
}

/// `arks conflict resolve --lane <lane>`: finish the apply conflict of `lane`
/// with `side` (`None` = the work tree as it is) (#982).
fn resolve_lane_conflict(
    lane: &str,
    side: Option<arks_kinetic::lanes::apply_conflict::LaneConflictSide>,
    message: Option<String>,
    json_out: bool,
) -> CliResult<()> {
    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let wt = work_tree(&repo)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    // As for a revision: a custom message goes through the `commit-msg` hook.
    let message = match message {
        Some(custom) => Some(colocated::run_commit_msg_hook(&repo, &custom)?),
        None => None,
    };
    let message = message.unwrap_or_else(|| {
        let into =
            crate::cmd::shared::current_branch_name(&repo).unwrap_or_else(|_| "HEAD".to_string());
        format!("Merge lane '{lane}' into {into}\n")
    });
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let author = crate::cmd::kinetic::default_author_signature(&repo);
    let committer = default_signature(&repo);
    let outcome = arks_kinetic::lanes::apply_conflict::finish_apply_conflict(
        &mut repo,
        &kstore,
        &wt,
        lane,
        &message,
        side,
        author,
        committer,
        emit_trailer,
        &default_actor(),
        &ws_id,
        Some(&crate::cmd::kinetic::lane::lane_checkin_converter),
        Some(&crate::cmd::kinetic::lane::lane_commit_signer),
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;
    crate::cmd::kinetic::lane::print_apply_conflict_finish(&outcome, json_out)
}

fn cmd_conflict_resolve(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks conflict resolve [<rev> | --lane <lane>] [--ours|--theirs] [-m|--message <msg>] [--json]\n\n\
             Resolve conflicts in `<rev>` (default `@`) from the working tree or a chosen side,\n\
             record a clean commit, and propagate resolution across mutable descendants.\n\
             With `--lane` (or without `<rev>` while one lane of this worktree was applied\n\
             with conflicts), finish that lane's apply conflict as a merge onto `HEAD`."
        );
        return Ok(());
    }
    colocated::preflight_mutation("conflict resolve")?;

    let mut rev_expr = String::from("@");
    let mut rev_set = false;
    let mut pick_ours = false;
    let mut pick_theirs = false;
    let mut msg_override: Option<String> = None;
    let mut json_out = false;
    let mut lane: Option<String> = None;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--lane" if i + 1 < args.len() => {
                lane = Some(args[i + 1].clone());
                i += 2;
            }
            "--ours" => {
                pick_ours = true;
                i += 1;
            }
            "--theirs" => {
                pick_theirs = true;
                i += 1;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                msg_override = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && !rev_set => {
                rev_expr = s.to_string();
                rev_set = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks conflict resolve`"
                )));
            }
        }
    }

    if pick_ours && pick_theirs {
        return Err(CliError::Usage(
            "`--ours` and `--theirs` cannot be combined".into(),
        ));
    }
    // Without a revision, the one lane of this worktree applied with
    // conflicts is the conflict to resolve (#982).
    if lane.is_none() && !rev_set {
        let items = lane_conflict_items(&open_repo()?);
        if items.len() == 1 {
            lane = Some(items[0].lane.clone());
        }
    }
    if let Some(lane) = lane {
        if rev_set {
            return Err(CliError::Usage(
                "`--lane` and a revision cannot be combined".into(),
            ));
        }
        use arks_kinetic::lanes::apply_conflict::LaneConflictSide;
        let side = if pick_ours {
            Some(LaneConflictSide::Ours)
        } else if pick_theirs {
            Some(LaneConflictSide::Theirs)
        } else {
            None
        };
        return resolve_lane_conflict(&lane, side, msg_override, json_out);
    }
    let side = if pick_ours {
        ResolveSide::Ours
    } else if pick_theirs {
        ResolveSide::Theirs
    } else {
        ResolveSide::Worktree
    };

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let wc_oid = colocated::current_wc_oid_for_repo(&repo, &view);
    let head_branch_at_wc = wc_oid.and_then(|w| colocated::checked_out_branch_if_at(&repo, &w));

    let target_oid = resolve_single_rev(&rev_expr, &repo, &kstore, &dag, &view)?;
    let env = kstore
        .get_or_synth_envelope(&repo, &target_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let Some(cid) = env.conflict_ref.as_deref() else {
        return Err(CliError::Msg(format!(
            "revision `{}` has no unresolved Kinetic conflicts",
            &target_oid.to_hex()[..8]
        )));
    };
    let manifest = kstore
        .get_conflict_manifest(cid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let target_commit = Commit::decode(&repo.get_object(&target_oid)?.payload)?;
    let oid_kind = repo.oid_kind();
    let fmt = repo.object_format();
    let mut flat = flatten_tree_local(&repo, oid_kind, target_commit.tree)?;

    let wt = if side == ResolveSide::Worktree {
        Some(work_tree(&repo)?)
    } else {
        None
    };

    for pc in &manifest.paths {
        let dir_prefix = format!("{}/", pc.path);
        match side {
            ResolveSide::Ours => match pc.expr.adds.first().and_then(|o| o.as_ref()) {
                Some(term) => {
                    let (mode, oid) = term
                        .to_mode_oid()
                        .map_err(|e| CliError::Msg(e.to_string()))?;
                    flat.retain(|k, _| !k.starts_with(&dir_prefix));
                    flat.insert(pc.path.clone(), (mode, oid));
                }
                None => {
                    flat.remove(&pc.path);
                }
            },
            ResolveSide::Theirs => {
                let chosen = pc
                    .expr
                    .adds
                    .get(1)
                    .or_else(|| pc.expr.adds.last())
                    .and_then(|o| o.as_ref());
                match chosen {
                    Some(term) => {
                        let (mode, oid) = term
                            .to_mode_oid()
                            .map_err(|e| CliError::Msg(e.to_string()))?;
                        flat.retain(|k, _| !k.starts_with(&dir_prefix));
                        flat.insert(pc.path.clone(), (mode, oid));
                    }
                    None => {
                        flat.remove(&pc.path);
                    }
                }
            }
            ResolveSide::Worktree => {
                let Some(ref root) = wt else {
                    return Err(CliError::Msg(
                        "working tree is required for manual conflict resolution; pass `--ours` or `--theirs` in bare repositories".into(),
                    ));
                };
                let full = root.join(&pc.path);
                match fs::symlink_metadata(&full) {
                    Ok(meta) if meta.file_type().is_symlink() => {
                        let link_target = fs::read_link(&full)?;
                        #[cfg(unix)]
                        let link_bytes = {
                            use std::os::unix::ffi::OsStrExt;
                            link_target.as_os_str().as_bytes().to_vec()
                        };
                        #[cfg(not(unix))]
                        let link_bytes = link_target.to_string_lossy().as_bytes().to_vec();
                        let oid = repo
                            .store_mut()
                            .put(fmt, &RawObject::new(ObjectKind::Blob, link_bytes))?;
                        flat.retain(|k, _| !k.starts_with(&dir_prefix));
                        flat.insert(pc.path.clone(), (TreeMode::Symlink, oid));
                    }
                    Ok(meta) if meta.file_type().is_file() => {
                        let bytes = fs::read(&full)?;
                        if colocated::blob_has_conflict_markers(&bytes) {
                            return Err(CliError::Msg(format!(
                                "path `{}` still contains unresolved conflict markers; edit it to remove all markers or pass `--ours`/`--theirs`",
                                pc.path
                            )));
                        }
                        let oid = repo
                            .store_mut()
                            .put(fmt, &RawObject::new(ObjectKind::Blob, bytes))?;
                        #[cfg(unix)]
                        let mode = {
                            use std::os::unix::fs::PermissionsExt;
                            if meta.permissions().mode() & 0o111 != 0 {
                                TreeMode::Executable
                            } else {
                                TreeMode::File
                            }
                        };
                        #[cfg(not(unix))]
                        let mode = TreeMode::File;
                        flat.retain(|k, _| !k.starts_with(&dir_prefix));
                        flat.insert(pc.path.clone(), (mode, oid));
                    }
                    Ok(_) => {
                        return Err(CliError::Msg(format!(
                            "conflicted path `{}` is a directory in the working tree; remove or resolve it before running `arks conflict resolve`",
                            pc.path
                        )));
                    }
                    Err(_) => {
                        // Deleted in working tree to resolve conflict.
                        flat.remove(&pc.path);
                    }
                }
            }
        }
    }

    let resolved_tree_oid =
        write_flat_tree(&mut repo, fmt, &flat).map_err(|e| CliError::Msg(e.to_string()))?;

    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();

    let actor = default_actor();
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let resolvers = ResolverRegistry::default();

    let final_msg = match msg_override {
        Some(custom_msg) => colocated::run_commit_msg_hook(&repo, &custom_msg)?,
        None => target_commit.message.clone(),
    };
    let sig = default_signature(&repo);
    let mut preds = env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: target_oid.to_hex(),
        cause: MutationCause::Resolve,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });
    let old_had_gpgsig = target_commit.gpgsig.is_some();
    let (resolved_oid, resolved_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
        KineticCommitSpec {
            tree_oid: resolved_tree_oid,
            parents: target_commit.parents,
            author: target_commit.author,
            committer: sig,
            message: final_msg,
            change_uid: env.change_uid,
            predecessors: preds,
            conflict_manifest: None,
            provenance: env.provenance,
            visibility: env.visibility,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&target_oid, old_had_gpgsig)),
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &target_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .pin_gc_keep_ref(&mut repo, &resolved_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &resolved_oid);
    view.record_change_commit(
        &resolved_env.change_uid.to_base32(),
        &resolved_oid.to_hex(),
        Some(&target_oid.to_hex()),
    );

    let (pairs, _, restacked_descendants) = crate::cmd::kinetic::restack_mutable_descendants(
        &mut repo,
        &kstore,
        &mut view,
        &dag,
        &mutable_set,
        target_oid,
        resolved_oid,
        &actor,
        &resolvers,
        emit_trailer,
        wc_oid,
    )?;
    let _ = restacked_descendants;
    let rewritten: Vec<(Oid, Oid, arks_kinetic::KineticEnvelope)> = pairs
        .iter()
        .map(|(old_o, new_o)| {
            let renv = if *new_o == resolved_oid {
                resolved_env.clone()
            } else {
                kstore
                    .get_or_synth_envelope(&repo, new_o)
                    .unwrap_or_else(|_| resolved_env.clone())
            };
            (*old_o, *new_o, renv)
        })
        .collect();

    let resolved_oid = rewritten[0].1;
    let resolved_uid = rewritten[0].2.change_uid.to_base32();
    let new_wc = match wc_oid {
        Some(w) => pairs
            .iter()
            .find(|&&(old, _)| old == w)
            .map(|&(_, new)| new)
            .unwrap_or(w),
        None => resolved_oid,
    };

    let _index = super::user_staging::hold_index(&repo)?;
    colocated::update_local_branches_pointing_at(&mut repo, &mut view, &pairs)?;
    materialize_commit_to_worktree(&repo, &new_wc, wc_oid.as_ref())?;
    colocated::sync_colocated_head_and_index(&mut repo, &new_wc, head_branch_at_wc.as_deref())?;
    colocated::record_colocated_head_in_view(&repo, &mut view);

    let wc_env = kstore
        .get_or_synth_envelope(&repo, &new_wc)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    set_workspace_head(
        &mut view,
        &ws_id,
        &new_wc,
        Some(wc_env.change_uid.to_base32()),
    );

    let propagated = rewritten.len().saturating_sub(1);
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            &ws_id,
            vec!["arks".into(), "conflict".into(), "resolve".into()],
            format!(
                "resolve conflicts in k-{} (propagated {propagated})",
                &resolved_uid[..8.min(resolved_uid.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "resolved_commit_oid": resolved_oid.to_hex(),
                "change_uid": resolved_uid,
                "working_copy_oid": new_wc.to_hex(),
                "resolved_paths": manifest.paths.iter().map(|p| p.path.as_str()).collect::<Vec<_>>(),
                "propagated_descendants": propagated,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Resolved {} conflicted path(s) in k-{} ({}); propagated to {} descendant(s)",
            manifest.paths.len(),
            &resolved_uid[..8.min(resolved_uid.len())],
            &resolved_oid.to_hex()[..8],
            propagated
        );
        // A commit left by a stopped `swarm integrate` is on no branch: name it
        // and the command that lands it (#982).
        let on_branch = repo
            .refs()
            .list_refs("refs/heads/")
            .map(|refs| refs.iter().any(|(_, oid)| *oid == resolved_oid))
            .unwrap_or(true)
            || repo.head_oid().ok() == Some(resolved_oid);
        if !on_branch {
            println!(
                "The resolved commit {} is on no branch; land it with `arks swarm integrate {} --onto <branch>`",
                resolved_oid.to_hex(),
                resolved_oid.to_hex()
            );
        }
    }
    Ok(())
}
