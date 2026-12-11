//! End-to-end CLI tests for an initialised submodule in the classic write
//! verbs (#1005): `add` / `commit -a` keep the gitlink, `clean` stays out of
//! the submodule, `checkout` / `merge` / `reset --hard` move only the
//! gitlink, and `rm` / `mv` take the work tree and `.gitmodules` along.
//!
//! Git behaviour: gitsubmodules(7) <https://git-scm.com/docs/gitsubmodules>,
//! git-add(1), git-clean(1), git-rm(1) ("Submodules"), git-mv(1)
//! ("Submodules"), git-checkout(1), git-reset(1).

use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Output};
use tempfile::TempDir;

fn arks(cwd: &Path, args: &[&str]) -> Output {
    Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Sub Tester")
        .env("GIT_AUTHOR_EMAIL", "sub@example.com")
        .env("GIT_COMMITTER_NAME", "Sub Tester")
        .env("GIT_COMMITTER_EMAIL", "sub@example.com")
        .env("ARKS_PERSONALITY", "git")
        .env_remove("GIT_EDITOR")
        .env_remove("EDITOR")
        .output()
        .expect("spawn arks")
}

fn out(root: &Path, args: &[&str]) -> String {
    let o = arks(root, args);
    assert!(
        o.status.success(),
        "{args:?} failed (status={:?}): {}",
        o.status.code(),
        String::from_utf8_lossy(&o.stderr)
    );
    String::from_utf8_lossy(&o.stdout).into_owned()
}

struct Fixture {
    _dir: TempDir,
    root: PathBuf,
    /// First and second commit of the submodule's source repository.
    one: String,
    two: String,
}

impl Fixture {
    fn sub(&self) -> PathBuf {
        self.root.join("vendor/sub")
    }

    /// Check out the newer submodule commit, as a user bumping it would.
    fn bump(&self) {
        out(&self.sub(), &["checkout", "-q", &self.two]);
    }

    fn status(&self) -> String {
        out(&self.root, &["status", "--porcelain"])
    }

    /// `<mode> <type> <oid>` of `vendor/sub` in `rev`.
    fn gitlink(&self, rev: &str) -> String {
        out(&self.root, &["ls-tree", rev, "vendor/sub"])
            .split('\t')
            .next()
            .unwrap_or("")
            .to_string()
    }
}

/// A superproject with `a` and the submodule `vendor/sub` committed at the
/// source's first commit; the source has a second commit.
fn fixture() -> Fixture {
    let dir = TempDir::new().unwrap();
    let src = dir.path().join("sub.src");
    fs::create_dir_all(&src).unwrap();
    out(&src, &["init", "-q", "-b", "main"]);
    fs::write(src.join("s"), "s1\n").unwrap();
    out(&src, &["add", "s"]);
    out(&src, &["commit", "-qm", "one"]);
    let one = out(&src, &["rev-parse", "HEAD"]).trim().to_string();
    fs::write(src.join("s"), "s1\ns2\n").unwrap();
    out(&src, &["commit", "-qam", "two"]);
    let two = out(&src, &["rev-parse", "HEAD"]).trim().to_string();

    let root = dir.path().join("r");
    fs::create_dir_all(&root).unwrap();
    out(&root, &["init", "-q", "-b", "main"]);
    fs::write(root.join("a"), "a\n").unwrap();
    out(&root, &["add", "a"]);
    out(&root, &["commit", "-qm", "init"]);
    out(
        &root,
        &[
            "-c",
            "protocol.file.allow=always",
            "submodule",
            "add",
            "-q",
            "../sub.src",
            "vendor/sub",
        ],
    );
    let fx = Fixture {
        _dir: dir,
        root,
        one,
        two,
    };
    out(&fx.sub(), &["checkout", "-q", &fx.one]);
    out(&fx.root, &["add", "vendor/sub"]);
    out(&fx.root, &["commit", "-qm", "add sub at one"]);
    assert_eq!(fx.gitlink("HEAD"), format!("160000 commit {}", fx.one));
    assert_eq!(fx.status(), "");
    fx
}

#[test]
fn add_and_commit_a_record_the_new_gitlink() {
    for stage in [
        &["add", "vendor/sub"][..],
        &["add", "-u"][..],
        &["add", "-A"][..],
        &["add", "."][..],
    ] {
        let fx = fixture();
        fx.bump();
        assert_eq!(fx.status(), " M vendor/sub\n");
        out(&fx.root, stage);
        assert_eq!(fx.status(), "M  vendor/sub\n", "{stage:?}");
        out(&fx.root, &["commit", "-qm", "bump"]);
        assert_eq!(
            fx.gitlink("HEAD"),
            format!("160000 commit {}", fx.two),
            "{stage:?}"
        );
        assert_eq!(fx.status(), "", "{stage:?}");
    }

    let fx = fixture();
    fx.bump();
    out(&fx.root, &["commit", "-qam", "bump"]);
    assert_eq!(fx.gitlink("HEAD"), format!("160000 commit {}", fx.two));
    assert_eq!(fx.status(), "");
}

