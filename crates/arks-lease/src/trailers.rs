//! Pure, deterministic clone-free trailer parser and formatter.
//!
//! Extracts canonical change-identity and stack-relation trailers directly from
//! commit messages or pull request descriptions without cloning any repository
//! and with zero filesystem, network, process, or wall-clock dependencies.
//!
//! Recognizes case-insensitive ASCII trailer keys (`Key: <value>`):
//! - `Arks-Change-Id: <id>`
//! - `Change-Id: <id>`
//! - `Arks-Stack: <id>`
//! - `Arks-Stack-Parent: <id>`
//! - `Arks-Stack-Position: <k>/<n>`
//!
//! Enforces CommonMark fenced code-block immunity (backticks and tildes),
//! HTML comment immunity (`<!-- ... -->`), blockquote immunity (`>`), and
//! 4-space / tab indented code-line immunity so documentation snippets and
//! quoted replies never trigger false positives.

use serde::{Deserialize, Serialize};

/// Parsed clone-free identity and stack metadata extracted from commit or PR prose.
#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct CloneFreeTrailers {
    pub arks_change_id: Option<String>,
    pub change_id: Option<String>,
    /// Preferred stable change identifier (`arks_change_id` if present, else `change_id`).
    pub effective_change_id: Option<String>,
    pub arks_stack: Option<String>,
    pub arks_stack_parent: Option<String>,
    pub arks_stack_position: Option<(u32, u32)>,
    /// All valid change identifiers observed outside ignored blocks, deduplicated in first-seen order.
    pub all_change_ids: Vec<String>,
}

/// Validate a canonical stable change identifier.
///
/// Accepts strictly one of:
/// - `chg-[0-9a-f]{8,16}` (exact lowercase hex after `chg-`)
/// - `arks-chg-[A-Za-z0-9_-]{4,64}`
/// - `I[0-9a-f]{8,64}` (exact lowercase hex after `I`)
/// - 26-character Crockford Base32 (`[0-9A-HJKMNP-TV-Za-hjkmnp-tv-z]{26}`)
///
/// Rejects empty strings, whitespace, control characters, disallowed punctuation,
/// and out-of-range lengths.
pub fn is_valid_stable_change_id(id: &str) -> bool {
    if id.is_empty() {
        return false;
    }
    if let Some(hex) = id.strip_prefix("chg-") {
        let len = hex.len();
        return (8..=16).contains(&len)
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    }
    if let Some(suffix) = id.strip_prefix("arks-chg-") {
        let len = suffix.len();
        return (4..=64).contains(&len)
            && suffix
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-');
    }
    if let Some(hex) = id.strip_prefix('I') {
        let len = hex.len();
        return (8..=64).contains(&len)
            && hex
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    }
    id.len() == 26 && id.bytes().all(is_crockford_base32_byte)
}

/// Validate a canonical stack identifier.
///
/// Matches `[A-Za-z0-9][A-Za-z0-9._/-]{1,63}` with no `..`, no leading or
/// trailing `/`, no `//`, and no whitespace or control characters.
pub fn is_valid_stack_id(id: &str) -> bool {
    let bytes = id.as_bytes();
    if !(2..=64).contains(&bytes.len()) {
        return false;
    }
    if !bytes[0].is_ascii_alphanumeric() {
        return false;
    }
    if !bytes[1..]
        .iter()
        .all(|&b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'_' | b'/' | b'-'))
    {
        return false;
    }
    if id.ends_with('/') || id.contains("..") || id.contains("//") {
        return false;
    }
    true
}

