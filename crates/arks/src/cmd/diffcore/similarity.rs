//! How much of one content is found in another: the measure behind the
//! similarity index, `-B` and `--dirstat=changes`.
//!
//! gitdiffcore(7) says that contents are compared by the amount of data they
//! share. The pieces that are compared were measured on git 2.43.0 and 2.56.1:
//!
//! - A piece ends after a line feed, or after 64 bytes without one.
//! - The order of the pieces does not matter; how often each one occurs does.
//! - In a text the carriage return of a CRLF is not part of the piece. It still
//!   counts in the size of the content.
//! - NUL bytes at the start of a piece count in its length but do not make it a
//!   different piece.
//! - The rest after the last line feed is a piece too. (git 2.43.0 leaves it
//!   out, git 2.56.1 does not.)

use super::options::MAX_SCORE;
use super::xdiff::is_binary;

/// The longest piece, in bytes.
const PIECE_MAX: usize = 64;

/// What tells one piece from another: its bytes, and whether a line feed ends it.
type Piece<'a> = (&'a [u8], bool);

/// The pieces of one content. To compare one content with many others, make its
/// pieces once.
pub struct Pieces<'a> {
    content: &'a [u8],
    /// How many bytes each piece makes up in total, in the order of the pieces.
    bytes: Vec<(Piece<'a>, u64)>,
}

impl<'a> Pieces<'a> {
    pub fn of(content: &'a [u8]) -> Self {
        let text = !is_binary(content);
        let mut bytes = Vec::new();
        let mut rest = content;
        while !rest.is_empty() {
            bytes.push(next_piece(&mut rest, text));
        }
        bytes.sort_unstable();
        bytes.dedup_by(|next, kept| {
            let same = next.0 == kept.0;
            if same {
                kept.1 += next.1;
            }
            same
        });
        Self { content, bytes }
    }

    /// See [`count_changes`]; `self` is the old content.
    pub fn changes_to(&self, dst: &Self) -> (u64, u64) {
        let (mut copied, mut added) = (0, 0);
        let mut old = self.bytes.iter().peekable();
        for (piece, there) in &dst.bytes {
            while old.next_if(|(other, _)| other < piece).is_some() {}
            let before = old
                .next_if(|(other, _)| other == piece)
                .map_or(0, |(_, bytes)| *bytes);
            copied += before.min(*there);
            added += there.saturating_sub(before);
        }
        (copied, added)
    }

    /// See [`similarity`]; `self` is the old content.
    pub fn similarity_to(&self, dst: &Self, min: u32) -> u32 {
        let (src, new) = (self.content, dst.content);
        if src == new {
            return MAX_SCORE;
        }
        if out_of_reach(src, new, min) {
            0
        } else {
            score(self.changes_to(dst).0, src, new)
        }
    }

    /// The same score for a content that is compared with this one and few others: its pieces
    /// are looked up and not sorted. When it is less than `min`, the result is too, but it can
    /// be another number.
    pub fn similarity_to_content(&self, dst: &[u8], min: u32) -> u32 {
        if self.content == dst {
            return MAX_SCORE;
        }
        let text = !is_binary(dst);
        let mut left: Vec<u64> = self.bytes.iter().map(|(_, bytes)| *bytes).collect();
        let (mut copied, mut rest) = (0, dst);
        while !rest.is_empty() {
            if score(copied + rest.len() as u64, self.content, dst) < min {
                return 0;
            }
            let (piece, bytes) = next_piece(&mut rest, text);
            if let Ok(at) = self.bytes.binary_search_by(|(old, _)| old.cmp(&piece)) {
                let taken = left[at].min(bytes);
                left[at] -= taken;
                copied += taken;
            }
        }
        score(copied, self.content, dst)
    }
}

/// How many bytes of `src` are found in `dst`, and how many bytes of `dst` are
/// not from `src`.
pub fn count_changes(src: &[u8], dst: &[u8]) -> (u64, u64) {
    Pieces::of(src).changes_to(&Pieces::of(dst))
}

/// Whether the sizes of two different contents rule out a score of `min`.
pub fn out_of_reach(src: &[u8], dst: &[u8], min: u32) -> bool {
    score(src.len().min(dst.len()) as u64, src, dst) < min
}

/// The score of two different contents that have `common` bytes in common.
fn score(common: u64, src: &[u8], dst: &[u8]) -> u32 {
    (common * u64::from(MAX_SCORE) / src.len().max(dst.len()) as u64) as u32
}

/// Takes the piece at the start of `rest`: what is compared, and how many bytes it counts.
fn next_piece<'a>(rest: &mut &'a [u8], text: bool) -> (Piece<'a>, u64) {
    let ((data, line), used) = first_piece(rest, text);
    let nuls = data.iter().take_while(|b| **b == 0).count();
    *rest = &rest[used..];
    let bytes = (data.len() + usize::from(line)) as u64;
    ((&data[nuls..], line), bytes)
}

/// The piece at the start of `rest`, and how many bytes of `rest` it takes.
fn first_piece(rest: &[u8], text: bool) -> (Piece<'_>, usize) {
    // One byte more than a piece holds: the carriage return that is left out.
    let window = &rest[..rest.len().min(PIECE_MAX + 1)];
    if let Some(end) = window.iter().position(|b| *b == b'\n') {
        let line = &rest[..end];
        let line = match line.strip_suffix(b"\r") {
            Some(line) if text => line,
            _ => line,
        };
        if line.len() < PIECE_MAX {
            return ((line, true), end + 1);
        }
    }
    let end = rest.len().min(PIECE_MAX);
    ((&rest[..end], false), end)
}

