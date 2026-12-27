//! Revision walk + pretty formats for `log` / `show`.
//!
//! Primary: <https://git-scm.com/docs/git-log> (§Commit Limiting, §PRETTY FORMATS),
//! <https://git-scm.com/docs/gitrevisions> (`A..B`, `A...B`, `^A`).
//! Cite: `.spec/sot/cloud-agent-dropin.sot.md` §O.
//!
//! Default walk order is committer-date descending (git default when no
//! `--topo-order` is given); [`child_first_order`] reorders a walk for
//! `--topo-order` / `--date-order` (and `--graph`).

mod layout;

use crate::cmd::date_spec::{self, DateStyle, civil, with_date};
use crate::cmd::mailmap::Mailmap;
use crate::cmd::reflog_walk::ReflogLine;
use crate::error::{CliError, CliResult};
use arks_object::{Commit, ObjectKind, Signature};
use arks_oid::Oid;
use arks_repo::Repository;
use layout::{Column, Wrap};
use std::collections::{BinaryHeap, HashSet};

/// Parsed `--format` / `--pretty`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Pretty {
    /// No format flag (or `medium`): command default.
    Default,
    Oneline,
    /// Built-in `short`, `full`, `fuller` and `raw` formats.
    Short,
    Full,
    Fuller,
    Raw,
    /// `--pretty=format:` — separator semantics (no newline after the last entry).
    Format(String),
    /// `--format=` / `--pretty=tformat:` — terminator semantics.
    TFormat(String),
}

/// Consume `--format=…`, `--pretty=…`, `--pretty` `<x>`, `--oneline` from `args`.
pub fn take_pretty(args: &mut Vec<String>) -> CliResult<Pretty> {
    let mut out = Pretty::Default;
    let mut i = 0;
    while i < args.len() {
        let a = args[i].clone();
        if a == "--" {
            break;
        }
        let spec = if let Some(v) = a.strip_prefix("--format=") {
            Some((v.to_string(), true))
        } else if let Some(v) = a.strip_prefix("--pretty=") {
            Some((v.to_string(), false))
        } else if a == "--pretty" {
            // Bare `--pretty` means the default (medium) format.
            Some(("medium".to_string(), false))
        } else if a == "--format" {
            let v = args
                .get(i + 1)
                .cloned()
                .ok_or_else(|| CliError::Usage(format!("{a} requires a value")))?;
            args.remove(i + 1);
            Some((v, a == "--format"))
        } else if a == "--oneline" {
            out = Pretty::Oneline;
            args.remove(i);
            continue;
        } else {
            None
        };
        let Some((v, is_format_flag)) = spec else {
            i += 1;
            continue;
        };
        args.remove(i);
        out = if let Some(f) = v.strip_prefix("format:") {
            Pretty::Format(f.to_string())
        } else if let Some(f) = v.strip_prefix("tformat:") {
            Pretty::TFormat(f.to_string())
        } else {
            match v.as_str() {
                "oneline" => Pretty::Oneline,
                "medium" => Pretty::Default,
                "short" => Pretty::Short,
                "full" => Pretty::Full,
                "fuller" => Pretty::Fuller,
                "raw" => Pretty::Raw,
                _ if v.contains('%') || is_format_flag => Pretty::TFormat(v),
                other => {
                    return Err(CliError::NotImplemented(format!(
                        "unsupported pretty format: {other}"
                    )));
                }
            }
        };
    }
    Ok(out)
}

/// Commits reachable from `include` minus those reachable from `exclude`,
/// committer-date descending. `first_parent` follows only first parents.
pub fn walk(
    repo: &Repository,
    include: &[Oid],
    exclude: &[Oid],
    first_parent: bool,
) -> CliResult<Vec<(Oid, Commit)>> {
    walk_paths(repo, include, exclude, first_parent, &[])
}

