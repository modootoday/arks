//! Remaining pin Missing cmds → Specfold-honest Partial (or refuse-with-reason).
//!
//! Cite: [[sot:root/cli-git-help-matrix]]; never spawn `git`/`gh`.

use crate::cmd::fast_import_ident::{DateFormat, person};
use crate::cmd::fast_import_options::Settings;
use crate::cmd::fast_import_reader::StreamReader;
use crate::cmd::fast_import_refs::{StreamRefs, is_null};
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, refuse_unknown_flags};
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_store::ObjectStore;
use std::collections::BTreeMap;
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
    let mut marks: BTreeMap<u32, Oid> = BTreeMap::new();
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
            import_blob(&mut repo, &mut reader, &mut marks)?;
            counts.blobs += 1;
            continue;
        }
        if let Some(name) = line.strip_prefix("tag ") {
            let dates = settings.dates;
            import_tag(&mut repo, &mut reader, name, &mut marks, &mut refs, dates)?;
            counts.tags += 1;
            continue;
        }
        if let Some(name) = line.strip_prefix("commit ") {
            let dates = settings.dates;
            import_commit(&mut repo, &mut reader, name, &mut marks, &mut refs, dates)?;
            counts.commits += 1;
        } else if let Some(name) = line.strip_prefix("reset ") {
            import_reset(&repo, &mut reader, name, &marks, &mut refs)?;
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
    marks: &mut BTreeMap<u32, Oid>,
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
    if let Some(m) = mark {
        marks.insert(m, oid);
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
    marks: &mut BTreeMap<u32, Oid>,
    refs: &mut StreamRefs,
    dates: DateFormat,
) -> CliResult<()> {
    let mark = reader.mark()?;
    let Some(rev) = reader.after("from ") else {
        let found = reader.peek_line().unwrap_or_default();
        let why = format!("expected from command, got {found}");
        return Err(CliError::fatal(why));
    };
    let target = refs.tagged(repo, marks, &rev)?;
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
        marks.insert(m, oid);
    }
    refs.add_tag(format!("refs/tags/{name}"), oid);
    Ok(())
}

fn import_commit(
    repo: &mut arks_repo::Repository,
    reader: &mut StreamReader<'_>,
    refname: &str,
    marks: &mut BTreeMap<u32, Oid>,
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
        base = refs.from(repo, marks, refname, &rev)?;
        refs.set(refname, base, false);
    }
    let mut merged: Vec<Oid> = Vec::new();
    while let Some(rev) = reader.after("merge ") {
        merged.push(refs.merge(repo, marks, &rev)?);
    }

    let mut tree_map: BTreeMap<String, (TreeMode, Oid)> = BTreeMap::new();
    if let Some(base) = &base {
        let pc = crate::cmd::log_format::read_commit(repo, base)?;
        load_tree_map(repo, &pc.tree, "", &mut tree_map)?;
    }
    let parents: Vec<Oid> = base.into_iter().chain(merged).collect();

    while let Some(line) = reader.peek_line() {
        if line == "deleteall" {
            reader.after("deleteall");
            tree_map.clear();
        } else if let Some(rest) = reader.after("M ") {
            apply_modify(repo, reader, &rest, marks, &mut tree_map)?;
        } else if let Some(rest) = reader.after("D ") {
            let (path, _) = parse_path_token(rest.trim())?;
            remove_path_or_prefix(&mut tree_map, &path);
        } else if let Some(rest) = reader.after("R ") {
            let (src, rem) = parse_path_token(rest.trim())?;
            let (dst, _) = parse_path_token(rem.trim())?;
            rename_or_copy(&mut tree_map, &src, &dst, true);
        } else if let Some(rest) = reader.after("C ") {
            let (src, rem) = parse_path_token(rest.trim())?;
            let (dst, _) = parse_path_token(rem.trim())?;
            rename_or_copy(&mut tree_map, &src, &dst, false);
        } else {
            break;
        }
    }

    let tree_oid = write_nested_tree(repo, tree_map)?;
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
        marks.insert(m, oid);
    }
    refs.set(refname, Some(oid), false);
    Ok(())
}

fn apply_modify(
    repo: &mut arks_repo::Repository,
    reader: &mut StreamReader<'_>,
    rest: &str,
    marks: &BTreeMap<u32, Oid>,
    tree_map: &mut BTreeMap<String, (TreeMode, Oid)>,
) -> CliResult<()> {
    let trimmed = rest.trim();
    let (mode_s, after_mode) = trimmed
        .split_once(' ')
        .ok_or_else(|| CliError::Msg("fast-import: malformed M line".into()))?;
    let after_mode = after_mode.trim_start();
    let (dataref, after_ref) = after_mode
        .split_once(' ')
        .ok_or_else(|| CliError::Msg("fast-import: malformed M dataref".into()))?;
    let (path, _) = parse_path_token(after_ref.trim_start())?;
    let mode = TreeMode::parse(mode_s)
        .map_err(|_| CliError::Msg(format!("fast-import: bad mode {mode_s}")))?;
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
        *marks
            .get(&m)
            .ok_or_else(|| CliError::Msg(format!("fast-import: unknown mark :{m}")))?
    } else {
        Oid::from_hex(dataref)
            .map_err(|e| CliError::Msg(format!("fast-import: bad oid {dataref}: {e}")))?
    };
    tree_map.insert(path, (mode, oid));
    Ok(())
}

