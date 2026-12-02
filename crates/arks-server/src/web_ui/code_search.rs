//! Incremental SQLite WAL trigram inverted code search index (`G68` Wave 7A).
//!
//! Persists per-repository trigrams at `<active_forge_dir>/search_trigrams.db` and serves
//! `GET /api/v1/search/code` + `GET /search` (strict HTML escaping, `WEB_UI_CSP`).
//! Pure-Rust linear-time Thompson NFA regex subset (zero external regex crate, zero ReDoS).

use super::auth_api::{enforce_read_visibility, json_response, json_serialize_response};
use super::sqlite_compat::{
    self, Connection, ErrorCode, OpenFlags, OptionalExtension as _, TransactionBehavior, params,
    params_from_iter,
};
use super::store::{ForgeStore, active_forge_dir, parse_form_urlencoded};
use super::{
    ActiveTab, ICON_FILE, RepoContext, html_escape, load_blob, render_page, render_partial,
    resolve_rev_oid,
};
use crate::http::{HttpRequest, HttpResponse};
use arks_oid::Oid;
use arks_repo::Repository;
use serde::{Deserialize, Serialize};
use std::{
    collections::{BTreeMap, HashMap},
    fs,
    path::Path,
    time::{Duration, Instant},
};

const MAX_BLOB_BYTES: usize = 1024 * 1024;
const MAX_REGEX_LEN: usize = 256;
const MAX_QUERY_TRIGRAMS: usize = 12;
const MAX_READONLY_SCAN_FILES: usize = 2_000;
const DEFAULT_LIMIT: usize = 50;
const MAX_LIMIT: usize = 200;
const UNPATCHED: usize = usize::MAX;
const BUSY_RETRY_BUDGET: Duration = Duration::from_secs(10);
const BUSY_MAX_ATTEMPTS: u32 = 64;

type Plan = Vec<Vec<[u8; 3]>>;

/// Statistics returned by [`ensure_trigram_index`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrigramIndexStats {
    pub indexed_head_oid: String,
    pub file_count: usize,
    pub trigram_count: usize,
    pub files_indexed: usize,
    pub files_removed: usize,
    pub cache_hit: bool,
}

/// Query parameters for [`search_code`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrigramSearchQuery {
    pub q: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub limit: usize,
    pub rev: String,
}

impl Default for TrigramSearchQuery {
    fn default() -> Self {
        Self {
            q: String::new(),
            regex: false,
            case_sensitive: false,
            limit: DEFAULT_LIMIT,
            rev: "HEAD".into(),
        }
    }
}

/// Single line match returned by [`search_code`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct CodeSearchHit {
    pub path: String,
    pub line_number: usize,
    pub column: usize,
    pub line_text: String,
}

/// Structured response returned by [`search_code`] and `GET /api/v1/search/code`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TrigramSearchResponse {
    pub query: String,
    pub regex: bool,
    pub case_sensitive: bool,
    pub rev: String,
    pub indexed_head_oid: String,
    pub hits: Vec<CodeSearchHit>,
    pub total_hits: usize,
    pub truncated: bool,
    pub candidates_scanned: usize,
    pub elapsed_ms: u64,
}

enum SearchError {
    BadRequest(String),
    NotFound(String),
    Internal(String),
}

impl SearchError {
    fn into_message(self) -> String {
        match self {
            Self::BadRequest(m) | Self::NotFound(m) | Self::Internal(m) => m,
        }
    }
}

fn db_err(e: sqlite_compat::Error) -> String {
    format!("trigram sqlite: {e}")
}

fn is_sqlite_busy(err: &sqlite_compat::Error) -> bool {
    matches!(
        err.sqlite_error_code(),
        Some(ErrorCode::DatabaseBusy | ErrorCode::DatabaseLocked)
    ) || matches!(
        err,
        sqlite_compat::Error::SqliteFailure(f, _) if matches!(f.extended_code & 0xff, 5 | 6)
    )
}

fn with_busy_retry<T, F: FnMut() -> sqlite_compat::Result<T>>(
    mut op: F,
) -> sqlite_compat::Result<T> {
    let deadline = Instant::now() + BUSY_RETRY_BUDGET;
    let mut attempt = 0u32;
    loop {
        match op() {
            Ok(v) => return Ok(v),
            Err(e)
                if is_sqlite_busy(&e)
                    && attempt < BUSY_MAX_ATTEMPTS
                    && Instant::now() < deadline =>
            {
                attempt += 1;
                let backoff_ms = u64::from((attempt * 5).min(100));
                std::thread::sleep(Duration::from_millis(backoff_ms));
            }
            Err(e) => return Err(e),
        }
    }
}

fn open_db(common_dir: &Path) -> Result<Connection, String> {
    let dir = active_forge_dir(common_dir);
    fs::create_dir_all(&dir).map_err(|e| format!("create forge dir: {e}"))?;
    let db_path = dir.join("search_trigrams.db");
    let ddl = "PRAGMA busy_timeout=10000; PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; PRAGMA temp_store=MEMORY;\
        CREATE TABLE IF NOT EXISTS meta (key TEXT PRIMARY KEY, value TEXT NOT NULL);\
        CREATE TABLE IF NOT EXISTS files (file_id INTEGER PRIMARY KEY, path TEXT UNIQUE NOT NULL, blob_oid TEXT NOT NULL, size_bytes INTEGER NOT NULL);\
        CREATE TABLE IF NOT EXISTS trigrams (trigram BLOB NOT NULL, file_id INTEGER NOT NULL, PRIMARY KEY (trigram, file_id)) WITHOUT ROWID;\
        CREATE INDEX IF NOT EXISTS idx_trigrams_file_id ON trigrams(file_id);";
    with_busy_retry(|| {
        let conn = Connection::open(&db_path)?;
        conn.execute_batch(ddl)?;
        Ok(conn)
    })
    .map_err(db_err)
}

fn open_existing_db_readonly(common_dir: &Path) -> Option<Connection> {
    let db_path = active_forge_dir(common_dir).join("search_trigrams.db");
    if !db_path.is_file() {
        return None;
    }
    let flags = OpenFlags::SQLITE_OPEN_READ_WRITE | OpenFlags::SQLITE_OPEN_NO_MUTEX;
    with_busy_retry(|| {
        let conn = Connection::open_with_flags(&db_path, flags)?;
        conn.execute_batch(
            "PRAGMA busy_timeout=10000; PRAGMA query_only=ON; PRAGMA temp_store=MEMORY;",
        )?;
        Ok(conn)
    })
    .ok()
}