/// [`walk`] limited to `specs` with git's default history simplification:
/// a commit TREESAME (on `specs`) to a parent is not shown, and a merge
/// TREESAME to some parent follows only that parent.
/// Cite: <https://git-scm.com/docs/git-log#_history_simplification>.
pub fn walk_paths(
    repo: &Repository,
    include: &[Oid],
    exclude: &[Oid],
    first_parent: bool,
    specs: &[String],
) -> CliResult<Vec<(Oid, Commit)>> {
    let mut tree_cache: std::collections::HashMap<Oid, std::collections::HashMap<String, Oid>> =
        std::collections::HashMap::new();
    let mut filtered = |tree: Oid| -> CliResult<std::collections::HashMap<String, Oid>> {
        if let Some(m) = tree_cache.get(&tree) {
            return Ok(m.clone());
        }
        let m: std::collections::HashMap<String, Oid> = tree_blob_map_of_tree(repo, &tree)?
            .into_iter()
            .filter(|(k, _)| path_in_specs(k, specs))
            .collect();
        tree_cache.insert(tree, m.clone());
        Ok(m)
    };
    let mut hidden: HashSet<Oid> = HashSet::new();
    for x in exclude {
        hidden.extend(arks_repo::ancestor_set(repo, *x)?);
    }
    // Oid is not Ord: heap keys are (date, unique seq); seq → Oid side table.
    let mut heap: BinaryHeap<(i64, u64)> = BinaryHeap::new();
    let mut by_seq: std::collections::HashMap<u64, Oid> = std::collections::HashMap::new();
    let mut seen: HashSet<Oid> = HashSet::new();
    let mut seq = u64::MAX;
    for o in include {
        if seen.insert(*o) {
            let c = read_commit(repo, o)?;
            heap.push((c.committer.timestamp, seq));
            by_seq.insert(seq, *o);
            seq -= 1;
        }
    }
    let mut out = Vec::new();
    while let Some((_, key)) = heap.pop() {
        let oid = by_seq.remove(&key).expect("seq registered on push");
        let c = read_commit(repo, &oid)?;
        let mut parents: Vec<Oid> = if first_parent {
            c.parents.iter().take(1).copied().collect()
        } else {
            c.parents.clone()
        };
        let mut show = true;
        if !specs.is_empty() {
            let mine = filtered(c.tree)?;
            if parents.is_empty() {
                show = !mine.is_empty();
            } else {
                let mut same = None;
                for p in &parents {
                    if filtered(read_commit(repo, p)?.tree)? == mine {
                        same = Some(*p);
                        break;
                    }
                }
                if let Some(p) = same {
                    show = false;
                    parents = vec![p];
                }
            }
        }
        for p in parents {
            if seen.insert(p) {
                let pc = read_commit(repo, &p)?;
                heap.push((pc.committer.timestamp, seq));
                by_seq.insert(seq, p);
                seq -= 1;
            }
        }
        if show && !hidden.contains(&oid) {
            out.push((oid, c));
        }
    }
    Ok(out)
}

/// Child-before-parent orderings (git-log "Commit Ordering").
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ChildFirst {
    /// `--topo-order` (also implied by `--graph`).
    Topo,
    /// `--date-order`.
    Date,
}

