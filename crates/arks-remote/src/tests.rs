//! Offline client proofs: recorded script, in-memory peer, and loopback HTTP.

use crate::clone::{clone_http, clone_http_with, clone_local};
use crate::error::RemoteError;
use crate::fetch::{FetchOptions, FetchOutcome, fetch_with};
use crate::mock::MemoryPeer;
use crate::push::{PushOptions, PushUpdate, push_http, push_with};
use crate::transport::{HttpRequest, HttpResponse, RecordedExchange, RecordedTransport};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::{ObjectFormat, ObjectStore};
use std::io::{Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::{self, JoinHandle};
use std::time::Duration;

const FORMAT: ObjectFormat = ObjectFormat::Sha1;

fn normalize_lf(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            out.push(b'\n');
            i += 2;
        } else {
            out.push(bytes[i]);
            i += 1;
        }
    }
    out
}

fn empty_repo(dir: &Path) -> Repository {
    let git = dir.join(".git");
    std::fs::create_dir_all(git.join("objects")).unwrap();
    std::fs::create_dir_all(git.join("refs/heads")).unwrap();
    std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    std::fs::write(
        git.join("config"),
        b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
    )
    .unwrap();
    Repository::open(git).unwrap()
}

fn req(method: &str, url: &str) -> HttpRequest {
    HttpRequest {
        method: method.into(),
        url: url.into(),
        headers: Vec::new(),
        body: Vec::new(),
    }
}

#[test]
fn recorded_script_fetch_stores_advertised_commit() {
    let mut peer = MemoryPeer::new();
    let oid = peer
        .seed_file("refs/heads/main", "README", b"hello arks m6\n", "init")
        .unwrap();
    let base = "http://recorded.test/repo.git";
    let info = peer
        .handle(&req(
            "GET",
            &format!("{base}/info/refs?service=git-upload-pack"),
        ))
        .unwrap();
    let post = peer
        .handle(&req("POST", &format!("{base}/git-upload-pack")))
        .unwrap();
    let mut recorded = RecordedTransport::new(vec![
        RecordedExchange {
            method: "GET".into(),
            url_contains: "git-upload-pack".into(),
            status: info.status,
            headers: info.headers,
            body: info.body,
        },
        RecordedExchange {
            method: "POST".into(),
            url_contains: "/git-upload-pack".into(),
            status: post.status,
            headers: post.headers,
            body: post.body,
        },
    ]);
    let tmp = tempfile::TempDir::new().unwrap();
    let mut repo = empty_repo(tmp.path());
    let outcome: FetchOutcome = fetch_with(
        &mut recorded,
        &mut repo,
        base,
        "origin",
        &FetchOptions::default(),
    )
    .unwrap();
    assert_eq!(outcome.head_oid, Some(oid));
    assert_eq!(outcome.head_branch.as_deref(), Some("refs/heads/main"));
    let stored = repo.get_object(&oid).unwrap();
    assert_eq!(stored.kind, ObjectKind::Commit);
    assert_eq!(recorded.requests.len(), 2);
    let tracking = repo.refs().resolve("refs/remotes/origin/main").unwrap();
    assert_eq!(tracking, oid);
}

#[test]
fn memory_peer_dumb_fetch_falls_back_and_stores_commit() {
    let mut peer = MemoryPeer::new();
    peer.prefer_dumb = true;
    let oid = peer
        .seed_file("refs/heads/main", "README", b"dumb client\n", "dumb")
        .unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let mut repo = empty_repo(tmp.path());
    let outcome = fetch_with(
        &mut peer,
        &mut repo,
        "http://memory.test/repo.git",
        "origin",
        &FetchOptions::default(),
    )
    .unwrap();
    assert_eq!(outcome.head_oid, Some(oid));
    assert_eq!(outcome.head_branch.as_deref(), Some("refs/heads/main"));
    let stored = repo.get_object(&oid).unwrap();
    assert_eq!(stored.kind, ObjectKind::Commit);
    let tracking = repo.refs().resolve("refs/remotes/origin/main").unwrap();
    assert_eq!(tracking, oid);
}

#[test]
fn memory_peer_dumb_fetch_refuses_depth() {
    let mut peer = MemoryPeer::new();
    peer.prefer_dumb = true;
    peer.seed_file("refs/heads/main", "README", b"x\n", "x")
        .unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let mut repo = empty_repo(tmp.path());
    let err = fetch_with(
        &mut peer,
        &mut repo,
        "http://memory.test/repo.git",
        "origin",
        &FetchOptions {
            depth: Some(1),
            ..FetchOptions::default()
        },
    )
    .unwrap_err();
    assert!(matches!(err, RemoteError::NotImplemented(_)));
}

#[test]
fn memory_peer_push_then_fetch() {
    let mut peer = MemoryPeer::new();
    let first = peer
        .seed_file("refs/heads/main", "README", b"one\n", "one")
        .unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let mut repo = empty_repo(tmp.path());
    let outcome = fetch_with(
        &mut peer,
        &mut repo,
        "http://memory.test/repo.git",
        "origin",
        &FetchOptions::default(),
    )
    .unwrap();
    // fetch updates remote-tracking refs only; the local branch is clone's job.
    let tip = outcome.head_oid.unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &tip, None)
        .unwrap();
    let second = commit_file(&mut repo, "README", b"two\n", "two").unwrap();
    assert_ne!(first, second);
    push_with(
        &mut peer,
        &repo,
        "http://memory.test/repo.git",
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid: second,
            expected_old: None,
        }],
        &PushOptions::default(),
    )
    .unwrap();
    assert_eq!(peer.ref_oid("refs/heads/main"), Some(second));
    let blob = peer.object(&readme_oid(&peer, second).unwrap()).unwrap();
    assert_eq!(blob.payload, b"two\n");

    peer.reject_push = true;
    let err = push_with(
        &mut peer,
        &repo,
        "http://memory.test/repo.git",
        &[PushUpdate {
            refname: "refs/heads/other".into(),
            new_oid: second,
            expected_old: None,
        }],
        &PushOptions::default(),
    )
    .unwrap_err();
    assert!(matches!(err, RemoteError::Rejected(_)));
}

#[test]
fn loopback_clone_and_push() {
    let peer = Arc::new(Mutex::new(MemoryPeer::new()));
    peer.lock()
        .unwrap()
        .seed_file("refs/heads/main", "README", b"hello arks m6\n", "init")
        .unwrap();
    let server = TestServer::spawn(Arc::clone(&peer));
    let tmp = tempfile::TempDir::new().unwrap();
    let dest = tmp.path().join("clone");
    clone_http(&server.url, &dest).unwrap();
    let readme = std::fs::read(dest.join("README")).unwrap();
    assert_eq!(normalize_lf(&readme), b"hello arks m6\n");
    assert!(dest.join(".git/index").is_file());

    let mut repo = Repository::discover(&dest).unwrap();
    let new_oid = commit_file(&mut repo, "README", b"updated\n", "update").unwrap();
    push_http(
        &repo,
        &server.url,
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid,
            expected_old: None,
        }],
    )
    .unwrap();
    let peer = peer.lock().unwrap();
    assert_eq!(peer.ref_oid("refs/heads/main"), Some(new_oid));
}

