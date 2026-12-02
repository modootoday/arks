//! G67 Wave 6A Lane B integration suite:
//! - Multi-workspace Git worktree colocation (`arks ws spawn --colocate`, `arks ws list`, `arks ws remove`)
//! - Fail-closed validation of `--colocate` with `--in-memory` and `--vfs`
//! - `Arks-Change-Id` / `Change-Id` & `git-patch-id --stable` survival across `git commit --amend`,
//!   `git rebase`, and `arks stack sync --json`
//! - `arks_kinetic::envelope::extract_any_change_id_string` format & Markdown fence safety

use arks_kinetic::envelope::{
    CHANGE_ID_TRAILER_KEY, ChangeUid, STACK_TRAILER_KEY, STANDARD_CHANGE_ID_TRAILER_KEY,
    extract_any_change_id_string, extract_change_id_trailer, extract_stack_trailer,
};
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn stock_git_available() -> bool {
    Command::new("git")
        .arg("--version")
        .output()
        .is_ok_and(|o| o.status.success())
}

fn run_arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "G67 Tester")
        .env("GIT_AUTHOR_EMAIL", "g67-tester@local")
        .env("GIT_COMMITTER_NAME", "G67 Tester")
        .env("GIT_COMMITTER_EMAIL", "g67-tester@local")
        .env("ARKS_ACTOR", "g67-tester")
        .output()
        .expect("spawn arks")
}

