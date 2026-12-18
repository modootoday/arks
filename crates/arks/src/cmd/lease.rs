//! Unified `arks lease` — durable resource leases (v1) and scoped intent leases (v2).
//!
//! Under native `arks` personality (`arks lease` and `arks kinetic lease`):
//!   - Intent leases (path-prefix, code symbol, or ChangeUid, bound to K-Journal epochs):
//!     `acquire`, `check`, `release --path|--symbol|--change`, `list`
//!   - Durable resource leases (ref/index/worktree advisory coordination):
//!     `grant`, `inspect`, `expire`, `release <resource_id>`, `list`
//!
//! Under `ARKS_PERSONALITY=git`, classic v1 durable resource lease subcommands
//! (`grant|release|inspect|list|expire`) remain unchanged.

use crate::cmd::kinetic::default_actor;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_config::ConfigSet;
use arks_kinetic::KineticStore;
use arks_lease::{
    DurableLeaseStore, IntentLeaseStore, LeaseError, LeaseRecord, acquire_cross_store_lease_locks,
    intent_change, intent_symbol, validate_rel_prefix,
};
use std::io::Read as _;
use std::time::Duration;

const DEFAULT_TTL_SECS: u64 = 60;
const DEFAULT_INTENT_TTL_SECS: u64 = 300;
const REMOTE_LEASE_TIMEOUT_SECS: u64 = 10;
const REMOTE_LEASE_MAX_BODY_BYTES: usize = 1_048_576;

const LEASE_HELP: &str = "\
Usage: arks lease <subcommand> [options]

Manage durable resource leases and v2 scoped intent leases for multi-agent coordination.
Also reachable via `arks kinetic lease <subcommand>`.

