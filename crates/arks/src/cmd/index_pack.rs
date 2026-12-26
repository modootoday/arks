//! `index-pack`: the index of a pack from a file or from standard input.
//!
//! Primary: <https://git-scm.com/docs/git-index-pack>,
//! <https://git-scm.com/docs/gitformat-pack>. The words are measured with git 2.56.1.

mod read;

use crate::cmd::plumbing_ext::{flush_setting, verify_one_pack};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_config::ConfigSet;
use arks_hash::ObjectFormat;
use arks_pack::{DecodedPack, PackIndex, PackIndexEntry};
use arks_repo::Repository;
use arks_store::pack_files::place_whole;
use std::fs;
use std::io::{ErrorKind, Write};
use std::path::{Path, PathBuf};

const USAGE: &str = "usage: git index-pack [-v] [-o <index-file>] [--keep | --keep=<msg>] [--[no-]rev-index] [--verify] (<pack-file> | --stdin [--fix-thin] [<pack-file>])";

fn usage() -> CliError {
    CliError::Exit(129, USAGE.into())
}

#[derive(Default)]
struct Opts {
    pack: Option<String>,
    index: Option<String>,
    stdin: bool,
    fix_thin: bool,
    verify: bool,
    /// `Some(true)` for the totals only.
    stat: Option<bool>,
    keep: Option<String>,
    rev: Option<bool>,
    verbose: bool,
    format: Option<ObjectFormat>,
    version: Option<u32>,
    /// Offsets above this one go into the table for large ones.
    large_above: Option<u64>,
    max_size: u64,
    /// Version and count, for a pack that comes without its header.
    header: Option<(u32, u32)>,
}

fn options(args: &[String]) -> CliResult<Opts> {
    let mut o = Opts::default();
    let mut rest = args.iter();
    while let Some(arg) = rest.next() {
        if !arg.starts_with('-') {
            if o.pack.replace(arg.clone()).is_some() {
                return Err(usage());
            }
            continue;
        }
        let (name, value) = match arg.split_once('=') {
            Some((name, value)) => (name, Some(value)),
            None => (arg.as_str(), None),
        };
        let line = || match value {
            Some(text) if !text.is_empty() => format!("{text}\n"),
            _ => String::new(),
        };
        match (name, value) {
            ("-h", None) => {
                println!("{USAGE}");
                return Err(CliError::silent(0));
            }
            ("--stdin", None) => o.stdin = true,
            ("--fix-thin", None) => o.fix_thin = true,
            // What is not done must not look as if it had been done.
            (
                "--strict"
                | "--fsck-objects"
                | "--check-self-contained-and-connected"
                | "--promisor",
                _,
            ) => {
                return Err(CliError::Exit(129, format!("unsupported option: {arg}")));
            }
            ("--verify", None) => o.verify = true,
            ("--verify-stat" | "--verify-stat-only", None) => {
                o.verify = true;
                o.stat = Some(name == "--verify-stat-only");
            }
            ("--keep", _) => o.keep = Some(line()),
            ("--rev-index", None) => o.rev = Some(true),
            ("--no-rev-index", None) => o.rev = Some(false),
            ("-v", None) => o.verbose = true,
            ("--show-resolving-progress" | "--report-end-of-input", None) => {}
            ("--threads", Some(count)) if count.parse::<u32>().is_ok() => {}
            ("-o", None) if o.index.is_none() => {
                o.index = Some(rest.next().ok_or_else(usage)?.clone());
            }
            ("--object-format", Some(format)) => {
                o.format = Some(match format {
                    "sha1" => ObjectFormat::Sha1,
                    "sha256" => ObjectFormat::Sha256,
                    _ => {
                        let error = format!("unknown hash algorithm '{format}'");
                        return Err(CliError::fatal(error));
                    }
                });
            }
            ("--index-version", Some(text)) => {
                let bad = || CliError::fatal(format!("bad {arg}"));
                let (version, large) = text.split_once(',').unwrap_or((text, ""));
                let version = version.parse::<u32>().ok().filter(|version| *version <= 2);
                o.version = Some(version.ok_or_else(bad)?);
                if !large.is_empty() {
                    o.large_above = Some(number(large).ok_or_else(bad)?);
                }
            }
            ("--max-input-size", Some(size)) => {
                let end = size.find(|c: char| !c.is_ascii_digit());
                o.max_size = size[..end.unwrap_or(size.len())].parse().unwrap_or(0);
            }
            ("--pack_header", Some(header)) => {
                let bad = || CliError::fatal(format!("bad {arg}"));
                let (version, count) = header.split_once(',').ok_or_else(bad)?;
                let numbers = version.parse().ok().zip(count.parse().ok());
                o.header = Some(numbers.ok_or_else(bad)?);
            }
            _ => return Err(usage()),
        }
    }
    Ok(o)
}

