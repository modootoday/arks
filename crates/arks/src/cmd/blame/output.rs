//! What `blame` writes: the lines for people, `--porcelain` and `--incremental`.

use super::engine::{Engine, Entry};
use super::lines::LineBuf;
use super::options::Settings;
use crate::cmd::log_format::subject_line;
use crate::cmd::mailmap::Mailmap;
use crate::cmd::shared::abbrev_hex;
use crate::error::{CliError, CliResult};
use arks_object::Signature;
use arks_oid::Oid;
use std::collections::{HashMap, HashSet, hash_map};
use std::io::Write;

/// Date column width git pads `--date` output to.
pub(super) fn date_width(spec: &str) -> usize {
    let base = spec.strip_suffix("-local").unwrap_or(spec);
    if let Some(f) = spec
        .strip_prefix("format:")
        .or_else(|| spec.strip_prefix("format-local:"))
    {
        return crate::cmd::date_spec::strftime(f, 0, "+0000")
            .chars()
            .count();
    }
    match base {
        "relative" => 22,
        "human" => 16,
        "short" => 10,
        "unix" => 10,
        "raw" => 16,
        "iso" | "iso8601" | "iso-strict" | "iso8601-strict" => 25,
        "rfc" | "rfc2822" => 31,
        _ => 30,
    }
}

fn digits(n: usize) -> usize {
    n.max(1).to_string().len()
}

/// `color.blame.highlightRecent`: (color, newer-than threshold) steps.
fn heat_map(cfg: &arks_config::ConfigSet, now: i64) -> Vec<(String, i64)> {
    let spec = cfg
        .get("color.blame.highlightRecent")
        .unwrap_or_else(|| "blue,12 month ago,white,1 month ago,red".into());
    let mut steps: Vec<(String, i64)> = Vec::new();
    let mut color = String::new();
    for part in spec.split(',') {
        let part = part.trim();
        if let Some(c) = crate::cmd::config::parse_color(part).filter(|c| !c.is_empty()) {
            color = c;
            continue;
        }
        let words: Vec<&str> = part.split_whitespace().collect();
        if let [n, unit, ..] = words.as_slice() {
            let n: i64 = n.parse().unwrap_or(0);
            let secs = match unit.trim_end_matches('s') {
                "day" => 86_400,
                "week" => 7 * 86_400,
                "month" => 2_629_746,
                "year" => 31_556_952,
                _ => 0,
            };
            steps.push((color.clone(), now - n * secs));
        }
    }
    steps.push((color, i64::MAX));
    steps
}

fn heat_color(steps: &[(String, i64)], ts: i64) -> String {
    steps
        .iter()
        .find(|(_, limit)| ts < *limit)
        .map(|(c, _)| c.clone())
        .unwrap_or_default()
}

/// One finished part of `--incremental`; `told` holds the commits that were described before.
pub(super) fn write_incremental(
    out: &mut impl Write,
    eng: &mut Engine<'_>,
    e: &Entry,
    mailmap: &Mailmap,
    told: &mut HashSet<Oid>,
) -> CliResult<()> {
    let oc = eng.origins[e.origin].commit;
    let hex = oc.to_hex();
    writeln!(out, "{hex} {} {} {}", e.s_lno + 1, e.lno + 1, e.num)?;
    if told.insert(oc) {
        write_info(out, eng, oc, mailmap)?;
    }
    write_filename_info(out, eng, e.origin)
}

