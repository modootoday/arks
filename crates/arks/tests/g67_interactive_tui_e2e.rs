//! Gate `G67` E2E tests for clean-room pure-Rust interactive TUI flows:
//! - Non-TTY fail-closed guard (exit code 2 + actionable hints for `split -i`, `fold -i`, `undo -i`)
//! - `arks split -i` scripted interactive path picker + cancel safety + validation notice
//! - `arks fold -i` scripted interactive commit folding (default parent & explicit `f`/`t`) + cancel safety
//! - `arks undo -i` visual Smartlog + Operation Log TUI (`j,p,enter`) + `--preview` compatibility + cancel safety

use serde_json::Value;
use std::fs;
use std::path::Path;
use std::process::{Command, Output, Stdio};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(cwd: &Path, args: &[&str], envs: &[(&str, &str)]) -> Output {
    let mut cmd = Command::new(arks_bin());
    cmd.args(args)
        .current_dir(cwd)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .env_remove("ARKS_TUI_SCRIPT")
        .env("ARKS_PERSONALITY", "arks")
        .env("GIT_AUTHOR_NAME", "G67 TUI")
        .env("GIT_AUTHOR_EMAIL", "g67-tui-local")
        .env("GIT_COMMITTER_NAME", "G67 TUI")
        .env("GIT_COMMITTER_EMAIL", "g67-tui-local")
        .env("ARKS_ACTOR", "g67-tui-tester");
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

fn seed_kinetic_repo(root: &Path) {
    assert_ok(
        &run_arks(root, &["init", "--kinetic", "-b", "main"], &[]),
        "init --kinetic",
    );
    fs::write(root.join("base.txt"), "base line\n").unwrap();
    assert_ok(&run_arks(root, &["add", "base.txt"], &[]), "add base.txt");
    assert_ok(
        &run_arks(root, &["commit", "-m", "initial trunk"], &[]),
        "commit trunk",
    );
}

fn current_wc_oid(root: &Path) -> String {
    let raw = assert_ok(&run_arks(root, &["revset", "@", "--json"], &[]), "revset @");
    let rows: Value = serde_json::from_str(&raw).unwrap();
    rows[0]["commit_oid"].as_str().unwrap().to_string()
}

fn latest_op(root: &Path) -> Value {
    let raw = assert_ok(
        &run_arks(root, &["op", "log", "-n", "1", "--json"], &[]),
        "op log -n 1",
    );
    let ops: Value = serde_json::from_str(&raw).unwrap();
    ops[0].clone()
}

fn commit_parents(root: &Path, oid: &str) -> Vec<String> {
    let raw = assert_ok(
        &run_arks(root, &["cat-file", "-p", oid], &[]),
        "cat-file commit",
    );
    raw.lines()
        .filter_map(|line| line.strip_prefix("parent ").map(str::to_string))
        .collect()
}

fn tree_paths(root: &Path, oid: &str) -> Vec<String> {
    let raw = assert_ok(
        &run_arks(root, &["ls-tree", "--name-only", "-r", oid], &[]),
        "ls-tree",
    );
    raw.lines()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .collect()
}

#[test]
fn test_1_non_tty_fail_closed_for_split_fold_and_undo() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_kinetic_repo(root);

    // Create a draft so the repo has live Kinetic state before testing non-TTY guards.
    assert_ok(&run_arks(root, &["draft", "-m", "work"], &[]), "draft");
    fs::write(root.join("a.txt"), "alpha\n").unwrap();
    fs::write(root.join("b.txt"), "beta\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snapshot");
    let op_before = latest_op(root)["op_id"].as_str().unwrap().to_string();

    // 1. `arks split -i` non-TTY without ARKS_TUI_SCRIPT -> exit 2 + actionable hint.
    let split_out = run_arks(root, &["split", "-i"], &[]);
    assert_eq!(
        split_out.status.code(),
        Some(2),
        "split -i must fail closed with exit 2 on non-TTY; stderr: {}",
        String::from_utf8_lossy(&split_out.stderr)
    );
    let split_err = String::from_utf8_lossy(&split_out.stderr);
    assert!(
        split_err.contains("TTY")
            && split_err.contains("--paths")
            && split_err.contains("ARKS_TUI_SCRIPT"),
        "split -i error must name TTY, --paths, and ARKS_TUI_SCRIPT; got:\n{split_err}"
    );

    // Empty ARKS_TUI_SCRIPT must also fail closed with exit 2.
    let split_empty = run_arks(root, &["split", "-i"], &[("ARKS_TUI_SCRIPT", "   ")]);
    assert_eq!(split_empty.status.code(), Some(2));

    // 2. `arks fold -i` non-TTY without ARKS_TUI_SCRIPT -> exit 2 + actionable hint.
    let fold_out = run_arks(root, &["fold", "-i"], &[]);
    assert_eq!(
        fold_out.status.code(),
        Some(2),
        "fold -i must fail closed with exit 2 on non-TTY; stderr: {}",
        String::from_utf8_lossy(&fold_out.stderr)
    );
    let fold_err = String::from_utf8_lossy(&fold_out.stderr);
    assert!(
        fold_err.contains("TTY")
            && fold_err.contains("--from")
            && fold_err.contains("--into")
            && fold_err.contains("ARKS_TUI_SCRIPT"),
        "fold -i error must name TTY, --from/--into, and ARKS_TUI_SCRIPT; got:\n{fold_err}"
    );

    // 3. `arks undo -i` non-TTY without ARKS_TUI_SCRIPT -> exit 2 + actionable hint.
    let undo_out = run_arks(root, &["undo", "-i"], &[]);
    assert_eq!(
        undo_out.status.code(),
        Some(2),
        "undo -i must fail closed with exit 2 on non-TTY; stderr: {}",
        String::from_utf8_lossy(&undo_out.stderr)
    );
    let undo_err = String::from_utf8_lossy(&undo_out.stderr);
    assert!(
        undo_err.contains("TTY")
            && undo_err.contains("--preview")
            && undo_err.contains("ARKS_TUI_SCRIPT"),
        "undo -i error must name TTY, --preview, and ARKS_TUI_SCRIPT; got:\n{undo_err}"
    );

    // Non-TTY fail-closed checks MUST NOT mutate K-Journal!
    let op_after = latest_op(root)["op_id"].as_str().unwrap().to_string();
    assert_eq!(
        op_before, op_after,
        "non-TTY fail-closed rejections must not append K-Journal ops"
    );
}

