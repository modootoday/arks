//! `prune`, `gc`, `repack` and `maintenance` delete what nothing uses. When a
//! part of the repository cannot be read, that is not known, so they stop
//! before the first deletion.
//!
//! Git behaviour: exit code 128 and an unchanged object store. Git accepts an
//! object that is missing behind a shallow boundary, named by a log only, or
//! promised to a partial clone.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tempfile::TempDir;

const COMMANDS: [&[&str]; 7] = [
    &["prune"],
    &["gc", "--prune=now"],
    &["repack", "-a", "-d"],
    &["maintenance", "run"],
    &["maintenance", "run", "--task=gc"],
    &["maintenance", "run", "--task=loose-objects"],
    &["maintenance", "run", "--task=incremental-repack"],
];

fn run(cwd: &Path, args: &[&str], input: &str) -> (Option<i32>, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(cwd)
        .env("GIT_AUTHOR_NAME", "Prune Tester")
        .env("GIT_AUTHOR_EMAIL", "prune@example.com")
        .env("GIT_COMMITTER_NAME", "Prune Tester")
        .env("GIT_COMMITTER_EMAIL", "prune@example.com")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .expect("spawn arks");
    let _ = child
        .stdin
        .take()
        .expect("stdin")
        .write_all(input.as_bytes());
    let out = child.wait_with_output().expect("wait");
    let text = |b: Vec<u8>| String::from_utf8_lossy(&b).trim().to_string();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(cwd: &Path, args: &[&str]) -> String {
    let (code, text, message) = run(cwd, args, "");
    assert_eq!(code, Some(0), "{args:?}: {message}");
    text
}

struct Repo {
    _dir: TempDir,
    root: PathBuf,
    /// Four commits, oldest first. The first two are in a pack.
    commits: Vec<String>,
}

impl Repo {
    fn new() -> Self {
        let dir = TempDir::new().unwrap();
        let root = dir.path().join("main");
        fs::create_dir_all(root.join("sub")).unwrap();
        ok(&root, &["init", "-b", "main"]);
        let mut repo = Self {
            _dir: dir,
            root,
            commits: Vec::new(),
        };
        for n in 1..=4 {
            fs::write(repo.root.join("sub/f"), format!("{n}\n")).unwrap();
            ok(&repo.root, &["add", "sub/f"]);
            ok(&repo.root, &["commit", "-m", &format!("{n}")]);
            repo.commits.push(repo.oid("HEAD"));
        }
        fs::remove_dir_all(repo.git("logs")).unwrap();
        repo.pack(&repo.commits[1].clone());
        repo
    }

    fn git(&self, path: &str) -> PathBuf {
        self.root.join(".git").join(path)
    }

    fn oid(&self, rev: &str) -> String {
        ok(&self.root, &["rev-parse", rev])
    }

    fn loose(&self, oid: &str) -> PathBuf {
        self.git("objects").join(&oid[..2]).join(&oid[2..])
    }

    /// Move everything `rev` reaches into a pack of its own.
    fn pack(&self, rev: &str) {
        let list = ok(&self.root, &["rev-list", "--objects", rev]);
        self.pack_list(&list);
    }

    fn pack_list(&self, list: &str) {
        let base = self.git("objects/pack/pack");
        let args = ["pack-objects", base.to_str().unwrap()];
        let (code, _, message) = run(&self.root, &args, list);
        assert_eq!(code, Some(0), "{message}");
        ok(&self.root, &["prune-packed"]);
    }

    /// The one file in `objects/pack` with this extension.
    fn pack_file(&self, extension: &str) -> PathBuf {
        let dir = fs::read_dir(self.git("objects/pack")).unwrap();
        let mut found = dir
            .map(|e| e.unwrap().path())
            .filter(|p| p.extension().is_some_and(|x| x == extension));
        let one = found.next().expect("a pack");
        assert!(found.next().is_none());
        one
    }

    fn edit(&self, path: &Path, change: impl FnOnce(&mut Vec<u8>)) {
        let mut bytes = fs::read(path).unwrap();
        change(&mut bytes);
        // Objects and packs are read-only.
        fs::remove_file(path)
            .or_else(|_| writable_remove(path))
            .unwrap();
        fs::write(path, bytes).unwrap();
    }

    fn remove(&self, path: &Path) {
        fs::remove_file(path)
            .or_else(|_| writable_remove(path))
            .unwrap();
    }

    fn unpack(&self, pack: &Path) {
        let status = Command::new(env!("CARGO_BIN_EXE_arks"))
            .arg("unpack-objects")
            .current_dir(&self.root)
            .stdin(fs::File::open(pack).unwrap())
            .status()
            .unwrap();
        assert!(status.success());
    }

    /// Everything in the object store that holds objects.
    fn files(&self) -> BTreeSet<PathBuf> {
        fn walk(dir: &Path, out: &mut BTreeSet<PathBuf>) {
            for path in fs::read_dir(dir).unwrap().map(|e| e.unwrap().path()) {
                if path.is_dir() {
                    walk(&path, out);
                } else {
                    out.insert(path);
                }
            }
        }
        let mut out = BTreeSet::new();
        walk(&self.git("objects"), &mut out);
        out
    }
}

/// Windows does not delete a read-only file.
#[allow(clippy::permissions_set_readonly_false)]
fn writable_remove(path: &Path) -> std::io::Result<()> {
    let mut permissions = fs::metadata(path)?.permissions();
    permissions.set_readonly(false);
    fs::set_permissions(path, permissions)?;
    fs::remove_file(path)
}

/// Every command stops at `damage` and deletes nothing.
fn stops(what: &str, damage: impl Fn(&Repo)) {
    for args in COMMANDS {
        let repo = Repo::new();
        damage(&repo);
        let before = repo.files();
        let (code, _, message) = run(&repo.root, args, "");
        let after = repo.files();
        let gone: Vec<_> = before.difference(&after).collect();
        assert!(gone.is_empty(), "{what}: {args:?} deleted {gone:?}");
        let expected = if args[0] == "maintenance" { 1 } else { 128 };
        assert_eq!(code, Some(expected), "{what}: {args:?}: {message}");
        assert!(message.contains("fatal: "), "{what}: {args:?}: {message}");
    }
}

/// Every command runs and the objects of `keep` stay.
fn accepts(what: &str, prepare: impl Fn(&Repo) -> Vec<String>) {
    for args in COMMANDS {
        let repo = Repo::new();
        let keep = prepare(&repo);
        let (code, _, message) = run(&repo.root, args, "");
        assert_eq!(code, Some(0), "{what}: {args:?}: {message}");
        for oid in keep {
            let (there, _, _) = run(&repo.root, &["cat-file", "-e", &oid], "");
            assert_eq!(there, Some(0), "{what}: {args:?} deleted {oid}");
        }
    }
}

#[test]
fn a_missing_object_stops_them() {
    stops("commit", |r| r.remove(&r.loose(&r.commits[2])));
    stops("tree", |r| {
        let tree = r.oid(&format!("{}^{{tree}}", r.commits[2]));
        r.remove(&r.loose(&tree));
    });
    stops("directory", |r| {
        let tree = r.oid(&format!("{}:sub", r.commits[2]));
        r.remove(&r.loose(&tree));
    });
    stops("tagged object", |r| {
        let other = ok(&r.root, &["commit-tree", "-m", "x", "HEAD^{tree}"]);
        ok(&r.root, &["tag", "-a", "v1", "-m", "v1", &other]);
        r.remove(&r.loose(&other));
    });
    stops("tip of a branch", |r| {
        let other = ok(&r.root, &["commit-tree", "-m", "x", "HEAD^{tree}"]);
        ok(&r.root, &["branch", "other", &other]);
        fs::remove_dir_all(r.git("logs")).unwrap();
        r.remove(&r.loose(&other));
    });
}

#[test]
fn a_broken_object_stops_them() {
    stops("commit", |r| {
        r.edit(&r.loose(&r.commits[2]), |b| *b = b"broken".to_vec());
    });
    stops("tree", |r| {
        let tree = r.oid(&format!("{}^{{tree}}", r.commits[2]));
        r.edit(&r.loose(&tree), |b| *b = b"broken".to_vec());
    });
}

#[test]
fn a_missing_or_broken_file_stops_repack() {
    for broken in [false, true] {
        for args in COMMANDS.iter().filter(|a| a[0] != "prune") {
            let repo = Repo::new();
            let blob = repo.loose(&repo.oid(&format!("{}:sub/f", repo.commits[2])));
            if broken {
                repo.edit(&blob, |b| *b = b"broken".to_vec());
            } else {
                repo.remove(&blob);
            }
            let before = repo.files();
            let (code, _, message) = run(&repo.root, args, "");
            assert!(before.is_subset(&repo.files()), "{args:?}");
            assert_ne!(code, Some(0), "{args:?}");
            assert!(message.contains("unable to read"), "{args:?}: {message}");
        }
    }
}

#[test]
fn a_pack_that_cannot_be_read_stops_them() {
    stops("no pack at all", |r| {
        r.remove(&r.pack_file("idx"));
        r.remove(&r.pack_file("pack"));
    });
    stops("index of the pack", |r| {
        r.edit(&r.pack_file("idx"), |b| b[0] = 0);
    });
    stops("place of a commit in the index of the pack", |r| {
        let commit = r.commits[1].clone();
        r.edit(&r.pack_file("idx"), |b| {
            let count = usize::from(b[8 + 255 * 4 + 3]);
            let names = 8 + 256 * 4;
            let hex = |n: usize| -> String {
                let name = &b[names + n * 20..names + n * 20 + 20];
                name.iter().map(|x| format!("{x:02x}")).collect()
            };
            let n = (0..count).find(|n| hex(*n) == commit).unwrap();
            b[names + count * 24 + n * 4 + 3] ^= 1;
        });
    });
    stops("cut off", |r| {
        r.edit(&r.pack_file("pack"), |b| b.truncate(b.len() - 25));
    });
    stops("object count", |r| {
        r.edit(&r.pack_file("pack"), |b| b[11] += 1);
    });
}

/// Git reads a version 1 `.idx`, which has rows of offset and name.
#[test]
fn a_pack_with_an_old_index_is_a_pack() {
    accepts("version 1", |r| {
        r.edit(&r.pack_file("idx"), |b| {
            let count = usize::from(b[8 + 255 * 4 + 3]);
            let names = 8 + 256 * 4;
            let mut old = b[8..names].to_vec();
            for n in 0..count {
                let offset = names + count * 24 + n * 4;
                old.extend_from_slice(&b[offset..offset + 4]);
                old.extend_from_slice(&b[names + n * 20..names + n * 20 + 20]);
            }
            old.extend_from_slice(&b[b.len() - 40..b.len() - 20]);
            seal(&mut old);
            *b = old;
        });
        r.commits.clone()
    });
}

/// Damage that takes nothing away from what is in use.
#[test]
fn damage_that_nothing_needs_does_not_stop_them() {
    accepts("checksum of the .idx", |r| {
        r.edit(&r.pack_file("idx"), |b| *b.last_mut().unwrap() ^= 1);
        r.commits.clone()
    });
    for args in [&["gc", "--prune=now"][..], &["repack", "-a", "-d"]] {
        let repo = Repo::new();
        let input = "nothing uses this\n".repeat(20);
        let (_, unused, _) = run(&repo.root, &["hash-object", "-w", "--stdin"], &input);
        let used = repo.pack_file("pack");
        repo.pack_list(&unused);
        let dir = fs::read_dir(repo.git("objects/pack")).unwrap();
        let mut packs = dir.map(|e| e.unwrap().path());
        let other = packs
            .find(|p| p.extension().is_some_and(|x| x == "pack") && *p != used)
            .unwrap();
        // The content of the one object, not the end of the pack.
        repo.edit(&other, |b| {
            let last = b.len() - 26;
            b[last] ^= 1;
        });
        ok(&repo.root, args);
        assert!(!other.exists(), "{args:?}");
        let (there, _, _) = run(&repo.root, &["cat-file", "-e", &repo.commits[0]], "");
        assert_eq!(there, Some(0), "{args:?}");
    }
}

/// The checksum of the `.idx` is right, but it names a wrong place.
#[test]
fn a_wrong_place_in_a_pack_stops_what_deletes_packs() {
    for args in COMMANDS.iter().filter(|a| a[0] != "prune") {
        for damage_pack in [false, true] {
            let repo = Repo::new();
            if damage_pack {
                // One bit in the middle of the pack.
                repo.edit(&repo.pack_file("pack"), |b| {
                    let middle = b.len() / 2;
                    b[middle] ^= 1;
                });
            } else {
                repo.edit(&repo.pack_file("idx"), |b| {
                    let count = usize::from(b[8 + 255 * 4 + 3]);
                    let offsets = 8 + 256 * 4 + count * 24;
                    let (first, second) = b[offsets..offsets + 8].split_at_mut(4);
                    first.swap_with_slice(second);
                    b.truncate(b.len() - 20);
                    seal(b);
                });
            }
            let before = repo.files();
            let (code, _, message) = run(&repo.root, args, "");
            assert!(before.is_subset(&repo.files()), "{args:?}");
            assert_ne!(code, Some(0), "{args:?}");
            assert!(message.contains("fatal: "), "{args:?}: {message}");
        }
    }
}

#[test]
fn an_index_that_cannot_be_read_stops_them() {
    fn stage(tree: &Path) {
        fs::write(tree.join("staged"), "staged\n").unwrap();
        ok(tree, &["add", "staged"]);
    }
    stops("broken index", |r| {
        stage(&r.root);
        r.edit(&r.git("index"), |b| b[0] = 0);
    });
    stops("split index", |r| {
        stage(&r.root);
        r.edit(&r.git("index"), split);
    });
    stops("index of another worktree", |r| {
        let linked = r.root.parent().unwrap().join("linked");
        ok(
            &r.root,
            &["worktree", "add", "--detach", linked.to_str().unwrap()],
        );
        stage(&linked);
        let git_dir = ok(&linked, &["rev-parse", "--absolute-git-dir"]);
        r.edit(&Path::new(&git_dir).join("index"), split);
    });
}

/// Mark an index as split: its entries are in a `sharedindex` file.
fn split(index: &mut Vec<u8>) {
    index[8..12].copy_from_slice(&[0; 4]);
    index.truncate(12);
    index.extend_from_slice(b"link\0\0\0\x14");
    index.extend_from_slice(&[7; 20]);
    seal(index);
}

/// Add the checksum an index ends with.
fn seal(index: &mut Vec<u8>) {
    let sum = arks_hash::hash_container_bytes(arks_hash::ObjectFormat::Sha1, index);
    index.extend_from_slice(sum.as_bytes());
}

#[test]
fn a_log_that_cannot_be_read_stops_them() {
    stops("log", |r| {
        fs::create_dir_all(r.git("logs/HEAD")).unwrap();
    });
}

/// The refs of a worktree are in tables of its own, its `HEAD` too.
#[test]
fn reftables_that_cannot_be_read_stop_them() {
    use arks_oid::{Oid, OidKind};
    use arks_refs::reftable::{REFTABLE_HEAD_STUB, RefValue, ReftableStack};

    for (what, linked_too, damage) in [
        ("broken table of another worktree", true, "table"),
        ("no list of tables in another worktree", true, "list"),
        ("no list of tables", false, "list"),
    ] {
        stops(what, |r| {
            ok(
                &r.root,
                &["refs", "migrate", "--ref-format=reftable", "--no-reflog"],
            );
            let linked = r.root.parent().unwrap().join("linked");
            let mut git_dir = r.git("");
            if linked_too {
                ok(
                    &r.root,
                    &["worktree", "add", "--detach", linked.to_str().unwrap()],
                );
                git_dir = ok(&linked, &["rev-parse", "--absolute-git-dir"]).into();
                let own = ok(&r.root, &["commit-tree", "-m", "own", "HEAD^{tree}"]);
                let stack = ReftableStack::open(git_dir.join("reftable"), OidKind::Sha1);
                if !stack.is_initialized() {
                    stack.init().unwrap();
                }
                let head = RefValue::Direct(Oid::from_hex(&own).unwrap());
                let update = ("HEAD".to_string(), head);
                stack.append_transaction(vec![update], Vec::new()).unwrap();
                fs::write(git_dir.join("HEAD"), REFTABLE_HEAD_STUB).unwrap();
            }
            let list = git_dir.join("reftable/tables.list");
            if damage == "list" {
                fs::remove_file(list).unwrap();
            } else {
                let names = fs::read_to_string(&list).unwrap();
                let newest = list.with_file_name(names.lines().last().unwrap());
                r.edit(&newest, |b| b[30] ^= 0xff);
                r.edit(&newest, |b| b[25] = 0xff);
            }
        });
    }
}

#[test]
fn what_may_be_missing_does_not_stop_them() {
    accepts("only a log names it", |r| {
        let lost = ok(&r.root, &["commit-tree", "-m", "x", "HEAD^{tree}"]);
        ok(&r.root, &["update-ref", "refs/heads/main", &lost]);
        ok(&r.root, &["update-ref", "refs/heads/main", &r.commits[3]]);
        r.remove(&r.loose(&lost));
        r.commits.clone()
    });
    accepts("HEAD of another worktree names nothing", |r| {
        let linked = r.root.parent().unwrap().join("linked");
        ok(
            &r.root,
            &["worktree", "add", "--detach", linked.to_str().unwrap()],
        );
        let git_dir = ok(&linked, &["rev-parse", "--absolute-git-dir"]);
        fs::write(Path::new(&git_dir).join("HEAD"), "").unwrap();
        r.commits.clone()
    });
    accepts("shallow boundary", |r| {
        fs::write(r.git("shallow"), format!("{}\n", r.commits[2])).unwrap();
        r.remove(&r.pack_file("idx"));
        r.remove(&r.pack_file("pack"));
        r.commits[2..].to_vec()
    });
}

#[test]
fn what_an_index_remembers_stays() {
    accepts("resolved conflict", |r| {
        let mut keep = Vec::new();
        // Written to the index by hand: both sides of a resolved conflict.
        for text in ["ours\n", "theirs\n"] {
            let (_, oid, _) = run(&r.root, &["hash-object", "-w", "--stdin"], text);
            keep.push(oid);
        }
        r.edit(&r.git("index"), |b| {
            b.truncate(b.len() - 20);
            let mut data = b"sub/f\x000\x00100644\x00100644\0".to_vec();
            for oid in &keep {
                let byte = |i| u8::from_str_radix(&oid[i..i + 2], 16).unwrap();
                data.extend((0..40).step_by(2).map(byte));
            }
            b.extend_from_slice(b"REUC");
            b.extend_from_slice(&(data.len() as u32).to_be_bytes());
            b.extend_from_slice(&data);
            seal(b);
        });
        keep
    });
}

#[test]
fn a_split_index_is_named() {
    let repo = Repo::new();
    repo.edit(&repo.git("index"), split);
    let (code, _, message) = run(&repo.root, &["prune"], "");
    assert_eq!(code, Some(128));
    assert!(message.contains("index': it is a split index"), "{message}");
}

#[test]
fn a_partial_clone_keeps_its_packs_and_works() {
    accepts("promised file", |r| {
        // Everything comes from the remote but one file, which it promised.
        let old = r.oid(&format!("{}:sub/f", r.commits[2]));
        r.remove(&r.loose(&old));
        let list = ok(
            &r.root,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname)",
            ],
        );
        r.pack_list(&list);
        for entry in fs::read_dir(r.git("objects/pack")).unwrap() {
            let path = entry.unwrap().path();
            if path.extension().is_some_and(|x| x == "pack") {
                fs::write(path.with_extension("promisor"), "").unwrap();
            }
        }
        // A commit made here is not promised, but refers to the same history.
        fs::write(r.root.join("local"), "local\n").unwrap();
        ok(&r.root, &["add", "local"]);
        ok(&r.root, &["commit", "-m", "local"]);
        let mut keep = r.commits.clone();
        keep.push(r.oid("HEAD"));
        keep
    });
    let repo = Repo::new();
    let marker = repo.pack_file("pack").with_extension("promisor");
    fs::write(&marker, "").unwrap();
    ok(&repo.root, &["repack", "-a", "-d"]);
    assert!(marker.exists() && marker.with_extension("pack").exists());
}

