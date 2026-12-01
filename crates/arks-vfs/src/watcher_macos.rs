//! Clean-room macOS native `FSEvents` directory watcher (`arks v2.0`, Gate G64).
//!
//! Provides portable `FSEvents` flag constants and [`FsEventsState`] path/overflow reducer
//! across all host OSes (zero `unsafe`), plus the native `#[cfg(target_os = "macos")]`
//! [`MacosFsEventsWatcher`] directly calling `CoreServices` `FSEventStream*`,
//! `CoreFoundation`, and `libSystem` GCD serial dispatch queues.

use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;
use std::path::{Component, Path, PathBuf};

// Public Apple `CoreServices/FSEvents.h` `FSEventStreamEventFlags` bitmask constants.
pub const FSEVENT_FLAG_MUST_SCAN_SUBDIRS: u32 = 0x0000_0001;
pub const FSEVENT_FLAG_USER_DROPPED: u32 = 0x0000_0002;
pub const FSEVENT_FLAG_KERNEL_DROPPED: u32 = 0x0000_0004;
pub const FSEVENT_FLAG_ROOT_CHANGED: u32 = 0x0000_0020;
pub const FSEVENT_FLAG_ITEM_CREATED: u32 = 0x0000_0100;
pub const FSEVENT_FLAG_ITEM_REMOVED: u32 = 0x0000_0200;
pub const FSEVENT_FLAG_ITEM_RENAMED: u32 = 0x0000_0800;
pub const FSEVENT_FLAG_ITEM_MODIFIED: u32 = 0x0000_1000;
pub const FSEVENT_FLAG_ITEM_IS_DIR: u32 = 0x0002_0000;

/// Flags requiring a fail-safe full rescan of the watched tree.
pub const FSEVENT_OVERFLOW_FLAGS: u32 = FSEVENT_FLAG_MUST_SCAN_SUBDIRS
    | FSEVENT_FLAG_USER_DROPPED
    | FSEVENT_FLAG_KERNEL_DROPPED
    | FSEVENT_FLAG_ROOT_CHANGED;

/// Single `FSEvents` callback record (portable across all host OSes for deterministic tests).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct FsEventRecord {
    pub path: String,
    pub flags: u32,
    pub event_id: u64,
}

/// Pure-Rust portable `FSEvents` accumulator translating event records into sorted
/// repository-relative dirty directory paths plus overflow/rescan status.
#[derive(Debug, Clone)]
pub struct FsEventsState {
    root: PathBuf,
    canonical_root: PathBuf,
    dirty_dirs: BTreeSet<String>,
    overflow_full_rescan: bool,
    last_event_id: u64,
}

impl FsEventsState {
    /// Initialize an empty accumulator rooted at `root`.
    pub fn new(root: impl AsRef<Path>) -> Self {
        let root_buf = root.as_ref().to_path_buf();
        let canonical_root = std::fs::canonicalize(&root_buf).unwrap_or_else(|_| root_buf.clone());
        Self {
            root: root_buf,
            canonical_root,
            dirty_dirs: BTreeSet::new(),
            overflow_full_rescan: false,
            last_event_id: 0,
        }
    }

    pub fn root(&self) -> &Path {
        &self.root
    }

    pub fn last_event_id(&self) -> u64 {
        self.last_event_id
    }

    /// Process one `FSEvents` record into dirty directory hints and overflow state.
    pub fn push_event(&mut self, record: &FsEventRecord) {
        self.last_event_id = self.last_event_id.max(record.event_id);

        let global_overflow = (record.flags
            & (FSEVENT_FLAG_USER_DROPPED
                | FSEVENT_FLAG_KERNEL_DROPPED
                | FSEVENT_FLAG_ROOT_CHANGED))
            != 0;
        if global_overflow {
            self.overflow_full_rescan = true;
            self.dirty_dirs.insert(String::new());
        }

        let Some(rel) = self.normalize_event_path(&record.path) else {
            return;
        };

        if is_git_internal_path(&rel) {
            return;
        }

        if (record.flags & FSEVENT_FLAG_MUST_SCAN_SUBDIRS) != 0 {
            self.overflow_full_rescan = true;
            self.dirty_dirs.insert(String::new());
            if !rel.is_empty() {
                self.dirty_dirs.insert(rel.clone());
                self.dirty_dirs.insert(parent_rel_dir(&rel));
            }
            return;
        }

        if rel.is_empty() {
            self.dirty_dirs.insert(String::new());
            return;
        }

        if (record.flags & FSEVENT_FLAG_ITEM_IS_DIR) != 0 {
            self.dirty_dirs.insert(rel.clone());
            self.dirty_dirs.insert(parent_rel_dir(&rel));
        } else {
            self.dirty_dirs.insert(parent_rel_dir(&rel));
        }
    }

