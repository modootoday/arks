//! `git notes`: every subcommand and option of `git notes -h`.
//!
//! Notes live in a commit history under the notes ref (`refs/notes/commits`
//! unless `--ref`, `GIT_NOTES_REF` or `core.notesRef` name another): each
//! change writes a tree mapping object ids to note blobs (fan-out trees are
//! read, flat trees are written, other entries stay) and a commit `Notes added by 'git notes
//! <subcommand>'` on top of the previous one, as git does.
//! Cite: <https://git-scm.com/docs/git-notes> (behaviour, not code).

use crate::cmd::opt_parse::{Item, Mode, Parsed, parse};
use crate::cmd::porcelain_opts as t;
use crate::cmd::shared::{commit_signature, committer_signature, resolve_rev};
use crate::cmd::trailers::stripspace_bytes;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_object::{Commit, ObjectKind, RawObject};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::BTreeMap;

mod tree;
use tree::{concatenated, load, not_moved, read_tree, write_tree};

const USAGE: &str = "usage: git notes [--ref <notes-ref>] [list [<object>]]
   or: git notes [--ref <notes-ref>] add [-f] [--allow-empty] [--[no-]separator|--separator=<paragraph-break>] [--[no-]stripspace] [-m <msg> | -F <file> | (-c | -C) <object>] [<object>]
   or: git notes [--ref <notes-ref>] copy [-f] <from-object> <to-object>
   or: git notes [--ref <notes-ref>] append [--allow-empty] [--[no-]separator|--separator=<paragraph-break>] [--[no-]stripspace] [-m <msg> | -F <file> | (-c | -C) <object>] [<object>]
   or: git notes [--ref <notes-ref>] edit [--allow-empty] [<object>]
   or: git notes [--ref <notes-ref>] show [<object>]
   or: git notes [--ref <notes-ref>] merge [-v | -q] [-s <strategy>] <notes-ref>
   or: git notes merge --commit [-v | -q]
   or: git notes merge --abort [-v | -q]
   or: git notes [--ref <notes-ref>] remove [<object>...]
   or: git notes [--ref <notes-ref>] prune [-n] [-v]
   or: git notes [--ref <notes-ref>] get-ref";

pub(crate) fn full_ref(name: &str) -> String {
    if name.starts_with("refs/notes/") {
        name.to_string()
    } else if let Some(rest) = name.strip_prefix("notes/") {
        format!("refs/notes/{rest}")
    } else if name.starts_with("refs/") {
        name.to_string()
    } else {
        format!("refs/notes/{name}")
    }
}

pub fn cmd_notes(args: &[String]) -> CliResult<()> {
    let top = parse(
        "notes",
        args,
        t::NOTES,
        Mode {
            stop_at_non_option: true,
            ..Mode::default()
        },
    )?;
    let repo = open_repo()?;
    let notes_ref = match top.value("ref") {
        Some(r) => full_ref(&r),
        None => default_ref(&repo),
    };
    drop(repo);
    let mut rest = top.args();
    rest.extend(top.after_dashdash().into_iter().collect::<Vec<_>>());
    let Some(sub) = rest.first().cloned() else {
        return list(&notes_ref, &[]);
    };
    let sub_args = &rest[1..];
    let p = |defs| parse(&format!("notes {sub}"), sub_args, defs, Mode::default());
    match sub.as_str() {
        "list" => {
            let p = p(&[])?;
            list(&notes_ref, &p.args())
        }
        "add" => add_like(&notes_ref, "add", &p(t::NOTES__ADD)?),
        "append" => add_like(&notes_ref, "append", &p(t::NOTES__APPEND)?),
        "edit" => add_like(&notes_ref, "edit", &p(t::NOTES__EDIT)?),
        "copy" => copy(&notes_ref, &p(t::NOTES__COPY)?),
        "show" => {
            let p = p(&[])?;
            show(&notes_ref, &p.args())
        }
        "remove" => remove(&notes_ref, &p(t::NOTES__REMOVE)?),
        "prune" => prune(&notes_ref, &p(t::NOTES__PRUNE)?),
        "get-ref" => {
            let _ = p(&[])?;
            println!("{notes_ref}");
            Ok(())
        }
        "merge" => merge(&notes_ref, &p(t::NOTES__MERGE)?),
        other => Err(CliError::Exit(
            129,
            format!("error: unknown subcommand: `{other}'\n{USAGE}"),
        )),
    }
}

