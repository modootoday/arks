//! `archive`: tar (stock git's ustar + pax layout), tgz / tar.gz and zip
//! archives of a tree, with `--prefix`, pathspecs, `--add-file`,
//! `--add-virtual-file`, `--mtime`, `-o` (format from the extension),
//! `--list`, `--verbose` and `--remote` for local repositories.
//!
//! Primary: <https://git-scm.com/docs/git-archive>; tar layout
//! (`pax_global_header` with `comment=<commit>`, `root` owner names,
//! `tar.umask` 0002, 10240-byte records) from observed stock git output;
//! ustar / pax: POSIX.1-2001 `pax`, whose extended header (type `x`) holds a path or a link
//! target that the ustar header has no room for; zip: PKWARE APPNOTE (local headers, central
//! directory, `UT` extra field, bit 11 for names in UTF-8); gzip: RFC 1952.

use crate::cmd::opt_parse::{Mode, OptDef, Takes::*, o, parse};
use crate::cmd::shared::resolve_rev;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_object::{Commit, ObjectKind, RawObject, Tree, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::fs;
use std::io::{self, Write};

const ARCHIVE_OPTS: &[OptDef] = &[
    o("format", ' ', Req, true),
    o("prefix", ' ', Req, true),
    o("add-file", ' ', Req, true),
    o("add-virtual-file", ' ', Req, true),
    o("output", 'o', Req, true),
    o("worktree-attributes", ' ', No, true),
    o("verbose", 'v', No, true),
    o("mtime", ' ', Req, true),
    o("-0", '0', No, false),
    o("-1", '1', No, false),
    o("-2", '2', No, false),
    o("-3", '3', No, false),
    o("-4", '4', No, false),
    o("-5", '5', No, false),
    o("-6", '6', No, false),
    o("-7", '7', No, false),
    o("-8", '8', No, false),
    o("-9", '9', No, false),
    o("list", 'l', No, true),
    o("remote", ' ', Req, true),
    o("exec", ' ', Req, true),
];

/// One archive member.
struct Member {
    path: String,
    /// `None` for a directory.
    data: Option<Vec<u8>>,
    mode: u32,
    symlink: Option<String>,
    /// The object id in hexadecimal, or the number of an added file in its place. It names the
    /// entry where the path is in an extended header.
    id: String,
}

pub fn cmd_archive(args: &[String]) -> CliResult<()> {
    let p = parse("archive", args, ARCHIVE_OPTS, Mode::default())?;
    if p.on("list") {
        println!("tar\ntgz\ntar.gz\nzip");
        return Ok(());
    }
    let output = p.value("output");
    let repo = match p.value("remote") {
        Some(remote) => remote_repo(&remote)?,
        None => open_repo()?,
    };
    // git opens (and truncates) `--output` before reading the tree-ish.
    if let Some(path) = &output {
        // MISC-002 (M20 Cx-5): parallel archive to same occupied prefix refuse.
        let outp = std::path::Path::new(path);
        if outp.exists() {
            return Err(CliError::Msg(format!(
                "archive output '{}' exists (MISC-002 — parallel archive/checkout-index to same prefix refuse; choose a unique path)",
                outp.display()
            )));
        }
        fs::write(outp, b"")?;
    }
    let bytes = archive_bytes(&repo, &p)?;
    match output {
        Some(path) => fs::write(path, bytes)?,
        None => {
            let mut out = io::stdout().lock();
            out.write_all(&bytes)?;
            out.flush()?;
        }
    }
    Ok(())
}

/// The archive stream for `args` (stock `git archive` options, no
/// `--remote`), read from `repo`; `upload-archive` serves the same bytes.
pub(crate) fn archive_bytes_for_args(repo: &Repository, args: &[String]) -> CliResult<Vec<u8>> {
    let p = parse("archive", args, ARCHIVE_OPTS, Mode::default())?;
    archive_bytes(repo, &p)
}

fn archive_bytes(repo: &Repository, p: &crate::cmd::opt_parse::Parsed) -> CliResult<Vec<u8>> {
    let operands = p.operands();
    let output = p.value("output");
    let format = match p.value("format") {
        Some(f) => f,
        None => output
            .as_deref()
            .and_then(|o| {
                ["tar.gz", "tgz", "zip", "tar"]
                    .into_iter()
                    .find(|ext| o.ends_with(&format!(".{ext}")))
            })
            .unwrap_or("tar")
            .to_string(),
    };
    if !matches!(format.as_str(), "tar" | "tgz" | "tar.gz" | "zip") {
        return Err(CliError::fatal(format!(
            "Unknown archive format '{format}'"
        )));
    }
    let level = ('0'..='9')
        .rev()
        .find(|c| p.on(&format!("-{c}")))
        .map(|c| c as u8 - b'0');
    if level.is_some_and(|l| l > 1 && format == "tar") {
        // git: compression levels are rejected for plain tar beyond the defaults.
    }
    let Some(rev) = operands.first() else {
        return Err(CliError::Exit(
            129,
            "usage: git archive [<options>] <tree-ish> [<path>...]".into(),
        ));
    };
    let oid = resolve_rev(repo, rev)
        .map_err(|_| CliError::fatal(format!("not a valid object name: {rev}")))?;
    let (commit, tree) = peel_tree(repo, &oid)?;
    let commit_time = commit.as_ref().map(|c| c.1).unwrap_or_else(|| {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0)
    });
    let mtime = match p.value("mtime") {
        Some(m) => crate::cmd::date_text::read(&m),
        None => commit_time,
    };
    let prefix = p.value("prefix").unwrap_or_default();
    let pathspecs: Vec<String> = operands[1..].to_vec();

    let mut members = Vec::new();
    if prefix.ends_with('/') {
        members.push(Member {
            path: prefix.clone(),
            data: None,
            mode: 0o40775,
            symlink: None,
            id: tree.to_hex(),
        });
    }
    // `export-ignore` comes from the `.gitattributes` files of the tree
    // being archived and from `$GIT_DIR/info/attributes` (git-archive,
    // "ATTRIBUTES").
    let mut attr_files = Vec::new();
    collect_attribute_files(repo, &tree, "", &mut attr_files)?;
    let info = repo.common_dir().join("info").join("attributes");
    let attrs = crate::cmd::attr::Attributes::from_texts(&attr_files, Some(&info));
    collect_tree(repo, &tree, "", &prefix, &pathspecs, &attrs, &mut members)?;
    for spec in &pathspecs {
        let base = spec.trim_end_matches('/');
        let hit = members.iter().any(|m| {
            let rel = m.path.strip_prefix(prefix.as_str()).unwrap_or(&m.path);
            rel.trim_end_matches('/') == base || rel.starts_with(&format!("{base}/"))
        });
        if !hit {
            return Err(CliError::fatal(format!(
                "pathspec '{spec}' did not match any files"
            )));
        }
    }
    // `--add-file` takes the `--prefix` given before it; `--add-virtual-file`
    // paths are used as given.
    let mut cur_prefix = String::new();
    let digits = tree.to_hex().len();
    let mut added = 0u64;
    let mut added_id = || {
        added += 1;
        format!("{:0<digits$}", format!("{added:016x}"))
    };
    for occurrence in p.opts() {
        match occurrence {
            ("prefix", Some(v), false) => cur_prefix = v.to_string(),
            ("prefix", _, true) => cur_prefix.clear(),
            ("add-file", Some(f), false) => {
                let data = fs::read(f)
                    .map_err(|err| CliError::fatal(format!("unable to read {f}: {err}")))?;
                let name = std::path::Path::new(f)
                    .file_name()
                    .map(|n| n.to_string_lossy().to_string())
                    .unwrap_or(f.to_string());
                let exec = file_is_executable(f);
                members.push(Member {
                    path: format!("{cur_prefix}{name}"),
                    data: Some(data),
                    mode: if exec { 0o100775 } else { 0o100664 },
                    symlink: None,
                    id: added_id(),
                });
            }
            ("add-virtual-file", Some(v), false) => {
                let (path, content) = v.split_once(':').ok_or_else(|| {
                    CliError::fatal("--add-virtual-file requires <path>:<content>")
                })?;
                members.push(Member {
                    path: path.trim_start_matches('/').to_string(),
                    data: Some(content.as_bytes().to_vec()),
                    mode: 0o100664,
                    symlink: None,
                    id: added_id(),
                });
            }
            _ => {}
        }
    }
    if p.count("verbose") > 0 {
        for m in &members {
            eprintln!("{}", m.path);
        }
    }

    let comment = commit.as_ref().map(|c| c.0.to_hex());
    Ok(match format.as_str() {
        "zip" => zip_bytes(&members, mtime, comment.as_deref(), level.unwrap_or(6)),
        "tar" => tar_bytes(&members, mtime, comment.as_deref()),
        _ => gzip(&tar_bytes(&members, mtime, comment.as_deref())),
    })
}

