//! Gate G69: Built-in streaming secret scanning & push protection E2E tests.
//!
//! Covers:
//! - All 7 synthetic secret classes (dynamically constructed at runtime so no
//!   real-looking secret literals ever appear in tracked source).
//! - Local `arks commit` fail-closed blocking, redacted output, inline
//!   `arks:allow-secret`, `.arks-secret-allowlist` SHA-256, and audited
//!   `ARKS_SECRET_SCAN_BYPASS`.
//! - Kinetic `arks draft` fail-closed blocking for both tracked and untracked
//!   working-copy secrets, inline allow, and audited bypass.
//! - Server `arks_server::receive_pack_as` push protection blocking with
//!   Ed25519-signed `audit.jsonl` recording and server-side allowlist unblocking.
//! - Strict `ARKS_PERSONALITY=git` preservation (stock Git commit passes by
//!   default; blocks only when `arks.secretScan=true` or `ARKS_SECRET_SCAN=1`).

#![forbid(unsafe_code)]

use arks_object::secret_scan::secret_sha256_hex;
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_protocol::{Packet, encode_packet};
use arks_repo::Repository;
use arks_server::{Pusher, init_bare_repo, receive_pack_as};
use arks_store::ObjectStore;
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
        .env_remove("ARKS_SECRET_SCAN")
        .env_remove("ARKS_SECRET_SCAN_BYPASS")
        .env_remove("ARKS_PERSONALITY")
        .env("GIT_AUTHOR_NAME", "G69 Tester")
        .env("GIT_AUTHOR_EMAIL", "g69-tester@local")
        .env("GIT_COMMITTER_NAME", "G69 Tester")
        .env("GIT_COMMITTER_EMAIL", "g69-tester@local")
        .env("ARKS_ACTOR", "g69-tester");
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

fn syn_aws() -> String {
    format!("{}{}", "AKIA", "IOSFODNN7EXAMPLE")
}

fn syn_github() -> String {
    format!("{}{}", "ghp_", "aB3dE5fG7hI9jK1lM3nO5pQ7rS9tU1vW3xY5")
}

fn syn_gitlab() -> String {
    format!("{}{}", "glpat-", "aB3dE5fG7hI9jK1lM3nO5pQ")
}

fn syn_pem() -> String {
    format!("-----{} RSA {}-----", "BEGIN", "PRIVATE KEY")
}

fn syn_stripe() -> String {
    format!("{}{}", "sk_live_", "51AbCdEfGhIjKlMnOpQrStUvWxYz0123")
}

fn syn_slack() -> String {
    format!("{}{}-{}", "xox", "b", "1234567890-abcdefGHIJ123")
}

fn syn_high_entropy() -> String {
    format!("{}{}", "k9X!mP4#qR7%vN2$", "wL8&zB5*cT3^fH6y")
}

