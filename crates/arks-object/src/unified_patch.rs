//! Unified diff ("git diff" / format-patch body) parse and hunk apply.
//!
//! Claimed subset: `diff --git` and plain `---`/`+++` file headers,
//! `new file mode` / `deleted file mode` / `new mode`, rename and copy
//! headers, any number of `@@ -a,b +c,d @@` hunks per file, and
//! `\ No newline at end of file`. Hunks apply at the line that the header
//! gives for the new file or at the nearest offset where the preimage matches
//! exactly (no fuzz). A hunk starting at old line 0/1 must match at the start
//! of the file and a hunk without trailing context must match at its end
//! (measured with git 2.43.0 and 2.56.1).
//! Binary patches parse as `binary` and are not applied.
//!
//! Primary: <https://git-scm.com/docs/git-apply>,
//! <https://git-scm.com/docs/diff-format>,
//! <https://www.gnu.org/software/diffutils/manual/html_node/Detailed-Unified.html>.
//! Ownership: Ring 1 presentation format — not CLI I/O.

use crate::ObjectError;
use crate::patch_names::{NameRules, Side};
use std::borrow::Cow;

/// One line of a hunk; content keeps its `\n` unless the patch marks
/// `\ No newline at end of file`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HunkLine {
    Context(Vec<u8>),
    Del(Vec<u8>),
    Add(Vec<u8>),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Hunk {
    pub old_start: usize,
    pub old_count: usize,
    pub new_start: usize,
    pub new_count: usize,
    pub lines: Vec<HunkLine>,
    /// The hunk as it stands in the patch, from its header on; [`rejected_text`] shows it.
    /// Empty for a hunk that was not read from a patch.
    pub text: Vec<u8>,
}

/// The text of `<path>.rej` (`git apply --reject`) for the hunks that did not fit. Git repeats
/// them unchanged, also with `-R`, `--recount` and `--whitespace=fix` (measured with git 2.43.0
/// and 2.56.1).
pub fn rejected_text<'a>(path: &str, hunks: impl IntoIterator<Item = &'a Hunk>) -> Vec<u8> {
    let mut out = format!("diff a/{path} b/{path}\t(rejected hunks)\n").into_bytes();
    for hunk in hunks {
        out.extend_from_slice(&hunk.text);
        if !hunk.text.ends_with(b"\n") {
            out.push(b'\n');
        }
    }
    out
}

/// Changes to one file. `old_path` is `None` for a creation, `new_path`
/// `None` for a deletion.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FilePatch {
    pub old_path: Option<String>,
    pub new_path: Option<String>,
    pub new_mode: Option<u32>,
    /// Octal mode that the patch names for the file before it.
    pub old_mode: Option<u32>,
    pub hunks: Vec<Hunk>,
    pub binary: bool,
    /// Abbreviated pre-/post-image blob ids from the `index <a>..<b>` line.
    pub index_oids: Option<(String, String)>,
    /// The patch copies a file, and one of the two names stands in quotes.
    pub quoted_copy: bool,
    /// The patch was made without context (`git apply --unidiff-zero`): a hunk that has none
    /// is not bound to the start or the end of the file.
    pub unidiff_zero: bool,
}

impl FilePatch {
    /// Path shown in `--stat` / errors: the new path, else the old one.
    pub fn display_path(&self) -> &str {
        self.new_path
            .as_deref()
            .or(self.old_path.as_deref())
            .unwrap_or("")
    }

    /// `(insertions, deletions)` counted from the hunks.
    pub fn line_counts(&self) -> (usize, usize) {
        let mut ins = 0;
        let mut del = 0;
        for h in &self.hunks {
            for l in &h.lines {
                match l {
                    HunkLine::Add(_) => ins += 1,
                    HunkLine::Del(_) => del += 1,
                    HunkLine::Context(_) => {}
                }
            }
        }
        (ins, del)
    }

