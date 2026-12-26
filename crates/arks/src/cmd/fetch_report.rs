//! What a fetch says about its refs, and what it leaves in `FETCH_HEAD`.
//!
//! Cite: <https://git-scm.com/docs/git-fetch> (OUTPUT).

use crate::cmd::fetch_refs::Failed;
use crate::cmd::remote_local::{LocalFetchOpts, display_url, short_ref};
use crate::cmd::shared::abbrev_hex;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::fs;
use std::io::Write as _;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Origin {
    Spec,
    Tag,
    Opportunistic,
}

#[derive(Clone)]
pub(crate) struct Entry {
    pub src: String,
    pub oid: Oid,
    pub dst: Option<String>,
    pub force: bool,
    pub merge: bool,
    pub origin: Origin,
}

/// What becomes of one ref.
pub(crate) enum Outcome {
    FetchHeadOnly,
    UpToDate,
    New,
    FastForward(Oid),
    Forced(Oid),
    TagUpdate(Oid),
    Rejected(Option<Oid>, &'static str),
}

/// git's ref-column width: at least 10, widened to the longest source name.
fn refcol(names: impl Iterator<Item = usize>) -> usize {
    names.fold(10, usize::max)
}

pub(crate) fn kind_of(name: &str) -> &'static str {
    if name.starts_with("refs/tags/") {
        "tag"
    } else if name.starts_with("refs/heads/") || name == "HEAD" {
        "branch"
    } else {
        "ref"
    }
}

/// A fetch from `url` whose refs are decided.
pub(crate) struct Report<'a> {
    pub repo: &'a Repository,
    pub url: &'a str,
    pub plan: &'a [Entry],
    pub outcomes: &'a [Outcome],
    pub failed: &'a Failed,
    pub pruned: &'a [(String, Oid)],
    pub dangling: &'a [String],
}

