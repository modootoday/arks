//! Pathspec globs and magic for `add`.
//!
//! `add` itself works on literal paths. A pathspec with glob characters or
//! with magic (`:/`, `:(top)`, `:(exclude)` / `:!` / `:^`, `:(glob)`,
//! `:(literal)`) is resolved here into the literal paths it selects, among the
//! tracked paths and the untracked files of the work tree.
//! Cite: <https://git-scm.com/docs/gitglossary#Documentation/gitglossary.txt-pathspec>

use super::add::pathspec_rel;
use super::add_outside::Named;
use crate::error::{CliError, CliResult};
use arks_index::IndexEntry;
use std::path::Path;

/// What the pathspecs of an `add` select.
pub(super) struct Resolved {
    /// The absolute literal paths, possibly none, when exclusions remove everything.
    pub paths: Vec<String>,
    /// For each pathspec that is no exclusion: its place among them, and the paths from the top
    /// of the work tree.
    by_spec: Vec<(usize, Vec<String>)>,
}

impl Resolved {
    pub(super) fn named<'a>(&'a self, specs: &'a [&String]) -> Vec<Named<'a>> {
        let named = |(at, paths): &'a (usize, Vec<String>)| -> Named<'a> {
            let within = |path: &str, one: &String| {
                let rest = path.strip_prefix(one.as_str());
                rest.is_some_and(|rest| one.is_empty() || rest.is_empty() || rest.starts_with('/'))
            };
            let selects = move |path: &str| paths.iter().any(|one| within(path, one));
            (specs[*at].as_str(), Box::new(selects))
        };
        self.by_spec.iter().map(named).collect()
    }
}

struct Spec<'a> {
    orig: &'a str,
    top: bool,
    exclude: bool,
    glob: bool,
    literal: bool,
    magic: bool,
    pattern: &'a str,
}

fn has_glob_chars(s: &str) -> bool {
    s.contains(['*', '?', '['])
}

fn parse(orig: &str) -> CliResult<Spec<'_>> {
    let mut spec = Spec {
        orig,
        top: false,
        exclude: false,
        glob: false,
        literal: false,
        magic: false,
        pattern: orig,
    };
    if let Some(long) = orig.strip_prefix(":(") {
        let Some(end) = long.find(')') else {
            return Err(CliError::fatal(format!(
                "Missing ')' at the end of pathspec magic in '{orig}'"
            )));
        };
        for word in long[..end].split(',').filter(|w| !w.is_empty()) {
            match word {
                "top" => spec.top = true,
                "exclude" => spec.exclude = true,
                "glob" => spec.glob = true,
                "literal" => spec.literal = true,
                other => {
                    return Err(CliError::fatal(format!(
                        "pathspec magic '{other}' in '{orig}' is not supported by add"
                    )));
                }
            }
        }
        if spec.glob && spec.literal {
            return Err(CliError::fatal(format!(
                "{orig}: 'literal' and 'glob' are incompatible"
            )));
        }
        spec.magic = true;
        spec.pattern = &long[end + 1..];
    } else if orig.len() > 1 && orig.starts_with(':') {
        let mut rest = &orig[1..];
        loop {
            match rest.chars().next() {
                Some('/') => spec.top = true,
                Some('!' | '^') => spec.exclude = true,
                Some(':') => {
                    rest = &rest[1..];
                    break;
                }
                _ => break,
            }
            rest = &rest[1..];
        }
        spec.magic = spec.top || spec.exclude;
        if spec.magic {
            spec.pattern = rest;
        }
    }
    Ok(spec)
}

/// Whether work-tree-relative `path` is selected by `pattern` (also relative
/// to the top of the work tree).
fn selects(spec: &Spec<'_>, pattern: &str, path: &str) -> bool {
    if pattern.is_empty() {
        return true;
    }
    let below = |dir: &str| {
        path.len() > dir.len() && path.starts_with(dir) && path.as_bytes()[dir.len()] == b'/'
    };
    if path == pattern || below(pattern.trim_end_matches('/')) {
        return true;
    }
    if spec.literal || !has_glob_chars(pattern) {
        return false;
    }
    // The pattern may also name a leading directory of the path.
    let mut candidates = vec![path];
    candidates.extend(
        path.match_indices('/')
            .map(|(i, _)| &path[..i])
            .filter(|d| !d.is_empty()),
    );
    candidates.into_iter().any(|c| {
        if spec.glob {
            // `:(glob)`: `*` stops at `/`, `**` crosses directories.
            crate::cmd::ignore::wildmatch(pattern.as_bytes(), c.as_bytes())
        } else {
            // Default: fnmatch without FNM_PATHNAME, `*` also matches `/`.
            crate::cmd::ls_remote::glob_match(pattern.as_bytes(), c.as_bytes())
        }
    })
}

