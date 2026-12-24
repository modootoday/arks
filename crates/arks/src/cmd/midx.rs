//! `multi-pack-index` — write, verify, expire and repack with a MIDX.
//!
//! The file lists the packs (PNAM), every object once (OIDF, OIDL) with its
//! pack and offset (OOFF, LOFF) and, with `--bitmap`, the pseudo-pack order
//! (RIDX) plus `multi-pack-index-<checksum>.bitmap`.
//! Cite: <https://git-scm.com/docs/git-multi-pack-index>,
//! <https://git-scm.com/docs/gitformat-pack> (multi-pack-index files).

use crate::cmd::opt_parse::{Mode, OptDef, Takes::*, o, parse};
use crate::cmd::plumbing_ext::flush_setting;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_hash::ObjectFormat;
use arks_oid::Oid;
use arks_pack::PackIndex;
use arks_repo::Repository;
use arks_store::pack_files::{PackContent, TempFile, place_pack, place_whole, remove_pack};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::{self, BufRead};
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: git multi-pack-index [<options>] write [--preferred-pack=<pack>][--refs-snapshot=<path>]
   or: git multi-pack-index [<options>] verify
   or: git multi-pack-index [<options>] expire
   or: git multi-pack-index [<options>] repack [--batch-size=<size>]

    --object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
";

const LARGE: u32 = 0x8000_0000;

const OBJDIR_HELP: &str = "    --object-dir <directory>
                          object directory containing set of packfile and pack-index pairs
";

/// The usage block of one subcommand (`-h` and argument errors).
fn sub_usage(sub: &str) -> String {
    let (line, extra) = match sub {
        "write" => (
            "write [--preferred-pack=<pack>][--refs-snapshot=<path>]",
            "    --preferred-pack <preferred-pack>
                          pack for reuse when computing a multi-pack bitmap
    --bitmap              write multi-pack bitmap
    --progress            force progress reporting
    --stdin-packs         write multi-pack index containing only given indexes
    --refs-snapshot <file>
                          refs snapshot for selecting bitmap commits
",
        ),
        "repack" => (
            "repack [--batch-size=<size>]",
            "    --batch-size <n>      during repack, collect pack-files of smaller size into a batch that is larger than this size
    --progress            force progress reporting
",
        ),
        other => (
            if other == "verify" { "verify" } else { "expire" },
            "    --progress            force progress reporting
",
        ),
    };
    format!("usage: git multi-pack-index [<options>] {line}\n\n{OBJDIR_HELP}{extra}")
}

/// `<n>[kmg]` byte counts.
fn parse_size(v: &str) -> Option<u64> {
    let (num, mul) = match v.chars().last()? {
        'k' | 'K' => (&v[..v.len() - 1], 1024),
        'm' | 'M' => (&v[..v.len() - 1], 1024 * 1024),
        'g' | 'G' => (&v[..v.len() - 1], 1024 * 1024 * 1024),
        _ => (v, 1),
    };
    num.parse::<u64>().ok().map(|n| n * mul)
}

fn usage_err(prefix: &str) -> CliError {
    CliError::Exit(129, format!("{prefix}{USAGE}"))
}

fn object_dir(repo: &Repository, dir: Option<&str>) -> CliResult<PathBuf> {
    match dir {
        None => Ok(repo.common_dir().join("objects")),
        Some(d) => {
            let p = PathBuf::from(d);
            let full = if p.is_absolute() {
                p
            } else {
                std::env::current_dir()?.join(p)
            };
            if !full.is_dir() {
                return Err(CliError::fatal(format!(
                    "could not find object directory matching {}",
                    full.display()
                )));
            }
            Ok(full)
        }
    }
}

