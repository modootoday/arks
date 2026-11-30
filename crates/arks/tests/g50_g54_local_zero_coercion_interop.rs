//! PR 2 End-to-End Local Zero-Coercion Cross-Mode Interoperability Suite (`G50` & `G54`).
//!
//! Verifies bidirectional interoperability between pure stock `git` and `arks` Kinetic v2.0:
//! - Colocated detached-`HEAD` + `.git/index` sync (zero inverse-delete `D`, zero split-brain)
//! - External stock `git` mutations reconciled without phantom commits or false divergence
//! - Plain `arks push` conflict fence, `arks conflict resolve`, and `--mirror` `refs/arks/*` isolation
//! - Fail-closed guard on modal Git states (`MERGE_HEAD`, unmerged index stages 1-3)
//! - Submodule `160000` preservation, nested `.gitignore` + `!` negation, `kinetic.hooks`,
//!   `kinetic.commit.change-id-trailer = never`, and universal read-only `--at-op`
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
        run_git(
            &root,
            &["config", "kinetic.commit.change-id-trailer", "never"],
        ),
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
        "change-id-trailer=never must omit Arks-Change-Id trailer:\n{head_msg}"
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

    // Git hook enforcement (`kinetic.hooks = auto` blocks on exit-1 pre-commit; `off` allows).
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
            "failing pre-commit hook must block arks amend when kinetic.hooks=auto"
        );
        ok(
            run_git(&root, &["config", "kinetic.hooks", "off"]),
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
        !root.join(".git/arks/v2").exists(),
        ".git/arks/v2 must be purged"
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
    let ops_before: usize = fs::read_dir(root.join(".git/arks/v2/journal/ops"))
        .unwrap()
        .count();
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
    let ops_after: usize = fs::read_dir(root.join(".git/arks/v2/journal/ops"))
        .unwrap()
        .count();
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

    // 4. `arks kinetic disable --purge` MUST preserve uncommitted worktree edits AND remove intent_v2.json!
    ok(
        run_arks(
            root,
            &["lease", "acquire", "--path", "root.txt", "--intent", "edit"],
        ),
        "acquire v2 intent lease",
    );
    assert!(
        root.join(".git/arks/leases/intent_v2.json").is_file(),
        "intent_v2.json must exist before purge"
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
        !root.join(".git/arks/leases/intent_v2.json").exists(),
        "arks kinetic disable --purge MUST remove intent_v2.json"
    );
    let diff = ok(run_git(root, &["diff"]), "git diff after dirty disable");
    assert!(
        diff.contains("root-v2-dirty-unsaved"),
        "stock git diff must cleanly show preserved uncommitted edit:\n{diff}"
    );
}
