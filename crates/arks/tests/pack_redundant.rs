//! `pack-redundant` names packs for `xargs rm`: never one that is still needed (#1965).
//!
//! Cite: <https://git-scm.com/docs/git-pack-redundant>. Every code and every
//! list was measured with git 2.43.0 and 2.56.1.

use std::collections::BTreeSet;
use std::fs;
use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, SystemTime};

type Outcome = (Option<i32>, String, String);

/// The program in `dir`, without the settings of the machine: its code, output and errors.
fn arks(dir: &Path, args: &[&str]) -> Outcome {
    arks_with(dir, args, "")
}

fn arks_with(dir: &Path, args: &[&str], input: &str) -> Outcome {
    let config = concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config");
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .current_dir(dir)
        .args(["-c", "gc.auto=0", "-c", "maintenance.auto=false"])
        .args(args)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", config)
        .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_NAME"), "n")))
        .envs(["AUTHOR", "COMMITTER"].map(|who| (format!("GIT_{who}_EMAIL"), "n@example.invalid")))
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // The program may end without reading it.
    let _ = child.stdin.take().unwrap().write_all(input.as_bytes());
    let out = child.wait_with_output().unwrap();
    let text = |bytes| String::from_utf8(bytes).unwrap();
    (out.status.code(), text(out.stdout), text(out.stderr))
}

fn ok(dir: &Path, args: &[&str]) -> String {
    let (code, output, errors) = arks(dir, args);
    assert_eq!(code, Some(0), "{args:?}: {errors}");
    output
}

/// A repository with `packs` packs, each with a commit that no other pack has.
fn repository(dir: &Path, packs: usize) {
    ok(dir, &["init", "-q", "-b", "main"]);
    for n in 0..packs {
        fs::write(dir.join(format!("f{n}")), format!("{n}\n")).unwrap();
        ok(dir, &["add", "."]);
        ok(dir, &["commit", "-qm", "c"]);
        ok(dir, &["repack", "-dq"]);
    }
}

#[test]
fn without_the_option_no_pack_is_named() {
    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    repository(dir, 3);
    for (args, expected) in [
        ("", 128),
        ("--all", 128),
        ("--all --verbose", 128),
        ("--all --alt-odb", 128),
        ("nosuch", 128),
        ("--bogus", 129),
        ("--all --al", 129),
        ("--all -q", 129),
        ("--all --i-still-use-this=1", 129),
        ("--i-still-use-this --all --no-verbose", 129),
        ("--i-still-use-this", 128),
        ("--i-still-use-this nosuch", 128),
        ("--i-still-use-this -- --all", 128),
    ] {
        let words = args.split(' ').filter(|word| !word.is_empty());
        let words: Vec<&str> = ["pack-redundant"].into_iter().chain(words).collect();
        let (code, output, errors) = arks(dir, &words);
        assert_eq!((code, output.as_str()), (Some(expected), ""), "{args}");
        let refused = errors.contains("fatal: refusing to run without --i-still-use-this\n");
        let expected = expected == 128 && !args.contains("--i-still-use-this");
        assert_eq!(refused, expected, "{args}: {errors}");
    }
}

const ALL: [&str; 3] = ["pack-redundant", "--i-still-use-this", "--all"];

/// Blobs named by numbers, in packs named by letters.
struct Blobs {
    dir: tempfile::TempDir,
    packs: Vec<(char, String)>,
}

impl Blobs {
    fn new(packs: &[&[u32]]) -> Self {
        Self::with(&["init", "-q"], packs)
    }

    fn with(init: &[&str], packs: &[&[u32]]) -> Self {
        let dir = tempfile::tempdir().unwrap();
        ok(dir.path(), init);
        let mut blobs = Self { dir, packs: vec![] };
        for (name, numbers) in ('A'..).zip(packs) {
            let ids: String = numbers.iter().map(|n| blobs.id(*n) + "\n").collect();
            let args = ["pack-objects", "-q", ".git/objects/pack/pack"];
            let (code, hash, errors) = arks_with(blobs.path(), &args, &ids);
            assert_eq!(code, Some(0), "{errors}");
            blobs.packs.push((name, hash.trim().to_string()));
        }
        ok(blobs.path(), &["prune-packed", "-q"]);
        blobs
    }

