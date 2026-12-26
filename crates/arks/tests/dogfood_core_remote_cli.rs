//! End-to-end CLI regression tests for Wave 3 Track A dogfooding fixes:
//! - `.git/shallow` boundary graft handling across `rev-list`, 3-dot `diff`,
//!   `show`, `blame`, and `rebase`
//! - Smart HTTP explicit `[+]<src>:<dst>` fetch refspecs
//! - `url.<base>.insteadOf` rewriting
//! - `http.extraHeader` auth and URL-scoped `[credential "<url>"]` isolation

use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::{ObjectFormat, ObjectStore};
use base64::Engine as _;
use std::fs;
use std::io::Write as _;
use std::net::TcpListener;
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(dir: &Path, args: &[&str], extra_env: &[(&str, &str)]) -> std::process::Output {
    let mut cmd = Command::new(arks_bin());
    cmd.current_dir(dir)
        .args(args)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "Test User")
        .env("GIT_AUTHOR_EMAIL", "test@example.com")
        .env("GIT_COMMITTER_NAME", "Test User")
        .env("GIT_COMMITTER_EMAIL", "test@example.com");
    for (k, v) in extra_env {
        cmd.env(k, v);
    }
    cmd.output().expect("spawn arks")
}

fn assert_ok(out: &std::process::Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed ({:?})\nstdout: {}\nstderr: {}",
        out.status,
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).to_string()
}

fn pick_port() -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap();
    l.local_addr().unwrap().port()
}

fn wait_port(port: u16) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while Instant::now() < deadline {
        if std::net::TcpStream::connect(("127.0.0.1", port)).is_ok() {
            return;
        }
        std::thread::sleep(Duration::from_millis(25));
    }
    panic!("server did not bind 127.0.0.1:{port}");
}

struct ChildGuard(Child);
impl Drop for ChildGuard {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn make_commit_bytes(tree: Oid, parents: Vec<Oid>, msg: &str, ts: i64) -> Vec<u8> {
    let sig = Signature {
        name: "Test User".into(),
        email: "test@example.com".into(),
        timestamp: ts,
        timezone: "+0000".into(),
    };
    Commit {
        tree,
        parents,
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: msg.into(),
    }
    .encode()
    .unwrap()
}

#[test]
fn shallow_boundary_commits_work_across_rev_list_diff_blame_show_and_rebase() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("shallow-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");

    // Seed a shallow base commit whose parent OID is absent from the object store.
    let mut repo = Repository::open(repo_dir.join(".git")).unwrap();
    let blob_base = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject {
                kind: ObjectKind::Blob,
                payload: b"alpha\nbeta\n".to_vec(),
            },
        )
        .unwrap();
    let tree_base = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject {
                kind: ObjectKind::Tree,
                payload: Tree::new(vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "file.txt".into(),
                    oid: blob_base,
                }])
                .unwrap()
                .encode()
                .unwrap(),
            },
        )
        .unwrap();
    let missing_parent = Oid::from_hex("11fad0cb4d78518333cdc5e0d36f4f4da8be7abe").unwrap();
    let shallow_base = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject {
                kind: ObjectKind::Commit,
                payload: make_commit_bytes(
                    tree_base,
                    vec![missing_parent],
                    "shallow base commit\n",
                    1_700_000_000,
                ),
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &shallow_base, None)
        .unwrap();
    fs::write(
        repo.common_dir().join("shallow"),
        format!("{}\n", shallow_base.to_hex()),
    )
    .unwrap();
    drop(repo);

    // Sync worktree/index to main
    assert_ok(
        &run_arks(&repo_dir, &["reset", "--hard", "HEAD"], &[]),
        "reset --hard",
    );

    // Create feature branch with one commit
    assert_ok(
        &run_arks(&repo_dir, &["checkout", "-b", "feature"], &[]),
        "checkout -b feature",
    );
    fs::write(repo_dir.join("feat.txt"), "feature line\n").unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "feat.txt"], &[]), "add feat");
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "feat: add feature file"], &[]),
        "commit feat",
    );

    // 1. rev-list --count, rev-list --merges, rev-list main..HEAD
    let count = assert_ok(
        &run_arks(&repo_dir, &["rev-list", "--count", "HEAD"], &[]),
        "rev-list --count",
    );
    assert_eq!(count.trim(), "2");

    let merges = assert_ok(
        &run_arks(&repo_dir, &["rev-list", "--merges", "main..HEAD"], &[]),
        "rev-list --merges",
    );
    assert_eq!(merges.trim(), "");

    let range = assert_ok(
        &run_arks(&repo_dir, &["rev-list", "main..HEAD"], &[]),
        "rev-list main..HEAD",
    );
    assert_eq!(range.lines().count(), 1);

    // 2. 3-dot symmetric diff main...HEAD
    let diff_names = assert_ok(
        &run_arks(&repo_dir, &["diff", "--name-only", "main...HEAD"], &[]),
        "diff main...HEAD",
    );
    assert_eq!(diff_names.trim(), "feat.txt");

    // 3. show -s --format=%P on shallow commit is empty, while cat-file -p keeps raw parent
    let show_parents = assert_ok(
        &run_arks(
            &repo_dir,
            &["show", "-s", "--format=%P", &shallow_base.to_hex()],
            &[],
        ),
        "show -s --format=%P shallow",
    );
    assert_eq!(show_parents.trim(), "");

    let raw_cat = assert_ok(
        &run_arks(&repo_dir, &["cat-file", "-p", &shallow_base.to_hex()], &[]),
        "cat-file -p shallow",
    );
    assert!(raw_cat.contains(&format!("parent {}", missing_parent.to_hex())));

    // 4. blame across shallow boundary succeeds
    let blame_out = assert_ok(
        &run_arks(&repo_dir, &["blame", "file.txt"], &[]),
        "blame file.txt",
    );
    assert!(blame_out.contains("alpha"));

    // 5. Advance main on a disjoint file and rebase feature onto main cleanly
    assert_ok(
        &run_arks(&repo_dir, &["checkout", "main"], &[]),
        "checkout main",
    );
    fs::write(repo_dir.join("main_only.txt"), "main update\n").unwrap();
    assert_ok(
        &run_arks(&repo_dir, &["add", "main_only.txt"], &[]),
        "add main_only",
    );
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "chore: advance main"], &[]),
        "commit main",
    );
    assert_ok(
        &run_arks(&repo_dir, &["checkout", "feature"], &[]),
        "checkout feature",
    );
    assert_ok(
        &run_arks(&repo_dir, &["rebase", "main"], &[]),
        "rebase main",
    );
    assert!(repo_dir.join("main_only.txt").is_file());
    assert!(repo_dir.join("feat.txt").is_file());
}

