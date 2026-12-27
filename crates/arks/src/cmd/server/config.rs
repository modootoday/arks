//! Self-host server configuration (`arks serve config`), live rebind slots, and signal handlers.

use crate::error::{CliError, CliResult};
use arks_server::ListenRebindSlot;
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::Duration;

/// `arks serve config` — self-host server config (Partial; not Claimed; ≠ `arks config`).
pub fn cmd_serve_config(args: &[String]) -> CliResult<()> {
    if args.is_empty()
        || matches!(
            args.first().map(String::as_str),
            Some("--help" | "-h" | "help")
        )
    {
        print_serve_config_help();
        return Ok(());
    }
    let sub = args[0].as_str();
    match sub {
        "path" => {
            println!("{}", serve_config_path().display());
            Ok(())
        }
        "check" => {
            let mut path: Option<PathBuf> = None;
            let mut i = 1usize;
            while i < args.len() {
                match args[i].as_str() {
                    "--config" => {
                        i += 1;
                        let p = args
                            .get(i)
                            .ok_or_else(|| CliError::Usage("--config requires a path".into()))?;
                        path = Some(PathBuf::from(p));
                    }
                    other if other.starts_with("--config=") => {
                        path = Some(PathBuf::from(&other["--config=".len()..]));
                    }
                    other if !other.starts_with('-') && path.is_none() => {
                        path = Some(PathBuf::from(other));
                    }
                    other => {
                        return Err(CliError::Usage(format!(
                            "serve config check: unknown flag `{other}`"
                        )));
                    }
                }
                i += 1;
            }
            let cfg = match path {
                Some(p) => arks_server::ops::ServeConfig::from_file(&p).map_err(CliError::Msg)?,
                None => {
                    let default_cfg = arks_server::ops::ServeConfig::default();
                    default_cfg.validate().map_err(CliError::Msg)?;
                    default_cfg
                }
            };
            println!("config check: ok");
            for (k, v) in cfg.summary_map() {
                println!("{k} = {v}");
            }
            Ok(())
        }
        "show" => {
            let path = serve_config_path();
            if !path.is_file() {
                eprintln!(
                    "arks serve config show: no file yet at {} (Partial defaults apply at clap)",
                    path.display()
                );
                print_serve_config_defaults();
                return Ok(());
            }
            let raw = std::fs::read_to_string(&path).map_err(|e| CliError::Msg(e.to_string()))?;
            print!("{raw}");
            if !raw.ends_with('\n') {
                println!();
            }
            Ok(())
        }
        "set" => {
            let key = args
                .get(1)
                .ok_or_else(|| CliError::Usage("serve config set <key> <value>".into()))?;
            let value = args
                .get(2)
                .ok_or_else(|| CliError::Usage("serve config set <key> <value>".into()))?;
            if !SERVE_CONFIG_KEYS.contains(&key.as_str()) {
                return Err(CliError::Usage(format!(
                    "serve config set: unknown key `{key}` (allowed: {})",
                    SERVE_CONFIG_KEYS.join(", ")
                )));
            }
            let mut map = load_serve_config_map()?;
            map.insert(key.clone(), value.clone());
            save_serve_config_map(&map)?;
            eprintln!(
                "arks serve config set: {key}={value} -> {}",
                serve_config_path().display()
            );
            Ok(())
        }
        "validate" => {
            let path = serve_config_path();
            if !path.is_file() {
                eprintln!(
                    "arks serve config validate: no file at {} — empty Partial OK",
                    path.display()
                );
                return Ok(());
            }
            let map = load_serve_config_map()?;
            let mut ok = true;
            for (k, v) in &map {
                if !SERVE_CONFIG_KEYS.contains(&k.as_str()) {
                    eprintln!("unknown key: {k}");
                    ok = false;
                    continue;
                }
                if let Err(e) = validate_serve_config_value(k, v) {
                    eprintln!("{k}: {e}");
                    ok = false;
                }
            }
            // Stronger live bind probe (Partial): briefly bind configured listen addrs.
            let mut probe_notes = std::collections::BTreeMap::new();
            let ssh_on = config_bool(&map, "ssh", true);
            let mut probe_keys: Vec<(&str, String)> = Vec::new();
            if let Some(addr) = map.get("bind") {
                probe_keys.push(("bind", addr.clone()));
            }
            if let Some(addr) = map.get("forge_listen") {
                probe_keys.push(("forge_listen", addr.clone()));
            }
            let ssh_addr = map
                .get("ssh_listen")
                .cloned()
                .unwrap_or_else(|| "127.0.0.1:2222".into());
            if ssh_on {
                probe_keys.push(("ssh_listen", ssh_addr));
            }
            for (key, addr) in probe_keys {
                match probe_bind_addr(&addr) {
                    Ok(local) => {
                        eprintln!("{key}: live_bind_probe=ok local={local}");
                        probe_notes.insert(format!("runtime_probe_{key}"), format!("ok:{local}"));
                    }
                    Err(e) => {
                        eprintln!("{key}: live_bind_probe=fail ({e})");
                        probe_notes.insert(format!("runtime_probe_{key}"), format!("fail:{e}"));
                        ok = false;
                    }
                }
            }
            // Persist probe results for e2e-ready Partial honesty (clap still wins at serve).
            if !probe_notes.is_empty() {
                let mut map2 = map.clone();
                for (k, v) in probe_notes {
                    map2.insert(k, v);
                }
                let _ = record_runtime_bind_sync(
                    &mut map2,
                    map.get("bind").map(String::as_str),
                    map.get("forge_listen").map(String::as_str),
                    map.get("ssh_listen")
                        .map(String::as_str)
                        .or(Some("127.0.0.1:2222")),
                );
                let _ = save_serve_config_map(&map2);
            }
            if ok {
                eprintln!(
                    "arks serve config validate: ok (Partial schema + live bind probe; \
                     runtime_probe_* written — not Claimed sync e2e)"
                );
                Ok(())
            } else {
                Err(CliError::Msg(
                    "arks serve config validate: failed (Partial schema / bind probe)".into(),
                ))
            }
        }
        "sync" => serve_config_apply_reload("sync", /*seed_defaults=*/ true),
        // `apply` / `reload`: re-read file store, live-probe binds, write runtime_* —
        // Partial toward sync e2e. On unix, running `arks serve` also honors SIGHUP Partial.
        "apply" | "reload" => serve_config_apply_reload(sub, /*seed_defaults=*/ false),
        // File-watch Partial: poll mtime and re-apply; does not signal a running serve.
        "watch" => serve_config_watch(&args[1..]),
        other => Err(CliError::Usage(format!(
            "arks serve config: unknown `{other}` (show|set|path|validate|sync|apply|reload|watch); see --help"
        ))),
    }
}

