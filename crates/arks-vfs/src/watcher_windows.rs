//! Clean-room Windows native `ReadDirectoryChangesW` watcher and NTFS USN Change Journal
//! probe (`arks v2.0`, Gate G64).
//!
//! Provides portable Win32 `FILE_NOTIFY_INFORMATION` parsing/encoding, [`WindowsRdcwState`],
//! and [`probe_usn_journal_capability`] on all host OSes (zero `unsafe` on non-Windows),
//! plus the native `#[cfg(target_os = "windows")]` [`WindowsRdcwWatcher`] backed by an
//! overlapped `ReadDirectoryChangesW` reader thread and `FSCTL_QUERY_USN_JOURNAL` probing.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::Path;

// Public Win32 `FILE_ACTION_*` constants (`winnt.h`).
pub const FILE_ACTION_ADDED: u32 = 1;
pub const FILE_ACTION_REMOVED: u32 = 2;
pub const FILE_ACTION_MODIFIED: u32 = 3;
pub const FILE_ACTION_RENAMED_OLD_NAME: u32 = 4;
pub const FILE_ACTION_RENAMED_NEW_NAME: u32 = 5;

/// Public Win32 NTFS IOCTL constant (`winioctl.h`) for querying the USN Change Journal.
pub const FSCTL_QUERY_USN_JOURNAL: u32 = 0x0009_00F4;
/// Win32 error code signaling `ReadDirectoryChangesW` notification buffer overflow.
pub const ERROR_NOTIFY_ENUM_DIR: u32 = 1022;

const FILE_NOTIFY_HEADER_LEN: usize = 12;

/// Typed Win32 `FILE_NOTIFY_INFORMATION.Action` value.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[repr(u32)]
pub enum FileNotifyAction {
    Added = FILE_ACTION_ADDED,
    Removed = FILE_ACTION_REMOVED,
    Modified = FILE_ACTION_MODIFIED,
    RenamedOldName = FILE_ACTION_RENAMED_OLD_NAME,
    RenamedNewName = FILE_ACTION_RENAMED_NEW_NAME,
}

impl FileNotifyAction {
    pub fn from_raw(action: u32) -> Option<Self> {
        match action {
            FILE_ACTION_ADDED => Some(Self::Added),
            FILE_ACTION_REMOVED => Some(Self::Removed),
            FILE_ACTION_MODIFIED => Some(Self::Modified),
            FILE_ACTION_RENAMED_OLD_NAME => Some(Self::RenamedOldName),
            FILE_ACTION_RENAMED_NEW_NAME => Some(Self::RenamedNewName),
            _ => None,
        }
    }

    pub fn as_raw(self) -> u32 {
        self as u32
    }
}

/// Decoded `FILE_NOTIFY_INFORMATION` record with POSIX `/` path separators.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RawFileNotifyRecord {
    pub action: FileNotifyAction,
    pub rel_path: String,
}

/// Pure-Rust safe parser for Windows little-endian `FILE_NOTIFY_INFORMATION` buffers:
/// `{ NextEntryOffset: u32, Action: u32, FileNameLength: u32, FileName: [u16] }`.
///
/// Normalizes `\` separators to `/` and safely stops on truncated, odd-length,
/// self-looping, or malformed records without panicking.
pub fn parse_file_notify_information(buf: &[u8]) -> Vec<RawFileNotifyRecord> {
    let mut records = Vec::new();
    let mut off = 0usize;

    while let Some(hdr_end) = off.checked_add(FILE_NOTIFY_HEADER_LEN) {
        let Some(hdr) = buf.get(off..hdr_end) else {
            break;
        };
        let next_entry_offset = u32::from_le_bytes([hdr[0], hdr[1], hdr[2], hdr[3]]) as usize;
        let action_raw = u32::from_le_bytes([hdr[4], hdr[5], hdr[6], hdr[7]]);
        let name_byte_len = u32::from_le_bytes([hdr[8], hdr[9], hdr[10], hdr[11]]) as usize;

        let Some(name_end) = hdr_end.checked_add(name_byte_len) else {
            break;
        };
        let Some(name_bytes) = buf.get(hdr_end..name_end) else {
            break;
        };

        let utf16_units: Vec<u16> = name_bytes
            .as_chunks::<2>()
            .0
            .iter()
            .map(|c| u16::from_le_bytes([c[0], c[1]]))
            .collect();
        let decoded = String::from_utf16_lossy(&utf16_units);
        let rel_path = normalize_windows_rel_path(decoded.trim_end_matches('\0'));

        if let Some(action) = FileNotifyAction::from_raw(action_raw) {
            records.push(RawFileNotifyRecord { action, rel_path });
        }

        if next_entry_offset == 0 {
            break;
        }
        let Some(next_off) = off.checked_add(next_entry_offset) else {
            break;
        };
        if next_off <= off || next_off >= buf.len() {
            break;
        }
        off = next_off;
    }

    records
}

