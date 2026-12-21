//! Work-tree resolution for a git directory, as git(1) and git-config(1) describe it.
//!
//! - git(1) `--git-dir`: specifying the git directory "turns off the repository discovery
//!   ... and tells Git that you are at the top level of the working tree".
//!   <https://git-scm.com/docs/git#Documentation/git.txt---git-dirltpathgt>
//! - git-config(1) `core.worktree`: "can be overridden by the GIT_WORK_TREE environment
//!   variable and the --work-tree command-line option. The value can be an absolute path or
//!   relative to the path to the .git directory ... If --git-dir or GIT_DIR is specified but
//!   none of --work-tree, GIT_WORK_TREE and core.worktree is specified, the current working
//!   directory is regarded as the top level of your working tree." "If GIT_COMMON_DIR
//!   environment variable is set, core.worktree is ignored".
//!   <https://git-scm.com/docs/git-config#Documentation/git-config.txt-coreworktree>
//! - git-config(1) `core.bare`: "If true this repository is assumed to be bare and has no
//!   working directory associated with it."
//!   <https://git-scm.com/docs/git-config#Documentation/git-config.txt-corebare>
//!
//! Details the documents leave open follow stock git 2.43.0 as measured on the host
//! (advisory): `core.bare = true` with `core.worktree` warns and stays bare;
//! `GIT_WORK_TREE` wins over `core.bare = true`; without `extensions.worktreeConfig` the
//! repository config's `core.bare` and `core.worktree` are ignored for a git directory
//! with a `commondir` file (a linked worktree), and with it they apply to every git
//! directory and `config.worktree` overrides them; a repository is bare when `core.bare`
//! is not `false` and no work tree was found. A relative `core.worktree` is resolved as
//! git does it, by changing to the git directory and then to the value and reading the
//! current directory, so `..` is taken physically and a missing directory is fatal; any
//! other work tree may lack its last component only ("Invalid path" otherwise). An
//! invalid boolean in `core.bare` or `GIT_IMPLICIT_WORK_TREE` is fatal.

use std::path::{Path, PathBuf};

/// How the git directory was reached.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum GitDirReached {
    /// Named by `GIT_DIR` or `--git-dir`.
    Explicit,
    /// Found by discovery as `<dir>/.git` (a directory or a `gitdir:` file).
    DiscoveredIn(PathBuf),
    /// Found by discovery as a directory that is itself a git directory.
    DiscoveredGitDir,
}

/// `core.bare` and `core.worktree` as they apply to one git directory.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct CoreLayout {
    pub bare: Option<bool>,
    /// The value's bytes as a path: unchanged on Unix, as stock git uses them.
    pub worktree: Option<PathBuf>,
}

/// What the command line and the environment say about the work tree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WorkTreeRequest {
    /// `--work-tree` or `GIT_WORK_TREE`, already made absolute against `cwd`.
    pub work_tree: Option<PathBuf>,
    /// False under `--bare` (or `GIT_IMPLICIT_WORK_TREE=0`): an explicit git directory
    /// without a configured work tree then has none, instead of the current directory.
    /// An error is the fatal message for an invalid `GIT_IMPLICIT_WORK_TREE`, reported
    /// only when the value is needed, as stock git reads it.
    pub implicit_work_tree: Result<bool, String>,
    /// `--bare`: `core.bare` defaults to true when the configuration does not set it.
    pub bare_option: bool,
    /// The current directory, the work tree of last resort for an explicit git directory.
    pub cwd: PathBuf,
}

impl WorkTreeRequest {
    /// No command-line or environment input; for opening a repository found by discovery.
    pub fn discovery_only(cwd: PathBuf) -> Self {
        Self {
            work_tree: None,
            implicit_work_tree: Ok(true),
            bare_option: false,
            cwd,
        }
    }
}

/// The resolved work tree, and whether the configuration combined `core.bare = true`
/// with `core.worktree` (stock git warns "core.bare and core.worktree do not make sense").
/// `work_tree` is lexical here; [`realize_work_tree`] gives the path stock git uses.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedWorkTree {
    pub work_tree: Option<PathBuf>,
    /// The `core.worktree` value when the work tree came from it.
    pub from_core_worktree: Option<PathBuf>,
    pub core: CoreLayout,
    pub bare_and_worktree_conflict: bool,
}

