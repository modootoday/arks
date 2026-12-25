//! Merged config view in stock precedence order (§FILES, §ENVIRONMENT).

use crate::parse::parse_config_text;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Where an entry came from (low → high precedence).
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum ConfigScope {
    System,
    Global,
    Local,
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
}

/// Ordered entries; later entries override earlier ones for single-valued reads.
#[derive(Debug, Clone, Default)]
pub struct ConfigSet {
    entries: Vec<ConfigEntry>,
}

const MAX_INCLUDE_DEPTH: usize = 10;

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

    /// Load system, global, optional repository `config`, then env and
    /// `GIT_CONFIG_PARAMETERS`. Unreadable or malformed files are skipped
    /// (callers that must surface parse errors use [`ConfigSet::add_file`]).
    pub fn load(git_dir: Option<&Path>) -> Self {
        let mut set = Self::new();
        if env::var_os("GIT_CONFIG_NOSYSTEM").is_none_or(|v| !is_truthy(&v.to_string_lossy())) {
            for p in system_config_paths() {
                let _ = set.add_file_with_git_dir(&p, ConfigScope::System, git_dir);
            }
        }
        for p in global_config_paths() {
            let _ = set.add_file_with_git_dir(&p, ConfigScope::Global, git_dir);
        }
        if let Some(dir) = git_dir {
            let common = resolve_common_dir(dir);
            let is_linked = paths_differ(dir, &common);
            let _ = set.add_file_with_git_dir(&common.join("config"), ConfigScope::Local, git_dir);
            let wt_cfg_enabled = set.get_bool("extensions.worktreeconfig").unwrap_or(false);
            let wt_cfg_path = dir.join("config.worktree");
            if wt_cfg_path.is_file() && (is_linked || wt_cfg_enabled) {
                let _ = set.add_file_with_git_dir(&wt_cfg_path, ConfigScope::Local, git_dir);
            }
        }
        set.add_env_count();
        if let Ok(params) = env::var("GIT_CONFIG_PARAMETERS") {
            for (k, v) in parse_config_parameters(&params) {
                set.push(k, v, ConfigScope::Command);
            }
        }
        if let Ok(g) = CLI_OVERRIDES.lock() {
            for (k, v) in g.iter() {
                set.push(k.clone(), v.clone(), ConfigScope::Command);
            }
        }
        set
    }

    /// Load with the repository found by walking up from `start` (or `GIT_DIR`).
    pub fn load_discovered(start: &Path) -> Self {
        Self::load(discover_git_dir(start).as_deref())
    }

    pub fn push(&mut self, key: String, value: Option<String>, scope: ConfigScope) {
        self.entries.push(ConfigEntry {
            key: normalize_key(&key),
            value,
            scope,
            origin: None,
        });
    }

    /// Parse `path` and append its entries (following `include.path`).
    pub fn add_file(&mut self, path: &Path, scope: ConfigScope) -> Result<(), String> {
        self.add_file_with_git_dir(path, scope, None)
    }

    /// Parse `path` and append its entries, following both unconditional
    /// `[include]` and conditional `[includeIf]` evaluated against `git_dir`.
    pub fn add_file_with_git_dir(
        &mut self,
        path: &Path,
        scope: ConfigScope,
        git_dir: Option<&Path>,
    ) -> Result<(), String> {
        self.add_file_depth(path, scope, git_dir, 0)
    }

    fn add_file_depth(
        &mut self,
        path: &Path,
        scope: ConfigScope,
        git_dir: Option<&Path>,
        depth: usize,
    ) -> Result<(), String> {
        let text = fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?;
        let entries = parse_config_text(&text).map_err(|e| format!("{}: {e}", path.display()))?;
        for e in entries {
            let should_include = if e.key == "include.path" {
                true
            } else if let Some(cond) = crate::include_if::include_if_condition(&e.key) {
                crate::include_if::include_if_matches(cond, path, git_dir)
            } else {
                false
            };
            if should_include && depth < MAX_INCLUDE_DEPTH {
                if let Some(v) = e.value.as_deref() {
                    let inc = expand_path(v);
                    let inc = if inc.is_relative() {
                        path.parent().unwrap_or(Path::new(".")).join(inc)
                    } else {
                        inc
                    };
                    let _ = self.add_file_depth(&inc, scope, git_dir, depth + 1);
                }
                continue;
            }
            self.entries.push(ConfigEntry {
                key: e.key,
                value: e.value,
                scope,
                origin: Some(path.to_path_buf()),
            });
        }
        Ok(())
    }

    fn add_env_count(&mut self) {
        let Some(count) = env::var("GIT_CONFIG_COUNT")
            .ok()
            .and_then(|c| c.trim().parse::<usize>().ok())
        else {
            return;
        };
        for i in 0..count {
            let Ok(k) = env::var(format!("GIT_CONFIG_KEY_{i}")) else {
                continue;
            };
            let v = env::var(format!("GIT_CONFIG_VALUE_{i}")).ok();
            self.push(k, v, ConfigScope::Env);
        }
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
    match v.trim().to_ascii_lowercase().as_str() {
        "true" | "yes" | "on" | "1" => Some(true),
        "false" | "no" | "off" | "0" | "" => Some(false),
        _ => None,
    }
}

