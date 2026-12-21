//! `arks lock` skips arks-owned trees whose `*.lock` files are not Git locks,
//! and `kinetic disable --purge` refuses while materialized views exist.
//!
//! ADR: `.spec/adr/20261221071212-materialized-views-an-arks-owned-snapshot-directory-for.adr.md`
//! (Decision 10 prerequisite (4), Decision 12). SoT: `.spec/sot/arks.sot.md` (`lock` row).

use std::fs::{self, File};
use std::path::{Path, PathBuf};
use std::process::{Command, Output};

/// A well-formed view id: 12 + 16 lowercase hex digits.
const VIEW_ID: &str = "0190a1b2c3d4e5f60718293a4b5c";

fn run_arks(dir: &Path, args: &[&str]) -> Output {
    run_arks_env(dir, &[], args)
}

fn run_arks_env(dir: &Path, envs: &[(&str, &Path)], args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .envs(envs.iter().map(|(k, v)| (*k, *v)))
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "arks")
        .env("GIT_AUTHOR_NAME", "Lock Test")
        .env("GIT_AUTHOR_EMAIL", "locktest@example.com")
        .env("GIT_COMMITTER_NAME", "Lock Test")
        .env("GIT_COMMITTER_EMAIL", "locktest@example.com")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn describe(args: &[&str], out: &Output) -> String {
    format!(
        "arks {args:?} rc={:?}\nstdout={}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    )
}

fn ok_arks(dir: &Path, args: &[&str]) -> String {
    let out = run_arks(dir, args);
    assert!(out.status.success(), "{}", describe(args, &out));
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_repo(root: &Path) -> PathBuf {
    let repo = root.join("repo");
    fs::create_dir_all(&repo).unwrap();
    ok_arks(&repo, &["init", "-b", "main"]);
    fs::write(repo.join("a.txt"), "a\n").unwrap();
    ok_arks(&repo, &["add", "a.txt"]);
    ok_arks(&repo, &["commit", "-m", "one"]);
    repo
}

fn write(path: &Path, body: &str) {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    fs::write(path, body).unwrap();
}

fn lane_locks(repo: &Path) -> PathBuf {
    repo.join(".git/arks/kinetic/lanes/.locks")
}

/// Creates an empty lock file the way a lane lock is created and holds it.
fn hold(path: &Path) -> File {
    fs::create_dir_all(path.parent().unwrap()).unwrap();
    let f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    f.try_lock().expect("take the lock");
    f
}

/// `true` when a second open of `path` can take the lock.
fn second_holder_gets(path: &Path) -> bool {
    let f = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(path)
        .unwrap();
    let got = f.try_lock().is_ok();
    if got {
        f.unlock().unwrap();
    }
    got
}

fn view_record(repo: &Path) -> PathBuf {
    let rec = repo.join(".git/arks/views").join(VIEW_ID).join("view.json");
    write(&rec, "{\"state\":\"ready\"}\n");
    rec
}

/// The whole refusal note for a view path, as this arks prints it. It is spelled
/// out here on purpose: step (b) of the views ADR adds `arks view` and must
/// change this text (`arks_kinetic::view_path_refusal_note`) and this test.
fn view_note(remove: &Path) -> String {
    format!(
        "this arks has no `view` command, so no view can be running from it; remove `{}` by hand (a later arks: `arks view discard {VIEW_ID}`)",
        remove.display()
    )
}

/// Paths as compared: without the Windows verbatim prefix, with `/` separators.
fn norm(s: &str) -> String {
    s.trim_end().replace(r"\\?\", "").replace('\\', "/")
}

fn assert_refusal(args: &[&str], out: &Output, expected: &str) {
    assert!(!out.status.success(), "{}", describe(args, out));
    assert_eq!(
        norm(&String::from_utf8_lossy(&out.stderr)),
        norm(expected),
        "{}",
        describe(args, out)
    );
}

#[test]
fn lock_skips_views_tree_and_view_lock_files() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    let views = repo.join(".git/arks/views");
    let skipped = [
        views.join(VIEW_ID).join("git/index.lock"),
        views.join(VIEW_ID).join("git/modules/m/HEAD.lock"),
        views.join(".blobs/ab/cd.lock"),
        views.join(".store/moon/x.lock"),
        views.join(".shared/0123/node_modules/p/yarn.lock"),
    ];
    for p in &skipped {
        write(p, "");
    }
    let view_lock = lane_locks(&repo).join(format!("view-{VIEW_ID}.lock"));
    let view_meta = lane_locks(&repo).join(format!("view-{VIEW_ID}.meta"));
    write(&view_meta, "{}\n");
    let _held = hold(&view_lock);
    // A Git lock and a lane lock are still listed.
    let git_lock = repo.join(".git/refs/heads/opaque.lock");
    write(&git_lock, "opaque\n");
    let lane_lock = lane_locks(&repo).join("lane-feature.lock");
    write(&lane_lock, "");

    let inspect = ok_arks(&repo, &["lock", "inspect"]);
    assert!(inspect.contains("opaque.lock"), "{inspect}");
    assert!(inspect.contains("lane-feature.lock"), "{inspect}");
    assert!(!inspect.contains("arks/views"), "{inspect}");
    assert!(!inspect.contains("view-"), "{inspect}");

    let clear = ok_arks(&repo, &["lock", "clear", "--stale", "--force-stale"]);
    assert!(!clear.contains("view-"), "{clear}");
    assert!(!git_lock.exists() && !lane_lock.exists(), "{clear}");
    for p in &skipped {
        assert!(p.is_file(), "{} deleted:\n{clear}", p.display());
    }
    assert!(view_lock.is_file() && view_meta.is_file(), "{clear}");
    assert!(
        !second_holder_gets(&view_lock),
        "the held view lock must still exclude a second holder"
    );
}

#[test]
fn lock_clear_refuses_explicit_view_paths() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(&tmp.path().canonicalize().unwrap());
    let view_index = repo
        .join(".git/arks/views")
        .join(VIEW_ID)
        .join("git/index.lock");
    write(&view_index, "");
    let view_lock = lane_locks(&repo).join(format!("view-{VIEW_ID}.lock"));
    let _held = hold(&view_lock);
    let rel_view_lock = format!(".git/arks/kinetic/lanes/.locks/view-{VIEW_ID}.lock");
    let views = repo.join(".git/arks/views");
    let cases = [
        (
            view_index.to_str().unwrap(),
            format!(
                "error: refusing to clear {}: it belongs to materialized views under `{}`; {}",
                view_index.display(),
                views.display(),
                view_note(&views.join(VIEW_ID))
            ),
        ),
        (
            rel_view_lock.as_str(),
            format!(
                "error: refusing to clear view lock {rel_view_lock}: it holds no pid; {}",
                view_note(Path::new(&rel_view_lock))
            ),
        ),
    ];
    for (target, expected) in cases {
        let args = ["lock", "clear", "--stale", "--force-stale", target];
        assert_refusal(&args, &run_arks(&repo, &args), &expected);
    }
    assert!(view_index.is_file() && view_lock.is_file());
    assert!(!second_holder_gets(&view_lock));
}

#[test]
fn purge_refuses_while_a_view_record_exists() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(&tmp.path().canonicalize().unwrap());
    ok_arks(&repo, &["kinetic", "enable"]);
    let rec = view_record(&repo);
    let view_lock = lane_locks(&repo).join(format!("view-{VIEW_ID}.lock"));
    let held = hold(&view_lock);

    let args = ["kinetic", "disable", "--purge"];
    let dir = repo.join(".git/arks/views").join(VIEW_ID);
    assert_refusal(
        &args,
        &run_arks(&repo, &args),
        &format!(
            "error: invalid operation: refusing to purge Kinetic state: `{}` is a materialized view record (1 in all); {}",
            dir.display(),
            view_note(&dir)
        ),
    );
    assert!(rec.is_file());
    assert!(view_lock.is_file(), "refusal must not purge the lock dir");
    assert!(!second_holder_gets(&view_lock));
    assert!(
        repo.join(".git/arks/kinetic/format").is_file(),
        "refusal must leave Kinetic state as it was"
    );
    let status = ok_arks(&repo, &["kinetic", "status"]);
    assert!(status.to_lowercase().contains("enabled"), "{status}");

    // Once the view is gone (as `view discard` will do), the purge proceeds.
    drop(held);
    fs::remove_dir_all(repo.join(".git/arks/views").join(VIEW_ID)).unwrap();
    fs::remove_file(&view_lock).unwrap();
    ok_arks(&repo, &args);
    assert!(!repo.join(".git/arks/kinetic").exists());
}