    fn path(&self) -> &Path {
        self.dir.path()
    }

    /// Write blob `n` and give its name.
    fn id(&self, n: u32) -> String {
        let args = ["hash-object", "-w", "--stdin"];
        let (_, id, _) = arks_with(self.path(), &args, &format!("blob {n}\n"));
        id.trim().to_string()
    }

    fn file(&self, pack: char, extension: &str) -> String {
        let hash = &self.packs.iter().find(|(name, _)| *name == pack).unwrap().1;
        format!(".git/objects/pack/pack-{hash}.{extension}")
    }

    /// The letters of the packs in `output`, which has both files of each.
    fn letters(&self, output: &str) -> String {
        let named: BTreeSet<&str> = output.lines().collect();
        let both = |pack: char| {
            let files = ["idx", "pack"].map(|e| named.contains(&*self.file(pack, e)));
            assert_eq!(files[0], files[1], "{output}");
            files[0]
        };
        let letters: String = self
            .packs
            .iter()
            .map(|p| p.0)
            .filter(|p| both(*p))
            .collect();
        assert_eq!(named.len(), 2 * letters.len(), "{output}");
        letters
    }

    fn named(&self, args: &[&str], input: &str) -> String {
        let args: Vec<&str> = ALL[..2].iter().chain(args).copied().collect();
        let (code, output, errors) = arks_with(self.path(), &args, input);
        assert_eq!(code, Some(0), "{args:?}: {errors}");
        self.letters(&output)
    }

    /// These blobs with their content, wherever they are. Nothing is written.
    fn content_of(&self, numbers: &[u32]) -> String {
        let id = |n| {
            arks_with(
                self.path(),
                &["hash-object", "--stdin"],
                &format!("blob {n}\n"),
            )
            .1
        };
        let ids: String = numbers.iter().map(id).collect();
        arks_with(self.path(), &["cat-file", "--batch"], &ids).1
    }

    /// Every object with its content.
    fn content(&self) -> String {
        ok(self.path(), &["cat-file", "--batch-all-objects", "--batch"])
    }
}

/// Delete the files that `output` names, as `xargs rm` does.
fn delete(dir: &Path, output: &str) {
    for file in output.lines() {
        // Git makes them read-only, and Windows does not delete such a file.
        let file = dir.join(file);
        let mut permissions = fs::metadata(&file).unwrap().permissions();
        #[allow(clippy::permissions_set_readonly_false)]
        permissions.set_readonly(false);
        fs::set_permissions(&file, permissions).unwrap();
        fs::remove_file(file).unwrap();
    }
}

#[test]
fn only_what_another_pack_has_is_named() {
    for packs in [0, 1, 3] {
        let dir = tempfile::tempdir().unwrap();
        repository(dir.path(), packs);
        let (code, output, errors) = arks(dir.path(), &ALL);
        let expected = if packs == 0 {
            (Some(128), "fatal: Zero packs found!\n")
        } else {
            (Some(0), "")
        };
        assert_eq!((code, errors.as_str()), expected, "{packs} packs");
        assert_eq!(output, "", "{packs} packs");
    }

    let dir = tempfile::tempdir().unwrap();
    let dir = dir.path();
    ok(dir, &["init", "-q", "-b", "main"]);
    let _ = fs::remove_dir(dir.join(".git/objects/pack"));
    let (code, _, errors) = arks(dir, &ALL);
    let none = (Some(128), "fatal: Zero packs found!\n");
    assert_eq!((code, &*errors), none, "without the directory");
    repository(dir, 3);
    let packs = dir.join(".git/objects/pack");
    let old = dir.join("old");
    fs::create_dir(&old).unwrap();
    for file in fs::read_dir(&packs).unwrap() {
        let file = file.unwrap();
        fs::copy(file.path(), old.join(file.file_name())).unwrap();
    }
    ok(dir, &["repack", "-adq"]);
    let of_old = fs::read_dir(&old).unwrap().map(|file| file.unwrap());
    for file in of_old {
        fs::rename(file.path(), packs.join(file.file_name())).unwrap();
    }
    let output = ok(dir, &ALL);
    for extension in [".idx", ".pack"] {
        let count = output.lines().filter(|file| file.ends_with(extension));
        assert_eq!(count.count(), 3, "{output}");
    }
    let log = ok(dir, &["log", "--stat"]);
    delete(dir, &output);
    ok(dir, &["fsck", "--full"]);
    assert_eq!(ok(dir, &["log", "--stat"]), log);
}