fn remove_path_or_prefix(tree_map: &mut BTreeMap<String, (TreeMode, Oid)>, path: &str) {
    let prefix = format!("{path}/");
    tree_map.retain(|k, _| k != path && !k.starts_with(&prefix));
}

fn rename_or_copy(
    tree_map: &mut BTreeMap<String, (TreeMode, Oid)>,
    src: &str,
    dst: &str,
    remove_src: bool,
) {
    let prefix = format!("{src}/");
    let matched: Vec<(String, (TreeMode, Oid))> = tree_map
        .iter()
        .filter(|(k, _)| k.as_str() == src || k.starts_with(&prefix))
        .map(|(k, v)| {
            let new_key = if k == src {
                dst.to_string()
            } else {
                format!("{dst}/{}", &k[prefix.len()..])
            };
            (new_key, *v)
        })
        .collect();
    if remove_src {
        remove_path_or_prefix(tree_map, src);
    }
    for (k, v) in matched {
        tree_map.insert(k, v);
    }
}

fn parse_path_token(s: &str) -> CliResult<(String, &str)> {
    if !s.starts_with('"') {
        return match s.find(' ') {
            Some(i) => Ok((s[..i].to_string(), &s[i..])),
            None => Ok((s.to_string(), "")),
        };
    }
    let bytes = s.as_bytes();
    let mut out = Vec::new();
    let mut i = 1usize;
    while i < bytes.len() {
        match bytes[i] {
            b'"' => {
                return Ok((String::from_utf8_lossy(&out).into_owned(), &s[i + 1..]));
            }
            b'\\' => {
                i += 1;
                let Some(&esc) = bytes.get(i) else {
                    return Err(CliError::Msg(
                        "fast-import: unterminated path escape".into(),
                    ));
                };
                match esc {
                    b'n' => out.push(b'\n'),
                    b'r' => out.push(b'\r'),
                    b't' => out.push(b'\t'),
                    b'a' => out.push(0x07),
                    b'b' => out.push(0x08),
                    b'f' => out.push(0x0c),
                    b'v' => out.push(0x0b),
                    b'\\' => out.push(b'\\'),
                    b'"' => out.push(b'"'),
                    b'0'..=b'7' => {
                        let mut val = esc - b'0';
                        for _ in 0..2 {
                            if let Some(&d @ b'0'..=b'7') = bytes.get(i + 1) {
                                val = (val << 3) | (d - b'0');
                                i += 1;
                            } else {
                                break;
                            }
                        }
                        out.push(val);
                    }
                    other => out.push(other),
                }
                i += 1;
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    Err(CliError::Msg(
        "fast-import: unterminated quoted path".into(),
    ))
}

fn load_tree_map(
    repo: &arks_repo::Repository,
    tree_oid: &Oid,
    prefix: &str,
    out: &mut BTreeMap<String, (TreeMode, Oid)>,
) -> CliResult<()> {
    let obj = repo.get_object(tree_oid)?;
    let t = Tree::decode(&obj.payload, repo.oid_kind())?;
    for e in t.entries {
        let path = if prefix.is_empty() {
            e.name
        } else {
            format!("{prefix}/{}", e.name)
        };
        if e.mode == TreeMode::Tree {
            load_tree_map(repo, &e.oid, &path, out)?;
        } else {
            out.insert(path, (e.mode, e.oid));
        }
    }
    Ok(())
}

fn write_nested_tree(
    repo: &mut arks_repo::Repository,
    entries: BTreeMap<String, (TreeMode, Oid)>,
) -> CliResult<Oid> {
    let mut direct = Vec::new();
    let mut subdirs: BTreeMap<String, BTreeMap<String, (TreeMode, Oid)>> = BTreeMap::new();
    for (path, (mode, oid)) in entries {
        let trimmed = path.trim_start_matches('/');
        if trimmed.is_empty() {
            continue;
        }
        if let Some((head, tail)) = trimmed.split_once('/') {
            subdirs
                .entry(head.to_string())
                .or_default()
                .insert(tail.to_string(), (mode, oid));
        } else {
            direct.push(TreeEntry {
                mode,
                name: trimmed.to_string(),
                oid,
            });
        }
    }
    for (dir_name, child_map) in subdirs {
        if child_map.is_empty() {
            continue;
        }
        let sub_oid = write_nested_tree(repo, child_map)?;
        direct.push(TreeEntry {
            mode: TreeMode::Tree,
            name: dir_name,
            oid: sub_oid,
        });
    }
    let tree = Tree::new(direct).map_err(|e| CliError::Msg(e.to_string()))?;
    let payload = tree.encode().map_err(|e| CliError::Msg(e.to_string()))?;
    let format = repo.object_format();
    let obj = RawObject::new(ObjectKind::Tree, payload);
    repo.store_mut()
        .put(format, &obj)
        .map_err(|e| CliError::Msg(e.to_string()))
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
