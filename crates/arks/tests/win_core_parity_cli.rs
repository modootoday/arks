//! Cross-platform & Windows host parity tests for L-core fixes:
//! - `init` creates `.git/info/exclude`, `objects/{info,pack}`, `hooks/`, `description`, and OS `core.filemode`
//! - `submodule` escapes Windows backslash paths cleanly for `.git/config` / `foreach` / `update --init`
//! - `worktree` omits `//?/` verbatim prefixes and handles CRLF + `.gitignore` + gitlinks in `remove`
//! - `checkout` / `restore` / `status` materialize symlinks, emit `'T'` typechanges, and honor `core.autocrlf`

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Core Parity")
        .env("GIT_AUTHOR_EMAIL", "core-parity@example.com")
        .env("GIT_COMMITTER_NAME", "Core Parity")
        .env("GIT_COMMITTER_EMAIL", "core-parity@example.com");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn assert_ok(out: &Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed ({:?})\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn try_symlink(target: &str, link: &Path) -> bool {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link).is_ok()
    }
    #[cfg(windows)]
    {
        match std::os::windows::fs::symlink_file(target, link) {
            Ok(()) => true,
            Err(e)
                if e.kind() == std::io::ErrorKind::PermissionDenied
                    || e.raw_os_error() == Some(1314) =>
            {
                false
            }
            Err(e) => panic!("unexpected symlink_file error: {e}"),
        }
    }
}

#[test]
fn init_creates_info_exclude_and_standard_dirs_without_system_templates() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("init-repo");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(
        &run_arks(
            &repo,
            &["init", "-q", "-b", "main"],
            &[("GIT_TEMPLATE_DIR", "")],
        ),
        "init",
    );

    assert!(repo.join(".git/info").is_dir());
    assert!(repo.join(".git/info/exclude").is_file());
    assert!(repo.join(".git/objects/info").is_dir());
    assert!(repo.join(".git/objects/pack").is_dir());
    assert!(repo.join(".git/hooks").is_dir());
    assert!(repo.join(".git/description").is_file());

    let cfg = fs::read_to_string(repo.join(".git/config")).unwrap();
    let expected_fm = if cfg!(unix) {
        "filemode = true"
    } else {
        "filemode = false"
    };
    assert!(
        cfg.contains(expected_fm),
        "expected `{expected_fm}` in .git/config:\n{cfg}"
    );

    fs::write(repo.join(".git/info/exclude"), "*.localtmp\n").unwrap();
    fs::write(repo.join("scratch.localtmp"), "ignored\n").unwrap();
    let st = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status",
    );
    assert!(
        !st.contains("scratch.localtmp"),
        "info/exclude must ignore scratch.localtmp, got: {st:?}"
    );
}

#[test]
fn submodule_backslash_url_roundtrip_and_foreach_and_update_init() {
    let tmp = TempDir::new().unwrap();
    let sub_src = tmp.path().join("sub-src");
    let sup = tmp.path().join("super");
    let sup_clone = tmp.path().join("super-clone");
    fs::create_dir_all(&sub_src).unwrap();
    fs::create_dir_all(&sup).unwrap();

    assert_ok(
        &run_arks(&sub_src, &["init", "-q", "-b", "main"], &[]),
        "sub init",
    );
    fs::write(sub_src.join("lib.txt"), "hello-sub\n").unwrap();
    assert_ok(&run_arks(&sub_src, &["add", "lib.txt"], &[]), "sub add");
    assert_ok(
        &run_arks(&sub_src, &["commit", "-m", "init sub"], &[]),
        "sub commit",
    );

    assert_ok(
        &run_arks(&sup, &["init", "-q", "-b", "main"], &[]),
        "super init",
    );
    fs::write(sup.join("README.md"), "super\n").unwrap();
    assert_ok(&run_arks(&sup, &["add", "README.md"], &[]), "super add");
    assert_ok(
        &run_arks(&sup, &["commit", "-m", "init super"], &[]),
        "super commit",
    );

    let sub_url = sub_src.to_string_lossy().into_owned();
    assert_ok(
        &run_arks(
            &sup,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                &sub_url,
                "libs/sub",
            ],
            &[],
        ),
        "submodule add",
    );

    let cfg_text = fs::read_to_string(sup.join(".git/config")).unwrap();
    let parsed = arks_config::parse_config_text(&cfg_text)
        .expect(".git/config written by submodule add must parse cleanly");
    assert!(
        parsed.iter().any(|e| e.key == "submodule.libs/sub.url"),
        "expected submodule.libs/sub.url in parsed config:\n{cfg_text}"
    );

    assert_ok(
        &run_arks(&sup, &["commit", "-m", "add submodule"], &[]),
        "commit sub",
    );
    let foreach_out = assert_ok(
        &run_arks(&sup, &["submodule", "foreach", "echo mod=$name"], &[]),
        "submodule foreach",
    );
    assert!(
        foreach_out.contains("mod=libs/sub"),
        "expected foreach output to contain `mod=libs/sub`, got: {foreach_out:?}"
    );

    let sup_url = sup.to_string_lossy().into_owned();
    assert_ok(
        &run_arks(
            tmp.path(),
            &["clone", &sup_url, &sup_clone.to_string_lossy()],
            &[],
        ),
        "clone super",
    );
    assert_ok(
        &run_arks(
            &sup_clone,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "update",
                "--init",
            ],
            &[],
        ),
        "submodule update --init",
    );
    assert_eq!(
        fs::read_to_string(sup_clone.join("libs/sub/lib.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "hello-sub\n"
    );
    let sub_st = assert_ok(
        &run_arks(
            &sup_clone.join("libs/sub"),
            &["status", "--porcelain=v1"],
            &[],
        ),
        "sub status clean",
    );
    assert!(
        sub_st.is_empty(),
        "expected clean submodule status, got: {sub_st:?}"
    );
}

#[test]
fn worktree_list_no_verbatim_and_remove_clean_with_crlf_and_ignored() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("wt-main");
    let wt = tmp.path().join("wt-linked");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(&run_arks(&repo, &["init", "-q", "-b", "main"], &[]), "init");
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &[]),
        "autocrlf",
    );
    fs::write(repo.join(".gitignore"), "*.ign\n").unwrap();
    fs::write(repo.join("notes.txt"), "line1\nline2\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", ".gitignore", "notes.txt"], &[]),
        "add",
    );
    assert_ok(&run_arks(&repo, &["commit", "-m", "base"], &[]), "commit");

    assert_ok(
        &run_arks(
            &repo,
            &["worktree", "add", "-b", "topic", &wt.to_string_lossy()],
            &[],
        ),
        "worktree add",
    );
    let listed = assert_ok(
        &run_arks(&repo, &["worktree", "list", "--porcelain"], &[]),
        "wt list",
    );
    assert!(
        !listed.contains("//?/") && !listed.contains(r"\\?\"),
        "worktree list must not emit verbatim prefix, got:\n{listed}"
    );

    fs::write(wt.join("scratch.ign"), "ignored file\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["worktree", "remove", &wt.to_string_lossy()], &[]),
        "worktree remove",
    );
    assert!(!wt.exists(), "removed worktree directory must not remain");
}

