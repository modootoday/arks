//! `apply`: apply a unified diff (git diff / format-patch output) to the work
//! tree, the index (`--cached`) or both (`--index`); `--stat`, `--numstat`
//! and `--check` inspect without applying; `-R` reverses. All files are
//! checked before anything is written.
//!
//! Primary: <https://git-scm.com/docs/git-apply>.
//!
//! `-p<n>`, `--directory`, `--include` / `--exclude`, `--no-add`,
//! `--summary`, `--whitespace`, `--reject` (`<path>.rej`), `--3way` (merge
//! with the pre-image blob, conflicts as index stages) and
//! `--build-fake-ancestor` follow git-apply(1).
//!
//! Partial: binary patches are refused; `-C<n>`, `--ignore-space-change`,
//! `--ignore-whitespace`, `--inaccurate-eof`
//! and `--allow-overlap` are accepted but hunks still need exact context.

use super::apply_counts::{Checked, Reading, checked};
use super::apply_whitespace::{Action, Whitespace};
use super::attr::Attributes;
use super::plumbing::quote_as_set;
use super::whitespace::WhitespaceRules;
use crate::cmd::switch_tree::verify_no_symlink_ancestors;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, read_index, work_tree, write_index};
use arks_index::sort_entries;
use arks_object::{FilePatch, HunkLine, NameRules, ObjectKind, RawObject};
use arks_object::{parse_unified_diff_as, rejected_text};
use arks_store::ObjectStore;
use std::fs;
use std::path::Path;

mod patched;
use patched::{Patched, Start};

#[derive(Default)]
struct Opts {
    stat: bool,
    numstat: bool,
    summary: bool,
    check: bool,
    reverse: bool,
    index: bool,
    cached: bool,
    recount: bool,
    unidiff_zero: bool,
    apply: bool,
    no_add: bool,
    intent_to_add: bool,
    three_way: bool,
    nul: bool,
    reject: bool,
    verbose: bool,
    quiet: bool,
    allow_empty: bool,
    strip: usize,
    directory: Option<String>,
    /// `--include` / `--exclude` rules in order: (glob, include).
    rules: Vec<(String, bool)>,
    whitespace: Action,
    ignores_blanks: bool,
    fake_ancestor: Option<String>,
    files: Vec<String>,
}

/// A file with rejected hunks: path, hunk numbers, hunk count, the hunks.
type Reject = (String, Vec<usize>, usize, Vec<arks_object::Hunk>);
/// A `--3way` conflict: path, base, ours, theirs.
type ThreeWay = (String, Option<Vec<u8>>, Vec<u8>, Vec<u8>);

/// `whitespace` is the action that the configuration asks for.
fn parse_opts(args: &[String], whitespace: Action) -> CliResult<Opts> {
    // Every option of `git apply -h`. Cite: https://git-scm.com/docs/git-apply
    use crate::cmd::opt_parse::{Item, Mode, parse};
    let p = parse(
        "apply",
        args,
        crate::cmd::porcelain_opts::APPLY,
        Mode::default(),
    )?;
    let mut o = Opts {
        stat: p.on("stat"),
        numstat: p.on("numstat"),
        summary: p.on("summary"),
        check: p.on("check"),
        reverse: p.on("reverse"),
        index: p.on("index"),
        cached: p.on("cached"),
        recount: p.on("recount"),
        unidiff_zero: p.on("unidiff-zero"),
        apply: p.on("apply"),
        no_add: p.on("no-add"),
        intent_to_add: p.on("intent-to-add"),
        three_way: p.on("3way"),
        nul: p.on("-z"),
        reject: p.on("reject"),
        verbose: p.on("verbose"),
        quiet: p.on("quiet"),
        allow_empty: p.on("allow-empty"),
        strip: 1,
        directory: p.value("directory"),
        rules: Vec::new(),
        whitespace,
        ignores_blanks: p.on("ignore-whitespace") || p.on("ignore-space-change"),
        fake_ancestor: p.value("build-fake-ancestor"),
        files: p.args(),
    };
    o.files.extend(p.after_dashdash());
    if let Some(n) = p.value("-p") {
        o.strip = n.parse().map_err(|_| {
            CliError::Exit(129, "error: switch `p' expects a numerical value".into())
        })?;
    }
    if let Some(c) = p.value("-C") {
        c.parse::<usize>().map_err(|_| {
            CliError::Exit(129, "error: switch `C' expects a numerical value".into())
        })?;
    }
    for it in &p.items {
        if let Item::Opt {
            key: k @ ("include" | "exclude"),
            val: Some(v),
            ..
        } = it
        {
            o.rules.push((v.clone(), *k == "include"));
        }
    }
    if let Some(w) = p.value("whitespace") {
        o.whitespace = Action::from_word(&w).map_err(|e| CliError::Exit(129, e))?;
    }
    if o.three_way {
        if o.reject {
            return Err(CliError::fatal(
                "options '--reject' and '--3way' cannot be used together",
            ));
        }
        if o.cached {
            o.cached = true;
        } else {
            o.index = true;
        }
    }
    // `--no-apply` turns applying off even with --index / --cached.
    if p.flag("apply") == Some(false) {
        o.check = true;
    }
    Ok(o)
}

