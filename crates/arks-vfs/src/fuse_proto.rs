//! Clean-room pure-Rust Linux FUSE v7 ABI wire framing, full 26-opcode POSIX dispatcher
//! (19 `G59` opcodes + `READDIRPLUS`, `FALLOCATE`, `FSYNC`, `GETXATTR`, `LISTXATTR`,
//! `ACCESS`, `LSEEK`), `FUSE_PASSTHROUGH` negotiation, Linux `fusermount3`/`mount(2)`
//! lifecycle, and pure-Rust stream/`/dev/fuse` session loops over `VirtualTreeFs`.
//!
//! Derived strictly from the public Linux kernel UAPI (`include/uapi/linux/fuse.h` wire
//! structs, little-endian fixed-size headers). Zero C `libfuse`, zero GPL linkage;
//! isolated `#[allow(unsafe_code)]` is restricted strictly to Linux OS FFI mount/socket/ioctl
//! helpers. Compiles cleanly on all platforms for deterministic unit and clean-room verification.

use crate::error::VfsError;
use crate::projection::{VfsNodeAttr, VfsNodeKind, VfsStatFs, VirtualTreeFs};
use arks_repo::Repository;
use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::path::{Path, PathBuf};

pub const FUSE_KERNEL_VERSION: u32 = 7;
pub const FUSE_KERNEL_MINOR_VERSION: u32 = 40;

/// Maximum accepted FUSE request frame size in bytes (4 MiB).
pub const MAX_FUSE_FRAME_BYTES: usize = 4 * 1024 * 1024;

// Public Linux UAPI FUSE v7 opcodes (`include/uapi/linux/fuse.h`).
pub const FUSE_LOOKUP: u32 = 1;
pub const FUSE_FORGET: u32 = 2;
pub const FUSE_GETATTR: u32 = 3;
pub const FUSE_SETATTR: u32 = 4;
pub const FUSE_READLINK: u32 = 5;
pub const FUSE_SYMLINK: u32 = 6;
pub const FUSE_MKDIR: u32 = 9;
pub const FUSE_UNLINK: u32 = 10;
pub const FUSE_RMDIR: u32 = 11;
pub const FUSE_RENAME: u32 = 12;
pub const FUSE_OPEN: u32 = 14;
pub const FUSE_READ: u32 = 15;
pub const FUSE_WRITE: u32 = 16;
pub const FUSE_STATFS: u32 = 17;
pub const FUSE_RELEASE: u32 = 18;
pub const FUSE_FSYNC: u32 = 20;
pub const FUSE_GETXATTR: u32 = 22;
pub const FUSE_LISTXATTR: u32 = 23;
pub const FUSE_FLUSH: u32 = 25;
pub const FUSE_INIT: u32 = 26;
pub const FUSE_READDIR: u32 = 28;
pub const FUSE_ACCESS: u32 = 34;
pub const FUSE_CREATE: u32 = 35;
pub const FUSE_FALLOCATE: u32 = 43;
pub const FUSE_READDIRPLUS: u32 = 44;
pub const FUSE_LSEEK: u32 = 46;

// `fuse_setattr_in.valid` bitmask flags (`include/uapi/linux/fuse.h`).
pub const FATTR_MODE: u32 = 1 << 0;
pub const FATTR_SIZE: u32 = 1 << 3;

// `FUSE_INIT` capability flags (`include/uapi/linux/fuse.h`).
pub const FUSE_DO_READDIRPLUS: u32 = 1 << 13;
pub const FUSE_INIT_EXT: u32 = 1 << 30;
/// Bit 37 (`FUSE_PASSTHROUGH`) encoded in the extended 32-bit `flags2` word (`1 << 5`).
pub const FUSE_PASSTHROUGH_FLAG2: u32 = 1 << 5;

/// Byte offset of `flags2` in Linux UAPI 64-byte `struct fuse_init_out`.
pub const FUSE_INIT_OUT_FLAGS2_OFFSET: usize = 32;
/// Byte offset of `max_stack_depth` in Linux UAPI 64-byte `struct fuse_init_out` (7.40+).
pub const FUSE_INIT_OUT_MAX_STACK_DEPTH_OFFSET: usize = 36;

/// Linux UAPI `_IOW(229, 1, struct fuse_backing_map)` ioctl for `FUSE_PASSTHROUGH` backing open.
pub const FUSE_DEV_IOC_BACKING_OPEN: u32 = 0x4010_E501;
/// Linux UAPI `_IOW(229, 2, uint32_t)` ioctl for `FUSE_PASSTHROUGH` backing close.
pub const FUSE_DEV_IOC_BACKING_CLOSE: u32 = 0x4004_E502;

// Negative Linux POSIX errno values encoded in `fuse_out_header.error`.
pub const FUSE_ENOENT: i32 = -2;
pub const FUSE_EIO: i32 = -5;
pub const FUSE_ENXIO: i32 = -6;
pub const FUSE_EACCES: i32 = -13;
pub const FUSE_EEXIST: i32 = -17;
pub const FUSE_ENOTDIR: i32 = -20;
pub const FUSE_EISDIR: i32 = -21;
pub const FUSE_EINVAL: i32 = -22;
pub const FUSE_ERANGE: i32 = -34;
pub const FUSE_ENOSYS: i32 = -38;
pub const FUSE_ENOTEMPTY: i32 = -39;
pub const FUSE_ENODATA: i32 = -61;
pub const FUSE_EOPNOTSUPP: i32 = -95;

/// Negotiated parameters for a FUSE v7 `FUSE_INIT` handshake (`struct fuse_init_out`, 64 bytes).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FuseInitNegotiation {
    pub major: u32,
    pub minor: u32,
    pub max_readahead: u32,
    pub flags: u32,
    pub flags2: u32,
    pub max_write: u32,
    pub max_stack_depth: u32,
    pub readdirplus_enabled: bool,
    pub passthrough_enabled: bool,
}

impl FuseInitNegotiation {
    pub const WIRE_SIZE: usize = 64;

    /// Compute negotiated `fuse_init_out` parameters from a `fuse_init_in` body.
    pub fn negotiate(init_in_body: &[u8]) -> Self {
        let client_readahead = if init_in_body.len() >= 12 {
            read_u32(init_in_body, 8)
        } else {
            131_072
        };
        let client_flags = if init_in_body.len() >= 16 {
            read_u32(init_in_body, 12)
        } else {
            0
        };
        let client_init_ext = (client_flags & FUSE_INIT_EXT) != 0;
        let client_flags2 = if client_init_ext && init_in_body.len() >= 20 {
            read_u32(init_in_body, 16)
        } else {
            0
        };

        let readdirplus_enabled = (client_flags & FUSE_DO_READDIRPLUS) != 0;
        let passthrough_enabled = client_init_ext && (client_flags2 & FUSE_PASSTHROUGH_FLAG2) != 0;

        let mut flags = 0u32;
        if readdirplus_enabled {
            flags |= FUSE_DO_READDIRPLUS;
        }
        if client_init_ext {
            flags |= FUSE_INIT_EXT;
        }
        let flags2 = if passthrough_enabled {
            FUSE_PASSTHROUGH_FLAG2
        } else {
            0
        };
        let max_stack_depth = if passthrough_enabled { 1 } else { 0 };
        let max_readahead = if client_readahead == 0 {
            131_072
        } else {
            client_readahead.min(131_072)
        };

        Self {
            major: FUSE_KERNEL_VERSION,
            minor: FUSE_KERNEL_MINOR_VERSION,
            max_readahead,
            flags,
            flags2,
            max_write: 131_072,
            max_stack_depth,
            readdirplus_enabled,
            passthrough_enabled,
        }
    }

    /// Encode into the 64-byte Linux UAPI `struct fuse_init_out` wire representation.
    pub fn encode(&self) -> [u8; Self::WIRE_SIZE] {
        // Linux UAPI `struct fuse_init_out` (64 bytes):
        //  0..4  major
        //  4..8  minor
        //  8..12 max_readahead
        // 12..16 flags
        // 16..18 max_background
        // 18..20 congestion_threshold
        // 20..24 max_write
        // 24..28 time_gran
        // 28..30 max_pages
        // 30..32 map_alignment
        // 32..36 flags2
        // 36..40 max_stack_depth
        // 40..64 request_timeout + unused
        let mut out = [0u8; Self::WIRE_SIZE];
        out[0..4].copy_from_slice(&self.major.to_le_bytes());
        out[4..8].copy_from_slice(&self.minor.to_le_bytes());
        out[8..12].copy_from_slice(&self.max_readahead.to_le_bytes());
        out[12..16].copy_from_slice(&self.flags.to_le_bytes());
        out[20..24].copy_from_slice(&self.max_write.to_le_bytes());
        out[24..28].copy_from_slice(&1u32.to_le_bytes());
        out[FUSE_INIT_OUT_FLAGS2_OFFSET..FUSE_INIT_OUT_FLAGS2_OFFSET + 4]
            .copy_from_slice(&self.flags2.to_le_bytes());
        out[FUSE_INIT_OUT_MAX_STACK_DEPTH_OFFSET..FUSE_INIT_OUT_MAX_STACK_DEPTH_OFFSET + 4]
            .copy_from_slice(&self.max_stack_depth.to_le_bytes());
        out
    }

    /// Decode a 64-byte Linux UAPI `struct fuse_init_out` payload.
    pub fn decode(payload: &[u8]) -> Result<Self, VfsError> {
        if payload.len() < Self::WIRE_SIZE {
            return Err(VfsError::Protocol(format!(
                "short fuse_init_out: {} < {}",
                payload.len(),
                Self::WIRE_SIZE
            )));
        }
        let flags = read_u32(payload, 12);
        let flags2 = read_u32(payload, FUSE_INIT_OUT_FLAGS2_OFFSET);
        let max_stack_depth = read_u32(payload, FUSE_INIT_OUT_MAX_STACK_DEPTH_OFFSET);
        Ok(Self {
            major: read_u32(payload, 0),
            minor: read_u32(payload, 4),
            max_readahead: read_u32(payload, 8),
            flags,
            flags2,
            max_write: read_u32(payload, 20),
            max_stack_depth,
            readdirplus_enabled: (flags & FUSE_DO_READDIRPLUS) != 0,
            passthrough_enabled: (flags & FUSE_INIT_EXT) != 0
                && (flags2 & FUSE_PASSTHROUGH_FLAG2) != 0,
        })
    }
}

