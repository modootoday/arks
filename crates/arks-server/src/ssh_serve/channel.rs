use super::auth::{
    SshAuthIdentity, check_ssh_repo_rbac, is_publickey_or_cert_authorized, resolve_ssh_identity,
    verify_publickey_against_authorized, verify_userauth_publickey_or_cert,
};
use super::end::{wait_for_the_close, wait_for_the_end};
use super::transport::SshTransport;
use super::{
    HostEd25519, SSH_CHANNEL_INBOX_MAX_BYTES, SSH_LFS_TOKEN_TTL_SECS, SSH_LOCAL_INITIAL_WINDOW,
    SSH_LOCAL_MAX_PACKET, SSH_LOCAL_WINDOW_REFILL_THRESHOLD, path_status, read_ssh_bytes, read_u32,
    sign_ssh_ed25519, ssh_name_list, ssh_string,
};
use crate::push_policy::Pusher;
use crate::stdio::{receive_pack_stream_as, upload_pack_stream, upload_pack_stream_with_protocol};
use crate::web_ui::store::ForgeStore;
use arks_repo::Repository;
use ring::rand::{SecureRandom, SystemRandom};
use sha2::{Digest, Sha256};
use std::collections::VecDeque;
use std::io::{Cursor, Read, Write};
use std::path::{Component, Path};

/// Parse `git-upload-pack`, `git-receive-pack`, or `git-lfs-authenticate` from an SSH `exec` command.
pub(super) fn parse_git_exec_service(cmd: &str) -> Option<&'static str> {
    if cmd.contains('\0') {
        return None;
    }
    let c = cmd.trim().trim_matches('\'').trim_matches('"');
    let first = c.split_whitespace().next().unwrap_or("");
    let base = first.rsplit('/').next().unwrap_or(first);
    match base {
        "git-upload-pack" | "upload-pack" => Some("git-upload-pack"),
        "git-receive-pack" | "receive-pack" => Some("git-receive-pack"),
        "git-lfs-authenticate" => Some("git-lfs-authenticate"),
        _ => None,
    }
}

/// Split simple shell-quoted words from an SSH `exec` command string (rejecting NUL bytes).
fn split_ssh_exec_args(cmd: &str) -> Result<Vec<String>, String> {
    if cmd.contains('\0') {
        return Err("invalid ssh exec command: NUL byte rejected".into());
    }
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quote: Option<char> = None;
    let mut in_token = false;
    for ch in cmd.chars() {
        match quote {
            Some(q) if ch == q => {
                quote = None;
            }
            Some(_) => {
                cur.push(ch);
            }
            None if ch == '\'' || ch == '"' => {
                quote = Some(ch);
                in_token = true;
            }
            None if ch.is_whitespace() => {
                if in_token {
                    out.push(std::mem::take(&mut cur));
                    in_token = false;
                }
            }
            None => {
                cur.push(ch);
                in_token = true;
            }
        }
    }
    if quote.is_some() {
        return Err("unterminated quote in ssh exec command".into());
    }
    if in_token {
        out.push(cur);
    }
    Ok(out)
}

/// Parse `git-lfs-authenticate <repo> <upload|download>` into `(repo_arg, operation)`.
fn parse_lfs_authenticate_args(cmd: &str) -> Result<(String, &'static str), String> {
    let args = split_ssh_exec_args(cmd)?;
    if args.len() != 3 {
        return Err(format!(
            "git-lfs-authenticate expects 2 arguments (<repo> <upload|download>), got {}",
            args.len().saturating_sub(1)
        ));
    }
    let repo_arg = args[1].clone();
    let op = match args[2].as_str() {
        "upload" => "upload",
        "download" => "download",
        other => {
            return Err(format!(
                "git-lfs-authenticate unsupported operation '{other}' (expected upload|download)"
            ));
        }
    };
    Ok((repo_arg, op))
}

