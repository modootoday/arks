//! Clean-room pure-Rust Linux FUSE v7 ABI wire framing, full 19-opcode POSIX dispatcher,
//! and pure-Rust stream/`/dev/fuse` session loops over `VirtualTreeFs`.
//!
//! Derived strictly from the public Linux kernel UAPI (`include/uapi/linux/fuse.h` wire
//! structs, little-endian fixed-size headers). Zero C `libfuse`, zero GPL linkage, and
//! zero `unsafe`; compiles cleanly on all platforms for deterministic unit and clean-room
//! verification.

use crate::error::VfsError;
use crate::projection::{VfsNodeAttr, VfsNodeKind, VfsStatFs, VirtualTreeFs};
use arks_repo::Repository;
use std::io::{Read, Write};
use std::path::Path;

pub const FUSE_KERNEL_VERSION: u32 = 7;
pub const FUSE_KERNEL_MINOR_VERSION: u32 = 31;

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
pub const FUSE_FLUSH: u32 = 25;
pub const FUSE_INIT: u32 = 26;
pub const FUSE_READDIR: u32 = 28;
pub const FUSE_CREATE: u32 = 35;

// `fuse_setattr_in.valid` bitmask flags (`include/uapi/linux/fuse.h`).
pub const FATTR_MODE: u32 = 1 << 0;
pub const FATTR_SIZE: u32 = 1 << 3;

// Negative Linux POSIX errno values encoded in `fuse_out_header.error`.
pub const FUSE_ENOENT: i32 = -2;
pub const FUSE_EIO: i32 = -5;
pub const FUSE_EACCES: i32 = -13;
pub const FUSE_EEXIST: i32 = -17;
pub const FUSE_ENOTDIR: i32 = -20;
pub const FUSE_EISDIR: i32 = -21;
pub const FUSE_EINVAL: i32 = -22;
pub const FUSE_ENOSYS: i32 = -38;
pub const FUSE_ENOTEMPTY: i32 = -39;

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
                        let dtype: u32 = match e.kind {
                            VfsNodeKind::Directory => 4,
                            VfsNodeKind::RegularFile => 8,
                            VfsNodeKind::Symlink => 10,
                        };
                        buf.extend_from_slice(&dtype.to_le_bytes());
                        buf.extend_from_slice(name_b);
                        let pad = padded_len.saturating_sub(raw_len);
                        buf.resize(buf.len() + pad, 0);
                    }
                    Ok(encode_ok(hdr.unique, &buf))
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
        const DEV_FUSE_BUF_BYTES: usize = 135_168; // 128 KiB payload + header overhead.
        const LINUX_ENOENT: i32 = 2;
        const LINUX_ENODEV: i32 = 19;

        let mut dev = std::fs::OpenOptions::new()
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