/// Partial hot-reload toward sync e2e: poll serve-config file mtime and re-apply probes.
/// Does **not** signal a running `arks serve` (unix SIGHUP is armed inside `arks serve` itself).
fn serve_config_watch(args: &[String]) -> CliResult<()> {
    let mut duration_secs: u64 = 15;
    let mut interval_ms: u64 = 500;
    let mut i = 0usize;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--duration" => {
                i += 1;
                duration_secs = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("watch --duration needs SECONDS".into()))?
                    .parse()
                    .map_err(|_| {
                        CliError::Usage("watch --duration needs integer seconds".into())
                    })?;
            }
            "--interval-ms" => {
                i += 1;
                interval_ms = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("watch --interval-ms needs MS".into()))?
                    .parse()
                    .map_err(|_| CliError::Usage("watch --interval-ms needs integer".into()))?;
            }
            "-h" | "--help" | "help" => {
                eprintln!(
                    "arks serve config watch [--duration SECS] [--interval-ms MS]\n  \
                     Partial file-watch: poll config mtime and apply/reload probes.\n  \
                     Does not signal a running serve (unix: send SIGHUP to `arks serve` for Partial)."
                );
                return Ok(());
            }
            other => {
                if let Some(v) = other.strip_prefix("--duration=") {
                    duration_secs = v.parse().map_err(|_| {
                        CliError::Usage("watch --duration needs integer seconds".into())
                    })?;
                } else if let Some(v) = other.strip_prefix("--interval-ms=") {
                    interval_ms = v
                        .parse()
                        .map_err(|_| CliError::Usage("watch --interval-ms needs integer".into()))?;
                } else {
                    return Err(CliError::Usage(format!(
                        "arks serve config watch: unknown `{other}`"
                    )));
                }
            }
        }
        i += 1;
    }
    let path = serve_config_path();
    let start = std::time::Instant::now();
    eprintln!(
        "arks serve config watch: Partial file-watch path={} duration={duration_secs}s \
         interval={interval_ms}ms (no running-server signal; Claimed sync e2e Missing)",
        path.display()
    );
    // Initial apply so watch always leaves runtime_* stamped.
    serve_config_apply_reload("watch-initial", /*seed_defaults=*/ false)?;
    // Baseline after the initial apply so its own write is not seen as a change.
    let mut last_mtime = std::fs::metadata(&path)
        .ok()
        .and_then(|m| m.modified().ok());
    while start.elapsed() < std::time::Duration::from_secs(duration_secs.max(1)) {
        std::thread::sleep(std::time::Duration::from_millis(interval_ms.max(50)));
        let mtime = std::fs::metadata(&path)
            .ok()
            .and_then(|m| m.modified().ok());
        if mtime != last_mtime {
            eprintln!("arks serve config watch: mtime change detected → apply/reload Partial");
            let mut map = load_serve_config_map()?;
            map.insert("runtime_watch_mtime".into(), format!("{:?}", mtime));
            map.insert(
                "runtime_watch_signal".into(),
                "file-mtime Partial (unix SIGHUP Partial on running serve; Windows Missing)".into(),
            );
            save_serve_config_map(&map)?;
            serve_config_apply_reload("watch-reload", /*seed_defaults=*/ false)?;
            // The reload rewrote the file; do not treat that write as a new change.
            last_mtime = std::fs::metadata(&path)
                .ok()
                .and_then(|m| m.modified().ok());
        }
    }
    eprintln!(
        "arks serve config watch: done (Partial; toward sync e2e — not Claimed process hot-reload)"
    );
    Ok(())
}

