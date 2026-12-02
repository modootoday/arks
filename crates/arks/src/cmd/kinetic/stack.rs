//! `arks stack submit|sync|status`: Forge-agnostic Stacked PR CLI.
//!
//! Orchestrates cascading Pull Requests / Merge Requests across `arks serve`,
//! GitHub, and GitLab via `arks-hub::stack`, automatically retargeting remaining
//! PRs and restacking open commits via `K-Merge` when bottom changes land.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.2.

use crate::cmd::kinetic::colocated::{
    checked_out_branch_if_at, current_symbolic_head, current_wc_oid_for_repo, preflight_mutation,
    record_colocated_head_in_view, should_emit_change_id_trailer, sync_colocated_head_and_index,
    workspace_id_for_repo,
};
use crate::cmd::kinetic::push_onto::resolve_remote_url;
use crate::cmd::kinetic::{
    commit_subject, current_wc_oid, default_actor, emit_kinetic_disabled_notice,
    flatten_tree_local, load_view_and_dag, materialize_commit_to_worktree, open_kinetic_and_sync,
    open_kinetic_if_enabled, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_hub::stack::{
    StackCommitSpec, StackForgeProvider, StackSyncOutcome, compute_tree_patch_fingerprint,
    derive_forge_endpoint_from_remote, fetch_live_pr_badges, sync_stack_with_forge,
};
use arks_kinetic::envelope::{
    extract_all_change_id_strings, extract_any_change_id_string, extract_stack_trailer,
};
use arks_kinetic::{
    ChangeUid, KineticEnvelope, KineticStore, MutationCause, MutationEdge, RefState, RepoView,
    ResolverRegistry, SameChangePolicy, WorkspaceView,
};
use arks_object::Commit;
use arks_oid::{Oid, OidKind};
use arks_remote::{
    FetchOptions, GitDaemonUrl, PushOptions, PushRefStatus, PushUpdate, SshRemoteUrl,
    fetch_remote_with, ls_remote_for_push, push_git_report, push_http_report, push_ssh_report,
};
use arks_repo::Repository;
use serde::Serialize;
use std::collections::{HashMap, HashSet, VecDeque};

const STACK_HELP: &str = "\
Usage: arks stack <submit|sync|status> [options]

Submit, synchronize, or inspect Stacked PRs across arks serve, GitHub, and GitLab
(also `arks kinetic stack`).

Subcommands:
  submit [--remote <name|url>] [--provider arks|github|gitlab] [--api-base <url>] [--repo <o/r>] [--trunk <br>] [--token <t>] [--no-push] [--json]
  sync   [--remote <name|url>] [--provider arks|github|gitlab] [--api-base <url>] [--repo <o/r>] [--trunk <br>] [--token <t>] [--json]
  status [--remote <name|url>] [--provider arks|github|gitlab] [--api-base <url>] [--repo <o/r>] [--token <t>] [--json]";

pub fn cmd_stack(args: &[String]) -> CliResult<()> {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match sub {
        "submit" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks stack submit [--remote <name|url>] [--provider arks|github|gitlab] [--api-base <url>] [--repo <o/r>] [--trunk <br>] [--token <t>] [--no-push] [--json]"
                );
                return Ok(());
            }
            cmd_stack_submit(rest)
        }
        "sync" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks stack sync [--remote <name|url>] [--provider arks|github|gitlab] [--api-base <url>] [--repo <o/r>] [--trunk <br>] [--token <t>] [--json]"
                );
                return Ok(());
            }
            cmd_stack_sync(rest)
        }
        "status" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks stack status [--remote <name|url>] [--provider arks|github|gitlab] [--api-base <url>] [--repo <o/r>] [--token <t>] [--json]"
                );
                return Ok(());
            }
            cmd_stack_status(rest)
        }
        "help" | "-h" | "--help" => {
            println!("{STACK_HELP}");
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "unknown `arks stack` subcommand `{other}` (expected submit|sync|status)"
        ))),
    }
}

struct StackCommonOpts {
    remote: Option<String>,
    provider: Option<String>,
    api_base: Option<String>,
    repo_slug: Option<String>,
    trunk: String,
    token: Option<String>,
    no_push: bool,
    json: bool,
}

fn parse_stack_opts(args: &[String]) -> StackCommonOpts {
    let mut opts = StackCommonOpts {
        remote: None,
        provider: None,
        api_base: None,
        repo_slug: None,
        trunk: "main".to_string(),
        token: None,
        no_push: false,
        json: false,
    };
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--remote" | "-R" if i + 1 < args.len() => {
                opts.remote = Some(args[i + 1].clone());
                i += 2;
            }
            "--provider" if i + 1 < args.len() => {
                opts.provider = Some(args[i + 1].clone());
                i += 2;
            }
            "--api-base" if i + 1 < args.len() => {
                opts.api_base = Some(args[i + 1].clone());
                i += 2;
            }
            "--repo" if i + 1 < args.len() => {
                opts.repo_slug = Some(args[i + 1].clone());
                i += 2;
            }
            "--trunk" if i + 1 < args.len() => {
                opts.trunk = args[i + 1].clone();
                i += 2;
            }
            "--token" if i + 1 < args.len() => {
                opts.token = Some(args[i + 1].clone());
                i += 2;
            }
            "--no-push" => {
                opts.no_push = true;
                i += 1;
            }
            "--json" => {
                opts.json = true;
                i += 1;
            }
            _ => i += 1,
        }
    }
    opts
}

fn env_non_empty(name: &str) -> Option<String> {
    std::env::var(name).ok().filter(|s| !s.trim().is_empty())
}

fn resolve_forge_endpoint(
    repo: &Repository,
    opts: &StackCommonOpts,
) -> CliResult<(StackForgeProvider, String, String, Option<String>)> {
    let remote_url = resolve_remote_url(repo, opts.remote.as_deref())
        .ok()
        .map(|(_, u)| u)
        .unwrap_or_default();
    let provider_override = match opts.provider.as_deref() {
        Some(p) => Some(StackForgeProvider::parse(p).map_err(CliError::Usage)?),
        None => None,
    };
    let (provider, api_base, repo_slug) = derive_forge_endpoint_from_remote(
        &remote_url,
        provider_override,
        opts.api_base.as_deref(),
        opts.repo_slug.as_deref(),
    )
    .map_err(CliError::Msg)?;

    let token = opts
        .token
        .clone()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| match provider {
            StackForgeProvider::GitHub => {
                env_non_empty("GITHUB_TOKEN").or_else(|| env_non_empty("ARKS_HUB_TOKEN"))
            }
            StackForgeProvider::GitLab => {
                env_non_empty("GITLAB_TOKEN").or_else(|| env_non_empty("ARKS_HUB_TOKEN"))
            }
            StackForgeProvider::ArksServe => env_non_empty("ARKS_HUB_TOKEN")
                .or_else(|| env_non_empty("GITHUB_TOKEN"))
                .or_else(|| env_non_empty("GITLAB_TOKEN")),
        });
    Ok((provider, api_base, repo_slug, token))
}

fn is_network_git_remote(url: &str) -> bool {
    url.starts_with("http://")
        || url.starts_with("https://")
        || SshRemoteUrl::parse(url).is_ok()
        || GitDaemonUrl::parse(url).is_ok()
}

fn short_change_uid(uid: &str) -> String {
    uid.chars().take(8).collect()
}

fn zero_oid_for_kind(kind: OidKind) -> Option<Oid> {
    let zero = [0u8; 32];
    let bytes = zero.get(..kind.digest_len())?;
    Oid::from_bytes(kind, bytes).ok()
}

/// Push stack tracking branches (`refs/heads/arks/stack/<short-uid>`) with
/// `--force-with-lease` semantics over HTTP(S), SSH, or `git://`, strictly
/// propagating transport and ref-rejection errors.
fn push_stack_branches(
    repo: &mut Repository,
    remote_name: Option<&str>,
    remote_url: &str,
    specs: &[StackCommitSpec],
) -> CliResult<()> {
    if specs.is_empty() || !is_network_git_remote(remote_url) {
        return Ok(());
    }

    // Query receive-pack ref advertisement first to populate `expected_old` per branch.
    let advertised = ls_remote_for_push(remote_url).map_err(|e| {
        CliError::Msg(format!(
            "stack push failed to query remote refs at `{remote_url}`: {e}"
        ))
    })?;
    let remote_refs: HashMap<String, Oid> =
        advertised.into_iter().map(|r| (r.name, r.oid)).collect();

    let absent_expected = zero_oid_for_kind(repo.oid_kind());

    let mut updates = Vec::with_capacity(specs.len());
    for spec in specs {
        let oid = Oid::from_hex(&spec.commit_oid).map_err(|e| {
            CliError::Msg(format!(
                "invalid commit OID `{}` for stack branch `{}`: {e}",
                spec.commit_oid, spec.branch
            ))
        })?;
        let refname = format!("refs/heads/{}", spec.branch);
        let expected_old = remote_refs.get(&refname).copied().or(absent_expected);
        updates.push(PushUpdate {
            refname,
            new_oid: oid,
            expected_old,
        });
    }

    let push_opts = PushOptions::default();
    let report = if SshRemoteUrl::parse(remote_url).is_ok() {
        push_ssh_report(repo, remote_url, &updates, &push_opts)
    } else if GitDaemonUrl::parse(remote_url).is_ok() {
        push_git_report(repo, remote_url, &updates, &push_opts)
    } else {
        push_http_report(repo, remote_url, &updates, &push_opts)
    }
    .map_err(|e| CliError::Msg(format!("stack push to `{remote_url}` failed: {e}")))?;

    let mut rejected = Vec::new();
    for res in &report {
        if let PushRefStatus::Rejected(why) = &res.status {
            rejected.push(format!("{}: {why}", res.refname));
        }
    }
    if !rejected.is_empty() {
        return Err(CliError::Msg(format!(
            "stack push rejected by `{remote_url}`: {}",
            rejected.join("; ")
        )));
    }

    if let Some(rn) = remote_name {
        for upd in &updates {
            if let Some(short) = upd.refname.strip_prefix("refs/heads/") {
                let _ = repo.refs_mut().update(
                    &format!("refs/remotes/{rn}/{short}"),
                    &upd.new_oid,
                    None,
                );
            }
        }
    }
    Ok(())
}

