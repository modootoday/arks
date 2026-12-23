//! `arks sparse-checkout`: init, set, add, list, disable, reapply and
//! check-rules in cone and non-cone mode (skip-worktree outside the rules).
//!
//! Primary: <https://git-scm.com/docs/git-sparse-checkout>

use crate::cmd::switch_tree::worktree_clean;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree, write_index};
use arks_index::{CE_EXTENDED, IndexEntry};
use std::collections::HashSet;
use std::fs;
use std::path::Path;

/// Extended-flag bit: skip-worktree (`gitformat-index` / cache.h CE_SKIP_WORKTREE).
const CE_SKIP_WORKTREE: u16 = 0x4000;

const USAGE: &str = "usage: git sparse-checkout (init | list | set | add | reapply | disable | check-rules) [<options>]";

pub fn cmd_sparse_checkout(args: &[String]) -> CliResult<()> {
    // Every subcommand and option of `git sparse-checkout -h`.
    // Cite: https://git-scm.com/docs/git-sparse-checkout
    use crate::cmd::opt_parse::{Mode, parse};
    use crate::cmd::porcelain_opts as t;
    let Some(sub) = args.first().map(String::as_str) else {
        return Err(CliError::Exit(
            129,
            format!("error: need a subcommand\n{USAGE}\n"),
        ));
    };
    let rest = &args[1..];
    let p = |defs| {
        parse(
            &format!("sparse-checkout {sub}"),
            rest,
            defs,
            Mode::default(),
        )
    };
    match sub {
        "init" => {
            let p = p(t::SPARSE_CHECKOUT__INIT)?;
            sparse_init(p.flag("cone") != Some(false), p.flag("sparse-index"))
        }
        "set" | "add" => {
            let defs = if sub == "set" {
                t::SPARSE_CHECKOUT__SET
            } else {
                t::SPARSE_CHECKOUT__ADD
            };
            let p = p(defs)?;
            let mut pats = p.args();
            pats.extend(p.after_dashdash());
            if p.on("stdin") {
                let mut s = String::new();
                std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
                pats.extend(
                    s.lines()
                        .map(|l| l.trim().to_string())
                        .filter(|l| !l.is_empty()),
                );
            }
            let repo = open_repo()?;
            let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
            let truthy = |k: &str| {
                cfg.get(k)
                    .map(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"))
            };
            let existing_cone = truthy("core.sparseCheckoutCone").unwrap_or(true);
            if sub == "add" {
                if truthy("core.sparseCheckout") != Some(true) {
                    return Err(CliError::fatal("no sparse-checkout to add to"));
                }
                let old = fs::read_to_string(repo.git_dir().join("info/sparse-checkout"))
                    .unwrap_or_default();
                let mut all: Vec<String> = if existing_cone {
                    cone_dirs_from_patterns(&old)
                } else {
                    old.lines().map(String::from).collect()
                };
                all.extend(pats);
                drop(repo);
                return sparse_set(&all, existing_cone, None);
            }
            let cone = p.flag("cone").unwrap_or(existing_cone);
            drop(repo);
            sparse_set(&pats, cone, p.flag("sparse-index"))
        }
        "list" => {
            let _ = p(&[])?;
            sparse_list()
        }
        "disable" => {
            let _ = p(&[])?;
            sparse_disable()
        }
        "reapply" => {
            let p = p(t::SPARSE_CHECKOUT__REAPPLY)?;
            sparse_reapply(p.flag("cone"), p.flag("sparse-index"))
        }
        "check-rules" => {
            let p = p(t::SPARSE_CHECKOUT__CHECK_RULES)?;
            check_rules(p.on("-z"), p.flag("cone"), p.value("rules-file"))
        }
        other => Err(CliError::Exit(
            129,
            format!("error: unknown subcommand: `{other}'\n{USAGE}\n"),
        )),
    }
}

fn sparse_init(cone: bool, sparse_index: Option<bool>) -> CliResult<()> {
    // Primary: https://git-scm.com/docs/git-sparse-checkout
    // `init` writes config and baseline `/*` / `!/*/` (when absent) AND
    // immediately updates the index/worktree to match the sparsity patterns.
    let repo = open_repo()?;
    let path = repo.git_dir().join("info/sparse-checkout");
    let pats: Vec<String> = if path.is_file() {
        let text = fs::read_to_string(&path)?;
        if cone {
            cone_dirs_from_patterns(&text)
        } else {
            text.lines().map(String::from).collect()
        }
    } else {
        Vec::new()
    };
    drop(repo);
    sparse_set(&pats, cone, sparse_index)
}

fn sparse_set(pats: &[String], cone: bool, sparse_index: Option<bool>) -> CliResult<()> {
    let mut repo = open_repo()?;
    // SPARSE-001 (M20 Cx-3): concurrent sparse-checkout cone file rewrite.
    // Cite: https://git-scm.com/docs/git-sparse-checkout + layout info/sparse-checkout
    let sparse_lock = repo.git_dir().join("info/sparse-checkout.lock");
    if sparse_lock.is_file() {
        return Err(CliError::Msg(format!(
            "Unable to create '{}' (SPARSE-001 — concurrent sparse-checkout cone edits fail-closed)",
            sparse_lock.display()
        )));
    }
    // Before the first setting changes, as in git.
    let _lock = crate::index_lock::keep(&repo)?;
    set_config_bool(repo.git_dir(), "core.sparseCheckout", true)?;
    set_config_bool(repo.git_dir(), "core.sparseCheckoutCone", cone)?;
    if let Some(si) = sparse_index {
        set_config_bool(repo.git_dir(), "index.sparse", si)?;
    }
    let dirs: Vec<&str> = pats.iter().map(|d| d.trim_matches('/')).collect();
    let lines: Vec<String> = if cone {
        cone_patterns(&dirs)
    } else if pats.is_empty() {
        vec!["/*".into(), "!/*/".into()]
    } else {
        pats.to_vec()
    };
    let info = repo.git_dir().join("info");
    fs::create_dir_all(&info)?;
    fs::write(info.join("sparse-checkout"), lines.join("\n") + "\n")?;
    let work = work_tree(&repo)?;
    let had_index = repo.index_path().is_file();
    let records = crate::cmd::file_record::FileRecords::load(&repo)?;
    let mut index = read_index(&repo)?;
    if index.entries.is_empty() && !had_index {
        return Ok(());
    }
    // skip-worktree uses CE_EXTENDED → index version >= 3 (gitformat-index).
    if index.version < 3 {
        index.version = 3;
    }
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    for entry in &mut index.entries {
        if entry.stage() != 0 {
            continue;
        }
        let included = if cone {
            path_in_cone(&entry.path, &dirs)
        } else {
            matches_patterns(&entry.path, &lines)
        };
        let abs = work.join(&entry.path);
        if !included {
            // Files with local changes stay (git warns and leaves them).
            let dirty = match fs::symlink_metadata(&abs) {
                Ok(meta) if meta.is_file() || meta.file_type().is_symlink() => {
                    let path = &entry.path;
                    !worktree_clean(&repo, &work, &eol_cfg, records, path, Some(&*entry))
                        .unwrap_or(false)
                }
                _ => false,
            };
            if dirty {
                continue;
            }
            set_skip_worktree(entry, true);
            if abs.is_file() {
                let _ = fs::remove_file(&abs);
                crate::cmd::start_directory::remove_empty_parents(&work, &abs);
            }
        } else {
            let was_skipped = entry
                .flags_extended
                .is_some_and(|e| e & CE_SKIP_WORKTREE != 0);
            set_skip_worktree(entry, false);
            if was_skipped && !abs.exists() {
                if let Some(parent) = abs.parent() {
                    fs::create_dir_all(parent)?;
                }
                let payload = repo.get_object(&entry.oid)?.payload;
                if entry.mode == 0o120000 {
                    fs::write(&abs, payload)?;
                } else {
                    let out =
                        eol_cfg.normalize_checkout(&work, repo.common_dir(), &entry.path, &payload);
                    fs::write(&abs, out.as_ref())?;
                }
            }
        }
    }
    write_index(&repo, &index)?;
    let _ = &mut repo;
    Ok(())
}

/// Put the sparsity back after a command that rebuilt the index or wrote files: an entry
/// outside the patterns is marked again and, with `files`, its unchanged file goes. An entry
/// whose file stays loses the mark, and an unmerged path stays as it is
/// (git-sparse-checkout(1), "reapply").
fn restore_sparsity(files: bool) -> CliResult<()> {
    let Ok(repo) = open_repo() else {
        return Ok(());
    };
    if !is_sparse(&repo) || !repo.index_path().is_file() {
        return Ok(());
    }
    let Ok(work) = work_tree(&repo) else {
        return Ok(());
    };
    let text = fs::read_to_string(repo.git_dir().join("info/sparse-checkout")).unwrap_or_default();
    let cone = arks_config::ConfigSet::load(Some(repo.common_dir()))
        .get_bool("core.sparseCheckoutCone")
        .unwrap_or(true);
    let dirs = cone_dirs_from_patterns(&text);
    let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
    let lines: Vec<String> = text.lines().map(String::from).collect();
    let mut index = read_index(&repo)?;
    let eol_cfg = crate::cmd::attr::EolConfig::load(repo.common_dir());
    let mut leaving = Vec::new();
    let mut changed = false;
    for entry in &mut index.entries {
        if entry.stage() != 0 || entry.mode == 0o160000 {
            continue;
        }
        let included = if cone {
            path_in_cone(&entry.path, &dirs)
        } else {
            matches_patterns(&entry.path, &lines)
        };
        if included {
            continue;
        }
        let abs = work.join(&entry.path);
        // The file of an entry is in the directories of its path.
        let not_dir = |dir: &str| fs::symlink_metadata(work.join(dir)).is_ok_and(|m| !m.is_dir());
        let mut parents = entry
            .path
            .match_indices('/')
            .map(|(end, _)| &entry.path[..end]);
        if parents.any(not_dir) {
            continue;
        }
        let there = fs::symlink_metadata(&abs).is_ok();
        let goes = there && files && holds_entry(&repo, &work, &eol_cfg, entry).unwrap_or(false);
        if goes {
            leaving.push(abs);
        }
        let mark = goes || !there;
        if entry.is_skip_worktree() != mark {
            set_skip_worktree(entry, mark);
            changed = true;
        }
    }
    if changed {
        index.version = index.version.max(3);
        write_index(&repo, &index)?;
    }
    for file in leaving {
        let _ = fs::remove_file(&file);
        if let Some(parent) = file.parent() {
            let _ = remove_empty_parents(parent, &work);
        }
    }
    Ok(())
}

/// Is the file in the work tree what `entry` records, by its content?
fn holds_entry(
    repo: &arks_repo::Repository,
    work: &Path,
    eol_cfg: &crate::cmd::attr::EolConfig,
    entry: &IndexEntry,
) -> CliResult<bool> {
    let abs = work.join(&entry.path);
    let meta = fs::symlink_metadata(&abs)?;
    if meta.file_type().is_symlink() {
        let target = crate::cmd::shared::read_link_git_bytes(&abs)?;
        let blob = arks_object::RawObject::new(arks_object::ObjectKind::Blob, target);
        return Ok(entry.mode == 0o120000 && blob.oid(repo.object_format())? == entry.oid);
    }
    if !meta.is_file()
        || (cfg!(unix) && entry.mode == 0o120000)
        || crate::cmd::merge_helpers::executable_bit_changed(repo, entry, &meta)
    {
        return Ok(false);
    }
    let raw = fs::read(&abs)?;
    Ok(eol_cfg.worktree_blob_oid(repo, work, &entry.path, Some(&entry.oid), &raw)? == entry.oid)
}

/// What a command can move: HEAD, the entries of the index, and the newest stash.
fn position() -> Option<impl PartialEq> {
    let repo = open_repo().ok()?;
    let entries: Vec<_> = read_index(&repo)
        .ok()?
        .entries
        .iter()
        .map(|e| (e.path.clone(), e.stage(), e.mode, e.oid))
        .collect();
    let stash = fs::read(repo.common_dir().join("refs/stash")).ok();
    let head = fs::read(repo.git_dir().join("HEAD")).ok();
    Some((head, repo.head_oid().ok(), stash, entries))
}

/// Run `verb` and put the sparsity of a sparse checkout back afterwards, also when it
/// stopped (a conflict leaves the rest of the tree sparse as well). A command that moved
/// nothing, as one that was refused, leaves the files alone.
fn keeping_sparsity(verb: fn(&[String]) -> CliResult<()>, args: &[String]) -> CliResult<()> {
    if !open_repo().is_ok_and(|repo| is_sparse(&repo)) {
        return verb(args);
    }
    let before = position();
    let result = verb(args);
    if position() == before {
        return result;
    }
    result.and(restore_sparsity(true))
}

/// `am` rewrites the whole tree here, so the sparsity is put back in full.
/// Git 2.55 leaves a file that a patch changed outside the patterns in the
/// work tree; here it goes back to skip-worktree like the rest.
pub fn cmd_am(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_am, args)
}