/// The notes ref used when none is named: `GIT_NOTES_REF`, `core.notesRef`,
/// else `refs/notes/commits`.
pub(crate) fn default_ref(repo: &Repository) -> String {
    std::env::var("GIT_NOTES_REF")
        .ok()
        .filter(|s| !s.is_empty())
        .or_else(|| arks_config::ConfigSet::load(Some(repo.common_dir())).get("core.notesRef"))
        .map(|r| full_ref(&r))
        .unwrap_or_else(|| "refs/notes/commits".to_string())
}

/// Annotated object (hex) -> note blob under `notes_ref` (empty when absent).
pub(crate) fn note_map(
    repo: &Repository,
    notes_ref: &str,
) -> CliResult<std::collections::HashMap<String, Oid>> {
    Ok(load(repo, notes_ref)?.notes.into_iter().collect())
}

fn resolve_object(repo: &Repository, rev: Option<&String>) -> CliResult<Oid> {
    let rev = rev.map(String::as_str).unwrap_or("HEAD");
    resolve_rev(repo, rev)
        .map_err(|_| CliError::fatal(format!("failed to resolve '{rev}' as a valid ref.")))
}

fn list(notes_ref: &str, args: &[String]) -> CliResult<()> {
    let repo = open_repo()?;
    let notes = load(&repo, notes_ref)?.notes;
    if let Some(rev) = args.first() {
        let oid = resolve_object(&repo, Some(rev))?;
        return match notes.get(&oid.to_hex()) {
            Some(n) => {
                println!("{}", n.to_hex());
                Ok(())
            }
            None => Err(CliError::Exit(
                1,
                format!("error: no note found for object {}.", oid.to_hex()),
            )),
        };
    }
    for (k, v) in &notes {
        println!("{} {k}", v.to_hex());
    }
    Ok(())
}

fn show(notes_ref: &str, args: &[String]) -> CliResult<()> {
    let repo = open_repo()?;
    let oid = resolve_object(&repo, args.first())?;
    let notes = load(&repo, notes_ref)?.notes;
    let Some(n) = notes.get(&oid.to_hex()) else {
        return Err(CliError::Exit(
            1,
            format!("error: no note found for object {}.", oid.to_hex()),
        ));
    };
    let text = repo.get_object(n)?.payload;
    use std::io::Write;
    std::io::stdout().write_all(&text)?;
    Ok(())
}

/// The note text from `-m` / `-F` / `-c` / `-C` in argv order.
struct Given {
    parts: Vec<(Vec<u8>, bool)>,
    edit: bool,
}

fn given_message(repo: &Repository, p: &Parsed) -> CliResult<Given> {
    let mut parts = Vec::new();
    let mut edit = false;
    for it in &p.items {
        let Item::Opt {
            key, val: Some(v), ..
        } = it
        else {
            continue;
        };
        match *key {
            "message" => parts.push((v.clone().into_bytes(), false)),
            "file" => {
                let text = if v == "-" {
                    let mut s = Vec::new();
                    std::io::Read::read_to_end(&mut std::io::stdin(), &mut s)?;
                    s
                } else {
                    std::fs::read(v).map_err(|e| {
                        CliError::fatal(format!("could not open or read '{v}': {e}"))
                    })?
                };
                parts.push((text, false));
            }
            "reuse-message" | "reedit-message" => {
                let oid = resolve_rev(repo, v).map_err(|_| {
                    CliError::fatal(format!("failed to resolve '{v}' as a valid ref."))
                })?;
                let obj = repo.get_object(&oid)?;
                if obj.kind != ObjectKind::Blob {
                    return Err(CliError::fatal(format!(
                        "cannot read note data from non-blob object '{v}'."
                    )));
                }
                parts.push((obj.payload, true));
                if *key == "reedit-message" {
                    edit = true;
                }
            }
            _ => {}
        }
    }
    Ok(Given { parts, edit })
}

