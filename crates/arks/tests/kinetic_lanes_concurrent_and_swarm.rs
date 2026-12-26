//! E2E regression tests covering #769, #770, #771, #773, and #786:
//! - #769: Immutable pushed commit guard on snapshot + `push --onto` remote pre-validation
//! - #770: Concurrent virtual lanes lease gating, `refs/arks/lanes/<name>`, GC safety, clean index
//! - #771: `arks swarm integrate --linear` / `-m` / `--message-from` / `skipped` / valid Change-Id trailers
//! - #773: Nested git-ignored `ws spawn --dir`, `workspace.root` / `[workspace] root`, and fail-closed `ws remove`
//! - #786: `[kinetic].draft_in_main_checkout`, detached-by-draft visibility, `swarm integrate` HEAD reattach & `--abandon-drafts`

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
        .env("GIT_AUTHOR_NAME", "Concurrent Tester")
        .env("GIT_AUTHOR_EMAIL", "concurrent@example.com")
        .env("GIT_COMMITTER_NAME", "Concurrent Tester")
        .env("GIT_COMMITTER_EMAIL", "concurrent@example.com")
        .env("ARKS_ACTOR", "concurrent-tester");
    if !envs.iter().any(|(k, _)| *k == "ARKS_PERSONALITY") {
        cmd.env("ARKS_PERSONALITY", "arks");
    }
    for (k, v) in envs {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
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

fn run_git(cwd: &Path, args: &[&str]) -> Output {
    // arks-oracle: invoke stock git strictly as test oracle to verify interoperability.
    Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_AUTHOR_NAME", "Concurrent Tester")
        .env("GIT_AUTHOR_EMAIL", "concurrent@example.com")
        .env("GIT_COMMITTER_NAME", "Concurrent Tester")
        .env("GIT_COMMITTER_EMAIL", "concurrent@example.com")
        .output()
        .expect("spawn git oracle")
}

fn setup_repo_with_origin(tmp: &TempDir) -> (std::path::PathBuf, std::path::PathBuf) {
    let remote = tmp.path().join("origin.git");
    let root = tmp.path().join("repo");
    assert_ok(
        &run_arks(
            tmp.path(),
            &["init", "--bare", remote.to_str().unwrap()],
            &[],
        ),
        "init bare",
    );
    assert_ok(
        &run_arks(
            tmp.path(),
            &["init", "-b", "main", root.to_str().unwrap()],
            &[],
        ),
        "init repo",
    );
    assert_ok(
        &run_arks(&root, &["config", "user.name", "Concurrent Tester"], &[]),
        "config user.name",
    );
    assert_ok(
        &run_arks(
            &root,
            &["config", "user.email", "concurrent@example.com"],
            &[],
        ),
        "config user.email",
    );
    assert_ok(
        &run_arks(
            &root,
            &["remote", "add", "origin", remote.to_str().unwrap()],
            &[],
        ),
        "remote add origin",
    );

    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::create_dir_all(root.join("pkg-b")).unwrap();
    fs::write(root.join("pkg-a/index.ts"), "export const a = 1;\n").unwrap();
    fs::write(root.join("pkg-b/index.ts"), "export const b = 1;\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "."], &[]), "add initial");
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: init"], &[]),
        "initial commit",
    );
    assert_ok(
        &run_arks(&root, &["push", "-u", "origin", "main"], &[]),
        "push main",
    );
    assert_ok(
        &run_arks(&root, &["kinetic", "enable"], &[]),
        "kinetic enable",
    );
    (root, remote)
}

#[test]
fn issue_769_immutable_pushed_commit_not_amended_and_push_onto_prechecks() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(&root, &["lane", "create", "lb"], &[]),
        "create lb",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "sa", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "sb", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lb",
    );

    fs::write(root.join("pkg-a/index.ts"), "export const a = 2;\n").unwrap();
    fs::write(root.join("pkg-b/index.ts"), "export const b = 2;\n").unwrap();

    let la_out = assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat(a): bump", "--json"],
            &[],
        ),
        "commit la",
    );
    let la_json: serde_json::Value = serde_json::from_str(&la_out).unwrap();
    let la_oid = la_json["commit_oid"].as_str().unwrap();

    // Advance `main` explicitly to `la` and push it to `origin/main` so `la` is published.
    assert_ok(
        &run_arks(&root, &["update-ref", "refs/heads/main", la_oid], &[]),
        "advance main",
    );
    assert_ok(
        &run_arks(&root, &["push", "origin", "main"], &[]),
        "push la",
    );
    assert_ok(&run_arks(&root, &["sl"], &[]), "sync @ with pushed main");

    let origin_main = assert_ok(
        &run_arks(&root, &["rev-parse", "origin/main"], &[]),
        "origin/main",
    )
    .trim()
    .to_string();
    assert_eq!(origin_main, la_oid);

    // 1. Plain Git remote `arks lane push lb --onto main` MUST fail BEFORE snapshotting/mutating!
    let onto_fail = run_arks(&root, &["lane", "push", "lb", "--onto", "main"], &[]);
    assert!(
        !onto_fail.status.success(),
        "lane push --onto plain bare remote must fail"
    );
    let main_after_onto = assert_ok(
        &run_arks(&root, &["rev-parse", "main"], &[]),
        "main after failed onto",
    )
    .trim()
    .to_string();
    assert_eq!(
        main_after_onto, origin_main,
        "failed `lane push --onto` must leave main == origin/main"
    );

    // 2. Commit `lb`, then run `arks draft` -> snapshot MUST NOT amend pushed `la`!
    assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "lb", "-m", "feat(b): bump", "--json"],
            &[],
        ),
        "commit lb",
    );
    let _ = run_arks(&root, &["draft"], &[]);
    let main_after_draft = assert_ok(
        &run_arks(&root, &["rev-parse", "main"], &[]),
        "main after draft",
    )
    .trim()
    .to_string();
    assert_eq!(
        main_after_draft, origin_main,
        "snapshot/draft MUST NOT amend pushed origin/main commit or move main (#769)"
    );
}

#[test]
fn issue_770_concurrent_lanes_lease_gating_ref_pinning_gc_and_clean_index() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(&root, &["lane", "create", "lb"], &[]),
        "create lb",
    );

    // 1. Without a lease or require_lease, ARKS_LANE=la auto-claims unleased edits AND emits a warning.
    fs::write(root.join("pkg-a/index.ts"), "export const a = 10;\n").unwrap();
    let status_warn = run_arks(&root, &["lane", "status"], &[("ARKS_LANE", "la")]);
    assert_ok(&status_warn, "status warn");
    let stderr_warn = String::from_utf8_lossy(&status_warn.stderr);
    assert!(
        stderr_warn.contains("auto-attributed unleased edit(s) via ARKS_LANE"),
        "expected unleased auto-attribution warning on stderr, got: {stderr_warn}"
    );

    // 2. With `[kinetic] require_lease = true`, unleased edits from session B stay unassigned!
    fs::create_dir_all(root.join(".arks")).unwrap();
    fs::write(
        root.join(".arks/policy.toml"),
        "[kinetic]\nrequire_lease = true\n",
    )
    .unwrap();
    fs::write(root.join("pkg-b/index.ts"), "export const b = 20;\n").unwrap();
    let gated_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "status", "--all", "--json"],
            &[("ARKS_LANE", "la")],
        ),
        "gated status",
    ))
    .unwrap();
    assert!(
        gated_json["unassigned_hunks"]
            .as_array()
            .unwrap()
            .iter()
            .any(|h| h["path"] == "pkg-b/index.ts"),
        "pkg-b hunk must remain unassigned under require_lease=true: {gated_json}"
    );

    // 3. Acquire leases and test multi-lane commit ref pinning, unbound main isolation, GC survival, and clean index.
    fs::remove_dir_all(root.join(".arks")).unwrap();
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "sb", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lb",
    );
    let main_before = assert_ok(&run_arks(&root, &["rev-parse", "main"], &[]), "main before")
        .trim()
        .to_string();

    let la_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat(a): bump", "--json"],
            &[],
        ),
        "commit la",
    ))
    .unwrap();
    let la_oid = la_out["commit_oid"].as_str().unwrap();

    // Unbound `main` must NOT be hijacked by `lane commit la`!
    let main_after_la = assert_ok(
        &run_arks(&root, &["rev-parse", "main"], &[]),
        "main after la",
    )
    .trim()
    .to_string();
    assert_eq!(
        main_after_la, main_before,
        "lane commit must not move unbound main"
    );

    // Simulate landing `la` onto `main`, then commit `lb` later.
    assert_ok(
        &run_arks(&root, &["reset", "--hard", la_oid], &[]),
        "ff main to la",
    );
    // Re-dirty `pkg-b` for `lb` and assign/commit `lb`.
    fs::write(root.join("pkg-b/index.ts"), "export const b = 20;\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "status", "--all"], &[]),
        "status lb after ff",
    );
    let lb_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "lb", "-m", "feat(b): bump", "--json"],
            &[],
        ),
        "commit lb",
    ))
    .unwrap();
    let lb_oid = lb_out["commit_oid"].as_str().unwrap();

    // Hidden ref `refs/arks/lanes/lb` MUST pin `lb` and survive stock `git gc --prune=now`.
    let contains = run_git(&root, &["for-each-ref", "--contains", lb_oid]);
    assert!(contains.status.success());
    let refs_text = String::from_utf8_lossy(&contains.stdout);
    assert!(
        refs_text.contains("refs/arks/lanes/lb"),
        "expected refs/arks/lanes/lb to contain {lb_oid}, got:\n{refs_text}"
    );

    let gc = run_git(&root, &["gc", "--prune=now"]);
    assert!(
        gc.status.success(),
        "git gc failed: {}",
        String::from_utf8_lossy(&gc.stderr)
    );
    let obj_type = assert_ok(
        &run_arks(&root, &["cat-file", "-t", lb_oid], &[]),
        "lb survived gc",
    );
    assert_eq!(obj_type.trim(), "commit");

    // Index MUST NOT hold staged lane changes against HEAD (`git diff --cached` clean).
    let staged = run_git(&root, &["diff", "--cached", "--name-only"]);
    assert!(staged.status.success());
    assert_eq!(
        String::from_utf8_lossy(&staged.stdout).trim(),
        "",
        "expected clean index after lane commit"
    );

    let fsck = run_git(&root, &["fsck", "--full", "--strict"]);
    assert!(
        fsck.status.success(),
        "git fsck failed: {}",
        String::from_utf8_lossy(&fsck.stderr)
    );
}

#[test]
fn issue_771_swarm_integrate_linear_squash_message_skipped_and_valid_trailers() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(&root, &["lane", "create", "lb"], &[]),
        "create lb",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "sa", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "sb", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lb",
    );

    fs::write(root.join("pkg-a/index.ts"), "export const a = 2;\n").unwrap();
    fs::write(root.join("pkg-b/index.ts"), "export const b = 2;\n").unwrap();

    let la_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat(a): land a", "--json"],
            &[],
        ),
        "commit la",
    ))
    .unwrap();
    let la_oid = la_json["commit_oid"].as_str().unwrap().to_string();

    let lb_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "lb",
                "-m",
                "feat(b): bump b\n\nPreserve body paragraph.",
                "--json",
            ],
            &[],
        ),
        "commit lb",
    ))
    .unwrap();
    let lb_oid = lb_json["commit_oid"].as_str().unwrap().to_string();
    let lb_uid = lb_json["change_uid"].as_str().unwrap().to_string();

    // Advance `main` to `la`, so `la` is already an ancestor of `main`.
    assert_ok(
        &run_arks(&root, &["reset", "--hard", &la_oid], &[]),
        "ff main to la",
    );

    // 1. Default squash with custom `-m` + ancestor skipping + valid trailer parsing.
    let sq_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &la_oid,
                &lb_oid,
                "--onto",
                "main",
                "-m",
                "feat: custom squash integrate",
                "--json",
            ],
            &[],
        ),
        "swarm squash -m",
    ))
    .unwrap();
    assert_eq!(sq_out["mode"], "squash");
    assert_eq!(sq_out["integrated_count"], 1);
    assert_eq!(sq_out["skipped"][0]["id"], la_oid);
    assert_eq!(sq_out["skipped"][0]["reason"], "already-ancestor");
    let subj = assert_ok(
        &run_arks(&root, &["log", "-1", "--format=%s", "main"], &[]),
        "squash subject",
    );
    assert_eq!(subj.trim(), "feat: custom squash integrate");
    let msg_body = assert_ok(
        &run_arks(&root, &["log", "-1", "--format=%B", "main"], &[]),
        "squash body",
    );
    let trailers = Command::new("git")
        .args(["interpret-trailers", "--parse"])
        .current_dir(&root)
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .spawn()
        .and_then(|mut child| {
            use std::io::Write;
            child
                .stdin
                .as_mut()
                .unwrap()
                .write_all(msg_body.as_bytes())
                .unwrap();
            child.wait_with_output()
        })
        .expect("git interpret-trailers");
    let parsed_trailers = String::from_utf8_lossy(&trailers.stdout);
    assert!(
        parsed_trailers.contains("Arks-Change-Id:"),
        "expected valid parsed trailer block via git interpret-trailers, got: {parsed_trailers:?} from:\n{msg_body}"
    );

    // Undo and verify default squash lists integrated subjects + blank-line trailer!
    assert_ok(&run_arks(&root, &["undo", "--json"], &[]), "undo squash");
    assert_ok(
        &run_arks(
            &root,
            &["swarm", "integrate", &lb_oid, "--onto", "main", "--json"],
            &[],
        ),
        "default squash",
    );
    let default_body = assert_ok(
        &run_arks(&root, &["log", "-1", "--format=%B", "main"], &[]),
        "default body",
    );
    assert!(
        default_body.contains("\n\n- feat(b): bump b"),
        "default squash body missing subject bullet:\n{default_body}"
    );
    assert!(
        default_body.contains("\n\nArks-Change-Id:"),
        "trailer missing blank line:\n{default_body}"
    );

    // Undo and verify `--message-from` copies original message without losing Change-Id trailer formatting!
    assert_ok(
        &run_arks(&root, &["undo", "--json"], &[]),
        "undo default squash",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &lb_oid,
                "--onto",
                "main",
                "--message-from",
                &lb_oid,
                "--json",
            ],
            &[],
        ),
        "squash --message-from",
    );
    let msg_from_body = assert_ok(
        &run_arks(&root, &["log", "-1", "--format=%B", "main"], &[]),
        "message-from body",
    );
    assert!(msg_from_body.starts_with("feat(b): bump b"));
    assert!(msg_from_body.contains("Preserve body paragraph."));
    assert!(msg_from_body.contains("Arks-Change-Id:"));

    // Undo and test `--linear`: preserves subject, body, and exact ChangeUid!
    assert_ok(
        &run_arks(&root, &["undo", "--json"], &[]),
        "undo message-from squash",
    );
    let lin_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &la_oid,
                &lb_oid,
                "--onto",
                "main",
                "--linear",
                "--json",
            ],
            &[],
        ),
        "swarm linear",
    ))
    .unwrap();
    assert_eq!(lin_out["mode"], "linear");
    assert_eq!(lin_out["integrated_count"], 1);
    assert_eq!(lin_out["change_uid"], lb_uid);
    assert_eq!(lin_out["skipped"][0]["reason"], "already-ancestor");
    assert_eq!(
        assert_ok(
            &run_arks(&root, &["log", "-1", "--format=%s", "main"], &[]),
            "linear subject"
        )
        .trim(),
        "feat(b): bump b"
    );
    let lin_body = assert_ok(
        &run_arks(&root, &["log", "-1", "--format=%B", "main"], &[]),
        "linear body",
    );
    assert!(lin_body.contains("Preserve body paragraph."));

    // All-ancestor integration returns clean 0-count skipped JSON without mutating `main`.
    let noop_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &la_oid,
                "--onto",
                "main",
                "--linear",
                "--json",
            ],
            &[],
        ),
        "all ancestor noop",
    ))
    .unwrap();
    assert_eq!(noop_out["ok"], true);
    assert_eq!(noop_out["integrated_count"], 0);
    assert_eq!(noop_out["skipped"][0]["reason"], "already-ancestor");

    // Policy `[trunk] integrate = "linear"` becomes default after undoing back before linear replay.
    assert_ok(&run_arks(&root, &["undo", "--json"], &[]), "undo linear");
    fs::create_dir_all(root.join(".arks")).unwrap();
    fs::write(
        root.join(".arks/policy.toml"),
        "[trunk]\nintegrate = \"linear\"\n",
    )
    .unwrap();
    let pol_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["swarm", "integrate", &lb_oid, "--onto", "main", "--json"],
            &[],
        ),
        "policy linear integrate",
    ))
    .unwrap();
    assert_eq!(pol_out["mode"], "linear");
    assert_eq!(
        assert_ok(
            &run_arks(&root, &["log", "-1", "--format=%s", "main"], &[]),
            "policy linear subject"
        )
        .trim(),
        "feat(b): bump b"
    );

    // Bookmark advancement (default) & cleanup (--delete-bookmarks) on `arks swarm integrate` (#771 comment):
    assert_ok(
        &run_arks(&root, &["undo", "--json"], &[]),
        "undo policy linear",
    );
    assert_ok(
        &run_arks(
            &root,
            &["bookmark", "create", "lane/lb", "-r", &lb_oid],
            &[],
        ),
        "create lane/lb bookmark",
    );
    let adv_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["swarm", "integrate", "lane/lb", "--onto", "main", "--json"],
            &[],
        ),
        "swarm integrate bookmark advance",
    ))
    .unwrap();
    let adv_oid = adv_out["integrated_commit_oid"].as_str().unwrap();
    assert_eq!(adv_out["updated_bookmarks"], serde_json::json!(["lane/lb"]));
    assert_eq!(adv_out["deleted_bookmarks"], serde_json::json!([]));
    assert_eq!(
        assert_ok(
            &run_arks(&root, &["rev-parse", "lane/lb"], &[]),
            "lane/lb moved"
        )
        .trim(),
        adv_oid
    );

    // Undo restores bookmark to pre-integration OID; `--delete-bookmarks` removes it completely.
    assert_ok(
        &run_arks(&root, &["undo", "--json"], &[]),
        "undo bookmark advance",
    );
    assert_eq!(
        assert_ok(
            &run_arks(&root, &["rev-parse", "lane/lb"], &[]),
            "lane/lb restored"
        )
        .trim(),
        lb_oid
    );
    let del_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                "lane/lb",
                "--onto",
                "main",
                "--delete-bookmarks",
                "--json",
            ],
            &[],
        ),
        "swarm integrate delete bookmarks",
    ))
    .unwrap();
    assert_eq!(del_out["deleted_bookmarks"], serde_json::json!(["lane/lb"]));
    assert_eq!(del_out["updated_bookmarks"], serde_json::json!([]));
    let show_deleted = run_arks(&root, &["rev-parse", "--verify", "refs/heads/lane/lb"], &[]);
    assert!(
        !show_deleted.status.success(),
        "refs/heads/lane/lb should be deleted after --delete-bookmarks"
    );
    let bm_list = assert_ok(
        &run_arks(&root, &["bookmark", "list", "--json"], &[]),
        "bm list",
    );
    assert!(
        !bm_list.contains("\"lane/lb\""),
        "bookmark list must not contain deleted lane/lb: {bm_list}"
    );
}

