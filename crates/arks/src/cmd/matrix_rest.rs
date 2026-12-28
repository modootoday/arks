//! Remaining pin Missing cmds → Specfold-honest Partial (or refuse-with-reason).
//!
//! Cite: [[sot:root/cli-git-help-matrix]]; never spawn `git`/`gh`.

use crate::cmd::fast_import_files::{Files, check_kind, path_to_modify};
use crate::cmd::fast_import_ident::{DateFormat, person};
use crate::cmd::fast_import_options::Settings;
use crate::cmd::fast_import_reader::StreamReader;
use crate::cmd::fast_import_refs::{StreamRefs, is_null};
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, refuse_unknown_flags};
use arks_object::{Commit, ObjectKind, RawObject, TreeMode};
use arks_oid::Oid;
use arks_store::ObjectStore;
use std::collections::{BTreeMap, HashSet};
use std::io::{self, Read};

/// `commit-graph`: see [`crate::cmd::commit_graph`].
pub fn cmd_commit_graph(args: &[String]) -> CliResult<()> {
    crate::cmd::commit_graph::cmd_commit_graph(args)
}

/// `multi-pack-index`: see [`crate::cmd::midx`].
pub fn cmd_multi_pack_index(args: &[String]) -> CliResult<()> {
    crate::cmd::midx::cmd_multi_pack_index(args)
}

/// `rerere`: see [`crate::cmd::rerere`].
pub fn cmd_rerere(args: &[String]) -> CliResult<()> {
    crate::cmd::rerere::cmd_rerere(args)
}

/// `subtree`: see [`crate::cmd::subtree`].
pub fn cmd_subtree(args: &[String]) -> CliResult<()> {
    crate::cmd::subtree::cmd_subtree(args)
}

/// `fast-export`: see [`crate::cmd::fast_export`].
pub fn cmd_fast_export(args: &[String]) -> CliResult<()> {
    crate::cmd::fast_export::cmd_fast_export(args)
}

/// `arks fast-import` — consume a simplified fast-import stream (subset).
pub fn cmd_fast_import(args: &[String]) -> CliResult<()> {
    // Whatever is wrong in the stream ends with 128, as the errors of git do.
    import_stream(args).map_err(|e| match e {
        CliError::Msg(m) | CliError::NotImplemented(m) => CliError::fatal(m),
        other => other,
    })
}

fn import_stream(args: &[String]) -> CliResult<()> {
    let mut settings = Settings::from_command_line(args)?;
    let mut refs = StreamRefs::default();
    let mut repo = open_repo()?;
    let mut raw = Vec::new();
    io::stdin().read_to_end(&mut raw)?;
    let mut reader = StreamReader::new(&raw);
    let mut sent = Sent::default();
    let mut all_written = true;
    let mut done = false;
    let mut counts = FastImportCounts::default();

    // `feature` and `option git` come before everything else, comments too.
    let mut begun = false;
    while let Some(line) = reader.first_line() {
        if settings.read(&line, begun)? {
            continue;
        }
        begun = true;
        if line.starts_with('#') {
            continue;
        }
        if line == "done" {
            done = true;
            break;
        }
        if line == "blob" {
            import_blob(&mut repo, &mut reader, &mut sent)?;
            counts.blobs += 1;
            continue;
        }
        if let Some(name) = line.strip_prefix("tag ") {
            let dates = settings.dates;
            import_tag(&mut repo, &mut reader, name, &mut sent, &mut refs, dates)?;
            counts.tags += 1;
            continue;
        }
        if let Some(name) = line.strip_prefix("commit ") {
            let dates = settings.dates;
            import_commit(&mut repo, &mut reader, name, &mut sent, &mut refs, dates)?;
            counts.commits += 1;
        } else if let Some(name) = line.strip_prefix("reset ") {
            import_reset(&repo, &mut reader, name, &sent.marks, &mut refs)?;
            counts.refs += 1;
        } else if line == "checkpoint" {
            refs.force = settings.force;
            all_written &= refs.write(&mut repo)?;
        } else if !line.starts_with("progress ") {
            return Err(CliError::fatal(format!("Unsupported command: {line}")));
        }
        reader.end_command();
    }
    if settings.must_be_done && !done {
        return Err(CliError::fatal("stream ends early"));
    }
    refs.force = settings.force;
    all_written &= refs.write(&mut repo)?;
    if settings.stats && !settings.quiet {
        eprintln!(
            "fast-import: {} blobs, {} commits, {} tags, {} resets",
            counts.blobs, counts.commits, counts.tags, counts.refs
        );
    }
    if !all_written {
        // Which ref, and why, is on stderr by now.
        return Err(CliError::silent(1));
    }
    Ok(())
}

/// The objects that the stream has sent so far.
#[derive(Default)]
struct Sent {
    marks: BTreeMap<u32, Oid>,
    /// Known to be blobs, so that they need not be read again.
    blobs: HashSet<Oid>,
}

#[derive(Default)]
struct FastImportCounts {
    blobs: usize,
    commits: usize,
    tags: usize,
    refs: usize,
}

