//! `probe_reflink` reports what the OS clone primitive actually does on the probed
//! volumes (issue #1149): it must agree with `clone_file_cow`, leave no files behind,
//! and fail closed when it cannot run.

use arks_vfs::{
    CowMethod, ReflinkProbe, clone_file_cow, probe_platform_vfs_capabilities_at,
    probe_platform_vfs_capabilities_with_reflink, probe_reflink,
};
use std::fs;
use std::path::{Path, PathBuf};

fn entries(dir: &Path) -> Vec<PathBuf> {
    let mut v: Vec<PathBuf> = fs::read_dir(dir)
        .unwrap()
        .map(|e| e.unwrap().path())
        .collect();
    v.sort();
    v
}

/// Directory on the build volume (the target directory), not a possibly-tmpfs `/tmp`.
fn disk_tempdir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

/// Whether `clone_file_cow` clones (rather than copies) a non-empty file from
/// `src_dir` into `dst_dir`. Uses a scratch subdirectory so the probe dirs stay clean.
fn clone_file_cow_clones(src_dir: &Path, dst_dir: &Path) -> bool {
    let src_scratch = tempfile::tempdir_in(src_dir).unwrap();
    let dst_scratch = tempfile::tempdir_in(dst_dir).unwrap();
    let src = src_scratch.path().join("payload.bin");
    fs::write(&src, vec![0x5au8; 64 * 1024]).unwrap();
    let out = clone_file_cow(&src, &dst_scratch.path().join("payload.bin")).unwrap();
    out.method != CowMethod::StandardCopy
}

#[test]
fn probe_agrees_with_clone_file_cow_and_leaves_no_files() {
    let root = disk_tempdir();
    let src_dir = root.path().join("src");
    let dst_dir = root.path().join("dst");
    fs::create_dir(&src_dir).unwrap();
    fs::create_dir(&dst_dir).unwrap();

    for (a, b) in [(&src_dir, &dst_dir), (&src_dir, &src_dir)] {
        let probe = probe_reflink(a, b);
        assert!(
            !matches!(probe, ReflinkProbe::Indeterminate { .. }),
            "probe could not run on writable directories: {probe:?}"
        );
        assert!(entries(a).is_empty(), "probe left files in {}", a.display());
        assert!(entries(b).is_empty(), "probe left files in {}", b.display());

        let cloned = clone_file_cow_clones(a, b);
        assert_eq!(
            probe.is_supported(),
            cloned,
            "probe {probe:?} disagrees with clone_file_cow (cloned={cloned})"
        );
        assert_eq!(
            probe_platform_vfs_capabilities_at(a, b).cow_reflink_supported,
            cloned
        );
    }
}

#[cfg(any(target_os = "linux", target_os = "macos", target_os = "windows"))]
#[test]
fn capabilities_take_reflink_from_the_given_probe_and_fail_closed() {
    let supported = ReflinkProbe::Supported {
        method: CowMethod::LinuxFiclone,
    };
    assert!(probe_platform_vfs_capabilities_with_reflink(&supported).cow_reflink_supported);
    for probe in [
        ReflinkProbe::Unsupported {
            reason: "refused".into(),
        },
        ReflinkProbe::Indeterminate {
            reason: "cannot run".into(),
        },
    ] {
        assert!(!probe_platform_vfs_capabilities_with_reflink(&probe).cow_reflink_supported);
    }
}

#[test]
fn missing_destination_is_indeterminate_and_leaves_no_files() {
    let root = disk_tempdir();
    let src_dir = root.path().join("src");
    fs::create_dir(&src_dir).unwrap();
    let missing = root.path().join("does-not-exist");

    let probe = probe_reflink(&src_dir, &missing);
    assert!(
        matches!(probe, ReflinkProbe::Indeterminate { .. }),
        "{probe:?}"
    );
    assert!(!probe.is_supported());
    assert!(entries(&src_dir).is_empty());
    assert!(!missing.exists());

    let probe = probe_reflink(&missing, &src_dir);
    assert!(
        matches!(probe, ReflinkProbe::Indeterminate { .. }),
        "{probe:?}"
    );
    assert!(entries(&src_dir).is_empty());

    // A file where a directory is expected is not followed or replaced.
    let file = root.path().join("plain.txt");
    fs::write(&file, b"keep").unwrap();
    let probe = probe_reflink(&src_dir, &file);
    assert!(
        matches!(probe, ReflinkProbe::Indeterminate { .. }),
        "{probe:?}"
    );
    assert_eq!(fs::read(&file).unwrap(), b"keep");
    assert!(entries(&src_dir).is_empty());
}

