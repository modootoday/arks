//! The `merge` attribute of gitattributes(5): which driver merges the content
//! of a path that both sides changed.
//!
//! Built-in drivers `text` (default), `binary` and `union`, plus custom
//! drivers defined by `merge.<name>.driver`. Cite:
//! <https://git-scm.com/docs/gitattributes#_performing_a_three_way_merge>.

use crate::cmd::attr::{AttrValue, Attributes};
use crate::cmd::merge_engine::{Favor, MergeLabels, merge_text, merge_text_with};
use crate::error::{CliError, CliResult};
use arks_repo::Repository;
use std::fs;
use std::path::Path;
use std::process::Stdio;

/// How the content of one path is merged.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Driver {
    /// Line-level three-way merge; binary content is treated as `Binary`.
    Text,
    /// Keep our version and report a conflict.
    Binary,
    /// Line-level merge that keeps both sides of a conflicting hunk.
    Union,
    /// `merge.<name>.driver`: the command line with its placeholders.
    Custom(String),
}

/// The driver gitattributes selects for `path`. Without a work tree, or
/// when the named driver has no `merge.<name>.driver`, the default applies.
fn driver_for(repo: &Repository, path: &str) -> Driver {
    let Some(work) = repo.work_tree() else {
        return Driver::Text;
    };
    let attrs = Attributes::load(work, repo.common_dir(), path).for_path(path);
    match attrs.get("merge") {
        Some(AttrValue::Unset) => Driver::Binary,
        Some(AttrValue::Value(name)) => match name.as_str() {
            "text" => Driver::Text,
            "binary" => Driver::Binary,
            "union" => Driver::Union,
            name => arks_config::ConfigSet::load(Some(repo.common_dir()))
                .get(&format!("merge.{name}.driver"))
                .filter(|c| !c.trim().is_empty())
                .map_or(Driver::Text, Driver::Custom),
        },
        _ => Driver::Text,
    }
}

/// The merged content of one path.
pub(crate) struct MergedContent {
    /// The result; our version when a binary file conflicts.
    pub bytes: Vec<u8>,
    pub conflict: bool,
    /// The conflict is in a file that is not merged line by line (a NUL byte, or
    /// `binary` / `-merge` in gitattributes).
    pub binary: bool,
    /// Both sides changed the content, so it was merged (git prints `Auto-merging`).
    pub merged: bool,
}

/// The usual number of characters in a conflict marker.
pub(crate) const MARKER: usize = 7;

/// Merge three versions of the file at `path`, without `base` when both sides added it.
/// Content that one side left alone is taken from the other. Otherwise the `merge`
/// attribute picks the driver (gitattributes(5)); a binary file keeps our version and
/// conflicts.
pub(crate) fn merge_content(
    repo: &Repository,
    path: &str,
    base: Option<&[u8]>,
    ours: &[u8],
    theirs: &[u8],
    labels: &MergeLabels,
) -> CliResult<MergedContent> {
    merge_content_with(repo, path, base, ours, theirs, labels, labels.marker)
}

/// The same with conflict markers of `marker` characters.
pub(crate) fn merge_content_with(
    repo: &Repository,
    path: &str,
    base: Option<&[u8]>,
    ours: &[u8],
    theirs: &[u8],
    labels: &MergeLabels,
    marker: usize,
) -> CliResult<MergedContent> {
    let unmerged = |bytes: &[u8]| {
        Ok(MergedContent {
            bytes: bytes.to_vec(),
            conflict: false,
            binary: false,
            merged: false,
        })
    };
    if ours == theirs || base == Some(theirs) {
        return unmerged(ours);
    }
    if base == Some(ours) {
        return unmerged(theirs);
    }
    let base = base.unwrap_or_default();
    // git looks for a NUL byte in the first 8000 bytes (buffer_is_binary).
    let nul = [base, ours, theirs]
        .iter()
        .any(|v| v[..v.len().min(8000)].contains(&0));
    let done = |(bytes, conflict): (Vec<u8>, bool), binary: bool| {
        Ok(MergedContent {
            bytes,
            conflict,
            binary,
            merged: true,
        })
    };
    match (driver_for(repo, path), repo.work_tree()) {
        (Driver::Custom(command), Some(work)) => done(
            run_custom(work, &command, path, [base, ours, theirs], labels, marker)?,
            false,
        ),
        (Driver::Binary, _) => done((ours.to_vec(), true), true),
        _ if nul => done((ours.to_vec(), true), true),
        (Driver::Union, _) => done(merge_union(base, ours, theirs, labels), false),
        _ => done(merge_text_with(base, ours, theirs, labels, marker), false),
    }
}

