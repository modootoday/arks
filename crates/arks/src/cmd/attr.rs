//! gitattributes(5) lookup for `check-attr`.
//!
//! Sources, lowest precedence first: `core.attributesFile` (default
//! `$XDG_CONFIG_HOME/git/attributes` or `~/.config/git/attributes`), the
//! `.gitattributes` files from the work-tree root down to the path's
//! directory, then `$GIT_DIR/info/attributes`. Later matching lines win per
//! attribute. A pattern without `/` matches the basename at any depth,
//! otherwise it is anchored to its file's directory (wildmatch with
//! `WM_PATHNAME`). Values: `attr` (set), `-attr` (unset), `!attr`
//! (unspecified), `attr=value`. `[attr]<name> ...` defines a macro in the
//! root `.gitattributes` or `info/attributes`; the built-in `binary` macro
//! is `-diff -merge -text`.
//!
//! Primary: <https://git-scm.com/docs/gitattributes>.

use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};

/// One attribute state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum AttrValue {
    Set,
    Unset,
    Unspecified,
    Value(String),
}

impl AttrValue {
    pub fn display(&self) -> &str {
        match self {
            Self::Set => "set",
            Self::Unset => "unset",
            Self::Unspecified => "unspecified",
            Self::Value(v) => v,
        }
    }
}

struct Line {
    /// Directory (work-tree relative, `""` = root) the pattern is relative to.
    base: String,
    pattern: String,
    assigns: Vec<(String, AttrValue)>,
}

fn parse_assign(tok: &str) -> (String, AttrValue) {
    if let Some(k) = tok.strip_prefix('-') {
        (k.to_string(), AttrValue::Unset)
    } else if let Some(k) = tok.strip_prefix('!') {
        (k.to_string(), AttrValue::Unspecified)
    } else if let Some((k, v)) = tok.split_once('=') {
        (k.to_string(), AttrValue::Value(v.to_string()))
    } else {
        (tok.to_string(), AttrValue::Set)
    }
}

/// Attribute rules for one work tree.
pub struct Attributes {
    lines: Vec<Line>,
    macros: BTreeMap<String, Vec<(String, AttrValue)>>,
    /// Attribute names in git's registration order (built-in `binary`
    /// macro first, then first appearance in the order of reading: global,
    /// root `.gitattributes`, `info/attributes`, subdirectories); `-a`
    /// lists attributes in this order.
    order: Vec<String>,
}

impl Attributes {
    pub fn load(work: &Path, git_dir: &Path, rel: &str) -> Self {
        Self::load_with(work, git_dir, rel, &|name| {
            fs::read_to_string(work.join(name)).ok()
        })
    }

    /// [`Self::load`] with a reader for the `.gitattributes` files of the work tree, which
    /// gets their path below `work`. [`Self::order`] does not use it.
    pub(crate) fn load_with(
        work: &Path,
        git_dir: &Path,
        rel: &str,
        read: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let mut a = Attributes {
            lines: Vec::new(),
            macros: BTreeMap::new(),
            order: ["binary", "diff", "merge", "text"]
                .iter()
                .map(|s| s.to_string())
                .collect(),
        };
        a.macros.insert(
            "binary".into(),
            vec![
                ("diff".into(), AttrValue::Unset),
                ("merge".into(), AttrValue::Unset),
                ("text".into(), AttrValue::Unset),
            ],
        );
        let cfg = arks_config::ConfigSet::load(Some(git_dir));
        let global = cfg.get_path("core.attributesFile").or_else(|| {
            std::env::var_os("XDG_CONFIG_HOME")
                .filter(|v| !v.is_empty())
                .map(|x| PathBuf::from(x).join("git").join("attributes"))
                .or_else(|| {
                    std::env::var_os("HOME")
                        .map(|h| PathBuf::from(h).join(".config/git/attributes"))
                })
        });
        let mut subdirs = Vec::new();
        let mut dir = String::new();
        let comps: Vec<&str> = rel.split('/').collect();
        for c in &comps[..comps.len().saturating_sub(1)] {
            dir = if dir.is_empty() {
                c.to_string()
            } else {
                format!("{dir}/{c}")
            };
            subdirs.push(dir.clone());
        }
        let common = arks_repo::resolve_common_dir(git_dir);
        let common = common.unwrap_or_else(|_| git_dir.to_path_buf());
        let info = common.join("info").join("attributes");
        // Registration follows the order of reading (info before subdirs).
        for p in global
            .iter()
            .cloned()
            .chain([work.join(".gitattributes"), info.clone()])
            .chain(subdirs.iter().map(|d| work.join(d).join(".gitattributes")))
        {
            a.register(&p);
        }
        // Precedence: global < root < subdirectories < info/attributes.
        if let Some(g) = &global {
            a.add_file(g, "", false);
        }
        if let Some(text) = read(".gitattributes") {
            a.add_text(&text, "", true);
        }
        for d in &subdirs {
            if let Some(text) = read(&format!("{d}/.gitattributes")) {
                a.add_text(&text, d, false);
            }
        }
        a.add_file(&info, "", true);
        a
    }

