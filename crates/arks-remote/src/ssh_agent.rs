#![forbid(unsafe_code)]
//! Pure-Rust OpenSSH `PROTOCOL.agent` client (`draft-miller-ssh-agent`).
//!
//! Zero external dependencies and zero `unsafe` code:
//! - Unix: connects to the socket path in `SSH_AUTH_SOCK` via `UnixStream::connect`.
//! - Windows: connects to `SSH_AUTH_SOCK` if set, or `\\.\pipe\openssh-ssh-agent`,
//!   via `std::fs::OpenOptions::new().read(true).write(true).open(...)`.
//! - Generic: [`SshAgentClient::from_stream`] accepts any `Read + Write` transport.

use crate::error::RemoteError;
use std::io::{Read, Write};
use std::path::Path;

/// Generic failure response from an SSH agent (`PROTOCOL.agent`).
pub const SSH_AGENT_FAILURE: u8 = 5;
/// Generic success response from an SSH agent (`PROTOCOL.agent`).
pub const SSH_AGENT_SUCCESS: u8 = 6;
/// Client request for the list of loaded public key identities.
pub const SSH_AGENTC_REQUEST_IDENTITIES: u8 = 11;
/// Agent response containing the list of loaded public key identities.
pub const SSH_AGENT_IDENTITIES_ANSWER: u8 = 12;
/// Client request for the agent to sign data with a loaded key.
pub const SSH_AGENTC_SIGN_REQUEST: u8 = 13;
/// Agent response containing the wire-encoded signature blob.
pub const SSH_AGENT_SIGN_RESPONSE: u8 = 14;

/// Signature flag requesting `rsa-sha2-256` (RFC 8332 / `draft-miller-ssh-agent`).
pub const SSH_AGENT_RSA_SHA2_256: u32 = 2;
/// Signature flag requesting `rsa-sha2-512` (RFC 8332 / `draft-miller-ssh-agent`).
pub const SSH_AGENT_RSA_SHA2_512: u32 = 4;

/// Maximum SSH agent message size (matches OpenSSH `AGENT_MAX_LEN` = 256 KiB).
const MAX_AGENT_MESSAGE_LEN: usize = 256 * 1024;
/// Defensive upper bound on identities returned in a single answer to avoid allocation bombs.
const MAX_AGENT_IDENTITIES: usize = 16_384;

/// Default Windows OpenSSH agent named pipe path.
#[cfg(windows)]
pub const WINDOWS_DEFAULT_AGENT_PIPE: &str = r"\\.\pipe\openssh-ssh-agent";

/// Boxed bidirectional stream used by [`SshAgentClient::connect_from_env`].
pub trait AgentStream: Read + Write + Send {}
impl<T: Read + Write + Send> AgentStream for T {}

/// One public key identity reported by an SSH agent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SshAgentIdentity {
    /// SSH wire-encoded public key blob (e.g. `string "ssh-ed25519" || string pk32`).
    pub key_blob: Vec<u8>,
    /// Human-readable comment associated with the key.
    pub comment: String,
}

/// Pure-Rust OpenSSH `PROTOCOL.agent` client.
pub struct SshAgentClient<S = Box<dyn AgentStream>> {
    stream: S,
}

impl SshAgentClient<Box<dyn AgentStream>> {
    /// Connect to the platform SSH agent discovered from the environment.
    ///
    /// - Unix: connects to the Unix domain socket at `SSH_AUTH_SOCK`.
    /// - Windows: connects to `SSH_AUTH_SOCK` if non-empty, otherwise
    ///   `\\.\pipe\openssh-ssh-agent`.
    pub fn connect_from_env() -> Result<Self, RemoteError> {
        #[cfg(unix)]
        {
            let sock = std::env::var_os("SSH_AUTH_SOCK")
                .filter(|s| !s.is_empty())
                .ok_or_else(|| {
                    RemoteError::Config(
                        "SSH_AUTH_SOCK is not set; no SSH agent available".to_string(),
                    )
                })?;
            Self::connect_path(Path::new(&sock))
        }
        #[cfg(windows)]
        {
            let pipe = std::env::var_os("SSH_AUTH_SOCK")
                .filter(|s| !s.is_empty())
                .map(std::path::PathBuf::from)
                .unwrap_or_else(|| std::path::PathBuf::from(WINDOWS_DEFAULT_AGENT_PIPE));
            Self::connect_path(&pipe)
        }
        #[cfg(not(any(unix, windows)))]
        {
            Err(RemoteError::NotImplemented(
                "ssh-agent transport is not supported on this platform".to_string(),
            ))
        }
    }

