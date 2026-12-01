//! Clean-room cross-OS Git `fsmonitor--daemon` IPC server and client.
//!
//! Speaks Git's simple-IPC pkt-line protocol over Unix domain sockets on
//! Linux/macOS (`<git_dir>/fsmonitor--daemon.ipc`, hashed into temp dir when
//! the socket path would approach the Unix `sun_path` 104/108-byte limit) and
//! Win32 named pipes on Windows (`\\.\pipe\arks-fsmonitor-<sha256[..32]>`),
//! backed by [`DirtyDirWatcher`].

use crate::error::VfsError;
use crate::watcher::{DirtyDirWatcher, WatcherDrainResult};
use arks_hash::{ObjectFormat, hash_container_bytes};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::{self, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::Sender;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// Standard Git built-in fsmonitor token prefix (`builtin:<epoch>:<seq>`).
pub const FSMONITOR_TOKEN_PREFIX: &str = "builtin:";

/// Git pkt-line flush packet terminating an IPC message.
pub const PKT_FLUSH: &[u8] = b"0000";

/// Default bounded capacity of [`FsMonitorState`]'s change journal.
pub const DEFAULT_JOURNAL_CAPACITY: usize = 4096;

/// Default watcher poll interval (milliseconds) when idle.
pub const DEFAULT_POLL_INTERVAL_MS: u64 = 50;

/// Maximum payload per single Git pkt-line (`65520 - 4`).
const MAX_PKT_DATA: usize = 65_516;

/// Upper bound on total decoded IPC message bytes (defense against runaway peers).
const MAX_IPC_MESSAGE_BYTES: usize = 64 * 1024 * 1024;

/// Maximum number of pkt-line chunks allowed in a single IPC message (defense against empty-chunk DoS).
const MAX_PKT_CHUNKS: usize = 4096;

/// Conservative Unix `sockaddr_un.sun_path` threshold (macOS 104, Linux 108).
#[cfg_attr(not(unix), allow(dead_code))]
const UNIX_SUN_PATH_SAFE_LIMIT: usize = 100;

/// Monotonic process-local floor guaranteeing distinct epochs across fast restarts.
static NEXT_EPOCH_FLOOR: AtomicU64 = AtomicU64::new(1);

/// Cross-platform IPC endpoint address for a repository's `fsmonitor--daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum FsMonitorEndpoint {
    UnixSocket(PathBuf),
    WindowsNamedPipe(String),
}

impl fmt::Display for FsMonitorEndpoint {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::UnixSocket(p) => write!(f, "{}", p.display()),
            Self::WindowsNamedPipe(name) => f.write_str(name),
        }
    }
}

/// IPC request accepted by `arks fsmonitor--daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub enum FsMonitorRequest {
    /// Query paths changed since `token` (empty or unknown token requests a full rescan).
    Query { token: String },
    /// Request clean daemon shutdown.
    Quit,
    /// Lightweight liveness / token probe.
    Health,
}

/// IPC response returned by `arks fsmonitor--daemon`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsMonitorResponse {
    pub token: String,
    pub dirty_paths: Vec<String>,
    pub trivial_full_rescan: bool,
}

/// Runtime configuration for [`run_fsmonitor_daemon`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FsMonitorDaemonConfig {
    pub git_dir: PathBuf,
    pub work_tree: PathBuf,
    pub poll_interval_ms: u64,
}

/// Liveness status returned by [`probe_fsmonitor_status`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum FsMonitorStatus {
    Running {
        endpoint: FsMonitorEndpoint,
        token: String,
    },
    NotRunning {
        endpoint: FsMonitorEndpoint,
    },
}

/// Diagnostic PID/state file path written inside `$GIT_DIR` while the daemon runs.
pub fn state_file_path(git_dir: &Path) -> PathBuf {
    git_dir.join("arks-fsmonitor.state")
}

/// Compute the deterministic IPC endpoint for `git_dir`.
///
/// - On Unix: `<git_dir>/fsmonitor--daemon.ipc`, falling back to a per-user `0700`
///   runtime directory (`arks-<euid>/arks-fsm-<sha256[..24]>.ipc`) when the path
///   reaches 100 bytes so `sockaddr_un.sun_path` limits are respected on Linux and macOS.
/// - On Windows: `\\.\pipe\arks-fsmonitor-<sha256[..32]>`.
pub fn ipc_endpoint_for_repo(git_dir: &Path) -> FsMonitorEndpoint {
    let canonical = fs::canonicalize(git_dir).unwrap_or_else(|_| git_dir.to_path_buf());

    #[cfg(windows)]
    {
        let key = canonical.to_string_lossy();
        FsMonitorEndpoint::WindowsNamedPipe(windows_pipe_name_for_key(&key))
    }

    #[cfg(unix)]
    {
        FsMonitorEndpoint::UnixSocket(unix_socket_path_for_dir(&canonical, &std::env::temp_dir()))
    }

    #[cfg(not(any(unix, windows)))]
    {
        FsMonitorEndpoint::UnixSocket(canonical.join("fsmonitor--daemon.ipc"))
    }
}

fn sha256_hex(bytes: &[u8]) -> String {
    let digest = hash_container_bytes(ObjectFormat::Sha256, bytes);
    let mut out = String::with_capacity(digest.as_bytes().len() * 2);
    const HEX: &[u8; 16] = b"0123456789abcdef";
    for &b in digest.as_bytes() {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(unix)]
#[allow(unsafe_code)]
fn unix_euid() -> u32 {
    // SAFETY: `geteuid(2)` is always safe and has no failure modes.
    unsafe { libc::geteuid() }
}

#[cfg(not(unix))]
#[allow(dead_code)]
fn unix_euid() -> u32 {
    0
}

#[cfg_attr(not(unix), allow(dead_code))]
fn unix_socket_path_for_dir(canonical_git_dir: &Path, temp_dir: &Path) -> PathBuf {
    let direct = canonical_git_dir.join("fsmonitor--daemon.ipc");
    if path_byte_len(&direct) < UNIX_SUN_PATH_SAFE_LIMIT {
        return direct;
    }
    let hex = sha256_hex(&path_bytes(canonical_git_dir));
    let prefix = hex.get(..24).unwrap_or(&hex);
    let user_subdir = format!("arks-{}", unix_euid());
    let filename = format!("arks-fsm-{prefix}.ipc");
    if let Ok(xdg) = std::env::var("XDG_RUNTIME_DIR")
        && !xdg.is_empty()
    {
        let candidate = PathBuf::from(xdg).join(&user_subdir).join(&filename);
        if path_byte_len(&candidate) < UNIX_SUN_PATH_SAFE_LIMIT {
            return candidate;
        }
    }
    let hashed = temp_dir.join(&user_subdir).join(&filename);
    if path_byte_len(&hashed) < UNIX_SUN_PATH_SAFE_LIMIT {
        hashed
    } else {
        PathBuf::from("/tmp").join(&user_subdir).join(filename)
    }
}

#[cfg_attr(not(windows), allow(dead_code))]
fn windows_pipe_name_for_key(canonical_path: &str) -> String {
    let stripped = canonical_path
        .strip_prefix(r"\\?\")
        .unwrap_or(canonical_path);
    let normalized = stripped.replace('/', r"\").to_ascii_lowercase();
    let hex = sha256_hex(normalized.as_bytes());
    let prefix = hex.get(..32).unwrap_or(&hex);
    format!(r"\\.\pipe\arks-fsmonitor-{prefix}")
}

#[cfg_attr(not(unix), allow(dead_code))]
fn path_bytes(path: &Path) -> Vec<u8> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().to_vec()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().as_bytes().to_vec()
    }
}

#[cfg_attr(not(unix), allow(dead_code))]
fn path_byte_len(path: &Path) -> usize {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        path.as_os_str().as_bytes().len()
    }
    #[cfg(not(unix))]
    {
        path.to_string_lossy().len()
    }
}

fn push_hex4(out: &mut Vec<u8>, value: usize) {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    out.push(HEX[(value >> 12) & 0x0f]);
    out.push(HEX[(value >> 8) & 0x0f]);
    out.push(HEX[(value >> 4) & 0x0f]);
    out.push(HEX[value & 0x0f]);
}

fn parse_hex4(hdr: &[u8]) -> Result<usize, VfsError> {
    if hdr.len() != 4 {
        return Err(VfsError::Protocol("pkt-line header must be 4 bytes".into()));
    }
    let mut val: usize = 0;
    for &b in hdr {
        let nibble = match b {
            b'0'..=b'9' => usize::from(b - b'0'),
            b'a'..=b'f' => usize::from(b - b'a' + 10),
            b'A'..=b'F' => usize::from(b - b'A' + 10),
            _ => {
                return Err(VfsError::Protocol(format!(
                    "invalid hex digit 0x{b:02x} in pkt-line length"
                )));
            }
        };
        val = (val << 4) | nibble;
    }
    Ok(val)
}

/// Encode `payload` as one or more Git pkt-line frames (chunked at 65,516 bytes).
///
/// An empty payload encodes as the empty data pkt-line `0004`. Callers framing a
/// complete simple-IPC message append [`PKT_FLUSH`] (`0000`).
pub fn encode_pkt_line(payload: &[u8]) -> Vec<u8> {
    if payload.is_empty() {
        return b"0004".to_vec();
    }
    let chunk_count = payload.len().div_ceil(MAX_PKT_DATA);
    let mut out = Vec::with_capacity(payload.len().saturating_add(chunk_count * 4));
    for chunk in payload.chunks(MAX_PKT_DATA) {
        push_hex4(&mut out, chunk.len() + 4);
        out.extend_from_slice(chunk);
    }
    out
}

