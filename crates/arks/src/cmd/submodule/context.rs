//! Superproject context, `.gitmodules` parsing, config editing, module listing, and subcommand option parsing.

use super::usage;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::fs;
use std::path::{Path, PathBuf};

// ---------------------------------------------------------------- context --

/// The superproject a subcommand runs in.
pub(super) struct Super {
    pub(super) repo: Repository,
    pub(super) work: PathBuf,
    /// Current directory relative to the work tree (`""` or `dir/`).
    pub(super) prefix: String,
}

impl Super {
    pub(super) fn open() -> CliResult<Self> {
        let repo = open_repo()?;
        let work = canonical(&work_tree(&repo)?);
        let cwd = canonical(&std::env::current_dir()?);
        let prefix = cwd
            .strip_prefix(&work)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .filter(|p| !p.is_empty())
            .map(|p| format!("{p}/"))
            .unwrap_or_default();
        Ok(Self { repo, work, prefix })
    }

    /// The submodule at `dir`, which has submodules itself.
    fn at(dir: &Path) -> CliResult<Self> {
        let repo = crate::util::open_repo_at(dir)?;
        let work = canonical(&work_tree(&repo)?);
        let prefix = String::new();
        Ok(Self { repo, work, prefix })
    }

    pub(super) fn config_path(&self) -> PathBuf {
        self.repo.common_dir().join("config")
    }

    pub(super) fn config(&self) -> arks_config::ConfigSet {
        arks_config::ConfigSet::load(Some(self.repo.common_dir()))
    }

    pub(super) fn gitmodules_path(&self) -> PathBuf {
        self.work.join(".gitmodules")
    }

    /// The submodules that `.gitmodules` names. Where the work tree has none, the file in the
    /// index counts, and else the one of the current commit.
    pub(super) fn gitmodules(&self) -> Vec<Module> {
        let text = match fs::read_to_string(self.gitmodules_path()) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => self.recorded_gitmodules(),
            read => read.ok(),
        };
        parse_gitmodules(&text.unwrap_or_default())
    }

    fn recorded_gitmodules(&self) -> Option<String> {
        let index = read_index(&self.repo).ok()?;
        let blob = match index.entries.iter().find(|e| e.path == ".gitmodules") {
            Some(staged) => (staged.stage() == 0).then_some(staged.oid)?,
            None => {
                let head = self.repo.head_oid().ok()?;
                let files = crate::cmd::switch_tree::commit_files(&self.repo, &head).ok()?;
                files.get(".gitmodules")?.oid
            }
        };
        let blob = self.repo.get_object(&blob).ok()?;
        Some(String::from_utf8_lossy(&blob.payload).into_owned())
    }

    /// Path shown to the user: relative to the current directory.
    pub(super) fn display(&self, path: &str) -> String {
        if self.prefix.is_empty() {
            return path.to_string();
        }
        if let Some(rest) = path.strip_prefix(&self.prefix) {
            return rest.to_string();
        }
        let ups = self.prefix.matches('/').count();
        format!("{}{path}", "../".repeat(ups))
    }

    /// `.git/modules/<name>`.
    pub(super) fn module_dir(&self, name: &str) -> PathBuf {
        self.repo.common_dir().join("modules").join(name)
    }

    /// Base for relative submodule URLs: the default remote's URL, else the
    /// superproject's work tree.
    fn url_base(&self) -> String {
        let cfg = self.config();
        let branch = match self.repo.head_target() {
            Ok(RefTarget::Symbolic(r)) => r.strip_prefix("refs/heads/").map(String::from),
            _ => None,
        };
        let remote = branch
            .and_then(|b| cfg.get(&format!("branch.{b}.remote")))
            .unwrap_or_else(|| "origin".into());
        cfg.get(&format!("remote.{remote}.url"))
            .unwrap_or_else(|| self.work.to_string_lossy().replace('\\', "/"))
    }

    pub(super) fn resolve_url(&self, url: &str) -> String {
        if is_relative_url(url) {
            resolve_relative_url(&self.url_base(), url)
        } else {
            url.to_string()
        }
    }
}

pub(crate) fn canonical(p: &Path) -> PathBuf {
    strip_verbatim(fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf()))
}

