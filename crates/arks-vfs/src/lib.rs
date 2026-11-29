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
    FUSE_GETATTR, FUSE_INIT, FUSE_LOOKUP, FUSE_OPEN, FUSE_READ, FUSE_READDIR, FUSE_WRITE,
    FuseInHeader, FuseOutHeader, dev_fuse_available, dispatch_fuse_frame,
};
pub use projection::{VfsEntry, VfsNodeAttr, VfsNodeKind, VirtualTreeFs};
pub use watcher::{DirtyDirWatcher, WatchBackend};

use serde::{Deserialize, Serialize};

/// Platform VFS backend probe summary.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformVfsCapabilities {
    pub os: String,
    pub primary_backend: String,
    pub kernel_mount_ready: bool,
    pub cow_reflink_supported: bool,
    pub fs_watcher_backend: String,
}

/// Probe current host OS capabilities for Tier 1B CoW, Tier 2 VFS, and Tier 3 FS-Watcher.
pub fn probe_platform_vfs_capabilities() -> PlatformVfsCapabilities {
    #[cfg(target_os = "linux")]
    let (primary_backend, kernel_mount_ready, cow_supported, watcher) = (
        "linux-fuse3-abi-v7".to_string(),
        dev_fuse_available(),
        true,
        "inotify".to_string(),
    );
    #[cfg(target_os = "macos")]
    let (primary_backend, kernel_mount_ready, cow_supported, watcher) = (
        "macos-fileprovider-or-fuse-t".to_string(),
        std::path::Path::new("/dev/macfuse0").exists(),
        true,
        "fsevents-poll".to_string(),
    );
    #[cfg(target_os = "windows")]
    let (primary_backend, kernel_mount_ready, cow_supported, watcher) = (
        "windows-projfs".to_string(),
        false,
        true,
        "dir-mtime-poll".to_string(),
    );
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let (primary_backend, kernel_mount_ready, cow_supported, watcher) = (
        "virtual-projection-only".to_string(),
        false,
        false,
        "dir-mtime-poll".to_string(),
    );

    PlatformVfsCapabilities {
        os: std::env::consts::OS.to_string(),
        primary_backend,
        kernel_mount_ready,
        cow_reflink_supported: cow_supported,
        fs_watcher_backend: watcher,
    }
}
