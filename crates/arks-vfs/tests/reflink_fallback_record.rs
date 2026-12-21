//! `clone_file_cow_recorded` remembers refused clones per (source device, destination
//! device) pair (issue #1150): only real, volume-level refusals are recorded, a recorded
//! pair does not suppress clone attempts on other pairs, and results match
//! `clone_file_cow`.

use arks_vfs::{ReflinkFallbackRecord, clone_file_cow, clone_file_cow_recorded};
#[cfg(any(target_os = "linux", target_os = "windows"))]
use arks_vfs::{ReflinkProbe, probe_reflink, reflink_device_pair};
use std::fs;
use std::path::Path;

/// Directory on the build volume (the target directory), not a possibly-tmpfs `/tmp`.
fn disk_tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// Whether a refused clone within these directories should record its pair, derived
/// from the refusal code the probe reports (it uses the same primitive): `Some(true)`
/// for volume-level codes, `Some(false)` when the probe does not report a refusal or the
/// code is per-file (Linux `EINVAL`/`EPERM`, Windows 87), and `None` for Windows 50
/// (`ERROR_NOT_SUPPORTED`), which is recorded only when the volume does not advertise
/// block refcounting, a flag this test does not read. Callers probe one directory, so
/// `EXDEV` (recorded only across different device ids) does not apply.
#[cfg(any(target_os = "linux", target_os = "windows"))]
fn pair_refusal_expected(src_dir: &Path, dst_dir: &Path) -> Option<bool> {
    let ReflinkProbe::Unsupported { reason } = probe_reflink(src_dir, dst_dir) else {
        return Some(false);
    };
    let has = |codes: &[&str]| codes.iter().any(|c| reason.contains(c));
    if cfg!(windows) {
        if has(&["(os error 1)", "(os error 17)"]) {
            Some(true)
        } else if has(&["(os error 50)"]) {
            None
        } else {
            Some(false)
        }
    } else {
        // EOPNOTSUPP 95, ENOTTY 25, ENOSYS 38.
        Some(has(&["(os error 95)", "(os error 25)", "(os error 38)"]))
    }
}

#[test]
fn same_source_and_destination_records_nothing() {
    let dir = disk_tempdir();
    let src = dir.path().join("same.bin");
    fs::write(&src, vec![7u8; 8192]).unwrap();
    let record = ReflinkFallbackRecord::new();

    let out = clone_file_cow_recorded(&src, &src, &record).unwrap();
    assert_eq!(out.bytes, 8192);
    assert_eq!(fs::read(&src).unwrap(), vec![7u8; 8192]);
    let dot_path = dir.path().join(".").join("same.bin");
    clone_file_cow_recorded(&src, &dot_path, &record).unwrap();
    assert!(
        record.is_empty(),
        "no clone was attempted, nothing to record"
    );
}

#[cfg(unix)]
#[test]
fn symlink_source_records_nothing() {
    let dir = disk_tempdir();
    fs::write(dir.path().join("target.txt"), b"t").unwrap();
    let link = dir.path().join("link");
    std::os::unix::fs::symlink("target.txt", &link).unwrap();
    let record = ReflinkFallbackRecord::new();

    let dst = dir.path().join("copy/link");
    clone_file_cow_recorded(&link, &dst, &record).unwrap();
    assert!(fs::symlink_metadata(&dst).unwrap().file_type().is_symlink());
    assert!(record.is_empty());
}