#[test]
fn packs_named_and_objects_ignored() {
    let blobs = Blobs::new(&[&[1, 2], &[3, 4], &[1, 2, 3, 4]]);
    let (a, b, c) = (
        blobs.file('A', "pack"),
        blobs.file('B', "pack"),
        blobs.file('C', "pack"),
    );
    let hash = &blobs.packs[0].1;
    let [one, two, three] = [1, 2, 3].map(|n| blobs.id(n) + "\n");
    for (args, input, expected) in [
        (vec!["--all"], "", "AB"),
        (vec!["--all", "nosuch"], "", "AB"),
        (vec![&*a, &*b, &*c], "", "AB"),
        (vec![&*a, &*c], "", "A"),
        (vec![hash, &*c], "", "A"),
        (vec![&*a, &*b], "", ""),
        (vec![&*a, &*a], "", ""),
        (vec![&*a], "", ""),
        (vec![&*a], &format!("{one}{two}"), "A"),
        (
            vec![&*a],
            &format!("{one}{}", two.replace('\n', " words")),
            "A",
        ),
        (vec![&*a], &format!("{one}{three}"), ""),
        (vec![&*a, &*b], &format!("{one}{two}{three}"), "A"),
    ] {
        assert_eq!(blobs.named(&args, input), expected, "{args:?} {input}");
    }

    let idx = blobs.file('A', "idx");
    for (name, input, error) in [
        ("--all", "zz\n", "Bad object ID on stdin: zz\n".into()),
        ("--all", "\n", "Bad object ID on stdin: \n".into()),
        (
            &hash[..39],
            "",
            format!("Bad pack filename: {}", &hash[..39]),
        ),
        (&idx, "", format!("Filename {idx} not found in packed_git")),
    ] {
        let (code, output, errors) = arks_with(blobs.path(), &[ALL[0], ALL[1], name], input);
        assert_eq!((code, output.as_str()), (Some(128), ""), "{name}");
        assert_eq!(errors, format!("fatal: {error}\n"), "{name}");
    }
}

#[test]
fn packs_of_alternates_count_when_asked() {
    let blobs = Blobs::new(&[&[1, 2, 3], &[1, 2], &[5]]);
    let objects = tempfile::tempdir().unwrap();
    fs::create_dir(objects.path().join("pack")).unwrap();
    for extension in ["idx", "pack"] {
        let file = blobs.file('A', extension);
        let name = file.rsplit('/').next().unwrap();
        fs::copy(
            blobs.path().join(&file),
            objects.path().join("pack").join(name),
        )
        .unwrap();
        delete(blobs.path(), &file);
    }
    let info = blobs.path().join(".git/objects/info");
    fs::create_dir_all(&info).unwrap();
    let list = format!("{}\n", objects.path().display());
    fs::write(info.join("alternates"), list).unwrap();

    let all = blobs.content_of(&[1, 2, 3, 5]);
    assert_eq!(blobs.named(&["--all"], ""), "");
    assert_eq!(blobs.named(&["--all", "--alt-odb"], ""), "B");
    // Only the packs that are named count, there as well.
    let (a, b) = (blobs.file('A', "pack"), blobs.file('B', "pack"));
    let a = a.rsplit('/').next().unwrap();
    assert_eq!(blobs.named(&["--alt-odb", &b], ""), "");
    assert_eq!(blobs.named(&["--alt-odb", &b, a], ""), "B");
    assert_eq!(blobs.named(&[&b, a], ""), "");
    delete(
        blobs.path(),
        &ok(blobs.path(), &[&ALL[..], &["--alt-odb"]].concat()),
    );
    assert_eq!(blobs.content_of(&[1, 2, 3, 5]), all);
    assert!(!all.contains("missing"), "{all}");
}

