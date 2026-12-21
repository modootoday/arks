//! `arks-vfs` — Ring 6 Clean-Room Pure-Rust VFS Projection, Default-Build OS CoW Reflink
//! Helper, Native Cross-OS Watchers, and `fsmonitor--daemon` IPC (`arks v2.0`).
//!
//! Tier 1B CoW reflink (`cow`), native OS watchers (`watcher`, `watcher_fanotify`,
//! `watcher_macos`, `watcher_windows`), and cross-OS `fsmonitor--daemon` IPC (`fsmonitor`)
//! compile by default with zero heavy dependencies. Tier 2 OS-API VFS engines (`projection`,
//! `fuse_proto`, `nfs_v3`, `fskit`, `projfs`) remain gated behind `--features vfs` (enabled by
//! default when building `arks-vfs` directly).
//!
//! Zero GPL/LGPL/AGPL dependencies; zero C `libfuse` linkage; zero external VCS code.
//! License: `Apache-2.0 OR MIT`.

#![deny(unsafe_code)]

pub mod cow;
pub mod error;
pub mod fsmonitor;
pub mod watcher;
pub mod watcher_fanotify;
pub mod watcher_macos;
pub mod watcher_windows;

#[cfg(feature = "vfs")]
pub mod fskit;
#[cfg(feature = "vfs")]
pub mod fuse_proto;
#[cfg(feature = "vfs")]
pub mod nfs_v3;
#[cfg(feature = "vfs")]
pub mod projection;
#[cfg(feature = "vfs")]
pub mod projfs;

pub use cow::{
    CowDirOutcome, CowMethod, CowOutcome, ReflinkDeviceId, ReflinkFallbackRecord, ReflinkProbe,
    clone_dir_cow, clone_file_cow, clone_file_cow_recorded, probe_reflink, reflink_device_pair,
};
pub use error::VfsError;
pub use fsmonitor::{
    DEFAULT_JOURNAL_CAPACITY, DEFAULT_POLL_INTERVAL_MS, DetachedDaemonProcess,
    FSMONITOR_TOKEN_PREFIX, FsMonitorDaemonConfig, FsMonitorEndpoint, FsMonitorRequest,
    FsMonitorResponse, FsMonitorState, FsMonitorStatus, PKT_FLUSH, decode_pkt_lines,
    decode_request, decode_response, decode_response_payload, encode_pkt_line, encode_request,
    encode_response, encode_response_payload, ipc_endpoint_for_repo, probe_fsmonitor_status,
    query_fsmonitor_daemon, run_fsmonitor_daemon, spawn_detached_fsmonitor_daemon, state_file_path,
    stop_fsmonitor_daemon,
};
pub use watcher::{
    DirtyDirWatcher, INOTIFY_IN_CREATE, INOTIFY_IN_DELETE, INOTIFY_IN_DELETE_SELF,
    INOTIFY_IN_IGNORED, INOTIFY_IN_ISDIR, INOTIFY_IN_MOVE_SELF, INOTIFY_IN_MOVED_FROM,
    INOTIFY_IN_MOVED_TO, INOTIFY_IN_Q_OVERFLOW, WatchBackend, WatcherDrainResult,
    encode_raw_inotify_event,
};
pub use watcher_fanotify::{
    FAN_CLASS_NOTIF, FAN_CLOEXEC, FAN_CLOSE_WRITE, FAN_CREATE, FAN_DELETE,
    FAN_EVENT_INFO_TYPE_DFID, FAN_EVENT_INFO_TYPE_DFID_NAME, FAN_EVENT_INFO_TYPE_FID,
    FAN_EVENT_METADATA_LEN, FAN_MARK_ADD, FAN_MARK_INODE, FAN_MARK_MOUNT, FAN_MODIFY,
    FAN_MOVED_FROM, FAN_MOVED_TO, FAN_NONBLOCK, FAN_ONDIR, FAN_Q_OVERFLOW, FAN_REPORT_DFID_NAME,
    FanotifyWatcher, RawFanotifyEvent, encode_raw_fanotify_event, parse_fanotify_events,
    probe_fanotify_available, summarize_fanotify_events,
};
#[cfg(target_os = "macos")]
pub use watcher_macos::MacosFsEventsWatcher;
pub use watcher_macos::{
    FSEVENT_FLAG_ITEM_CREATED, FSEVENT_FLAG_ITEM_IS_DIR, FSEVENT_FLAG_ITEM_MODIFIED,
    FSEVENT_FLAG_ITEM_REMOVED, FSEVENT_FLAG_ITEM_RENAMED, FSEVENT_FLAG_KERNEL_DROPPED,
    FSEVENT_FLAG_MUST_SCAN_SUBDIRS, FSEVENT_FLAG_ROOT_CHANGED, FSEVENT_FLAG_USER_DROPPED,
    FSEVENT_OVERFLOW_FLAGS, FsEventRecord, FsEventsState,
};
#[cfg(target_os = "windows")]
pub use watcher_windows::WindowsRdcwWatcher;
pub use watcher_windows::{
    ERROR_NOTIFY_ENUM_DIR, FILE_ACTION_ADDED, FILE_ACTION_MODIFIED, FILE_ACTION_REMOVED,
    FILE_ACTION_RENAMED_NEW_NAME, FILE_ACTION_RENAMED_OLD_NAME, FSCTL_QUERY_USN_JOURNAL,
    FileNotifyAction, RawFileNotifyRecord, UsnJournalCapability, WindowsRdcwState,
    encode_file_notify_information, parse_file_notify_information, probe_usn_journal_capability,
};

