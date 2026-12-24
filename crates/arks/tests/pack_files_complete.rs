//! A pack counts when its `.idx` is there. What a killed command leaves is passed over by
//! the next one, and no object goes (#1557).

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};
use tempfile::TempDir;

fn command(program: &str, dir: &Path, line: &str) -> Command {
    let mut command = Command::new(program);
    command
        .args(line.split_whitespace())
        .current_dir(dir)
        .env("HOME", dir)
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_TERMINAL_PROMPT", "0")
        // Git 2.56 repacks in the background after a commit; here only the row does.
        .env("GIT_CONFIG_COUNT", "1")
        .env("GIT_CONFIG_KEY_0", "maintenance.auto")
        .env("GIT_CONFIG_VALUE_0", "false")
        .envs([("GIT_AUTHOR_NAME", "a"), ("GIT_COMMITTER_NAME", "a")])
        .envs([("GIT_AUTHOR_EMAIL", "a@b"), ("GIT_COMMITTER_EMAIL", "a@b")])
        .stdin(Stdio::null());
    command
}

fn run(program: &str, dir: &Path, line: &str) -> (Option<i32>, String) {
    let out = command(program, dir, line).output().unwrap();
    let text = [out.stdout, out.stderr].concat();
    (
        out.status.code(),
        String::from_utf8_lossy(&text).into_owned(),
    )
}

fn ok(program: &str, dir: &Path, line: &str) -> String {
    let (code, text) = run(program, dir, line);
    assert_eq!(code, Some(0), "{program} {line}: {text}");
    text
}

const ARKS: &str = env!("CARGO_BIN_EXE_arks");

/// Bytes that do not get smaller, so that writing a pack takes a while.
fn noise(seed: u64, length: usize) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    std::iter::repeat_with(|| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x.to_le_bytes()[3]
    })
    .take(length)
    .collect()
}

/// Two packs, then loose objects: of a branch, of a tag, of a commit that only the reflog
/// names, and a staged file.
fn repository(size: usize) -> TempDir {
    let tmp = tempfile::tempdir().unwrap();
    let dir = tmp.path();
    ok("git", dir, "init -q -b main .");
    for n in 1..=6 {
        fs::write(dir.join(format!("f{n}")), noise(n, size)).unwrap();
        ok("git", dir, &format!("add f{n}"));
        ok("git", dir, &format!("commit -q -m {n}"));
        match n {
            2 | 4 => drop(ok("git", dir, "repack -q -d")),
            5 => {
                ok("git", dir, "tag -a -m t v1");
                ok("git", dir, "reset -q --hard HEAD~1");
            }
            _ => {}
        }
    }
    fs::write(dir.join("staged"), noise(9, size)).unwrap();
    ok("git", dir, "add staged");
    tmp
}

/// A repository of its own like `from`.
fn copy_of(from: &TempDir) -> TempDir {
    fn copy(from: &Path, to: &Path) {
        for entry in fs::read_dir(from).unwrap().map(Result::unwrap) {
            let to = to.join(entry.file_name());
            if entry.file_type().unwrap().is_dir() {
                fs::create_dir(&to).unwrap();
                copy(&entry.path(), &to);
            } else {
                fs::copy(entry.path(), to).unwrap();
            }
        }
    }
    let tmp = tempfile::tempdir().unwrap();
    copy(from.path(), tmp.path());
    tmp
}

fn objects(dir: &Path) -> Vec<String> {
    let list = "cat-file --batch-all-objects --batch-check=%(objectname)";
    ok("git", dir, list).lines().map(str::to_string).collect()
}

fn nothing_lost(dir: &Path, before: &[String], what: &str) {
    let now = objects(dir);
    let gone = before.iter().filter(|o| !now.contains(o)).count();
    assert_eq!(gone, 0, "{what}: objects lost of {}", before.len());
    let (code, text) = run("git", dir, "fsck");
    assert_eq!(code, Some(0), "{what}: {text}");
}

