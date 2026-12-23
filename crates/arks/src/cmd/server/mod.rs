//! Wave Sv / Sv2 server porcelain (upload-pack / receive-pack / HTTP / daemon).
//!
//! Cite: `.spec/sot/cli-surface.sot.md` Wave Sv, `.spec/sot/arks-server.sot.md`,
//! `.spec/sot/arks-self-host-server.sot.md`
//! Forge-in-serve: Partial local API via `arks-hub` (design ≠ Claimed).
//! No CELIR. Lease not required. No `gix`.

mod config;
mod ops;

pub use config::cmd_serve_config;

use crate::cmd::opt_parse::{Mode, OptDef, Takes::*, o, parse};
use crate::error::{CliError, CliResult};
use arks_hub::{ForgeServeOptions, serve_forge_api, spawn_forge_api};
use arks_repo::Repository;
use arks_server::{
    BasicAuthConfig, HttpRequest, ProductTlsServerConfig, ServeHttpOptions, ServeSshOptions,
    default_authorized_keys_path, default_host_key_path, handle_smart_http_auth,
    load_server_config, receive_pack_session, serve_http_scheme, serve_http_with_opts,
    spawn_ssh_listener, update_server_info, upload_pack_session,
};
use config::{
    clear_live_forge_rebind_slot, clear_live_http_rebind_slot, clear_live_ssh_rebind_slot,
    config_bool, install_graceful_shutdown_signals, install_serve_config_sighup_partial,
    load_serve_config_map, register_live_forge_rebind_slot, register_live_http_rebind_slot,
    register_live_ssh_rebind_slot, sync_serve_runtime_to_file,
};
use std::io::{self, Read, Write};
use std::net::SocketAddr;
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Background SSH listener thread handle.
type SshListener = std::thread::JoinHandle<Result<(), arks_server::ServerError>>;
/// Background forge listener thread handle.
type ForgeListener = std::thread::JoinHandle<Result<(), String>>;

const UPLOAD_PACK_OPTS: &[OptDef] = &[
    o("strict", ' ', No, true),
    o("timeout", ' ', Req, true),
    o("stateless-rpc", ' ', No, true),
    o("advertise-refs", ' ', No, true),
    o("http-backend-info-refs", ' ', No, true),
];

const RECEIVE_PACK_OPTS: &[OptDef] = &[
    o("quiet", 'q', No, true),
    o("stateless-rpc", ' ', No, true),
    o("advertise-refs", ' ', No, true),
    o("http-backend-info-refs", ' ', No, true),
    o("reject-thin-pack-for-testing", ' ', No, true),
];

/// Open the repository a server helper names: `--strict` takes the path as
/// the git directory itself; otherwise `<dir>/.git` and `<dir>.git` are
/// tried too (git-upload-pack OPTIONS).
fn server_repo(p: &crate::cmd::opt_parse::Parsed, usage: &str) -> CliResult<Repository> {
    let operands = p.operands();
    let [dir] = operands.as_slice() else {
        return Err(CliError::Exit(129, usage.into()));
    };
    let path = PathBuf::from(dir);
    let found = if p.on("strict") {
        Repository::open(&path).ok()
    } else {
        Repository::open(&path)
            .or_else(|_| Repository::open(path.join(".git")))
            .or_else(|_| Repository::open(format!("{dir}.git")))
            .ok()
    };
    found.ok_or_else(|| CliError::fatal(format!("'{dir}' does not appear to be a git repository")))
}

/// Reader that remembers whether the client sent anything at all.
struct SawInput<R> {
    inner: R,
    any: bool,
}

impl<R: Read> Read for SawInput<R> {
    fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
        let n = self.inner.read(buf)?;
        self.any |= n > 0;
        Ok(n)
    }
}

fn hung_up() -> CliError {
    CliError::fatal("the remote end hung up unexpectedly")
}

/// `upload-pack [--[no-]strict] [--timeout=<n>] [--stateless-rpc]
/// [--advertise-refs] <directory>`. Cite: <https://git-scm.com/docs/git-upload-pack>.
pub fn cmd_upload_pack(args: &[String]) -> CliResult<()> {
    let p = parse("upload-pack", args, UPLOAD_PACK_OPTS, Mode::default())?;
    let repo = server_repo(
        &p,
        "usage: git upload-pack [--[no-]strict] [--timeout=<n>] [--stateless-rpc]\n                       [--advertise-refs] <directory>",
    )?;
    if let Some(t) = p.value("timeout") {
        t.parse::<u64>().map_err(|_| {
            CliError::Exit(
                129,
                "error: option `timeout' expects a numerical value".into(),
            )
        })?;
    }
    let mut out = io::stdout().lock();
    if p.on("advertise-refs") || p.on("http-backend-info-refs") {
        out.write_all(&arks_server::upload_pack_advertisement(&repo).map_err(server_err)?)?;
        out.flush()?;
        return Ok(());
    }
    if p.on("stateless-rpc") {
        // One request on stdin, one response on stdout, no advertisement.
        let mut body = Vec::new();
        io::stdin().read_to_end(&mut body)?;
        if body.is_empty() {
            return Err(hung_up());
        }
        let resp = arks_server::upload_pack_result(&repo, &body).map_err(server_err)?;
        out.write_all(&resp)?;
        out.flush()?;
        return Ok(());
    }
    let mut input = SawInput {
        inner: io::stdin(),
        any: false,
    };
    // Duplex pack-protocol (SSH command-mode / local --upload-pack).
    upload_pack_session(&repo, &mut input, &mut out).map_err(server_err)?;
    if !input.any {
        return Err(hung_up());
    }
    Ok(())
}

