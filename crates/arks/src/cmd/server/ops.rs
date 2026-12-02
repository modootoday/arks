//! Operational `arks serve` subcommands (`backup`, `restore`, `ssh-smoke`).

use super::config::load_serve_config_map;
use crate::error::{CliError, CliResult};
use arks_server::{ServeSshOptions, spawn_loopback_ssh};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::PathBuf;
use std::sync::atomic::Ordering;
use std::time::Duration;

pub(super) fn cmd_serve_backup(args: &[String]) -> CliResult<()> {
    let mut out_dir: Option<PathBuf> = None;
    let mut root_dir: Option<PathBuf> = None;
    let mut repo_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--out" | "-o" => {
                i += 1;
                out_dir = Some(PathBuf::from(args.get(i).ok_or_else(|| {
                    CliError::Usage("serve backup --out needs DIR".into())
                })?));
            }
            "--root" => {
                i += 1;
                root_dir = Some(PathBuf::from(args.get(i).ok_or_else(|| {
                    CliError::Usage("serve backup --root needs DIR".into())
                })?));
            }
            "--help" | "-h" => {
                println!(
                    "usage: arks serve backup --out <dir> [--root <multi-repo-dir> | <repo-dir>]"
                );
                return Ok(());
            }
            other if !other.starts_with('-') => repo_dir = Some(PathBuf::from(other)),
            other => {
                return Err(CliError::Usage(format!(
                    "serve backup: unknown flag {other}"
                )));
            }
        }
        i += 1;
    }
    let out = out_dir.ok_or_else(|| CliError::Usage("serve backup requires --out <dir>".into()))?;
    let (src, multi_repo) = match root_dir {
        Some(r) => (r, true),
        None => (repo_dir.unwrap_or_else(|| PathBuf::from(".")), false),
    };
    let manifest = arks_server::backup::backup_server_data(&src, &out, multi_repo)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    println!(
        "backup complete: {} files across {} repos -> {}",
        manifest.files.len(),
        manifest.repos.len(),
        out.display()
    );
    Ok(())
}

pub(super) fn cmd_serve_restore(args: &[String]) -> CliResult<()> {
    let mut verify_only = false;
    let mut target: Option<PathBuf> = None;
    let mut backup_dir: Option<PathBuf> = None;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--verify" => verify_only = true,
            "--to" => {
                i += 1;
                target = Some(PathBuf::from(args.get(i).ok_or_else(|| {
                    CliError::Usage("serve restore --to needs DIR".into())
                })?));
            }
            "--help" | "-h" => {
                println!("usage: arks serve restore [--verify] <backup-dir> [--to <dir>]");
                return Ok(());
            }
            other if !other.starts_with('-') => backup_dir = Some(PathBuf::from(other)),
            other => {
                return Err(CliError::Usage(format!(
                    "serve restore: unknown flag {other}"
                )));
            }
        }
        i += 1;
    }
    let bak =
        backup_dir.ok_or_else(|| CliError::Usage("serve restore requires <backup-dir>".into()))?;
    let report = arks_server::backup::restore_server_data(&bak, target.as_deref(), verify_only)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if verify_only {
        println!(
            "backup verified: {} files across {} repos (OK)",
            report.files_verified, report.repos_verified
        );
    } else if let Some(to) = report.restored_to {
        println!(
            "restore complete: {} files across {} repos -> {}",
            report.files_verified,
            report.repos_verified,
            to.display()
        );
    }
    Ok(())
}