    fn register(&mut self, path: &Path) {
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        for line in text.lines().map(str::trim) {
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut toks = line.split_whitespace();
            let first = toks.next().unwrap_or("");
            let names = first
                .strip_prefix("[attr]")
                .into_iter()
                .map(str::to_string)
                .chain(toks.map(|t| parse_assign(t).0));
            for n in names {
                if !self.order.contains(&n) {
                    self.order.push(n);
                }
            }
        }
    }

    /// Attribute names in registration order (for `check-attr -a`).
    pub fn order(&self) -> &[String] {
        &self.order
    }

    /// Attributes read from `.gitattributes` texts instead of the work
    /// tree: `files` holds `(directory, text)` pairs (`""` for the root), as
    /// found in a tree. `info` is `$GIT_DIR/info/attributes`, which wins.
    pub fn from_texts(files: &[(String, String)], info: Option<&Path>) -> Self {
        let mut a = Attributes {
            lines: Vec::new(),
            macros: BTreeMap::new(),
            order: Vec::new(),
        };
        a.macros.insert(
            "binary".into(),
            vec![
                ("diff".into(), AttrValue::Unset),
                ("merge".into(), AttrValue::Unset),
                ("text".into(), AttrValue::Unset),
            ],
        );
        let mut files: Vec<&(String, String)> = files.iter().collect();
        // Shallower directories first, so deeper files take precedence.
        files
            .sort_by_key(|(dir, _)| (dir.matches('/').count() + usize::from(!dir.is_empty()), dir));
        for (dir, text) in files {
            a.add_text(text, dir, dir.is_empty());
        }
        if let Some(info) = info {
            a.add_file(info, "", true);
        }
        a
    }

    fn add_file(&mut self, path: &Path, base: &str, macros_ok: bool) {
        let Ok(text) = fs::read_to_string(path) else {
            return;
        };
        self.add_text(&text, base, macros_ok);
    }

    fn add_text(&mut self, text: &str, base: &str, macros_ok: bool) {
        for raw in text.lines() {
            let line = raw.trim();
            if line.is_empty() || line.starts_with('#') {
                continue;
            }
            let mut toks = line.split_whitespace();
            let Some(pat) = toks.next() else { continue };
            let assigns: Vec<(String, AttrValue)> = toks.map(parse_assign).collect();
            if let Some(name) = pat.strip_prefix("[attr]") {
                if macros_ok {
                    self.macros.insert(name.to_string(), assigns);
                }
                continue;
            }
            self.lines.push(Line {
                base: base.to_string(),
                pattern: pat.to_string(),
                assigns,
            });
        }
    }

    fn matches(line: &Line, rel: &str, is_directory: bool) -> bool {
        let sub = if line.base.is_empty() {
            rel
        } else {
            match rel.strip_prefix(&format!("{}/", line.base)) {
                Some(s) => s,
                None => return false,
            }
        };
        // `name/` is for directories, and is found at any depth as `name` is.
        let pattern = match line.pattern.strip_suffix('/') {
            Some(_) if !is_directory => return false,
            Some(pattern) => pattern,
            None => &line.pattern,
        };
        let pat = pattern.strip_prefix('/').unwrap_or(pattern);
        if pattern.contains('/') {
            crate::cmd::ignore::wildmatch(pat.as_bytes(), sub.as_bytes())
        } else {
            let base = sub.rsplit('/').next().unwrap_or(sub);
            crate::cmd::ignore::wildmatch(pat.as_bytes(), base.as_bytes())
        }
    }

