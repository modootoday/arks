//! Classic-mode read parity tests for #807:
//! - `arks status` (`--porcelain`, `--porcelain=v2`, `-sb`, `--ignored`, `--ignore-submodules`)
//!   reporting dirty/bumped gitlinks (`160000`), never treating initialized gitlinks as untracked,
//!   detecting staged renames (`R`), and omitting human `=== Git (status) ===` banners on `-sb`.
//! - `arks diff`, `diff --stat`, `diff --name-status HEAD`, and `--ignore-submodules` on gitlinks.
//! - `arks log --format=%H%x09%an%x09%s` hex escapes (`%xNN`) and `--shared` alternate auto `core.abbrev`.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks_bin() -> &'static str {
    env!("CARGO_BIN_EXE_arks")
}

fn run_arks(dir: &Path, args: &[&str]) -> Output {
    Command::new(arks_bin())
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .env("ARKS_PERSONALITY", "arks")
        .args(args)
        .output()
        .expect("spawn arks")
}

fn run_git(dir: &Path, args: &[&str]) -> Output {
    // arks-oracle: invoke stock git strictly as test oracle for parity verification.
    Command::new("git")
        .current_dir(dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", "/dev/null")
        .env("GIT_AUTHOR_NAME", "Tester")
        .env("GIT_AUTHOR_EMAIL", "tester@example.com")
        .env("GIT_COMMITTER_NAME", "Tester")
        .env("GIT_COMMITTER_EMAIL", "tester@example.com")
        .args(args)
        .output()
        .expect("spawn git oracle")
}

fn ok_stdout(out: &Output, ctx: &str) -> String {
    assert!(
        out.status.success(),
        "{ctx} failed (code={:?}):\nstdout: {}\nstderr: {}",
        out.status.code(),
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).into_owned()
}

fn setup_repo_with_submodule(tmp: &TempDir) -> (PathBuf, PathBuf) {
    let sub_src = tmp.path().join("sub_src");
    fs::create_dir_all(&sub_src).unwrap();
    ok_stdout(&run_git(&sub_src, &["init", "-b", "main"]), "sub init");
    fs::write(sub_src.join("brand.txt"), "v1\n").unwrap();
    ok_stdout(&run_git(&sub_src, &["add", "."]), "sub add");
    ok_stdout(&run_git(&sub_src, &["commit", "-m", "sub1"]), "sub commit");

    let repo = tmp.path().join("repo");
    fs::create_dir_all(&repo).unwrap();
    ok_stdout(&run_git(&repo, &["init", "-b", "main"]), "repo init");
    fs::write(repo.join(".gitignore"), "*.tmp\n").unwrap();
    fs::create_dir_all(repo.join("pkg-a")).unwrap();
    fs::create_dir_all(repo.join("pkg-b")).unwrap();
    fs::write(repo.join("pkg-a/index.ts"), "export const a = 1;\n").unwrap();
    fs::write(repo.join("pkg-b/index.ts"), "export const b = 1;\n").unwrap();
    ok_stdout(&run_git(&repo, &["add", "."]), "repo add");
    ok_stdout(&run_git(&repo, &["commit", "-m", "init"]), "repo commit");

    ok_stdout(
        &run_git(
            &repo,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                sub_src.to_str().unwrap(),
                "apps/brand",
            ],
        ),
        "submodule add",
    );
    ok_stdout(
        &run_git(&repo, &["commit", "-m", "chore: add submodule"]),
        "commit submodule",
    );
    (repo, sub_src)
}

