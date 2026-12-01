//! Unified `arks lease` — durable resource leases (v1) and scoped intent leases (v2).
//!
//! Under native `arks` personality (`arks lease` and `arks kinetic lease`):
//!   - Intent leases (path-prefix / ChangeUid, bound to K-Journal epochs):
//!     `acquire`, `check`, `release --path|--change`, `list`
//!   - Durable resource leases (ref/index/worktree advisory coordination):
//!     `grant`, `inspect`, `expire`, `release <resource_id>`, `list`
//!
//! Under `ARKS_PERSONALITY=git`, classic v1 durable resource lease subcommands
//! (`grant|release|inspect|list|expire`) remain unchanged.

use crate::cmd::kinetic::{default_actor, default_workspace_id};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_kinetic::KineticStore;
use arks_lease::{
    DurableLeaseStore, IntentLeaseStore, LeaseError, LeaseRecord, intent_change, intent_path,
};
use std::time::Duration;

const DEFAULT_TTL_SECS: u64 = 60;
const DEFAULT_INTENT_TTL_SECS: u64 = 300;

const LEASE_HELP: &str = "\
Usage: arks lease <subcommand> [options]

Manage durable resource leases and v2 scoped intent leases for multi-agent coordination.
Also reachable via `arks kinetic lease <subcommand>`.

Intent lease subcommands (path-prefix & ChangeUid, K-Journal epoch bound):
  acquire (--path <prefix> | --change <uid>) [--holder <name>] [--ttl <secs>] [--intent <text>] [--json]
  check   (--path <prefix> | --change <uid>) [--holder <name>] [--json]
  release (--path <prefix> | --change <uid> | <resource_id>) [--holder <name>] [--json]
  list    [--intent-only | --resource-only] [--json]

Durable resource lease subcommands (Git ref/index/worktree coordination):
  grant   <resource_id> --holder <name> [--ttl-secs <N>] [--json]
  inspect [<resource_id>] [--json]
  expire  [--json]

Note: Advisory leases coordinate parallel sessions and do not bypass Git `.lock` files.";

const GIT_LEASE_HELP: &str = "\
Usage: git lease <grant|release|inspect|list|expire> [options]

Manage advisory durable resource leases for multi-session repository coordination:
  grant   <resource_id> --holder <name> [--ttl-secs <N>] [--json]
  release <resource_id> --holder <name> [--json]
  inspect [<resource_id>] [--json]
  list    [--json]
  expire  [--json]";

/// Classic `git` personality entry point (durable resource leases).
pub fn cmd_lease(args: &[String]) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{GIT_LEASE_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{GIT_LEASE_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "grant" => lease_grant(rest),
        "release" => lease_release_durable(rest),
        "inspect" => lease_inspect(rest),
        "list" => lease_list_durable(rest),
        "expire" => lease_expire(rest),
        other => Err(CliError::Usage(format!(
            "unknown `lease` subcommand `{other}` (expected grant|release|inspect|list|expire)"
        ))),
    }
}

/// Unified `arks` personality entry point (`arks lease` and `arks kinetic lease`).
/// When `intent_list_default` is true (`arks kinetic lease list`), `list --json`
/// preserves the flat intent-lease JSON array format for backward compatibility.
pub fn cmd_lease_unified(args: &[String], intent_list_default: bool) -> CliResult<()> {
    let Some(sub) = args.first().map(String::as_str) else {
        println!("{LEASE_HELP}");
        return Ok(());
    };
    if matches!(sub, "-h" | "--help" | "help") {
        println!("{LEASE_HELP}");
        return Ok(());
    }
    let rest = &args[1..];
    match sub {
        "acquire" => intent_acquire(rest),
        "check" => intent_check(rest),
        "grant" => lease_grant(rest),
        "inspect" => lease_inspect(rest),
        "expire" => lease_expire(rest),
        "release" => unified_release(rest),
        "list" => unified_list(rest, intent_list_default),
        other => Err(CliError::Usage(format!(
            "unknown `arks lease` subcommand `{other}` (expected acquire|check|grant|release|list|inspect|expire)"
        ))),
    }
}

fn wants_help(args: &[String]) -> bool {
    args.iter().any(|a| a == "-h" || a == "--help")
}