pub fn cmd_reset(args: &[String]) -> CliResult<()> {
    let options = || args.iter().take_while(|a| *a != "--");
    let has = |names: &[&str]| options().any(|a| names.contains(&a.as_str()));
    let result = crate::cmd::cmd_reset(args);
    if has(&["--soft"]) {
        return result;
    }
    // Without one of these the files in the work tree stay.
    let files = has(&["--hard", "--keep", "--merge"]);
    let restored = restore_sparsity(files && result.is_ok());
    result.and(restored)
}

pub fn cmd_stash(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_stash, args)
}

pub fn cmd_cherry_pick(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_cherry_pick, args)
}

pub fn cmd_revert(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_revert, args)
}

pub fn cmd_rebase(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_rebase, args)
}

pub fn cmd_merge(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_merge, args)
}

pub fn cmd_pull(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_pull, args)
}

/// `checkout <paths>` brings the files that were asked for; only a switch, or `-f`, keeps out
/// what is outside.
pub fn cmd_checkout(args: &[String]) -> CliResult<()> {
    let head = || {
        let repo = open_repo().ok()?;
        let name = fs::read(repo.git_dir().join("HEAD")).ok()?;
        Some((name, repo.head_oid().ok()))
    };
    let before = head();
    let result = crate::cmd::cmd_checkout(args);
    let forced =
        args.iter().any(|a| a == "-f" || a == "--force") && !args.iter().any(|a| a == "--");
    if (forced && result.is_ok()) || head() != before {
        return result.and(restore_sparsity(true));
    }
    result
}

