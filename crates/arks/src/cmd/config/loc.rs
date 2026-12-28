//! Config file discovery, scope resolution, and recursive include loading.

use super::types::bool_value;
use crate::cmd::mail::plain_io;
use crate::cmd::pathspec_args;
use crate::error::{CliError, CliResult};
use arks_config::{ConfigEntry, ConfigFile, ConfigScope, ConfigSet};
use std::fs;
use std::path::{Path, PathBuf};

/// Where to read or write.
#[derive(Debug, Clone)]
pub(super) enum Loc {
    /// Merged view (system, global, local, worktree, command line).
    Merged,
    File {
        path: PathBuf,
        scope: &'static str,
    },
    Blob(String),
}

#[derive(Debug, Clone)]
pub(super) struct Ent {
    pub(super) key: String,
    pub(super) value: Option<String>,
    pub(super) scope: &'static str,
    pub(super) origin: String,
}

/// The git directory that `GIT_DIR` or `--git-dir` names, or that of the current directory. A
/// repository with a setting that git refuses ends the command. One with a newer format is
/// passed over.
pub(super) fn git_dir() -> CliResult<Option<PathBuf>> {
    match crate::util::open_repo_unchecked() {
        Ok(repo) => Ok(repo.map(|repo| repo.git_dir().to_path_buf())),
        Err(CliError::Exit(128, why)) if why.starts_with("fatal: ") => {
            let words = &why["fatal: ".len()..];
            if words.starts_with("not a git repository") && relative_common_dir() {
                return Ok(None);
            }
            if !words.starts_with(arks_repo::NEWER_FORMAT_VERSION) {
                return Err(CliError::Exit(128, why));
            }
            static WARNED: std::sync::Once = std::sync::Once::new();
            WARNED.call_once(|| eprintln!("warning: {words}"));
            Ok(None)
        }
        Err(_) => Ok(None),
    }
}

/// `GIT_COMMON_DIR` is relative. Where it leads to no repository, or to another one than that of
/// a linked work tree, the files of the user can still be read and written.
fn relative_common_dir() -> bool {
    std::env::var_os("GIT_COMMON_DIR")
        .is_some_and(|named| !named.is_empty() && Path::new(&named).is_relative())
}

/// Common directory for a (possibly linked-worktree) git dir.
pub(super) fn common_dir(gd: &Path) -> PathBuf {
    if let Some(named) = std::env::var_os("GIT_COMMON_DIR").filter(|named| !named.is_empty()) {
        return PathBuf::from(named);
    }
    match fs::read_to_string(gd.join("commondir")) {
        Ok(s) => {
            let p = PathBuf::from(s.trim());
            if p.is_relative() { gd.join(p) } else { p }
        }
        Err(_) => gd.to_path_buf(),
    }
}

fn worktree_config_enabled(common: &Path) -> bool {
    let text = fs::read_to_string(common.join("config")).unwrap_or_default();
    arks_config::parse_config_text(&text)
        .ok()
        .and_then(|es| {
            es.into_iter()
                .rev()
                .find(|e| e.key == "extensions.worktreeconfig")
        })
        .map(|e| bool_value(e.value.as_deref()).unwrap_or(false))
        .unwrap_or(false)
}

fn system_path() -> PathBuf {
    if let Some(p) = std::env::var_os("GIT_CONFIG_SYSTEM") {
        return PathBuf::from(p);
    }
    if cfg!(windows) {
        let pd = std::env::var("PROGRAMDATA").unwrap_or_else(|_| "C:\\ProgramData".into());
        PathBuf::from(pd).join("Git").join("config")
    } else {
        PathBuf::from("/etc/gitconfig")
    }
}

fn home() -> Option<PathBuf> {
    std::env::var_os("HOME")
        .or_else(|| std::env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn global_paths() -> Vec<PathBuf> {
    if let Some(p) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        return vec![PathBuf::from(p)];
    }
    let mut out = Vec::new();
    let xdg = std::env::var_os("XDG_CONFIG_HOME")
        .filter(|x| !x.is_empty())
        .map(PathBuf::from)
        .or_else(|| home().map(|h| h.join(".config")));
    if let Some(x) = xdg {
        out.push(x.join("git").join("config"));
    }
    if let Some(h) = home() {
        out.push(h.join(".gitconfig"));
    }
    out
}

/// `--global` write target: `GIT_CONFIG_GLOBAL`, else `~/.gitconfig` unless
/// only the XDG file exists.
fn global_write_path() -> CliResult<PathBuf> {
    if let Some(p) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        return Ok(PathBuf::from(p));
    }
    let paths = global_paths();
    let user = home()
        .map(|h| h.join(".gitconfig"))
        .ok_or_else(|| CliError::fatal("$HOME not set"))?;
    if !user.exists()
        && let Some(x) = paths.first().filter(|x| x.exists())
    {
        return Ok(x.clone());
    }
    Ok(user)
}