Intent lease subcommands (path-prefix, symbol, & ChangeUid, K-Journal epoch bound):
  acquire (--path <prefix> | --symbol <file#kind:name> | --change <uid>) [--holder <name>] [--lane <name>] [--ttl <secs>] [--intent <text>] [--json]
  renew   (--path <prefix> | --symbol <file#kind:name> | --change <uid>) [--holder <name>] [--lane <name>] [--ttl <secs>] [--json]
  check   [--path <prefix>]... [--symbol <file#kind:name>]... [--change <uid>] [--holder <name>] [--lease-endpoint <url>] [--lease-token <tok>] [--json]
  release (--path <prefix> | --symbol <file#kind:name> | --change <uid> | <resource_id>) [--holder <name>] [--json]
  list    [--intent-only | --resource-only] [--json]

Durable resource lease subcommands (Git ref/index/worktree coordination):
  grant   <resource_id> --holder <name> [--ttl <secs>] [--json]
  inspect [<resource_id>] [--notes] [--json]
  expire  [--json]

Note: When --holder is omitted, it defaults to git user.name (or USER/USERNAME, falling back to \"agent\").
Note: --ttl accepts a positive integer (>= 1 second); --ttl-secs is accepted as an alias.
Note: Advisory leases coordinate parallel sessions and do not bypass Git `.lock` files.";

const GIT_LEASE_HELP: &str = "\
Usage: git lease <grant|release|inspect|list|expire> [options]

Manage advisory durable resource leases for multi-session repository coordination:
  grant   <resource_id> --holder <name> [--ttl <secs>] [--json]
  release <resource_id> --holder <name> [--json]
  inspect [<resource_id>] [--notes] [--json]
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
        "inspect" => lease_inspect(rest, false),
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
        "renew" => intent_renew(rest),
        "check" => intent_check(rest),
        "grant" => lease_grant(rest),
        "inspect" => lease_inspect(rest, true),
        "expire" => lease_expire(rest),
        "release" => unified_release(rest),
        "list" => unified_list(rest, intent_list_default),
        other => Err(CliError::Usage(format!(
            "unknown `arks lease` subcommand `{other}` (expected acquire|renew|check|grant|release|list|inspect|expire)"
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

fn parse_positive_ttl(raw: &str, flag: &str) -> CliResult<u64> {
    let secs: u64 = raw
        .parse()
        .map_err(|_| CliError::Usage(format!("invalid --ttl seconds: {flag} `{raw}`")))?;
    if secs == 0 {
        return Err(CliError::Usage(format!(
            "invalid --ttl seconds: {flag} must be at least 1 second (got 0)"
        )));
    }
    Ok(secs)
}

fn validate_durable_resource_id(raw: &str) -> CliResult<()> {
    const ALLOWED_NAMESPACES: &[&str] = &[
        "path",
        "symbol",
        "change",
        "ref",
        "refns",
        "index",
        "lane",
        "domain",
        "hook",
        "maint",
        "agent",
        "seq",
        "config",
        "obj",
        "shallow",
        "pack",
        "ci",
        "net",
        "lfs",
        "perf",
        "misc",
        "toctou",
        "worktree",
        "submodule",
        "lease",
    ];
    if raw.is_empty() || raw.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CliError::Usage(format!(
            "invalid resource_id `{raw}`: must use `<namespace>:<target>` with no whitespace (e.g., `path:src/lib.rs`, `symbol:src/lib.rs#fn:main`, `change:<uid>`, `ref:refs/heads/main`)"
        )));
    }
    let Some((ns, rest)) = raw.split_once(':') else {
        return Err(CliError::Usage(format!(
            "invalid resource_id `{raw}`: expected `<namespace>:<target>` (e.g., `path:...`, `symbol:...`, `change:...`, `ref:...`)"
        )));
    };
    if rest.is_empty() || !ALLOWED_NAMESPACES.contains(&ns) {
        return Err(CliError::Usage(format!(
            "invalid resource_id `{raw}`: unsupported or empty namespace `{ns}` (expected one of: path, symbol, change, ref, refns, index, lane, domain, hook, maint, agent, ...)"
        )));
    }
    match ns {
        "path" => {
            validate_rel_prefix(rest).map_err(|e| CliError::Usage(e.to_string()))?;
        }
        "symbol" => {
            intent_symbol(rest).map_err(|e| CliError::Usage(e.to_string()))?;
        }
        "change"
            if !rest
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')) =>
        {
            return Err(CliError::Usage(format!(
                "invalid change resource_id `{raw}`"
            )));
        }
        _ => {}
    }
    Ok(())
}

fn current_epoch_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| u64::try_from(d.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn check_intent_overlap_for_resource(
    istore: &IntentLeaseStore,
    resource: &str,
    holder: &str,
) -> CliResult<()> {
    let now = current_epoch_ms();
    if let Some(p) = resource.strip_prefix("path:") {
        istore
            .check_conflicts_full_at(holder, &[p.to_string()], &[], None, now)
            .map_err(lease_err)?;
    } else if let Some(sym) = resource.strip_prefix("symbol:") {
        istore
            .check_conflicts_full_at(holder, &[], &[sym.to_string()], None, now)
            .map_err(lease_err)?;
    } else if let Some(chg) = resource.strip_prefix("change:") {
        istore
            .check_conflicts_full_at(holder, &[], &[], Some(chg), now)
            .map_err(lease_err)?;
    } else {
        for rec in istore.active_at(now) {
            if rec.holder != holder && rec.resource_id == resource {
                return Err(lease_err(LeaseError::AlreadyHeld {
                    resource_id: rec.resource_id,
                    holder: rec.holder,
                }));
            }
        }
    }
    Ok(())
}

fn check_durable_overlap_for_intent(
    dstore: &DurableLeaseStore,
    intent_kind: &str,
    target: &str,
    holder: &str,
) -> CliResult<()> {
    let candidate = match intent_kind {
        "path" => format!("path:{target}"),
        "symbol" => format!("symbol:{target}"),
        "change" => format!("change:{target}"),
        _ => return Ok(()),
    };
    for rec in dstore.manager().list() {
        if rec.holder == holder {
            continue;
        }
        if rec.resource_id == candidate {
            return Err(lease_err(LeaseError::AlreadyHeld {
                resource_id: rec.resource_id.clone(),
                holder: rec.holder.clone(),
            }));
        }
        if intent_kind == "path"
            && let Some(existing_p) = rec.resource_id.strip_prefix("path:")
            && arks_lease::path_prefixes_overlap(existing_p, target)
        {
            return Err(lease_err(LeaseError::AlreadyHeld {
                resource_id: rec.resource_id.clone(),
                holder: rec.holder.clone(),
            }));
        }
    }
    Ok(())
}

fn lease_grant(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!("Usage: arks lease grant <resource_id> --holder <name> [--ttl <secs>] [--json]");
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
            "usage: arks lease grant <resource_id> --holder <name> [--ttl <secs>] [--json]".into(),
        )
    })?;
    if pos.len() > 1 {
        return Err(CliError::Usage(format!(
            "unexpected extra argument `{}` (hint: resource_id must be a single `<namespace>:<target>` token)",
            pos[1]
        )));
    }
    validate_durable_resource_id(resource)?;
    let holder = take_opt(args, "--holder").ok_or_else(|| {
        CliError::Usage(
            "usage: arks lease grant <resource_id> --holder <name> [--ttl <secs>] [--json]".into(),
        )
    })?;
    let ttl_secs: u64 = if let Some(val) = take_opt(args, "--ttl") {
        parse_positive_ttl(val, "--ttl")?
    } else if let Some(val) = take_opt(args, "--ttl-secs") {
        parse_positive_ttl(val, "--ttl-secs")?
    } else {
        DEFAULT_TTL_SECS
    };
    let repo = open_repo()?;
    let _cross_locks = acquire_cross_store_lease_locks(repo.common_dir()).map_err(lease_err)?;
    let istore = IntentLeaseStore::open(repo.common_dir()).map_err(lease_err)?;
    check_intent_overlap_for_resource(&istore, resource, holder)?;

    let mut store = DurableLeaseStore::open(repo.common_dir()).map_err(lease_err)?;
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

fn lease_inspect(args: &[String], include_intent: bool) -> CliResult<()> {
    if wants_help(args) {
        println!("Usage: arks lease inspect [<resource_id>] [--notes] [--json]");
        return Ok(());
    }
    let json = take_flag(args, "--json");
    let show_notes = take_flag(args, "--notes");
    if args
        .iter()
        .any(|a| a.starts_with('-') && !matches!(a.as_str(), "--json" | "--notes"))
    {
        return Err(CliError::Usage(
            "usage: arks lease inspect [<resource_id>] [--notes] [--json]".into(),
        ));
    }
    let pos: Vec<&str> = args
        .iter()
        .filter(|a| !a.starts_with('-'))
        .map(String::as_str)
        .collect();
    let repo = open_repo()?;
    let mut store = DurableLeaseStore::open(repo.common_dir()).map_err(lease_err)?;
    store.manager_mut().expire_due();
    store.save().map_err(lease_err)?;
    let intent_active = if include_intent {
        IntentLeaseStore::open(repo.common_dir())
            .map(|s| s.list_active())
            .unwrap_or_default()
    } else {
        Vec::new()
    };
    if json {
        if let Some(id) = pos.first() {
            let val = match store.manager().inspect(id) {
                Some(rec) => serde_json::json!({
                    "resource_id": rec.resource_id,
                    "holder": rec.holder,
                    "expires_at_ms": rec.expires_at_ms
                }),
                None => match intent_active.iter().find(|r| r.resource_id == *id) {
                    Some(rec) => serde_json::json!({
                        "kind": "intent",
                        "resource_id": rec.resource_id,
                        "holder": rec.holder,
                        "lane": rec.lane,
                        "journal_epoch": rec.journal_epoch,
                        "expires_at_ms": rec.expires_at_ms,
                        "intent_summary": rec.intent_summary
                    }),
                    None => serde_json::Value::Null,
                },
            };
            println!(
                "{}",
                serde_json::to_string_pretty(&val).map_err(|e| CliError::Msg(e.to_string()))?
            );
        } else {
            let mut items: Vec<serde_json::Value> = store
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
            for rec in &intent_active {
                items.push(serde_json::json!({
                    "kind": "intent",
                    "resource_id": rec.resource_id,
                    "holder": rec.holder,
                    "lane": rec.lane,
                    "journal_epoch": rec.journal_epoch,
                    "expires_at_ms": rec.expires_at_ms,
                    "intent_summary": rec.intent_summary
                }));
            }
            println!(
                "{}",
                serde_json::to_string_pretty(&items).map_err(|e| CliError::Msg(e.to_string()))?
            );
        }
        return Ok(());
    }
    if let Some(id) = pos.first() {
        if let Some(rec) = store.manager().inspect(id) {
            print_record(rec);
        } else if let Some(rec) = intent_active.iter().find(|r| r.resource_id == *id) {
            let lane_col = rec
                .lane
                .as_deref()
                .map(|l| format!("\tlane={l}"))
                .unwrap_or_default();
            println!(
                "{}\tholder={}\tepoch={}{lane_col}\texpires_at_ms={}\t{}",
                rec.resource_id,
                rec.holder,
                rec.journal_epoch,
                rec.expires_at_ms,
                rec.intent_summary
            );
        } else {
            println!("no lease for {id}");
        }
        return Ok(());
    }
    let list = store.manager().list();
    if list.is_empty() && intent_active.is_empty() {
        println!("no active leases");
    } else {
        for rec in list {
            print_record(rec);
        }
        for rec in &intent_active {
            let lane_col = rec
                .lane
                .as_deref()
                .map(|l| format!("\tlane={l}"))
                .unwrap_or_default();
            println!(
                "{}\tholder={}\tepoch={}{lane_col}\texpires_at_ms={}\t{}",
                rec.resource_id,
                rec.holder,
                rec.journal_epoch,
                rec.expires_at_ms,
                rec.intent_summary
            );
        }
    }
    if show_notes {
        println!(
            "note: AGENT-003 — on AlreadyHeld, wait/backoff with jitter; blind herds amplify lock storms (M13 lease coordination)"
        );
        println!(
            "note: LOCK-002 — TTL fencing: `arks lease expire` reclaims due leases before grant (lease ≠ skip Git locks)"
        );
        println!(
            "note: WT-001/SUB-001/AGENT-007 — use domain:worktree:<id> / domain:submodule:<path> for cross-domain leases; composition does not invent lock dialects"
        );
        println!(
            "note: HOOK-001/HOOK-006 — hook:critical budgets coordinate sync critical sections; no invented async hook runners"
        );
        println!(
            "note: PACK-004/MAINT-003 — maint:gc leases coordinate writers vs gc/repack; gc --prune=now / --force run as in git (CORR-001/CORR-002 compat)"
        );
        // M20 Cd-4 differentiate honesty (bucket B / G18).
        println!(
            "note: AGENT-001 — shared checkout as blackboard needs exclusive agent:blackboard lease; do not use one WT as message bus"
        );
        println!(
            "note: AGENT-010 — tooling must classify AlreadyHeld / lock fatals (wait/backoff) vs true errors; do not blind-retry all nonzeros"
        );
        println!(
            "note: AGENT-011 — parallel formatters need index:paths:formatter (or path-set) lease; lease ≠ skip index.lock"
        );
        println!(
            "note: REF-002 — packed-refs global lock storms: coordinate with refns:packed-refs lease before pack-refs writers"
        );
        println!(
            "note: REF-004 — multi-ref transactions: hold refns:txn:multi before prepare; abort-all honesty retained"
        );
        println!(
            "note: REF-008 — symref vs tip races: hold refns:HEAD (or branch tip refns) before retarget/commit"
        );
        println!(
            "note: REF-010 — concurrent identical new-ref creates: exclusive refns:refs/heads/<name> before create"
        );
        println!(
            "note: IDX-003 — prefer private GIT_INDEX_FILE + index:private:<agent> lease; do not share default index across agents"
        );
        println!(
            "note: IDX-007 — parallel same-path add: exclusive index:paths:same (or path) lease; still honor index.lock"
        );
        println!(
            "note: SEQ-005 — dual conflict resolution: exclusive seq:conflict:<path> lease; do not dual-edit conflict markers"
        );
        println!(
            "note: WT-003 — worktree prune vs live agent: exclusive domain:worktree:prune before prune; lease ≠ skip locks"
        );
        println!(
            "note: MAINT-001 — background maintenance vs agents: exclusive maint:background; foreground still honors Git locks"
        );
        // M20 Cd-5 differentiate honesty (bucket B / G18).
        println!(
            "note: AGENT-008 — sync policy-hook latency: exclusive hook:policy lease before policy pre-commit; no invented async runners"
        );
        println!(
            "note: AGENT-009 — bare-as-only-channel: partition with refns:refs/heads/agents/ plus bare coord lease; do not stampede bare tip locks"
        );
        println!(
            "note: AGENT-012 — secret-scan hook × N: exclusive hook:secret-scan lease; lease ≠ skip Git locks"
        );
        println!(
            "note: REF-005 — multi-ref reader subset: hold refns:txn:snapshot before multi-update finish; reader honesty not invented snapshot bytes"
        );
        println!(
            "note: REF-014 — remote-tracking fan-in: exclusive refns:refs/remotes/ (or packed-refs) lease before parallel fetch writers"
        );
        println!(
            "note: REF-015 — multi-push same tip: exclusive refns:receive-pack (or tip refns) before push; CAS/lock still honored"
        );
        println!(
            "note: IDX-009 — long hook holds index: compose hook:critical + index:paths:default; still honor index.lock"
        );
        println!(
            "note: IDX-012 — per-worktree index vs shared tip: index:paths:worktree lease; tip CAS/refns still separate"
        );
        println!(
            "note: WT-007 — shared hooks across worktrees: exclusive domain:worktree:hooks before shared pre-commit storm"
        );
        println!(
            "note: WT-008 — concurrent worktree add name collision: exclusive domain:worktree:add before add; lease ≠ skip admin locks"
        );
        println!(
            "note: CFG-001 — concurrent config rewrite: exclusive config:local lease; do not invent config.lock dialect; lease ≠ skip Git locks"
        );
        println!(
            "note: TOCTOU-001 — status-then-commit race: lease-before-lock (toctou:status-commit); do not invent porcelain snapshot transactions"
        );
        // M20 Cd-6 differentiate honesty (bucket B / G18).
        println!(
            "note: HOOK-004 — server update/pre-receive serialization: exclusive hook:update lease; no invented async runners"
        );
        println!(
            "note: CFG-003 — concurrent global/user config: exclusive config:global lease; do not invent config.lock dialect"
        );
        println!(
            "note: REF-019 — worktree-private vs common refs: exclusive refns:common before shared tip moves"
        );
        println!(
            "note: REF-023 — branch rename under writers: exclusive refns:rename before branch -m; tip locks still honored"
        );
        println!(
            "note: OBJ-002 — loose object write herd: exclusive obj:loose:write lease before fan-out storms"
        );
        println!(
            "note: OBJ-003 — object write before reachable ref vs prune: exclusive obj:write-before-ref; maint:gc honesty retained"
        );
        println!(
            "note: SUB-002 — concurrent submodule update same path: exclusive domain:submodule:update lease"
        );
        println!(
            "note: SUB-004 — recursive submodule status storm: exclusive domain:submodule:status lease"
        );
        println!(
            "note: SUB-007 — parallel clone into .git/modules: exclusive domain:submodule:modules lease"
        );
        println!(
            "note: TOCTOU-002 — tip read then update without CAS: lease-before-lock (toctou:tip-cas); prefer expected OID"
        );
        println!(
            "note: TOCTOU-006 — fetch then rebase without onto CAS: exclusive toctou:fetch-rebase lease"
        );
        println!(
            "note: MISC-004 — parallel clean -fdx vs writers: exclusive misc:clean lease; lease ≠ skip Git locks"
        );
        // M20 Cd-7 differentiate honesty (bucket B / G18).
        println!(
            "note: MISC-010 — shared author/committer env races: exclusive misc:identity-env lease before identity-sensitive writes"
        );
        println!(
            "note: MISC-015 — parallel worktree add from bare: exclusive domain:worktree:add-from-bare lease"
        );
        println!(
            "note: MISC-016 — huge update-ref --stdin batches: exclusive refns:txn:stdin lease; tip locks still honored"
        );
        println!(
            "note: SUB-010 — deinit vs build in path: exclusive domain:submodule:deinit lease"
        );
        println!(
            "note: SHAL-002 — partial-clone promisor queue pileup: exclusive shallow:promisor lease; no absolute PERF SLO"
        );
        println!(
            "note: PACK-007 — promisor demand-fetch races: exclusive pack:promisor:fetch lease"
        );
        println!("note: CI-003 — shared fixture bare push CAS: exclusive ci:fixture-bare lease");
        println!(
            "note: CI-004 — bot temp-branch namespace: exclusive refns:refs/heads/bot/ partition lease"
        );
        println!(
            "note: NET-001 — parallel fetch same remote: exclusive net:fetch:origin lease; packed-refs still honored"
        );
        println!(
            "note: NET-002 — parallel push same branch: exclusive net:push:branch lease; tip locks still honored"
        );
        println!(
            "note: NET-007 — credential helper stampede: exclusive net:credential lease honesty; no invented helper protocol"
        );
        println!(
            "note: LFS-002 — LFS content lock ≠ Git index.lock: exclusive lfs:path-lock honesty; do not confuse lock dialects"
        );
        // M20 Cd-8 differentiate honesty (bucket B leftovers / G18). Absolute PERF SLOs remain M14/G19.
        println!(
            "note: PERF-001 — single-writer lock ceiling herds: exclusive perf:lock:serialize lease; no absolute ms SLO"
        );
        println!(
            "note: PERF-002 — status walk storms: exclusive perf:status:walk lease; no absolute ms SLO"
        );
        println!(
            "note: PERF-003 — fsmonitor single-WD backlog: exclusive perf:fsmonitor lease; no invented daemon"
        );
        println!(
            "note: PERF-004 — commit-graph rewrite vs walks: exclusive perf:commit-graph lease"
        );
        println!("note: PERF-005 — loose object explosion lag: exclusive perf:loose:burst lease");
        println!(
            "note: PERF-006 — process-spawn herd: exclusive perf:process:spawn lease; no absolute ms SLO"
        );
        println!("note: PERF-007 — pack mmap thrash readers: exclusive perf:pack:mmap lease");
        println!("note: PERF-008 — parallel blame: exclusive perf:blame lease; no absolute ms SLO");
        println!("note: PERF-009 — parallel grep: exclusive perf:grep lease; no absolute ms SLO");
        println!(
            "note: PERF-010 — parallel diff --stat herd: exclusive perf:diff:stat lease; no absolute ms SLO"
        );
        println!(
            "note: CFG-002 — includeIf TOCTOU: exclusive config:includeIf lease; do not invent config.lock dialect"
        );
        println!(
            "note: AGENT-004 — cross-host NFS: agent:nfs:refuse honesty — do not green multi-host shared WT on NFS"
        );
        println!(
            "note: advisory leases coordinate parallel sessions and do not bypass Git .lock files"
        );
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
        return lease_inspect(&["--json".to_string()], false);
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
            "Usage: arks lease acquire (--path <prefix> | --symbol <file#kind:name> | --change <uid>) [--holder <name>] [--lane <name>] [--ttl <secs>] [--intent <text>] [--take-hunks] [--json]"
        );
        println!(
            "Note: When --holder is omitted, defaults to git user.name (or USER/USERNAME, falling back to \"agent\")."
        );
        println!(
            "Note: --ttl accepts a positive integer (>= 1 second; default: {DEFAULT_INTENT_TTL_SECS}s; --ttl-secs alias accepted)."
        );
        return Ok(());
    }
    let mut path_arg: Option<String> = None;
    let mut symbol_arg: Option<String> = None;
    let mut change_arg: Option<String> = None;
    let mut holder = default_actor();
    let mut lane_arg: Option<String> = None;
    let mut ttl_secs: u64 = DEFAULT_INTENT_TTL_SECS;
    let mut summary = String::new();
    let mut take_hunks = false;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--path" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --path".into()))?;
            path_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--path=") {
            path_arg = Some(val.to_string());
            i += 1;
        } else if a == "--symbol" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --symbol".into()))?;
            symbol_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--symbol=") {
            symbol_arg = Some(val.to_string());
            i += 1;
        } else if a == "--change" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --change".into()))?;
            change_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--change=") {
            change_arg = Some(val.to_string());
            i += 1;
        } else if a == "--holder" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --holder".into()))?;
            holder = val.clone();
            i += 2;
        } else if let Some(val) = a.strip_prefix("--holder=") {
            holder = val.to_string();
            i += 1;
        } else if a == "--lane" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --lane".into()))?;
            lane_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--lane=") {
            lane_arg = Some(val.to_string());
            i += 1;
        } else if matches!(a, "--ttl" | "--ttl-secs") {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage(format!("missing value for {a}")))?;
            ttl_secs = parse_positive_ttl(val, a)?;
            i += 2;
        } else if let Some(val) = a
            .strip_prefix("--ttl=")
            .or_else(|| a.strip_prefix("--ttl-secs="))
        {
            let flag = if a.starts_with("--ttl-secs=") {
                "--ttl-secs"
            } else {
                "--ttl"
            };
            ttl_secs = parse_positive_ttl(val, flag)?;
            i += 1;
        } else if a == "--intent" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --intent".into()))?;
            summary = val.clone();
            i += 2;
        } else if let Some(val) = a.strip_prefix("--intent=") {
            summary = val.to_string();
            i += 1;
        } else if a == "--take-hunks" {
            take_hunks = true;
            i += 1;
        } else if a == "--json" {
            json_out = true;
            i += 1;
        } else if a.starts_with('-') {
            return Err(CliError::Usage(format!("unsupported option: {a}")));
        } else {
            i += 1;
        }
    }

    if let Some(ref lane) = lane_arg {
        arks_kinetic::validate_lane_name(lane).map_err(|e| CliError::Usage(e.to_string()))?;
    }
    if take_hunks && lane_arg.is_none() {
        return Err(CliError::Usage(
            "`--take-hunks` requires `--lane <name>`".into(),
        ));
    }

    let selected = usize::from(path_arg.is_some())
        + usize::from(symbol_arg.is_some())
        + usize::from(change_arg.is_some());
    if selected != 1 {
        return Err(CliError::Usage(
            "usage: arks lease acquire (--path <prefix> | --symbol <file#kind:name> | --change <uid>) [--holder <name>] [--lane <name>] [--ttl <secs>] [--intent <text>] [--take-hunks] [--json]"
                .into(),
        ));
    }

    let repo = open_repo()?;
    if let Some(ref lane) = lane_arg {
        arks_kinetic::load_lane(repo.common_dir(), lane).map_err(|_| {
            CliError::NotFound(format!(
                "lane `{lane}` does not exist; create it first with `arks lane create {lane}`"
            ))
        })?;
    }
    let ws_id = crate::cmd::kinetic::colocated::workspace_id_for_repo(&repo);
    let _wt_lock = if take_hunks && lane_arg.is_some() {
        Some(
            arks_kinetic::acquire_worktree_lock(
                repo.common_dir(),
                &arks_kinetic::worktree_id_for_repo(&repo),
                "lease acquire",
            )
            .map_err(|e| CliError::Msg(e.to_string()))?,
        )
    } else {
        None
    };

    let cross_locks = acquire_cross_store_lease_locks(repo.common_dir()).map_err(lease_err)?;
    let mut dstore = DurableLeaseStore::open(repo.common_dir()).map_err(lease_err)?;
    dstore.manager_mut().expire_due();
    let _ = dstore.save();
    let mut store =
        IntentLeaseStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;

    let kstore = KineticStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let (mut heads, mut view) = kstore
        .journal()
        .current_view()
        .map_err(|e| CliError::Msg(e.to_string()))?;
    let next_epoch = view.lease_epoch.saturating_add(1);

    let rec = if let Some(p) = path_arg {
        let norm = validate_rel_prefix(&p).map_err(|e| CliError::Usage(e.to_string()))?;
        check_durable_overlap_for_intent(&dstore, "path", &norm, &holder)?;
        store
            .acquire_path_with_lane(
                &p,
                &holder,
                &ws_id,
                next_epoch,
                Duration::from_secs(ttl_secs),
                summary,
                lane_arg.clone(),
            )
            .map_err(lease_err)?
    } else if let Some(sym) = symbol_arg {
        let norm = intent_symbol(&sym).map_err(|e| CliError::Usage(e.to_string()))?;
        let sym_target = norm.strip_prefix("symbol:").unwrap_or(&norm);
        check_durable_overlap_for_intent(&dstore, "symbol", sym_target, &holder)?;
        store
            .acquire_symbol_with_lane(
                &sym,
                &holder,
                &ws_id,
                next_epoch,
                Duration::from_secs(ttl_secs),
                summary,
                lane_arg.clone(),
            )
            .map_err(lease_err)?
    } else if let Some(c) = change_arg {
        check_durable_overlap_for_intent(&dstore, "change", &c, &holder)?;
        store
            .acquire_change_with_lane(
                &c,
                &holder,
                &ws_id,
                next_epoch,
                Duration::from_secs(ttl_secs),
                summary,
                lane_arg.clone(),
            )
            .map_err(lease_err)?
    } else {
        return Err(CliError::Usage(
            "usage: arks lease acquire (--path <prefix> | --symbol <file#kind:name> | --change <uid>) [--holder <name>] [--lane <name>] [--ttl <secs>] [--intent <text>] [--json]"
                .into(),
        ));
    };

    store.save().map_err(|e| CliError::Msg(e.to_string()))?;
    drop(cross_locks);

    let rollback_intent = || {
        let _ = IntentLeaseStore::open(repo.common_dir()).and_then(|mut s| {
            s.release(&rec.resource_id, &holder)?;
            s.save()
        });
    };

    let mut taken_files: usize = 0;
    let mut taken_hunks: usize = 0;
    if take_hunks && let Some(ref lane) = rec.lane {
        match arks_kinetic::takeover_lane_scope(
            &repo,
            &kstore,
            lane,
            &rec.resource_id,
            &holder,
            &ws_id,
        ) {
            Ok((tf, th)) => {
                taken_files = tf;
                taken_hunks = th;
            }
            Err(e) => {
                rollback_intent();
                return Err(CliError::Msg(e.to_string()));
            }
        }
        if taken_files > 0 || taken_hunks > 0 {
            match kstore.journal().current_view() {
                Ok((fresh_heads, fresh_view)) => {
                    heads = fresh_heads;
                    view = fresh_view;
                }
                Err(e) => {
                    rollback_intent();
                    return Err(CliError::Msg(e.to_string()));
                }
            }
        }
    }

    view.lease_epoch = view.lease_epoch.max(next_epoch);
    if let Err(e) = kstore.journal().commit_op(
        heads,
        &view,
        &holder,
        &ws_id,
        vec!["arks".into(), "lease".into(), "acquire".into()],
        format!("acquire intent lease {}", rec.resource_id),
    ) {
        rollback_intent();
        return Err(CliError::Msg(e.to_string()));
    }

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
                "intent_summary": rec.intent_summary,
                "lane": rec.lane,
                "taken_files": taken_files,
                "taken_hunks": taken_hunks
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let lane_suffix = rec
            .lane
            .as_deref()
            .map(|l| format!(", lane={l}"))
            .unwrap_or_default();
        let take_suffix = if take_hunks {
            format!(", taken_files={taken_files}, taken_hunks={taken_hunks}")
        } else {
            String::new()
        };
        println!(
            "Granted intent lease {} to {} (epoch={}{lane_suffix}{take_suffix})",
            rec.resource_id, rec.holder, rec.journal_epoch
        );
    }
    Ok(())
}

