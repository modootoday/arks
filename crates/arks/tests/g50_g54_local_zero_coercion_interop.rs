//! PR 2 End-to-End Local Zero-Coercion Cross-Mode Interoperability Suite (`G50` & `G54`).
//!
//! Verifies bidirectional interoperability between pure stock `git` and `arks` Kinetic v2.0:
//! - Colocated detached-`HEAD` + `.git/index` sync (zero inverse-delete `D`, zero split-brain)
//! - External stock `git` mutations reconciled without phantom commits or false divergence
//! - Plain `arks push` conflict fence, `arks conflict resolve`, and `--mirror` `refs/arks/*` isolation
//! - Fail-closed guard on modal Git states (`MERGE_HEAD`, unmerged index stages 1-3)
//! - Submodule `160000` preservation, nested `.gitignore` + `!` negation, `arks.hooks`,
//!   `arks.history.trailer = never`, and universal read-only `--at-op`
//! - Bidirectional `arks ws`/`sandbox` <-> `git worktree` native interop
//! - `git gc --prune=now` + `arks undo` + `packed-refs` delete (zero resurrection) + `git fsck --full --strict`
//! - Full lossless round-trip `Git -> Kinetic -> Git (disable --branch --purge) -> Git -> Kinetic`

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn has_stock_git() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false)
}

fn run_bin(bin: &str, cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Interop Tester")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_AUTHOR_EMAIL", "interop@example.com")
        .env("GIT_COMMITTER_NAME", "Interop Tester")
        .env("GIT_COMMITTER_EMAIL", "interop@example.com")
        .env("ARKS_ACTOR", "interop-tester");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn command")
}

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    run_bin(arks_bin(), cwd, args, &[("ARKS_PERSONALITY", "arks")])
}

fn run_git(cwd: &Path, args: &[&str]) -> Output {
    run_bin("git", cwd, args, &[])
}

