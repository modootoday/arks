//! `arks swarm integrate <revset> --onto <target>`: Atomic Multi-Agent Swarm Fan-In (`K-Agent`).
//!
//! Composes `N` independent agent revisions into one atomic converged revision via
//! `K-Merge` algebraic conflict lattice:
//! - Disjoint edits collapse cleanly in a single atomic batch + `K-Journal` op
//!   (one-command rollback of the entire swarm wave via `arks undo`).
//! - Genuine overlapping edits produce a non-blocking Clean-Git-projected conflicted
//!   commit (`git fsck --full --strict` pure) PLUS structured Conflict Delegation
//!   Tickets for automated conflict-resolver agents or human reviewers.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §9.4.

use crate::cmd::kinetic::{
    build_revset_ctx, colocated, default_actor, default_signature, load_view_and_dag,
    materialize_commit_to_worktree, open_kinetic_and_sync, resolve_single_rev, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{
    ActorKind, ChangeUid, ConflictExpr, KineticCommitSpec, ProvenanceHeader, RefState,
    ResolverRegistry, SameChangePolicy, Visibility, WorkspaceView, atomic::sha256_hex,
    load_workspace_record, merge_trees_algebraic,
};
use arks_object::Commit;
use arks_oid::Oid;
use arks_revset::evaluate;
use serde::Serialize;

/// Machine-readable delegation ticket emitted when swarm agents overlap on the same lines/path.
#[derive(Debug, Clone, Serialize)]
pub struct ConflictDelegationTicket {
    pub ticket_id: String,
    pub path: String,
    pub kind: String,
    pub integration_commit_oid: String,
    pub competing_change_uids: Vec<String>,
}

const SWARM_HELP: &str = "\
Usage: arks swarm integrate <revset|ids...> --onto <target> [--actor <id>] [--allow-conflicts] [--json]

Atomically fold N parallel agent revisions into one converged commit via algebraic K-Merge
(also `arks kinetic swarm`; distinct from `arks agent` LLM review bot).

Subcommands:
  integrate <revset|ids...> --onto <target> [--actor <id>] [--allow-conflicts] [--json]";

pub fn cmd_swarm(args: &[String]) -> CliResult<()> {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match sub {
        "integrate" => {
            if wants_help_flag(rest) {
                println!("{SWARM_HELP}");
                return Ok(());
            }
            cmd_swarm_integrate(rest)
        }
        "help" | "-h" | "--help" => {
            println!("{SWARM_HELP}");
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "unknown `arks swarm` subcommand `{other}` (expected integrate)"
        ))),
    }
}