/// Reorder a walk (`commits`, committer-date order) so that no parent is
/// shown before all of its children; `parents` gives each commit's parents
/// within the walk. `Topo` keeps a line of history contiguous: after a
/// commit, the parent queued last comes next (a merge's last parent
/// first). `Date` shows, among commits whose children are all shown, the
/// newest committer date first (ties: the one queued first).
/// Cite: <https://git-scm.com/docs/git-log#_commit_ordering>.
pub fn child_first_order<T: Copy + Eq + std::hash::Hash>(
    commits: &[T],
    parents: impl Fn(&T) -> Vec<T>,
    date: impl Fn(&T) -> i64,
    mode: ChildFirst,
) -> Vec<T> {
    use std::cmp::Reverse;
    use std::collections::HashMap;
    let mut children: HashMap<T, usize> = commits.iter().map(|c| (*c, 0)).collect();
    for c in commits {
        for p in parents(c) {
            if let Some(n) = children.get_mut(&p) {
                *n += 1;
            }
        }
    }
    // Ready commits, keyed so that the heap pops the next one to show:
    // `Topo` = last queued first (a stack), `Date` = newest, then first
    // queued. Tips are queued in walk order (the stack pops the first tip
    // first).
    let mut queued: Vec<T> = Vec::new();
    let mut heap: BinaryHeap<(i64, Reverse<usize>, usize)> = BinaryHeap::new();
    let push = |c: T, heap: &mut BinaryHeap<(i64, Reverse<usize>, usize)>, queued: &mut Vec<T>| {
        let seq = queued.len();
        queued.push(c);
        match mode {
            ChildFirst::Topo => heap.push((0, Reverse(0), seq)),
            ChildFirst::Date => heap.push((date(&c), Reverse(seq), seq)),
        }
    };
    let mut tips: Vec<T> = commits
        .iter()
        .filter(|c| children[*c] == 0)
        .copied()
        .collect();
    if mode == ChildFirst::Topo {
        tips.reverse();
    }
    for c in tips {
        push(c, &mut heap, &mut queued);
    }
    let mut out = Vec::with_capacity(commits.len());
    while let Some((_, _, seq)) = heap.pop() {
        let c = queued[seq];
        for p in parents(&c) {
            if let Some(n) = children.get_mut(&p) {
                *n -= 1;
                if *n == 0 {
                    push(p, &mut heap, &mut queued);
                }
            }
        }
        out.push(c);
    }
    out
}

pub fn read_commit(repo: &Repository, oid: &Oid) -> CliResult<Commit> {
    let obj = repo.get_object(oid)?;
    if obj.kind != ObjectKind::Commit {
        return Err(CliError::Msg(format!("{} is not a commit", oid.to_hex())));
    }
    let mut commit = Commit::decode(&obj.payload)?;
    if repo.is_shallow_commit(oid) {
        commit.parents.clear();
    }
    Ok(commit)
}

/// Pathspec prefix match (`""` matches everything).
pub fn path_in_specs(path: &str, specs: &[String]) -> bool {
    specs.is_empty()
        || specs.iter().any(|s| {
            s.is_empty()
                || path == s
                || (path.len() > s.len()
                    && path.starts_with(s.as_str())
                    && path.as_bytes()[s.len()] == b'/')
                // Glob pathspecs match the whole path; `*` crosses `/`
                // (gitglossary "pathspec", no `:(glob)` magic).
                || (s.contains(['*', '?', '['])
                    && crate::cmd::branch_cmd::fnmatch(s.as_bytes(), path.as_bytes()))
        })
}

fn tree_blob_map_of_tree(
    repo: &Repository,
    tree: &Oid,
) -> CliResult<std::collections::HashMap<String, Oid>> {
    let mut out = std::collections::HashMap::new();
    arks_repo::flatten_tree(repo, tree, "", &mut out)?;
    Ok(out)
}

/// `--date=<format>` selection (git-log §Commit Formatting, `--date`).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DateMode {
    #[default]
    Default,
    Iso,
    IsoStrict,
    Short,
    Raw,
    Unix,
    Rfc2822,
}

impl DateMode {
    /// The mode that `v` names; [`crate::cmd::date_spec::DateStyle`] reads all formats.
    pub fn parse(v: &str) -> CliResult<Self> {
        Ok(match v {
            "default" => Self::Default,
            "iso" | "iso8601" => Self::Iso,
            "iso-strict" | "iso8601-strict" => Self::IsoStrict,
            "short" => Self::Short,
            "raw" => Self::Raw,
            "unix" => Self::Unix,
            "rfc" | "rfc2822" => Self::Rfc2822,
            other => {
                return Err(CliError::NotImplemented(format!(
                    "unsupported --date format: {other}"
                )));
            }
        })
    }

    pub fn format(self, sig: &Signature) -> String {
        match self {
            Self::Default => default_date(sig),
            Self::Iso => iso_like(sig),
            Self::IsoStrict => iso_strict(sig),
            Self::Short => short_date(sig),
            Self::Raw => format!("{} {}", sig.timestamp, sig.timezone),
            Self::Unix => sig.timestamp.to_string(),
            Self::Rfc2822 => rfc2822(sig),
        }
    }
}