fn ok(out: Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed ({:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn init_stock_git_repo(root: &Path) {
    ok(run_git(root, &["init", "-b", "main"]), "git init");
    ok(
        run_git(root, &["config", "user.name", "Interop Tester"]),
        "git config user.name",
    );
    ok(
        run_git(root, &["config", "user.email", "interop@example.com"]),
        "git config user.email",
    );
    fs::write(root.join("a.txt"), "line1\nline2\n").unwrap();
    ok(run_git(root, &["add", "a.txt"]), "git add");
    ok(
        run_git(root, &["commit", "-m", "base commit"]),
        "git commit",
    );
}

#[test]
fn g50_colocated_head_index_and_external_git_zero_phantom() {
    if !has_stock_git() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    init_stock_git_repo(root);

    ok(run_arks(root, &["kinetic", "enable"]), "kinetic enable");

    // 1. Draft + amend + prev + next must keep `.git/HEAD` & `.git/index` synced (zero dirty status).
    ok(run_arks(root, &["draft", "-m", "feat-1"]), "draft 1");
    fs::write(root.join("a.txt"), "line1\nline2-edited\n").unwrap();
    fs::write(root.join("b.txt"), "file b\n").unwrap();
    ok(run_arks(root, &["amend", "-m", "feat-1-ready"]), "amend 1");

    let st_after_amend = ok(
        run_git(root, &["status", "--porcelain"]),
        "git status after amend",
    );
    assert!(
        st_after_amend.trim().is_empty(),
        "stock git status must be clean after Kinetic amend, got:\n{st_after_amend}"
    );
    let log_after_amend = ok(run_git(root, &["log", "-n", "1", "--oneline"]), "git log");
    assert!(
        log_after_amend.contains("feat-1-ready"),
        "stock git log must see Kinetic draft HEAD, got:\n{log_after_amend}"
    );

    ok(run_arks(root, &["prev"]), "prev");
    assert!(!root.join("b.txt").exists());
    assert!(
        ok(
            run_git(root, &["status", "--porcelain"]),
            "git status after prev"
        )
        .trim()
        .is_empty()
    );

    ok(run_arks(root, &["next"]), "next");
    assert!(root.join("b.txt").exists());
    assert!(
        ok(
            run_git(root, &["status", "--porcelain"]),
            "git status after next"
        )
        .trim()
        .is_empty()
    );

    // 2. External stock git checkout + commit + commit --amend + stash -> `arks sl` creates ZERO phantom commits!
    ok(run_git(root, &["checkout", "main"]), "git checkout main");
    fs::write(root.join("classic.txt"), "from stock git\n").unwrap();
    ok(run_git(root, &["add", "classic.txt"]), "git add classic");
    ok(
        run_git(root, &["commit", "-m", "stock git commit"]),
        "stock commit",
    );
    let head_before_sl = ok(run_git(root, &["rev-parse", "HEAD"]), "rev-parse")
        .trim()
        .to_string();

    // Create a git stash and verify `arks sl` does NOT pollute Smartlog with internal stash commits.
    fs::write(root.join("classic.txt"), "stashed edit\n").unwrap();
    ok(
        run_git(root, &["stash", "push", "-m", "temp-stash"]),
        "git stash",
    );

    let sl_json = ok(run_arks(root, &["sl", "--json"]), "arks sl after stock git");
    assert!(
        !sl_json.contains("temp-stash") && !sl_json.contains("index on main"),
        "arks sl must not leak git stash internal commits:\n{sl_json}"
    );
    let rows: Vec<serde_json::Value> = serde_json::from_str(&sl_json).unwrap();
    let wc_row = rows
        .iter()
        .find(|r| r["is_working_copy"] == true)
        .expect("working copy row");
    assert_eq!(
        wc_row["commit_oid"].as_str(),
        Some(head_before_sl.as_str()),
        "reconcile_external_git must track stock git HEAD without phantom commits"
    );

    // Stock `git commit --amend` must NOT create bogus divergent changes!
    fs::write(root.join("classic.txt"), "from stock git v2\n").unwrap();
    ok(run_git(root, &["add", "classic.txt"]), "add amended");
    ok(
        run_git(root, &["commit", "--amend", "-m", "stock git amended"]),
        "git commit --amend",
    );
    let st_k = ok(
        run_arks(root, &["kinetic", "status", "--json"]),
        "kinetic status",
    );
    let st_v: serde_json::Value = serde_json::from_str(&st_k).unwrap();
    assert_eq!(
        st_v["divergent_changes"].as_u64(),
        Some(0),
        "stock git commit --amend must not create false divergent changes: {st_k}"
    );

    ok(run_git(root, &["fsck", "--full", "--strict"]), "git fsck");
}

#[test]
fn g50_modal_git_guard_conflict_fence_resolve_and_mirror_isolation() {
    if !has_stock_git() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let root = dir.path().join("repo");
    fs::create_dir_all(&root).unwrap();
    init_stock_git_repo(&root);
    ok(run_arks(&root, &["kinetic", "enable"]), "enable");

    // 1. Classic `git merge` conflict must surface in `arks conflict list` and fail-closed on mutations.
    ok(run_git(&root, &["checkout", "-b", "side"]), "checkout side");
    fs::write(root.join("a.txt"), "SIDE\nline2\n").unwrap();
    ok(
        run_git(&root, &["commit", "-am", "side edit"]),
        "commit side",
    );
    ok(run_git(&root, &["checkout", "main"]), "checkout main");
    fs::write(root.join("a.txt"), "MAIN\nline2\n").unwrap();
    ok(
        run_git(&root, &["commit", "-am", "main edit"]),
        "commit main",
    );
    let merge_out = run_git(&root, &["merge", "side"]);
    assert!(!merge_out.status.success(), "expected merge conflict");
    assert!(root.join(".git/MERGE_HEAD").is_file());

    let cl = ok(run_arks(&root, &["conflict", "list"]), "conflict list");
    assert!(
        cl.contains("a.txt"),
        "arks conflict list must report classic unmerged index conflict a.txt:\n{cl}"
    );
    let draft_blocked = run_arks(&root, &["draft", "-m", "must-block"]);
    assert!(
        !draft_blocked.status.success(),
        "mutating Kinetic command must fail closed during MERGE_HEAD conflict"
    );
    ok(run_git(&root, &["merge", "--abort"]), "merge abort");

    // 2. Algebraic Kinetic conflict commit -> plain `arks push` MUST fail closed!
    ok(
        run_arks(&root, &["compose", "main", "side", "-m", "conflict-mega"]),
        "compose conflict",
    );
    let cl2 = ok(
        run_arks(&root, &["conflict", "list", "--json"]),
        "conflict list json",
    );
    assert!(
        cl2.contains("a.txt"),
        "kinetic conflict must be listed: {cl2}"
    );

    // Editing an unrelated file + amend MUST NOT silently erase conflict_manifest!
    fs::write(root.join("unrelated.txt"), "hello\n").unwrap();
    ok(
        run_arks(&root, &["amend", "-m", "still-conflicted"]),
        "amend with conflict",
    );
    let cl3 = ok(
        run_arks(&root, &["conflict", "list"]),
        "conflict list after unrelated edit",
    );
    assert!(
        cl3.contains("a.txt"),
        "conflict_manifest must persist while conflict markers remain in a.txt:\n{cl3}"
    );

    // Push conflicted commit onto bare remote via plain `arks push` MUST be blocked by conflict fence!
    let bare = dir.path().join("remote.git");
    ok(
        run_git(
            dir.path(),
            &["init", "--bare", "-b", "main", bare.to_str().unwrap()],
        ),
        "init bare",
    );
    ok(
        run_git(&root, &["remote", "add", "origin", bare.to_str().unwrap()]),
        "add origin",
    );
    ok(
        run_git(&root, &["branch", "-f", "bad-conflict", "HEAD"]),
        "branch conflict",
    );
    let blocked_push = run_arks(&root, &["push", "origin", "bad-conflict"]);
    assert!(
        !blocked_push.status.success(),
        "plain arks push MUST refuse conflicted Kinetic commits"
    );

    // Resolve via `arks conflict resolve` -> push succeeds!
    fs::write(root.join("a.txt"), "RESOLVED\nline2\n").unwrap();
    ok(
        run_arks(&root, &["conflict", "resolve", "--json"]),
        "conflict resolve",
    );
    ok(
        run_git(&root, &["branch", "-f", "resolved-ok", "HEAD"]),
        "branch resolved",
    );
    ok(
        run_arks(&root, &["push", "origin", "resolved-ok"]),
        "push resolved",
    );

    // `arks push --mirror` MUST NOT leak `refs/arks/*` to remote!
    ok(
        run_git(&root, &["branch", "-D", "bad-conflict"]),
        "delete conflicted branch",
    );
    ok(
        run_arks(&root, &["push", "--mirror", "origin"]),
        "push mirror",
    );
    let remote_refs = ok(run_git(&bare, &["show-ref"]), "bare show-ref");
    assert!(
        !remote_refs.contains("refs/arks/"),
        "arks push --mirror MUST NEVER leak refs/arks/* to remote:\n{remote_refs}"
    );
}

#[test]
fn g50_submodules_hooks_trailer_optout_at_op_worktrees_and_gc() {
    if !has_stock_git() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let sub = dir.path().join("sub_repo");
    fs::create_dir_all(&sub).unwrap();
    init_stock_git_repo(&sub);
    let sub_head = ok(run_git(&sub, &["rev-parse", "HEAD"]), "sub head")
        .trim()
        .to_string();

    let root = dir.path().join("main_repo");
    fs::create_dir_all(&root).unwrap();
    init_stock_git_repo(&root);

    // Add a real 160000 gitlink submodule entry using stock git plumbing (no file:// protocol guard needed).
    ok(
        run_git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{sub_head},libs/sub"),
            ],
        ),
        "add gitlink",
    );
    fs::create_dir_all(root.join("libs/sub")).unwrap();
    ok(
        run_git(&root, &["commit", "-m", "add submodule gitlink"]),
        "commit gitlink",
    );

    ok(run_arks(&root, &["kinetic", "enable"]), "enable");

    // Configure regulated-repo trailer opt-out (`never`) + nested `.gitignore` with `!` negation.
    ok(
        run_git(&root, &["config", "arks.history.trailer", "never"]),
        "disable trailer",
    );
    fs::create_dir_all(root.join("nested")).unwrap();
    fs::write(root.join("nested/.gitignore"), "*.log\n!keep.log\n").unwrap();
    fs::write(root.join("nested/drop.log"), "ignore me\n").unwrap();
    fs::write(root.join("nested/keep.log"), "keep me\n").unwrap();

    // Draft + amend preserves 160000 gitlink, respects nested `.gitignore`, omits `Arks-Change-Id`!
    ok(
        run_arks(&root, &["draft", "-m", "regulated-change"]),
        "draft",
    );
    ok(
        run_arks(&root, &["amend", "-m", "regulated-change"]),
        "amend",
    );

    let head_msg = ok(run_git(&root, &["log", "-1", "--format=%B"]), "head msg");
    assert!(
        !head_msg.contains("Arks-Change-Id:"),
        "arks.history.trailer=never must omit Arks-Change-Id trailer:\n{head_msg}"
    );
    let tree_ls = ok(run_git(&root, &["ls-tree", "-r", "HEAD"]), "ls-tree");
    assert!(
        tree_ls.contains(&format!("160000 commit {sub_head}\tlibs/sub")),
        "160000 submodule gitlink MUST be preserved verbatim:\n{tree_ls}"
    );
    assert!(
        tree_ls.contains("nested/keep.log") && !tree_ls.contains("nested/drop.log"),
        "nested .gitignore + !negation must be honored:\n{tree_ls}"
    );

    // Git hook enforcement (`arks.hooks = auto` blocks on exit-1 pre-commit; `off` allows).
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let hook = root.join(".git/hooks/pre-commit");
        fs::write(&hook, "#!/bin/sh\necho HOOK_DENIED >&2\nexit 1\n").unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(root.join("a.txt"), "hook-blocked\n").unwrap();
        let blocked = run_arks(&root, &["amend", "-m", "should-fail"]);
        assert!(
            !blocked.status.success(),
            "failing pre-commit hook must block arks amend when arks.hooks=auto"
        );
        ok(
            run_git(&root, &["config", "arks.hooks", "off"]),
            "hooks off",
        );
        ok(
            run_arks(&root, &["amend", "-m", "allowed-with-hooks-off"]),
            "amend hooks off",
        );
        let _ = fs::remove_file(&hook);
    }

    // `--at-op` fails closed on mutation and works on classic `log`/`show`/`diff`/`status`.
    let ops_json = ok(run_arks(&root, &["op", "log", "--json"]), "op log");
    let ops: Vec<serde_json::Value> = serde_json::from_str(&ops_json).unwrap();
    let old_op = ops.last().unwrap()["op_id"].as_str().unwrap();
    let mut_blocked = run_arks(&root, &["--at-op", &old_op[..12], "draft", "-m", "no"]);
    assert!(
        !mut_blocked.status.success(),
        "--at-op MUST fail closed on mutating commands"
    );
    ok(
        run_arks(
            &root,
            &["--at-op", &old_op[..12], "log", "-n", "1", "--oneline"],
        ),
        "--at-op log",
    );
    ok(
        run_arks(&root, &["--at-op", &old_op[..12], "show", "--stat"]),
        "--at-op show",
    );
    ok(
        run_arks(&root, &["--at-op", &old_op[..12], "diff", "--stat"]),
        "--at-op diff",
    );
    ok(
        run_arks(&root, &["--at-op", &old_op[..12], "status", "--json"]),
        "--at-op status",
    );

    // `arks ws spawn --cow` creates a real linked worktree outside `.git/` where stock `git` & `arks` work!
    let ws_out = ok(
        run_arks(&root, &["workspace", "spawn", "w1", "--cow", "--json"]),
        "ws spawn --cow",
    );
    let ws_v: serde_json::Value = serde_json::from_str(&ws_out).unwrap();
    let ws_path = Path::new(ws_v["root_path"].as_str().unwrap());
    assert!(
        !ws_path.starts_with(root.join(".git")),
        "CoW workspace must live outside .git: {}",
        ws_path.display()
    );
    assert!(
        ws_path.join(".git").is_file(),
        "CoW workspace must have .git gitfile"
    );
    let ws_git_st = ok(
        run_git(ws_path, &["status", "--porcelain"]),
        "git status in ws",
    );
    assert!(
        ws_git_st.trim().is_empty(),
        "stock git status inside ws must be clean: {ws_git_st}"
    );
    ok(run_arks(ws_path, &["sl"]), "arks sl inside ws");
    ok(run_arks(&root, &["workspace", "remove", "w1"]), "ws remove");

    // Classic `git worktree add` linked worktree has isolated `@` and does NOT clobber main `@`!
    let wt_dir = dir.path().join("linked_wt");
    ok(
        run_git(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "wt-feat",
                wt_dir.to_str().unwrap(),
                "main",
            ],
        ),
        "git worktree add",
    );
    let main_wc_before = ok(run_arks(&root, &["revset", "@"]), "main @ before")
        .trim()
        .to_string();
    ok(
        run_arks(&wt_dir, &["draft", "-m", "linked-wt-draft"]),
        "draft in linked wt",
    );
    let main_wc_after = ok(run_arks(&root, &["revset", "@"]), "main @ after")
        .trim()
        .to_string();
    assert_eq!(
        main_wc_before, main_wc_after,
        "linked git worktree Kinetic draft MUST NOT overwrite main worktree @"
    );
    ok(
        run_git(
            &root,
            &["worktree", "remove", "--force", wt_dir.to_str().unwrap()],
        ),
        "wt remove",
    );

    // `git gc --prune=now` + `packed-refs` delete (no resurrection!) + `arks undo` + `git fsck --strict`!
    ok(
        run_git(&root, &["branch", "temp-pack-del", "main"]),
        "create temp branch",
    );
    ok(
        run_git(&root, &["gc", "--prune=now", "--aggressive"]),
        "git gc --prune=now",
    );
    ok(
        run_arks(&root, &["branch", "-D", "temp-pack-del"]),
        "delete packed branch",
    );
    let refs_after_del = ok(
        run_git(&root, &["show-ref"]),
        "show-ref after packed delete",
    );
    assert!(
        !refs_after_del.contains("refs/heads/temp-pack-del"),
        "deleted packed branch MUST NOT resurrect:\n{refs_after_del}"
    );
    ok(run_arks(&root, &["undo"]), "undo after git gc");
    ok(
        run_arks(
            &root,
            &["maintenance", "gc-journal", "--retain", "4", "--json"],
        ),
        "maintenance gc-journal",
    );
    ok(
        run_git(&root, &["fsck", "--full", "--strict"]),
        "git fsck final",
    );
}