fn run_git(cwd: &Path, args: &[&str]) -> Output {
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "G67 Git User")
        .env("GIT_AUTHOR_EMAIL", "g67-git@local")
        .env("GIT_COMMITTER_NAME", "G67 Git User")
        .env("GIT_COMMITTER_EMAIL", "g67-git@local")
        .output()
        .expect("spawn git")
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn norm_path(p: &Path) -> String {
    let resolved = fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    let raw = resolved.to_string_lossy();
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(&raw);
    stripped.replace('\\', "/")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct PorcelainWorktree {
    path: String,
    head: Option<String>,
    branch: Option<String>,
    detached: bool,
}

fn parse_git_worktree_porcelain(raw: &str) -> Vec<PorcelainWorktree> {
    let mut entries = Vec::new();
    let mut current: Option<PorcelainWorktree> = None;

    for line in raw.lines() {
        if line.trim().is_empty() {
            if let Some(wt) = current.take() {
                entries.push(wt);
            }
            continue;
        }
        if let Some(path) = line.strip_prefix("worktree ") {
            if let Some(wt) = current.take() {
                entries.push(wt);
            }
            current = Some(PorcelainWorktree {
                path: norm_path(Path::new(path.trim())),
                head: None,
                branch: None,
                detached: false,
            });
        } else if let Some(head) = line.strip_prefix("HEAD ") {
            if let Some(ref mut wt) = current {
                wt.head = Some(head.trim().to_string());
            }
        } else if let Some(branch) = line.strip_prefix("branch ") {
            if let Some(ref mut wt) = current {
                wt.branch = Some(branch.trim().to_string());
            }
        } else if line.trim() == "detached" {
            if let Some(ref mut wt) = current {
                wt.detached = true;
            }
        }
    }
    if let Some(wt) = current.take() {
        entries.push(wt);
    }
    entries
}

#[test]
fn g67_ws_spawn_colocate_linked_worktree_and_concurrent_commits() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("main-repo");
    fs::create_dir_all(&root).expect("mkdir main-repo");

    assert_ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("README.md"), "# Colocate Repo\n").expect("write README");
    fs::write(root.join("shared.txt"), "base-line\n").expect("write shared");
    assert_ok(&run_arks(&root, &["add", "."]), "add base");
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: initial"]),
        "commit base",
    );

    let base_oid = assert_ok(&run_arks(&root, &["rev-parse", "HEAD"]), "rev-parse HEAD")
        .trim()
        .to_string();

    // 1. Spawn a colocated workspace backed by a genuine Git linked worktree.
    let spawn_out = assert_ok(
        &run_arks(&root, &["ws", "spawn", "agent-w1", "--colocate", "--json"]),
        "ws spawn --colocate",
    );
    let spawn_json: serde_json::Value = serde_json::from_str(&spawn_out).expect("spawn json");
    assert_eq!(spawn_json["workspace_id"], "agent-w1");
    assert_eq!(spawn_json["colocated"], true);
    let ws_path_str = spawn_json["git_worktree_path"]
        .as_str()
        .expect("git_worktree_path present");
    let ws_path = PathBuf::from(ws_path_str);
    assert!(ws_path.is_dir(), "workspace root must exist: {ws_path_str}");
    assert!(
        !ws_path.starts_with(root.join(".git")),
        "colocated workspace must live outside .git"
    );

    // 2. Verify gitrepository-layout(5) linked-worktree metadata files directly.
    let admin_dir = root.join(".git").join("worktrees").join("arks-agent-w1");
    assert!(
        admin_dir.is_dir(),
        "admin dir must exist: {}",
        admin_dir.display()
    );
    assert_eq!(
        fs::read_to_string(admin_dir.join("commondir")).expect("read commondir"),
        "../..\n"
    );
    assert_eq!(
        fs::read_to_string(admin_dir.join("HEAD"))
            .expect("read HEAD")
            .trim(),
        base_oid
    );
    assert!(
        admin_dir.join("index").is_file(),
        "worktree index must exist"
    );
    let gitdir_ptr = fs::read_to_string(admin_dir.join("gitdir")).expect("read gitdir");
    assert!(
        !gitdir_ptr.contains('\\'),
        "gitdir must use normalized `/` separators: {gitdir_ptr}"
    );
    assert_eq!(gitdir_ptr.trim(), format!("{}/.git", norm_path(&ws_path)));
    let ws_gitfile = fs::read_to_string(ws_path.join(".git")).expect("read ws .git");
    assert!(
        !ws_gitfile.contains('\\'),
        "<ws>/.git must use normalized `/` separators: {ws_gitfile}"
    );
    assert_eq!(
        ws_gitfile.trim(),
        format!("gitdir: {}", norm_path(&admin_dir))
    );

    // 3. Verify `arks ws list` (JSON and text) surfaces `colocated` and `git_worktree_path`
    // matching stock `git worktree list --porcelain`.
    let list_json_raw = assert_ok(
        &run_arks(&root, &["ws", "list", "--json"]),
        "ws list --json",
    );
    let list_json: serde_json::Value = serde_json::from_str(&list_json_raw).expect("list json");
    let list_arr = list_json.as_array().expect("list array");
    assert_eq!(list_arr.len(), 1);
    assert_eq!(list_arr[0]["workspace_id"], "agent-w1");
    assert_eq!(list_arr[0]["colocated"], true);
    assert_eq!(list_arr[0]["git_worktree_path"], norm_path(&ws_path));
    assert_eq!(list_arr[0]["current_commit_oid"], base_oid);

    let list_text = assert_ok(&run_arks(&root, &["ws", "list"]), "ws list text");
    assert!(
        list_text.contains("colocated=true") && list_text.contains(&norm_path(&ws_path)),
        "ws list text must surface colocation: {list_text}"
    );

    let has_git = stock_git_available();
    if has_git {
        let wt_porcelain = assert_ok(
            &run_git(&root, &["worktree", "list", "--porcelain"]),
            "git worktree list --porcelain",
        );
        let parsed = parse_git_worktree_porcelain(&wt_porcelain);
        assert_eq!(parsed.len(), 2, "expected main + agent-w1:\n{wt_porcelain}");
        assert!(
            parsed.iter().any(|w| w.path == norm_path(&root)),
            "main worktree missing from git worktree list:\n{wt_porcelain}"
        );
        let agent_wt = parsed
            .iter()
            .find(|w| w.path == norm_path(&ws_path))
            .expect("agent-w1 worktree must appear in git worktree list");
        assert_eq!(agent_wt.head.as_deref(), Some(base_oid.as_str()));
    }

    // 4. Commit concurrently in main repo AND inside `agent-w1` without phantom inverse deletions!
    fs::write(root.join("main_only.txt"), "main concurrent work\n").expect("write main_only");
    if has_git {
        assert_ok(&run_git(&root, &["add", "main_only.txt"]), "git add main");
        assert_ok(
            &run_git(&root, &["commit", "-m", "feat: main concurrent commit"]),
            "git commit main",
        );
    } else {
        assert_ok(&run_arks(&root, &["add", "main_only.txt"]), "arks add main");
        assert_ok(
            &run_arks(&root, &["commit", "-m", "feat: main concurrent commit"]),
            "arks commit main",
        );
    }

    fs::write(ws_path.join("agent_only.txt"), "agent concurrent work\n").expect("write agent_only");
    if has_git {
        assert_ok(&run_git(&ws_path, &["add", "agent_only.txt"]), "git add ws");
        assert_ok(
            &run_git(&ws_path, &["commit", "-m", "feat: agent-w1 stock commit"]),
            "git commit ws",
        );
    } else {
        assert_ok(
            &run_arks(&ws_path, &["add", "agent_only.txt"]),
            "arks add ws",
        );
        assert_ok(
            &run_arks(&ws_path, &["commit", "-m", "feat: agent-w1 commit"]),
            "arks commit ws",
        );
    }

    // Also run a Kinetic draft inside `agent-w1` and confirm zero cross-worktree corruption!
    assert_ok(
        &run_arks(&ws_path, &["draft", "-m", "feat: agent-w1 kinetic draft"]),
        "arks draft inside ws",
    );
    fs::write(ws_path.join("agent_draft.txt"), "kinetic draft payload\n")
        .expect("write agent_draft");
    assert_ok(
        &run_arks(&ws_path, &["amend", "-m", "feat: agent-w1 kinetic draft"]),
        "arks amend inside ws",
    );

    let ws_live_head = assert_ok(
        &run_arks(&ws_path, &["rev-parse", "HEAD"]),
        "rev-parse ws HEAD",
    )
    .trim()
    .to_string();
    let main_live_head = assert_ok(
        &run_arks(&root, &["rev-parse", "HEAD"]),
        "rev-parse main HEAD",
    )
    .trim()
    .to_string();
    assert_ne!(ws_live_head, main_live_head);
    assert_ne!(ws_live_head, base_oid);

    // Neither worktree has phantom inverse deletions or cross-contamination.
    assert!(root.join("main_only.txt").is_file());
    assert!(!root.join("agent_only.txt").exists());
    assert!(!root.join("agent_draft.txt").exists());
    assert!(ws_path.join("agent_only.txt").is_file());
    assert!(ws_path.join("agent_draft.txt").is_file());
    assert!(!ws_path.join("main_only.txt").exists());

    // `arks ws list --json` reflects the updated live HEAD of `agent-w1`.
    let list_after = assert_ok(&run_arks(&root, &["ws", "list", "--json"]), "ws list after");
    let list_after_v: serde_json::Value =
        serde_json::from_str(&list_after).expect("list after json");
    assert_eq!(list_after_v[0]["current_commit_oid"], ws_live_head);

    if has_git {
        let main_st = assert_ok(
            &run_git(&root, &["status", "--porcelain"]),
            "git status main",
        );
        assert!(
            main_st.trim().is_empty(),
            "main repo must have clean git status (no phantom deletions): {main_st}"
        );
        let ws_st = assert_ok(
            &run_git(&ws_path, &["status", "--porcelain"]),
            "git status ws",
        );
        assert!(
            ws_st.trim().is_empty(),
            "agent-w1 must have clean git status (no phantom deletions): {ws_st}"
        );

        let wt_after = assert_ok(
            &run_git(&root, &["worktree", "list", "--porcelain"]),
            "git worktree list after commits",
        );
        let parsed_after = parse_git_worktree_porcelain(&wt_after);
        let agent_entry = parsed_after
            .iter()
            .find(|w| w.path == norm_path(&ws_path))
            .expect("agent-w1 present after commits");
        assert_eq!(agent_entry.head.as_deref(), Some(ws_live_head.as_str()));

        assert_ok(
            &run_git(&root, &["fsck", "--full", "--strict"]),
            "git fsck before remove",
        );
    }

    // 5. `arks ws remove agent-w1` unregisters the linked worktree cleanly!
    assert_ok(
        &run_arks(&root, &["ws", "remove", "agent-w1", "--json"]),
        "ws remove agent-w1",
    );
    assert!(
        !admin_dir.exists(),
        "worktree admin dir must be removed: {}",
        admin_dir.display()
    );
    assert!(
        !ws_path.exists(),
        "workspace directory must be removed: {}",
        ws_path.display()
    );

    if has_git {
        let wt_final = assert_ok(
            &run_git(&root, &["worktree", "list", "--porcelain"]),
            "git worktree list after remove",
        );
        let parsed_final = parse_git_worktree_porcelain(&wt_final);
        assert_eq!(
            parsed_final.len(),
            1,
            "only main worktree may remain after ws remove:\n{wt_final}"
        );
        assert_eq!(parsed_final[0].path, norm_path(&root));
        assert_ok(
            &run_git(&root, &["fsck", "--full", "--strict"]),
            "git fsck after remove",
        );
    }
}

