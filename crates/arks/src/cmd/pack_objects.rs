//! `pack-objects` — write a pack (and its index) from an object list, from
//! revisions (`--revs`, `--all`, `--reflog`, `--indexed-objects`), from
//! other packs (`--stdin-packs`) or of unreachable objects (`--cruft`).
//!
//! Objects are deltified against up to `--window` similar objects of the
//! same type (chains at most `--depth` long, `OFS_DELTA` with
//! `--delta-base-offset`), compressed at `--compression`, split at
//! `--max-pack-size`, and indexed with `--index-version` 1 or 2.
//! Cite: <https://git-scm.com/docs/git-pack-objects>,
//! <https://git-scm.com/docs/gitformat-pack>.

use crate::cmd::opt_parse::{Mode, OptDef, Takes::*, o, parse};
use crate::cmd::revwalk::{self, RevOpts};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_object::{ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::{Oid, OidHashMap, OidHashSet, OidPrefixBuildHasher};
use arks_pack::{
    DeltaIndex, NameHashVersion, PackCompressor, PackIndex, PackIndexEntry, PackIndexView,
    ReusableFileEntry, ReusablePackEntry, ReusableRepr, StreamedPack, StreamingPackWriter,
    pack_name_hash, scan_reusable_entries, scan_reusable_entries_file,
};
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{HashMap, HashSet, VecDeque};
use std::fs;
use std::io::{self, BufRead, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

const USAGE: &str = "usage: git pack-objects --stdout [<options>] [< <ref-list> | < <object-list>]
   or: git pack-objects [<options>] <base-name> [< <ref-list> | < <object-list>]
";

const DEFS: &[OptDef] = &[
    o("quiet", 'q', No, true),
    o("progress", ' ', No, true),
    o("all-progress", ' ', No, true),
    o("all-progress-implied", ' ', No, true),
    o("index-version", ' ', Req, false),
    o("max-pack-size", ' ', Req, false),
    o("local", ' ', No, true),
    o("incremental", ' ', No, true),
    o("window", ' ', Req, true),
    o("window-memory", ' ', Req, false),
    o("depth", ' ', Req, true),
    o("reuse-delta", ' ', No, true),
    o("reuse-object", ' ', No, true),
    o("delta-base-offset", ' ', No, true),
    o("threads", ' ', Req, true),
    o("non-empty", ' ', No, true),
    o("revs", ' ', No, true),
    o("unpacked", ' ', No, false),
    o("all", ' ', No, false),
    o("reflog", ' ', No, false),
    o("indexed-objects", ' ', No, false),
    o("stdin-packs", ' ', No, true),
    o("stdout", ' ', No, true),
    o("include-tag", ' ', No, true),
    o("keep-unreachable", ' ', No, true),
    o("pack-loose-unreachable", ' ', No, true),
    o("unpack-unreachable", ' ', Opt, true),
    o("cruft", ' ', No, true),
    o("cruft-expiration", ' ', Opt, true),
    o("sparse", ' ', No, true),
    o("thin", ' ', No, true),
    o("shallow", ' ', No, true),
    o("honor-pack-keep", ' ', No, true),
    o("keep-pack", ' ', Req, true),
    o("compression", ' ', Req, true),
    o("keep-true-parents", ' ', No, true),
    o("use-bitmap-index", ' ', No, true),
    o("write-bitmap-index", ' ', No, true),
    o("filter", ' ', Req, true),
    o("missing", ' ', Req, false),
    o("exclude-promisor-objects", ' ', No, true),
    o("delta-islands", ' ', No, true),
    o("uri-protocol", ' ', Req, true),
    o("name-hash-version", ' ', Req, false),
];

fn usage() -> CliError {
    CliError::Exit(129, USAGE.to_string())
}

/// Parse `--name-hash-version=<1|2>` or `pack.nameHashVersion`, rejecting any
/// other value with exit status 128 (`fatal:`).
pub(crate) fn parse_name_hash_version(val: &str) -> CliResult<NameHashVersion> {
    val.trim()
        .parse::<u8>()
        .ok()
        .and_then(NameHashVersion::from_u8)
        .ok_or_else(|| {
            CliError::fatal(format!(
                "invalid name hash version '{val}' (expected 1 or 2)"
            ))
        })
}

/// Resolve `pack.nameHashVersion` from repository config (default `V1`),
/// rejecting invalid configured values with exit status 128.
pub(crate) fn config_name_hash_version(repo: &Repository) -> CliResult<NameHashVersion> {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    match cfg.get("pack.namehashversion") {
        Some(v) => parse_name_hash_version(&v),
        None => Ok(NameHashVersion::V1),
    }
}

fn config_use_bitmaps(repo: &Repository) -> bool {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    let parse_bool = |s: &str| match s.trim().to_ascii_lowercase().as_str() {
        "false" | "no" | "off" | "0" => Some(false),
        "true" | "yes" | "on" | "1" => Some(true),
        _ => None,
    };
    if let Some(v) = cfg.get("pack.usebitmaps").and_then(|s| parse_bool(&s)) {
        return v;
    }
    if let Some(v) = cfg.get("core.usebitmaps").and_then(|s| parse_bool(&s)) {
        return v;
    }
    true
}

/// `--filter=<spec>` of the object walk.
#[derive(Clone, Copy)]
enum Filter {
    NoBlobs,
    BlobLimit(u64),
    TreeDepth(usize),
    Kind(ObjectKind),
}

fn size_value(v: &str) -> Option<u64> {
    let (num, mul) = match v.chars().last()? {
        'k' | 'K' => (&v[..v.len() - 1], 1024),
        'm' | 'M' => (&v[..v.len() - 1], 1024 * 1024),
        'g' | 'G' => (&v[..v.len() - 1], 1024 * 1024 * 1024),
        _ => (v, 1),
    };
    num.parse::<u64>().ok().map(|n| n * mul)
}

fn parse_filter(v: &str) -> CliResult<Filter> {
    let bad = || CliError::fatal(format!("invalid filter-spec '{v}'"));
    if v == "blob:none" {
        return Ok(Filter::NoBlobs);
    }
    if let Some(n) = v.strip_prefix("blob:limit=") {
        return Ok(Filter::BlobLimit(size_value(n).ok_or_else(bad)?));
    }
    if let Some(n) = v.strip_prefix("tree:") {
        return Ok(Filter::TreeDepth(n.parse().map_err(|_| bad())?));
    }
    if let Some(k) = v.strip_prefix("object:type=") {
        return Ok(Filter::Kind(match k {
            "blob" => ObjectKind::Blob,
            "tree" => ObjectKind::Tree,
            "commit" => ObjectKind::Commit,
            "tag" => ObjectKind::Tag,
            _ => return Err(bad()),
        }));
    }
    Err(bad())
}

/// One object chosen for the pack, with the path (or cached bitmap name hash) it was reached by.
struct Want {
    oid: Oid,
    name: String,
    name_hash: Option<u32>,
}

/// Packs on disk: base path, kept?, promisor?, object names.
struct PackInfo {
    base: PathBuf,
    name: String,
    keep: bool,
    promisor: bool,
    objects: Vec<Oid>,
}

fn load_packs(repo: &Repository) -> Vec<PackInfo> {
    let dir = repo.common_dir().join("objects/pack");
    let mut out = Vec::new();
    let Ok(rd) = fs::read_dir(&dir) else {
        return out;
    };
    let mut idx: Vec<PathBuf> = rd
        .flatten()
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|x| x == "idx"))
        .collect();
    idx.sort();
    for p in idx {
        let Ok(bytes) = fs::read(&p) else { continue };
        let Ok(view) = PackIndexView::from_bytes(bytes, repo.object_format()) else {
            continue;
        };
        let base = p.with_extension("");
        let name = base
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_default();
        out.push(PackInfo {
            keep: base.with_extension("keep").is_file(),
            promisor: base.with_extension("promisor").is_file(),
            base,
            name,
            objects: view.iter_oids().collect(),
        });
    }
    out
}

fn pack_matches(p: &PackInfo, arg: &str) -> bool {
    let a = arg.rsplit('/').next().unwrap_or(arg);
    a == format!("{}.pack", p.name) || a == p.name || a == format!("{}.idx", p.name)
}

pub(crate) fn resolve_threads(explicit: Option<usize>) -> usize {
    match explicit {
        Some(n) if n > 0 => n.clamp(1, 16),
        _ => std::thread::available_parallelism()
            .map_or(1, |n| n.get())
            .clamp(1, 16),
    }
}

struct Opts {
    stdout: bool,
    quiet: bool,
    progress: bool,
    window: usize,
    depth: usize,
    threads: usize,
    ofs_delta: bool,
    level: Option<u32>,
    max_pack_size: u64,
    index_version: u32,
    non_empty: bool,
    use_bitmap: bool,
    write_bitmap: bool,
    include_tag: bool,
    filter: Option<Filter>,
    missing: String,
    name_hash_version: NameHashVersion,
}

fn int_opt(p: &crate::cmd::opt_parse::Parsed, key: &str) -> CliResult<Option<i64>> {
    match p.last(key) {
        None | Some(None) => Ok(None),
        Some(Some(v)) => v.parse::<i64>().map(Some).map_err(|_| {
            CliError::Exit(
                129,
                format!("error: option `{key}' expects a numerical value"),
            )
        }),
    }
}

