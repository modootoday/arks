//! Clean-room Linux `fanotify` directory-monitoring backend (`FAN_REPORT_DFID_NAME`,
//! non-blocking, fail-closed on unprivileged `EPERM`/`ENOSYS`) designed to sit alongside
//! `inotify` in `DirtyDirWatcher`.
//!
//! All UAPI constants and wire parsers are derived strictly from the public Linux kernel
//! UAPI (`include/uapi/linux/fanotify.h`) and compile cleanly across Linux, macOS, and
//! Windows for deterministic cross-OS event-codec and overflow-recovery verification.

use crate::watcher::WatcherDrainResult;
use std::collections::BTreeSet;
use std::io;
use std::path::{Path, PathBuf};

// Public Linux UAPI `fanotify_init(2)` flags (`include/uapi/linux/fanotify.h`).
pub const FAN_CLASS_NOTIF: u32 = 0x0000_0000;
pub const FAN_CLOEXEC: u32 = 0x0000_0001;
pub const FAN_NONBLOCK: u32 = 0x0000_0002;
pub const FAN_REPORT_DIR_FID: u32 = 0x0000_0400;
pub const FAN_REPORT_NAME: u32 = 0x0000_0800;
pub const FAN_REPORT_DFID_NAME: u32 = FAN_REPORT_DIR_FID | FAN_REPORT_NAME;

// Public Linux UAPI `fanotify_mark(2)` flags (`include/uapi/linux/fanotify.h`).
pub const FAN_MARK_ADD: u32 = 0x0000_0001;
pub const FAN_MARK_REMOVE: u32 = 0x0000_0002;
pub const FAN_MARK_DONT_FOLLOW: u32 = 0x0000_0004;
pub const FAN_MARK_ONLYDIR: u32 = 0x0000_0008;
pub const FAN_MARK_INODE: u32 = 0x0000_0000;
pub const FAN_MARK_MOUNT: u32 = 0x0000_0010;
pub const FAN_MARK_FILESYSTEM: u32 = 0x0000_0100;

// Public Linux UAPI `fanotify` event mask bits (`include/uapi/linux/fanotify.h`).
pub const FAN_MODIFY: u64 = 0x0000_0002;
pub const FAN_ATTRIB: u64 = 0x0000_0004;
pub const FAN_CLOSE_WRITE: u64 = 0x0000_0008;
pub const FAN_MOVED_FROM: u64 = 0x0000_0040;
pub const FAN_MOVED_TO: u64 = 0x0000_0080;
pub const FAN_CREATE: u64 = 0x0000_0100;
pub const FAN_DELETE: u64 = 0x0000_0200;
pub const FAN_DELETE_SELF: u64 = 0x0000_0400;
pub const FAN_MOVE_SELF: u64 = 0x0000_0800;
pub const FAN_Q_OVERFLOW: u64 = 0x0000_4000;
pub const FAN_EVENT_ON_CHILD: u64 = 0x0800_0000;
pub const FAN_ONDIR: u64 = 0x4000_0000;

// Public Linux UAPI metadata & info record constants (`include/uapi/linux/fanotify.h`).
pub const FANOTIFY_METADATA_VERSION: u8 = 3;
pub const FAN_EVENT_METADATA_LEN: usize = 24;
pub const FAN_NOFD: i32 = -1;
pub const FAN_EVENT_INFO_TYPE_FID: u8 = 1;
pub const FAN_EVENT_INFO_TYPE_DFID_NAME: u8 = 2;
pub const FAN_EVENT_INFO_TYPE_DFID: u8 = 3;

#[cfg(target_os = "linux")]
const LINUX_FANOTIFY_WATCH_MASK: u64 = FAN_MODIFY
    | FAN_ATTRIB
    | FAN_CLOSE_WRITE
    | FAN_CREATE
    | FAN_DELETE
    | FAN_MOVED_FROM
    | FAN_MOVED_TO
    | FAN_DELETE_SELF
    | FAN_MOVE_SELF
    | FAN_ONDIR
    | FAN_EVENT_ON_CHILD;

/// Minimum size of a `FAN_EVENT_INFO_TYPE_DFID_NAME` record before `f_handle` and filename:
/// `fanotify_event_info_header` (4B) + `__kernel_fsid_t` (8B) + `struct file_handle` header (8B).
const DFID_NAME_FIXED_HEADER_LEN: usize = 20;