#[test]
fn g67_ws_spawn_colocate_rejects_non_materialized_tiers() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    assert_ok(&run_arks(root, &["init", "-b", "main"]), "init");
    fs::write(root.join("README.md"), "# Test\n").expect("write README");
    assert_ok(&run_arks(root, &["add", "."]), "add");
    assert_ok(&run_arks(root, &["commit", "-m", "seed"]), "commit");

    let ws_help = assert_ok(&run_arks(root, &["ws", "--help"]), "ws --help");
    assert!(
        ws_help.contains("--colocate"),
        "`arks ws --help` must document --colocate:\n{ws_help}"
    );
    let spawn_help = assert_ok(
        &run_arks(root, &["ws", "spawn", "--help"]),
        "ws spawn --help",
    );
    assert!(
        spawn_help.contains("--colocate"),
        "`arks ws spawn --help` must document --colocate:\n{spawn_help}"
    );

    let mem_out = run_arks(
        root,
        &["ws", "spawn", "bad-mem", "--colocate", "--in-memory"],
    );
    assert!(
        !mem_out.status.success(),
        "--colocate --in-memory must fail closed"
    );
    let mem_err = String::from_utf8_lossy(&mem_out.stderr);
    assert!(
        mem_err.contains(
            "--colocate requires a materialized filesystem workspace (--physical or --cow)"
        ),
        "unexpected stderr for --colocate --in-memory: {mem_err}"
    );

    let vfs_out = run_arks(root, &["ws", "spawn", "bad-vfs", "--colocate", "--vfs"]);
    assert!(
        !vfs_out.status.success(),
        "--colocate --vfs must fail closed"
    );
    let vfs_err = String::from_utf8_lossy(&vfs_out.stderr);
    assert!(
        vfs_err.contains(
            "--colocate requires a materialized filesystem workspace (--physical or --cow)"
        ),
        "unexpected stderr for --colocate --vfs: {vfs_err}"
    );
}

