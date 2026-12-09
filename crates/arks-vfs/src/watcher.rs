//! Clean-room OS FS-Watcher (`inotify` on Linux with dynamic subdirectory registration
//! and `IN_Q_OVERFLOW` fail-safe rescan + portable directory-state snapshot detector
//! everywhere) emitting `dirty_dir_hints` for `DirstateV2::scan_incremental`.

use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet};
use std::ffi::OsStr;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

// Portable Linux UAPI `inotify` event bitmask constants (`include/uapi/linux/inotify.h`),
// exposed across all host OSes for deterministic event processing and overflow testing.
pub const INOTIFY_IN_MODIFY: u32 = 0x0000_0002;
pub const INOTIFY_IN_ATTRIB: u32 = 0x0000_0004;
pub const INOTIFY_IN_CLOSE_WRITE: u32 = 0x0000_0008;
pub const INOTIFY_IN_MOVED_FROM: u32 = 0x0000_0040;
pub const INOTIFY_IN_MOVED_TO: u32 = 0x0000_0080;
pub const INOTIFY_IN_CREATE: u32 = 0x0000_0100;
pub const INOTIFY_IN_DELETE: u32 = 0x0000_0200;
pub const INOTIFY_IN_DELETE_SELF: u32 = 0x0000_0400;
pub const INOTIFY_IN_MOVE_SELF: u32 = 0x0000_0800;
pub const INOTIFY_IN_Q_OVERFLOW: u32 = 0x0000_4000;
pub const INOTIFY_IN_IGNORED: u32 = 0x0000_8000;
pub const INOTIFY_IN_ISDIR: u32 = 0x4000_0000;

const INOTIFY_EVENT_HEADER_LEN: usize = 16;
const FNV1A_OFFSET_BASIS: u64 = 0xcbf2_9ce4_8422_2325;
const FNV1A_PRIME: u64 = 0x0000_0100_0000_01b3;
/// Racy mtime window covering Windows NTFS 15.625 ms timer granularity and coarse ext4 ticks.
const RACY_POLL_WINDOW_NS: u128 = 30_000_000;
/// Upper bound for bounded content hashing of recently touched regular files in poll mode.
const RACY_CONTENT_HASH_MAX_BYTES: u64 = 64 * 1024;

#[cfg(target_os = "linux")]
const LINUX_INOTIFY_WATCH_MASK: u32 = libc::IN_MODIFY
    | libc::IN_ATTRIB
    | libc::IN_CLOSE_WRITE
    | libc::IN_CREATE
    | libc::IN_DELETE
    | libc::IN_MOVED_FROM
    | libc::IN_MOVED_TO
    | libc::IN_DELETE_SELF
    | libc::IN_MOVE_SELF;

/// Active watcher implementation selected for the current host OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WatchBackend {
    LinuxFanotify,
    LinuxInotify,
    MacosFsEvents,
    WindowsReadDirectoryChanges,
    DirectoryMtimePoll,
}

/// Structured result of draining dirty directories from [`DirtyDirWatcher`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WatcherDrainResult {
    pub dirty_dirs: Vec<String>,
    pub overflow_full_rescan: bool,
}

/// Parsed Linux `struct inotify_event` record (portable across all host OSes).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RawInotifyEvent {
    pub wd: i32,
    pub mask: u32,
    pub cookie: u32,
    pub name: String,
}

/// Pure-Rust safe parser for raw native-endian Linux `struct inotify_event` buffers:
/// `{ wd: i32, mask: u32, cookie: u32, len: u32, name[len] }`.
///
/// Strips NUL termination/padding from `name` and safely rejects truncated trailing
/// headers or oversized `name_len` values without panicking or overflowing.
pub fn parse_inotify_events(buf: &[u8]) -> Vec<RawInotifyEvent> {
    let mut events = Vec::new();
    let mut off = 0usize;

    while let Some(header_end) = off.checked_add(INOTIFY_EVENT_HEADER_LEN) {
        let Some(hdr) = buf.get(off..header_end) else {
            break;
        };
        let wd = i32::from_ne_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]);
        let mask = u32::from_ne_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let cookie = u32::from_ne_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]);
        let name_len = u32::from_ne_bytes([hdr[12], hdr[13], hdr[14], hdr[15]]) as usize;

        let Some(event_end) = header_end.checked_add(name_len) else {
            break;
        };
        let Some(name_slice) = buf.get(header_end..event_end) else {
            break;
        };

        let nul_pos = name_slice
            .iter()
            .position(|&b| b == 0)
            .unwrap_or(name_slice.len());
        let name = String::from_utf8_lossy(&name_slice[..nul_pos]).into_owned();

        events.push(RawInotifyEvent {
            wd,
            mask,
            cookie,
            name,
        });
        off = event_end;
    }

    events
}

/// Encode a single native-endian Linux `struct inotify_event` record.
///
/// Portable helper for deterministic unit and stress tests of `IN_Q_OVERFLOW` and
/// dynamic subdirectory events (`IN_CREATE | IN_ISDIR`) across Linux, macOS, and Windows.
pub fn encode_raw_inotify_event(wd: i32, mask: u32, cookie: u32, name: Option<&str>) -> Vec<u8> {
    let mut name_padded = Vec::new();
    if let Some(n) = name.filter(|s| !s.is_empty()) {
        name_padded.extend_from_slice(n.as_bytes());
        name_padded.push(0);
        let pad = (4 - (name_padded.len() & 3)) & 3;
        name_padded.resize(name_padded.len() + pad, 0);
    }

    let name_len = u32::try_from(name_padded.len()).unwrap_or(u32::MAX);
    name_padded.truncate(name_len as usize);

    let mut out = Vec::with_capacity(INOTIFY_EVENT_HEADER_LEN + name_padded.len());
    out.extend_from_slice(&wd.to_ne_bytes());
    out.extend_from_slice(&mask.to_ne_bytes());
    out.extend_from_slice(&cookie.to_ne_bytes());
    out.extend_from_slice(&name_len.to_ne_bytes());
    out.extend_from_slice(&name_padded);
    out
}

/// Deterministic directory state fingerprint resilient to coarse filesystem mtime
/// ticks (e.g., Windows NTFS 15.6 ms timer granularity) and in-place file edits.
#[derive(Debug, Clone, PartialEq, Eq)]
struct DirFingerprint {
    dir_mtime_ns: u128,
    max_entry_mtime_ns: u128,
    child_count: usize,
    child_digest: u64,
    racy_file_hashes: BTreeMap<String, u64>,
}

impl DirFingerprint {
    /// Returns `true` if metadata changed or if any recently touched small regular file
    /// changed content within the coarse mtime tick window.
    fn has_changed_from(&self, prev: &Self) -> bool {
        if self.dir_mtime_ns != prev.dir_mtime_ns
            || self.max_entry_mtime_ns != prev.max_entry_mtime_ns
            || self.child_count != prev.child_count
            || self.child_digest != prev.child_digest
        {
            return true;
        }
        for (name, hash) in &self.racy_file_hashes {
            if let Some(prev_hash) = prev.racy_file_hashes.get(name)
                && prev_hash != hash
            {
                return true;
            }
        }
        false
    }
}

struct ChildDigestEntry {
    name: String,
    kind: u8,
    executable: u8,
    size: u64,
    mtime_ns: u128,
    ctime_ns: i128,
    ino: u64,
    symlink_target_len: u64,
    symlink_target_hash: u64,
}

/// Lightweight directory change watcher feeding `DirstateV2::scan_incremental`.
#[derive(Debug)]
pub struct DirtyDirWatcher {
    root: PathBuf,
    backend: WatchBackend,
    dir_states: BTreeMap<String, DirFingerprint>,
    last_poll_ns: u128,
    #[cfg(target_os = "linux")]
    fanotify: Option<crate::watcher_fanotify::FanotifyWatcher>,
    #[cfg(target_os = "linux")]
    inotify_fd: Option<i32>,
    #[cfg(target_os = "linux")]
    wd_to_rel: BTreeMap<i32, String>,
    #[cfg(target_os = "linux")]
    rel_to_wd: BTreeMap<String, i32>,
    #[cfg(target_os = "macos")]
    macos_fsevents: Option<crate::watcher_macos::MacosFsEventsWatcher>,
    #[cfg(target_os = "windows")]
    windows_rdcw: Option<crate::watcher_windows::WindowsRdcwWatcher>,
}

