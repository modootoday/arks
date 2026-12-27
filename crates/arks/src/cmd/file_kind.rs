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
            (work, repo.common_dir().to_path_buf())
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
        let Some((work, common)) = self.place.as_ref() else {
            return DiffDriver::default();
        };
        let directory = path.rsplit_once('/').map_or("", |(directory, _)| directory);
        let known = || self.directories.lock().unwrap_or_else(|e| e.into_inner());
        let found = known().get(directory).cloned();
        let attributes = found.unwrap_or_else(|| {
            // Without a work tree there are `info/attributes` and `core.attributesFile`.
            let in_work = |name: &str| std::fs::read_to_string(work.as_ref()?.join(name)).ok();
            let top = work.as_ref().unwrap_or(common);
            let read = Arc::new(Attributes::load_with(top, common, path, &in_work));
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
            Some(AttrValue::Value(name)) => self.named(common, name),
            _ => DiffDriver::default(),
        }
    }

    /// The settings `diff.<name>.binary` and `diff.<name>.textconv`, read once.
    fn named(&self, common: &Path, name: &str) -> DiffDriver {
        let known = || self.drivers.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(driver) = known().get(name).cloned() {
            return driver;
        }
        let config = arks_config::ConfigSet::load(Some(common));
        let program = config.get(&format!("diff.{name}.textconv"));
        let driver = DiffDriver {
            binary: config.get_bool(&format!("diff.{name}.binary")),
            textconv: program.filter(|program| !program.trim().is_empty()),
        };
        known().insert(name.to_string(), driver.clone());
        driver
    }
}

/// `content` as text: the output of the program `command`, which gets the name of a file with the
/// content as its last argument. `git_dir` takes that file.
pub(crate) fn run_textconv(git_dir: &Path, command: &str, content: &[u8]) -> CliResult<Vec<u8>> {
    let pid = std::process::id();
    let mut names = (0u32..).map(|n| git_dir.join(format!("arks-textconv-{pid}-{n}")));
    let file = names
        .find(|name| std::fs::symlink_metadata(name).is_err())
        .ok_or_else(|| CliError::fatal("no name is free for a temporary file"))?;
    std::fs::write(&file, content)?;
    let output = shell_command()
        .arg("-c")
        .arg(format!("{command} \"$@\""))
        .arg(command)
        .arg(shell_path_arg(&file))
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::inherit())
        .output();
    let _ = std::fs::remove_file(&file);
    match output {
        Ok(output) if output.status.success() => Ok(output.stdout),
        _ => Err(CliError::fatal(format!(
            "unable to read files to diff: textconv '{command}' failed"
        ))),
    }
}