fn open_store() -> CliResult<DurableLeaseStore> {
    let repo = open_repo()?;
    // Linked worktrees share one repository coordination domain via common_dir (WT-001/AGENT-007).
    DurableLeaseStore::open(repo.common_dir()).map_err(lease_err)
}

fn lease_err(e: LeaseError) -> CliError {
    match e {
        LeaseError::AlreadyHeld {
            resource_id,
            holder,
        } => CliError::Msg(format!(
            "lease already held by {holder} on {resource_id}; wait and retry with jitter"
        )),
        LeaseError::HighConcurrencyRefused => CliError::Msg(e.to_string()),
        other => CliError::Msg(other.to_string()),
    }
}

fn take_flag(args: &[String], name: &str) -> bool {
    args.iter().any(|a| a == name)
}

fn take_opt<'a>(args: &'a [String], name: &str) -> Option<&'a str> {
    let mut i = 0;
    while i < args.len() {
        if args[i] == name {
            return args.get(i + 1).map(String::as_str);
        }
        if let Some(rest) = args[i].strip_prefix(&format!("{name}=")) {
            return Some(rest);
        }
        i += 1;
    }
    None
}

fn positionals(args: &[String]) -> Vec<&str> {
    let mut out = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if matches!(a.as_str(), "--holder" | "--ttl-secs" | "--ttl") {
            i += 2;
            continue;
        }
        if a.starts_with("--holder=") || a.starts_with("--ttl-secs=") || a.starts_with("--ttl=") {
            i += 1;
            continue;
        }
        if a == "--json" {
            i += 1;
            continue;
        }
        out.push(a.as_str());
        i += 1;
    }
    out
}

fn print_record(rec: &LeaseRecord) {
    println!(
        "{}\tholder={}\texpires_at_ms={}",
        rec.resource_id, rec.holder, rec.expires_at_ms
    );
}

fn lease_grant(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!("Usage: arks lease grant <resource_id> --holder <name> [--ttl-secs <N>] [--json]");
        return Ok(());
    }
    let json_out = take_flag(args, "--json");
    for a in args {
        if a.starts_with('-')
            && !a.starts_with("--holder")
            && !a.starts_with("--ttl-secs")
            && !a.starts_with("--ttl")
            && a != "--json"
        {
            return Err(CliError::Usage(format!("unsupported option: {a}")));
        }
    }
    let pos = positionals(args);
    let resource = pos.first().copied().ok_or_else(|| {
        CliError::Usage(
            "usage: arks lease grant <resource_id> --holder <name> [--ttl-secs <N>] [--json]"
                .into(),
        )
    })?;
    let holder = take_opt(args, "--holder").ok_or_else(|| {
        CliError::Usage(
            "usage: arks lease grant <resource_id> --holder <name> [--ttl-secs <N>] [--json]"
                .into(),
        )
    })?;
    let ttl_secs: u64 = take_opt(args, "--ttl-secs")
        .or_else(|| take_opt(args, "--ttl"))
        .map(|s| {
            s.parse::<u64>()
                .map_err(|_| CliError::Usage(format!("invalid ttl seconds: {s}")))
        })
        .transpose()?
        .unwrap_or(DEFAULT_TTL_SECS);
    let mut store = open_store()?;
    store.manager_mut().expire_due();
    let rec = store
        .manager_mut()
        .grant(resource, holder, Duration::from_secs(ttl_secs))
        .map_err(lease_err)?;
    store.save().map_err(lease_err)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "kind": "resource",
                "status": "granted",
                "resource_id": rec.resource_id,
                "holder": rec.holder,
                "expires_at_ms": rec.expires_at_ms
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("granted");
        print_record(&rec);
    }
    Ok(())
}