/// Shared Partial bind apply/reload/sync: probe listens, persist runtime_* keys,
/// and request same-process live HTTP/forge rebind when listeners are registered.
/// Cross-process apply/reload cannot rebind another serve (honest no_live_listener).
fn serve_config_apply_reload(label: &str, seed_defaults: bool) -> CliResult<()> {
    let mut map = load_serve_config_map()?;
    if seed_defaults {
        if !map.contains_key("bind") {
            map.insert("bind".into(), "127.0.0.1:8080".into());
        }
        if !map.contains_key("forge_listen") {
            map.insert("forge_listen".into(), "127.0.0.1:3920".into());
        }
        if !map.contains_key("ssh_listen") {
            map.insert("ssh_listen".into(), "127.0.0.1:2222".into());
        }
        if !map.contains_key("http") {
            map.insert("http".into(), "on".into());
        }
        if !map.contains_key("ssh") {
            map.insert("ssh".into(), "on".into());
        }
        if !map.contains_key("forge") {
            map.insert("forge".into(), "on".into());
        }
    }
    let bind = map
        .get("bind")
        .cloned()
        .unwrap_or_else(|| "127.0.0.1:8080".into());
    let forge = map
        .get("forge_listen")
        .cloned()
        .unwrap_or_else(|| "127.0.0.1:3920".into());
    let ssh = map
        .get("ssh_listen")
        .cloned()
        .unwrap_or_else(|| "127.0.0.1:2222".into());
    let ssh_on = config_bool(&map, "ssh", true);
    let mut probes: Vec<(&str, String)> =
        vec![("bind", bind.clone()), ("forge_listen", forge.clone())];
    if ssh_on {
        probes.push(("ssh_listen", ssh.clone()));
    }
    let mut all_ok = true;
    for (key, addr) in &probes {
        match probe_bind_addr(addr) {
            Ok(local) => {
                map.insert(format!("runtime_probe_{key}"), format!("ok:{local}"));
                eprintln!("{label} probe {key}=ok local={local}");
            }
            Err(e) => {
                map.insert(format!("runtime_probe_{key}"), format!("fail:{e}"));
                eprintln!("{label} probe {key}=fail ({e})");
                all_ok = false;
            }
        }
    }
    record_runtime_bind_sync(
        &mut map,
        Some(&bind),
        Some(&forge),
        if ssh_on { Some(ssh.as_str()) } else { None },
    )?;
    // Stamp apply/reload intent (Partial; not Claimed running-server sync).
    map.insert(
        "runtime_apply_op".into(),
        format!("{label}:{}", if all_ok { "ok" } else { "partial_fail" }),
    );
    // Same-process live rebind Partial when durable HTTP/forge listeners registered
    // (SIGHUP path). Out-of-process apply/reload stamps honesty when no listener.
    request_live_rebind_partial(&mut map);
    save_serve_config_map(&map)?;
    eprintln!(
        "arks serve config {label}: updated runtime state in {} (CLI flags still take precedence)",
        serve_config_path().display()
    );
    if all_ok {
        Ok(())
    } else {
        Err(CliError::Msg(format!(
            "arks serve config {label}: one or more live bind probes failed"
        )))
    }
}