#[test]
fn local_path_and_file_url_clone() {
    let tmp = tempfile::TempDir::new().unwrap();
    let src = tmp.path().join("src");
    std::fs::create_dir_all(&src).unwrap();
    let mut repo = empty_repo(&src);
    // Root commit: empty_repo has no tip yet — seed first commit without parent.
    let blob = RawObject::new(ObjectKind::Blob, b"hello local clone\n");
    let blob_oid = repo.store_mut().put(FORMAT, &blob).unwrap();
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: "README".into(),
        oid: blob_oid,
    }])
    .unwrap();
    let tree_oid = repo
        .store_mut()
        .put(
            FORMAT,
            &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
        )
        .unwrap();
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.com".into(),
        timestamp: 1_000_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: vec![],
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "init\n".into(),
    };
    let tip = repo
        .store_mut()
        .put(
            FORMAT,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &tip, None)
        .unwrap();

    let dest_path = tmp.path().join("clone-path");
    clone_local(src.to_str().unwrap(), &dest_path).unwrap();
    assert_eq!(
        normalize_lf(&std::fs::read(dest_path.join("README")).unwrap()),
        b"hello local clone\n"
    );

    let dest_file = tmp.path().join("clone-file");
    let abs = src.canonicalize().unwrap();
    let abs_s = abs.to_string_lossy().replace('\\', "/");
    let file_url = if abs_s.starts_with('/') {
        format!("file://{abs_s}")
    } else {
        format!("file:///{abs_s}")
    };
    clone_local(&file_url, &dest_file).unwrap();
    assert_eq!(
        normalize_lf(&std::fs::read(dest_file.join("README")).unwrap()),
        b"hello local clone\n"
    );
}

fn commit_file(
    repo: &mut Repository,
    path: &str,
    bytes: &[u8],
    message: &str,
) -> Result<Oid, RemoteError> {
    let blob = RawObject::new(ObjectKind::Blob, bytes.to_vec());
    let blob_oid = repo
        .store_mut()
        .put(FORMAT, &blob)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: path.to_string(),
        oid: blob_oid,
    }])
    .map_err(|e| RemoteError::Msg(e.to_string()))?;
    let tree_obj = RawObject::new(
        ObjectKind::Tree,
        tree.encode().map_err(|e| RemoteError::Msg(e.to_string()))?,
    );
    let tree_oid = repo
        .store_mut()
        .put(FORMAT, &tree_obj)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    let parent = repo
        .head_oid()
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.com".into(),
        timestamp: 1_000_000_000,
        timezone: "+0000".into(),
    };
    let message = if message.ends_with('\n') {
        message.to_string()
    } else {
        format!("{message}\n")
    };
    let commit = Commit {
        tree: tree_oid,
        parents: vec![parent],
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message,
    };
    let obj = RawObject::new(
        ObjectKind::Commit,
        commit
            .encode()
            .map_err(|e| RemoteError::Msg(e.to_string()))?,
    );
    let oid = repo
        .store_mut()
        .put(FORMAT, &obj)
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    repo.refs_mut()
        .update("refs/heads/main", &oid, Some(&parent))
        .map_err(|e| RemoteError::Msg(e.to_string()))?;
    Ok(oid)
}