/// Decode consecutive Git pkt-lines from `buf`, stopping cleanly at a `0000` flush
/// packet or aligned end-of-buffer.
pub fn decode_pkt_lines(buf: &[u8]) -> Result<Vec<Vec<u8>>, VfsError> {
    let mut lines = Vec::new();
    let mut pos = 0usize;
    let mut total_bytes = 0usize;

    while pos < buf.len() {
        let Some(hdr) = buf.get(pos..pos + 4) else {
            return Err(VfsError::Protocol(
                "truncated pkt-line length header".into(),
            ));
        };
        let len = parse_hex4(hdr)?;
        if len == 0 {
            break;
        }
        if len == 1 || len == 2 {
            pos += 4;
            continue;
        }
        if !(4..=MAX_PKT_DATA + 4).contains(&len) {
            return Err(VfsError::Protocol(format!("invalid pkt-line length {len}")));
        }
        let end = pos
            .checked_add(len)
            .ok_or_else(|| VfsError::Protocol("pkt-line length overflow".into()))?;
        let Some(chunk) = buf.get(pos + 4..end) else {
            return Err(VfsError::Protocol("truncated pkt-line payload".into()));
        };
        total_bytes = total_bytes
            .checked_add(chunk.len())
            .filter(|&n| n <= MAX_IPC_MESSAGE_BYTES)
            .ok_or_else(|| VfsError::Protocol("pkt-line message exceeds size limit".into()))?;
        lines.push(chunk.to_vec());
        pos = end;
    }

    Ok(lines)
}

fn read_pkt_message<R: Read>(reader: &mut R) -> Result<Vec<u8>, VfsError> {
    let mut out = Vec::new();
    let mut hdr = [0u8; 4];
    let mut chunks = 0usize;

    loop {
        chunks += 1;
        if chunks > MAX_PKT_CHUNKS {
            return Err(VfsError::Protocol(format!(
                "pkt-line message exceeded max chunk count {MAX_PKT_CHUNKS}"
            )));
        }
        match reader.read_exact(&mut hdr) {
            Ok(()) => {}
            Err(err) if err.kind() == io::ErrorKind::UnexpectedEof && out.is_empty() => {
                return Err(VfsError::Protocol("unexpected EOF before pkt-line".into()));
            }
            Err(err) => return Err(VfsError::Io(err)),
        }
        let len = parse_hex4(&hdr)?;
        if len == 0 {
            return Ok(out);
        }
        if len == 1 || len == 2 {
            continue;
        }
        if !(4..=MAX_PKT_DATA + 4).contains(&len) {
            return Err(VfsError::Protocol(format!("invalid pkt-line length {len}")));
        }
        let payload_len = len - 4;
        let next_total = out
            .len()
            .checked_add(payload_len)
            .filter(|&n| n <= MAX_IPC_MESSAGE_BYTES)
            .ok_or_else(|| VfsError::Protocol("pkt-line message exceeds size limit".into()))?;
        let start = out.len();
        out.resize(next_total, 0);
        reader.read_exact(&mut out[start..])?;
    }
}

/// Encode an [`FsMonitorRequest`] as a flush-terminated pkt-line message.
pub fn encode_request(req: &FsMonitorRequest) -> Vec<u8> {
    let payload: &[u8] = match req {
        FsMonitorRequest::Query { token } => token.as_bytes(),
        FsMonitorRequest::Quit => b"quit",
        FsMonitorRequest::Health => b"health",
    };
    let mut wire = encode_pkt_line(payload);
    wire.extend_from_slice(PKT_FLUSH);
    wire
}

/// Decode a raw pkt-line payload into an [`FsMonitorRequest`].
pub fn decode_request(payload: &[u8]) -> FsMonitorRequest {
    let mut end = payload.len();
    while end > 0 && matches!(payload[end - 1], 0 | b'\r' | b'\n') {
        end -= 1;
    }
    match std::str::from_utf8(&payload[..end]) {
        Ok("quit" | "command=quit") => FsMonitorRequest::Quit,
        Ok("health" | "command=health") => FsMonitorRequest::Health,
        Ok("flush") => FsMonitorRequest::Query {
            token: String::new(),
        },
        Ok(tok) => FsMonitorRequest::Query {
            token: tok.to_string(),
        },
        Err(_) => FsMonitorRequest::Query {
            token: String::new(),
        },
    }
}

/// Encode an [`FsMonitorResponse`] into Git `fsmonitor--daemon` NUL-delimited body bytes:
/// `<token>\0<path1>\0<path2>\0` (or `<token>\0/\0` when `trivial_full_rescan` is `true`).
pub fn encode_response_payload(resp: &FsMonitorResponse) -> Vec<u8> {
    let mut body = Vec::with_capacity(resp.token.len().saturating_add(32));
    body.extend_from_slice(resp.token.as_bytes());
    body.push(0);
    if resp.trivial_full_rescan || resp.dirty_paths.iter().any(|p| p == "/") {
        body.extend_from_slice(b"/\0");
        return body;
    }
    for path in &resp.dirty_paths {
        if !path.is_empty() {
            body.extend_from_slice(path.as_bytes());
            body.push(0);
        }
    }
    body
}

/// Encode an [`FsMonitorResponse`] as a flush-terminated Git simple-IPC pkt-line message.
pub fn encode_response(resp: &FsMonitorResponse) -> Vec<u8> {
    let payload = encode_response_payload(resp);
    let mut wire = encode_pkt_line(&payload);
    wire.extend_from_slice(PKT_FLUSH);
    wire
}

/// Decode a NUL-delimited Git `fsmonitor--daemon` response payload.
pub fn decode_response_payload(payload: &[u8]) -> Result<FsMonitorResponse, VfsError> {
    let Some(nul_pos) = payload.iter().position(|&b| b == 0) else {
        return Err(VfsError::Protocol(
            "fsmonitor response missing NUL token terminator".into(),
        ));
    };
    let token = std::str::from_utf8(&payload[..nul_pos])
        .map_err(|_| VfsError::Protocol("fsmonitor token is not valid UTF-8".into()))?
        .to_string();

    let mut dirty_paths = Vec::new();
    let rest = &payload[nul_pos + 1..];
    for entry in rest.split(|&b| b == 0) {
        if entry.is_empty() {
            continue;
        }
        let path = String::from_utf8_lossy(entry).into_owned();
        if path == "/" {
            return Ok(FsMonitorResponse {
                token,
                dirty_paths: Vec::new(),
                trivial_full_rescan: true,
            });
        }
        dirty_paths.push(path);
    }

    Ok(FsMonitorResponse {
        token,
        dirty_paths,
        trivial_full_rescan: false,
    })
}

/// Decode a flush-terminated Git simple-IPC pkt-line response message.
pub fn decode_response(wire: &[u8]) -> Result<FsMonitorResponse, VfsError> {
    let lines = decode_pkt_lines(wire)?;
    let mut payload = Vec::new();
    for line in lines {
        payload.extend_from_slice(&line);
    }
    decode_response_payload(&payload)
}

#[derive(Debug, Clone)]
struct JournalEntry {
    seq: u64,
    dirty_paths: Vec<String>,
    overflow: bool,
}

/// Bounded monotonic token journal backing `arks fsmonitor--daemon`.
#[derive(Debug, Clone)]
pub struct FsMonitorState {
    epoch: u64,
    seq: u64,
    min_valid_client_seq: u64,
    max_entries: usize,
    journal: VecDeque<JournalEntry>,
}

impl Default for FsMonitorState {
    fn default() -> Self {
        Self::new()
    }
}

impl FsMonitorState {
    /// Create a new state with a fresh monotonic epoch and [`DEFAULT_JOURNAL_CAPACITY`].
    pub fn new() -> Self {
        Self::with_capacity(DEFAULT_JOURNAL_CAPACITY)
    }

    /// Create a new state with a fresh monotonic epoch and custom ring-buffer capacity.
    pub fn with_capacity(max_entries: usize) -> Self {
        Self::with_epoch_and_capacity(next_epoch(), max_entries)
    }

    /// Create a state with an explicit epoch and ring-buffer capacity (useful in tests).
    pub fn with_epoch_and_capacity(epoch: u64, max_entries: usize) -> Self {
        Self {
            epoch: epoch.max(1),
            seq: 0,
            min_valid_client_seq: 0,
            max_entries: max_entries.max(1),
            journal: VecDeque::new(),
        }
    }

    pub fn epoch(&self) -> u64 {
        self.epoch
    }

    pub fn seq(&self) -> u64 {
        self.seq
    }

    /// Return the current token (`builtin:<epoch>:<seq>`).
    pub fn current_token(&self) -> String {
        format!("{FSMONITOR_TOKEN_PREFIX}{}:{}", self.epoch, self.seq)
    }

    /// Parse a token string (`builtin:<epoch>:<seq>`) into `(epoch, seq)`.
    pub fn parse_token(token: &str) -> Option<(u64, u64)> {
        let rest = token.strip_prefix(FSMONITOR_TOKEN_PREFIX)?;
        let (ep, sq) = rest.split_once(':')?;
        let epoch = ep.parse::<u64>().ok()?;
        let seq = sq.parse::<u64>().ok()?;
        Some((epoch, seq))
    }