#[test]
fn verbose_counts() {
    let blobs = Blobs::new(&[&[1, 2, 9], &[1, 3, 9], &[1, 4], &[1, 5], &[1, 9]]);
    let args = [&ALL[..], &["--verbose"]].concat();
    let (code, output, errors) = arks(blobs.path(), &args);
    assert_eq!((code, &*blobs.letters(&output)), (Some(0), "E"), "{errors}");
    let mut lines: Vec<&str> = errors.lines().collect();
    let mut stay: Vec<&str> = lines.drain(2..6).collect();
    stay.sort_unstable();
    let mut expected = ['A', 'B', 'C', 'D'].map(|pack| format!("\t{}", blobs.file(pack, "pack")));
    expected.sort_unstable();
    assert_eq!(stay, expected);
    assert_eq!(
        lines,
        [
            "There are 0 packs available in alt-odbs.",
            "The smallest (bytewise) set of packs is:",
            "containing 7 duplicate objects with a total size of 4kb.",
            "A total of 6 unique objects were considered.",
            "Redundant packs (with indexes):",
            "0MB of redundant packs in total.",
        ]
    );
}

#[test]
fn every_object_is_left_after_the_named_packs_are_deleted() {
    let mut state = 0x9e37_79b9_u32;
    let mut random = |below: u32| {
        state ^= state << 13;
        state ^= state >> 17;
        state ^= state << 5;
        state % below
    };
    let mut deleted = 0;
    for round in 0..8 {
        let packs: Vec<Vec<u32>> = (0..3 + random(4))
            .map(|_| {
                let few = 1 + random(6);
                let numbers: BTreeSet<u32> = (0..few).map(|_| random(8)).collect();
                numbers.into_iter().collect()
            })
            .collect();
        let lists: Vec<&[u32]> = packs.iter().map(Vec::as_slice).collect();
        let format = ["init", "-q", "--object-format=sha256"];
        let blobs = Blobs::with(&format[..2 + round % 2], &lists);
        let all = blobs.content();
        let output = ok(blobs.path(), &ALL);
        deleted += output.lines().count();
        delete(blobs.path(), &output);
        assert_eq!(blobs.content(), all, "{packs:?}: {output}");
        assert_eq!(ok(blobs.path(), &ALL), "", "{packs:?}");
    }
    assert_ne!(deleted, 0);
}

/// As in git, only the `.idx` files are looked at. One that cannot be used counts for nothing.
#[test]
fn damaged_packs_are_treated_as_in_git() {
    let too_small = "index file {} is too small";
    let wrong_size = "wrong index v2 file size in {}";
    for (pack, extension, place, bytes, named, error) in [
        ('A', "idx", 0, &[0][..], "", "non-monotonic index {}"),
        ('A', "idx", 8, &[0xff], "", "non-monotonic index {}"),
        ('B', "idx", 8, &[0xff], "", "non-monotonic index {}"),
        ('A', "idx", 1156 - 1, &[], "", wrong_size),
        ('A', "idx", 1156 - 100, &[], "", too_small),
        ('A', "idx", 0, &[], "", too_small),
        ('A', "idx", 1040, &[0x55], "", ""),
        ('A', "pack", 0, &[], "B", ""),
        ('A', "pack", 16, &[0x55], "B", ""),
        ('B', "pack", 16, &[0x55], "B", ""),
    ] {
        let blobs = Blobs::new(&[&[1, 2, 3], &[1, 2]]);
        let file = blobs.file(pack, extension);
        let mut content = fs::read(blobs.path().join(&file)).unwrap();
        // No bytes: the file is cut there.
        match bytes {
            [] => content.truncate(place),
            bytes => content[place..place + bytes.len()].copy_from_slice(bytes),
        }
        delete(blobs.path(), &file);
        fs::write(blobs.path().join(&file), content).unwrap();
        let (code, output, errors) = arks(blobs.path(), &ALL);
        let row = format!("{pack}.{extension} {place} {bytes:?}");
        assert_eq!((code, &*blobs.letters(&output)), (Some(0), named), "{row}");
        let error = match error {
            "" => String::new(),
            error => format!("error: {}\n", error.replace("{}", &file)),
        };
        assert_eq!(errors, error, "{row}");
    }
    // One file of the two alone is no pack: another program may be about to write the other.
    for extension in ["idx", "pack"] {
        let blobs = Blobs::new(&[&[1, 2, 3], &[1, 2]]);
        delete(blobs.path(), &blobs.file('A', extension));
        assert_eq!(blobs.named(&["--all"], ""), "");
    }
}