#[test]
fn an_index_without_its_pack_holds_nothing() {
    for args in [
        &["prune"][..],
        &["prune-packed"],
        &["repack", "-d"],
        &["repack", "-a", "-d"],
    ] {
        let repo = Repo::new();
        let (idx, pack) = (repo.pack_file("idx"), repo.pack_file("pack"));
        let list = ok(&repo.root, &["rev-list", "--objects", &repo.commits[1]]);
        // The objects are loose again, and only the `.idx` of their pack stays.
        let (moved, saved) = (repo.root.join("p.pack"), fs::read(&idx).unwrap());
        fs::rename(&pack, &moved).unwrap();
        repo.remove(&idx);
        repo.unpack(&moved);
        fs::write(&idx, saved).unwrap();
        // Something new, so that `repack` writes a pack.
        ok(&repo.root, &["commit", "--allow-empty", "-m", "new"]);
        ok(&repo.root, args);
        for line in list.lines() {
            let oid = line.split(' ').next().unwrap();
            let (there, _, _) = run(&repo.root, &["cat-file", "-e", oid], "");
            assert_eq!(there, Some(0), "{args:?} deleted {oid}");
        }
    }
}

#[test]
fn maintenance_leaves_unused_objects_loose() {
    for args in COMMANDS.iter().filter(|a| a[0] == "maintenance") {
        let repo = Repo::new();
        let unused = ok(&repo.root, &["commit-tree", "-m", "unused", "HEAD^{tree}"]);
        repo.pack_list(&unused);
        assert!(!repo.loose(&unused).exists());
        ok(&repo.root, args);
        assert!(repo.loose(&unused).exists(), "{args:?}");
    }
}
