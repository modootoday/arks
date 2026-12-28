//! The text of a configuration file: where its sections and entries are, and what it is after
//! a change. All that the change does not name stays as it is.

use super::types::{Key, ValueMatch};

/// One parsed span of a config file (byte ranges into the text).
#[derive(Debug, Clone)]
pub(super) enum Span {
    Header {
        start: usize,
        /// End of the header token (an entry may follow on the same line).
        end: usize,
        line_end: usize,
        section: String,
        sub: Option<String>,
        /// Legacy `[section.sub]` form (subsection compared case-insensitively).
        legacy: bool,
    },
    Entry {
        start: usize,
        end: usize,
        canon: String,
        value: Option<String>,
        /// Index of the owning header span.
        header: Option<usize>,
    },
}

fn line_end(text: &str, from: usize) -> usize {
    text[from..]
        .find('\n')
        .map(|i| from + i + 1)
        .unwrap_or(text.len())
}

/// Parse `text` into spans (validated by `arks_config::parse_config_text` first).
pub(super) fn spans(text: &str) -> Vec<Span> {
    let mut out = Vec::new();
    let mut header: Option<usize> = None;
    let mut cur_canon_prefix = String::new();
    let mut pos = 0;
    while pos < text.len() {
        let le = line_end(text, pos);
        let line = &text[pos..le];
        let trimmed_off = line.len() - line.trim_start().len();
        let mut rest_start = pos + trimmed_off;
        let rest = &text[rest_start..le];
        if rest.trim().is_empty() || rest.starts_with('#') || rest.starts_with(';') {
            pos = le;
            continue;
        }
        if rest.starts_with('[') {
            if let Some((section, sub, legacy, consumed)) = parse_header(rest) {
                out.push(Span::Header {
                    start: pos,
                    end: rest_start + consumed,
                    line_end: le,
                    section: section.clone(),
                    sub: sub.clone(),
                    legacy,
                });
                header = Some(out.len() - 1);
                cur_canon_prefix = match &sub {
                    Some(s) => format!("{}.{s}", section.to_ascii_lowercase()),
                    None => section.to_ascii_lowercase(),
                };
                rest_start += consumed;
                let after = text[rest_start..le].trim_start();
                if after.is_empty() || after.starts_with('#') || after.starts_with(';') {
                    pos = le;
                    continue;
                }
                rest_start = le - text[rest_start..le].trim_start().len();
            } else {
                pos = le;
                continue;
            }
        }
        // Entry: name [= value], value may continue over lines ending in `\`.
        let body = &text[rest_start..le];
        let name_end = body
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(body.len());
        let name = &body[..name_end];
        let mut end = le;
        let after = body[name_end..].trim_start();
        let value = if let Some(v) = after.strip_prefix('=') {
            let mut logical = v.trim_end_matches(['\n', '\r']).to_string();
            while ends_with_backslash(&logical) && end < text.len() {
                logical.pop();
                let ne = line_end(text, end);
                logical.push_str(text[end..ne].trim_end_matches(['\n', '\r']));
                end = ne;
            }
            Some(decode_value(&logical))
        } else {
            None
        };
        out.push(Span::Entry {
            start: pos,
            end,
            canon: format!("{cur_canon_prefix}.{}", name.to_ascii_lowercase()),
            value,
            header,
        });
        pos = end;
    }
    out
}

fn ends_with_backslash(s: &str) -> bool {
    s.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
}

/// Parse `[section]`, `[section "sub"]` or `[section.sub]`.
/// Returns (section, sub, legacy, bytes consumed).
fn parse_header(s: &str) -> Option<(String, Option<String>, bool, usize)> {
    let body = &s[1..];
    let name_end = body.find(|c: char| !(c.is_ascii_alphanumeric() || c == '-' || c == '.'))?;
    let name = &body[..name_end];
    let rest = &body[name_end..];
    if rest.starts_with(']') {
        if let Some((sec, sub)) = name.split_once('.') {
            return Some((
                sec.to_string(),
                Some(sub.to_ascii_lowercase()),
                true,
                1 + name_end + 1,
            ));
        }
        return Some((name.to_string(), None, false, 1 + name_end + 1));
    }
    let ws = rest.len() - rest.trim_start().len();
    let q = rest.trim_start().strip_prefix('"')?;
    let mut sub = String::new();
    let mut chars = q.char_indices();
    while let Some((i, c)) = chars.next() {
        match c {
            '\\' => {
                if let Some((_, n)) = chars.next() {
                    sub.push(n);
                }
            }
            '"' => {
                if q[i + 1..].starts_with(']') {
                    let consumed = 1 + name_end + ws + 1 + i + 2;
                    return Some((name.to_string(), Some(sub), false, consumed));
                }
                return None;
            }
            c => sub.push(c),
        }
    }
    None
}