fn strip_verbatim(path: PathBuf) -> PathBuf {
    let s = path.to_string_lossy();
    match s.strip_prefix(r"\\?\") {
        Some(rest) => PathBuf::from(rest),
        None => path,
    }
}

/// One `[submodule "<name>"]` section of `.gitmodules`.
#[derive(Debug, Clone, Default)]
pub(crate) struct Module {
    pub(crate) name: String,
    pub(crate) path: String,
    pub(crate) url: String,
    pub(crate) branch: Option<String>,
    pub(crate) update: Option<String>,
}

pub(crate) fn parse_gitmodules(text: &str) -> Vec<Module> {
    let mut out: Vec<Module> = Vec::new();
    let mut cur: Option<usize> = None;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') {
            cur = parse_submodule_section(t).map(|name| {
                match out.iter().position(|m| m.name == name) {
                    Some(i) => i,
                    None => {
                        out.push(Module {
                            name,
                            ..Default::default()
                        });
                        out.len() - 1
                    }
                }
            });
            continue;
        }
        let (Some(i), Some((k, v))) = (cur, t.split_once('=')) else {
            continue;
        };
        let v = unquote(v.trim());
        match k.trim().to_ascii_lowercase().as_str() {
            "path" => out[i].path = v,
            "url" => out[i].url = v,
            "branch" => out[i].branch = Some(v),
            "update" => out[i].update = Some(v),
            _ => {}
        }
    }
    out.retain(|m| !m.path.is_empty());
    out
}

pub(super) fn unquote(v: &str) -> String {
    let mut out = String::new();
    let mut in_quote = false;
    let mut pending_ws = String::new();
    let mut started = false;
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                in_quote = !in_quote;
                started = true;
            }
            '\\' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                started = true;
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('b') => {
                        out.pop();
                    }
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('\n') => {}
                    Some(other) => {
                        out.push('\\');
                        out.push(other);
                    }
                    None => {}
                }
            }
            '#' | ';' if !in_quote => break,
            c if c.is_whitespace() && !in_quote => {
                if started {
                    pending_ws.push(c);
                }
            }
            c => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                out.push(c);
                started = true;
            }
        }
    }
    out
}

pub(super) fn parse_submodule_section(header: &str) -> Option<String> {
    let inner = header.trim().strip_prefix('[')?.strip_suffix(']')?;
    let rest = if inner
        .get(..9)
        .is_some_and(|s| s.eq_ignore_ascii_case("submodule"))
    {
        inner[9..].trim()
    } else {
        return None;
    };
    let q = rest.strip_prefix('"')?;
    let mut name = String::new();
    let mut chars = q.chars();
    while let Some(c) = chars.next() {
        match c {
            '\\' => name.push(chars.next()?),
            '"' => {
                return (chars.as_str().trim().is_empty() && !name.is_empty()).then_some(name);
            }
            other => name.push(other),
        }
    }
    None
}

pub(super) fn is_relative_url(url: &str) -> bool {
    url.starts_with("./") || url.starts_with("../")
}

/// Resolve `./x` / `../x` against `base` (git-submodule: relative URLs are
/// relative to the superproject's default remote).
pub(super) fn resolve_relative_url(base: &str, url: &str) -> String {
    let mut base = base.trim_end_matches('/').to_string();
    let mut rel = url;
    loop {
        if let Some(r) = rel.strip_prefix("../") {
            match base.rfind('/') {
                Some(i) => base.truncate(i),
                None => base = ".".into(),
            }
            rel = r;
        } else if let Some(r) = rel.strip_prefix("./") {
            rel = r;
        } else {
            break;
        }
    }
    format!("{base}/{rel}")
}

// --------------------------------------------------------- config editing --

pub(super) fn section_name(section: &str) -> String {
    match section.split_once('.') {
        Some((s, sub)) => {
            let esc = sub.replace('\\', "\\\\").replace('"', "\\\"");
            format!("[{s} \"{esc}\"]")
        }
        None => format!("[{section}]"),
    }
}

fn header_matches(line: &str, header: &str) -> bool {
    let t = line.trim();
    if t == header {
        return true;
    }
    // Case-insensitive section name, exact subsection.
    match (t.split_once(' '), header.split_once(' ')) {
        (Some((a, x)), Some((b, y))) => a.eq_ignore_ascii_case(b) && x == y,
        (None, None) => t.eq_ignore_ascii_case(header),
        _ => false,
    }
}