#[test]
fn issue_807_classic_status_diff_and_log_parity() {
    let tmp = TempDir::new().unwrap();
    let (repo, _) = setup_repo_with_submodule(&tmp);
    let sub = repo.join("apps/brand");

    // 1. Submodule HEAD bumped + untracked dirty file in submodule.
    ok_stdout(
        &run_git(&sub, &["commit", "--allow-empty", "-m", "sub2"]),
        "sub bump",
    );
    fs::write(sub.join("dirty.txt"), "dirty\n").unwrap();

    // 2. Modified tracked file, staged rename, and ignored directory `ign/`.
    fs::write(repo.join("pkg-a/index.ts"), "export const a = 2;\n").unwrap();
    ok_stdout(
        &run_git(&repo, &["mv", "pkg-b/index.ts", "pkg-b/main.ts"]),
        "git mv",
    );
    fs::create_dir_all(repo.join("ign")).unwrap();
    fs::write(repo.join("ign/x.tmp"), "ignored\n").unwrap();

    // `arks status --porcelain` matches git (` M apps/brand`, `R  pkg-b/index.ts -> pkg-b/main.ts`, no `?? apps/brand`)
    let arks_p1 = ok_stdout(
        &run_arks(&repo, &["status", "--porcelain"]),
        "arks status --porcelain",
    );
    let git_p1 = ok_stdout(
        &run_git(&repo, &["status", "--porcelain"]),
        "git status --porcelain",
    );
    assert_eq!(arks_p1, git_p1);

    // `arks status --porcelain=v2` includes `1 .M SC.U 160000 ... apps/brand` and rename `2 R. ...`
    let arks_v2 = ok_stdout(
        &run_arks(&repo, &["status", "--porcelain=v2"]),
        "arks status --porcelain=v2",
    );
    assert!(
        arks_v2.contains("1 .M SC.U 160000 160000 160000 "),
        "expected gitlink SC.U entry in porcelain=v2: {arks_v2}"
    );
    assert!(
        arks_v2.contains("2 R. N...") && arks_v2.contains("pkg-b/main.ts\tpkg-b/index.ts"),
        "expected staged rename record in porcelain=v2: {arks_v2}"
    );

    // `arks status -sb` has NO `=== Git (status) ===` banner and starts with `## main`
    let arks_sb = ok_stdout(&run_arks(&repo, &["status", "-sb"]), "arks status -sb");
    assert!(
        !arks_sb.contains("=== Git"),
        "banner leaked into status -sb: {arks_sb}"
    );
    assert_eq!(
        arks_sb,
        ok_stdout(&run_git(&repo, &["status", "-sb"]), "git status -sb")
    );

    // `arks status --porcelain --ignored` matches git (`!! ign/` and ` M apps/brand`)
    let arks_ign = ok_stdout(
        &run_arks(&repo, &["status", "--porcelain", "--ignored"]),
        "arks status --porcelain --ignored",
    );
    let git_ign = ok_stdout(
        &run_git(&repo, &["status", "--porcelain", "--ignored"]),
        "git status --porcelain --ignored",
    );
    assert_eq!(arks_ign, git_ign);

    // `--ignore-submodules=all` hides the submodule in both `status` and `diff`
    let arks_ig_sub = ok_stdout(
        &run_arks(&repo, &["status", "--porcelain", "--ignore-submodules=all"]),
        "arks status --ignore-submodules=all",
    );
    assert!(!arks_ig_sub.contains("apps/brand"), "{arks_ig_sub}");

    // `arks diff`, `diff --stat`, `diff --name-status HEAD`, and `--ignore-submodules=dirty`
    // Match stock git: untracked-only inside submodule does NOT append `-dirty` to diff.
    let arks_diff = ok_stdout(&run_arks(&repo, &["diff"]), "arks diff");
    let git_diff = ok_stdout(&run_git(&repo, &["diff"]), "git diff");
    assert_eq!(arks_diff, git_diff);
    let arks_stat = ok_stdout(&run_arks(&repo, &["diff", "--stat"]), "arks diff --stat");
    assert!(arks_stat.contains("apps/brand"), "{arks_stat}");
    let arks_ns = ok_stdout(
        &run_arks(&repo, &["diff", "--name-status", "HEAD"]),
        "arks diff --name-status HEAD",
    );
    assert!(arks_ns.contains("M\tapps/brand"), "{arks_ns}");

    // Modifying a tracked file inside submodule produces `-dirty`, suppressed by `--ignore-submodules=dirty`.
    fs::write(sub.join("brand.txt"), "v1-dirty\n").unwrap();
    let arks_diff_tracked = ok_stdout(&run_arks(&repo, &["diff"]), "arks diff tracked dirty");
    assert!(
        arks_diff_tracked.contains("Subproject commit ") && arks_diff_tracked.contains("-dirty"),
        "expected Subproject commit -dirty in arks diff: {arks_diff_tracked}"
    );
    let arks_diff_dirty = ok_stdout(
        &run_arks(&repo, &["diff", "--ignore-submodules=dirty"]),
        "arks diff --ignore-submodules=dirty",
    );
    assert!(!arks_diff_dirty.contains("-dirty"), "{arks_diff_dirty}");
    assert!(
        arks_diff_dirty.contains("Subproject commit "),
        "new commit should remain visible under dirty ignore: {arks_diff_dirty}"
    );

    // `arks log --format=%H%x09%an%x09%s` expands `%x09` into tab bytes matching git.
    let arks_log = ok_stdout(
        &run_arks(&repo, &["log", "-2", "--format=%H%x09%an%x09%s"]),
        "arks log %x09",
    );
    let git_log = ok_stdout(
        &run_git(&repo, &["log", "-2", "--format=%H%x09%an%x09%s"]),
        "git log %x09",
    );
    assert_eq!(arks_log, git_log);
}