#[test]
fn issue_773_nested_gitignored_ws_spawn_root_config_and_unknown_remove() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    // Commit `.gitignore` ignoring `.claude/` and `.arks/worktrees/`.
    fs::write(root.join(".gitignore"), ".claude/\n.arks/worktrees/\n").unwrap();
    assert_ok(
        &run_arks(&root, &["add", ".gitignore"], &[]),
        "add gitignore",
    );
    assert_ok(
        &run_arks(
            &root,
            &["commit", "-m", "chore: ignore nested worktrees"],
            &[],
        ),
        "commit gitignore",
    );

    // 1. Unknown `ws remove` MUST fail closed with JSON `ok: false` and `code: "not_found"`.
    let rm_missing = run_arks(&root, &["ws", "remove", "does-not-exist", "--json"], &[]);
    assert!(
        !rm_missing.status.success(),
        "ws remove on unknown id must fail"
    );
    let rm_json: serde_json::Value =
        serde_json::from_slice(&rm_missing.stdout).expect("json error on stdout");
    assert_eq!(rm_json["ok"], false);
    assert_eq!(rm_json["error"]["code"], "not_found");

    // 2. Unignored nested `--dir` and tracked directory `--dir` MUST fail.
    let bad_unignored = run_arks(
        &root,
        &[
            "ws",
            "spawn",
            "bad1",
            "--cow",
            "--dir",
            "unignored/d1",
            "--json",
        ],
        &[],
    );
    assert!(
        !bad_unignored.status.success(),
        "unignored nested dir must be rejected"
    );
    let bad_tracked = run_arks(
        &root,
        &["ws", "spawn", "bad2", "--cow", "--dir", "pkg-a", "--json"],
        &[],
    );
    assert!(
        !bad_tracked.status.success(),
        "tracked path dir must be rejected"
    );

    // 3. Git-ignored nested `--dir` MUST succeed and remain hidden from parent `snapshot`/`draft`.
    let nested_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "ws",
                "spawn",
                "d1",
                "--cow",
                "--dir",
                ".claude/worktrees/d1",
                "--json",
            ],
            &[],
        ),
        "ws spawn nested ignored dir",
    ))
    .unwrap();
    assert_eq!(nested_out["colocated"], true);
    assert!(root.join(".claude/worktrees/d1/.git").is_file());

    // Parent snapshot must NOT include nested workspace files!
    fs::write(root.join(".claude/worktrees/d1/scratch.txt"), "inside ws\n").unwrap();
    fs::write(root.join("top.txt"), "parent edit\n").unwrap();
    let draft_out = assert_ok(
        &run_arks(&root, &["draft", "-m", "wip: parent"], &[]),
        "parent draft",
    );
    let _ = draft_out;
    let parent_tree = assert_ok(
        &run_arks(&root, &["ls-tree", "--name-only", "-r", "@"], &[]),
        "parent ls-tree",
    );
    assert!(
        !parent_tree.contains("d1"),
        "parent snapshot leaked nested workspace: {parent_tree}"
    );
    assert_ok(
        &run_arks(&root, &["ws", "remove", "d1", "--force", "--json"], &[]),
        "rm d1",
    );

    // 4. `arks config workspace.root` sets default placement for `arks ws spawn --cow`.
    assert_ok(
        &run_arks(
            &root,
            &["config", "workspace.root", ".claude/worktrees"],
            &[],
        ),
        "config workspace.root",
    );
    let cfg_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["ws", "spawn", "cfg-w1", "--cow", "--json"], &[]),
        "ws spawn via config workspace.root",
    ))
    .unwrap();
    assert!(
        cfg_out["root_path"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .ends_with(".claude/worktrees/cfg-w1"),
        "expected configured root placement, got: {cfg_out}"
    );
    assert_ok(
        &run_arks(&root, &["ws", "remove", "cfg-w1", "--json"], &[]),
        "rm cfg-w1",
    );

    // 5. `.arks/policy.toml` `[workspace] root` acts as repository default when git config is unset.
    assert_ok(
        &run_arks(&root, &["config", "--unset", "workspace.root"], &[]),
        "unset workspace.root",
    );
    fs::create_dir_all(root.join(".arks")).unwrap();
    fs::write(
        root.join(".arks/policy.toml"),
        "[workspace]\nroot = \".arks/worktrees\"\n",
    )
    .unwrap();
    let pol_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["ws", "spawn", "pol-w1", "--cow", "--json"], &[]),
        "ws spawn via policy [workspace].root",
    ))
    .unwrap();
    assert!(
        pol_out["root_path"]
            .as_str()
            .unwrap()
            .replace('\\', "/")
            .ends_with(".arks/worktrees/pol-w1"),
        "expected policy [workspace].root placement, got: {pol_out}"
    );
    assert_ok(
        &run_arks(&root, &["ws", "remove", "pol-w1", "--json"], &[]),
        "rm pol-w1",
    );

    // 6. Help output explicitly documents `--cow` linked worktree registration.
    let spawn_help = assert_ok(
        &run_arks(&root, &["ws", "spawn", "--help"], &[]),
        "ws spawn --help",
    );
    assert!(
        spawn_help.contains("--cow") && spawn_help.contains("linked worktree"),
        "help must document linked worktree registration on --cow:\n{spawn_help}"
    );
}

#[test]
fn issue_786_draft_policy_swarm_reattach_head_abandon_drafts_and_visibility() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    // Commit `.gitignore` ignoring `.arks/worktrees/`.
    fs::write(root.join(".gitignore"), ".arks/worktrees/\n").unwrap();
    assert_ok(
        &run_arks(&root, &["add", ".gitignore"], &[]),
        "add gitignore",
    );
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: ignore worktrees"], &[]),
        "commit gitignore",
    );

    // 1. `[kinetic].draft_in_main_checkout = "deny"` blocks `arks draft` in main checkout
    //    while still allowing `arks draft` inside a spawned linked workspace.
    fs::create_dir_all(root.join(".arks")).unwrap();
    fs::write(
        root.join(".arks/policy.toml"),
        "[kinetic]\ndraft_in_main_checkout = \"deny\"\n",
    )
    .unwrap();
    let deny_out = run_arks(&root, &["draft", "-m", "wip"], &[]);
    assert!(
        !deny_out.status.success(),
        "draft in main checkout must be denied when policy is deny"
    );
    let deny_err = String::from_utf8_lossy(&deny_out.stderr);
    assert!(
        deny_err.contains("draft_in_main_checkout"),
        "deny error must mention draft_in_main_checkout: {deny_err}"
    );
    let check_out = run_arks(
        &root,
        &["policy", "check", "--", "arks", "draft", "-m", "wip"],
        &[],
    );
    assert!(
        !check_out.status.success(),
        "policy check must fail closed for denied draft"
    );

    assert_ok(
        &run_arks(
            &root,
            &[
                "ws",
                "spawn",
                "w1",
                "--cow",
                "--dir",
                ".arks/worktrees/w1",
                "--json",
            ],
            &[],
        ),
        "ws spawn w1",
    );
    assert_ok(
        &run_arks(
            &root.join(".arks/worktrees/w1"),
            &["draft", "-m", "wip inside ws"],
            &[],
        ),
        "draft inside linked workspace",
    );
    assert_ok(
        &run_arks(&root, &["ws", "remove", "w1", "--json"], &[]),
        "ws remove w1",
    );

    // 2. `[kinetic].draft_in_main_checkout = "warn"` allows `arks draft` with warning,
    //    and surfaces detached-by-draft visibility in `sl` and `ARKS_PERSONALITY=arks status`.
    fs::write(
        root.join(".arks/policy.toml"),
        "[kinetic]\ndraft_in_main_checkout = \"warn\"\n",
    )
    .unwrap();
    assert_ok(
        &run_arks(&root, &["add", ".arks/policy.toml"], &[]),
        "add policy warn",
    );
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: warn draft policy"], &[]),
        "commit policy warn",
    );

    let warn_draft = run_arks(&root, &["draft", "-m", "wip"], &[]);
    let _ = assert_ok(&warn_draft, "draft under warn policy");
    let warn_err = String::from_utf8_lossy(&warn_draft.stderr);
    assert!(
        warn_err.contains("draft_in_main_checkout"),
        "warn policy must print warning referencing draft_in_main_checkout: {warn_err}"
    );
    assert!(
        !run_git(&root, &["symbolic-ref", "--short", "HEAD"])
            .status
            .success(),
        "draft must detach HEAD"
    );

    let sl_rows: Vec<serde_json::Value> = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["sl", "--json"], &[]),
        "sl json detached draft",
    ))
    .unwrap();
    assert!(
        sl_rows.iter().any(|r| {
            r["is_working_copy"] == true
                && r["head_detached_by"] == "draft"
                && r["reattach_hint"]
                    .as_str()
                    .is_some_and(|h| h.contains("arks switch main"))
        }),
        "sl --json must surface head_detached_by=draft & reattach_hint: {sl_rows:?}"
    );
    let sl_text = assert_ok(&run_arks(&root, &["sl"], &[]), "sl text detached draft");
    assert!(
        sl_text.contains("HEAD detached by Kinetic draft") && sl_text.contains("arks switch main"),
        "sl text must show reattach hint: {sl_text}"
    );

    let arks_status = assert_ok(&run_arks(&root, &["status"], &[]), "arks status");
    assert!(
        arks_status.contains("detached by Kinetic draft")
            && arks_status.contains("arks switch main"),
        "arks status must hint detached draft: {arks_status}"
    );
    let git_status = assert_ok(
        &run_arks(&root, &["status"], &[("ARKS_PERSONALITY", "git")]),
        "git personality status",
    );
    assert!(
        !git_status.contains("detached by Kinetic draft"),
        "git personality status must stay clean: {git_status}"
    );
    let porcelain_status = assert_ok(
        &run_arks(&root, &["status", "--porcelain"], &[]),
        "porcelain",
    );
    assert!(
        !porcelain_status.contains("detached by Kinetic draft"),
        "porcelain status must stay clean: {porcelain_status}"
    );

    // 3. Create two disjoint lanes from `main` while HEAD is detached, then integrate with
    //    `--linear --abandon-drafts`: HEAD reattaches to `main`, `wip` is pruned, and `arks undo`
    //    restores both detached HEAD and the `wip` draft.
    assert_ok(
        &run_arks(&root, &["lane", "create", "la", "--from", "main"], &[]),
        "lane la",
    );
    assert_ok(
        &run_arks(&root, &["lane", "create", "lb", "--from", "main"], &[]),
        "lane lb",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "sa", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "sb", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lb",
    );
    fs::write(root.join("pkg-a/index.ts"), "export const a = 786;\n").unwrap();
    fs::write(root.join("pkg-b/index.ts"), "export const b = 786;\n").unwrap();
    let la_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat(a): 786", "--json"],
            &[],
        ),
        "commit la",
    ))
    .unwrap();
    let la_oid = la_json["commit_oid"].as_str().unwrap().to_string();
    let lb_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "lb", "-m", "feat(b): 786", "--json"],
            &[],
        ),
        "commit lb",
    ))
    .unwrap();
    let lb_oid = lb_json["commit_oid"].as_str().unwrap().to_string();

    let int_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &la_oid,
                &lb_oid,
                "--onto",
                "main",
                "--linear",
                "--abandon-drafts",
                "--json",
            ],
            &[],
        ),
        "swarm integrate abandon-drafts",
    ))
    .unwrap();
    assert_eq!(
        int_json["head_attached"], "main",
        "HEAD must reattach: {int_json}"
    );
    let head_branch = assert_ok(
        &run_git(&root, &["symbolic-ref", "--short", "HEAD"]),
        "head branch",
    );
    assert_eq!(head_branch.trim(), "main");
    let abandoned = int_json["abandoned_drafts"]
        .as_array()
        .expect("abandoned_drafts array");
    assert!(
        !abandoned.is_empty(),
        "expected integrated/empty draft to be abandoned: {int_json}"
    );
    let sl_after_abandon: Vec<serde_json::Value> = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["sl", "--json"], &[]),
        "sl after abandon",
    ))
    .unwrap();
    assert!(
        !sl_after_abandon.iter().any(|r| r["subject"] == "wip"),
        "wip draft should be removed from smartlog after --abandon-drafts: {sl_after_abandon:?}"
    );

    // Undo restores detached HEAD and the `wip` draft.
    assert_ok(&run_arks(&root, &["undo"], &[]), "undo integrate");
    assert!(
        !run_git(&root, &["symbolic-ref", "--short", "HEAD"])
            .status
            .success(),
        "undo must restore detached HEAD"
    );
    let sl_after_undo: Vec<serde_json::Value> = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["sl", "--json"], &[]),
        "sl after undo",
    ))
    .unwrap();
    assert!(
        sl_after_undo.iter().any(|r| r["subject"] == "wip"),
        "undo must restore abandoned wip draft: {sl_after_undo:?}"
    );

    // 4. `--no-attach-head` and `[trunk].attach_head = false` keep HEAD detached,
    //    and `--attach-head` overrides `[trunk].attach_head = false`.
    let no_attach_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &la_oid,
                &lb_oid,
                "--onto",
                "main",
                "--linear",
                "--no-attach-head",
                "--json",
            ],
            &[],
        ),
        "swarm integrate --no-attach-head",
    ))
    .unwrap();
    assert!(
        no_attach_json["head_attached"].is_null(),
        "--no-attach-head must leave head_attached null: {no_attach_json}"
    );
    assert!(
        !run_git(&root, &["symbolic-ref", "--short", "HEAD"])
            .status
            .success(),
        "--no-attach-head must keep HEAD detached"
    );

    // After the undo above the lanes stay applied (#991), so the working tree holds
    // their content over the detached `HEAD`; it equals `main`, which now contains
    // both lanes. `switch` reads applied lane content as local changes, hence `-f`.
    assert_ok(
        &run_arks(&root, &["switch", "-f", "main"], &[]),
        "switch -f main",
    );
    fs::write(
        root.join(".arks/policy.toml"),
        "[kinetic]\ndraft_in_main_checkout = \"warn\"\n\n[trunk]\nattach_head = false\n",
    )
    .unwrap();
    assert_ok(
        &run_arks(&root, &["add", ".arks/policy.toml"], &[]),
        "add trunk policy",
    );
    assert_ok(
        &run_arks(
            &root,
            &["commit", "-m", "chore: trunk attach_head false"],
            &[],
        ),
        "commit trunk policy",
    );
    assert_ok(
        &run_arks(&root, &["draft", "-m", "wip2"], &[]),
        "draft wip2",
    );

    assert_ok(
        &run_arks(&root, &["lane", "create", "lc", "--from", "main"], &[]),
        "lane lc",
    );
    assert_ok(
        &run_arks(&root, &["lane", "create", "ld", "--from", "main"], &[]),
        "lane ld",
    );
    fs::create_dir_all(root.join("pkg-c")).unwrap();
    fs::create_dir_all(root.join("pkg-d")).unwrap();
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-c", "--lane", "lc", "--holder", "sc", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lc",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-d", "--lane", "ld", "--holder", "sd", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease ld",
    );
    fs::write(root.join("pkg-c/index.ts"), "export const c = 7862;\n").unwrap();
    fs::write(root.join("pkg-d/index.ts"), "export const d = 7862;\n").unwrap();
    let lc_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "lc", "-m", "feat(a): 7862", "--json"],
            &[],
        ),
        "commit lc",
    ))
    .unwrap();
    let lc_oid = lc_json["commit_oid"].as_str().unwrap().to_string();
    let ld_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "ld", "-m", "feat(b): 7862", "--json"],
            &[],
        ),
        "commit ld",
    ))
    .unwrap();
    let ld_oid = ld_json["commit_oid"].as_str().unwrap().to_string();

    let policy_no_attach: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &lc_oid,
                &ld_oid,
                "--onto",
                "main",
                "--linear",
                "--json",
            ],
            &[],
        ),
        "swarm integrate under attach_head=false",
    ))
    .unwrap();
    assert!(
        policy_no_attach["head_attached"].is_null(),
        "[trunk].attach_head=false must keep head_attached null: {policy_no_attach}"
    );
    assert!(
        !run_git(&root, &["symbolic-ref", "--short", "HEAD"])
            .status
            .success(),
        "[trunk].attach_head=false must keep HEAD detached"
    );

    assert_ok(&run_arks(&root, &["undo"], &[]), "undo attach_head=false");
    let override_attach: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &lc_oid,
                &ld_oid,
                "--onto",
                "main",
                "--linear",
                "--attach-head",
                "--json",
            ],
            &[],
        ),
        "swarm integrate --attach-head override",
    ))
    .unwrap();
    assert_eq!(
        override_attach["head_attached"], "main",
        "--attach-head must override [trunk].attach_head=false: {override_attach}"
    );
    let final_branch = assert_ok(
        &run_git(&root, &["symbolic-ref", "--short", "HEAD"]),
        "final symbolic-ref",
    );
    assert_eq!(final_branch.trim(), "main");
}

#[test]
fn issue_794_concurrent_four_lanes_commit_amend_and_repair() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    for n in 1..=4 {
        let dir = root.join(format!("p{n}"));
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join("v.txt"), "0\n").unwrap();
    }
    assert_ok(&run_arks(&root, &["add", "-A"], &[]), "add pkgs");
    assert_ok(
        &run_arks(&root, &["commit", "-q", "-m", "pkgs"], &[]),
        "commit pkgs",
    );
    assert_ok(
        &run_arks(&root, &["push", "-q", "origin", "main"], &[]),
        "push main",
    );

    for n in 1..=4 {
        let lane = format!("l{n}");
        let path = format!("p{n}");
        let holder = format!("s{n}");
        assert_ok(
            &run_arks(&root, &["lane", "create", &lane], &[]),
            "lane create",
        );
        assert_ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", &path, "--lane", &lane, "--holder", &holder,
                    "--ttl", "600",
                ],
                &[],
            ),
            "lease acquire",
        );
    }

    // 1. Concurrent new-commit burst across 4 lanes (6 iterations each = 24 commits).
    let mut handles = Vec::new();
    for n in 1..=4usize {
        let repo_root = root.clone();
        handles.push(std::thread::spawn(move || {
            let lane = format!("l{n}");
            for i in 1..=6usize {
                let msg = format!("feat(p{n}): {i}");
                fs::write(repo_root.join(format!("p{n}/v.txt")), format!("{i}\n")).unwrap();
                let out = run_arks(
                    &repo_root,
                    &["lane", "commit", &lane, "-m", &msg, "--json"],
                    &[("ARKS_ACTOR", &format!("session-{n}"))],
                );
                assert!(
                    out.status.success(),
                    "concurrent new commit failed (lane={lane}, iter={i}): stdout={} stderr={}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }));
    }
    for h in handles {
        h.join().unwrap();
    }

    // 2. Concurrent `--amend` burst across 4 lanes (6 iterations each = 24 amends).
    let mut amend_handles = Vec::new();
    for n in 1..=4usize {
        let repo_root = root.clone();
        amend_handles.push(std::thread::spawn(move || {
            let lane = format!("l{n}");
            for i in 7..=12usize {
                let msg = format!("feat(p{n}): amend {i}");
                fs::write(repo_root.join(format!("p{n}/v.txt")), format!("{i}\n")).unwrap();
                let out = run_arks(
                    &repo_root,
                    &["lane", "commit", &lane, "--amend", "-m", &msg, "--json"],
                    &[("ARKS_ACTOR", &format!("session-{n}"))],
                );
                assert!(
                    out.status.success(),
                    "concurrent amend failed (lane={lane}, iter={i}): stdout={} stderr={}",
                    String::from_utf8_lossy(&out.stdout),
                    String::from_utf8_lossy(&out.stderr)
                );
            }
        }));
    }
    for h in amend_handles {
        h.join().unwrap();
    }

    let status: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "--json"], &[]),
        "lane status after concurrent runs",
    ))
    .unwrap();
    assert!(
        status["conflicts"].as_array().unwrap().is_empty(),
        "unexpected lane conflicts: {status}"
    );
    for n in 1..=4 {
        assert_eq!(
            fs::read_to_string(root.join(format!("p{n}/v.txt"))).unwrap(),
            "12\n"
        );
    }

    // 3. `arks lane repair --json` runs cleanly.
    let rep: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "repair", "--json"], &[]),
        "lane repair json",
    ))
    .unwrap();
    assert_eq!(rep["repaired_lanes"].as_array().unwrap().len(), 4);
}

