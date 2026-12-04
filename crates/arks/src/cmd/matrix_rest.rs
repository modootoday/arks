//! Remaining pin Missing cmds → Specfold-honest Partial (or refuse-with-reason).
//!
//! Cite: [[sot:root/cli-git-help-matrix]]; never spawn `git`/`gh`.

use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, refuse_unknown_flags};
use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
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
    let mut stats = false;
    let mut quiet = false;
    for a in args {
        if a == "--stats" {
            stats = true;
            continue;
        }
        if a == "--quiet" || a == "-q" {
            quiet = true;
            continue;
        }
        if a.starts_with('-')
            && !matches!(a.as_str(), "--done" | "--force" | "--date-format")
            && !a.starts_with("--date-format=")
        {
            return Err(CliError::fatal(format!("unknown option `{a}`")));
        }
    }
    let mut repo = open_repo()?;
    let mut raw = Vec::new();
    io::stdin().read_to_end(&mut raw)?;
    let mut reader = FastImportReader::new(&raw);
    let mut marks: BTreeMap<u32, Oid> = BTreeMap::new();
    let mut branch_tips: BTreeMap<String, Oid> = BTreeMap::new();
    let mut counts = FastImportCounts::default();

    while let Some(raw_line) = reader.next_line() {
        let line = raw_line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        if line == "done" {
            break;
        }
        if line == "checkpoint"
            || line.starts_with("feature ")
            || line.starts_with("option ")
            || line.starts_with("progress ")
        {
            continue;
        }
        if line == "blob" {
            import_blob(&mut repo, &mut reader, &mut marks)?;
            counts.blobs += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("commit ") {
            import_commit(
                &mut repo,
                &mut reader,
                rest.trim(),
                &mut marks,
                &mut branch_tips,
            )?;
            counts.commits += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("reset ") {
            import_reset(
                &mut repo,
                &mut reader,
                rest.trim(),
                &marks,
                &mut branch_tips,
            )?;
            counts.refs += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("tag ") {
            import_tag(&mut repo, &mut reader, rest.trim(), &mut marks)?;
            counts.tags += 1;
            continue;
        }
        return Err(CliError::NotImplemented(format!(
            "fast-import: command not claimed in subset: {line}"
        )));
    }
    if stats && !quiet {
        eprintln!(
            "fast-import: {} blobs, {} commits, {} tags, {} resets",
            counts.blobs, counts.commits, counts.tags, counts.refs
        );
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

/// Byte-accurate line + `data <n>` scanner for `git fast-import` streams.
struct FastImportReader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> FastImportReader<'a> {
    fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    fn peek_line_end(&self) -> Option<(usize, usize)> {
        if self.pos >= self.buf.len() {
            return None;
        }
        let mut end = self.pos;
        while end < self.buf.len() && self.buf[end] != b'\n' {
            end += 1;
        }
        let next_pos = if end < self.buf.len() { end + 1 } else { end };
        Some((end, next_pos))
    }

    fn peek_line(&self) -> Option<String> {
        let (end, _) = self.peek_line_end()?;
        let mut slice = &self.buf[self.pos..end];
        if slice.last() == Some(&b'\r') {
            slice = &slice[..slice.len() - 1];
        }
        Some(String::from_utf8_lossy(slice).into_owned())
    }

    fn next_line(&mut self) -> Option<String> {
        let (end, next_pos) = self.peek_line_end()?;
        let mut slice = &self.buf[self.pos..end];
        if slice.last() == Some(&b'\r') {
            slice = &slice[..slice.len() - 1];
        }
        self.pos = next_pos;
        Some(String::from_utf8_lossy(slice).into_owned())
    }

    fn skip_optional_lf(&mut self) {
        if self.buf.get(self.pos) == Some(&b'\r') && self.buf.get(self.pos + 1) == Some(&b'\n') {
            self.pos += 2;
        } else if self.buf.get(self.pos) == Some(&b'\n') {
            self.pos += 1;
        }
    }

    fn read_data(&mut self) -> CliResult<Vec<u8>> {
        let header = self
            .next_line()
            .ok_or_else(|| CliError::Msg("fast-import: expected data".into()))?;
        let spec = header
            .trim()
            .strip_prefix("data ")
            .ok_or_else(|| CliError::Msg("fast-import: expected 'data <n>'".into()))?;
        if let Some(delim) = spec.strip_prefix("<<") {
            let mut out = Vec::new();
            let mut first = true;
            loop {
                let line = self.next_line().ok_or_else(|| {
                    CliError::Msg("fast-import: unterminated delimited data".into())
                })?;
                if line == delim {
                    break;
                }
                if !first {
                    out.push(b'\n');
                }
                first = false;
                out.extend_from_slice(line.as_bytes());
            }
            out.push(b'\n');
            return Ok(out);
        }
        let n: usize = spec
            .parse()
            .map_err(|_| CliError::Msg("fast-import: bad data length".into()))?;
        let end = self
            .pos
            .checked_add(n)
            .filter(|&e| e <= self.buf.len())
            .ok_or_else(|| CliError::Msg("fast-import: blob data length mismatch".into()))?;
        let data = self.buf[self.pos..end].to_vec();
        self.pos = end;
        self.skip_optional_lf();
        Ok(data)
    }
}

fn parse_optional_mark(reader: &mut FastImportReader<'_>) -> CliResult<Option<u32>> {
    let Some(peek) = reader.peek_line() else {
        return Ok(None);
    };
    let Some(rest) = peek.trim().strip_prefix("mark :") else {
        return Ok(None);
    };
    let mark: u32 = rest
        .parse()
        .map_err(|_| CliError::Msg("fast-import: bad mark number".into()))?;
    reader.next_line();
    Ok(Some(mark))
}

fn skip_optional_original_oid(reader: &mut FastImportReader<'_>) {
    while let Some(peek) = reader.peek_line() {
        if peek.trim_start().starts_with("original-oid ") {
            reader.next_line();
        } else {
            break;
        }
    }
}

fn resolve_committish(
    tok: &str,
    marks: &BTreeMap<u32, Oid>,
    branch_tips: &BTreeMap<String, Oid>,
) -> CliResult<Option<Oid>> {
    let t = tok.trim();
    if let Some(m) = t.strip_prefix(':') {
        let num: u32 = m
            .parse()
            .map_err(|_| CliError::Msg("fast-import: bad mark".into()))?;
        let oid = *marks
            .get(&num)
            .ok_or_else(|| CliError::Msg(format!("fast-import: unknown mark :{num}")))?;
        return Ok(Some(oid));
    }
    if t.chars().all(|c| c == '0') && t.len() >= 40 {
        return Ok(None);
    }
    if let Some(oid) = branch_tips.get(t) {
        return Ok(Some(*oid));
    }
    let oid =
        Oid::from_hex(t).map_err(|e| CliError::Msg(format!("fast-import: bad oid {t}: {e}")))?;
    Ok(Some(oid))
}

fn default_signature() -> Signature {
    Signature {
        name: "fast-import".into(),
        email: "arks@local".into(),
        timestamp: 0,
        timezone: "+0000".into(),
    }
}

fn parse_signature_or_default(raw: &str) -> Signature {
    Signature::parse_line(raw.trim()).unwrap_or_else(|_| default_signature())
}

fn import_blob(
    repo: &mut arks_repo::Repository,
    reader: &mut FastImportReader<'_>,
    marks: &mut BTreeMap<u32, Oid>,
) -> CliResult<()> {
    let mark = parse_optional_mark(reader)?;
    skip_optional_original_oid(reader);
    let data = reader.read_data()?;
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
    repo: &mut arks_repo::Repository,
    reader: &mut FastImportReader<'_>,
    refname: &str,
    marks: &BTreeMap<u32, Oid>,
    branch_tips: &mut BTreeMap<String, Oid>,
) -> CliResult<()> {
    if let Some(peek) = reader.peek_line()
        && let Some(rest) = peek.trim().strip_prefix("from ")
    {
        reader.next_line();
        match resolve_committish(rest, marks, branch_tips)? {
            Some(oid) => {
                repo.refs_mut().update(refname, &oid, None)?;
                branch_tips.insert(refname.to_string(), oid);
            }
            None => {
                let _ = repo.refs_mut().delete(refname, None);
                branch_tips.remove(refname);
            }
        }
    } else {
        branch_tips.remove(refname);
    }
    Ok(())
}

fn import_tag(
    repo: &mut arks_repo::Repository,
    reader: &mut FastImportReader<'_>,
    name: &str,
    marks: &mut BTreeMap<u32, Oid>,
) -> CliResult<()> {
    let mark = parse_optional_mark(reader)?;
    skip_optional_original_oid(reader);
    let mut from: Option<Oid> = None;
    let mut tagger: Option<Signature> = None;
    while let Some(peek) = reader.peek_line() {
        let p = peek.trim();
        if let Some(rest) = p.strip_prefix("from ") {
            reader.next_line();
            from = resolve_committish(rest, marks, &BTreeMap::new())?;
        } else if p.starts_with("original-oid ") {
            reader.next_line();
        } else if let Some(rest) = p.strip_prefix("tagger ") {
            reader.next_line();
            tagger = Some(parse_signature_or_default(rest));
        } else {
            break;
        }
    }
    let msg = reader.read_data()?;
    let target = from.ok_or_else(|| CliError::Msg("fast-import: tag missing 'from'".into()))?;
    let target_type = match repo.get_object(&target)?.kind {
        ObjectKind::Commit => "commit",
        ObjectKind::Tree => "tree",
        ObjectKind::Blob => "blob",
        ObjectKind::Tag => "tag",
    };
    let short = name.strip_prefix("refs/tags/").unwrap_or(name);
    let mut payload = format!(
        "object {}\ntype {target_type}\ntag {short}\n",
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
    let full_ref = if name.starts_with("refs/tags/") {
        name.to_string()
    } else {
        format!("refs/tags/{short}")
    };
    repo.refs_mut().update(&full_ref, &oid, None)?;
    Ok(())
}

fn import_commit(
    repo: &mut arks_repo::Repository,
    reader: &mut FastImportReader<'_>,
    refname: &str,
    marks: &mut BTreeMap<u32, Oid>,
    branch_tips: &mut BTreeMap<String, Oid>,
) -> CliResult<()> {
    let mark = parse_optional_mark(reader)?;
    skip_optional_original_oid(reader);
    let mut author: Option<Signature> = None;
    let mut committer: Option<Signature> = None;
    while let Some(peek) = reader.peek_line() {
        let p = peek.trim();
        if let Some(rest) = p.strip_prefix("author ") {
            author = Some(parse_signature_or_default(rest));
            reader.next_line();
        } else if let Some(rest) = p.strip_prefix("committer ") {
            committer = Some(parse_signature_or_default(rest));
            reader.next_line();
        } else if p.starts_with("encoding ") || p.starts_with("original-oid ") {
            reader.next_line();
        } else {
            break;
        }
    }
    let msg = reader.read_data()?;

    let mut parents: Vec<Oid> = Vec::new();
    let mut has_explicit_from = false;
    while let Some(peek) = reader.peek_line() {
        let p = peek.trim();
        if let Some(rest) = p.strip_prefix("from ") {
            reader.next_line();
            has_explicit_from = true;
            if let Some(oid) = resolve_committish(rest, marks, branch_tips)? {
                parents.push(oid);
            }
        } else if let Some(rest) = p.strip_prefix("merge ") {
            reader.next_line();
            if let Some(oid) = resolve_committish(rest, marks, branch_tips)? {
                parents.push(oid);
            }
        } else {
            break;
        }
    }
    if !has_explicit_from {
        if let Some(prev) = branch_tips.get(refname) {
            parents.push(*prev);
        } else if let Ok(prev) = repo.refs().resolve(refname) {
            parents.push(prev);
        }
    }

    let mut tree_map: BTreeMap<String, (TreeMode, Oid)> = BTreeMap::new();
    if let Some(first_parent) = parents.first() {
        let pc = crate::cmd::log_format::read_commit(repo, first_parent)?;
        load_tree_map(repo, &pc.tree, "", &mut tree_map)?;
    }

    while let Some(peek) = reader.peek_line() {
        let p = peek.trim_end();
        if p == "deleteall" {
            reader.next_line();
            tree_map.clear();
        } else if let Some(rest) = p.strip_prefix("M ") {
            reader.next_line();
            apply_modify(repo, reader, rest, marks, &mut tree_map)?;
        } else if let Some(rest) = p.strip_prefix("D ") {
            reader.next_line();
            let (path, _) = parse_path_token(rest.trim_start())?;
            remove_path_or_prefix(&mut tree_map, &path);
        } else if let Some(rest) = p.strip_prefix("R ") {
            reader.next_line();
            let (src, rem) = parse_path_token(rest.trim_start())?;
            let (dst, _) = parse_path_token(rem.trim_start())?;
            rename_or_copy(&mut tree_map, &src, &dst, true);
        } else if let Some(rest) = p.strip_prefix("C ") {
            reader.next_line();
            let (src, rem) = parse_path_token(rest.trim_start())?;
            let (dst, _) = parse_path_token(rem.trim_start())?;
            rename_or_copy(&mut tree_map, &src, &dst, false);
        } else {
            break;
        }
    }

    let tree_oid = write_nested_tree(repo, tree_map)?;
    let committer_sig = committer.unwrap_or_else(default_signature);
    let author_sig = author.unwrap_or_else(|| committer_sig.clone());
    let commit = Commit {
        tree: tree_oid,
        parents,
        author: author_sig,
        committer: committer_sig,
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
    branch_tips.insert(refname.to_string(), oid);
    repo.refs_mut().update(refname, &oid, None)?;
    Ok(())
}

fn apply_modify(
    repo: &mut arks_repo::Repository,
    reader: &mut FastImportReader<'_>,
    rest: &str,
    marks: &BTreeMap<u32, Oid>,
    tree_map: &mut BTreeMap<String, (TreeMode, Oid)>,
) -> CliResult<()> {
    let trimmed = rest.trim_start();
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
        let data = reader.read_data()?;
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