#[test]
fn test_2_split_interactive_scripted_and_cancel() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_kinetic_repo(root);
    let trunk_oid = current_wc_oid(root);

    // Create a Kinetic commit modifying two files: `a.txt` and `b.txt`.
    assert_ok(
        &run_arks(root, &["draft", "-m", "add a and b"], &[]),
        "draft combo",
    );
    fs::write(root.join("a.txt"), "alpha line 1\nalpha line 2\n").unwrap();
    fs::write(root.join("b.txt"), "beta line 1\n").unwrap();
    assert_ok(
        &run_arks(root, &["sl", "--snapshot"], &[]),
        "snapshot combo",
    );

    let wc_before = current_wc_oid(root);
    let op_before = latest_op(root)["op_id"].as_str().unwrap().to_string();

    // Cancel path (`q`): zero mutation!
    let cancel_out = assert_ok(
        &run_arks(root, &["split", "-i"], &[("ARKS_TUI_SCRIPT", "q")]),
        "split -i cancel",
    );
    assert!(
        cancel_out.to_ascii_lowercase().contains("split cancelled"),
        "expected cancel message, got:\n{cancel_out}"
    );
    assert_eq!(current_wc_oid(root), wc_before);
    assert_eq!(latest_op(root)["op_id"].as_str().unwrap(), op_before);

    // Inline validation guard (`enter` with 0 selected stays in picker; `q` then cancels).
    let val_out = assert_ok(
        &run_arks(root, &["split", "-i"], &[("ARKS_TUI_SCRIPT", "enter,q")]),
        "split -i validation then cancel",
    );
    assert!(
        val_out.contains("Select at least 1 path"),
        "expected inline validation notice on empty confirm, got:\n{val_out}"
    );
    assert_eq!(current_wc_oid(root), wc_before);

    // Confirmed interactive split (`space,enter`): selects first sorted path `a.txt` for commit 1,
    // leaving `b.txt` for commit 2.
    let split_out = assert_ok(
        &run_arks(
            root,
            &[
                "split",
                "-i",
                "-m",
                "first half A",
                "--second",
                "second half B",
            ],
            &[("ARKS_TUI_SCRIPT", "space,enter")],
        ),
        "split -i space,enter",
    );
    assert!(
        !split_out.contains('\x1b'),
        "scripted TUI rendering must emit clean plain-ASCII frames without ANSI escapes"
    );
    assert!(split_out.contains("arks split -i"));
    assert!(split_out.contains("a.txt") && split_out.contains("b.txt"));
    assert!(split_out.contains("Split into "));

    // Verify resulting 2-commit stack: trunk -> c1 (a.txt) -> c2 (a.txt + b.txt).
    let c2_oid = current_wc_oid(root);
    assert_ne!(c2_oid, wc_before);
    let c2_parents = commit_parents(root, &c2_oid);
    assert_eq!(c2_parents.len(), 1);
    let c1_oid = &c2_parents[0];
    let c1_parents = commit_parents(root, c1_oid);
    assert_eq!(c1_parents, vec![trunk_oid]);

    let c1_paths = tree_paths(root, c1_oid);
    assert!(
        c1_paths.contains(&"a.txt".to_string()) && !c1_paths.contains(&"b.txt".to_string()),
        "first split commit must contain a.txt and exclude b.txt; got {c1_paths:?}"
    );
    let c2_paths = tree_paths(root, &c2_oid);
    assert!(
        c2_paths.contains(&"a.txt".to_string()) && c2_paths.contains(&"b.txt".to_string()),
        "second split commit must contain both a.txt and b.txt; got {c2_paths:?}"
    );

    // K-Journal updated with `split` op.
    let op_after = latest_op(root);
    assert_ne!(op_after["op_id"].as_str().unwrap(), op_before);
    assert!(
        op_after["description"]
            .as_str()
            .unwrap()
            .contains("split into"),
        "expected K-Journal split op, got: {op_after}"
    );
}