const SERVE_CONFIG_KEYS: &[&str] = &[
    "bind",
    "http",
    "ssh",
    "forge",
    "forge_listen",
    "ssh_listen",
    "forge_data",
    "basic_auth_file",
    "ssh_host_key",
    "ssh_authorized_keys",
    "allow_paths",
    "tls_note",
    "tls_cert",
    "tls_key",
    // Runtime sync keys (Partial live bind honesty; written by `serve` / `config sync`).
    "runtime_bind",
    "runtime_forge_listen",
    "runtime_ssh_listen",
    "runtime_synced_at",
    "runtime_probe_bind",
    "runtime_probe_forge_listen",
    "runtime_probe_ssh_listen",
    "runtime_apply_op",
    "runtime_watch_mtime",
    "runtime_watch_signal",
    "runtime_rebind",
];

pub(super) fn config_bool(
    map: &std::collections::BTreeMap<String, String>,
    key: &str,
    default: bool,
) -> bool {
    match map.get(key).map(String::as_str) {
        Some("on" | "true" | "1") => true,
        Some("off" | "false" | "0") => false,
        _ => default,
    }
}

fn serve_config_path() -> PathBuf {
    if let Ok(p) = std::env::var("ARKS_SERVE_CONFIG") {
        return PathBuf::from(p);
    }
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("."));
    home.join(".config").join("arks").join("serve.conf")
}

pub(super) fn load_serve_config_map() -> CliResult<std::collections::BTreeMap<String, String>> {
    let path = serve_config_path();
    let mut map = std::collections::BTreeMap::new();
    if !path.is_file() {
        return Ok(map);
    }
    let raw = std::fs::read_to_string(&path).map_err(|e| CliError::Msg(e.to_string()))?;
    for (lineno, line) in raw.lines().enumerate() {
        let line = line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let Some((k, v)) = line.split_once('=') else {
            return Err(CliError::Msg(format!(
                "serve config: bad line {}: expected key=value",
                lineno + 1
            )));
        };
        map.insert(k.trim().to_string(), v.trim().to_string());
    }
    Ok(map)
}

