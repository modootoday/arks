//! History summaries (shortlog) and reflog command.

use crate::error::{CliError, CliResult};
use crate::reflog::{resolve_reflog_name, show_reflog};
use crate::util::{open_repo, open_repo_optional};
use std::collections::BTreeMap;
use std::io::Write;

/// One `--group` key.
#[derive(Clone)]
enum Group {
    Author,
    Committer,
    Trailer(String),
    Format(String),
}

/// git's `strbuf_add_wrapped_text`: greedy word fill to `width`, the first
/// line indented by `i1` and the rest by `i2`.
fn wrap(text: &[u8], width: usize, i1: usize, i2: usize) -> Vec<u8> {
    let mut out = Vec::new();
    let mut line = vec![b' '; i1];
    let mut col = i1;
    let mut first_word = true;
    let words = text.split(u8::is_ascii_whitespace);
    for w in words.filter(|w| !w.is_empty()) {
        if !first_word && width > 0 && col + 1 + w.len() > width {
            out.extend_from_slice(&line);
            out.push(b'\n');
            line = vec![b' '; i2];
            col = i2;
            first_word = true;
        }
        if !first_word {
            line.push(b' ');
            col += 1;
        }
        line.extend_from_slice(w);
        col += w.len();
        first_word = false;
    }
    out.extend_from_slice(&line);
    out.push(b'\n');
    out
}

/// What is before the first NUL.
fn before_nul(text: &[u8]) -> &[u8] {
    text.split(|b| *b == 0).next().unwrap_or_default()
}

/// The first paragraph of `text` as one line, without a `[PATCH...]` before
/// it. A commit without any text is `<none>`.
fn one_line(text: &[u8]) -> Vec<u8> {
    if text.is_empty() {
        return b"<none>".to_vec();
    }
    let is_space = |b: &u8| matches!(b, b' ' | b'\t' | b'\n' | b'\r');
    let text = before_nul(text);
    let start = text.iter().position(|b| !is_space(b));
    let mut text = &text[start.unwrap_or(text.len())..];
    if text.starts_with(b"[PATCH") {
        let end = text.iter().position(|b| matches!(b, b']' | b'\n'));
        if let Some(end) = end.filter(|at| text[*at] == b']') {
            text = &text[end + 1..];
        }
    }
    let mut line = Vec::new();
    for part in text.split(|b| *b == b'\n') {
        let Some(last) = part.iter().rposition(|b| !is_space(b)) else {
            break;
        };
        let part = &part[..=last];
        if line.is_empty() {
            let first = part.iter().position(|b| !is_space(b)).unwrap_or(0);
            line.extend_from_slice(&part[first..]);
        } else {
            line.push(b' ');
            line.extend_from_slice(part);
        }
    }
    line
}

/// `shortlog` of the output of `git log` on the standard input. An empty one has no commits.
fn shortlog_of_stdin() -> CliResult<()> {
    let mut log = Vec::new();
    std::io::Read::read_to_end(&mut std::io::stdin(), &mut log)?;
    if log.trim_ascii().is_empty() {
        return Ok(());
    }
    Err(CliError::NotImplemented(
        "shortlog: summarising log text from stdin is not implemented".into(),
    ))
}