    /// Record a [`WatcherDrainResult`] from [`DirtyDirWatcher::drain_dirty_dirs_detailed`].
    ///
    /// If `overflow_full_rescan` is set, or if the repository root (`""`) was marked dirty
    /// without top-level file expansion, records a fail-safe overflow entry so clients
    /// perform a safe full rescan.
    pub fn record_drain(&mut self, drain: &WatcherDrainResult) {
        if !drain.overflow_full_rescan && drain.dirty_dirs.is_empty() {
            return;
        }
        if drain.overflow_full_rescan {
            self.record_paths(Vec::new(), true);
            return;
        }

        let mut paths = Vec::with_capacity(drain.dirty_dirs.len());
        for raw in &drain.dirty_dirs {
            let norm = normalize_rel_dir(raw);
            if norm.is_empty() {
                self.record_paths(Vec::new(), true);
                return;
            }
            paths.push(format!("{norm}/"));
        }
        self.record_paths(paths, false);
    }

    /// Record explicit repository-relative dirty paths (files without trailing `/`,
    /// directories with trailing `/`) or an overflow marker.
    pub fn record_paths(&mut self, dirty_paths: Vec<String>, overflow: bool) {
        if !overflow && dirty_paths.is_empty() {
            return;
        }
        self.seq = self.seq.saturating_add(1);
        let stored_paths = if overflow {
            Vec::new()
        } else {
            let mut set = BTreeSet::new();
            for p in dirty_paths {
                let cleaned = p.replace('\\', "/");
                let cleaned = cleaned.trim_start_matches('/');
                if !cleaned.is_empty() {
                    set.insert(cleaned.to_string());
                }
            }
            set.into_iter().collect()
        };

        self.journal.push_back(JournalEntry {
            seq: self.seq,
            dirty_paths: stored_paths,
            overflow,
        });

        while self.journal.len() > self.max_entries {
            if let Some(evicted) = self.journal.pop_front() {
                self.min_valid_client_seq = self.min_valid_client_seq.max(evicted.seq);
            }
        }
    }

    /// Compute the [`FsMonitorResponse`] covering all events strictly after `token`.
    ///
    /// Unknown, malformed, wrong-epoch, evicted/stale, or future tokens safely return
    /// `trivial_full_rescan = true` alongside the latest token.
    pub fn query_since(&self, token: &str) -> FsMonitorResponse {
        let current = self.current_token();
        let Some((tok_epoch, tok_seq)) = Self::parse_token(token) else {
            return FsMonitorResponse {
                token: current,
                dirty_paths: Vec::new(),
                trivial_full_rescan: true,
            };
        };

        if tok_epoch != self.epoch || tok_seq < self.min_valid_client_seq || tok_seq > self.seq {
            return FsMonitorResponse {
                token: current,
                dirty_paths: Vec::new(),
                trivial_full_rescan: true,
            };
        }

        if tok_seq == self.seq {
            return FsMonitorResponse {
                token: current,
                dirty_paths: Vec::new(),
                trivial_full_rescan: false,
            };
        }

        let mut merged = BTreeSet::new();
        for entry in &self.journal {
            if entry.seq <= tok_seq {
                continue;
            }
            if entry.overflow {
                return FsMonitorResponse {
                    token: current,
                    dirty_paths: Vec::new(),
                    trivial_full_rescan: true,
                };
            }
            for p in &entry.dirty_paths {
                merged.insert(p.clone());
            }
        }

        FsMonitorResponse {
            token: current,
            dirty_paths: merged.into_iter().collect(),
            trivial_full_rescan: false,
        }
    }
}

fn normalize_rel_dir(raw: &str) -> String {
    let slash = raw.replace('\\', "/");
    slash.trim_matches('/').to_string()
}

fn next_epoch() -> u64 {
    let now_ns = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(1)
        .max(1);
    let mut prev = NEXT_EPOCH_FLOOR.load(Ordering::Relaxed);
    loop {
        let next = now_ns.max(prev.saturating_add(1));
        match NEXT_EPOCH_FLOOR.compare_exchange_weak(
            prev,
            next,
            Ordering::AcqRel,
            Ordering::Relaxed,
        ) {
            Ok(_) => return next,
            Err(actual) => prev = actual,
        }
    }
}

/// Snapshot of direct non-directory children of `work_tree` so root-level file edits
/// report exact file names instead of forcing full-tree rescans.
#[derive(Debug, Default)]
struct RootFileSnapshot {
    entries: BTreeMap<String, RootFileMeta>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct RootFileMeta {
    kind: u8,
    size: u64,
    mtime_ns: u128,
}

impl RootFileSnapshot {
    fn capture(work_tree: &Path) -> io::Result<Self> {
        let mut entries = BTreeMap::new();
        for entry in fs::read_dir(work_tree)? {
            let entry = match entry {
                Ok(e) => e,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let name = entry.file_name().to_string_lossy().into_owned();
            if name == ".git" {
                continue;
            }
            let meta = match fs::symlink_metadata(entry.path()) {
                Ok(m) => m,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let ft = meta.file_type();
            if ft.is_dir() {
                continue;
            }
            let kind = if ft.is_symlink() {
                2u8
            } else if ft.is_file() {
                1u8
            } else {
                3u8
            };
            let mtime_ns = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_nanos());
            entries.insert(
                name,
                RootFileMeta {
                    kind,
                    size: meta.len(),
                    mtime_ns,
                },
            );
        }
        Ok(Self { entries })
    }

    fn diff_and_update(&mut self, work_tree: &Path) -> io::Result<Vec<String>> {
        let fresh = Self::capture(work_tree)?;
        let mut changed = Vec::new();
        for (name, meta) in &fresh.entries {
            if self.entries.get(name) != Some(meta) {
                changed.push(name.clone());
            }
        }
        for old_name in self.entries.keys() {
            if !fresh.entries.contains_key(old_name) {
                changed.push(old_name.clone());
            }
        }
        self.entries = fresh.entries;
        Ok(changed)
    }
}

struct DaemonContext {
    work_tree: PathBuf,
    watcher: DirtyDirWatcher,
    root_files: RootFileSnapshot,
    state: FsMonitorState,
}

impl DaemonContext {
    fn new(work_tree: PathBuf) -> Result<Self, VfsError> {
        let watcher = DirtyDirWatcher::watch(&work_tree)?;
        let root_files = RootFileSnapshot::capture(&work_tree)?;
        Ok(Self {
            work_tree,
            watcher,
            root_files,
            state: FsMonitorState::new(),
        })
    }

    fn drain_watcher(&mut self) {
        let drain = match self.watcher.drain_dirty_dirs_detailed() {
            Ok(d) => d,
            Err(_) => {
                self.state.record_paths(Vec::new(), true);
                return;
            }
        };
        if !drain.overflow_full_rescan && drain.dirty_dirs.is_empty() {
            return;
        }
        if drain.overflow_full_rescan {
            if let Ok(fresh) = RootFileSnapshot::capture(&self.work_tree) {
                self.root_files = fresh;
            }
            self.state.record_paths(Vec::new(), true);
            return;
        }

        let mut paths = Vec::new();
        let mut root_dirty = false;
        for raw in &drain.dirty_dirs {
            let norm = normalize_rel_dir(raw);
            if norm.is_empty() {
                root_dirty = true;
            } else {
                paths.push(format!("{norm}/"));
            }
        }

        if root_dirty {
            match self.root_files.diff_and_update(&self.work_tree) {
                Ok(changed_root_files) => {
                    paths.extend(changed_root_files);
                    if paths.is_empty() {
                        // Root directory changed (e.g. same-tick overwrite or metadata change)
                        // with no observable root-file delta and no dirty subdirs: fail safe.
                        self.state.record_paths(Vec::new(), true);
                        return;
                    }
                }
                Err(_) => {
                    self.state.record_paths(Vec::new(), true);
                    return;
                }
            }
        }

        self.state.record_paths(paths, false);
    }