/// Per-walk formatting context: date mode, ref decorations (`%d`/`%D`), and abbrev length.
#[derive(Default)]
pub struct FmtCtx<'a> {
    pub date: DateStyle,
    pub decorations: Option<&'a std::collections::HashMap<Oid, Vec<String>>>,
    pub abbrev: Option<usize>,
    pub repo: Option<&'a Repository>,
    /// `-g`: the entry that is shown.
    pub reflog: Option<ReflogLine>,
    /// `%m`, where it is not `>`.
    pub mark: Option<char>,
    /// The names that `%aN` and the like show.
    pub mailmap: Option<&'a Mailmap>,
}

impl FmtCtx<'_> {
    /// Decoration names for `oid` joined with `, ` (empty when none).
    pub fn decoration(&self, oid: &Oid) -> String {
        self.decorations
            .and_then(|d| d.get(oid))
            .map(|v| v.join(", "))
            .unwrap_or_default()
    }

    fn short_hex(&self, oid: &Oid) -> String {
        let min = self.abbrev.unwrap_or(7);
        if let Some(repo) = self.repo {
            crate::cmd::shared::abbrev_hex(repo, oid, min)
        } else {
            let h = oid.to_hex();
            h[..min.min(h.len())].to_string()
        }
    }
}

/// Expand pretty-format placeholders for one commit.
#[cfg(test)]
pub fn expand(fmt: &str, oid: &Oid, c: &Commit) -> String {
    String::from_utf8_lossy(&expand_ctx(fmt, oid, c, &FmtCtx::default())).into_owned()
}

/// What a format gives: text, and with `%x` any bytes.
#[derive(Default)]
struct Output(Vec<u8>);

impl Output {
    fn push(&mut self, c: char) {
        self.push_str(c.encode_utf8(&mut [0; 4]));
    }

    fn push_str(&mut self, text: &str) {
        self.0.extend_from_slice(text.as_bytes());
    }
}

/// The byte of two hexadecimal digits. Without two of them nothing is taken.
fn take_hex_byte(chars: &mut std::iter::Peekable<std::str::Chars<'_>>) -> Option<u8> {
    let mut probe = chars.clone();
    let high = probe.next()?.to_digit(16)?;
    let low = probe.next()?.to_digit(16)?;
    *chars = probe;
    u8::try_from(high * 16 + low).ok()
}

/// [`expand`] honouring `--date=`, decorations, and abbreviation length.
pub fn expand_ctx(fmt: &str, oid: &Oid, c: &Commit, ctx: &FmtCtx<'_>) -> Vec<u8> {
    let mut out = Output::default();
    let (mut wrap, mut column) = (Wrap::default(), None);
    let mut chars = fmt.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '%' {
            out.push(ch);
            continue;
        }
        if chars.next_if_eq(&'%').is_some() {
            out.push('%');
            continue;
        }
        let behind = chars.clone();
        // `%+s`, `%-s` and `% s`: what to do with the line before the text.
        let sign = chars.next_if(|c| matches!(c, '+' | '-' | ' '));
        let given: Option<Column> = column.take();
        let mut after = chars.clone();
        let mut start = out.0.len();
        let known = match after.peek() {
            Some('w') if sign.is_some() => {
                out.push('%');
                chars = behind;
                column = given;
                continue;
            }
            Some('w') => {
                after.next();
                let next = Wrap::parse(&mut after);
                if let Some(next) = next {
                    wrap.change(&mut out.0, next);
                    start = out.0.len();
                }
                next.is_some()
            }
            Some('<' | '>') => {
                let (read, known) = Column::parse(&mut after);
                column = read.filter(|_| given.is_none());
                known
            }
            _ => placeholder(&mut after, oid, c, ctx, &mut out),
        };
        if known {
            chars = after;
        } else {
            out.0.truncate(start);
        }
        if let Some(given) = given {
            start = given.fit(&mut out.0, start);
        }
        let is_empty = out.0.len() == start;
        match sign {
            Some('-') if is_empty => {
                while out.0.last() == Some(&b'\n') {
                    out.0.pop();
                }
            }
            Some('+') if !is_empty => out.0.insert(start, b'\n'),
            Some(' ') if !is_empty => out.0.insert(start, b' '),
            None if !known => out.push('%'),
            _ => {}
        }
    }
    wrap.change(&mut out.0, Wrap::default());
    out.0
}