/// Strictly validate and sanitize `<repo>` passed to `git-lfs-authenticate` in both
/// single-repo and multi-repo modes. Rejects path traversal (`..`), backslashes (`\`),
/// query/fragment delimiters (`?`, `#`), whitespace, control characters, empty segments,
/// and hidden dot-segments. In single-repo mode, `.` or an empty/`/` path omits the
/// repository path segment (`None` -> `{base}/info/lfs`).
pub(super) fn sanitize_lfs_repo_arg(
    repo_arg: &str,
    is_single_repo: bool,
) -> Result<Option<String>, String> {
    if repo_arg.contains("..")
        || repo_arg
            .chars()
            .any(|c| c.is_control() || c.is_whitespace() || matches!(c, '\\' | '?' | '#'))
    {
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    let rel = repo_arg.trim_matches('/');
    if rel.is_empty() || rel == "." {
        if is_single_repo {
            return Ok(None);
        }
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    if rel.contains("//") {
        return Err(format!(
            "invalid git-lfs-authenticate repo path: {repo_arg}"
        ));
    }
    for seg in rel.split('/') {
        if seg.is_empty() || seg == "." || seg == ".." || seg.starts_with('.') {
            return Err(format!(
                "invalid git-lfs-authenticate repo path: {repo_arg}"
            ));
        }
    }
    Ok(Some(rel.to_string()))
}

/// Generate a Git LFS SSH authenticate JSON line and register the ephemeral scoped
/// Bearer token in [`crate::lfs`] for HTTP verification:
/// `{"href":"...","header":{"Authorization":"Bearer ..."},"expires_in":3600}\n`.
fn build_lfs_authenticate_json(
    repo_arg: &str,
    is_single_repo: bool,
    repo_common_dir: &Path,
    op_upload: bool,
    effective_user: Option<&str>,
    reached: Option<std::net::IpAddr>,
) -> Result<String, String> {
    let sanitized_rel = sanitize_lfs_repo_arg(repo_arg, is_single_repo)?;
    let base_raw = std::env::var("ARKS_SERVE_LFS_BASE_URL")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            std::env::var("ARKS_SERVE_PUBLIC_URL")
                .ok()
                .filter(|s| !s.trim().is_empty())
        })
        .unwrap_or_else(|| crate::serve::http_base_url(reached));
    let base = base_raw.trim().trim_end_matches('/');
    let href = match sanitized_rel {
        Some(rel) => format!("{base}/{rel}/info/lfs"),
        None => format!("{base}/info/lfs"),
    };

    let rng = SystemRandom::new();
    let mut raw_token = [0u8; 32];
    rng.fill(&mut raw_token)
        .map_err(|_| "CSPRNG failure generating LFS bearer token".to_string())?;
    let mut token = String::with_capacity(9 + 64);
    token.push_str(crate::lfs::SSH_LFS_TOKEN_PREFIX);
    for byte in raw_token {
        use std::fmt::Write as _;
        let _ = write!(&mut token, "{byte:02x}");
    }
    crate::lfs::register_ssh_lfs_token_for_user(
        token.clone(),
        repo_common_dir,
        op_upload,
        SSH_LFS_TOKEN_TTL_SECS,
        effective_user,
    );
    let payload = serde_json::json!({
        "href": href,
        "header": {
            "Authorization": format!("Bearer {token}")
        },
        "expires_in": SSH_LFS_TOKEN_TTL_SECS,
    });
    Ok(format!("{payload}\n"))
}

fn extract_ssh_exec_path_arg(exec_cmd: &str) -> Result<String, String> {
    if exec_cmd.contains('\0') {
        return Err("invalid ssh exec command: NUL byte rejected".into());
    }
    let trimmed = exec_cmd.trim();
    let mut parts = trimmed.splitn(2, char::is_whitespace);
    let _svc = parts.next().unwrap_or("");
    let raw = parts.next().unwrap_or("").trim();
    let unquoted = if (raw.starts_with('\'') && raw.ends_with('\'') && raw.len() >= 2)
        || (raw.starts_with('"') && raw.ends_with('"') && raw.len() >= 2)
    {
        &raw[1..raw.len() - 1]
    } else {
        raw
    };
    if unquoted.contains('\0') {
        return Err("invalid multi-repo ssh path: NUL byte rejected".into());
    }
    Ok(unquoted.to_string())
}

/// Resolve a single repository or multi-repo child under `base_path` from an SSH `exec` command.
///
/// Multi-repo roots (`INT-S04`) accept `<root>/<repo>.git`, `<root>/<repo>`, or
/// `<root>/<repo>/.git`, strictly rejecting `..`, NUL, backslashes, hidden segments,
/// and canonical path escapes (including symlinks outside `base_path`).
pub(super) fn open_ssh_repo(base_path: &Path, exec_cmd: &str) -> Result<Repository, String> {
    if exec_cmd.contains('\0') {
        return Err("invalid ssh exec command: NUL byte rejected".into());
    }
    // Single-repo mode: `base_path` (or `base_path/.git`) is itself a repository.
    if base_path.join("HEAD").is_file() {
        return Repository::open(base_path)
            .map_err(|e| format!("open repo {}: {e}", base_path.display()));
    }
    let dot_git = base_path.join(".git");
    if dot_git.join("HEAD").is_file() {
        return Repository::open(&dot_git)
            .map_err(|e| format!("open repo {}: {e}", dot_git.display()));
    }

    // Multi-repo root mode: extract and strictly validate target repo under `base_path`.
    let arg = extract_ssh_exec_path_arg(exec_cmd)?;
    if arg.is_empty() || arg.contains("..") || arg.contains('\\') || arg.contains('\0') {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }
    let rel = arg.trim_start_matches('/').trim_end_matches('/');
    if rel.is_empty() || rel.contains("//") {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }
    let mut seg_count = 0usize;
    for comp in Path::new(rel).components() {
        match comp {
            Component::Normal(os) => {
                let Some(seg) = os.to_str() else {
                    return Err(format!("invalid multi-repo ssh path: {arg}"));
                };
                if seg.is_empty()
                    || seg.starts_with('.')
                    || seg.contains("..")
                    || seg.contains('\\')
                    || seg.contains('\0')
                {
                    return Err(format!("invalid multi-repo ssh path: {arg}"));
                }
                seg_count += 1;
            }
            _ => return Err(format!("invalid multi-repo ssh path: {arg}")),
        }
    }
    if seg_count == 0 {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }
    let clean = rel.trim_end_matches(".git");
    if clean.is_empty() || clean.ends_with('/') {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }
    if Path::new(clean)
        .file_name()
        .and_then(|n| n.to_str())
        .is_none_or(|n| n.is_empty() || n.starts_with('.'))
    {
        return Err(format!("invalid multi-repo ssh path: {arg}"));
    }

    let canon_base = std::fs::canonicalize(base_path)
        .map_err(|e| format!("open repo root {}: {e}", base_path.display()))?;
    let candidates = [
        base_path.join(format!("{clean}.git")),
        base_path.join(clean),
        base_path.join(clean).join(".git"),
    ];
    for candidate in candidates {
        if !candidate.join("HEAD").is_file() {
            continue;
        }
        let canon_cand = std::fs::canonicalize(&candidate)
            .map_err(|e| format!("open repo {}: {e}", candidate.display()))?;
        if !canon_cand.starts_with(&canon_base) || canon_cand == canon_base {
            return Err(format!("invalid multi-repo ssh path (escapes root): {arg}"));
        }
        return Repository::open(&canon_cand)
            .map_err(|e| format!("open repo {}: {e}", canon_cand.display()));
    }
    Err(format!(
        "open repo {}: not found under {}",
        arg,
        base_path.display()
    ))
}