/// Whether `path` passes the `--include` / `--exclude` rules (first match wins;
/// with only include rules, unmatched paths are left out).
pub(crate) fn path_selected(path: &str, rules: &[(String, bool)]) -> bool {
    for (glob, include) in rules {
        let is_plain = !glob.contains('\\');
        if is_plain && crate::cmd::log_format::path_in_specs(path, std::slice::from_ref(glob))
            || glob_match(glob, path)
        {
            return *include;
        }
    }
    !rules.iter().any(|(_, inc)| *inc)
}

/// fnmatch(3) without FNM_PATHNAME: `*` and `?` also match `/`.
fn glob_match(pat: &str, s: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = s.chars().collect();
    fn rec(p: &[char], t: &[char]) -> bool {
        match p.first() {
            None => t.is_empty(),
            Some('*') => (0..=t.len()).any(|i| rec(&p[1..], &t[i..])),
            // A backslash takes the next character as it is.
            Some('\\') if p.len() > 1 => t.first() == Some(&p[1]) && rec(&p[2..], &t[1..]),
            Some('?') => !t.is_empty() && rec(&p[1..], &t[1..]),
            Some(c) => t.first() == Some(c) && rec(&p[1..], &t[1..]),
        }
    }
    rec(&p, &t)
}

/// A copy still takes its source away. Before names in quotes were read, a patch with one was
/// refused; so it is not applied until the source stays.
pub(crate) fn refuse_quoted_copy(patches: &[FilePatch]) -> Result<(), String> {
    match patches.iter().find(|p| p.quoted_copy) {
        Some(p) => Err(format!(
            "{}: a copy of a file with a name in quotes is not applied yet",
            p.display_path()
        )),
        None => Ok(()),
    }
}

/// The patches in the files and on standard input, in the order of the arguments. Each is read
/// for itself: a patch may end without a line end, or with a header that has no hunk. The numbers
/// are the places where the parts of the next file begin.
fn read_patches(o: &Opts) -> CliResult<(Vec<FilePatch>, Vec<usize>)> {
    let is_shown = o.stat || o.numstat || o.summary;
    let checked = |patch: &[u8], name: &str| {
        let reading = Reading {
            name,
            recount: o.recount,
            is_applied: !is_shown || o.check || o.apply,
        };
        checked(patch, reading).map_err(|e| CliError::Exit(128, e))
    };
    let names = NameRules {
        strip: o.strip,
        directory: o.directory.as_deref(),
    };
    let input = ["-".to_owned()];
    let files = if o.files.is_empty() {
        &input[..]
    } else {
        &o.files
    };
    let (mut patches, mut ends) = (Vec::new(), Vec::new());
    for f in files {
        let (patch, name) = if f == "-" {
            let mut patch = Vec::new();
            std::io::Read::read_to_end(&mut std::io::stdin(), &mut patch)?;
            (patch, "<stdin>")
        } else {
            let patch =
                fs::read(f).map_err(|e| CliError::fatal(format!("can't open patch '{f}': {e}")))?;
            (patch, f.as_str())
        };
        let Checked { text, headers } = checked(&patch, name)?;
        // Text without a patch is no error of its own.
        let is_empty = text.iter().all(u8::is_ascii_whitespace);
        let mut read = match parse_unified_diff_as(&text, &names) {
            _ if is_empty => Vec::new(),
            Ok(read) => read,
            Err(e) => return Err(CliError::fatal(e.to_string())),
        };
        for patch in &mut read {
            patch.unidiff_zero = o.unidiff_zero;
        }
        if o.recount {
            // The headers as they stood there, for a `.rej` file.
            let hunks = read.iter_mut().flat_map(|patch| &mut patch.hunks);
            for (hunk, header) in hunks.zip(headers) {
                let end = hunk.text.iter().position(|b| *b == b'\n');
                hunk.text.splice(..end.map_or(0, |end| end + 1), header);
            }
        }
        if read.is_empty() && !o.allow_empty {
            let error = "error: No valid patches in input (allow with \"--allow-empty\")";
            return Err(CliError::Exit(128, error.into()));
        }
        if o.reverse {
            // A file may be changed twice.
            read = read.iter().rev().map(FilePatch::reversed).collect();
        }
        read.retain(|p| path_selected(p.display_path(), &o.rules));
        patches.extend(read);
        ends.push(patches.len());
    }
    Ok((patches, ends))
}

