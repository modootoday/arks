//! Diagnostics archive writer, scratch directory guard, and three-way line merge.

use crate::error::{CliError, CliResult};
use std::collections::{HashMap, HashSet};

/// A unique `.merge_file_XXXXXX` name in `dir`.
pub(crate) fn unique_merge_file_name(dir: &std::path::Path) -> std::path::PathBuf {
    let alphabet = b"abcdefghijklmnopqrstuvwxyzABCDEFGHIJKLMNOPQRSTUVWXYZ0123456789";
    let mut n = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos())
        .unwrap_or(0)
        ^ u128::from(std::process::id());
    loop {
        let mut s = String::from(".merge_file_");
        for _ in 0..6 {
            s.push(alphabet[(n % 62) as usize] as char);
            n /= 62;
        }
        let p = dir.join(&s);
        if !p.exists() {
            return p;
        }
        n = n
            .wrapping_mul(6364136223846793005)
            .wrapping_add(1442695040888963407);
    }
}

/// Shared `-o/--output-directory`, `-s/--suffix`, `--diagnose`/`--mode` options.
pub(crate) struct ReportOpts {
    pub dir: std::path::PathBuf,
    pub suffix: String,
    pub diagnose: Option<String>,
}

impl ReportOpts {
    pub(crate) fn parse(args: &[String], cmd: &str, bugreport: bool) -> CliResult<Self> {
        let usage = || {
            CliError::Exit(
                129,
                format!(
                    "usage: git {cmd} [(-o | --output-directory) <path>] [(-s | --suffix) <format>]"
                ),
            )
        };
        let mut o = Self {
            dir: std::path::PathBuf::from("."),
            suffix: "%Y-%m-%d-%H%M".into(),
            diagnose: None,
        };
        let mut i = 0;
        while i < args.len() {
            let a = args[i].as_str();
            i += 1;
            let mut val = |name_short: &str, name_long: &str| -> CliResult<Option<String>> {
                if a == name_short || a == name_long {
                    let v = args.get(i).cloned().ok_or_else(usage)?;
                    i += 1;
                    return Ok(Some(v));
                }
                if let Some(v) = a.strip_prefix(&format!("{name_long}=")) {
                    return Ok(Some(v.to_string()));
                }
                if name_short.len() == 2
                    && a.len() > 2
                    && a.starts_with(name_short)
                    && !a.starts_with("--")
                {
                    return Ok(Some(a[2..].to_string()));
                }
                Ok(None)
            };
            if let Some(v) = val("-o", "--output-directory")? {
                o.dir = std::path::PathBuf::from(v);
            } else if let Some(v) = val("-s", "--suffix")? {
                o.suffix = v;
            } else if a == "--no-output-directory" {
                o.dir = std::path::PathBuf::from(".");
            } else if a == "--no-suffix" {
                o.suffix.clear();
            } else if bugreport && a == "--diagnose" {
                o.diagnose = Some("stats".into());
            } else if bugreport && a == "--no-diagnose" {
                o.diagnose = None;
            } else if let Some(m) =
                a.strip_prefix(if bugreport { "--diagnose=" } else { "--mode=" })
            {
                if m != "stats" && m != "all" {
                    return Err(CliError::Exit(
                        129,
                        format!(
                            "error: invalid --{} value '{m}'",
                            if bugreport { "diagnose" } else { "mode" }
                        ),
                    ));
                }
                o.diagnose = Some(m.to_string());
            } else if !bugreport && a == "--mode" {
                let m = args.get(i).cloned().ok_or_else(usage)?;
                i += 1;
                if m != "stats" && m != "all" {
                    return Err(CliError::Exit(
                        129,
                        format!("error: invalid --mode value '{m}'"),
                    ));
                }
                o.diagnose = Some(m);
            } else if !bugreport && !a.starts_with('-') {
                // diagnose ignores positional arguments, as stock git does.
            } else {
                return Err(usage());
            }
        }
        Ok(o)
    }