#[test]
fn stock_git_http_backend_partial_clone_blob_none() {
    let git_ok = std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !git_ok {
        return;
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("peer");
    std::fs::create_dir_all(&root).unwrap();
    let work = root.join("src");
    std::fs::create_dir_all(&work).unwrap();
    git_ok_at(&work, &["init", "-b", "main"]);
    git_ok_at(&work, &["config", "user.email", "git@example.com"]);
    git_ok_at(&work, &["config", "user.name", "Git"]);
    std::fs::write(work.join("README"), b"hello-filter\n").unwrap();
    git_ok_at(&work, &["add", "README"]);
    git_ok_at(&work, &["commit", "-m", "c1"]);
    // Older history blob that filter should omit until needed.
    std::fs::write(work.join("OLD"), b"old-blob\n").unwrap();
    git_ok_at(&work, &["add", "OLD"]);
    git_ok_at(&work, &["commit", "-m", "c2"]);
    std::fs::remove_file(work.join("OLD")).unwrap();
    git_ok_at(&work, &["add", "OLD"]);
    git_ok_at(&work, &["commit", "-m", "c3-drop-old"]);
    git_ok_at(
        &root,
        &["clone", "--bare", work.to_str().unwrap(), "app.git"],
    );
    let bare = root.join("app.git");
    git_ok_at(&bare, &["config", "http.receivepack", "true"]);
    git_ok_at(&bare, &["config", "uploadpack.allowFilter", "true"]);
    git_ok_at(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);

    let server = GitBackend::spawn(root.clone());
    let dest = tmp.path().join("partial");
    clone_http_with(
        &format!("{}/app.git", server.url),
        &dest,
        &FetchOptions {
            filter: Some("blob:none".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        normalize_lf(&std::fs::read(dest.join("README")).unwrap()),
        b"hello-filter\n"
    );
    let cfg = std::fs::read_to_string(dest.join(".git/config")).unwrap();
    let cfg_l = cfg.to_ascii_lowercase();
    assert!(
        cfg_l.contains("partialclone = origin"),
        "expected extensions.partialClone in config: {cfg}"
    );
    assert!(
        cfg_l.contains("promisor = true"),
        "expected remote.origin.promisor = true in config: {cfg}"
    );
    assert!(
        cfg_l.contains("partialclonefilter = blob:none"),
        "expected remote.origin.partialclonefilter = blob:none in config: {cfg}"
    );
    let pack_dir = dest.join(".git/objects/pack");
    let promisor = std::fs::read_dir(&pack_dir)
        .unwrap()
        .filter_map(|e| e.ok())
        .any(|e| e.path().extension().is_some_and(|ext| ext == "promisor"));
    assert!(promisor, "expected at least one .promisor pack marker");
}

#[test]
fn stock_git_http_backend_partial_clone_tree_0() {
    let git_ok = std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !git_ok {
        return;
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("peer");
    std::fs::create_dir_all(&root).unwrap();
    let work = root.join("src");
    std::fs::create_dir_all(work.join("nested")).unwrap();
    git_ok_at(&work, &["init", "-b", "main"]);
    git_ok_at(&work, &["config", "user.email", "git@example.com"]);
    git_ok_at(&work, &["config", "user.name", "Git"]);
    std::fs::write(work.join("README"), b"root-readme\n").unwrap();
    std::fs::write(work.join("nested/deep.txt"), b"nested-blob\n").unwrap();
    git_ok_at(&work, &["add", "README", "nested/deep.txt"]);
    git_ok_at(&work, &["commit", "-m", "c1-nested"]);
    git_ok_at(
        &root,
        &["clone", "--bare", work.to_str().unwrap(), "app.git"],
    );
    let bare = root.join("app.git");
    git_ok_at(&bare, &["config", "http.receivepack", "true"]);
    git_ok_at(&bare, &["config", "uploadpack.allowFilter", "true"]);
    git_ok_at(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);

    let server = GitBackend::spawn(root.clone());
    let dest = tmp.path().join("partial-tree0");
    clone_http_with(
        &format!("{}/app.git", server.url),
        &dest,
        &FetchOptions {
            filter: Some("tree:0".into()),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        normalize_lf(&std::fs::read(dest.join("README")).unwrap()),
        b"root-readme\n"
    );
    assert_eq!(
        normalize_lf(&std::fs::read(dest.join("nested/deep.txt")).unwrap()),
        b"nested-blob\n"
    );
    let cfg = std::fs::read_to_string(dest.join(".git/config")).unwrap();
    let cfg_l = cfg.to_ascii_lowercase();
    assert!(
        cfg_l.contains("partialclone = origin"),
        "expected extensions.partialClone in config: {cfg}"
    );
    assert!(
        cfg_l.contains("promisor = true"),
        "expected remote.origin.promisor = true in config: {cfg}"
    );
    assert!(
        cfg_l.contains("partialclonefilter = tree:0"),
        "expected remote.origin.partialclonefilter = tree:0 in config: {cfg}"
    );
}

#[test]
fn stock_git_http_backend_partial_clone_sparse_oid() {
    let git_ok = std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !git_ok {
        return;
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("peer");
    std::fs::create_dir_all(&root).unwrap();
    let work = root.join("src");
    std::fs::create_dir_all(work.join("keep")).unwrap();
    std::fs::create_dir_all(work.join("omit")).unwrap();
    git_ok_at(&work, &["init", "-b", "main"]);
    git_ok_at(&work, &["config", "user.email", "git@example.com"]);
    git_ok_at(&work, &["config", "user.name", "Git"]);
    std::fs::write(work.join("keep/a.txt"), b"keep-blob\n").unwrap();
    std::fs::write(work.join("omit/b.txt"), b"omit-blob\n").unwrap();
    git_ok_at(&work, &["add", "keep/a.txt", "omit/b.txt"]);
    git_ok_at(&work, &["commit", "-m", "c1-sparse"]);
    // Sparse-checkout cone blob (Git filter object for sparse:oid).
    let sparse_text = "/*\n!/*/\n/keep/\n";
    std::fs::write(work.join("sparse.txt"), sparse_text.as_bytes()).unwrap();
    git_ok_at(&work, &["hash-object", "-w", "sparse.txt"]);
    let sparse_oid = String::from_utf8(
        std::process::Command::new("git")
            .args(["-C", work.to_str().unwrap(), "hash-object", "sparse.txt"])
            .output()
            .unwrap()
            .stdout,
    )
    .unwrap()
    .trim()
    .to_string();
    assert_eq!(sparse_oid.len(), 40, "sparse blob oid: {sparse_oid}");
    git_ok_at(
        &root,
        &["clone", "--bare", work.to_str().unwrap(), "app.git"],
    );
    let bare = root.join("app.git");
    git_ok_at(&bare, &["config", "http.receivepack", "true"]);
    git_ok_at(&bare, &["config", "uploadpack.allowFilter", "true"]);
    git_ok_at(&bare, &["config", "uploadpack.allowAnySHA1InWant", "true"]);

    let server = GitBackend::spawn(root.clone());
    let dest = tmp.path().join("partial-sparse");
    clone_http_with(
        &format!("{}/app.git", server.url),
        &dest,
        &FetchOptions {
            filter: Some(format!("sparse:oid={sparse_oid}")),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        normalize_lf(&std::fs::read(dest.join("keep/a.txt")).unwrap()),
        b"keep-blob\n"
    );
    let cfg = std::fs::read_to_string(dest.join(".git/config")).unwrap();
    assert!(
        cfg.to_ascii_lowercase().contains("partialclone"),
        "expected extensions.partialClone in config: {cfg}"
    );
}

#[test]
fn stock_git_http_backend_shallow_clone_depth_1() {
    let git_ok = std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !git_ok {
        return;
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("peer");
    std::fs::create_dir_all(&root).unwrap();
    let work = root.join("src");
    std::fs::create_dir_all(&work).unwrap();
    git_ok_at(&work, &["init", "-b", "main"]);
    git_ok_at(&work, &["config", "user.email", "git@example.com"]);
    git_ok_at(&work, &["config", "user.name", "Git"]);
    std::fs::write(work.join("README"), b"c1\n").unwrap();
    git_ok_at(&work, &["add", "README"]);
    git_ok_at(&work, &["commit", "-m", "c1"]);
    std::fs::write(work.join("README"), b"c2\n").unwrap();
    git_ok_at(&work, &["add", "README"]);
    git_ok_at(&work, &["commit", "-m", "c2"]);
    std::fs::write(work.join("README"), b"c3\n").unwrap();
    git_ok_at(&work, &["add", "README"]);
    git_ok_at(&work, &["commit", "-m", "c3"]);
    git_ok_at(
        &root,
        &["clone", "--bare", work.to_str().unwrap(), "app.git"],
    );
    let bare = root.join("app.git");
    git_ok_at(&bare, &["config", "http.receivepack", "true"]);

    let server = GitBackend::spawn(root.clone());
    let dest = tmp.path().join("shallow");
    clone_http_with(
        &format!("{}/app.git", server.url),
        &dest,
        &FetchOptions {
            depth: Some(1),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(
        normalize_lf(&std::fs::read(dest.join("README")).unwrap()),
        b"c3\n"
    );
    let shallow = dest.join(".git/shallow");
    assert!(
        shallow.is_file(),
        "expected .git/shallow after --depth 1 clone"
    );
    let shallow_text = std::fs::read_to_string(&shallow).unwrap();
    assert!(
        !shallow_text.trim().is_empty(),
        "shallow file must list boundary OID(s)"
    );
    // Depth-1 history: only tip; parent walk stops at shallow boundary.
    let tip = git_stdout(&dest, &["rev-parse", "HEAD"]);
    assert!(shallow_text.contains(&tip));
    let count = git_stdout(&dest, &["rev-list", "--count", "HEAD"]);
    assert_eq!(count, "1");
}

#[test]
fn stock_git_http_backend_clone_fetch_push() {
    let git_ok = std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !git_ok {
        return;
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("peer");
    std::fs::create_dir_all(&root).unwrap();
    let work = root.join("src");
    std::fs::create_dir_all(&work).unwrap();
    git_ok_at(&work, &["init", "-b", "main"]);
    git_ok_at(&work, &["config", "user.email", "git@example.com"]);
    git_ok_at(&work, &["config", "user.name", "Git"]);
    std::fs::write(work.join("README"), b"hello arks m6\n").unwrap();
    git_ok_at(&work, &["add", "README"]);
    git_ok_at(&work, &["commit", "-m", "init"]);
    git_ok_at(
        &root,
        &["clone", "--bare", work.to_str().unwrap(), "app.git"],
    );
    let bare = root.join("app.git");
    git_ok_at(&bare, &["config", "http.receivepack", "true"]);

    let server = GitBackend::spawn(root.clone());
    let dest = tmp.path().join("clone");
    clone_http(&format!("{}/app.git", server.url), &dest).unwrap();
    assert_eq!(
        normalize_lf(&std::fs::read(dest.join("README")).unwrap()),
        b"hello arks m6\n"
    );

    let mut repo = Repository::discover(&dest).unwrap();
    crate::fetch_http(&mut repo, &format!("{}/app.git", server.url), "origin").unwrap();

    let new_oid = commit_file(&mut repo, "README", b"from arks\n", "from arks").unwrap();
    push_http(
        &repo,
        &format!("{}/app.git", server.url),
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid,
            expected_old: None,
        }],
    )
    .unwrap();
    let tip = git_stdout(&bare, &["rev-parse", "refs/heads/main"]);
    assert_eq!(tip, new_oid.to_hex());
    let blob = git_stdout(&bare, &["cat-file", "-p", "HEAD:README"]);
    assert_eq!(blob, "from arks");
}

/// git-fetch TAG AUTO-FOLLOWING against stock `git http-backend`: clone copies
/// every tag, a default fetch follows only tags that point into the fetched
/// history, `--tags` takes all, `--no-tags` none; an exact refspec wants only
/// the ref it names.
#[test]
fn stock_git_http_backend_clone_and_fetch_store_tags() {
    let git_ok = std::process::Command::new("git")
        .arg("--version")
        .output()
        .map(|o| o.status.success())
        .unwrap_or(false);
    if !git_ok {
        return;
    }
    let tmp = tempfile::TempDir::new().unwrap();
    let root = tmp.path().join("peer");
    let work = root.join("src");
    std::fs::create_dir_all(&work).unwrap();
    git_ok_at(&work, &["init", "-b", "main"]);
    std::fs::write(work.join("README"), b"one\n").unwrap();
    git_ok_at(&work, &["add", "README"]);
    git_ok_at(&work, &["commit", "-m", "one"]);
    git_ok_at(&work, &["tag", "light"]);
    git_ok_at(&work, &["tag", "-a", "annotated", "-m", "annotated"]);
    git_ok_at(&work, &["checkout", "-b", "side"]);
    git_ok_at(&work, &["commit", "--allow-empty", "-m", "side"]);
    git_ok_at(&work, &["tag", "-a", "on-side", "-m", "side"]);
    git_ok_at(&work, &["checkout", "main"]);
    git_ok_at(
        &root,
        &["clone", "--bare", work.to_str().unwrap(), "app.git"],
    );
    let bare = root.join("app.git");
    let server = GitBackend::spawn(root.clone());
    let url = format!("{}/app.git", server.url);
    let tags = |repo: &Repository| {
        let mut t: Vec<String> = repo
            .refs()
            .list_refs("refs/tags/")
            .unwrap()
            .into_iter()
            .map(|(n, _)| n.trim_start_matches("refs/tags/").to_string())
            .collect();
        t.sort();
        t
    };

    // Clone copies every tag, annotated tag objects included.
    let dest = tmp.path().join("clone");
    clone_http(&url, &dest).unwrap();
    let mut repo = Repository::discover(&dest).unwrap();
    assert_eq!(tags(&repo), ["annotated", "light", "on-side"]);
    let tag_oid = repo.refs().resolve("refs/tags/annotated").unwrap();
    assert_eq!(repo.get_object(&tag_oid).unwrap().kind, ObjectKind::Tag);

    // Clone --no-tags copies none.
    let none = tmp.path().join("no-tags");
    clone_http_with(
        &url,
        &none,
        &FetchOptions {
            tags: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tags(&Repository::discover(&none).unwrap()).is_empty());

    // Default fetch auto-follows a new annotated tag on the fetched branch.
    git_ok_at(&work, &["commit", "--allow-empty", "-m", "two"]);
    git_ok_at(&work, &["tag", "-a", "two", "-m", "two"]);
    git_ok_at(&work, &["push", bare.to_str().unwrap(), "main", "two"]);
    crate::fetch_http(&mut repo, &url, "origin").unwrap();
    assert!(tags(&repo).contains(&"two".to_string()));
    let two = repo.refs().resolve("refs/tags/two").unwrap();
    assert_eq!(repo.get_object(&two).unwrap().kind, ObjectKind::Tag);

    // An exact refspec for main wants only main, so the side tag is not followed;
    // --tags then takes it.
    let only_main = tmp.path().join("only-main");
    std::fs::create_dir_all(&only_main).unwrap();
    let mut narrow = empty_repo(&only_main);
    std::fs::write(
        narrow.git_dir().join("config"),
        format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\
             [remote \"origin\"]\n\turl = {url}\n\
             \tfetch = +refs/heads/main:refs/remotes/origin/main\n"
        ),
    )
    .unwrap();
    crate::fetch_http(&mut narrow, &url, "origin").unwrap();
    assert!(narrow.refs().resolve("refs/remotes/origin/main").is_ok());
    assert!(narrow.refs().resolve("refs/remotes/origin/side").is_err());
    assert_eq!(tags(&narrow), ["annotated", "light", "two"]);
    crate::fetch_http_with(
        &mut narrow,
        &url,
        "origin",
        &FetchOptions {
            tags: Some(true),
            ..Default::default()
        },
    )
    .unwrap();
    assert_eq!(tags(&narrow), ["annotated", "light", "on-side", "two"]);

    // --no-tags stores none.
    let bare_fetch = tmp.path().join("bare-fetch");
    std::fs::create_dir_all(&bare_fetch).unwrap();
    let mut quiet = empty_repo(&bare_fetch);
    std::fs::write(
        quiet.git_dir().join("config"),
        format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\
             [remote \"origin\"]\n\turl = {url}\n\
             \tfetch = +refs/heads/*:refs/remotes/origin/*\n"
        ),
    )
    .unwrap();
    crate::fetch_http_with(
        &mut quiet,
        &url,
        "origin",
        &FetchOptions {
            tags: Some(false),
            ..Default::default()
        },
    )
    .unwrap();
    assert!(tags(&quiet).is_empty());
}

fn git_ok_at(cwd: &Path, args: &[&str]) {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Git")
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .env("GIT_AUTHOR_EMAIL", "git@example.com")
        .env("GIT_COMMITTER_NAME", "Git")
        .env("GIT_COMMITTER_EMAIL", "git@example.com")
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
}

fn git_stdout(cwd: &Path, args: &[&str]) -> String {
    let out = std::process::Command::new("git")
        .args(args)
        .current_dir(cwd)
        .output()
        .unwrap();
    assert!(
        out.status.success(),
        "git {args:?}\n{}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_string()
}

struct GitBackend {
    url: String,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl GitBackend {
    fn spawn(project_root: std::path::PathBuf) -> Self {
        // Blocking listener only. Never set_nonblocking on the listener on Windows:
        // accepted sockets inherit that mode and ureq hangs on WouldBlock/empty reads.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let join = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                match stream {
                    Ok(stream) => {
                        let root = project_root.clone();
                        thread::spawn(move || {
                            let _ = git_http_one(stream, &root);
                        });
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}"),
            stop,
            join: Some(join),
        }
    }
}

impl Drop for GitBackend {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Ok(port) = self.url.rsplit(':').next().unwrap_or("").parse::<u16>() {
            let _ = TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                Duration::from_millis(200),
            );
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn git_http_one(mut stream: TcpStream, project_root: &Path) -> Result<(), String> {
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
    };
    let header = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header.split("\r\n");
    let request = lines.next().unwrap_or("");
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("GET");
    let path_q = parts.next().unwrap_or("/");
    let (path, query) = path_q.split_once('?').unwrap_or((path_q, ""));
    let mut content_length = 0usize;
    let mut content_type = String::new();
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        }
        if let Some(v) = line.split_once(':')
            && v.0.eq_ignore_ascii_case("content-type")
        {
            content_type = v.1.trim().to_string();
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    let mut child = std::process::Command::new("git")
        .arg("http-backend")
        .env("GIT_PROJECT_ROOT", project_root)
        .env("GIT_HTTP_EXPORT_ALL", "1")
        .env("REQUEST_METHOD", method)
        .env("PATH_INFO", path)
        .env("QUERY_STRING", query)
        .env("CONTENT_TYPE", &content_type)
        .env("CONTENT_LENGTH", content_length.to_string())
        .stdin(std::process::Stdio::piped())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .spawn()
        .map_err(|e| e.to_string())?;
    child
        .stdin
        .take()
        .unwrap()
        .write_all(&body)
        .map_err(|e| e.to_string())?;
    let output = child.wait_with_output().map_err(|e| e.to_string())?;
    if !output.status.success() {
        return Err(format!(
            "http-backend: {}",
            String::from_utf8_lossy(&output.stderr)
        ));
    }
    let cgi = output.stdout;
    let (cgi_headers, cgi_body) = if let Some(pos) = cgi.windows(4).position(|w| w == b"\r\n\r\n") {
        (
            String::from_utf8_lossy(&cgi[..pos]).to_string(),
            &cgi[pos + 4..],
        )
    } else if let Some(pos) = cgi.windows(2).position(|w| w == b"\n\n") {
        (
            String::from_utf8_lossy(&cgi[..pos]).to_string(),
            &cgi[pos + 2..],
        )
    } else {
        (String::new(), cgi.as_slice())
    };
    let mut status = 200u16;
    let mut resp_headers = Vec::new();
    for line in cgi_headers.lines() {
        if let Some(rest) = line.strip_prefix("Status:") {
            status = rest
                .split_whitespace()
                .next()
                .unwrap_or("200")
                .parse()
                .unwrap_or(200);
        } else if !line.is_empty() && !line.to_ascii_lowercase().starts_with("content-length") {
            resp_headers.push(line.to_string());
        }
    }
    let mut http = format!(
        "HTTP/1.1 {status} OK\r\nContent-Length: {}\r\n",
        cgi_body.len()
    );
    for h in resp_headers {
        http.push_str(&h);
        http.push_str("\r\n");
    }
    http.push_str("Connection: close\r\n\r\n");
    stream
        .write_all(http.as_bytes())
        .map_err(|e| e.to_string())?;
    stream.write_all(cgi_body).map_err(|e| e.to_string())?;
    Ok(())
}

fn readme_oid(peer: &MemoryPeer, commit: Oid) -> Option<Oid> {
    let obj = peer.object(&commit)?;
    let commit = Commit::decode(&obj.payload).ok()?;
    let tree = peer.object(&commit.tree)?;
    let tree = Tree::decode(&tree.payload, arks_oid::OidKind::Sha1).ok()?;
    tree.entries
        .iter()
        .find(|e| e.name == "README")
        .map(|e| e.oid)
}

struct TestServer {
    url: String,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

impl TestServer {
    fn spawn(peer: Arc<Mutex<MemoryPeer>>) -> Self {
        // Blocking listener only. Toggling nonblocking for poll/wakeup made
        // accepted sockets inherit nonblocking on Windows → ureq hang.
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stop2 = Arc::clone(&stop);
        let join = thread::spawn(move || {
            for stream in listener.incoming() {
                if stop2.load(Ordering::SeqCst) {
                    break;
                }
                match stream {
                    Ok(stream) => {
                        let peer = Arc::clone(&peer);
                        thread::spawn(move || {
                            let _ = serve_one(stream, &peer);
                        });
                    }
                    Err(_) => break,
                }
            }
        });
        Self {
            url: format!("http://127.0.0.1:{port}/repo.git"),
            stop,
            join: Some(join),
        }
    }
}

impl Drop for TestServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // Unblock blocking accept with a dummy connect.
        if let Some(port_s) = self
            .url
            .trim_start_matches("http://")
            .split([':', '/'])
            .nth(1)
            && let Ok(port) = port_s.parse::<u16>()
        {
            let _ = TcpStream::connect_timeout(
                &std::net::SocketAddr::from(([127, 0, 0, 1], port)),
                Duration::from_millis(200),
            );
        }
        if let Some(join) = self.join.take() {
            let _ = join.join();
        }
    }
}

fn serve_one(mut stream: TcpStream, peer: &Mutex<MemoryPeer>) -> Result<(), String> {
    stream.set_read_timeout(Some(Duration::from_secs(30))).ok();
    stream.set_write_timeout(Some(Duration::from_secs(30))).ok();
    let mut buf = Vec::new();
    let mut tmp = [0u8; 8192];
    let header_end = loop {
        let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            return Ok(());
        }
        buf.extend_from_slice(&tmp[..n]);
        if let Some(pos) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break pos + 4;
        }
        if buf.len() > 1024 * 1024 {
            return Err("headers too large".into());
        }
    };
    let header = String::from_utf8_lossy(&buf[..header_end]).to_string();
    let mut lines = header.split("\r\n");
    let request = lines.next().unwrap_or("");
    let mut parts = request.split_whitespace();
    let method = parts.next().unwrap_or("GET").to_string();
    let target = parts.next().unwrap_or("/").to_string();
    let mut content_length = 0usize;
    for line in lines {
        let lower = line.to_ascii_lowercase();
        if let Some(v) = lower.strip_prefix("content-length:") {
            content_length = v.trim().parse().unwrap_or(0);
        }
    }
    let mut body = buf[header_end..].to_vec();
    while body.len() < content_length {
        let n = stream.read(&mut tmp).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        body.extend_from_slice(&tmp[..n]);
    }
    body.truncate(content_length);
    let response: HttpResponse = peer
        .lock()
        .map_err(|e| e.to_string())?
        .handle(&HttpRequest {
            method,
            url: target,
            headers: Vec::new(),
            body,
        })
        .map_err(|e| e.to_string())?;
    let mut head = format!("HTTP/1.1 {} OK\r\n", response.status);
    for (k, v) in &response.headers {
        head.push_str(k);
        head.push_str(": ");
        head.push_str(v);
        head.push_str("\r\n");
    }
    head.push_str(&format!("Content-Length: {}\r\n", response.body.len()));
    head.push_str("Connection: close\r\n\r\n");
    stream
        .write_all(head.as_bytes())
        .map_err(|e| e.to_string())?;
    stream
        .write_all(&response.body)
        .map_err(|e| e.to_string())?;
    Ok(())
}

#[test]
fn dumb_http_push_roundtrip_via_serve_http() {
    use crate::push::{PushUpdate, push_http};
    use arks_server::{ServeHttpOptions, spawn_loopback_with_opts, update_server_info};
    use std::sync::atomic::Ordering;
    use tempfile::TempDir;

    let base = TempDir::new().unwrap();
    let bare = base.path().join("repo.git");
    let (_, tip) = seed_bare_for_daemon(&bare);
    {
        let repo = Repository::open(&bare).unwrap();
        update_server_info(&repo).unwrap();
    }
    let (addr, stop, handle) = spawn_loopback_with_opts(
        bare.clone(),
        ServeHttpOptions {
            dumb_only: true,
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();
    // Brief settle for accept loop.
    std::thread::sleep(std::time::Duration::from_millis(30));
    let url = format!("http://{addr}/");

    let dest = TempDir::new().unwrap();
    let dest_path = dest.path().join("clone");
    crate::clone::clone_http(&url, &dest_path).expect("dumb clone");
    let mut repo = Repository::discover(&dest_path).unwrap();
    assert_eq!(repo.head_oid().unwrap(), tip);

    let blob = RawObject::new(ObjectKind::Blob, b"hello dumb push\n".to_vec());
    let blob_oid = repo.store_mut().put(FORMAT, &blob).unwrap();
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: "hello.txt".into(),
        oid: blob_oid,
    }])
    .unwrap();
    let tree_obj = RawObject::new(ObjectKind::Tree, tree.encode().unwrap());
    let tree_oid = repo.store_mut().put(FORMAT, &tree_obj).unwrap();
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.com".into(),
        timestamp: 1_700_000_002,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: vec![tip],
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "push via dumb HTTP\n".into(),
    };
    let commit_obj = RawObject::new(ObjectKind::Commit, commit.encode().unwrap());
    let new_oid = repo.store_mut().put(FORMAT, &commit_obj).unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &new_oid, Some(&tip))
        .unwrap();

    push_http(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid,
            expected_old: None,
        }],
    )
    .expect("dumb push_http");

    let peer = Repository::open(&bare).unwrap();
    assert_eq!(
        peer.refs().resolve("refs/heads/main").unwrap(),
        new_oid,
        "bare tip after dumb push"
    );

    // S3: create a topic ref via WebDAV, then delete it (zero new_oid).
    push_http(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/topic".into(),
            new_oid,
            expected_old: None,
        }],
    )
    .expect("dumb push topic");
    assert!(
        Repository::open(&bare)
            .unwrap()
            .refs()
            .resolve("refs/heads/topic")
            .is_ok()
    );
    let zero = crate::push::zero_oid();
    push_http(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/topic".into(),
            new_oid: zero,
            expected_old: None,
        }],
    )
    .expect("dumb push delete topic");
    assert!(
        Repository::open(&bare)
            .unwrap()
            .refs()
            .resolve("refs/heads/topic")
            .is_err(),
        "topic ref removed after WebDAV DELETE"
    );
    // HEAD target must remain refuse-closed.
    let del_main = push_http(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid: zero,
            expected_old: None,
        }],
    );
    assert!(del_main.is_err(), "deleting remote HEAD target must fail");

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn git_daemon_clone_fetch_push_roundtrip() {
    use crate::clone::clone_git;
    use crate::fetch::fetch_git;
    use crate::push::{PushUpdate, push_git};
    use arks_server::{DaemonOptions, spawn_loopback_daemon};
    use std::sync::atomic::Ordering;
    use tempfile::TempDir;

    let base = TempDir::new().unwrap();
    let bare = base.path().join("repo.git");
    let (_, tip) = seed_bare_for_daemon(&bare);
    let mut opts = DaemonOptions {
        base_path: Some(base.path().to_path_buf()),
        export_all: true,
        strict_paths: true,
        ..DaemonOptions::default()
    };
    opts.services.receive_pack.enabled = true;
    let (addr, stop, handle) = spawn_loopback_daemon(opts).unwrap();
    let url = format!("git://{}/repo.git", addr);

    let dest = TempDir::new().unwrap();
    let dest_path = dest.path().join("clone");
    clone_git(&url, &dest_path).expect("clone_git");
    let cloned = Repository::discover(&dest_path).unwrap();
    assert_eq!(cloned.head_oid().unwrap(), tip);

    // Second fetch should be a no-op success.
    let mut repo = Repository::discover(&dest_path).unwrap();
    fetch_git(&mut repo, &url, "origin").expect("fetch_git");

    // Push a new tip (same OID is skip; create a second commit locally then push).
    let blob = RawObject::new(ObjectKind::Blob, b"hello daemon push\n".to_vec());
    let blob_oid = repo.store_mut().put(FORMAT, &blob).unwrap();
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: "hello.txt".into(),
        oid: blob_oid,
    }])
    .unwrap();
    let tree_obj = RawObject::new(ObjectKind::Tree, tree.encode().unwrap());
    let tree_oid = repo.store_mut().put(FORMAT, &tree_obj).unwrap();
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.com".into(),
        timestamp: 1_700_000_001,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: vec![tip],
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "push via git://\n".into(),
    };
    let commit_obj = RawObject::new(ObjectKind::Commit, commit.encode().unwrap());
    let new_oid = repo.store_mut().put(FORMAT, &commit_obj).unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &new_oid, Some(&tip))
        .unwrap();
    push_git(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid,
            expected_old: None,
        }],
    )
    .expect("push_git");

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn dumb_http_force_with_lease_cas_under_lock() {
    use crate::push::{PushUpdate, push_http};
    use arks_server::{ServeHttpOptions, spawn_loopback_with_opts, update_server_info};
    use std::sync::atomic::Ordering;
    use tempfile::TempDir;

    let base = TempDir::new().unwrap();
    let bare = base.path().join("repo.git");
    let (_, tip) = seed_bare_for_daemon(&bare);
    {
        let repo = Repository::open(&bare).unwrap();
        update_server_info(&repo).unwrap();
    }
    let (addr, stop, handle) = spawn_loopback_with_opts(
        bare.clone(),
        ServeHttpOptions {
            dumb_only: true,
            ..ServeHttpOptions::default()
        },
    )
    .unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let url = format!("http://{addr}/");

    let dest = TempDir::new().unwrap();
    let dest_path = dest.path().join("clone");
    crate::clone::clone_http(&url, &dest_path).expect("dumb clone");
    let mut repo = Repository::discover(&dest_path).unwrap();
    let new_oid = commit_file(&mut repo, "lease.txt", b"dumb lease\n", "lease").unwrap();

    let stale = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
    let err = push_http(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid,
            expected_old: Some(stale),
        }],
    )
    .unwrap_err();
    assert!(
        matches!(err, RemoteError::Rejected(_)),
        "stale dumb lease must reject: {err}"
    );

    push_http(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid,
            expected_old: Some(tip),
        }],
    )
    .expect("dumb force-with-lease CAS");

    let peer = Repository::open(&bare).unwrap();
    assert_eq!(peer.refs().resolve("refs/heads/main").unwrap(), new_oid);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn a_dumb_deletion_needs_the_id_that_the_push_has_seen() {
    use crate::push::{push_http_with, zero_oid};
    use arks_server::{ServeHttpOptions, spawn_loopback_with_opts, update_server_info};
    use std::sync::atomic::Ordering;

    let base = tempfile::TempDir::new().unwrap();
    let bare = base.path().join("repo.git");
    let (_, tip) = seed_bare_for_daemon(&bare);
    let mut repo = Repository::open(&bare).unwrap();
    repo.refs_mut()
        .update("refs/heads/topic", &tip, None)
        .unwrap();
    update_server_info(&repo).unwrap();
    let options = ServeHttpOptions {
        dumb_only: true,
        ..ServeHttpOptions::default()
    };
    let (addr, stop, handle) = spawn_loopback_with_opts(bare.clone(), options).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));

    let dest = tempfile::TempDir::new().unwrap();
    let own = dest.path().join("own");
    let url = format!("http://{addr}/");
    crate::clone::clone_http(&url, &own).expect("dumb clone");
    let own = Repository::discover(&own).unwrap();
    let gone = [PushUpdate {
        refname: "refs/heads/topic".into(),
        new_oid: zero_oid(),
        expected_old: None,
    }];
    let before = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
    let push = |seen: Oid| {
        let opts = PushOptions {
            seen: Some(vec![("refs/heads/topic".into(), seen)]),
            ..PushOptions::default()
        };
        push_http_with(&own, &url, &gone, &opts)
    };
    let err = push(before).unwrap_err();
    assert!(matches!(err, RemoteError::Rejected(_)), "{err}");
    assert_eq!(repo.refs().resolve("refs/heads/topic").unwrap(), tip);
    push(tip).expect("the id that the ref has");
    assert!(repo.refs().resolve("refs/heads/topic").is_err());

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

