//! `arks fabric sync|list|recover`: Open-Source Commit Fabric client CLI.
//!
//! Asynchronously mirrors local draft revisions & `KineticEnvelope`s to `arks serve`
//! under hidden `refs/arks/fabric/<actor>/<change_uid>` namespaces and recovers
//! unpushed drafts on a fresh machine or after a simulated crash.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` §8.3.

use crate::cmd::kinetic::push_onto::{auth_header_from_token, resolve_remote_url};
use crate::cmd::kinetic::{
    current_wc_oid, default_actor, load_view_and_dag, materialize_commit_to_worktree,
    open_kinetic_and_sync, wants_help_flag,
};
use crate::error::{CliError, CliResult};
use arks_kinetic::WorkspaceView;
use arks_oid::Oid;
use arks_remote::{
    FabricHeadClientEntry, FabricSyncClientRequest, build_pack_for_commits, encode_pack_b64,
    fabric_list_http, fabric_recover_http, fabric_sync_http, ingest_pack_b64_into_repo,
};
use std::collections::BTreeMap;

const FABRIC_HELP: &str = "\
Usage: arks kinetic fabric <sync|list|recover> [options]

Mirror local draft revisions to a private server namespace and recover across machines
(flat alias: `arks fabric`).

Subcommands:
  sync    [--remote <name|url>] [--actor <id>] [--token <tok>] [--json]
  list    [--remote <name|url>] [--actor <id>] [--token <tok>] [--json]
  recover <change-uid> [--remote <name|url>] [--actor <id>] [--checkout] [--json]";

pub fn cmd_fabric(args: &[String]) -> CliResult<()> {
    let sub = args.first().map(String::as_str).unwrap_or("help");
    let rest = if args.len() > 1 { &args[1..] } else { &[] };
    match sub {
        "sync" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks kinetic fabric sync [--remote <name|url>] [--actor <id>] [--token <tok>] [--json]"
                );
                return Ok(());
            }
            cmd_fabric_sync(rest)
        }
        "list" | "ls" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks kinetic fabric list [--remote <name|url>] [--actor <id>] [--token <tok>] [--json]"
                );
                return Ok(());
            }
            cmd_fabric_list(rest)
        }
        "recover" | "fetch" => {
            if wants_help_flag(rest) {
                println!(
                    "Usage: arks kinetic fabric recover <change-uid> [--remote <name|url>] [--actor <id>] [--checkout] [--json]"
                );
                return Ok(());
            }
            cmd_fabric_recover(rest)
        }
        "help" | "-h" | "--help" => {
            println!("{FABRIC_HELP}");
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "unknown `arks fabric` subcommand `{other}` (expected sync|list|recover)"
        ))),
    }
}

fn cmd_fabric_sync(args: &[String]) -> CliResult<()> {
    let mut remote_arg: Option<String> = None;
    let mut actor_arg: Option<String> = None;
    let mut token_arg: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--remote" | "-R" if i + 1 < args.len() => {
                remote_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--actor" if i + 1 < args.len() => {
                actor_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--token" if i + 1 < args.len() => {
                token_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks fabric sync`"
                )));
            }
        }
    }

    let (repo, kstore, _) = open_kinetic_and_sync(true)?;
    let (_, remote_url) = resolve_remote_url(&repo, remote_arg.as_deref())?;
    let (_heads, view, _dag) = load_view_and_dag(&repo, &kstore)?;

    // Gather every active visible head and workspace revision to mirror.
    let mut oids_by_uid: BTreeMap<String, Oid> = BTreeMap::new();
    let mut all_tips: Vec<Oid> = Vec::new();
    for h_hex in &view.visible_heads {
        if let Ok(oid) = Oid::from_hex(h_hex)
            && repo.get_object(&oid).is_ok()
        {
            all_tips.push(oid);
        }
    }
    if let Some(wc) = current_wc_oid(&view)
        && !all_tips.contains(&wc)
    {
        all_tips.push(wc);
    }
    if all_tips.is_empty()
        && let Ok(head_oid) = repo.refs().resolve("HEAD")
    {
        all_tips.push(head_oid);
    }

    let mut envelopes = Vec::new();
    for oid in &all_tips {
        if let Ok(env) = kstore.get_or_synth_envelope(&repo, oid) {
            oids_by_uid.insert(env.change_uid.to_base32(), *oid);
            envelopes.push(env);
        }
    }

    let pack =
        build_pack_for_commits(&repo, &all_tips, &[]).map_err(|e| CliError::Msg(e.to_string()))?;
    let heads: Vec<FabricHeadClientEntry> = oids_by_uid
        .into_iter()
        .map(|(change_uid, oid)| FabricHeadClientEntry {
            change_uid,
            commit_oid: oid.to_hex(),
        })
        .collect();

    let actor = actor_arg.unwrap_or_else(default_actor);
    let req = FabricSyncClientRequest {
        actor: actor.clone(),
        pack_b64: encode_pack_b64(&pack),
        envelopes,
        heads,
    };
    let auth = auth_header_from_token(token_arg.as_deref());
    let (status, resp) = fabric_sync_http(&remote_url, &req, auth.as_deref())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if status != 200 || !resp.ok {
        return Err(CliError::Msg(resp.message.unwrap_or_else(|| {
            format!("fabric sync failed with HTTP {status}")
        })));
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&resp).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Mirrored {} draft(s) for actor `{actor}` to Commit Fabric ({remote_url})",
            resp.synced_changes
        );
    }
    Ok(())
}

fn cmd_fabric_list(args: &[String]) -> CliResult<()> {
    let mut remote_arg: Option<String> = None;
    let mut actor_arg: Option<String> = None;
    let mut token_arg: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--remote" | "-R" if i + 1 < args.len() => {
                remote_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--actor" if i + 1 < args.len() => {
                actor_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--token" if i + 1 < args.len() => {
                token_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks fabric list`"
                )));
            }
        }
    }

    let repo = crate::util::open_repo()?;
    let (_, remote_url) = resolve_remote_url(&repo, remote_arg.as_deref())?;
    let auth = auth_header_from_token(token_arg.as_deref());
    let drafts = fabric_list_http(&remote_url, actor_arg.as_deref(), auth.as_deref())
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&drafts).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else if drafts.is_empty() {
        println!("(no Commit Fabric drafts found)");
    } else {
        for d in &drafts {
            println!(
                "k-{}  {}  @{}  {}",
                &d.change_uid[..8.min(d.change_uid.len())],
                &d.commit_oid[..10.min(d.commit_oid.len())],
                d.actor,
                d.subject
            );
        }
    }
    Ok(())
}