/// Manages `FUSE_PASSTHROUGH` backing-file registrations (`backing_id -> PathBuf`).
#[derive(Debug, Clone)]
pub struct PassthroughBackingTable {
    next_id: u32,
    entries: BTreeMap<u32, PathBuf>,
}

impl Default for PassthroughBackingTable {
    fn default() -> Self {
        Self::new()
    }
}

impl PassthroughBackingTable {
    /// Create an empty backing-file table (monotonic IDs start at `1`).
    pub fn new() -> Self {
        Self {
            next_id: 1,
            entries: BTreeMap::new(),
        }
    }

    /// Register a backing file path and allocate a new non-zero `backing_id`.
    pub fn register_backing(&mut self, path: impl Into<PathBuf>) -> u32 {
        let mut id = self.next_id.max(1);
        while self.entries.contains_key(&id) {
            id = id.wrapping_add(1).max(1);
        }
        self.next_id = id.wrapping_add(1).max(1);
        self.entries.insert(id, path.into());
        id
    }

    /// Register a backing file path under an explicit kernel-assigned non-zero `backing_id`.
    pub fn register_backing_with_id(
        &mut self,
        backing_id: u32,
        path: impl Into<PathBuf>,
    ) -> Result<(), VfsError> {
        if backing_id == 0 {
            return Err(VfsError::InvalidArgument(
                "passthrough backing_id must be non-zero".into(),
            ));
        }
        self.entries.insert(backing_id, path.into());
        if backing_id >= self.next_id {
            self.next_id = backing_id.saturating_add(1);
        }
        Ok(())
    }

    /// Unregister a previously registered `backing_id`, returning its path if present.
    pub fn unregister_backing(&mut self, backing_id: u32) -> Option<PathBuf> {
        self.entries.remove(&backing_id)
    }

    /// Look up the backing file path associated with `backing_id`.
    pub fn lookup_backing(&self, backing_id: u32) -> Option<&Path> {
        self.entries.get(&backing_id).map(PathBuf::as_path)
    }

    /// Number of active backing-file registrations.
    pub fn len(&self) -> usize {
        self.entries.len()
    }

    /// Returns `true` when no backing files are registered.
    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }
}

/// Issue Linux `FUSE_DEV_IOC_BACKING_OPEN` ioctl on a real `/dev/fuse` fd to register
/// `backing_fd` for kernel passthrough I/O. Fails closed on non-Linux or unsupported kernels.
#[cfg_attr(target_os = "linux", allow(unsafe_code, clippy::unnecessary_cast))]
pub fn ioctl_backing_open(dev_fuse_fd: i32, backing_fd: i32) -> Result<u32, VfsError> {
    if dev_fuse_fd < 0 || backing_fd < 0 {
        return Err(VfsError::InvalidArgument(
            "dev_fuse_fd and backing_fd must be non-negative".into(),
        ));
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(VfsError::Unsupported(
            "FUSE_DEV_IOC_BACKING_OPEN is only supported on Linux".into(),
        ))
    }
    #[cfg(target_os = "linux")]
    {
        #[repr(C)]
        struct FuseBackingMap {
            fd: libc::c_int,
            flags: u32,
            padding: u64,
        }
        let map = FuseBackingMap {
            fd: backing_fd,
            flags: 0,
            padding: 0,
        };
        // SAFETY: `map` is a valid stack-allocated `struct fuse_backing_map` matching the
        // Linux 6.9+ UAPI layout; the kernel validates both `dev_fuse_fd` and `map.fd`.
        let rc = unsafe { libc::ioctl(dev_fuse_fd, FUSE_DEV_IOC_BACKING_OPEN as _, &map) };
        if rc > 0 {
            u32::try_from(rc).map_err(|_| {
                VfsError::Protocol(format!("invalid negative backing_id returned: {rc}"))
            })
        } else {
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::ENOSYS) => Err(VfsError::Unsupported(
                    format!("kernel does not support FUSE_DEV_IOC_BACKING_OPEN: {err}"),
                )),
                Some(libc::EPERM | libc::EACCES) => Err(VfsError::PermissionDenied(format!(
                    "FUSE_DEV_IOC_BACKING_OPEN permission denied: {err}"
                ))),
                _ => Err(VfsError::Io(err)),
            }
        }
    }
}

/// Issue Linux `FUSE_DEV_IOC_BACKING_CLOSE` ioctl on a real `/dev/fuse` fd to release
/// a kernel passthrough `backing_id`. Fails closed on non-Linux or unsupported kernels.
#[cfg_attr(target_os = "linux", allow(unsafe_code, clippy::unnecessary_cast))]
pub fn ioctl_backing_close(dev_fuse_fd: i32, backing_id: u32) -> Result<(), VfsError> {
    if dev_fuse_fd < 0 || backing_id == 0 {
        return Err(VfsError::InvalidArgument(
            "dev_fuse_fd must be non-negative and backing_id non-zero".into(),
        ));
    }
    #[cfg(not(target_os = "linux"))]
    {
        Err(VfsError::Unsupported(
            "FUSE_DEV_IOC_BACKING_CLOSE is only supported on Linux".into(),
        ))
    }
    #[cfg(target_os = "linux")]
    {
        // SAFETY: `&backing_id` points to a valid `uint32_t` matching Linux UAPI
        // `FUSE_DEV_IOC_BACKING_CLOSE`; the kernel validates `dev_fuse_fd` and `backing_id`.
        let rc = unsafe { libc::ioctl(dev_fuse_fd, FUSE_DEV_IOC_BACKING_CLOSE as _, &backing_id) };
        if rc == 0 {
            Ok(())
        } else {
            let err = std::io::Error::last_os_error();
            match err.raw_os_error() {
                Some(libc::ENOTTY | libc::EOPNOTSUPP | libc::ENOSYS) => Err(VfsError::Unsupported(
                    format!("kernel does not support FUSE_DEV_IOC_BACKING_CLOSE: {err}"),
                )),
                Some(libc::EPERM | libc::EACCES) => Err(VfsError::PermissionDenied(format!(
                    "FUSE_DEV_IOC_BACKING_CLOSE permission denied: {err}"
                ))),
                _ => Err(VfsError::Io(err)),
            }
        }
    }
}

/// Fixed 40-byte `fuse_in_header` wire struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FuseInHeader {
    pub len: u32,
    pub opcode: u32,
    pub unique: u64,
    pub nodeid: u64,
    pub uid: u32,
    pub gid: u32,
    pub pid: u32,
    pub padding: u32,
}

impl FuseInHeader {
    pub const SIZE: usize = 40;

    pub fn decode(bytes: &[u8]) -> Result<Self, VfsError> {
        if bytes.len() < Self::SIZE {
            return Err(VfsError::Protocol(format!(
                "short fuse_in_header: {} < {}",
                bytes.len(),
                Self::SIZE
            )));
        }
        Ok(Self {
            len: read_u32(bytes, 0),
            opcode: read_u32(bytes, 4),
            unique: read_u64(bytes, 8),
            nodeid: read_u64(bytes, 16),
            uid: read_u32(bytes, 24),
            gid: read_u32(bytes, 28),
            pid: read_u32(bytes, 32),
            padding: read_u32(bytes, 36),
        })
    }

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..4].copy_from_slice(&self.len.to_le_bytes());
        out[4..8].copy_from_slice(&self.opcode.to_le_bytes());
        out[8..16].copy_from_slice(&self.unique.to_le_bytes());
        out[16..24].copy_from_slice(&self.nodeid.to_le_bytes());
        out[24..28].copy_from_slice(&self.uid.to_le_bytes());
        out[28..32].copy_from_slice(&self.gid.to_le_bytes());
        out[32..36].copy_from_slice(&self.pid.to_le_bytes());
        out[36..40].copy_from_slice(&self.padding.to_le_bytes());
        out
    }
}

/// Fixed 16-byte `fuse_out_header` wire struct.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FuseOutHeader {
    pub len: u32,
    pub error: i32,
    pub unique: u64,
}

impl FuseOutHeader {
    pub const SIZE: usize = 16;

    pub fn decode(bytes: &[u8]) -> Result<Self, VfsError> {
        if bytes.len() < Self::SIZE {
            return Err(VfsError::Protocol("short fuse_out_header".into()));
        }
        let error = match bytes.get(4..8) {
            Some(&[b0, b1, b2, b3]) => i32::from_le_bytes([b0, b1, b2, b3]),
            _ => 0,
        };
        Ok(Self {
            len: read_u32(bytes, 0),
            error,
            unique: read_u64(bytes, 8),
        })
    }

    pub fn encode(&self) -> [u8; Self::SIZE] {
        let mut out = [0u8; Self::SIZE];
        out[0..4].copy_from_slice(&self.len.to_le_bytes());
        out[4..8].copy_from_slice(&self.error.to_le_bytes());
        out[8..16].copy_from_slice(&self.unique.to_le_bytes());
        out
    }
}

/// True iff Linux `/dev/fuse` character device exists and is accessible.
pub fn dev_fuse_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open("/dev/fuse")
            .is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

fn vfs_err_to_errno(err: &VfsError) -> i32 {
    match err {
        VfsError::NotFound(_) => FUSE_ENOENT,
        VfsError::AlreadyExists(_) => FUSE_EEXIST,
        VfsError::NotDirectory(_) => FUSE_ENOTDIR,
        VfsError::IsDirectory(_) => FUSE_EISDIR,
        VfsError::DirectoryNotEmpty(_) => FUSE_ENOTEMPTY,
        VfsError::Unsupported(_) => FUSE_ENOSYS,
        VfsError::PermissionDenied(_) => FUSE_EACCES,
        VfsError::InvalidArgument(_) => FUSE_EINVAL,
        VfsError::Protocol(_)
        | VfsError::Kinetic(_)
        | VfsError::Repo(_)
        | VfsError::Object(_)
        | VfsError::Oid(_)
        | VfsError::Io(_) => FUSE_EIO,
    }
}