/// Encode `(action, rel_path)` tuples into a valid DWORD-aligned little-endian
/// `FILE_NOTIFY_INFORMATION` byte buffer for deterministic cross-OS tests.
pub fn encode_file_notify_information(records: &[(u32, &str)]) -> Vec<u8> {
    let mut out = Vec::new();
    for (idx, &(action, path)) in records.iter().enumerate() {
        let mut utf16_bytes = Vec::new();
        for unit in path.encode_utf16() {
            utf16_bytes.extend_from_slice(&unit.to_le_bytes());
        }
        let name_byte_len = u32::try_from(utf16_bytes.len()).unwrap_or(u32::MAX);
        utf16_bytes.truncate(name_byte_len as usize);

        let raw_len = FILE_NOTIFY_HEADER_LEN + utf16_bytes.len();
        let pad = (4 - (raw_len & 3)) & 3;
        let padded_len = raw_len + pad;
        let is_last = idx + 1 >= records.len();
        let next_entry_offset = if is_last {
            0u32
        } else {
            u32::try_from(padded_len).unwrap_or(0)
        };

        out.extend_from_slice(&next_entry_offset.to_le_bytes());
        out.extend_from_slice(&action.to_le_bytes());
        out.extend_from_slice(&name_byte_len.to_le_bytes());
        out.extend_from_slice(&utf16_bytes);
        if !is_last {
            out.resize(out.len() + pad, 0);
        }
    }
    out
}

/// Host capability report for NTFS USN Change Journal probing (`FSCTL_QUERY_USN_JOURNAL`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UsnJournalCapability {
    pub windows_host: bool,
    pub usn_journal_available: bool,
    pub journal_id: Option<u64>,
    pub detail: String,
}

/// Probe whether the NTFS USN Change Journal can be queried for `root`.
///
/// Safely returns `usn_journal_available: false` on non-Windows hosts or on Windows
/// volumes that are non-NTFS, have no active USN journal, or lack volume query privilege.
pub fn probe_usn_journal_capability(root: &Path) -> UsnJournalCapability {
    #[cfg(target_os = "windows")]
    {
        windows_native::probe_usn_journal_windows(root)
    }
    #[cfg(not(target_os = "windows"))]
    {
        let _ = root;
        UsnJournalCapability {
            windows_host: false,
            usn_journal_available: false,
            journal_id: None,
            detail: "unsupported: NTFS USN Change Journal is only available on Windows hosts"
                .to_string(),
        }
    }
}

/// Pure-Rust portable accumulator translating `ReadDirectoryChangesW` notification records
/// into repository-relative dirty directory hints and overflow/rescan status.
#[derive(Debug, Clone, Default)]
pub struct WindowsRdcwState {
    dirty_dirs: BTreeSet<String>,
    overflow_full_rescan: bool,
}

impl WindowsRdcwState {
    pub fn new() -> Self {
        Self::default()
    }

    /// Incorporate one decoded `FILE_NOTIFY_INFORMATION` record.
    pub fn push_record(&mut self, record: &RawFileNotifyRecord) {
        let norm = normalize_windows_rel_path(&record.rel_path);
        if is_git_internal_path(&norm) {
            return;
        }
        if norm.is_empty() {
            self.dirty_dirs.insert(String::new());
            return;
        }
        self.dirty_dirs.insert(parent_rel_dir(&norm));
    }

    /// Parse and incorporate a raw `FILE_NOTIFY_INFORMATION` buffer.
    pub fn push_raw_buffer(&mut self, buf: &[u8]) {
        for rec in parse_file_notify_information(buf) {
            self.push_record(&rec);
        }
    }