fn intent_renew(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!(
            "Usage: arks lease renew (--path <prefix> | --symbol <file#kind:name> | --change <uid>) [--holder <name>] [--lane <name>] [--ttl <secs>] [--json]"
        );
        return Ok(());
    }
    let mut path_arg: Option<String> = None;
    let mut symbol_arg: Option<String> = None;
    let mut change_arg: Option<String> = None;
    let mut holder = default_actor();
    let mut lane_arg: Option<String> = None;
    let mut ttl_secs: u64 = DEFAULT_INTENT_TTL_SECS;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--path" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --path".into()))?;
            path_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--path=") {
            path_arg = Some(val.to_string());
            i += 1;
        } else if a == "--symbol" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --symbol".into()))?;
            symbol_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--symbol=") {
            symbol_arg = Some(val.to_string());
            i += 1;
        } else if a == "--change" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --change".into()))?;
            change_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--change=") {
            change_arg = Some(val.to_string());
            i += 1;
        } else if a == "--holder" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --holder".into()))?;
            holder = val.clone();
            i += 2;
        } else if let Some(val) = a.strip_prefix("--holder=") {
            holder = val.to_string();
            i += 1;
        } else if a == "--lane" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --lane".into()))?;
            lane_arg = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--lane=") {
            lane_arg = Some(val.to_string());
            i += 1;
        } else if matches!(a, "--ttl" | "--ttl-secs") {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage(format!("missing value for {a}")))?;
            ttl_secs = parse_positive_ttl(val, a)?;
            i += 2;
        } else if let Some(val) = a
            .strip_prefix("--ttl=")
            .or_else(|| a.strip_prefix("--ttl-secs="))
        {
            let flag = if a.starts_with("--ttl-secs=") {
                "--ttl-secs"
            } else {
                "--ttl"
            };
            ttl_secs = parse_positive_ttl(val, flag)?;
            i += 1;
        } else if a == "--json" {
            json_out = true;
            i += 1;
        } else if a.starts_with('-') {
            return Err(CliError::Usage(format!("unsupported option: {a}")));
        } else {
            i += 1;
        }
    }

    if let Some(ref lane) = lane_arg {
        arks_kinetic::validate_lane_name(lane).map_err(|e| CliError::Usage(e.to_string()))?;
    }

    let selected = usize::from(path_arg.is_some())
        + usize::from(symbol_arg.is_some())
        + usize::from(change_arg.is_some());
    if selected != 1 {
        return Err(CliError::Usage(
            "usage: arks lease renew (--path <prefix> | --symbol <file#kind:name> | --change <uid>) [--holder <name>] [--lane <name>] [--ttl <secs>] [--json]"
                .into(),
        ));
    }

    let repo = open_repo()?;
    let mut store =
        IntentLeaseStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    let ttl = Duration::from_secs(ttl_secs);
    let rec = if let Some(p) = path_arg {
        store.renew_path(&p, &holder, lane_arg.clone(), ttl)
    } else if let Some(sym) = symbol_arg {
        store.renew_symbol(&sym, &holder, lane_arg.clone(), ttl)
    } else if let Some(c) = change_arg {
        store.renew_change(&c, &holder, lane_arg.clone(), ttl)
    } else {
        unreachable!()
    }
    .map_err(lease_err)?;

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "kind": "intent",
                "status": "renewed",
                "resource_id": rec.resource_id,
                "holder": rec.holder,
                "workspace_id": rec.workspace_id,
                "journal_epoch": rec.journal_epoch,
                "expires_at_ms": rec.expires_at_ms,
                "intent_summary": rec.intent_summary,
                "lane": rec.lane
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        let lane_suffix = rec
            .lane
            .as_deref()
            .map(|l| format!(", lane={l}"))
            .unwrap_or_default();
        println!(
            "Renewed intent lease {} for {} (epoch={}{lane_suffix})",
            rec.resource_id, rec.holder, rec.journal_epoch
        );
    }
    Ok(())
}

