//! `gc` and `repack` while another program commits and packs (#1524).
//!
//! The other program's work is prepared in a copy of the repository and put in
//! place at a named moment, so that no row depends on time.

use crate::cmd::plumbing_ext::moment;
use crate::error::CliResult;
use crate::factory::dispatch_git_leaf;
use arks_oid::Oid;
use arks_pack::PackIndexView;
use arks_repo::Repository;
use std::cell::Cell;
use std::collections::BTreeSet;
use std::fs;
use std::path::{Path, PathBuf};
use std::rc::Rc;

/// The commands work in the current directory, so the rows run in a process of their own.
fn in_own_process(test: &str) -> Option<tempfile::TempDir> {
    const INSIDE: &str = "ARKS_TEST_BESIDE";
    let tmp = tempfile::tempdir().unwrap();
    if std::env::var_os(INSIDE).is_some() {
        return Some(tmp);
    }
    let out = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "--nocapture"])
        .arg(format!(
            "{}::{test}",
            module_path!().split_once("::").unwrap().1
        ))
        .env(INSIDE, "1")
        .env("HOME", tmp.path())
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .envs([("GIT_AUTHOR_NAME", "a"), ("GIT_COMMITTER_NAME", "a")])
        .envs([("GIT_AUTHOR_EMAIL", "a@b"), ("GIT_COMMITTER_EMAIL", "a@b")])
        .output()
        .unwrap();
    let text = String::from_utf8_lossy(&out.stdout).into_owned();
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(out.status.success(), "{text}\n{error}");
    assert!(text.contains("1 passed"), "{text}");
    None
}

fn run(dir: &Path, line: &str) -> CliResult<()> {
    std::env::set_current_dir(dir).unwrap();
    let mut words = line.split(' ').map(str::to_string);
    let cmd = words.next().unwrap();
    dispatch_git_leaf(&cmd, &words.collect::<Vec<_>>())
}

fn ok(dir: &Path, line: &str) {
    run(dir, line).unwrap_or_else(|e| panic!("{line}: {e}"));
}

fn commit(dir: &Path, file: &str, text: &str) {
    fs::write(dir.join(file), text).unwrap();
    ok(dir, &format!("add {file}"));
    ok(dir, &format!("commit -q -m {file}"));
}

fn files(dir: &Path) -> Vec<PathBuf> {
    let Ok(entries) = fs::read_dir(dir) else {
        return Vec::new();
    };
    entries.map(|e| e.unwrap().path()).collect()
}

fn pack_dir(dir: &Path) -> PathBuf {
    dir.join(".git/objects/pack")
}

/// The files of the packs that end in `ext`.
fn packs(dir: &Path, ext: &str) -> BTreeSet<PathBuf> {
    let mut all = files(&pack_dir(dir));
    all.retain(|p| p.extension().is_some_and(|x| x == ext));
    all.into_iter().collect()
}

fn copy_tree(from: &Path, to: &Path) {
    fs::create_dir_all(to).unwrap();
    for path in files(from) {
        let new = to.join(path.file_name().unwrap());
        if path.is_dir() {
            copy_tree(&path, &new);
        } else {
            let _ = fs::remove_file(&new);
            fs::copy(&path, &new).unwrap();
        }
    }
}

/// Two packs, loose objects, and a commit that only the reflog names.
fn repository(dir: &Path) {
    fs::create_dir_all(dir).unwrap();
    ok(dir, "init -q -b main");
    for name in ["a", "b", "c"] {
        commit(dir, name, name);
    }
    ok(dir, "repack -q -a -d");
    commit(dir, "d", "d");
    ok(dir, "repack -q -d");
    commit(dir, "e", "e");
    ok(dir, "commit -q --amend -m again");
    assert_eq!(packs(dir, "pack").len(), 2);
}