fn line_key(line: &str) -> Option<String> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with(';') || t.starts_with('[') {
        return None;
    }
    let k = t.split_once('=').map(|(k, _)| k).unwrap_or(t);
    Some(k.trim().to_ascii_lowercase())
}

/// Set `key` in `section` (`submodule.<name>` / `core`), replacing the last
/// existing value or appending to the section (or a new section).
pub(super) fn cfg_set(text: &str, section: &str, key: &str, value: &str) -> String {
    let header = section_name(section);
    let lines: Vec<&str> = text.split_inclusive('\n').collect();
    let mut in_sec = false;
    let mut last_key: Option<usize> = None;
    let mut sec_end: Option<usize> = None;
    for (i, l) in lines.iter().enumerate() {
        if l.trim().starts_with('[') {
            in_sec = header_matches(l, &header);
            if in_sec {
                sec_end = Some(i + 1);
            }
            continue;
        }
        if in_sec {
            sec_end = Some(i + 1);
            if line_key(l).as_deref() == Some(&key.to_ascii_lowercase()) {
                last_key = Some(i);
            }
        }
    }
    let new_line = format!("\t{key} = {}\n", quote_value(value));
    let mut out: Vec<String> = lines.iter().map(|l| l.to_string()).collect();
    if let Some(i) = last_key {
        out[i] = new_line;
    } else if let Some(end) = sec_end {
        if end > 0 && !out[end - 1].ends_with('\n') {
            out[end - 1].push('\n');
        }
        out.insert(end, new_line);
    } else {
        if let Some(last) = out.last_mut()
            && !last.ends_with('\n')
        {
            last.push('\n');
        }
        out.push(format!("{header}\n"));
        out.push(new_line);
    }
    out.concat()
}

pub(super) fn quote_value(v: &str) -> String {
    let quote = v.starts_with(|c: char| c.is_ascii_whitespace())
        || v.ends_with(|c: char| c.is_ascii_whitespace())
        || v.contains(';')
        || v.contains('#');
    let mut s = String::new();
    if quote {
        s.push('"');
    }
    for c in v.chars() {
        match c {
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            c => s.push(c),
        }
    }
    if quote {
        s.push('"');
    }
    s
}

/// Remove `key` from `section`; `None` when it was not set.
pub(super) fn cfg_unset(text: &str, section: &str, key: &str) -> Option<String> {
    let header = section_name(section);
    let mut in_sec = false;
    let mut hit = false;
    let mut out = String::new();
    for l in text.split_inclusive('\n') {
        if l.trim().starts_with('[') {
            in_sec = header_matches(l, &header);
        } else if in_sec && line_key(l).as_deref() == Some(&key.to_ascii_lowercase()) {
            hit = true;
            continue;
        }
        out.push_str(l);
    }
    hit.then_some(out)
}

pub(super) fn cfg_remove_section(text: &str, section: &str) -> String {
    let header = section_name(section);
    let mut skip = false;
    let mut out = String::new();
    for l in text.split_inclusive('\n') {
        if l.trim().starts_with('[') {
            skip = header_matches(l, &header);
        }
        if !skip {
            out.push_str(l);
        }
    }
    out
}

/// Rewrite a config file under git's `<file>.lock` protocol: a held lock
/// (another writer, e.g. SUB-009 sync vs update) is refused, not raced.
pub(super) fn edit_file(path: &Path, f: impl FnOnce(&str) -> String) -> CliResult<()> {
    let mut lock_name = path.as_os_str().to_owned();
    lock_name.push(".lock");
    let lock = PathBuf::from(lock_name);
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|_| {
            CliError::Exit(
                255,
                format!(
                    "error: could not lock config file {}: File exists",
                    path.display()
                ),
            )
        })?;
    let text = match crate::cmd::config::read_to_edit(path) {
        Ok(text) => text,
        Err(e) => {
            let _ = fs::remove_file(&lock);
            return Err(e);
        }
    };
    let res = std::io::Write::write_all(&mut file, f(&text).as_bytes())
        .and_then(|()| file.sync_all())
        .and_then(|()| fs::rename(&lock, path));
    if res.is_err() {
        let _ = fs::remove_file(&lock);
    }
    res?;
    Ok(())
}