/// `--remote=<repo>` for a local repository: the archive is built from that
/// repository and written here (`-o` stays relative to this directory).
fn remote_repo(remote: &str) -> CliResult<Repository> {
    let repo = open_repo().ok();
    let cfg = arks_config::ConfigSet::load(repo.as_ref().map(|r| r.common_dir()));
    let url = crate::cmd::fetch::configured_source(&cfg, remote)
        .map(|s| s.url)
        .unwrap_or_else(|| remote.to_string());
    if !arks_remote::is_local_remote(&url) {
        return Err(CliError::NotImplemented(
            "archive --remote is claimed for local-path repositories (the daemon serves upload-archive)".into(),
        ));
    }
    arks_remote::open_local_remote(&url).map_err(|e| CliError::fatal(e.to_string()))
}

fn file_is_executable(path: &str) -> bool {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        fs::metadata(path).is_ok_and(|m| m.permissions().mode() & 0o100 != 0)
    }
    #[cfg(not(unix))]
    {
        let _ = path;
        false
    }
}

/// Commit (oid, committer time) when `oid` peels through one, and its tree.
fn peel_tree(repo: &Repository, oid: &Oid) -> CliResult<(Option<(Oid, i64)>, Oid)> {
    let mut cur = *oid;
    loop {
        let obj = repo.get_object(&cur)?;
        match obj.kind {
            ObjectKind::Commit => {
                let c = Commit::decode(&obj.payload)?;
                let t = c.committer.timestamp.to_string().parse().unwrap_or(0);
                return Ok((Some((cur, t)), c.tree));
            }
            ObjectKind::Tree => return Ok((None, cur)),
            ObjectKind::Tag => {
                cur = crate::cmd::remote_local::peel(repo, &cur);
                if cur == *oid {
                    return Err(CliError::fatal("not a tree object"));
                }
            }
            ObjectKind::Blob => {
                return Err(CliError::fatal(format!(
                    "not a tree object: {}",
                    oid.to_hex()
                )));
            }
        }
    }
}

