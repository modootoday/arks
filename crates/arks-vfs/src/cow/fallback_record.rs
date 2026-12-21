//! Per-device-pair record of refused reflink clones (issue #1150).
//!
//! [`super::clone_file_cow_recorded`] consults a [`ReflinkFallbackRecord`] so that, once
//! the OS has refused to clone between two volumes, later files on the same
//! (source device, destination device) pair go straight to a copy, while every other
//! pair still gets a real clone attempt.

use std::fs;
use std::path::Path;
use std::sync::Mutex;

#[cfg(unix)]
type DeviceRepr = u64;
#[cfg(windows)]
type DeviceRepr = std::ffi::OsString;
#[cfg(not(any(unix, windows)))]
type DeviceRepr = ();

/// Opaque identity of the volume holding a path: `st_dev` on Unix, the volume mount
/// point reported by `GetVolumePathNameW` on Windows.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ReflinkDeviceId(pub(super) DeviceRepr);

/// Thread-safe set of (source device, destination device) pairs on which the OS
/// refused a reflink clone for a reason that describes the volume or the pair.
///
/// The record lives as long as its owner, typically a process-wide `static`. Device
/// identities are not stable across a remount, so in a long-lived process a pair can
/// outlive the volumes it described (for example after a reflink-capable filesystem is
/// mounted where an ext4 one used to be); files on such a pair are then copied instead
/// of cloned until the process restarts. On Windows the key is the volume mount point
/// (for example `D:\\`), so reassigning a drive letter to another volume has the same
/// effect as a remount.
#[derive(Debug, Default)]
pub struct ReflinkFallbackRecord {
    pairs: Mutex<Vec<(ReflinkDeviceId, ReflinkDeviceId)>>,
}

impl ReflinkFallbackRecord {
    /// An empty record; usable in a `static`.
    pub const fn new() -> Self {
        Self {
            pairs: Mutex::new(Vec::new()),
        }
    }

    /// True when clones from `src` to `dst` were refused for the pair as a whole.
    pub fn contains(&self, src: &ReflinkDeviceId, dst: &ReflinkDeviceId) -> bool {
        self.lock().iter().any(|(s, d)| s == src && d == dst)
    }

    /// Number of recorded pairs.
    pub fn len(&self) -> usize {
        self.lock().len()
    }

    /// True when no pair is recorded.
    pub fn is_empty(&self) -> bool {
        self.lock().is_empty()
    }

    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    pub(super) fn insert(&self, pair: (ReflinkDeviceId, ReflinkDeviceId)) {
        let mut pairs = self.lock();
        if !pairs.contains(&pair) {
            pairs.push(pair);
        }
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, Vec<(ReflinkDeviceId, ReflinkDeviceId)>> {
        // The guarded data is a plain set; a panic while holding the lock cannot leave it
        // half-updated, so a poisoned lock is still usable.
        self.pairs
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }
}

/// Device pair that [`super::clone_file_cow_recorded`] keys on for cloning `src` to
/// `dst`. The destination side is always the directory that will hold `dst`
/// (`dst.parent()`, or `.` for a bare file name), never `dst` itself, which may not exist
/// yet.
///
/// - Unix: `st_dev` of `lstat(src)` (the source entry itself; a symlink is not followed)
///   and `st_dev` of `stat(dst.parent())` (followed, so a symlinked parent directory
///   counts as the device it points to).
/// - Windows: the volume mount point that `GetVolumePathNameW` returns for `src` and for
///   `dst.parent()` (for example `C:\` or a mounted-folder path), compared as strings;
///   `lstat(src)` must still succeed. A volume reached through two mount points therefore
///   gives two different ids.
///
/// `None` when the source entry cannot be read or either id cannot be determined
/// (for example a destination parent that does not exist yet on Unix); no pair is then
/// recorded or checked.
pub fn reflink_device_pair(src: &Path, dst: &Path) -> Option<(ReflinkDeviceId, ReflinkDeviceId)> {
    let src_meta = fs::symlink_metadata(src).ok()?;
    device_pair_with_src_meta(src, &src_meta, dst)
}

/// Directory that keys the destination side of the pair: `dst.parent()`, or `.` for a
/// bare file name.
pub(super) fn destination_key_dir(dst: &Path) -> &Path {
    match dst.parent() {
        Some(p) if !p.as_os_str().is_empty() => p,
        _ => Path::new("."),
    }
}

/// Unix device pair from one `stat` of `dst_parent`, plus whether that `stat` showed a
/// directory (following symlinks), so the caller can skip creating the parent.
#[cfg(unix)]
pub(super) fn unix_device_pair_and_parent_kind(
    src_meta: &fs::Metadata,
    dst_parent: &Path,
) -> Option<((ReflinkDeviceId, ReflinkDeviceId), bool)> {
    use std::os::unix::fs::MetadataExt;

    let parent_meta = fs::metadata(dst_parent).ok()?;
    Some((
        (
            ReflinkDeviceId(src_meta.dev()),
            ReflinkDeviceId(parent_meta.dev()),
        ),
        parent_meta.is_dir(),
    ))
}

/// [`reflink_device_pair`] reusing an `lstat` of `src` the caller already holds, so the
/// recorded path costs one extra `stat` (of the destination's parent) per file on Unix.
pub(super) fn device_pair_with_src_meta(
    src: &Path,
    src_meta: &fs::Metadata,
    dst: &Path,
) -> Option<(ReflinkDeviceId, ReflinkDeviceId)> {
    let dst_parent = destination_key_dir(dst);

    #[cfg(unix)]
    {
        let _ = src;
        unix_device_pair_and_parent_kind(src_meta, dst_parent).map(|(pair, _)| pair)
    }

    #[cfg(windows)]
    {
        let _ = src_meta;
        let src_vol = super::windows_refs::volume_path_name(src)?;
        let dst_vol = super::windows_refs::volume_path_name(dst_parent)?;
        Some((ReflinkDeviceId(src_vol), ReflinkDeviceId(dst_vol)))
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (src, src_meta, dst_parent);
        None
    }
}