fn pack_dir(dir: &Path) -> PathBuf {
    dir.join(".git/objects/pack")
}

fn half_a_pack(dir: &Path) -> Vec<u8> {
    let whole = fs::read_dir(pack_dir(dir))
        .unwrap()
        .map(|e| e.unwrap().path())
        .find(|p| p.extension().is_some_and(|x| x == "pack"))
        .unwrap();
    let bytes = fs::read(whole).unwrap();
    bytes[..bytes.len() / 2].to_vec()
}

#[test]
fn a_pack_without_its_index_is_passed_over() {
    let names = [
        "pack-1234567890123456789012345678901234567890.pack",
        "tmp_pack_77_0.pack",
        ".tmp-77-pack-1.pack",
    ];
    let first = repository(300);
    let before = objects(first.path());
    for line in [
        "log --oneline --all",
        "status",
        "fsck",
        "gc",
        "gc --prune=now",
        "repack",
        "repack -a -d",
        "prune",
        "maintenance run",
        "multi-pack-index write",
    ] {
        for (name, empty) in names.iter().flat_map(|n| [(n, false), (n, true)]) {
            let tmp = copy_of(&first);
            let dir = tmp.path();
            let half = if empty { Vec::new() } else { half_a_pack(dir) };
            fs::write(pack_dir(dir).join(name), half).unwrap();
            let what = format!("{line} beside {name}, empty: {empty}");
            let (code, text) = run(ARKS, dir, line);
            assert_eq!(code, Some(0), "{what}: {text}");
            if line == "log --oneline --all" {
                assert_eq!(text.lines().count(), 6, "{what}: {text}");
            }
            nothing_lost(dir, &before, &what);
        }
    }
}

fn remove_locks(dir: &Path) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            remove_locks(&path);
        } else if path.extension().is_some_and(|e| e == "lock") {
            fs::remove_file(&path).unwrap();
        }
    }
}

/// Each of `lines` is killed later at every round, then `gc` and others run.
fn killed_and_then_gc(lines: &[&str]) {
    let first_pack = |dir: &Path| {
        let names = fs::read_dir(pack_dir(dir)).unwrap();
        let mut names: Vec<_> = names.map(|e| e.unwrap().file_name()).collect();
        names.sort();
        let is_pack = |n: &String| n.ends_with(".pack");
        let mut names = names.into_iter().map(|n| n.into_string().unwrap());
        names.find(is_pack).unwrap()
    };
    let first = repository(60_000);
    let before = objects(first.path());
    for line in lines {
        let tmp = copy_of(&first);
        let dir = tmp.path();
        if *line == "multi-pack-index repack" {
            ok("git", dir, "multi-pack-index write");
        }
        let line = line.replace("PACK", &first_pack(dir));
        // Later at every round, until the command is faster.
        for wait in (0..400).step_by(12) {
            let mut child = command(ARKS, dir, &line)
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .unwrap();
            std::thread::sleep(Duration::from_millis(wait));
            let over = child.try_wait().unwrap().is_some();
            let _ = child.kill();
            child.wait().unwrap();
            // The locks of the killed command are not the subject here.
            remove_locks(&dir.join(".git"));
            nothing_lost(dir, &before, &format!("{line}, killed after {wait} ms"));
            if over {
                break;
            }
        }
        for next in ["gc", "repack -a -d", "prune"] {
            let (code, text) = run(ARKS, dir, next);
            let what = format!("{line}, killed, then {next}");
            assert_eq!(code, Some(0), "{what}: {text}");
            nothing_lost(dir, &before, &what);
        }
    }
}

#[test]
fn a_killed_gc_loses_nothing() {
    killed_and_then_gc(&["gc", "maintenance run"]);
}

#[test]
fn a_killed_repack_loses_nothing() {
    killed_and_then_gc(&["repack", "repack -a -d"]);
}

