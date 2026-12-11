//! Gate `G60`: Deterministic Seeded Long-Horizon Mixed State-Machine Chaos Oracle &
//! Live Server / WebDAV / `refs/notes/arks/meta` >256 Fan-Out Round-Trip Suite.
//!
//! Spec: `.spec/sot/arks-v2-kinetic-completeness-and-integrity-verification.sot.md` §7.1.
//!
//! Verifies across Linux, macOS, and Windows:
//! 1. 4 deterministic seeds x 40 randomized interleaved steps (= 160 state-machine transitions)
//!    combining `arks` Kinetic CLI commands (`draft`, `amend`, `absorb`, `prev`, `next`, `sl`,
//!    `op log`, `undo`, `redo`, `op restore`, `split`, `fold`, `history export|import|sync`,
//!    live `kinetic disable` -> stock `git` commit -> `kinetic enable`), interleaved stock `git`
//!    mutations (`checkout`, `commit -am`, `commit --amend --no-edit` verifying `notes.rewriteRef`,
//!    `merge --no-ff`, `gc --prune=now`, `push`, `fetch`), and injected sidecar faults (orphan
//!    `.tmp` files + stale dead-PID writer pin + `clean_orphan_temps` + `gc_journal(2)`).
//!    Every single step asserts `git fsck --full --strict == 0`, zero `.jjconflict-*` trees,
//!    clean colocated `.git/HEAD` + `.git/index` + worktree (zero phantom inverse deletions),
//!    `KineticStore::verify_integrity()` + `converge_heads()` + `KineticDag::verify_integrity()`,
//!    and zero `refs/arks/*` wire leakage on `origin` (and `--mirror` at seed completion).
//! 2. Live loopback `arks serve` Smart HTTP + Kinetic REST API (`/api/v1/kinetic/*`) +
//!    WebDAV (`PROPFIND`/`LOCK`/`PUT`/`UNLOCK`/`DELETE` + dumb `GET`) interleaved chaos,
//!    followed by a 270-commit `refs/notes/arks/meta` >256-entry 2-hex fan-out lossless
//!    round-trip (`xx/<38hex>`) over Smart HTTP with zero commit trailers and 100% `ChangeUid`
//!    recovery on a fresh `git clone`.

use arks_kinetic::notes_history::{
    HISTORY_NOTES_REF, export_kinetic_history_to_notes, read_commit_history_note,
};
use arks_kinetic::{
    ChangeUid, KineticCommitSpec, KineticDag, KineticStore, RefState, RepoView, Visibility,
    is_commit_ancestor, is_kinetic_enabled,
};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_revset::{RevsetContext, evaluate};
use arks_server::{ServeHttpOptions, init_bare_repo, spawn_loopback_with_opts, update_server_info};
use arks_store::ObjectStore;
use std::collections::{BTreeMap, BTreeSet};
use std::fs::{self, File};
use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Output};
use std::sync::atomic::Ordering;
use std::thread;
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

const TEST_EMAIL: &str = "test@example.invalid";
const SEEDS: [u64; 4] = [0x6001_a1b2, 0x6002_c3d4, 0x6003_e5f6, 0x6004_789a];
const STEPS_PER_SEED: usize = 40;
const ACTION_COUNT: usize = 15;
const RACY_FILE: &str = "chaos_racy.txt";
const STOCK_TRACK_FILE: &str = "stock_track.txt";

/// Deterministic 64-bit XorShift PRNG for reproducible chaos transition schedules.
#[derive(Debug, Clone)]
struct XorShift64 {
    state: u64,
}

impl XorShift64 {
    fn new(seed: u64) -> Self {
        let init = if seed == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            seed
        };
        Self { state: init }
    }

    fn next_u64(&mut self) -> u64 {
        let mut x = self.state;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.state = x;
        x
    }

    fn next_range(&mut self, bound: usize) -> usize {
        if bound <= 1 {
            return 0;
        }
        (self.next_u64() as usize) % bound
    }

    fn next_bool(&mut self) -> bool {
        (self.next_u64() & 1) == 1
    }

    fn shuffle(&mut self, slice: &mut [usize]) {
        let n = slice.len();
        for i in (1..n).rev() {
            let j = self.next_range(i + 1);
            slice.swap(i, j);
        }
    }
}

/// Independent shadow model verifying state transitions and coverage across each seed.
#[derive(Debug)]
struct ChaosShadow {
    seed_idx: usize,
    seed: u64,
    kinetic_enabled: bool,
    known_pushed_refs: BTreeSet<String>,
    known_live_commits: BTreeSet<String>,
    ops_executed: BTreeMap<&'static str, usize>,
    racy_overwrites_verified: usize,
    notes_rewrite_verified: usize,
    redos_verified: usize,
}

impl ChaosShadow {
    fn new(seed_idx: usize, seed: u64) -> Self {
        let mut known_pushed_refs = BTreeSet::new();
        known_pushed_refs.insert("refs/heads/main".to_string());
        Self {
            seed_idx,
            seed,
            kinetic_enabled: true,
            known_pushed_refs,
            known_live_commits: BTreeSet::new(),
            ops_executed: BTreeMap::new(),
            racy_overwrites_verified: 0,
            notes_rewrite_verified: 0,
            redos_verified: 0,
        }
    }

    fn record_op(&mut self, name: &'static str) {
        *self.ops_executed.entry(name).or_insert(0) += 1;
    }
}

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
        .env("GIT_AUTHOR_NAME", "G60 Oracle")
        .env("GIT_AUTHOR_EMAIL", TEST_EMAIL)
        .env("GIT_COMMITTER_NAME", "G60 Oracle")
        .env("GIT_COMMITTER_EMAIL", TEST_EMAIL)
        .env("ARKS_ACTOR", "g60-oracle");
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

fn test_sig(ts: i64) -> Signature {
    Signature {
        name: "G60 Oracle".to_string(),
        email: TEST_EMAIL.to_string(),
        timestamp: ts,
        timezone: "+0000".to_string(),
    }
}

fn racy_payload(seed_idx: usize, step: usize, tag: u32) -> String {
    // Fixed 32-byte payload for deterministic same-length in-place racy-git overwrites.
    let s = format!("racy-{seed_idx:04}-{step:04}-payload-{tag:08x}\n");
    assert_eq!(s.len(), 32, "racy payload length must stay constant");
    s
}

fn init_stock_git_repo(root: &Path, seed_idx: usize) {
    ok(run_git(root, &["init", "-b", "main"]), "git init");
    ok(
        run_git(root, &["config", "user.name", "G60 Oracle"]),
        "git config user.name",
    );
    ok(
        run_git(root, &["config", "user.email", TEST_EMAIL]),
        "git config user.email",
    );
    ok(
        run_git(root, &["config", "core.autocrlf", "false"]),
        "git config core.autocrlf",
    );
    fs::create_dir_all(root.join("nested")).expect("create nested dir");
    fs::write(root.join("base.txt"), "base-line-1\nbase-line-2\n").expect("write base.txt");
    fs::write(root.join(STOCK_TRACK_FILE), "stock-init\n").expect("write stock_track.txt");
    fs::write(root.join(RACY_FILE), racy_payload(seed_idx, 0, 0)).expect("write chaos_racy.txt");
    fs::write(root.join("chaos_0.txt"), "chaos-0-init\n").expect("write chaos_0.txt");
    fs::write(root.join("nested/sub_0.txt"), "nested-sub-0-init\n").expect("write sub_0.txt");
    ok(run_git(root, &["add", "."]), "git add initial");
    ok(
        run_git(root, &["commit", "-m", "seed initial commit"]),
        "git commit initial",
    );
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
    let sig = test_sig(ts);
    let commit = Commit {
        tree,
        parents,
        author: sig.clone(),
        committer: sig,
        gpgsig: None,
        message: format!("{msg}\n"),
    };
    let commit_bytes = commit.encode().expect("encode commit");
    repo.store_mut()
        .put(fmt, &RawObject::new(ObjectKind::Commit, commit_bytes))
        .expect("put commit")
}

fn read_head_blob_string(repo: &Repository, file_name: &str) -> Option<String> {
    let head = repo.head_oid().ok()?;
    let commit_raw = repo.get_object(&head).ok()?;
    let commit = Commit::decode(&commit_raw.payload).ok()?;
    let tree_raw = repo.get_object(&commit.tree).ok()?;
    let tree = Tree::decode(&tree_raw.payload, repo.oid_kind()).ok()?;
    let entry = tree.entries.iter().find(|e| e.name == file_name)?;
    let blob = repo.get_object(&entry.oid).ok()?;
    String::from_utf8(blob.payload).ok()
}

fn collect_dag_tips(repo: &Repository, view: &RepoView) -> Vec<Oid> {
    let mut tip_hexes: BTreeSet<String> = BTreeSet::new();
    for state in view.refs.values() {
        for t in state.targets() {
            tip_hexes.insert(t.to_string());
        }
    }
    for ws in view.workspaces.values() {
        tip_hexes.insert(ws.commit_oid.clone());
    }
    for oids in view.change_index.values() {
        for h in oids {
            tip_hexes.insert(h.clone());
        }
    }
    for h in &view.visible_heads {
        tip_hexes.insert(h.clone());
    }
    if let Some(ref h) = view.head_oid {
        tip_hexes.insert(h.clone());
    }
    if let Ok(head) = repo.head_oid() {
        tip_hexes.insert(head.to_hex());
    }
    for prefix in ["refs/heads/", "refs/tags/"] {
        if let Ok(listed) = repo.refs().list_refs(prefix) {
            for (_, oid) in listed {
                tip_hexes.insert(oid.to_hex());
            }
        }
    }
    tip_hexes
        .into_iter()
        .filter_map(|h| Oid::from_hex(&h).ok())
        .collect()
}

fn current_wc_oid(repo: &Repository, view: &RepoView) -> Option<Oid> {
    view.workspaces
        .get("default")
        .and_then(|w| Oid::from_hex(&w.commit_oid).ok())
        .or_else(|| view.head_oid.as_deref().and_then(|h| Oid::from_hex(h).ok()))
        .or_else(|| repo.head_oid().ok())
}