/// Dispatch session `exec` into existing pack stdio paths (Partial; not Claimed SSH channel e2e).
pub(super) fn dispatch_git_exec_to_pack(
    repo_path: &Path,
    exec_cmd: &str,
) -> Result<String, String> {
    let Some(svc) = parse_git_exec_service(exec_cmd) else {
        return Err(format!("exec not git-upload-pack|receive-pack: {exec_cmd}"));
    };
    let mut repo = open_ssh_repo(repo_path, exec_cmd)?;
    // Empty duplex: proves dispatch wiring into pack entrypoints; real SSH channel IO Partial.
    let mut buf = Cursor::new(Vec::<u8>::new());
    match svc {
        "git-upload-pack" => match upload_pack_stream(&repo, &mut buf) {
            Ok(()) => Ok(
                "channel_exec=git-upload-pack dispatched upload_pack_stream ok \
                 (Partial empty-peer; Claimed SSH channel e2e Missing)"
                    .to_string(),
            ),
            Err(e) => Ok(format!(
                "channel_exec=git-upload-pack dispatch reached upload_pack_stream err={e} \
                 (Partial; empty peer expected; not Claimed)"
            )),
        },
        "git-receive-pack" => {
            let store = ForgeStore::load_shared(repo.common_dir());
            if store.corrupt {
                return Err("forge store is corrupted (fail-closed)".into());
            }
            if store.archived {
                return Err("repository is archived (read-only)".into());
            }
            match receive_pack_stream_as(&mut repo, &mut buf, &Pusher::ssh()) {
                Ok(()) => Ok(
                    "channel_exec=git-receive-pack dispatched receive_pack_stream ok \
                     (Partial empty-peer; Claimed SSH channel e2e Missing)"
                        .to_string(),
                ),
                Err(e) => Ok(format!(
                    "channel_exec=git-receive-pack dispatch reached receive_pack_stream err={e} \
                     (Partial; empty peer expected; not Claimed)"
                )),
            }
        }
        _ => Err(format!("unknown service {svc}")),
    }
}

pub(super) fn channel_git_hookup_scaffold(repo_path: &Path) -> String {
    let st = path_status(repo_path);
    let up = dispatch_git_exec_to_pack(repo_path, "git-upload-pack '.'");
    let rp = dispatch_git_exec_to_pack(repo_path, "git-receive-pack '.'");
    format!(
        "channel_session=partial_dispatch; repo_path={} ({st}); upload={:?}; receive={:?}; \
         design ≠ Claimed SSH git subsystem e2e",
        repo_path.display(),
        up,
        rp
    )
}

