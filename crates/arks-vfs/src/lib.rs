//! `arks-vfs` — Ring 6 Clean-Room Pure-Rust VFS Projection, OS CoW Reflink Helper,
//! and Cross-Platform FS-Watcher (`arks v2.0`, optional `--features vfs` per OD-3).
//!
//! Zero GPL/LGPL/AGPL dependencies; zero C `libfuse` linkage; zero external VCS code.
//! License: `Apache-2.0 OR MIT`.

#![deny(unsafe_code)]

pub mod cow;
pub mod error;
pub mod fuse_proto;
pub mod projection;
pub mod watcher;

pub use cow::{CowMethod, CowOutcome, clone_file_cow};
pub use error::VfsError;
pub use fuse_proto::{
    FATTR_MODE, FATTR_SIZE, FUSE_CREATE, FUSE_EACCES, FUSE_EEXIST, FUSE_EINVAL, FUSE_EIO,
    FUSE_EISDIR, FUSE_ENOENT, FUSE_ENOSYS, FUSE_ENOTDIR, FUSE_ENOTEMPTY, FUSE_FLUSH, FUSE_FORGET,
    FUSE_GETATTR, FUSE_INIT, FUSE_KERNEL_MINOR_VERSION, FUSE_KERNEL_VERSION, FUSE_LOOKUP,
    FUSE_MKDIR, FUSE_OPEN, FUSE_READ, FUSE_READDIR, FUSE_READLINK, FUSE_RELEASE, FUSE_RENAME,
    FUSE_RMDIR, FUSE_SETATTR, FUSE_STATFS, FUSE_SYMLINK, FUSE_UNLINK, FUSE_WRITE, FuseInHeader,
    FuseOutHeader, dev_fuse_available, dispatch_fuse_frame, serve_dev_fuse_fd, serve_fuse_stream,
};
pub use projection::{ROOT_INODE, VfsEntry, VfsNodeAttr, VfsNodeKind, VfsStatFs, VirtualTreeFs};
pub use watcher::{
    DirtyDirWatcher, INOTIFY_IN_CREATE, INOTIFY_IN_DELETE, INOTIFY_IN_DELETE_SELF,
    INOTIFY_IN_IGNORED, INOTIFY_IN_ISDIR, INOTIFY_IN_MOVE_SELF, INOTIFY_IN_MOVED_FROM,
    INOTIFY_IN_MOVED_TO, INOTIFY_IN_Q_OVERFLOW, WatchBackend, WatcherDrainResult,
    encode_raw_inotify_event,
};

use serde::{Deserialize, Serialize};

/// Platform VFS backend probe summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformVfsCapabilities {
    pub os: String,
    pub primary_backend: String,
    pub kernel_mount_ready: bool,
    pub host_mount_status: String,
    pub cow_reflink_supported: bool,
    pub fs_watcher_backend: String,
}

/// Probe current host OS capabilities for Tier 1B CoW, Tier 2 VFS, and Tier 3 FS-Watcher.
pub fn probe_platform_vfs_capabilities() -> PlatformVfsCapabilities {
    #[cfg(target_os = "linux")]
    let (primary_backend, kernel_mount_ready, host_mount_status, cow_supported, watcher) = {
        let ready = dev_fuse_available();
        let status = if ready {
            "ready: /dev/fuse accessible".to_string()
        } else {
            "host-gated: /dev/fuse unavailable or unprivileged".to_string()
        };
        (
            "linux-fuse3-abi-v7".to_string(),
            ready,
            status,
            true,
            "inotify-dynamic".to_string(),
        )
    };
    #[cfg(target_os = "macos")]
    let (primary_backend, kernel_mount_ready, host_mount_status, cow_supported, watcher) = {
        let has_macfuse = std::path::Path::new("/dev/macfuse0").exists();
        let status = if has_macfuse {
            "host-gated: macfuse device detected, but macOS kernel mount loop is not yet implemented; virtual projection active"
                .to_string()
        } else {
            "host-gated: kernel mount unavailable; virtual projection active".to_string()
        };
        (
            "macos-fileprovider-or-fuse-t".to_string(),
            false,
            status,
            true,
            "dir-fingerprint-poll".to_string(),
        )
    };
    #[cfg(target_os = "windows")]
    let (primary_backend, kernel_mount_ready, host_mount_status, cow_supported, watcher) = (
        "windows-projfs".to_string(),
        false,
        "host-gated: Windows ProjFS kernel mount not yet enabled; virtual projection active"
            .to_string(),
        true,
        "dir-fingerprint-poll".to_string(),
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let (primary_backend, kernel_mount_ready, host_mount_status, cow_supported, watcher) = (
        "virtual-projection-only".to_string(),
        false,
        "unsupported: virtual projection only".to_string(),
        false,
        "dir-fingerprint-poll".to_string(),
    );

    PlatformVfsCapabilities {
        os: std::env::consts::OS.to_string(),
        primary_backend,
        kernel_mount_ready,
        host_mount_status,
        cow_reflink_supported: cow_supported,
        fs_watcher_backend: watcher,
    }
}

/// Alias for [`probe_platform_vfs_capabilities`] documenting honest host-gated VFS readiness.
pub fn probe_host_vfs() -> PlatformVfsCapabilities {
    probe_platform_vfs_capabilities()
}