/// The `.idx` of a pack that is not asked for is not read.
#[test]
fn only_a_pack_that_is_used_is_read() {
    let blobs = Blobs::new(&[&[1, 2, 3], &[1, 2]]);
    let (a, b) = (blobs.file('A', "pack"), blobs.file('B', "pack"));
    let index = blobs.file('B', "idx");
    delete(blobs.path(), &index);
    fs::write(blobs.path().join(&index), "").unwrap();
    let error = format!("error: index file {index} is too small\n");
    let nothing = format!("{error}fatal: Zero packs found!\n");
    for (names, code, errors) in [
        (vec![&a], 0, ""),
        (vec![&a, &b], 0, &*error),
        (vec![&b, &a], 0, &error),
        (vec![&b], 128, &nothing),
        (vec![&b, &b], 128, &format!("{error}{nothing}")),
    ] {
        let args = ALL[..2].iter().copied();
        let args: Vec<&str> = args.chain(names.iter().map(|name| &***name)).collect();
        let expected = (Some(code), String::new(), errors.to_string());
        assert_eq!(arks(blobs.path(), &args), expected, "{names:?}");
    }
}

/// Of equal ones, that with the most objects stays, then the newest.
#[test]
fn of_several_packs_git_s_choice_stays() {
    for (packs, newest, expected) in [
        (vec![&[1, 2][..], &[1, 2, 3], &[3]], 'C', "AC"),
        (vec![&[1, 2], &[2, 3], &[1, 3]], 'A', "B"),
        (vec![&[1, 2], &[2, 3], &[1, 3]], 'B', "A"),
        (vec![&[1, 2, 3], &[2, 3, 4], &[1, 4], &[4]], 'C', "CD"),
        // C and E are equal at the end, but C had more of what was missing in the round before.
        (
            vec![&[3, 4, 5], &[1], &[0, 2], &[1, 2, 3], &[0, 3]],
            'E',
            "BE",
        ),
    ] {
        let blobs = Blobs::new(&packs);
        for (n, (pack, _)) in (0..).zip(&blobs.packs) {
            let age = if *pack == newest { 100 } else { n };
            let time = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000 + age);
            let file = blobs.path().join(blobs.file(*pack, "pack"));
            let mut permissions = fs::metadata(&file).unwrap().permissions();
            #[allow(clippy::permissions_set_readonly_false)]
            permissions.set_readonly(false);
            fs::set_permissions(&file, permissions).unwrap();
            let file = fs::OpenOptions::new().write(true).open(file).unwrap();
            file.set_modified(time).unwrap();
        }
        assert_eq!(blobs.named(&["--all"], ""), expected, "{packs:?} {newest}");
    }
}

/// Git writes the first version of the `.idx` when it is asked to.
#[test]
fn an_index_of_version_1_is_read() {
    let blobs = Blobs::new(&[&[1, 2, 3], &[1, 2]]);
    let file = blobs.path().join(blobs.file('A', "idx"));
    let new = fs::read(&file).unwrap();
    let names = 8 + 1024;
    let offsets = names + 3 * 20 + 3 * 4;
    let mut old = new[8..names].to_vec();
    for n in 0..3 {
        old.extend(&new[offsets + n * 4..][..4]);
        old.extend(&new[names + n * 20..][..20]);
    }
    old.extend(&new[new.len() - 40..]);
    delete(blobs.path(), &blobs.file('A', "idx"));
    fs::write(file, old).unwrap();
    assert_eq!(blobs.named(&["--all"], ""), "B");
}