/// `--porcelain` and `--line-porcelain`.
pub(super) fn write_porcelain(
    out: &mut impl Write,
    eng: &mut Engine<'_>,
    st: &Settings,
    ents: &[Entry],
    plain: &[&[u8]],
    mailmap: &Mailmap,
) -> CliResult<()> {
    let mut paths_per_commit: HashMap<Oid, HashSet<String>> = HashMap::new();
    for e in ents {
        let o = &eng.origins[e.origin];
        paths_per_commit
            .entry(o.commit)
            .or_default()
            .insert(o.path.clone());
    }
    for (c, ps) in &paths_per_commit {
        if ps.len() > 1 {
            eng.multi_path.insert(*c);
        }
    }
    let mut seen: HashSet<Oid> = HashSet::new();
    for e in ents {
        let oc = eng.origins[e.origin].commit;
        let hex = oc.to_hex();
        for k in 0..e.num {
            if k == 0 {
                writeln!(out, "{hex} {} {} {}", e.s_lno + 1, e.lno + 1, e.num)?;
            } else {
                writeln!(out, "{hex} {} {}", e.s_lno + k + 1, e.lno + k + 1)?;
            }
            let first = seen.insert(oc);
            if st.line_porcelain || (k == 0 && first) {
                write_info(out, eng, oc, mailmap)?;
                write_filename_info(out, eng, e.origin)?;
            } else if k == 0 && eng.multi_path.contains(&oc) {
                write_filename_info(out, eng, e.origin)?;
            }
            out.write_all(b"\t")?;
            out.write_all(plain[e.lno + k])?;
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}

/// How many digits of a commit are shown.
fn shown_digits(eng: &Engine<'_>, st: &Settings, ents: &[Entry], hexlen: usize) -> usize {
    let mut abbrev = match st.abbrev {
        Some(usize::MAX) => hexlen,
        Some(n) => n.max(4),
        None => 7,
    };
    if st.long_names {
        return hexlen;
    }
    if abbrev < hexlen {
        let mut seen: HashSet<Oid> = HashSet::new();
        for e in ents {
            let oc = eng.origins[e.origin].commit;
            if Some(oc) != eng.fake && seen.insert(oc) {
                abbrev = abbrev.max(abbrev_hex(eng.repo, &oc, abbrev).len());
            }
        }
    }
    (abbrev + 1).min(hexlen)
}

/// The author of each commit, by the names of the mailmap.
fn authors_of(
    eng: &mut Engine<'_>,
    ents: &[Entry],
    mailmap: &Mailmap,
) -> CliResult<HashMap<Oid, Signature>> {
    let mut authors: HashMap<Oid, Signature> = HashMap::new();
    for e in ents {
        let oc = eng.origins[e.origin].commit;
        if authors.contains_key(&oc) {
            continue;
        }
        let raw = eng.commit(oc)?.author.clone();
        let mapped = if Some(oc) == eng.fake {
            raw
        } else {
            let (name, email) = mailmap.map(&raw.name, &raw.email);
            Signature { name, email, ..raw }
        };
        authors.insert(oc, mapped);
    }
    Ok(authors)
}

/// The author as a line shows it.
fn shown_author(st: &Settings, author: &Signature) -> String {
    if st.email {
        format!("<{}>", author.email)
    } else {
        author.name.clone()
    }
}

/// refcnt for --score-debug: entries plus live origins that point back.
fn reference_counts(eng: &Engine<'_>, ents: &[Entry]) -> HashMap<usize, usize> {
    let mut alive: HashSet<usize> = ents.iter().map(|e| e.origin).collect();
    let mut stack: Vec<usize> = alive.iter().copied().collect();
    while let Some(x) = stack.pop() {
        if let Some(pv) = eng.origins[x].previous
            && alive.insert(pv)
        {
            stack.push(pv);
        }
    }
    let mut counts: HashMap<usize, usize> = HashMap::new();
    for e in ents {
        *counts.entry(e.origin).or_default() += 1;
    }
    for x in &alive {
        if let Some(pv) = eng.origins[*x].previous {
            *counts.entry(pv).or_default() += 1;
        }
    }
    counts
}

/// The widths of the columns.
#[derive(Default)]
struct Widths {
    commit: usize,
    author: usize,
    /// `None` when the name of the file is not shown.
    file: Option<usize>,
    orig: usize,
    last: usize,
    score: usize,
}

impl Widths {
    fn of(
        eng: &Engine<'_>,
        st: &Settings,
        ents: &[Entry],
        authors: &HashMap<Oid, Signature>,
        lines: &LineBuf,
    ) -> Self {
        let mut widths = Widths::default();
        let (mut max_orig, mut max_final, mut max_score) = (0, 0, 0);
        let mut longest_file = 0;
        for e in ents {
            let origin = &eng.origins[e.origin];
            if let Some(a) = authors.get(&origin.commit) {
                widths.author = widths.author.max(shown_author(st, a).chars().count());
            }
            longest_file = longest_file.max(origin.path.chars().count());
            max_orig = max_orig.max(e.s_lno + e.num);
            max_final = max_final.max(e.lno + e.num);
            if st.score_debug {
                max_score = max_score.max(lines.alnum_score_range(e.lno, e.num));
            }
        }
        let show_name = st.show_name.unwrap_or_else(|| {
            ents.iter()
                .any(|e| eng.origins[e.origin].path != eng.target_path)
        });
        widths.file = show_name.then_some(longest_file);
        widths.orig = digits(max_orig);
        widths.last = digits(max_final);
        widths.score = digits(max_score);
        widths
    }
}

/// What the lines of one entry have in common.
struct Lead<'a> {
    hex: &'a str,
    is_boundary: bool,
    path: &'a str,
    who: &'a str,
    time: &'a str,
    /// The score and the references, for `--score-debug`.
    debug: Option<(usize, usize)>,
}

impl Lead<'_> {
    /// The commit, as `-b` and `-c` show the end of the range.
    fn commit(&self, st: &Settings, width: usize) -> String {
        if self.is_boundary && st.blank_boundary {
            return " ".repeat(width);
        }
        let (mark, len) = match self.is_boundary && !st.compat {
            true => ("^", width - 1),
            false => ("", width),
        };
        format!("{mark}{}", &self.hex[..len.min(self.hex.len())])
    }

    /// Everything before the text of a line; both numbers count from one.
    fn text(&self, st: &Settings, widths: &Widths, s_lno: usize, lno: usize) -> String {
        let mut meta = self.commit(st, widths.commit);
        if let Some((score, references)) = self.debug {
            meta.push_str(&format!(" {score:>w$} {references:02}", w = widths.score));
        }
        if let Some(w) = widths.file {
            meta.push_str(&format!(" {:<w$}", self.path));
        }
        if st.show_number {
            meta.push_str(&format!(" {s_lno:>w$}", w = widths.orig));
        }
        if !st.suppress {
            let pad = " ".repeat(widths.author.saturating_sub(self.who.chars().count()));
            meta.push_str(&format!(" ({}{pad} {:>10}", self.who, self.time));
        }
        meta.push_str(&format!(" {lno:>w$}) ", w = widths.last));
        meta
    }
}