#[test]
fn test_3_fold_interactive_scripted_and_cancel() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_kinetic_repo(root);
    let trunk_oid = current_wc_oid(root);

    // Build 2 stacked mutable Kinetic commits (`c1` adding one.txt, `c2` adding two.txt).
    assert_ok(
        &run_arks(root, &["draft", "-m", "commit c1"], &[]),
        "draft c1",
    );
    fs::write(root.join("one.txt"), "from c1\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap c1");
    let c1_oid = current_wc_oid(root);

    assert_ok(
        &run_arks(root, &["draft", "-m", "commit c2"], &[]),
        "draft c2",
    );
    fs::write(root.join("two.txt"), "from c2\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap c2");
    let c2_oid = current_wc_oid(root);
    let op_before = latest_op(root)["op_id"].as_str().unwrap().to_string();

    // Cancel path (`q`): zero mutation!
    let cancel_out = assert_ok(
        &run_arks(root, &["fold", "-i"], &[("ARKS_TUI_SCRIPT", "q")]),
        "fold -i cancel",
    );
    assert!(
        cancel_out.to_ascii_lowercase().contains("fold cancelled"),
        "expected fold cancel message, got:\n{cancel_out}"
    );
    assert_eq!(current_wc_oid(root), c2_oid);
    assert_eq!(commit_parents(root, &c2_oid), vec![c1_oid.clone()]);
    assert_eq!(latest_op(root)["op_id"].as_str().unwrap(), op_before);

    // Confirmed default-parent fold (`enter`): folds highlighted `@` (`c2`) into parent `c1`!
    let fold_out = assert_ok(
        &run_arks(
            root,
            &["fold", "-i", "-m", "combined c1+c2"],
            &[("ARKS_TUI_SCRIPT", "enter")],
        ),
        "fold -i enter",
    );
    assert!(fold_out.contains("arks fold -i"));
    assert!(fold_out.contains("commit c1") && fold_out.contains("commit c2"));
    assert!(fold_out.contains("Folded into "));

    let folded_oid = current_wc_oid(root);
    assert_ne!(folded_oid, c2_oid);
    assert_ne!(folded_oid, c1_oid);
    assert_eq!(
        commit_parents(root, &folded_oid),
        vec![trunk_oid.clone()],
        "folded commit must sit directly atop trunk"
    );

    let folded_paths = tree_paths(root, &folded_oid);
    assert!(
        folded_paths.contains(&"one.txt".to_string())
            && folded_paths.contains(&"two.txt".to_string()),
        "folded commit must preserve both file edits; got {folded_paths:?}"
    );
    assert_eq!(
        fs::read_to_string(root.join("one.txt")).unwrap(),
        "from c1\n"
    );
    assert_eq!(
        fs::read_to_string(root.join("two.txt")).unwrap(),
        "from c2\n"
    );

    // Verify explicit two-stage `f,j,t,enter` selection also works cleanly.
    assert_ok(
        &run_arks(root, &["draft", "-m", "commit c3"], &[]),
        "draft c3",
    );
    fs::write(root.join("three.txt"), "from c3\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap c3");

    let fold2_out = assert_ok(
        &run_arks(
            root,
            &["fold", "-i", "-m", "combined c1+c2+c3"],
            &[("ARKS_TUI_SCRIPT", "f,j,t,enter")],
        ),
        "fold -i f,j,t,enter",
    );
    assert!(fold2_out.contains("[FROM]") && fold2_out.contains("[INTO]"));
    let folded2_oid = current_wc_oid(root);
    assert_eq!(
        commit_parents(root, &folded2_oid),
        vec![trunk_oid],
        "expected folded2_oid to sit directly atop trunk; fold2_out:\n{fold2_out}"
    );
    assert_eq!(
        fs::read_to_string(root.join("three.txt")).unwrap(),
        "from c3\n"
    );
}