fn decode_value(src: &str) -> String {
    let mut out = String::new();
    let mut in_quote = false;
    let mut pending = String::new();
    let mut started = false;
    let mut chars = src.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push_str(&pending);
                pending.clear();
                in_quote = !in_quote;
                started = true;
            }
            '\\' => {
                out.push_str(&pending);
                pending.clear();
                started = true;
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('b') => {
                        out.pop();
                    }
                    Some(o) => out.push(o),
                    None => {}
                }
            }
            '#' | ';' if !in_quote => break,
            c if c.is_whitespace() && !in_quote => {
                if started {
                    pending.push(c);
                }
            }
            c => {
                out.push_str(&pending);
                pending.clear();
                out.push(c);
                started = true;
            }
        }
    }
    out
}

/// Encode a value for writing (`write_pair`).
pub(super) fn encode_value(v: &str) -> String {
    let quote = v.starts_with(|c: char| c.is_ascii_whitespace())
        || v.ends_with(|c: char| c.is_ascii_whitespace())
        || v.contains(';')
        || v.contains('#');
    let mut s = String::new();
    if quote {
        s.push('"');
    }
    for c in v.chars() {
        match c {
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            c => s.push(c),
        }
    }
    if quote {
        s.push('"');
    }
    s
}

fn header_text(section: &str, sub: Option<&str>) -> String {
    match sub {
        Some(s) => {
            let esc = s.replace('\\', "\\\\").replace('"', "\\\"");
            format!("[{section} \"{esc}\"]\n")
        }
        None => format!("[{section}]\n"),
    }
}

fn header_matches(sp: &Span, k: &Key) -> bool {
    let Span::Header {
        section,
        sub,
        legacy,
        ..
    } = sp
    else {
        return false;
    };
    if !section.eq_ignore_ascii_case(&k.section) {
        return false;
    }
    match (sub, &k.sub) {
        (None, None) => true,
        (Some(a), Some(b)) => {
            if *legacy {
                a.eq_ignore_ascii_case(b)
            } else {
                a == b
            }
        }
        _ => false,
    }
}

/// Remove byte ranges and drop section headers left with no content.
pub(super) fn remove_ranges(text: &str, sp: &[Span], remove: &[usize]) -> String {
    let mut drop: Vec<(usize, usize)> = Vec::new();
    for &i in remove {
        if let Span::Entry { start, end, .. } = sp[i] {
            drop.push((start, end));
        }
    }
    // Headers whose section body consisted only of removed entries.
    for (hi, h) in sp.iter().enumerate() {
        let Span::Header {
            start,
            end,
            line_end: hle,
            ..
        } = *h
        else {
            continue;
        };
        if hle != end && !text[end..hle].trim().is_empty() {
            // An entry shares the header line; keep unless that entry is removed.
            let same_line_removed = remove.iter().any(|&i| {
                matches!(sp[i], Span::Entry { start: s, header: Some(h2), .. } if h2 == hi && s == start)
            });
            if !same_line_removed {
                continue;
            }
        }
        let next_header = sp[hi + 1..]
            .iter()
            .find_map(|s| match s {
                Span::Header { start, .. } => Some(*start),
                _ => None,
            })
            .unwrap_or(text.len());
        let owned: Vec<usize> = sp
            .iter()
            .enumerate()
            .filter(|(_, s)| matches!(s, Span::Entry { header: Some(h2), .. } if *h2 == hi))
            .map(|(i, _)| i)
            .collect();
        if owned.is_empty() || !owned.iter().all(|i| remove.contains(i)) {
            continue;
        }
        // Everything between the header line and the next header must be removed entries.
        let mut cursor = hle;
        let mut clean = true;
        for &i in &owned {
            if let Span::Entry {
                start: s, end: e, ..
            } = sp[i]
            {
                if s > cursor {
                    clean = false;
                    break;
                }
                cursor = cursor.max(e);
            }
        }
        if clean && cursor == next_header {
            drop.push((start, hle));
        }
    }
    drop.sort_unstable();
    let mut out = String::new();
    let mut at = 0;
    for (s, e) in drop {
        if s < at {
            at = at.max(e);
            continue;
        }
        out.push_str(&text[at..s]);
        at = e;
    }
    out.push_str(&text[at..]);
    out
}

fn new_entry_line(k: &Key, value: &str) -> String {
    format!("\t{} = {}\n", k.name, encode_value(value))
}

/// Text with a new `k = value` entry added at git's insertion point.
fn insert_entry(text: &str, sp: &[Span], k: &Key, value: &str) -> String {
    let line = new_entry_line(k, value);
    // Last matching section; insert after its last entry (or its header).
    let mut at: Option<usize> = None;
    for (i, s) in sp.iter().enumerate() {
        if header_matches(s, k) {
            let Span::Header { line_end: hle, .. } = s else {
                continue;
            };
            let mut pos = *hle;
            for e in &sp[i + 1..] {
                match e {
                    Span::Entry { end, .. } => pos = *end,
                    Span::Header { .. } => break,
                }
            }
            at = Some(pos);
        }
    }
    let mut out = String::with_capacity(text.len() + line.len() + 32);
    match at {
        Some(pos) => {
            out.push_str(&text[..pos]);
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&line);
            out.push_str(&text[pos..]);
        }
        None => {
            out.push_str(text);
            if !out.is_empty() && !out.ends_with('\n') {
                out.push('\n');
            }
            out.push_str(&header_text(&k.section, k.sub.as_deref()));
            out.push_str(&line);
        }
    }
    out
}