#[test]
fn smart_http_fetch_refspec_insteadof_extra_header_and_scoped_credential() {
    let tmp = TempDir::new().unwrap();
    let seed = tmp.path().join("seed");
    let bare = tmp.path().join("mirror.git");
    fs::create_dir_all(&seed).unwrap();
    assert_ok(&run_arks(&seed, &["init", "-b", "v1.0"], &[]), "init seed");
    fs::write(seed.join("README.md"), "# smart http test\n").unwrap();
    assert_ok(&run_arks(&seed, &["add", "README.md"], &[]), "add readme");
    assert_ok(
        &run_arks(&seed, &["commit", "-m", "chore: initial"], &[]),
        "commit seed",
    );
    assert_ok(
        &run_arks(
            tmp.path(),
            &[
                "clone",
                "--bare",
                seed.to_str().unwrap(),
                bare.to_str().unwrap(),
            ],
            &[],
        ),
        "clone bare",
    );

    let port = pick_port();
    let listen = format!("127.0.0.1:{port}");
    let _srv = ChildGuard(
        Command::new(arks_bin())
            .args([
                "serve-http",
                "--listen",
                &listen,
                "--basic-auth",
                "maint:secret123",
                bare.to_str().unwrap(),
            ])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn serve-http"),
    );
    wait_port(port);

    // Plant a global config with a github.com-scoped gh helper (matching `gh auth setup-git`)
    // to prove it does NOT fire against http://127.0.0.1:<port>.
    let global_cfg = tmp.path().join("global.gitconfig");
    fs::write(
        &global_cfg,
        "[credential \"https://github.com\"]\n\thelper = !/usr/bin/gh auth git-credential\n",
    )
    .unwrap();
    let global_env = [("GIT_CONFIG_GLOBAL", global_cfg.to_str().unwrap())];

    let auth_url = format!("http://maint:secret123@{listen}/mirror.git");
    let plain_url = format!("http://{listen}/mirror.git");
    let clone_dir = tmp.path().join("client");

    assert_ok(
        &run_arks(
            tmp.path(),
            &["clone", &auth_url, clone_dir.to_str().unwrap()],
            &global_env,
        ),
        "smart-http clone",
    );

    // 1. Explicit +<src>:<dst> fetch refspec over Smart HTTP
    assert_ok(
        &run_arks(
            &clone_dir,
            &[
                "fetch",
                "origin",
                "+refs/heads/v1.0:refs/remotes/origin/v1.0",
            ],
            &global_env,
        ),
        "smart-http fetch +refspec",
    );
    let fetch_head = fs::read_to_string(clone_dir.join(".git/FETCH_HEAD")).unwrap();
    assert!(
        fetch_head.contains("branch 'v1.0'"),
        "FETCH_HEAD: {fetch_head}"
    );

    // 2. url.<base>.insteadOf rewrite on ls-remote
    let base_key = format!("url.http://maint:secret123@{listen}/.insteadOf");
    assert_ok(
        &run_arks(
            &clone_dir,
            &["config", &base_key, "arks-alias://"],
            &global_env,
        ),
        "config insteadOf",
    );
    let ls_alias = assert_ok(
        &run_arks(
            &clone_dir,
            &["ls-remote", "--heads", "arks-alias://mirror.git"],
            &global_env,
        ),
        "ls-remote via insteadOf",
    );
    assert!(
        ls_alias.contains("refs/heads/v1.0"),
        "ls-remote: {ls_alias}"
    );

    // 3. -c http.extraHeader Authorization against Basic-Auth-protected server
    //    with unrelated [credential "https://github.com"] helper present.
    let basic = base64::engine::general_purpose::STANDARD.encode("maint:secret123");
    let hdr_opt = format!("http.extraHeader=Authorization: Basic {basic}");
    let ls_hdr = assert_ok(
        &run_arks(
            &clone_dir,
            &["-c", &hdr_opt, "ls-remote", "--heads", &plain_url],
            &global_env,
        ),
        "ls-remote via -c http.extraHeader",
    );
    assert!(
        ls_hdr.contains("refs/heads/v1.0"),
        "ls-remote hdr: {ls_hdr}"
    );

    // 4. hub-hosts.json + Windows/POSIX `!gh auth git-credential` helper in global config
    //    resolves in-process without spawning `gh.exe`.
    let hosts_file = tmp.path().join("hub-hosts.json");
    fs::write(
        &hosts_file,
        format!(
            r#"{{
  "hosts": {{
    "{listen}": {{
      "active": "maint",
      "accounts": {{
        "maint": {{ "token": "secret123", "git_protocol": "https" }}
      }}
    }}
  }}
}}"#
        ),
    )
    .unwrap();
    let gh_cred_cfg = tmp.path().join("gh-cred.gitconfig");
    fs::write(
        &gh_cred_cfg,
        format!(
            "[credential \"http://{listen}\"]\n\thelper = !'C:\\\\Program Files\\\\GitHub CLI\\\\gh.exe' auth git-credential\n"
        ),
    )
    .unwrap();
    let bridge_env = [
        ("GIT_CONFIG_GLOBAL", gh_cred_cfg.to_str().unwrap()),
        ("ARKS_HUB_HOSTS_FILE", hosts_file.to_str().unwrap()),
        ("GIT_TERMINAL_PROMPT", "0"),
    ];
    let ls_bang = assert_ok(
        &run_arks(
            &clone_dir,
            &["ls-remote", "--heads", &plain_url],
            &bridge_env,
        ),
        "ls-remote via in-process !gh auth git-credential",
    );
    assert!(
        ls_bang.contains("refs/heads/v1.0"),
        "ls-remote bang: {ls_bang}"
    );

    // 5. Fallback via hub-hosts.json when no credential.helper is configured at all.
    let empty_cfg = tmp.path().join("empty.gitconfig");
    fs::write(&empty_cfg, "").unwrap();
    let fallback_env = [
        ("GIT_CONFIG_GLOBAL", empty_cfg.to_str().unwrap()),
        ("ARKS_HUB_HOSTS_FILE", hosts_file.to_str().unwrap()),
        ("GIT_TERMINAL_PROMPT", "0"),
    ];
    let ls_fallback = assert_ok(
        &run_arks(
            &clone_dir,
            &["ls-remote", "--heads", &plain_url],
            &fallback_env,
        ),
        "ls-remote via hub-hosts.json fallback",
    );
    assert!(
        ls_fallback.contains("refs/heads/v1.0"),
        "ls-remote fallback: {ls_fallback}"
    );

    // 6. `arks auth git-credential get` speaks the git-credential wire format from hub-hosts.json.
    let mut cred_cmd = Command::new(arks_bin());
    cred_cmd
        .args(["auth", "git-credential", "get"])
        .current_dir(&clone_dir)
        .env("ARKS_HUB_HOSTS_FILE", &hosts_file)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = cred_cmd.spawn().expect("spawn auth git-credential");
    child
        .stdin
        .take()
        .unwrap()
        .write_all(format!("protocol=http\nhost={listen}\n\n").as_bytes())
        .unwrap();
    let cred_out = child.wait_with_output().unwrap();
    assert_ok(&cred_out, "arks auth git-credential get");
    let cred_stdout = String::from_utf8_lossy(&cred_out.stdout);
    assert!(
        cred_stdout.contains("username=maint") && cred_stdout.contains("password=secret123"),
        "cred stdout: {cred_stdout}"
    );
}