/// `receive-pack [-q] [--stateless-rpc] [--advertise-refs] <git-dir>`.
/// Cite: <https://git-scm.com/docs/git-receive-pack>.
pub fn cmd_receive_pack(args: &[String]) -> CliResult<()> {
    let p = parse("receive-pack", args, RECEIVE_PACK_OPTS, Mode::default())?;
    let mut repo = server_repo(&p, "usage: git receive-pack <git-dir>")?;
    let mut out = io::stdout().lock();
    if p.on("advertise-refs") || p.on("http-backend-info-refs") {
        out.write_all(&arks_server::receive_pack_advertisement(&repo).map_err(server_err)?)?;
        out.flush()?;
        return Ok(());
    }
    if p.on("stateless-rpc") {
        let mut body = Vec::new();
        io::stdin().read_to_end(&mut body)?;
        if body.is_empty() {
            return Err(hung_up());
        }
        let resp = arks_server::receive_pack(&mut repo, &body).map_err(server_err)?;
        out.write_all(&resp)?;
        out.flush()?;
        return Ok(());
    }
    let mut input = SawInput {
        inner: io::stdin(),
        any: false,
    };
    receive_pack_session(&mut repo, &mut input, &mut out).map_err(server_err)?;
    if !input.any {
        return Err(hung_up());
    }
    Ok(())
}

fn server_err(e: arks_server::ServerError) -> CliError {
    CliError::Msg(e.to_string())
}

/// Transitional `arks serve-http` — HTTP-only (`≡ arks serve --no-ssh --no-forge`).
/// Prefer `arks serve --no-ssh --no-forge` in new call sites ([[sot:root/arks-self-host-server]]).
pub fn cmd_serve_http(args: &[String]) -> CliResult<()> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        print_serve_http_transitional_help();
        return Ok(());
    }
    run_serve_http_listener(
        args,
        "arks serve-http (transitional ≡ serve --no-ssh --no-forge)",
    )
}