impl DirtyDirWatcher {
    /// Start watching `root` using the preferred native OS watcher backend:
    /// - Linux: `inotify` non-blocking FD (zero privileges required)
    /// - macOS: native `FSEvents` CoreServices stream
    /// - Windows: native overlapped `ReadDirectoryChangesW`
    ///
    /// Gracefully falls back to portable directory-state tracking when kernel watch
    /// initialization fails or hits watch limits.
    pub fn watch(root: impl AsRef<Path>) -> io::Result<Self> {
        let root_buf = root.as_ref().to_path_buf();
        let poll_start_ns = current_time_ns();
        let racy_cutoff_ns = poll_start_ns.saturating_sub(RACY_POLL_WINDOW_NS);
        let mut dir_states = BTreeMap::new();

        #[cfg(target_os = "linux")]
        {
            let mut watch_state = LinuxInitWatchState::new();
            collect_dir_states_inner(
                &root_buf,
                racy_cutoff_ns,
                &mut dir_states,
                Some(&mut watch_state),
            )?;
            if watch_state.rel_to_wd.contains_key("")
                && let Some(fd) = watch_state.fd.take()
            {
                let wd_to_rel = std::mem::take(&mut watch_state.wd_to_rel);
                let rel_to_wd = std::mem::take(&mut watch_state.rel_to_wd);
                return Ok(Self {
                    root: root_buf,
                    backend: WatchBackend::LinuxInotify,
                    dir_states,
                    last_poll_ns: poll_start_ns,
                    fanotify: None,
                    inotify_fd: Some(fd),
                    wd_to_rel,
                    rel_to_wd,
                });
            }
            watch_state.abort_and_close();
        }

        #[cfg(not(target_os = "linux"))]
        collect_dir_states(&root_buf, racy_cutoff_ns, &mut dir_states)?;

        #[cfg(target_os = "macos")]
        {
            if let Ok(macos) = crate::watcher_macos::MacosFsEventsWatcher::watch(&root_buf) {
                return Ok(Self {
                    root: root_buf,
                    backend: WatchBackend::MacosFsEvents,
                    dir_states,
                    last_poll_ns: poll_start_ns,
                    macos_fsevents: Some(macos),
                });
            }
        }

        #[cfg(target_os = "windows")]
        {
            if let Ok(rdcw) = crate::watcher_windows::WindowsRdcwWatcher::watch(&root_buf) {
                return Ok(Self {
                    root: root_buf,
                    backend: WatchBackend::WindowsReadDirectoryChanges,
                    dir_states,
                    last_poll_ns: poll_start_ns,
                    windows_rdcw: Some(rdcw),
                });
            }
        }

        Ok(Self {
            root: root_buf,
            backend: WatchBackend::DirectoryMtimePoll,
            dir_states,
            last_poll_ns: poll_start_ns,
            #[cfg(target_os = "linux")]
            fanotify: None,
            #[cfg(target_os = "linux")]
            inotify_fd: None,
            #[cfg(target_os = "linux")]
            wd_to_rel: BTreeMap::new(),
            #[cfg(target_os = "linux")]
            rel_to_wd: BTreeMap::new(),
            #[cfg(target_os = "macos")]
            macos_fsevents: None,
            #[cfg(target_os = "windows")]
            windows_rdcw: None,
        })
    }

    /// Start watching `root`, preferring Linux `fanotify` (`FAN_CLASS_NOTIF | FAN_REPORT_DFID_NAME`)
    /// when host privileges permit and transparently falling back to [`Self::watch`] (`inotify`
    /// on Linux, `FSEvents` on macOS, `ReadDirectoryChangesW` on Windows, or poll fallback).
    pub fn watch_prefer_fanotify(root: impl AsRef<Path>) -> io::Result<Self> {
        #[cfg(target_os = "linux")]
        {
            let root_buf = root.as_ref().to_path_buf();
            if let Ok(fan) = crate::watcher_fanotify::FanotifyWatcher::watch(&root_buf) {
                let poll_start_ns = current_time_ns();
                let racy_cutoff_ns = poll_start_ns.saturating_sub(RACY_POLL_WINDOW_NS);
                let mut dir_states = BTreeMap::new();
                collect_dir_states(&root_buf, racy_cutoff_ns, &mut dir_states)?;
                return Ok(Self {
                    root: root_buf,
                    backend: WatchBackend::LinuxFanotify,
                    dir_states,
                    last_poll_ns: poll_start_ns,
                    fanotify: Some(fan),
                    inotify_fd: None,
                    wd_to_rel: BTreeMap::new(),
                    rel_to_wd: BTreeMap::new(),
                });
            }
        }
        Self::watch(root)
    }

    pub fn backend(&self) -> WatchBackend {
        self.backend
    }

    /// Number of active directory watches tracked by this watcher.
    pub fn watched_dir_count(&self) -> usize {
        #[cfg(target_os = "linux")]
        if self.backend == WatchBackend::LinuxFanotify
            && let Some(ref fan) = self.fanotify
        {
            return fan.watched_dir_count();
        }
        #[cfg(target_os = "linux")]
        if self.backend == WatchBackend::LinuxInotify {
            return self.wd_to_rel.len();
        }
        self.dir_states.len()
    }

    /// Cleanly degrade from any native OS watcher to `DirectoryMtimePoll`, closing active
    /// kernel watch handles and refreshing the baseline directory snapshot.
    #[allow(dead_code)]
    fn degrade_to_poll_fallback(&mut self) -> io::Result<()> {
        #[cfg(target_os = "linux")]
        {
            self.fanotify = None;
            if let Some(fd) = self.inotify_fd.take() {
                linux_close_fd(fd);
            }
            self.wd_to_rel.clear();
            self.rel_to_wd.clear();
        }
        #[cfg(target_os = "macos")]
        {
            self.macos_fsevents = None;
        }
        #[cfg(target_os = "windows")]
        {
            self.windows_rdcw = None;
        }
        self.backend = WatchBackend::DirectoryMtimePoll;
        let poll_start_ns = current_time_ns();
        let racy_cutoff_ns = poll_start_ns.saturating_sub(RACY_POLL_WINDOW_NS);
        let mut current = BTreeMap::new();
        collect_dir_states(&self.root, racy_cutoff_ns, &mut current)?;
        self.dir_states = current;
        self.last_poll_ns = poll_start_ns;
        Ok(())
    }

    /// Drain modified repository-relative directory paths since the last call.
    pub fn drain_dirty_dirs(&mut self) -> io::Result<Vec<String>> {
        let res = self.drain_dirty_dirs_detailed()?;
        if res.overflow_full_rescan && res.dirty_dirs.is_empty() {
            Ok(vec![String::new()])
        } else {
            Ok(res.dirty_dirs)
        }
    }

    /// Drain modified repository-relative directory paths since the last call,
    /// including overflow status for fail-safe full-rescan escalation.
    pub fn drain_dirty_dirs_detailed(&mut self) -> io::Result<WatcherDrainResult> {
        #[cfg(target_os = "linux")]
        if self.backend == WatchBackend::LinuxFanotify
            && let Some(ref mut fan) = self.fanotify
        {
            return fan.drain_dirty_dirs_detailed();
        }

        #[cfg(target_os = "linux")]
        if self.backend == WatchBackend::LinuxInotify
            && let Some(fd) = self.inotify_fd
        {
            let raw = read_linux_inotify_bytes(fd)?;
            if raw.is_empty() {
                return Ok(WatcherDrainResult {
                    dirty_dirs: Vec::new(),
                    overflow_full_rescan: false,
                });
            }
            return self.process_raw_inotify_bytes(&raw);
        }

        #[cfg(target_os = "macos")]
        if self.backend == WatchBackend::MacosFsEvents
            && let Some(ref macos) = self.macos_fsevents
        {
            let (dirty_dirs, overflow_full_rescan) = macos.drain_dirty_dirs_flushed();
            return Ok(WatcherDrainResult {
                dirty_dirs,
                overflow_full_rescan,
            });
        }

        #[cfg(target_os = "windows")]
        if self.backend == WatchBackend::WindowsReadDirectoryChanges
            && let Some(ref rdcw) = self.windows_rdcw
        {
            let (dirty_dirs, overflow_full_rescan) = rdcw.drain_dirty_dirs();
            return Ok(WatcherDrainResult {
                dirty_dirs,
                overflow_full_rescan,
            });
        }

        // Cross-platform directory-state delta check (resilient to coarse NTFS/HFS mtime ticks).
        let poll_start_ns = current_time_ns();
        let racy_cutoff_ns = self
            .last_poll_ns
            .min(poll_start_ns)
            .saturating_sub(RACY_POLL_WINDOW_NS);
        let mut dirty: BTreeSet<String> = BTreeSet::new();
        let mut current = BTreeMap::new();
        collect_dir_states(&self.root, racy_cutoff_ns, &mut current)?;
        for (rel, fp) in &current {
            if self
                .dir_states
                .get(rel)
                .is_none_or(|prev| fp.has_changed_from(prev))
            {
                dirty.insert(rel.clone());
            }
        }
        for old_rel in self.dir_states.keys() {
            if !current.contains_key(old_rel) {
                dirty.insert(old_rel.clone());
            }
        }
        self.dir_states = current;
        self.last_poll_ns = poll_start_ns;
        Ok(WatcherDrainResult {
            dirty_dirs: dirty.into_iter().collect(),
            overflow_full_rescan: false,
        })
    }