#[test]
fn bundle_create_verify_unbundle_on_shallow_repository() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("shallow-bundle");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");

    let mut repo = Repository::open(repo_dir.join(".git")).unwrap();
    let blob_base = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject {
                kind: ObjectKind::Blob,
                payload: b"shallow base\n".to_vec(),
            },
        )
        .unwrap();
    let tree_base = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject {
                kind: ObjectKind::Tree,
                payload: Tree::new(vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "base.txt".into(),
                    oid: blob_base,
                }])
                .unwrap()
                .encode()
                .unwrap(),
            },
        )
        .unwrap();
    let missing_parent = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
    let shallow_base = repo
        .store_mut()
        .put(
            ObjectFormat::Sha1,
            &RawObject {
                kind: ObjectKind::Commit,
                payload: make_commit_bytes(
                    tree_base,
                    vec![missing_parent],
                    "base: shallow boundary\n",
                    1_700_000_000,
                ),
            },
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &shallow_base, None)
        .unwrap();
    fs::write(
        repo.common_dir().join("shallow"),
        format!("{}\n", shallow_base.to_hex()),
    )
    .unwrap();
    drop(repo);

    assert_ok(
        &run_arks(&repo_dir, &["reset", "--hard", "HEAD"], &[]),
        "reset --hard",
    );
    assert_ok(
        &run_arks(&repo_dir, &["checkout", "-b", "feature"], &[]),
        "checkout -b feature",
    );
    fs::write(repo_dir.join("feat.txt"), "bundle payload\n").unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "feat.txt"], &[]), "add feat");
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "feat: bundle tip"], &[]),
        "commit feat",
    );
    let feat_oid = assert_ok(
        &run_arks(&repo_dir, &["rev-parse", "HEAD"], &[]),
        "rev-parse HEAD",
    );
    let feat_oid = feat_oid.trim().to_string();

    // 1. Range bundle anchored at the shallow boundary commit (`main..feature`).
    let range_bundle = tmp.path().join("range.bundle");
    let range_str = range_bundle.to_string_lossy().to_string();
    assert_ok(
        &run_arks(
            &repo_dir,
            &["bundle", "create", &range_str, "main..feature"],
            &[],
        ),
        "bundle create main..feature",
    );
    let verify_range = assert_ok(
        &run_arks(&repo_dir, &["bundle", "verify", &range_str], &[]),
        "bundle verify range",
    );
    assert!(
        verify_range.contains(&shallow_base.to_hex()),
        "range bundle verify should list shallow prerequisite: {verify_range}"
    );
    assert!(
        verify_range.contains("refs/heads/feature"),
        "range bundle verify should list feature ref: {verify_range}"
    );

    // 2. Full bundle (`HEAD`) including the shallow boundary commit itself.
    let full_bundle = tmp.path().join("full.bundle");
    let full_str = full_bundle.to_string_lossy().to_string();
    assert_ok(
        &run_arks(&repo_dir, &["bundle", "create", &full_str, "HEAD"], &[]),
        "bundle create HEAD",
    );
    let verify_full = assert_ok(
        &run_arks(&repo_dir, &["bundle", "verify", &full_str], &[]),
        "bundle verify full",
    );
    assert!(
        verify_full.contains("complete history"),
        "full bundle verify should record complete history: {verify_full}"
    );

    // 3. Unbundle full bundle into a brand-new empty repo and inspect the tip commit.
    let target_dir = tmp.path().join("unbundle-target");
    fs::create_dir_all(&target_dir).unwrap();
    assert_ok(
        &run_arks(&target_dir, &["init", "-b", "main"], &[]),
        "init target",
    );
    let unbundled = assert_ok(
        &run_arks(&target_dir, &["bundle", "unbundle", &full_str], &[]),
        "bundle unbundle full",
    );
    assert!(
        unbundled.contains(&feat_oid),
        "unbundle output should list tip oid: {unbundled}"
    );
    let tip_msg = assert_ok(
        &run_arks(&target_dir, &["show", "-s", "--format=%s", &feat_oid], &[]),
        "show unbundled tip",
    );
    assert_eq!(tip_msg.trim(), "feat: bundle tip");
}