fn make_commit(
    repo: &mut Repository,
    parents: Vec<Oid>,
    files: &[(&str, &[u8])],
    msg: &str,
) -> Oid {
    let fmt = repo.object_format();
    let mut entries = Vec::new();
    for (name, content) in files {
        let blob_oid = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, content.to_vec()))
            .unwrap();
        entries.push(TreeEntry {
            mode: TreeMode::File,
            name: (*name).to_string(),
            oid: blob_oid,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let tree_oid = repo
        .store_mut()
        .put(
            fmt,
            &RawObject::new(ObjectKind::Tree, Tree { entries }.encode().unwrap()),
        )
        .unwrap();
    let sig = Signature {
        name: "G69 Tester".into(),
        email: "g69-tester@local".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents,
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: msg.into(),
    };
    repo.store_mut()
        .put(
            fmt,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap()
}

fn make_receive_body(old: Oid, new: Oid, refname: &str) -> Vec<u8> {
    let mut body = Vec::new();
    let line = format!(
        "{} {} {}\0report-status\n",
        old.to_hex(),
        new.to_hex(),
        refname
    );
    body.extend(encode_packet(&Packet::Data(line.into_bytes())).unwrap());
    body.extend(encode_packet(&Packet::Flush).unwrap());
    body
}

#[test]
fn g69_cli_commit_blocks_all_seven_secret_types_and_honors_controls() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "arks init");
    fs::write(root.join("clean.txt"), "hello world\n").unwrap();
    assert_ok(&run_arks(root, &["add", "clean.txt"], &[]), "add clean");
    assert_ok(
        &run_arks(root, &["commit", "-m", "initial clean commit"], &[]),
        "initial commit",
    );
    let head_before = assert_ok(&run_arks(root, &["rev-parse", "HEAD"], &[]), "rev-parse");

    let cases: Vec<(&str, String, String)> = vec![
        (
            "aws_access_key_id",
            syn_aws(),
            format!("AWS={}\n", syn_aws()),
        ),
        ("github_pat", syn_github(), format!("GH={}\n", syn_github())),
        ("gitlab_pat", syn_gitlab(), format!("GL={}\n", syn_gitlab())),
        (
            "private_key_pem",
            syn_pem(),
            format!("{}\nBODY\n", syn_pem()),
        ),
        (
            "stripe_live_key",
            syn_stripe(),
            format!("STRIPE={}\n", syn_stripe()),
        ),
        (
            "slack_token",
            syn_slack(),
            format!("SLACK={}\n", syn_slack()),
        ),
        (
            "high_entropy_secret",
            syn_high_entropy(),
            format!("api_key = \"{}\"\n", syn_high_entropy()),
        ),
    ];

    for (rule_id, raw_secret, body) in &cases {
        let target = root.join("candidate.txt");
        fs::write(&target, body).unwrap();
        assert_ok(
            &run_arks(root, &["add", "candidate.txt"], &[]),
            "add secret",
        );
        let out = run_arks(root, &["commit", "-m", "must block"], &[]);
        assert!(
            !out.status.success(),
            "commit with {rule_id} must fail closed"
        );
        let stdout = String::from_utf8_lossy(&out.stdout);
        let stderr = String::from_utf8_lossy(&out.stderr);
        assert!(
            stderr.contains(rule_id) && stderr.contains("...<redacted>"),
            "stderr for {rule_id} must contain rule id and redacted preview: {stderr}"
        );
        assert!(
            stderr.contains(&secret_sha256_hex(raw_secret)),
            "stderr for {rule_id} must contain sha256 for allowlist remediation: {stderr}"
        );
        assert!(
            !stderr.contains(raw_secret) && !stdout.contains(raw_secret),
            "CLI output must NEVER leak plaintext secret for {rule_id}"
        );
        let head_now = assert_ok(&run_arks(root, &["rev-parse", "HEAD"], &[]), "rev-parse");
        assert_eq!(
            head_now, head_before,
            "HEAD must not advance on blocked commit"
        );
    }

    // 1. Inline `arks:allow-secret` allows the commit.
    let aws = syn_aws();
    fs::write(
        root.join("candidate.txt"),
        format!("AWS={aws} # arks:allow-secret\n"),
    )
    .unwrap();
    assert_ok(
        &run_arks(root, &["add", "candidate.txt"], &[]),
        "add inline",
    );
    assert_ok(
        &run_arks(root, &["commit", "-m", "inline allow fixture"], &[]),
        "commit inline allow",
    );

    // 2. `.arks-secret-allowlist` SHA-256 entry allows the commit.
    let gh = syn_github();
    fs::write(root.join("gh.txt"), format!("GH={gh}\n")).unwrap();
    assert_ok(&run_arks(root, &["add", "gh.txt"], &[]), "add gh");
    assert!(
        !run_arks(root, &["commit", "-m", "blocked before allowlist"], &[])
            .status
            .success()
    );
    fs::write(
        root.join(".arks-secret-allowlist"),
        format!("# audited fixture\n{}\n", secret_sha256_hex(&gh)),
    )
    .unwrap();
    assert_ok(
        &run_arks(root, &["add", ".arks-secret-allowlist"], &[]),
        "add allowlist",
    );
    assert_ok(
        &run_arks(root, &["commit", "-m", "allowlisted sha256"], &[]),
        "commit allowlisted sha256",
    );

    // 3. Explicit audited bypass env `ARKS_SECRET_SCAN_BYPASS=test-fixture` allows with warning.
    let stripe = syn_stripe();
    fs::write(root.join("stripe.txt"), format!("STRIPE={stripe}\n")).unwrap();
    assert_ok(&run_arks(root, &["add", "stripe.txt"], &[]), "add stripe");
    let bypass_out = run_arks(
        root,
        &["commit", "-m", "bypassed fixture"],
        &[("ARKS_SECRET_SCAN_BYPASS", "test-fixture")],
    );
    assert_ok(&bypass_out, "commit with audited bypass");
    let bypass_stderr = String::from_utf8_lossy(&bypass_out.stderr);
    assert!(
        bypass_stderr.contains("ARKS_SECRET_SCAN_BYPASS") && bypass_stderr.contains("test-fixture"),
        "bypass commit must emit audited warning on stderr: {bypass_stderr}"
    );
    assert!(
        !bypass_stderr.contains(&stripe),
        "bypass warning must NEVER leak plaintext secret"
    );
}

