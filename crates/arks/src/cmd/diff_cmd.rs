//! `git diff` porcelain on the diff core: work tree vs index (default),
//! `--cached [<commit>]`, `<commit>` vs work tree, `<commit> <commit>`,
//! `A..B`, `A...B`, `--merge-base`, and `--no-index <path> <path>`.
//!
//! Porcelain defaults: rename detection on (`diff.renames`), the patch
//! format when none is chosen, `diff.context`, `diff.algorithm`,
//! `diff.noprefix` and `color.diff` / `color.ui`.
//!
//! Primary: <https://git-scm.com/docs/git-diff>, <https://git-scm.com/docs/diff-options>,
//! <https://git-scm.com/docs/git-config> (`diff.*`).

use crate::cmd::diffcore::emit::{EmitCtx, emit};
use crate::cmd::diffcore::options::{Detect, DiffOptions};
use crate::cmd::diffcore::sources::{
    DiffWorktreeCtx, index_entries, index_side, tree_sides, worktree_side_if_changed_at_with_ctx,
    worktree_side_with_ctx,
};
use crate::cmd::diffcore::{self, Content, Pair, Side, flat_pairs};
use crate::cmd::shared::resolve_rev;
use crate::cmd::{diff_blobs, rev_path};
use crate::error::{CliError, CliResult};
use crate::util::{open_repo_optional, read_index, work_tree};
use arks_oid::Oid;
use arks_repo::Repository;
use std::collections::{BTreeMap, BTreeSet};
use std::io::{self, Write};
use std::path::{Path, PathBuf};

/// Config-driven porcelain defaults (applied before explicit options win).
pub fn porcelain_defaults(repo: Option<&Repository>, o: &mut DiffOptions) -> CliResult<()> {
    let cfg = match repo {
        Some(r) => arks_config::ConfigSet::load(Some(r.common_dir())),
        None => arks_config::ConfigSet::load(None),
    };
    porcelain_defaults_from_config(&cfg, o)
}

/// Apply diff porcelain defaults from an already-loaded [`arks_config::ConfigSet`].
pub fn porcelain_defaults_from_config(
    cfg: &arks_config::ConfigSet,
    o: &mut DiffOptions,
) -> CliResult<()> {
    o.textconv = true;
    match cfg.get("diff.renames").map(|v| v.to_ascii_lowercase()) {
        Some(v) if v == "copies" || v == "copy" => o.detect = Detect::Copies,
        Some(v) if matches!(v.as_str(), "false" | "no" | "off" | "0") => o.detect = Detect::Off,
        _ => o.detect = Detect::Renames,
    }
    if let Some(n) = cfg.get("diff.context").and_then(|v| v.parse().ok()) {
        o.context = Some(n);
    }
    if let Some(a) = cfg
        .get("diff.algorithm")
        .and_then(|v| crate::cmd::diffcore::xdiff::Algo::parse(&v))
    {
        o.line.algo = a;
    }
    if cfg.get_bool("diff.noprefix") == Some(true) {
        o.src_prefix.clear();
        o.dst_prefix.clear();
    }
    if let Some(fmt) = cfg
        .get("diff.submodule")
        .and_then(|v| crate::cmd::diffcore::options::SubmoduleFormat::parse(&v))
    {
        o.submodule = fmt;
    }
    o.rename_limit = rename_limit(cfg, "diff.renamelimit")?;
    let color = cfg.get("color.diff").or_else(|| cfg.get("color.ui"));
    if let Some(c) = color
        && matches!(c.to_ascii_lowercase().as_str(), "always")
    {
        o.color = Some(true);
    }
    Ok(())
}

/// The limit in the setting `key`; 0 and less is no limit.
pub fn rename_limit(cfg: &arks_config::ConfigSet, key: &str) -> CliResult<Option<usize>> {
    let Some(value) = cfg.get(key) else {
        return Ok(None);
    };
    let bad = |why: &str| {
        CliError::fatal(format!(
            "bad numeric config value '{value}' for '{key}': {why}"
        ))
    };
    let limit = crate::cmd::config::parse_int(&value).ok_or_else(|| bad("invalid unit"))?;
    let limit = i32::try_from(limit).map_err(|_| bad("out of range"))?;
    Ok(Some(usize::try_from(limit).unwrap_or(0)))
}

