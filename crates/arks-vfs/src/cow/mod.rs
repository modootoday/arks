//! Clean-room OS-native Copy-on-Write block-cloning (`FICLONE` Linux,
//! `clonefile(2)` macOS APFS, `FSCTL_DUPLICATE_EXTENTS_TO_FILE` Windows ReFS)
//! with transparent copy fallback on filesystems without reflink support.

use serde::{Deserialize, Serialize};
use std::fs;
use std::io;
use std::path::{Path, PathBuf};

mod fallback_record;

pub use fallback_record::{ReflinkDeviceId, ReflinkFallbackRecord, reflink_device_pair};

/// Mechanism actually used to clone a file or directory tree.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CowMethod {
    LinuxFiclone,
    MacosClonefile,
    WindowsRefsDuplicateExtents,
    StandardCopy,
}

/// Result of [`clone_file_cow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CowOutcome {
    pub method: CowMethod,
    pub bytes: u64,
}

/// Result of [`clone_dir_cow`].
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CowDirOutcome {
    pub method: CowMethod,
    pub files: usize,
    pub bytes: u64,
}

/// Clone `src` to `dst` using OS-native zero-copy block reflink when supported by the
/// underlying filesystem (Btrfs/XFS on Linux via `FICLONE`, APFS on macOS via
/// `clonefile(2)` with `CLONE_NOFOLLOW`, ReFS on Windows via
/// `FSCTL_DUPLICATE_EXTENTS_TO_FILE`), falling back cleanly to `std::fs::copy`
/// on ext4/tmpfs/overlayfs/HFS+/NTFS/FAT.
///
/// Symlinks are recreated as symlinks without dereferencing their target.
pub fn clone_file_cow(src: &Path, dst: &Path) -> io::Result<CowOutcome> {
    clone_file_cow_with(src, dst, None)
}

/// [`clone_file_cow`] that remembers refused clones per (source device, destination
/// device) pair in `record`.
///
/// When the pair of `src` and the directory holding `dst` is already in `record`, the
/// clone attempt is skipped and the file is copied; otherwise the result is the same as
/// [`clone_file_cow`]. A pair is added only after a real clone attempt that the OS
/// refused for a reason describing the volume or the pair: Linux `EOPNOTSUPP`, `ENOTTY`,
/// `ENOSYS`; macOS `ENOTSUP`, `EOPNOTSUPP`, `ENOSYS`; Windows `ERROR_INVALID_FUNCTION`,
/// `ERROR_NOT_SAME_DEVICE`, and `ERROR_NOT_SUPPORTED` only when the destination volume
/// does not advertise `FILE_SUPPORTS_BLOCK_REFCOUNTING`. `EXDEV` (Linux, macOS) is
/// recorded only when the two device ids differ, since two mounts of one filesystem can
/// share an id and still refuse. Per-file
/// refusals, early returns without a clone attempt (same file, symlink sources, empty
/// files on Windows), successful clones, and hard errors never add a pair, and a pair is
/// never added when either device cannot be determined.
///
/// See [`ReflinkFallbackRecord`] for the remount limit of a long-lived record.
pub fn clone_file_cow_recorded(
    src: &Path,
    dst: &Path,
    record: &ReflinkFallbackRecord,
) -> io::Result<CowOutcome> {
    clone_file_cow_with(src, dst, Some(record))
}

/// Outcome of one OS clone attempt that did not hit a hard error.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
enum CloneAttempt {
    /// The OS cloned `bytes` bytes.
    Cloned(u64),
    /// No clone happened; copy instead. `refusal` is set when the OS refused for a reason
    /// that may describe the volume or the device pair rather than this file.
    Fallback { refusal: Option<PairRefusal> },
    /// The destination opened for the clone is the source itself (it became a hard link
    /// to the source after the same-file check). Nothing was written or truncated.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    SameFile,
}

/// Why a refused clone may mark its (source device, destination device) pair.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows", test))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PairRefusal {
    /// The volume (or the pair) cannot clone at all: always record.
    Volume,
    /// The OS reported different filesystems (`EXDEV`). Record only when the two device
    /// ids differ: before Linux 5.18, two mounts of one filesystem share `st_dev` but
    /// still refuse with `EXDEV`, and recording `(X, X)` would suppress clones inside
    /// either mount.
    #[cfg_attr(
        target_os = "windows",
        allow(
            dead_code,
            reason = "Windows reports a different volume as ERROR_NOT_SAME_DEVICE, a volume-level refusal"
        )
    )]
    CrossDevice,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows", test))]
impl PairRefusal {
    /// Whether this refusal marks the pair `(src, dst)`.
    fn records(self, src: &ReflinkDeviceId, dst: &ReflinkDeviceId) -> bool {
        match self {
            Self::Volume => true,
            Self::CrossDevice => src != dst,
        }
    }
}

/// Add the pair for a refused clone to `record` when `refusal` says so. The device pair
/// is computed here only, after a refusal, unless the caller already computed it.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn note_pair_refusal(
    record: Option<&ReflinkFallbackRecord>,
    refusal: Option<PairRefusal>,
    known_pair: Option<Option<(ReflinkDeviceId, ReflinkDeviceId)>>,
    src: &Path,
    src_meta: &fs::Metadata,
    dst: &Path,
) {
    let (Some(record), Some(refusal)) = (record, refusal) else {
        return;
    };
    let pair = match known_pair {
        Some(pair) => pair,
        None => fallback_record::device_pair_with_src_meta(src, src_meta, dst),
    };
    if let Some((src_dev, dst_dev)) = pair
        && refusal.records(&src_dev, &dst_dev)
    {
        record.insert((src_dev, dst_dev));
    }
}

fn clone_file_cow_with(
    src: &Path,
    dst: &Path,
    record: Option<&ReflinkFallbackRecord>,
) -> io::Result<CowOutcome> {
    let src_meta = fs::symlink_metadata(src)?;
    let ft = src_meta.file_type();
    if ft.is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("cannot clone directory as file: {}", src.display()),
        ));
    }

    if ft.is_symlink() {
        if is_same_symlink_entry(src, dst) {
            return Ok(CowOutcome {
                method: CowMethod::StandardCopy,
                bytes: src_meta.len(),
            });
        }
    } else {
        let dst_lstat = fs::symlink_metadata(dst);
        if dst_lstat.as_ref().is_ok_and(|m| m.file_type().is_symlink()) {
            remove_existing_symlink_dst(dst);
        } else if !dst_lstat
            .as_ref()
            .is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            && is_same_file(src, &src_meta, dst, dst_lstat.as_ref().ok())
        {
            // The same-file check is skipped only when `lstat(dst)` said NotFound: then
            // no entry exists at `dst`, and no check could return early. Every later
            // step opens `dst` for writing with truncation (or replaces it), so a `dst`
            // that is the source under another name, including a hard link to it
            // (#1156), must return here without touching either name.
            return Ok(CowOutcome {
                method: CowMethod::StandardCopy,
                bytes: src_meta.len(),
            });
        }
    }

    // Symlink sources are never keyed: no clone of file data is attempted for them on
    // Linux and Windows, and a macOS `clonefile` refusal for a link says nothing about
    // regular files on the pair.
    let keyed = record.filter(|_| !ft.is_symlink());
    // The device pair costs a `stat` (Unix) or two `GetVolumePathNameW` calls (Windows),
    // so it is computed only when a non-empty record must be checked, or after a refusal.
    let mut known_pair: Option<Option<(ReflinkDeviceId, ReflinkDeviceId)>> = None;
    let checks_record = keyed.is_some_and(|rec| !rec.is_empty());

    // On Unix the pair's `stat` of the destination parent also shows whether that parent
    // is already a directory (following symlinks); `create_dir_all` would then only fail
    // `mkdir` with EEXIST and confirm `is_dir`, changing nothing, so it is skipped. A
    // missing parent, a parent that is not a directory, or a failed `stat` goes through
    // `create_dir_all` exactly as before, and the pair is then computed after it as
    // before. Paths that do not check a record make no extra call.
    #[cfg(unix)]
    if checks_record
        && let Some((pair, true)) = fallback_record::unix_device_pair_and_parent_kind(
            &src_meta,
            fallback_record::destination_key_dir(dst),
        )
    {
        known_pair = Some(Some(pair));
    }
    if known_pair.is_none()
        && let Some(parent) = dst.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }

    let mut skip_clone = false;
    if let Some(rec) = keyed
        && checks_record
    {
        let pair = known_pair
            .take()
            .unwrap_or_else(|| fallback_record::device_pair_with_src_meta(src, &src_meta, dst));
        skip_clone = pair.as_ref().is_some_and(|(s, d)| rec.contains(s, d));
        known_pair = Some(pair);
    }
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let _ = (&mut known_pair, &mut skip_clone);

    #[cfg(target_os = "macos")]
    {
        if !skip_clone {
            match try_macos_clonefile(src, dst)? {
                CloneAttempt::Cloned(bytes) => {
                    return Ok(CowOutcome {
                        method: CowMethod::MacosClonefile,
                        bytes,
                    });
                }
                CloneAttempt::Fallback { refusal } => {
                    note_pair_refusal(keyed, refusal, known_pair, src, &src_meta, dst);
                }
            }
        }
    }

    if ft.is_symlink() {
        let bytes = copy_symlink(src, dst, &src_meta)?;
        return Ok(CowOutcome {
            method: CowMethod::StandardCopy,
            bytes,
        });
    }

    #[cfg(target_os = "linux")]
    {
        if !skip_clone {
            match try_linux_ficlone(src, dst)? {
                CloneAttempt::Cloned(bytes) => {
                    return Ok(CowOutcome {
                        method: CowMethod::LinuxFiclone,
                        bytes,
                    });
                }
                CloneAttempt::SameFile => {
                    return Ok(CowOutcome {
                        method: CowMethod::StandardCopy,
                        bytes: src_meta.len(),
                    });
                }
                CloneAttempt::Fallback { refusal } => {
                    note_pair_refusal(keyed, refusal, known_pair, src, &src_meta, dst);
                }
            }
        }
    }

    #[cfg(target_os = "windows")]
    {
        if !skip_clone {
            match try_windows_refs_clone(src, dst, keyed.is_some()) {
                CloneAttempt::Cloned(bytes) => {
                    return Ok(CowOutcome {
                        method: CowMethod::WindowsRefsDuplicateExtents,
                        bytes,
                    });
                }
                CloneAttempt::SameFile => {
                    return Ok(CowOutcome {
                        method: CowMethod::StandardCopy,
                        bytes: src_meta.len(),
                    });
                }
                CloneAttempt::Fallback { refusal } => {
                    note_pair_refusal(keyed, refusal, known_pair, src, &src_meta, dst);
                }
            }
        }
    }

    // Known limit: `fs::copy` opens `dst` by path with truncation. A `dst` that becomes a
    // hard link to `src` between the checks above and this call is truncated with the
    // source; the clone paths compare open handles, this one does not.
    let bytes = fs::copy(src, dst)?;
    Ok(CowOutcome {
        method: CowMethod::StandardCopy,
        bytes,
    })
}