#[test]
fn checkout_honors_autocrlf_and_symlink_restore_and_status_typechange() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("sym-eol");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(&run_arks(&repo, &["init", "-q", "-b", "main"], &[]), "init");
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &[]),
        "autocrlf",
    );
    fs::write(repo.join("README.md"), "line1\nline2\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "README.md"], &[]), "add readme");
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "base"], &[]),
        "commit base",
    );

    // Modify file and run `reset --hard` (delegates to arks_remote::checkout_commit)
    fs::write(repo.join("README.md"), "dirty\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["reset", "--hard", "HEAD"], &[]),
        "reset hard",
    );
    assert_eq!(
        fs::read(repo.join("README.md")).unwrap(),
        b"line1\r\nline2\r\n",
        "checkout_commit must apply core.autocrlf=true CRLF conversion"
    );
    let clean_st = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status clean",
    );
    assert!(
        clean_st.is_empty(),
        "expected clean status after reset --hard, got: {clean_st:?}"
    );

    // Symlink typechange (`T`) + restore + reset --hard materialization
    let sym = repo.join("link_to_readme");
    if !try_symlink("README.md", &sym) {
        // Host lacks symlink creation privilege (e.g. Windows without Developer Mode).
        return;
    }
    assert_ok(&run_arks(&repo, &["add", "link_to_readme"], &[]), "add sym");
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "add sym"], &[]),
        "commit sym",
    );

    // Replace symlink with a regular file -> status must report 'T' / 'typechange:'
    fs::remove_file(&sym).unwrap();
    fs::write(&sym, "plain file instead of symlink\n").unwrap();
    let st_short = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status T",
    );
    assert!(
        st_short.contains(" T link_to_readme"),
        "expected ` T link_to_readme` typechange, got: {st_short:?}"
    );
    let st_long = assert_ok(&run_arks(&repo, &["status"], &[]), "status long T");
    assert!(
        st_long.contains("typechange:") && st_long.contains("link_to_readme"),
        "expected `typechange:` in long status, got:\n{st_long}"
    );

    // Restore via `arks restore` -> recreates real symlink
    assert_ok(
        &run_arks(&repo, &["restore", "link_to_readme"], &[]),
        "restore sym",
    );
    assert!(
        fs::symlink_metadata(&sym).unwrap().file_type().is_symlink(),
        "restore must recreate real symlink"
    );
    assert_eq!(fs::read_link(&sym).unwrap().to_string_lossy(), "README.md");

    // Replace again with regular file and restore via `arks reset --hard HEAD`
    fs::remove_file(&sym).unwrap();
    fs::write(&sym, "clobbered\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["reset", "--hard", "HEAD"], &[]),
        "reset hard sym",
    );
    assert!(
        fs::symlink_metadata(&sym).unwrap().file_type().is_symlink(),
        "reset --hard must recreate real symlink"
    );
    let st_after = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status after",
    );
    assert!(
        st_after.is_empty(),
        "expected clean status after reset --hard, got: {st_after:?}"
    );
}