/// How a stack commit was matched to its tracked identity or trunk-landed counterpart.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
enum StackMatchMethod {
    Oid,
    ChangeId,
    PatchId,
    TreeFingerprint,
}

/// Tracking summary for a stack commit surfaced in `arks stack sync --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct TrackedStackCommit {
    change_uid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    change_id: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    stack_id: Option<String>,
    commit_oid: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    previous_oid: Option<String>,
    branch: String,
    title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    patch_id: Option<String>,
    matched_by: StackMatchMethod,
    rewritten: bool,
    status: &'static str,
}

/// Trunk-merged stack commit detection record surfaced in `arks stack sync --json`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
struct TrunkMergedMatch {
    change_uid: String,
    branch: String,
    local_oid: String,
    trunk_oid: String,
    matched_by: StackMatchMethod,
}

#[derive(Debug, Clone)]
struct CommitTrackInfo {
    oid: Oid,
    oid_hex: String,
    change_uid: String,
    trailer_change_id: Option<String>,
    change_ids: Vec<String>,
    stack_id: Option<String>,
    patch_id: Option<String>,
    tree_fingerprint: Option<String>,
}

fn push_unique(vec: &mut Vec<String>, val: String) {
    if !val.is_empty() && !vec.contains(&val) {
        vec.push(val);
    }
}

fn resolve_commit_change_uid(
    repo: &Repository,
    kstore: &KineticStore,
    oid: &Oid,
    commit: &Commit,
) -> ChangeUid {
    if let Ok(Some(env)) = kstore.get_envelope(oid) {
        return env.change_uid;
    }
    if let Some(note) = arks_kinetic::notes_history::read_commit_history_note(repo, oid) {
        if let Ok(uid) = ChangeUid::parse_base32(&note.change_uid) {
            return uid;
        }
    }
    if let Some(cid) = extract_any_change_id_string(&commit.message) {
        return ChangeUid::from_change_id_string(&cid);
    }
    ChangeUid::synthetic_for_commit(oid)
}

fn build_commit_track_info(
    repo: &Repository,
    kstore: Option<&KineticStore>,
    oid: Oid,
    commit: &Commit,
    known_uid: Option<&str>,
) -> CommitTrackInfo {
    let oid_hex = oid.to_hex();
    let mut change_ids = Vec::new();
    let mut persisted_uid: Option<String> = None;

    if let Some(u) = known_uid {
        push_unique(&mut change_ids, u.to_string());
    }
    if let Some(ks) = kstore {
        if let Ok(Some(env)) = ks.get_envelope(&oid) {
            let u = env.change_uid.to_base32();
            persisted_uid = Some(u.clone());
            push_unique(&mut change_ids, u);
        }
    }
    let trailer_change_id = extract_any_change_id_string(&commit.message);
    for id in extract_all_change_id_strings(&commit.message) {
        let derived = ChangeUid::from_change_id_string(&id).to_base32();
        push_unique(&mut change_ids, id);
        push_unique(&mut change_ids, derived);
    }
    if let Some(meta) = arks_hub::stack::extract_pr_arks_meta(&commit.message) {
        push_unique(&mut change_ids, meta.change_uid);
    }
    if let Some(note) = arks_kinetic::notes_history::read_commit_history_note(repo, &oid) {
        push_unique(&mut change_ids, note.change_uid);
    }

    let change_uid = known_uid
        .map(ToOwned::to_owned)
        .or(persisted_uid)
        .or_else(|| {
            arks_kinetic::notes_history::read_commit_history_note(repo, &oid).map(|n| n.change_uid)
        })
        .or_else(|| {
            trailer_change_id
                .as_deref()
                .map(|cid| ChangeUid::from_change_id_string(cid).to_base32())
        })
        .unwrap_or_else(|| ChangeUid::synthetic_for_commit(&oid).to_base32());

    let stack_id = extract_stack_trailer(&commit.message);
    let patch_id = crate::cmd::revwalk::patch_id(repo, &oid, commit)
        .ok()
        .flatten();
    let tree_fingerprint = commit_patch_fingerprint(repo, commit);

    CommitTrackInfo {
        oid,
        oid_hex,
        change_uid,
        trailer_change_id,
        change_ids,
        stack_id,
        patch_id,
        tree_fingerprint,
    }
}

fn info_matches_by(lhs: &CommitTrackInfo, rhs: &CommitTrackInfo, method: StackMatchMethod) -> bool {
    match method {
        StackMatchMethod::Oid => lhs.oid == rhs.oid,
        StackMatchMethod::ChangeId => lhs.change_ids.iter().any(|id| rhs.change_ids.contains(id)),
        StackMatchMethod::PatchId => match (&lhs.patch_id, &rhs.patch_id) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        },
        StackMatchMethod::TreeFingerprint => match (&lhs.tree_fingerprint, &rhs.tree_fingerprint) {
            (Some(a), Some(b)) => a == b,
            _ => false,
        },
    }
}

/// Consistently resolve the trunk commit OID for `trunk_name` across
/// `collect_mutable_stack`, `cmd_stack_submit`, and `cmd_stack_sync`.
///
/// - Ignores a trunk ref pointing directly at `tip` when the peer trunk ref differs
///   (supporting commits stacked directly on local `main` above `origin/main`).
/// - When both remote and local trunk refs exist and differ from `tip`, picks the
///   newer descendant if one is an ancestor of the other, else prefers `remote_trunk`.
fn resolve_trunk_oid(
    repo: &Repository,
    remote_name: &str,
    trunk_name: &str,
    tip: Oid,
) -> Option<Oid> {
    let remote_trunk = repo
        .refs()
        .resolve(&format!("refs/remotes/{remote_name}/{trunk_name}"))
        .ok()
        .or_else(|| {
            repo.refs()
                .resolve(&format!("refs/remotes/origin/{trunk_name}"))
                .ok()
        });
    let local_trunk = repo
        .refs()
        .resolve(&format!("refs/heads/{trunk_name}"))
        .ok();

    match (remote_trunk, local_trunk) {
        (Some(r), Some(l)) if r != tip && l != tip => {
            if r == l {
                Some(r)
            } else {
                match arks_repo::merge_base_oid(repo, &r, &l).ok().flatten() {
                    Some(mb) if mb == l => Some(r),
                    Some(mb) if mb == r => Some(l),
                    _ => Some(r),
                }
            }
        }
        (Some(r), _) if r != tip => Some(r),
        (_, Some(l)) if l != tip => Some(l),
        (r, l) => r.or(l),
    }
}

/// Discover mutable linear stack `(stop_base_oid, Vec<StackCommitSpec>)` ordered bottom-to-top.
fn collect_mutable_stack(
    repo: &Repository,
    kstore: &arks_kinetic::KineticStore,
    remote_name: &str,
    trunk_name: &str,
    tip: Oid,
) -> CliResult<(Option<Oid>, Vec<StackCommitSpec>)> {
    let trunk_oid = resolve_trunk_oid(repo, remote_name, trunk_name, tip);
    let stop_oid = trunk_oid
        .and_then(|t| arks_repo::merge_base_oid(repo, &tip, &t).ok().flatten())
        .or(trunk_oid);

    let mut chain = Vec::new();
    let mut cur = tip;
    let mut visited = HashSet::new();
    while visited.insert(cur) {
        if stop_oid == Some(cur) {
            break;
        }
        let raw = repo.get_object(&cur)?;
        let commit = Commit::decode(&raw.payload)?;
        chain.push((cur, commit.clone()));
        match commit.parents.first().copied() {
            Some(p) => cur = p,
            None => break,
        }
    }
    chain.reverse();

    let mut specs = Vec::with_capacity(chain.len());
    for (oid, commit) in chain {
        let uid = resolve_commit_change_uid(repo, kstore, &oid, &commit).to_base32();
        let short_uid = short_change_uid(&uid);
        let title = commit_subject(&commit.message);
        let body = commit
            .message
            .lines()
            .skip(1)
            .collect::<Vec<_>>()
            .join("\n")
            .trim()
            .to_string();
        specs.push(StackCommitSpec {
            change_uid: uid,
            commit_oid: oid.to_hex(),
            branch: format!("arks/stack/{short_uid}"),
            title,
            body,
        });
    }
    Ok((stop_oid, specs))
}