/// SSH session channel + `env` (`GIT_PROTOCOL`) + `exec` → live pack / LFS authenticate.
pub(super) fn run_session_channel_pack(
    transport: &mut SshTransport<'_>,
    repo_path: &Path,
    auth_id: &SshAuthIdentity,
    notes: &mut Vec<String>,
) -> Result<(), String> {
    let mut peer_chan: Option<u32> = None;
    let mut peer_initial_window: u32 = 0;
    let mut peer_max_packet: u32 = SSH_LOCAL_MAX_PACKET;
    let our_chan: u32 = 0;
    let mut exec_cmd: Option<String> = None;
    let mut git_protocol: Option<String> = None;

    for _ in 0..64 {
        let msg = transport
            .read_packet(65_536)
            .map_err(|e| format!("wire_channel=timeout_or_err ({e})"))?;
        match msg.first().copied() {
            Some(90) => {
                // SSH_MSG_CHANNEL_OPEN
                let mut off = 1usize;
                let chan_type = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                let sender = read_u32(&msg, &mut off).unwrap_or(0);
                peer_initial_window = read_u32(&msg, &mut off).unwrap_or(0);
                peer_max_packet = read_u32(&msg, &mut off)
                    .unwrap_or(SSH_LOCAL_MAX_PACKET)
                    .max(1);
                notes.push(format!(
                    "wire_CHANNEL_OPEN={} sender={sender} peer_window={peer_initial_window} peer_max_pkt={peer_max_packet}",
                    String::from_utf8_lossy(&chan_type)
                ));
                if chan_type.as_slice() != b"session" {
                    let mut fail = vec![92]; // CHANNEL_OPEN_FAILURE
                    fail.extend_from_slice(&sender.to_be_bytes());
                    fail.extend_from_slice(&2u32.to_be_bytes()); // SSH_OPEN_ADMINISTRATIVELY_PROHIBITED
                    fail.extend(ssh_string(b"only session"));
                    fail.extend(ssh_string(b""));
                    let _ = transport.write_packet(&fail);
                    return Err("channel_open=non_session".into());
                }
                peer_chan = Some(sender);
                let mut conf = vec![91]; // CHANNEL_OPEN_CONFIRMATION
                conf.extend_from_slice(&sender.to_be_bytes());
                conf.extend_from_slice(&our_chan.to_be_bytes());
                conf.extend_from_slice(&SSH_LOCAL_INITIAL_WINDOW.to_be_bytes());
                conf.extend_from_slice(&SSH_LOCAL_MAX_PACKET.to_be_bytes());
                transport
                    .write_packet(&conf)
                    .map_err(|e| format!("channel_open_confirm=write_err ({e})"))?;
            }
            Some(93) => {
                // RFC 4254 SSH_MSG_CHANNEL_WINDOW_ADJUST received prior to exec.
                let mut off = 1usize;
                let _recip = read_u32(&msg, &mut off).unwrap_or(0);
                let bytes_to_add = read_u32(&msg, &mut off).unwrap_or(0);
                peer_initial_window = peer_initial_window.saturating_add(bytes_to_add);
            }
            Some(98) => {
                // CHANNEL_REQUEST
                let mut off = 1usize;
                let recip = read_u32(&msg, &mut off).unwrap_or(0);
                let req = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                let want_reply = msg.get(off).copied().unwrap_or(0) != 0;
                if off < msg.len() {
                    off += 1;
                }
                if recip != our_chan {
                    notes.push(format!("wire_CHANNEL_REQUEST=wrong_recip={recip}"));
                }
                if req.as_slice() == b"exec" {
                    let cmd = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                    let cmd_s = String::from_utf8_lossy(&cmd).into_owned();
                    notes.push(format!("wire_CHANNEL_REQUEST_exec={cmd_s}"));
                    if want_reply {
                        let mut ok = vec![99]; // CHANNEL_SUCCESS
                        ok.extend_from_slice(&peer_chan.unwrap_or(0).to_be_bytes());
                        transport
                            .write_packet(&ok)
                            .map_err(|e| format!("channel_success=write_err ({e})"))?;
                    }
                    exec_cmd = Some(cmd_s);
                    break;
                }
                if req.as_slice() == b"env" {
                    let var_name = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                    let var_value = read_ssh_bytes(&msg, &mut off).unwrap_or_default();
                    if var_name.as_slice() == b"GIT_PROTOCOL" {
                        let val_s = String::from_utf8_lossy(&var_value).into_owned();
                        notes.push(format!("wire_CHANNEL_REQUEST_env=GIT_PROTOCOL={val_s}"));
                        git_protocol = Some(val_s);
                    } else {
                        notes.push(format!(
                            "wire_CHANNEL_REQUEST_env={}",
                            String::from_utf8_lossy(&var_name)
                        ));
                    }
                    if want_reply {
                        let mut ok = vec![99]; // CHANNEL_SUCCESS
                        ok.extend_from_slice(&peer_chan.unwrap_or(0).to_be_bytes());
                        transport
                            .write_packet(&ok)
                            .map_err(|e| format!("channel_env_success=write_err ({e})"))?;
                    }
                    continue;
                }
                if req.as_slice() == b"subsystem" {
                    // git uses exec, not subsystem; refuse cleanly.
                    notes.push("wire_CHANNEL_REQUEST_subsystem=refused".into());
                    if want_reply {
                        let mut fail = vec![100];
                        fail.extend_from_slice(&peer_chan.unwrap_or(0).to_be_bytes());
                        let _ = transport.write_packet(&fail);
                    }
                    continue;
                }
                notes.push(format!(
                    "wire_CHANNEL_REQUEST_ack={}",
                    String::from_utf8_lossy(&req)
                ));
                if want_reply {
                    let mut ok = vec![99]; // CHANNEL_SUCCESS
                    ok.extend_from_slice(&peer_chan.unwrap_or(0).to_be_bytes());
                    let _ = transport.write_packet(&ok);
                }
            }
            Some(1) => {
                notes.push("wire_channel_peer_disconnect".into());
                break;
            }
            Some(96) | Some(97) => {
                notes.push(format!(
                    "wire_channel_early_eof_or_close={}",
                    msg.first().copied().unwrap_or(0)
                ));
                break;
            }
            Some(2) | Some(4) => {
                // ignore / debug
            }
            other => {
                notes.push(format!("wire_channel_msg={}", other.unwrap_or(0)));
            }
        }
    }

    let Some(peer) = peer_chan else {
        return Err("channel_open=missing".into());
    };
    let Some(cmd) = exec_cmd else {
        return Err("channel_exec=missing".into());
    };

    let mut client_closed = false;
    let exit_code: u32 = if parse_git_exec_service(&cmd).is_some() {
        let mut pipe = SshChannelPipe {
            transport,
            peer_channel: peer,
            max_data: (peer_max_packet as usize).clamp(1, 16_384),
            local_window_remaining: SSH_LOCAL_INITIAL_WINDOW,
            local_window_consumed: 0,
            peer_window_remaining: peer_initial_window,
            inbox: VecDeque::new(),
            eof: false,
            closed: false,
        };
        let code = match dispatch_git_exec_live(
            repo_path,
            &cmd,
            git_protocol.as_deref(),
            auth_id,
            &mut pipe,
        ) {
            Ok(pack_note) => {
                notes.push(pack_note);
                0
            }
            Err(e) => {
                notes.push(e);
                1
            }
        };
        client_closed = pipe.closed;
        code
    } else if cmd.trim() == "true" || cmd.trim().is_empty() {
        // B1 OpenSSH probe uses `ssh … true`; succeed with empty body.
        notes.push("channel_exec=true_ok".into());
        0
    } else {
        notes.push(format!("channel_exec=unsupported ({cmd})"));
        127
    };

    // Stock OpenSSH/git require exit-status before EOF/CLOSE or the client
    // treats the remote command as failed (clone_rc=128) even after a good pack.
    send_channel_exit_status(transport, peer, exit_code)?;
    let mut eof_pkt = vec![96]; // CHANNEL_EOF
    eof_pkt.extend_from_slice(&peer.to_be_bytes());
    transport
        .write_packet(&eof_pkt)
        .map_err(|e| format!("channel_eof=write_err ({e})"))?;
    let mut close_pkt = vec![97]; // CHANNEL_CLOSE
    close_pkt.extend_from_slice(&peer.to_be_bytes());
    transport
        .write_packet(&close_pkt)
        .map_err(|e| format!("channel_close=write_err ({e})"))?;
    // Ensure CHANNEL_DATA / exit-status reached the peer before TCP teardown.
    let _ = transport.flush();
    if !client_closed {
        wait_for_the_close(|time| {
            let _ = transport.set_read_timeout(Some(time));
            transport.read_packet(65_536).ok()
        });
    }
    let _ = transport.stop_sending();
    wait_for_the_end(|time| {
        let _ = transport.set_read_timeout(Some(time));
        transport.read_packet(65_536).ok()
    });
    if exit_code == 0 {
        Ok(())
    } else {
        Err(format!("channel_exec=exit_status={exit_code}"))
    }
}