/// git's warning for a binary file that conflicts, for the commands that print it to
/// standard error.
pub(crate) fn warn_binary(path: &str, merged: &MergedContent, labels: &MergeLabels) {
    if merged.binary {
        eprintln!(
            "warning: Cannot merge binary files: {path} ({} vs. {})",
            labels.ours, labels.theirs
        );
    }
}

/// The mode of a merged file: the side that changed it wins.
pub(crate) fn merge_mode(base: Option<u32>, ours: u32, theirs: u32) -> u32 {
    if base == Some(ours) { theirs } else { ours }
}

/// Merge with the `union` driver: both sides of a conflicting hunk are kept.
fn merge_union(base: &[u8], ours: &[u8], theirs: &[u8], labels: &MergeLabels) -> (Vec<u8>, bool) {
    let union = MergeLabels {
        favor: Favor::Union,
        ..labels.clone()
    };
    merge_text(base, ours, theirs, &union)
}

/// Run a custom driver. The three versions are written to temporary files in
/// the work tree; the driver leaves its result in the file named by `%A`
/// and exits 0 for a clean merge, non-zero for a conflict. Returns the
/// result and whether it conflicted.
fn run_custom(
    work: &Path,
    command: &str,
    path: &str,
    versions: [&[u8]; 3],
    labels: &MergeLabels,
    marker: usize,
) -> CliResult<(Vec<u8>, bool)> {
    let pid = std::process::id();
    let names: Vec<String> = ["O", "A", "B"]
        .iter()
        .map(|side| {
            let mut n = 0u32;
            loop {
                let name = format!(".merge_file_{pid}_{n}{side}");
                if fs::symlink_metadata(work.join(&name)).is_err() {
                    return name;
                }
                n += 1;
            }
        })
        .collect();
    let cleanup = |names: &[String]| {
        for n in names {
            let _ = fs::remove_file(work.join(n));
        }
    };
    for (name, bytes) in names.iter().zip(versions) {
        if let Err(e) = fs::write(work.join(name), bytes) {
            cleanup(&names);
            return Err(e.into());
        }
    }
    let expanded = expand(command, &names, path, labels, marker);
    let status = crate::cmd::hooks::shell_command()
        .arg("-c")
        .arg(&expanded)
        .current_dir(work)
        .stdin(Stdio::null())
        .status();
    let result = fs::read(work.join(&names[1]));
    cleanup(&names);
    let status = status
        .map_err(|e| CliError::Msg(format!("merge driver '{command}' could not be run: {e}")))?;
    Ok((result?, !status.success()))
}

/// Substitute the placeholders of `merge.<name>.driver`: `%O` `%A` `%B` (the
/// temporary files), `%L` (conflict marker size), `%P` (the path), `%S` `%X`
/// `%Y` (labels of base, ours, theirs) and `%%`.
fn expand(
    command: &str,
    names: &[String],
    path: &str,
    labels: &MergeLabels,
    marker: usize,
) -> String {
    let mut out = String::with_capacity(command.len() + 64);
    let mut chars = command.chars();
    while let Some(c) = chars.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('O') => out.push_str(&names[0]),
            Some('A') => out.push_str(&names[1]),
            Some('B') => out.push_str(&names[2]),
            Some('L') => out.push_str(&marker.to_string()),
            Some('P') => out.push_str(&sh_quote(path)),
            Some('S') => out.push_str(&sh_quote(&labels.base)),
            Some('X') => out.push_str(&sh_quote(&labels.ours)),
            Some('Y') => out.push_str(&sh_quote(&labels.theirs)),
            Some('%') => out.push('%'),
            Some(other) => {
                out.push('%');
                out.push(other);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Single-quote `s` for the shell.
fn sh_quote(s: &str) -> String {
    format!("'{}'", s.replace('\'', "'\\''"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn expand_substitutes_every_placeholder() {
        let names = vec!["o".to_string(), "a".to_string(), "b".to_string()];
        let labels = MergeLabels {
            ours: "HEAD".into(),
            base: "base".into(),
            theirs: "it's".into(),
            ..Default::default()
        };
        assert_eq!(
            expand(
                "drv %O %A %B %L %P %S %X %Y 100%% %Z",
                &names,
                "d/f x",
                &labels,
                MARKER
            ),
            "drv o a b 7 'd/f x' 'base' 'HEAD' 'it'\\''s' 100% %Z"
        );
    }
}