/// The rules for the file of each patch. Attributes count only in a repository.
fn whitespace_rules(
    patches: &[FilePatch],
    core_rules: WhitespaceRules,
) -> CliResult<Vec<WhitespaceRules>> {
    let repo = open_repo().ok();
    let work = repo.as_ref().and_then(|repo| work_tree(repo).ok());
    let rules_of = |p: &FilePatch| {
        let (Some(repo), Some(work)) = (&repo, &work) else {
            return Ok(core_rules);
        };
        let path = p.display_path();
        let attributes = Attributes::load(work, repo.common_dir(), path).for_path(path);
        core_rules.with_attribute(attributes.get("whitespace"))
    };
    patches.iter().map(rules_of).collect()
}

/// The answers of `--numstat`, `--stat` and `--summary`.
fn describe(o: &Opts, patches: &[FilePatch], quoted: impl Fn(&str) -> String) {
    let eol = if o.nul { '\0' } else { '\n' };
    if o.numstat {
        for p in patches {
            let (i, d) = p.line_counts();
            let name = if o.nul {
                p.display_path().to_string()
            } else {
                quoted(p.display_path())
            };
            if p.binary {
                print!("-\t-\t{name}{eol}");
            } else {
                print!("{i}\t{d}\t{name}{eol}");
            }
        }
    }
    if o.stat {
        print_stat(patches, quoted);
    }
    if o.summary {
        for p in patches {
            match (&p.old_path, &p.new_path) {
                (None, Some(n)) => {
                    println!(" create mode {:o} {n}", p.new_mode.unwrap_or(0o100644))
                }
                (Some(old), None) => {
                    println!(" delete mode {:o} {old}", p.new_mode.unwrap_or(0o100644))
                }
                (Some(a), Some(b)) if a != b => println!(" rename {a} => {b} (100%)"),
                _ => {}
            }
        }
    }
}

/// `-N` without `--index`: new files become intent-to-add entries.
fn add_intents(
    patches: &[FilePatch],
    index: &mut arks_index::Index,
    repo: &arks_repo::Repository,
    work: Option<&Path>,
) -> CliResult<()> {
    for p in patches.iter().filter(|p| p.old_path.is_none()) {
        let Some(np) = &p.new_path else { continue };
        if index.entries.iter().any(|e| &e.path == np) {
            continue;
        }
        let meta = fs::metadata(work.as_ref().expect("work tree").join(np))?;
        let mut e = crate::cmd::working_tree::stat_entry(
            np,
            RawObject::new(ObjectKind::Blob, Vec::new()).oid(repo.object_format())?,
            &meta,
        );
        e.size = 0;
        e.flags |= arks_index::CE_EXTENDED;
        e.flags_extended = Some(crate::cmd::core::INTENT_TO_ADD);
        index.entries.push(e);
    }
    Ok(())
}

const NO_BLOB: &str = "error: repository lacks the necessary blob to perform 3-way merge.";

/// The contents that the `index` line of a patch names for the file before it.
fn pre_image(repo: &arks_repo::Repository, p: &FilePatch) -> Option<Vec<u8>> {
    let (old, _) = p.index_oids.as_ref()?;
    let oid = crate::cmd::shared::resolve_rev(repo, old).ok()?;
    let object = repo.get_object(&oid).ok()?;
    (object.kind == ObjectKind::Blob).then_some(object.payload)
}

/// Where a file stands that would lose its place to one that is renamed to `path`: in `index` or
/// in the work tree, as far as the command writes there. Where the file system ignores case, the
/// file itself stands at a new name that differs in case only: git refuses that (measured, git
/// 2.43.0 and 2.56.1).
fn taken(
    path: &str,
    patched: &Patched,
    index: Option<&arks_index::Index>,
    work: Option<&Path>,
) -> Option<&'static str> {
    let is_free = patched.is_free(path);
    if is_free == Some(true) {
        return None;
    }
    let is_entry = |index: &arks_index::Index| index.entries.iter().any(|e| e.path == path);
    let is_file = |work: &Path| {
        let found = work.join(path).symlink_metadata();
        found.is_ok_and(|found| !found.is_dir())
    };
    if index.is_some_and(|index| is_free.is_some() || is_entry(index)) {
        return Some("index");
    }
    (is_free.is_some() || work.is_some_and(is_file)).then_some("working directory")
}