#[cfg(target_os = "linux")]
#[test]
fn linux_refused_clone_records_exactly_the_pair_and_keeps_copying_correctly() {
    use std::os::unix::fs::PermissionsExt;

    let dir = disk_tempdir();
    if pair_refusal_expected(dir.path(), dir.path()) != Some(true) {
        eprintln!("skipping: the test volume clones files or refuses per file");
        return;
    }
    let record = ReflinkFallbackRecord::new();

    let first = dir.path().join("first.bin");
    let payload: Vec<u8> = (0..100_000u32).map(|i| (i % 253) as u8).collect();
    fs::write(&first, &payload).unwrap();
    fs::set_permissions(&first, fs::Permissions::from_mode(0o640)).unwrap();
    let first_dst = dir.path().join("out/first.bin");
    let out = clone_file_cow_recorded(&first, &first_dst, &record).unwrap();
    assert_eq!(out.bytes, payload.len() as u64);
    assert_eq!(fs::read(&first_dst).unwrap(), payload);
    assert_eq!(
        fs::metadata(&first_dst).unwrap().permissions().mode() & 0o777,
        0o640
    );

    let (src_dev, dst_dev) = reflink_device_pair(&first, &first_dst).unwrap();
    assert_eq!(record.len(), 1);
    assert!(record.contains(&src_dev, &dst_dev));

    let second = dir.path().join("second.bin");
    fs::write(&second, b"second payload\n").unwrap();
    let second_dst = dir.path().join("out/second.bin");
    clone_file_cow_recorded(&second, &second_dst, &record).unwrap();
    assert_eq!(fs::read(&second_dst).unwrap(), b"second payload\n");
    assert_eq!(record.len(), 1);
}

#[cfg(target_os = "linux")]
#[test]
fn linux_recorded_pair_does_not_suppress_another_pair() {
    use std::os::unix::fs::MetadataExt;

    let shm_is_tmpfs = fs::read_to_string("/proc/self/mounts").is_ok_and(|m| {
        m.lines().any(|l| {
            let mut f = l.split_whitespace();
            matches!(
                (f.next(), f.next(), f.next()),
                (_, Some("/dev/shm"), Some("tmpfs"))
            )
        })
    });
    if !shm_is_tmpfs {
        eprintln!("skipping: /dev/shm is not a tmpfs mount");
        return;
    }
    let Ok(shm) = tempfile::tempdir_in("/dev/shm") else {
        eprintln!("skipping: cannot create a directory in /dev/shm");
        return;
    };
    let disk = disk_tempdir();
    if fs::metadata(disk.path()).unwrap().dev() == fs::metadata(shm.path()).unwrap().dev() {
        eprintln!("skipping: the target directory shares a device with /dev/shm");
        return;
    }
    let record = ReflinkFallbackRecord::new();
    let src = disk.path().join("src.bin");
    fs::write(&src, vec![3u8; 32 * 1024]).unwrap();

    let disk_dst = disk.path().join("disk-copy.bin");
    clone_file_cow_recorded(&src, &disk_dst, &record).unwrap();
    let disk_pair = reflink_device_pair(&src, &disk_dst).unwrap();
    let disk_recorded = pair_refusal_expected(disk.path(), disk.path()) == Some(true);
    assert_eq!(record.contains(&disk_pair.0, &disk_pair.1), disk_recorded);

    // The cross-device pair is new: a clone must still be attempted (and refused with
    // EXDEV), which is what adds the second pair.
    let shm_dst = shm.path().join("shm-copy.bin");
    clone_file_cow_recorded(&src, &shm_dst, &record).unwrap();
    assert_eq!(fs::read(&shm_dst).unwrap(), vec![3u8; 32 * 1024]);
    let shm_pair = reflink_device_pair(&src, &shm_dst).unwrap();
    assert_ne!(shm_pair, disk_pair);
    assert!(record.contains(&shm_pair.0, &shm_pair.1));
    assert_eq!(record.len(), usize::from(disk_recorded) + 1);
}

