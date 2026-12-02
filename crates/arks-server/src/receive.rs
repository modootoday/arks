//! receive-pack service (push path).
//!
//! Claimed caps: `report-status`, `report-status-v2` (classic ok/ng + FS2
//! proc-receive option rewrite when diverted), `delete-refs`,
//! `push-options` (O4; forward to hooks), `proc-receive` (FS2 when hook
//! present), `agent`.
//! Cite: <https://git-scm.com/docs/gitprotocol-capabilities>,
//! <https://git-scm.com/docs/git-receive-pack> (quarantine environment).

use crate::advertise::{encode_http_advertisement, encode_pack_advertisement};
use crate::error::ServerError;
use crate::hooks::{
    HookEnv, HookGate, ProcReceiveCmd, proc_receive_hook_present, proc_receive_ref_prefixes,
    ref_matches_proc_receive, run_post_receive, run_post_update, run_pre_receive, run_proc_receive,
    run_update,
};
use crate::push_policy::{PushPolicy, Pusher, RefUpdate, installed_push_policy, verdicts};
use arks_oid::Oid;
use arks_pack::DecodedPack;
use arks_protocol::{Packet, decode_packet, decode_text_line, encode_packet};
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::{FilesystemGitStore, ObjectStore};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

type RefsAndCaps = (Vec<(String, Oid)>, Vec<String>);

fn receive_refs_and_caps(repo: &Repository) -> Result<RefsAndCaps, ServerError> {
    let mut refs = repo
        .refs()
        .list_refs("refs/")
        .map_err(|e| ServerError::Msg(e.to_string()))?;
    refs.retain(|(name, _)| !crate::advertise::is_internal_arks_ref(name));
    refs.sort_by(|a, b| a.0.cmp(&b.0));
    if let Ok(oid) = repo.refs().resolve("HEAD") {
        let head_points_internal = matches!(
            repo.head_target(),
            Ok(RefTarget::Symbolic(ref sym)) if crate::advertise::is_internal_arks_ref(sym)
        );
        if !head_points_internal && !refs.iter().any(|(n, _)| n == "HEAD") {
            refs.insert(0, ("HEAD".into(), oid));
        }
    } else if let Ok(RefTarget::Direct(oid)) = repo.head_target() {
        refs.insert(0, ("HEAD".into(), oid));
    }
    // Advertise only real caps. FS2: advertise `proc-receive` when hook present.
    // Cite: https://git-scm.com/docs/gitprotocol-capabilities
    let mut caps = vec![
        "report-status".into(),
        "report-status-v2".into(),
        "delete-refs".into(),
        "push-options".into(),
        "agent=arks/0.0.0".into(),
    ];
    if proc_receive_hook_present(repo.git_dir()) {
        caps.insert(caps.len() - 1, "proc-receive".into());
    }
    Ok((refs, caps))
}

/// Smart-HTTP receive-pack advertisement.
pub fn receive_advertisement(repo: &Repository) -> Result<Vec<u8>, ServerError> {
    let (refs, caps) = receive_refs_and_caps(repo)?;
    encode_http_advertisement("git-receive-pack", &caps, &refs)
}

/// Pack-protocol duplex receive-pack advertisement (SSH / stdio).
pub fn receive_pack_advertisement(repo: &Repository) -> Result<Vec<u8>, ServerError> {
    let (refs, caps) = receive_refs_and_caps(repo)?;
    encode_pack_advertisement(&caps, &refs)
}

/// receive-pack with the installed push policy and a local pusher.
pub fn receive_pack(repo: &mut Repository, body: &[u8]) -> Result<Vec<u8>, ServerError> {
    receive_pack_as(repo, body, &Pusher::local())
}

/// receive-pack with the installed push policy ([`crate::install_push_policy`]).
pub fn receive_pack_as(
    repo: &mut Repository,
    body: &[u8],
    pusher: &Pusher,
) -> Result<Vec<u8>, ServerError> {
    let policy = installed_push_policy();
    receive_pack_with(repo, body, pusher, policy.as_deref())
}