impl Report<'_> {
    pub(crate) fn print(&self, o: &LocalFetchOpts) -> CliResult<()> {
        let Self {
            repo,
            url,
            plan,
            outcomes,
            failed,
            pruned,
            dangling,
        } = *self;
        let rejected = outcomes.iter().any(|x| matches!(x, Outcome::Rejected(..)));
        let width = refcol(
            plan.iter()
                .map(|e| short_ref(&e.src).len())
                .chain(std::iter::once(6).filter(|_| !pruned.is_empty())),
        );
        // git 2.56.1 does not align the words of the lines when a ref is rejected.
        let words = if rejected { 0 } else { 17 };
        let mut lines: Vec<String> = Vec::new();
        let mut porcelain: Vec<String> = Vec::new();
        let zero = "0".repeat(plan.first().map_or(40, |e| e.oid.to_hex().len()));
        for (n, oid) in pruned {
            lines.push(format!(
                " - {:<17} {:<width$} -> {}",
                "[deleted]",
                "(none)",
                short_ref(n)
            ));
            porcelain.push(format!("- {} {zero} {n}", oid.to_hex()));
        }
        lines.extend(dangling.iter().map(|line| format!("   {line}")));
        for (e, out) in plan.iter().zip(outcomes) {
            let s = short_ref(&e.src);
            let d = e.dst.as_deref().map(short_ref).unwrap_or("FETCH_HEAD");
            let hex = |x: &Oid| abbrev_hex(repo, x, 7);
            let (mut flag, summary, mut suffix, mut pflag, old): (
                char,
                String,
                &str,
                char,
                Option<Oid>,
            ) = match out {
                Outcome::FetchHeadOnly => {
                    let k = match kind_of(&e.src) {
                        "ref" => "",
                        k => k,
                    };
                    lines.push(format!(
                        " * {k:<words$} {:<width$} -> FETCH_HEAD",
                        if e.src == "HEAD" { "HEAD" } else { s }
                    ));
                    continue;
                }
                Outcome::UpToDate => {
                    if o.verbose {
                        lines.push(format!(" = {:<words$} {s:<width$} -> {d}", "[up to date]"));
                    }
                    continue;
                }
                Outcome::New => {
                    let what = match e.dst.as_deref() {
                        Some(x) if x.starts_with("refs/tags/") => "[new tag]",
                        Some(x)
                            if x.starts_with("refs/heads/") && e.src.starts_with("refs/heads/") =>
                        {
                            "[new branch]"
                        }
                        Some(x)
                            if x.starts_with("refs/remotes/")
                                || x.starts_with("refs/prefetch/") =>
                        {
                            if e.src.starts_with("refs/heads/") {
                                "[new branch]"
                            } else {
                                "[new ref]"
                            }
                        }
                        Some(_) if e.src.starts_with("refs/heads/") => "[new branch]",
                        _ => "[new ref]",
                    };
                    ('*', what.to_string(), "", '*', None)
                }
                Outcome::FastForward(old) => (
                    ' ',
                    format!("{}..{}", hex(old), hex(&e.oid)),
                    "",
                    ' ',
                    Some(*old),
                ),
                Outcome::Forced(old) => (
                    '+',
                    format!("{}...{}", hex(old), hex(&e.oid)),
                    "  (forced update)",
                    '+',
                    Some(*old),
                ),
                Outcome::TagUpdate(old) => ('t', "[tag update]".into(), "", 't', Some(*old)),
                Outcome::Rejected(old, why) => {
                    lines.push(format!(
                        " ! {:<words$} {s:<width$} -> {d}  ({why})",
                        "[rejected]"
                    ));
                    porcelain.push(format!(
                        "! {} {} {}",
                        old.map(|x| x.to_hex()).unwrap_or_else(|| zero.clone()),
                        e.oid.to_hex(),
                        e.dst.as_deref().unwrap_or("")
                    ));
                    continue;
                }
            };
            if let Some(why) = e.dst.as_ref().and_then(|name| failed.get(name)) {
                (flag, suffix, pflag) = ('!', "  (unable to update local ref)", '!');
                if o.porcelain || o.quiet {
                    eprintln!("error: {why}");
                } else {
                    lines.push(format!("error: {why}"));
                }
            }
            lines.push(format!(
                " {flag} {summary:<words$} {s:<width$} -> {d}{suffix}"
            ));
            porcelain.push(format!(
                "{pflag} {} {} {}",
                old.map(|x| x.to_hex()).unwrap_or_else(|| zero.clone()),
                e.oid.to_hex(),
                e.dst.as_deref().unwrap_or("")
            ));
        }
        if o.porcelain {
            let mut out = std::io::stdout().lock();
            for l in &porcelain {
                writeln!(out, "{l}")?;
            }
            for l in dangling.iter().filter(|_| !o.quiet) {
                eprintln!("   {l}");
            }
        } else if !o.quiet && !lines.is_empty() {
            eprintln!("From {}", display_url(url));
            for l in &lines {
                eprintln!("{l}");
            }
        }
        Ok(())
    }

    /// The entries for the merge first, then the rest.
    pub(crate) fn write_fetch_head(&self, append: bool) -> CliResult<()> {
        let Self {
            repo, url, plan, ..
        } = *self;
        let shown = display_url(url);
        let mut body = String::new();
        for pass in [true, false] {
            for e in plan
                .iter()
                .filter(|e| e.origin != Origin::Opportunistic && e.merge == pass)
            {
                let tracking = e.src.strip_prefix("refs/remotes/");
                let label = match (kind_of(&e.src), tracking) {
                    _ if e.src == "HEAD" => String::new(),
                    (_, Some(b)) => format!("remote-tracking branch '{b}' of "),
                    ("ref", _) => format!("'{}' of ", e.src),
                    (k, _) => format!("{k} '{}' of ", short_ref(&e.src)),
                };
                let tag = if e.merge { "" } else { "not-for-merge" };
                body.push_str(&format!("{}\t{tag}\t{label}{shown}\n", e.oid.to_hex()));
            }
        }
        let path = repo.git_dir().join("FETCH_HEAD");
        if append {
            let mut f = fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&path)?;
            f.write_all(body.as_bytes())?;
        } else {
            fs::write(&path, body)?;
        }
        Ok(())
    }
}