    /// Connect to an SSH agent at an explicit socket path (Unix) or named pipe path (Windows).
    pub fn connect_path(path: &Path) -> Result<Self, RemoteError> {
        #[cfg(unix)]
        {
            use std::os::unix::net::UnixStream;
            use std::time::Duration;
            let stream = UnixStream::connect(path).map_err(|e| {
                RemoteError::Protocol(format!(
                    "failed to connect to SSH agent socket {}: {e}",
                    path.display()
                ))
            })?;
            let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));
            Ok(Self {
                stream: Box::new(stream),
            })
        }
        #[cfg(windows)]
        {
            let file = std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(path)
                .map_err(|e| {
                    RemoteError::Protocol(format!(
                        "failed to open SSH agent pipe {}: {e}",
                        path.display()
                    ))
                })?;
            Ok(Self {
                stream: Box::new(file),
            })
        }
        #[cfg(not(any(unix, windows)))]
        {
            let _ = path;
            Err(RemoteError::NotImplemented(
                "ssh-agent transport is not supported on this platform".to_string(),
            ))
        }
    }
}

impl<S: Read + Write> SshAgentClient<S> {
    /// Wrap any `Read + Write` transport as an SSH agent client.
    pub fn from_stream(stream: S) -> Self {
        Self { stream }
    }

    /// Consume the client and return the underlying transport stream.
    pub fn into_inner(self) -> S {
        self.stream
    }

    /// List identities loaded in the SSH agent (`SSH_AGENTC_REQUEST_IDENTITIES`).
    pub fn request_identities(&mut self) -> Result<Vec<SshAgentIdentity>, RemoteError> {
        self.write_message(SSH_AGENTC_REQUEST_IDENTITIES, &[])?;
        let (msg_type, body) = self.read_message()?;
        match msg_type {
            SSH_AGENT_IDENTITIES_ANSWER => parse_identities_answer(&body),
            SSH_AGENT_FAILURE => Err(RemoteError::Protocol(
                "ssh-agent returned SSH_AGENT_FAILURE for REQUEST_IDENTITIES".to_string(),
            )),
            other => Err(RemoteError::Protocol(format!(
                "ssh-agent unexpected response type {other} for REQUEST_IDENTITIES"
            ))),
        }
    }

    /// Request the agent to sign `data` with `key_blob` and optional `flags`
    /// (e.g. `0`, [`SSH_AGENT_RSA_SHA2_256`], or [`SSH_AGENT_RSA_SHA2_512`]).
    ///
    /// Returns the SSH wire-encoded signature blob.
    pub fn sign(
        &mut self,
        key_blob: &[u8],
        data: &[u8],
        flags: u32,
    ) -> Result<Vec<u8>, RemoteError> {
        let mut payload = Vec::with_capacity(4 + key_blob.len() + 4 + data.len() + 4);
        write_ssh_string(&mut payload, key_blob)?;
        write_ssh_string(&mut payload, data)?;
        payload.extend_from_slice(&flags.to_be_bytes());

        self.write_message(SSH_AGENTC_SIGN_REQUEST, &payload)?;
        let (msg_type, body) = self.read_message()?;
        match msg_type {
            SSH_AGENT_SIGN_RESPONSE => {
                let mut off = 0usize;
                let sig = read_ssh_bytes(&body, &mut off)?;
                if off != body.len() {
                    return Err(RemoteError::Protocol(
                        "ssh-agent SIGN_RESPONSE contains trailing bytes".to_string(),
                    ));
                }
                Ok(sig)
            }
            SSH_AGENT_FAILURE => Err(RemoteError::Protocol(
                "ssh-agent returned SSH_AGENT_FAILURE for SIGN_REQUEST".to_string(),
            )),
            other => Err(RemoteError::Protocol(format!(
                "ssh-agent unexpected response type {other} for SIGN_REQUEST"
            ))),
        }
    }

    fn write_message(&mut self, msg_type: u8, payload: &[u8]) -> Result<(), RemoteError> {
        let total_len = payload
            .len()
            .checked_add(1)
            .ok_or_else(|| RemoteError::Protocol("ssh-agent message length overflow".into()))?;
        if total_len > MAX_AGENT_MESSAGE_LEN {
            return Err(RemoteError::Protocol(format!(
                "ssh-agent request length {total_len} exceeds limit ({MAX_AGENT_MESSAGE_LEN})"
            )));
        }
        let len_u32 = u32::try_from(total_len)
            .map_err(|_| RemoteError::Protocol("ssh-agent request length exceeds u32".into()))?;
        let mut frame = Vec::with_capacity(4 + total_len);
        frame.extend_from_slice(&len_u32.to_be_bytes());
        frame.push(msg_type);
        frame.extend_from_slice(payload);
        self.stream
            .write_all(&frame)
            .map_err(|e| RemoteError::Protocol(format!("ssh-agent write frame: {e}")))?;
        self.stream
            .flush()
            .map_err(|e| RemoteError::Protocol(format!("ssh-agent flush: {e}")))?;
        Ok(())
    }

