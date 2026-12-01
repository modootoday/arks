//! Clean-room pure-Rust Zero-Install Loopback NFSv3 + MOUNT v3 server (`arks v2.0`, Gate G64).
//!
//! Serves RFC 5531 ONC-RPC v2 (TCP record-marked, XDR big-endian per RFC 4506) carrying BOTH
//! `MOUNT` v3 (`100005`) and `NFS` v3 (`100003`) over a single `127.0.0.1:0` loopback socket
//! directly backed by [`VirtualTreeFs`].
//!
//! Requires zero kernel extensions, zero Apple Team-ID signing, zero portmapper (`rpcbind`),
//! and zero `unsafe`. macOS hosts can mount directly via:
//! `mount_nfs -o nolocks,vers=3,tcp,port=<p>,mountport=<p> 127.0.0.1:/arks <mountpoint>`.

use crate::error::VfsError;
use crate::projection::{MAX_VFS_FILE_BYTES, ROOT_INODE, VfsNodeAttr, VfsNodeKind, VirtualTreeFs};
use arks_oid::Oid;
use arks_repo::Repository;
use std::io::{self, Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

/// Maximum ONC-RPC TCP record payload accepted or emitted (4 MiB).
pub const MAX_RPC_RECORD_BYTES: usize = 4 * 1024 * 1024;
/// Maximum bytes returned by a single `NFSPROC3_READ` reply (1 MiB).
pub const MAX_NFS_IO_BYTES: usize = 1024 * 1024;

/// Default NFSv3 export path advertised by `MOUNTPROC3_EXPORT` and accepted by `MOUNTPROC3_MNT`.
pub const DEFAULT_EXPORT_PATH: &str = "/arks";

// RFC 5531 ONC-RPC v2 framing and protocol constants.
const RM_LAST_FRAGMENT: u32 = 0x8000_0000;
const RM_LEN_MASK: u32 = 0x7FFF_FFFF;

pub const RPC_VERSION: u32 = 2;
pub const RPC_MSG_CALL: u32 = 0;
pub const RPC_MSG_REPLY: u32 = 1;
pub const RPC_REPLY_ACCEPTED: u32 = 0;
pub const RPC_REPLY_DENIED: u32 = 1;
pub const RPC_ACCEPT_SUCCESS: u32 = 0;
pub const RPC_ACCEPT_PROG_UNAVAIL: u32 = 1;
pub const RPC_ACCEPT_PROG_MISMATCH: u32 = 2;
pub const RPC_ACCEPT_PROC_UNAVAIL: u32 = 3;
pub const RPC_ACCEPT_GARBAGE_ARGS: u32 = 4;
pub const RPC_REJECT_RPC_MISMATCH: u32 = 0;

pub const AUTH_NONE: u32 = 0;
pub const AUTH_SYS: u32 = 1;

// RFC 1813 Appendix I — MOUNT v3 program and procedures.
pub const MOUNT_PROGRAM: u32 = 100_005;
pub const MOUNT_VERSION: u32 = 3;
pub const MOUNTPROC3_NULL: u32 = 0;
pub const MOUNTPROC3_MNT: u32 = 1;
pub const MOUNTPROC3_DUMP: u32 = 2;
pub const MOUNTPROC3_UMNT: u32 = 3;
pub const MOUNTPROC3_UMNTALL: u32 = 4;
pub const MOUNTPROC3_EXPORT: u32 = 5;

pub const MNT3_OK: u32 = 0;
pub const MNT3ERR_NOENT: u32 = 2;
pub const MNT3ERR_ACCES: u32 = 13;
pub const MNT3ERR_INVAL: u32 = 22;

// RFC 1813 — NFS v3 program and procedures.
pub const NFS_PROGRAM: u32 = 100_003;
pub const NFS_VERSION: u32 = 3;
pub const NFSPROC3_NULL: u32 = 0;
pub const NFSPROC3_GETATTR: u32 = 1;
pub const NFSPROC3_SETATTR: u32 = 2;
pub const NFSPROC3_LOOKUP: u32 = 3;
pub const NFSPROC3_ACCESS: u32 = 4;
pub const NFSPROC3_READLINK: u32 = 5;
pub const NFSPROC3_READ: u32 = 6;
pub const NFSPROC3_WRITE: u32 = 7;
pub const NFSPROC3_CREATE: u32 = 8;
pub const NFSPROC3_MKDIR: u32 = 9;
pub const NFSPROC3_SYMLINK: u32 = 10;
pub const NFSPROC3_REMOVE: u32 = 12;
pub const NFSPROC3_RMDIR: u32 = 13;
pub const NFSPROC3_RENAME: u32 = 14;
pub const NFSPROC3_READDIR: u32 = 16;
pub const NFSPROC3_READDIRPLUS: u32 = 17;
pub const NFSPROC3_FSSTAT: u32 = 18;
pub const NFSPROC3_FSINFO: u32 = 19;
pub const NFSPROC3_PATHCONF: u32 = 20;
pub const NFSPROC3_COMMIT: u32 = 21;

// RFC 1813 §2.6 — NFSv3 status codes (`nfsstat3`).
pub const NFS3_OK: u32 = 0;
pub const NFS3ERR_PERM: u32 = 1;
pub const NFS3ERR_NOENT: u32 = 2;
pub const NFS3ERR_IO: u32 = 5;
pub const NFS3ERR_ACCES: u32 = 13;
pub const NFS3ERR_EXIST: u32 = 17;
pub const NFS3ERR_NOTDIR: u32 = 20;
pub const NFS3ERR_ISDIR: u32 = 21;
pub const NFS3ERR_INVAL: u32 = 22;
pub const NFS3ERR_NOTEMPTY: u32 = 66;
pub const NFS3ERR_STALE: u32 = 70;
pub const NFS3ERR_NOTSUPP: u32 = 10_004;

// RFC 1813 §2.5 — NFSv3 file types (`ftype3`).
pub const NF3REG: u32 = 1;
pub const NF3DIR: u32 = 2;
pub const NF3LNK: u32 = 5;

// RFC 1813 §3.3.4 — `ACCESS3` permission bitmask.
pub const ACCESS3_READ: u32 = 0x0001;
pub const ACCESS3_LOOKUP: u32 = 0x0002;
pub const ACCESS3_MODIFY: u32 = 0x0004;
pub const ACCESS3_EXTEND: u32 = 0x0008;
pub const ACCESS3_DELETE: u32 = 0x0010;
pub const ACCESS3_EXECUTE: u32 = 0x0020;

// RFC 1813 §3.3.7 — `stable_how` constants.
pub const UNSTABLE: u32 = 0;
pub const DATA_SYNC: u32 = 1;
pub const FILE_SYNC: u32 = 2;

// RFC 1813 §3.3.8 — `createmode3` constants.
pub const CREATE_UNCHECKED: u32 = 0;
pub const CREATE_GUARDED: u32 = 1;
pub const CREATE_EXCLUSIVE: u32 = 2;

// RFC 1813 §3.3.19 — `FSINFO` capability bits.
pub const FSF3_SYMLINK: u32 = 0x0002;
pub const FSF3_HOMOGENEOUS: u32 = 0x0008;
pub const FSF3_CANSETTIME: u32 = 0x0010;

/// Deterministic 8-byte write/commit verifier (`writeverf3`).
pub const NFS3_WRITE_VERIFIER: [u8; 8] = *b"ARKSNFS3";
/// Deterministic 8-byte directory cookie verifier (`cookieverf3`).
pub const NFS3_COOKIE_VERIFIER: [u8; 8] = *b"ARKSDVR3";

const DEFAULT_NFS_TIME_SECS: u32 = 1_700_000_000;
const FILEHANDLE_LEN: usize = 8;

/// Big-endian XDR encoder (RFC 4506) with automatic 4-byte padding.
#[derive(Debug, Default, Clone)]
pub struct XdrEncoder {
    buf: Vec<u8>,
}

impl XdrEncoder {
    pub fn new() -> Self {
        Self { buf: Vec::new() }
    }

    pub fn with_capacity(cap: usize) -> Self {
        Self {
            buf: Vec::with_capacity(cap),
        }
    }

    pub fn len(&self) -> usize {
        self.buf.len()
    }

    pub fn is_empty(&self) -> bool {
        self.buf.is_empty()
    }

    pub fn into_bytes(self) -> Vec<u8> {
        self.buf
    }

    pub fn push_u32(&mut self, v: u32) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn push_u64(&mut self, v: u64) {
        self.buf.extend_from_slice(&v.to_be_bytes());
    }

    pub fn push_bool(&mut self, v: bool) {
        self.push_u32(u32::from(v));
    }

    pub fn push_fixed_opaque(&mut self, bytes: &[u8]) {
        self.buf.extend_from_slice(bytes);
        let pad = xdr_pad_len(bytes.len());
        self.buf.resize(self.buf.len() + pad, 0);
    }

    pub fn push_opaque(&mut self, bytes: &[u8]) {
        let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
        let slice = &bytes[..len as usize];
        self.push_u32(len);
        self.push_fixed_opaque(slice);
    }

    pub fn push_string(&mut self, s: &str) {
        self.push_opaque(s.as_bytes());
    }

    pub fn push_fh(&mut self, ino: u64) {
        self.push_opaque(&ino.to_be_bytes());
    }
}

/// Big-endian XDR decoder (RFC 4506) with bounds checking and 4-byte padding skips.
#[derive(Debug, Clone)]
pub struct XdrDecoder<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> XdrDecoder<'a> {
    pub fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    pub fn remaining(&self) -> usize {
        self.buf.len().saturating_sub(self.pos)
    }

    pub fn read_u32(&mut self) -> Result<u32, VfsError> {
        let end = self
            .pos
            .checked_add(4)
            .ok_or_else(|| VfsError::Protocol("xdr u32 offset overflow".into()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| VfsError::Protocol("truncated xdr u32".into()))?;
        self.pos = end;
        Ok(u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]]))
    }

    pub fn read_u64(&mut self) -> Result<u64, VfsError> {
        let end = self
            .pos
            .checked_add(8)
            .ok_or_else(|| VfsError::Protocol("xdr u64 offset overflow".into()))?;
        let slice = self
            .buf
            .get(self.pos..end)
            .ok_or_else(|| VfsError::Protocol("truncated xdr u64".into()))?;
        self.pos = end;
        Ok(u64::from_be_bytes([
            slice[0], slice[1], slice[2], slice[3], slice[4], slice[5], slice[6], slice[7],
        ]))
    }

    pub fn read_bool(&mut self) -> Result<bool, VfsError> {
        match self.read_u32()? {
            0 => Ok(false),
            1 => Ok(true),
            other => Err(VfsError::Protocol(format!(
                "invalid xdr bool value {other}"
            ))),
        }
    }

    pub fn read_fixed_opaque(&mut self, len: usize) -> Result<&'a [u8], VfsError> {
        let data_end = self
            .pos
            .checked_add(len)
            .ok_or_else(|| VfsError::Protocol("xdr opaque length overflow".into()))?;
        let pad = xdr_pad_len(len);
        let padded_end = data_end
            .checked_add(pad)
            .ok_or_else(|| VfsError::Protocol("xdr opaque pad overflow".into()))?;
        if padded_end > self.buf.len() {
            return Err(VfsError::Protocol("truncated xdr fixed opaque".into()));
        }
        let slice = &self.buf[self.pos..data_end];
        self.pos = padded_end;
        Ok(slice)
    }

    pub fn read_opaque(&mut self) -> Result<&'a [u8], VfsError> {
        let len = self.read_u32()? as usize;
        if len > MAX_RPC_RECORD_BYTES {
            return Err(VfsError::Protocol(format!(
                "xdr opaque length {len} exceeds {MAX_RPC_RECORD_BYTES}"
            )));
        }
        self.read_fixed_opaque(len)
    }

    pub fn read_string(&mut self) -> Result<String, VfsError> {
        let bytes = self.read_opaque()?;
        std::str::from_utf8(bytes)
            .map(ToOwned::to_owned)
            .map_err(|_| VfsError::Protocol("non-utf8 xdr string".into()))
    }

    pub fn read_fh(&mut self) -> Result<Option<u64>, VfsError> {
        let bytes = self.read_opaque()?;
        if bytes.len() != FILEHANDLE_LEN {
            return Ok(None);
        }
        Ok(Some(u64::from_be_bytes([
            bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7],
        ])))
    }

    fn skip_opaque_auth(&mut self) -> Result<u32, VfsError> {
        let flavor = self.read_u32()?;
        let _body = self.read_opaque()?;
        Ok(flavor)
    }
}