pub fn cmd_pack_objects(args: &[String]) -> CliResult<()> {
    let p = parse("pack-objects", args, DEFS, Mode::default())?;
    let stdout_pack = p.on("stdout");
    let argv = p.args();
    if (stdout_pack && !argv.is_empty()) || (!stdout_pack && argv.len() != 1) {
        return Err(usage());
    }
    let window = int_opt(&p, "window")?.unwrap_or(10).max(0) as usize;
    let depth = int_opt(&p, "depth")?.unwrap_or(50).clamp(0, 4095) as usize;
    let threads = resolve_threads(int_opt(&p, "threads")?.and_then(|n| usize::try_from(n).ok()));
    let level = match int_opt(&p, "compression")? {
        None | Some(-1) => None,
        Some(n) if (0..=9).contains(&n) => Some(n as u32),
        Some(n) => return Err(CliError::fatal(format!("bad pack compression level {n}"))),
    };
    let mut max_pack_size = match p.value("max-pack-size") {
        None => 0,
        Some(v) => size_value(&v).ok_or_else(|| {
            CliError::Exit(
                129,
                "error: option `max-pack-size' expects a non-negative integer value with an optional k/m/g suffix".into(),
            )
        })?,
    };
    if max_pack_size > 0 && max_pack_size < 1024 * 1024 {
        eprintln!("warning: minimum pack size limit is 1 MiB");
        max_pack_size = 1024 * 1024;
    }
    if let Some(v) = p.value("window-memory") {
        size_value(&v).ok_or_else(|| {
            CliError::Exit(
                129,
                "error: option `window-memory' expects a non-negative integer value with an optional k/m/g suffix".into(),
            )
        })?;
    }
    let index_version = match p.value("index-version") {
        None => 2,
        Some(v) => {
            let (ver, _off) = v.split_once(',').unwrap_or((v.as_str(), ""));
            match ver.parse::<u32>() {
                Ok(n @ (1 | 2)) => n,
                Ok(n) => return Err(CliError::fatal(format!("unsupported index version {n}"))),
                Err(_) => return Err(CliError::fatal(format!("bad index version '{v}'"))),
            }
        }
    };
    let filter = match p.last("filter").and_then(|v| v) {
        Some(v) => Some(parse_filter(&v)?),
        None => None,
    };
    let missing = p.value("missing").unwrap_or_else(|| "error".into());
    if !matches!(missing.as_str(), "error" | "allow-any" | "allow-promisor") {
        return Err(CliError::fatal(format!(
            "invalid value for '--missing': '{missing}'"
        )));
    }
    let cruft = p.on("cruft") || p.flag("cruft-expiration") == Some(true);
    let stdin_packs = p.on("stdin-packs");
    let internal_revs = p.on("revs")
        || p.on("all")
        || p.on("reflog")
        || p.on("indexed-objects")
        || p.on("unpacked");
    if stdin_packs && internal_revs {
        return Err(CliError::fatal(
            "cannot use internal rev list with --stdin-packs",
        ));
    }
    if cruft && internal_revs {
        return Err(CliError::fatal("cannot use internal rev list with --cruft"));
    }
    if cruft && stdin_packs {
        return Err(CliError::fatal("cannot use --stdin-packs with --cruft"));
    }
    let cli_name_hash_ver = match p.value("name-hash-version") {
        Some(v) => Some(parse_name_hash_version(&v)?),
        None => None,
    };
    let mut repo = open_repo()?;
    let name_hash_version = match cli_name_hash_ver {
        Some(v) => v,
        None => config_name_hash_version(&repo)?,
    };
    let use_bitmap = p
        .flag("use-bitmap-index")
        .unwrap_or_else(|| config_use_bitmaps(&repo));
    let o = Opts {
        stdout: stdout_pack,
        quiet: p.on("quiet"),
        progress: p.on("progress") || p.on("all-progress"),
        window,
        depth,
        threads,
        ofs_delta: p.on("delta-base-offset"),
        level,
        max_pack_size,
        index_version,
        non_empty: p.on("non-empty"),
        use_bitmap,
        write_bitmap: p.on("write-bitmap-index"),
        include_tag: p.on("include-tag"),
        filter,
        missing,
        name_hash_version,
    };
    let packs = load_packs(&repo);
    // Objects excluded because they already live in a pack we must not repack.
    let mut skip: HashSet<Oid> = HashSet::new();
    let keep_names = p.values("keep-pack");
    for pk in &packs {
        let excluded = (p.on("honor-pack-keep") && pk.keep)
            || keep_names.iter().any(|k| pack_matches(pk, k))
            || (p.on("exclude-promisor-objects") && pk.promisor)
            || p.on("unpacked")
            || p.on("incremental");
        if excluded {
            skip.extend(pk.objects.iter().copied());
        }
    }
    let mut mtimes: Option<HashMap<Oid, u32>> = None;
    let wants: Vec<Want> = if stdin_packs {
        stdin_pack_objects(&packs)?
    } else if cruft {
        let expiration = p.last("cruft-expiration").flatten();
        let (w, m) = cruft_objects(&repo, &packs, expiration.as_deref())?;
        mtimes = Some(m);
        w
    } else if internal_revs {
        rev_objects(&repo, &p, &o, &skip)?
    } else {
        object_list(&repo, &skip)?
    };
    if internal_revs {
        unreachable_extras(&mut repo, &p, &packs, &wants)?;
    }
    let mut wants = wants;
    // "Unreachable" here means not reached by this walk.
    if internal_revs && (p.on("keep-unreachable") || p.on("pack-loose-unreachable")) {
        let have: HashSet<Oid> = wants.iter().map(|w| w.oid).collect();
        let mut add: Vec<Oid> = Vec::new();
        if p.on("keep-unreachable") {
            for pk in packs.iter().filter(|pk| !pk.keep) {
                add.extend(pk.objects.iter().filter(|x| !have.contains(x)));
            }
        }
        if p.on("pack-loose-unreachable") {
            add.extend(
                crate::cmd::plumbing_ext::loose_objects(&repo)
                    .into_iter()
                    .map(|(x, _)| x)
                    .filter(|x| !have.contains(x)),
            );
        }
        let mut seen = have;
        for x in add {
            if !skip.contains(&x) && seen.insert(x) {
                wants.push(Want {
                    oid: x,
                    name: String::new(),
                    name_hash: None,
                });
            }
        }
    }
    write_packs(&repo, &o, &wants, &argv, mtimes.as_ref())
}

/// The default input: `<object-id>[ <name>]` per line.
fn object_list(repo: &Repository, skip: &HashSet<Oid>) -> CliResult<Vec<Want>> {
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let hex_len = repo.object_format().digest_len() * 2;
    for line in io::stdin().lock().lines() {
        let line = line?;
        if line.is_empty() {
            continue;
        }
        let (hex, name) = line.split_at(line.len().min(hex_len));
        let oid = Oid::from_hex(hex)
            .ok()
            .filter(|_| name.is_empty() || name.starts_with(' '))
            .ok_or_else(|| CliError::fatal(format!("expected object ID, got garbage:\n {line}")))?;
        if skip.contains(&oid) || !seen.insert(oid) {
            continue;
        }
        out.push(Want {
            oid,
            name: name.trim_start().to_string(),
            name_hash: None,
        });
    }
    Ok(out)
}

/// `--stdin-packs`: objects of the listed packs, minus `^`-excluded packs.
fn stdin_pack_objects(packs: &[PackInfo]) -> CliResult<Vec<Want>> {
    let mut include: Vec<&PackInfo> = Vec::new();
    let mut exclude: HashSet<Oid> = HashSet::new();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let (neg, name) = match l.strip_prefix('^') {
            Some(n) => (true, n),
            None => (false, l),
        };
        let pk = packs
            .iter()
            .find(|p| pack_matches(p, name))
            .ok_or_else(|| CliError::fatal(format!("could not find pack '{name}'")))?;
        if neg {
            exclude.extend(pk.objects.iter().copied());
        } else {
            include.push(pk);
        }
    }
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for pk in include {
        for x in &pk.objects {
            if !exclude.contains(x) && seen.insert(*x) {
                out.push(Want {
                    oid: *x,
                    name: String::new(),
                    name_hash: None,
                });
            }
        }
    }
    Ok(out)
}

fn mtime_secs(p: &Path) -> u32 {
    fs::metadata(p)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as u32)
        .unwrap_or(0)
}

fn expiry(v: &str) -> Option<i64> {
    match v {
        "now" => Some(i64::MAX),
        "never" => None,
        _ => crate::cmd::config::expiry_date(v),
    }
}

/// `--cruft`: objects of the packs listed with a leading `-` and loose
/// objects, minus objects of the other (retained) listed packs.
fn cruft_objects(
    repo: &Repository,
    packs: &[PackInfo],
    expiration: Option<&str>,
) -> CliResult<(Vec<Want>, HashMap<Oid, u32>)> {
    let mut retained: HashSet<Oid> = HashSet::new();
    let mut discard: Vec<&PackInfo> = Vec::new();
    for line in io::stdin().lock().lines() {
        let line = line?;
        let l = line.trim();
        if l.is_empty() {
            continue;
        }
        let (gone, name) = match l.strip_prefix('-') {
            Some(n) => (true, n),
            None => (false, l),
        };
        let pk = packs
            .iter()
            .find(|p| pack_matches(p, name))
            .ok_or_else(|| CliError::fatal(format!("could not find pack '{name}'")))?;
        if gone {
            discard.push(pk);
        } else {
            retained.extend(pk.objects.iter().copied());
        }
    }
    let limit = expiration.and_then(expiry);
    let mut out = Vec::new();
    let mut mtimes = HashMap::new();
    let mut seen = HashSet::new();
    let mut consider = |oid: Oid, mtime: u32, out: &mut Vec<Want>| {
        if retained.contains(&oid) || !seen.insert(oid) {
            return;
        }
        if let Some(l) = limit {
            if l == i64::MAX || i64::from(mtime) <= l {
                return;
            }
        }
        mtimes.insert(oid, mtime);
        out.push(Want {
            oid,
            name: String::new(),
            name_hash: None,
        });
    };
    for pk in discard {
        let m = mtime_secs(&pk.base.with_extension("pack"));
        for x in &pk.objects {
            consider(*x, m, &mut out);
        }
    }
    for (x, path) in crate::cmd::plumbing_ext::loose_objects(repo) {
        consider(x, mtime_secs(&path), &mut out);
    }
    Ok((out, mtimes))
}