#[test]
fn g67_stack_sync_change_id_and_patch_id_survival_oracle() {
    if !stock_git_available() {
        return;
    }

    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();

    assert_ok(&run_git(root, &["init", "-b", "main"]), "git init");
    assert_ok(
        &run_git(root, &["config", "user.name", "G67 Git User"]),
        "cfg name",
    );
    assert_ok(
        &run_git(root, &["config", "user.email", "g67-git@local"]),
        "cfg email",
    );

    // Multi-line shared file so trunk edits at bottom and stack edits at top rebase cleanly
    // while changing shared.txt's blob OID (forcing git-patch-id --stable rather than tree hash).
    let base_shared = "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n";
    fs::write(root.join("shared.txt"), base_shared).expect("write shared");
    assert_ok(&run_git(root, &["add", "shared.txt"]), "add base");
    assert_ok(
        &run_git(root, &["commit", "-m", "chore: base"]),
        "commit base",
    );

    // Create a 2-commit stack on `feat-stack`:
    // - C1: edits top of shared.txt + adds layer1.txt with NO Change-Id / Arks-Change-Id trailer!
    // - C2: adds layer2.txt WITH standard `Change-Id:` + `Arks-Stack:` trailers!
    assert_ok(
        &run_git(root, &["checkout", "-b", "feat-stack"]),
        "checkout feat-stack",
    );
    let c1_shared = "line1-layer1\nline2\nline3\nline4\nline5\nline6\nline7\nline8\n";
    fs::write(root.join("shared.txt"), c1_shared).expect("write shared c1");
    fs::write(root.join("layer1.txt"), "layer 1 payload\n").expect("write layer1");
    assert_ok(&run_git(root, &["add", "."]), "add c1");
    assert_ok(
        &run_git(root, &["commit", "-m", "feat: layer 1 without trailer"]),
        "commit c1",
    );
    let c1_orig = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "c1 oid")
        .trim()
        .to_string();

    let gerrit_change_id = "I0123456789abcdef0123456789abcdef01234567";
    fs::write(root.join("layer2.txt"), "layer 2 v1\n").expect("write layer2 v1");
    assert_ok(&run_git(root, &["add", "layer2.txt"]), "add c2");
    let c2_msg = format!(
        "feat: layer 2 with trailer\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: {gerrit_change_id}\n{STACK_TRAILER_KEY}: wave6a-stack\n"
    );
    assert_ok(&run_git(root, &["commit", "-m", &c2_msg]), "commit c2");
    let c2_orig = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "c2 oid")
        .trim()
        .to_string();

    // Baseline `arks stack sync --trunk main --json` establishes tracked stack identity.
    let base_sync_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "baseline stack sync",
    );
    let base_sync: serde_json::Value =
        serde_json::from_str(&base_sync_raw).expect("baseline sync json");
    let base_tracked = base_sync["tracked_commits"]
        .as_array()
        .expect("baseline tracked_commits");
    assert_eq!(base_tracked.len(), 2);
    let u1 = base_tracked[0]["change_uid"]
        .as_str()
        .expect("u1")
        .to_string();
    let u2 = base_tracked[1]["change_uid"]
        .as_str()
        .expect("u2")
        .to_string();
    assert_eq!(base_tracked[0]["commit_oid"], c1_orig);
    assert_eq!(base_tracked[1]["commit_oid"], c2_orig);
    assert_eq!(base_tracked[1]["change_id"], gerrit_change_id);
    assert_eq!(base_tracked[1]["stack_id"], "wave6a-stack");

    // 1. Rewrite Commit 2 via stock `git commit --amend`: change its patch content (`v2-amended`)
    //    while preserving `Change-Id:`!
    fs::write(root.join("layer2.txt"), "layer 2 v2-amended\n").expect("write layer2 v2");
    assert_ok(&run_git(root, &["add", "layer2.txt"]), "add c2 amended");
    let c2_amended_msg = format!(
        "feat: layer 2 amended title\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: {gerrit_change_id}\n{STACK_TRAILER_KEY}: wave6a-stack\n"
    );
    assert_ok(
        &run_git(root, &["commit", "--amend", "-m", &c2_amended_msg]),
        "git commit --amend c2",
    );

    // 2. Advance `main` with a non-overlapping edit to the bottom of `shared.txt`, then
    //    rewrite the whole stack via stock `git rebase main`!
    //    - C1 -> C1': OID changed, blob OID of shared.txt changed, NO trailer -> ONLY git-patch-id --stable matches!
    //    - C2 -> C2': OID changed, diff changed (amended!) -> ONLY Change-Id trailer matches!
    assert_ok(&run_git(root, &["checkout", "main"]), "checkout main");
    let trunk_shared = "line1\nline2\nline3\nline4\nline5\nline6\nline7\nline8-trunk\n";
    fs::write(root.join("shared.txt"), trunk_shared).expect("write trunk shared");
    fs::write(root.join("trunk_only.txt"), "teammate trunk commit\n").expect("write trunk_only");
    assert_ok(&run_git(root, &["add", "."]), "add trunk");
    assert_ok(
        &run_git(root, &["commit", "-m", "chore: advance trunk"]),
        "commit trunk",
    );

    assert_ok(
        &run_git(root, &["checkout", "feat-stack"]),
        "checkout feat-stack",
    );
    assert_ok(&run_git(root, &["rebase", "main"]), "git rebase main");
    let c2_rebased = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "c2_rebased")
        .trim()
        .to_string();
    let c1_rebased = assert_ok(&run_git(root, &["rev-parse", "HEAD~1"]), "c1_rebased")
        .trim()
        .to_string();
    assert_ne!(c1_rebased, c1_orig);
    assert_ne!(c2_rebased, c2_orig);

    // 3. Run `arks stack sync --trunk main --json` and verify exact tracking without duplicates!
    let rewrite_sync_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "stack sync after amend+rebase",
    );
    let rewrite_sync: serde_json::Value =
        serde_json::from_str(&rewrite_sync_raw).expect("rewrite sync json");
    let tracked = rewrite_sync["tracked_commits"]
        .as_array()
        .expect("tracked_commits");
    assert_eq!(
        tracked.len(),
        2,
        "must track exactly 2 commits with zero duplicates/orphans: {rewrite_sync_raw}"
    );
    assert_eq!(tracked[0]["change_uid"], u1);
    assert_eq!(tracked[0]["commit_oid"], c1_rebased);
    assert_eq!(tracked[0]["previous_oid"], c1_orig);
    assert_eq!(tracked[0]["rewritten"], true);
    assert_eq!(
        tracked[0]["matched_by"], "patch_id",
        "rebased commit without trailer must match via git-patch-id --stable: {rewrite_sync_raw}"
    );

    assert_eq!(tracked[1]["change_uid"], u2);
    assert_eq!(tracked[1]["commit_oid"], c2_rebased);
    assert_eq!(tracked[1]["previous_oid"], c2_orig);
    assert_eq!(tracked[1]["rewritten"], true);
    assert_eq!(
        tracked[1]["matched_by"], "change_id",
        "amended+rebased commit with Change-Id must match via change_id: {rewrite_sync_raw}"
    );
    assert_eq!(tracked[1]["stack_id"], "wave6a-stack");

    // 4. Re-running `arks stack sync --json` with no new rewrites is 100% idempotent (`matched_by = "oid"`).
    let idem_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "idempotent stack sync",
    );
    let idem: serde_json::Value = serde_json::from_str(&idem_raw).expect("idem json");
    let idem_tracked = idem["tracked_commits"].as_array().expect("idem tracked");
    assert_eq!(idem_tracked.len(), 2);
    assert_eq!(idem_tracked[0]["change_uid"], u1);
    assert_eq!(idem_tracked[0]["matched_by"], "oid");
    assert_eq!(idem_tracked[0]["rewritten"], false);
    assert_eq!(idem_tracked[1]["change_uid"], u2);
    assert_eq!(idem_tracked[1]["matched_by"], "oid");
    assert_eq!(idem_tracked[1]["rewritten"], false);

    // 5. Land Commit 1 onto `main` via stock `git cherry-pick` + edited message (NO trailer),
    //    then run `arks stack sync --trunk main --json` on `feat-stack`:
    //    must detect Commit 1 merged by `patch_id` and cleanly restack Commit 2 onto `main`!
    assert_ok(
        &run_git(root, &["checkout", "main"]),
        "checkout main for landing",
    );
    assert_ok(
        &run_git(root, &["cherry-pick", &c1_rebased]),
        "cherry-pick c1",
    );
    assert_ok(
        &run_git(
            root,
            &[
                "commit",
                "--amend",
                "-m",
                "chore: landed layer 1 with edited message",
            ],
        ),
        "reword landed c1",
    );
    let main_after_land = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "main after land")
        .trim()
        .to_string();

    assert_ok(
        &run_git(root, &["checkout", "feat-stack"]),
        "checkout feat-stack",
    );
    let land_sync_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "stack sync after trunk landing",
    );
    let land_sync: serde_json::Value =
        serde_json::from_str(&land_sync_raw).expect("land sync json");
    assert_eq!(
        land_sync["merged_change_uids"],
        serde_json::json!([u1]),
        "layer 1 must be detected as merged: {land_sync_raw}"
    );
    let merged_matches = land_sync["merged_matches"]
        .as_array()
        .expect("merged_matches");
    assert_eq!(merged_matches.len(), 1);
    assert_eq!(merged_matches[0]["matched_by"], "patch_id");
    assert_eq!(land_sync["restacked_commits"], 1);

    let head_parent = assert_ok(&run_git(root, &["rev-parse", "HEAD^"]), "HEAD^")
        .trim()
        .to_string();
    assert_eq!(
        head_parent, main_after_land,
        "layer 2 must restack directly onto landed main"
    );
    let st = assert_ok(&run_git(root, &["status", "--porcelain"]), "git status");
    assert!(st.trim().is_empty(), "working tree must stay clean: {st}");

    // 6. Verify `Arks-Change-Id` trailer survival when Commit 2 is amended with different content
    //    before landing on `main`: `arks stack sync` matches via `change_id`!
    let c2_now = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "c2_now")
        .trim()
        .to_string();
    let c2_now_msg = assert_ok(&run_git(root, &["log", "-1", "--format=%B"]), "c2_now msg");
    assert!(
        c2_now_msg.contains(CHANGE_ID_TRAILER_KEY)
            || c2_now_msg.contains(STANDARD_CHANGE_ID_TRAILER_KEY),
        "restacked layer 2 must preserve change trailer:\n{c2_now_msg}"
    );

    assert_ok(
        &run_git(root, &["checkout", "main"]),
        "checkout main for c2 land",
    );
    assert_ok(&run_git(root, &["cherry-pick", &c2_now]), "cherry-pick c2");
    fs::write(root.join("layer2.txt"), "layer 2 v3-landed-amended\n").expect("write layer2 v3");
    assert_ok(&run_git(root, &["add", "layer2.txt"]), "add layer2 v3");
    assert_ok(
        &run_git(root, &["commit", "--amend", "--no-edit"]),
        "amend landed c2 preserving trailer",
    );

    assert_ok(
        &run_git(root, &["checkout", "feat-stack"]),
        "checkout feat-stack",
    );
    let land2_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "stack sync after c2 amended landing",
    );
    let land2: serde_json::Value = serde_json::from_str(&land2_raw).expect("land2 json");
    let merged2 = land2["merged_matches"]
        .as_array()
        .expect("merged_matches 2");
    assert_eq!(merged2.len(), 1, "c2 must match on trunk: {land2_raw}");
    assert_eq!(merged2[0]["change_uid"], u2);
    assert_eq!(merged2[0]["matched_by"], "change_id");

    assert_ok(
        &run_git(root, &["fsck", "--full", "--strict"]),
        "git fsck final",
    );
}