#[test]
fn log_follow_tracks_exact_and_inexact_renames_across_history() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("follow-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");

    // c1: add a.txt (by Alice)
    fs::write(
        repo_dir.join("a.txt"),
        "line1\nline2\nline3\nline4\nline5\n",
    )
    .unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "a.txt"], &[]), "add a");
    assert_ok(
        &run_arks(
            &repo_dir,
            &["commit", "-m", "c1 add a"],
            &[
                ("GIT_AUTHOR_NAME", "Alice"),
                ("GIT_AUTHOR_EMAIL", "alice@example.com"),
            ],
        ),
        "commit c1",
    );

    // c2: edit a.txt (by Bob)
    fs::write(
        repo_dir.join("a.txt"),
        "line1\nline2\nline3\nline4\nline5\nline6\n",
    )
    .unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "a.txt"], &[]), "add a2");
    assert_ok(
        &run_arks(
            &repo_dir,
            &["commit", "-m", "c2 edit a"],
            &[
                ("GIT_AUTHOR_NAME", "Bob"),
                ("GIT_AUTHOR_EMAIL", "bob@example.com"),
            ],
        ),
        "commit c2",
    );

    // c3: exact rename a.txt -> sub/b.txt (by Bob)
    fs::create_dir_all(repo_dir.join("sub")).unwrap();
    assert_ok(
        &run_arks(&repo_dir, &["mv", "a.txt", "sub/b.txt"], &[]),
        "mv a -> sub/b",
    );
    assert_ok(
        &run_arks(
            &repo_dir,
            &["commit", "-m", "c3 mv a to sub/b"],
            &[
                ("GIT_AUTHOR_NAME", "Bob"),
                ("GIT_AUTHOR_EMAIL", "bob@example.com"),
            ],
        ),
        "commit c3",
    );

    // c4: unrelated commit (must NOT appear in --follow output)
    fs::write(repo_dir.join("unrelated.txt"), "noise\n").unwrap();
    assert_ok(
        &run_arks(&repo_dir, &["add", "unrelated.txt"], &[]),
        "add unrelated",
    );
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "c4 unrelated"], &[]),
        "commit c4",
    );

    // c5: similarity rename + edit sub/b.txt -> c.txt (by Alice)
    fs::remove_file(repo_dir.join("sub/b.txt")).unwrap();
    fs::write(
        repo_dir.join("c.txt"),
        "line1\nline2\nline3\nline4\nline5\nline6\nline7\n",
    )
    .unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "-A"], &[]), "add -A");
    assert_ok(
        &run_arks(
            &repo_dir,
            &["commit", "-m", "c5 mv+edit sub/b to c"],
            &[
                ("GIT_AUTHOR_NAME", "Alice"),
                ("GIT_AUTHOR_EMAIL", "alice@example.com"),
            ],
        ),
        "commit c5",
    );

    // 1. `--follow --oneline` follows both renames and skips c4 unrelated.
    let oneline = assert_ok(
        &run_arks(
            &repo_dir,
            &["log", "--follow", "--format=%s", "--", "c.txt"],
            &[],
        ),
        "log --follow --format=%s",
    );
    let subjects: Vec<&str> = oneline.lines().collect();
    assert_eq!(
        subjects,
        vec![
            "c5 mv+edit sub/b to c",
            "c3 mv a to sub/b",
            "c2 edit a",
            "c1 add a",
        ]
    );

    // 2. `--follow --name-status` renders rename pairs and historical names accurately.
    let name_status = assert_ok(
        &run_arks(
            &repo_dir,
            &[
                "log",
                "--follow",
                "--name-status",
                "--format=%s",
                "--",
                "c.txt",
            ],
            &[],
        ),
        "log --follow --name-status",
    );
    assert!(
        name_status.contains("sub/b.txt\tc.txt"),
        "missing similarity rename status: {name_status}"
    );
    assert!(
        name_status.contains("R100\ta.txt\tsub/b.txt"),
        "missing exact rename status: {name_status}"
    );
    assert!(
        name_status.contains("M\ta.txt") && name_status.contains("A\ta.txt"),
        "missing pre-rename path status: {name_status}"
    );

    // 3. `--follow --author=Alice` still tracks through Bob's c3 rename to find Alice's c1!
    let alice = assert_ok(
        &run_arks(
            &repo_dir,
            &[
                "log",
                "--follow",
                "--author=Alice",
                "--format=%s",
                "--",
                "c.txt",
            ],
            &[],
        ),
        "log --follow --author=Alice",
    );
    let alice_subjects: Vec<&str> = alice.lines().collect();
    assert_eq!(alice_subjects, vec!["c5 mv+edit sub/b to c", "c1 add a"]);

    // 4. `--follow --reverse -n 2` honors slicing and reverse ordering.
    let rev_lim = assert_ok(
        &run_arks(
            &repo_dir,
            &[
                "log",
                "--follow",
                "--reverse",
                "-n",
                "2",
                "--format=%s",
                "--",
                "c.txt",
            ],
            &[],
        ),
        "log --follow --reverse -n 2",
    );
    let rev_subjects: Vec<&str> = rev_lim.lines().collect();
    assert_eq!(
        rev_subjects,
        vec!["c3 mv a to sub/b", "c5 mv+edit sub/b to c"]
    );
}