    /// Process a slice of `FSEvents` records in order.
    pub fn push_events(&mut self, records: &[FsEventRecord]) {
        for rec in records {
            self.push_event(rec);
        }
    }

    /// Drain sorted dirty directory paths and the overflow/rescan flag, resetting both.
    pub fn drain(&mut self) -> (Vec<String>, bool) {
        let dirty = std::mem::take(&mut self.dirty_dirs).into_iter().collect();
        let overflow = std::mem::replace(&mut self.overflow_full_rescan, false);
        (dirty, overflow)
    }

    fn normalize_event_path(&self, raw: &str) -> Option<String> {
        let trimmed = raw.trim_end_matches(['/', '\\']);
        if trimmed.is_empty() {
            return Some(String::new());
        }
        let candidate = Path::new(trimmed);
        let rel_path = if candidate.is_absolute() || trimmed.starts_with('/') {
            candidate
                .strip_prefix(&self.canonical_root)
                .or_else(|_| candidate.strip_prefix(&self.root))
                .ok()?
        } else {
            candidate
        };

        let mut parts: Vec<String> = Vec::new();
        for comp in rel_path.components() {
            match comp {
                Component::Normal(seg) => {
                    let text = seg.to_string_lossy();
                    if !text.is_empty() {
                        parts.push(text.into_owned());
                    }
                }
                Component::CurDir => {}
                Component::ParentDir | Component::RootDir | Component::Prefix(_) => return None,
            }
        }
        Some(parts.join("/"))
    }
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

#[cfg(target_os = "macos")]
#[allow(unsafe_code)]
mod macos_native {
    use super::{FsEventRecord, FsEventsState};
    use std::ffi::{CStr, CString, c_char, c_void};
    use std::io;
    use std::path::{Path, PathBuf};
    use std::ptr;
    use std::sync::{Arc, Mutex};

    type CFAllocatorRef = *const c_void;
    type CFArrayRef = *const c_void;
    type CFStringRef = *const c_void;
    type CFTypeRef = *const c_void;
    type CFIndex = isize;
    type CFStringEncoding = u32;
    type CFTimeInterval = f64;
    type FSEventStreamRef = *mut c_void;
    type ConstFSEventStreamRef = *const c_void;
    type FSEventStreamEventId = u64;
    type FSEventStreamEventFlags = u32;
    type FSEventStreamCreateFlags = u32;
    type DispatchQueueT = *mut c_void;
    type DispatchQueueAttrT = *const c_void;
    type DispatchFunctionT = unsafe extern "C" fn(*mut c_void);

    const K_CF_STRING_ENCODING_UTF8: CFStringEncoding = 0x0800_0100;
    const K_FSEVENT_STREAM_EVENT_ID_SINCE_NOW: FSEventStreamEventId = 0xFFFF_FFFF_FFFF_FFFF;
    const K_FSEVENT_STREAM_CREATE_FLAG_NO_DEFER: FSEventStreamCreateFlags = 0x0000_0002;
    const K_FSEVENT_STREAM_CREATE_FLAG_FILE_EVENTS: FSEventStreamCreateFlags = 0x0000_0010;
    const FSEVENT_CREATE_FLAGS: FSEventStreamCreateFlags =
        K_FSEVENT_STREAM_CREATE_FLAG_FILE_EVENTS | K_FSEVENT_STREAM_CREATE_FLAG_NO_DEFER;

