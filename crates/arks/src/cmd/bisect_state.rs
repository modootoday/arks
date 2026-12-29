//! The state of a bisect, in the files and refs where git keeps it, so that
//! either program continues, logs and resets a bisect of the other.
//!
//! Cite: <https://git-scm.com/docs/git-bisect>. The files and what they hold
//! were read with git 2.43.0 after each command of a bisect.

use crate::cmd::replay::read_commit;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_refs::is_valid_refname;
use arks_repo::Repository;
use std::fs;
use std::path::PathBuf;

/// The branch or commit to go back to.
pub(crate) const START: &str = "BISECT_START";
/// The path words of `bisect start`, quoted.
pub(crate) const NAMES: &str = "BISECT_NAMES";
/// The names of the new and of the old state.
pub(crate) const TERMS: &str = "BISECT_TERMS";
/// The commands that lead to this state, for `bisect replay`.
pub(crate) const LOG: &str = "BISECT_LOG";
/// The commit that is checked out for the test.
pub(crate) const EXPECTED: &str = "BISECT_EXPECTED_REV";
/// There while no merge base needs a test.
pub(crate) const ANCESTORS_OK: &str = "BISECT_ANCESTORS_OK";
pub(crate) const FIRST_PARENT: &str = "BISECT_FIRST_PARENT";
/// The commit to test when nothing is checked out.
pub(crate) const HEAD: &str = "BISECT_HEAD";

/// Where arks kept the state before it used the files of git.
const OLDER: [&str; 2] = ["arks-bisect", "arks/state/bisect"];

/// The bisect of one work tree.
pub(crate) struct State {
    dir: PathBuf,
}

impl State {
    pub(crate) fn of(repo: &Repository) -> Self {
        let dir = repo.git_dir().to_path_buf();
        Self { dir }
    }

    /// Whether a bisect is under way.
    pub(crate) fn started(&self) -> bool {
        self.read(START).is_some_and(|start| !start.is_empty())
    }

    /// The directory of a bisect that an older arks began.
    pub(crate) fn older(&self) -> Option<PathBuf> {
        let dirs = OLDER.iter().map(|dir| self.dir.join(dir));
        dirs.into_iter().find(|dir| dir.join("start").is_file())
    }

    pub(crate) fn has(&self, file: &str) -> bool {
        self.dir.join(file).is_file()
    }

    /// A file without the line end.
    pub(crate) fn read(&self, file: &str) -> Option<String> {
        let text = fs::read_to_string(self.dir.join(file)).ok()?;
        Some(text.trim_end().to_string())
    }

    pub(crate) fn write(&self, file: &str, line: &str) -> CliResult<()> {
        Ok(fs::write(self.dir.join(file), format!("{line}\n"))?)
    }

    pub(crate) fn remove(&self, file: &str) -> CliResult<()> {
        match fs::remove_file(self.dir.join(file)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.into()),
            _ => Ok(()),
        }
    }

    pub(crate) fn mark_ancestors_ok(&self) -> CliResult<()> {
        Ok(fs::write(self.dir.join(ANCESTORS_OK), "")?)
    }

    pub(crate) fn log(&self, line: &str) -> CliResult<()> {
        use std::io::Write;
        let path = self.dir.join(LOG);
        let mut file = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(path)?;
        Ok(file.write_all(format!("{line}\n").as_bytes())?)
    }

    /// The names of the new and of the old state, once they are decided.
    pub(crate) fn decided_terms(&self) -> Option<(String, String)> {
        let text = self.read(TERMS)?;
        let (new, old) = text.split_once('\n')?;
        Some((new.to_string(), old.to_string()))
    }

    pub(crate) fn terms(&self) -> (String, String) {
        self.decided_terms()
            .unwrap_or_else(|| ("bad".into(), "good".into()))
    }

    /// The path words, as they were given.
    pub(crate) fn path_words(&self) -> CliResult<Vec<String>> {
        let text = fs::read_to_string(self.dir.join(NAMES)).map_err(|_| {
            let missing = "for reading: No such file or directory";
            CliError::fatal(format!("could not open '{NAMES}' {missing}"))
        })?;
        let mut words = unquoted(text.trim_end());
        if words.first().is_some_and(|word| word == "--") {
            words.remove(0);
        }
        Ok(words)
    }

    /// Remove what a bisect left, the refs too.
    pub(crate) fn clear(&self, repo: &mut Repository) -> CliResult<()> {
        for (name, oid) in repo.refs().list_refs("refs/bisect/")? {
            let _ = repo.refs_mut().delete(&name, Some(&oid));
        }
        if let Ok(oid) = repo.refs().resolve(HEAD) {
            let _ = repo.refs_mut().delete(HEAD, Some(&oid));
        }
        while let Some(older) = self.older() {
            fs::remove_dir_all(older)?;
        }
        for entry in fs::read_dir(&self.dir)?.flatten() {
            if entry.file_name().to_string_lossy().starts_with("BISECT_") {
                fs::remove_file(entry.path())?;
            }
        }
        Ok(())
    }
}