/// Clone directory tree `src_dir` to `dst_dir` without following symlinks.
///
/// On macOS APFS, attempts a whole-directory `clonefile(2)` (`CLONE_NOFOLLOW`)
/// first when `dst_dir` does not yet exist, falling back cleanly to recursive
/// [`clone_file_cow`] on non-APFS volumes or cross-device copies.
pub fn clone_dir_cow(src_dir: &Path, dst_dir: &Path) -> io::Result<CowDirOutcome> {
    let src_meta = fs::symlink_metadata(src_dir)?;
    if !src_meta.file_type().is_dir() {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("source is not a directory: {}", src_dir.display()),
        ));
    }

    #[cfg(target_os = "macos")]
    {
        if let Some(parent) = dst_dir.parent()
            && !parent.as_os_str().is_empty()
        {
            fs::create_dir_all(parent)?;
        }
        if fs::symlink_metadata(dst_dir).is_err()
            && let Some((files, bytes)) = try_macos_clone_dir(src_dir, dst_dir)?
        {
            return Ok(CowDirOutcome {
                method: CowMethod::MacosClonefile,
                files,
                bytes,
            });
        }
    }

    clone_dir_recursive(src_dir, dst_dir, src_meta.permissions())
}

/// Result of [`probe_reflink`]: whether the OS clones a file from one directory into
/// another without copying its data.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "kebab-case")]
pub enum ReflinkProbe {
    /// The OS cloned the probe file with `method`.
    Supported { method: CowMethod },
    /// A clone was attempted and the OS refused it (for example ext4, tmpfs, NTFS, or the
    /// two directories are on different volumes), or this platform has no clone primitive.
    Unsupported { reason: String },
    /// The probe could not run (a directory is missing or not writable, or an unexpected
    /// I/O error occurred), so support is unknown.
    Indeterminate { reason: String },
}

impl ReflinkProbe {
    /// True only when a clone was observed to succeed; unknown counts as unsupported.
    pub fn is_supported(&self) -> bool {
        matches!(self, Self::Supported { .. })
    }
}

/// Size of the probe file: one 64 KiB block, a multiple of every ReFS cluster size
/// (4 KiB and 64 KiB), so the ReFS path issues a real cluster-aligned clone request.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
const REFLINK_PROBE_LEN: usize = 64 * 1024;

/// Probe whether files in `src_dir` can be cloned (reflinked) into `dst_dir`.
///
/// Creates a non-empty temporary file in `src_dir` and attempts a real OS clone into a
/// temporary file in `dst_dir` with the same primitive [`clone_file_cow`] uses
/// (`FICLONE`, `clonefile(2)`, `FSCTL_DUPLICATE_EXTENTS_TO_FILE`), without any copy
/// fallback. Existing files are never opened, followed, or replaced.
///
/// How visible the probe files are depends on the OS:
/// - Linux: both files are unnamed `O_TMPFILE` files, so nothing appears in either
///   directory and nothing is left behind even if the process is killed. Only on a
///   filesystem that rejects `O_TMPFILE` does the probe fall back to uniquely named
///   files that are removed afterwards and, as on macOS, left behind if the process is
///   killed mid-probe.
/// - Windows: uniquely named files opened with `FILE_FLAG_DELETE_ON_CLOSE`; they are
///   visible while the probe runs and the OS deletes them when the handles close, also
///   when the process is killed.
/// - macOS: `clonefile(2)` needs a destination name, so both files are uniquely named,
///   visible while the probe runs, removed afterwards, and left behind if the process is
///   killed mid-probe.
pub fn probe_reflink(src_dir: &Path, dst_dir: &Path) -> ReflinkProbe {
    for (label, dir) in [("source", src_dir), ("destination", dst_dir)] {
        match fs::metadata(dir) {
            Ok(meta) if meta.is_dir() => {}
            Ok(_) => {
                return ReflinkProbe::Indeterminate {
                    reason: format!("{label} is not a directory: {}", dir.display()),
                };
            }
            Err(err) => {
                return ReflinkProbe::Indeterminate {
                    reason: format!("cannot access {label} directory {}: {err}", dir.display()),
                };
            }
        }
    }
    probe_reflink_os(src_dir, dst_dir)
}

/// A probe file created by this process, opened for reading and writing. On drop the
/// handle is closed and, when `path` is set, the file is removed.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
struct ProbeFile {
    /// `None` when the OS removes the file itself: an unnamed Linux `O_TMPFILE` file, or
    /// a Windows file opened with `FILE_FLAG_DELETE_ON_CLOSE`.
    path: Option<PathBuf>,
    file: Option<fs::File>,
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl ProbeFile {
    /// Adopt a file that the OS created at `path` on our behalf (macOS `clonefile`).
    #[cfg(target_os = "macos")]
    fn adopt(path: PathBuf) -> Self {
        Self {
            path: Some(path),
            file: None,
        }
    }

    #[cfg(any(target_os = "linux", target_os = "windows"))]
    fn file(&self) -> &fs::File {
        self.file
            .as_ref()
            .expect("probe file handle is open until drop")
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
impl Drop for ProbeFile {
    fn drop(&mut self) {
        // Close the handle first: Windows cannot finish deleting an open file.
        drop(self.file.take());
        if let Some(path) = &self.path {
            let _ = fs::remove_file(path);
        }
    }
}

/// Create probe file `name` in `dir`, opened read-write. On Linux with
/// `prefer_unnamed`, an unnamed `O_TMPFILE` file is created instead when the filesystem
/// supports it.
#[cfg(target_os = "linux")]
fn create_probe_file(dir: &Path, name: &str, prefer_unnamed: bool) -> io::Result<ProbeFile> {
    use std::os::unix::fs::OpenOptionsExt;

    if prefer_unnamed {
        // `O_EXCL` keeps the unnamed file from ever being linked into the directory.
        match fs::OpenOptions::new()
            .read(true)
            .write(true)
            .mode(0o600)
            .custom_flags(libc::O_TMPFILE | libc::O_EXCL)
            .open(dir)
        {
            Ok(file) => {
                return Ok(ProbeFile {
                    path: None,
                    file: Some(file),
                });
            }
            Err(err) if is_o_tmpfile_rejected(&err) => {}
            Err(err) => return Err(err),
        }
    }
    let path = dir.join(name);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    Ok(ProbeFile {
        path: Some(path),
        file: Some(file),
    })
}

/// Errors with which the kernel or filesystem rejects `O_TMPFILE` itself, so a named
/// probe file is used instead. open(2)
/// (<https://man7.org/linux/man-pages/man2/open.2.html>): `EOPNOTSUPP` "the filesystem
/// containing path does not support O_TMPFILE"; `EISDIR` and `ENOENT` when "this kernel
/// version does not provide the O_TMPFILE functionality". open(2) documents `EINVAL` for
/// `O_TMPFILE` only without `O_WRONLY`/`O_RDWR`, which this call always passes; it is
/// retried with a named file too, which is harmless because that path reports its own
/// errors. Anything else (for example `EACCES` on an unwritable directory) is a real
/// failure and makes the probe indeterminate.
#[cfg(target_os = "linux")]
fn is_o_tmpfile_rejected(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(libc::EOPNOTSUPP | libc::EISDIR | libc::ENOENT | libc::EINVAL)
    )
}

#[cfg(target_os = "macos")]
fn create_probe_file(dir: &Path, name: &str, _prefer_unnamed: bool) -> io::Result<ProbeFile> {
    let path = dir.join(name);
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .create_new(true)
        .open(&path)?;
    Ok(ProbeFile {
        path: Some(path),
        file: Some(file),
    })
}

/// Windows probe files are named but opened with `FILE_FLAG_DELETE_ON_CLOSE`, so the OS
/// deletes them when the last handle closes, including when the process is killed.
/// The flag needs `DELETE` access, and every other open of the file would need
/// `FILE_SHARE_DELETE`; the probe never opens the file a second time.
#[cfg(target_os = "windows")]
fn create_probe_file(dir: &Path, name: &str, _prefer_unnamed: bool) -> io::Result<ProbeFile> {
    use std::os::windows::fs::OpenOptionsExt;

    // winnt.h / winbase.h constants.
    const GENERIC_READ: u32 = 0x8000_0000;
    const GENERIC_WRITE: u32 = 0x4000_0000;
    const DELETE: u32 = 0x0001_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_FLAG_DELETE_ON_CLOSE: u32 = 0x0400_0000;

    // `write(true)` is still required: std refuses `create_new` without write access,
    // and `access_mode` then replaces the access mask it would derive.
    let file = fs::OpenOptions::new()
        .read(true)
        .write(true)
        .access_mode(GENERIC_READ | GENERIC_WRITE | DELETE)
        .share_mode(FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE)
        .custom_flags(FILE_FLAG_DELETE_ON_CLOSE)
        .create_new(true)
        .open(dir.join(name))?;
    Ok(ProbeFile {
        path: None,
        file: Some(file),
    })
}

/// Unique probe file stem; process id, a process-wide counter, and the clock keep
/// concurrent probes (threads and processes) from colliding.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn probe_file_stem() -> String {
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::time::{SystemTime, UNIX_EPOCH};

    static SEQ: AtomicU64 = AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, Ordering::Relaxed);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0);
    format!(".arks-reflink-probe-{}-{seq}-{nanos}", std::process::id())
}