/// `arks serve ssh-smoke` — SSH banner diagnostic against a listener, or (`--git-pack`)
/// against an ephemeral in-process listener. A green smoke is not the B1/B2 proof
/// (that is the Docker receipt); never spawns ssh/git/gh.
pub(super) fn cmd_serve_ssh_smoke(args: &[String]) -> CliResult<()> {
    if args.iter().any(|a| a == "-h" || a == "--help") {
        eprintln!(
            "arks serve ssh-smoke [--listen HOST:PORT] [--git-pack]\n  \
             SSH banner check against serve ssh_listen (or --listen); exit 0 only when an \
             SSH-2.0 banner arrives.\n  \
             --git-pack: start an ephemeral in-process SSH listener, exchange \
             identification and read its KEXINIT.\n  \
             Diagnostic only: B1/B2 (OpenSSH wire, git clone ssh://) are proven by Docker \
             receipts, not by this smoke. Never spawns git/gh/ssh CLI."
        );
        return Ok(());
    }
    let mut listen = None;
    let mut git_pack = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--listen" => {
                i += 1;
                listen = Some(
                    args.get(i)
                        .ok_or_else(|| CliError::Usage("ssh-smoke --listen needs ADDR".into()))?
                        .clone(),
                );
            }
            other if other.starts_with("--listen=") => {
                listen = Some(other[9..].to_string());
            }
            "--git-pack" => git_pack = true,
            other if other.starts_with('-') => {
                return Err(CliError::Usage(format!(
                    "arks serve ssh-smoke: unknown `{other}`"
                )));
            }
            other => {
                return Err(CliError::Usage(format!(
                    "arks serve ssh-smoke: unexpected `{other}`"
                )));
            }
        }
        i += 1;
    }

    if git_pack {
        return cmd_serve_ssh_git_pack_smoke();
    }

    let map = load_serve_config_map().unwrap_or_default();
    let addr_s = listen
        .or_else(|| map.get("ssh_listen").cloned())
        .or_else(|| map.get("runtime_ssh_listen").cloned())
        .unwrap_or_else(|| "127.0.0.1:2222".into());
    let addr: SocketAddr = addr_s
        .parse()
        .map_err(|e| CliError::Usage(format!("ssh-smoke bad ADDR `{addr_s}`: {e}")))?;

    println!("ssh_smoke=banner");
    println!("listen={addr}");
    println!("spawns_ssh_cli=never");
    println!("ssh_git_e2e=not_checked_by_smoke (B1/B2 Docker receipt)");

    match TcpStream::connect_timeout(&addr, Duration::from_secs(2)) {
        Ok(mut stream) => {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
            let mut buf = [0u8; 256];
            match stream.read(&mut buf) {
                Ok(n) if n > 0 => {
                    let banner = String::from_utf8_lossy(&buf[..n]);
                    let line = banner.lines().next().unwrap_or("").trim();
                    println!("tcp_connect=ok");
                    println!(
                        "banner_preview={}",
                        line.chars().take(120).collect::<String>()
                    );
                    if line.starts_with("SSH-2.0-") {
                        println!("ssh_banner=ok");
                        Ok(())
                    } else {
                        println!("ssh_banner=unexpected");
                        Err(CliError::Msg(
                            "arks serve ssh-smoke: banner not SSH-2.0-*".into(),
                        ))
                    }
                }
                Ok(_) | Err(_) => {
                    println!("tcp_connect=ok");
                    println!("ssh_banner=none");
                    Err(CliError::Msg(format!(
                        "arks serve ssh-smoke: connected to {addr} but no SSH banner within 2s \
                         (is `arks serve` running with SSH enabled?)"
                    )))
                }
            }
        }
        Err(e) => {
            println!("tcp_connect=fail");
            println!("ssh_banner=none");
            println!("error={e}");
            Err(CliError::Msg(format!(
                "arks serve ssh-smoke: connect fail ({e})"
            )))
        }
    }
}

/// Ephemeral in-process SSH listener + native client identification exchange and
/// KEXINIT read. Diagnostic only (B1/B2 proof is the Docker receipt); never spawns
/// ssh/git/gh.
fn cmd_serve_ssh_git_pack_smoke() -> CliResult<()> {
    println!("ssh_smoke=git-pack");
    println!("spawns_ssh_cli=never");
    println!("ssh_git_e2e=not_checked_by_smoke (B1/B2 Docker receipt)");

    let opts = ServeSshOptions::with_defaults(
        "127.0.0.1:0".parse().expect("loopback"),
        PathBuf::from("."),
    );
    let (addr, stop, handle) =
        spawn_loopback_ssh(opts).map_err(|e| CliError::Msg(e.to_string()))?;
    println!("durable_listen={addr}");

    let client = (|| -> CliResult<()> {
        let mut stream = TcpStream::connect_timeout(&addr, Duration::from_secs(2))
            .map_err(|e| CliError::Msg(format!("git-pack smoke connect fail ({e})")))?;
        let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
        let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));
        let mut buf = [0u8; 256];
        let n = stream.read(&mut buf).unwrap_or(0);
        let banner = String::from_utf8_lossy(&buf[..n]);
        let line = banner.lines().next().unwrap_or("").trim();
        println!("tcp_connect=ok");
        println!(
            "banner_preview={}",
            line.chars().take(120).collect::<String>()
        );
        if !line.starts_with("SSH-2.0-") {
            return Err(CliError::Msg(
                "git-pack smoke: listener banner not SSH-2.0-*".into(),
            ));
        }
        println!("ssh_banner=ok");
        // Client identification (RFC 4253) so server advances past empty-peer path.
        stream
            .write_all(b"SSH-2.0-arks_ssh_smoke\r\n")
            .map_err(|e| CliError::Msg(format!("git-pack smoke id write: {e}")))?;
        println!("client_id_exchange=sent");
        // RFC 4253 §7.1: the server's first binary packet is SSH_MSG_KEXINIT (20):
        // uint32 packet_length, byte padding_length, then the message number.
        let mut wire: Vec<u8> = match banner.find("\r\n") {
            Some(end) => buf[end + 2..n].to_vec(),
            None => Vec::new(),
        };
        let mut more = [0u8; 512];
        while wire.len() < 6 {
            match stream.read(&mut more) {
                Ok(m) if m > 0 => wire.extend_from_slice(&more[..m]),
                _ => break,
            }
        }
        println!("server_followup_bytes={}", wire.len());
        if wire.len() < 6 || wire[5] != 20 {
            println!("server_kexinit=none");
            return Err(CliError::Msg(
                "git-pack smoke: no SSH_MSG_KEXINIT from the listener within 2s".into(),
            ));
        }
        println!("server_kexinit=ok");
        println!("git_over_ssh_smoke=ok");
        Ok(())
    })();

    stop.store(true, Ordering::SeqCst);
    match handle.join() {
        Ok(Ok(())) => println!("durable_stop=ok"),
        Ok(Err(e)) => eprintln!("note: ephemeral SSH listener stop err: {e}"),
        Err(_) => eprintln!("note: ephemeral SSH listener join panic"),
    }
    client
}