#[test]
fn a_killed_multi_pack_index_loses_nothing() {
    killed_and_then_gc(&["multi-pack-index write", "multi-pack-index repack"]);
}

#[test]
fn a_killed_pack_writer_loses_nothing() {
    killed_and_then_gc(&[
        "pack-objects --all .git/objects/pack/pack",
        "index-pack .git/objects/pack/PACK",
    ]);
}

/// Up to 1.3.16 and 2.2.5 a killed command could leave its whole pack with an empty `.idx`.
#[test]
fn an_empty_index_of_the_same_pack_loses_nothing() {
    let first = repository(300);
    let before = objects(first.path());
    for line in ["gc", "repack -a -d"] {
        let done = copy_of(&first);
        ok(ARKS, done.path(), line);
        let tmp = copy_of(&first);
        let dir = tmp.path();
        let mut left = PathBuf::new();
        for entry in fs::read_dir(pack_dir(done.path())).unwrap() {
            let from = entry.unwrap().path();
            let to = pack_dir(dir).join(from.file_name().unwrap());
            match from.extension().and_then(|x| x.to_str()) {
                Some("pack") => drop(fs::copy(&from, to).unwrap()),
                Some("idx") => {
                    fs::write(&to, b"").unwrap();
                    left = to;
                }
                _ => {}
            }
        }
        if line == "repack -a -d" {
            ok(ARKS, dir, line);
        } else {
            // As git: `gc` stops. With a new `.idx` it goes on.
            assert_eq!(run("git", copy_of(&tmp).path(), line).0, Some(128));
            let (code, text) = run(ARKS, dir, line);
            assert_eq!(code, Some(128), "{line}: {text}");
            fs::remove_file(&left).unwrap();
            let pack = left.with_extension("pack");
            ok("git", dir, &format!("index-pack {}", pack.display()));
            nothing_lost(dir, &before, line);
            ok(ARKS, dir, line);
        }
        nothing_lost(dir, &before, line);
    }
}

/// A repository whose commit `rev` is in a pack of its own; the rest is loose. With the
/// `.idx` of that pack and what it holds.
fn commit_in_a_pack(rev: &str) -> (TempDir, PathBuf, Vec<u8>) {
    let tmp = repository(300);
    let dir = tmp.path();
    let commit = ok("git", dir, &format!("rev-parse {rev}^{{commit}}"));
    let commit = commit.trim();
    ok("git", dir, "tag -d v1");
    let mut child = command("git", dir, "pack-objects -q .git/objects/pack/pack")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()
        .unwrap();
    writeln!(child.stdin.take().unwrap(), "{commit}").unwrap();
    let out = child.wait_with_output().unwrap();
    let name = String::from_utf8(out.stdout).unwrap();
    let idx = pack_dir(dir).join(format!("pack-{}.idx", name.trim()));
    let whole = fs::read(&idx).unwrap();
    let loose = dir
        .join(".git/objects")
        .join(&commit[..2])
        .join(&commit[2..]);
    fs::remove_file(loose).unwrap();
    // Git's file cannot be written; this one can.
    fs::remove_file(&idx).unwrap();
    fs::write(&idx, &whole).unwrap();
    (tmp, idx, whole)
}