/// A number in decimal, or in hexadecimal after `0x`.
fn number(text: &str) -> Option<u64> {
    match text.strip_prefix("0x") {
        Some(digits) => u64::from_str_radix(digits, 16).ok(),
        None => text.parse().ok(),
    }
}

/// What goes together is checked before anything is read.
fn check(o: &Opts, repo: Option<&Repository>) -> CliResult<()> {
    let refuse = |text: &str| Err(CliError::fatal(text));
    if o.pack.is_none() && !o.stdin {
        return Err(usage());
    }
    if o.fix_thin && !o.stdin {
        return refuse("the option '--fix-thin' requires '--stdin'");
    }
    if o.stdin && repo.is_none() {
        return refuse("--stdin requires a git repository");
    }
    if o.stdin && o.format.is_some() {
        return refuse("options '--object-format' and '--stdin' cannot be used together");
    }
    if o.verify && o.pack.is_none() {
        return refuse("--verify with no packfile name given");
    }
    Ok(())
}

/// `<name>.<to>` for `<name>.<from>`.
fn beside(name: &str, from: &str, to: &str) -> CliResult<String> {
    let base = name.strip_suffix(from).ok_or_else(|| {
        CliError::fatal(format!("packfile name '{name}' does not end with '{from}'"))
    })?;
    Ok(format!("{base}{to}"))
}

pub fn cmd_index_pack(args: &[String]) -> CliResult<()> {
    let o = options(args)?;
    let repo = open_repo().ok();
    check(&o, repo.as_ref())?;
    let common_dir = repo.as_ref().map(|repo| repo.common_dir().to_path_buf());
    let git_dir = repo.as_ref().map(Repository::git_dir);
    let cfg = ConfigSet::load(git_dir);
    let version = match (o.version, cfg.get("pack.indexVersion")) {
        (Some(version), _) => version,
        (None, None) => 2,
        (None, Some(text)) => {
            let version = text
                .trim()
                .parse::<u32>()
                .ok()
                .filter(|version| *version <= 2);
            version.ok_or_else(|| CliError::fatal(format!("bad pack.indexVersion={text}")))?
        }
    };
    let index_path = match (&o.index, &o.pack) {
        (Some(index), _) => Some(index.clone()),
        (None, Some(pack)) => Some(beside(pack, ".pack", ".idx")?),
        (None, None) => None,
    };
    let has_rev =
        o.verify || o.rev.or_else(|| cfg.get_bool("pack.writeReverseIndex")) != Some(false);
    let rev_path = match &index_path {
        Some(index) if has_rev => Some(beside(index, ".idx", ".rev")?),
        _ => None,
    };
    if o.verify {
        return verify(&o, repo.as_ref(), index_path, rev_path);
    }
    refuse_beside_a_writer(&o, repo.as_ref())?;
    let new = o.pack.as_ref().filter(|_| o.stdin);
    let new = new.map(|pack| create(pack)).transpose()?;
    let input = read::input(&o, repo.as_ref(), new)?;
    let format = input.pack.format;
    let entries = input.pack.objects.iter().map(|object| PackIndexEntry {
        oid: object.oid,
        crc32: object.crc32,
        offset: object.offset,
    });
    let index = PackIndex::from_entries(format, entries.collect(), input.pack.checksum.clone())?;
    if o.verbose {
        report(&o, &input.bytes, &index)?;
    }
    let hash: String = index
        .pack_checksum
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    let flush = flush_setting(git_dir);
    let base = match (&common_dir, o.stdin && o.pack.is_none()) {
        (Some(dir), true) => Some(dir.join("objects/pack").join(format!("pack-{hash}"))),
        _ => None,
    };
    let stored = |ending: &str| base.as_ref().map(|base| base.with_extension(ending));
    let named = |name: &Option<String>| name.as_ref().map(PathBuf::from);
    let mut first = "pack";
    if let Some(pack) = stored("pack") {
        store(&pack, "pack", &input.bytes, flush.pack)?;
    } else if let Some(pack) = named(&o.pack).filter(|_| o.stdin) {
        write(&pack, "pack", &input.bytes, flush.pack)?;
    }
    if let Some(text) = &o.keep {
        let place = match &o.pack {
            Some(pack) => Some(PathBuf::from(beside(pack, ".pack", ".keep")?)),
            None => stored("keep"),
        };
        if place.map_or(Ok(false), |place| mark(&place, text))? {
            first = "keep";
        }
    }
    let rev = || arks_pack::encode_rev(&index);
    if let Some(place) = named(&rev_path) {
        write(&place, "rev", &rev(), flush.metadata)?;
    } else if let Some(place) = stored("rev").filter(|_| has_rev) {
        store(&place, "rev", &rev(), flush.metadata)?;
    }
    let bytes = encode(&index, version, o.large_above)?;
    if let Some(place) = named(&index_path) {
        write(&place, "idx", &bytes, flush.metadata)?;
    } else if let Some(place) = stored("idx") {
        store(&place, "idx", &bytes, flush.metadata)?;
    }
    let mut out = std::io::stdout().lock();
    if o.stdin {
        writeln!(out, "{first}\t{hash}")?;
        out.write_all(&input.rest)?;
    } else {
        writeln!(out, "{hash}")?;
    }
    out.flush()?;
    Ok(())
}