fn xdr_pad_len(len: usize) -> usize {
    (4 - (len & 3)) & 3
}

/// Maximum number of ONC-RPC TCP fragments allowed in a single record (prevents 0-byte spin DoS).
const MAX_RPC_FRAGMENTS_PER_RECORD: usize = 256;

/// Read one RFC 5531 TCP record-marked ONC-RPC message (supporting multi-fragment assembly).
///
/// Returns `Ok(None)` on clean EOF before the first fragment header.
pub fn read_rpc_record<R: Read>(reader: &mut R) -> Result<Option<Vec<u8>>, VfsError> {
    read_rpc_record_inner(reader, None)
}

fn read_exact_resumable<R: Read>(
    reader: &mut R,
    buf: &mut [u8],
    allow_idle_first_byte: bool,
    stop: Option<&AtomicBool>,
) -> Result<Option<()>, VfsError> {
    let mut filled = 0usize;
    let deadline = std::time::Instant::now() + Duration::from_secs(5);
    while filled < buf.len() {
        match reader.read(&mut buf[filled..]) {
            Ok(0) => {
                if filled == 0 && allow_idle_first_byte {
                    return Ok(None);
                }
                return Err(VfsError::Io(io::Error::new(
                    io::ErrorKind::UnexpectedEof,
                    "truncated ONC-RPC TCP record",
                )));
            }
            Ok(n) => filled += n,
            Err(err) if err.kind() == io::ErrorKind::Interrupted => continue,
            Err(err)
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut
                ) =>
            {
                if filled == 0 && allow_idle_first_byte {
                    return Err(VfsError::Io(err));
                }
                if stop.is_some_and(|s| s.load(Ordering::Acquire))
                    || std::time::Instant::now() >= deadline
                {
                    return Err(VfsError::Io(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "timed out mid-frame reading ONC-RPC TCP record",
                    )));
                }
            }
            Err(err) => return Err(VfsError::Io(err)),
        }
    }
    Ok(Some(()))
}

fn read_rpc_record_inner<R: Read>(
    reader: &mut R,
    stop: Option<&AtomicBool>,
) -> Result<Option<Vec<u8>>, VfsError> {
    let mut message = Vec::new();
    let mut first = true;
    let mut fragments = 0usize;

    loop {
        fragments += 1;
        if fragments > MAX_RPC_FRAGMENTS_PER_RECORD {
            return Err(VfsError::Protocol(format!(
                "rpc record exceeded max fragment count {MAX_RPC_FRAGMENTS_PER_RECORD}"
            )));
        }
        let mut hdr = [0u8; 4];
        if read_exact_resumable(reader, &mut hdr, first, stop)?.is_none() {
            return Ok(None);
        }
        first = false;

        let word = u32::from_be_bytes(hdr);
        let is_last = (word & RM_LAST_FRAGMENT) != 0;
        let frag_len = (word & RM_LEN_MASK) as usize;

        let next_total = message
            .len()
            .checked_add(frag_len)
            .ok_or_else(|| VfsError::Protocol("rpc record fragment length overflow".into()))?;
        if next_total > MAX_RPC_RECORD_BYTES {
            return Err(VfsError::Protocol(format!(
                "rpc record size {next_total} exceeds cap {MAX_RPC_RECORD_BYTES}"
            )));
        }

        let start = message.len();
        message.resize(next_total, 0);
        if frag_len > 0 {
            let _ = read_exact_resumable(reader, &mut message[start..next_total], false, stop)?;
        }
        if is_last {
            return Ok(Some(message));
        }
    }
}

/// Write one RFC 5531 TCP record-marked ONC-RPC message (`0x8000_0000 | len`).
pub fn write_rpc_record<W: Write>(writer: &mut W, payload: &[u8]) -> Result<(), VfsError> {
    if payload.len() > MAX_RPC_RECORD_BYTES {
        return Err(VfsError::Protocol(format!(
            "rpc reply size {} exceeds cap {MAX_RPC_RECORD_BYTES}",
            payload.len()
        )));
    }
    let len_u32 = u32::try_from(payload.len())
        .map_err(|_| VfsError::Protocol("rpc reply length exceeds u32".into()))?;
    let header = RM_LAST_FRAGMENT | (len_u32 & RM_LEN_MASK);
    writer.write_all(&header.to_be_bytes())?;
    writer.write_all(payload)?;
    writer.flush()?;
    Ok(())
}

/// Return the zero-install macOS `mount_nfs` CLI arguments for a loopback server address.
pub fn macos_mount_nfs_args(addr: SocketAddr, mountpoint: &Path) -> Vec<String> {
    let port = addr.port();
    vec![
        "-o".to_string(),
        format!("nolocks,vers=3,tcp,port={port},mountport={port}"),
        format!("{}:{DEFAULT_EXPORT_PATH}", addr.ip()),
        mountpoint.display().to_string(),
    ]
}

/// Deterministic in-memory ONC-RPC v2 dispatcher handling `MOUNT` v3 and `NFS` v3 calls
/// against a [`VirtualTreeFs`] instance.
pub fn dispatch_rpc_call(
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    mounts: &mut Vec<String>,
    call_msg: &[u8],
) -> Result<Vec<u8>, VfsError> {
    let mut dec = XdrDecoder::new(call_msg);
    let xid = dec.read_u32()?;
    let mtype = dec.read_u32()?;
    if mtype != RPC_MSG_CALL {
        return Err(VfsError::Protocol(format!(
            "expected RPC CALL (0), got message type {mtype}"
        )));
    }
    let rpcvers = dec.read_u32()?;
    if rpcvers != RPC_VERSION {
        return Ok(encode_rpc_version_mismatch(xid));
    }

    let prog = dec.read_u32()?;
    let vers = dec.read_u32()?;
    let proc_num = dec.read_u32()?;
    let _cred_flavor = dec.skip_opaque_auth()?;
    let _verf_flavor = dec.skip_opaque_auth()?;

    match prog {
        MOUNT_PROGRAM => {
            if vers != MOUNT_VERSION {
                return Ok(encode_rpc_prog_mismatch(xid, MOUNT_VERSION, MOUNT_VERSION));
            }
            dispatch_mount_v3(xid, proc_num, mounts, &mut dec)
        }
        NFS_PROGRAM => {
            if vers != NFS_VERSION {
                return Ok(encode_rpc_prog_mismatch(xid, NFS_VERSION, NFS_VERSION));
            }
            dispatch_nfs_v3(xid, proc_num, fs, repo, &mut dec)
        }
        _ => Ok(encode_rpc_accept_error(xid, RPC_ACCEPT_PROG_UNAVAIL)),
    }
}