/// Resolve the work tree of `git_dir` (absolute) reached as `reached`, without touching
/// the filesystem. An error is the fatal message for an invalid `GIT_IMPLICIT_WORK_TREE`.
pub fn resolve_work_tree(
    git_dir: &Path,
    reached: &GitDirReached,
    core: &CoreLayout,
    request: &WorkTreeRequest,
) -> Result<ResolvedWorkTree, String> {
    let mut core = core.clone();
    if core.bare.is_none() && request.bare_option {
        core.bare = Some(true);
    }
    let bare_cfg = core.bare == Some(true);
    let mut conflict = false;
    let mut from_core_worktree = None;
    let explicit = matches!(reached, GitDirReached::Explicit)
        || request.work_tree.is_some()
        || core.worktree.is_some();
    let work_tree = if explicit {
        if let Some(wt) = &request.work_tree {
            Some(wt.clone())
        } else if bare_cfg {
            conflict = core.worktree.is_some();
            None
        } else if let Some(cfg) = &core.worktree {
            from_core_worktree = Some(cfg.clone());
            Some(join_config_path(git_dir, cfg))
        } else if request.implicit_work_tree.clone()? {
            Some(request.cwd.clone())
        } else {
            None
        }
    } else {
        match reached {
            GitDirReached::DiscoveredIn(dir) if !bare_cfg => Some(dir.clone()),
            _ => None,
        }
    };
    Ok(ResolvedWorkTree {
        work_tree,
        from_core_worktree,
        core,
        bare_and_worktree_conflict: conflict,
    })
}

/// The work tree stock git uses for `resolved`, or its fatal message.
///
/// A relative `core.worktree` is resolved as git's `setup_explicit_git_dir` does: change
/// to the git directory, then to the value, and read the current directory, so `..` is
/// physical (a git directory reached through a symlink resolves against its target) and
/// a missing directory fails with "cannot chdir to '<value>'". Any other work tree is
/// taken through git's `real_pathdup`, which accepts a missing last component only and
/// otherwise fails with "Invalid path '<prefix>'".
pub fn realize_work_tree(
    git_dir: &Path,
    resolved: &ResolvedWorkTree,
) -> Result<Option<PathBuf>, String> {
    let Some(work_tree) = &resolved.work_tree else {
        return Ok(None);
    };
    if let Some(value) = &resolved.from_core_worktree
        && !value.is_absolute()
    {
        let chdir = |shown: &Path, target: &Path| -> Result<PathBuf, String> {
            let shown = shown.display();
            match std::fs::canonicalize(target) {
                Ok(p) if p.is_dir() => Ok(p),
                Ok(_) => Err(format!("cannot chdir to '{shown}': Not a directory")),
                Err(e) => Err(format!("cannot chdir to '{shown}': {}", os_message(&e))),
            }
        };
        let git_dir_real = chdir(git_dir, git_dir)?;
        return Ok(Some(without_verbatim_prefix(chdir(
            value,
            &git_dir_real.join(value),
        )?)));
    }
    #[cfg(unix)]
    {
        physical_path(work_tree).map(Some)
    }
    #[cfg(not(unix))]
    {
        // Windows keeps the path as given: a `subst` or mapped drive letter stays.
        check_real_path(work_tree)?;
        Ok(Some(work_tree.clone()))
    }
}