#[test]
fn g67_envelope_extract_any_change_id_and_markdown_fences() {
    let uid = ChangeUid::from_bytes([
        0x11, 0x22, 0x33, 0x44, 0x55, 0x66, 0x77, 0x88, 0x99, 0xaa, 0xbb, 0xcc, 0xdd, 0xee, 0xff,
        0x00,
    ]);
    let b32 = uid.to_base32();

    // 1. Accepts `arks-chg-...`, `I[0-9a-f]{8,64}`, and 26-char Crockford Base32 `ChangeUid`.
    assert_eq!(
        extract_any_change_id_string(&format!(
            "feat: x\n\n{CHANGE_ID_TRAILER_KEY}: arks-chg-my_change-01\n"
        )),
        Some("arks-chg-my_change-01".to_string())
    );
    assert_eq!(
        extract_any_change_id_string(&format!(
            "feat: y\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: Iabcdef0123456789abcdef0123456789abcdef01\n"
        )),
        Some("Iabcdef0123456789abcdef0123456789abcdef01".to_string())
    );
    let b32_msg = format!("feat: z\n\n{CHANGE_ID_TRAILER_KEY}: {b32}\n");
    assert_eq!(extract_any_change_id_string(&b32_msg), Some(b32.clone()));
    assert_eq!(extract_change_id_trailer(&b32_msg), Some(uid));

    // 2. Prefers `Arks-Change-Id:` over fallback `Change-Id:`.
    let both_msg = format!(
        "feat: both\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: I0123456789abcdef\n{CHANGE_ID_TRAILER_KEY}: arks-chg-preferred_1\n"
    );
    assert_eq!(
        extract_any_change_id_string(&both_msg),
        Some("arks-chg-preferred_1".to_string())
    );

    // 3. Ignores trailers inside Markdown fenced code blocks (``` and ~~~).
    let fenced_only = "\
PR description with example trailers:

```gitcommit
Arks-Change-Id: arks-chg-example_backticks
Change-Id: Iaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa
Arks-Stack: fake-backtick-stack
```

~~~
Arks-Change-Id: arks-chg-example_tildes
Change-Id: Ibbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb
Arks-Stack: fake-tilde-stack
~~~
";
    assert_eq!(extract_any_change_id_string(fenced_only), None);
    assert_eq!(extract_stack_trailer(fenced_only), None);

    let fenced_plus_real =
        format!("{fenced_only}\n{CHANGE_ID_TRAILER_KEY}: {b32}\n{STACK_TRAILER_KEY}: real-stack\n");
    assert_eq!(extract_any_change_id_string(&fenced_plus_real), Some(b32));
    assert_eq!(
        extract_stack_trailer(&fenced_plus_real),
        Some("real-stack".to_string())
    );
}

