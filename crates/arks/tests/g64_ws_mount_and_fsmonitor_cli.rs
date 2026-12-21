//! Gate `G64` CLI integration tests for:
//! - Default-build `arks ws vfs-probe --json` and `arks ws spawn --cow`
//! - `arks ws mount` / `arks ws unmount` (both default feature-gated honesty and `--features vfs` loopback NFSv3 probe)
//! - Native cross-OS `arks fsmonitor--daemon {start,status,query,stop}` CLI lifecycle and Linux `git` personality corpus preservation

use std::fs;
use std::path::Path;
use std::process::Command;
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, personality: &str, args: &[&str]) -> std::process::Output {
    Command::new(arks_bin())
        .current_dir(cwd)
        .env("ARKS_PERSONALITY", personality)
        .env("GIT_AUTHOR_NAME", "G64 CLI")
        .env("GIT_AUTHOR_EMAIL", "g64@example.invalid")
        .env("GIT_COMMITTER_NAME", "G64 CLI")
        .env("GIT_COMMITTER_EMAIL", "g64@example.invalid")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn seed_repo(dir: &Path) {
    let out = run_arks(dir, "arks", &["init", "-b", "main"]);
    assert!(
        out.status.success(),
        "{:?}",
        String::from_utf8_lossy(&out.stderr)
    );
    fs::create_dir_all(dir.join("pkg")).unwrap();
    fs::write(dir.join("pkg/hello.txt"), b"hello g64 cli\n").unwrap();
    let add = run_arks(dir, "arks", &["add", "."]);
    assert!(add.status.success());
    let commit = run_arks(dir, "arks", &["commit", "-m", "seed"]);
    assert!(commit.status.success());
}

/// `arks ws vfs-probe --path <dir>` probes the volume holding `<dir>`.
fn assert_vfs_probe_path_override(repo_dir: &Path, repo_root: &Path) {
    let target = TempDir::new().unwrap();
    let probe = run_arks(
        repo_dir,
        "arks",
        &[
            "ws",
            "vfs-probe",
            "--path",
            target.path().to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        probe.status.success(),
        "vfs-probe --path failed: {}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let caps: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(
        caps["cow_reflink_supported"],
        arks_vfs::probe_reflink(repo_root, target.path()).is_supported()
    );
    assert_eq!(fs::read_dir(target.path()).unwrap().count(), 0);

    // A destination that does not exist yet is probed at its nearest existing ancestor
    // and is not created.
    let missing = target.path().join("not/yet");
    let probe = run_arks(
        repo_dir,
        "arks",
        &[
            "ws",
            "vfs-probe",
            &format!("--path={}", missing.display()),
            "--json",
        ],
    );
    assert!(probe.status.success());
    let caps: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    assert_eq!(
        caps["cow_reflink_supported"],
        arks_vfs::probe_reflink(repo_root, target.path()).is_supported()
    );
    assert!(!target.path().join("not").exists());

    // tmpfs cannot clone, and neither can a clone across volumes.
    #[cfg(target_os = "linux")]
    if fs::read_to_string("/proc/self/mounts").is_ok_and(|m| {
        m.lines().any(|l| {
            l.split_whitespace().nth(1) == Some("/dev/shm")
                && l.split_whitespace().nth(2) == Some("tmpfs")
        })
    }) {
        let probe = run_arks(
            repo_dir,
            "arks",
            &["ws", "vfs-probe", "--path", "/dev/shm", "--json"],
        );
        assert!(probe.status.success());
        let caps: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
        assert_eq!(caps["cow_reflink_supported"], false);
        assert!(
            !String::from_utf8_lossy(&probe.stderr).contains("warning:"),
            "an unsupported volume is not indeterminate: {}",
            String::from_utf8_lossy(&probe.stderr)
        );

        let text = run_arks(repo_dir, "arks", &["ws", "vfs-probe", "--path", "/dev/shm"]);
        assert!(text.status.success());
        let stdout = String::from_utf8_lossy(&text.stdout);
        assert!(
            stdout.contains("CoW reflink supported: false (unsupported: "),
            "{stdout}"
        );
        assert!(!String::from_utf8_lossy(&text.stderr).contains("warning:"));
    }

    assert_vfs_probe_unwritable_destination_warns(repo_dir);

    let text = run_arks(
        repo_dir,
        "arks",
        &["ws", "vfs-probe", "--path", target.path().to_str().unwrap()],
    );
    assert!(text.status.success());
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("CoW reflink supported:") && stdout.contains("probed "),
        "{stdout}"
    );

    let no_value = run_arks(repo_dir, "arks", &["ws", "vfs-probe", "--path"]);
    assert!(!no_value.status.success());
    let unknown = run_arks(repo_dir, "arks", &["ws", "vfs-probe", "--bogus"]);
    assert!(!unknown.status.success());
}

/// A destination the probe cannot write to is reported as false with a stderr warning
/// naming the indeterminate result, and the command still exits 0.
#[cfg(unix)]
fn assert_vfs_probe_unwritable_destination_warns(repo_dir: &Path) {
    use std::os::unix::fs::PermissionsExt;

    let parent = TempDir::new().unwrap();
    let ro = parent.path().join("ro");
    fs::create_dir(&ro).unwrap();
    // Canonical form (macOS temp dirs live under a `/var` -> `/private/var` symlink).
    let ro_canonical = fs::canonicalize(&ro).unwrap();
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o555)).unwrap();
    if fs::write(ro.join("writable-check"), b"").is_ok() {
        // Running with CAP_DAC_OVERRIDE (root): permissions cannot make it unwritable.
        fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();
        eprintln!(
            "skipping unwritable --path check: a 0555 directory is still writable \
             (running as root or with CAP_DAC_OVERRIDE)"
        );
        return;
    }
    eprintln!("ran: unwritable --path check");
    let ro_arg = ro.to_str().unwrap();
    let json = run_arks(
        repo_dir,
        "arks",
        &["ws", "vfs-probe", "--path", ro_arg, "--json"],
    );
    let text = run_arks(repo_dir, "arks", &["ws", "vfs-probe", "--path", ro_arg]);
    fs::set_permissions(&ro, fs::Permissions::from_mode(0o755)).unwrap();

    assert!(json.status.success());
    let caps: serde_json::Value = serde_json::from_slice(&json.stdout).unwrap();
    assert_eq!(caps["cow_reflink_supported"], false);
    let stderr = String::from_utf8_lossy(&json.stderr);
    let reflink_warnings: Vec<&str> = stderr
        .lines()
        .filter(|l| l.starts_with("warning: reflink probe indeterminate ("))
        .collect();
    assert_eq!(reflink_warnings.len(), 1, "{stderr}");
    // `warning: reflink probe indeterminate (<src> -> <dst>): <reason>`
    let printed_dst = reflink_warnings[0]
        .split(" -> ")
        .nth(1)
        .and_then(|rest| rest.split("): ").next())
        .unwrap_or_else(|| panic!("no destination in {stderr}"));
    assert_eq!(
        fs::canonicalize(printed_dst).unwrap(),
        ro_canonical,
        "{stderr}"
    );

    assert!(text.status.success());
    let stdout = String::from_utf8_lossy(&text.stdout);
    assert!(
        stdout.contains("CoW reflink supported: false (indeterminate: "),
        "{stdout}"
    );
    let stderr = String::from_utf8_lossy(&text.stderr);
    assert_eq!(
        stderr
            .lines()
            .filter(|l| l.starts_with("warning: reflink probe indeterminate ("))
            .count(),
        1,
        "{stderr}"
    );
    assert_eq!(fs::read_dir(&ro).unwrap().count(), 0);
}

