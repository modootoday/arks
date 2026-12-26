//! Span-preserving config file parsing, locking, and write/section mutations.

use super::loc::{Loc, common_dir, from_the_top, git_dir, io_reason, shown};
use super::types::{Key, parse_key, typed_in, value_matcher};
use super::{Ctx, usage};
use crate::cmd::mail::plain_io;
use crate::error::{CliError, CliResult};
use std::fs;
use std::io::Write;
use std::path::PathBuf;

// ---------------------------------------------------------------------------
// File editing.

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

struct Target {
    path: PathBuf,
    lock: PathBuf,
    /// Whether this process holds `lock` (taken before the file is read).
    held: std::cell::Cell<bool>,
}

fn write_target(loc: &Loc) -> CliResult<Target> {
    let path = match loc {
        Loc::File { path, .. } => path.clone(),
        Loc::Blob(_) => return Err(CliError::fatal("writing config blobs is not supported")),
        Loc::Merged => {
            let gd = git_dir()?.ok_or_else(|| CliError::fatal("not in a git directory"))?;
            common_dir(&gd).join("config")
        }
    };
    let mut l = path.clone().into_os_string();
    l.push(".lock");
    let lock = PathBuf::from(l);
    // WT-006 (M20 Cx-4): a held config.worktree.lock refuses worktree config writes.
    if let Loc::File { scope: "local", .. } = loc
        && let Some(gd) = git_dir()?
    {
        let wt_lock = gd.join("config.worktree.lock");
        if wt_lock.is_file() {
            return Err(CliError::Exit(
                255,
                format!(
                    "error: could not lock config file {}: File exists (WT-006 — config.worktree.lock held; concurrent worktree config edits refuse)",
                    shown(&gd.join("config.worktree"))
                ),
            ));
        }
    }
    Ok(Target {
        path,
        lock,
        held: std::cell::Cell::new(false),
    })
}

impl Drop for Target {
    fn drop(&mut self) {
        if self.held.get() {
            let _ = fs::remove_file(&self.lock);
        }
    }
}

/// Take `<file>.lock` before the file is read, so two writers cannot both
/// start from the same text and drop each other's key (#1015). Git locks the
/// file first as well (`git_config_set_multivar_in_file_gently`).
fn lock_target(t: &Target) -> CliResult<()> {
    if let Some(parent) = t.path.parent()
        && !parent.as_os_str().is_empty()
        && !parent.exists()
    {
        fs::create_dir_all(parent)?;
    }
    // Never replace a device or directory (for example GIT_CONFIG_GLOBAL=/dev/null).
    if t.path.exists() && !t.path.is_file() {
        return Err(CliError::Exit(
            255,
            format!(
                "error: could not lock config file {}: not a regular file",
                shown(&t.path)
            ),
        ));
    }
    match fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&t.lock)
    {
        Ok(_) => {
            t.held.set(true);
            Ok(())
        }
        Err(e) => {
            let why = if e.kind() == std::io::ErrorKind::AlreadyExists {
                "File exists"
            } else {
                io_reason(&e)
            };
            Err(CliError::Exit(
                255,
                format!(
                    "error: could not lock config file {}: {why}",
                    shown(&t.path)
                ),
            ))
        }
    }
}

fn commit_text(t: &Target, text: &str) -> CliResult<()> {
    if !t.held.get() {
        lock_target(t)?;
    }
    // On any failure the lock stays marked as held and `Drop` removes it.
    let mut f = fs::OpenOptions::new()
        .write(true)
        .truncate(true)
        .open(&t.lock)?;
    f.write_all(text.as_bytes())?;
    f.flush()?;
    drop(f);
    fs::rename(&t.lock, &t.path)?;
    t.held.set(false);
    Ok(())
}

/// `--rename-section` and `--remove-section`, which git handles in a way of its own.
fn is_for_a_section(action: &str) -> bool {
    matches!(action, "rename-section" | "remove-section")
}

/// Refuses a file that is there and cannot be read, before the lock is taken.
fn refuse_unreadable(t: &Target, action: &str) -> CliResult<()> {
    let why = match fs::read(&t.path) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => plain_io(&e),
        _ => return Ok(()),
    };
    let name = from_the_top(&t.path);
    let warning = format!("warning: unable to access '{name}': {why}");
    Err(match (is_for_a_section(action), t.path.is_dir()) {
        (true, _) => CliError::Exit(255, warning),
        (_, true) => CliError::Exit(3, format!("{warning}\nerror: invalid config file {name}")),
        _ => CliError::Exit(3, format!("error: opening {name}: {why}")),
    })
}