/// Visit every line in `text` outside ignored Markdown/HTML blocks (CommonMark
/// fenced code blocks with 0-3 leading spaces, 4-space/tab indented code blocks,
/// blockquote lines `>`, and single- or multi-line HTML comments `<!-- ... -->`),
/// passing each unmasked line with trailing `\r` and 0-3 leading ASCII spaces stripped.
pub fn visit_unmasked_trailer_lines<'a>(text: &'a str, mut on_line: impl FnMut(&'a str)) {
    let mut fence: Option<(u8, usize)> = None;
    let mut in_html_comment = false;

    for raw_line in text.lines() {
        let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);

        if let Some((fence_ch, fence_len)) = fence {
            if is_closing_fence(line, fence_ch, fence_len) {
                fence = None;
            }
            continue;
        }

        if in_html_comment {
            scan_html_comments(line, &mut in_html_comment);
            continue;
        }

        if leading_indent_columns(line) >= 4 {
            continue;
        }

        if let Some(opened) = parse_opening_fence(line) {
            fence = Some(opened);
            continue;
        }

        let after_indent = line.trim_start_matches(' ');
        if after_indent.starts_with('>') {
            continue;
        }

        if scan_html_comments(line, &mut in_html_comment) {
            continue;
        }

        on_line(after_indent);
    }
}

/// Parse clone-free change and stack trailers from commit message or PR body text.
///
/// For scalar fields, the last valid trailer outside ignored Markdown/HTML blocks wins.
/// `all_change_ids` preserves every distinct valid change ID in first-seen order.
pub fn parse_clone_free_trailers(text: &str) -> CloneFreeTrailers {
    let mut out = CloneFreeTrailers::default();
    visit_unmasked_trailer_lines(text, |after_indent| {
        parse_trailer_line(after_indent, &mut out);
    });
    out.effective_change_id = out.arks_change_id.clone().or_else(|| out.change_id.clone());
    out
}

/// Validate and format canonical clone-free trailer lines.
///
/// Fails closed with `Err(String)` if any provided identifier violates its format contract.
pub fn format_clone_free_trailers(
    change_id: Option<&str>,
    stack_id: Option<&str>,
    stack_parent: Option<&str>,
) -> Result<String, String> {
    let mut lines = Vec::new();

    if let Some(cid) = change_id {
        if !is_valid_stable_change_id(cid) {
            return Err(format!("invalid stable change identifier: {cid:?}"));
        }
        lines.push(format!("Arks-Change-Id: {cid}"));
    }

    if let Some(sid) = stack_id {
        if !is_valid_stack_id(sid) {
            return Err(format!("invalid stack identifier: {sid:?}"));
        }
        lines.push(format!("Arks-Stack: {sid}"));
    }

    if let Some(parent) = stack_parent {
        if !is_valid_stack_parent_id(parent) {
            return Err(format!("invalid stack parent identifier: {parent:?}"));
        }
        lines.push(format!("Arks-Stack-Parent: {parent}"));
    }

    Ok(lines.join("\n"))
}

fn is_crockford_base32_byte(b: u8) -> bool {
    matches!(
        b,
        b'0'..=b'9'
            | b'A'..=b'H'
            | b'J'..=b'K'
            | b'M'..=b'N'
            | b'P'..=b'T'
            | b'V'..=b'Z'
            | b'a'..=b'h'
            | b'j'..=b'k'
            | b'm'..=b'n'
            | b'p'..=b't'
            | b'v'..=b'z'
    )
}

fn is_valid_stack_parent_id(id: &str) -> bool {
    is_valid_stable_change_id(id) || is_valid_stack_id(id)
}

fn leading_indent_columns(line: &str) -> usize {
    let mut cols = 0usize;
    for b in line.bytes() {
        match b {
            b' ' => cols = cols.saturating_add(1),
            b'\t' => {
                let rem = cols % 4;
                cols = cols.saturating_add(4 - rem);
            }
            _ => break,
        }
    }
    cols
}

fn parse_opening_fence(line: &str) -> Option<(u8, usize)> {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i] == b' ' {
        i += 1;
        if i > 3 {
            return None;
        }
    }
    if i >= bytes.len() {
        return None;
    }
    let ch = bytes[i];
    if ch != b'`' && ch != b'~' {
        return None;
    }
    let start = i;
    while i < bytes.len() && bytes[i] == ch {
        i += 1;
    }
    let len = i - start;
    if len < 3 {
        return None;
    }
    if ch == b'`' && bytes[i..].contains(&b'`') {
        return None;
    }
    Some((ch, len))
}

