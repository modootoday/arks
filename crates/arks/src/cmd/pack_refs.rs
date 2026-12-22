//! `pack-refs`: loose refs move into `packed-refs`.
//!
//! Primary: git-pack-refs(1), <https://git-scm.com/docs/git-pack-refs>.

use crate::cmd::inspect::tag_header;
use crate::cmd::opt_parse::{self, OptDef, Takes::*, o};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_object::ObjectKind;
use arks_oid::Oid;
use std::fs;
use std::path::PathBuf;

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
        let _ = repo.refs_mut().pack_refs_all()?;
        return Ok(());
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
        let mut packed: std::collections::BTreeMap<String, Oid> = Default::default();
        if let Ok(text) = fs::read_to_string(&packed_path) {
            for line in text.lines() {
                if line.starts_with('#') || line.starts_with('^') {
                    continue;
                }
                if let Some((hex, name)) = line.split_once(' ')
                    && let Ok(o) = Oid::from_hex(hex)
                {
                    packed.insert(name.to_string(), o);
                }
            }
        }
        // Loose refs under the shared refs/ tree (symbolic refs stay loose).
        let mut loose: Vec<(String, Oid, PathBuf)> = Vec::new();
        let root = repo.common_dir().to_path_buf();
        let mut stack = vec![root.join("refs")];
        while let Some(dir) = stack.pop() {
            let Ok(rd) = fs::read_dir(&dir) else { continue };
            for e in rd.flatten() {
                let p = e.path();
                if p.is_dir() {
                    stack.push(p);
                    continue;
                }
                let Ok(rel) = p.strip_prefix(&root) else {
                    continue;
                };
                let name = rel.to_string_lossy().replace('\\', "/");
                if name.ends_with(".lock") {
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
            packed.insert(name, oid);
            pruned.push(path);
        }
        let mut body = String::from("# pack-refs with: peeled fully-peeled sorted \n");
        for (name, oid) in &packed {
            body.push_str(&format!("{} {name}\n", oid.to_hex()));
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
                body.push_str(&format!("^{}\n", p.to_hex()));
            }
        }
        use std::io::Write;
        lock_file.write_all(body.as_bytes())?;
        lock_file.sync_all()?;
        fs::rename(&lock, &packed_path)?;
        if prune {
            for p in pruned {
                let _ = fs::remove_file(p);
            }
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&lock);
    }
    result
}
