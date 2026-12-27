//! PR 3 End-to-End Server, Plain-Remote, and Mixed-Team Zero-Coercion Suite (`G51`–`G53`).
//!
//! Covers:
//! - **G51 (`arks serve` & `arks daemon` & `arks-hub`):**
//!   - Internal `refs/arks/*` isolation across HTTP v1, Protocol v2, dumb HTTP, WebDAV, and `git://` daemon
//!   - External `git push` creation/deletion of `refs/arks/*` rejected fail-closed
//!   - Unified `RefUpdateGate`: branch protection (`require_attestation`, `block_delete`, `block_force_push`),
//!     forged attestation rejection, and concurrent stock `git push` vs `push --onto`
//!   - OD-1 zero-sidecar guarantee on classic bare repos across Web UI and Kinetic REST API
//!   - Multi-repo `--root` + `--basic-auth` enforcement + `data-api-prefix` + `/api/v1/repos/{o}/{r}/kinetic/*`
//!   - Cross-origin mutating Smart HTTP write rejection (`Origin != Host` -> 403)
//!   - Non-bare local `arks ui` CSRF guard + `denyCurrentBranch` clean worktree+index sync vs dirty 409
//!   - `arks-hub` revoked `local-dev-token` fail-closed (`SEC-01`) over live HTTP
//! - **G52 (Plain External Git Remote & Real GitHub/GitLab Forge Protocol):**
//!   - Plain bare Git remote (no `arks serve`): `clone --profile`, `fetch`, `push`, `push --mirror` (0 `refs/arks/*`)
//!   - Mock GitHub REST v3 stacked PR `submit` (headers, cascading bases)
//! - **G53 (Mixed-Team Zero-Coercion Collaboration):**
//!   - Kinetic developer (`change-id-trailer = never`) + pure stock `git` teammate who reviews, adds a commit,
//!     and squash-merges bottom change without any `Arks-Change-Id` trailer -> Kinetic developer runs `fetch` +
//!     `stack sync` -> detects squash via tree patch fingerprint, restacks remaining change cleanly onto new trunk,
//!     syncs colocated `HEAD` + `.git/index` (`git status --porcelain` empty), and passes `git fsck --full --strict`.

mod own_server;

use arks_kinetic::{ChangeUid, KineticCommitSpec, KineticStore, Visibility};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_remote::{PushOntoClientRequest, build_pack_for_commits, encode_pack_b64, push_onto_http};
use arks_repo::Repository;
use arks_server::{
    BasicAuthConfig, DaemonOptions, ServeHttpOptions, ServiceTable, basic_authorization_header,
    generate_local_ui_csrf_token, init_bare_repo, local_kinetic_ui_page_handler,
    spawn_loopback_daemon, spawn_loopback_with_opts, web_ui_page_handler,
};
use arks_store::ObjectStore;
use std::fs;
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Barrier, Mutex};
use std::thread;
use std::time::{Duration, Instant};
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
        .env("GIT_AUTHOR_EMAIL", "interop@example.invalid")
        .env("GIT_COMMITTER_NAME", "Interop Tester")
        .env("GIT_COMMITTER_EMAIL", "interop@example.invalid")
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

fn http_raw(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> (u16, String, String) {
    let mut s = {
        let mut last_err = None;
        let mut conn = None;
        for _ in 0..400 {
            match TcpStream::connect(addr) {
                Ok(stream) => {
                    conn = Some(stream);
                    break;
                }
                Err(e) if e.kind() == std::io::ErrorKind::ConnectionRefused => {
                    last_err = Some(e);
                    thread::sleep(std::time::Duration::from_millis(15));
                }
                Err(e) => panic!("connect loopback: {e:?}"),
            }
        }
        conn.unwrap_or_else(|| panic!("connect loopback after retries: {last_err:?}"))
    };
    let mut req = format!("{method} {path} HTTP/1.1\r\nHost: {addr}\r\n");
    let mut has_len = false;
    for (k, v) in headers {
        if k.eq_ignore_ascii_case("Content-Length") {
            has_len = true;
        }
        req.push_str(&format!("{k}: {v}\r\n"));
    }
    if !has_len {
        req.push_str(&format!("Content-Length: {}\r\n", body.len()));
    }
    req.push_str("Connection: close\r\n\r\n");
    s.write_all(req.as_bytes()).expect("write headers");
    if !body.is_empty() {
        s.write_all(body).expect("write body");
    }
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).expect("read response");
    let text = String::from_utf8_lossy(&raw).into_owned();
    let (hdrs, resp_body) = text.split_once("\r\n\r\n").unwrap_or((&text, ""));
    let status = hdrs
        .lines()
        .next()
        .and_then(|l| l.split_whitespace().nth(1))
        .and_then(|c| c.parse::<u16>().ok())
        .unwrap_or(0);
    (status, hdrs.to_string(), resp_body.to_string())
}

fn test_sig(name: &str, ts: i64) -> Signature {
    Signature {
        name: name.to_string(),
        email: format!("{name}@example.invalid"),
        timestamp: ts,
        timezone: "+0000".to_string(),
    }
}

fn put_commit(
    repo: &mut Repository,
    parents: Vec<Oid>,
    files: &[(&str, &[u8])],
    msg: &str,
    ts: i64,
) -> Oid {
    let fmt = repo.object_format();
    let mut entries = Vec::with_capacity(files.len());
    for (name, content) in files {
        let blob = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Blob, content.to_vec()))
            .expect("put blob");
        entries.push(TreeEntry {
            mode: TreeMode::File,
            name: (*name).to_string(),
            oid: blob,
        });
    }
    entries.sort_by(|a, b| a.name.cmp(&b.name));
    let tree_bytes = Tree { entries }.encode().expect("encode tree");
    let tree = repo
        .store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Tree, tree_bytes))
        .expect("put tree");
    let commit = Commit {
        tree,
        parents,
        author: test_sig("interop", ts),
        committer: test_sig("interop", ts),
        gpgsig: None,
        message: format!("{msg}\n"),
    };
    let commit_bytes = commit.encode().expect("encode commit");
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Commit, commit_bytes))
        .expect("put commit")
}