/// A server on which another push moves `main` when the first lock is asked for.
struct Moves {
    inner: crate::http::UreqTransport,
    server: std::path::PathBuf,
    to: Option<Oid>,
}

impl crate::transport::Transport for Moves {
    fn exchange(&mut self, request: &HttpRequest) -> Result<HttpResponse, RemoteError> {
        if request.method == "LOCK"
            && request.url.ends_with("refs/heads/main")
            && let Some(to) = self.to.take()
        {
            let mut repo = Repository::open(&self.server).unwrap();
            repo.refs_mut()
                .update("refs/heads/main", &to, None)
                .unwrap();
        }
        self.inner.exchange(request)
    }
}

#[test]
fn a_dumb_push_compares_the_ref_under_its_lock() {
    use crate::push::{PushRefStatus, push_report_with};
    use arks_server::{ServeHttpOptions, spawn_loopback_with_opts, update_server_info};

    let base = tempfile::TempDir::new().unwrap();
    let bare = base.path().join("repo.git");
    let (_, tip) = seed_bare_for_daemon(&bare);
    update_server_info(&Repository::open(&bare).unwrap()).unwrap();
    let options = ServeHttpOptions {
        dumb_only: true,
        ..ServeHttpOptions::default()
    };
    let (addr, stop, handle) = spawn_loopback_with_opts(bare.clone(), options).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let url = format!("http://{addr}/");
    let clone = |name: &str| {
        let own = base.path().join(name);
        crate::clone::clone_http(&url, &own).expect("dumb clone");
        Repository::discover(&own).unwrap()
    };
    let (mut other, mut own) = (clone("other"), clone("own"));
    let to = |refname: &str, new_oid: Oid| PushUpdate {
        refname: refname.into(),
        new_oid,
        expected_old: None,
    };
    let theirs = commit_file(&mut other, "a", b"theirs\n", "theirs").unwrap();
    push_http(&other, &url, &[to("refs/heads/theirs", theirs)]).unwrap();
    let ours = commit_file(&mut own, "a", b"ours\n", "ours").unwrap();

    let main = || {
        let repo = Repository::open(&bare).unwrap();
        repo.refs().resolve("refs/heads/main").unwrap()
    };
    let push = |moves_to: Option<Oid>| {
        let mut transport = Moves {
            inner: crate::http::UreqTransport::new(),
            server: bare.clone(),
            to: moves_to,
        };
        let opts = PushOptions {
            seen: Some(vec![("refs/heads/main".into(), tip)]),
            ..PushOptions::default()
        };
        let list = [to("refs/heads/main", ours)];
        push_with(&mut transport, &own, &url, &list, &opts)
    };
    let err = push(Some(theirs)).unwrap_err();
    assert!(matches!(err, RemoteError::Rejected(_)), "{err}");
    assert_eq!(main(), theirs);
    Repository::open(&bare)
        .unwrap()
        .refs_mut()
        .update("refs/heads/main", &tip, None)
        .unwrap();
    push(None).expect("the ref has not moved");
    assert_eq!(main(), ours);

    // The second of three moves: it alone is refused, and the one behind it is still sent.
    let mut transport = Moves {
        inner: crate::http::UreqTransport::new(),
        server: bare.clone(),
        to: Some(theirs),
    };
    let later = commit_file(&mut own, "a", b"later\n", "later").unwrap();
    let names = ["refs/heads/first", "refs/heads/main", "refs/heads/third"];
    let list = names.map(|name| to(name, later));
    let opts = PushOptions {
        seen: Some(vec![("refs/heads/main".into(), ours)]),
        ..PushOptions::default()
    };
    let report = push_report_with(&mut transport, &own, &url, &list, &opts).unwrap();
    let ends: Vec<_> = report.into_iter().map(|r| r.status).collect();
    let why = format!("is at {} but expected {}", theirs.to_hex(), ours.to_hex());
    let as_told = [
        PushRefStatus::Ok,
        PushRefStatus::Rejected(why),
        PushRefStatus::Ok,
    ];
    assert_eq!(ends, as_told);
    assert_eq!(main(), theirs);
    let repo = Repository::open(&bare).unwrap();
    for name in ["refs/heads/first", "refs/heads/third"] {
        assert_eq!(repo.refs().resolve(name).unwrap(), later);
    }

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

#[test]
fn smart_http_force_with_lease_and_push_options() {
    use crate::push::{PushOptions, PushUpdate, push_http_with};
    use arks_server::spawn_loopback;
    use std::sync::atomic::Ordering;
    use tempfile::TempDir;

    let base = TempDir::new().unwrap();
    let bare = base.path().join("repo.git");
    let (_, tip) = seed_bare_for_daemon(&bare);
    let (addr, stop, handle) = spawn_loopback(bare.clone()).unwrap();
    std::thread::sleep(std::time::Duration::from_millis(30));
    let url = format!("http://{addr}/");

    let dest = TempDir::new().unwrap();
    let dest_path = dest.path().join("clone");
    crate::clone::clone_http(&url, &dest_path).expect("clone");
    let mut repo = Repository::discover(&dest_path).unwrap();
    let new_oid = commit_file(&mut repo, "hello.txt", b"leased\n", "lease").unwrap();

    // Stale expect must fail closed.
    let stale = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
    let err = push_http_with(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid,
            expected_old: Some(stale),
        }],
        &PushOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(err, RemoteError::Rejected(_)),
        "stale lease must reject: {err}"
    );

    push_http_with(
        &repo,
        &url,
        &[PushUpdate {
            refname: "refs/heads/main".into(),
            new_oid,
            expected_old: Some(tip),
        }],
        &PushOptions {
            push_options: vec!["ci.skip".into()],
            seen: None,
        },
    )
    .expect("force-with-lease + push-option");

    let peer = Repository::open(&bare).unwrap();
    assert_eq!(peer.refs().resolve("refs/heads/main").unwrap(), new_oid);

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}