#[test]
fn issue_807_auto_abbrev_counts_alternate_packs_in_shared_clones() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin");
    fs::create_dir_all(&origin).unwrap();
    ok_stdout(&run_git(&origin, &["init", "-b", "main"]), "origin init");
    fs::write(origin.join("a.txt"), "1\n").unwrap();
    ok_stdout(&run_git(&origin, &["add", "."]), "origin add");
    ok_stdout(&run_git(&origin, &["commit", "-m", "c1"]), "origin commit");
    ok_stdout(&run_git(&origin, &["repack", "-ad"]), "origin repack");

    // Write a synthetic alternates `.idx` header claiming 20,000 objects (fanout[255] = 20000)
    // in an alternate objects/pack directory to verify auto_abbrev scales from 7 -> 8+.
    let alt_pack = origin.join(".git/objects/pack");
    let mut fake_idx = vec![0u8; 1032];
    fake_idx[0..4].copy_from_slice(&[0xff, b't', b'O', b'c']);
    fake_idx[4..8].copy_from_slice(&2u32.to_be_bytes());
    fake_idx[1028..1032].copy_from_slice(&20_000u32.to_be_bytes());
    fs::write(
        alt_pack.join("pack-0000000000000000000000000000000000000000.idx"),
        fake_idx,
    )
    .unwrap();

    let shared = tmp.path().join("shared");
    ok_stdout(
        &run_git(
            tmp.path(),
            &[
                "clone",
                "--shared",
                origin.to_str().unwrap(),
                shared.to_str().unwrap(),
            ],
        ),
        "git clone --shared",
    );
    let out = ok_stdout(
        &run_arks(&shared, &["log", "--oneline", "-1"]),
        "arks log --oneline",
    );
    let sha_part = out.split_whitespace().next().unwrap();
    assert!(
        sha_part.len() >= 8,
        "expected shared clone auto core.abbrev >= 8 from alternate pack count, got `{out}`"
    );
}