    /// Process a raw native-endian Linux `inotify_event` byte buffer against this watcher.
    ///
    /// Available on all host OSes (zero `unsafe`) so `IN_Q_OVERFLOW` fail-safe recovery
    /// and dynamic nested-directory watch registration (`IN_CREATE | IN_ISDIR`) can be
    /// exercised deterministically on Linux, macOS, and Windows.
    pub fn process_raw_inotify_bytes(&mut self, bytes: &[u8]) -> io::Result<WatcherDrainResult> {
        let events = parse_inotify_events(bytes);
        let mut dirty: BTreeSet<String> = BTreeSet::new();
        let mut overflow_full_rescan = false;
        #[cfg(target_os = "linux")]
        let mut rebound_wds: BTreeSet<i32> = BTreeSet::new();

        for ev in events {
            if ev.wd < 0 || (ev.mask & INOTIFY_IN_Q_OVERFLOW) != 0 {
                overflow_full_rescan = true;
                continue;
            }

            if (ev.mask & (INOTIFY_IN_IGNORED | INOTIFY_IN_DELETE_SELF | INOTIFY_IN_MOVE_SELF)) != 0
            {
                if self.handle_watch_removed_event(
                    &ev,
                    &mut dirty,
                    #[cfg(target_os = "linux")]
                    &rebound_wds,
                )? {
                    overflow_full_rescan = true;
                }
                continue;
            }

            let Some(rel) = self.resolve_watch_rel(ev.wd) else {
                continue;
            };
            dirty.insert(rel.clone());

            let is_dir_create_or_move_in = (ev.mask & (INOTIFY_IN_CREATE | INOTIFY_IN_MOVED_TO))
                != 0
                && (ev.mask & INOTIFY_IN_ISDIR) != 0;

            if is_dir_create_or_move_in && is_valid_child_dir_name(&ev.name) {
                let child_rel = join_rel_path(&rel, &ev.name);
                dirty.insert(child_rel.clone());
                if self.register_dir_tree(
                    &child_rel,
                    &mut dirty,
                    #[cfg(target_os = "linux")]
                    &mut rebound_wds,
                )? {
                    overflow_full_rescan = true;
                }
            } else if (ev.mask & (INOTIFY_IN_DELETE | INOTIFY_IN_MOVED_FROM)) != 0
                && (ev.mask & INOTIFY_IN_ISDIR) != 0
                && is_valid_child_dir_name(&ev.name)
            {
                let child_rel = join_rel_path(&rel, &ev.name);
                dirty.insert(child_rel);
            }
        }

        if overflow_full_rescan {
            self.resync_all_watches(&mut dirty)?;
        }

        Ok(WatcherDrainResult {
            dirty_dirs: dirty.into_iter().collect(),
            overflow_full_rescan,
        })
    }

    fn resolve_watch_rel(&self, wd: i32) -> Option<String> {
        #[cfg(target_os = "linux")]
        if self.backend == WatchBackend::LinuxInotify {
            return self.wd_to_rel.get(&wd).cloned();
        }
        if wd >= 0 { Some(String::new()) } else { None }
    }

    /// Returns `Ok(true)` when a watch removal / unmapped `IN_MOVE_SELF` requires a
    /// fail-safe `overflow_full_rescan` so no moved subtree can ever go blind.
    fn handle_watch_removed_event(
        &mut self,
        ev: &RawInotifyEvent,
        dirty: &mut BTreeSet<String>,
        #[cfg(target_os = "linux")] rebound_wds: &BTreeSet<i32>,
    ) -> io::Result<bool> {
        #[cfg(target_os = "linux")]
        if self.backend == WatchBackend::LinuxInotify {
            // `vfs_rename` emits `IN_MOVED_TO` before `IN_MOVE_SELF`. If `ev.wd` was just
            // rebound to its new repository-relative path in the same batch or an earlier
            // batch, verify it still maps to the same kernel watch and keep it alive.
            let is_move_self_only = (ev.mask & INOTIFY_IN_MOVE_SELF) != 0
                && (ev.mask & (INOTIFY_IN_IGNORED | INOTIFY_IN_DELETE_SELF)) == 0;
            if is_move_self_only {
                if rebound_wds.contains(&ev.wd) {
                    if let Some(rel) = self.wd_to_rel.get(&ev.wd).cloned() {
                        dirty.insert(rel.clone());
                        if let Some(parent) = parent_rel_path(&rel) {
                            dirty.insert(parent);
                        }
                    }
                    return Ok(false);
                }

                if let Some(rel) = self.wd_to_rel.get(&ev.wd).cloned()
                    && let Some(fd) = self.inotify_fd
                {
                    let abs = join_rel(&self.root, &rel);
                    let meta_is_dir = if rel.is_empty() {
                        fs::metadata(&abs).is_ok_and(|m| m.file_type().is_dir())
                    } else {
                        fs::symlink_metadata(&abs).is_ok_and(|m| m.file_type().is_dir())
                    };
                    if meta_is_dir {
                        let dont_follow = !rel.is_empty();
                        match linux_inotify_add_watch(fd, &abs, dont_follow) {
                            Ok(checked_wd) if checked_wd == ev.wd => {
                                dirty.insert(rel.clone());
                                if let Some(parent) = parent_rel_path(&rel) {
                                    dirty.insert(parent);
                                }
                                return Ok(false);
                            }
                            Ok(other_wd) => {
                                if !self.wd_to_rel.contains_key(&other_wd) {
                                    linux_inotify_rm_watch(fd, other_wd);
                                }
                            }
                            Err(err) if is_watch_limit_error(&err) => {
                                self.degrade_to_poll_fallback()?;
                                dirty.insert(rel.clone());
                                if let Some(parent) = parent_rel_path(&rel) {
                                    dirty.insert(parent);
                                }
                                return Ok(true);
                            }
                            Err(_) => {}
                        }
                    }
                }
            }

            let needs_rm_watch = (ev.mask & INOTIFY_IN_IGNORED) == 0;
            if let Some(removed_rel) =
                remove_watch_by_wd(&mut self.wd_to_rel, &mut self.rel_to_wd, ev.wd)
            {
                if needs_rm_watch && let Some(fd) = self.inotify_fd {
                    linux_inotify_rm_watch(fd, ev.wd);
                }
                dirty.insert(removed_rel.clone());
                if let Some(parent) = parent_rel_path(&removed_rel) {
                    dirty.insert(parent);
                }
                if !removed_rel.is_empty() {
                    let prefix = format!("{removed_rel}/");
                    let stale_children: Vec<String> = self
                        .rel_to_wd
                        .keys()
                        .filter(|k| k.starts_with(&prefix))
                        .cloned()
                        .collect();
                    for child in stale_children {
                        if let Some(child_wd) =
                            remove_watch_by_rel(&mut self.wd_to_rel, &mut self.rel_to_wd, &child)
                            && let Some(fd) = self.inotify_fd
                        {
                            linux_inotify_rm_watch(fd, child_wd);
                        }
                        dirty.insert(child);
                    }
                }
                return Ok(is_move_self_only);
            }
            return Ok(false);
        }

        let _ = ev;
        dirty.insert(String::new());
        Ok(false)
    }