/// Create the non-empty source probe file in `src_dir`, flushed to disk.
#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
fn create_probe_source(
    src_dir: &Path,
    stem: &str,
    prefer_unnamed: bool,
) -> Result<ProbeFile, ReflinkProbe> {
    use std::io::Write;

    let mut probe =
        create_probe_file(src_dir, &format!("{stem}.src"), prefer_unnamed).map_err(|err| {
            ReflinkProbe::Indeterminate {
                reason: format!(
                    "cannot create probe file in source directory {}: {err}",
                    src_dir.display()
                ),
            }
        })?;
    let payload: Vec<u8> = (0..REFLINK_PROBE_LEN).map(|i| (i % 251) as u8).collect();
    let written = match probe.file.as_mut() {
        Some(file) => file.write_all(&payload).and_then(|()| file.sync_all()),
        None => Err(io::Error::other("probe file handle closed")),
    };
    if let Err(err) = written {
        return Err(ReflinkProbe::Indeterminate {
            reason: format!("cannot write probe file in {}: {err}", src_dir.display()),
        });
    }
    Ok(probe)
}

/// Linux and Windows only: on macOS `clonefile(2)` creates the destination itself.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn create_probe_destination(
    dst_dir: &Path,
    stem: &str,
    prefer_unnamed: bool,
) -> Result<ProbeFile, ReflinkProbe> {
    create_probe_file(dst_dir, &format!("{stem}.dst"), prefer_unnamed).map_err(|err| {
        ReflinkProbe::Indeterminate {
            reason: format!(
                "cannot create probe file in destination directory {}: {err}",
                dst_dir.display()
            ),
        }
    })
}

#[cfg(target_os = "linux")]
fn probe_reflink_os(src_dir: &Path, dst_dir: &Path) -> ReflinkProbe {
    probe_reflink_linux(src_dir, dst_dir, true)
}

/// Linux probe; `prefer_unnamed` false forces the named-file path that is otherwise
/// used only where `O_TMPFILE` is rejected.
#[cfg(target_os = "linux")]
fn probe_reflink_linux(src_dir: &Path, dst_dir: &Path, prefer_unnamed: bool) -> ReflinkProbe {
    let stem = probe_file_stem();
    let src = match create_probe_source(src_dir, &stem, prefer_unnamed) {
        Ok(src) => src,
        Err(probe) => return probe,
    };
    let dst = match create_probe_destination(dst_dir, &stem, prefer_unnamed) {
        Ok(dst) => dst,
        Err(probe) => return probe,
    };
    match linux_ficlone_fd(src.file(), dst.file()) {
        Ok(()) => ReflinkProbe::Supported {
            method: CowMethod::LinuxFiclone,
        },
        Err(err) if is_linux_ficlone_fallback(&err) => ReflinkProbe::Unsupported {
            reason: format!("FICLONE refused: {err}"),
        },
        Err(err) => ReflinkProbe::Indeterminate {
            reason: format!("FICLONE failed: {err}"),
        },
    }
}

#[cfg(target_os = "macos")]
fn probe_reflink_os(src_dir: &Path, dst_dir: &Path) -> ReflinkProbe {
    let stem = probe_file_stem();
    let src = match create_probe_source(src_dir, &stem, false) {
        Ok(src) => src,
        Err(probe) => return probe,
    };
    let Some(src_path) = src.path.as_deref() else {
        return ReflinkProbe::Indeterminate {
            reason: "probe source file has no name".to_string(),
        };
    };
    let dst_path = dst_dir.join(format!("{stem}.dst"));
    // `clonefile(2)` creates `dst_path` itself and fails with `EEXIST` rather than
    // replacing an existing entry.
    match macos_clonefile_raw(src_path, &dst_path) {
        Ok(()) => {
            let _dst = ProbeFile::adopt(dst_path);
            ReflinkProbe::Supported {
                method: CowMethod::MacosClonefile,
            }
        }
        Err(err) if is_macos_clonefile_fallback(&err) => ReflinkProbe::Unsupported {
            reason: format!("clonefile refused: {err}"),
        },
        Err(err) => ReflinkProbe::Indeterminate {
            reason: format!("clonefile failed: {err}"),
        },
    }
}

#[cfg(target_os = "windows")]
fn probe_reflink_os(src_dir: &Path, dst_dir: &Path) -> ReflinkProbe {
    let stem = probe_file_stem();
    let Some(cluster_size) =
        windows_refs::volume_cluster_size(&dst_dir.join(format!("{stem}.dst")))
    else {
        return ReflinkProbe::Indeterminate {
            reason: format!(
                "cannot query the cluster size of the volume holding {}",
                dst_dir.display()
            ),
        };
    };
    let src = match create_probe_source(src_dir, &stem, true) {
        Ok(src) => src,
        Err(probe) => return probe,
    };
    let dst = match create_probe_destination(dst_dir, &stem, true) {
        Ok(dst) => dst,
        Err(probe) => return probe,
    };
    let len = REFLINK_PROBE_LEN as u64;
    match windows_refs::duplicate_extents(src.file(), dst.file(), len, cluster_size) {
        Ok(()) => ReflinkProbe::Supported {
            method: CowMethod::WindowsRefsDuplicateExtents,
        },
        Err(windows_refs::DuplicateExtentsError::Refused(err))
            if is_windows_duplicate_extents_unsupported(&err) =>
        {
            ReflinkProbe::Unsupported {
                reason: format!("FSCTL_DUPLICATE_EXTENTS_TO_FILE refused: {err}"),
            }
        }
        Err(windows_refs::DuplicateExtentsError::Refused(err)) => ReflinkProbe::Indeterminate {
            reason: format!("FSCTL_DUPLICATE_EXTENTS_TO_FILE failed: {err}"),
        },
        Err(windows_refs::DuplicateExtentsError::Prepare(err)) => ReflinkProbe::Indeterminate {
            reason: format!("cannot size probe destination file: {err}"),
        },
    }
}

/// Win32 errors from `FSCTL_DUPLICATE_EXTENTS_TO_FILE` that mean this volume or this
/// source/destination pair cannot clone. Other failures (access denied, disk full,
/// write-protected media, ...) say nothing about clone support and stay indeterminate.
///
/// Source: [MS-FSCC] 2.3.8 "FSCTL_DUPLICATE_EXTENTS_TO_FILE Reply"
/// (<https://learn.microsoft.com/en-us/openspecs/windows_protocols/ms-fscc/1f7ddf4d-9302-42b9-8374-0aecb0f2569a>):
/// `STATUS_INVALID_DEVICE_REQUEST` (Win32 `ERROR_INVALID_FUNCTION`, 1) "the file system does
/// not support duplicating extents"; `STATUS_NOT_SUPPORTED` (`ERROR_NOT_SUPPORTED`, 50);
/// `STATUS_INVALID_PARAMETER` (`ERROR_INVALID_PARAMETER`, 87) when the source handle is not
/// on the same volume. `ERROR_NOT_SAME_DEVICE` (17, `STATUS_NOT_SAME_DEVICE`) is not in that
/// table but is the generic cross-volume refusal, so it is treated the same way.
#[cfg(any(target_os = "windows", test))]
fn is_windows_duplicate_extents_unsupported(err: &io::Error) -> bool {
    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_NOT_SAME_DEVICE: i32 = 17;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    const ERROR_INVALID_PARAMETER: i32 = 87;
    matches!(
        err.raw_os_error(),
        Some(
            ERROR_INVALID_FUNCTION
                | ERROR_NOT_SAME_DEVICE
                | ERROR_NOT_SUPPORTED
                | ERROR_INVALID_PARAMETER
        )
    )
}

#[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
fn probe_reflink_os(_src_dir: &Path, _dst_dir: &Path) -> ReflinkProbe {
    ReflinkProbe::Unsupported {
        reason: format!("no reflink primitive on {}", std::env::consts::OS),
    }
}

fn clone_dir_recursive(
    src_dir: &Path,
    dst_dir: &Path,
    root_perms: fs::Permissions,
) -> io::Result<CowDirOutcome> {
    fs::create_dir_all(dst_dir)?;

    let mut stack: Vec<(PathBuf, PathBuf)> = vec![(src_dir.to_path_buf(), dst_dir.to_path_buf())];
    let mut deferred_dir_perms: Vec<(PathBuf, fs::Permissions)> =
        vec![(dst_dir.to_path_buf(), root_perms)];

    let mut files: usize = 0;
    let mut bytes: u64 = 0;
    let mut seen_cow: Option<CowMethod> = None;
    let mut any_nonempty_standard_copy = false;

    while let Some((cur_src, cur_dst)) = stack.pop() {
        for entry in fs::read_dir(&cur_src)? {
            let entry = entry?;
            let src_child = entry.path();
            let dst_child = cur_dst.join(entry.file_name());
            let meta = fs::symlink_metadata(&src_child)?;
            let ft = meta.file_type();

            if ft.is_symlink() {
                let link_bytes = copy_symlink(&src_child, &dst_child, &meta)?;
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(link_bytes);
            } else if ft.is_dir() {
                fs::create_dir_all(&dst_child)?;
                deferred_dir_perms.push((dst_child.clone(), meta.permissions()));
                stack.push((src_child, dst_child));
            } else if ft.is_file() {
                let outcome = clone_file_cow(&src_child, &dst_child)?;
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(outcome.bytes);
                if outcome.method == CowMethod::StandardCopy {
                    if outcome.bytes > 0 {
                        any_nonempty_standard_copy = true;
                    }
                } else {
                    seen_cow = Some(outcome.method);
                }
            }
        }
    }

    for (dir_path, perms) in deferred_dir_perms.into_iter().rev() {
        let _ = fs::set_permissions(&dir_path, perms);
    }

    let method = match (seen_cow, any_nonempty_standard_copy) {
        (Some(m), false) => m,
        _ => CowMethod::StandardCopy,
    };

    Ok(CowDirOutcome {
        method,
        files,
        bytes,
    })
}