#[test]
fn issue_853_classic_diff_submodule_dirty_untracked_and_log_parity() {
    let tmp = TempDir::new().unwrap();
    let sub_origin = tmp.path().join("sub");
    fs::create_dir_all(&sub_origin).unwrap();
    ok_stdout(&run_git(&sub_origin, &["init", "-b", "main"]), "sub init");
    ok_stdout(
        &run_git(&sub_origin, &["commit", "--allow-empty", "-m", "s"]),
        "sub empty",
    );

    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    ok_stdout(&run_git(&ws, &["init", "-b", "main"]), "ws init");
    ok_stdout(
        &run_git(
            &ws,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../sub",
                "apps/brand",
            ],
        ),
        "submodule add",
    );
    fs::write(ws.join("apps/brand/t.txt"), "t\n").unwrap();
    ok_stdout(
        &run_git(&ws.join("apps/brand"), &["add", "t.txt"]),
        "sub add",
    );
    ok_stdout(
        &run_git(&ws.join("apps/brand"), &["commit", "-m", "t"]),
        "sub commit",
    );
    ok_stdout(&run_git(&ws, &["commit", "-am", "init"]), "ws init commit");

    // 1. Tracked file modified inside submodule (HEAD == gitlink): diff, --stat, --submodule=log, --name-status match git
    fs::write(ws.join("apps/brand/t.txt"), "t\nm\n").unwrap();
    for args in [
        &["diff"][..],
        &["diff", "--stat"][..],
        &["diff", "--submodule=log"][..],
        &["diff", "--name-status"][..],
    ] {
        let git_out = ok_stdout(&run_git(&ws, args), &format!("git {args:?}"));
        let arks_out = ok_stdout(&run_arks(&ws, args), &format!("arks {args:?}"));
        assert_eq!(
            arks_out, git_out,
            "mismatch for modified submodule `{args:?}`"
        );
    }

    // 2. Untracked-only file inside submodule: diff/* are empty while status --porcelain shows ` M apps/brand`
    ok_stdout(
        &run_git(&ws.join("apps/brand"), &["checkout", "--", "t.txt"]),
        "sub checkout",
    );
    fs::write(ws.join("apps/brand/u.txt"), "u\n").unwrap();
    for args in [
        &["diff"][..],
        &["diff", "--stat"][..],
        &["diff", "--submodule=log"][..],
        &["diff", "--name-status"][..],
    ] {
        let arks_out = ok_stdout(&run_arks(&ws, args), &format!("arks untracked {args:?}"));
        assert!(
            arks_out.is_empty(),
            "untracked-only submodule must produce empty output for `{args:?}`, got: {arks_out}"
        );
    }
    let st_arks = ok_stdout(&run_arks(&ws, &["status", "--porcelain"]), "arks status");
    let st_git = ok_stdout(&run_git(&ws, &["status", "--porcelain"]), "git status");
    assert_eq!(st_arks, st_git);

    // 3. Moved submodule HEAD: `diff --submodule=log` matches git
    fs::remove_file(ws.join("apps/brand/u.txt")).unwrap();
    ok_stdout(
        &run_git(
            &ws.join("apps/brand"),
            &["commit", "--allow-empty", "-m", "moved"],
        ),
        "sub moved",
    );
    let git_log = ok_stdout(
        &run_git(&ws, &["diff", "--submodule=log"]),
        "git diff --submodule=log",
    );
    let arks_log = ok_stdout(
        &run_arks(&ws, &["diff", "--submodule=log"]),
        "arks diff --submodule=log",
    );
    assert_eq!(arks_log, git_log);
    for args in [
        &["diff", "--stat"][..],
        &["diff", "--numstat"],
        &["diff", "--shortstat"],
        &["diff", "HEAD", "--stat"],
        &["diff-files", "--stat"],
    ] {
        let git_out = ok_stdout(&run_git(&ws, args), &format!("git {args:?}"));
        let arks_out = ok_stdout(&run_arks(&ws, args), &format!("arks {args:?}"));
        assert_eq!(arks_out, git_out, "moved submodule `{args:?}`");
    }
}