    /// Every attribute state for `rel` (macros expanded; unspecified kept).
    pub fn for_path(&self, rel: &str) -> BTreeMap<String, AttrValue> {
        self.states(rel, false)
    }

    /// [`Self::for_path`] of the directory `rel`: patterns that end with a slash count too.
    pub(crate) fn for_directory(&self, rel: &str) -> BTreeMap<String, AttrValue> {
        self.states(rel, true)
    }

    fn states(&self, rel: &str, is_directory: bool) -> BTreeMap<String, AttrValue> {
        let mut out = BTreeMap::new();
        let applies = |line: &&Line| Self::matches(line, rel, is_directory);
        for line in self.lines.iter().filter(applies) {
            for (k, v) in &line.assigns {
                if let (Some(expansion), AttrValue::Set) = (self.macros.get(k), v) {
                    for (mk, mv) in expansion {
                        out.insert(mk.clone(), mv.clone());
                    }
                }
                out.insert(k.clone(), v.clone());
            }
        }
        out
    }
}

/// `ident` on check-in: `$Id: <object name> $` is stored as `$Id$`
/// (gitattributes(5)).
pub(crate) fn collapse_ident_keywords(data: &[u8]) -> Vec<u8> {
    if is_binary_bytes(data) || !data.windows(4).any(|w| w == b"$Id:") {
        return data.to_vec();
    }
    let mut out = Vec::with_capacity(data.len());
    let mut i = 0usize;
    while i < data.len() {
        if data[i..].starts_with(b"$Id:")
            && let Some(rel_end) = data[i + 4..].iter().position(|&b| b == b'$' || b == b'\n')
        {
            let inner = &data[i + 4..i + 4 + rel_end];
            if data[i + 4 + rel_end] == b'$'
                && let Ok(s) = std::str::from_utf8(inner)
            {
                let trimmed = s.trim();
                if (trimmed.len() == 40 || trimmed.len() == 64)
                    && trimmed.bytes().all(|b| b.is_ascii_hexdigit())
                {
                    out.extend_from_slice(b"$Id$");
                    i += 4 + rel_end + 1;
                    continue;
                }
            }
        }
        out.push(data[i]);
        i += 1;
    }
    out
}

/// Git's `buffer_is_binary` heuristic: NUL byte in the first 8000 bytes.
pub fn is_binary_bytes(data: &[u8]) -> bool {
    data[..data.len().min(8000)].contains(&0)
}

/// True when `data` contains a bare `\r` not immediately followed by `\n`
/// (`i/-text` in `git ls-files --eol`).
fn has_bare_cr(data: &[u8]) -> bool {
    let mut i = 0;
    while i < data.len() {
        if data[i] == b'\r' && data.get(i + 1) != Some(&b'\n') {
            return true;
        }
        i += 1;
    }
    false
}

/// Whether the content of `rel` can be compared only by running a filter
/// command or converting its encoding (gitattributes(5), `filter` and
/// `working-tree-encoding`).
pub(crate) fn has_filter(repo: &arks_repo::Repository, work: &Path, rel: &str) -> bool {
    let attrs = Attributes::load(work, repo.common_dir(), rel).for_path(rel);
    let value = |name: &str| match attrs.get(name) {
        Some(AttrValue::Value(v)) if !v.is_empty() => Some(v.as_str()),
        _ => None,
    };
    if value("working-tree-encoding")
        .is_some_and(|v| !["utf-8", "utf8"].contains(&v.to_ascii_lowercase().as_str()))
    {
        return true;
    }
    value("filter").is_some_and(|name| {
        let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
        name == "lfs"
            || ["clean", "process"].iter().any(|kind| {
                cfg.get(&format!("filter.{name}.{kind}"))
                    .is_some_and(|command| !command.trim().is_empty())
            })
    })
}

/// Cached repository EOL config (`core.autocrlf`, `core.eol`) shared across
/// `add`, `status`, `restore`, and `checkout` without re-reading config per file.
#[derive(Debug, Clone)]
pub struct EolConfig {
    autocrlf: Option<String>,
    core_eol: Option<String>,
    /// `core.safecrlf`: what to do about a line-ending conversion on
    /// check-in that a checkout would not undo.
    safecrlf: SafeCrlf,
}

