//! The modes of the files that a mail changes.
//!
//! Cite: <https://git-scm.com/docs/git-apply> (`--index`),
//! <https://git-scm.com/docs/diff-generate-patch>.

use arks_index::Index;
use arks_object::FilePatch;
use std::collections::HashMap;

/// By name, the mode of a file.
pub(super) type Modes = HashMap<String, u32>;

/// The mode of each file that `files` writes, on top of `index`: the one of the mail, or else the
/// one that the file has. A name is left out when it is something else than a file before the
/// mail or after it.
pub(super) fn after(files: &[FilePatch], index: &Index) -> Modes {
    let before: HashMap<&str, u32> = index
        .entries
        .iter()
        .map(|entry| (entry.path.as_str(), entry.mode))
        .collect();
    let is_file = |mode: &u32| matches!(mode, 0o100_644 | 0o100_755);
    let written = files.iter().filter_map(|file| {
        let new = file.new_path.as_ref()?;
        let old = file.old_path.as_deref();
        let old = old.and_then(|old| before.get(old)).copied();
        let mode = stored(file.new_mode.or(old).unwrap_or(0o100_644));
        let has_files = old.iter().chain([&mode]).all(is_file);
        has_files.then(|| (new.clone(), mode))
    });
    written.collect()
}

/// `mode` as a commit has it. A mail of another program can name any mode of a file: whether its
/// owner may execute it is what counts.
fn stored(mode: u32) -> u32 {
    match (mode & 0o170_000, mode & 0o100) {
        (0o100_000, 0) => 0o100_644,
        (0o100_000, _) => 0o100_755,
        _ => mode,
    }
}

/// Whether the mail changes the mode of `path`, which keeps its name.
pub(super) fn is_changed(path: &str, after: &Modes, index: &Index) -> bool {
    let mut entries = index.entries.iter();
    let old = entries.find(|entry| entry.path == path);
    old.is_some_and(|old| after.get(path).is_some_and(|mode| *mode != old.mode))
}
