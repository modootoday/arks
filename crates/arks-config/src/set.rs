//! Merged config view in stock precedence order (§FILES, §ENVIRONMENT).

use crate::command_line;
use crate::include_if::{include_if_condition, include_if_matches};
use crate::parse::RawEntry;
use crate::place::{ConfigError, ConfigFile, ConfigPlace};
use crate::text::{Entries, config_bool};
use std::env;
use std::fs;
use std::io::{self, ErrorKind};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

/// Where an entry came from (low → high precedence).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigScope {
    System,
    Global,
    Local,
    /// `config.worktree`.
    Worktree,
    Env,
    Command,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigEntry {
    pub key: String,
    pub value: Option<String>,
    pub scope: ConfigScope,
    /// File the entry was read from (`None` for environment / command line).
    pub origin: Option<PathBuf>,
    /// How messages name that file.
    pub shown: Option<String>,
}

/// Ordered entries; later entries override earlier ones for single-valued reads.
#[derive(Debug, Clone, Default)]
pub struct ConfigSet {
    entries: Vec<ConfigEntry>,
    /// `include.path` is a setting as any other.
    no_includes: bool,
}

const MAX_INCLUDE_DEPTH: usize = 10;

const DIRECTORY: &str = "Is a directory";

const NO_INCLUDE_PATH: &str = "error: missing value for 'include.path'";

/// Called with every error; `Err` ends the reading.
type OnError<'a> = dyn FnMut(ConfigError) -> Result<(), ConfigError> + 'a;