/// Write what the placeholder behind a `%` stands for. Without one the answer is false.
fn placeholder(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    oid: &Oid,
    c: &Commit,
    ctx: &FmtCtx<'_>,
    out: &mut Output,
) -> bool {
    let Some(n) = chars.next() else {
        return false;
    };
    match n {
        'm' => out.push(ctx.mark.unwrap_or('>')),
        'n' => out.push('\n'),
        'x' => match take_hex_byte(chars) {
            Some(byte) => out.0.push(byte),
            None => return false,
        },
        'H' => out.push_str(&oid.to_hex()),
        'h' => out.push_str(&ctx.short_hex(oid)),
        'T' => out.push_str(&c.tree.to_hex()),
        't' => out.push_str(&ctx.short_hex(&c.tree)),
        'P' => out.push_str(&join(c.parents.iter().map(|p| p.to_hex()))),
        'p' => out.push_str(&join(c.parents.iter().map(|p| ctx.short_hex(p)))),
        's' => out.push_str(&subject_line(&c.message)),
        'b' => out.push_str(&body(&c.message)),
        'B' => out.push_str(&c.message),
        'd' | 'D' => {
            let d = ctx.decoration(oid);
            if n == 'D' {
                out.push_str(&d);
            } else if !d.is_empty() {
                out.push_str(&format!(" ({d})"));
            }
        }
        'a' | 'c' => {
            let sig = if n == 'a' { &c.author } else { &c.committer };
            let Some(k) = chars.next() else {
                return false;
            };
            let mapped = match (k, ctx.mailmap) {
                ('N' | 'E', Some(names)) => Some(names.map(&sig.name, &sig.email)),
                _ => None,
            };
            match mapped {
                Some((name, email)) => out.push_str(if k == 'N' { &name } else { &email }),
                None => match person(sig, k, &ctx.date) {
                    Some(v) => out.push_str(&v),
                    None => return false,
                },
            }
        }
        'g' => {
            let Some(k) = chars.next() else {
                return false;
            };
            let part = |line: &ReflogLine| match k {
                'D' => line.selector.clone(),
                'd' => line.short_selector.clone(),
                's' => line.message.clone(),
                'n' | 'N' => line.who.name.clone(),
                _ => line.who.email.clone(),
            };
            if "DdsnNeE".contains(k) {
                out.push_str(&ctx.reflog.as_ref().map(part).unwrap_or_default());
            } else {
                return false;
            }
        }
        '(' => {
            let mut inner = String::new();
            let mut closed = false;
            for c2 in chars.by_ref() {
                if c2 == ')' {
                    closed = true;
                    break;
                }
                inner.push(c2);
            }
            if closed && (inner == "trailers" || inner.starts_with("trailers:")) {
                let opts = inner.strip_prefix("trailers:").unwrap_or("");
                out.push_str(&format_trailers(&c.message, opts));
            } else {
                return false;
            }
        }
        _ => return false,
    }
    true
}

fn join(it: impl Iterator<Item = String>) -> String {
    it.collect::<Vec<_>>().join(" ")
}

/// Subject as the summary shows it: the first paragraph's lines joined with
/// a space, trailing whitespace dropped, leading whitespace kept.
pub(crate) fn summary_subject(msg: &str) -> String {
    msg.split("\n\n")
        .next()
        .unwrap_or("")
        .lines()
        .map(str::trim_end)
        .collect::<Vec<_>>()
        .join(" ")
}

