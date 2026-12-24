//! `commit --author` and `--date` (git-commit(1)).

use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_object::Signature;
use arks_repo::Repository;

/// What the command line says about the author.
pub(super) struct GivenAuthor {
    who: Option<(String, String)>,
    when: Option<(i64, String)>,
}

impl GivenAuthor {
    pub(super) fn read(author: Option<&str>, date: Option<&str>) -> CliResult<Self> {
        let who = match author {
            Some(spec) => Some(author_from_arg(&open_repo()?, spec)?),
            None => None,
        };
        let when = match date {
            Some(date) => Some(
                crate::cmd::date_text::author_date(date)
                    .map_err(|text| CliError::fatal(format!("invalid date format: {text}")))?,
            ),
            None => None,
        };
        Ok(Self { who, when })
    }

    pub(super) fn apply(self, author: &mut Signature) {
        if let Some((name, email)) = self.who {
            author.name = name;
            author.email = email;
        }
        if let Some((timestamp, timezone)) = self.when {
            author.timestamp = timestamp;
            author.timezone = timezone;
        }
    }
}

/// `--author=<author>`: `Name <email>`, or a pattern matched against the
/// authors of commits reachable from HEAD (first match wins).
pub(crate) fn author_from_arg(repo: &Repository, spec: &str) -> CliResult<(String, String)> {
    if let Some((n, rest)) = spec.split_once('<')
        && let Some(e) = rest.strip_suffix('>')
    {
        return Ok((n.trim().to_string(), e.trim().to_string()));
    }
    if let Ok(head) = repo.head_oid() {
        let mut queue = vec![head];
        let mut seen = std::collections::HashSet::new();
        while let Some(o) = queue.pop() {
            if !seen.insert(o) {
                continue;
            }
            let c = crate::cmd::log_format::read_commit(repo, &o)?;
            let ident = format!("{} <{}>", c.author.name, c.author.email);
            if ident.contains(spec) {
                return Ok((c.author.name.clone(), c.author.email.clone()));
            }
            queue.extend(c.parents.iter().rev().copied());
        }
    }
    Err(CliError::fatal(format!(
        "--author '{spec}' is not 'Name <email>' and matches no existing author"
    )))
}