#[test]
fn g54_lossless_roundtrip_git_kinetic_disable_purge_and_reenable() {
    if !has_stock_git() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    init_stock_git_repo(root);

    // 1. Git -> Kinetic: build 2-commit anonymous stack.
    ok(run_arks(root, &["kinetic", "enable"]), "enable 1");
    ok(run_arks(root, &["draft", "-m", "stack-part-1"]), "draft 1");
    fs::write(root.join("p1.txt"), "part 1\n").unwrap();
    ok(run_arks(root, &["amend", "-m", "stack-part-1"]), "amend 1");

    ok(run_arks(root, &["draft", "-m", "stack-part-2"]), "draft 2");
    fs::write(root.join("p2.txt"), "part 2\n").unwrap();
    ok(run_arks(root, &["amend", "-m", "stack-part-2"]), "amend 2");

    // 2. Kinetic -> Pure Stock Git (`disable --branch exported-stack --purge`):
    let dis = ok(
        run_arks(
            root,
            &[
                "kinetic",
                "disable",
                "--branch",
                "exported-stack",
                "--purge",
                "--json",
            ],
        ),
        "kinetic disable --purge",
    );
    let dis_v: serde_json::Value = serde_json::from_str(&dis).unwrap();
    assert_eq!(dis_v["ok"], true);
    assert_eq!(dis_v["purged"], true);
    assert!(
        !root.join(".git/arks/kinetic").exists() && !root.join(".git/arks/v2").exists(),
        ".git/arks/kinetic must be purged"
    );

    let refs = ok(run_git(root, &["show-ref"]), "show-ref after disable");
    assert!(
        !refs.contains("refs/arks/"),
        "zero refs/arks/* may remain after kinetic disable:\n{refs}"
    );
    assert!(refs.contains("refs/heads/exported-stack"));

    let st = ok(
        run_git(root, &["status", "--porcelain", "-b"]),
        "git status after disable",
    );
    assert!(
        st.lines().count() == 1 && st.contains("exported-stack"),
        "working tree & index must be 100% clean on exported-stack:\n{st}"
    );
    let log = ok(
        run_git(root, &["log", "--oneline", "-n", "3"]),
        "git log after disable",
    );
    assert!(
        log.contains("stack-part-2") && log.contains("stack-part-1") && log.contains("base commit"),
        "entire stack MUST survive intact in pure stock git:\n{log}"
    );
    ok(
        run_git(root, &["gc", "--prune=now"]),
        "stock git gc after disable",
    );
    ok(
        run_git(root, &["fsck", "--full", "--strict"]),
        "stock git fsck after disable",
    );

    // 3. Do pure stock git work, then re-enable Kinetic and verify lossless re-import!
    fs::write(root.join("p3.txt"), "part 3 from stock git\n").unwrap();
    ok(run_git(root, &["add", "p3.txt"]), "stock git add");
    ok(
        run_git(root, &["commit", "-m", "stock-git-part-3"]),
        "stock git commit",
    );

    ok(run_arks(root, &["kinetic", "enable"]), "re-enable");
    let sl = ok(run_arks(root, &["sl"]), "sl after re-enable");
    assert!(
        sl.contains("stock-git-part-3")
            && sl.contains("stack-part-2")
            && sl.contains("stack-part-1"),
        "re-enabled Kinetic must seamlessly include interim stock git work:\n{sl}"
    );
    ok(run_git(root, &["fsck", "--full", "--strict"]), "final fsck");
}