/// Does `path` (a file or directory) fall under one of the pathspecs?
fn wanted(path: &str, is_dir: bool, specs: &[String]) -> (bool, bool) {
    if specs.is_empty() {
        return (true, true);
    }
    let mut take = false;
    let mut descend = false;
    for s in specs {
        let s = s.trim_end_matches('/');
        if path == s || path.starts_with(&format!("{s}/")) {
            take = true;
            descend = true;
        } else if is_dir && s.starts_with(&format!("{path}/")) {
            descend = true;
            take = true;
        }
    }
    (take, descend)
}

/// Every `.gitattributes` blob of `tree` as `(directory, text)`.
fn collect_attribute_files(
    repo: &Repository,
    tree: &Oid,
    base: &str,
    out: &mut Vec<(String, String)>,
) -> CliResult<()> {
    let obj = repo.get_object(tree)?;
    let t = Tree::decode(&obj.payload, repo.oid_kind())?;
    for e in &t.entries {
        match e.mode {
            TreeMode::Tree => {
                let rel = if base.is_empty() {
                    e.name.clone()
                } else {
                    format!("{base}/{}", e.name)
                };
                collect_attribute_files(repo, &e.oid, &rel, out)?;
            }
            TreeMode::Gitlink | TreeMode::Symlink => {}
            _ if e.name == ".gitattributes" => {
                let data = repo.get_object(&e.oid)?.payload;
                out.push((
                    base.to_string(),
                    String::from_utf8_lossy(&data).into_owned(),
                ));
            }
            _ => {}
        }
    }
    Ok(())
}