/// Subject = first paragraph joined with spaces (git `%s`).
pub fn subject_line(msg: &str) -> String {
    msg.split("\n\n")
        .next()
        .unwrap_or("")
        .lines()
        .map(str::trim)
        .collect::<Vec<_>>()
        .join(" ")
}

fn body(msg: &str) -> String {
    match msg.split_once("\n\n") {
        Some((_, b)) => b.to_string(),
        None => String::new(),
    }
}

/// Decode `%xHH` hex escapes inside trailer separator values (`git-log(1)`).
fn decode_percent_hex(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = String::with_capacity(s.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 3 < bytes.len()
            && bytes[i + 1] == b'x'
            && let Ok(hex_str) = std::str::from_utf8(&bytes[i + 2..i + 4])
            && let Ok(val) = u8::from_str_radix(hex_str, 16)
        {
            out.push(val as char);
            i += 4;
            continue;
        }
        let ch = s[i..].chars().next().unwrap();
        out.push(ch);
        i += ch.len_utf8();
    }
    out
}

/// Extract `(key, value)` trailers from the final paragraph of a commit message
/// per `git-interpret-trailers(1)` / `git-log(1)` `%(trailers[:options])`.
fn extract_trailers(msg: &str, unfold: bool) -> Vec<(String, String)> {
    let normalized = msg.replace("\r\n", "\n");
    let trimmed = normalized.trim_end_matches('\n');
    let Some((_, last_para)) = trimmed.rsplit_once("\n\n") else {
        return Vec::new();
    };
    let mut trailers: Vec<(String, String)> = Vec::new();
    for line in last_para.lines() {
        if let Some(rest) = line.strip_prefix(' ').or_else(|| line.strip_prefix('\t')) {
            if let Some((_, last_val)) = trailers.last_mut() {
                if unfold {
                    last_val.push(' ');
                    last_val.push_str(rest.trim_start());
                } else {
                    last_val.push('\n');
                    last_val.push_str(line);
                }
            }
            continue;
        }
        if let Some((k, v)) = line.split_once(':')
            && !k.is_empty()
            && k.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
        {
            trailers.push((k.to_string(), v.trim_start().to_string()));
        }
    }
    trailers
}

/// Format `%(trailers[:options])` per `git-log(1)` §PRETTY FORMATS.
fn format_trailers(msg: &str, opts: &str) -> String {
    let mut keys: Vec<String> = Vec::new();
    let mut value_only = false;
    let mut key_only = false;
    let mut unfold = false;
    let mut custom_sep: Option<String> = None;
    let mut kv_sep = ": ".to_string();

    if !opts.is_empty() {
        for part in opts.split(',') {
            if let Some(k) = part.strip_prefix("key=") {
                keys.push(k.trim_end_matches(':').to_ascii_lowercase());
            } else if let Some(s) = part.strip_prefix("separator=") {
                custom_sep = Some(decode_percent_hex(s));
            } else if let Some(s) = part.strip_prefix("key_value_separator=") {
                kv_sep = decode_percent_hex(s);
            } else {
                match part {
                    "valueonly" | "valueonly=true" => value_only = true,
                    "valueonly=false" => value_only = false,
                    "keyonly" | "keyonly=true" => key_only = true,
                    "keyonly=false" => key_only = false,
                    "unfold" | "unfold=true" => unfold = true,
                    "unfold=false" => unfold = false,
                    "only" | "only=true" | "only=false" => {}
                    _ => {}
                }
            }
        }
    }

    let trailers = extract_trailers(msg, unfold);
    let mut rendered: Vec<String> = Vec::new();
    for (k, v) in trailers {
        if !keys.is_empty() && !keys.iter().any(|want| k.eq_ignore_ascii_case(want)) {
            continue;
        }
        let item = if value_only && key_only {
            String::new()
        } else if value_only {
            v
        } else if key_only {
            k
        } else {
            format!("{k}{kv_sep}{v}")
        };
        rendered.push(item);
    }

    if rendered.is_empty() {
        return String::new();
    }
    match custom_sep {
        Some(sep) => rendered.join(&sep),
        None => {
            let mut s = rendered.join("\n");
            s.push('\n');
            s
        }
    }
}

