//! The branches that `fetch` and `pull` take when the command line names none.

use crate::cmd::remote_local::FetchSource;

/// `branch.<name>.merge` of the current branch, when its remote is the one to fetch from. The
/// remote may be a path, and `.` is this repository.
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-branchnameremote>.
pub(super) fn configured_upstreams(
    cfg: &arks_config::ConfigSet,
    current: Option<&str>,
    source: &FetchSource,
) -> Vec<String> {
    let Some(branch) = current.and_then(|b| b.strip_prefix("refs/heads/")) else {
        return Vec::new();
    };
    let remote = cfg.get(&format!("branch.{branch}.remote"));
    let is_source = remote.is_some_and(|r| Some(&r) == source.name.as_ref() || r == source.url);
    match is_source {
        true => cfg.get_all(&format!("branch.{branch}.merge")),
        false => Vec::new(),
    }
}