#[test]
fn issue_858_submodule_status_merge_describe_count_and_abbrev() {
    let tmp = TempDir::new().unwrap();
    let sub = tmp.path().join("sub");
    fs::create_dir_all(&sub).unwrap();
    ok_stdout(&run_git(&sub, &["init", "-b", "main"]), "sub init");
    ok_stdout(
        &run_git(&sub, &["commit", "--allow-empty", "-m", "c0"]),
        "c0",
    );
    ok_stdout(&run_git(&sub, &["tag", "v1"]), "tag v1");
    ok_stdout(&run_git(&sub, &["checkout", "-b", "side"]), "checkout side");
    for i in 1..=5 {
        ok_stdout(
            &run_git(&sub, &["commit", "--allow-empty", "-m", &format!("s{i}")]),
            "side commit",
        );
    }
    ok_stdout(&run_git(&sub, &["checkout", "main"]), "checkout main");
    ok_stdout(
        &run_git(&sub, &["commit", "--allow-empty", "-m", "m1"]),
        "m1",
    );
    ok_stdout(
        &run_git(&sub, &["merge", "--no-ff", "side", "-m", "merge"]),
        "merge",
    );
    ok_stdout(
        &run_git(&sub, &["commit", "--allow-empty", "-m", "m2"]),
        "m2",
    );

    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    ok_stdout(&run_git(&ws, &["init", "-b", "main"]), "ws init");
    ok_stdout(
        &run_git(
            &ws,
            &[
                "-c",
                "protocol.file.allow=always",
                "submodule",
                "add",
                "../sub",
                "apps/s",
            ],
        ),
        "add sub",
    );
    ok_stdout(&run_git(&ws, &["commit", "-m", "init"]), "init commit");

    let git_status = ok_stdout(
        &run_git(&ws, &["submodule", "status"]),
        "git submodule status",
    );
    let arks_status = ok_stdout(
        &run_arks(&ws, &["submodule", "status"]),
        "arks submodule status",
    );
    assert_eq!(arks_status, git_status);
    assert!(
        arks_status.contains("v1-8-g"),
        "expected full reachable count 8 (`v1-8-g...`), got: {arks_status}"
    );

    // Explicit `core.abbrev=9` inside the submodule scales the describe abbrev length matching git.
    ok_stdout(
        &run_git(&ws.join("apps/s"), &["config", "core.abbrev", "9"]),
        "set core.abbrev=9",
    );
    let git_abbrev9 = ok_stdout(
        &run_git(&ws, &["submodule", "status"]),
        "git status abbrev=9",
    );
    let arks_abbrev9 = ok_stdout(
        &run_arks(&ws, &["submodule", "status"]),
        "arks status abbrev=9",
    );
    assert_eq!(arks_abbrev9, git_abbrev9);
}

#[test]
fn issue_856_kinetic_refs_hidden_on_push_and_warned_in_enable_and_doctor() {
    let tmp = TempDir::new().unwrap();
    let origin = tmp.path().join("origin.git");
    let mirror = tmp.path().join("mirror.git");
    fs::create_dir_all(&origin).unwrap();
    fs::create_dir_all(&mirror).unwrap();
    ok_stdout(&run_git(&origin, &["init", "--bare"]), "bare origin");
    ok_stdout(&run_git(&mirror, &["init", "--bare"]), "bare mirror");

    let ws = tmp.path().join("ws");
    fs::create_dir_all(ws.join("pkg-a")).unwrap();
    ok_stdout(&run_git(&ws, &["init", "-b", "main"]), "ws init");
    fs::write(ws.join("pkg-a/x"), "1\n").unwrap();
    ok_stdout(&run_git(&ws, &["add", "-A"]), "add");
    ok_stdout(&run_git(&ws, &["commit", "-m", "init"]), "commit");
    ok_stdout(
        &run_git(&ws, &["remote", "add", "origin", origin.to_str().unwrap()]),
        "add origin",
    );
    ok_stdout(
        &run_git(&ws, &["remote", "add", "backup", mirror.to_str().unwrap()]),
        "add backup",
    );
    ok_stdout(
        &run_git(&ws, &["config", "remote.backup.mirror", "true"]),
        "set backup mirror",
    );
    ok_stdout(
        &run_git(&ws, &["config", "remote.origin.push", "refs/*:refs/*"]),
        "set origin wildcard push",
    );

    let enable_out = run_arks(&ws, &["kinetic", "enable", "--json"]);
    assert!(
        enable_out.status.success(),
        "kinetic enable failed: {}",
        String::from_utf8_lossy(&enable_out.stderr)
    );
    let enable_json: serde_json::Value =
        serde_json::from_slice(&enable_out.stdout).expect("enable json");
    let enable_warns = enable_json["warnings"]
        .as_array()
        .expect("warnings array")
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        enable_warns.contains("remote `backup` has `mirror = true`")
            && enable_warns.contains("remote `origin` has push refspec `refs/*:refs/*`"),
        "expected mirror & wildcard warnings in enable json: {enable_warns}"
    );

    let doctor_json: serde_json::Value = serde_json::from_str(&ok_stdout(
        &run_arks(&ws, &["doctor", "--json"]),
        "arks doctor --json",
    ))
    .expect("doctor json");
    let doctor_warns = doctor_json["repository"]["kinetic"]["warnings"]
        .as_array()
        .expect("doctor warnings")
        .iter()
        .filter_map(|v| v.as_str())
        .collect::<Vec<_>>()
        .join("\n");
    assert!(
        doctor_warns.contains("mirror = true") && doctor_warns.contains("refs/*:refs/*"),
        "expected mirror & wildcard warnings in doctor json: {doctor_warns}"
    );

    ok_stdout(&run_arks(&ws, &["lane", "create", "la"]), "lane create");
    fs::write(ws.join("pkg-a/x"), "2\n").unwrap();
    let lane_commit = Command::new(arks_bin())
        .current_dir(&ws)
        .env("ARKS_LANE", "la")
        .args(["lane", "commit", "la", "-m", "y"])
        .output()
        .unwrap();
    assert!(
        lane_commit.status.success(),
        "lane commit failed: {}",
        String::from_utf8_lossy(&lane_commit.stderr)
    );

    ok_stdout(
        &run_arks(&ws, &["push", "origin", "refs/*:refs/*"]),
        "arks push wildcard",
    );
    let origin_arks = ok_stdout(
        &run_git(&origin, &["for-each-ref", "refs/arks"]),
        "origin for-each-ref refs/arks",
    );
    assert!(
        origin_arks.trim().is_empty(),
        "wildcard push leaked refs/arks/* to origin: {origin_arks}"
    );

    ok_stdout(
        &run_arks(&ws, &["push", "--mirror", mirror.to_str().unwrap()]),
        "arks push --mirror",
    );
    let mirror_arks = ok_stdout(
        &run_git(&mirror, &["for-each-ref", "refs/arks"]),
        "mirror for-each-ref refs/arks",
    );
    assert!(
        mirror_arks.trim().is_empty(),
        "mirror push leaked refs/arks/* to mirror remote: {mirror_arks}"
    );
}

