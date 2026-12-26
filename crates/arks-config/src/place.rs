//! Which configuration files belong to a repository, and how messages name them.
//! "Measured" marks what runs of git 2.43.0 and 2.56.1 add to git-config(1).

use std::fmt;
use std::path::{Path, PathBuf};

/// Why the configuration cannot be used. [`fmt::Display`] gives what git writes before it
/// ends with 128, with `fatal: ` before the last message.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ConfigError {
    /// A line that cannot be read, or an `include.path` that cannot be followed.
    Line {
        /// The lines that git writes before.
        before: Vec<String>,
        /// The file as it is named in messages.
        file: String,
        line: usize,
    },
    /// Files that are directories, with a warning for each. git reads the other files
    /// before it ends.
    Directory { before: Vec<String> },
    /// Every other reason: the lines before, and the last message without `fatal: `.
    Refused { before: Vec<String>, why: String },
}

impl ConfigError {
    pub fn refused(why: impl Into<String>) -> Self {
        Self::Refused {
            before: Vec::new(),
            why: why.into(),
        }
    }

    pub(crate) fn command_line(why: String) -> Self {
        Self::Refused {
            before: vec![why],
            why: "unable to parse command-line config".into(),
        }
    }

    /// This error after the lines `earlier`.
    pub fn after(mut self, mut earlier: Vec<String>) -> Self {
        let (Self::Line { before, .. } | Self::Directory { before } | Self::Refused { before, .. }) =
            &mut self;
        earlier.append(before);
        *before = earlier;
        self
    }
}

impl fmt::Display for ConfigError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let (Self::Line { before, .. } | Self::Directory { before } | Self::Refused { before, .. }) =
            self;
        for line in before {
            writeln!(f, "{line}")?;
        }
        match self {
            Self::Line { file, line, .. } => {
                write!(f, "fatal: bad config line {line} in file {file}")
            }
            Self::Directory { .. } => {
                f.write_str("fatal: unknown error occurred while reading the configuration files")
            }
            Self::Refused { why, .. } => write!(f, "fatal: {why}"),
        }
    }
}

impl std::error::Error for ConfigError {}

/// A configuration file: where it is, and its name in messages.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigFile {
    pub path: PathBuf,
    pub shown: String,
}

impl ConfigFile {
    /// A file that messages name by its path.
    pub fn at(path: PathBuf) -> Self {
        Self {
            shown: slashes(&path.to_string_lossy()),
            path,
        }
    }

    /// The file `name` of the directory `dir`. Measured: git joins both with one `/`, also
    /// after a directory that ends with one.
    fn in_dir(dir: &Path, shown: &str, name: &str) -> Self {
        Self {
            path: dir.join(name),
            shown: format!("{shown}/{name}"),
        }
    }

    /// The file that `include.path` names in this one, after `~/`.
    pub(crate) fn included(&self, named: &Path) -> Self {
        if named.is_absolute() {
            return Self::at(named.to_path_buf());
        }
        let name = slashes(&named.to_string_lossy());
        Self {
            path: self.path.parent().unwrap_or(Path::new("")).join(named),
            shown: match self.shown.rsplit_once('/') {
                Some((dir, _)) => format!("{dir}/{name}"),
                None => name,
            },
        }
    }
}

/// The repository whose configuration is read.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigPlace {
    git_dir: PathBuf,
    config: ConfigFile,
    worktree: ConfigFile,
    inside: bool,
}

impl ConfigPlace {
    /// The files of `git_dir` and of the common directory `common_dir`, each with the name
    /// that messages give to the directory.
    pub fn named(git_dir: &Path, shown: &str, common_dir: &Path, common_shown: &str) -> Self {
        Self {
            git_dir: git_dir.to_path_buf(),
            config: ConfigFile::in_dir(common_dir, common_shown, "config"),
            worktree: ConfigFile::in_dir(git_dir, shown, "config.worktree"),
            inside: false,
        }
    }

    /// For a command that runs in the git directory (`at_top`) or below it. Measured: git
    /// names the files `config` or by their whole path then, and `./config` in the errors
    /// of [`Self::first`].
    pub fn inside(git_dir: &Path, at_top: bool) -> Self {
        let mut place = Self::whole(git_dir);
        for file in [&mut place.config, &mut place.worktree] {
            if at_top && file.path.parent() == Some(git_dir) {
                file.shown = file
                    .path
                    .file_name()
                    .map_or_else(String::new, |name| name.to_string_lossy().into_owned());
            }
        }
        place.inside = true;
        place
    }

    /// `file` of this place with the name that git gives to it when it looks at the
    /// repository first.
    pub fn first(&self, file: &ConfigFile) -> ConfigFile {
        let name = file
            .path
            .file_name()
            .filter(|_| self.inside && file.path.parent() == Some(&self.git_dir));
        ConfigFile {
            path: file.path.clone(),
            shown: name.map_or_else(
                || file.shown.clone(),
                |name| format!("./{}", name.to_string_lossy()),
            ),
        }
    }

    /// A repository that messages name by its whole path.
    pub fn whole(git_dir: &Path) -> Self {
        let common = crate::set::resolve_common_dir(git_dir);
        let shown = |dir: &Path| slashes(&dir.to_string_lossy());
        Self::named(git_dir, &shown(git_dir), &common, &shown(&common))
    }

    pub fn git_dir(&self) -> &Path {
        &self.git_dir
    }

    /// `config` of the common directory.
    pub fn config(&self) -> &ConfigFile {
        &self.config
    }

    /// `config.worktree` of the git directory.
    pub fn worktree(&self) -> &ConfigFile {
        &self.worktree
    }
}

/// arks writes `/` everywhere on Windows; git keeps a path as it was given.
fn slashes(path: &str) -> String {
    if cfg!(windows) {
        path.strip_prefix(r"\\?\")
            .unwrap_or(path)
            .replace('\\', "/")
    } else {
        path.to_string()
    }
}
