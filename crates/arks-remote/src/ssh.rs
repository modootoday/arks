//! OpenSSH client helper for pack protocol (M16 Sy-4).
//!
//! Spawns OpenSSH `ssh` (or `GIT_SSH_COMMAND` / `ARKS_SSH_COMMAND`) and speaks
//! gitprotocol-pack upload-pack / receive-pack over the duplex session.
//! Does **not** invoke a product-path `git` binary on the client — the remote
//! peer command is stock `git-upload-pack` / `git-receive-pack` as Git documents
//! for SSH transport.
//!
//! Primary: <https://git-scm.com/docs/gitprotocol-pack>,
//! <https://git-scm.com/docs/git-clone> (SSH URL forms),
//! <https://git-scm.com/docs/git-upload-pack>.

use crate::advertise::{Advertisement, parse_pack_advertisement};
use crate::error::RemoteError;
use crate::url::SshRemoteUrl;
use std::io::{Read, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};

/// Remote pack service invoked over SSH.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SshService {
    UploadPack,
    ReceivePack,
}

impl SshService {
    fn remote_program(self) -> &'static str {
        match self {
            Self::UploadPack => "git-upload-pack",
            Self::ReceivePack => "git-receive-pack",
        }
    }
}

/// Live OpenSSH child with stdin/stdout connected to the pack peer.
pub struct SshSession {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: ChildStdout,
}

impl SshSession {
    /// Connect and start `git-upload-pack` / `git-receive-pack` on the peer.
    pub fn connect(url: &SshRemoteUrl, service: SshService) -> Result<Self, RemoteError> {
        Self::connect_with_protocol(url, service, false)
    }

    /// Connect and advertise Git Wire Protocol v2 via `GIT_PROTOCOL=version=2`
    /// and `-o SendEnv=GIT_PROTOCOL`.
    pub fn connect_v2(url: &SshRemoteUrl, service: SshService) -> Result<Self, RemoteError> {
        Self::connect_with_protocol(url, service, true)
    }

    fn connect_with_protocol(
        url: &SshRemoteUrl,
        service: SshService,
        protocol_v2: bool,
    ) -> Result<Self, RemoteError> {
        let (host, port, identity) = resolve_effective_ssh_target_from_env(url);
        let remote_cmd = format!(
            "{} {}",
            service.remote_program(),
            shell_single_quote(&url.path)
        );
        let mut child = spawn_ssh(port, &host, identity.as_deref(), &remote_cmd, protocol_v2)?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| RemoteError::Msg("ssh stdin missing".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| RemoteError::Msg("ssh stdout missing".into()))?;
        Ok(Self {
            child,
            stdin: Some(stdin),
            stdout,
        })
    }

    /// Read the raw initial advertisement (v1 refs or v2 capability lines) through flush-pkt.
    pub fn read_advertisement_raw(&mut self) -> Result<Vec<u8>, RemoteError> {
        read_until_flush(&mut self.stdout)
    }

    /// Read the v1 pack-protocol ref advertisement (through flush-pkt).
    pub fn read_advertisement(&mut self) -> Result<Advertisement, RemoteError> {
        let body = read_until_flush(&mut self.stdout)?;
        parse_pack_advertisement(&body)
    }

    pub fn write_all(&mut self, data: &[u8]) -> Result<(), RemoteError> {
        let stdin = self
            .stdin
            .as_mut()
            .ok_or_else(|| RemoteError::Msg("ssh stdin already closed".into()))?;
        stdin
            .write_all(data)
            .map_err(|e| RemoteError::Msg(format!("ssh write: {e}")))?;
        stdin
            .flush()
            .map_err(|e| RemoteError::Msg(format!("ssh flush: {e}")))?;
        Ok(())
    }

    /// Close the write half so the peer sees EOF after the client payload.
    pub fn close_stdin(&mut self) {
        self.stdin.take();
    }

    /// Read remaining stdout until EOF (upload-pack exits after the pack).
    pub fn read_to_end(&mut self) -> Result<Vec<u8>, RemoteError> {
        let mut buf = Vec::new();
        self.stdout
            .read_to_end(&mut buf)
            .map_err(|e| RemoteError::Msg(format!("ssh read: {e}")))?;
        Ok(buf)
    }