    /// Recursively discover `rel` and every nested subdirectory currently present on disk
    /// (skipping `.git` and symlinks to directories), arming Linux `inotify` watches before
    /// reading children to close the nested `mkdir -p` registration race.
    ///
    /// Returns `Ok(true)` if a kernel watch-limit error (`ENOSPC` / `EMFILE` / `ENOMEM`)
    /// occurred (after degrading cleanly to `DirectoryMtimePoll`) so the caller also
    /// escalates to `overflow_full_rescan = true` on this drain.
    fn register_dir_tree(
        &mut self,
        rel: &str,
        dirty: &mut BTreeSet<String>,
        #[cfg(target_os = "linux")] rebound_wds: &mut BTreeSet<i32>,
    ) -> io::Result<bool> {
        let mut stack: Vec<String> = vec![rel.to_string()];
        #[cfg(target_os = "linux")]
        let mut hit_watch_limit = false;
        #[cfg(not(target_os = "linux"))]
        let hit_watch_limit = false;

        while let Some(cur_rel) = stack.pop() {
            let abs = join_rel(&self.root, &cur_rel);

            let meta = match fs::symlink_metadata(&abs) {
                Ok(m) => m,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            };
            // Never follow symlinks to directories.
            if !meta.file_type().is_dir() {
                continue;
            }

            dirty.insert(cur_rel.clone());

            // Arm the Linux inotify watch BEFORE calling `read_dir` so subdirectories
            // created concurrently after `read_dir` are captured by the kernel queue.
            #[cfg(target_os = "linux")]
            if self.backend == WatchBackend::LinuxInotify
                && let Some(fd) = self.inotify_fd
            {
                let dont_follow = !cur_rel.is_empty();
                match linux_inotify_add_watch(fd, &abs, dont_follow) {
                    Ok(wd) => {
                        if let Some(prev_wd) = bind_watch_mapping(
                            &mut self.wd_to_rel,
                            &mut self.rel_to_wd,
                            wd,
                            cur_rel.clone(),
                        ) {
                            linux_inotify_rm_watch(fd, prev_wd);
                        }
                        rebound_wds.insert(wd);
                    }
                    Err(err) if is_watch_limit_error(&err) => {
                        self.degrade_to_poll_fallback()?;
                        hit_watch_limit = true;
                    }
                    Err(err) if is_benign_watch_race_error(&err) => {
                        continue;
                    }
                    Err(err) => return Err(err),
                }
            }

            let entries = match fs::read_dir(&abs) {
                Ok(rd) => rd,
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            };
            for entry in entries {
                let entry = match entry {
                    Ok(e) => e,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err),
                };
                let fname = entry.file_name().to_string_lossy().into_owned();
                if fname == ".git" {
                    continue;
                }
                let child_path = entry.path();
                let child_meta = match fs::symlink_metadata(&child_path) {
                    Ok(m) => m,
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(err) => return Err(err),
                };
                if child_meta.file_type().is_dir() {
                    stack.push(join_rel_path(&cur_rel, &fname));
                }
            }
        }

        Ok(hit_watch_limit)
    }

    /// Re-walk `self.root` after an event-queue overflow or watch-limit error, resyncing
    /// `dir_states`, pruning vanished watches, and adding missing Linux `inotify` watches.
    fn resync_all_watches(&mut self, dirty: &mut BTreeSet<String>) -> io::Result<()> {
        let poll_start_ns = current_time_ns();
        let racy_cutoff_ns = poll_start_ns.saturating_sub(RACY_POLL_WINDOW_NS);
        let mut current = BTreeMap::new();
        collect_dir_states(&self.root, racy_cutoff_ns, &mut current)?;

        dirty.insert(String::new());
        for rel in current.keys() {
            dirty.insert(rel.clone());
        }
        for old_rel in self.dir_states.keys() {
            if !current.contains_key(old_rel) {
                dirty.insert(old_rel.clone());
            }
        }

        #[cfg(target_os = "linux")]
        let mut hit_watch_limit = false;

        #[cfg(target_os = "linux")]
        if self.backend == WatchBackend::LinuxInotify
            && let Some(fd) = self.inotify_fd
        {
            let stale: Vec<String> = self
                .rel_to_wd
                .keys()
                .filter(|rel| !current.contains_key(rel.as_str()))
                .cloned()
                .collect();
            for rel in stale {
                if let Some(wd) =
                    remove_watch_by_rel(&mut self.wd_to_rel, &mut self.rel_to_wd, &rel)
                {
                    linux_inotify_rm_watch(fd, wd);
                }
                dirty.insert(rel);
            }

            for rel in current.keys() {
                let abs = join_rel(&self.root, rel);
                let dont_follow = !rel.is_empty();
                match linux_inotify_add_watch(fd, &abs, dont_follow) {
                    Ok(wd) => {
                        if let Some(prev_wd) = bind_watch_mapping(
                            &mut self.wd_to_rel,
                            &mut self.rel_to_wd,
                            wd,
                            rel.clone(),
                        ) {
                            linux_inotify_rm_watch(fd, prev_wd);
                        }
                    }
                    Err(err) if is_watch_limit_error(&err) => {
                        hit_watch_limit = true;
                        break;
                    }
                    Err(err) if !rel.is_empty() && is_benign_watch_race_error(&err) => {
                        if let Some(wd) =
                            remove_watch_by_rel(&mut self.wd_to_rel, &mut self.rel_to_wd, rel)
                        {
                            linux_inotify_rm_watch(fd, wd);
                        }
                    }
                    Err(err) => return Err(err),
                }
            }
        }

        #[cfg(target_os = "linux")]
        if hit_watch_limit {
            self.degrade_to_poll_fallback()?;
            for rel in self.dir_states.keys() {
                dirty.insert(rel.clone());
            }
            return Ok(());
        }

        self.dir_states = current;
        self.last_poll_ns = poll_start_ns;
        Ok(())
    }
}