fn write_hook_script(hooks_dir: &Path, name: &str, body: &str) {
    fs::create_dir_all(hooks_dir).unwrap();
    let path = hooks_dir.join(name);
    fs::write(&path, body).unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
    }
}

fn install_recording_hooks(hooks_dir: &Path) {
    write_hook_script(
        hooks_dir,
        "pre-commit",
        "#!/bin/sh\nset -e\ntest -n \"$GIT_INDEX_FILE\"\ntest -f \"$GIT_INDEX_FILE\"\nprintf 'pre-commit|%s|%s|%s\\n' \"$ARKS_LANE\" \"$ARKS_LANE_PATHS\" \"$ARKS_SWARM_ONTO\" >> \"${GIT_DIR:-.git}/hook-log.txt\"\n",
    );
    write_hook_script(
        hooks_dir,
        "prepare-commit-msg",
        "#!/bin/sh\nset -e\nprintf 'prepare-commit-msg|%s|%s|%s|%s\\n' \"$2\" \"$3\" \"$ARKS_LANE\" \"$ARKS_SWARM_ONTO\" >> \"${GIT_DIR:-.git}/hook-log.txt\"\norig=$(cat \"$1\")\nprintf '[prep] %s\\n' \"$orig\" > \"$1\"\n",
    );
    write_hook_script(
        hooks_dir,
        "commit-msg",
        "#!/bin/sh\nset -e\nprintf 'commit-msg|%s|%s\\n' \"$ARKS_LANE\" \"$ARKS_SWARM_ONTO\" >> \"${GIT_DIR:-.git}/hook-log.txt\"\nprintf '\\nReviewed-by: hook\\n' >> \"$1\"\n",
    );
    write_hook_script(
        hooks_dir,
        "post-commit",
        "#!/bin/sh\nset -e\nprintf 'post-commit|%s|%s|%s\\n' \"$ARKS_LANE\" \"$ARKS_LANE_PATHS\" \"$ARKS_SWARM_ONTO\" >> \"${GIT_DIR:-.git}/hook-log.txt\"\n",
    );
}

#[test]
fn issue_795_lane_commit_runs_hooks_and_policy_blocks_bypass() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);
    let hooks_dir = root.join(".husky/_");
    install_recording_hooks(&hooks_dir);
    assert_ok(
        &run_arks(&root, &["config", "core.hooksPath", ".husky/_"], &[]),
        "set core.hooksPath",
    );

    assert_ok(
        &run_arks(&root, &["lane", "create", "l1"], &[]),
        "lane create",
    );
    fs::write(root.join("a.txt"), "hello hooks\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "a.txt", "--lane", "l1"], &[]),
        "lane assign",
    );

    // 1. All 4 hooks execute with env + temp index and commit-msg edit persists.
    let commit_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "l1", "-m", "feat: hook test", "--json"],
            &[],
        ),
        "lane commit with hooks",
    ))
    .unwrap();
    let c1 = commit_out["commit_oid"].as_str().unwrap().to_string();
    let log_txt = fs::read_to_string(root.join(".git/hook-log.txt")).unwrap();
    assert!(
        log_txt.contains("pre-commit|l1|a.txt|"),
        "missing pre-commit: {log_txt}"
    );
    assert!(
        log_txt.contains("prepare-commit-msg|message||l1|"),
        "missing prepare-commit-msg: {log_txt}"
    );
    assert!(
        log_txt.contains("commit-msg|l1|"),
        "missing commit-msg: {log_txt}"
    );
    assert!(
        log_txt.contains("post-commit|l1|a.txt|"),
        "missing post-commit: {log_txt}"
    );
    let body = assert_ok(
        &run_git(&root, &["log", "-1", "--format=%B", &c1]),
        "show commit body",
    );
    assert!(
        body.contains("[prep] feat: hook test"),
        "prepare-commit-msg edit lost: {body}"
    );
    assert!(
        body.contains("Reviewed-by: hook"),
        "commit-msg edit lost: {body}"
    );

    // 2. `--amend` with edited file runs hooks with `commit` + old sha in prepare-commit-msg.
    fs::write(root.join(".git/hook-log.txt"), "").unwrap();
    fs::write(root.join("a.txt"), "hello hooks 2\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "a.txt", "--lane", "l1"], &[]),
        "lane assign amend",
    );
    let amend_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "l1",
                "--amend",
                "-m",
                "feat: amended",
                "--json",
            ],
            &[],
        ),
        "lane amend with hooks",
    ))
    .unwrap();
    let c2 = amend_out["commit_oid"].as_str().unwrap().to_string();
    let amend_log = fs::read_to_string(root.join(".git/hook-log.txt")).unwrap();
    assert!(
        amend_log.contains(&format!("prepare-commit-msg|commit|{c1}|l1|")),
        "missing amend prepare-commit-msg: {amend_log}"
    );
    assert!(
        amend_log.contains("post-commit|l1|a.txt|"),
        "missing amend post-commit: {amend_log}"
    );

    // 3. Message-only `--amend` also runs hooks.
    fs::write(root.join(".git/hook-log.txt"), "").unwrap();
    assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "l1",
                "--amend",
                "-m",
                "feat: reworded",
                "--json",
            ],
            &[],
        ),
        "lane amend message-only with hooks",
    );
    let reword_log = fs::read_to_string(root.join(".git/hook-log.txt")).unwrap();
    assert!(
        reword_log.contains(&format!("prepare-commit-msg|commit|{c2}|l1|")),
        "missing reword prepare-commit-msg: {reword_log}"
    );

    // 4. Failing pre-commit aborts without moving lane ref.
    let head_before = assert_ok(
        &run_git(&root, &["rev-parse", "refs/arks/lanes/l1"]),
        "lane ref before pre-commit fail",
    );
    fs::write(root.join("a.txt"), "blocked\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "a.txt", "--lane", "l1"], &[]),
        "lane assign pre-commit fail",
    );
    write_hook_script(
        &hooks_dir,
        "pre-commit",
        "#!/bin/sh\necho blocked pre-commit >&2\nexit 1\n",
    );
    let fail_pre = run_arks(&root, &["lane", "commit", "l1", "-m", "should fail"], &[]);
    assert!(!fail_pre.status.success(), "expected pre-commit failure");
    assert!(
        String::from_utf8_lossy(&fail_pre.stderr).contains("blocked pre-commit"),
        "expected hook stderr, got: {}",
        String::from_utf8_lossy(&fail_pre.stderr)
    );
    let head_after = assert_ok(
        &run_git(&root, &["rev-parse", "refs/arks/lanes/l1"]),
        "lane ref after pre-commit fail",
    );
    assert_eq!(head_before.trim(), head_after.trim());

    // 5. Failing commit-msg aborts without moving lane ref.
    install_recording_hooks(&hooks_dir);
    write_hook_script(
        &hooks_dir,
        "commit-msg",
        "#!/bin/sh\necho bad msg >&2\nexit 1\n",
    );
    let fail_msg = run_arks(&root, &["lane", "commit", "l1", "-m", "bad msg"], &[]);
    assert!(!fail_msg.status.success(), "expected commit-msg failure");
    assert!(
        String::from_utf8_lossy(&fail_msg.stderr).contains("bad msg"),
        "expected commit-msg stderr, got: {}",
        String::from_utf8_lossy(&fail_msg.stderr)
    );
    let head_after_msg = assert_ok(
        &run_git(&root, &["rev-parse", "refs/arks/lanes/l1"]),
        "lane ref after commit-msg fail",
    );
    assert_eq!(head_before.trim(), head_after_msg.trim());

    // 6. `--no-verify` and `-n` bypass failing hooks when no policy forbids it.
    assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "l1", "-m", "bypass long", "--no-verify"],
            &[],
        ),
        "lane commit --no-verify",
    );
    fs::write(root.join("a.txt"), "bypass short\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "a.txt", "--lane", "l1"], &[]),
        "lane assign bypass short",
    );
    assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "l1", "-m", "bypass short", "-n"],
            &[],
        ),
        "lane commit -n",
    );

    // 7. `[trunk] require_hooks = true` forbids `--no-verify`, `-n`, and `arks.hooks=off`.
    fs::create_dir_all(root.join(".arks")).unwrap();
    fs::write(
        root.join(".arks/policy.toml"),
        "[trunk]\nrequire_hooks = true\n",
    )
    .unwrap();
    fs::write(root.join("a.txt"), "policy blocked\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "a.txt", "--lane", "l1"], &[]),
        "lane assign policy",
    );
    let blocked_long = run_arks(
        &root,
        &["lane", "commit", "l1", "-m", "policy", "--no-verify"],
        &[],
    );
    assert!(
        !blocked_long.status.success(),
        "--no-verify must fail under require_hooks"
    );
    let blocked_short = run_arks(&root, &["lane", "commit", "l1", "-m", "policy", "-n"], &[]);
    assert!(
        !blocked_short.status.success(),
        "-n must fail under require_hooks"
    );
    let blocked_cfg = run_arks(
        &root,
        &[
            "-c",
            "arks.hooks=off",
            "lane",
            "commit",
            "l1",
            "-m",
            "policy",
        ],
        &[],
    );
    assert!(
        !blocked_cfg.status.success(),
        "arks.hooks=off must fail under require_hooks"
    );

    // 8. `[worktree] forbid_no_verify = true` also forbids `--no-verify`.
    fs::write(
        root.join(".arks/policy.toml"),
        "[worktree]\nforbid_no_verify = true\n",
    )
    .unwrap();
    let blocked_wt = run_arks(
        &root,
        &["lane", "commit", "l1", "-m", "policy", "--no-verify"],
        &[],
    );
    assert!(
        !blocked_wt.status.success(),
        "--no-verify must fail under forbid_no_verify"
    );
}

#[test]
fn issue_795_swarm_integrate_runs_hooks_and_policy_blocks_bypass() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);
    let hooks_dir = root.join(".husky/_");
    install_recording_hooks(&hooks_dir);
    assert_ok(
        &run_arks(&root, &["config", "core.hooksPath", ".husky/_"], &[]),
        "set core.hooksPath",
    );

    assert_ok(&run_arks(&root, &["lane", "create", "sa"], &[]), "lane sa");
    fs::write(root.join("sa.txt"), "sa\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "sa.txt", "--lane", "sa"], &[]),
        "assign sa",
    );
    let sa_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "sa",
                "-m",
                "feat: sa",
                "--no-verify",
                "--json",
            ],
            &[],
        ),
        "commit sa",
    ))
    .unwrap();
    let sa_oid = sa_out["commit_oid"].as_str().unwrap().to_string();

    assert_ok(&run_arks(&root, &["lane", "create", "sb"], &[]), "lane sb");
    fs::write(root.join("sb.txt"), "sb\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "assign", "sb.txt", "--lane", "sb"], &[]),
        "assign sb",
    );
    let sb_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "sb",
                "-m",
                "feat: sb",
                "--no-verify",
                "--json",
            ],
            &[],
        ),
        "commit sb",
    ))
    .unwrap();
    let sb_oid = sb_out["commit_oid"].as_str().unwrap().to_string();

    // 1. Failing commit-msg blocks swarm integrate without moving main.
    let main_before = assert_ok(&run_git(&root, &["rev-parse", "main"]), "main before fail");
    write_hook_script(
        &hooks_dir,
        "commit-msg",
        "#!/bin/sh\necho bad swarm msg >&2\nexit 1\n",
    );
    let fail_sw = run_arks(
        &root,
        &[
            "swarm",
            "integrate",
            &sa_oid,
            &sb_oid,
            "--onto",
            "main",
            "-m",
            "swarm: blocked",
        ],
        &[],
    );
    assert!(
        !fail_sw.status.success(),
        "commit-msg failure must abort swarm integrate"
    );
    assert!(
        String::from_utf8_lossy(&fail_sw.stderr).contains("bad swarm msg"),
        "expected swarm hook stderr, got: {}",
        String::from_utf8_lossy(&fail_sw.stderr)
    );
    let main_after_fail = assert_ok(&run_git(&root, &["rev-parse", "main"]), "main after fail");
    assert_eq!(main_before.trim(), main_after_fail.trim());

    // 2. Squash mode runs all 4 hooks and persists commit-msg edits.
    install_recording_hooks(&hooks_dir);
    fs::write(root.join(".git/hook-log.txt"), "").unwrap();
    let sw_sq: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &sa_oid,
                &sb_oid,
                "--onto",
                "main",
                "-m",
                "swarm: squash",
                "--json",
            ],
            &[],
        ),
        "swarm integrate squash with hooks",
    ))
    .unwrap();
    let sw_head = sw_sq["integrated_commit_oid"].as_str().unwrap();
    let sq_log = fs::read_to_string(root.join(".git/hook-log.txt")).unwrap();
    assert!(
        sq_log.contains("pre-commit|||main"),
        "missing squash pre-commit: {sq_log}"
    );
    assert!(
        sq_log.contains("prepare-commit-msg|message|||main"),
        "missing squash prepare-commit-msg: {sq_log}"
    );
    assert!(
        sq_log.contains("commit-msg||main"),
        "missing squash commit-msg: {sq_log}"
    );
    assert!(
        sq_log.contains("post-commit|||main"),
        "missing squash post-commit: {sq_log}"
    );
    let sq_body = assert_ok(
        &run_git(&root, &["log", "-1", "--format=%B", sw_head]),
        "squash body",
    );
    assert!(
        sq_body.contains("[prep] swarm: squash"),
        "missing prep edit: {sq_body}"
    );
    assert!(
        sq_body.contains("Reviewed-by: hook"),
        "missing commit-msg edit: {sq_body}"
    );

    // 3. Linear mode runs hooks and policy blocks `--no-verify`.
    assert_ok(&run_arks(&root, &["undo"], &[]), "undo squash integrate");
    fs::write(root.join(".git/hook-log.txt"), "").unwrap();
    assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &sa_oid,
                &sb_oid,
                "--onto",
                "main",
                "--linear",
                "--json",
            ],
            &[],
        ),
        "swarm integrate linear with hooks",
    );
    let lin_log = fs::read_to_string(root.join(".git/hook-log.txt")).unwrap();
    assert!(
        lin_log.contains("pre-commit|||main"),
        "missing linear pre-commit: {lin_log}"
    );
    assert!(
        lin_log.contains("commit-msg||main"),
        "missing linear commit-msg: {lin_log}"
    );
    assert!(
        lin_log.contains("post-commit|||main"),
        "missing linear post-commit: {lin_log}"
    );

    assert_ok(&run_arks(&root, &["undo"], &[]), "undo linear integrate");
    fs::create_dir_all(root.join(".arks")).unwrap();
    fs::write(
        root.join(".arks/policy.toml"),
        "[trunk]\nrequire_hooks = true\n",
    )
    .unwrap();
    let blocked = run_arks(
        &root,
        &[
            "swarm",
            "integrate",
            &sa_oid,
            &sb_oid,
            "--onto",
            "main",
            "--no-verify",
        ],
        &[],
    );
    assert!(
        !blocked.status.success(),
        "swarm integrate --no-verify must fail under require_hooks"
    );
}