#[test]
fn issue_861_status_c_quoting_and_show_empty_format_parity() {
    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    fs::create_dir_all(&ws).unwrap();
    ok_stdout(&run_git(&ws, &["init", "-q", "-b", "main"]), "git init");
    fs::write(ws.join("a.txt"), "1\n").unwrap();
    ok_stdout(&run_git(&ws, &["add", "-A"]), "git add");
    ok_stdout(&run_git(&ws, &["commit", "-qm", "init"]), "git commit");

    fs::write(ws.join("sp ace.txt"), "q\n").unwrap();
    let space_porcelain = ok_stdout(&run_arks(&ws, &["status", "--porcelain"]), "porcelain");
    assert!(
        space_porcelain.contains("?? \"sp ace.txt\""),
        "expected C-quoted space path, got: {space_porcelain:?}"
    );
    let space_short = ok_stdout(&run_arks(&ws, &["status", "--short"]), "short");
    assert!(
        space_short.contains("?? \"sp ace.txt\""),
        "expected C-quoted space path in --short, got: {space_short:?}"
    );
    let space_nul = run_arks(&ws, &["status", "--porcelain", "-z"]);
    assert!(space_nul.status.success());
    assert!(
        String::from_utf8_lossy(&space_nul.stdout).contains("?? sp ace.txt\0"),
        "expected raw NUL-delimited path with -z"
    );

    // Non-Windows filesystems allow literal tab characters in file names too.
    #[cfg(unix)]
    {
        fs::write(ws.join("tab\tx.txt"), "r\n").unwrap();
        let tab_porcelain = ok_stdout(&run_arks(&ws, &["status", "--porcelain"]), "tab porcelain");
        assert!(
            tab_porcelain.contains("?? \"tab\\tx.txt\""),
            "expected C-quoted tab path, got: {tab_porcelain:?}"
        );
    }

    let show_out = ok_stdout(
        &run_arks(&ws, &["show", "--name-only", "--format=", "HEAD"]),
        "show --name-only --format=",
    );
    assert_eq!(show_out.replace("\r\n", "\n"), "a.txt\n");
}