/// `core.safecrlf`: `true` refuses, `warn` (the default) warns, `false`
/// says nothing (git-config(1)).
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum SafeCrlf {
    Off,
    Warn,
    Fail,
}

impl EolConfig {
    pub fn load(git_dir: &Path) -> Self {
        Self::from_config(&arks_config::ConfigSet::load(Some(git_dir)))
    }

    /// The settings from a configuration already loaded.
    pub fn from_config(cfg: &arks_config::ConfigSet) -> Self {
        Self {
            autocrlf: cfg.get("core.autocrlf").map(|s| s.to_ascii_lowercase()),
            core_eol: cfg.get("core.eol").map(|s| s.to_ascii_lowercase()),
            safecrlf: match cfg.get("core.safecrlf").as_deref() {
                Some(v) if v.eq_ignore_ascii_case("warn") => SafeCrlf::Warn,
                Some(_) => match cfg.get_bool("core.safecrlf") {
                    Some(true) => SafeCrlf::Fail,
                    Some(false) => SafeCrlf::Off,
                    None => SafeCrlf::Warn,
                },
                None => SafeCrlf::Warn,
            },
        }
    }

    /// The settings of `add`. With `renormalize` nothing is refused or said for `core.safecrlf`:
    /// git stages such a file whatever that says.
    pub fn load_for_add(common_dir: &Path, renormalize: bool) -> Self {
        let mut settings = Self::load(common_dir);
        if renormalize {
            settings.safecrlf = SafeCrlf::Off;
        }
        settings
    }

    /// `core.safecrlf`: checking `raw` in (giving `stored`) and out again
    /// would not give `raw` back. Returns the mode and the line endings that
    /// get replaced (`("CRLF", "LF")` or `("LF", "CRLF")`); `None` when the
    /// conversion is reversible or the check is off.
    ///
    /// In `warn` mode the round trip is only worked out when check-in
    /// converted the file or `core.autocrlf` is `true`; a file that only an
    /// `eol=crlf` attribute would change on checkout is not reported.
    pub fn safecrlf_violation(
        &self,
        work: &Path,
        git_dir: &Path,
        rel: &str,
        raw: &[u8],
        stored: &[u8],
    ) -> Option<(SafeCrlf, &'static str, &'static str)> {
        match self.safecrlf {
            SafeCrlf::Off => return None,
            SafeCrlf::Warn if stored == raw && self.autocrlf.as_deref() != Some("true") => {
                return None;
            }
            _ => {}
        }
        let back = self.normalize_checkout_eol(work, git_dir, rel, stored);
        if back.as_ref() == raw {
            return None;
        }
        let crlf = |b: &[u8]| b.windows(2).filter(|w| *w == b"\r\n").count();
        Some(if crlf(raw) > crlf(&back) {
            (self.safecrlf, "CRLF", "LF")
        } else {
            (self.safecrlf, "LF", "CRLF")
        })
    }