/// Some commands stop at an unusable `.idx`, as with git. The others remove the pack with the
/// old ones, and what only the reflog names goes with it.
#[test]
fn a_pack_with_an_unusable_index_is_treated_as_by_git() {
    for (rev, needed) in [("v1", false), ("main", true)] {
        let (tmp, idx, whole) = commit_in_a_pack(rev);
        let pack = Path::new(idx.file_name().unwrap()).with_extension("pack");
        for (bad, keep) in [(0, false), (500, false), (0, true)] {
            fs::write(&idx, &whole[..bad]).unwrap();
            if keep {
                fs::write(idx.with_extension("keep"), b"").unwrap();
            }
            for line in [
                "gc",
                "gc --no-prune",
                "gc --no-cruft",
                "gc --no-cruft --no-prune",
                "gc --prune=now",
                "-c gc.pruneExpire=now gc",
                "repack -a -d",
                "repack -A -d",
                "repack -a -d -k",
                "repack -a -d --keep-pack=PACK",
                "repack -A -d --keep-pack=PACK",
                "repack -A -d --unpack-unreachable=now",
                "prune",
            ] {
                let line = line.replace("PACK", pack.to_str().unwrap());
                let seen = ["git", ARKS].map(|program| {
                    let copy = copy_of(&tmp);
                    let (code, _) = run(program, copy.path(), &line);
                    let stays = pack_dir(copy.path()).join(&pack).exists();
                    (code, stays, objects(copy.path()))
                });
                assert_eq!(seen[0], seen[1], "{line}, {rev}, {bad}, keep {keep}");
                let goes = !needed
                    && !keep
                    && (line.ends_with("gc --prune=now") || line.ends_with("now gc"));
                let goes = goes || !needed && !keep && line == "repack -a -d";
                assert_eq!(seen[1].1, !goes, "{line}, {rev}, {bad}, keep {keep}");
            }
        }
    }
}

/// The packs of git are read-only; `gc` deletes them as well once their objects are in a new one.
#[test]
fn a_gc_deletes_the_old_packs_of_git() {
    let tmp = repository(300);
    let dir = tmp.path();
    ok("git", dir, "-c pack.writeReverseIndex=true gc -q");
    let files = || -> Vec<PathBuf> {
        let entries = fs::read_dir(pack_dir(dir)).unwrap();
        let mut all: Vec<_> = entries.map(|e| e.unwrap().path()).collect();
        all.sort();
        all
    };
    let old = files();
    for kind in ["pack", "idx", "rev"] {
        let file = old
            .iter()
            .find(|f| f.extension().is_some_and(|e| e == kind));
        let file = file.unwrap_or_else(|| panic!("no .{kind} in {old:?}"));
        assert!(fs::metadata(file).unwrap().permissions().readonly());
    }
    ok("git", dir, "commit -q --allow-empty -m another");
    let before = objects(dir);
    ok(ARKS, dir, "gc");
    let new = files();
    assert!(
        new.iter()
            .any(|f| f.extension().is_some_and(|e| e == "pack"))
    );
    let left: Vec<_> = old.iter().filter(|f| new.contains(f)).collect();
    assert!(left.is_empty(), "still there: {left:?}");
    nothing_lost(dir, &before, "gc");
}

/// A pack with a `.keep` stays also when `repack` copies what it holds, and one that
/// `--keep-pack` names stays and is not copied.
#[test]
fn a_pack_to_be_kept_stays_when_its_objects_are_copied() {
    for rev in ["v1", "main"] {
        let (tmp, idx, _) = commit_in_a_pack(rev);
        let pack = Path::new(idx.file_name().unwrap()).with_extension("pack");
        fs::write(idx.with_extension("keep"), b"").unwrap();
        for line in [
            "repack -a -d",
            "repack -a -d -b",
            "repack -d --pack-kept-objects",
            "repack -a -d --pack-kept-objects",
            "repack -a -d --pack-kept-objects --keep-pack=PACK",
            "repack -a -d -k --pack-kept-objects",
            "repack -A -d --pack-kept-objects",
            "repack --cruft -d --pack-kept-objects",
            "-c repack.packKeptObjects=true repack -a -d",
            "-c repack.packKeptObjects=true repack -a -d --no-pack-kept-objects",
            "-c repack.packKeptObjects=false repack -a -d -b",
            "-c repack.packKeptObjects=true gc",
        ] {
            let line = line.replace("PACK", pack.to_str().unwrap());
            let seen = ["git", ARKS].map(|program| {
                let copy = copy_of(&tmp);
                ok(program, copy.path(), &line);
                let kept = pack_dir(copy.path()).join(&pack);
                assert!(kept.exists(), "{program} {line}, {rev}");
                let all = objects(copy.path());
                fs::remove_file(kept.with_extension("idx")).unwrap();
                fs::remove_file(kept).unwrap();
                (all, objects(copy.path()))
            });
            assert_eq!(seen[0], seen[1], "{line}, {rev}");
        }
    }
}

