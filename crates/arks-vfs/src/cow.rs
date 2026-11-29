//! Clean-room OS-native Copy-on-Write block-cloning (`FICLONE` Linux, `clonefile` macOS)
//! with safe atomic copy fallback on filesystems without reflink support.

use serde::{Deserialize, Serialize};
use std::fs;
use std::path::Path;

/// Mechanism actually used to clone a file.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum CowMethod {
    LinuxFiclone,
    MacosClonefile,
    StandardCopy,
}

/// Result of `clone_file_cow`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CowOutcome {
    pub method: CowMethod,
    pub bytes: u64,
}

/// Clone `src` to `dst` using OS-native zero-copy block reflink when supported by the
/// underlying filesystem (Btrfs/XFS on Linux via `FICLONE`, APFS on macOS via `clonefile`),
/// falling back cleanly to `std::fs::copy` on ext4/tmpfs/overlayfs/NTFS.
pub fn clone_file_cow(src: &Path, dst: &Path) -> std::io::Result<CowOutcome> {
    if let Some(parent) = dst.parent() {
        fs::create_dir_all(parent)?;
    }

    #[cfg(target_os = "linux")]
    {
        if let Ok(bytes) = try_linux_ficlone(src, dst) {
            return Ok(CowOutcome {
                method: CowMethod::LinuxFiclone,
                bytes,
            });
        }
    }

    #[cfg(target_os = "macos")]
    {
        if let Ok(bytes) = try_macos_clonefile(src, dst) {
            return Ok(CowOutcome {
                method: CowMethod::MacosClonefile,
                bytes,
            });
        }
    }

    let bytes = fs::copy(src, dst)?;
    Ok(CowOutcome {
        method: CowMethod::StandardCopy,
        bytes,
    })
}

#[cfg(target_os = "linux")]
#[allow(unsafe_code)]
fn try_linux_ficlone(src: &Path, dst: &Path) -> std::io::Result<u64> {
    use std::fs::File;
    use std::os::unix::io::AsRawFd;

    // Public Linux kernel uapi/linux/fs.h constant: `_IOW(0x94, 9, int)`.
    const FICLONE: libc::c_ulong = 0x4004_9409;

    let src_file = File::open(src)?;
    let dst_file = File::create(dst)?;
    let len = src_file.metadata()?.len();

    // SAFETY: `src_file` and `dst_file` are valid open file descriptors owned by this function.
    // On filesystems without reflink support (e.g. ext4/tmpfs/overlayfs), the kernel safely
    // returns -1 with EOPNOTSUPP/EXDEV/EINVAL, causing fallback to `std::fs::copy`.
    let rc = unsafe { libc::ioctl(dst_file.as_raw_fd(), FICLONE as _, src_file.as_raw_fd()) };
    if rc == 0 {
        let _ = dst_file.set_permissions(src_file.metadata()?.permissions());
        Ok(len)
    } else {
        drop(dst_file);
        let _ = fs::remove_file(dst);
        Err(std::io::Error::last_os_error())
    }
}

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
fn try_macos_clonefile(src: &Path, dst: &Path) -> std::io::Result<u64> {
    use std::ffi::CString;
    use std::os::unix::ffi::OsStrExt;

    unsafe extern "C" {
        fn clonefile(src: *const libc::c_char, dst: *const libc::c_char, flags: u32)
        -> libc::c_int;
    }

    let _ = fs::remove_file(dst);
    let c_src = CString::new(src.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in src path"))?;
    let c_dst = CString::new(dst.as_os_str().as_bytes())
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::InvalidInput, "NUL in dst path"))?;

    // SAFETY: `c_src` and `c_dst` are valid NUL-terminated C strings.
    let rc = unsafe { clonefile(c_src.as_ptr(), c_dst.as_ptr(), 0) };
    if rc == 0 {
        Ok(fs::metadata(dst)?.len())
    } else {
        Err(std::io::Error::last_os_error())
    }
}
