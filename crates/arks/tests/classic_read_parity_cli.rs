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
    let arks_diff = ok_stdout(&run_arks(&repo, &["diff"]), "arks diff");
    assert!(
        arks_diff.contains("Subproject commit ") && arks_diff.contains("-dirty"),
        "expected Subproject commit -dirty in arks diff: {arks_diff}"
    );
    let arks_stat = ok_stdout(&run_arks(&repo, &["diff", "--stat"]), "arks diff --stat");
    assert!(arks_stat.contains("apps/brand"), "{arks_stat}");
    let arks_ns = ok_stdout(
        &run_arks(&repo, &["diff", "--name-status", "HEAD"]),
        "arks diff --name-status HEAD",
    );
    assert!(arks_ns.contains("M\tapps/brand"), "{arks_ns}");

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
