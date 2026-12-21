//! Pins what `clone_file_cow` and `clone_file_cow_recorded` do for destinations that
//! exercise the same-file and parent-directory pre-checks, so the pre-checks can be
//! made cheaper without changing any outcome.

use arks_vfs::{CowMethod, ReflinkFallbackRecord, clone_file_cow, clone_file_cow_recorded};
use std::fs;
use std::io;
use std::path::Path;

const PAYLOAD: &[u8] = b"precheck-equivalence payload\n";

/// Run `case` through the plain path, the recorded path with an empty record, and the
/// recorded path with a record that already holds the pair (where the volume refuses
/// clones), each in a fresh directory.
fn each_path(case: impl Fn(&Path, &dyn Fn(&Path, &Path) -> io::Result<arks_vfs::CowOutcome>)) {
    let dir = tempfile::tempdir().unwrap();
    case(dir.path(), &|s, d| clone_file_cow(s, d));

    let dir = tempfile::tempdir().unwrap();
    let empty = ReflinkFallbackRecord::new();
    case(dir.path(), &|s, d| clone_file_cow_recorded(s, d, &empty));

    let dir = tempfile::tempdir().unwrap();
    let warm = ReflinkFallbackRecord::new();
    let seed = dir.path().join("seed.bin");
    fs::write(&seed, PAYLOAD).unwrap();
    clone_file_cow_recorded(&seed, &dir.path().join("seed.out"), &warm).unwrap();
    fs::remove_file(dir.path().join("seed.out")).unwrap();
    fs::remove_file(&seed).unwrap();
    case(dir.path(), &|s, d| clone_file_cow_recorded(s, d, &warm));
}

#[test]
fn same_file_through_another_spelling_returns_early_without_truncating() {
    each_path(|root, clone| {
        fs::create_dir(root.join("sub")).unwrap();
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        for dst in [root.join("./a.txt"), root.join("sub/../a.txt")] {
            let out = clone(&src, &dst).unwrap();
            assert_eq!(out.method, CowMethod::StandardCopy);
            assert_eq!(out.bytes, PAYLOAD.len() as u64);
            assert_eq!(fs::read(&src).unwrap(), PAYLOAD, "{}", dst.display());
        }
    });
}

#[test]
fn missing_parent_is_created() {
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let dst = root.join("new/deeper/b.txt");
        clone(&src, &dst).unwrap();
        assert_eq!(fs::read(&dst).unwrap(), PAYLOAD);
        assert!(root.join("new/deeper").is_dir());
    });
}

#[test]
fn parent_that_is_a_file_fails_and_keeps_the_file() {
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        fs::write(root.join("plain"), b"not a dir").unwrap();
        assert!(clone(&src, &root.join("plain/b.txt")).is_err());
        assert_eq!(fs::read(root.join("plain")).unwrap(), b"not a dir");
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
    });
}

#[test]
fn over_long_destination_name_fails_and_keeps_the_source() {
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let dst = root.join("x".repeat(300));
        assert!(clone(&src, &dst).is_err());
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
    });
}

#[cfg(unix)]
#[test]
fn parent_symlink_to_a_directory_is_followed_and_kept() {
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        fs::create_dir(root.join("real")).unwrap();
        std::os::unix::fs::symlink(root.join("real"), root.join("link")).unwrap();
        clone(&src, &root.join("link/b.txt")).unwrap();
        assert_eq!(fs::read(root.join("real/b.txt")).unwrap(), PAYLOAD);
        assert!(
            fs::symlink_metadata(root.join("link"))
                .unwrap()
                .file_type()
                .is_symlink()
        );
    });
}