fn is_truthy(v: &str) -> bool {
    parse_bool(v).unwrap_or(true)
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

/// Parse `GIT_CONFIG_PARAMETERS` (`'k'='v'` or `'k=v'` items, shell single-quoted).
pub fn parse_config_parameters(s: &str) -> Vec<(String, Option<String>)> {
    let mut out = Vec::new();
    let mut words: Vec<String> = Vec::new();
    let mut cur = String::new();
    let mut in_q = false;
    let mut have = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\'' => {
                in_q = !in_q;
                have = true;
            }
            '\\' if !in_q => {
                if let Some(n) = chars.next() {
                    cur.push(n);
                    have = true;
                }
            }
            c if c.is_whitespace() && !in_q => {
                if have {
                    words.push(std::mem::take(&mut cur));
                    have = false;
                }
            }
            c => {
                cur.push(c);
                have = true;
            }
        }
    }
    if have {
        words.push(cur);
    }
    // Stock git emits `'key'='value'`; unquoting above joins those into `key=value`.
    for w in words {
        match w.split_once('=') {
            Some((k, v)) => out.push((k.to_string(), Some(v.to_string()))),
            None => out.push((w, None)),
        }
    }
    out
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

/// `GIT_DIR` or the nearest `.git` (dir or gitfile) walking up from `start`.
pub fn discover_git_dir(start: &Path) -> Option<PathBuf> {
    if let Some(d) = env::var_os("GIT_DIR").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(d));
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

/// Resolve the common Git directory for `git_dir` (`$GIT_COMMON_DIR`, then
/// `<git_dir>/commondir`, else `git_dir` itself).
///
/// Cite: <https://git-scm.com/docs/gitrepository-layout> (`commondir`).
pub fn resolve_common_dir(git_dir: &Path) -> PathBuf {
    let counts = STARTED_IN
        .get()
        .is_none_or(|started_in| !paths_differ(started_in, git_dir));
    if counts && let Some(env_cd) = env::var_os("GIT_COMMON_DIR").filter(|v| !v.is_empty()) {
        let p = PathBuf::from(env_cd);
        let resolved = if p.is_absolute() { p } else { git_dir.join(p) };
        return fs::canonicalize(&resolved).unwrap_or(resolved);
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

    #[test]
    fn config_parameters_forms() {
        let got = parse_config_parameters("'user.name'='A B' 'core.x=1' 'flag'");
        assert_eq!(
            got,
            vec![
                ("user.name".into(), Some("A B".into())),
                ("core.x".into(), Some("1".into())),
                ("flag".into(), None),
            ]
        );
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

        // Worktree overlay `<gitdir>/config.worktree` overrides common_dir/config while
        // preserving un-overridden keys from common_dir/config.
        fs::write(
            wt_admin.join("config.worktree"),
            "[user]\n\tname = Worktree Author\n[core]\n\tsparseCheckout = true\n",
        )
        .unwrap();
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
