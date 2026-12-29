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
//! global file, the root `.gitattributes` or `info/attributes`; the built-in
//! `binary` macro is `-diff -merge -text`. The lines are read by
//! [`arks_repo::AttributeLines`].
//!
//! Primary: <https://git-scm.com/docs/gitattributes>.

pub use arks_repo::AttrValue;
use arks_repo::{AttributeLines, read_attribute_file};
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

/// Attribute rules for one work tree.
pub struct Attributes {
    /// Lowest precedence first.
    files: Vec<AttributeLines>,
    /// Attribute names in git's registration order (built-in `binary`
    /// macro first, then first appearance in the order of reading: global,
    /// root `.gitattributes`, `info/attributes`, subdirectories); `-a`
    /// lists attributes in this order.
    order: Vec<String>,
    /// `core.ignoreCase`: patterns match without regard to case.
    ignore_case: bool,
}

impl Attributes {
    pub fn load(work: &Path, git_dir: &Path, rel: &str) -> Self {
        Self::load_with(git_dir, rel, &|name| read_attribute_file(&work.join(name)))
    }

    /// [`Self::load`] with a reader for the `.gitattributes` files of the work tree, which
    /// gets their path below `work`.
    pub(crate) fn load_with(
        git_dir: &Path,
        rel: &str,
        read: &dyn Fn(&str) -> Option<String>,
    ) -> Self {
        let directories = rel.match_indices('/').map(|(at, _)| &rel[..at]);
        let texts: Vec<(String, String)> = std::iter::once("")
            .chain(directories)
            .filter_map(|dir| Some((dir.to_string(), read(&file_name(dir))?)))
            .collect();
        Self::from_texts(&texts, git_dir)
    }

    /// Attribute names in registration order (for `check-attr -a`).
    pub fn order(&self) -> &[String] {
        &self.order
    }