fn encode_rpc_version_mismatch(xid: u32) -> Vec<u8> {
    let mut enc = XdrEncoder::with_capacity(24);
    enc.push_u32(xid);
    enc.push_u32(RPC_MSG_REPLY);
    enc.push_u32(RPC_REPLY_DENIED);
    enc.push_u32(RPC_REJECT_RPC_MISMATCH);
    enc.push_u32(RPC_VERSION);
    enc.push_u32(RPC_VERSION);
    enc.into_bytes()
}

fn encode_rpc_prog_mismatch(xid: u32, low: u32, high: u32) -> Vec<u8> {
    let mut enc = XdrEncoder::with_capacity(32);
    push_accepted_reply_header(&mut enc, xid, RPC_ACCEPT_PROG_MISMATCH);
    enc.push_u32(low);
    enc.push_u32(high);
    enc.into_bytes()
}

fn encode_rpc_accept_error(xid: u32, accept_stat: u32) -> Vec<u8> {
    let mut enc = XdrEncoder::with_capacity(24);
    push_accepted_reply_header(&mut enc, xid, accept_stat);
    enc.into_bytes()
}

fn push_accepted_reply_header(enc: &mut XdrEncoder, xid: u32, accept_stat: u32) {
    enc.push_u32(xid);
    enc.push_u32(RPC_MSG_REPLY);
    enc.push_u32(RPC_REPLY_ACCEPTED);
    // `verf` = AUTH_NONE with 0-length opaque body.
    enc.push_u32(AUTH_NONE);
    enc.push_u32(0);
    enc.push_u32(accept_stat);
}

fn dispatch_mount_v3(
    xid: u32,
    proc_num: u32,
    mounts: &mut Vec<String>,
    dec: &mut XdrDecoder<'_>,
) -> Result<Vec<u8>, VfsError> {
    let mut enc = XdrEncoder::with_capacity(128);
    push_accepted_reply_header(&mut enc, xid, RPC_ACCEPT_SUCCESS);

    match proc_num {
        MOUNTPROC3_NULL => Ok(enc.into_bytes()),
        MOUNTPROC3_MNT => {
            let Ok(raw_path) = dec.read_string() else {
                return Ok(encode_rpc_accept_error(xid, RPC_ACCEPT_GARBAGE_ARGS));
            };
            let trimmed = raw_path.trim_end_matches('/');
            let normalized = if trimmed.is_empty() { "/" } else { trimmed };
            if normalized == DEFAULT_EXPORT_PATH || normalized == "/" {
                let recorded = DEFAULT_EXPORT_PATH.to_string();
                if !mounts.iter().any(|m| m == &recorded) {
                    mounts.push(recorded);
                }
                enc.push_u32(MNT3_OK);
                enc.push_fh(ROOT_INODE);
                // Advertised auth flavors: AUTH_NONE (0) and AUTH_SYS (1).
                enc.push_u32(2);
                enc.push_u32(AUTH_NONE);
                enc.push_u32(AUTH_SYS);
            } else {
                enc.push_u32(MNT3ERR_NOENT);
            }
            Ok(enc.into_bytes())
        }
        MOUNTPROC3_DUMP => {
            for mount_path in mounts.iter() {
                enc.push_bool(true);
                enc.push_string("127.0.0.1");
                enc.push_string(mount_path);
            }
            enc.push_bool(false);
            Ok(enc.into_bytes())
        }
        MOUNTPROC3_UMNT => {
            let Ok(raw_path) = dec.read_string() else {
                return Ok(encode_rpc_accept_error(xid, RPC_ACCEPT_GARBAGE_ARGS));
            };
            let trimmed = raw_path.trim_end_matches('/');
            let target = if trimmed.is_empty() || trimmed == "/" {
                DEFAULT_EXPORT_PATH
            } else {
                trimmed
            };
            mounts.retain(|m| m != target && m != raw_path.as_str());
            Ok(enc.into_bytes())
        }
        MOUNTPROC3_UMNTALL => {
            mounts.clear();
            Ok(enc.into_bytes())
        }
        MOUNTPROC3_EXPORT => {
            // Single exported root `/arks` restricted to loopback `127.0.0.1`.
            enc.push_bool(true);
            enc.push_string(DEFAULT_EXPORT_PATH);
            enc.push_bool(true);
            enc.push_string("127.0.0.1");
            enc.push_bool(false); // end of groups
            enc.push_bool(false); // end of exports
            Ok(enc.into_bytes())
        }
        _ => Ok(encode_rpc_accept_error(xid, RPC_ACCEPT_PROC_UNAVAIL)),
    }
}

#[derive(Debug, Default)]
struct ParsedSattr3 {
    mode: Option<u32>,
    size: Option<u64>,
}

fn parse_sattr3(dec: &mut XdrDecoder<'_>) -> Result<ParsedSattr3, VfsError> {
    let mut out = ParsedSattr3::default();
    if dec.read_bool()? {
        out.mode = Some(dec.read_u32()?);
    }
    if dec.read_bool()? {
        let _uid = dec.read_u32()?;
    }
    if dec.read_bool()? {
        let _gid = dec.read_u32()?;
    }
    if dec.read_bool()? {
        out.size = Some(dec.read_u64()?);
    }
    let set_atime = dec.read_u32()?;
    if set_atime == 2 {
        let _secs = dec.read_u32()?;
        let _nsecs = dec.read_u32()?;
    } else if set_atime > 2 {
        return Err(VfsError::Protocol(format!("invalid set_atime {set_atime}")));
    }
    let set_mtime = dec.read_u32()?;
    if set_mtime == 2 {
        let _secs = dec.read_u32()?;
        let _nsecs = dec.read_u32()?;
    } else if set_mtime > 2 {
        return Err(VfsError::Protocol(format!("invalid set_mtime {set_mtime}")));
    }
    Ok(out)
}

fn parse_diropargs3(dec: &mut XdrDecoder<'_>) -> Result<(Option<u64>, String), VfsError> {
    let dir_ino = dec.read_fh()?;
    let name = dec.read_string()?;
    Ok((dir_ino, name))
}

fn push_fattr3(enc: &mut XdrEncoder, attr: &VfsNodeAttr) {
    let ftype = match attr.kind {
        VfsNodeKind::RegularFile => NF3REG,
        VfsNodeKind::Directory => NF3DIR,
        VfsNodeKind::Symlink => NF3LNK,
    };
    let nlink = if attr.kind == VfsNodeKind::Directory {
        2u32
    } else {
        1u32
    };
    let used = attr.size.div_ceil(4096).saturating_mul(4096);
    enc.push_u32(ftype);
    enc.push_u32(attr.mode & 0o7777);
    enc.push_u32(nlink);
    enc.push_u32(0); // uid
    enc.push_u32(0); // gid
    enc.push_u64(attr.size);
    enc.push_u64(used);
    enc.push_u32(0); // rdev specdata1
    enc.push_u32(0); // rdev specdata2
    enc.push_u64(1); // fsid
    enc.push_u64(attr.ino); // fileid
    // atime, mtime, ctime
    for _ in 0..3 {
        enc.push_u32(DEFAULT_NFS_TIME_SECS);
        enc.push_u32(0);
    }
}

fn push_post_op_attr(enc: &mut XdrEncoder, attr: Option<&VfsNodeAttr>) {
    match attr {
        Some(a) => {
            enc.push_bool(true);
            push_fattr3(enc, a);
        }
        None => enc.push_bool(false),
    }
}

fn push_post_op_fh(enc: &mut XdrEncoder, ino: Option<u64>) {
    match ino {
        Some(id) => {
            enc.push_bool(true);
            enc.push_fh(id);
        }
        None => enc.push_bool(false),
    }
}

fn push_wcc_data(enc: &mut XdrEncoder, before: Option<&VfsNodeAttr>, after: Option<&VfsNodeAttr>) {
    match before {
        Some(b) => {
            enc.push_bool(true);
            enc.push_u64(b.size);
            enc.push_u32(DEFAULT_NFS_TIME_SECS);
            enc.push_u32(0);
            enc.push_u32(DEFAULT_NFS_TIME_SECS);
            enc.push_u32(0);
        }
        None => enc.push_bool(false),
    }
    push_post_op_attr(enc, after);
}

fn vfs_err_to_nfs3_status(err: &VfsError) -> u32 {
    match err {
        VfsError::NotFound(_) => NFS3ERR_NOENT,
        VfsError::AlreadyExists(_) => NFS3ERR_EXIST,
        VfsError::NotDirectory(_) => NFS3ERR_NOTDIR,
        VfsError::IsDirectory(_) => NFS3ERR_ISDIR,
        VfsError::DirectoryNotEmpty(_) => NFS3ERR_NOTEMPTY,
        VfsError::Unsupported(_) => NFS3ERR_NOTSUPP,
        VfsError::PermissionDenied(_) => NFS3ERR_ACCES,
        VfsError::InvalidArgument(_) => NFS3ERR_INVAL,
        VfsError::Protocol(_)
        | VfsError::Kinetic(_)
        | VfsError::Repo(_)
        | VfsError::Object(_)
        | VfsError::Oid(_)
        | VfsError::Io(_) => NFS3ERR_IO,
    }
}