#[cfg(feature = "vfs")]
pub use fskit::{
    FsKitCapability, FsKitDirEntry, FsKitItemAttributes, FsKitItemType, FsKitSetAttributesRequest,
    FsKitVolumeAdapter, probe_fskit_capability,
};
#[cfg(feature = "vfs")]
pub use fuse_proto::{
    FATTR_MODE, FATTR_SIZE, FUSE_ACCESS, FUSE_CREATE, FUSE_DEV_IOC_BACKING_CLOSE,
    FUSE_DEV_IOC_BACKING_OPEN, FUSE_DO_READDIRPLUS, FUSE_EACCES, FUSE_EEXIST, FUSE_EINVAL,
    FUSE_EIO, FUSE_EISDIR, FUSE_ENODATA, FUSE_ENOENT, FUSE_ENOSYS, FUSE_ENOTDIR, FUSE_ENOTEMPTY,
    FUSE_ENXIO, FUSE_EOPNOTSUPP, FUSE_ERANGE, FUSE_FALLOCATE, FUSE_FLUSH, FUSE_FORGET, FUSE_FSYNC,
    FUSE_GETATTR, FUSE_GETXATTR, FUSE_INIT, FUSE_INIT_EXT, FUSE_INIT_OUT_FLAGS2_OFFSET,
    FUSE_INIT_OUT_MAX_STACK_DEPTH_OFFSET, FUSE_KERNEL_MINOR_VERSION, FUSE_KERNEL_VERSION,
    FUSE_LISTXATTR, FUSE_LOOKUP, FUSE_LSEEK, FUSE_MKDIR, FUSE_OPEN, FUSE_PASSTHROUGH_FLAG2,
    FUSE_READ, FUSE_READDIR, FUSE_READDIRPLUS, FUSE_READLINK, FUSE_RELEASE, FUSE_RENAME,
    FUSE_RMDIR, FUSE_SETATTR, FUSE_STATFS, FUSE_SYMLINK, FUSE_UNLINK, FUSE_WRITE, FuseInHeader,
    FuseInitNegotiation, FuseOutHeader, LinuxMountConfig, MountedFuseHandle,
    PassthroughBackingTable, dev_fuse_available, dispatch_fuse_frame, mount_dev_fuse_linux,
    serve_dev_fuse_fd, serve_dev_fuse_file, serve_fuse_stream, unmount_fuse_path,
};
#[cfg(feature = "vfs")]
pub use nfs_v3::{
    LoopbackNfsV3Server, MOUNT_PROGRAM, MOUNT_VERSION, NFS_PROGRAM, NFS_VERSION, XdrDecoder,
    XdrEncoder, dispatch_rpc_call, macos_mount_nfs_args, read_rpc_record, write_rpc_record,
};
#[cfg(feature = "vfs")]
pub use projection::{
    BlobHydrator, DEFAULT_READ_CACHE_MAX_BYTES, FALLOC_FL_KEEP_SIZE, MAX_VFS_FILE_BYTES,
    ROOT_INODE, SEEK_DATA, SEEK_HOLE, VfsEntry, VfsNodeAttr, VfsNodeKind, VfsStatFs, VirtualTreeFs,
};
#[cfg(feature = "vfs")]
pub use projfs::{
    FILE_ATTRIBUTE_DIRECTORY, FILE_ATTRIBUTE_NORMAL, FILE_ATTRIBUTE_REPARSE_POINT, ProjFsAdapter,
    ProjFsCapability, ProjFsDirEntry, ProjFsEnumerationSession, ProjFsFileBasicInfo,
    ProjFsNotification, probe_projfs_capability,
};

