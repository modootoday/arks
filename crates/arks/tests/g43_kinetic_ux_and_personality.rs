//! Gate G43: End-to-end K-Flow CLI UX, Guarded Auto-Snapshotting Safety Gates
//! (Size Fence, Secret Quarantine, Build-System HEAD Stabilization), `arks-lease v2`
//! Scoped Intent Leases, Revsets, Time-Travel `--at-op`, and strict Personality Isolation
//! (`ARKS_PERSONALITY=git` & `gh` remain 100% untouched).

use std::fs;
use std::path::Path;
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Kinetic Tester")
        .env("GIT_AUTHOR_EMAIL", "kinetic@example.com")
        .env("GIT_COMMITTER_NAME", "Kinetic Tester")
        .env("GIT_COMMITTER_EMAIL", "kinetic@example.com")
        .env("ARKS_ACTOR", "kinetic-tester");
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn assert_ok(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (status {:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn g43_guarded_auto_snapshot_safety_gates_and_head_stabilization() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // OD-1: plain `arks init` keeps classic Git-compat default (Kinetic OFF).
    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "arks init");
    let status_off = assert_ok(
        &run_arks(root, &["kinetic", "status", "--json"], &[]),
        "kinetic status off",
    );
    let v_off: serde_json::Value = serde_json::from_str(&status_off).unwrap();
    assert_eq!(v_off["enabled"], false);

    // Create initial Git commit on `main`.
    fs::write(root.join("app.txt"), "line1\nline2\n").unwrap();
    assert_ok(&run_arks(root, &["add", "app.txt"], &[]), "add");
    assert_ok(
        &run_arks(root, &["commit", "-m", "initial trunk"], &[]),
        "commit",
    );

    // Opt in via `arks kinetic enable`.
    assert_ok(
        &run_arks(root, &["kinetic", "enable"], &[]),
        "kinetic enable",
    );

    // Record `.git/HEAD` bytes + mtime before draft snapshots!
    let head_path = root.join(".git/HEAD");
    let head_before = fs::read(&head_path).unwrap();
    let head_mtime_before = fs::metadata(&head_path).unwrap().modified().unwrap();

    // Place: (1) normal file, (2) secret `.env`, (3) PEM key file, (4) oversized 2048-byte file with 1024-byte fence.
    fs::write(root.join("clean.txt"), "hello kinetic\n").unwrap();
    fs::write(
        root.join(".env"),
        "DATABASE_URL=postgres://prod:secret@db/app\n",
    )
    .unwrap();
    fs::write(
        root.join("token.txt"),
        "-----BEGIN RSA PRIVATE KEY-----\nMIIEpAIBAAKCAQEA...\n-----END RSA PRIVATE KEY-----\n",
    )
    .unwrap();
    fs::write(root.join("huge.bin"), vec![b'X'; 2048]).unwrap();

    // Trigger guarded snapshot via `arks sl --snapshot --json` with 1024-byte size fence.
    let sl_out = run_arks(
        root,
        &["sl", "--snapshot", "--json"],
        &[("ARKS_KINETIC_MAX_FILE_BYTES", "1024")],
    );
    let sl_stdout = assert_ok(&sl_out, "arks sl");
    let sl_stderr = String::from_utf8_lossy(&sl_out.stderr);

    assert!(
        sl_stderr.contains("[size-fence]") && sl_stderr.contains("huge.bin"),
        "size fence must warn on huge.bin, got stderr: {sl_stderr}"
    );
    assert!(
        sl_stderr.contains("[secret-quarantine]") && sl_stderr.contains(".env"),
        "secret quarantine must block .env, got stderr: {sl_stderr}"
    );
    assert!(
        sl_stderr.contains("token.txt"),
        "secret quarantine must block PEM key in token.txt, got stderr: {sl_stderr}"
    );

    // Safety Gate 3: `.git/HEAD` bytes & mtime MUST remain untouched!
    assert_eq!(fs::read(&head_path).unwrap(), head_before);
    assert_eq!(
        fs::metadata(&head_path).unwrap().modified().unwrap(),
        head_mtime_before
    );

    // Inspect working-copy snapshot tree: MUST contain `clean.txt`, MUST NOT contain `.env`, `token.txt`, or `huge.bin`!
    let rows: serde_json::Value = serde_json::from_str(&sl_stdout).unwrap();
    let wc_oid = rows
        .as_array()
        .unwrap()
        .iter()
        .find(|r| r["is_working_copy"] == true)
        .expect("working copy row")["commit_oid"]
        .as_str()
        .unwrap()
        .to_string();
    let ls_tree = assert_ok(
        &run_arks(root, &["ls-tree", "--name-only", "-r", &wc_oid], &[]),
        "ls-tree snapshot",
    );
    assert!(ls_tree.contains("clean.txt"), "clean.txt must be tracked");
    assert!(
        !ls_tree.contains(".env"),
        ".env MUST be quarantined out of Git ODB"
    );
    assert!(
        !ls_tree.contains("token.txt"),
        "PEM private key MUST be quarantined"
    );
    assert!(
        !ls_tree.contains("huge.bin"),
        "huge.bin MUST be skipped by size fence"
    );
}

#[test]
fn g43_full_kflow_journey_absorb_amend_split_fold_compose_undo_at_op_and_leases() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    // Initialize with `--kinetic` directly (OD-1).
    assert_ok(
        &run_arks(root, &["init", "--kinetic", "-b", "main"], &[]),
        "arks init --kinetic",
    );
    fs::write(root.join("core.txt"), "alpha\nbeta\ngamma\n").unwrap();
    assert_ok(&run_arks(root, &["add", "core.txt"], &[]), "add");
    assert_ok(
        &run_arks(root, &["commit", "-m", "trunk base"], &[]),
        "commit trunk",
    );

    // 1. Draft commit 1: add `a.txt` and `b.txt`, and edit `core.txt` line 1 -> "ALPHA".
    assert_ok(
        &run_arks(root, &["draft", "-m", "stack commit 1"], &[]),
        "draft 1",
    );
    fs::write(root.join("core.txt"), "ALPHA\nbeta\ngamma\n").unwrap();
    fs::write(root.join("a.txt"), "a1\n").unwrap();
    fs::write(root.join("b.txt"), "b1\n").unwrap();
    assert_ok(
        &run_arks(root, &["sl", "--snapshot"], &[]),
        "snapshot draft 1",
    );

    // 2. Draft commit 2 atop commit 1: edit `core.txt` line 3 -> "GAMMA".
    assert_ok(
        &run_arks(root, &["draft", "-m", "stack commit 2"], &[]),
        "draft 2",
    );
    fs::write(root.join("core.txt"), "ALPHA\nbeta\nGAMMA\n").unwrap();
    assert_ok(
        &run_arks(root, &["sl", "--snapshot"], &[]),
        "snapshot draft 2",
    );

    // 3. Draft commit 3 atop commit 2: tweak line 1 (owned by commit 1!) AND line 3 (owned by commit 2!) -> `absorb`!
    assert_ok(&run_arks(root, &["draft", "-m", "fixups"], &[]), "draft 3");
    fs::write(root.join("core.txt"), "ALPHA_FIXED\nbeta\nGAMMA_FIXED\n").unwrap();
    let dry = assert_ok(
        &run_arks(root, &["absorb", "--dry-run", "--json"], &[]),
        "absorb dry-run",
    );
    let dry_v: serde_json::Value = serde_json::from_str(&dry).unwrap();
    assert_eq!(
        dry_v["absorbed"].as_array().unwrap().len(),
        2,
        "expected 2 unambiguous hunks routed to commit 1 and commit 2: {dry}"
    );
    let abs = assert_ok(&run_arks(root, &["absorb", "--json"], &[]), "absorb apply");
    let abs_v: serde_json::Value = serde_json::from_str(&abs).unwrap();
    assert_eq!(abs_v["absorbed"].as_array().unwrap().len(), 2);

    // Navigate with `prev` and `next`!
    assert_ok(&run_arks(root, &["prev"], &[]), "prev to commit 2");
    assert_ok(&run_arks(root, &["prev"], &[]), "prev to commit 1");
    assert_eq!(
        fs::read_to_string(root.join("core.txt")).unwrap(),
        "ALPHA_FIXED\nbeta\ngamma\n",
        "commit 1 must have absorbed ALPHA_FIXED while keeping original line 3!"
    );

    // 4. `split` commit 1 into `a.txt` and `b.txt`, then `next` -> `fold`!
    assert_ok(
        &run_arks(
            root,
            &[
                "split", "--paths", "a.txt", "-m", "part A", "--second", "part B",
            ],
            &[],
        ),
        "split commit 1",
    );
    assert_ok(
        &run_arks(root, &["fold", "-m", "re-folded AB"], &[]),
        "fold back",
    );

    // 5. `compose` two independent branches off `main`!
    assert_ok(
        &run_arks(root, &["draft", "main", "-m", "stream X"], &[]),
        "draft stream X",
    );
    fs::write(root.join("x.txt"), "from X\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap X");
    let x_rows: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["revset", "@", "--json"], &[]),
        "rev X",
    ))
    .unwrap();
    let x_oid = x_rows[0]["commit_oid"].as_str().unwrap().to_string();

    assert_ok(
        &run_arks(root, &["draft", "main", "-m", "stream Y"], &[]),
        "draft stream Y",
    );
    fs::write(root.join("y.txt"), "from Y\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap Y");
    let y_rows: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(root, &["revset", "@", "--json"], &[]),
        "rev Y",
    ))
    .unwrap();
    let y_oid = y_rows[0]["commit_oid"].as_str().unwrap().to_string();

    assert_ok(
        &run_arks(
            root,
            &["compose", &x_oid[..8], &y_oid[..8], "-m", "mega XY"],
            &[],
        ),
        "compose XY",
    );
    assert!(root.join("x.txt").is_file() && root.join("y.txt").is_file());

    // 6. `op log`, `--at-op` historical query, `undo --preview`, `undo`, `redo`!
    let oplog_str = assert_ok(&run_arks(root, &["op", "log", "--json"], &[]), "op log");
    let ops: serde_json::Value = serde_json::from_str(&oplog_str).unwrap();
    assert!(ops.as_array().unwrap().len() >= 5);
    let old_op = ops.as_array().unwrap().last().unwrap()["op_id"]
        .as_str()
        .unwrap()
        .to_string();
    let hist_sl = assert_ok(
        &run_arks(root, &["--at-op", &old_op[..12], "sl", "--json"], &[]),
        "--at-op sl",
    );
    assert!(serde_json::from_str::<serde_json::Value>(&hist_sl).is_ok());

    assert_ok(
        &run_arks(root, &["undo", "--preview", "--json"], &[]),
        "undo preview",
    );
    assert_ok(&run_arks(root, &["undo"], &[]), "undo 1");
    assert_ok(&run_arks(root, &["redo"], &[]), "redo 1");

    // 7. `arks-lease v2` Scoped Intent Lease hierarchical conflict prevention!
    assert_ok(
        &run_arks(
            root,
            &[
                "kinetic",
                "lease",
                "acquire",
                "--path",
                "src/auth",
                "--holder",
                "agent-A",
                "--intent",
                "refactor jwt",
            ],
            &[],
        ),
        "acquire path lease",
    );
    // Agent B trying to acquire overlapping child `src/auth/jwt.rs` MUST fail!
    let overlap = run_arks(
        root,
        &[
            "kinetic",
            "lease",
            "acquire",
            "--path",
            "src/auth/jwt.rs",
            "--holder",
            "agent-B",
        ],
        &[],
    );
    assert!(
        !overlap.status.success(),
        "overlapping path lease MUST be refused"
    );
    // Agent B acquiring disjoint `src/ui` MUST succeed!
    assert_ok(
        &run_arks(
            root,
            &[
                "kinetic", "lease", "acquire", "--path", "src/ui", "--holder", "agent-B",
            ],
            &[],
        ),
        "disjoint path lease succeeds",
    );
    assert_ok(
        &run_arks(root, &["conflict", "list", "--json"], &[]),
        "conflict list",
    );

    // 8. Stock `git fsck --full --strict` MUST be 100% clean after entire K-Flow journey!
    if let Ok(fsck) = Command::new("git")
        .args(["fsck", "--full", "--strict"])
        .current_dir(root)
        .output()
    {
        assert!(
            fsck.status.success(),
            "git fsck failed after K-Flow journey:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&fsck.stdout),
            String::from_utf8_lossy(&fsck.stderr)
        );
    }
}