#[test]
fn issue_797_submodule_gitlink_lane_status_assign_lease_commit_and_conflict() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    // Build a bare upstream repo for submodule `apps/brand`.
    let sub_bare = tmp.path().join("brand.git");
    assert_ok(
        &run_git(tmp.path(), &["init", "--bare", sub_bare.to_str().unwrap()]),
        "init bare sub",
    );
    assert_ok(
        &run_git(&sub_bare, &["symbolic-ref", "HEAD", "refs/heads/main"]),
        "point bare HEAD to main",
    );
    let sub_work = tmp.path().join("brand-seed");
    assert_ok(
        &run_git(
            tmp.path(),
            &[
                "clone",
                "-q",
                sub_bare.to_str().unwrap(),
                sub_work.to_str().unwrap(),
            ],
        ),
        "clone bare sub",
    );
    assert_ok(
        &run_git(&sub_work, &["checkout", "-b", "main"]),
        "sub main branch",
    );
    fs::write(sub_work.join("brand.txt"), "v1\n").unwrap();
    assert_ok(&run_git(&sub_work, &["add", "brand.txt"]), "add sub file");
    assert_ok(
        &run_git(&sub_work, &["commit", "-q", "-m", "brand v1"]),
        "commit sub v1",
    );
    assert_ok(
        &run_git(&sub_work, &["push", "-q", "origin", "main"]),
        "push sub v1",
    );
    let sub_oid_1 = assert_ok(&run_git(&sub_work, &["rev-parse", "HEAD"]), "sub oid 1")
        .trim()
        .to_string();

    assert_ok(
        &run_git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub_bare.to_str().unwrap(),
                "apps/brand",
            ],
        ),
        "submodule add",
    );
    assert_ok(
        &run_arks(&root, &["add", ".gitmodules"], &[]),
        "add .gitmodules",
    );
    assert_ok(
        &run_arks(
            &root,
            &["commit", "-q", "-m", "chore: add brand submodule"],
            &[],
        ),
        "commit submodule",
    );
    assert_ok(
        &run_arks(&root, &["push", "-q", "origin", "main"], &[]),
        "push root",
    );

    // Advance submodule commit inside working checkout `apps/brand`.
    let sub_in_root = root.join("apps/brand");
    fs::write(sub_in_root.join("brand.txt"), "v2\n").unwrap();
    assert_ok(
        &run_git(&sub_in_root, &["add", "brand.txt"]),
        "stage sub v2",
    );
    assert_ok(
        &run_git(&sub_in_root, &["commit", "-q", "-m", "brand v2"]),
        "commit sub v2",
    );
    let sub_oid_2 = assert_ok(&run_git(&sub_in_root, &["rev-parse", "HEAD"]), "sub oid 2")
        .trim()
        .to_string();

    // Create lane `lp`, verify `lane status` renders `(submodule <old7> -> <new7>)`.
    assert_ok(
        &run_arks(&root, &["lane", "create", "lp"], &[]),
        "create lane lp",
    );
    let st_unassigned = assert_ok(
        &run_arks(&root, &["lane", "status"], &[]),
        "lane status before lease",
    );
    let expected_tag = format!(
        "apps/brand (submodule {} -> {})",
        &sub_oid_1[..7],
        &sub_oid_2[..7]
    );
    assert!(
        st_unassigned.contains(&expected_tag),
        "expected `{expected_tag}` in lane status:\n{st_unassigned}"
    );

    // Lease on `apps/brand` auto-attributes the bumped gitlink to `lp`.
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease",
                "acquire",
                "--path",
                "apps/brand",
                "--lane",
                "lp",
                "--holder",
                "p",
                "--ttl",
                "600",
            ],
            &[],
        ),
        "lease acquire apps/brand",
    );
    let st_leased: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "--json"], &[]),
        "lane status json after lease",
    ))
    .unwrap();
    assert_eq!(
        st_leased["lanes"][0]["lane"]["owned_files"],
        serde_json::json!(["apps/brand"])
    );

    let c_lp: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "lp", "-m", "chore(pins): brand", "--json"],
            &[],
        ),
        "lane commit lp",
    ))
    .unwrap();
    let lp_head = c_lp["commit_oid"].as_str().unwrap().to_string();
    let ls_lp = assert_ok(
        &run_git(&root, &["ls-tree", &lp_head, "apps/brand"]),
        "ls-tree lp commit",
    );
    assert!(
        ls_lp.contains(&format!("160000 commit {sub_oid_2}")),
        "expected 160000 gitlink `{sub_oid_2}` on lane commit, got: {ls_lp}"
    );

    // Create competing lane `lq` from `main` (before `lp` unapplied/integrated), bump to `v3`,
    // and verify `swarm integrate <lp_head> <lq_head> --onto main` raises a conflict!
    assert_ok(
        &run_arks(&root, &["lane", "unapply", "lp"], &[]),
        "unapply lp",
    );
    assert_ok(
        &run_arks(
            &root,
            &["lease", "release", "--path", "apps/brand", "--holder", "p"],
            &[],
        ),
        "release lp lease before competing lq",
    );
    assert_ok(
        &run_arks(&root, &["lane", "create", "lq", "--from", "main"], &[]),
        "create lane lq",
    );
    let sub_oid_3 = {
        fs::write(sub_in_root.join("brand.txt"), "v3\n").unwrap();
        assert_ok(
            &run_git(&sub_in_root, &["add", "brand.txt"]),
            "stage sub v3",
        );
        assert_ok(
            &run_git(&sub_in_root, &["commit", "-q", "-m", "brand v3"]),
            "commit sub v3",
        );
        assert_ok(&run_git(&sub_in_root, &["rev-parse", "HEAD"]), "sub oid 3")
            .trim()
            .to_string()
    };
    assert_ok(
        &run_arks(
            &root,
            &["lane", "assign", "apps/brand", "--lane", "lq"],
            &[],
        ),
        "assign apps/brand to lq",
    );
    let c_lq: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "lq",
                "-m",
                "chore(pins): brand v3",
                "--json",
            ],
            &[],
        ),
        "lane commit lq",
    ))
    .unwrap();
    let lq_head = c_lq["commit_oid"].as_str().unwrap().to_string();
    assert_ne!(sub_oid_2, sub_oid_3);

    let main_before = assert_ok(&run_git(&root, &["rev-parse", "main"]), "main before swarm");
    let conflict_out = run_arks(
        &root,
        &[
            "swarm",
            "integrate",
            &lp_head,
            &lq_head,
            "--onto",
            "main",
            "--json",
        ],
        &[],
    );
    assert_eq!(
        conflict_out.status.code(),
        Some(3),
        "swarm integrate conflict without --allow-conflicts must exit 3: stderr={}",
        String::from_utf8_lossy(&conflict_out.stderr)
    );
    let conflict_sw: serde_json::Value =
        serde_json::from_slice(&conflict_out.stdout).expect("conflict swarm json");
    assert_eq!(conflict_sw["ok"], serde_json::json!(false));
    assert_eq!(conflict_sw["landed"], serde_json::json!(false));
    assert!(conflict_sw.get("integrated_commit_oid").is_none());
    assert!(
        conflict_sw["conflicted_commit_oid"]
            .as_str()
            .is_some_and(|s| !s.is_empty()),
        "expected non-empty conflicted_commit_oid: {conflict_sw}"
    );
    assert!(conflict_sw["updated_ref"].is_null());
    assert_eq!(conflict_sw["has_conflicts"], serde_json::json!(true));
    assert!(
        conflict_sw["delegation_tickets"]
            .as_array()
            .unwrap()
            .iter()
            .any(|t| t["path"] == "apps/brand"),
        "expected conflict ticket on apps/brand: {conflict_sw}"
    );
    let main_after_conflict = assert_ok(
        &run_git(&root, &["rev-parse", "main"]),
        "main unchanged on conflict",
    );
    assert_eq!(main_before.trim(), main_after_conflict.trim());

    // Undo conflicting wave, cleanly integrate `lp_head` onto `main`, and verify 160000 pin arrives.
    assert_ok(&run_arks(&root, &["undo"], &[]), "undo conflicting swarm");
    assert_ok(
        &run_arks(
            &root,
            &["swarm", "integrate", &lp_head, "--onto", "main", "--json"],
            &[],
        ),
        "swarm integrate clean lp",
    );
    let ls_main = assert_ok(
        &run_git(&root, &["ls-tree", "main", "apps/brand"]),
        "ls-tree main after swarm",
    );
    assert!(
        ls_main.contains(&format!("160000 commit {sub_oid_2}")),
        "expected 160000 gitlink `{sub_oid_2}` on main, got: {ls_main}"
    );
}

#[test]
fn issue_797_ws_spawn_recurse_submodules_and_policy_share() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    // Initialize a bare submodule remote + commit and register it at `apps/brand`.
    let sub_bare = tmp.path().join("brand.git");
    assert_ok(
        &run_git(tmp.path(), &["init", "--bare", sub_bare.to_str().unwrap()]),
        "init bare sub",
    );
    assert_ok(
        &run_git(&sub_bare, &["symbolic-ref", "HEAD", "refs/heads/main"]),
        "point bare HEAD to main",
    );
    let sub_work = tmp.path().join("brand-seed");
    assert_ok(
        &run_git(
            tmp.path(),
            &[
                "clone",
                "-q",
                sub_bare.to_str().unwrap(),
                sub_work.to_str().unwrap(),
            ],
        ),
        "clone bare sub",
    );
    assert_ok(&run_git(&sub_work, &["checkout", "-b", "main"]), "sub main");
    fs::write(sub_work.join("brand.txt"), "brand-payload\n").unwrap();
    assert_ok(&run_git(&sub_work, &["add", "brand.txt"]), "add brand.txt");
    assert_ok(
        &run_git(&sub_work, &["commit", "-q", "-m", "init brand"]),
        "commit brand",
    );
    assert_ok(
        &run_git(&sub_work, &["push", "-q", "origin", "main"]),
        "push brand",
    );
    let brand_oid = assert_ok(&run_git(&sub_work, &["rev-parse", "HEAD"]), "brand oid")
        .trim()
        .to_string();

    assert_ok(
        &run_git(
            &root,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "-q",
                sub_bare.to_str().unwrap(),
                "apps/brand",
            ],
        ),
        "submodule add",
    );
    // Also register an uninitialized gitlink at `apps/uninit`.
    assert_ok(
        &run_git(
            &root,
            &[
                "update-index",
                "--add",
                "--cacheinfo",
                &format!("160000,{brand_oid},apps/uninit"),
            ],
        ),
        "add uninit gitlink",
    );
    fs::create_dir_all(root.join("apps/uninit")).unwrap();
    let mut gm = fs::read_to_string(root.join(".gitmodules")).unwrap();
    gm.push_str("\n[submodule \"apps/uninit\"]\n\tpath = apps/uninit\n\turl = https://example.com/uninit.git\n");
    fs::write(root.join(".gitmodules"), gm).unwrap();
    assert_ok(
        &run_arks(&root, &["add", ".gitmodules"], &[]),
        "stage .gitmodules",
    );
    assert_ok(
        &run_arks(
            &root,
            &["commit", "-q", "-m", "submodules: brand + uninit"],
            &[],
        ),
        "commit submodules",
    );

    // 1. `--cow --submodules=share` populates `apps/brand` via alternates and skips `apps/uninit`.
    let share_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "ws",
                "spawn",
                "ws-share",
                "--cow",
                "--submodules=share",
                "--json",
            ],
            &[],
        ),
        "ws spawn --cow --submodules=share",
    ))
    .unwrap();
    assert_eq!(share_out["submodules_mode"], "share");
    assert_eq!(
        share_out["submodules_populated"],
        serde_json::json!(["apps/brand"])
    );
    assert_eq!(
        share_out["submodules_skipped"],
        serde_json::json!(["apps/uninit"])
    );
    let share_root = std::path::PathBuf::from(share_out["root_path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(share_root.join("apps/brand/brand.txt")).unwrap(),
        "brand-payload\n"
    );
    let alt_path =
        root.join(".git/worktrees/arks-ws-share/modules/apps/brand/objects/info/alternates");
    assert!(
        alt_path.is_file(),
        "expected alternates at {}",
        alt_path.display()
    );
    let sub_st = assert_ok(
        &run_git(&share_root, &["submodule", "status"]),
        "git submodule status in ws-share",
    );
    assert!(
        sub_st.contains(&format!(" {brand_oid} apps/brand")),
        "expected clean populated submodule in git submodule status:\n{sub_st}"
    );
    assert!(
        sub_st.contains(&format!("-{brand_oid} apps/uninit")),
        "expected uninitialized skip in git submodule status:\n{sub_st}"
    );

    // 2. `--physical --recurse-submodules` populates independent copy.
    let phys_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "ws",
                "spawn",
                "ws-phys",
                "--physical",
                "--recurse-submodules",
                "--json",
            ],
            &[],
        ),
        "ws spawn --physical --recurse-submodules",
    ))
    .unwrap();
    assert_eq!(phys_out["submodules_mode"], "init");
    assert_eq!(
        phys_out["submodules_populated"],
        serde_json::json!(["apps/brand"])
    );
    let phys_root = std::path::PathBuf::from(phys_out["root_path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(phys_root.join("apps/brand/brand.txt")).unwrap(),
        "brand-payload\n"
    );

    // 3. `.arks/policy.toml` `[workspace] submodules = "share"` applies automatically.
    fs::create_dir_all(root.join(".arks")).unwrap();
    fs::write(
        root.join(".arks/policy.toml"),
        "[workspace]\nsubmodules = \"share\"\n",
    )
    .unwrap();
    let pol_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["ws", "spawn", "ws-pol", "--cow", "--json"], &[]),
        "ws spawn with policy submodules=share",
    ))
    .unwrap();
    assert_eq!(pol_out["submodules_mode"], "share");
    let pol_root = std::path::PathBuf::from(pol_out["root_path"].as_str().unwrap());
    assert_eq!(
        fs::read_to_string(pol_root.join("apps/brand/brand.txt")).unwrap(),
        "brand-payload\n"
    );
}

#[test]
fn issue_798_ignored_node_modules_fast_initial_sl_revset_and_cow_share_cache() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    fs::write(root.join(".gitignore"), "node_modules/\n*.tmp\n").unwrap();
    fs::create_dir_all(root.join("src")).unwrap();
    fs::write(root.join("src/a.rs"), "pub fn a() -> i32 { 1 }\n").unwrap();
    fs::write(root.join("src/b.rs"), "pub fn b() -> i32 { 2 }\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "."], &[]), "add initial");
    assert_ok(
        &run_arks(&root, &["commit", "-m", "feat: initial"], &[]),
        "commit initial",
    );

    fs::write(root.join("src/a.rs"), "pub fn a() -> i32 { 2 }\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "src/a.rs"], &[]), "add a.rs");
    assert_ok(
        &run_arks(&root, &["commit", "-m", "feat: update a"], &[]),
        "commit update a",
    );

    // Populate heavy gitignored node_modules tree that should be pruned on scan and shared in ws spawn.
    fs::create_dir_all(root.join("node_modules/pkg-a/dist")).unwrap();
    fs::create_dir_all(root.join("node_modules/pkg-b/lib")).unwrap();
    fs::write(
        root.join("node_modules/pkg-a/dist/index.js"),
        "module.exports = 1;\n",
    )
    .unwrap();
    fs::write(
        root.join("node_modules/pkg-b/lib/util.js"),
        "module.exports = 2;\n",
    )
    .unwrap();

    assert_ok(
        &run_arks(&root, &["kinetic", "enable"], &[]),
        "kinetic enable",
    );

    // Initial `arks sl` builds K-DAG without eager Bloom diffs and keeps revset `file(...)` exact.
    assert_ok(&run_arks(&root, &["sl"], &[]), "initial arks sl");
    let file_a_revset = assert_ok(
        &run_arks(&root, &["revset", "file(src/a.rs)"], &[]),
        "revset file(src/a.rs)",
    );
    let line_count = file_a_revset
        .lines()
        .filter(|l| !l.trim().is_empty())
        .count();
    assert_eq!(
        line_count, 2,
        "expected 2 commits touching src/a.rs: {file_a_revset}"
    );

    // `arks lane status` prunes gitignored node_modules and trusts clean .git/index entries.
    let status_clean: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "--json"], &[]),
        "lane status clean",
    ))
    .unwrap();
    let unassigned_files = status_clean["unassigned_files"].as_array().unwrap();
    let unassigned_hunks = status_clean["unassigned_hunks"].as_array().unwrap();
    assert!(
        unassigned_files.is_empty() && unassigned_hunks.is_empty(),
        "expected zero unassigned changes with ignored node_modules: files={unassigned_files:?} hunks={unassigned_hunks:?}"
    );

    // Dirtying one tracked file shows only that file's hunk.
    fs::write(root.join("src/b.rs"), "pub fn b() -> i32 { 99 }\n").unwrap();
    let status_dirty: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "--json"], &[]),
        "lane status dirty",
    ))
    .unwrap();
    let dirty_hunk_paths: Vec<&str> = status_dirty["unassigned_hunks"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|v| v["path"].as_str())
        .collect();
    assert_eq!(dirty_hunk_paths, vec!["src/b.rs"]);

    // Restore clean b.rs and verify `arks ws spawn --cow --share-cache=node_modules` produces a clean Git worktree.
    fs::write(root.join("src/b.rs"), "pub fn b() -> i32 { 2 }\n").unwrap();
    let ws_out = run_arks(
        &root,
        &[
            "ws",
            "spawn",
            "ws-perf",
            "--cow",
            "--share-cache=node_modules",
            "--json",
        ],
        &[],
    );
    let ws_stderr = String::from_utf8_lossy(&ws_out.stderr).into_owned();
    if !ws_out.status.success()
        && cfg!(windows)
        && (ws_stderr.contains("1314") || ws_stderr.to_lowercase().contains("privilege"))
    {
        // Unprivileged Windows runners lack symlink creation privilege; verify non-symlink CoW spawn.
        let fallback_json: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &["ws", "spawn", "ws-perf-fb", "--cow", "--json"],
                &[],
            ),
            "ws spawn --cow fallback",
        ))
        .unwrap();
        let fb_root = std::path::PathBuf::from(fallback_json["root_path"].as_str().unwrap());
        let st = assert_ok(
            &run_git(&fb_root, &["status", "--porcelain"]),
            "oracle git status in ws-perf-fb",
        );
        assert!(
            st.trim().is_empty(),
            "expected clean spawned worktree: {st}"
        );
        return;
    }

    let ws_json: serde_json::Value =
        serde_json::from_str(&assert_ok(&ws_out, "ws spawn --cow --share-cache")).unwrap();
    let ws_root = std::path::PathBuf::from(ws_json["root_path"].as_str().unwrap());
    let oracle_status = assert_ok(
        &run_git(&ws_root, &["status", "--porcelain", "-uno"]),
        "oracle git status -uno in ws-perf",
    );
    assert!(
        oracle_status.trim().is_empty(),
        "expected clean linked worktree index in ws-perf: {oracle_status}"
    );
    assert!(
        ws_json["shared_cache_paths"]
            .as_array()
            .unwrap()
            .iter()
            .any(|p| p == "node_modules"),
        "expected shared_cache_paths to include node_modules: {ws_json}"
    );
    assert!(
        fs::symlink_metadata(ws_root.join("node_modules")).is_ok(),
        "shared node_modules symlink should exist in spawned workspace"
    );
}

#[test]
fn issue_801_linked_worktree_lanes_serial_isolation_and_cross_worktree_refusal() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);
    let d1 = tmp.path().join("d1");
    let d2 = tmp.path().join("d2");

    assert_ok(
        &run_arks(
            &root,
            &["worktree", "add", "-b", "d1", d1.to_str().unwrap(), "main"],
            &[],
        ),
        "worktree add d1",
    );
    assert_ok(
        &run_arks(
            &root,
            &["worktree", "add", "-b", "d2", d2.to_str().unwrap(), "main"],
            &[],
        ),
        "worktree add d2",
    );

    // 1. d1 creates w1, leases pkg-a, edits pkg-a/index.ts, commits x, then edits again & checks status.
    assert_ok(
        &run_arks(&d1, &["lane", "create", "w1"], &[]),
        "create w1 in d1",
    );
    assert_ok(
        &run_arks(
            &d1,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "w1", "--holder", "d1", "--ttl",
                "600",
            ],
            &[],
        ),
        "acquire lease w1 in d1",
    );
    fs::write(d1.join("pkg-a/index.ts"), "export const a = 101;\n").unwrap();
    assert_ok(
        &run_arks(&d1, &["lane", "commit", "w1", "-m", "x", "--json"], &[]),
        "d1 initial commit w1",
    );
    fs::write(d1.join("pkg-a/index.ts"), "export const a = 102;\n").unwrap();
    assert_ok(
        &run_arks(&d1, &["lane", "status", "w1"], &[]),
        "d1 lane status w1",
    );

    // 2. d2 edits pkg-b/index.ts, creates w2, leases pkg-b, and runs lane status w2.
    fs::write(d2.join("pkg-b/index.ts"), "export const b = 202;\n").unwrap();
    assert_ok(
        &run_arks(&d2, &["lane", "create", "w2"], &[]),
        "create w2 in d2",
    );
    assert_ok(
        &run_arks(
            &d2,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "w2", "--holder", "d2", "--ttl",
                "600",
            ],
            &[],
        ),
        "acquire lease w2 in d2",
    );
    assert_ok(
        &run_arks(&d2, &["lane", "status", "w2"], &[]),
        "d2 lane status w2",
    );

    // 3. Both d1 (--amend) and d2 must commit cleanly without cross-worktree hunk breakage.
    let amend_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &d1,
            &["lane", "commit", "w1", "--amend", "-m", "y", "--json"],
            &[],
        ),
        "d1 amend commit w1",
    ))
    .unwrap();
    let w1_oid = amend_out["commit_oid"].as_str().unwrap().to_string();

    let d2_out: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&d2, &["lane", "commit", "w2", "-m", "z", "--json"], &[]),
        "d2 commit w2",
    ))
    .unwrap();
    let w2_oid = d2_out["commit_oid"].as_str().unwrap().to_string();

    // Verify each lane commit holds its own worktree's changes.
    assert!(
        assert_ok(
            &run_arks(&root, &["show", &format!("{w1_oid}:pkg-a/index.ts")], &[]),
            "show w1 pkg-a"
        )
        .contains("102")
    );
    assert!(
        assert_ok(
            &run_arks(&root, &["show", &format!("{w2_oid}:pkg-b/index.ts")], &[]),
            "show w2 pkg-b"
        )
        .contains("202")
    );

    // 4. `arks lane status --all --json` from main checkout reports zero conflicts and labels worktrees.
    let all_status: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "--all", "--json"], &[]),
        "main lane status --all",
    ))
    .unwrap();
    assert_eq!(all_status["conflicts"], serde_json::json!([]));
    let lanes = all_status["lanes"].as_array().unwrap();
    let w1_entry = lanes
        .iter()
        .find(|e| e["lane"]["name"] == "w1")
        .expect("w1 in status");
    let w2_entry = lanes
        .iter()
        .find(|e| e["lane"]["name"] == "w2")
        .expect("w2 in status");
    assert_eq!(w1_entry["lane"]["worktree_id"], "wt:d1");
    assert_eq!(w2_entry["lane"]["worktree_id"], "wt:d2");

    let text_status = assert_ok(
        &run_arks(&root, &["lane", "status", "--all"], &[]),
        "main lane status --all text",
    );
    assert!(
        text_status.contains("worktree=wt:d1") && text_status.contains("worktree=wt:d2"),
        "expected owning worktrees in status --all output:\n{text_status}"
    );

    // 5. Attempting to commit w2 from d1 (or main) must fail with a clear cross-worktree error.
    for (label, dir) in [("d1", &d1), ("main", &root)] {
        let bad = run_arks(dir, &["lane", "commit", "w2", "-m", "bad", "--json"], &[]);
        assert!(
            !bad.status.success(),
            "committing w2 from {label} must fail"
        );
        // `--json` failures are reported once, as the stdout envelope (#898).
        let refusal = String::from_utf8_lossy(&bad.stdout);
        assert!(
            refusal.contains("applied in worktree") && refusal.contains("wt:d2"),
            "expected cross-worktree refusal message from {label}, got: {refusal}"
        );
        assert!(bad.stderr.is_empty());
    }
}