#[test]
fn g51_wire_refs_isolation_and_external_arks_ref_rejection() {
    if !has_stock_git() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let bare = init_bare_repo(tmp.path(), "srv", "Server test repo").expect("init bare");

    let mut repo = Repository::open(&bare).expect("open bare");
    let c1 = put_commit(
        &mut repo,
        vec![],
        &[("README.md", b"# Server\n")],
        "init",
        1_700_000_001,
    );
    repo.refs_mut()
        .update("refs/heads/main", &c1, None)
        .unwrap();
    repo.refs_mut()
        .set_symbolic("HEAD", "refs/heads/main")
        .unwrap();
    // Seed internal refs that MUST NEVER leak over Git wire protocols.
    repo.refs_mut()
        .update("refs/arks/keep/internal1", &c1, None)
        .unwrap();
    repo.refs_mut()
        .update("refs/arks/leases/session1", &c1, None)
        .unwrap();
    arks_server::update_server_info(&repo).unwrap();

    // 1. Spawn arks serve HTTP (with Web UI) + arks daemon (`git://`).
    let (addr, stop, handle) = spawn_loopback_with_opts(
        bare.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&bare)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    let (daemon_addr, daemon_stop, daemon_handle) = spawn_loopback_daemon(DaemonOptions {
        base_path: Some(tmp.path().to_path_buf()),
        export_all: true,
        services: ServiceTable::default(),
        ..DaemonOptions::default()
    })
    .unwrap();

    let url = format!("http://{addr}/");

    // 2. Protocol v1, v2, dumb HTTP, and git:// daemon must all hide `refs/arks/*`.
    let v1_out = ok(
        run_git(tmp.path(), &["-c", "protocol.version=1", "ls-remote", &url]),
        "git ls-remote v1",
    );
    assert!(
        v1_out.contains("refs/heads/main"),
        "v1 missing main: {v1_out}"
    );
    assert!(
        !v1_out.contains("refs/arks/"),
        "v1 leaked refs/arks/: {v1_out}"
    );

    let v2_out = ok(
        run_git(tmp.path(), &["-c", "protocol.version=2", "ls-remote", &url]),
        "git ls-remote v2",
    );
    assert!(
        v2_out.contains("refs/heads/main"),
        "v2 missing main: {v2_out}"
    );
    assert!(
        !v2_out.contains("refs/arks/"),
        "v2 leaked refs/arks/: {v2_out}"
    );

    let (st_dumb, _, body_dumb) = http_raw(addr, "GET", "/info/refs", &[], &[]);
    assert_eq!(st_dumb, 200);
    assert!(body_dumb.contains("refs/heads/main"));
    assert!(
        !body_dumb.contains("refs/arks/"),
        "dumb info/refs leaked refs/arks/: {body_dumb}"
    );

    let (st_loose, _, _) = http_raw(addr, "GET", "/refs/arks/keep/internal1", &[], &[]);
    assert_eq!(st_loose, 404, "dumb loose ref GET must hide refs/arks/*");

    let (st_dav, _, _) = http_raw(
        addr,
        "PUT",
        "/refs/arks/keep/injected",
        &[],
        format!("{}\n", c1.to_hex()).as_bytes(),
    );
    assert_eq!(st_dav, 403, "WebDAV PUT on refs/arks/* must return 403");

    let daemon_url = format!("git://{daemon_addr}/srv.git");
    let daemon_ls = ok(
        run_git(tmp.path(), &["ls-remote", &daemon_url]),
        "git ls-remote git://",
    );
    assert!(daemon_ls.contains("refs/heads/main"));
    assert!(
        !daemon_ls.contains("refs/arks/"),
        "git:// daemon leaked refs/arks/: {daemon_ls}"
    );

    // 3. External stock `git push` creating or deleting `refs/arks/*` must fail closed.
    let cli_dir = tmp.path().join("client");
    ok(
        run_git(tmp.path(), &["clone", &url, cli_dir.to_str().unwrap()]),
        "git clone",
    );
    let push_create = run_git(
        &cli_dir,
        &["push", "origin", "HEAD:refs/arks/keep/injected"],
    );
    assert!(
        !push_create.status.success(),
        "external git push creating refs/arks/* must be rejected"
    );
    let push_delete = run_git(&cli_dir, &["push", "origin", ":refs/arks/keep/internal1"]);
    assert!(
        !push_delete.status.success(),
        "external git push deleting refs/arks/* must be rejected"
    );

    let verify_repo = Repository::open(&bare).unwrap();
    assert!(
        verify_repo
            .refs()
            .resolve("refs/arks/keep/injected")
            .is_err()
    );
    assert_eq!(
        verify_repo.refs().resolve("refs/arks/keep/internal1").ok(),
        Some(c1)
    );

    daemon_stop.store(true, Ordering::SeqCst);
    let _ = daemon_handle.join();
    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn g51_concurrent_git_push_vs_push_onto_and_ref_gate_parity() {
    if !has_stock_git() {
        return;
    }
    let tmp = TempDir::new().unwrap();
    let bare = init_bare_repo(tmp.path(), "gated", "Gated repo").expect("init bare");

    let mut repo = Repository::open(&bare).expect("open bare");
    let c1 = put_commit(
        &mut repo,
        vec![],
        &[("base.txt", b"base\n")],
        "base",
        1_700_000_100,
    );
    repo.refs_mut()
        .update("refs/heads/main", &c1, None)
        .unwrap();
    repo.refs_mut()
        .set_symbolic("HEAD", "refs/heads/main")
        .unwrap();

    let (addr, stop, handle) = spawn_loopback_with_opts(
        bare.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&bare)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();
    let url = format!("http://{addr}/");

    // 1. Configure branch rule requiring attestation on `main`.
    let (st_rule, _, _) = http_raw(
        addr,
        "POST",
        "/settings/branches",
        &[("Content-Type", "application/x-www-form-urlencoded")],
        b"pattern=main&block_force_push=1&block_delete=1&require_attestation=1",
    );
    assert_eq!(st_rule, 303);

    // Clone via stock git and prepare a new commit `c2`.
    let cli = tmp.path().join("cli");
    ok(
        run_git(tmp.path(), &["clone", &url, cli.to_str().unwrap()]),
        "git clone",
    );
    ok(
        run_git(&cli, &["config", "user.name", "Tester"]),
        "cfg name",
    );
    ok(
        run_git(&cli, &["config", "user.email", "tester@example.invalid"]),
        "cfg email",
    );
    fs::write(cli.join("feature.txt"), "attested feature\n").unwrap();
    ok(run_git(&cli, &["add", "feature.txt"]), "git add");
    ok(
        run_git(&cli, &["commit", "-m", "feat: attested"]),
        "git commit",
    );

    // Push to main WITHOUT attestation -> rejected by RefUpdateGate / receive-pack!
    let unattested_push = run_git(&cli, &["push", "origin", "main"]);
    assert!(
        !unattested_push.status.success(),
        "unattested stock git push to protected main must be rejected"
    );

    // Push commit first to a staging branch so commit exists in server ODB, then test attestation checks.
    ok(
        run_git(&cli, &["push", "origin", "HEAD:refs/heads/staging"]),
        "push staging",
    );
    let c2_hex = ok(run_git(&cli, &["rev-parse", "HEAD"]), "rev-parse")
        .trim()
        .to_string();
    let c2_tree = ok(
        run_git(&cli, &["rev-parse", "HEAD^{tree}"]),
        "rev-parse tree",
    )
    .trim()
    .to_string();

    // Forged tree_oid attestation must be rejected (400).
    let forged_body = serde_json::json!({
        "change_uid": ChangeUid::generate().to_base32(),
        "commit_oid": c2_hex,
        "tree_oid": "0000000000000000000000000000000000000000",
        "policy_id": "ci-unit",
        "command": ["cargo", "test"],
        "exit_code": 0,
        "stdout": "ok"
    })
    .to_string();
    let (st_forged, _, _) = http_raw(
        addr,
        "POST",
        "/api/v1/kinetic/attest",
        &[("Content-Type", "application/json")],
        forged_body.as_bytes(),
    );
    assert_eq!(
        st_forged, 400,
        "forged tree_oid attestation must be rejected"
    );

    // Valid attestation referencing true commit + commit.tree succeeds.
    let valid_body = serde_json::json!({
        "change_uid": ChangeUid::generate().to_base32(),
        "commit_oid": c2_hex,
        "tree_oid": c2_tree,
        "policy_id": "ci-unit",
        "command": ["cargo", "test"],
        "exit_code": 0,
        "stdout": "passed"
    })
    .to_string();
    let (st_att, _, att_resp) = http_raw(
        addr,
        "POST",
        "/api/v1/kinetic/attest",
        &[("Content-Type", "application/json")],
        valid_body.as_bytes(),
    );
    assert!(
        st_att == 200 || st_att == 201,
        "valid attest failed ({st_att}): {att_resp}"
    );

    // Now stock git push to protected `main` succeeds!
    ok(
        run_git(&cli, &["push", "origin", "main"]),
        "attested git push to main",
    );

    // Remove the attestation rule before concurrent race test.
    let (st_del_rule, _, _) = http_raw(addr, "POST", "/settings/branches/main/delete", &[], &[]);
    assert_eq!(st_del_rule, 303);

    // 2. Concurrent stock `git push` + `arks push --onto` serialization (zero lost updates, fsck clean).
    let cur_main = Repository::open(&bare)
        .unwrap()
        .refs()
        .resolve("refs/heads/main")
        .unwrap();
    let workers = 6usize;
    let barrier = Arc::new(Barrier::new(workers));
    let mut handles = Vec::new();
    for i in 0..workers {
        let bar = Arc::clone(&barrier);
        let url_c = url.clone();
        let tmp_parent = tmp.path().to_path_buf();
        handles.push(thread::spawn(move || {
            if i % 2 == 0 {
                // Kinetic `push_onto_http` onto `refs/heads/main` with disjoint file `k_{i}.txt`.
                let clone_dir = tmp_parent.join(format!("k_clone_{i}"));
                ok(
                    run_git(&tmp_parent, &["clone", &url_c, clone_dir.to_str().unwrap()]),
                    "clone",
                );
                let mut crepo = Repository::open(clone_dir.join(".git")).unwrap();
                let kstore = KineticStore::open(crepo.common_dir()).unwrap();
                let cur_tree = Commit::decode(&crepo.get_object(&cur_main).unwrap().payload)
                    .unwrap()
                    .tree;
                let fmt = crepo.object_format();
                let blob = crepo
                    .store_mut()
                    .put(
                        fmt,
                        &RawObject::new(ObjectKind::Blob, format!("kinetic-{i}\n").into_bytes()),
                    )
                    .unwrap();
                let base_tree_raw = crepo.get_object(&cur_tree).unwrap();
                let mut entries = Tree::decode(&base_tree_raw.payload, crepo.oid_kind())
                    .unwrap()
                    .entries;
                entries.push(TreeEntry {
                    mode: TreeMode::File,
                    name: format!("k_{i}.txt"),
                    oid: blob,
                });
                entries.sort_by(|a, b| a.name.cmp(&b.name));
                let tree_bytes = Tree { entries }.encode().unwrap();
                let new_tree = crepo
                    .store_mut()
                    .put(fmt, &RawObject::new(ObjectKind::Tree, tree_bytes))
                    .unwrap();
                let uid = ChangeUid::generate();
                let (new_c, env) = kstore
                    .create_kinetic_commit(
                        &mut crepo,
                        KineticCommitSpec {
                            tree_oid: new_tree,
                            parents: vec![cur_main],
                            author: test_sig(&format!("agent-{i}"), 1_700_000_200 + i as i64),
                            committer: test_sig(&format!("agent-{i}"), 1_700_000_200 + i as i64),
                            message: format!("kinetic change {i}\n"),
                            change_uid: uid,
                            predecessors: Vec::new(),
                            visibility: Visibility::Public,
                            conflict_manifest: None,
                            provenance: None,
                            emit_change_id_trailer: true,
                        },
                    )
                    .unwrap();
                let pack = build_pack_for_commits(&crepo, &[new_c], &[cur_main]).unwrap();
                let req = PushOntoClientRequest {
                    target_ref: "refs/heads/main".into(),
                    old_base_oid: Some(cur_main.to_hex()),
                    commit_oids: vec![new_c.to_hex()],
                    pack_b64: encode_pack_b64(&pack),
                    actor: Some(format!("agent-{i}")),
                    envelopes: vec![env],
                    allow_conflicts: false,
                };
                bar.wait();
                let (status, resp) = push_onto_http(&url_c, &req, None).expect("push_onto_http");
                assert!(
                    status == 200 && resp.ok,
                    "concurrent push_onto worker {i} failed (HTTP {status}): {resp:?}"
                );
            } else {
                // Pure stock `git push` creating distinct branch `refs/heads/git-worker-{i}`.
                let wdir = tmp_parent.join(format!("g_worker_{i}"));
                ok(
                    run_git(&tmp_parent, &["clone", &url_c, wdir.to_str().unwrap()]),
                    "git clone",
                );
                ok(
                    run_git(&wdir, &["config", "user.name", "Git Worker"]),
                    "cfg name",
                );
                ok(
                    run_git(
                        &wdir,
                        &["config", "user.email", "gitworker@example.invalid"],
                    ),
                    "cfg email",
                );
                ok(
                    run_git(&wdir, &["checkout", "-b", &format!("git-worker-{i}")]),
                    "checkout -b",
                );
                fs::write(wdir.join(format!("g_{i}.txt")), format!("git-{i}\n")).unwrap();
                ok(run_git(&wdir, &["add", "."]), "git add");
                ok(
                    run_git(&wdir, &["commit", "-m", &format!("git commit {i}")]),
                    "git commit",
                );
                bar.wait();
                ok(
                    run_git(&wdir, &["push", "origin", &format!("git-worker-{i}")]),
                    "concurrent stock git push",
                );
            }
        }));
    }
    for h in handles {
        h.join().expect("worker join");
    }

    // Verify all 3 kinetic files exist on `main`, all 3 git branches exist, and `git fsck` is clean.
    let verify_clone = tmp.path().join("verify_after_race");
    ok(
        run_git(tmp.path(), &["clone", &url, verify_clone.to_str().unwrap()]),
        "clone after race",
    );
    for i in [0usize, 2, 4] {
        assert!(
            verify_clone.join(format!("k_{i}.txt")).exists(),
            "lost kinetic push_onto commit k_{i}.txt"
        );
    }
    let srv_repo = Repository::open(&bare).unwrap();
    for i in [1usize, 3, 5] {
        assert!(
            srv_repo
                .refs()
                .resolve(&format!("refs/heads/git-worker-{i}"))
                .is_ok(),
            "lost stock git branch git-worker-{i}"
        );
    }
    ok(
        run_git(&bare, &["fsck", "--full", "--strict"]),
        "server bare fsck",
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn g51_classic_repo_od1_zero_sidecar_multirepo_and_non_bare_ui_safety() {
    if !has_stock_git() {
        return;
    }
    let tmp = TempDir::new().unwrap();

    // 1. OD-1 zero-sidecar check on classic bare repository.
    let classic = init_bare_repo(tmp.path(), "classic", "Classic bare repo").unwrap();
    let mut crepo = Repository::open(&classic).unwrap();
    let c1 = put_commit(
        &mut crepo,
        vec![],
        &[("hello.txt", b"classic\n")],
        "classic init",
        1_700_000_300,
    );
    crepo
        .refs_mut()
        .update("refs/heads/main", &c1, None)
        .unwrap();
    crepo
        .refs_mut()
        .set_symbolic("HEAD", "refs/heads/main")
        .unwrap();
    assert!(!classic.join("arks").join("v2").exists());

    let (c_addr, c_stop, c_handle) = spawn_loopback_with_opts(
        classic.clone(),
        ServeHttpOptions {
            pages: Some(web_ui_page_handler(&classic)),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    for path in [
        "/graph",
        "/stacks",
        "/agents/topology",
        "/api/v1/kinetic/graph",
        "/api/v1/kinetic/topology",
        "/api/v1/kinetic/attest",
        "/api/v1/kinetic/stacks",
        "/api/v1/kinetic/badges",
        "/api/v1/kinetic/fabric/list",
    ] {
        let (st, _, _) = http_raw(c_addr, "GET", path, &[], &[]);
        assert_eq!(st, 200, "classic repo GET {path} returned {st}");
    }
    assert!(
        !classic.join("arks").join("kinetic").exists() && !classic.join("arks").join("v2").exists(),
        "OD-1 violation: read-only Kinetic UI/API GET created .git/arks/kinetic/ on classic repo"
    );

    // Cross-origin mutating Smart HTTP write must be rejected with 403 (`INT-S03`).
    let (st_xorigin, _, _) = http_raw(
        c_addr,
        "POST",
        "/git-receive-pack",
        &[("Origin", "https://evil.example.invalid")],
        b"0000",
    );
    assert_eq!(
        st_xorigin, 403,
        "cross-origin git-receive-pack must return 403"
    );

    c_stop.store(true, Ordering::SeqCst);
    let _ = c_handle.join();

    // 2. Multi-repo `--root` + `--basic-auth` + `/graph` `data-api-prefix` + `/api/v1/repos/{o}/{r}/kinetic/*`.
    let root = tmp.path().join("multiroot");
    let acme_dir = root.join("acme");
    fs::create_dir_all(&acme_dir).unwrap();
    let sub_repo = init_bare_repo(&acme_dir, "demo", "Demo repo").unwrap();
    let mut srepo = Repository::open(&sub_repo).unwrap();
    let sc1 = put_commit(
        &mut srepo,
        vec![],
        &[("a.txt", b"ok\n")],
        "demo",
        1_700_000_310,
    );
    srepo
        .refs_mut()
        .update("refs/heads/main", &sc1, None)
        .unwrap();
    srepo
        .refs_mut()
        .set_symbolic("HEAD", "refs/heads/main")
        .unwrap();

    let (m_addr, m_stop, m_handle) = spawn_loopback_with_opts(
        root.clone(),
        ServeHttpOptions {
            pages: Some(arks_server::web_ui::multi_repo_page_handler_opts(
                &root, false, false, false,
            )),
            multi_repo_root: true,
            basic_auth: Some(BasicAuthConfig::single("ops", "secret123")),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    let (st_health, _, _) = http_raw(m_addr, "GET", "/healthz", &[], &[]);
    assert_eq!(st_health, 200, "/healthz must bypass basic_auth");
    let (st_unauth, _, _) = http_raw(m_addr, "GET", "/acme/demo/graph", &[], &[]);
    assert_eq!(st_unauth, 401, "basic_auth must gate multi-repo Web UI");

    let auth_hdr = basic_authorization_header("ops", "secret123");
    let (st_graph, _, graph_html) = http_raw(
        m_addr,
        "GET",
        "/acme/demo/graph",
        &[("Authorization", &auth_hdr)],
        &[],
    );
    assert_eq!(st_graph, 200);
    assert!(
        graph_html.contains("data-api-prefix=\"/acme/demo\""),
        "multi-repo /graph must rewrite data-api-prefix: {graph_html}"
    );
    let (st_kapi, _, kapi_body) = http_raw(
        m_addr,
        "GET",
        "/api/v1/repos/acme/demo/kinetic/graph",
        &[("Authorization", &auth_hdr)],
        &[],
    );
    assert_eq!(st_kapi, 200, "multi-repo kinetic API failed: {kapi_body}");
    assert!(
        kapi_body.contains("\"nodes\""),
        "unexpected kinetic graph json: {kapi_body}"
    );

    m_stop.store(true, Ordering::SeqCst);
    let _ = m_handle.join();

    // 3. Non-bare local `arks ui`: CSRF guard + `denyCurrentBranch` dirty 409 vs clean worktree+index sync.
    let local_wt = tmp.path().join("local_wt");
    fs::create_dir_all(&local_wt).unwrap();
    ok(run_git(&local_wt, &["init", "-b", "main"]), "git init");
    ok(
        run_git(&local_wt, &["config", "user.name", "Local User"]),
        "cfg name",
    );
    ok(
        run_git(
            &local_wt,
            &["config", "user.email", "local@example.invalid"],
        ),
        "cfg email",
    );
    fs::write(local_wt.join("f.txt"), "v1\n").unwrap();
    ok(run_git(&local_wt, &["add", "f.txt"]), "git add");
    ok(run_git(&local_wt, &["commit", "-m", "v1"]), "git commit v1");
    ok(
        run_arks(&local_wt, &["kinetic", "enable"]),
        "kinetic enable",
    );
    fs::write(local_wt.join("f.txt"), "v2\n").unwrap();
    ok(run_git(&local_wt, &["add", "f.txt"]), "git add v2");
    ok(run_git(&local_wt, &["commit", "-m", "v2"]), "git commit v2");
    ok(run_arks(&local_wt, &["sl"]), "reconcile v2 into kinetic");

    let csrf = generate_local_ui_csrf_token();
    let local_git_dir = local_wt.join(".git");
    let (u_addr, u_stop, u_handle) = spawn_loopback_with_opts(
        local_git_dir.clone(),
        ServeHttpOptions {
            pages: Some(local_kinetic_ui_page_handler(&local_git_dir, csrf.clone())),
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();

    // Missing CSRF header must be rejected with 403.
    let (st_no_csrf, _, _) = http_raw(
        u_addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[("Content-Type", "application/json")],
        b"{\"steps\":1}",
    );
    assert_eq!(
        st_no_csrf, 403,
        "local kinetic UI mutation without CSRF must return 403"
    );

    let undo_body = serde_json::json!({ "steps": 1, "_csrf": csrf }).to_string();

    // Dirty working tree must fail closed with 409 on non-bare checked-out branch undo.
    fs::write(local_wt.join("f.txt"), "uncommitted dirty edit\n").unwrap();
    let (st_dirty, _, dirty_body) = http_raw(
        u_addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[("Content-Type", "application/json")],
        undo_body.as_bytes(),
    );
    assert_eq!(
        st_dirty, 409,
        "dirty worktree undo must fail closed with 409: {dirty_body}"
    );

    // Clean working tree -> undo succeeds AND syncs BOTH worktree AND `.git/index` (zero dirty status!).
    ok(
        run_git(&local_wt, &["checkout", "--", "f.txt"]),
        "restore clean worktree",
    );
    let (st_clean, _, clean_body) = http_raw(
        u_addr,
        "POST",
        "/api/v1/kinetic/graph/undo",
        &[("Content-Type", "application/json")],
        undo_body.as_bytes(),
    );
    assert_eq!(st_clean, 200, "clean worktree undo failed: {clean_body}");
    let porcelain = ok(
        run_git(&local_wt, &["status", "--porcelain"]),
        "git status after ui undo",
    );
    assert!(
        porcelain.trim().is_empty(),
        "non-bare local UI undo must keep worktree and .git/index synced; got:\n{porcelain}"
    );

    u_stop.store(true, Ordering::SeqCst);
    let _ = u_handle.join();

    // 4. `arks-hub` SEC-01 revoked `local-dev-token` fail-closed over live HTTP.
    let hub_root = tmp.path().join("hub_store");
    fs::create_dir_all(&hub_root).unwrap();
    let (boot_addr, boot_stop, boot_handle) = forge_api(&hub_root);
    let _ = http_raw(boot_addr, "GET", "/healthz", &[], &[]);
    boot_stop.store(true, Ordering::SeqCst);
    let _ = boot_handle.join();

    // Rotate db.json tokens to revoke `local-dev-token`.
    let db_path = hub_root.join("db.json");
    let mut db_val: serde_json::Value =
        serde_json::from_str(&fs::read_to_string(&db_path).unwrap()).unwrap();
    db_val["tokens"] = serde_json::json!(["rotated-secret-token"]);
    fs::write(&db_path, serde_json::to_string_pretty(&db_val).unwrap()).unwrap();

    let (hub_addr, hub_stop, hub_handle) = forge_api(&hub_root);
    let (st_revoked, _, _) = http_raw(
        hub_addr,
        "GET",
        "/user",
        &[("Authorization", "token local-dev-token")],
        &[],
    );
    assert_eq!(
        st_revoked, 401,
        "SEC-01: revoked local-dev-token must be rejected with 401"
    );
    let (st_valid, _, _) = http_raw(
        hub_addr,
        "GET",
        "/user",
        &[("Authorization", "token rotated-secret-token")],
        &[],
    );
    assert_eq!(st_valid, 200, "rotated active token must succeed");
    hub_stop.store(true, Ordering::SeqCst);
    let _ = hub_handle.join();
}

/// A forge API on a port of its own: the address, the flag that stops it and its thread.
///
/// Another program can take a free port before the server binds it. Then, and only then, the
/// server is started again. Only a server that has its port empties `rebind_desired`, and the
/// address there is the one it has.
fn forge_api(
    data: &Path,
) -> (
    SocketAddr,
    Arc<AtomicBool>,
    thread::JoinHandle<Result<(), String>>,
) {
    for _ in 0..5 {
        let listen = SocketAddr::from(([127, 0, 0, 1], own_server::free_port()));
        let slot = Arc::new(Mutex::new(Some(listen)));
        let (stop, handle) = arks_hub::spawn_forge_api(arks_hub::ForgeServeOptions {
            listen,
            data_dir: data.to_path_buf(),
            rebind_desired: Some(slot.clone()),
            tls: None,
            git_root: None,
            git_url: None,
        })
        .expect("spawn forge api");
        let end = Instant::now() + Duration::from_secs(20);
        while slot.lock().unwrap().is_some() && !handle.is_finished() {
            assert!(Instant::now() < end, "the forge API does not listen");
            thread::sleep(Duration::from_millis(10));
        }
        if slot.lock().unwrap().is_none() {
            return (listen, stop, handle);
        }
        let why = handle.join().unwrap().unwrap_err();
        assert!(own_server::was_lost(listen.port(), &why), "{why}");
    }
    panic!("the forge API lost its port 5 times");
}

#[test]
fn g52_plain_external_git_remote_interop_and_mock_github_stack() {
    if !has_stock_git() {
        return;
    }
    let tmp = TempDir::new().unwrap();

    // 1. Plain stock-Git bare remote (zero arks serve!).
    let remote = tmp.path().join("plain_origin.git");
    ok(
        run_git(tmp.path(), &["init", "--bare", remote.to_str().unwrap()]),
        "git init --bare",
    );
    let seed = tmp.path().join("seed");
    ok(
        run_git(
            tmp.path(),
            &["clone", remote.to_str().unwrap(), seed.to_str().unwrap()],
        ),
        "clone seed",
    );
    ok(run_git(&seed, &["checkout", "-b", "main"]), "checkout main");
    ok(run_git(&seed, &["config", "user.name", "Seed"]), "cfg name");
    ok(
        run_git(&seed, &["config", "user.email", "seed@example.invalid"]),
        "cfg email",
    );
    fs::create_dir_all(seed.join(".arks/profiles")).unwrap();
    fs::write(
        seed.join(".arks/profiles/agent.toml"),
        "include = [\"README.md\"]\n",
    )
    .unwrap();
    fs::write(seed.join("README.md"), "# Plain Remote\n").unwrap();
    fs::write(seed.join("other.txt"), "excluded by sparse profile\n").unwrap();
    ok(run_git(&seed, &["add", "."]), "add");
    ok(
        run_git(&seed, &["commit", "-m", "initial plain commit"]),
        "commit",
    );
    ok(
        run_git(&seed, &["push", "-u", "origin", "main"]),
        "push main",
    );
    ok(
        run_git(&remote, &["symbolic-ref", "HEAD", "refs/heads/main"]),
        "set bare HEAD",
    );

    // 2. `arks clone --profile agent` from plain remote must sync `.git/index` cleanly.
    let agent_clone = tmp.path().join("agent_clone");
    ok(
        run_arks(
            tmp.path(),
            &[
                "clone",
                "--profile",
                "agent",
                remote.to_str().unwrap(),
                agent_clone.to_str().unwrap(),
            ],
        ),
        "arks clone --profile agent",
    );
    let st_after_clone = ok(
        run_git(&agent_clone, &["status", "--porcelain"]),
        "git status after clone --profile",
    );
    assert!(
        st_after_clone.trim().is_empty(),
        "clone --profile must leave clean index: {st_after_clone}"
    );
    ok(
        run_git(&agent_clone, &["fsck", "--full", "--strict"]),
        "clone fsck",
    );

    // 3. Create Kinetic stack locally and push `--mirror` to a plain mirror bare repo -> 0 `refs/arks/*`!
    ok(
        run_arks(&agent_clone, &["kinetic", "enable"]),
        "kinetic enable",
    );
    ok(
        run_arks(&agent_clone, &["draft", "-m", "stack-1"]),
        "draft 1",
    );
    fs::write(agent_clone.join("s1.txt"), "s1\n").unwrap();
    ok(
        run_arks(&agent_clone, &["amend", "-m", "stack-1: add s1"]),
        "amend 1",
    );
    ok(
        run_arks(&agent_clone, &["draft", "-m", "stack-2"]),
        "draft 2",
    );
    fs::write(agent_clone.join("s2.txt"), "s2\n").unwrap();
    ok(
        run_arks(&agent_clone, &["amend", "-m", "stack-2: add s2"]),
        "amend 2",
    );

    let mirror = tmp.path().join("mirror.git");
    ok(
        run_git(tmp.path(), &["init", "--bare", mirror.to_str().unwrap()]),
        "init mirror",
    );
    ok(
        run_arks(
            &agent_clone,
            &["push", "--mirror", mirror.to_str().unwrap()],
        ),
        "arks push --mirror",
    );
    let mirror_refs = ok(
        run_git(tmp.path(), &["ls-remote", mirror.to_str().unwrap()]),
        "ls-remote mirror",
    );
    assert!(mirror_refs.contains("refs/heads/main"));
    assert!(
        !mirror_refs.contains("refs/arks/"),
        "push --mirror leaked internal refs/arks/*: {mirror_refs}"
    );

    // 4. Mock GitHub REST v3 server verifying `arks stack submit --no-push --provider github`
    //    sends proper headers and creates cascading PRs.
    let listener = TcpListener::bind("127.0.0.1:0").unwrap();
    let mock_addr = listener.local_addr().unwrap();
    listener.set_nonblocking(true).unwrap();
    let stop_mock = Arc::new(AtomicBool::new(false));
    let stop_mock_c = Arc::clone(&stop_mock);
    let prs: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
    let prs_c = Arc::clone(&prs);
    let saw_gh_headers = Arc::new(AtomicBool::new(false));
    let saw_gh_headers_c = Arc::clone(&saw_gh_headers);

    let mock_thread = thread::spawn(move || {
        while !stop_mock_c.load(Ordering::SeqCst) {
            match listener.accept() {
                Ok((mut s, _)) => {
                    let _ = s.set_nonblocking(false);
                    let _ = s.set_read_timeout(Some(std::time::Duration::from_secs(5)));
                    let mut raw = Vec::new();
                    let mut tmp_buf = [0u8; 4096];
                    let mut header_end: Option<usize> = None;
                    let mut content_len: usize = 0;
                    while raw.len() < 128 * 1024 {
                        match s.read(&mut tmp_buf) {
                            Ok(0) => break,
                            Ok(n) => {
                                raw.extend_from_slice(&tmp_buf[..n]);
                                if header_end.is_none()
                                    && let Some(pos) = raw.windows(4).position(|w| w == b"\r\n\r\n")
                                {
                                    let end = pos + 4;
                                    header_end = Some(end);
                                    let hdr_str = String::from_utf8_lossy(&raw[..pos]);
                                    for line in hdr_str.lines() {
                                        if let Some((k, v)) = line.split_once(':')
                                            && k.eq_ignore_ascii_case("content-length")
                                        {
                                            content_len = v.trim().parse().unwrap_or(0);
                                        }
                                    }
                                }
                                if let Some(end) = header_end
                                    && raw.len() >= end + content_len
                                {
                                    break;
                                }
                            }
                            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                            Err(_) => break,
                        }
                    }
                    let req = String::from_utf8_lossy(&raw).into_owned();
                    let (hdrs, body) = req.split_once("\r\n\r\n").unwrap_or((&req, ""));
                    let first_line = hdrs.lines().next().unwrap_or("");
                    let mut parts = first_line.split_whitespace();
                    let method = parts.next().unwrap_or("GET");
                    let path = parts.next().unwrap_or("/");
                    if hdrs
                        .to_ascii_lowercase()
                        .contains("application/vnd.github+json")
                        && hdrs
                            .to_ascii_lowercase()
                            .contains("authorization: bearer gh_test_tok")
                    {
                        saw_gh_headers_c.store(true, Ordering::SeqCst);
                    }
                    let (status, resp_json) = if method == "GET" && path.contains("/pulls") {
                        let list = prs_c.lock().unwrap().clone();
                        (200, serde_json::to_string(&list).unwrap())
                    } else if method == "POST" && path.ends_with("/pulls") {
                        let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                        let mut list = prs_c.lock().unwrap();
                        let num = (list.len() as u64) + 1;
                        let pr = serde_json::json!({
                            "number": num,
                            "state": "open",
                            "title": v["title"].as_str().unwrap_or(""),
                            "body": v["body"].as_str().unwrap_or(""),
                            "head": { "ref": v["head"].as_str().unwrap_or("") },
                            "base": { "ref": v["base"].as_str().unwrap_or("") }
                        });
                        list.push(pr.clone());
                        (201, pr.to_string())
                    } else if method == "PATCH" && path.contains("/pulls/") {
                        let v: serde_json::Value = serde_json::from_str(body).unwrap_or_default();
                        let num: u64 = path
                            .rsplit('/')
                            .next()
                            .and_then(|s| s.parse().ok())
                            .unwrap_or(0);
                        let mut list = prs_c.lock().unwrap();
                        if let Some(pr) =
                            list.iter_mut().find(|p| p["number"].as_u64() == Some(num))
                        {
                            if let Some(b) = v["body"].as_str() {
                                pr["body"] = serde_json::Value::String(b.to_string());
                            }
                            if let Some(base) = v["base"].as_str() {
                                pr["base"]["ref"] = serde_json::Value::String(base.to_string());
                            }
                            (200, pr.to_string())
                        } else {
                            (404, "{}".to_string())
                        }
                    } else {
                        (200, "[]".to_string())
                    };
                    let resp = format!(
                        "HTTP/1.1 {status} OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{resp_json}",
                        resp_json.len()
                    );
                    let _ = s.write_all(resp.as_bytes());
                    let _ = s.flush();
                    let _ = s.shutdown(std::net::Shutdown::Write);
                }
                Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                    thread::sleep(std::time::Duration::from_millis(10));
                }
                Err(_) => break,
            }
        }
    });

    let api_base = format!("http://{mock_addr}");
    let sub_out = ok(
        run_arks(
            &agent_clone,
            &[
                "stack",
                "submit",
                "--no-push",
                "--provider",
                "github",
                "--api-base",
                &api_base,
                "--repo",
                "acme/demo",
                "--trunk",
                "main",
                "--token",
                "gh_test_tok",
                "--json",
            ],
        ),
        "arks stack submit mock github",
    );
    let sub_json: serde_json::Value = serde_json::from_str(&sub_out).expect("submit json");
    let items = sub_json["items"].as_array().expect("items array");
    assert_eq!(items.len(), 2, "expected 2 cascading PRs: {sub_out}");
    assert_eq!(items[0]["base_branch"], "main");
    assert_eq!(items[1]["base_branch"], items[0]["branch"]);
    assert!(
        saw_gh_headers.load(Ordering::SeqCst),
        "GitHub REST v3 Accept + Bearer headers must be sent"
    );
    {
        let recorded = prs.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        for pr in recorded.iter() {
            let body = pr["body"].as_str().unwrap_or("");
            assert!(
                body.contains("<!-- arks:meta"),
                "default arks.history.githubPrMeta must embed <!-- arks:meta: {body}"
            );
        }
    }

    // 5. Setting `arks.history.githubPrMeta = off` MUST omit `<!-- arks:meta` from submitted PR bodies.
    prs.lock().unwrap().clear();
    ok(
        run_git(
            &agent_clone,
            &["config", "arks.history.githubPrMeta", "off"],
        ),
        "set arks.history.githubPrMeta=off",
    );
    let sub_off_out = ok(
        run_arks(
            &agent_clone,
            &[
                "stack",
                "submit",
                "--no-push",
                "--provider",
                "github",
                "--api-base",
                &api_base,
                "--repo",
                "acme/demo",
                "--trunk",
                "main",
                "--token",
                "gh_test_tok",
                "--json",
            ],
        ),
        "arks stack submit with githubPrMeta=off",
    );
    let sub_off_json: serde_json::Value =
        serde_json::from_str(&sub_off_out).expect("submit off json");
    assert_eq!(sub_off_json["items"].as_array().map(Vec::len), Some(2));
    {
        let recorded = prs.lock().unwrap();
        assert_eq!(recorded.len(), 2);
        for pr in recorded.iter() {
            let body = pr["body"].as_str().unwrap_or("");
            assert!(
                !body.contains("<!-- arks:meta"),
                "arks.history.githubPrMeta=off MUST omit <!-- arks:meta from PR body: {body}"
            );
        }
    }

    stop_mock.store(true, Ordering::SeqCst);
    let _ = mock_thread.join();
}

#[test]
fn g53_mixed_team_kinetic_dev_and_stock_git_teammate_squash_sync() {
    if !has_stock_git() {
        return;
    }
    let tmp = TempDir::new().unwrap();

    // Central plain stock-Git bare repository (strict corporate repo: no arks serve, no trailers!).
    let origin = tmp.path().join("origin.git");
    ok(
        run_git(tmp.path(), &["init", "--bare", origin.to_str().unwrap()]),
        "init bare origin",
    );

    // Seed initial `main`.
    let seed = tmp.path().join("seed");
    ok(
        run_git(
            tmp.path(),
            &["clone", origin.to_str().unwrap(), seed.to_str().unwrap()],
        ),
        "clone seed",
    );
    ok(run_git(&seed, &["checkout", "-b", "main"]), "checkout main");
    ok(
        run_git(&seed, &["config", "user.name", "Maintainer"]),
        "cfg name",
    );
    ok(
        run_git(&seed, &["config", "user.email", "maint@example.invalid"]),
        "cfg email",
    );
    fs::write(seed.join("base.txt"), "base line\n").unwrap();
    ok(run_git(&seed, &["add", "base.txt"]), "add base");
    ok(
        run_git(&seed, &["commit", "-m", "initial main"]),
        "commit base",
    );
    ok(
        run_git(&seed, &["push", "-u", "origin", "main"]),
        "push main",
    );
    ok(
        run_git(&origin, &["symbolic-ref", "HEAD", "refs/heads/main"]),
        "set bare HEAD",
    );

    // Developer A (Kinetic user with `arks.history.trailer = never`!)
    let dev_a = tmp.path().join("dev_a");
    ok(
        run_git(
            tmp.path(),
            &["clone", origin.to_str().unwrap(), dev_a.to_str().unwrap()],
        ),
        "clone dev_a",
    );
    ok(
        run_git(&dev_a, &["config", "user.name", "Dev A"]),
        "cfg name",
    );
    ok(
        run_git(&dev_a, &["config", "user.email", "deva@example.invalid"]),
        "cfg email",
    );
    ok(
        run_git(&dev_a, &["config", "arks.history.trailer", "never"]),
        "set trailer=never",
    );
    ok(
        run_arks(&dev_a, &["kinetic", "enable"]),
        "dev_a kinetic enable",
    );

    // Dev A creates a 2-change stack (alpha.txt then beta.txt) with ZERO Arks-Change-Id trailers!
    ok(
        run_arks(&dev_a, &["draft", "-m", "feat: add alpha"]),
        "draft alpha",
    );
    fs::write(dev_a.join("alpha.txt"), "alpha content\n").unwrap();
    ok(
        run_arks(&dev_a, &["amend", "-m", "feat: add alpha"]),
        "amend alpha",
    );
    let alpha_oid = ok(run_git(&dev_a, &["rev-parse", "HEAD"]), "alpha oid")
        .trim()
        .to_string();
    let alpha_msg = ok(
        run_git(&dev_a, &["log", "-1", "--format=%B", &alpha_oid]),
        "alpha msg",
    );
    assert!(
        !alpha_msg.contains("Arks-Change-Id:"),
        "arks.history.trailer=never must omit trailer: {alpha_msg}"
    );
    // Push alpha commit as a normal Git branch for pure-git teammate review.
    ok(
        run_git(
            &dev_a,
            &[
                "push",
                "origin",
                &format!("{alpha_oid}:refs/heads/feat-alpha"),
            ],
        ),
        "push feat-alpha",
    );

    ok(
        run_arks(&dev_a, &["draft", "-m", "feat: add beta"]),
        "draft beta",
    );
    fs::write(dev_a.join("beta.txt"), "beta content\n").unwrap();
    ok(
        run_arks(&dev_a, &["amend", "-m", "feat: add beta"]),
        "amend beta",
    );

    // Developer B (100% pure stock `git` user — NO arks!):
    // Adds a teammate commit onto `main`, then squash-merges `feat-alpha` with a totally new commit message!
    let dev_b = tmp.path().join("dev_b");
    ok(
        run_git(
            tmp.path(),
            &["clone", origin.to_str().unwrap(), dev_b.to_str().unwrap()],
        ),
        "clone dev_b",
    );
    ok(
        run_git(&dev_b, &["config", "user.name", "Dev B"]),
        "cfg name",
    );
    ok(
        run_git(&dev_b, &["config", "user.email", "devb@example.invalid"]),
        "cfg email",
    );
    fs::write(dev_b.join("teammate.txt"), "from stock git teammate\n").unwrap();
    ok(run_git(&dev_b, &["add", "teammate.txt"]), "add teammate");
    ok(
        run_git(&dev_b, &["commit", "-m", "chore: teammate update"]),
        "commit teammate",
    );

    ok(
        run_git(&dev_b, &["fetch", "origin", "feat-alpha"]),
        "fetch feat-alpha",
    );
    ok(
        run_git(&dev_b, &["merge", "--squash", "FETCH_HEAD"]),
        "squash merge feat-alpha",
    );
    ok(
        run_git(
            &dev_b,
            &["commit", "-m", "Squashed PR #42 by stock git reviewer"],
        ),
        "commit squashed alpha",
    );
    ok(
        run_git(&dev_b, &["push", "origin", "main"]),
        "push updated main",
    );

    // Developer A fetches updated `origin/main` and runs `arks stack sync --json`!
    ok(run_arks(&dev_a, &["fetch", "origin"]), "dev_a fetch origin");
    let sync_out = ok(
        run_arks(&dev_a, &["stack", "sync", "--trunk", "main", "--json"]),
        "dev_a stack sync",
    );
    let sync_json: serde_json::Value = serde_json::from_str(&sync_out).expect("sync json");
    assert_eq!(
        sync_json["merged_change_uids"].as_array().map(Vec::len),
        Some(1),
        "squashed feat-alpha must be detected by patch fingerprint without trailer: {sync_out}"
    );
    assert_eq!(
        sync_json["restacked_commits"].as_u64(),
        Some(1),
        "feat-beta must be restacked onto new origin/main: {sync_out}"
    );

    // Verify Dev A's working tree now has alpha.txt + beta.txt + teammate.txt AND clean git status!
    assert_eq!(
        fs::read_to_string(dev_a.join("alpha.txt")).unwrap(),
        "alpha content\n"
    );
    assert_eq!(
        fs::read_to_string(dev_a.join("beta.txt")).unwrap(),
        "beta content\n"
    );
    assert_eq!(
        fs::read_to_string(dev_a.join("teammate.txt")).unwrap(),
        "from stock git teammate\n"
    );
    let dev_a_status = ok(
        run_git(&dev_a, &["status", "--porcelain"]),
        "dev_a git status",
    );
    assert!(
        dev_a_status.trim().is_empty(),
        "dev_a colocated HEAD + .git/index must be 100% clean after stack sync: {dev_a_status}"
    );

    // Verify `HEAD` parent is now the new `origin/main` tip!
    let origin_main_tip = ok(
        run_git(&dev_a, &["rev-parse", "origin/main"]),
        "origin/main",
    )
    .trim()
    .to_string();
    let head_parent = ok(run_git(&dev_a, &["rev-parse", "HEAD^"]), "HEAD^")
        .trim()
        .to_string();
    assert_eq!(
        head_parent, origin_main_tip,
        "restacked feat-beta must descend directly from new origin/main"
    );

    // Both repos must pass strict stock `git fsck`.
    ok(
        run_git(&dev_a, &["fsck", "--full", "--strict"]),
        "dev_a git fsck",
    );
    ok(
        run_git(&origin, &["fsck", "--full", "--strict"]),
        "origin git fsck",
    );
}