#[test]
fn g50_adversarial_branching_restack_dirty_disable_and_at_op_isolation() {
    if !has_stock_git() {
        return;
    }
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    init_stock_git_repo(root);
    ok(run_arks(root, &["kinetic", "enable"]), "kinetic enable");

    // 1. Branching stack: base -> R -> {childA (branch-a), childB (branch-b)}.
    // Amending R MUST restack BOTH children onto R' without cross-contaminating their trees or parents!
    ok(run_arks(root, &["draft", "-m", "root-R"]), "draft R");
    fs::write(root.join("root.txt"), "root-v1\n").unwrap();
    ok(run_arks(root, &["amend", "-m", "root-R"]), "amend R v1");
    let r_oid = ok(run_git(root, &["rev-parse", "HEAD"]), "R oid")
        .trim()
        .to_string();

    ok(run_arks(root, &["draft", "-m", "child-A"]), "draft childA");
    fs::write(root.join("branch_a.txt"), "only-a\n").unwrap();
    ok(run_arks(root, &["amend", "-m", "child-A"]), "amend childA");
    ok(
        run_git(root, &["branch", "branch-a", "HEAD"]),
        "mark branch-a",
    );

    ok(run_arks(root, &["prev"]), "back to R");
    ok(run_arks(root, &["draft", "-m", "child-B"]), "draft childB");
    fs::write(root.join("branch_b.txt"), "only-b\n").unwrap();
    ok(run_arks(root, &["amend", "-m", "child-B"]), "amend childB");
    ok(
        run_git(root, &["branch", "branch-b", "HEAD"]),
        "mark branch-b",
    );

    // Go back to R and amend R in place!
    ok(run_arks(root, &["prev"]), "back to R before amend");
    fs::write(root.join("root.txt"), "root-v2\n").unwrap();
    ok(run_arks(root, &["amend", "-m", "root-R-v2"]), "amend R");
    let r_new = ok(run_git(root, &["rev-parse", "HEAD"]), "R' oid")
        .trim()
        .to_string();
    assert_ne!(r_oid, r_new);

    // Verify branch-a and branch-b BOTH have R' as direct parent AND do NOT contain each other's files!
    let a_parent = ok(run_git(root, &["rev-parse", "branch-a^"]), "branch-a^")
        .trim()
        .to_string();
    let b_parent = ok(run_git(root, &["rev-parse", "branch-b^"]), "branch-b^")
        .trim()
        .to_string();
    assert_eq!(a_parent, r_new, "branch-a must be parented directly on R'");
    assert_eq!(b_parent, r_new, "branch-b must be parented directly on R'");

    let a_tree = ok(
        run_git(root, &["ls-tree", "--name-only", "branch-a"]),
        "branch-a tree",
    );
    let b_tree = ok(
        run_git(root, &["ls-tree", "--name-only", "branch-b"]),
        "branch-b tree",
    );
    assert!(
        a_tree.contains("branch_a.txt") && !a_tree.contains("branch_b.txt"),
        "branch-a polluted:\n{a_tree}"
    );
    assert!(
        b_tree.contains("branch_b.txt") && !b_tree.contains("branch_a.txt"),
        "branch-b polluted:\n{b_tree}"
    );
    assert_eq!(
        ok(
            run_git(root, &["show", "branch-b:root.txt"]),
            "branch-b root.txt"
        ),
        "root-v2\n"
    );

    // 2. `--at-op` read-only commands (`log -n 1`, `log --smart`, `sl`) MUST NOT mutate journal ops!
    let ops_before: usize =
        arks_kinetic::list_object_files(&root.join(".git/arks/kinetic/journal/ops"), "json")
            .unwrap()
            .len();
    let op_log = ok(run_arks(root, &["op", "log", "--json"]), "op log");
    let ops_json: serde_json::Value = serde_json::from_str(&op_log).unwrap();
    let first_op = ops_json.as_array().unwrap().last().unwrap()["op_id"]
        .as_str()
        .unwrap()
        .to_string();
    let hist_log = ok(
        run_arks(
            root,
            &["--at-op", &first_op[..12], "log", "-n", "1", "--oneline"],
        ),
        "--at-op log -n 1",
    );
    assert!(
        hist_log.contains("base commit"),
        "--at-op log -n 1 must query historical op, not live HEAD: {hist_log}"
    );
    ok(
        run_arks(root, &["--at-op", &first_op[..12], "log", "--smart"]),
        "--at-op log --smart",
    );
    ok(
        run_arks(root, &["--at-op", &first_op[..12], "sl"]),
        "--at-op sl",
    );
    let ops_after: usize =
        arks_kinetic::list_object_files(&root.join(".git/arks/kinetic/journal/ops"), "json")
            .unwrap()
            .len();
    assert_eq!(
        ops_before, ops_after,
        "read-only --at-op queries MUST NOT append journal operations"
    );

    // 3. `arks ws exec --write /tmp/...` MUST reject absolute path escapes!
    ok(
        run_arks(root, &["workspace", "spawn", "sec-ws", "--cow"]),
        "spawn sec-ws",
    );
    let escape_out = run_arks(
        root,
        &[
            "workspace",
            "exec",
            "sec-ws",
            "--write",
            "/tmp/arks_escape_probe.txt",
            "--content",
            "pwn",
        ],
    );
    assert!(
        !escape_out.status.success(),
        "ws exec --write with absolute path MUST fail closed"
    );
    assert!(!Path::new("/tmp/arks_escape_probe.txt").exists());
    ok(
        run_arks(root, &["workspace", "remove", "sec-ws"]),
        "remove sec-ws",
    );

    // 4. `arks kinetic disable --purge` MUST preserve uncommitted worktree edits AND remove intent.json!
    ok(
        run_arks(
            root,
            &["lease", "acquire", "--path", "root.txt", "--intent", "edit"],
        ),
        "acquire v2 intent lease",
    );
    assert!(
        root.join(".git/arks/leases/intent.json").is_file(),
        "intent.json must exist before purge"
    );
    fs::write(root.join("root.txt"), "root-v2-dirty-unsaved\n").unwrap();
    ok(
        run_arks(
            root,
            &["kinetic", "disable", "--branch", "saved-root", "--purge"],
        ),
        "disable --purge with dirty file",
    );
    assert_eq!(
        fs::read_to_string(root.join("root.txt")).unwrap(),
        "root-v2-dirty-unsaved\n",
        "arks kinetic disable MUST NOT overwrite uncommitted working-tree edits"
    );
    assert!(
        !root.join(".git/arks/leases/intent.json").exists(),
        "arks kinetic disable --purge MUST remove intent.json"
    );
    let diff = ok(run_git(root, &["diff"]), "git diff after dirty disable");
    assert!(
        diff.contains("root-v2-dirty-unsaved"),
        "stock git diff must cleanly show preserved uncommitted edit:\n{diff}"
    );
}