fn lease_release_durable(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!("Usage: arks lease release <resource_id> --holder <name> [--json]");
        return Ok(());
    }
    let json_out = take_flag(args, "--json");
    for a in args {
        if a.starts_with('-') && !a.starts_with("--holder") && a != "--json" {
            return Err(CliError::Usage(format!("unsupported option: {a}")));
        }
    }
    let pos = positionals(args);
    let resource = pos.first().copied().ok_or_else(|| {
        CliError::Usage("usage: arks lease release <resource_id> --holder <name> [--json]".into())
    })?;
    let holder = take_opt(args, "--holder").ok_or_else(|| {
        CliError::Usage("usage: arks lease release <resource_id> --holder <name> [--json]".into())
    })?;
    let mut store = open_store()?;
    store
        .manager_mut()
        .release(resource, holder)
        .map_err(lease_err)?;
    store.save().map_err(lease_err)?;
    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "kind": "resource",
                "status": "released",
                "resource_id": resource,
                "released": resource,
                "holder": holder
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("released {resource} (holder={holder})");
    }
    Ok(())
}

fn lease_inspect(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!("Usage: arks lease inspect [<resource_id>] [--json]");
        return Ok(());
    }
    let json = take_flag(args, "--json");
    if args.iter().any(|a| a.starts_with('-') && a != "--json") {
        return Err(CliError::Usage(
            "usage: arks lease inspect [<resource_id>] [--json]".into(),
        ));
    }
    let pos: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    let mut store = open_store()?;
    store.manager_mut().expire_due();
    store.save().map_err(lease_err)?;
    if json {
        if let Some(id) = pos.first() {
            let val = match store.manager().inspect(id) {
                Some(rec) => serde_json::json!({
                    "resource_id": rec.resource_id,
                    "holder": rec.holder,
                    "expires_at_ms": rec.expires_at_ms
                }),
                None => serde_json::Value::Null,
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&val).map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            let items: Vec<serde_json::Value> = store
                .manager()
                .list()
                .into_iter()
                .map(|rec| {
                    serde_json::json!({
                        "resource_id": rec.resource_id,
                        "holder": rec.holder,
                        "expires_at_ms": rec.expires_at_ms
                    })
                })
                .collect();
            println!(
                "{}",
                serde_json::to_string_pretty(&items).map_err(|e| CliError::Msg(e.to_string()))?
            );
        }
        return Ok(());
    }
    if let Some(id) = pos.first() {
        match store.manager().inspect(id) {
            Some(rec) => print_record(rec),
            None => println!("no lease for {id}"),
        }
        return Ok(());
    }
    let list = store.manager().list();
    if list.is_empty() {
        println!("no active leases");
    } else {
        for rec in list {
            print_record(rec);
        }
    }
    Ok(())
}

fn lease_list_durable(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!("Usage: git lease list [--json]");
        return Ok(());
    }
    let json = take_flag(args, "--json");
    if args.iter().any(|a| a.starts_with('-') && a != "--json") {
        return Err(CliError::Usage("usage: git lease list [--json]".into()));
    }
    if json {
        return lease_inspect(&["--json".to_string()]);
    }
    let mut store = open_store()?;
    store.manager_mut().expire_due();
    store.save().map_err(lease_err)?;
    let list = store.manager().list();
    if list.is_empty() {
        println!("no active leases");
    } else {
        for rec in list {
            print_record(rec);
        }
    }
    Ok(())
}

fn lease_expire(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!("Usage: arks lease expire [--json]");
        return Ok(());
    }
    let json = take_flag(args, "--json");
    if args.iter().any(|a| a.starts_with('-') && a != "--json") {
        return Err(CliError::Usage("usage: arks lease expire [--json]".into()));
    }
    let mut store = open_store()?;
    let expired = store.manager_mut().expire_due();
    store.save().map_err(lease_err)?;
    if json {
        let items: Vec<serde_json::Value> = expired
            .iter()
            .map(|rec| {
                serde_json::json!({
                    "resource_id": rec.resource_id,
                    "holder": rec.holder,
                    "expires_at_ms": rec.expires_at_ms
                })
            })
            .collect();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "expired_count": items.len(),
                "expired": items
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
        return Ok(());
    }
    if expired.is_empty() {
        println!("no expired leases");
    } else {
        println!("expired {}", expired.len());
        for rec in &expired {
            print_record(rec);
        }
    }
    Ok(())
}