    type FSEventStreamCallback = unsafe extern "C" fn(
        stream_ref: ConstFSEventStreamRef,
        client_callback_info: *mut c_void,
        num_events: usize,
        event_paths: *mut c_void,
        event_flags: *const FSEventStreamEventFlags,
        event_ids: *const FSEventStreamEventId,
    );

    #[repr(C)]
    struct FSEventStreamContext {
        version: CFIndex,
        info: *mut c_void,
        retain: Option<unsafe extern "C" fn(*const c_void) -> *const c_void>,
        release: Option<unsafe extern "C" fn(*const c_void)>,
        copy_description: Option<unsafe extern "C" fn(*const c_void) -> CFStringRef>,
    }

    #[link(name = "CoreFoundation", kind = "framework")]
    unsafe extern "C" {
        static kCFTypeArrayCallBacks: c_void;
        fn CFStringCreateWithBytes(
            alloc: CFAllocatorRef,
            bytes: *const u8,
            num_bytes: CFIndex,
            encoding: CFStringEncoding,
            is_external_representation: u8,
        ) -> CFStringRef;
        fn CFArrayCreate(
            allocator: CFAllocatorRef,
            values: *const *const c_void,
            num_values: CFIndex,
            call_backs: *const c_void,
        ) -> CFArrayRef;
        fn CFRelease(cf: CFTypeRef);
    }

    #[link(name = "CoreServices", kind = "framework")]
    unsafe extern "C" {
        fn FSEventStreamCreate(
            allocator: CFAllocatorRef,
            callback: FSEventStreamCallback,
            context: *mut FSEventStreamContext,
            paths_to_watch: CFArrayRef,
            since_when: FSEventStreamEventId,
            latency: CFTimeInterval,
            flags: FSEventStreamCreateFlags,
        ) -> FSEventStreamRef;
        fn FSEventStreamSetDispatchQueue(stream_ref: FSEventStreamRef, q: DispatchQueueT);
        fn FSEventStreamStart(stream_ref: FSEventStreamRef) -> u8;
        fn FSEventStreamFlushSync(stream_ref: FSEventStreamRef);
        fn FSEventStreamStop(stream_ref: FSEventStreamRef);
        fn FSEventStreamInvalidate(stream_ref: FSEventStreamRef);
        fn FSEventStreamRelease(stream_ref: FSEventStreamRef);
    }

    unsafe extern "C" {
        fn dispatch_queue_create(label: *const c_char, attr: DispatchQueueAttrT) -> DispatchQueueT;
        fn dispatch_sync_f(queue: DispatchQueueT, context: *mut c_void, work: DispatchFunctionT);
        fn dispatch_release(object: DispatchQueueT);
    }

    unsafe extern "C" fn noop_queue_barrier(_ctx: *mut c_void) {}

    unsafe extern "C" fn fsevents_context_retain(info: *const c_void) -> *const c_void {
        if !info.is_null() {
            // SAFETY: `info` was produced by `Arc::into_raw` on `Arc<Mutex<FsEventsState>>`.
            unsafe {
                Arc::increment_strong_count(info.cast::<Mutex<FsEventsState>>());
            }
        }
        info
    }

    unsafe extern "C" fn fsevents_context_release(info: *const c_void) {
        if !info.is_null() {
            // SAFETY: Matches the refcount increment from `Arc::into_raw` / `fsevents_context_retain`.
            unsafe {
                drop(Arc::from_raw(info.cast::<Mutex<FsEventsState>>()));
            }
        }
    }

