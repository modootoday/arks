//! `fast-import`: which lines a stream may hold, and what the import makes of them.
//! Every expected value is what git 2.43.0 and 2.56.1 give for the same stream.
//!
//! Cite: <https://git-scm.com/docs/git-fast-import>

use std::io::Write;
use std::path::Path;
use std::process::{Command, Stdio};
use tempfile::TempDir;

const COMMIT: &str = "commit refs/heads/x\ncommitter A <a@example.com> 1700000000 +0000\n\
                      data 1\nm\nM 644 inline f\ndata 1\na\n";

fn arks(dir: &Path, args: &[&str], stdin: &str) -> (i32, String, String) {
    let mut child = Command::new(env!("CARGO_BIN_EXE_arks"))
        .args(args)
        .current_dir(dir)
        .env("ARKS_PERSONALITY", "git")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("GIT_CONFIG_GLOBAL", dir.join("no-such-config"))
        .env("GIT_COMMITTER_NAME", "A")
        .env("GIT_COMMITTER_EMAIL", "a@example.com")
        .env("GIT_COMMITTER_DATE", "1700000000 +0000")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .unwrap();
    // A refused command may end before it has read everything.
    let _ = child.stdin.take().unwrap().write_all(stdin.as_bytes());
    let o = child.wait_with_output().unwrap();
    let text = |bytes: &[u8]| String::from_utf8_lossy(bytes).trim_end().to_string();
    (o.status.code().unwrap(), text(&o.stdout), text(&o.stderr))
}

fn repo() -> TempDir {
    let dir = TempDir::new().unwrap();
    assert_eq!(arks(dir.path(), &["init", "-q", "-b", "main"], "").0, 0);
    dir
}

/// The exit code and the message of an import, and whether it wrote the branch `x`.
fn import(options: &[&str], stream: &str) -> (i32, String, bool) {
    let dir = repo();
    let args = [&["fast-import", "--quiet"], options].concat();
    let (code, _, err) = arks(dir.path(), &args, stream);
    let x = arks(
        dir.path(),
        &["rev-parse", "-q", "--verify", "refs/heads/x"],
        "",
    );
    (code, err, x.0 == 0)
}

#[track_caller]
fn taken(stream: &str) {
    assert_eq!(import(&[], stream), (0, String::new(), true), "{stream}");
}

/// The stream ends with 128, says why, and writes no ref.
#[track_caller]
fn refused(stream: &str, why: &str) {
    let (code, err, written) = import(&[], stream);
    assert_eq!((code, written), (128, false), "{stream}\n{err}");
    assert!(err.contains(why), "{stream}\n{err}");
}

#[test]
fn a_feature_that_is_not_known_ends_the_import() {
    for feature in [
        "force",
        "date-format=raw",
        "relative-marks",
        "no-relative-marks",
        "get-mark",
        "cat-blob",
        "ls",
        "notes",
    ] {
        taken(&format!("feature {feature}\n{COMMIT}"));
    }
    taken(&format!("feature done\n{COMMIT}done\n"));
    refused(&format!("feature done\n{COMMIT}"), "stream ends early");
    for feature in [
        "no-such-thing",
        "",
        "done=1",
        "Done",
        "done ",
        "date-format",
        "quiet",
    ] {
        let why = format!("does not support feature {feature}.");
        refused(&format!("feature {feature}\n{COMMIT}"), &why);
    }
    for (feature, named) in [
        ("export-marks=m", "export-marks=m"),
        ("import-marks=m", "import-marks"),
        ("import-marks-if-exists=m", "import-marks-if-exists"),
    ] {
        let why = format!("feature '{named}' forbidden in input");
        refused(&format!("feature {feature}\n{COMMIT}"), &why);
    }
    refused(
        &format!("feature date-format=nonsense\n{COMMIT}"),
        "unknown --date-format argument nonsense",
    );
}