/// The two windows of Decision 12 in which a view lock is held with no record:
/// `view create` has made `arks/views/<id>/` but not yet written the record,
/// and `view discard` has removed the record but not yet unlinked the lock.
#[test]
fn purge_refuses_while_a_view_may_be_in_progress() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(&tmp.path().canonicalize().unwrap());
    ok_arks(&repo, &["kinetic", "enable"]);
    let view_dir = repo.join(".git/arks/views").join(VIEW_ID);
    let view_lock = lane_locks(&repo).join(format!("view-{VIEW_ID}.lock"));
    let args = ["kinetic", "disable", "--purge"];
    let refused = |what: &str, evidence: &Path, all: usize| {
        assert_refusal(
            &args,
            &run_arks(&repo, &args),
            &format!(
                "error: invalid operation: refusing to purge Kinetic state: `{}` is a materialized view in progress or left over ({all} in all); {}",
                evidence.display(),
                view_note(evidence)
            ),
        );
        assert!(
            repo.join(".git/arks/kinetic/format").is_file(),
            "{what}: refusal must leave Kinetic state as it was"
        );
    };

    // `view create`: the lock is held and the directory exists, no record yet.
    let held = hold(&view_lock);
    fs::create_dir_all(view_dir.join("git")).unwrap();
    refused("create window", &view_dir, 2);
    assert!(view_lock.is_file() && !second_holder_gets(&view_lock));

    // `view discard`: the record and directory are gone, the lock is still held.
    fs::remove_dir_all(&view_dir).unwrap();
    refused("discard window", &view_lock, 1);
    assert!(view_lock.is_file() && !second_holder_gets(&view_lock));

    // Left over: an id directory without a record and no lock.
    drop(held);
    fs::remove_file(&view_lock).unwrap();
    fs::create_dir_all(&view_dir).unwrap();
    refused("left-over directory", &view_dir, 1);

    fs::remove_dir(&view_dir).unwrap();
    ok_arks(&repo, &args);
    assert!(!repo.join(".git/arks/kinetic").exists());
}