/// Decode one FUSE v7 request frame, execute it against `VirtualTreeFs`, and return
/// the encoded FUSE v7 response frame (empty `Vec` for `FUSE_FORGET`, which has no reply).
pub fn dispatch_fuse_frame(
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    frame: &[u8],
) -> Result<Vec<u8>, VfsError> {
    let hdr = FuseInHeader::decode(frame)?;
    let frame_len = hdr.len as usize;
    if frame_len < FuseInHeader::SIZE || frame_len > frame.len() {
        return Err(VfsError::Protocol(format!(
            "invalid fuse_in_header length: hdr.len={frame_len}, frame.len={}",
            frame.len()
        )));
    }
    let body = &frame[FuseInHeader::SIZE..frame_len];

    match hdr.opcode {
        FUSE_INIT => {
            let negotiated = FuseInitNegotiation::negotiate(body);
            Ok(encode_ok(hdr.unique, &negotiated.encode()))
        }
        FUSE_LOOKUP => {
            let name_bytes = body.split(|&b| b == 0).next().unwrap_or(&[]);
            let Ok(name) = std::str::from_utf8(name_bytes) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.lookup(repo, hdr.nodeid, name) {
                Ok(attr) => Ok(encode_ok(hdr.unique, &encode_entry_out(&attr))),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_FORGET => {
            // `fuse_forget_in`: nlookup(8); FUSE v7 ABI specifies zero-byte response.
            if body.len() < 8 {
                return Err(VfsError::Protocol(format!(
                    "short fuse_forget_in: {} < 8",
                    body.len()
                )));
            }
            let nlookup = read_u64(body, 0);
            fs.forget(hdr.nodeid, nlookup);
            Ok(Vec::new())
        }
        FUSE_GETATTR => match fs.getattr(repo, hdr.nodeid) {
            Ok(attr) => Ok(encode_ok(hdr.unique, &encode_attr_out(&attr))),
            Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
        },
        FUSE_SETATTR => {
            // `fuse_setattr_in` (88 bytes): valid(0..4), size(16..24), mode(68..72).
            if body.len() < 88 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let valid = read_u32(body, 0);
            let size = if valid & FATTR_SIZE != 0 {
                Some(read_u64(body, 16))
            } else {
                None
            };
            let mode = if valid & FATTR_MODE != 0 {
                Some(read_u32(body, 68))
            } else {
                None
            };
            match fs.setattr(repo, hdr.nodeid, size, mode) {
                Ok(attr) => Ok(encode_ok(hdr.unique, &encode_attr_out(&attr))),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_READLINK => match fs.readlink(repo, hdr.nodeid) {
            Ok(target) => Ok(encode_ok(hdr.unique, &target)),
            Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
        },
        FUSE_SYMLINK => {
            // Payload: `name\0target\0`.
            let Some((name, target)) = parse_two_cstrs_bytes(body) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.symlink(repo, hdr.nodeid, name, target) {
                Ok(attr) => Ok(encode_ok(hdr.unique, &encode_entry_out(&attr))),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_MKDIR => {
            // `fuse_mkdir_in` (8 bytes): mode(4), umask(4), followed by `name\0`.
            if body.len() <= 8 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let Some(name) = parse_cstr_utf8(&body[8..]) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.mkdir(repo, hdr.nodeid, name) {
                Ok(attr) => Ok(encode_ok(hdr.unique, &encode_entry_out(&attr))),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_UNLINK => {
            let Some(name) = parse_cstr_utf8(body) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.unlink(repo, hdr.nodeid, name) {
                Ok(()) => Ok(encode_ok(hdr.unique, &[])),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_RMDIR => {
            let Some(name) = parse_cstr_utf8(body) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.rmdir(repo, hdr.nodeid, name) {
                Ok(()) => Ok(encode_ok(hdr.unique, &[])),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_RENAME => {
            // `fuse_rename_in` (8 bytes): newdir(8), followed by `oldname\0newname\0`.
            if body.len() <= 8 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let newdir = read_u64(body, 0);
            let Some((old_name, new_name_bytes)) = parse_two_cstrs_bytes(&body[8..]) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            let Ok(new_name) = std::str::from_utf8(new_name_bytes) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.rename(repo, hdr.nodeid, old_name, newdir, new_name) {
                Ok(()) => Ok(encode_ok(hdr.unique, &[])),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_OPEN => match fs.open_file(repo, hdr.nodeid) {
            Ok(fh) => Ok(encode_ok(hdr.unique, &encode_open_out(fh))),
            Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
        },
        FUSE_READ => {
            if body.len() < 20 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let offset = read_u64(body, 8);
            let size = read_u32(body, 16) as usize;
            match fs.read(repo, hdr.nodeid, offset, size) {
                Ok(data) => Ok(encode_ok(hdr.unique, &data)),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_WRITE => {
            // `fuse_write_in` (40 bytes): fh(8), offset(8), size(4), write_flags(4), lock_owner(8), flags(4), pad(4)
            if body.len() < 40 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let offset = read_u64(body, 8);
            let size = read_u32(body, 16) as usize;
            if size > body.len().saturating_sub(40) {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let data = &body[40..40 + size];
            match fs.write(repo, hdr.nodeid, offset, data) {
                Ok(written) => {
                    let mut payload = [0u8; 8];
                    let written_u32 = u32::try_from(written).unwrap_or(u32::MAX);
                    payload[0..4].copy_from_slice(&written_u32.to_le_bytes());
                    Ok(encode_ok(hdr.unique, &payload))
                }
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_STATFS => {
            let st = fs.statfs();
            Ok(encode_ok(hdr.unique, &encode_statfs_out(&st)))
        }
        FUSE_FSYNC => {
            // `fuse_fsync_in` (16 bytes): fh(8), fsync_flags(4), padding(4).
            if body.len() < 16 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let datasync = (read_u32(body, 8) & 1) != 0;
            match fs.fsync(repo, hdr.nodeid, datasync) {
                Ok(()) => Ok(encode_ok(hdr.unique, &[])),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_GETXATTR => {
            // `fuse_getxattr_in` (8 bytes): size(4), padding(4), followed by `name\0`.
            if body.len() <= 8 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let size = read_u32(body, 0) as usize;
            let Some(name) = parse_cstr_utf8(&body[8..]) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.getxattr(repo, hdr.nodeid, name) {
                Ok(val) => {
                    if size == 0 {
                        Ok(encode_ok(hdr.unique, &encode_getxattr_out(val.len())))
                    } else if size < val.len() {
                        Ok(encode_err(hdr.unique, FUSE_ERANGE))
                    } else {
                        Ok(encode_ok(hdr.unique, &val))
                    }
                }
                Err(VfsError::NotFound(msg)) if msg.starts_with("xattr:") => {
                    Ok(encode_err(hdr.unique, FUSE_ENODATA))
                }
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_LISTXATTR => {
            // `fuse_getxattr_in` (8 bytes): size(4), padding(4).
            if body.len() < 8 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let size = read_u32(body, 0) as usize;
            match fs.listxattr(repo, hdr.nodeid) {
                Ok(names) => {
                    let mut raw = Vec::new();
                    for name in names {
                        raw.extend_from_slice(name.as_bytes());
                        raw.push(0);
                    }
                    if size == 0 {
                        Ok(encode_ok(hdr.unique, &encode_getxattr_out(raw.len())))
                    } else if size < raw.len() {
                        Ok(encode_err(hdr.unique, FUSE_ERANGE))
                    } else {
                        Ok(encode_ok(hdr.unique, &raw))
                    }
                }
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_FLUSH => {
            // `fuse_flush_in` (24 bytes): fh(8), unused(4), padding(4), lock_owner(8).
            if body.len() < 24 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let fh = read_u64(body, 0);
            match fs.flush_file(hdr.nodeid, fh) {
                Ok(()) => Ok(encode_ok(hdr.unique, &[])),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_RELEASE => {
            // `fuse_release_in` (24 bytes): fh(8), flags(4), release_flags(4), lock_owner(8).
            if body.len() < 24 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let fh = read_u64(body, 0);
            match fs.release_file(hdr.nodeid, fh) {
                Ok(()) => Ok(encode_ok(hdr.unique, &[])),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_ACCESS => {
            // `fuse_access_in` (8 bytes): mask(4), padding(4).
            if body.len() < 8 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let mask = read_u32(body, 0);
            match fs.access(repo, hdr.nodeid, mask) {
                Ok(()) => Ok(encode_ok(hdr.unique, &[])),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_CREATE => {
            // `fuse_create_in` (16 bytes): flags(4), mode(4), umask(4), open_flags(4), followed by `name\0`.
            if body.len() <= 16 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let mode = read_u32(body, 4);
            let Some(name) = parse_cstr_utf8(&body[16..]) else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.create(repo, hdr.nodeid, name, mode) {
                Ok((attr, fh)) => {
                    let mut payload = Vec::with_capacity(144);
                    payload.extend_from_slice(&encode_entry_out(&attr));
                    payload.extend_from_slice(&encode_open_out(fh));
                    Ok(encode_ok(hdr.unique, &payload))
                }
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_FALLOCATE => {
            // `fuse_fallocate_in` (32 bytes): fh(8), offset(8), length(8), mode(4), padding(4).
            if body.len() < 32 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let offset = read_u64(body, 8);
            let length = read_u64(body, 16);
            let mode = read_u32(body, 24);
            match fs.fallocate(repo, hdr.nodeid, mode, offset, length) {
                Ok(()) => Ok(encode_ok(hdr.unique, &[])),
                Err(VfsError::Unsupported(_)) => Ok(encode_err(hdr.unique, FUSE_EOPNOTSUPP)),
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_READDIR => {
            let (offset, max_size) = if body.is_empty() {
                (0u64, None)
            } else if body.len() >= 20 {
                (read_u64(body, 8), Some(read_u32(body, 16) as usize))
            } else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.readdir(repo, hdr.nodeid) {
                Ok(entries) => {
                    let start = usize::try_from(offset).unwrap_or(usize::MAX);
                    let mut buf = Vec::new();
                    for (idx, e) in entries.iter().enumerate().skip(start) {
                        let name_b = e.name.as_bytes();
                        let raw_len = 24usize.saturating_add(name_b.len());
                        let padded_len = (raw_len.saturating_add(7)) & !7;
                        if let Some(limit) = max_size
                            && buf.len().saturating_add(padded_len) > limit
                        {
                            break;
                        }
                        buf.extend_from_slice(&e.ino.to_le_bytes());
                        buf.extend_from_slice(&((idx as u64) + 1).to_le_bytes());
                        buf.extend_from_slice(&(name_b.len() as u32).to_le_bytes());
                        buf.extend_from_slice(&dirent_dtype(e.kind).to_le_bytes());
                        buf.extend_from_slice(name_b);
                        let pad = padded_len.saturating_sub(raw_len);
                        buf.resize(buf.len() + pad, 0);
                    }
                    Ok(encode_ok(hdr.unique, &buf))
                }
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_READDIRPLUS => {
            // `fuse_read_in`: fh(8), offset(8), size(4), ...
            // Reply: packed `fuse_direntplus` records (`fuse_entry_out` 128B + `fuse_dirent` 24B + name, 8-byte aligned).
            let (offset, max_size) = if body.is_empty() {
                (0u64, None)
            } else if body.len() >= 20 {
                (read_u64(body, 8), Some(read_u32(body, 16) as usize))
            } else {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            };
            match fs.readdir(repo, hdr.nodeid) {
                Ok(entries) => {
                    let start = usize::try_from(offset).unwrap_or(usize::MAX);
                    let mut buf = Vec::new();
                    for (idx, e) in entries.iter().enumerate().skip(start) {
                        let name_b = e.name.as_bytes();
                        let raw_len = 152usize.saturating_add(name_b.len());
                        let padded_len = (raw_len.saturating_add(7)) & !7;
                        if let Some(limit) = max_size
                            && buf.len().saturating_add(padded_len) > limit
                        {
                            break;
                        }
                        let attr = match fs.lookup(repo, hdr.nodeid, &e.name) {
                            Ok(attr) => attr,
                            Err(err) => return Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
                        };
                        buf.extend_from_slice(&encode_entry_out(&attr));
                        buf.extend_from_slice(&attr.ino.to_le_bytes());
                        buf.extend_from_slice(&((idx as u64) + 1).to_le_bytes());
                        buf.extend_from_slice(&(name_b.len() as u32).to_le_bytes());
                        buf.extend_from_slice(&dirent_dtype(attr.kind).to_le_bytes());
                        buf.extend_from_slice(name_b);
                        let pad = padded_len.saturating_sub(raw_len);
                        buf.resize(buf.len() + pad, 0);
                    }
                    Ok(encode_ok(hdr.unique, &buf))
                }
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        FUSE_LSEEK => {
            // `fuse_lseek_in` (24 bytes): fh(8), offset(8), whence(4), padding(4).
            if body.len() < 24 {
                return Ok(encode_err(hdr.unique, FUSE_EINVAL));
            }
            let offset = read_u64(body, 8);
            let whence = read_u32(body, 16);
            match fs.lseek(repo, hdr.nodeid, offset, whence) {
                Ok(new_offset) => Ok(encode_ok(hdr.unique, &new_offset.to_le_bytes())),
                Err(VfsError::NotFound(msg)) if msg.starts_with("ENXIO:") => {
                    Ok(encode_err(hdr.unique, FUSE_ENXIO))
                }
                Err(err) => Ok(encode_err(hdr.unique, vfs_err_to_errno(&err))),
            }
        }
        _ => Ok(encode_err(hdr.unique, FUSE_ENOSYS)),
    }
}

/// Pure-Rust streaming FUSE v7 session loop over arbitrary `Read` / `Write` channels
/// (pipes, sockets, in-memory cursors). Returns total frames processed before clean EOF
/// or `max_frames`.
pub fn serve_fuse_stream<R: Read, W: Write>(
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    reader: &mut R,
    writer: &mut W,
    max_frames: Option<usize>,
) -> Result<usize, VfsError> {
    let mut processed = 0usize;
    loop {
        if let Some(limit) = max_frames
            && processed >= limit
        {
            break;
        }

        let mut hdr_buf = [0u8; FuseInHeader::SIZE];
        let mut filled = 0usize;
        while filled < FuseInHeader::SIZE {
            match reader.read(&mut hdr_buf[filled..]) {
                Ok(0) => {
                    if filled == 0 {
                        return Ok(processed);
                    }
                    return Err(VfsError::Protocol(format!(
                        "truncated fuse_in_header at EOF: {filled} < {}",
                        FuseInHeader::SIZE
                    )));
                }
                Ok(n) => filled += n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => return Err(VfsError::Io(e)),
            }
        }

        let hdr = FuseInHeader::decode(&hdr_buf)?;
        let frame_len = hdr.len as usize;
        if !(FuseInHeader::SIZE..=MAX_FUSE_FRAME_BYTES).contains(&frame_len) {
            return Err(VfsError::Protocol(format!(
                "fuse frame length out of bounds: {frame_len} (allowed {}..={MAX_FUSE_FRAME_BYTES})",
                FuseInHeader::SIZE
            )));
        }

        let mut frame = vec![0u8; frame_len];
        frame[..FuseInHeader::SIZE].copy_from_slice(&hdr_buf);
        if frame_len > FuseInHeader::SIZE {
            reader
                .read_exact(&mut frame[FuseInHeader::SIZE..])
                .map_err(|e| {
                    if e.kind() == std::io::ErrorKind::UnexpectedEof {
                        VfsError::Protocol(format!(
                            "truncated fuse frame body: expected {} bytes",
                            frame_len - FuseInHeader::SIZE
                        ))
                    } else {
                        VfsError::Io(e)
                    }
                })?;
        }

        let response = dispatch_fuse_frame(fs, repo, &frame)?;
        if !response.is_empty() {
            writer.write_all(&response)?;
            writer.flush()?;
        }
        processed += 1;
    }
    Ok(processed)
}

/// Pure-Rust Linux `/dev/fuse` character-device session loop (zero `libfuse`, zero `unsafe`).
///
/// Fails closed cleanly with `VfsError::Unsupported` on non-Linux platforms, or
/// `VfsError::NotFound` / `VfsError::PermissionDenied` when the device path is absent or
/// inaccessible. Terminates cleanly on EOF, kernel unmount (`ENODEV`), or `max_frames`.
pub fn serve_dev_fuse_fd(
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    dev_fuse_path: &Path,
    max_frames: Option<usize>,
) -> Result<usize, VfsError> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (fs, repo, dev_fuse_path, max_frames);
        Err(VfsError::Unsupported(
            "Linux /dev/fuse kernel device is only supported on Linux hosts".into(),
        ))
    }

    #[cfg(target_os = "linux")]
    {
        let dev = std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .open(dev_fuse_path)
            .map_err(|e| match e.kind() {
                std::io::ErrorKind::NotFound => {
                    VfsError::NotFound(dev_fuse_path.display().to_string())
                }
                std::io::ErrorKind::PermissionDenied => {
                    VfsError::PermissionDenied(dev_fuse_path.display().to_string())
                }
                _ => VfsError::Io(e),
            })?;
        serve_dev_fuse_file(fs, repo, dev, max_frames)
    }
}

/// Serve a mounted Linux `/dev/fuse` [`std::fs::File`] handle directly using whole-message
/// kernel buffer reads until EOF, kernel unmount (`ENODEV`), or `max_frames`.
pub fn serve_dev_fuse_file(
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    #[cfg_attr(not(target_os = "linux"), allow(unused_mut))] mut dev: std::fs::File,
    max_frames: Option<usize>,
) -> Result<usize, VfsError> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = (fs, repo, &mut dev, max_frames);
        Err(VfsError::Unsupported(
            "Linux /dev/fuse kernel device is only supported on Linux hosts".into(),
        ))
    }

    #[cfg(target_os = "linux")]
    {
        const DEV_FUSE_BUF_BYTES: usize = 135_168; // 128 KiB payload + header overhead.
        const LINUX_ENOENT: i32 = 2;
        const LINUX_ENODEV: i32 = 19;

        let mut buf = vec![0u8; DEV_FUSE_BUF_BYTES];
        let mut processed = 0usize;
        'session: loop {
            if let Some(limit) = max_frames
                && processed >= limit
            {
                break;
            }
            let n = match dev.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => n,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) if e.raw_os_error() == Some(LINUX_ENODEV) => break,
                Err(e) if e.raw_os_error() == Some(LINUX_ENOENT) => continue,
                Err(e) => return Err(VfsError::Io(e)),
            };
            let response = dispatch_fuse_frame(fs, repo, &buf[..n])?;
            if !response.is_empty() {
                loop {
                    match dev.write(&response) {
                        Ok(written) if written == response.len() => break,
                        Ok(written) => {
                            return Err(VfsError::Protocol(format!(
                                "short write to fuse device: {written} < {}",
                                response.len()
                            )));
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(e) if e.raw_os_error() == Some(LINUX_ENODEV) => break 'session,
                        Err(e) if e.raw_os_error() == Some(LINUX_ENOENT) => break,
                        Err(e) => return Err(VfsError::Io(e)),
                    }
                }
            }
            processed += 1;
        }
        Ok(processed)
    }
}

/// Configuration for mounting a Linux FUSE v7 filesystem via `fusermount3` or `mount(2)`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LinuxMountConfig {
    pub mountpoint: PathBuf,
    pub fsname: String,
    pub allow_other: bool,
    pub read_only: bool,
}

/// Active Linux `/dev/fuse` mount handle holding the mountpoint path and kernel device file.
#[derive(Debug)]
pub struct MountedFuseHandle {
    mountpoint: PathBuf,
    #[cfg(target_os = "linux")]
    dev_fuse: std::fs::File,
}

impl MountedFuseHandle {
    /// Mounted directory path associated with this handle.
    pub fn mountpoint(&self) -> &Path {
        &self.mountpoint
    }

    /// Borrow the underlying `/dev/fuse` character device file on Linux.
    #[cfg(target_os = "linux")]
    pub fn dev_fuse_file(&self) -> &std::fs::File {
        &self.dev_fuse
    }

    /// Mutably borrow the underlying `/dev/fuse` character device file on Linux.
    #[cfg(target_os = "linux")]
    pub fn dev_fuse_file_mut(&mut self) -> &mut std::fs::File {
        &mut self.dev_fuse
    }

    /// Consume the handle and return the owned `/dev/fuse` file on Linux.
    #[cfg(target_os = "linux")]
    pub fn into_dev_fuse_file(self) -> std::fs::File {
        self.dev_fuse
    }
}

/// Mount a pure-Rust Linux `/dev/fuse` session on `cfg.mountpoint` (zero `libfuse`).
///
/// On Linux:
/// 1. Validates `cfg.mountpoint` is an existing directory and `cfg.fsname` is safe.
/// 2. Attempts `fusermount3` with an `AF_UNIX` `socketpair` passed via `_FUSE_COMMFD`
///    and receives the mounted `/dev/fuse` descriptor via `recvmsg(SCM_RIGHTS)`.
/// 3. Falls back to opening `/dev/fuse` directly and calling `mount(2)` (`fuse.arks`) if
///    `fusermount3` is absent.
/// 4. Fails closed with an honest host-gated `PermissionDenied` or `Unsupported` error in
///    unprivileged containers.
///
/// On non-Linux platforms, fails closed with `VfsError::Unsupported`.
pub fn mount_dev_fuse_linux(cfg: &LinuxMountConfig) -> Result<MountedFuseHandle, VfsError> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = cfg;
        Err(VfsError::Unsupported(
            "Linux /dev/fuse mount is only supported on Linux".into(),
        ))
    }

    #[cfg(target_os = "linux")]
    {
        if !cfg.mountpoint.exists() {
            return Err(VfsError::NotFound(cfg.mountpoint.display().to_string()));
        }
        if !cfg.mountpoint.is_dir() {
            return Err(VfsError::NotDirectory(cfg.mountpoint.display().to_string()));
        }
        if cfg.fsname.is_empty() || cfg.fsname.contains('\0') || cfg.fsname.contains(',') {
            return Err(VfsError::InvalidArgument(format!(
                "invalid FUSE fsname `{}`",
                cfg.fsname
            )));
        }

        let mut opts = format!("fsname={},subtype=arks", cfg.fsname);
        if cfg.allow_other {
            opts.push_str(",allow_other");
        }
        if cfg.read_only {
            opts.push_str(",ro");
        }

        match try_mount_via_fusermount3(&cfg.mountpoint, &opts) {
            Ok(dev_fuse) => Ok(MountedFuseHandle {
                mountpoint: cfg.mountpoint.clone(),
                dev_fuse,
            }),
            Err(Fusermount3Attempt::NotInstalled) => try_direct_mount_dev_fuse(cfg),
            Err(Fusermount3Attempt::Failed(err)) => Err(err),
        }
    }
}

/// Unmount a Linux FUSE mountpoint using `fusermount3 -u` with fallback to `umount2(MNT_DETACH)`.
///
/// Fails closed with `VfsError::Unsupported` on non-Linux hosts.
pub fn unmount_fuse_path(mountpoint: &Path) -> Result<(), VfsError> {
    #[cfg(not(target_os = "linux"))]
    {
        let _ = mountpoint;
        Err(VfsError::Unsupported(
            "Linux FUSE unmount is only supported on Linux".into(),
        ))
    }

    #[cfg(target_os = "linux")]
    {
        use std::process::{Command, Stdio};

        if let Ok(output) = Command::new("fusermount3")
            .arg("-u")
            .arg(mountpoint)
            .stdin(Stdio::null())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .output()
            && output.status.success()
        {
            return Ok(());
        }

        linux_umount2_detach(mountpoint)
    }
}

#[cfg(target_os = "linux")]
enum Fusermount3Attempt {
    NotInstalled,
    Failed(VfsError),
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn try_mount_via_fusermount3(
    mountpoint: &Path,
    opts: &str,
) -> Result<std::fs::File, Fusermount3Attempt> {
    use std::os::fd::AsRawFd;
    use std::os::unix::process::CommandExt;
    use std::process::{Command, Stdio};

    let (parent_fd, child_fd) =
        linux_unix_socketpair().map_err(|e| Fusermount3Attempt::Failed(VfsError::Io(e)))?;

    let child_raw_fd = child_fd.as_raw_fd();
    let mut cmd = Command::new("fusermount3");
    cmd.env("_FUSE_COMMFD", child_raw_fd.to_string())
        .arg("-o")
        .arg(opts)
        .arg("--")
        .arg(mountpoint)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: `pre_exec` performs only a single async-signal-safe `fcntl(F_SETFD, 0)` call on
    // `child_raw_fd` inside the forked child before `exec` so unrelated concurrent spawns in
    // the parent never inherit `child_fd`.
    unsafe {
        cmd.pre_exec(move || {
            if libc::fcntl(child_raw_fd, libc::F_SETFD, 0) != 0 {
                return Err(std::io::Error::last_os_error());
            }
            Ok(())
        });
    }
    let child = match cmd.spawn() {
        Ok(child) => child,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(Fusermount3Attempt::NotInstalled);
        }
        Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {
            return Err(Fusermount3Attempt::Failed(VfsError::PermissionDenied(
                format!("host-gated: unable to execute fusermount3: {e}"),
            )));
        }
        Err(e) => return Err(Fusermount3Attempt::Failed(VfsError::Io(e))),
    };

    // Close the child end in the parent immediately so `recvmsg` sees EOF if `fusermount3`
    // exits early without passing a `/dev/fuse` descriptor.
    drop(child_fd);

    let recv_res = linux_recv_fd_scm_rights(parent_fd.as_raw_fd());
    drop(parent_fd);

    let output = child.wait_with_output();
    match (recv_res, output) {
        (Ok(dev_fuse), Ok(out)) if out.status.success() => Ok(dev_fuse),
        (_, Ok(out)) => {
            let stderr = String::from_utf8_lossy(&out.stderr).trim().to_string();
            let lower = stderr.to_ascii_lowercase();
            let detail = if stderr.is_empty() {
                format!("fusermount3 exited with status {}", out.status)
            } else {
                stderr
            };
            if lower.contains("permission") || lower.contains("not permitted") {
                Err(Fusermount3Attempt::Failed(VfsError::PermissionDenied(
                    format!("host-gated: {detail}"),
                )))
            } else {
                Err(Fusermount3Attempt::Failed(VfsError::Unsupported(format!(
                    "host-gated: {detail}"
                ))))
            }
        }
        (Err(e), Err(_)) => Err(Fusermount3Attempt::Failed(e)),
        (Ok(_), Err(wait_err)) => Err(Fusermount3Attempt::Failed(VfsError::Io(wait_err))),
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_unix_socketpair() -> std::io::Result<(std::os::fd::OwnedFd, std::os::fd::OwnedFd)> {
    use std::os::fd::{FromRawFd, OwnedFd};

    let mut fds = [-1 as libc::c_int; 2];
    // SAFETY: `fds` is a valid 2-element `c_int` array; `SOCK_CLOEXEC` atomically marks both
    // descriptors close-on-exec so concurrent spawns cannot inherit either end.
    let rc = unsafe {
        libc::socketpair(
            libc::AF_UNIX,
            libc::SOCK_STREAM | libc::SOCK_CLOEXEC,
            0,
            fds.as_mut_ptr(),
        )
    };
    if rc != 0 {
        return Err(std::io::Error::last_os_error());
    }
    // SAFETY: `socketpair(2)` succeeded and returned two freshly opened valid file descriptors.
    let parent_fd = unsafe { OwnedFd::from_raw_fd(fds[0]) };
    // SAFETY: `fds[1]` is a valid descriptor from `socketpair(2)` owned exclusively here.
    let child_fd = unsafe { OwnedFd::from_raw_fd(fds[1]) };

    Ok((parent_fd, child_fd))
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code, clippy::unnecessary_cast)]
fn linux_recv_fd_scm_rights(sock_fd: i32) -> Result<std::fs::File, VfsError> {
    use std::mem::{size_of, zeroed};
    use std::os::fd::FromRawFd;

    #[repr(C)]
    union CmsgStorage {
        _align: libc::cmsghdr,
        buf: [u8; 64],
    }

    let mut data_byte = [0u8; 1];
    let mut iov = libc::iovec {
        iov_base: data_byte.as_mut_ptr().cast(),
        iov_len: data_byte.len(),
    };
    let mut cmsg_storage = CmsgStorage { buf: [0u8; 64] };
    // SAFETY: `CMSG_SPACE` is a pure size calculation for one `c_int` file descriptor.
    let cmsg_space = unsafe { libc::CMSG_SPACE(size_of::<libc::c_int>() as u32) };
    if (cmsg_space as usize) > size_of::<CmsgStorage>() {
        return Err(VfsError::Protocol(
            "SCM_RIGHTS control buffer overflow".into(),
        ));
    }

    // SAFETY: Zero-initializing `libc::msghdr` avoids private padding fields differing between
    // glibc and musl; all active fields are initialized immediately below.
    let mut msg: libc::msghdr = unsafe { zeroed() };
    msg.msg_iov = &mut iov;
    msg.msg_iovlen = 1 as _;
    // SAFETY: `cmsg_storage.buf` is valid writable storage aligned for `cmsghdr`.
    msg.msg_control = unsafe { cmsg_storage.buf.as_mut_ptr().cast() };
    msg.msg_controllen = cmsg_space as _;

    // Retry on `EINTR` so signals never abort descriptor handoff and leak a mounted session.
    let n = loop {
        // SAFETY: `sock_fd` is a valid AF_UNIX stream socket owned by caller, and `msg` points to
        // valid stack-allocated `iovec` and aligned control buffers.
        let rc = unsafe { libc::recvmsg(sock_fd, &mut msg, libc::MSG_CMSG_CLOEXEC) };
        if rc < 0 {
            let err = std::io::Error::last_os_error();
            if err.kind() == std::io::ErrorKind::Interrupted {
                continue;
            }
            return Err(VfsError::Io(err));
        }
        break rc;
    };
    if n == 0 {
        return Err(VfsError::Unsupported(
            "host-gated: fusermount3 closed communication socket without passing /dev/fuse fd"
                .into(),
        ));
    }
    if (msg.msg_flags & libc::MSG_CTRUNC) != 0 {
        return Err(VfsError::Protocol(
            "SCM_RIGHTS control message truncated by kernel".into(),
        ));
    }

    // SAFETY: `msg` was populated by a successful `recvmsg` call.
    let cmsg = unsafe { libc::CMSG_FIRSTHDR(&msg) };
    if cmsg.is_null() {
        return Err(VfsError::Protocol(
            "missing SCM_RIGHTS control message from fusermount3".into(),
        ));
    }
    // SAFETY: `cmsg` is non-null and within `msg.msg_control` bounds validated by `CMSG_FIRSTHDR`.
    let (level, ty, len) = unsafe {
        (
            (*cmsg).cmsg_level,
            (*cmsg).cmsg_type,
            (*cmsg).cmsg_len as usize,
        )
    };
    // SAFETY: `CMSG_LEN` is a pure size calculation for `0` and `1` `c_int` entries.
    let base_hdr = unsafe { libc::CMSG_LEN(0) } as usize;
    let needed = unsafe { libc::CMSG_LEN(size_of::<libc::c_int>() as u32) } as usize;
    if level != libc::SOL_SOCKET || ty != libc::SCM_RIGHTS || len < needed {
        return Err(VfsError::Protocol(
            "unexpected control message from fusermount3".into(),
        ));
    }
    // SAFETY: `len >= CMSG_LEN(sizeof(c_int))` guarantees `CMSG_DATA(cmsg)` holds at least 1 `c_int`.
    let data_ptr = unsafe { libc::CMSG_DATA(cmsg) };
    let received_fd = unsafe { std::ptr::read_unaligned(data_ptr.cast::<libc::c_int>()) };
    let fd_count = len.saturating_sub(base_hdr) / size_of::<libc::c_int>();
    for idx in 1..fd_count {
        // SAFETY: `idx * size_of::<c_int>()` lies within the received `cmsg_len` payload.
        let extra_fd = unsafe {
            std::ptr::read_unaligned(
                data_ptr
                    .add(idx * size_of::<libc::c_int>())
                    .cast::<libc::c_int>(),
            )
        };
        if extra_fd >= 0 {
            // SAFETY: `extra_fd` was received via `SCM_RIGHTS` and is unused.
            unsafe {
                libc::close(extra_fd);
            }
        }
    }
    if received_fd < 0 {
        return Err(VfsError::Protocol(
            "fusermount3 passed invalid negative /dev/fuse fd".into(),
        ));
    }
    // SAFETY: `received_fd` is a freshly received open `/dev/fuse` file descriptor owned by us.
    Ok(unsafe { std::fs::File::from_raw_fd(received_fd) })
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn try_direct_mount_dev_fuse(cfg: &LinuxMountConfig) -> Result<MountedFuseHandle, VfsError> {
    use std::ffi::CString;
    use std::os::fd::AsRawFd;
    use std::os::unix::ffi::OsStrExt;

    let dev_fuse = std::fs::OpenOptions::new()
        .read(true)
        .write(true)
        .open("/dev/fuse")
        .map_err(|e| match e.kind() {
            std::io::ErrorKind::NotFound => {
                VfsError::Unsupported("host-gated: /dev/fuse unavailable".into())
            }
            std::io::ErrorKind::PermissionDenied => {
                VfsError::PermissionDenied("host-gated: /dev/fuse permission denied".into())
            }
            _ => VfsError::Io(e),
        })?;

    // SAFETY: `getuid`/`getgid` have no preconditions and always succeed.
    let (uid, gid) = unsafe { (libc::getuid(), libc::getgid()) };
    let mut data = format!(
        "fd={},rootmode=40000,user_id={uid},group_id={gid}",
        dev_fuse.as_raw_fd()
    );
    if cfg.allow_other {
        data.push_str(",allow_other");
    }

    let c_source = CString::new(cfg.fsname.as_str())
        .map_err(|_| VfsError::InvalidArgument("NUL byte in FUSE fsname".into()))?;
    let c_target = CString::new(cfg.mountpoint.as_os_str().as_bytes())
        .map_err(|_| VfsError::InvalidArgument("NUL byte in mountpoint path".into()))?;
    let c_fstype = CString::new("fuse.arks")
        .map_err(|_| VfsError::InvalidArgument("invalid fstype".into()))?;
    let c_data = CString::new(data)
        .map_err(|_| VfsError::InvalidArgument("NUL byte in FUSE mount options".into()))?;

    let mut flags = libc::MS_NOSUID | libc::MS_NODEV;
    if cfg.read_only {
        flags |= libc::MS_RDONLY;
    }

    // SAFETY: All four C string pointers are valid NUL-terminated buffers alive across `mount(2)`.
    let rc = unsafe {
        libc::mount(
            c_source.as_ptr(),
            c_target.as_ptr(),
            c_fstype.as_ptr(),
            flags,
            c_data.as_ptr().cast(),
        )
    };
    if rc == 0 {
        Ok(MountedFuseHandle {
            mountpoint: cfg.mountpoint.clone(),
            dev_fuse,
        })
    } else {
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EPERM | libc::EACCES) => Err(VfsError::PermissionDenied(format!(
                "host-gated: mount(2) fuse.arks denied: {err}"
            ))),
            Some(libc::ENODEV | libc::ENOSYS) => Err(VfsError::Unsupported(format!(
                "host-gated: kernel FUSE mount unsupported: {err}"
            ))),
            _ => Err(VfsError::Io(err)),
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_umount2_detach(mountpoint: &Path) -> Result<(), VfsError> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_target = CString::new(mountpoint.as_os_str().as_bytes())
        .map_err(|_| VfsError::InvalidArgument("NUL byte in unmount path".into()))?;
    // SAFETY: `c_target` is a valid NUL-terminated C string.
    let rc = unsafe { libc::umount2(c_target.as_ptr(), libc::MNT_DETACH) };
    if rc == 0 {
        Ok(())
    } else {
        let err = std::io::Error::last_os_error();
        match err.raw_os_error() {
            Some(libc::EPERM | libc::EACCES) => Err(VfsError::PermissionDenied(format!(
                "umount2 permission denied: {err}"
            ))),
            Some(libc::EINVAL) => Err(VfsError::InvalidArgument(format!(
                "not a mounted FUSE path `{}`: {err}",
                mountpoint.display()
            ))),
            Some(libc::ENOENT) => Err(VfsError::NotFound(mountpoint.display().to_string())),
            _ => Err(VfsError::Io(err)),
        }
    }
}

fn parse_cstr_utf8(bytes: &[u8]) -> Option<&str> {
    let nul = bytes.iter().position(|&b| b == 0)?;
    let name = std::str::from_utf8(&bytes[..nul]).ok()?;
    if name.is_empty() {
        return None;
    }
    Some(name)
}

fn parse_two_cstrs_bytes(bytes: &[u8]) -> Option<(&str, &[u8])> {
    let first_nul = bytes.iter().position(|&b| b == 0)?;
    let first = std::str::from_utf8(&bytes[..first_nul]).ok()?;
    if first.is_empty() {
        return None;
    }
    let rest = bytes.get(first_nul + 1..)?;
    let second_nul = rest.iter().position(|&b| b == 0)?;
    let second = &rest[..second_nul];
    if second.is_empty() {
        return None;
    }
    Some((first, second))
}

fn dirent_dtype(kind: VfsNodeKind) -> u32 {
    match kind {
        VfsNodeKind::Directory => 4,
        VfsNodeKind::RegularFile => 8,
        VfsNodeKind::Symlink => 10,
    }
}

fn encode_getxattr_out(size: usize) -> [u8; 8] {
    // `fuse_getxattr_out`: size(4), padding(4).
    let mut out = [0u8; 8];
    let sz = u32::try_from(size).unwrap_or(u32::MAX);
    out[0..4].copy_from_slice(&sz.to_le_bytes());
    out
}

fn encode_ok(unique: u64, payload: &[u8]) -> Vec<u8> {
    let Some(total_len) = FuseOutHeader::SIZE
        .checked_add(payload.len())
        .and_then(|n| u32::try_from(n).ok())
    else {
        return encode_err(unique, FUSE_EINVAL);
    };
    let hdr = FuseOutHeader {
        len: total_len,
        error: 0,
        unique,
    };
    let mut out = Vec::with_capacity(total_len as usize);
    out.extend_from_slice(&hdr.encode());
    out.extend_from_slice(payload);
    out
}

fn encode_err(unique: u64, errno: i32) -> Vec<u8> {
    let hdr = FuseOutHeader {
        len: FuseOutHeader::SIZE as u32,
        error: errno,
        unique,
    };
    hdr.encode().to_vec()
}

fn encode_open_out(fh: u64) -> [u8; 16] {
    // `fuse_open_out`: fh(8), open_flags(4), padding(4).
    let mut out = [0u8; 16];
    out[0..8].copy_from_slice(&fh.to_le_bytes());
    out
}

fn encode_statfs_out(st: &VfsStatFs) -> [u8; 80] {
    // `fuse_statfs_out` / `fuse_kstatfs` (80 bytes):
    // blocks(8), bfree(8), bavail(8), files(8), ffree(8), bsize(4), namelen(4), frsize(4), padding(4), spare[6](24).
    let mut out = [0u8; 80];
    out[0..8].copy_from_slice(&st.blocks.to_le_bytes());
    out[8..16].copy_from_slice(&st.bfree.to_le_bytes());
    out[16..24].copy_from_slice(&st.bavail.to_le_bytes());
    out[24..32].copy_from_slice(&st.files.to_le_bytes());
    out[32..40].copy_from_slice(&st.ffree.to_le_bytes());
    out[40..44].copy_from_slice(&st.bsize.to_le_bytes());
    out[44..48].copy_from_slice(&st.namelen.to_le_bytes());
    out[48..52].copy_from_slice(&st.frsize.to_le_bytes());
    out
}

fn encode_fuse_attr(attr: &VfsNodeAttr) -> [u8; 88] {
    // Linux UAPI `struct fuse_attr` (88 bytes):
    // 0..8 ino, 8..16 size, 16..24 blocks, 24..48 atime/mtime/ctime,
    // 48..60 atimensec/mtimensec/ctimensec, 60..64 mode, 64..68 nlink,
    // 68..72 uid, 72..76 gid, 76..80 rdev, 80..84 blksize, 84..88 flags.
    let mut out = [0u8; 88];
    out[0..8].copy_from_slice(&attr.ino.to_le_bytes());
    out[8..16].copy_from_slice(&attr.size.to_le_bytes());
    out[16..24].copy_from_slice(&attr.size.div_ceil(512).to_le_bytes());
    out[60..64].copy_from_slice(&attr.mode.to_le_bytes());
    let nlink: u32 = if attr.kind == VfsNodeKind::Directory {
        2
    } else {
        1
    };
    out[64..68].copy_from_slice(&nlink.to_le_bytes());
    out[80..84].copy_from_slice(&4096u32.to_le_bytes());
    out
}

fn encode_attr_out(attr: &VfsNodeAttr) -> Vec<u8> {
    // `fuse_attr_out`: attr_valid(8) + attr_valid_nsec(4) + dummy(4) + fuse_attr(88)
    let mut out = vec![0u8; 16 + 88];
    out[0..8].copy_from_slice(&1u64.to_le_bytes());
    out[16..104].copy_from_slice(&encode_fuse_attr(attr));
    out
}

fn encode_entry_out(attr: &VfsNodeAttr) -> Vec<u8> {
    // `fuse_entry_out`: nodeid(8)+gen(8)+entry_valid(8)+attr_valid(8)+entry_nsec(4)+attr_nsec(4)+fuse_attr(88)
    let mut out = vec![0u8; 40 + 88];
    out[0..8].copy_from_slice(&attr.ino.to_le_bytes());
    out[16..24].copy_from_slice(&1u64.to_le_bytes());
    out[24..32].copy_from_slice(&1u64.to_le_bytes());
    out[40..128].copy_from_slice(&encode_fuse_attr(attr));
    out
}

fn read_u32(b: &[u8], off: usize) -> u32 {
    match b.get(off..off + 4) {
        Some(&[b0, b1, b2, b3]) => u32::from_le_bytes([b0, b1, b2, b3]),
        _ => 0,
    }
}

fn read_u64(b: &[u8], off: usize) -> u64 {
    match b.get(off..off + 8) {
        Some(&[b0, b1, b2, b3, b4, b5, b6, b7]) => {
            u64::from_le_bytes([b0, b1, b2, b3, b4, b5, b6, b7])
        }
        _ => 0,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::projection::{FALLOC_FL_KEEP_SIZE, ROOT_INODE, SEEK_DATA, SEEK_HOLE};
    use arks_hash::ObjectFormat;
    use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
    use arks_object::{ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_oid::Oid;
    use arks_store::ObjectStore;
    use std::fs;
    use tempfile::TempDir;

    fn test_sig() -> Signature {
        Signature {
            name: "FUSE Proto Tester".into(),
            email: "fuse@example.invalid".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        }
    }

    fn init_test_repo() -> (TempDir, Repository, Oid) {
        let dir = TempDir::new().unwrap();
        let git_dir = dir.path().join(".git");
        fs::create_dir_all(git_dir.join("objects")).unwrap();
        fs::create_dir_all(git_dir.join("refs/heads")).unwrap();
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        let mut repo = Repository::open(&git_dir).unwrap();
        let kstore = KineticStore::open(repo.common_dir()).unwrap();

        let b_txt = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"alpha-content"),
            )
            .unwrap();
        let b_sh = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"#!/bin/sh\necho ok\n"),
            )
            .unwrap();
        let b_link = repo
            .store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Blob, b"alpha.txt"),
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
                            mode: TreeMode::File,
                            name: "alpha.txt".into(),
                            oid: b_txt,
                        },
                        TreeEntry {
                            mode: TreeMode::Executable,
                            name: "run.sh".into(),
                            oid: b_sh,
                        },
                        TreeEntry {
                            mode: TreeMode::Symlink,
                            name: "sym".into(),
                            oid: b_link,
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
                    message: "seed fuse proto test\n".into(),
                    change_uid: ChangeUid::generate(),
                    predecessors: vec![],
                    conflict_manifest: None,
                    provenance: None,
                    visibility: Visibility::Public,
                    emit_change_id_trailer: true,
                },
            )
            .unwrap();
        (dir, repo, c0)
    }

    fn make_frame(opcode: u32, unique: u64, nodeid: u64, body: &[u8]) -> Vec<u8> {
        let hdr = FuseInHeader {
            len: (FuseInHeader::SIZE + body.len()) as u32,
            opcode,
            unique,
            nodeid,
            uid: 1000,
            gid: 1000,
            pid: 1234,
            padding: 0,
        };
        let mut out = Vec::with_capacity(hdr.len as usize);
        out.extend_from_slice(&hdr.encode());
        out.extend_from_slice(body);
        out
    }

    fn decode_reply(resp: &[u8], unique: u64) -> (i32, &[u8]) {
        let hdr = FuseOutHeader::decode(resp).unwrap();
        assert_eq!(hdr.unique, unique);
        assert_eq!(hdr.len as usize, resp.len());
        (hdr.error, &resp[FuseOutHeader::SIZE..])
    }

    #[test]
    fn fuse_init_negotiates_readdirplus_and_passthrough_flags2() {
        let (_dir, repo, c0) = init_test_repo();
        let mut vfs = VirtualTreeFs::open(&repo, "init-ws", c0).unwrap();

        let mut init_in = vec![0u8; 64];
        init_in[0..4].copy_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
        init_in[4..8].copy_from_slice(&FUSE_KERNEL_MINOR_VERSION.to_le_bytes());
        init_in[8..12].copy_from_slice(&262_144u32.to_le_bytes());
        let req_flags = FUSE_DO_READDIRPLUS | FUSE_INIT_EXT;
        init_in[12..16].copy_from_slice(&req_flags.to_le_bytes());
        init_in[16..20].copy_from_slice(&FUSE_PASSTHROUGH_FLAG2.to_le_bytes());

        let resp =
            dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_INIT, 1, 0, &init_in)).unwrap();
        let (err, payload) = decode_reply(&resp, 1);
        assert_eq!(err, 0);
        assert_eq!(payload.len(), 64);

        let neg = FuseInitNegotiation::decode(payload).unwrap();
        assert_eq!(neg.major, FUSE_KERNEL_VERSION);
        assert_eq!(neg.minor, FUSE_KERNEL_MINOR_VERSION);
        assert_eq!(neg.flags & FUSE_DO_READDIRPLUS, FUSE_DO_READDIRPLUS);
        assert_eq!(neg.flags & FUSE_INIT_EXT, FUSE_INIT_EXT);
        assert_eq!(neg.flags2 & FUSE_PASSTHROUGH_FLAG2, FUSE_PASSTHROUGH_FLAG2);
        assert_eq!(neg.max_stack_depth, 1);
        assert!(neg.readdirplus_enabled);
        assert!(neg.passthrough_enabled);
        assert_eq!(
            read_u32(payload, FUSE_INIT_OUT_FLAGS2_OFFSET),
            FUSE_PASSTHROUGH_FLAG2
        );
        assert_eq!(read_u32(payload, FUSE_INIT_OUT_MAX_STACK_DEPTH_OFFSET), 1);

        // Without FUSE_INIT_EXT, flags2 and max_stack_depth stay 0.
        let mut legacy_in = vec![0u8; 16];
        legacy_in[0..4].copy_from_slice(&7u32.to_le_bytes());
        legacy_in[4..8].copy_from_slice(&31u32.to_le_bytes());
        legacy_in[12..16].copy_from_slice(&FUSE_DO_READDIRPLUS.to_le_bytes());
        let resp2 =
            dispatch_fuse_frame(&mut vfs, &repo, &make_frame(FUSE_INIT, 2, 0, &legacy_in)).unwrap();
        let (err2, payload2) = decode_reply(&resp2, 2);
        assert_eq!(err2, 0);
        let neg2 = FuseInitNegotiation::decode(payload2).unwrap();
        assert!(neg2.readdirplus_enabled);
        assert!(!neg2.passthrough_enabled);
        assert_eq!(neg2.flags2, 0);
        assert_eq!(neg2.max_stack_depth, 0);
    }

    #[test]
    fn fuse_v7_extended_seven_opcodes_dispatch_and_errnos() {
        let (_dir, repo, c0) = init_test_repo();
        let mut vfs = VirtualTreeFs::open(&repo, "ext7-ws", c0).unwrap();

        // 1. FUSE_READDIRPLUS full & paginated (1 record per page via size=176).
        let mut rdp_in = vec![0u8; 40];
        rdp_in[8..16].copy_from_slice(&0u64.to_le_bytes());
        rdp_in[16..20].copy_from_slice(&176u32.to_le_bytes());
        let mut seen = Vec::new();
        let mut cursor = 0u64;
        for u in 10u64..20u64 {
            rdp_in[8..16].copy_from_slice(&cursor.to_le_bytes());
            let resp = dispatch_fuse_frame(
                &mut vfs,
                &repo,
                &make_frame(FUSE_READDIRPLUS, u, ROOT_INODE, &rdp_in),
            )
            .unwrap();
            let (err, payload) = decode_reply(&resp, u);
            assert_eq!(err, 0);
            if payload.is_empty() {
                break;
            }
            let mut off = 0usize;
            while off < payload.len() {
                let entry_nodeid = read_u64(payload, off);
                let attr_size = read_u64(payload, off + 48);
                let dirent_ino = read_u64(payload, off + 128);
                let next_off = read_u64(payload, off + 136);
                let namelen = read_u32(payload, off + 144) as usize;
                let dtype = read_u32(payload, off + 148);
                assert_eq!(entry_nodeid, dirent_ino);
                let name = std::str::from_utf8(&payload[off + 152..off + 152 + namelen])
                    .unwrap()
                    .to_string();
                let rec_len = (152 + namelen + 7) & !7;
                assert_eq!(rec_len % 8, 0);
                seen.push((name, dirent_ino, attr_size, dtype));
                cursor = next_off;
                off += rec_len;
            }
        }
        assert_eq!(seen.len(), 3);
        let alpha_ino = seen.iter().find(|e| e.0 == "alpha.txt").unwrap().1;
        let run_ino = seen.iter().find(|e| e.0 == "run.sh").unwrap().1;

        // 2. FUSE_FSYNC on valid and invalid inodes.
        let fsync_in = [0u8; 16];
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_FSYNC, 20, alpha_ino, &fsync_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 20), (0, &[][..]));
        let resp_nf = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_FSYNC, 21, 99_999, &fsync_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp_nf, 21).0, FUSE_ENOENT);

        // 3. FUSE_GETXATTR (size==0 query, ERANGE, exact read, ENODATA).
        let mut gx_query = vec![0u8; 8];
        gx_query.extend_from_slice(b"user.arks.workspace\0");
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_GETXATTR, 30, alpha_ino, &gx_query),
        )
        .unwrap();
        let (err, payload) = decode_reply(&resp, 30);
        assert_eq!(err, 0);
        assert_eq!(read_u32(payload, 0), 7); // "ext7-ws".len()

        gx_query[0..4].copy_from_slice(&3u32.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_GETXATTR, 31, alpha_ino, &gx_query),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 31).0, FUSE_ERANGE);

        gx_query[0..4].copy_from_slice(&32u32.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_GETXATTR, 32, alpha_ino, &gx_query),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 32), (0, &b"ext7-ws"[..]));

        let mut gx_unknown = vec![0u8; 8];
        gx_unknown[0..4].copy_from_slice(&64u32.to_le_bytes());
        gx_unknown.extend_from_slice(b"user.nope\0");
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_GETXATTR, 33, alpha_ino, &gx_unknown),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 33).0, FUSE_ENODATA);

        // 4. FUSE_LISTXATTR (size==0 query, ERANGE, full list).
        let mut lx_in = [0u8; 8];
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_LISTXATTR, 40, alpha_ino, &lx_in),
        )
        .unwrap();
        let (err, payload) = decode_reply(&resp, 40);
        assert_eq!(err, 0);
        let total_len = read_u32(payload, 0);
        assert!(total_len > 20);

        lx_in[0..4].copy_from_slice(&4u32.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_LISTXATTR, 41, alpha_ino, &lx_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 41).0, FUSE_ERANGE);

        lx_in[0..4].copy_from_slice(&total_len.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_LISTXATTR, 42, alpha_ino, &lx_in),
        )
        .unwrap();
        let (err, list_bytes) = decode_reply(&resp, 42);
        assert_eq!(err, 0);
        let names: Vec<&str> = list_bytes
            .split(|&b| b == 0)
            .filter(|s| !s.is_empty())
            .map(|s| std::str::from_utf8(s).unwrap())
            .collect();
        assert_eq!(
            names,
            vec![
                "user.arks.workspace",
                "user.arks.kind",
                "user.arks.base_commit"
            ]
        );

        // 5. FUSE_ACCESS (X_OK allowed on exec/dir, EACCES on non-exec file).
        let mut acc_in = [0u8; 8];
        acc_in[0..4].copy_from_slice(&1u32.to_le_bytes()); // X_OK
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_ACCESS, 50, run_ino, &acc_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 50).0, 0);
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_ACCESS, 51, alpha_ino, &acc_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 51).0, FUSE_EACCES);

        // 6. FUSE_FALLOCATE (mode=0 extend, KEEP_SIZE, EOPNOTSUPP on unknown mode).
        let mut fa_in = [0u8; 32];
        fa_in[8..16].copy_from_slice(&10u64.to_le_bytes());
        fa_in[16..24].copy_from_slice(&10u64.to_le_bytes());
        fa_in[24..28].copy_from_slice(&FALLOC_FL_KEEP_SIZE.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_FALLOCATE, 60, alpha_ino, &fa_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 60).0, 0);
        assert_eq!(vfs.getattr(&repo, alpha_ino).unwrap().size, 13);

        fa_in[24..28].copy_from_slice(&0u32.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_FALLOCATE, 61, alpha_ino, &fa_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 61).0, 0);
        assert_eq!(vfs.getattr(&repo, alpha_ino).unwrap().size, 20);

        fa_in[24..28].copy_from_slice(&0x02u32.to_le_bytes()); // FALLOC_FL_PUNCH_HOLE unsupported
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_FALLOCATE, 62, alpha_ino, &fa_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 62).0, FUSE_EOPNOTSUPP);

        // 7. FUSE_LSEEK (SEEK_DATA, SEEK_HOLE, ENXIO past EOF, EINVAL bad whence).
        let mut ls_in = [0u8; 24];
        ls_in[8..16].copy_from_slice(&5u64.to_le_bytes());
        ls_in[16..20].copy_from_slice(&SEEK_DATA.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_LSEEK, 70, alpha_ino, &ls_in),
        )
        .unwrap();
        let (err, payload) = decode_reply(&resp, 70);
        assert_eq!(err, 0);
        assert_eq!(read_u64(payload, 0), 5);

        ls_in[16..20].copy_from_slice(&SEEK_HOLE.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_LSEEK, 71, alpha_ino, &ls_in),
        )
        .unwrap();
        let (err, payload) = decode_reply(&resp, 71);
        assert_eq!(err, 0);
        assert_eq!(read_u64(payload, 0), 20);

        ls_in[8..16].copy_from_slice(&20u64.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_LSEEK, 72, alpha_ino, &ls_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 72).0, FUSE_ENXIO);

        ls_in[8..16].copy_from_slice(&0u64.to_le_bytes());
        ls_in[16..20].copy_from_slice(&99u32.to_le_bytes());
        let resp = dispatch_fuse_frame(
            &mut vfs,
            &repo,
            &make_frame(FUSE_LSEEK, 73, alpha_ino, &ls_in),
        )
        .unwrap();
        assert_eq!(decode_reply(&resp, 73).0, FUSE_EINVAL);
    }

    #[test]
    fn passthrough_backing_table_and_fail_closed_mount_probe() {
        let mut table = PassthroughBackingTable::new();
        assert!(table.is_empty());
        let id1 = table.register_backing("/tmp/backing-a");
        let id2 = table.register_backing("/tmp/backing-b");
        assert_ne!(id1, 0);
        assert_ne!(id1, id2);
        assert_eq!(table.len(), 2);
        assert_eq!(table.lookup_backing(id1), Some(Path::new("/tmp/backing-a")));
        assert!(table.register_backing_with_id(0, "/tmp/bad").is_err());
        table
            .register_backing_with_id(42, "/tmp/kernel-assigned")
            .unwrap();
        assert_eq!(
            table.lookup_backing(42),
            Some(Path::new("/tmp/kernel-assigned"))
        );
        assert_eq!(
            table.unregister_backing(id1),
            Some(PathBuf::from("/tmp/backing-a"))
        );
        assert_eq!(table.lookup_backing(id1), None);

        // Negative fd rejected before any ioctl.
        assert!(matches!(
            ioctl_backing_open(-1, 0),
            Err(VfsError::InvalidArgument(_))
        ));
        assert!(matches!(
            ioctl_backing_close(-1, 1),
            Err(VfsError::InvalidArgument(_))
        ));

        // Mount probe validation: missing mountpoint & invalid fsname fail closed.
        let dir = TempDir::new().unwrap();
        let missing = dir.path().join("no-such-dir");
        let bad_missing = mount_dev_fuse_linux(&LinuxMountConfig {
            mountpoint: missing,
            fsname: "arks-test".into(),
            allow_other: false,
            read_only: false,
        });
        assert!(bad_missing.is_err());

        let bad_fsname = mount_dev_fuse_linux(&LinuxMountConfig {
            mountpoint: dir.path().to_path_buf(),
            fsname: "bad,option".into(),
            allow_other: false,
            read_only: false,
        });
        assert!(bad_fsname.is_err());

        // Real mount attempt in container/CI must either honestly fail closed (host-gated)
        // or cleanly mount and unmount on a privileged host.
        match mount_dev_fuse_linux(&LinuxMountConfig {
            mountpoint: dir.path().to_path_buf(),
            fsname: "arks-probe".into(),
            allow_other: false,
            read_only: true,
        }) {
            Ok(handle) => {
                assert_eq!(handle.mountpoint(), dir.path());
                let _ = unmount_fuse_path(handle.mountpoint());
            }
            Err(err) => {
                assert!(
                    matches!(
                        err,
                        VfsError::PermissionDenied(_) | VfsError::Unsupported(_) | VfsError::Io(_)
                    ),
                    "unexpected mount probe error variant: {err:?}"
                );
            }
        }
    }
}