/// `--unpack-unreachable[=<time>]`: unreachable packed objects become loose.
fn unreachable_extras(
    repo: &mut Repository,
    p: &crate::cmd::opt_parse::Parsed,
    packs: &[PackInfo],
    wants: &[Want],
) -> CliResult<()> {
    let Some(when) = p.last("unpack-unreachable") else {
        return Ok(());
    };
    let limit = when.as_deref().and_then(expiry);
    let packed: HashSet<Oid> = wants.iter().map(|w| w.oid).collect();
    let objects_dir = repo.store().objects_dir().to_path_buf();
    let format = repo.object_format();
    for pk in packs.iter().filter(|pk| !pk.keep) {
        let m = i64::from(mtime_secs(&pk.base.with_extension("pack")));
        if limit.is_some_and(|l| l == i64::MAX || m <= l) {
            continue;
        }
        for x in &pk.objects {
            if packed.contains(x) {
                continue;
            }
            if let Ok(obj) = repo.get_object(x) {
                arks_object::write_loose(&objects_dir, format, &obj)?;
            }
        }
    }
    Ok(())
}

/// Revision input (`--revs`, `--all`, ...): the objects `rev-list --objects`
/// would list, plus annotated tags named as tips.
fn rev_objects(
    repo: &Repository,
    p: &crate::cmd::opt_parse::Parsed,
    o: &Opts,
    skip: &HashSet<Oid>,
) -> CliResult<Vec<Want>> {
    let mut rev = RevOpts::default();
    let mut revs: Vec<String> = Vec::new();
    let mut has_shallow = false;
    if p.on("revs") {
        let mut not = false;
        for line in io::stdin().lock().lines() {
            let line = line?;
            let l = line.trim();
            if l.is_empty() {
                continue;
            }
            if l == "--not" {
                not = !not;
                continue;
            }
            if l.starts_with("--shallow ") || l == "--shallow" {
                has_shallow = true;
                continue;
            }
            if l.starts_with('-') {
                return Err(CliError::fatal(format!("not a rev '{l}'")));
            }
            let neg = l.starts_with('^') != not;
            let body = l.trim_start_matches('^');
            crate::cmd::shared::resolve_rev(repo, body.split("..").last().unwrap_or(body))
                .map_err(|_| CliError::fatal(format!("bad revision '{l}'")))?;
            revs.push(if neg {
                format!("^{body}")
            } else {
                body.to_string()
            });
        }
    }
    for r in revs {
        rev.push_rev(&r);
    }
    if p.on("all") {
        let args = vec!["--all".to_string()];
        let mut a = crate::cmd::diffcore::options::Args::new(&args);
        rev.take(&mut a)?;
    }
    let mut extra_tips: Vec<Oid> = Vec::new();
    if p.on("reflog") {
        for name in crate::cmd::inspect::all_reflog_names(repo) {
            for (old, new, _) in crate::reflog::read_entries(repo, &name) {
                extra_tips.push(new);
                extra_tips.extend(old);
            }
        }
    }
    let mut index_objects: Vec<Want> = Vec::new();
    if p.on("indexed-objects") {
        if let Ok(index) = crate::util::read_index(repo) {
            for e in &index.entries {
                if e.mode != 0o160000 {
                    index_objects.push(Want {
                        oid: e.oid,
                        name: e.path.clone(),
                        name_hash: None,
                    });
                }
            }
        }
    }
    let keep = |kind: ObjectKind, oid: &Oid, depth: usize| -> bool {
        match o.filter {
            None => true,
            Some(Filter::NoBlobs) => kind != ObjectKind::Blob,
            Some(Filter::BlobLimit(n)) => {
                kind != ObjectKind::Blob
                    || repo
                        .get_object(oid)
                        .is_ok_and(|x| (x.payload.len() as u64) < n)
            }
            Some(Filter::TreeDepth(n)) => {
                !matches!(kind, ObjectKind::Tree | ObjectKind::Blob) || depth < n
            }
            Some(Filter::Kind(k)) => kind == k,
        }
    };
    let mut out: Vec<Want> = Vec::new();
    let mut seen: HashSet<Oid> = skip.clone();
    let mut tags: Vec<Oid> = Vec::new();
    let mut commits: Vec<Oid> = Vec::new();
    let mut hidden_trees: Vec<Oid> = Vec::new();
    let mut used_bitmap = false;
    if !rev.revs.is_empty() || !extra_tips.is_empty() {
        let mut tips = revwalk::resolve_tips(repo, &rev, None)?;
        for t in &extra_tips {
            if let Ok(obj) = repo.get_object(t) {
                if obj.kind == ObjectKind::Commit {
                    tips.include.push(*t);
                }
            }
        }
        // Annotated tags named as tips are packed too.
        for r in &rev.revs {
            if r.starts_with('^') {
                continue;
            }
            let names: Vec<String> = match r.strip_prefix('\u{0}') {
                Some(code) => revwalk::select_refs(repo, code)?,
                None => vec![r.clone()],
            };
            for n in names {
                let oid = repo
                    .refs()
                    .resolve(&n)
                    .ok()
                    .or_else(|| crate::cmd::shared::resolve_rev(repo, &n).ok());
                let Some(mut cur) = oid else { continue };
                while let Ok(obj) = repo.get_object(&cur) {
                    if obj.kind != ObjectKind::Tag {
                        break;
                    }
                    tags.push(cur);
                    match crate::cmd::shared::tag_target(&obj.payload) {
                        Some(t) => cur = t,
                        None => break,
                    }
                }
            }
        }
        // Bitmap reachability fast path: supports unfiltered, Filter::NoBlobs, and
        // Filter::Kind via type bitmaps; fails closed to full revwalk + tree walk.
        let type_flags = match o.filter {
            None => Some((true, true, true, true)),
            Some(Filter::NoBlobs) => Some((true, true, false, true)),
            Some(Filter::Kind(k)) => Some((
                k == ObjectKind::Commit,
                k == ObjectKind::Tree,
                k == ObjectKind::Blob,
                k == ObjectKind::Tag,
            )),
            Some(Filter::BlobLimit(_) | Filter::TreeDepth(_)) => None,
        };
        if o.use_bitmap
            && !has_shallow
            && !tips.symmetric
            && !tips.include.is_empty()
            && (index_objects.is_empty() || tips.exclude.is_empty())
        {
            if let Some((inc_c, inc_t, inc_b, inc_tag)) = type_flags {
                if let Some(bm) =
                    arks_pack::BitmapIndex::open(repo.store().objects_dir(), repo.object_format())
                {
                    let mut parents_of =
                        |oid: &Oid| crate::cmd::shared::commit_parents_fast(repo, oid).ok();
                    if let Some(bm_oids) = bm.collect_reachable_oids(
                        &tips.include,
                        &tips.exclude,
                        inc_c,
                        inc_t,
                        inc_b,
                        inc_tag,
                        &mut parents_of,
                    ) {
                        let use_cached_hash = o.name_hash_version == NameHashVersion::V1;
                        for (oid, nh) in bm_oids {
                            if seen.insert(oid) {
                                out.push(Want {
                                    oid,
                                    name: String::new(),
                                    name_hash: (use_cached_hash && nh != 0).then_some(nh),
                                });
                            }
                        }
                        for &t in &tags {
                            if seen.insert(t) && keep(ObjectKind::Tag, &t, 0) {
                                out.push(Want {
                                    oid: t,
                                    name: String::new(),
                                    name_hash: None,
                                });
                            }
                        }
                        used_bitmap = true;
                    }
                }
            }
        }
        if !used_bitmap {
            if !tips.include.is_empty() {
                for w in revwalk::walk(repo, &rev, &tips)? {
                    commits.push(w.oid);
                }
            }
            for x in &tips.exclude {
                if let Ok(c) = crate::cmd::log_format::read_commit(repo, x) {
                    hidden_trees.push(c.tree);
                }
            }
        }
    }
    let mut hidden: HashSet<Oid> = HashSet::new();
    if !used_bitmap {
        // Objects reachable from excluded commits stay out (they are "edges").
        for t in &hidden_trees {
            mark_tree(repo, t, &mut hidden)?;
        }
        for c in &commits {
            if seen.insert(*c) && keep(ObjectKind::Commit, c, 0) {
                out.push(Want {
                    oid: *c,
                    name: String::new(),
                    name_hash: None,
                });
            }
        }
        for t in &tags {
            if seen.insert(*t) && keep(ObjectKind::Tag, t, 0) {
                out.push(Want {
                    oid: *t,
                    name: String::new(),
                    name_hash: None,
                });
            }
        }
        let mut stack_trees: Vec<(Oid, String, usize)> = Vec::new();
        for c in &commits {
            let commit = crate::cmd::log_format::read_commit(repo, c)?;
            stack_trees.push((commit.tree, String::new(), 0));
            walk_tree_objects(
                repo,
                &mut stack_trees,
                &hidden,
                &mut seen,
                &keep,
                &mut out,
                &o.missing,
            )?;
        }
    }
    for w in index_objects {
        if !hidden.contains(&w.oid) && seen.insert(w.oid) && keep(ObjectKind::Blob, &w.oid, 1) {
            out.push(w);
        }
    }
    if o.include_tag {
        let have: HashSet<Oid> = out.iter().map(|w| w.oid).collect();
        for (name, oid) in repo.refs().list_refs("refs/tags/")? {
            let mut cur = oid;
            let mut chain = Vec::new();
            while let Ok(obj) = repo.get_object(&cur) {
                if obj.kind != ObjectKind::Tag {
                    break;
                }
                chain.push(cur);
                match crate::cmd::shared::tag_target(&obj.payload) {
                    Some(t) => cur = t,
                    None => break,
                }
            }
            if !chain.is_empty() && have.contains(&cur) {
                for t in chain {
                    if seen.insert(t) {
                        out.push(Want {
                            oid: t,
                            name: name.clone(),
                            name_hash: None,
                        });
                    }
                }
            }
        }
    }
    Ok(out)
}