    /// Mark that a kernel notification buffer overflow (`ERROR_NOTIFY_ENUM_DIR` or 0-byte
    /// completion) occurred, requiring a fail-safe full rescan.
    pub fn mark_overflow(&mut self) {
        self.overflow_full_rescan = true;
        self.dirty_dirs.insert(String::new());
    }

    /// Drain sorted dirty directory hints and overflow flag, resetting both.
    pub fn drain(&mut self) -> (Vec<String>, bool) {
        let dirty = std::mem::take(&mut self.dirty_dirs).into_iter().collect();
        let overflow = std::mem::replace(&mut self.overflow_full_rescan, false);
        (dirty, overflow)
    }
}

fn normalize_windows_rel_path(raw: &str) -> String {
    let replaced = raw.replace('\\', "/");
    replaced
        .split('/')
        .filter(|seg| !seg.is_empty() && *seg != ".")
        .collect::<Vec<_>>()
        .join("/")
}

fn is_git_internal_path(rel: &str) -> bool {
    rel == ".git" || rel.starts_with(".git/") || rel.split('/').any(|seg| seg == ".git")
}

fn parent_rel_dir(rel: &str) -> String {
    match rel.rsplit_once('/') {
        Some((parent, _)) => parent.to_string(),
        None => String::new(),
    }
}

