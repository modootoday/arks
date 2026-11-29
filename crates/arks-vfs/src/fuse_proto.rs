//! Clean-room pure-Rust Linux FUSE v7 ABI wire framing & frame dispatcher over `VirtualTreeFs`.
//!
//! Derived strictly from the public Linux kernel UAPI (`linux/fuse.h` wire structs,
//! little-endian fixed-size headers). Zero C `libfuse` or GPL linkage; compiles cleanly
//! on all platforms for deterministic unit and clean-room testing.

use crate::error::VfsError;
use crate::projection::{VfsNodeAttr, VirtualTreeFs};
use arks_repo::Repository;

pub const FUSE_KERNEL_VERSION: u32 = 7;
pub const FUSE_KERNEL_MINOR_VERSION: u32 = 31;

// Public Linux UAPI FUSE v7 opcodes.
pub const FUSE_LOOKUP: u32 = 1;
pub const FUSE_GETATTR: u32 = 3;
pub const FUSE_OPEN: u32 = 14;
pub const FUSE_READ: u32 = 15;
pub const FUSE_WRITE: u32 = 16;
pub const FUSE_INIT: u32 = 26;
pub const FUSE_READDIR: u32 = 28;

const ENOENT: i32 = -2;
const EIO: i32 = -5;
const EINVAL: i32 = -22;
const ENOSYS: i32 = -38;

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
        Ok(Self {
            len: read_u32(bytes, 0),
            error: i32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]),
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