#[test]
fn test_4_undo_interactive_visual_smartlog_scripted_and_cancel() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_kinetic_repo(root);

    // Establish initial draft state with `first.txt`.
    assert_ok(
        &run_arks(root, &["draft", "-m", "first draft"], &[]),
        "draft 1",
    );
    fs::write(root.join("first.txt"), "first-content\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap 1");
    let wc_at_first = current_wc_oid(root);
    let op_at_first = latest_op(root)["op_id"].as_str().unwrap().to_string();

    // Perform 2 Kinetic operations atop `first draft`:
    // Op 1: `arks draft -m "second draft"`
    // Op 2: edit `second.txt` + `arks sl --snapshot`
    assert_ok(
        &run_arks(root, &["draft", "-m", "second draft"], &[]),
        "draft 2",
    );
    fs::write(root.join("second.txt"), "second-content\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap 2");
    let wc_at_second = current_wc_oid(root);
    let op_before_undo = latest_op(root)["op_id"].as_str().unwrap().to_string();

    // Backward compatibility: `arks undo 2 --preview --json` must remain non-interactive and
    // point directly at `op_at_first`.
    let preview_raw = assert_ok(
        &run_arks(root, &["undo", "2", "--preview", "--json"], &[]),
        "undo 2 --preview --json",
    );
    let preview_json: Value = serde_json::from_str(&preview_raw).unwrap();
    assert_eq!(
        preview_json["target_op_id"].as_str().unwrap(),
        op_at_first,
        "2-step undo preview must target the exact historical state after first draft"
    );

    // Cancel path (`q`): zero repo mutation!
    let cancel_out = assert_ok(
        &run_arks(root, &["undo", "-i"], &[("ARKS_TUI_SCRIPT", "q")]),
        "undo -i cancel",
    );
    assert!(
        cancel_out.to_ascii_lowercase().contains("undo cancelled"),
        "expected undo cancel message, got:\n{cancel_out}"
    );
    assert_eq!(current_wc_oid(root), wc_at_second);
    assert_eq!(latest_op(root)["op_id"].as_str().unwrap(), op_before_undo);
    assert!(root.join("second.txt").is_file());

    // Visual Smartlog + Operation Log scripted restore (`j,p,enter`):
    // `j` steps from -1 to -2, `p` expands Smartlog & affected-refs preview, `enter` restores!
    let undo_out = assert_ok(
        &run_arks(root, &["undo", "-i"], &[("ARKS_TUI_SCRIPT", "j,p,enter")]),
        "undo -i j,p,enter",
    );
    assert!(
        !undo_out.contains('\x1b'),
        "scripted undo TUI must emit clean plain-ASCII frames without ANSI escapes"
    );
    assert!(undo_out.contains("arks undo -i"));
    assert!(undo_out.contains("Smartlog at target op:"));
    assert!(undo_out.contains("[preview: expanded]"));
    assert!(undo_out.contains("first draft"));
    assert!(undo_out.contains("Undid 2 operation(s)"));

    // Verify repository working copy and worktree files match the exact chosen historical state!
    assert_eq!(current_wc_oid(root), wc_at_first);
    assert_eq!(
        fs::read_to_string(root.join("first.txt")).unwrap(),
        "first-content\n"
    );
    assert!(
        !root.join("second.txt").exists(),
        "second.txt must be cleanly removed after restoring 2 operations back"
    );
}

