//! `arks split` and `arks fold` — split a revision by paths or fold adjacent revisions
//! while preserving `ChangeUid` lineage in `K-Store` and restacking descendants.

use crate::cmd::kinetic::{
    build_revset_ctx, current_wc_oid, default_actor, default_signature, default_workspace_id,
    flatten_tree_local, linear_mutable_descendants, load_view_and_dag,
    materialize_commit_to_worktree, open_kinetic_and_sync, resolve_single_rev, set_workspace_head,
    wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{
    ChangeUid, KineticCommitSpec, MutationCause, MutationEdge, ResolverRegistry, SameChangePolicy,
    Visibility, write_flat_tree,
};
use arks_object::Commit;
use arks_oid::OidKind;
use arks_revset::evaluate;
use std::collections::BTreeSet;

pub fn cmd_split(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks split [-r <rev>] [--paths <p1,p2> | <path>...] [-m <msg1>] [--second <msg2>] [--json]\n\n\
             Split a revision by path into two stacked revisions preserving ChangeUid lineage (also `arks kinetic split`)."
        );
        return Ok(());
    }
    let mut target_expr = String::from("@");
    let mut first_paths: Vec<String> = Vec::new();
    let mut msg1: Option<String> = None;
    let mut msg2: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "-r" | "--rev" if i + 1 < args.len() => {
                target_expr = args[i + 1].clone();
                i += 2;
            }
            "--paths" if i + 1 < args.len() => {
                for p in args[i + 1].split(',') {
                    let t = p.trim();
                    if !t.is_empty() {
                        first_paths.push(t.to_string());
                    }
                }
                i += 2;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                msg1 = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "--second" if i + 1 < args.len() => {
                msg2 = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') => {
                first_paths.push(s.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }

    if first_paths.is_empty() {
        return Err(CliError::Usage(
            "usage: arks split [-r <rev>] [--paths <p1,p2> | <path>...] [-m <msg1>] [--second <msg2>] [--json]"
                .into(),
        ));
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let wc_oid = current_wc_oid(&view);
    let rev_oid = resolve_single_rev(&target_expr, &repo, &kstore, &dag, &view)?;
    let rev_commit = Commit::decode(&repo.get_object(&rev_oid)?.payload)?;
    let rev_env = kstore
        .get_or_synth_envelope(&repo, &rev_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let fmt = repo.object_format();

    let mut first_flat = match rev_commit.parents.first() {
        Some(p) => {
            let pc = Commit::decode(&repo.get_object(p)?.payload)?;
            flatten_tree_local(&repo, oid_kind, pc.tree)?
        }
        None => std::collections::BTreeMap::new(),
    };
    let full_flat = flatten_tree_local(&repo, oid_kind, rev_commit.tree)?;

    // Apply only selected paths into the first split commit.
    for path in &first_paths {
        let norm = path.replace('\\', "/");
        if let Some(&entry) = full_flat.get(&norm) {
            first_flat.insert(norm, entry);
        } else {
            first_flat.remove(&norm);
        }
    }

    let first_tree =
        write_flat_tree(&mut repo, fmt, &first_flat).map_err(|e| CliError::Msg(e.to_string()))?;
    let actor = default_actor();
    let sig = default_signature(&repo);

    let mut preds1 = rev_env.predecessors.clone();
    preds1.push(MutationEdge {
        old_commit_oid: rev_oid.to_hex(),
        cause: MutationCause::Split,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });
    let (c1_oid, c1_env) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: first_tree,
                parents: rev_commit.parents,
                author: rev_commit.author.clone(),
                committer: sig.clone(),
                message: msg1.unwrap_or_else(|| format!("split(1): {}", rev_commit.message)),
                change_uid: rev_env.change_uid,
                predecessors: preds1,
                conflict_manifest: None,
                provenance: rev_env.provenance.clone(),
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .pin_gc_keep_ref(&mut repo, &c1_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let uid2 = ChangeUid::generate();
    let (c2_oid, c2_env) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: rev_commit.tree,
                parents: vec![c1_oid],
                author: rev_commit.author,
                committer: sig,
                message: msg2.unwrap_or_else(|| format!("split(2): {}", rev_commit.message)),
                change_uid: uid2,
                predecessors: vec![MutationEdge {
                    old_commit_oid: rev_oid.to_hex(),
                    cause: MutationCause::Split,
                    timestamp_ms: arks_kinetic::atomic::now_ms(),
                    actor: actor.clone(),
                }],
                conflict_manifest: None,
                provenance: rev_env.provenance,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .pin_gc_keep_ref(&mut repo, &c2_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let u1 = c1_env.change_uid.to_base32();
    let u2 = c2_env.change_uid.to_base32();
    view.record_change_commit(&u1, &c1_oid.to_hex(), Some(&rev_oid.to_hex()));
    view.record_change_commit(&u2, &c2_oid.to_hex(), None);

    // Restack linear descendants onto c2_oid.
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    let descs = linear_mutable_descendants(&dag, &rev_oid, &mutable_set);
    let mut prev_old = rev_oid;
    let mut prev_new = c2_oid;
    let resolvers = ResolverRegistry::default();
    let mut new_wc = if wc_oid == Some(rev_oid) {
        Some(c2_oid)
    } else {
        wc_oid
    };

    for desc in descs {
        let (rebased, renv, _) = kstore
            .rebase_commit_algebraic(
                &mut repo,
                &desc,
                &prev_old,
                &prev_new,
                &actor,
                MutationCause::Restack,
                SameChangePolicy::Accept,
                &resolvers,
                true,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        kstore
            .pin_gc_keep_ref(&mut repo, &rebased)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        view.record_change_commit(
            &renv.change_uid.to_base32(),
            &rebased.to_hex(),
            Some(&desc.to_hex()),
        );
        if wc_oid == Some(desc) {
            new_wc = Some(rebased);
        }
        prev_old = desc;
        prev_new = rebased;
    }

    if let Some(nwc) = new_wc {
        let wc_env = kstore
            .get_or_synth_envelope(&repo, &nwc)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        set_workspace_head(
            &mut view,
            default_workspace_id(),
            &nwc,
            Some(wc_env.change_uid.to_base32()),
        );
    }

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            default_workspace_id(),
            vec!["arks".into(), "split".into()],
            format!(
                "split into k-{} and k-{}",
                &u1[..8.min(u1.len())],
                &u2[..8.min(u2.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "first_commit_oid": c1_oid.to_hex(),
                "first_change_uid": u1,
                "second_commit_oid": c2_oid.to_hex(),
                "second_change_uid": u2
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Split into k-{} ({}) -> k-{} ({})",
            &u1[..8.min(u1.len())],
            &c1_oid.to_hex()[..8],
            &u2[..8.min(u2.len())],
            &c2_oid.to_hex()[..8]
        );
    }
    Ok(())
}

pub fn cmd_fold(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks fold [--from <rev>] [--into <rev>] [-m <msg>] [--json]\n\n\
             Fold adjacent revisions (default `@` into `@-`) preserving ChangeUid lineage (also `arks kinetic fold`)."
        );
        return Ok(());
    }
    let mut from_expr = String::from("@");
    let mut into_expr = String::from("@-");
    let mut msg_override: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--from" if i + 1 < args.len() => {
                from_expr = args[i + 1].clone();
                i += 2;
            }
            "--into" if i + 1 < args.len() => {
                into_expr = args[i + 1].clone();
                i += 2;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                msg_override = Some(format!("{}\n", args[i + 1].trim_end_matches('\n')));
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let wc_oid = current_wc_oid(&view);
    let from_oid = resolve_single_rev(&from_expr, &repo, &kstore, &dag, &view)?;
    let into_oid = resolve_single_rev(&into_expr, &repo, &kstore, &dag, &view)?;

    let from_c = Commit::decode(&repo.get_object(&from_oid)?.payload)?;
    let into_c = Commit::decode(&repo.get_object(&into_oid)?.payload)?;
    let into_env = kstore
        .get_or_synth_envelope(&repo, &into_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let actor = default_actor();
    let sig = default_signature(&repo);

    let combined_msg = msg_override
        .unwrap_or_else(|| format!("{}\n\n{}\n", into_c.message.trim(), from_c.message.trim()));

    let mut preds = into_env.predecessors.clone();
    preds.push(MutationEdge {
        old_commit_oid: into_oid.to_hex(),
        cause: MutationCause::Fold,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });
    preds.push(MutationEdge {
        old_commit_oid: from_oid.to_hex(),
        cause: MutationCause::Fold,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });

    let (folded_oid, folded_env) = kstore
        .create_kinetic_commit(
            &mut repo,
            KineticCommitSpec {
                tree_oid: from_c.tree,
                parents: into_c.parents,
                author: into_c.author,
                committer: sig,
                message: combined_msg,
                change_uid: into_env.change_uid,
                predecessors: preds,
                conflict_manifest: None,
                provenance: into_env.provenance,
                visibility: Visibility::Draft,
                emit_change_id_trailer: true,
            },
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
    kstore
        .pin_gc_keep_ref(&mut repo, &folded_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let folded_uid = folded_env.change_uid.to_base32();
    view.record_change_commit(&folded_uid, &folded_oid.to_hex(), Some(&into_oid.to_hex()));
    if let Ok(from_env) = kstore.get_or_synth_envelope(&repo, &from_oid) {
        let fuid = from_env.change_uid.to_base32();
        if let Some(list) = view.change_index.get_mut(&fuid) {
            list.retain(|o| o != &from_oid.to_hex());
        }
        view.visible_heads.remove(&from_oid.to_hex());
    }

    set_workspace_head(
        &mut view,
        default_workspace_id(),
        &folded_oid,
        Some(folded_uid.clone()),
    );

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            default_workspace_id(),
            vec!["arks".into(), "fold".into()],
            format!("fold into k-{}", &folded_uid[..8.min(folded_uid.len())]),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    materialize_commit_to_worktree(&repo, &folded_oid, wc_oid.as_ref())?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "commit_oid": folded_oid.to_hex(),
                "change_uid": folded_uid,
                "from_oid": from_oid.to_hex(),
                "into_oid": into_oid.to_hex()
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Folded into k-{} ({})",
            &folded_uid[..8.min(folded_uid.len())],
            &folded_oid.to_hex()[..8]
        );
    }
    Ok(())
}