/// What another program does in `other`: commit, and pack everything into one pack.
/// Returned are all objects that the refs, the logs and the index then need.
fn commit_and_pack(other: &Path) -> Vec<Oid> {
    commit(other, "new", "new");
    ok(other, "repack -q -a -d");
    let idx = packs(other, "idx").pop_first().unwrap();
    let repo = Repository::open(other.join(".git")).unwrap();
    let view = PackIndexView::from_bytes(fs::read(idx).unwrap(), repo.object_format()).unwrap();
    view.iter_oids().collect()
}

/// `dir` becomes what the other program made of it: its pack is there, the packs and loose
/// objects that it replaced are gone, and the refs, logs and index are the new ones.
fn put_in_place(other: &Path, dir: &Path) {
    let (from, to) = (other.join(".git"), dir.join(".git"));
    let old = files(&pack_dir(dir));
    copy_tree(&pack_dir(other), &pack_dir(dir));
    for path in ["refs", "logs"] {
        copy_tree(&from.join(path), &to.join(path));
    }
    fs::copy(from.join("index"), to.join("index")).unwrap();
    for path in old {
        if !pack_dir(other).join(path.file_name().unwrap()).exists() {
            fs::remove_file(path).unwrap();
        }
    }
    for path in files(&to.join("objects")) {
        if path.file_name().unwrap().len() == 2 {
            fs::remove_dir_all(path).unwrap();
        }
    }
}

fn assert_whole(dir: &Path, needed: &[Oid], row: &str) {
    let repo = Repository::open(dir.join(".git")).unwrap();
    let missing = needed.iter().filter(|oid| repo.get_object(oid).is_err());
    assert_eq!(missing.count(), 0, "{row}: objects are missing");
    let head = repo.head_oid().unwrap();
    assert!(needed.contains(&head), "{row}: HEAD");
    ok(dir, "fsck");
}

#[test]
fn a_commit_that_another_program_packs_stays() {
    let Some(tmp) = in_own_process("a_commit_that_another_program_packs_stays") else {
        return;
    };
    let (base, made) = (tmp.path().join("base"), tmp.path().join("made"));
    repository(&base);
    copy_tree(&base, &made);
    let needed = commit_and_pack(&made);
    let mut rows = 0;
    for line in [
        "repack -q -a -d",
        "repack -q -A -d",
        "repack -q -d",
        "gc -q",
        "gc -q --prune=now",
        "maintenance run --quiet --task=gc",
    ] {
        for (name, nth) in [
            // A listed pack is gone when it is read.
            ("packs listed", 1),
            ("objects known", 1),
            // A listed pack is gone when its objects are read.
            ("packs checked", 1),
            ("pack written", 1),
            // `gc` looks a second time before it removes loose objects.
            ("packs listed", 2),
        ] {
            if nth == 2 && !line.starts_with("gc") {
                continue;
            }
            let row = format!("{line} at {name} {nth}");
            let dir = tmp.path().join(format!("row{rows}"));
            copy_tree(&base, &dir);
            let done = Rc::new(Cell::new(false));
            let (made, to, flag) = (made.clone(), dir.clone(), done.clone());
            moment::at(name, nth, move || {
                put_in_place(&made, &to);
                flag.set(true);
            });
            let result = run(&dir, line);
            assert!(done.get(), "{row}: the moment was not reached");
            if let Err(e) = result {
                panic!("{row}: {e}");
            }
            assert_whole(&dir, &needed, &row);
            rows += 1;
        }
    }
    assert_eq!(rows, 26);
}

