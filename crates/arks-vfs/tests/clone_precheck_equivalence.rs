//! Pins what `clone_file_cow` and `clone_file_cow_recorded` do for destinations that
//! exercise the same-file and parent-directory pre-checks, so the pre-checks can be
//! made cheaper without changing any outcome.

use arks_vfs::{CowMethod, ReflinkFallbackRecord, clone_file_cow, clone_file_cow_recorded};
use std::fs;
use std::io;
use std::path::Path;

const PAYLOAD: &[u8] = b"precheck-equivalence payload\n";

type CloneFn<'a> = &'a dyn Fn(&Path, &Path) -> io::Result<arks_vfs::CowOutcome>;

/// Which entry point a case runs through.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum PathKind {
    Plain,
    EmptyRecord,
    /// A record seeded by one clone in the same directory. `holds_pair` is whether the
    /// seed was refused and recorded (the volume refuses clones), so that later calls on
    /// the pair skip the clone attempt and copy directly.
    WarmRecord {
        holds_pair: bool,
    },
}

/// Run `case` through the plain path, the recorded path with an empty record, and the
/// recorded path with a record that already holds the pair (where the volume refuses
/// clones), each in a fresh directory.
fn each_path(case: impl Fn(&Path, CloneFn<'_>)) {
    each_path_kind(|root, _, clone| case(root, clone));
}

/// [`each_path`], also telling the case which path it runs through.
fn each_path_kind(case: impl Fn(&Path, PathKind, CloneFn<'_>)) {
    let dir = tempfile::tempdir().unwrap();
    case(dir.path(), PathKind::Plain, &|s, d| clone_file_cow(s, d));

    let dir = tempfile::tempdir().unwrap();
    let empty = ReflinkFallbackRecord::new();
    case(dir.path(), PathKind::EmptyRecord, &|s, d| {
        clone_file_cow_recorded(s, d, &empty)
    });

    let dir = tempfile::tempdir().unwrap();
    let warm = ReflinkFallbackRecord::new();
    let seed = dir.path().join("seed.bin");
    fs::write(&seed, PAYLOAD).unwrap();
    clone_file_cow_recorded(&seed, &dir.path().join("seed.out"), &warm).unwrap();
    fs::remove_file(dir.path().join("seed.out")).unwrap();
    fs::remove_file(&seed).unwrap();
    let kind = PathKind::WarmRecord {
        holds_pair: !warm.is_empty(),
    };
    case(dir.path(), kind, &|s, d| {
        clone_file_cow_recorded(s, d, &warm)
    });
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

/// A hard link to the source is the same file under another name with a different
/// canonical path. The same-file pre-check compares file identity, so the call returns
/// the same-file outcome (a copy of the source's length) without opening either name for
/// writing: the source keeps its content and both names stay links to one file (#1156).
/// Before the fix the clone path truncated the shared file on Linux. The plain,
/// empty-record, and warm-record paths must agree, and nothing is recorded.
#[test]
fn hard_link_destination_is_the_same_file_and_is_left_intact() {
    let outcomes = std::cell::RefCell::new(Vec::new());
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let dst = root.join("hard.txt");
        fs::hard_link(&src, &dst).unwrap();
        let out = clone(&src, &dst).unwrap();
        assert_eq!(out.method, CowMethod::StandardCopy, "{out:?}");
        assert_eq!(out.bytes, PAYLOAD.len() as u64);
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
        assert_eq!(fs::read(&dst).unwrap(), PAYLOAD);
        assert_same_file(&src, &dst);
        // Through another spelling of the destination as well.
        fs::create_dir(root.join("sub")).unwrap();
        let out = clone(&src, &root.join("sub/../hard.txt")).unwrap();
        assert_eq!(out.bytes, PAYLOAD.len() as u64);
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
        outcomes.borrow_mut().push(out);
    });
    let outcomes = outcomes.into_inner();
    assert_eq!(outcomes.len(), 3);
    assert!(outcomes.iter().all(|o| *o == outcomes[0]), "{outcomes:?}");
}

/// A same-file outcome adds nothing to the fallback record.
#[test]
fn hard_link_destination_records_nothing() {
    let dir = tempfile::tempdir().unwrap();
    let src = dir.path().join("a.txt");
    fs::write(&src, PAYLOAD).unwrap();
    let dst = dir.path().join("hard.txt");
    fs::hard_link(&src, &dst).unwrap();
    let record = ReflinkFallbackRecord::new();
    clone_file_cow_recorded(&src, &dst, &record).unwrap();
    assert!(record.is_empty());
    assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
}

/// A destination that is a hard link to another file (not the source) is still replaced
/// with the source's content; the identity check only stops a clone onto the source.
///
/// What happens to the other file through its own name is pinned as it is today. That is
/// a separate, pre-existing defect tracked outside this change (the other file can be
/// emptied or overwritten); a fix must change the expectation here deliberately.
#[test]
fn hard_link_destination_of_another_file_still_gets_the_source() {
    const OTHER: &[u8] = b"other";
    each_path_kind(|root, kind, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let other = root.join("other.txt");
        fs::write(&other, OTHER).unwrap();
        let dst = root.join("hard.txt");
        fs::hard_link(&other, &dst).unwrap();
        let out = clone(&src, &dst).unwrap();
        assert_eq!(out.bytes, PAYLOAD.len() as u64, "{kind:?}");
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD, "{kind:?}");
        assert_eq!(fs::read(&dst).unwrap(), PAYLOAD, "{kind:?}");
        assert_eq!(
            fs::read(&other).unwrap(),
            expected_other_after_clone(kind, out.method, OTHER),
            "{kind:?} {out:?}"
        );
    });
}