/// Runs `read` up to the first error. A file that is a directory ends it only after the
/// other files.
fn strictly(
    read: impl FnOnce(&mut OnError<'_>) -> Result<(), ConfigError>,
) -> Result<(), ConfigError> {
    let mut warnings = Vec::new();
    let done = read(&mut |why| match why {
        ConfigError::Directory { mut before } => {
            warnings.append(&mut before);
            Ok(())
        }
        why => Err(why),
    });
    match done {
        Err(why) => Err(why.after(warnings)),
        Ok(()) if warnings.is_empty() => Ok(()),
        Ok(()) => Err(ConfigError::Directory { before: warnings }),
    }
}

/// Why a file that is there has no text.
enum Unread {
    Directory,
    Denied(String),
}

/// The bytes of a file, `None` when there is none.
fn text_of(path: &Path) -> Result<Option<Vec<u8>>, Unread> {
    match fs::read(path) {
        Ok(text) => Ok(Some(text)),
        Err(e) if matches!(e.kind(), ErrorKind::NotFound | ErrorKind::NotADirectory) => Ok(None),
        Err(_) if path.is_dir() => Err(Unread::Directory),
        Err(e) => Err(Unread::Denied(plain(&e))),
    }
}

/// The text of the system's error, without its number.
fn plain(e: &io::Error) -> String {
    let text = e.to_string();
    match text.rsplit_once(" (os error ") {
        Some((words, _)) => words.to_string(),
        None => text,
    }
}

/// Whether `key` names a file to include here.
fn includes(key: &str, config_file: &Path, git_dir: Option<&Path>) -> bool {
    key == "include.path"
        || include_if_condition(key).is_some_and(|c| include_if_matches(c, config_file, git_dir))
}

/// Process-wide `git -c <k>=<v>` overrides (highest precedence).
static CLI_OVERRIDES: std::sync::Mutex<Vec<(String, Option<String>)>> =
    std::sync::Mutex::new(Vec::new());

/// Record a `-c name[=value]` global option; applies to every later load.
pub fn push_cli_override(spec: &str) {
    let (k, v) = match spec.split_once('=') {
        Some((k, v)) => (k.to_string(), Some(v.to_string())),
        None => (spec.to_string(), None),
    };
    if let Ok(mut g) = CLI_OVERRIDES.lock() {
        g.push((k, v));
    }
}

/// The `git -c` overrides recorded so far, in order (for child processes,
/// which receive them through `GIT_CONFIG_PARAMETERS` like git's children).
pub fn cli_overrides() -> Vec<(String, Option<String>)> {
    CLI_OVERRIDES.lock().map(|g| g.clone()).unwrap_or_default()
}

impl ConfigSet {
    pub fn new() -> Self {
        Self::default()
    }

    /// Every setting that counts for the repository `at`, or without one: the files, then the
    /// environment and `-c`. What git cannot read is an error here, as there.
    pub fn read(at: Option<&ConfigPlace>) -> Result<Self, ConfigError> {
        let mut set = Self::new();
        strictly(|on_error| set.fill(at, on_error))?;
        Ok(set)
    }

    /// [`Self::read`] as `git config --list` shows it. Without `includes` no file counts
    /// that another one names.
    pub fn read_listed(at: Option<&ConfigPlace>, includes: bool) -> Result<Self, ConfigError> {
        let mut set = Self::with_includes(includes);
        strictly(|on_error| set.fill(at, on_error))?;
        Ok(set)
    }

    /// One file, and why the reading ended early.
    pub fn read_file(
        file: &ConfigFile,
        scope: ConfigScope,
        git_dir: Option<&Path>,
        includes: bool,
    ) -> (Self, Result<(), ConfigError>) {
        let mut set = Self::with_includes(includes);
        let read = strictly(|on_error| set.add_top(file, scope, git_dir, on_error));
        (set, read)
    }

    fn with_includes(includes: bool) -> Self {
        Self {
            no_includes: !includes,
            ..Self::default()
        }
    }

    /// The settings of the system file and the global files only.
    pub fn read_outside(git_dir: Option<&Path>) -> Result<Self, ConfigError> {
        let mut set = Self::new();
        strictly(|on_error| set.fill_outside(git_dir, on_error))?;
        Ok(set)
    }

    /// [`Self::read`] that passes over what it cannot read.
    pub fn load(git_dir: Option<&Path>) -> Self {
        let at = git_dir.map(ConfigPlace::whole);
        let mut set = Self::new();
        let _ = set.fill(at.as_ref(), &mut |_| Ok(()));
        set
    }

    /// `config.worktree` counts only when the repository's own `config` sets
    /// `extensions.worktreeConfig`, for a linked work tree too (git-config(1), "CONFIGURATION
    /// FILE"; <https://git-scm.com/docs/git-config#_configuration_file>).
    fn fill(
        &mut self,
        at: Option<&ConfigPlace>,
        on_error: &mut OnError<'_>,
    ) -> Result<(), ConfigError> {
        self.fill_outside(at.map(ConfigPlace::git_dir), on_error)?;
        if let Some(at) = at {
            let (config, git_dir) = (at.config(), Some(at.git_dir()));
            self.add_top(config, ConfigScope::Local, git_dir, on_error)?;
            if self.worktree_config_in(&config.path) {
                self.add_top(at.worktree(), ConfigScope::Worktree, git_dir, on_error)?;
            }
        }
        let git_dir = at.map(ConfigPlace::git_dir);
        for (scope, found) in [
            (ConfigScope::Env, command_line::counted()),
            (ConfigScope::Command, command_line::parameters()),
            (ConfigScope::Command, command_line::options(cli_overrides())),
        ] {
            for setting in found {
                match setting {
                    Ok((key, value)) => self.add_setting(key, value, scope, git_dir, on_error)?,
                    Err(why) => on_error(ConfigError::command_line(why))?,
                }
            }
        }
        Ok(())
    }

    fn fill_outside(
        &mut self,
        git_dir: Option<&Path>,
        on_error: &mut OnError<'_>,
    ) -> Result<(), ConfigError> {
        let system = match env::var_os("GIT_CONFIG_NOSYSTEM") {
            None => true,
            Some(word) => match config_bool(Some(word.as_encoded_bytes())) {
                Some(left_out) => !left_out,
                None => {
                    let word = word.to_string_lossy();
                    on_error(ConfigError::refused(format!(
                        "bad boolean environment value '{word}' for 'GIT_CONFIG_NOSYSTEM'"
                    )))?;
                    false
                }
            },
        };
        for path in system_config_paths().into_iter().filter(|_| system) {
            let file = ConfigFile::at(path);
            self.add_top(&file, ConfigScope::System, git_dir, on_error)?;
        }
        for path in global_config_paths() {
            let file = ConfigFile::at(path);
            self.add_top(&file, ConfigScope::Global, git_dir, on_error)?;
        }
        Ok(())
    }

    /// Whether the file `config` itself, not one that it includes, turns on
    /// `config.worktree`.
    fn worktree_config_in(&self, config: &Path) -> bool {
        self.entries
            .iter()
            .rfind(|e| e.key == "extensions.worktreeconfig" && e.origin.as_deref() == Some(config))
            .is_some_and(|e| parse_bool(e.value.as_deref().unwrap_or("true")) == Some(true))
    }

    /// A file that nothing includes.
    fn add_top(
        &mut self,
        file: &ConfigFile,
        scope: ConfigScope,
        git_dir: Option<&Path>,
        on_error: &mut OnError<'_>,
    ) -> Result<(), ConfigError> {
        let warning = |why: &str| format!("warning: unable to access '{}': {why}", file.shown);
        let refused = match text_of(&file.path) {
            Ok(Some(text)) => return self.add_text(&text, file, scope, git_dir, 0, on_error),
            Ok(None) => return Ok(()),
            // Measured: git goes on without a global file that it may not read.
            Err(Unread::Denied(_)) if scope == ConfigScope::Global => return Ok(()),
            Err(Unread::Directory) => ConfigError::Directory {
                before: vec![warning(DIRECTORY)],
            },
            Err(Unread::Denied(why)) => ConfigError::Refused {
                // Measured: a warning first for a file of the repository.
                before: match scope {
                    ConfigScope::Local | ConfigScope::Worktree => vec![warning(&why)],
                    _ => Vec::new(),
                },
                why: format!("unable to access '{}': {why}", file.shown),
            },
        };
        on_error(refused)
    }

    /// A setting of the environment or of `-c`. An `include.path` there counts too.
    fn add_setting(
        &mut self,
        key: String,
        value: Option<String>,
        scope: ConfigScope,
        git_dir: Option<&Path>,
        on_error: &mut OnError<'_>,
    ) -> Result<(), ConfigError> {
        self.push(key, value, scope);
        let Some(entry) = self.entries.last() else {
            return Ok(());
        };
        if self.no_includes || !includes(&entry.key, Path::new(""), git_dir) {
            return Ok(());
        }
        let Some(path) = entry.value.as_deref().map(expand_path) else {
            return on_error(ConfigError::command_line(NO_INCLUDE_PATH.into()));
        };
        if path.is_relative() {
            let why = "error: relative config includes must come from files";
            return on_error(ConfigError::command_line(why.into()));
        }
        let file = ConfigFile::at(path);
        match self.add_included(&file, None, scope, git_dir, 0, on_error) {
            Ok(Some(warning)) => on_error(ConfigError::command_line(warning)),
            Ok(None) => Ok(()),
            Err(refused) => Err(refused),
        }
    }

    /// Load with the repository found by walking up from `start`, or the one that
    /// `--git-dir` or `GIT_DIR` names.
    pub fn load_discovered(start: &Path) -> Self {
        Self::load(discover_git_dir(start).as_deref())
    }

    pub fn push(&mut self, key: String, value: Option<String>, scope: ConfigScope) {
        self.entries.push(ConfigEntry {
            key: normalize_key(&key),
            value,
            scope,
            origin: None,
            shown: None,
        });
    }

    /// Parse `path` and append its entries (following `include.path`).
    pub fn add_file(&mut self, path: &Path, scope: ConfigScope) -> Result<(), ConfigError> {
        self.add_file_with_git_dir(path, scope, None)
    }

    /// Parse `path` and append its entries, following both unconditional
    /// `[include]` and conditional `[includeIf]` evaluated against `git_dir`.
    pub fn add_file_with_git_dir(
        &mut self,
        path: &Path,
        scope: ConfigScope,
        git_dir: Option<&Path>,
    ) -> Result<(), ConfigError> {
        let file = ConfigFile::at(path.to_path_buf());
        self.add_top(&file, scope, git_dir, &mut Err)
    }

    /// The keys of `text` up to the first error. When the caller goes on after a bad line,
    /// none of them counts.
    fn add_text(
        &mut self,
        text: &[u8],
        file: &ConfigFile,
        scope: ConfigScope,
        git_dir: Option<&Path>,
        depth: usize,
        on_error: &mut OnError<'_>,
    ) -> Result<(), ConfigError> {
        let before = self.entries.len();
        let bad_line = |line, before| ConfigError::Line {
            before,
            file: file.shown.clone(),
            line,
        };
        for entry in Entries::new(text) {
            let entry = match entry {
                Ok(entry) => RawEntry::from(entry),
                Err(line) => {
                    on_error(bad_line(line, Vec::new()))?;
                    self.entries.truncate(before);
                    return Ok(());
                }
            };
            let path = match !self.no_includes && includes(&entry.key, &file.path, git_dir) {
                true => Some(entry.value.as_deref().map(expand_path)),
                false => None,
            };
            self.entries.push(ConfigEntry {
                key: entry.key,
                value: entry.value,
                scope,
                origin: Some(file.path.clone()),
                shown: Some(file.shown.clone()),
            });
            let Some(path) = path else {
                continue;
            };
            let Some(path) = path else {
                on_error(bad_line(entry.line, vec![NO_INCLUDE_PATH.into()]))?;
                continue;
            };
            let included = file.included(&path);
            let found =
                self.add_included(&included, Some(file), scope, git_dir, depth, on_error)?;
            if let Some(warning) = found {
                on_error(bad_line(entry.line, vec![warning]))?;
            }
        }
        Ok(())
    }

    /// The file that `from` includes, or the command line. `Some` is the warning of a file
    /// that is a directory; the line that includes it is bad then.
    fn add_included(
        &mut self,
        file: &ConfigFile,
        from: Option<&ConfigFile>,
        scope: ConfigScope,
        git_dir: Option<&Path>,
        depth: usize,
        on_error: &mut OnError<'_>,
    ) -> Result<Option<String>, ConfigError> {
        let text = match text_of(&file.path) {
            Ok(None) => return Ok(None),
            Ok(Some(text)) => Ok(text),
            Err(unread) => Err(unread),
        };
        if depth >= MAX_INCLUDE_DEPTH {
            on_error(ConfigError::refused(format!(
                "exceeded maximum include depth ({MAX_INCLUDE_DEPTH}) while including\n\t{}\nfrom\n\t{}\nThis might be due to circular includes.",
                file.shown,
                from.map_or("command line", |from| &from.shown),
            )))?;
            return Ok(None);
        }
        match text {
            Ok(text) => self.add_text(&text, file, scope, git_dir, depth + 1, on_error)?,
            Err(Unread::Directory) => {
                let warning = format!("warning: unable to access '{}': {DIRECTORY}", file.shown);
                return Ok(Some(warning));
            }
            Err(Unread::Denied(why)) => on_error(ConfigError::refused(format!(
                "unable to access '{}': {why}",
                file.shown
            )))?,
        }
        Ok(None)
    }

    pub fn entries(&self) -> &[ConfigEntry] {
        &self.entries
    }

    /// Last value for `key` (bare `name` reads as `"true"`).
    pub fn get(&self, key: &str) -> Option<String> {
        let key = normalize_key(key);
        self.entries
            .iter()
            .rev()
            .find(|e| e.key == key)
            .map(|e| e.value.clone().unwrap_or_else(|| "true".into()))
    }

    /// All values for a multi-valued `key`, in precedence order.
    pub fn get_all(&self, key: &str) -> Vec<String> {
        let key = normalize_key(key);
        self.entries
            .iter()
            .filter(|e| e.key == key)
            .map(|e| e.value.clone().unwrap_or_else(|| "true".into()))
            .collect()
    }

    pub fn get_bool(&self, key: &str) -> Option<bool> {
        self.get(key).and_then(|v| parse_bool(&v))
    }

    /// Return whether `core.autocrlf` enables CRLF-to-LF normalization on check-in (`true` or `input`).
    pub fn autocrlf_to_lf(&self) -> bool {
        match self.get("core.autocrlf") {
            Some(v) => {
                let t = v.trim();
                t.eq_ignore_ascii_case("input") || parse_bool(t) == Some(true)
            }
            None => false,
        }
    }

    /// `~` / `~/` expanded path value.
    pub fn get_path(&self, key: &str) -> Option<PathBuf> {
        self.get(key)
            .filter(|v| !v.is_empty())
            .map(|v| expand_path(&v))
    }

    /// All `(subsection_key_suffix, value)` pairs whose key starts with `prefix.`
    /// and ends with `.suffix` — e.g. `url.*.insteadof`.
    pub fn subsections(&self, section: &str, name: &str) -> Vec<(String, String)> {
        let section = section.to_ascii_lowercase();
        let name = name.to_ascii_lowercase();
        let mut out = Vec::new();
        for e in &self.entries {
            let Some(rest) = e.key.strip_prefix(&format!("{section}.")) else {
                continue;
            };
            let Some(sub) = rest.strip_suffix(&format!(".{name}")) else {
                continue;
            };
            out.push((
                sub.to_string(),
                e.value.clone().unwrap_or_else(|| "true".into()),
            ));
        }
        out
    }
}

/// git-config boolean (§Values: boolean).
pub fn parse_bool(v: &str) -> Option<bool> {
    config_bool(Some(v.as_bytes()))
}

/// Normalize `Section.Sub.Name` → `section.Sub.name` (subsection case kept).
fn normalize_key(key: &str) -> String {
    let Some(first) = key.find('.') else {
        return key.to_ascii_lowercase();
    };
    let last = key.rfind('.').unwrap_or(first);
    if first == last {
        return key.to_ascii_lowercase();
    }
    format!(
        "{}.{}.{}",
        key[..first].to_ascii_lowercase(),
        &key[first + 1..last],
        key[last + 1..].to_ascii_lowercase()
    )
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn expand_path(v: &str) -> PathBuf {
    if v == "~" {
        return home_dir().unwrap_or_else(|| PathBuf::from(v));
    }
    if let Some(rest) = v.strip_prefix("~/")
        && let Some(h) = home_dir()
    {
        return h.join(rest);
    }
    PathBuf::from(v)
}

fn system_config_paths() -> Vec<PathBuf> {
    if let Some(p) = env::var_os("GIT_CONFIG_SYSTEM") {
        return vec![PathBuf::from(p)];
    }
    if cfg!(unix) {
        vec![PathBuf::from("/etc/gitconfig")]
    } else {
        let mut out = Vec::new();
        // Git for Windows installs its system config under `<prefix>/etc/gitconfig`
        // (setting defaults such as `core.autocrlf = true`) and also supports
        // `%PROGRAMDATA%\Git\config` as a machine-wide override.
        if let Some(pf) = env::var_os("PROGRAMFILES") {
            let base = PathBuf::from(pf).join("Git");
            out.push(base.join("etc").join("gitconfig"));
            out.push(base.join("mingw64").join("etc").join("gitconfig"));
        }
        if let Some(pf86) = env::var_os("PROGRAMFILES(X86)") {
            let p = PathBuf::from(pf86)
                .join("Git")
                .join("etc")
                .join("gitconfig");
            if !out.contains(&p) {
                out.push(p);
            }
        }
        if let Some(pd) = env::var_os("PROGRAMDATA") {
            out.push(PathBuf::from(pd).join("Git").join("config"));
        }
        out
    }
}

/// Global files in read order: XDG then `~/.gitconfig`; `GIT_CONFIG_GLOBAL` replaces both.
fn global_config_paths() -> Vec<PathBuf> {
    if let Some(p) = env::var_os("GIT_CONFIG_GLOBAL") {
        return vec![PathBuf::from(p)];
    }
    let mut out = Vec::new();
    let xdg = env::var_os("XDG_CONFIG_HOME")
        .filter(|x| !x.is_empty())
        .map(PathBuf::from)
        .or_else(|| home_dir().map(|h| h.join(".config")));
    if let Some(x) = xdg {
        out.push(x.join("git").join("config"));
    }
    if let Some(h) = home_dir() {
        out.push(h.join(".gitconfig"));
    }
    out
}

/// The git directory that the option `--git-dir` names, absolute from the first question on: a
/// command can go to another directory later.
static NAMED_GIT_DIR: Mutex<Option<PathBuf>> = Mutex::new(None);

/// Whether the command works in another repository than the one that was named.
static IN_ANOTHER: AtomicBool = AtomicBool::new(false);

/// Take the settings of `git_dir` from now on, whatever directory a command starts in: the
/// option `--git-dir` counts like `GIT_DIR`, and before it.
///
/// Cite: <https://git-scm.com/docs/git#Documentation/git.txt---git-dirpath>.
pub fn name_git_dir(git_dir: &Path) {
    if let Ok(mut named) = NAMED_GIT_DIR.lock() {
        *named = Some(git_dir.to_path_buf());
    }
}

/// Run `work`, which works in another repository, as in a submodule: the settings are those of
/// the repository found from the current directory, not of the named one.
pub fn in_another_repository<T>(work: impl FnOnce() -> T) -> T {
    let before = IN_ANOTHER.swap(true, Ordering::Relaxed);
    let done = work();
    IN_ANOTHER.store(before, Ordering::Relaxed);
    done
}

/// Whether [`in_another_repository`] is at work.
pub fn is_in_another_repository() -> bool {
    IN_ANOTHER.load(Ordering::Relaxed)
}

/// What `--git-dir` or else `GIT_DIR` names.
fn named_git_dir() -> Option<PathBuf> {
    if IN_ANOTHER.load(Ordering::Relaxed) {
        return None;
    }
    if let Ok(mut named) = NAMED_GIT_DIR.lock()
        && let Some(dir) = named.as_mut()
    {
        if dir.is_relative()
            && let Ok(here) = env::current_dir()
        {
            *dir = here.join(&*dir);
        }
        return Some(dir.clone());
    }
    let dir = env::var_os("GIT_DIR").filter(|dir| !dir.is_empty())?;
    Some(PathBuf::from(dir))
}

/// The git directory that `--git-dir` or `GIT_DIR` names, or the nearest `.git` (dir or gitfile)
/// walking up from `start`.
pub fn discover_git_dir(start: &Path) -> Option<PathBuf> {
    if let Some(named) = named_git_dir() {
        return Some(named);
    }
    let mut cur = Some(start);
    while let Some(dir) = cur {
        let dotgit = dir.join(".git");
        if dotgit.is_dir() {
            return Some(dotgit);
        }
        if dotgit.is_file()
            && let Ok(text) = fs::read_to_string(&dotgit)
            && let Some(line) = text.lines().next()
            && let Some(p) = line.trim().strip_prefix("gitdir:")
        {
            let p = PathBuf::from(p.trim());
            let resolved = if p.is_relative() { dir.join(p) } else { p };
            return Some(fs::canonicalize(&resolved).unwrap_or(resolved));
        }
        cur = dir.parent();
    }
    None
}

/// The git directory of the repository that the command works on.
static STARTED_IN: std::sync::OnceLock<PathBuf> = std::sync::OnceLock::new();

/// Let `GIT_COMMON_DIR` count for the repository `git_dir` only, the first one that this
/// process opens for a command. Another one, such as a submodule, has its own settings.
pub fn common_dir_for_started_in(git_dir: &Path) {
    let _ = STARTED_IN.set(git_dir.to_path_buf());
}

/// The directory that `GIT_COMMON_DIR` names, seen from where the command was when it first
/// asked: the start directory may be gone later.
fn named_common_dir() -> Option<PathBuf> {
    static NAMED: OnceLock<Option<PathBuf>> = OnceLock::new();
    NAMED
        .get_or_init(|| {
            let named = PathBuf::from(env::var_os("GIT_COMMON_DIR").filter(|v| !v.is_empty())?);
            Some(fs::canonicalize(&named).unwrap_or(named))
        })
        .clone()
}

/// Resolve the common Git directory for `git_dir` (`$GIT_COMMON_DIR`, then
/// `<git_dir>/commondir`, else `git_dir` itself).
///
/// Cite: <https://git-scm.com/docs/gitrepository-layout> (`commondir`).
pub fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    let counts = STARTED_IN
        .get()
        .is_none_or(|started_in| !paths_differ(started_in, git_dir));
    if counts && let Some(named) = named_common_dir() {
        return named;
    }
    let commondir_file = git_dir.join("commondir");
    if let Ok(text) = fs::read_to_string(&commondir_file)
        && let Some(line) = text
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
    {
        let p = PathBuf::from(line);
        let resolved = if p.is_absolute() { p } else { git_dir.join(p) };
        return fs::canonicalize(&resolved).unwrap_or(resolved);
    }
    git_dir.to_path_buf()
}

fn paths_differ(a: &Path, b: &Path) -> bool {
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca != cb,
        _ => a != b,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn precedence_last_wins_and_case() {
        let mut s = ConfigSet::new();
        s.push("User.Name".into(), Some("a".into()), ConfigScope::Global);
        s.push("user.name".into(), Some("b".into()), ConfigScope::Local);
        s.push(
            "url.HTTPS://x/.insteadOf".into(),
            Some("git@x:".into()),
            ConfigScope::Env,
        );
        assert_eq!(s.get("user.NAME").as_deref(), Some("b"));
        assert_eq!(
            s.subsections("url", "insteadof"),
            vec![("HTTPS://x/".to_string(), "git@x:".to_string())]
        );
    }

    #[test]
    fn file_include_and_bool() {
        let dir = tempfile::tempdir().unwrap();
        fs::write(dir.path().join("inc"), "[commit]\n\tgpgsign\n").unwrap();
        fs::write(
            dir.path().join("main"),
            "[include]\n\tpath = inc\n[user]\n\tname = N\n",
        )
        .unwrap();
        let mut s = ConfigSet::new();
        s.add_file(&dir.path().join("main"), ConfigScope::Global)
            .unwrap();
        assert_eq!(s.get_bool("commit.gpgsign"), Some(true));
        assert_eq!(s.get("user.name").as_deref(), Some("N"));
    }

    /// The configuration of a repository whose directory messages call `.git`, or its error.
    fn own(files: &[(&str, &str)]) -> Result<ConfigSet, String> {
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path();
        for (name, text) in files {
            let path = dir.join(name);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            match *text {
                "<directory>" => fs::create_dir(&path).unwrap(),
                text => fs::write(&path, text).unwrap(),
            }
        }
        let place = ConfigPlace::named(dir, ".git", dir, ".git");
        let mut set = ConfigSet::new();
        set.add_top(place.config(), ConfigScope::Local, Some(dir), &mut Err)
            .map_err(|e| e.to_string())?;
        Ok(set)
    }

    #[test]
    fn what_git_refuses_is_an_error_with_its_words() {
        let include = |path: &str| format!("[include]\n\tpath = {path}\n");
        let deep: Vec<(String, String)> = (1..=11)
            .map(|n| (format!("i{n}"), include(&format!("i{}", n + 1))))
            .collect();
        let chain = |last: &str| {
            let mut files = vec![("config".to_string(), include("i1"))];
            files.extend(deep.iter().take_while(|(name, _)| name != last).cloned());
            files.push((last.to_string(), "[a]\n\tb = 1\n".into()));
            files
        };
        let read = |files: &[(String, String)]| {
            let files: Vec<_> = files
                .iter()
                .map(|(n, t)| (n.as_str(), t.as_str()))
                .collect();
            own(&files)
        };
        assert_eq!(
            read(&chain("i10")).unwrap().get("a.b").as_deref(),
            Some("1")
        );
        assert_eq!(
            read(&chain("i11")).unwrap_err(),
            "fatal: exceeded maximum include depth (10) while including\n\t.git/i11\nfrom\n\t.git/i10\nThis might be due to circular includes."
        );
        let inc = include("d/inc");
        for (files, want) in [
            (
                vec![("config", "[a]\n%\n")],
                "fatal: bad config line 2 in file .git/config",
            ),
            (
                vec![("config", inc.as_str()), ("d/inc", "%\n")],
                "fatal: bad config line 1 in file .git/d/inc",
            ),
            (
                vec![("config", inc.as_str()), ("d/inc", "<directory>")],
                "warning: unable to access '.git/d/inc': Is a directory\nfatal: bad config line 2 in file .git/config",
            ),
            (
                vec![("config", "[a]\n\tb = 1\n[include]\n\tpath\n")],
                "error: missing value for 'include.path'\nfatal: bad config line 4 in file .git/config",
            ),
            (
                vec![("config", "<directory>")],
                "warning: unable to access '.git/config': Is a directory\nfatal: unknown error occurred while reading the configuration files",
            ),
        ] {
            assert_eq!(own(&files).unwrap_err(), want);
        }
        for files in [
            vec![],
            vec![("config", inc.as_str())],
            vec![("config", "[includeIf \"gitdir:/none/\"]\n\tpath\n")],
        ] {
            assert!(own(&files).is_ok(), "{files:?}");
        }
    }

    #[test]
    fn a_reader_that_goes_on_takes_nothing_from_a_bad_file() {
        let tmp = tempfile::tempdir().unwrap();
        let path = tmp.path().join("config");
        fs::write(&path, "[a]\n\tb = 1\n%\n").unwrap();
        let mut set = ConfigSet::new();
        let mut errors = 0;
        let mut go_on = |_| {
            errors += 1;
            Ok(())
        };
        let file = ConfigFile::at(path);
        set.add_top(&file, ConfigScope::Local, None, &mut go_on)
            .unwrap();
        assert!(set.entries().is_empty());
        assert_eq!(errors, 1);
    }

    #[test]
    fn only_the_own_file_turns_on_the_worktree_file() {
        let on = "[extensions]\n\tworktreeConfig = true\n";
        for (files, want) in [
            (vec![("config", on)], true),
            (
                vec![("config", "[include]\n\tpath = inc\n"), ("inc", on)],
                false,
            ),
        ] {
            let set = own(&files).unwrap();
            let config = set.entries()[0].origin.clone().unwrap();
            let config = config.with_file_name("config");
            assert_eq!(set.worktree_config_in(&config), want, "{files:?}");
        }
    }

    #[test]
    fn linked_worktree_reads_common_config_and_worktree_overrides() {
        let root = tempfile::tempdir().unwrap();
        let main_git = root.path().join("main/.git");
        let wt_admin = main_git.join("worktrees/wt1");
        let wt_tree = root.path().join("wt1");
        let wt_nested = wt_tree.join("crates/sub");
        fs::create_dir_all(&wt_admin).unwrap();
        fs::create_dir_all(&wt_nested).unwrap();

        // Main repository config under common_dir (no config under wt_admin).
        fs::write(
            main_git.join("config"),
            "[user]\n\tname = Common Author\n\temail = common@example.com\n[core]\n\tautocrlf = false\n",
        )
        .unwrap();
        // Linked worktree gitfile + relative commondir pointer.
        fs::write(wt_admin.join("commondir"), "../..\n").unwrap();
        fs::write(
            wt_tree.join(".git"),
            format!("gitdir: {}\n", wt_admin.display()),
        )
        .unwrap();

        // Both direct load(wt_admin) and load_discovered(nested subdir) read common_dir/config.
        let cfg_direct = ConfigSet::load(Some(&wt_admin));
        assert_eq!(
            cfg_direct.get("user.name").as_deref(),
            Some("Common Author")
        );
        assert_eq!(
            cfg_direct.get("user.email").as_deref(),
            Some("common@example.com")
        );
        assert_eq!(cfg_direct.get_bool("core.autocrlf"), Some(false));

        if env::var_os("GIT_DIR").is_none() {
            let cfg_disc = ConfigSet::load_discovered(&wt_nested);
            assert_eq!(cfg_disc.get("user.name").as_deref(), Some("Common Author"));
            assert_eq!(
                cfg_disc.get("user.email").as_deref(),
                Some("common@example.com")
            );
        }

        // `<gitdir>/config.worktree` is not read without the extension.
        fs::write(
            wt_admin.join("config.worktree"),
            "[user]\n\tname = Worktree Author\n[core]\n\tsparseCheckout = true\n",
        )
        .unwrap();
        let cfg_off = ConfigSet::load(Some(&wt_admin));
        assert_eq!(cfg_off.get("user.name").as_deref(), Some("Common Author"));
        assert_eq!(cfg_off.get("core.sparseCheckout"), None);

        // With it, the file overrides common_dir/config while preserving un-overridden keys.
        let shared = fs::read_to_string(main_git.join("config")).unwrap();
        let on = "[extensions]\n\tworktreeConfig = true\n";
        fs::write(main_git.join("config"), shared + on).unwrap();
        let cfg_overlay = ConfigSet::load(Some(&wt_admin));
        assert_eq!(
            cfg_overlay.get("user.name").as_deref(),
            Some("Worktree Author")
        );
        assert_eq!(
            cfg_overlay.get("user.email").as_deref(),
            Some("common@example.com")
        );
        assert_eq!(cfg_overlay.get_bool("core.sparseCheckout"), Some(true));
        assert_eq!(cfg_overlay.get_bool("core.autocrlf"), Some(false));

        if env::var_os("GIT_DIR").is_none() {
            let cfg_disc_overlay = ConfigSet::load_discovered(&wt_nested);
            assert_eq!(
                cfg_disc_overlay.get("user.name").as_deref(),
                Some("Worktree Author")
            );
            assert_eq!(
                cfg_disc_overlay.get("user.email").as_deref(),
                Some("common@example.com")
            );
        }
    }

    #[test]
    fn include_if_gitdir_icase_and_onbranch_preserve_origin_and_scope() {
        let root = tempfile::tempdir().unwrap();
        let work_git = root.path().join("work/proj/.git");
        let other_git = root.path().join("other/proj/.git");
        fs::create_dir_all(&work_git).unwrap();
        fs::create_dir_all(&other_git).unwrap();
        fs::write(work_git.join("HEAD"), "ref: refs/heads/feature/demo\n").unwrap();
        fs::write(other_git.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let inc_work = root.path().join("inc-work.gitconfig");
        let inc_icase = root.path().join("inc-icase.gitconfig");
        let inc_branch = root.path().join("inc-branch.gitconfig");
        fs::write(
            &inc_work,
            "[user]\n\temail = work@example.invalid\n[custom]\n\torg = acme\n",
        )
        .unwrap();
        fs::write(&inc_icase, "[custom]\n\ticase = yes\n").unwrap();
        fs::write(&inc_branch, "[custom]\n\tbranch = feat\n").unwrap();

        let work_dir = root.path().join("work");
        let work_posix = format!(
            "{}/",
            work_dir
                .to_string_lossy()
                .replace('\\', "/")
                .trim_end_matches('/')
        );
        let global_cfg = root.path().join("global.gitconfig");
        fs::write(
            &global_cfg,
            format!(
                "[user]\n\temail = base@example.invalid\n\
                 [includeIf \"gitdir:{work_posix}\"]\n\tpath = {}\n\
                 [includeIf \"gitdir/i:{}\"]\n\tpath = {}\n\
                 [includeIf \"onbranch:feature/\"]\n\tpath = {}\n",
                inc_work.to_string_lossy().replace('\\', "/"),
                work_posix.to_uppercase(),
                inc_icase.to_string_lossy().replace('\\', "/"),
                inc_branch.to_string_lossy().replace('\\', "/"),
            ),
        )
        .unwrap();

        let mut set_work = ConfigSet::new();
        set_work
            .add_file_with_git_dir(&global_cfg, ConfigScope::Global, Some(&work_git))
            .unwrap();
        assert_eq!(
            set_work.get("user.email").as_deref(),
            Some("work@example.invalid")
        );
        assert_eq!(set_work.get("custom.org").as_deref(), Some("acme"));
        assert_eq!(set_work.get("custom.icase").as_deref(), Some("yes"));
        assert_eq!(set_work.get("custom.branch").as_deref(), Some("feat"));
        let org_entry = set_work
            .entries()
            .iter()
            .rfind(|e| e.key == "custom.org")
            .unwrap();
        assert_eq!(org_entry.scope, ConfigScope::Global);
        assert_eq!(
            org_entry.origin.as_deref().and_then(Path::file_name),
            inc_work.file_name()
        );

        let mut set_other = ConfigSet::new();
        set_other
            .add_file_with_git_dir(&global_cfg, ConfigScope::Global, Some(&other_git))
            .unwrap();
        assert_eq!(
            set_other.get("user.email").as_deref(),
            Some("base@example.invalid")
        );
        assert_eq!(set_other.get("custom.org"), None);
        assert_eq!(set_other.get("custom.icase"), None);
        assert_eq!(set_other.get("custom.branch"), None);
    }
}