fn intent_acquire(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!(
            "Usage: arks lease acquire (--path <prefix> | --change <uid>) [--holder <name>] [--ttl <secs>] [--intent <text>] [--json]"
        );
        return Ok(());
    }
    let mut path_arg: Option<String> = None;
    let mut change_arg: Option<String> = None;
    let mut holder = default_actor();
    let mut ttl_secs: u64 = DEFAULT_INTENT_TTL_SECS;
    let mut summary = String::new();
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" if i + 1 < args.len() => {
                path_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--change" if i + 1 < args.len() => {
                change_arg = Some(args[i + 1].clone());
                i += 2;
            }
            "--holder" if i + 1 < args.len() => {
                holder = args[i + 1].clone();
                i += 2;
            }
            "--ttl" | "--ttl-secs" if i + 1 < args.len() => {
                ttl_secs = args[i + 1]
                    .parse()
                    .map_err(|_| CliError::Usage("invalid --ttl seconds".into()))?;
                i += 2;
            }
            "--intent" if i + 1 < args.len() => {
                summary = args[i + 1].clone();
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let repo = open_repo()?;
    let mut store =
        IntentLeaseStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;

    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let (heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let next_epoch = view.lease_epoch.saturating_add(1);

    let rec = if let Some(p) = path_arg {
        store
            .acquire_path(
                &p,
                &holder,
                default_workspace_id(),
                next_epoch,
                Duration::from_secs(ttl_secs),
                summary,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?
    } else if let Some(c) = change_arg {
        store
            .acquire_change(
                &c,
                &holder,
                default_workspace_id(),
                next_epoch,
                Duration::from_secs(ttl_secs),
                summary,
            )
            .map_err(|e| CliError::Msg(e.to_string()))?
    } else {
        return Err(CliError::Usage(
            "usage: arks lease acquire (--path <prefix> | --change <uid>) [--holder <name>] [--ttl <secs>] [--intent <text>] [--json]"
                .into(),
        ));
    };

    store.save().map_err(|e| CliError::Msg(e.to_string()))?;
    view.lease_epoch = next_epoch;
    let _ = kstore.journal().commit_op(
        heads,
        &view,
        &holder,
        default_workspace_id(),
        vec!["arks".into(), "lease".into(), "acquire".into()],
        format!("acquire intent lease {}", rec.resource_id),
    );

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "kind": "intent",
                "resource_id": rec.resource_id,
                "holder": rec.holder,
                "workspace_id": rec.workspace_id,
                "journal_epoch": rec.journal_epoch,
                "expires_at_ms": rec.expires_at_ms,
                "intent_summary": rec.intent_summary
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!(
            "Granted intent lease {} to {} (epoch={})",
            rec.resource_id, rec.holder, rec.journal_epoch
        );
    }
    Ok(())
}

fn intent_check(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!(
            "Usage: arks lease check (--path <prefix> | --change <uid>) [--holder <name>] [--json]"
        );
        return Ok(());
    }
    let mut holder = default_actor();
    let mut paths = Vec::new();
    let mut change: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--holder" if i + 1 < args.len() => {
                holder = args[i + 1].clone();
                i += 2;
            }
            "--path" if i + 1 < args.len() => {
                paths.push(args[i + 1].clone());
                i += 2;
            }
            "--change" if i + 1 < args.len() => {
                change = Some(args[i + 1].clone());
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            _ => i += 1,
        }
    }

    let repo = open_repo()?;
    let store =
        IntentLeaseStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    match store.check_conflicts_at(&holder, &paths, change.as_deref(), arks_lease::now_ms()) {
        Ok(()) => {
            if json_out {
                println!(
                    "{}",
                    serde_json::to_string_pretty(&serde_json::json!({
                        "ok": true,
                        "conflicts": false,
                        "holder": holder,
                        "paths": paths,
                        "change": change
                    }))
                    .map_err(|e| CliError::Msg(e.to_string()))?
                );
            } else {
                println!("OK: no conflicting intent leases");
            }
            Ok(())
        }
        Err(e) => Err(CliError::Msg(e.to_string())),
    }
}