/// Several values are there where one is to be changed.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct ManyValues;

/// The entries of `k` that `filter` takes, all of them without one.
fn chosen(sp: &[Span], k: &Key, filter: Option<&ValueMatch>) -> Vec<usize> {
    let takes = |span: &Span| match span {
        Span::Entry { canon, value, .. } => {
            *canon == k.canon && filter.is_none_or(|takes| takes(value.as_deref()))
        }
        Span::Header { .. } => false,
    };
    (0..sp.len()).filter(|i| takes(&sp[*i])).collect()
}

/// `text` with one more value of `k`.
pub(crate) fn add(text: &str, k: &Key, value: &str) -> String {
    insert_entry(text, &spans(text), k, value)
}

/// `text` with `value` in the place of the one value of `k` that `filter` takes. Without such a
/// value it is a new one.
pub(crate) fn set(
    text: &str,
    k: &Key,
    value: &str,
    filter: Option<&ValueMatch>,
) -> Result<String, ManyValues> {
    match chosen(&spans(text), k, filter).len() {
        0 | 1 => Ok(replace_all(text, k, value, filter)),
        _ => Err(ManyValues),
    }
}

/// `text` with `value` in the place of the first value of `k` that `filter` takes, and without
/// the others.
pub(crate) fn replace_all(text: &str, k: &Key, value: &str, filter: Option<&ValueMatch>) -> String {
    let sp = spans(text);
    let selected = chosen(&sp, k, filter);
    let Some((&first, others)) = selected.split_first() else {
        return insert_entry(text, &sp, k, value);
    };
    let Span::Entry { start, end, .. } = sp[first] else {
        unreachable!()
    };
    // Keep a header that shares the entry's line.
    let shared = sp.iter().find_map(|s| match s {
        Span::Header {
            start: hs, end: he, ..
        } if *hs == start => Some(*he),
        _ => None,
    });
    let mut out = match shared {
        Some(he) => format!("{}\n", &text[..he]),
        None => text[..start].to_string(),
    };
    out.push_str(&new_entry_line(k, value));
    let base = out.len();
    out.push_str(&text[end..]);
    if others.is_empty() {
        return out;
    }
    let sp = spans(&out);
    let behind = |i: &usize| matches!(sp[*i], Span::Entry { start, .. } if start >= base);
    let others: Vec<usize> = chosen(&sp, k, filter).into_iter().filter(behind).collect();
    remove_ranges(&out, &sp, &others)
}

/// `text` without the values of `k` that `filter` takes, and how many these were.
pub(crate) fn unset(text: &str, k: &Key, filter: Option<&ValueMatch>) -> (String, usize) {
    let sp = spans(text);
    let selected = chosen(&sp, k, filter);
    (remove_ranges(text, &sp, &selected), selected.len())
}

/// `text` with the name `new` for the section `old`, or without the section. `None` if there is
/// no such section.
pub(crate) fn edit_section(text: &str, old: &str, new: Option<&str>) -> Option<String> {
    let split = |name: &str| match name.split_once('.') {
        Some((section, sub)) => (section.to_string(), Some(sub.to_string())),
        None => (name.to_string(), None),
    };
    let sp = spans(text);
    let (osec, osub) = split(old);
    let matches = |s: &Span| -> bool {
        let Span::Header {
            section,
            sub,
            legacy,
            ..
        } = s
        else {
            return false;
        };
        section.eq_ignore_ascii_case(&osec)
            && match (sub, &osub) {
                (None, None) => true,
                (Some(a), Some(b)) => {
                    if *legacy {
                        a.eq_ignore_ascii_case(b)
                    } else {
                        a == b
                    }
                }
                _ => false,
            }
    };
    let new_hdr = new.map(|new| {
        let (section, sub) = split(new);
        header_text(&section, sub.as_deref())
    });
    let mut out = String::new();
    let mut at = 0;
    let mut found = false;
    for (i, s) in sp.iter().enumerate() {
        if !matches(s) {
            continue;
        }
        let Span::Header {
            start,
            end,
            line_end: hle,
            ..
        } = *s
        else {
            continue;
        };
        found = true;
        out.push_str(&text[at..start]);
        match &new_hdr {
            Some(h) => {
                let rest = &text[end..hle];
                if rest.trim().is_empty() {
                    out.push_str(h);
                } else {
                    out.push_str(h.trim_end_matches('\n'));
                    out.push_str(rest);
                }
                at = hle;
            }
            None => {
                // Drop the section through the next header.
                let next = sp[i + 1..]
                    .iter()
                    .find_map(|s| match s {
                        Span::Header { start, .. } => Some(*start),
                        _ => None,
                    })
                    .unwrap_or(text.len());
                at = next;
            }
        }
    }
    out.push_str(&text[at..]);
    found.then_some(out)
}