#[derive(Debug, serde::Deserialize)]
struct RemoteLeaseCheckResponse {
    #[serde(default)]
    ok: Option<bool>,
    #[serde(default)]
    conflicts: Option<bool>,
    #[serde(default)]
    diagnostics: Vec<serde_json::Value>,
}

enum RemoteLeaseCheckOutcome {
    Clear {
        endpoint: String,
    },
    Conflict {
        endpoint: String,
        status: u16,
        diagnostics: Vec<serde_json::Value>,
    },
}

fn sanitize_endpoint_for_output(url: &str) -> String {
    let without_qf = url.split(['?', '#']).next().unwrap_or(url);
    let Some((scheme, rest)) = without_qf.split_once("://") else {
        return without_qf.to_string();
    };
    let (authority, path) = match rest.find('/') {
        Some(idx) => rest.split_at(idx),
        None => (rest, ""),
    };
    let clean_authority = authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority);
    format!("{scheme}://{clean_authority}{path}")
}

fn is_valid_port(port: &str) -> bool {
    !port.is_empty() && port.bytes().all(|b| b.is_ascii_digit()) && port.parse::<u16>().is_ok()
}

fn parse_and_check_loopback_authority(authority: &str) -> CliResult<bool> {
    if authority.is_empty() {
        return Err(CliError::Usage(
            "lease endpoint URL must include a valid host".into(),
        ));
    }
    if authority.contains('@') {
        return Err(CliError::Usage(
            "lease endpoint URL must not contain userinfo (`@`)".into(),
        ));
    }
    if authority.contains('\\') {
        return Err(CliError::Usage(
            "lease endpoint URL authority contains invalid backslash".into(),
        ));
    }
    if let Some(after_bracket) = authority.strip_prefix('[') {
        let Some((inside, rest)) = after_bracket.split_once(']') else {
            return Err(CliError::Usage(
                "lease endpoint URL has malformed IPv6 host".into(),
            ));
        };
        if inside.is_empty() {
            return Err(CliError::Usage(
                "lease endpoint URL has empty IPv6 host".into(),
            ));
        }
        if !rest.is_empty() && !rest.strip_prefix(':').is_some_and(is_valid_port) {
            return Err(CliError::Usage(
                "lease endpoint URL has invalid port".into(),
            ));
        }
        return Ok(inside == "::1");
    }
    let (host, port_ok) = match authority.split_once(':') {
        Some((h, p)) => (h, is_valid_port(p)),
        None => (authority, true),
    };
    if host.is_empty() || !port_ok {
        return Err(CliError::Usage(
            "lease endpoint URL must include a valid host and port".into(),
        ));
    }
    Ok(host == "127.0.0.1" || host.eq_ignore_ascii_case("localhost"))
}

