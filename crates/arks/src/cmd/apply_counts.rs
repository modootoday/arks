//! `apply`: the hunk headers of a patch against the lines that follow them.
//!
//! Cite: <https://git-scm.com/docs/git-apply> (`--recount`) and
//! <https://git-scm.com/docs/diff-format>. The line that an error names was measured with
//! git 2.56.1.

/// Lines that stand between `diff --git` and the first hunk, and whether one is a change by
/// itself.
const EXTENDED: [(&str, bool); 13] = [
    ("index ", false),
    ("--- ", false),
    ("+++ ", false),
    ("old mode ", false),
    ("similarity index ", false),
    ("dissimilarity index ", false),
    ("new mode ", true),
    ("new file mode ", true),
    ("deleted file mode ", true),
    ("rename from ", true),
    ("rename to ", true),
    ("copy from ", true),
    ("copy to ", true),
];

/// `@@ -<old start>,<old> +<new start>,<new> @@`, and where the line goes on.
struct Header<'a> {
    old_start: &'a [u8],
    old: usize,
    new_start: &'a [u8],
    new: usize,
    rest: &'a [u8],
}

impl<'a> Header<'a> {
    fn read(line: &'a [u8]) -> Option<Self> {
        let (old_start, old, rest) = range(line.strip_prefix(b"@@ -")?)?;
        let (new_start, new, rest) = range(rest.strip_prefix(b" +")?)?;
        let rest = rest.strip_prefix(b" @@")?;
        Some(Self {
            old_start,
            old,
            new_start,
            new,
            rest,
        })
    }

    fn with(&self, old: usize, new: usize) -> Vec<u8> {
        let start = String::from_utf8_lossy;
        let (from, to) = (start(self.old_start), start(self.new_start));
        let mut line = format!("@@ -{from},{old} +{to},{new} @@").into_bytes();
        line.extend_from_slice(self.rest);
        line
    }
}

/// `<start>` or `<start>,<count>`: the start as it stands there, the count, and what follows.
fn range(text: &[u8]) -> Option<(&[u8], usize, &[u8])> {
    let number = |text: &'_ [u8]| -> Option<(usize, usize)> {
        let digits = text.iter().take_while(|b| b.is_ascii_digit()).count();
        let value = std::str::from_utf8(&text[..digits]).ok()?.parse().ok()?;
        Some((digits, value))
    };
    let (digits, _) = number(text)?;
    let (start, rest) = text.split_at(digits);
    let Some(count) = rest.strip_prefix(b",") else {
        return Some((start, 1, rest));
    };
    let (digits, value) = number(count)?;
    Some((start, value, &count[digits..]))
}

/// Whether `line` says that the line before it has no line end. Git takes any words, as they
/// can be translated, but not fewer than this.
fn is_marker(line: &[u8]) -> bool {
    line.starts_with(b"\\ ") && line.strip_suffix(b"\n").unwrap_or(line).len() >= 11
}

/// How many lines of the old and of the new file a line of a hunk stands for.
fn sides(line: &[u8]) -> Option<(usize, usize)> {
    match line.first()? {
        b' ' | b'\n' => Some((1, 1)),
        b'-' => Some((1, 0)),
        b'+' => Some((0, 1)),
        b'\\' => Some((0, 0)),
        _ => None,
    }
}

/// Where the hunk ends whose lines begin at `at`. The error is the first line that does not fit:
/// a hunk goes on until both counts are met, however many lines one side has by then.
fn end_of_hunk(
    lines: &[&[u8]],
    at: usize,
    (old, new): (usize, usize),
    no_change: bool,
) -> Result<usize, usize> {
    let (mut has_old, mut has_new, mut end) = (0, 0, at);
    while (has_old, has_new) != (old, new) {
        let line = lines.get(end).filter(|line| line.ends_with(b"\n"));
        let line = line.filter(|line| line[0] != b'\\' || end > at && is_marker(line));
        let of_file = line.and_then(|line| sides(line)).ok_or(end)?;
        (has_old, has_new) = (has_old + of_file.0, has_new + of_file.1);
        end += 1;
    }
    let changes = |line: &&[u8]| matches!(line[0], b'-' | b'+');
    if !no_change && !lines[at..end].iter().any(changes) {
        return Err(end);
    }
    Ok(end + usize::from(lines.get(end).is_some_and(|line| is_marker(line))))
}