fn cached_stats(conn: &Connection, hex: &str) -> sqlite_compat::Result<Option<TrigramIndexStats>> {
    let sql = "SELECT value FROM meta WHERE key=?1";
    let get = |k| {
        conn.query_row(sql, params![k], |r| r.get::<_, String>(0))
            .optional()
    };
    if get("indexed_head_oid")?.as_deref() != Some(hex) {
        return Ok(None);
    }
    let num = |k| get(k).map(|v| v.and_then(|s| s.parse().ok()).unwrap_or(0));
    Ok(Some(TrigramIndexStats {
        indexed_head_oid: hex.into(),
        file_count: num("file_count")?,
        trigram_count: num("trigram_count")?,
        files_indexed: 0,
        files_removed: 0,
        cache_hit: true,
    }))
}

fn extract_trigrams(bytes: &[u8], cap: usize) -> Vec<[u8; 3]> {
    if bytes.len() < 3 {
        return Vec::new();
    }
    let lo: Vec<u8> = if bytes.is_ascii() {
        bytes.iter().map(u8::to_ascii_lowercase).collect()
    } else {
        String::from_utf8_lossy(bytes).to_lowercase().into_bytes()
    };
    let pack = |w: &[u8]| (u32::from(w[0]) << 16) | (u32::from(w[1]) << 8) | u32::from(w[2]);
    let mut p: Vec<u32> = lo.windows(3).map(pack).collect();
    p.sort_unstable();
    p.dedup();
    let step = if cap > 0 && p.len() > cap {
        (p.len() / cap).max(1)
    } else {
        1
    };
    let take = if cap > 0 { cap } else { p.len() };
    p.into_iter()
        .step_by(step)
        .take(take)
        .map(|v| [(v >> 16) as u8, (v >> 8) as u8, v as u8])
        .collect()
}

fn sync_tx(
    repo: &Repository,
    hex: &str,
    tree: &HashMap<String, Oid>,
    conn: &mut Connection,
) -> sqlite_compat::Result<TrigramIndexStats> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Immediate)?;
    if let Some(st) = cached_stats(&tx, hex)? {
        tx.commit()?;
        return Ok(st);
    }
    let cur: HashMap<String, (i64, String)> = {
        let mut q = tx.prepare("SELECT file_id,path,blob_oid FROM files")?;
        let rows = q.query_map([], |r| Ok((r.get(1)?, (r.get(0)?, r.get(2)?))))?;
        rows.collect::<sqlite_compat::Result<_>>()?
    };
    let (mut removed, mut indexed) = (0usize, 0usize);
    let del = |id: i64| -> sqlite_compat::Result<()> {
        tx.execute("DELETE FROM trigrams WHERE file_id=?1", params![id])?;
        tx.execute("DELETE FROM files WHERE file_id=?1", params![id])?;
        Ok(())
    };
    for (p, &(id, _)) in &cur {
        if !tree.contains_key(p) {
            del(id)?;
            removed += 1;
        }
    }
    type BlobTrigrams = Option<(usize, Vec<[u8; 3]>)>;
    let mut cache: HashMap<Oid, BlobTrigrams> = HashMap::new();
    {
        let mut ins_f = tx.prepare("INSERT INTO files VALUES(NULL,?1,?2,?3)")?;
        let mut ins_t = tx.prepare("INSERT OR IGNORE INTO trigrams VALUES(?1,?2)")?;
        for (path, &boid) in tree {
            let bhex = boid.to_hex();
            let prev = cur.get(path.as_str());
            if let Some(&(id, ref old)) = prev {
                if *old == bhex {
                    continue;
                }
                del(id)?;
            }
            let entry = cache.entry(boid).or_insert_with(|| {
                let b = load_blob(repo, &boid)?;
                (b.len() <= MAX_BLOB_BYTES && !b[..b.len().min(8192)].contains(&0))
                    .then(|| (b.len(), extract_trigrams(&b, 0)))
            });
            let Some((sz, tgs)) = entry.as_ref() else {
                removed += usize::from(prev.is_some());
                continue;
            };
            ins_f.execute(params![path, bhex, *sz as i64])?;
            let fid = tx.last_insert_rowid();
            for tg in tgs {
                ins_t.execute(params![tg.as_slice(), fid])?;
            }
            indexed += 1;
        }
    }
    let fc: i64 = tx.query_row("SELECT COUNT(*) FROM files", [], |r| r.get(0))?;
    let tc: i64 = tx.query_row("SELECT COUNT(*) FROM trigrams", [], |r| r.get(0))?;
    let msql = "INSERT INTO meta VALUES(?1,?2) ON CONFLICT(key) DO UPDATE SET value=excluded.value";
    tx.execute(msql, params!["indexed_head_oid", hex])?;
    tx.execute(msql, params!["file_count", fc.to_string()])?;
    tx.execute(msql, params!["trigram_count", tc.to_string()])?;
    tx.commit()?;
    Ok(TrigramIndexStats {
        indexed_head_oid: hex.into(),
        file_count: fc.max(0) as usize,
        trigram_count: tc.max(0) as usize,
        files_indexed: indexed,
        files_removed: removed,
        cache_hit: false,
    })
}

fn sync_head_index(
    repo: &Repository,
    target_oid: &Oid,
    rev_label: &str,
    c: &mut Connection,
) -> Result<TrigramIndexStats, String> {
    let hex = target_oid.to_hex();
    if let Some(st) = with_busy_retry(|| cached_stats(c, &hex)).map_err(db_err)? {
        return Ok(st);
    }
    let tree = arks_repo::tree_blob_map(repo, target_oid)
        .map_err(|e| format!("walk `{rev_label}`: {e}"))?;
    with_busy_retry(|| sync_tx(repo, &hex, &tree, c)).map_err(db_err)
}

/// Incrementally build or refresh the per-repository SQLite WAL trigram index pinned strictly
/// to `HEAD` (returns in `< 1 ms` when `indexed_head_oid` already matches). Refuses to mutate
/// disk for non-`HEAD` revisions or archived repositories.
pub fn ensure_trigram_index(repo: &Repository, rev: &str) -> Result<TrigramIndexStats, String> {
    let eff = match rev.trim() {
        "" => "HEAD",
        r => r,
    };
    let target_oid =
        resolve_rev_oid(repo, eff).ok_or_else(|| format!("revision not found: `{eff}`"))?;
    if resolve_rev_oid(repo, "HEAD") != Some(target_oid) {
        return Err(format!(
            "trigram index is pinned to HEAD; revision `{eff}` differs from HEAD"
        ));
    }
    if ForgeStore::load_shared(repo.common_dir()).archived {
        let hex = target_oid.to_hex();
        if let Some(conn) = open_existing_db_readonly(repo.common_dir())
            && let Ok(Some(st)) = with_busy_retry(|| cached_stats(&conn, &hex))
        {
            return Ok(st);
        }
        return Err("repository is archived; trigram index is read-only".into());
    }
    sync_head_index(repo, &target_oid, eff, &mut open_db(repo.common_dir())?)
}