#[test]
fn g69_kinetic_draft_blocks_secrets_in_working_copy_and_honors_controls() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(
        &run_arks(root, &["init", "--kinetic", "-b", "main"], &[]),
        "init --kinetic",
    );
    fs::write(root.join("app.txt"), "clean baseline\n").unwrap();
    assert_ok(&run_arks(root, &["add", "app.txt"], &[]), "add app");
    assert_ok(
        &run_arks(root, &["commit", "-m", "base commit"], &[]),
        "commit base",
    );

    // Case A: Tracked file modified with a synthetic GitLab PAT blocks `arks draft`.
    let gl = syn_gitlab();
    fs::write(root.join("app.txt"), format!("GL_TOKEN=\"{gl}\"\n")).unwrap();
    let draft_tracked = run_arks(root, &["draft", "-m", "wip secret in tracked"], &[]);
    assert!(
        !draft_tracked.status.success(),
        "arks draft must fail closed on tracked secret"
    );
    let stderr_a = String::from_utf8_lossy(&draft_tracked.stderr);
    assert!(
        stderr_a.contains("gitlab_pat") && stderr_a.contains("...<redacted>"),
        "draft rejection must name rule and redacted preview: {stderr_a}"
    );
    assert!(
        !stderr_a.contains(&gl),
        "draft rejection must NEVER leak plaintext secret"
    );

    // Restore tracked file and test Case B: untracked file with synthetic AWS key.
    fs::write(root.join("app.txt"), "clean baseline\n").unwrap();
    let aws = syn_aws();
    fs::write(root.join("untracked_key.txt"), format!("KEY={aws}\n")).unwrap();
    let draft_untracked = run_arks(root, &["draft", "-m", "wip secret untracked"], &[]);
    assert!(
        !draft_untracked.status.success(),
        "arks draft must fail closed on untracked secret"
    );
    let stderr_b = String::from_utf8_lossy(&draft_untracked.stderr);
    assert!(
        stderr_b.contains("aws_access_key_id") && stderr_b.contains("...<redacted>"),
        "draft untracked rejection must name rule and redacted preview: {stderr_b}"
    );
    assert!(
        !stderr_b.contains(&aws),
        "draft untracked rejection must NEVER leak plaintext secret"
    );

    // Case C: Inline `arks:allow-secret` unblocks `arks draft`.
    fs::write(
        root.join("untracked_key.txt"),
        format!("KEY={aws} # arks:allow-secret\n"),
    )
    .unwrap();
    assert_ok(
        &run_arks(root, &["draft", "-m", "wip inline allowed"], &[]),
        "draft inline allowed",
    );

    // Case D: `ARKS_SECRET_SCAN_BYPASS=test-fixture` unblocks `arks draft` with stderr warning.
    let stripe = syn_stripe();
    fs::write(root.join("app.txt"), format!("STRIPE={stripe}\n")).unwrap();
    let draft_bypass = run_arks(
        root,
        &["draft", "-m", "wip bypassed"],
        &[("ARKS_SECRET_SCAN_BYPASS", "test-fixture")],
    );
    assert_ok(&draft_bypass, "draft with audited bypass");
    let stderr_d = String::from_utf8_lossy(&draft_bypass.stderr);
    assert!(
        stderr_d.contains("ARKS_SECRET_SCAN_BYPASS") && stderr_d.contains("test-fixture"),
        "draft bypass must emit audited warning: {stderr_d}"
    );
}