/// `arks serve` — single hosting process; default HTTP+SSH+forge; `config` nested.
/// Cite: [[sot:root/arks-self-host-server]] (flags win; fail-closed SSH/forge Partial).
pub fn cmd_serve(args: &[String]) -> CliResult<()> {
    if args.is_empty()
        || matches!(
            args.first().map(String::as_str),
            Some("--help" | "-h" | "help")
        )
    {
        print_serve_help();
        return Ok(());
    }
    if args.first().map(String::as_str) == Some("config") {
        return cmd_serve_config(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("ssh-smoke") {
        return ops::cmd_serve_ssh_smoke(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("backup") {
        return ops::cmd_serve_backup(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("restore") {
        return ops::cmd_serve_restore(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("audit-verify") {
        return ops::cmd_serve_audit_verify(&args[1..]);
    }
    if args.first().map(String::as_str) == Some("openapi") {
        print!("{}", arks_server::web::api::openapi_json_pretty(true));
        return Ok(());
    }

    // Partial: file store seeds defaults; clap flags still win when present.
    let file_cfg = load_serve_config_map().unwrap_or_default();
    let mut enable_http = config_bool(&file_cfg, "http", true);
    let mut enable_ssh = config_bool(&file_cfg, "ssh", true);
    let mut enable_forge = config_bool(&file_cfg, "forge", true);
    let mut forge_listen = file_cfg
        .get("forge_listen")
        .cloned()
        .unwrap_or_else(|| "127.0.0.1:3920".into());
    let mut forge_data: Option<PathBuf> = file_cfg.get("forge_data").map(PathBuf::from);
    let mut forge_git_root: Option<PathBuf> = file_cfg.get("forge_git_root").map(PathBuf::from);
    let mut forge_git_url: Option<String> = file_cfg.get("forge_git_url").cloned();
    let mut listen_from_cfg = file_cfg.get("bind").cloned();
    let mut ssh_listen_cfg = file_cfg
        .get("ssh_listen")
        .cloned()
        .unwrap_or_else(|| "127.0.0.1:2222".into());
    let mut ssh_host_key = file_cfg
        .get("ssh_host_key")
        .map(PathBuf::from)
        .unwrap_or_else(default_host_key_path);
    let mut ssh_authorized_keys_explicit = file_cfg.contains_key("ssh_authorized_keys");
    let mut ssh_authorized_keys = file_cfg
        .get("ssh_authorized_keys")
        .map(PathBuf::from)
        .unwrap_or_else(default_authorized_keys_path);
    let mut forwarded = Vec::new();
    if let Some(ref bind) = listen_from_cfg {
        // Seed HTTP listen from file; explicit --listen later overrides via forwarded.
        forwarded.push("--listen".into());
        forwarded.push(bind.clone());
    }
    if let Some(auth_file) = file_cfg.get("basic_auth_file") {
        forwarded.push("--basic-auth-file".into());
        forwarded.push(auth_file.clone());
    }
    // Seed TLS paths from serve.conf when present; clap still wins.
    if let Some(cert) = file_cfg.get("tls_cert") {
        forwarded.push("--tls-cert".into());
        forwarded.push(cert.clone());
    }
    if let Some(key) = file_cfg.get("tls_key") {
        forwarded.push("--tls-key".into());
        forwarded.push(key.clone());
    }
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        match a {
            "--no-http" => enable_http = false,
            "--no-ssh" => enable_ssh = false,
            "--no-forge" => enable_forge = false,
            "--http" => enable_http = true,
            "--ssh" => enable_ssh = true,
            "--forge" => enable_forge = true,
            "--tls-cert" | "--tls-key" => {
                // Drop any seeded pair so CLI wins.
                if let Some(pos) = forwarded.iter().position(|x| x == a) {
                    forwarded.remove(pos);
                    if pos < forwarded.len() {
                        forwarded.remove(pos);
                    }
                }
                forwarded.push(args[i].clone());
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage(format!("serve {a} needs PATH")))?;
                forwarded.push(v.clone());
            }
            "--listen" => {
                // Replace any seeded --listen from file store.
                forwarded.retain(|x| {
                    x != "--listen" && !listen_from_cfg.as_ref().is_some_and(|b| b == x)
                });
                listen_from_cfg = None;
                forwarded.push(args[i].clone());
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("serve --listen needs ADDR".into()))?;
                forwarded.push(v.clone());
            }
            "--forge-listen" => {
                i += 1;
                forge_listen = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("serve --forge-listen needs ADDR".into()))?
                    .clone();
            }
            "--forge-git-root" => {
                i += 1;
                forge_git_root =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --forge-git-root needs DIR".into())
                    })?));
            }
            "--forge-git-url" => {
                i += 1;
                forge_git_url = Some(
                    args.get(i)
                        .ok_or_else(|| CliError::Usage("serve --forge-git-url needs URL".into()))?
                        .clone(),
                );
            }
            "--forge-data" => {
                i += 1;
                forge_data =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --forge-data needs DIR".into())
                    })?));
            }
            "--ssh-host-key" => {
                i += 1;
                ssh_host_key =
                    PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --ssh-host-key needs PATH".into())
                    })?);
            }
            "--authorized-keys" => {
                i += 1;
                ssh_authorized_keys_explicit = true;
                ssh_authorized_keys =
                    PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --authorized-keys needs PATH".into())
                    })?);
            }
            "--ssh-listen" => {
                i += 1;
                ssh_listen_cfg = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("serve --ssh-listen needs ADDR".into()))?
                    .clone();
            }
            "--basic-auth" | "--basic-auth-file" | "--github-app-config" => {
                if a == "--basic-auth-file" {
                    // Drop seeded basic_auth_file pair so CLI wins.
                    if let Some(pos) = forwarded.iter().position(|x| x == "--basic-auth-file") {
                        forwarded.remove(pos);
                        if pos < forwarded.len() {
                            forwarded.remove(pos);
                        }
                    }
                }
                forwarded.push(args[i].clone());
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage(format!("serve {a} needs a value")))?;
                forwarded.push(v.clone());
            }
            "--dumb-only" | "--no-web-ui" | "--no-lfs" | "--allow-local-actions" | "--gitweb" => {
                forwarded.push(args[i].clone())
            }
            other if other.starts_with("--listen=") => {
                forwarded.retain(|x| {
                    x != "--listen" && !listen_from_cfg.as_ref().is_some_and(|b| b == x)
                });
                listen_from_cfg = None;
                forwarded.push(args[i].clone());
            }
            other if other.starts_with("--forge-listen=") => {
                forge_listen = other[15..].to_string();
            }
            other if other.starts_with("--forge-git-root=") => {
                forge_git_root = Some(PathBuf::from(&other[17..]));
            }
            other if other.starts_with("--forge-git-url=") => {
                forge_git_url = Some(other[16..].to_string());
            }
            other if other.starts_with("--forge-data=") => {
                forge_data = Some(PathBuf::from(&other[13..]));
            }
            other if other.starts_with("--ssh-host-key=") => {
                ssh_host_key = PathBuf::from(&other[15..]);
            }
            other if other.starts_with("--authorized-keys=") => {
                ssh_authorized_keys_explicit = true;
                ssh_authorized_keys = PathBuf::from(&other[18..]);
            }
            other if other.starts_with("--ssh-listen=") => {
                ssh_listen_cfg = other[13..].to_string();
            }
            "--root" => {
                forwarded.push(args[i].clone());
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("serve --root needs DIR".into()))?;
                forwarded.push(v.clone());
            }
            other if other.starts_with("--root=") => {
                forwarded.push(args[i].clone());
            }
            other if other.starts_with('-') => {
                return Err(CliError::NotImplemented(format!(
                    "serve option not claimed: {other}"
                )));
            }
            _ => forwarded.push(args[i].clone()),
        }
        i += 1;
    }

    if !enable_http && !enable_ssh && !enable_forge {
        return Err(CliError::Usage(
            "arks serve: nothing to serve (`--no-http` + `--no-ssh` + `--no-forge`); omit a disable flag"
                .into(),
        ));
    }

    // Partial live bind sync: record intended listen targets before fail-closed / listen.
    let http_bind_for_sync = forwarded
        .windows(2)
        .find(|w| w[0] == "--listen")
        .map(|w| w[1].clone())
        .or_else(|| {
            forwarded
                .iter()
                .find_map(|a| a.strip_prefix("--listen=").map(str::to_string))
        })
        .or(listen_from_cfg.clone())
        .unwrap_or_else(|| "127.0.0.1:8080".into());

    // Directory for SSH (and optional HTTP git_dir): prefer --root, else actual positional
    // directory (properly skipping values of option flags like --tls-cert / --tls-key).
    let mut root_dir_opt: Option<PathBuf> = None;
    let mut positional_dir: Option<PathBuf> = None;
    let mut fi = 0usize;
    while fi < forwarded.len() {
        match forwarded[fi].as_str() {
            "--root" => {
                if let Some(v) = forwarded.get(fi + 1) {
                    root_dir_opt = Some(PathBuf::from(v));
                }
                fi += 2;
            }
            s if s.starts_with("--root=") => {
                root_dir_opt = Some(PathBuf::from(&s[7..]));
                fi += 1;
            }
            "--listen" | "--tls-cert" | "--tls-key" | "--basic-auth" | "--basic-auth-file" => {
                fi += 2;
            }
            s if s.starts_with('-') => {
                fi += 1;
            }
            pos => {
                if pos.parse::<SocketAddr>().is_err() {
                    positional_dir = Some(PathBuf::from(pos));
                }
                fi += 1;
            }
        }
    }
    let explicit_root = root_dir_opt.clone();
    let dir = root_dir_opt
        .or(positional_dir)
        .unwrap_or_else(|| PathBuf::from("."));

    let product_tls = resolve_product_tls_from_args(&forwarded)?;
    let effective_forge_git_root = forge_git_root
        .or_else(|| std::env::var_os("ARKS_HUB_GIT_ROOT").map(PathBuf::from))
        .or(explicit_root);
    let mut forge_opts = if enable_forge {
        Some(resolve_forge_opts(
            &forge_listen,
            forge_data,
            effective_forge_git_root,
            forge_git_url,
        )?)
    } else {
        None
    };
    if let Some(ref mut opts) = forge_opts {
        opts.tls = product_tls.clone();
        // Forge rulesets gate pushes to the HTTP and SSH listeners of this process.
        crate::cmd::serve_rulesets::install(opts);
    }

    sync_serve_runtime_to_file(
        enable_http.then_some(http_bind_for_sync.as_str()),
        enable_forge.then_some(forge_listen.as_str()),
        enable_ssh.then_some(ssh_listen_cfg.as_str()),
    );

    // IW-FORGE-SERVE Partial: default cohost must not silent-cut forge/HTTP when SSH is on.
    // Background modules + main blocker; bind failure fail-closed (SoT §17).
    let mut ssh_join: Option<(Arc<AtomicBool>, SshListener)> = None;
    if enable_ssh {
        let ssh_listen: SocketAddr = ssh_listen_cfg
            .parse()
            .map_err(|e| CliError::Usage(format!("serve ssh_listen bad ADDR: {e}")))?;
        install_serve_config_sighup_partial("arks serve");
        let ssh_rebind = register_live_ssh_rebind_slot();
        let resolved_authorized_keys = if ssh_authorized_keys_explicit {
            ssh_authorized_keys
        } else {
            let root_flag = forwarded
                .iter()
                .position(|a| a == "--root")
                .and_then(|idx| forwarded.get(idx + 1))
                .map(PathBuf::from)
                .or_else(|| {
                    forwarded
                        .iter()
                        .find_map(|a| a.strip_prefix("--root=").map(PathBuf::from))
                });
            if let Some(root_dir) = root_flag {
                let auth_root = arks_server::web_ui::multi_repo_auth_dir(&root_dir);
                arks_server::web_ui::store::active_forge_dir(&auth_root).join("authorized_keys")
            } else if dir.join(".git").is_dir() {
                arks_server::web_ui::store::active_forge_dir(&dir.join(".git"))
                    .join("authorized_keys")
            } else {
                arks_server::web_ui::store::active_forge_dir(&dir).join("authorized_keys")
            }
        };
        let spawned = spawn_ssh_listener(ServeSshOptions {
            listen: ssh_listen,
            path: dir.clone(),
            host_key: ssh_host_key,
            authorized_keys: resolved_authorized_keys,
            rebind_desired: Some(ssh_rebind),
        })
        .map_err(|e| CliError::Msg(format!("arks serve: SSH bind failed: {e}")))?;
        ssh_join = Some(spawned);
    }

    let mut forge_join: Option<(Arc<AtomicBool>, ForgeListener)> = None;
    if let Some(opts) = forge_opts.as_mut() {
        if !enable_http && !enable_ssh {
            // Forge-only: block on main.
            let forge_slot = register_live_forge_rebind_slot();
            opts.rebind_desired = Some(forge_slot);
            install_serve_config_sighup_partial("arks serve forge-only");
            let stop = Arc::new(AtomicBool::new(false));
            let result = serve_forge_api(opts.clone(), stop).map_err(CliError::Msg);
            clear_live_forge_rebind_slot();
            return result;
        }
        let forge_slot = register_live_forge_rebind_slot();
        opts.rebind_desired = Some(forge_slot);
        let spawned = spawn_forge_api(opts.clone())
            .map_err(|e| CliError::Msg(format!("arks serve: forge API bind failed: {e}")))?;
        forge_join = Some(spawned);
    }

    let result = if enable_http {
        let label = match (enable_ssh, forge_join.is_some()) {
            (true, true) => "arks serve (HTTP + SSH + forge)",
            (true, false) => "arks serve (HTTP + SSH)",
            (false, true) => "arks serve --no-ssh (HTTP + forge)",
            (false, false) => "arks serve --no-ssh --no-forge",
        };
        if !enable_ssh {
            install_serve_config_sighup_partial(label);
        }
        run_serve_http_listener(&forwarded, label)
    } else if enable_ssh {
        // SSH-only (or SSH+forge with forge already backgrounded): block on SSH thread
        // until process stop (same lifetime as prior main-thread serve_ssh_listener).
        eprintln!(
            "arks serve: SSH primary listener (forge cohost={})",
            forge_join.is_some()
        );
        if let Some((_stop, handle)) = ssh_join.take() {
            match handle.join() {
                Ok(Ok(())) => {}
                Ok(Err(e)) => return Err(CliError::Msg(e.to_string())),
                Err(_) => return Err(CliError::Msg("arks serve: SSH thread panicked".into())),
            }
            clear_live_ssh_rebind_slot();
            if let Some((fstop, fhandle)) = forge_join.take() {
                fstop.store(true, Ordering::SeqCst);
                let _ = fhandle.join();
                clear_live_forge_rebind_slot();
            }
            Ok(())
        } else {
            Err(CliError::Msg("arks serve: SSH join missing".into()))
        }
    } else {
        Err(CliError::Usage(
            "arks serve: HTTP disabled, forge disabled, SSH disabled — nothing to run".into(),
        ))
    };

    if let Some((stop, handle)) = ssh_join.take() {
        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        clear_live_ssh_rebind_slot();
    }
    if let Some((stop, handle)) = forge_join.take() {
        stop.store(true, Ordering::SeqCst);
        let _ = handle.join();
        clear_live_forge_rebind_slot();
    }
    result
}