pub fn cmd_shortlog(args: &[String]) -> CliResult<()> {
    // Summary per author (or `--group` key) of the commits the revision
    // arguments select: `-s`, `-n`, `-e`, `-c`, `-w`, `--format`, mailmap.
    // Cite: https://git-scm.com/docs/git-shortlog
    use crate::cmd::diffcore::options::Args;
    use crate::cmd::log_format::Pretty;
    use crate::cmd::revwalk::RevOpts;
    let args = crate::util::split_short_bundles(args, "snec", "");
    let (mut summary, mut numbered, mut email) = (false, false, false);
    let mut groups: Vec<Group> = Vec::new();
    let mut wrap_opt: Option<(usize, usize, usize)> = None;
    let mut formats: Vec<String> = Vec::new();
    let mut rev = RevOpts::default();
    let (head, paths): (Vec<String>, Vec<String>) = match args.iter().position(|a| a == "--") {
        Some(i) => (args[..i].to_vec(), args[i + 1..].to_vec()),
        None => (args.clone(), Vec::new()),
    };
    let mut a = Args::new(&head);
    while a.i < head.len() {
        let cur = a.cur().to_string();
        match cur.as_str() {
            "-s" | "--summary" => summary = true,
            "--no-summary" => summary = false,
            "-n" | "--numbered" => numbered = true,
            "--no-numbered" => numbered = false,
            "-e" | "--email" => email = true,
            "--no-email" => email = false,
            "-c" | "--committer" => groups.push(Group::Committer),
            "--no-committer" => groups.retain(|g| !matches!(g, Group::Committer)),
            "--no-group" => groups.clear(),
            "-w" => wrap_opt = Some((76, 6, 9)),
            x if x.starts_with("-w") => {
                let nums: Vec<usize> = x[2..]
                    .split(',')
                    .map(|n| n.parse::<usize>())
                    .collect::<Result<_, _>>()
                    .map_err(|_| CliError::Exit(129, format!("error: bad -w argument: {x}")))?;
                let d = (76, 6, 9);
                wrap_opt = Some((
                    *nums.first().unwrap_or(&d.0),
                    *nums.get(1).unwrap_or(&d.1),
                    *nums.get(2).unwrap_or(&d.2),
                ));
            }
            _ => {
                if let Some(v) = a.long_req("--group")? {
                    groups.push(match v.as_str() {
                        x if x.eq_ignore_ascii_case("author") => Group::Author,
                        x if x.eq_ignore_ascii_case("committer") => Group::Committer,
                        x if x.starts_with("trailer:") => Group::Trailer(x[8..].to_string()),
                        x if x.starts_with("format:") => Group::Format(x[7..].to_string()),
                        x if x.contains('%') => Group::Format(x.to_string()),
                        x => {
                            return Err(CliError::Exit(
                                129,
                                format!("error: unknown group type: {x}"),
                            ));
                        }
                    });
                } else if let Some(v) = a.long_req("--format")?.or(a.long_req("--pretty")?) {
                    formats.push(format!("--format={v}"));
                } else if rev.take(&mut a)? {
                } else if cur.starts_with('-') && cur.len() > 1 {
                    return Err(CliError::NotImplemented(format!(
                        "unsupported option: {cur}"
                    )));
                } else {
                    rev.push_rev(&cur);
                }
            }
        }
        a.i += 1;
    }
    if groups.is_empty() {
        groups.push(Group::Author);
    }
    rev.specs.extend(paths);
    let no_revs = rev.revs.is_empty() && !rev.has_ref_selection() && !rev.stdin;
    let Some(repo) = open_repo_optional()? else {
        // Without a repository there is the log on the standard input.
        return match no_revs && rev.specs.is_empty() {
            true => shortlog_of_stdin(),
            false => Err(CliError::Exit(
                129,
                "error: too many arguments given outside repository".into(),
            )),
        };
    };
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let mut chosen = crate::cmd::pretty::Chosen::none();
    chosen.take(&mut formats, &cfg)?;
    let date = chosen.date().unwrap_or_default();
    let format = match chosen.pretty {
        Some(Pretty::Format(text) | Pretty::TFormat(text)) => Some(text),
        _ => None,
    };
    if no_revs && repo.head_oid().is_err() {
        return Ok(());
    }
    if no_revs && !std::io::IsTerminal::is_terminal(&std::io::stdin()) {
        return shortlog_of_stdin();
    }
    let tips = crate::cmd::revwalk::resolve_tips(&repo, &rev, Some("HEAD"))?;
    let list = crate::cmd::revwalk::walk(&repo, &rev, &tips)?;
    let mailmap = crate::cmd::mailmap::Mailmap::load(&repo, &cfg);
    let grouped = groups.iter().filter_map(|group| match group {
        Group::Format(format) => Some(format),
        _ => None,
    });
    let refs = format
        .iter()
        .chain(grouped)
        .any(|format| crate::cmd::log_format::names::asks_for_refs(format))
        .then(|| crate::cmd::log_cmd::decoration_labels(&repo))
        .transpose()?;
    let mut table: BTreeMap<Vec<u8>, Vec<Vec<u8>>> = BTreeMap::new();
    for w in &list {
        let c = &w.commit;
        let ctx = crate::cmd::log_format::FmtCtx {
            date: date.clone(),
            mark: Some(w.mark()),
            mailmap: Some(&mailmap),
            decorations: refs.as_ref(),
            ..Default::default()
        };
        let ident = |sig: &arks_object::Signature| {
            let (n, e) = mailmap.map(&sig.name, &sig.email);
            if email { format!("{n} <{e}>") } else { n }
        };
        let mut keys: Vec<Vec<u8>> = Vec::new();
        for g in &groups {
            match g {
                Group::Author => keys.push(ident(&c.author).into_bytes()),
                Group::Committer => keys.push(ident(&c.committer).into_bytes()),
                Group::Trailer(t) => {
                    for line in c.message.lines() {
                        if let Some((k, v)) = line.split_once(':')
                            && k.trim().eq_ignore_ascii_case(t)
                        {
                            keys.push(v.trim().as_bytes().to_vec());
                        }
                    }
                }
                Group::Format(f) => {
                    let key = crate::cmd::log_format::expand_ctx(f, &w.oid, c, &ctx);
                    keys.push(before_nul(&key).to_vec());
                }
            }
        }
        let mut seen = std::collections::HashSet::new();
        let line = one_line(&match &format {
            Some(f) => crate::cmd::log_format::expand_ctx(f, &w.oid, c, &ctx),
            None => crate::cmd::log_format::subject_line(&c.message).into_bytes(),
        });
        for k in keys {
            if seen.insert(k.clone()) {
                table.entry(k).or_default().push(line.clone());
            }
        }
    }
    let mut rows: Vec<(Vec<u8>, Vec<Vec<u8>>)> = table.into_iter().collect();
    if numbered {
        rows.sort_by(|a, b| b.1.len().cmp(&a.1.len()).then_with(|| a.0.cmp(&b.0)));
    }
    let mut out = std::io::BufWriter::new(std::io::stdout().lock());
    for (name, subjects) in rows {
        if summary {
            write!(out, "{:6}\t", subjects.len())?;
            out.write_all(&name)?;
            writeln!(out)?;
            continue;
        }
        out.write_all(&name)?;
        writeln!(out, " ({}):", subjects.len())?;
        for s in subjects.iter().rev() {
            match wrap_opt {
                Some((w, i1, i2)) => out.write_all(&wrap(s, w, i1, i2))?,
                None => out.write_all(&[b"      ", &s[..], b"\n"].concat())?,
            }
        }
        writeln!(out)?;
    }
    out.flush()?;
    Ok(())
}