/// receive-pack gated by an explicit push policy: each refused ref is reported
/// `ng <ref> <reason>` and left unchanged; other refs proceed.
pub fn receive_pack_with(
    repo: &mut Repository,
    body: &[u8],
    pusher: &Pusher,
    policy: Option<&dyn PushPolicy>,
) -> Result<Vec<u8>, ServerError> {
    let (commands, push_options, pack) = split_commands(body)?;

    // Fail closed on corrupted or archived ForgeStore before touching objects/refs.
    let store_check = crate::web_ui::store::ForgeStore::load_shared(repo.common_dir());
    if store_check.corrupt {
        let declined: Vec<(String, Result<(), String>)> = commands
            .iter()
            .map(|cmd| {
                (
                    cmd.name.clone(),
                    Err("forge store is corrupted; refusing push (fail-closed)".into()),
                )
            })
            .collect();
        return encode_report_status_owned("ok", &declined);
    }
    if store_check.archived {
        let declined: Vec<(String, Result<(), String>)> = commands
            .iter()
            .map(|cmd| {
                (
                    cmd.name.clone(),
                    Err("repository is archived (read-only)".into()),
                )
            })
            .collect();
        return encode_report_status_owned("ok", &declined);
    }

    let quarantine = Quarantine::create(repo.git_dir())?;
    let hook_env = HookEnv {
        quarantine_path: Some(quarantine.path.clone()),
        push_options,
    };

    if !pack.is_empty() {
        if !pack.starts_with(b"PACK") {
            quarantine.discard();
            return encode_report_status("unpack unpacker error", &[]);
        }
        let decoded =
            match DecodedPack::decode_with_external_base(&pack, repo.object_format(), |base_oid| {
                repo.get_object(base_oid).ok()
            }) {
                Ok(d) => d,
                Err(e) => {
                    quarantine.discard();
                    return encode_report_status(&format!("unpack {e}"), &[]);
                }
            };
        let mut qstore = FilesystemGitStore::new(&quarantine.path)
            .map_err(|e| ServerError::Msg(e.to_string()))?;
        for object in decoded.objects {
            qstore
                .put(repo.object_format(), &object.object)
                .map_err(|e| ServerError::Msg(e.to_string()))?;
        }
    }

    // Serialize ref verification and mutation across stock `git push`, `arks push --onto`,
    // Headless API, and Web UI via the shared `RefUpdateGate` repository lock.
    let gate_lock =
        crate::ref_gate::acquire_repo_ref_lock(repo.common_dir()).map_err(ServerError::Msg)?;

    // Reload ForgeStore under the ref gate lock so concurrent archive/corrupt transitions
    // or branch protection updates cannot race past the pre-lock check.
    let store_check = crate::web_ui::store::ForgeStore::load_shared(repo.common_dir());
    if store_check.corrupt {
        quarantine.discard();
        let declined: Vec<(String, Result<(), String>)> = commands
            .iter()
            .map(|cmd| {
                (
                    cmd.name.clone(),
                    Err("forge store is corrupted; refusing push (fail-closed)".into()),
                )
            })
            .collect();
        return encode_report_status_owned("ok", &declined);
    }
    if store_check.archived {
        quarantine.discard();
        let declined: Vec<(String, Result<(), String>)> = commands
            .iter()
            .map(|cmd| {
                (
                    cmd.name.clone(),
                    Err("repository is archived (read-only)".into()),
                )
            })
            .collect();
        return encode_report_status_owned("ok", &declined);
    }

    // Honor list: pre-receive once after unpack, before any ref update.
    // Cite: https://git-scm.com/docs/githooks , https://git-scm.com/docs/git-receive-pack
    let pre_stdin = hook_stdin_lines(&commands);
    if run_pre_receive(repo.git_dir(), &pre_stdin, &hook_env)? == HookGate::Decline {
        quarantine.discard();
        let declined: Vec<(String, Result<(), String>)> = commands
            .iter()
            .map(|cmd| (cmd.name.clone(), Err("pre-receive hook declined".into())))
            .collect();
        return encode_report_status_owned("ok", &declined);
    }

    // Migrate quarantined objects into the main store only after pre-receive.
    quarantine.migrate_into(repo).map_err(ServerError::Msg)?;

    let prefixes = proc_receive_ref_prefixes(repo.git_dir());
    let use_proc = proc_receive_hook_present(repo.git_dir()) && !prefixes.is_empty();

    // Push policy (forge rulesets): decided per ref after unpack, before any ref moves.
    let updates: Vec<RefUpdate> = commands
        .iter()
        .map(|c| RefUpdate {
            name: c.name.clone(),
            old: c.old,
            new: c.new,
        })
        .collect();
    let refused = verdicts(policy, repo, pusher, &updates);

    let mut results: Vec<(String, Result<(), String>)> = Vec::new();
    let mut success_cmds: Vec<ReceiveCommand> = Vec::new();
    let mut applied_side_effects: Vec<(String, Option<Oid>, Option<Oid>)> = Vec::new();
    let mut diverted: Vec<ReceiveCommand> = Vec::new();
    let mut ordinary: Vec<&ReceiveCommand> = Vec::new();
    for (cmd, refusal) in commands.iter().zip(refused) {
        if crate::advertise::is_internal_arks_ref(&cmd.name) {
            results.push((
                cmd.name.clone(),
                Err(format!(
                    "ref '{}' is reserved for internal arks metadata",
                    cmd.name
                )),
            ));
            continue;
        }
        if let Some(reason) = refusal {
            results.push((cmd.name.clone(), Err(reason)));
            continue;
        }
        if use_proc && ref_matches_proc_receive(&cmd.name, &prefixes) {
            diverted.push(cmd.clone());
        } else {
            ordinary.push(cmd);
        }
    }

    for cmd in ordinary {
        let old = repo.refs().resolve(&cmd.name).ok();
        // Expect old matches when peer sent non-zero old (fast-forward check deferred:
        // accept if old is None or matches cmd.old, else refuse).
        if !cmd.old.as_bytes().iter().all(|b| *b == 0) {
            match old {
                Some(oid) if oid != cmd.old => {
                    results.push((cmd.name.clone(), Err("non-fast-forward".into())));
                    continue;
                }
                None => {
                    results.push((cmd.name.clone(), Err("old oid mismatch".into())));
                    continue;
                }
                _ => {}
            }
        }
        let target_new = if is_delete(cmd) { None } else { Some(cmd.new) };
        let should_update_worktree = match crate::ref_gate::check_non_bare_deny_current_branch(
            repo,
            &cmd.name,
            target_new.as_ref(),
        ) {
            Ok(v) => v,
            Err(rej) => {
                results.push((cmd.name.clone(), Err(rej.message().to_string())));
                continue;
            }
        };
        let old_hex = cmd.old.to_hex();
        let new_hex = cmd.new.to_hex();
        if run_update(repo.git_dir(), &cmd.name, &old_hex, &new_hex, &hook_env)?
            == HookGate::Decline
        {
            results.push((cmd.name.clone(), Err("hook declined".into())));
            continue;
        }
        if let Err(reason) =
            check_branch_protection_rules(repo, &store_check, &cmd.name, old, target_new)
        {
            results.push((cmd.name.clone(), Err(reason)));
            continue;
        }
        if let Err(reason) = check_push_secret_scan(repo, pusher, &cmd.name, old, target_new) {
            results.push((cmd.name.clone(), Err(reason)));
            continue;
        }
        if is_delete(cmd) {
            match repo.refs_mut().delete(&cmd.name, old.as_ref()) {
                Ok(()) => {
                    results.push((cmd.name.clone(), Ok(())));
                    success_cmds.push(cmd.clone());
                    applied_side_effects.push((cmd.name.clone(), old, None));
                }
                Err(e) => results.push((cmd.name.clone(), Err(e.to_string()))),
            }
            continue;
        }
        match repo.refs_mut().update(&cmd.name, &cmd.new, old.as_ref()) {
            Ok(()) => {
                if should_update_worktree
                    && let Err(rej) = crate::ref_gate::sync_worktree_for_update_instead(
                        repo,
                        old.as_ref(),
                        &cmd.new,
                    )
                {
                    if let Some(prev) = old.as_ref() {
                        let _ = repo.refs_mut().update(&cmd.name, prev, Some(&cmd.new));
                    } else {
                        let _ = repo.refs_mut().delete(&cmd.name, Some(&cmd.new));
                    }
                    results.push((cmd.name.clone(), Err(rej.message().to_string())));
                    continue;
                }
                results.push((cmd.name.clone(), Ok(())));
                success_cmds.push(cmd.clone());
                applied_side_effects.push((cmd.name.clone(), old, Some(cmd.new)));
            }
            Err(e) => results.push((cmd.name.clone(), Err(e.to_string()))),
        }
    }

    if !diverted.is_empty() {
        // FS8 / HOOK-008 closest: refuse concurrent proc-receive under lock.
        let pr_lock = repo.git_dir().join("hooks").join("proc-receive.lock");
        if pr_lock.is_file() {
            return Err(ServerError::Msg(format!(
                "{} (HOOK-008 — concurrent proc-receive refuse; serialize push-options/proc-receive; lease ≠ skip)",
                pr_lock.display()
            )));
        }
        let _ = fs::write(&pr_lock, b"arks-proc-receive\n");
        let pr_cmds: Vec<ProcReceiveCmd> = diverted
            .iter()
            .map(|c| ProcReceiveCmd {
                old_hex: c.old.to_hex(),
                new_hex: c.new.to_hex(),
                name: c.name.clone(),
            })
            .collect();
        let pr_results = match run_proc_receive(repo.git_dir(), &pr_cmds, &hook_env) {
            Ok(r) => {
                let _ = fs::remove_file(&pr_lock);
                r
            }
            Err(e) => {
                let _ = fs::remove_file(&pr_lock);
                return Err(e);
            }
        };
        for pr in pr_results {
            if !pr.ok {
                results.push((
                    pr.name,
                    Err(pr.error.unwrap_or_else(|| "proc-receive declined".into())),
                ));
                continue;
            }
            // Apply rewrite if hook provided option refname / new-oid; else
            // treat ok as "hook handled ref" without receive-pack updating the
            // original name (stock git behavior for successful proc-receive).
            let target_name = pr.rewrite_ref.clone().unwrap_or_else(|| pr.name.clone());
            if !arks_refs::is_valid_refname(&target_name) {
                results.push((pr.name, Err(format!("invalid ref name '{target_name}'"))));
                continue;
            }
            if crate::advertise::is_internal_arks_ref(&target_name) {
                results.push((
                    pr.name,
                    Err(format!(
                        "ref '{target_name}' is reserved for internal arks metadata"
                    )),
                ));
                continue;
            }
            let new_oid = if let Some(hex) = &pr.rewrite_new {
                Oid::from_hex(hex).map_err(|e| ServerError::Msg(e.to_string()))?
            } else {
                diverted
                    .iter()
                    .find(|c| c.name == pr.name)
                    .map(|c| c.new)
                    .ok_or_else(|| ServerError::Msg("proc-receive missing cmd".into()))?
            };
            let live_old = repo.refs().resolve(&target_name).ok();
            let old_hint = if let Some(hex) = &pr.rewrite_old {
                Some(Oid::from_hex(hex).map_err(|e| ServerError::Msg(e.to_string()))?)
            } else {
                live_old
            };
            let is_del = new_oid.as_bytes().iter().all(|b| *b == 0);
            let target_new = if is_del { None } else { Some(new_oid) };
            if pr.rewrite_ref.is_some() && policy.is_some() {
                let target_upd = RefUpdate {
                    name: target_name.clone(),
                    old: live_old.unwrap_or_else(zero_oid),
                    new: new_oid,
                };
                if let Some(Some(reason)) = verdicts(policy, repo, pusher, &[target_upd])
                    .into_iter()
                    .next()
                {
                    results.push((pr.name, Err(reason)));
                    continue;
                }
            }
            if let Err(reason) = check_branch_protection_rules(
                repo,
                &store_check,
                &target_name,
                live_old,
                target_new,
            ) {
                results.push((pr.name, Err(reason)));
                continue;
            }
            if let Err(reason) =
                check_push_secret_scan(repo, pusher, &target_name, live_old, target_new)
            {
                results.push((pr.name, Err(reason)));
                continue;
            }
            let should_update_worktree = match crate::ref_gate::check_non_bare_deny_current_branch(
                repo,
                &target_name,
                target_new.as_ref(),
            ) {
                Ok(v) => v,
                Err(rej) => {
                    results.push((pr.name, Err(rej.message().to_string())));
                    continue;
                }
            };
            if is_del {
                match repo.refs_mut().delete(&target_name, old_hint.as_ref()) {
                    Ok(()) => {
                        results.push((pr.name, Ok(())));
                        applied_side_effects.push((target_name.clone(), old_hint, None));
                        success_cmds.push(ReceiveCommand {
                            old: old_hint.unwrap_or_else(zero_oid),
                            new: new_oid,
                            name: target_name,
                        });
                    }
                    Err(e) => results.push((pr.name, Err(e.to_string()))),
                }
            } else {
                match repo
                    .refs_mut()
                    .update(&target_name, &new_oid, old_hint.as_ref())
                {
                    Ok(()) => {
                        if should_update_worktree
                            && let Err(rej) = crate::ref_gate::sync_worktree_for_update_instead(
                                repo,
                                live_old.as_ref(),
                                &new_oid,
                            )
                        {
                            if let Some(prev) = live_old.as_ref() {
                                let _ = repo.refs_mut().update(&target_name, prev, Some(&new_oid));
                            } else {
                                let _ = repo.refs_mut().delete(&target_name, Some(&new_oid));
                            }
                            results.push((pr.name, Err(rej.message().to_string())));
                            continue;
                        }
                        results.push((pr.name, Ok(())));
                        applied_side_effects.push((target_name.clone(), old_hint, Some(new_oid)));
                        success_cmds.push(ReceiveCommand {
                            old: old_hint.unwrap_or_else(zero_oid),
                            new: new_oid,
                            name: target_name,
                        });
                    }
                    Err(e) => results.push((pr.name, Err(e.to_string()))),
                }
            }
        }
    }

    if !success_cmds.is_empty() {
        let post_stdin = hook_stdin_lines_refs(success_cmds.iter());
        run_post_receive(repo.git_dir(), &post_stdin, &hook_env);
        let names: Vec<&str> = success_cmds.iter().map(|c| c.name.as_str()).collect();
        run_post_update(repo.git_dir(), &names, &hook_env);
        crate::ref_gate::post_receive_locked_effects(repo, &applied_side_effects, true);
    }

    drop(gate_lock);

    if !success_cmds.is_empty() {
        crate::ref_gate::post_receive_external_effects(repo, &applied_side_effects, true);
    }

    encode_report_status_owned("ok", &results)
}