#[cfg(target_os = "linux")]
impl Drop for DirtyDirWatcher {
    fn drop(&mut self) {
        if let Some(fd) = self.inotify_fd.take() {
            linux_close_fd(fd);
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_inotify_init() -> Option<i32> {
    // SAFETY: `inotify_init1` with `IN_NONBLOCK | IN_CLOEXEC` has no pointer invariants.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd >= 0 { Some(fd) } else { None }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_inotify_add_watch(fd: i32, path: &Path, dont_follow: bool) -> io::Result<i32> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    let c_path = CString::new(path.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL byte in watched path"))?;
    let mask = if dont_follow {
        LINUX_INOTIFY_WATCH_MASK | libc::IN_DONT_FOLLOW | libc::IN_ONLYDIR
    } else {
        LINUX_INOTIFY_WATCH_MASK
    };
    // SAFETY: `fd` is a valid inotify descriptor owned by `DirtyDirWatcher` and `c_path`
    // is a NUL-terminated byte string.
    let wd = unsafe { libc::inotify_add_watch(fd, c_path.as_ptr(), mask) };
    if wd >= 0 {
        Ok(wd)
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_inotify_rm_watch(fd: i32, wd: i32) {
    // SAFETY: `fd` is a valid inotify descriptor owned by `DirtyDirWatcher` and `wd` is a
    // watch descriptor previously associated with `fd`; the kernel ignores invalid/already
    // removed descriptors by returning `-1` (`EINVAL`).
    unsafe {
        libc::inotify_rm_watch(fd, wd);
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn read_linux_inotify_bytes(fd: i32) -> io::Result<Vec<u8>> {
    let mut raw = Vec::new();
    let mut buf = [0u8; 16_384];
    loop {
        // SAFETY: `buf` is a valid writable byte array and `fd` is a non-blocking inotify
        // descriptor owned by `DirtyDirWatcher`.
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
    // SAFETY: `fd` was returned by `inotify_init1` and is owned exclusively by the caller.
    unsafe {
        libc::close(fd);
    }
}

#[cfg(target_os = "linux")]
fn is_watch_limit_error(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::ENOSPC | libc::EMFILE | libc::ENOMEM)
    )
}

#[cfg(target_os = "linux")]
fn is_benign_watch_race_error(err: &io::Error) -> bool {
    err.kind() == io::ErrorKind::NotFound
        || matches!(err.raw_os_error(), Some(libc::ENOTDIR | libc::ELOOP))
}

#[cfg(target_os = "linux")]
fn bind_watch_mapping(
    wd_to_rel: &mut BTreeMap<i32, String>,
    rel_to_wd: &mut BTreeMap<String, i32>,
    wd: i32,
    rel: String,
) -> Option<i32> {
    if let Some(prev_rel) = wd_to_rel.insert(wd, rel.clone())
        && prev_rel != rel
    {
        rel_to_wd.remove(&prev_rel);
    }
    if let Some(prev_wd) = rel_to_wd.insert(rel, wd)
        && prev_wd != wd
    {
        wd_to_rel.remove(&prev_wd);
        return Some(prev_wd);
    }
    None
}

#[cfg(target_os = "linux")]
fn remove_watch_by_wd(
    wd_to_rel: &mut BTreeMap<i32, String>,
    rel_to_wd: &mut BTreeMap<String, i32>,
    wd: i32,
) -> Option<String> {
    let rel = wd_to_rel.remove(&wd)?;
    if rel_to_wd.get(&rel) == Some(&wd) {
        rel_to_wd.remove(&rel);
    }
    Some(rel)
}

#[cfg(target_os = "linux")]
fn remove_watch_by_rel(
    wd_to_rel: &mut BTreeMap<i32, String>,
    rel_to_wd: &mut BTreeMap<String, i32>,
    rel: &str,
) -> Option<i32> {
    let wd = rel_to_wd.remove(rel)?;
    if wd_to_rel.get(&wd).map(String::as_str) == Some(rel) {
        wd_to_rel.remove(&wd);
    }
    Some(wd)
}

#[cfg(target_os = "linux")]
struct LinuxInitWatchState {
    fd: Option<i32>,
    wd_to_rel: BTreeMap<i32, String>,
    rel_to_wd: BTreeMap<String, i32>,
}

#[cfg(target_os = "linux")]
impl LinuxInitWatchState {
    fn new() -> Self {
        Self {
            fd: linux_inotify_init(),
            wd_to_rel: BTreeMap::new(),
            rel_to_wd: BTreeMap::new(),
        }
    }

    fn abort_and_close(&mut self) {
        if let Some(fd) = self.fd.take() {
            linux_close_fd(fd);
        }
        self.wd_to_rel.clear();
        self.rel_to_wd.clear();
    }
}

#[cfg(target_os = "linux")]
impl Drop for LinuxInitWatchState {
    fn drop(&mut self) {
        self.abort_and_close();
    }
}

fn is_valid_child_dir_name(name: &str) -> bool {
    !name.is_empty()
        && name != ".git"
        && name != "."
        && name != ".."
        && !name.contains('/')
        && !name.contains('\\')
}

fn join_rel_path(parent: &str, child: &str) -> String {
    if parent.is_empty() {
        child.to_string()
    } else {
        format!("{parent}/{child}")
    }
}

/// Join a POSIX-style repository-relative path onto `root` component by component so
/// Windows `\\?\` verbatim prefixes never receive forward slashes.
fn join_rel(root: &Path, rel: &str) -> PathBuf {
    let mut path = root.to_path_buf();
    for comp in rel.split('/').filter(|s| !s.is_empty()) {
        path.push(comp);
    }
    path
}

#[cfg(target_os = "linux")]
fn parent_rel_path(rel: &str) -> Option<String> {
    if rel.is_empty() {
        return None;
    }
    match rel.rsplit_once('/') {
        Some((parent, _)) => Some(parent.to_string()),
        None => Some(String::new()),
    }
}

fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(FNV1A_PRIME);
    }
    h
}

fn system_time_ns(t: io::Result<SystemTime>) -> u128 {
    t.ok()
        .and_then(|st| st.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos())
}

fn current_time_ns() -> u128 {
    system_time_ns(Ok(SystemTime::now()))
}

fn hash_small_file_bounded(path: &Path) -> io::Result<u64> {
    let file = fs::File::open(path)?;
    let mut limited = file.take(RACY_CONTENT_HASH_MAX_BYTES);
    let mut buf = [0u8; 8192];
    let mut hash = FNV1A_OFFSET_BASIS;
    loop {
        let n = limited.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hash = fnv1a_update(hash, &buf[..n]);
    }
    Ok(hash)
}

#[cfg(any(not(unix), test))]
fn normalize_windows_symlink_target(s: &str) -> Cow<'_, str> {
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(s);
    if stripped.contains('\\') {
        Cow::Owned(stripped.replace('\\', "/"))
    } else {
        Cow::Borrowed(stripped)
    }
}

fn os_str_bytes(s: &OsStr) -> Cow<'_, [u8]> {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        Cow::Borrowed(s.as_bytes())
    }
    #[cfg(not(unix))]
    {
        match s.to_string_lossy() {
            Cow::Borrowed(text) => match normalize_windows_symlink_target(text) {
                Cow::Borrowed(norm) => Cow::Borrowed(norm.as_bytes()),
                Cow::Owned(norm) => Cow::Owned(norm.into_bytes()),
            },
            Cow::Owned(text) => Cow::Owned(
                normalize_windows_symlink_target(&text)
                    .into_owned()
                    .into_bytes(),
            ),
        }
    }
}

fn extract_platform_stat(meta: &fs::Metadata) -> (u8, i128, u64) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let executable = u8::from((meta.mode() & 0o111) != 0);
        let ctime_ns = i128::from(meta.ctime())
            .saturating_mul(1_000_000_000)
            .saturating_add(i128::from(meta.ctime_nsec()));
        (executable, ctime_ns, meta.ino())
    }
    #[cfg(not(unix))]
    {
        let created_ns = i128::try_from(system_time_ns(meta.created())).unwrap_or(0);
        (0, created_ns, 0)
    }
}

fn collect_dir_states(
    root: &Path,
    racy_cutoff_ns: u128,
    out: &mut BTreeMap<String, DirFingerprint>,
) -> io::Result<()> {
    collect_dir_states_inner(
        root,
        racy_cutoff_ns,
        out,
        #[cfg(target_os = "linux")]
        None,
    )
}