fn add_like(notes_ref: &str, sub: &str, p: &Parsed) -> CliResult<()> {
    let mut repo = open_repo()?;
    refuse_unfinished_merge(&repo)?;
    let pos = p.args();
    if pos.len() > 1 {
        return Err(CliError::Exit(
            129,
            format!("error: too many arguments\n{USAGE}"),
        ));
    }
    let oid = resolve_object(&repo, pos.first())?;
    let key = oid.to_hex();
    let mut tree = load(&repo, notes_ref)?;
    let existing = tree
        .notes
        .get(&key)
        .map(|n| repo.get_object(n).map(|o| o.payload))
        .transpose()?;
    let given = given_message(&repo, p)?;
    if sub == "edit" && !given.parts.is_empty() {
        eprintln!(
            "The -m/-F/-c/-C options have been deprecated for the 'edit' subcommand.\nPlease use 'git notes add -f -m/-F/-c/-C' instead."
        );
    }
    let force = p.on("force");
    if sub == "add" && existing.is_some() && !force {
        return Err(CliError::Exit(
            1,
            format!(
                "error: Cannot add notes. Found existing notes for object {key}. Use '-f' to overwrite existing notes"
            ),
        ));
    }
    let strip = p.flag("stripspace") != Some(false);
    // Paragraph separator between -m/-F parts and for append.
    let sep: Option<String> = if p.flag("separator") == Some(false) {
        None
    } else {
        match p.last("separator") {
            Some(Some(s)) => Some(if s.ends_with('\n') {
                s
            } else {
                format!("{s}\n")
            }),
            _ => Some("\n".into()),
        }
    };
    // The separator stands between two texts only.
    let join = |mut out: Vec<u8>, part: &[u8]| -> Vec<u8> {
        if let Some(s) = sep.as_ref().filter(|_| !out.is_empty()) {
            out.extend_from_slice(s.as_bytes());
        }
        out.extend_from_slice(part);
        out
    };
    // `-m` and `-F` clean all that is there so far, `-c` and `-C` only with `--stripspace`.
    let asked = p.flag("stripspace") == Some(true);
    let mut message = Vec::new();
    for (text, verbatim) in &given.parts {
        message = join(message, text);
        if strip && (asked || !verbatim) {
            message = stripspace_bytes(&message, None);
        }
    }
    let mut note = if given.parts.is_empty() || given.edit {
        // The editor starts from the existing note (add -f, append, edit).
        let start = if given.parts.is_empty() {
            match sub {
                "append" => Vec::new(),
                _ => existing.clone().unwrap_or_default(),
            }
        } else {
            message
        };
        let edited = run_editor(&repo, &start)?;
        stripspace_bytes(&edited, Some(b"#"))
    } else {
        message
    };
    if sub == "append"
        && let Some(old) = &existing
    {
        note = if note.is_empty() {
            old.clone()
        } else {
            join(old.clone(), &note)
        };
    }
    let allow_empty = p.on("allow-empty");
    if note.is_empty() && !allow_empty {
        if existing.is_some() {
            eprintln!("Removing note for object {key}");
            tree.notes.remove(&key);
            return tree.store(
                &mut repo,
                notes_ref,
                &format!("Notes removed by 'git notes {sub}'"),
            );
        }
        return Ok(());
    }
    if sub == "add" && existing.is_some() {
        eprintln!("Overwriting existing notes for object {key}");
    }
    let format = repo.object_format();
    let blob = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Blob, note))?;
    tree.notes.insert(key, blob);
    tree.store(
        &mut repo,
        notes_ref,
        &format!("Notes added by 'git notes {sub}'"),
    )
}