#[test]
fn g54_portable_git_notes_history_and_remote_roundtrip() {
    if !has_stock_git() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("remote.git");
    let repo1 = tmp.path().join("repo1");
    let repo2 = tmp.path().join("repo2");
    fs::create_dir_all(&bare).unwrap();
    fs::create_dir_all(&repo1).unwrap();

    ok(
        run_git(&bare, &["init", "--bare", "-b", "main"]),
        "init bare remote",
    );
    init_stock_git_repo(&repo1);
    ok(
        run_git(&repo1, &["remote", "add", "origin", bare.to_str().unwrap()]),
        "add origin",
    );
    ok(
        run_git(&repo1, &["push", "-u", "origin", "main"]),
        "initial push main",
    );

    // (a) `arks kinetic enable` creates `.git/arks/kinetic/` (NOT `arks/v2/`) and wires
    //     Git's native `notes.rewriteRef` and `notes.rewrite.{amend,rebase}` settings.
    ok(run_arks(&repo1, &["kinetic", "enable"]), "kinetic enable");
    assert!(
        repo1.join(".git/arks/kinetic").is_dir(),
        ".git/arks/kinetic/ must exist after kinetic enable"
    );
    assert!(
        !repo1.join(".git/arks/v2").exists(),
        "legacy .git/arks/v2/ must NEVER be created"
    );
    let rewrite_refs = ok(
        run_git(&repo1, &["config", "--get-all", "notes.rewriteRef"]),
        "git config notes.rewriteRef",
    );
    assert!(
        rewrite_refs
            .lines()
            .any(|l| l.trim() == "refs/notes/arks/*"),
        "notes.rewriteRef must include refs/notes/arks/*, got:\n{rewrite_refs}"
    );
    assert_eq!(
        ok(
            run_git(
                &repo1,
                &["config", "--bool", "--get", "notes.rewrite.amend"]
            ),
            "notes.rewrite.amend",
        )
        .trim(),
        "true"
    );
    assert_eq!(
        ok(
            run_git(
                &repo1,
                &["config", "--bool", "--get", "notes.rewrite.rebase"]
            ),
            "notes.rewrite.rebase",
        )
        .trim(),
        "true"
    );

    // Disable commit-message trailers (`arks.history.trailer = never`) so the test proves
    // ChangeUid + evolution metadata travel purely via `refs/notes/arks/meta` without mutating commits.
    ok(
        run_git(&repo1, &["config", "arks.history.trailer", "never"]),
        "set arks.history.trailer=never",
    );

    // (b) Kinetic draft + amend + sandbox attestation auto-mirror to `refs/notes/arks/meta`
    //     and are directly readable by real stock `git notes` and `git log --notes=arks/meta`.
    let draft_json = ok(
        run_arks(&repo1, &["draft", "-m", "feat: portable change", "--json"]),
        "arks draft",
    );
    let draft_v: serde_json::Value = serde_json::from_str(&draft_json).unwrap();
    let draft_uid = draft_v["change_uid"].as_str().unwrap().to_string();
    let draft_oid = draft_v["commit_oid"].as_str().unwrap().to_string();

    fs::write(repo1.join("portable.txt"), "hello portable notes\n").unwrap();
    let amend_json = ok(
        run_arks(
            &repo1,
            &["amend", "-m", "feat: portable change v2", "--json"],
        ),
        "arks amend",
    );
    let amend_v: serde_json::Value = serde_json::from_str(&amend_json).unwrap();
    let amended_oid = amend_v["commit_oid"].as_str().unwrap().to_string();
    assert_eq!(amend_v["change_uid"].as_str().unwrap(), draft_uid);
    assert_ne!(amended_oid, draft_oid);

    let head_msg = ok(run_git(&repo1, &["log", "-1", "--format=%B"]), "head msg");
    assert!(
        !head_msg.contains("Arks-Change-Id:"),
        "arks.history.trailer=never must omit commit message trailer:\n{head_msg}"
    );

    let stock_note_raw = ok(
        run_git(&repo1, &["notes", "--ref=arks/meta", "show", "HEAD"]),
        "stock git notes show HEAD",
    );
    let stock_note: serde_json::Value = serde_json::from_str(&stock_note_raw).unwrap();
    assert_eq!(stock_note["schema"], 1);
    assert_eq!(stock_note["change_uid"].as_str().unwrap(), draft_uid);
    let preds = stock_note["predecessors"].as_array().unwrap();
    assert!(
        preds.iter().any(|p| p.as_str() == Some(draft_oid.as_str())),
        "note predecessors must record pre-amend commit oid:\n{stock_note_raw}"
    );

    let stock_log = ok(
        run_git(&repo1, &["log", "-1", "--notes=arks/meta"]),
        "stock git log --notes=arks/meta",
    );
    assert!(
        stock_log.contains("Notes (arks/meta):") && stock_log.contains(&draft_uid),
        "stock git log --notes=arks/meta must render note:\n{stock_log}"
    );

    // Verify sandbox commit + eval attestation mirrors attestation summary into `refs/notes/arks/meta`.
    ok(
        run_arks(
            &repo1,
            &["sandbox", "fork", "--count", "1", "--prefix", "sbx"],
        ),
        "sandbox fork",
    );
    ok(
        run_arks(
            &repo1,
            &[
                "sandbox",
                "write",
                "sbx-00",
                "attest.txt",
                "--content",
                "verified\n",
            ],
        ),
        "sandbox write",
    );
    let sbx_commit_json = ok(
        run_arks(
            &repo1,
            &[
                "sandbox",
                "commit",
                "sbx-00",
                "-m",
                "sbx attested",
                "--json",
            ],
        ),
        "sandbox commit",
    );
    let sbx_v: serde_json::Value = serde_json::from_str(&sbx_commit_json).unwrap();
    let sbx_oid = sbx_v["commit_oid"].as_str().unwrap().to_string();
    let sbx_uid = sbx_v["change_uid"].as_str().unwrap().to_string();
    ok(
        run_arks(
            &repo1,
            &[
                "sandbox",
                "eval",
                "sbx-00",
                "--policy",
                "ci-smoke",
                "--",
                arks_bin(),
                "--version",
            ],
        ),
        "sandbox eval",
    );
    let sbx_note_raw = ok(
        run_git(&repo1, &["notes", "--ref=arks/meta", "show", &sbx_oid]),
        "stock git notes show sandbox commit",
    );
    let sbx_note: serde_json::Value = serde_json::from_str(&sbx_note_raw).unwrap();
    assert_eq!(sbx_note["change_uid"].as_str().unwrap(), sbx_uid);
    assert!(
        sbx_note["attestations"]
            .as_array()
            .unwrap()
            .iter()
            .any(|a| a["policy_id"] == "ci-smoke" && a["exit_code"] == 0),
        "sandbox eval attestation must be mirrored into refs/notes/arks/meta:\n{sbx_note_raw}"
    );
    ok(
        run_arks(&repo1, &["sandbox", "discard", "sbx-00"]),
        "sandbox discard",
    );

    // (c) Pure stock `git commit --amend -m "stock amended"` carries the arks Change-ID note
    //     forward automatically via `notes.rewriteRef`!
    ok(
        run_git(&repo1, &["checkout", "-B", "main"]),
        "attach main to amended draft",
    );
    ok(
        run_git(&repo1, &["commit", "--amend", "-m", "stock amended"]),
        "stock git commit --amend",
    );
    let stock_amended_oid = ok(run_git(&repo1, &["rev-parse", "HEAD"]), "stock amended oid")
        .trim()
        .to_string();
    assert_ne!(stock_amended_oid, amended_oid);
    let carried_note_raw = ok(
        run_git(&repo1, &["notes", "--ref=arks/meta", "show", "HEAD"]),
        "note carried across stock git commit --amend",
    );
    let carried_note: serde_json::Value = serde_json::from_str(&carried_note_raw).unwrap();
    assert_eq!(
        carried_note["change_uid"].as_str().unwrap(),
        draft_uid,
        "notes.rewriteRef must preserve exact ChangeUid across stock git commit --amend"
    );

    // (d) Push branch + `arks history sync origin` to plain bare Git remote -> fresh `git clone`
    //     -> `arks kinetic enable` + `arks history sync origin` reconstructs exact original
    //     ChangeUid and evolution metadata on the fresh clone!
    ok(
        run_arks(&repo1, &["push", "origin", "main"]),
        "push main to bare remote",
    );
    let push_sync_raw = ok(
        run_arks(&repo1, &["history", "sync", "origin", "--json"]),
        "arks history sync origin (push)",
    );
    let push_sync: serde_json::Value = serde_json::from_str(&push_sync_raw).unwrap();
    assert_eq!(push_sync["ok"], true);
    assert_eq!(push_sync["pushed"], true);

    let bare_refs = ok(run_git(&bare, &["show-ref"]), "bare show-ref");
    assert!(
        bare_refs.contains("refs/notes/arks/meta"),
        "bare remote must store refs/notes/arks/meta:\n{bare_refs}"
    );

    ok(
        run_git(
            tmp.path(),
            &["clone", bare.to_str().unwrap(), repo2.to_str().unwrap()],
        ),
        "fresh stock git clone",
    );
    ok(
        run_git(&repo2, &["config", "user.name", "Clone User"]),
        "clone user.name",
    );
    ok(
        run_git(&repo2, &["config", "user.email", "clone@example.com"]),
        "clone user.email",
    );
    let clone_msg = ok(run_git(&repo2, &["log", "-1", "--format=%B"]), "clone msg");
    assert!(
        !clone_msg.contains("Arks-Change-Id:"),
        "cloned commit must have zero trailers so recovery comes strictly from notes"
    );

    ok(
        run_arks(&repo2, &["kinetic", "enable"]),
        "repo2 kinetic enable",
    );
    let fetch_sync_raw = ok(
        run_arks(&repo2, &["history", "sync", "origin", "--json"]),
        "repo2 history sync origin",
    );
    let fetch_sync: serde_json::Value = serde_json::from_str(&fetch_sync_raw).unwrap();
    assert_eq!(fetch_sync["ok"], true);
    assert_eq!(fetch_sync["fetched"], true);
    assert!(
        fetch_sync["imported"].as_u64().unwrap() >= 1,
        "fresh clone must import >=1 envelope from refs/notes/arks/meta:\n{fetch_sync_raw}"
    );

    let sl_clone_raw = ok(run_arks(&repo2, &["sl", "--json"]), "repo2 sl --json");
    let sl_clone: serde_json::Value = serde_json::from_str(&sl_clone_raw).unwrap();
    let head_row = sl_clone
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["commit_oid"].as_str() == Some(stock_amended_oid.as_str()))
        .expect("cloned HEAD row present in sl --json");
    assert_eq!(
        head_row["change_uid"].as_str().unwrap(),
        draft_uid,
        "fresh clone MUST reconstruct exact original ChangeUid from refs/notes/arks/meta"
    );

    let meta_file = arks_kinetic::resolve_object_path(
        &repo2.join(".git/arks/kinetic/meta"),
        &stock_amended_oid,
        "json",
    )
    .expect("reconstructed envelope must exist in sharded or flat meta dir");
    assert!(
        meta_file.is_file(),
        "reconstructed envelope must exist at {}",
        meta_file.display()
    );
    let env_raw = fs::read_to_string(&meta_file).unwrap();
    let env_v: serde_json::Value = serde_json::from_str(&env_raw).unwrap();
    assert!(
        !env_v["predecessors"].as_array().unwrap().is_empty(),
        "reconstructed envelope must preserve evolution predecessors:\n{env_raw}"
    );

    ok(
        run_git(&repo1, &["fsck", "--full", "--strict"]),
        "repo1 fsck",
    );
    ok(run_git(&bare, &["fsck", "--full", "--strict"]), "bare fsck");
    ok(
        run_git(&repo2, &["fsck", "--full", "--strict"]),
        "repo2 fsck",
    );

    // (e) `arks history --help` / `arks history status --json` pass under `arks` personality
    //     and are strictly isolated from `ARKS_PERSONALITY=git` and `ARKS_PERSONALITY=gh`.
    let hist_help = ok(
        run_arks(&repo2, &["history", "--help"]),
        "arks history --help",
    );
    assert!(hist_help.contains("Usage:"));

    let hist_status_raw = ok(
        run_arks(&repo2, &["history", "status", "--json"]),
        "arks history status --json",
    );
    let hist_status: serde_json::Value = serde_json::from_str(&hist_status_raw).unwrap();
    assert_eq!(hist_status["ok"], true);
    assert_eq!(hist_status["kinetic_enabled"], true);
    assert_eq!(hist_status["notes_ref"], "refs/notes/arks/meta");
    assert_eq!(hist_status["notes_rewrite_configured"], true);
    assert!(hist_status["notes_count"].as_u64().unwrap() >= 1);
    assert!(hist_status["local_envelopes_count"].as_u64().unwrap() >= 1);

    for sub in ["status", "export"] {
        let git_hist = run_bin(
            arks_bin(),
            &repo2,
            &["history", sub],
            &[("ARKS_PERSONALITY", "git")],
        );
        assert!(
            !git_hist.status.success(),
            "ARKS_PERSONALITY=git MUST reject Kinetic `history {sub}`"
        );
    }
    let gh_hist = run_bin(
        arks_bin(),
        &repo2,
        &["history"],
        &[("ARKS_PERSONALITY", "gh")],
    );
    assert!(
        !gh_hist.status.success(),
        "ARKS_PERSONALITY=gh MUST reject `history`"
    );
}