    /// `<dir>/<prefix>-<strftime(suffix)>.<ext>`.
    pub(crate) fn target(&self, prefix: &str, ext: &str) -> CliResult<std::path::PathBuf> {
        std::fs::create_dir_all(&self.dir).map_err(|e| {
            CliError::fatal(format!(
                "could not create leading directories for '{}': {e}",
                self.dir.display()
            ))
        })?;
        let stamp = strftime_now(&self.suffix);
        let name = if stamp.is_empty() {
            format!("{prefix}.{ext}")
        } else {
            format!("{prefix}-{stamp}.{ext}")
        };
        let p = self.dir.join(name);
        if p.exists() {
            return Err(CliError::fatal(format!(
                "file '{}' already exists",
                p.display()
            )));
        }
        Ok(p)
    }
}

/// Minimal strftime (`%Y %m %d %H %M %S %%`) in UTC.
fn strftime_now(fmt: &str) -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let days = secs.div_euclid(86_400);
    let rem = secs.rem_euclid(86_400);
    // civil_from_days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    let mut out = String::new();
    let mut it = fmt.chars();
    while let Some(c) = it.next() {
        if c != '%' {
            out.push(c);
            continue;
        }
        match it.next() {
            Some('Y') => out.push_str(&format!("{y:04}")),
            Some('m') => out.push_str(&format!("{m:02}")),
            Some('d') => out.push_str(&format!("{d:02}")),
            Some('H') => out.push_str(&format!("{:02}", rem / 3600)),
            Some('M') => out.push_str(&format!("{:02}", rem % 3600 / 60)),
            Some('S') => out.push_str(&format!("{:02}", rem % 60)),
            Some('%') => out.push('%'),
            Some(o) => {
                out.push('%');
                out.push(o);
            }
            None => out.push('%'),
        }
    }
    out
}

/// Write a stored (uncompressed) zip with repository diagnostics: a
/// `diagnostics.log` summary, plus the `.git` metadata files for `all`.
pub(crate) fn write_diagnostics(zip: &std::path::Path, mode: &str) -> CliResult<()> {
    let mut files: Vec<(String, Vec<u8>)> = Vec::new();
    let mut log = format!(
        "arks version {}\ncpu: {}\nno commit associated with this build\nsizeof-long: {}\nsizeof-size_t: {}\nshell-path: /bin/sh\n",
        env!("CARGO_PKG_VERSION"),
        std::env::consts::ARCH,
        std::mem::size_of::<std::ffi::c_long>(),
        std::mem::size_of::<usize>()
    );
    if let Ok(repo) = crate::util::open_repo() {
        let root = crate::util::work_tree(&repo)
            .map(|p| p.to_path_buf())
            .unwrap_or_else(|_| repo.git_dir().to_path_buf());
        log.push_str(&format!("Repository root: {}\n", root.display()));
        let objects = repo.store().objects_dir().to_path_buf();
        // packs-local.txt: one `%-70s %16d` line per file in objects/pack.
        let mut packs = String::from("Contents of .git/objects:\n");
        if let Ok(rd) = std::fs::read_dir(objects.join("pack")) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                let size = e.metadata().map(|m| m.len()).unwrap_or(0);
                packs.push_str(&format!("{n:<70} {size:>16}\n"));
            }
        }
        files.push(("packs-local.txt".into(), packs.into_bytes()));
        // objects-local.txt: loose object count per fan-out directory.
        let mut stats = format!("Object directory stats for {}:\n", objects.display());
        let mut total = 0usize;
        if let Ok(rd) = std::fs::read_dir(&objects) {
            for e in rd.flatten() {
                let n = e.file_name().to_string_lossy().into_owned();
                if n.len() != 2 || !n.chars().all(|c| c.is_ascii_hexdigit()) {
                    continue;
                }
                let count = std::fs::read_dir(e.path()).map(|d| d.count()).unwrap_or(0);
                total += count;
                stats.push_str(&format!("{n} : {count:>7} files\n"));
            }
        }
        stats.push_str(&format!("Total: {total} loose objects"));
        files.push(("objects-local.txt".into(), stats.into_bytes()));
        if mode == "all" {
            // A copy of the git directory without objects/ and refs/.
            let git_dir = repo.git_dir().to_path_buf();
            let mut stack = vec![git_dir.clone()];
            while let Some(dir) = stack.pop() {
                let Ok(rd) = std::fs::read_dir(&dir) else {
                    continue;
                };
                for e in rd.flatten() {
                    let path = e.path();
                    let rel = path.strip_prefix(&git_dir).unwrap_or(&path).to_path_buf();
                    if rel == std::path::Path::new("objects") || rel == std::path::Path::new("refs")
                    {
                        continue;
                    }
                    if path.is_dir() {
                        stack.push(path);
                    } else if let Ok(b) = std::fs::read(&path) {
                        files.push((format!(".git/{}", rel.display()), b));
                    }
                }
            }
        }
    }
    // Like git, the log is echoed on stdout as it is collected.
    print!("Collecting diagnostic info\n\n{log}");
    files.insert(0, ("diagnostics.log".into(), log.into_bytes()));
    std::fs::write(zip, stored_zip(&files))?;
    Ok(())
}