/// git's `strbuf_realpath` with the last component allowed to be missing, as stock git
/// resolves an absolute `core.worktree`, `GIT_WORK_TREE` or `--work-tree` (it changes
/// into the directory and reads it back): symlinks and `..` are resolved; a missing last
/// component is kept after its resolved parent; a missing earlier component is
/// `Invalid path '<resolved prefix>/<component>'` (measured: stock git 2.43.0, host,
/// advisory).
#[cfg(unix)]
fn physical_path(path: &Path) -> Result<PathBuf, String> {
    let invalid = |shown: &Path, e: &std::io::Error| {
        format!("Invalid path '{}': {}", shown.display(), os_message(e))
    };
    match std::fs::canonicalize(path) {
        Ok(p) => return Ok(p),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(invalid(path, &e)),
        Err(_) => {}
    }
    if let (Some(parent), Some(name)) = (path.parent(), path.file_name())
        && let Ok(p) = std::fs::canonicalize(parent)
    {
        return Ok(p.join(name));
    }
    // The deepest existing ancestor, resolved, and the component below it that is missing.
    let mut missing = path;
    for a in path.ancestors().skip(1) {
        if let Ok(real) = std::fs::canonicalize(a) {
            let next = missing.file_name().map(Path::new).unwrap_or(Path::new(""));
            let e = std::io::Error::from(std::io::ErrorKind::NotFound);
            return Err(invalid(&real.join(next), &e));
        }
        missing = a;
    }
    check_real_path(path).map(|()| path.to_path_buf())
}

/// git's `strbuf_realpath`: every component but the last must exist.
fn check_real_path(path: &Path) -> Result<(), String> {
    match std::fs::metadata(path) {
        Ok(_) => return Ok(()),
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            return Err(format!(
                "Invalid path '{}': {}",
                path.display(),
                os_message(&e)
            ));
        }
        Err(_) => {}
    }
    let mut ancestors: Vec<&Path> = path.ancestors().skip(1).collect();
    ancestors.reverse();
    for prefix in ancestors {
        if prefix.as_os_str().is_empty() {
            continue;
        }
        if let Err(e) = std::fs::metadata(prefix) {
            return Err(format!(
                "Invalid path '{}': {}",
                prefix.display(),
                os_message(&e)
            ));
        }
    }
    Ok(())
}

/// An OS error as git's `strerror` prints it: the C library's English text for the
/// errors a path lookup gives (Git for Windows prints the same, where the system message
/// would be localized), else the system message without Rust's " (os error N)" suffix.
fn os_message(e: &std::io::Error) -> String {
    use std::io::ErrorKind;
    match e.kind() {
        ErrorKind::NotFound => return "No such file or directory".into(),
        ErrorKind::NotADirectory => return "Not a directory".into(),
        ErrorKind::PermissionDenied => return "Permission denied".into(),
        _ => {}
    }
    let s = e.to_string();
    match s.rfind(" (os error ") {
        Some(at) => s[..at].to_string(),
        None => s,
    }
}

/// A canonical path without the Windows verbatim prefix: `\\?\C:\x` is `C:\x` and
/// `\\?\UNC\server\share\x` is `\\server\share\x`. Other paths are unchanged.
pub fn without_verbatim_prefix(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        return PathBuf::from(format!(r"\\{rest}"));
    }
    if let Some(rest) = s.strip_prefix(r"\\?\") {
        return PathBuf::from(rest);
    }
    path
}

/// git(1) `is_bare_repository`: bare unless `core.bare` is `false` or a work tree exists.
pub fn is_bare(core_bare: Option<bool>, work_tree: Option<&Path>) -> bool {
    core_bare != Some(false) && work_tree.is_none()
}

/// `core.worktree` is absolute or relative to the git directory.
fn join_config_path(git_dir: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        return p.to_path_buf();
    }
    normalize_lexically(&git_dir.join(p))
}

/// A config value's bytes as a path. On Unix the bytes are the path, as stock git uses
/// them (`\xff` stays one byte). On Windows a path is UTF-16 and git for Windows reads
/// config values as UTF-8, so bytes that are not UTF-8 are replaced (U+FFFD).
pub(crate) fn path_from_config_bytes(bytes: &[u8]) -> PathBuf {
    #[cfg(unix)]
    {
        use std::os::unix::ffi::OsStrExt;
        PathBuf::from(std::ffi::OsStr::from_bytes(bytes))
    }
    #[cfg(not(unix))]
    {
        PathBuf::from(String::from_utf8_lossy(bytes).into_owned())
    }
}