/// `clone_file_cow_recorded` with a record (fresh, then already populated) gives the same
/// outcome and bytes as `clone_file_cow`.
#[test]
fn recorded_and_plain_clone_agree() {
    let dir = disk_tempdir();
    let record = ReflinkFallbackRecord::new();

    let check = |name: &str, payload: &[u8], prepare_dst: &dyn Fn(&Path)| {
        let src = dir.path().join(format!("{name}.src"));
        fs::write(&src, payload).unwrap();
        #[cfg(unix)]
        if name.ends_with("-exec") {
            use std::os::unix::fs::PermissionsExt;
            fs::set_permissions(&src, fs::Permissions::from_mode(0o755)).unwrap();
        }
        let plain_dst = dir.path().join(format!("plain/{name}"));
        let recorded_dst = dir.path().join(format!("recorded/{name}"));
        fs::create_dir_all(plain_dst.parent().unwrap()).unwrap();
        fs::create_dir_all(recorded_dst.parent().unwrap()).unwrap();
        prepare_dst(&plain_dst);
        prepare_dst(&recorded_dst);

        let plain = clone_file_cow(&src, &plain_dst).unwrap();
        let recorded = clone_file_cow_recorded(&src, &recorded_dst, &record).unwrap();
        assert_eq!(plain, recorded, "{name}");
        assert_eq!(fs::read(&plain_dst).unwrap(), payload, "{name}");
        assert_eq!(fs::read(&recorded_dst).unwrap(), payload, "{name}");
        assert!(
            !fs::symlink_metadata(&recorded_dst)
                .unwrap()
                .file_type()
                .is_symlink(),
            "{name}"
        );
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = |p: &Path| fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&plain_dst), mode(&recorded_dst), "{name}");
        }
    };

    let none = |_: &Path| {};
    // Run twice so the second round goes through a populated record where applicable.
    for round in 0..2 {
        let r = format!("r{round}");
        check(&format!("{r}-regular"), &vec![1u8; 70_000], &none);
        check(&format!("{r}-empty"), b"", &none);
        check(&format!("{r}-exec"), b"#!/bin/sh\necho ok\n", &none);
        check(&format!("{r}-existing"), b"new contents", &|p: &Path| {
            fs::write(p, b"old contents that are longer").unwrap()
        });
        #[cfg(unix)]
        {
            let decoy = dir.path().join(format!("{r}-decoy"));
            fs::write(&decoy, b"decoy must survive").unwrap();
            let decoy_for = decoy.clone();
            check(
                &format!("{r}-dst-symlink"),
                b"replaces the link",
                &move |p: &Path| std::os::unix::fs::symlink(&decoy_for, p).unwrap(),
            );
            assert_eq!(fs::read(&decoy).unwrap(), b"decoy must survive");
        }
    }
}

#[cfg(target_os = "windows")]
#[test]
fn windows_empty_file_records_nothing_and_refused_volume_records_pair() {
    let dir = disk_tempdir();
    let record = ReflinkFallbackRecord::new();

    let empty = dir.path().join("empty.bin");
    fs::write(&empty, b"").unwrap();
    clone_file_cow_recorded(&empty, &dir.path().join("empty-copy.bin"), &record).unwrap();
    assert!(record.is_empty(), "no clone is attempted for an empty file");

    let expected = pair_refusal_expected(dir.path(), dir.path());
    if expected == Some(false) {
        eprintln!("skipping: the test volume clones files (ReFS) or refuses per file");
        return;
    }
    let src = dir.path().join("data.bin");
    fs::write(&src, vec![9u8; 64 * 1024]).unwrap();
    let dst = dir.path().join("data-copy.bin");
    clone_file_cow_recorded(&src, &dst, &record).unwrap();
    assert_eq!(fs::read(&dst).unwrap(), vec![9u8; 64 * 1024]);
    let (s, d) = reflink_device_pair(&src, &dst).unwrap();
    match expected {
        // Error 50: recorded only without block refcounting, so 0 or exactly this pair.
        None => assert!(
            record.is_empty() || (record.len() == 1 && record.contains(&s, &d)),
            "unexpected pairs: {}",
            record.len()
        ),
        _ => {
            assert_eq!(record.len(), 1);
            assert!(record.contains(&s, &d));
        }
    }
}