#[test]
fn an_option_for_git_that_is_not_known_ends_the_import() {
    for option in [
        "git quiet",
        "git stats",
        "git allow-unsafe-features",
        "git depth=0x10",
        "git active-branches=5",
        "git big-file-threshold=1k",
        "git max-pack-size=2g",
        // Not for git.
        "hg no-such",
        "quiet",
        "git",
    ] {
        let (code, _, written) = import(&[], &format!("option {option}\n{COMMIT}"));
        assert_eq!((code, written), (0, true), "{option}");
    }
    for option in ["no-such", "force", "quiet=1", "date-format=raw", ""] {
        let why = format!("does not support option: {option}");
        refused(&format!("option git {option}\n{COMMIT}"), why.trim_end());
    }
    for option in [
        "depth=x",
        "depth=",
        "depth=-1",
        "depth=1k",
        "max-pack-size=1.5",
    ] {
        let name = option.split('=').next().unwrap();
        let why = format!("--{name}: argument must be a non-negative integer");
        refused(&format!("option git {option}\n{COMMIT}"), &why);
    }
    refused(
        &format!("option git depth=8192\n{COMMIT}"),
        "--depth cannot exceed 8191",
    );
}

#[test]
fn features_and_options_come_first() {
    taken(&format!(
        "option git quiet\nfeature force\noption hg x\nfeature notes\n{COMMIT}"
    ));
    for before in [
        "# c\n",
        "progress p\n",
        "blob\ndata 1\na\n",
        "reset refs/heads/z\n",
    ] {
        for name in ["force", "no-such"] {
            let why = format!("got feature command '{name}' after data command");
            refused(&format!("{before}feature {name}\n{COMMIT}"), &why);
        }
        let why = "got option command 'quiet' after data command";
        refused(&format!("{before}option git quiet\n{COMMIT}"), why);
    }
    taken(&format!("{COMMIT}option hg x\n"));
    // What an earlier checkpoint wrote stays.
    let stream = format!("{COMMIT}checkpoint\nfeature force\n");
    let (code, _, written) = import(&[], &stream);
    assert_eq!((code, written), (128, true));
}

#[test]
fn the_command_line_counts_more_than_a_feature() {
    let stream = format!("feature date-format=now\n{COMMIT}");
    assert_eq!(import(&["--date-format=raw"], &stream).0, 0);
    assert_eq!(
        import(&["--date-format=now", "--date-format=raw"], COMMIT).0,
        0
    );
    assert_eq!(import(&["--date-format=now"], COMMIT).0, 128);
    assert_eq!(import(&["--depth=5", "--max-pack-size=1m"], COMMIT).0, 0);
    assert_eq!(import(&["--depth=x"], COMMIT).0, 128);
    for wrong in ["--no-such", "-q", "extra", "--date-format"] {
        let (code, _, written) = import(&[wrong], COMMIT);
        assert_eq!((code, written), (129, false), "{wrong}");
    }
}

/// The dates of the author and the committer of an import, or its message.
fn dates(format: &str, date: &str) -> Result<String, String> {
    let dir = repo();
    let stream = COMMIT.replace("1700000000 +0000", date);
    let option = format!("--date-format={format}");
    let (code, _, err) = arks(dir.path(), &["fast-import", "--quiet", &option], &stream);
    if code != 0 {
        assert_eq!(code, 128, "{format} {date:?}: {err}");
        let x = arks(dir.path(), &["rev-parse", "-q", "--verify", "x"], "");
        assert_ne!(x.0, 0, "{format} {date:?}");
        return Err(err);
    }
    let commit = arks(dir.path(), &["cat-file", "commit", "refs/heads/x"], "").1;
    let mut found = commit
        .lines()
        .filter_map(|line| line.split_once("> ").map(|(_, date)| date.to_string()));
    let author = found.next().unwrap();
    assert_eq!(found.next().as_ref(), Some(&author), "{commit}");
    Ok(author)
}

#[test]
fn a_raw_date_has_seconds_and_an_offset() {
    for format in ["raw", "raw-permissive"] {
        for date in [
            "0 +0000",
            "-5 +0000",
            "1700000000 -1400",
            "1700000000 +0060",
            "5 +5",
        ] {
            assert_eq!(dates(format, date).as_deref(), Ok(date), "{format}");
        }
        for date in [
            "5", "5 0000", "5  +0000", "5 +05:00", "5 UTC", "now", "x +0000",
        ] {
            let err = dates(format, date).unwrap_err();
            let why = format!("invalid raw date \"{date}\" in ident: A <a@example.com> {date}");
            assert!(err.contains(&why), "{format}: {err}");
        }
    }
    for date in ["1700000000 +1401", "1700000000 -9999", "1700000000 +05000"] {
        assert!(dates("raw", date).is_err(), "{date}");
        assert_eq!(dates("raw-permissive", date).as_deref(), Ok(date));
    }
}