    /// The same change undone (`git apply -R`).
    pub fn reversed(&self) -> FilePatch {
        FilePatch {
            old_path: self.new_path.clone(),
            new_path: self.old_path.clone(),
            new_mode: self.new_mode,
            old_mode: self.new_mode,
            binary: self.binary,
            quoted_copy: self.quoted_copy,
            unidiff_zero: self.unidiff_zero,
            index_oids: self
                .index_oids
                .as_ref()
                .map(|(a, b)| (b.clone(), a.clone())),
            hunks: self
                .hunks
                .iter()
                .map(|h| Hunk {
                    old_start: h.new_start,
                    old_count: h.new_count,
                    new_start: h.old_start,
                    new_count: h.old_count,
                    text: h.text.clone(),
                    lines: h
                        .lines
                        .iter()
                        .map(|l| match l {
                            HunkLine::Add(b) => HunkLine::Del(b.clone()),
                            HunkLine::Del(b) => HunkLine::Add(b.clone()),
                            HunkLine::Context(b) => HunkLine::Context(b.clone()),
                        })
                        .collect(),
                })
                .collect(),
        }
    }
}

fn bad(msg: impl Into<String>) -> ObjectError {
    ObjectError::BadPatch(msg.into())
}

fn parse_range(s: &str) -> Option<(usize, usize)> {
    match s.split_once(',') {
        Some((a, b)) => Some((a.parse().ok()?, b.parse().ok()?)),
        None => Some((s.parse().ok()?, 1)),
    }
}

/// `@@ -a[,b] +c[,d] @@ ...`
fn parse_hunk_header(line: &[u8]) -> Option<(usize, usize, usize, usize)> {
    // What stands behind the ranges need not be UTF-8.
    let rest = line.strip_prefix(b"@@ -")?;
    let end = rest.windows(3).position(|part| part == b" @@")?;
    let ranges = std::str::from_utf8(&rest[..end]).ok()?;
    let (old, new) = ranges.split_once(" +")?;
    let (a, b) = parse_range(old)?;
    let (c, d) = parse_range(new)?;
    Some((a, b, c, d))
}

