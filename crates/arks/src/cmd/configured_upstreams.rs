//! The branches that `fetch` and `pull` take when the command line names none.

use crate::cmd::fetch_report::{Entry, Origin};
use crate::cmd::remote_local::{FetchSource, dwim, parse_refspec};
use arks_oid::Oid;

/// `branch.<name>.merge` of the current branch, when its remote is the one to fetch from. The
/// remote may be a path, and `.` is this repository.
/// Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-branchnameremote>.
fn configured_upstreams(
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

/// What a fetch without refspecs on the command line marks for the merge.
///
/// Cite: <https://git-scm.com/docs/git-pull> (DEFAULT BEHAVIOUR),
/// <https://git-scm.com/docs/git-config> (`branch.<name>.merge`).
pub(super) struct ForMerge {
    /// Each value of `branch.<name>.merge`, as the remote names the ref.
    pub names: Vec<String>,
    /// The branch names none: the first refspec counts, when it is no pattern.
    pub first: bool,
}

impl ForMerge {
    pub(super) fn of(
        cfg: &arks_config::ConfigSet,
        current: Option<&str>,
        source: &FetchSource,
        remote_refs: &[(String, Oid)],
    ) -> Self {
        let in_full = |name: String| match dwim(&name, remote_refs) {
            Some((full, _)) => full.clone(),
            None => name,
        };
        let names = configured_upstreams(cfg, current, source);
        Self {
            names: names.into_iter().map(in_full).collect(),
            first: names_no_upstream(cfg, current),
        }
    }

    /// The refs to merge that no refspec has fetched.
    pub(super) fn not_in(&self, plan: &[Entry], remote_refs: &[(String, Oid)]) -> Vec<Entry> {
        let names = self.names.iter();
        let missing = names.filter(|name| plan.iter().all(|entry| entry.src != **name));
        missing
            .filter_map(|name| remote_refs.iter().find(|(full, _)| full == name))
            .map(|(src, oid)| Entry {
                src: src.clone(),
                oid: *oid,
                dst: None,
                force: false,
                merge: true,
                origin: Origin::Spec,
            })
            .collect()
    }
}

/// Whether `current` has no `branch.<name>.merge`, or no branch is checked out.
fn names_no_upstream(cfg: &arks_config::ConfigSet, current: Option<&str>) -> bool {
    let branch = current.and_then(|b| b.strip_prefix("refs/heads/"));
    branch.is_none_or(|b| cfg.get(&format!("branch.{b}.merge")).is_none())
}

/// The branches of `remote`, by their short names, that are for the merge after a fetch over a
/// network without refspecs on the command line.
pub(super) fn merged_from(
    cfg: &arks_config::ConfigSet,
    current: Option<&str>,
    remote: &str,
) -> Vec<String> {
    let names = if names_no_upstream(cfg, current) {
        let first = cfg
            .get_all(&format!("remote.{remote}.fetch"))
            .into_iter()
            .next();
        let first = first.map(|spec| parse_refspec(&spec));
        first
            .filter(|spec| !spec.negative && !spec.is_glob())
            .map(|spec| spec.src)
            .into_iter()
            .collect()
    } else {
        let source = FetchSource {
            name: Some(remote.to_string()),
            ..Default::default()
        };
        configured_upstreams(cfg, current, &source)
    };
    let short = |name: &String| name.trim_start_matches("refs/heads/").to_string();
    names.iter().map(short).collect()
}