    /// Read pkt-lines until a flush-pkt (report-status / v2 command response).
    pub fn read_until_flush(&mut self) -> Result<Vec<u8>, RemoteError> {
        read_until_flush(&mut self.stdout)
    }

    /// Close stdin, wait for the ssh child, surface non-zero as error.
    pub fn finish(mut self) -> Result<(), RemoteError> {
        self.stdin.take();
        let status = self
            .child
            .wait()
            .map_err(|e| RemoteError::Msg(format!("ssh wait: {e}")))?;
        if status.success() {
            Ok(())
        } else {
            Err(RemoteError::Msg(format!("ssh exited with status {status}")))
        }
    }
}

/// Resolve effective `(destination, port, identity_file)` by applying `~/.ssh/config`
/// defaults whenever the URL does not specify an explicit user/port.
pub(crate) fn resolve_effective_ssh_target(
    url: &SshRemoteUrl,
    config_text: &str,
    home: &std::path::Path,
) -> (String, Option<u16>, Option<std::path::PathBuf>) {
    let cfg = crate::ssh_config::resolve_ssh_host_config(config_text, &url.host, home);
    let effective_host = cfg.host_name.as_deref().unwrap_or(&url.host);
    let effective_user = url.user.as_deref().or(cfg.user.as_deref());
    let dest = match effective_user {
        Some(u) => format!("{u}@{effective_host}"),
        None => effective_host.to_string(),
    };
    let port = url.port.or(cfg.port);
    (dest, port, cfg.identity_file)
}

fn resolve_effective_ssh_target_from_env(
    url: &SshRemoteUrl,
) -> (String, Option<u16>, Option<std::path::PathBuf>) {
    let home = std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .map(std::path::PathBuf::from);
    if let Some(home_dir) = home {
        let cfg_path = home_dir.join(".ssh").join("config");
        if let Ok(text) = std::fs::read_to_string(&cfg_path) {
            let (dest, port, id) = resolve_effective_ssh_target(url, &text, &home_dir);
            // Only pass `-i` if the resolved identity file exists on disk.
            let existing_id = id.filter(|p| p.is_file());
            return (dest, port, existing_id);
        }
    }
    (url.destination(), url.port, None)
}

fn build_ssh_command(
    ssh_command: Option<&str>,
    port: Option<u16>,
    host: &str,
    identity_file: Option<&std::path::Path>,
    remote_cmd: &str,
    protocol_v2: bool,
) -> Command {
    let mut cmd = if let Some(wrapper) = ssh_command {
        // Match Git: sh -c '$GIT_SSH_COMMAND "$@"' 'sh' [-p port] host remote_cmd
        let mut c = crate::win_shell::shell_command();
        c.arg("-c").arg(format!("{wrapper} \"$@\"")).arg("sh");
        if let Some(p) = port {
            c.arg("-p").arg(p.to_string());
        }
        c.arg(host).arg(remote_cmd);
        c
    } else {
        let ssh_prog = crate::win_shell::resolve_windows_program("ssh")
            .unwrap_or_else(|| std::path::PathBuf::from("ssh"));
        let mut c = Command::new(ssh_prog);
        crate::win_shell::apply_windows_shell_path(&mut c);
        c.arg("-o").arg("BatchMode=yes");
        if protocol_v2 {
            c.arg("-o").arg("SendEnv=GIT_PROTOCOL");
        }
        if let Some(id) = identity_file {
            c.arg("-i").arg(id).arg("-o").arg("IdentitiesOnly=yes");
        }
        if let Some(p) = port {
            c.arg("-p").arg(p.to_string());
        }
        c.arg(host).arg(remote_cmd);
        c
    };
    if protocol_v2 {
        cmd.env("GIT_PROTOCOL", "version=2");
    }
    cmd
}

fn spawn_ssh(
    port: Option<u16>,
    host: &str,
    identity_file: Option<&std::path::Path>,
    remote_cmd: &str,
    protocol_v2: bool,
) -> Result<Child, RemoteError> {
    // Prefer GIT_SSH_COMMAND (Git-compatible), then ARKS_SSH_COMMAND, else `ssh`.
    // Port from `ssh://host:port/...` is passed as `-p` in `"$@"` even under
    // GIT_SSH_COMMAND (same shape as Git's connect.c).
    let ssh_command = std::env::var("GIT_SSH_COMMAND")
        .or_else(|_| std::env::var("ARKS_SSH_COMMAND"))
        .ok();
    let mut cmd = build_ssh_command(
        ssh_command.as_deref(),
        port,
        host,
        identity_file,
        remote_cmd,
        protocol_v2,
    );
    cmd.stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    cmd.spawn()
        .map_err(|e| RemoteError::Msg(format!("failed to spawn ssh: {e}")))
}