/// The header for all lines up to the next header; none, with a warning, if another line comes
/// before it.
fn counted(header: &Header<'_>, lines: &[&[u8]]) -> Option<Vec<u8>> {
    let (mut old, mut new) = (0, 0);
    for line in lines {
        if let Some(of_file) = sides(line) {
            (old, new) = (old + of_file.0, new + of_file.1);
        } else if line.starts_with(b"@@ -") || line.starts_with(b"diff ") {
            break;
        } else {
            let line = String::from_utf8_lossy(line);
            eprintln!("warning: recount: unexpected line: {line}");
            return None;
        }
    }
    Some(header.with(old, new))
}

/// The file header that begins with the first of `lines`.
struct FileHeader {
    lines: usize,
    /// It says something without a hunk as well: a mode, another name, a new or a deleted file.
    is_change: bool,
    /// It names only one side of a file that is neither new nor deleted.
    lacks_name: bool,
}

impl FileHeader {
    fn read(lines: &[&[u8]]) -> Option<Self> {
        let is = |at: usize, start: &str| {
            let line = lines.get(at);
            line.is_some_and(|line| line.starts_with(start.as_bytes()))
        };
        if is(0, "--- ") && is(1, "+++ ") && is(2, "@@ -") {
            return Some(Self {
                lines: 2,
                is_change: false,
                lacks_name: false,
            });
        }
        if !is(0, "diff --git ") {
            return None;
        }
        // Git does not read a last line that has no line end.
        let is_whole = |at: usize| lines.get(at).is_some_and(|line| line.ends_with(b"\n"));
        let (mut end, mut is_change) = (1, false);
        let next = |end: usize| {
            let mut known = EXTENDED.iter();
            known.find(|(start, _)| is_whole(end) && is(end, start))
        };
        while let Some((_, changes)) = next(end) {
            is_change |= changes;
            end += 1;
        }
        let has = |start: &str| (1..end).any(|at| is(at, start));
        let names_old = ["--- ", "rename from ", "copy from "].into_iter().any(has);
        let names_new = ["+++ ", "rename to ", "copy to "].into_iter().any(has);
        let has_one_side = has("new file mode ") || has("deleted file mode ");
        let lacks_name = names_old != names_new && !has_one_side;
        let is_binary = is(end, "Binary files ") || is_whole(end) && is(end, "GIT binary patch");
        (end > 1).then_some(Self {
            lines: end + usize::from(is_binary),
            is_change: is_change || is_binary,
            lacks_name,
        })
    }
}

/// What the text of a patch is read for.
#[derive(Clone, Copy)]
pub(super) struct Reading<'a> {
    /// The name of the patch in an error.
    pub name: &'a str,
    /// The headers are made to fit the lines first.
    pub recount: bool,
    /// The patch is not only shown.
    pub is_applied: bool,
}

/// A patch that has been read through.
pub(super) struct Checked {
    /// It, without what belongs to no file.
    pub text: Vec<u8>,
    /// The header of each hunk as it stood there before `--recount`.
    pub headers: Vec<Vec<u8>>,
}

/// `patch` without what belongs to no file, if the counts of every hunk are those of its lines.
pub(super) fn checked(patch: &[u8], reading: Reading<'_>) -> Result<Checked, String> {
    let Reading { name, recount, .. } = reading;
    let lines: Vec<&[u8]> = patch.split_inclusive(|b| *b == b'\n').collect();
    let mut out = Vec::with_capacity(patch.len());
    let mut headers = Vec::new();
    // Git counts a line `diff --git` that begins no header twice.
    let (mut at, mut in_file, mut twice) = (0, false, 0);
    while let Some(line) = lines.get(at) {
        let place = |line: usize| format!("{name}:{}", line + 1 + twice);
        let corrupt = |line: usize| format!("error: corrupt patch at {}", place(line));
        // Git does not read a last header that has no line end.
        let header = Header::read(line).filter(|_| line.ends_with(b"\n"));
        if in_file && line.starts_with(b"@@ -") {
            let header = header.ok_or_else(|| corrupt(at))?;
            let fitting = recount.then(|| counted(&header, &lines[at + 1..]));
            let fitting = fitting.flatten().unwrap_or_else(|| line.to_vec());
            let counts = Header::read(&fitting).map_or((0, 0), |header| (header.old, header.new));
            let end = end_of_hunk(&lines, at + 1, counts, recount).map_err(corrupt)?;
            headers.push(line.to_vec());
            out.extend_from_slice(&fitting);
            out.extend(lines[at + 1..end].concat());
            at = end;
            continue;
        }
        if header.is_some() {
            let line = String::from_utf8_lossy(line);
            let line = line.trim_end_matches('\n');
            let place = place(at);
            return Err(format!(
                "error: patch fragment without header at {place}: {line}"
            ));
        }
        let file = FileHeader::read(&lines[at..]);
        in_file = file.is_some();
        let Some(file) = file else {
            twice += usize::from(line.starts_with(b"diff --git "));
            at += 1;
            continue;
        };
        let end = at + file.lines;
        if file.lacks_name {
            let place = place(end);
            return Err(format!(
                "error: git diff header lacks filename information at {place}"
            ));
        }
        let has_hunk = lines.get(end).is_some_and(|line| line.starts_with(b"@@ -"));
        if !file.is_change && !has_hunk && reading.is_applied {
            return Err(format!("error: patch with only garbage at {}", place(end)));
        }
        out.extend(lines[at..end].concat());
        at = end;
    }
    Ok(Checked { text: out, headers })
}