fn seed_bare_for_daemon(git: &Path) -> (std::path::PathBuf, Oid) {
    std::fs::create_dir_all(git.join("objects")).unwrap();
    std::fs::create_dir_all(git.join("refs/heads")).unwrap();
    std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
    let mut repo = Repository::open(git).unwrap();
    let blob = RawObject::new(ObjectKind::Blob, b"hello daemon\n".to_vec());
    let blob_oid = repo.store_mut().put(FORMAT, &blob).unwrap();
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: "hello.txt".into(),
        oid: blob_oid,
    }])
    .unwrap();
    let tree_obj = RawObject::new(ObjectKind::Tree, tree.encode().unwrap());
    let tree_oid = repo.store_mut().put(FORMAT, &tree_obj).unwrap();
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.com".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: Vec::new(),
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "initial\n".into(),
    };
    let commit_obj = RawObject::new(ObjectKind::Commit, commit.encode().unwrap());
    let commit_oid = repo.store_mut().put(FORMAT, &commit_obj).unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &commit_oid, None)
        .unwrap();
    (git.to_path_buf(), commit_oid)
}

/// [[sot:root/arks-remote]] 7d: an `ng` for one ref leaves the accepted refs
/// accepted and reports each ref separately (git-push OUTPUT per-ref table).
#[test]
fn push_report_keeps_ok_refs_when_peer_rejects_another() {
    use crate::push::{PushRefResult, PushRefStatus, push_report_with};
    let mut peer = MemoryPeer::new();
    let first = peer
        .seed_file("refs/heads/main", "README", b"one\n", "one")
        .unwrap();
    let tmp = tempfile::TempDir::new().unwrap();
    let mut repo = empty_repo(tmp.path());
    let url = "http://memory.test/repo.git";
    fetch_with(
        &mut peer,
        &mut repo,
        url,
        "origin",
        &FetchOptions::default(),
    )
    .unwrap();
    repo.refs_mut()
        .update("refs/heads/main", &first, None)
        .unwrap();
    let second = commit_file(&mut repo, "README", b"two\n", "two").unwrap();

    peer.reject_refs = vec!["refs/heads/main".into()];
    let update = |name: &str, oid: Oid| PushUpdate {
        refname: name.into(),
        new_oid: oid,
        expected_old: None,
    };
    let report = push_report_with(
        &mut peer,
        &repo,
        url,
        &[
            update("refs/heads/main", second),
            update("refs/heads/topic", second),
            update("refs/heads/same", first),
        ],
        &PushOptions::default(),
    )
    .unwrap();
    assert_eq!(
        report,
        vec![
            PushRefResult {
                refname: "refs/heads/main".into(),
                status: PushRefStatus::Rejected("hook declined".into()),
            },
            PushRefResult {
                refname: "refs/heads/topic".into(),
                status: PushRefStatus::Ok,
            },
            PushRefResult {
                refname: "refs/heads/same".into(),
                status: PushRefStatus::Ok,
            },
        ]
    );
    assert_eq!(peer.ref_oid("refs/heads/main"), Some(first));
    assert_eq!(peer.ref_oid("refs/heads/topic"), Some(second));

    // A ref whose advertised tip already matches is up to date, not sent.
    let report = push_report_with(
        &mut peer,
        &repo,
        url,
        &[update("refs/heads/topic", second)],
        &PushOptions::default(),
    )
    .unwrap();
    assert_eq!(report[0].status, PushRefStatus::UpToDate);

    // The all-or-nothing wrapper still fails on any ng.
    let err = push_with(
        &mut peer,
        &repo,
        url,
        &[update("refs/heads/main", second)],
        &PushOptions::default(),
    )
    .unwrap_err();
    assert!(
        matches!(&err, RemoteError::Rejected(m) if m == "refs/heads/main hook declined"),
        "{err}"
    );
}

