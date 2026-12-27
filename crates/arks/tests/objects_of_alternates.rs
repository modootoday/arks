//! Objects of `objects/info/alternates` are listed and measured as those of the
//! repository itself.
//!
//! Cite: <https://git-scm.com/docs/git-cat-file> (`--batch-all-objects`). The
//! lists and sizes were measured with git 2.43.0 and 2.56.1.

use std::fs;
use std::path::Path;
use std::process::Command;

/// The output of the program in `dir`, without the settings of the machine.
fn arks(dir: &Path, args: &[&str]) -> String {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let out = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_NAME"), "n")))
        .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_EMAIL"), "n@example.invalid")))
        .output()
        .unwrap();
    let errors = String::from_utf8_lossy(&out.stderr);
    assert_eq!(out.status.code(), Some(0), "{args:?}: {errors}");
    String::from_utf8(out.stdout).unwrap()
}

/// A repository in `dir` with one commit of the file `name`.
fn repository(dir: &Path, name: &str) {
    fs::create_dir(dir).unwrap();
    arks(dir, &["init", "-q", "-b", "main"]);
    fs::write(dir.join(name), format!("{name}\n")).unwrap();
    arks(dir, &["add", name]);
    arks(dir, &["commit", "-qm", name]);
}

fn names(dir: &Path) -> Vec<String> {
    let list = arks(
        dir,
        &[
            "cat-file",
            "--batch-all-objects",
            "--batch-check=%(objectname)",
        ],
    );
    list.lines().map(String::from).collect()
}

/// `own` borrows from `middle`, and `middle` from `far`, whose objects are packed.
fn three(root: &Path) {
    for name in ["far", "middle", "own"] {
        repository(&root.join(name), name);
    }
    arks(&root.join("far"), &["repack", "-adq"]);
    for (name, from) in [("own", "middle"), ("middle", "far")] {
        let file = root.join(name).join(".git/objects/info/alternates");
        fs::create_dir_all(file.parent().unwrap()).unwrap();
        fs::write(file, format!("../../../{from}/.git/objects\n")).unwrap();
    }
}

#[test]
fn all_objects_are_those_of_the_alternates_too() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    three(root);
    let far = names(&root.join("far"));
    assert_eq!(far.len(), 3);
    let own = names(&root.join("own"));
    assert_eq!(own.len(), 9, "a commit, a tree and a file of each");
    assert!(far.iter().all(|name| own.contains(name)));
    assert!(own.is_sorted());
    // An object that two of them have is listed once.
    fs::write(root.join("own/far"), "far\n").unwrap();
    arks(&root.join("own"), &["hash-object", "-w", "far"]);
    assert_eq!(names(&root.join("own")), own);
}

#[test]
fn an_object_of_an_alternate_has_its_size_on_the_disk() {
    let root = tempfile::tempdir().unwrap();
    let root = root.path();
    three(root);
    let own = root.join("own");
    let all = [
        "cat-file",
        "--batch-all-objects",
        "--batch-check=%(objectsize:disk)",
    ];
    assert!(arks(&own, &all).lines().all(|size| size != "0"));
    let packed = arks(&root.join("far"), &["rev-parse", "HEAD"]);
    let loose = arks(&root.join("middle"), &["rev-parse", "HEAD"]);
    for (from, name) in [("far", packed.trim()), ("middle", loose.trim())] {
        arks(&own, &["update-ref", "refs/heads/borrowed", name]);
        let ask = [
            &[
                "for-each-ref",
                "--format=%(objectsize:disk)",
                "refs/heads/borrowed",
            ][..],
            &["rev-list", "--disk-usage", name],
            &["rev-list", "--disk-usage", "--objects", name],
        ];
        for args in ask {
            let there = arks(&root.join(from), &swap(args));
            assert_ne!(there.trim(), "0");
            assert_eq!(arks(&own, args), there, "{from}: {args:?}");
        }
    }
}

/// The same question in the repository that has the commit on `main`.
fn swap<'a>(args: &[&'a str]) -> Vec<&'a str> {
    let main = |arg| match arg {
        "refs/heads/borrowed" => "refs/heads/main",
        other => other,
    };
    args.iter().copied().map(main).collect()
}