fn collect_tree(
    repo: &Repository,
    tree: &Oid,
    base: &str,
    prefix: &str,
    specs: &[String],
    attrs: &crate::cmd::attr::Attributes,
    out: &mut Vec<Member>,
) -> CliResult<()> {
    let obj = repo.get_object(tree)?;
    let t = Tree::decode(&obj.payload, repo.oid_kind())?;
    for e in &t.entries {
        let rel = if base.is_empty() {
            e.name.clone()
        } else {
            format!("{base}/{}", e.name)
        };
        // A path with `export-ignore` (a directory with everything below
        // it) is left out of the archive.
        if matches!(
            attrs.for_path(&rel).get("export-ignore"),
            Some(crate::cmd::attr::AttrValue::Set)
        ) {
            continue;
        }
        match e.mode {
            TreeMode::Tree => {
                let (take, descend) = wanted(&rel, true, specs);
                if take {
                    out.push(Member {
                        path: format!("{prefix}{rel}/"),
                        data: None,
                        mode: 0o40775,
                        symlink: None,
                        id: e.oid.to_hex(),
                    });
                }
                if descend {
                    collect_tree(repo, &e.oid, &rel, prefix, specs, attrs, out)?;
                }
            }
            TreeMode::Gitlink => {
                if wanted(&rel, true, specs).0 {
                    out.push(Member {
                        path: format!("{prefix}{rel}/"),
                        data: None,
                        mode: 0o40775,
                        symlink: None,
                        id: e.oid.to_hex(),
                    });
                }
            }
            mode => {
                if !wanted(&rel, false, specs).0 {
                    continue;
                }
                let data = repo.get_object(&e.oid)?.payload;
                let (mode, symlink) = match mode {
                    TreeMode::Executable => (0o100775, None),
                    TreeMode::Symlink => {
                        (0o120777, Some(String::from_utf8_lossy(&data).to_string()))
                    }
                    _ => (0o100664, None),
                };
                out.push(Member {
                    path: format!("{prefix}{rel}"),
                    data: if symlink.is_some() {
                        Some(Vec::new())
                    } else {
                        Some(data)
                    },
                    mode,
                    symlink,
                    id: e.oid.to_hex(),
                });
            }
        }
    }
    Ok(())
}

fn octal(dst: &mut [u8], value: u64) {
    // Zero-padded octal filling all but the last byte, which stays NUL.
    let width = dst.len() - 1;
    let s = format!("{value:0width$o}");
    let s = &s.as_bytes()[s.len().saturating_sub(width)..];
    dst[..width].copy_from_slice(s);
    dst[width] = 0;
}

/// `path` as the prefix and the name (1 to 100 bytes) of a ustar header. The prefix field has
/// 155 bytes; as measured with git, a prefix of 155 goes into an extended header.
fn ustar_name(path: &[u8]) -> Option<(&[u8], &[u8])> {
    if path.len() <= 100 {
        return Some((b"", path));
    }
    // A directory keeps its last `/` in the name.
    let split = path[..(path.len() - 1).min(155)]
        .iter()
        .rposition(|&b| b == b'/')
        .filter(|&i| i > 0 && (1..=100).contains(&(path.len() - i - 1)))?;
    Some((&path[..split], &path[split + 1..]))
}