/// Remove `.` and resolve `..` without touching the filesystem, so a relative
/// `core.worktree` such as `../view` names the directory beside the git directory even
/// when it does not exist.
fn normalize_lexically(path: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in path.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

/// Parse a git-config boolean as stock git does (`git_parse_maybe_bool`): `true`/`yes`/`on`
/// and `false`/`no`/`off`/empty, case-insensitive, or an integer (true when not zero) as
/// [`parse_config_int`] reads it. A key with no `=` is true.
pub fn parse_config_bool(value: Option<&str>) -> Option<bool> {
    let Some(v) = value else {
        return Some(true);
    };
    match v.to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" => Some(true),
        "false" | "no" | "off" | "" => Some(false),
        _ => parse_config_int(v).map(|n| n != 0),
    }
}

/// Parse a git-config `int` as stock git does (`git_parse_int`): `strtoimax` with base 0
/// (leading white space and a sign allowed; `0x` hex, a leading `0` octal), then an
/// optional unit `k`, `m` or `g` (case-insensitive) and nothing after it; the scaled value
/// must lie within `-INT_MAX..=INT_MAX`.
pub fn parse_config_int(value: &str) -> Option<i64> {
    config_int(value).ok()
}

/// [`parse_config_int`] with git's reason for a value it rejects, as `die_bad_number`
/// words it: `invalid unit` (`EINVAL`: no digits, or a unit other than `k`, `m`, `g`) or
/// `out of range` (`ERANGE`: past `strtoimax`, checked before the unit, or past `INT_MAX`
/// once scaled).
pub fn config_int(value: &str) -> Result<i64, &'static str> {
    const INT_MAX: i128 = i32::MAX as i128;
    const INVALID: &str = "invalid unit";
    const RANGE: &str = "out of range";
    let s = value.trim_start_matches([' ', '\t', '\n', '\x0b', '\x0c', '\r']);
    let (negative, s) = match s.as_bytes().first() {
        Some(b'-') => (true, &s[1..]),
        Some(b'+') => (false, &s[1..]),
        _ => (false, s),
    };
    let hex_digits = s
        .strip_prefix("0x")
        .or_else(|| s.strip_prefix("0X"))
        .filter(|h| h.starts_with(|c: char| c.is_ascii_hexdigit()));
    let (radix, body) = match hex_digits {
        Some(h) => (16, h),
        None if s.starts_with('0') => (8, s),
        None => (10, s),
    };
    let len = body
        .find(|c: char| !c.is_digit(radix))
        .unwrap_or(body.len());
    if len == 0 {
        return Err(INVALID);
    }
    // Past `strtoimax`'s range is ERANGE in git; longer digit strings overflow here too.
    let magnitude = i128::from_str_radix(&body[..len], radix).map_err(|_| RANGE)?;
    if magnitude > i128::from(i64::MAX) + i128::from(negative) {
        return Err(RANGE);
    }
    let factor: i128 = match body[len..].to_ascii_lowercase().as_str() {
        "" => 1,
        "k" => 1 << 10,
        "m" => 1 << 20,
        "g" => 1 << 30,
        _ => return Err(INVALID),
    };
    let scaled = magnitude.checked_mul(factor).ok_or(RANGE)?;
    if scaled > INT_MAX {
        return Err(RANGE);
    }
    Ok(if negative { -scaled } else { scaled } as i64)
}