fn view_objects_available(repo: &Repository, view: &RepoView) -> bool {
    for (ref_name, state) in &view.refs {
        if !(ref_name.starts_with("refs/heads/") || ref_name.starts_with("refs/tags/")) {
            continue;
        }
        if let RefState::Resolved(hex) = state {
            let Ok(oid) = Oid::from_hex(hex) else {
                return false;
            };
            if repo.get_object(&oid).is_err() {
                return false;
            }
        }
    }
    if let Some(ref h_hex) = view.head_oid {
        let Ok(oid) = Oid::from_hex(h_hex) else {
            return false;
        };
        if repo.get_object(&oid).is_err() {
            return false;
        }
    }
    if let Some(wc) = current_wc_oid(repo, view)
        && repo.get_object(&wc).is_err()
    {
        return false;
    }
    true
}

fn can_fold_default(
    repo: &Repository,
    kstore: &KineticStore,
    view: &RepoView,
    dag: &KineticDag,
) -> bool {
    let Some(wc_oid) = current_wc_oid(repo, view) else {
        return false;
    };
    let Ok(raw) = repo.get_object(&wc_oid) else {
        return false;
    };
    let Ok(commit) = Commit::decode(&raw.payload) else {
        return false;
    };
    if commit.parents.len() != 1 {
        return false;
    }
    let parent_oid = commit.parents[0];
    let ctx = RevsetContext::new(repo, kstore, dag, view);
    let mutable_set: BTreeSet<String> = evaluate("mutable()", &ctx)
        .unwrap_or_default()
        .into_iter()
        .map(|o| o.to_hex())
        .collect();
    if !mutable_set.contains(&wc_oid.to_hex()) || !mutable_set.contains(&parent_oid.to_hex()) {
        return false;
    }
    let wc_clean = kstore
        .get_or_synth_envelope(repo, &wc_oid)
        .is_ok_and(|e| e.conflict_ref.is_none());
    let parent_clean = kstore
        .get_or_synth_envelope(repo, &parent_oid)
        .is_ok_and(|e| e.conflict_ref.is_none());
    wc_clean && parent_clean
}

fn verify_step_invariants(
    root: &Path,
    bare_origin: &Path,
    shadow: &mut ChaosShadow,
    step: usize,
    action_label: &str,
    check_full_odb: bool,
) {
    let ctx = format!(
        "seed#{} (0x{:08x}) step {step} after `{action_label}`",
        shadow.seed_idx, shadow.seed
    );

    // 1. Stock `git fsck --full --strict` == 0 AND zero `.jjconflict-*` trees.
    ok(
        run_git(root, &["fsck", "--full", "--strict"]),
        &format!("{ctx}: git fsck --full --strict"),
    );
    let head_tree = ok(
        run_git(root, &["ls-tree", "-r", "HEAD"]),
        &format!("{ctx}: git ls-tree -r HEAD"),
    );
    assert!(
        !head_tree.contains(".jjconflict-"),
        "{ctx}: forbidden .jjconflict-* entry found in HEAD tree:\n{head_tree}"
    );
    if check_full_odb {
        let all_objs = ok(
            run_git(root, &["rev-list", "--all", "--objects"]),
            &format!("{ctx}: git rev-list --all --objects"),
        );
        assert!(
            !all_objs.contains(".jjconflict-"),
            "{ctx}: forbidden .jjconflict-* entry found in full ODB scan:\n{all_objs}"
        );
    }

    // 2. Colocated `.git/HEAD`, `.git/index`, and working tree consistency (zero phantom `D`).
    let porcelain = ok(
        run_git(root, &["status", "--porcelain"]),
        &format!("{ctx}: git status --porcelain"),
    );
    let has_phantom_delete = porcelain
        .lines()
        .any(|line| line.starts_with("D ") || line.starts_with(" D"));
    assert!(
        !has_phantom_delete,
        "{ctx}: phantom inverse deletion detected in git status --porcelain:\n{porcelain}"
    );
    assert!(
        porcelain.trim().is_empty(),
        "{ctx}: expected clean colocated working tree & index, got:\n{porcelain}"
    );

    let repo = Repository::open(root.join(".git"))
        .unwrap_or_else(|e| panic!("{ctx}: Repository::open failed: {e}"));
    let head_oid = repo
        .head_oid()
        .unwrap_or_else(|e| panic!("{ctx}: HEAD failed to resolve: {e}"));
    shadow.known_live_commits.insert(head_oid.to_hex());
    assert!(
        repo.refs().resolve("refs/heads/main").is_ok(),
        "{ctx}: refs/heads/main must always resolve"
    );

    // 3. K-Journal & K-DAG integrity when Kinetic mode is enabled.
    if shadow.kinetic_enabled {
        assert!(
            is_kinetic_enabled(repo.common_dir()),
            "{ctx}: expected Kinetic mode enabled"
        );
        let kstore = KineticStore::open(repo.common_dir())
            .unwrap_or_else(|e| panic!("{ctx}: KineticStore::open failed: {e}"));
        let integrity = kstore
            .verify_integrity()
            .unwrap_or_else(|e| panic!("{ctx}: verify_integrity failed: {e}"));
        assert!(
            integrity.ok && integrity.findings.is_empty(),
            "{ctx}: KineticStore::verify_integrity reported findings: {integrity:?}"
        );
        assert!(
            integrity.orphan_tmp_files.is_empty(),
            "{ctx}: unexpected orphan .tmp files left behind: {:?}",
            integrity.orphan_tmp_files
        );
        kstore
            .journal()
            .converge_heads("g60-oracle", "default")
            .unwrap_or_else(|e| panic!("{ctx}: converge_heads failed: {e}"));
        let (_heads, view) = kstore
            .journal()
            .current_view()
            .unwrap_or_else(|e| panic!("{ctx}: current_view failed: {e}"));
        let dag_tips = collect_dag_tips(&repo, &view);
        let dag = KineticDag::build_from_repo(&repo, &dag_tips)
            .unwrap_or_else(|e| panic!("{ctx}: KineticDag::build_from_repo failed: {e}"));
        dag.verify_integrity()
            .unwrap_or_else(|e| panic!("{ctx}: KineticDag::verify_integrity failed: {e}"));
    }

    // 4. Zero `refs/arks/*` wire leakage on `origin`.
    let ls_remote = ok(
        run_git(root, &["ls-remote", "origin"]),
        &format!("{ctx}: git ls-remote origin"),
    );
    assert!(
        !ls_remote.contains("refs/arks/"),
        "{ctx}: internal refs/arks/* leaked to origin:\n{ls_remote}"
    );
    let bare_repo = Repository::open(bare_origin)
        .unwrap_or_else(|e| panic!("{ctx}: open bare origin failed: {e}"));
    let leaked = bare_repo.refs().list_refs("refs/arks/").unwrap_or_default();
    assert!(
        leaked.is_empty(),
        "{ctx}: bare origin contains forbidden refs/arks/*: {leaked:?}"
    );
    for expected_ref in &shadow.known_pushed_refs {
        assert!(
            ls_remote.contains(expected_ref),
            "{ctx}: expected pushed ref `{expected_ref}` missing from origin:\n{ls_remote}"
        );
    }
}

fn step_kinetic_draft_edit_amend(
    root: &Path,
    rng: &mut XorShift64,
    shadow: &mut ChaosShadow,
    step: usize,
) -> &'static str {
    shadow.record_op("draft_edit_amend");
    let draft_msg = format!("seed-{}-step-{step}", shadow.seed_idx);
    ok(run_arks(root, &["draft", "-m", &draft_msg]), "arks draft");

    // Ensure at least one same-length racy-git overwrite is exercised per seed.
    let mode = if shadow.racy_overwrites_verified == 0 {
        1
    } else {
        rng.next_range(3)
    };
    let mut expected_racy: Option<String> = None;
    match mode {
        0 => {
            let pool = [
                "chaos_0.txt",
                "chaos_1.txt",
                "chaos_2.txt",
                "nested/sub_0.txt",
                "nested/sub_1.txt",
            ];
            let target = pool[rng.next_range(pool.len())];
            let full = root.join(target);
            if let Some(parent) = full.parent() {
                fs::create_dir_all(parent).expect("create parent");
            }
            let body = format!(
                "seed={} step={} rand={:016x}\nline-two\n",
                shadow.seed_idx,
                step,
                rng.next_u64()
            );
            fs::write(&full, body).expect("write chaos file");
        }
        1 => {
            let tag = (rng.next_u64() & 0xffff_ffff) as u32;
            let payload = racy_payload(shadow.seed_idx, step, tag);
            fs::write(root.join(RACY_FILE), &payload).expect("write racy payload");
            expected_racy = Some(payload);
        }
        _ => {
            let optional = ["chaos_1.txt", "chaos_2.txt", "nested/sub_1.txt"];
            let target = optional[rng.next_range(optional.len())];
            let full = root.join(target);
            if full.is_file() {
                fs::remove_file(&full).expect("remove optional chaos file");
            } else {
                if let Some(parent) = full.parent() {
                    fs::create_dir_all(parent).expect("create parent");
                }
                fs::write(&full, format!("recreated-{step}\n")).expect("recreate chaos file");
            }
        }
    }

    let amend_msg = format!("seed-{}-step-{step}-amended", shadow.seed_idx);
    ok(run_arks(root, &["amend", "-m", &amend_msg]), "arks amend");

    if let Some(payload) = expected_racy {
        let repo = Repository::open(root.join(".git")).expect("open repo for racy check");
        let committed = read_head_blob_string(&repo, RACY_FILE).expect("racy file in HEAD tree");
        assert_eq!(
            committed, payload,
            "same-length racy-git in-place overwrite MUST be detected and committed by arks amend"
        );
        shadow.racy_overwrites_verified += 1;
    }
    "kinetic_draft_edit_amend"
}