use serde::{Deserialize, Serialize};
use std::path::Path;

/// Platform VFS backend probe summary with explicit honest host-gate capability flags.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PlatformVfsCapabilities {
    pub os: String,
    pub primary_backend: String,
    pub kernel_mount_ready: bool,
    pub host_mount_status: String,
    pub cow_reflink_supported: bool,
    pub fs_watcher_backend: String,
    /// True iff `/dev/fuse` can be opened read-write on this Linux host.
    pub dev_fuse_kernel_mount_available: bool,
    /// True iff `fanotify_init(FAN_CLASS_NOTIF | FAN_REPORT_DFID_NAME)` succeeded on Linux.
    pub fanotify_available: bool,
    /// True iff the zero-install pure-Rust loopback NFSv3 server is compiled in (`--features vfs`).
    pub loopback_nfsv3_available: bool,
    /// True iff an Apple Team-ID signed macOS 15.4+ FSKit extension is active (always `false` in unsigned CLI builds).
    pub fskit_signed_extension_available: bool,
    /// True iff the Windows ProjFS kernel driver is verified active for virtualization roots.
    pub projfs_driver_available: bool,
    /// True iff NTFS USN change journal query succeeded on the current volume.
    pub usn_journal_available: bool,
    /// True iff the crate was compiled with `--features vfs`.
    pub vfs_feature_enabled: bool,
}