// --- One-Pass Pure-Rust Thompson NFA Regex Engine & Sound Trigram Planner ---

fn fold(c: char, cs: bool) -> char {
    if cs {
        c
    } else {
        c.to_lowercase().next().unwrap_or(c)
    }
}

enum Pred {
    Lit(char),
    Any,
    Class(bool, Vec<(char, char)>, u8),
}

impl Pred {
    fn matches(&self, c: char, cs: bool) -> bool {
        match self {
            Self::Lit(p) => fold(c, cs) == fold(*p, cs),
            Self::Any => true,
            Self::Class(neg, ranges, sh) => {
                let fc = fold(c, cs);
                let mut hit = ranges.iter().any(|&(lo, hi)| {
                    let (a, b) = (fold(lo, cs), fold(hi, cs));
                    (lo..=hi).contains(&c) || (a <= b && (a..=b).contains(&fc))
                });
                if !hit && *sh != 0 {
                    let (d, w, s) = (
                        c.is_ascii_digit(),
                        c.is_ascii_alphanumeric() || c == '_',
                        c.is_whitespace(),
                    );
                    let fl = [d, !d, w, !w, s, !s];
                    hit = (0..6).any(|i| *sh & (1 << i) != 0 && fl[i]);
                }
                hit ^ *neg
            }
        }
    }
}

enum St {
    Pred(Pred, usize),
    Anchor(bool, usize),
    Eps(usize),
    Split(usize, usize),
    Match,
}

struct Frag(usize, Vec<usize>, Option<char>, Plan);

struct Compiler(Vec<char>, usize, usize, Vec<St>);

impl Compiler {
    fn compile(pattern: &str, cs: bool) -> Result<(RegexNfa, Plan), String> {
        let chars: Vec<char> = pattern.chars().collect();
        if chars.len() > MAX_REGEX_LEN {
            return Err(format!("regex exceeds max {MAX_REGEX_LEN} chars"));
        }
        let mut c = Self(chars, 0, 0, vec![St::Match]);
        let f = c.alt()?;
        if c.1 != c.0.len() {
            return Err("unmatched `)` in regex".into());
        }
        c.patch(&f.1, 0);
        Ok((RegexNfa(c.3, f.0, cs), f.3))
    }

    fn peek(&self) -> Option<char> {
        self.0.get(self.1).copied()
    }

    fn next(&mut self) -> Option<char> {
        let ch = self.peek()?;
        self.1 += 1;
        Some(ch)
    }

    fn esc(&mut self) -> Result<(char, u8), String> {
        let e = self.next().ok_or("unterminated escape in regex")?;
        let lit = match e {
            't' => '\t',
            'n' => '\n',
            'r' => '\r',
            _ => e,
        };
        let sh = b"dDwWsS"
            .iter()
            .position(|&b| b as char == e)
            .map_or(0, |i| 1 << i);
        Ok((lit, sh))
    }

    fn push(&mut self, st: St) -> Result<usize, String> {
        if self.3.len() >= 1024 {
            return Err("regex exceeds NFA state limit".into());
        }
        self.3.push(st);
        Ok(self.3.len() - 1)
    }

    fn patch(&mut self, outs: &[usize], tgt: usize) {
        for &id in outs {
            if let St::Pred(_, o) | St::Anchor(_, o) | St::Eps(o) | St::Split(_, o) =
                &mut self.3[id]
            {
                *o = tgt;
            }
        }
    }

    fn alt(&mut self) -> Result<Frag, String> {
        let first = self.concat()?;
        if self.peek() != Some('|') {
            return Ok(first);
        }
        let (mut s, mut o, mut br) = (first.0, first.1, first.3);
        let mut ok = !br.is_empty();
        while self.peek() == Some('|') {
            self.1 += 1;
            let r = self.concat()?;
            s = self.push(St::Split(s, r.0))?;
            o.extend(r.1);
            ok = ok && !r.3.is_empty() && br.len() + r.3.len() <= 16;
            if ok {
                br.extend(r.3);
            }
        }
        Ok(Frag(s, o, None, if ok { br } else { Vec::new() }))
    }

    fn concat(&mut self) -> Result<Frag, String> {
        let (mut acc, mut n): (Option<Frag>, usize) = (None, 0);
        let (mut run, mut tgs, mut or_p) = (String::new(), Vec::new(), Vec::new());
        while !matches!(self.peek(), None | Some('|' | ')')) {
            let f = self.quant()?;
            n += 1;
            if let Some(c) = f.2 {
                run.push(c);
            } else {
                tgs.extend(extract_trigrams(run.as_bytes(), MAX_QUERY_TRIGRAMS));
                run.clear();
                if f.3.len() == 1 {
                    tgs.extend(f.3[0].iter().copied());
                } else if !f.3.is_empty() && or_p.is_empty() {
                    or_p = f.3.clone();
                }
            }
            acc = Some(match acc {
                None => f,
                Some(p) => {
                    self.patch(&p.1, f.0);
                    Frag(p.0, f.1, None, Vec::new())
                }
            });
        }
        let Some(mut out) = acc else {
            let id = self.push(St::Eps(UNPATCHED))?;
            return Ok(Frag(id, vec![id], None, Vec::new()));
        };
        if n == 1 {
            return Ok(out);
        }
        tgs.extend(extract_trigrams(run.as_bytes(), MAX_QUERY_TRIGRAMS));
        tgs.sort_unstable();
        tgs.dedup();
        tgs.truncate(MAX_QUERY_TRIGRAMS);
        out.3 = if tgs.is_empty() { or_p } else { vec![tgs] };
        Ok(out)
    }

    fn quant(&mut self) -> Result<Frag, String> {
        let mut f = self.atom()?;
        while let Some(q @ ('*' | '+' | '?')) = self.peek() {
            self.1 += 1 + usize::from(self.0.get(self.1 + 1) == Some(&'?'));
            let sp = self.push(St::Split(f.0, UNPATCHED))?;
            if q == '?' {
                f.1.push(sp);
            } else {
                self.patch(&f.1, sp);
                f.1 = vec![sp];
            }
            if q != '+' {
                f.0 = sp;
                f.3.clear();
            }
            f.2 = None;
        }
        Ok(f)
    }

