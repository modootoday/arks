//! The lines of a file, without a copy of each.

use arks_object::RawObject;
use std::sync::Arc;

#[derive(Clone)]
enum RawBuf {
    Object(Arc<RawObject>),
    Bytes(Arc<[u8]>),
}

impl RawBuf {
    #[inline]
    fn as_bytes(&self) -> &[u8] {
        match self {
            Self::Object(obj) => &obj.payload,
            Self::Bytes(bytes) => bytes,
        }
    }
}

/// Contiguous blob bytes plus line-end offsets (1 allocation per touched blob
/// instead of one `Vec<u8>` per line).
#[derive(Clone)]
pub(super) struct LineBuf {
    raw: RawBuf,
    /// End byte offset of each line (`[prev_end..ends[i]]`, matching `xdiff::split_lines`).
    ends: Arc<Vec<usize>>,
}

fn compute_line_ends(bytes: &[u8]) -> Vec<usize> {
    if bytes.is_empty() {
        return Vec::new();
    }
    let mut ends = Vec::with_capacity(bytes.len() / 32 + 4);
    for (i, &b) in bytes.iter().enumerate() {
        if b == b'\n' {
            ends.push(i + 1);
        }
    }
    if bytes.last().copied() != Some(b'\n') {
        ends.push(bytes.len());
    }
    ends
}

impl LineBuf {
    pub(super) fn from_object(obj: Arc<RawObject>) -> Self {
        let ends = Arc::new(compute_line_ends(&obj.payload));
        Self {
            raw: RawBuf::Object(obj),
            ends,
        }
    }

    pub(super) fn from_bytes(bytes: Vec<u8>) -> Self {
        let ends = Arc::new(compute_line_ends(&bytes));
        Self {
            raw: RawBuf::Bytes(Arc::from(bytes)),
            ends,
        }
    }

    #[inline]
    pub(super) fn len(&self) -> usize {
        self.ends.len()
    }

    #[inline]
    pub(super) fn line(&self, idx: usize) -> &[u8] {
        let start = if idx == 0 { 0 } else { self.ends[idx - 1] };
        &self.raw.as_bytes()[start..self.ends[idx]]
    }

    pub(super) fn slices(&self) -> Vec<&[u8]> {
        let bytes = self.raw.as_bytes();
        let mut out = Vec::with_capacity(self.ends.len());
        let mut start = 0;
        for &end in self.ends.iter() {
            out.push(&bytes[start..end]);
            start = end;
        }
        out
    }

    pub(super) fn slices_range(&self, start_line: usize, count: usize) -> Vec<&[u8]> {
        let bytes = self.raw.as_bytes();
        let mut out = Vec::with_capacity(count);
        let mut start = if start_line == 0 {
            0
        } else {
            self.ends[start_line - 1]
        };
        for &end in &self.ends[start_line..start_line + count] {
            out.push(&bytes[start..end]);
            start = end;
        }
        out
    }

    pub(super) fn alnum_score_range(&self, start_line: usize, count: usize) -> usize {
        if count == 0 {
            return 1;
        }
        let byte_start = if start_line == 0 {
            0
        } else {
            self.ends[start_line - 1]
        };
        let byte_end = self.ends[start_line + count - 1];
        1 + self.raw.as_bytes()[byte_start..byte_end]
            .iter()
            .filter(|c| c.is_ascii_alphanumeric())
            .count()
    }
}

pub(super) fn alnum_score(lines: &[&[u8]]) -> usize {
    1 + lines
        .iter()
        .map(|l| l.iter().filter(|c| c.is_ascii_alphanumeric()).count())
        .sum::<usize>()
}