fn resolve_forge_opts(
    forge_listen: &str,
    forge_data: Option<PathBuf>,
    forge_git_root: Option<PathBuf>,
    forge_git_url: Option<String>,
) -> CliResult<ForgeServeOptions> {
    let listen: SocketAddr = forge_listen
        .parse()
        .map_err(|e| CliError::Usage(format!("bad --forge-listen address: {e}")))?;
    Ok(ForgeServeOptions {
        listen,
        data_dir: forge_data.unwrap_or_else(arks_hub::default_forge_data_dir),
        rebind_desired: None,
        tls: None,
        git_root: forge_git_root,
        git_url: forge_git_url,
    })
}

/// Parse `--tls-cert` / `--tls-key` from serve forwarded args (shared by HTTP + forge cohost).
fn resolve_product_tls_from_args(args: &[String]) -> CliResult<Option<ProductTlsServerConfig>> {
    let mut tls_cert: Option<PathBuf> = None;
    let mut tls_key: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--tls-cert" => {
                i += 1;
                tls_cert =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --tls-cert needs PATH".into())
                    })?));
            }
            s if s.starts_with("--tls-cert=") => tls_cert = Some(PathBuf::from(&s[11..])),
            "--tls-key" => {
                i += 1;
                tls_key =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --tls-key needs PATH".into())
                    })?));
            }
            s if s.starts_with("--tls-key=") => tls_key = Some(PathBuf::from(&s[10..])),
            _ => {}
        }
        i += 1;
    }
    match (tls_cert.as_ref(), tls_key.as_ref()) {
        (Some(cert), Some(key)) => Ok(Some(load_server_config(cert, key).map_err(CliError::Msg)?)),
        (None, None) => Ok(None),
        (Some(_), None) => Err(CliError::Usage(
            "serve --tls-cert requires --tls-key (operator-supplied PEM pair)".into(),
        )),
        (None, Some(_)) => Err(CliError::Usage(
            "serve --tls-key requires --tls-cert (operator-supplied PEM pair)".into(),
        )),
    }
}