#[test]
fn an_rfc2822_date_can_have_other_forms() {
    for (date, read) in [
        ("Tue, 14 Nov 2023 22:13:20 -0500", "1700018000 -0500"),
        ("14 Nov 2023 22:13:20 +0000", "1700000000 +0000"),
        ("Tue Feb 6 11:22:18 2007 -0500", "1170778938 -0500"),
        ("2023-11-14T22:13:20Z", "1700000000 +0000"),
        ("1700000000 +0100", "1700000000 +0100"),
        ("@5 +0000", "5 +0000"),
    ] {
        assert_eq!(dates("rfc2822", date).as_deref(), Ok(read), "{date}");
    }
    // Without an offset the date is in the zone of the system.
    let here = dates("rfc2822", "Tue, 14 Nov 2023 22:13:20").unwrap();
    assert_eq!(dates("rfc2822", "2023-11-14 22:13:20"), Ok(here));
    for date in ["5 +0000", "now", "yesterday", "14 Nov 2023", "nonsense"] {
        let err = dates("rfc2822", date).unwrap_err();
        let why = format!("invalid rfc2822 date \"{date}\" in ident: ");
        assert!(err.contains(&why), "{err}");
    }
}

#[test]
fn now_is_the_only_word_of_its_format() {
    assert!(dates("now", "now").is_ok());
    for date in ["Now", " now", "1700000000 +0000"] {
        let err = dates("now", date).unwrap_err();
        assert!(
            err.contains(format!("date in ident must be 'now': {date}").trim_end()),
            "{err}"
        );
    }
}

#[test]
fn an_empty_line_may_end_some_commands() {
    let reset = "reset refs/heads/z\n";
    // The last line end of the text belongs to the contents of its `data`.
    let blob = "blob\ndata 1\na\n";
    let tag = "tag t\nfrom refs/heads/x\ntagger A <a@example.com> 5 +0000\ndata 1\nm\n";
    let commit = COMMIT.split("M 644").next().unwrap();
    for (before, most) in [
        (COMMIT.to_string(), 1),
        (commit.to_string(), 1),
        (format!("{commit}deleteall\n"), 1),
        (reset.to_string(), 1),
        ("checkpoint\n".to_string(), 1),
        ("progress p\n".to_string(), 1),
        (blob.to_string(), 0),
        (format!("{COMMIT}{tag}"), 0),
        ("blob\ndata 0\n".to_string(), 1),
        ("blob\ndata <<E\na\nE\n".to_string(), 1),
        (String::new(), 0),
        ("feature force\n".to_string(), 0),
        ("option git quiet\n".to_string(), 0),
        ("# c\n".to_string(), 0),
        (format!("{COMMIT}\n# c\n"), 0),
        (format!("{COMMIT}# c\n"), 1),
    ] {
        for lines in 0..=2 {
            let stream = format!("{before}{}{COMMIT}", "\n".repeat(lines));
            let (code, err, written) = import(&[], &stream);
            if lines <= most {
                assert_eq!((code, written), (0, true), "{stream}\n{err}");
            } else {
                assert_eq!((code, written), (128, false), "{stream}\n{err}");
                assert!(err.ends_with("nsupported command:"), "{stream}\n{err}");
            }
        }
    }
    taken(&format!("{COMMIT}done\n\n\nanything\n"));
    refused("\n", "nsupported command:");
    let (code, err, _) = import(&[], "");
    assert_eq!((code, err.as_str()), (0, ""));
}

#[test]
fn an_empty_line_ends_a_command() {
    for (from, to) in [
        ("commit refs/heads/x\n", "commit refs/heads/x\n\n"),
        ("+0000\n", "+0000\n\n"),
        ("m\n", "m\n\n"),
        ("a\n", "a\n\nM 644 inline g\ndata 1\nb\n"),
    ] {
        let stream = COMMIT.replacen(from, to, 1);
        assert_ne!(stream, COMMIT);
        assert_eq!(import(&[], &stream).0, 128, "{stream}");
    }
}

