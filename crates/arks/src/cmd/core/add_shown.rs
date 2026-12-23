//! What `git add --dry-run` and `--verbose` print.

use arks_index::IndexEntry;

/// Name each path: tracked updates and removals first, then new files, each in path order.
/// Paths are named up to the one where the command `stops`; with a `/` that is a new one.
pub(super) fn name_paths<'a>(
    entries: &[IndexEntry],
    added: impl Iterator<Item = &'a String>,
    removed: impl Iterator<Item = &'a String>,
    stops: Option<&str>,
) {
    let mut shown: Vec<(bool, &String, &str)> = added
        .map(|path| {
            let new = !crate::cmd::shared::index_contains_path(entries, path);
            (new, path, "add")
        })
        .chain(removed.map(|path| (false, path, "remove")))
        .filter(|(new, path, _)| match stops {
            Some(end) if *new == end.ends_with('/') => path.as_str() < end,
            Some(_) => !new,
            None => true,
        })
        .collect();
    shown.sort();
    for (_, path, what) in shown {
        println!("{what} '{path}'");
    }
}
