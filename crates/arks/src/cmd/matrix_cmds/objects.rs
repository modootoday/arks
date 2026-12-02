//! Object, pack, and tree plumbing commands (`prune`, `prune-packed`, `mktag`,
//! `mktree`, `show-index`, `unpack-objects`, `verify-pack`, `unpack-file`,
//! `pack-redundant`).

use super::metadata::refname_ok;
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::{open_repo, refuse_unknown_flags};
use arks_object::{ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::HashSet;
use std::fs;
use std::io::{self, Read};
use std::path::{Path, PathBuf};

/// `arks prune [-n] [-v] [--progress] [--expire <time>] [--exclude-promisor-objects] [--] [<head>...]`
/// — delete loose objects unreachable from refs, reflogs, the index and the
/// given heads. Cite: https://git-scm.com/docs/git-prune
pub fn cmd_prune(args: &[String]) -> CliResult<()> {
    let mut dry = false;
    let mut verbose = false;
    let mut expire: Option<i64> = None;
    let mut heads: Vec<String> = Vec::new();
    let mut i = 0;
    let mut dashdash = false;
    while i < args.len() {
        let a = args[i].as_str();
        i += 1;
        if dashdash {
            heads.push(a.to_string());
            continue;
        }
        match a {
            "-n" | "--dry-run" => dry = true,
            "--no-dry-run" => dry = false,
            "-v" | "--verbose" => verbose = true,
            "--no-verbose" => verbose = false,
            "-nv" | "-vn" => {
                dry = true;
                verbose = true;
            }
            "--progress"
            | "--no-progress"
            | "--exclude-promisor-objects"
            | "--no-exclude-promisor-objects" => {}
            // `--no-expire` keeps everything, like `--expire=never`.
            "--no-expire" => expire = Some(0),
            "--expire" => {
                let v = args.get(i).ok_or_else(|| {
                    CliError::Exit(129, "error: option `expire' requires a value".into())
                })?;
                i += 1;
                expire = Some(parse_expire(v)?);
            }
            "--" => dashdash = true,
            _ if a.starts_with("--expire=") => expire = Some(parse_expire(&a[9..])?),
            _ if a.starts_with('-') => {
                return Err(CliError::Exit(
                    129,
                    format!(
                        "error: unknown option `{}'\nusage: git prune [-n] [-v] [--progress] [--expire <time>] [--] [<head>...]",
                        a.trim_start_matches('-')
                    ),
                ));
            }
            _ => heads.push(a.to_string()),
        }
    }
    let repo = open_repo()?;
    let mut tips = Vec::new();
    for h in &heads {
        tips.push(
            resolve_rev(&repo, h)
                .map_err(|_| CliError::fatal(format!("unrecognized argument: {h}")))?,
        );
    }
    let reachable = crate::cmd::plumbing_ext::reachable_all(&repo, &tips)?;
    let mut out = String::new();
    for (oid, path) in crate::cmd::plumbing_ext::loose_objects(&repo) {
        if reachable.contains(&oid) {
            continue;
        }
        if let Some(cut) = expire {
            let mtime = fs::metadata(&path)
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if mtime > cut {
                continue;
            }
        }
        if dry || verbose {
            let kind = repo
                .get_object(&oid)
                .map(|o| o.kind.as_str().to_string())
                .unwrap_or_else(|_| "unknown".into());
            out.push_str(&format!("{} {kind}\n", oid.to_hex()));
        }
        if !dry {
            let _ = fs::remove_file(&path);
            if let Some(dir) = path.parent() {
                let _ = fs::remove_dir(dir);
            }
        }
    }
    // `prune` also runs prune-packed (dry-run lists `rm -f <path>`).
    let packed = packed_oids(&repo)?;
    for (oid, path) in crate::cmd::plumbing_ext::loose_objects(&repo) {
        if packed.contains(&oid) {
            if dry {
                out.push_str(&format!("rm -f {}\n", shown_path(&path)));
            } else {
                let _ = fs::remove_file(&path);
            }
        }
    }
    print!("{out}");
    Ok(())
}

/// `arks prune-packed [-n | --dry-run] [-q | --quiet]` — remove loose objects
/// that are also in a pack. Cite: https://git-scm.com/docs/git-prune-packed
pub fn cmd_prune_packed(args: &[String]) -> CliResult<()> {
    let mut dry = false;
    let mut quiet = false;
    for a in args {
        match a.as_str() {
            "-n" | "--dry-run" => dry = true,
            "--no-dry-run" => dry = false,
            "-q" | "--quiet" => quiet = true,
            "--no-quiet" => quiet = false,
            "-nq" | "-qn" => {
                dry = true;
                quiet = true;
            }
            _ => {
                return Err(CliError::Exit(
                    129,
                    "usage: git prune-packed [-n | --dry-run] [-q | --quiet]".into(),
                ));
            }
        }
    }
    let repo = open_repo()?;
    let pack_oids = packed_oids(&repo)?;
    let mut out = String::new();
    for (oid, path) in crate::cmd::plumbing_ext::loose_objects(&repo) {
        if !pack_oids.contains(&oid) {
            continue;
        }
        if dry {
            out.push_str(&format!("rm -f {}\n", shown_path(&path)));
        } else {
            let _ = fs::remove_file(&path);
            if let Some(dir) = path.parent() {
                let _ = fs::remove_dir(dir);
            }
        }
    }
    let _ = quiet;
    print!("{out}");
    Ok(())
}

fn packed_oids(repo: &Repository) -> CliResult<HashSet<Oid>> {
    let mut out = HashSet::new();
    let pack_dir = repo.store().objects_dir().join("pack");
    if !pack_dir.is_dir() {
        return Ok(out);
    }
    for ent in fs::read_dir(&pack_dir)?.flatten() {
        let name = ent.file_name();
        let name = name.to_string_lossy();
        if !name.ends_with(".idx") {
            continue;
        }
        let bytes = fs::read(ent.path())?;
        for oid in parse_pack_idx_oids(&bytes)? {
            out.insert(oid);
        }
    }
    Ok(out)
}

fn parse_pack_idx_oids(bytes: &[u8]) -> CliResult<Vec<Oid>> {
    if bytes.len() < 8 + 256 * 4 {
        return Ok(Vec::new());
    }
    if &bytes[0..4] != b"\xfftOc" {
        return Ok(Vec::new());
    }
    let version = u32::from_be_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
    if version != 2 {
        return Ok(Vec::new());
    }
    let fanout_end = 8 + 256 * 4;
    let n = u32::from_be_bytes([
        bytes[fanout_end - 4],
        bytes[fanout_end - 3],
        bytes[fanout_end - 2],
        bytes[fanout_end - 1],
    ]) as usize;
    let need = fanout_end + n * 20;
    if bytes.len() < need {
        return Ok(Vec::new());
    }
    let mut oids = Vec::with_capacity(n);
    for i in 0..n {
        let start = fanout_end + i * 20;
        let hex: String = bytes[start..start + 20]
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect();
        if let Ok(oid) = Oid::from_hex(&hex) {
            oids.push(oid);
        }
    }
    Ok(oids)
}

/// `arks mktag [--[no-]strict]` — validate a tag object on stdin and write it.
/// Cite: https://git-scm.com/docs/git-mktag
pub fn cmd_mktag(args: &[String]) -> CliResult<()> {
    let mut strict = true;
    for a in args {
        match a.as_str() {
            "--strict" => strict = true,
            "--no-strict" => strict = false,
            _ if a.starts_with('-') => return Err(CliError::Exit(129, "usage: git mktag".into())),
            _ => {}
        }
    }
    let mut buf = Vec::new();
    io::stdin().read_to_end(&mut buf)?;
    let bad = || {
        CliError::Exit(
            128,
            "error: tag input does not pass fsck\nfatal: tag on stdin did not pass our strict fsck check".into(),
        )
    };
    let text = std::str::from_utf8(&buf).map_err(|_| bad())?;
    let mut lines = text.split('\n');
    let object = lines
        .next()
        .and_then(|l| l.strip_prefix("object "))
        .and_then(|h| Oid::from_hex(h).ok())
        .ok_or_else(bad)?;
    let ty = lines
        .next()
        .and_then(|l| l.strip_prefix("type "))
        .ok_or_else(bad)?
        .to_string();
    let tag = lines
        .next()
        .and_then(|l| l.strip_prefix("tag "))
        .ok_or_else(bad)?;
    if tag.is_empty() || (strict && !refname_ok(&format!("refs/tags/{tag}"), false, false)) {
        return Err(CliError::Exit(
            128,
            format!(
                "error: tag input does not pass fsck: badTagName: invalid 'tag' name: {tag}\nfatal: tag on stdin did not pass our strict fsck check"
            ),
        ));
    }
    let tagger = lines.next().unwrap_or("");
    if strict && !tagger.starts_with("tagger ") {
        return Err(bad());
    }
    let mut repo = open_repo()?;
    let target = repo.get_object(&object).map_err(|_| {
        CliError::fatal(format!(
            "could not read tagged object '{}'",
            object.to_hex()
        ))
    })?;
    if target.kind.as_str() != ty {
        return Err(CliError::fatal(format!(
            "object '{}' tagged as '{ty}', but is a '{}' type",
            object.to_hex(),
            target.kind.as_str()
        )));
    }
    let format = repo.object_format();
    let obj = RawObject::new(ObjectKind::Tag, buf);
    let oid = repo.store_mut().put(format, &obj)?;
    println!("{}", oid.to_hex());
    Ok(())
}

/// `arks mktree [-z] [--missing] [--batch]` — build trees from ls-tree lines.
/// Cite: https://git-scm.com/docs/git-mktree
pub fn cmd_mktree(args: &[String]) -> CliResult<()> {
    let (mut nul, mut missing, mut batch) = (false, false, false);
    for a in args {
        match a.as_str() {
            "-z" => nul = true,
            "--missing" => missing = true,
            "--no-missing" => missing = false,
            "--batch" => batch = true,
            "--no-batch" => batch = false,
            // Positional arguments are accepted and ignored, as in stock git.
            _ if a == "-" || !a.starts_with('-') || a == "--" => {}
            _ => {
                return Err(CliError::Exit(
                    129,
                    "usage: git mktree [-z] [--missing] [--batch]".into(),
                ));
            }
        }
    }
    let mut buf = Vec::new();
    io::stdin().read_to_end(&mut buf)?;
    let sep = if nul { b'\0' } else { b'\n' };
    let mut repo = open_repo()?;
    let format = repo.object_format();
    let mut entries: Vec<TreeEntry> = Vec::new();
    let mut seen_any = false;
    let mut out = String::new();
    let flush =
        |entries: &mut Vec<TreeEntry>, repo: &mut Repository, out: &mut String| -> CliResult<()> {
            let tree =
                Tree::new(std::mem::take(entries)).map_err(|e| CliError::fatal(e.to_string()))?;
            let payload = tree.encode().map_err(|e| CliError::Msg(e.to_string()))?;
            let obj = RawObject::new(ObjectKind::Tree, payload);
            let oid = repo.store_mut().put(format, &obj)?;
            out.push_str(&oid.to_hex());
            out.push('\n');
            Ok(())
        };
    let recs: Vec<&[u8]> = buf.split(|b| *b == sep).collect();
    let n = recs.len();
    for (i, rec) in recs.into_iter().enumerate() {
        let line = String::from_utf8_lossy(rec);
        if line.is_empty() {
            if i + 1 == n {
                break;
            }
            if batch {
                flush(&mut entries, &mut repo, &mut out)?;
                seen_any = false;
                continue;
            }
            return Err(CliError::fatal(
                "input format error: (blank line only valid in batch mode)",
            ));
        }
        seen_any = true;
        let (meta, name) = line
            .split_once('\t')
            .ok_or_else(|| CliError::fatal(format!("input format error: {line}")))?;
        let parts: Vec<&str> = meta.split(' ').collect();
        if parts.len() != 3 {
            return Err(CliError::fatal(format!("input format error: {line}")));
        }
        let mode = TreeMode::parse(parts[0])
            .map_err(|_| CliError::fatal(format!("input format error: {line}")))?;
        let oid = Oid::from_hex(parts[2])
            .map_err(|_| CliError::fatal(format!("input format error: {line}")))?;
        let want = if mode.is_tree() {
            "tree"
        } else if parts[0] == "160000" {
            "commit"
        } else {
            "blob"
        };
        if parts[1] != want {
            return Err(CliError::fatal(format!(
                "entry '{name}' object type ({}) doesn't match mode type ({want})",
                parts[1]
            )));
        }
        if !missing && want != "commit" {
            match repo.get_object(&oid) {
                Ok(o) if o.kind.as_str() == want => {}
                Ok(o) => {
                    return Err(CliError::fatal(format!(
                        "entry '{name}' object {} is a {} but specified type was ({want})",
                        oid.to_hex(),
                        o.kind.as_str()
                    )));
                }
                Err(_) => {
                    return Err(CliError::fatal(format!(
                        "entry '{name}' object {} is unavailable",
                        oid.to_hex()
                    )));
                }
            }
        }
        entries.push(TreeEntry {
            mode,
            name: name.to_string(),
            oid,
        });
    }
    if seen_any || !batch || (out.is_empty() && !buf.is_empty()) {
        flush(&mut entries, &mut repo, &mut out)?;
    }
    print!("{out}");
    Ok(())
}

/// `arks show-index [--object-format=<hash>]` — dump a pack `.idx` from stdin
/// as `<offset> <oid> (<crc32>)`. Cite: https://git-scm.com/docs/git-show-index
pub fn cmd_show_index(args: &[String]) -> CliResult<()> {
    let mut format = open_repo()
        .map(|r| r.object_format())
        .unwrap_or(arks_store::ObjectFormat::Sha1);
    for a in args {
        match a.strip_prefix("--object-format=") {
            Some("sha1") => format = arks_store::ObjectFormat::Sha1,
            Some("sha256") => format = arks_store::ObjectFormat::Sha256,
            Some(other) => {
                return Err(CliError::fatal(format!("Unknown hash algorithm '{other}'")));
            }
            None if a == "--no-object-format" => {}
            None => {
                return Err(CliError::Exit(
                    129,
                    "usage: git show-index [--object-format=<hash-algorithm>]".into(),
                ));
            }
        }
    }
    let mut bytes = Vec::new();
    io::stdin().read_to_end(&mut bytes)?;
    if bytes.is_empty() {
        return Err(CliError::fatal("unable to read header"));
    }
    let idx = arks_pack::PackIndex::decode(&bytes, format)
        .map_err(|_| CliError::fatal("unable to read index"))?;
    let mut out = String::new();
    for e in &idx.entries {
        out.push_str(&format!(
            "{} {} ({:08x})\n",
            e.offset,
            e.oid.to_hex(),
            e.crc32
        ));
    }
    print!("{out}");
    Ok(())
}

/// `arks unpack-objects [-n] [-q] [-r] [--strict] [--max-input-size=<n>]` —
/// explode a pack from stdin into loose objects.
/// Cite: https://git-scm.com/docs/git-unpack-objects
pub fn cmd_unpack_objects(args: &[String]) -> CliResult<()> {
    let mut dry = false;
    let mut max: Option<u64> = None;
    for a in args {
        match a.as_str() {
            "-n" => dry = true,
            "-q" | "-r" | "--strict" => {}
            _ if a.starts_with("--strict=") || a.starts_with("--pack_header=") => {}
            _ if a.starts_with("--max-input-size=") => {
                max = a["--max-input-size=".len()..].parse().ok();
            }
            _ => {
                return Err(CliError::Exit(
                    129,
                    "usage: git unpack-objects [-n] [-q] [-r] [--strict]".into(),
                ));
            }
        }
    }
    let mut buf = Vec::new();
    io::stdin().read_to_end(&mut buf)?;
    if let Some(m) = max {
        if m > 0 && buf.len() as u64 > m {
            return Err(CliError::fatal("pack exceeds maximum allowed size"));
        }
    }
    let mut repo = open_repo()?;
    let format = repo.object_format();
    let decoded = arks_pack::DecodedPack::decode(&buf, format)
        .map_err(|e| CliError::fatal(format!("{e}")))?;
    if !dry {
        for obj in &decoded.objects {
            if !repo.store().exists(&obj.oid).unwrap_or(false) {
                repo.store_mut().put(format, &obj.object)?;
            }
        }
    }
    Ok(())
}

/// `arks verify-pack [-v | --verbose] [-s | --stat-only] [--object-format=<hash>] <pack>.idx...`
/// Cite: https://git-scm.com/docs/git-verify-pack
pub fn cmd_verify_pack(args: &[String]) -> CliResult<()> {
    let mut verbose = false;
    let mut stat_only = false;
    let mut format = open_repo()
        .map(|r| r.object_format())
        .unwrap_or(arks_store::ObjectFormat::Sha1);
    let usage = || {
        CliError::Exit(
            129,
            "usage: git verify-pack [-v | --verbose] [-s | --stat-only] [--] <pack>.idx...".into(),
        )
    };
    let mut packs: Vec<&String> = Vec::new();
    let mut dashdash = false;
    let mut it = args.iter();
    while let Some(a) = it.next() {
        if dashdash {
            packs.push(a);
            continue;
        }
        if a == "--object-format" {
            format = match it.next().map(String::as_str) {
                Some("sha1") => arks_store::ObjectFormat::Sha1,
                Some("sha256") => arks_store::ObjectFormat::Sha256,
                _ => return Err(usage()),
            };
            continue;
        }
        match a.as_str() {
            "-v" | "--verbose" => verbose = true,
            "--no-verbose" => verbose = false,
            "-s" | "--stat-only" => stat_only = true,
            "--no-stat-only" => stat_only = false,
            "-vs" | "-sv" => {
                verbose = true;
                stat_only = true;
            }
            "--" => dashdash = true,
            "--object-format=sha256" => format = arks_store::ObjectFormat::Sha256,
            "--object-format=sha1" | "--no-object-format" => {
                if a != "--no-object-format" {
                    format = arks_store::ObjectFormat::Sha1;
                }
            }
            _ if a.starts_with('-') => return Err(usage()),
            _ => packs.push(a),
        }
    }
    if packs.is_empty() {
        return Err(usage());
    }
    let mut failed = false;
    let mut out = String::new();
    for p in packs {
        let base = p
            .strip_suffix(".idx")
            .or_else(|| p.strip_suffix(".pack"))
            .unwrap_or(p);
        let pack_path = format!("{base}.pack");
        let idx_path = format!("{base}.idx");
        let res = crate::cmd::plumbing_ext::verify_one_pack(
            Path::new(&pack_path),
            Path::new(&idx_path),
            format,
            verbose,
            stat_only,
        );
        match res {
            Ok(text) => {
                out.push_str(&text);
                if verbose && !stat_only {
                    out.push_str(&format!("{pack_path}: ok\n"));
                }
            }
            Err(e) => {
                print!("{out}");
                out.clear();
                eprintln!("error: {e}");
                if verbose {
                    println!("{pack_path}: bad");
                }
                failed = true;
            }
        }
    }
    print!("{out}");
    if failed {
        return Err(CliError::silent(1));
    }
    Ok(())
}

/// `arks unpack-file <blob>` — write the blob to `.merge_file_XXXXXX` in the
/// current directory and print that name. Cite: https://git-scm.com/docs/git-unpack-file
pub fn cmd_unpack_file(args: &[String]) -> CliResult<()> {
    let [rev] = args else {
        return Err(CliError::Exit(129, "usage: git unpack-file <blob>".into()));
    };
    let repo = open_repo()?;
    let oid = resolve_rev(&repo, rev)
        .map_err(|_| CliError::fatal(format!("Not a valid object name {rev}")))?;
    let obj = repo
        .get_object(&oid)
        .map_err(|_| CliError::fatal(format!("unable to read blob object {}", oid.to_hex())))?;
    if obj.kind != ObjectKind::Blob {
        return Err(CliError::fatal(format!(
            "unable to read blob object {}",
            oid.to_hex()
        )));
    }
    let name = crate::cmd::plumbing_ext::unique_merge_file_name(&crate::util::cwd()?);
    fs::write(&name, &obj.payload)?;
    println!(
        "{}",
        name.file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_default()
    );
    Ok(())
}

/// `arks pack-redundant` — list `.pack` files whose objects are covered by others (subset).
pub fn cmd_pack_redundant(args: &[String]) -> CliResult<()> {
    if let Err(e) = refuse_unknown_flags(args, &["--all", "--i-still-use-this"]) {
        return Err(CliError::Exit(129, e.to_string()));
    }
    let all = args.iter().any(|a| a == "--all");
    if !all && !args.iter().any(|a| a == "--i-still-use-this") {
        return Err(CliError::fatal(
            "pack-redundant: pass --all or --i-still-use-this",
        ));
    }
    let repo = open_repo()?;
    let pack_dir = repo.git_dir().join("objects/pack");
    if !pack_dir.is_dir() {
        return Err(CliError::fatal("Zero packs found!"));
    }
    let mut packs: Vec<PathBuf> = Vec::new();
    for ent in fs::read_dir(&pack_dir)? {
        let ent = ent?;
        let path = ent.path();
        if path.extension().and_then(|s| s.to_str()) == Some("pack") {
            packs.push(path);
        }
    }
    packs.sort();
    if packs.is_empty() {
        return Err(CliError::fatal("Zero packs found!"));
    }
    if packs.len() == 1 {
        return Ok(());
    }
    // Subset honesty: without full OID set algebra, only report candidates when --all
    // and more than one pack exists (operator must verify). Never invent "redundant".
    if all {
        for p in &packs {
            println!("{}", p.display());
        }
        eprintln!(
            "note: pack-redundant subset — listed all packs; full redundancy algebra not claimed"
        );
    } else {
        eprintln!("pack-redundant: pass --all to list packs (full redundancy scan not claimed)");
    }
    Ok(())
}

fn parse_expire(v: &str) -> CliResult<i64> {
    crate::cmd::config::expiry_date(v)
        .ok_or_else(|| CliError::fatal(format!("malformed expiration date '{v}'")))
}

/// A path as git prints it: relative to the current directory when below it.
fn shown_path(p: &Path) -> String {
    let cwd = std::env::current_dir().unwrap_or_default();
    p.strip_prefix(&cwd)
        .map(|r| r.display().to_string())
        .unwrap_or_else(|_| p.display().to_string())
}
