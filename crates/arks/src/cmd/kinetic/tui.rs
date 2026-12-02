#![forbid(unsafe_code)]
//! Clean-room pure-Rust interactive terminal TUI for `arks split -i`, `fold -i`, and `undo -i`.
//!
//! Pure `std` ANSI/VT100 renderer and line-buffered key reader (zero external dependencies,
//! zero `unsafe`, cross-platform on Linux/macOS/Windows) with a fail-closed non-TTY guard
//! and deterministic `ARKS_TUI_SCRIPT` driver.

use crate::error::{CliError, CliResult};
use std::collections::VecDeque;
use std::io::{self, BufRead, IsTerminal, Write};

const FRAME_W: usize = 78;
const MAX_SCRIPT_BYTES: usize = 16 * 1024;
const MAX_SCRIPT_KEYS: usize = 1024;
const MAX_TTY_LINE_BYTES: usize = 4096;
const UNRECOGNIZED_KEY_NOTICE: &str =
    "Unrecognized key input; use the keys in the legend below (or press q to cancel).";
const RST: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const DIM: &str = "\x1b[2m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const YELLOW: &str = "\x1b[33m";
const CYAN: &str = "\x1b[36m";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TuiFlow {
    Split,
    Fold,
    Undo,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitStatus {
    Added,
    Modified,
    Deleted,
}

impl SplitStatus {
    pub fn code(self) -> &'static str {
        match self {
            Self::Added => "A",
            Self::Modified => "M",
            Self::Deleted => "D",
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SplitCandidate {
    pub path: String,
    pub status: SplitStatus,
    pub lines_added: usize,
    pub lines_deleted: usize,
    pub diff_preview: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FoldCandidate {
    pub oid: String,
    pub oid_short: String,
    pub change_uid: String,
    pub summary: String,
    pub file_count: usize,
    pub parent_oid: Option<String>,
    pub parent_is_mutable: bool,
    pub is_working_copy: bool,
    pub bookmarks: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UndoCandidate {
    pub step: usize,
    pub op_id_short: String,
    pub timestamp: String,
    pub command: String,
    pub summary: String,
    pub refs_changed: Vec<String>,
    pub heads_added: Vec<String>,
    pub heads_removed: Vec<String>,
    pub smartlog_lines: Vec<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum TuiKey {
    Down,
    Up,
    Toggle,
    SelectAll,
    SelectNone,
    Preview,
    MarkFrom,
    MarkInto,
    Confirm,
    Cancel,
    Goto(usize),
    Unrecognized,
}

#[derive(Debug, Clone, Copy)]
struct TuiTheme {
    ansi: bool,
    live_tty: bool,
}

impl TuiTheme {
    fn new(scripted: bool) -> Self {
        Self {
            ansi: !scripted && std::env::var_os("NO_COLOR").is_none(),
            live_tty: !scripted,
        }
    }

    fn c(&self, code: &'static str) -> &'static str {
        if self.ansi { code } else { "" }
    }

    fn rule(&self, left: char, right: char) -> String {
        let n = FRAME_W.saturating_sub(2);
        if self.ansi {
            format!("{left}{}{right}", "─".repeat(n))
        } else {
            format!("+{}+", "-".repeat(n))
        }
    }

    fn mid(&self) -> String {
        self.rule('├', '┤')
    }

    fn cur(&self, active: bool) -> &'static str {
        match (active, self.ansi) {
            (true, true) => "▸",
            (true, false) => ">",
            (false, _) => " ",
        }
    }

    fn begin(&self, out: &mut impl Write, title: &str, sub: &str) -> io::Result<()> {
        if self.live_tty && self.ansi {
            write!(out, "\x1b[2J\x1b[H")?;
        }
        let (b, cy, r) = (self.c(BOLD), self.c(CYAN), self.c(RST));
        writeln!(out, "{}\n{b}{cy} {title}{r}  |  {sub}", self.rule('┌', '┐'))
    }

    fn finish(&self, out: &mut impl Write, notice: Option<&str>, legend: &str) -> io::Result<()> {
        let (y, d, r) = (self.c(YELLOW), self.c(DIM), self.c(RST));
        if let Some(msg) = notice {
            writeln!(out, "{}\n{y}Notice:{r} {msg}", self.mid())?;
        }
        writeln!(
            out,
            "{}\n{d}{legend}{r}\n{}",
            self.mid(),
            self.rule('└', '┘')
        )?;
        out.flush()
    }

    fn windowed<T>(
        &self,
        out: &mut impl Write,
        items: &[T],
        cursor: usize,
        max_rows: usize,
        unit: &str,
        mut draw: impl FnMut(&mut dyn Write, usize, &T, bool) -> io::Result<()>,
    ) -> io::Result<()> {
        let (start, end) = if items.len() <= max_rows {
            (0, items.len())
        } else {
            let s = cursor
                .saturating_sub(max_rows / 2)
                .min(items.len() - max_rows);
            (s, (s + max_rows).min(items.len()))
        };
        if start > 0 {
            writeln!(out, "  ... ({start} earlier {unit})")?;
        }
        for (idx, item) in items.iter().enumerate().take(end).skip(start) {
            draw(out, idx, item, idx == cursor)?;
        }
        if end < items.len() {
            writeln!(out, "  ... ({} more {unit})", items.len() - end)?;
        }
        Ok(())
    }
}

struct TuiSession {
    theme: TuiTheme,
    queued: VecDeque<TuiKey>,
}

impl TuiSession {
    fn open(flow: TuiFlow, render_to_stderr: bool) -> CliResult<Self> {
        if let Ok(raw) = std::env::var("ARKS_TUI_SCRIPT") {
            if !raw.trim().is_empty() {
                return Self::from_script(&raw);
            }
        }
        let out_is_tty = if render_to_stderr {
            io::stderr().is_terminal()
        } else {
            io::stdout().is_terminal()
        };
        if io::stdin().is_terminal() && out_is_tty {
            return Ok(Self {
                theme: TuiTheme::new(false),
                queued: VecDeque::new(),
            });
        }
        Err(non_tty_error(flow, render_to_stderr))
    }

    fn from_script(raw: &str) -> CliResult<Self> {
        Ok(Self {
            theme: TuiTheme::new(true),
            queued: parse_script_tokens(raw)?,
        })
    }

    fn next_key(
        &mut self,
        reader: &mut impl BufRead,
        out: &mut impl Write,
    ) -> CliResult<Option<TuiKey>> {
        if let Some(k) = self.queued.pop_front() {
            return Ok(Some(k));
        }
        if !self.theme.live_tty {
            return Ok(None);
        }
        write!(out, "{}key> {}", self.theme.c(DIM), self.theme.c(RST))?;
        out.flush()?;
        let Some(raw_bytes) = read_bounded_tty_line(reader, MAX_TTY_LINE_BYTES)? else {
            return Ok(Some(TuiKey::Cancel));
        };
        let line = String::from_utf8_lossy(&raw_bytes);
        let decoded = decode_tty_line(&line);
        if decoded.is_empty() {
            return Ok(Some(TuiKey::Unrecognized));
        }
        self.queued.extend(decoded);
        Ok(self.queued.pop_front())
    }

    fn run_split(
        &mut self,
        items: &[SplitCandidate],
        reader: &mut impl BufRead,
        out: &mut impl Write,
    ) -> CliResult<Option<Vec<String>>> {
        if items.is_empty() {
            return Err(CliError::Msg(
                "target revision has no file changes to split".into(),
            ));
        }
        if items.len() < 2 {
            return Err(CliError::Msg(
                "interactive `arks split -i` requires at least 2 changed files to split".into(),
            ));
        }
        let (mut cursor, mut selected, mut show_preview) = (0usize, vec![false; items.len()], true);
        let mut notice: Option<String> = None;
        loop {
            render_split(
                &self.theme,
                out,
                items,
                cursor,
                &selected,
                show_preview,
                notice.as_deref(),
            )?;
            let Some(key) = self.next_key(reader, out)? else {
                return Ok(None);
            };
            notice = None;
            if move_cursor(&mut cursor, key, items.len()) {
                continue;
            }
            match key {
                TuiKey::Toggle => {
                    if let Some(slot) = selected.get_mut(cursor) {
                        *slot = !*slot;
                    }
                }
                TuiKey::SelectAll => {
                    let target = !selected.iter().all(|&b| b);
                    selected.fill(target);
                }
                TuiKey::SelectNone => selected.fill(false),
                TuiKey::Preview => show_preview = !show_preview,
                TuiKey::Confirm => {
                    let count = selected.iter().filter(|&&b| b).count();
                    if count == 0 {
                        notice = Some(
                            "Select at least 1 path for the first commit (space/x to toggle, q to cancel)."
                                .into(),
                        );
                    } else if count == items.len() {
                        notice = Some(
                            "Leave at least 1 path unselected for the second commit (space/x or n, q to cancel)."
                                .into(),
                        );
                    } else {
                        let chosen = items
                            .iter()
                            .zip(&selected)
                            .filter(|&(_, &k)| k)
                            .map(|(it, _)| it.path.clone())
                            .collect();
                        return Ok(Some(chosen));
                    }
                }
                TuiKey::Cancel => return Ok(None),
                TuiKey::Unrecognized => {
                    notice = Some(UNRECOGNIZED_KEY_NOTICE.into());
                }
                _ => {}
            }
        }
    }

    fn run_fold(
        &mut self,
        commits: &[FoldCandidate],
        reader: &mut impl BufRead,
        out: &mut impl Write,
    ) -> CliResult<Option<(String, String)>> {
        if commits.len() < 2 {
            return Err(CliError::Msg(
                "need at least 2 mutable commits to fold interactively".into(),
            ));
        }
        let (mut cursor, mut from_idx, mut into_idx) = (0usize, None, None);
        let mut notice: Option<String> = None;
        loop {
            render_fold(
                &self.theme,
                out,
                commits,
                cursor,
                from_idx,
                into_idx,
                notice.as_deref(),
            )?;
            let Some(key) = self.next_key(reader, out)? else {
                return Ok(None);
            };
            notice = None;
            if move_cursor(&mut cursor, key, commits.len()) {
                continue;
            }
            match key {
                TuiKey::MarkFrom => {
                    from_idx = Some(cursor);
                    if into_idx == Some(cursor) {
                        into_idx = None;
                    }
                }
                TuiKey::MarkInto => {
                    into_idx = Some(cursor);
                    if from_idx == Some(cursor) {
                        from_idx = None;
                    }
                }
                TuiKey::Toggle => {
                    if from_idx.is_none() {
                        from_idx = Some(cursor);
                    } else if from_idx == Some(cursor) {
                        from_idx = None;
                    } else if into_idx == Some(cursor) {
                        into_idx = None;
                    } else {
                        into_idx = Some(cursor);
                    }
                }
                TuiKey::SelectNone => (from_idx, into_idx) = (None, None),
                TuiKey::Confirm => {
                    match resolve_fold_selection(commits, cursor, from_idx, into_idx) {
                        Ok(pair) => return Ok(Some(pair)),
                        Err(msg) => notice = Some(msg),
                    }
                }
                TuiKey::Cancel => return Ok(None),
                TuiKey::Unrecognized => {
                    notice = Some(UNRECOGNIZED_KEY_NOTICE.into());
                }
                _ => {}
            }
        }
    }

    fn run_undo(
        &mut self,
        ops: &[UndoCandidate],
        reader: &mut impl BufRead,
        out: &mut impl Write,
    ) -> CliResult<Option<usize>> {
        if ops.is_empty() {
            return Err(CliError::Msg(
                "no earlier operations available to undo".into(),
            ));
        }
        let (mut cursor, mut expanded) = (0usize, false);
        let mut notice: Option<String> = None;
        loop {
            render_undo(&self.theme, out, ops, cursor, expanded, notice.as_deref())?;
            let Some(key) = self.next_key(reader, out)? else {
                return Ok(None);
            };
            notice = None;
            if move_cursor(&mut cursor, key, ops.len()) {
                continue;
            }
            match key {
                TuiKey::Preview => expanded = !expanded,
                TuiKey::Confirm => return Ok(ops.get(cursor).map(|c| c.step)),
                TuiKey::Cancel => return Ok(None),
                TuiKey::Unrecognized => {
                    notice = Some(UNRECOGNIZED_KEY_NOTICE.into());
                }
                _ => {}
            }
        }
    }
}

/// Fail-closed non-TTY preflight guard (call before any repo mutation or auto-snapshot).
pub fn ensure_interactive_available(flow: TuiFlow, render_to_stderr: bool) -> CliResult<()> {
    TuiSession::open(flow, render_to_stderr).map(|_| ())
}

/// Interactive path picker for `arks split -i`.
pub fn run_split_tui(
    items: &[SplitCandidate],
    render_to_stderr: bool,
) -> CliResult<Option<Vec<String>>> {
    let mut session = TuiSession::open(TuiFlow::Split, render_to_stderr)?;
    if items.is_empty() {
        return Err(CliError::Msg(
            "target revision has no file changes to split".into(),
        ));
    }
    if items.len() < 2 {
        return Err(CliError::Msg(
            "interactive `arks split -i` requires at least 2 changed files to split".into(),
        ));
    }
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    if render_to_stderr {
        session.run_split(items, &mut reader, &mut io::stderr())
    } else {
        session.run_split(items, &mut reader, &mut io::stdout())
    }
}

/// Interactive source/destination picker for `arks fold -i`.
pub fn run_fold_tui(
    commits: &[FoldCandidate],
    render_to_stderr: bool,
) -> CliResult<Option<(String, String)>> {
    let mut session = TuiSession::open(TuiFlow::Fold, render_to_stderr)?;
    if commits.len() < 2 {
        return Err(CliError::Msg(
            "need at least 2 mutable commits to fold interactively".into(),
        ));
    }
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    if render_to_stderr {
        session.run_fold(commits, &mut reader, &mut io::stderr())
    } else {
        session.run_fold(commits, &mut reader, &mut io::stdout())
    }
}

/// Interactive Visual Smartlog + Operation Log rollback TUI for `arks undo -i`.
pub fn run_undo_tui(ops: &[UndoCandidate], render_to_stderr: bool) -> CliResult<Option<usize>> {
    let mut session = TuiSession::open(TuiFlow::Undo, render_to_stderr)?;
    if ops.is_empty() {
        return Err(CliError::Msg(
            "no earlier operations available to undo".into(),
        ));
    }
    let stdin = io::stdin();
    let mut reader = stdin.lock();
    if render_to_stderr {
        session.run_undo(ops, &mut reader, &mut io::stderr())
    } else {
        session.run_undo(ops, &mut reader, &mut io::stdout())
    }
}

fn non_tty_error(flow: TuiFlow, render_to_stderr: bool) -> CliError {
    let (cmd, hint) = match flow {
        TuiFlow::Split => (
            "arks split -i",
            "use non-interactive `--paths <p1,p2>` (or positional `<path>...`) or set `ARKS_TUI_SCRIPT`",
        ),
        TuiFlow::Fold => (
            "arks fold -i",
            "use non-interactive `--from <rev> --into <rev>` or set `ARKS_TUI_SCRIPT`",
        ),
        TuiFlow::Undo => (
            "arks undo -i",
            "use non-interactive `arks undo <N>` / `arks undo --preview` or set `ARKS_TUI_SCRIPT`",
        ),
    };
    let stream = if render_to_stderr { "stderr" } else { "stdout" };
    CliError::Usage(format!(
        "interactive `{cmd}` requires a TTY (stdin and {stream} must be attached to a terminal); {hint}"
    ))
}

/// Format Unix millisecond timestamp as compact UTC `YYYY-MM-DD HH:MM:SSZ`.
pub fn format_timestamp_utc(timestamp_ms: u64) -> String {
    let secs = timestamp_ms / 1000;
    let z = (secs / 86_400) as i64 + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = (if mp < 10 { mp + 3 } else { mp - 9 }) as u32;
    let year = (yoe as i64) + era * 400 + i64::from(month <= 2);
    let sod = secs % 86_400;
    let (h, m, s) = (sod / 3600, (sod % 3600) / 60, sod % 60);
    format!("{year:04}-{month:02}-{day:02} {h:02}:{m:02}:{s:02}Z")
}

fn read_bounded_tty_line(
    reader: &mut impl BufRead,
    max_bytes: usize,
) -> io::Result<Option<Vec<u8>>> {
    let mut buf = Vec::new();
    let mut saw_any = false;
    loop {
        let avail = reader.fill_buf()?;
        if avail.is_empty() {
            return Ok(if saw_any { Some(buf) } else { None });
        }
        saw_any = true;
        if let Some(nl_pos) = avail.iter().position(|&b| b == b'\n') {
            let take = nl_pos + 1;
            let copy_len = take.min(max_bytes.saturating_sub(buf.len()));
            buf.extend_from_slice(&avail[..copy_len]);
            reader.consume(take);
            return Ok(Some(buf));
        }
        let avail_len = avail.len();
        let copy_len = avail_len.min(max_bytes.saturating_sub(buf.len()));
        buf.extend_from_slice(&avail[..copy_len]);
        reader.consume(avail_len);
        if buf.len() >= max_bytes {
            return Ok(Some(buf));
        }
    }
}

fn parse_script_tokens(raw: &str) -> CliResult<VecDeque<TuiKey>> {
    if raw.len() > MAX_SCRIPT_BYTES {
        return Err(CliError::Usage(format!(
            "`ARKS_TUI_SCRIPT` exceeds maximum size of {MAX_SCRIPT_BYTES} bytes (got {} bytes)",
            raw.len()
        )));
    }
    let mut keys = VecDeque::new();
    for tok in raw
        .split([',', '\n', '\r'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        if keys.len() >= MAX_SCRIPT_KEYS {
            return Err(CliError::Usage(format!(
                "`ARKS_TUI_SCRIPT` exceeds maximum limit of {MAX_SCRIPT_KEYS} key tokens"
            )));
        }
        keys.push_back(parse_single_token(tok)?);
    }
    if keys.is_empty() {
        return Err(CliError::Usage(
            "`ARKS_TUI_SCRIPT` must contain at least one key token (or attach a TTY)".into(),
        ));
    }
    Ok(keys)
}

fn parse_single_token(tok: &str) -> CliResult<TuiKey> {
    let lower = tok.to_ascii_lowercase();
    if let Some(rest) = lower.strip_prefix("goto:") {
        let idx = rest.trim().parse::<usize>().map_err(|_| {
            CliError::Usage(format!(
                "invalid `ARKS_TUI_SCRIPT` token `{tok}`: expected `goto:<non-negative-index>`"
            ))
        })?;
        return Ok(TuiKey::Goto(idx));
    }
    match lower.as_str() {
        "j" | "down" => Ok(TuiKey::Down),
        "k" | "up" => Ok(TuiKey::Up),
        "space" | "x" | "toggle" => Ok(TuiKey::Toggle),
        "a" | "all" => Ok(TuiKey::SelectAll),
        "n" | "none" => Ok(TuiKey::SelectNone),
        "p" | "preview" => Ok(TuiKey::Preview),
        "f" | "from" => Ok(TuiKey::MarkFrom),
        "t" | "to" | "into" => Ok(TuiKey::MarkInto),
        "enter" | "y" | "yes" | "confirm" => Ok(TuiKey::Confirm),
        "q" | "esc" | "cancel" => Ok(TuiKey::Cancel),
        _ => Err(CliError::Usage(format!(
            "invalid `ARKS_TUI_SCRIPT` key token `{tok}` (supported: j/down, k/up, space/x/toggle, a/all, n/none, p/preview, f/from, t/into, enter/y/confirm, q/esc/cancel, goto:<N>)"
        ))),
    }
}

/// Decode a line-buffered real TTY input line, including VT100 arrow escape sequences.
fn decode_tty_line(raw: &str) -> Vec<TuiKey> {
    let stripped = raw.trim_end_matches(['\r', '\n']);
    if stripped.is_empty() {
        return vec![TuiKey::Confirm];
    }
    if stripped == " " {
        return vec![TuiKey::Toggle];
    }
    let (mut out, bytes, mut i, mut chunk) = (Vec::new(), stripped.as_bytes(), 0, String::new());
    let flush = |buf: &mut String, dst: &mut Vec<TuiKey>| {
        for tok in buf
            .split([',', ' ', '\t'])
            .map(str::trim)
            .filter(|s| !s.is_empty())
        {
            if let Ok(key) = parse_single_token(tok) {
                dst.push(key);
            }
        }
        buf.clear();
    };
    while i < bytes.len() {
        if bytes[i] == 0x1b {
            flush(&mut chunk, &mut out);
            if i + 2 < bytes.len()
                && matches!(bytes[i + 1], b'[' | b'O')
                && bytes[i + 2].is_ascii()
                && stripped.is_char_boundary(i + 3)
            {
                match bytes[i + 2] {
                    b'A' => out.push(TuiKey::Up),
                    b'B' => out.push(TuiKey::Down),
                    b'C' => out.push(TuiKey::Toggle),
                    b'D' => out.push(TuiKey::Preview),
                    _ => {}
                }
                i += 3;
            } else if i + 1 < bytes.len() && matches!(bytes[i + 1], b'[' | b'O') {
                // Non-ASCII or truncated CSI/SS3 escape sequence: advance safely on UTF-8 char boundaries.
                i += 2;
                if let Some(ch) = stripped.get(i..).and_then(|s| s.chars().next()) {
                    i += ch.len_utf8();
                }
            } else {
                out.push(TuiKey::Cancel);
                i += 1;
            }
        } else if let Some(ch) = stripped.get(i..).and_then(|s| s.chars().next()) {
            chunk.push(ch);
            i += ch.len_utf8();
        } else {
            break;
        }
    }
    flush(&mut chunk, &mut out);
    out
}

fn move_cursor(cursor: &mut usize, key: TuiKey, len: usize) -> bool {
    match key {
        TuiKey::Down => *cursor = (*cursor + 1).min(len.saturating_sub(1)),
        TuiKey::Up => *cursor = cursor.saturating_sub(1),
        TuiKey::Goto(idx) => *cursor = idx.min(len.saturating_sub(1)),
        _ => return false,
    }
    true
}

fn trunc(s: &str, max: usize) -> String {
    if s.chars().count() <= max {
        s.to_string()
    } else if max <= 3 {
        s.chars().take(max).collect()
    } else {
        format!("{}...", s.chars().take(max - 3).collect::<String>())
    }
}

fn render_split(
    theme: &TuiTheme,
    out: &mut impl Write,
    items: &[SplitCandidate],
    cursor: usize,
    selected: &[bool],
    show_preview: bool,
    notice: Option<&str>,
) -> io::Result<()> {
    let chosen = selected.iter().filter(|&&b| b).count();
    let total = items.len();
    theme.begin(
        out,
        "arks split -i",
        &format!("Select paths for first commit ({chosen}/{total} selected)"),
    )?;
    writeln!(out, "{}", theme.mid())?;
    let (rst, grn, red, b) = (theme.c(RST), theme.c(GREEN), theme.c(RED), theme.c(BOLD));
    theme.windowed(out, items, cursor, 12, "file(s)", |w, idx, item, is_cur| {
        let mark = if selected.get(idx).copied().unwrap_or(false) {
            "[x]"
        } else {
            "[ ]"
        };
        let st = theme.c(match item.status {
            SplitStatus::Added => GREEN,
            SplitStatus::Modified => YELLOW,
            SplitStatus::Deleted => RED,
        });
        let bold = if is_cur { b } else { "" };
        let (path, code) = (trunc(&item.path, 40), item.status.code());
        let (add, del, cur) = (item.lines_added, item.lines_deleted, theme.cur(is_cur));
        writeln!(
            w,
            "{cur} {bold}{mark} {st}{code}{rst} {path:<40} {grn}+{add} {red}-{del}{rst}"
        )
    })?;
    if show_preview {
        if let Some(cur) = items.get(cursor) {
            let (code, add, del) = (cur.status.code(), cur.lines_added, cur.lines_deleted);
            writeln!(
                out,
                "{}\n{b}Preview:{rst} {} ({code}, +{add}, -{del})",
                theme.mid(),
                cur.path
            )?;
            if cur.diff_preview.is_empty() {
                writeln!(out, "  (no text diff preview)")?;
            }
            for line in cur.diff_preview.iter().take(10) {
                let col = match line.as_bytes().first() {
                    Some(b'+') => grn,
                    Some(b'-') => red,
                    _ => theme.c(DIM),
                };
                writeln!(out, "  {col}{}{rst}", trunc(line, FRAME_W - 4))?;
            }
        }
    }
    theme.finish(out, notice, "[j/k] move  [space/x] toggle  [a] all  [n] none  [p] preview  [enter/y] confirm  [q/esc] cancel")
}

fn resolve_fold_selection(
    commits: &[FoldCandidate],
    cursor: usize,
    from_idx: Option<usize>,
    into_idx: Option<usize>,
) -> Result<(String, String), String> {
    let pair_at = |a: usize, b: usize| match (commits.get(a), commits.get(b)) {
        (Some(fc), Some(tc)) => Ok((fc.oid.clone(), tc.oid.clone())),
        _ => Err("Selected commit index out of range.".into()),
    };
    let parent_of = |idx: usize| -> Option<(String, String)> {
        let fc = commits.get(idx)?;
        fc.parent_is_mutable
            .then(|| fc.parent_oid.as_ref().map(|p| (fc.oid.clone(), p.clone())))
            .flatten()
    };
    match (from_idx, into_idx) {
        (Some(f), Some(t)) if f == t => {
            Err("Source (from) and destination (into) must be different commits.".into())
        }
        (Some(f), Some(t)) => pair_at(f, t),
        (Some(f), None) if cursor != f => pair_at(f, cursor),
        (Some(f), None) => parent_of(f).ok_or_else(|| {
            "Selected commit has no mutable parent; move to destination and press t or enter."
                .into()
        }),
        (None, Some(t)) if cursor == t => {
            Err("Move cursor to a different source commit (or press f) before confirming.".into())
        }
        (None, Some(t)) => pair_at(cursor, t),
        (None, None) => parent_of(cursor).ok_or_else(|| {
            "Highlighted commit has no mutable parent; press f/space for source, then t for destination."
                .into()
        }),
    }
}

fn render_fold(
    theme: &TuiTheme,
    out: &mut impl Write,
    commits: &[FoldCandidate],
    cursor: usize,
    from_idx: Option<usize>,
    into_idx: Option<usize>,
    notice: Option<&str>,
) -> io::Result<()> {
    let sub = format!("Fold mutable commits ({} commit(s))", commits.len());
    theme.begin(out, "arks fold -i", &sub)?;
    let plan = match resolve_fold_selection(commits, cursor, from_idx, into_idx) {
        Ok((f, t)) => format!("fold {} -> {}", &f[..8.min(f.len())], &t[..8.min(t.len())]),
        Err(_) => "select source [FROM] and destination [INTO]".to_string(),
    };
    writeln!(out, "  Plan: {plan}\n{}", theme.mid())?;
    let (rst, b) = (theme.c(RST), theme.c(BOLD));
    theme.windowed(
        out,
        commits,
        cursor,
        12,
        "commit(s)",
        |w, idx, c, is_cur| {
            let tag = if from_idx == Some(idx) {
                format!("{}[FROM]{rst}", theme.c(YELLOW))
            } else if into_idx == Some(idx) {
                format!("{}[INTO]{rst}", theme.c(GREEN))
            } else {
                "[    ]".to_string()
            };
            let glyph = if c.is_working_copy { "@" } else { "o" };
            let bm = if c.bookmarks.is_empty() {
                String::new()
            } else {
                format!(" [{}]", c.bookmarks.join(","))
            };
            let (bold, cur, sum) = (
                if is_cur { b } else { "" },
                theme.cur(is_cur),
                trunc(&c.summary, 28),
            );
            writeln!(
                w,
                "{cur} {tag} {bold}{glyph} {} {} ({} file(s)){bm} {sum}{rst}",
                c.change_uid, c.oid_short, c.file_count
            )
        },
    )?;
    theme.finish(out, notice, "[j/k] move  [f] from  [t] into  [space/x] toggle  [n] clear  [enter/y] confirm  [q/esc] cancel")
}

fn write_capped(
    out: &mut impl Write,
    lines: &[String],
    limit: usize,
    prefix: &str,
    suffix: &str,
    unit: &str,
) -> io::Result<()> {
    for line in lines.iter().take(limit) {
        writeln!(out, "    {prefix}{}{suffix}", trunc(line, FRAME_W - 6))?;
    }
    if lines.len() > limit {
        writeln!(
            out,
            "    ... (+{} more {unit}; press p to expand)",
            lines.len() - limit
        )?;
    }
    Ok(())
}

fn render_undo(
    theme: &TuiTheme,
    out: &mut impl Write,
    ops: &[UndoCandidate],
    cursor: usize,
    expanded: bool,
    notice: Option<&str>,
) -> io::Result<()> {
    let sub = format!("Visual Smartlog & Operation Log ({} step(s))", ops.len());
    theme.begin(out, "arks undo -i", &sub)?;
    writeln!(out, "{}", theme.mid())?;
    let (rst, b) = (theme.c(RST), theme.c(BOLD));
    theme.windowed(out, ops, cursor, 8, "op(s)", |w, _, op, is_cur| {
        let (bold, cur) = (if is_cur { b } else { "" }, theme.cur(is_cur));
        let (cmd, sum) = (trunc(&op.command, 14), trunc(&op.summary, 24));
        writeln!(
            w,
            "{cur} {bold}-{:<2} {} {}  {cmd:<14} {sum}{rst}",
            op.step, op.op_id_short, op.timestamp
        )
    })?;
    if let Some(cur) = ops.get(cursor) {
        let mode = if expanded { "expanded" } else { "compact" };
        let sum = trunc(&cur.summary, 32);
        let (rc, ha, hr) = (
            cur.refs_changed.len(),
            cur.heads_added.len(),
            cur.heads_removed.len(),
        );
        writeln!(
            out,
            "{}\n{b}Preview:{rst} undo {} step(s) -> op {} ({sum})  [preview: {mode}]\n  Affected: {rc} ref(s) changed, {ha} head(s) added, {hr} head(s) removed",
            theme.mid(),
            cur.step,
            cur.op_id_short
        )?;
        let ref_lim = if expanded { usize::MAX } else { 3 };
        write_capped(
            out,
            &cur.refs_changed,
            ref_lim,
            theme.c(YELLOW),
            rst,
            "ref(s)",
        )?;
        if expanded {
            for h in &cur.heads_added {
                writeln!(out, "    {}+ head {h}{rst}", theme.c(GREEN))?;
            }
            for h in &cur.heads_removed {
                writeln!(out, "    {}- head {h}{rst}", theme.c(RED))?;
            }
        }
        writeln!(out, "  {b}Smartlog at target op:{rst}")?;
        if cur.smartlog_lines.is_empty() {
            writeln!(out, "    (empty smartlog)")?;
        } else {
            let sl_lim = if expanded { 24 } else { 6 };
            write_capped(out, &cur.smartlog_lines, sl_lim, "", "", "smartlog line(s)")?;
        }
    }
    theme.finish(
        out,
        notice,
        "[j/k] step history  [p] toggle preview  [enter/y] restore  [q/esc] cancel",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::Cursor;

    fn mk_split(p: &str, st: SplitStatus) -> SplitCandidate {
        SplitCandidate {
            path: p.into(),
            status: st,
            lines_added: 1,
            lines_deleted: 0,
            diff_preview: vec!["+x".into()],
        }
    }

    #[test]
    fn keys_vt100_utc_and_split_validation() {
        let ks = parse_script_tokens("j,down,k,up,space,x,toggle,a,all,n,none,p,preview,f,from,t,into,enter,y,confirm,q,esc,cancel,goto:3").unwrap();
        assert_eq!((ks.len(), ks[23]), (24, TuiKey::Goto(3)));
        assert!(parse_script_tokens("bogus").is_err() && parse_script_tokens("goto:x").is_err());
        assert_eq!(decode_tty_line("\n"), vec![TuiKey::Confirm]);
        assert_eq!(decode_tty_line(" \n"), vec![TuiKey::Toggle]);
        assert_eq!(
            decode_tty_line("\x1b[B\x1b[A\x1b[C\x1b[D\n"),
            vec![TuiKey::Down, TuiKey::Up, TuiKey::Toggle, TuiKey::Preview]
        );
        assert_eq!(decode_tty_line("\x1b\n"), vec![TuiKey::Cancel]);
        assert_eq!(format_timestamp_utc(0), "1970-01-01 00:00:00Z");
        assert_eq!(
            format_timestamp_utc(1_796_083_200_000),
            "2026-12-01 00:00:00Z"
        );

        let splits = vec![
            mk_split("a.txt", SplitStatus::Added),
            mk_split("b.txt", SplitStatus::Modified),
        ];
        let mut buf = Vec::new();
        let mut empty_in = Cursor::new(Vec::<u8>::new());
        let chosen = TuiSession::from_script("enter,a,enter,n,j,space,enter")
            .unwrap()
            .run_split(&splits, &mut empty_in, &mut buf)
            .unwrap();
        assert_eq!(chosen, Some(vec!["b.txt".into()]));
        let s = String::from_utf8(buf).unwrap();
        assert!(
            !s.contains('\x1b')
                && s.contains("Select at least 1 path")
                && s.contains("Leave at least 1 path unselected")
        );
    }

    #[test]
    fn decode_tty_line_escape_followed_by_multibyte_utf8_never_panics() {
        assert!(decode_tty_line("\x1b[é\n").is_empty());
        assert!(decode_tty_line("\x1bOé\n").is_empty());
        assert_eq!(decode_tty_line("\x1b[éj\n"), vec![TuiKey::Down]);
        assert!(decode_tty_line("\x1b[").is_empty());
        assert!(decode_tty_line("\x1b[€\n").is_empty());
    }

    #[test]
    fn parse_script_tokens_rejects_empty_and_enforces_caps() {
        assert!(matches!(
            parse_script_tokens(",,,"),
            Err(CliError::Usage(_))
        ));
        assert!(matches!(
            parse_script_tokens(" , \n , \r\n "),
            Err(CliError::Usage(_))
        ));
        let oversized_bytes = "j,".repeat((MAX_SCRIPT_BYTES / 2) + 8);
        assert!(matches!(
            parse_script_tokens(&oversized_bytes),
            Err(CliError::Usage(_))
        ));
        let too_many_keys = vec!["j"; MAX_SCRIPT_KEYS + 1].join(",");
        assert!(matches!(
            parse_script_tokens(&too_many_keys),
            Err(CliError::Usage(_))
        ));
        let exact_max_keys = vec!["j"; MAX_SCRIPT_KEYS].join(",");
        assert_eq!(
            parse_script_tokens(&exact_max_keys).unwrap().len(),
            MAX_SCRIPT_KEYS
        );
    }

    #[test]
    fn run_split_rejects_fewer_than_two_files_upfront() {
        let one = vec![mk_split("only.txt", SplitStatus::Added)];
        let mut buf = Vec::new();
        let mut empty_in = Cursor::new(Vec::<u8>::new());
        let err = TuiSession::from_script("space,enter")
            .unwrap()
            .run_split(&one, &mut empty_in, &mut buf)
            .unwrap_err();
        assert!(err.to_string().contains("at least 2 changed files"));
    }

    #[test]
    fn live_tty_handles_non_utf8_unrecognized_and_bounded_reads_without_aborting() {
        let splits = vec![
            mk_split("a.txt", SplitStatus::Added),
            mk_split("b.txt", SplitStatus::Modified),
        ];
        // Feed non-UTF-8 bytes, unrecognized word, escape+multibyte, then valid space + enter.
        let mut raw_input = Vec::new();
        raw_input.extend_from_slice(b"\xff\xfe\n");
        raw_input.extend_from_slice(b"boguskey\n");
        raw_input.extend_from_slice("\x1b[é\n".as_bytes());
        raw_input.extend_from_slice(b"space\n");
        raw_input.extend_from_slice(b"\n");

        let mut reader = Cursor::new(raw_input);
        let mut out = Vec::new();
        let mut session = TuiSession {
            theme: TuiTheme {
                ansi: false,
                live_tty: true,
            },
            queued: VecDeque::new(),
        };
        let chosen = session
            .run_split(&splits, &mut reader, &mut out)
            .expect("live tty must not error on non-UTF-8 or unrecognized keys");
        assert_eq!(chosen, Some(vec!["a.txt".into()]));
        let rendered = String::from_utf8(out).unwrap();
        assert!(rendered.contains("Unrecognized key input"));

        // Verify read_bounded_tty_line caps reads at MAX_TTY_LINE_BYTES without unbounded allocation.
        let huge = vec![b'z'; MAX_TTY_LINE_BYTES * 3];
        let mut huge_reader = Cursor::new(huge);
        let chunk = read_bounded_tty_line(&mut huge_reader, MAX_TTY_LINE_BYTES)
            .unwrap()
            .unwrap();
        assert_eq!(chunk.len(), MAX_TTY_LINE_BYTES);
    }
}