fn read_target(t: &Target, action: &str) -> CliResult<String> {
    let text = super::read_to_edit(&t.path)?;
    // Measured: git changes a section header also beside a line that it cannot read.
    if !is_for_a_section(action)
        && let Err(e) = arks_config::parse_config_text(&text)
    {
        return Err(CliError::fatal(format!(
            "bad config line {} in file {}",
            e.line,
            from_the_top(&t.path)
        )));
    }
    Ok(text)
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

pub(super) fn write_action(loc: &Loc, action: &str, pos: &[String], ctx: &Ctx) -> CliResult<()> {
    let t = write_target(loc)?;
    refuse_unreadable(&t, action)?;
    lock_target(&t)?;
    let text = read_target(&t, action)?;
    let sp = spans(&text);
    match action {
        "rename-section" | "remove-section" => {
            return section_edit(&t, &text, &sp, action, pos);
        }
        _ => {}
    }
    let k = parse_key(&pos[0])?;
    let matching: Vec<usize> = sp
        .iter()
        .enumerate()
        .filter(|(_, s)| matches!(s, Span::Entry { canon, .. } if *canon == k.canon))
        .map(|(i, _)| i)
        .collect();
    let pat_idx = match action {
        "unset" | "unset-all" => 1,
        "replace-all" | "set-pattern" => 2,
        _ => usize::MAX,
    };
    let vm = pos.get(pat_idx).map(|p| value_matcher(p, ctx.fixed));
    let selected: Vec<usize> = matching
        .iter()
        .copied()
        .filter(|&i| match (&sp[i], &vm) {
            (Span::Entry { value, .. }, Some(m)) => m(value.as_deref()),
            _ => true,
        })
        .collect();
    let new_text = match action {
        "unset" | "unset-all" => {
            if selected.is_empty() {
                return Err(CliError::silent(5));
            }
            if action == "unset" && selected.len() > 1 {
                return Err(CliError::Exit(
                    5,
                    format!("warning: {} has multiple values", pos[0]),
                ));
            }
            remove_ranges(&text, &sp, &selected)
        }
        "add" => {
            let v = typed_in(ctx.ty, &k.canon, &pos[1])?;
            insert_entry(&text, &sp, &k, &v)
        }
        "set" | "set-pattern" | "replace-all" => {
            let v = typed_in(ctx.ty, &k.canon, &pos[1])?;
            if action != "replace-all" && selected.len() > 1 {
                return Err(CliError::Exit(
                    5,
                    format!(
                        "warning: {0} has multiple values\nerror: cannot overwrite multiple values with a single value\n       Use a regexp, --add or --replace-all to change {0}.",
                        pos[0]
                    ),
                ));
            }
            match selected.first() {
                None => insert_entry(&text, &sp, &k, &v),
                Some(&first) => {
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
                    let mut out = String::new();
                    match shared {
                        Some(he) => {
                            out.push_str(&text[..he]);
                            out.push('\n');
                        }
                        None => out.push_str(&text[..start]),
                    }
                    out.push_str(&new_entry_line(&k, &v));
                    let rest_spans: Vec<usize> = selected[1..].to_vec();
                    let tail = &text[end..];
                    if rest_spans.is_empty() {
                        out.push_str(tail);
                        out
                    } else {
                        // replace-all: drop the other matches.
                        let mut t2 = out;
                        let base = t2.len();
                        t2.push_str(tail);
                        let sp2 = spans(&t2);
                        let drop: Vec<usize> = sp2
                            .iter()
                            .enumerate()
                            .filter(|(_, s)| match s {
                                Span::Entry {
                                    start,
                                    canon,
                                    value,
                                    ..
                                } => {
                                    *start >= base
                                        && *canon == k.canon
                                        && vm.as_ref().is_none_or(|m| m(value.as_deref()))
                                }
                                _ => false,
                            })
                            .map(|(i, _)| i)
                            .collect();
                        remove_ranges(&t2, &sp2, &drop)
                    }
                }
            }
        }
        _ => return Err(usage("")),
    };
    commit_text(&t, &new_text)
}

fn section_edit(
    t: &Target,
    text: &str,
    sp: &[Span],
    action: &str,
    pos: &[String],
) -> CliResult<()> {
    let old = &pos[0];
    let (osec, osub) = match old.split_once('.') {
        Some((a, b)) => (a.to_string(), Some(b.to_string())),
        None => (old.clone(), None),
    };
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
    let new_hdr = if action == "rename-section" {
        let new = &pos[1];
        let (nsec, nsub) = match new.split_once('.') {
            Some((a, b)) => (a, Some(b)),
            None => (new.as_str(), None),
        };
        if nsec.is_empty()
            || !nsec.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
            || nsub.is_some_and(|s| s.contains('\n'))
        {
            return Err(CliError::Exit(
                255,
                format!("error: invalid section name: {new}"),
            ));
        }
        Some(header_text(nsec, nsub))
    } else {
        None
    };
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
    if !found {
        return Err(CliError::fatal(format!("no such section: {old}")));
    }
    out.push_str(&text[at..]);
    commit_text(t, &out)
}