    /// Normalize worktree bytes into Git's canonical LF blob representation on checkin
    /// per gitattributes(5) (`text`, `-text`/`binary`, `text=auto`, `eol=lf|crlf`, `core.autocrlf`).
    #[cfg(test)]
    pub fn normalize_checkin<'a>(
        &self,
        work: &Path,
        git_dir: &Path,
        rel: &str,
        payload: &'a [u8],
    ) -> std::borrow::Cow<'a, [u8]> {
        self.normalize_checkin_with(work, git_dir, rel, payload, || false)
    }

    /// Normalize worktree bytes for a tracked (or untracked) path while honoring
    /// Git's `has_cr_in_index` rule: under automatic EOL conversion (`text=auto`
    /// or `core.autocrlf=true|input` without explicit `text`/`eol` attributes),
    /// if the existing index blob (`entry_oid`) already contains `\r`, skip CRLF->LF
    /// conversion so `i/crlf` and `i/-text` files stay unmodified.
    pub fn normalize_checkin_for_entry<'a>(
        &self,
        repo: &arks_repo::Repository,
        work: &Path,
        rel: &str,
        entry_oid: Option<&arks_oid::Oid>,
        payload: &'a [u8],
    ) -> std::borrow::Cow<'a, [u8]> {
        self.normalize_checkin_with(work, repo.common_dir(), rel, payload, || {
            entry_oid.is_some_and(|oid| {
                repo.store()
                    .get_shared(oid)
                    .is_ok_and(|obj| obj.payload.contains(&b'\r'))
            })
        })
    }

    /// Hash `raw` worktree bytes after index-aware checkin EOL normalization.
    pub fn worktree_blob_oid(
        &self,
        repo: &arks_repo::Repository,
        work: &Path,
        rel: &str,
        entry_oid: Option<&arks_oid::Oid>,
        raw: &[u8],
    ) -> Result<arks_oid::Oid, arks_object::ObjectError> {
        let bytes = self.normalize_checkin_for_entry(repo, work, rel, entry_oid, raw);
        arks_object::RawObject::new(arks_object::ObjectKind::Blob, bytes.into_owned())
            .oid(repo.object_format())
    }

    pub fn normalize_checkin_with<'a, F>(
        &self,
        work: &Path,
        git_dir: &Path,
        rel: &str,
        payload: &'a [u8],
        has_cr_in_index: F,
    ) -> std::borrow::Cow<'a, [u8]>
    where
        F: FnOnce() -> bool,
    {
        let eol = self.normalize_checkin_eol_with(work, git_dir, rel, payload, has_cr_in_index);
        // `ident`: the expanded keyword is not part of the stored content.
        if eol.windows(4).any(|w| w == b"$Id:")
            && matches!(
                Attributes::load(work, git_dir, rel)
                    .for_path(rel)
                    .get("ident"),
                Some(AttrValue::Set)
            )
        {
            let collapsed = collapse_ident_keywords(&eol);
            if collapsed.as_slice() != eol.as_ref() {
                return std::borrow::Cow::Owned(collapsed);
            }
        }
        eol
    }

    /// The line-ending part of [`Self::normalize_checkin_for_entry`], without
    /// the `ident` step.
    pub fn normalize_checkin_eol_for_entry<'a>(
        &self,
        repo: &arks_repo::Repository,
        work: &Path,
        rel: &str,
        entry_oid: Option<&arks_oid::Oid>,
        payload: &'a [u8],
    ) -> std::borrow::Cow<'a, [u8]> {
        self.normalize_checkin_eol_with(work, repo.common_dir(), rel, payload, || {
            entry_oid.is_some_and(|oid| {
                repo.store()
                    .get_shared(oid)
                    .is_ok_and(|obj| obj.payload.contains(&b'\r'))
            })
        })
    }

    fn normalize_checkin_eol_with<'a, F>(
        &self,
        work: &Path,
        git_dir: &Path,
        rel: &str,
        payload: &'a [u8],
        has_cr_in_index: F,
    ) -> std::borrow::Cow<'a, [u8]>
    where
        F: FnOnce() -> bool,
    {
        if !payload.windows(2).any(|w| w == b"\r\n") {
            return std::borrow::Cow::Borrowed(payload);
        }
        let attrs = Attributes::load(work, git_dir, rel).for_path(rel);
        let convert = match attrs.get("text") {
            Some(AttrValue::Unset) => false,
            Some(AttrValue::Set) => true,
            Some(AttrValue::Value(v)) if v.eq_ignore_ascii_case("auto") => {
                !is_binary_bytes(payload) && !has_bare_cr(payload) && !has_cr_in_index()
            }
            _ => {
                if matches!(
                    attrs.get("eol"),
                    Some(AttrValue::Value(v))
                        if v.eq_ignore_ascii_case("lf") || v.eq_ignore_ascii_case("crlf")
                ) {
                    true
                } else if matches!(self.autocrlf.as_deref(), Some("true" | "input")) {
                    !is_binary_bytes(payload) && !has_bare_cr(payload) && !has_cr_in_index()
                } else {
                    false
                }
            }
        };
        if !convert {
            return std::borrow::Cow::Borrowed(payload);
        }
        let mut out = Vec::with_capacity(payload.len());
        let mut i = 0;
        while i < payload.len() {
            if payload[i] == b'\r' && i + 1 < payload.len() && payload[i + 1] == b'\n' {
                out.push(b'\n');
                i += 2;
            } else {
                out.push(payload[i]);
                i += 1;
            }
        }
        std::borrow::Cow::Owned(out)
    }

    /// Convert canonical LF blob bytes into worktree EOL representation on checkout
    /// per gitattributes(5) (`-text`/`binary`, `eol=crlf|lf`, `text`/`text=auto`, `core.autocrlf`, `core.eol`).
    pub fn normalize_checkout<'a>(
        &self,
        work: &Path,
        git_dir: &Path,
        rel: &str,
        payload: &'a [u8],
    ) -> std::borrow::Cow<'a, [u8]> {
        const KEYWORD: &[u8] = b"$Id$";
        let has_keyword = payload.windows(KEYWORD.len()).any(|w| w == KEYWORD);
        if !has_keyword
            || is_binary_bytes(payload)
            || !matches!(
                Attributes::load(work, git_dir, rel)
                    .for_path(rel)
                    .get("ident"),
                Some(AttrValue::Set)
            )
        {
            return self.normalize_checkout_eol(work, git_dir, rel, payload);
        }
        // `ident`: `$Id$` becomes `$Id: <blob object name> $` before the
        // line-ending conversion (gitattributes(5)).
        let format = match arks_config::ConfigSet::load(Some(git_dir))
            .get("extensions.objectformat")
            .as_deref()
        {
            Some("sha256") => arks_store::ObjectFormat::Sha256,
            _ => arks_store::ObjectFormat::Sha1,
        };
        let Ok(oid) = arks_object::RawObject::new(arks_object::ObjectKind::Blob, payload.to_vec())
            .oid(format)
        else {
            return self.normalize_checkout_eol(work, git_dir, rel, payload);
        };
        let expanded_keyword = format!("$Id: {} $", oid.to_hex()).into_bytes();
        let mut expanded = Vec::with_capacity(payload.len() + 64);
        let mut i = 0;
        while i < payload.len() {
            if payload[i..].starts_with(KEYWORD) {
                expanded.extend_from_slice(&expanded_keyword);
                i += KEYWORD.len();
            } else {
                expanded.push(payload[i]);
                i += 1;
            }
        }
        std::borrow::Cow::Owned(
            self.normalize_checkout_eol(work, git_dir, rel, &expanded)
                .into_owned(),
        )
    }

    /// Write `content` into the file `rel` of the work tree as a checkout does.
    pub(crate) fn write_file(
        &self,
        repo: &arks_repo::Repository,
        work: &Path,
        rel: &str,
        content: &[u8],
    ) -> std::io::Result<()> {
        let content = self.normalize_checkout(work, repo.common_dir(), rel, content);
        std::fs::write(work.join(rel), content)
    }

    /// The line-ending part of [`Self::normalize_checkout`].
    fn normalize_checkout_eol<'a>(
        &self,
        work: &Path,
        git_dir: &Path,
        rel: &str,
        payload: &'a [u8],
    ) -> std::borrow::Cow<'a, [u8]> {
        if !payload.contains(&b'\n') {
            return std::borrow::Cow::Borrowed(payload);
        }
        let attrs = Attributes::load(work, git_dir, rel).for_path(rel);
        if matches!(attrs.get("text"), Some(AttrValue::Unset)) {
            return std::borrow::Cow::Borrowed(payload);
        }
        let text_auto = matches!(
            attrs.get("text"),
            Some(AttrValue::Value(v)) if v.eq_ignore_ascii_case("auto")
        );
        if text_auto && (is_binary_bytes(payload) || payload.contains(&b'\r')) {
            return std::borrow::Cow::Borrowed(payload);
        }
        let want_crlf = match attrs.get("eol") {
            Some(AttrValue::Value(v)) if v.eq_ignore_ascii_case("crlf") => true,
            Some(AttrValue::Value(v)) if v.eq_ignore_ascii_case("lf") => false,
            _ => {
                let text_enabled = matches!(attrs.get("text"), Some(AttrValue::Set)) || text_auto;
                if text_enabled {
                    matches!(self.autocrlf.as_deref(), Some("true"))
                        || matches!(self.core_eol.as_deref(), Some("crlf"))
                        || (cfg!(windows) && !matches!(self.core_eol.as_deref(), Some("lf")))
                } else if matches!(self.autocrlf.as_deref(), Some("true")) {
                    !is_binary_bytes(payload) && !payload.contains(&b'\r')
                } else {
                    false
                }
            }
        };
        if !want_crlf {
            return std::borrow::Cow::Borrowed(payload);
        }
        let mut out = Vec::with_capacity(payload.len() + 16);
        let mut prev = 0u8;
        for &b in payload {
            if b == b'\n' && prev != b'\r' {
                out.push(b'\r');
            }
            out.push(b);
            prev = b;
        }
        std::borrow::Cow::Owned(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn eol_checkin_and_checkout_honor_text_eol_and_binary_attrs() {
        let tmp = tempfile::TempDir::new().unwrap();
        let work = tmp.path();
        let git_dir = work.join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        fs::write(
            work.join(".gitattributes"),
            "* text=auto\n*.win text eol=crlf\n*.lf text eol=lf\n*.bin binary\n",
        )
        .unwrap();
        let eol = EolConfig {
            autocrlf: Some("false".into()),
            core_eol: None,
            safecrlf: SafeCrlf::Off,
        };

        assert_eq!(
            eol.normalize_checkin(work, &git_dir, "a.win", b"one\r\ntwo\r\n")
                .as_ref(),
            b"one\ntwo\n"
        );
        assert_eq!(
            eol.normalize_checkin(work, &git_dir, "a.lf", b"one\r\ntwo\r\n")
                .as_ref(),
            b"one\ntwo\n"
        );
        let bin = b"\x00\x01\r\n\xff\xfe";
        assert_eq!(
            eol.normalize_checkin(work, &git_dir, "a.bin", bin).as_ref(),
            bin
        );
        // text=auto skips NUL-containing binary payloads
        assert_eq!(
            eol.normalize_checkin(work, &git_dir, "raw.dat", bin)
                .as_ref(),
            bin
        );

        assert_eq!(
            eol.normalize_checkout(work, &git_dir, "a.win", b"one\ntwo\n")
                .as_ref(),
            b"one\r\ntwo\r\n"
        );
        assert_eq!(
            eol.normalize_checkout(work, &git_dir, "a.lf", b"one\ntwo\n")
                .as_ref(),
            b"one\ntwo\n"
        );
        assert_eq!(
            eol.normalize_checkout(work, &git_dir, "a.bin", bin)
                .as_ref(),
            bin
        );
    }

    #[test]
    fn eol_auto_preserves_bare_cr_and_has_cr_in_index() {
        let tmp = tempfile::TempDir::new().unwrap();
        let work = tmp.path();
        let git_dir = work.join(".git");
        fs::create_dir_all(&git_dir).unwrap();
        let eol = EolConfig {
            autocrlf: Some("true".into()),
            core_eol: None,
            safecrlf: SafeCrlf::Off,
        };

        let bare_cr = b"Updating files:  25%\rUpdating files: 100%\nline\r\n";
        assert_eq!(
            eol.normalize_checkout(work, &git_dir, "P10b.log", bare_cr)
                .as_ref(),
            bare_cr
        );
        assert_eq!(
            eol.normalize_checkin_with(work, &git_dir, "P10b.log", bare_cr, || false)
                .as_ref(),
            bare_cr
        );

        let crlf = b"col1,col2\r\n1,2\r\n";
        assert_eq!(
            eol.normalize_checkout(work, &git_dir, "telemetry.csv", crlf)
                .as_ref(),
            crlf
        );
        // i/crlf tracked blob -> has_cr_in_index=true -> keep CRLF untouched
        assert_eq!(
            eol.normalize_checkin_with(work, &git_dir, "telemetry.csv", crlf, || true)
                .as_ref(),
            crlf
        );
        // i/lf tracked blob -> has_cr_in_index=false -> strip CRLF -> LF
        assert_eq!(
            eol.normalize_checkin_with(work, &git_dir, "readme.txt", crlf, || false)
                .as_ref(),
            b"col1,col2\n1,2\n"
        );
        // Explicit `text` attribute overrides has_cr_in_index
        fs::write(work.join(".gitattributes"), "*.txt text\n").unwrap();
        assert_eq!(
            eol.normalize_checkin_with(work, &git_dir, "forced.txt", crlf, || true)
                .as_ref(),
            b"col1,col2\n1,2\n"
        );
    }
}