/// Decode one FUSE v7 request frame, execute it against `VirtualTreeFs`, and return
/// the encoded FUSE v7 response frame.
pub fn dispatch_fuse_frame(
    fs: &mut VirtualTreeFs,
    repo: &Repository,
    frame: &[u8],
) -> Result<Vec<u8>, VfsError> {
    let hdr = FuseInHeader::decode(frame)?;
    let body = &frame[FuseInHeader::SIZE..];

    match hdr.opcode {
        FUSE_INIT => {
            // `fuse_init_out`: major(4), minor(4), max_readahead(4), flags(4), max_bg(2), cong(2), max_write(4) ... (64 bytes)
            let mut payload = vec![0u8; 64];
            payload[0..4].copy_from_slice(&FUSE_KERNEL_VERSION.to_le_bytes());
            payload[4..8].copy_from_slice(&FUSE_KERNEL_MINOR_VERSION.to_le_bytes());
            payload[8..12].copy_from_slice(&(131_072u32).to_le_bytes());
            payload[20..24].copy_from_slice(&(131_072u32).to_le_bytes());
            Ok(encode_ok(hdr.unique, &payload))
        }
        FUSE_LOOKUP => {
            let name_bytes = body.split(|&b| b == 0).next().unwrap_or(&[]);
            let Ok(name) = std::str::from_utf8(name_bytes) else {
                return Ok(encode_err(hdr.unique, EINVAL));
            };
            match fs.lookup(repo, hdr.nodeid, name) {
                Ok(attr) => Ok(encode_ok(hdr.unique, &encode_entry_out(&attr))),
                Err(VfsError::NotFound(_)) => Ok(encode_err(hdr.unique, ENOENT)),
                Err(_) => Ok(encode_err(hdr.unique, EIO)),
            }
        }
        FUSE_GETATTR => match fs.getattr(repo, hdr.nodeid) {
            Ok(attr) => Ok(encode_ok(hdr.unique, &encode_attr_out(&attr))),
            Err(VfsError::NotFound(_)) => Ok(encode_err(hdr.unique, ENOENT)),
            Err(_) => Ok(encode_err(hdr.unique, EIO)),
        },
        FUSE_OPEN => {
            // `fuse_open_out`: fh(8), open_flags(4), padding(4)
            let mut payload = [0u8; 16];
            payload[0..8].copy_from_slice(&hdr.nodeid.to_le_bytes());
            Ok(encode_ok(hdr.unique, &payload))
        }
        FUSE_READ => {
            if body.len() < 20 {
                return Ok(encode_err(hdr.unique, EINVAL));
            }
            let offset = read_u64(body, 8);
            let size = read_u32(body, 16) as usize;
            match fs.read(repo, hdr.nodeid, offset, size) {
                Ok(data) => Ok(encode_ok(hdr.unique, &data)),
                Err(VfsError::NotFound(_)) => Ok(encode_err(hdr.unique, ENOENT)),
                Err(_) => Ok(encode_err(hdr.unique, EIO)),
            }
        }
        FUSE_WRITE => {
            // `fuse_write_in` (40 bytes): fh(8), offset(8), size(4), write_flags(4), lock_owner(8), flags(4), pad(4)
            if body.len() < 40 {
                return Ok(encode_err(hdr.unique, EINVAL));
            }
            let offset = read_u64(body, 8);
            let size = read_u32(body, 16) as usize;
            let data = &body[40..body.len().min(40 + size)];
            match fs.write(repo, hdr.nodeid, offset, data) {
                Ok(written) => {
                    let mut payload = [0u8; 8];
                    payload[0..4].copy_from_slice(&(written as u32).to_le_bytes());
                    Ok(encode_ok(hdr.unique, &payload))
                }
                Err(VfsError::NotFound(_)) => Ok(encode_err(hdr.unique, ENOENT)),
                Err(_) => Ok(encode_err(hdr.unique, EIO)),
            }
        }
        FUSE_READDIR => match fs.readdir(repo, hdr.nodeid) {
            Ok(entries) => {
                let mut buf = Vec::new();
                for (idx, e) in entries.iter().enumerate() {
                    let name_b = e.name.as_bytes();
                    buf.extend_from_slice(&e.ino.to_le_bytes());
                    buf.extend_from_slice(&((idx as u64) + 1).to_le_bytes());
                    buf.extend_from_slice(&(name_b.len() as u32).to_le_bytes());
                    let dtype: u32 = match e.kind {
                        crate::projection::VfsNodeKind::Directory => 4,
                        crate::projection::VfsNodeKind::RegularFile => 8,
                        crate::projection::VfsNodeKind::Symlink => 10,
                    };
                    buf.extend_from_slice(&dtype.to_le_bytes());
                    buf.extend_from_slice(name_b);
                    let pad = (8 - (buf.len() % 8)) % 8;
                    buf.resize(buf.len() + pad, 0);
                }
                Ok(encode_ok(hdr.unique, &buf))
            }
            Err(VfsError::NotFound(_)) => Ok(encode_err(hdr.unique, ENOENT)),
            Err(_) => Ok(encode_err(hdr.unique, EIO)),
        },
        _ => Ok(encode_err(hdr.unique, ENOSYS)),
    }
}

fn encode_ok(unique: u64, payload: &[u8]) -> Vec<u8> {
    let hdr = FuseOutHeader {
        len: (FuseOutHeader::SIZE + payload.len()) as u32,
        error: 0,
        unique,
    };
    let mut out = Vec::with_capacity(hdr.len as usize);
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

fn encode_fuse_attr(attr: &VfsNodeAttr) -> [u8; 88] {
    let mut out = [0u8; 88];
    out[0..8].copy_from_slice(&attr.ino.to_le_bytes());
    out[8..16].copy_from_slice(&attr.size.to_le_bytes());
    out[16..24].copy_from_slice(&attr.size.div_ceil(512).to_le_bytes());
    out[64..68].copy_from_slice(&attr.mode.to_le_bytes());
    out[68..72].copy_from_slice(&1u32.to_le_bytes()); // nlink
    out[80..84].copy_from_slice(&4096u32.to_le_bytes()); // blksize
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
    u32::from_le_bytes([b[off], b[off + 1], b[off + 2], b[off + 3]])
}

fn read_u64(b: &[u8], off: usize) -> u64 {
    u64::from_le_bytes([
        b[off],
        b[off + 1],
        b[off + 2],
        b[off + 3],
        b[off + 4],
        b[off + 5],
        b[off + 6],
        b[off + 7],
    ])
}
