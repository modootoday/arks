//! `pack-refs`: loose refs move into `packed-refs`.
//!
//! Primary: git-pack-refs(1), <https://git-scm.com/docs/git-pack-refs>.

use crate::cmd::inspect::tag_header;
use crate::cmd::opt_parse::{self, OptDef, Takes::*, o};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_object::ObjectKind;
use arks_oid::Oid;
use arks_refs::RefsError;
use std::fs;
use std::path::{Path, PathBuf};

/// `arks pack-refs [--all] [--no-prune] [--include <pattern>] [--exclude <pattern>]`.
/// Without `--all` (or `--include`) only tags are packed; refs already packed
/// stay packed. Loose copies are removed unless `--no-prune`.
pub fn cmd_pack_refs(args: &[String]) -> CliResult<()> {
    const SPEC: &[OptDef] = &[
        o("all", ' ', No, true),
        o("prune", ' ', No, true),
        o("include", ' ', Req, true),
        o("exclude", ' ', Req, true),
    ];
    let items = opt_parse::parse("pack-refs", args, SPEC, opt_parse::Mode::default())?;
    if !items.operands().is_empty() {
        return Err(CliError::Exit(
            129,
            "usage: git pack-refs [--all] [--no-prune] [--include <pattern>] [--exclude <pattern>]"
                .into(),
        ));
    }
    let all = items.on("all");
    let prune = items.flag("prune").unwrap_or(true);
    let (mut includes, excludes) = (items.values("include"), items.values("exclude"));
    if includes.is_empty() {
        includes.push("refs/tags/*".into());
    }
    let mut repo = open_repo()?;
    if repo.refs().is_reftable() {
        // As git: 255 when another process is joining one of the tables.
        return match repo.refs_mut().pack_refs_all() {
            Err(why @ RefsError::NotJoined(_)) => Err(CliError::Exit(255, format!("error: {why}"))),
            // git says nothing here.
            Err(RefsError::Unreadable { code, .. }) => Err(CliError::silent(code)),
            other => Ok(other.map(|_| ())?),
        };
    }
    // REF-012 (M20 Cx-3): pack-refs rewrites packed-refs under one exclusive lock.
    let packed_path = repo.common_dir().join("packed-refs");
    let lock = repo.common_dir().join("packed-refs.lock");
    let mut lock_file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
        .map_err(|_| {
            CliError::fatal(format!(
                "Unable to create '{}': File exists. (REF-012 — packed-refs.lock held)",
                lock.display()
            ))
        })?;
    let result = (|| -> CliResult<()> {
        let mut packed = read_packed_refs(&packed_path)?;
        // The other commands cannot read a file with a name that is not UTF-8
        // and find a ref only while it is loose.
        let prune = prune && packed.keys().all(|name| std::str::from_utf8(name).is_ok());
        let loose = loose_refs(repo.common_dir());
        let matches = |pats: &[String], name: &str| {
            pats.iter()
                .any(|pat| crate::cmd::ignore::wildmatch(pat.as_bytes(), name.as_bytes()))
        };
        let mut pruned = Vec::new();
        for (name, oid, path) in loose {
            let per_worktree = ["refs/bisect/", "refs/worktree/", "refs/rewritten/"]
                .iter()
                .any(|p| name.starts_with(p));
            if per_worktree || matches(&excludes, &name) || !(all || matches(&includes, &name)) {
                continue;
            }
            packed.insert(name.clone().into_bytes(), oid);
            pruned.push((name, oid, path));
        }
        let mut body = b"# pack-refs with: peeled fully-peeled sorted \n".to_vec();
        for (name, oid) in &packed {
            body.extend_from_slice(oid.to_hex().as_bytes());
            body.push(b' ');
            body.extend_from_slice(name);
            body.push(b'\n');
            let mut cur = *oid;
            let mut peeled = None;
            while let Ok(obj) = repo.get_object(&cur) {
                if obj.kind != ObjectKind::Tag {
                    break;
                }
                match tag_header(&obj.payload).0 {
                    Some(t) => {
                        cur = t;
                        peeled = Some(t);
                    }
                    None => break,
                }
            }
            if let Some(p) = peeled {
                body.extend_from_slice(format!("^{}\n", p.to_hex()).as_bytes());
            }
        }
        use std::io::Write;
        lock_file.write_all(&body)?;
        lock_file.sync_all()?;
        fs::rename(&lock, &packed_path)?;
        if prune {
            let written = read_packed_refs(&packed_path)?;
            for (name, oid, path) in pruned {
                if written.get(name.as_bytes()) == Some(&oid) {
                    prune_loose_ref(&path, oid);
                }
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&lock);
    }
    result
}

/// The loose refs under the shared `refs/` tree that can be packed: name,
/// value and file. A symbolic ref stays loose, and so does a name that is not
/// UTF-8 or not valid.
fn loose_refs(root: &Path) -> Vec<(String, Oid, PathBuf)> {
    let mut loose = Vec::new();
    let mut stack = vec![root.join("refs")];
    while let Some(dir) = stack.pop() {
        let Ok(rd) = fs::read_dir(&dir) else { continue };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
                continue;
            }
            let Ok(rel) = p.strip_prefix(root) else {
                continue;
            };
            let Some(name) = rel.to_str() else {
                continue;
            };
            let name = if cfg!(windows) {
                name.replace('\\', "/")
            } else {
                name.to_string()
            };
            if !arks_refs::is_valid_refname(&name) {
                continue;
            }
            let Ok(text) = fs::read_to_string(&p) else {
                continue;
            };
            if let Ok(o) = Oid::from_hex(text.trim()) {
                loose.push((name, o, p));
            }
        }
    }
    loose
}