/// The lines of a file from `diff --git` in line `i` to its first hunk: where they end, and whether
/// the file is new or deleted.
fn read_git_header(
    lines: &[&[u8]],
    mut i: usize,
    names: &NameRules<'_>,
    fp: &mut FilePatch,
) -> Result<(usize, bool, bool), ObjectError> {
    let strip = |l: &[u8]| -> Vec<u8> { l.strip_suffix(b"\n").unwrap_or(l).to_vec() };
    fp.old_path = names.header(&strip(lines[i])["diff --git ".len()..]);
    fp.new_path = fp.old_path.clone();
    // A name that `---` and `+++` have to repeat.
    let (mut old_is_set, mut new_is_set) = (false, false);
    let (mut creating, mut deleting) = (false, false);
    i += 1;
    // Extended header lines up to the first hunk / next file.
    while i < lines.len() {
        let l = strip(lines[i]);
        let ls = String::from_utf8_lossy(&l).to_string();
        if l.starts_with(b"diff --git ") || l.starts_with(b"@@ ") {
            break;
        }
        fp.quoted_copy |= ls.starts_with("copy from \"") || ls.starts_with("copy to \"");
        if let Some(m) = ls.strip_prefix("new file mode ") {
            creating = true;
            new_is_set = fp.new_path.is_some();
            fp.new_mode = u32::from_str_radix(m.trim(), 8).ok();
        } else if let Some(m) = ls.strip_prefix("deleted file mode ") {
            deleting = true;
            old_is_set = fp.old_path.is_some();
            fp.old_mode = u32::from_str_radix(m.trim(), 8).ok();
        } else if let Some(m) = ls.strip_prefix("old mode ") {
            fp.old_mode = u32::from_str_radix(m.trim(), 8).ok();
        } else if let Some(m) = ls.strip_prefix("new mode ") {
            fp.new_mode = u32::from_str_radix(m.trim(), 8).ok();
        } else if let Some(p) = ls
            .strip_prefix("rename from ")
            .or_else(|| ls.strip_prefix("copy from "))
        {
            fp.old_path = names.moved(p.as_bytes());
            old_is_set = fp.old_path.is_some();
        } else if let Some(p) = ls
            .strip_prefix("rename to ")
            .or_else(|| ls.strip_prefix("copy to "))
        {
            fp.new_path = names.moved(p.as_bytes());
            new_is_set = fp.new_path.is_some();
        } else if ls.starts_with("Binary files ") || ls == "GIT binary patch" {
            fp.binary = true;
        } else if let Some(p) = ls.strip_prefix("--- ") {
            match names.side(p.as_bytes()) {
                Side::Null => creating = true,
                Side::Name(_) if creating => {
                    return Err(bad(format!("expected /dev/null at line {}", i + 1)));
                }
                Side::Name(x) if old_is_set && fp.old_path.as_ref() != Some(&x) => {
                    return Err(bad(format!("inconsistent old filename at line {}", i + 1)));
                }
                Side::Name(x) => fp.old_path = Some(x),
                Side::TooShort => {}
            }
        } else if let Some(p) = ls.strip_prefix("+++ ") {
            match names.side(p.as_bytes()) {
                Side::Null => deleting = true,
                Side::Name(_) if deleting => {
                    return Err(bad(format!("expected /dev/null at line {}", i + 1)));
                }
                Side::Name(x) if new_is_set && fp.new_path.as_ref() != Some(&x) => {
                    return Err(bad(format!("inconsistent new filename at line {}", i + 1)));
                }
                Side::Name(x) => fp.new_path = Some(x),
                Side::TooShort => {}
            }
        } else if let Some(rest) = ls.strip_prefix("index ") {
            let mut words = rest.split_whitespace();
            let ids = words.next().unwrap_or("");
            if let Some(m) = words.next() {
                fp.old_mode = u32::from_str_radix(m, 8).ok();
            }
            if let Some((a, b)) = ids.split_once("..") {
                fp.index_oids = Some((a.to_string(), b.to_string()));
            }
        } else if !ls.starts_with("similarity index ") && !ls.starts_with("dissimilarity index ") {
            break;
        }
        i += 1;
    }
    Ok((i, creating, deleting))
}

/// Parse every file patch in `text` (mail headers and commit messages
/// around the diff are skipped).
pub fn parse_unified_diff(text: &[u8]) -> Result<Vec<FilePatch>, ObjectError> {
    parse_unified_diff_as(text, &NameRules::default())
}

