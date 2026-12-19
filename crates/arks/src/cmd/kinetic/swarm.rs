//! `arks swarm integrate <revset> --onto <target>`: Atomic Multi-Agent Swarm Fan-In (`K-Agent`).
//!
//! Composes `N` independent agent revisions onto `--onto <target>` via `K-Merge`:
//! - Squash mode (default): folds all non-ancestor revisions into one converged commit.
//! - Linear mode (`--linear` / `--preserve`, or `.arks/policy.toml` `[trunk] integrate = "linear"`):
//!   replays each revision onto `<target>` in order, preserving subject, body, author, and `ChangeUid`.
//!   `--preserve` is a second spelling of `--linear`, not a third mode: both report `linear`, and
//!   neither keeps object IDs or merge structure (every source commit is re-created with one parent).
//! - Genuine overlapping edits produce a non-blocking Clean-Git-projected conflicted
//!   commit (`git fsck --full --strict` pure) PLUS structured Conflict Delegation Tickets,
//!   and the entire wave is reversible in one command via `arks undo`.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §9.4,
//! `.spec/sot/arks-kinetic-virtual-lanes.sot.md` §3.5.

use crate::cmd::kinetic::user_staging::UserStaging;
use crate::cmd::kinetic::{
    build_revset_ctx, colocated, default_actor, default_author_signature, default_signature,
    flatten_tree_local, load_view_and_dag, materialize_commit_to_worktree_diff,
    on_disk_entry_matches, open_kinetic_and_sync, resolve_single_rev, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use crate::util::work_tree;
use arks_kinetic::{
    ActorKind, ChangeUid, ConflictExpr, GitlinkAncestorFn, GitlinkMergePolicy, KineticCommitSpec,
    ProvenanceHeader, RefState, ResolverRegistry, SameChangePolicy, Visibility, WorkspaceView,
    atomic::sha256_hex, load_workspace_record, merge_trees_algebraic_with_gitlink_policy,
    strip_change_id_trailers,
};
use arks_object::{Commit, TreeMode};
use arks_oid::{Oid, OidKind};
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_revset::{RevsetError, evaluate};
use serde::Serialize;
use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

/// Machine-readable delegation ticket emitted when swarm agents overlap on the same lines/path.
#[derive(Debug, Clone, Serialize)]
pub struct ConflictDelegationTicket {
    pub ticket_id: String,
    pub path: String,
    pub kind: String,
    pub integration_commit_oid: String,
    pub competing_change_uids: Vec<String>,
}

/// Candidate revision skipped because it was already an ancestor of `--onto`, or because
/// `--onto` already held its change.
#[derive(Debug, Clone, Serialize)]
pub struct SkippedRevision {
    pub id: String,
    pub commit_oid: String,
    pub reason: String,
}

/// Per-commit metadata emitted when integrating in `--linear` / `--preserve` mode.
#[derive(Debug, Clone, Serialize)]
pub struct IntegratedCommitSummary {
    pub commit_oid: String,
    pub source_commit_oid: String,
    pub change_uid: String,
    pub subject: String,
}

const SWARM_HELP: &str = "\
Usage: arks swarm integrate <revset|ids...> --onto <target> [--linear|--preserve|--squash] [-m <msg> | --message-from <rev>] [--attach-head|--no-attach-head] [--delete-bookmarks] [--delete-lane] [--abandon-drafts] [--gitlink-ff] [--actor <id>] [--allow-conflicts] [--no-verify|-n] [--json]

Atomically fold or replay N parallel agent revisions onto `<target>` via algebraic K-Merge
(also `arks kinetic swarm`; distinct from `arks agent` LLM review bot).

Subcommands:
  integrate <revset|ids...> --onto <target> [--linear|--preserve|--squash] [-m <msg> | --message-from <rev>] [--attach-head|--no-attach-head] [--delete-bookmarks] [--delete-lane] [--abandon-drafts] [--actor <id>] [--allow-conflicts] [--no-verify|-n] [--json]

Integration modes (pick at most one; `--squash` is the default unless `.arks/policy.toml`
sets `[trunk] integrate = \"linear\"`):
  --squash    Fold all integrated revisions into one new commit on `<target>`; `-m` or
              `--message-from <rev>` sets its message (default: a summary listing the
              integrated commit subjects).
  --linear    Replay each integrated commit onto `<target>` in order, one commit per
              source commit, keeping its subject, body, author, and change id. Each is
              re-created with a single parent (no merge commits), so source object IDs
              are not kept; `--json` lists the results under `integrated_commits` with
              their `source_commit_oid`.
  --preserve  Same mode as `--linear` (a second spelling). It preserves the per-commit
              metadata listed above, not object IDs or merge structure, and the result
              is reported as `linear`.

Exit codes:
  0  Target `<target>` updated cleanly (or landed with `--allow-conflicts`)
  3  Conflicts prevented updating `<target>` (delegation tickets emitted; inspect with `arks conflict list` / `arks conflict inspect <oid>`, resolve and re-integrate, roll back with `arks undo`, or force-land with `--allow-conflicts`)";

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

fn commit_subject(repo: &Repository, oid: &Oid) -> String {
    repo.get_object(oid)
        .ok()
        .and_then(|raw| Commit::decode(&raw.payload).ok())
        .and_then(|c| c.message.lines().next().map(str::to_string))
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| oid.to_hex())
}

fn emit_tickets(
    manifest: &arks_kinetic::ConflictManifest,
    commit_oid: &Oid,
    competing_uids: &[String],
    out: &mut Vec<ConflictDelegationTicket>,
) {
    for pc in &manifest.paths {
        let tid_seed = format!("{}:{}:{}", commit_oid.to_hex(), pc.path, pc.kind);
        let ticket_id = format!("tkt-{}", &sha256_hex(tid_seed.as_bytes())[..12]);
        out.push(ConflictDelegationTicket {
            ticket_id,
            path: pc.path.clone(),
            kind: pc.kind.clone(),
            integration_commit_oid: commit_oid.to_hex(),
            competing_change_uids: competing_uids.to_vec(),
        });
    }
}

fn collect_unintegrated_chain(
    repo: &Repository,
    tip: Oid,
    integrated_ancestors: &std::collections::HashSet<Oid>,
) -> Vec<Oid> {
    let mut chain = Vec::new();
    let mut visited = std::collections::HashSet::new();
    let mut cur = tip;
    for _ in 0..4096 {
        if integrated_ancestors.contains(&cur) || !visited.insert(cur) {
            break;
        }
        chain.push(cur);
        let Ok(raw) = repo.get_object(&cur) else {
            break;
        };
        let Ok(commit) = Commit::decode(&raw.payload) else {
            break;
        };
        let Some(&parent) = commit.parents.first() else {
            break;
        };
        cur = parent;
    }
    chain.reverse();
    chain
}