pub fn cmd_multi_pack_index(args: &[String]) -> CliResult<()> {
    let mut obj_dir: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if a == "-h" {
            print!("{USAGE}");
            println!();
            return Err(CliError::silent(129));
        }
        if let Some(v) = a.strip_prefix("--object-dir=") {
            obj_dir = Some(v.to_string());
        } else if a == "--object-dir" {
            i += 1;
            obj_dir = Some(args.get(i).cloned().ok_or_else(|| {
                CliError::Exit(129, "error: option `object-dir' requires a value".into())
            })?);
        } else if a == "--no-object-dir" {
            obj_dir = None;
        } else if a == "--progress" || a == "--no-progress" {
        } else if a.starts_with('-') {
            return Err(usage_err(&format!(
                "error: unknown option `{}'\n",
                a.trim_start_matches('-')
            )));
        } else {
            break;
        }
        i += 1;
    }
    let Some(sub) = args.get(i) else {
        return Err(usage_err("error: need a subcommand\n"));
    };
    let rest = &args[i + 1..];
    if rest.len() == 1
        && rest[0] == "-h"
        && matches!(sub.as_str(), "write" | "verify" | "expire" | "repack")
    {
        println!("{}", sub_usage(sub));
        return Err(CliError::silent(129));
    }
    let repo = open_repo()?;
    let defs: &[OptDef] = match sub.as_str() {
        "write" => &[
            o("object-dir", ' ', Req, true),
            o("preferred-pack", ' ', Req, true),
            o("bitmap", ' ', No, true),
            o("progress", ' ', No, true),
            o("stdin-packs", ' ', No, true),
            o("refs-snapshot", ' ', Req, true),
        ],
        "verify" | "expire" => &[
            o("object-dir", ' ', Req, true),
            o("progress", ' ', No, true),
        ],
        "repack" => &[
            o("object-dir", ' ', Req, true),
            o("batch-size", ' ', Req, false),
            o("progress", ' ', No, true),
        ],
        other => {
            return Err(usage_err(&format!(
                "error: unknown subcommand: `{other}'\n"
            )));
        }
    };
    let p = parse("multi-pack-index", rest, defs, Mode::default())?;
    if !p.args().is_empty() {
        return Err(CliError::Exit(129, sub_usage(sub)));
    }
    let dir = object_dir(&repo, p.value("object-dir").or(obj_dir).as_deref())?;
    match sub.as_str() {
        "write" => {
            let only: Option<Vec<String>> = if p.on("stdin-packs") {
                let mut v = Vec::new();
                for line in io::stdin().lock().lines() {
                    let line = line?;
                    let l = line.trim();
                    if !l.is_empty() {
                        v.push(l.to_string());
                    }
                }
                Some(v)
            } else {
                None
            };
            write(
                &repo,
                &dir,
                only.as_deref(),
                p.value("preferred-pack").as_deref(),
                p.on("bitmap"),
            )
        }
        "verify" => verify(&repo, &dir),
        "expire" => expire(&repo, &dir),
        _ => {
            let batch = match p.value("batch-size") {
                None => 0,
                Some(v) => parse_size(&v).ok_or_else(|| {
                    CliError::Exit(129, "error: option `batch-size' expects a non-negative integer value with an optional k/m/g suffix".into())
                })?,
            };
            repack(&repo, &dir, batch)
        }
    }
}

struct Pack {
    /// `pack-<hash>.idx`
    name: String,
    index: PackIndex,
    mtime: u64,
    size: u64,
    keep: bool,
}

fn idx_name(n: &str) -> String {
    let base = n
        .strip_suffix(".idx")
        .or_else(|| n.strip_suffix(".pack"))
        .unwrap_or(n);
    format!("{base}.idx")
}