/// Parsed Linux `struct fanotify_event_metadata` + optional `DFID_NAME` info record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawFanotifyEvent {
    pub mask: u64,
    pub pid: i32,
    pub file_name: Option<String>,
    pub is_overflow: bool,
}

/// Pure-Rust safe parser for native-endian Linux `fanotify` event buffers read from a
/// `FAN_REPORT_DFID_NAME` descriptor.
///
/// Validates `event_len`, `vers`, `metadata_len`, and every trailing info record length
/// without panics, integer overflow, or out-of-bounds reads on truncated/malformed input.
pub fn parse_fanotify_events(buf: &[u8]) -> Vec<RawFanotifyEvent> {
    let mut events = Vec::new();
    let mut off = 0usize;

    while let Some(meta_end) = off.checked_add(FAN_EVENT_METADATA_LEN) {
        let Some(meta) = buf.get(off..meta_end) else {
            break;
        };

        let event_len = u32::from_ne_bytes([meta[0], meta[1], meta[2], meta[3]]) as usize;
        let vers = meta[4];
        let metadata_len = u16::from_ne_bytes([meta[6], meta[7]]) as usize;
        let mask = u64::from_ne_bytes([
            meta[8], meta[9], meta[10], meta[11], meta[12], meta[13], meta[14], meta[15],
        ]);
        let pid = i32::from_ne_bytes([meta[20], meta[21], meta[22], meta[23]]);

        if vers != FANOTIFY_METADATA_VERSION
            || metadata_len < FAN_EVENT_METADATA_LEN
            || event_len < metadata_len
        {
            break;
        }
        let Some(event_end) = off.checked_add(event_len) else {
            break;
        };
        let Some(event_slice) = buf.get(off..event_end) else {
            break;
        };

        let mut file_name: Option<String> = None;
        let mut info_off = metadata_len;
        while let Some(hdr_end) = info_off.checked_add(4) {
            let Some(info_hdr) = event_slice.get(info_off..hdr_end) else {
                break;
            };
            let info_type = info_hdr[0];
            let info_len = u16::from_ne_bytes([info_hdr[2], info_hdr[3]]) as usize;
            if info_len < 4 {
                break;
            }
            let Some(info_end) = info_off.checked_add(info_len) else {
                break;
            };
            let Some(info_rec) = event_slice.get(info_off..info_end) else {
                break;
            };

            if info_type == FAN_EVENT_INFO_TYPE_DFID_NAME
                && info_rec.len() >= DFID_NAME_FIXED_HEADER_LEN
            {
                let handle_bytes =
                    u32::from_ne_bytes([info_rec[12], info_rec[13], info_rec[14], info_rec[15]])
                        as usize;
                if let Some(name_start) = DFID_NAME_FIXED_HEADER_LEN.checked_add(handle_bytes)
                    && let Some(name_slice) = info_rec.get(name_start..)
                {
                    let nul_pos = name_slice
                        .iter()
                        .position(|&b| b == 0)
                        .unwrap_or(name_slice.len());
                    if nul_pos > 0 {
                        file_name =
                            Some(String::from_utf8_lossy(&name_slice[..nul_pos]).into_owned());
                    }
                }
            }

            info_off = info_end;
        }

        events.push(RawFanotifyEvent {
            mask,
            pid,
            file_name,
            is_overflow: (mask & FAN_Q_OVERFLOW) != 0,
        });
        off = event_end;
    }

    events
}