/// The marked commits, which are kept in refs only.
pub(crate) struct Marks {
    pub(crate) bad: Option<Oid>,
    pub(crate) goods: Vec<Oid>,
    pub(crate) skipped: Vec<Oid>,
}

impl Marks {
    pub(crate) fn read(repo: &Repository) -> CliResult<Self> {
        let (new, old) = State::of(repo).terms();
        let with = |term: &str| -> CliResult<Vec<Oid>> {
            let refs = repo.refs().list_refs(&format!("refs/bisect/{term}-"))?;
            let mut oids: Vec<Oid> = refs.into_iter().map(|(_, oid)| oid).collect();
            oids.sort_by_key(Oid::to_hex);
            Ok(oids)
        };
        Ok(Self {
            bad: repo.refs().resolve(&format!("refs/bisect/{new}")).ok(),
            goods: with(&old)?,
            skipped: with("skip")?,
        })
    }
}

/// How `oid` stands in the log: the whole id and the subject.
pub(crate) fn described(repo: &Repository, oid: &Oid) -> String {
    let subject = read_commit(repo, oid)
        .map(|c| crate::cmd::log_format::subject_line(&c.message))
        .unwrap_or_default();
    format!("[{}] {subject}", oid.to_hex())
}

/// Record that `rev`, which names `oid`, was marked with `term`.
pub(crate) fn mark(
    repo: &mut Repository,
    term: &str,
    is_bad: bool,
    oid: &Oid,
    rev: &str,
) -> CliResult<()> {
    let name = if is_bad {
        format!("refs/bisect/{term}")
    } else {
        format!("refs/bisect/{term}-{rev}")
    };
    if !is_valid_refname(&name) {
        let refused = format!("refusing to update ref with bad name '{name}'");
        return Err(CliError::Exit(
            1,
            format!("error: update_ref failed for ref '{name}': {refused}"),
        ));
    }
    let old = repo.refs().resolve(&name).ok();
    repo.refs_mut().update(&name, oid, old.as_ref())?;
    State::of(repo).log(&format!("# {term}: {}", described(repo, oid)))
}

/// Check the names for the two states and keep them.
pub(crate) fn decide_terms(state: &State, new: &str, old: &str) -> CliResult<()> {
    let refuse = |message: String| Err(CliError::Exit(1, format!("error: {message}")));
    if new == old {
        return refuse("please use two different terms".into());
    }
    for (term, taken) in [(new, ["good", "old"]), (old, ["bad", "new"])] {
        if !is_valid_refname(&format!("refs/bisect/{term}")) {
            return refuse(format!("'{term}' is not a valid term"));
        }
        if COMMANDS.contains(&term) {
            return refuse(format!("can't use the builtin command '{term}' as a term"));
        }
        if taken.contains(&term) {
            return refuse(format!("can't change the meaning of the term '{term}'"));
        }
    }
    state.write(TERMS, &format!("{new}\n{old}"))
}

/// The words after `bisect` that cannot name a state.
const COMMANDS: [&str; 11] = [
    "start",
    "terms",
    "skip",
    "next",
    "reset",
    "visualize",
    "view",
    "replay",
    "log",
    "run",
    "help",
];

/// A word in single quotes, as a shell takes it.
pub(crate) fn quoted(word: &str) -> String {
    format!("'{}'", word.replace('\'', r"'\''").replace('!', r"'\!'"))
}

/// Read words back that [`quoted`] wrote with spaces between them. What
/// follows a word without quotes is not read.
pub(crate) fn unquoted(text: &str) -> Vec<String> {
    let mut words = Vec::new();
    let mut rest = text.trim_start();
    'words: while let Some(mut inner) = rest.strip_prefix('\'') {
        let mut word = String::new();
        loop {
            let Some((plain, after)) = inner.split_once('\'') else {
                break 'words;
            };
            word.push_str(plain);
            let mut escaped = after.chars();
            match (escaped.next(), escaped.next(), escaped.next()) {
                (Some('\\'), Some(c), Some('\'')) => {
                    word.push(c);
                    inner = escaped.as_str();
                }
                (None, ..) => {
                    words.push(word);
                    break 'words;
                }
                (Some(c), ..) if c.is_whitespace() => {
                    words.push(word);
                    rest = after.trim_start();
                    break;
                }
                _ => break 'words,
            }
        }
    }
    words
}

#[cfg(test)]
mod tests {
    use super::{quoted, unquoted};

    #[test]
    fn quoted_words_are_read_back() {
        let words = ["--", "it's", "x!y", "a  b", "", "'!'"];
        let text: Vec<String> = words.iter().map(|word| quoted(word)).collect();
        assert_eq!(text[1], r"'it'\''s'");
        assert_eq!(unquoted(&text.join(" ")), words);
        assert_eq!(unquoted("'main' main~3 'x'"), ["main"]);
        assert!(unquoted("main").is_empty());
        assert!(unquoted("'main").is_empty());
    }
}