fn person(sig: &Signature, k: char, date: &DateStyle) -> Option<String> {
    Some(match k {
        'n' | 'N' => sig.name.clone(),
        'e' | 'E' => sig.email.clone(),
        'l' => sig.email.split('@').next().unwrap_or("").to_string(),
        't' => sig.timestamp.to_string(),
        'd' => date.format(sig),
        'r' | 'h' => {
            let style = if k == 'r' { "relative" } else { "human" };
            date_spec::format(style, sig).ok()?
        }
        'D' => rfc2822(sig),
        'I' => iso_strict(sig),
        'i' => iso_like(sig),
        's' => short_date(sig),
        _ => return None,
    })
}

const WD: [&str; 7] = ["Sun", "Mon", "Tue", "Wed", "Thu", "Fri", "Sat"];
const MO: [&str; 12] = [
    "Jan", "Feb", "Mar", "Apr", "May", "Jun", "Jul", "Aug", "Sep", "Oct", "Nov", "Dec",
];

/// git `--date=default`: `Thu Nov 19 18:00:00 2026 +0000`.
pub fn default_date(sig: &Signature) -> String {
    let sig = &with_date(sig);
    let c = civil(sig.timestamp, &sig.timezone);
    format!(
        "{} {} {} {:02}:{:02}:{:02} {} {}",
        WD[c.wd as usize],
        MO[(c.mo - 1) as usize],
        c.d,
        c.h,
        c.mi,
        c.s,
        c.y,
        sig.timezone
    )
}

fn iso_strict(sig: &Signature) -> String {
    let sig = &with_date(sig);
    let c = civil(sig.timestamp, &sig.timezone);
    let tz = &sig.timezone;
    let tz = if tz.len() == 5 {
        format!("{}:{}", &tz[..3], &tz[3..])
    } else {
        tz.clone()
    };
    format!(
        "{:04}-{:02}-{:02}T{:02}:{:02}:{:02}{tz}",
        c.y, c.mo, c.d, c.h, c.mi, c.s
    )
}

fn iso_like(sig: &Signature) -> String {
    let sig = &with_date(sig);
    let c = civil(sig.timestamp, &sig.timezone);
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02} {}",
        c.y, c.mo, c.d, c.h, c.mi, c.s, sig.timezone
    )
}

/// git `--date=rfc2822`: `Wed, 15 Nov 2023 05:13:20 +0000`.
fn rfc2822(sig: &Signature) -> String {
    let sig = &with_date(sig);
    let c = civil(sig.timestamp, &sig.timezone);
    format!(
        "{}, {} {} {} {:02}:{:02}:{:02} {}",
        WD[c.wd as usize],
        c.d,
        MO[(c.mo - 1) as usize],
        c.y,
        c.h,
        c.mi,
        c.s,
        sig.timezone
    )
}

fn short_date(sig: &Signature) -> String {
    let sig = &with_date(sig);
    let c = civil(sig.timestamp, &sig.timezone);
    format!("{:04}-{:02}-{:02}", c.y, c.mo, c.d)
}

#[cfg(test)]
mod tests {
    #[test]
    fn child_first_orders() {
        use super::{ChildFirst, child_first_order};
        // m merges a (first parent) and b; both fork from r. Dates:
        // m=4, a=3, b=2, r=1; walk order is date order.
        let parents = |c: &char| -> Vec<char> {
            match c {
                'm' => vec!['a', 'b'],
                'a' | 'b' => vec!['r'],
                _ => vec![],
            }
        };
        let date = |c: &char| match c {
            'm' => 4,
            'a' => 3,
            'b' => 2,
            _ => 1,
        };
        let walk = ['m', 'a', 'b', 'r'];
        assert_eq!(
            child_first_order(&walk, parents, date, ChildFirst::Topo),
            vec!['m', 'b', 'a', 'r']
        );
        assert_eq!(
            child_first_order(&walk, parents, date, ChildFirst::Date),
            vec!['m', 'a', 'b', 'r']
        );
    }