#[test]
fn bare_cr_blob_preserved_across_checkout_reset_stash_and_merge_abort_under_autocrlf() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("bare-cr");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(&run_arks(&repo, &["init", "-q", "-b", "main"], &[]), "init");
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &[]),
        "autocrlf",
    );

    let bare_cr: &[u8] =
        b"Updating files:  25% (1/4)\rUpdating files: 100% (4/4), done.\nline1\r\nline2\n";
    fs::write(repo.join("P10b.log"), bare_cr).unwrap();
    fs::write(repo.join("shared.txt"), "base\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "P10b.log", "shared.txt"], &[]),
        "add base",
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "base"], &[]),
        "commit base",
    );

    // `reset --hard` must preserve bare-CR bytes verbatim (must NOT expand lone `\n` -> `\r\n`)
    fs::write(repo.join("shared.txt"), "dirty\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["reset", "--hard", "HEAD"], &[]),
        "reset hard",
    );
    assert_eq!(fs::read(repo.join("P10b.log")).unwrap(), bare_cr);
    let st = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status after reset",
    );
    assert!(
        st.is_empty(),
        "expected clean status after reset --hard, got: {st:?}"
    );

    // Create conflicting branch for `merge --abort`
    assert_ok(
        &run_arks(&repo, &["checkout", "-b", "side"], &[]),
        "checkout side",
    );
    fs::write(repo.join("shared.txt"), "side\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "shared.txt"], &[]), "add side");
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "side"], &[]),
        "commit side",
    );
    assert_ok(
        &run_arks(&repo, &["checkout", "main"], &[]),
        "checkout main",
    );
    fs::write(repo.join("shared.txt"), "ours\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "shared.txt"], &[]), "add ours");
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "ours"], &[]),
        "commit ours",
    );

    let merge_out = run_arks(&repo, &["merge", "side"], &[]);
    assert!(
        !merge_out.status.success(),
        "expected merge conflict on shared.txt"
    );
    assert_ok(&run_arks(&repo, &["merge", "--abort"], &[]), "merge abort");
    assert_eq!(fs::read(repo.join("P10b.log")).unwrap(), bare_cr);
    let st_abort = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status after merge abort",
    );
    assert!(
        st_abort.is_empty(),
        "expected clean status after merge --abort, got: {st_abort:?}"
    );

    // Stat-mismatch on bare-CR file + stash push/pop on another file
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(repo.join("P10b.log"), bare_cr).unwrap();
    fs::write(repo.join("shared.txt"), "wip\r\n").unwrap();
    assert_ok(&run_arks(&repo, &["stash", "push"], &[]), "stash push");
    assert_eq!(fs::read(repo.join("P10b.log")).unwrap(), bare_cr);
    assert_ok(&run_arks(&repo, &["stash", "pop"], &[]), "stash pop");
    assert_eq!(fs::read(repo.join("P10b.log")).unwrap(), bare_cr);
    assert_eq!(
        assert_ok(
            &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
            "status after stash pop"
        )
        .trim(),
        "M shared.txt"
    );
}

#[test]
fn icrlf_tracked_blob_stays_clean_under_autocrlf_for_status_stash_rebase_and_pick() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("icrlf");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(&run_arks(&repo, &["init", "-q", "-b", "main"], &[]), "init");
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "false"], &[]),
        "autocrlf false",
    );

    let crlf_bytes = b"col1,col2\r\n1,2\r\n";
    fs::write(repo.join("telemetry.csv"), crlf_bytes).unwrap();
    fs::write(repo.join("work.txt"), "base\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "telemetry.csv", "work.txt"], &[]),
        "add base",
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "base"], &[]),
        "commit base",
    );

    // Switch to Windows host default `core.autocrlf=true` and create a side branch
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &[]),
        "autocrlf true",
    );
    assert_ok(
        &run_arks(&repo, &["checkout", "-b", "topic"], &[]),
        "checkout topic",
    );
    fs::write(repo.join("topic.txt"), "topic\r\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "topic.txt"], &[]), "add topic");
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "topic"], &[]),
        "commit topic",
    );

    assert_ok(
        &run_arks(&repo, &["checkout", "main"], &[]),
        "checkout main",
    );
    fs::write(repo.join("main_only.txt"), "main\r\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "main_only.txt"], &[]),
        "add main_only",
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "main_only"], &[]),
        "commit main_only",
    );

    // Force a stat mismatch on `telemetry.csv` without changing its CRLF bytes
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(repo.join("telemetry.csv"), crlf_bytes).unwrap();

    let st = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status clean with icrlf",
    );
    assert!(
        st.is_empty(),
        "i/crlf blob must stay clean under autocrlf=true after stat mismatch, got: {st:?}"
    );

    // `stash push` / `stash pop` on another file must not fail or alter `telemetry.csv`
    fs::write(repo.join("work.txt"), "stashed\r\n").unwrap();
    assert_ok(&run_arks(&repo, &["stash", "push"], &[]), "stash push");
    assert_ok(&run_arks(&repo, &["stash", "pop"], &[]), "stash pop");
    assert_ok(
        &run_arks(&repo, &["checkout", "--", "work.txt"], &[]),
        "restore work.txt",
    );

    // `cherry-pick` from topic must succeed cleanly despite `telemetry.csv` stat mismatch
    assert_ok(
        &run_arks(&repo, &["cherry-pick", "topic"], &[]),
        "cherry-pick topic",
    );

    // `rebase` on topic onto main must succeed cleanly despite `telemetry.csv` stat mismatch
    assert_ok(
        &run_arks(&repo, &["checkout", "topic"], &[]),
        "checkout topic2",
    );
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(repo.join("telemetry.csv"), crlf_bytes).unwrap();
    assert_ok(&run_arks(&repo, &["rebase", "main"], &[]), "rebase main");
    assert_eq!(fs::read(repo.join("telemetry.csv")).unwrap(), crlf_bytes);
}