#[test]
fn purge_without_views_works_as_before() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    ok_arks(&repo, &["kinetic", "enable"]);
    // Non-view directories under arks/views/ and look-alike lock names do not
    // block the purge; the directories survive it.
    let blob = repo.join(".git/arks/views/.blobs/ab/cdef");
    write(&blob, "x");
    let not_a_view = repo.join(".git/arks/views/not-a-view");
    fs::create_dir_all(&not_a_view).unwrap();
    write(&lane_locks(&repo).join("lane-view-x.lock"), "");
    write(
        &lane_locks(&repo).join(format!("view-{VIEW_ID}.meta")),
        "{}\n",
    );
    let out = ok_arks(&repo, &["kinetic", "disable", "--purge", "--json"]);
    let v: serde_json::Value = serde_json::from_str(&out).unwrap();
    assert_eq!(v["purged"], true, "{out}");
    assert!(!repo.join(".git/arks/kinetic").exists());
    assert!(blob.is_file() && not_a_view.is_dir());
}

#[test]
fn lock_skips_the_share_cache_store() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(tmp.path());
    // `ws spawn --share-cache` stores shared trees under arks/cache/<repo-key>/;
    // packages ship lock files that are data, not Git locks.
    let store = repo.join(".git/arks/cache/0123456789abcdef");
    let cargo_lock = store.join(".cargo/registry/src/idx/serde-1.0.0/Cargo.lock");
    let yarn_lock = store.join("node_modules/left-pad/yarn.lock");
    write(
        &cargo_lock,
        "# This file is automatically @generated by Cargo.\nversion = 3\n",
    );
    write(&yarn_lock, "# yarn lockfile v1\n");
    let git_lock = repo.join(".git/refs/heads/opaque.lock");
    write(&git_lock, "opaque\n");

    let inspect = ok_arks(&repo, &["lock", "inspect"]);
    assert!(inspect.contains("opaque.lock"), "{inspect}");
    assert!(!inspect.contains("arks/cache"), "{inspect}");

    let clear = ok_arks(&repo, &["lock", "clear", "--stale", "--force-stale"]);
    assert!(!git_lock.exists(), "{clear}");
    assert!(cargo_lock.is_file() && yarn_lock.is_file(), "{clear}");

    let args = [
        "lock",
        "clear",
        "--stale",
        "--force-stale",
        yarn_lock.to_str().unwrap(),
    ];
    let out = run_arks(&repo, &args);
    assert!(!out.status.success(), "{}", describe(&args, &out));
    assert!(yarn_lock.is_file());
}

