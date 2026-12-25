//! Config file discovery, scope resolution, and recursive include loading.

use super::types::bool_value;
use crate::error::{CliError, CliResult};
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
                    scope: "worktree",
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
    match p.strip_prefix(&cwd) {
        Ok(r) if p.is_absolute() => r.display().to_string(),
        _ => p.display().to_string(),
    }
}

fn load_file(
    path: &Path,
    scope: &'static str,
    includes: bool,
    git_dir: Option<&Path>,
    depth: usize,
    out: &mut Vec<Ent>,
    must_exist: bool,
) -> CliResult<()> {
    let text = match fs::read(path) {
        Ok(b) => String::from_utf8_lossy(&b).into_owned(),
        Err(e) => {
            if must_exist {
                return Err(CliError::fatal(format!(
                    "unable to read config file '{}': {}",
                    path.display(),
                    io_reason(&e)
                )));
            }
            return Ok(());
        }
    };
    let entries = arks_config::parse_config_text(&text).map_err(|e| {
        CliError::fatal(format!(
            "bad config line {} in file {}",
            e.line,
            shown(path)
        ))
    })?;
    for e in entries {
        let should_include = if includes && depth < 10 {
            if e.key == "include.path" {
                true
            } else if let Some(cond) = arks_config::include_if_condition(&e.key) {
                arks_config::include_if_matches(cond, path, git_dir)
            } else {
                false
            }
        } else {
            false
        };
        if should_include && let Some(v) = e.value.as_deref() {
            let inc = expand_tilde(v);
            let inc = if inc.is_relative() {
                path.parent().unwrap_or(Path::new(".")).join(inc)
            } else {
                inc
            };
            out.push(Ent {
                key: e.key.clone(),
                value: e.value.clone(),
                scope,
                origin: format!("file:{}", shown(path)),
            });
            load_file(&inc, scope, includes, git_dir, depth + 1, out, false)?;
            continue;
        }
        out.push(Ent {
            key: e.key,
            value: e.value,
            scope,
            origin: format!("file:{}", shown(path)),
        });
    }
    Ok(())
}

pub(super) fn io_reason(e: &std::io::Error) -> &'static str {
    match e.kind() {
        std::io::ErrorKind::NotFound => "No such file or directory",
        std::io::ErrorKind::PermissionDenied => "Permission denied",
        _ => "Input/output error",
    }
}

pub(super) fn load(loc: &Loc, includes: bool) -> CliResult<Vec<Ent>> {
    let mut out = Vec::new();
    match loc {
        Loc::File { path, scope } => {
            let must = *scope == "command";
            let gd = git_dir()?;
            load_file(path, scope, includes, gd.as_deref(), 0, &mut out, must)?;
        }
        Loc::Blob(spec) => {
            let repo = crate::util::open_repo()?;
            let oid = crate::cmd::shared::resolve_rev(&repo, spec)
                .map_err(|_| CliError::fatal(format!("unable to resolve config blob '{spec}'")))?;
            let obj = repo.get_object(&oid)?;
            let text = String::from_utf8_lossy(&obj.payload).into_owned();
            let entries = arks_config::parse_config_text(&text).map_err(|e| {
                CliError::Exit(
                    128,
                    format!(
                        "error: bad config line {} in blob {spec}\nfatal: error processing config file(s)",
                        e.line
                    ),
                )
            })?;
            for e in entries {
                out.push(Ent {
                    key: e.key,
                    value: e.value,
                    scope: "command",
                    origin: format!("blob:{spec}"),
                });
            }
        }
        Loc::Merged => {
            let gd = git_dir()?;
            let nosystem = std::env::var("GIT_CONFIG_NOSYSTEM")
                .map(|v| bool_value(Some(&v)).unwrap_or(true))
                .unwrap_or(false);
            if !nosystem {
                load_file(
                    &system_path(),
                    "system",
                    includes,
                    gd.as_deref(),
                    0,
                    &mut out,
                    false,
                )?;
            }
            for p in global_paths() {
                load_file(&p, "global", includes, gd.as_deref(), 0, &mut out, false)?;
            }
            if let Some(ref gd) = gd {
                let common = common_dir(gd);
                load_file(
                    &common.join("config"),
                    "local",
                    includes,
                    Some(gd.as_path()),
                    0,
                    &mut out,
                    false,
                )?;
                if worktree_config_enabled(&common) {
                    load_file(
                        &gd.join("config.worktree"),
                        "worktree",
                        includes,
                        Some(gd.as_path()),
                        0,
                        &mut out,
                        false,
                    )?;
                }
            }
            // Environment (`GIT_CONFIG_COUNT`) and `-c` / `GIT_CONFIG_PARAMETERS`.
            let set = arks_config::ConfigSet::load(None);
            for e in set.entries() {
                if matches!(
                    e.scope,
                    arks_config::ConfigScope::Env | arks_config::ConfigScope::Command
                ) {
                    out.push(Ent {
                        key: e.key.clone(),
                        value: e.value.clone(),
                        scope: "command",
                        origin: "command line:".into(),
                    });
                }
            }
        }
    }
    Ok(out)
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