/// Apply the `[core]` `bare` and `worktree` keys of a config file's text to `core`
/// (later values win, as for any single-valued key), with git's config syntax
/// ([`crate::config_text`]). An error is stock git's fatal message: a line git cannot
/// parse, a `core.worktree` with no value, or a `core.bare` that is not a boolean.
pub(crate) fn read_core_layout(
    text: &[u8],
    file: &Path,
    core: &mut CoreLayout,
) -> Result<(), String> {
    let bad_line = |n: usize| format!("bad config line {n} in file {}", file.display());
    let entries = crate::config_text::parse(text).map_err(bad_line)?;
    for e in entries {
        if e.section != "core" || e.subsection.is_some() {
            continue;
        }
        match (e.key.as_str(), e.value) {
            ("bare", value) => match parse_config_bool(value.as_deref()) {
                Some(b) => core.bare = Some(b),
                None => {
                    return Err(format!(
                        "bad boolean config value '{}' for 'core.bare'",
                        value.unwrap_or_default()
                    ));
                }
            },
            ("worktree", Some(_)) => {
                core.worktree = Some(path_from_config_bytes(e.raw.as_deref().unwrap_or_default()));
            }
            ("worktree", None) => {
                // git reports the key with error() and then dies on the line.
                eprintln!("error: missing value for 'core.worktree'");
                return Err(bad_line(e.line));
            }
            _ => {}
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn abs(p: &str) -> PathBuf {
        if cfg!(windows) {
            PathBuf::from(format!("C:{}", p.replace('/', "\\")))
        } else {
            PathBuf::from(p)
        }
    }

    fn req(work_tree: Option<&str>) -> WorkTreeRequest {
        WorkTreeRequest {
            work_tree: work_tree.map(abs),
            implicit_work_tree: Ok(true),
            bare_option: false,
            cwd: abs("/cwd"),
        }
    }

    fn core(bare: Option<bool>, worktree: Option<&str>) -> CoreLayout {
        CoreLayout {
            bare,
            worktree: worktree.map(PathBuf::from),
        }
    }

    fn wt(reached: &GitDirReached, c: &CoreLayout, r: &WorkTreeRequest) -> Option<PathBuf> {
        resolve_work_tree(&abs("/r/v.git"), reached, c, r)
            .unwrap()
            .work_tree
    }

    #[test]
    fn explicit_git_dir_order_is_env_then_config_then_cwd() {
        let e = GitDirReached::Explicit;
        assert_eq!(
            wt(&e, &core(Some(false), None), &req(None)),
            Some(abs("/cwd"))
        );
        assert_eq!(wt(&e, &core(None, None), &req(None)), Some(abs("/cwd")));
        assert_eq!(
            wt(&e, &core(Some(false), Some("/r/v")), &req(None)),
            Some(abs("/r/v"))
        );
        assert_eq!(
            wt(&e, &core(Some(false), Some("../v")), &req(None)),
            Some(abs("/r/v"))
        );
        assert_eq!(
            wt(&e, &core(Some(false), Some("/r/other")), &req(Some("/r/v"))),
            Some(abs("/r/v"))
        );
    }

    #[test]
    fn core_bare_true_stays_bare_unless_the_work_tree_is_given() {
        let e = GitDirReached::Explicit;
        let r =
            resolve_work_tree(&abs("/r/b.git"), &e, &core(Some(true), None), &req(None)).unwrap();
        assert_eq!(r.work_tree, None);
        assert!(!r.bare_and_worktree_conflict);
        let r = resolve_work_tree(
            &abs("/r/b.git"),
            &e,
            &core(Some(true), Some("/r/b")),
            &req(None),
        )
        .unwrap();
        assert_eq!(r.work_tree, None);
        assert!(r.bare_and_worktree_conflict);
        assert_eq!(
            wt(&e, &core(Some(true), None), &req(Some("/r/b"))),
            Some(abs("/r/b"))
        );
    }

    #[test]
    fn bare_option_turns_off_the_implicit_work_tree() {
        let e = GitDirReached::Explicit;
        let mut r = req(None);
        r.bare_option = true;
        r.implicit_work_tree = Ok(false);
        let out = resolve_work_tree(&abs("/r/v.git"), &e, &core(None, None), &r).unwrap();
        assert_eq!(out.work_tree, None);
        assert!(is_bare(out.core.bare, out.work_tree.as_deref()));
        // `core.bare = false` in the configuration wins over `--bare`.
        let out = resolve_work_tree(&abs("/r/v.git"), &e, &core(Some(false), None), &r).unwrap();
        assert_eq!(out.work_tree, None);
        assert!(!is_bare(out.core.bare, out.work_tree.as_deref()));
        // `--work-tree` still applies.
        r.work_tree = Some(abs("/r/v"));
        assert_eq!(wt(&e, &core(None, None), &r), Some(abs("/r/v")));
    }

    #[test]
    fn discovered_dot_git_uses_its_parent_unless_configured_otherwise() {
        let d = GitDirReached::DiscoveredIn(abs("/r/c"));
        assert_eq!(wt(&d, &core(None, None), &req(None)), Some(abs("/r/c")));
        assert_eq!(wt(&d, &core(Some(true), None), &req(None)), None);
        assert_eq!(
            wt(&d, &core(Some(false), Some("/r/out")), &req(None)),
            Some(abs("/r/out"))
        );
        assert_eq!(
            wt(&d, &core(None, None), &req(Some("/r/out"))),
            Some(abs("/r/out"))
        );
    }

    #[test]
    fn discovered_git_dir_has_no_work_tree_unless_configured() {
        let d = GitDirReached::DiscoveredGitDir;
        assert_eq!(wt(&d, &core(None, None), &req(None)), None);
        assert_eq!(wt(&d, &core(Some(false), None), &req(None)), None);
        assert_eq!(
            wt(&d, &core(Some(false), Some("/r/v")), &req(None)),
            Some(abs("/r/v"))
        );
    }

    /// Stock git 2.43.0 (measured, host, advisory) on `core.repositoryformatversion`:
    /// `0x1` and `010` are read, `1k` is 1024, junk and an empty value are
    /// `invalid unit`, past `INT_MAX` is `out of range`.
    #[test]
    fn config_int_gives_git_s_reasons() {
        assert_eq!(config_int("0x1"), Ok(1));
        assert_eq!(config_int("010"), Ok(8));
        assert_eq!(config_int("1k"), Ok(1024));
        assert_eq!(config_int(" 1"), Ok(1));
        assert_eq!(config_int("-1"), Ok(-1));
        assert_eq!(config_int("one"), Err("invalid unit"));
        assert_eq!(config_int("1x"), Err("invalid unit"));
        assert_eq!(config_int("1 "), Err("invalid unit"));
        assert_eq!(config_int(""), Err("invalid unit"));
        assert_eq!(config_int("2147483648"), Err("out of range"));
        assert_eq!(config_int("99999999999"), Err("out of range"));
        assert_eq!(config_int("99999999999999999999x"), Err("out of range"));
        assert_eq!(config_int("3g"), Err("out of range"));
        assert_eq!(parse_config_int("1x"), None);
    }

    #[test]
    fn bareness_follows_core_bare_and_the_work_tree() {
        assert!(is_bare(None, None));
        assert!(is_bare(Some(true), None));
        assert!(!is_bare(Some(false), None));
        assert!(!is_bare(None, Some(Path::new("/w"))));
        assert!(!is_bare(Some(true), Some(Path::new("/w"))));
    }

    #[test]
    fn core_layout_reads_bare_and_worktree() {
        let mut c = CoreLayout::default();
        read_core_layout(
            b"[core]\n\tbare = false\n\tworktree = \"/v\" ; note\n[other]\n\tbare = true\n",
            Path::new("config"),
            &mut c,
        )
        .unwrap();
        assert_eq!(c, core(Some(false), Some("/v")));
        #[cfg(unix)]
        {
            use std::os::unix::ffi::OsStrExt;
            read_core_layout(
                b"[core]\n\tworktree = /w\xff\n",
                Path::new("config"),
                &mut c,
            )
            .unwrap();
            assert_eq!(
                c.worktree.as_deref().map(|p| p.as_os_str().as_bytes()),
                Some(&b"/w\xff"[..])
            );
        }
        read_core_layout(b"[Core]\n\tBare\n", Path::new("config"), &mut c).unwrap();
        assert_eq!(c.bare, Some(true));
        read_core_layout(b"[core]\nbare = off\n", Path::new("config"), &mut c).unwrap();
        assert_eq!(c.bare, Some(false));
        assert_eq!(
            read_core_layout(b"[core]\n\tbare = maybe\n", Path::new("config"), &mut c),
            Err("bad boolean config value 'maybe' for 'core.bare'".into())
        );
        // Spellings stock git 2.43.0 accepts (measured, host, advisory).
        for (v, want) in [
            ("YES", true),
            ("on", true),
            ("1", true),
            ("2", true),
            ("-1", true),
            ("1k", true),
            ("TRUE", true),
            ("no", false),
            ("off", false),
            ("0", false),
            ("", false),
            ("0x10", true),
            ("0X0", false),
            ("0x1K", true),
            ("010", true),
            ("00", false),
            ("+2", true),
            (" 3", true),
            ("2147483647", true),
            ("2097151k", true),
        ] {
            assert_eq!(parse_config_bool(Some(v)), Some(want), "{v:?}");
        }
        assert_eq!(parse_config_bool(None), Some(true));
        // Values stock git 2.43.0 refuses (measured, host, advisory): no digits after the
        // hex prefix, a digit outside octal, outside -INT_MAX..=INT_MAX after the unit, an
        // unknown unit, trailing text.
        for v in [
            "maybe",
            "0x",
            "08",
            "2147483648",
            "3000000000",
            "2097152k",
            "-2147483648",
            "-2147483649",
            "99999999999999999999",
            "1kb",
            "k",
            "1.0",
            "1 ",
        ] {
            assert_eq!(parse_config_bool(Some(v)), None, "{v:?}");
        }
    }

    #[test]
    fn implicit_work_tree_error_is_reported_only_when_needed() {
        let e = GitDirReached::Explicit;
        let mut r = req(None);
        r.implicit_work_tree = Err("bad".into());
        let gd = abs("/r/v.git");
        assert_eq!(
            resolve_work_tree(&gd, &e, &core(None, None), &r),
            Err("bad".into())
        );
        // core.worktree, GIT_WORK_TREE or discovery do not read it.
        assert!(resolve_work_tree(&gd, &e, &core(None, Some("/w")), &r).is_ok());
        let d = GitDirReached::DiscoveredIn(abs("/r"));
        assert!(resolve_work_tree(&gd, &d, &core(None, None), &r).is_ok());
    }

    #[test]
    fn relative_core_worktree_is_resolved_physically() {
        let tmp = tempfile::TempDir::new().unwrap();
        let root = std::fs::canonicalize(tmp.path()).unwrap();
        let root = without_verbatim_prefix(root);
        std::fs::create_dir_all(root.join("real/x/g.git")).unwrap();
        std::fs::create_dir_all(root.join("real/x/wt")).unwrap();
        let gd = root.join("real/x/g.git");
        let e = GitDirReached::Explicit;
        let r = resolve_work_tree(&gd, &e, &core(Some(false), Some("../wt")), &req(None)).unwrap();
        assert_eq!(realize_work_tree(&gd, &r), Ok(Some(root.join("real/x/wt"))));
        let r =
            resolve_work_tree(&gd, &e, &core(Some(false), Some("../missing")), &req(None)).unwrap();
        let err = realize_work_tree(&gd, &r).unwrap_err();
        assert_eq!(
            err,
            "cannot chdir to '../missing': No such file or directory"
        );
        // Absolute: the last component may be missing, an earlier one may not.
        let last = root.join("nowhere");
        let r = resolve_work_tree(&gd, &e, &core(Some(false), None), &req(None)).unwrap();
        assert!(realize_work_tree(&gd, &r).is_ok());
        let mut rq = req(None);
        rq.work_tree = Some(last.clone());
        let r = resolve_work_tree(&gd, &e, &core(Some(false), None), &rq).unwrap();
        assert_eq!(realize_work_tree(&gd, &r), Ok(Some(last)));
        rq.work_tree = Some(root.join("no/where"));
        let r = resolve_work_tree(&gd, &e, &core(Some(false), None), &rq).unwrap();
        let err = realize_work_tree(&gd, &r).unwrap_err();
        assert_eq!(
            err,
            format!(
                "Invalid path '{}': No such file or directory",
                root.join("no").display()
            )
        );
        #[cfg(unix)]
        {
            std::os::unix::fs::symlink(root.join("real/x/g.git"), root.join("lnk.git")).unwrap();
            let lnk = root.join("lnk.git");
            let r =
                resolve_work_tree(&lnk, &e, &core(Some(false), Some("../wt")), &req(None)).unwrap();
            assert_eq!(
                realize_work_tree(&lnk, &r),
                Ok(Some(root.join("real/x/wt")))
            );
        }
    }

    #[test]
    fn verbatim_prefix_is_removed() {
        let p = |s: &str| without_verbatim_prefix(PathBuf::from(s));
        assert_eq!(p(r"\\?\C:\a\b"), PathBuf::from(r"C:\a\b"));
        assert_eq!(
            p(r"\\?\UNC\server\share\a"),
            PathBuf::from(r"\\server\share\a")
        );
        assert_eq!(p("/a/b"), PathBuf::from("/a/b"));
    }
}
