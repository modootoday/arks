//! What a format shows besides the commit itself: names of refs and names from the mailmap.
//!
//! Cite: <https://git-scm.com/docs/pretty-formats> (behaviour, not code).

use super::Pretty;
use crate::cmd::mailmap::Mailmap;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::HashMap;

/// Loaded once for a command, and only when its format asks for it.
#[derive(Default)]
pub(crate) struct Names {
    pub(crate) refs: Option<HashMap<Oid, Vec<String>>>,
    pub(crate) mailmap: Option<Mailmap>,
    /// Least length of a short id, where the command has one of its own.
    pub(crate) abbrev: Option<usize>,
}

impl Names {
    pub(crate) fn load(repo: &Repository, pretty: &Pretty) -> CliResult<Self> {
        let refs = shows_refs(pretty)
            .then(|| crate::cmd::log_cmd::decoration_labels(repo))
            .transpose()?;
        let mailmap = shows_mapped_names(pretty).then(|| {
            let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
            Mailmap::load(repo, &cfg)
        });
        Ok(Names {
            refs,
            mailmap,
            abbrev: None,
        })
    }
}

/// `%d` and `%D`, also as `%+d` and the like.
pub(crate) fn shows_refs(pretty: &Pretty) -> bool {
    format_of(pretty).is_some_and(asks_for_refs)
}

pub(crate) fn asks_for_refs(format: &str) -> bool {
    holds(format, &["d", "D"])
}

/// `%aN`, `%aE`, `%cN` and `%cE`, also as `%+aN` and the like.
pub(crate) fn shows_mapped_names(pretty: &Pretty) -> bool {
    format_of(pretty).is_some_and(|format| holds(format, &["aN", "aE", "cN", "cE"]))
}

fn format_of(pretty: &Pretty) -> Option<&str> {
    match pretty {
        Pretty::Format(format) | Pretty::TFormat(format) => Some(format),
        _ => None,
    }
}

fn holds(format: &str, wanted: &[&str]) -> bool {
    format.split('%').skip(1).any(|rest| {
        let rest = rest.trim_start_matches(['+', '-', ' ']);
        wanted.iter().any(|name| rest.starts_with(name))
    })
}