#[cfg(not(unix))]
fn assert_vfs_probe_unwritable_destination_warns(_repo_dir: &Path) {}

/// Source directory named by the text output's `probed <src> -> <dst>`.
fn probed_source(stdout: &str) -> std::path::PathBuf {
    let line = stdout
        .lines()
        .find(|l| l.starts_with("CoW reflink supported:"))
        .unwrap_or_else(|| panic!("no reflink line in {stdout}"));
    let rest = line.split("probed ").nth(1).unwrap();
    let src = rest.split(" -> ").next().unwrap();
    fs::canonicalize(src).unwrap()
}

#[test]
fn g64_cli_vfs_probe_sources_from_the_current_linked_worktree() {
    let dir = TempDir::new().unwrap();
    seed_repo(dir.path());
    let branch = run_arks(dir.path(), "arks", &["branch", "feature"]);
    assert!(
        branch.status.success(),
        "{}",
        String::from_utf8_lossy(&branch.stderr)
    );
    let wt_parent = TempDir::new().unwrap();
    let wt = wt_parent.path().join("linked");
    let add = run_arks(
        dir.path(),
        "arks",
        &["worktree", "add", wt.to_str().unwrap(), "feature"],
    );
    assert!(
        add.status.success(),
        "worktree add failed: {}",
        String::from_utf8_lossy(&add.stderr)
    );

    let from_linked = run_arks(&wt, "arks", &["ws", "vfs-probe"]);
    assert!(
        from_linked.status.success(),
        "{}",
        String::from_utf8_lossy(&from_linked.stderr)
    );
    let stdout = String::from_utf8_lossy(&from_linked.stdout);
    assert_eq!(
        probed_source(&stdout),
        fs::canonicalize(&wt).unwrap(),
        "{stdout}"
    );

    let from_primary = run_arks(dir.path(), "arks", &["ws", "vfs-probe"]);
    let stdout = String::from_utf8_lossy(&from_primary.stdout);
    assert_eq!(
        probed_source(&stdout),
        fs::canonicalize(dir.path()).unwrap(),
        "{stdout}"
    );
}