    use super::*;

    fn sig(ts: i64, tz: &str) -> Signature {
        Signature {
            name: "A U Thor".into(),
            email: "author@example.com".into(),
            timestamp: ts,
            timezone: tz.into(),
        }
    }

    #[test]
    fn dates_match_git_shapes() {
        // 1112911993 = Thu Apr 7 15:13:13 2005 -0700 (git test-lib default).
        let s = sig(1_112_911_993, "-0700");
        assert_eq!(default_date(&s), "Thu Apr 7 15:13:13 2005 -0700");
        assert_eq!(iso_strict(&s), "2005-04-07T15:13:13-07:00");
        assert_eq!(short_date(&sig(0, "+0000")), "1970-01-01");
    }

    #[test]
    fn placeholders() {
        let c = Commit {
            tree: Oid::from_hex("4b825dc642cb6eb9a060e54bf8d69288fbee4904").unwrap(),
            parents: vec![],
            author: sig(0, "+0000"),
            committer: sig(0, "+0000"),
            gpgsig: None,
            message: "subj line\nwrapped\n\nbody text\n".into(),
        };
        let oid = Oid::from_hex("0123456789abcdef0123456789abcdef01234567").unwrap();
        assert_eq!(
            expand("%h %s|%an <%ae>|%%|%x", &oid, &c),
            "0123456 subj line wrapped|A U Thor <author@example.com>|%|%x"
        );
        assert_eq!(
            expand("%h%x09%an%x09%s|%xZ1", &oid, &c),
            "0123456\tA U Thor\tsubj line wrapped|%xZ1"
        );
        assert_eq!(expand("%b", &oid, &c), "body text\n");
    }

    #[test]
    fn take_pretty_forms() {
        let mut a: Vec<String> = vec!["--format=%H".into(), "x".into()];
        assert_eq!(take_pretty(&mut a).unwrap(), Pretty::TFormat("%H".into()));
        assert_eq!(a, vec!["x".to_string()]);
        let mut b: Vec<String> = vec!["--pretty=format:%s".into()];
        assert_eq!(take_pretty(&mut b).unwrap(), Pretty::Format("%s".into()));
        let mut c: Vec<String> = vec!["--pretty=oneline".into()];
        assert_eq!(take_pretty(&mut c).unwrap(), Pretty::Oneline);
    }

    #[test]
    fn trailers_placeholder_matches_git() {
        let c = Commit {
            tree: Oid::from_hex("4b825dc642cb6eb9a060e54bf8d69288fbee4904").unwrap(),
            parents: vec![],
            author: sig(0, "+0000"),
            committer: sig(0, "+0000"),
            gpgsig: None,
            message: "chore(smoke): base change\n\nBody paragraph.\n\nArks-Change-Id: chg-11223344aabb\nSigned-off-by: Test User <test@example.com>\n".into(),
        };
        let oid = Oid::from_hex("0123456789abcdef0123456789abcdef01234567").unwrap();
        assert_eq!(
            expand(
                "%h %s | %(trailers:key=Arks-Change-Id,valueonly,separator= )",
                &oid,
                &c
            ),
            "0123456 chore(smoke): base change | chg-11223344aabb"
        );
        assert_eq!(
            expand("%(trailers:key=Arks-Change-Id,valueonly)", &oid, &c),
            "chg-11223344aabb\n"
        );
        assert_eq!(
            expand("%(trailers:only,unfold)", &oid, &c),
            "Arks-Change-Id: chg-11223344aabb\nSigned-off-by: Test User <test@example.com>\n"
        );
        assert_eq!(
            expand("%(trailers:key=Missing,valueonly,separator= )", &oid, &c),
            ""
        );
        assert_eq!(
            expand("%(trailers:keyonly,separator=%x2C )", &oid, &c),
            "Arks-Change-Id, Signed-off-by"
        );
    }
}