    unsafe extern "C" fn fsevents_callback(
        _stream_ref: ConstFSEventStreamRef,
        client_callback_info: *mut c_void,
        num_events: usize,
        event_paths: *mut c_void,
        event_flags: *const FSEventStreamEventFlags,
        event_ids: *const FSEventStreamEventId,
    ) {
        if client_callback_info.is_null()
            || event_paths.is_null()
            || event_flags.is_null()
            || event_ids.is_null()
            || num_events == 0
        {
            return;
        }
        // SAFETY: `client_callback_info` is the raw `Mutex<FsEventsState>` pointer retained by
        // CoreServices via `FSEventStreamContext::{retain, release}` for the stream's lifetime.
        let state_mutex = unsafe { &*(client_callback_info.cast::<Mutex<FsEventsState>>()) };
        // SAFETY: When `kFSEventStreamCreateFlagUseCFTypes` is not set, macOS passes
        // `event_paths` as `char *const *` of length `num_events`, alongside `event_flags`
        // and `event_ids` arrays of length `num_events`.
        let (paths, flags, ids) = unsafe {
            (
                std::slice::from_raw_parts(event_paths.cast::<*const c_char>(), num_events),
                std::slice::from_raw_parts(event_flags, num_events),
                std::slice::from_raw_parts(event_ids, num_events),
            )
        };

        let mut guard = state_mutex.lock().unwrap_or_else(|e| e.into_inner());
        for i in 0..num_events {
            let path_ptr = paths[i];
            if path_ptr.is_null() {
                continue;
            }
            // SAFETY: Each non-null element in `paths` is a NUL-terminated C string valid
            // for the duration of this `FSEventStreamCallback` invocation.
            let path_str = unsafe { CStr::from_ptr(path_ptr) }
                .to_string_lossy()
                .into_owned();
            guard.push_event(&FsEventRecord {
                path: path_str,
                flags: flags[i],
                event_id: ids[i],
            });
        }
    }

    /// Native macOS `FSEvents` directory watcher backed by a dedicated GCD serial queue.
    #[derive(Debug)]
    pub struct MacosFsEventsWatcher {
        root: PathBuf,
        state: Arc<Mutex<FsEventsState>>,
        stream: FSEventStreamRef,
        queue: DispatchQueueT,
    }

    // SAFETY: `MacosFsEventsWatcher` uniquely owns its `FSEventStreamRef` and serial
    // `dispatch_queue_t`; callback context lifetime is managed via `Arc` retain/release.
    unsafe impl Send for MacosFsEventsWatcher {}