fn run_serve_http_listener(args: &[String], label: &str) -> CliResult<()> {
    let mut listen = "127.0.0.1:8080".to_string();
    let mut dir: Option<PathBuf> = None;
    let mut multi_root: Option<PathBuf> = None;
    let mut dumb_only = false;
    let mut disable_lfs = false;
    let mut disable_web_ui = false;
    let mut allow_local_actions = std::env::var("ARKS_SERVE_ALLOW_LOCAL_ACTIONS")
        .ok()
        .as_deref()
        == Some("1");
    let mut gitweb = false;
    let mut basic_auth_cli: Option<String> = None;
    let mut basic_auth_file: Option<PathBuf> = None;
    let mut tls_cert: Option<PathBuf> = None;
    let mut tls_key: Option<PathBuf> = None;
    let mut github_app_config: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                i += 1;
                listen = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("serve --listen needs ADDR".into()))?
                    .clone();
            }
            _ if args[i].starts_with("--listen=") => {
                listen = args[i][9..].to_string();
            }
            "--root" => {
                i += 1;
                multi_root =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --root needs DIR".into())
                    })?));
            }
            _ if args[i].starts_with("--root=") => {
                multi_root = Some(PathBuf::from(&args[i][7..]));
            }
            "--dumb-only" => dumb_only = true,
            "--no-lfs" => disable_lfs = true,
            "--no-web-ui" => disable_web_ui = true,
            "--allow-local-actions" => allow_local_actions = true,
            "--gitweb" => gitweb = true,
            "--basic-auth" => {
                i += 1;
                basic_auth_cli = Some(
                    args.get(i)
                        .ok_or_else(|| {
                            CliError::Usage("serve --basic-auth needs user:pass".into())
                        })?
                        .clone(),
                );
            }
            "--basic-auth-file" => {
                i += 1;
                basic_auth_file = Some(PathBuf::from(
                    args.get(i)
                        .ok_or_else(|| {
                            CliError::Usage("serve --basic-auth-file needs PATH".into())
                        })?
                        .as_str(),
                ));
            }
            "--tls-cert" => {
                i += 1;
                tls_cert =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --tls-cert needs PATH".into())
                    })?));
            }
            _ if args[i].starts_with("--tls-cert=") => {
                tls_cert = Some(PathBuf::from(&args[i][11..]));
            }
            "--tls-key" => {
                i += 1;
                tls_key =
                    Some(PathBuf::from(args.get(i).ok_or_else(|| {
                        CliError::Usage("serve --tls-key needs PATH".into())
                    })?));
            }
            _ if args[i].starts_with("--tls-key=") => {
                tls_key = Some(PathBuf::from(&args[i][10..]));
            }
            "--github-app-config" => {
                i += 1;
                github_app_config = Some(PathBuf::from(args.get(i).ok_or_else(|| {
                    CliError::Usage("serve --github-app-config needs PATH".into())
                })?));
            }
            _ if args[i].starts_with("--github-app-config=") => {
                github_app_config = Some(PathBuf::from(&args[i][20..]));
            }
            other if other.starts_with('-') => {
                return Err(CliError::NotImplemented(format!(
                    "serve option not claimed: {other}"
                )));
            }
            other => {
                if dir.is_some() {
                    return Err(CliError::Usage("serve takes one directory".into()));
                }
                dir = Some(PathBuf::from(other));
            }
        }
        i += 1;
    }
    let is_multi_repo = multi_root.is_some();
    let git_dir = if let Some(ref root) = multi_root {
        std::fs::create_dir_all(root).map_err(|e| CliError::Msg(e.to_string()))?;
        root.clone()
    } else {
        let dir = dir.ok_or_else(|| {
            CliError::Usage("serve <directory> or --root <repos_dir> required".into())
        })?;
        let resolved = resolve_git_dir(&dir)?;
        // Refresh dumb advertisements so additive dumb GETs work beside smart HTTP.
        if let Ok(repo) = Repository::open(&resolved) {
            let _ = update_server_info(&repo);
        }
        resolved
    };
    let addr: SocketAddr = listen
        .parse()
        .map_err(|e| CliError::Usage(format!("bad --listen address: {e}")))?;
    if !addr.ip().is_loopback() {
        eprintln!(
            "{label}: non-loopback bind (LAN/WAN) — configure firewall, --basic-auth, and TLS/HTTPS before exposing publicly"
        );
    }
    let basic_auth = resolve_basic_auth(basic_auth_cli.as_deref(), basic_auth_file.as_deref())?;
    let auth_label = if basic_auth.is_some() {
        "basic-auth=on"
    } else {
        "unauthenticated"
    };
    let tls = match (tls_cert.as_ref(), tls_key.as_ref()) {
        (Some(cert), Some(key)) => Some(load_server_config(cert, key).map_err(CliError::Msg)?),
        (None, None) => None,
        (Some(_), None) => {
            return Err(CliError::Usage(
                "serve --tls-cert requires --tls-key (operator-supplied PEM pair)".into(),
            ));
        }
        (None, Some(_)) => {
            return Err(CliError::Usage(
                "serve --tls-key requires --tls-cert (operator-supplied PEM pair)".into(),
            ));
        }
    };
    let pages = if is_multi_repo {
        Some(arks_server::web_ui::multi_repo_page_handler_full(
            &git_dir,
            allow_local_actions,
            disable_lfs,
            disable_web_ui,
            basic_auth.is_some(),
        ))
    } else if gitweb {
        Some(crate::cmd::bridge::instaweb::gitweb::page_handler(&git_dir))
    } else if !disable_web_ui {
        Some(arks_server::web_ui_page_handler_with_actions(
            &git_dir,
            allow_local_actions,
        ))
    } else {
        None
    };
    let github_app_webhook = match github_app_config {
        Some(ref path) => {
            let cfg = arks_server::github_app_webhook::GithubAppWebhookConfig::load_from_path(path)
                .map_err(CliError::Msg)?;
            Some(Arc::new(
                arks_server::github_app_webhook::GithubAppWebhookState::new(cfg),
            ))
        }
        None => None,
    };
    let stop = Arc::new(AtomicBool::new(false));
    let mut http_opts = ServeHttpOptions {
        dumb_only,
        basic_auth,
        rebind_desired: None,
        tls,
        pages,
        disable_lfs,
        multi_repo_root: is_multi_repo,
        header_timeout: None,
        shutdown_flag: Some(stop.clone()),
        github_app_webhook,
        ..ServeHttpOptions::default()
    };
    let scheme = serve_http_scheme(&http_opts);
    eprintln!("{label} listening on {scheme}://{addr}/ (dumb_only={dumb_only}; {auth_label})");
    if http_opts.tls.is_some() {
        eprintln!(
            "{label}: in-process TLS terminate armed (operator PEMs; ops reverse-proxy still valid)"
        );
    }
    install_serve_config_sighup_partial(label);
    install_graceful_shutdown_signals(stop.clone(), label);
    http_opts.rebind_desired = Some(register_live_http_rebind_slot());
    let result = serve_http_with_opts(git_dir, addr, stop, http_opts)
        .map_err(|e| CliError::Msg(e.to_string()));
    clear_live_http_rebind_slot();
    result
}