/// The other program only commits: the new objects are loose, and no pack changes.
#[test]
fn a_commit_that_another_program_makes_stays() {
    let Some(tmp) = in_own_process("a_commit_that_another_program_makes_stays") else {
        return;
    };
    let (base, made) = (tmp.path().join("base"), tmp.path().join("made"));
    repository(&base);
    // Nothing uses this one, so it goes.
    let unused = Path::new(".git/objects/e5/1a4e5ad44eb0f1a5f8c3ae5f8d3a7a7d6a1b2c");
    fs::create_dir_all(base.join(unused).parent().unwrap()).unwrap();
    fs::write(base.join(unused), "x").unwrap();
    copy_tree(&base, &made);
    commit(&made, "new", "new");
    let repo = Repository::open(made.join(".git")).unwrap();
    let needed: Vec<Oid> = crate::cmd::plumbing_ext::reachable_all(&repo, &[])
        .unwrap()
        .into_iter()
        .collect();
    fs::remove_file(made.join(unused)).unwrap();
    for (n, line) in ["gc -q --prune=now", "prune --expire=now", "prune"]
        .iter()
        .enumerate()
    {
        let dir = tmp.path().join(format!("row{n}"));
        copy_tree(&base, &dir);
        let done = Rc::new(Cell::new(false));
        let (made, to, flag) = (made.clone(), dir.clone(), done.clone());
        moment::at("loose objects listed", 1, move || {
            copy_tree(&made.join(".git"), &to.join(".git"));
            flag.set(true);
        });
        ok(&dir, line);
        assert!(done.get(), "{line}: the moment was not reached");
        assert!(!dir.join(unused).exists(), "{line}");
        assert_whole(&dir, &needed, line);
    }
}

/// Each time the packs are listed, the first one gets another name.
fn rename_at_each_listing(dir: PathBuf, times: Rc<Cell<usize>>) {
    moment::at("packs listed", 1, move || {
        let idx = packs(&dir, "idx").pop_first().unwrap();
        for ext in ["pack", "idx"] {
            let new = pack_dir(&dir).join(format!("pack-{:040x}.{ext}", times.get()));
            fs::rename(idx.with_extension(ext), new).unwrap();
        }
        times.set(times.get() + 1);
        rename_at_each_listing(dir, times);
    });
}

#[test]
fn packs_that_never_stay_end_the_command_before_a_change() {
    let test = "packs_that_never_stay_end_the_command_before_a_change";
    let Some(tmp) = in_own_process(test) else {
        return;
    };
    let base = tmp.path().join("base");
    repository(&base);
    for (n, line) in ["repack -q -a -d", "gc -q --prune=now"].iter().enumerate() {
        let dir = tmp.path().join(format!("row{n}"));
        copy_tree(&base, &dir);
        let times = Rc::new(Cell::new(0));
        rename_at_each_listing(dir.clone(), times.clone());
        let error = run(&dir, line).unwrap_err().to_string();
        moment::at("", 0, || {});
        assert_eq!(times.get(), 6, "{line}");
        assert!(error.contains("cannot use '"), "{line}: {error}");
        assert_eq!(packs(&dir, "pack").len(), 2, "{line}");
        ok(&dir, "fsck");
        // Nothing was changed, so the same command works when the packs stay.
        ok(&dir, line);
        assert_eq!(packs(&dir, "pack").len(), 1, "{line}");
        ok(&dir, "fsck");
    }
}

#[test]
fn what_belongs_to_a_replaced_pack_goes_with_it() {
    let Some(tmp) = in_own_process("what_belongs_to_a_replaced_pack_goes_with_it") else {
        return;
    };
    let dir = tmp.path().join("r");
    repository(&dir);
    ok(&dir, "multi-pack-index write");
    let mut old = packs(&dir, "pack");
    let kept = old.pop_first().unwrap();
    fs::write(kept.with_extension("keep"), "").unwrap();
    let replaced = old.pop_first().unwrap();
    for ext in ["rev", "bitmap"] {
        fs::write(replaced.with_extension(ext), "").unwrap();
    }
    ok(&dir, "repack -q -a -d");
    for ext in ["pack", "idx", "keep"] {
        assert!(kept.with_extension(ext).is_file(), "{ext} of the kept pack");
    }
    for ext in ["pack", "idx", "rev", "bitmap"] {
        assert!(
            !replaced.with_extension(ext).exists(),
            "{ext} of the old pack"
        );
    }
    assert!(!pack_dir(&dir).join("multi-pack-index").exists());
    // The new pack of a second run can have the name of a listed one. It must stay.
    for _ in 0..2 {
        ok(&dir, "repack -q -a -d");
        let left = packs(&dir, "pack");
        assert!(left.contains(&kept));
        assert_eq!(left.len(), 2);
    }
    ok(&dir, "fsck");
}