/// Parse diff options on top of porcelain defaults: explicit options are
/// applied after the config so they win.
pub fn parse_porcelain(
    repo: Option<&Repository>,
    args: &[String],
) -> CliResult<(DiffOptions, Vec<String>)> {
    let mut o = DiffOptions::default();
    porcelain_defaults(repo, &mut o)?;
    let rest = o.parse_all(args)?;
    o.finish()?;
    Ok((o, rest))
}

fn clean_lexical(p: &Path) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for c in p.components() {
        match c {
            Component::CurDir => {}
            Component::ParentDir => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else {
                    out.push(c);
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out
}

fn normalize_absolute_or_missing(p: &Path) -> PathBuf {
    if let Ok(canon) = std::fs::canonicalize(p) {
        return diffcore::strip_verbatim(canon);
    }
    let mut missing = Vec::new();
    let mut cur = p;
    while let Some(name) = cur.file_name() {
        missing.push(name.to_os_string());
        if let Some(parent) = cur.parent() {
            cur = parent;
            if let Ok(canon) = std::fs::canonicalize(cur) {
                let mut out = diffcore::strip_verbatim(canon);
                for comp in missing.into_iter().rev() {
                    out.push(comp);
                }
                return clean_lexical(&out);
            }
        } else {
            break;
        }
    }
    clean_lexical(&diffcore::strip_verbatim(p.to_path_buf()))
}

/// Worktree-relative pathspec (cwd-relative input), `/`-separated.
pub(crate) fn pathspec(work: &Path, p: &str) -> CliResult<String> {
    crate::cmd::core::refuse_empty_pathspec(p)?;
    let work_norm = diffcore::normalize_for_prefix(work);
    let path = Path::new(p);
    let abs = if path.is_absolute() {
        normalize_absolute_or_missing(path)
    } else {
        std::env::current_dir()
            .map(|c| clean_lexical(&diffcore::normalize_for_prefix(&c).join(path)))
            .unwrap_or_else(|_| clean_lexical(path))
    };
    let rel =
        diffcore::relative_work_path(&abs, &work_norm).unwrap_or_else(|| p.replace('\\', "/"));
    let rel = rel
        .trim_start_matches("./")
        .trim_end_matches('/')
        .to_string();
    Ok(if rel == "." { String::new() } else { rel })
}

/// Current directory relative to the work tree (`--relative` default).
pub fn cwd_prefix(work: &Path) -> String {
    std::env::current_dir()
        .ok()
        .and_then(|c| diffcore::relative_work_path(&c, work))
        .map(|r| r.trim_end_matches('/').to_string())
        .unwrap_or_default()
}

fn keep_specs(map: BTreeMap<String, Side>, specs: &[String]) -> BTreeMap<String, Side> {
    if specs.is_empty() {
        return map;
    }
    map.into_iter()
        .filter(|(k, _)| diffcore::spec_match(k, specs))
        .collect()
}

/// Write the queue (to `--output` when given) and compute the exit status.
pub fn finish_output(
    c: &Content<'_>,
    o: &DiffOptions,
    ctx: EmitCtx,
    pairs: &[Pair],
) -> CliResult<()> {
    if !o.quiet {
        if let Some(path) = &o.output {
            let mut f = io::BufWriter::new(std::fs::File::create(path).map_err(|e| {
                CliError::fatal(format!("could not open '{path}' for writing: {e}"))
            })?);
            emit(&mut f, c, o, ctx, pairs)?;
            f.flush()?;
        } else {
            let mut out = io::BufWriter::with_capacity(256 * 1024, io::stdout().lock());
            emit(&mut out, c, o, ctx, pairs)?;
            out.flush()?;
        }
    }
    if o.check && crate::cmd::diffcore::emit::check_failed() {
        return Err(CliError::silent(if o.exit_code && !pairs.is_empty() {
            3
        } else {
            2
        }));
    }
    if o.exit_code && !pairs.is_empty() {
        return Err(CliError::silent(1));
    }
    Ok(())
}

pub fn cmd_diff(args: &[String]) -> CliResult<()> {
    // Cite: https://git-scm.com/docs/git-diff
    let _note = diffcore::rename::LimitNote::start();
    match diff_queue(args)? {
        Queue::NoIndex(files, mut o) => {
            if files.len() == 2
                && let Some(w) = crate::util::ignored_git_dir_warning()
            {
                eprintln!("{w}");
            }
            if o.color.is_none() {
                o.color = Some(crate::cmd::ergonomics::should_use_color(None));
            }
            diff_no_index(&files, &o)
        }
        Queue::Repo(repo, mut o, pairs, _) => {
            if o.color.is_none() {
                o.color = Some(crate::cmd::ergonomics::should_use_color(None));
            }
            let c = Content::new(&repo);
            finish_output(&c, &o, EmitCtx::default(), &pairs)
        }
    }
}

/// The resolved `git diff` request: `--no-index` files, or the filtered
/// pair queue of a repository comparison (after rename detection) and
/// whether one side of it is the work tree.
#[allow(clippy::large_enum_variant)] // one short-lived value per command
pub enum Queue {
    NoIndex(Vec<String>, DiffOptions),
    Repo(Repository, DiffOptions, Vec<Pair>, bool),
}

/// `diff` without a repository takes two paths and nothing else.
fn warn_outside(two_paths: bool) {
    if !two_paths {
        eprintln!(
            "warning: Not a git repository. Use --no-index to compare two paths outside a working tree"
        );
    }
}

/// `--merge-base`: the first side is the merge base of the two commits, or of the one and `HEAD`.
fn start_at_merge_base(repo: &Repository, revs: &mut [Oid]) -> CliResult<()> {
    let other = match revs {
        [_] => resolve_rev(repo, "HEAD")?,
        [_, other] => *other,
        _ => return Err(CliError::fatal("--merge-base requires a commit")),
    };
    revs[0] = arks_repo::merge_base_oid(repo, &revs[0], &other)?
        .ok_or_else(|| CliError::fatal("no merge base found"))?;
    Ok(())
}

/// Parse `git diff` arguments and build the pair queue without emitting it
/// (shared with `difftool`, which launches a tool per pair instead).
pub fn diff_queue(args: &[String]) -> CliResult<Queue> {
    let repo = open_repo_optional()?;
    let (mut o, rest) = parse_porcelain(repo.as_ref(), args)?;
    let mut cached = false;
    let mut no_index = false;
    let mut merge_base = false;
    let mut positional = Vec::new();
    let mut paths_raw: Vec<String> = Vec::new();
    let mut after_dd = false;
    for a in &rest {
        if after_dd {
            paths_raw.push(a.clone());
            continue;
        }
        match a.as_str() {
            "--" => after_dd = true,
            "--cached" | "--staged" => cached = true,
            "--no-index" => no_index = true,
            "--merge-base" => merge_base = true,
            "-1" | "--base" | "-2" | "--ours" | "-3" | "--theirs" | "-0" => {}
            x if x.starts_with('-') && x.len() > 1 => {
                return Err(CliError::NotImplemented(format!("unsupported option: {x}")));
            }
            _ => positional.push(a.clone()),
        }
    }
    if !o.any_format() {
        o.patch = true;
    }
    if no_index || repo.is_none() {
        let files = [positional, paths_raw].concat();
        warn_outside(no_index || files.len() == 2);
        return Ok(Queue::NoIndex(files, o));
    }
    let repo = repo.unwrap_or_else(|| unreachable!());
    let work = work_tree(&repo)?;
    let mut named: Vec<(&str, Oid)> = Vec::new();
    let mut specs: Vec<String> = paths_raw
        .iter()
        .map(|p| pathspec(&work, p))
        .collect::<CliResult<_>>()?;
    for p in &positional {
        if let Some(range) = rev_path::range(&repo, p) {
            let (mut a, b) = range.oids;
            if range.symmetric {
                let commit = |oid| {
                    crate::cmd::shared::peel_to_kind(
                        &repo,
                        oid,
                        crate::cmd::shared::ObjKind::Commit,
                        p,
                    )
                };
                let (Ok(left), Ok(right)) = (commit(&a), commit(&b)) else {
                    return Err(diff_blobs::no_commits(&repo, p, [&a, &b]));
                };
                a = arks_repo::merge_base_oid(&repo, &left, &right)?
                    .ok_or_else(|| CliError::Msg(format!("{p}: no merge base")))?;
            }
            named.extend([(range.names.0, a), (range.names.1, b)]);
            continue;
        }
        match resolve_rev(&repo, p) {
            Ok(oid) => named.push((p, oid)),
            Err(_) if !p.is_empty() && (work.join(p).exists() || Path::new(p).exists()) => {
                specs.push(pathspec(&work, p)?);
            }
            Err(error) => return Err(rev_path::unresolved(p, error)),
        }
    }
    let blobs = diff_blobs::pairs(&repo, &work, &named, &specs, cached)?;
    let mut revs: Vec<Oid> = named.iter().map(|(_, oid)| *oid).collect();
    if merge_base && blobs.is_none() {
        start_at_merge_base(&repo, &mut revs)?;
    }
    if let Some(r) = o.relative.as_mut() {
        if r.is_empty() {
            *r = cwd_prefix(&work);
        } else {
            *r = r.replace('\\', "/").trim_end_matches('/').to_string();
        }
    }
    let tree_of = |oid: &Oid, name: &str| -> CliResult<Oid> {
        crate::cmd::shared::peel_to_kind(&repo, oid, crate::cmd::shared::ObjKind::Tree, name)
    };
    let (mut pairs, unchanged, unmerged) = if let Some(pairs) = blobs {
        (pairs, Vec::new(), BTreeSet::new())
    } else if revs.len() == 2 && !o.find_copies_harder {
        let ta = tree_of(&revs[0], "rev")?;
        let tb = tree_of(&revs[1], "rev")?;
        let pairs = diffcore::tree_pairs(&repo, Some(&ta), Some(&tb), true, false, &specs)?;
        (pairs, Vec::new(), BTreeSet::new())
    } else if revs.is_empty() && !cached && !o.find_copies_harder {
        let cwd_is_work = crate::util::cwd().ok().is_some_and(|c| {
            diffcore::normalize_for_prefix(&c) == diffcore::normalize_for_prefix(&work)
        });
        let entries = read_index(&repo)?.entries;
        let mut unmerged = BTreeSet::new();
        let mut stage0 = Vec::with_capacity(entries.len());
        for e in &entries {
            if e.stage() != 0 {
                unmerged.insert(e.path.clone());
                continue;
            }
            if diffcore::spec_match(&e.path, &specs) {
                stage0.push(e);
            }
        }
        let wt_ctx = DiffWorktreeCtx::load_with_opts(&repo, &work, o.ignore_submodules)?;
        let pairs = if stage0.len() >= 256 {
            let workers = std::thread::available_parallelism()
                .map(|n| n.get())
                .unwrap_or(2)
                .clamp(1, 4);
            let chunk_len = stage0.len().div_ceil(workers);
            let repo_ref = &repo;
            let work_ref = &work;
            let wt_ctx_ref = &wt_ctx;
            let mut results: Vec<CliResult<Vec<Pair>>> = Vec::with_capacity(workers);
            std::thread::scope(|s| {
                let mut handles = Vec::with_capacity(workers);
                for chunk in stage0.chunks(chunk_len) {
                    handles.push(s.spawn(move || -> CliResult<Vec<Pair>> {
                        let mut local = Vec::new();
                        for &e in chunk {
                            if let Some(changed) = worktree_side_if_changed_at_with_ctx(
                                repo_ref,
                                work_ref,
                                wt_ctx_ref,
                                cwd_is_work,
                                e,
                                true,
                            )? {
                                local.push(Pair::new(Some(index_side(e)), changed));
                            }
                        }
                        Ok(local)
                    }));
                }
                for h in handles {
                    results.push(h.join().expect("diff stat worker"));
                }
            });
            let mut pairs = Vec::new();
            for res in results {
                pairs.extend(res?);
            }
            pairs
        } else {
            let mut pairs = Vec::new();
            for &e in &stage0 {
                if let Some(changed) = worktree_side_if_changed_at_with_ctx(
                    &repo,
                    &work,
                    &wt_ctx,
                    cwd_is_work,
                    e,
                    true,
                )? {
                    pairs.push(Pair::new(Some(index_side(e)), changed));
                }
            }
            pairs
        };
        (pairs, Vec::new(), unmerged)
    } else {
        let (index, unmerged) = index_entries(&repo)?;
        let index_map = || -> BTreeMap<String, Side> {
            index
                .iter()
                .map(|(p, e)| (p.clone(), index_side(e)))
                .collect()
        };
        let worktree_map = || -> CliResult<BTreeMap<String, Side>> {
            let wt_ctx = DiffWorktreeCtx::load_with_opts(&repo, &work, o.ignore_submodules)?;
            let mut m = BTreeMap::new();
            for (p, e) in &index {
                if let Some(s) = worktree_side_with_ctx(&repo, &work, &wt_ctx, e, true)? {
                    m.insert(p.clone(), s);
                }
            }
            Ok(m)
        };
        let empty_tree = || -> BTreeMap<String, Side> { BTreeMap::new() };
        let head_tree = || -> CliResult<BTreeMap<String, Side>> {
            match repo.head_oid() {
                Ok(h) => tree_sides(&repo, &tree_of(&h, "HEAD")?),
                Err(_) => Ok(empty_tree()),
            }
        };
        let (a, b) = match (revs.len(), cached) {
            (0, true) => (head_tree()?, index_map()),
            (0, false) => (index_map(), worktree_map()?),
            (1, true) => (tree_sides(&repo, &tree_of(&revs[0], "rev")?)?, index_map()),
            (1, false) => (
                tree_sides(&repo, &tree_of(&revs[0], "rev")?)?,
                worktree_map()?,
            ),
            (2, _) => (
                tree_sides(&repo, &tree_of(&revs[0], "rev")?)?,
                tree_sides(&repo, &tree_of(&revs[1], "rev")?)?,
            ),
            _ => {
                return Err(CliError::Usage(
                    "diff [--cached] [<commit> [<commit>]] [-- <path>...]".into(),
                ));
            }
        };
        let unchanged: Vec<Side> = if o.find_copies_harder {
            a.iter()
                .filter(|(k, s)| b.get(*k) == Some(*s) && diffcore::spec_match(k, &specs))
                .map(|(_, s)| s.clone())
                .collect()
        } else {
            Vec::new()
        };
        let (a, b) = (keep_specs(a, &specs), keep_specs(b, &specs));
        (flat_pairs(&a, &b), unchanged, unmerged)
    };
    if revs.is_empty() && !cached {
        for p in &unmerged {
            if diffcore::spec_match(p, &specs) {
                pairs.retain(|x| x.path() != p);
                let mut u = Pair::new(None, None);
                u.unmerged = true;
                u.new = Some(Side {
                    path: p.clone(),
                    mode: 0,
                    oid: None,
                    work: None,
                });
                pairs.push(u);
            }
        }
        pairs.sort_by(|x, y| x.path().cmp(y.path()));
    }
    {
        let c = Content::new(&repo);
        diffcore::transform_with_sources(&c, &o, &mut pairs, &unchanged)?;
    }
    let with_worktree = revs.len() < 2 && !cached;
    Ok(Queue::Repo(repo, o, pairs, with_worktree))
}

/// `diff --no-index <path> <path>`: compare two files or directories on
/// disk; exits 1 when they differ.
fn diff_no_index(files: &[String], o: &DiffOptions) -> CliResult<()> {
    let [a, b] = files else {
        return Err(CliError::Exit(
            129,
            "usage: git diff --no-index [<options>] <path> <path>".into(),
        ));
    };
    let fmt = arks_store::ObjectFormat::Sha1;
    let side = |p: &str| -> CliResult<BTreeMap<String, Side>> {
        let mut m = BTreeMap::new();
        let path = Path::new(p);
        let mut stack = vec![(path.to_path_buf(), String::new())];
        let is_dir = path.is_dir();
        while let Some((abs, rel)) = stack.pop() {
            let meta = std::fs::symlink_metadata(&abs).map_err(|e| {
                CliError::fatal(format!("Could not access '{}': {e}", abs.display()))
            })?;
            if meta.is_dir() {
                for ent in std::fs::read_dir(&abs)? {
                    let ent = ent?;
                    let name = ent.file_name().to_string_lossy().into_owned();
                    let r = if rel.is_empty() {
                        name
                    } else {
                        format!("{rel}/{name}")
                    };
                    stack.push((ent.path(), r));
                }
                continue;
            }
            let mode = if meta.file_type().is_symlink() {
                diffcore::MODE_LINK
            } else {
                crate::cmd::shared::file_mode(&meta)
            };
            let bytes = if mode == diffcore::MODE_LINK {
                crate::cmd::shared::read_link_git_bytes(&abs)?
            } else {
                std::fs::read(&abs)?
            };
            let oid = arks_object::RawObject::new(arks_object::ObjectKind::Blob, bytes).oid(fmt)?;
            let key = if is_dir { rel.clone() } else { String::new() };
            m.insert(
                key,
                Side {
                    path: abs.to_string_lossy().trim_start_matches("./").to_string(),
                    mode,
                    oid: Some(oid),
                    work: Some(abs.clone()),
                },
            );
        }
        Ok(m)
    };
    let (ma, mb) = (side(a)?, side(b)?);
    let mut pairs = Vec::new();
    let mut keys: Vec<&String> = ma.keys().chain(mb.keys()).collect();
    keys.sort();
    keys.dedup();
    for k in keys {
        let (x, y) = (ma.get(k), mb.get(k));
        if x.is_some() && y.is_some() && x.map(|s| (s.mode, s.oid)) == y.map(|s| (s.mode, s.oid)) {
            continue;
        }
        let p = Pair::new(x.cloned(), y.cloned());
        pairs.push(p);
    }
    // Without a repository the content cache needs one only for
    // abbreviations; compute them from content.
    let mut out = io::BufWriter::new(io::stdout().lock());
    if !o.quiet {
        no_index_emit(&mut out, o, &pairs)?;
    }
    out.flush()?;
    if pairs.is_empty() {
        return Ok(());
    }
    Err(CliError::silent(1))
}

/// Patch output for `--no-index` (no repository: plain abbreviations).
fn no_index_emit(out: &mut impl Write, o: &DiffOptions, pairs: &[Pair]) -> CliResult<()> {
    for p in pairs {
        let read = |s: &Option<Side>| -> Vec<u8> {
            s.as_ref()
                .and_then(|s| s.work.as_ref())
                .and_then(|w| std::fs::read(w).ok())
                .unwrap_or_default()
        };
        let (x, y) = (read(&p.old), read(&p.new));
        let name = |s: &Option<Side>| s.as_ref().map(|s| s.path.clone()).unwrap_or_default();
        let (na, nb) = (name(&p.old), name(&p.new));
        let na = if na.is_empty() { nb.clone() } else { na };
        let nb = if nb.is_empty() { na.clone() } else { nb };
        if o.name_only {
            writeln!(out, "{nb}")?;
            continue;
        }
        if o.name_status {
            writeln!(out, "{}\t{nb}", p.status())?;
            continue;
        }
        crate::cmd::unified_diff::write_file_patch_paths(
            out,
            arks_store::ObjectFormat::Sha1,
            (&na, &nb),
            p.old.as_ref().map(|_| x.as_slice()),
            p.new.as_ref().map(|_| y.as_slice()),
            o.context(),
        )?;
    }
    Ok(())
}