fn send_channel_exit_status(
    transport: &mut SshTransport<'_>,
    peer_channel: u32,
    code: u32,
) -> Result<(), String> {
    let mut pkt = vec![98]; // SSH_MSG_CHANNEL_REQUEST
    pkt.extend_from_slice(&peer_channel.to_be_bytes());
    pkt.extend(ssh_string(b"exit-status"));
    pkt.push(0); // want_reply = false
    pkt.extend_from_slice(&code.to_be_bytes());
    transport
        .write_packet(&pkt)
        .map_err(|e| format!("exit_status=write_err ({e})"))
}

fn send_channel_window_adjust(
    transport: &mut SshTransport<'_>,
    peer_channel: u32,
    bytes_to_add: u32,
) -> Result<(), String> {
    let mut pkt = Vec::with_capacity(9);
    pkt.push(93); // SSH_MSG_CHANNEL_WINDOW_ADJUST (RFC 4254 §5.2)
    pkt.extend_from_slice(&peer_channel.to_be_bytes());
    pkt.extend_from_slice(&bytes_to_add.to_be_bytes());
    transport
        .write_packet(&pkt)
        .map_err(|e| format!("window_adjust=write_err ({e})"))
}

/// Duplex adapter: SSH CHANNEL_DATA ↔ Read+Write for pack sessions, enforcing
/// bidirectional RFC 4254 `SSH_MSG_CHANNEL_WINDOW_ADJUST` flow control (`NET-02`)
/// and transparent mid-session rekeying via [`SshTransport`].
pub(super) struct SshChannelPipe<'a, 'b> {
    pub(super) transport: &'a mut SshTransport<'b>,
    pub(super) peer_channel: u32,
    pub(super) max_data: usize,
    pub(super) local_window_remaining: u32,
    pub(super) local_window_consumed: u32,
    pub(super) peer_window_remaining: u32,
    pub(super) inbox: VecDeque<u8>,
    pub(super) eof: bool,
    pub(super) closed: bool,
}