fn resolve_parent_inode(fs: &mut VirtualTreeFs, repo: &Repository, dir_ino: u64) -> u64 {
    if dir_ino == ROOT_INODE {
        return ROOT_INODE;
    }
    let Some(path) = fs.path_for_inode(dir_ino).map(ToOwned::to_owned) else {
        return ROOT_INODE;
    };
    if path.is_empty() {
        return ROOT_INODE;
    }
    match path.rsplit_once('/') {
        Some((parent_rel, _)) => fs
            .getattr_path(repo, parent_rel)
            .map(|a| a.ino)
            .unwrap_or(ROOT_INODE),
        None => ROOT_INODE,
    }
}

fn push_create_like_reply(
    enc: &mut XdrEncoder,
    res: Result<VfsNodeAttr, VfsError>,
    dir_before: Option<&VfsNodeAttr>,
    dir_after: Option<&VfsNodeAttr>,
) {
    match res {
        Ok(attr) => {
            enc.push_u32(NFS3_OK);
            push_post_op_fh(enc, Some(attr.ino));
            push_post_op_attr(enc, Some(&attr));
            push_wcc_data(enc, dir_before, dir_after);
        }
        Err(err) => {
            enc.push_u32(vfs_err_to_nfs3_status(&err));
            push_wcc_data(enc, dir_before, dir_after);
        }
    }
}

fn push_stale_post_op_attr(enc: &mut XdrEncoder) {
    enc.push_u32(NFS3ERR_STALE);
    push_post_op_attr(enc, None);
}

fn push_stale_wcc(enc: &mut XdrEncoder) {
    enc.push_u32(NFS3ERR_STALE);
    push_wcc_data(enc, None, None);
}

fn encode_readdir_reply(
    enc: &mut XdrEncoder,
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    dir_ino: u64,
    cookie: u64,
    budget: usize,
    plus: bool,
) {
    let dir_attr = fs.getattr(repo, dir_ino).ok();
    match fs.readdir(repo, dir_ino) {
        Ok(entries) => {
            let parent_ino = resolve_parent_inode(fs, repo, dir_ino);
            let mut all: Vec<(u64, String)> = Vec::with_capacity(entries.len() + 2);
            all.push((dir_ino, ".".to_string()));
            all.push((parent_ino, "..".to_string()));
            for entry in entries {
                all.push((entry.ino, entry.name));
            }

            enc.push_u32(NFS3_OK);
            push_post_op_attr(enc, dir_attr.as_ref());
            enc.push_fixed_opaque(&NFS3_COOKIE_VERIFIER);

            let start_idx = usize::try_from(cookie).unwrap_or(all.len());
            let max_bytes = budget.min(MAX_NFS_IO_BYTES);
            let mut bytes_used = 112usize;
            let mut eof = true;

            for (idx, (ino, name)) in all.iter().enumerate().skip(start_idx) {
                let padded_name = name.len() + xdr_pad_len(name.len());
                let extra = if plus { 88 + 16 } else { 0 };
                let entry_cost = 4 + 8 + 4 + padded_name + 8 + extra;
                if idx > start_idx && bytes_used.saturating_add(entry_cost + 8) > max_bytes {
                    eof = false;
                    break;
                }
                enc.push_bool(true);
                enc.push_u64(*ino);
                enc.push_string(name);
                enc.push_u64((idx + 1) as u64);
                if plus {
                    let entry_attr = fs.getattr(repo, *ino).ok();
                    push_post_op_attr(enc, entry_attr.as_ref());
                    push_post_op_fh(enc, Some(*ino));
                }
                bytes_used = bytes_used.saturating_add(entry_cost);
            }
            enc.push_bool(false);
            enc.push_bool(eof);
        }
        Err(err) => {
            enc.push_u32(vfs_err_to_nfs3_status(&err));
            push_post_op_attr(enc, dir_attr.as_ref());
        }
    }
}

fn dispatch_nfs_v3(
    xid: u32,
    proc_num: u32,
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    dec: &mut XdrDecoder<'_>,
) -> Result<Vec<u8>, VfsError> {
    match dispatch_nfs_v3_inner(xid, proc_num, fs, repo, dec) {
        Ok(reply) => Ok(reply),
        Err(()) => Ok(encode_rpc_accept_error(xid, RPC_ACCEPT_GARBAGE_ARGS)),
    }
}

