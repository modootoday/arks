//! Clean-room OS FS-Watcher (`inotify` on Linux + portable directory-mtime snapshot
//! detector everywhere) emitting `dirty_dir_hints` for `DirstateV2::scan_incremental`.

use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, BTreeSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

/// Active watcher implementation selected for the current host OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum WatchBackend {
    LinuxInotify,
    DirectoryMtimePoll,
}

/// Deterministic directory state fingerprint resilient to coarse filesystem mtime
/// ticks (e.g., Windows NTFS 15.6 ms timer granularity) and in-place file edits.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct DirFingerprint {
    dir_mtime_ns: u128,
    child_count: usize,
    child_digest: u64,
}

/// Lightweight directory change watcher feeding `DirstateV2::scan_incremental`.
#[derive(Debug)]
pub struct DirtyDirWatcher {
    root: PathBuf,
    backend: WatchBackend,
    dir_states: BTreeMap<String, DirFingerprint>,
    #[cfg(target_os = "linux")]
    inotify_fd: Option<i32>,
    #[cfg(target_os = "linux")]
    wd_to_rel: BTreeMap<i32, String>,
}

impl DirtyDirWatcher {
    /// Start watching `root` (using Linux `inotify` non-blocking FD when available,
    /// with portable directory-state tracking as fallback/complement).
    pub fn watch(root: impl AsRef<Path>) -> std::io::Result<Self> {
        let root_buf = root.as_ref().to_path_buf();
        let mut dir_states = BTreeMap::new();
        collect_dir_states(&root_buf, "", &mut dir_states)?;

        #[cfg(target_os = "linux")]
        {
            if let Some((fd, wd_to_rel)) = init_linux_inotify(&root_buf, &dir_states) {
                return Ok(Self {
                    root: root_buf,
                    backend: WatchBackend::LinuxInotify,
                    dir_states,
                    inotify_fd: Some(fd),
                    wd_to_rel,
                });
            }
        }

        Ok(Self {
            root: root_buf,
            backend: WatchBackend::DirectoryMtimePoll,
            dir_states,
            #[cfg(target_os = "linux")]
            inotify_fd: None,
            #[cfg(target_os = "linux")]
            wd_to_rel: BTreeMap::new(),
        })
    }

    pub fn backend(&self) -> WatchBackend {
        self.backend
    }

    /// Drain modified repository-relative directory paths since the last call.
    pub fn drain_dirty_dirs(&mut self) -> std::io::Result<Vec<String>> {
        let mut dirty: BTreeSet<String> = BTreeSet::new();

        #[cfg(target_os = "linux")]
        if let Some(fd) = self.inotify_fd {
            drain_linux_inotify(fd, &self.wd_to_rel, &mut dirty);
            if !dirty.is_empty() {
                return Ok(dirty.into_iter().collect());
            }
        }

        // Cross-platform directory-state delta check (resilient to coarse NTFS/HFS mtime ticks).
        let mut current = BTreeMap::new();
        collect_dir_states(&self.root, "", &mut current)?;
        for (rel, fp) in &current {
            if self.dir_states.get(rel) != Some(fp) {
                dirty.insert(rel.clone());
            }
        }
        for old_rel in self.dir_states.keys() {
            if !current.contains_key(old_rel) {
                dirty.insert(old_rel.clone());
            }
        }
        self.dir_states = current;
        Ok(dirty.into_iter().collect())
    }
}

