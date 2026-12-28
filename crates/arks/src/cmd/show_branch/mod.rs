//! `arks show-branch`: the commits of several branches side by side.
//!
//! One column per branch, one line per commit; a mark in a column says that the branch
//! contains the commit. The list ends at the first commit that all branches contain.
//! Cite: <https://git-scm.com/docs/git-show-branch>; what the page leaves open is written
//! down in `crates/arks/tests/show_branch_oracle.rs` as runs of git 2.43.0.

mod history;
mod options;
mod tips;

use crate::cmd::log_format::read_commit;
use crate::cmd::shared::{abbrev_hex, default_abbrev_len};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_repo::Repository;
use history::History;
use options::{Listing, Naming, Options};
use std::fmt::Write as _;
use std::io::Write as _;
use tips::Tip;
pub(crate) use tips::full_name;

/// The colours of the columns, from the left; the thirteenth column starts again.
const COLUMN_COLOURS: [&str; 12] = [
    "31", "32", "33", "34", "35", "36", "1;31", "1;32", "1;33", "1;34", "1;35", "1;36",
];

pub fn cmd_show_branch(args: &[String]) -> CliResult<()> {
    let repo = open_repo()?;
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let configured = if args.is_empty() {
        cfg.get_all("showbranch.default")
    } else {
        Vec::new()
    };
    let args = if configured.is_empty() {
        args
    } else {
        &configured
    };
    let opts = Options::read(args, &cfg)?;
    let tips = tips::select(&repo, &opts)?;
    if tips.is_empty() {
        eprintln!("No revs to be shown.");
        return Ok(());
    }
    let text = match opts.listing {
        Listing::MergeBases => merge_bases(&repo, &tips)?,
        Listing::Independent => independent(&repo, &tips)?,
        Listing::Names => names_only(&repo, &tips)?,
        Listing::Commits { more } => Table {
            repo: &repo,
            opts: &opts,
            tips: &tips,
        }
        .render(more)?,
    };
    std::io::stdout().write_all(text.as_bytes())?;
    Ok(())
}

/// `--merge-base`: the best commits that all tips contain; exit 1 without one.
fn merge_bases(repo: &Repository, tips: &[Tip]) -> CliResult<String> {
    let bases = History::walk(repo, tips, 0)?.best_common();
    if bases.is_empty() {
        return Err(CliError::silent(1));
    }
    Ok(id_lines(&bases))
}

/// `--independent`: the tips that no other tip contains.
fn independent(repo: &Repository, tips: &[Tip]) -> CliResult<String> {
    let history = History::walk(repo, tips, 0)?;
    let mut alone: Vec<Oid> = Vec::new();
    for tip in tips {
        let covered = tips
            .iter()
            .enumerate()
            .any(|(col, other)| other.commit != tip.commit && history.holds(col, &tip.commit));
        if !covered && !alone.contains(&tip.commit) {
            alone.push(tip.commit);
        }
    }
    Ok(id_lines(&alone))
}

fn id_lines(ids: &[Oid]) -> String {
    ids.iter().map(|id| id.to_hex() + "\n").collect()
}

/// `--list`: the tips with their subjects, the current branch marked.
fn names_only(repo: &Repository, tips: &[Tip]) -> CliResult<String> {
    let mut out = String::new();
    for tip in tips {
        let mark = if tip.current { '*' } else { ' ' };
        let title = tip.title(repo)?;
        let _ = writeln!(out, "{mark} [{}] {title}", tip.name);
    }
    Ok(out)
}

/// The usual output: a head line for every tip, a rule, and the commits.
struct Table<'a> {
    repo: &'a Repository,
    opts: &'a Options,
    tips: &'a [Tip],
}

impl Table<'_> {
    fn render(&self, more: usize) -> CliResult<String> {
        let history = History::walk(self.repo, self.tips, more)?;
        let order = history.ordered(self.opts.by_date);
        let names = history.names(self.tips, &order);
        // With several tips of the current branch the last one carries its mark.
        let current = self.tips.iter().rposition(|t| t.current);
        let single = self.tips.len() == 1;
        let mut out = if single { String::new() } else { self.head()? };
        let mut left = more;
        let mut met = false;
        for id in &order {
            let common = history.is_common(id);
            if !single && !common && self.hidden(&history, id) {
                continue;
            }
            if met {
                if left == 0 {
                    break;
                }
                left -= 1;
            }
            met |= common;
            if !single {
                out += &self.marks(&history, id, current);
                out.push(' ');
            }
            match self.opts.naming {
                Naming::Off => {}
                Naming::Ids => {
                    let id = abbrev_hex(self.repo, id, default_abbrev_len(self.repo));
                    let _ = write!(out, "[{id}] ");
                }
                Naming::FromTips => {
                    if let Some(name) = names.get(id) {
                        let _ = write!(out, "[{name}] ");
                    }
                }
            }
            out += &subject(self.repo, id)?;
            out.push('\n');
        }
        Ok(out)
    }

    /// One line per tip, each a column further to the right, and the rule below them.
    fn head(&self) -> CliResult<String> {
        let mut out = String::new();
        for (col, tip) in self.tips.iter().enumerate() {
            let mark = self.mark(col, if tip.current { '*' } else { '!' });
            let title = tip.title(self.repo)?;
            let _ = writeln!(out, "{}{mark} [{}] {title}", " ".repeat(col), tip.name);
        }
        out += &"-".repeat(self.tips.len());
        out.push('\n');
        Ok(out)
    }

    /// A commit that not all tips contain is left out when the options say so: with
    /// `--topics` what the first tip has, without `--sparse` a merge that only one tip has.
    fn hidden(&self, history: &History, id: &Oid) -> bool {
        (self.opts.topics && history.holds(0, id))
            || (!self.opts.sparse
                && history.is_merge(id)
                && history.holders(id) == 1
                && self.tips.iter().all(|t| t.commit != *id))
    }

    fn marks(&self, history: &History, id: &Oid, current: Option<usize>) -> String {
        (0..self.tips.len())
            .map(|col| {
                if !history.holds(col, id) {
                    " ".to_string()
                } else if history.is_merge(id) {
                    self.mark(col, '-')
                } else if Some(col) == current {
                    self.mark(col, '*')
                } else {
                    self.mark(col, '+')
                }
            })
            .collect()
    }

    fn mark(&self, col: usize, sign: char) -> String {
        if self.opts.colour {
            let code = COLUMN_COLOURS[col % COLUMN_COLOURS.len()];
            format!("\x1b[{code}m{sign}\x1b[m")
        } else {
            sign.to_string()
        }
    }
}

/// The first paragraph of the message on one line, without the `[PATCH] ` that a mailed
/// patch carries.
fn subject(repo: &Repository, id: &Oid) -> CliResult<String> {
    let commit = read_commit(repo, id)?;
    let line = commit
        .message
        .lines()
        .map(str::trim_end)
        .skip_while(|l| l.is_empty())
        .take_while(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    Ok(match line.strip_prefix("[PATCH] ") {
        Some(rest) => rest.to_string(),
        None => line,
    })
}
