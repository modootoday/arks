//! `arks split` and `arks fold` — split a revision by paths or fold adjacent revisions
//! while preserving `ChangeUid` lineage in `K-Store` and restacking descendants.

use crate::cmd::kinetic::{
    build_revset_ctx, colocated, default_actor, default_signature, flatten_tree_local,
    load_view_and_dag, materialize_commit_to_worktree, open_kinetic_and_sync, resolve_single_rev,
    set_workspace_head, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::{
    ChangeUid, ConflictExpr, KineticCommitSpec, KineticEnvelope, MutationCause, MutationEdge,
    ResolverRegistry, SameChangePolicy, Visibility, merge_trees_algebraic, write_flat_tree,
};
use arks_object::{Commit, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_revset::evaluate;
use std::collections::{BTreeMap, BTreeSet, VecDeque};

fn normalize_split_path(raw: &str) -> CliResult<String> {
    if raw.contains('\0') {
        return Err(CliError::Msg(format!(
            "invalid split path `{raw}`: NUL byte is not allowed"
        )));
    }
    let replaced = raw.replace('\\', "/");
    if replaced.starts_with('/') {
        return Err(CliError::Msg(format!(
            "invalid split path `{raw}`: absolute paths are not allowed"
        )));
    }
    let mut parts: Vec<&str> = Vec::new();
    for segment in replaced.split('/') {
        match segment {
            "" | "." => continue,
            ".." => {
                return Err(CliError::Msg(format!(
                    "invalid split path `{raw}`: parent directory traversal (`..`) is not allowed"
                )));
            }
            seg => parts.push(seg),
        }
    }
    if parts.is_empty() {
        return Err(CliError::Msg(format!(
            "invalid split path `{raw}`: path must not be empty"
        )));
    }
    Ok(parts.join("/"))
}

fn validate_split_target(rev_commit: &Commit, rev_env: &KineticEnvelope) -> CliResult<()> {
    if rev_env.conflict_ref.is_some() {
        return Err(CliError::Msg(
            "cannot split a revision with unresolved algebraic conflicts; run `arks conflict resolve` first"
                .into(),
        ));
    }
    if rev_commit.parents.len() > 1 {
        return Err(CliError::Msg(
            "cannot split a multi-parent merge commit; split individual parent revisions instead"
                .into(),
        ));
    }
    Ok(())
}

fn validate_fold_targets(
    from_oid: &Oid,
    from_c: &Commit,
    from_env: &KineticEnvelope,
    into_oid: &Oid,
    into_c: &Commit,
    into_env: &KineticEnvelope,
) -> CliResult<()> {
    if from_env.conflict_ref.is_some() || into_env.conflict_ref.is_some() {
        return Err(CliError::Msg(
            "cannot fold a revision with unresolved algebraic conflicts; run `arks conflict resolve` first"
                .into(),
        ));
    }
    if from_c.parents.len() > 1 {
        return Err(CliError::Msg(
            "cannot fold a multi-parent merge commit; fold individual parent revisions instead"
                .into(),
        ));
    }
    let is_adjacent = from_c.parents.len() == 1 && from_c.parents[0] == *into_oid;
    if into_c.parents.len() > 1 && (!is_adjacent || into_c.parents.contains(from_oid)) {
        return Err(CliError::Msg(
            "cannot non-adjacently fold into a multi-parent merge commit without dropping merge parents; fold an adjacent child or rebase first"
                .into(),
        ));
    }
    Ok(())
}

fn check_no_file_dir_collision(flat: &BTreeMap<String, (TreeMode, Oid)>) -> CliResult<()> {
    for path in flat.keys() {
        let mut cursor = path.as_str();
        while let Some((parent, _)) = cursor.rsplit_once('/') {
            if flat.contains_key(parent) {
                return Err(CliError::Msg(format!(
                    "split would create a file/directory path collision between `{parent}` and `{path}`; include both paths together in the same split half"
                )));
            }
            cursor = parent;
        }
    }
    Ok(())
}

pub fn cmd_split(args: &[String]) -> CliResult<()> {
    if wants_help_flag(args) {
        println!(
            "Usage: arks split [-r <rev>] [--paths <p1,p2> | <path>...] [-m <msg1>] [--second <msg2>] [--json]\n\n\
             Split a revision by path into two stacked revisions preserving ChangeUid lineage (also `arks kinetic split`)."
        );
        return Ok(());
    }
    colocated::preflight_mutation("split")?;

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

    let mut normalized_paths: Vec<String> = Vec::with_capacity(first_paths.len());
    for raw in &first_paths {
        normalized_paths.push(normalize_split_path(raw)?);
    }

    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let wc_oid = colocated::current_wc_oid_for_repo(&repo, &view);
    let head_branch_at_wc = wc_oid.and_then(|w| colocated::checked_out_branch_if_at(&repo, &w));
    let rev_oid = resolve_single_rev(&target_expr, &repo, &kstore, &dag, &view)?;
    let rev_commit = Commit::decode(&repo.get_object(&rev_oid)?.payload)?;
    let rev_env = kstore
        .get_or_synth_envelope(&repo, &rev_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    validate_split_target(&rev_commit, &rev_env)?;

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
        None => BTreeMap::new(),
    };
    let full_flat = flatten_tree_local(&repo, oid_kind, rev_commit.tree)?;

    // Apply only selected normalized paths into the first split commit.
    for norm in &normalized_paths {
        if let Some(&entry) = full_flat.get(norm) {
            first_flat.insert(norm.clone(), entry);
        } else {
            first_flat.remove(norm);
        }
    }

    check_no_file_dir_collision(&first_flat)?;

    let first_tree =
        write_flat_tree(&mut repo, fmt, &first_flat).map_err(|e| CliError::Msg(e.to_string()))?;
    let actor = default_actor();
    let sig = default_signature(&repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);

    let mut preds1 = rev_env.predecessors.clone();
    preds1.push(MutationEdge {
        old_commit_oid: rev_oid.to_hex(),
        cause: MutationCause::Split,
        timestamp_ms: arks_kinetic::atomic::now_ms(),
        actor: actor.clone(),
    });
    let rev_had_gpgsig = rev_commit.gpgsig.is_some();
    let (c1_oid, c1_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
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
            emit_change_id_trailer: emit_trailer,
        },
        Some((&rev_oid, rev_had_gpgsig)),
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &c1_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &c1_oid);

    let uid2 = ChangeUid::generate();
    let (c2_oid, c2_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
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
            emit_change_id_trailer: emit_trailer,
        },
        None,
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &c2_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &c2_oid);

    let u1 = c1_env.change_uid.to_base32();
    let u2 = c2_env.change_uid.to_base32();
    view.record_change_commit(&u1, &c1_oid.to_hex(), Some(&rev_oid.to_hex()));
    view.record_change_commit(&u2, &c2_oid.to_hex(), None);

    // Restack all mutable descendants onto c2_oid (safe across branching stacks).
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    let resolvers = ResolverRegistry::default();
    let (rewrites, new_wc, _) = crate::cmd::kinetic::restack_mutable_descendants(
        &mut repo,
        &kstore,
        &mut view,
        &dag,
        &mutable_set,
        rev_oid,
        c2_oid,
        &actor,
        &resolvers,
        emit_trailer,
        wc_oid,
    )?;

    colocated::update_local_branches_pointing_at(&mut repo, &mut view, &rewrites)?;

    if let Some(nwc) = new_wc {
        let wc_env = kstore
            .get_or_synth_envelope(&repo, &nwc)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        set_workspace_head(&mut view, &ws_id, &nwc, Some(wc_env.change_uid.to_base32()));
        if Some(nwc) != wc_oid {
            materialize_commit_to_worktree(&repo, &nwc, wc_oid.as_ref())?;
            colocated::sync_colocated_head_and_index(
                &mut repo,
                &nwc,
                head_branch_at_wc.as_deref(),
            )?;
            colocated::record_colocated_head_in_view(&repo, &mut view);
        }
    }

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            &ws_id,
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
             Fold revisions (default `@` into `@-`) preserving ChangeUid lineage and restacking descendants (also `arks kinetic fold`)."
        );
        return Ok(());
    }
    colocated::preflight_mutation("fold")?;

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
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let wc_oid = colocated::current_wc_oid_for_repo(&repo, &view);
    let head_branch_at_wc = wc_oid.and_then(|w| colocated::checked_out_branch_if_at(&repo, &w));
    let from_oid = resolve_single_rev(&from_expr, &repo, &kstore, &dag, &view)?;
    let into_oid = resolve_single_rev(&into_expr, &repo, &kstore, &dag, &view)?;

    if from_oid == into_oid {
        return Err(CliError::Msg("cannot fold a revision into itself".into()));
    }

    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    if !mutable_set.contains(&from_oid.to_hex()) {
        return Err(CliError::Msg(format!(
            "cannot fold immutable revision `{}`",
            &from_oid.to_hex()[..8]
        )));
    }
    if !mutable_set.contains(&into_oid.to_hex()) {
        return Err(CliError::Msg(format!(
            "cannot fold into immutable revision `{}`",
            &into_oid.to_hex()[..8]
        )));
    }

    let from_c = Commit::decode(&repo.get_object(&from_oid)?.payload)?;
    let into_c = Commit::decode(&repo.get_object(&into_oid)?.payload)?;
    let into_env = kstore
        .get_or_synth_envelope(&repo, &into_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let from_env = kstore
        .get_or_synth_envelope(&repo, &from_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    validate_fold_targets(&from_oid, &from_c, &from_env, &into_oid, &into_c, &into_env)?;

    let actor = default_actor();
    let sig = default_signature(&repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);
    let resolvers = ResolverRegistry::default();

    let is_adjacent = from_c.parents.len() == 1 && from_c.parents[0] == into_oid;
    let from_is_desc_of_into = dag.is_ancestor(&into_oid.to_hex(), &from_oid.to_hex());

    let (folded_tree, folded_conflict) = if is_adjacent {
        (from_c.tree, None)
    } else {
        let Some(&from_parent) = from_c.parents.first() else {
            return Err(CliError::Msg(
                "cannot fold root commit into a non-adjacent revision".into(),
            ));
        };
        let from_parent_expr = kstore
            .commit_tree_expr(&repo, &from_parent)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let from_expr_tree = kstore
            .commit_tree_expr(&repo, &from_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let into_expr_tree = kstore
            .commit_tree_expr(&repo, &into_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let merged_expr = ConflictExpr::merge(&from_parent_expr, &into_expr_tree, &from_expr_tree);
        let fmt = repo.object_format();
        let outcome = merge_trees_algebraic(
            repo.store_mut(),
            fmt,
            &merged_expr,
            SameChangePolicy::Accept,
            &resolvers,
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;
        (outcome.git_tree_oid, outcome.conflict_manifest)
    };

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

    let into_had_gpgsig = into_c.gpgsig.is_some();
    let (folded_oid, folded_env) = colocated::create_kinetic_commit_honoring_gpgsign(
        &mut repo,
        &kstore,
        KineticCommitSpec {
            tree_oid: folded_tree,
            parents: into_c.parents,
            author: into_c.author,
            committer: sig,
            message: combined_msg,
            change_uid: into_env.change_uid,
            predecessors: preds,
            conflict_manifest: folded_conflict,
            provenance: into_env.provenance,
            visibility: Visibility::Draft,
            emit_change_id_trailer: emit_trailer,
        },
        Some((&into_oid, into_had_gpgsig)),
    )?;
    kstore
        .pin_gc_keep_ref(&mut repo, &folded_oid)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &folded_oid);

    let folded_uid = folded_env.change_uid.to_base32();
    view.record_change_commit(&folded_uid, &folded_oid.to_hex(), Some(&into_oid.to_hex()));
    let fuid = from_env.change_uid.to_base32();
    if let Some(list) = view.change_index.get_mut(&fuid) {
        list.retain(|o| o != &from_oid.to_hex());
    }
    view.visible_heads.remove(&from_oid.to_hex());

    // Collect ALL mutable descendants of `into_oid` and `from_oid` in topological order
    // so intermediate commits and branches are preserved and restacked cleanly.
    let mut desc_hexes: BTreeSet<String> = BTreeSet::new();
    let mut queue: VecDeque<String> = VecDeque::new();
    queue.push_back(into_oid.to_hex());
    queue.push_back(from_oid.to_hex());
    while let Some(cur) = queue.pop_front() {
        for child in dag.children_of(&cur) {
            if mutable_set.contains(&child) && desc_hexes.insert(child.clone()) {
                queue.push_back(child);
            }
        }
    }
    desc_hexes.remove(&into_oid.to_hex());
    if is_adjacent {
        desc_hexes.remove(&from_oid.to_hex());
    }

    let mut ordered_descs: Vec<String> = desc_hexes.into_iter().collect();
    ordered_descs.sort_by_key(|h| (dag.node(h).map(|n| n.generation).unwrap_or(0), h.clone()));

    let mut rewritten_map: std::collections::HashMap<Oid, Oid> = std::collections::HashMap::new();
    rewritten_map.insert(into_oid, folded_oid);
    if is_adjacent {
        rewritten_map.insert(from_oid, folded_oid);
    }
    let mut restacked_count = 0usize;

    for desc_hex in ordered_descs {
        let Ok(desc_oid) = Oid::from_hex(&desc_hex) else {
            continue;
        };
        if desc_oid == from_oid {
            // Non-adjacent fold: `from_oid`'s delta is already inside `folded_oid`,
            // so collapse `from_oid` to its (possibly restacked) first parent.
            if let Some(&fp) = from_c.parents.first() {
                let replacement = rewritten_map.get(&fp).copied().unwrap_or(fp);
                rewritten_map.insert(from_oid, replacement);
            } else {
                rewritten_map.insert(from_oid, folded_oid);
            }
            continue;
        }
        let desc_commit = Commit::decode(&repo.get_object(&desc_oid)?.payload)?;
        let Some(&old_parent) = desc_commit
            .parents
            .iter()
            .find(|p| rewritten_map.contains_key(p))
        else {
            continue;
        };
        let Some(&new_parent) = rewritten_map.get(&old_parent) else {
            continue;
        };
        if new_parent == old_parent {
            continue;
        }
        let (rebased, renv, _) = kstore
            .rebase_commit_algebraic(
                &mut repo,
                &desc_oid,
                &old_parent,
                &new_parent,
                &actor,
                MutationCause::Restack,
                SameChangePolicy::Accept,
                &resolvers,
                emit_trailer,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
        kstore
            .pin_gc_keep_ref(&mut repo, &rebased)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &rebased);
        view.record_change_commit(
            &renv.change_uid.to_base32(),
            &rebased.to_hex(),
            Some(&desc_oid.to_hex()),
        );
        rewritten_map.insert(desc_oid, rebased);
        restacked_count += 1;
    }

    if !rewritten_map.contains_key(&from_oid) {
        let replacement = from_c
            .parents
            .first()
            .and_then(|fp| rewritten_map.get(fp).copied().or(Some(*fp)))
            .unwrap_or(folded_oid);
        rewritten_map.insert(from_oid, replacement);
    }

    let new_wc = match wc_oid {
        Some(w) if w == from_oid => {
            if from_is_desc_of_into {
                rewritten_map.get(&from_oid).copied().unwrap_or(folded_oid)
            } else {
                folded_oid
            }
        }
        Some(w) => rewritten_map.get(&w).copied().unwrap_or(w),
        None => folded_oid,
    };

    let rewrites: Vec<(Oid, Oid)> = rewritten_map.into_iter().collect();
    colocated::update_local_branches_pointing_at(&mut repo, &mut view, &rewrites)?;
    materialize_commit_to_worktree(&repo, &new_wc, wc_oid.as_ref())?;
    colocated::sync_colocated_head_and_index(&mut repo, &new_wc, head_branch_at_wc.as_deref())?;
    colocated::record_colocated_head_in_view(&repo, &mut view);

    let new_wc_env = kstore
        .get_or_synth_envelope(&repo, &new_wc)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    set_workspace_head(
        &mut view,
        &ws_id,
        &new_wc,
        Some(new_wc_env.change_uid.to_base32()),
    );

    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            &actor,
            &ws_id,
            vec!["arks".into(), "fold".into()],
            format!(
                "fold into k-{} (restacked {restacked_count})",
                &folded_uid[..8.min(folded_uid.len())]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "commit_oid": folded_oid.to_hex(),
                "change_uid": folded_uid,
                "from_oid": from_oid.to_hex(),
                "into_oid": into_oid.to_hex(),
                "working_copy_oid": new_wc.to_hex(),
                "restacked_descendants": restacked_count
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Folded into k-{} ({}); restacked {} descendant(s)",
            &folded_uid[..8.min(folded_uid.len())],
            &folded_oid.to_hex()[..8],
            restacked_count
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::Signature;

    fn test_oid(n: u64) -> Oid {
        Oid::from_hex(&format!("{n:040x}")).unwrap()
    }

    fn test_commit(parents: Vec<Oid>) -> Commit {
        let sig = Signature {
            name: "Dev".to_string(),
            email: "dev@example.com".to_string(),
            timestamp: 1_700_000_000,
            timezone: "+0000".to_string(),
        };
        Commit {
            tree: test_oid(999),
            parents,
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "test commit\n".to_string(),
        }
    }

    fn test_envelope(oid: &Oid, conflict_ref: Option<&str>) -> KineticEnvelope {
        let mut env = KineticEnvelope::new_draft(oid, ChangeUid::generate());
        env.conflict_ref = conflict_ref.map(ToOwned::to_owned);
        env
    }

    #[test]
    fn normalize_split_path_strips_prefixes_slashes_and_rejects_traversal() {
        assert_eq!(normalize_split_path("./a/b.txt").unwrap(), "a/b.txt");
        assert_eq!(
            normalize_split_path("././dir///sub//file.rs/").unwrap(),
            "dir/sub/file.rs"
        );
        assert_eq!(
            normalize_split_path(r"dir\sub\file.rs").unwrap(),
            "dir/sub/file.rs"
        );
        assert_eq!(normalize_split_path(r".\a\\.\\b.txt").unwrap(), "a/b.txt");
        assert_eq!(
            normalize_split_path("file..v2.txt").unwrap(),
            "file..v2.txt"
        );
        assert_eq!(normalize_split_path(".hidden").unwrap(), ".hidden");

        for invalid in [
            "",
            ".",
            "./",
            "./.",
            "///",
            "..",
            "../secret.txt",
            "a/../b.txt",
            "a/..",
            "/abs/path.txt",
            r"\abs\path.txt",
            "bad\0name.txt",
        ] {
            assert!(
                normalize_split_path(invalid).is_err(),
                "expected `{invalid:?}` to be rejected"
            );
        }
    }

    #[test]
    fn check_no_file_dir_collision_rejects_nested_file_under_file() {
        let mut clean = BTreeMap::new();
        clean.insert("dir/a.txt".to_string(), (TreeMode::File, test_oid(1)));
        clean.insert("dir/b.txt".to_string(), (TreeMode::File, test_oid(2)));
        clean.insert("root.txt".to_string(), (TreeMode::File, test_oid(3)));
        assert!(check_no_file_dir_collision(&clean).is_ok());

        let mut colliding = BTreeMap::new();
        colliding.insert("foo".to_string(), (TreeMode::File, test_oid(1)));
        colliding.insert("foo/bar/baz.txt".to_string(), (TreeMode::File, test_oid(2)));
        let err = check_no_file_dir_collision(&colliding)
            .unwrap_err()
            .to_string();
        assert!(err.contains("file/directory path collision"));
    }

    #[test]
    fn validate_split_target_fails_closed_on_conflicts_and_merge_commits() {
        let rev_oid = test_oid(10);
        let p1 = test_oid(1);
        let p2 = test_oid(2);

        let clean_root = test_commit(vec![]);
        let clean_linear = test_commit(vec![p1]);
        let clean_env = test_envelope(&rev_oid, None);
        assert!(validate_split_target(&clean_root, &clean_env).is_ok());
        assert!(validate_split_target(&clean_linear, &clean_env).is_ok());

        let conflicted_env = test_envelope(&rev_oid, Some("deadbeef"));
        let conflict_err = validate_split_target(&clean_linear, &conflicted_env)
            .unwrap_err()
            .to_string();
        assert!(conflict_err.contains("unresolved algebraic conflicts"));
        assert!(conflict_err.contains("arks conflict resolve"));

        let merge_commit = test_commit(vec![p1, p2]);
        let merge_err = validate_split_target(&merge_commit, &clean_env)
            .unwrap_err()
            .to_string();
        assert!(merge_err.contains("multi-parent merge commit"));
    }

    #[test]
    fn validate_fold_targets_fails_closed_on_conflicts_and_merge_commits() {
        let p1 = test_oid(1);
        let p2 = test_oid(2);
        let into_oid = test_oid(10);
        let from_oid = test_oid(20);
        let other_oid = test_oid(30);

        let into_linear = test_commit(vec![p1]);
        let from_adjacent = test_commit(vec![into_oid]);
        let into_clean_env = test_envelope(&into_oid, None);
        let from_clean_env = test_envelope(&from_oid, None);

        // Normal adjacent fold succeeds.
        assert!(
            validate_fold_targets(
                &from_oid,
                &from_adjacent,
                &from_clean_env,
                &into_oid,
                &into_linear,
                &into_clean_env,
            )
            .is_ok()
        );

        // Adjacent fold of a single-parent child onto a merge target preserves all merge parents.
        let into_merge = test_commit(vec![p1, p2]);
        assert!(
            validate_fold_targets(
                &from_oid,
                &from_adjacent,
                &from_clean_env,
                &into_oid,
                &into_merge,
                &into_clean_env,
            )
            .is_ok()
        );

        // Conflicted source fails closed.
        let from_conflicted_env = test_envelope(&from_oid, Some("conflict_src"));
        let err_src_conflict = validate_fold_targets(
            &from_oid,
            &from_adjacent,
            &from_conflicted_env,
            &into_oid,
            &into_linear,
            &into_clean_env,
        )
        .unwrap_err()
        .to_string();
        assert!(err_src_conflict.contains("unresolved algebraic conflicts"));
        assert!(err_src_conflict.contains("arks conflict resolve"));

        // Conflicted target fails closed.
        let into_conflicted_env = test_envelope(&into_oid, Some("conflict_dst"));
        let err_dst_conflict = validate_fold_targets(
            &from_oid,
            &from_adjacent,
            &from_clean_env,
            &into_oid,
            &into_linear,
            &into_conflicted_env,
        )
        .unwrap_err()
        .to_string();
        assert!(err_dst_conflict.contains("unresolved algebraic conflicts"));

        // Multi-parent merge source fails closed.
        let from_merge = test_commit(vec![into_oid, p2]);
        let err_from_merge = validate_fold_targets(
            &from_oid,
            &from_merge,
            &from_clean_env,
            &into_oid,
            &into_linear,
            &into_clean_env,
        )
        .unwrap_err()
        .to_string();
        assert!(err_from_merge.contains("multi-parent merge commit"));

        // Non-adjacent fold into a multi-parent merge target fails closed.
        let from_non_adjacent = test_commit(vec![other_oid]);
        let err_into_merge = validate_fold_targets(
            &from_oid,
            &from_non_adjacent,
            &from_clean_env,
            &into_oid,
            &into_merge,
            &into_clean_env,
        )
        .unwrap_err()
        .to_string();
        assert!(err_into_merge.contains("multi-parent merge commit"));
    }
}