fn mark_tree(repo: &Repository, t: &Oid, seen: &mut HashSet<Oid>) -> CliResult<()> {
    if !seen.insert(*t) {
        return Ok(());
    }
    let Ok(obj) = repo.get_object(t) else {
        return Ok(());
    };
    for e in Tree::decode(&obj.payload, repo.oid_kind())?.entries {
        if e.mode.is_tree() {
            mark_tree(repo, &e.oid, seen)?;
        } else if e.mode != TreeMode::Gitlink {
            seen.insert(e.oid);
        }
    }
    Ok(())
}

fn walk_tree_objects(
    repo: &Repository,
    stack: &mut Vec<(Oid, String, usize)>,
    hidden: &HashSet<Oid>,
    seen: &mut HashSet<Oid>,
    keep: &dyn Fn(ObjectKind, &Oid, usize) -> bool,
    out: &mut Vec<Want>,
    missing: &str,
) -> CliResult<()> {
    while let Some((t, path, depth)) = stack.pop() {
        if hidden.contains(&t) || !seen.insert(t) {
            continue;
        }
        let obj = match repo.get_object(&t) {
            Ok(o) => o,
            Err(_) if missing != "error" => continue,
            Err(_) => {
                return Err(CliError::fatal(format!(
                    "unable to read tree {}",
                    t.to_hex()
                )));
            }
        };
        if keep(ObjectKind::Tree, &t, depth) {
            out.push(Want {
                oid: t,
                name: path.clone(),
                name_hash: None,
            });
        }
        let mut subtrees = Vec::new();
        for e in Tree::decode(&obj.payload, repo.oid_kind())?.entries {
            let p = if path.is_empty() {
                e.name.clone()
            } else {
                format!("{path}/{}", e.name)
            };
            if e.mode.is_tree() {
                subtrees.push((e.oid, p, depth + 1));
            } else if e.mode != TreeMode::Gitlink {
                if hidden.contains(&e.oid) || seen.contains(&e.oid) {
                    continue;
                }
                let present = repo.store().exists(&e.oid).unwrap_or(false);
                if !present {
                    if missing == "error" {
                        return Err(CliError::fatal(format!(
                            "unable to read {}",
                            e.oid.to_hex()
                        )));
                    }
                    continue;
                }
                seen.insert(e.oid);
                if keep(ObjectKind::Blob, &e.oid, depth + 1) {
                    out.push(Want {
                        oid: e.oid,
                        name: p,
                        name_hash: None,
                    });
                }
            }
        }
        // Depth-first in tree order.
        subtrees.reverse();
        stack.extend(subtrees);
    }
    Ok(())
}

/// Maximum uncompressed bytes per parallel deflate batch (keeps RAM << 64 MiB).
const DEFLATE_BATCH_MAX_BYTES: usize = 16 * 1024 * 1024;
/// Maximum object count per parallel deflate batch.
const DEFLATE_BATCH_MAX_OBJECTS: usize = 2048;
/// Source packs larger than 32 MiB use `scan_reusable_entries_file` + positional
/// 64 KiB buffered reads instead of reading the whole pack into RAM.
const LARGE_SOURCE_PACK_BYTES: u64 = 32 * 1024 * 1024;
/// Buffered chunk size (64 KiB) for positional large-pack reads and stdout copies.
const STREAM_COPY_CHUNK: usize = 64 * 1024;
/// Cap on retained per-reader scratch buffer capacity (1 MiB).
const MAX_SCRATCH_CAP: usize = 1024 * 1024;

static TMP_PACK_SEQ: AtomicU64 = AtomicU64::new(0);

/// RAII temporary pack file (`tmp_pack_<pid>_<seq>.pack`, NOT `.lock` so
/// `maint.rs` PACK-001 lock checks stay clean). Automatically unlinked on drop
/// unless persisted via [`Self::persist`].
pub(crate) struct TempPackFile {
    path: PathBuf,
    armed: bool,
}

impl TempPackFile {
    pub(crate) fn create(dir: &Path) -> CliResult<(Self, fs::File)> {
        if !dir.as_os_str().is_empty() {
            fs::create_dir_all(dir)?;
        }
        let pid = std::process::id();
        loop {
            let seq = TMP_PACK_SEQ.fetch_add(1, Ordering::Relaxed);
            let path = dir.join(format!("tmp_pack_{pid}_{seq}.pack"));
            match fs::OpenOptions::new()
                .read(true)
                .write(true)
                .create_new(true)
                .open(&path)
            {
                Ok(file) => return Ok((Self { path, armed: true }, file)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
                Err(e) => return Err(e.into()),
            }
        }
    }

    /// Atomically move the completed pack file to `dest` and disarm drop cleanup.
    pub(crate) fn persist(mut self, dest: &Path) -> CliResult<()> {
        if dest.is_file() {
            self.armed = false;
            let _ = fs::remove_file(&self.path);
            return Ok(());
        }
        if let Err(e) = fs::rename(&self.path, dest) {
            if dest.is_file() {
                self.armed = false;
                let _ = fs::remove_file(&self.path);
                return Ok(());
            }
            return Err(e.into());
        }
        self.armed = false;
        Ok(())
    }
}

impl Drop for TempPackFile {
    fn drop(&mut self) {
        if self.armed {
            let _ = fs::remove_file(&self.path);
        }
    }
}

/// Already-loaded source pack descriptor passed from `maint.rs` into
/// [`build_repack_pack`] to avoid duplicate `.idx` reads/parses.
pub(crate) struct SourcePack<'a> {
    pub base: &'a Path,
    pub view: &'a PackIndexView,
}

/// Completed streaming repack output: RAII temp pack ready for atomic rename,
/// pack index entries, pack trailer checksum, and optional object kinds map.
pub(crate) struct RepackWritten {
    pub temp_pack: TempPackFile,
    pub entries: Vec<PackIndexEntry>,
    pub checksum: Vec<u8>,
    pub kinds: OidHashMap<ObjectKind>,
}

fn parent_dir_for_base(base: &str) -> PathBuf {
    let p = Path::new(base);
    match p.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.to_path_buf(),
        _ => PathBuf::from("."),
    }
}

fn kind_rank(k: ObjectKind) -> u8 {
    match k {
        ObjectKind::Commit => 0,
        ObjectKind::Tag => 1,
        ObjectKind::Tree => 2,
        ObjectKind::Blob => 3,
    }
}

struct Entry {
    oid: Oid,
    obj: Arc<RawObject>,
    name_hash: u32,
    /// Delta base index and instruction stream, when deltified.
    delta: Option<(usize, Vec<u8>)>,
}

/// Load object payloads across `threads` workers using lock-free `get_shared`.
fn load_entries_parallel(
    repo: &Repository,
    wants: &[(Oid, u32)],
    missing_mode: &str,
    threads: usize,
) -> CliResult<Vec<Entry>> {
    if wants.is_empty() {
        return Ok(Vec::new());
    }
    let store = repo.store();
    let n_workers = threads.min((wants.len() / 64).max(1)).max(1);
    if n_workers == 1 {
        let mut entries = Vec::with_capacity(wants.len());
        for &(oid, nh) in wants {
            match store.get_shared(&oid) {
                Ok(obj) => entries.push(Entry {
                    oid,
                    obj,
                    name_hash: nh,
                    delta: None,
                }),
                Err(_) if missing_mode != "error" => {}
                Err(_) => {
                    return Err(CliError::fatal(format!("unable to read {}", oid.to_hex())));
                }
            }
        }
        return Ok(entries);
    }

    let chunk_size = wants.len().div_ceil(n_workers);
    let results: Vec<CliResult<Vec<Entry>>> = std::thread::scope(|s| {
        let handles: Vec<_> = wants
            .chunks(chunk_size)
            .map(|chunk| {
                s.spawn(move || {
                    let mut local = Vec::with_capacity(chunk.len());
                    for &(oid, nh) in chunk {
                        match store.get_shared(&oid) {
                            Ok(obj) => local.push(Entry {
                                oid,
                                obj,
                                name_hash: nh,
                                delta: None,
                            }),
                            Err(_) if missing_mode != "error" => {}
                            Err(_) => {
                                return Err(CliError::fatal(format!(
                                    "unable to read {}",
                                    oid.to_hex()
                                )));
                            }
                        }
                    }
                    Ok(local)
                })
            })
            .collect();
        handles
            .into_iter()
            .map(|h| {
                h.join()
                    .map_err(|_| CliError::fatal("pack loader worker panicked"))?
            })
            .collect()
    });

    let mut entries = Vec::with_capacity(wants.len());
    for part in results {
        entries.extend(part?);
    }
    Ok(entries)
}