#[test]
fn g43_strict_personality_isolation_git_and_gh_unaffected() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(
        &run_arks(
            root,
            &["init", "-b", "main"],
            &[("ARKS_PERSONALITY", "git")],
        ),
        "git personality init",
    );

    // Pure Kinetic verbs MUST NOT exist under `git` or `gh` personalities!
    for verb in [
        "sl", "draft", "absorb", "compose", "undo", "op", "revset", "kinetic",
    ] {
        let out_git = run_arks(root, &[verb], &[("ARKS_PERSONALITY", "git")]);
        assert!(
            !out_git.status.success(),
            "git personality MUST reject Kinetic verb `{verb}`"
        );
        let out_gh = run_arks(root, &[verb], &[("ARKS_PERSONALITY", "gh")]);
        assert!(
            !out_gh.status.success(),
            "gh personality MUST reject Kinetic verb `{verb}`"
        );
    }

    // `history` under `git` personality owns only v1.x host-skew `reword` and MUST reject
    // Kinetic `status|export` subcommands; `gh` personality MUST reject `history` completely.
    for sub in ["status", "export"] {
        let out_git_hist = run_arks(root, &["history", sub], &[("ARKS_PERSONALITY", "git")]);
        assert!(
            !out_git_hist.status.success(),
            "git personality MUST reject Kinetic `history {sub}`"
        );
    }
    let out_gh_hist = run_arks(root, &["history"], &[("ARKS_PERSONALITY", "gh")]);
    assert!(
        !out_gh_hist.status.success(),
        "gh personality MUST reject `history`"
    );

    // Global `--at-op` MUST NOT be accepted under `git` personality!
    let at_op_git = run_arks(
        root,
        &["--at-op", "abc123", "status"],
        &[("ARKS_PERSONALITY", "git")],
    );
    assert!(
        !at_op_git.status.success(),
        "git personality MUST reject --at-op global option"
    );
}