fn save_serve_config_map(map: &std::collections::BTreeMap<String, String>) -> CliResult<()> {
    let path = serve_config_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| CliError::Msg(e.to_string()))?;
    }
    let mut out = String::from("# arks serve config (Partial; ≠ arks config / hub)\n");
    for (k, v) in map {
        out.push_str(k);
        out.push('=');
        out.push_str(v);
        out.push('\n');
    }
    std::fs::write(&path, out).map_err(|e| CliError::Msg(e.to_string()))
}

fn validate_serve_config_value(key: &str, value: &str) -> Result<(), String> {
    match key {
        "http" | "ssh" | "forge" => match value {
            "on" | "off" | "true" | "false" | "1" | "0" => Ok(()),
            _ => Err("expected on|off".into()),
        },
        "bind"
        | "forge_listen"
        | "ssh_listen"
        | "runtime_bind"
        | "runtime_forge_listen"
        | "runtime_ssh_listen" => {
            if value.parse::<SocketAddr>().is_ok() {
                Ok(())
            } else {
                Err("expected HOST:PORT socket address".into())
            }
        }
        "forge_data"
        | "basic_auth_file"
        | "ssh_host_key"
        | "ssh_authorized_keys"
        | "allow_paths"
        | "tls_note"
        | "tls_cert"
        | "tls_key"
        | "runtime_synced_at"
        | "runtime_probe_bind"
        | "runtime_probe_forge_listen"
        | "runtime_probe_ssh_listen"
        | "runtime_apply_op"
        | "runtime_watch_mtime"
        | "runtime_watch_signal" => {
            if value.is_empty() {
                Err("value must not be empty".into())
            } else {
                Ok(())
            }
        }
        _ => Err("unknown key".into()),
    }
}

fn probe_bind_addr(addr: &str) -> Result<String, String> {
    let sock: SocketAddr = addr.parse().map_err(|e| format!("bad address: {e}"))?;
    let listener = std::net::TcpListener::bind(sock).map_err(|e| e.to_string())?;
    let local = listener
        .local_addr()
        .map(|a| a.to_string())
        .unwrap_or_else(|_| addr.to_string());
    drop(listener);
    Ok(local)
}

fn record_runtime_bind_sync(
    map: &mut std::collections::BTreeMap<String, String>,
    http_bind: Option<&str>,
    forge_listen: Option<&str>,
    ssh_listen: Option<&str>,
) -> CliResult<()> {
    if let Some(b) = http_bind {
        map.insert("runtime_bind".into(), b.to_string());
    }
    if let Some(f) = forge_listen {
        map.insert("runtime_forge_listen".into(), f.to_string());
    }
    if let Some(s) = ssh_listen {
        map.insert("runtime_ssh_listen".into(), s.to_string());
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    map.insert("runtime_synced_at".into(), now.to_string());
    Ok(())
}

pub(super) fn sync_serve_runtime_to_file(
    http_bind: Option<&str>,
    forge_listen: Option<&str>,
    ssh_listen: Option<&str>,
) {
    let mut map = match load_serve_config_map() {
        Ok(m) => m,
        Err(_) => return,
    };
    if record_runtime_bind_sync(&mut map, http_bind, forge_listen, ssh_listen).is_err() {
        return;
    }
    if save_serve_config_map(&map).is_ok() {
        eprintln!(
            "arks serve: synced runtime_* bind keys → {} (Partial live bind sync; clap still wins)",
            serve_config_path().display()
        );
    }
}

fn print_serve_config_defaults() {
    println!("# Partial clap / product defaults (not written until `set`):");
    println!("bind=127.0.0.1:8080");
    println!("http=on");
    println!("ssh=on");
    println!("forge=on");
    println!("forge_listen=127.0.0.1:3920");
    println!("ssh_listen=127.0.0.1:2222");
}

fn live_http_rebind_registry() -> &'static Mutex<Option<ListenRebindSlot>> {
    static REG: OnceLock<Mutex<Option<ListenRebindSlot>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(None))
}