/// Lock files that `lock inspect` must report, wherever it is run from, and the
/// ones it must skip. Paths are relative to the common directory.
const LISTED: [&str; 5] = [
    "refs/heads/arks/views/x.lock",
    "worktrees/lw/index.lock",
    "worktrees/lw/arks/views/y.lock",
    "arksx/views/z.lock",
    "arks/kinetic/lanes/.locks/lane-view-x.lock",
];
const SKIPPED: [&str; 3] = [
    "arks/views/0190a1b2c3d4e5f60718293a4b5c/index.lock",
    "arks/cache/k/Cargo.lock",
    "arks/kinetic/lanes/.locks/view-0190a1b2c3d4e5f60718293a4b5c.lock",
];

/// A repository with a linked worktree `lw` and the lock files above.
fn repo_with_linked_worktree(root: &Path) -> (PathBuf, PathBuf) {
    let repo = init_repo(root);
    ok_arks(&repo, &["worktree", "add", "../lw", "-b", "lwb"]);
    let common = repo.join(".git");
    for rel in LISTED.iter().chain(SKIPPED.iter()) {
        write(&common.join(rel), "");
    }
    (repo, root.join("lw"))
}

fn assert_inspect(what: &str, out: &Output) {
    // Windows prints `\` separators; the expected names use `/`.
    let stdout = String::from_utf8_lossy(&out.stdout).replace('\\', "/");
    assert!(
        out.status.success(),
        "{what}: {}",
        describe(&["lock", "inspect"], out)
    );
    for rel in LISTED {
        assert!(
            stdout.contains(rel),
            "{what}: `{rel}` not listed:\n{stdout}"
        );
    }
    for rel in SKIPPED {
        assert!(!stdout.contains(rel), "{what}: `{rel}` listed:\n{stdout}");
    }
}

#[test]
fn lock_skips_from_linked_worktree_and_git_dir_env() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (repo, lw) = repo_with_linked_worktree(&root);
    assert_inspect("main worktree", &run_arks(&repo, &["lock", "inspect"]));
    assert_inspect("linked worktree", &run_arks(&lw, &["lock", "inspect"]));
    let common = repo.join(".git");
    let git_dir = common.join("worktrees/lw");
    let out = run_arks_env(
        &lw,
        &[
            ("GIT_DIR", git_dir.as_path()),
            ("GIT_COMMON_DIR", common.as_path()),
            ("GIT_WORK_TREE", lw.as_path()),
        ],
        &["lock", "inspect"],
    );
    assert_inspect("GIT_DIR + GIT_COMMON_DIR", &out);
}

#[cfg(unix)]
#[test]
fn lock_skips_through_a_symlinked_git_dir() {
    let tmp = tempfile::tempdir().unwrap();
    let root = tmp.path().canonicalize().unwrap();
    let (repo, _lw) = repo_with_linked_worktree(&root);
    let real = root.join("realgit");
    fs::rename(repo.join(".git"), &real).unwrap();
    std::os::unix::fs::symlink(&real, repo.join(".git")).unwrap();
    let out = run_arks(&repo, &["lock", "inspect"]);
    let stdout = String::from_utf8_lossy(&out.stdout);
    assert!(
        out.status.success(),
        "{}",
        describe(&["lock", "inspect"], &out)
    );
    for rel in LISTED {
        assert!(stdout.contains(rel), "`{rel}` not listed:\n{stdout}");
    }
    for rel in SKIPPED {
        assert!(!stdout.contains(rel), "`{rel}` listed:\n{stdout}");
    }
}

/// A `view-*.lock` that is a symlink resolves outside the lanes lock directory;
/// `lock clear <path>` judges it by its name there and refuses.
#[cfg(unix)]
#[test]
fn lock_clear_refuses_a_symlinked_view_lock() {
    let tmp = tempfile::tempdir().unwrap();
    let repo = init_repo(&tmp.path().canonicalize().unwrap());
    let outside = tmp.path().join("elsewhere.lock");
    write(&outside, "");
    let link = lane_locks(&repo).join(format!("view-{VIEW_ID}.lock"));
    fs::create_dir_all(link.parent().unwrap()).unwrap();
    std::os::unix::fs::symlink(&outside, &link).unwrap();
    let rel = format!(".git/arks/kinetic/lanes/.locks/view-{VIEW_ID}.lock");
    for target in [link.to_str().unwrap(), rel.as_str()] {
        let args = ["lock", "clear", "--stale", "--force-stale", target];
        let expected = format!(
            "error: refusing to clear view lock {target}: it holds no pid; {}",
            view_note(Path::new(target))
        );
        assert_refusal(&args, &run_arks(&repo, &args), &expected);
    }
    assert!(link.symlink_metadata().is_ok() && outside.is_file());
}