#[test]
fn sparse_checkout_cone_handles_crlf_worktree_files_under_autocrlf() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("sparse-eol");
    fs::create_dir_all(repo.join("sub1")).unwrap();
    fs::create_dir_all(repo.join("sub2")).unwrap();

    assert_ok(&run_arks(&repo, &["init", "-q", "-b", "main"], &[]), "init");
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &[]),
        "autocrlf",
    );

    fs::write(repo.join("root.txt"), "root\r\n").unwrap();
    fs::write(repo.join("sub1/a.txt"), "alpha\r\n").unwrap();
    fs::write(repo.join("sub2/b.txt"), "beta\r\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "root.txt", "sub1/a.txt", "sub2/b.txt"], &[]),
        "add",
    );
    assert_ok(&run_arks(&repo, &["commit", "-m", "base"], &[]), "commit");

    // Re-checkout under autocrlf=true so disk files have CRLF and LF blobs
    assert_ok(
        &run_arks(&repo, &["reset", "--hard", "HEAD"], &[]),
        "reset hard",
    );
    assert_eq!(fs::read(repo.join("sub2/b.txt")).unwrap(), b"beta\r\n");

    assert_ok(
        &run_arks(&repo, &["sparse-checkout", "init", "--cone"], &[]),
        "sparse init",
    );
    assert_ok(
        &run_arks(&repo, &["sparse-checkout", "set", "sub1"], &[]),
        "sparse set sub1",
    );
    assert!(repo.join("sub1/a.txt").is_file());
    assert!(
        !repo.join("sub2/b.txt").exists(),
        "clean CRLF file outside cone must be pruned by sparse-checkout set"
    );

    assert_ok(
        &run_arks(&repo, &["sparse-checkout", "set", "sub1", "sub2"], &[]),
        "sparse set sub1 sub2",
    );
    assert_eq!(
        fs::read(repo.join("sub2/b.txt")).unwrap(),
        b"beta\r\n",
        "re-materialized sparse file must honor core.autocrlf=true"
    );
    let st = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status clean after sparse set",
    );
    assert!(st.is_empty(), "expected clean status, got: {st:?}");
}

#[test]
fn cherry_pick_with_crlf_disk_files_under_autocrlf_and_dedups_dirty_paths() {
    let tmp = TempDir::new().unwrap();
    let repo = tmp.path().join("pick-crlf");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(&run_arks(&repo, &["init", "-q", "-b", "main"], &[]), "init");
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &[]),
        "autocrlf",
    );

    fs::write(repo.join("shared.txt"), "line1\r\n").unwrap();
    fs::write(repo.join("other.txt"), "other\r\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "shared.txt", "other.txt"], &[]),
        "add base",
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "base"], &[]),
        "commit base",
    );

    assert_ok(
        &run_arks(&repo, &["checkout", "-b", "cp-src"], &[]),
        "checkout cp-src",
    );
    fs::write(repo.join("shared.txt"), "line1\r\nline2\r\n").unwrap();
    fs::write(repo.join("cp.txt"), "picked\r\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "shared.txt", "cp.txt"], &[]),
        "add cp-src",
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "cp commit"], &[]),
        "commit cp-src",
    );
    let cp_oid = assert_ok(&run_arks(&repo, &["rev-parse", "HEAD"], &[]), "rev-parse")
        .trim()
        .to_string();

    assert_ok(
        &run_arks(&repo, &["checkout", "main"], &[]),
        "checkout main",
    );
    fs::write(repo.join("other.txt"), "other-main\r\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "other.txt"], &[]), "add other");
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "advance main"], &[]),
        "commit main",
    );

    // Dirty check must report `shared.txt` at most once when genuinely modified
    fs::write(repo.join("shared.txt"), "local-dirty\r\n").unwrap();
    let dirty_fail = run_arks(&repo, &["cherry-pick", &cp_oid], &[]);
    assert!(!dirty_fail.status.success(), "must refuse dirty worktree");
    let stderr = String::from_utf8_lossy(&dirty_fail.stderr);
    assert_eq!(
        stderr.matches("\tshared.txt").count(),
        1,
        "shared.txt must be listed only once in dirty error:\n{stderr}"
    );

    // Restore clean CRLF on disk -> cherry-pick must succeed cleanly
    assert_ok(
        &run_arks(&repo, &["checkout", "--", "shared.txt"], &[]),
        "restore shared",
    );
    assert_eq!(fs::read(repo.join("shared.txt")).unwrap(), b"line1\r\n");
    assert_ok(
        &run_arks(&repo, &["cherry-pick", &cp_oid], &[]),
        "cherry-pick clean crlf",
    );
    assert_eq!(
        fs::read_to_string(repo.join("cp.txt"))
            .unwrap()
            .replace("\r\n", "\n"),
        "picked\n",
        "cherry-picked file must have picked content"
    );
    let st_after = assert_ok(
        &run_arks(&repo, &["status", "--porcelain=v1"], &[]),
        "status clean after cherry-pick",
    );
    assert!(
        st_after.is_empty(),
        "expected clean status after cherry-pick, got: {st_after:?}"
    );
}