impl SshChannelPipe<'_, '_> {
    fn consume_local_window(&mut self, bytes: usize) -> std::io::Result<()> {
        let delta = u32::try_from(bytes).unwrap_or(u32::MAX);
        self.local_window_remaining = self.local_window_remaining.saturating_sub(delta);
        self.local_window_consumed = self.local_window_consumed.saturating_add(delta);
        if self.local_window_consumed >= SSH_LOCAL_WINDOW_REFILL_THRESHOLD
            || (self.local_window_remaining < SSH_LOCAL_WINDOW_REFILL_THRESHOLD
                && self.local_window_consumed > 0)
        {
            let add = self.local_window_consumed;
            send_channel_window_adjust(self.transport, self.peer_channel, add)
                .map_err(std::io::Error::other)?;
            self.local_window_remaining = self.local_window_remaining.saturating_add(add);
            self.local_window_consumed = 0;
        }
        Ok(())
    }

    /// Read and dispatch one incoming encrypted SSH packet, updating inbox,
    /// local/peer flow-control windows, rekey state, and EOF/CLOSE flags.
    fn pump_one_packet(&mut self) -> std::io::Result<()> {
        let msg = self
            .transport
            .read_packet(65_536)
            .map_err(std::io::Error::other)?;
        match msg.first().copied() {
            Some(1) => {
                // SSH_MSG_DISCONNECT (RFC 4253 §11.1): peer terminated transport.
                self.eof = true;
                self.closed = true;
            }
            Some(94) => {
                // SSH_MSG_CHANNEL_DATA
                let mut off = 1usize;
                let _recip = read_u32(&msg, &mut off).unwrap_or(0);
                if let Some(data) = read_ssh_bytes(&msg, &mut off) {
                    let n = data.len();
                    if self.inbox.len().saturating_add(n) > SSH_CHANNEL_INBOX_MAX_BYTES {
                        return Err(std::io::Error::new(
                            std::io::ErrorKind::InvalidData,
                            format!(
                                "SSH channel inbox exceeded {SSH_CHANNEL_INBOX_MAX_BYTES}-byte cap"
                            ),
                        ));
                    }
                    self.inbox.extend(data);
                }
            }
            Some(95) => {
                // SSH_MSG_CHANNEL_EXTENDED_DATA also consumes local window per RFC 4254 §5.2.
                let mut off = 1usize;
                let _recip = read_u32(&msg, &mut off).unwrap_or(0);
                let _data_type = read_u32(&msg, &mut off).unwrap_or(0);
                if let Some(data) = read_ssh_bytes(&msg, &mut off) {
                    self.consume_local_window(data.len())?;
                }
            }
            Some(93) => {
                // SSH_MSG_CHANNEL_WINDOW_ADJUST from peer increases our send budget.
                let mut off = 1usize;
                let _recip = read_u32(&msg, &mut off).unwrap_or(0);
                let bytes_to_add = read_u32(&msg, &mut off).unwrap_or(0);
                self.peer_window_remaining =
                    self.peer_window_remaining.saturating_add(bytes_to_add);
            }
            Some(96) => {
                // SSH_MSG_CHANNEL_EOF closes peer->server data; peer may still send WINDOW_ADJUST.
                self.eof = true;
            }
            Some(97) => {
                // SSH_MSG_CHANNEL_CLOSE terminates both directions.
                self.eof = true;
                self.closed = true;
            }
            Some(98) => {
                // Unexpected late request — fail if want_reply.
                let mut off = 1usize;
                let _ = read_u32(&msg, &mut off);
                let _ = read_ssh_bytes(&msg, &mut off);
                let want_reply = msg.get(off).copied().unwrap_or(0) != 0;
                if want_reply {
                    let mut fail = vec![100];
                    fail.extend_from_slice(&self.peer_channel.to_be_bytes());
                    let _ = self.transport.write_packet(&fail);
                }
            }
            Some(2) | Some(4) => {}
            _ => {}
        }
        Ok(())
    }

    /// Best-effort stderr diagnostic over `SSH_MSG_CHANNEL_EXTENDED_DATA` (stderr=1).
    fn send_stderr_notice(&mut self, msg: &str) {
        if msg.is_empty() || self.closed {
            return;
        }
        let data = msg.as_bytes();
        let allowed = usize::try_from(self.peer_window_remaining).unwrap_or(usize::MAX);
        let chunk = data.len().min(self.max_data.max(1)).min(allowed);
        if chunk == 0 {
            return;
        }
        let mut pkt = vec![95]; // SSH_MSG_CHANNEL_EXTENDED_DATA
        pkt.extend_from_slice(&self.peer_channel.to_be_bytes());
        pkt.extend_from_slice(&1u32.to_be_bytes()); // SSH_EXTENDED_DATA_STDERR
        pkt.extend(ssh_string(&data[..chunk]));
        if self.transport.write_packet(&pkt).is_ok() {
            self.peer_window_remaining = self
                .peer_window_remaining
                .saturating_sub(u32::try_from(chunk).unwrap_or(u32::MAX));
        }
    }
}

