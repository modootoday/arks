//! Gate G65 integration tests: `arks backfill` against a live loopback HTTP
//! promisor server (`blob:none` partial clone, path-grouped `--min-batch-size`,
//! nested cone-mode `--sparse`, unborn `HEAD` exit 0) and
//! `extensions.compatObjectFormat` (`sha1` <-> `sha256` config recognition,
//! fail-closed validation, and atomic `CompatObjectMap` persistence).
//!
//! Primary references:
//! - <https://git-scm.com/docs/git-backfill>
//! - <https://git-scm.com/docs/gitrepository-layout>

use arks_oid::Oid;
use arks_repo::{RepoError, Repository};
use arks_server::spawn_loopback;
use arks_store::{
    COMPAT_OBJECT_MAP_HEADER, COMPAT_OBJECT_MAP_REL_PATH, ObjectFormat, ObjectStore, StoreError,
};
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::process::{Command, Output, Stdio};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use tempfile::TempDir;

struct LoopbackServer {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<Result<(), arks_server::ServerError>>>,
}

impl LoopbackServer {
    fn start(bare_git_dir: PathBuf) -> Self {
        let (addr, stop, handle) = spawn_loopback(bare_git_dir).expect("spawn loopback http");
        Self {
            addr,
            stop,
            handle: Some(handle),
        }
    }

    fn url(&self) -> String {
        format!("http://{}/", self.addr)
    }
}

impl Drop for LoopbackServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

fn arks_cmd() -> Command {
    let null_cfg = if cfg!(windows) { "NUL" } else { "/dev/null" };
    let mut c = Command::new(env!("CARGO_BIN_EXE_arks"));
    c.env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", null_cfg)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_AUTHOR_NAME", "G65 Test")
        .env("GIT_AUTHOR_EMAIL", "g65@example.invalid")
        .env("GIT_COMMITTER_NAME", "G65 Test")
        .env("GIT_COMMITTER_EMAIL", "g65@example.invalid")
        .env("GIT_AUTHOR_DATE", "1700000000 +0000")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000");
    c
}

fn run_arks(dir: &Path, args: &[&str]) -> Output {
    arks_cmd()
        .args(args)
        .current_dir(dir)
        .stdin(Stdio::null())
        .output()
        .expect("spawn arks")
}