fn commit_patch_fingerprint(repo: &Repository, commit: &Commit) -> Option<String> {
    let oid_kind = repo.oid_kind();
    let cur_flat = flatten_tree_local(repo, oid_kind, commit.tree).ok()?;
    let cur_entries: Vec<(String, String)> = cur_flat
        .into_iter()
        .map(|(path, (mode, oid))| (path, format!("{}:{}", mode.as_str(), oid.to_hex())))
        .collect();
    let parent_entries: Vec<(String, String)> = if let Some(parent_oid) = commit.parents.first() {
        let raw = repo.get_object(parent_oid).ok()?;
        let parent_commit = Commit::decode(&raw.payload).ok()?;
        flatten_tree_local(repo, oid_kind, parent_commit.tree)
            .ok()?
            .into_iter()
            .map(|(path, (mode, oid))| (path, format!("{}:{}", mode.as_str(), oid.to_hex())))
            .collect()
    } else {
        Vec::new()
    };
    if parent_entries == cur_entries {
        return None;
    }
    Some(compute_tree_patch_fingerprint(
        &parent_entries,
        &cur_entries,
    ))
}

fn collect_ancestor_set(repo: &Repository, root: Option<Oid>, max_nodes: usize) -> HashSet<Oid> {
    let mut set = HashSet::new();
    let Some(start) = root else {
        return set;
    };
    let mut queue = VecDeque::from([start]);
    while let Some(oid) = queue.pop_front() {
        if !set.insert(oid) || set.len() >= max_nodes {
            continue;
        }
        let Ok(raw) = repo.get_object(&oid) else {
            continue;
        };
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        for p in commit.parents {
            if !set.contains(&p) {
                queue.push_back(p);
            }
        }
    }
    set
}

fn is_external_git_op(op: &arks_kinetic::Operation) -> bool {
    op.actor == "external-git"
        || (op.command.first().map(String::as_str) == Some("git")
            && op.command.get(1).map(String::as_str) == Some("external-import"))
}

fn is_auto_snapshot_op(op: &arks_kinetic::Operation) -> bool {
    op.command.first().map(String::as_str) == Some("arks")
        && op.command.get(1).map(String::as_str) == Some("snapshot")
}

/// Capture the pre-sync K-Journal heads and non-external baseline view strictly BEFORE
/// `open_kinetic_and_sync(true)` appends any `external-git` import or `arks snapshot` op.
fn capture_pre_sync_baseline() -> (Vec<String>, Option<RepoView>) {
    let Ok(ro_repo) = open_repo() else {
        return (Vec::new(), None);
    };
    let Ok(Some(ro_kstore)) = KineticStore::open_readonly(ro_repo.common_dir()) else {
        return (Vec::new(), None);
    };
    let Ok((heads, view)) = ro_kstore.journal().current_view() else {
        return (Vec::new(), None);
    };
    let latest_is_clean_baseline = ro_kstore
        .journal()
        .op_log(1)
        .ok()
        .and_then(|ops| ops.into_iter().next())
        .is_some_and(|op| !is_external_git_op(&op) && !is_auto_snapshot_op(&op));
    let baseline = if latest_is_clean_baseline {
        Some(view)
    } else {
        None
    };
    (heads, baseline)
}

fn load_prior_baseline_view(
    kstore: &KineticStore,
    pre_sync_heads: &[String],
    pre_sync_view: Option<RepoView>,
) -> Option<RepoView> {
    let ops = kstore.journal().op_log(64).ok()?;
    if ops.is_empty() {
        return pre_sync_view;
    }

    // Walk past leading post-rewrite `arks snapshot` ops created by auto-snapshotting
    // (either during this sync or sitting directly atop an `external-git` import).
    let mut idx = 0usize;
    while idx < ops.len() && is_auto_snapshot_op(&ops[idx]) {
        let created_this_sync =
            !pre_sync_heads.is_empty() && !pre_sync_heads.contains(&ops[idx].op_id);
        let followed_by_external = ops[idx + 1..]
            .iter()
            .find(|op| !is_auto_snapshot_op(op))
            .is_some_and(is_external_git_op);
        if created_this_sync || followed_by_external {
            idx += 1;
        } else {
            break;
        }
    }

    // If external `git` mutations were imported, scan strictly prior to the consecutive
    // `external-git` import(s) so dirty-worktree auto-snapshots never mask the pre-rewrite baseline.
    if idx < ops.len() && is_external_git_op(&ops[idx]) {
        while idx < ops.len() && is_external_git_op(&ops[idx]) {
            idx += 1;
        }
        if let Some(op) = ops.get(idx) {
            if let Ok(v) = kstore.journal().load_view(&op.view_id) {
                return Some(v);
            }
        }
        return pre_sync_view;
    }

    if let Some(op) = ops.get(idx) {
        if let Ok(v) = kstore.journal().load_view(&op.view_id) {
            return Some(v);
        }
    }
    pre_sync_view
}

fn collect_prior_stack_candidates(
    repo: &Repository,
    kstore: &KineticStore,
    prior_view: Option<&RepoView>,
    remote_name: &str,
    stop_base: Option<Oid>,
) -> Vec<CommitTrackInfo> {
    const MAX_TRUNK_ANCESTORS: usize = 512;
    const MAX_CHAIN_WALK: usize = 64;

    let trunk_ancestors = collect_ancestor_set(repo, stop_base, MAX_TRUNK_ANCESTORS);
    let mut cand_map: HashMap<Oid, Option<String>> = HashMap::new();

    // 1. Existing local and remote stack tracking branches (`refs/*/arks/stack/*`).
    let stack_prefixes = [
        "refs/heads/arks/stack/".to_string(),
        format!("refs/remotes/{remote_name}/arks/stack/"),
        "refs/remotes/origin/arks/stack/".to_string(),
    ];
    for prefix in &stack_prefixes {
        if let Ok(refs) = repo.refs().list_refs(prefix) {
            for (_, oid) in refs {
                if !trunk_ancestors.contains(&oid) {
                    cand_map.entry(oid).or_insert(None);
                }
            }
        }
    }

    // 2. Prior Kinetic view `change_index` and pre-rewrite branch/workspace linear chains.
    if let Some(pv) = prior_view {
        for (uid, oids) in &pv.change_index {
            for hex in oids {
                if let Ok(oid) = Oid::from_hex(hex) {
                    if !trunk_ancestors.contains(&oid) {
                        cand_map
                            .entry(oid)
                            .and_modify(|existing| {
                                if existing.is_none() {
                                    *existing = Some(uid.clone());
                                }
                            })
                            .or_insert_with(|| Some(uid.clone()));
                    }
                }
            }
        }

        let mut walk_tips: Vec<Oid> = Vec::new();
        for ws in pv.workspaces.values() {
            if let Ok(oid) = Oid::from_hex(&ws.commit_oid) {
                walk_tips.push(oid);
            }
        }
        if let Some(ref sym) = pv.head_ref {
            if let Some(state) = pv.refs.get(sym) {
                for t in state.targets() {
                    if let Ok(oid) = Oid::from_hex(t) {
                        walk_tips.push(oid);
                    }
                }
            }
        }
        if let Some(ref h) = pv.head_oid {
            if let Ok(oid) = Oid::from_hex(h) {
                walk_tips.push(oid);
            }
        }

        for tip in walk_tips {
            let mut cur = tip;
            let mut steps = 0usize;
            let mut seen = HashSet::new();
            while steps < MAX_CHAIN_WALK && seen.insert(cur) && !trunk_ancestors.contains(&cur) {
                let Ok(raw) = repo.get_object(&cur) else {
                    break;
                };
                let Ok(commit) = Commit::decode(&raw.payload) else {
                    break;
                };
                cand_map.entry(cur).or_insert(None);
                steps += 1;
                match commit.parents.first().copied() {
                    Some(p) => cur = p,
                    None => break,
                }
            }
        }
    }

    let mut out = Vec::with_capacity(cand_map.len());
    for (oid, known_uid) in cand_map {
        let Ok(raw) = repo.get_object(&oid) else {
            continue;
        };
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        out.push(build_commit_track_info(
            repo,
            Some(kstore),
            oid,
            &commit,
            known_uid.as_deref(),
        ));
    }
    out.sort_by(|a, b| a.oid_hex.cmp(&b.oid_hex));
    out
}

fn remove_oid_from_other_change_index_entries(
    view: &mut RepoView,
    keep_uid: &str,
    oid_hex: &str,
) -> bool {
    let mut changed = false;
    let mut empty_keys = Vec::new();
    for (uid, oids) in &mut view.change_index {
        if uid == keep_uid {
            continue;
        }
        let before = oids.len();
        oids.retain(|h| h != oid_hex);
        if oids.len() != before {
            changed = true;
            if oids.is_empty() {
                empty_keys.push(uid.clone());
            }
        }
    }
    for k in empty_keys {
        view.change_index.remove(&k);
    }
    changed
}