fn probe_dev_fuse_openable() -> bool {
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

/// Probe current host OS capabilities for Tier 1B CoW, Tier 2 VFS, and Tier 3 FS-Watcher,
/// with the reflink probe run on the current directory as both source and destination.
///
/// The reflink probe creates two temporary files in the current directory (unnamed on
/// Linux, delete-on-close on Windows, named on macOS; see [`probe_reflink`]).
/// `cow_reflink_supported` therefore describes the volume of
/// the current directory only; callers that care about a specific volume must use
/// [`probe_platform_vfs_capabilities_at`].
pub fn probe_platform_vfs_capabilities() -> PlatformVfsCapabilities {
    let cwd = Path::new(".");
    probe_platform_vfs_capabilities_at(cwd, cwd)
}

/// Probe current host OS capabilities; `cow_reflink_supported` is true only when
/// [`probe_reflink`] observes a real clone from `src_dir` into `dst_dir`.
pub fn probe_platform_vfs_capabilities_at(
    src_dir: &Path,
    dst_dir: &Path,
) -> PlatformVfsCapabilities {
    probe_platform_vfs_capabilities_with_reflink(&probe_reflink(src_dir, dst_dir))
}

/// Probe current host OS capabilities, taking `cow_reflink_supported` from an existing
/// [`probe_reflink`] result (true only for [`ReflinkProbe::Supported`]) so callers that
/// also need the probe's status and reason do not probe twice.
pub fn probe_platform_vfs_capabilities_with_reflink(
    reflink: &ReflinkProbe,
) -> PlatformVfsCapabilities {
    let dev_fuse_kernel_mount_available = probe_dev_fuse_openable();
    let fanotify_available = probe_fanotify_available();
    let vfs_feature_enabled = cfg!(feature = "vfs");
    let loopback_nfsv3_available = vfs_feature_enabled;
    let usn_journal_available = probe_usn_journal_capability(Path::new(".")).usn_journal_available;
    let reflink_supported = reflink.is_supported();

    #[cfg(feature = "vfs")]
    let fskit_signed_extension_available =
        probe_fskit_capability().fskit_signed_extension_available;
    #[cfg(not(feature = "vfs"))]
    let fskit_signed_extension_available = false;

    #[cfg(feature = "vfs")]
    let projfs_driver_available = probe_projfs_capability().projfs_driver_available;
    #[cfg(not(feature = "vfs"))]
    let projfs_driver_available = false;

    #[cfg(target_os = "linux")]
    let (primary_backend, kernel_mount_ready, host_mount_status, cow_supported, watcher) = {
        let ready = dev_fuse_kernel_mount_available && vfs_feature_enabled;
        let status = if ready {
            "ready: /dev/fuse accessible".to_string()
        } else if !vfs_feature_enabled {
            "feature-gated: rebuild with --features vfs for Tier 2 mounts".to_string()
        } else {
            "host-gated: /dev/fuse unavailable or unprivileged".to_string()
        };
        let watcher = if fanotify_available {
            "fanotify-or-inotify-dynamic".to_string()
        } else {
            "inotify-dynamic".to_string()
        };
        (
            "linux-fuse3-abi-v7".to_string(),
            ready,
            status,
            reflink_supported,
            watcher,
        )
    };
    #[cfg(target_os = "macos")]
    let (primary_backend, kernel_mount_ready, host_mount_status, cow_supported, watcher) = {
        let status = if loopback_nfsv3_available {
            "ready-loopback-nfsv3: zero-install loopback NFSv3 active; FSKit signed extension host-gated (false)"
                .to_string()
        } else {
            "feature-gated: rebuild with --features vfs for loopback NFSv3 / FSKit adapter"
                .to_string()
        };
        (
            "macos-loopback-nfsv3-and-fskit".to_string(),
            loopback_nfsv3_available,
            status,
            reflink_supported,
            "macos-fsevents".to_string(),
        )
    };
    #[cfg(target_os = "windows")]
    let (primary_backend, kernel_mount_ready, host_mount_status, cow_supported, watcher) = {
        let status = if vfs_feature_enabled {
            "host-gated: Windows ProjFS kernel driver not activated; virtual projection and ReadDirectoryChangesW active"
                .to_string()
        } else {
            "feature-gated: rebuild with --features vfs for Tier 2 virtual projection; CoW and ReadDirectoryChangesW active"
                .to_string()
        };
        (
            "windows-projfs".to_string(),
            projfs_driver_available,
            status,
            reflink_supported,
            "windows-read-directory-changes".to_string(),
        )
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows")))]
    let _ = reflink_supported;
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
        dev_fuse_kernel_mount_available,
        fanotify_available,
        loopback_nfsv3_available,
        fskit_signed_extension_available,
        projfs_driver_available,
        usn_journal_available,
        vfs_feature_enabled,
    }
}

/// Alias for [`probe_platform_vfs_capabilities`] documenting honest host-gated VFS readiness.
pub fn probe_host_vfs() -> PlatformVfsCapabilities {
    probe_platform_vfs_capabilities()
}

#[cfg(test)]
mod miri_tests;