/// One record `<length> <key>=<value>` of a pax header; the length counts its own digits.
fn pax_record(key: &str, value: &str) -> String {
    let body = format!("{key}={value}\n");
    let mut len = body.len() + 2;
    while len.to_string().len() + 1 + body.len() != len {
        len += 1;
    }
    format!("{len} {body}")
}

/// One 512-byte ustar header (stock git field values).
fn tar_header(
    (prefix, name): (&[u8], &[u8]),
    mode: u32,
    size: u64,
    mtime: i64,
    typeflag: u8,
    link: &str,
) -> [u8; 512] {
    let mut h = [0u8; 512];
    h[..name.len()].copy_from_slice(name);
    h[345..345 + prefix.len()].copy_from_slice(prefix);
    octal(&mut h[100..108], u64::from(mode & 0o7777));
    octal(&mut h[108..116], 0);
    octal(&mut h[116..124], 0);
    octal(&mut h[124..136], size);
    octal(&mut h[136..148], mtime.max(0) as u64);
    h[156] = typeflag;
    let lb = link.as_bytes();
    h[157..157 + lb.len()].copy_from_slice(lb);
    h[257..263].copy_from_slice(b"ustar\0");
    h[263..265].copy_from_slice(b"00");
    h[265..269].copy_from_slice(b"root");
    h[297..301].copy_from_slice(b"root");
    octal(&mut h[329..337], 0);
    octal(&mut h[337..345], 0);
    h[148..156].fill(b' ');
    let sum: u64 = h.iter().map(|&b| u64::from(b)).sum();
    octal(&mut h[148..156], sum);
    h
}

fn push_padded(out: &mut Vec<u8>, data: &[u8]) {
    out.extend_from_slice(data);
    let pad = (512 - data.len() % 512) % 512;
    out.extend(std::iter::repeat_n(0u8, pad));
}

/// Tar stream as stock git writes it: pax global header with the commit
/// id, entries, then zero padding to a 10240-byte record (plus one more
/// record when fewer than two zero blocks would remain).
fn tar_bytes(members: &[Member], mtime: i64, comment: Option<&str>) -> Vec<u8> {
    let mut out = Vec::new();
    if let Some(c) = comment {
        let record = pax_record("comment", c);
        let name = (&b""[..], &b"pax_global_header"[..]);
        let size = record.len() as u64;
        out.extend_from_slice(&tar_header(name, 0o666, size, mtime, b'g', ""));
        push_padded(&mut out, record.as_bytes());
    }
    for m in members {
        let (typeflag, size, link) = match (&m.data, &m.symlink) {
            (None, _) => (b'5', 0, ""),
            (Some(_), Some(target)) => (b'2', 0, target.as_str()),
            (Some(d), None) => (b'0', d.len() as u64, ""),
        };
        let extended = format!("{}.paxheader", m.id);
        let replaced = format!("{}.data", m.id);
        let see = format!("see {extended}");
        let mut records = String::new();
        let name = ustar_name(m.path.as_bytes()).unwrap_or_else(|| {
            records += &pax_record("path", &m.path);
            (b"", replaced.as_bytes())
        });
        let link = if link.len() > 100 {
            records += &pax_record("linkpath", link);
            see.as_str()
        } else {
            link
        };
        if !records.is_empty() {
            let name = (&b""[..], extended.as_bytes());
            let size = records.len() as u64;
            out.extend_from_slice(&tar_header(name, 0o666, size, mtime, b'x', ""));
            push_padded(&mut out, records.as_bytes());
        }
        out.extend_from_slice(&tar_header(name, m.mode, size, mtime, typeflag, link));
        if let (Some(d), None) = (&m.data, &m.symlink) {
            push_padded(&mut out, d);
        }
    }
    const RECORD: usize = 10240;
    let offset = out.len() % RECORD;
    let tail = RECORD - offset;
    out.extend(std::iter::repeat_n(0u8, tail));
    if tail < 1024 {
        out.extend(std::iter::repeat_n(0u8, RECORD));
    }
    out
}

