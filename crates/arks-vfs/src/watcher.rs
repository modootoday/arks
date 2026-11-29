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

/// Lightweight directory change watcher feeding `DirstateV2::scan_incremental`.
#[derive(Debug)]
pub struct DirtyDirWatcher {
    root: PathBuf,
    backend: WatchBackend,
    dir_mtimes: BTreeMap<String, u128>,
    #[cfg(target_os = "linux")]
    inotify_fd: Option<i32>,
    #[cfg(target_os = "linux")]
    wd_to_rel: BTreeMap<i32, String>,
}

impl DirtyDirWatcher {
    /// Start watching `root` (using Linux `inotify` non-blocking FD when available,
    /// with portable directory-mtime tracking as fallback/complement).
    pub fn watch(root: impl AsRef<Path>) -> std::io::Result<Self> {
        let root_buf = root.as_ref().to_path_buf();
        let mut dir_mtimes = BTreeMap::new();
        collect_dir_mtimes(&root_buf, "", &mut dir_mtimes)?;

        #[cfg(target_os = "linux")]
        {
            if let Some((fd, wd_to_rel)) = init_linux_inotify(&root_buf, &dir_mtimes) {
                return Ok(Self {
                    root: root_buf,
                    backend: WatchBackend::LinuxInotify,
                    dir_mtimes,
                    inotify_fd: Some(fd),
                    wd_to_rel,
                });
            }
        }

        Ok(Self {
            root: root_buf,
            backend: WatchBackend::DirectoryMtimePoll,
            dir_mtimes,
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

        // Cross-platform directory-mtime delta check.
        let mut current = BTreeMap::new();
        collect_dir_mtimes(&self.root, "", &mut current)?;
        for (rel, mt) in &current {
            if self.dir_mtimes.get(rel) != Some(mt) {
                dirty.insert(rel.clone());
            }
        }
        for old_rel in self.dir_mtimes.keys() {
            if !current.contains_key(old_rel) {
                dirty.insert(old_rel.clone());
            }
        }
        self.dir_mtimes = current;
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
    dirs: &BTreeMap<String, u128>,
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

fn collect_dir_mtimes(
    cur: &Path,
    prefix: &str,
    out: &mut BTreeMap<String, u128>,
) -> std::io::Result<()> {
    let mt = fs::metadata(cur)?
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    out.insert(prefix.to_string(), mt);

    for entry in fs::read_dir(cur)? {
        let entry = entry?;
        let fname = entry.file_name().to_string_lossy().into_owned();
        if fname == ".git" {
            continue;
        }
        let path = entry.path();
        if fs::symlink_metadata(&path)?.file_type().is_dir() {
            let rel = if prefix.is_empty() {
                fname
            } else {
                format!("{prefix}/{fname}")
            };
            collect_dir_mtimes(&path, &rel, out)?;
        }
    }
    Ok(())
}