#[test]
fn g69_server_receive_pack_push_protection_and_signed_audit() {
    let dir = TempDir::new().unwrap();
    let bare_path = init_bare_repo(dir.path(), "g69-push", "").unwrap();
    let mut repo = Repository::open(&bare_path).unwrap();

    let c1 = make_commit(
        &mut repo,
        Vec::new(),
        &[("README.md", b"hello\n")],
        "init\n",
    );
    repo.refs_mut()
        .update("refs/heads/main", &c1, None)
        .unwrap();

    let gh = syn_github();
    let gh_sha = secret_sha256_hex(&gh);
    let payload = format!("GITHUB_TOKEN={gh}\n");
    let c_secret = make_commit(
        &mut repo,
        vec![c1],
        &[
            ("README.md", b"hello\n"),
            ("deploy.env", payload.as_bytes()),
        ],
        "push accidental token\n",
    );

    let body = make_receive_body(c1, c_secret, "refs/heads/main");
    let pusher = Pusher::ssh_user("ci-bot");

    // 1. Push containing synthetic secret is rejected with redacted remediation + signed audit.
    let reply_blocked =
        String::from_utf8_lossy(&receive_pack_as(&mut repo, &body, &pusher).unwrap()).into_owned();
    assert!(
        reply_blocked.contains("ng refs/heads/main push protection blocked secret leak:"),
        "receive_pack must block secret push: {reply_blocked}"
    );
    assert!(
        reply_blocked.contains("github_pat")
            && reply_blocked.contains("...<redacted>")
            && reply_blocked.contains(&gh_sha),
        "rejection must include rule, redacted preview, and sha256: {reply_blocked}"
    );
    assert!(
        !reply_blocked.contains(&gh),
        "push rejection must NEVER leak plaintext secret"
    );
    assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c1);

    let audit_path = repo
        .common_dir()
        .join("arks")
        .join("forge")
        .join("audit.jsonl");
    let audit_text = fs::read_to_string(&audit_path).unwrap();
    assert!(
        audit_text.contains("security.secret_scan.blocked") && audit_text.contains("ci-bot"),
        "signed audit.jsonl must record security.secret_scan.blocked: {audit_text}"
    );
    assert!(
        !audit_text.contains(&gh),
        "signed audit.jsonl must NEVER contain plaintext secret"
    );
    let verified = arks_server::web_ui::admin_2fa::verify_audit_chain(repo.common_dir()).unwrap();
    assert!(
        verified >= 1,
        "audit chain must have >= 1 verified signed entry"
    );

    // 2. Adding the secret's SHA-256 to `<common_dir>/arks/secret-allowlist` allows the push.
    let allowlist_dir = repo.common_dir().join("arks");
    fs::create_dir_all(&allowlist_dir).unwrap();
    fs::write(
        allowlist_dir.join("secret-allowlist"),
        format!("# approved test fixture\n{gh_sha}\n"),
    )
    .unwrap();

    let reply_ok =
        String::from_utf8_lossy(&receive_pack_as(&mut repo, &body, &pusher).unwrap()).into_owned();
    assert!(
        reply_ok.contains("ok refs/heads/main"),
        "push must succeed after repo allowlist entry: {reply_ok}"
    );
    assert_eq!(repo.refs().resolve("refs/heads/main").unwrap(), c_secret);
}