/// `http-backend`: CGI program. Stock git takes no arguments and finds the
/// repository from `GIT_PROJECT_ROOT` + `PATH_INFO` (or `PATH_TRANSLATED`);
/// arks also accepts the repository directory as one argument.
/// Cite: <https://git-scm.com/docs/git-http-backend>.
pub fn cmd_http_backend(args: &[String]) -> CliResult<()> {
    let path_info = std::env::var("PATH_INFO").unwrap_or_else(|_| "/info/refs".into());
    let (dir, path) = if args.is_empty() {
        cgi_repo_and_path(&path_info)?
    } else {
        (require_dir(args)?, path_info)
    };
    let mut repo = Repository::open(&dir).or_else(|_| Repository::discover(&dir))?;
    let method = std::env::var("REQUEST_METHOD").unwrap_or_else(|_| "GET".into());
    let query = std::env::var("QUERY_STRING").unwrap_or_default();
    let git_protocol = std::env::var("HTTP_GIT_PROTOCOL")
        .ok()
        .or_else(|| std::env::var("GIT_PROTOCOL").ok());
    let authorization = std::env::var("HTTP_AUTHORIZATION")
        .ok()
        .or_else(|| std::env::var("AUTHORIZATION").ok());
    let destination = std::env::var("HTTP_DESTINATION").ok();
    let lock_token = std::env::var("HTTP_LOCK_TOKEN")
        .ok()
        .or_else(|| std::env::var("HTTP_IF").ok());
    let mut body = Vec::new();
    io::stdin().read_to_end(&mut body)?;
    let host = std::env::var("HTTP_HOST").ok();
    let mut req = HttpRequest::new(method, path, query, body);
    req.git_protocol = git_protocol;
    req.authorization = authorization;
    req.destination = destination;
    req.lock_token = lock_token;
    req.host = host;
    req.cookie = std::env::var("HTTP_COOKIE").ok();
    req.origin = std::env::var("HTTP_ORIGIN").ok();
    req.forwarded_proto = std::env::var("HTTP_X_FORWARDED_PROTO").ok();
    let basic_auth = resolve_basic_auth(None, None)?;
    let resp = handle_smart_http_auth(&mut repo, &req, basic_auth.as_ref())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    print!("Status: {}\r\n", resp.status);
    print!("Content-Type: {}\r\n", resp.content_type);
    if let Some(ref wa) = resp.www_authenticate {
        print!("WWW-Authenticate: {wa}\r\n");
    }
    for (k, v) in &resp.extra_headers {
        print!("{k}: {v}\r\n");
    }
    print!("Content-Length: {}\r\n\r\n", resp.body.len());
    io::stdout().write_all(&resp.body)?;
    Ok(())
}