impl Read for SshChannelPipe<'_, '_> {
    fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
        while self.inbox.is_empty() && !self.eof {
            self.pump_one_packet()?;
        }
        if self.inbox.is_empty() {
            return Ok(0);
        }
        let n = self.inbox.read(buf)?;
        if n > 0 && !self.eof && !self.closed {
            self.consume_local_window(n)?;
        }
        Ok(n)
    }
}

impl Write for SshChannelPipe<'_, '_> {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if buf.is_empty() {
            return Ok(0);
        }
        if self.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "SSH peer disconnected or closed channel",
            ));
        }
        while self.peer_window_remaining == 0 {
            if self.closed {
                return Err(std::io::Error::new(
                    std::io::ErrorKind::BrokenPipe,
                    "SSH peer closed channel with zero send window",
                ));
            }
            self.pump_one_packet()?;
        }
        if self.closed {
            return Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "SSH peer disconnected or closed channel",
            ));
        }
        let allowed = usize::try_from(self.peer_window_remaining).unwrap_or(usize::MAX);
        let chunk = buf.len().min(self.max_data.max(1)).min(allowed);
        let mut pkt = vec![94]; // CHANNEL_DATA
        pkt.extend_from_slice(&self.peer_channel.to_be_bytes());
        pkt.extend(ssh_string(&buf[..chunk]));
        self.transport
            .write_packet(&pkt)
            .map_err(std::io::Error::other)?;
        self.peer_window_remaining = self
            .peer_window_remaining
            .saturating_sub(u32::try_from(chunk).unwrap_or(u32::MAX));
        Ok(chunk)
    }

    fn flush(&mut self) -> std::io::Result<()> {
        self.transport.flush()
    }
}

fn dispatch_git_exec_live(
    repo_path: &Path,
    exec_cmd: &str,
    git_protocol: Option<&str>,
    auth_id: &SshAuthIdentity,
    pipe: &mut SshChannelPipe<'_, '_>,
) -> Result<String, String> {
    let Some(svc) = parse_git_exec_service(exec_cmd) else {
        return Err(format!(
            "exec not git-upload-pack|receive-pack|git-lfs-authenticate: {exec_cmd}"
        ));
    };

    let (repo_lookup_cmd, lfs_args) = if svc == "git-lfs-authenticate" {
        let (repo_arg, op) = parse_lfs_authenticate_args(exec_cmd)?;
        (
            format!("git-lfs-authenticate '{repo_arg}'"),
            Some((repo_arg, op)),
        )
    } else {
        (exec_cmd.to_string(), None)
    };

    let mut repo = open_ssh_repo(repo_path, &repo_lookup_cmd)?;
    let is_single_repo =
        repo_path.join("HEAD").is_file() || repo_path.join(".git").join("HEAD").is_file();
    let global_dir = crate::web_ui::multi_repo_auth_dir(repo_path);
    if !is_single_repo && repo.common_dir() != repo_path && global_dir.exists() {
        let global_store = ForgeStore::load_shared(&global_dir);
        if global_store.corrupt {
            let reason = "global forge store is corrupted (fail-closed)".to_string();
            pipe.send_stderr_notice(&format!("remote: {reason}\n"));
            return Err(reason);
        }
        crate::web_ui::sync_global_auth_into_repo(repo_path, repo.common_dir());
    }
    let store = ForgeStore::load_shared(repo.common_dir());
    let effective_user = resolve_ssh_identity(&store, auth_id);
    match svc {
        "git-upload-pack" => {
            if let Err(reason) = check_ssh_repo_rbac(&store, effective_user.as_deref(), false) {
                pipe.send_stderr_notice(&format!("remote: {reason}\n"));
                return Err(reason);
            }
            match upload_pack_stream_with_protocol(&repo, pipe, git_protocol) {
                Ok(()) => Ok(
                    "channel_exec=git-upload-pack live upload_pack_stream ok (OpenSSH channel)"
                        .into(),
                ),
                Err(e) => Err(format!("channel_exec=git-upload-pack live err={e}")),
            }
        }
        "git-receive-pack" => {
            if let Err(reason) = check_ssh_repo_rbac(&store, effective_user.as_deref(), true) {
                pipe.send_stderr_notice(&format!("remote: {reason}\n"));
                return Err(reason);
            }
            let pusher = match effective_user {
                Some(ref user) => Pusher::ssh_user(user.as_str()),
                None => Pusher::ssh(),
            };
            match receive_pack_stream_as(&mut repo, pipe, &pusher) {
                Ok(()) => Ok(
                    "channel_exec=git-receive-pack live receive_pack_stream ok (OpenSSH channel)"
                        .into(),
                ),
                Err(e) => Err(format!("channel_exec=git-receive-pack live err={e}")),
            }
        }
        "git-lfs-authenticate" => {
            let Some((repo_arg, op)) = lfs_args else {
                return Err("git-lfs-authenticate missing parsed arguments".into());
            };
            let is_write = op == "upload";
            if let Err(reason) = check_ssh_repo_rbac(&store, effective_user.as_deref(), is_write) {
                pipe.send_stderr_notice(&format!("remote: {reason}\n"));
                return Err(reason);
            }
            let json_line = match build_lfs_authenticate_json(
                &repo_arg,
                is_single_repo,
                repo.common_dir(),
                is_write,
                effective_user.as_deref(),
                pipe.transport.local_ip(),
            ) {
                Ok(line) => line,
                Err(reason) => {
                    pipe.send_stderr_notice(&format!("remote: {reason}\n"));
                    return Err(reason);
                }
            };
            pipe.write_all(json_line.as_bytes())
                .map_err(|e| format!("git-lfs-authenticate write err={e}"))?;
            pipe.flush()
                .map_err(|e| format!("git-lfs-authenticate flush err={e}"))?;
            Ok(format!("channel_exec=git-lfs-authenticate op={op} ok"))
        }
        _ => Err(format!("unknown service {svc}")),
    }
}