/// Reconcile locally rewritten stack commits (for example after stock `git commit --amend`
/// or `git rebase`) against prior tracked commits using 4-tier matching:
/// exact OID -> `Arks-Change-Id`/`Change-Id` trailer -> `git-patch-id --stable` -> tree fingerprint.
fn reconcile_rewritten_stack_commits(
    repo: &mut Repository,
    kstore: &KineticStore,
    view: &mut RepoView,
    specs: &mut [StackCommitSpec],
    prior_candidates: &[CommitTrackInfo],
) -> (Vec<TrackedStackCommit>, bool) {
    let mut current_infos: Vec<Option<CommitTrackInfo>> = Vec::with_capacity(specs.len());
    for spec in specs.iter() {
        let info = Oid::from_hex(&spec.commit_oid).ok().and_then(|oid| {
            repo.get_object(&oid)
                .ok()
                .and_then(|raw| Commit::decode(&raw.payload).ok())
                .map(|commit| {
                    build_commit_track_info(
                        repo,
                        Some(kstore),
                        oid,
                        &commit,
                        Some(&spec.change_uid),
                    )
                })
        });
        current_infos.push(info);
    }

    let mut matched_prior: Vec<Option<(usize, StackMatchMethod)>> = vec![None; specs.len()];
    let mut claimed_prior: HashSet<usize> = HashSet::new();

    for method in [
        StackMatchMethod::Oid,
        StackMatchMethod::ChangeId,
        StackMatchMethod::PatchId,
        StackMatchMethod::TreeFingerprint,
    ] {
        for (idx, cur_opt) in current_infos.iter().enumerate() {
            if matched_prior[idx].is_some() {
                continue;
            }
            let Some(cur) = cur_opt else {
                continue;
            };
            if let Some((p_idx, _)) = prior_candidates.iter().enumerate().find(|(p_idx, cand)| {
                !claimed_prior.contains(p_idx) && info_matches_by(cur, cand, method)
            }) {
                claimed_prior.insert(p_idx);
                matched_prior[idx] = Some((p_idx, method));
            }
        }
    }

    let mut tracked = Vec::with_capacity(specs.len());
    let mut view_dirty = false;
    let actor = default_actor();

    for (idx, spec) in specs.iter_mut().enumerate() {
        let Some(ref cur) = current_infos[idx] else {
            tracked.push(TrackedStackCommit {
                change_uid: spec.change_uid.clone(),
                change_id: None,
                stack_id: None,
                commit_oid: spec.commit_oid.clone(),
                previous_oid: None,
                branch: spec.branch.clone(),
                title: spec.title.clone(),
                patch_id: None,
                matched_by: StackMatchMethod::Oid,
                rewritten: false,
                status: "open",
            });
            continue;
        };

        let (adopted_uid, matched_by, previous_oid, rewritten) = match matched_prior[idx] {
            Some((p_idx, method)) => {
                let prior = &prior_candidates[p_idx];
                if prior.oid != cur.oid {
                    (
                        prior.change_uid.clone(),
                        method,
                        Some(prior.oid_hex.clone()),
                        true,
                    )
                } else {
                    (prior.change_uid.clone(), StackMatchMethod::Oid, None, false)
                }
            }
            None => (cur.change_uid.clone(), StackMatchMethod::Oid, None, false),
        };

        let short_uid = short_change_uid(&adopted_uid);
        spec.change_uid = adopted_uid.clone();
        spec.branch = format!("arks/stack/{short_uid}");

        let uid_val = ChangeUid::from_change_id_string(&adopted_uid);
        let existing_env = kstore.get_envelope(&cur.oid).ok().flatten();
        let needs_env_write = match existing_env.as_ref() {
            Some(env) => {
                env.change_uid != uid_val
                    || previous_oid.as_ref().is_some_and(|prev_hex| {
                        !env.predecessors
                            .iter()
                            .any(|e| e.old_commit_oid == *prev_hex)
                    })
            }
            None => true,
        };
        if needs_env_write {
            let mut env =
                existing_env.unwrap_or_else(|| KineticEnvelope::new_draft(&cur.oid, uid_val));
            env.change_uid = uid_val;
            if let Some(ref prev_hex) = previous_oid {
                if !env
                    .predecessors
                    .iter()
                    .any(|e| e.old_commit_oid == *prev_hex)
                {
                    env.predecessors.push(MutationEdge {
                        old_commit_oid: prev_hex.clone(),
                        cause: MutationCause::ExternalImport,
                        timestamp_ms: arks_kinetic::atomic::now_ms(),
                        actor: actor.clone(),
                    });
                }
            }
            let _ = kstore.put_envelope(&env);
        }

        if remove_oid_from_other_change_index_entries(view, &adopted_uid, &cur.oid_hex) {
            view_dirty = true;
        }
        let already_recorded = view
            .change_index
            .get(&adopted_uid)
            .is_some_and(|oids| oids.contains(&cur.oid_hex))
            && previous_oid.as_ref().is_none_or(|prev_hex| {
                !view
                    .change_index
                    .get(&adopted_uid)
                    .is_some_and(|oids| oids.contains(prev_hex))
            });
        if !already_recorded {
            view.record_change_commit(&adopted_uid, &cur.oid_hex, previous_oid.as_deref());
            view_dirty = true;
        }

        if let Some(ref prev_hex) = previous_oid {
            if let Ok(prev_oid) = Oid::from_hex(prev_hex) {
                let local_stack_ref = format!("refs/heads/{}", spec.branch);
                if repo.refs().resolve(&local_stack_ref).ok() == Some(prev_oid)
                    && repo
                        .refs_mut()
                        .update(&local_stack_ref, &cur.oid, Some(&prev_oid))
                        .is_ok()
                {
                    view.refs
                        .insert(local_stack_ref, RefState::Resolved(cur.oid_hex.clone()));
                    view_dirty = true;
                }
            }
            if view.visible_heads.remove(prev_hex) {
                view.visible_heads.insert(cur.oid_hex.clone());
                view_dirty = true;
            }
        }

        tracked.push(TrackedStackCommit {
            change_uid: adopted_uid,
            change_id: cur.trailer_change_id.clone(),
            stack_id: cur.stack_id.clone(),
            commit_oid: cur.oid_hex.clone(),
            previous_oid,
            branch: spec.branch.clone(),
            title: spec.title.clone(),
            patch_id: cur.patch_id.clone(),
            matched_by,
            rewritten,
            status: "open",
        });
    }

    (tracked, view_dirty)
}

/// Inspect newly-landed trunk commits between `ancestors(stop_base)` and `trunk_tip` to
/// detect stack commits merged via fast-forward, rebase, amend, or squash merge using
/// global 4-tier priority passes (`oid` -> `change_id` -> `patch_id` -> `tree_fingerprint`)
/// with strict 1-to-1 `claimed_trunk` matching.
fn detect_trunk_merged_specs(
    repo: &Repository,
    kstore: Option<&KineticStore>,
    stop_base: Option<Oid>,
    trunk_tip: Oid,
    specs: &[StackCommitSpec],
) -> Vec<TrunkMergedMatch> {
    const MAX_TRUNK_SCAN: usize = 256;
    const MAX_STOP_ANCESTORS: usize = 2048;

    let stop_ancestors = collect_ancestor_set(repo, stop_base, MAX_STOP_ANCESTORS);
    let mut trunk_infos = Vec::new();

    let mut queue = VecDeque::from([trunk_tip]);
    let mut visited = HashSet::new();
    while let Some(oid) = queue.pop_front() {
        if stop_ancestors.contains(&oid) || !visited.insert(oid) {
            continue;
        }
        if visited.len() > MAX_TRUNK_SCAN {
            break;
        }
        let Ok(raw) = repo.get_object(&oid) else {
            continue;
        };
        let Ok(commit) = Commit::decode(&raw.payload) else {
            continue;
        };
        trunk_infos.push(build_commit_track_info(repo, kstore, oid, &commit, None));
        for p in commit.parents {
            if !stop_ancestors.contains(&p) {
                queue.push_back(p);
            }
        }
    }

    if trunk_infos.is_empty() || specs.is_empty() {
        return Vec::new();
    }

    let mut spec_infos: Vec<Option<CommitTrackInfo>> = Vec::with_capacity(specs.len());
    for spec in specs {
        let info = Oid::from_hex(&spec.commit_oid).ok().and_then(|spec_oid| {
            repo.get_object(&spec_oid)
                .ok()
                .and_then(|raw| Commit::decode(&raw.payload).ok())
                .map(|commit| {
                    build_commit_track_info(repo, kstore, spec_oid, &commit, Some(&spec.change_uid))
                })
        });
        spec_infos.push(info);
    }

    let mut matched_by_spec: Vec<Option<(usize, StackMatchMethod)>> = vec![None; specs.len()];
    let mut claimed_trunk: HashSet<usize> = HashSet::new();

    for method in [
        StackMatchMethod::Oid,
        StackMatchMethod::ChangeId,
        StackMatchMethod::PatchId,
        StackMatchMethod::TreeFingerprint,
    ] {
        for (s_idx, spec_info_opt) in spec_infos.iter().enumerate() {
            if matched_by_spec[s_idx].is_some() {
                continue;
            }
            let Some(spec_info) = spec_info_opt else {
                continue;
            };
            if let Some((t_idx, _)) = trunk_infos.iter().enumerate().find(|(t_idx, t_info)| {
                !claimed_trunk.contains(t_idx) && info_matches_by(spec_info, t_info, method)
            }) {
                claimed_trunk.insert(t_idx);
                matched_by_spec[s_idx] = Some((t_idx, method));
            }
        }
    }

    let mut matched = Vec::new();
    for (s_idx, spec) in specs.iter().enumerate() {
        if let Some((t_idx, matched_by)) = matched_by_spec[s_idx] {
            matched.push(TrunkMergedMatch {
                change_uid: spec.change_uid.clone(),
                branch: spec.branch.clone(),
                local_oid: spec.commit_oid.clone(),
                trunk_oid: trunk_infos[t_idx].oid_hex.clone(),
                matched_by,
            });
        }
    }
    matched
}