/// The same with `-p<n>` and `--directory`: the names in the result are those of the files.
pub fn parse_unified_diff_as(
    text: &[u8],
    names: &NameRules<'_>,
) -> Result<Vec<FilePatch>, ObjectError> {
    let lines: Vec<&[u8]> = text.split_inclusive(|b| *b == b'\n').collect();
    let strip = |l: &[u8]| -> Vec<u8> { l.strip_suffix(b"\n").unwrap_or(l).to_vec() };
    let mut files = Vec::new();
    let mut i = 0;
    while i < lines.len() {
        let line = strip(lines[i]);
        let git_header = line.starts_with(b"diff --git ");
        let plain_header =
            line.starts_with(b"--- ") && lines.get(i + 1).is_some_and(|n| n.starts_with(b"+++ "));
        if !git_header && !plain_header {
            i += 1;
            continue;
        }
        let mut fp = FilePatch {
            old_path: None,
            new_path: None,
            new_mode: None,
            old_mode: None,
            hunks: Vec::new(),
            binary: false,
            index_oids: None,
            quoted_copy: false,
            unidiff_zero: false,
        };
        let (creating, deleting);
        if git_header {
            (i, creating, deleting) = read_git_header(&lines, i, names, &mut fp)?;
        } else {
            let (old, new) = (
                names.side(&line[4..]),
                names.side(&strip(lines[i + 1])[4..]),
            );
            creating = matches!(old, Side::Null);
            deleting = matches!(new, Side::Null);
            let name = |side| match side {
                Side::Name(name) => Some(name),
                _ => None,
            };
            (fp.old_path, fp.new_path) = (name(old), name(new));
            i += 2;
        }
        // Hunks.
        while i < lines.len() && lines[i].starts_with(b"@@ ") {
            let (a, b, c, d) = parse_hunk_header(&strip(lines[i]))
                .ok_or_else(|| bad(format!("corrupt hunk header at line {}", i + 1)))?;
            let first = i;
            i += 1;
            let mut h = Hunk {
                old_start: a,
                old_count: b,
                new_start: c,
                new_count: d,
                lines: Vec::new(),
                text: Vec::new(),
            };
            let (mut old_left, mut new_left) = (b, d);
            while i < lines.len() && (old_left > 0 || new_left > 0) {
                let raw = lines[i];
                let body = raw.get(1..).unwrap_or(b"").to_vec();
                // An empty line inside a hunk is an empty context line.
                let (tag, body) = if raw == b"\n" {
                    (b' ', b"\n".to_vec())
                } else {
                    (raw[0], body)
                };
                match tag {
                    b' ' => {
                        h.lines.push(HunkLine::Context(body));
                        old_left = old_left.saturating_sub(1);
                        new_left = new_left.saturating_sub(1);
                    }
                    b'-' => {
                        h.lines.push(HunkLine::Del(body));
                        old_left = old_left.saturating_sub(1);
                    }
                    b'+' => {
                        h.lines.push(HunkLine::Add(body));
                        new_left = new_left.saturating_sub(1);
                    }
                    b'\\' => {}
                    _ => return Err(bad(format!("corrupt patch at line {}", i + 1))),
                }
                i += 1;
                // `\ No newline at end of file` applies to the line just read.
                if i < lines.len() && lines[i].starts_with(b"\\ ") {
                    if let Some(last) = h.lines.last_mut() {
                        let (HunkLine::Context(v) | HunkLine::Del(v) | HunkLine::Add(v)) = last;
                        if v.last() == Some(&b'\n') {
                            v.pop();
                        }
                    }
                    i += 1;
                }
            }
            h.text = lines[first..i].concat();
            fp.hunks.push(h);
        }
        if creating && deleting
            || !creating && fp.old_path.is_none()
            || !deleting && fp.new_path.is_none()
        {
            let n = names.strip;
            let s = if n == 1 { "" } else { "s" };
            return Err(bad(format!(
                "git diff header lacks filename information when removing {n} leading pathname component{s}"
            )));
        }
        if creating {
            fp.old_path = None;
        }
        if deleting {
            fp.new_path = None;
        }
        files.push(fp);
    }
    if files.is_empty() {
        return Err(bad("No valid patches in input"));
    }
    Ok(files)
}

/// How a hunk can fit that is not the same as the file.
pub struct Mending<'a> {
    /// A line without its whitespace errors.
    pub mend: &'a dyn Fn(&[u8]) -> Vec<u8>,
    /// Whether an old line fits one that is the same without the errors.
    pub has_mended_context: bool,
    /// Whether blank lines of a hunk fit after the end of the file.
    pub has_blank_end: bool,
}

/// A file with the hunks that fit.
pub struct Applied {
    pub content: Vec<u8>,
    /// The positions of the hunks that do not fit.
    pub rejected: Vec<usize>,
    /// Whether the last hunk fits and reaches the end of the file.
    pub is_at_end: bool,
}

struct Line<'a> {
    text: Cow<'a, [u8]>,
    mended: Cow<'a, [u8]>,
}

impl<'a> Line<'a> {
    fn new(text: &'a [u8], mending: Option<&Mending>) -> Self {
        let mended = mending.map(|m| (m.mend)(text)).filter(|new| new != text);
        Self {
            text: Cow::Borrowed(text),
            mended: mended.map_or(Cow::Borrowed(text), Cow::Owned),
        }
    }
}

/// Where a hunk fits.
struct Place {
    at: usize,
    /// How many lines of the file it covers.
    count: usize,
    /// It fits without the whitespace errors only.
    is_mended: bool,
}