pub fn cmd_switch(args: &[String]) -> CliResult<()> {
    keeping_sparsity(crate::cmd::cmd_switch, args)
}

/// Non-cone patterns (gitignore syntax, last match wins, `!` negates).
fn matches_patterns(path: &str, lines: &[String]) -> bool {
    let mut included = false;
    for raw in lines {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let (neg, pat) = match line.strip_prefix('!') {
            Some(p) => (true, p),
            None => (false, line),
        };
        let dir_only = pat.ends_with('/');
        let pat = pat.trim_end_matches('/');
        let anchored = pat.starts_with('/') || pat.contains('/');
        let pat = pat.trim_start_matches('/');
        let comps: Vec<&str> = path.split('/').collect();
        let hit = if anchored {
            // Match the whole path or one of its leading directories.
            (1..=comps.len()).any(|n| {
                let prefix = comps[..n].join("/");
                let is_dir = n < comps.len();
                (!dir_only || is_dir) && glob_path(pat, &prefix)
            })
        } else {
            comps.iter().enumerate().any(|(i, c)| {
                let is_dir = i + 1 < comps.len();
                (!dir_only || is_dir) && glob_path(pat, c)
            })
        };
        if hit {
            included = !neg;
        }
    }
    included
}

/// fnmatch with FNM_PATHNAME: `*` and `?` do not cross `/`.
fn glob_path(pat: &str, s: &str) -> bool {
    fn rec(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len())
                .take_while(|i| *i == 0 || t[i - 1] != '/')
                .any(|i| rec(&p[1..], &t[i..])),
            Some('?') => !t.is_empty() && t[0] != '/' && rec(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && rec(&p[1..], &t[1..]),
        }
    }
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    rec(&p, &t)
}