fn crc32(data: &[u8]) -> u32 {
    let mut crc = 0xffff_ffffu32;
    for &b in data {
        crc ^= u32::from(b);
        for _ in 0..8 {
            crc = if crc & 1 != 0 {
                (crc >> 1) ^ 0xedb8_8320
            } else {
                crc >> 1
            };
        }
    }
    !crc
}

fn stored_zip(files: &[(String, Vec<u8>)]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut central = Vec::new();
    for (name, data) in files {
        let off = out.len() as u32;
        let crc = crc32(data);
        let n = name.as_bytes();
        let size = data.len() as u32;
        out.extend_from_slice(&0x0403_4b50u32.to_le_bytes());
        out.extend_from_slice(&[20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        out.extend_from_slice(&crc.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&size.to_le_bytes());
        out.extend_from_slice(&(n.len() as u16).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(n);
        out.extend_from_slice(data);
        central.extend_from_slice(&0x0201_4b50u32.to_le_bytes());
        central.extend_from_slice(&[20, 0, 20, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend_from_slice(&crc.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&size.to_le_bytes());
        central.extend_from_slice(&(n.len() as u16).to_le_bytes());
        central.extend_from_slice(&[0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]);
        central.extend_from_slice(&off.to_le_bytes());
        central.extend_from_slice(n);
    }
    let cd_off = out.len() as u32;
    let cd_len = central.len() as u32;
    out.extend_from_slice(&central);
    out.extend_from_slice(&0x0605_4b50u32.to_le_bytes());
    out.extend_from_slice(&[0, 0, 0, 0]);
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&(files.len() as u16).to_le_bytes());
    out.extend_from_slice(&cd_len.to_le_bytes());
    out.extend_from_slice(&cd_off.to_le_bytes());
    out.extend_from_slice(&0u16.to_le_bytes());
    out
}

/// Temporary directory removed on drop.
pub(crate) struct ScratchDir(pub std::path::PathBuf);

impl ScratchDir {
    pub(crate) fn path(&self) -> &std::path::Path {
        &self.0
    }
}

impl Drop for ScratchDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Three-way line merge settings (`git merge-file` / xdiff merge).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MergeStyle {
    /// Conflicts refined zealously, nearby conflicts joined.
    Merge,
    /// Base section shown, no refinement.
    Diff3,
    /// Base section shown, common prefix/suffix moved out of the conflict.
    Zdiff3,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum MergeFavor {
    None,
    Ours,
    Theirs,
    Union,
}

/// Split into lines that keep their `\n` (the last may lack it).
fn split_lines(t: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    let mut start = 0;
    for (i, b) in t.iter().enumerate() {
        if *b == b'\n' {
            out.push(&t[start..=i]);
            start = i + 1;
        }
    }
    if start < t.len() {
        out.push(&t[start..]);
    }
    out
}

/// Pairs of equal lines that keep their order, of two sequences of line numbers that start
/// at the given offsets: the common ends, then a longest common subsequence. When its table
/// would be too large, the lines that occur once on both sides split the range; a range
/// without such lines is left without pairs, which makes it one change.
fn match_lines(a: (&[u32], usize), b: (&[u32], usize), pairs: &mut Vec<(usize, usize)>) {
    let ((mut x, mut x0), (mut y, mut y0)) = (a, b);
    let pre = x.iter().zip(y).take_while(|(p, q)| p == q).count();
    pairs.extend((0..pre).map(|k| (x0 + k, y0 + k)));
    (x, y, x0, y0) = (&x[pre..], &y[pre..], x0 + pre, y0 + pre);
    let suf = x
        .iter()
        .rev()
        .zip(y.iter().rev())
        .take_while(|(p, q)| p == q)
        .count();
    let ends = (x0 + x.len() - suf, y0 + y.len() - suf);
    (x, y) = (&x[..x.len() - suf], &y[..y.len() - suf]);
    if !x.is_empty() && !y.is_empty() {
        // Lines that the other side does not have cannot match.
        let (in_x, in_y): (HashSet<u32>, HashSet<u32>) =
            (x.iter().copied().collect(), y.iter().copied().collect());
        let kept = |lines: &[u32], other: &HashSet<u32>| -> Vec<usize> {
            (0..lines.len())
                .filter(|k| other.contains(&lines[*k]))
                .collect()
        };
        let (kx, ky) = (kept(x, &in_y), kept(y, &in_x));
        if kx.len().saturating_mul(ky.len()) <= TABLE_CELLS {
            longest_common(x, y, &kx, &ky, (x0, y0), pairs);
        } else {
            let (mut i, mut j) = (0, 0);
            for (p, q) in unique_common_lines(x, y) {
                match_lines((&x[i..p], x0 + i), (&y[j..q], y0 + j), pairs);
                pairs.push((x0 + p, y0 + q));
                (i, j) = (p + 1, q + 1);
            }
            if i > 0 {
                match_lines((&x[i..], x0 + i), (&y[j..], y0 + j), pairs);
            }
        }
    }
    pairs.extend((0..suf).map(|k| (ends.0 + k, ends.1 + k)));
}

/// Longest common subsequence of the lines `kx` of `x` and `ky` of `y`.
fn longest_common(
    x: &[u32],
    y: &[u32],
    kx: &[usize],
    ky: &[usize],
    offset: (usize, usize),
    pairs: &mut Vec<(usize, usize)>,
) {
    let (n, m) = (kx.len(), ky.len());
    let mut t = vec![0u32; (n + 1) * (m + 1)];
    for i in (0..n).rev() {
        for j in (0..m).rev() {
            t[i * (m + 1) + j] = if x[kx[i]] == y[ky[j]] {
                t[(i + 1) * (m + 1) + j + 1] + 1
            } else {
                t[(i + 1) * (m + 1) + j].max(t[i * (m + 1) + j + 1])
            };
        }
    }
    let (mut i, mut j) = (0, 0);
    while i < n && j < m {
        if x[kx[i]] == y[ky[j]] {
            pairs.push((offset.0 + kx[i], offset.1 + ky[j]));
            i += 1;
            j += 1;
        } else if t[(i + 1) * (m + 1) + j] >= t[i * (m + 1) + j + 1] {
            i += 1;
        } else {
            j += 1;
        }
    }
}

/// The lines that occur once in `x` and once in `y`, as the longest run in the same order.
fn unique_common_lines(x: &[u32], y: &[u32]) -> Vec<(usize, usize)> {
    let once = |lines: &[u32]| {
        let mut at: HashMap<u32, Option<usize>> = HashMap::new();
        for (k, l) in lines.iter().enumerate() {
            at.entry(*l).and_modify(|e| *e = None).or_insert(Some(k));
        }
        at
    };
    let in_y = once(y);
    let mut found: Vec<(usize, usize)> = once(x)
        .into_iter()
        .filter_map(|(l, p)| Some((p?, (*in_y.get(&l)?)?)))
        .collect();
    found.sort_unstable();
    crate::cmd::diffcore::xdiff::lis(&found)
}

/// Largest table of [`match_lines`], in cells of four bytes.
const TABLE_CELLS: usize = 16_000_000;

/// One number for each different line.
fn line_ids<'a>(lines: &[&'a [u8]], ids: &mut HashMap<&'a [u8], u32>) -> Vec<u32> {
    let mut out = Vec::with_capacity(lines.len());
    for l in lines {
        let next = ids.len() as u32;
        out.push(*ids.entry(l).or_insert(next));
    }
    out
}

/// Changed regions `(a0, a1, b0, b1)` between `a` and `b`.
fn diff_hunks<'a>(a: &[&'a [u8]], b: &[&'a [u8]]) -> Vec<(usize, usize, usize, usize)> {
    if a == b {
        return Vec::new();
    }
    let mut ids: HashMap<&[u8], u32> = HashMap::new();
    let (ia, ib) = (line_ids(a, &mut ids), line_ids(b, &mut ids));
    let (n, m) = (a.len(), b.len());
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    match_lines((&ia, 0), (&ib, 0), &mut pairs);
    let mut out: Vec<(usize, usize, usize, usize)> = Vec::new();
    let (mut i, mut j) = (0, 0);
    for (pi, pj) in pairs.into_iter().chain(std::iter::once((n, m))) {
        if pi > i || pj > j {
            out.push((i, pi, j, pj));
        }
        i = pi + 1;
        j = pj + 1;
    }
    // Like xdiff, slide pure insertions/deletions as far down as they go.
    let mut k = 0;
    while k < out.len() {
        let (mut a0, mut a1, mut b0, mut b1) = out[k];
        loop {
            let next_start = out.get(k + 1).map(|h| (h.0, h.2));
            let can = if a0 == a1 && b1 < b.len() && a0 < a.len() {
                b[b0] == b[b1] && next_start.is_none_or(|(na, _)| na > a0)
            } else if b0 == b1 && a1 < a.len() && b0 < b.len() {
                a[a0] == a[a1] && next_start.is_none_or(|(_, nb)| nb > b0)
            } else {
                false
            };
            if !can {
                break;
            }
            a0 += 1;
            a1 += 1;
            b0 += 1;
            b1 += 1;
        }
        out[k] = (a0, a1, b0, b1);
        // Join with the next hunk when they now touch.
        if let Some(nh) = out.get(k + 1).copied()
            && nh.0 == a1
            && nh.2 == b1
        {
            out[k] = (a0, nh.1, b0, nh.3);
            out.remove(k + 1);
            continue;
        }
        k += 1;
    }
    out
}

/// Three-way merge of `ours` and `theirs` against `base`. Returns the merged
/// bytes and the number of conflicts. Behaviour derived from observed
/// `git merge-file` output (see the family-plumbing corpus).
pub(crate) fn merge_three(
    base: &[u8],
    ours: &[u8],
    theirs: &[u8],
    labels: [&str; 3],
    style: MergeStyle,
    favor: MergeFavor,
    marker: usize,
) -> (Vec<u8>, usize) {
    let (bl, ol, tl) = (split_lines(base), split_lines(ours), split_lines(theirs));
    let h1 = diff_hunks(&bl, &ol);
    let h2 = diff_hunks(&bl, &tl);
    // Regions: Plain(ours range) or Conflict(base, ours, theirs ranges).
    enum Region {
        Plain(Vec<u8>),
        Conflict {
            b: (usize, usize),
            o: (usize, usize),
            t: (usize, usize),
        },
    }
    let mut regions: Vec<Region> = Vec::new();
    let (mut i1, mut i2) = (0usize, 0usize);
    let mut pos = 0usize; // base position emitted so far
    // Map a base index to the side index given the hunks before it.
    let map = |h: &[(usize, usize, usize, usize)], upto: usize, x: usize| -> usize {
        let mut off: isize = 0;
        for k in &h[..upto] {
            off += (k.3 - k.2) as isize - (k.1 - k.0) as isize;
        }
        (x as isize + off) as usize
    };
    let push_base = |regions: &mut Vec<Region>, from: usize, to: usize| {
        if to > from {
            let mut v = Vec::new();
            for l in &bl[from..to] {
                v.extend_from_slice(l);
            }
            regions.push(Region::Plain(v));
        }
    };
    while i1 < h1.len() || i2 < h2.len() {
        let next1 = h1.get(i1).map(|h| h.0).unwrap_or(usize::MAX);
        let next2 = h2.get(i2).map(|h| h.0).unwrap_or(usize::MAX);
        let start = next1.min(next2);
        push_base(&mut regions, pos, start);
        // Grow the region while hunks of either side overlap or touch it.
        let (s1, s2) = (i1, i2);
        let mut end = start;
        loop {
            if let Some(h) = h1.get(i1).filter(|h| h.0 <= end) {
                end = end.max(h.1);
                i1 += 1;
            } else if let Some(h) = h2.get(i2).filter(|h| h.0 <= end) {
                end = end.max(h.1);
                i2 += 1;
            } else {
                break;
            }
        }
        let o0 = map(&h1, s1, start);
        let o1 = map(&h1, i1, end);
        let t0 = map(&h2, s2, start);
        let t1 = map(&h2, i2, end);
        if i1 == s1 || i2 == s2 || ol[o0..o1] == tl[t0..t1] {
            // Only one side changed, or both changed identically.
            let src: &[&[u8]] = if i1 > s1 { &ol[o0..o1] } else { &tl[t0..t1] };
            let mut v = Vec::new();
            for l in src {
                v.extend_from_slice(l);
            }
            regions.push(Region::Plain(v));
        } else {
            regions.push(Region::Conflict {
                b: (start, end),
                o: (o0, o1),
                t: (t0, t1),
            });
        }
        pos = end;
    }
    push_base(&mut regions, pos, bl.len());

    // Refinement.
    let mut refined: Vec<Region> = Vec::new();
    for r in regions {
        let Region::Conflict { b, o, t } = r else {
            refined.push(r);
            continue;
        };
        match style {
            MergeStyle::Diff3 => refined.push(Region::Conflict { b, o, t }),
            MergeStyle::Zdiff3 => {
                let (mut o, mut t) = (o, t);
                let mut head = Vec::new();
                while o.0 < o.1 && t.0 < t.1 && ol[o.0] == tl[t.0] {
                    head.extend_from_slice(ol[o.0]);
                    o.0 += 1;
                    t.0 += 1;
                }
                let mut tail: Vec<&[u8]> = Vec::new();
                while o.1 > o.0 && t.1 > t.0 && ol[o.1 - 1] == tl[t.1 - 1] {
                    tail.push(ol[o.1 - 1]);
                    o.1 -= 1;
                    t.1 -= 1;
                }
                if !head.is_empty() {
                    refined.push(Region::Plain(head));
                }
                refined.push(Region::Conflict { b, o, t });
                if !tail.is_empty() {
                    let mut v = Vec::new();
                    for l in tail.iter().rev() {
                        v.extend_from_slice(l);
                    }
                    refined.push(Region::Plain(v));
                }
            }
            MergeStyle::Merge => {
                let hs = diff_hunks(&ol[o.0..o.1], &tl[t.0..t.1]);
                let (mut po, mut pt) = (0usize, 0usize);
                for (a0, a1, c0, c1) in hs {
                    if a0 > po {
                        let mut v = Vec::new();
                        for l in &ol[o.0 + po..o.0 + a0] {
                            v.extend_from_slice(l);
                        }
                        refined.push(Region::Plain(v));
                    }
                    refined.push(Region::Conflict {
                        b,
                        o: (o.0 + a0, o.0 + a1),
                        t: (t.0 + c0, t.0 + c1),
                    });
                    po = a1;
                    pt = c1;
                }
                let _ = pt;
                if o.0 + po < o.1 {
                    let mut v = Vec::new();
                    for l in &ol[o.0 + po..o.1] {
                        v.extend_from_slice(l);
                    }
                    refined.push(Region::Plain(v));
                }
            }
        }
    }
    // Join conflicts separated by fewer than four lines containing alnum.
    let mut joined: Vec<Region> = Vec::new();
    if style == MergeStyle::Merge {
        let mut k = 0;
        while k < refined.len() {
            if let (
                Some(Region::Conflict { .. }),
                Some(Region::Plain(gap)),
                Some(Region::Conflict { .. }),
            ) = (joined.last(), refined.get(k), refined.get(k + 1))
            {
                let alnum = split_lines(gap)
                    .iter()
                    .filter(|l| l.iter().any(|c| c.is_ascii_alphanumeric()))
                    .count();
                if alnum < 4 {
                    let gap_lines = split_lines(gap).len();
                    if let (
                        Some(Region::Conflict { b, o, t }),
                        Some(Region::Conflict {
                            b: b2,
                            o: o2,
                            t: t2,
                        }),
                    ) = (joined.pop(), refined.get(k + 1))
                    {
                        let _ = gap_lines;
                        joined.push(Region::Conflict {
                            b: (b.0.min(b2.0), b.1.max(b2.1)),
                            o: (o.0, o2.1),
                            t: (t.0, t2.1),
                        });
                        k += 2;
                        continue;
                    }
                }
            }
            joined.push(std::mem::replace(
                &mut refined[k],
                Region::Plain(Vec::new()),
            ));
            k += 1;
        }
    } else {
        joined = refined;
    }

    let mut out = Vec::new();
    let mut conflicts = 0;
    let section = |out: &mut Vec<u8>, lines: &[&[u8]]| {
        for l in lines {
            out.extend_from_slice(l);
        }
        if out.last().is_some_and(|c| *c != b'\n') && !lines.is_empty() {
            out.push(b'\n');
        }
    };
    let n = joined.len();
    for (idx, r) in joined.into_iter().enumerate() {
        match r {
            Region::Plain(v) => out.extend_from_slice(&v),
            Region::Conflict { b, o, t } => {
                let (os, ts) = (&ol[o.0..o.1], &tl[t.0..t.1]);
                match favor {
                    MergeFavor::Ours => os.iter().for_each(|l| out.extend_from_slice(l)),
                    MergeFavor::Theirs => ts.iter().for_each(|l| out.extend_from_slice(l)),
                    MergeFavor::Union => {
                        os.iter().for_each(|l| out.extend_from_slice(l));
                        if !ts.is_empty() && out.last().is_some_and(|c| *c != b'\n') {
                            out.push(b'\n');
                        }
                        ts.iter().for_each(|l| out.extend_from_slice(l));
                        if idx + 1 < n && out.last().is_some_and(|c| *c != b'\n') {
                            out.push(b'\n');
                        }
                    }
                    MergeFavor::None => {
                        conflicts += 1;
                        let m = |c: char| c.to_string().repeat(marker);
                        let label = |s: &str| {
                            if s.is_empty() {
                                String::new()
                            } else {
                                format!(" {s}")
                            }
                        };
                        out.extend_from_slice(
                            format!("{}{}\n", m('<'), label(labels[0])).as_bytes(),
                        );
                        section(&mut out, os);
                        if style != MergeStyle::Merge {
                            out.extend_from_slice(
                                format!("{}{}\n", m('|'), label(labels[1])).as_bytes(),
                            );
                            section(&mut out, &bl[b.0..b.1]);
                        }
                        out.extend_from_slice(format!("{}\n", m('=')).as_bytes());
                        section(&mut out, ts);
                        out.extend_from_slice(
                            format!("{}{}\n", m('>'), label(labels[2])).as_bytes(),
                        );
                    }
                }
            }
        }
    }
    (out, conflicts)
}