fn live_forge_rebind_registry() -> &'static Mutex<Option<ListenRebindSlot>> {
    static REG: OnceLock<Mutex<Option<ListenRebindSlot>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(None))
}

fn live_ssh_rebind_registry() -> &'static Mutex<Option<ListenRebindSlot>> {
    static REG: OnceLock<Mutex<Option<ListenRebindSlot>>> = OnceLock::new();
    REG.get_or_init(|| Mutex::new(None))
}

pub(super) fn register_live_http_rebind_slot() -> ListenRebindSlot {
    let slot = Arc::new(Mutex::new(None));
    if let Ok(mut g) = live_http_rebind_registry().lock() {
        *g = Some(slot.clone());
    }
    slot
}

pub(super) fn clear_live_http_rebind_slot() {
    if let Ok(mut g) = live_http_rebind_registry().lock() {
        *g = None;
    }
}

pub(super) fn register_live_forge_rebind_slot() -> ListenRebindSlot {
    let slot = Arc::new(Mutex::new(None));
    if let Ok(mut g) = live_forge_rebind_registry().lock() {
        *g = Some(slot.clone());
    }
    slot
}

pub(super) fn clear_live_forge_rebind_slot() {
    if let Ok(mut g) = live_forge_rebind_registry().lock() {
        *g = None;
    }
}

pub(super) fn register_live_ssh_rebind_slot() -> ListenRebindSlot {
    let slot = Arc::new(Mutex::new(None));
    if let Ok(mut g) = live_ssh_rebind_registry().lock() {
        *g = Some(slot.clone());
    }
    slot
}

pub(super) fn clear_live_ssh_rebind_slot() {
    if let Ok(mut g) = live_ssh_rebind_registry().lock() {
        *g = None;
    }
}

/// Request Partial live rebind for registered same-process HTTP/forge/SSH listeners.
/// Claimed zero-downtime / connection-drain hot-rebind stays Missing.
fn request_live_rebind_partial(map: &mut std::collections::BTreeMap<String, String>) {
    let mut notes: Vec<String> = Vec::new();

    if let Some(bind) = map.get("bind").cloned() {
        match bind.parse::<SocketAddr>() {
            Ok(addr) => match live_http_rebind_registry().lock() {
                Ok(g) => {
                    if let Some(slot) = g.as_ref() {
                        if let Ok(mut s) = slot.lock() {
                            *s = Some(addr);
                            notes.push(format!("http→{addr}"));
                        }
                    } else {
                        notes.push("http=no_live_listener".into());
                    }
                }
                Err(_) => notes.push("http=registry_poisoned".into()),
            },
            Err(e) => notes.push(format!("http=bad_bind({e})")),
        }
    } else {
        notes.push("http=no_bind_key".into());
    }

    if let Some(forge) = map.get("forge_listen").cloned() {
        match forge.parse::<SocketAddr>() {
            Ok(addr) => match live_forge_rebind_registry().lock() {
                Ok(g) => {
                    if let Some(slot) = g.as_ref() {
                        if let Ok(mut s) = slot.lock() {
                            *s = Some(addr);
                            notes.push(format!("forge→{addr}"));
                        }
                    } else {
                        notes.push("forge=no_live_listener".into());
                    }
                }
                Err(_) => notes.push("forge=registry_poisoned".into()),
            },
            Err(e) => notes.push(format!("forge=bad_listen({e})")),
        }
    } else {
        notes.push("forge=no_forge_listen_key".into());
    }

    if let Some(ssh) = map.get("ssh_listen").cloned() {
        match ssh.parse::<SocketAddr>() {
            Ok(addr) => match live_ssh_rebind_registry().lock() {
                Ok(g) => {
                    if let Some(slot) = g.as_ref() {
                        if let Ok(mut s) = slot.lock() {
                            *s = Some(addr);
                            notes.push(format!("ssh→{addr}"));
                        }
                    } else {
                        notes.push("ssh=no_live_listener".into());
                    }
                }
                Err(_) => notes.push("ssh=registry_poisoned".into()),
            },
            Err(e) => notes.push(format!("ssh=bad_listen({e})")),
        }
    } else {
        notes.push("ssh=no_ssh_listen_key".into());
    }

    let joined = notes.join("; ");
    map.insert("runtime_rebind".into(), format!("Partial:{joined}"));
    eprintln!("arks serve config: live rebind Partial request → {joined}");
}

