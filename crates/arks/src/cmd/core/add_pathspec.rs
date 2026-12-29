//! Patterns and path magic for `add`.
//!
//! `add` itself works on literal paths. Arguments with wildcards or magic are resolved here into
//! the literal paths that they select, among the tracked paths and the untracked files of the
//! work tree.
//! Cite: <https://git-scm.com/docs/gitglossary#Documentation/gitglossary.txt-pathspec>

use super::add_outside::{Named, named};
use crate::cmd::pathspec::{Everything, Kind};
use crate::cmd::pathspec_args::{are_names, attributes, read};
use crate::error::{CliError, CliResult};
use arks_index::Index;
use arks_repo::Repository;
use std::cell::RefCell;
use std::collections::HashSet;
use std::path::Path;

/// What the pathspecs of an `add` select.
pub(super) struct Resolved {
    /// The absolute literal paths, possibly none, when exclusions remove everything.
    pub paths: Vec<String>,
    /// For each pathspec that is no exclusion: how it was typed, and what it selects.
    by_spec: Vec<(String, Selected)>,
}

enum Selected {
    /// This path and all below it.
    Below(String),
    Paths(HashSet<String>),
}

impl Resolved {
    pub(super) fn named(&self) -> Vec<Named<'_>> {
        self.by_spec.iter().map(selection).collect()
    }
}

fn selection((spec, selected): &(String, Selected)) -> Named<'_> {
    match selected {
        Selected::Below(name) => named(spec, name.clone()),
        Selected::Paths(paths) => (spec, Box::new(move |path: &str| paths.contains(path))),
    }
}

/// Resolve patterns and magic in `specs`. `None`: nothing to resolve, use the pathspecs as given.
pub(super) fn resolve(
    repo: &Repository,
    work: &Path,
    index: &Index,
    specs: &[&String],
    honour_ignore: bool,
    ignore_missing: bool,
) -> CliResult<Option<Resolved>> {
    if specs.is_empty() || are_names(specs)? {
        return Ok(None);
    }
    let args: Vec<String> = specs.iter().map(|spec| (*spec).clone()).collect();
    let pathspec = read(work, &args, Everything::WorkTree)?;
    let absolute = |rel: &str| match rel {
        "" => work.to_string_lossy().into_owned(),
        rel => work.join(rel).to_string_lossy().into_owned(),
    };
    let missing =
        |typed: &str| CliError::fatal(format!("pathspec '{typed}' did not match any files"));
    if let Some(names) = pathspec.plain_names() {
        // A name keeps its meaning of a directory. One with a `/` at its end is no file.
        let (mut paths, mut by_spec) = (Vec::new(), Vec::new());
        for (typed, name) in names {
            let rel = name.trim_end_matches('/');
            if rel != name && work.join(rel).symlink_metadata().is_ok_and(|m| !m.is_dir()) {
                if ignore_missing {
                    continue;
                }
                return Err(missing(typed));
            }
            paths.push(absolute(rel));
            by_spec.push((typed.to_string(), Selected::Below(rel.to_string())));
        }
        return Ok(Some(Resolved { paths, by_spec }));
    }

    // Every tracked path, and the untracked files. An untracked repository ends with a `/`.
    let kind = |mode| match mode {
        0o160_000 => Kind::Submodule,
        _ => Kind::File,
    };
    let mut candidates: Vec<(String, Kind)> = Vec::with_capacity(index.entries.len());
    for e in &index.entries {
        if candidates.last().is_none_or(|(path, _)| *path != e.path) {
            candidates.push((e.path.clone(), kind(e.mode)));
        }
    }
    let mut untracked = Vec::new();
    crate::cmd::shared::collect_untracked_sorted(
        work,
        work,
        &index.entries,
        &mut untracked,
        honour_ignore,
    )?;
    candidates.extend(
        untracked
            .into_iter()
            .map(|path| match path.strip_suffix('/') {
                Some(repository) => (repository.to_string(), Kind::Submodule),
                None => (path, Kind::File),
            }),
    );

    let attributes = attributes(repo, work, index);
    let mut selection = pathspec.clone().selection();
    let mut selected: Vec<(String, Kind)> = Vec::new();
    for (path, kind) in &candidates {
        if selection.take(path, *kind, &attributes) {
            selected.push((path.clone(), *kind));
        }
    }
    // The name of an ignored file, or of an empty directory: `add` itself says what that means.
    let named_files = RefCell::new(Vec::new());
    selection.accept(|name| {
        let is_there = !name.is_empty() && work.join(name).symlink_metadata().is_ok();
        let name = name.trim_end_matches('/');
        if is_there && pathspec.matches(name, Kind::Submodule, &attributes) {
            let file = (name.to_string(), Kind::Submodule);
            named_files.borrow_mut().push(file);
        }
        is_there
    });
    if !ignore_missing {
        let mut outcomes = selection.outcomes();
        if let Some((typed, _)) = outcomes.find(|(_, found)| found.is_none()) {
            return Err(missing(typed));
        }
    }
    selected.extend(named_files.into_inner());
    selected.sort_by(|(a, _), (b, _)| a.cmp(b));
    selected.dedup_by(|(a, _), (b, _)| a == b);
    let by_spec = pathspec.each_with_exclusions().map(|(typed, one)| {
        let of = selected.iter();
        let of = of.filter(|(path, kind)| one.matches(path, *kind, &attributes));
        (
            typed,
            Selected::Paths(of.map(|(path, _)| path.clone()).collect()),
        )
    });
    let by_spec = by_spec.collect();
    let paths = selected.iter().map(|(path, _)| absolute(path)).collect();
    Ok(Some(Resolved { paths, by_spec }))
}