#[test]
fn g64_cli_vfs_probe_default_cow_and_mount_lifecycle() {
    let dir = TempDir::new().unwrap();
    seed_repo(dir.path());

    // 1. `arks ws vfs-probe --json` reports honest capability flags in ALL builds.
    let probe = run_arks(dir.path(), "arks", &["ws", "vfs-probe", "--json"]);
    assert!(
        probe.status.success(),
        "vfs-probe failed: {}",
        String::from_utf8_lossy(&probe.stderr)
    );
    let caps: serde_json::Value = serde_json::from_slice(&probe.stdout).unwrap();
    // Issue #1149: the field comes from a real clone attempt from the current worktree
    // into the default `ws spawn --cow` parent (sibling `.arks-workspaces/<repo>`, probed
    // at its nearest existing ancestor), never from a per-OS constant.
    let repo_root = fs::canonicalize(dir.path()).unwrap();
    let default_parent = repo_root
        .parent()
        .unwrap()
        .join(".arks-workspaces")
        .join(repo_root.file_name().unwrap());
    let default_dst = default_parent
        .ancestors()
        .find(|p| p.is_dir())
        .unwrap()
        .to_path_buf();
    assert_eq!(
        caps["cow_reflink_supported"],
        arks_vfs::probe_reflink(&repo_root, &default_dst).is_supported(),
        "vfs-probe disagrees with a real clone from {} into {}",
        repo_root.display(),
        default_dst.display()
    );
    assert_vfs_probe_path_override(dir.path(), &repo_root);
    assert_eq!(caps["fskit_signed_extension_available"], false);
    assert_eq!(caps["projfs_driver_available"], false);
    assert_eq!(caps["vfs_feature_enabled"], cfg!(feature = "vfs"));

    // 2. Default-build Tier 1B CoW workspace spawn works without `--features vfs`.
    let cow_parent = TempDir::new().unwrap();
    let cow_dir = cow_parent.path().join("cow_ws");
    let spawn = run_arks(
        dir.path(),
        "arks",
        &[
            "ws",
            "spawn",
            "cow-agent",
            "--cow",
            "--dir",
            cow_dir.to_str().unwrap(),
            "--json",
        ],
    );
    assert!(
        spawn.status.success(),
        "ws spawn --cow failed: {}",
        String::from_utf8_lossy(&spawn.stderr)
    );
    assert_eq!(
        fs::read(cow_dir.join("pkg/hello.txt")).unwrap(),
        b"hello g64 cli\n"
    );

    // 3. `arks ws mount --backend nfs --probe-only --json`:
    //    succeeds with loopback NFSv3 addr under `--features vfs`, fails closed with actionable hint without.
    let mp = dir.path().join("mnt");
    fs::create_dir_all(&mp).unwrap();
    let mount_probe = run_arks(
        dir.path(),
        "arks",
        &[
            "ws",
            "mount",
            "cow-agent",
            mp.to_str().unwrap(),
            "--backend",
            "nfs",
            "--probe-only",
            "--json",
        ],
    );
    #[cfg(feature = "vfs")]
    {
        assert!(
            mount_probe.status.success(),
            "ws mount --probe-only failed: {}",
            String::from_utf8_lossy(&mount_probe.stderr)
        );
        let mv: serde_json::Value = serde_json::from_slice(&mount_probe.stdout).unwrap();
        assert_eq!(mv["ok"], true);
        assert_eq!(mv["backend"], "nfs");
        assert!(
            mv["loopback_addr"]
                .as_str()
                .unwrap()
                .starts_with("127.0.0.1:")
        );
    }
    #[cfg(not(feature = "vfs"))]
    {
        assert!(!mount_probe.status.success());
        // `--json` failures are reported once, as the stdout envelope (#898).
        let env: serde_json::Value = serde_json::from_slice(&mount_probe.stdout).unwrap();
        assert_eq!(env["ok"], false);
        let err = env["error"]["message"].as_str().unwrap_or_default();
        assert!(
            err.contains("--features vfs"),
            "expected --features vfs hint, got: {err}"
        );
        assert!(mount_probe.stderr.is_empty());
    }
}