#[test]
fn clean_does_not_enter_the_submodule() {
    let fx = fixture();
    fs::write(fx.sub().join("untracked"), "u\n").unwrap();
    fs::write(fx.root.join("top"), "t\n").unwrap();
    assert_eq!(out(&fx.root, &["clean", "-fdn"]), "Would remove top\n");
    assert_eq!(out(&fx.root, &["clean", "-fd"]), "Removing top\n");
    assert!(fx.sub().join("s").is_file());
    assert!(fx.sub().join("untracked").is_file());
    assert!(fx.sub().join(".git").exists());
}

#[test]
fn checkout_merge_and_reset_move_only_the_gitlink() {
    let fx = fixture();
    out(&fx.root, &["switch", "-q", "-c", "bump"]);
    fx.bump();
    out(&fx.root, &["commit", "-qam", "bump"]);
    out(&fx.sub(), &["checkout", "-q", &fx.one]);
    // The submodule is back at `one`, so `main` is clean after the switch.
    out(&fx.root, &["checkout", "-q", "main"]);
    assert_eq!(fx.status(), "");

    // Switching to the branch with the other gitlink is not refused; the
    // submodule's own work tree stays where it is.
    out(&fx.root, &["checkout", "-q", "bump"]);
    assert_eq!(fx.status(), " M vendor/sub\n");
    assert_eq!(
        out(&fx.sub(), &["rev-parse", "HEAD"]).trim(),
        fx.one.as_str()
    );
    out(&fx.root, &["checkout", "-q", "main"]);
    assert_eq!(fx.status(), "");

    // A fast-forward merge likewise, with the gitlink in the diffstat.
    let merge = out(&fx.root, &["merge", "bump"]);
    assert!(merge.contains("Fast-forward"), "{merge}");
    assert!(merge.contains("vendor/sub | 2 +-"), "{merge}");
    assert_eq!(fx.gitlink("HEAD"), format!("160000 commit {}", fx.two));
    assert_eq!(fx.status(), " M vendor/sub\n");

    // reset --hard with a moved submodule HEAD succeeds and keeps the files.
    out(&fx.root, &["reset", "-q", "--hard"]);
    assert_eq!(fx.status(), " M vendor/sub\n");
    assert!(fx.sub().join("s").is_file());
}

#[test]
fn rm_removes_the_work_tree_and_the_gitmodules_section() {
    // Modified submodule: refused without -f, nothing removed.
    let fx = fixture();
    fs::write(fx.sub().join("s"), "edited\n").unwrap();
    let rm = arks(&fx.root, &["rm", "vendor/sub"]);
    assert_eq!(rm.status.code(), Some(1));
    assert!(
        String::from_utf8_lossy(&rm.stderr).contains("local modifications"),
        "{}",
        String::from_utf8_lossy(&rm.stderr)
    );
    assert!(fx.sub().join("s").is_file());

    let fx = fixture();
    assert_eq!(out(&fx.root, &["rm", "vendor/sub"]), "rm 'vendor/sub'\n");
    assert!(!fx.sub().exists());
    assert_eq!(fs::read_to_string(fx.root.join(".gitmodules")).unwrap(), "");
    assert_eq!(fx.status(), "M  .gitmodules\nD  vendor/sub\n");
    // The submodule's history stays under the superproject's git directory.
    assert!(fx.root.join(".git/modules/vendor/sub").is_dir());

    // --cached touches the index only.
    let fx = fixture();
    out(&fx.root, &["rm", "--cached", "vendor/sub"]);
    assert!(fx.sub().join("s").is_file());
    assert!(
        fs::read_to_string(fx.root.join(".gitmodules"))
            .unwrap()
            .contains("vendor/sub")
    );
}

#[test]
fn mv_moves_the_submodule_and_rewrites_gitmodules() {
    for dest in ["vendor/moved", "deep/er"] {
        let fx = fixture();
        if let Some((parent, _)) = dest.split_once('/') {
            fs::create_dir_all(fx.root.join(parent)).unwrap();
        }
        out(&fx.root, &["mv", "vendor/sub", dest]);
        let moved = fx.root.join(dest);
        assert!(moved.join("s").is_file(), "{dest}");
        assert!(!fx.sub().exists(), "{dest}");
        let gitmodules = fs::read_to_string(fx.root.join(".gitmodules")).unwrap();
        assert!(
            gitmodules.contains(&format!("path = {dest}")),
            "{gitmodules}"
        );
        assert_eq!(
            fx.status(),
            format!("M  .gitmodules\nR  vendor/sub -> {dest}\n"),
            "{dest}"
        );
        // The moved work tree still finds its git directory and is clean.
        assert_eq!(
            out(&moved, &["rev-parse", "HEAD"]).trim(),
            fx.one.as_str(),
            "{dest}"
        );
        assert_eq!(out(&moved, &["status", "--porcelain"]), "", "{dest}");
    }
}