#[test]
fn g67_ws_validation_duplicate_dir_guards_and_symbolic_head_preserve() {
    let dir = TempDir::new().expect("tempdir");
    let root = dir.path().join("main-repo");
    fs::create_dir_all(&root).expect("mkdir main-repo");

    assert_ok(&run_arks(&root, &["init", "-b", "main"]), "init");
    fs::write(root.join("README.md"), "# Seed\n").expect("write README");
    assert_ok(&run_arks(&root, &["add", "."]), "add");
    assert_ok(&run_arks(&root, &["commit", "-m", "seed"]), "commit");

    // 1. P0-2: Invalid workspace IDs MUST fail upfront BEFORE creating .git/arks or any dir!
    let too_long = "a".repeat(65);
    let outside_dir = dir.path().join("should-never-exist");
    for bad_id in [
        "default",
        "DEFAULT",
        "../escape",
        "bad/slash",
        r"bad\slash",
        "bad.dot",
        "bad:colon",
        "bad space",
        "bad\nnewline",
        too_long.as_str(),
    ] {
        let out = run_arks(
            &root,
            &[
                "ws",
                "spawn",
                bad_id,
                "--colocate",
                "--dir",
                outside_dir.to_str().expect("utf8 dir"),
            ],
        );
        assert!(
            !out.status.success(),
            "invalid workspace id `{bad_id:?}` must fail closed"
        );
        assert!(
            !outside_dir.exists(),
            "invalid workspace id `{bad_id:?}` must NOT create target directory"
        );
        assert!(
            !root.join(".git/arks").exists(),
            "invalid workspace id `{bad_id:?}` must fail before enabling Kinetic"
        );
        assert!(
            !root.join(".git/worktrees").exists(),
            "invalid workspace id `{bad_id:?}` must fail before creating .git/worktrees"
        );
    }

    // 2. P1-7: Reject --dir inside .git or inside the main worktree BEFORE touching disk.
    let inside_git = root.join(".git/evil-ws");
    let inside_git_out = run_arks(
        &root,
        &[
            "ws",
            "spawn",
            "bad-dir-1",
            "--colocate",
            "--dir",
            inside_git.to_str().expect("utf8"),
        ],
    );
    assert!(!inside_git_out.status.success());
    assert!(!inside_git.exists());
    assert!(!root.join(".git/arks").exists());

    let inside_wt = root.join("nested-ws");
    let inside_wt_out = run_arks(
        &root,
        &[
            "ws",
            "spawn",
            "bad-dir-2",
            "--colocate",
            "--dir",
            inside_wt.to_str().expect("utf8"),
        ],
    );
    assert!(!inside_wt_out.status.success());
    assert!(!inside_wt.exists());
    assert!(!root.join(".git/arks").exists());

    // 3. P1-7: Valid spawn succeeds; duplicate ws_id fails closed!
    let sp_raw = assert_ok(
        &run_arks(&root, &["ws", "spawn", "sym-w1", "--colocate", "--json"]),
        "spawn sym-w1",
    );
    let sp: serde_json::Value = serde_json::from_str(&sp_raw).expect("spawn json");
    let ws_path = PathBuf::from(sp["git_worktree_path"].as_str().expect("wt path"));

    let dup_out = run_arks(&root, &["ws", "spawn", "sym-w1", "--colocate"]);
    assert!(
        !dup_out.status.success(),
        "duplicate ws_id `sym-w1` must fail closed"
    );

    // 4. P1-7: Check out a named branch in linked worktree, then run `arks ws exec --commit`:
    //    must advance the branch ref WITHOUT detaching symbolic `admin/HEAD`!
    assert_ok(
        &run_arks(&ws_path, &["checkout", "-b", "ws-feature-1"]),
        "checkout branch in linked worktree",
    );
    let admin_head = root.join(".git/worktrees/arks-sym-w1/HEAD");
    assert_eq!(
        fs::read_to_string(&admin_head)
            .expect("read admin HEAD")
            .trim(),
        "ref: refs/heads/ws-feature-1"
    );

    let exec_raw = assert_ok(
        &run_arks(
            &root,
            &[
                "ws",
                "exec",
                "sym-w1",
                "--write",
                "ws_note.txt",
                "--content",
                "committed via ws exec\n",
                "--commit",
                "-m",
                "feat: ws exec commit on branch",
                "--json",
            ],
        ),
        "ws exec --commit",
    );
    let exec_json: serde_json::Value = serde_json::from_str(&exec_raw).expect("exec json");
    let new_oid = exec_json["commit_oid"]
        .as_str()
        .expect("new commit oid")
        .to_string();

    assert_eq!(
        fs::read_to_string(&admin_head)
            .expect("read admin HEAD after exec")
            .trim(),
        "ref: refs/heads/ws-feature-1",
        "ws exec --commit must NOT detach symbolic admin/HEAD"
    );
    let branch_oid = assert_ok(
        &run_arks(&root, &["rev-parse", "refs/heads/ws-feature-1"]),
        "rev-parse ws-feature-1",
    )
    .trim()
    .to_string();
    assert_eq!(
        branch_oid, new_oid,
        "symbolic branch ref must advance to the new ws exec commit"
    );
    if stock_git_available() {
        let st = assert_ok(
            &run_git(&ws_path, &["status", "--porcelain"]),
            "git status in ws after ws exec",
        );
        assert!(
            st.trim().is_empty(),
            "linked worktree must stay clean: {st}"
        );
    }
}