fn run_editor(repo: &Repository, start: &[u8]) -> CliResult<Vec<u8>> {
    let path = repo.git_dir().join("NOTES_EDITMSG");
    std::fs::write(&path, start)?;
    if let Some(editor) = ["ARKS_EDITOR", "GIT_EDITOR", "EDITOR"]
        .iter()
        .find_map(|v| std::env::var(v).ok().filter(|s| !s.is_empty()))
    {
        let ok = crate::cmd::hooks::shell_command()
            .arg("-c")
            .arg(format!("{editor} \"$@\""))
            .arg(&editor)
            .arg(crate::cmd::hooks::shell_path_arg(&path))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !ok {
            return Err(CliError::Exit(
                1,
                "error: there was a problem with the editor".into(),
            ));
        }
    } else {
        return Err(CliError::Usage(
            "notes: no message given and no editor (set GIT_EDITOR / ARKS_EDITOR / EDITOR)".into(),
        ));
    }
    let text = std::fs::read(&path)?;
    let _ = std::fs::remove_file(&path);
    Ok(text)
}

fn copy(notes_ref: &str, p: &Parsed) -> CliResult<()> {
    let mut repo = open_repo()?;
    refuse_unfinished_merge(&repo)?;
    let force = p.on("force");
    let mut tree = load(&repo, notes_ref)?;
    let mut pairs: Vec<(String, String)> = Vec::new();
    if p.on("stdin") || p.value("for-rewrite").is_some() {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
        for line in s.lines() {
            let mut w = line.split_whitespace();
            if let (Some(a), Some(b)) = (w.next(), w.next()) {
                pairs.push((a.to_string(), b.to_string()));
            }
        }
    } else {
        let pos = p.args();
        match pos.len() {
            2 => pairs.push((pos[0].clone(), pos[1].clone())),
            1 => pairs.push((pos[0].clone(), "HEAD".into())),
            0 => {
                return Err(CliError::Exit(
                    129,
                    format!("error: too few arguments\n{USAGE}"),
                ));
            }
            _ => {
                return Err(CliError::Exit(
                    129,
                    format!("error: too many arguments\n{USAGE}"),
                ));
            }
        }
    }
    let mut changed = false;
    for (from, to) in pairs {
        let f = resolve_object(&repo, Some(&from))?;
        let t = resolve_object(&repo, Some(&to))?;
        let Some(note) = tree.notes.get(&f.to_hex()).copied() else {
            return Err(CliError::Exit(
                1,
                format!(
                    "error: missing notes on source object {}. Cannot copy.",
                    f.to_hex()
                ),
            ));
        };
        if tree.notes.contains_key(&t.to_hex()) && !force {
            return Err(CliError::Exit(
                1,
                format!(
                    "error: Cannot copy notes. Found existing notes for object {}. Use '-f' to overwrite existing notes",
                    t.to_hex()
                ),
            ));
        }
        if tree.notes.contains_key(&t.to_hex()) {
            eprintln!("Overwriting existing notes for object {}", t.to_hex());
        }
        tree.notes.insert(t.to_hex(), note);
        changed = true;
    }
    if !changed {
        return Ok(());
    }
    tree.store(&mut repo, notes_ref, "Notes added by 'git notes copy'")
}

fn remove(notes_ref: &str, p: &Parsed) -> CliResult<()> {
    let mut repo = open_repo()?;
    refuse_unfinished_merge(&repo)?;
    let ignore_missing = p.on("ignore-missing");
    let mut targets = p.args();
    if p.on("stdin") {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut std::io::stdin(), &mut s)?;
        targets.extend(s.split_whitespace().map(String::from));
    }
    if targets.is_empty() && !p.on("stdin") {
        targets.push("HEAD".into());
    }
    let mut tree = load(&repo, notes_ref)?;
    let mut removed = false;
    let mut missing = false;
    for rev in &targets {
        let oid = resolve_object(&repo, Some(rev))?;
        if tree.notes.remove(&oid.to_hex()).is_some() {
            eprintln!("Removing note for object {rev}");
            removed = true;
        } else if !ignore_missing {
            eprintln!("Object {rev} has no note");
            missing = true;
        }
    }
    if removed {
        tree.store(&mut repo, notes_ref, "Notes removed by 'git notes remove'")?;
    }
    if missing {
        return Err(CliError::silent(1));
    }
    Ok(())
}