    fn atom(&mut self) -> Result<Frag, String> {
        let ch = self.next().ok_or("unexpected end of regex")?;
        let mut lit = None;
        let st = match ch {
            '*' | '+' | '?' => return Err(format!("unexpected quantifier `{ch}`")),
            '.' => St::Pred(Pred::Any, UNPATCHED),
            '^' | '$' => St::Anchor(ch == '^', UNPATCHED),
            '(' => {
                self.2 += 1;
                if self.2 > 16 {
                    return Err("regex depth exceeded".into());
                }
                let inner = self.alt()?;
                if self.next() != Some(')') {
                    return Err("unclosed `(` in regex".into());
                }
                self.2 -= 1;
                return Ok(inner);
            }
            '[' => St::Pred(self.class()?, UNPATCHED),
            _ => {
                let (c, sh) = if ch == '\\' { self.esc()? } else { (ch, 0) };
                if sh == 0 {
                    lit = Some(c);
                }
                let p = if sh != 0 {
                    Pred::Class(false, vec![], sh)
                } else {
                    Pred::Lit(c)
                };
                St::Pred(p, UNPATCHED)
            }
        };
        let id = self.push(st)?;
        Ok(Frag(id, vec![id], lit, Vec::new()))
    }

    fn class(&mut self) -> Result<Pred, String> {
        let neg = self.peek() == Some('^');
        self.1 += usize::from(neg);
        let (mut ranges, mut sh, mut first) = (Vec::new(), 0u8, true);
        while let Some(c) = self.next() {
            if c == ']' && !first {
                return Ok(Pred::Class(neg, ranges, sh));
            }
            first = false;
            let lo = if c == '\\' {
                let (ec, bit) = self.esc()?;
                if bit != 0 {
                    sh |= bit;
                    continue;
                }
                ec
            } else {
                c
            };
            let hi =
                if self.peek() == Some('-') && self.0.get(self.1 + 1).is_some_and(|&n| n != ']') {
                    self.1 += 1;
                    match self.next() {
                        Some('\\') => self.esc()?.0,
                        Some(x) => x,
                        None => return Err("unterminated class range".into()),
                    }
                } else {
                    lo
                };
            if lo > hi {
                return Err(format!("reversed range `{lo}-{hi}`"));
            }
            ranges.push((lo, hi));
        }
        Err("unclosed `[` in regex".into())
    }
}

struct RegexNfa(Vec<St>, usize, bool);

impl RegexNfa {
    fn eps(&self, dst: &mut [Option<usize>], stk: &mut Vec<(usize, usize)>, b: (bool, bool)) {
        while let Some((i, s)) = stk.pop() {
            if dst[i].is_some_and(|p| p <= s) {
                continue;
            }
            dst[i] = Some(s);
            match self.0[i] {
                St::Split(x, y) => stk.extend([(y, s), (x, s)]),
                St::Eps(o) => stk.push((o, s)),
                St::Anchor(st, o) if (st && b.0) || (!st && b.1) => stk.push((o, s)),
                _ => {}
            }
        }
    }

    fn find(&self, line: &str) -> Option<usize> {
        let chars: Vec<char> = line.chars().collect();
        let n = self.0.len();
        let (mut cur, mut nxt, mut seed, mut stk) = (
            vec![None; n],
            vec![None; n],
            vec![None; n],
            Vec::with_capacity(n.min(32)),
        );
        let mut best: Option<usize> = None;
        for pos in 0..=chars.len() {
            let end = pos == chars.len();
            if best.is_none() {
                stk.push((self.1, pos));
                self.eps(&mut cur, &mut stk, (pos == 0, end));
            }
            if let Some(m) = cur[0] {
                best = Some(best.map_or(m, |p| p.min(m)));
            }
            if let Some(b) = best
                && !cur.iter().any(|s| s.is_some_and(|st| st < b))
            {
                return Some(b);
            }
            if end {
                break;
            }
            seed.fill(None);
            for (i, &sc_opt) in cur.iter().enumerate() {
                if let Some(sc) = sc_opt
                    && !best.is_some_and(|b| sc >= b)
                    && let St::Pred(ref p, o) = self.0[i]
                    && p.matches(chars[pos], self.2)
                    && seed[o].is_none_or(|prev| sc < prev)
                {
                    seed[o] = Some(sc);
                }
            }
            nxt.fill(None);
            stk.clear();
            for (o, &sc_opt) in seed.iter().enumerate() {
                if let Some(sc) = sc_opt {
                    stk.push((o, sc));
                }
            }
            if stk.len() > 1 {
                stk.sort_unstable_by_key(|&(_, sc)| std::cmp::Reverse(sc));
            }
            self.eps(&mut nxt, &mut stk, (false, pos + 1 == chars.len()));
            std::mem::swap(&mut cur, &mut nxt);
        }
        best
    }
}

// --- Query Execution, JSON REST API, and SSR Web UI ---

fn find_lit(line: &str, needle: &str, lower: &str, cs: bool) -> Option<usize> {
    if needle.is_empty() {
        return Some(0);
    }
    if cs {
        return line.find(needle).map(|b| line[..b].chars().count());
    }
    if line.is_ascii() && lower.is_ascii() {
        let (lb, nb) = (line.as_bytes(), lower.as_bytes());
        return lb
            .windows(nb.len())
            .position(|w| w.eq_ignore_ascii_case(nb));
    }
    let f = line.to_lowercase();
    f.find(lower).map(|b| f[..b].chars().count())
}

fn query_and(conn: &Connection, tgs: &[[u8; 3]]) -> sqlite_compat::Result<Vec<(String, String)>> {
    let sub = vec!["SELECT file_id FROM trigrams WHERE trigram=?"; tgs.len()].join(" INTERSECT ");
    let sql = format!("SELECT path,blob_oid FROM files WHERE file_id IN ({sub}) ORDER BY path ASC");
    let mut st = conn.prepare(&sql)?;
    let p = params_from_iter(tgs.iter().map(|t| t.as_slice()));
    st.query_map(p, |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
}

fn load_candidates(conn: &Connection, plan: &Plan) -> sqlite_compat::Result<Vec<(String, String)>> {
    match plan.as_slice() {
        [] => {
            let mut st = conn.prepare("SELECT path,blob_oid FROM files ORDER BY path ASC")?;
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?.collect()
        }
        [only] => query_and(conn, only),
        many => {
            let mut m = BTreeMap::new();
            for tgs in many {
                m.extend(query_and(conn, tgs)?);
            }
            Ok(m.into_iter().collect())
        }
    }
}

fn load_candidates_for_oid(
    conn: &mut Connection,
    target_hex: &str,
    plan: &Plan,
) -> sqlite_compat::Result<Option<Vec<(String, String)>>> {
    let tx = conn.transaction_with_behavior(TransactionBehavior::Deferred)?;
    let indexed: Option<String> = tx
        .query_row(
            "SELECT value FROM meta WHERE key=?1",
            params!["indexed_head_oid"],
            |r| r.get(0),
        )
        .optional()?;
    if indexed.as_deref() != Some(target_hex) {
        return Ok(None);
    }
    let rows = load_candidates(&tx, plan)?;
    tx.commit()?;
    Ok(Some(rows))
}

struct LineMatcher<'a> {
    query: &'a str,
    lower: &'a str,
    case_sensitive: bool,
    nfa: Option<&'a RegexNfa>,
}