    /// Handle one decoded request and return `(response, should_stop)`.
    fn handle_request(&mut self, req: FsMonitorRequest) -> (FsMonitorResponse, bool) {
        match req {
            FsMonitorRequest::Query { token } => {
                // Drain watcher synchronously before answering so newly written files
                // are immediately reflected without waiting for the idle poll timer.
                self.drain_watcher();
                (self.state.query_since(&token), false)
            }
            FsMonitorRequest::Health => (
                FsMonitorResponse {
                    token: self.state.current_token(),
                    dirty_paths: Vec::new(),
                    trivial_full_rescan: false,
                },
                false,
            ),
            FsMonitorRequest::Quit => (
                FsMonitorResponse {
                    token: self.state.current_token(),
                    dirty_paths: Vec::new(),
                    trivial_full_rescan: false,
                },
                true,
            ),
        }
    }
}

fn write_state_file(git_dir: &Path, work_tree: &Path, endpoint: &FsMonitorEndpoint, epoch: u64) {
    let path = state_file_path(git_dir);
    let content = format!(
        "pid={}\nendpoint={endpoint}\nepoch={epoch}\nwork_tree={}\n",
        std::process::id(),
        work_tree.display()
    );
    let _ = fs::write(path, content);
}

fn remove_state_file(git_dir: &Path) {
    let path = state_file_path(git_dir);
    let _ = fs::remove_file(path);
}

/// Run the `arks fsmonitor--daemon` IPC server loop until `stop` is signaled or a
/// client sends [`FsMonitorRequest::Quit`].
///
/// If `ready_tx` is provided, sends `Ok(())` once the watcher is initialized and the
/// IPC listener is bound and accepting connections, or `Err(e)` if startup fails.
pub fn run_fsmonitor_daemon(
    cfg: FsMonitorDaemonConfig,
    stop: Arc<AtomicBool>,
    ready_tx: Option<Sender<Result<(), VfsError>>>,
) -> Result<(), VfsError> {
    let mut ready_tx = ready_tx;
    let notify_err = |tx: &mut Option<Sender<Result<(), VfsError>>>, msg: &VfsError| {
        if let Some(sender) = tx.take() {
            let _ = sender.send(Err(VfsError::Protocol(msg.to_string())));
        }
    };

    let ctx = match DaemonContext::new(cfg.work_tree.clone()) {
        Ok(c) => c,
        Err(err) => {
            notify_err(&mut ready_tx, &err);
            return Err(err);
        }
    };
    let endpoint = ipc_endpoint_for_repo(&cfg.git_dir);
    let poll_interval = Duration::from_millis(cfg.poll_interval_ms.clamp(10, 5_000));

    #[cfg(unix)]
    {
        unix_ipc::run_server(cfg, endpoint, ctx, poll_interval, stop, ready_tx)
    }

    #[cfg(windows)]
    {
        win_pipe::run_server(cfg, endpoint, ctx, poll_interval, stop, ready_tx)
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (cfg, endpoint, ctx, poll_interval, stop);
        let err = VfsError::Unsupported("fsmonitor--daemon IPC unsupported on this OS".into());
        notify_err(&mut ready_tx, &err);
        Err(err)
    }
}

/// Query a running `fsmonitor--daemon` for changes since `token`.
pub fn query_fsmonitor_daemon(git_dir: &Path, token: &str) -> Result<FsMonitorResponse, VfsError> {
    let endpoint = ipc_endpoint_for_repo(git_dir);
    send_request(
        &endpoint,
        &FsMonitorRequest::Query {
            token: token.to_string(),
        },
        Duration::from_secs(5),
    )
}

/// Probe whether `fsmonitor--daemon` is currently serving `git_dir`.
pub fn probe_fsmonitor_status(git_dir: &Path) -> FsMonitorStatus {
    let endpoint = ipc_endpoint_for_repo(git_dir);
    match send_request(
        &endpoint,
        &FsMonitorRequest::Health,
        Duration::from_millis(750),
    ) {
        Ok(resp) => FsMonitorStatus::Running {
            endpoint,
            token: resp.token,
        },
        Err(_) => FsMonitorStatus::NotRunning { endpoint },
    }
}

/// Ask a running `fsmonitor--daemon` for `git_dir` to shut down cleanly.
///
/// Returns `Ok(true)` if a running daemon was stopped, or `Ok(false)` if none was running.
pub fn stop_fsmonitor_daemon(git_dir: &Path) -> Result<bool, VfsError> {
    let endpoint = ipc_endpoint_for_repo(git_dir);
    match send_request(&endpoint, &FsMonitorRequest::Quit, Duration::from_secs(2)) {
        Ok(_) => {
            // Wait briefly for the listener socket / pipe handle to close cleanly so an
            // immediate follow-up `status` or `start` observes deterministic shutdown.
            let deadline = Instant::now() + Duration::from_millis(600);
            while Instant::now() < deadline {
                if matches!(
                    probe_fsmonitor_status(git_dir),
                    FsMonitorStatus::NotRunning { .. }
                ) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(15));
            }
            Ok(true)
        }
        Err(VfsError::Io(ref err)) if is_not_running_io_error(err) => Ok(false),
        Err(err) => Err(err),
    }
}

fn is_not_running_io_error(err: &io::Error) -> bool {
    if matches!(
        err.kind(),
        io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused
    ) {
        return true;
    }
    #[cfg(windows)]
    {
        // ERROR_FILE_NOT_FOUND (2), ERROR_PIPE_NOT_CONNECTED (233)
        if matches!(err.raw_os_error(), Some(2 | 233)) {
            return true;
        }
    }
    false
}

fn send_request(
    endpoint: &FsMonitorEndpoint,
    req: &FsMonitorRequest,
    timeout: Duration,
) -> Result<FsMonitorResponse, VfsError> {
    match endpoint {
        #[cfg(unix)]
        FsMonitorEndpoint::UnixSocket(path) => unix_ipc::send_request(path, req, timeout),
        #[cfg(windows)]
        FsMonitorEndpoint::WindowsNamedPipe(pipe) => win_pipe::send_request(pipe, req, timeout),
        #[allow(unreachable_patterns)]
        _ => Err(VfsError::Unsupported(format!(
            "unsupported endpoint {endpoint} on this OS"
        ))),
    }
}

/// Handle to a detached `fsmonitor--daemon` child process spawned without leaking
/// parent stdout/stderr pipes (using `CreateProcessW(..., bInheritHandles = FALSE)` on Windows).
pub struct DetachedDaemonProcess {
    #[cfg(not(windows))]
    child: std::process::Child,
    #[cfg(windows)]
    process: win_pipe::OwnedHandle,
}

impl DetachedDaemonProcess {
    /// Non-blocking check for premature daemon exit.
    pub fn try_exit_code(&mut self) -> io::Result<Option<i32>> {
        #[cfg(not(windows))]
        {
            Ok(self
                .child
                .try_wait()?
                .map(|status| status.code().unwrap_or(-1)))
        }
        #[cfg(windows)]
        {
            win_pipe::try_process_exit_code(&self.process)
        }
    }
}

/// Spawn `exe` as a detached `fsmonitor--daemon run` process with `ARKS_PERSONALITY=arks`.
///
/// On Windows this invokes `CreateProcessW` with `bInheritHandles = FALSE` so the detached
/// daemon never inherits the caller's stdout/stderr pipes (avoiding deadlocks when callers
/// capture `arks fsmonitor--daemon start` output via pipes).
pub fn spawn_detached_fsmonitor_daemon(
    exe: &Path,
    git_dir: &Path,
    work_tree: &Path,
) -> io::Result<DetachedDaemonProcess> {
    #[cfg(not(windows))]
    {
        use std::process::{Command, Stdio};
        let child = Command::new(exe)
            .arg("--git-dir")
            .arg(git_dir)
            .arg("--work-tree")
            .arg(work_tree)
            .arg("fsmonitor--daemon")
            .arg("run")
            .current_dir(work_tree)
            .env("ARKS_PERSONALITY", "arks")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()?;
        Ok(DetachedDaemonProcess { child })
    }
    #[cfg(windows)]
    {
        let process = win_pipe::spawn_detached_no_inherit(exe, git_dir, work_tree)?;
        Ok(DetachedDaemonProcess { process })
    }
}

/// Quote a single UTF-16 argument according to Windows `CommandLineToArgvW` rules.
#[cfg(any(windows, test))]
pub(crate) fn append_windows_quoted_arg_utf16(arg: &[u16], out: &mut Vec<u16>) {
    const SPACE: u16 = b' ' as u16;
    const TAB: u16 = b'\t' as u16;
    const QUOTE: u16 = b'"' as u16;
    const BACKSLASH: u16 = b'\\' as u16;

    let needs_quotes = arg.is_empty() || arg.iter().any(|&c| c == SPACE || c == TAB || c == QUOTE);
    if !needs_quotes {
        out.extend_from_slice(arg);
        return;
    }

    out.push(QUOTE);
    let mut backslashes = 0usize;
    for &ch in arg {
        if ch == BACKSLASH {
            backslashes += 1;
        } else if ch == QUOTE {
            for _ in 0..(backslashes * 2 + 1) {
                out.push(BACKSLASH);
            }
            out.push(QUOTE);
            backslashes = 0;
        } else {
            for _ in 0..backslashes {
                out.push(BACKSLASH);
            }
            backslashes = 0;
            out.push(ch);
        }
    }
    for _ in 0..(backslashes * 2) {
        out.push(BACKSLASH);
    }
    out.push(QUOTE);
}

#[cfg(any(windows, test))]
fn ascii_upper_u16(c: u16) -> u16 {
    if (b'a' as u16..=b'z' as u16).contains(&c) {
        c - 32
    } else {
        c
    }
}

/// Build a sorted, double-NUL-terminated UTF-16 environment block for `CreateProcessW`,
/// overriding `override_key` (ASCII case-insensitive) with `override_val`.
#[cfg(any(windows, test))]
pub(crate) fn build_windows_env_block_utf16(
    existing: Vec<(Vec<u16>, Vec<u16>)>,
    override_key: &[u16],
    override_val: &[u16],
) -> Vec<u16> {
    let mut filtered: Vec<(Vec<u16>, Vec<u16>)> = existing
        .into_iter()
        .filter(|(k, _)| {
            !(k.len() == override_key.len()
                && k.iter()
                    .zip(override_key.iter())
                    .all(|(&a, &b)| ascii_upper_u16(a) == ascii_upper_u16(b)))
        })
        .collect();
    filtered.push((override_key.to_vec(), override_val.to_vec()));
    filtered.sort_by(|(a, _), (b, _)| {
        a.iter()
            .map(|&c| ascii_upper_u16(c))
            .cmp(b.iter().map(|&c| ascii_upper_u16(c)))
    });

    let mut block = Vec::new();
    for (k, v) in filtered {
        block.extend_from_slice(&k);
        block.push(b'=' as u16);
        block.extend_from_slice(&v);
        block.push(0);
    }
    if block.is_empty() {
        block.push(0);
    }
    block.push(0);
    block
}

#[cfg(unix)]
mod unix_ipc {
    use super::*;
    use std::net::Shutdown;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::{UnixListener, UnixStream};