fn shell_single_quote(path: &str) -> String {
    // Wrap in single quotes; escape embedded ' as '\'' (POSIX).
    let mut out = String::from("'");
    for (i, part) in path.split('\'').enumerate() {
        if i > 0 {
            out.push_str("'\\''");
        }
        out.push_str(part);
    }
    out.push('\'');
    out
}

fn read_until_flush(reader: &mut impl Read) -> Result<Vec<u8>, RemoteError> {
    let mut out = Vec::new();
    loop {
        let mut len_bytes = [0u8; 4];
        reader
            .read_exact(&mut len_bytes)
            .map_err(|e| RemoteError::Protocol(format!("ssh pkt-len: {e}")))?;
        out.extend_from_slice(&len_bytes);
        let len = parse_hex4(&len_bytes)?;
        if len == 0 || len == 2 {
            break;
        }
        if len == 1 {
            continue;
        }
        if len < 4 {
            return Err(RemoteError::Protocol(format!(
                "invalid pkt-len {len} on ssh stream"
            )));
        }
        let mut payload = vec![0u8; (len as usize) - 4];
        reader
            .read_exact(&mut payload)
            .map_err(|e| RemoteError::Protocol(format!("ssh pkt payload: {e}")))?;
        out.extend_from_slice(&payload);
    }
    Ok(out)
}

fn parse_hex4(bytes: &[u8; 4]) -> Result<u16, RemoteError> {
    let mut n = 0u16;
    for &b in bytes {
        let v = match b {
            b'0'..=b'9' => b - b'0',
            b'a'..=b'f' => b - b'a' + 10,
            _ => {
                return Err(RemoteError::Protocol(
                    "pkt-len is not 4 lowercase hex digits".into(),
                ));
            }
        };
        n = (n << 4) | u16::from(v);
    }
    Ok(n)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn single_quote_escapes_apostrophe() {
        assert_eq!(shell_single_quote("/tmp/r.git"), "'/tmp/r.git'");
        assert_eq!(shell_single_quote("a'b"), "'a'\\''b'");
    }

    #[test]
    fn ssh_config_resolves_alias_port_user_and_identity_for_url() {
        let cfg = r#"
Host corp-git
    HostName example.com
    User deploy
    Port 2222
    IdentityFile ~/.ssh/id_ed25519_corp
"#;
        let url = SshRemoteUrl::parse("ssh://corp-git/team/repo.git").unwrap();
        let home = std::path::Path::new("mock-home");
        let (dest, port, id) = resolve_effective_ssh_target(&url, cfg, home);
        assert_eq!(dest, "deploy@example.com");
        assert_eq!(port, Some(2222));
        assert_eq!(
            id.as_deref(),
            Some(home.join(".ssh/id_ed25519_corp").as_path())
        );

        // Explicit URL user & port override ~/.ssh/config defaults.
        let explicit = SshRemoteUrl::parse("ssh://custom@corp-git:2200/team/repo.git").unwrap();
        let (dest2, port2, _) = resolve_effective_ssh_target(&explicit, cfg, home);
        assert_eq!(dest2, "custom@example.com");
        assert_eq!(port2, Some(2200));
    }

    #[test]
    fn ssh_command_builder_uses_resolved_shell_and_args() {
        let cmd = build_ssh_command(
            Some("ssh -o BatchMode=yes"),
            Some(2222),
            "git@example.com",
            None,
            "git-upload-pack '/repo.git'",
            false,
        );
        assert_eq!(cmd.get_program(), crate::win_shell::resolve_windows_sh());
        let args: Vec<_> = cmd
            .get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect();
        assert_eq!(
            args,
            vec![
                "-c",
                "ssh -o BatchMode=yes \"$@\"",
                "sh",
                "-p",
                "2222",
                "git@example.com",
                "git-upload-pack '/repo.git'",
            ]
        );
    }
}