fn normalize_lease_check_endpoint(raw: &str) -> CliResult<String> {
    if raw.chars().any(char::is_control) {
        return Err(CliError::Usage(
            "lease endpoint URL must not contain control characters".into(),
        ));
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return Err(CliError::Usage(
            "lease endpoint URL must not be empty".into(),
        ));
    }
    if trimmed.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CliError::Usage(
            "lease endpoint URL must not contain whitespace or control characters".into(),
        ));
    }
    if trimmed.contains('?') || trimmed.contains('#') {
        return Err(CliError::Usage(
            "lease endpoint URL must not contain query (`?`) or fragment (`#`) components".into(),
        ));
    }
    let Some((scheme_raw, rest)) = trimmed.split_once("://") else {
        return Err(CliError::Usage(
            "lease endpoint URL must use https:// (or http:// for loopback only)".into(),
        ));
    };
    let scheme = scheme_raw.to_ascii_lowercase();
    if scheme != "http" && scheme != "https" {
        return Err(CliError::Usage(
            "lease endpoint URL must use https:// (or http:// for loopback only)".into(),
        ));
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    let is_loopback = parse_and_check_loopback_authority(authority)?;
    if scheme == "http" && !is_loopback {
        return Err(CliError::Usage(
            "plaintext http:// lease endpoints are only allowed for explicit loopback hosts (127.0.0.1, localhost, [::1]); use https:// for remote endpoints"
                .into(),
        ));
    }
    if arks_net::url_host(trimmed).is_empty() {
        return Err(CliError::Usage(
            "lease endpoint URL must include a valid host".into(),
        ));
    }
    let base = trimmed.trim_end_matches('/');
    if base.ends_with("/api/v1/lease/check") {
        Ok(base.to_string())
    } else {
        Ok(format!("{base}/api/v1/lease/check"))
    }
}