fn create_empty_global_cfg(tmp: &TempDir) -> String {
    let p = tmp.path().join("empty.gitconfig");
    fs::write(&p, "").unwrap();
    p.to_string_lossy().into_owned()
}

#[test]
fn diff_stat_ignores_100755_and_crlf_under_gitattributes_and_filemode_false() {
    let tmp = TempDir::new().unwrap();
    let global_cfg = create_empty_global_cfg(&tmp);
    let env = [("GIT_CONFIG_GLOBAL", global_cfg.as_str())];
    let repo = tmp.path().join("diff-755-eol");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(
        &run_arks(&repo, &["init", "-q", "-b", "main"], &env),
        "init",
    );
    assert_ok(
        &run_arks(&repo, &["config", "core.filemode", "false"], &env),
        "filemode false",
    );
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "false"], &env),
        "autocrlf false",
    );

    fs::write(repo.join(".gitattributes"), "* text=auto eol=lf\n").unwrap();
    fs::write(repo.join("script.sh"), "#!/bin/sh\necho one\necho two\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", ".gitattributes"], &env),
        "add gitattributes",
    );
    assert_ok(
        &run_arks(
            &repo,
            &["update-index", "--add", "--chmod=+x", "script.sh"],
            &env,
        ),
        "add 100755 script",
    );
    assert_ok(&run_arks(&repo, &["commit", "-m", "base"], &env), "commit");

    // Overwrite with CRLF on disk + bump mtime so stat cache misses
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(
        repo.join("script.sh"),
        b"#!/bin/sh\r\necho one\r\necho two\r\n",
    )
    .unwrap();

    let st = assert_ok(&run_arks(&repo, &["status", "--short"], &env), "status");
    // The other size shows an edit, as in git; there is no difference to show.
    assert_eq!(st, " M script.sh\n");

    for args in [
        &["diff", "--stat"][..],
        &["diff"][..],
        &["diff", "--exit-code"][..],
        &["diff-files", "-p"][..],
        &["diff-files", "--stat"][..],
    ] {
        let out = assert_ok(&run_arks(&repo, args, &env), &format!("{args:?}"));
        assert!(
            out.is_empty(),
            "{args:?} must be empty on clean CRLF+100755 tree, got:\n{out}"
        );
    }

    // A genuine 1-line edit with CRLF must report 1 insertion/1 deletion and no mode change
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(
        repo.join("script.sh"),
        b"#!/bin/sh\r\necho one\r\necho changed\r\n",
    )
    .unwrap();
    let diff_stat = assert_ok(
        &run_arks(&repo, &["diff", "--stat"], &env),
        "diff stat edited",
    );
    assert!(
        diff_stat.contains("script.sh")
            && diff_stat.contains("1 insertion(+)")
            && diff_stat.contains("1 deletion(-)"),
        "expected 1 insertion/1 deletion in diff --stat, got:\n{diff_stat}"
    );
    let diff_patch = assert_ok(&run_arks(&repo, &["diff"], &env), "diff patch edited");
    assert!(
        !diff_patch.contains("old mode") && !diff_patch.contains("new mode"),
        "diff must not emit false 100755->100644 mode change under filemode=false:\n{diff_patch}"
    );
    assert!(
        diff_patch.contains("-echo two\n") && diff_patch.contains("+echo changed\n"),
        "diff must compare normalized LF lines without CRLF noise:\n{diff_patch}"
    );
}

#[test]
fn diff_honors_icrlf_in_content_bytes_under_autocrlf_after_stat_mismatch() {
    let tmp = TempDir::new().unwrap();
    let global_cfg = create_empty_global_cfg(&tmp);
    let env = [("GIT_CONFIG_GLOBAL", global_cfg.as_str())];
    let repo = tmp.path().join("diff-icrlf");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(
        &run_arks(&repo, &["init", "-q", "-b", "main"], &env),
        "init",
    );
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "false"], &env),
        "autocrlf false",
    );

    let crlf_bytes = b"col1,col2\r\n1,2\r\n";
    fs::write(repo.join("telemetry.csv"), crlf_bytes).unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "telemetry.csv"], &env),
        "add telemetry",
    );
    assert_ok(&run_arks(&repo, &["commit", "-m", "base"], &env), "commit");

    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &env),
        "autocrlf true",
    );
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(repo.join("telemetry.csv"), crlf_bytes).unwrap();

    let stat_clean = assert_ok(
        &run_arks(&repo, &["diff", "--stat"], &env),
        "diff stat icrlf",
    );
    assert!(
        stat_clean.is_empty(),
        "i/crlf file must stay clean in diff --stat, got:\n{stat_clean}"
    );
    let patch_clean = assert_ok(&run_arks(&repo, &["diff"], &env), "diff icrlf");
    assert!(
        patch_clean.is_empty(),
        "i/crlf file must stay clean in diff, got:\n{patch_clean}"
    );

    // 1-line CRLF edit must keep unchanged CRLF line unmodified in Content::bytes
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(repo.join("telemetry.csv"), b"col1,col2\r\n3,4\r\n").unwrap();
    let stat_edit = assert_ok(
        &run_arks(&repo, &["diff", "--stat"], &env),
        "diff stat icrlf edit",
    );
    assert!(
        stat_edit.contains("1 insertion(+)") && stat_edit.contains("1 deletion(-)"),
        "expected only 1 line changed on i/crlf edit, got:\n{stat_edit}"
    );
}