/// Make the directories for the file `path`, and take away an empty one that is in its place. On
/// Windows such a directory stays and the file is refused, as with Git for Windows.
fn make_room(work: &Path, path: &str, mode: u32) -> CliResult<()> {
    let refused = |why: &str| {
        let error = format!("error: unable to write file '{path}' mode {mode:o}: {why}");
        Err(CliError::Exit(128, error))
    };
    let place = work.join(path);
    let parent = place.parent().unwrap_or(work);
    if let Err(error) = fs::create_dir_all(parent) {
        let mut above = parent.ancestors().take_while(|dir| *dir != work);
        if above.any(Path::is_file) {
            return refused("Not a directory");
        }
        return Err(error.into());
    }
    let is_directory = place.symlink_metadata().is_ok_and(|found| found.is_dir());
    if is_directory && cfg!(windows) {
        return refused("Is a directory");
    }
    if is_directory
        && (verify_no_symlink_ancestors(work, path).is_err() || fs::remove_dir(&place).is_err())
    {
        return refused("Directory not empty");
    }
    Ok(())
}

/// Refuse to put one of the files `made` in the place of the directory that the command was started
/// in, or of one above it.
fn refuse_start_directory<'a>(
    work: &Path,
    made: impl Iterator<Item = (&'a String, u32)>,
) -> CliResult<()> {
    for (path, mode) in made {
        let place = work.join(path);
        let is_directory = place.symlink_metadata().is_ok_and(|found| found.is_dir());
        if is_directory && crate::cmd::start_directory::is_in(&place) {
            let what = format!("error: unable to write file '{path}' mode {mode:o}");
            return Err(CliError::Exit(128, format!("{what}: Is a directory")));
        }
    }
    Ok(())
}

/// A file that `--index` finds in the index and not in the work tree is checked out before the
/// patch is looked at. It stays there with `--check` and after a refusal too (measured with git
/// 2.43.0 and 2.56.1).
fn restore_missing(
    repo: &arks_repo::Repository,
    work: Option<&Path>,
    path: &str,
    entry: Option<(arks_oid::Oid, u32)>,
) -> CliResult<()> {
    let (Some(work), Some((oid, mode))) = (work, entry) else {
        return Ok(());
    };
    let is_missing = fs::symlink_metadata(work.join(path))
        .is_err_and(|e| e.kind() == std::io::ErrorKind::NotFound);
    if mode == 0o160000 || !is_missing {
        return Ok(());
    }
    let file = crate::cmd::switch_tree::TreeFile { oid, mode };
    crate::cmd::replay_undo::write_file(repo, work, path, &file)
}

/// `--reject`: say which hunks applied, and write the others to `<path>.rej`.
fn write_rejects(
    rejects: &[Reject],
    work: Option<&Path>,
    quoted: impl Fn(&str) -> String,
) -> CliResult<()> {
    for (path, bad, total, hunks) in rejects {
        eprintln!(
            "Applying patch {} with {} reject{}...",
            quoted(path),
            bad.len(),
            if bad.len() == 1 { "" } else { "s" }
        );
        for k in 1..=*total {
            if bad.contains(&k) {
                eprintln!("Rejected hunk #{k}.");
            } else {
                eprintln!("Hunk #{k} applied cleanly.");
            }
        }
        if let Some(w) = work {
            let rej = rejected_text(path, hunks);
            fs::write(w.join(format!("{path}.rej")), rej)?;
        }
    }
    Ok(())
}