/// Resolve globs and magic in `specs`. `None`: nothing to resolve, use the
/// pathspecs as given.
pub(super) fn resolve(
    work: &Path,
    entries: &[IndexEntry],
    specs: &[&String],
    honour_ignore: bool,
    ignore_missing: bool,
) -> CliResult<Option<Resolved>> {
    let parsed = specs
        .iter()
        .map(|s| parse(s))
        .collect::<CliResult<Vec<_>>>()?;
    let any_exclude = parsed.iter().any(|s| s.exclude);
    // A name with glob characters that exists as a file is still that file.
    let is_plain = |s: &Spec<'_>| {
        !s.magic
            && (!has_glob_chars(s.pattern)
                || pathspec_rel(work, s.pattern)
                    .is_ok_and(|rel| std::fs::symlink_metadata(work.join(rel)).is_ok()))
    };
    if !any_exclude && parsed.iter().all(is_plain) {
        return Ok(None);
    }

    // Patterns relative to the top of the work tree.
    let mut patterns = Vec::with_capacity(parsed.len());
    for s in &parsed {
        let rel = if s.top {
            s.pattern
                .replace('\\', "/")
                .trim_start_matches('/')
                .to_string()
        } else if s.pattern.is_empty() {
            pathspec_rel(work, ".")?
        } else {
            pathspec_rel(work, s.pattern)?
        };
        patterns.push(rel);
    }

    // Candidates: every tracked path, then the untracked files.
    let mut candidates: Vec<String> = Vec::with_capacity(entries.len());
    for e in entries {
        if candidates.last() != Some(&e.path) {
            candidates.push(e.path.clone());
        }
    }
    crate::cmd::shared::collect_untracked_sorted(
        work,
        work,
        entries,
        &mut candidates,
        honour_ignore,
    )?;

    let excluded = |path: &str| {
        parsed
            .iter()
            .zip(&patterns)
            .any(|(s, pat)| s.exclude && selects(s, pat, path))
    };
    let absolute = |rel: &String| match rel.as_str() {
        "" => work.to_string_lossy().into_owned(),
        rel => work.join(rel).to_string_lossy().into_owned(),
    };

    let mut out: Vec<String> = Vec::new();
    let mut by_spec = Vec::new();
    let select = |s: &Spec<'_>, pat: &str, out: &mut Vec<String>| -> CliResult<()> {
        // Without exclusions a literal pathspec keeps its directory meaning.
        if !any_exclude && (s.literal || !has_glob_chars(pat)) {
            out.push(pat.to_string());
            return Ok(());
        }
        let mut matched = false;
        for c in &candidates {
            if selects(s, pat, c) {
                matched = true;
                if !excluded(c) {
                    out.push(c.clone());
                }
            }
        }
        if !matched && !ignore_missing {
            return Err(CliError::fatal(format!(
                "pathspec '{}' did not match any files",
                s.orig
            )));
        }
        Ok(())
    };
    for (at, (s, pat)) in parsed.iter().zip(&patterns).enumerate() {
        if !s.exclude {
            let mut selected = Vec::new();
            select(s, pat, &mut selected)?;
            out.extend(selected.iter().map(absolute));
            by_spec.push((at, selected));
        }
    }
    if by_spec.is_empty() {
        // Only exclusions: they apply to the current directory.
        let here = pathspec_rel(work, ".")?;
        let implicit = Spec {
            orig: ".",
            top: false,
            exclude: false,
            glob: false,
            literal: true,
            magic: false,
            pattern: ".",
        };
        for c in &candidates {
            if selects(&implicit, &here, c) && !excluded(c) {
                out.push(absolute(c));
            }
        }
    }
    out.sort();
    out.dedup();
    let paths = out;
    Ok(Some(Resolved { paths, by_spec }))
}

#[cfg(test)]
mod tests {
    use super::{parse, selects};

    fn hit(spec: &str, path: &str) -> bool {
        let s = parse(spec).unwrap();
        selects(&s, s.pattern.trim_start_matches('/'), path)
    }

    #[test]
    fn magic_is_parsed() {
        let s = parse(":/a").unwrap();
        assert!(s.top && !s.exclude && s.pattern == "a");
        let s = parse(":!new.txt").unwrap();
        assert!(s.exclude && s.pattern == "new.txt");
        let s = parse(":(exclude,top)d/x").unwrap();
        assert!(s.exclude && s.top && s.pattern == "d/x");
        let s = parse(":(glob)**/*.txt").unwrap();
        assert!(s.glob && s.pattern == "**/*.txt");
        assert!(!parse("plain").unwrap().magic);
        assert!(parse(":(attr:x)a").is_err());
        assert!(parse(":(glob").is_err());
    }

    #[test]
    fn default_star_crosses_directories_and_glob_magic_does_not() {
        assert!(hit("*.sh", "run.sh"));
        assert!(hit("*.sh", "bin/run.sh"));
        assert!(hit("e/*", "e/new"));
        assert!(hit("e/*", "e/sub/new"));
        assert!(!hit("e/*", "d/new"));
        assert!(hit(":(glob)*.txt", "new.txt"));
        assert!(!hit(":(glob)*.txt", "d/t.txt"));
        assert!(hit(":(glob)**/*.txt", "d/t.txt"));
        assert!(hit(":(glob)**/*.txt", "new.txt"));
        // A literal names a file or everything below a directory.
        assert!(hit("d", "d/t.txt"));
        assert!(!hit("d", "dx/t.txt"));
        assert!(!hit(":(literal)*.sh", "run.sh"));
    }
}