impl LineMatcher<'_> {
    fn scan_blob(
        &self,
        path: &str,
        blob: &[u8],
        limit: usize,
        hits: &mut Vec<CodeSearchHit>,
    ) -> bool {
        if blob.len() > MAX_BLOB_BYTES || blob[..blob.len().min(8192)].contains(&0) {
            return false;
        }
        for (idx, line) in String::from_utf8_lossy(blob).lines().enumerate() {
            let col = match self.nfa {
                Some(r) => r.find(line),
                None => find_lit(line, self.query, self.lower, self.case_sensitive),
            };
            if let Some(col) = col {
                if hits.len() >= limit {
                    return true;
                }
                hits.push(CodeSearchHit {
                    path: path.to_string(),
                    line_number: idx + 1,
                    column: col + 1,
                    line_text: line.chars().take(240).collect(),
                });
            }
        }
        false
    }
}

fn search_tree_readonly(
    repo: &Repository,
    target_oid: &Oid,
    rev_label: &str,
    matcher: &LineMatcher<'_>,
    limit: usize,
) -> Result<(Vec<CodeSearchHit>, bool, usize), SearchError> {
    let tree = arks_repo::tree_blob_map(repo, target_oid)
        .map_err(|e| SearchError::Internal(format!("walk `{rev_label}`: {e}")))?;
    let mut entries: Vec<(String, Oid)> = tree.into_iter().collect();
    entries.sort_unstable_by(|a, b| a.0.cmp(&b.0));
    let capped = entries.len() > MAX_READONLY_SCAN_FILES;
    let (mut hits, mut truncated, mut scanned) = (Vec::new(), false, 0usize);
    for (path, boid) in entries.into_iter().take(MAX_READONLY_SCAN_FILES) {
        scanned += 1;
        let Some(b) = load_blob(repo, &boid) else {
            continue;
        };
        if matcher.scan_blob(&path, &b, limit, &mut hits) {
            truncated = true;
            break;
        }
    }
    if capped {
        truncated = true;
    }
    Ok((hits, truncated, scanned))
}

fn search_code_typed(
    repo: &Repository,
    q: &TrigramSearchQuery,
) -> Result<TrigramSearchResponse, SearchError> {
    let t0 = Instant::now();
    if q.q.is_empty() {
        return Err(SearchError::BadRequest(
            "search query `q` must not be empty".into(),
        ));
    }
    let r = q.rev.trim();
    let rev = if r.is_empty() { "HEAD" } else { r };
    let lim = if q.limit == 0 { DEFAULT_LIMIT } else { q.limit }.min(MAX_LIMIT);
    let lower = q.q.to_lowercase();
    let (nfa, plan) = if q.regex {
        let (n, p) = Compiler::compile(&q.q, q.case_sensitive).map_err(SearchError::BadRequest)?;
        (Some(n), p)
    } else {
        let t = extract_trigrams(q.q.as_bytes(), MAX_QUERY_TRIGRAMS);
        (None, if t.is_empty() { vec![] } else { vec![t] })
    };
    let target_oid = resolve_rev_oid(repo, rev)
        .ok_or_else(|| SearchError::NotFound(format!("revision not found: `{rev}`")))?;
    let target_hex = target_oid.to_hex();
    let is_head = resolve_rev_oid(repo, "HEAD") == Some(target_oid);
    let archived = ForgeStore::load_shared(repo.common_dir()).archived;
    let matcher = LineMatcher {
        query: &q.q,
        lower: &lower,
        case_sensitive: q.case_sensitive,
        nfa: nfa.as_ref(),
    };

    let indexed_candidates = if is_head {
        if !archived {
            let mut conn = open_db(repo.common_dir()).map_err(SearchError::Internal)?;
            let _ = sync_head_index(repo, &target_oid, rev, &mut conn)
                .map_err(SearchError::Internal)?;
            with_busy_retry(|| load_candidates_for_oid(&mut conn, &target_hex, &plan))
                .map_err(|e| SearchError::Internal(db_err(e)))?
        } else if let Some(mut conn) = open_existing_db_readonly(repo.common_dir()) {
            with_busy_retry(|| load_candidates_for_oid(&mut conn, &target_hex, &plan))
                .ok()
                .flatten()
        } else {
            None
        }
    } else {
        None
    };

    let (hits, truncated, scanned) = if let Some(candidates) = indexed_candidates {
        let (mut hits, mut truncated, mut scanned) = (Vec::new(), false, 0usize);
        for (path, bhex) in candidates {
            scanned += 1;
            let Some(b) = Oid::from_hex(&bhex).ok().and_then(|o| load_blob(repo, &o)) else {
                continue;
            };
            if matcher.scan_blob(&path, &b, lim, &mut hits) {
                truncated = true;
                break;
            }
        }
        (hits, truncated, scanned)
    } else {
        search_tree_readonly(repo, &target_oid, rev, &matcher, lim)?
    };

    let total_hits = hits.len();
    Ok(TrigramSearchResponse {
        query: q.q.clone(),
        regex: q.regex,
        case_sensitive: q.case_sensitive,
        rev: rev.into(),
        indexed_head_oid: target_hex,
        hits,
        total_hits,
        truncated,
        candidates_scanned: scanned,
        elapsed_ms: t0.elapsed().as_millis() as u64,
    })
}

/// Execute a trigram-indexed literal or bounded-regex code search across `repo`.
pub fn search_code(
    repo: &Repository,
    q: &TrigramSearchQuery,
) -> Result<TrigramSearchResponse, String> {
    search_code_typed(repo, q).map_err(SearchError::into_message)
}