pub fn cmd_apply(args: &[String]) -> CliResult<()> {
    let config = arks_config::ConfigSet::load_discovered(&std::env::current_dir()?);
    let core_rules = WhitespaceRules::from_config(&config)?;
    let o = parse_opts(args, Action::from_config(&config)?)?;
    let (mut patches, ends) = read_patches(&o)?;
    let common = open_repo().ok().map(|repo| repo.common_dir().to_owned());
    let quote_high = arks_config::ConfigSet::load(common.as_deref()).get_bool("core.quotePath");
    let quote_high = quote_high.unwrap_or(true);
    let quoted = |name: &str| quote_as_set(name, quote_high);
    let rules = whitespace_rules(&patches, core_rules)?;
    let mut whitespace = Whitespace::new(o.whitespace, o.ignores_blanks);
    let rules = patches.iter().zip(rules);
    let rules: Vec<_> = rules
        .map(|(p, rules)| whitespace.check_lines(p, rules, o.reverse))
        .collect();
    if o.no_add {
        // `--no-add`: apply only the deletions.
        for p in &mut patches {
            for h in &mut p.hunks {
                h.lines.retain(|l| !matches!(l, HunkLine::Add(_)));
            }
        }
    }
    describe(&o, &patches, quoted);
    if let Some(path) = &o.fake_ancestor {
        return build_fake_ancestor(&patches, path);
    }
    // With `--check` git looks at the files first.
    if !o.check
        && let Some(refusal) = whitespace.refusal(o.quiet)
    {
        return Err(refusal);
    }
    // `--stat`/`--numstat`/`--summary` alone only describe the patch.
    if (o.stat || o.numstat || o.summary) && !o.check && !o.apply {
        if !o.quiet {
            whitespace.warn(false);
        }
        return Ok(());
    }
    refuse_quoted_copy(&patches).map_err(CliError::Msg)?;
    let inspect_only = (o.stat || o.numstat || o.summary || o.check) && !o.apply;
    let repo = open_repo()?;
    let use_work = !o.cached;
    let use_index = o.cached || o.index;
    let work = work_tree(&repo).ok();
    if use_work && work.is_none() {
        return Err(CliError::fatal(
            "apply without --cached requires a work tree",
        ));
    }
    let _lock = match !inspect_only && (use_index || o.three_way || o.intent_to_add) {
        true => Some(crate::index_lock::hold(&repo)?),
        false => None,
    };
    let mut index = read_index(&repo)?;
    let idx_blob = |index: &arks_index::Index, path: &str| {
        index
            .entries
            .iter()
            .find(|e| e.path == path && e.stage() == 0)
            .map(|e| (e.oid, e.mode))
    };
    let mut errors = Vec::new();
    let mut patched = Patched::default();
    // `--reject`: (path, rejected hunk numbers, hunk count, rejected hunks).
    let mut rejects: Vec<Reject> = Vec::new();
    // `--3way` conflicts: (path, base, ours, theirs) blobs for stages 1/2/3.
    let mut conflicts: Vec<ThreeWay> = Vec::new();
    let mut three_way_msgs: Vec<String> = Vec::new();
    for (at, (p, rules)) in patches.iter().zip(&rules).enumerate() {
        if at == 0 || ends.contains(&at) {
            let end = ends.iter().find(|end| **end > at);
            patched.next_patch(&patches[at..*end.unwrap_or(&patches.len())]);
        }
        if o.verbose && !o.quiet {
            eprintln!("Checking patch {}...", quoted(p.display_path()));
        }
        let path = p.display_path().to_string();
        if p.binary {
            errors.push(format!(
                "error: cannot apply binary patch to '{path}' without full index line\nerror: {path}: patch does not apply"
            ));
            continue;
        }
        let renames = matches!((&p.old_path, &p.new_path), (Some(old), Some(new)) if old != new);
        let read_current = |path: &str| -> CliResult<Option<Vec<u8>>> {
            match patched.start(path, renames) {
                Start::Made(bytes) => return Ok(Some(bytes)),
                Start::Gone => return Ok(None),
                Start::Untouched => {}
            }
            if use_work {
                let abs = work.as_ref().expect("work tree").join(path);
                return Ok(fs::read(&abs).ok());
            }
            match idx_blob(&index, path) {
                Some((oid, _)) => Ok(Some(repo.get_object(&oid)?.payload)),
                None => Ok(None),
            }
        };
        let current = match &p.old_path {
            Some(op) => {
                if o.index && use_work && patched.start(op, renames) == Start::Untouched {
                    restore_missing(&repo, work.as_deref(), op, idx_blob(&index, op))?;
                }
                let cur = read_current(op)?;
                if cur.is_none() {
                    let what = if use_work {
                        "No such file or directory"
                    } else {
                        "does not exist in index"
                    };
                    errors.push(format!("error: {op}: {what}"));
                    continue;
                }
                if o.index && use_work && patched.start(op, renames) == Start::Untouched {
                    let in_index = idx_blob(&index, op).map(|(oid, _)| oid);
                    let on_disk = cur
                        .as_ref()
                        .map(|b| {
                            RawObject::new(ObjectKind::Blob, b.clone()).oid(repo.object_format())
                        })
                        .transpose()?;
                    if in_index.is_none() || in_index != on_disk {
                        errors.push(format!("error: {op}: does not match index"));
                        continue;
                    }
                }
                cur.unwrap_or_default()
            }
            None => {
                if read_current(&path)?.is_some() {
                    let where_ = if use_work {
                        "already exists in working directory"
                    } else {
                        "already exists in index"
                    };
                    errors.push(format!("error: {path}: {where_}"));
                    continue;
                }
                Vec::new()
            }
        };
        if let Some(new) = p.new_path.as_ref().filter(|_| renames)
            && let Some(place) = taken(
                new,
                &patched,
                use_index.then_some(&index),
                work.as_deref().filter(|_| use_work),
            )
        {
            if !o.three_way {
                errors.push(format!("error: {new}: already exists in {place}"));
                continue;
            }
            // Where the contents can be merged, git writes over the file.
            if p.hunks.is_empty() || pre_image(&repo, p).is_none() {
                let old = p.old_path.as_deref().unwrap_or_default();
                if !p.hunks.is_empty() {
                    errors.push(NO_BLOB.to_owned());
                }
                errors.push(format!("error: {old}: patch does not apply"));
                continue;
            }
        }
        let applied = whitespace.apply(&current, p, rules);
        match applied.rejected.first().map(|bad| p.hunks[*bad].old_start) {
            None => {
                let new = whitespace.check_end(&current, p, applied, rules);
                let mode = p
                    .new_mode
                    .or_else(|| {
                        p.old_path
                            .as_deref()
                            .and_then(|op| idx_blob(&index, op))
                            .map(|(_, m)| m)
                    })
                    .unwrap_or(0o100644);
                if let Some(op) = p.old_path.as_ref().filter(|_| renames) {
                    patched.remove(op);
                }
                match &p.new_path {
                    Some(np) => patched.make(np, new, mode),
                    None => {
                        let op = p.old_path.clone().unwrap_or_default();
                        if !new.is_empty() {
                            errors.push(format!(
                                "error: removal patch leaves file contents\nerror: {op}: patch does not apply"
                            ));
                            continue;
                        }
                        patched.remove(&op);
                    }
                }
            }
            Some(line) => {
                let op = p.old_path.as_deref().unwrap_or(&path).to_string();
                if o.reject && p.new_path.is_none() {
                    errors.push(format!(
                        "error: patch failed: {op}:{line}\nerror: removal patch leaves file contents\nerror: {op}: patch does not apply"
                    ));
                    continue;
                }
                if o.reject {
                    // Apply what applies; keep the rest for `<path>.rej`.
                    let (content, bad) = (applied.content, applied.rejected);
                    let bad_hunks = bad.iter().map(|k| p.hunks[*k].clone()).collect();
                    let bad = bad.iter().map(|k| k + 1).collect();
                    eprintln!("error: patch failed: {op}:{line}");
                    let np = p.new_path.clone().unwrap_or(op.clone());
                    let old_mode = idx_blob(&index, &op).map(|(_, m)| m);
                    let mode = p.new_mode.or(old_mode).unwrap_or(0o100644);
                    patched.make(&np, content, mode);
                    rejects.push((np, bad, p.hunks.len(), bad_hunks));
                    continue;
                }
                if o.three_way {
                    // Fall back to a three-way merge with the pre-image blob.
                    let base = pre_image(&repo, p);
                    let theirs = base.as_ref().map(|b| whitespace.apply(b, p, rules));
                    let theirs = theirs.filter(|made| made.rejected.is_empty());
                    let theirs = theirs.map(|made| made.content);
                    if let (Some(base), Some(theirs)) = (base, theirs) {
                        three_way_msgs.push(format!(
                            "error: patch failed: {op}:{line}\nFalling back to three-way merge..."
                        ));
                        let labels = crate::cmd::merge_engine::MergeLabels {
                            ours: "ours".into(),
                            base: "base".into(),
                            theirs: "theirs".into(),
                            diff3: false,
                            favor: crate::cmd::merge_engine::Favor::None,
                            renames: Default::default(),
                            ..Default::default()
                        };
                        let np = p.new_path.clone().unwrap_or(op.clone());
                        let result = crate::cmd::merge_driver::merge_content(
                            &repo,
                            &np,
                            Some(&base),
                            &current,
                            &theirs,
                            &labels,
                        )?;
                        crate::cmd::merge_driver::warn_binary(&np, &result, &labels);
                        let (merged, conflicted) = (result.bytes, result.conflict);
                        let mode = idx_blob(&index, &op).map(|(_, m)| m).unwrap_or(0o100644);
                        patched.make(&np, merged, mode);
                        if conflicted {
                            three_way_msgs.push(format!("Applied patch to '{np}' with conflicts."));
                            conflicts.push((np, Some(base), current.clone(), theirs));
                        } else {
                            three_way_msgs.push(format!("Applied patch to '{np}' cleanly."));
                        }
                        continue;
                    }
                    errors.push(format!(
                        "error: patch failed: {op}:{line}\n{NO_BLOB}\nerror: {op}: patch does not apply"
                    ));
                    continue;
                }
                errors.push(format!(
                    "error: patch failed: {op}:{line}\nerror: {op}: patch does not apply"
                ));
            }
        }
    }
    if !errors.is_empty() {
        return Err(CliError::Exit(1, errors.join("\n")));
    }
    if let Some(refusal) = whitespace.refusal(o.quiet) {
        return Err(refusal);
    }
    for m in &three_way_msgs {
        eprintln!("{m}");
    }
    if !o.quiet {
        whitespace.warn(!inspect_only && !o.no_add);
    }
    if inspect_only {
        return Ok(());
    }
    let mut repo = repo;
    let results = patched.results();
    if let Some(work) = work.as_deref().filter(|_| use_work) {
        let made = results.iter();
        let made = made.filter_map(|(path, file)| Some((path, file.as_ref()?.1)));
        refuse_start_directory(work, made)?;
    }
    for (path, content) in &results {
        if use_work {
            let abs = work.as_ref().expect("work tree").join(path);
            match content {
                Some((bytes, mode)) => {
                    make_room(work.as_ref().expect("work tree"), path, *mode)?;
                    fs::write(&abs, bytes)?;
                    #[cfg(unix)]
                    {
                        use std::os::unix::fs::PermissionsExt;
                        let perm = if *mode == 0o100755 { 0o755 } else { 0o644 };
                        let _ = fs::set_permissions(&abs, fs::Permissions::from_mode(perm));
                    }
                }
                None => {
                    let _ = fs::remove_file(&abs);
                    let work = work.as_ref().expect("work tree");
                    if verify_no_symlink_ancestors(work, path).is_ok() {
                        crate::cmd::start_directory::remove_empty_parents(work, &abs);
                    }
                }
            }
        }
        if use_index {
            index.entries.retain(|e| &e.path != path);
            if let Some((bytes, mode)) = content {
                let format = repo.object_format();
                let oid = repo
                    .store_mut()
                    .put(format, &RawObject::new(ObjectKind::Blob, bytes.clone()))?;
                let mut entry = match (use_work, &work) {
                    (true, Some(w)) => {
                        let meta = fs::metadata(w.join(path))?;
                        crate::cmd::working_tree::stat_entry(path, oid, &meta)
                    }
                    _ => arks_index::IndexEntry {
                        ctime_sec: 0,
                        ctime_nsec: 0,
                        mtime_sec: 0,
                        mtime_nsec: 0,
                        dev: 0,
                        ino: 0,
                        mode: *mode,
                        uid: 0,
                        gid: 0,
                        size: 0,
                        oid,
                        flags: (path.len().min(0x0fff)) as u16,
                        flags_extended: None,
                        path: path.clone(),
                    },
                };
                entry.mode = *mode;
                index.entries.push(entry);
            }
        }
    }
    // `--3way` conflicts: stages 1/2/3 in the index, markers in the file.
    for (path, base, ours, theirs) in &conflicts {
        index.entries.retain(|e| &e.path != path);
        let mode = 0o100644;
        for (stage, blob) in [(1u16, base.as_ref()), (2, Some(ours)), (3, Some(theirs))] {
            let Some(bytes) = blob else { continue };
            let format = repo.object_format();
            let oid = repo
                .store_mut()
                .put(format, &RawObject::new(ObjectKind::Blob, bytes.clone()))?;
            index.entries.push(arks_index::IndexEntry {
                ctime_sec: 0,
                ctime_nsec: 0,
                mtime_sec: 0,
                mtime_nsec: 0,
                dev: 0,
                ino: 0,
                mode,
                uid: 0,
                gid: 0,
                size: 0,
                oid,
                flags: (path.len().min(0x0fff)) as u16 | (stage << 12),
                flags_extended: None,
                path: path.clone(),
            });
        }
        eprintln!("U {path}");
    }
    if o.intent_to_add && !use_index && use_work {
        add_intents(&patches, &mut index, &repo, work.as_deref())?;
    }
    // With a rejected hunk git leaves the index as it was.
    let writes_index = use_index || !conflicts.is_empty() || o.intent_to_add;
    if writes_index && rejects.is_empty() {
        sort_entries(&mut index.entries);
        write_index(&repo, &index)?;
    }
    if o.verbose && !o.quiet && rejects.is_empty() {
        for p in &patches {
            eprintln!("Applied patch {} cleanly.", quoted(p.display_path()));
        }
    }
    if !rejects.is_empty() {
        write_rejects(&rejects, work.as_deref(), quoted)?;
        return Err(CliError::silent(1));
    }
    if !conflicts.is_empty() {
        return Err(CliError::silent(1));
    }
    Ok(())
}