#[test]
fn g64_cli_fsmonitor_daemon_lifecycle_and_linux_git_oracle_guard() {
    let dir = TempDir::new().unwrap();
    seed_repo(dir.path());

    // 1. On Linux under `git` personality without `core.fsmonitor=true`, preserve stock Linux Git oracle (exit 128).
    #[cfg(target_os = "linux")]
    {
        let git_status = run_arks(dir.path(), "git", &["fsmonitor--daemon", "status"]);
        assert_eq!(git_status.status.code(), Some(128));
    }

    // 2. Under `arks` personality on ALL OSes, native cross-OS fsmonitor--daemon lifecycle works end-to-end!
    let status0 = run_arks(
        dir.path(),
        "arks",
        &["fsmonitor--daemon", "status", "--json"],
    );
    assert_eq!(status0.status.code(), Some(1));

    let start = run_arks(dir.path(), "arks", &["fsmonitor--daemon", "start"]);
    assert!(
        start.status.success(),
        "fsmonitor--daemon start failed: {}",
        String::from_utf8_lossy(&start.stderr)
    );

    let status1 = run_arks(
        dir.path(),
        "arks",
        &["fsmonitor--daemon", "status", "--json"],
    );
    assert!(
        status1.status.success(),
        "fsmonitor--daemon status failed: {}",
        String::from_utf8_lossy(&status1.stderr)
    );
    let sv: serde_json::Value = serde_json::from_slice(&status1.stdout).unwrap();
    assert_eq!(sv["running"], true);

    let q0 = run_arks(
        dir.path(),
        "arks",
        &["fsmonitor--daemon", "query", "--json"],
    );
    assert!(
        q0.status.success(),
        "fsmonitor--daemon query failed: {}",
        String::from_utf8_lossy(&q0.stderr)
    );
    let q0v: serde_json::Value = serde_json::from_slice(&q0.stdout).unwrap();
    let token = q0v["token"].as_str().unwrap().to_string();
    assert!(token.starts_with("builtin:"));

    // Mutate a tracked subdirectory file and query with the previous token.
    fs::write(dir.path().join("pkg/edited.txt"), b"updated\n").unwrap();
    let deadline = Instant::now() + Duration::from_secs(3);
    let mut saw_pkg = false;
    let mut cur_token = token;
    while Instant::now() < deadline && !saw_pkg {
        let q1 = run_arks(
            dir.path(),
            "arks",
            &["fsmonitor--daemon", "query", &cur_token, "--json"],
        );
        assert!(q1.status.success());
        let q1v: serde_json::Value = serde_json::from_slice(&q1.stdout).unwrap();
        cur_token = q1v["token"].as_str().unwrap().to_string();
        if q1v["trivial_full_rescan"] == true
            || q1v["dirty_paths"].as_array().is_some_and(|arr| {
                arr.iter()
                    .any(|v| v.as_str().is_some_and(|s| s.contains("pkg")))
            })
        {
            saw_pkg = true;
            break;
        }
        std::thread::sleep(Duration::from_millis(40));
    }
    assert!(
        saw_pkg,
        "expected fsmonitor--daemon query to detect pkg/ change"
    );

    let stop = run_arks(dir.path(), "arks", &["fsmonitor--daemon", "stop"]);
    assert!(
        stop.status.success(),
        "fsmonitor--daemon stop failed: {}",
        String::from_utf8_lossy(&stop.stderr)
    );

    let status2 = run_arks(dir.path(), "arks", &["fsmonitor--daemon", "status"]);
    assert_eq!(status2.status.code(), Some(1));
}
