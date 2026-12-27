//! Search for a pattern without special characters, without a regular expression.

use super::{Expr, Opts, Syntax};

/// Zero-dependency Boyer-Moore-Horspool byte searcher for literal needles.
pub(super) struct BmhSearcher<'a> {
    pub(super) needle: &'a [u8],
    skip: [usize; 256],
}

impl<'a> BmhSearcher<'a> {
    pub(super) fn new(needle: &'a [u8]) -> Self {
        let n = needle.len();
        let mut skip = [n.max(1); 256];
        if n > 1 {
            let last = n - 1;
            for (i, &b) in needle[..last].iter().enumerate() {
                skip[b as usize] = last - i;
            }
        }
        Self { needle, skip }
    }

    #[inline]
    pub(super) fn find(&self, haystack: &[u8]) -> Option<usize> {
        let n = self.needle.len();
        if n == 0 {
            return Some(0);
        }
        if haystack.len() < n {
            return None;
        }
        if n == 1 {
            let b0 = self.needle[0];
            return haystack.iter().position(|&b| b == b0);
        }
        let last = n - 1;
        let last_b = self.needle[last];
        let limit = haystack.len() - n;
        let mut i = 0usize;
        while i <= limit {
            let c = haystack[i + last];
            if c == last_b && &haystack[i..i + n] == self.needle {
                return Some(i);
            }
            i += self.skip[c as usize];
        }
        None
    }

    #[inline]
    pub(super) fn contains(&self, haystack: &[u8]) -> bool {
        self.find(haystack).is_some()
    }
}

/// Whole-buffer byte prefilter for single positive literal patterns.
///
/// When present, any file whose raw bytes do not contain the literal needle
/// cannot possibly match any line, letting workers skip line splitting and
/// `Bre` matching in sub-microsecond time without relaxing any grep flag.
pub(super) enum LiteralPrefilter<'a> {
    Exact(Box<BmhSearcher<'a>>),
    AsciiIcase(Vec<u8>),
}

impl<'a> LiteralPrefilter<'a> {
    pub(super) fn from_query(o: &Opts, expr: &Expr, patterns: &'a [String]) -> Option<Self> {
        if !matches!(expr, Expr::Pat(0)) || o.invert || o.files_without {
            return None;
        }
        let pat = patterns.first()?.as_str();
        if pat.is_empty() || pat.contains('\n') {
            return None;
        }
        let is_literal = match o.syntax {
            Syntax::Fixed => true,
            Syntax::Basic => !pat
                .bytes()
                .any(|b| matches!(b, b'.' | b'[' | b']' | b'\\' | b'*' | b'^' | b'$')),
            Syntax::Extended | Syntax::Perl => !pat.bytes().any(|b| {
                matches!(
                    b,
                    b'.' | b'['
                        | b']'
                        | b'\\'
                        | b'*'
                        | b'^'
                        | b'$'
                        | b'+'
                        | b'?'
                        | b'('
                        | b')'
                        | b'|'
                        | b'{'
                        | b'}'
                )
            }),
        };
        if !is_literal {
            return None;
        }
        if !o.icase {
            Some(Self::Exact(Box::new(BmhSearcher::new(pat.as_bytes()))))
        } else if pat.is_ascii() {
            Some(Self::AsciiIcase(
                pat.as_bytes().iter().map(u8::to_ascii_lowercase).collect(),
            ))
        } else {
            None
        }
    }

    #[inline]
    pub(super) fn may_match(&self, bytes: &[u8]) -> bool {
        match self {
            Self::Exact(bmh) => bmh.contains(bytes),
            Self::AsciiIcase(lower) => contains_ascii_icase(bytes, lower),
        }
    }

    #[inline]
    pub(super) fn exact_bmh(&self) -> Option<&BmhSearcher<'a>> {
        match self {
            Self::Exact(bmh) => Some(bmh.as_ref()),
            Self::AsciiIcase(_) => None,
        }
    }
}

#[inline]
fn contains_ascii_icase(haystack: &[u8], needle_lower: &[u8]) -> bool {
    let n = needle_lower.len();
    if n == 0 {
        return true;
    }
    if haystack.len() < n {
        return false;
    }
    let first = needle_lower[0];
    let last_idx = n - 1;
    let last = needle_lower[last_idx];
    let end = haystack.len() - last_idx;
    let mut pos = 0;
    while let Some(rel) = haystack[pos..end]
        .iter()
        .position(|b| b.to_ascii_lowercase() == first)
    {
        let i = pos + rel;
        if haystack[i + last_idx].to_ascii_lowercase() == last
            && haystack[i..i + n].eq_ignore_ascii_case(needle_lower)
        {
            return true;
        }
        pos = i + 1;
    }
    false
}