/// Choose delta bases across `threads` workers using a reusable `DeltaIndex`
/// per sliding-window slot over objects sorted by `(kind, name_hash, -size)`.
fn find_deltas_parallel(
    entries: &mut [Entry],
    window: usize,
    max_depth: usize,
    threads: usize,
) -> CliResult<()> {
    if window == 0 || max_depth == 0 || entries.len() < 2 {
        return Ok(());
    }
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by(|a, b| {
        let (ea, eb) = (&entries[*a], &entries[*b]);
        kind_rank(ea.obj.kind)
            .cmp(&kind_rank(eb.obj.kind))
            .then(ea.name_hash.cmp(&eb.name_hash))
            .then(eb.obj.payload.len().cmp(&ea.obj.payload.len()))
    });

    let n_workers = threads.min((order.len() / 64).max(1)).max(1);
    let mut ranges: Vec<(usize, usize)> = Vec::with_capacity(n_workers);
    let base_chunk = order.len().div_ceil(n_workers);
    let mut start = 0usize;
    while start < order.len() {
        let mut end = (start + base_chunk).min(order.len());
        // Avoid splitting right through a same-(kind, name_hash) revision group.
        if end < order.len() {
            let k = entries[order[end - 1]].obj.kind;
            let nh = entries[order[end - 1]].name_hash;
            let limit = (end + 64).min(order.len());
            while end < limit
                && entries[order[end]].obj.kind == k
                && entries[order[end]].name_hash == nh
            {
                end += 1;
            }
        }
        ranges.push((start, end));
        start = end;
    }

    let entries_ref: &[Entry] = entries;
    let order_ref: &[usize] = &order;

    let run_slice = |slice: &[usize]| -> Vec<(usize, usize, Vec<u8>)> {
        let mut found = Vec::new();
        let mut win: VecDeque<(usize, usize, Option<DeltaIndex<'_>>)> =
            VecDeque::with_capacity(window + 1);
        for &i in slice {
            let target_obj = &entries_ref[i].obj;
            let target = &target_obj.payload;
            let target_kind = target_obj.kind;
            let mut best: Option<(usize, usize, Vec<u8>)> = None;

            if target.len() >= 50 {
                let max_size = target.len() / 2 - 20;
                for (j, j_depth, j_idx) in win.iter_mut().rev() {
                    if *j_depth >= max_depth {
                        continue;
                    }
                    let base_obj = &entries_ref[*j].obj;
                    if base_obj.kind != target_kind {
                        break;
                    }
                    let base = &base_obj.payload;
                    if base.len() < 16
                        || base.len() > target.len().saturating_mul(32)
                        || target.len() > base.len().saturating_mul(32)
                    {
                        continue;
                    }
                    let scaled_max = max_size * (max_depth - *j_depth) / (max_depth + 1);
                    if scaled_max <= 2 {
                        continue;
                    }
                    let limit = best
                        .as_ref()
                        .map_or(scaled_max, |(_, _, d)| d.len().min(scaled_max));
                    if target.len() > base.len() && target.len() - base.len() >= limit {
                        continue;
                    }
                    if j_idx.is_none() {
                        *j_idx = DeltaIndex::build(base);
                    }
                    if let Some(idx) = j_idx.as_ref() {
                        if let Some(d) = idx.create_delta(target, limit) {
                            best = Some((*j, *j_depth + 1, d));
                        }
                    }
                }
            }

            let my_depth = if let Some((base_idx, d_depth, delta)) = best {
                found.push((i, base_idx, delta));
                d_depth
            } else {
                0
            };
            if win.len() == window {
                win.pop_front();
            }
            win.push_back((i, my_depth, None));
        }
        found
    };

    let all_found: Vec<Vec<(usize, usize, Vec<u8>)>> = if ranges.len() == 1 {
        vec![run_slice(order_ref)]
    } else {
        std::thread::scope(|s| {
            let handles: Vec<_> = ranges
                .iter()
                .map(|&(lo, hi)| s.spawn(move || run_slice(&order_ref[lo..hi])))
                .collect();
            let mut out = Vec::with_capacity(handles.len());
            for h in handles {
                out.push(
                    h.join()
                        .map_err(|_| CliError::fatal("delta search worker panicked"))?,
                );
            }
            Ok::<_, CliError>(out)
        })?
    };

    for batch in all_found {
        for (target_idx, base_idx, delta) in batch {
            entries[target_idx].delta = Some((base_idx, delta));
        }
    }
    Ok(())
}

/// Topological pack write order: commits, tags, trees, blobs, with every delta
/// base emitted strictly before any object depending on it.
fn compute_write_order(entries: &[Entry]) -> Vec<usize> {
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|i| kind_rank(entries[*i].obj.kind));
    let mut write_order = Vec::with_capacity(entries.len());
    let mut placed = vec![false; entries.len()];
    let mut stack: Vec<usize> = Vec::new();
    for &start in &order {
        if placed[start] {
            continue;
        }
        stack.push(start);
        while let Some(&i) = stack.last() {
            if placed[i] {
                stack.pop();
                continue;
            }
            if let Some((b, _)) = &entries[i].delta {
                if !placed[*b] {
                    stack.push(*b);
                    continue;
                }
            }
            stack.pop();
            placed[i] = true;
            write_order.push(i);
        }
    }
    write_order
}

/// Compress and stream `entries` in `write_order` into `writer` using bounded
/// batches (`<= 16 MiB` uncompressed or `<= 2048` objects) so peak compressed
/// staging RAM stays well under 64 MiB.
fn stream_entries_batched<W: Write>(
    writer: &mut StreamingPackWriter<W>,
    entries: &[Entry],
    write_order: &[usize],
    ofs_delta: bool,
    level: Option<u32>,
    threads: usize,
) -> CliResult<usize> {
    if write_order.is_empty() {
        return Ok(0);
    }
    let mut deltas = 0usize;
    let mut cursor = 0usize;
    let mut single_comp = PackCompressor::new(level);
    let mut single_scratch: Vec<u8> = Vec::new();

    while cursor < write_order.len() {
        let mut batch_end = cursor;
        let mut batch_bytes = 0usize;
        while batch_end < write_order.len() && (batch_end - cursor) < DEFLATE_BATCH_MAX_OBJECTS {
            let e = &entries[write_order[batch_end]];
            let sz = match &e.delta {
                Some((_, d)) => d.len(),
                None => e.obj.payload.len(),
            };
            if batch_end > cursor && batch_bytes.saturating_add(sz) > DEFLATE_BATCH_MAX_BYTES {
                break;
            }
            batch_bytes = batch_bytes.saturating_add(sz);
            batch_end += 1;
        }
        let batch = &write_order[cursor..batch_end];
        let n_workers = threads.min((batch.len() / 32).max(1)).max(1);

        if n_workers == 1 {
            for &i in batch {
                let e = &entries[i];
                let raw: &[u8] = match &e.delta {
                    Some((_, d)) => d,
                    None => &e.obj.payload,
                };
                single_comp.compress_into(raw, &mut single_scratch)?;
                deltas += emit_precompressed_entry(writer, entries, e, &single_scratch, ofs_delta)?;
                if single_scratch.capacity() > MAX_SCRATCH_CAP {
                    single_scratch = Vec::new();
                }
            }
        } else {
            let chunk_size = batch.len().div_ceil(n_workers);
            let compressed_chunks: Vec<Vec<Vec<u8>>> = std::thread::scope(|s| {
                let handles: Vec<_> = batch
                    .chunks(chunk_size)
                    .map(|chunk| {
                        s.spawn(move || -> Result<Vec<Vec<u8>>, arks_pack::PackError> {
                            let mut comp = PackCompressor::new(level);
                            let mut out = Vec::with_capacity(chunk.len());
                            for &i in chunk {
                                let raw: &[u8] = match &entries[i].delta {
                                    Some((_, d)) => d,
                                    None => &entries[i].obj.payload,
                                };
                                out.push(comp.compress(raw)?);
                            }
                            Ok(out)
                        })
                    })
                    .collect();
                let mut parts = Vec::with_capacity(handles.len());
                for h in handles {
                    let part = h
                        .join()
                        .map_err(|_| CliError::fatal("pack deflate worker panicked"))??;
                    parts.push(part);
                }
                Ok::<_, CliError>(parts)
            })?;

            let mut idx_iter = batch.iter();
            for part in &compressed_chunks {
                for z in part {
                    if let Some(&i) = idx_iter.next() {
                        let e = &entries[i];
                        deltas += emit_precompressed_entry(writer, entries, e, z, ofs_delta)?;
                    }
                }
            }
        }
        cursor = batch_end;
    }
    Ok(deltas)
}

#[inline]
fn emit_precompressed_entry<W: Write>(
    writer: &mut StreamingPackWriter<W>,
    entries: &[Entry],
    e: &Entry,
    compressed: &[u8],
    ofs_delta: bool,
) -> CliResult<usize> {
    match &e.delta {
        Some((b, d)) => {
            if ofs_delta {
                let base_off = writer
                    .offset_of(&entries[*b].oid)
                    .ok_or(arks_pack::PackError::BadOfsOffset)?;
                writer.add_ofs_delta_precompressed(e.oid, base_off, d.len(), compressed)?;
            } else {
                writer.add_ref_delta_precompressed(e.oid, entries[*b].oid, d.len(), compressed)?;
            }
            Ok(1)
        }
        None => {
            writer.add_full_precompressed(e.oid, e.obj.kind, e.obj.payload.len(), compressed)?;
            Ok(0)
        }
    }
}

/// Stream a single pack directly to `sink` using bounded parallel deflate batches.
fn assemble_single_pack<W: Write>(
    sink: W,
    format: arks_hash::ObjectFormat,
    entries: &[Entry],
    ofs_delta: bool,
    level: Option<u32>,
    threads: usize,
) -> CliResult<(StreamedPack<W>, usize)> {
    let write_order = compute_write_order(entries);
    let count =
        u32::try_from(write_order.len()).map_err(|_| arks_pack::PackError::CountOverflow)?;
    let mut writer = StreamingPackWriter::new(sink, format, count, level)?;
    let deltas = stream_entries_batched(
        &mut writer,
        entries,
        &write_order,
        ofs_delta,
        level,
        threads,
    )?;
    let streamed = writer.finish()?;
    Ok((streamed, deltas))
}