#[cfg(test)]
mod tests {
    use super::*;

    const TEN: &[u8] =
        b"line 0\nline 1\nline 2\nline 3\nline 4\nline 5\nline 6\nline 7\nline 8\nline 9\n";

    fn similarity(src: &[u8], dst: &[u8], min: u32) -> u32 {
        if src != dst && out_of_reach(src, dst, min) {
            return 0;
        }
        let score = Pieces::of(src).similarity_to(&Pieces::of(dst), min);
        for (src, dst) in [(src, dst), (dst, src)] {
            let looked_up = Pieces::of(src).similarity_to_content(dst, min);
            assert_eq!(looked_up.max(min), score.max(min));
        }
        score
    }

    /// The similarity index in percent, as `diff -M` prints it.
    fn percent(src: &[u8], dst: &[u8]) -> u32 {
        similarity(src, dst, 0) * 100 / MAX_SCORE
    }

    fn crlf(text: &[u8]) -> Vec<u8> {
        text.split_inclusive(|b| *b == b'\n')
            .flat_map(|l| [&l[..l.len() - 1], b"\r\n"].concat())
            .collect()
    }

    #[test]
    fn order_does_not_matter_and_number_does() {
        assert_eq!(percent(TEN, &[&TEN[35..], &TEN[..35]].concat()), 100);
        assert_eq!(percent(TEN, &TEN[..63]), 90);
        assert_eq!(percent(&b"again\n".repeat(10), &b"again\n".repeat(5)), 50);
        assert_eq!(count_changes(TEN, &[TEN, &TEN[..7]].concat()), (70, 7));
        assert_eq!(count_changes(&[TEN, &TEN[..7]].concat(), TEN), (70, 0));
    }

    #[test]
    fn contents_without_a_common_part() {
        assert_eq!(similarity(b"", b"", MAX_SCORE), MAX_SCORE);
        assert_eq!(similarity(b"", TEN, 0), 0);
        assert_eq!(similarity(TEN, b"", 0), 0);
        assert_eq!(similarity(TEN, b"other\n", 0), 0);
        assert_eq!(count_changes(b"", TEN), (0, 70));
        assert_eq!(count_changes(TEN, b""), (0, 0));
    }

    #[test]
    fn sizes_that_rule_out_the_score() {
        let half = &TEN[..35];
        assert_eq!(similarity(TEN, half, MAX_SCORE / 2), MAX_SCORE / 2);
        assert_eq!(similarity(TEN, half, MAX_SCORE / 2 + 1), 0);
    }

    #[test]
    fn a_carriage_return_before_a_line_feed_only_counts_in_the_size() {
        let dos = crlf(TEN);
        assert_eq!(count_changes(TEN, &dos), (70, 0));
        assert_eq!(count_changes(&dos, TEN), (70, 0));
        assert_eq!(percent(TEN, &dos), 87);
        // Elsewhere it is a byte like any other.
        assert_eq!(count_changes(b"a\rb\n", b"ab\n"), (0, 3));
        assert_eq!(count_changes(b"a\r\r\n", b"a\r\n"), (0, 2));
        assert_eq!(count_changes(b"a\r", b"a"), (0, 1));
        // A binary content keeps it.
        assert_eq!(count_changes(b"\0\na\r\n", b"\0\na\n"), (2, 2));
        let late = [b"z".repeat(8000), b"\0\n".to_vec()].concat();
        assert_eq!(
            count_changes(
                &[&late[..], b"a\r\n"].concat(),
                &[&late[..], b"a\n"].concat()
            ),
            (8004, 0)
        );
    }

    #[test]
    fn long_lines_are_cut_after_64_bytes() {
        let long: Vec<u8> = (0..200u8).map(|i| b'0' + i % 71).collect();
        let changed = |at: usize| {
            let mut other = long.clone();
            other[at] = b'!';
            count_changes(&long, &other)
        };
        assert_eq!(changed(0), (136, 64));
        assert_eq!(changed(191), (136, 64));
        assert_eq!(changed(192), (192, 8));
        // The line feed is the 64th byte, the first after the cut, or missing.
        let with = |n: usize, end: &[u8]| [&long[..n], end].concat();
        assert_eq!(count_changes(&with(63, b"\n"), &with(63, b"")), (0, 63));
        assert_eq!(count_changes(&with(64, b"\n"), &with(64, b"")), (64, 0));
        assert_eq!(count_changes(&with(63, b"\r\n"), &with(63, b"\n")), (64, 0));
        assert_eq!(count_changes(&with(64, b"\r\n"), &with(64, b"\n")), (65, 0));
    }

    #[test]
    fn nul_bytes_at_the_start_of_a_piece() {
        assert_eq!(count_changes(b"\0\0abc\n", b"abc\n"), (4, 0));
        assert_eq!(count_changes(b"abc\n", b"\0\0abc\n"), (4, 2));
        assert_eq!(count_changes(b"a\0bc\n", b"abc\n"), (0, 4));
        assert_eq!(count_changes(&[0; 64], &[0; 10]), (10, 0));
    }
}