fn cmd_stack_submit(args: &[String]) -> CliResult<()> {
    let opts = parse_stack_opts(args);
    preflight_mutation("stack submit")?;
    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (_heads, view, _dag) = load_view_and_dag(&repo, &kstore)?;

    let remote_resolved = if opts.remote.is_some() {
        Some(resolve_remote_url(&repo, opts.remote.as_deref())?)
    } else {
        resolve_remote_url(&repo, None).ok()
    };
    let remote_name = remote_resolved
        .as_ref()
        .and_then(|(n, _)| n.as_deref())
        .unwrap_or("origin");

    let tip = current_wc_oid_for_repo(&repo, &view)
        .or_else(|| current_wc_oid(&view))
        .or_else(|| repo.refs().resolve("HEAD").ok())
        .ok_or_else(|| CliError::Msg("cannot submit stack: unborn HEAD".into()))?;
    let (_trunk_oid, specs) = collect_mutable_stack(&repo, &kstore, remote_name, &opts.trunk, tip)?;
    if specs.is_empty() {
        return Err(CliError::Msg(format!(
            "no mutable commits above `{}` to submit",
            opts.trunk
        )));
    }

    // Fail-closed conflict fence before pushing or submitting stack PRs.
    let stack_oids: Vec<Oid> = specs
        .iter()
        .filter_map(|s| Oid::from_hex(&s.commit_oid).ok())
        .collect();
    kstore
        .push_fence_check(&stack_oids, false)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let (provider, api_base, repo_slug, token) = resolve_forge_endpoint(&repo, &opts)?;
    let embed_pr_meta = crate::cmd::kinetic::colocated::history_github_pr_meta_enabled(&repo);

    // Push tracking branches `refs/heads/arks/stack/<short-uid>` with `--force-with-lease`
    // over HTTP(S), SSH, or `git://`, strictly propagating errors.
    if !opts.no_push {
        if let Some((rn, remote_url)) = remote_resolved {
            push_stack_branches(&mut repo, rn.as_deref(), &remote_url, &specs)?;
        }
    }

    let outcome = arks_hub::stack::submit_stack_opts(
        provider,
        &api_base,
        &repo_slug,
        &opts.trunk,
        token.as_deref(),
        &specs,
        embed_pr_meta,
    )
    .map_err(CliError::Msg)?;

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&outcome).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Submitted {} stacked PR(s) via {} onto `{}`:",
            outcome.items.len(),
            outcome.provider.as_str(),
            outcome.trunk
        );
        for item in &outcome.items {
            println!(
                "  #{}  k-{}  {} -> {}  [{}]  {}",
                item.pr_number,
                short_change_uid(&item.change_uid),
                item.branch,
                item.base_branch,
                item.state,
                item.title
            );
        }
    }
    Ok(())
}

fn cmd_stack_sync(args: &[String]) -> CliResult<()> {
    let opts = parse_stack_opts(args);
    preflight_mutation("stack sync")?;
    let (pre_sync_heads, pre_sync_view) = capture_pre_sync_baseline();
    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, _dag) = load_view_and_dag(&repo, &kstore)?;
    let ws_id = workspace_id_for_repo(&repo);

    let remote_resolved = if opts.remote.is_some() {
        Some(resolve_remote_url(&repo, opts.remote.as_deref())?)
    } else {
        resolve_remote_url(&repo, None).ok()
    };
    let remote_name = remote_resolved
        .as_ref()
        .and_then(|(n, _)| n.as_deref())
        .unwrap_or("origin")
        .to_string();

    let tip = current_wc_oid_for_repo(&repo, &view)
        .or_else(|| current_wc_oid(&view))
        .or_else(|| repo.refs().resolve("HEAD").ok())
        .ok_or_else(|| CliError::Msg("cannot sync stack: unborn HEAD".into()))?;
    // Capture local stack above current trunk merge-base BEFORE fetching remote trunk
    // so fast-forward landed bottom commits remain visible in `specs` for sync reporting.
    let (old_stop_oid, mut specs) =
        collect_mutable_stack(&repo, &kstore, &remote_name, &opts.trunk, tip)?;

    let prior_view = load_prior_baseline_view(&kstore, &pre_sync_heads, pre_sync_view);
    let prior_candidates = collect_prior_stack_candidates(
        &repo,
        &kstore,
        prior_view.as_ref(),
        &remote_name,
        old_stop_oid,
    );
    let (mut tracked_commits, mut view_dirty) = reconcile_rewritten_stack_commits(
        &mut repo,
        &kstore,
        &mut view,
        &mut specs,
        &prior_candidates,
    );
    if tracked_commits.iter().any(|tc| tc.rewritten) || (prior_view.is_none() && !specs.is_empty())
    {
        view_dirty = true;
    }

    // Best-effort fetch of remote trunk when the remote is a Git network URL.
    if let Some((_, ref remote_url)) = remote_resolved {
        if is_network_git_remote(remote_url) {
            let _ = fetch_remote_with(
                &mut repo,
                remote_url,
                &remote_name,
                &FetchOptions::default(),
            );
        }
    }

    let has_explicit_forge = opts.provider.is_some() || opts.api_base.is_some();
    let remote_is_network = remote_resolved
        .as_ref()
        .is_some_and(|(_, u)| is_network_git_remote(u));
    let mut sync_out = if has_explicit_forge || remote_is_network {
        let (provider, api_base, repo_slug, token) = resolve_forge_endpoint(&repo, &opts)?;
        sync_stack_with_forge(
            provider,
            &api_base,
            &repo_slug,
            &opts.trunk,
            token.as_deref(),
            &specs,
        )
        .map_err(CliError::Msg)?
    } else {
        StackSyncOutcome {
            provider: StackForgeProvider::ArksServe,
            merged_change_uids: Vec::new(),
            merged_branches: Vec::new(),
            retargeted_prs: Vec::new(),
            open_items: Vec::new(),
        }
    };

    let new_trunk_oid = resolve_trunk_oid(&repo, &remote_name, &opts.trunk, tip).or(old_stop_oid);

    // Augment forge-detected merges with 4-tier trunk commit matching:
    // OID -> Arks-Change-Id/Change-Id -> git-patch-id --stable -> tree patch fingerprint.
    let mut merged_matches = Vec::new();
    if let Some(trunk_tip) = new_trunk_oid {
        for m in detect_trunk_merged_specs(&repo, Some(&kstore), old_stop_oid, trunk_tip, &specs) {
            if !sync_out.merged_change_uids.contains(&m.change_uid) {
                sync_out.merged_change_uids.push(m.change_uid.clone());
            }
            if !sync_out.merged_branches.contains(&m.branch) {
                sync_out.merged_branches.push(m.branch.clone());
            }
            if let Some(tc) = tracked_commits
                .iter_mut()
                .find(|tc| tc.change_uid == m.change_uid)
            {
                tc.status = "merged";
                tc.matched_by = m.matched_by;
            }
            merged_matches.push(m);
        }
    }
    for uid in &sync_out.merged_change_uids {
        if let Some(tc) = tracked_commits.iter_mut().find(|tc| &tc.change_uid == uid) {
            tc.status = "merged";
        }
    }

    // Prune merged stack tracking refs locally and in the Kinetic view,
    // never deleting the currently checked-out branch ref.
    let checked_out_ref = current_symbolic_head(&repo);
    for branch in &sync_out.merged_branches {
        let local_ref = format!("refs/heads/{branch}");
        let remote_ref = format!("refs/remotes/{remote_name}/{branch}");
        let origin_ref = format!("refs/remotes/origin/{branch}");
        let skip_local_delete = checked_out_ref.as_deref() == Some(local_ref.as_str());
        if !skip_local_delete {
            let _ = repo.refs_mut().delete(&local_ref, None);
        }
        let _ = repo.refs_mut().delete(&remote_ref, None);
        if origin_ref != remote_ref {
            let _ = repo.refs_mut().delete(&origin_ref, None);
        }
        let removed_local = !skip_local_delete && view.refs.remove(&local_ref).is_some();
        let removed_remote = view.refs.remove(&remote_ref).is_some();
        let removed_origin = view.refs.remove(&origin_ref).is_some();
        if removed_local || removed_remote || removed_origin {
            view_dirty = true;
        }
    }

    // Restack remaining open commits onto latest trunk (or advance cleanly to trunk
    // when all stack commits have landed).
    let mut restacked = 0usize;
    let mut journal_committed = false;
    if !sync_out.merged_change_uids.is_empty() {
        if let Some(target_trunk_oid) = new_trunk_oid {
            let prev_oid = current_wc_oid_for_repo(&repo, &view).or_else(|| current_wc_oid(&view));
            let branch_to_advance = checked_out_branch_if_at(&repo, &tip);
            let (count, new_tip_oid) = restack_open_commits(
                &mut repo,
                &kstore,
                &mut view,
                &specs,
                &sync_out.merged_change_uids,
                old_stop_oid,
                target_trunk_oid,
            )?;
            restacked = count;
            for tc in &mut tracked_commits {
                if tc.status == "open" {
                    if let Some(oids) = view.change_index.get(&tc.change_uid) {
                        if let Some(latest_oid) = oids.last() {
                            if latest_oid != &tc.commit_oid {
                                tc.previous_oid = Some(tc.commit_oid.clone());
                                tc.commit_oid = latest_oid.clone();
                            }
                        }
                    }
                }
            }
            let target_wc_oid = new_tip_oid.unwrap_or(target_trunk_oid);
            let target_wc_hex = target_wc_oid.to_hex();
            for spec in &specs {
                if spec.commit_oid != target_wc_hex {
                    view.visible_heads.remove(&spec.commit_oid);
                }
            }
            materialize_commit_to_worktree(&repo, &target_wc_oid, prev_oid.as_ref())?;
            sync_colocated_head_and_index(&mut repo, &target_wc_oid, branch_to_advance.as_deref())?;
            let target_uid = kstore
                .get_or_synth_envelope(&repo, &target_wc_oid)
                .map_err(|e| CliError::Msg(e.to_string()))?
                .change_uid
                .to_base32();
            view.workspaces.insert(
                ws_id.clone(),
                WorkspaceView {
                    workspace_id: ws_id.clone(),
                    commit_oid: target_wc_hex.clone(),
                    change_uid: Some(target_uid),
                },
            );
            view.visible_heads.insert(target_wc_hex);
            record_colocated_head_in_view(&repo, &mut view);
            let op_desc = if new_tip_oid.is_some() {
                format!("stack sync: restacked {restacked} open commit(s)")
            } else {
                format!(
                    "stack sync: all {} stack commit(s) landed on `{}`",
                    sync_out.merged_change_uids.len(),
                    opts.trunk
                )
            };
            kstore
                .journal()
                .commit_op(
                    heads.clone(),
                    &view,
                    default_actor(),
                    &ws_id,
                    vec!["arks".into(), "stack".into(), "sync".into()],
                    op_desc,
                )
                .map_err(|e| CliError::Msg(e.to_string()))?;
            journal_committed = true;
        }
    }

    if !journal_committed && view_dirty {
        let rewritten_count = tracked_commits.iter().filter(|tc| tc.rewritten).count();
        let desc = if !sync_out.merged_branches.is_empty() {
            format!(
                "stack sync: pruned {} merged branch ref(s)",
                sync_out.merged_branches.len()
            )
        } else if rewritten_count > 0 {
            format!("stack sync: reconciled {rewritten_count} rewritten stack commit(s)")
        } else {
            format!(
                "stack sync: tracked {} stack commit(s)",
                tracked_commits.len()
            )
        };
        kstore
            .journal()
            .commit_op(
                heads,
                &view,
                default_actor(),
                &ws_id,
                vec!["arks".into(), "stack".into(), "sync".into()],
                desc,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?;
    }

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "provider": sync_out.provider.as_str(),
                "merged_change_uids": sync_out.merged_change_uids,
                "merged_branches": sync_out.merged_branches,
                "merged_matches": merged_matches,
                "tracked_commits": tracked_commits,
                "retargeted_prs": sync_out.retargeted_prs,
                "restacked_commits": restacked,
                "open_items": sync_out.open_items
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let rewritten_count = tracked_commits.iter().filter(|tc| tc.rewritten).count();
        println!(
            "Stack sync ({}): {} merged, {} rewritten, {} PR(s) retargeted, {} open commit(s) restacked",
            sync_out.provider.as_str(),
            sync_out.merged_change_uids.len(),
            rewritten_count,
            sync_out.retargeted_prs.len(),
            restacked
        );
    }
    Ok(())
}