#[cfg(target_os = "windows")]
#[allow(unsafe_code)]
mod windows_native {
    use super::{
        ERROR_NOTIFY_ENUM_DIR, FSCTL_QUERY_USN_JOURNAL, UsnJournalCapability, WindowsRdcwState,
    };
    use std::ffi::c_void;
    use std::io;
    use std::mem::size_of;
    use std::os::windows::ffi::OsStrExt;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Mutex, mpsc};
    use std::thread::{self, JoinHandle};

    const FILE_LIST_DIRECTORY: u32 = 0x0000_0001;
    const GENERIC_READ: u32 = 0x8000_0000;
    const FILE_SHARE_READ: u32 = 0x0000_0001;
    const FILE_SHARE_WRITE: u32 = 0x0000_0002;
    const FILE_SHARE_DELETE: u32 = 0x0000_0004;
    const FILE_SHARE_ALL: u32 = FILE_SHARE_READ | FILE_SHARE_WRITE | FILE_SHARE_DELETE;
    const OPEN_EXISTING: u32 = 3;
    const FILE_FLAG_BACKUP_SEMANTICS: u32 = 0x0200_0000;
    const FILE_FLAG_OVERLAPPED: u32 = 0x4000_0000;
    const DIR_OPEN_FLAGS: u32 = FILE_FLAG_BACKUP_SEMANTICS | FILE_FLAG_OVERLAPPED;

    const FILE_NOTIFY_CHANGE_FILE_NAME: u32 = 0x0000_0001;
    const FILE_NOTIFY_CHANGE_DIR_NAME: u32 = 0x0000_0002;
    const FILE_NOTIFY_CHANGE_ATTRIBUTES: u32 = 0x0000_0004;
    const FILE_NOTIFY_CHANGE_SIZE: u32 = 0x0000_0008;
    const FILE_NOTIFY_CHANGE_LAST_WRITE: u32 = 0x0000_0010;
    const RDCW_NOTIFY_FILTER: u32 = FILE_NOTIFY_CHANGE_FILE_NAME
        | FILE_NOTIFY_CHANGE_DIR_NAME
        | FILE_NOTIFY_CHANGE_ATTRIBUTES
        | FILE_NOTIFY_CHANGE_SIZE
        | FILE_NOTIFY_CHANGE_LAST_WRITE;

    const ERROR_IO_PENDING: u32 = 997;
    const ERROR_OPERATION_ABORTED: u32 = 995;
    const WAIT_OBJECT_0: u32 = 0;
    const INFINITE: u32 = 0xFFFF_FFFF;

    // 64 KiB DWORD-aligned notification buffer (16,384 `u32` words).
    const RDCW_BUFFER_WORDS: usize = 16_384;

    #[repr(C)]
    struct Overlapped {
        internal: usize,
        internal_high: usize,
        offset: u32,
        offset_high: u32,
        h_event: *mut c_void,
    }

    #[repr(C)]
    struct UsnJournalDataV0 {
        usn_journal_id: u64,
        first_usn: i64,
        next_usn: i64,
        lowest_valid_usn: i64,
        max_usn: i64,
        maximum_size: u64,
        allocation_delta: u64,
    }

    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn CreateFileW(
            lp_file_name: *const u16,
            dw_desired_access: u32,
            dw_share_mode: u32,
            lp_security_attributes: *const c_void,
            dw_creation_disposition: u32,
            dw_flags_and_attributes: u32,
            h_template_file: *mut c_void,
        ) -> *mut c_void;
        fn ReadDirectoryChangesW(
            h_directory: *mut c_void,
            lp_buffer: *mut c_void,
            n_buffer_length: u32,
            b_watch_subtree: i32,
            dw_notify_filter: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut Overlapped,
            lp_completion_routine: *const c_void,
        ) -> i32;
        fn DeviceIoControl(
            h_device: *mut c_void,
            dw_io_control_code: u32,
            lp_in_buffer: *const c_void,
            n_in_buffer_size: u32,
            lp_out_buffer: *mut c_void,
            n_out_buffer_size: u32,
            lp_bytes_returned: *mut u32,
            lp_overlapped: *mut c_void,
        ) -> i32;
        fn CreateEventW(
            lp_event_attributes: *const c_void,
            b_manual_reset: i32,
            b_initial_state: i32,
            lp_name: *const u16,
        ) -> *mut c_void;
        fn SetEvent(h_event: *mut c_void) -> i32;
        fn ResetEvent(h_event: *mut c_void) -> i32;
        fn WaitForMultipleObjects(
            n_count: u32,
            lp_handles: *const *mut c_void,
            b_wait_all: i32,
            dw_milliseconds: u32,
        ) -> u32;
        fn GetOverlappedResult(
            h_file: *mut c_void,
            lp_overlapped: *const Overlapped,
            lp_number_of_bytes_transferred: *mut u32,
            b_wait: i32,
        ) -> i32;
        fn CancelIoEx(h_file: *mut c_void, lp_overlapped: *const Overlapped) -> i32;
        fn CloseHandle(h_object: *mut c_void) -> i32;
        fn GetLastError() -> u32;
    }

    fn is_invalid_handle(handle: *mut c_void) -> bool {
        handle.is_null() || handle == ptr::without_provenance_mut(usize::MAX)
    }

    fn path_to_wide_nul(path: &Path) -> Vec<u16> {
        let mut wide: Vec<u16> = path.as_os_str().encode_wide().collect();
        wide.push(0);
        wide
    }

    fn extract_windows_volume_device(root: &Path) -> Option<String> {
        let abs = std::fs::canonicalize(root).unwrap_or_else(|_| root.to_path_buf());
        let text = abs.to_string_lossy();
        let stripped = text.strip_prefix(r"\\?\").unwrap_or(&text);
        let bytes = stripped.as_bytes();
        if bytes.len() >= 2 && bytes[0].is_ascii_alphabetic() && bytes[1] == b':' {
            let drive = char::from(bytes[0]).to_ascii_uppercase();
            Some(format!(r"\\.\{drive}:"))
        } else {
            None
        }
    }

    pub(super) fn probe_usn_journal_windows(root: &Path) -> UsnJournalCapability {
        let Some(vol_path) = extract_windows_volume_device(root) else {
            return UsnJournalCapability {
                windows_host: true,
                usn_journal_available: false,
                journal_id: None,
                detail: "host-gated: unable to derive Windows drive volume path for USN probe"
                    .to_string(),
            };
        };

        let mut wide: Vec<u16> = vol_path.encode_utf16().collect();
        wide.push(0);

        // SAFETY: `wide` is a NUL-terminated UTF-16 volume device path (`\\.\X:`).
        let handle = unsafe {
            CreateFileW(
                wide.as_ptr(),
                GENERIC_READ,
                FILE_SHARE_ALL,
                ptr::null(),
                OPEN_EXISTING,
                0,
                ptr::null_mut(),
            )
        };
        if is_invalid_handle(handle) {
            let err = io::Error::last_os_error();
            return UsnJournalCapability {
                windows_host: true,
                usn_journal_available: false,
                journal_id: None,
                detail: format!(
                    "host-gated: volume handle open for FSCTL_QUERY_USN_JOURNAL failed ({err})"
                ),
            };
        }

        let mut out = UsnJournalDataV0 {
            usn_journal_id: 0,
            first_usn: 0,
            next_usn: 0,
            lowest_valid_usn: 0,
            max_usn: 0,
            maximum_size: 0,
            allocation_delta: 0,
        };
        let mut bytes_returned: u32 = 0;

        // SAFETY: `handle` is a valid open volume handle and `out` is a writable
        // `UsnJournalDataV0` buffer matching Win32 `USN_JOURNAL_DATA_V0`.
        let ok = unsafe {
            DeviceIoControl(
                handle,
                FSCTL_QUERY_USN_JOURNAL,
                ptr::null(),
                0,
                (&mut out as *mut UsnJournalDataV0).cast::<c_void>(),
                size_of::<UsnJournalDataV0>() as u32,
                &mut bytes_returned,
                ptr::null_mut(),
            )
        };
        let os_err = if ok == 0 {
            Some(io::Error::last_os_error())
        } else {
            None
        };
        // SAFETY: `handle` is a valid non-invalid Win32 handle opened above.
        unsafe {
            let _ = CloseHandle(handle);
        }

        if ok != 0 && (bytes_returned as usize) >= size_of::<UsnJournalDataV0>() {
            UsnJournalCapability {
                windows_host: true,
                usn_journal_available: true,
                journal_id: Some(out.usn_journal_id),
                detail: "ready: NTFS USN Change Journal queried via FSCTL_QUERY_USN_JOURNAL"
                    .to_string(),
            }
        } else {
            let detail = match os_err {
                Some(err) => {
                    format!("host-gated: FSCTL_QUERY_USN_JOURNAL unavailable ({err})")
                }
                None => "host-gated: FSCTL_QUERY_USN_JOURNAL returned short payload".to_string(),
            };
            UsnJournalCapability {
                windows_host: true,
                usn_journal_available: false,
                journal_id: None,
                detail,
            }
        }
    }

    #[derive(Debug, Clone, Copy)]
    struct SendHandle(*mut c_void);

    // SAFETY: Win32 directory and event kernel `HANDLE`s are process-wide kernel objects safe
    // to transfer between threads when ownership/close synchronization is preserved.
    unsafe impl Send for SendHandle {}

    /// Native Windows `ReadDirectoryChangesW` directory watcher with overlapped I/O and
    /// clean event-signaled cancellation on [`Drop`].
    #[derive(Debug)]
    pub struct WindowsRdcwWatcher {
        root: PathBuf,
        state: Arc<Mutex<WindowsRdcwState>>,
        stop: Arc<AtomicBool>,
        stop_event: SendHandle,
        thread: Option<JoinHandle<()>>,
    }

    impl WindowsRdcwWatcher {
        /// Open `root` and start an overlapped `ReadDirectoryChangesW` subtree watcher thread.
        pub fn watch(root: impl AsRef<Path>) -> io::Result<Self> {
            let root_buf = root.as_ref().to_path_buf();
            let meta = std::fs::metadata(&root_buf)?;
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "ReadDirectoryChangesW root is not a directory",
                ));
            }

            let wide_root = path_to_wide_nul(&root_buf);
            // SAFETY: `wide_root` is a valid NUL-terminated UTF-16 path.
            let dir_handle = unsafe {
                CreateFileW(
                    wide_root.as_ptr(),
                    FILE_LIST_DIRECTORY,
                    FILE_SHARE_ALL,
                    ptr::null(),
                    OPEN_EXISTING,
                    DIR_OPEN_FLAGS,
                    ptr::null_mut(),
                )
            };
            if is_invalid_handle(dir_handle) {
                return Err(io::Error::last_os_error());
            }

            // SAFETY: Creates an unnamed manual-reset Win32 event initially unsignaled.
            let io_event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if io_event.is_null() {
                let err = io::Error::last_os_error();
                // SAFETY: `dir_handle` is valid and owned by this function.
                unsafe {
                    let _ = CloseHandle(dir_handle);
                }
                return Err(err);
            }

            // SAFETY: Creates an unnamed manual-reset Win32 event initially unsignaled.
            let stop_event = unsafe { CreateEventW(ptr::null(), 1, 0, ptr::null()) };
            if stop_event.is_null() {
                let err = io::Error::last_os_error();
                // SAFETY: `dir_handle` and `io_event` are valid and owned by this function.
                unsafe {
                    let _ = CloseHandle(io_event);
                    let _ = CloseHandle(dir_handle);
                }
                return Err(err);
            }

            let state = Arc::new(Mutex::new(WindowsRdcwState::new()));
            let stop = Arc::new(AtomicBool::new(false));
            let state_bg = Arc::clone(&state);
            let stop_bg = Arc::clone(&stop);
            let dir_send = SendHandle(dir_handle);
            let io_send = SendHandle(io_event);
            let stop_send = SendHandle(stop_event);
            let (ready_tx, ready_rx) = mpsc::sync_channel::<io::Result<()>>(1);

            let thread_res = thread::Builder::new()
                .name("arks-windows-rdcw".to_string())
                .spawn(move || {
                    rdcw_worker_loop(dir_send, io_send, stop_send, state_bg, stop_bg, ready_tx);
                });

            let handle = match thread_res {
                Ok(h) => h,
                Err(err) => {
                    // SAFETY: Thread failed to spawn; close all three owned kernel handles.
                    unsafe {
                        let _ = CloseHandle(stop_event);
                        let _ = CloseHandle(io_event);
                        let _ = CloseHandle(dir_handle);
                    }
                    return Err(err);
                }
            };

            match ready_rx.recv() {
                Ok(Ok(())) => Ok(Self {
                    root: root_buf,
                    state,
                    stop,
                    stop_event: stop_send,
                    thread: Some(handle),
                }),
                Ok(Err(err)) => {
                    let _ = handle.join();
                    // SAFETY: Worker closed `dir_handle` and `io_event`; close `stop_event`.
                    unsafe {
                        let _ = CloseHandle(stop_event);
                    }
                    Err(err)
                }
                Err(_) => {
                    let _ = handle.join();
                    // SAFETY: Worker exited and closed its handles; close `stop_event`.
                    unsafe {
                        let _ = CloseHandle(stop_event);
                    }
                    Err(io::Error::other(
                        "ReadDirectoryChangesW worker terminated before arming",
                    ))
                }
            }
        }

        pub fn root(&self) -> &Path {
            &self.root
        }

        /// Non-blocking drain of accumulated dirty directory hints and overflow status.
        pub fn drain_dirty_dirs(&self) -> (Vec<String>, bool) {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).drain()
        }
    }

    impl Drop for WindowsRdcwWatcher {
        fn drop(&mut self) {
            self.stop.store(true, Ordering::Release);
            // SAFETY: `self.stop_event` is a valid manual-reset Win32 event kept alive until
            // after `self.thread` has joined.
            unsafe {
                let _ = SetEvent(self.stop_event.0);
            }
            if let Some(handle) = self.thread.take() {
                let _ = handle.join();
            }
            // SAFETY: Worker thread has exited so no other thread references `stop_event`.
            unsafe {
                let _ = CloseHandle(self.stop_event.0);
            }
        }
    }

    fn rdcw_worker_loop(
        dir_handle: SendHandle,
        io_event: SendHandle,
        stop_event: SendHandle,
        state: Arc<Mutex<WindowsRdcwState>>,
        stop: Arc<AtomicBool>,
        ready_tx: mpsc::SyncSender<io::Result<()>>,
    ) {
        let mut buf: Vec<u32> = vec![0u32; RDCW_BUFFER_WORDS];
        let buf_bytes_len = (buf.len() * size_of::<u32>()) as u32;
        let mut notified_ready = false;

        while !stop.load(Ordering::Acquire) {
            // SAFETY: `io_event` is a valid manual-reset event owned by this worker.
            unsafe {
                let _ = ResetEvent(io_event.0);
            }
            let mut overlapped = Overlapped {
                internal: 0,
                internal_high: 0,
                offset: 0,
                offset_high: 0,
                h_event: io_event.0,
            };
            let mut bytes_returned: u32 = 0;

            // SAFETY: `dir_handle` is a valid overlapped directory handle, `buf` is DWORD-aligned
            // and lives until after `GetOverlappedResult`/`CancelIoEx` completes, and `overlapped`
            // holds a valid manual-reset `h_event`.
            let issued = unsafe {
                ReadDirectoryChangesW(
                    dir_handle.0,
                    buf.as_mut_ptr().cast::<c_void>(),
                    buf_bytes_len,
                    1,
                    RDCW_NOTIFY_FILTER,
                    &mut bytes_returned,
                    &mut overlapped,
                    ptr::null(),
                )
            };

            if issued == 0 {
                // SAFETY: `GetLastError` retrieves the calling thread's Win32 error code.
                let err_code = unsafe { GetLastError() };
                if err_code == ERROR_NOTIFY_ENUM_DIR {
                    state
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .mark_overflow();
                    if !notified_ready {
                        let _ = ready_tx.send(Ok(()));
                        notified_ready = true;
                    }
                    continue;
                }
                if err_code != ERROR_IO_PENDING {
                    if !notified_ready {
                        let _ = ready_tx.send(Err(io::Error::from_raw_os_error(err_code as i32)));
                    } else if !stop.load(Ordering::Acquire) {
                        state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .mark_overflow();
                    }
                    break;
                }
            }

            if !notified_ready {
                let _ = ready_tx.send(Ok(()));
                notified_ready = true;
            }

            let wait_handles = [io_event.0, stop_event.0];
            // SAFETY: Both handles in `wait_handles` are valid live Win32 event handles.
            let wait_rc = unsafe { WaitForMultipleObjects(2, wait_handles.as_ptr(), 0, INFINITE) };
            if wait_rc == WAIT_OBJECT_0 {
                let mut transferred: u32 = 0;
                // SAFETY: `overlapped` has completed (`io_event` signaled) on `dir_handle`;
                // passing `b_wait = 1` guarantees the kernel IRP has retired before reusing `buf`.
                let ok =
                    unsafe { GetOverlappedResult(dir_handle.0, &overlapped, &mut transferred, 1) };
                if ok != 0 {
                    let count = (transferred as usize).min(buf.len() * size_of::<u32>());
                    let mut guard = state.lock().unwrap_or_else(|e| e.into_inner());
                    if count == 0 {
                        guard.mark_overflow();
                    } else {
                        // SAFETY: `buf` is initialized `Vec<u32>` with no padding bytes and
                        // `count <= buf.len() * 4`.
                        let raw_slice =
                            unsafe { std::slice::from_raw_parts(buf.as_ptr().cast::<u8>(), count) };
                        guard.push_raw_buffer(raw_slice);
                    }
                } else {
                    // SAFETY: Retrieves the Win32 error from `GetOverlappedResult`.
                    let err_code = unsafe { GetLastError() };
                    if err_code == ERROR_NOTIFY_ENUM_DIR {
                        state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .mark_overflow();
                    } else if err_code == ERROR_OPERATION_ABORTED {
                        break;
                    } else if !stop.load(Ordering::Acquire) {
                        state
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .mark_overflow();
                        break;
                    }
                }
            } else {
                // Cancel in-flight overlapped IRP and wait until kernel drops references to
                // `buf` and `overlapped` before exiting scope.
                let mut transferred: u32 = 0;
                // SAFETY: `dir_handle` and `overlapped` are valid live objects for this IRP.
                unsafe {
                    let _ = CancelIoEx(dir_handle.0, &overlapped);
                    let _ = GetOverlappedResult(dir_handle.0, &overlapped, &mut transferred, 1);
                }
                break;
            }
        }

        // SAFETY: Worker owns `dir_handle` and `io_event` exclusively and closes them on exit.
        unsafe {
            let _ = CloseHandle(io_event.0);
            let _ = CloseHandle(dir_handle.0);
        }
    }
}