fn collect_dir_states_inner(
    root: &Path,
    racy_cutoff_ns: u128,
    out: &mut BTreeMap<String, DirFingerprint>,
    #[cfg(target_os = "linux")] mut watch_state: Option<&mut LinuxInitWatchState>,
) -> io::Result<()> {
    let mut stack: Vec<(PathBuf, String)> = vec![(root.to_path_buf(), String::new())];

    while let Some((cur, prefix)) = stack.pop() {
        // For subdirectories, use `symlink_metadata` and reject non-directories to prevent
        // symlink-swap TOCTOU traversal into arbitrary external directories.
        let dir_meta = if prefix.is_empty() {
            fs::metadata(&cur)?
        } else {
            match fs::symlink_metadata(&cur) {
                Ok(m) => {
                    if !m.file_type().is_dir() {
                        continue;
                    }
                    m
                }
                Err(err)
                    if matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
                {
                    continue;
                }
                Err(err) => return Err(err),
            }
        };
        let dir_mtime_ns = system_time_ns(dir_meta.modified());

        // On Linux startup, arm each directory's inotify watch BEFORE calling `read_dir`
        // so concurrent creations are captured without a startup TOCTOU gap.
        #[cfg(target_os = "linux")]
        if let Some(ws) = watch_state.as_deref_mut()
            && let Some(fd) = ws.fd
        {
            let dont_follow = !prefix.is_empty();
            match linux_inotify_add_watch(fd, &cur, dont_follow) {
                Ok(wd) => {
                    if let Some(prev_wd) =
                        bind_watch_mapping(&mut ws.wd_to_rel, &mut ws.rel_to_wd, wd, prefix.clone())
                    {
                        linux_inotify_rm_watch(fd, prev_wd);
                    }
                }
                Err(err) if is_watch_limit_error(&err) => {
                    // Kernel watch limit hit during initial walk: close partial FD and
                    // continue populating `dir_states` for DirectoryMtimePoll fallback.
                    ws.abort_and_close();
                }
                Err(err) if !prefix.is_empty() && is_benign_watch_race_error(&err) => {
                    continue;
                }
                Err(_) => {
                    ws.abort_and_close();
                }
            }
        }

        let entries = match fs::read_dir(&cur) {
            Ok(rd) => rd,
            Err(err)
                if !prefix.is_empty()
                    && matches!(
                        err.kind(),
                        io::ErrorKind::NotFound | io::ErrorKind::NotADirectory
                    ) =>
            {
                #[cfg(target_os = "linux")]
                if let Some(ws) = watch_state.as_deref_mut()
                    && let Some(fd) = ws.fd
                    && let Some(wd) =
                        remove_watch_by_rel(&mut ws.wd_to_rel, &mut ws.rel_to_wd, &prefix)
                {
                    linux_inotify_rm_watch(fd, wd);
                }
                continue;
            }
            Err(err) => return Err(err),
        };

        let mut children: Vec<ChildDigestEntry> = Vec::new();
        let mut racy_file_hashes: BTreeMap<String, u64> = BTreeMap::new();
        let mut max_entry_mtime_ns = dir_mtime_ns;

        for entry in entries {
            let entry = match entry {
                Ok(e) => e,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let fname = entry.file_name().to_string_lossy().into_owned();
            if fname == ".git" {
                continue;
            }
            let path = entry.path();
            let meta = match fs::symlink_metadata(&path) {
                Ok(m) => m,
                Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                Err(err) => return Err(err),
            };
            let ft = meta.file_type();
            let is_dir = ft.is_dir();
            let is_symlink = ft.is_symlink();
            let is_file = ft.is_file();
            let kind = if is_dir {
                1u8
            } else if is_symlink {
                2u8
            } else if is_file {
                0u8
            } else {
                3u8
            };
            let (executable, ctime_ns, ino) = extract_platform_stat(&meta);
            let mtime_ns = system_time_ns(meta.modified());
            let (size, symlink_target_len, symlink_target_hash) = if is_dir {
                (0u64, 0u64, 0u64)
            } else if is_symlink {
                match fs::read_link(&path) {
                    Ok(target) => {
                        let target_bytes = os_str_bytes(target.as_os_str());
                        let tlen = u64::try_from(target_bytes.len()).unwrap_or(u64::MAX);
                        let thash = fnv1a_update(FNV1A_OFFSET_BASIS, target_bytes.as_ref());
                        (meta.len(), tlen, thash)
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(_) => (meta.len(), meta.len(), 0u64),
                }
            } else {
                (meta.len(), 0u64, 0u64)
            };

            if is_file && size <= RACY_CONTENT_HASH_MAX_BYTES && mtime_ns >= racy_cutoff_ns {
                match hash_small_file_bounded(&path) {
                    Ok(content_hash) => {
                        racy_file_hashes.insert(fname.clone(), content_hash);
                    }
                    Err(err) if err.kind() == io::ErrorKind::NotFound => continue,
                    Err(_) => {}
                }
            }

            max_entry_mtime_ns = max_entry_mtime_ns.max(mtime_ns);
            children.push(ChildDigestEntry {
                name: fname.clone(),
                kind,
                executable,
                size,
                mtime_ns,
                ctime_ns,
                ino,
                symlink_target_len,
                symlink_target_hash,
            });
            if is_dir {
                let rel = join_rel_path(&prefix, &fname);
                stack.push((path, rel));
            }
        }

        children.sort_by(|a, b| a.name.cmp(&b.name));
        let mut digest = FNV1A_OFFSET_BASIS;
        for child in &children {
            digest = fnv1a_update(digest, child.name.as_bytes());
            digest = fnv1a_update(digest, &[0xff, child.kind, child.executable]);
            digest = fnv1a_update(digest, &child.size.to_le_bytes());
            digest = fnv1a_update(digest, &child.mtime_ns.to_le_bytes());
            digest = fnv1a_update(digest, &child.ctime_ns.to_le_bytes());
            digest = fnv1a_update(digest, &child.ino.to_le_bytes());
            digest = fnv1a_update(digest, &child.symlink_target_len.to_le_bytes());
            digest = fnv1a_update(digest, &child.symlink_target_hash.to_le_bytes());
        }

        out.insert(
            prefix,
            DirFingerprint {
                dir_mtime_ns,
                max_entry_mtime_ns,
                child_count: children.len(),
                child_digest: digest,
                racy_file_hashes,
            },
        );
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn overflow_event_triggers_full_rescan_on_all_oses() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("sub/nested")).expect("mkdir");
        fs::write(dir.path().join("sub/nested/a.txt"), b"hello").expect("write");

        let mut watcher = DirtyDirWatcher::watch(dir.path()).expect("watch");
        let raw = encode_raw_inotify_event(-1, INOTIFY_IN_Q_OVERFLOW, 0, None);
        let res = watcher
            .process_raw_inotify_bytes(&raw)
            .expect("process overflow");

        assert!(res.overflow_full_rescan);
        assert!(res.dirty_dirs.contains(&String::new()));
        assert!(res.dirty_dirs.contains(&"sub".to_string()));
        assert!(res.dirty_dirs.contains(&"sub/nested".to_string()));

        // Create a directory that would have been missed during an overflow, then
        // verify overflow resync registers its watch and catches subsequent edits.
        fs::create_dir_all(dir.path().join("late/deep")).expect("mkdir late");
        let res2 = watcher
            .process_raw_inotify_bytes(&raw)
            .expect("process second overflow");
        assert!(res2.overflow_full_rescan);
        assert!(res2.dirty_dirs.contains(&"late".to_string()));
        assert!(res2.dirty_dirs.contains(&"late/deep".to_string()));
        assert_eq!(watcher.watched_dir_count(), 5);

        // Drain any pending events from creating `late/deep`, then edit inside it.
        if matches!(
            watcher.backend(),
            WatchBackend::MacosFsEvents | WatchBackend::WindowsReadDirectoryChanges
        ) {
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        let _ = watcher.drain_dirty_dirs_detailed().expect("settle drain");
        fs::write(dir.path().join("late/deep/post.txt"), b"after overflow").expect("write post");
        let mut res3 = watcher.drain_dirty_dirs_detailed().expect("drain post");
        if matches!(
            watcher.backend(),
            WatchBackend::MacosFsEvents | WatchBackend::WindowsReadDirectoryChanges
        ) && !res3.dirty_dirs.contains(&"late/deep".to_string())
            && !res3.overflow_full_rescan
        {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline
                && !res3.dirty_dirs.contains(&"late/deep".to_string())
                && !res3.overflow_full_rescan
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let next = watcher
                    .drain_dirty_dirs_detailed()
                    .expect("retry drain post");
                res3.overflow_full_rescan |= next.overflow_full_rescan;
                res3.dirty_dirs.extend(next.dirty_dirs);
            }
        }
        assert!(
            res3.dirty_dirs.contains(&"late/deep".to_string()) || res3.overflow_full_rescan,
            "expected late/deep dirty after resync, got {:?}",
            res3
        );
    }

    #[test]
    fn dynamic_nested_dir_creation_catches_initial_and_subsequent_edits() {
        let dir = tempfile::tempdir().expect("tempdir");
        let mut watcher = DirtyDirWatcher::watch(dir.path()).expect("watch");
        assert_eq!(watcher.watched_dir_count(), 1);
        let tracks_per_dir_watches = matches!(
            watcher.backend(),
            WatchBackend::LinuxInotify | WatchBackend::DirectoryMtimePoll
        );

        let clean = watcher.drain_dirty_dirs_detailed().expect("initial drain");
        if tracks_per_dir_watches {
            assert!(clean.dirty_dirs.is_empty());
        } else {
            // macOS FSEvents may asynchronously deliver the tempdir creation event itself.
            assert!(
                clean.dirty_dirs.iter().all(|d| d.is_empty()),
                "unexpected pre-existing dirty dirs: {:?}",
                clean.dirty_dirs
            );
        }
        assert!(!clean.overflow_full_rescan);

        // Create nested directories and write an initial file before draining.
        fs::create_dir_all(dir.path().join("a/b/c")).expect("mkdir -p a/b/c");
        fs::write(dir.path().join("a/b/c/x.txt"), b"first").expect("write x.txt");

        let mut first = watcher.drain_dirty_dirs_detailed().expect("first drain");
        if !tracks_per_dir_watches {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline
                && !first.overflow_full_rescan
                && !first.dirty_dirs.contains(&"a/b/c".to_string())
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let next = watcher
                    .drain_dirty_dirs_detailed()
                    .expect("retry first drain");
                first.overflow_full_rescan |= next.overflow_full_rescan;
                first.dirty_dirs.extend(next.dirty_dirs);
            }
        }
        if tracks_per_dir_watches {
            assert!(!first.overflow_full_rescan);
            assert!(
                first.dirty_dirs.contains(&"a".to_string()),
                "missing a in {:?}",
                first.dirty_dirs
            );
            assert!(
                first.dirty_dirs.contains(&"a/b".to_string()),
                "missing a/b in {:?}",
                first.dirty_dirs
            );
            assert!(watcher.watched_dir_count() >= 4);
        }
        assert!(
            first.dirty_dirs.contains(&"a/b/c".to_string()) || first.overflow_full_rescan,
            "missing a/b/c in {:?}",
            first
        );

        // Idle drain must NOT double-report stale directories.
        if !tracks_per_dir_watches {
            std::thread::sleep(std::time::Duration::from_millis(50));
            let _ = watcher.drain_dirty_dirs_detailed();
        }
        let idle = watcher.drain_dirty_dirs_detailed().expect("idle drain");
        assert!(
            idle.dirty_dirs.is_empty(),
            "unexpected stale dirty dirs: {:?}",
            idle.dirty_dirs
        );
        assert!(!idle.overflow_full_rescan);

        // Subsequent edit inside the newly created nested directory must be caught.
        fs::write(dir.path().join("a/b/c/y.txt"), b"second").expect("write y.txt");
        let mut second = watcher.drain_dirty_dirs_detailed().expect("second drain");
        if !tracks_per_dir_watches {
            let deadline = std::time::Instant::now() + std::time::Duration::from_secs(2);
            while std::time::Instant::now() < deadline
                && !second.overflow_full_rescan
                && !second.dirty_dirs.contains(&"a/b/c".to_string())
            {
                std::thread::sleep(std::time::Duration::from_millis(20));
                let next = watcher
                    .drain_dirty_dirs_detailed()
                    .expect("retry second drain");
                second.overflow_full_rescan |= next.overflow_full_rescan;
                second.dirty_dirs.extend(next.dirty_dirs);
            }
        }
        assert!(
            second.dirty_dirs.contains(&"a/b/c".to_string()) || second.overflow_full_rescan,
            "missing a/b/c on subsequent edit: {:?}",
            second
        );
    }

    #[test]
    fn parse_inotify_events_rejects_truncated_and_oversized_buffers_safely() {
        let valid =
            encode_raw_inotify_event(7, INOTIFY_IN_CREATE | INOTIFY_IN_ISDIR, 42, Some("alpha"));
        let parsed = parse_inotify_events(&valid);
        assert_eq!(
            parsed,
            vec![RawInotifyEvent {
                wd: 7,
                mask: INOTIFY_IN_CREATE | INOTIFY_IN_ISDIR,
                cookie: 42,
                name: "alpha".to_string(),
            }]
        );

        // Every strict prefix of a single event must be safely rejected with 0 panics.
        for len in 0..valid.len() {
            assert!(
                parse_inotify_events(&valid[..len]).is_empty(),
                "expected empty parse for truncated prefix len={len}"
            );
        }

        // Valid event followed by a short trailing header fragment.
        let mut with_short_tail = valid.clone();
        with_short_tail.extend_from_slice(&[1, 2, 3, 4, 5]);
        assert_eq!(parse_inotify_events(&with_short_tail), parsed);

        // Valid event followed by a header claiming `u32::MAX` bytes of name payload.
        let mut with_oversized_len = valid.clone();
        with_oversized_len.extend_from_slice(&9i32.to_ne_bytes());
        with_oversized_len.extend_from_slice(&INOTIFY_IN_CREATE.to_ne_bytes());
        with_oversized_len.extend_from_slice(&0u32.to_ne_bytes());
        with_oversized_len.extend_from_slice(&u32::MAX.to_ne_bytes());
        with_oversized_len.extend_from_slice(b"junk");
        assert_eq!(parse_inotify_events(&with_oversized_len), parsed);

        // Standalone malformed header claiming 1024 bytes of name with only 4 present.
        let mut malformed = Vec::new();
        malformed.extend_from_slice(&1i32.to_ne_bytes());
        malformed.extend_from_slice(&INOTIFY_IN_MODIFY.to_ne_bytes());
        malformed.extend_from_slice(&0u32.to_ne_bytes());
        malformed.extend_from_slice(&1024u32.to_ne_bytes());
        malformed.extend_from_slice(b"ab\0\0");
        assert!(parse_inotify_events(&malformed).is_empty());
    }

    #[test]
    fn synthetic_create_dir_skips_git_symlinks_and_handles_watch_removal() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("ephemeral")).expect("mkdir ephemeral");

        let mut watcher = DirtyDirWatcher::watch(dir.path()).expect("watch");
        assert_eq!(watcher.watched_dir_count(), 2);

        fs::create_dir_all(dir.path().join("dyn/inner/.git")).expect("mkdir dyn");
        #[cfg(unix)]
        std::os::unix::fs::symlink(dir.path(), dir.path().join("dyn/loop_to_root"))
            .expect("symlink loop");

        let create_ev =
            encode_raw_inotify_event(1, INOTIFY_IN_CREATE | INOTIFY_IN_ISDIR, 0, Some("dyn"));
        let res = watcher
            .process_raw_inotify_bytes(&create_ev)
            .expect("process create");
        assert!(!res.overflow_full_rescan);
        assert!(res.dirty_dirs.contains(&"dyn".to_string()));
        assert!(res.dirty_dirs.contains(&"dyn/inner".to_string()));
        assert!(!res.dirty_dirs.iter().any(|d| d.contains(".git")));
        assert!(!res.dirty_dirs.iter().any(|d| d.contains("loop_to_root")));

        #[cfg(target_os = "linux")]
        if watcher.backend() == WatchBackend::LinuxInotify {
            assert_eq!(watcher.watched_dir_count(), 4);
            let wd = *watcher
                .rel_to_wd
                .get("ephemeral")
                .expect("ephemeral watched");
            let rem_ev = encode_raw_inotify_event(wd, INOTIFY_IN_DELETE_SELF, 0, None);
            let rem_res = watcher
                .process_raw_inotify_bytes(&rem_ev)
                .expect("process delete self");
            assert!(rem_res.dirty_dirs.contains(&"ephemeral".to_string()));
            assert!(rem_res.dirty_dirs.contains(&String::new()));
            assert_eq!(watcher.watched_dir_count(), 3);
        }
    }

    #[test]
    fn cross_batch_in_move_self_keeps_rebound_dir_watched_and_prunes_moved_out_dir() {
        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("old_dir/nested")).expect("mkdir old_dir");
        fs::write(dir.path().join("old_dir/nested/a.txt"), b"seed").expect("write seed");

        let mut watcher = DirtyDirWatcher::watch(dir.path()).expect("watch");
        fs::rename(dir.path().join("old_dir"), dir.path().join("new_dir")).expect("rename");

        #[cfg(target_os = "linux")]
        if watcher.backend() == WatchBackend::LinuxInotify {
            let root_wd = *watcher.rel_to_wd.get("").expect("root watched");
            let moved_wd = *watcher.rel_to_wd.get("old_dir").expect("old_dir watched");
            let nested_wd = *watcher
                .rel_to_wd
                .get("old_dir/nested")
                .expect("nested watched");

            // Batch 1: only `IN_MOVED_TO` arrives, rebinding `moved_wd` and `nested_wd`.
            let batch1 = encode_raw_inotify_event(
                root_wd,
                INOTIFY_IN_MOVED_TO | INOTIFY_IN_ISDIR,
                77,
                Some("new_dir"),
            );
            let res1 = watcher
                .process_raw_inotify_bytes(&batch1)
                .expect("process batch1");
            assert!(!res1.overflow_full_rescan);
            assert_eq!(
                watcher.wd_to_rel.get(&moved_wd).map(String::as_str),
                Some("new_dir")
            );
            assert_eq!(
                watcher.wd_to_rel.get(&nested_wd).map(String::as_str),
                Some("new_dir/nested")
            );

            // Batch 2: `IN_MOVE_SELF` arrives in a separate drain batch (fresh `rebound_wds`).
            let batch2 = encode_raw_inotify_event(moved_wd, INOTIFY_IN_MOVE_SELF, 0, None);
            let res2 = watcher
                .process_raw_inotify_bytes(&batch2)
                .expect("process batch2");
            assert!(!res2.overflow_full_rescan);
            assert!(res2.dirty_dirs.contains(&"new_dir".to_string()));
            assert_eq!(
                watcher.wd_to_rel.get(&moved_wd).map(String::as_str),
                Some("new_dir"),
                "cross-batch IN_MOVE_SELF must not drop rebound watch"
            );
            assert_eq!(
                watcher.wd_to_rel.get(&nested_wd).map(String::as_str),
                Some("new_dir/nested"),
                "nested child watch must remain active after cross-batch IN_MOVE_SELF"
            );

            // Subsequent live edit inside the moved subtree must still be observed.
            let _ = watcher.drain_dirty_dirs_detailed().expect("settle drain");
            fs::write(dir.path().join("new_dir/nested/live.txt"), b"alive").expect("write live");
            let live_res = watcher.drain_dirty_dirs_detailed().expect("drain live");
            assert!(
                live_res.dirty_dirs.contains(&"new_dir/nested".to_string()),
                "expected new_dir/nested dirty after move, got {:?}",
                live_res.dirty_dirs
            );

            // Moving the directory outside the repo must prune watches and trigger rescan.
            let outside = tempfile::tempdir().expect("outside tempdir");
            fs::rename(dir.path().join("new_dir"), outside.path().join("escaped"))
                .expect("move outside");
            let batch3 = encode_raw_inotify_event(moved_wd, INOTIFY_IN_MOVE_SELF, 0, None);
            let res3 = watcher
                .process_raw_inotify_bytes(&batch3)
                .expect("process move outside");
            assert!(
                res3.overflow_full_rescan,
                "moved-out IN_MOVE_SELF must escalate to overflow_full_rescan"
            );
            assert!(!watcher.wd_to_rel.contains_key(&moved_wd));
            assert!(!watcher.wd_to_rel.contains_key(&nested_wd));
            assert_eq!(watcher.watched_dir_count(), 1);
            return;
        }

        // Portable fallback check on non-Linux hosts.
        let batch1 = encode_raw_inotify_event(
            1,
            INOTIFY_IN_MOVED_TO | INOTIFY_IN_ISDIR,
            77,
            Some("new_dir"),
        );
        let res1 = watcher
            .process_raw_inotify_bytes(&batch1)
            .expect("process portable batch1");
        assert!(res1.dirty_dirs.contains(&"new_dir".to_string()));
        assert!(res1.dirty_dirs.contains(&"new_dir/nested".to_string()));
        let batch2 = encode_raw_inotify_event(2, INOTIFY_IN_MOVE_SELF, 0, None);
        let res2 = watcher
            .process_raw_inotify_bytes(&batch2)
            .expect("process portable batch2");
        assert!(!res2.dirty_dirs.is_empty());
    }

    #[test]
    fn poll_fallback_detects_same_tick_same_size_in_place_overwrite() {
        use std::io::Write;

        let dir = tempfile::tempdir().expect("tempdir");
        fs::create_dir_all(dir.path().join("sub")).expect("mkdir sub");

        let mut watcher = DirtyDirWatcher::watch(dir.path()).expect("watch");
        watcher
            .degrade_to_poll_fallback()
            .expect("degrade to poll fallback");
        assert_eq!(watcher.backend(), WatchBackend::DirectoryMtimePoll);

        let target = dir.path().join("sub/target.txt");
        fs::write(&target, b"aaaa").expect("write initial");
        fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .expect("open touch")
            .set_modified(std::time::SystemTime::now())
            .expect("set_modified now");
        let create_drain = watcher
            .drain_dirty_dirs_detailed()
            .expect("drain initial create");
        assert!(create_drain.dirty_dirs.contains(&"sub".to_string()));

        // Immediate idle drain must produce zero false positives.
        let idle0 = watcher.drain_dirty_dirs_detailed().expect("idle0");
        assert!(
            idle0.dirty_dirs.is_empty(),
            "unexpected dirty dirs on initial idle drain: {:?}",
            idle0.dirty_dirs
        );

        let prev_hash = *watcher
            .dir_states
            .get("sub")
            .expect("sub tracked")
            .racy_file_hashes
            .get("target.txt")
            .expect("recent small file must carry racy content hash");

        // Overwrite in place with identical byte length and same inode.
        let mut file = fs::OpenOptions::new()
            .write(true)
            .open(&target)
            .expect("open in-place");
        file.write_all(b"bbbb").expect("overwrite same size");
        file.flush().expect("flush");
        drop(file);

        // Simulate a frozen coarse filesystem tick (identical mtime/ctime/ino/size digest,
        // differing solely in the cached racy content hash from before the overwrite).
        let mut fresh = BTreeMap::new();
        let cutoff = watcher.last_poll_ns.saturating_sub(RACY_POLL_WINDOW_NS);
        collect_dir_states(dir.path(), cutoff, &mut fresh).expect("collect fresh");
        let mut frozen_prev = fresh.get("sub").expect("fresh sub").clone();
        frozen_prev
            .racy_file_hashes
            .insert("target.txt".to_string(), prev_hash);
        watcher.dir_states.insert("sub".to_string(), frozen_prev);

        let res = watcher
            .drain_dirty_dirs_detailed()
            .expect("drain same-tick overwrite");
        assert!(!res.overflow_full_rescan);
        assert!(
            res.dirty_dirs.contains(&"sub".to_string()),
            "expected same-tick same-size overwrite in `sub` to be detected, got {:?}",
            res.dirty_dirs
        );

        // Immediate second drain with no edits must have zero false positives.
        let idle1 = watcher.drain_dirty_dirs_detailed().expect("idle1");
        assert!(
            idle1.dirty_dirs.is_empty(),
            "unexpected false positive on immediate idle drain: {:?}",
            idle1.dirty_dirs
        );

        // Aging past the racy window with no edits must also produce zero false positives.
        let prev_sub = watcher.dir_states.get("sub").expect("sub tracked");
        assert!(prev_sub.racy_file_hashes.contains_key("target.txt"));
        let mut aged = BTreeMap::new();
        collect_dir_states(
            dir.path(),
            current_time_ns().saturating_add(RACY_POLL_WINDOW_NS * 2),
            &mut aged,
        )
        .expect("collect aged");
        let aged_sub = aged.get("sub").expect("aged sub");
        assert!(aged_sub.racy_file_hashes.is_empty());
        assert!(
            !aged_sub.has_changed_from(prev_sub),
            "aging out of the racy poll window must not trigger a false positive"
        );
    }

    #[test]
    fn join_rel_pushes_individual_components_safely() {
        let root = Path::new("repo_root");
        assert_eq!(join_rel(root, ""), PathBuf::from("repo_root"));
        assert_eq!(
            join_rel(root, "a/b/c"),
            PathBuf::from("repo_root").join("a").join("b").join("c")
        );
        assert_eq!(
            join_rel(root, "/a//b/"),
            PathBuf::from("repo_root").join("a").join("b")
        );
    }

    #[test]
    fn windows_symlink_target_normalization_matches_posix() {
        assert_eq!(
            normalize_windows_symlink_target(r"..\..\skills"),
            "../../skills"
        );
        assert_eq!(
            normalize_windows_symlink_target(r"\\?\C:\workspace\skills"),
            "C:/workspace/skills"
        );
        assert_eq!(
            normalize_windows_symlink_target("../../skills"),
            "../../skills"
        );

        let norm = normalize_windows_symlink_target(r"..\..\skills");
        assert_eq!(norm.len(), 12);
        assert_eq!(
            fnv1a_update(FNV1A_OFFSET_BASIS, norm.as_bytes()),
            fnv1a_update(FNV1A_OFFSET_BASIS, b"../../skills")
        );

        #[cfg(windows)]
        {
            let dir = tempfile::tempdir().expect("tempdir");
            let link = dir.path().join("sym");
            if std::os::windows::fs::symlink_file(r"..\..\skills", &link).is_ok() {
                let raw_target = fs::read_link(&link).expect("read_link");
                assert_eq!(
                    os_str_bytes(raw_target.as_os_str()).as_ref(),
                    b"../../skills"
                );

                let meta = fs::symlink_metadata(&link).expect("symlink_metadata");
                let (executable, ctime_ns, ino) = extract_platform_stat(&meta);
                let mtime_ns = system_time_ns(meta.modified());
                let mut exp_digest = FNV1A_OFFSET_BASIS;
                exp_digest = fnv1a_update(exp_digest, b"sym");
                exp_digest = fnv1a_update(exp_digest, &[0xff, 2u8, executable]);
                exp_digest = fnv1a_update(exp_digest, &meta.len().to_le_bytes());
                exp_digest = fnv1a_update(exp_digest, &mtime_ns.to_le_bytes());
                exp_digest = fnv1a_update(exp_digest, &ctime_ns.to_le_bytes());
                exp_digest = fnv1a_update(exp_digest, &ino.to_le_bytes());
                exp_digest = fnv1a_update(exp_digest, &12u64.to_le_bytes());
                exp_digest = fnv1a_update(
                    exp_digest,
                    &fnv1a_update(FNV1A_OFFSET_BASIS, b"../../skills").to_le_bytes(),
                );

                let mut out = BTreeMap::new();
                collect_dir_states(dir.path(), u128::MAX, &mut out).expect("collect");
                let fp = out.get("").expect("root");
                assert_eq!(fp.child_digest, exp_digest);
            }
        }
    }
}