#[test]
fn issue_862_863_880_unknown_flags_json_error_contract_status_and_epipe() {
    use std::io::Read;
    use std::process::Stdio;

    let tmp = TempDir::new().unwrap();
    let ws = tmp.path().join("ws");
    let nonrepo = tmp.path().join("nonrepo");
    fs::create_dir_all(&ws).unwrap();
    fs::create_dir_all(&nonrepo).unwrap();
    ok_stdout(&run_git(&ws, &["init", "-q", "-b", "main"]), "git init");
    fs::write(ws.join("a.txt"), "1\n").unwrap();
    ok_stdout(&run_git(&ws, &["add", "-A"]), "git add");
    ok_stdout(&run_git(&ws, &["commit", "-qm", "init"]), "git commit");

    // 1. Unknown flags rejected BEFORE side effects (`#862`).
    for args in [
        vec!["--version", "--bogus"],
        vec!["kinetic", "enable", "--bogus"],
        vec!["sandbox", "list", "--bogus"],
        vec!["ws", "list", "--bogus"],
    ] {
        let out = run_arks(&ws, &args);
        assert!(
            !out.status.success(),
            "expected failure for `arks {}`",
            args.join(" ")
        );
    }
    assert!(
        !ws.join(".git/arks/kinetic/mode").exists(),
        "kinetic enable --bogus must fail before initializing kinetic mode"
    );
    let ver_json: serde_json::Value = serde_json::from_str(&ok_stdout(
        &run_arks(&ws, &["--version", "--json"]),
        "--version --json",
    ))
    .unwrap();
    assert_eq!(ver_json["ok"], true);
    assert!(ver_json["version"].as_str().is_some());

    // 2. `--json` status + clean stderr + consistent error codes (`#863`).
    let plain_status = run_arks(&ws, &["status"]);
    assert!(plain_status.status.success());
    assert!(
        plain_status.stderr.is_empty(),
        "plain `arks status` must not emit stderr noise: {}",
        String::from_utf8_lossy(&plain_status.stderr)
    );
    let st_json: serde_json::Value = serde_json::from_str(&ok_stdout(
        &run_arks(&ws, &["status", "--json"]),
        "arks status --json",
    ))
    .unwrap();
    assert_eq!(st_json["ok"], true);
    assert_eq!(st_json["branch"], "main");
    assert_eq!(st_json["clean"], true);

    let st_nonrepo = run_arks(&nonrepo, &["status", "--json"]);
    assert!(!st_nonrepo.status.success());
    let nonrepo_err: serde_json::Value =
        serde_json::from_slice(&st_nonrepo.stdout).expect("nonrepo json");
    assert_eq!(nonrepo_err["ok"], false);
    assert_eq!(nonrepo_err["error"]["code"], "not_a_repo");

    ok_stdout(&run_arks(&ws, &["kinetic", "enable"]), "kinetic enable");
    let missing_lane_commit = run_arks(&ws, &["lane", "commit", "nolane", "-m", "x", "--json"]);
    assert!(!missing_lane_commit.status.success());
    let ml_json: serde_json::Value =
        serde_json::from_slice(&missing_lane_commit.stdout).expect("lane commit missing json");
    assert_eq!(ml_json["error"]["code"], "not_found");

    // 3. Closed stdout pipe never panics with SIGABRT / "Broken pipe" (`#880`).
    for i in 0..250 {
        fs::write(ws.join(format!("f{i}.txt")), format!("{i}\n")).unwrap();
    }
    for sub in [&["status"][..], &["lease", "inspect"][..], &["help"][..]] {
        let mut child = Command::new(arks_bin())
            .current_dir(&ws)
            .args(sub)
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .unwrap();
        {
            let mut stdout = child.stdout.take().unwrap();
            let mut buf = [0u8; 1];
            let _ = stdout.read(&mut buf);
        }
        let out = child.wait_with_output().unwrap();
        let err = String::from_utf8_lossy(&out.stderr);
        assert!(
            !err.contains("panicked at") && !err.contains("Broken pipe"),
            "`arks {}` panicked on closed pipe: {err}",
            sub.join(" ")
        );
    }
}