#[test]
fn issue_801_linked_worktree_lanes_parallel_commits() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);
    let d1 = tmp.path().join("d1");
    let d2 = tmp.path().join("d2");

    assert_ok(
        &run_arks(
            &root,
            &["worktree", "add", "-b", "d1", d1.to_str().unwrap(), "main"],
            &[],
        ),
        "worktree add d1",
    );
    assert_ok(
        &run_arks(
            &root,
            &["worktree", "add", "-b", "d2", d2.to_str().unwrap(), "main"],
            &[],
        ),
        "worktree add d2",
    );

    assert_ok(
        &run_arks(&d1, &["lane", "create", "w1"], &[]),
        "create w1 in d1",
    );
    assert_ok(
        &run_arks(
            &d1,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "w1", "--holder", "d1", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease pkg-a in d1",
    );

    assert_ok(
        &run_arks(&d2, &["lane", "create", "w2"], &[]),
        "create w2 in d2",
    );
    assert_ok(
        &run_arks(
            &d2,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "w2", "--holder", "d2", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease pkg-b in d2",
    );

    let d1_path = d1.clone();
    let d2_path = d2.clone();
    let h1 = std::thread::spawn(move || {
        for i in 2..=11 {
            fs::write(
                d1_path.join("pkg-a/index.ts"),
                format!("export const a = {i};\n"),
            )
            .unwrap();
            let msg = format!("w1 step {i}");
            assert_ok(
                &run_arks(
                    &d1_path,
                    &["lane", "commit", "w1", "-m", &msg, "--json"],
                    &[],
                ),
                &format!("parallel d1 commit {i}"),
            );
        }
    });
    let h2 = std::thread::spawn(move || {
        for i in 2..=11 {
            fs::write(
                d2_path.join("pkg-b/index.ts"),
                format!("export const b = {i};\n"),
            )
            .unwrap();
            let msg = format!("w2 step {i}");
            assert_ok(
                &run_arks(
                    &d2_path,
                    &["lane", "commit", "w2", "-m", &msg, "--json"],
                    &[],
                ),
                &format!("parallel d2 commit {i}"),
            );
        }
    });

    h1.join().expect("d1 worker panicked");
    h2.join().expect("d2 worker panicked");

    let w1_tip = assert_ok(
        &run_arks(&root, &["rev-parse", "--verify", "refs/arks/lanes/w1"], &[]),
        "verify refs/arks/lanes/w1",
    );
    let w2_tip = assert_ok(
        &run_arks(&root, &["rev-parse", "--verify", "refs/arks/lanes/w2"], &[]),
        "verify refs/arks/lanes/w2",
    );
    assert_ne!(w1_tip.trim(), w2_tip.trim());
    assert!(
        assert_ok(
            &run_arks(&root, &["show", "refs/arks/lanes/w1:pkg-a/index.ts"], &[],),
            "show w1 final content"
        )
        .contains("11")
    );
    assert!(
        assert_ok(
            &run_arks(&root, &["show", "refs/arks/lanes/w2:pkg-b/index.ts"], &[],),
            "show w2 final content"
        )
        .contains("11")
    );
}

#[test]
fn issue_805_require_lease_fences_expired_holder_and_supports_renew() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    fs::create_dir_all(root.join(".arks")).unwrap();
    fs::write(
        root.join(".arks/policy.toml"),
        "[kinetic]\nrequire_lease = true\n",
    )
    .unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(&root, &["lane", "create", "lb"], &[]),
        "create lb",
    );

    // 1. Holder `a` acquires `pkg-a` for `la` with TTL=5s, edits `pkg-a/index.ts`, verifies active ownership.
    let acq_out = assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "5", "--json",
            ],
            &[],
        ),
        "acquire la ttl=5",
    );
    let acq_json: serde_json::Value = serde_json::from_str(&acq_out).unwrap();
    let expires_at_ms = acq_json["expires_at_ms"].as_u64().expect("expires_at_ms");
    fs::write(root.join("pkg-a/index.ts"), "export const a = 1001;\n").unwrap();
    let active_status: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "la", "--json"], &[]),
        "lane status la while lease active",
    ))
    .unwrap();
    let owned_files = active_status["lanes"][0]["lane"]["owned_files"]
        .as_array()
        .map_or(0, Vec::len);
    let owned_hunks = active_status["lanes"][0]["lane"]["owned_hunks"]
        .as_array()
        .map_or(0, Vec::len);
    assert!(
        owned_files + owned_hunks > 0,
        "expected la to attribute pkg-a/index.ts before ttl=5 expiry: {active_status}"
    );

    // Wait dynamically past `expires_at_ms` without hardcoded wall-clock race.
    loop {
        let now_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64;
        if now_ms >= expires_at_ms + 250 {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(
            (expires_at_ms + 250 - now_ms).min(200),
        ));
    }

    let expired_status: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "la", "--json"], &[]),
        "lane status la after expiry",
    ))
    .unwrap();
    let la_warnings = expired_status["lanes"][0]["warnings"]
        .as_array()
        .expect("warnings array after expiry");
    assert!(
        la_warnings
            .iter()
            .any(|w| w.as_str().unwrap_or("").contains("without an active lease")),
        "expected expired lease warning in lane status: {expired_status}"
    );

    let expired_commit = run_arks(
        &root,
        &["lane", "commit", "la", "-m", "expired", "--json"],
        &[],
    );
    assert!(
        !expired_commit.status.success(),
        "lane commit must fail once lease expired under require_lease=true"
    );

    // 2. Holder `b` acquires `pkg-a` for `lb` (epoch 2). `la` is fenced out across status, commit, and renew.
    let acq_b: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "lb", "--holder", "b", "--ttl",
                "600", "--json",
            ],
            &[],
        ),
        "acquire lb ttl=600",
    ))
    .unwrap();
    assert_eq!(acq_b["journal_epoch"], 2);

    let stolen_status: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "la", "--json"], &[]),
        "lane status la when held by b",
    ))
    .unwrap();
    assert!(
        stolen_status["lanes"][0]["warnings"]
            .as_array()
            .unwrap()
            .iter()
            .any(|w| {
                let s = w.as_str().unwrap_or("");
                s.contains("lease for path:pkg-a is held by b (epoch 2")
            }),
        "expected epoch-2 fencing warning on lane status: {stolen_status}"
    );

    let stale_commit = run_arks(
        &root,
        &["lane", "commit", "la", "-m", "stale", "--json"],
        &[],
    );
    assert!(
        !stale_commit.status.success(),
        "fenced lane la must not commit"
    );
    // `--json` failures are reported once, as the stdout envelope (#898).
    let stale_err = String::from_utf8_lossy(&stale_commit.stdout);
    assert!(
        stale_err.contains("lease for path:pkg-a is held by b (epoch 2"),
        "expected fencing error on stale commit, got: {stale_err}"
    );

    let renew_a = run_arks(
        &root,
        &[
            "lease", "renew", "--path", "pkg-a", "--holder", "a", "--ttl", "600", "--json",
        ],
        &[],
    );
    assert!(
        !renew_a.status.success(),
        "expired holder a must not renew b's lease"
    );

    // 3. Valid holder `b` renews its lease preserving epoch 2 and extending expiry.
    let renew_b: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "renew", "--path", "pkg-a", "--holder", "b", "--lane", "lb", "--ttl",
                "900", "--json",
            ],
            &[],
        ),
        "renew b lease",
    ))
    .unwrap();
    assert_eq!(renew_b["journal_epoch"], 2);
    assert!(
        renew_b["expires_at_ms"].as_u64().unwrap() > acq_b["expires_at_ms"].as_u64().unwrap(),
        "renew must extend expires_at_ms: before={acq_b} after={renew_b}"
    );

    // 4. Release stale hunk ownership from fenced `la`, then `lb` takes ownership and commits cleanly.
    assert_ok(
        &run_arks(
            &root,
            &["lane", "unassign", "pkg-a/index.ts", "--lane", "la"],
            &[],
        ),
        "unassign stale pkg-a from fenced la",
    );
    assert_ok(
        &run_arks(
            &root,
            &["lane", "assign", "pkg-a/index.ts", "--lane", "lb"],
            &[],
        ),
        "assign pkg-a to lb",
    );
    let lb_commit: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "lb", "-m", "take", "--json"],
            &[],
        ),
        "commit lb",
    ))
    .unwrap();
    let lb_oid = lb_commit["commit_oid"].as_str().unwrap().to_string();

    // 5. `swarm integrate` also fences when another holder acquires `pkg-a` at epoch 3.
    assert_ok(
        &run_arks(
            &root,
            &["lease", "release", "--path", "pkg-a", "--holder", "b"],
            &[],
        ),
        "release lb lease",
    );
    let acq_a3: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600", "--json",
            ],
            &[],
        ),
        "re-acquire la epoch 3",
    ))
    .unwrap();
    assert_eq!(acq_a3["journal_epoch"], 3);

    let sw_fenced = run_arks(
        &root,
        &[
            "swarm",
            "integrate",
            &lb_oid,
            "--onto",
            "main",
            "--linear",
            "--json",
        ],
        &[],
    );
    assert!(
        !sw_fenced.status.success(),
        "swarm integrate must fail when another lane holds lease at epoch 3"
    );
    let sw_err = String::from_utf8_lossy(&sw_fenced.stdout);
    assert!(
        sw_err.contains("lease for path:pkg-a is held by a (epoch 3"),
        "expected epoch-3 fencing error on swarm integrate, got: {sw_err}"
    );
}

#[test]
fn issue_803_swarm_integrate_onto_non_checked_out_branch_preserves_head_and_worktree() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    let main_before = assert_ok(&run_git(&root, &["rev-parse", "main"]), "rev-parse main")
        .trim()
        .to_string();
    assert_ok(
        &run_git(&root, &["branch", "trunk", "main"]),
        "create trunk branch",
    );
    assert_eq!(
        assert_ok(&run_git(&root, &["symbolic-ref", "HEAD"]), "symref before").trim(),
        "refs/heads/main"
    );
    let head_reflog_before = assert_ok(
        &run_git(&root, &["reflog", "show", "-n", "10", "HEAD"]),
        "head reflog before",
    );

    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "acquire lease la",
    );
    fs::write(root.join("pkg-a/index.ts"), "export const a = 803;\n").unwrap();
    // Unrelated dirty worktree change that must NOT be clobbered when integrating onto `trunk`.
    fs::write(root.join("pkg-b/index.ts"), "export const b = 80399;\n").unwrap();

    let commit_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat: 803 lane a", "--json"],
            &[],
        ),
        "lane commit la",
    ))
    .unwrap();
    let lane_commit_oid = commit_json["commit_oid"].as_str().unwrap().to_string();

    // Integrate onto `trunk` (NOT checked out; HEAD is on `main`).
    let int_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &lane_commit_oid,
                "--onto",
                "trunk",
                "--linear",
                "--json",
            ],
            &[],
        ),
        "swarm integrate onto trunk",
    ))
    .unwrap();
    assert_eq!(int_json["ok"], true);
    assert_eq!(int_json["updated_ref"], "refs/heads/trunk");
    assert!(
        int_json["head_attached"].is_null(),
        "head_attached must be null when target is not checked out: {int_json}"
    );
    let trunk_after = assert_ok(&run_git(&root, &["rev-parse", "trunk"]), "rev-parse trunk")
        .trim()
        .to_string();
    assert_ne!(
        trunk_after, main_before,
        "trunk must advance to integrated commit"
    );
    let trunk_file = assert_ok(
        &run_git(&root, &["show", "trunk:pkg-a/index.ts"]),
        "show trunk pkg-a",
    );
    assert_eq!(trunk_file, "export const a = 803;\n");

    // Trunk reflog must record the update.
    let trunk_reflog = assert_ok(
        &run_git(&root, &["reflog", "show", "-n", "5", "refs/heads/trunk"]),
        "trunk reflog",
    );
    assert!(
        trunk_reflog.contains("arks swarm integrate: update trunk"),
        "expected trunk reflog entry, got: {trunk_reflog}"
    );

    // HEAD must stay attached to `refs/heads/main`, main unchanged, worktree dirty edits untouched,
    // and HEAD reflog unchanged (no silent detach!).
    assert_eq!(
        assert_ok(&run_git(&root, &["symbolic-ref", "HEAD"]), "symref after").trim(),
        "refs/heads/main"
    );
    let main_after = assert_ok(
        &run_git(&root, &["rev-parse", "main"]),
        "rev-parse main after",
    )
    .trim()
    .to_string();
    assert_eq!(main_after, main_before, "main must stay untouched");
    assert_eq!(
        fs::read_to_string(root.join("pkg-b/index.ts")).unwrap(),
        "export const b = 80399;\n",
        "unrelated worktree edit in pkg-b must not be clobbered"
    );
    let status_after = assert_ok(
        &run_git(&root, &["status", "--porcelain"]),
        "status porcelain after",
    );
    assert!(
        status_after.contains(" M pkg-b/index.ts"),
        "worktree status must preserve dirty pkg-b edit, got: {status_after}"
    );
    let head_reflog_after = assert_ok(
        &run_git(&root, &["reflog", "show", "-n", "10", "HEAD"]),
        "head reflog after",
    );
    assert_eq!(
        head_reflog_after, head_reflog_before,
        "HEAD reflog must not change when integrating onto a non-checked-out branch"
    );

    // Explicit `--attach-head` opts into attaching HEAD to `trunk`, materializing worktree,
    // and recording a HEAD reflog entry.
    fs::write(root.join("pkg-a/index.ts"), "export const a = 8032;\n").unwrap();
    let commit2_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat: 803 lane a 2", "--json"],
            &[],
        ),
        "lane commit la 2",
    ))
    .unwrap();
    let lane_commit2_oid = commit2_json["commit_oid"].as_str().unwrap().to_string();
    let attach_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &lane_commit2_oid,
                "--onto",
                "trunk",
                "--linear",
                "--attach-head",
                "--json",
            ],
            &[],
        ),
        "swarm integrate --attach-head onto trunk",
    ))
    .unwrap();
    assert_eq!(attach_json["head_attached"], "trunk");
    assert_eq!(
        assert_ok(
            &run_git(&root, &["symbolic-ref", "HEAD"]),
            "symref attached"
        )
        .trim(),
        "refs/heads/trunk"
    );
    assert_eq!(
        fs::read_to_string(root.join("pkg-a/index.ts")).unwrap(),
        "export const a = 8032;\n"
    );
    let head_reflog_attached = assert_ok(
        &run_git(&root, &["reflog", "show", "-n", "5", "HEAD"]),
        "head reflog attached",
    );
    assert!(
        head_reflog_attached.contains("attaching HEAD from main to trunk"),
        "expected HEAD reflog entry for --attach-head, got: {head_reflog_attached}"
    );
}

#[test]
fn issue_804_swarm_conflict_exit_code_3_and_unknown_lane_lease_rejection() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    // 1. Unknown `--lane` must be rejected by `arks lease acquire`.
    let unknown_lane = run_arks(
        &root,
        &[
            "lease", "acquire", "--path", "nope", "--lane", "ghost", "--holder", "x", "--ttl",
            "600", "--json",
        ],
        &[],
    );
    assert!(
        !unknown_lane.status.success(),
        "lease acquire with unknown lane must fail"
    );
    let err_payload: serde_json::Value = serde_json::from_slice(&unknown_lane.stderr)
        .or_else(|_| serde_json::from_slice(&unknown_lane.stdout))
        .expect("unknown lane json error");
    assert_eq!(err_payload["ok"], false);
    assert_eq!(err_payload["error"]["code"], "not_found");
    let lease_list: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lease", "list", "--intent-only", "--json"], &[]),
        "lease list after failed acquire",
    ))
    .unwrap();
    assert_eq!(
        lease_list.as_array().map(Vec::len).unwrap_or(99),
        0,
        "unknown lane rejection must not persist any lease: {lease_list}"
    );

    // 2. Help text documents exit code 3 and conflict resolution commands.
    let swarm_help = assert_ok(&run_arks(&root, &["swarm", "--help"], &[]), "swarm help");
    assert!(
        swarm_help.contains("3") && swarm_help.contains("arks conflict"),
        "expected exit code 3 and `arks conflict` guidance in swarm help: {swarm_help}"
    );

    // 3. Content conflict on `trunk` in `--linear` and `--squash` modes without `--allow-conflicts`
    //    must exit 3, emit `ok: false`, `landed: false`, `conflicted_commit_oid` (no `integrated_commit_oid`),
    //    leave `trunk` unchanged, and allow opt-in `--allow-conflicts` (exit 0, `ok: true`, `landed: true`).
    fs::write(
        root.join("shared.txt"),
        "line1\nline2\nline3\nline4\nbase\nline6\n",
    )
    .unwrap();
    assert_ok(&run_arks(&root, &["add", "shared.txt"], &[]), "add shared");
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: shared"], &[]),
        "commit shared",
    );

    assert_ok(
        &run_arks(&root, &["lane", "create", "lc"], &[]),
        "create lc",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease",
                "acquire",
                "--path",
                "shared.txt",
                "--lane",
                "lc",
                "--holder",
                "c",
                "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lc",
    );
    fs::write(
        root.join("shared.txt"),
        "line1\nline2\nline3\nline4\nlane\nline6\n",
    )
    .unwrap();
    let lc_commit: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "lc", "-m", "feat: lane", "--json"],
            &[],
        ),
        "lane commit lc",
    ))
    .unwrap();
    let lc_oid = lc_commit["commit_oid"].as_str().unwrap().to_string();

    // Advance `trunk` separately so integrating `lc_oid` conflicts on line 5.
    assert_ok(
        &run_arks(&root, &["checkout", "-b", "trunk", "main"], &[]),
        "checkout trunk",
    );
    fs::write(
        root.join("shared.txt"),
        "line1\nline2\nline3\nline4\ntrunk\nline6\n",
    )
    .unwrap();
    assert_ok(
        &run_arks(&root, &["commit", "-am", "chore: trunk advance"], &[]),
        "commit trunk",
    );
    let trunk_before = assert_ok(&run_git(&root, &["rev-parse", "trunk"]), "rev-parse trunk")
        .trim()
        .to_string();

    for mode in ["--linear", "--squash"] {
        let out = run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &lc_oid,
                "--onto",
                "trunk",
                mode,
                "--json",
            ],
            &[],
        );
        assert_eq!(
            out.status.code(),
            Some(3),
            "swarm integrate {mode} conflict must exit 3: stderr={}",
            String::from_utf8_lossy(&out.stderr)
        );
        let payload: serde_json::Value =
            serde_json::from_slice(&out.stdout).expect("conflict json payload");
        assert_eq!(payload["ok"], false, "{mode}: {payload}");
        assert_eq!(payload["landed"], false, "{mode}: {payload}");
        assert_eq!(payload["has_conflicts"], true, "{mode}: {payload}");
        assert!(
            payload.get("integrated_commit_oid").is_none(),
            "{mode} unlanded conflict must omit integrated_commit_oid: {payload}"
        );
        assert!(
            payload["conflicted_commit_oid"]
                .as_str()
                .is_some_and(|s| !s.is_empty()),
            "{mode} must return conflicted_commit_oid: {payload}"
        );
        assert!(payload["updated_ref"].is_null(), "{mode}: {payload}");
        assert!(
            !payload["delegation_tickets"].as_array().unwrap().is_empty(),
            "{mode}: expected delegation tickets: {payload}"
        );
        let trunk_after = assert_ok(&run_git(&root, &["rev-parse", "trunk"]), "trunk unchanged")
            .trim()
            .to_string();
        assert_eq!(trunk_after, trunk_before, "{mode} must leave trunk intact");
        assert_ok(&run_arks(&root, &["undo"], &[]), "undo conflict");
    }

    // `--allow-conflicts` explicitly lands the conflicted commit and exits 0.
    let allow_out = assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &lc_oid,
                "--onto",
                "trunk",
                "--allow-conflicts",
                "--json",
            ],
            &[],
        ),
        "swarm integrate --allow-conflicts",
    );
    let allow_json: serde_json::Value = serde_json::from_str(&allow_out).unwrap();
    assert_eq!(allow_json["ok"], true);
    assert_eq!(allow_json["landed"], true);
    assert_eq!(allow_json["has_conflicts"], true);
    assert!(
        allow_json["integrated_commit_oid"]
            .as_str()
            .is_some_and(|s| !s.is_empty())
    );
    assert_eq!(allow_json["updated_ref"], "refs/heads/trunk");
}