fn unified_release(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!(
            "Usage: arks lease release (--path <prefix> | --change <uid> | <resource_id>) [--holder <name>] [--json]"
        );
        return Ok(());
    }
    let is_intent = args.iter().any(|a| {
        a == "--path"
            || a == "--change"
            || a.starts_with("intent:")
            || a.starts_with("path:")
            || a.starts_with("change:")
    });
    if !is_intent {
        return lease_release_durable(args);
    }

    let mut resource: Option<String> = None;
    let mut holder = default_actor();
    let mut json_out = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--path" if i + 1 < args.len() => {
                resource = Some(intent_path(&args[i + 1]));
                i += 2;
            }
            "--change" if i + 1 < args.len() => {
                resource = Some(intent_change(&args[i + 1]));
                i += 2;
            }
            "--holder" if i + 1 < args.len() => {
                holder = args[i + 1].clone();
                i += 2;
            }
            "--json" => {
                json_out = true;
                i += 1;
            }
            s if !s.starts_with('-') && resource.is_none() => {
                resource = Some(s.to_string());
                i += 1;
            }
            _ => i += 1,
        }
    }
    let res_id = resource.ok_or_else(|| {
        CliError::Usage("specify `--path <prefix>`, `--change <uid>`, or resource id".into())
    })?;
    let repo = open_repo()?;
    let mut store =
        IntentLeaseStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    store
        .release(&res_id, &holder)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    store.save().map_err(|e| CliError::Msg(e.to_string()))?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "kind": "intent",
                "released": res_id,
                "holder": holder
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("Released intent lease {res_id}");
    }
    Ok(())
}

fn unified_list(args: &[String], intent_list_default: bool) -> CliResult<()> {
    if wants_help(args) {
        println!("Usage: arks lease list [--intent-only | --resource-only] [--json]");
        return Ok(());
    }
    let json_out = take_flag(args, "--json");
    let intent_only = take_flag(args, "--intent-only") || intent_list_default;
    let resource_only = take_flag(args, "--resource-only");

    let repo = open_repo()?;
    let intent_active = if !resource_only {
        IntentLeaseStore::open(repo.common_dir())
            .map(|s| s.list_active())
            .unwrap_or_default()
    } else {
        Vec::new()
    };

    if intent_only {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&intent_active)
                    .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else if intent_active.is_empty() {
            println!("No active intent leases.");
        } else {
            for r in intent_active {
                println!(
                    "{}\tholder={}\tepoch={}\t{}",
                    r.resource_id, r.holder, r.journal_epoch, r.intent_summary
                );
            }
        }
        return Ok(());
    }

    let mut dstore = DurableLeaseStore::open(repo.git_dir()).map_err(lease_err)?;
    dstore.manager_mut().expire_due();
    let _ = dstore.save();
    let res_active: Vec<serde_json::Value> = dstore
        .manager()
        .list()
        .into_iter()
        .map(|rec| {
            serde_json::json!({
                "kind": "resource",
                "resource_id": rec.resource_id,
                "holder": rec.holder,
                "expires_at_ms": rec.expires_at_ms
            })
        })
        .collect();

    if resource_only {
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&res_active)
                    .map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else if res_active.is_empty() {
            println!("No active resource leases.");
        } else {
            for rec in dstore.manager().list() {
                print_record(rec);
            }
        }
        return Ok(());
    }

    if json_out {
        let mut combined: Vec<serde_json::Value> = res_active;
        for rec in &intent_active {
            let mut val = serde_json::to_value(rec).map_err(|e| CliError::Msg(e.to_string()))?;
            if let Some(obj) = val.as_object_mut() {
                obj.insert("kind".into(), serde_json::Value::String("intent".into()));
            }
            combined.push(val);
        }
        println!(
            "{}",
            serde_json::to_string_pretty(&combined).map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let mut printed = false;
        if !intent_active.is_empty() {
            println!("Intent leases:");
            for r in intent_active {
                println!(
                    "  {}\tholder={}\tepoch={}\t{}",
                    r.resource_id, r.holder, r.journal_epoch, r.intent_summary
                );
            }
            printed = true;
        }
        if !res_active.is_empty() {
            println!("Resource leases:");
            for rec in dstore.manager().list() {
                print!("  ");
                print_record(rec);
            }
            printed = true;
        }
        if !printed {
            println!("No active leases.");
        }
    }
    Ok(())
}