#[test]
fn comments_may_stand_between_all_lines() {
    let dir = repo();
    let stream = "# c\nblob\n# c\nmark :1\n# c\ndata 4\n# d\n\n# c\n\
                  commit refs/heads/x\n# c\nmark :2\n# c\n\
                  committer A <a@example.com> 1700000000 +0000\n# c\ndata 1\nm\n# c\n\
                  M 644 :1 f\n# c\nM 644 :1 g\n# c\n\n\
                  reset refs/heads/y\n# c\nfrom :2\n\n\
                  tag t\n# c\nfrom :2\n# c\ntagger A <a@example.com> 5 +0000\n# c\n\
                  data 2\nt\n# c";
    let (code, _, err) = arks(dir.path(), &["fast-import", "--quiet"], stream);
    assert_eq!((code, err.as_str()), (0, ""));
    let read = |args: &[&str]| arks(dir.path(), args, "").1;
    let names = read(&["for-each-ref", "--format=%(refname)"]);
    assert_eq!(names, "refs/heads/x\nrefs/heads/y\nrefs/tags/t");
    assert_eq!(read(&["ls-tree", "-r", "--name-only", "y"]), "f\ng");
    assert_eq!(read(&["cat-file", "blob", "x:f"]), "# d");
}

/// A blank more is not the same line.
#[test]
fn lines_are_read_as_they_stand() {
    for (from, to) in [
        ("commit refs/heads/x\n", "commit refs/heads/x \n"),
        ("commit refs/heads/x\n", "commit  refs/heads/x\n"),
        ("committer", " committer"),
        ("+0000\n", "+0000 \n"),
        ("data 1\nm", " data 1\nm"),
    ] {
        let stream = COMMIT.replacen(from, to, 1);
        assert_ne!(stream, COMMIT);
        assert_eq!(import(&[], &stream).0, 128, "{stream}");
    }
    for line in [
        " # c",
        "checkpoint ",
        "done ",
        " ",
        "blob \ndata 1\na",
        "progress",
    ] {
        assert_eq!(import(&[], &format!("{COMMIT}{line}\n")).0, 128, "{line:?}");
    }
    for from in [
        "from refs/heads/x \n",
        " from refs/heads/x\n",
        "merge refs/heads/x\nfrom refs/heads/x\n",
    ] {
        let second = COMMIT
            .replace("heads/x", "heads/y")
            .replace("m\nM", &format!("m\n{from}M"));
        assert_eq!(import(&[], &format!("{COMMIT}{second}")).0, 128, "{second}");
    }
    for (format, date) in [
        ("raw", "5 +0000 "),
        ("raw", ""),
        ("rfc2822", ""),
        ("now", "now "),
        ("now", ""),
    ] {
        assert!(dates(format, date).is_err(), "{format} {date:?}");
    }
    assert_eq!(
        dates("rfc2822", " 1700000000 +0000 "),
        Ok("1700000000 +0000".into())
    );
}

/// A carriage return before the end of a line belongs to the line.
#[test]
fn a_carriage_return_stays_in_its_line() {
    for line in ["commit refs/heads/x\n", "+0000\n", "inline f\ndata 1\na\n"] {
        let stream = COMMIT.replacen(line, &format!("{}\r\n", line.trim_end()), 1);
        assert_ne!(stream, COMMIT);
        assert_eq!(import(&[], &stream).0, 128, "{stream:?}");
    }
    for line in ["deleteall\r\n", "\r\n", "done\r\n"] {
        assert_eq!(import(&[], &format!("{COMMIT}{line}")).0, 128, "{line:?}");
    }
    // What follows a number does not count.
    taken(&COMMIT.replace("data 1\n", "data 1\r\n"));

    let dir = repo();
    let contents = COMMIT.replace("data 1\na\n", "data <<EOF\na\r\nEOF\r\nb\nEOF\n");
    let stream = format!("{contents}\nM 100644 inline g\r\ndata 1\na\n");
    assert_eq!(arks(dir.path(), &["fast-import", "--quiet"], &stream).0, 0);
    let show = |what: &str| {
        let (_, id, _) = arks(dir.path(), &["cat-file", "-s", what], "");
        id
    };
    assert_eq!(show("x:f"), "10");
    let (_, names, _) = arks(dir.path(), &["ls-tree", "--name-only", "x"], "");
    assert_eq!(names, "f\n\"g\\r\"");
}