/// The other file's content after a clone onto a hard link to it, as the code behaves
/// today (see the test above).
fn expected_other_after_clone(kind: PathKind, method: CowMethod, other: &[u8]) -> Vec<u8> {
    let copied_in_place = matches!(kind, PathKind::WarmRecord { holds_pair: true });
    if cfg!(target_os = "macos") {
        // The clone path unlinks `dst` before `clonefile`, so the other file keeps its own
        // content whether the clone succeeds or is refused. A record that holds the pair
        // skips that path and `std::fs::copy` writes through the existing link.
        return if copied_in_place {
            PAYLOAD.to_vec()
        } else {
            other.to_vec()
        };
    }
    if copied_in_place || method != CowMethod::StandardCopy {
        // Copied through the existing link (record holds the pair), or cloned into the
        // shared file (Btrfs/XFS reflink, ReFS): the other file holds the source.
        PAYLOAD.to_vec()
    } else if cfg!(windows) {
        // The clone was attempted and refused. On Windows the shared file was truncated
        // and then extended to the source's length (`SetEndOfFile`, which
        // `FSCTL_DUPLICATE_EXTENTS_TO_FILE` needs) before the refusal, then the `dst` name
        // was removed and the copy created a new file: the other file is left holding that
        // many zero bytes (measured on NTFS, before and after #1156).
        vec![0; PAYLOAD.len()]
    } else {
        // The clone was attempted and refused: the shared file was truncated, the `dst`
        // name was removed, and the copy created a new file. The other file is left empty.
        Vec::new()
    }
}

/// An existing destination longer than the source ends with exactly the source's bytes,
/// and a new destination gets the source's permissions, on every path.
#[test]
fn existing_longer_destination_ends_with_exactly_the_source() {
    each_path_kind(|root, kind, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&src, fs::Permissions::from_mode(0o750)).unwrap();
        }
        let dst = root.join("long.txt");
        fs::write(&dst, vec![b'x'; PAYLOAD.len() * 3 + 4097]).unwrap();
        let out = clone(&src, &dst).unwrap();
        assert_eq!(out.bytes, PAYLOAD.len() as u64, "{kind:?}");
        assert_eq!(fs::read(&dst).unwrap(), PAYLOAD, "{kind:?} {out:?}");
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD, "{kind:?}");

        let fresh = root.join("fresh.txt");
        clone(&src, &fresh).unwrap();
        assert_eq!(fs::read(&fresh).unwrap(), PAYLOAD, "{kind:?}");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&fresh), 0o750, "{kind:?}");
        }
        assert_eq!(
            fs::metadata(&fresh).unwrap().permissions().readonly(),
            fs::metadata(&src).unwrap().permissions().readonly(),
            "{kind:?}"
        );
    });
}