fn cmd_swarm_integrate(args: &[String]) -> CliResult<()> {
    colocated::preflight_mutation("swarm integrate")?;

    let mut spec_tokens: Vec<String> = Vec::new();
    let mut onto_target: Option<String> = None;
    let mut actor_arg: Option<String> = None;
    let mut allow_conflicts = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--onto" if i + 1 < args.len() => {
                onto_target = Some(args[i + 1].clone());
                i += 2;
            }
            "--actor" if i + 1 < args.len() => {
                actor_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--allow-conflicts" => {
                allow_conflicts = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other if !other.starts_with('-') => {
                spec_tokens.push(other.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }

    let onto = onto_target.ok_or_else(|| {
        CliError::Usage("`arks swarm integrate <revset> --onto <target>` requires `--onto`".into())
    })?;
    if spec_tokens.is_empty() {
        return Err(CliError::Usage(
            "`arks swarm integrate` requires a revset expression or sandbox/commit ids".into(),
        ));
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let target_oid = resolve_single_rev(&onto, &repo, &kstore, &dag, &view)?;

    // Resolve candidate agent commits from revset expression OR comma/space-separated sandbox/commit ids.
    let mut agent_oids: Vec<Oid> = Vec::new();
    let mut seen_hex = std::collections::BTreeSet::new();
    seen_hex.insert(target_oid.to_hex());

    let joined = spec_tokens.join(" ");
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    if spec_tokens.len() == 1 && !joined.contains(',') {
        if let Ok(eval_oids) = evaluate(&joined, &ctx) {
            for oid in eval_oids {
                if seen_hex.insert(oid.to_hex()) {
                    agent_oids.push(oid);
                }
            }
        }
    }
    if agent_oids.is_empty() {
        for raw in spec_tokens
            .iter()
            .flat_map(|t| t.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let resolved = if let Ok(ws) = load_workspace_record(kstore.common_dir(), raw) {
                Oid::from_hex(&ws.current_commit_oid).map_err(|e| CliError::Msg(e.to_string()))?
            } else {
                resolve_single_rev(raw, &repo, &kstore, &dag, &view)?
            };
            if seen_hex.insert(resolved.to_hex()) {
                agent_oids.push(resolved);
            }
        }
    }

    if agent_oids.is_empty() {
        return Err(CliError::Msg(
            "no candidate agent revisions matched for swarm integration".into(),
        ));
    }

    // Algebraic N-way fan-in: fold every agent stack delta `(tree(A_i) - tree(merge_base(target, A_i)))`
    // onto `target_oid` so multi-commit agent stacks preserve all intermediate commits.
    let mut acc_expr = kstore
        .commit_tree_expr(&repo, &target_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let target_anc = dag.ancestors_of(&[target_oid.to_hex()]);
    let mut integrated_uids: Vec<String> = Vec::new();
    let actor = actor_arg.unwrap_or_else(default_actor);
    let ts_ms = arks_kinetic::atomic::now_ms();
    let mut predecessors: Vec<arks_kinetic::MutationEdge> = Vec::with_capacity(agent_oids.len());

    for oid in &agent_oids {
        let agent_anc = dag.ancestors_of(&[oid.to_hex()]);
        let base_oid = target_anc
            .intersection(&agent_anc)
            .max_by_key(|h| dag.node(h).map(|n| n.generation).unwrap_or(0))
            .and_then(|h| Oid::from_hex(h).ok())
            .unwrap_or_else(|| {
                repo.get_object(oid)
                    .ok()
                    .and_then(|raw| Commit::decode(&raw.payload).ok())
                    .and_then(|c| c.parents.first().copied())
                    .unwrap_or(target_oid)
            });
        let base_expr = kstore
            .commit_tree_expr(&repo, &base_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let agent_expr = kstore
            .commit_tree_expr(&repo, oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        acc_expr = ConflictExpr::merge(&base_expr, &acc_expr, &agent_expr);

        let env = kstore
            .get_or_synth_envelope(&repo, oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        integrated_uids.push(env.change_uid.to_base32());
        predecessors.push(arks_kinetic::MutationEdge {
            old_commit_oid: oid.to_hex(),
            cause: arks_kinetic::MutationCause::Converge,
            timestamp_ms: ts_ms,
            actor: actor.clone(),
        });
    }

    let format = repo.object_format();
    let resolvers = ResolverRegistry::default();
    let outcome = merge_trees_algebraic(
        repo.store_mut(),
        format,
        &acc_expr,
        SameChangePolicy::Accept,
        &resolvers,
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    let has_conflicts = outcome
        .conflict_manifest
        .as_ref()
        .is_some_and(|m| !m.is_empty());

    let sig = default_signature(&repo);
    let wave_uid = ChangeUid::generate();
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);

    let (integrated_oid, integrated_env) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: vec![target_oid],
                author: sig.clone(),
                committer: sig,
                message: format!(
                    "swarm: integrate {} agent revision(s) onto {}\n",
                    agent_oids.len(),
                    onto
                ),
                change_uid: wave_uid,
                predecessors,
                conflict_manifest: outcome.conflict_manifest.clone(),
                provenance: Some(ProvenanceHeader {
                    actor_kind: ActorKind::Agent,
                    actor_id: actor.clone(),
                    session_id: Some(actor.clone()),
                    task_ref: Some(format!("swarm-wave-{}", agent_oids.len())),
                    intent_summary: Some(format!(
                        "atomic K-Merge fan-in of {} agent revisions",
                        agent_oids.len()
                    )),
                    attestation_oids: Vec::new(),
                }),
                visibility: Visibility::Draft,
                emit_change_id_trailer: emit_trailer,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .pin_gc_keep_ref(&mut repo, &integrated_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &integrated_oid);

    let mut tickets = Vec::new();
    if let Some(ref manifest) = outcome.conflict_manifest {
        for pc in &manifest.paths {
            let tid_seed = format!("{}:{}:{}", integrated_oid.to_hex(), pc.path, pc.kind);
            let ticket_id = format!("tkt-{}", &sha256_hex(tid_seed.as_bytes())[..12]);
            tickets.push(ConflictDelegationTicket {
                ticket_id,
                path: pc.path.clone(),
                kind: pc.kind.clone(),
                integration_commit_oid: integrated_oid.to_hex(),
                competing_change_uids: integrated_uids.clone(),
            });
        }
    }

    let prev_wc = colocated::current_wc_oid_for_repo(&repo, &view);
    materialize_commit_to_worktree(&repo, &integrated_oid, prev_wc.as_ref())?;

    // Advance target branch ref when clean (or when `--allow-conflicts` is explicitly passed)
    // and keep colocated HEAD + `.git/index` synchronized.
    let mut updated_ref: Option<String> = None;
    let mut head_advanced = false;
    if !has_conflicts || allow_conflicts {
        let candidate_ref = if onto.starts_with("refs/") {
            onto.clone()
        } else {
            format!("refs/heads/{onto}")
        };
        if repo.refs().resolve(&candidate_ref).is_ok() {
            let is_checked_out =
                colocated::current_symbolic_head(&repo).as_deref() == Some(candidate_ref.as_str());
            if is_checked_out {
                colocated::sync_colocated_head_and_index(
                    &mut repo,
                    &integrated_oid,
                    Some(&candidate_ref),
                )?;
                head_advanced = true;
            } else {
                repo.refs_mut()
                    .update(&candidate_ref, &integrated_oid, None)?;
            }
            view.refs.insert(
                candidate_ref.clone(),
                RefState::Resolved(integrated_oid.to_hex()),
            );
            updated_ref = Some(candidate_ref);
        }
    }
    if !head_advanced {
        colocated::sync_colocated_head_and_index(&mut repo, &integrated_oid, None)?;
    }
    colocated::record_colocated_head_in_view(&repo, &mut view);

    view.visible_heads.insert(integrated_oid.to_hex());
    view.change_index.insert(
        integrated_env.change_uid.to_base32(),
        vec![integrated_oid.to_hex()],
    );
    view.workspaces.insert(
        ws_id.clone(),
        WorkspaceView {
            workspace_id: ws_id.clone(),
            commit_oid: integrated_oid.to_hex(),
            change_uid: Some(integrated_env.change_uid.to_base32()),
        },
    );

    let op = kstore
        .journal()
        .commit_op(
            heads,
            &view,
            actor,
            &ws_id,
            vec![
                "arks".into(),
                "swarm".into(),
                "integrate".into(),
                joined,
                "--onto".into(),
                onto.clone(),
            ],
            format!(
                "swarm integrate {} agent(s) onto {onto} -> {}",
                agent_oids.len(),
                &integrated_oid.to_hex()[..8]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "integrated_count": agent_oids.len(),
                "integrated_commit_oid": integrated_oid.to_hex(),
                "change_uid": integrated_env.change_uid.to_base32(),
                "has_conflicts": has_conflicts,
                "updated_ref": updated_ref,
                "delegation_tickets": tickets,
                "op_id": op.op_id,
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if has_conflicts {
        println!(
            "Integrated {} agent revision(s) -> {} with {} conflict ticket(s) (non-blocking; `arks undo` rolls back wave):",
            agent_oids.len(),
            &integrated_oid.to_hex()[..10],
            tickets.len()
        );
        for t in &tickets {
            println!("  {}  {}  [{}]", t.ticket_id, t.path, t.kind);
        }
    } else {
        println!(
            "Cleanly integrated {} agent revision(s) onto {onto} -> {} (1-command rollback: `arks undo`)",
            agent_oids.len(),
            &integrated_oid.to_hex()[..10]
        );
    }
    Ok(())
}