fn prune(notes_ref: &str, p: &Parsed) -> CliResult<()> {
    let mut repo = open_repo()?;
    let dry = p.on("dry-run");
    let verbose = p.on("verbose") || dry;
    let mut tree = load(&repo, notes_ref)?;
    let gone: Vec<String> = tree
        .notes
        .keys()
        .filter(|k| {
            Oid::from_hex(k)
                .ok()
                .map(|o| repo.get_object(&o).is_err())
                .unwrap_or(false)
        })
        .cloned()
        .collect();
    for k in &gone {
        if verbose {
            println!("{k}");
        }
        tree.notes.remove(k);
    }
    if gone.is_empty() || dry {
        return Ok(());
    }
    tree.store(&mut repo, notes_ref, "Notes removed by 'git notes prune'")
}

fn merge(notes_ref: &str, p: &Parsed) -> CliResult<()> {
    let repo = open_repo()?;
    if p.on("abort") {
        if !repo.git_dir().join("NOTES_MERGE_PARTIAL").exists() {
            return Err(CliError::Exit(
                1,
                "error: failed to remove 'git notes merge' worktree".into(),
            ));
        }
        let _ = std::fs::remove_file(repo.git_dir().join("NOTES_MERGE_PARTIAL"));
        let _ = std::fs::remove_file(repo.git_dir().join("NOTES_MERGE_REF"));
        let _ = std::fs::remove_dir_all(repo.git_dir().join("NOTES_MERGE_WORKTREE"));
        return Ok(());
    }
    if p.on("commit") {
        if !repo.git_dir().join("NOTES_MERGE_PARTIAL").exists() {
            return Err(CliError::fatal("failed to read ref NOTES_MERGE_PARTIAL"));
        }
        return Err(CliError::NotImplemented(
            "notes merge --commit of a conflicted notes merge is not implemented".into(),
        ));
    }
    if let Some(s) = p.value("strategy")
        && !matches!(
            s.as_str(),
            "manual" | "ours" | "theirs" | "union" | "cat_sort_uniq"
        )
    {
        return Err(CliError::Exit(
            129,
            format!(
                "error: unknown -s/--strategy: {s}\nusage: git notes merge [<options>] <notes-ref>\n   or: git notes merge --commit [<options>]\n   or: git notes merge --abort [<options>]"
            ),
        ));
    }
    let pos = p.args();
    let [other] = pos.as_slice() else {
        return Err(CliError::Exit(
            129,
            format!("error: must specify a notes ref to merge\n{USAGE}"),
        ));
    };
    let other_ref = full_ref(other);
    let ours = repo.refs().resolve(notes_ref).ok();
    let Ok(theirs) = repo.refs().resolve(&other_ref) else {
        if ours.is_none() {
            return Err(CliError::fatal(format!(
                "Cannot merge empty notes ref ({other_ref}) into empty notes ref ({notes_ref})"
            )));
        }
        return Ok(());
    };
    let quiet = p.on("quiet");
    match ours {
        None => {
            let mut r = open_repo()?;
            r.refs_mut().update(notes_ref, &theirs, None)?;
            if !quiet && p.on("verbose") {
                println!("Fast-forward");
            }
            Ok(())
        }
        Some(o) if o == theirs || arks_repo::ancestor_set(&repo, o)?.contains(&theirs) => {
            if p.on("verbose") {
                println!("Already up to date.");
            }
            Ok(())
        }
        Some(o) if arks_repo::ancestor_set(&repo, theirs)?.contains(&o) => {
            let mut r = open_repo()?;
            r.refs_mut().update(notes_ref, &theirs, Some(&o))?;
            if p.on("verbose") {
                println!("Fast-forward");
            }
            Ok(())
        }
        Some(o) => merge_diverged(
            notes_ref,
            &other_ref,
            o,
            theirs,
            p.value("strategy").as_deref().unwrap_or("manual"),
            quiet,
        ),
    }
}