#[test]
fn diff_handles_plain_file_symlink_fallback_under_core_symlinks_false() {
    let tmp = TempDir::new().unwrap();
    let global_cfg = create_empty_global_cfg(&tmp);
    let env = [("GIT_CONFIG_GLOBAL", global_cfg.as_str())];
    let repo = tmp.path().join("diff-sym-fallback");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(
        &run_arks(&repo, &["init", "-q", "-b", "main"], &env),
        "init",
    );
    assert_ok(
        &run_arks(&repo, &["config", "core.symlinks", "false"], &env),
        "symlinks false",
    );

    fs::write(repo.join("normal.txt"), "hello\n").unwrap();
    fs::write(repo.join("link.txt"), "normal.txt").unwrap();
    let link_oid = assert_ok(
        &run_arks(&repo, &["hash-object", "-w", "link.txt"], &env),
        "hash link",
    )
    .trim()
    .to_string();
    assert_ok(&run_arks(&repo, &["add", "normal.txt"], &env), "add normal");
    assert_ok(
        &run_arks(
            &repo,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("120000,{link_oid},link.txt"),
            ],
            &env,
        ),
        "cacheinfo 120000",
    );
    assert_ok(&run_arks(&repo, &["commit", "-m", "base"], &env), "commit");

    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(repo.join("link.txt"), "normal.txt").unwrap();

    let stat_clean = assert_ok(
        &run_arks(&repo, &["diff", "--stat"], &env),
        "diff stat fallback symlink",
    );
    assert!(
        stat_clean.is_empty(),
        "plain-file 120000 under core.symlinks=false must be clean, got:\n{stat_clean}"
    );
    let patch_clean = assert_ok(&run_arks(&repo, &["diff"], &env), "diff fallback symlink");
    assert!(
        patch_clean.is_empty(),
        "plain-file 120000 diff must be empty, got:\n{patch_clean}"
    );

    // Edit plain-file target and verify Content::bytes reads plain file without read_link failure
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(repo.join("link.txt"), "other.txt").unwrap();
    let patch_edit = assert_ok(
        &run_arks(&repo, &["diff"], &env),
        "diff fallback symlink edit",
    );
    assert!(
        patch_edit.contains("-normal.txt") && patch_edit.contains("+other.txt"),
        "expected target change in diff without read_link failure, got:\n{patch_edit}"
    );
}

#[test]
fn diff_relative_normalizes_crlf_and_icrlf_in_subdirectory() {
    let tmp = TempDir::new().unwrap();
    let global_cfg = create_empty_global_cfg(&tmp);
    let env = [("GIT_CONFIG_GLOBAL", global_cfg.as_str())];
    let repo = tmp.path().join("diff-relative");
    let sub = repo.join("sub");
    fs::create_dir_all(&sub).unwrap();

    assert_ok(
        &run_arks(&repo, &["init", "-q", "-b", "main"], &env),
        "init",
    );
    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "false"], &env),
        "autocrlf false",
    );
    fs::write(repo.join(".gitattributes"), "sub/*.txt text eol=lf\n").unwrap();
    fs::write(repo.join("root.txt"), "root-one\n").unwrap();
    fs::write(sub.join("a.txt"), "one\ntwo\n").unwrap();
    fs::write(sub.join("b.csv"), b"k,v\r\n1,2\r\n").unwrap();
    assert_ok(
        &run_arks(
            &repo,
            &[
                "add",
                ".gitattributes",
                "root.txt",
                "sub/a.txt",
                "sub/b.csv",
            ],
            &env,
        ),
        "add",
    );
    assert_ok(&run_arks(&repo, &["commit", "-m", "base"], &env), "commit");

    assert_ok(
        &run_arks(&repo, &["config", "core.autocrlf", "true"], &env),
        "autocrlf true",
    );
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(sub.join("a.txt"), b"one\r\ntwo\r\n").unwrap();
    fs::write(sub.join("b.csv"), b"k,v\r\n1,2\r\n").unwrap();

    let clean_rel = assert_ok(
        &run_arks(&sub, &["diff", "--relative", "--stat"], &env),
        "diff relative clean",
    );
    assert!(
        clean_rel.is_empty(),
        "diff --relative --stat must be empty on clean CRLF/icrlf subdir, got:\n{clean_rel}"
    );

    // 1-line edit on root.txt + both files inside sub/ with CRLF
    std::thread::sleep(std::time::Duration::from_millis(30));
    fs::write(repo.join("root.txt"), b"root-two\r\n").unwrap();
    fs::write(sub.join("a.txt"), b"one\r\nthree\r\n").unwrap();
    fs::write(sub.join("b.csv"), b"k,v\r\n3,4\r\n").unwrap();
    let edit_rel = assert_ok(
        &run_arks(&sub, &["diff", "--relative", "--stat"], &env),
        "diff relative edit",
    );
    assert!(
        !edit_rel.contains("sub/")
            && !edit_rel.contains("root.txt")
            && edit_rel.contains("a.txt")
            && edit_rel.contains("b.csv")
            && edit_rel.contains("2 files changed, 2 insertions(+), 2 deletions(-)"),
        "expected sub/ stripped and root.txt excluded in diff --relative --stat, got:\n{edit_rel}"
    );

    let raw_rel = assert_ok(
        &run_arks(&sub, &["diff", "--relative", "--raw"], &env),
        "diff relative raw",
    );
    assert!(
        !raw_rel.contains("sub/")
            && !raw_rel.contains("root.txt")
            && raw_rel.contains("\ta.txt")
            && raw_rel.contains("\tb.csv"),
        "expected sub/ stripped and root.txt excluded in diff --relative --raw, got:\n{raw_rel}"
    );

    // Subdirectory-relative pathspec must resolve to sub/a.txt with CRLF normalization
    let patch_sub = assert_ok(
        &run_arks(&sub, &["diff", "a.txt"], &env),
        "diff subdir pathspec",
    );
    assert!(
        !patch_sub.is_empty()
            && patch_sub.contains("a/sub/a.txt")
            && patch_sub.contains("b/sub/a.txt")
            && !patch_sub.contains("b.csv")
            && !patch_sub.contains("root.txt")
            && patch_sub.contains("-two\n")
            && patch_sub.contains("+three\n"),
        "expected subdir pathspec 'a.txt' to diff sub/a.txt with CRLF normalization, got:\n{patch_sub}"
    );

    let patch_parent = assert_ok(
        &run_arks(&sub, &["diff", "--", "../root.txt"], &env),
        "diff parent pathspec",
    );
    assert!(
        patch_parent.contains("a/root.txt")
            && patch_parent.contains("b/root.txt")
            && !patch_parent.contains("sub/")
            && patch_parent.contains("-root-one\n")
            && patch_parent.contains("+root-two\n"),
        "expected '../root.txt' pathspec from sub/ to diff root.txt, got:\n{patch_parent}"
    );

    // Plumbing diff-files / diff-index must honor --relative and subdir pathspecs too
    for cmd in [
        &["diff-files", "--relative"][..],
        &["diff-index", "--relative", "HEAD"][..],
    ] {
        let out = assert_ok(&run_arks(&sub, cmd, &env), &format!("{cmd:?}"));
        assert!(
            !out.contains("sub/")
                && !out.contains("root.txt")
                && out.contains("\ta.txt")
                && out.contains("\tb.csv"),
            "expected {cmd:?} to strip sub/ and exclude root.txt, got:\n{out}"
        );
    }
    for cmd in [
        &["diff-files", "a.txt"][..],
        &["diff-index", "HEAD", "a.txt"][..],
    ] {
        let out = assert_ok(&run_arks(&sub, cmd, &env), &format!("{cmd:?}"));
        assert!(
            out.contains("\tsub/a.txt") && !out.contains("b.csv") && !out.contains("root.txt"),
            "expected {cmd:?} to filter strictly to sub/a.txt, got:\n{out}"
        );
    }
}