#[test]
fn issue_834_nested_worktrees_never_swallowed_by_arks_lane_or_commit() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    fs::write(root.join("shared.txt"), "base\n").unwrap();
    assert_ok(&run_arks(&root, &["add", "shared.txt"], &[]), "add shared");
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: shared"], &[]),
        "commit shared",
    );

    // Add two linked worktrees nested inside the main worktree.
    assert_ok(
        &run_git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                ".agent-a/worktrees/c1",
                "-b",
                "c1",
                "main",
            ],
        ),
        "add nested wt c1",
    );
    assert_ok(
        &run_git(
            &root,
            &[
                "worktree",
                "add",
                "-q",
                ".agent-b/worktrees/g1",
                "-b",
                "g1",
                "main",
            ],
        ),
        "add nested wt g1",
    );
    fs::write(
        root.join(".agent-a/worktrees/c1/pkg-a/index.ts"),
        "export const a = 7;\n",
    )
    .unwrap();

    // One real edit in the main worktree, attributed via ARKS_LANE.
    fs::write(root.join("pkg-b/index.ts"), "export const b = 9;\n").unwrap();
    assert_ok(
        &run_arks(&root, &["lane", "create", "envl"], &[]),
        "create envl",
    );

    let status_out = assert_ok(
        &run_arks(
            &root,
            &["lane", "status", "envl", "--json"],
            &[("ARKS_LANE", "envl")],
        ),
        "lane status envl",
    );
    let status_json: serde_json::Value = serde_json::from_str(&status_out).unwrap();
    let empty_arr = vec![];
    let lane_entry = &status_json["lanes"][0]["lane"];
    let owned_files = lane_entry["owned_files"].as_array().unwrap_or(&empty_arr);
    let owned_hunks = lane_entry["owned_hunks"].as_array().unwrap_or(&empty_arr);
    assert!(
        owned_files.iter().all(|p| p == "pkg-b/index.ts")
            && owned_hunks.iter().all(|h| h["path"] == "pkg-b/index.ts"),
        "only pkg-b/index.ts may be attributed to envl, got: {status_json}"
    );
    let unassigned_files = status_json["unassigned_files"]
        .as_array()
        .unwrap_or(&empty_arr);
    assert!(
        !unassigned_files.iter().any(|p| {
            let s = p.as_str().unwrap_or("");
            s.starts_with(".agent-a") || s.starts_with(".agent-b")
        }),
        "nested worktree paths must not appear in unassigned_files: {status_json}"
    );

    let commit_out = assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "envl",
                "-m",
                "feat: swallow guard",
                "--json",
            ],
            &[("ARKS_LANE", "envl")],
        ),
        "lane commit envl",
    );
    let commit_json: serde_json::Value = serde_json::from_str(&commit_out).unwrap();
    let lane_head = commit_json["commit_oid"].as_str().unwrap();

    let stat = assert_ok(
        &run_git(&root, &["show", "--stat", "--format=", lane_head]),
        "git show --stat",
    );
    assert!(
        !stat.contains(".agent-a") && !stat.contains(".agent-b") && stat.contains("pkg-b/index.ts"),
        "lane commit must contain only pkg-b/index.ts, got:\n{stat}"
    );
    let ls_tree = assert_ok(
        &run_git(&root, &["ls-tree", "-r", lane_head]),
        "git ls-tree -r",
    );
    assert!(
        !ls_tree.contains(".agent-a") && !ls_tree.contains(".agent-b"),
        "nested worktree entries leaked into tree:\n{ls_tree}"
    );
    assert_eq!(
        fs::read_to_string(root.join(".agent-a/worktrees/c1/pkg-a/index.ts")).unwrap(),
        "export const a = 7;\n"
    );
}

#[test]
fn issue_802_lane_commit_and_swarm_honor_gitattributes_clean_filters_and_gpgsign() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    // 1. `.gitattributes` EOL normalization (`* text=auto eol=lf`), LFS clean filter (`*.bin filter=lfs`),
    //    custom clean filter (`pkg-a/*.up filter=up`), and `ident` (`*.id ident`).
    fs::write(
        root.join(".gitattributes"),
        "* text=auto eol=lf\n*.bin filter=lfs\npkg-a/*.up filter=up\n*.id ident\n",
    )
    .unwrap();
    assert_ok(
        &run_arks(&root, &["add", ".gitattributes"], &[]),
        "add gitattributes",
    );
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: gitattributes"], &[]),
        "commit gitattributes",
    );

    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "acquire lease la",
    );

    // 1a. CRLF input stored as LF under `* text=auto eol=lf`, and clean `git status` after integrate.
    fs::write(
        root.join("pkg-a/index.ts"),
        b"export const a = 5;\r\nexport const c = 6;\r\n",
    )
    .unwrap();
    let crlf_commit: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat: crlf norm", "--json"],
            &[],
        ),
        "lane commit crlf",
    ))
    .unwrap();
    let crlf_oid = crlf_commit["commit_oid"].as_str().unwrap();
    let blob_crlf = assert_ok(
        &run_git(
            &root,
            &["cat-file", "-p", &format!("{crlf_oid}:pkg-a/index.ts")],
        ),
        "cat-file crlf blob",
    );
    assert!(
        !blob_crlf.contains('\r'),
        "expected LF-normalized blob without CR, got: {blob_crlf:?}"
    );
    assert_eq!(blob_crlf, "export const a = 5;\nexport const c = 6;\n");

    // 1b. `filter=lfs` clean filter produces a Git LFS pointer blob.
    fs::write(
        root.join("pkg-a/model.bin"),
        b"\x00\x01binary-model-payload",
    )
    .unwrap();
    let lfs_commit: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat: lfs clean", "--json"],
            &[],
        ),
        "lane commit lfs",
    ))
    .unwrap();
    let lfs_oid = lfs_commit["commit_oid"].as_str().unwrap();
    let blob_lfs = assert_ok(
        &run_git(
            &root,
            &["cat-file", "-p", &format!("{lfs_oid}:pkg-a/model.bin")],
        ),
        "cat-file lfs pointer",
    );
    assert!(
        blob_lfs.starts_with("version https://git-lfs.github.com/spec/v1\n"),
        "expected LFS pointer blob from lane commit, got: {blob_lfs:?}"
    );

    // 1c. `ident` collapses `$Id: <40-hex> $` -> `$Id$`.
    fs::write(
        root.join("pkg-a/tag.id"),
        "id=$Id: 0123456789abcdef0123456789abcdef01234567 $\n",
    )
    .unwrap();
    let ident_commit: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat: ident", "--json"],
            &[],
        ),
        "lane commit ident",
    ))
    .unwrap();
    let ident_oid = ident_commit["commit_oid"].as_str().unwrap();
    let blob_ident = assert_ok(
        &run_git(
            &root,
            &["cat-file", "-p", &format!("{ident_oid}:pkg-a/tag.id")],
        ),
        "cat-file ident blob",
    );
    assert_eq!(blob_ident, "id=$Id$\n");

    // 1d. External custom clean filter (`tr a-z A-Z`) when `tr` is available on PATH.
    let mut latest_oid = ident_oid.to_string();
    if Command::new("tr").arg("--version").output().is_ok() {
        assert_ok(
            &run_arks(&root, &["config", "filter.up.clean", "tr a-z A-Z"], &[]),
            "config filter.up.clean",
        );
        assert_ok(
            &run_arks(&root, &["config", "filter.up.smudge", "cat"], &[]),
            "config filter.up.smudge",
        );
        fs::write(root.join("pkg-a/sample.up"), "export const a = 66;\n").unwrap();
        let filt_commit: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &["lane", "commit", "la", "-m", "feat: clean filter", "--json"],
                &[],
            ),
            "lane commit filter=up",
        ))
        .unwrap();
        let filt_oid = filt_commit["commit_oid"].as_str().unwrap().to_string();
        let blob_filt = assert_ok(
            &run_git(
                &root,
                &["cat-file", "-p", &format!("{filt_oid}:pkg-a/sample.up")],
            ),
            "cat-file clean filter blob",
        );
        assert_eq!(blob_filt, "EXPORT CONST A = 66;\n");
        latest_oid = filt_oid;
    }

    assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &latest_oid,
                "--onto",
                "main",
                "--linear",
                "--json",
            ],
            &[],
        ),
        "swarm integrate normalized commits",
    );
    let st_after = assert_ok(
        &run_git(&root, &["status", "--porcelain"]),
        "git status after integrate",
    );
    assert!(
        st_after.trim().is_empty(),
        "git status must be clean after integrating cleaned/normalized lane commits, got:\n{st_after}"
    );

    // 2. `commit.gpgsign = true` (`gpg.format = ssh`) honors signing in `lane commit`,
    //    `lane commit --amend`, and `swarm integrate` (`--linear` and `--squash`).
    if Command::new("ssh-keygen").arg("-V").output().is_ok() {
        let key_path = tmp.path().join("sk");
        let kg = Command::new("ssh-keygen")
            .args([
                "-q",
                "-t",
                "ed25519",
                "-N",
                "",
                "-f",
                key_path.to_str().unwrap(),
            ])
            .output()
            .expect("spawn ssh-keygen");
        assert!(
            kg.status.success(),
            "ssh-keygen failed: {}",
            String::from_utf8_lossy(&kg.stderr)
        );
        let pub_path = format!("{}.pub", key_path.display());
        assert_ok(
            &run_arks(&root, &["config", "gpg.format", "ssh"], &[]),
            "config gpg.format ssh",
        );
        assert_ok(
            &run_arks(&root, &["config", "user.signingkey", &pub_path], &[]),
            "config user.signingkey",
        );
        assert_ok(
            &run_arks(&root, &["config", "commit.gpgsign", "true"], &[]),
            "config commit.gpgsign true",
        );

        assert_ok(
            &run_arks(&root, &["lane", "unapply", "la"], &[]),
            "unapply la",
        );
        assert_ok(
            &run_arks(
                &root,
                &["lease", "release", "--path", "pkg-a", "--holder", "a"],
                &[],
            ),
            "release lease a",
        );
        assert_ok(
            &run_arks(&root, &["lane", "create", "lsig", "--from", "main"], &[]),
            "create lsig",
        );
        assert_ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", "pkg-a", "--lane", "lsig", "--holder", "s",
                    "--ttl", "600",
                ],
                &[],
            ),
            "lease lsig",
        );
        fs::write(root.join("pkg-a/index.ts"), "export const signed = 1;\n").unwrap();
        let sig_commit: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &[
                    "lane",
                    "commit",
                    "lsig",
                    "-m",
                    "feat: signed lane commit",
                    "--json",
                ],
                &[],
            ),
            "signed lane commit",
        ))
        .unwrap();
        let sig_oid = sig_commit["commit_oid"].as_str().unwrap();
        let raw_sig = assert_ok(
            &run_git(&root, &["cat-file", "-p", sig_oid]),
            "cat-file signed lane commit",
        );
        assert!(
            raw_sig.contains("gpgsig -----BEGIN SSH SIGNATURE-----"),
            "expected gpgsig on lane commit:\n{raw_sig}"
        );

        // `lane commit --amend` re-signs as well.
        let amend_commit: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &[
                    "lane",
                    "commit",
                    "lsig",
                    "--amend",
                    "-m",
                    "feat: signed amend",
                    "--json",
                ],
                &[],
            ),
            "signed lane amend",
        ))
        .unwrap();
        let amend_oid = amend_commit["commit_oid"].as_str().unwrap();
        let raw_amend = assert_ok(
            &run_git(&root, &["cat-file", "-p", amend_oid]),
            "cat-file signed amend",
        );
        assert!(
            raw_amend.contains("gpgsig -----BEGIN SSH SIGNATURE-----"),
            "expected gpgsig on amended lane commit:\n{raw_amend}"
        );

        // `swarm integrate --linear` signs the integrated commit.
        let lin_sw: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &[
                    "swarm",
                    "integrate",
                    amend_oid,
                    "--onto",
                    "main",
                    "--linear",
                    "--json",
                ],
                &[],
            ),
            "signed swarm integrate --linear",
        ))
        .unwrap();
        let lin_oid = lin_sw["integrated_commit_oid"].as_str().unwrap();
        let raw_lin = assert_ok(
            &run_git(&root, &["cat-file", "-p", lin_oid]),
            "cat-file linear integrated",
        );
        assert!(
            raw_lin.contains("gpgsig -----BEGIN SSH SIGNATURE-----"),
            "expected gpgsig on swarm integrate --linear commit:\n{raw_lin}"
        );

        // `swarm integrate --squash` signs the integrated commit as well.
        assert_ok(
            &run_arks(&root, &["lane", "unapply", "lsig"], &[]),
            "unapply lsig",
        );
        assert_ok(
            &run_arks(&root, &["lane", "create", "lsig2", "--from", "main"], &[]),
            "create lsig2",
        );
        assert_ok(
            &run_arks(
                &root,
                &[
                    "lease", "acquire", "--path", "pkg-b", "--lane", "lsig2", "--holder", "s2",
                    "--ttl", "600",
                ],
                &[],
            ),
            "lease lsig2",
        );
        fs::write(root.join("pkg-b/index.ts"), "export const signed = 2;\n").unwrap();
        let s2_commit: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &["lane", "commit", "lsig2", "-m", "feat: signed 2", "--json"],
                &[],
            ),
            "signed lane commit 2",
        ))
        .unwrap();
        let s2_oid = s2_commit["commit_oid"].as_str().unwrap();
        let sq_sw: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &[
                    "swarm",
                    "integrate",
                    s2_oid,
                    "--onto",
                    "main",
                    "--squash",
                    "--json",
                ],
                &[],
            ),
            "signed swarm integrate --squash",
        ))
        .unwrap();
        let sq_oid = sq_sw["integrated_commit_oid"].as_str().unwrap();
        let raw_sq = assert_ok(
            &run_git(&root, &["cat-file", "-p", sq_oid]),
            "cat-file squash integrated",
        );
        assert!(
            raw_sq.contains("gpgsig -----BEGIN SSH SIGNATURE-----"),
            "expected gpgsig on swarm integrate --squash commit:\n{raw_sq}"
        );
    }
}