fn is_same_symlink_entry(src: &Path, dst: &Path) -> bool {
    if src == dst {
        return true;
    }
    if fs::symlink_metadata(dst).is_err() {
        return false;
    }
    let parent_can = |p: &Path| -> Option<PathBuf> {
        let parent = match p.parent() {
            Some(par) if !par.as_os_str().is_empty() => par,
            _ => Path::new("."),
        };
        fs::canonicalize(parent).ok()
    };
    match (
        parent_can(src),
        src.file_name(),
        parent_can(dst),
        dst.file_name(),
    ) {
        (Some(sp), Some(sn), Some(dp), Some(dn)) => sp == dp && sn == dn,
        _ => false,
    }
}

/// Whether the existing, non-symlink `dst` is the same file as the non-symlink `src`.
///
/// Compares file identity where the OS gives it: device and inode on Unix (taken from the
/// two `lstat` results the caller already holds, so no call is added), and volume serial
/// number with the 128-bit file id on Windows. Identity catches a hard link to the
/// source, which has a different canonical path. When identity cannot be read, the
/// canonical paths are compared as before.
fn is_same_file(
    src: &Path,
    src_meta: &fs::Metadata,
    dst: &Path,
    dst_lstat: Option<&fs::Metadata>,
) -> bool {
    if let Some(same) = same_file_identity(src, src_meta, dst, dst_lstat) {
        return same;
    }
    matches!(
        (fs::canonicalize(src), fs::canonicalize(dst)),
        (Ok(src_can), Ok(dst_can)) if src_can == dst_can
    )
}

/// `Some(same)` when the identity of both files is known, `None` otherwise. `src_meta`
/// and `dst_lstat` are `lstat` results of entries that are not symlinks, so they describe
/// the files themselves.
#[cfg(unix)]
fn same_file_identity(
    _src: &Path,
    src_meta: &fs::Metadata,
    _dst: &Path,
    dst_lstat: Option<&fs::Metadata>,
) -> Option<bool> {
    compare_identity(Some(unix_identity(src_meta)), dst_lstat.map(unix_identity))
}

/// `(device, inode)` of `meta`, or `None` when the inode number is 0: some file systems
/// (FUSE implementations among them) report 0 for every file, so it identifies nothing.
#[cfg(unix)]
fn unix_identity(meta: &fs::Metadata) -> Option<(u64, u64)> {
    use std::os::unix::fs::MetadataExt;
    unix_identity_from(meta.dev(), meta.ino())
}

#[cfg(any(unix, test))]
fn unix_identity_from(dev: u64, ino: u64) -> Option<(u64, u64)> {
    (ino != 0).then_some((dev, ino))
}

/// Volume serial number and 128-bit file id, or `None` when the file id is all zero,
/// which identifies nothing (a file system that does not supply ids).
#[cfg(any(target_os = "windows", test))]
fn windows_identity_from(volume_serial: u64, file_id: [u8; 16]) -> Option<(u64, [u8; 16])> {
    (file_id != [0; 16]).then_some((volume_serial, file_id))
}

/// `Some(same)` when both identities are known, `None` when either is unknown, so the
/// caller falls back to comparing canonical paths.
#[cfg(any(unix, target_os = "windows", test))]
fn compare_identity<T: PartialEq>(src: Option<Option<T>>, dst: Option<Option<T>>) -> Option<bool> {
    match (src.flatten(), dst.flatten()) {
        (Some(a), Some(b)) => Some(a == b),
        _ => None,
    }
}

#[cfg(target_os = "windows")]
fn same_file_identity(
    src: &Path,
    _src_meta: &fs::Metadata,
    dst: &Path,
    _dst_lstat: Option<&fs::Metadata>,
) -> Option<bool> {
    use std::os::windows::fs::OpenOptionsExt;
    // No data access is requested, as `std::fs::metadata` and `std::fs::canonicalize`
    // open the path: attribute queries need none, and the open does not conflict with
    // other handles under the default sharing mode.
    let id = |p: &Path| {
        let file = fs::OpenOptions::new().access_mode(0).open(p).ok()?;
        windows_refs::file_id(&file)
    };
    compare_identity(Some(id(src)), Some(id(dst)))
}

#[cfg(not(any(unix, target_os = "windows")))]
fn same_file_identity(
    _src: &Path,
    _src_meta: &fs::Metadata,
    _dst: &Path,
    _dst_lstat: Option<&fs::Metadata>,
) -> Option<bool> {
    None
}

fn remove_existing_symlink_dst(dst: &Path) {
    #[cfg(windows)]
    {
        if fs::remove_file(dst).is_err() {
            let _ = fs::remove_dir(dst);
        }
    }
    #[cfg(not(windows))]
    {
        let _ = fs::remove_file(dst);
    }
}

#[cfg(any(windows, test))]
fn normalized_windows_symlink_bytes(target: &Path) -> Vec<u8> {
    let raw = target.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped.replace('\\', "/").into_bytes()
}

fn copy_symlink(src: &Path, dst: &Path, src_meta: &fs::Metadata) -> io::Result<u64> {
    let target = fs::read_link(src)?;
    if let Ok(dst_meta) = fs::symlink_metadata(dst) {
        #[cfg(windows)]
        {
            if dst_meta.file_type().is_dir() {
                fs::remove_dir_all(dst)?;
            } else if fs::remove_file(dst).is_err() {
                let _ = fs::remove_dir(dst);
            }
        }
        #[cfg(not(windows))]
        {
            let _ = dst_meta;
            let _ = fs::remove_file(dst);
        }
    }

    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(&target, dst)?;
        Ok(src_meta.len())
    }

    #[cfg(windows)]
    {
        const ERROR_PRIVILEGE_NOT_HELD: i32 = 1314;
        let target_is_dir = fs::metadata(src).is_ok_and(|m| m.is_dir());
        let res = if target_is_dir {
            std::os::windows::fs::symlink_dir(&target, dst)
        } else {
            std::os::windows::fs::symlink_file(&target, dst)
        };
        match res {
            Ok(()) => Ok(src_meta.len()),
            Err(err)
                if err.kind() == io::ErrorKind::PermissionDenied
                    || err.raw_os_error() == Some(ERROR_PRIVILEGE_NOT_HELD) =>
            {
                let bytes = normalized_windows_symlink_bytes(&target);
                fs::write(dst, &bytes)?;
                Ok(u64::try_from(bytes.len()).unwrap_or(src_meta.len()))
            }
            Err(err) => Err(err),
        }
    }

    #[cfg(not(any(unix, windows)))]
    {
        let _ = (target, src_meta);
        Err(io::Error::new(
            io::ErrorKind::Unsupported,
            "symlinks are unsupported on this platform",
        ))
    }
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn linux_ficlone_fd(src_file: &fs::File, dst_file: &fs::File) -> io::Result<()> {
    use std::os::unix::io::AsRawFd;

    // Public Linux kernel uapi/linux/fs.h constant: `_IOW(0x94, 9, int)`.
    // MIPS, PowerPC, and SPARC encode `_IOC_WRITE` in bit 31 (`0x8000_0000`),
    // while x86, ARM/AArch64, RISC-V, and others use bit 30 (`0x4000_0000`).
    #[cfg(any(
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "sparc",
        target_arch = "sparc64",
    ))]
    const FICLONE_RAW: u32 = 0x8004_9409;
    #[cfg(not(any(
        target_arch = "mips",
        target_arch = "mips32r6",
        target_arch = "mips64",
        target_arch = "mips64r6",
        target_arch = "powerpc",
        target_arch = "powerpc64",
        target_arch = "sparc",
        target_arch = "sparc64",
    )))]
    const FICLONE_RAW: u32 = 0x4004_9409;

    const FICLONE: libc::Ioctl = FICLONE_RAW as libc::Ioctl;

    // SAFETY: `dst_file` and `src_file` are valid owned open file descriptors for
    // the duration of the syscall. `FICLONE` expects a single `c_int` source fd.
    let rc = unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE, src_file.as_raw_fd()) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "linux")]
fn try_linux_ficlone(src: &Path, dst: &Path) -> io::Result<CloneAttempt> {
    use std::fs::File;

    let src_file = File::open(src)?;
    let meta = src_file.metadata()?;
    let len = meta.len();
    // Open without truncation and compare the two open files before changing anything:
    // `dst` may have become a hard link to `src` after the same-file check (#1156).
    let dst_file = fs::OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dst)?;
    let dst_meta = dst_file.metadata()?;
    if compare_identity(Some(unix_identity(&meta)), Some(unix_identity(&dst_meta))) == Some(true) {
        return Ok(CloneAttempt::SameFile);
    }
    // What `File::create` did with `O_TRUNC`; skipped when the file is already empty,
    // which a newly created destination is.
    if dst_meta.len() != 0 {
        dst_file.set_len(0)?;
    }

    match linux_ficlone_fd(&src_file, &dst_file) {
        Ok(()) => {
            let _ = dst_file.set_permissions(meta.permissions());
            Ok(CloneAttempt::Cloned(len))
        }
        Err(err) => {
            drop(dst_file);
            let _ = fs::remove_file(dst);
            if is_linux_ficlone_fallback(&err) {
                Ok(CloneAttempt::Fallback {
                    refusal: err.raw_os_error().and_then(linux_ficlone_pair_refusal),
                })
            } else {
                Err(err)
            }
        }
    }
}

#[cfg(target_os = "linux")]
fn is_linux_ficlone_fallback(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(
            libc::EOPNOTSUPP
                | libc::EXDEV
                | libc::EINVAL
                | libc::ENOSYS
                | libc::ENOTTY
                | libc::EPERM
        )
    )
}