/// CRC-32 (IEEE 802.3, reflected) as gzip and zip use it.
fn crc32(data: &[u8]) -> u32 {
    let mut table = [0u32; 256];
    for (i, slot) in table.iter_mut().enumerate() {
        let mut c = i as u32;
        for _ in 0..8 {
            c = if c & 1 != 0 {
                0xedb8_8320 ^ (c >> 1)
            } else {
                c >> 1
            };
        }
        *slot = c;
    }
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc = table[((crc ^ u32::from(b)) & 0xff) as usize] ^ (crc >> 8);
    }
    crc ^ 0xffff_ffff
}

/// Raw deflate stream: zlib output without its 2-byte header and Adler-32.
fn deflate_raw(data: &[u8]) -> Vec<u8> {
    match arks_object::zlib_compress(data) {
        Ok(z) if z.len() >= 6 => z[2..z.len() - 4].to_vec(),
        _ => Vec::new(),
    }
}

/// gzip member (RFC 1952) with mtime 0 and OS = Unix, as `git archive` emits.
fn gzip(data: &[u8]) -> Vec<u8> {
    let mut out = vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 3];
    out.extend(deflate_raw(data));
    out.extend_from_slice(&crc32(data).to_le_bytes());
    out.extend_from_slice(&(data.len() as u32).to_le_bytes());
    out
}

/// MS-DOS date/time pair for a Unix timestamp, in the local time zone.
fn dos_datetime(t: i64) -> (u16, u16) {
    let t = t + crate::cmd::date_spec::local_offset(t);
    let days = t.div_euclid(86400);
    let secs = t.rem_euclid(86400);
    // Civil from days (proleptic Gregorian).
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let date = (((y - 1980).max(0) as u16) << 9) | ((m as u16) << 5) | d as u16;
    let time = (((secs / 3600) as u16) << 11)
        | ((((secs / 60) % 60) as u16) << 5)
        | ((secs % 60) / 2) as u16;
    (time, date)
}