#[test]
fn racy_git_same_size_rapid_overwrite_detected_by_status_diff_and_commit_a() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("racy-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");

    fs::write(repo_dir.join("data.txt"), "val=0000\n").unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "data.txt"], &[]), "add init");
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "init"], &[]),
        "commit init",
    );

    // Perform 12 back-to-back exact-same-size overwrites (9 bytes each) without
    // sleeping so multiple iterations land inside the same filesystem mtime tick
    // as `.git/index`. `status`, `diff`, and `commit -am` must never miss any edit.
    for i in 1..=12u32 {
        let payload = format!("val={i:04}\n");
        assert_eq!(payload.len(), 9);
        fs::write(repo_dir.join("data.txt"), &payload).unwrap();

        let st = assert_ok(
            &run_arks(&repo_dir, &["status", "--porcelain"], &[]),
            &format!("status iter {i}"),
        );
        assert!(
            st.contains("M data.txt"),
            "iter {i}: status missed same-size racy overwrite: {st:?}"
        );

        let df = assert_ok(
            &run_arks(&repo_dir, &["diff", "--name-only"], &[]),
            &format!("diff iter {i}"),
        );
        assert_eq!(
            df.trim(),
            "data.txt",
            "iter {i}: diff missed same-size racy overwrite"
        );

        assert_ok(
            &run_arks(
                &repo_dir,
                &["commit", "-am", &format!("update {i:04}")],
                &[],
            ),
            &format!("commit -am iter {i}"),
        );
    }

    let count = assert_ok(
        &run_arks(&repo_dir, &["rev-list", "--count", "HEAD"], &[]),
        "rev-list --count",
    );
    assert_eq!(count.trim(), "13");
}

#[test]
fn sparse_checkout_init_cone_applies_immediately_and_preserves_dirty() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("sparse-init-repo");
    fs::create_dir_all(repo_dir.join("apps/web")).unwrap();
    fs::create_dir_all(repo_dir.join("libs/core")).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");

    fs::write(repo_dir.join("README.md"), "# monorepo\n").unwrap();
    fs::write(repo_dir.join("apps/web/index.txt"), "web v1\n").unwrap();
    fs::write(repo_dir.join("libs/core/core.txt"), "core v1\n").unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "."], &[]), "add");
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "init"], &[]),
        "commit",
    );

    // Local dirty edit in libs/core must not be clobbered on init --cone.
    fs::write(repo_dir.join("libs/core/core.txt"), "core dirty\n").unwrap();

    assert_ok(
        &run_arks(&repo_dir, &["sparse-checkout", "init", "--cone"], &[]),
        "sparse-checkout init --cone",
    );
    assert!(repo_dir.join("README.md").is_file(), "root file kept");
    assert!(
        !repo_dir.join("apps/web/index.txt").exists(),
        "clean subdir file must be pruned immediately by init --cone"
    );
    assert!(
        !repo_dir.join("apps").exists(),
        "empty parent dir must be pruned immediately by init --cone"
    );
    assert_eq!(
        fs::read_to_string(repo_dir.join("libs/core/core.txt")).unwrap(),
        "core dirty\n",
        "dirty subdir file must be preserved"
    );

    // Clean the dirty file, select apps/web, then re-run init --cone and ensure
    // existing cone patterns are preserved rather than wiped.
    fs::write(repo_dir.join("libs/core/core.txt"), "core v1\n").unwrap();
    assert_ok(
        &run_arks(&repo_dir, &["sparse-checkout", "set", "apps/web"], &[]),
        "sparse-checkout set apps/web",
    );
    assert!(repo_dir.join("apps/web/index.txt").is_file());
    assert!(!repo_dir.join("libs/core/core.txt").exists());

    assert_ok(
        &run_arks(&repo_dir, &["sparse-checkout", "init", "--cone"], &[]),
        "re-run sparse-checkout init --cone",
    );
    assert!(
        repo_dir.join("apps/web/index.txt").is_file(),
        "re-running init --cone must preserve existing cone patterns"
    );
    assert!(!repo_dir.join("libs/core/core.txt").exists());

    assert_ok(
        &run_arks(&repo_dir, &["sparse-checkout", "disable"], &[]),
        "sparse-checkout disable",
    );
    assert!(repo_dir.join("libs/core/core.txt").is_file());
}