/// The files of a commit that has `a`, `a b` and `d d/e`, after the lines of `changes`.
fn files(changes: &str) -> Result<String, String> {
    let dir = repo();
    let stream = "commit refs/heads/x\ncommitter A <a@example.com> 1700000000 +0000\n\
                  data 1\nm\nM 644 inline a\ndata 1\n1\nM 644 inline \"a b\"\ndata 1\n2\n\
                  M 644 inline \"d d/e\"\ndata 1\n3\n";
    let stream = format!("{stream}{changes}\n");
    let (code, _, err) = arks(dir.path(), &["fast-import", "--quiet"], &stream);
    if code != 0 {
        assert_eq!(code, 128, "{changes}: {err}");
        return Err(err);
    }
    let names = arks(dir.path(), &["ls-tree", "-r", "-z", "--name-only", "x"], "").1;
    Ok(names.trim_end_matches('\0').replace('\0', "|"))
}

#[test]
fn a_path_goes_to_the_end_of_the_line() {
    for (changes, left) in [
        (
            "M 644 inline a c\ndata 1\n4\nM 644 inline a d\ndata 1\n5",
            "a|a b|a c|a d|d d/e",
        ),
        ("M 644 inline  c \ndata 1\n4", " c |a|a b|d d/e"),
        ("M 644 inline c\"d\"\ndata 1\n4", "a|a b|c\"d\"|d d/e"),
        ("D a b", "a|d d/e"),
        ("D a ", "a|a b|d d/e"),
        ("D d d", "a|a b"),
        ("D d d/e", "a|a b"),
        ("D none", "a|a b|d d/e"),
        ("R a c d", "a b|c d|d d/e"),
        ("R \"a b\" c d", "a|c d|d d/e"),
        ("R \"d d\" f g", "a|a b|f g/e"),
        ("R a  c", " c|a b|d d/e"),
        ("C a c d", "a|a b|c d|d d/e"),
        ("C \"d d\" f g", "a|a b|d d/e|f g/e"),
    ] {
        assert_eq!(files(changes).as_deref(), Ok(left), "{changes}");
    }
}

#[test]
fn a_path_in_quotes_ends_at_the_second_quote() {
    for (changes, left) in [
        (
            "M 644 inline \"c \\101\\\"\"\ndata 1\n4",
            "a|a b|c A\"|d d/e",
        ),
        ("D \"a b\"", "a|d d/e"),
        ("R \"a b\" \"c d\"", "a|c d|d d/e"),
        ("C a \"c d\"", "a|a b|c d|d d/e"),
    ] {
        assert_eq!(files(changes).as_deref(), Ok(left), "{changes}");
    }
    for changes in [
        "M 644 inline \"c d\" e\ndata 1\n4",
        "M 644 inline \"c d\ndata 1\n4",
        "M 644 inline \"c\\qd\"\ndata 1\n4",
        "M 644 inline \"c\\1d\"\ndata 1\n4",
        "M 644 inline \"c\\000d\"\ndata 1\n4",
        "D \"a b\" ",
        "D \"a b\"x",
        "D \"a b",
        "R \"a b\"c",
        "R \"a b\" \"c d\" x",
        "C a \"c d\" x",
    ] {
        assert!(files(changes).is_err(), "{changes}");
    }
}

#[test]
fn a_path_that_cannot_be_ends_the_import() {
    for (changes, why) in [
        ("R a", "missing space after source"),
        ("R \"a b\"", "missing space after source"),
        ("R a ", "missing dest"),
        ("R none c", "path none not in branch"),
        ("C d d f", "path d not in branch"),
        ("R a c//d", "empty path component"),
        ("C a c/", "empty path component"),
        ("M 644 inline /c\ndata 1\n4", "empty path component"),
        ("M 644 inline \ndata 1\n4", "root cannot be"),
        ("R a \"\"", "root cannot be"),
        ("M  644 inline c\ndata 1\n4", "corrupt mode"),
        ("M 644 inline", "invalid dataref"),
    ] {
        let err = files(changes).unwrap_err();
        assert!(err.contains(why), "{changes}: {err}");
    }
    assert!(files("deleteall ").is_err());
}