fn check_branch_protection_rules(
    repo: &Repository,
    store: &crate::web_ui::store::ForgeStore,
    refname: &str,
    old: Option<Oid>,
    new_oid: Option<Oid>,
) -> Result<(), String> {
    let Some(branch) = refname.strip_prefix("refs/heads/") else {
        return Ok(());
    };
    match new_oid {
        None => {
            if crate::web_ui::is_branch_delete_protected(repo, branch) {
                return Err("branch deletion blocked by branch protection rule".into());
            }
        }
        Some(new_target) => {
            if let Some(old_oid) = old
                && old_oid != new_target
                && crate::web_ui::is_force_push_blocked(repo.common_dir(), branch)
                && !is_commit_ancestor(repo, old_oid, new_target)
            {
                return Err("force push blocked by branch protection rule".into());
            }
            if store.branch_rules.iter().any(|r| {
                r.require_attestation && crate::ref_gate::branch_rule_matches(&r.pattern, branch)
            }) && !crate::ref_gate::has_valid_passing_attestation(repo, &new_target)
            {
                return Err(format!(
                    "branch '{branch}' requires a valid passing verification attestation"
                ));
            }
            for r in store.branch_rules.iter().filter(|r| {
                r.require_signed_attestation
                    && crate::ref_gate::branch_rule_matches(&r.pattern, branch)
            }) {
                if !crate::ref_gate::has_valid_signed_dsse_attestation(
                    repo,
                    &new_target,
                    &r.trusted_attestation_keys,
                ) {
                    return Err(format!(
                        "branch '{branch}' requires a cryptographically signed DSSE/SLSA verification attestation for commit {}",
                        new_target.to_hex()
                    ));
                }
            }
        }
    }
    Ok(())
}

/// Quarantine object dir under `$GIT_DIR/objects` (git-receive-pack).
struct Quarantine {
    path: PathBuf,
}

impl Quarantine {
    fn create(git_dir: &Path) -> Result<Self, ServerError> {
        let objects = git_dir.join("objects");
        fs::create_dir_all(&objects)?;
        let nanos = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let path = objects.join(format!("incoming-{nanos}-{}", std::process::id()));
        fs::create_dir_all(&path)?;
        Ok(Self { path })
    }

    fn discard(self) {
        let _ = fs::remove_dir_all(&self.path);
    }