    fn read_message(&mut self) -> Result<(u8, Vec<u8>), RemoteError> {
        let mut len_buf = [0u8; 4];
        self.stream
            .read_exact(&mut len_buf)
            .map_err(|e| RemoteError::Protocol(format!("ssh-agent read length: {e}")))?;
        let msg_len = u32::from_be_bytes(len_buf) as usize;
        if msg_len == 0 || msg_len > MAX_AGENT_MESSAGE_LEN {
            return Err(RemoteError::Protocol(format!(
                "ssh-agent response length {msg_len} out of range (1..={MAX_AGENT_MESSAGE_LEN})"
            )));
        }
        let mut raw = vec![0u8; msg_len];
        self.stream
            .read_exact(&mut raw)
            .map_err(|e| RemoteError::Protocol(format!("ssh-agent read body: {e}")))?;
        let msg_type = raw[0];
        let body = raw[1..].to_vec();
        Ok((msg_type, body))
    }
}

fn write_ssh_string(out: &mut Vec<u8>, bytes: &[u8]) -> Result<(), RemoteError> {
    let len = u32::try_from(bytes.len())
        .map_err(|_| RemoteError::Protocol("ssh-agent string exceeds u32".into()))?;
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(bytes);
    Ok(())
}

fn read_u32(buf: &[u8], off: &mut usize) -> Result<u32, RemoteError> {
    let end = off
        .checked_add(4)
        .ok_or_else(|| RemoteError::Protocol("ssh-agent u32 offset overflow".into()))?;
    let slice = buf
        .get(*off..end)
        .ok_or_else(|| RemoteError::Protocol("ssh-agent truncated u32".into()))?;
    let arr: [u8; 4] = slice
        .try_into()
        .map_err(|_| RemoteError::Protocol("ssh-agent u32 conversion failed".into()))?;
    *off = end;
    Ok(u32::from_be_bytes(arr))
}

fn read_ssh_bytes(buf: &[u8], off: &mut usize) -> Result<Vec<u8>, RemoteError> {
    let len = read_u32(buf, off)? as usize;
    let end = off
        .checked_add(len)
        .ok_or_else(|| RemoteError::Protocol("ssh-agent string offset overflow".into()))?;
    let slice = buf
        .get(*off..end)
        .ok_or_else(|| RemoteError::Protocol("ssh-agent truncated string".into()))?;
    *off = end;
    Ok(slice.to_vec())
}