    struct SocketCleanupGuard {
        socket_path: PathBuf,
        git_dir: PathBuf,
    }

    impl Drop for SocketCleanupGuard {
        fn drop(&mut self) {
            let _ = fs::remove_file(&self.socket_path);
            remove_state_file(&self.git_dir);
        }
    }

    pub(super) fn send_request(
        socket_path: &Path,
        req: &FsMonitorRequest,
        timeout: Duration,
    ) -> Result<FsMonitorResponse, VfsError> {
        let mut stream = UnixStream::connect(socket_path)?;
        let _ = stream.set_read_timeout(Some(timeout));
        let _ = stream.set_write_timeout(Some(timeout));

        let wire = encode_request(req);
        stream.write_all(&wire)?;
        stream.flush()?;
        let _ = stream.shutdown(Shutdown::Write);

        let payload = read_pkt_message(&mut stream)?;
        decode_response_payload(&payload)
    }

    pub(super) fn run_server(
        cfg: FsMonitorDaemonConfig,
        endpoint: FsMonitorEndpoint,
        mut ctx: DaemonContext,
        poll_interval: Duration,
        stop: Arc<AtomicBool>,
        mut ready_tx: Option<Sender<Result<(), VfsError>>>,
    ) -> Result<(), VfsError> {
        let FsMonitorEndpoint::UnixSocket(ref sock_path) = endpoint else {
            let err = VfsError::InvalidArgument("expected UnixSocket endpoint on Unix".into());
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(Err(VfsError::InvalidArgument(err.to_string())));
            }
            return Err(err);
        };

        if let Some(parent) = sock_path.parent()
            && !parent.as_os_str().is_empty()
        {
            if let Err(err) = fs::create_dir_all(parent) {
                let verr = VfsError::Io(err);
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(Err(VfsError::Protocol(verr.to_string())));
                }
                return Err(verr);
            }
            if parent.file_name().and_then(|n| n.to_str()) == Some(&format!("arks-{}", unix_euid()))
            {
                use std::os::unix::fs::MetadataExt;
                let meta = match fs::symlink_metadata(parent) {
                    Ok(m) => m,
                    Err(err) => {
                        let verr = VfsError::Io(err);
                        if let Some(tx) = ready_tx.take() {
                            let _ = tx.send(Err(VfsError::Protocol(verr.to_string())));
                        }
                        return Err(verr);
                    }
                };
                if !meta.file_type().is_dir() || meta.uid() != unix_euid() {
                    let msg = format!(
                        "refusing untrusted Unix runtime socket dir {} (expected owned directory)",
                        parent.display()
                    );
                    if let Some(tx) = ready_tx.take() {
                        let _ = tx.send(Err(VfsError::PermissionDenied(msg.clone())));
                    }
                    return Err(VfsError::PermissionDenied(msg));
                }
                let _ = fs::set_permissions(parent, fs::Permissions::from_mode(0o700));
            }
        }

        if fs::symlink_metadata(sock_path).is_ok() {
            if send_request(
                sock_path,
                &FsMonitorRequest::Health,
                Duration::from_millis(300),
            )
            .is_ok()
            {
                let msg = format!(
                    "fsmonitor--daemon already running on {}",
                    sock_path.display()
                );
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(Err(VfsError::AlreadyExists(msg.clone())));
                }
                return Err(VfsError::AlreadyExists(msg));
            }
            let _ = fs::remove_file(sock_path);
        }

        let listener = match UnixListener::bind(sock_path) {
            Ok(l) => l,
            Err(err) => {
                let verr = VfsError::Io(err);
                if let Some(tx) = ready_tx.take() {
                    let _ = tx.send(Err(VfsError::Protocol(verr.to_string())));
                }
                return Err(verr);
            }
        };
        let _ = fs::set_permissions(sock_path, fs::Permissions::from_mode(0o600));
        if let Err(err) = listener.set_nonblocking(true) {
            let _ = fs::remove_file(sock_path);
            let verr = VfsError::Io(err);
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(Err(VfsError::Protocol(verr.to_string())));
            }
            return Err(verr);
        }

        let _cleanup = SocketCleanupGuard {
            socket_path: sock_path.clone(),
            git_dir: cfg.git_dir.clone(),
        };
        write_state_file(&cfg.git_dir, &cfg.work_tree, &endpoint, ctx.state.epoch());

        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(Ok(()));
        }

        let sleep_slice = poll_interval.min(Duration::from_millis(15));
        let mut last_drain = Instant::now();

        while !stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((mut stream, _addr)) => {
                    let _ = stream.set_nonblocking(false);
                    let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                    let _ = stream.set_write_timeout(Some(Duration::from_secs(2)));

                    if let Ok(req_payload) = read_pkt_message(&mut stream) {
                        let req = decode_request(&req_payload);
                        let drained = matches!(req, FsMonitorRequest::Query { .. });
                        let (resp, should_stop) = ctx.handle_request(req);
                        if drained {
                            last_drain = Instant::now();
                        }
                        let wire = encode_response(&resp);
                        let _ = stream.write_all(&wire);
                        let _ = stream.flush();
                        if should_stop {
                            stop.store(true, Ordering::Release);
                            break;
                        }
                    }
                }
                Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                    if last_drain.elapsed() >= poll_interval {
                        ctx.drain_watcher();
                        last_drain = Instant::now();
                    }
                    std::thread::sleep(sleep_slice);
                }
                Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => {
                    std::thread::sleep(sleep_slice);
                }
            }
        }

        Ok(())
    }
}

#[cfg(windows)]
mod win_pipe {
    use super::*;
    use std::ffi::c_void;
    use std::os::windows::ffi::OsStrExt;

    type Handle = *mut c_void;
    type Bool = i32;

    const INVALID_HANDLE_VALUE: Handle = (-1isize) as Handle;
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const OPEN_EXISTING: u32 = 3;

    const PIPE_ACCESS_DUPLEX: u32 = 0x0000_0003;
    const FILE_FLAG_FIRST_PIPE_INSTANCE: u32 = 0x0008_0000;
    const PIPE_TYPE_BYTE: u32 = 0x0000_0000;
    const PIPE_READMODE_BYTE: u32 = 0x0000_0000;
    const PIPE_WAIT: u32 = 0x0000_0000;
    const PIPE_NOWAIT: u32 = 0x0000_0001;
    const PIPE_REJECT_REMOTE_CLIENTS: u32 = 0x0000_0008;

    const ERROR_BROKEN_PIPE: i32 = 109;
    const ERROR_PIPE_BUSY: i32 = 231;
    const ERROR_NO_DATA: i32 = 232;
    const ERROR_PIPE_CONNECTED: i32 = 535;
    const ERROR_PIPE_LISTENING: i32 = 536;

    const PIPE_BUF_BYTES: u32 = 65_536;
    const DETACHED_PROCESS: u32 = 0x0000_0008;
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    const CREATE_UNICODE_ENVIRONMENT: u32 = 0x0000_0400;
    const STILL_ACTIVE: u32 = 259;

    #[repr(C)]
    #[allow(dead_code)]
    struct StartupInfoW {
        cb: u32,
        lp_reserved: *mut u16,
        lp_desktop: *mut u16,
        lp_title: *mut u16,
        dw_x: u32,
        dw_y: u32,
        dw_x_size: u32,
        dw_y_size: u32,
        dw_x_count_chars: u32,
        dw_y_count_chars: u32,
        dw_fill_attribute: u32,
        dw_flags: u32,
        w_show_window: u16,
        cb_reserved2: u16,
        lp_reserved2: *mut u8,
        h_std_input: Handle,
        h_std_output: Handle,
        h_std_error: Handle,
    }

    #[repr(C)]
    #[allow(dead_code)]
    struct ProcessInformation {
        h_process: Handle,
        h_thread: Handle,
        dw_process_id: u32,
        dw_thread_id: u32,
    }

    #[allow(unsafe_code)]
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateNamedPipeW(
            lp_name: *const u16,
            dw_open_mode: u32,
            dw_pipe_mode: u32,
            n_max_instances: u32,
            n_out_buffer_size: u32,
            n_in_buffer_size: u32,
            n_default_time_out: u32,
            lp_security_attributes: *mut c_void,
        ) -> Handle;

        fn ConnectNamedPipe(h_named_pipe: Handle, lp_overlapped: *mut c_void) -> Bool;

        fn SetNamedPipeHandleState(
            h_named_pipe: Handle,
            lp_mode: *const u32,
            lp_max_collection_count: *const u32,
            lp_collect_data_timeout: *const u32,
        ) -> Bool;

