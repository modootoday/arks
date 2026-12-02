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