    fn migrate_into(self, repo: &mut Repository) -> Result<(), String> {
        // Walk quarantine loose objects and put into the main store.
        let Ok(entries) = fs::read_dir(&self.path) else {
            let _ = fs::remove_dir_all(&self.path);
            return Ok(());
        };
        for entry in entries.flatten() {
            let name = entry.file_name();
            let name = name.to_string_lossy();
            if name.len() != 2 {
                continue;
            }
            let fanout = entry.path();
            let Ok(objs) = fs::read_dir(&fanout) else {
                continue;
            };
            for obj in objs.flatten() {
                let fname = obj.file_name();
                let rest = fname.to_string_lossy();
                let hex = format!("{name}{rest}");
                let Ok(oid) = Oid::from_hex(&hex) else {
                    continue;
                };
                // Read via a store rooted at quarantine so packed/overlay stays honest.
                let qstore = FilesystemGitStore::open(&self.path);
                match qstore.get(&oid) {
                    Ok(raw) => {
                        let format = repo.object_format();
                        repo.store_mut()
                            .put(format, &raw)
                            .map_err(|e| e.to_string())?;
                    }
                    Err(_) => continue,
                }
            }
        }
        let _ = fs::remove_dir_all(&self.path);
        Ok(())
    }
}

fn is_delete(cmd: &ReceiveCommand) -> bool {
    cmd.new.as_bytes().iter().all(|b| *b == 0)
}

fn zero_oid() -> Oid {
    Oid::from_hex("0000000000000000000000000000000000000000").expect("zero oid")
}

fn hook_stdin_lines(commands: &[ReceiveCommand]) -> Vec<u8> {
    hook_stdin_lines_refs(commands.iter())
}

fn hook_stdin_lines_refs<'a, I>(commands: I) -> Vec<u8>
where
    I: IntoIterator<Item = &'a ReceiveCommand>,
{
    let mut out = Vec::new();
    for cmd in commands {
        out.extend(format!("{} {} {}\n", cmd.old.to_hex(), cmd.new.to_hex(), cmd.name).as_bytes());
    }
    out
}

#[derive(Debug, Clone)]
struct ReceiveCommand {
    old: Oid,
    new: Oid,
    name: String,
}

type SplitCommands = (Vec<ReceiveCommand>, Vec<String>, Vec<u8>);

fn split_commands(body: &[u8]) -> Result<SplitCommands, ServerError> {
    let mut offset = 0;
    let mut commands = Vec::new();
    let mut saw_push_options_cap = false;
    while offset < body.len() {
        let (packet, n) =
            decode_packet(&body[offset..]).map_err(|e| ServerError::Protocol(e.to_string()))?;
        offset += n;
        match packet {
            Packet::Flush => break,
            Packet::Data(payload) => {
                let owned = if let Some(nul) = payload.iter().position(|b| *b == 0) {
                    let text = std::str::from_utf8(&payload[..nul])
                        .map_err(|_| ServerError::Protocol("command not utf-8".into()))?
                        .to_string();
                    let caps = std::str::from_utf8(&payload[nul + 1..]).unwrap_or("");
                    if caps.split_whitespace().any(|c| c == "push-options") {
                        saw_push_options_cap = true;
                    }
                    text
                } else {
                    decode_text_line(&payload).map_err(|e| ServerError::Protocol(e.to_string()))?
                };
                let text = owned.trim_end_matches('\n');
                let mut parts = text.splitn(3, ' ');
                let old_hex = parts
                    .next()
                    .ok_or_else(|| ServerError::Protocol("bad command".into()))?;
                let new_hex = parts
                    .next()
                    .ok_or_else(|| ServerError::Protocol("bad command".into()))?;
                let name = parts
                    .next()
                    .ok_or_else(|| ServerError::Protocol("bad command".into()))?;
                // Capability list may trail the first command after a NUL already handled;
                // also accept space-separated caps after the refname on some peers.
                if name.contains("push-options") || text.contains(" push-options") {
                    saw_push_options_cap = true;
                }
                let refname = name.split('\0').next().unwrap_or(name).to_string();
                commands.push(ReceiveCommand {
                    old: Oid::from_hex(old_hex)
                        .map_err(|e| ServerError::Protocol(e.to_string()))?,
                    new: Oid::from_hex(new_hex)
                        .map_err(|e| ServerError::Protocol(e.to_string()))?,
                    name: refname,
                });
            }
            _ => {}
        }
    }
    let mut push_options = Vec::new();
    if saw_push_options_cap {
        while offset < body.len() {
            if body[offset..].starts_with(b"PACK") {
                break;
            }
            let (packet, n) =
                decode_packet(&body[offset..]).map_err(|e| ServerError::Protocol(e.to_string()))?;
            offset += n;
            match packet {
                Packet::Flush => break,
                Packet::Data(payload) => {
                    let line = decode_text_line(&payload)
                        .map_err(|e| ServerError::Protocol(e.to_string()))?;
                    let line = line.trim_end_matches('\n');
                    if let Some(rest) = line.strip_prefix("push-option ") {
                        push_options.push(rest.to_string());
                    } else if line == "push-option" {
                        push_options.push(String::new());
                    } else {
                        return Err(ServerError::Protocol(format!(
                            "expected push-option line, got {line}"
                        )));
                    }
                }
                _ => {}
            }
        }
    }
    Ok((commands, push_options, body[offset..].to_vec()))
}

fn encode_report_status_owned(
    unpack: &str,
    refs: &[(String, Result<(), String>)],
) -> Result<Vec<u8>, ServerError> {
    let borrowed: Vec<(&str, Result<(), &str>)> = refs
        .iter()
        .map(|(n, r)| {
            (
                n.as_str(),
                match r {
                    Ok(()) => Ok(()),
                    Err(e) => Err(e.as_str()),
                },
            )
        })
        .collect();
    encode_report_status(unpack, &borrowed)
}

fn encode_report_status(
    unpack: &str,
    refs: &[(&str, Result<(), &str>)],
) -> Result<Vec<u8>, ServerError> {
    // Classic unpack/ok/ng lines are valid report-status and report-status-v2
    // when no proc-receive rewrite options are needed.
    let mut out = Vec::new();
    out.extend(text_pkt(&format!("unpack {unpack}"))?);
    for (name, result) in refs {
        match result {
            Ok(()) => out.extend(text_pkt(&format!("ok {name}"))?),
            Err(err) => out.extend(text_pkt(&format!("ng {name} {err}"))?),
        }
    }
    out.extend(encode_packet(&Packet::Flush).map_err(|e| ServerError::Protocol(e.to_string()))?);
    Ok(out)
}

fn text_pkt(text: &str) -> Result<Vec<u8>, ServerError> {
    let mut payload = text.as_bytes().to_vec();
    if !payload.ends_with(b"\n") {
        payload.push(b'\n');
    }
    encode_packet(&Packet::Data(payload)).map_err(|e| ServerError::Protocol(e.to_string()))
}