fn validate_lease_token(token: &str) -> CliResult<String> {
    if token.trim().is_empty() {
        return Err(CliError::Usage(
            "lease bearer token must not be empty or whitespace-only".into(),
        ));
    }
    if !token.bytes().all(|b| b.is_ascii_graphic()) {
        return Err(CliError::Usage(
            "lease bearer token must contain only printable ASCII graphic characters".into(),
        ));
    }
    Ok(token.to_string())
}

fn resolve_remote_lease_endpoint(cli_opt: Option<&str>, cfg: &ConfigSet) -> Option<String> {
    if let Some(raw) = cli_opt {
        return Some(raw.to_string());
    }
    if let Ok(raw) = std::env::var("ARKS_LEASE_ENDPOINT")
        && !raw.trim().is_empty()
    {
        return Some(raw);
    }
    if let Some(raw) = cfg.get("arks.lease.endpoint")
        && !raw.trim().is_empty()
    {
        return Some(raw);
    }
    None
}

fn resolve_remote_lease_token(cli_opt: Option<&str>) -> CliResult<Option<String>> {
    if let Some(raw) = cli_opt {
        return Ok(Some(validate_lease_token(raw)?));
    }
    if let Ok(raw) = std::env::var("ARKS_LEASE_TOKEN")
        && !raw.is_empty()
    {
        return Ok(Some(validate_lease_token(&raw)?));
    }
    Ok(None)
}