pub(super) fn resolve_loc(
    which: Option<&str>,
    file: Option<String>,
    blob: Option<String>,
) -> CliResult<Loc> {
    Ok(match which {
        None => match std::env::var_os("GIT_CONFIG") {
            Some(p) if !p.is_empty() => Loc::File {
                path: PathBuf::from(p),
                scope: "command",
            },
            _ => Loc::Merged,
        },
        Some("global") => Loc::File {
            path: global_write_path()?,
            scope: "global",
        },
        Some("system") => Loc::File {
            path: system_path(),
            scope: "system",
        },
        Some("local") => {
            let gd = git_dir()?.ok_or_else(|| {
                CliError::fatal("--local can only be used inside a git repository")
            })?;
            Loc::File {
                path: common_dir(&gd).join("config"),
                scope: "local",
            }
        }
        Some("worktree") => {
            let gd = git_dir()?.ok_or_else(|| {
                CliError::fatal("--worktree can only be used inside a git repository")
            })?;
            let common = common_dir(&gd);
            if worktree_config_enabled(&common) {
                Loc::File {
                    path: gd.join("config.worktree"),
                    scope: "local",
                }
            } else if common
                .join("worktrees")
                .read_dir()
                .map(|mut d| d.next().is_some())
                .unwrap_or(false)
            {
                return Err(CliError::fatal(
                    "--worktree cannot be used with multiple working trees unless the config\nextension worktreeConfig is enabled. Please read \"CONFIGURATION FILE\"\nsection in \"git help worktree\" for details",
                ));
            } else {
                Loc::File {
                    path: common.join("config"),
                    scope: "local",
                }
            }
        }
        Some("file") => Loc::File {
            path: PathBuf::from(file.unwrap_or_default()),
            scope: "command",
        },
        Some("blob") => Loc::Blob(blob.unwrap_or_default()),
        Some(_) => Loc::Merged,
    })
}

/// Display form of a config file path (relative to the cwd when below it).
pub(super) fn shown(p: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    // Windows gives the directory as it was named, while `p` can be the canonical name of it.
    let real = cwd.canonicalize().unwrap_or_default();
    let below = [&cwd, &real].map(|dir| p.strip_prefix(dir).ok());
    match below.into_iter().flatten().next() {
        Some(below) if p.is_absolute() => pathspec_args::shown(below),
        _ => pathspec_args::shown(p),
    }
}

/// The entries of a source, and why its reading ended early.
pub(super) struct Found {
    pub(super) entries: Vec<Ent>,
    pub(super) end: CliResult<()>,
}

/// The entries of `loc` for a lookup.
pub(super) fn load(loc: &Loc, includes: bool) -> CliResult<Vec<Ent>> {
    let found = find(loc, includes)?;
    match found.end {
        // Measured: a file that cannot be opened is as an empty one here, after the warning.
        Err(CliError::Exit(128, why)) if why.starts_with(UNREAD) => Ok(found.entries),
        // Measured: a lookup in a blob says so and answers from the lines before.
        Err(CliError::Exit(128, why)) if matches!(loc, Loc::Blob(_)) => {
            eprintln!("{}", why.lines().next().unwrap_or_default());
            Ok(found.entries)
        }
        end => end.map(|()| found.entries),
    }
}

const UNREAD: &str = "fatal: unable to read config file";