#[cfg(unix)]
#[test]
fn unwritable_destination_is_indeterminate_and_leaves_no_files() {
    use std::os::unix::fs::PermissionsExt;

    let root = disk_tempdir();
    let src_dir = root.path().join("src");
    let dst_dir = root.path().join("ro");
    fs::create_dir(&src_dir).unwrap();
    fs::create_dir(&dst_dir).unwrap();
    fs::set_permissions(&dst_dir, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(dst_dir.join("writable-check"), b"").is_ok() {
        // Running with CAP_DAC_OVERRIDE (root): permissions cannot make it unwritable.
        fs::set_permissions(&dst_dir, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!(
            "skipping: a 0555 directory is still writable (running as root or with \
             CAP_DAC_OVERRIDE)"
        );
        return;
    }
    eprintln!("ran: unwritable destination check");

    let probe = probe_reflink(&src_dir, &dst_dir);
    fs::set_permissions(&dst_dir, fs::Permissions::from_mode(0o755)).unwrap();
    assert!(
        matches!(probe, ReflinkProbe::Indeterminate { .. }),
        "{probe:?}"
    );
    assert!(!probe.is_supported());
    assert!(
        entries(&src_dir).is_empty(),
        "source probe file left behind"
    );
    assert!(entries(&dst_dir).is_empty());
}

#[test]
fn concurrent_probes_do_not_collide() {
    let root = disk_tempdir();
    let dir = root.path().to_path_buf();
    let results: Vec<ReflinkProbe> = std::thread::scope(|s| {
        let handles: Vec<_> = (0..8)
            .map(|_| s.spawn(|| probe_reflink(&dir, &dir)))
            .collect();
        handles.into_iter().map(|h| h.join().unwrap()).collect()
    });
    for probe in &results {
        assert!(
            !matches!(probe, ReflinkProbe::Indeterminate { .. }),
            "{probe:?}"
        );
        assert_eq!(probe.is_supported(), results[0].is_supported());
    }
    assert!(entries(&dir).is_empty());
}

#[cfg(target_os = "linux")]
fn dev_shm_is_tmpfs() -> bool {
    fs::read_to_string("/proc/self/mounts").is_ok_and(|mounts| {
        mounts.lines().any(|line| {
            let mut fields = line.split_whitespace();
            matches!(
                (fields.next(), fields.next(), fields.next()),
                (_, Some("/dev/shm"), Some("tmpfs"))
            )
        })
    })
}

#[cfg(target_os = "linux")]
#[test]
fn linux_tmpfs_and_cross_device_report_unsupported() {
    use std::os::unix::fs::MetadataExt;

    if !dev_shm_is_tmpfs() {
        eprintln!("skipping: /dev/shm is not a tmpfs mount on this host");
        return;
    }
    let shm = match tempfile::tempdir_in("/dev/shm") {
        Ok(d) => d,
        Err(err) => {
            eprintln!("skipping: cannot create a directory in /dev/shm: {err}");
            return;
        }
    };

    let probe = probe_reflink(shm.path(), shm.path());
    assert!(
        matches!(probe, ReflinkProbe::Unsupported { .. }),
        "tmpfs cannot clone files: {probe:?}"
    );
    assert!(entries(shm.path()).is_empty());

    let disk = disk_tempdir();
    let disk_dev = fs::metadata(disk.path()).unwrap().dev();
    let shm_dev = fs::metadata(shm.path()).unwrap().dev();
    if disk_dev == shm_dev {
        eprintln!("skipping cross-device part: target dir shares a device with /dev/shm");
        return;
    }
    for (a, b) in [(disk.path(), shm.path()), (shm.path(), disk.path())] {
        let probe = probe_reflink(a, b);
        assert!(
            matches!(probe, ReflinkProbe::Unsupported { .. }),
            "cross-device clone cannot succeed: {probe:?}"
        );
        assert!(entries(a).is_empty());
        assert!(entries(b).is_empty());
    }
}