/// Arm the serve-config reload trigger for a running `arks serve`.
///
/// Unix: SIGHUP → `serve config` apply/reload (runtime_* probes + live HTTP/forge/SSH
/// rebind with dual-bind drain, B7). Windows has no SIGHUP (B8 N/A): an in-process
/// watcher polls the serve-config file mtime and runs the same apply/reload.
pub(super) fn install_serve_config_sighup_partial(label: &str) {
    #[cfg(unix)]
    {
        use std::sync::atomic::AtomicBool as Flag;
        static INSTALLED: Flag = Flag::new(false);
        static RELOAD: Flag = Flag::new(false);
        if INSTALLED.swap(true, Ordering::SeqCst) {
            eprintln!("{label}: SIGHUP serve-config reload already armed");
            return;
        }
        // SAFETY: installs a minimal async-signal-safe handler that only stores a flag.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = sighup_reload_handler as *const () as libc::sighandler_t;
            sa.sa_flags = libc::SA_RESTART;
            libc::sigemptyset(&mut sa.sa_mask);
            if libc::sigaction(libc::SIGHUP, &sa, std::ptr::null_mut()) != 0 {
                eprintln!(
                    "{label}: SIGHUP install failed — serve config signal reload unavailable"
                );
                return;
            }
        }
        extern "C" fn sighup_reload_handler(_sig: libc::c_int) {
            RELOAD.store(true, Ordering::SeqCst);
        }
        std::thread::spawn(|| {
            loop {
                std::thread::sleep(std::time::Duration::from_millis(200));
                if RELOAD.swap(false, Ordering::SeqCst) {
                    eprintln!("arks serve: SIGHUP → serve config apply/reload");
                    serve_config_triggered_reload("sighup", "SIGHUP (unix)");
                }
            }
        });
        eprintln!("{label}: SIGHUP serve-config reload + live HTTP/forge/SSH rebind armed (unix)");
    }
    #[cfg(not(unix))]
    {
        use std::sync::atomic::AtomicBool as Flag;
        static INSTALLED: Flag = Flag::new(false);
        if INSTALLED.swap(true, Ordering::SeqCst) {
            eprintln!("{label}: serve-config file-mtime reload already armed");
            return;
        }
        eprintln!(
            "{label}: serve-config file-mtime reload + live HTTP/forge/SSH rebind armed \
             (Windows; SIGHUP N/A)"
        );
        // Baseline before the thread starts, so a write right after arming is seen.
        let path = serve_config_path();
        let mut last_mtime = serve_config_mtime(&path);
        std::thread::spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(500));
                let cur = serve_config_mtime(&path);
                if cur != last_mtime && cur.is_some() {
                    eprintln!("arks serve: serve-config file-mtime change → apply/reload");
                    serve_config_triggered_reload("win-mtime", "file-mtime (Windows; SIGHUP N/A)");
                    // The reload rewrites the config; take that write as the new
                    // baseline so the watcher does not re-trigger on it.
                    last_mtime = serve_config_mtime(&path);
                }
            }
        });
    }
}

