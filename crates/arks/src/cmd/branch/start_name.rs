//! The name of the start in `checkout --track <remote>/<branch>` and `checkout -b <new> <start>`.
//!
//! Primary: <https://git-scm.com/docs/git-checkout>, `--track`; <https://git-scm.com/docs/gitrevisions>.

use crate::cmd::fetch::remote_names;
use crate::cmd::remote_local::parse_refspec;
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_refs::RefTarget;
use arks_repo::Repository;

/// The branch in `<remote>/<branch>`, which can have `refs/` and then `remotes/` in front.
pub(super) fn branch_after_remote(start: &str) -> Option<&str> {
    let start = start.strip_prefix("refs/").unwrap_or(start);
    let start = start.strip_prefix("remotes/").unwrap_or(start);
    let (_, name) = start.split_once('/')?;
    (!name.is_empty()).then_some(name)
}

/// The full name of the ref that `start` means, with the branch for `HEAD`. What is no ref stays
/// as it is.
pub(super) fn full_start(repo: &Repository, start: &str) -> String {
    if matches!(start, "HEAD" | "@") {
        return match repo.head_target() {
            Ok(RefTarget::Symbolic(name)) => name,
            _ => "HEAD".to_string(),
        };
    }
    let below = ["refs/", "refs/heads/", "refs/remotes/", "refs/tags/"];
    let full = start.starts_with("refs/").then(|| start.to_string());
    full.into_iter()
        .chain(below.iter().map(|prefix| format!("{prefix}{start}")))
        .find(|full| repo.refs().resolve(full).is_ok())
        .unwrap_or_else(|| start.to_string())
}

/// `branch.<name>.remote` and `branch.<name>.merge` for a branch that follows `start`, and the
/// short name for the user.
pub(super) fn upstream_of(repo: &Repository, start: &str) -> CliResult<(String, String, String)> {
    let full = full_start(repo, start);
    let known = repo.refs().resolve(&full).is_ok();
    if let Some(name) = full.strip_prefix("refs/heads/").filter(|_| known) {
        return Ok((".".to_string(), full.clone(), name.to_string()));
    }
    if let Some((remote, merge)) = fetched_from(repo, &full).filter(|_| known) {
        let shown = format!("{remote}/{}", merge.trim_start_matches("refs/heads/"));
        return Ok((remote, merge, shown));
    }
    let Some(tracking) = full.strip_prefix("refs/remotes/").filter(|_| known) else {
        return Err(CliError::fatal(format!(
            "cannot set up tracking information; starting point '{start}' is not a branch"
        )));
    };
    let (remote, name) = tracking
        .split_once('/')
        .ok_or_else(|| CliError::fatal(format!("not a valid upstream: {start}")))?;
    let merge = format!("refs/heads/{name}");
    Ok((remote.to_string(), merge, tracking.to_string()))
}

/// Whether a new branch at `full` follows it without being asked to.
pub(super) fn is_of_a_remote(repo: &Repository, full: &str) -> bool {
    let is_local = full == "HEAD" || full.starts_with("refs/heads/");
    !is_local && (full.starts_with("refs/remotes/") || fetched_from(repo, full).is_some())
}

/// The remote and its ref for which `full` is written, by `remote.<name>.fetch`.
fn fetched_from(repo: &Repository, full: &str) -> Option<(String, String)> {
    let config = ConfigSet::load(Some(repo.common_dir()));
    remote_names(&config).into_iter().find_map(|remote| {
        let specs = config.get_all(&format!("remote.{remote}.fetch"));
        let mut specs = specs.iter().map(|spec| parse_refspec(spec));
        let source = specs.find_map(|spec| match spec.dst.as_deref() == Some(full) {
            true => Some(spec.src),
            false => spec.map_dst(full),
        })?;
        Some((remote, source))
    })
}