/// Three-way merge of two notes histories per annotated object; the
/// strategy resolves notes changed differently on both sides.
fn merge_diverged(
    notes_ref: &str,
    other_ref: &str,
    ours: Oid,
    theirs: Oid,
    strategy: &str,
    quiet: bool,
) -> CliResult<()> {
    let mut repo = open_repo()?;
    let read = |c: Oid| -> CliResult<_> {
        let tree = Commit::decode(&repo.get_object(&c)?.payload)?.tree;
        read_tree(&repo, tree)
    };
    let base = arks_repo::merge_base_oid(&repo, &ours, &theirs)?;
    let b = base.map(read).transpose()?.unwrap_or_default().0;
    // Entries that are no notes are taken from our side, as git does.
    let (x, others) = read(ours)?;
    let y = read(theirs)?.0;
    let mut keys: Vec<&String> = b.keys().chain(x.keys()).chain(y.keys()).collect();
    keys.sort();
    keys.dedup();
    let mut out = BTreeMap::new();
    for k in keys {
        let (bb, xx, yy) = (b.get(k), x.get(k), y.get(k));
        let pick = if xx == yy || yy == bb {
            xx.copied()
        } else if xx == bb {
            yy.copied()
        } else {
            let what = match strategy {
                "ours" => "Using local notes",
                "theirs" => "Using remote notes",
                "union" => "Concatenating local and remote notes",
                "cat_sort_uniq" => "Concatenating unique lines in local and remote notes",
                _ => "",
            };
            if !quiet && !what.is_empty() {
                println!("{what} for {k}");
            }
            match strategy {
                "ours" => xx.copied(),
                "theirs" => yy.copied(),
                "union" | "cat_sort_uniq" => {
                    let text = |o: Option<&Oid>| -> CliResult<Vec<u8>> {
                        Ok(match o {
                            Some(o) => repo.get_object(o)?.payload,
                            None => Vec::new(),
                        })
                    };
                    let (tx, ty) = (text(xx)?, text(yy)?);
                    let joined = if strategy == "union" {
                        concatenated(tx, ty)
                    } else {
                        let lines = [&tx, &ty]
                            .into_iter()
                            .flat_map(|t| t.split(|b| *b == b'\n'));
                        let mut lines: Vec<&[u8]> = lines.filter(|l| !l.is_empty()).collect();
                        lines.sort_unstable();
                        lines.dedup();
                        let ended = lines.into_iter().flat_map(|l| [l, b"\n"]);
                        ended.collect::<Vec<_>>().concat()
                    };
                    let format = repo.object_format();
                    let raw = RawObject::new(ObjectKind::Blob, joined);
                    Some(repo.store_mut().put(format, &raw)?)
                }
                _ => {
                    return Err(CliError::NotImplemented(format!(
                        "notes merge: conflicting notes for {k} need --strategy (manual resolution is not implemented)"
                    )));
                }
            }
        };
        if let Some(v) = pick {
            out.insert(k.clone(), v);
        }
    }
    let tree_oid = write_tree(&mut repo, &out, &others)?;
    let format = repo.object_format();
    let commit = Commit {
        tree: tree_oid,
        parents: vec![ours, theirs],
        author: commit_signature()?,
        committer: committer_signature()?,
        gpgsig: None,
        // git leaves this message without a trailing newline.
        message: format!("Merged notes from {other_ref} into {notes_ref}"),
    };
    let coid = repo.store_mut().put(
        format,
        &RawObject::new(ObjectKind::Commit, commit.encode()?),
    )?;
    let moved = repo.refs_mut().update(notes_ref, &coid, Some(&ours));
    moved.map_err(|e| not_moved(&repo, notes_ref, e))
}

/// MISC-017 (M20 Cx-3): in-progress notes-merge state.
/// Cite: <https://git-scm.com/docs/git-notes>
fn refuse_unfinished_merge(repo: &Repository) -> CliResult<()> {
    let git = repo.git_dir();
    if git.join("NOTES_MERGE_WORKTREE").exists()
        || git.join("NOTES_MERGE_PARTIAL").is_file()
        || git.join("NOTES_MERGE_REF").is_file()
    {
        return Err(CliError::Msg(
            "notes refused: notes-merge state present (MISC-017 — concurrent notes merge; finish or abort; no dual-merge dialect)".into(),
        ));
    }
    Ok(())
}