fn import_blob(
    repo: &mut arks_repo::Repository,
    reader: &mut StreamReader<'_>,
    sent: &mut Sent,
) -> CliResult<()> {
    let mark = reader.mark()?;
    reader.after("original-oid ");
    let data = reader.data()?;
    let format = repo.object_format();
    let obj = RawObject::new(ObjectKind::Blob, data);
    let oid = repo
        .store_mut()
        .put(format, &obj)
        .map_err(|e| CliError::Msg(e.to_string()))?;
    sent.blobs.insert(oid);
    if let Some(m) = mark {
        sent.marks.insert(m, oid);
    }
    Ok(())
}

fn import_reset(
    repo: &arks_repo::Repository,
    reader: &mut StreamReader<'_>,
    refname: &str,
    marks: &BTreeMap<u32, Oid>,
    refs: &mut StreamRefs,
) -> CliResult<()> {
    refs.open(refname)?;
    let mut tip = None;
    let mut delete = false;
    if let Some(rev) = reader.after("from ") {
        tip = refs.from(repo, marks, refname, &rev)?;
        delete = is_null(&rev);
    }
    refs.set(refname, tip, delete);
    Ok(())
}

fn import_tag(
    repo: &mut arks_repo::Repository,
    reader: &mut StreamReader<'_>,
    name: &str,
    sent: &mut Sent,
    refs: &mut StreamRefs,
    dates: DateFormat,
) -> CliResult<()> {
    let mark = reader.mark()?;
    let Some(rev) = reader.after("from ") else {
        let found = reader.peek_line().unwrap_or_default();
        let why = format!("expected from command, got {found}");
        return Err(CliError::fatal(why));
    };
    let target = refs.tagged(repo, &sent.marks, &rev)?;
    reader.after("original-oid ");
    let tagger = reader.after("tagger ");
    let tagger = tagger.map(|text| person(&text, dates)).transpose()?;
    let msg = reader.data()?;
    let target_type = match repo.get_object(&target)?.kind {
        ObjectKind::Commit => "commit",
        ObjectKind::Tree => "tree",
        ObjectKind::Blob => "blob",
        ObjectKind::Tag => "tag",
    };
    let mut payload = format!(
        "object {}\ntype {target_type}\ntag {name}\n",
        target.to_hex()
    );
    if let Some(t) = tagger {
        payload.push_str(&format!("tagger {}\n", t.format_line()));
    }
    payload.push('\n');
    let mut bytes = payload.into_bytes();
    bytes.extend_from_slice(&msg);
    let format = repo.object_format();
    let oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Tag, bytes))
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if let Some(m) = mark {
        sent.marks.insert(m, oid);
    }
    refs.add_tag(format!("refs/tags/{name}"), oid);
    Ok(())
}

fn import_commit(
    repo: &mut arks_repo::Repository,
    reader: &mut StreamReader<'_>,
    refname: &str,
    sent: &mut Sent,
    refs: &mut StreamRefs,
    dates: DateFormat,
) -> CliResult<()> {
    let mut base = refs.open(refname)?;
    let mark = reader.mark()?;
    reader.after("original-oid ");
    let author = reader.after("author ");
    let author = author.map(|text| person(&text, dates)).transpose()?;
    let committer = reader
        .after("committer ")
        .ok_or_else(|| CliError::fatal("expected committer but didn't get one"))?;
    let committer = person(&committer, dates)?;
    reader.after("encoding ");
    let msg = reader.data()?;

    // The commit starts from `from`, or from what the stream gave the branch before. Commits of
    // `merge` are further parents and add no files.
    if let Some(rev) = reader.after("from ") {
        base = refs.from(repo, &sent.marks, refname, &rev)?;
        refs.set(refname, base, false);
    }
    let mut merged: Vec<Oid> = Vec::new();
    while let Some(rev) = reader.after("merge ") {
        merged.push(refs.merge(repo, &sent.marks, &rev)?);
    }

    let mut files = match &base {
        Some(base) => {
            let tree = crate::cmd::log_format::read_commit(repo, base)?.tree;
            Files::of_tree(repo, &tree)?
        }
        None => Files::default(),
    };
    let parents: Vec<Oid> = base.into_iter().chain(merged).collect();

    while let Some(line) = reader.peek_line() {
        if line == "deleteall" {
            reader.after("deleteall");
            files.clear();
        } else if let Some(rest) = reader.after("M ") {
            apply_modify(repo, reader, &rest, sent, &mut files)?;
        } else if let Some(rest) = reader.after("D ") {
            files.delete(&rest)?;
        } else if let Some(rest) = reader.after("R ") {
            files.copy(&rest, false)?;
        } else if let Some(rest) = reader.after("C ") {
            files.copy(&rest, true)?;
        } else {
            break;
        }
    }

    let tree_oid = files.write(repo)?;
    let commit = Commit {
        tree: tree_oid,
        parents,
        author: author.unwrap_or_else(|| committer.clone()),
        committer,
        gpgsig: None,
        message: String::from_utf8_lossy(&msg).into_owned(),
    };
    let payload = commit.encode().map_err(|e| CliError::Msg(e.to_string()))?;
    let format = repo.object_format();
    let oid = repo
        .store_mut()
        .put(format, &RawObject::new(ObjectKind::Commit, payload))
        .map_err(|e| CliError::Msg(e.to_string()))?;
    if let Some(m) = mark {
        sent.marks.insert(m, oid);
    }
    refs.set(refname, Some(oid), false);
    Ok(())
}