/// Resolve the algebraic rebase `old_base` for an open stack commit from its own
/// first parent, falling back to `fallback_base` for root commits.
fn commit_restack_old_base(repo: &Repository, old_oid: &Oid, fallback_base: Oid) -> Oid {
    repo.get_object(old_oid)
        .ok()
        .and_then(|raw| Commit::decode(&raw.payload).ok())
        .and_then(|commit| commit.parents.first().copied())
        .unwrap_or(fallback_base)
}

/// Restack all non-merged commits in `specs` onto `target_trunk_oid`, computing each
/// commit's `old_base` from its own first parent so out-of-order merges never invert diffs.
///
/// Propagates rebase and ref-update errors fail-closed, pins GC keep refs, honors
/// `arks.history.trailer`, and updates `view.refs`.
fn restack_open_commits(
    repo: &mut Repository,
    kstore: &KineticStore,
    view: &mut RepoView,
    specs: &[StackCommitSpec],
    merged_change_uids: &[String],
    old_stop_oid: Option<Oid>,
    target_trunk_oid: Oid,
) -> CliResult<(usize, Option<Oid>)> {
    let resolvers = ResolverRegistry::default();
    let actor = default_actor();
    let emit_trailer = should_emit_change_id_trailer(repo);
    let fallback_old_base = old_stop_oid.unwrap_or(target_trunk_oid);
    let mut cur_new_base = target_trunk_oid;
    let mut new_tip_oid: Option<Oid> = None;
    let mut restacked = 0usize;

    for spec in specs {
        if merged_change_uids.contains(&spec.change_uid) {
            continue;
        }
        let old_oid = Oid::from_hex(&spec.commit_oid).map_err(|e| {
            CliError::Msg(format!(
                "invalid commit OID `{}` for stack branch `{}`: {e}",
                spec.commit_oid, spec.branch
            ))
        })?;
        let old_base = commit_restack_old_base(repo, &old_oid, fallback_old_base);
        let (new_oid, new_env, _) = kstore
            .rebase_commit_algebraic(
                repo,
                &old_oid,
                &old_base,
                &cur_new_base,
                &actor,
                MutationCause::Restack,
                SameChangePolicy::Accept,
                &resolvers,
                emit_trailer,
            )
            .map_err(|e| {
                CliError::Msg(format!(
                    "failed to restack stack commit `{}` onto `{}`: {e}",
                    &spec.commit_oid[..8.min(spec.commit_oid.len())],
                    &cur_new_base.to_hex()[..8]
                ))
            })?;
        kstore
            .pin_gc_keep_ref(repo, &new_oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        crate::cmd::kinetic::colocated::mirror_commit_history_note_best_effort(
            repo, kstore, &new_oid,
        );
        let new_uid = new_env.change_uid.to_base32();
        let new_hex = new_oid.to_hex();
        remove_oid_from_other_change_index_entries(view, &new_uid, &spec.commit_oid);
        view.record_change_commit(&new_uid, &new_hex, Some(&spec.commit_oid));
        // Update any local stack tracking branch pointing at the old commit and mirror in view.refs.
        let local_stack_ref = format!("refs/heads/{}", spec.branch);
        if repo.refs().resolve(&local_stack_ref).ok() == Some(old_oid) {
            repo.refs_mut()
                .update(&local_stack_ref, &new_oid, Some(&old_oid))?;
            view.refs
                .insert(local_stack_ref, RefState::Resolved(new_hex));
        }
        cur_new_base = new_oid;
        new_tip_oid = Some(new_oid);
        restacked += 1;
    }

    Ok((restacked, new_tip_oid))
}

fn cmd_stack_status(args: &[String]) -> CliResult<()> {
    let opts = parse_stack_opts(args);
    let Some((repo, _kstore, _)) = open_kinetic_if_enabled(false)? else {
        return emit_kinetic_disabled_notice("stack status", opts.json);
    };
    let (provider, api_base, repo_slug, token) = resolve_forge_endpoint(&repo, &opts)?;
    let badges = fetch_live_pr_badges(provider, &api_base, &repo_slug, token.as_deref())
        .map_err(CliError::Msg)?;

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&badges).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if badges.is_empty() {
        println!("(no active pull requests on forge)");
    } else {
        for b in &badges {
            println!(
                "#{}  {} -> {}  [{}] [review:{}] [ci:{}]",
                b.pr_number, b.branch, b.base_branch, b.pr_state, b.review_state, b.ci_status
            );
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_hash::ObjectFormat;
    use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::ObjectStore;
    use std::fs;
    use std::path::Path;
    use tempfile::TempDir;

    fn init_temp_repo(dir: &Path) -> Repository {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).expect("mkdir objects");
        fs::create_dir_all(git_dir.join("refs/heads")).expect("mkdir refs/heads");
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").expect("write HEAD");
        fs::write(
            git_dir.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n",
        )
        .expect("write config");
        Repository::open(&git_dir).expect("open temp repo")
    }

    fn test_sig(ts: i64) -> Signature {
        Signature {
            name: "Stack Test".into(),
            email: "stack-test@example.invalid".into(),
            timestamp: ts,
            timezone: "+0000".into(),
        }
    }

    fn write_files_tree(repo: &mut Repository, files: &[(&str, &[u8])]) -> Oid {
        let mut entries = Vec::with_capacity(files.len());
        for (name, content) in files {
            let blob = repo
                .store_mut()
                .put(
                    ObjectFormat::Sha1,
                    &RawObject::new(ObjectKind::Blob, content.to_vec()),
                )
                .expect("put blob");
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: (*name).into(),
                oid: blob,
            });
        }
        let tree_payload = Tree::new(entries)
            .expect("build tree")
            .encode()
            .expect("encode tree");
        repo.store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree_payload),
            )
            .expect("put tree")
    }

    fn write_commit(
        repo: &mut Repository,
        tree: Oid,
        parents: Vec<Oid>,
        msg: &str,
        ts: i64,
    ) -> Oid {
        let payload = Commit {
            tree,
            parents,
            author: test_sig(ts),
            committer: test_sig(ts),
            gpgsig: None,
            message: msg.into(),
        }
        .encode()
        .expect("encode commit");
        repo.store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Commit, payload),
            )
            .expect("put commit")
    }

    #[test]
    fn short_change_uid_handles_multibyte_utf8_without_panicking() {
        assert_eq!(short_change_uid("0123456789abcdef"), "01234567");
        assert_eq!(short_change_uid("abc"), "abc");
        assert_eq!(short_change_uid("αβγδεζηθικλ"), "αβγδεζηθ");
    }

    #[test]
    fn zero_oid_for_kind_supports_sha1_and_sha256() {
        let sha1 = zero_oid_for_kind(OidKind::Sha1).expect("sha1 zero oid");
        assert_eq!(sha1.to_hex(), "0".repeat(40));

        let sha256 = zero_oid_for_kind(OidKind::Sha256).expect("sha256 zero oid");
        assert_eq!(sha256.to_hex(), "0".repeat(64));
    }

    #[test]
    fn restack_open_commits_uses_per_commit_parent_for_out_of_order_merge() {
        let tmp = TempDir::new().expect("tempdir");
        let mut repo = init_temp_repo(tmp.path());
        let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

        // Initial trunk T0: base.txt
        let t0_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n")]);
        let t0 = write_commit(&mut repo, t0_tree, Vec::new(), "T0 base\n", 1_700_000_000);

        // Stack [A, B, C] built on T0.
        let a_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n"), ("a.txt", b"alpha\n")]);
        let a = write_commit(&mut repo, a_tree, vec![t0], "Commit A\n", 1_700_000_001);

        let b_tree = write_files_tree(
            &mut repo,
            &[
                ("base.txt", b"base\n"),
                ("a.txt", b"alpha\n"),
                ("b.txt", b"beta\n"),
            ],
        );
        let b = write_commit(&mut repo, b_tree, vec![a], "Commit B\n", 1_700_000_002);

        let c_tree = write_files_tree(
            &mut repo,
            &[
                ("base.txt", b"base\n"),
                ("a.txt", b"alpha\n"),
                ("b.txt", b"beta\n"),
                ("c.txt", b"gamma\n"),
            ],
        );
        let c = write_commit(&mut repo, c_tree, vec![b], "Commit C\n", 1_700_000_003);

        // Out-of-order merge: B lands directly onto trunk as T1 (contains base.txt + b.txt)
        // while A and C remain open.
        let t1_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n"), ("b.txt", b"beta\n")]);
        let t1 = write_commit(&mut repo, t1_tree, vec![t0], "T1 merge B\n", 1_700_000_004);

        // Verify per-commit parent resolution (including root fallback).
        assert_eq!(commit_restack_old_base(&repo, &t0, t1), t1);
        assert_eq!(commit_restack_old_base(&repo, &a, t1), t0);
        assert_eq!(commit_restack_old_base(&repo, &c, t1), b);

        let uid_a = kstore
            .get_or_synth_envelope(&repo, &a)
            .expect("env A")
            .change_uid
            .to_base32();
        let uid_b = kstore
            .get_or_synth_envelope(&repo, &b)
            .expect("env B")
            .change_uid
            .to_base32();
        let uid_c = kstore
            .get_or_synth_envelope(&repo, &c)
            .expect("env C")
            .change_uid
            .to_base32();

        let branch_a = format!("arks/stack/{}", short_change_uid(&uid_a));
        let branch_b = format!("arks/stack/{}", short_change_uid(&uid_b));
        let branch_c = format!("arks/stack/{}", short_change_uid(&uid_c));
        repo.refs_mut()
            .update(&format!("refs/heads/{branch_a}"), &a, None)
            .expect("set branch A");
        repo.refs_mut()
            .update(&format!("refs/heads/{branch_c}"), &c, None)
            .expect("set branch C");

        let specs = vec![
            StackCommitSpec {
                change_uid: uid_a,
                commit_oid: a.to_hex(),
                branch: branch_a.clone(),
                title: "Commit A".into(),
                body: String::new(),
            },
            StackCommitSpec {
                change_uid: uid_b.clone(),
                commit_oid: b.to_hex(),
                branch: branch_b,
                title: "Commit B".into(),
                body: String::new(),
            },
            StackCommitSpec {
                change_uid: uid_c,
                commit_oid: c.to_hex(),
                branch: branch_c.clone(),
                title: "Commit C".into(),
                body: String::new(),
            },
        ];

        let mut view = RepoView::default();
        let (restacked, new_tip_oid) = restack_open_commits(
            &mut repo,
            &kstore,
            &mut view,
            &specs,
            &[uid_b],
            Some(t0),
            t1,
        )
        .expect("restack open commits");
        assert_eq!(restacked, 2, "both open commits A and C must restack");
        let new_c = new_tip_oid.expect("new tip C' exists");
        let new_a = repo
            .refs()
            .resolve(&format!("refs/heads/{branch_a}"))
            .expect("branch A updated");
        assert_eq!(
            repo.refs().resolve(&format!("refs/heads/{branch_c}")).ok(),
            Some(new_c)
        );
        // Verify view.refs and GC keep-refs are updated for restacked commits.
        assert_eq!(
            view.refs.get(&format!("refs/heads/{branch_a}")),
            Some(&RefState::Resolved(new_a.to_hex()))
        );
        assert_eq!(
            view.refs.get(&format!("refs/heads/{branch_c}")),
            Some(&RefState::Resolved(new_c.to_hex()))
        );
        assert!(
            repo.refs()
                .resolve(&format!("refs/arks/keep/{}", new_a.to_hex()))
                .is_ok(),
            "restacked commit A' must be pinned with a GC keep ref"
        );
        assert!(
            repo.refs()
                .resolve(&format!("refs/arks/keep/{}", new_c.to_hex()))
                .is_ok(),
            "restacked commit C' must be pinned with a GC keep ref"
        );

        let a_commit =
            Commit::decode(&repo.get_object(&new_a).expect("obj A'").payload).expect("decode A'");
        assert_eq!(a_commit.parents, vec![t1]);
        let a_files = flatten_tree_local(&repo, repo.oid_kind(), a_commit.tree).expect("tree A'");
        assert!(
            a_files.contains_key("a.txt"),
            "A' must preserve A's change (a.txt)"
        );
        assert!(
            a_files.contains_key("b.txt"),
            "A' must NOT invert merged commit B's diff (b.txt)"
        );

        let c_commit =
            Commit::decode(&repo.get_object(&new_c).expect("obj C'").payload).expect("decode C'");
        assert_eq!(c_commit.parents, vec![new_a]);
        let c_files = flatten_tree_local(&repo, repo.oid_kind(), c_commit.tree).expect("tree C'");
        assert!(c_files.contains_key("base.txt"));
        assert!(c_files.contains_key("a.txt"));
        assert!(c_files.contains_key("b.txt"));
        assert!(c_files.contains_key("c.txt"));
    }

    #[test]
    fn restack_open_commits_propagates_errors_and_honors_trailer_never() {
        let tmp = TempDir::new().expect("tempdir");
        let mut repo = init_temp_repo(tmp.path());
        fs::write(
            repo.common_dir().join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tfilemode = true\n\tbare = false\n[arks \"history\"]\n\ttrailer = never\n",
        )
        .expect("write trailer=never config");
        let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

        let t0_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n")]);
        let t0 = write_commit(&mut repo, t0_tree, Vec::new(), "T0\n", 1_700_000_000);
        let a_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n"), ("a.txt", b"a\n")]);
        let a = write_commit(&mut repo, a_tree, vec![t0], "Stack A\n", 1_700_000_001);
        let t1_tree = write_files_tree(&mut repo, &[("base.txt", b"base\n"), ("t1.txt", b"t\n")]);
        let t1 = write_commit(&mut repo, t1_tree, vec![t0], "T1\n", 1_700_000_002);

        let uid_a = kstore
            .get_or_synth_envelope(&repo, &a)
            .expect("env A")
            .change_uid
            .to_base32();
        let specs = vec![StackCommitSpec {
            change_uid: uid_a,
            commit_oid: a.to_hex(),
            branch: "arks/stack/testa".into(),
            title: "Stack A".into(),
            body: String::new(),
        }];
        let mut view = RepoView::default();
        let (cnt, new_tip) =
            restack_open_commits(&mut repo, &kstore, &mut view, &specs, &[], Some(t0), t1)
                .expect("restack with trailer=never");
        assert_eq!(cnt, 1);
        let new_a = new_tip.expect("new tip");
        let new_a_commit =
            Commit::decode(&repo.get_object(&new_a).expect("obj").payload).expect("decode");
        assert!(
            !new_a_commit.message.contains("Arks-Change-Id:"),
            "restack_open_commits must honor arks.history.trailer=never:\n{}",
            new_a_commit.message
        );

        // Missing commit OID must fail closed rather than silently succeeding.
        let missing_specs = vec![StackCommitSpec {
            change_uid: "MISSINGUID".into(),
            commit_oid: "deadbeefdeadbeefdeadbeefdeadbeefdeadbeef".into(),
            branch: "arks/stack/missing".into(),
            title: "Missing".into(),
            body: String::new(),
        }];
        assert!(
            restack_open_commits(
                &mut repo,
                &kstore,
                &mut view,
                &missing_specs,
                &[],
                Some(t0),
                t1,
            )
            .is_err(),
            "restack_open_commits must propagate rebase errors fail-closed"
        );
    }

    #[test]
    fn detect_trunk_merged_specs_matches_oid_change_id_and_patch_id_in_priority_order() {
        let tmp = TempDir::new().expect("tempdir");
        let mut repo = init_temp_repo(tmp.path());
        let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

        let base_doc = b"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n";
        let t0_tree = write_files_tree(&mut repo, &[("shared.txt", base_doc)]);
        let t0 = write_commit(&mut repo, t0_tree, Vec::new(), "T0 base\n", 1_700_000_000);

        // Local stack commit A: edits top of shared.txt, NO trailer.
        let a_doc = b"line1-stack\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n";
        let a_tree = write_files_tree(&mut repo, &[("shared.txt", a_doc)]);
        let a = write_commit(&mut repo, a_tree, vec![t0], "Stack A\n", 1_700_000_001);

        // Local stack commit B: adds b.txt with standard Gerrit Change-Id.
        let gerrit_id = "I0123456789abcdef0123456789abcdef01234567";
        let b_tree = write_files_tree(&mut repo, &[("shared.txt", a_doc), ("b.txt", b"v1\n")]);
        let b = write_commit(
            &mut repo,
            b_tree,
            vec![a],
            &format!("Stack B\n\nChange-Id: {gerrit_id}\n"),
            1_700_000_002,
        );

        // Trunk advances with T1 editing bottom of shared.txt (changes blob OID!).
        let t1_doc = b"line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8-trunk\n";
        let t1_tree = write_files_tree(&mut repo, &[("shared.txt", t1_doc)]);
        let t1 = write_commit(
            &mut repo,
            t1_tree,
            vec![t0],
            "T1 trunk edit\n",
            1_700_000_010,
        );

        // Rebased A' on trunk: same hunk at top of shared.txt, different blob OID, different message!
        let a_rebased_doc = b"line1-stack\nline2\nline3\nline4\nline5\nline6\nline7\nline8-trunk\n";
        let a_rebased_tree = write_files_tree(&mut repo, &[("shared.txt", a_rebased_doc)]);
        let a_rebased = write_commit(
            &mut repo,
            a_rebased_tree,
            vec![t1],
            "Landed A without trailer\n",
            1_700_000_011,
        );

        // Amended B' on trunk: modified diff (`v2`), preserves Change-Id trailer!
        let b_amended_tree = write_files_tree(
            &mut repo,
            &[("shared.txt", a_rebased_doc), ("b.txt", b"v2-amended\n")],
        );
        let b_amended = write_commit(
            &mut repo,
            b_amended_tree,
            vec![a_rebased],
            &format!("Landed B amended\n\nChange-Id: {gerrit_id}\n"),
            1_700_000_012,
        );

        // Sanity: A and A' have DIFFERENT tree fingerprints (shared.txt blob OIDs differ)
        // yet IDENTICAL git-patch-id --stable!
        let a_commit = Commit::decode(&repo.get_object(&a).expect("a").payload).expect("dec a");
        let ar_commit =
            Commit::decode(&repo.get_object(&a_rebased).expect("a'").payload).expect("dec a'");
        assert_ne!(
            commit_patch_fingerprint(&repo, &a_commit),
            commit_patch_fingerprint(&repo, &ar_commit)
        );
        assert_eq!(
            crate::cmd::revwalk::patch_id(&repo, &a, &a_commit).expect("pid a"),
            crate::cmd::revwalk::patch_id(&repo, &a_rebased, &ar_commit).expect("pid a'")
        );

        let uid_a = resolve_commit_change_uid(&repo, &kstore, &a, &a_commit).to_base32();
        let b_commit = Commit::decode(&repo.get_object(&b).expect("b").payload).expect("dec b");
        let uid_b = resolve_commit_change_uid(&repo, &kstore, &b, &b_commit).to_base32();
        let specs = vec![
            StackCommitSpec {
                change_uid: uid_a.clone(),
                commit_oid: a.to_hex(),
                branch: format!("arks/stack/{}", short_change_uid(&uid_a)),
                title: "Stack A".into(),
                body: String::new(),
            },
            StackCommitSpec {
                change_uid: uid_b.clone(),
                commit_oid: b.to_hex(),
                branch: format!("arks/stack/{}", short_change_uid(&uid_b)),
                title: "Stack B".into(),
                body: String::new(),
            },
        ];

        let matches = detect_trunk_merged_specs(&repo, Some(&kstore), Some(t0), b_amended, &specs);
        assert_eq!(matches.len(), 2);
        assert_eq!(matches[0].change_uid, uid_a);
        assert_eq!(matches[0].matched_by, StackMatchMethod::PatchId);
        assert_eq!(matches[1].change_uid, uid_b);
        assert_eq!(matches[1].matched_by, StackMatchMethod::ChangeId);
    }

    #[test]
    fn detect_trunk_merged_specs_enforces_unique_claim_global_priority_and_stop_ancestors() {
        let tmp = TempDir::new().expect("tempdir");
        let mut repo = init_temp_repo(tmp.path());
        let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

        // Ancient ancestor T_old before stop_base T0.
        let old_tree = write_files_tree(&mut repo, &[("old.txt", b"old\n")]);
        let t_old = write_commit(&mut repo, old_tree, Vec::new(), "T_old\n", 1_700_000_000);
        let t0_tree = write_files_tree(&mut repo, &[("old.txt", b"old\n"), ("base.txt", b"b\n")]);
        let t0 = write_commit(
            &mut repo,
            t0_tree,
            vec![t_old],
            "T0 stop_base\n",
            1_700_000_001,
        );

        // Two distinct stack commits with IDENTICAL patch (`dup.txt = same`):
        // - S1 has NO trailer (matches landed trunk commit only by PatchId)
        // - S2 has `Change-Id` matching the landed trunk commit (higher priority!)
        let cid = "Ifeedface0123456789abcdef0123456789abcdef";
        let s1_tree = write_files_tree(
            &mut repo,
            &[
                ("old.txt", b"old\n"),
                ("base.txt", b"b\n"),
                ("dup.txt", b"same\n"),
            ],
        );
        let s1 = write_commit(&mut repo, s1_tree, vec![t0], "Stack S1\n", 1_700_000_002);
        let s2 = write_commit(
            &mut repo,
            s1_tree,
            vec![t0],
            &format!("Stack S2\n\nChange-Id: {cid}\n"),
            1_700_000_003,
        );

        // Trunk lands ONE commit carrying `dup.txt = same` + `Change-Id: cid`, then a merge
        // commit whose 2nd parent points to `t_old` (an ancestor of stop_base `t0`).
        let landed = write_commit(
            &mut repo,
            s1_tree,
            vec![t0],
            &format!("Landed S2\n\nChange-Id: {cid}\n"),
            1_700_000_010,
        );
        let merge_tip = write_commit(
            &mut repo,
            s1_tree,
            vec![landed, t_old],
            "Merge historic branch\n",
            1_700_000_011,
        );

        // Include a third stack spec matching `t_old` by OID to verify ancestors(stop_base) stops scan.
        let specs = vec![
            StackCommitSpec {
                change_uid: "UID_S1".into(),
                commit_oid: s1.to_hex(),
                branch: "arks/stack/s1".into(),
                title: "S1".into(),
                body: String::new(),
            },
            StackCommitSpec {
                change_uid: "UID_S2".into(),
                commit_oid: s2.to_hex(),
                branch: "arks/stack/s2".into(),
                title: "S2".into(),
                body: String::new(),
            },
            StackCommitSpec {
                change_uid: "UID_OLD".into(),
                commit_oid: t_old.to_hex(),
                branch: "arks/stack/old".into(),
                title: "Old".into(),
                body: String::new(),
            },
        ];

        let matches = detect_trunk_merged_specs(&repo, Some(&kstore), Some(t0), merge_tip, &specs);
        assert_eq!(
            matches.len(),
            1,
            "single landed trunk commit must match at most 1 stack commit and stop at ancestors(stop_base): {matches:?}"
        );
        assert_eq!(matches[0].change_uid, "UID_S2");
        assert_eq!(matches[0].matched_by, StackMatchMethod::ChangeId);
        assert_eq!(matches[0].trunk_oid, landed.to_hex());
    }

    #[test]
    fn load_prior_baseline_view_skips_post_rewrite_auto_snapshot_and_external_git() {
        let tmp = TempDir::new().expect("tempdir");
        let repo = init_temp_repo(tmp.path());
        let kstore = KineticStore::open(repo.common_dir()).expect("open kinetic store");

        // Op 1: pre-rewrite baseline view tracking commit C1.
        let mut v1 = RepoView::default();
        v1.record_change_commit("UID_C1", "1111111111111111111111111111111111111111", None);
        let op1 = kstore
            .journal()
            .commit_op(
                vec![],
                &v1,
                "dev",
                "default",
                vec!["arks".into(), "stack".into(), "sync".into()],
                "baseline sync",
            )
            .expect("commit op1");

        // Op 2: external-git import after rebase to C1'.
        let mut v2 = RepoView::default();
        v2.record_change_commit(
            "UID_C1_NEW",
            "2222222222222222222222222222222222222222",
            None,
        );
        let op2 = kstore
            .journal()
            .commit_op(
                vec![op1.op_id.clone()],
                &v2,
                "external-git",
                "default",
                vec!["git".into(), "external-import".into()],
                "external git import",
            )
            .expect("commit op2");

        // Op 3: post-rewrite auto-snapshot caused by dirty worktree files.
        let mut v3 = v2.clone();
        v3.record_change_commit(
            "UID_DIRTY",
            "3333333333333333333333333333333333333333",
            None,
        );
        let _op3 = kstore
            .journal()
            .commit_op(
                vec![op2.op_id],
                &v3,
                "dev",
                "default",
                vec!["arks".into(), "snapshot".into()],
                "guarded working-copy snapshot",
            )
            .expect("commit op3");

        let recovered = load_prior_baseline_view(&kstore, &[op1.op_id], Some(v1.clone()))
            .expect("must recover pre-rewrite baseline view");
        assert!(
            recovered.change_index.contains_key("UID_C1"),
            "must recover pre-rewrite baseline Op 1, not post-rewrite snapshot Op 3: {recovered:?}"
        );
        assert!(!recovered.change_index.contains_key("UID_DIRTY"));
    }
}