fn step_kinetic_absorb(root: &Path, shadow: &mut ChaosShadow, step: usize) -> &'static str {
    shadow.record_op("absorb");
    let base_file = format!("absorb_s{}_k{step}.txt", shadow.seed_idx);
    let top_file = format!("absorb_top_s{}_k{step}.txt", shadow.seed_idx);

    ok(
        run_arks(root, &["draft", "-m", &format!("absorb-base-{step}")]),
        "absorb draft base",
    );
    fs::write(
        root.join(&base_file),
        "header\nline-a-v1\nmiddle\nline-b-v1\ntail\n",
    )
    .expect("write absorb base file");
    ok(
        run_arks(root, &["amend", "-m", &format!("absorb-base-{step}")]),
        "absorb amend base",
    );

    ok(
        run_arks(root, &["draft", "-m", &format!("absorb-top-{step}")]),
        "absorb draft top",
    );
    fs::write(root.join(&top_file), format!("top-{step}\n")).expect("write absorb top file");
    ok(
        run_arks(root, &["amend", "-m", &format!("absorb-top-{step}")]),
        "absorb amend top",
    );

    // Edit line introduced in ancestor mutable draft and absorb it downward.
    let updated_content = format!("header\nline-a-absorbed-{step}\nmiddle\nline-b-v1\ntail\n");
    fs::write(root.join(&base_file), &updated_content).expect("modify absorb target");
    let absorb_raw = ok(run_arks(root, &["absorb", "--json"]), "arks absorb --json");
    let absorb_v: serde_json::Value = serde_json::from_str(&absorb_raw).expect("parse absorb json");
    let absorbed_len = absorb_v["absorbed"].as_array().map_or(0, Vec::len);
    assert!(
        absorbed_len >= 1,
        "arks absorb must attribute >=1 hunk into mutable ancestor, got:\n{absorb_raw}"
    );
    let disk_after = fs::read_to_string(root.join(&base_file)).expect("read absorbed file");
    assert_eq!(disk_after, updated_content);
    "kinetic_absorb"
}

fn step_kinetic_nav_prev_next(
    root: &Path,
    rng: &mut XorShift64,
    shadow: &mut ChaosShadow,
    step: usize,
) -> &'static str {
    shadow.record_op("nav_prev_next");
    // Reconcile any external git HEAD change before reading DAG children/parents.
    ok(run_arks(root, &["sl", "--json"]), "sl reconcile before nav");

    let repo = Repository::open(root.join(".git")).expect("open repo");
    let kstore = KineticStore::open(repo.common_dir()).expect("open kstore");
    let (_heads, view) = kstore.journal().current_view().expect("current_view");
    let dag = KineticDag::build_from_repo(&repo, &collect_dag_tips(&repo, &view)).expect("dag");
    let wc_hex = current_wc_oid(&repo, &view).expect("wc oid").to_hex();
    let parents = dag.parents_of(&wc_hex);
    let children = dag.children_of(&wc_hex);

    if !children.is_empty() && (parents.is_empty() || rng.next_bool()) {
        ok(run_arks(root, &["next", "--json"]), "arks next");
        return "kinetic_next";
    }
    if !parents.is_empty() {
        ok(run_arks(root, &["prev", "--json"]), "arks prev");
        if rng.next_bool() {
            ok(run_arks(root, &["next", "--json"]), "arks next after prev");
            return "kinetic_prev_next";
        }
        return "kinetic_prev";
    }
    let _ = step_kinetic_draft_edit_amend(root, rng, shadow, step);
    ok(run_arks(root, &["prev", "--json"]), "arks prev after draft");
    "kinetic_draft_then_prev"
}

fn step_kinetic_inspect_sl_and_op_log(root: &Path, shadow: &mut ChaosShadow) -> &'static str {
    shadow.record_op("inspect_sl_oplog");
    let sl_raw = ok(run_arks(root, &["sl", "--json"]), "arks sl --json");
    let rows: Vec<serde_json::Value> = serde_json::from_str(&sl_raw).expect("parse sl json");
    let head_hex = Repository::open(root.join(".git"))
        .expect("open repo")
        .head_oid()
        .expect("head oid")
        .to_hex();
    let wc_row = rows
        .iter()
        .find(|r| r["is_working_copy"] == true)
        .expect("working copy row in sl --json");
    assert_eq!(
        wc_row["commit_oid"].as_str(),
        Some(head_hex.as_str()),
        "arks sl working copy OID must match colocated git HEAD"
    );

    let ops_raw = ok(run_arks(root, &["op", "log", "--json"]), "arks op log");
    let ops: Vec<serde_json::Value> = serde_json::from_str(&ops_raw).expect("parse op log json");
    assert!(!ops.is_empty(), "op log must contain recorded operations");
    "kinetic_sl_and_op_log"
}

fn step_kinetic_undo_redo(
    root: &Path,
    rng: &mut XorShift64,
    shadow: &mut ChaosShadow,
    step: usize,
) -> &'static str {
    shadow.record_op("undo_redo");
    // Reconcile first so op_log[0] reflects current repo state cleanly.
    ok(
        run_arks(root, &["sl", "--json"]),
        "sl reconcile before undo/redo",
    );
    let (latest_is_undo, parent_restorable) = {
        let repo = Repository::open(root.join(".git")).expect("open repo");
        let kstore = KineticStore::open(repo.common_dir()).expect("open kstore");
        let ops = kstore.journal().op_log(4).expect("op_log");
        let is_undo = ops.first().is_some_and(|op| {
            op.description.starts_with("undo") || op.command.iter().any(|a| a == "undo")
        });
        let restorable = ops.len() >= 2
            && ops[0]
                .parent_ops
                .first()
                .and_then(|pid| kstore.journal().load_at_op(pid).ok())
                .is_some_and(|(_, parent_view)| view_objects_available(&repo, &parent_view));
        (is_undo, restorable)
    };

    if latest_is_undo && parent_restorable {
        let redo_raw = ok(run_arks(root, &["redo", "--json"]), "arks redo");
        let redo_v: serde_json::Value = serde_json::from_str(&redo_raw).expect("parse redo json");
        assert_eq!(redo_v["ok"], true);
        shadow.redos_verified += 1;
        return "kinetic_redo";
    }

    if !parent_restorable {
        // Ensure a fresh undoable draft+amend pair exists, then exercise undo -> redo.
        let _ = step_kinetic_draft_edit_amend(root, rng, shadow, step);
    }

    // The chaos mix interleaves stock Git steps, so the latest operation may be an
    // external import; undoing that needs the explicit flag (#976).
    let undo_raw = ok(
        run_arks(root, &["undo", "--include-external", "--json"]),
        "arks undo",
    );
    let undo_v: serde_json::Value = serde_json::from_str(&undo_raw).expect("parse undo json");
    assert_eq!(undo_v["ok"], true);

    if shadow.redos_verified == 0 || rng.next_bool() {
        let redo_raw = ok(run_arks(root, &["redo", "--json"]), "arks redo");
        let redo_v: serde_json::Value = serde_json::from_str(&redo_raw).expect("parse redo json");
        assert_eq!(redo_v["ok"], true);
        shadow.redos_verified += 1;
        "kinetic_undo_then_redo"
    } else {
        "kinetic_undo"
    }
}

fn step_kinetic_op_restore(
    root: &Path,
    rng: &mut XorShift64,
    shadow: &mut ChaosShadow,
    step: usize,
) -> &'static str {
    shadow.record_op("op_restore");
    ok(
        run_arks(root, &["sl", "--json"]),
        "sl reconcile before op restore",
    );

    let repo = Repository::open(root.join(".git")).expect("open repo");
    let kstore = KineticStore::open(repo.common_dir()).expect("open kstore");
    let ops = kstore.journal().op_log(12).expect("op_log");

    let mut eligible: Vec<String> = Vec::new();
    for op in ops.iter().skip(1) {
        if let Ok(view) = kstore.journal().load_view(&op.view_id)
            && view_objects_available(&repo, &view)
        {
            eligible.push(op.op_id.clone());
        }
    }
    if eligible.is_empty() {
        return step_kinetic_draft_edit_amend(root, rng, shadow, step);
    }
    let chosen = &eligible[rng.next_range(eligible.len())];
    let restore_raw = ok(
        run_arks(root, &["op", "restore", chosen, "--json"]),
        "arks op restore",
    );
    let restore_v: serde_json::Value =
        serde_json::from_str(&restore_raw).expect("parse op restore json");
    assert_eq!(restore_v["ok"], true);
    "kinetic_op_restore"
}

fn step_kinetic_split(root: &Path, shadow: &mut ChaosShadow, step: usize) -> &'static str {
    shadow.record_op("split");
    let fa = format!("split_a_s{}_k{step}.txt", shadow.seed_idx);
    let fb = format!("split_b_s{}_k{step}.txt", shadow.seed_idx);

    ok(
        run_arks(root, &["draft", "-m", &format!("pre-split-{step}")]),
        "draft before split",
    );
    fs::write(root.join(&fa), format!("split-a-{step}\n")).expect("write split a");
    fs::write(root.join(&fb), format!("split-b-{step}\n")).expect("write split b");
    ok(
        run_arks(root, &["amend", "-m", &format!("pre-split-ready-{step}")]),
        "amend before split",
    );

    let split_raw = ok(
        run_arks(
            root,
            &[
                "split",
                "--paths",
                &fa,
                "-m",
                &format!("split-1-{step}"),
                "--second",
                &format!("split-2-{step}"),
                "--json",
            ],
        ),
        "arks split",
    );
    let split_v: serde_json::Value = serde_json::from_str(&split_raw).expect("parse split json");
    assert_eq!(split_v["ok"], true);
    assert_ne!(split_v["first_commit_oid"], split_v["second_commit_oid"]);
    "kinetic_split"
}