fn apply_modify(
    repo: &mut arks_repo::Repository,
    reader: &mut StreamReader<'_>,
    rest: &str,
    sent: &Sent,
    files: &mut Files,
) -> CliResult<()> {
    let mode = rest.split_once(' ');
    let (mode, after_mode) = mode
        .and_then(|(mode, rest)| Some((TreeMode::parse(mode.trim_start_matches('0')).ok()?, rest)))
        .ok_or_else(|| CliError::fatal(format!("corrupt mode: M {rest}")))?;
    let (dataref, path) = after_mode
        .split_once(' ')
        .ok_or_else(|| CliError::fatal(format!("invalid dataref: M {rest}")))?;
    let path = path_to_modify(path, rest, mode == TreeMode::Tree)?;
    let oid = if dataref == "inline" {
        let data = reader.data()?;
        let format = repo.object_format();
        repo.store_mut()
            .put(format, &RawObject::new(ObjectKind::Blob, data))
            .map_err(|e| CliError::Msg(e.to_string()))?
    } else if let Some(m_tok) = dataref.strip_prefix(':') {
        let m: u32 = m_tok
            .parse()
            .map_err(|_| CliError::Msg("fast-import: bad M mark".into()))?;
        *sent
            .marks
            .get(&m)
            .ok_or_else(|| CliError::Msg(format!("mark :{m} not declared")))?
    } else {
        Oid::from_hex(dataref)
            .map_err(|e| CliError::Msg(format!("fast-import: bad oid {dataref}: {e}")))?
    };
    if dataref == "inline" {
        let what = match mode {
            TreeMode::Tree => Some("directories"),
            TreeMode::Gitlink => Some("Git links"),
            _ => None,
        };
        if let Some(what) = what {
            let why = format!("{what} cannot be specified 'inline': M {rest}");
            return Err(CliError::fatal(why));
        }
    } else if matches!(mode, TreeMode::Tree | TreeMode::Gitlink) || !sent.blobs.contains(&oid) {
        check_kind(repo, mode, &oid, dataref.starts_with(':'), rest)?;
    }
    if mode == TreeMode::Tree {
        return files.set_tree(repo, &path, &oid);
    }
    files.set(path, mode, oid);
    Ok(())
}

/// `arks http-fetch <commit-id> <url>` — legacy dumb/smart HTTP fetch (subset).
pub fn cmd_http_fetch(args: &[String]) -> CliResult<()> {
    if let Err(e) = refuse_unknown_flags(args, &["-c", "-t", "-a", "-w", "--recover"]) {
        return Err(CliError::Exit(129, e.to_string()));
    }
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    if positional.len() < 2 {
        return Err(CliError::Exit(
            129,
            "usage: git http-fetch <commit-id> <url>".into(),
        ));
    }
    let _want = &positional[0];
    let url = positional[1].as_str();
    let mut repo = open_repo()?;
    let out = arks_remote::fetch_http_with(&mut repo, url, "http-fetch", &Default::default())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    for (name, oid) in out.updated {
        println!("{} {}", oid.to_hex(), name);
    }
    Ok(())
}

/// `arks http-push <remote-url> [<local-ref>]` — legacy HTTP push (subset).
pub fn cmd_http_push(args: &[String]) -> CliResult<()> {
    if let Err(e) = refuse_unknown_flags(
        args,
        &["--all", "--force", "-v", "--verbose", "-d", "--dry-run"],
    ) {
        return Err(CliError::fatal(e.to_string()));
    }
    let positional: Vec<&String> = args.iter().filter(|a| !a.starts_with('-')).collect();
    let url = positional
        .first()
        .ok_or_else(|| CliError::Exit(129, "usage: git http-push <remote-url> [<ref>]".into()))?;
    let refspec = positional.get(1).map(|s| s.as_str()).unwrap_or("HEAD");
    let repo = open_repo()?;
    let oid = resolve_rev(&repo, refspec)?;
    let refname = if refspec.starts_with("refs/") {
        refspec.to_string()
    } else if refspec == "HEAD" {
        "refs/heads/master".into()
    } else {
        format!("refs/heads/{refspec}")
    };
    let updates = [arks_remote::PushUpdate {
        refname: refname.clone(),
        new_oid: oid,
        expected_old: None,
    }];
    arks_remote::push_http_with(&repo, url, &updates, &Default::default())
        .map_err(|e| CliError::Msg(e.to_string()))?;
    println!("ok {refname}");
    Ok(())
}