fn parse_query(raw: &str, def_rev: &str) -> TrigramSearchQuery {
    let p = parse_form_urlencoded(raw.as_bytes());
    let flag = |k| {
        p.get(k)
            .is_some_and(|v| matches!(v.trim().to_ascii_lowercase().as_str(), "1" | "true" | "on"))
    };
    let lim = p
        .get("limit")
        .and_then(|v| v.trim().parse().ok())
        .unwrap_or(DEFAULT_LIMIT);
    let rev = p.get("rev").map_or("", String::as_str).trim();
    TrigramSearchQuery {
        q: p.get("q").cloned().unwrap_or_default(),
        regex: flag("regex"),
        case_sensitive: flag("case_sensitive"),
        limit: lim.clamp(1, MAX_LIMIT),
        rev: if rev.is_empty() { def_rev } else { rev }.into(),
    }
}

/// REST API handler for `GET /api/v1/search/code?q=...&regex=0|1&case_sensitive=0|1&limit=...&rev=...`.
pub fn handle_api_code_search(repo: &Repository, req: &HttpRequest) -> HttpResponse {
    let store = ForgeStore::load_shared(repo.common_dir());
    if let Err(denied) = enforce_read_visibility(&store, req) {
        return denied;
    }
    let err = |st, msg: &str| json_response(st, &serde_json::json!({ "ok": false, "error": msg }));
    let query = parse_query(&req.query, "HEAD");
    if query.q.is_empty() {
        return err(400, "query parameter `q` is required");
    }
    match search_code_typed(repo, &query) {
        Ok(res) => json_serialize_response(200, &res),
        Err(SearchError::BadRequest(m)) => err(400, &m),
        Err(SearchError::NotFound(m)) => err(404, &m),
        Err(SearchError::Internal(m)) => err(500, &m),
    }
}