fn worktree_entry_matches(
    repo: &Repository,
    wt: &Path,
    rel: &str,
    mode: TreeMode,
    blob_oid: &Oid,
) -> CliResult<bool> {
    if mode == TreeMode::Gitlink {
        return Ok(true);
    }
    let full = wt.join(rel);
    let payload = repo.get_object(blob_oid)?.payload;
    if on_disk_entry_matches(&full, mode, &payload) {
        return Ok(true);
    }
    if mode == TreeMode::Symlink {
        return Ok(false);
    }
    let Ok(meta) = std::fs::symlink_metadata(&full) else {
        return Ok(false);
    };
    if !meta.file_type().is_file() {
        return Ok(false);
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let is_exec = (meta.permissions().mode() & 0o111) != 0;
        if is_exec != (mode == TreeMode::Executable) {
            return Ok(false);
        }
    }
    let Ok(raw) = std::fs::read(&full) else {
        return Ok(false);
    };
    let normalized = crate::cmd::core::normalize_checkin_bytes(repo, wt, rel, Some(blob_oid), &raw)
        .unwrap_or(raw);
    Ok(normalized == payload)
}

fn check_and_preserve_worktree_for_integrate(
    repo: &Repository,
    prev_wc: Option<&Oid>,
    target_commit: &Oid,
) -> CliResult<()> {
    let Ok(wt) = work_tree(repo) else {
        return Ok(());
    };
    if !wt.is_dir() {
        return Ok(());
    }
    let oid_kind = match repo.object_format() {
        arks_hash::ObjectFormat::Sha1 => OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => OidKind::Sha256,
    };
    let target_raw = repo.get_object(target_commit)?;
    let target_c = Commit::decode(&target_raw.payload)?;
    let target_files = flatten_tree_local(repo, oid_kind, target_c.tree)?;

    let prev_files: BTreeMap<String, (TreeMode, Oid)> = if let Some(prev) = prev_wc
        && let Ok(prev_raw) = repo.get_object(prev)
        && let Ok(prev_c) = Commit::decode(&prev_raw.payload)
    {
        flatten_tree_local(repo, oid_kind, prev_c.tree)?
    } else {
        BTreeMap::new()
    };

    let mut changed: BTreeSet<&str> = BTreeSet::new();
    for (p, prev_entry) in &prev_files {
        if target_files.get(p) != Some(prev_entry) {
            changed.insert(p.as_str());
        }
    }
    for (p, target_entry) in &target_files {
        if prev_files.get(p) != Some(target_entry) {
            changed.insert(p.as_str());
        }
    }

    let mut collisions = Vec::new();
    for rel in changed {
        let full = wt.join(rel);
        let exists_on_disk = std::fs::symlink_metadata(&full).is_ok();
        match (prev_files.get(rel), target_files.get(rel)) {
            (Some((pm, po)), Some((tm, to))) => {
                if !exists_on_disk {
                    collisions.push(rel.to_string());
                } else {
                    let matches_prev = worktree_entry_matches(repo, &wt, rel, *pm, po)?;
                    let matches_target = worktree_entry_matches(repo, &wt, rel, *tm, to)?;
                    if !matches_prev && !matches_target {
                        collisions.push(rel.to_string());
                    }
                }
            }
            (None, Some((tm, to))) => {
                if exists_on_disk && !worktree_entry_matches(repo, &wt, rel, *tm, to)? {
                    collisions.push(rel.to_string());
                }
            }
            (Some((pm, po)), None) => {
                if exists_on_disk && !worktree_entry_matches(repo, &wt, rel, *pm, po)? {
                    collisions.push(rel.to_string());
                }
            }
            (None, None) => {}
        }
    }

    if !collisions.is_empty() {
        return Err(CliError::Msg(format!(
            "Your local changes to the following files would be overwritten by swarm integrate:\n  {}\nPlease commit your changes or stash them before you integrate.",
            collisions.join("\n  ")
        )));
    }
    Ok(())
}

/// Refuse to move a branch that another worktree has checked out (#979).
///
/// `integrate` updates the index and files of the worktree it runs in. A
/// different worktree holding the target branch would keep its old index and
/// files under the moved ref, so its next commit would revert the integrated
/// change. Stock Git refuses the same move (`git branch -f`, `git fetch . x:y`:
/// <https://git-scm.com/docs/git-branch>, <https://git-scm.com/docs/git-worktree>).
fn canonicalize_onto_target(repo: &Repository, onto: &str) -> (String, Option<String>) {
    if onto == "HEAD" || onto == "@" {
        return match repo.head_target() {
            Ok(RefTarget::Symbolic(sym)) => (sym.clone(), Some(sym)),
            _ => ("detached:HEAD".to_string(), None),
        };
    }
    if onto.starts_with("refs/") {
        return (onto.to_string(), Some(onto.to_string()));
    }
    if onto.starts_with("heads/") || onto.starts_with("tags/") || onto.starts_with("remotes/") {
        let canonical = format!("refs/{onto}");
        return (canonical.clone(), Some(canonical));
    }
    let branch_ref = format!("refs/heads/{onto}");
    if repo.refs().read(&branch_ref).is_ok() {
        (branch_ref.clone(), Some(branch_ref))
    } else {
        (branch_ref, None)
    }
}

fn refuse_onto_branch_checked_out_elsewhere(
    repo: &arks_repo::Repository,
    onto: &str,
) -> CliResult<()> {
    let branch = onto.strip_prefix("refs/heads/").unwrap_or(onto);
    if repo.refs().read(&format!("refs/heads/{branch}")).is_err() {
        return Ok(());
    }
    let same = |a: &std::path::Path, b: &std::path::Path| {
        a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(x), Ok(y)) if x == y)
    };
    let elsewhere = crate::cmd::kinetic::bookmark::find_checked_out_worktrees(repo, branch)
        .into_iter()
        .find(|(_, admin_dir)| !same(admin_dir, repo.git_dir()));
    match elsewhere {
        Some((path, _)) => {
            let path = path.trim_start_matches(r"\\?\");
            Err(CliError::Msg(format!(
                "refusing to integrate onto `{branch}`: it is checked out at `{path}`, whose index and files would be left behind the moved branch; run `arks swarm integrate ... --onto {branch}` from that worktree, or check out another branch there first"
            )))
        }
        None => Ok(()),
    }
}