/// Positional 64 KiB windowed reader for reusing compressed slices from `> 32 MiB`
/// source packs without loading the full packfile into memory.
struct PositionalPackReader {
    file: fs::File,
    pack_len: u64,
    win_start: u64,
    win_len: usize,
    win_buf: Vec<u8>,
    scratch: Vec<u8>,
}

impl PositionalPackReader {
    fn new(file: &fs::File, pack_len: u64) -> CliResult<Self> {
        Ok(Self {
            file: file.try_clone()?,
            pack_len,
            win_start: 0,
            win_len: 0,
            win_buf: Vec::new(),
            scratch: Vec::new(),
        })
    }

    fn read_slice(&mut self, offset: u64, len: u64) -> CliResult<&[u8]> {
        let len_usize = usize::try_from(len).map_err(|_| arks_pack::PackError::SizeOverflow)?;
        if offset
            .checked_add(len)
            .is_none_or(|end| end > self.pack_len)
        {
            return Err(arks_pack::PackError::Truncated.into());
        }
        if len_usize <= STREAM_COPY_CHUNK {
            if self.scratch.capacity() > MAX_SCRATCH_CAP {
                self.scratch = Vec::new();
            }
            let win_end = self.win_start.saturating_add(self.win_len as u64);
            if offset >= self.win_start && offset + len <= win_end {
                let rel = (offset - self.win_start) as usize;
                return Ok(&self.win_buf[rel..rel + len_usize]);
            }
            let avail = (self.pack_len - offset).min(STREAM_COPY_CHUNK as u64) as usize;
            self.win_buf.resize(avail, 0);
            read_exact_pos(&mut self.file, offset, &mut self.win_buf)?;
            self.win_start = offset;
            self.win_len = avail;
            return Ok(&self.win_buf[..len_usize]);
        }
        if self.scratch.capacity() > MAX_SCRATCH_CAP && len_usize <= MAX_SCRATCH_CAP {
            self.scratch = Vec::new();
        }
        self.scratch.resize(len_usize, 0);
        let mut done = 0usize;
        while done < len_usize {
            let take = (len_usize - done).min(STREAM_COPY_CHUNK);
            read_exact_pos(
                &mut self.file,
                offset + done as u64,
                &mut self.scratch[done..done + take],
            )?;
            done += take;
        }
        Ok(&self.scratch[..len_usize])
    }
}

fn read_exact_pos(file: &mut fs::File, offset: u64, buf: &mut [u8]) -> CliResult<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::FileExt;
        file.read_exact_at(buf, offset)?;
        Ok(())
    }
    #[cfg(not(unix))]
    {
        use std::io::Read;
        file.seek(SeekFrom::Start(offset))?;
        file.read_exact(buf)?;
        Ok(())
    }
}

enum SourceStorage {
    Mem(Vec<u8>),
    File(fs::File, u64),
}

enum PackScan<'a> {
    Mem(Vec<ReusablePackEntry<'a>>),
    File {
        file: &'a fs::File,
        pack_len: u64,
        entries: Vec<ReusableFileEntry>,
    },
}

impl PackScan<'_> {
    fn len(&self) -> usize {
        match self {
            Self::Mem(v) => v.len(),
            Self::File { entries, .. } => entries.len(),
        }
    }

    #[inline]
    fn meta(&self, i: usize) -> (Oid, u64, ReusableRepr) {
        match self {
            Self::Mem(v) => {
                let e = &v[i];
                (e.oid, e.raw_len, e.repr)
            }
            Self::File { entries, .. } => {
                let e = &entries[i];
                (e.oid, e.raw_len, e.repr)
            }
        }
    }

    fn emit_into<W: Write>(
        &self,
        i: usize,
        kind: ObjectKind,
        base_offset: Option<u64>,
        reader: &mut Option<PositionalPackReader>,
        writer: &mut StreamingPackWriter<W>,
    ) -> CliResult<u64> {
        let (oid, raw_len_u64, _repr) = self.meta(i);
        let raw_len =
            usize::try_from(raw_len_u64).map_err(|_| arks_pack::PackError::SizeOverflow)?;
        let compressed: &[u8] = match self {
            Self::Mem(v) => v[i].compressed,
            Self::File { entries, .. } => {
                let fe = &entries[i];
                let r = reader
                    .as_mut()
                    .ok_or_else(|| CliError::fatal("missing positional source pack reader"))?;
                r.read_slice(fe.data_offset, fe.data_len)?
            }
        };
        let off = match base_offset {
            Some(base_off) => {
                writer.add_ofs_delta_precompressed(oid, base_off, raw_len, compressed)?
            }
            None => writer.add_full_precompressed(oid, kind, raw_len, compressed)?,
        };
        Ok(off)
    }
}

