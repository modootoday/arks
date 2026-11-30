//! `arks stack submit|sync|status`: Forge-agnostic Stacked PR CLI.
//!
//! Orchestrates cascading Pull Requests / Merge Requests across `arks serve`,
//! GitHub, and GitLab via `arks-hub::stack`, automatically retargeting remaining
//! PRs and restacking open commits via `K-Merge` when bottom changes land.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.2.

use crate::cmd::kinetic::push_onto::resolve_remote_url;
use crate::cmd::kinetic::{
    commit_subject, current_wc_oid, default_actor, default_workspace_id, load_view_and_dag,
    materialize_commit_to_worktree, open_kinetic_and_sync, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_hub::stack::{
    StackCommitSpec, StackForgeProvider, fetch_live_pr_badges, submit_stack, sync_stack_with_forge,
};
use arks_kinetic::{MutationCause, ResolverRegistry, SameChangePolicy, WorkspaceView};
use arks_object::Commit;
use arks_oid::Oid;
use arks_remote::{PushOptions, PushUpdate, push_http_report};
use arks_repo::Repository;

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

fn resolve_forge_endpoint(
    repo: &Repository,
    opts: &StackCommonOpts,
) -> CliResult<(StackForgeProvider, String, String, Option<String>)> {
    let remote_url = resolve_remote_url(repo, opts.remote.as_deref())
        .ok()
        .map(|(_, u)| u);
    let api_base = opts
        .api_base
        .clone()
        .or_else(|| remote_url.clone())
        .ok_or_else(|| {
            CliError::Msg(
                "unable to determine forge API URL; pass `--api-base <url>` or configure `origin`"
                    .into(),
            )
        })?;
    let provider = match opts.provider.as_deref() {
        Some(p) => StackForgeProvider::parse(p).map_err(CliError::Usage)?,
        None => StackForgeProvider::detect_from_url(&api_base),
    };
    let repo_slug = opts.repo_slug.clone().unwrap_or_else(|| {
        extract_repo_slug_from_url(&api_base).unwrap_or_else(|| "local/repo".to_string())
    });
    let token = opts
        .token
        .clone()
        .or_else(|| std::env::var("ARKS_HUB_TOKEN").ok())
        .or_else(|| std::env::var("GITHUB_TOKEN").ok())
        .or_else(|| std::env::var("GITLAB_TOKEN").ok());
    Ok((provider, api_base, repo_slug, token))
}

fn extract_repo_slug_from_url(url: &str) -> Option<String> {
    let trimmed = url.trim().trim_end_matches('/').trim_end_matches(".git");
    let after_scheme = trimmed.split("://").nth(1)?;
    let path = after_scheme.split_once('/')?.1.trim_matches('/');
    if path.contains('/') {
        Some(path.to_string())
    } else {
        None
    }
}

/// Discover mutable linear stack `(trunk_oid, Vec<StackCommitSpec>)` ordered bottom-to-top.
fn collect_mutable_stack(
    repo: &Repository,
    kstore: &arks_kinetic::KineticStore,
    trunk_name: &str,
    tip: Oid,
) -> CliResult<(Option<Oid>, Vec<StackCommitSpec>)> {
    let local_trunk = repo
        .refs()
        .resolve(&format!("refs/heads/{trunk_name}"))
        .ok();
    let remote_trunk = repo
        .refs()
        .resolve(&format!("refs/remotes/origin/{trunk_name}"))
        .ok();
    let trunk_oid = match (local_trunk, remote_trunk) {
        (Some(l), _) if l != tip => Some(l),
        (_, Some(r)) if r != tip => Some(r),
        (l, r) => l.or(r),
    };

    let mut chain = Vec::new();
    let mut cur = tip;
    let mut visited = std::collections::HashSet::new();
    while visited.insert(cur) {
        if trunk_oid == Some(cur) {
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
        let short_uid = uid[..8.min(uid.len())].to_string();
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
    Ok((trunk_oid, specs))
}

fn cmd_stack_submit(args: &[String]) -> CliResult<()> {
    let opts = parse_stack_opts(args);
    let (repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (_heads, view, _dag) = load_view_and_dag(&repo, &kstore)?;

    let tip = current_wc_oid(&view)
        .or_else(|| repo.refs().resolve("HEAD").ok())
        .ok_or_else(|| CliError::Msg("cannot submit stack: unborn HEAD".into()))?;
    let (_trunk_oid, specs) = collect_mutable_stack(&repo, &kstore, &opts.trunk, tip)?;
    if specs.is_empty() {
        return Err(CliError::Msg(format!(
            "no mutable commits above `{}` to submit",
            opts.trunk
        )));
    }

    // Fail-closed conflict fence before submitting stack PRs.
    let stack_oids: Vec<Oid> = specs
        .iter()
        .filter_map(|s| Oid::from_hex(&s.commit_oid).ok())
        .collect();
    kstore
        .push_fence_check(&stack_oids, false)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    let (provider, api_base, repo_slug, token) = resolve_forge_endpoint(&repo, &opts)?;

    // Push tracking branches `refs/heads/arks/stack/<short-uid>` via Smart HTTP when pushing to a Git remote.
    if !opts.no_push {
        if let Ok((_, remote_url)) = resolve_remote_url(&repo, opts.remote.as_deref()) {
            if remote_url.starts_with("http://") || remote_url.starts_with("https://") {
                let updates: Vec<PushUpdate> = specs
                    .iter()
                    .filter_map(|s| {
                        Oid::from_hex(&s.commit_oid).ok().map(|oid| PushUpdate {
                            refname: format!("refs/heads/{}", s.branch),
                            new_oid: oid,
                            expected_old: None,
                        })
                    })
                    .collect();
                if !updates.is_empty() {
                    let _ = push_http_report(&repo, &remote_url, &updates, &PushOptions::default());
                }
            }
        }
    }

    let outcome = submit_stack(
        provider,
        &api_base,
        &repo_slug,
        &opts.trunk,
        token.as_deref(),
        &specs,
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
                &item.change_uid[..8.min(item.change_uid.len())],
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

    let tip = current_wc_oid(&view)
        .or_else(|| repo.refs().resolve("HEAD").ok())
        .ok_or_else(|| CliError::Msg("cannot sync stack: unborn HEAD".into()))?;
    let (trunk_oid, specs) = collect_mutable_stack(&repo, &kstore, &opts.trunk, tip)?;
    let (provider, api_base, repo_slug, token) = resolve_forge_endpoint(&repo, &opts)?;

    let sync_out = sync_stack_with_forge(
        provider,
        &api_base,
        &repo_slug,
        &opts.trunk,
        token.as_deref(),
        &specs,
    )
    .map_err(CliError::Msg)?;

    // Restack remaining open commits onto latest trunk if bottom changes landed and trunk advanced.
    let mut restacked = 0usize;
    if !sync_out.merged_change_uids.is_empty() {
        if let Some(new_trunk_oid) = repo
            .refs()
            .resolve(&format!("refs/heads/{}", opts.trunk))
            .ok()
            .or(trunk_oid)
        {
            let resolvers = ResolverRegistry::default();
            let mut cur_new_base = new_trunk_oid;
            let mut prev_old_base = specs
                .iter()
                .rev()
                .find(|s| sync_out.merged_change_uids.contains(&s.change_uid))
                .and_then(|s| Oid::from_hex(&s.commit_oid).ok())
                .unwrap_or(new_trunk_oid);

            let mut new_tip_oid: Option<Oid> = None;
            for spec in &specs {
                if sync_out.merged_change_uids.contains(&spec.change_uid) {
                    continue;
                }
                if let Ok(old_oid) = Oid::from_hex(&spec.commit_oid) {
                    if let Ok((new_oid, new_env, _)) = kstore.rebase_commit_algebraic(
                        &mut repo,
                        &old_oid,
                        &prev_old_base,
                        &cur_new_base,
                        &default_actor(),
                        MutationCause::Restack,
                        SameChangePolicy::Accept,
                        &resolvers,
                        true,
                    ) {
                        view.visible_heads.remove(&spec.commit_oid);
                        view.visible_heads.insert(new_oid.to_hex());
                        view.change_index
                            .insert(new_env.change_uid.to_base32(), vec![new_oid.to_hex()]);
                        prev_old_base = old_oid;
                        cur_new_base = new_oid;
                        new_tip_oid = Some(new_oid);
                        restacked += 1;
                    }
                }
            }
            if let Some(nt) = new_tip_oid {
                let prev_oid = current_wc_oid(&view);
                let _ = materialize_commit_to_worktree(&repo, &nt, prev_oid.as_ref());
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
                let _ = kstore.journal().commit_op(
                    heads,
                    &view,
                    default_actor(),
                    default_workspace_id(),
                    vec!["arks".into(), "stack".into(), "sync".into()],
                    format!("stack sync: restacked {restacked} open commit(s)"),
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

fn cmd_stack_status(args: &[String]) -> CliResult<()> {
    let opts = parse_stack_opts(args);
    let (repo, _kstore, _) = open_kinetic_and_sync(false)?;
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