fn cmd_swarm_integrate(args: &[String]) -> CliResult<()> {
    colocated::preflight_mutation("swarm integrate")?;
    if !args.iter().any(|a| a == "-h" || a == "--help")
        && let Ok(repo) = crate::util::open_repo()
        && let Some(msg) =
            arks_kinetic::lanes::apply_conflict::apply_conflict_refusal(&repo, "integrate")
    {
        return Err(CliError::Msg(msg));
    }

    let mut spec_tokens: Vec<String> = Vec::new();
    let mut onto_target: Option<String> = None;
    let mut actor_arg: Option<String> = None;
    let mut allow_conflicts = false;
    let mut linear_flag = false;
    let mut squash_flag = false;
    let mut custom_msg_parts: Vec<String> = Vec::new();
    let mut allow_empty_message = false;
    let mut message_from: Option<String> = None;
    let mut delete_bookmarks = false;
    let mut delete_lanes = false;
    let mut attach_head_flag = false;
    let mut no_attach_head_flag = false;
    let mut abandon_drafts = false;
    let mut gitlink_ff = false;
    let mut no_verify = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--onto" if i + 1 < args.len() => {
                onto_target = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--onto=") => {
                onto_target = Some(s["--onto=".len()..].to_string());
                i += 1;
            }
            "--actor" if i + 1 < args.len() => {
                actor_arg = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--actor=") => {
                actor_arg = Some(s["--actor=".len()..].to_string());
                i += 1;
            }
            "-m" | "--message" if i + 1 < args.len() => {
                custom_msg_parts.push(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--message=") => {
                custom_msg_parts.push(s["--message=".len()..].to_string());
                i += 1;
            }
            "--allow-empty-message" => {
                allow_empty_message = true;
                i += 1;
            }
            "--message-from" if i + 1 < args.len() => {
                message_from = Some(args[i + 1].clone());
                i += 2;
            }
            s if s.starts_with("--message-from=") => {
                message_from = Some(s["--message-from=".len()..].to_string());
                i += 1;
            }
            "--linear" | "--preserve" => {
                linear_flag = true;
                i += 1;
            }
            "--squash" => {
                squash_flag = true;
                i += 1;
            }
            "--allow-conflicts" => {
                allow_conflicts = true;
                i += 1;
            }
            "--delete-bookmarks" => {
                delete_bookmarks = true;
                i += 1;
            }
            "--delete-lane" | "--delete-lanes" => {
                delete_lanes = true;
                i += 1;
            }
            "--attach-head" => {
                attach_head_flag = true;
                i += 1;
            }
            "--no-attach-head" => {
                no_attach_head_flag = true;
                i += 1;
            }
            "--abandon-drafts" => {
                abandon_drafts = true;
                i += 1;
            }
            "--gitlink-ff" => {
                gitlink_ff = true;
                i += 1;
            }
            "--no-verify" | "-n" => {
                no_verify = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            "--" => {
                spec_tokens.extend(args[i + 1..].iter().cloned());
                break;
            }
            other if !other.starts_with('-') => {
                spec_tokens.push(other.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected flag `{other}` for `arks swarm integrate`"
                )));
            }
        }
    }

    if linear_flag && squash_flag {
        return Err(CliError::Usage(
            "`--linear`/`--preserve` and `--squash` cannot be combined".into(),
        ));
    }
    if attach_head_flag && no_attach_head_flag {
        return Err(CliError::Usage(
            "`--attach-head` and `--no-attach-head` cannot be combined".into(),
        ));
    }
    let custom_message = if custom_msg_parts.is_empty() {
        None
    } else {
        let joined: String = custom_msg_parts
            .iter()
            .map(|p| p.trim_end_matches(['\r', '\n']))
            .collect::<Vec<_>>()
            .join("\n\n");
        if joined.trim().is_empty() && !allow_empty_message {
            return Err(CliError::Msg(
                "Aborting commit due to empty commit message.".into(),
            ));
        }
        Some(joined)
    };
    if custom_message.is_some() && message_from.is_some() {
        return Err(CliError::Usage(
            "`-m`/`--message` and `--message-from` cannot be combined".into(),
        ));
    }
    if linear_flag && (custom_message.is_some() || message_from.is_some()) {
        return Err(CliError::Usage(
            "`-m`/`--message` and `--message-from` only apply to squash integration".into(),
        ));
    }

    let onto = onto_target.ok_or_else(|| {
        CliError::Usage("`arks swarm integrate <revset> --onto <target>` requires `--onto`".into())
    })?;
    if spec_tokens.is_empty() {
        return Err(CliError::Usage(
            "`arks swarm integrate` requires a revset expression or sandbox/commit ids".into(),
        ));
    }

    // Serialise integrates sharing the same target ref across sibling worktrees AND
    // integrates sharing this checkout (#1018). Strict lock order: `RefTarget` before `Worktree`.
    let lock_repo = crate::util::open_repo()?;
    let (target_lock_ref, canonical_branch_ref) = canonicalize_onto_target(&lock_repo, &onto);
    let _ref_target_lock = arks_kinetic::acquire_ref_target_lock(
        lock_repo.common_dir(),
        &target_lock_ref,
        "swarm integrate",
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;
    let _integrate_lock = arks_kinetic::acquire_worktree_lock(
        lock_repo.common_dir(),
        &arks_kinetic::worktree_id_for_repo(&lock_repo),
        "swarm integrate",
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let wt_opt = work_tree(&repo).ok();
    let hooks_cfg_enabled = crate::cmd::hooks::hooks_enabled_in_config(&repo);
    if let Some(ref wt_dir) = wt_opt {
        crate::cmd::policy::enforce_require_hooks_runtime(
            wt_dir,
            "swarm integrate",
            !hooks_cfg_enabled,
        )?;
    }
    let skip_hooks = no_verify || !hooks_cfg_enabled;

    let trunk_policy = wt_opt
        .as_deref()
        .and_then(|wt| arks_config::RepoPolicy::discover(wt).ok().flatten())
        .map(|p| p.trunk);
    let policy_integrate = trunk_policy.as_ref().and_then(|t| t.integrate.clone());
    let policy_attach_head = trunk_policy.as_ref().and_then(|t| t.attach_head);
    let use_linear = if linear_flag {
        true
    } else if squash_flag || custom_message.is_some() || message_from.is_some() {
        false
    } else {
        policy_integrate.as_deref() == Some("linear")
    };
    let mode_label = if use_linear { "linear" } else { "squash" };

    let onto_check_target = canonical_branch_ref.as_deref().unwrap_or(&onto);
    refuse_onto_branch_checked_out_elsewhere(&repo, onto_check_target)?;

    let (heads, mut view, dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = colocated::workspace_id_for_repo(&repo);
    let target_oid = resolve_single_rev(&onto, &repo, &kstore, &dag, &view)?;
    let target_anc = dag.ancestors_of(&[target_oid.to_hex()]);

    // Resolve candidate agent commits from revset expression OR comma/space-separated ids.
    let mut raw_candidates: Vec<(Option<String>, Oid)> = Vec::new();
    let mut seen_hex = std::collections::BTreeSet::new();

    let joined = spec_tokens.join(" ");
    let ctx = build_revset_ctx(&repo, &kstore, &dag, &view);
    if spec_tokens.len() == 1 && !joined.contains(',') {
        match evaluate(&joined, &ctx) {
            Ok(eval_oids) => {
                for oid in eval_oids {
                    if seen_hex.insert(oid.to_hex()) {
                        raw_candidates.push((None, oid));
                    }
                }
            }
            Err(e @ RevsetError::AmbiguousPrefix(_)) => {
                return Err(CliError::Msg(e.to_string()));
            }
            Err(_) => {}
        }
    }
    if raw_candidates.is_empty() {
        for raw in spec_tokens
            .iter()
            .flat_map(|t| t.split(','))
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            let resolved = if let Ok(ws) = load_workspace_record(kstore.common_dir(), raw) {
                Oid::from_hex(&ws.current_commit_oid).map_err(|e| CliError::Msg(e.to_string()))?
            } else if let Ok(lane) = arks_kinetic::load_lane(kstore.common_dir(), raw) {
                if lane.head_commit_oid == lane.base_commit_oid {
                    return Err(CliError::Msg(format!(
                        "lane `{raw}` has no committed changes yet (head == base); run `arks lane commit {raw}` before integrating"
                    )));
                }
                Oid::from_hex(&lane.head_commit_oid).map_err(|e| CliError::Msg(e.to_string()))?
            } else {
                resolve_single_rev(raw, &repo, &kstore, &dag, &view)?
            };
            if seen_hex.insert(resolved.to_hex()) {
                raw_candidates.push((Some(raw.to_string()), resolved));
            }
        }
    }

    let mut agent_oids: Vec<Oid> = Vec::new();
    let mut skipped: Vec<SkippedRevision> = Vec::new();
    for (label, oid) in raw_candidates {
        if oid == target_oid || target_anc.contains(&oid.to_hex()) {
            skipped.push(SkippedRevision {
                id: label.unwrap_or_else(|| oid.to_hex()),
                commit_oid: oid.to_hex(),
                reason: "already-ancestor".to_string(),
            });
        } else {
            agent_oids.push(oid);
        }
    }

    if agent_oids.is_empty() {
        if skipped.is_empty() {
            return Err(CliError::Msg(
                "no candidate agent revisions matched for swarm integration".into(),
            ));
        }
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": true,
                    "mode": mode_label,
                    "integrated_count": 0,
                    "integrated_commit_oid": target_oid.to_hex(),
                    "has_conflicts": false,
                    "updated_ref": serde_json::Value::Null,
                    "head_attached": serde_json::Value::Null,
                    "updated_bookmarks": [],
                    "deleted_bookmarks": [],
                    "abandoned_drafts": [],
                    "delegation_tickets": [],
                    "skipped": skipped,
                    "op_id": serde_json::Value::Null,
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            println!(
                "All {} candidate revision(s) are already ancestors of {onto}; nothing to integrate.",
                skipped.len()
            );
        }
        return Ok(());
    }

    let actor = actor_arg.unwrap_or_else(default_actor);
    let ts_ms = arks_kinetic::atomic::now_ms();
    let format = repo.object_format();
    let oid_kind = match format {
        arks_hash::ObjectFormat::Sha1 => arks_oid::OidKind::Sha1,
        arks_hash::ObjectFormat::Sha256 => arks_oid::OidKind::Sha256,
    };

    if let Some(ref wt_dir) = wt_opt
        && crate::cmd::kinetic::lane::is_lane_lease_required(&repo, wt_dir)
    {
        let all_lanes = arks_kinetic::list_lanes(repo.common_dir()).unwrap_or_default();
        let active_leases = arks_lease::IntentLeaseStore::open(repo.common_dir())
            .map_err(|e| CliError::Msg(e.to_string()))?
            .list_active();
        for cand_oid in &agent_oids {
            let cand_commit = Commit::decode(&repo.get_object(cand_oid)?.payload)?;
            let parent_flat = if let Some(&parent_oid) = cand_commit.parents.first() {
                let p_commit = Commit::decode(&repo.get_object(&parent_oid)?.payload)?;
                crate::cmd::kinetic::flatten_tree_local(&repo, oid_kind, p_commit.tree)?
            } else {
                std::collections::BTreeMap::new()
            };
            let cand_flat =
                crate::cmd::kinetic::flatten_tree_local(&repo, oid_kind, cand_commit.tree)?;
            let changed_set: std::collections::BTreeSet<String> = parent_flat
                .keys()
                .chain(cand_flat.keys())
                .filter(|p| parent_flat.get(*p) != cand_flat.get(*p))
                .cloned()
                .collect();
            let changed_paths: Vec<String> = changed_set.into_iter().collect();

            if let Some(lane) = all_lanes
                .iter()
                .find(|l| l.head_commit_oid == cand_oid.to_hex())
            {
                crate::cmd::kinetic::lane::enforce_lane_lease_fencing(
                    &repo,
                    wt_dir,
                    &lane.name,
                    &changed_paths,
                )?;
            } else {
                for path in &changed_paths {
                    let covering: Vec<&arks_lease::IntentLeaseRecord> = active_leases
                        .iter()
                        .filter(|r| crate::cmd::kinetic::lane::lease_covers_path(r, path))
                        .collect();
                    if let Some(other) = covering.iter().find(|r| r.holder != actor) {
                        return Err(CliError::Msg(
                            crate::cmd::kinetic::lane::format_lease_held_error(other),
                        ));
                    }
                    if !covering.iter().any(|r| r.holder == actor) {
                        return Err(CliError::Msg(format!(
                            "require_lease denied: actor `{actor}` does not hold an active lease for `{path}`"
                        )));
                    }
                }
            }
        }
    }
    let resolvers = ResolverRegistry::default();
    let sig = default_signature(&repo);
    let emit_trailer = colocated::should_emit_change_id_trailer(&repo);

    let mut tickets = Vec::new();
    let mut integrated_commits: Vec<IntegratedCommitSummary> = Vec::new();
    let mut source_to_integrated: std::collections::HashMap<Oid, (Oid, String)> =
        std::collections::HashMap::new();
    // Source commits skipped because the target already held their change, mapped to
    // the target tip they were replayed against.
    let mut already_landed: std::collections::HashMap<Oid, Oid> = std::collections::HashMap::new();
    let final_oid: Oid;
    let final_uid: String;
    let mut has_conflicts = false;
    let integrated_count: usize;

    let common_dir_for_gitlink = repo.common_dir().to_path_buf();
    let wt_for_gitlink = work_tree(&repo).ok();
    let gitlink_policy = if gitlink_ff {
        GitlinkMergePolicy::AncestorFastForward
    } else {
        GitlinkMergePolicy::FailClosed
    };
    let gitlink_anc = |subpath: &str, older: &Oid, newer: &Oid| {
        arks_kinetic::is_submodule_commit_ancestor(
            &common_dir_for_gitlink,
            wt_for_gitlink.as_deref(),
            subpath,
            older,
            newer,
        )
    };
    let gitlink_anc_opt = gitlink_ff.then_some(&gitlink_anc as GitlinkAncestorFn<'_>);

    if use_linear {
        let mut current_tip = target_oid;
        let mut last_uid = kstore
            .get_or_synth_envelope(&repo, &target_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?
            .change_uid;
        let mut anc_oids: std::collections::HashSet<Oid> = target_anc
            .iter()
            .filter_map(|h| Oid::from_hex(h).ok())
            .collect();
        anc_oids.insert(target_oid);

        for cand_oid in &agent_oids {
            let chain = collect_unintegrated_chain(&repo, *cand_oid, &anc_oids);
            for src_oid in chain {
                let src_raw = repo.get_object(&src_oid)?;
                let src_commit = Commit::decode(&src_raw.payload)?;
                let src_env = kstore
                    .get_or_synth_envelope(&repo, &src_oid)
                    .map_err(|e| CliError::Msg(e.to_string()))?;

                let base_expr = src_commit
                    .parents
                    .first()
                    .and_then(|p| kstore.commit_tree_expr(&repo, p).ok())
                    .unwrap_or_else(|| ConflictExpr::resolved(None));
                let cur_tip_expr = kstore
                    .commit_tree_expr(&repo, &current_tip)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
                let src_expr = kstore
                    .commit_tree_expr(&repo, &src_oid)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
                let merged_expr = ConflictExpr::merge(&base_expr, &cur_tip_expr, &src_expr);
                let outcome = merge_trees_algebraic_with_gitlink_policy(
                    repo.store_mut(),
                    format,
                    &merged_expr,
                    SameChangePolicy::Accept,
                    &resolvers,
                    gitlink_policy,
                    gitlink_anc_opt,
                )
                .map_err(|e| CliError::Msg(e.to_string()))?;

                if outcome
                    .conflict_manifest
                    .as_ref()
                    .is_some_and(|m| !m.is_empty())
                {
                    has_conflicts = true;
                }

                // A commit whose change the target already holds replays to the tip's own
                // tree (a cherry-picked or rebased copy landed first). Skip it, as
                // `git rebase` drops already-applied patches, instead of adding an empty
                // duplicate. A commit that was empty to begin with is kept (#905).
                let replay_is_noop = outcome
                    .conflict_manifest
                    .as_ref()
                    .is_none_or(|m| m.is_empty())
                    && commit_tree_of(&repo, &current_tip) == Some(outcome.git_tree_oid);
                let source_was_empty = src_commit
                    .parents
                    .first()
                    .and_then(|p| commit_tree_of(&repo, p))
                    == Some(src_commit.tree);
                if replay_is_noop && !source_was_empty {
                    skipped.push(SkippedRevision {
                        id: src_oid.to_hex(),
                        commit_oid: src_oid.to_hex(),
                        reason: format!("change already in `{onto}`"),
                    });
                    already_landed.insert(src_oid, current_tip);
                    anc_oids.insert(src_oid);
                    continue;
                }

                let mut msg = if emit_trailer {
                    src_commit.message.clone()
                } else {
                    strip_change_id_trailers(&src_commit.message)
                };
                if !skip_hooks {
                    let temp_idx = crate::cmd::hooks::build_temp_index_for_tree(
                        &repo,
                        wt_opt.as_deref(),
                        &outcome.git_tree_oid,
                    )?;
                    let idx_arg = std::ffi::OsString::from(crate::cmd::hooks::shell_path_arg(
                        temp_idx.path(),
                    ));
                    let envs = [
                        ("GIT_INDEX_FILE", idx_arg.as_os_str()),
                        ("ARKS_SWARM_ONTO", std::ffi::OsStr::new(&onto)),
                    ];
                    crate::cmd::hooks::run_sync_hook_with_env(
                        &repo,
                        false,
                        "pre-commit",
                        &[],
                        None,
                        &envs,
                    )?;
                    crate::cmd::hooks::run_prepare_commit_msg_hook_with_env(
                        &repo, false, &mut msg, "message", None, &envs,
                    )?;
                    crate::cmd::hooks::run_commit_msg_hook_with_env(&repo, false, &mut msg, &envs)?;
                }
                let subject = msg
                    .lines()
                    .next()
                    .unwrap_or("")
                    .trim_end_matches('\r')
                    .to_string();

                let mut preds = src_env.predecessors.clone();
                preds.push(arks_kinetic::MutationEdge {
                    old_commit_oid: src_oid.to_hex(),
                    cause: arks_kinetic::MutationCause::Converge,
                    timestamp_ms: ts_ms,
                    actor: actor.clone(),
                });
                let prov = src_env.provenance.or_else(|| {
                    Some(ProvenanceHeader {
                        actor_kind: ActorKind::Agent,
                        actor_id: actor.clone(),
                        session_id: Some(actor.clone()),
                        task_ref: Some("swarm-linear".into()),
                        intent_summary: Some(format!(
                            "linear K-Merge replay of {}",
                            src_oid.to_hex()
                        )),
                        attestation_oids: Vec::new(),
                    })
                });

                let (new_oid, new_env) = colocated::create_kinetic_commit_honoring_gpgsign(
                    &mut repo,
                    &kstore,
                    KineticCommitSpec {
                        tree_oid: outcome.git_tree_oid,
                        parents: vec![current_tip],
                        author: src_commit.author,
                        committer: sig.clone(),
                        message: msg,
                        change_uid: src_env.change_uid,
                        predecessors: preds,
                        conflict_manifest: outcome.conflict_manifest.clone(),
                        provenance: prov,
                        visibility: Visibility::Draft,
                        emit_change_id_trailer: emit_trailer,
                    },
                    None,
                )?;
                kstore
                    .pin_gc_keep_ref(&mut repo, &new_oid)
                    .map_err(|e| CliError::Msg(e.to_string()))?;
                colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &new_oid);

                let uid_b32 = new_env.change_uid.to_base32();
                view.record_change_commit(&uid_b32, &new_oid.to_hex(), Some(&src_oid.to_hex()));

                if let Some(ref manifest) = outcome.conflict_manifest {
                    emit_tickets(
                        manifest,
                        &new_oid,
                        std::slice::from_ref(&uid_b32),
                        &mut tickets,
                    );
                }

                integrated_commits.push(IntegratedCommitSummary {
                    commit_oid: new_oid.to_hex(),
                    source_commit_oid: src_oid.to_hex(),
                    change_uid: uid_b32.clone(),
                    subject,
                });
                source_to_integrated.insert(src_oid, (new_oid, uid_b32));
                anc_oids.insert(src_oid);
                anc_oids.insert(new_oid);
                current_tip = new_oid;
                last_uid = new_env.change_uid;
            }
        }
        final_oid = current_tip;
        final_uid = last_uid.to_base32();
        integrated_count = integrated_commits.len();
    } else {
        // Algebraic N-way fan-in: fold every agent stack delta `(tree(A_i) - tree(merge_base(target, A_i)))`
        // onto `target_oid` so multi-commit agent stacks preserve all intermediate commits.
        let mut acc_expr = kstore
            .commit_tree_expr(&repo, &target_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let mut integrated_uids: Vec<String> = Vec::new();
        let mut predecessors: Vec<arks_kinetic::MutationEdge> =
            Vec::with_capacity(agent_oids.len());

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

        let outcome = merge_trees_algebraic_with_gitlink_policy(
            repo.store_mut(),
            format,
            &acc_expr,
            SameChangePolicy::Accept,
            &resolvers,
            gitlink_policy,
            gitlink_anc_opt,
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

        has_conflicts = outcome
            .conflict_manifest
            .as_ref()
            .is_some_and(|m| !m.is_empty());

        let mut commit_message = if let Some(msg) = custom_message {
            let trimmed = msg.trim_end_matches(['\r', '\n']);
            if trimmed.trim().is_empty() {
                String::new()
            } else {
                format!("{trimmed}\n")
            }
        } else if let Some(ref src_rev) = message_from {
            let msg_oid = resolve_single_rev(src_rev, &repo, &kstore, &dag, &view)?;
            let raw = repo.get_object(&msg_oid)?;
            let c = Commit::decode(&raw.payload)?;
            strip_change_id_trailers(&c.message)
        } else {
            let mut body = format!(
                "swarm: integrate {} agent revision(s) onto {}\n\n",
                agent_oids.len(),
                onto
            );
            for (oid, uid) in agent_oids.iter().zip(integrated_uids.iter()) {
                let subj = commit_subject(&repo, oid);
                let short_oid = &oid.to_hex()[..8.min(oid.to_hex().len())];
                let short_uid = &uid[..8.min(uid.len())];
                body.push_str(&format!("- {subj} ({short_oid}, change {short_uid})\n"));
            }
            body
        };

        if !skip_hooks {
            let temp_idx = crate::cmd::hooks::build_temp_index_for_tree(
                &repo,
                wt_opt.as_deref(),
                &outcome.git_tree_oid,
            )?;
            let idx_arg =
                std::ffi::OsString::from(crate::cmd::hooks::shell_path_arg(temp_idx.path()));
            let envs = [
                ("GIT_INDEX_FILE", idx_arg.as_os_str()),
                ("ARKS_SWARM_ONTO", std::ffi::OsStr::new(&onto)),
            ];
            crate::cmd::hooks::run_sync_hook_with_env(
                &repo,
                false,
                "pre-commit",
                &[],
                None,
                &envs,
            )?;
            crate::cmd::hooks::run_prepare_commit_msg_hook_with_env(
                &repo,
                false,
                &mut commit_message,
                "message",
                None,
                &envs,
            )?;
            crate::cmd::hooks::run_commit_msg_hook_with_env(
                &repo,
                false,
                &mut commit_message,
                &envs,
            )?;
        }

        let author_sig = default_author_signature(&repo);
        let wave_uid = ChangeUid::generate();
        let (integrated_oid, integrated_env) = colocated::create_kinetic_commit_honoring_gpgsign(
            &mut repo,
            &kstore,
            KineticCommitSpec {
                tree_oid: outcome.git_tree_oid,
                parents: vec![target_oid],
                author: author_sig,
                committer: sig,
                message: commit_message,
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
            None,
        )?;
        kstore
            .pin_gc_keep_ref(&mut repo, &integrated_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        colocated::mirror_commit_history_note_best_effort(&mut repo, &kstore, &integrated_oid);

        if let Some(ref manifest) = outcome.conflict_manifest {
            emit_tickets(manifest, &integrated_oid, &integrated_uids, &mut tickets);
        }

        final_oid = integrated_oid;
        final_uid = integrated_env.change_uid.to_base32();
        for oid in &agent_oids {
            source_to_integrated.insert(*oid, (integrated_oid, final_uid.clone()));
        }
        view.change_index
            .insert(final_uid.clone(), vec![final_oid.to_hex()]);
        integrated_count = agent_oids.len();
    }

    let landed = !has_conflicts || allow_conflicts;

    // Advance target branch ref when clean (or when `--allow-conflicts` is explicitly passed)
    // and keep colocated HEAD + `.git/index` synchronized ONLY when the target branch is checked
    // out in this worktree (or `--attach-head` / policy opts into attaching HEAD).
    let mut updated_ref: Option<String> = None;
    let mut head_attached: Option<String> = None;
    let mut worktree_updated = false;
    let mut updated_bookmarks: Vec<String> = Vec::new();
    let mut deleted_bookmarks: Vec<String> = Vec::new();
    let mut deleted_lanes: Vec<String> = Vec::new();
    let mut abandoned_drafts: Vec<String> = Vec::new();
    let current_sym = colocated::current_symbolic_head(&repo);
    let was_detached = current_sym.is_none();
    let should_attach_head = if attach_head_flag {
        true
    } else if no_attach_head_flag {
        false
    } else if let Some(pol) = policy_attach_head {
        pol
    } else {
        was_detached
    };
    if landed {
        let candidate_ref = canonical_branch_ref.as_deref();
        if let Some(candidate_ref) = candidate_ref
            && repo.refs().resolve(candidate_ref).is_ok()
        {
            let is_checked_out = current_sym.as_deref() == Some(candidate_ref);
            if is_checked_out || should_attach_head {
                let prev_wc = repo
                    .head_oid()
                    .ok()
                    .or_else(|| colocated::current_wc_oid_for_repo(&repo, &view));
                check_and_preserve_worktree_for_integrate(&repo, prev_wc.as_ref(), &final_oid)?;
                let staging = UserStaging::capture(&repo, repo.head_oid().ok().as_ref())?;
                materialize_commit_to_worktree_diff(&repo, &final_oid, prev_wc.as_ref())?;
                colocated::sync_colocated_head_and_index(
                    &mut repo,
                    &final_oid,
                    Some(candidate_ref),
                )?;
                warn_staged_overlap(staging.restore(&repo, &final_oid)?);
                worktree_updated = true;
                if !is_checked_out {
                    head_attached = Some(
                        candidate_ref
                            .strip_prefix("refs/heads/")
                            .unwrap_or(candidate_ref)
                            .to_string(),
                    );
                }
            } else {
                repo.refs_mut()
                    .update(candidate_ref, &final_oid, Some(&target_oid))?;
                if target_oid != final_oid {
                    let sig = default_signature(&repo);
                    let short_ref = candidate_ref
                        .strip_prefix("refs/heads/")
                        .unwrap_or(candidate_ref);
                    let new_hex = final_oid.to_hex();
                    let short8 = &new_hex[..8.min(new_hex.len())];
                    let _ = crate::reflog::append_reflog_with_sig(
                        &repo,
                        candidate_ref,
                        Some(&target_oid),
                        &final_oid,
                        &sig,
                        &format!("arks swarm integrate: update {short_ref} to {short8}"),
                    );
                }
            }
            view.refs.insert(
                candidate_ref.to_string(),
                RefState::Resolved(final_oid.to_hex()),
            );
            updated_ref = Some(candidate_ref.to_string());
        } else if was_detached || attach_head_flag {
            let prev_wc = repo
                .head_oid()
                .ok()
                .or_else(|| colocated::current_wc_oid_for_repo(&repo, &view));
            check_and_preserve_worktree_for_integrate(&repo, prev_wc.as_ref(), &final_oid)?;
            let staging = UserStaging::capture(&repo, repo.head_oid().ok().as_ref())?;
            materialize_commit_to_worktree_diff(&repo, &final_oid, prev_wc.as_ref())?;
            colocated::sync_colocated_head_and_index(&mut repo, &final_oid, None)?;
            warn_staged_overlap(staging.restore(&repo, &final_oid)?);
            worktree_updated = true;
        }

        reconcile_integrated_bookmarks(
            &mut repo,
            &mut view,
            candidate_ref.unwrap_or(""),
            &source_to_integrated,
            delete_bookmarks,
            &mut updated_bookmarks,
            &mut deleted_bookmarks,
        )?;
    }
    colocated::record_colocated_head_in_view(&repo, &mut view);
    // Lanes whose head just landed follow it, so their next commit is a child of
    // what landed instead of a second change against the same content (#899).
    // No lane snapshot is attached to this op: `arks undo` classifies an op with a
    // lane snapshot as a pure lane operation, and undoing the integration already
    // restores the lane map recorded before it.
    let mut repointed_lanes: Vec<String> = Vec::new();
    if landed && !has_conflicts {
        let mut landed_map: std::collections::HashMap<Oid, Oid> = already_landed.clone();
        landed_map.extend(
            source_to_integrated
                .iter()
                .map(|(src, (dst, _))| (*src, *dst)),
        );
        let (_, post_lanes, names) = arks_kinetic::repoint_integrated_lanes(&mut repo, &landed_map)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        for name in &names {
            if let Some(rec) = post_lanes.get(name) {
                view.refs.insert(
                    arks_kinetic::lane_ref_name(name),
                    RefState::Resolved(rec.head_commit_oid.clone()),
                );
            }
        }
        repointed_lanes = names;
    }
    if landed
        && delete_lanes
        && let Ok(all_lanes) = arks_kinetic::list_lanes(repo.common_dir())
    {
        for lane in all_lanes {
            let Ok(head_oid) = Oid::from_hex(&lane.head_commit_oid) else {
                continue;
            };
            // A lane re-pointed above now heads at the integration commit, which is
            // not a source key; it landed all the same.
            if !source_to_integrated.contains_key(&head_oid)
                && !already_landed.contains_key(&head_oid)
                && !repointed_lanes.contains(&lane.name)
            {
                continue;
            }
            let _lane_lock = arks_kinetic::acquire_lane_scoped_lock(
                repo.common_dir(),
                &lane.name,
                "swarm integrate --delete-lane",
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
            let Ok(live_lane) = arks_kinetic::load_lane(repo.common_dir(), &lane.name) else {
                continue;
            };
            if !live_lane.owned_files.is_empty() || !live_lane.owned_hunks.is_empty() {
                continue;
            }
            if live_lane.applied && live_lane.effective_worktree_id() != ws_id {
                continue;
            }
            let Ok(live_head_oid) = Oid::from_hex(&live_lane.head_commit_oid) else {
                continue;
            };
            let lref = arks_kinetic::lane_ref_name(&live_lane.name);
            if repo.refs().resolve(&lref).is_ok() {
                let _ = repo.refs_mut().delete(&lref, Some(&live_head_oid));
            }
            view.refs.remove(&lref);
            if arks_kinetic::delete_lane(repo.common_dir(), &live_lane.name).is_ok() {
                if let Ok(mut lstore) = arks_lease::IntentLeaseStore::open(repo.common_dir()) {
                    let to_release: Vec<(String, String)> = lstore
                        .list_active()
                        .into_iter()
                        .filter(|r| r.lane.as_deref() == Some(live_lane.name.as_str()))
                        .map(|r| (r.resource_id, r.holder))
                        .collect();
                    if !to_release.is_empty() {
                        for (res, holder) in to_release {
                            let _ = lstore.release(&res, &holder);
                        }
                        let _ = lstore.save();
                    }
                }
                deleted_lanes.push(live_lane.name);
            }
        }
    }
    if landed && abandon_drafts {
        abandon_integrated_drafts(
            &repo,
            &kstore,
            &mut view,
            &ws_id,
            &target_oid,
            &final_oid,
            &source_to_integrated,
            &mut abandoned_drafts,
        )?;
    }

    view.visible_heads.insert(final_oid.to_hex());
    if worktree_updated {
        view.workspaces.insert(
            ws_id.clone(),
            WorkspaceView {
                workspace_id: ws_id.clone(),
                commit_oid: final_oid.to_hex(),
                change_uid: Some(final_uid.clone()),
            },
        );
    }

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
                "swarm integrate ({mode_label}) {} commit(s) onto {onto} -> {}",
                integrated_count,
                &final_oid.to_hex()[..8]
            ),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if landed && !skip_hooks && integrated_count > 0 {
        let envs = [("ARKS_SWARM_ONTO", std::ffi::OsStr::new(&onto))];
        crate::cmd::hooks::run_post_commit_hook_best_effort(&repo, false, &envs);
    }

    if json_out {
        let mut payload = serde_json::json!({
            "ok": landed,
            "landed": landed,
            "mode": mode_label,
            "integrated_count": integrated_count,
            "change_uid": final_uid,
            "has_conflicts": has_conflicts,
            "updated_ref": updated_ref,
            "head_attached": head_attached,
            "updated_bookmarks": updated_bookmarks,
            "deleted_bookmarks": deleted_bookmarks,
            "deleted_lanes": deleted_lanes,
            "repointed_lanes": repointed_lanes,
            "abandoned_drafts": abandoned_drafts,
            "delegation_tickets": tickets,
            "skipped": skipped,
            "op_id": op.op_id,
        });
        if landed {
            payload["integrated_commit_oid"] = serde_json::json!(final_oid.to_hex());

            if use_linear {
                payload["integrated_commits"] = serde_json::json!(integrated_commits);
            }
        } else {
            payload["conflicted_commit_oid"] = serde_json::json!(final_oid.to_hex());
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if !landed {
        println!(
            "Conflict prevented updating {onto} ({mode_label}) -> conflicted commit {} with {} conflict ticket(s):",
            &final_oid.to_hex()[..10],
            tickets.len()
        );
        for t in &tickets {
            println!("  {}  {}  [{}]", t.ticket_id, t.path, t.kind);
        }
        println!(
            "Next steps: inspect with `arks conflict list` or `arks conflict inspect {}`, resolve and re-integrate, roll back with `arks undo`, or re-run with `--allow-conflicts`.",
            &final_oid.to_hex()[..10]
        );
        println!(
            "To resolve: `arks conflict resolve {} --ours|--theirs` (or edit the files and run it without a side), then `arks swarm integrate <resolved commit> --onto {onto}`.",
            &final_oid.to_hex()[..10]
        );
    } else if has_conflicts {
        println!(
            "Integrated ({mode_label}) {integrated_count} commit(s) -> {} with {} conflict ticket(s) (non-blocking; `arks undo` rolls back wave):",
            &final_oid.to_hex()[..10],
            tickets.len()
        );
        for t in &tickets {
            println!("  {}  {}  [{}]", t.ticket_id, t.path, t.kind);
        }
    } else {
        println!(
            "Cleanly integrated ({mode_label}) {integrated_count} commit(s) onto {onto} -> {} (roll back with `arks undo` while this is the latest operation)",
            &final_oid.to_hex()[..10]
        );
    }
    if !landed {
        return Err(CliError::silent(3));
    }
    Ok(())
}

fn reconcile_integrated_bookmarks(
    repo: &mut Repository,
    view: &mut arks_kinetic::RepoView,
    candidate_ref: &str,
    source_to_integrated: &std::collections::HashMap<Oid, (Oid, String)>,
    delete_bookmarks: bool,
    updated_bookmarks: &mut Vec<String>,
    deleted_bookmarks: &mut Vec<String>,
) -> CliResult<()> {
    let _bm_lock = arks_kinetic::acquire_bookmarks_lock(
        repo.common_dir(),
        "swarm integrate reconcile bookmarks",
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;
    let current_sym = colocated::current_symbolic_head(repo);
    let mut branch_targets: std::collections::BTreeMap<String, Option<Oid>> =
        std::collections::BTreeMap::new();
    for (refname, oid) in repo.refs().list_refs("refs/heads/")? {
        branch_targets.insert(refname, Some(oid));
    }
    for (refname, state) in &view.refs {
        if refname.starts_with("refs/heads/") && !branch_targets.contains_key(refname) {
            let parsed = match state {
                RefState::Resolved(hex) => Oid::from_hex(hex).ok(),
                RefState::Conflicted(_) => None,
            };
            branch_targets.insert(refname.clone(), parsed);
        }
    }
    for (refname, maybe_oid) in branch_targets {
        if refname == candidate_ref || current_sym.as_deref() == Some(refname.as_str()) {
            continue;
        }
        let Some(short) = refname.strip_prefix("refs/heads/") else {
            continue;
        };
        if !crate::cmd::kinetic::bookmark::find_checked_out_worktrees(repo, short).is_empty() {
            continue;
        }
        let Some(cur_oid) = maybe_oid else {
            continue;
        };
        let Some((new_oid, new_uid_b32)) = source_to_integrated.get(&cur_oid) else {
            continue;
        };
        if delete_bookmarks {
            if repo.refs().resolve(&refname).ok().as_ref() != Some(&cur_oid) {
                continue;
            }
            if repo.refs_mut().delete(&refname, Some(&cur_oid)).is_err() {
                continue;
            }
            view.refs.remove(&refname);
            view.bookmark_changes.remove(short);
            view.bookmark_tracking.remove(short);
            deleted_bookmarks.push(short.to_string());
        } else {
            if repo.refs().resolve(&refname).ok().as_ref() != Some(&cur_oid) {
                continue;
            }
            if repo
                .refs_mut()
                .update(&refname, new_oid, Some(&cur_oid))
                .is_err()
            {
                continue;
            }
            view.refs
                .insert(refname.clone(), RefState::Resolved(new_oid.to_hex()));
            view.bookmark_changes
                .insert(short.to_string(), new_uid_b32.clone());
            view.record_change_commit(new_uid_b32, &new_oid.to_hex(), None);
            updated_bookmarks.push(short.to_string());
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn abandon_integrated_drafts(
    repo: &Repository,
    kstore: &arks_kinetic::KineticStore,
    view: &mut arks_kinetic::RepoView,
    ws_id: &str,
    target_oid: &Oid,
    final_oid: &Oid,
    source_to_integrated: &std::collections::HashMap<Oid, (Oid, String)>,
    abandoned_drafts: &mut Vec<String>,
) -> CliResult<()> {
    let mut protected: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    protected.insert(final_oid.to_hex());
    for (_, oid) in repo.refs().list_refs("refs/heads/")? {
        protected.insert(oid.to_hex());
    }
    for (_, oid) in repo.refs().list_refs("refs/arks/lanes/")? {
        protected.insert(oid.to_hex());
    }
    for state in view.refs.values() {
        for t in state.targets() {
            protected.insert(t.to_string());
        }
    }
    for (k, ws) in &view.workspaces {
        if k != ws_id {
            protected.insert(ws.commit_oid.clone());
        }
    }

    let target_tree = repo
        .get_object(target_oid)
        .ok()
        .and_then(|r| Commit::decode(&r.payload).ok())
        .map(|c| c.tree);
    let final_tree = repo
        .get_object(final_oid)
        .ok()
        .and_then(|r| Commit::decode(&r.payload).ok())
        .map(|c| c.tree);

    let mut candidates: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for h in &view.visible_heads {
        candidates.insert(h.clone());
    }
    for oids in view.change_index.values() {
        for h in oids {
            candidates.insert(h.clone());
        }
    }

    let mut to_abandon: std::collections::BTreeSet<String> = std::collections::BTreeSet::new();
    for hex in candidates {
        if protected.contains(&hex) {
            continue;
        }
        let Ok(oid) = Oid::from_hex(&hex) else {
            continue;
        };
        let Ok(env) = kstore.get_or_synth_envelope(repo, &oid) else {
            continue;
        };
        if env.visibility != Visibility::Draft {
            continue;
        }
        let Ok(raw) = repo.get_object(&oid) else {
            continue;
        };
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        let is_empty_against_parent = commit
            .parents
            .first()
            .and_then(|p| repo.get_object(p).ok())
            .and_then(|r| Commit::decode(&r.payload).ok())
            .is_some_and(|pc| pc.tree == commit.tree);
        let matches_integrated = source_to_integrated.contains_key(&oid)
            || target_tree.is_some_and(|t| t == commit.tree)
            || final_tree.is_some_and(|t| t == commit.tree)
            || is_empty_against_parent;
        if matches_integrated {
            to_abandon.insert(hex);
        }
    }

    if !to_abandon.is_empty() {
        view.visible_heads.retain(|h| !to_abandon.contains(h));
        view.change_index.retain(|_, oids| {
            oids.retain(|h| !to_abandon.contains(h));
            !oids.is_empty()
        });
        abandoned_drafts.extend(to_abandon);
    }
    Ok(())
}

/// Tree of commit `oid`, when it can be read.
/// Name the staged paths an integration also changed; their entries were kept.
fn warn_staged_overlap(paths: Vec<String>) {
    for path in paths {
        eprintln!(
            "warning: `{path}` was staged before the integration and the integration also changed it; the staged entry was kept, review it before committing"
        );
    }
}

fn commit_tree_of(repo: &Repository, oid: &Oid) -> Option<Oid> {
    let raw = repo.get_object(oid).ok()?;
    Commit::decode(&raw.payload).ok().map(|c| c.tree)
}