fn step_kinetic_fold(root: &Path, shadow: &mut ChaosShadow, step: usize) -> &'static str {
    shadow.record_op("fold");
    ok(
        run_arks(root, &["sl", "--json"]),
        "sl reconcile before fold",
    );

    let eligible = {
        let repo = Repository::open(root.join(".git")).expect("open repo");
        let kstore = KineticStore::open(repo.common_dir()).expect("open kstore");
        let (_heads, view) = kstore.journal().current_view().expect("current_view");
        let dag = KineticDag::build_from_repo(&repo, &collect_dag_tips(&repo, &view)).expect("dag");
        can_fold_default(&repo, &kstore, &view, &dag)
    };

    if !eligible {
        ok(
            run_arks(root, &["draft", "-m", &format!("fold-lower-{step}")]),
            "draft fold lower",
        );
        fs::write(
            root.join(format!("fold_a_s{}_k{step}.txt", shadow.seed_idx)),
            format!("fold-a-{step}\n"),
        )
        .expect("write fold_a");
        ok(
            run_arks(root, &["amend", "-m", &format!("fold-lower-{step}")]),
            "amend fold lower",
        );

        ok(
            run_arks(root, &["draft", "-m", &format!("fold-upper-{step}")]),
            "draft fold upper",
        );
        fs::write(
            root.join(format!("fold_b_s{}_k{step}.txt", shadow.seed_idx)),
            format!("fold-b-{step}\n"),
        )
        .expect("write fold_b");
        ok(
            run_arks(root, &["amend", "-m", &format!("fold-upper-{step}")]),
            "amend fold upper",
        );
    }

    let fold_raw = ok(
        run_arks(root, &["fold", "-m", &format!("folded-{step}"), "--json"]),
        "arks fold",
    );
    let fold_v: serde_json::Value = serde_json::from_str(&fold_raw).expect("parse fold json");
    assert_eq!(fold_v["ok"], true);
    "kinetic_fold"
}

fn step_kinetic_history_roundtrip(root: &Path, shadow: &mut ChaosShadow) -> &'static str {
    shadow.record_op("history_export_import_sync");
    let exp_raw = ok(
        run_arks(root, &["history", "export", "--json"]),
        "arks history export",
    );
    let exp_v: serde_json::Value = serde_json::from_str(&exp_raw).expect("parse export json");
    assert_eq!(exp_v["ok"], true);

    let imp_raw = ok(
        run_arks(root, &["history", "import", "--json"]),
        "arks history import",
    );
    let imp_v: serde_json::Value = serde_json::from_str(&imp_raw).expect("parse import json");
    assert_eq!(imp_v["ok"], true);

    let sync_raw = ok(
        run_arks(root, &["history", "sync", "origin", "--json"]),
        "arks history sync origin",
    );
    let sync_v: serde_json::Value = serde_json::from_str(&sync_raw).expect("parse sync json");
    assert_eq!(sync_v["ok"], true);
    "kinetic_history_export_import_sync"
}

fn step_kinetic_live_mode_toggle(
    root: &Path,
    shadow: &mut ChaosShadow,
    step: usize,
) -> &'static str {
    shadow.record_op("live_mode_toggle");
    let git_dir = root.join(".git");
    let recovery_branch = format!("recovery-{}-{step}", shadow.seed_idx);

    let dis_raw = ok(
        run_arks(
            root,
            &["kinetic", "disable", "--branch", &recovery_branch, "--json"],
        ),
        "arks kinetic disable",
    );
    let dis_v: serde_json::Value = serde_json::from_str(&dis_raw).expect("parse disable json");
    assert_eq!(dis_v["ok"], true);
    shadow.kinetic_enabled = false;
    assert!(
        !is_kinetic_enabled(&git_dir),
        "Kinetic mode must report disabled immediately after disable"
    );

    let refs_while_disabled = ok(run_git(root, &["show-ref"]), "show-ref while disabled");
    assert!(
        !refs_while_disabled.contains("refs/arks/"),
        "zero refs/arks/* may exist while Kinetic is disabled:\n{refs_while_disabled}"
    );
    assert!(
        ok(
            run_git(root, &["status", "--porcelain"]),
            "status while disabled",
        )
        .trim()
        .is_empty(),
        "working tree must be clean immediately after kinetic disable"
    );

    // Pure stock git commit while Kinetic mode is disabled.
    fs::write(
        root.join(STOCK_TRACK_FILE),
        format!("disabled-stock-s{}-k{step}\n", shadow.seed_idx),
    )
    .expect("write stock file while disabled");
    ok(
        run_git(
            root,
            &[
                "commit",
                "-am",
                &format!("stock-while-disabled-{}-{step}", shadow.seed_idx),
            ],
        ),
        "stock git commit while disabled",
    );
    ok(
        run_git(root, &["fsck", "--full", "--strict"]),
        "fsck while disabled",
    );

    // Re-enable Kinetic live mid-session.
    let en_raw = ok(
        run_arks(root, &["kinetic", "enable", "--json"]),
        "arks kinetic re-enable",
    );
    let en_v: serde_json::Value = serde_json::from_str(&en_raw).expect("parse enable json");
    assert_eq!(en_v["ok"], true);
    shadow.kinetic_enabled = true;
    assert!(
        is_kinetic_enabled(&git_dir),
        "Kinetic mode must report enabled after re-enable"
    );
    "kinetic_live_mode_toggle"
}

fn step_stock_git_branch_and_amend_notes(
    root: &Path,
    rng: &mut XorShift64,
    shadow: &mut ChaosShadow,
    step: usize,
) -> &'static str {
    shadow.record_op("stock_git_commit_amend");

    let branch = format!("feat-{}", shadow.seed_idx);
    if rng.next_bool() {
        ok(
            run_git(root, &["checkout", "-B", &branch, "main"]),
            "git checkout -B feat main",
        );
    } else {
        ok(run_git(root, &["checkout", "main"]), "git checkout main");
    }

    fs::write(
        root.join(STOCK_TRACK_FILE),
        format!("stock-commit-s{}-k{step}\n", shadow.seed_idx),
    )
    .expect("write stock_track");
    ok(
        run_git(
            root,
            &[
                "commit",
                "-am",
                &format!("stock git step {}-{step}", shadow.seed_idx),
            ],
        ),
        "stock git commit -am",
    );

    // Verify `notes.rewriteRef` preserves ChangeUid across stock `git commit --amend --no-edit`.
    ok(
        run_arks(root, &["draft", "-m", &format!("note-carrier-{step}")]),
        "draft for notes.rewriteRef",
    );
    fs::write(
        root.join(STOCK_TRACK_FILE),
        format!("note-carrier-s{}-k{step}\n", shadow.seed_idx),
    )
    .expect("write note carrier file");
    ok(
        run_arks(root, &["amend", "-m", &format!("note-carrier-{step}")]),
        "amend note carrier",
    );
    ok(
        run_git(root, &["checkout", "-B", &branch]),
        "attach feat branch to note carrier",
    );

    let (old_oid, expected_uid) = {
        let repo = Repository::open(root.join(".git")).expect("open repo before stock amend");
        let oid = repo.head_oid().expect("head before stock amend");
        let note = read_commit_history_note(&repo, &oid)
            .expect("draft+amend commit must carry refs/notes/arks/meta note");
        (oid, note.change_uid)
    };

    fs::write(
        root.join(STOCK_TRACK_FILE),
        format!(
            "stock-amended-s{}-k{step}-{:08x}\n",
            shadow.seed_idx,
            rng.next_u64() as u32
        ),
    )
    .expect("modify file for stock git amend");
    ok(
        run_git(root, &["add", STOCK_TRACK_FILE]),
        "git add before stock amend",
    );
    ok(
        run_git(root, &["commit", "--amend", "--no-edit"]),
        "stock git commit --amend --no-edit",
    );

    let repo_after = Repository::open(root.join(".git")).expect("open repo after stock amend");
    let new_oid = repo_after.head_oid().expect("head after stock amend");
    assert_ne!(
        new_oid, old_oid,
        "stock git commit --amend must produce new OID"
    );
    let carried_note = read_commit_history_note(&repo_after, &new_oid).expect(
        "notes.rewriteRef must preserve refs/notes/arks/meta note across git commit --amend",
    );
    assert_eq!(
        carried_note.change_uid, expected_uid,
        "notes.rewriteRef must preserve exact ChangeUid across git commit --amend --no-edit"
    );
    shadow.notes_rewrite_verified += 1;
    "stock_git_branch_commit_amend"
}

fn step_stock_git_merge_no_ff(root: &Path, shadow: &mut ChaosShadow, step: usize) -> &'static str {
    shadow.record_op("stock_git_merge_noff");

    let side_branch = format!("merge-side-{}-{step}", shadow.seed_idx);
    let side_file = format!("merge_side_s{}_k{step}.txt", shadow.seed_idx);
    let main_file = format!("merge_main_s{}_k{step}.txt", shadow.seed_idx);

    ok(
        run_git(root, &["checkout", "-B", &side_branch, "main"]),
        "checkout side branch",
    );
    fs::write(root.join(&side_file), format!("side-{step}\n")).expect("write side file");
    ok(run_git(root, &["add", &side_file]), "add side file");
    ok(
        run_git(root, &["commit", "-m", &format!("side commit {step}")]),
        "commit side branch",
    );

    ok(run_git(root, &["checkout", "main"]), "checkout main");
    fs::write(root.join(&main_file), format!("main-{step}\n")).expect("write main file");
    ok(run_git(root, &["add", &main_file]), "add main file");
    ok(
        run_git(root, &["commit", "-m", &format!("main advance {step}")]),
        "commit main advance",
    );

    ok(
        run_git(
            root,
            &[
                "merge",
                "--no-ff",
                &side_branch,
                "-m",
                &format!("merge side {step} into main"),
            ],
        ),
        "git merge --no-ff",
    );
    "stock_git_merge_no_ff"
}