#[cfg(target_os = "linux")]
impl Drop for DirtyDirWatcher {
    #[allow(unsafe_code)]
    fn drop(&mut self) {
        if let Some(fd) = self.inotify_fd.take() {
            // SAFETY: `fd` was returned by `inotify_init1` and is owned exclusively by `self`.
            unsafe {
                libc::close(fd);
            }
        }
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn init_linux_inotify(
    root: &Path,
    dirs: &BTreeMap<String, DirFingerprint>,
) -> Option<(i32, BTreeMap<i32, String>)> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    // SAFETY: `inotify_init1` with non-blocking cloexec flags has no pointer invariants.
    let fd = unsafe { libc::inotify_init1(libc::IN_NONBLOCK | libc::IN_CLOEXEC) };
    if fd < 0 {
        return None;
    }
    let mask = libc::IN_MODIFY
        | libc::IN_ATTRIB
        | libc::IN_CLOSE_WRITE
        | libc::IN_CREATE
        | libc::IN_DELETE
        | libc::IN_MOVED_FROM
        | libc::IN_MOVED_TO;

    let mut wd_to_rel = BTreeMap::new();
    for rel in dirs.keys() {
        let abs = if rel.is_empty() {
            root.to_path_buf()
        } else {
            root.join(rel)
        };
        let Ok(c_path) = CString::new(abs.as_os_str().as_bytes()) else {
            continue;
        };
        // SAFETY: `fd` is a valid inotify descriptor and `c_path` is NUL-terminated.
        let wd = unsafe { libc::inotify_add_watch(fd, c_path.as_ptr(), mask) };
        if wd >= 0 {
            wd_to_rel.insert(wd, rel.clone());
        }
    }
    Some((fd, wd_to_rel))
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn drain_linux_inotify(fd: i32, wd_to_rel: &BTreeMap<i32, String>, dirty: &mut BTreeSet<String>) {
    let mut buf = [0u8; 4096];
    loop {
        // SAFETY: `buf` is a valid writable byte buffer and `fd` is non-blocking.
        let n = unsafe { libc::read(fd, buf.as_mut_ptr().cast(), buf.len()) };
        if n <= 0 {
            break;
        }
        let n = n as usize;
        let mut off = 0usize;
        // `struct inotify_event`: wd(i32), mask(u32), cookie(u32), len(u32), name[len]
        while off + 16 <= n {
            let wd = i32::from_ne_bytes([buf[off], buf[off + 1], buf[off + 2], buf[off + 3]]);
            let name_len =
                u32::from_ne_bytes([buf[off + 12], buf[off + 13], buf[off + 14], buf[off + 15]])
                    as usize;
            if let Some(rel) = wd_to_rel.get(&wd) {
                dirty.insert(rel.clone());
            }
            off = off.saturating_add(16).saturating_add(name_len);
        }
    }
}

fn fnv1a_update(mut h: u64, bytes: &[u8]) -> u64 {
    for &b in bytes {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

fn collect_dir_states(
    cur: &Path,
    prefix: &str,
    out: &mut BTreeMap<String, DirFingerprint>,
) -> std::io::Result<()> {
    let dir_mtime_ns = fs::metadata(cur)?
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);

    let mut children: Vec<(String, bool, u64, u128)> = Vec::new();
    let mut subdirs: Vec<(PathBuf, String)> = Vec::new();

    for entry in fs::read_dir(cur)? {
        let entry = entry?;
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname == ".git" {
            continue;
        }
        let path = entry.path();
        let meta = fs::symlink_metadata(&path)?;
        let is_dir = meta.file_type().is_dir();
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_nanos())
            .unwrap_or(0);
        let len = if is_dir { 0 } else { meta.len() };
        children.push((fname.clone(), is_dir, len, mtime_ns));
        if is_dir {
            let rel = if prefix.is_empty() {
                fname
            } else {
                format!("{prefix}/{fname}")
            };
            subdirs.push((path, rel));
        }
    }

    children.sort_by(|a, b| a.0.cmp(&b.0));
    let mut digest = 0xcbf2_9ce4_8422_2325u64;
    for (name, is_dir, len, mtime_ns) in &children {
        digest = fnv1a_update(digest, name.as_bytes());
        digest = fnv1a_update(digest, &[u8::from(*is_dir)]);
        digest = fnv1a_update(digest, &len.to_le_bytes());
        digest = fnv1a_update(digest, &mtime_ns.to_le_bytes());
    }

    out.insert(
        prefix.to_string(),
        DirFingerprint {
            dir_mtime_ns,
            child_count: children.len(),
            child_digest: digest,
        },
    );

    for (path, rel) in subdirs {
        collect_dir_states(&path, &rel, out)?;
    }
    Ok(())
}