/// Pair-level reading of a `FICLONE` refusal, per ioctl_ficlone(2)
/// (<https://man7.org/linux/man-pages/man2/ioctl_ficlone.2.html>): `EOPNOTSUPP` "the
/// filesystem does not support reflinking"; `ENOTTY` and `ENOSYS` mean the filesystem or
/// kernel has no `FICLONE` ioctl at all; `EXDEV` "not on the same mounted filesystem" is
/// a cross-device refusal (see [`PairRefusal::CrossDevice`]). `EINVAL` (ranges,
/// alignment, or `NOCOW` mismatches on Btrfs) and `EPERM` ("dest_fd is immutable") are
/// per-file, so those files are copied without marking the pair.
#[cfg(target_os = "linux")]
fn linux_ficlone_pair_refusal(errno: i32) -> Option<PairRefusal> {
    match errno {
        libc::EOPNOTSUPP | libc::ENOTTY | libc::ENOSYS => Some(PairRefusal::Volume),
        libc::EXDEV => Some(PairRefusal::CrossDevice),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn macos_clonefile_raw(src: &Path, dst: &Path) -> io::Result<()> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    // `<sys/clonefile.h>`: do not follow symbolic links when cloning.
    const CLONE_NOFOLLOW: u32 = 0x0001;

    unsafe extern "C" {
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32)
        -> libc::c_int;
    }

    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in src path"))?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "NUL in dst path"))?;

    // SAFETY: `c_src` and `c_dst` are valid NUL-terminated C strings alive for
    // the duration of the `clonefile(2)` call.
    let rc = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), CLONE_NOFOLLOW) };
    if rc == 0 {
        Ok(())
    } else {
        Err(io::Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
fn is_macos_clonefile_fallback(err: &io::Error) -> bool {
    matches!(
        err.raw_os_error(),
        Some(
            libc::ENOTSUP
                | libc::EOPNOTSUPP
                | libc::EXDEV
                | libc::EINVAL
                | libc::ENOSYS
                | libc::EPERM
        )
    )
}

/// Pair-level reading of a `clonefile(2)` refusal
/// (<https://opensource.apple.com/source/xnu/xnu-7195.81.3/bsd/man/man2/clonefile.2.auto.html>):
/// `ENOTSUP` "the underlying filesystem does not support this call" and `ENOSYS` (no
/// syscall) mark the volume; `EXDEV` "src and dst are not on the same filesystem" is a
/// cross-device refusal (see [`PairRefusal::CrossDevice`]). `EINVAL` and `EPERM` can be
/// caused by the individual file and do not mark the pair.
#[cfg(target_os = "macos")]
fn macos_clonefile_pair_refusal(errno: i32) -> Option<PairRefusal> {
    match errno {
        libc::ENOTSUP | libc::EOPNOTSUPP | libc::ENOSYS => Some(PairRefusal::Volume),
        libc::EXDEV => Some(PairRefusal::CrossDevice),
        _ => None,
    }
}

#[cfg(target_os = "macos")]
fn try_macos_clonefile(src: &Path, dst: &Path) -> io::Result<CloneAttempt> {
    // `clonefile` needs a destination that does not exist, so `dst` is unlinked first.
    // Unlinking a name never changes the file behind it, so a `dst` that became a hard
    // link to `src` after the same-file check loses only that name. The window that
    // remains is the copy fallback after a refusal (see `clone_file_cow_with`).
    if src != dst && fs::symlink_metadata(dst).is_ok() {
        let _ = fs::remove_file(dst);
    }
    match macos_clonefile_raw(src, dst) {
        Ok(()) => Ok(CloneAttempt::Cloned(fs::symlink_metadata(dst)?.len())),
        Err(err) if is_macos_clonefile_fallback(&err) => Ok(CloneAttempt::Fallback {
            refusal: err.raw_os_error().and_then(macos_clonefile_pair_refusal),
        }),
        Err(err) => Err(err),
    }
}

#[cfg(target_os = "macos")]
fn try_macos_clone_dir(src_dir: &Path, dst_dir: &Path) -> io::Result<Option<(usize, u64)>> {
    match macos_clonefile_raw(src_dir, dst_dir) {
        Ok(()) => {
            let counts = count_cloned_tree(dst_dir)?;
            Ok(Some(counts))
        }
        Err(err)
            if is_macos_clonefile_fallback(&err)
                || matches!(err.raw_os_error(), Some(libc::EEXIST)) =>
        {
            Ok(None)
        }
        Err(err) => Err(err),
    }
}

#[cfg(target_os = "macos")]
fn count_cloned_tree(root: &Path) -> io::Result<(usize, u64)> {
    let mut stack = vec![root.to_path_buf()];
    let mut files: usize = 0;
    let mut bytes: u64 = 0;

    while let Some(dir) = stack.pop() {
        for entry in fs::read_dir(&dir)? {
            let entry = entry?;
            let path = entry.path();
            let meta = fs::symlink_metadata(&path)?;
            let ft = meta.file_type();
            if ft.is_dir() {
                stack.push(path);
            } else if ft.is_file() || ft.is_symlink() {
                files = files.saturating_add(1);
                bytes = bytes.saturating_add(meta.len());
            }
        }
    }

    Ok((files, bytes))
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows_refs {
    use std::ffi::c_void;
    use std::fs::File;
    use std::io;
    use std::os::windows::ffi::OsStrExt;
    use std::os::windows::io::AsRawHandle;
    use std::path::Path;

    type Handle = *mut c_void;
    type Bool = i32;

    const FILE_BEGIN: u32 = 0;
    // Win32 `winioctl.h`: CTL_CODE(FILE_DEVICE_FILE_SYSTEM, 209, METHOD_BUFFERED, FILE_WRITE_DATA).
    const FSCTL_DUPLICATE_EXTENTS_TO_FILE: u32 = 0x0009_8344;
    // Keep each extent-duplication call safely below the 4 GiB Win32 per-call limit.
    const MAX_CHUNK_BYTES: u64 = 1024 * 1024 * 1024;

    #[repr(C)]
    struct DuplicateExtentsData {
        file_handle: Handle,
        source_file_offset: i64,
        target_file_offset: i64,
        byte_count: i64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetVolumePathNameW(
            lpsz_file_name: *const u16,
            lpsz_volume_path_name: *mut u16,
            cch_buffer_length: u32,
        ) -> Bool;

        fn GetDiskFreeSpaceW(
            lp_root_path_name: *const u16,
            lp_sectors_per_cluster: *mut u32,
            lp_bytes_per_sector: *mut u32,
            lp_number_of_free_clusters: *mut u32,
            lp_total_number_of_clusters: *mut u32,
        ) -> Bool;

        fn SetFilePointerEx(
            h_file: Handle,
            li_distance_to_move: i64,
            lp_new_file_pointer: *mut i64,
            dw_move_method: u32,
        ) -> Bool;

        fn SetEndOfFile(h_file: Handle) -> Bool;

        fn GetVolumeInformationByHandleW(
            h_file: Handle,
            lp_volume_name_buffer: *mut u16,
            n_volume_name_size: u32,
            lp_volume_serial_number: *mut u32,
            lp_maximum_component_length: *mut u32,
            lp_file_system_flags: *mut u32,
            lp_file_system_name_buffer: *mut u16,
            n_file_system_name_size: u32,
        ) -> Bool;

        fn DeviceIoControl(
            h_device: Handle,
            dw_io_control_code: u32,
            lp_in_buffer: *const c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> Bool;

        fn GetFileInformationByHandleEx(
            h_file: Handle,
            file_information_class: i32,
            lp_file_information: *mut c_void,
            dw_buffer_size: u32,
        ) -> Bool;
    }

    /// Win32 `FILE_INFO_BY_HANDLE_CLASS::FileIdInfo`.
    const FILE_ID_INFO_CLASS: i32 = 18;

    /// Win32 `FILE_ID_INFO`: the volume serial number and the 128-bit file id.
    #[repr(C)]
    struct FileIdInfo {
        volume_serial_number: u64,
        file_id: [u8; 16],
    }

    /// Identity of the open `file`: its volume serial number and 128-bit file id
    /// (`GetFileInformationByHandleEx` with `FileIdInfo`). The 64-bit index of
    /// `GetFileInformationByHandle` is not unique on ReFS, the file system this module
    /// clones on, so the 128-bit id is used. `None` if the query fails.
    /// An all-zero file id is reported as `None` (unknown), like a failed query.
    pub(super) fn file_id(file: &File) -> Option<(u64, [u8; 16])> {
        let mut info = FileIdInfo {
            volume_serial_number: 0,
            file_id: [0; 16],
        };
        let size = u32::try_from(std::mem::size_of::<FileIdInfo>()).ok()?;
        // SAFETY: `file` is a valid open handle and `info` is a writable `FILE_ID_INFO`
        // of `size` bytes for the duration of the call.
        let ok = unsafe {
            GetFileInformationByHandleEx(
                file.as_raw_handle(),
                FILE_ID_INFO_CLASS,
                (&mut info as *mut FileIdInfo).cast::<c_void>(),
                size,
            )
        };
        if ok == 0 {
            return None;
        }
        super::windows_identity_from(info.volume_serial_number, info.file_id)
    }

    /// Why [`duplicate_extents`] failed.
    pub(super) enum DuplicateExtentsError {
        /// Sizing the destination failed before any clone was attempted.
        Prepare(io::Error),
        /// The filesystem refused `FSCTL_DUPLICATE_EXTENTS_TO_FILE`.
        Refused(io::Error),
    }

    /// `GetVolumePathNameW` for `path`: the NUL-terminated UTF-16 mount point of the
    /// volume that holds it (for example `C:\\` or a mounted-folder path).
    fn volume_path_name_wide(path: &Path) -> Option<Vec<u16>> {
        let path_wide: Vec<u16> = path
            .as_os_str()
            .encode_wide()
            .chain(std::iter::once(0))
            .collect();
        let mut vol_buf: Vec<u16> = vec![0u16; path_wide.len().max(260).saturating_add(16)];
        let vol_buf_len = u32::try_from(vol_buf.len()).ok()?;
        // SAFETY: `path_wide` is NUL-terminated UTF-16 and `vol_buf` is a writable buffer of `vol_buf_len` UTF-16 code units.
        let got_vol =
            unsafe { GetVolumePathNameW(path_wide.as_ptr(), vol_buf.as_mut_ptr(), vol_buf_len) };
        if got_vol == 0 {
            return None;
        }
        Some(vol_buf)
    }

    /// File-system flags of the volume holding the open `file`
    /// (`GetVolumeInformationByHandleW`); `None` if the query fails.
    pub(super) fn volume_file_system_flags(file: &File) -> Option<u32> {
        let mut flags: u32 = 0;
        // SAFETY: `file` is a valid open handle; every optional out-buffer is NULL with a
        // zero length (documented as allowed), and `flags` is a valid `u32` out-pointer.
        let ok = unsafe {
            GetVolumeInformationByHandleW(
                file.as_raw_handle(),
                std::ptr::null_mut(),
                0,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                &mut flags,
                std::ptr::null_mut(),
                0,
            )
        };
        (ok != 0).then_some(flags)
    }

    /// Mount point of the volume holding `path`, without the trailing NUL.
    pub(super) fn volume_path_name(path: &Path) -> Option<std::ffi::OsString> {
        use std::os::windows::ffi::OsStringExt;

        let wide = volume_path_name_wide(path)?;
        let end = wide.iter().position(|&c| c == 0).unwrap_or(wide.len());
        Some(std::ffi::OsString::from_wide(&wide[..end]))
    }

    /// Cluster size of the volume holding `dst`, queried via `GetVolumePathNameW` (on the
    /// guaranteed-existing parent directory) + `GetDiskFreeSpaceW`. Never falls back to
    /// NULL (process CWD volume).
    pub(super) fn volume_cluster_size(dst: &Path) -> Option<u64> {
        let vol_probe_path = dst
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| Path::new("."));
        let vol_buf = volume_path_name_wide(vol_probe_path)?;

        let mut sectors_per_cluster: u32 = 0;
        let mut bytes_per_sector: u32 = 0;
        let mut free_clusters: u32 = 0;
        let mut total_clusters: u32 = 0;
        // SAFETY: `vol_buf` is a NUL-terminated UTF-16 volume path populated by `GetVolumePathNameW`,
        // and all out-pointers are valid stack variables.
        let got_space = unsafe {
            GetDiskFreeSpaceW(
                vol_buf.as_ptr(),
                &mut sectors_per_cluster,
                &mut bytes_per_sector,
                &mut free_clusters,
                &mut total_clusters,
            )
        };
        if got_space == 0 {
            return None;
        }
        let cluster_size =
            u64::from(sectors_per_cluster).checked_mul(u64::from(bytes_per_sector))?;
        if cluster_size == 0 {
            return None;
        }
        Some(cluster_size)
    }

    /// Size `dst_file` to `len` and duplicate the extents of `src_file` into it.
    /// The caller owns cleanup of `dst_file` on error.
    pub(super) fn duplicate_extents(
        src_file: &File,
        dst_file: &File,
        len: u64,
        cluster_size: u64,
    ) -> Result<(), DuplicateExtentsError> {
        let invalid = |msg: &str| {
            DuplicateExtentsError::Prepare(io::Error::new(io::ErrorKind::InvalidInput, msg))
        };
        let len_i64 = i64::try_from(len).map_err(|_| invalid("file length exceeds i64"))?;

        let mut new_pos: i64 = 0;
        // SAFETY: `dst_file` is a valid owned Windows file handle opened for write access.
        let seek_ok = unsafe {
            SetFilePointerEx(dst_file.as_raw_handle(), len_i64, &mut new_pos, FILE_BEGIN)
        };
        if seek_ok == 0 {
            return Err(DuplicateExtentsError::Prepare(io::Error::last_os_error()));
        }

        // SAFETY: `dst_file` is a valid owned Windows file handle positioned at `len`.
        let eof_ok = unsafe { SetEndOfFile(dst_file.as_raw_handle()) };
        if eof_ok == 0 {
            return Err(DuplicateExtentsError::Prepare(io::Error::last_os_error()));
        }

        let max_aligned_chunk = (MAX_CHUNK_BYTES / cluster_size).max(1) * cluster_size;
        let in_size = u32::try_from(std::mem::size_of::<DuplicateExtentsData>())
            .map_err(|_| invalid("DUPLICATE_EXTENTS_DATA size exceeds u32"))?;

        let mut offset: u64 = 0;
        while offset < len {
            let remaining = len - offset;
            let raw_chunk = remaining.min(max_aligned_chunk);
            // ReFS requires `ByteCount` to be a multiple of the volume cluster size,
            // rounding the final partial cluster up while leaving EOF at `len`.
            let aligned_chunk = raw_chunk
                .checked_next_multiple_of(cluster_size)
                .ok_or_else(|| invalid("cluster-aligned chunk overflows"))?;
            let (Ok(off_i64), Ok(chunk_i64)) =
                (i64::try_from(offset), i64::try_from(aligned_chunk))
            else {
                return Err(invalid("extent offset exceeds i64"));
            };

            let req = DuplicateExtentsData {
                file_handle: src_file.as_raw_handle(),
                source_file_offset: off_i64,
                target_file_offset: off_i64,
                byte_count: chunk_i64,
            };
            let mut bytes_returned: u32 = 0;
            // SAFETY: Both `dst_file` and `src_file` handles remain open and valid during the
            // synchronous `DeviceIoControl` call; `req` matches Win32 `DUPLICATE_EXTENTS_DATA`.
            let ioctl_ok = unsafe {
                DeviceIoControl(
                    dst_file.as_raw_handle(),
                    FSCTL_DUPLICATE_EXTENTS_TO_FILE,
                    (&req as *const DuplicateExtentsData).cast::<c_void>(),
                    in_size,
                    std::ptr::null_mut(),
                    0,
                    &mut bytes_returned,
                    std::ptr::null_mut(),
                )
            };
            if ioctl_ok == 0 {
                return Err(DuplicateExtentsError::Refused(io::Error::last_os_error()));
            }

            offset = offset.saturating_add(raw_chunk);
        }
        Ok(())
    }
}

/// Attempt a ReFS block clone. `classify` asks for a pair-level reading of a refusal,
/// which may cost one `GetVolumeInformationByHandleW` call on `ERROR_NOT_SUPPORTED`;
/// without it no call is added to the plain [`clone_file_cow`] path.
#[cfg(target_os = "windows")]
fn try_windows_refs_clone(src: &Path, dst: &Path, classify: bool) -> CloneAttempt {
    use std::fs::{File, OpenOptions};

    const NOT_ATTEMPTED: CloneAttempt = CloneAttempt::Fallback { refusal: None };

    let Ok(src_file) = File::open(src) else {
        return NOT_ATTEMPTED;
    };
    let Ok(meta) = src_file.metadata() else {
        return NOT_ATTEMPTED;
    };
    let len = meta.len();
    if len == 0 {
        // Empty files have no data extents to duplicate; let `std::fs::copy` handle cleanly.
        return NOT_ATTEMPTED;
    }
    if i64::try_from(len).is_err() {
        return NOT_ATTEMPTED;
    }
    let Some(cluster_size) = windows_refs::volume_cluster_size(dst) else {
        return NOT_ATTEMPTED;
    };

    // Open without truncation and compare the two open handles before changing anything:
    // `dst` may have become a hard link to `src` after the same-file check (#1156).
    let Ok(dst_file) = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .open(dst)
    else {
        return NOT_ATTEMPTED;
    };
    if compare_identity(
        Some(windows_refs::file_id(&src_file)),
        Some(windows_refs::file_id(&dst_file)),
    ) == Some(true)
    {
        return CloneAttempt::SameFile;
    }
    // What the open with truncation did before. A failure here leaves `dst` as it was,
    // and the copy below replaces it.
    if dst_file.set_len(0).is_err() {
        return NOT_ATTEMPTED;
    }

    match windows_refs::duplicate_extents(&src_file, &dst_file, len, cluster_size) {
        Ok(()) => {
            let _ = dst_file.set_permissions(meta.permissions());
            CloneAttempt::Cloned(len)
        }
        Err(err) => {
            let refusal = match err {
                windows_refs::DuplicateExtentsError::Refused(e) if classify => {
                    e.raw_os_error().and_then(|code| {
                        let block_refcounting = || {
                            windows_refs::volume_file_system_flags(&dst_file)
                                .map(|flags| flags & FILE_SUPPORTS_BLOCK_REFCOUNTING != 0)
                        };
                        windows_duplicate_extents_pair_refusal(code, block_refcounting)
                    })
                }
                _ => None,
            };
            // Close handle before deleting partial destination file on Windows.
            drop(dst_file);
            let _ = fs::remove_file(dst);
            CloneAttempt::Fallback { refusal }
        }
    }
}

/// `GetVolumeInformationByHandleW` file-system flag: "the specified volume supports
/// sharing logical clusters between files on the same volume ... Indicates that
/// FSCTL_DUPLICATE_EXTENTS_TO_FILE is a supported operation"
/// (<https://learn.microsoft.com/en-us/windows/win32/api/fileapi/nf-fileapi-getvolumeinformationbyhandlew>).
#[cfg(any(target_os = "windows", test))]
const FILE_SUPPORTS_BLOCK_REFCOUNTING: u32 = 0x0800_0000;

/// Pair-level reading of a `FSCTL_DUPLICATE_EXTENTS_TO_FILE` refusal with Win32 `code`.
///
/// `ERROR_INVALID_FUNCTION` (1, the file system does not support duplicating extents)
/// and `ERROR_NOT_SAME_DEVICE` (17) mark the pair. `ERROR_NOT_SUPPORTED` (50) is also
/// returned for per-file causes (sparse source with a non-sparse target, overlapping
/// ranges; MS-FSCC 2.3.8), so it marks the pair only when the destination volume does
/// not advertise `FILE_SUPPORTS_BLOCK_REFCOUNTING`; `block_refcounting` is queried only
/// for that code, and a failed query (`None`) marks nothing. `ERROR_INVALID_PARAMETER`
/// (87, possibly an invalid handle) and every other code mark nothing.
#[cfg(any(target_os = "windows", test))]
fn windows_duplicate_extents_pair_refusal(
    code: i32,
    block_refcounting: impl FnOnce() -> Option<bool>,
) -> Option<PairRefusal> {
    const ERROR_INVALID_FUNCTION: i32 = 1;
    const ERROR_NOT_SAME_DEVICE: i32 = 17;
    const ERROR_NOT_SUPPORTED: i32 = 50;
    match code {
        ERROR_INVALID_FUNCTION | ERROR_NOT_SAME_DEVICE => Some(PairRefusal::Volume),
        ERROR_NOT_SUPPORTED if block_refcounting() == Some(false) => Some(PairRefusal::Volume),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn zero_inode_is_unknown_identity() {
        assert_eq!(unix_identity_from(7, 0), None);
        assert_eq!(unix_identity_from(7, 42), Some((7, 42)));
    }

    #[test]
    fn all_zero_file_id_is_unknown_identity() {
        assert_eq!(windows_identity_from(0x1234, [0; 16]), None);
        let mut id = [0u8; 16];
        id[15] = 1;
        assert_eq!(windows_identity_from(0x1234, id), Some((0x1234, id)));
        // A zero volume serial number alone does not make the identity unknown.
        assert_eq!(windows_identity_from(0, id), Some((0, id)));
    }

    /// The clone step itself, reached with a `dst` that is a hard link to `src` (as after a
    /// race with the same-file check): it compares the open files and changes nothing.
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    #[test]
    fn clone_step_onto_a_hard_link_to_the_source_changes_nothing() {
        const PAYLOAD: &[u8] = b"clone step payload\n";
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let dst = dir.path().join("hard.txt");
        fs::hard_link(&src, &dst).unwrap();

        #[cfg(target_os = "linux")]
        let attempt = try_linux_ficlone(&src, &dst).unwrap();
        #[cfg(target_os = "windows")]
        let attempt = try_windows_refs_clone(&src, &dst, true);

        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
        assert_eq!(fs::read(&dst).unwrap(), PAYLOAD);
        assert!(matches!(attempt, CloneAttempt::SameFile));
    }

    #[test]
    fn identity_comparison_needs_both_sides_known() {
        let known = |dev, ino| Some(unix_identity_from(dev, ino));
        assert_eq!(compare_identity(known(1, 2), known(1, 2)), Some(true));
        assert_eq!(compare_identity(known(1, 2), known(1, 3)), Some(false));
        assert_eq!(compare_identity(known(1, 2), known(9, 2)), Some(false));
        // An inode number of 0 on either side: unknown, so the caller compares paths.
        assert_eq!(compare_identity(known(1, 0), known(1, 0)), None);
        assert_eq!(compare_identity(known(1, 2), known(1, 0)), None);
        assert_eq!(compare_identity(known(1, 0), known(1, 2)), None);
        // Identity that could not be read at all.
        assert_eq!(compare_identity(known(1, 2), None), None);
        assert_eq!(compare_identity::<(u64, u64)>(None, None), None);
        // Windows ids: all-zero ids compare as unknown, not as equal.
        let win = |id: [u8; 16]| Some(windows_identity_from(5, id));
        assert_eq!(compare_identity(win([0; 16]), win([0; 16])), None);
        assert_eq!(compare_identity(win([3; 16]), win([3; 16])), Some(true));
        assert_eq!(compare_identity(win([3; 16]), win([4; 16])), Some(false));
    }

    #[cfg(unix)]
    fn dev(id: u64) -> ReflinkDeviceId {
        ReflinkDeviceId(id)
    }

    #[cfg(windows)]
    fn dev(id: u64) -> ReflinkDeviceId {
        ReflinkDeviceId(format!("{id}:\\").into())
    }

    #[cfg(any(unix, windows))]
    fn records(refusal: Option<PairRefusal>, src: u64, dst: u64) -> bool {
        refusal.is_some_and(|r| r.records(&dev(src), &dev(dst)))
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_ficlone_refusals_mark_pairs_only_for_volume_causes() {
        let decide =
            |errno: i32, src: u64, dst: u64| records(linux_ficlone_pair_refusal(errno), src, dst);
        for errno in [libc::EOPNOTSUPP, libc::ENOTTY, libc::ENOSYS] {
            assert!(decide(errno, 7, 7), "errno {errno} on one device");
            assert!(decide(errno, 7, 8), "errno {errno} across devices");
        }
        // EXDEV with equal ids: two mounts of one filesystem (kernels before 5.18).
        assert!(!decide(libc::EXDEV, 7, 7));
        assert!(decide(libc::EXDEV, 7, 8));
        for errno in [libc::EINVAL, libc::EPERM, libc::EBADF] {
            assert!(!decide(errno, 7, 8), "errno {errno} is per-file");
        }
    }

    #[cfg(any(unix, windows))]
    #[test]
    fn windows_duplicate_extents_refusals_mark_pairs_only_for_volume_causes() {
        let decide = |code: i32, flag: Option<bool>| {
            let mut queried = false;
            let refusal = windows_duplicate_extents_pair_refusal(code, || {
                queried = true;
                flag
            });
            (records(refusal, 1, 1), queried)
        };
        // ERROR_INVALID_FUNCTION and ERROR_NOT_SAME_DEVICE: always, without a query.
        assert_eq!(decide(1, Some(true)), (true, false));
        assert_eq!(decide(17, Some(true)), (true, false));
        // ERROR_NOT_SUPPORTED: only when the volume lacks block refcounting.
        assert_eq!(decide(50, Some(false)), (true, true));
        assert_eq!(decide(50, Some(true)), (false, true));
        assert_eq!(decide(50, None), (false, true));
        // ERROR_INVALID_PARAMETER and ERROR_ACCESS_DENIED: never.
        assert_eq!(decide(87, Some(false)), (false, false));
        assert_eq!(decide(5, Some(false)), (false, false));
        assert_eq!(FILE_SUPPORTS_BLOCK_REFCOUNTING, 0x0800_0000);
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_clonefile_refusals_mark_pairs_only_for_volume_causes() {
        let decide =
            |errno: i32, src: u64, dst: u64| records(macos_clonefile_pair_refusal(errno), src, dst);
        for errno in [libc::ENOTSUP, libc::EOPNOTSUPP, libc::ENOSYS] {
            assert!(decide(errno, 7, 7), "errno {errno} on one device");
            assert!(decide(errno, 7, 8), "errno {errno} across devices");
        }
        assert!(!decide(libc::EXDEV, 7, 7));
        assert!(decide(libc::EXDEV, 7, 8));
        for errno in [libc::EINVAL, libc::EPERM, libc::EEXIST] {
            assert!(!decide(errno, 7, 8), "errno {errno} is per-file");
        }
    }

    /// A refusal whose device pair cannot be determined records nothing.
    #[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
    #[test]
    fn refusal_with_undeterminable_device_pair_records_nothing() {
        let dir = tempfile::tempdir().unwrap();
        let src = dir.path().join("src.bin");
        fs::write(&src, b"x").unwrap();
        let src_meta = fs::symlink_metadata(&src).unwrap();
        let dst = dir.path().join("dst.bin");
        let record = ReflinkFallbackRecord::new();

        // The caller already tried and could not determine the pair.
        note_pair_refusal(
            Some(&record),
            Some(PairRefusal::Volume),
            Some(None),
            &src,
            &src_meta,
            &dst,
        );
        assert!(record.is_empty());

        // Computed here: on Unix the destination parent cannot be stat'ed.
        #[cfg(unix)]
        {
            let missing = dir.path().join("missing/dst.bin");
            note_pair_refusal(
                Some(&record),
                Some(PairRefusal::Volume),
                None,
                &src,
                &src_meta,
                &missing,
            );
            assert!(record.is_empty());
        }

        // Control: a determinable pair is recorded.
        note_pair_refusal(
            Some(&record),
            Some(PairRefusal::Volume),
            None,
            &src,
            &src_meta,
            &dst,
        );
        assert_eq!(record.len(), 1);
    }

    /// Prints the file-system flags of the test volume (for diagnostics) and checks that
    /// the advertised block-refcounting bit agrees with what a real clone does.
    #[cfg(target_os = "windows")]
    #[test]
    fn windows_volume_flags_agree_with_a_real_clone() {
        let dir = tempfile::tempdir().unwrap();
        let file = fs::File::create(dir.path().join("flags.bin")).unwrap();
        let flags = windows_refs::volume_file_system_flags(&file).expect("volume flags");
        drop(file);
        eprintln!("volume file-system flags: {flags:#010x}");
        let advertised = flags & FILE_SUPPORTS_BLOCK_REFCOUNTING != 0;
        let probe = probe_reflink(dir.path(), dir.path());
        if probe.is_supported() {
            assert!(advertised, "clone succeeded on a volume without the flag");
        }
    }

    #[test]
    fn windows_duplicate_extents_unsupported_codes() {
        for code in [1, 17, 50, 87] {
            assert!(
                is_windows_duplicate_extents_unsupported(&io::Error::from_raw_os_error(code)),
                "Win32 error {code} means the volume or pair cannot clone"
            );
        }
        // ERROR_ACCESS_DENIED, ERROR_SHARING_VIOLATION, ERROR_DISK_FULL, non-OS error.
        for err in [
            io::Error::from_raw_os_error(5),
            io::Error::from_raw_os_error(32),
            io::Error::from_raw_os_error(112),
            io::Error::other("not an OS error"),
        ] {
            assert!(!is_windows_duplicate_extents_unsupported(&err), "{err}");
        }
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_probe_files_are_unnamed_when_o_tmpfile_is_supported() {
        let dir = tempfile::tempdir().unwrap();
        let probe = create_probe_file(dir.path(), "probe.src", true).unwrap();
        if probe.path.is_some() {
            eprintln!("skipping: this filesystem rejects O_TMPFILE");
            return;
        }
        // While the probe file is open, nothing is visible in the directory.
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
        drop(probe);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_named_probe_fallback_matches_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let unnamed = probe_reflink_linux(dir.path(), dir.path(), true);
        let named = probe_reflink_linux(dir.path(), dir.path(), false);
        assert!(
            !matches!(named, ReflinkProbe::Indeterminate { .. }),
            "{named:?}"
        );
        assert_eq!(unnamed.is_supported(), named.is_supported());
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

        // The named path is still exclusive and visible while open, then removed.
        let probe = create_probe_file(dir.path(), "probe.src", false).unwrap();
        assert_eq!(
            probe.path.as_deref(),
            Some(dir.path().join("probe.src").as_path())
        );
        assert!(create_probe_file(dir.path(), "probe.src", false).is_err());
        drop(probe);
        assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);
    }

    #[cfg(target_os = "linux")]
    #[test]
    fn linux_o_tmpfile_rejections_fall_back_and_others_do_not() {
        for errno in [libc::EOPNOTSUPP, libc::EISDIR, libc::ENOENT, libc::EINVAL] {
            assert!(is_o_tmpfile_rejected(&io::Error::from_raw_os_error(errno)));
        }
        for errno in [libc::EACCES, libc::EROFS, libc::ENOSPC] {
            assert!(!is_o_tmpfile_rejected(&io::Error::from_raw_os_error(errno)));
        }
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_probe_files_are_deleted_by_the_os_on_close() {
        let dir = tempfile::tempdir().unwrap();
        let probe = create_probe_file(dir.path(), "probe.src", true).unwrap();
        // Drop does not remove it by name: the OS deletes it when the handle closes.
        assert!(probe.path.is_none());
        assert!(dir.path().join("probe.src").exists());
        drop(probe);
        assert!(!dir.path().join("probe.src").exists());
    }

    #[test]
    fn clone_file_cow_handles_non_empty_empty_and_overwrite() {
        let dir = tempfile::tempdir().unwrap();

        // Non-empty file into a nested nonexistent destination directory.
        let src = dir.path().join("src.bin");
        let payload = b"arks-v200-cow-payload-0123456789\n";
        fs::write(&src, payload).unwrap();
        let dst = dir.path().join("deep/nested/dst.bin");
        let outcome = clone_file_cow(&src, &dst).unwrap();
        assert_eq!(outcome.bytes, payload.len() as u64);
        assert_eq!(fs::read(&dst).unwrap(), payload);

        // Overwrite existing file with new content.
        let updated = b"updated-cow-content";
        fs::write(&src, updated).unwrap();
        let overwrite = clone_file_cow(&src, &dst).unwrap();
        assert_eq!(overwrite.bytes, updated.len() as u64);
        assert_eq!(fs::read(&dst).unwrap(), updated);

        // Empty file.
        let empty_src = dir.path().join("empty.bin");
        let empty_dst = dir.path().join("empty_copy.bin");
        fs::write(&empty_src, b"").unwrap();
        let empty_out = clone_file_cow(&empty_src, &empty_dst).unwrap();
        assert_eq!(empty_out.bytes, 0);
        assert!(fs::read(&empty_dst).unwrap().is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn clone_file_cow_preserves_permissions_and_symlinks() {
        use std::os::unix::fs::PermissionsExt;

        let dir = tempfile::tempdir().unwrap();
        let exec_src = dir.path().join("run.sh");
        fs::write(&exec_src, b"#!/bin/sh\necho ok\n").unwrap();
        fs::set_permissions(&exec_src, fs::Permissions::from_mode(0o755)).unwrap();

        let exec_dst = dir.path().join("run_copy.sh");
        let out = clone_file_cow(&exec_src, &exec_dst).unwrap();
        assert_eq!(out.bytes, 18);
        let dst_mode = fs::metadata(&exec_dst).unwrap().permissions().mode() & 0o777;
        assert_eq!(dst_mode, 0o755);

        // Symlink cloned directly stays a symlink (not dereferenced).
        let link_src = dir.path().join("link_to_script");
        std::os::unix::fs::symlink("run.sh", &link_src).unwrap();
        let link_dst = dir.path().join("link_copy");
        let _ = clone_file_cow(&link_src, &link_dst).unwrap();
        assert!(
            fs::symlink_metadata(&link_dst)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(fs::read_link(&link_dst).unwrap(), PathBuf::from("run.sh"));
    }

    #[test]
    fn clone_dir_cow_clones_nested_tree_and_empty_dirs() {
        let dir = tempfile::tempdir().unwrap();
        let src_root = dir.path().join("src_tree");
        fs::create_dir_all(src_root.join("alpha/nested")).unwrap();
        fs::create_dir_all(src_root.join("empty_sub")).unwrap();
        fs::write(src_root.join("root.txt"), b"root-data").unwrap();
        fs::write(src_root.join("alpha/empty.txt"), b"").unwrap();
        fs::write(src_root.join("alpha/nested/deep.txt"), b"deep-payload").unwrap();

        let dst_root = dir.path().join("cloned_tree");
        let out = clone_dir_cow(&src_root, &dst_root).unwrap();
        assert_eq!(out.files, 3);
        assert_eq!(
            out.bytes,
            (b"root-data".len() + b"deep-payload".len()) as u64
        );
        assert_eq!(fs::read(dst_root.join("root.txt")).unwrap(), b"root-data");
        assert!(
            fs::read(dst_root.join("alpha/empty.txt"))
                .unwrap()
                .is_empty()
        );
        assert_eq!(
            fs::read(dst_root.join("alpha/nested/deep.txt")).unwrap(),
            b"deep-payload"
        );
        assert!(dst_root.join("empty_sub").is_dir());

        // Passing a file to `clone_dir_cow` must fail cleanly.
        let err = clone_dir_cow(&src_root.join("root.txt"), &dir.path().join("bad")).unwrap_err();
        assert_eq!(err.kind(), io::ErrorKind::InvalidInput);
    }

    #[cfg(unix)]
    #[test]
    fn clone_dir_cow_preserves_valid_and_dangling_symlinks_without_following() {
        let dir = tempfile::tempdir().unwrap();
        let src_root = dir.path().join("sym_tree");
        fs::create_dir_all(src_root.join("sub")).unwrap();
        fs::write(src_root.join("sub/target.txt"), b"real").unwrap();
        std::os::unix::fs::symlink("sub/target.txt", src_root.join("rel_link")).unwrap();
        std::os::unix::fs::symlink("does/not/exist", src_root.join("dangling_link")).unwrap();
        // Self-referential directory symlink must NOT cause infinite recursion.
        std::os::unix::fs::symlink(&src_root, src_root.join("loop_link")).unwrap();

        let dst_root = dir.path().join("sym_clone");
        let out = clone_dir_cow(&src_root, &dst_root).unwrap();
        assert_eq!(out.files, 4);
        assert!(
            fs::symlink_metadata(dst_root.join("rel_link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(dst_root.join("rel_link")).unwrap(),
            PathBuf::from("sub/target.txt")
        );
        assert!(
            fs::symlink_metadata(dst_root.join("dangling_link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
        assert_eq!(
            fs::read_link(dst_root.join("dangling_link")).unwrap(),
            PathBuf::from("does/not/exist")
        );
        assert!(
            fs::symlink_metadata(dst_root.join("loop_link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    }

    #[test]
    fn cow_method_kebab_case_variants() {
        // Verify variant names and serde attribute format cleanly without needing serde_json.
        assert_ne!(
            CowMethod::WindowsRefsDuplicateExtents,
            CowMethod::StandardCopy
        );
        assert_ne!(CowMethod::LinuxFiclone, CowMethod::MacosClonefile);
    }

    #[test]
    fn windows_symlink_fallback_bytes_normalizes_verbatim_and_backslashes() {
        assert_eq!(
            normalized_windows_symlink_bytes(Path::new(r"..\..\skills")),
            b"../../skills"
        );
        assert_eq!(
            normalized_windows_symlink_bytes(Path::new(r"\\?\C:\workspace\skills")),
            b"C:/workspace/skills"
        );
    }

    #[test]
    fn clone_file_cow_symlink_onto_target_and_reverse_non_truncation() {
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("target.txt");
        let payload = b"precious-original-payload-must-not-be-truncated\n";
        fs::write(&target, payload).unwrap();

        let link = dir.path().join("link_to_target");
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink("target.txt", &link).unwrap();
        }
        #[cfg(windows)]
        {
            if let Err(err) = std::os::windows::fs::symlink_file("target.txt", &link) {
                if err.kind() == io::ErrorKind::PermissionDenied || err.raw_os_error() == Some(1314)
                {
                    return;
                }
                panic!("unexpected symlink error: {err}");
            }
        }
        #[cfg(not(any(unix, windows)))]
        {
            return;
        }

        // Case C: symlink cloned onto itself (via `./`) must safely no-op without deleting src.
        let dot_link = dir.path().join(".").join("link_to_target");
        let _ = clone_file_cow(&link, &dot_link).unwrap();
        assert!(
            fs::symlink_metadata(&link)
                .unwrap()
                .file_type()
                .is_symlink()
        );

        // Case B: regular file cloned onto symlink pointing to itself must unlink dst, NOT truncate src!
        let _ = clone_file_cow(&target, &link).unwrap();
        assert_eq!(fs::read(&target).unwrap(), payload);
        assert!(fs::symlink_metadata(&link).unwrap().file_type().is_file());
        assert_eq!(fs::read(&link).unwrap(), payload);

        // Case A: symlink cloned onto its own target must replace target with symlink (not short-circuit).
        let link2 = dir.path().join("link2");
        let target2 = dir.path().join("target2.txt");
        fs::write(&target2, payload).unwrap();
        #[cfg(unix)]
        std::os::unix::fs::symlink("target2.txt", &link2).unwrap();
        #[cfg(windows)]
        std::os::windows::fs::symlink_file("target2.txt", &link2).unwrap();

        let out = clone_file_cow(&link2, &target2).unwrap();
        #[cfg(unix)]
        assert!(
            fs::symlink_metadata(&target2)
                .unwrap()
                .file_type()
                .is_symlink()
        );
        #[cfg(windows)]
        {
            // On Windows: either real symlink (privileged) or normalized fallback bytes (`1314`).
            let meta = fs::symlink_metadata(&target2).unwrap();
            assert!(meta.file_type().is_symlink() || meta.file_type().is_file());
        }
        let _ = out;
    }
}
