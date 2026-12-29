//! `.git/SQUASH_MSG`: the commits that `merge --squash` and `pull --squash` bring in.
//!
//! Git behaviour: git-merge(1), `--squash`, <https://git-scm.com/docs/git-merge>, and runs of
//! git 2.43.0 and 2.56.1: the list has the form and the order of `git log <head>..`.

use crate::cmd::log_format::{default_date, walk};
use crate::cmd::shared::abbrev_hex;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;

/// Write the commits of `heads` that `head` does not have, the newest first.
pub(super) fn write(repo: &Repository, head: &Oid, heads: &[Oid]) -> CliResult<()> {
    let mut text = String::from("Squashed commit of the following:\n");
    for (oid, commit) in walk(repo, heads, &[*head], false)? {
        text.push_str(&format!("\ncommit {}\n", oid.to_hex()));
        if commit.parents.len() > 1 {
            let parents = commit.parents.iter().map(|p| abbrev_hex(repo, p, 7));
            let parents: Vec<_> = parents.collect();
            text.push_str(&format!("Merge: {}\n", parents.join(" ")));
        }
        let author = &commit.author;
        text.push_str(&format!("Author: {} <{}>\n", author.name, author.email));
        text.push_str(&format!("Date:   {}\n\n", default_date(author)));
        for line in commit.message.trim_end_matches('\n').lines() {
            text.push_str(&format!("    {line}\n"));
        }
    }
    std::fs::write(repo.git_dir().join("SQUASH_MSG"), text)?;
    Ok(())
}
