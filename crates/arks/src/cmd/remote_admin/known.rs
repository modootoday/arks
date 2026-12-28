//! The remotes that `remote` knows, and their URLs.

use arks_config::{ConfigScope, ConfigSet};
use arks_net::rewrite_url_instead_of_from_config;
use std::collections::BTreeSet;

/// The name of the remote to which the setting `key` belongs.
fn of_setting(key: &str) -> Option<&str> {
    let (name, _) = key.strip_prefix("remote.")?.rsplit_once('.')?;
    Some(name)
}

/// Whether a file of the repository has a setting of the remote `name`. Measured: a remote of
/// another file or of the command line is none that `remote` changes.
pub(super) fn is_known(cfg: &ConfigSet, name: &str) -> bool {
    let of_repository = |scope| matches!(scope, ConfigScope::Local | ConfigScope::Worktree);
    cfg.entries()
        .iter()
        .any(|entry| of_repository(entry.scope) && of_setting(&entry.key) == Some(name))
}

/// The names of all remotes in order.
pub(super) fn remote_names(cfg: &ConfigSet) -> BTreeSet<String> {
    let names = cfg.entries().iter().filter_map(|e| of_setting(&e.key));
    names.map(String::from).collect()
}

/// Why no remote can be called `name` beside those that are there: the refs of one would lie
/// among the refs of the other.
pub(super) fn overlapping(cfg: &ConfigSet, name: &str) -> Option<String> {
    let below = |inner: &str, outer: &str| {
        let rest = inner.strip_prefix(outer);
        rest.is_some_and(|rest| rest.starts_with('/'))
    };
    remote_names(cfg).into_iter().find_map(|other| {
        let how = match () {
            () if below(name, &other) => "subset",
            () if below(&other, name) => "superset",
            () => return None,
        };
        Some(format!(
            "remote name '{name}' is a {how} of existing remote '{other}'"
        ))
    })
}

/// The URLs from which `fetch` reads, as `url.<base>.insteadOf` makes them.
pub(super) fn fetch_urls(cfg: &ConfigSet, name: &str) -> Vec<String> {
    urls(cfg, name, "url", false)
}

/// The URLs to which `push` writes.
pub(super) fn push_urls(cfg: &ConfigSet, name: &str) -> Vec<String> {
    let own = urls(cfg, name, "pushurl", false);
    match own.is_empty() {
        true => urls(cfg, name, "url", true),
        false => own,
    }
}

fn urls(cfg: &ConfigSet, name: &str, key: &str, for_push: bool) -> Vec<String> {
    let written = cfg.get_all(&format!("remote.{name}.{key}"));
    let used = |url: &String| rewrite_url_instead_of_from_config(cfg, url, for_push);
    written.iter().map(used).collect()
}