#[test]
fn the_empty_path_is_the_whole_tree() {
    assert_eq!(
        files("D \"\"\nM 644 inline c\ndata 1\n4").as_deref(),
        Ok("c")
    );
    assert_eq!(files("D ").as_deref(), Ok(""));
    assert_eq!(files("R \"\" n").as_deref(), Ok("n/a|n/a b|n/d d/e"));
    let copied = "a|a b|d d/e|n/a|n/a b|n/d d/e";
    assert_eq!(files("C \"\" n").as_deref(), Ok(copied));
}

#[test]
fn a_new_path_takes_the_place_of_the_old_one() {
    for (changes, left) in [
        ("M 644 inline a/x/y\ndata 1\n4", "a b|a/x/y|d d/e"),
        ("M 644 inline d d\ndata 1\n4", "a|a b|d d"),
        ("R a d d", "a b|d d"),
        ("R \"d d\" a", "a b|a/e"),
        ("C a a/b", "a b|a/b|d d/e"),
        ("C \"d d\" a", "a b|a/e|d d/e"),
        ("R \"d d\" d d/x", "a|a b|d d/x/e"),
        ("R \"d d\" \"\"", "e"),
        ("C \"d d\" \"\"", "e"),
    ] {
        assert_eq!(files(changes).as_deref(), Ok(left), "{changes}");
    }
}

#[test]
fn an_object_has_to_be_there_and_of_the_right_kind() {
    let none = "0000000000000000000000000000000000000001";
    let blob = "56a6051ca2b02b04ef92d5150c9ef600403cb1de"; // "1"
    for (changes, left) in [
        (format!("M 160000 {none} s"), "a|a b|d d/e|s"),
        (format!("M 0644 {blob} s"), "a|a b|d d/e|s"),
        (format!("M 0100755 {blob} s"), "a|a b|d d/e|s"),
        (format!("M 120000 {blob} s"), "a|a b|d d/e|s"),
    ] {
        assert_eq!(files(&changes).as_deref(), Ok(left), "{changes}");
    }
    for (changes, why) in [
        (format!("M 644 {none} s"), "blob not found"),
        (format!("M 040000 {none} s"), "tree not found"),
        (
            format!("M 160000 {blob} s"),
            "not a commit (actually a blob)",
        ),
        (format!("M 040000 {blob} s"), "not a tree (actually a blob)"),
        (
            "M 040000 inline s\ndata 1\n4".into(),
            "directories cannot be",
        ),
        ("M 160000 inline s\ndata 1\n4".into(), "links cannot be"),
        ("M 664 inline s\ndata 1\n4".into(), "corrupt mode"),
    ] {
        let err = files(&changes).unwrap_err();
        assert!(err.contains(why), "{changes}: {err}");
    }
    // A mark for a commit is no file, and a whole tree can be put at a path.
    let dir = repo();
    let first = COMMIT.replacen("committer", "mark :1\ncommitter", 1);
    let import = |stream: &str| arks(dir.path(), &["fast-import", "--quiet"], stream);
    let other = "commit refs/heads/z\ncommitter A <a@example.com> 5 +0000\ndata 1\nm\nM 644 :1 g\n";
    let (code, _, err) = import(&format!("{first}{other}"));
    assert!(
        code == 128 && err.contains("not a blob (actually a commit)"),
        "{err}"
    );
    assert_eq!(import(&first).0, 0);
    let tree = arks(dir.path(), &["rev-parse", "x^{tree}"], "").1;
    let (code, _, err) = import(&format!("{first}M 644 {tree} g\n"));
    assert!(
        code == 128 && err.contains("not a blob (actually a tree)"),
        "{err}"
    );
    let second = COMMIT.replace("heads/x", "heads/y");
    let (code, _, err) = import(&format!("{second}M 040000 {tree} f\nM 040000 {tree} n/t\n"));
    assert_eq!((code, err.as_str()), (0, ""));
    let names = arks(dir.path(), &["ls-tree", "-r", "--name-only", "y"], "").1;
    assert_eq!(names, "f/f\nn/t/f");
}