/// Encode a single native-endian Linux `fanotify` event record (with optional trailing
/// `FAN_EVENT_INFO_TYPE_DFID_NAME` info record when `file_name` is non-empty).
///
/// Portable helper for deterministic cross-OS unit and overflow-recovery tests.
pub fn encode_raw_fanotify_event(mask: u64, pid: i32, file_name: Option<&str>) -> Vec<u8> {
    let mut info_rec = Vec::new();
    if let Some(name) = file_name.filter(|s| !s.is_empty()) {
        const SYNTHETIC_HANDLE_BYTES: usize = 8;
        let max_name_bytes = (u16::MAX as usize)
            .saturating_sub(DFID_NAME_FIXED_HEADER_LEN + SYNTHETIC_HANDLE_BYTES + 1 + 7);
        let name_bytes = &name.as_bytes()[..name.len().min(max_name_bytes)];
        let raw_info_len =
            DFID_NAME_FIXED_HEADER_LEN + SYNTHETIC_HANDLE_BYTES + name_bytes.len() + 1;
        let padded_info_len = (raw_info_len + 7) & !7;
        let info_len_u16 = u16::try_from(padded_info_len).unwrap_or(u16::MAX);

        info_rec.reserve(padded_info_len);
        // `struct fanotify_event_info_header`: info_type(1), pad(1), len(2).
        info_rec.push(FAN_EVENT_INFO_TYPE_DFID_NAME);
        info_rec.push(0);
        info_rec.extend_from_slice(&info_len_u16.to_ne_bytes());
        // `__kernel_fsid_t` (8 bytes).
        info_rec.extend_from_slice(&[0u8; 8]);
        // `struct file_handle`: handle_bytes(4), handle_type(4), f_handle[8].
        info_rec.extend_from_slice(&(SYNTHETIC_HANDLE_BYTES as u32).to_ne_bytes());
        info_rec.extend_from_slice(&1i32.to_ne_bytes());
        info_rec.extend_from_slice(&[0u8; SYNTHETIC_HANDLE_BYTES]);
        // NUL-terminated file name + 8-byte alignment zero padding.
        info_rec.extend_from_slice(name_bytes);
        info_rec.push(0);
        info_rec.resize(padded_info_len, 0);
    }

    let event_len = FAN_EVENT_METADATA_LEN.saturating_add(info_rec.len());
    let event_len_u32 = u32::try_from(event_len).unwrap_or(u32::MAX);
    let meta_len_u16 = FAN_EVENT_METADATA_LEN as u16;

    let mut out = Vec::with_capacity(event_len);
    out.extend_from_slice(&event_len_u32.to_ne_bytes());
    out.push(FANOTIFY_METADATA_VERSION);
    out.push(0);
    out.extend_from_slice(&meta_len_u16.to_ne_bytes());
    out.extend_from_slice(&mask.to_ne_bytes());
    out.extend_from_slice(&FAN_NOFD.to_ne_bytes());
    out.extend_from_slice(&pid.to_ne_bytes());
    out.extend_from_slice(&info_rec);
    out
}

/// Probe whether Linux `fanotify` (`FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_NONBLOCK |
/// FAN_REPORT_DFID_NAME`) is permitted on the current host.
///
/// Immediately closes the probe descriptor on success. Returns `false` on non-Linux hosts
/// or inside unprivileged containers (`EPERM` / `ENOSYS`).
pub fn probe_fanotify_available() -> bool {
    #[cfg(target_os = "linux")]
    {
        match linux_fanotify_init() {
            Ok(fd) => {
                linux_close_fd(fd);
                true
            }
            Err(_) => false,
        }
    }
    #[cfg(not(target_os = "linux"))]
    {
        false
    }
}

/// Pure-Rust portable mapper converting parsed [`RawFanotifyEvent`] records into a
/// [`WatcherDrainResult`] (escalating `FAN_Q_OVERFLOW` to `overflow_full_rescan = true`).
pub fn summarize_fanotify_events(
    events: &[RawFanotifyEvent],
    watched_dirs: &BTreeSet<String>,
) -> WatcherDrainResult {
    if events.is_empty() {
        return WatcherDrainResult {
            dirty_dirs: Vec::new(),
            overflow_full_rescan: false,
        };
    }

    let mut dirty: BTreeSet<String> = BTreeSet::new();
    let mut overflow_full_rescan = false;

    for ev in events {
        if ev.is_overflow || (ev.mask & FAN_Q_OVERFLOW) != 0 {
            overflow_full_rescan = true;
            dirty.insert(String::new());
            for rel in watched_dirs {
                dirty.insert(rel.clone());
            }
            continue;
        }

        // Without privileged `open_by_handle_at(2)`, conservatively mark tracked directories
        // dirty and include any named newly-created/deleted directory segment.
        dirty.insert(String::new());
        for rel in watched_dirs {
            dirty.insert(rel.clone());
        }
        if (ev.mask & FAN_ONDIR) != 0
            && let Some(name) = ev.file_name.as_deref()
            && is_valid_child_segment(name)
        {
            dirty.insert(name.to_string());
        }
    }

    WatcherDrainResult {
        dirty_dirs: dirty.into_iter().collect(),
        overflow_full_rescan,
    }
}