/// Install `SIGTERM` and `SIGINT` handlers on Unix to flip `stop` + `mark_shutting_down()`
/// so `arks serve` drains in-flight requests cleanly up to `ARKS_SHUTDOWN_GRACE_SECS` (O-1).
pub(super) fn install_graceful_shutdown_signals(stop: Arc<AtomicBool>, label: &str) {
    #[cfg(unix)]
    {
        static SHUTDOWN_FLAG: AtomicBool = AtomicBool::new(false);
        extern "C" fn shutdown_signal_handler(_sig: libc::c_int) {
            SHUTDOWN_FLAG.store(true, Ordering::SeqCst);
        }
        // SAFETY: installs a minimal async-signal-safe handler that only writes an AtomicBool.
        unsafe {
            let mut sa: libc::sigaction = std::mem::zeroed();
            sa.sa_sigaction = shutdown_signal_handler as *const () as libc::sighandler_t;
            sa.sa_flags = 0;
            libc::sigemptyset(&mut sa.sa_mask);
            let _ = libc::sigaction(libc::SIGTERM, &sa, std::ptr::null_mut());
            let _ = libc::sigaction(libc::SIGINT, &sa, std::ptr::null_mut());
        }
        let label_owned = label.to_string();
        std::thread::spawn(move || {
            loop {
                if SHUTDOWN_FLAG.load(Ordering::SeqCst) {
                    eprintln!("{label_owned}: SIGTERM/SIGINT received; draining active requests");
                    arks_server::mark_shutting_down();
                    stop.store(true, Ordering::SeqCst);
                    break;
                }
                if stop.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
        });
    }
    #[cfg(not(unix))]
    {
        let _ = (stop, label);
    }
}

/// Modification time of the serve-config file, if it exists.
#[cfg(not(unix))]
fn serve_config_mtime(path: &std::path::Path) -> Option<std::time::SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

/// Shared body of a signal- or mtime-triggered reload inside a running serve.
fn serve_config_triggered_reload(label: &str, signal: &str) {
    let mut map = match load_serve_config_map() {
        Ok(m) => m,
        Err(e) => {
            eprintln!("arks serve: {label} reload load err: {e}");
            return;
        }
    };
    map.insert("runtime_watch_signal".into(), signal.into());
    let _ = save_serve_config_map(&map);
    if let Err(e) = serve_config_apply_reload(label, /*seed_defaults=*/ false) {
        eprintln!("arks serve: {label} apply/reload err: {e}");
    }
}

fn print_serve_config_help() {
    print!(
        "\
arks serve config — self-host server configuration

Usage:
  arks serve config show
  arks serve config set <key> <value>
  arks serve config path
  arks serve config validate
  arks serve config sync
  arks serve config apply|reload
  arks serve config watch [--duration SECS] [--interval-ms MS]

Note: Distinct from `arks config` (repository Git config) and `arks hub` client settings.
Config file: ~/.config/arks/serve.conf (or ARKS_SERVE_CONFIG).
ARKS_SERVE_PUBLIC_URL: address of this server for LFS over SSH, when a proxy stands in front.

Keys:
  bind, http, ssh, forge, forge_listen, ssh_listen, forge_data,
  basic_auth_file, ssh_host_key, allow_paths, tls_note,
  ssh_authorized_keys, runtime_bind, runtime_forge_listen,
  runtime_ssh_listen, runtime_synced_at, runtime_probe_*, runtime_apply_op,
  runtime_watch_mtime, runtime_watch_signal, runtime_rebind.

Behavior:
  - Config file values seed `arks serve` defaults; explicit CLI flags take precedence.
  - `validate` probes configured bind/forge_listen/ssh_listen addresses.
  - Unix: running `arks serve` handles SIGHUP to reload and rebind listeners in-process.
  - Windows: running `arks serve` monitors config file mtime for in-process reloads.
  - Diagnostic smoke: `arks serve ssh-smoke [--git-pack]`.
"
    );
}