#[test]
fn log_and_show_signature_displays_verification_and_honors_config() {
    let tmp = TempDir::new().unwrap();
    let key_dir = tmp.path().join("keys");
    fs::create_dir_all(&key_dir).unwrap();
    let priv_key = key_dir.join("id_ed25519");
    let pub_key = key_dir.join("id_ed25519.pub");

    // Skip cleanly only if ssh-keygen -Y sign/verify is unavailable on the host.
    let keygen = Command::new("ssh-keygen")
        .args([
            "-q",
            "-t",
            "ed25519",
            "-N",
            "",
            "-C",
            "test@example.com",
            "-f",
        ])
        .arg(&priv_key)
        .output();
    let Ok(kg_out) = keygen else { return };
    if !kg_out.status.success() || !pub_key.is_file() {
        return;
    }

    let pub_line = fs::read_to_string(&pub_key).unwrap();
    let allowed = key_dir.join("allowed_signers");
    fs::write(
        &allowed,
        format!("test@example.com namespaces=\"git\" {}\n", pub_line.trim()),
    )
    .unwrap();

    let repo_dir = tmp.path().join("sig-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");
    let priv_cfg = priv_key.to_string_lossy().replace('\\', "/");
    let allowed_cfg = allowed.to_string_lossy().replace('\\', "/");
    for (k, v) in [
        ("gpg.format", "ssh"),
        ("user.signingKey", priv_cfg.as_str()),
        ("gpg.ssh.allowedSignersFile", allowed_cfg.as_str()),
    ] {
        assert_ok(
            &run_arks(&repo_dir, &["config", k, v], &[]),
            &format!("config {k}"),
        );
    }

    // Commit 1: unsigned
    fs::write(repo_dir.join("u.txt"), "unsigned\n").unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "u.txt"], &[]), "add u");
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "unsigned commit"], &[]),
        "commit unsigned",
    );

    // Commit 2: SSH-signed
    fs::write(repo_dir.join("s.txt"), "signed\n").unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "s.txt"], &[]), "add s");
    let cm_s = run_arks(&repo_dir, &["commit", "-S", "-m", "signed commit"], &[]);
    if !cm_s.status.success() {
        // Older OpenSSH without `-Y sign` on some platforms: skip gracefully.
        return;
    }

    // 1. `log --show-signature -1` prints Good signature line right after commit line.
    let log_sig = assert_ok(
        &run_arks(&repo_dir, &["log", "--show-signature", "-1"], &[]),
        "log --show-signature -1",
    );
    assert!(
        log_sig.contains("Good \"git\" signature") || log_sig.to_ascii_lowercase().contains("good"),
        "expected Good signature in log --show-signature:\n{log_sig}"
    );

    // 2. `show --show-signature -s HEAD` prints Good signature line.
    let show_sig = assert_ok(
        &run_arks(&repo_dir, &["show", "--show-signature", "-s", "HEAD"], &[]),
        "show --show-signature -s HEAD",
    );
    assert!(
        show_sig.contains("Good \"git\" signature")
            || show_sig.to_ascii_lowercase().contains("good"),
        "expected Good signature in show --show-signature:\n{show_sig}"
    );

    // 3. Unsigned commit under `--show-signature` succeeds with no spurious signature line.
    let log_unsigned = assert_ok(
        &run_arks(&repo_dir, &["log", "--show-signature", "-1", "HEAD~1"], &[]),
        "log --show-signature HEAD~1",
    );
    assert!(
        !log_unsigned.to_ascii_lowercase().contains("signature"),
        "unsigned commit should not emit signature status:\n{log_unsigned}"
    );

    // 4. `log.showSignature = true` enables signature output by default; `--no-show-signature` suppresses it.
    assert_ok(
        &run_arks(&repo_dir, &["config", "log.showSignature", "true"], &[]),
        "config log.showSignature true",
    );
    let log_cfg_on = assert_ok(
        &run_arks(&repo_dir, &["log", "-1"], &[]),
        "log -1 with log.showSignature=true",
    );
    assert!(
        log_cfg_on.to_ascii_lowercase().contains("signature"),
        "expected signature with log.showSignature=true:\n{log_cfg_on}"
    );
    let log_cfg_off = assert_ok(
        &run_arks(&repo_dir, &["log", "--no-show-signature", "-1"], &[]),
        "log --no-show-signature -1",
    );
    assert!(
        !log_cfg_off.to_ascii_lowercase().contains("signature"),
        "--no-show-signature must suppress output:\n{log_cfg_off}"
    );

    // 5. Missing allowedSignersFile prints diagnostic inline without failing `log --show-signature`.
    let missing_allowed = key_dir
        .join("does_not_exist")
        .to_string_lossy()
        .replace('\\', "/");
    assert_ok(
        &run_arks(
            &repo_dir,
            &["config", "gpg.ssh.allowedSignersFile", &missing_allowed],
            &[],
        ),
        "config missing allowedSignersFile",
    );
    let log_err_inline = assert_ok(
        &run_arks(&repo_dir, &["log", "--show-signature", "-1"], &[]),
        "log --show-signature with missing allowedSignersFile",
    );
    assert!(
        log_err_inline.contains("allowedSignersFile"),
        "expected inline verification diagnostic:\n{log_err_inline}"
    );
}

#[test]
fn cross_worktree_durable_lease_shared_via_common_dir_and_json_output() {
    let tmp = TempDir::new().unwrap();
    let main_wt = tmp.path().join("main-wt");
    let wt0 = tmp.path().join("wt0");
    let wt1 = tmp.path().join("wt1");
    let wt2 = tmp.path().join("wt2");
    fs::create_dir_all(&main_wt).unwrap();

    assert_ok(&run_arks(&main_wt, &["init", "-b", "main"], &[]), "init");
    fs::write(main_wt.join("README.md"), "seed\n").unwrap();
    assert_ok(&run_arks(&main_wt, &["add", "README.md"], &[]), "add seed");
    assert_ok(
        &run_arks(&main_wt, &["commit", "-m", "chore: seed"], &[]),
        "commit seed",
    );
    for (branch, dir) in [("lane-0", &wt0), ("lane-1", &wt1), ("lane-2", &wt2)] {
        assert_ok(
            &run_arks(
                &main_wt,
                &[
                    "worktree",
                    "add",
                    "-b",
                    branch,
                    dir.to_str().unwrap(),
                    "HEAD",
                ],
                &[],
            ),
            &format!("worktree add {branch}"),
        );
    }

    // 1. Grant from wt0 with --json (matching LEASE_HELP)
    let grant_out = assert_ok(
        &run_arks(
            &wt0,
            &[
                "lease",
                "grant",
                "lane:pack-d:hotfile",
                "--holder",
                "agent-wt0",
                "--ttl-secs",
                "60",
                "--json",
            ],
            &[("ARKS_PERSONALITY", "arks")],
        ),
        "lease grant --json from wt0",
    );
    let grant_json: serde_json::Value = serde_json::from_str(&grant_out).expect("valid grant json");
    assert_eq!(grant_json["status"], "granted");
    assert_eq!(grant_json["resource_id"], "lane:pack-d:hotfile");
    assert_eq!(grant_json["holder"], "agent-wt0");

    // 2. Contending grant from sibling linked worktree wt1 MUST fail closed!
    let contend = run_arks(
        &wt1,
        &[
            "lease",
            "grant",
            "lane:pack-d:hotfile",
            "--holder",
            "agent-wt1",
            "--ttl-secs",
            "60",
        ],
        &[("ARKS_PERSONALITY", "arks")],
    );
    assert!(
        !contend.status.success(),
        "wt1 must not bypass active lease held by wt0"
    );

    // 3. Inspect from sibling linked worktree wt2 sees wt0's active lease
    let inspect_out = assert_ok(
        &run_arks(
            &wt2,
            &["lease", "inspect", "--json"],
            &[("ARKS_PERSONALITY", "arks")],
        ),
        "lease inspect --json from wt2",
    );
    assert!(
        inspect_out.contains("lane:pack-d:hotfile") && inspect_out.contains("agent-wt0"),
        "wt2 inspect must show wt0 lease:\n{inspect_out}"
    );

    // 4. Release with --json from wt0, then wt1 can acquire
    let rel_out = assert_ok(
        &run_arks(
            &wt0,
            &[
                "lease",
                "release",
                "lane:pack-d:hotfile",
                "--holder",
                "agent-wt0",
                "--json",
            ],
            &[("ARKS_PERSONALITY", "arks")],
        ),
        "lease release --json from wt0",
    );
    let rel_json: serde_json::Value = serde_json::from_str(&rel_out).expect("valid release json");
    assert_eq!(rel_json["status"], "released");

    assert_ok(
        &run_arks(
            &wt1,
            &[
                "lease",
                "grant",
                "lane:pack-d:hotfile",
                "--holder",
                "agent-wt1",
                "--ttl-secs",
                "60",
            ],
            &[("ARKS_PERSONALITY", "arks")],
        ),
        "lease grant from wt1 after release",
    );
}