fn check_remote_lease_endpoint(
    raw_endpoint: &str,
    token: Option<&str>,
    cfg: &ConfigSet,
    holder: &str,
    norm_paths: &[String],
    norm_symbols: &[String],
    change: Option<&str>,
) -> CliResult<RemoteLeaseCheckOutcome> {
    let target_url = normalize_lease_check_endpoint(raw_endpoint)?;
    let safe_url = sanitize_endpoint_for_output(&target_url);

    let timeout = Duration::from_secs(REMOTE_LEASE_TIMEOUT_SECS);
    let agent = arks_net::HttpsPolicy::resolve(cfg)
        .agent_config_builder(arks_net::url_host(&target_url))
        .map_err(|e| CliError::Msg(format!("remote lease HTTP policy error: {e}")))?
        .max_redirects(0)
        .timeout_connect(Some(timeout))
        .timeout_per_read(Some(timeout))
        .timeout_per_write(Some(timeout))
        .timeout_global(Some(timeout))
        .user_agent(concat!("arks/", env!("CARGO_PKG_VERSION")))
        .http_status_as_error(false)
        .build()
        .new_agent();

    let payload = serde_json::json!({
        "holder": holder,
        "paths": norm_paths,
        "symbols": norm_symbols,
        "change": change,
    });
    let body_bytes =
        serde_json::to_vec(&payload).map_err(|e| CliError::Msg(format!("encode JSON: {e}")))?;

    let mut req = agent
        .post(&target_url)
        .header("Accept", "application/json")
        .header("Content-Type", "application/json")
        .header("Accept-Encoding", "identity")
        .header("Connection", "close");
    if let Some(tok) = token {
        req = req.header("Authorization", &format!("Bearer {tok}"));
    }

    let mut resp = req.send(&body_bytes).map_err(|e| {
        CliError::Msg(format!(
            "remote lease endpoint unreachable at {safe_url}: {e}"
        ))
    })?;

    let status = resp.status().as_u16();
    let mut raw_body = Vec::new();
    let limit = (REMOTE_LEASE_MAX_BODY_BYTES as u64).saturating_add(1);
    resp.body_mut()
        .as_reader()
        .take(limit)
        .read_to_end(&mut raw_body)
        .map_err(|e| {
            CliError::Msg(format!(
                "remote lease response read failed from {safe_url} (HTTP {status}): {e}"
            ))
        })?;
    if raw_body.len() > REMOTE_LEASE_MAX_BODY_BYTES {
        return Err(CliError::Msg(format!(
            "remote lease response from {safe_url} exceeded {REMOTE_LEASE_MAX_BODY_BYTES} bytes"
        )));
    }

    if (300..=399).contains(&status) {
        return Err(CliError::Msg(format!(
            "remote lease endpoint {safe_url} returned redirect HTTP {status}; redirects are disabled"
        )));
    }
    if (500..=599).contains(&status) {
        return Err(CliError::Msg(format!(
            "remote lease endpoint {safe_url} returned server error HTTP {status}"
        )));
    }
    if !(200..=299).contains(&status) && status != 409 {
        return Err(CliError::Msg(format!(
            "remote lease endpoint {safe_url} returned unexpected HTTP {status}"
        )));
    }

    let parsed: RemoteLeaseCheckResponse = serde_json::from_slice(&raw_body).map_err(|e| {
        CliError::Msg(format!(
            "remote lease endpoint {safe_url} returned malformed JSON (HTTP {status}): {e}"
        ))
    })?;

    if status == 409 || parsed.conflicts == Some(true) || parsed.ok == Some(false) {
        return Ok(RemoteLeaseCheckOutcome::Conflict {
            endpoint: safe_url,
            status,
            diagnostics: parsed.diagnostics,
        });
    }

    if parsed.conflicts != Some(false) {
        return Err(CliError::Msg(format!(
            "remote lease endpoint {safe_url} response missing required boolean `conflicts` field"
        )));
    }

    Ok(RemoteLeaseCheckOutcome::Clear { endpoint: safe_url })
}

fn intent_check(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!(
            "Usage: arks lease check [--path <prefix>]... [--symbol <file#kind:name>]... [--change <uid>] [--holder <name>] [--lease-endpoint <url>] [--lease-token <tok>] [--json]"
        );
        return Ok(());
    }
    let mut holder = default_actor();
    let mut paths = Vec::new();
    let mut symbols = Vec::new();
    let mut change: Option<String> = None;
    let mut endpoint_opt: Option<String> = None;
    let mut token_opt: Option<String> = None;
    let mut json_out = false;

    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        if a == "--holder" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --holder".into()))?;
            holder = val.clone();
            i += 2;
        } else if let Some(val) = a.strip_prefix("--holder=") {
            holder = val.to_string();
            i += 1;
        } else if a == "--path" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --path".into()))?;
            paths.push(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--path=") {
            paths.push(val.to_string());
            i += 1;
        } else if a == "--symbol" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --symbol".into()))?;
            symbols.push(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--symbol=") {
            symbols.push(val.to_string());
            i += 1;
        } else if a == "--change" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --change".into()))?;
            change = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--change=") {
            change = Some(val.to_string());
            i += 1;
        } else if a == "--lease-endpoint" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --lease-endpoint".into()))?;
            endpoint_opt = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--lease-endpoint=") {
            endpoint_opt = Some(val.to_string());
            i += 1;
        } else if a == "--lease-token" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --lease-token".into()))?;
            token_opt = Some(val.clone());
            i += 2;
        } else if let Some(val) = a.strip_prefix("--lease-token=") {
            token_opt = Some(val.to_string());
            i += 1;
        } else if a == "--json" {
            json_out = true;
            i += 1;
        } else if a.starts_with('-') {
            return Err(CliError::Usage(format!("unsupported option: {a}")));
        } else {
            return Err(CliError::Usage(format!(
                "unexpected positional argument `{a}` (use `--path`, `--symbol`, or `--change`)"
            )));
        }
    }

    if paths.is_empty() && symbols.is_empty() && change.is_none() {
        return Err(CliError::Usage(
            "usage: arks lease check requires at least one `--path`, `--symbol`, or `--change` selector"
                .into(),
        ));
    }
    if let Some(tok) = token_opt.as_deref() {
        let _ = validate_lease_token(tok)?;
    }

    let mut norm_paths = Vec::with_capacity(paths.len());
    for p in &paths {
        norm_paths.push(validate_rel_prefix(p).map_err(|e| CliError::Msg(e.to_string()))?);
    }
    let mut norm_symbols = Vec::with_capacity(symbols.len());
    for s in &symbols {
        norm_symbols.push(intent_symbol(s).map_err(|e| CliError::Msg(e.to_string()))?);
    }

    let repo = open_repo()?;
    let cfg = ConfigSet::load(Some(repo.common_dir()));
    let store =
        IntentLeaseStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;

    if let Some(diag) = store
        .diagnose_conflicts_at(
            &holder,
            &norm_paths,
            &norm_symbols,
            change.as_deref(),
            arks_lease::now_ms(),
        )
        .map_err(|e| CliError::Msg(e.to_string()))?
    {
        let held_lane = store
            .list_active()
            .into_iter()
            .find(|r| r.resource_id == diag.held_resource && r.holder == diag.holder)
            .and_then(|r| r.lane);
        if json_out {
            println!(
                "{}",
                serde_json::to_string_pretty(&serde_json::json!({
                    "ok": false,
                    "conflicts": true,
                    "holder": holder,
                    "paths": paths,
                    "symbols": norm_symbols,
                    "change": change,
                    "lane": held_lane,
                    "diagnostics": [diag]
                }))
                .map_err(|e| CliError::Msg(e.to_string()))?
            );
            return Err(CliError::silent(1));
        }
        let lane_tag = held_lane
            .as_deref()
            .map(|l| format!(" [lane={l}]"))
            .unwrap_or_default();
        return Err(CliError::Msg(format!(
            "resource already leased by {}{lane_tag}: {} ({})",
            diag.holder, diag.held_resource, diag.reason
        )));
    }

    if let Some(raw_endpoint) = resolve_remote_lease_endpoint(endpoint_opt.as_deref(), &cfg) {
        let token = resolve_remote_lease_token(token_opt.as_deref())?;
        match check_remote_lease_endpoint(
            &raw_endpoint,
            token.as_deref(),
            &cfg,
            &holder,
            &norm_paths,
            &norm_symbols,
            change.as_deref(),
        )? {
            RemoteLeaseCheckOutcome::Clear { endpoint } => {
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": true,
                            "conflicts": false,
                            "holder": holder,
                            "paths": paths,
                            "symbols": norm_symbols,
                            "change": change,
                            "remote": {
                                "endpoint": endpoint,
                                "checked": true,
                                "conflicts": false
                            }
                        }))
                        .map_err(|e| CliError::Msg(e.to_string()))?
                    );
                } else {
                    println!("OK: no conflicting intent leases (local + remote checked)");
                }
                return Ok(());
            }
            RemoteLeaseCheckOutcome::Conflict {
                endpoint,
                status,
                diagnostics,
            } => {
                if json_out {
                    println!(
                        "{}",
                        serde_json::to_string_pretty(&serde_json::json!({
                            "ok": false,
                            "conflicts": true,
                            "holder": holder,
                            "paths": paths,
                            "symbols": norm_symbols,
                            "change": change,
                            "remote": {
                                "endpoint": endpoint,
                                "checked": true,
                                "status": status,
                                "conflicts": true
                            },
                            "diagnostics": diagnostics
                        }))
                        .map_err(|e| CliError::Msg(e.to_string()))?
                    );
                    return Err(CliError::silent(1));
                }
                let detail = if diagnostics.is_empty() {
                    "conflict reported by remote coordinator".to_string()
                } else {
                    serde_json::to_string(&diagnostics)
                        .unwrap_or_else(|_| "conflict diagnostics present".into())
                };
                return Err(CliError::Msg(format!(
                    "remote lease conflict (HTTP {status}) at {endpoint}: {detail}"
                )));
            }
        }
    }

    if json_out {
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "ok": true,
                "conflicts": false,
                "holder": holder,
                "paths": paths,
                "symbols": norm_symbols,
                "change": change
            }))
            .map_err(|e| CliError::Msg(e.to_string()))?
        );
    } else {
        println!("OK: no conflicting intent leases");
    }
    Ok(())
}