#[test]
fn g54_history_reword_non_ff_prefetch_auto_guard_and_kinetic_mirroring() {
    if !has_stock_git() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let bare = tmp.path().join("origin.git");
    ok(
        run_git(tmp.path(), &["init", "--bare", bare.to_str().unwrap()]),
        "init bare origin",
    );

    let seed = tmp.path().join("seed");
    fs::create_dir_all(&seed).unwrap();
    ok(run_git(&seed, &["init", "-b", "main"]), "init seed");
    ok(run_git(&seed, &["config", "user.name", "Seed"]), "name");
    ok(
        run_git(&seed, &["config", "user.email", "seed@example.invalid"]),
        "email",
    );
    fs::write(seed.join("base.txt"), "base\n").unwrap();
    ok(run_git(&seed, &["add", "base.txt"]), "add base");
    ok(run_git(&seed, &["commit", "-m", "initial base"]), "commit");

    // 1. `history reword` works cleanly under BOTH `arks` and `git` personalities.
    ok(
        run_arks(&seed, &["history", "reword", "HEAD", "-m", "reworded arks"]),
        "arks history reword",
    );
    let subject_arks = ok(run_git(&seed, &["log", "-1", "--format=%s"]), "log arks");
    assert_eq!(subject_arks.trim(), "reworded arks");

    ok(
        run_bin(
            arks_bin(),
            &seed,
            &["history", "reword", "HEAD", "-m", "reworded git"],
            &[("ARKS_PERSONALITY", "git")],
        ),
        "git personality history reword",
    );
    let subject_git = ok(run_git(&seed, &["log", "-1", "--format=%s"]), "log git");
    assert_eq!(subject_git.trim(), "reworded git");

    ok(
        run_git(&seed, &["remote", "add", "origin", bare.to_str().unwrap()]),
        "add origin",
    );
    ok(
        run_git(&seed, &["push", "-u", "origin", "main"]),
        "push main",
    );
    ok(
        run_git(&bare, &["symbolic-ref", "HEAD", "refs/heads/main"]),
        "bare HEAD",
    );

    // 2. `--enable-auto` rejects raw path/URL target cleanly without mutating `.git/config`.
    let bad_auto = run_arks(
        &seed,
        &["history", "sync", bare.to_str().unwrap(), "--enable-auto"],
    );
    assert!(
        !bad_auto.status.success(),
        "`arks history sync <raw-path> --enable-auto` MUST be rejected"
    );
    let seed_cfg = fs::read_to_string(seed.join(".git/config")).unwrap();
    assert!(
        !seed_cfg.contains("arks/history") && !seed_cfg.contains("refs/notes/arks/*"),
        "rejected --enable-auto must not mutate .git/config:\n{seed_cfg}"
    );

    // 3. Local-remote non-FF notes push guard + `fetch --prefetch` guard.
    let clone_a = tmp.path().join("clone_a");
    let clone_b = tmp.path().join("clone_b");
    for (dir, label) in [(&clone_a, "clone_a"), (&clone_b, "clone_b")] {
        ok(
            run_git(
                tmp.path(),
                &["clone", bare.to_str().unwrap(), dir.to_str().unwrap()],
            ),
            label,
        );
        ok(run_git(dir, &["config", "user.name", label]), "name");
        ok(
            run_git(dir, &["config", "user.email", "dev@example.invalid"]),
            "email",
        );
        ok(run_arks(dir, &["kinetic", "enable"]), "kinetic enable");
    }

    ok(run_arks(&clone_a, &["draft", "-m", "draft A"]), "draft A");
    fs::write(clone_a.join("a.txt"), "a\n").unwrap();
    ok(run_arks(&clone_a, &["amend", "-m", "draft A"]), "amend A");
    let push_a_raw = ok(
        run_arks(
            &clone_a,
            &["history", "sync", "origin", "--push-only", "--json"],
        ),
        "clone_a push-only notes",
    );
    let push_a: serde_json::Value = serde_json::from_str(&push_a_raw).unwrap();
    assert_eq!(push_a["pushed"], true);
    let bare_notes_after_a = ok(
        run_git(&bare, &["rev-parse", "refs/notes/arks/meta"]),
        "bare notes after a",
    )
    .trim()
    .to_string();

    // clone_b creates an independent note history without fetching clone_a's notes first.
    ok(run_arks(&clone_b, &["draft", "-m", "draft B"]), "draft B");
    fs::write(clone_b.join("b.txt"), "b\n").unwrap();
    ok(run_arks(&clone_b, &["amend", "-m", "draft B"]), "amend B");
    let push_b_raw = ok(
        run_arks(
            &clone_b,
            &["history", "sync", "origin", "--push-only", "--json"],
        ),
        "clone_b push-only notes (non-FF)",
    );
    let push_b: serde_json::Value = serde_json::from_str(&push_b_raw).unwrap();
    assert_eq!(
        push_b["pushed"], false,
        "divergent local-remote notes push MUST NOT overwrite remote: {push_b_raw}"
    );
    assert!(
        push_b["push_warning"]
            .as_str()
            .unwrap_or("")
            .contains("non-fast-forward"),
        "expected non-fast-forward push_warning: {push_b_raw}"
    );
    let bare_notes_still_a = ok(
        run_git(&bare, &["rev-parse", "refs/notes/arks/meta"]),
        "bare notes unchanged",
    )
    .trim()
    .to_string();
    assert_eq!(
        bare_notes_still_a, bare_notes_after_a,
        "non-FF local notes push MUST leave bare remote ref untouched"
    );

    // `arks fetch --prefetch` MUST NOT mutate `refs/notes/arks/meta` even when `arks.history.sync = both`.
    ok(
        run_git(&clone_b, &["config", "arks.history.sync", "both"]),
        "set sync=both",
    );
    let notes_before_prefetch = ok(
        run_git(&clone_b, &["rev-parse", "refs/notes/arks/meta"]),
        "notes before prefetch",
    )
    .trim()
    .to_string();
    ok(
        run_arks(&clone_b, &["fetch", "--prefetch", "origin"]),
        "arks fetch --prefetch",
    );
    let notes_after_prefetch = ok(
        run_git(&clone_b, &["rev-parse", "refs/notes/arks/meta"]),
        "notes after prefetch",
    )
    .trim()
    .to_string();
    assert_eq!(
        notes_after_prefetch, notes_before_prefetch,
        "arks fetch --prefetch MUST NOT mutate refs/notes/arks/meta"
    );

    // Full `arks history sync origin` merges cleanly and then fast-forward pushes!
    let sync_b_raw = ok(
        run_arks(&clone_b, &["history", "sync", "origin", "--json"]),
        "clone_b full history sync",
    );
    let sync_b: serde_json::Value = serde_json::from_str(&sync_b_raw).unwrap();
    assert_eq!(
        sync_b["pushed"], true,
        "merged sync must push: {sync_b_raw}"
    );

    // 4. Auto-mirroring in `split`, `fold`, and `compose`.
    let kin = tmp.path().join("kin_mirror");
    fs::create_dir_all(&kin).unwrap();
    ok(
        run_arks(&kin, &["init", "--kinetic", "-b", "main"]),
        "init kinetic",
    );
    ok(run_git(&kin, &["config", "user.name", "Kin"]), "name");
    ok(
        run_git(&kin, &["config", "user.email", "kin@example.invalid"]),
        "email",
    );
    fs::write(kin.join("init.txt"), "init\n").unwrap();
    ok(run_git(&kin, &["add", "init.txt"]), "add");
    ok(run_git(&kin, &["commit", "-m", "root"]), "commit");

    ok(run_arks(&kin, &["draft", "-m", "two files"]), "draft");
    fs::write(kin.join("p1.txt"), "part 1\n").unwrap();
    fs::write(kin.join("p2.txt"), "part 2\n").unwrap();
    ok(run_arks(&kin, &["amend", "-m", "two files"]), "amend");

    let split_raw = ok(
        run_arks(&kin, &["split", "--paths", "p1.txt", "--json"]),
        "arks split",
    );
    let split_v: serde_json::Value = serde_json::from_str(&split_raw).unwrap();
    let c1 = split_v["first_commit_oid"].as_str().unwrap();
    let c2 = split_v["second_commit_oid"].as_str().unwrap();
    for oid in [c1, c2] {
        let note = ok(
            run_git(&kin, &["notes", "--ref=arks/meta", "show", oid]),
            &format!("split note for {oid}"),
        );
        assert!(note.contains("change_uid"), "missing split note: {note}");
    }

    let fold_raw = ok(run_arks(&kin, &["fold", "--json"]), "arks fold");
    let fold_v: serde_json::Value = serde_json::from_str(&fold_raw).unwrap();
    let folded = fold_v["commit_oid"].as_str().unwrap();
    let fold_note = ok(
        run_git(&kin, &["notes", "--ref=arks/meta", "show", folded]),
        "fold note",
    );
    assert!(
        fold_note.contains("change_uid"),
        "missing fold note: {fold_note}"
    );

    // Create two sibling drafts and compose them.
    ok(run_arks(&kin, &["draft", "-m", "stream 1"]), "draft s1");
    fs::write(kin.join("s1.txt"), "s1\n").unwrap();
    ok(run_arks(&kin, &["amend", "-m", "stream 1"]), "amend s1");
    let s1_oid = ok(run_git(&kin, &["rev-parse", "HEAD"]), "s1 oid")
        .trim()
        .to_string();
    ok(run_arks(&kin, &["prev"]), "prev");
    ok(run_arks(&kin, &["draft", "-m", "stream 2"]), "draft s2");
    fs::write(kin.join("s2.txt"), "s2\n").unwrap();
    ok(run_arks(&kin, &["amend", "-m", "stream 2"]), "amend s2");
    let s2_oid = ok(run_git(&kin, &["rev-parse", "HEAD"]), "s2 oid")
        .trim()
        .to_string();

    let comp_raw = ok(
        run_arks(&kin, &["compose", &s1_oid, &s2_oid, "--json"]),
        "arks compose",
    );
    let comp_v: serde_json::Value = serde_json::from_str(&comp_raw).unwrap();
    let comp_oid = comp_v["commit_oid"].as_str().unwrap();
    let comp_note = ok(
        run_git(&kin, &["notes", "--ref=arks/meta", "show", comp_oid]),
        "compose note",
    );
    assert!(
        comp_note.contains("change_uid"),
        "missing compose note: {comp_note}"
    );
}