pub(crate) fn is_sparse(repo: &arks_repo::Repository) -> bool {
    arks_config::ConfigSet::load(Some(repo.common_dir()))
        .get("core.sparseCheckout")
        .is_some_and(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"))
}

fn is_cone(repo: &arks_repo::Repository) -> bool {
    arks_config::ConfigSet::load(Some(repo.common_dir()))
        .get("core.sparseCheckoutCone")
        .is_none_or(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"))
}

/// The entries of `HEAD` that the patterns of a sparse checkout leave out and that have no file.
pub(crate) fn left_out(repo: &arks_repo::Repository) -> CliResult<Vec<IndexEntry>> {
    let mut out = Vec::new();
    let (true, Ok(head), Ok(work)) = (is_sparse(repo), repo.head_oid(), work_tree(repo)) else {
        return Ok(out);
    };
    let Ok(text) = fs::read_to_string(repo.git_dir().join("info/sparse-checkout")) else {
        return Ok(out);
    };
    let lines: Vec<String> = text.lines().map(String::from).collect();
    let dirs = cone_dirs_from_patterns(&text);
    let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
    let cone = is_cone(repo);
    for (path, file) in crate::cmd::switch_tree::commit_files(repo, &head)? {
        let included = match cone {
            true => path_in_cone(&path, &dirs),
            false => matches_patterns(&path, &lines),
        };
        if !included && fs::symlink_metadata(work.join(&path)).is_err() {
            let mut e =
                crate::cmd::working_tree::index_entry_for(repo, &path, file.oid, file.mode)?;
            set_skip_worktree(&mut e, true);
            out.push(e);
        }
    }
    arks_index::sort_entries(&mut out);
    Ok(out)
}

fn sparse_list() -> CliResult<()> {
    let repo = open_repo()?;
    if !is_sparse(&repo) {
        return Err(CliError::fatal("this worktree is not sparse"));
    }
    let path = repo.git_dir().join("info/sparse-checkout");
    if !path.is_file() {
        return Ok(());
    }
    let text = fs::read_to_string(&path)?;
    let cone = arks_config::ConfigSet::load(Some(repo.common_dir()))
        .get("core.sparseCheckoutCone")
        .is_none_or(|v| matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1"));
    if cone {
        for d in cone_dirs_from_patterns(&text) {
            println!("{d}");
        }
    } else {
        print!("{text}");
    }
    Ok(())
}

fn sparse_disable() -> CliResult<()> {
    let mut repo = open_repo()?;
    let _lock = crate::index_lock::keep(&repo)?;
    set_config_bool(repo.git_dir(), "core.sparseCheckout", false)?;
    let work = work_tree(&repo)?;
    let mut index = read_index(&repo)?;
    for entry in &mut index.entries {
        if entry.stage() != 0 {
            continue;
        }
        set_skip_worktree(entry, false);
    }
    write_index(&repo, &index)?;
    // Restore skipped files from HEAD when present.
    if let Ok(head) = repo.head_oid() {
        arks_remote::checkout_commit(&repo, &work, &head)?;
    }
    let _ = &mut repo;
    Ok(())
}

fn sparse_reapply(cone: Option<bool>, sparse_index: Option<bool>) -> CliResult<()> {
    let repo = open_repo()?;
    if !is_sparse(&repo) {
        return Err(CliError::fatal(
            "must be in a sparse-checkout to reapply sparsity patterns",
        ));
    }
    let path = repo.git_dir().join("info/sparse-checkout");
    let text = fs::read_to_string(&path).unwrap_or_default();
    let cone = cone.unwrap_or_else(|| is_cone(&repo));
    let pats: Vec<String> = if cone {
        cone_dirs_from_patterns(&text)
    } else {
        text.lines().map(String::from).collect()
    };
    drop(repo);
    sparse_set(&pats, cone, sparse_index)
}

/// `check-rules`: print the paths from stdin that the rules include.
fn check_rules(nul: bool, cone: Option<bool>, rules_file: Option<String>) -> CliResult<()> {
    let repo = open_repo()?;
    let (text, default_cone) = match &rules_file {
        Some(f) => (
            fs::read_to_string(f)
                .map_err(|_| CliError::fatal("unable to load existing sparse-checkout patterns"))?,
            true,
        ),
        None => {
            let t = fs::read_to_string(repo.git_dir().join("info/sparse-checkout"))
                .map_err(|_| CliError::fatal("unable to load existing sparse-checkout patterns"))?;
            (t, is_cone(&repo))
        }
    };
    let cone = cone.unwrap_or(default_cone);
    let lines: Vec<String> = if cone && rules_file.is_some() {
        // A rules file in cone mode lists directories.
        let dirs: Vec<&str> = text.lines().map(|l| l.trim().trim_matches('/')).collect();
        cone_patterns(&dirs)
    } else {
        text.lines().map(String::from).collect()
    };
    let dirs = cone_dirs_from_patterns(&lines.join("\n"));
    let dirs: Vec<&str> = dirs.iter().map(String::as_str).collect();
    let mut input = String::new();
    std::io::Read::read_to_string(&mut std::io::stdin(), &mut input)?;
    let sep = if nul { '\0' } else { '\n' };
    for path in input.split(sep).filter(|p| !p.is_empty()) {
        let hit = if cone {
            path_in_cone(path, &dirs)
        } else {
            matches_patterns(path, &lines)
        };
        if hit {
            print!("{path}{sep}");
        }
    }
    Ok(())
}

/// Parse recursive cone directories from a cone-mode `info/sparse-checkout` file,
/// omitting parent-only prefix entries paired with `!/<parent>/*/`.
fn cone_dirs_from_patterns(text: &str) -> Vec<String> {
    let mut parent_only: HashSet<String> = HashSet::new();
    let mut positive: Vec<String> = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line == "/*" || line == "!/*/" {
            continue;
        }
        if let Some(rest) = line.strip_prefix("!/") {
            if let Some(parent) = rest.strip_suffix("/*/") {
                let p = parent.trim_matches('/');
                if !p.is_empty() {
                    parent_only.insert(p.to_owned());
                }
            }
            continue;
        }
        if line.starts_with('!') {
            continue;
        }
        if let Some(rest) = line.strip_prefix('/') {
            let d = rest.trim_matches('/');
            if !d.is_empty() && !positive.iter().any(|x| x == d) {
                positive.push(d.to_owned());
            }
        }
    }
    positive
        .into_iter()
        .filter(|d| !parent_only.contains(d))
        .collect()
}

fn cone_patterns(dirs: &[&str]) -> Vec<String> {
    // Pin Git 2.39 cone file: `/*`, `!/*/`, then `/dir/` per directory
    // (recursive membership is implied by cone mode — no `/**` lines).
    // Cite: https://git-scm.com/docs/git-sparse-checkout
    // Each directory's strict ancestors appear as `/<parent>/` plus `!/<parent>/*/`.
    let mut out: Vec<String> = vec!["/*".into(), "!/*/".into()];
    let mut normalized: Vec<String> = Vec::new();
    for d in dirs {
        let d = d.trim_matches('/');
        if !d.is_empty() && !normalized.iter().any(|x| x == d) {
            normalized.push(d.to_owned());
        }
    }
    normalized.sort();
    // Drop redundant descendants already covered by an explicit recursive ancestor.
    let mut recursive: Vec<String> = Vec::new();
    for d in normalized {
        if !recursive.iter().any(|p| d.starts_with(&format!("{p}/"))) {
            recursive.push(d);
        }
    }
    let recursive_set: HashSet<&str> = recursive.iter().map(String::as_str).collect();
    let mut all: Vec<String> = Vec::new();
    for d in &recursive {
        let parts: Vec<&str> = d.split('/').collect();
        for n in 1..=parts.len() {
            let p = parts[..n].join("/");
            if !all.contains(&p) {
                all.push(p);
            }
        }
    }
    all.sort();
    for p in &all {
        out.push(format!("/{p}/"));
        if !recursive_set.contains(p.as_str()) {
            out.push(format!("!/{p}/*/"));
        }
    }
    out
}

fn path_in_cone(path: &str, dirs: &[&str]) -> bool {
    // Cone mode includes root files, recursive contents of every cone directory,
    // and direct sibling files inside ancestor directories along the cone path.
    if !path.contains('/') {
        return true;
    }
    let parent = path.rsplit_once('/').map(|(p, _)| p);
    for d in dirs {
        let d = d.trim_matches('/');
        if d.is_empty() {
            continue;
        }
        if path == d || path.starts_with(&format!("{d}/")) {
            return true;
        }
        if let Some(p) = parent
            && d.starts_with(&format!("{p}/"))
        {
            return true;
        }
    }
    false
}

pub(crate) fn set_skip_worktree(entry: &mut IndexEntry, skip: bool) {
    let mut flags = entry.flags;
    let mut ext = entry.flags_extended.unwrap_or(0);
    if skip {
        flags |= CE_EXTENDED;
        ext |= CE_SKIP_WORKTREE;
        entry.flags = flags;
        entry.flags_extended = Some(ext);
    } else {
        ext &= !CE_SKIP_WORKTREE;
        if ext == 0 {
            entry.flags = flags & !CE_EXTENDED;
            entry.flags_extended = None;
        } else {
            entry.flags = flags | CE_EXTENDED;
            entry.flags_extended = Some(ext);
        }
    }
}

fn set_config_bool(git_dir: &Path, key: &str, value: bool) -> CliResult<()> {
    let cfg_path = git_dir.join("config");
    let text = crate::cmd::config::read_to_edit(&cfg_path)?;
    let val = if value { "true" } else { "false" };
    let new = config_set_simple(&text, key, val)?;
    fs::write(&cfg_path, new)?;
    Ok(())
}

fn config_set_simple(text: &str, key: &str, value: &str) -> CliResult<String> {
    let (section, name) = key
        .rsplit_once('.')
        .ok_or_else(|| CliError::Usage(format!("bad config key {key}")))?;
    // Reuse the same append/replace strategy as cmd/config.rs (local only).
    if let Some(existing) = config_get_simple(text, section, name) {
        if existing == value {
            return Ok(text.to_string());
        }
        let mut out = String::new();
        let mut cur = None;
        for line in text.split_inclusive('\n') {
            let t = line.trim();
            if t.starts_with('[') && t.ends_with(']') {
                cur = Some(t[1..t.len() - 1].trim().to_string());
                out.push_str(line);
                continue;
            }
            if let Some(sec) = &cur
                && (sec.trim_matches('"') == section || *sec == section)
                && t.split_once('=')
                    .map(|(k, _)| k.trim() == name)
                    .unwrap_or(false)
            {
                out.push_str(&format!("\t{name} = {value}\n"));
                continue;
            }
            out.push_str(line);
        }
        return Ok(out);
    }
    let mut text = text.to_string();
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("[{section}]\n\t{name} = {value}\n"));
    Ok(text)
}

fn config_get_simple(text: &str, section: &str, name: &str) -> Option<String> {
    let mut cur = None;
    for line in text.lines() {
        let t = line.trim();
        if t.starts_with('[') && t.ends_with(']') {
            cur = Some(t[1..t.len() - 1].trim().trim_matches('"').to_string());
            continue;
        }
        if let Some(sec) = &cur
            && (sec.trim_matches('"') == section || *sec == section)
            && let Some((k, v)) = t.split_once('=')
            && k.trim() == name
        {
            return Some(v.trim().to_string());
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cone_patterns_and_dirs_roundtrip_nested() {
        let pats = cone_patterns(&["c/sub1"]);
        assert_eq!(pats, vec!["/*", "!/*/", "/c/", "!/c/*/", "/c/sub1/"]);
        let parsed = cone_dirs_from_patterns(&pats.join("\n"));
        assert_eq!(parsed, vec!["c/sub1"]);

        // Explicit parent covers descendant without emitting !/c/*/.
        let pats2 = cone_patterns(&["c", "c/sub1"]);
        assert_eq!(pats2, vec!["/*", "!/*/", "/c/"]);
        assert_eq!(cone_dirs_from_patterns(&pats2.join("\n")), vec!["c"]);
    }
}