fn arks_ok(dir: &Path, args: &[&str]) -> String {
    let out = run_arks(dir, args);
    assert!(
        out.status.success(),
        "arks {args:?} failed (status={:?}):\nstdout={}\nstderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn parse_oid(hex: &str) -> Oid {
    Oid::from_hex(hex.trim()).expect("valid oid hex")
}

struct SeededRemote {
    _tmp: TempDir,
    server: LoopbackServer,
    /// `(blob_oid, expected_bytes)` for blobs belonging to historical commits
    /// (replaced or removed before HEAD).
    historical_blobs: Vec<(Oid, Vec<u8>)>,
    /// `(blob_oid, expected_bytes)` for blobs present in the HEAD tree.
    head_blobs: Vec<(Oid, Vec<u8>)>,
    /// `(blob_oid, expected_bytes)` for blobs inside the nested cone
    /// (`README.md`, `src/mod.txt`, `src/core/engine.txt`).
    in_cone_blobs: Vec<(Oid, Vec<u8>)>,
    /// `(blob_oid, expected_bytes)` for blobs outside the nested cone
    /// (`src/other/skip.txt`, `docs/guide.md`, `docs/notes.md`).
    out_of_cone_blobs: Vec<(Oid, Vec<u8>)>,
}

fn seed_multi_commit_remote() -> SeededRemote {
    let tmp = tempfile::tempdir().expect("tempdir");
    let src = tmp.path().join("src");
    fs::create_dir_all(src.join("src/core")).expect("mkdir src/core");
    fs::create_dir_all(src.join("src/other")).expect("mkdir src/other");
    fs::create_dir_all(src.join("docs")).expect("mkdir docs");

    arks_ok(&src, &["init", "-q", "-b", "main"]);

    // Commit 1: baseline across root, src/, src/core/, src/other/, docs/.
    let files_v1: &[(&str, &[u8])] = &[
        ("README.md", b"root-readme-v1\n"),
        ("src/mod.txt", b"src-mod-v1\n"),
        ("src/core/engine.txt", b"engine-v1-delta-seed-line\n"),
        ("src/other/skip.txt", b"other-skip-v1\n"),
        ("docs/guide.md", b"guide-v1\n"),
    ];
    for (rel, body) in files_v1 {
        fs::write(src.join(rel), body).expect("write v1 file");
    }
    arks_ok(
        &src,
        &[
            "add",
            "README.md",
            "src/mod.txt",
            "src/core/engine.txt",
            "src/other/skip.txt",
            "docs/guide.md",
        ],
    );
    arks_ok(&src, &["commit", "-q", "-m", "c1 baseline"]);

    let mut historical_blobs = Vec::new();
    let mut in_cone_blobs = Vec::new();
    let mut out_of_cone_blobs = Vec::new();

    for (rel, body) in files_v1 {
        let oid = parse_oid(&arks_ok(&src, &["rev-parse", &format!("HEAD:{rel}")]));
        if *rel != "README.md" {
            historical_blobs.push((oid, body.to_vec()));
        }
        if *rel == "README.md" || *rel == "src/mod.txt" || *rel == "src/core/engine.txt" {
            in_cone_blobs.push((oid, body.to_vec()));
        } else {
            out_of_cone_blobs.push((oid, body.to_vec()));
        }
    }

    // Commit 2: evolve files across paths and add docs/notes.md.
    let files_v2: &[(&str, &[u8])] = &[
        ("src/mod.txt", b"src-mod-v2\n"),
        (
            "src/core/engine.txt",
            b"engine-v1-delta-seed-line\nengine-v2-extra\n",
        ),
        ("src/other/skip.txt", b"other-skip-v2\n"),
        ("docs/guide.md", b"guide-v2\n"),
        ("docs/notes.md", b"notes-v2-ephemeral\n"),
    ];
    for (rel, body) in files_v2 {
        fs::write(src.join(rel), body).expect("write v2 file");
    }
    arks_ok(
        &src,
        &[
            "add",
            "src/mod.txt",
            "src/core/engine.txt",
            "src/other/skip.txt",
            "docs/guide.md",
            "docs/notes.md",
        ],
    );
    arks_ok(&src, &["commit", "-q", "-m", "c2 evolve"]);

    for (rel, body) in files_v2 {
        let oid = parse_oid(&arks_ok(&src, &["rev-parse", &format!("HEAD:{rel}")]));
        historical_blobs.push((oid, body.to_vec()));
        if *rel == "src/mod.txt" || *rel == "src/core/engine.txt" {
            in_cone_blobs.push((oid, body.to_vec()));
        } else {
            out_of_cone_blobs.push((oid, body.to_vec()));
        }
    }

    // Commit 3 (HEAD): final revisions and delete docs/notes.md.
    let files_v3: &[(&str, &[u8])] = &[
        ("src/mod.txt", b"src-mod-v3\n"),
        (
            "src/core/engine.txt",
            b"engine-v1-delta-seed-line\nengine-v2-extra\nengine-v3-tip\n",
        ),
        ("src/other/skip.txt", b"other-skip-v3\n"),
        ("docs/guide.md", b"guide-v3\n"),
    ];
    for (rel, body) in files_v3 {
        fs::write(src.join(rel), body).expect("write v3 file");
    }
    arks_ok(&src, &["rm", "-q", "docs/notes.md"]);
    arks_ok(
        &src,
        &[
            "add",
            "src/mod.txt",
            "src/core/engine.txt",
            "src/other/skip.txt",
            "docs/guide.md",
        ],
    );
    arks_ok(&src, &["commit", "-q", "-m", "c3 tip"]);

    let mut head_blobs = Vec::new();
    let head_readme = parse_oid(&arks_ok(&src, &["rev-parse", "HEAD:README.md"]));
    head_blobs.push((head_readme, b"root-readme-v1\n".to_vec()));
    for (rel, body) in files_v3 {
        let oid = parse_oid(&arks_ok(&src, &["rev-parse", &format!("HEAD:{rel}")]));
        head_blobs.push((oid, body.to_vec()));
        if *rel == "src/mod.txt" || *rel == "src/core/engine.txt" {
            in_cone_blobs.push((oid, body.to_vec()));
        } else {
            out_of_cone_blobs.push((oid, body.to_vec()));
        }
    }

    let bare = tmp.path().join("remote.git");
    arks_ok(
        tmp.path(),
        &[
            "clone",
            "-q",
            "--bare",
            src.to_str().expect("utf8 src"),
            bare.to_str().expect("utf8 bare"),
        ],
    );
    arks_ok(&bare, &["config", "uploadpack.allowFilter", "true"]);

    let server = LoopbackServer::start(bare);
    SeededRemote {
        _tmp: tmp,
        server,
        historical_blobs,
        head_blobs,
        in_cone_blobs,
        out_of_cone_blobs,
    }
}

#[test]
fn backfill_hydrates_partial_clone_blobs_in_batches_over_loopback_http() {
    let seeded = seed_multi_commit_remote();
    let work_tmp = tempfile::tempdir().expect("work tempdir");

    // 1. Standard partial clone (`--filter=blob:none`): HEAD blobs are fetched
    // for checkout, while historical commit blobs remain missing locally.
    let partial = work_tmp.path().join("partial");
    arks_ok(
        work_tmp.path(),
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            &seeded.server.url(),
            partial.to_str().expect("utf8 partial"),
        ],
    );
    let cfg = fs::read_to_string(partial.join(".git/config")).expect("read partial config");
    assert!(
        cfg.to_ascii_lowercase().contains("partialclone"),
        "expected partialClone config: {cfg}"
    );

    let repo_before = Repository::discover(&partial).expect("discover partial");
    for (oid, _) in &seeded.historical_blobs {
        assert!(
            !repo_before.store().exists(oid).expect("exists"),
            "historical blob {oid} should be missing after --filter=blob:none clone"
        );
    }

    // Run `arks backfill --min-batch-size=2` to hydrate all missing blobs in
    // path-grouped batches.
    arks_ok(&partial, &["backfill", "--min-batch-size=2"]);

    let repo_after = Repository::discover(&partial).expect("discover after backfill");
    for (oid, expected) in seeded
        .historical_blobs
        .iter()
        .chain(seeded.head_blobs.iter())
    {
        assert!(
            repo_after.store().exists(oid).expect("exists after"),
            "blob {oid} must be hydrated after backfill"
        );
        let obj = repo_after.get_object(oid).expect("read hydrated blob");
        assert_eq!(obj.payload, *expected, "payload mismatch for {oid}");
        let cli_bytes = run_arks(&partial, &["cat-file", "-p", &oid.to_hex()]);
        assert!(cli_bytes.status.success(), "cat-file failed for {oid}");
        assert_eq!(cli_bytes.stdout, *expected);
    }

    // Verify Git-compatible pack + idx + promisor layout and clean fsck.
    let pack_entries: Vec<String> = fs::read_dir(partial.join(".git/objects/pack"))
        .expect("read pack dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    let pack_count = pack_entries.iter().filter(|n| n.ends_with(".pack")).count();
    let idx_count = pack_entries.iter().filter(|n| n.ends_with(".idx")).count();
    let promisor_count = pack_entries
        .iter()
        .filter(|n| n.ends_with(".promisor"))
        .count();
    assert!(
        pack_count >= 2,
        "expected multiple batched packs for --min-batch-size=2, got {pack_entries:?}"
    );
    assert_eq!(
        pack_count, idx_count,
        "every .pack must have a sibling .idx"
    );
    assert_eq!(
        pack_count, promisor_count,
        "every promisor backfill pack must have a .promisor marker"
    );
    arks_ok(&partial, &["fsck"]);

    // 2. Partial clone with `--no-checkout`: EVERY blob (including HEAD) starts
    // missing locally, then `arks backfill --min-batch-size=2` hydrates all of them.
    let no_co = work_tmp.path().join("no-checkout");
    arks_ok(
        work_tmp.path(),
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            &seeded.server.url(),
            no_co.to_str().expect("utf8 no-checkout"),
        ],
    );
    let repo_nc_before = Repository::discover(&no_co).expect("discover no-checkout");
    for (oid, _) in seeded
        .historical_blobs
        .iter()
        .chain(seeded.head_blobs.iter())
    {
        assert!(
            !repo_nc_before
                .store()
                .exists(oid)
                .expect("exists nc before"),
            "blob {oid} should be missing after --filter=blob:none --no-checkout"
        );
    }
    arks_ok(&no_co, &["backfill", "--min-batch-size=2"]);
    let repo_nc_after = Repository::discover(&no_co).expect("discover no-checkout after");
    for (oid, expected) in seeded
        .historical_blobs
        .iter()
        .chain(seeded.head_blobs.iter())
    {
        assert_eq!(
            repo_nc_after
                .get_object(oid)
                .expect("hydrated blob after no-checkout backfill")
                .payload,
            *expected
        );
    }
    arks_ok(&no_co, &["fsck"]);
}