fn parse_identities_answer(body: &[u8]) -> Result<Vec<SshAgentIdentity>, RemoteError> {
    let mut off = 0usize;
    let nkeys = read_u32(body, &mut off)? as usize;
    if nkeys > MAX_AGENT_IDENTITIES {
        return Err(RemoteError::Protocol(format!(
            "ssh-agent reported {nkeys} identities exceeding limit ({MAX_AGENT_IDENTITIES})"
        )));
    }
    let mut identities = Vec::with_capacity(nkeys.min(body.len() / 8));
    for _ in 0..nkeys {
        let key_blob = read_ssh_bytes(body, &mut off)?;
        let comment_bytes = read_ssh_bytes(body, &mut off)?;
        let comment = String::from_utf8_lossy(&comment_bytes).into_owned();
        identities.push(SshAgentIdentity { key_blob, comment });
    }
    if off != body.len() {
        return Err(RemoteError::Protocol(
            "ssh-agent IDENTITIES_ANSWER contains trailing bytes".to_string(),
        ));
    }
    Ok(identities)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{TcpListener, TcpStream};
    use std::thread;

    /// In-process mock SSH agent server speaking `PROTOCOL.agent`.
    struct MockAgentKey {
        key_blob: Vec<u8>,
        comment: String,
    }

    fn write_agent_frame(w: &mut impl Write, msg_type: u8, body: &[u8]) {
        let len = (1 + body.len()) as u32;
        w.write_all(&len.to_be_bytes()).expect("write len");
        w.write_all(&[msg_type]).expect("write type");
        w.write_all(body).expect("write body");
        w.flush().expect("flush");
    }

    fn serve_mock_agent_session(mut stream: impl Read + Write, keys: &[MockAgentKey]) {
        loop {
            let mut len_buf = [0u8; 4];
            if stream.read_exact(&mut len_buf).is_err() {
                break;
            }
            let len = u32::from_be_bytes(len_buf) as usize;
            if len == 0 || len > MAX_AGENT_MESSAGE_LEN {
                break;
            }
            let mut buf = vec![0u8; len];
            if stream.read_exact(&mut buf).is_err() {
                break;
            }
            let msg_type = buf[0];
            let body = &buf[1..];
            match msg_type {
                SSH_AGENTC_REQUEST_IDENTITIES => {
                    let mut resp = Vec::new();
                    resp.extend_from_slice(&(keys.len() as u32).to_be_bytes());
                    for k in keys {
                        write_ssh_string(&mut resp, &k.key_blob).expect("encode key");
                        write_ssh_string(&mut resp, k.comment.as_bytes()).expect("encode comment");
                    }
                    write_agent_frame(&mut stream, SSH_AGENT_IDENTITIES_ANSWER, &resp);
                }
                SSH_AGENTC_SIGN_REQUEST => {
                    let mut off = 0usize;
                    let key_blob = read_ssh_bytes(body, &mut off).expect("req key");
                    let data = read_ssh_bytes(body, &mut off).expect("req data");
                    let flags = read_u32(body, &mut off).expect("req flags");
                    if keys.iter().any(|k| k.key_blob == key_blob) {
                        // Deterministic mock signature embedding flags and data digest tag.
                        let mut sig_blob = Vec::new();
                        let alg = if flags & SSH_AGENT_RSA_SHA2_512 != 0 {
                            b"rsa-sha2-512".as_slice()
                        } else if flags & SSH_AGENT_RSA_SHA2_256 != 0 {
                            b"rsa-sha2-256".as_slice()
                        } else {
                            b"ssh-ed25519".as_slice()
                        };
                        write_ssh_string(&mut sig_blob, alg).expect("alg");
                        let mut mock_sig = Vec::new();
                        mock_sig.extend_from_slice(&flags.to_be_bytes());
                        mock_sig.extend_from_slice(&data);
                        write_ssh_string(&mut sig_blob, &mock_sig).expect("sig");

                        let mut resp = Vec::new();
                        write_ssh_string(&mut resp, &sig_blob).expect("wrap sig");
                        write_agent_frame(&mut stream, SSH_AGENT_SIGN_RESPONSE, &resp);
                    } else {
                        write_agent_frame(&mut stream, SSH_AGENT_FAILURE, &[]);
                    }
                }
                _ => {
                    write_agent_frame(&mut stream, SSH_AGENT_FAILURE, &[]);
                }
            }
        }
    }

    #[test]
    fn ssh_agent_client_from_stream_roundtrip_and_failure() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");

        let key1 =
            b"\x00\x00\x00\x0bssh-ed25519\x00\x00\x00\x2012345678901234567890123456789012".to_vec();
        let key2 = b"\x00\x00\x00\x07ssh-rsa\x00\x00\x00\x04test".to_vec();
        let srv_keys = vec![
            MockAgentKey {
                key_blob: key1.clone(),
                comment: "alice@workstation".to_string(),
            },
            MockAgentKey {
                key_blob: key2.clone(),
                comment: "deploy-rsa".to_string(),
            },
        ];

        let server = thread::spawn(move || {
            let (sock, _) = listener.accept().expect("accept");
            serve_mock_agent_session(sock, &srv_keys);
        });

        let sock = TcpStream::connect(addr).expect("connect");
        let mut client = SshAgentClient::from_stream(sock);

        let ids = client.request_identities().expect("list identities");
        assert_eq!(ids.len(), 2);
        assert_eq!(ids[0].key_blob, key1);
        assert_eq!(ids[0].comment, "alice@workstation");
        assert_eq!(ids[1].key_blob, key2);
        assert_eq!(ids[1].comment, "deploy-rsa");

        // Sign with Ed25519 key (flags = 0).
        let sig_ed = client
            .sign(&key1, b"challenge-ed", 0)
            .expect("sign ed25519");
        let mut off = 0usize;
        assert_eq!(
            read_ssh_bytes(&sig_ed, &mut off).expect("alg"),
            b"ssh-ed25519"
        );

        // Sign with RSA SHA-256 and SHA-512 flags.
        let sig_rsa256 = client
            .sign(&key2, b"challenge-rsa256", SSH_AGENT_RSA_SHA2_256)
            .expect("sign rsa256");
        let mut off2 = 0usize;
        assert_eq!(
            read_ssh_bytes(&sig_rsa256, &mut off2).expect("alg256"),
            b"rsa-sha2-256"
        );
        let sig_rsa512 = client
            .sign(&key2, b"challenge-rsa512", SSH_AGENT_RSA_SHA2_512)
            .expect("sign rsa512");
        let mut off3 = 0usize;
        assert_eq!(
            read_ssh_bytes(&sig_rsa512, &mut off3).expect("alg512"),
            b"rsa-sha2-512"
        );

        // Unknown key yields SSH_AGENT_FAILURE.
        let err = client
            .sign(b"unknown-key", b"challenge", 0)
            .unwrap_err()
            .to_string();
        assert!(err.contains("SSH_AGENT_FAILURE"), "{err}");

        drop(client);
        server.join().expect("server join");
    }

    #[cfg(unix)]
    #[test]
    fn ssh_agent_client_unix_socket_roundtrip() {
        use std::os::unix::net::UnixListener;

        let dir = tempfile::tempdir().expect("tempdir");
        let sock_path = dir.path().join("agent.sock");
        let listener = UnixListener::bind(&sock_path).expect("bind unix");

        let key_blob = b"fake-ed25519-wire-blob".to_vec();
        let srv_keys = vec![MockAgentKey {
            key_blob: key_blob.clone(),
            comment: "unix-socket-key".to_string(),
        }];

        let server = thread::spawn(move || {
            let (stream, _) = listener.accept().expect("accept unix");
            serve_mock_agent_session(stream, &srv_keys);
        });

        let mut client = SshAgentClient::connect_path(&sock_path).expect("connect_path");
        let ids = client.request_identities().expect("identities");
        assert_eq!(ids.len(), 1);
        assert_eq!(ids[0].key_blob, key_blob);
        assert_eq!(ids[0].comment, "unix-socket-key");

        let sig = client
            .sign(&key_blob, b"unix-challenge", 0)
            .expect("unix sign");
        assert!(!sig.is_empty());

        drop(client);
        server.join().expect("server join");
    }

    #[test]
    fn ssh_agent_rejects_oversized_response_frame() {
        let listener = TcpListener::bind("127.0.0.1:0").expect("bind");
        let addr = listener.local_addr().expect("addr");

        let server = thread::spawn(move || {
            let (mut sock, _) = listener.accept().expect("accept");
            let mut req = [0u8; 5];
            let _ = sock.read_exact(&mut req);
            let huge = (MAX_AGENT_MESSAGE_LEN as u32) + 1;
            let _ = sock.write_all(&huge.to_be_bytes());
        });

        let sock = TcpStream::connect(addr).expect("connect");
        let mut client = SshAgentClient::from_stream(sock);
        let err = client.request_identities().unwrap_err().to_string();
        assert!(err.contains("out of range"), "{err}");
        server.join().expect("join");
    }

    #[test]
    fn ssh_agent_write_message_uses_single_contiguous_write_and_handles_truncated_identities() {
        struct CountingStream {
            writes: Vec<Vec<u8>>,
            response: std::io::Cursor<Vec<u8>>,
        }
        impl Read for CountingStream {
            fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
                self.response.read(buf)
            }
        }
        impl Write for CountingStream {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.writes.push(buf.to_vec());
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }

        // Empty identities answer: length=5, type=12, nkeys=0.
        let mut resp = Vec::new();
        resp.extend_from_slice(&5u32.to_be_bytes());
        resp.push(SSH_AGENT_IDENTITIES_ANSWER);
        resp.extend_from_slice(&0u32.to_be_bytes());

        let mut client = SshAgentClient::from_stream(CountingStream {
            writes: Vec::new(),
            response: std::io::Cursor::new(resp),
        });
        let ids = client.request_identities().expect("empty identities");
        assert!(ids.is_empty());
        let inner = client.into_inner();
        assert_eq!(
            inner.writes.len(),
            1,
            "write_message must issue a single contiguous write for named-pipe atomicity"
        );
        assert_eq!(
            inner.writes[0],
            vec![0, 0, 0, 1, SSH_AGENTC_REQUEST_IDENTITIES]
        );

        // Truncated IDENTITIES_ANSWER claiming MAX_AGENT_IDENTITIES fails cleanly.
        let truncated_body = (MAX_AGENT_IDENTITIES as u32).to_be_bytes();
        let err = parse_identities_answer(&truncated_body)
            .unwrap_err()
            .to_string();
        assert!(err.contains("truncated"), "{err}");
    }
}