fn encode(index: &PackIndex, version: u32, large_above: Option<u64>) -> CliResult<Vec<u8>> {
    Ok(match (version, large_above) {
        (0 | 1, _) => arks_pack::encode_idx_v1(index)?,
        (_, Some(limit)) => index.encode_with_large_above(limit)?,
        (_, None) => index.encode()?,
    })
}

fn cannot_create(place: &str, error: &std::io::Error) -> CliError {
    let text = error.to_string();
    let reason = text.split(" (os error").next().unwrap_or(&text);
    CliError::fatal(format!("unable to create '{place}': {reason}"))
}

/// The file for the pack from standard input, which does not replace one. It stays, as in git, when
/// the pack is refused.
fn create(pack: &str) -> CliResult<fs::File> {
    beside(pack, ".pack", "")?;
    let mut options = fs::OpenOptions::new();
    let file = options.write(true).create_new(true).open(pack);
    file.map_err(|e| match e.kind() {
        ErrorKind::AlreadyExists => {
            CliError::fatal(format!("unable to create '{pack}': File exists"))
        }
        _ => cannot_create(pack, &e),
    })
}

fn write(place: &Path, kind: &str, bytes: &[u8], flush: bool) -> CliResult<()> {
    let dir = place.parent().filter(|dir| !dir.as_os_str().is_empty());
    let found = dir.map_or(Ok(()), |dir| fs::metadata(dir).map(|_| ()));
    let is_ours = dir.is_some_and(|dir| dir.ends_with("objects/pack"));
    let written = found
        .or_else(|e| if is_ours { Ok(()) } else { Err(e) })
        .and_then(|()| place_whole(place, kind, bytes, flush));
    written.map_err(|e| cannot_create(&place.to_string_lossy(), &e))
}

/// A file of the object store has its name from the content of the pack. One that is there with
/// other content is damaged, or an index of another version. It stays, and nobody may be told that
/// the pack is stored: as stock git 2.56.1, which compares the bytes.
fn store(place: &Path, kind: &str, bytes: &[u8], flush: bool) -> CliResult<()> {
    if fs::symlink_metadata(place).is_err() {
        return write(place, kind, bytes, flush);
    }
    if fs::read(place).is_ok_and(|found| found == bytes) {
        return Ok(());
    }
    let place = place.display();
    let text = format!(
        "error: the file '{place}' is there with other content\n\
         fatal: unable to rename temporary '*.{kind}' file to '{place}'"
    );
    Err(CliError::Exit(128, text))
}