#[test]
fn backfill_sparse_hydrates_only_cone_paths_and_no_sparse_hydrates_rest() {
    let seeded = seed_multi_commit_remote();
    let work_tmp = tempfile::tempdir().expect("sparse tempdir");
    let sparse_dir = work_tmp.path().join("sparse");
    arks_ok(
        work_tmp.path(),
        &[
            "clone",
            "-q",
            "--filter=blob:none",
            "--no-checkout",
            &seeded.server.url(),
            sparse_dir.to_str().expect("utf8 sparse"),
        ],
    );

    // Configure a nested cone covering root files, immediate `src/*` files, and
    // everything recursively under `src/core/`, excluding `src/other/` and `docs/`.
    arks_ok(&sparse_dir, &["config", "core.sparseCheckout", "true"]);
    fs::create_dir_all(sparse_dir.join(".git/info")).expect("mkdir info");
    fs::write(
        sparse_dir.join(".git/info/sparse-checkout"),
        "/*\n!/*/\n/src/\n!/src/*/\n/src/core/\n",
    )
    .expect("write sparse-checkout");

    arks_ok(&sparse_dir, &["backfill", "--sparse", "--min-batch-size=2"]);

    let repo_sparse = Repository::discover(&sparse_dir).expect("discover sparse");
    for (oid, expected) in &seeded.in_cone_blobs {
        assert!(
            repo_sparse.store().exists(oid).expect("in-cone exists"),
            "in-cone blob {oid} must be hydrated by backfill --sparse"
        );
        assert_eq!(
            repo_sparse
                .get_object(oid)
                .expect("in-cone payload")
                .payload,
            *expected
        );
    }
    for (oid, _) in &seeded.out_of_cone_blobs {
        assert!(
            !repo_sparse.store().exists(oid).expect("out-of-cone exists"),
            "out-of-cone blob {oid} must NOT be fetched by backfill --sparse"
        );
    }

    // Running with `--no-sparse` overrides `core.sparseCheckout` and hydrates the rest.
    arks_ok(
        &sparse_dir,
        &["backfill", "--no-sparse", "--min-batch-size=2"],
    );
    let repo_full = Repository::discover(&sparse_dir).expect("discover full");
    for (oid, expected) in &seeded.out_of_cone_blobs {
        assert_eq!(
            repo_full
                .get_object(oid)
                .expect("hydrated out-of-cone blob")
                .payload,
            *expected
        );
    }
    arks_ok(&sparse_dir, &["fsck"]);
}