        fn ReadFile(
            h_file: Handle,
            lp_buffer: *mut c_void,
            n_number_of_bytes_to_read: u32,
            lp_number_of_bytes_read: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> Bool;

        fn WriteFile(
            h_file: Handle,
            lp_buffer: *const c_void,
            n_number_of_bytes_to_write: u32,
            lp_number_of_bytes_written: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> Bool;

        fn FlushFileBuffers(h_file: Handle) -> Bool;
        fn DisconnectNamedPipe(h_named_pipe: Handle) -> Bool;
        fn CloseHandle(h_object: Handle) -> Bool;
        fn WaitNamedPipeW(lp_named_pipe_name: *const u16, n_time_out: u32) -> Bool;

        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: Handle,
        ) -> Handle;

        fn CreateProcessW(
            lp_application_name: *const u16,
            lp_command_line: *mut u16,
            lp_process_attributes: *const c_void,
            lp_thread_attributes: *const c_void,
            b_inherit_handles: Bool,
            dw_creation_flags: u32,
            lp_environment: *const c_void,
            lp_current_directory: *const u16,
            lp_startup_info: *const StartupInfoW,
            lp_process_information: *mut ProcessInformation,
        ) -> Bool;

        fn GetExitCodeProcess(h_process: Handle, lp_exit_code: *mut u32) -> Bool;
    }

    pub(super) struct OwnedHandle(Handle);

    impl OwnedHandle {
        fn raw(&self) -> Handle {
            self.0
        }
    }

    impl Drop for OwnedHandle {
        #[allow(unsafe_code)]
        fn drop(&mut self) {
            if !self.0.is_null() && self.0 != INVALID_HANDLE_VALUE {
                // SAFETY: `self.0` is an exclusively owned Win32 kernel handle.
                unsafe {
                    CloseHandle(self.0);
                }
            }
        }
    }

    struct StateCleanupGuard {
        git_dir: PathBuf,
    }

    impl Drop for StateCleanupGuard {
        fn drop(&mut self) {
            remove_state_file(&self.git_dir);
        }
    }

    struct PipeIo(Handle);