#[test]
fn g69_git_personality_preserves_stock_commit_unless_opted_in() {
    let dir = TempDir::new().unwrap();
    let root = dir.path();

    assert_ok(&run_arks(root, &["init", "-b", "main"], &[]), "init");
    fs::write(root.join("base.txt"), "ok\n").unwrap();
    assert_ok(&run_arks(root, &["add", "base.txt"], &[]), "add base");
    assert_ok(
        &run_arks(root, &["commit", "-m", "base"], &[]),
        "commit base",
    );

    // Default `git` personality does NOT break stock-Git commits.
    let aws = syn_aws();
    fs::write(root.join("fixture1.txt"), format!("KEY={aws}\n")).unwrap();
    assert_ok(&run_arks(root, &["add", "fixture1.txt"], &[]), "add f1");
    assert_ok(
        &run_arks(
            root,
            &["commit", "-m", "git personality default commit"],
            &[("ARKS_PERSONALITY", "git")],
        ),
        "git personality default commit",
    );

    // Explicit `ARKS_SECRET_SCAN=1` enables scanning under `git` personality.
    let gl = syn_gitlab();
    fs::write(root.join("fixture2.txt"), format!("GL={gl}\n")).unwrap();
    assert_ok(&run_arks(root, &["add", "fixture2.txt"], &[]), "add f2");
    let blocked_env = run_arks(
        root,
        &["commit", "-m", "git personality env opt-in"],
        &[("ARKS_PERSONALITY", "git"), ("ARKS_SECRET_SCAN", "1")],
    );
    assert!(
        !blocked_env.status.success(),
        "git personality with ARKS_SECRET_SCAN=1 must block secret"
    );
    assert!(String::from_utf8_lossy(&blocked_env.stderr).contains("gitlab_pat"));

    // Repo config `arks.secretScan = true` also enables scanning under `git` personality.
    assert_ok(
        &run_arks(root, &["config", "arks.secretScan", "true"], &[]),
        "config arks.secretScan true",
    );
    let blocked_cfg = run_arks(
        root,
        &["commit", "-m", "git personality config opt-in"],
        &[("ARKS_PERSONALITY", "git")],
    );
    assert!(
        !blocked_cfg.status.success(),
        "git personality with arks.secretScan=true must block secret"
    );
    assert!(String::from_utf8_lossy(&blocked_cfg.stderr).contains("gitlab_pat"));
}

/// The check looks at what is committed, also when a `pre-commit` hook staged it.
#[cfg(unix)]
#[test]
fn the_check_sees_what_the_pre_commit_hook_stages() {
    use std::os::unix::fs::PermissionsExt;
    let with_key = format!("key = {}\n", syn_aws());
    for (staged, by_hook, commits) in [
        ("clean\n", with_key.as_str(), false),
        (&with_key, "clean\n", true),
    ] {
        let tmp = TempDir::new().unwrap();
        let dir = tmp.path();
        assert_ok(&run_arks(dir, &["init", "-q"], &[]), "init");
        fs::write(dir.join(".git/formatted"), by_hook).unwrap();
        fs::create_dir_all(dir.join(".git/hooks")).unwrap();
        let hook = dir.join(".git/hooks/pre-commit");
        let body = format!(
            "#!/bin/sh\ncat .git/formatted > f; '{}' add f\n",
            arks_bin()
        );
        fs::write(&hook, body).unwrap();
        fs::set_permissions(&hook, fs::Permissions::from_mode(0o755)).unwrap();
        fs::write(dir.join("f"), staged).unwrap();
        assert_ok(&run_arks(dir, &["add", "f"], &[]), "add");
        let out = run_arks(dir, &["commit", "-m", "one"], &[]);
        assert_eq!(out.status.success(), commits, "{out:?}");
        let head = run_arks(dir, &["rev-parse", "-q", "--verify", "HEAD"], &[]);
        assert_eq!(head.status.success(), commits);
    }
}