/// SSR Web UI handler for `GET /search?q=...` (full page or HTMX fragment; `WEB_UI_CSP`).
pub(crate) fn render_code_search_page(
    repo: &Repository,
    req: &HttpRequest,
    ctx: &RepoContext,
) -> HttpResponse {
    let q = parse_query(&req.query, &ctx.default_branch);
    let m = ctx.mount_prefix();
    let inline = ctx.htmx.is_htmx
        && !ctx.htmx.is_boosted
        && ctx.htmx.target.as_deref() == Some("file-search-results");
    if inline && q.q.trim().is_empty() {
        return render_partial(200, "");
    }
    let results = if q.q.is_empty() {
        "<div class=\"card\"><div class=\"card-body muted\">Enter a literal or regex pattern to search repository code.</div></div>".into()
    } else {
        match search_code(repo, &q) {
            Ok(res) => {
                let er = html_escape(&res.rev);
                let mut rows = String::new();
                let mut file_hits = 0usize;
                if !q.regex
                    && let Some(commit_oid) = resolve_rev_oid(repo, &res.rev)
                    && let Ok(tree) = arks_repo::commit_tree_map(repo, &commit_oid)
                {
                    let needle_lower = q.q.trim().to_ascii_lowercase();
                    let mut paths: Vec<String> = tree
                        .into_keys()
                        .filter(|p| {
                            if q.case_sensitive {
                                p.contains(q.q.trim())
                            } else {
                                p.to_ascii_lowercase().contains(&needle_lower)
                            }
                        })
                        .collect();
                    paths.sort();
                    for path in paths.into_iter().take(20) {
                        let ep = html_escape(&path);
                        rows.push_str(&format!(
                            "<tr><td>{ICON_FILE} <a href=\"{m}/blob/{er}/{ep}\"><strong>{ep}</strong></a> <span class=\"badge\">file</span></td></tr>"
                        ));
                        file_hits += 1;
                    }
                }
                for h in &res.hits {
                    let (ep, el) = (html_escape(&h.path), html_escape(&h.line_text));
                    let ln = h.line_number;
                    rows.push_str(&format!("<tr><td>{ICON_FILE} <a href=\"{m}/blob/{er}/{ep}#L{ln}\"><strong>{ep}:{ln}</strong></a><div class=\"muted mono u-text-sm\">{el}</div></td></tr>"));
                }
                if rows.is_empty() {
                    rows.push_str(
                        "<tr><td class=\"muted\">No matching files or code lines.</td></tr>",
                    );
                }
                let eq = html_escape(&res.query);
                format!(
                    "<div class=\"card\"><div class=\"card-header\"><strong>Code search results for &ldquo;{eq}&rdquo;</strong><span class=\"muted\">{file_hits} file(s) · {} hit(s) · {} candidate(s) · {} ms</span></div><table class=\"tree-table\">{rows}</table></div>",
                    res.total_hits, res.candidates_scanned, res.elapsed_ms
                )
            }
            Err(e) => format!(
                "<div class=\"card\"><div class=\"card-body\">Search error: {}</div></div>",
                html_escape(&e)
            ),
        }
    };
    if inline {
        return render_partial(200, &results);
    }
    let rx = if q.regex { " checked" } else { "" };
    let cs = if q.case_sensitive { " checked" } else { "" };
    let (eq, er) = (html_escape(&q.q), html_escape(&q.rev));
    let body = format!(
        "<div class=\"card\"><div class=\"card-header\"><strong>Trigram Code Search</strong></div>\
         <form class=\"card-body u-flex u-gap-2 u-wrap\" method=\"get\" action=\"{m}/search\">\
           <input class=\"input u-grow-2\" type=\"search\" name=\"q\" value=\"{eq}\" placeholder=\"Search code...\" />\
           <input class=\"input\" type=\"text\" name=\"rev\" value=\"{er}\" placeholder=\"HEAD\" />\
           <label class=\"u-flex u-items-center u-gap-xs\"><input type=\"checkbox\" name=\"regex\" value=\"1\"{rx} /> Regex</label>\
           <label class=\"u-flex u-items-center u-gap-xs\"><input type=\"checkbox\" name=\"case_sensitive\" value=\"1\"{cs} /> Case</label>\
           <button class=\"btn btn-primary\" type=\"submit\">Search</button></form></div>{results}"
    );
    let title = format!("Code Search — {}", ctx.name);
    render_page(200, ctx, ActiveTab::Code, &title, &body)
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::ObjectStore as _;

    fn put(r: &mut Repository, k: ObjectKind, d: &[u8]) -> Oid {
        let fmt = r.object_format();
        r.store_mut()
            .put(fmt, &RawObject::new(k, d.to_vec()))
            .unwrap()
    }

    fn blob(r: &mut Repository, d: &[u8]) -> Oid {
        put(r, ObjectKind::Blob, d)
    }

    fn te(mode: TreeMode, name: impl Into<String>, oid: Oid) -> TreeEntry {
        TreeEntry {
            mode,
            name: name.into(),
            oid,
        }
    }

    fn mk_tree(r: &mut Repository, es: Vec<TreeEntry>) -> Oid {
        let raw = Tree::new(es).unwrap().encode().unwrap();
        put(r, ObjectKind::Tree, &raw)
    }

    fn commit(r: &mut Repository, es: Vec<TreeEntry>) {
        let sig = Signature {
            name: "arks-test".into(),
            email: "arks-test".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let c = Commit {
            tree: mk_tree(r, es),
            parents: vec![],
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "seed\n".into(),
        };
        let oid = put(r, ObjectKind::Commit, &c.encode().unwrap());
        r.refs_mut().update("refs/heads/main", &oid, None).unwrap();
    }

    fn run(r: &Repository, pat: &str, rx: bool, cs: bool) -> TrigramSearchResponse {
        let q = TrigramSearchQuery {
            q: pat.into(),
            regex: rx,
            case_sensitive: cs,
            ..Default::default()
        };
        search_code(r, &q).unwrap()
    }

    fn get(p: &str, qs: &str) -> HttpRequest {
        HttpRequest::new("GET", p, qs, vec![])
    }

    #[test]
    fn incremental_reindex_literal_regex_case_and_binary_skip() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "s-demo", "Search").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let src = b"pub fn ComputeHash(seed: u64) -> u64 {\n    let alpha_token = seed + 42;\n    alpha_token\n}\n";
        let (b1, b2) = (
            blob(&mut repo, src),
            blob(&mut repo, b"\x00\x01alpha_token_bin\x00"),
        );
        let b3 = blob(&mut repo, b"Notes: beta_token and ComputeHash ref.\n");
        let f = TreeMode::File;
        let e1 = vec![
            te(f, "a.bin", b2),
            te(f, "lib.rs", b1),
            te(f, "notes.txt", b3),
        ];
        commit(&mut repo, e1);

        let st1 = ensure_trigram_index(&repo, "HEAD").unwrap();
        assert!(!st1.cache_hit && st1.file_count == 2 && st1.files_indexed == 2);
        assert!(ensure_trigram_index(&repo, "HEAD").unwrap().cache_hit);

        let ci = run(&repo, "computehash", false, false);
        assert!(ci.total_hits == 2 && ci.hits.iter().all(|h| h.path != "a.bin"));
        assert_eq!(run(&repo, "computehash", false, true).total_hits, 0);
        assert_eq!(run(&repo, "ComputeHash", false, true).total_hits, 2);
        assert_eq!(run(&repo, "42", false, false).total_hits, 1);
        assert!(Compiler::compile(&"a".repeat(300), false).is_err());

        let rx = run(&repo, r"^pub\s+fn\s+[A-Za-z]+\(seed:\s+u\d+\)", true, true);
        assert!(rx.total_hits == 1 && rx.hits[0].path == "lib.rs" && rx.hits[0].line_number == 1);
        let alt = run(&repo, "alpha_token|beta_token", true, false);
        assert_eq!(alt.total_hits, 3);

        let b4 = blob(&mut repo, b"Updated doc with gamma_unique_symbol.\n");
        commit(&mut repo, vec![te(f, "lib.rs", b1), te(f, "notes.txt", b4)]);
        let st2 = ensure_trigram_index(&repo, "HEAD").unwrap();
        assert!(!st2.cache_hit && st2.files_indexed == 1);

        let api =
            handle_api_code_search(&repo, &get("/api/v1/search/code", "q=gamma_unique_symbol"));
        let v: serde_json::Value = serde_json::from_slice(&api.body).unwrap();
        assert!(api.status == 200 && v["total_hits"].as_u64() == Some(1));

        let ctx = RepoContext::from_repo(&repo, Some("127.0.0.1:8080"));
        let req = get("/search", "q=%3Cscript%3Ealert(1)%3C/script%3E");
        let page = render_code_search_page(&repo, &req, &ctx);
        let html = String::from_utf8_lossy(&page.body);
        let h = &page.extra_headers;
        assert!(
            h.iter()
                .any(|(k, _)| k.eq_ignore_ascii_case("content-security-policy"))
        );
        assert!(
            page.status == 200 && !html.contains("<script>") && html.contains("&lt;script&gt;")
        );
    }

    #[test]
    fn trigram_search_under_100ms_on_10000_file_index() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "b-10k", "Bench").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let mut fs = Vec::with_capacity(100);
        for g in 0..100 {
            let s = format!("pub fn wg_{g:02}(v: u64) -> u64 {{ v + {g} }}\n");
            fs.push(blob(&mut repo, s.as_bytes()));
        }
        let nl = blob(&mut repo, b"fn f() { \"quantum_trigram_needle_7742\" }\n");
        let nr = blob(&mut repo, b"fn kinetic_regex_target_99(x: u64) {}\n");
        let mut root = Vec::with_capacity(100);
        for d in 0..100 {
            let mut sub = Vec::with_capacity(100);
            for i in 0..100 {
                let o = match (d, i) {
                    (42, 7) => nl,
                    (88, 3) => nr,
                    _ => fs[(d + i) % 100],
                };
                sub.push(te(TreeMode::File, format!("m{i:02}.rs"), o));
            }
            let tid = mk_tree(&mut repo, sub);
            root.push(te(TreeMode::Tree, format!("p{d:02}"), tid));
        }
        commit(&mut repo, root);

        let st = ensure_trigram_index(&repo, "HEAD").unwrap();
        assert!(st.file_count == 10_000 && st.trigram_count > 100_000);

        let lit = run(&repo, "quantum_trigram_needle_7742", false, false);
        assert!(lit.total_hits == 1 && lit.hits[0].path == "p42/m07.rs");
        assert!(lit.candidates_scanned <= 5 && lit.elapsed_ms < 100);

        let rx = run(&repo, r"fn\s+kinetic_regex_target_\d+", true, false);
        assert!(rx.total_hits == 1 && rx.hits[0].path == "p88/m03.rs");
        assert!(rx.candidates_scanned <= 5 && rx.elapsed_ms < 100);
    }

    fn commit_ref(r: &mut Repository, ref_name: &str, es: Vec<TreeEntry>) -> Oid {
        let sig = Signature {
            name: "arks-test".into(),
            email: "arks-test".into(),
            timestamp: 1_700_000_000,
            timezone: "+0000".into(),
        };
        let c = Commit {
            tree: mk_tree(r, es),
            parents: vec![],
            author: sig.clone(),
            committer: sig,
            gpgsig: None,
            message: "branch-seed\n".into(),
        };
        let oid = put(r, ObjectKind::Commit, &c.encode().unwrap());
        r.refs_mut().update(ref_name, &oid, None).unwrap();
        oid
    }

    #[test]
    fn non_head_rev_and_archived_repo_search_do_not_mutate_trigram_db() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "ro-rev", "Readonly").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let b_main = blob(&mut repo, b"pub const MAIN_HEAD_ONLY_SYM: u64 = 1;\n");
        let b_topic = blob(&mut repo, b"pub const TOPIC_BRANCH_ONLY_SYM: u64 = 2;\n");
        let main_oid = commit_ref(
            &mut repo,
            "refs/heads/main",
            vec![te(TreeMode::File, "main.rs", b_main)],
        );
        let topic_oid = commit_ref(
            &mut repo,
            "refs/heads/topic",
            vec![te(TreeMode::File, "topic.rs", b_topic)],
        );
        let db_path = active_forge_dir(repo.common_dir()).join("search_trigrams.db");

        // Non-HEAD search before any DB exists must succeed without creating search_trigrams.db.
        let pre_res = search_code(
            &repo,
            &TrigramSearchQuery {
                q: "TOPIC_BRANCH_ONLY_SYM".into(),
                rev: "topic".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(pre_res.total_hits, 1);
        assert_eq!(pre_res.indexed_head_oid, topic_oid.to_hex());
        assert!(
            !db_path.exists(),
            "non-HEAD search must not create trigram DB"
        );

        // Build HEAD trigram DB, then search non-HEAD via API and verify DB stays pinned to HEAD.
        let st = ensure_trigram_index(&repo, "HEAD").unwrap();
        assert_eq!(st.indexed_head_oid, main_oid.to_hex());
        assert!(ensure_trigram_index(&repo, "topic").is_err());

        let api_topic = handle_api_code_search(
            &repo,
            &get("/api/v1/search/code", "q=TOPIC_BRANCH_ONLY_SYM&rev=topic"),
        );
        assert_eq!(api_topic.status, 200);
        let v: serde_json::Value = serde_json::from_slice(&api_topic.body).unwrap();
        assert_eq!(v["total_hits"].as_u64(), Some(1));
        assert_eq!(
            v["indexed_head_oid"].as_str(),
            Some(topic_oid.to_hex().as_str())
        );

        let conn = open_existing_db_readonly(repo.common_dir()).unwrap();
        let meta_head: String = conn
            .query_row(
                "SELECT value FROM meta WHERE key='indexed_head_oid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            meta_head,
            main_oid.to_hex(),
            "non-HEAD ?rev= search must NEVER overwrite search_trigrams.db"
        );
        let topic_rows: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM files WHERE path='topic.rs'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(topic_rows, 0);
        drop(conn);

        // Move HEAD to a new commit, archive the repo, and verify HEAD search uses readonly scan
        // without mutating the existing search_trigrams.db (which stays pinned at old main_oid).
        let b_main2 = blob(&mut repo, b"pub const ARCHIVED_NEW_HEAD_SYM: u64 = 3;\n");
        let main2_oid = commit_ref(
            &mut repo,
            "refs/heads/main",
            vec![te(TreeMode::File, "archived.rs", b_main2)],
        );
        let mut store = ForgeStore::load(repo.common_dir());
        store.archived = true;
        store.save(repo.common_dir()).unwrap();

        let arch_res = search_code(
            &repo,
            &TrigramSearchQuery {
                q: "ARCHIVED_NEW_HEAD_SYM".into(),
                rev: "HEAD".into(),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(arch_res.total_hits, 1);
        assert_eq!(arch_res.indexed_head_oid, main2_oid.to_hex());

        let conn2 = open_existing_db_readonly(repo.common_dir()).unwrap();
        let still_old: String = conn2
            .query_row(
                "SELECT value FROM meta WHERE key='indexed_head_oid'",
                [],
                |r| r.get(0),
            )
            .unwrap();
        assert_eq!(
            still_old,
            main_oid.to_hex(),
            "archived repo search must not mutate search_trigrams.db"
        );
    }

    #[test]
    fn api_code_search_maps_400_404_500_and_nfa_handles_alternation_linearly() {
        let dir = tempfile::tempdir().unwrap();
        let bare = super::super::init_bare_repo(dir.path(), "err-map", "Errors").unwrap();
        let mut repo = Repository::open(&bare).unwrap();
        let b1 = blob(&mut repo, b"fn hello_world() {}\n");
        commit(&mut repo, vec![te(TreeMode::File, "lib.rs", b1)]);

        // 400 on empty query, invalid regex, and overly long pattern.
        assert_eq!(
            handle_api_code_search(&repo, &get("/api/v1/search/code", "")).status,
            400
        );
        assert_eq!(
            handle_api_code_search(&repo, &get("/api/v1/search/code", "q=%5Bunclosed&regex=1"))
                .status,
            400
        );
        let too_long = format!("q={}&regex=1", "a".repeat(300));
        assert_eq!(
            handle_api_code_search(&repo, &get("/api/v1/search/code", &too_long)).status,
            400
        );

        // 404 on missing revision.
        assert_eq!(
            handle_api_code_search(
                &repo,
                &get("/api/v1/search/code", "q=hello&rev=nonexistent-branch")
            )
            .status,
            404
        );

        // 500 on internal SQLite error (corrupt search_trigrams.db).
        let fdir = active_forge_dir(repo.common_dir());
        fs::create_dir_all(&fdir).unwrap();
        fs::write(
            fdir.join("search_trigrams.db"),
            b"not-a-valid-sqlite-header",
        )
        .unwrap();
        let err_500 =
            handle_api_code_search(&repo, &get("/api/v1/search/code", "q=hello&rev=HEAD"));
        assert_eq!(
            err_500.status,
            500,
            "SQLite open failure must return 500, not 400: {}",
            String::from_utf8_lossy(&err_500.body)
        );

        // Deduplicated linear O(L * N) Thompson NFA check.
        let (nfa_dup, _) = Compiler::compile("(a|a|a|a)*b", true).unwrap();
        let hit_line = format!("{}b", "a".repeat(200));
        let miss_line = format!("{}c", "a".repeat(200));
        assert_eq!(nfa_dup.find(&hit_line), Some(0));
        assert_eq!(nfa_dup.find(&miss_line), None);

        let (nfa_left, _) = Compiler::compile("a.*z|bc", true).unwrap();
        assert_eq!(nfa_left.find("abcz"), Some(0));
        assert_eq!(nfa_left.find("xbc"), Some(1));
    }
}