/// The entries of `loc` for `--list`, which shows those before the error too.
pub(super) fn find(loc: &Loc, includes: bool) -> CliResult<Found> {
    match loc {
        Loc::File { path, scope } => {
            let git_dir = git_dir()?;
            let file = named(path, scope);
            if let Err(why) = fs::read(path) {
                let (missing, why) = (why.kind() == std::io::ErrorKind::NotFound, plain_io(&why));
                if !missing {
                    eprintln!("warning: unable to access '{}': {why}", file.shown);
                }
                let end = Err(CliError::Exit(
                    128,
                    format!("{UNREAD} '{}': {why}", file.shown),
                ));
                return Ok(Found {
                    entries: Vec::new(),
                    end,
                });
            }
            let (set, read) =
                ConfigSet::read_file(&file, ConfigScope::Command, git_dir.as_deref(), includes);
            let entries = set.entries().iter().map(|e| ent(e, Some(scope))).collect();
            Ok(Found {
                entries,
                end: read.map_err(refused),
            })
        }
        Loc::Blob(spec) => blob(spec),
        Loc::Merged => {
            let place = git_dir()?.and_then(|_| crate::util::config_place());
            let set = ConfigSet::read_listed(place.as_ref(), includes).map_err(refused)?;
            Ok(Found {
                entries: set.entries().iter().map(|e| ent(e, None)).collect(),
                end: Ok(()),
            })
        }
    }
}

fn refused(why: arks_config::ConfigError) -> CliError {
    CliError::Exit(128, why.to_string())
}

fn ent(entry: &ConfigEntry, scope: Option<&'static str>) -> Ent {
    Ent {
        key: entry.key.clone(),
        value: entry.value.clone(),
        scope: scope.unwrap_or(match entry.scope {
            ConfigScope::System => "system",
            ConfigScope::Global => "global",
            ConfigScope::Local => "local",
            ConfigScope::Worktree => "worktree",
            ConfigScope::Env | ConfigScope::Command => "command",
        }),
        origin: match &entry.shown {
            Some(file) => format!("file:{file}"),
            None => "command line:".into(),
        },
    }
}

/// A file as git names it, which works from the top of the work tree: below it, the path of
/// the directory comes first.
pub(super) fn from_the_top(path: &Path) -> String {
    let below = || {
        let repo = crate::util::open_repo_unchecked().ok()??;
        let cwd = std::env::current_dir().ok()?;
        let below = cwd.strip_prefix(repo.work_tree()?).ok()?;
        Some(below.join(path).display().to_string())
    };
    match path.is_relative() {
        true => below().unwrap_or_else(|| path.display().to_string()),
        false => path.display().to_string(),
    }
}

fn named(path: &Path, scope: &str) -> ConfigFile {
    let place = crate::util::config_place().filter(|_| scope == "local");
    let own = place.map(|place| match path.ends_with("config.worktree") {
        true => place.worktree().clone(),
        false => place.config().clone(),
    });
    ConfigFile {
        path: path.to_path_buf(),
        shown: own.map_or_else(|| from_the_top(path), |file| file.shown),
    }
}

fn blob(spec: &str) -> CliResult<Found> {
    let failed = |why: String| {
        CliError::Exit(
            128,
            format!("error: {why}\nfatal: error processing config file(s)"),
        )
    };
    let repo = crate::util::open_repo()?;
    let Ok(oid) = crate::cmd::shared::resolve_rev(&repo, spec) else {
        return Ok(Found {
            entries: Vec::new(),
            end: Err(failed(format!("unable to resolve config blob '{spec}'"))),
        });
    };
    let object = repo.get_object(&oid)?;
    let (mut entries, mut end) = (Vec::new(), Ok(()));
    for entry in arks_config::Entries::new(&object.payload) {
        match entry {
            Ok(entry) => {
                let entry = arks_config::RawEntry::from(entry);
                entries.push(Ent {
                    key: entry.key,
                    value: entry.value,
                    scope: "command",
                    origin: format!("blob:{spec}"),
                });
            }
            Err(line) => end = Err(failed(format!("bad config line {line} in blob {spec}"))),
        }
    }
    Ok(Found { entries, end })
}

pub(super) fn io_reason(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::NotFound => "No such file or directory",
        std::io::ErrorKind::PermissionDenied => "Permission denied",
        _ => "Input/output error",
    }
}

pub(super) fn expand_tilde(v: &str) -> PathBuf {
    if v == "~" {
        return home().unwrap_or_else(|| PathBuf::from(v));
    }
    if let Some(rest) = v.strip_prefix("~/")
        && let Some(h) = home()
    {
        return h.join(rest);
    }
    PathBuf::from(v)
}