#[test]
fn test_5_readonly_pre_tui_zero_mutation_on_cancel_and_classic_repo() {
    // Part A: Classic repo (Kinetic disabled) must remain untouched on TUI cancel.
    let classic_dir = TempDir::new().unwrap();
    let classic = classic_dir.path();
    assert_ok(&run_arks(classic, &["init", "-b", "main"], &[]), "init");
    fs::write(classic.join("base.txt"), "base\n").unwrap();
    assert_ok(&run_arks(classic, &["add", "base.txt"], &[]), "add base");
    assert_ok(
        &run_arks(classic, &["commit", "-m", "base"], &[]),
        "commit base",
    );

    assert_ok(
        &run_arks(classic, &["checkout", "-b", "feat"], &[]),
        "checkout feat",
    );
    fs::write(classic.join("f1.txt"), "one\n").unwrap();
    fs::write(classic.join("f2.txt"), "two\n").unwrap();
    assert_ok(&run_arks(classic, &["add", "."], &[]), "add c1");
    assert_ok(
        &run_arks(classic, &["commit", "-m", "feat c1"], &[]),
        "commit c1",
    );

    fs::write(classic.join("f3.txt"), "three\n").unwrap();
    fs::write(classic.join("f4.txt"), "four\n").unwrap();
    assert_ok(&run_arks(classic, &["add", "."], &[]), "add c2");
    assert_ok(
        &run_arks(classic, &["commit", "-m", "feat c2"], &[]),
        "commit c2",
    );
    assert!(!classic.join(".git/arks").exists());

    let split_cancel = assert_ok(
        &run_arks(classic, &["split", "-i"], &[("ARKS_TUI_SCRIPT", "q")]),
        "classic split -i cancel",
    );
    assert!(split_cancel.contains("f3.txt") && split_cancel.contains("f4.txt"));
    assert!(
        !classic.join(".git/arks").exists(),
        "cancelling split -i on a classic repo must not enable Kinetic"
    );

    let fold_cancel = assert_ok(
        &run_arks(classic, &["fold", "-i"], &[("ARKS_TUI_SCRIPT", "q")]),
        "classic fold -i cancel",
    );
    assert!(fold_cancel.contains("feat c1") && fold_cancel.contains("feat c2"));
    assert!(
        !classic.join(".git/arks").exists(),
        "cancelling fold -i on a classic repo must not enable Kinetic"
    );

    let undo_classic = run_arks(classic, &["undo", "-i"], &[("ARKS_TUI_SCRIPT", "q")]);
    assert!(!undo_classic.status.success());
    assert!(
        !classic.join(".git/arks").exists(),
        "undo -i on a classic repo must not create .git/arks"
    );

    // Part B: Kinetic repo with unsnapshotted dirty files must NOT auto-snapshot on cancel.
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_kinetic_repo(root);
    assert_ok(&run_arks(root, &["draft", "-m", "draft 1"], &[]), "draft 1");
    fs::write(root.join("one.txt"), "one\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap 1");
    assert_ok(&run_arks(root, &["draft", "-m", "draft 2"], &[]), "draft 2");
    fs::write(root.join("two.txt"), "two\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap 2");

    let op_before = latest_op(root)["op_id"].as_str().unwrap().to_string();
    let wc_before = current_wc_oid(root);

    // Introduce unsnapshotted working-tree edits.
    fs::write(root.join("dirty_a.txt"), "unsnapshotted A\n").unwrap();
    fs::write(root.join("dirty_b.txt"), "unsnapshotted B\n").unwrap();

    let dirty_split = assert_ok(
        &run_arks(root, &["split", "-i"], &[("ARKS_TUI_SCRIPT", "q")]),
        "dirty split -i cancel",
    );
    assert!(
        dirty_split.contains("dirty_a.txt") && dirty_split.contains("dirty_b.txt"),
        "read-only pre-TUI scan must surface unsnapshotted worktree edits:\n{dirty_split}"
    );
    assert_eq!(latest_op(root)["op_id"].as_str().unwrap(), op_before);
    assert_eq!(current_wc_oid(root), wc_before);

    assert_ok(
        &run_arks(root, &["fold", "-i"], &[("ARKS_TUI_SCRIPT", "q")]),
        "dirty fold -i cancel",
    );
    assert_eq!(latest_op(root)["op_id"].as_str().unwrap(), op_before);
    assert_eq!(current_wc_oid(root), wc_before);

    assert_ok(
        &run_arks(root, &["undo", "-i"], &[("ARKS_TUI_SCRIPT", "q")]),
        "dirty undo -i cancel",
    );
    assert_eq!(latest_op(root)["op_id"].as_str().unwrap(), op_before);
    assert_eq!(current_wc_oid(root), wc_before);
}