/// `--build-fake-ancestor=<file>`: an index of the patch's pre-image blobs.
fn build_fake_ancestor(patches: &[FilePatch], out: &str) -> CliResult<()> {
    let repo = open_repo()?;
    let mut entries = Vec::new();
    for p in patches {
        let path = p
            .old_path
            .clone()
            .unwrap_or_else(|| p.display_path().to_string());
        let oid = p
            .index_oids
            .as_ref()
            .and_then(|(a, _)| crate::cmd::shared::resolve_rev(&repo, a).ok())
            .ok_or_else(|| {
                CliError::fatal(format!("sha1 information is lacking or useless ({path})."))
            })?;
        entries.push(arks_index::IndexEntry {
            ctime_sec: 0,
            ctime_nsec: 0,
            mtime_sec: 0,
            mtime_nsec: 0,
            dev: 0,
            ino: 0,
            mode: 0o100644,
            uid: 0,
            gid: 0,
            size: 0,
            oid,
            flags: (path.len().min(0x0fff)) as u16,
            flags_extended: None,
            path,
        });
    }
    sort_entries(&mut entries);
    let index = arks_index::Index {
        version: 2,
        entries,
        extensions: Vec::new(),
    };
    index
        .write_path(std::path::Path::new(out), repo.oid_kind())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    Ok(())
}