/// Zip archive: deflated (or stored) members with a `UT` mtime extra field
/// and the commit id as the archive comment.
fn zip_bytes(members: &[Member], mtime: i64, comment: Option<&str>, level: u8) -> Vec<u8> {
    let (time, date) = dos_datetime(mtime);
    let mut out = Vec::new();
    let mut central = Vec::new();
    let le16 = |v: &mut Vec<u8>, x: u16| v.extend_from_slice(&x.to_le_bytes());
    let le32 = |v: &mut Vec<u8>, x: u32| v.extend_from_slice(&x.to_le_bytes());
    for m in members {
        let raw: Vec<u8> = match (&m.data, &m.symlink) {
            (None, _) => Vec::new(),
            (Some(_), Some(t)) => t.as_bytes().to_vec(),
            (Some(d), None) => d.clone(),
        };
        let deflated = if level > 0 && !raw.is_empty() {
            deflate_raw(&raw)
        } else {
            Vec::new()
        };
        let (method, body) = if !deflated.is_empty() && deflated.len() < raw.len() {
            (8u16, deflated)
        } else {
            (0u16, raw.clone())
        };
        let crc = crc32(&raw);
        let name = m.path.as_bytes();
        let offset = out.len() as u32;
        let mut extra = Vec::new();
        le16(&mut extra, 0x5455);
        le16(&mut extra, 5);
        extra.push(1);
        le32(&mut extra, mtime.max(0) as u32);
        let version = 10;
        // Bit 11: the name is UTF-8.
        let flags = if m.path.is_ascii() { 0 } else { 0x800 };
        // Only a link and a program bring their mode, and Unix as the system they are from.
        let mode = if m.symlink.is_some() {
            m.mode
        } else {
            0o100_755
        };
        let unix = m.symlink.is_some() || (m.data.is_some() && m.mode & 0o111 != 0);
        le32(&mut out, 0x0403_4b50);
        le16(&mut out, version);
        le16(&mut out, flags);
        le16(&mut out, method);
        le16(&mut out, time);
        le16(&mut out, date);
        le32(&mut out, crc);
        le32(&mut out, body.len() as u32);
        le32(&mut out, raw.len() as u32);
        le16(&mut out, name.len() as u16);
        le16(&mut out, extra.len() as u16);
        out.extend_from_slice(name);
        out.extend_from_slice(&extra);
        out.extend_from_slice(&body);
        le32(&mut central, 0x0201_4b50);
        le16(&mut central, if unix { 0x0317 } else { 0 });
        le16(&mut central, version);
        le16(&mut central, flags);
        le16(&mut central, method);
        le16(&mut central, time);
        le16(&mut central, date);
        le32(&mut central, crc);
        le32(&mut central, body.len() as u32);
        le32(&mut central, raw.len() as u32);
        le16(&mut central, name.len() as u16);
        le16(&mut central, extra.len() as u16);
        le16(&mut central, 0);
        le16(&mut central, 0);
        le16(&mut central, 0);
        le32(
            &mut central,
            match m.data {
                None => 0x10,
                Some(_) if unix => mode << 16,
                Some(_) => 0,
            },
        );
        le32(&mut central, offset);
        central.extend_from_slice(name);
        central.extend_from_slice(&extra);
    }
    let cd_offset = out.len() as u32;
    let cd_len = central.len() as u32;
    out.extend_from_slice(&central);
    let comment = comment.unwrap_or("").as_bytes();
    le32(&mut out, 0x0605_4b50);
    le16(&mut out, 0);
    le16(&mut out, 0);
    le16(&mut out, members.len() as u16);
    le16(&mut out, members.len() as u16);
    le32(&mut out, cd_len);
    le32(&mut out, cd_offset);
    le16(&mut out, comment.len() as u16);
    out.extend_from_slice(comment);
    out
}

/// Build annotated tag object payload bytes.
pub fn encode_tag_payload(
    object: &Oid,
    object_type: &str,
    tag: &str,
    tagger_line: &str,
    message: &str,
) -> Vec<u8> {
    let mut out = String::new();
    out.push_str("object ");
    out.push_str(&object.to_hex());
    out.push('\n');
    out.push_str("type ");
    out.push_str(object_type);
    out.push('\n');
    out.push_str("tag ");
    out.push_str(tag);
    out.push('\n');
    out.push_str("tagger ");
    out.push_str(tagger_line);
    out.push('\n');
    out.push('\n');
    out.push_str(message);
    if !message.ends_with('\n') {
        out.push('\n');
    }
    out.into_bytes()
}

pub fn write_annotated_tag(
    repo: &mut Repository,
    name: &str,
    target: &Oid,
    message: &str,
) -> CliResult<Oid> {
    // git-tag: the tagger is the committer identity; `type` names the target kind.
    let sig = crate::cmd::shared::committer_signature()?;
    let kind = repo.get_object(target)?.kind;
    let payload = encode_tag_payload(target, kind.as_str(), name, &sig.format_line(), message);
    let obj = RawObject::new(ObjectKind::Tag, payload);
    let format = repo.object_format();
    let tag_oid = repo.store_mut().put(format, &obj)?;
    repo.refs_mut()
        .update(&format!("refs/tags/{name}"), &tag_oid, None)?;
    Ok(tag_oid)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn crc_and_dates() {
        assert_eq!(crc32(b"123456789"), 0xcbf4_3926);
        assert_eq!(dos_datetime(315532800), (0, (1 << 5) | 1));
    }

    #[test]
    fn tar_record_padding() {
        let t = tar_bytes(&[], 0, None);
        assert_eq!(t.len(), 10240);
        assert!(t.iter().all(|&b| b == 0));
    }
}