// ------------------------------------------------- rm / mv of a submodule --

/// The git directory a populated submodule at `sub_dir` points to through a
/// `.git` file (`gitdir: <path>`), canonical. `None` when `.git` is a
/// directory or missing.
pub(crate) fn absorbed_gitdir(sub_dir: &Path) -> Option<PathBuf> {
    let dot_git = sub_dir.join(".git");
    if !dot_git.is_file() {
        return None;
    }
    let text = fs::read_to_string(&dot_git).ok()?;
    let raw = PathBuf::from(text.trim().strip_prefix("gitdir:")?.trim());
    let abs = if raw.is_absolute() {
        raw
    } else {
        sub_dir.join(raw)
    };
    abs.is_dir().then(|| canonical(&abs))
}

/// After `rm` (`new` = `None`) or `mv` of the submodule at `path`: drop or
/// re-point its `.gitmodules` section and stage the file into `index`, as
/// git-rm(1) and git-mv(1) do. Returns `false` when `.gitmodules` has no
/// section for `path`.
pub(crate) fn restage_gitmodules(
    repo: &mut Repository,
    work: &Path,
    index: &mut arks_index::Index,
    path: &str,
    new: Option<&str>,
) -> CliResult<bool> {
    let gm = work.join(".gitmodules");
    let Ok(text) = fs::read_to_string(&gm) else {
        return Ok(false);
    };
    let Some(module) = parse_gitmodules(&text).into_iter().find(|m| m.path == path) else {
        return Ok(false);
    };
    let section = format!("submodule.{}", module.name);
    edit_file(&gm, |t| match new {
        Some(n) => cfg_set(t, &section, "path", n),
        None => cfg_remove_section(t, &section),
    })?;
    let bytes = fs::read(&gm)?;
    let format = repo.object_format();
    let oid = repo.store_mut().put(
        format,
        &arks_object::RawObject::new(arks_object::ObjectKind::Blob, bytes),
    )?;
    let entry = crate::cmd::written_file::entry_of_gitmodules(repo, work, oid)?;
    index.entries.retain(|e| e.path != ".gitmodules");
    index.entries.push(entry);
    arks_index::sort_entries(&mut index.entries);
    Ok(true)
}

// ----------------------------------------------------------- module list --

/// A gitlink in the index together with its `.gitmodules` entry.
#[derive(Debug, Clone)]
pub(super) struct Entry {
    pub(super) path: String,
    pub(super) oid: Oid,
    pub(super) stage: u16,
    pub(super) module: Option<Module>,
}

/// Gitlinks matching `specs` (cwd-relative pathspecs), in index order.
/// A pathspec that matches nothing in the index is git's error (exit 1).
pub(super) fn module_list(sp: &Super, specs: &[String]) -> CliResult<Vec<Entry>> {
    let index = read_index(&sp.repo)?;
    let mods = sp.gitmodules();
    let full: Vec<String> = specs
        .iter()
        .map(|s| normalize(&format!("{}{s}", sp.prefix)))
        .collect();
    let hit = |p: &str, f: &str| f.is_empty() || p == f || p.starts_with(&format!("{f}/"));
    for (spec, f) in specs.iter().zip(&full) {
        if !index.entries.iter().any(|e| hit(&e.path, f)) {
            return Err(CliError::Exit(
                1,
                format!("error: pathspec '{spec}' did not match any file(s) known to git"),
            ));
        }
    }
    let mut out: Vec<Entry> = Vec::new();
    for e in index.entries.iter().filter(|e| e.mode == 0o160000) {
        if !full.is_empty() && !full.iter().any(|f| hit(&e.path, f)) {
            continue;
        }
        if out.iter().any(|o| o.path == e.path) {
            continue;
        }
        out.push(Entry {
            path: e.path.clone(),
            oid: e.oid,
            stage: e.stage(),
            module: mods.iter().find(|m| m.path == e.path).cloned(),
        });
    }
    Ok(out)
}