fn load_packs(repo: &Repository, dir: &Path) -> Vec<Pack> {
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(dir.join("pack")) else {
        return out;
    };
    for e in rd.flatten() {
        let path = e.path();
        if path.extension().is_none_or(|x| x != "idx") || !path.with_extension("pack").is_file() {
            continue;
        }
        let Ok(bytes) = fs::read(&path) else { continue };
        let Ok(index) = PackIndex::decode(&bytes, repo.object_format()) else {
            continue;
        };
        let meta = fs::metadata(path.with_extension("pack")).ok();
        out.push(Pack {
            name: e.file_name().to_string_lossy().into_owned(),
            index,
            mtime: meta
                .as_ref()
                .and_then(|m| m.modified().ok())
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map_or(0, |d| d.as_secs()),
            size: meta.map_or(0, |m| m.len()),
            keep: path.with_extension("keep").is_file(),
        });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    out
}

fn hash_id(f: ObjectFormat) -> u8 {
    match f {
        ObjectFormat::Sha1 => 1,
        ObjectFormat::Sha256 => 2,
    }
}

/// Objects of the MIDX: (oid, pack index, offset), sorted by oid.
fn select(packs: &[Pack], preferred: Option<usize>) -> Vec<(Oid, u32, u64)> {
    // Preferred pack first, then newer packs.
    let mut rank: Vec<usize> = (0..packs.len()).collect();
    rank.sort_by(|a, b| {
        (Some(*b) == preferred)
            .cmp(&(Some(*a) == preferred))
            .then(packs[*b].mtime.cmp(&packs[*a].mtime))
            .then(a.cmp(b))
    });
    let mut chosen: HashMap<Vec<u8>, (Oid, u32, u64)> = HashMap::new();
    for &pi in &rank {
        for e in &packs[pi].index.entries {
            chosen
                .entry(e.oid.as_bytes().to_vec())
                .or_insert((e.oid, pi as u32, e.offset));
        }
    }
    let mut v: Vec<(Oid, u32, u64)> = chosen.into_values().collect();
    v.sort_by(|a, b| a.0.as_bytes().cmp(b.0.as_bytes()));
    v
}

pub(crate) fn write(
    repo: &Repository,
    dir: &Path,
    only: Option<&[String]>,
    preferred: Option<&str>,
    bitmap: bool,
) -> CliResult<()> {
    let mut packs = load_packs(repo, dir);
    if let Some(list) = only {
        let want: HashSet<String> = list.iter().map(|n| idx_name(n)).collect();
        packs.retain(|p| want.contains(&p.name));
    }
    if packs.is_empty() {
        return Err(CliError::Exit(1, "error: no pack files to index.".into()));
    }
    let pref = match preferred {
        None => None,
        Some(n) => {
            let i = packs.iter().position(|p| p.name == idx_name(n));
            if i.is_none() {
                eprintln!("warning: unknown preferred pack: '{n}'");
            }
            i
        }
    };
    let format = repo.object_format();
    let objects = select(&packs, pref);
    let mut chunks: Vec<([u8; 4], Vec<u8>)> = Vec::new();
    let mut pnam = Vec::new();
    for p in &packs {
        pnam.extend_from_slice(p.name.as_bytes());
        pnam.push(0);
    }
    while pnam.len() % 4 != 0 {
        pnam.push(0);
    }
    chunks.push((*b"PNAM", pnam));
    let mut fan = vec![0u8; 1024];
    let mut counts = [0u32; 256];
    for (o, _, _) in &objects {
        counts[o.as_bytes()[0] as usize] += 1;
    }
    let mut acc = 0u32;
    for (i, c) in counts.iter().enumerate() {
        acc += c;
        fan[i * 4..i * 4 + 4].copy_from_slice(&acc.to_be_bytes());
    }
    chunks.push((*b"OIDF", fan));
    chunks.push((
        *b"OIDL",
        objects
            .iter()
            .flat_map(|(o, _, _)| o.as_bytes().to_vec())
            .collect(),
    ));
    let mut ooff = Vec::new();
    let mut loff = Vec::new();
    for (_, pi, off) in &objects {
        ooff.extend_from_slice(&pi.to_be_bytes());
        if *off >= u64::from(LARGE) {
            let i = (loff.len() / 8) as u32;
            loff.extend_from_slice(&off.to_be_bytes());
            ooff.extend_from_slice(&(LARGE | i).to_be_bytes());
        } else {
            ooff.extend_from_slice(&(*off as u32).to_be_bytes());
        }
    }
    chunks.push((*b"OOFF", ooff));
    if !loff.is_empty() {
        chunks.push((*b"LOFF", loff));
    }
    // Pseudo-pack order: preferred pack first, then pack order, then offset.
    let pref_id = pref.map(|p| p as u32);
    let mut pseudo: Vec<usize> = (0..objects.len()).collect();
    pseudo.sort_by_key(|i| {
        let (_, pi, off) = objects[*i];
        (Some(pi) != pref_id, pi, off)
    });
    if bitmap {
        let ridx: Vec<u8> = pseudo
            .iter()
            .flat_map(|i| (*i as u32).to_be_bytes())
            .collect();
        chunks.push((*b"RIDX", ridx));
    }
    let mut out = Vec::new();
    out.extend_from_slice(b"MIDX");
    out.push(1);
    out.push(hash_id(format));
    out.push(chunks.len() as u8);
    out.push(0);
    out.extend_from_slice(&(packs.len() as u32).to_be_bytes());
    let mut off = (12 + (chunks.len() + 1) * 12) as u64;
    for (id, body) in &chunks {
        out.extend_from_slice(id);
        out.extend_from_slice(&off.to_be_bytes());
        off += body.len() as u64;
    }
    out.extend_from_slice(&[0; 4]);
    out.extend_from_slice(&off.to_be_bytes());
    for (_, body) in &chunks {
        out.extend_from_slice(body);
    }
    arks_pack::trailer(&mut out, format);
    let checksum = out[out.len() - format.digest_len()..].to_vec();
    let pack_dir = dir.join("pack");
    let flush = flush_setting(Some(repo.common_dir())).metadata;
    // The bitmap first: its name says to which index it belongs.
    let mut own_bitmap = String::new();
    if bitmap {
        let mut order = Vec::with_capacity(pseudo.len());
        for &i in &pseudo {
            let oid = objects[i].0;
            let kind = repo.get_object(&oid).map(|o| o.kind)?;
            order.push((oid, kind, i));
        }
        let bytes = crate::cmd::pack_bitmap::encode_ordered(repo, &order, &checksum)?;
        let hex: String = checksum.iter().map(|b| format!("{b:02x}")).collect();
        own_bitmap = format!("multi-pack-index-{hex}.bitmap");
        place_whole(&pack_dir.join(&own_bitmap), "bitmap", &bytes, flush)?;
    }
    place_whole(&pack_dir.join("multi-pack-index"), "midx", &out, flush)?;
    // Old bitmaps belong to the old MIDX.
    for e in fs::read_dir(&pack_dir)?.flatten() {
        let n = e.file_name().to_string_lossy().into_owned();
        if n.starts_with("multi-pack-index-") && n != own_bitmap {
            let _ = fs::remove_file(e.path());
        }
    }
    Ok(())
}

fn open_midx(repo: &Repository, dir: &Path) -> Result<Option<arks_pack::MultiPackIndex>, String> {
    let path = dir.join("pack/multi-pack-index");
    if !path.is_file() {
        return Ok(None);
    }
    arks_pack::MultiPackIndex::open(&path, repo.object_format())
        .map(Some)
        .map_err(|e| e.to_string())
}

fn verify(repo: &Repository, dir: &Path) -> CliResult<()> {
    let midx = match open_midx(repo, dir) {
        Ok(Some(m)) => m,
        Ok(None) => return Ok(()),
        Err(e) => return Err(CliError::Exit(1, format!("error: {e}"))),
    };
    let mut errs = Vec::new();
    if let Err(e) = midx.verify_sorted_and_bounds() {
        errs.push(e.to_string());
    }
    let packs = load_packs(repo, dir);
    let by_name: HashMap<&str, &Pack> = packs.iter().map(|p| (p.name.as_str(), p)).collect();
    let pack_names = midx.pack_names();
    for (idx_pos, (oid, pi, off)) in midx.iter_objects().enumerate() {
        let Some(name) = pack_names.get(pi as usize) else {
            errs.push(format!("failed to load pack in position {pi}"));
            continue;
        };
        let Some(pk) = by_name.get(name.as_str()) else {
            errs.push(format!("failed to load pack-index for packfile {name}"));
            continue;
        };
        match pk.index.lookup(&oid) {
            Some(e) if e.offset == off => {}
            other => errs.push(format!(
                "incorrect object offset for oid[{idx_pos}] = {}: {off:x} != {:x}",
                oid.to_hex(),
                other.map_or(0, |e| e.offset)
            )),
        }
    }
    if errs.is_empty() {
        Ok(())
    } else {
        Err(CliError::Exit(
            1,
            errs.iter()
                .map(|e| format!("error: {e}"))
                .collect::<Vec<_>>()
                .join("\n"),
        ))
    }
}

fn expire(repo: &Repository, dir: &Path) -> CliResult<()> {
    let midx = match open_midx(repo, dir) {
        Ok(Some(m)) => m,
        Ok(None) => return Ok(()),
        Err(e) => return Err(CliError::Exit(1, format!("error: {e}"))),
    };
    let used: HashSet<u32> = midx.iter_objects().map(|(_, p, _)| p).collect();
    let packs = load_packs(repo, dir);
    let by_name: HashMap<&str, &Pack> = packs.iter().map(|p| (p.name.as_str(), p)).collect();
    let mut to_remove: Vec<&str> = Vec::new();
    for (i, name) in midx.pack_names().iter().enumerate() {
        if used.contains(&(i as u32)) {
            continue;
        }
        let Some(pk) = by_name.get(name.as_str()) else {
            continue;
        };
        if pk.keep {
            continue;
        }
        to_remove.push(name.as_str());
    }
    if !to_remove.is_empty() {
        repo.store().release_pack_readers();
        // It names the packs: it goes before them, and a new one is written after.
        fs::remove_file(dir.join("pack/multi-pack-index"))?;
        for name in to_remove {
            let base = dir.join("pack").join(name.trim_end_matches(".idx"));
            remove_pack(&base);
        }
        write(repo, dir, None, None, false)?;
    }
    Ok(())
}

fn repack(repo: &Repository, dir: &Path, batch: u64) -> CliResult<()> {
    let midx = match open_midx(repo, dir) {
        Ok(Some(m)) => m,
        Ok(None) => return Ok(()),
        Err(e) => return Err(CliError::Exit(1, format!("error: {e}"))),
    };
    let packs = load_packs(repo, dir);
    let pack_names = midx.pack_names();
    let in_midx: Vec<&Pack> = packs
        .iter()
        .filter(|p| pack_names.contains(&p.name) && !p.keep)
        .collect();
    let mut chosen: Vec<&Pack> = Vec::new();
    if batch == 0 {
        if in_midx.len() < 2 {
            return Ok(());
        }
        chosen = in_midx;
    } else {
        let mut by_size = in_midx;
        by_size.sort_by_key(|p| p.size);
        let mut total = 0;
        for p in by_size {
            if total + p.size > batch && chosen.len() >= 2 {
                break;
            }
            total += p.size;
            chosen.push(p);
        }
        if chosen.len() < 2 || total < batch {
            return Ok(());
        }
    }
    let names: HashSet<&str> = chosen.iter().map(|p| p.name.as_str()).collect();
    let format = repo.object_format();
    let pack_dir = dir.join("pack");
    let (tmp, file) = TempFile::create(&pack_dir, "pack")?;
    let mut writer = arks_pack::StreamingPackWriter::new(file, format, 0, None)?;
    for (oid, pi, _) in midx.iter_objects() {
        let Some(pack_name) = pack_names.get(pi as usize) else {
            continue;
        };
        if !names.contains(pack_name.as_str()) {
            continue;
        }
        if let Ok(obj) = repo.store().get_shared(&oid) {
            writer.add_full(oid, obj.kind, &obj.payload)?;
        }
    }
    let streamed = writer.finish_patching_count()?;
    drop(streamed.writer);
    let hex: String = streamed
        .checksum
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let index = PackIndex::from_entries(format, streamed.entries, streamed.checksum)?;
    let stem = pack_dir.join(format!("pack-{hex}"));
    let flush = flush_setting(Some(repo.common_dir()));
    place_pack(
        &stem,
        PackContent::Written(tmp),
        &[],
        &index.encode()?,
        flush,
    )?;
    write(repo, dir, None, None, false)
}