#[test]
fn test_6_split_single_file_reject_and_script_caps_and_json_stderr() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();
    seed_kinetic_repo(root);

    // 1. P1-3: Empty delimiter-only or oversized ARKS_TUI_SCRIPT fails closed with exit 2.
    let commas = run_arks(root, &["split", "-i"], &[("ARKS_TUI_SCRIPT", ",,,")]);
    assert_eq!(
        commas.status.code(),
        Some(2),
        "empty token script `,,,` must fail closed with exit 2"
    );
    let oversized_script = "j,".repeat(9000);
    let too_big = run_arks(
        root,
        &["split", "-i"],
        &[("ARKS_TUI_SCRIPT", &oversized_script)],
    );
    assert_eq!(
        too_big.status.code(),
        Some(2),
        "oversized ARKS_TUI_SCRIPT must fail closed with exit 2"
    );
    let too_many_keys = vec!["j"; 1025].join(",");
    let key_cap = run_arks(
        root,
        &["fold", "-i"],
        &[("ARKS_TUI_SCRIPT", &too_many_keys)],
    );
    assert_eq!(
        key_cap.status.code(),
        Some(2),
        ">1024 keys in ARKS_TUI_SCRIPT must fail closed with exit 2"
    );

    // 2. P0-4: Single changed file is rejected upfront instead of looping unconfirmably.
    assert_ok(
        &run_arks(root, &["draft", "-m", "single file"], &[]),
        "draft single",
    );
    fs::write(root.join("only.txt"), "solo\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap single");
    let op_before_single = latest_op(root)["op_id"].as_str().unwrap().to_string();

    let single_out = run_arks(
        root,
        &["split", "-i"],
        &[("ARKS_TUI_SCRIPT", "space,enter")],
    );
    assert!(
        !single_out.status.success(),
        "split -i with <2 changed files must fail closed upfront"
    );
    let single_err = String::from_utf8_lossy(&single_out.stderr);
    assert!(
        single_err.contains("at least 2 changed files"),
        "expected upfront <2 files error, got:\n{single_err}"
    );
    assert_eq!(latest_op(root)["op_id"].as_str().unwrap(), op_before_single);

    // 3. P1-4: Combining `--json` with `-i` renders TUI frames to stderr so stdout is pure JSON!
    fs::write(root.join("second.txt"), "second\n").unwrap();
    assert_ok(&run_arks(root, &["sl", "--snapshot"], &[]), "snap two");

    // 3a. split -i --json cancel
    let split_cancel_out = run_arks(
        root,
        &["split", "-i", "--json"],
        &[("ARKS_TUI_SCRIPT", "q")],
    );
    assert!(split_cancel_out.status.success());
    let sc_stdout = String::from_utf8_lossy(&split_cancel_out.stdout);
    let sc_stderr = String::from_utf8_lossy(&split_cancel_out.stderr);
    let sc_json: Value = serde_json::from_str(&sc_stdout)
        .expect("split -i --json cancel stdout must be pure valid JSON");
    assert_eq!(sc_json["ok"], true);
    assert_eq!(sc_json["cancelled"], true);
    assert!(
        sc_stderr.contains("arks split -i"),
        "TUI frames must render to stderr under --json; stderr:\n{sc_stderr}"
    );

    // 3b. split -i --json confirm
    let split_json_out = run_arks(
        root,
        &["split", "-i", "--json"],
        &[("ARKS_TUI_SCRIPT", "space,enter")],
    );
    assert!(split_json_out.status.success());
    let sj_stdout = String::from_utf8_lossy(&split_json_out.stdout);
    let sj_stderr = String::from_utf8_lossy(&split_json_out.stderr);
    let sj_json: Value = serde_json::from_str(&sj_stdout)
        .expect("split -i --json confirm stdout must be pure valid JSON");
    assert_eq!(sj_json["ok"], true);
    assert!(sj_json["first_commit_oid"].is_string());
    assert!(sj_json["second_commit_oid"].is_string());
    assert!(sj_stderr.contains("arks split -i"));

    // 3c. fold -i --json confirm (folds the two split commits back together)
    let fold_json_out = run_arks(
        root,
        &["fold", "-i", "--json"],
        &[("ARKS_TUI_SCRIPT", "enter")],
    );
    assert!(fold_json_out.status.success());
    let fj_stdout = String::from_utf8_lossy(&fold_json_out.stdout);
    let fj_stderr = String::from_utf8_lossy(&fold_json_out.stderr);
    let fj_json: Value = serde_json::from_str(&fj_stdout)
        .expect("fold -i --json confirm stdout must be pure valid JSON");
    assert_eq!(fj_json["ok"], true);
    assert!(fj_json["commit_oid"].is_string());
    assert!(fj_stderr.contains("arks fold -i"));

    // 3d. undo -i --json confirm
    let undo_json_out = run_arks(
        root,
        &["undo", "-i", "--json"],
        &[("ARKS_TUI_SCRIPT", "enter")],
    );
    assert!(undo_json_out.status.success());
    let uj_stdout = String::from_utf8_lossy(&undo_json_out.stdout);
    let uj_stderr = String::from_utf8_lossy(&undo_json_out.stderr);
    let uj_json: Value = serde_json::from_str(&uj_stdout)
        .expect("undo -i --json confirm stdout must be pure valid JSON");
    assert_eq!(uj_json["ok"], true);
    assert_eq!(uj_json["steps"], 1);
    assert!(uj_stderr.contains("arks undo -i"));
}
