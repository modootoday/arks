//! What `git add --dry-run` and `--verbose` print.

use arks_index::IndexEntry;

/// Name each path: tracked updates and removals first, then new files, each in path order.
/// New files are named up to the path where the command `stops`.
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
        .filter(|(new, path, _)| !new || stops.is_none_or(|end| path.as_str() < end))
        .collect();
    shown.sort();
    for (_, path, what) in shown {
        println!("{what} '{path}'");
    }
}
