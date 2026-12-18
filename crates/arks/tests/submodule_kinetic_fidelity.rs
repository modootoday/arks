//! End-to-end tests for submodule kinetic fidelity (`arks ws`, `arks sandbox`,
//! `arks absorb`, `arks swarm integrate --gitlink-ff`).

use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

struct SubmoduleTestHarness {
    _tmp: TempDir,
    root: PathBuf,
    sub_bare: PathBuf,
    sub_work: PathBuf,
    git_config: PathBuf,
}

impl SubmoduleTestHarness {
    fn new() -> Self {
        let tmp = TempDir::new().expect("create temp dir");
        let root = tmp.path().join("super");
        let sub_bare = tmp.path().join("brand.git");
        let sub_work = tmp.path().join("brand-seed");
        let git_config = tmp.path().join("empty.gitconfig");
        fs::create_dir_all(&root).expect("create super");
        fs::write(&git_config, b"").expect("write empty gitconfig");

        let mut h = Self {
            _tmp: tmp,
            root,
            sub_bare,
            sub_work,
            git_config,
        };

        assert_ok(
            &h.git(
                h._tmp.path(),
                &["init", "--bare", h.sub_bare.to_str().unwrap()],
            ),
            "init bare sub",
        );
        assert_ok(
            &h.git(&h.sub_bare, &["symbolic-ref", "HEAD", "refs/heads/main"]),
            "bare sub head",
        );
        assert_ok(
            &h.git(
                h._tmp.path(),
                &[
                    "clone",
                    "-q",
                    h.sub_bare.to_str().unwrap(),
                    h.sub_work.to_str().unwrap(),
                ],
            ),
            "clone sub seed",
        );
        assert_ok(
            &h.git(&h.sub_work, &["checkout", "-q", "-b", "main"]),
            "sub checkout main",
        );

        assert_ok(
            &h.arks(&h.root, &["init", "--kinetic"]),
            "init kinetic super",
        );
        assert_ok(
            &h.git(&h.root, &["symbolic-ref", "HEAD", "refs/heads/main"]),
            "super head main",
        );
        fs::write(h.root.join("README.md"), b"super v0\n").expect("write readme");
        assert_ok(&h.arks(&h.root, &["add", "README.md"]), "add readme");
        assert_ok(
            &h.arks(&h.root, &["commit", "-q", "-m", "initial super"]),
            "commit super",
        );

        let sub_v1 = h.commit_sub_seed("v1.txt", "v1\n", "sub v1");
        let _ = sub_v1;
        h.register_submodule_in_super("apps/brand");
        assert_ok(
            &h.arks(&h.root, &["commit", "-q", "-m", "add apps/brand v1"]),
            "commit submodule v1",
        );
        h
    }

    fn git(&self, dir: &Path, args: &[&str]) -> Output {
        Command::new("git")
            .args(args)
            .current_dir(dir)
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("run git")
    }

    fn arks(&self, dir: &Path, args: &[&str]) -> Output {
        Command::new(arks_bin())
            .args(args)
            .current_dir(dir)
            .env("ARKS_PERSONALITY", "arks")
            .env("GIT_CONFIG_GLOBAL", &self.git_config)
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_AUTHOR_NAME", "Tester")
            .env("GIT_AUTHOR_EMAIL", "tester@example.com")
            .env("GIT_COMMITTER_NAME", "Tester")
            .env("GIT_COMMITTER_EMAIL", "tester@example.com")
            .output()
            .expect("run arks")
    }

    fn commit_sub_seed(&mut self, file: &str, content: &str, msg: &str) -> String {
        fs::write(self.sub_work.join(file), content).expect("write sub file");
        assert_ok(&self.git(&self.sub_work, &["add", file]), "sub add");
        assert_ok(
            &self.git(&self.sub_work, &["commit", "-q", "-m", msg]),
            "sub commit",
        );
        assert_ok(
            &self.git(&self.sub_work, &["push", "-q", "origin", "main"]),
            "sub push",
        );
        assert_ok(
            &self.git(&self.sub_work, &["rev-parse", "HEAD"]),
            "sub head",
        )
        .trim()
        .to_string()
    }

    fn commit_in_submodule_dir(
        &self,
        sub_dir: &Path,
        file: &str,
        content: &str,
        msg: &str,
    ) -> String {
        fs::write(sub_dir.join(file), content).expect("write sub dir file");
        assert_ok(&self.git(sub_dir, &["add", file]), "sub dir add");
        assert_ok(
            &self.git(sub_dir, &["commit", "-q", "-m", msg]),
            "sub dir commit",
        );
        assert_ok(&self.git(sub_dir, &["rev-parse", "HEAD"]), "sub dir head")
            .trim()
            .to_string()
    }

