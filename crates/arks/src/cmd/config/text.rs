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

/// `text` with each range replaced; a range within one before it is part of that one.
fn splice(text: &str, mut edits: Vec<(usize, usize, String)>) -> String {
    edits.sort_unstable();
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    for (start, end, new) in edits {
        if start >= at {
            out.push_str(&text[at..start]);
            out.push_str(&new);
        }
        at = at.max(end);
    }
    out.push_str(&text[at..]);
    out
}

/// The change that puts `new` in the place of entry `i`. A header on the line of the entry stays
/// there, with a line of its own.
fn in_place_of(sp: &[Span], i: usize, new: &str) -> Option<(usize, usize, String)> {
    let Span::Entry { start, end, .. } = sp[i] else {
        return None;
    };
    let shared = i.checked_sub(1).and_then(|before| match sp[before] {
        Span::Header {
            start: line, end, ..
        } if line == start => Some(end),
        _ => None,
    });
    Some(match shared {
        Some(header_end) => (header_end, end, format!("\n{new}")),
        None => (start, end, new.to_string()),
    })
}

/// The range that goes with the section of header `h` when the entries `remove` go: all of it,
/// with the empty lines before it. `None` if an entry stays, or a comment stands before the
/// header or in the section on a line that is no entry's.
fn emptied_section(text: &str, sp: &[Span], h: usize, remove: &[usize]) -> Option<(usize, usize)> {
    let Span::Header { start, end, .. } = sp[h] else {
        return None;
    };
    let empty = |from: usize, to: usize| text[from..to].trim().is_empty();
    let (before, from) = match h.checked_sub(1).map(|i| &sp[i]) {
        Some(Span::Entry { end, .. }) => (*end, *end),
        Some(Span::Header { end, line_end, .. }) => (*end, *line_end),
        None => (0, 0),
    };
    let mut at = end;
    let mut entries = 0;
    let mut next = text.len();
    for (i, span) in sp.iter().enumerate().skip(h + 1) {
        match span {
            Span::Header { start, .. } => {
                next = *start;
                break;
            }
            Span::Entry { start, end, .. } => {
                if !remove.contains(&i) || (*start > at && !empty(at, *start)) {
                    return None;
                }
                at = *end;
                entries += 1;
            }
        }
    }
    if entries == 0 || !empty(before, start) || !empty(at, next) {
        return None;
    }
    let blanks = text[next..].len() - text[next..].trim_start().len();
    Some((from, next + blanks))
}

/// `text` without the entries `remove`, and without the sections that these leave empty.
pub(super) fn remove_ranges(text: &str, sp: &[Span], remove: &[usize]) -> String {
    let entries = remove.iter().filter_map(|i| in_place_of(sp, *i, ""));
    let sections = (0..sp.len())
        .filter_map(|h| emptied_section(text, sp, h, remove))
        .map(|(from, to)| (from, to, String::new()));
    splice(text, entries.chain(sections).collect())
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

/// `text` with `value` in the place of the last value of `k` that `filter` takes, and without
/// the others. The section of these stays.
pub(crate) fn replace_all(text: &str, k: &Key, value: &str, filter: Option<&ValueMatch>) -> String {
    let sp = spans(text);
    let selected = chosen(&sp, k, filter);
    let Some((last, others)) = selected.split_last() else {
        return insert_entry(text, &sp, k, value);
    };
    let others = others.iter().filter_map(|i| in_place_of(&sp, *i, ""));
    let last = in_place_of(&sp, *last, &new_entry_line(k, value));
    splice(text, others.chain(last).collect())
}

/// `text` without the values of `k` that `filter` takes, and how many these were.
pub(crate) fn unset(text: &str, k: &Key, filter: Option<&ValueMatch>) -> (String, usize) {
    let sp = spans(text);
    let selected = chosen(&sp, k, filter);
    (remove_ranges(text, &sp, &selected), selected.len())
}

fn section_and_sub(name: &str) -> (&str, Option<&str>) {
    match name.split_once('.') {
        Some((section, sub)) => (section, Some(sub)),
        None => (name, None),
    }
}

/// The header line of the section `name`, as `branch.main`.
fn header_of(name: &str) -> String {
    let (section, sub) = section_and_sub(name);
    header_text(section, sub)
}

/// Whether `span` is a header of the section `name`. Measured: the case of the letters counts
/// here, also in the form `[section.sub]`.
fn is_header_of(text: &str, span: &Span, name: &str) -> bool {
    match span {
        Span::Header {
            start,
            end,
            legacy: true,
            ..
        } => {
            let header = text[*start..*end].trim_start();
            header[1..header.len() - 1] == *name
        }
        Span::Header { section, sub, .. } => {
            (section.as_str(), sub.as_deref()) == section_and_sub(name)
        }
        Span::Entry { .. } => false,
    }
}

/// Where the first header of `spans` begins, or the end of `text`.
fn next_header(text: &str, spans: &[Span]) -> usize {
    let start = |span: &Span| match span {
        Span::Header { start, .. } => Some(*start),
        Span::Entry { .. } => None,
    };
    spans.iter().find_map(start).unwrap_or(text.len())
}

/// `text` with a copy of each section `old` behind it, with the name `new`. Measured: the copy
/// has the lines below the header, not what stands beside it. `None` if there is no such section.
pub(crate) fn copy_section(text: &str, old: &str, new: &str) -> Option<String> {
    let sp = spans(text);
    let mut out = String::new();
    let mut at = 0;
    for (i, span) in sp.iter().enumerate() {
        if let Span::Header { line_end, .. } = span
            && is_header_of(text, span, old)
        {
            let next = next_header(text, &sp[i + 1..]);
            out.push_str(&text[at..next]);
            out.push_str(&header_of(new));
            out.push_str(&text[*line_end..next]);
            at = next;
        }
    }
    out.push_str(&text[at..]);
    (at > 0).then_some(out)
}

/// `text` with the name `new` for the section `old`, or without the section. `None` if there is
/// no such section.
pub(crate) fn edit_section(text: &str, old: &str, new: Option<&str>) -> Option<String> {
    let sp = spans(text);
    let new_hdr = new.map(header_of);
    let mut out = String::new();
    let mut at = 0;
    let mut found = false;
    for (i, s) in sp.iter().enumerate() {
        if !is_header_of(text, s, old) {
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
                out.push_str(h);
                // Measured: what follows the header gets a line of its own.
                let rest = text[end..hle].trim_start();
                if !rest.is_empty() {
                    out.push('\t');
                    out.push_str(rest);
                }
                at = hle;
            }
            None => {
                // Drop the section through the next header.
                at = next_header(text, &sp[i + 1..]);
            }
        }
    }
    out.push_str(&text[at..]);
    found.then_some(out)
}