#[test]
fn g67_stack_sync_dirty_worktree_recovers_pre_rewrite_baseline() {
    if !stock_git_available() {
        return;
    }

    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    assert_ok(&run_git(root, &["init", "-b", "main"]), "git init");
    assert_ok(&run_git(root, &["config", "user.name", "G67 User"]), "name");
    assert_ok(
        &run_git(root, &["config", "user.email", "g67-local"]),
        "email",
    );

    fs::write(root.join("base.txt"), "base\n").expect("write base");
    assert_ok(&run_git(root, &["add", "base.txt"]), "add base");
    assert_ok(
        &run_git(root, &["commit", "-m", "chore: base"]),
        "commit base",
    );

    assert_ok(
        &run_git(root, &["checkout", "-b", "feat-dirty"]),
        "checkout feat-dirty",
    );
    let cid = "I1234567890abcdef1234567890abcdef12345678";
    fs::write(root.join("feature.txt"), "v1\n").expect("write v1");
    assert_ok(&run_git(root, &["add", "feature.txt"]), "add v1");
    assert_ok(
        &run_git(
            root,
            &[
                "commit",
                "-m",
                &format!("feat: work\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: {cid}\n"),
            ],
        ),
        "commit v1",
    );
    let orig_oid = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "orig oid")
        .trim()
        .to_string();

    // Baseline stack sync establishes tracked identity `u1`.
    let base_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "baseline sync",
    );
    let base_json: serde_json::Value = serde_json::from_str(&base_raw).expect("base json");
    let u1 = base_json["tracked_commits"][0]["change_uid"]
        .as_str()
        .expect("u1")
        .to_string();

    // Rewrite via stock `git commit --amend` AND leave a dirty untracked file on disk so
    // `open_kinetic_and_sync(true)` appends a post-rewrite `arks snapshot` op!
    fs::write(root.join("feature.txt"), "v2-amended\n").expect("write v2");
    assert_ok(&run_git(root, &["add", "feature.txt"]), "add v2");
    assert_ok(
        &run_git(
            root,
            &[
                "commit",
                "--amend",
                "-m",
                &format!("feat: work amended\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: {cid}\n"),
            ],
        ),
        "amend v2",
    );
    let amended_oid = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "amended oid")
        .trim()
        .to_string();
    assert_ne!(amended_oid, orig_oid);

    // Dirty working-tree file triggers auto-snapshot during `arks stack sync`.
    fs::write(root.join("wip_dirty.txt"), "unsaved wip\n").expect("write dirty");

    let sync_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "stack sync with dirty worktree",
    );
    let sync_json: serde_json::Value = serde_json::from_str(&sync_raw).expect("sync json");
    let tracked = sync_json["tracked_commits"]
        .as_array()
        .expect("tracked_commits");
    let entry = tracked
        .iter()
        .find(|tc| tc["commit_oid"] == amended_oid)
        .expect("amended commit must appear in tracked_commits");
    assert_eq!(
        entry["change_uid"], u1,
        "dirty auto-snapshot must NOT hide pre-rewrite baseline identity: {sync_raw}"
    );
    assert_eq!(entry["previous_oid"], orig_oid);
    assert_eq!(entry["rewritten"], true);
    assert_eq!(entry["matched_by"], "change_id");
}