/// Only the file name of a pack, with `.pack`, counts for `--keep-pack`.
#[test]
fn keep_pack_takes_the_whole_file_name() {
    let (tmp, idx, _) = commit_in_a_pack("v1");
    let stem = idx.file_stem().unwrap().to_str().unwrap();
    for (name, stays) in [
        (format!("{stem}.pack"), true),
        (stem.to_string(), false),
        (format!("{stem}.pack.pack"), false),
    ] {
        for program in ["git", ARKS] {
            let copy = copy_of(&tmp);
            let line = format!("repack -a -d --keep-pack={name}");
            ok(program, copy.path(), &line);
            let pack = pack_dir(copy.path()).join(format!("{stem}.pack"));
            assert_eq!(pack.exists(), stays, "{program} {line}");
        }
    }
}

/// What an unusable `.idx` hides is not taken for something that is not there: what hangs
/// below it stays.
#[test]
fn an_unusable_index_stops_what_deletes() {
    // Commit 5 is only named by the reflog.
    let (tmp, idx, whole) = commit_in_a_pack("v1");
    let dir = tmp.path();
    fs::write(&idx, &whole).unwrap();
    let before = objects(dir);
    fs::remove_file(&idx).unwrap();
    for bad in [&whole[..0], &whole[..500]] {
        fs::write(&idx, bad).unwrap();
        for line in [
            "gc",
            "gc --no-prune",
            "repack -A -d",
            "repack -a -d -k",
            "repack --cruft -d",
            "prune",
            "prune -n",
            "maintenance run",
        ] {
            let (code, text) = run("git", copy_of(&tmp).path(), line);
            // Git 2.43 ends `maintenance run` with 1, 2.56 with 128.
            assert!(matches!(code, Some(128 | 1)), "git {line}: {text}");
            let copy = copy_of(&tmp);
            let (code, text) = run(ARKS, copy.path(), line);
            let expected = if line == "maintenance run" { 1 } else { 128 };
            assert_eq!(code, Some(expected), "{line}: {text}");
            let again = pack_dir(copy.path()).join(idx.file_name().unwrap());
            fs::write(again, &whole).unwrap();
            nothing_lost(copy.path(), &before, line);
        }
    }
}

#[test]
fn what_a_killed_command_left_goes_by_its_age() {
    let old = SystemTime::now() - Duration::from_secs(40 * 24 * 3600);
    let rows: [(&str, bool, bool); 5] = [
        ("gc", false, true),
        ("gc --prune=now", false, false),
        ("prune --expire=2.weeks.ago", false, true),
        ("prune", false, false),
        ("prune -n", true, true),
    ];
    let first = repository(300);
    for (line, old_stays, young_stays) in rows {
        for program in ["git", ARKS] {
            let tmp = copy_of(&first);
            let dir = tmp.path();
            for name in ["tmp_pack_old123", "tmp_idx_old123", "tmp_pack_young1"] {
                let file = File::create(pack_dir(dir).join(name)).unwrap();
                if name.contains("old") {
                    file.set_modified(old).unwrap();
                }
            }
            ok(program, dir, line);
            let there = |name: &str| pack_dir(dir).join(name).exists();
            let what = format!("{program} {line}");
            assert_eq!(there("tmp_pack_old123"), old_stays, "{what}");
            assert_eq!(there("tmp_idx_old123"), old_stays, "{what}");
            assert_eq!(there("tmp_pack_young1"), young_stays, "{what}");
        }
    }
}