#[cfg(unix)]
#[test]
fn symlink_add_commit_status_and_restore_preserve_120000_mode() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("sym-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");
    fs::write(repo_dir.join("README.md"), "# target\n").unwrap();
    fs::write(repo_dir.join("other.txt"), "other\n").unwrap();
    assert_ok(
        &run_arks(&repo_dir, &["add", "README.md", "other.txt"], &[]),
        "add base",
    );
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "chore: base"], &[]),
        "commit base",
    );

    let sym = repo_dir.join("link_to_readme");
    std::os::unix::fs::symlink("README.md", &sym).unwrap();
    assert_ok(
        &run_arks(&repo_dir, &["add", "link_to_readme"], &[]),
        "add symlink",
    );
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "feat: add symlink"], &[]),
        "commit symlink",
    );

    let ls_tree = assert_ok(
        &run_arks(&repo_dir, &["ls-tree", "HEAD", "link_to_readme"], &[]),
        "ls-tree symlink",
    );
    assert!(
        ls_tree.starts_with("120000 blob "),
        "expected 120000 blob entry, got: {ls_tree:?}"
    );

    // Retarget symlink and verify status + restore preserve symlink without clobbering target
    fs::remove_file(&sym).unwrap();
    std::os::unix::fs::symlink("other.txt", &sym).unwrap();
    let st = assert_ok(
        &run_arks(&repo_dir, &["status", "--porcelain=v1"], &[]),
        "status retargeted symlink",
    );
    assert!(
        st.contains(" M link_to_readme"),
        "expected retargeted symlink in status, got: {st:?}"
    );

    assert_ok(
        &run_arks(&repo_dir, &["restore", "link_to_readme"], &[]),
        "restore symlink",
    );
    assert!(sym.is_symlink(), "restore must preserve symlink type");
    assert_eq!(
        fs::read_link(&sym).unwrap().to_str().unwrap(),
        "README.md",
        "restore must revert symlink target"
    );
    assert_eq!(
        fs::read_to_string(repo_dir.join("other.txt")).unwrap(),
        "other\n",
        "restore must not overwrite previous symlink target"
    );
}

#[cfg(unix)]
#[test]
fn status_detects_staged_and_worktree_filemode_changes() {
    use std::os::unix::fs::PermissionsExt;

    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("mode-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");

    let script = repo_dir.join("run.sh");
    fs::write(&script, "#!/bin/sh\necho ok\n").unwrap();
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755)).unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "run.sh"], &[]), "add run.sh");
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "feat: add script"], &[]),
        "commit run.sh",
    );

    // 1. update-index --chmod=-x changes index mode to 100644 while worktree stays 0755 -> MM
    assert_ok(
        &run_arks(&repo_dir, &["update-index", "--chmod=-x", "run.sh"], &[]),
        "update-index --chmod=-x",
    );
    let st_both = assert_ok(
        &run_arks(&repo_dir, &["status", "--porcelain=v1", "run.sh"], &[]),
        "status MM",
    );
    assert_eq!(st_both.trim_end(), "MM run.sh");

    // 2. Commit staged mode drop -> worktree still 0755 vs HEAD/index 100644 -> " M run.sh"
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "chore: drop exec bit"], &[]),
        "commit chmod=-x",
    );
    let st_wt = assert_ok(
        &run_arks(&repo_dir, &["status", "--porcelain=v1", "run.sh"], &[]),
        "status M",
    );
    assert_eq!(st_wt.trim_end(), " M run.sh");

    // 3. core.fileMode=false suppresses worktree exec-bit diff
    assert_ok(
        &run_arks(&repo_dir, &["config", "core.fileMode", "false"], &[]),
        "config core.fileMode false",
    );
    let st_ignored = assert_ok(
        &run_arks(&repo_dir, &["status", "--porcelain=v1", "run.sh"], &[]),
        "status fileMode=false",
    );
    assert_eq!(st_ignored.trim(), "");
}

