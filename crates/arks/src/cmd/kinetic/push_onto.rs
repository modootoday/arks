//! `arks push --onto <branch>`: Server-side atomic in-memory `K-Merge` push-rebase.
//!
//! Strictly dispatched under `Personality::Arks` when `--onto` is supplied (`git push`
//! under `ARKS_PERSONALITY=git` remains 100% stock-Git compatible).
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.3.

use crate::cmd::kinetic::{
    colocated, default_actor, load_view_and_dag, open_kinetic_and_sync, resolve_single_rev,
};
use crate::error::{CliError, CliResult};
use arks_object::Commit;
use arks_oid::Oid;
use arks_remote::{
    Credential, CredentialSource, PushOntoClientRequest, build_pack_for_commits, credential_fill,
    encode_pack_b64, push_onto_http,
};
use arks_repo::Repository;
use std::path::PathBuf;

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
    if arks_remote::SshRemoteUrl::parse(chosen).is_ok()
        || arks_remote::LocalRemoteUrl::parse(chosen).is_ok()
        || arks_remote::GitDaemonUrl::parse(chosen).is_ok()
    {
        return Ok((None, chosen.to_string()));
    }
    Err(CliError::Msg(format!(
        "remote `{chosen}` not configured; pass a remote URL or configure `remote.{chosen}.url`"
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

fn auth_header_for_remote(
    repo: &Repository,
    remote_url: &str,
    token: Option<&str>,
) -> Option<String> {
    if let Some(explicit) = auth_header_from_token(token) {
        return Some(explicit);
    }
    if !(remote_url.starts_with("http://") || remote_url.starts_with("https://")) {
        return None;
    }
    let desc = Credential::parse_attributes(&format!("url={remote_url}\n"));
    if desc.has_userpass() {
        return desc.basic_authorization();
    }
    let mut extra: Vec<PathBuf> = vec![repo.common_dir().join("config")];
    if let Ok(p) = std::env::var("ARKS_CREDENTIAL_CONFIG")
        && !p.trim().is_empty()
    {
        extra.push(PathBuf::from(p));
    }
    let source = CredentialSource::discover(&extra);
    // Consult configured credential helpers / askpass without blocking on interactive TTY.
    if source.helpers.is_empty() && source.askpass.is_none() {
        return None;
    }
    credential_fill(desc, &source)
        .ok()
        .and_then(|filled| filled.basic_authorization())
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

fn qualify_target_ref(target: &str) -> String {
    if target.starts_with("refs/") {
        target.to_string()
    } else {
        format!("refs/heads/{target}")
    }
}

/// Advice appended to every "plain Git remote" refusal of `arks push --onto`.
///
/// `--fallback` belongs to `arks push --onto` alone: callers that reach this verb through
/// another one (`arks lane push --onto` passes the lane head as `-r <rev>`) do not accept
/// it. The advice therefore spells the complete command, with the caller's own target,
/// remote, and revision, instead of telling the user to pass a flag to the verb they ran.
fn plain_remote_advice(target: &str, remote_arg: Option<&str>, rev_arg: Option<&str>) -> String {
    let mut cmd = format!("arks push --onto {target}");
    if let Some(remote) = remote_arg {
        cmd.push(' ');
        cmd.push_str(remote);
    }
    if let Some(rev) = rev_arg {
        cmd.push_str(" -r ");
        cmd.push_str(rev);
    }
    cmd.push_str(" --fallback");
    format!(
        "use standard `arks push` (or `arks fetch && arks rebase && arks push --force-with-lease`), or run `{cmd}` to push that revision with a standard `arks push` (no server-side rebase)"
    )
}

fn run_standard_push_fallback(
    remote_name: Option<&str>,
    remote_url: &str,
    tip: &Oid,
    target_ref: &str,
    no_verify: bool,
) -> CliResult<()> {
    let mut push_args = Vec::new();
    if no_verify {
        push_args.push("--no-verify".to_string());
    }
    push_args.push(remote_name.unwrap_or(remote_url).to_string());
    push_args.push(format!("{}:{target_ref}", tip.to_hex()));
    crate::cmd::push::cmd_push(&push_args)
}

pub fn cmd_push_onto(args: &[String]) -> CliResult<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "Usage: arks push --onto <branch> [<remote-or-url>] [-r|--rev <expr>] [--base <rev>] [--actor <id>] [--token <tok>] [--allow-conflicts] [--fallback] [--no-verify] [--json]\n\
             \n\
             Server-side atomic in-memory push-rebase (K-Merge).\n\
             Requires Kinetic mode on the target arks forge/server; pass `--fallback` to fall back to standard `arks push` on plain Git servers."
        );
        return Ok(());
    }
    colocated::preflight_mutation("push --onto")?;

    let mut target_branch: Option<String> = None;
    let mut rev_arg: Option<String> = None;
    let mut base_arg: Option<String> = None;
    let mut actor_arg: Option<String> = None;
    let mut token_arg: Option<String> = None;
    let mut allow_conflicts = false;
    let mut fallback = false;
    let mut no_verify = false;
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
        } else if a == "--fallback" {
            fallback = true;
            i += 1;
        } else if a == "--no-verify" {
            no_verify = true;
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

    if allow_conflicts && !target.starts_with("refs/arks/fabric/") {
        return Err(CliError::Usage(format!(
            "`--allow-conflicts` is restricted to `refs/arks/fabric/*` draft refs and is refused on `{target}`"
        )));
    }

    // Validate remote push-rebase support BEFORE running any auto-snapshot or local
    // state mutation so failing against a plain Git remote leaves the checkout untouched.
    let pre_repo = crate::util::open_repo()?;
    let (pre_remote_name, pre_remote_url) =
        resolve_remote_url(&pre_repo, positional.first().map(String::as_str))?;
    let pre_is_http =
        pre_remote_url.starts_with("http://") || pre_remote_url.starts_with("https://");
    if !pre_is_http && !fallback {
        return Err(CliError::Msg(format!(
            "remote `{pre_remote_url}` is a plain Git (SSH/local/git://) remote without the `arks serve` `/api/v1/kinetic/push-onto` endpoint; {}",
            plain_remote_advice(
                &target,
                positional.first().map(String::as_str),
                rev_arg.as_deref()
            )
        )));
    }
    let _ = pre_remote_name;
    drop(pre_repo);

    // Only auto-snapshot working tree when pushing implicit working-copy `@`;
    // explicit `-r <rev>` (such as `arks lane push --onto`) pushes that revision cleanly.
    let (mut repo, kstore, _) = open_kinetic_and_sync(rev_arg.is_none())?;
    let (remote_name, remote_url) =
        resolve_remote_url(&repo, positional.first().map(String::as_str))?;
    let (_heads, view, dag) = load_view_and_dag(&repo, &kstore)?;

    let tip = if let Some(ref expr) = rev_arg {
        resolve_single_rev(expr, &repo, &kstore, &dag, &view)?
    } else if let Some(wc) = colocated::current_wc_oid_for_repo(&repo, &view) {
        wc
    } else {
        repo.refs()
            .resolve("HEAD")
            .map_err(|_| CliError::Msg("cannot resolve tip commit (unborn HEAD)".into()))?
    };

    let target_full_ref = qualify_target_ref(&target);
    let is_http_remote = remote_url.starts_with("http://") || remote_url.starts_with("https://");
    if !is_http_remote {
        if fallback {
            eprintln!(
                "notice: remote `{remote_url}` does not use HTTP push-rebase; falling back to standard `arks push`"
            );
            return run_standard_push_fallback(
                remote_name.as_deref(),
                &remote_url,
                &tip,
                &target_full_ref,
                no_verify,
            );
        }
        return Err(CliError::Msg(format!(
            "remote `{remote_url}` is a plain Git (SSH/local/git://) remote without the `arks serve` `/api/v1/kinetic/push-onto` endpoint; {}",
            plain_remote_advice(
                &target,
                positional.first().map(String::as_str),
                rev_arg.as_deref()
            )
        )));
    }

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

    // Client-side fail-closed conflict fence prior to hooks and network transfer.
    kstore
        .push_fence_check(&stack_oids, allow_conflicts)
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if !no_verify {
        let zero = "0".repeat(tip.to_hex().len());
        let remote_sha = old_base.map(|o| o.to_hex()).unwrap_or(zero);
        let stdin_line = format!("HEAD {} {target_full_ref} {remote_sha}\n", tip.to_hex());
        let hook_remote = remote_name.as_deref().unwrap_or(&remote_url);
        colocated::run_kinetic_hook(
            &repo,
            "pre-push",
            &[hook_remote, &remote_url],
            Some(stdin_line.as_bytes()),
        )?;
    }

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

    let auth = auth_header_for_remote(&repo, &remote_url, token_arg.as_deref());
    let (status, resp) = match push_onto_http(&remote_url, &req, auth.as_deref()) {
        Ok(res) => res,
        Err(e) => {
            let msg = e.to_string();
            let looks_like_plain_git = msg.contains("HTTP 404")
                || msg.contains("HTTP 405")
                || msg.contains("HTTP 501")
                || msg.contains("decode push-onto response");
            if looks_like_plain_git {
                if fallback {
                    eprintln!(
                        "notice: remote `{remote_url}` does not expose `arks serve` push-rebase; falling back to standard `arks push`"
                    );
                    return run_standard_push_fallback(
                        remote_name.as_deref(),
                        &remote_url,
                        &tip,
                        &target_full_ref,
                        true,
                    );
                }
                return Err(CliError::Msg(format!(
                    "remote `{remote_url}` appears to be a plain Git server that does not support `arks serve` push-rebase ({msg}); {}",
                    plain_remote_advice(
                        &target,
                        positional.first().map(String::as_str),
                        rev_arg.as_deref()
                    )
                )));
            }
            return Err(CliError::Msg(msg));
        }
    };

    if matches!(status, 404 | 405 | 501) {
        if fallback {
            eprintln!(
                "notice: remote `{remote_url}` returned HTTP {status} for push-rebase; falling back to standard `arks push`"
            );
            return run_standard_push_fallback(
                remote_name.as_deref(),
                &remote_url,
                &tip,
                &target_full_ref,
                true,
            );
        }
        return Err(CliError::Msg(format!(
            "remote `{remote_url}` appears to be a plain Git server without `arks serve` push-rebase (HTTP {status}); {}",
            plain_remote_advice(
                &target,
                positional.first().map(String::as_str),
                rev_arg.as_deref()
            )
        )));
    }

    if status == 200 && resp.ok {
        if let Some(new_tip_hex) = resp.new_tip.as_deref()
            && let Ok(new_oid) = Oid::from_hex(new_tip_hex)
        {
            if repo.get_object(&new_oid).is_err() {
                if let Some(rn) = remote_name.as_deref() {
                    let _ = arks_remote::fetch_http_with(
                        &mut repo,
                        &remote_url,
                        rn,
                        &arks_remote::FetchOptions::default(),
                    );
                } else {
                    let fetch_opts = arks_remote::FetchOptions {
                        want_oids: Some(vec![new_oid]),
                        ..Default::default()
                    };
                    let _ =
                        arks_remote::fetch_http_with(&mut repo, &remote_url, "origin", &fetch_opts);
                }
            }
            if let Some(rn) = remote_name.as_deref()
                && repo.get_object(&new_oid).is_ok()
            {
                let short_target = target.strip_prefix("refs/heads/").unwrap_or(&target);
                let _ = colocated::cas_update_ref(
                    &mut repo,
                    &format!("refs/remotes/{rn}/{short_target}"),
                    &new_oid,
                );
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
        return Err(CliError::silent(1));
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