/// Remove the loose copy of a packed ref while its value is still `oid`. The
/// lock of the ref keeps writers out; a ref that is locked stays loose.
fn prune_loose_ref(path: &Path, oid: Oid) {
    let lock = arks_refs::ref_lock_path(path);
    let Ok(held) = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&lock)
    else {
        return;
    };
    if fs::read_to_string(path).is_ok_and(|text| Oid::from_hex(text.trim()).ok() == Some(oid)) {
        let _ = fs::remove_file(path);
    }
    drop(held);
    let _ = fs::remove_file(&lock);
}

/// The refs in `packed-refs` by name, as bytes: a name need not be UTF-8. The
/// file is about to be written again, so anything in it that is not
/// understood is an error and never dropped. Git refuses the same: an empty
/// line, a last line without a line break, a carriage return.
fn read_packed_refs(path: &Path) -> CliResult<std::collections::BTreeMap<Vec<u8>, Oid>> {
    let mut packed = std::collections::BTreeMap::new();
    let text = match fs::read(path) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(packed),
        Err(e) => {
            return Err(CliError::fatal(format!(
                "cannot read '{}': {e}",
                path.display()
            )));
        }
    };
    for full in text.split_inclusive(|&b| b == b'\n') {
        let entry = full.strip_suffix(b"\n").and_then(|line| {
            if line.starts_with(b"#") || line.starts_with(b"^") {
                return Some(None);
            }
            let space = line.iter().position(|&b| b == b' ')?;
            let (hex, name) = (&line[..space], &line[space + 1..]);
            let oid = Oid::from_hex(std::str::from_utf8(hex).ok()?).ok()?;
            let plain = !name.is_empty() && !name.iter().any(u8::is_ascii_control);
            plain.then(|| Some((name.to_vec(), oid)))
        });
        match entry {
            Some(Some((name, oid))) => {
                packed.insert(name, oid);
            }
            Some(None) => {}
            None => {
                return Err(CliError::fatal(format!(
                    "unexpected line in '{}': {:?}",
                    path.display(),
                    String::from_utf8_lossy(full)
                )));
            }
        }
    }
    Ok(packed)
}