/// Handle one USERAUTH_REQUEST. Returns `(authenticated_identity, notes)`.
pub(super) fn handle_userauth_request_partial(
    payload: &[u8],
    session_id: &[u8],
    authorized_keys: &Path,
    host: Option<&HostEd25519>,
    transport: &mut SshTransport<'_>,
) -> (Option<SshAuthIdentity>, String) {
    // SSH_MSG_USERAUTH_REQUEST: 50 || string user || string service || string method || …
    let mut off = 1usize;
    let user = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let service = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let method = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let request_user = String::from_utf8_lossy(&user).trim().to_string();
    let mut notes = format!(
        "auth_user={} service={} method={}",
        request_user,
        String::from_utf8_lossy(&service),
        String::from_utf8_lossy(&method)
    );
    if method.as_slice() != b"publickey" {
        notes.push_str("; auth=refuse_non_publickey");
        let mut failure = vec![51]; // SSH_MSG_USERAUTH_FAILURE
        failure.extend(ssh_name_list(&["publickey"]));
        failure.push(0); // partial success = false
        let _ = transport.write_packet(&failure);
        return (None, notes);
    }
    if off >= payload.len() {
        notes.push_str("; auth=publickey_short");
        let mut failure = vec![51];
        failure.extend(ssh_name_list(&["publickey"]));
        failure.push(0);
        let _ = transport.write_packet(&failure);
        return (None, notes);
    }
    let has_sig = payload[off] != 0;
    off += 1;
    let alg = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let pubkey = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let alg_str = String::from_utf8_lossy(&alg).into_owned();
    notes.push_str(&format!("; alg={alg_str} has_sig={has_sig}"));
    if !has_sig {
        let ok = is_publickey_or_cert_authorized(authorized_keys, &alg_str, &pubkey, &request_user);
        notes.push_str(&format!("; auth_pubkey_query_authorized={ok}"));
        if ok {
            let mut pk_ok = vec![60]; // SSH_MSG_USERAUTH_PK_OK
            pk_ok.extend(ssh_string(&alg));
            pk_ok.extend(ssh_string(&pubkey));
            let _ = transport.write_packet(&pk_ok);
        } else {
            let mut failure = vec![51];
            failure.extend(ssh_name_list(&["publickey"]));
            failure.push(0);
            let _ = transport.write_packet(&failure);
        }
        return (None, notes);
    }
    let signed_request_end = off;
    let sig = read_ssh_bytes(payload, &mut off).unwrap_or_default();
    let mut challenge = ssh_string(session_id);
    challenge.extend_from_slice(&payload[..signed_request_end]);
    match verify_userauth_publickey_or_cert(
        authorized_keys,
        &alg_str,
        &pubkey,
        &request_user,
        &challenge,
        &sig,
    ) {
        Ok((key_comment_user, effective_pubkey)) => {
            notes.push_str("; auth_publickey_verify=ok");
            let _ = transport.write_packet(&[52]); // USERAUTH_SUCCESS
            let id = SshAuthIdentity {
                request_user,
                key_comment_user,
                public_blob: effective_pubkey,
            };
            (Some(id), notes)
        }
        Err(e) => {
            // Offline scaffold note only — must not invent wire auth success.
            if let Some(h) = host {
                let ch = Sha256::digest(b"arks-ssh-partial-wire-auth-fallback");
                let sig_blob = sign_ssh_ed25519(h, &ch);
                match verify_publickey_against_authorized(
                    authorized_keys,
                    &h.public_blob,
                    &ch,
                    &sig_blob,
                ) {
                    Ok(_) => notes.push_str(
                        "; auth_publickey_verify=wire_sig_fail but authorized_keys path ok offline Partial",
                    ),
                    Err(_) => notes.push_str(&format!("; auth_publickey_verify=fail ({e})")),
                }
            } else {
                notes.push_str(&format!("; auth_publickey_verify=fail ({e})"));
            }
            let mut failure = vec![51];
            failure.extend(ssh_name_list(&["publickey"]));
            failure.push(0);
            let _ = transport.write_packet(&failure);
            (None, notes)
        }
    }
}