/// `apply --stat` (git apply.c `show_stats`): names padded to the longest
/// (max 50, longer ones shortened with `...`), a 5-wide change count and a
/// `+`/`-` bar scaled to fit 70 columns, then the diffstat summary line.
fn print_stat(patches: &[FilePatch], quoted: impl Fn(&str) -> String) {
    let names = patches.iter().map(|p| quoted(p.display_path()));
    let names: Vec<String> = names.collect();
    let max_len = names.iter().map(|n| n.chars().count()).max().unwrap_or(0);
    let max_change = patches
        .iter()
        .map(|p| {
            let (i, d) = p.line_counts();
            i + d
        })
        .max()
        .unwrap_or(0);
    let (mut adds, mut dels) = (0, 0);
    for (p, name) in patches.iter().zip(&names) {
        let width = max_len.min(50);
        let len = name.chars().count();
        let shown = if len > width {
            let cut = len + 3 - width;
            let tail: String = name.chars().skip(cut).collect();
            let tail = match tail.find('/') {
                Some(i) => tail[i..].to_string(),
                None => tail,
            };
            format!("...{tail}")
        } else {
            name.clone()
        };
        if p.binary {
            println!(" {shown:<width$} |  Bin");
            continue;
        }
        let (add, del) = p.line_counts();
        adds += add;
        dels += del;
        let scale = if width + max_change > 70 {
            70 - width
        } else {
            max_change
        };
        let half = max_change / 2;
        let (a, d) = match (
            ((add + del) * scale + half).checked_div(max_change),
            (add * scale + half).checked_div(max_change),
        ) {
            (Some(total), Some(a)) => (a, total - a),
            _ => (add, del),
        };
        println!(
            " {shown:<width$} |{:5} {}{}",
            add + del,
            "+".repeat(a),
            "-".repeat(d)
        );
    }
    let files = patches.len();
    let mut line = format!(" {files} file{} changed", if files == 1 { "" } else { "s" });
    if adds > 0 || dels == 0 {
        line.push_str(&format!(
            ", {adds} insertion{}(+)",
            if adds == 1 { "" } else { "s" }
        ));
    }
    if dels > 0 || adds == 0 {
        line.push_str(&format!(
            ", {dels} deletion{}(-)",
            if dels == 1 { "" } else { "s" }
        ));
    }
    println!("{line}");
}
