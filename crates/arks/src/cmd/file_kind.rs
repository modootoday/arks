//! Whether a file is text or binary for the commands that show lines of it, and the program that
//! makes text of it.
//!
//! The attribute `diff` decides: unset (`-diff`, also from the macro `binary`) is binary, set is
//! text, and a driver is binary with `diff.<driver>.binary`. Without it a NUL byte decides.
//! `diff.<driver>.textconv` names the program.
//!
//! Cite: <https://git-scm.com/docs/gitattributes> ("Marking files as binary", "Performing text
//! diffs of binary files"), <https://git-scm.com/docs/git-grep> (`-I`, `-a`).

use crate::cmd::attr::{AttrValue, Attributes};
use crate::cmd::hooks::{shell_command, shell_path_arg};
use crate::error::{CliError, CliResult};
use arks_repo::Repository;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};

/// The attribute files of a repository, each directory read once.
pub(crate) struct FileKinds {
    /// The work tree, if there is one, and the directory of the repository.
    place: Option<(Option<PathBuf>, PathBuf)>,
    directories: Mutex<HashMap<String, Arc<Attributes>>>,
    drivers: Mutex<HashMap<String, DiffDriver>>,
}

/// What the attribute `diff` says about a file.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub(crate) struct DiffDriver {
    /// Binary or not; `None` leaves it to the content.
    pub(crate) binary: Option<bool>,
    /// The program that makes text of the content.
    pub(crate) textconv: Option<String>,
}

impl FileKinds {
    pub(crate) fn new(repo: Option<&Repository>) -> Self {
        let place = repo.map(|repo| {
            let work = repo.work_tree().map(Path::to_path_buf);
            (work, repo.git_dir().to_path_buf())
        });
        Self {
            place,
            directories: Mutex::default(),
            drivers: Mutex::default(),
        }
    }

    /// What the attributes say about `path` (from the top of the work tree): binary or not;
    /// `None` leaves it to the content.
    pub(crate) fn binary(&self, path: &str) -> Option<bool> {
        self.driver(path).binary
    }

    /// The driver that the attributes choose for `path` (from the top of the work tree).
    pub(crate) fn driver(&self, path: &str) -> DiffDriver {
        let Some((work, git_dir)) = self.place.as_ref() else {
            return DiffDriver::default();
        };
        let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
        let known = || self.directories.lock().unwrap_or_else(|e| e.into_inner());
        let found = known().get(directory).cloned();
        let attributes = found.unwrap_or_else(|| {
            // Without a work tree there are `info/attributes` and `core.attributesFile`.
            let in_work = |name: &str| std::fs::read_to_string(work.as_ref()?.join(name)).ok();
            let top = work.as_ref().unwrap_or(git_dir);
            let read = Arc::new(Attributes::load_with(top, git_dir, path, &in_work));
            known().insert(directory.to_string(), Arc::clone(&read));
            read
        });
        let by_itself = |binary| DiffDriver {
            binary: Some(binary),
            textconv: None,
        };
        match attributes.for_path(path).get("diff") {
            Some(AttrValue::Unset) => by_itself(true),
            Some(AttrValue::Set) => by_itself(false),
            Some(AttrValue::Value(name)) => self.named(git_dir, name),
            _ => DiffDriver::default(),
        }
    }

    /// Whether the attributes choose a program that makes text of `path`.
    pub(crate) fn has_textconv(&self, path: &str) -> bool {
        self.driver(path).textconv.is_some()
    }

    /// `content` of the file `path` as text by the program of its driver, `None` without one.
    pub(crate) fn as_text(&self, path: &str, content: &[u8]) -> CliResult<Option<Vec<u8>>> {
        let program = self.driver(path).textconv;
        let (Some(program), Some((_, common))) = (program, self.place.as_ref()) else {
            return Ok(None);
        };
        run_textconv(common, &program, path, content).map(Some)
    }

    /// The settings `diff.<name>.binary` and `diff.<name>.textconv`, read once.
    fn named(&self, git_dir: &Path, name: &str) -> DiffDriver {
        let known = || self.drivers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(driver) = known().get(name).cloned() {
            return driver;
        }
        let config = arks_config::ConfigSet::load(Some(git_dir));
        let program = config.get(&format!("diff.{name}.textconv"));
        let driver = DiffDriver {
            binary: config.get_bool(&format!("diff.{name}.binary")),
            textconv: program.filter(|program| !program.trim().is_empty()),
        };
        known().insert(name.to_string(), driver.clone());
        driver
    }
}

/// `content` of the file `path` as text: the output of the program `command`. Its last argument is
/// the name of a file with the content. The last part of that name is the last part of `path`,
/// because a program can choose by the extension. `git_dir` takes the file.
pub(crate) fn run_textconv(
    git_dir: &Path,
    command: &str,
    path: &str,
    content: &[u8],
) -> CliResult<Vec<u8>> {
    let directory = own_directory(git_dir)?;
    let output = convert(command, &directory.join(name_for_textconv(path)), content);
    let _ = std::fs::remove_dir_all(&directory);
    output
}

/// A new directory in `git_dir`, for one temporary file.
fn own_directory(git_dir: &Path) -> CliResult<PathBuf> {
    let pid = std::process::id();
    for n in 0u32.. {
        let directory = git_dir.join(format!("arks-textconv-{pid}-{n}"));
        match std::fs::create_dir(&directory) {
            Ok(()) => return Ok(directory),
            Err(e) if e.kind() == std::io::ErrorKind::AlreadyExists => {}
            Err(e) => return Err(e.into()),
        }
    }
    Err(CliError::fatal("no name is free for a temporary file"))
}

/// The last part of `path`. On Windows `_` replaces the characters that no file name can have.
fn name_for_textconv(path: &str) -> String {
    let name = path.rsplit('/').next().unwrap_or(path);
    let is_refused = |c: char| c.is_control() || r#"<>:"\|?*"#.contains(c);
    match cfg!(windows) {
        true => name.replace(is_refused, "_"),
        false => name.to_string(),
    }
}

/// Writes `content` to `file` and runs `command` on it.
fn convert(command: &str, file: &Path, content: &[u8]) -> CliResult<Vec<u8>> {
    std::fs::write(file, content)?;
    let output = shell_command()
        .arg("-c")
        .arg(format!("{command} \"$@\""))
        .arg(command)
        .arg(shell_path_arg(file))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output();
    match output {
        Ok(output) if output.status.success() => Ok(output.stdout),
        _ => Err(CliError::fatal(format!(
            "unable to read files to diff: textconv '{command}' failed"
        ))),
    }
}