#[cfg(target_os = "windows")]
pub use windows_native::WindowsRdcwWatcher;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn file_notify_information_roundtrip_nested_unicode_and_malformed_safety() {
        let raw = encode_file_notify_information(&[
            (FILE_ACTION_ADDED, r"src\nested\alpha.rs"),
            (FILE_ACTION_MODIFIED, r"docs\café\readme.md"),
            (FILE_ACTION_RENAMED_OLD_NAME, r"old.txt"),
            (FILE_ACTION_RENAMED_NEW_NAME, r"sub\new.txt"),
            (FILE_ACTION_REMOVED, r".git\index.lock"),
        ]);

        let parsed = parse_file_notify_information(&raw);
        assert_eq!(parsed.len(), 5);
        assert_eq!(parsed[0].action, FileNotifyAction::Added);
        assert_eq!(parsed[0].rel_path, "src/nested/alpha.rs");
        assert_eq!(parsed[1].action, FileNotifyAction::Modified);
        assert_eq!(parsed[1].rel_path, "docs/café/readme.md");
        assert_eq!(parsed[2].action, FileNotifyAction::RenamedOldName);
        assert_eq!(parsed[2].rel_path, "old.txt");
        assert_eq!(parsed[3].action, FileNotifyAction::RenamedNewName);
        assert_eq!(parsed[3].rel_path, "sub/new.txt");
        assert_eq!(parsed[4].action, FileNotifyAction::Removed);
        assert_eq!(parsed[4].rel_path, ".git/index.lock");

        // Feed into WindowsRdcwState and verify `.git` filtering and parent dir mapping.
        let mut state = WindowsRdcwState::new();
        state.push_raw_buffer(&raw);
        let (dirty, overflow) = state.drain();
        assert!(!overflow);
        assert_eq!(
            dirty,
            vec![
                "".to_string(),
                "docs/café".to_string(),
                "src/nested".to_string(),
                "sub".to_string(),
            ]
        );

        // Overflow flag sets full rescan + root dir.
        state.mark_overflow();
        let (dirty2, overflow2) = state.drain();
        assert!(overflow2);
        assert_eq!(dirty2, vec![String::new()]);

        // Malformed / truncated / odd-length / oversized buffers must never panic.
        assert!(parse_file_notify_information(&[]).is_empty());
        assert!(parse_file_notify_information(&[1, 2, 3, 4, 5]).is_empty());

        // Odd FileNameLength (3 bytes -> 1 valid u16 code unit, trailing byte ignored safely).
        let mut odd = Vec::new();
        odd.extend_from_slice(&0u32.to_le_bytes());
        odd.extend_from_slice(&FILE_ACTION_ADDED.to_le_bytes());
        odd.extend_from_slice(&3u32.to_le_bytes());
        odd.extend_from_slice(&[b'x', 0, 0xFF]);
        let odd_parsed = parse_file_notify_information(&odd);
        assert_eq!(odd_parsed.len(), 1);
        assert_eq!(odd_parsed[0].rel_path, "x");

        // Huge FileNameLength past end of slice terminates safely.
        let mut huge = Vec::new();
        huge.extend_from_slice(&0u32.to_le_bytes());
        huge.extend_from_slice(&FILE_ACTION_MODIFIED.to_le_bytes());
        huge.extend_from_slice(&u32::MAX.to_le_bytes());
        assert!(parse_file_notify_information(&huge).is_empty());

        // Self-referencing NextEntryOffset == 4 (< header or pointing within same entry) terminates safely.
        let mut loop_buf = encode_file_notify_information(&[(FILE_ACTION_ADDED, "a.txt")]);
        loop_buf[0..4].copy_from_slice(&u32::MAX.to_le_bytes());
        let loop_parsed = parse_file_notify_information(&loop_buf);
        assert_eq!(loop_parsed.len(), 1);
    }

    #[test]
    fn usn_journal_capability_probe_does_not_panic() {
        let cap = probe_usn_journal_capability(Path::new("."));
        assert_eq!(cap.windows_host, cfg!(target_os = "windows"));
        if !cap.windows_host {
            assert!(!cap.usn_journal_available);
            assert!(cap.journal_id.is_none());
        }
        assert!(!cap.detail.is_empty());
    }

    #[cfg(target_os = "windows")]
    #[test]
    fn windows_live_rdcw_watcher_detects_create_modify_and_delete() {
        use std::fs;
        use std::thread;
        use std::time::{Duration, Instant};
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let sub = tmp.path().join("pkg");
        fs::create_dir_all(&sub).unwrap();

        let watcher = WindowsRdcwWatcher::watch(tmp.path()).unwrap();
        let target = sub.join("hello.txt");

        let wait_for_dirty = |expected: &str| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let (dirs, overflow) = watcher.drain_dirty_dirs();
                if overflow || dirs.iter().any(|d| d == expected) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for dirty dir `{expected}`, last={dirs:?}"
                );
                thread::sleep(Duration::from_millis(20));
            }
        };

        fs::write(&target, b"v1").unwrap();
        wait_for_dirty("pkg");

        fs::write(&target, b"v2-modified").unwrap();
        wait_for_dirty("pkg");

        fs::remove_file(&target).unwrap();
        wait_for_dirty("pkg");
    }
}