    fn register_submodule_in_super(&self, subpath: &str) {
        assert_ok(
            &self.git(
                &self.root,
                &[
                    "-c",
                    "protocol.file.allow=always",
                    "submodule",
                    "add",
                    "-q",
                    self.sub_bare.to_str().unwrap(),
                    subpath,
                ],
            ),
            "submodule add",
        );
    }

    fn main_submodule_gitdir(&self, name: &str) -> PathBuf {
        self.root.join(".git/modules").join(name)
    }

    fn gitlink_oid_at(&self, rev: &str, subpath: &str) -> String {
        let out = assert_ok(
            &self.git(&self.root, &["ls-tree", rev, subpath]),
            "ls-tree gitlink",
        );
        // Format: `160000 commit <oid>\t<path>`
        out.split_whitespace()
            .nth(2)
            .unwrap_or_else(|| panic!("missing gitlink in `{out}`"))
            .to_string()
    }
}

fn assert_ok(out: &Output, label: &str) -> String {
    assert!(
        out.status.success(),
        "{label} failed ({:?}): stdout={} stderr={}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

#[test]
fn ws_spawn_share_writes_and_cleans_submodule_keep_refs() {
    let h = SubmoduleTestHarness::new();
    let sub_gitdir = h.main_submodule_gitdir("apps/brand");
    let v1_oid = h.gitlink_oid_at("HEAD", "apps/brand");

    let spawn_out: Value = serde_json::from_str(&assert_ok(
        &h.arks(
            &h.root,
            &[
                "ws",
                "spawn",
                "ws-sub",
                "--cow",
                "--submodules=share",
                "--json",
            ],
        ),
        "ws spawn --submodules=share",
    ))
    .expect("parse ws spawn json");
    assert_eq!(spawn_out["submodules_mode"], serde_json::json!("share"));
    assert_eq!(
        spawn_out["submodules_populated"],
        serde_json::json!(["apps/brand"])
    );

    let keep_ref_val = assert_ok(
        &h.git(
            &sub_gitdir,
            &["rev-parse", "--verify", "refs/arks/ws-keep/ws-sub"],
        ),
        "keep-ref must exist while workspace is live",
    );
    assert_eq!(keep_ref_val.trim(), v1_oid);

    assert_ok(
        &h.arks(&h.root, &["ws", "remove", "ws-sub", "--force"]),
        "ws remove",
    );
    let after = h.git(
        &sub_gitdir,
        &["rev-parse", "--verify", "refs/arks/ws-keep/ws-sub"],
    );
    assert!(
        !after.status.success(),
        "keep-ref must be deleted after workspace removal"
    );
}

#[test]
fn sandbox_fork_cow_submodules_share_commit_captures_bumped_gitlink_and_cleans_keep_ref() {
    let h = SubmoduleTestHarness::new();
    let sub_gitdir = h.main_submodule_gitdir("apps/brand");

    let fork_val: Value = serde_json::from_str(&assert_ok(
        &h.arks(
            &h.root,
            &[
                "sandbox",
                "fork",
                "--count",
                "1",
                "--cow",
                "--prefix",
                "subsbx",
                "--submodules=share",
                "--json",
            ],
        ),
        "sandbox fork --cow --submodules=share",
    ))
    .expect("parse sandbox fork json");
    let sbx_id = fork_val["sandboxes"][0]["id"].as_str().expect("sbx id");
    let sbx_root = PathBuf::from(
        fork_val["sandboxes"][0]["root_path"]
            .as_str()
            .expect("sbx root"),
    );
    assert_eq!(
        fork_val["sandboxes"][0]["submodules_mode"],
        serde_json::json!("share")
    );
    assert_eq!(
        fork_val["sandboxes"][0]["submodules_populated"],
        serde_json::json!(["apps/brand"])
    );

    let keep_ref = format!("refs/arks/ws-keep/{sbx_id}");
    assert!(
        h.git(&sub_gitdir, &["rev-parse", "--verify", &keep_ref])
            .status
            .success(),
        "sandbox share mode must register submodule keep-ref"
    );

    let sbx_sub = sbx_root.join("apps/brand");
    let v2_oid = h.commit_in_submodule_dir(&sbx_sub, "v2.txt", "from sandbox\n", "sandbox sub v2");
    let c_val: Value = serde_json::from_str(&assert_ok(
        &h.arks(
            &h.root,
            &[
                "sandbox",
                "commit",
                sbx_id,
                "-m",
                "bump submodule inside sandbox",
                "--json",
            ],
        ),
        "sandbox commit",
    ))
    .expect("parse sandbox commit json");
    let sbx_commit = c_val["commit_oid"].as_str().expect("sandbox commit oid");
    assert_eq!(h.gitlink_oid_at(sbx_commit, "apps/brand"), v2_oid);

    assert_ok(
        &h.arks(&h.root, &["sandbox", "discard", sbx_id]),
        "sandbox discard",
    );
    assert!(
        !h.git(&sub_gitdir, &["rev-parse", "--verify", &keep_ref])
            .status
            .success(),
        "keep-ref must be deleted on sandbox discard"
    );
}

#[test]
fn absorb_folds_bumped_submodule_gitlink_into_owning_mutable_commit() {
    let h = SubmoduleTestHarness::new();
    let root_sub = h.root.join("apps/brand");

    // Branch `feat` off immutable `main` so commits on `feat` stay mutable.
    assert_ok(
        &h.git(&h.root, &["checkout", "-q", "-b", "feat"]),
        "checkout feat branch",
    );

    // Commit `c_mut` pinning `apps/brand` at `v2`, then child fixup commit bumping `apps/brand` to `v3`.
    let v2_oid = h.commit_in_submodule_dir(&root_sub, "v2.txt", "v2\n", "brand v2");
    assert_ok(&h.arks(&h.root, &["add", "apps/brand"]), "stage brand v2");
    assert_ok(
        &h.arks(&h.root, &["commit", "-q", "-m", "mutable: pin brand v2"]),
        "commit c_mut",
    );
    let c_mut_oid = assert_ok(&h.git(&h.root, &["rev-parse", "HEAD"]), "read c_mut oid")
        .trim()
        .to_string();
    assert_eq!(h.gitlink_oid_at(&c_mut_oid, "apps/brand"), v2_oid);

    let v3_oid = h.commit_in_submodule_dir(&root_sub, "v3.txt", "v3\n", "brand v3");
    assert_ok(&h.arks(&h.root, &["add", "apps/brand"]), "stage brand v3");
    assert_ok(
        &h.arks(&h.root, &["commit", "-q", "-m", "fixup brand v3"]),
        "commit fixup",
    );

    let absorb_val: Value = serde_json::from_str(&assert_ok(
        &h.arks(&h.root, &["absorb", "--json"]),
        "arks absorb",
    ))
    .expect("parse absorb json");
    let absorbed = absorb_val["absorbed"].as_array().expect("absorbed array");
    assert_eq!(
        absorbed.len(),
        1,
        "expected 1 absorbed gitlink edit: {absorb_val}"
    );
    assert_eq!(absorbed[0]["path"], serde_json::json!("apps/brand"));

    let new_tip = absorb_val["new_tip_oid"].as_str().expect("new_tip_oid");
    let updated_mut = format!("{new_tip}~1");
    assert_eq!(h.gitlink_oid_at(&updated_mut, "apps/brand"), v3_oid);
}

#[test]
fn swarm_integrate_gitlink_ff_resolves_linear_and_blocks_divergent() {
    let h = SubmoduleTestHarness::new();
    let root_sub = h.root.join("apps/brand");
    let main_oid = assert_ok(&h.git(&h.root, &["rev-parse", "main"]), "main oid")
        .trim()
        .to_string();

    // Fetch submodule `v1` and produce linear chain `v1 -> v2 -> v3` plus divergent `v2_div` off `v1`.
    let v1_oid = h.gitlink_oid_at("HEAD", "apps/brand");
    let v2_oid = h.commit_in_submodule_dir(&root_sub, "v2.txt", "linear v2\n", "sub linear v2");
    assert_ok(
        &h.arks(&h.root, &["lane", "create", "l-v2", "--from", "main"]),
        "create l-v2",
    );
    assert_ok(
        &h.arks(&h.root, &["lane", "assign", "apps/brand", "--lane", "l-v2"]),
        "assign l-v2",
    );
    let c_v2: Value = serde_json::from_str(&assert_ok(
        &h.arks(
            &h.root,
            &["lane", "commit", "l-v2", "-m", "pin v2", "--json"],
        ),
        "commit l-v2",
    ))
    .unwrap();
    let oid_v2_commit = c_v2["commit_oid"].as_str().unwrap().to_string();
    assert_eq!(h.gitlink_oid_at(&oid_v2_commit, "apps/brand"), v2_oid);

    let v3_oid = h.commit_in_submodule_dir(&root_sub, "v3.txt", "linear v3\n", "sub linear v3");
    assert_ok(
        &h.arks(&h.root, &["lane", "unapply", "l-v2"]),
        "unapply l-v2",
    );
    assert_ok(
        &h.arks(&h.root, &["lane", "create", "l-v3", "--from", "main"]),
        "create l-v3",
    );
    assert_ok(
        &h.arks(&h.root, &["lane", "assign", "apps/brand", "--lane", "l-v3"]),
        "assign l-v3",
    );
    let c_v3: Value = serde_json::from_str(&assert_ok(
        &h.arks(
            &h.root,
            &["lane", "commit", "l-v3", "-m", "pin v3", "--json"],
        ),
        "commit l-v3",
    ))
    .unwrap();
    let oid_v3_commit = c_v3["commit_oid"].as_str().unwrap().to_string();

    // Divergent submodule branch from `v1_oid`.
    assert_ok(
        &h.git(&root_sub, &["checkout", "-q", "--detach", &v1_oid]),
        "detach sub v1",
    );
    let _v2_div_oid = h.commit_in_submodule_dir(&root_sub, "div.txt", "div\n", "sub divergent");
    assert_ok(
        &h.arks(&h.root, &["lane", "unapply", "l-v3"]),
        "unapply l-v3",
    );
    assert_ok(
        &h.arks(&h.root, &["lane", "create", "l-div", "--from", "main"]),
        "create l-div",
    );
    assert_ok(
        &h.arks(
            &h.root,
            &["lane", "assign", "apps/brand", "--lane", "l-div"],
        ),
        "assign l-div",
    );
    let c_div: Value = serde_json::from_str(&assert_ok(
        &h.arks(
            &h.root,
            &["lane", "commit", "l-div", "-m", "pin div", "--json"],
        ),
        "commit l-div",
    ))
    .unwrap();
    let oid_div_commit = c_div["commit_oid"].as_str().unwrap().to_string();
    assert_ok(
        &h.arks(&h.root, &["lane", "unapply", "l-div"]),
        "unapply l-div",
    );

    // Reset main worktree checkout cleanly before swarm integrate.
    let _ = main_oid;
    assert_ok(
        &h.git(&root_sub, &["checkout", "-q", "--detach", &v3_oid]),
        "restore sub head v3",
    );

    // 1. Default without `--gitlink-ff` fails closed with exit 3 and kind `"gitlink"`.
    let fail_default = h.arks(
        &h.root,
        &[
            "swarm",
            "integrate",
            &oid_v2_commit,
            &oid_v3_commit,
            "--onto",
            "main",
            "--json",
        ],
    );
    assert_eq!(
        fail_default.status.code(),
        Some(3),
        "default must fail closed"
    );
    let fail_val: Value = serde_json::from_slice(&fail_default.stdout).unwrap();
    assert_eq!(
        fail_val["delegation_tickets"][0]["path"],
        serde_json::json!("apps/brand")
    );
    assert_eq!(
        fail_val["delegation_tickets"][0]["kind"],
        serde_json::json!("content")
    );
    assert_ok(
        &h.arks(&h.root, &["undo"]),
        "undo conflicted default integrate",
    );

    // 2. Divergent submodule histories MUST still fail closed even with `--gitlink-ff`.
    let fail_div = h.arks(
        &h.root,
        &[
            "swarm",
            "integrate",
            &oid_v2_commit,
            &oid_div_commit,
            "--onto",
            "main",
            "--gitlink-ff",
            "--json",
        ],
    );
    assert_eq!(
        fail_div.status.code(),
        Some(3),
        "--gitlink-ff must fail closed on divergent"
    );
    let div_val: Value = serde_json::from_slice(&fail_div.stdout).unwrap();
    assert_eq!(
        div_val["delegation_tickets"][0]["path"],
        serde_json::json!("apps/brand")
    );
    assert_eq!(
        div_val["delegation_tickets"][0]["kind"],
        serde_json::json!("content")
    );
    assert_ok(
        &h.arks(&h.root, &["undo"]),
        "undo conflicted divergent integrate",
    );

    // 3. Linear advance `v2 -> v3` with `--gitlink-ff` cleanly lands `v3_oid` on `main`.
    let ff_val: Value = serde_json::from_str(&assert_ok(
        &h.arks(
            &h.root,
            &[
                "swarm",
                "integrate",
                &oid_v2_commit,
                &oid_v3_commit,
                "--onto",
                "main",
                "--gitlink-ff",
                "--json",
            ],
        ),
        "swarm integrate --gitlink-ff linear",
    ))
    .unwrap();
    assert_eq!(ff_val["ok"], serde_json::json!(true));
    assert_eq!(ff_val["has_conflicts"], serde_json::json!(false));
    assert_eq!(h.gitlink_oid_at("main", "apps/brand"), v3_oid);
}