/// Symlink combinations around a hard link keep their existing handling: a symlink
/// destination is replaced by a regular file, and a symlink source is recreated as a
/// symlink. In none of them is the source or a link's target emptied.
#[test]
fn symlinks_around_a_hard_link_never_empty_the_source() {
    if !symlinks_available() {
        eprintln!("skipping: cannot create symlinks here (Windows without the privilege)");
        return;
    }
    eprintln!("ran: symlink and hard-link combinations");
    each_path(|root, clone| {
        let src = root.join("a.txt");
        fs::write(&src, PAYLOAD).unwrap();
        let hard = root.join("hard.txt");
        fs::hard_link(&src, &hard).unwrap();

        // dst is a symlink to src: the link is replaced by a regular copy.
        let to_src = root.join("to_src.lnk");
        file_symlink(&src, &to_src);
        clone(&src, &to_src).unwrap();
        assert!(fs::symlink_metadata(&to_src).unwrap().file_type().is_file());
        assert_eq!(fs::read(&to_src).unwrap(), PAYLOAD);
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);

        // dst is a symlink to a hard link of src: same.
        let to_hard = root.join("to_hard.lnk");
        file_symlink(&hard, &to_hard);
        clone(&src, &to_hard).unwrap();
        assert!(
            fs::symlink_metadata(&to_hard)
                .unwrap()
                .file_type()
                .is_file()
        );
        assert_eq!(fs::read(&to_hard).unwrap(), PAYLOAD);
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
        assert_eq!(fs::read(&hard).unwrap(), PAYLOAD);

        // src is a symlink whose target is hard-linked to dst: dst becomes a symlink,
        // and the target keeps its content.
        let link_src = root.join("link_src.lnk");
        file_symlink(&src, &link_src);
        let dst = root.join("hard2.txt");
        fs::hard_link(&src, &dst).unwrap();
        clone(&link_src, &dst).unwrap();
        assert!(fs::symlink_metadata(&dst).unwrap().file_type().is_symlink());
        assert_eq!(fs::read_link(&dst).unwrap(), src);
        assert_eq!(fs::read(&src).unwrap(), PAYLOAD);
        assert_eq!(fs::read(&hard).unwrap(), PAYLOAD);
    });
}

fn file_symlink(target: &Path, link: &Path) {
    #[cfg(unix)]
    std::os::unix::fs::symlink(target, link).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_file(target, link).unwrap();
}

fn symlinks_available() -> bool {
    #[cfg(unix)]
    {
        true
    }
    #[cfg(windows)]
    {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("t"), b"t").unwrap();
        std::os::windows::fs::symlink_file(dir.path().join("t"), dir.path().join("l")).is_ok()
    }
}

/// Both names refer to one file: on Unix the same device and inode; elsewhere a write
/// through one name is seen through the other.
fn assert_same_file(a: &Path, b: &Path) {
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        let (ma, mb) = (fs::metadata(a).unwrap(), fs::metadata(b).unwrap());
        assert_eq!((ma.dev(), ma.ino()), (mb.dev(), mb.ino()));
    }
    #[cfg(not(unix))]
    {
        use std::io::Write;
        let before = fs::read(a).unwrap();
        fs::OpenOptions::new()
            .append(true)
            .open(b)
            .unwrap()
            .write_all(b"+")
            .unwrap();
        let mut expected = before.clone();
        expected.push(b'+');
        assert_eq!(fs::read(a).unwrap(), expected);
        fs::write(b, &before).unwrap();
    }
}