#[test]
fn issue_806_kinetic_compaction_active_leases_pack_refs_and_lane_delete() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    // Create lane `la` and hold an active intent lease throughout compaction.
    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "acquire lease la",
    );

    fs::write(root.join("pkg-a/index.ts"), "export const a = 100;\n").unwrap();
    assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "feat: amend 0", "--json"],
            &[],
        ),
        "initial lane commit",
    );
    let mut latest_oid = String::new();
    for step in 1..=12 {
        fs::write(
            root.join("pkg-a/index.ts"),
            format!("export const a = {};\n", 100 + step),
        )
        .unwrap();
        let out: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &[
                    "lane",
                    "commit",
                    "la",
                    "--amend",
                    "-m",
                    &format!("feat: amend {step}"),
                    "--json",
                ],
                &[],
            ),
            "lane commit --amend",
        ))
        .unwrap();
        latest_oid = out["commit_oid"].as_str().unwrap().to_string();
    }

    // 1. `arks kinetic gc-journal` must succeed WITHOUT `--force` while an intent lease is active,
    //    pack `refs/arks/keep/*`, and leave `lane status` and `undo --preview` operational.
    let gc_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["kinetic", "gc-journal", "--retain", "4", "--json"],
            &[],
        ),
        "kinetic gc-journal while lease held",
    ))
    .unwrap();
    assert_eq!(gc_json["ok"], true);
    assert!(
        gc_json["pruned_ops"].as_u64().unwrap_or(0) > 0,
        "expected pruned_ops > 0: {gc_json}"
    );
    assert!(
        gc_json["pruned_keep_refs"].as_u64().unwrap_or(0) > 0,
        "expected pruned_keep_refs > 0: {gc_json}"
    );
    let keep_dir = root.join(".git/refs/arks/keep");
    let loose_keep_count = if keep_dir.is_dir() {
        fs::read_dir(&keep_dir)
            .unwrap()
            .flatten()
            .filter(|e| e.path().is_file())
            .count()
    } else {
        0
    };
    assert_eq!(
        loose_keep_count, 0,
        "expected refs/arks/keep/* loose files packed into packed-refs"
    );
    assert_ok(
        &run_arks(&root, &["lane", "status", "--json"], &[]),
        "lane status after gc-journal",
    );
    assert_ok(
        &run_arks(&root, &["undo", "--preview", "--json"], &[]),
        "undo --preview after gc-journal",
    );

    // 2. `arks gc --prune=now` and `arks maintenance run` compact K-Journal automatically honoring `arks.journal.retain`.
    assert_ok(
        &run_arks(&root, &["config", "arks.journal.retain", "4"], &[]),
        "config arks.journal.retain=4",
    );
    for step in 13..=18 {
        fs::write(
            root.join("pkg-a/index.ts"),
            format!("export const a = {};\n", 100 + step),
        )
        .unwrap();
        let out: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &[
                    "lane",
                    "commit",
                    "la",
                    "--amend",
                    "-m",
                    &format!("feat: amend {step}"),
                    "--json",
                ],
                &[],
            ),
            "lane commit --amend batch 2",
        ))
        .unwrap();
        latest_oid = out["commit_oid"].as_str().unwrap().to_string();
    }
    assert_ok(
        &run_arks(&root, &["gc", "--prune=now"], &[]),
        "arks gc compacts kinetic journal",
    );
    let log_after_gc: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["op", "log", "--limit", "50", "--json"], &[]),
        "op log after arks gc",
    ))
    .unwrap();
    assert!(
        log_after_gc.as_array().map(Vec::len).unwrap_or(99) <= 6,
        "expected arks gc to compact op-log near retain=4: {log_after_gc}"
    );

    for step in 19..=24 {
        fs::write(
            root.join("pkg-a/index.ts"),
            format!("export const a = {};\n", 100 + step),
        )
        .unwrap();
        let out: serde_json::Value = serde_json::from_str(&assert_ok(
            &run_arks(
                &root,
                &[
                    "lane",
                    "commit",
                    "la",
                    "--amend",
                    "-m",
                    &format!("feat: amend {step}"),
                    "--json",
                ],
                &[],
            ),
            "lane commit --amend batch 3",
        ))
        .unwrap();
        latest_oid = out["commit_oid"].as_str().unwrap().to_string();
    }
    assert_ok(
        &run_arks(&root, &["maintenance", "run"], &[]),
        "arks maintenance run compacts kinetic journal",
    );
    let log_after_maint: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["op", "log", "--limit", "50", "--json"], &[]),
        "op log after maintenance run",
    ))
    .unwrap();
    assert!(
        log_after_maint.as_array().map(Vec::len).unwrap_or(99) <= 6,
        "expected maintenance run to compact op-log near retain=4: {log_after_maint}"
    );

    // 3. `arks lane delete` refuses unintegrated lanes without `--force`; `swarm integrate --delete-lane`
    //    cleans up integrated lanes automatically.
    let refuse_del = run_arks(&root, &["lane", "delete", "la"], &[]);
    assert!(
        !refuse_del.status.success(),
        "lane delete without --force must refuse when unintegrated commits exist"
    );
    let sw_del: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "swarm",
                "integrate",
                &latest_oid,
                "--onto",
                "main",
                "--linear",
                "--delete-lane",
                "--json",
            ],
            &[],
        ),
        "swarm integrate --delete-lane",
    ))
    .unwrap();
    assert_eq!(sw_del["deleted_lanes"], serde_json::json!(["la"]));
    let lanes_after_sw: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "list", "--json"], &[]),
        "lane list after swarm --delete-lane",
    ))
    .unwrap();
    assert_eq!(lanes_after_sw.as_array().unwrap().len(), 0);

    // 4. Explicit `arks lane delete --force` deletes an unintegrated lane and its lane ref.
    assert_ok(
        &run_arks(&root, &["lane", "create", "lb"], &[]),
        "create lb",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "b", "--ttl",
                "600",
            ],
            &[],
        ),
        "acquire lease lb",
    );
    fs::write(root.join("pkg-b/index.ts"), "export const b = 806;\n").unwrap();
    assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "lb",
                "-m",
                "feat: unintegrated lb",
                "--json",
            ],
            &[],
        ),
        "commit lb",
    );
    assert!(
        !run_arks(&root, &["lane", "delete", "lb"], &[])
            .status
            .success()
    );
    let force_del: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "delete", "lb", "--force", "--json"], &[]),
        "lane delete lb --force",
    ))
    .unwrap();
    assert_eq!(force_del["ok"], true);
    assert_eq!(force_del["deleted"], "lb");
    assert!(
        !run_git(&root, &["show-ref", "--verify", "refs/arks/lanes/lb"])
            .status
            .success(),
        "refs/arks/lanes/lb must be deleted"
    );
}

#[test]
fn issue_832_sandbox_fork_share_cache_overlay_and_eval_output_retention() {
    let tmp = TempDir::new().unwrap();
    let (root, _origin) = setup_repo_with_origin(&tmp);
    fs::create_dir_all(root.join(".arks/profiles")).unwrap();
    fs::create_dir_all(root.join("app")).unwrap();
    fs::create_dir_all(root.join("other")).unwrap();
    fs::write(
        root.join(".arks/profiles/app.toml"),
        "include = [\"app/**\"]\n",
    )
    .unwrap();
    fs::write(root.join(".gitignore"), "node_modules/\ndist/\n").unwrap();
    fs::write(root.join("app/main.txt"), "hello\n").unwrap();
    fs::write(root.join("other/skipped.txt"), "outside profile\n").unwrap();
    assert_ok(
        &run_arks(&root, &["add", ".arks", ".gitignore", "app", "other"], &[]),
        "stage fixture files",
    );
    assert_ok(
        &run_arks(&root, &["commit", "-m", "feat: add app and profile"], &[]),
        "commit fixture",
    );

    // Seed ignored dependency tree in main checkout (never committed).
    fs::create_dir_all(root.join("node_modules/pkg")).unwrap();
    fs::write(root.join("node_modules/pkg/dep.txt"), "DEP_READY_832\n").unwrap();

    // 1. Tier 1B `--cow` fork with `--profile`, `--dir`, `--share-cache`, `--overlay-ignored`.
    let custom_dir = root.parent().unwrap().join("sbx-cow-custom-dir");
    let custom_dir_str = custom_dir.to_string_lossy().to_string();
    let fork_cow: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox",
                "fork",
                "--count",
                "1",
                "--prefix",
                "sbx-cow",
                "--cow",
                "--profile",
                "app",
                "--dir",
                &custom_dir_str,
                "--share-cache=dist",
                "--overlay-ignored",
                "node_modules",
                "--json",
            ],
            &[],
        ),
        "sandbox fork --cow with profile, dir, share-cache, overlay-ignored",
    ))
    .unwrap();
    assert_eq!(fork_cow["ok"], true);
    assert_eq!(fork_cow["sandboxes"][0]["id"], "sbx-cow-00");
    assert_eq!(fork_cow["sandboxes"][0]["profile"], "app");
    assert_eq!(
        fork_cow["sandboxes"][0]["shared_cache_paths"],
        serde_json::json!(["dist"])
    );
    assert_eq!(
        fork_cow["sandboxes"][0]["overlay_ignored_paths"],
        serde_json::json!(["node_modules"])
    );
    assert!(custom_dir.join("app/main.txt").is_file());
    assert!(
        !custom_dir.join("other/skipped.txt").exists(),
        "sparse profile must exclude non-matching files"
    );
    assert!(
        custom_dir.join("node_modules/pkg/dep.txt").is_file(),
        "overlaid ignored directory must be visible inside sandbox"
    );
    assert!(
        custom_dir.join("dist").exists(),
        "shared cache directory must be bound inside sandbox"
    );

    // 2. Failing `sandbox eval --log <file> --json` preserves bounded logs + diagnostics.
    let explicit_log = root.parent().unwrap().join("explicit-eval-832.log");
    let explicit_log_str = explicit_log.to_string_lossy().to_string();
    #[cfg(windows)]
    let (sh, sh_flag, fail_script) = (
        "cmd",
        "/C",
        "type node_modules\\pkg\\dep.txt && echo EVAL_FAIL_STDERR 1>&2 && exit /b 2",
    );
    #[cfg(not(windows))]
    let (sh, sh_flag, fail_script) = (
        "sh",
        "-c",
        "cat node_modules/pkg/dep.txt && echo EVAL_FAIL_STDERR >&2 && exit 2",
    );
    let fail_out = run_arks(
        &root,
        &[
            "sandbox",
            "eval",
            "sbx-cow-00",
            "--log",
            &explicit_log_str,
            "--json",
            "--",
            sh,
            sh_flag,
            fail_script,
        ],
        &[],
    );
    assert!(
        !fail_out.status.success(),
        "failing sandbox eval must return non-zero exit status"
    );
    let fail_json: serde_json::Value =
        serde_json::from_slice(&fail_out.stdout).expect("eval --json must still emit JSON on fail");
    assert_eq!(fail_json["ok"], false);
    assert_eq!(fail_json["output_truncated"], false);
    assert!(
        fail_json["stdout"]
            .as_str()
            .unwrap()
            .contains("DEP_READY_832")
    );
    assert!(
        fail_json["stderr"]
            .as_str()
            .unwrap()
            .contains("EVAL_FAIL_STDERR")
    );
    assert!(fail_json["attestation"]["log_ref"].as_str().is_some());
    let stored_log_path = std::path::PathBuf::from(fail_json["log_path"].as_str().unwrap());
    assert!(stored_log_path.is_file());
    let stored_log_text = fs::read_to_string(&stored_log_path).unwrap();
    assert!(stored_log_text.contains("DEP_READY_832"));
    assert!(stored_log_text.contains("EVAL_FAIL_STDERR"));
    assert_eq!(fs::read_to_string(&explicit_log).unwrap(), stored_log_text);

    // Non-JSON failure must include exit code, log path, and diagnostic excerpt.
    let human_fail = run_arks(
        &root,
        &[
            "sandbox",
            "eval",
            "sbx-cow-00",
            "--",
            sh,
            sh_flag,
            fail_script,
        ],
        &[],
    );
    assert!(!human_fail.status.success());
    let human_err = String::from_utf8_lossy(&human_fail.stderr);
    assert!(human_err.contains("exited with code 2"));
    assert!(human_err.contains("EVAL_FAIL_STDERR"));
    assert!(human_err.contains("attestations/logs/"));

    // Discard CoW sandbox and verify primary checkout's ignored `node_modules` survived intact.
    assert_ok(
        &run_arks(&root, &["sandbox", "discard", "sbx-cow-00", "--json"], &[]),
        "discard cow sandbox",
    );
    assert!(!custom_dir.exists());
    assert_eq!(
        fs::read_to_string(root.join("node_modules/pkg/dep.txt")).unwrap(),
        "DEP_READY_832\n",
        "discarding sandbox must never delete target files inside primary worktree"
    );

    // 3. Tier 1A `--in-memory` eval with `--overlay-ignored` and 64 KiB log cap truncation.
    assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox",
                "fork",
                "--count",
                "1",
                "--prefix",
                "sbx-mem",
                "--in-memory",
                "--json",
            ],
            &[],
        ),
        "fork in-memory sandbox",
    );
    let big_file = root.join("node_modules/pkg/big.txt");
    fs::write(&big_file, "X".repeat(72 * 1024)).unwrap();
    #[cfg(windows)]
    let pass_script = "type node_modules\\pkg\\dep.txt && type node_modules\\pkg\\big.txt";
    #[cfg(not(windows))]
    let pass_script = "cat node_modules/pkg/dep.txt && cat node_modules/pkg/big.txt";
    let mem_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox",
                "eval",
                "sbx-mem-00",
                "--overlay-ignored",
                "node_modules",
                "--json",
                "--",
                sh,
                sh_flag,
                pass_script,
            ],
            &[],
        ),
        "eval in-memory sandbox with --overlay-ignored",
    ))
    .unwrap();
    assert_eq!(mem_json["ok"], true);
    assert_eq!(mem_json["output_truncated"], true);
    assert!(mem_json["chain_length"].as_u64().unwrap_or(0) >= 1);
    let mem_log = fs::read_to_string(mem_json["log_path"].as_str().unwrap()).unwrap();
    assert!(mem_log.contains("truncated; output exceeded 65536 byte cap"));
    assert!(
        fs::read_to_string(root.join("node_modules/pkg/dep.txt"))
            .unwrap()
            .contains("DEP_READY_832")
    );
}

#[test]
fn issue_851_crashed_holder_releases_lock_immediately() {
    use std::io::{BufRead, BufReader};
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    if let Ok(lock_path) = std::env::var("ARKS_TEST_HOLD_LOCK_PATH") {
        let f = fs::OpenOptions::new()
            .create(true)
            .read(true)
            .write(true)
            .truncate(false)
            .open(&lock_path)
            .unwrap();
        f.try_lock().unwrap();
        println!("LOCKED");
        loop {
            std::thread::sleep(Duration::from_secs(60));
        }
    }

    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);
    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease la",
    );
    fs::write(root.join("pkg-a/index.ts"), "export const a = 11;\n").unwrap();

    // Seed legacy `.lanes.lock` (stale format) and verify `lane status` / `lane commit` do not stall
    // and `lane repair` removes the legacy lock file.
    let lanes_dir = root.join(".git/arks/kinetic/lanes");
    let legacy_lock = lanes_dir.join(".lanes.lock");
    fs::write(&legacy_lock, "pid=9999999\nts=0\n").unwrap();
    assert!(legacy_lock.is_file());

    let locks_dir = lanes_dir.join(".locks");
    fs::create_dir_all(&locks_dir).unwrap();
    let wt_lock = locks_dir.join("wt-default.lock");

    // Spawn a child holding the OS advisory `wt-default.lock` and kill it abruptly.
    let exe = std::env::current_exe().unwrap();
    let mut child = Command::new(exe)
        .args([
            "--exact",
            "issue_851_crashed_holder_releases_lock_immediately",
            "--nocapture",
        ])
        .env("ARKS_TEST_HOLD_LOCK_PATH", &wt_lock)
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();

    // Wait until the child writes "LOCKED" (skipping cargo test harness header lines).
    let stdout = child.stdout.take().unwrap();
    let mut reader = BufReader::new(stdout);
    let mut line = String::new();
    let mut got_locked = false;
    while reader.read_line(&mut line).unwrap_or(0) > 0 {
        if line.contains("LOCKED") {
            got_locked = true;
            break;
        }
        line.clear();
    }
    assert!(
        got_locked,
        "child lock holder failed to acquire OS lock cleanly (last line: {line:?})"
    );

    // Even while the OS lock is held by a live holder, read-only `lane status` stays non-blocking.
    let t_status = Instant::now();
    assert_ok(
        &run_arks(&root, &["lane", "status", "--json"], &[]),
        "non-blocking lane status while lock held",
    );
    assert!(
        t_status.elapsed() < Duration::from_secs(5),
        "read-only `lane status` blocked for {:?}",
        t_status.elapsed()
    );

    // Abruptly crash the holder without invoking any userspace unlock/drop.
    child.kill().unwrap();
    let _ = child.wait();

    // Probe kernel OS lock release directly first so Defender/subprocess latency cannot mask it.
    let t_os_unlock = Instant::now();
    let probe_file = loop {
        match fs::OpenOptions::new().read(true).write(true).open(&wt_lock) {
            Ok(f) => match f.try_lock() {
                Ok(()) => break f,
                Err(fs::TryLockError::WouldBlock) => {}
                Err(fs::TryLockError::Error(e)) => {
                    panic!("unexpected try_lock error on {wt_lock:?}: {e}");
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::PermissionDenied => {}
            Err(e) => panic!("unexpected error opening {wt_lock:?}: {e}"),
        }
        assert!(
            t_os_unlock.elapsed() < Duration::from_secs(2),
            "OS lock remained held {:?} after child exit",
            t_os_unlock.elapsed()
        );
        std::thread::sleep(Duration::from_millis(10));
    };
    drop(probe_file);

    // OS kernel releases `wt-default.lock` immediately upon process termination -> no 30s/120s delay!
    let t_commit = Instant::now();
    let commit_out = assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "la",
                "-m",
                "feat(a): after crash",
                "--json",
            ],
            &[],
        ),
        "commit immediately after holder crash",
    );
    assert!(
        t_commit.elapsed() < Duration::from_secs(20),
        "commit after crash waited {:?} (expected immediate OS release)",
        t_commit.elapsed()
    );
    let commit_json: serde_json::Value = serde_json::from_str(&commit_out).unwrap();
    assert!(!commit_json["commit_oid"].as_str().unwrap().is_empty());

    // `lane repair` removes legacy `.lanes.lock`.
    assert_ok(
        &run_arks(&root, &["lane", "repair", "--json"], &[]),
        "lane repair",
    );
    assert!(
        !legacy_lock.exists(),
        "legacy .lanes.lock should be removed"
    );
}

#[test]
fn issue_851_long_pre_commit_hook_does_not_block_disjoint_lane_or_status() {
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);
    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(&root, &["lane", "create", "lb"], &[]),
        "create lb",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "b", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lb",
    );

    fs::write(root.join("pkg-a/index.ts"), "export const a = 21;\n").unwrap();
    fs::write(root.join("pkg-b/index.ts"), "export const b = 21;\n").unwrap();

    // `pre-commit` sleeps 4s ONLY when `ARKS_LANE=la` and writes a marker file right before sleep.
    let marker = root.join(".git/la-hook-started.txt");
    write_hook_script(
        &root.join(".git/hooks"),
        "pre-commit",
        "#!/bin/sh\nif [ \"$ARKS_LANE\" = \"la\" ]; then\n  printf 'started\\n' > \"${GIT_DIR:-.git}/la-hook-started.txt\"\n  sleep 4\nfi\nexit 0\n",
    );

    let la_child = Command::new(arks_bin())
        .current_dir(&root)
        .args(["lane", "commit", "la", "-m", "feat(a): slow hook", "--json"])
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();

    // Wait up to 5s for `la` to actually enter its sleeping `pre-commit` hook.
    let wait_start = Instant::now();
    while !marker.exists() {
        assert!(
            wait_start.elapsed() < Duration::from_secs(5),
            "la never entered pre-commit hook"
        );
        std::thread::sleep(Duration::from_millis(50));
    }

    // While `la` is actively sleeping inside `pre-commit`, BOTH `lane status` and disjoint `lb`
    // commit must complete well before the 4s hook ends.
    let t_concurrent = Instant::now();
    assert_ok(
        &run_arks(&root, &["lane", "status", "--json"], &[]),
        "lane status while la hook sleeps",
    );
    let lb_out = assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "lb",
                "-m",
                "feat(b): fast disjoint",
                "--json",
            ],
            &[],
        ),
        "lb commit while la hook sleeps",
    );
    let concurrent_elapsed = t_concurrent.elapsed();
    assert!(
        concurrent_elapsed < Duration::from_millis(3200),
        "disjoint lane/status blocked on la's slow pre-commit hook: took {:?}",
        concurrent_elapsed
    );

    let la_out = la_child.wait_with_output().unwrap();
    let la_str = assert_ok(&la_out, "wait for slow la commit");
    let la_json: serde_json::Value = serde_json::from_str(&la_str).unwrap();
    let lb_json: serde_json::Value = serde_json::from_str(&lb_out).unwrap();
    assert_ne!(la_json["commit_oid"], lb_json["commit_oid"]);

    assert_ok(
        &run_git(&root, &["rev-parse", "refs/arks/lanes/la"]),
        "la ref exists",
    );
    assert_ok(
        &run_git(&root, &["rev-parse", "refs/arks/lanes/lb"]),
        "lb ref exists",
    );
}