#[test]
fn gitattributes_crlf_lf_binary_checkin_status_and_checkout() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("attr-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");
    assert_ok(
        &run_arks(&repo_dir, &["config", "core.autocrlf", "false"], &[]),
        "config core.autocrlf false",
    );

    fs::write(
        repo_dir.join(".gitattributes"),
        "* text=auto\n*.win text eol=crlf\n*.lf text eol=lf\n*.bin binary\n",
    )
    .unwrap();
    let bin_bytes: &[u8] = b"\x00\x01\r\n\xff\xfe";
    fs::write(repo_dir.join("sample.win"), b"win1\r\nwin2\r\n").unwrap();
    fs::write(repo_dir.join("sample.lf"), b"lf1\r\nlf2\r\n").unwrap();
    fs::write(repo_dir.join("sample.bin"), bin_bytes).unwrap();

    assert_ok(
        &run_arks(
            &repo_dir,
            &[
                "add",
                ".gitattributes",
                "sample.win",
                "sample.lf",
                "sample.bin",
            ],
            &[],
        ),
        "add gitattributes fixtures",
    );
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "feat: gitattributes"], &[]),
        "commit gitattributes fixtures",
    );

    // 1. Check stored blobs directly via arks cat-file -p
    let lf_blob = run_arks(&repo_dir, &["cat-file", "-p", "HEAD:sample.lf"], &[]);
    assert!(lf_blob.status.success());
    assert_eq!(lf_blob.stdout, b"lf1\nlf2\n");

    let win_blob = run_arks(&repo_dir, &["cat-file", "-p", "HEAD:sample.win"], &[]);
    assert!(win_blob.status.success());
    assert_eq!(win_blob.stdout, b"win1\nwin2\n");

    let bin_blob = run_arks(&repo_dir, &["cat-file", "-p", "HEAD:sample.bin"], &[]);
    assert!(bin_blob.status.success());
    assert_eq!(bin_blob.stdout, bin_bytes);

    // 2. Status immediately after commit is clean
    let st_clean = assert_ok(
        &run_arks(&repo_dir, &["status", "--porcelain=v1"], &[]),
        "status clean after checkin",
    );
    assert_eq!(st_clean.trim(), "");

    // 3. Delete worktree files and restore via checkout --: eol=crlf -> CRLF, eol=lf -> LF, binary -> exact
    for name in ["sample.win", "sample.lf", "sample.bin"] {
        fs::remove_file(repo_dir.join(name)).unwrap();
    }
    assert_ok(
        &run_arks(
            &repo_dir,
            &["checkout", "--", "sample.win", "sample.lf", "sample.bin"],
            &[],
        ),
        "checkout -- eol files",
    );
    assert_eq!(
        fs::read(repo_dir.join("sample.win")).unwrap(),
        b"win1\r\nwin2\r\n"
    );
    assert_eq!(fs::read(repo_dir.join("sample.lf")).unwrap(), b"lf1\nlf2\n");
    assert_eq!(fs::read(repo_dir.join("sample.bin")).unwrap(), bin_bytes);

    // 4. Status stays clean even after checkout materializes CRLF for sample.win
    let st_after = assert_ok(
        &run_arks(&repo_dir, &["status", "--porcelain=v1"], &[]),
        "status clean after checkout",
    );
    assert_eq!(st_after.trim(), "");
}

#[test]
fn core_abbrev_config_and_explicit_overrides_across_rev_parse_log_branch() {
    let tmp = TempDir::new().unwrap();
    let repo_dir = tmp.path().join("abbrev-repo");
    fs::create_dir_all(&repo_dir).unwrap();
    assert_ok(&run_arks(&repo_dir, &["init", "-b", "main"], &[]), "init");
    fs::write(repo_dir.join("a.txt"), "hello\n").unwrap();
    assert_ok(&run_arks(&repo_dir, &["add", "a.txt"], &[]), "add a");
    assert_ok(
        &run_arks(&repo_dir, &["commit", "-m", "chore: seed"], &[]),
        "commit seed",
    );
    let full = assert_ok(
        &run_arks(&repo_dir, &["rev-parse", "HEAD"], &[]),
        "full oid",
    );
    let full = full.trim();
    assert_eq!(full.len(), 40);

    // 1. Default auto on tiny repo -> 7 chars
    let rp_auto = assert_ok(
        &run_arks(&repo_dir, &["rev-parse", "--short", "HEAD"], &[]),
        "rev-parse --short auto",
    );
    assert_eq!(rp_auto.trim(), &full[..7]);

    // 2. core.abbrev = 10 applies to rev-parse --short, log --oneline, log --format=%h, rev-list, branch -v
    assert_ok(
        &run_arks(&repo_dir, &["config", "core.abbrev", "10"], &[]),
        "config core.abbrev 10",
    );
    let rp_10 = assert_ok(
        &run_arks(&repo_dir, &["rev-parse", "--short", "HEAD"], &[]),
        "rev-parse --short core.abbrev=10",
    );
    assert_eq!(rp_10.trim(), &full[..10]);

    let log_10 = assert_ok(
        &run_arks(&repo_dir, &["log", "--oneline", "-1"], &[]),
        "log --oneline core.abbrev=10",
    );
    assert!(
        log_10.starts_with(&format!("{} ", &full[..10])),
        "got: {log_10:?}"
    );

    let fmt_10 = assert_ok(
        &run_arks(&repo_dir, &["log", "-1", "--format=%h"], &[]),
        "log --format=%h core.abbrev=10",
    );
    assert_eq!(fmt_10.trim(), &full[..10]);

    let br_10 = assert_ok(
        &run_arks(&repo_dir, &["branch", "-v"], &[]),
        "branch -v core.abbrev=10",
    );
    assert!(br_10.contains(&full[..10]), "got: {br_10:?}");

    // 3. Explicit --short=6 / --abbrev=6 overrides core.abbrev
    let rp_6 = assert_ok(
        &run_arks(&repo_dir, &["rev-parse", "--short=6", "HEAD"], &[]),
        "rev-parse --short=6",
    );
    assert_eq!(rp_6.trim(), &full[..6]);

    // 4. core.abbrev = no emits full 40-char hash
    assert_ok(
        &run_arks(&repo_dir, &["config", "core.abbrev", "no"], &[]),
        "config core.abbrev no",
    );
    let rp_no = assert_ok(
        &run_arks(&repo_dir, &["rev-parse", "--short", "HEAD"], &[]),
        "rev-parse --short core.abbrev=no",
    );
    assert_eq!(rp_no.trim(), full);
}