/// Split a CGI request into the repository directory and the service path
/// (`/info/refs`, `/git-upload-pack`, `/HEAD`, `/objects/...`).
fn cgi_repo_and_path(path_info: &str) -> CliResult<(PathBuf, String)> {
    const SERVICES: &[&str] = &[
        "/info/refs",
        "/git-upload-pack",
        "/git-receive-pack",
        "/HEAD",
        "/objects/",
    ];
    let cut = SERVICES
        .iter()
        .filter_map(|s| path_info.rfind(s))
        .min()
        .ok_or_else(|| CliError::fatal(format!("Request not supported: '{path_info}'")))?;
    let (repo_part, service) = path_info.split_at(cut);
    let dir = match std::env::var("GIT_PROJECT_ROOT") {
        Ok(root) => PathBuf::from(root).join(repo_part.trim_start_matches('/')),
        Err(_) => {
            let translated = std::env::var("PATH_TRANSLATED").map_err(|_| {
                CliError::fatal("No GIT_PROJECT_ROOT or PATH_TRANSLATED from server")
            })?;
            let base = translated
                .strip_suffix(service)
                .ok_or_else(|| CliError::fatal("PATH_TRANSLATED does not end in PATH_INFO"))?;
            PathBuf::from(base)
        }
    };
    let exported = std::env::var_os("GIT_HTTP_EXPORT_ALL").is_some()
        || dir.join("git-daemon-export-ok").is_file()
        || dir.join(".git").join("git-daemon-export-ok").is_file();
    if !exported {
        return Err(CliError::fatal(format!(
            "Repository not exported: '{}'",
            dir.display()
        )));
    }
    Ok((dir, service.to_string()))
}

/// Resolve Basic auth from CLI flags and/or env (`ARKS_HTTP_BASIC` / `ARKS_HTTP_BASIC_FILE`).
fn resolve_basic_auth(
    cli_user_pass: Option<&str>,
    cli_file: Option<&std::path::Path>,
) -> CliResult<Option<BasicAuthConfig>> {
    if let Some(spec) = cli_user_pass {
        return BasicAuthConfig::parse_user_pass(spec)
            .map(Some)
            .map_err(|e| CliError::Usage(e.to_string()));
    }
    if let Some(path) = cli_file {
        return BasicAuthConfig::from_file(path)
            .map(Some)
            .map_err(|e| CliError::Usage(e.to_string()));
    }
    if let Ok(spec) = std::env::var("ARKS_HTTP_BASIC")
        && !spec.trim().is_empty()
    {
        return BasicAuthConfig::parse_user_pass(&spec)
            .map(Some)
            .map_err(|e| CliError::Usage(e.to_string()));
    }
    if let Ok(path) = std::env::var("ARKS_HTTP_BASIC_FILE")
        && !path.trim().is_empty()
    {
        return BasicAuthConfig::from_file(path.trim())
            .map(Some)
            .map_err(|e| CliError::Usage(e.to_string()));
    }
    Ok(None)
}