/// [[sot:root/arks-remote]] 7e: push-side listing reads the receive-pack
/// advertisement.
#[test]
fn receive_pack_listing_reports_advertised_refs() {
    let mut peer = MemoryPeer::new();
    let tip = peer
        .seed_file("refs/heads/main", "README", b"one\n", "one")
        .unwrap();
    let (refs, _) = crate::ls_remote::advertised_http(
        &mut peer,
        "http://memory.test/repo.git",
        "git-receive-pack",
    )
    .unwrap();
    assert_eq!(
        refs,
        vec![crate::RemoteRef {
            name: "refs/heads/main".into(),
            oid: tip,
        }]
    );
}

#[test]
fn checkout_honors_core_autocrlf_true_and_false() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("eol-repo");
    std::fs::create_dir_all(&dir).unwrap();
    let mut repo = empty_repo(&dir);

    let blob = RawObject::new(ObjectKind::Blob, b"alpha\nbeta\n");
    let blob_oid = repo.store_mut().put(FORMAT, &blob).unwrap();
    let tree = Tree::new(vec![TreeEntry {
        mode: TreeMode::File,
        name: "note.txt".into(),
        oid: blob_oid,
    }])
    .unwrap();
    let tree_oid = repo
        .store_mut()
        .put(
            FORMAT,
            &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
        )
        .unwrap();
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.com".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: vec![],
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "eol test\n".into(),
    };
    let commit_oid = repo
        .store_mut()
        .put(
            FORMAT,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap();

    // core.autocrlf = true -> CRLF on disk
    std::fs::write(
        dir.join(".git/config"),
        b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tautocrlf = true\n",
    )
    .unwrap();
    crate::checkout_commit(&repo, &dir, &commit_oid).unwrap();
    assert_eq!(
        std::fs::read(dir.join("note.txt")).unwrap(),
        b"alpha\r\nbeta\r\n"
    );

    // core.autocrlf = false -> LF on disk (force rewrite by deleting first)
    std::fs::remove_file(dir.join("note.txt")).unwrap();
    std::fs::write(
        dir.join(".git/config"),
        b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tautocrlf = false\n",
    )
    .unwrap();
    crate::checkout_commit(&repo, &dir, &commit_oid).unwrap();
    assert_eq!(
        std::fs::read(dir.join("note.txt")).unwrap(),
        b"alpha\nbeta\n"
    );
}