#[test]
fn backfill_unborn_head_is_noop_and_invalid_cli_args_keep_exit_codes() {
    let tmp = tempfile::tempdir().expect("unborn tempdir");
    let repo_dir = tmp.path().join("empty");
    fs::create_dir_all(&repo_dir).expect("mkdir empty");
    arks_ok(&repo_dir, &["init", "-q", "-b", "main"]);

    // Unborn repository without promisor remote -> exit 0.
    arks_ok(&repo_dir, &["backfill"]);

    // Unborn repository WITH a promisor remote pointing to an unreachable port ->
    // MUST still exit 0 without attempting network I/O.
    fs::write(
        repo_dir.join(".git/config"),
        "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
         [extensions]\n\tpartialClone = origin\n\
         [remote \"origin\"]\n\turl = http://127.0.0.1:1/unreachable.git\n\tpromisor = true\n",
    )
    .expect("write promisor config");
    arks_ok(&repo_dir, &["backfill", "--min-batch-size=2"]);

    // Preserve peer-accurate error exit codes: 128 on invalid batch size, 129 on bad args.
    let zero = run_arks(&repo_dir, &["backfill", "--min-batch-size=0"]);
    assert_eq!(zero.status.code(), Some(128));
    let extra = run_arks(&repo_dir, &["backfill", "unexpected-arg"]);
    assert_eq!(extra.status.code(), Some(129));
    let unknown = run_arks(&repo_dir, &["backfill", "--not-a-real-flag"]);
    assert_eq!(unknown.status.code(), Some(129));
}

#[test]
fn compat_object_format_config_recognition_and_fail_closed_guards() {
    let tmp = tempfile::tempdir().expect("compat tempdir");

    // 1. SHA-1 primary + extensions.compatObjectFormat = sha256.
    let sha1_repo = tmp.path().join("sha1-compat");
    fs::create_dir_all(&sha1_repo).expect("mkdir sha1-compat");
    arks_ok(&sha1_repo, &["init", "-q", "-b", "main"]);
    fs::write(
        sha1_repo.join(".git/config"),
        "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
         [extensions]\n\tcompatObjectFormat = sha256\n",
    )
    .expect("write sha1 compat config");
    let opened_sha1 = Repository::open(sha1_repo.join(".git")).expect("open sha1+compat");
    assert_eq!(opened_sha1.object_format(), ObjectFormat::Sha1);
    assert_eq!(
        opened_sha1.compat_object_format(),
        Some(ObjectFormat::Sha256)
    );
    assert!(opened_sha1.unknown_extensions().is_empty());
    assert!(opened_sha1.validate_extensions().is_ok());
    // CLI accepts the known v1 extension cleanly.
    arks_ok(&sha1_repo, &["status"]);
    // git-rev-parse(1), `--show-object-format=compat`.
    let compat = ["rev-parse", "--show-object-format=compat"];
    assert_eq!(arks_ok(&sha1_repo, &compat).trim_end(), "sha256");

    // 2. SHA-256 primary + extensions.compatObjectFormat = sha1.
    let sha256_repo = tmp.path().join("sha256-compat");
    fs::create_dir_all(&sha256_repo).expect("mkdir sha256-compat");
    arks_ok(
        &sha256_repo,
        &["init", "-q", "--object-format=sha256", "-b", "main"],
    );
    fs::write(
        sha256_repo.join(".git/config"),
        "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
         [extensions]\n\tobjectFormat = sha256\n\tcompatObjectFormat = sha1\n",
    )
    .expect("write sha256 compat config");
    let opened_sha256 = Repository::open(sha256_repo.join(".git")).expect("open sha256+compat");
    assert_eq!(opened_sha256.object_format(), ObjectFormat::Sha256);
    assert_eq!(
        opened_sha256.compat_object_format(),
        Some(ObjectFormat::Sha1)
    );
    assert_eq!(arks_ok(&sha256_repo, &compat).trim_end(), "sha1");
    assert!(opened_sha256.unknown_extensions().is_empty());
    assert!(opened_sha256.validate_extensions().is_ok());
    arks_ok(&sha256_repo, &["status"]);

    // 3. Duplicate and unknown compatObjectFormat values MUST fail closed.
    let invalid_cases = [
        (
            "dup-sha1",
            "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
             [extensions]\n\tcompatObjectFormat = sha1\n",
        ),
        (
            "dup-sha256",
            "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
             [extensions]\n\tobjectFormat = sha256\n\tcompatObjectFormat = sha256\n",
        ),
        (
            "unknown-hash",
            "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
             [extensions]\n\tcompatObjectFormat = sha512\n",
        ),
    ];
    for (name, cfg_text) in invalid_cases {
        let dir = tmp.path().join(name);
        fs::create_dir_all(&dir).expect("mkdir invalid case");
        arks_ok(&dir, &["init", "-q", "-b", "main"]);
        fs::write(dir.join(".git/config"), cfg_text).expect("write invalid compat config");
        let err = Repository::open(dir.join(".git"))
            .expect_err(&format!("expected fail-closed open for {name}"));
        assert!(
            matches!(err, RepoError::Store(StoreError::CompatFormat(_))),
            "unexpected error for {name}: {err:?}"
        );
        let status = run_arks(&dir, &["status"]);
        assert!(
            !status.status.success(),
            "CLI must fail closed on invalid compatObjectFormat ({name})"
        );
    }

    // 4. Under repositoryformatversion = 0, extensions.compatObjectFormat is not honored.
    let v0_repo = tmp.path().join("v0-ignored");
    fs::create_dir_all(&v0_repo).expect("mkdir v0-ignored");
    arks_ok(&v0_repo, &["init", "-q", "-b", "main"]);
    fs::write(
        v0_repo.join(".git/config"),
        "[core]\n\trepositoryformatversion = 0\n\tbare = false\n\
         [extensions]\n\tcompatObjectFormat = sha256\n",
    )
    .expect("write v0 config");
    let opened_v0 = Repository::open(v0_repo.join(".git")).expect("open v0");
    assert_eq!(opened_v0.compat_object_format(), None);
    arks_ok(&v0_repo, &["status"]);
}

#[test]
fn compat_object_map_atomic_roundtrip_and_conflict_rejection() {
    let tmp = tempfile::tempdir().expect("map tempdir");
    let repo_dir = tmp.path().join("compat-map");
    fs::create_dir_all(&repo_dir).expect("mkdir compat-map");
    arks_ok(&repo_dir, &["init", "-q", "-b", "main"]);
    fs::write(
        repo_dir.join(".git/config"),
        "[core]\n\trepositoryformatversion = 1\n\tbare = false\n\
         [extensions]\n\tcompatObjectFormat = sha256\n",
    )
    .expect("write compat config");

    let repo = Repository::open(repo_dir.join(".git")).expect("open repo");
    let mut map = repo.compat_object_map().expect("open empty map");
    assert!(map.is_empty());

    let (empty_s1, empty_s2) = map.index_blob_compat_pair(b"").expect("index empty blob");
    assert_eq!(
        empty_s1.to_hex(),
        "e69de29bb2d1d6434b8b29ae775ad8c2e48c5391"
    );
    assert_eq!(
        empty_s2.to_hex(),
        "473a0f4c3be8a93681a267e3b1e9a7dcda1185436fe141f7749120a303721813"
    );
    let (hello_s1, hello_s2) = map.index_blob_compat_pair(b"hello").expect("index hello");
    let (g65_s1, g65_s2) = map
        .index_blob_compat_pair(b"arks-v2-g65-compat-blob\n")
        .expect("index g65 blob");
    assert_eq!(map.len(), 3);

    map.save_atomic().expect("save atomic");
    let map_file = repo_dir
        .join(".git/objects")
        .join(COMPAT_OBJECT_MAP_REL_PATH);
    let raw = fs::read_to_string(&map_file).expect("read persisted tsv");
    let mut lines = raw.lines();
    assert_eq!(lines.next(), Some(COMPAT_OBJECT_MAP_HEADER));
    let persisted_rows: Vec<&str> = lines.collect();
    assert_eq!(persisted_rows.len(), 3);
    let mut sorted_rows = persisted_rows.clone();
    sorted_rows.sort();
    assert_eq!(persisted_rows, sorted_rows, "rows must be sorted by sha1");

    // Reload from disk and verify bidirectional lookup + translate.
    let mut reloaded = repo.compat_object_map().expect("reload map");
    assert_eq!(reloaded.len(), 3);
    assert_eq!(reloaded.lookup_sha256(&empty_s1), Some(empty_s2));
    assert_eq!(reloaded.lookup_sha1(&empty_s2), Some(empty_s1));
    assert_eq!(
        reloaded.translate(&hello_s1, ObjectFormat::Sha256),
        Some(hello_s2)
    );
    assert_eq!(
        reloaded.translate(&hello_s2, ObjectFormat::Sha1),
        Some(hello_s1)
    );
    assert_eq!(
        reloaded.translate(&g65_s1, ObjectFormat::Sha1),
        Some(g65_s1)
    );
    assert_eq!(
        reloaded.translate(&g65_s2, ObjectFormat::Sha256),
        Some(g65_s2)
    );

    // Reject conflicting remapping fail-closed.
    assert!(matches!(
        reloaded.insert_pair(empty_s1, hello_s2),
        Err(StoreError::CompatFormat(_))
    ));
    assert!(matches!(
        reloaded.insert_pair(hello_s1, empty_s2),
        Err(StoreError::CompatFormat(_))
    ));
    assert!(matches!(
        reloaded.insert_pair(empty_s2, empty_s1),
        Err(StoreError::CompatFormat(_))
    ));
}