#[cfg(unix)]
#[test]
fn dangling_symlink_destination_is_replaced_by_a_regular_file() {
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let dst = root.join("dangling");
        std::os::unix::fs::symlink(root.join("nowhere"), &dst).unwrap();
        clone(&src, &dst).unwrap();
        let meta = fs::symlink_metadata(&dst).unwrap();
        assert!(meta.file_type().is_file());
        assert_eq!(fs::read(&dst).unwrap(), PAYLOAD);
        assert!(
            !root.join("nowhere").exists(),
            "the link target is not created"
        );
    });
}

#[cfg(unix)]
#[test]
fn symlink_source_is_copied_as_a_symlink() {
    each_path(|root, clone| {
        let target = root.join("t.txt");
        fs::write(&target, PAYLOAD).unwrap();
        let src = root.join("s.lnk");
        std::os::unix::fs::symlink("t.txt", &src).unwrap();
        let dst = root.join("out/d.lnk");
        clone(&src, &dst).unwrap();
        assert_eq!(fs::read_link(&dst).unwrap(), Path::new("t.txt"));
        // Same symlink entry through another spelling: early return, link untouched.
        clone(&src, &root.join("./s.lnk")).unwrap();
        assert_eq!(fs::read_link(&src).unwrap(), Path::new("t.txt"));
    });
}

/// An unreadable destination directory makes `lstat(dst)` fail with `EACCES`, not
/// `NotFound`; the call fails and the source is untouched. Skipped as root.
#[cfg(unix)]
#[test]
fn destination_lstat_permission_error_fails_and_keeps_the_source() {
    use std::os::unix::fs::PermissionsExt;
    if running_as_root() {
        eprintln!("skipping: running as root");
        return;
    }
    eprintln!("ran: destination lstat permission check");
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let locked = root.join("locked");
        fs::create_dir(&locked).unwrap();
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o000)).unwrap();
        let dst = locked.join("b.txt");
        let lstat = fs::symlink_metadata(&dst).unwrap_err();
        assert_eq!(lstat.kind(), io::ErrorKind::PermissionDenied);
        let res = clone(&src, &dst);
        fs::set_permissions(&locked, fs::Permissions::from_mode(0o755)).unwrap();
        assert!(res.is_err());
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
        assert!(!dst.exists());
    });
}

#[cfg(unix)]
fn running_as_root() -> bool {
    use std::os::unix::fs::MetadataExt;
    let probe = tempfile::NamedTempFile::new().unwrap();
    probe.as_file().metadata().unwrap().uid() == 0
}

/// A hard link to the source is the same file under another name, but the canonical
/// paths differ, so the same-file pre-check does not catch it. On Linux the clone path
/// opens the destination with truncation (`File::create`), which empties the shared
/// inode; what follows depends on the filesystem (a copy of zero bytes where `FICLONE`
/// is refused, a clone where it is not). That truncation is pre-existing (the same code
/// is on `origin/v2.0`) and tracked separately; this test pins only the
/// filesystem-independent facts so the pre-check change cannot alter them, and a fix
/// must change it deliberately: the call succeeds, reports a copy or a clone, and the
/// plain, empty-record, and warm-record paths agree on the method, the reported bytes,
/// and the source length afterwards.
#[cfg(target_os = "linux")]
#[test]
fn hard_link_destination_outcome_is_pinned() {
    let methods = std::cell::RefCell::new(Vec::new());
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let dst = root.join("hard.txt");
        fs::hard_link(&src, &dst).unwrap();
        let out = clone(&src, &dst).unwrap();
        assert!(
            matches!(
                out.method,
                CowMethod::StandardCopy | CowMethod::LinuxFiclone
            ),
            "{out:?}"
        );
        let src_len = fs::read(&src).unwrap().len();
        methods.borrow_mut().push((out.method, out.bytes, src_len));
    });
    // Method, reported bytes, and the source length afterwards agree on all three
    // paths, so one path returning early with the source intact cannot go unnoticed.
    let methods = methods.into_inner();
    assert_eq!(methods.len(), 3);
    assert!(methods.iter().all(|m| *m == methods[0]), "{methods:?}");
}