    /// Attributes read from `.gitattributes` texts instead of the work
    /// tree: `files` holds `(directory, text)` pairs (`""` for the root), as
    /// found in a tree. The global file comes below them, `$GIT_DIR/info/attributes` wins.
    pub fn from_texts(texts: &[(String, String)], git_dir: &Path) -> Self {
        let cfg = arks_config::ConfigSet::load(Some(git_dir));
        let own = |path: &Path| {
            let text = read_attribute_file(path).unwrap_or_default();
            AttributeLines::read(&text, "", &shown(path), true)
        };
        let global = global_file(&cfg).map_or_else(AttributeLines::default, |path| own(&path));
        let mut texts: Vec<&(String, String)> = texts.iter().collect();
        // Shallower directories first, so deeper files take precedence.
        texts
            .sort_by_key(|(dir, _)| (dir.matches('/').count() + usize::from(!dir.is_empty()), dir));
        let (root, below): (Vec<_>, Vec<_>) =
            texts.into_iter().partition(|(dir, _)| dir.is_empty());
        let lines = |(dir, text): &(String, String)| {
            AttributeLines::read(text, dir, &file_name(dir), dir.is_empty())
        };
        let mut files = vec![global];
        files.extend(root.into_iter().map(lines));
        let common = arks_repo::resolve_common_dir(git_dir);
        let common = common.unwrap_or_else(|_| git_dir.to_path_buf());
        let info = own(&common.join("info").join("attributes"));
        let below: Vec<AttributeLines> = below.into_iter().map(lines).collect();
        let mut order: Vec<String> = ["binary", "diff", "merge", "text"]
            .map(str::to_string)
            .to_vec();
        for name in files
            .iter()
            .chain([&info])
            .chain(&below)
            .flat_map(AttributeLines::names)
        {
            if !order.contains(name) {
                order.push(name.clone());
            }
        }
        files.extend(below);
        files.push(info);
        Self {
            files,
            order,
            ignore_case: cfg.get_bool("core.ignorecase").unwrap_or(false),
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
        let files: Vec<&AttributeLines> = self.files.iter().collect();
        AttributeLines::states(&files, rel, is_directory, self.ignore_case)
    }
}

/// `core.attributesFile`, or the place that gitattributes(5) names without it.
fn global_file(cfg: &arks_config::ConfigSet) -> Option<PathBuf> {
    cfg.get_path("core.attributesFile").or_else(|| {
        std::env::var_os("XDG_CONFIG_HOME")
            .filter(|v| !v.is_empty())
            .map(|x| PathBuf::from(x).join("git").join("attributes"))
            .or_else(|| {
                std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config/git/attributes"))
            })
    })
}

fn file_name(dir: &str) -> String {
    if dir.is_empty() {
        ".gitattributes".to_string()
    } else {
        format!("{dir}/.gitattributes")
    }
}

/// `path` as a message names it: from the current directory when it lies below that.
fn shown(path: &Path) -> String {
    let here = std::env::current_dir().ok();
    let real = here.as_ref().and_then(|here| here.canonicalize().ok());
    let mut heres = here.iter().chain(&real);
    let below = heres.find_map(|here| path.strip_prefix(here).ok());
    crate::cmd::pathspec_args::shown(below.unwrap_or(path))
}

/// `ident` on check-in: `$Id: <any text> $` is stored as `$Id$`
/// (gitattributes(5)). The text ends at the first `$` and stays on one line; without that `$` it
/// is no keyword. A binary file is no exception.
pub(crate) fn collapse_ident_keywords(data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(data.len());
    let mut rest = data;
    while let Some(start) = rest.windows(4).position(|w| w == b"$Id:") {
        let (before, keyword) = rest.split_at(start);
        out.extend_from_slice(before);
        let end = keyword[4..].iter().position(|b| matches!(b, b'$' | b'\n'));
        rest = match end.map(|at| at + 4) {
            Some(end) if keyword[end] == b'$' => {
                out.extend_from_slice(b"$Id$");
                &keyword[end + 1..]
            }
            Some(end) => {
                out.extend_from_slice(&keyword[..end]);
                &keyword[end..]
            }
            None => {
                out.extend_from_slice(keyword);
                &[]
            }
        };
    }
    out.extend_from_slice(rest);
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
    let attrs = Attributes::load(work, repo.git_dir(), rel).for_path(rel);
    if names_an_encoding(&attrs) {
        return true;
    }
    let value = |name: &str| match attrs.get(name) {
        Some(AttrValue::Value(v)) if !v.is_empty() => Some(v.as_str()),
        _ => None,
    };
    value("filter").is_some_and(|name| {
        let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
        name == "lfs"
            || ["clean", "process"].iter().any(|kind| {
                cfg.get(&format!("filter.{name}.{kind}"))
                    .is_some_and(|command| !command.trim().is_empty())
            })
    })
}

/// Whether `working-tree-encoding` names another encoding than UTF-8 for `rel`.
pub(crate) fn has_encoding(repo: &arks_repo::Repository, work: &Path, rel: &str) -> bool {
    names_an_encoding(&Attributes::load(work, repo.git_dir(), rel).for_path(rel))
}

fn names_an_encoding(attrs: &BTreeMap<String, AttrValue>) -> bool {
    match attrs.get("working-tree-encoding") {
        Some(AttrValue::Value(v)) => {
            !["", "utf-8", "utf8"].contains(&v.to_ascii_lowercase().as_str())
        }
        _ => false,
    }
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
    pub fn load_for_add(git_dir: &Path, renormalize: bool) -> Self {
        let mut settings = Self::load(git_dir);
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
        self.normalize_checkin_with(work, repo.git_dir(), rel, payload, || {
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
        self.normalize_checkin_eol_with(work, repo.git_dir(), rel, payload, || {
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

    /// Write `content` into the file `rel` of the work tree as a checkout does.
    pub(crate) fn write_file(
        &self,
        repo: &arks_repo::Repository,
        work: &Path,
        rel: &str,
        content: &[u8],
    ) -> std::io::Result<()> {
        let content = self.normalize_checkout(work, repo.git_dir(), rel, content);
        std::fs::write(work.join(rel), content)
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
    use std::fs;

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
