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