/// Build one streaming deltified pack (`OBJ_OFS_DELTA`) into a temporary file
/// in `pack_dir` for `arks repack`, reusing already-compressed objects and
/// deltas from `source_packs` (using already-loaded `PackIndexView`s, O(N)
/// single-pass `base_idx` delta validation, and zero full-pack reads for
/// source packs `> 32 MiB`).
#[allow(clippy::too_many_arguments)]
pub(crate) fn build_repack_pack(
    repo: &Repository,
    pack_dir: &Path,
    wants: &[(Oid, u32)],
    source_packs: &[SourcePack<'_>],
    reuse_object: bool,
    reuse_delta: bool,
    window: usize,
    depth: usize,
    threads: usize,
    level: Option<u32>,
    collect_kinds: bool,
) -> CliResult<Option<RepackWritten>> {
    if wants.is_empty() {
        return Ok(None);
    }
    let format = repo.object_format();

    let mut want_set = OidHashSet::with_capacity_and_hasher(wants.len(), OidPrefixBuildHasher);
    for &(oid, _) in wants {
        want_set.insert(oid);
    }
    let want_count = want_set.len();

    // Open source packs: <= 32 MiB in memory, > 32 MiB file-backed via positional reads.
    let mut storages: Vec<(SourceStorage, &PackIndexView)> = Vec::new();
    if reuse_object && !source_packs.is_empty() {
        for sp in source_packs {
            let pack_path = sp.base.with_extension("pack");
            let Ok(meta) = fs::metadata(&pack_path) else {
                continue;
            };
            let pack_len = meta.len();
            if pack_len > LARGE_SOURCE_PACK_BYTES {
                let Ok(file) = fs::File::open(&pack_path) else {
                    continue;
                };
                storages.push((SourceStorage::File(file, pack_len), sp.view));
            } else {
                let Ok(bytes) = fs::read(&pack_path) else {
                    continue;
                };
                storages.push((SourceStorage::Mem(bytes), sp.view));
            }
        }
    }

    let mut scans: Vec<PackScan<'_>> = Vec::with_capacity(storages.len());
    for (storage, view) in &storages {
        match storage {
            SourceStorage::Mem(bytes) => {
                if let Ok(entries) = scan_reusable_entries(bytes, view) {
                    scans.push(PackScan::Mem(entries));
                }
            }
            SourceStorage::File(file, pack_len) => {
                if let Ok(entries) = scan_reusable_entries_file(file, *pack_len, view, format) {
                    scans.push(PackScan::File {
                        file,
                        pack_len: *pack_len,
                        entries,
                    });
                }
            }
        }
    }

    let max_depth_u16 = u16::try_from(depth).unwrap_or(u16::MAX);
    let eff_level = level.or(Some(1));

    // Single-source-pack O(N) forward-pass fast path (handles `deep_repack_1000`
    // 100%-reused packs and single-pack + fresh-objects repacks with zero
    // HashMap chain rebuilding or topological sort for reused entries).
    if scans.len() == 1 {
        let scan = &scans[0];
        let n = scan.len();
        let mut state: Vec<Option<(ObjectKind, u16)>> = vec![None; n];
        let mut accepted_count = 0usize;
        let mut has_ref_delta_wanted = false;

        for i in 0..n {
            let (oid, _, repr) = scan.meta(i);
            if !want_set.contains(&oid) {
                continue;
            }
            match repr {
                ReusableRepr::Full(kind) => {
                    state[i] = Some((kind, 0));
                    accepted_count += 1;
                }
                ReusableRepr::Delta {
                    base_idx: Some(pos),
                    ..
                } if reuse_delta => {
                    if let Some((base_kind, base_depth)) = state[pos] {
                        if base_depth < max_depth_u16 {
                            state[i] = Some((base_kind, base_depth + 1));
                            accepted_count += 1;
                        }
                    }
                }
                ReusableRepr::Delta {
                    base_oid,
                    base_idx: None,
                } if reuse_delta && want_set.contains(&base_oid) => {
                    has_ref_delta_wanted = true;
                }
                _ => {}
            }
        }

        if !has_ref_delta_wanted {
            // Fast path A: 100% of wants reused from this single pack in exact pack-offset order.
            if accepted_count == want_count {
                let mut pos_reader = match scan {
                    PackScan::File { file, pack_len, .. } => {
                        Some(PositionalPackReader::new(file, *pack_len)?)
                    }
                    PackScan::Mem(_) => None,
                };
                let (tmp, file) = TempPackFile::create(pack_dir)?;
                let count = u32::try_from(accepted_count)
                    .map_err(|_| arks_pack::PackError::CountOverflow)?;
                let mut writer = StreamingPackWriter::new(file, format, count, eff_level)?;
                let mut out_offsets = vec![0u64; n];
                let mut kinds = if collect_kinds {
                    OidHashMap::with_capacity_and_hasher(accepted_count, OidPrefixBuildHasher)
                } else {
                    OidHashMap::default()
                };
                for i in 0..n {
                    let Some((kind, _)) = state[i] else {
                        continue;
                    };
                    let (oid, _, repr) = scan.meta(i);
                    let base_off = match repr {
                        ReusableRepr::Full(_) => None,
                        ReusableRepr::Delta {
                            base_idx: Some(pos),
                            ..
                        } => Some(out_offsets[pos]),
                        ReusableRepr::Delta { base_idx: None, .. } => None,
                    };
                    let off = scan.emit_into(i, kind, base_off, &mut pos_reader, &mut writer)?;
                    out_offsets[i] = off;
                    if collect_kinds {
                        kinds.insert(oid, kind);
                    }
                }
                let streamed = writer.finish()?;
                drop(streamed.writer);
                return Ok(Some(RepackWritten {
                    temp_pack: tmp,
                    entries: streamed.entries,
                    checksum: streamed.checksum,
                    kinds,
                }));
            }

            // Fast path B: single source pack + fresh objects; reused entries still stream
            // directly in pack-offset order with zero HashMap chain rebuilding.
            let mut reused_set =
                OidHashSet::with_capacity_and_hasher(accepted_count, OidPrefixBuildHasher);
            for (i, st) in state.iter().enumerate() {
                if st.is_some() {
                    reused_set.insert(scan.meta(i).0);
                }
            }
            let fresh_wants: Vec<(Oid, u32)> = wants
                .iter()
                .copied()
                .filter(|(o, _)| !reused_set.contains(o))
                .collect();
            let mut fresh_entries =
                load_entries_parallel(repo, &fresh_wants, "allow-any", threads)?;
            if accepted_count == 0 && fresh_entries.is_empty() {
                return Ok(None);
            }
            find_deltas_parallel(&mut fresh_entries, window, depth, threads)?;
            let fresh_order = compute_write_order(&fresh_entries);
            let total_count = accepted_count + fresh_order.len();
            let count =
                u32::try_from(total_count).map_err(|_| arks_pack::PackError::CountOverflow)?;

            let mut pos_reader = match scan {
                PackScan::File { file, pack_len, .. } => {
                    Some(PositionalPackReader::new(file, *pack_len)?)
                }
                PackScan::Mem(_) => None,
            };
            let (tmp, file) = TempPackFile::create(pack_dir)?;
            let mut writer = StreamingPackWriter::new(file, format, count, eff_level)?;
            let mut out_offsets = vec![0u64; n];
            let mut kinds = if collect_kinds {
                OidHashMap::with_capacity_and_hasher(total_count, OidPrefixBuildHasher)
            } else {
                OidHashMap::default()
            };
            for i in 0..n {
                let Some((kind, _)) = state[i] else {
                    continue;
                };
                let (oid, _, repr) = scan.meta(i);
                let base_off = match repr {
                    ReusableRepr::Full(_) => None,
                    ReusableRepr::Delta {
                        base_idx: Some(pos),
                        ..
                    } => Some(out_offsets[pos]),
                    ReusableRepr::Delta { base_idx: None, .. } => None,
                };
                let off = scan.emit_into(i, kind, base_off, &mut pos_reader, &mut writer)?;
                out_offsets[i] = off;
                if collect_kinds {
                    kinds.insert(oid, kind);
                }
            }
            stream_entries_batched(
                &mut writer,
                &fresh_entries,
                &fresh_order,
                true,
                eff_level,
                threads,
            )?;
            if collect_kinds {
                for &i in &fresh_order {
                    kinds.insert(fresh_entries[i].oid, fresh_entries[i].obj.kind);
                }
            }
            let streamed = writer.finish()?;
            drop(streamed.writer);
            return Ok(Some(RepackWritten {
                temp_pack: tmp,
                entries: streamed.entries,
                checksum: streamed.checksum,
                kinds,
            }));
        }
    }

    // General path: zero, multiple, or REF_DELTA-bearing source packs.
    // Forward O(N) pass per pack using `base_idx` + `OidHashMap`.
    #[derive(Clone, Copy)]
    struct ClaimedEntry {
        pack_idx: usize,
        entry_idx: usize,
        kind: ObjectKind,
        depth: u16,
        base_oid: Option<Oid>,
    }

    let mut claimed: OidHashMap<ClaimedEntry> =
        OidHashMap::with_capacity_and_hasher(want_count.min(65_536), OidPrefixBuildHasher);
    let mut deferred_ref: OidHashMap<(usize, usize, Oid)> = OidHashMap::default();

    for (p_idx, scan) in scans.iter().enumerate() {
        let n = scan.len();
        let mut state: Vec<Option<(ObjectKind, u16)>> = vec![None; n];
        for i in 0..n {
            let (oid, _, repr) = scan.meta(i);
            if !want_set.contains(&oid) || claimed.contains_key(&oid) {
                continue;
            }
            match repr {
                ReusableRepr::Full(kind) => {
                    state[i] = Some((kind, 0));
                    claimed.insert(
                        oid,
                        ClaimedEntry {
                            pack_idx: p_idx,
                            entry_idx: i,
                            kind,
                            depth: 0,
                            base_oid: None,
                        },
                    );
                }
                ReusableRepr::Delta {
                    base_oid,
                    base_idx: Some(pos),
                } if reuse_delta => {
                    let base_info =
                        state[pos].or_else(|| claimed.get(&base_oid).map(|c| (c.kind, c.depth)));
                    if let Some((base_kind, base_depth)) = base_info {
                        if base_depth < max_depth_u16 {
                            let d = base_depth + 1;
                            state[i] = Some((base_kind, d));
                            claimed.insert(
                                oid,
                                ClaimedEntry {
                                    pack_idx: p_idx,
                                    entry_idx: i,
                                    kind: base_kind,
                                    depth: d,
                                    base_oid: Some(base_oid),
                                },
                            );
                        }
                    }
                }
                ReusableRepr::Delta {
                    base_oid,
                    base_idx: None,
                } if reuse_delta && want_set.contains(&base_oid) => {
                    deferred_ref.entry(oid).or_insert((p_idx, i, base_oid));
                }
                _ => {}
            }
        }
    }

    // Resolve any rare `OBJ_REF_DELTA` chains with strict cycle and depth bounds.
    if !deferred_ref.is_empty() {
        let candidates: Vec<Oid> = deferred_ref.keys().copied().collect();
        let mut chain_buf: Vec<(Oid, usize, usize, Oid)> = Vec::new();
        for start_oid in candidates {
            if claimed.contains_key(&start_oid) {
                continue;
            }
            chain_buf.clear();
            let mut cur = start_oid;
            let resolved: Option<(ObjectKind, u16)> = loop {
                if let Some(c) = claimed.get(&cur) {
                    break Some((c.kind, c.depth));
                }
                let Some(&(p_idx, e_idx, base_oid)) = deferred_ref.get(&cur) else {
                    break None;
                };
                if base_oid == cur
                    || chain_buf.len() >= depth
                    || chain_buf.iter().any(|(o, _, _, _)| *o == cur)
                {
                    break None;
                }
                chain_buf.push((cur, p_idx, e_idx, base_oid));
                cur = base_oid;
            };
            if let Some((kind, mut cur_depth)) = resolved {
                let total_depth = usize::from(cur_depth) + chain_buf.len();
                if total_depth <= depth && total_depth <= usize::from(max_depth_u16) {
                    for &(oid, p_idx, e_idx, base_oid) in chain_buf.iter().rev() {
                        cur_depth += 1;
                        claimed.insert(
                            oid,
                            ClaimedEntry {
                                pack_idx: p_idx,
                                entry_idx: e_idx,
                                kind,
                                depth: cur_depth,
                                base_oid: Some(base_oid),
                            },
                        );
                    }
                }
            }
        }
    }

    let fresh_wants: Vec<(Oid, u32)> = wants
        .iter()
        .copied()
        .filter(|(o, _)| !claimed.contains_key(o))
        .collect();
    let mut fresh_entries = load_entries_parallel(repo, &fresh_wants, "allow-any", threads)?;
    if claimed.is_empty() && fresh_entries.is_empty() {
        return Ok(None);
    }

    find_deltas_parallel(&mut fresh_entries, window, depth, threads)?;
    let fresh_order = compute_write_order(&fresh_entries);

    // Topologically order reused entries (commits, tags, trees, blobs; bases first).
    let mut accepted_reused: Vec<Oid> = claimed.keys().copied().collect();
    accepted_reused.sort_by_key(|o| claimed.get(o).map_or(u8::MAX, |c| kind_rank(c.kind)));
    let mut reused_order: Vec<Oid> = Vec::with_capacity(accepted_reused.len());
    let mut reused_placed =
        OidHashSet::with_capacity_and_hasher(accepted_reused.len(), OidPrefixBuildHasher);
    let mut rstack: Vec<Oid> = Vec::new();
    for &start in &accepted_reused {
        if reused_placed.contains(&start) {
            continue;
        }
        rstack.push(start);
        while let Some(&o) = rstack.last() {
            if reused_placed.contains(&o) {
                rstack.pop();
                continue;
            }
            if let Some(c) = claimed.get(&o) {
                if let Some(base_oid) = c.base_oid {
                    if !reused_placed.contains(&base_oid) {
                        rstack.push(base_oid);
                        continue;
                    }
                }
            }
            rstack.pop();
            reused_placed.insert(o);
            reused_order.push(o);
        }
    }

    let total_count = reused_order.len() + fresh_order.len();
    let count = u32::try_from(total_count).map_err(|_| arks_pack::PackError::CountOverflow)?;

    let mut pos_readers: Vec<Option<PositionalPackReader>> = Vec::with_capacity(scans.len());
    for scan in &scans {
        match scan {
            PackScan::File { file, pack_len, .. } => {
                pos_readers.push(Some(PositionalPackReader::new(file, *pack_len)?));
            }
            PackScan::Mem(_) => pos_readers.push(None),
        }
    }

    let (tmp, file) = TempPackFile::create(pack_dir)?;
    let mut writer = StreamingPackWriter::new(file, format, count, eff_level)?;
    let mut kinds = if collect_kinds {
        OidHashMap::with_capacity_and_hasher(total_count, OidPrefixBuildHasher)
    } else {
        OidHashMap::default()
    };

    for o in &reused_order {
        let Some(&c) = claimed.get(o) else {
            continue;
        };
        let base_off = match c.base_oid {
            Some(base) => Some(
                writer
                    .offset_of(&base)
                    .ok_or(arks_pack::PackError::BadOfsOffset)?,
            ),
            None => None,
        };
        scans[c.pack_idx].emit_into(
            c.entry_idx,
            c.kind,
            base_off,
            &mut pos_readers[c.pack_idx],
            &mut writer,
        )?;
        if collect_kinds {
            kinds.insert(*o, c.kind);
        }
    }

    stream_entries_batched(
        &mut writer,
        &fresh_entries,
        &fresh_order,
        true,
        eff_level,
        threads,
    )?;
    if collect_kinds {
        for &i in &fresh_order {
            kinds.insert(fresh_entries[i].oid, fresh_entries[i].obj.kind);
        }
    }
    let streamed = writer.finish()?;
    drop(streamed.writer);
    Ok(Some(RepackWritten {
        temp_pack: tmp,
        entries: streamed.entries,
        checksum: streamed.checksum,
        kinds,
    }))
}

struct DiskPackCtx<'a> {
    repo: &'a Repository,
    opts: &'a Opts,
    base: &'a str,
    write_rev: bool,
    mtimes: Option<&'a HashMap<Oid, u32>>,
    kind_map: &'a OidHashMap<ObjectKind>,
}