fn unified_release(args: &[String]) -> CliResult<()> {
    if wants_help(args) {
        println!(
            "Usage: arks lease release (--path <prefix> | --symbol <file#kind:name> | --change <uid> | <resource_id>) [--holder <name>] [--json]"
        );
        return Ok(());
    }
    let is_intent = args.iter().any(|a| {
        a == "--path"
            || a == "--symbol"
            || a == "--change"
            || a.starts_with("--path=")
            || a.starts_with("--symbol=")
            || a.starts_with("--change=")
            || a.starts_with("intent:")
            || a.starts_with("path:")
            || a.starts_with("symbol:")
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
        let a = args[i].as_str();
        if a == "--path" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --path".into()))?;
            let norm = validate_rel_prefix(val).map_err(|e| CliError::Msg(e.to_string()))?;
            resource = Some(format!("{}{norm}", arks_lease::PREFIX_INTENT_PATH));
            i += 2;
        } else if let Some(val) = a.strip_prefix("--path=") {
            let norm = validate_rel_prefix(val).map_err(|e| CliError::Msg(e.to_string()))?;
            resource = Some(format!("{}{norm}", arks_lease::PREFIX_INTENT_PATH));
            i += 1;
        } else if a == "--symbol" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --symbol".into()))?;
            resource = Some(intent_symbol(val).map_err(|e| CliError::Msg(e.to_string()))?);
            i += 2;
        } else if let Some(val) = a.strip_prefix("--symbol=") {
            resource = Some(intent_symbol(val).map_err(|e| CliError::Msg(e.to_string()))?);
            i += 1;
        } else if a == "--change" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --change".into()))?;
            resource = Some(intent_change(val));
            i += 2;
        } else if let Some(val) = a.strip_prefix("--change=") {
            resource = Some(intent_change(val));
            i += 1;
        } else if a == "--holder" {
            let val = args
                .get(i + 1)
                .ok_or_else(|| CliError::Usage("missing value for --holder".into()))?;
            holder = val.clone();
            i += 2;
        } else if let Some(val) = a.strip_prefix("--holder=") {
            holder = val.to_string();
            i += 1;
        } else if a == "--json" {
            json_out = true;
            i += 1;
        } else if !a.starts_with('-') && resource.is_none() {
            resource = Some(a.to_string());
            i += 1;
        } else if a.starts_with('-') {
            return Err(CliError::Usage(format!("unsupported option: {a}")));
        } else {
            i += 1;
        }
    }
    let res_id = resource.ok_or_else(|| {
        CliError::Usage(
            "specify `--path <prefix>`, `--symbol <file#kind:name>`, `--change <uid>`, or resource id"
                .into(),
        )
    })?;
    let repo = open_repo()?;
    let mut store =
        IntentLeaseStore::open(repo.common_dir()).map_err(|e| CliError::Msg(e.to_string()))?;
    store.release(&res_id, &holder).map_err(lease_err)?;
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
    for a in args {
        if !matches!(a.as_str(), "--json" | "--intent-only" | "--resource-only") {
            let msg = if a.starts_with('-') {
                format!(
                    "unsupported option: {a}\nusage: arks lease list [--intent-only | --resource-only] [--json]"
                )
            } else {
                format!(
                    "unexpected argument `{a}`\nusage: arks lease list [--intent-only | --resource-only] [--json]"
                )
            };
            return Err(CliError::Usage(msg));
        }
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
                let lane_col = r
                    .lane
                    .as_deref()
                    .map(|l| format!("\tlane={l}"))
                    .unwrap_or_default();
                println!(
                    "{}\tholder={}\tepoch={}{lane_col}\t{}",
                    r.resource_id, r.holder, r.journal_epoch, r.intent_summary
                );
            }
        }
        return Ok(());
    }

    let mut dstore = DurableLeaseStore::open(repo.common_dir()).map_err(lease_err)?;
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
                let lane_col = r
                    .lane
                    .as_deref()
                    .map(|l| format!("\tlane={l}"))
                    .unwrap_or_default();
                println!(
                    "  {}\tholder={}\tepoch={}{lane_col}\t{}",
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