#[test]
fn issue_851_parallel_disjoint_lane_commits_and_separate_worktrees() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);
    fs::create_dir_all(root.join("pkg-c")).unwrap();
    fs::write(root.join("pkg-c/index.ts"), "export const c = 1;\n").unwrap();
    assert_ok(
        &run_arks(&root, &["add", "pkg-c/index.ts"], &[]),
        "add pkg-c",
    );
    assert_ok(
        &run_arks(&root, &["commit", "-m", "chore: add pkg-c"], &[]),
        "commit pkg-c",
    );

    let d1 = tmp.path().join("wt-c");
    assert_ok(
        &run_arks(
            &root,
            &[
                "worktree",
                "add",
                "-b",
                "wt-c-branch",
                d1.to_str().unwrap(),
                "main",
            ],
            &[],
        ),
        "add linked worktree d1",
    );

    assert_ok(&run_arks(&root, &["lane", "create", "la"], &[]), "la");
    assert_ok(&run_arks(&root, &["lane", "create", "lb"], &[]), "lb");
    assert_ok(&run_arks(&d1, &["lane", "create", "lc"], &[]), "lc");

    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "b", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lb",
    );
    assert_ok(
        &run_arks(
            &d1,
            &[
                "lease", "acquire", "--path", "pkg-c", "--lane", "lc", "--holder", "c", "--ttl",
                "600",
            ],
            &[],
        ),
        "lease lc",
    );

    let r1 = root.clone();
    let r2 = root.clone();
    let d1_clone = d1.clone();
    let t1 = std::thread::spawn(move || {
        for i in 2..=4 {
            fs::write(
                r1.join("pkg-a/index.ts"),
                format!("export const a = {i};\n"),
            )
            .unwrap();
            assert_ok(
                &run_arks(
                    &r1,
                    &[
                        "lane",
                        "commit",
                        "la",
                        "-m",
                        &format!("la step {i}"),
                        "--json",
                    ],
                    &[],
                ),
                "parallel la",
            );
        }
    });
    let t2 = std::thread::spawn(move || {
        for i in 2..=4 {
            fs::write(
                r2.join("pkg-b/index.ts"),
                format!("export const b = {i};\n"),
            )
            .unwrap();
            assert_ok(
                &run_arks(
                    &r2,
                    &[
                        "lane",
                        "commit",
                        "lb",
                        "-m",
                        &format!("lb step {i}"),
                        "--json",
                    ],
                    &[],
                ),
                "parallel lb",
            );
        }
    });
    let t3 = std::thread::spawn(move || {
        for i in 2..=4 {
            fs::write(
                d1_clone.join("pkg-c/index.ts"),
                format!("export const c = {i};\n"),
            )
            .unwrap();
            assert_ok(
                &run_arks(
                    &d1_clone,
                    &[
                        "lane",
                        "commit",
                        "lc",
                        "-m",
                        &format!("lc step {i}"),
                        "--json",
                    ],
                    &[],
                ),
                "parallel lc in linked worktree",
            );
        }
    });
    t1.join().unwrap();
    t2.join().unwrap();
    t3.join().unwrap();

    for lane in ["la", "lb", "lc"] {
        assert_ok(
            &run_git(&root, &["rev-parse", &format!("refs/arks/lanes/{lane}")]),
            "lane ref valid",
        );
    }
    let meta_left: Vec<_> = fs::read_dir(root.join(".git/arks/kinetic/lanes/.locks"))
        .unwrap()
        .filter_map(|e| e.ok())
        .filter(|e| e.path().extension().and_then(|s| s.to_str()) == Some("meta"))
        .collect();
    assert!(
        meta_left.is_empty(),
        "no diagnostic .meta files should remain after clean unlocks: {meta_left:?}"
    );
}

#[test]
fn issue_857_lease_takeover_transfers_hunks_and_blocks_expired_holder_without_require_lease() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);

    // Ensure `require_lease` stays default `false`.
    let req_cfg = run_git(&root, &["config", "--get", "kinetic.requireLease"]);
    assert!(!req_cfg.status.success());

    assert_ok(&run_arks(&root, &["lane", "create", "la"], &[]), "la");
    assert_ok(&run_arks(&root, &["lane", "create", "lb"], &[]), "lb");

    // 1. `la` acquires a short 3s TTL lease on `pkg-a`, edits `pkg-a/index.ts`, and auto-attributes it.
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "3",
            ],
            &[],
        ),
        "la short lease",
    );
    fs::write(root.join("pkg-a/index.ts"), "export const a = 99;\n").unwrap();
    let st_before: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["lane", "status", "--json"], &[]),
        "status before expiry",
    ))
    .unwrap();
    let la_before = st_before["lanes"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["lane"]["name"] == "la")
        .unwrap();
    let la_owned_before = la_before["lane"]["owned_files"].as_array().unwrap().len()
        + la_before["lane"]["owned_hunks"].as_array().unwrap().len();
    assert!(
        la_owned_before >= 1,
        "expected la to own pkg-a file or hunk before expiry: {la_before}"
    );

    // 2. Wait for `la`'s 3s lease to expire, then `lb` acquires lease with `--take-hunks`.
    std::thread::sleep(std::time::Duration::from_secs(4));
    let take_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &[
                "lease",
                "acquire",
                "--path",
                "pkg-a",
                "--lane",
                "lb",
                "--holder",
                "b",
                "--ttl",
                "600",
                "--take-hunks",
                "--json",
            ],
            &[],
        ),
        "lb acquire with --take-hunks",
    ))
    .unwrap();
    assert_eq!(take_json["ok"], true);
    assert!(
        take_json["taken_files"].as_u64().unwrap() + take_json["taken_hunks"].as_u64().unwrap()
            >= 1,
        "expected --take-hunks to transfer pkg-a ownership: {take_json}"
    );

    // 3. Even WITHOUT `require_lease = true`, live-lease fencing blocks `la` from committing a path
    //    covered by `lb`'s active lease (`pkg-b`).
    fs::write(root.join("pkg-b/index.ts"), "export const b = 77;\n").unwrap();
    assert_ok(
        &run_arks(
            &root,
            &["lane", "assign", "pkg-b/index.ts", "--lane", "la"],
            &[],
        ),
        "assign pkg-b/index.ts to la before lb leases pkg-b",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-b", "--lane", "lb", "--holder", "b", "--ttl",
                "600",
            ],
            &[],
        ),
        "lb acquires live lease on pkg-b",
    );
    let la_commit_blocked = run_arks(
        &root,
        &["lane", "commit", "la", "-m", "unauthorized write"],
        &[],
    );
    assert!(
        !la_commit_blocked.status.success(),
        "la must be blocked by lb's live lease even with require_lease = false"
    );
    let err_txt = String::from_utf8_lossy(&la_commit_blocked.stderr);
    assert!(
        err_txt.contains("lease for path:pkg-b is held by"),
        "expected lease-held error, got: {err_txt}"
    );

    // 4. `lane assign --force` respects live leases (blocks `la`, allows lease holder `lb`),
    //    and `lane unassign` cleanly clears ownership.
    let force_blocked = run_arks(
        &root,
        &[
            "lane",
            "assign",
            "pkg-a/index.ts",
            "--lane",
            "la",
            "--force",
        ],
        &[],
    );
    assert!(
        !force_blocked.status.success(),
        "`lane assign --force` must refuse taking file covered by lb's live lease"
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "assign",
                "pkg-b/index.ts",
                "--lane",
                "lb",
                "--force",
            ],
            &[],
        ),
        "lb can force-reassign pkg-b/index.ts while holding live lease",
    );
    assert_ok(
        &run_arks(
            &root,
            &["lane", "unassign", "pkg-b/index.ts", "--lane", "lb"],
            &[],
        ),
        "unassign pkg-b/index.ts from lb",
    );

    // 5. `lb` cleanly commits `pkg-a/index.ts` that it took over.
    assert_ok(
        &run_arks(
            &root,
            &[
                "lane",
                "commit",
                "lb",
                "-m",
                "feat(a): committed by lb",
                "--json",
            ],
            &[],
        ),
        "lb commits taken-over pkg-a/index.ts",
    );
}

#[test]
fn issue_852_share_cache_excludes_symlinks_seeds_cache_and_protects_main_dirs() {
    let tmp = TempDir::new().unwrap();
    let (root, _origin) = setup_repo_with_origin(&tmp);
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::write(root.join("a.txt"), "a\n").unwrap();
    fs::write(root.join(".gitignore"), "node_modules/\n").unwrap();
    fs::write(root.join("pkg-a/index.ts"), "export const v = 1;\n").unwrap();
    assert_ok(&run_git(&root, &["add", "-A"]), "add ignore and pkg");
    assert_ok(
        &run_git(&root, &["commit", "-m", "chore: setup"]),
        "commit setup",
    );
    assert_ok(
        &run_arks(&root, &["kinetic", "enable"], &[]),
        "kinetic enable",
    );

    fs::create_dir_all(root.join("node_modules/dep")).unwrap();
    fs::write(
        root.join("node_modules/dep/index.js"),
        "module.exports = 41;\n",
    )
    .unwrap();

    // 1. `--cow --share-cache` seeds cache on first bind, passes eval, and never commits `120000` symlinks.
    assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox",
                "fork",
                "--count",
                "1",
                "--prefix",
                "s",
                "--cow",
                "--share-cache",
                "--json",
            ],
            &[],
        ),
        "sandbox fork --cow --share-cache",
    );
    #[cfg(windows)]
    let (sh, sh_flag, check_dep) = ("cmd", "/C", "type node_modules\\dep\\index.js");
    #[cfg(not(windows))]
    let (sh, sh_flag, check_dep) = ("sh", "-c", "cat node_modules/dep/index.js");
    let eval_out = assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox", "eval", "s-00", "--json", "--", sh, sh_flag, check_dep,
            ],
            &[],
        ),
        "sandbox eval finds seeded node_modules/dep/index.js",
    );
    let eval_json: serde_json::Value = serde_json::from_str(&eval_out).unwrap();
    assert!(
        eval_json["stdout"]
            .as_str()
            .unwrap()
            .contains("module.exports = 41;"),
        "expected seeded dep output in eval: {eval_json}"
    );

    assert_ok(
        &run_arks(
            &root,
            &["sandbox", "write", "s-00", "a.txt", "--content", "b\n"],
            &[],
        ),
        "sandbox write",
    );
    assert_ok(
        &run_arks(&root, &["sandbox", "commit", "s-00", "-m", "x"], &[]),
        "sandbox commit",
    );
    assert_ok(
        &run_arks(
            &root,
            &["sandbox", "promote", "s-00", "--onto", "main"],
            &[],
        ),
        "sandbox promote --onto main",
    );

    let main_tree = assert_ok(&run_git(&root, &["ls-tree", "main"]), "ls-tree main");
    assert!(
        !main_tree.contains("120000"),
        "share-cache symlinks leaked into main tree:\n{main_tree}"
    );
    let nm_meta = fs::symlink_metadata(root.join("node_modules")).unwrap();
    assert!(
        nm_meta.file_type().is_dir() && !nm_meta.file_type().is_symlink(),
        "main checkout node_modules must remain a real directory"
    );
    assert_eq!(
        fs::read_to_string(root.join("node_modules/dep/index.js")).unwrap(),
        "module.exports = 41;\n"
    );

    // Subsequent `--in-memory --share-cache` fork + eval must also succeed cleanly.
    assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox",
                "fork",
                "--count",
                "1",
                "--prefix",
                "smem",
                "--in-memory",
                "--share-cache",
                "--json",
            ],
            &[],
        ),
        "fork in-memory --share-cache",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox", "eval", "smem-00", "--json", "--", sh, sh_flag, check_dep,
            ],
            &[],
        ),
        "in-memory eval after cow promote succeeds",
    );
    assert_ok(
        &run_arks(&root, &["sandbox", "discard", "smem-00"], &[]),
        "discard smem-00",
    );

    // 2. `ws spawn --cow --share-cache` + `ARKS_LANE` stays clean in `git status` and never commits symlinks.
    let ws1 = assert_ok(
        &run_arks(
            &root,
            &["ws", "spawn", "w1", "--cow", "--share-cache", "--json"],
            &[],
        ),
        "ws spawn w1 --cow --share-cache",
    );
    let ws1_json: serde_json::Value = serde_json::from_str(&ws1).unwrap();
    let ws1_root = std::path::PathBuf::from(ws1_json["root_path"].as_str().unwrap());
    let ws1_git_status = assert_ok(
        &run_git(&ws1_root, &["status", "--porcelain"]),
        "ws1 git status",
    );
    assert!(
        !ws1_git_status.contains("node_modules") && !ws1_git_status.contains(".cargo"),
        "expected share-cache symlinks excluded from stock git status:\n{ws1_git_status}"
    );
    assert_ok(
        &run_arks(&ws1_root, &["lane", "create", "lw"], &[("ARKS_LANE", "lw")]),
        "lane create lw in w1",
    );
    fs::write(ws1_root.join("pkg-a/index.ts"), "export const v = 2;\n").unwrap();
    assert_ok(
        &run_arks(
            &ws1_root,
            &["lane", "commit", "lw", "-m", "lw commit"],
            &[("ARKS_LANE", "lw")],
        ),
        "lane commit lw in w1",
    );
    let lw_tree = assert_ok(
        &run_git(&root, &["ls-tree", "refs/arks/lanes/lw"]),
        "ls-tree refs/arks/lanes/lw",
    );
    assert!(
        !lw_tree.contains("120000"),
        "share-cache symlinks leaked into lane lw:\n{lw_tree}"
    );
    assert_ok(
        &run_arks(&root, &["ws", "rm", "w1", "--force"], &[]),
        "ws rm w1",
    );

    // 3. Symlinked `node_modules` store in main checkout is accepted by `--overlay-ignored`.
    let ext_store = tmp.path().join("store/node_modules/dep");
    fs::create_dir_all(&ext_store).unwrap();
    fs::write(ext_store.join("index.js"), "module.exports = 99;\n").unwrap();
    fs::remove_dir_all(root.join("node_modules")).unwrap();
    let link_target = tmp.path().join("store/node_modules");
    #[cfg(unix)]
    std::os::unix::fs::symlink(&link_target, root.join("node_modules")).unwrap();
    #[cfg(windows)]
    std::os::windows::fs::symlink_dir(&link_target, root.join("node_modules")).unwrap();

    assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox",
                "fork",
                "--count",
                "1",
                "--prefix",
                "sov",
                "--cow",
                "--overlay-ignored",
                "node_modules",
                "--json",
            ],
            &[],
        ),
        "sandbox fork --cow --overlay-ignored on symlinked store",
    );
    let sov_eval = assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox", "eval", "sov-00", "--json", "--", sh, sh_flag, check_dep,
            ],
            &[],
        ),
        "sandbox eval reads through symlinked overlay-ignored source",
    );
    assert!(sov_eval.contains("module.exports = 99;"), "{sov_eval}");
    assert_ok(
        &run_arks(&root, &["sandbox", "discard", "sov-00"], &[]),
        "discard sov-00",
    );
}

#[test]
fn issue_855_sandbox_promote_keeps_attached_head_by_default_and_supports_detach() {
    let tmp = TempDir::new().unwrap();
    let (root, _origin) = setup_repo_with_origin(&tmp);
    fs::write(root.join("a.txt"), "a\n").unwrap();
    assert_ok(&run_git(&root, &["add", "-A"]), "add a.txt");
    assert_ok(&run_git(&root, &["commit", "-m", "init"]), "commit init");
    assert_ok(
        &run_arks(&root, &["kinetic", "enable"], &[]),
        "kinetic enable",
    );

    assert_ok(
        &run_arks(
            &root,
            &["sandbox", "fork", "--count", "1", "--prefix", "s", "--json"],
            &[],
        ),
        "fork s-00",
    );
    assert_ok(
        &run_arks(
            &root,
            &["sandbox", "write", "s-00", "a.txt", "--content", "b\n"],
            &[],
        ),
        "write s-00",
    );
    let commit_out = assert_ok(
        &run_arks(
            &root,
            &["sandbox", "commit", "s-00", "-m", "x", "--json"],
            &[],
        ),
        "commit s-00",
    );
    let commit_oid = serde_json::from_str::<serde_json::Value>(&commit_out).unwrap()["commit_oid"]
        .as_str()
        .unwrap()
        .to_string();

    // Default promote without `--onto` on an attached branch advances the current branch cleanly.
    let promote_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(&root, &["sandbox", "promote", "s-00", "--json"], &[]),
        "promote without --onto",
    ))
    .unwrap();
    assert_eq!(promote_json["detached"], false);
    assert_eq!(promote_json["head_before"], "refs/heads/main");
    assert_eq!(promote_json["head_after"], "refs/heads/main");
    assert_eq!(
        assert_ok(&run_git(&root, &["symbolic-ref", "HEAD"]), "HEAD attached").trim(),
        "refs/heads/main"
    );
    assert_eq!(
        assert_ok(&run_git(&root, &["rev-parse", "main"]), "main updated").trim(),
        commit_oid
    );

    // Explicit `--detach` detaches HEAD without moving `main`.
    assert_ok(
        &run_arks(
            &root,
            &[
                "sandbox", "fork", "--count", "1", "--prefix", "sd", "--json",
            ],
            &[],
        ),
        "fork sd-00",
    );
    assert_ok(
        &run_arks(
            &root,
            &["sandbox", "write", "sd-00", "a.txt", "--content", "c\n"],
            &[],
        ),
        "write sd-00",
    );
    assert_ok(
        &run_arks(&root, &["sandbox", "commit", "sd-00", "-m", "y"], &[]),
        "commit sd-00",
    );
    let detach_json: serde_json::Value = serde_json::from_str(&assert_ok(
        &run_arks(
            &root,
            &["sandbox", "promote", "sd-00", "--detach", "--json"],
            &[],
        ),
        "promote --detach",
    ))
    .unwrap();
    assert_eq!(detach_json["detached"], true);
    assert_eq!(detach_json["head_before"], "refs/heads/main");
    assert!(
        !run_git(&root, &["symbolic-ref", "-q", "HEAD"])
            .status
            .success(),
        "HEAD must be detached after --detach"
    );
    assert_eq!(
        assert_ok(&run_git(&root, &["rev-parse", "main"]), "main unchanged").trim(),
        commit_oid
    );
}

#[test]
fn issue_980_empty_lane_commit_message_keeps_empty_git_subject() {
    let tmp = TempDir::new().unwrap();
    let (root, _remote) = setup_repo_with_origin(&tmp);
    assert_ok(
        &run_arks(&root, &["lane", "create", "la"], &[]),
        "create la",
    );
    assert_ok(
        &run_arks(
            &root,
            &[
                "lease", "acquire", "--path", "pkg-a", "--lane", "la", "--holder", "a", "--ttl",
                "600",
            ],
            &[],
        ),
        "acquire lease",
    );
    fs::create_dir_all(root.join("pkg-a")).unwrap();
    fs::write(root.join("pkg-a/index.ts"), "export const emptyMsg = 1;\n").unwrap();
    assert_ok(
        &run_arks(
            &root,
            &["lane", "commit", "la", "-m", "", "--allow-empty-message"],
            &[],
        ),
        "empty message lane commit",
    );
    let subj = assert_ok(
        &run_git(
            &root,
            &["log", "-1", "--format=subject=[%s]", "refs/arks/lanes/la"],
        ),
        "git log subject on empty lane commit",
    );
    assert_eq!(subj.trim(), "subject=[]");
}