#[test]
fn g67_stack_sync_all_landed_advances_head_and_preflight_guards() {
    if !stock_git_available() {
        return;
    }

    let dir = TempDir::new().expect("tempdir");
    let root = dir.path();
    assert_ok(&run_git(root, &["init", "-b", "main"]), "git init");
    assert_ok(&run_git(root, &["config", "user.name", "G67 User"]), "name");
    assert_ok(
        &run_git(root, &["config", "user.email", "g67-local"]),
        "email",
    );

    fs::write(root.join("base.txt"), "base\n").expect("write base");
    assert_ok(&run_git(root, &["add", "base.txt"]), "add base");
    assert_ok(
        &run_git(root, &["commit", "-m", "chore: base"]),
        "commit base",
    );

    // 1. Create a 1-commit stack on `feat-all-landed` with Change-Id.
    assert_ok(
        &run_git(root, &["checkout", "-b", "feat-all-landed"]),
        "checkout feat",
    );
    let cid = "Iabcdef0123456789abcdef0123456789abcdef01";
    fs::write(root.join("solo.txt"), "solo v1\n").expect("write solo v1");
    assert_ok(&run_git(root, &["add", "solo.txt"]), "add solo");
    assert_ok(
        &run_git(
            root,
            &[
                "commit",
                "-m",
                &format!("feat: solo commit\n\n{STANDARD_CHANGE_ID_TRAILER_KEY}: {cid}\n"),
            ],
        ),
        "commit solo",
    );
    let solo_oid = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "solo oid")
        .trim()
        .to_string();

    let base_sync_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "baseline sync",
    );
    let base_sync: serde_json::Value = serde_json::from_str(&base_sync_raw).expect("base json");
    let u_solo = base_sync["tracked_commits"][0]["change_uid"]
        .as_str()
        .expect("u_solo")
        .to_string();
    let stack_branch = base_sync["tracked_commits"][0]["branch"]
        .as_str()
        .expect("stack branch")
        .to_string();

    // Also create and check out the tracking branch `arks/stack/<short-uid>` to test P1-6 guard!
    assert_ok(
        &run_git(root, &["checkout", "-b", &stack_branch]),
        "checkout stack tracking branch",
    );

    // 2. Land the sole stack commit onto `main` with modified content (`solo v2 landed`).
    assert_ok(&run_git(root, &["checkout", "main"]), "checkout main");
    assert_ok(
        &run_git(root, &["cherry-pick", &solo_oid]),
        "cherry-pick solo",
    );
    fs::write(root.join("solo.txt"), "solo v2 landed\n").expect("write solo v2");
    assert_ok(&run_git(root, &["add", "solo.txt"]), "add solo v2");
    assert_ok(
        &run_git(root, &["commit", "--amend", "--no-edit"]),
        "amend landed solo preserving Change-Id",
    );
    let landed_trunk_oid = assert_ok(&run_git(root, &["rev-parse", "HEAD"]), "main tip")
        .trim()
        .to_string();

    // Switch back to the stack tracking branch `arks/stack/<short-uid>`!
    assert_ok(
        &run_git(root, &["checkout", &stack_branch]),
        "checkout stack tracking branch",
    );

    // 3. P1-6: Active modal Git state (`MERGE_HEAD`) must fail closed via `preflight_mutation`.
    let merge_head = root.join(".git/MERGE_HEAD");
    fs::write(&merge_head, format!("{landed_trunk_oid}\n")).expect("plant MERGE_HEAD");
    let blocked = run_arks(root, &["stack", "sync", "--trunk", "main"]);
    assert!(
        !blocked.status.success(),
        "stack sync must fail closed during active MERGE_HEAD"
    );
    fs::remove_file(&merge_head).expect("remove MERGE_HEAD");

    // 4. P0-6 & P1-6: Sync when ALL stack commits landed AND the checked-out branch is the
    //    stack tracking branch: must NOT delete the checked-out branch, and MUST advance HEAD,
    //    branch ref, working tree, index, and Kinetic view directly to `landed_trunk_oid`!
    let land_raw = assert_ok(
        &run_arks(root, &["stack", "sync", "--trunk", "main", "--json"]),
        "stack sync all landed",
    );
    let land_json: serde_json::Value = serde_json::from_str(&land_raw).expect("land json");
    assert_eq!(land_json["merged_change_uids"], serde_json::json!([u_solo]));
    assert_eq!(land_json["restacked_commits"], 0);

    let head_sym = assert_ok(
        &run_git(root, &["symbolic-ref", "HEAD"]),
        "symbolic HEAD preserved",
    )
    .trim()
    .to_string();
    assert_eq!(
        head_sym,
        format!("refs/heads/{stack_branch}"),
        "checked-out branch must not be deleted or detached"
    );
    let head_after = assert_ok(
        &run_git(root, &["rev-parse", "HEAD"]),
        "HEAD after all landed",
    )
    .trim()
    .to_string();
    assert_eq!(
        head_after, landed_trunk_oid,
        "HEAD and checked-out branch must advance to target_trunk_oid when all commits landed"
    );
    assert_eq!(
        fs::read_to_string(root.join("solo.txt")).expect("read solo.txt"),
        "solo v2 landed\n",
        "working tree must materialize target_trunk_oid when all commits landed"
    );
    let st = assert_ok(&run_git(root, &["status", "--porcelain"]), "git status");
    assert!(
        st.trim().is_empty(),
        "index and working tree must be clean after all-landed sync: {st}"
    );
    assert_ok(&run_git(root, &["fsck", "--full", "--strict"]), "git fsck");
}