fn step_stock_git_gc_prune_now(root: &Path, shadow: &mut ChaosShadow) -> &'static str {
    shadow.record_op("stock_git_gc_prune");
    let (head_before, op_heads_before) = {
        let repo = Repository::open(root.join(".git")).expect("open repo before gc");
        let kstore = KineticStore::open(repo.common_dir()).expect("open kstore before gc");
        let head = repo.head_oid().expect("head before gc");
        let op_heads = kstore.journal().head_op_ids().expect("op heads before gc");
        (head, op_heads)
    };

    ok(run_git(root, &["gc", "--prune=now"]), "git gc --prune=now");

    let repo = Repository::open(root.join(".git")).expect("open repo after gc");
    assert!(
        repo.get_object(&head_before).is_ok(),
        "active HEAD commit must survive stock git gc --prune=now"
    );
    let kstore = KineticStore::open(repo.common_dir()).expect("open kstore after gc");
    for op_id in &op_heads_before {
        let op = kstore
            .journal()
            .load_op(op_id)
            .expect("K-Journal head op must survive git gc --prune=now");
        let _ = kstore
            .journal()
            .load_view(&op.view_id)
            .expect("K-Journal head view must survive git gc --prune=now");
    }
    "stock_git_gc_prune_now"
}

fn step_stock_git_push_fetch_origin(
    root: &Path,
    shadow: &mut ChaosShadow,
    step: usize,
) -> &'static str {
    shadow.record_op("stock_git_push_fetch");
    let can_ff_main = {
        let repo = Repository::open(root.join(".git")).expect("open repo for push check");
        match (
            repo.refs().resolve("refs/remotes/origin/main"),
            repo.refs().resolve("refs/heads/main"),
        ) {
            (Ok(origin_main), Ok(local_main)) => {
                is_commit_ancestor(&repo, &origin_main, &local_main)
            }
            (Err(_), Ok(_)) => true,
            _ => false,
        }
    };

    if can_ff_main {
        ok(
            run_git(root, &["push", "origin", "main"]),
            "git push origin main",
        );
        shadow
            .known_pushed_refs
            .insert("refs/heads/main".to_string());
    } else {
        let snap_ref = format!("refs/heads/snap-{}-{step}", shadow.seed_idx);
        let refspec = format!("HEAD:{snap_ref}");
        ok(
            run_git(root, &["push", "origin", &refspec]),
            "git push origin snapshot branch",
        );
        shadow.known_pushed_refs.insert(snap_ref);
    }

    ok(run_git(root, &["fetch", "origin"]), "git fetch origin");
    "stock_git_push_fetch_origin"
}

fn step_fault_inject_sidecar_and_gc_journal(
    root: &Path,
    shadow: &mut ChaosShadow,
    step: usize,
) -> &'static str {
    shadow.record_op("fault_inject_sidecar");
    let common_dir = root.join(".git");
    let kroot = common_dir.join("arks").join("kinetic");

    let orphan_paths = [
        kroot
            .join("journal")
            .join("ops")
            .join(format!("orphan-s{}-k{step}.tmp", shadow.seed_idx)),
        kroot
            .join("journal")
            .join("views")
            .join(format!("orphan-s{}-k{step}.tmp", shadow.seed_idx)),
        kroot
            .join("meta")
            .join(format!("orphan-s{}-k{step}.tmp", shadow.seed_idx)),
        kroot
            .join("workspaces")
            .join(format!("default.dirstate.s{}-k{step}.tmp", shadow.seed_idx)),
        kroot
            .join("dag")
            .join(format!("orphan-s{}-k{step}.tmp", shadow.seed_idx)),
    ];
    for p in &orphan_paths {
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("create sidecar dir");
        }
        fs::write(p, b"partial-crash-residue").expect("plant orphan .tmp");
    }

    // Plant a stale writer pin owned by a dead PID (`99999999`) with an aged mtime so
    // `gc_journal` reclaims it cleanly on Linux, macOS, and Windows.
    let pins_dir = kroot.join("journal").join("pins");
    fs::create_dir_all(&pins_dir).expect("create pins dir");
    let stale_pin = pins_dir.join(format!("99999999-{step}.pin"));
    let pin_payload = br#"{"pid":99999999,"started_ms":1,"parent_ops":[]}"#;
    {
        let mut f = File::create(&stale_pin).expect("create stale pin");
        f.write_all(pin_payload).expect("write stale pin");
        if let Some(old_ts) = SystemTime::now().checked_sub(Duration::from_secs(60)) {
            let _ = f.set_modified(old_ts);
        }
    }

    let kstore = KineticStore::open(&common_dir).expect("open kstore for fault recovery");
    let live_heads_before = kstore
        .journal()
        .head_op_ids()
        .expect("heads before fault gc");
    assert!(
        !live_heads_before.is_empty(),
        "journal must have >=1 live head before fault recovery"
    );

    let pre_report = kstore.verify_integrity().expect("verify before clean");
    assert!(
        pre_report.ok && pre_report.findings.is_empty(),
        "orphan .tmp files must not report store corruption: {pre_report:?}"
    );
    assert!(
        pre_report.orphan_tmp_files.len() >= orphan_paths.len(),
        "verify_integrity must detect all planted orphan .tmp files: {:?}",
        pre_report.orphan_tmp_files
    );

    let removed = kstore.clean_orphan_temps().expect("clean_orphan_temps");
    assert!(
        removed >= orphan_paths.len(),
        "clean_orphan_temps must remove all planted .tmp files (removed={removed})"
    );

    let gc_rep = kstore.journal().gc_journal(2).expect("gc_journal(2)");
    assert!(
        gc_rep.retained_ops >= 1,
        "gc_journal must retain active ops: {gc_rep:?}"
    );
    assert!(
        !stale_pin.exists(),
        "stale dead-PID writer pin must be reclaimed by gc_journal"
    );

    for head_id in &live_heads_before {
        let op = kstore
            .journal()
            .load_op(head_id)
            .expect("live head op must never be lost across gc_journal");
        let _ = kstore
            .journal()
            .load_view(&op.view_id)
            .expect("live head view must never be lost across gc_journal");
    }

    let post_report = kstore.verify_integrity().expect("verify after clean+gc");
    assert!(
        post_report.ok
            && post_report.findings.is_empty()
            && post_report.orphan_tmp_files.is_empty(),
        "store must be 100% clean after clean_orphan_temps + gc_journal: {post_report:?}"
    );
    "fault_inject_orphan_tmp_and_stale_pin"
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
                    thread::sleep(Duration::from_millis(15));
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
    s.write_all(req.as_bytes()).expect("write request headers");
    if !body.is_empty() {
        s.write_all(body).expect("write request body");
    }
    let mut raw = Vec::new();
    s.read_to_end(&mut raw).expect("read http response");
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