/// The lines of a file while hunks are applied to it. Those of a hunk that is applied are not
/// matched again.
struct Lines<'a> {
    before: Vec<(Line<'a>, bool)>,
    /// From the last line on.
    after: Vec<(Line<'a>, bool)>,
}

impl<'a> Lines<'a> {
    fn len(&self) -> usize {
        self.before.len() + self.after.len()
    }

    fn get(&self, at: usize) -> Option<&(Line<'a>, bool)> {
        self.before.get(at).or_else(|| {
            let from_end = at - self.before.len() + 1;
            self.after.get(self.after.len().checked_sub(from_end)?)
        })
    }

    /// Where the lines `old` of `hunk` are: at the line that the hunk has in the new file, or
    /// as near to it as possible, first below it.
    fn find(
        &self,
        old: &[Line],
        hunk: &Hunk,
        unidiff_zero: bool,
        mending: Option<&Mending>,
    ) -> Option<Place> {
        let ends_with_context = matches!(hunk.lines.last(), Some(HunkLine::Context(_)));
        let from_start = hunk.old_start == 0 || hunk.old_start == 1 && !unidiff_zero;
        let to_end = !ends_with_context && !unidiff_zero;
        let fits = |at: usize| {
            let end = at + old.len();
            let is_same = |(i, line): (usize, &Line)| {
                self.get(at + i).is_some_and(|(there, is_new)| {
                    // The last line without a line end fits one with a line end.
                    let is_whole = !to_end
                        && i + 1 == old.len()
                        && there.text.strip_suffix(b"\n") == Some(line.text.as_ref());
                    !is_new && (there.text == line.text || is_whole)
                })
            };
            end <= self.len()
                && (!to_end || end == self.len())
                && old.iter().enumerate().all(is_same)
        };
        let fits_mended = |at: usize, mending: &Mending| {
            let end = at + old.len();
            let (inside, beyond) = old.split_at(old.len().min(self.len() - at));
            let is_blank = |line: &Line| line.text.iter().all(|b| b" \t\r\n".contains(b));
            let is_same = |(i, line): (usize, &Line)| {
                self.get(at + i)
                    .is_some_and(|(there, is_new)| !is_new && there.mended == line.mended)
            };
            mending.has_mended_context
                && (!to_end || end >= self.len())
                && (beyond.is_empty()
                    || mending.has_blank_end
                        && beyond.iter().all(is_blank)
                        && !inside.iter().all(is_blank))
                && inside.iter().enumerate().all(is_same)
        };
        let place = |at: usize| {
            if at > self.len() || from_start && at > 0 {
                return None;
            }
            let is_exact = fits(at);
            let is_mended = !is_exact && mending.is_some_and(|m| fits_mended(at, m));
            (is_exact || is_mended).then(|| Place {
                at,
                count: old.len().min(self.len() - at),
                is_mended,
            })
        };
        let start = hunk.new_start.saturating_sub(1).min(self.len());
        (0..=self.len())
            .find_map(|off| place(start + off).or_else(|| start.checked_sub(off).and_then(place)))
    }

    /// Put the new lines of `hunk` in their place.
    fn replace(&mut self, place: &Place, hunk: &'a Hunk, mending: Option<&Mending>) {
        while self.before.len() > place.at {
            self.after.extend(self.before.pop());
        }
        while self.before.len() < place.at {
            self.before.extend(self.after.pop());
        }
        self.after.truncate(self.after.len() - place.count);
        for line in &hunk.lines {
            let (text, is_mended) = match line {
                HunkLine::Context(text) => (text, place.is_mended),
                HunkLine::Add(text) => (text, true),
                HunkLine::Del(_) => continue,
            };
            let mut line = Line::new(text, mending);
            if is_mended {
                line.text = line.mended.clone();
            }
            self.before.push((line, true));
        }
    }
}

/// Apply the hunks of `fp` that fit to `old`, the file before it. With `mending` the added
/// lines lose their whitespace errors, and a hunk also fits lines that differ from it in such
/// errors only; they lose them too.
pub fn apply_mending(old: &[u8], fp: &FilePatch, mending: Option<&Mending>) -> Applied {
    let mut lines = Lines {
        before: Vec::new(),
        after: old
            .split_inclusive(|b| *b == b'\n')
            .rev()
            .map(|line| (Line::new(line, mending), false))
            .collect(),
    };
    let mut rejected = Vec::new();
    let mut is_at_end = false;
    for (i, hunk) in fp.hunks.iter().enumerate() {
        let of_old = hunk.lines.iter().filter_map(|l| match l {
            HunkLine::Context(b) | HunkLine::Del(b) => Some(Line::new(b, mending)),
            HunkLine::Add(_) => None,
        });
        let of_old: Vec<Line> = of_old.collect();
        match lines.find(&of_old, hunk, fp.unidiff_zero, mending) {
            Some(place) => {
                is_at_end = place.at + place.count == lines.len();
                lines.replace(&place, hunk, mending);
            }
            None => {
                is_at_end = false;
                rejected.push(i);
            }
        }
    }
    let mut content = Vec::with_capacity(old.len());
    for (line, _) in lines.before.iter().chain(lines.after.iter().rev()) {
        content.extend_from_slice(&line.text);
    }
    Applied {
        content,
        rejected,
        is_at_end,
    }
}

/// Apply the hunks of `fp` that fit to `old` (the preimage file content): the result and the
/// positions of the others.
pub fn apply_fitting_hunks(old: &[u8], fp: &FilePatch) -> (Vec<u8>, Vec<usize>) {
    let applied = apply_mending(old, fp, None);
    (applied.content, applied.rejected)
}

/// Apply `fp`'s hunks to `old` (the preimage file content). On a mismatch
/// returns the old start line of the first hunk that does not apply.
pub fn apply_hunks(old: &[u8], fp: &FilePatch) -> Result<Vec<u8>, usize> {
    let (new, rejected) = apply_fitting_hunks(old, fp);
    match rejected.first() {
        Some(first) => Err(fp.hunks[*first].old_start),
        None => Ok(new),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PATCH: &str = "diff --git a/f.txt b/f.txt\nindex 1..2 100644\n--- a/f.txt\n+++ b/f.txt\n@@ -1,3 +1,3 @@\n a\n-b\n+B\n c\n@@ -5,2 +5,3 @@\n e\n f\n+g\n";

    #[test]
    fn parse_and_apply_multi_hunk() {
        let fps = parse_unified_diff(PATCH.as_bytes()).unwrap();
        assert_eq!(fps.len(), 1);
        assert_eq!(fps[0].hunks.len(), 2);
        assert_eq!(fps[0].line_counts(), (2, 1));
        let out = apply_hunks(b"a\nb\nc\nd\ne\nf\n", &fps[0]).unwrap();
        assert_eq!(out, b"a\nB\nc\nd\ne\nf\ng\n");
        let back = apply_hunks(&out, &fps[0].reversed()).unwrap();
        assert_eq!(back, b"a\nb\nc\nd\ne\nf\n");
    }

    #[test]
    fn apply_with_offset_and_mismatch() {
        let fps = parse_unified_diff(PATCH.as_bytes()).unwrap();
        // The first hunk starts at line 1, so it must match at the beginning.
        assert_eq!(apply_hunks(b"x\na\nb\nc\nd\ne\nf\n", &fps[0]), Err(1));
        assert_eq!(apply_hunks(b"q\nr\n", &fps[0]), Err(1));
        // No trailing context: the second hunk must match at the end.
        assert_eq!(apply_hunks(b"a\nb\nc\nd\ne\nf\nz\n", &fps[0]), Err(5));
        let mid = "--- a/f\n+++ b/f\n@@ -3,3 +3,3 @@\n c\n-d\n+D\n e\n";
        let fp = &parse_unified_diff(mid.as_bytes()).unwrap()[0];
        let out = apply_hunks(b"x\na\nb\nc\nd\ne\nf\n", fp).unwrap();
        assert_eq!(out, b"x\na\nb\nc\nD\ne\nf\n");
    }

    #[test]
    fn a_line_after_the_end_is_the_end() {
        let at = |line: usize| {
            let patch = format!("--- a/f\n+++ b/f\n@@ -{line},0 +{line} @@\n+x\n");
            parse_unified_diff(patch.as_bytes()).unwrap().remove(0)
        };
        for line in [1, 2, 9] {
            assert_eq!(apply_hunks(b"", &at(line)).unwrap(), b"x\n");
        }
        for line in [2, 3, 9] {
            assert_eq!(apply_hunks(b"1\n", &at(line)).unwrap(), b"1\nx\n");
        }
        assert_eq!(apply_hunks(b"1\n", &at(1)), Err(1));
    }

    #[test]
    fn only_the_last_line_fits_without_its_line_end() {
        let mark = "\\ No newline at end of file\n";
        let at = |first: &str, last: &str| {
            let patch = format!("--- a/f\n+++ b/f\n@@ -2,3 +2,3 @@\n 2\n-3\n{first}+x\n 4\n{last}");
            parse_unified_diff(patch.as_bytes()).unwrap().remove(0)
        };
        let old = b"1\n2\n3\n4\n5\n";
        assert_eq!(apply_hunks(old, &at("", "")).unwrap(), b"1\n2\nx\n4\n5\n");
        // As in git, the two lines become one.
        assert_eq!(apply_hunks(old, &at("", mark)).unwrap(), b"1\n2\nx\n45\n");
        assert_eq!(apply_hunks(old, &at(mark, "")), Err(2));
    }

    #[test]
    fn hunks_without_context_fit_anywhere_with_unidiff_zero() {
        let patch = "--- a/f\n+++ b/f\n@@ -1,0 +2 @@\n+x\n@@ -3 +4 @@\n-3\n+y\n";
        let mut fp = parse_unified_diff(patch.as_bytes()).unwrap().remove(0);
        fp.unidiff_zero = true;
        let old = b"1\n2\n3\n4\n";
        assert_eq!(apply_hunks(old, &fp).unwrap(), b"1\nx\n2\ny\n4\n");
        let back = fp.reversed();
        assert_eq!(apply_hunks(b"1\nx\n2\ny\n4\n", &back).unwrap(), old);
    }

    #[test]
    fn a_hunk_can_fit_above_the_one_before_it() {
        let hunk =
            |line: usize, old: &str| format!("@@ -{line},3 +{line},3 @@\n a\n-{old}\n+x\n b\n");
        let patch = ["--- a/f\n+++ b/f\n", &hunk(5, "2"), &hunk(5, "1")].concat();
        let fp = parse_unified_diff(patch.as_bytes()).unwrap().remove(0);
        let new = apply_hunks(b"a\n1\nb\na\n2\nb\n", &fp).unwrap();
        assert_eq!(new, b"a\nx\nb\na\nx\nb\n");
        let (new, rejected) = apply_fitting_hunks(b"a\n1\nb\n", &fp);
        assert_eq!((new.as_slice(), rejected), (&b"a\nx\nb\n"[..], vec![0]));
    }

    #[test]
    fn creation_deletion_and_no_newline() {
        let p = "diff --git a/n b/n\nnew file mode 100644\n--- /dev/null\n+++ b/n\n@@ -0,0 +1 @@\n+x\n\\ No newline at end of file\ndiff --git a/d b/d\ndeleted file mode 100644\n--- a/d\n+++ /dev/null\n@@ -1 +0,0 @@\n-y\n";
        let fps = parse_unified_diff(p.as_bytes()).unwrap();
        assert_eq!(fps[0].old_path, None);
        assert_eq!(fps[0].new_mode, Some(0o100644));
        assert_eq!(apply_hunks(b"", &fps[0]).unwrap(), b"x");
        assert_eq!(fps[1].new_path, None);
        assert_eq!(apply_hunks(b"y\n", &fps[1]).unwrap(), b"");
    }
}