fn is_closing_fence(line: &str, fence_ch: u8, min_len: usize) -> bool {
    let bytes = line.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() && bytes[i] == b' ' {
        i += 1;
        if i > 3 {
            return false;
        }
    }
    let start = i;
    while i < bytes.len() && bytes[i] == fence_ch {
        i += 1;
    }
    let len = i - start;
    if len < min_len {
        return false;
    }
    bytes[i..].iter().all(|&b| b == b' ' || b == b'\t')
}

/// Update multi-line HTML comment tracking across `line`, ignoring literal `<!--`
/// sequences inside inline backtick code spans. Returns `true` if the line started
/// inside an HTML comment or encountered an HTML comment opening outside inline code.
fn scan_html_comments(line: &str, in_comment: &mut bool) -> bool {
    let mut affected = *in_comment;
    let bytes = line.as_bytes();
    let mut i = 0usize;

    while i < bytes.len() {
        if *in_comment {
            if let Some(rel_end) = line[i..].find("-->") {
                *in_comment = false;
                i += rel_end + 3;
            } else {
                return true;
            }
        } else if bytes[i] == b'`' {
            let tick_start = i;
            while i < bytes.len() && bytes[i] == b'`' {
                i += 1;
            }
            let tick_len = i - tick_start;
            if let Some(close_end) = find_closing_backtick_run(bytes, i, tick_len) {
                i = close_end;
            }
        } else if line[i..].starts_with("<!--") {
            affected = true;
            i += 4;
            if line[i..].starts_with('>') {
                i += 1;
            } else if line[i..].starts_with("->") {
                i += 2;
            } else {
                *in_comment = true;
            }
        } else {
            let ch_len = line[i..].chars().next().map_or(1, char::len_utf8);
            i += ch_len;
        }
    }
    affected
}

fn find_closing_backtick_run(bytes: &[u8], start: usize, tick_len: usize) -> Option<usize> {
    let mut j = start;
    while j < bytes.len() {
        if bytes[j] == b'`' {
            let run_start = j;
            while j < bytes.len() && bytes[j] == b'`' {
                j += 1;
            }
            if j - run_start == tick_len {
                return Some(j);
            }
        } else {
            j += 1;
        }
    }
    None
}

fn parse_trailer_line(after_indent: &str, out: &mut CloneFreeTrailers) {
    let trimmed = after_indent.trim_end_matches([' ', '\t']);
    if trimmed.is_empty() || trimmed.contains('`') {
        return;
    }
    let Some((raw_key, raw_val)) = trimmed.split_once(':') else {
        return;
    };
    let val = raw_val.trim_matches([' ', '\t']);
    if val.is_empty() {
        return;
    }

    if raw_key.eq_ignore_ascii_case("arks-change-id") {
        if is_valid_stable_change_id(val) {
            out.arks_change_id = Some(val.to_string());
            push_unique_change_id(&mut out.all_change_ids, val);
        }
    } else if raw_key.eq_ignore_ascii_case("change-id") {
        if is_valid_stable_change_id(val) {
            out.change_id = Some(val.to_string());
            push_unique_change_id(&mut out.all_change_ids, val);
        }
    } else if raw_key.eq_ignore_ascii_case("arks-stack") {
        if is_valid_stack_id(val) {
            out.arks_stack = Some(val.to_string());
        }
    } else if raw_key.eq_ignore_ascii_case("arks-stack-parent") {
        if is_valid_stack_parent_id(val) {
            out.arks_stack_parent = Some(val.to_string());
        }
    } else if raw_key.eq_ignore_ascii_case("arks-stack-position")
        && let Some(pos) = parse_stack_position(val)
    {
        out.arks_stack_position = Some(pos);
    }
}

fn push_unique_change_id(ids: &mut Vec<String>, candidate: &str) {
    if !ids.iter().any(|existing| existing == candidate) {
        ids.push(candidate.to_string());
    }
}

fn parse_stack_position(val: &str) -> Option<(u32, u32)> {
    let (k_str, n_str) = val.split_once('/')?;
    if k_str.is_empty() || n_str.is_empty() {
        return None;
    }
    if !k_str.bytes().all(|b| b.is_ascii_digit()) || !n_str.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let k: u32 = k_str.parse().ok()?;
    let n: u32 = n_str.parse().ok()?;
    if k == 0 || n == 0 || k > n {
        return None;
    }
    Some((k, n))
}