fn is_commit_ancestor(repo: &Repository, ancestor: Oid, descendant: Oid) -> bool {
    if ancestor == descendant {
        return true;
    }
    let mut queue = std::collections::VecDeque::new();
    let mut visited = std::collections::HashSet::new();
    queue.push_back(descendant);
    visited.insert(descendant);
    let mut steps = 0usize;
    while let Some(cur) = queue.pop_front() {
        steps += 1;
        if steps > 4096 {
            break;
        }
        let Ok(obj) = repo.get_object(&cur) else {
            continue;
        };
        if obj.kind != arks_object::ObjectKind::Commit {
            continue;
        }
        let Ok(commit) = arks_object::Commit::decode(&obj.payload) else {
            continue;
        };
        for parent in commit.parents {
            if parent == ancestor {
                return true;
            }
            if visited.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    false
}

const MAX_PUSH_SECRET_FINDINGS: usize = 64;

fn secret_scan_enabled_for_receive(repo: &Repository) -> bool {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    if let Some(enabled) = cfg.get_bool("arks.secretScan") {
        return enabled;
    }
    true
}

fn peel_to_commit_oid(repo: &Repository, mut oid: Oid) -> Option<Oid> {
    for _ in 0..8 {
        let raw = repo.get_object(&oid).ok()?;
        match raw.kind {
            arks_object::ObjectKind::Commit => return Some(oid),
            arks_object::ObjectKind::Tag => {
                let text = std::str::from_utf8(&raw.payload).ok()?;
                let first = text.lines().next()?;
                let hex = first.strip_prefix("object ")?;
                oid = Oid::from_hex(hex.trim()).ok()?;
            }
            _ => return None,
        }
    }
    None
}

fn check_push_secret_scan(
    repo: &Repository,
    pusher: &Pusher,
    refname: &str,
    old: Option<Oid>,
    new_oid: Option<Oid>,
) -> Result<(), String> {
    let bypass = arks_object::secret_scan::SecretScanPolicy::bypass_reason_from_env();
    check_push_secret_scan_with_bypass(repo, pusher, refname, old, new_oid, bypass.as_deref())
}

fn check_push_secret_scan_with_bypass(
    repo: &Repository,
    pusher: &Pusher,
    refname: &str,
    old: Option<Oid>,
    new_oid: Option<Oid>,
    bypass_reason: Option<&str>,
) -> Result<(), String> {
    let Some(target) = new_oid else {
        return Ok(());
    };
    if !secret_scan_enabled_for_receive(repo) {
        return Ok(());
    }
    let Some(new_commit) = peel_to_commit_oid(repo, target) else {
        return Ok(());
    };
    let Ok(new_map) = arks_repo::commit_tree_map(repo, &new_commit) else {
        return Ok(());
    };
    let old_map = old
        .and_then(|o| peel_to_commit_oid(repo, o))
        .and_then(|c| arks_repo::commit_tree_map(repo, &c).ok())
        .unwrap_or_default();

    let mut policy =
        arks_object::secret_scan::SecretScanPolicy::load_for_repo(repo.common_dir(), None);
    if let Some(allow_oid) = new_map.get(arks_object::secret_scan::ALLOWLIST_FILENAME)
        && let Ok(raw) = repo.get_object(allow_oid)
        && raw.kind == arks_object::ObjectKind::Blob
        && let Ok(text) = std::str::from_utf8(&raw.payload)
    {
        policy.load_allowlist_text(text);
    }

    let mut changed: Vec<(&str, Oid)> = new_map
        .iter()
        .filter(|(path, oid)| old_map.get(*path) != Some(*oid))
        .map(|(path, oid)| (path.as_str(), *oid))
        .collect();
    changed.sort_by(|a, b| a.0.cmp(b.0));

    let mut findings = Vec::new();
    for (path, blob_oid) in changed {
        if findings.len() >= MAX_PUSH_SECRET_FINDINGS {
            break;
        }
        let Ok(raw) = repo.get_object(&blob_oid) else {
            continue;
        };
        if raw.kind != arks_object::ObjectKind::Blob {
            continue;
        }
        let mut cursor = std::io::Cursor::new(&raw.payload);
        if let Ok(mut blob_findings) =
            arks_object::secret_scan::scan_reader(&mut cursor, path, &policy)
        {
            let remaining = MAX_PUSH_SECRET_FINDINGS.saturating_sub(findings.len());
            blob_findings.truncate(remaining);
            findings.extend(blob_findings);
        }
    }

    if findings.is_empty() {
        return Ok(());
    }

    let actor = pusher.verified_user.as_deref().unwrap_or(pusher.transport);
    if let Some(reason) =
        arks_object::secret_scan::SecretScanPolicy::parse_bypass_reason(bypass_reason)
    {
        crate::web_ui::admin_2fa::record_audit(
            repo.common_dir(),
            actor,
            "security.secret_scan.bypassed",
            &format!("ref={refname} findings={} reason={reason}", findings.len()),
        );
        return Ok(());
    }

    let rules: Vec<&str> = findings.iter().map(|f| f.rule_id.as_str()).collect();
    crate::web_ui::admin_2fa::record_audit(
        repo.common_dir(),
        actor,
        "security.secret_scan.blocked",
        &format!(
            "ref={refname} findings={} rules={}",
            findings.len(),
            rules.join(",")
        ),
    );
    Err(format!(
        "push protection blocked secret leak:\n{}",
        arks_object::secret_scan::format_remediation_message(&findings)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::web_ui::allow_loopback_webhooks_for_repo;
    use crate::web_ui::store::{ForgeStore, WebhookRecord};
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use tempfile::TempDir;

    fn make_commit(
        repo: &mut Repository,
        parents: Vec<Oid>,
        files: &[(&str, &[u8])],
        msg: &str,
    ) -> Oid {
        let fmt = repo.object_format();
        let mut entries = Vec::new();
        for (name, content) in files {
            let blob_oid = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, content.to_vec()))
                .unwrap();
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: (*name).to_string(),
                oid: blob_oid,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let tree_oid = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Tree, Tree { entries }.encode().unwrap()),
            )
            .unwrap();
        let sig = Signature {
            name: "test".into(),
            email: "test@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let commit = Commit {
            tree: tree_oid,
            parents,
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: msg.into(),
        };
        repo.store_mut()
            .put(
                fmt,
                &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
            )
            .unwrap()
    }

    fn init_bare(root: &Path) -> (Repository, Oid) {
        fs::create_dir_all(root.join("objects")).unwrap();
        fs::create_dir_all(root.join("refs/heads")).unwrap();
        fs::write(root.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(root.join("config"), b"[core]\n\tbare = true\n").unwrap();
        let mut repo = Repository::open(root).unwrap();
        let c1 = make_commit(&mut repo, Vec::new(), &[("a.txt", b"v1\n")], "init\n");
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();
        (repo, c1)
    }

    fn init_non_bare(root: &Path, config: &str) -> (Repository, Oid) {
        let git_dir = root.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        fs::write(git_dir.join("config"), config).unwrap();
        fs::write(root.join("a.txt"), b"v1\n").unwrap();
        let mut repo = Repository::open(&git_dir).unwrap();
        let c1 = make_commit(&mut repo, Vec::new(), &[("a.txt", b"v1\n")], "init\n");
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();
        (repo, c1)
    }

    fn make_receive_body(old: Oid, new: Oid, refname: &str) -> Vec<u8> {
        let mut body = Vec::new();
        let line = format!(
            "{} {} {}\0report-status\n",
            old.to_hex(),
            new.to_hex(),
            refname
        );
        body.extend(encode_packet(&Packet::Data(line.into_bytes())).unwrap());
        body.extend(encode_packet(&Packet::Flush).unwrap());
        body
    }

    #[test]
    fn receive_pack_propagates_update_instead_worktree_sync_error_and_rolls_back() {
        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_non_bare(
            tmp.path(),
            "[core]\n\tbare = false\n[receive]\n\tdenyCurrentBranch = updateInstead\n",
        );
        let c2 = make_commit(&mut repo, vec![c1], &[("a.txt", b"v2\n")], "v2\n");

        // Pre-create `.git/index.lock` so `sync_worktree_for_update_instead` fails on index write.
        fs::write(repo.git_dir().join("index.lock"), b"locked\n").unwrap();

        let body = make_receive_body(c1, c2, "refs/heads/main");
        let report_bytes = receive_pack(&mut repo, &body).unwrap();
        let report = String::from_utf8_lossy(&report_bytes);
        assert!(
            report.contains("ng refs/heads/main "),
            "worktree sync failure must report ng instead of swallowing error: {report}"
        );
        assert!(
            !report.contains("ok refs/heads/main"),
            "failed worktree sync must not report ok: {report}"
        );
        assert_eq!(
            repo.refs().resolve("refs/heads/main").unwrap(),
            c1,
            "ref update must roll back when updateInstead worktree/index sync fails"
        );
    }

    #[test]
    fn receive_pack_drops_ref_gate_lock_before_webhook_dispatch() {
        use std::io::{Read as _, Write as _};
        use std::net::TcpListener;

        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_bare(tmp.path());
        let c2 = make_commit(&mut repo, vec![c1], &[("a.txt", b"v2\n")], "v2\n");

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let common_dir_bg = repo.common_dir().to_path_buf();
        let lock_path_bg = crate::ref_gate::ref_gate_lock_path(&common_dir_bg);

        let srv = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(5)));
            let mut req = Vec::new();
            let mut buf = [0u8; 2048];
            let mut header_end = None;
            let mut content_len = 0usize;
            loop {
                match stream.read(&mut buf) {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        req.extend_from_slice(&buf[..n]);
                        if header_end.is_none()
                            && let Some(pos) = req.windows(4).position(|w| w == b"\r\n\r\n")
                        {
                            header_end = Some(pos + 4);
                            let hdrs = String::from_utf8_lossy(&req[..pos]);
                            for line in hdrs.lines() {
                                if let Some((k, v)) = line.split_once(':')
                                    && k.trim().eq_ignore_ascii_case("content-length")
                                {
                                    content_len = v.trim().parse().unwrap_or(0);
                                }
                            }
                        }
                        if let Some(end) = header_end
                            && req.len() >= end + content_len
                        {
                            break;
                        }
                    }
                }
            }
            let lock_file_absent = !lock_path_bg.exists();
            let acquired_in_webhook =
                crate::ref_gate::acquire_repo_ref_lock(&common_dir_bg).is_ok();
            let _ = stream
                .write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok");
            let _ = stream.flush();
            let _ = stream.shutdown(std::net::Shutdown::Write);
            (lock_file_absent, acquired_in_webhook)
        });

        let _loopback_guard = allow_loopback_webhooks_for_repo(repo.common_dir());
        ForgeStore::update(repo.common_dir(), |s| {
            s.next_webhook_id = 2;
            s.webhooks.push(WebhookRecord {
                id: 1,
                url: format!("http://{addr}/hook"),
                secret: "sec".into(),
                events: vec!["push".into()],
                active: true,
                created_at: 1,
            });
        })
        .unwrap();

        let body = make_receive_body(c1, c2, "refs/heads/main");
        let report_bytes = receive_pack(&mut repo, &body).unwrap();
        let report = String::from_utf8_lossy(&report_bytes);
        assert!(report.contains("ok refs/heads/main"), "report={report}");

        let (lock_file_absent, acquired_in_webhook) = srv.join().unwrap();
        assert!(
            lock_file_absent,
            "ref gate lockfile must be removed before webhook dispatch"
        );
        assert!(
            acquired_in_webhook,
            "RefGateGuard must be dropped before webhook dispatch"
        );
        let st = ForgeStore::load_shared(repo.common_dir());
        assert_eq!(st.webhook_deliveries.len(), 1);
        assert_eq!(st.webhook_deliveries[0].status, 200);
    }

    #[cfg(unix)]
    fn write_proc_receive_hook(git_dir: &Path, response_lines: &[&str]) {
        use std::os::unix::fs::PermissionsExt;
        let hooks_dir = git_dir.join("hooks");
        fs::create_dir_all(&hooks_dir).unwrap();
        let mut pkt_out = Vec::new();
        pkt_out.extend(encode_packet(&Packet::Data(b"version=0\n".to_vec())).unwrap());
        pkt_out.extend(encode_packet(&Packet::Flush).unwrap());
        for line in response_lines {
            let mut payload = line.as_bytes().to_vec();
            payload.push(b'\n');
            pkt_out.extend(encode_packet(&Packet::Data(payload)).unwrap());
        }
        pkt_out.extend(encode_packet(&Packet::Flush).unwrap());
        let resp_file = hooks_dir.join("proc-receive.out");
        fs::write(&resp_file, &pkt_out).unwrap();
        let hook = hooks_dir.join("proc-receive");
        let script = format!("#!/bin/sh\ncat >/dev/null\ncat '{}'\n", resp_file.display());
        fs::write(&hook, script).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn proc_receive_enforces_refname_branch_rules_and_non_bare_checks() {
        use crate::web_ui::store::BranchRule;

        // 1. Bare repo: invalid target refname + branch protection rules (delete, force-push, attestation).
        let tmp_bare = TempDir::new().unwrap();
        let (mut bare_repo, c1) = init_bare(tmp_bare.path());
        fs::write(
            bare_repo.git_dir().join("config"),
            b"[core]\n\tbare = true\n[receive]\n\tprocReceiveRefs = refs/for/\n",
        )
        .unwrap();
        let c2 = make_commit(&mut bare_repo, vec![c1], &[("a.txt", b"v2\n")], "v2\n");
        let c_div = make_commit(&mut bare_repo, Vec::new(), &[("a.txt", b"div\n")], "div\n");

        // Invalid rewritten refname (`..`) rejected.
        write_proc_receive_hook(
            bare_repo.git_dir(),
            &[
                "ok refs/for/main",
                "option refname refs/heads/../escape",
                &format!("option new-oid {}", c2.to_hex()),
            ],
        );
        let rep_invalid = String::from_utf8_lossy(
            &receive_pack(
                &mut bare_repo,
                &make_receive_body(zero_oid(), c2, "refs/for/main"),
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_invalid.contains("ng refs/for/main invalid ref name"),
            "invalid proc-receive refname must be rejected: {rep_invalid}"
        );

        // Configure branch protection on `main`.
        ForgeStore::update(bare_repo.common_dir(), |s| {
            s.branch_rules.push(BranchRule {
                pattern: "main".into(),
                require_pr: false,
                block_force_push: true,
                block_delete: true,
                required_reviews: 0,
                require_attestation: true,
                require_signed_attestation: false,
                trusted_attestation_keys: Vec::new(),
            });
        })
        .unwrap();

        // Protected delete rejected.
        write_proc_receive_hook(
            bare_repo.git_dir(),
            &[
                "ok refs/for/main",
                "option refname refs/heads/main",
                &format!("option new-oid {}", zero_oid().to_hex()),
            ],
        );
        let rep_del = String::from_utf8_lossy(
            &receive_pack(
                &mut bare_repo,
                &make_receive_body(zero_oid(), c2, "refs/for/main"),
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_del.contains("ng refs/for/main branch deletion blocked"),
            "proc-receive delete of protected branch must be blocked: {rep_del}"
        );
        assert_eq!(bare_repo.refs().resolve("refs/heads/main").unwrap(), c1);

        // Protected force-push rejected.
        write_proc_receive_hook(
            bare_repo.git_dir(),
            &[
                "ok refs/for/main",
                "option refname refs/heads/main",
                &format!("option new-oid {}", c_div.to_hex()),
            ],
        );
        let rep_force = String::from_utf8_lossy(
            &receive_pack(
                &mut bare_repo,
                &make_receive_body(zero_oid(), c_div, "refs/for/main"),
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_force.contains("ng refs/for/main force push blocked"),
            "proc-receive force-push to protected branch must be blocked: {rep_force}"
        );
        assert_eq!(bare_repo.refs().resolve("refs/heads/main").unwrap(), c1);

        // Missing attestation on fast-forward rejected.
        write_proc_receive_hook(
            bare_repo.git_dir(),
            &[
                "ok refs/for/main",
                "option refname refs/heads/main",
                &format!("option new-oid {}", c2.to_hex()),
            ],
        );
        let rep_attest = String::from_utf8_lossy(
            &receive_pack(
                &mut bare_repo,
                &make_receive_body(zero_oid(), c2, "refs/for/main"),
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_attest.contains(
                "ng refs/for/main branch 'main' requires a valid passing verification attestation"
            ),
            "proc-receive update without required attestation must be blocked: {rep_attest}"
        );
        assert_eq!(bare_repo.refs().resolve("refs/heads/main").unwrap(), c1);

        // 2. Non-bare repo: denyCurrentBranch=refuse + updateInstead sync failure rollback.
        let tmp_nb = TempDir::new().unwrap();
        let (mut nb_repo, nb_c1) = init_non_bare(
            tmp_nb.path(),
            "[core]\n\tbare = false\n[receive]\n\tprocReceiveRefs = refs/for/\n\tdenyCurrentBranch = refuse\n",
        );
        let nb_c2 = make_commit(&mut nb_repo, vec![nb_c1], &[("a.txt", b"v2\n")], "v2\n");
        write_proc_receive_hook(
            nb_repo.git_dir(),
            &[
                "ok refs/for/main",
                "option refname refs/heads/main",
                &format!("option new-oid {}", nb_c2.to_hex()),
            ],
        );
        let rep_nb_refuse = String::from_utf8_lossy(
            &receive_pack(
                &mut nb_repo,
                &make_receive_body(zero_oid(), nb_c2, "refs/for/main"),
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_nb_refuse.contains("ng refs/for/main refusing to update checked-out branch"),
            "proc-receive to checked-out branch must be refused: {rep_nb_refuse}"
        );
        assert_eq!(nb_repo.refs().resolve("refs/heads/main").unwrap(), nb_c1);

        // With updateInstead and a locked index, worktree sync failure must report ng and roll back.
        fs::write(
            nb_repo.git_dir().join("config"),
            b"[core]\n\tbare = false\n[receive]\n\tprocReceiveRefs = refs/for/\n\tdenyCurrentBranch = updateInstead\n",
        )
        .unwrap();
        fs::write(nb_repo.git_dir().join("index.lock"), b"locked\n").unwrap();
        let rep_nb_sync = String::from_utf8_lossy(
            &receive_pack(
                &mut nb_repo,
                &make_receive_body(zero_oid(), nb_c2, "refs/for/main"),
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_nb_sync.contains("ng refs/for/main "),
            "proc-receive worktree sync error must be propagated: {rep_nb_sync}"
        );
        assert_eq!(nb_repo.refs().resolve("refs/heads/main").unwrap(), nb_c1);
    }

    #[test]
    fn receive_pack_unpacks_thin_pack_against_existing_repo_objects() {
        use flate2::{Compression, write::ZlibEncoder};
        use std::io::Write;

        let tmp = TempDir::new().unwrap();
        let bare_path = crate::init_bare_repo(tmp.path(), "thin", "").unwrap();
        let mut repo = Repository::open(&bare_path).unwrap();
        let fmt = repo.object_format();

        let base_bytes = b"hello thin pack base content line 1\nline 2\n".to_vec();
        let base_blob_oid = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, base_bytes.clone()))
            .unwrap();
        let c1_tree = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree {
                        entries: vec![TreeEntry {
                            mode: TreeMode::File,
                            name: "a.txt".into(),
                            oid: base_blob_oid,
                        }],
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let sig = Signature {
            name: "Thin Tester".into(),
            email: "test@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let c1 = repo
            .store_mut()
            .put(
                fmt,
                &RawObject::new(
                    ObjectKind::Commit,
                    Commit {
                        tree: c1_tree,
                        parents: vec![],
                        author: sig.clone(),
                        committer: sig.clone(),
                        gpgsig: None,
                        message: "base\n".into(),
                    }
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();

        // Build c2 whose blob is sent ONLY as a thin OBJ_REF_DELTA against `base_blob_oid`!
        let new_bytes = b"hello thin pack base content line 1\nline 2 updated!\n".to_vec();
        let new_blob_raw = RawObject::new(ObjectKind::Blob, new_bytes.clone());
        let new_blob_oid = new_blob_raw.oid(fmt).unwrap();
        let c2_tree_raw = RawObject::new(
            ObjectKind::Tree,
            Tree {
                entries: vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "a.txt".into(),
                    oid: new_blob_oid,
                }],
            }
            .encode()
            .unwrap(),
        );
        let c2_tree_oid = c2_tree_raw.oid(fmt).unwrap();
        let c2_raw = RawObject::new(
            ObjectKind::Commit,
            Commit {
                tree: c2_tree_oid,
                parents: vec![c1],
                author: sig.clone(),
                committer: sig,
                gpgsig: None,
                message: "thin delta update\n".into(),
            }
            .encode()
            .unwrap(),
        );
        let c2 = c2_raw.oid(fmt).unwrap();

        let delta = arks_pack::create_delta(&base_bytes, &new_bytes, 4096).unwrap();

        let push_hdr = |buf: &mut Vec<u8>, ty: u8, mut sz: usize| {
            let mut b = ((ty & 0x07) << 4) | ((sz & 0x0f) as u8);
            sz >>= 4;
            while sz > 0 {
                buf.push(b | 0x80);
                b = (sz & 0x7f) as u8;
                sz >>= 7;
            }
            buf.push(b);
        };
        let zlib_of = |data: &[u8]| -> Vec<u8> {
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::default());
            enc.write_all(data).unwrap();
            enc.finish().unwrap()
        };

        let mut pack = Vec::new();
        pack.extend_from_slice(b"PACK");
        pack.extend_from_slice(&2u32.to_be_bytes());
        pack.extend_from_slice(&3u32.to_be_bytes());
        // 1) OBJ_REF_DELTA (type 7) referencing `base_blob_oid` already in repo ODB
        push_hdr(&mut pack, 7, delta.len());
        pack.extend_from_slice(base_blob_oid.as_bytes());
        pack.extend_from_slice(&zlib_of(&delta));
        // 2) OBJ_TREE (type 2)
        push_hdr(&mut pack, 2, c2_tree_raw.payload.len());
        pack.extend_from_slice(&zlib_of(&c2_tree_raw.payload));
        // 3) OBJ_COMMIT (type 1)
        push_hdr(&mut pack, 1, c2_raw.payload.len());
        pack.extend_from_slice(&zlib_of(&c2_raw.payload));
        arks_pack::trailer(&mut pack, fmt);

        let mut body = make_receive_body(c1, c2, "refs/heads/main");
        body.extend_from_slice(&pack);

        let reply = String::from_utf8_lossy(&receive_pack(&mut repo, &body).unwrap()).into_owned();
        assert!(
            reply.contains("unpack ok"),
            "thin pack unpack must succeed against existing repo objects: {reply}"
        );
        assert!(
            reply.contains("ok refs/heads/main"),
            "ref update after thin pack unpack must succeed: {reply}"
        );
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c2);
        assert_eq!(repo.get_object(&new_blob_oid).unwrap().payload, new_bytes);
    }

    #[test]
    fn receive_pack_push_protection_blocks_secrets_and_honors_allowlist() {
        let tmp = TempDir::new().unwrap();
        let (mut repo, c1) = init_bare(tmp.path());

        let syn_aws = format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE");
        let syn_aws_sha = arks_object::secret_scan::secret_sha256_hex(&syn_aws);
        let secret_payload = format!("aws_key = \"{syn_aws}\"\n");
        let c_secret = make_commit(
            &mut repo,
            vec![c1],
            &[
                ("a.txt", b"v1\n"),
                ("secrets.txt", secret_payload.as_bytes()),
            ],
            "accidental secret\n",
        );

        // (a) Pushing a synthetic secret blob is blocked with redacted remediation + audit log.
        let pusher = Pusher::ssh_user("alice");
        let rep_blocked = String::from_utf8_lossy(
            &receive_pack_as(
                &mut repo,
                &make_receive_body(c1, c_secret, "refs/heads/main"),
                &pusher,
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_blocked.contains("ng refs/heads/main push protection blocked secret leak:"),
            "push with secret must be blocked: {rep_blocked}"
        );
        assert!(
            rep_blocked.contains("aws_access_key_id") && rep_blocked.contains("...<redacted>"),
            "rejection must include rule id and redacted preview: {rep_blocked}"
        );
        assert!(
            rep_blocked.contains(&syn_aws_sha),
            "rejection must include secret sha256 for allowlist remediation: {rep_blocked}"
        );
        assert!(
            !rep_blocked.contains(&syn_aws),
            "rejection must NEVER leak plaintext secret: {rep_blocked}"
        );
        assert_eq!(
            repo.refs().resolve("refs/heads/main").unwrap(),
            c1,
            "blocked push must leave target ref unchanged"
        );

        let audit_path = repo
            .common_dir()
            .join("arks")
            .join("forge")
            .join("audit.jsonl");
        let audit_text = fs::read_to_string(&audit_path).unwrap();
        assert!(
            audit_text.contains("security.secret_scan.blocked") && audit_text.contains("alice"),
            "audit log must record blocked secret push: {audit_text}"
        );
        assert!(
            !audit_text.contains(&syn_aws),
            "audit log must NEVER record plaintext secret"
        );
        assert!(
            crate::web_ui::admin_2fa::verify_audit_chain(repo.common_dir()).is_ok(),
            "audit hash/signature chain must remain valid"
        );

        // Explicit audited bypass allows the push check and logs security.secret_scan.bypassed.
        assert!(
            check_push_secret_scan_with_bypass(
                &repo,
                &pusher,
                "refs/heads/main",
                Some(c1),
                Some(c_secret),
                Some("emergency-rotation"),
            )
            .is_ok()
        );
        let audit_after_bypass = fs::read_to_string(&audit_path).unwrap();
        assert!(
            audit_after_bypass.contains("security.secret_scan.bypassed")
                && audit_after_bypass.contains("emergency-rotation"),
            "audit log must record bypassed push reason: {audit_after_bypass}"
        );

        // (b) Allowlisting secret_sha256 in `.arks-secret-allowlist` allows the push.
        let allow_file = format!("# audited test fixture\n{syn_aws_sha}\n");
        let c_allow = make_commit(
            &mut repo,
            vec![c1],
            &[
                (".arks-secret-allowlist", allow_file.as_bytes()),
                ("a.txt", b"v1\n"),
                ("secrets.txt", secret_payload.as_bytes()),
            ],
            "allowlisted fixture\n",
        );
        let rep_allow = String::from_utf8_lossy(
            &receive_pack_as(
                &mut repo,
                &make_receive_body(c1, c_allow, "refs/heads/main"),
                &pusher,
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_allow.contains("ok refs/heads/main"),
            "allowlisted secret push must succeed: {rep_allow}"
        );
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c_allow);

        // Inline `arks:allow-secret` also allows a synthetic token line.
        let syn_stripe = format!("{}{}", "sk_live_", "51AbCdEfGhIjKlMnOpQrStUvWxYz0123");
        let inline_payload = format!("stripe = \"{syn_stripe}\" // arks:allow-secret\n");
        let c_inline = make_commit(
            &mut repo,
            vec![c_allow],
            &[
                (".arks-secret-allowlist", allow_file.as_bytes()),
                ("a.txt", b"v1\n"),
                ("inline.rs", inline_payload.as_bytes()),
                ("secrets.txt", secret_payload.as_bytes()),
            ],
            "inline allowed fixture\n",
        );
        let rep_inline = String::from_utf8_lossy(
            &receive_pack(
                &mut repo,
                &make_receive_body(c_allow, c_inline, "refs/heads/main"),
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_inline.contains("ok refs/heads/main"),
            "inline arks:allow-secret push must succeed: {rep_inline}"
        );
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c_inline);

        // (c) Clean normal commits pass cleanly.
        let c_clean = make_commit(
            &mut repo,
            vec![c_inline],
            &[
                (".arks-secret-allowlist", allow_file.as_bytes()),
                ("a.txt", b"clean update\n"),
                ("inline.rs", inline_payload.as_bytes()),
                ("secrets.txt", secret_payload.as_bytes()),
            ],
            "clean commit\n",
        );
        let rep_clean = String::from_utf8_lossy(
            &receive_pack(
                &mut repo,
                &make_receive_body(c_inline, c_clean, "refs/heads/main"),
            )
            .unwrap(),
        )
        .into_owned();
        assert!(
            rep_clean.contains("ok refs/heads/main"),
            "clean commit push must succeed: {rep_clean}"
        );
        assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c_clean);
    }
}
