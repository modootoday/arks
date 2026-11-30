//! `arks stack submit|sync|status`: Forge-agnostic Stacked PR CLI.
//!
//! Orchestrates cascading Pull Requests / Merge Requests across `arks serve`,
//! GitHub, and GitLab via `arks-hub::stack`, automatically retargeting remaining
//! PRs and restacking open commits via `K-Merge` when bottom changes land.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.2.

use crate::cmd::kinetic::colocated::{
    checked_out_branch_if_at, record_colocated_head_in_view, sync_colocated_head_and_index,
};
use crate::cmd::kinetic::push_onto::resolve_remote_url;
use crate::cmd::kinetic::{
    commit_subject, current_wc_oid, default_actor, default_workspace_id,
    emit_kinetic_disabled_notice, flatten_tree_local, load_view_and_dag,
    materialize_commit_to_worktree, open_kinetic_and_sync, open_kinetic_if_enabled,
    wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_hub::stack::{
    StackCommitSpec, StackForgeProvider, StackSyncOutcome, compute_tree_patch_fingerprint,
    derive_forge_endpoint_from_remote, fetch_live_pr_badges, sync_stack_with_forge,
};
use arks_kinetic::{
    KineticStore, MutationCause, RepoView, ResolverRegistry, SameChangePolicy, WorkspaceView,
    extract_change_id_trailer,
};
use arks_object::Commit;
use arks_oid::{Oid, OidKind};
use arks_remote::{
    FetchOptions, GitDaemonUrl, PushOptions, PushRefStatus, PushUpdate, SshRemoteUrl,
    fetch_remote_with, ls_remote_for_push, push_git_report, push_http_report, push_ssh_report,
};
use arks_repo::Repository;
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

/// Discover mutable linear stack `(stop_base_oid, Vec<StackCommitSpec>)` ordered bottom-to-top.
fn collect_mutable_stack(
    repo: &Repository,
    kstore: &arks_kinetic::KineticStore,
    remote_name: &str,
    trunk_name: &str,
    tip: Oid,
) -> CliResult<(Option<Oid>, Vec<StackCommitSpec>)> {
    let local_trunk = repo
        .refs()
        .resolve(&format!("refs/heads/{trunk_name}"))
        .ok();
    let remote_trunk = repo
        .refs()
        .resolve(&format!("refs/remotes/{remote_name}/{trunk_name}"))
        .ok()
        .or_else(|| {
            repo.refs()
                .resolve(&format!("refs/remotes/origin/{trunk_name}"))
                .ok()
        });
    let trunk_oid = match (local_trunk, remote_trunk) {
        (Some(l), _) if l != tip => Some(l),
        (_, Some(r)) if r != tip => Some(r),
        (l, r) => l.or(r),
    };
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
        let env = kstore
            .get_or_synth_envelope(repo, &oid)
            .map_err(|e| CliError::Msg(e.to_string()))?;
        let uid = env.change_uid.to_base32();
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

/// Inspect newly-landed trunk commits between `stop_base` and `trunk_tip` to detect
/// stack commits merged via fast-forward, rebase, or squash merge (matching by OID,
/// `Arks-Change-Id` trailer, or tree patch fingerprint).
fn detect_trunk_merged_specs(
    repo: &Repository,
    stop_base: Option<Oid>,
    trunk_tip: Oid,
    specs: &[StackCommitSpec],
) -> Vec<(String, String)> {
    const MAX_TRUNK_SCAN: usize = 256;
    let mut trunk_oids = HashSet::new();
    let mut trunk_change_uids = HashSet::new();
    let mut trunk_fingerprints = HashSet::new();

    let mut queue = VecDeque::from([trunk_tip]);
    let mut visited = HashSet::new();
    while let Some(oid) = queue.pop_front() {
        if stop_base == Some(oid) || !visited.insert(oid) {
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
        trunk_oids.insert(oid.to_hex());
        if let Some(cid) = extract_change_id_trailer(&commit.message) {
            trunk_change_uids.insert(cid.to_base32());
        }
        if let Some(meta) = arks_hub::stack::extract_pr_arks_meta(&commit.message) {
            trunk_change_uids.insert(meta.change_uid);
        }
        if let Some(note) = arks_kinetic::notes_history::read_commit_history_note(repo, &oid) {
            trunk_change_uids.insert(note.change_uid);
        }
        if let Some(fp) = commit_patch_fingerprint(repo, &commit) {
            trunk_fingerprints.insert(fp);
        }
        for p in commit.parents {
            if stop_base != Some(p) {
                queue.push_back(p);
            }
        }
    }

    let mut matched = Vec::new();
    for spec in specs {
        let oid_match = trunk_oids.contains(&spec.commit_oid);
        let trailer_match = trunk_change_uids.contains(&spec.change_uid);
        let fp_match = if oid_match || trailer_match {
            false
        } else {
            Oid::from_hex(&spec.commit_oid)
                .ok()
                .and_then(|oid| repo.get_object(&oid).ok())
                .and_then(|raw| Commit::decode(&raw.payload).ok())
                .and_then(|commit| commit_patch_fingerprint(repo, &commit))
                .is_some_and(|fp| trunk_fingerprints.contains(&fp))
        };
        if oid_match || trailer_match || fp_match {
            matched.push((spec.change_uid.clone(), spec.branch.clone()));
        }
    }
    matched
}

fn cmd_stack_submit(args: &[String]) -> CliResult<()> {
    let opts = parse_stack_opts(args);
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

    let tip = current_wc_oid(&view)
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
    let (mut repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (heads, mut view, _dag) = load_view_and_dag(&repo, &kstore)?;

    let remote_resolved = resolve_remote_url(&repo, opts.remote.as_deref()).ok();
    let remote_name = remote_resolved
        .as_ref()
        .and_then(|(n, _)| n.as_deref())
        .unwrap_or("origin")
        .to_string();

    let tip = current_wc_oid(&view)
        .or_else(|| repo.refs().resolve("HEAD").ok())
        .ok_or_else(|| CliError::Msg("cannot sync stack: unborn HEAD".into()))?;
    // Capture local stack above current trunk merge-base BEFORE fetching remote trunk
    // so fast-forward landed bottom commits remain visible in `specs` for sync reporting.
    let (old_stop_oid, specs) =
        collect_mutable_stack(&repo, &kstore, &remote_name, &opts.trunk, tip)?;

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

    let latest_remote_trunk = repo
        .refs()
        .resolve(&format!("refs/remotes/{remote_name}/{}", opts.trunk))
        .ok()
        .or_else(|| {
            repo.refs()
                .resolve(&format!("refs/remotes/origin/{}", opts.trunk))
                .ok()
        });
    let latest_local_trunk = repo
        .refs()
        .resolve(&format!("refs/heads/{}", opts.trunk))
        .ok();
    let new_trunk_oid = latest_remote_trunk
        .filter(|&o| o != tip)
        .or_else(|| latest_local_trunk.filter(|&o| o != tip))
        .or(latest_remote_trunk)
        .or(latest_local_trunk)
        .or(old_stop_oid);

    // Augment forge-detected merges with trunk commit OID / Arks-Change-Id / patch-fingerprint matching.
    if let Some(trunk_tip) = new_trunk_oid {
        for (uid, branch) in detect_trunk_merged_specs(&repo, old_stop_oid, trunk_tip, &specs) {
            if !sync_out.merged_change_uids.contains(&uid) {
                sync_out.merged_change_uids.push(uid);
            }
            if !sync_out.merged_branches.contains(&branch) {
                sync_out.merged_branches.push(branch);
            }
        }
    }

    // Prune merged stack tracking refs locally and in the Kinetic view.
    let mut view_dirty = false;
    for branch in &sync_out.merged_branches {
        let local_ref = format!("refs/heads/{branch}");
        let remote_ref = format!("refs/remotes/{remote_name}/{branch}");
        let origin_ref = format!("refs/remotes/origin/{branch}");
        let _ = repo.refs_mut().delete(&local_ref, None);
        let _ = repo.refs_mut().delete(&remote_ref, None);
        if origin_ref != remote_ref {
            let _ = repo.refs_mut().delete(&origin_ref, None);
        }
        let removed_local = view.refs.remove(&local_ref).is_some();
        let removed_remote = view.refs.remove(&remote_ref).is_some();
        let removed_origin = view.refs.remove(&origin_ref).is_some();
        if removed_local || removed_remote || removed_origin {
            view_dirty = true;
        }
    }

    // Restack remaining open commits onto latest trunk if bottom changes landed.
    let mut restacked = 0usize;
    if !sync_out.merged_change_uids.is_empty() {
        if let Some(target_trunk_oid) = new_trunk_oid {
            let (count, new_tip_oid) = restack_open_commits(
                &mut repo,
                &kstore,
                &mut view,
                &specs,
                &sync_out.merged_change_uids,
                old_stop_oid,
                target_trunk_oid,
            );
            restacked = count;
            if let Some(nt) = new_tip_oid {
                let prev_oid = current_wc_oid(&view);
                let branch_to_advance = checked_out_branch_if_at(&repo, &tip);
                materialize_commit_to_worktree(&repo, &nt, prev_oid.as_ref())?;
                sync_colocated_head_and_index(&mut repo, &nt, branch_to_advance.as_deref())?;
                let nt_uid = kstore
                    .get_or_synth_envelope(&repo, &nt)
                    .map(|e| e.change_uid.to_base32())
                    .unwrap_or_default();
                view.workspaces.insert(
                    default_workspace_id().to_string(),
                    WorkspaceView {
                        workspace_id: default_workspace_id().to_string(),
                        commit_oid: nt.to_hex(),
                        change_uid: Some(nt_uid),
                    },
                );
                record_colocated_head_in_view(&repo, &mut view);
                let _ = kstore.journal().commit_op(
                    heads,
                    &view,
                    default_actor(),
                    default_workspace_id(),
                    vec!["arks".into(), "stack".into(), "sync".into()],
                    format!("stack sync: restacked {restacked} open commit(s)"),
                );
            } else if view_dirty {
                let _ = kstore.journal().commit_op(
                    heads,
                    &view,
                    default_actor(),
                    default_workspace_id(),
                    vec!["arks".into(), "stack".into(), "sync".into()],
                    format!(
                        "stack sync: pruned {} merged branch ref(s)",
                        sync_out.merged_branches.len()
                    ),
                );
            }
        }
    }

    if opts.json {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "provider": sync_out.provider.as_str(),
                "merged_change_uids": sync_out.merged_change_uids,
                "merged_branches": sync_out.merged_branches,
                "retargeted_prs": sync_out.retargeted_prs,
                "restacked_commits": restacked,
                "open_items": sync_out.open_items
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Stack sync ({}): {} merged, {} PR(s) retargeted, {} open commit(s) restacked",
            sync_out.provider.as_str(),
            sync_out.merged_change_uids.len(),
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
fn restack_open_commits(
    repo: &mut Repository,
    kstore: &KineticStore,
    view: &mut RepoView,
    specs: &[StackCommitSpec],
    merged_change_uids: &[String],
    old_stop_oid: Option<Oid>,
    target_trunk_oid: Oid,
) -> (usize, Option<Oid>) {
    let resolvers = ResolverRegistry::default();
    let fallback_old_base = old_stop_oid.unwrap_or(target_trunk_oid);
    let mut cur_new_base = target_trunk_oid;
    let mut new_tip_oid: Option<Oid> = None;
    let mut restacked = 0usize;

    for spec in specs {
        if merged_change_uids.contains(&spec.change_uid) {
            continue;
        }
        if let Ok(old_oid) = Oid::from_hex(&spec.commit_oid) {
            let old_base = commit_restack_old_base(repo, &old_oid, fallback_old_base);
            if let Ok((new_oid, new_env, _)) = kstore.rebase_commit_algebraic(
                repo,
                &old_oid,
                &old_base,
                &cur_new_base,
                &default_actor(),
                MutationCause::Restack,
                SameChangePolicy::Accept,
                &resolvers,
                true,
            ) {
                crate::cmd::kinetic::colocated::mirror_commit_history_note_best_effort(
                    repo, kstore, &new_oid,
                );
                view.visible_heads.remove(&spec.commit_oid);
                view.visible_heads.insert(new_oid.to_hex());
                view.change_index
                    .insert(new_env.change_uid.to_base32(), vec![new_oid.to_hex()]);
                // Update any local stack tracking branch pointing at the old commit.
                let local_stack_ref = format!("refs/heads/{}", spec.branch);
                if repo.refs().resolve(&local_stack_ref).ok() == Some(old_oid) {
                    let _ = repo
                        .refs_mut()
                        .update(&local_stack_ref, &new_oid, Some(&old_oid));
                }
                cur_new_base = new_oid;
                new_tip_oid = Some(new_oid);
                restacked += 1;
            }
        }
    }

    (restacked, new_tip_oid)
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
        );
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
}