#[cfg(unix)]
#[test]
fn diff_respects_unix_core_filemode_true_and_false() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let global_cfg = create_empty_global_cfg(&tmp);
    let env = [("GIT_CONFIG_GLOBAL", global_cfg.as_str())];
    let repo = tmp.path().join("diff-unix-filemode");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(
        &run_arks(&repo, &["init", "-q", "-b", "main"], &env),
        "init",
    );
    let script = repo.join("run.sh");
    fs::write(&script, "#!/bin/sh\necho ok\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "run.sh"], &env), "add");
    assert_ok(&run_arks(&repo, &["commit", "-m", "base"], &env), "commit");

    let mut perms = fs::metadata(&script).unwrap().permissions();
    perms.set_mode(0o755);
    fs::set_permissions(&script, perms).unwrap();

    assert_ok(
        &run_arks(&repo, &["config", "core.filemode", "true"], &env),
        "filemode true",
    );
    let patch_true = assert_ok(&run_arks(&repo, &["diff"], &env), "diff filemode true");
    assert!(
        patch_true.contains("old mode 100644") && patch_true.contains("new mode 100755"),
        "core.filemode=true on Unix must report 100644->100755:\n{patch_true}"
    );

    assert_ok(
        &run_arks(&repo, &["config", "core.filemode", "false"], &env),
        "filemode false",
    );
    let stat_false = assert_ok(
        &run_arks(&repo, &["diff", "--stat"], &env),
        "diff stat filemode false",
    );
    assert!(
        stat_false.is_empty(),
        "core.filemode=false must suppress mode-only diff, got:\n{stat_false}"
    );
}