    impl MacosFsEventsWatcher {
        /// Start a native macOS `FSEvents` stream watching `root` recursively.
        pub fn watch(root: impl AsRef<Path>) -> io::Result<Self> {
            let root_buf = root.as_ref().to_path_buf();
            let meta = std::fs::metadata(&root_buf)?;
            if !meta.is_dir() {
                return Err(io::Error::new(
                    io::ErrorKind::NotADirectory,
                    "FSEvents watch root is not a directory",
                ));
            }
            let canonical = std::fs::canonicalize(&root_buf).unwrap_or_else(|_| root_buf.clone());
            let watch_str = canonical.to_string_lossy();
            let watch_bytes = watch_str.as_bytes();
            let watch_len = CFIndex::try_from(watch_bytes.len()).map_err(|_| {
                io::Error::new(io::ErrorKind::InvalidInput, "watch path exceeds CFIndex")
            })?;

            let state = Arc::new(Mutex::new(FsEventsState::new(&root_buf)));

            let label = CString::new("build.arks.fsevents")
                .map_err(|_| io::Error::new(io::ErrorKind::InvalidInput, "invalid queue label"))?;

            // SAFETY: `label` is a valid NUL-terminated C string; `NULL` attr creates a serial queue.
            let queue = unsafe { dispatch_queue_create(label.as_ptr(), ptr::null()) };
            if queue.is_null() {
                return Err(io::Error::other("dispatch_queue_create returned null"));
            }

            // SAFETY: `watch_bytes` is a valid UTF-8 byte slice of length `watch_len`.
            let cf_path = unsafe {
                CFStringCreateWithBytes(
                    ptr::null(),
                    watch_bytes.as_ptr(),
                    watch_len,
                    K_CF_STRING_ENCODING_UTF8,
                    0,
                )
            };
            if cf_path.is_null() {
                // SAFETY: `queue` is a valid owned dispatch queue allocated above.
                unsafe {
                    dispatch_release(queue);
                }
                return Err(io::Error::other("CFStringCreateWithBytes returned null"));
            }

            let values = [cf_path];
            // SAFETY: `values` holds 1 valid `CFStringRef`; `&kCFTypeArrayCallBacks` ensures
            // CoreFoundation retains and releases the `CFStringRef` properly.
            let cf_array = unsafe {
                CFArrayCreate(
                    ptr::null(),
                    values.as_ptr(),
                    1,
                    (&raw const kCFTypeArrayCallBacks).cast::<c_void>(),
                )
            };
            if cf_array.is_null() {
                // SAFETY: Release owned CF string and dispatch queue.
                unsafe {
                    CFRelease(cf_path);
                    dispatch_release(queue);
                }
                return Err(io::Error::other("CFArrayCreate returned null"));
            }

            let info_ptr = Arc::into_raw(Arc::clone(&state)) as *mut c_void;
            let mut context = FSEventStreamContext {
                version: 0,
                info: info_ptr,
                retain: Some(fsevents_context_retain),
                release: Some(fsevents_context_release),
                copy_description: None,
            };

            // SAFETY: `context`, `cf_array`, and `fsevents_callback` obey Apple's `FSEvents.h`
            // ABI; `FSEventStreamCreate` retains `context.info` via `retain` when non-null.
            let stream = unsafe {
                FSEventStreamCreate(
                    ptr::null(),
                    fsevents_callback,
                    &mut context,
                    cf_array,
                    K_FSEVENT_STREAM_EVENT_ID_SINCE_NOW,
                    0.02,
                    FSEVENT_CREATE_FLAGS,
                )
            };

            // Release our temporary `info_ptr` refcount (CoreServices holds its own retained ref if
            // `stream` succeeded) along with `cf_array` and `cf_path`.
            // SAFETY: `info_ptr` came from `Arc::into_raw` above; `cf_array` and `cf_path` are valid CF objects.
            unsafe {
                drop(Arc::from_raw(info_ptr.cast::<Mutex<FsEventsState>>()));
                CFRelease(cf_array);
                CFRelease(cf_path);
            }

            if stream.is_null() {
                // SAFETY: Stream creation failed; release owned queue.
                unsafe {
                    dispatch_release(queue);
                }
                return Err(io::Error::other("FSEventStreamCreate returned null"));
            }

            // SAFETY: `stream` and `queue` are valid non-null handles created above.
            let started = unsafe {
                FSEventStreamSetDispatchQueue(stream, queue);
                FSEventStreamStart(stream)
            };
            if started == 0 {
                // SAFETY: Tear down unstarted stream, drain queue, and release queue handle.
                unsafe {
                    FSEventStreamInvalidate(stream);
                    FSEventStreamRelease(stream);
                    dispatch_sync_f(queue, ptr::null_mut(), noop_queue_barrier);
                    dispatch_release(queue);
                }
                return Err(io::Error::other("FSEventStreamStart returned false"));
            }

            Ok(Self {
                root: root_buf,
                state,
                stream,
                queue,
            })
        }

        pub fn root(&self) -> &Path {
            &self.root
        }

        /// Synchronously flush pending kernel `FSEvents` through the dispatch queue.
        pub fn flush_sync(&self) {
            // SAFETY: `self.stream` is a live started `FSEventStreamRef` owned by `self`.
            unsafe {
                FSEventStreamFlushSync(self.stream);
            }
        }

        /// Non-blocking drain of accumulated dirty directory hints and overflow status.
        pub fn drain_dirty_dirs(&self) -> (Vec<String>, bool) {
            self.state.lock().unwrap_or_else(|e| e.into_inner()).drain()
        }

        /// Flush pending `FSEvents` synchronously and then drain accumulated dirty directories.
        pub fn drain_dirty_dirs_flushed(&self) -> (Vec<String>, bool) {
            self.flush_sync();
            self.drain_dirty_dirs()
        }
    }