fn extract_header_value(headers: &str, name: &str) -> Option<String> {
    for line in headers.lines().skip(1) {
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case(name)
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

#[test]
fn g60_seeded_long_horizon_mixed_git_kinetic_state_machine_chaos() {
    if !has_stock_git() {
        return;
    }

    for (seed_idx, &seed) in SEEDS.iter().enumerate() {
        let tmp = TempDir::new().expect("create seed tempdir");
        let root = tmp.path().join("work");
        let bare_origin = tmp.path().join("origin.git");
        let mirror_bare = tmp.path().join("mirror.git");
        fs::create_dir_all(&root).expect("create work dir");

        ok(
            run_git(
                tmp.path(),
                &[
                    "init",
                    "--bare",
                    "-b",
                    "main",
                    bare_origin.to_str().expect("bare path utf-8"),
                ],
            ),
            "init bare origin",
        );
        init_stock_git_repo(&root, seed_idx);
        ok(
            run_git(
                &root,
                &[
                    "remote",
                    "add",
                    "origin",
                    bare_origin.to_str().expect("bare path utf-8"),
                ],
            ),
            "add origin",
        );
        ok(
            run_git(&root, &["push", "-u", "origin", "main"]),
            "initial push main",
        );
        ok(
            run_arks(&root, &["kinetic", "enable", "--json"]),
            "initial kinetic enable",
        );

        let mut rng = XorShift64::new(seed);
        let mut shadow = ChaosShadow::new(seed_idx, seed);

        // Build a deterministic 40-step schedule per seed: a shuffled permutation of all 15
        // operation families (guaranteeing full interaction coverage on every seed) followed
        // by 25 purely PRNG-selected transitions.
        let mut schedule: Vec<usize> = (0..ACTION_COUNT).collect();
        rng.shuffle(&mut schedule);
        while schedule.len() < STEPS_PER_SEED {
            schedule.push(rng.next_range(ACTION_COUNT));
        }

        for (step, &action) in schedule.iter().enumerate() {
            let label = match action {
                0 => step_kinetic_draft_edit_amend(&root, &mut rng, &mut shadow, step),
                1 => step_kinetic_absorb(&root, &mut shadow, step),
                2 => step_kinetic_nav_prev_next(&root, &mut rng, &mut shadow, step),
                3 => step_kinetic_inspect_sl_and_op_log(&root, &mut shadow),
                4 => step_kinetic_undo_redo(&root, &mut rng, &mut shadow, step),
                5 => step_kinetic_op_restore(&root, &mut rng, &mut shadow, step),
                6 => step_kinetic_split(&root, &mut shadow, step),
                7 => step_kinetic_fold(&root, &mut shadow, step),
                8 => step_kinetic_history_roundtrip(&root, &mut shadow),
                9 => step_kinetic_live_mode_toggle(&root, &mut shadow, step),
                10 => step_stock_git_branch_and_amend_notes(&root, &mut rng, &mut shadow, step),
                11 => step_stock_git_merge_no_ff(&root, &mut shadow, step),
                12 => step_stock_git_gc_prune_now(&root, &mut shadow),
                13 => step_stock_git_push_fetch_origin(&root, &mut shadow, step),
                _ => step_fault_inject_sidecar_and_gc_journal(&root, &mut shadow, step),
            };

            let check_full_odb = (step + 1) % 10 == 0 || step + 1 == STEPS_PER_SEED;
            verify_step_invariants(
                &root,
                &bare_origin,
                &mut shadow,
                step,
                label,
                check_full_odb,
            );
        }

        // End-of-seed exhaustive ODB, mirror isolation, and coverage assertions.
        assert!(
            shadow.racy_overwrites_verified >= 1,
            "seed#{seed_idx}: expected >=1 verified same-length racy-git overwrite"
        );
        assert!(
            shadow.notes_rewrite_verified >= 1,
            "seed#{seed_idx}: expected >=1 verified notes.rewriteRef preservation"
        );
        assert!(
            shadow.redos_verified >= 1,
            "seed#{seed_idx}: expected >=1 verified arks redo transition"
        );
        assert!(
            !shadow.known_live_commits.is_empty() && shadow.ops_executed.len() >= ACTION_COUNT,
            "seed#{seed_idx}: expected all {ACTION_COUNT} chaos action families executed, got {:?}",
            shadow.ops_executed
        );

        let full_odb = ok(
            run_git(&root, &["rev-list", "--all", "--objects"]),
            "end-of-seed rev-list --all --objects",
        );
        assert!(
            !full_odb.contains(".jjconflict-"),
            "seed#{seed_idx}: forbidden .jjconflict-* found in end-of-seed ODB:\n{full_odb}"
        );

        ok(
            run_git(
                tmp.path(),
                &[
                    "init",
                    "--bare",
                    "-b",
                    "main",
                    mirror_bare.to_str().expect("mirror path utf-8"),
                ],
            ),
            "init bare mirror",
        );
        ok(
            run_arks(
                &root,
                &[
                    "push",
                    "--mirror",
                    mirror_bare.to_str().expect("mirror path utf-8"),
                ],
            ),
            "arks push --mirror",
        );
        let mirror_refs = ok(
            run_git(
                tmp.path(),
                &[
                    "ls-remote",
                    mirror_bare.to_str().expect("mirror path utf-8"),
                ],
            ),
            "ls-remote mirror",
        );
        assert!(
            mirror_refs.contains("refs/heads/main"),
            "seed#{seed_idx}: mirror missing refs/heads/main:\n{mirror_refs}"
        );
        assert!(
            !mirror_refs.contains("refs/arks/"),
            "seed#{seed_idx}: arks push --mirror leaked internal refs/arks/*:\n{mirror_refs}"
        );

        ok(
            run_git(&root, &["fsck", "--full", "--strict"]),
            "end-of-seed local fsck",
        );
        ok(
            run_git(&bare_origin, &["fsck", "--full", "--strict"]),
            "end-of-seed origin fsck",
        );
        ok(
            run_git(&mirror_bare, &["fsck", "--full", "--strict"]),
            "end-of-seed mirror fsck",
        );
    }
}

#[test]
fn g60_serve_smart_http_kinetic_api_webdav_and_256_notes_fanout_chaos() {
    if !has_stock_git() {
        return;
    }

    let tmp = TempDir::new().expect("create tempdir");
    let bare = init_bare_repo(tmp.path(), "g60_srv", "G60 Live Chaos Server")
        .expect("init bare server repo");

    // Seed initial `main` commit plus hidden `refs/arks/keep/*` probe ref on server.
    let c0_oid = {
        let mut srv_repo = Repository::open(&bare).expect("open bare server repo");
        let c0 = put_commit(
            &mut srv_repo,
            Vec::new(),
            &[("README.md", b"# G60 Chaos Server\n")],
            "server initial commit",
            1_700_000_001,
        );
        srv_repo
            .refs_mut()
            .update("refs/heads/main", &c0, None)
            .expect("set main");
        srv_repo
            .refs_mut()
            .set_symbolic("HEAD", "refs/heads/main")
            .expect("set HEAD");
        srv_repo
            .refs_mut()
            .update("refs/arks/keep/server_hidden_probe", &c0, None)
            .expect("seed hidden keep ref");
        update_server_info(&srv_repo).expect("update_server_info");
        c0
    };
    let c0_hex = c0_oid.to_hex();

    // Spawn live loopback `arks serve` handling Smart HTTP + Kinetic REST API + WebDAV + Dumb GET.
    let (addr, stop, handle) = spawn_loopback_with_opts(bare.clone(), ServeHttpOptions::default())
        .expect("spawn loopback arks serve");
    let server_url = format!("http://{addr}/");

    // Clone via stock `git` over Smart HTTP.
    let smart_client = tmp.path().join("smart_client");
    ok(
        run_git(
            tmp.path(),
            &[
                "clone",
                &server_url,
                smart_client.to_str().expect("smart_client path"),
            ],
        ),
        "stock git clone from arks serve",
    );
    ok(
        run_git(&smart_client, &["config", "user.name", "G60 Oracle"]),
        "cfg name",
    );
    ok(
        run_git(&smart_client, &["config", "user.email", TEST_EMAIL]),
        "cfg email",
    );
    ok(
        run_git(&smart_client, &["config", "core.autocrlf", "false"]),
        "cfg autocrlf",
    );
    ok(
        run_git(&smart_client, &["checkout", "-b", "smart-http"]),
        "checkout -b smart-http",
    );

    // Part A: 5 interleaved rounds of Kinetic REST API writes/reads, Smart HTTP stock `git push`,
    // and WebDAV LOCK/PUT/UNLOCK/GET on the same live server.
    for round in 0..5usize {
        // 1. Kinetic REST API headless commit directly onto `refs/heads/main`.
        let headless_path = format!("headless_r{round}.txt");
        let headless_content = format!("headless-round-{round}-content\n");
        let commit_body = serde_json::json!({
            "base_rev": "main",
            "target_ref": "refs/heads/main",
            "message": format!("headless kinetic commit round {round}"),
            "files": [{ "path": headless_path, "content": headless_content }],
            "actor": "g60-agent",
            "auto_rebase": true
        })
        .to_string();
        let (st_commit, _, commit_resp) = http_raw(
            addr,
            "POST",
            "/api/v1/kinetic/commit",
            &[("Content-Type", "application/json")],
            commit_body.as_bytes(),
        );
        assert_eq!(
            st_commit, 201,
            "round {round}: POST /api/v1/kinetic/commit failed ({st_commit}): {commit_resp}"
        );
        let commit_v: serde_json::Value =
            serde_json::from_str(&commit_resp).expect("parse commit resp");
        assert_eq!(commit_v["ok"], true);
        let h_commit_oid = commit_v["commit_oid"]
            .as_str()
            .expect("commit_oid")
            .to_string();
        let h_tree_oid = commit_v["tree_oid"].as_str().expect("tree_oid").to_string();
        let h_uid = commit_v["change_uid"]
            .as_str()
            .expect("change_uid")
            .to_string();

        // 2. Kinetic REST API attestation write + read + graph/op_log/topology/tree/blob queries.
        let attest_body = serde_json::json!({
            "change_uid": h_uid,
            "commit_oid": h_commit_oid,
            "tree_oid": h_tree_oid,
            "policy_id": format!("g60-round-{round}"),
            "command": ["arks", "--version"],
            "exit_code": 0,
            "stdout": "ok"
        })
        .to_string();
        let (st_att_post, _, att_post_body) = http_raw(
            addr,
            "POST",
            "/api/v1/kinetic/attest",
            &[("Content-Type", "application/json")],
            attest_body.as_bytes(),
        );
        assert_eq!(
            st_att_post, 201,
            "round {round}: POST /api/v1/kinetic/attest failed ({st_att_post}): {att_post_body}"
        );
        let att_post_v: serde_json::Value =
            serde_json::from_str(&att_post_body).expect("parse attest post");
        assert_eq!(att_post_v["chain_valid"], true);

        let (st_graph, _, graph_body) = http_raw(addr, "GET", "/api/v1/kinetic/graph", &[], &[]);
        assert_eq!(
            st_graph, 200,
            "round {round}: GET /api/v1/kinetic/graph failed: {graph_body}"
        );
        let graph_v: serde_json::Value =
            serde_json::from_str(&graph_body).expect("parse kinetic graph json");
        assert_eq!(graph_v["ok"], true);
        assert_eq!(graph_v["kinetic_enabled"], true);
        assert!(
            graph_v["nodes"]
                .as_array()
                .expect("nodes array")
                .iter()
                .any(|n| n["commit_oid"].as_str() == Some(h_commit_oid.as_str())),
            "round {round}: /api/v1/kinetic/graph missing newly landed commit {h_commit_oid}"
        );
        assert!(
            !graph_v["op_log"].as_array().expect("op_log").is_empty(),
            "round {round}: /api/v1/kinetic/graph op_log must be non-empty"
        );

        let (st_tree, _, tree_body) =
            http_raw(addr, "GET", "/api/v1/kinetic/tree?rev=main", &[], &[]);
        assert_eq!(st_tree, 200, "GET /api/v1/kinetic/tree failed: {tree_body}");
        assert!(tree_body.contains(&headless_path));

        let blob_url = format!("/api/v1/kinetic/blob?rev=main&path={headless_path}");
        let (st_blob, _, blob_body) = http_raw(addr, "GET", &blob_url, &[], &[]);
        assert_eq!(st_blob, 200, "GET /api/v1/kinetic/blob failed: {blob_body}");
        let blob_v: serde_json::Value = serde_json::from_str(&blob_body).expect("parse blob json");
        assert_eq!(blob_v["content"].as_str(), Some(headless_content.as_str()));

        let (st_topo, _, topo_body) = http_raw(addr, "GET", "/api/v1/kinetic/topology", &[], &[]);
        assert_eq!(
            st_topo, 200,
            "GET /api/v1/kinetic/topology failed: {topo_body}"
        );

        let (st_att_get, _, att_get_body) = http_raw(
            addr,
            "GET",
            &format!("/api/v1/kinetic/attest?change_uid={h_uid}"),
            &[],
            &[],
        );
        assert_eq!(
            st_att_get, 200,
            "GET /api/v1/kinetic/attest failed: {att_get_body}"
        );
        let att_get_v: serde_json::Value =
            serde_json::from_str(&att_get_body).expect("parse attest get");
        assert!(
            !att_get_v["attestations"]
                .as_array()
                .expect("attestations")
                .is_empty()
        );

        // 3. Interleaved stock `git push` over Smart HTTP on both `smart-http` and `main`.
        if round % 2 == 0 {
            ok(
                run_git(&smart_client, &["checkout", "main"]),
                "checkout main",
            );
            ok(run_git(&smart_client, &["fetch", "origin"]), "fetch origin");
            ok(
                run_git(&smart_client, &["merge", "--ff-only", "origin/main"]),
                "ff-only merge origin/main",
            );
            let sm_file = format!("smart_main_r{round}.txt");
            fs::write(smart_client.join(&sm_file), format!("smart-main-{round}\n"))
                .expect("write smart main file");
            ok(run_git(&smart_client, &["add", &sm_file]), "add smart main");
            ok(
                run_git(
                    &smart_client,
                    &["commit", "-m", &format!("smart main r{round}")],
                ),
                "commit smart main",
            );
            ok(
                run_git(&smart_client, &["push", "origin", "main"]),
                "Smart HTTP git push origin main",
            );
            ok(
                run_git(&smart_client, &["checkout", "smart-http"]),
                "checkout smart-http",
            );
        }

        let sb_file = format!("smart_branch_r{round}.txt");
        fs::write(
            smart_client.join(&sb_file),
            format!("smart-branch-{round}\n"),
        )
        .expect("write smart branch file");
        ok(
            run_git(&smart_client, &["add", &sb_file]),
            "add smart branch",
        );
        ok(
            run_git(
                &smart_client,
                &[
                    "commit",
                    "-m",
                    &format!("smart-http branch commit r{round}"),
                ],
            ),
            "commit smart-http",
        );
        ok(
            run_git(&smart_client, &["push", "origin", "smart-http"]),
            "Smart HTTP git push origin smart-http",
        );
        let smart_tip_hex = ok(run_git(&smart_client, &["rev-parse", "HEAD"]), "smart tip")
            .trim()
            .to_string();

        // 4. Headless Kinetic REST API `patch` + algebraic `merge-check` between `main` & `smart-http`.
        let patch_body = serde_json::json!({
            "base_rev": "main",
            "files": [{ "path": format!("patch_probe_r{round}.txt"), "content": "probe\n" }]
        })
        .to_string();
        let (st_patch, _, patch_resp) = http_raw(
            addr,
            "POST",
            "/api/v1/kinetic/patch",
            &[("Content-Type", "application/json")],
            patch_body.as_bytes(),
        );
        assert_eq!(
            st_patch, 200,
            "POST /api/v1/kinetic/patch failed: {patch_resp}"
        );

        let merge_body = serde_json::json!({
            "base_rev": c0_hex,
            "ours_rev": "main",
            "theirs_rev": "smart-http"
        })
        .to_string();
        let (st_merge, _, merge_resp) = http_raw(
            addr,
            "POST",
            "/api/v1/kinetic/merge-check",
            &[("Content-Type", "application/json")],
            merge_body.as_bytes(),
        );
        assert_eq!(
            st_merge, 200,
            "POST /api/v1/kinetic/merge-check failed: {merge_resp}"
        );
        let merge_v: serde_json::Value =
            serde_json::from_str(&merge_resp).expect("parse merge-check json");
        assert_eq!(merge_v["clean"], true);
        assert_eq!(merge_v["has_conflicts"], false);

        // 5. Interleaved WebDAV PROPFIND + LOCK + unlocked-423 + locked-PUT + UNLOCK + dumb GET.
        let (st_prop, _, prop_body) = http_raw(addr, "PROPFIND", "/", &[], &[]);
        assert_eq!(st_prop, 207, "WebDAV PROPFIND failed: {prop_body}");
        assert!(prop_body.contains("supportedlock"));

        let (st_lock, lock_hdrs, lock_body) =
            http_raw(addr, "LOCK", "/refs/heads/dav-chaos", &[], &[]);
        assert_eq!(st_lock, 200, "WebDAV LOCK failed: {lock_body}");
        let lock_token = extract_header_value(&lock_hdrs, "Lock-Token")
            .expect("WebDAV LOCK must return Lock-Token header");

        let ref_payload = format!("{smart_tip_hex}\n");
        let (st_locked_err, _, _) = http_raw(
            addr,
            "PUT",
            "/refs/heads/dav-chaos",
            &[],
            ref_payload.as_bytes(),
        );
        assert_eq!(
            st_locked_err, 423,
            "WebDAV PUT without Lock-Token must return 423 Locked"
        );

        let (st_put, _, put_body) = http_raw(
            addr,
            "PUT",
            "/refs/heads/dav-chaos",
            &[("Lock-Token", &lock_token)],
            ref_payload.as_bytes(),
        );
        assert_eq!(st_put, 201, "WebDAV locked PUT failed: {put_body}");

        let (st_unlock, _, unlock_body) = http_raw(
            addr,
            "UNLOCK",
            "/refs/heads/dav-chaos",
            &[("Lock-Token", &lock_token)],
            &[],
        );
        assert_eq!(st_unlock, 204, "WebDAV UNLOCK failed: {unlock_body}");

        let (st_dav_get, _, dav_get_body) =
            http_raw(addr, "GET", "/refs/heads/dav-chaos", &[], &[]);
        assert_eq!(
            st_dav_get, 200,
            "WebDAV/dumb GET ref failed: {dav_get_body}"
        );
        assert_eq!(dav_get_body.trim(), smart_tip_hex.as_str());

        // Internal `refs/arks/*` isolation over WebDAV and dumb HTTP.
        let (st_dav_forbidden, _, _) = http_raw(
            addr,
            "PUT",
            "/refs/arks/keep/dav-injected",
            &[],
            ref_payload.as_bytes(),
        );
        assert_eq!(
            st_dav_forbidden, 403,
            "WebDAV PUT on refs/arks/* must return 403"
        );
        let (st_hidden_get, _, _) =
            http_raw(addr, "GET", "/refs/arks/keep/server_hidden_probe", &[], &[]);
        assert_eq!(
            st_hidden_get, 404,
            "dumb GET on refs/arks/* must return 404"
        );
    }

    // Verify WebDAV DELETE cleans up `refs/heads/dav-chaos` and headless API refuses `refs/arks/*`.
    let (st_dav_del, _, del_body) = http_raw(addr, "DELETE", "/refs/heads/dav-chaos", &[], &[]);
    assert_eq!(st_dav_del, 204, "WebDAV DELETE failed: {del_body}");
    let (st_dav_gone, _, _) = http_raw(addr, "GET", "/refs/heads/dav-chaos", &[], &[]);
    assert_eq!(st_dav_gone, 404, "deleted dav-chaos ref must return 404");

    let evil_api_body = serde_json::json!({
        "base_rev": "main",
        "target_ref": "refs/arks/keep/api-injected",
        "message": "must be blocked",
        "files": [{ "path": "evil.txt", "content": "no\n" }],
        "auto_rebase": false
    })
    .to_string();
    let (st_evil_api, _, _) = http_raw(
        addr,
        "POST",
        "/api/v1/kinetic/commit",
        &[("Content-Type", "application/json")],
        evil_api_body.as_bytes(),
    );
    assert_eq!(
        st_evil_api, 403,
        "headless Kinetic commit targeting refs/arks/* must return 403"
    );

    // Part B: 270-commit `refs/notes/arks/meta` >256-entry fan-out lossless round-trip!
    const NOTES_COMMIT_COUNT: usize = 270;
    let notes_src = tmp.path().join("notes_src");
    fs::create_dir_all(&notes_src).expect("create notes_src");
    init_stock_git_repo(&notes_src, 99);
    ok(
        run_git(&notes_src, &["config", "arks.history.trailer", "never"]),
        "disable commit trailers",
    );
    ok(
        run_git(&notes_src, &["remote", "add", "origin", &server_url]),
        "add server origin to notes_src",
    );
    ok(
        run_arks(&notes_src, &["kinetic", "enable", "--json"]),
        "enable kinetic on notes_src",
    );

    let mut expected_uids: BTreeMap<String, String> = BTreeMap::new();
    let mut ordered_oids: Vec<String> = Vec::with_capacity(NOTES_COMMIT_COUNT);
    {
        let mut src_repo = Repository::open(notes_src.join(".git")).expect("open notes_src");
        let kstore = KineticStore::open(src_repo.common_dir()).expect("open notes_src kstore");
        let fmt = src_repo.object_format();
        let mut parent = src_repo.head_oid().expect("notes_src base head");

        for i in 0..NOTES_COMMIT_COUNT {
            let blob = src_repo
                .store_mut()
                .put(
                    fmt,
                    &RawObject::new(
                        ObjectKind::Blob,
                        format!("fanout-entry-{i:03}\n").into_bytes(),
                    ),
                )
                .expect("put fanout blob");
            let tree_bytes = Tree {
                entries: vec![TreeEntry {
                    mode: TreeMode::File,
                    name: "fanout.txt".to_string(),
                    oid: blob,
                }],
            }
            .encode()
            .expect("encode fanout tree");
            let tree_oid = src_repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Tree, tree_bytes))
                .expect("put fanout tree");
            let uid = ChangeUid::generate();
            let sig = test_sig(1_700_100_000 + i as i64);
            let (commit_oid, _env) = kstore
                .create_kinetic_commit(
                    &mut src_repo,
                    KineticCommitSpec {
                        tree_oid,
                        parents: vec![parent],
                        author: sig.clone(),
                        committer: sig,
                        message: format!("fanout commit {i:03}\n"),
                        change_uid: uid,
                        predecessors: Vec::new(),
                        conflict_manifest: None,
                        provenance: None,
                        visibility: Visibility::Draft,
                        emit_change_id_trailer: false,
                    },
                )
                .expect("create kinetic commit");
            let hex = commit_oid.to_hex();
            expected_uids.insert(hex.clone(), uid.to_base32());
            ordered_oids.push(hex);
            parent = commit_oid;
        }

        src_repo
            .refs_mut()
            .update("refs/heads/fanout-270", &parent, None)
            .expect("create fanout-270 branch");

        let export_rep =
            export_kinetic_history_to_notes(&mut src_repo, &kstore, test_sig(1_700_200_000))
                .expect("export 270 history notes");
        assert!(
            export_rep.exported >= NOTES_COMMIT_COUNT
                && export_rep.total_notes >= NOTES_COMMIT_COUNT,
            "expected >= {NOTES_COMMIT_COUNT} exported notes, got: {export_rep:?}"
        );

        // Verify the Git notes root tree strictly uses 2-hex-char fan-out subtrees (`xx/<38hex>`).
        let notes_tip = src_repo
            .refs()
            .resolve(HISTORY_NOTES_REF)
            .expect("resolve refs/notes/arks/meta");
        let notes_commit = Commit::decode(
            &src_repo
                .get_object(&notes_tip)
                .expect("notes commit")
                .payload,
        )
        .expect("decode notes commit");
        let root_tree = Tree::decode(
            &src_repo
                .get_object(&notes_commit.tree)
                .expect("notes root tree")
                .payload,
            src_repo.oid_kind(),
        )
        .expect("decode notes root tree");
        assert!(
            !root_tree.entries.is_empty(),
            "notes root tree must contain fan-out buckets"
        );
        for entry in &root_tree.entries {
            assert!(
                entry.mode.is_tree()
                    && entry.name.len() == 2
                    && entry.name.bytes().all(|b| b.is_ascii_hexdigit()),
                "expected 2-hex-char fan-out subtree in refs/notes/arks/meta root, got: {entry:?}"
            );
        }
    }

    // Confirm fan-out layout via stock `git ls-tree -r refs/notes/arks/meta` (`xx/<38hex>`).
    let ls_notes = ok(
        run_git(&notes_src, &["ls-tree", "-r", HISTORY_NOTES_REF]),
        "git ls-tree -r refs/notes/arks/meta",
    );
    let mut fanout_paths = 0usize;
    for line in ls_notes.lines() {
        let path = line
            .split_once('\t')
            .map(|(_, p)| p.trim())
            .expect("ls-tree tab path");
        let (bucket, rest) = path
            .split_once('/')
            .unwrap_or_else(|| panic!("expected 2-hex fan-out path xx/<38hex>, got `{path}`"));
        assert_eq!(bucket.len(), 2, "bucket `{bucket}` must be 2 hex chars");
        assert_eq!(rest.len(), 38, "leaf `{rest}` must be 38 hex chars");
        assert!(
            bucket.bytes().all(|b| b.is_ascii_hexdigit())
                && rest.bytes().all(|b| b.is_ascii_hexdigit()),
            "fan-out path `{path}` must be pure hex"
        );
        fanout_paths += 1;
    }
    assert_eq!(
        fanout_paths, NOTES_COMMIT_COUNT,
        "expected {NOTES_COMMIT_COUNT} fan-out note entries in refs/notes/arks/meta"
    );

    // Push `fanout-270` branch and `refs/notes/arks/meta` to live `arks serve` over Smart HTTP.
    ok(
        run_git(&notes_src, &["push", "origin", "fanout-270"]),
        "push fanout-270 branch to arks serve",
    );
    let push_notes_raw = ok(
        run_arks(&notes_src, &["history", "sync", "origin", "--json"]),
        "arks history sync origin (push 270 fan-out notes)",
    );
    let push_notes_v: serde_json::Value =
        serde_json::from_str(&push_notes_raw).expect("parse push notes json");
    assert_eq!(push_notes_v["ok"], true);
    assert_eq!(
        push_notes_v["pushed"], true,
        "270-entry fan-out notes must push cleanly over Smart HTTP: {push_notes_raw}"
    );

    // Fresh stock `git clone` into a second repo and sync notes via `--fetch-only --json`.
    let notes_clone = tmp.path().join("notes_clone");
    ok(
        run_git(
            tmp.path(),
            &[
                "clone",
                &server_url,
                notes_clone.to_str().expect("notes_clone path"),
            ],
        ),
        "fresh stock git clone for fan-out verification",
    );
    ok(
        run_git(&notes_clone, &["config", "user.name", "G60 Oracle"]),
        "clone cfg name",
    );
    ok(
        run_git(&notes_clone, &["config", "user.email", TEST_EMAIL]),
        "clone cfg email",
    );
    ok(
        run_git(&notes_clone, &["config", "core.autocrlf", "false"]),
        "clone cfg autocrlf",
    );
    let tip_msg = ok(
        run_git(
            &notes_clone,
            &["log", "-1", "--format=%B", "origin/fanout-270"],
        ),
        "check cloned commit message has zero trailers",
    );
    assert!(
        !tip_msg.contains("Arks-Change-Id:"),
        "fanout-270 commits must have zero trailers so recovery proves notes-only lossless transport"
    );

    ok(
        run_arks(&notes_clone, &["kinetic", "enable", "--json"]),
        "enable kinetic on notes_clone",
    );
    let fetch_notes_raw = ok(
        run_arks(
            &notes_clone,
            &["history", "sync", "origin", "--fetch-only", "--json"],
        ),
        "arks history sync origin --fetch-only --json",
    );
    let fetch_notes_v: serde_json::Value =
        serde_json::from_str(&fetch_notes_raw).expect("parse fetch notes json");
    assert_eq!(fetch_notes_v["ok"], true);
    assert_eq!(fetch_notes_v["fetched"], true);
    assert!(
        fetch_notes_v["imported"].as_u64().unwrap_or(0) >= NOTES_COMMIT_COUNT as u64,
        "expected >= {NOTES_COMMIT_COUNT} imported envelopes: {fetch_notes_raw}"
    );
    assert!(
        fetch_notes_v["total_notes"].as_u64().unwrap_or(0) >= NOTES_COMMIT_COUNT as u64,
        "expected >= {NOTES_COMMIT_COUNT} total notes: {fetch_notes_raw}"
    );

    // Verify ALL 270 ChangeUids round-tripped 100% losslessly into BOTH local envelopes and notes!
    {
        let clone_repo = Repository::open(notes_clone.join(".git")).expect("open notes_clone");
        let clone_kstore =
            KineticStore::open(clone_repo.common_dir()).expect("open notes_clone kstore");
        let mut matched = 0usize;
        for (commit_hex, expected_uid) in &expected_uids {
            let oid = Oid::from_hex(commit_hex).expect("valid commit oid");
            let env = clone_kstore
                .get_envelope(&oid)
                .expect("read imported envelope")
                .unwrap_or_else(|| panic!("missing imported envelope for {commit_hex}"));
            assert_eq!(
                env.change_uid.to_base32(),
                *expected_uid,
                "envelope ChangeUid mismatch for {commit_hex}"
            );
            let note = read_commit_history_note(&clone_repo, &oid)
                .unwrap_or_else(|| panic!("missing git note for {commit_hex}"));
            assert_eq!(
                note.change_uid, *expected_uid,
                "git note ChangeUid mismatch for {commit_hex}"
            );
            matched += 1;
        }
        assert_eq!(matched, NOTES_COMMIT_COUNT);

        let clone_integrity = clone_kstore
            .verify_integrity()
            .expect("notes_clone verify_integrity");
        assert!(
            clone_integrity.ok && clone_integrity.findings.is_empty(),
            "notes_clone store integrity failed: {clone_integrity:?}"
        );
    }

    // Spot-check stock `git notes --ref=arks/meta show` on first, middle, and last fan-out commits.
    for idx in [0usize, NOTES_COMMIT_COUNT / 2, NOTES_COMMIT_COUNT - 1] {
        let oid_hex = &ordered_oids[idx];
        let expected_uid = &expected_uids[oid_hex];
        let raw_note = ok(
            run_git(&notes_clone, &["notes", "--ref=arks/meta", "show", oid_hex]),
            &format!("stock git notes show index {idx}"),
        );
        let parsed: serde_json::Value =
            serde_json::from_str(&raw_note).expect("parse stock git note json");
        assert_eq!(parsed["change_uid"].as_str(), Some(expected_uid.as_str()));
    }

    // Verify wire isolation across both Protocol v1 and Protocol v2 (`0` `refs/arks/*`).
    for proto_ver in ["1", "2"] {
        let ls_out = ok(
            run_git(
                tmp.path(),
                &[
                    "-c",
                    &format!("protocol.version={proto_ver}"),
                    "ls-remote",
                    &server_url,
                ],
            ),
            &format!("git ls-remote protocol v{proto_ver}"),
        );
        assert!(
            ls_out.contains("refs/heads/main")
                && ls_out.contains("refs/heads/smart-http")
                && ls_out.contains("refs/heads/fanout-270")
                && ls_out.contains(HISTORY_NOTES_REF),
            "protocol v{proto_ver} missing expected refs:\n{ls_out}"
        );
        assert!(
            !ls_out.contains("refs/arks/"),
            "protocol v{proto_ver} leaked internal refs/arks/*:\n{ls_out}"
        );
    }

    // Server-side Kinetic store integrity & strict `git fsck` on all 4 repositories.
    if let Some(srv_kstore) = KineticStore::open_readonly(&bare).expect("open_readonly bare") {
        let srv_rep = srv_kstore
            .verify_integrity()
            .expect("bare verify_integrity");
        assert!(
            srv_rep.ok && srv_rep.findings.is_empty(),
            "server KineticStore integrity failed: {srv_rep:?}"
        );
    }
    ok(run_git(&bare, &["fsck", "--full", "--strict"]), "bare fsck");
    ok(
        run_git(&smart_client, &["fsck", "--full", "--strict"]),
        "smart_client fsck",
    );
    ok(
        run_git(&notes_src, &["fsck", "--full", "--strict"]),
        "notes_src fsck",
    );
    ok(
        run_git(&notes_clone, &["fsck", "--full", "--strict"]),
        "notes_clone fsck",
    );

    stop.store(true, Ordering::SeqCst);
    let _ = handle.join();
}