/// Write a `.keep` file; one that is there stays as it is. Is it new?
fn mark(place: &Path, text: &str) -> CliResult<bool> {
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    match options.open(place) {
        Ok(mut file) => {
            file.write_all(text.as_bytes())?;
            Ok(true)
        }
        Err(e) if e.kind() == ErrorKind::AlreadyExists => Ok(false),
        Err(e) => Err(cannot_create(&place.to_string_lossy(), &e)),
    }
}

/// The last lines of the progress.
fn report(o: &Opts, pack: &[u8], index: &PackIndex) -> CliResult<()> {
    let count = index.entries.len();
    if count == 0 {
        return Ok(());
    }
    let view = arks_pack::PackIndexView::from_bytes(index.encode()?, index.format)?;
    let entries = arks_pack::scan_reusable_entries(pack, &view)?;
    let is_delta = |entry: &&arks_pack::ReusablePackEntry<'_>| {
        matches!(entry.repr, arks_pack::ReusableRepr::Delta { .. })
    };
    let deltas = entries.iter().filter(is_delta).count();
    let what = if o.stdin { "Receiving" } else { "Indexing" };
    eprintln!("{what} objects: 100% ({count}/{count}), done.");
    if deltas > 0 {
        eprintln!("Resolving deltas: 100% ({deltas}/{deltas}), done.");
    }
    Ok(())
}

/// `--verify`: the pack with the index and the reverse index beside it.
fn verify(
    o: &Opts,
    repo: Option<&Repository>,
    index_path: Option<String>,
    rev_path: Option<String>,
) -> CliResult<()> {
    let index_path = index_path.unwrap_or_default();
    let Ok(found) = fs::read(&index_path) else {
        let what = if o.index.is_some() {
            "pack file"
        } else {
            "pack idx file for"
        };
        return Err(CliError::fatal(format!(
            "Cannot open existing {what} '{index_path}'"
        )));
    };
    let input = read::input(o, repo, None)?;
    let DecodedPack {
        format,
        objects,
        checksum,
    } = &input.pack;
    let entries = objects.iter().map(|object| PackIndexEntry {
        oid: object.oid,
        crc32: object.crc32,
        offset: object.offset,
    });
    let index = PackIndex::from_entries(*format, entries.collect(), checksum.clone())?;
    if o.verbose {
        report(o, &input.bytes, &index)?;
    }
    let bad = |path: &str| CliError::fatal(format!("sha1 file '{path}' validation error"));
    let is_same = found == index.encode()?
        || found == arks_pack::encode_idx_v1(&index)?
        || PackIndex::decode(&found, *format).is_ok_and(|found| found == index);
    if !is_same {
        return Err(bad(&index_path));
    }
    if let Some(rev) = &rev_path
        && fs::read(rev).is_ok_and(|found| found != arks_pack::encode_rev(&index))
    {
        return Err(bad(rev));
    }
    if let (Some(totals), Some(pack)) = (o.stat, &o.pack) {
        let (pack, index) = (Path::new(pack), Path::new(&index_path));
        print!("{}", verify_one_pack(pack, index, *format, true, totals)?);
    }
    Ok(())
}

/// PACK-008: no index beside a program that writes one.
fn refuse_beside_a_writer(o: &Opts, repo: Option<&Repository>) -> CliResult<()> {
    if let Some(pack) = &o.pack {
        let lock = format!("{pack}.lock");
        if Path::new(&lock).is_file() {
            return Err(CliError::Msg(format!(
                "Unable to create '{lock}' (PACK-008 — concurrent index-pack / colliding pack lock refuse; lease ≠ skip)"
            )));
        }
    }
    let dir = repo.map(|repo| repo.common_dir().join("objects/pack"));
    let names = dir.into_iter().flat_map(fs::read_dir).flatten().flatten();
    let mut names = names.map(|entry| entry.file_name().to_string_lossy().into_owned());
    let is_writing = |name: String| {
        name.ends_with(".lock")
            && (name.contains("tmp_pack") || name.ends_with(".pack.lock") || name.contains(".tmp"))
    };
    if names.any(is_writing) {
        return Err(CliError::Msg(
            "PACK-008 — colliding objects/pack/*.tmp / index-pack lock present; refuse concurrent index-pack".into(),
        ));
    }
    Ok(())
}