#[test]
fn add_and_refresh_preserve_100755_when_core_filemode_false() {
    let tmp = TempDir::new().unwrap();
    let global_cfg = create_empty_global_cfg(&tmp);
    let env = [("GIT_CONFIG_GLOBAL", global_cfg.as_str())];
    let repo = tmp.path().join("preserve-100755");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(
        &run_arks(&repo, &["init", "-q", "-b", "main"], &env),
        "init",
    );
    assert_ok(
        &run_arks(&repo, &["config", "user.name", "Tester"], &env),
        "user.name",
    );
    assert_ok(
        &run_arks(&repo, &["config", "user.email", "tester@example.com"], &env),
        "user.email",
    );
    assert_ok(
        &run_arks(&repo, &["config", "core.filemode", "false"], &env),
        "core.filemode false",
    );

    let script = repo.join("script.sh");
    fs::write(&script, "#!/bin/sh\necho 1\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "--chmod=+x", "script.sh"], &env),
        "add --chmod=+x",
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "init"], &env),
        "commit 1",
    );
    let initial = assert_ok(
        &run_arks(&repo, &["ls-files", "-s", "script.sh"], &env),
        "ls initial",
    );
    assert!(
        initial.starts_with("100755 "),
        "expected initial 100755 mode, got: {initial}"
    );

    // Unmodified tracked 100755 file stays clean under update-index --refresh and add -A.
    let refresh = run_arks(&repo, &["update-index", "--refresh"], &env);
    assert!(
        refresh.status.success(),
        "update-index --refresh must succeed under core.filemode=false: stderr={}",
        String::from_utf8_lossy(&refresh.stderr)
    );
    assert_ok(&run_arks(&repo, &["add", "-A"], &env), "add -A clean");
    let st_clean = assert_ok(
        &run_arks(&repo, &["status", "--porcelain"], &env),
        "status clean",
    );
    assert!(
        st_clean.trim().is_empty(),
        "expected clean status after add -A on untouched 100755, got:\n{st_clean}"
    );

    // Modifying content and staging with `arks add <file>` must preserve 100755.
    fs::write(&script, "#!/bin/sh\necho 2\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["add", "script.sh"], &env),
        "add modified",
    );
    let after_add = assert_ok(
        &run_arks(&repo, &["ls-files", "-s", "script.sh"], &env),
        "ls after add",
    );
    assert!(
        after_add.starts_with("100755 "),
        "`arks add script.sh` must preserve 100755 under core.filemode=false, got: {after_add}"
    );

    // Modifying content and staging with `arks add -A` must preserve 100755.
    fs::write(&script, "#!/bin/sh\necho 3\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "-A"], &env), "add -A modified");
    let after_add_all = assert_ok(
        &run_arks(&repo, &["ls-files", "-s", "script.sh"], &env),
        "ls after add -A",
    );
    assert!(
        after_add_all.starts_with("100755 "),
        "`arks add -A` must preserve 100755 under core.filemode=false, got: {after_add_all}"
    );
    assert_ok(&run_arks(&repo, &["commit", "-m", "v3"], &env), "commit v3");

    // Modifying content and committing with `arks commit -am` must preserve 100755.
    fs::write(&script, "#!/bin/sh\necho 4\n").unwrap();
    assert_ok(
        &run_arks(&repo, &["commit", "-am", "v4"], &env),
        "commit -am v4",
    );
    let after_commit_a = assert_ok(
        &run_arks(&repo, &["ls-files", "-s", "script.sh"], &env),
        "ls after commit -am",
    );
    assert!(
        after_commit_a.starts_with("100755 "),
        "`arks commit -am` must preserve 100755 under core.filemode=false, got: {after_commit_a}"
    );

    // Explicit `arks add --chmod=-x` must still override the preserved 100755 mode.
    assert_ok(
        &run_arks(&repo, &["add", "--chmod=-x", "script.sh"], &env),
        "add --chmod=-x",
    );
    let after_chmod = assert_ok(
        &run_arks(&repo, &["ls-files", "-s", "script.sh"], &env),
        "ls after --chmod=-x",
    );
    assert!(
        after_chmod.starts_with("100644 "),
        "`arks add --chmod=-x` must downgrade to 100644, got: {after_chmod}"
    );
}

#[test]
fn mv_case_only_rename_preserves_file_and_updates_index() {
    let tmp = TempDir::new().unwrap();
    let global_cfg = create_empty_global_cfg(&tmp);
    let env = [("GIT_CONFIG_GLOBAL", global_cfg.as_str())];
    let repo = tmp.path().join("mv-case");
    fs::create_dir_all(&repo).unwrap();

    assert_ok(
        &run_arks(&repo, &["init", "-q", "-b", "main"], &env),
        "init",
    );
    assert_ok(
        &run_arks(&repo, &["config", "user.name", "Tester"], &env),
        "user.name",
    );
    assert_ok(
        &run_arks(&repo, &["config", "user.email", "tester@example.com"], &env),
        "user.email",
    );

    fs::write(repo.join("Foo.txt"), "hello case mv\n").unwrap();
    assert_ok(&run_arks(&repo, &["add", "Foo.txt"], &env), "add Foo.txt");
    assert_ok(&run_arks(&repo, &["commit", "-m", "init"], &env), "commit");

    assert_ok(
        &run_arks(&repo, &["mv", "Foo.txt", "foo.txt"], &env),
        "mv Foo.txt foo.txt",
    );
    assert_eq!(
        fs::read_to_string(repo.join("foo.txt")).unwrap(),
        "hello case mv\n"
    );
    let ls = assert_ok(&run_arks(&repo, &["ls-files"], &env), "ls-files");
    let files: Vec<&str> = ls.lines().collect();
    assert_eq!(files, vec!["foo.txt"]);

    let status = assert_ok(
        &run_arks(&repo, &["status", "--porcelain"], &env),
        "status --porcelain",
    );
    assert!(
        status.contains("R  Foo.txt -> foo.txt") || status.contains("D  Foo.txt"),
        "expected rename/stage delta in status, got: {status}"
    );
    assert_ok(
        &run_arks(&repo, &["commit", "-m", "rename case"], &env),
        "commit rename",
    );
    assert_ok(&run_arks(&repo, &["fsck", "--full"], &env), "fsck");
}