fn dispatch_nfs_v3_inner(
    xid: u32,
    proc_num: u32,
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    dec: &mut XdrDecoder<'_>,
) -> Result<Vec<u8>, ()> {
    let mut enc = XdrEncoder::with_capacity(256);
    push_accepted_reply_header(&mut enc, xid, RPC_ACCEPT_SUCCESS);

    match proc_num {
        NFSPROC3_NULL => Ok(enc.into_bytes()),

        NFSPROC3_GETATTR => {
            let Some(ino) = dec.read_fh().map_err(|_| ())? else {
                enc.push_u32(NFS3ERR_STALE);
                return Ok(enc.into_bytes());
            };
            match fs.getattr(repo, ino) {
                Ok(attr) => {
                    enc.push_u32(NFS3_OK);
                    push_fattr3(&mut enc, &attr);
                }
                Err(err) => enc.push_u32(vfs_err_to_nfs3_status(&err)),
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_SETATTR => {
            let fh = dec.read_fh().map_err(|_| ())?;
            let sattr = parse_sattr3(dec).map_err(|_| ())?;
            if dec.read_bool().map_err(|_| ())? {
                dec.read_u32().map_err(|_| ())?;
                dec.read_u32().map_err(|_| ())?;
            }
            let Some(ino) = fh else {
                push_stale_wcc(&mut enc);
                return Ok(enc.into_bytes());
            };
            let before = fs.getattr(repo, ino).ok();
            match fs.setattr(repo, ino, sattr.size, sattr.mode) {
                Ok(after) => {
                    enc.push_u32(NFS3_OK);
                    push_wcc_data(&mut enc, before.as_ref(), Some(&after));
                }
                Err(err) => {
                    let after = fs.getattr(repo, ino).ok();
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_wcc_data(&mut enc, before.as_ref(), after.as_ref());
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_LOOKUP => {
            let (dir_fh, name) = parse_diropargs3(dec).map_err(|_| ())?;
            let Some(dir_ino) = dir_fh else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            let dir_attr = fs.getattr(repo, dir_ino).ok();
            let lookup_res = if name == "." {
                fs.getattr(repo, dir_ino)
            } else if name == ".." {
                let parent_ino = resolve_parent_inode(fs, repo, dir_ino);
                fs.getattr(repo, parent_ino)
            } else {
                fs.lookup(repo, dir_ino, &name)
            };
            match lookup_res {
                Ok(attr) => {
                    enc.push_u32(NFS3_OK);
                    enc.push_fh(attr.ino);
                    push_post_op_attr(&mut enc, Some(&attr));
                    push_post_op_attr(&mut enc, dir_attr.as_ref());
                }
                Err(err) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_post_op_attr(&mut enc, dir_attr.as_ref());
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_ACCESS => {
            let fh = dec.read_fh().map_err(|_| ())?;
            let requested = dec.read_u32().map_err(|_| ())?;
            let Some(ino) = fh else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            match fs.getattr(repo, ino) {
                Ok(attr) => {
                    let allowed = match attr.kind {
                        VfsNodeKind::Directory => {
                            ACCESS3_READ
                                | ACCESS3_LOOKUP
                                | ACCESS3_MODIFY
                                | ACCESS3_EXTEND
                                | ACCESS3_DELETE
                        }
                        VfsNodeKind::RegularFile => {
                            let base =
                                ACCESS3_READ | ACCESS3_MODIFY | ACCESS3_EXTEND | ACCESS3_DELETE;
                            if attr.mode & 0o111 != 0 {
                                base | ACCESS3_EXECUTE
                            } else {
                                base
                            }
                        }
                        VfsNodeKind::Symlink => ACCESS3_READ | ACCESS3_LOOKUP | ACCESS3_DELETE,
                    };
                    enc.push_u32(NFS3_OK);
                    push_post_op_attr(&mut enc, Some(&attr));
                    enc.push_u32(requested & allowed);
                }
                Err(err) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_post_op_attr(&mut enc, None);
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_READLINK => {
            let Some(ino) = dec.read_fh().map_err(|_| ())? else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            let attr = fs.getattr(repo, ino).ok();
            match fs.readlink(repo, ino) {
                Ok(target) => {
                    enc.push_u32(NFS3_OK);
                    push_post_op_attr(&mut enc, attr.as_ref());
                    enc.push_opaque(&target);
                }
                Err(err) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_post_op_attr(&mut enc, attr.as_ref());
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_READ => {
            let fh = dec.read_fh().map_err(|_| ())?;
            let offset = dec.read_u64().map_err(|_| ())?;
            let count = dec.read_u32().map_err(|_| ())?;
            let Some(ino) = fh else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            let clamped = (count as usize).min(MAX_NFS_IO_BYTES);
            match (fs.getattr(repo, ino), fs.read(repo, ino, offset, clamped)) {
                (Ok(a), Ok(data)) => {
                    let eof = offset.saturating_add(data.len() as u64) >= a.size;
                    enc.push_u32(NFS3_OK);
                    push_post_op_attr(&mut enc, Some(&a));
                    enc.push_u32(u32::try_from(data.len()).unwrap_or(u32::MAX));
                    enc.push_bool(eof);
                    enc.push_opaque(&data);
                }
                (Ok(a), Err(err)) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_post_op_attr(&mut enc, Some(&a));
                }
                (Err(err), _) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_post_op_attr(&mut enc, None);
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_WRITE => {
            let fh = dec.read_fh().map_err(|_| ())?;
            let offset = dec.read_u64().map_err(|_| ())?;
            let count = dec.read_u32().map_err(|_| ())?;
            let _stable = dec.read_u32().map_err(|_| ())?;
            let data = dec.read_opaque().map_err(|_| ())?;
            let Some(ino) = fh else {
                push_stale_wcc(&mut enc);
                return Ok(enc.into_bytes());
            };
            let slice = &data[..data.len().min(count as usize)];
            let before = fs.getattr(repo, ino).ok();
            match fs.write(repo, ino, offset, slice) {
                Ok(written) => {
                    let after = fs.getattr(repo, ino).ok();
                    enc.push_u32(NFS3_OK);
                    push_wcc_data(&mut enc, before.as_ref(), after.as_ref());
                    enc.push_u32(u32::try_from(written).unwrap_or(u32::MAX));
                    enc.push_u32(FILE_SYNC);
                    enc.push_fixed_opaque(&NFS3_WRITE_VERIFIER);
                }
                Err(err) => {
                    let after = fs.getattr(repo, ino).ok();
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_wcc_data(&mut enc, before.as_ref(), after.as_ref());
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_CREATE => {
            let (dir_fh, name) = parse_diropargs3(dec).map_err(|_| ())?;
            let create_mode = dec.read_u32().map_err(|_| ())?;
            let sattr = match create_mode {
                CREATE_UNCHECKED | CREATE_GUARDED => parse_sattr3(dec).map_err(|_| ())?,
                CREATE_EXCLUSIVE => {
                    dec.read_fixed_opaque(8).map_err(|_| ())?;
                    ParsedSattr3::default()
                }
                _ => return Err(()),
            };
            let Some(dir_ino) = dir_fh else {
                push_stale_wcc(&mut enc);
                return Ok(enc.into_bytes());
            };
            let dir_before = fs.getattr(repo, dir_ino).ok();
            let mode = sattr.mode.unwrap_or(0o644);
            let res = match fs.create(repo, dir_ino, &name, mode) {
                Ok((mut attr, fh)) => {
                    // NFSv3 is stateless: release the synthetic handle immediately.
                    let _ = fs.release_file(attr.ino, fh);
                    if sattr.size.is_some()
                        && let Ok(updated) = fs.setattr(repo, attr.ino, sattr.size, None)
                    {
                        attr = updated;
                    }
                    Ok(attr)
                }
                Err(VfsError::AlreadyExists(_)) if create_mode == CREATE_UNCHECKED => {
                    match fs.lookup(repo, dir_ino, &name) {
                        Ok(existing) if existing.kind == VfsNodeKind::Directory => {
                            Err(VfsError::IsDirectory(name))
                        }
                        Ok(existing) if sattr.size.is_some() || sattr.mode.is_some() => {
                            fs.setattr(repo, existing.ino, sattr.size, sattr.mode)
                        }
                        other => other,
                    }
                }
                Err(err) => Err(err),
            };
            let dir_after = fs.getattr(repo, dir_ino).ok();
            push_create_like_reply(&mut enc, res, dir_before.as_ref(), dir_after.as_ref());
            Ok(enc.into_bytes())
        }

        NFSPROC3_MKDIR => {
            let (dir_fh, name) = parse_diropargs3(dec).map_err(|_| ())?;
            let _ = parse_sattr3(dec).map_err(|_| ())?;
            let Some(dir_ino) = dir_fh else {
                push_stale_wcc(&mut enc);
                return Ok(enc.into_bytes());
            };
            let dir_before = fs.getattr(repo, dir_ino).ok();
            let res = fs.mkdir(repo, dir_ino, &name);
            let dir_after = fs.getattr(repo, dir_ino).ok();
            push_create_like_reply(&mut enc, res, dir_before.as_ref(), dir_after.as_ref());
            Ok(enc.into_bytes())
        }

        NFSPROC3_SYMLINK => {
            let (dir_fh, name) = parse_diropargs3(dec).map_err(|_| ())?;
            let _ = parse_sattr3(dec).map_err(|_| ())?;
            let target = dec.read_opaque().map_err(|_| ())?;
            let Some(dir_ino) = dir_fh else {
                push_stale_wcc(&mut enc);
                return Ok(enc.into_bytes());
            };
            let dir_before = fs.getattr(repo, dir_ino).ok();
            let res = fs.symlink(repo, dir_ino, &name, target);
            let dir_after = fs.getattr(repo, dir_ino).ok();
            push_create_like_reply(&mut enc, res, dir_before.as_ref(), dir_after.as_ref());
            Ok(enc.into_bytes())
        }

        NFSPROC3_REMOVE | NFSPROC3_RMDIR => {
            let (dir_fh, name) = parse_diropargs3(dec).map_err(|_| ())?;
            let Some(dir_ino) = dir_fh else {
                push_stale_wcc(&mut enc);
                return Ok(enc.into_bytes());
            };
            let dir_before = fs.getattr(repo, dir_ino).ok();
            let res = if proc_num == NFSPROC3_REMOVE {
                fs.unlink(repo, dir_ino, &name)
            } else {
                fs.rmdir(repo, dir_ino, &name)
            };
            let dir_after = fs.getattr(repo, dir_ino).ok();
            match res {
                Ok(()) => enc.push_u32(NFS3_OK),
                Err(err) => enc.push_u32(vfs_err_to_nfs3_status(&err)),
            }
            push_wcc_data(&mut enc, dir_before.as_ref(), dir_after.as_ref());
            Ok(enc.into_bytes())
        }

        NFSPROC3_RENAME => {
            let (from_fh, from_name) = parse_diropargs3(dec).map_err(|_| ())?;
            let (to_fh, to_name) = parse_diropargs3(dec).map_err(|_| ())?;
            let (Some(from_ino), Some(to_ino)) = (from_fh, to_fh) else {
                enc.push_u32(NFS3ERR_STALE);
                push_wcc_data(&mut enc, None, None);
                push_wcc_data(&mut enc, None, None);
                return Ok(enc.into_bytes());
            };
            let from_before = fs.getattr(repo, from_ino).ok();
            let to_before = fs.getattr(repo, to_ino).ok();
            let res = fs.rename(repo, from_ino, &from_name, to_ino, &to_name);
            let from_after = fs.getattr(repo, from_ino).ok();
            let to_after = fs.getattr(repo, to_ino).ok();
            match res {
                Ok(()) => enc.push_u32(NFS3_OK),
                Err(err) => enc.push_u32(vfs_err_to_nfs3_status(&err)),
            }
            push_wcc_data(&mut enc, from_before.as_ref(), from_after.as_ref());
            push_wcc_data(&mut enc, to_before.as_ref(), to_after.as_ref());
            Ok(enc.into_bytes())
        }

        NFSPROC3_READDIR => {
            let fh = dec.read_fh().map_err(|_| ())?;
            let cookie = dec.read_u64().map_err(|_| ())?;
            dec.read_fixed_opaque(8).map_err(|_| ())?;
            let count = dec.read_u32().map_err(|_| ())?;
            let Some(dir_ino) = fh else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            encode_readdir_reply(&mut enc, fs, repo, dir_ino, cookie, count as usize, false);
            Ok(enc.into_bytes())
        }

        NFSPROC3_READDIRPLUS => {
            let fh = dec.read_fh().map_err(|_| ())?;
            let cookie = dec.read_u64().map_err(|_| ())?;
            dec.read_fixed_opaque(8).map_err(|_| ())?;
            let _dircount = dec.read_u32().map_err(|_| ())?;
            let maxcount = dec.read_u32().map_err(|_| ())?;
            let Some(dir_ino) = fh else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            encode_readdir_reply(&mut enc, fs, repo, dir_ino, cookie, maxcount as usize, true);
            Ok(enc.into_bytes())
        }

        NFSPROC3_FSSTAT => {
            let Some(ino) = dec.read_fh().map_err(|_| ())? else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            match fs.getattr(repo, ino) {
                Ok(attr) => {
                    let st = fs.statfs();
                    let bsize = u64::from(st.bsize);
                    enc.push_u32(NFS3_OK);
                    push_post_op_attr(&mut enc, Some(&attr));
                    enc.push_u64(st.blocks.saturating_mul(bsize));
                    enc.push_u64(st.bfree.saturating_mul(bsize));
                    enc.push_u64(st.bavail.saturating_mul(bsize));
                    enc.push_u64(st.files);
                    enc.push_u64(st.ffree);
                    enc.push_u64(st.ffree);
                    enc.push_u32(0);
                }
                Err(err) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_post_op_attr(&mut enc, None);
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_FSINFO => {
            let Some(ino) = dec.read_fh().map_err(|_| ())? else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            match fs.getattr(repo, ino) {
                Ok(attr) => {
                    enc.push_u32(NFS3_OK);
                    push_post_op_attr(&mut enc, Some(&attr));
                    enc.push_u32(MAX_NFS_IO_BYTES as u32);
                    enc.push_u32(65_536);
                    enc.push_u32(4096);
                    enc.push_u32(MAX_NFS_IO_BYTES as u32);
                    enc.push_u32(65_536);
                    enc.push_u32(4096);
                    enc.push_u32(32_768);
                    enc.push_u64(MAX_VFS_FILE_BYTES as u64);
                    enc.push_u32(0);
                    enc.push_u32(1);
                    enc.push_u32(FSF3_SYMLINK | FSF3_HOMOGENEOUS | FSF3_CANSETTIME);
                }
                Err(err) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_post_op_attr(&mut enc, None);
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_PATHCONF => {
            let Some(ino) = dec.read_fh().map_err(|_| ())? else {
                push_stale_post_op_attr(&mut enc);
                return Ok(enc.into_bytes());
            };
            match fs.getattr(repo, ino) {
                Ok(attr) => {
                    enc.push_u32(NFS3_OK);
                    push_post_op_attr(&mut enc, Some(&attr));
                    enc.push_u32(1);
                    enc.push_u32(255);
                    enc.push_bool(true);
                    enc.push_bool(true);
                    enc.push_bool(false);
                    enc.push_bool(true);
                }
                Err(err) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_post_op_attr(&mut enc, None);
                }
            }
            Ok(enc.into_bytes())
        }

        NFSPROC3_COMMIT => {
            let fh = dec.read_fh().map_err(|_| ())?;
            dec.read_u64().map_err(|_| ())?;
            dec.read_u32().map_err(|_| ())?;
            let Some(ino) = fh else {
                push_stale_wcc(&mut enc);
                return Ok(enc.into_bytes());
            };
            match fs.getattr(repo, ino) {
                Ok(attr) => {
                    enc.push_u32(NFS3_OK);
                    push_wcc_data(&mut enc, Some(&attr), Some(&attr));
                    enc.push_fixed_opaque(&NFS3_WRITE_VERIFIER);
                }
                Err(err) => {
                    enc.push_u32(vfs_err_to_nfs3_status(&err));
                    push_wcc_data(&mut enc, None, None);
                }
            }
            Ok(enc.into_bytes())
        }

        _ => Ok(encode_rpc_accept_error(xid, RPC_ACCEPT_PROC_UNAVAIL)),
    }
}

struct SharedNfsState {
    fs: VirtualTreeFs,
    repo: Repository,
    mounts: Vec<String>,
}

/// Loopback TCP server serving both `MOUNT` v3 and `NFS` v3 on `127.0.0.1:0`.
#[derive(Debug)]
pub struct LoopbackNfsV3Server {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<()>>,
}

impl LoopbackNfsV3Server {
    /// Open `git_dir` at `base_commit_oid`, bind `127.0.0.1:0`, and spawn the loopback
    /// ONC-RPC v2 server thread.
    pub fn spawn(
        git_dir: PathBuf,
        workspace_id: String,
        base_commit_oid: Oid,
    ) -> Result<Self, VfsError> {
        let repo = Repository::open(&git_dir)?;
        let fs = VirtualTreeFs::open(&repo, workspace_id, base_commit_oid)?;
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        listener.set_nonblocking(true)?;

        let stop = Arc::new(AtomicBool::new(false));
        let stop_bg = Arc::clone(&stop);
        let shared = Arc::new(Mutex::new(SharedNfsState {
            fs,
            repo,
            mounts: Vec::new(),
        }));

        const MAX_CONCURRENT_NFS_CONNECTIONS: usize = 64;
        let handle = thread::Builder::new()
            .name("arks-loopback-nfsv3".to_string())
            .spawn(move || {
                let mut workers: Vec<JoinHandle<()>> = Vec::new();
                while !stop_bg.load(Ordering::Acquire) {
                    workers.retain(|h| !h.is_finished());
                    if workers.len() >= MAX_CONCURRENT_NFS_CONNECTIONS {
                        thread::sleep(Duration::from_millis(5));
                        continue;
                    }
                    match listener.accept() {
                        Ok((stream, _peer)) => {
                            let state = Arc::clone(&shared);
                            let worker_stop = Arc::clone(&stop_bg);
                            if let Ok(worker) = thread::Builder::new()
                                .name("arks-nfsv3-conn".to_string())
                                .spawn(move || serve_tcp_connection(stream, state, worker_stop))
                            {
                                workers.push(worker);
                            }
                        }
                        Err(err) if err.kind() == io::ErrorKind::WouldBlock => {
                            thread::sleep(Duration::from_millis(5));
                        }
                        Err(_) => break,
                    }
                }
                for worker in workers {
                    let _ = worker.join();
                }
            })?;

        Ok(Self {
            addr,
            stop,
            handle: Some(handle),
        })
    }

    /// Return the bound loopback socket address (`127.0.0.1:<ephemeral_port>`).
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Gracefully stop the loopback NFSv3 listener and join active worker threads.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(handle) = self.handle.take() {
            let _ = handle.join();
        }
    }
}

impl Drop for LoopbackNfsV3Server {
    fn drop(&mut self) {
        self.stop();
    }
}

fn serve_tcp_connection(
    mut stream: TcpStream,
    shared: Arc<Mutex<SharedNfsState>>,
    stop: Arc<AtomicBool>,
) {
    // Switch accepted socket back to blocking mode with explicit timeouts to avoid
    // spurious non-blocking EWOULDBLOCK and Windows TCP RST (`os error 10054`).
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_read_timeout(Some(Duration::from_millis(100)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    let _ = stream.set_nodelay(true);

    while !stop.load(Ordering::Acquire) {
        match read_rpc_record_inner(&mut stream, Some(&stop)) {
            Ok(Some(call_msg)) => {
                let reply = {
                    let mut guard = shared.lock().unwrap_or_else(|e| e.into_inner());
                    let SharedNfsState { fs, repo, mounts } = &mut *guard;
                    dispatch_rpc_call(fs, repo, mounts, &call_msg)
                };
                match reply {
                    Ok(reply_bytes) => {
                        if write_rpc_record(&mut stream, &reply_bytes).is_err() {
                            break;
                        }
                    }
                    Err(_) => break,
                }
            }
            Ok(None) => break,
            Err(VfsError::Io(ref err))
                if matches!(
                    err.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) && err.to_string() != "timed out mid-frame reading ONC-RPC TCP record" =>
            {
                continue;
            }
            Err(_) => break,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_hash::ObjectFormat;
    use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
    use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::ObjectStore;
    use std::fs;
    use tempfile::TempDir;

    fn test_sig() -> Signature {
        Signature {
            name: "NFS Tester".into(),
            email: "nfs@example.com".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        }
    }

    fn init_test_repo(dir: &Path) -> (PathBuf, Oid) {
        let git_dir = dir.join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();

        let mut repo = Repository::open(&git_dir).unwrap();
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let b_hello = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"hello nfs v3\n"),
            )
            .unwrap();
        let b_script = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"#!/bin/sh\necho ok\n"),
            )
            .unwrap();
        let sub_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![TreeEntry {
                        mode: TreeMode::File,
                        name: "hello.txt".into(),
                        oid: b_hello,
                    }])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();
        let root_tree = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(
                    ObjectKind::Tree,
                    Tree::new(vec![
                        TreeEntry {
                            mode: TreeMode::Tree,
                            name: "docs".into(),
                            oid: sub_tree,
                        },
                        TreeEntry {
                            mode: TreeMode::Executable,
                            name: "run.sh".into(),
                            oid: b_script,
                        },
                    ])
                    .unwrap()
                    .encode()
                    .unwrap(),
                ),
            )
            .unwrap();

        let (c0, _) = kstore
            .create_kinetic_commit(
                &mut repo,
                KineticCommitSpec {
                    tree_oid: root_tree,
                    parents: vec![],
                    author: test_sig(),
                    committer: test_sig(),
                    message: "seed nfsv3 test repo\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Public,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/main", &c0, None)
            .unwrap();
        (git_dir, c0)
    }

    fn build_rpc_call(xid: u32, prog: u32, vers: u32, proc_num: u32, args: &[u8]) -> Vec<u8> {
        let mut enc = XdrEncoder::with_capacity(48 + args.len());
        enc.push_u32(xid);
        enc.push_u32(RPC_MSG_CALL);
        enc.push_u32(RPC_VERSION);
        enc.push_u32(prog);
        enc.push_u32(vers);
        enc.push_u32(proc_num);
        enc.push_u32(AUTH_NONE);
        enc.push_u32(0);
        enc.push_u32(AUTH_NONE);
        enc.push_u32(0);
        let mut out = enc.into_bytes();
        out.extend_from_slice(args);
        out
    }

    struct TestRpcClient {
        stream: TcpStream,
        next_xid: u32,
    }

    impl TestRpcClient {
        fn connect(addr: SocketAddr) -> Self {
            let stream = TcpStream::connect(addr).unwrap();
            stream
                .set_read_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            Self {
                stream,
                next_xid: 1,
            }
        }

        fn call(&mut self, prog: u32, vers: u32, proc_num: u32, args: &[u8]) -> (u32, Vec<u8>) {
            let xid = self.next_xid;
            self.next_xid += 1;
            let req = build_rpc_call(xid, prog, vers, proc_num, args);
            write_rpc_record(&mut self.stream, &req).unwrap();
            let rep = read_rpc_record(&mut self.stream).unwrap().unwrap();
            (xid, rep)
        }

        fn mount(&mut self, proc_num: u32, args: &[u8]) -> (u32, Vec<u8>) {
            self.call(MOUNT_PROGRAM, MOUNT_VERSION, proc_num, args)
        }

        fn nfs(&mut self, proc_num: u32, args: &[u8]) -> (u32, Vec<u8>) {
            self.call(NFS_PROGRAM, NFS_VERSION, proc_num, args)
        }
    }

    fn verify_accepted_ok<'a>(reply: &'a [u8], expected_xid: u32) -> XdrDecoder<'a> {
        let mut dec = XdrDecoder::new(reply);
        assert_eq!(dec.read_u32().unwrap(), expected_xid);
        assert_eq!(dec.read_u32().unwrap(), RPC_MSG_REPLY);
        assert_eq!(dec.read_u32().unwrap(), RPC_REPLY_ACCEPTED);
        assert_eq!(dec.read_u32().unwrap(), AUTH_NONE);
        assert_eq!(dec.read_opaque().unwrap().len(), 0);
        assert_eq!(dec.read_u32().unwrap(), RPC_ACCEPT_SUCCESS);
        dec
    }

    fn skip_fattr3(dec: &mut XdrDecoder<'_>) -> (u32, u32, u64, u64) {
        let ftype = dec.read_u32().unwrap();
        let mode = dec.read_u32().unwrap();
        let _nlink = dec.read_u32().unwrap();
        let _uid = dec.read_u32().unwrap();
        let _gid = dec.read_u32().unwrap();
        let size = dec.read_u64().unwrap();
        let _used = dec.read_u64().unwrap();
        let _rdev1 = dec.read_u32().unwrap();
        let _rdev2 = dec.read_u32().unwrap();
        let _fsid = dec.read_u64().unwrap();
        let fileid = dec.read_u64().unwrap();
        for _ in 0..6 {
            let _ = dec.read_u32().unwrap();
        }
        (ftype, mode, size, fileid)
    }

    fn skip_post_op_attr(dec: &mut XdrDecoder<'_>) -> Option<(u32, u32, u64, u64)> {
        if dec.read_bool().unwrap() {
            Some(skip_fattr3(dec))
        } else {
            None
        }
    }

    fn skip_wcc_data(dec: &mut XdrDecoder<'_>) -> Option<(u32, u32, u64, u64)> {
        if dec.read_bool().unwrap() {
            let _size = dec.read_u64().unwrap();
            for _ in 0..4 {
                let _ = dec.read_u32().unwrap();
            }
        }
        skip_post_op_attr(dec)
    }

    fn push_sattr3(enc: &mut XdrEncoder, mode: Option<u32>, size: Option<u64>) {
        match mode {
            Some(m) => {
                enc.push_bool(true);
                enc.push_u32(m);
            }
            None => enc.push_bool(false),
        }
        enc.push_bool(false);
        enc.push_bool(false);
        match size {
            Some(s) => {
                enc.push_bool(true);
                enc.push_u64(s);
            }
            None => enc.push_bool(false),
        }
        enc.push_u32(0);
        enc.push_u32(0);
    }

    fn fh_arg(ino: u64) -> Vec<u8> {
        let mut enc = XdrEncoder::new();
        enc.push_fh(ino);
        enc.into_bytes()
    }

    fn dirop_arg(dir_ino: u64, name: &str) -> Vec<u8> {
        let mut enc = XdrEncoder::new();
        enc.push_fh(dir_ino);
        enc.push_string(name);
        enc.into_bytes()
    }

    #[test]
    fn loopback_nfsv3_full_mount_and_posix_rpc_lifecycle() {
        let tmp = TempDir::new().unwrap();
        let (git_dir, c0) = init_test_repo(tmp.path());

        let mut server = LoopbackNfsV3Server::spawn(git_dir, "nfsv3-e2e".to_string(), c0).unwrap();
        let addr = server.addr();
        let mount_args = macos_mount_nfs_args(addr, Path::new("/tmp/arks-mnt"));
        assert_eq!(mount_args[0], "-o");
        assert!(mount_args[1].contains(&format!("port={},mountport={}", addr.port(), addr.port())));
        assert_eq!(mount_args[2], format!("127.0.0.1:{DEFAULT_EXPORT_PATH}"));
        assert_eq!(mount_args[3], "/tmp/arks-mnt");

        let mut cli = TestRpcClient::connect(addr);

        // 1. MOUNT NULL & EXPORT
        let (id, rep) = cli.mount(MOUNTPROC3_NULL, &[]);
        let _ = verify_accepted_ok(&rep, id);

        let (id, rep) = cli.mount(MOUNTPROC3_EXPORT, &[]);
        let mut dec = verify_accepted_ok(&rep, id);
        assert!(dec.read_bool().unwrap());
        assert_eq!(dec.read_string().unwrap(), DEFAULT_EXPORT_PATH);
        assert!(dec.read_bool().unwrap());
        assert_eq!(dec.read_string().unwrap(), "127.0.0.1");
        assert!(!dec.read_bool().unwrap());
        assert!(!dec.read_bool().unwrap());

        // 2. MOUNT MNT & DUMP
        let mut args = XdrEncoder::new();
        args.push_string(DEFAULT_EXPORT_PATH);
        let (id, rep) = cli.mount(MOUNTPROC3_MNT, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), MNT3_OK);
        let root_ino = dec.read_fh().unwrap().unwrap();
        assert_eq!(root_ino, ROOT_INODE);
        assert_eq!(dec.read_u32().unwrap(), 2);
        assert_eq!(dec.read_u32().unwrap(), AUTH_NONE);
        assert_eq!(dec.read_u32().unwrap(), AUTH_SYS);

        let (id, rep) = cli.mount(MOUNTPROC3_DUMP, &[]);
        let mut dec = verify_accepted_ok(&rep, id);
        assert!(dec.read_bool().unwrap());
        assert_eq!(dec.read_string().unwrap(), "127.0.0.1");
        assert_eq!(dec.read_string().unwrap(), DEFAULT_EXPORT_PATH);
        assert!(!dec.read_bool().unwrap());

        // 3. NFS NULL & GETATTR(root)
        let (id, rep) = cli.nfs(NFSPROC3_NULL, &[]);
        let _ = verify_accepted_ok(&rep, id);

        let root_arg = fh_arg(root_ino);
        let (id, rep) = cli.nfs(NFSPROC3_GETATTR, &root_arg);
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let (ftype, mode, _size, fileid) = skip_fattr3(&mut dec);
        assert_eq!(ftype, NF3DIR);
        assert_eq!(mode, 0o755);
        assert_eq!(fileid, ROOT_INODE);

        // 4. LOOKUP docs -> ".." -> hello.txt + READ
        let (id, rep) = cli.nfs(NFSPROC3_LOOKUP, &dirop_arg(root_ino, "docs"));
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let docs_ino = dec.read_fh().unwrap().unwrap();
        assert_eq!(skip_post_op_attr(&mut dec).unwrap().0, NF3DIR);

        let (id, rep) = cli.nfs(NFSPROC3_LOOKUP, &dirop_arg(docs_ino, ".."));
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        assert_eq!(dec.read_fh().unwrap().unwrap(), ROOT_INODE);

        let (id, rep) = cli.nfs(NFSPROC3_LOOKUP, &dirop_arg(docs_ino, "hello.txt"));
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let hello_ino = dec.read_fh().unwrap().unwrap();

        let mut args = XdrEncoder::new();
        args.push_fh(hello_ino);
        args.push_u64(0);
        args.push_u32(4096);
        let (id, rep) = cli.nfs(NFSPROC3_READ, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_post_op_attr(&mut dec);
        let read_count = dec.read_u32().unwrap();
        assert!(dec.read_bool().unwrap());
        let bytes = dec.read_opaque().unwrap();
        assert_eq!(read_count as usize, bytes.len());
        assert_eq!(bytes, b"hello nfs v3\n");

        // 5. ACCESS on executable `run.sh`
        let (id, rep) = cli.nfs(NFSPROC3_LOOKUP, &dirop_arg(root_ino, "run.sh"));
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let script_ino = dec.read_fh().unwrap().unwrap();

        let mut args = XdrEncoder::new();
        args.push_fh(script_ino);
        args.push_u32(ACCESS3_READ | ACCESS3_MODIFY | ACCESS3_EXECUTE);
        let (id, rep) = cli.nfs(NFSPROC3_ACCESS, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_post_op_attr(&mut dec);
        assert_eq!(
            dec.read_u32().unwrap(),
            ACCESS3_READ | ACCESS3_MODIFY | ACCESS3_EXECUTE
        );

        // 6. CREATE + WRITE + COMMIT + SETATTR
        let mut args = XdrEncoder::new();
        args.push_fh(root_ino);
        args.push_string("notes.txt");
        args.push_u32(CREATE_GUARDED);
        push_sattr3(&mut args, Some(0o644), None);
        let (id, rep) = cli.nfs(NFSPROC3_CREATE, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        assert!(dec.read_bool().unwrap());
        let notes_ino = dec.read_fh().unwrap().unwrap();

        let payload = b"kinetic loopback write";
        let mut args = XdrEncoder::new();
        args.push_fh(notes_ino);
        args.push_u64(0);
        args.push_u32(payload.len() as u32);
        args.push_u32(FILE_SYNC);
        args.push_opaque(payload);
        let (id, rep) = cli.nfs(NFSPROC3_WRITE, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_wcc_data(&mut dec);
        assert_eq!(dec.read_u32().unwrap(), payload.len() as u32);
        assert_eq!(dec.read_u32().unwrap(), FILE_SYNC);
        assert_eq!(dec.read_fixed_opaque(8).unwrap(), &NFS3_WRITE_VERIFIER);

        let mut args = XdrEncoder::new();
        args.push_fh(notes_ino);
        args.push_u64(0);
        args.push_u32(0);
        let (id, rep) = cli.nfs(NFSPROC3_COMMIT, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_wcc_data(&mut dec);
        assert_eq!(dec.read_fixed_opaque(8).unwrap(), &NFS3_WRITE_VERIFIER);

        let mut args = XdrEncoder::new();
        args.push_fh(notes_ino);
        push_sattr3(&mut args, Some(0o755), Some(7));
        args.push_bool(false);
        let (id, rep) = cli.nfs(NFSPROC3_SETATTR, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let after = skip_wcc_data(&mut dec).unwrap();
        assert_eq!(after.1, 0o755);
        assert_eq!(after.2, 7);

        // 7. MKDIR + SYMLINK + READLINK
        let mut args = XdrEncoder::new();
        args.push_fh(root_ino);
        args.push_string("scratch");
        push_sattr3(&mut args, Some(0o755), None);
        let (id, rep) = cli.nfs(NFSPROC3_MKDIR, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        assert!(dec.read_bool().unwrap());
        let scratch_ino = dec.read_fh().unwrap().unwrap();

        let mut args = XdrEncoder::new();
        args.push_fh(scratch_ino);
        args.push_string("latest");
        push_sattr3(&mut args, None, None);
        args.push_string("../docs/hello.txt");
        let (id, rep) = cli.nfs(NFSPROC3_SYMLINK, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        assert!(dec.read_bool().unwrap());
        let sym_ino = dec.read_fh().unwrap().unwrap();

        let (id, rep) = cli.nfs(NFSPROC3_READLINK, &fh_arg(sym_ino));
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_post_op_attr(&mut dec);
        assert_eq!(dec.read_opaque().unwrap(), b"../docs/hello.txt");

        // 8. READDIR & READDIRPLUS on root
        let mut args = XdrEncoder::new();
        args.push_fh(root_ino);
        args.push_u64(0);
        args.push_fixed_opaque(&[0u8; 8]);
        args.push_u32(8192);
        let (id, rep) = cli.nfs(NFSPROC3_READDIR, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_post_op_attr(&mut dec);
        assert_eq!(dec.read_fixed_opaque(8).unwrap(), &NFS3_COOKIE_VERIFIER);
        let mut names = Vec::new();
        while dec.read_bool().unwrap() {
            let _fid = dec.read_u64().unwrap();
            names.push(dec.read_string().unwrap());
            let _cookie = dec.read_u64().unwrap();
        }
        assert!(dec.read_bool().unwrap());
        for expected in [".", "..", "docs", "notes.txt", "scratch"] {
            assert!(names.iter().any(|n| n == expected));
        }

        let mut args = XdrEncoder::new();
        args.push_fh(root_ino);
        args.push_u64(0);
        args.push_fixed_opaque(&[0u8; 8]);
        args.push_u32(4096);
        args.push_u32(16_384);
        let (id, rep) = cli.nfs(NFSPROC3_READDIRPLUS, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_post_op_attr(&mut dec);
        let _ = dec.read_fixed_opaque(8).unwrap();
        let mut plus_names = Vec::new();
        while dec.read_bool().unwrap() {
            let fid = dec.read_u64().unwrap();
            plus_names.push(dec.read_string().unwrap());
            let _cookie = dec.read_u64().unwrap();
            assert_eq!(skip_post_op_attr(&mut dec).unwrap().3, fid);
            assert!(dec.read_bool().unwrap());
            assert_eq!(dec.read_fh().unwrap().unwrap(), fid);
        }
        assert!(dec.read_bool().unwrap());
        assert_eq!(plus_names, names);

        // 9. RENAME + REMOVE + RMDIR
        let mut args = XdrEncoder::new();
        args.push_fh(root_ino);
        args.push_string("notes.txt");
        args.push_fh(scratch_ino);
        args.push_string("renamed.txt");
        let (id, rep) = cli.nfs(NFSPROC3_RENAME, &args.into_bytes());
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);

        for entry_name in ["renamed.txt", "latest"] {
            let (id, rep) = cli.nfs(NFSPROC3_REMOVE, &dirop_arg(scratch_ino, entry_name));
            let mut dec = verify_accepted_ok(&rep, id);
            assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        }

        let (id, rep) = cli.nfs(NFSPROC3_RMDIR, &dirop_arg(root_ino, "scratch"));
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);

        // 10. FSSTAT + FSINFO + PATHCONF
        let (id, rep) = cli.nfs(NFSPROC3_FSSTAT, &root_arg);
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_post_op_attr(&mut dec);
        assert!(dec.read_u64().unwrap() > 0);
        assert!(dec.read_u64().unwrap() > 0);

        let (id, rep) = cli.nfs(NFSPROC3_FSINFO, &root_arg);
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_post_op_attr(&mut dec);
        assert_eq!(dec.read_u32().unwrap(), MAX_NFS_IO_BYTES as u32);

        let (id, rep) = cli.nfs(NFSPROC3_PATHCONF, &root_arg);
        let mut dec = verify_accepted_ok(&rep, id);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        let _ = skip_post_op_attr(&mut dec);
        assert_eq!(dec.read_u32().unwrap(), 1);
        assert_eq!(dec.read_u32().unwrap(), 255);
        assert!(dec.read_bool().unwrap());
        assert!(dec.read_bool().unwrap());
        assert!(!dec.read_bool().unwrap());
        assert!(dec.read_bool().unwrap());

        // 11. MOUNT UMNT & DUMP empty
        let mut args = XdrEncoder::new();
        args.push_string(DEFAULT_EXPORT_PATH);
        let (id, rep) = cli.mount(MOUNTPROC3_UMNT, &args.into_bytes());
        let _ = verify_accepted_ok(&rep, id);

        let (id, rep) = cli.mount(MOUNTPROC3_DUMP, &[]);
        let mut dec = verify_accepted_ok(&rep, id);
        assert!(!dec.read_bool().unwrap());

        drop(cli);
        server.stop();
    }

    #[test]
    fn rpc_record_marking_multi_fragment_and_dispatch_error_paths() {
        let mut wire = Vec::new();
        wire.extend_from_slice(&4u32.to_be_bytes());
        wire.extend_from_slice(b"ARKS");
        wire.extend_from_slice(&(RM_LAST_FRAGMENT | 4u32).to_be_bytes());
        wire.extend_from_slice(b"NFS3");
        let mut cursor = io::Cursor::new(wire);
        assert_eq!(read_rpc_record(&mut cursor).unwrap().unwrap(), b"ARKSNFS3");
        assert!(read_rpc_record(&mut cursor).unwrap().is_none());

        let oversized_hdr = (RM_LAST_FRAGMENT | ((MAX_RPC_RECORD_BYTES as u32) + 1)).to_be_bytes();
        let mut bad_cursor = io::Cursor::new(oversized_hdr.as_slice());
        assert!(read_rpc_record(&mut bad_cursor).is_err());

        let tmp = TempDir::new().unwrap();
        let (git_dir, c0) = init_test_repo(tmp.path());
        let repo = Repository::open(&git_dir).unwrap();
        let mut fs = VirtualTreeFs::open(&repo, "err-test", c0).unwrap();
        let mut mounts = Vec::new();

        let call = build_rpc_call(7, 999_999, 1, 0, &[]);
        let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
        let mut dec = XdrDecoder::new(&rep);
        assert_eq!(dec.read_u32().unwrap(), 7);
        assert_eq!(dec.read_u32().unwrap(), RPC_MSG_REPLY);
        assert_eq!(dec.read_u32().unwrap(), RPC_REPLY_ACCEPTED);
        let _ = dec.skip_opaque_auth().unwrap();
        assert_eq!(dec.read_u32().unwrap(), RPC_ACCEPT_PROG_UNAVAIL);

        let call = build_rpc_call(8, NFS_PROGRAM, 2, NFSPROC3_NULL, &[]);
        let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
        let mut dec = XdrDecoder::new(&rep);
        assert_eq!(dec.read_u32().unwrap(), 8);
        let _ = dec.read_u32().unwrap();
        let _ = dec.read_u32().unwrap();
        let _ = dec.skip_opaque_auth().unwrap();
        assert_eq!(dec.read_u32().unwrap(), RPC_ACCEPT_PROG_MISMATCH);
        assert_eq!(dec.read_u32().unwrap(), 3);
        assert_eq!(dec.read_u32().unwrap(), 3);

        let mut args = XdrEncoder::new();
        args.push_string("/nope");
        let call = build_rpc_call(
            9,
            MOUNT_PROGRAM,
            MOUNT_VERSION,
            MOUNTPROC3_MNT,
            &args.into_bytes(),
        );
        let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
        let mut dec = verify_accepted_ok(&rep, 9);
        assert_eq!(dec.read_u32().unwrap(), MNT3ERR_NOENT);

        mounts.push("/arks".to_string());
        let call = build_rpc_call(10, MOUNT_PROGRAM, MOUNT_VERSION, MOUNTPROC3_UMNTALL, &[]);
        let _ = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
        assert!(mounts.is_empty());

        let mut args = XdrEncoder::new();
        args.push_opaque(b"short");
        let call = build_rpc_call(
            11,
            NFS_PROGRAM,
            NFS_VERSION,
            NFSPROC3_GETATTR,
            &args.into_bytes(),
        );
        let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
        let mut dec = verify_accepted_ok(&rep, 11);
        assert_eq!(dec.read_u32().unwrap(), NFS3ERR_STALE);

        let mut args = XdrEncoder::new();
        args.push_fh(ROOT_INODE);
        args.push_string("excl.txt");
        args.push_u32(CREATE_EXCLUSIVE);
        args.push_fixed_opaque(b"VERF1234");
        let call = build_rpc_call(
            12,
            NFS_PROGRAM,
            NFS_VERSION,
            NFSPROC3_CREATE,
            &args.into_bytes(),
        );
        let rep = dispatch_rpc_call(&mut fs, &repo, &mut mounts, &call).unwrap();
        let mut dec = verify_accepted_ok(&rep, 12);
        assert_eq!(dec.read_u32().unwrap(), NFS3_OK);
        assert_eq!(fs.open_handle_count(), 0);
    }
}