/// `update-server-info [-f | --force]` in the current repository (arks also
/// takes an optional repository path). Cite: <https://git-scm.com/docs/git-update-server-info>.
pub fn cmd_update_server_info(args: &[String]) -> CliResult<()> {
    let p = parse(
        "update-server-info",
        args,
        &[o("force", 'f', No, true)],
        Mode::default(),
    )?;
    let operands = p.operands();
    let dir = match operands.as_slice() {
        [] => crate::util::open_repo()?.git_dir().to_path_buf(),
        [d] => PathBuf::from(d),
        _ => {
            return Err(CliError::Exit(
                129,
                "usage: git update-server-info [-f | --force]".into(),
            ));
        }
    };
    let repo = Repository::open(&dir).or_else(|_| Repository::discover(&dir))?;
    // FS5 / MAINT-004 closest: refuse under info lock rather than racing writers.
    let info_lock = repo.git_dir().join("info").join("refs.lock");
    if info_lock.is_file() {
        return Err(CliError::Msg(format!(
            "{} (MAINT-004 — update-server-info race refuse while info/refs.lock held; lease ≠ skip)",
            info_lock.display()
        )));
    }
    // The files are always rewritten in full, so --force changes nothing.
    update_server_info(&repo).map_err(|e| CliError::Msg(e.to_string()))
}

fn require_dir(args: &[String]) -> CliResult<PathBuf> {
    let mut dir = None;
    for a in args {
        if a == "--help" || a == "-h" {
            return Err(CliError::Usage(
                "usage: arks upload-pack|receive-pack|http-backend|update-server-info <directory>"
                    .into(),
            ));
        }
        if a.starts_with('-') {
            return Err(CliError::NotImplemented(format!("option not claimed: {a}")));
        }
        if dir.is_some() {
            return Err(CliError::Usage("exactly one directory required".into()));
        }
        dir = Some(PathBuf::from(a));
    }
    dir.ok_or_else(|| CliError::Usage("directory required".into()))
}

fn resolve_git_dir(dir: &std::path::Path) -> CliResult<PathBuf> {
    if let Ok(repo) = Repository::open(dir) {
        return Ok(repo.git_dir().to_path_buf());
    }
    let repo = Repository::discover(dir)?;
    Ok(repo.git_dir().to_path_buf())
}

fn print_serve_help() {
    print!(
        "\
arks serve — self-hosted Git server, LFS endpoint, forge API, and embedded Web UI

Usage:
  arks serve [options] <directory>
  arks serve --root <repos_dir> [options]
  arks serve config show|set|path|validate|sync …
  arks serve ssh-smoke [--listen HOST:PORT] [--git-pack]
  arks serve audit-verify [--repo <dir>] [--require-signed] [--json]

Options:
  --root DIR                 Host multiple repositories under DIR (dashboard at /, repos at /<name>.git)
  --listen ADDR              HTTP/HTTPS bind address (default: 127.0.0.1:8080)
  --no-http                  Disable HTTP/HTTPS listener
  --no-ssh                   Disable in-process SSH listener (default: 127.0.0.1:2222)
  --no-forge                 Disable JSON Forge API listener (default: 127.0.0.1:3920)
  --no-web-ui                Disable embedded SSR Forge Web UI
  --no-lfs                   Disable Git LFS Batch/object endpoint (info/lfs)
  --allow-local-actions      Opt-in local execution for .arks/workflows/*.yml (off by default)
  --dumb-only                Serve dumb HTTP only (disable smart HTTP)
  --basic-auth USER:PASS     Protect HTTP endpoints with Basic authentication
  --basic-auth-file PATH     Load Basic auth credentials from file
  --tls-cert PATH            Enable in-process TLS with PEM certificate (requires --tls-key)
  --tls-key PATH             PEM private key for in-process TLS
  --ssh-host-key PATH        Operator Ed25519 SSH host key
  --authorized-keys PATH     Operator SSH authorized_keys file
  --forge-listen ADDR        JSON Forge API bind address (default: 127.0.0.1:3920)
  --forge-data DIR           JSON Forge API data directory

Ports:
  Standard production ports (dedicated host / reverse proxy): SSH 22, HTTP 80, HTTPS 443
  Default unprivileged loopback binds: HTTP 127.0.0.1:8080, SSH 127.0.0.1:2222, Forge 127.0.0.1:3920
  Note: for LAN/WAN exposure, configure --tls-cert/--tls-key (or TLS reverse proxy) and authentication.
"
    );
}

fn print_serve_http_transitional_help() {
    print!(
        "\
arks serve-http — transitional HTTP-only alias (≡ `arks serve --no-ssh --no-forge`)

Prefer:  arks serve --no-ssh --no-forge [flags…] <directory>
See:     arks serve --help

  --gitweb   also serve the repository browser pages `git instaweb` shows
             (gitweb actions at `/`); git HTTP paths are unchanged
"
    );
}