fn cmd_fabric_recover(args: &[String]) -> CliResult<()> {
    let mut target_uid: Option<String> = None;
    let mut remote_arg: Option<String> = None;
    let mut actor_arg: Option<String> = None;
    let mut token_arg: Option<String> = None;
    let mut do_checkout = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--remote" | "-R" if i + 1 < args.len() => {
                remote_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--actor" if i + 1 < args.len() => {
                actor_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--token" if i + 1 < args.len() => {
                token_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--checkout" => {
                do_checkout = true;
                i += 1;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            other if !other.starts_with('-') && target_uid.is_none() => {
                target_uid = Some(other.to_string());
                i += 1;
            }
            other => {
                return Err(CliError::Usage(format!(
                    "unexpected argument `{other}` for `arks fabric recover`"
                )));
            }
        }
    }

    let uid_query = target_uid.ok_or_else(|| {
        CliError::Usage("`arks fabric recover <change-uid>` requires a ChangeUid or prefix".into())
    })?;
    crate::cmd::kinetic::colocated::preflight_mutation("fabric recover")?;

    let (mut repo, kstore, _) = open_kinetic_and_sync(false)?;
    let (_, remote_url) = resolve_remote_url(&repo, remote_arg.as_deref())?;
    let auth = auth_header_from_token(token_arg.as_deref());

    let (status, resp) = fabric_recover_http(
        &remote_url,
        &uid_query,
        actor_arg.as_deref(),
        auth.as_deref(),
    )
    .map_err(|e| CliError::Msg(e.to_string()))?;
    if status != 200 || !resp.ok {
        return Err(CliError::Msg(resp.message.unwrap_or_else(|| {
            format!("fabric recover failed with HTTP {status}")
        })));
    }

    let ingested = ingest_pack_b64_into_repo(&mut repo, &resp.pack_b64)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let commit_oid = Oid::from_hex(&resp.commit_oid)
        .map_err(|e| CliError::Msg(format!("invalid recovered commit oid: {e}")))?;

    if let Some(ref env) = resp.envelope {
        kstore
            .put_envelope(env)
            .map_err(|e| CliError::Msg(e.to_string()))?;
    }
    let _ = kstore.pin_gc_keep_ref(&mut repo, &commit_oid);
    crate::cmd::kinetic::colocated::mirror_commit_history_note_best_effort(
        &mut repo,
        &kstore,
        &commit_oid,
    );

    // Register recovered commit inside local K-Journal so `arks sl`, `arks log`, and `arks undo` see it.
    let (heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let ws = crate::cmd::kinetic::colocated::workspace_id_for_repo(&repo);
    view.visible_heads.insert(resp.commit_oid.clone());
    let entry = view
        .change_index
        .entry(resp.change_uid.clone())
        .or_default();
    if !entry.contains(&resp.commit_oid) {
        entry.push(resp.commit_oid.clone());
    }
    if do_checkout {
        let prev_oid = crate::cmd::kinetic::current_wc_oid_for(&view, &ws);
        let _index = super::user_staging::hold_index(&repo)?;
        materialize_commit_to_worktree(&repo, &commit_oid, prev_oid.as_ref())?;
        crate::cmd::kinetic::colocated::sync_colocated_head_and_index(
            &mut repo,
            &commit_oid,
            None,
        )?;
        crate::cmd::kinetic::colocated::record_colocated_head_in_view(&repo, &mut view);
        view.workspaces.insert(
            ws.clone(),
            WorkspaceView {
                workspace_id: ws.clone(),
                commit_oid: resp.commit_oid.clone(),
                change_uid: Some(resp.change_uid.clone()),
            },
        );
    }
    kstore
        .journal()
        .commit_op(
            heads,
            &view,
            default_actor(),
            &ws,
            vec![
                "arks".into(),
                "fabric".into(),
                "recover".into(),
                uid_query.clone(),
            ],
            format!("recover draft k-{} from Commit Fabric", resp.change_uid),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "actor": resp.actor,
                "change_uid": resp.change_uid,
                "commit_oid": resp.commit_oid,
                "ingested_objects": ingested,
                "checked_out": do_checkout
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Recovered draft k-{} ({}) from Commit Fabric ({ingested} object(s) restored)",
            &resp.change_uid[..8.min(resp.change_uid.len())],
            &resp.commit_oid[..12.min(resp.commit_oid.len())],
        );
    }
    Ok(())
}