    impl Drop for MacosFsEventsWatcher {
        fn drop(&mut self) {
            // SAFETY: Stop, invalidate, and release the `FSEventStreamRef`, then execute a
            // synchronous barrier on the serial dispatch queue before releasing the queue handle.
            // CoreServices drops the final callback context ref via `fsevents_context_release`.
            unsafe {
                FSEventStreamStop(self.stream);
                FSEventStreamInvalidate(self.stream);
                FSEventStreamRelease(self.stream);
                dispatch_sync_f(self.queue, ptr::null_mut(), noop_queue_barrier);
                dispatch_release(self.queue);
            }
        }
    }
}

#[cfg(target_os = "macos")]
pub use macos_native::MacosFsEventsWatcher;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fsevents_state_normalizes_nested_paths_and_skips_git() {
        let mut state = FsEventsState::new("/repo");
        state.push_events(&[
            FsEventRecord {
                path: "/repo/README.md".into(),
                flags: FSEVENT_FLAG_ITEM_MODIFIED,
                event_id: 10,
            },
            FsEventRecord {
                path: "/repo/src/engine/lib.rs".into(),
                flags: FSEVENT_FLAG_ITEM_CREATED,
                event_id: 11,
            },
            FsEventRecord {
                path: "/repo/src/new_dir".into(),
                flags: FSEVENT_FLAG_ITEM_CREATED | FSEVENT_FLAG_ITEM_IS_DIR,
                event_id: 12,
            },
            FsEventRecord {
                path: "/repo/.git/index.lock".into(),
                flags: FSEVENT_FLAG_ITEM_CREATED,
                event_id: 13,
            },
            FsEventRecord {
                path: "/repo/.git/objects/pack".into(),
                flags: FSEVENT_FLAG_ITEM_CREATED | FSEVENT_FLAG_ITEM_IS_DIR,
                event_id: 14,
            },
            FsEventRecord {
                path: "/outside/unrelated.txt".into(),
                flags: FSEVENT_FLAG_ITEM_MODIFIED,
                event_id: 15,
            },
        ]);

        assert_eq!(state.last_event_id(), 15);
        let (dirty, overflow) = state.drain();
        assert!(!overflow);
        assert_eq!(
            dirty,
            vec![
                "".to_string(),
                "src".to_string(),
                "src/engine".to_string(),
                "src/new_dir".to_string(),
            ]
        );

        let (empty, overflow2) = state.drain();
        assert!(empty.is_empty());
        assert!(!overflow2);
    }

    #[test]
    fn fsevents_state_sets_overflow_full_rescan_on_drop_and_must_scan_flags() {
        for flag in [
            FSEVENT_FLAG_MUST_SCAN_SUBDIRS,
            FSEVENT_FLAG_USER_DROPPED,
            FSEVENT_FLAG_KERNEL_DROPPED,
            FSEVENT_FLAG_ROOT_CHANGED,
        ] {
            let mut state = FsEventsState::new("/workspace");
            state.push_event(&FsEventRecord {
                path: "/workspace/pkg".into(),
                flags: flag,
                event_id: 99,
            });
            let (dirty, overflow) = state.drain();
            assert!(overflow, "expected overflow for flag {flag:#x}");
            assert!(dirty.contains(&String::new()));
        }
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn macos_live_fsevents_watcher_detects_create_modify_and_delete() {
        use std::fs;
        use std::thread;
        use std::time::{Duration, Instant};
        use tempfile::TempDir;

        let tmp = TempDir::new().unwrap();
        let sub = tmp.path().join("pkg");
        fs::create_dir_all(&sub).unwrap();

        let watcher = MacosFsEventsWatcher::watch(tmp.path()).unwrap();
        // Drain any initial events from directory setup.
        thread::sleep(Duration::from_millis(50));
        let _ = watcher.drain_dirty_dirs_flushed();

        let target = sub.join("hello.txt");
        fs::write(&target, b"v1").unwrap();

        let wait_for_dirty = |expected: &str| {
            let deadline = Instant::now() + Duration::from_secs(3);
            loop {
                let (dirs, overflow) = watcher.drain_dirty_dirs_flushed();
                if overflow || dirs.iter().any(|d| d == expected) {
                    return;
                }
                assert!(
                    Instant::now() < deadline,
                    "timed out waiting for dirty dir `{expected}`, last={dirs:?}"
                );
                thread::sleep(Duration::from_millis(30));
            }
        };

        wait_for_dirty("pkg");

        fs::write(&target, b"v2-modified").unwrap();
        wait_for_dirty("pkg");

        fs::remove_file(&target).unwrap();
        wait_for_dirty("pkg");
    }
}