#[test]
fn checkout_preserves_cr_and_bare_cr_blobs_under_autocrlf_true() {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path().join("cr-preserve");
    std::fs::create_dir_all(&dir).unwrap();
    let mut repo = empty_repo(&dir);

    let bare_cr = b"Updating files:  25% (1/4)\rUpdating files: 100% (4/4), done.\nline\r\n";
    let crlf_blob = b"one\r\ntwo\nthree\r\n";
    let lf_blob = b"alpha\nbeta\n";

    let bare_oid = repo
        .store_mut()
        .put(FORMAT, &RawObject::new(ObjectKind::Blob, bare_cr.to_vec()))
        .unwrap();
    let crlf_oid = repo
        .store_mut()
        .put(
            FORMAT,
            &RawObject::new(ObjectKind::Blob, crlf_blob.to_vec()),
        )
        .unwrap();
    let lf_oid = repo
        .store_mut()
        .put(FORMAT, &RawObject::new(ObjectKind::Blob, lf_blob.to_vec()))
        .unwrap();

    let tree = Tree::new(vec![
        TreeEntry {
            mode: TreeMode::File,
            name: "bare.log".into(),
            oid: bare_oid,
        },
        TreeEntry {
            mode: TreeMode::File,
            name: "crlf.csv".into(),
            oid: crlf_oid,
        },
        TreeEntry {
            mode: TreeMode::File,
            name: "lf.txt".into(),
            oid: lf_oid,
        },
    ])
    .unwrap();
    let tree_oid = repo
        .store_mut()
        .put(
            FORMAT,
            &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
        )
        .unwrap();
    let sig = Signature {
        name: "arks".into(),
        email: "arks@example.com".into(),
        timestamp: 1_700_000_000,
        timezone: "+0000".into(),
    };
    let commit = Commit {
        tree: tree_oid,
        parents: vec![],
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: "cr preserve\n".into(),
    };
    let commit_oid = repo
        .store_mut()
        .put(
            FORMAT,
            &RawObject::new(ObjectKind::Commit, commit.encode().unwrap()),
        )
        .unwrap();

    std::fs::write(
        dir.join(".git/config"),
        b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n\tautocrlf = true\n",
    )
    .unwrap();
    crate::checkout_commit(&repo, &dir, &commit_oid).unwrap();
    assert_eq!(std::fs::read(dir.join("bare.log")).unwrap(), bare_cr);
    assert_eq!(std::fs::read(dir.join("crlf.csv")).unwrap(), crlf_blob);
    assert_eq!(
        std::fs::read(dir.join("lf.txt")).unwrap(),
        b"alpha\r\nbeta\r\n"
    );
}