/// Linux `fanotify` non-blocking directory watcher (`FAN_REPORT_DFID_NAME`).
///
/// Returns `Err(io::Error)` on unprivileged `EPERM`/`ENOSYS` or non-Linux hosts so
/// higher-level watchers (such as `DirtyDirWatcher`) fall back seamlessly to `inotify`
/// or directory mtime polling.
#[derive(Debug)]
pub struct FanotifyWatcher {
    root: PathBuf,
    #[cfg(target_os = "linux")]
    fd: i32,
    watched_dirs: BTreeSet<String>,
}

impl FanotifyWatcher {
    /// Initialize a `fanotify` watcher rooted at `root` and mark all non-`.git` directories.
    pub fn watch(root: impl AsRef<Path>) -> io::Result<Self> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = root;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Linux fanotify watcher is only supported on Linux",
            ))
        }

        #[cfg(target_os = "linux")]
        {
            let root_buf = root.as_ref().to_path_buf();
            let meta = std::fs::metadata(&root_buf)?;
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    format!(
                        "fanotify watch root is not a directory: {}",
                        root_buf.display()
                    ),
                ));
            }

            let fd = linux_fanotify_init()?;
            let mut watcher = Self {
                root: root_buf,
                fd,
                watched_dirs: BTreeSet::new(),
            };
            watcher.register_all_subdirs()?;
            Ok(watcher)
        }
    }

    /// Root directory monitored by this watcher.
    pub fn root(&self) -> &Path {
        &self.root
    }

    /// Number of directories currently marked in `fanotify`.
    pub fn watched_dir_count(&self) -> usize {
        self.watched_dirs.len()
    }

    /// Register an additional repository-relative directory mark (`""` = root).
    pub fn add_dir_mark(&mut self, rel_dir: &str) -> io::Result<()> {
        #[cfg(not(target_os = "linux"))]
        {
            let _ = rel_dir;
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Linux fanotify watcher is only supported on Linux",
            ))
        }

        #[cfg(target_os = "linux")]
        {
            let abs = join_rel(&self.root, rel_dir);
            let dont_follow = !rel_dir.is_empty();
            linux_fanotify_mark(self.fd, &abs, dont_follow)?;
            self.watched_dirs.insert(rel_dir.to_string());
            Ok(())
        }
    }

    /// Perform a non-blocking read of all queued raw `fanotify` events.
    pub fn drain_raw_events(&mut self) -> io::Result<Vec<RawFanotifyEvent>> {
        #[cfg(not(target_os = "linux"))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Linux fanotify watcher is only supported on Linux",
            ))
        }

        #[cfg(target_os = "linux")]
        {
            let raw = read_linux_fanotify_bytes(self.fd)?;
            if raw.is_empty() {
                return Ok(Vec::new());
            }
            Ok(parse_fanotify_events(&raw))
        }
    }

    /// Drain modified directories since the previous poll, mapping `FAN_Q_OVERFLOW` to
    /// `overflow_full_rescan = true` and dynamically marking newly created subdirectories.
    pub fn drain_dirty_dirs_detailed(&mut self) -> io::Result<WatcherDrainResult> {
        #[cfg(not(target_os = "linux"))]
        {
            Err(io::Error::new(
                io::ErrorKind::Unsupported,
                "Linux fanotify watcher is only supported on Linux",
            ))
        }

        #[cfg(target_os = "linux")]
        {
            let events = self.drain_raw_events()?;
            if events.is_empty() {
                return Ok(WatcherDrainResult {
                    dirty_dirs: Vec::new(),
                    overflow_full_rescan: false,
                });
            }

            let mut needs_resync = false;
            for ev in &events {
                if ev.is_overflow
                    || ((ev.mask & FAN_ONDIR) != 0
                        && (ev.mask & (FAN_CREATE | FAN_MOVED_TO | FAN_DELETE | FAN_MOVED_FROM))
                            != 0)
                {
                    needs_resync = true;
                }
            }
            if needs_resync {
                let _ = self.register_all_subdirs();
            }

            Ok(summarize_fanotify_events(&events, &self.watched_dirs))
        }
    }

    /// Convenience wrapper returning dirty directory paths (or `[""]` on overflow).
    pub fn drain_dirty_dirs(&mut self) -> io::Result<Vec<String>> {
        let res = self.drain_dirty_dirs_detailed()?;
        if res.overflow_full_rescan && res.dirty_dirs.is_empty() {
            Ok(vec![String::new()])
        } else {
            Ok(res.dirty_dirs)
        }
    }

    #[cfg(target_os = "linux")]
    fn register_all_subdirs(&mut self) -> io::Result<()> {
        let mut stack = vec![String::new()];
        let mut live_dirs = BTreeSet::new();

        while let Some(cur_rel) = stack.pop() {
            let abs = join_rel(&self.root, &cur_rel);
            let meta = if cur_rel.is_empty() {
                std::fs::metadata(&abs)
            } else {
                std::fs::symlink_metadata(&abs)
            };
            let meta = match meta {
                Ok(m) => m,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            };
            if !meta.file_type().is_dir() {
                continue;
            }

            let dont_follow = !cur_rel.is_empty();
            linux_fanotify_mark(self.fd, &abs, dont_follow)?;
            live_dirs.insert(cur_rel.clone());

            let entries = match std::fs::read_dir(&abs) {
                Ok(rd) => rd,
                Err(e)
                    if matches!(
                        e.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(e) => return Err(e),
            };
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                let fname = entry.file_name().to_string_lossy().into_owned();
                if fname == ".git" {
                    continue;
                }
                let child_meta = match std::fs::symlink_metadata(entry.path()) {
                    Ok(m) => m,
                    Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                    Err(e) => return Err(e),
                };
                if child_meta.file_type().is_dir() {
                    let next = if cur_rel.is_empty() {
                        fname
                    } else {
                        format!("{cur_rel}/{fname}")
                    };
                    stack.push(next);
                }
            }
        }

        self.watched_dirs = live_dirs;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for FanotifyWatcher {
    fn drop(&mut self) {
        if self.fd >= 0 {
            linux_close_fd(self.fd);
            self.fd = -1;
        }
    }
}

fn is_valid_child_segment(name: &str) -> bool {
    !name.is_empty()
        && name != "."
        && name != ".."
        && name != ".git"
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains('\0')
}

#[cfg(target_os = "linux")]
fn join_rel(root: &Path, rel: &str) -> PathBuf {
    if rel.is_empty() {
        root.to_path_buf()
    } else {
        root.join(rel)
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_fanotify_init() -> io::Result<i32> {
    let flags = FAN_CLASS_NOTIF | FAN_CLOEXEC | FAN_NONBLOCK | FAN_REPORT_DFID_NAME;
    // SAFETY: `fanotify_init(2)` takes pure integer bitmask flags with no pointer arguments.
    let fd = unsafe { libc::fanotify_init(flags, libc::O_RDONLY as u32) };
    if fd >= 0 {
        Ok(fd)
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_fanotify_mark(fd: i32, path: &Path, dont_follow: bool) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in watched path"))?;
    let mut flags = FAN_MARK_ADD | FAN_MARK_INODE | FAN_MARK_ONLYDIR;
    if dont_follow {
        flags |= FAN_MARK_DONT_FOLLOW;
    }
    // SAFETY: `fd` is a valid fanotify descriptor owned by `FanotifyWatcher` and `c_path`
    // is a valid NUL-terminated byte string.
    let rc = unsafe {
        libc::fanotify_mark(
            fd,
            flags,
            LINUX_FANOTIFY_WATCH_MASK,
            libc::AT_FDCWD,
            c_path.as_ptr(),
        )
    };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn read_linux_fanotify_bytes(fd: i32) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 16_384];
    loop {
        // SAFETY: `buf` is a valid writable byte array and `fd` is a non-blocking fanotify
        // descriptor owned by `FanotifyWatcher`.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n > 0 {
            if let Ok(count) = usize::try_from(n)
                && let Some(chunk) = buf.get(..count)
            {
                raw.extend_from_slice(chunk);
            }
            continue;
        }
        if n == 0 {
            break;
        }
        let err = io::Error::last_os_error();
        match err.kind() {
            io::ErrorKind::Interrupted => continue,
            io::ErrorKind::WouldBlock => break,
            _ => return Err(err),
        }
    }
    Ok(raw)
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_close_fd(fd: i32) {
    // SAFETY: `fd` is an open fanotify descriptor owned exclusively by this module.
    unsafe {
        libc::close(fd);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::TempDir;

    #[test]
    fn encode_and_parse_fanotify_normal_dfid_name_and_overflow_events() {
        let mut stream = Vec::new();
        stream.extend_from_slice(&encode_raw_fanotify_event(
            FAN_CREATE | FAN_CLOSE_WRITE,
            4242,
            Some("hello.rs"),
        ));
        stream.extend_from_slice(&encode_raw_fanotify_event(
            FAN_CREATE | FAN_ONDIR,
            4243,
            Some("subdir"),
        ));
        stream.extend_from_slice(&encode_raw_fanotify_event(FAN_MODIFY, 4244, None));
        stream.extend_from_slice(&encode_raw_fanotify_event(FAN_Q_OVERFLOW, 0, None));

        let events = parse_fanotify_events(&stream);
        assert_eq!(events.len(), 4);

        assert_eq!(
            events[0],
            RawFanotifyEvent {
                mask: FAN_CREATE | FAN_CLOSE_WRITE,
                pid: 4242,
                file_name: Some("hello.rs".into()),
                is_overflow: false,
            }
        );
        assert_eq!(
            events[1],
            RawFanotifyEvent {
                mask: FAN_CREATE | FAN_ONDIR,
                pid: 4243,
                file_name: Some("subdir".into()),
                is_overflow: false,
            }
        );
        assert_eq!(
            events[2],
            RawFanotifyEvent {
                mask: FAN_MODIFY,
                pid: 4244,
                file_name: None,
                is_overflow: false,
            }
        );
        assert_eq!(
            events[3],
            RawFanotifyEvent {
                mask: FAN_Q_OVERFLOW,
                pid: 0,
                file_name: None,
                is_overflow: true,
            }
        );

        let mut watched = BTreeSet::new();
        watched.insert(String::new());
        watched.insert("src".into());
        let summary = summarize_fanotify_events(&events, &watched);
        assert!(summary.overflow_full_rescan);
        assert!(summary.dirty_dirs.iter().any(|d| d.is_empty()));
        assert!(summary.dirty_dirs.iter().any(|d| d == "src"));
        assert!(summary.dirty_dirs.iter().any(|d| d == "subdir"));

        // Non-overflow batch keeps `overflow_full_rescan == false`.
        let normal_only = summarize_fanotify_events(&events[..2], &watched);
        assert!(!normal_only.overflow_full_rescan);
        assert!(normal_only.dirty_dirs.iter().any(|d| d == "subdir"));
    }

    #[test]
    fn parse_fanotify_events_skips_non_dfid_info_record_before_dfid_name() {
        // Construct an event carrying a leading FID info record followed by DFID_NAME.
        let fid_rec = [
            FAN_EVENT_INFO_TYPE_FID,
            0,
            24,
            0, // len = 24
            0,
            0,
            0,
            0,
            0,
            0,
            0,
            0, // fsid
            4,
            0,
            0,
            0, // handle_bytes = 4
            1,
            0,
            0,
            0, // handle_type = 1
            0xaa,
            0xbb,
            0xcc,
            0xdd, // f_handle
        ];
        let mut dfid_name_rec = Vec::new();
        dfid_name_rec.push(FAN_EVENT_INFO_TYPE_DFID_NAME);
        dfid_name_rec.push(0);
        dfid_name_rec.extend_from_slice(&32u16.to_ne_bytes()); // total 32 bytes
        dfid_name_rec.extend_from_slice(&[0u8; 8]); // fsid
        dfid_name_rec.extend_from_slice(&4u32.to_ne_bytes()); // handle_bytes = 4
        dfid_name_rec.extend_from_slice(&1i32.to_ne_bytes()); // handle_type = 1
        dfid_name_rec.extend_from_slice(&[1, 2, 3, 4]); // f_handle
        dfid_name_rec.extend_from_slice(b"mod.rs\0\0"); // 8 bytes -> total 32

        let total_len = (FAN_EVENT_METADATA_LEN + fid_rec.len() + dfid_name_rec.len()) as u32;
        let mut buf = Vec::new();
        buf.extend_from_slice(&total_len.to_ne_bytes());
        buf.push(FANOTIFY_METADATA_VERSION);
        buf.push(0);
        buf.extend_from_slice(&(FAN_EVENT_METADATA_LEN as u16).to_ne_bytes());
        buf.extend_from_slice(&FAN_CLOSE_WRITE.to_ne_bytes());
        buf.extend_from_slice(&FAN_NOFD.to_ne_bytes());
        buf.extend_from_slice(&777i32.to_ne_bytes());
        buf.extend_from_slice(&fid_rec);
        buf.extend_from_slice(&dfid_name_rec);

        let parsed = parse_fanotify_events(&buf);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].file_name.as_deref(), Some("mod.rs"));
        assert_eq!(parsed[0].pid, 777);
        assert!(!parsed[0].is_overflow);
    }

    #[test]
    fn parse_fanotify_events_safely_rejects_truncated_and_malformed_buffers() {
        // Empty and truncated headers.
        assert!(parse_fanotify_events(&[]).is_empty());
        assert!(parse_fanotify_events(&[0u8; 23]).is_empty());

        // Zero `event_len` must terminate cleanly (no infinite loop).
        let zero_len = [0u8; 32];
        assert!(parse_fanotify_events(&zero_len).is_empty());

        // Wrong metadata version must stop safely.
        let mut bad_vers = encode_raw_fanotify_event(FAN_MODIFY, 1, Some("a.txt"));
        bad_vers[4] = 99;
        assert!(parse_fanotify_events(&bad_vers).is_empty());

        // `metadata_len < 24` must stop safely.
        let mut short_meta = encode_raw_fanotify_event(FAN_MODIFY, 1, None);
        short_meta[6..8].copy_from_slice(&16u16.to_ne_bytes());
        assert!(parse_fanotify_events(&short_meta).is_empty());

        // Truncated trailing bytes after a valid event preserve the valid prefix.
        let mut valid_plus_trunc = encode_raw_fanotify_event(FAN_DELETE, 9, Some("gone.txt"));
        let mut second = encode_raw_fanotify_event(FAN_CREATE, 10, Some("partial.txt"));
        second.truncate(second.len() - 5);
        valid_plus_trunc.extend_from_slice(&second);
        let parsed = parse_fanotify_events(&valid_plus_trunc);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].file_name.as_deref(), Some("gone.txt"));

        // Corrupt inner info record (`info_len == 0` and huge `handle_bytes`) never panics.
        let mut bad_info = encode_raw_fanotify_event(FAN_CREATE, 11, Some("x.txt"));
        bad_info[FAN_EVENT_METADATA_LEN + 2..FAN_EVENT_METADATA_LEN + 4]
            .copy_from_slice(&0u16.to_ne_bytes());
        let parsed_bad_info = parse_fanotify_events(&bad_info);
        assert_eq!(parsed_bad_info.len(), 1);
        assert_eq!(parsed_bad_info[0].file_name, None);

        let mut huge_handle = encode_raw_fanotify_event(FAN_CREATE, 12, Some("y.txt"));
        huge_handle[FAN_EVENT_METADATA_LEN + 12..FAN_EVENT_METADATA_LEN + 16]
            .copy_from_slice(&u32::MAX.to_ne_bytes());
        let parsed_huge = parse_fanotify_events(&huge_handle);
        assert_eq!(parsed_huge.len(), 1);
        assert_eq!(parsed_huge[0].file_name, None);
    }

    #[test]
    fn probe_and_watch_honest_host_gated_behavior() {
        let available = probe_fanotify_available();
        let dir = TempDir::new().unwrap();
        std::fs::create_dir_all(dir.path().join("pkg")).unwrap();

        if !available {
            assert!(
                FanotifyWatcher::watch(dir.path()).is_err(),
                "when fanotify probe is false, FanotifyWatcher::watch must fail closed for inotify fallback"
            );
        } else {
            let mut watcher = FanotifyWatcher::watch(dir.path()).unwrap();
            assert_eq!(watcher.root(), dir.path());
            assert!(watcher.watched_dir_count() >= 2);
            std::fs::write(dir.path().join("pkg/new.txt"), b"fanotify live\n").unwrap();
            let res = watcher.drain_dirty_dirs_detailed().unwrap();
            assert!(
                !res.dirty_dirs.is_empty() || res.overflow_full_rescan,
                "live fanotify watcher should report dirty dirs on write"
            );
        }
    }
}