pub(super) fn normalize(path: &str) -> String {
    let path = path.replace('\\', "/");
    let mut parts: Vec<&str> = Vec::new();
    for c in path.split('/') {
        match c {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            c => parts.push(c),
        }
    }
    parts.join("/")
}

pub(super) fn is_active(cfg: &arks_config::ConfigSet, name: &str) -> bool {
    match cfg.get_bool(&format!("submodule.{name}.active")) {
        Some(b) => b,
        None => cfg.get(&format!("submodule.{name}.url")).is_some(),
    }
}

/// Opened submodule repository when `path` is a populated checkout.
pub(super) fn open_populated(sp: &Super, path: &str) -> CliResult<Option<Repository>> {
    crate::util::find_repo_at(&sp.work.join(path))
}

/// Run `f` with the current directory at `dir`.
pub(super) fn at_directory<T>(dir: &Path, f: impl FnOnce() -> CliResult<T>) -> CliResult<T> {
    let prev = std::env::current_dir()?;
    std::env::set_current_dir(dir)?;
    let result = f();
    let _ = std::env::set_current_dir(prev);
    result
}

/// Refuse an address that `submodule add` cannot record: it is absolute, has a colon, or begins
/// with `./` or `../`, and the last two only at the top of the work tree (`below` is false).
/// The words are those of git.
pub(super) fn check_address(url: &str, below: bool) -> CliResult<()> {
    if is_relative_url(url) {
        if below {
            return Err(CliError::fatal(
                "Relative path can only be used from the toplevel of the working tree",
            ));
        }
    } else if !Path::new(url).is_absolute() && !url.starts_with('/') && !url.contains(':') {
        return Err(CliError::fatal(format!(
            "repo URL: '{url}' must be absolute or begin with ./|../"
        )));
    }
    Ok(())
}

/// Run `f` for the submodule at `dir`, with the current directory there. `stopped` says that
/// it went wrong inside, after the words for what it was.
pub(super) fn in_submodule<T>(
    dir: &Path,
    stopped: &str,
    f: impl FnOnce(Super) -> CliResult<T>,
) -> CliResult<T> {
    let r = at_directory(dir, || {
        arks_config::in_another_repository(|| Super::at(dir).and_then(f))
    });
    r.map_err(|inside| {
        let words = match &inside {
            CliError::Msg(words) => format!("error: {words}\n"),
            CliError::Exit(_, words) if words.is_empty() => String::new(),
            other => format!("{other}\n"),
        };
        CliError::Exit(128, format!("{words}fatal: {stopped}"))
    })
}

// ------------------------------------------------------------------ opts --

/// Hand-rolled option walk for one subcommand: `flags` are exact words,
/// `valued` take the next word (or `--x=<v>` when listed with `=`).
pub(super) struct Opts {
    seen: Vec<(String, Option<String>)>,
    pub(super) args: Vec<String>,
}

impl Opts {
    pub(super) fn parse(args: &[String], flags: &[&str], valued: &[&str]) -> CliResult<Self> {
        let mut seen = Vec::new();
        let mut rest = Vec::new();
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            if a == "--" {
                rest.extend(args[i + 1..].iter().cloned());
                break;
            }
            if !a.starts_with('-') || a == "-" {
                rest.extend(args[i..].iter().cloned());
                break;
            }
            if flags.contains(&a) {
                seen.push((a.to_string(), None));
            } else if valued.contains(&a) {
                let v = args.get(i + 1).cloned().ok_or_else(usage)?;
                seen.push((a.to_string(), Some(v)));
                i += 1;
            } else if let Some((k, v)) = a
                .split_once('=')
                .filter(|(k, _)| valued.contains(&format!("{k}=").as_str()))
            {
                seen.push((k.to_string(), Some(v.to_string())));
            } else {
                return Err(usage());
            }
            i += 1;
        }
        Ok(Self { seen, args: rest })
    }

    pub(super) fn on(&self, names: &[&str]) -> bool {
        self.seen.iter().any(|(k, _)| names.contains(&k.as_str()))
    }

    pub(super) fn value(&self, names: &[&str]) -> Option<String> {
        self.seen
            .iter()
            .rev()
            .find(|(k, _)| names.contains(&k.as_str()))
            .and_then(|(_, v)| v.clone())
    }
}