/// The time of `author` as `--date` asks for it, filled up to the width of the column.
fn shown_time(st: &Settings, author: &Signature, width: usize) -> CliResult<String> {
    if st.raw_time {
        return Ok(format!("{} {}", author.timestamp, author.timezone));
    }
    let mut time = crate::cmd::date_spec::format(&st.date, author)?;
    let len = time.chars().count();
    time.push_str(&" ".repeat(width.saturating_sub(len)));
    Ok(time)
}

/// The output for people; `lines` is the file that is blamed, `plain` its lines without their ends.
pub(super) fn write_text(
    out: &mut impl Write,
    eng: &mut Engine<'_>,
    st: &Settings,
    ents: &[Entry],
    (lines, plain): (&LineBuf, &[&[u8]]),
    mailmap: &Mailmap,
    (cfg, now): (&arks_config::ConfigSet, i64),
) -> CliResult<()> {
    let Some(first) = ents.first() else {
        return Ok(());
    };
    let hexlen = eng.origins[first.origin].commit.to_hex().len();
    let commit = shown_digits(eng, st, ents, hexlen);
    let authors = authors_of(eng, ents, mailmap)?;
    let widths = Widths {
        commit,
        ..Widths::of(eng, st, ents, &authors, lines)
    };
    let references = match st.score_debug {
        true => reference_counts(eng, ents),
        false => HashMap::new(),
    };
    let date_column = date_width(&st.date);
    let age_colors = st.color_by_age.then(|| heat_map(cfg, now));
    let repeated_line_color = (st.color_lines && age_colors.is_none()).then(|| {
        cfg.get("color.blame.repeatedLines")
            .and_then(|c| crate::cmd::config::parse_color(&c))
            .unwrap_or_else(|| "\x1b[36m".into())
    });
    let mut shown: HashMap<Oid, (String, String, String)> = HashMap::new();
    for e in ents {
        let origin = &eng.origins[e.origin];
        let oc = origin.commit;
        let Some(a) = authors.get(&oc) else {
            return Err(CliError::Msg(format!(
                "missing cached author for commit {}",
                oc.to_hex()
            )));
        };
        let (hex, who, time) = &*match shown.entry(oc) {
            hash_map::Entry::Occupied(known) => known.into_mut(),
            hash_map::Entry::Vacant(place) => {
                let time = shown_time(st, a, date_column)?;
                place.insert((oc.to_hex(), shown_author(st, a), time))
            }
        };
        let lead = Lead {
            hex,
            is_boundary: eng.boundary.contains(&oc),
            path: &origin.path,
            who,
            time,
            debug: st.score_debug.then(|| {
                let count = references.get(&e.origin).copied().unwrap_or(0);
                (lines.alnum_score_range(e.lno, e.num), count)
            }),
        };
        let age_color = age_colors.as_ref().map(|h| heat_color(h, a.timestamp));
        for k in 0..e.num {
            let lno = e.lno + k;
            if st.compat {
                let commit = lead.commit(st, widths.commit);
                write!(out, "{commit}\t({who:>10}\t{time:>10}\t{})", lno + 1)?;
            } else {
                let meta = lead.text(st, &widths, e.s_lno + k + 1, lno + 1);
                match age_color.as_deref().or(match k {
                    0 => None,
                    _ => repeated_line_color.as_deref(),
                }) {
                    Some(c) => write!(out, "{c}{meta}\x1b[m")?,
                    None => out.write_all(meta.as_bytes())?,
                }
            }
            out.write_all(plain[lno])?;
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}

pub(super) fn write_stats(out: &mut impl Write, eng: &Engine<'_>) -> CliResult<()> {
    writeln!(out, "num read blob: {}", 1 + 2 * eng.patches)?;
    writeln!(out, "num get patch: {}", eng.patches)?;
    writeln!(out, "num commits: {}", eng.patches)?;
    Ok(())
}

fn write_info(
    out: &mut impl Write,
    eng: &mut Engine<'_>,
    oc: Oid,
    mailmap: &Mailmap,
) -> CliResult<()> {
    let fake = Some(oc) == eng.fake;
    let is_boundary = eng.boundary.contains(&oc);
    let c = eng.commit(oc)?;
    let map = |s: &Signature| -> (String, String) {
        if fake {
            (s.name.clone(), s.email.clone())
        } else {
            mailmap.map(&s.name, &s.email)
        }
    };
    let (an, ae) = map(&c.author);
    let (cn, ce) = map(&c.committer);
    writeln!(out, "author {an}")?;
    writeln!(out, "author-mail <{ae}>")?;
    writeln!(out, "author-time {}", c.author.timestamp)?;
    writeln!(out, "author-tz {}", c.author.timezone)?;
    writeln!(out, "committer {cn}")?;
    writeln!(out, "committer-mail <{ce}>")?;
    writeln!(out, "committer-time {}", c.committer.timestamp)?;
    writeln!(out, "committer-tz {}", c.committer.timezone)?;
    writeln!(out, "summary {}", subject_line(&c.message))?;
    if is_boundary {
        writeln!(out, "boundary")?;
    }
    Ok(())
}

fn write_filename_info(out: &mut impl Write, eng: &Engine<'_>, origin: usize) -> CliResult<()> {
    let o = &eng.origins[origin];
    if let Some(pv) = o.previous {
        let p = &eng.origins[pv];
        writeln!(out, "previous {} {}", p.commit.to_hex(), p.path)?;
    }
    writeln!(out, "filename {}", o.path)?;
    Ok(())
}