fn finalize_disk_pack(
    ctx: &DiskPackCtx<'_>,
    tmp: TempPackFile,
    entries: Vec<PackIndexEntry>,
    checksum: Vec<u8>,
) -> CliResult<()> {
    let format = ctx.repo.object_format();
    let hex: String = checksum.iter().map(|b| format!("{b:02x}")).collect();
    let stem = format!("{}-{hex}", ctx.base);
    if let Some(parent) = Path::new(&stem).parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent)?;
        }
    }
    let index = PackIndex::from_entries(format, entries, checksum)?;
    tmp.persist(&PathBuf::from(format!("{stem}.pack")))?;
    let idx = if ctx.opts.index_version == 1 {
        arks_pack::encode_idx_v1(&index)?
    } else {
        index.encode()?
    };
    if let Some(m) = ctx.mtimes {
        fs::write(
            format!("{stem}.mtimes"),
            arks_pack::encode_mtimes(&index, m),
        )?;
    }
    if ctx.write_rev || ctx.mtimes.is_some() || ctx.opts.write_bitmap {
        fs::write(format!("{stem}.rev"), arks_pack::encode_rev(&index))?;
    }
    if ctx.opts.write_bitmap {
        let kinds = entries_kinds(ctx.repo, &index, ctx.kind_map);
        let bitmap = crate::cmd::pack_bitmap::encode(ctx.repo, &index, &kinds)?;
        fs::write(format!("{stem}.bitmap"), bitmap)?;
    }
    fs::write(format!("{stem}.idx"), idx)?;
    println!("{hex}");
    Ok(())
}

fn stream_file_to_stdout(file: &mut fs::File) -> CliResult<()> {
    use std::io::Read;
    file.seek(SeekFrom::Start(0))?;
    let mut out = io::stdout().lock();
    let mut buf = vec![0u8; STREAM_COPY_CHUNK];
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        out.write_all(&buf[..n])?;
    }
    out.flush()?;
    Ok(())
}

fn write_packs(
    repo: &Repository,
    o: &Opts,
    wants: &[Want],
    argv: &[String],
    mtimes: Option<&HashMap<Oid, u32>>,
) -> CliResult<()> {
    let format = repo.object_format();
    let want_hashes: Vec<(Oid, u32)> = wants
        .iter()
        .map(|w| {
            let nh = w
                .name_hash
                .unwrap_or_else(|| pack_name_hash(o.name_hash_version, w.name.as_bytes()));
            (w.oid, nh)
        })
        .collect();
    let mut entries = load_entries_parallel(repo, &want_hashes, &o.missing, o.threads)?;
    if entries.is_empty() && o.non_empty {
        return Ok(());
    }
    find_deltas_parallel(&mut entries, o.window, o.depth, o.threads)?;

    let kind_map: OidHashMap<ObjectKind> = if o.write_bitmap && !o.stdout {
        let mut m = OidHashMap::with_capacity_and_hasher(entries.len(), OidPrefixBuildHasher);
        for e in &entries {
            m.insert(e.oid, e.obj.kind);
        }
        m
    } else {
        OidHashMap::default()
    };

    let write_rev = !o.stdout
        && arks_config::ConfigSet::load(Some(repo.common_dir()))
            .get("pack.writeReverseIndex")
            .is_some_and(|v| {
                matches!(v.to_ascii_lowercase().as_str(), "true" | "yes" | "on" | "1")
            });

    if o.max_pack_size == 0 {
        let total = entries.len();
        if o.stdout {
            let stdout = io::stdout().lock();
            let (_streamed, deltas) =
                assemble_single_pack(stdout, format, &entries, o.ofs_delta, o.level, o.threads)?;
            if o.progress && !o.quiet {
                eprintln!("Total {total} (delta {deltas}), reused 0 (delta 0), pack-reused 0");
            }
            return Ok(());
        }
        let base = &argv[0];
        let tmp_dir = parent_dir_for_base(base);
        let (tmp, file) = TempPackFile::create(&tmp_dir)?;
        let (streamed, deltas) =
            assemble_single_pack(file, format, &entries, o.ofs_delta, o.level, o.threads)?;
        drop(streamed.writer);
        if o.progress && !o.quiet {
            eprintln!("Total {total} (delta {deltas}), reused 0 (delta 0), pack-reused 0");
        }
        let ctx = DiskPackCtx {
            repo,
            opts: o,
            base,
            write_rev,
            mtimes,
            kind_map: &kind_map,
        };
        return finalize_disk_pack(&ctx, tmp, streamed.entries, streamed.checksum);
    }

    // Split-pack streaming path (`--max-pack-size`): each pack streams into a
    // seekable `TempPackFile` and finalizes via `finish_patching_count()`.
    let tmp_dir = if o.stdout {
        std::env::temp_dir()
    } else {
        parent_dir_for_base(&argv[0])
    };
    let mut order: Vec<usize> = (0..entries.len()).collect();
    order.sort_by_key(|i| kind_rank(entries[*i].obj.kind));
    let (mut cur_tmp, first_file) = TempPackFile::create(&tmp_dir)?;
    let mut writer = StreamingPackWriter::new(first_file, format, 0, o.level)?;
    let mut pack_idx = 0usize;
    let mut placed: Vec<Option<usize>> = vec![None; entries.len()];
    let mut stack: Vec<usize> = Vec::new();
    let (mut deltas, mut total) = (0usize, 0usize);

    let disk_ctx = (!o.stdout).then(|| DiskPackCtx {
        repo,
        opts: o,
        base: &argv[0],
        write_rev,
        mtimes,
        kind_map: &kind_map,
    });
    let finish_split = |tmp: TempPackFile, sw: StreamingPackWriter<fs::File>| -> CliResult<()> {
        let mut streamed = sw.finish_patching_count()?;
        if let Some(ref ctx) = disk_ctx {
            drop(streamed.writer);
            finalize_disk_pack(ctx, tmp, streamed.entries, streamed.checksum)
        } else {
            stream_file_to_stdout(&mut streamed.writer)?;
            drop(streamed.writer);
            drop(tmp);
            Ok(())
        }
    };

    for &start in &order {
        stack.push(start);
        while let Some(&i) = stack.last() {
            if placed[i].is_some() {
                stack.pop();
                continue;
            }
            if let Some((b, _)) = &entries[i].delta {
                if placed[*b].is_none() {
                    stack.push(*b);
                    continue;
                }
            }
            stack.pop();
            if writer.entry_count() > 0 && writer.bytes_written() >= o.max_pack_size {
                let (next_tmp, next_file) = TempPackFile::create(&tmp_dir)?;
                let next_writer = StreamingPackWriter::new(next_file, format, 0, o.level)?;
                let full_tmp = std::mem::replace(&mut cur_tmp, next_tmp);
                let full_writer = std::mem::replace(&mut writer, next_writer);
                finish_split(full_tmp, full_writer)?;
                pack_idx += 1;
            }
            let e = &entries[i];
            match &e.delta {
                Some((b, d)) if placed[*b] == Some(pack_idx) => {
                    if o.ofs_delta {
                        if let Some(base_off) = writer.offset_of(&entries[*b].oid) {
                            writer.add_ofs_delta(e.oid, base_off, d)?;
                            deltas += 1;
                        } else {
                            writer.add_full(e.oid, e.obj.kind, &e.obj.payload)?;
                        }
                    } else {
                        writer.add_ref_delta(e.oid, entries[*b].oid, d)?;
                        deltas += 1;
                    }
                }
                _ => {
                    writer.add_full(e.oid, e.obj.kind, &e.obj.payload)?;
                }
            }
            total += 1;
            placed[i] = Some(pack_idx);
        }
    }
    finish_split(cur_tmp, writer)?;
    if o.progress && !o.quiet {
        eprintln!("Total {total} (delta {deltas}), reused 0 (delta 0), pack-reused 0");
    }
    Ok(())
}

fn entries_kinds(
    repo: &Repository,
    index: &PackIndex,
    kind_map: &OidHashMap<ObjectKind>,
) -> Vec<ObjectKind> {
    index
        .entries
        .iter()
        .map(|e| {
            kind_map
                .get(&e.oid)
                .copied()
                .or_else(|| repo.get_object(&e.oid).map(|o| o.kind).ok())
                .unwrap_or(ObjectKind::Blob)
        })
        .collect()
}