    impl Read for PipeIo {
        #[allow(unsafe_code)]
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            let to_read = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut bytes_read: u32 = 0;
            // SAFETY: `self.0` is a valid connected named-pipe handle and `buf` is a
            // writable slice of at least `to_read` bytes.
            let ok = unsafe {
                ReadFile(
                    self.0,
                    buf.as_mut_ptr().cast::<c_void>(),
                    to_read,
                    &mut bytes_read,
                    std::ptr::null_mut(),
                )
            };
            if ok != 0 {
                Ok(bytes_read as usize)
            } else {
                let err = io::Error::last_os_error();
                if matches!(err.raw_os_error(), Some(ERROR_BROKEN_PIPE | ERROR_NO_DATA)) {
                    Ok(0)
                } else {
                    Err(err)
                }
            }
        }
    }

    impl Write for PipeIo {
        #[allow(unsafe_code)]
        fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
            let to_write = u32::try_from(buf.len()).unwrap_or(u32::MAX);
            let mut bytes_written: u32 = 0;
            // SAFETY: `self.0` is a valid connected named-pipe handle and `buf` is a
            // readable slice of at least `to_write` bytes.
            let ok = unsafe {
                WriteFile(
                    self.0,
                    buf.as_ptr().cast::<c_void>(),
                    to_write,
                    &mut bytes_written,
                    std::ptr::null_mut(),
                )
            };
            if ok != 0 {
                Ok(bytes_written as usize)
            } else {
                Err(io::Error::last_os_error())
            }
        }

        #[allow(unsafe_code)]
        fn flush(&mut self) -> io::Result<()> {
            // SAFETY: `self.0` is a valid connected named-pipe handle.
            let ok = unsafe { FlushFileBuffers(self.0) };
            if ok != 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            }
        }
    }

    fn to_wide_nul(s: &str) -> Vec<u16> {
        std::ffi::OsStr::new(s)
            .encode_wide()
            .chain(std::iter::once(0))
            .collect()
    }

    #[allow(unsafe_code)]
    pub(super) fn send_request(
        pipe_name: &str,
        req: &FsMonitorRequest,
        timeout: Duration,
    ) -> Result<FsMonitorResponse, VfsError> {
        let wide = to_wide_nul(pipe_name);
        let deadline = Instant::now() + timeout;

        let handle = loop {
            // SAFETY: `wide` is a NUL-terminated UTF-16 pipe name; null security/template
            // pointers are documented defaults for `CreateFileW`.
            let h = unsafe {
                CreateFileW(
                    wide.as_ptr(),
                    GENERIC_READ | GENERIC_WRITE,
                    0,
                    std::ptr::null(),
                    OPEN_EXISTING,
                    0,
                    std::ptr::null_mut(),
                )
            };
            if h != INVALID_HANDLE_VALUE && !h.is_null() {
                break OwnedHandle(h);
            }
            let err = io::Error::last_os_error();
            if err.raw_os_error() == Some(ERROR_PIPE_BUSY) {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if remaining.is_zero() {
                    return Err(VfsError::Io(err));
                }
                let wait_ms = u32::try_from(remaining.as_millis())
                    .unwrap_or(u32::MAX)
                    .max(1);
                // SAFETY: `wide` is a NUL-terminated UTF-16 pipe name.
                let _ = unsafe { WaitNamedPipeW(wide.as_ptr(), wait_ms) };
                continue;
            }
            return Err(VfsError::Io(err));
        };

        let mut pipe_io = PipeIo(handle.raw());
        let wire = encode_request(req);
        pipe_io.write_all(&wire)?;
        let payload = read_pkt_message(&mut pipe_io)?;
        decode_response_payload(&payload)
    }

    #[allow(unsafe_code)]
    pub(super) fn run_server(
        cfg: FsMonitorDaemonConfig,
        endpoint: FsMonitorEndpoint,
        mut ctx: DaemonContext,
        poll_interval: Duration,
        stop: Arc<AtomicBool>,
        mut ready_tx: Option<Sender<Result<(), VfsError>>>,
    ) -> Result<(), VfsError> {
        let FsMonitorEndpoint::WindowsNamedPipe(ref pipe_name) = endpoint else {
            let err =
                VfsError::InvalidArgument("expected WindowsNamedPipe endpoint on Windows".into());
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(Err(VfsError::InvalidArgument(err.to_string())));
            }
            return Err(err);
        };

        let wide = to_wide_nul(pipe_name);
        // SAFETY: `wide` is NUL-terminated UTF-16; `FILE_FLAG_FIRST_PIPE_INSTANCE` enforces
        // single-daemon ownership and `PIPE_REJECT_REMOTE_CLIENTS` restricts access to local IPC.
        let raw_handle = unsafe {
            CreateNamedPipeW(
                wide.as_ptr(),
                PIPE_ACCESS_DUPLEX | FILE_FLAG_FIRST_PIPE_INSTANCE,
                PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_NOWAIT | PIPE_REJECT_REMOTE_CLIENTS,
                1,
                PIPE_BUF_BYTES,
                PIPE_BUF_BYTES,
                2_000,
                std::ptr::null_mut(),
            )
        };
        if raw_handle == INVALID_HANDLE_VALUE || raw_handle.is_null() {
            let err = io::Error::last_os_error();
            let verr = if err.raw_os_error() == Some(5) {
                VfsError::AlreadyExists(format!("fsmonitor--daemon already running on {pipe_name}"))
            } else {
                VfsError::Io(err)
            };
            if let Some(tx) = ready_tx.take() {
                let _ = tx.send(Err(VfsError::Protocol(verr.to_string())));
            }
            return Err(verr);
        }

        let pipe = OwnedHandle(raw_handle);
        let _state_cleanup = StateCleanupGuard {
            git_dir: cfg.git_dir.clone(),
        };
        write_state_file(&cfg.git_dir, &cfg.work_tree, &endpoint, ctx.state.epoch());

        if let Some(tx) = ready_tx.take() {
            let _ = tx.send(Ok(()));
        }

        let sleep_slice = poll_interval.min(Duration::from_millis(15));
        let mut last_drain = Instant::now();

        while !stop.load(Ordering::Acquire) {
            // SAFETY: `pipe.raw()` is a valid server-side named pipe handle in `PIPE_NOWAIT` mode.
            let connected = unsafe { ConnectNamedPipe(pipe.raw(), std::ptr::null_mut()) };
            let client_ready = if connected != 0 {
                true
            } else {
                match io::Error::last_os_error().raw_os_error() {
                    Some(ERROR_PIPE_CONNECTED) => true,
                    Some(ERROR_PIPE_LISTENING) => false,
                    Some(ERROR_NO_DATA) => {
                        // SAFETY: `pipe.raw()` is a valid server-side named pipe handle.
                        unsafe {
                            DisconnectNamedPipe(pipe.raw());
                        }
                        false
                    }
                    _ => false,
                }
            };

            if !client_ready {
                if last_drain.elapsed() >= poll_interval {
                    ctx.drain_watcher();
                    last_drain = Instant::now();
                }
                std::thread::sleep(sleep_slice);
                continue;
            }

            let wait_mode = PIPE_READMODE_BYTE | PIPE_WAIT;
            // SAFETY: `pipe.raw()` is connected; switch temporarily to blocking `PIPE_WAIT`
            // for synchronous pkt-line I/O.
            unsafe {
                SetNamedPipeHandleState(pipe.raw(), &wait_mode, std::ptr::null(), std::ptr::null());
            }

            let mut pipe_io = PipeIo(pipe.raw());
            let mut should_stop = false;
            if let Ok(req_payload) = read_pkt_message(&mut pipe_io) {
                let req = decode_request(&req_payload);
                let drained = matches!(req, FsMonitorRequest::Query { .. });
                let (resp, stop_now) = ctx.handle_request(req);
                if drained {
                    last_drain = Instant::now();
                }
                let wire = encode_response(&resp);
                let _ = pipe_io.write_all(&wire);
                let _ = pipe_io.flush();
                should_stop = stop_now;
            }

            // SAFETY: `pipe.raw()` is a valid server-side named pipe handle; disconnect client
            // and return to `PIPE_NOWAIT` before accepting the next connection.
            unsafe {
                DisconnectNamedPipe(pipe.raw());
            }
            let nowait_mode = PIPE_READMODE_BYTE | PIPE_NOWAIT;
            // SAFETY: `pipe.raw()` is a valid server-side named pipe handle.
            unsafe {
                SetNamedPipeHandleState(
                    pipe.raw(),
                    &nowait_mode,
                    std::ptr::null(),
                    std::ptr::null(),
                );
            }

            if should_stop {
                stop.store(true, Ordering::Release);
                break;
            }
        }

        // Release directory watch handles before closing the named pipe so callers observing
        // `NotRunning` can immediately remove worktrees on Windows.
        drop(ctx);
        drop(pipe);
        Ok(())
    }

    #[allow(unsafe_code)]
    pub(super) fn spawn_detached_no_inherit(
        exe: &Path,
        git_dir: &Path,
        work_tree: &Path,
    ) -> io::Result<OwnedHandle> {
        let exe_arg: Vec<u16> = exe.as_os_str().encode_wide().collect();
        let mut exe_wide = exe_arg.clone();
        exe_wide.push(0);

        let cwd_wide: Vec<u16> = work_tree
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();

        let argv: [Vec<u16>; 7] = [
            exe_arg,
            "--git-dir".encode_utf16().collect(),
            git_dir.as_os_str().encode_wide().collect(),
            "--work-tree".encode_utf16().collect(),
            work_tree.as_os_str().encode_wide().collect(),
            "fsmonitor--daemon".encode_utf16().collect(),
            "run".encode_utf16().collect(),
        ];
        let mut cmd_line = Vec::new();
        for (idx, arg) in argv.iter().enumerate() {
            if idx > 0 {
                cmd_line.push(b' ' as u16);
            }
            append_windows_quoted_arg_utf16(arg, &mut cmd_line);
        }
        cmd_line.push(0);

        let existing_env: Vec<(Vec<u16>, Vec<u16>)> = std::env::vars_os()
            .map(|(k, v)| (k.encode_wide().collect(), v.encode_wide().collect()))
            .collect();
        let key: Vec<u16> = "ARKS_PERSONALITY".encode_utf16().collect();
        let val: Vec<u16> = "arks".encode_utf16().collect();
        let env_block = build_windows_env_block_utf16(existing_env, &key, &val);

        let si = StartupInfoW {
            cb: std::mem::size_of::<StartupInfoW>() as u32,
            lp_reserved: std::ptr::null_mut(),
            lp_desktop: std::ptr::null_mut(),
            lp_title: std::ptr::null_mut(),
            dw_x: 0,
            dw_y: 0,
            dw_x_size: 0,
            dw_y_size: 0,
            dw_x_count_chars: 0,
            dw_y_count_chars: 0,
            dw_fill_attribute: 0,
            dw_flags: 0,
            w_show_window: 0,
            cb_reserved2: 0,
            lp_reserved2: std::ptr::null_mut(),
            h_std_input: std::ptr::null_mut(),
            h_std_output: std::ptr::null_mut(),
            h_std_error: std::ptr::null_mut(),
        };
        let mut pi = ProcessInformation {
            h_process: std::ptr::null_mut(),
            h_thread: std::ptr::null_mut(),
            dw_process_id: 0,
            dw_thread_id: 0,
        };

        // SAFETY: `exe_wide`, `cmd_line`, `cwd_wide`, and `env_block` are valid NUL-terminated
        // UTF-16 buffers kept alive across `CreateProcessW`. `b_inherit_handles = 0` ensures the
        // detached child inherits zero handles (avoiding parent stdout/stderr pipe hangs).
        let ok = unsafe {
            CreateProcessW(
                exe_wide.as_ptr(),
                cmd_line.as_mut_ptr(),
                std::ptr::null(),
                std::ptr::null(),
                0,
                DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_UNICODE_ENVIRONMENT,
                env_block.as_ptr().cast::<c_void>(),
                cwd_wide.as_ptr(),
                &si,
                &mut pi,
            )
        };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if !pi.h_thread.is_null() && pi.h_thread != INVALID_HANDLE_VALUE {
            // SAFETY: `pi.h_thread` was newly created by `CreateProcessW` and is owned here.
            unsafe {
                CloseHandle(pi.h_thread);
            }
        }
        Ok(OwnedHandle(pi.h_process))
    }

    #[allow(unsafe_code)]
    pub(super) fn try_process_exit_code(handle: &OwnedHandle) -> io::Result<Option<i32>> {
        let mut code: u32 = 0;
        // SAFETY: `handle.raw()` is a live process handle returned by `CreateProcessW`.
        let ok = unsafe { GetExitCodeProcess(handle.raw(), &mut code) };
        if ok == 0 {
            return Err(io::Error::last_os_error());
        }
        if code == STILL_ACTIVE {
            Ok(None)
        } else {
            Ok(Some(code as i32))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    #[test]
    fn windows_command_line_quoting_and_env_block_preserve_escaping_and_overrides() {
        let mut quoted = Vec::new();
        let arg1: Vec<u16> = r"C:\Workspaces\My Repo\.git\".encode_utf16().collect();
        append_windows_quoted_arg_utf16(&arg1, &mut quoted);
        assert_eq!(
            String::from_utf16(&quoted).unwrap(),
            r#""C:\Workspaces\My Repo\.git\\""#
        );

        let mut plain = Vec::new();
        let arg2: Vec<u16> = "fsmonitor--daemon".encode_utf16().collect();
        append_windows_quoted_arg_utf16(&arg2, &mut plain);
        assert_eq!(String::from_utf16(&plain).unwrap(), "fsmonitor--daemon");

        let mut with_quote = Vec::new();
        let arg3: Vec<u16> = r#"a\"b"#.encode_utf16().collect();
        append_windows_quoted_arg_utf16(&arg3, &mut with_quote);
        assert_eq!(String::from_utf16(&with_quote).unwrap(), r#""a\\\"b""#);

        let env = vec![
            (
                "arks_personality".encode_utf16().collect(),
                "git".encode_utf16().collect(),
            ),
            (
                "PATH".encode_utf16().collect(),
                "C:\\bin".encode_utf16().collect(),
            ),
        ];
        let block = build_windows_env_block_utf16(
            env,
            &"ARKS_PERSONALITY".encode_utf16().collect::<Vec<_>>(),
            &"arks".encode_utf16().collect::<Vec<_>>(),
        );
        assert!(block.ends_with(&[0, 0]));
        let entries: Vec<String> = block[..block.len() - 2]
            .split(|&c| c == 0)
            .map(|slice| String::from_utf16(slice).unwrap())
            .collect();
        assert_eq!(entries, vec!["ARKS_PERSONALITY=arks", "PATH=C:\\bin"]);
    }

    #[test]
    fn pkt_line_framing_round_trips_small_empty_and_multichunk_payloads() {
        // Empty data pkt-line is `0004`.
        let empty = encode_pkt_line(b"");
        assert_eq!(empty, b"0004");
        assert_eq!(decode_pkt_lines(&empty).unwrap(), vec![Vec::<u8>::new()]);

        // Small payload + flush.
        let mut framed = encode_pkt_line(b"builtin:42:7");
        framed.extend_from_slice(PKT_FLUSH);
        assert_eq!(
            decode_pkt_lines(&framed).unwrap(),
            vec![b"builtin:42:7".to_vec()]
        );

        // Multi-chunk payload exceeding MAX_PKT_DATA (65,516 bytes).
        let huge: Vec<u8> = (0..(MAX_PKT_DATA + 512)).map(|i| (i % 251) as u8).collect();
        let mut wire = encode_pkt_line(&huge);
        wire.extend_from_slice(PKT_FLUSH);
        let chunks = decode_pkt_lines(&wire).unwrap();
        assert_eq!(chunks.len(), 2);
        let mut reassembled = Vec::new();
        for c in chunks {
            reassembled.extend_from_slice(&c);
        }
        assert_eq!(reassembled, huge);

        // Malformed inputs fail closed with VfsError::Protocol.
        assert!(decode_pkt_lines(b"00").is_err());
        assert!(decode_pkt_lines(b"zzzz").is_err());
        assert!(decode_pkt_lines(b"0003").is_err());
        assert!(decode_pkt_lines(b"000aabc").is_err());
    }

    #[test]
    fn request_and_response_wire_codecs_round_trip() {
        // Query, Health, Quit.
        for req in [
            FsMonitorRequest::Query {
                token: "builtin:100:5".into(),
            },
            FsMonitorRequest::Query {
                token: String::new(),
            },
            FsMonitorRequest::Health,
            FsMonitorRequest::Quit,
        ] {
            let wire = encode_request(&req);
            let lines = decode_pkt_lines(&wire).unwrap();
            let mut body = Vec::new();
            for line in lines {
                body.extend_from_slice(&line);
            }
            assert_eq!(decode_request(&body), req);
        }

        // Normal response with dirty paths.
        let resp = FsMonitorResponse {
            token: "builtin:99:3".into(),
            dirty_paths: vec!["README.md".into(), "src/".into()],
            trivial_full_rescan: false,
        };
        let raw_payload = encode_response_payload(&resp);
        assert_eq!(raw_payload, b"builtin:99:3\0README.md\0src/\0");
        let wire = encode_response(&resp);
        assert_eq!(decode_response(&wire).unwrap(), resp);

        // Trivial full-rescan response encodes `<token>\0/\0`.
        let full = FsMonitorResponse {
            token: "builtin:99:4".into(),
            dirty_paths: Vec::new(),
            trivial_full_rescan: true,
        };
        assert_eq!(encode_response_payload(&full), b"builtin:99:4\0/\0");
        assert_eq!(decode_response(&encode_response(&full)).unwrap(), full);
    }

    #[test]
    fn endpoint_hashing_respects_unix_sun_path_limit_and_windows_pipe_format() {
        let short = Path::new("/tmp/r/.git");
        assert_eq!(
            unix_socket_path_for_dir(short, Path::new("/tmp")),
            PathBuf::from("/tmp/r/.git/fsmonitor--daemon.ipc")
        );

        let long_path = PathBuf::from(format!("/{}", "very_long_segment/".repeat(8))).join(".git");
        let hashed = unix_socket_path_for_dir(&long_path, Path::new("/tmp"));
        let hashed_str = hashed.to_string_lossy();
        assert!(hashed_str.len() < UNIX_SUN_PATH_SAFE_LIMIT);
        let expected_user_dir = format!("arks-{}", unix_euid());
        let hashed_norm = hashed_str.replace('\\', "/");
        assert!(
            hashed_norm.contains(&format!("{expected_user_dir}/arks-fsm-")),
            "expected per-user runtime dir `{expected_user_dir}/arks-fsm-` in `{hashed_norm}`"
        );
        assert!(hashed_str.ends_with(".ipc"));

        // Windows pipe name is deterministic and case/slash-normalized.
        let p1 = windows_pipe_name_for_key(r"\\?\C:\Workspaces\Repo\.git");
        let p2 = windows_pipe_name_for_key("c:/workspaces/repo/.git");
        assert_eq!(p1, p2);
        assert!(p1.starts_with(r"\\.\pipe\arks-fsmonitor-"));
        assert_eq!(p1.len(), r"\\.\pipe\arks-fsmonitor-".len() + 32);
    }

    #[test]
    fn state_journal_handles_incremental_stale_unknown_and_overflow_tokens() {
        let mut state = FsMonitorState::with_epoch_and_capacity(777, 2);
        let t0 = state.current_token();
        assert_eq!(t0, "builtin:777:0");

        // Empty or unknown token forces trivial full rescan.
        let init = state.query_since("");
        assert!(init.trivial_full_rescan);
        assert_eq!(init.token, t0);

        let wrong_epoch = state.query_since("builtin:999:0");
        assert!(wrong_epoch.trivial_full_rescan);

        let future_seq = state.query_since("builtin:777:5");
        assert!(future_seq.trivial_full_rescan);

        // Idle query with current token returns empty delta without full rescan.
        let idle = state.query_since(&t0);
        assert!(!idle.trivial_full_rescan);
        assert!(idle.dirty_paths.is_empty());

        // Record event 1 (`src`) and event 2 (`tests`).
        state.record_drain(&WatcherDrainResult {
            dirty_dirs: vec!["src".into()],
            overflow_full_rescan: false,
        });
        let t1 = state.current_token();
        assert_eq!(t1, "builtin:777:1");

        state.record_drain(&WatcherDrainResult {
            dirty_dirs: vec!["tests".into()],
            overflow_full_rescan: false,
        });
        let t2 = state.current_token();
        assert_eq!(t2, "builtin:777:2");

        let from_t0 = state.query_since(&t0);
        assert!(!from_t0.trivial_full_rescan);
        assert_eq!(from_t0.dirty_paths, vec!["src/", "tests/"]);
        assert_eq!(from_t0.token, t2);

        // Event 3 evicts event 1 (capacity = 2): `t0` is now stale, `t1` is still valid!
        state.record_drain(&WatcherDrainResult {
            dirty_dirs: vec!["docs".into()],
            overflow_full_rescan: false,
        });
        let t3 = state.current_token();

        let stale = state.query_since(&t0);
        assert!(stale.trivial_full_rescan);
        assert_eq!(stale.token, t3);

        let valid = state.query_since(&t1);
        assert!(!valid.trivial_full_rescan);
        assert_eq!(valid.dirty_paths, vec!["docs/", "tests/"]);

        // Event 4 is an overflow: clients at `t3` must full-rescan, while a client
        // querying from `t4` after event 5 gets only event 5 incrementally.
        state.record_drain(&WatcherDrainResult {
            dirty_dirs: Vec::new(),
            overflow_full_rescan: true,
        });
        let t4 = state.current_token();
        assert!(state.query_since(&t3).trivial_full_rescan);

        state.record_drain(&WatcherDrainResult {
            dirty_dirs: vec!["crates".into()],
            overflow_full_rescan: false,
        });
        let post_overflow = state.query_since(&t4);
        assert!(!post_overflow.trivial_full_rescan);
        assert_eq!(post_overflow.dirty_paths, vec!["crates/"]);
    }

    #[test]
    fn live_daemon_round_trip_status_mutation_query_and_stop() {
        let dir = tempfile::tempdir().unwrap();
        let wt = dir.path().join("repo");
        let git_dir = wt.join(".git");
        fs::create_dir_all(wt.join("src")).unwrap();
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(wt.join("src/lib.rs"), b"pub fn a() {}\n").unwrap();
        fs::write(wt.join("README.md"), b"initial\n").unwrap();

        assert!(matches!(
            probe_fsmonitor_status(&git_dir),
            FsMonitorStatus::NotRunning { .. }
        ));

        let stop = Arc::new(AtomicBool::new(false));
        let (tx, rx) = mpsc::channel();
        let cfg = FsMonitorDaemonConfig {
            git_dir: git_dir.clone(),
            work_tree: wt.clone(),
            poll_interval_ms: 25,
        };
        let stop_bg = Arc::clone(&stop);
        let handle = std::thread::spawn(move || run_fsmonitor_daemon(cfg, stop_bg, Some(tx)));

        rx.recv_timeout(Duration::from_secs(5)).unwrap().unwrap();

        // Status probe must report Running and diagnostic state file must exist.
        let status = probe_fsmonitor_status(&git_dir);
        assert!(matches!(status, FsMonitorStatus::Running { .. }));
        assert!(state_file_path(&git_dir).is_file());

        // Initial query with empty token returns trivial full rescan and a valid token.
        let q0 = query_fsmonitor_daemon(&git_dir, "").unwrap();
        assert!(q0.trivial_full_rescan);
        assert!(q0.token.starts_with(FSMONITOR_TOKEN_PREFIX));

        // Idle query with current token returns empty delta.
        let q_idle = query_fsmonitor_daemon(&git_dir, &q0.token).unwrap();
        assert!(!q_idle.trivial_full_rescan);
        assert!(q_idle.dirty_paths.is_empty());

        let wait_for_dirty = |since_token: &str, expected: &str| -> FsMonitorResponse {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut last = FsMonitorResponse {
                token: since_token.to_string(),
                dirty_paths: Vec::new(),
                trivial_full_rescan: false,
            };
            while Instant::now() < deadline {
                let resp = query_fsmonitor_daemon(&git_dir, since_token).unwrap();
                if resp.trivial_full_rescan || resp.dirty_paths.iter().any(|p| p == expected) {
                    return resp;
                }
                last = resp;
                std::thread::sleep(Duration::from_millis(20));
            }
            last
        };

        // Mutate a file inside `src/` and verify incremental dirty path reporting.
        fs::write(wt.join("src/new_file.rs"), b"pub fn b() {}\n").unwrap();
        let q1 = wait_for_dirty(&q0.token, "src/");
        assert!(!q1.trivial_full_rescan);
        assert!(
            q1.dirty_paths.iter().any(|p| p == "src/"),
            "expected src/ in dirty_paths, got {:?}",
            q1.dirty_paths
        );

        // Mutate a file at worktree root and verify exact root file reporting.
        fs::write(wt.join("root_added.txt"), b"hello root\n").unwrap();
        let q2 = wait_for_dirty(&q1.token, "root_added.txt");
        assert!(!q2.trivial_full_rescan);
        assert!(
            q2.dirty_paths.iter().any(|p| p == "root_added.txt"),
            "expected root_added.txt in dirty_paths, got {:?}",
            q2.dirty_paths
        );

        // Stop daemon via IPC and confirm clean shutdown & idempotent second stop.
        assert!(stop_fsmonitor_daemon(&git_dir).unwrap());
        handle.join().unwrap().unwrap();

        assert!(matches!(
            probe_fsmonitor_status(&git_dir),
            FsMonitorStatus::NotRunning { .. }
        ));
        assert!(!state_file_path(&git_dir).exists());
        assert!(!stop_fsmonitor_daemon(&git_dir).unwrap());
    }
}