#[cfg(test)]
mod tests {
    use super::{Reading, checked};

    const FILE: &str = "--- a/f\n+++ b/f\n";
    const LINES: &str = " 1\n-2\n+two\n+more\n 3\n";

    fn result(patch: &str, recount: bool) -> Result<String, String> {
        let reading = Reading {
            name: "p",
            recount,
            is_applied: true,
        };
        checked(patch.as_bytes(), reading).map(|p| String::from_utf8(p.text).unwrap())
    }

    #[test]
    fn counts_have_to_fit() {
        let with = |counts: &str| format!("{FILE}@@ {counts} @@ fn\n{LINES}");
        let good = with("-1,3 +1,4");
        assert_eq!(result(&good, false), Ok(good.clone()));
        let corrupt = |line: usize| Err(format!("error: corrupt patch at p:{line}"));
        for (counts, line) in [
            ("-1,3 +1,3", 9),
            ("-1,5 +1,5", 9),
            ("-1 +1", 5),
            ("-1,x +1", 3),
        ] {
            assert_eq!(result(&with(counts), false), corrupt(line), "{counts}");
        }
        assert_eq!(result(&with("-1 +1,9"), true), Ok(good.clone()));
        assert_eq!(result(good.trim_end(), true), corrupt(8));
    }

    #[test]
    fn another_line_ends_the_count() {
        let mail = format!("{FILE}@@ -1,3 +1,4 @@\n{LINES}-- \n2.43.0\n");
        let patch = mail.replace("-- \n2.43.0\n", "");
        assert_eq!(result(&mail, true), Ok(patch));
        let wrong = mail.replace("1,3", "1,5");
        let error = "error: corrupt patch at p:10".to_owned();
        assert_eq!(result(&wrong, true), Err(error));
    }

    #[test]
    fn a_hunk_needs_a_file() {
        let hunk = format!("@@ -1,3 +1,4 @@\n{LINES}");
        let error = |line: usize| {
            let place = format!("p:{line}: @@ -1,3 +1,4 @@");
            Err(format!("error: patch fragment without header at {place}"))
        };
        assert_eq!(result(&format!("text\n{hunk}"), false), error(2));
        let after_text = format!("{FILE}{hunk}text\n{hunk}");
        assert_eq!(result(&after_text, false), error(10));
        let git = format!("diff --git a/f b/f\nindex 0..1 100644\n{hunk}");
        assert_eq!(result(&git, false), Ok(git.clone()));
    }

    #[test]
    fn a_file_needs_a_change() {
        let none = Ok(String::new());
        assert_eq!(result(FILE, false), none);
        assert_eq!(result("diff --git a/f b/f\n", false), none);
        let index = "diff --git a/f b/f\nindex 0..1 100644\n";
        let error = "error: patch with only garbage at p:3".to_owned();
        assert_eq!(result(index, false), Err(error));
        let mode = "diff --git a/f b/f\nold mode 100644\nnew mode 100755\n";
        assert_eq!(result(mode, false), Ok(mode.to_owned()));
    }

    #[test]
    fn a_short_marker_is_no_marker() {
        let hunk = format!("{FILE}@@ -1,3 +1,4 @@\n{LINES}");
        assert_eq!(
            result(&format!("{hunk}\\ short\n"), false),
            Ok(hunk.clone())
        );
        let marked = format!("{hunk}\\ no newline\n");
        assert_eq!(result(&marked, false), Ok(marked.clone()));
    }
}