pub fn cmd_reflog(args: &[String]) -> CliResult<()> {
    if args.iter().any(|a| a == "expire") {
        // MISC-014 (M20 Cx-4): reflog expire under contention refuse-closed.
        // Cite: https://git-scm.com/docs/git-reflog
        let repo = open_repo()?;
        if let Err(CliError::Msg(m)) = crate::reflog::refuse_if_reflog_locked(&repo, "HEAD") {
            return Err(CliError::Msg(format!(
                "{m}; MISC-014 — reflog expire under logs lock refuse (no concurrent expire dialect)"
            )));
        }
        return Err(CliError::Msg(
            "reflog expire refused (MISC-014 — concurrent expire vs append contention; coordinate single maintainer; lease ≠ skip)".into(),
        ));
    }
    if args.iter().any(|a| a == "delete" || a == "exists") {
        return Err(CliError::NotImplemented(
            "reflog delete/exists not claimed".into(),
        ));
    }
    let shown = match args.first().map(String::as_str) {
        Some("show") => &args[1..],
        _ => args,
    };
    if let Some(at) = shown.iter().position(|a| a == "--raw-log") {
        // arks only: print the log file as it is.
        let mut rest = shown.to_vec();
        rest.remove(at);
        let name = resolve_reflog_name(&rest)?;
        return show_reflog(&open_repo()?, &name);
    }
    // `reflog show` is `log -g --abbrev-commit --pretty=oneline`.
    let mut log: Vec<String> = ["-g", "--abbrev-commit", "--pretty=oneline"]
        .map(String::from)
        .to_vec();
    log.extend_from_slice(shown);
    crate::cmd::log_cmd::cmd_log(&log)
}
