//! Full-screen 3-pane terminal TUI and scripted non-TTY view for `arks gitk`.
//! Implemented by Layer 3 Worker A.

use super::GitkOpts;
use super::model::{CommitDetail, CommitRow, GitkModel, RefKind};
use crate::cmd::gui::term::{self, Key, Keys, RawMode};
use crate::error::CliResult;
use std::io::{BufRead, Read, Write};

const DAG_COLORS: [&str; 6] = [
    "\x1b[32m", // green
    "\x1b[33m", // yellow
    "\x1b[36m", // cyan
    "\x1b[35m", // magenta
    "\x1b[34m", // blue
    "\x1b[31m", // red
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Pane {
    Commits,
    Files,
    Diff,
}

impl Pane {
    fn next(self) -> Self {
        match self {
            Self::Commits => Self::Files,
            Self::Files => Self::Diff,
            Self::Diff => Self::Commits,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::Commits => "Commits",
            Self::Files => "Files",
            Self::Diff => "Diff",
        }
    }
}

struct DetailView {
    lines: Vec<String>,
    diff_start: usize,
    detail: CommitDetail,
}

impl DetailView {
    fn build(detail: CommitDetail) -> Self {
        let mut lines = Vec::new();
        lines.push(format!("Commit: {}", sanitize_terminal_text(&detail.oid)));
        if detail.parents.is_empty() {
            lines.push("Parents: (none)".to_string());
        } else {
            let parents: Vec<String> = detail
                .parents
                .iter()
                .map(|p| sanitize_terminal_text(p))
                .collect();
            lines.push(format!("Parents: {}", parents.join(" ")));
        }
        if !detail.refs.is_empty() {
            let refs_str = detail
                .refs
                .iter()
                .map(|r| sanitize_terminal_text(&r.label))
                .collect::<Vec<_>>()
                .join(", ");
            lines.push(format!("Refs: {refs_str}"));
        }
        lines.push(format!(
            "Author: {} {}",
            sanitize_terminal_text(&detail.author),
            sanitize_terminal_text(&detail.author_date)
        ));
        lines.push(format!(
            "Committer: {} {}",
            sanitize_terminal_text(&detail.committer),
            sanitize_terminal_text(&detail.committer_date)
        ));
        lines.push(String::new());
        for msg_line in detail.message.lines() {
            lines.push(sanitize_terminal_text(msg_line));
        }
        lines.push(String::new());
        let diff_start = lines.len();
        lines.extend(detail.diff_lines.iter().map(|l| sanitize_terminal_text(l)));
        Self {
            lines,
            diff_start,
            detail,
        }
    }
}

struct UiState {
    selected: usize,
    focus: Pane,
    file_sel: usize,
    diff_scroll: usize,
    searching: bool,
    search_buf: String,
    last_query: String,
    status: String,
    cached: Option<(usize, DetailView)>,
}

impl UiState {
    fn new(model: &GitkModel) -> Self {
        let selected = if model.commits.is_empty() {
            0
        } else {
            model.initial_selected.min(model.commits.len() - 1)
        };
        Self {
            selected,
            focus: Pane::Commits,
            file_sel: 0,
            diff_scroll: 0,
            searching: false,
            search_buf: String::new(),
            last_query: String::new(),
            status: String::new(),
            cached: None,
        }
    }

    fn ensure_detail(&mut self, model: &GitkModel) -> Option<&DetailView> {
        if model.commits.is_empty() || self.selected >= model.commits.len() {
            self.cached = None;
            return None;
        }
        let needs_load = self
            .cached
            .as_ref()
            .is_none_or(|(idx, _)| *idx != self.selected);
        if needs_load {
            let view = match model.commit_detail(self.selected) {
                Ok(detail) => DetailView::build(detail),
                Err(e) => DetailView {
                    lines: vec![format!("error: {e}")],
                    diff_start: 1,
                    detail: CommitDetail {
                        oid: model.commits[self.selected].oid.to_hex(),
                        short_oid: model.commits[self.selected].short_oid.clone(),
                        parents: Vec::new(),
                        refs: Vec::new(),
                        author: String::new(),
                        author_date: String::new(),
                        committer: String::new(),
                        committer_date: String::new(),
                        message: String::new(),
                        files: Vec::new(),
                        diff_lines: Vec::new(),
                        file_offsets: Vec::new(),
                    },
                },
            };
            self.cached = Some((self.selected, view));
        }
        self.cached.as_ref().map(|(_, v)| v)
    }

    fn select_commit(&mut self, idx: usize) {
        self.selected = idx;
        self.file_sel = 0;
        self.diff_scroll = 0;
    }

    fn run_search(&mut self, model: &GitkModel, query: &str, backwards: bool) {
        if query.trim().is_empty() {
            return;
        }
        if let Some(idx) = model.search(query, Some(self.selected), backwards) {
            self.select_commit(idx);
            let c = &model.commits[idx];
            self.status = format!("Match: {} {}", c.short_oid, c.subject);
        } else {
            self.status = format!("Pattern not found: {query}");
        }
    }
}

struct ScreenGuard {
    _raw: Option<RawMode>,
}

impl ScreenGuard {
    fn enter() -> CliResult<Self> {
        let raw = term::is_terminal().then(RawMode::enter);
        let mut out = std::io::stdout();
        out.write_all(b"\x1b[?1049h\x1b[?25l")?;
        out.flush()?;
        Ok(Self { _raw: raw })
    }
}

impl Drop for ScreenGuard {
    fn drop(&mut self) {
        let mut out = std::io::stdout();
        let _ = out.write_all(b"\x1b[0m\x1b[?25h\x1b[?1049l");
        let _ = out.flush();
    }
}

fn resolve_terminal_mode(env_val: Option<&str>, is_tty: bool) -> bool {
    match env_val {
        Some("force") => true,
        Some("never") => false,
        _ => is_tty,
    }
}

fn use_screen() -> bool {
    let env_val = std::env::var("ARKS_GITK_TERMINAL").ok();
    resolve_terminal_mode(env_val.as_deref(), term::is_terminal())
}

/// Entrypoint for `arks gitk` terminal / scripted modes.
pub fn run(model: &mut GitkModel, _opts: &GitkOpts) -> CliResult<()> {
    if use_screen() {
        run_tui(model)
    } else {
        let stdin = std::io::stdin();
        let stdout = std::io::stdout();
        let mut reader = stdin.lock();
        let mut writer = stdout.lock();
        run_scripted(model, &mut reader, &mut writer)
    }
}

fn run_tui(model: &GitkModel) -> CliResult<()> {
    let guard = ScreenGuard::enter()?;
    let mut keys = Keys::new(std::io::stdin(), term::is_terminal());
    let mut out = std::io::stdout();
    let res = run_screen(model, &mut keys, &mut out, term::size());
    drop(guard);
    res
}

/// Run the 3-pane fullscreen TUI against arbitrary key input and output streams.
pub fn run_screen<R: Read>(
    model: &GitkModel,
    keys: &mut Keys<R>,
    out: &mut dyn Write,
    size: (usize, usize),
) -> CliResult<()> {
    let w = size.0.max(40);
    let h = size.1.max(12);
    let mut ui = UiState::new(model);
    out.write_all(b"\x1b[2J")?;

    loop {
        render_frame(model, &mut ui, out, (w, h))?;
        let key = keys.next_key();
        if matches!(key, Key::Eof | Key::Ctrl('c')) {
            return Ok(());
        }
        if ui.searching {
            handle_search_key(model, &mut ui, key);
            continue;
        }
        if handle_normal_key(model, &mut ui, key, (w, h)) {
            return Ok(());
        }
    }
}

fn handle_search_key(model: &GitkModel, ui: &mut UiState, key: Key) {
    match key {
        Key::Esc => ui.searching = false,
        Key::Backspace => {
            ui.search_buf.pop();
        }
        Key::Char(c) => ui.search_buf.push(c),
        Key::Enter => {
            ui.searching = false;
            let q = ui.search_buf.trim().to_string();
            if !q.is_empty() {
                ui.last_query = q.clone();
                ui.run_search(model, &q, false);
            }
        }
        _ => {}
    }
}

fn layout_dims((w, h): (usize, usize)) -> (usize, usize, usize, usize) {
    let body_h = h.saturating_sub(3);
    let top_h = ((body_h * 45) / 100).max(3);
    let bottom_h = body_h.saturating_sub(top_h + 1).max(3);
    let left_w = ((w * 65) / 100).clamp(20, w.saturating_sub(13).max(20));
    let right_w = w.saturating_sub(left_w + 1);
    (top_h, bottom_h, left_w, right_w)
}

fn handle_normal_key(model: &GitkModel, ui: &mut UiState, key: Key, size: (usize, usize)) -> bool {
    let (top_h, bottom_h, _, _) = layout_dims(size);
    let top_page = top_h.saturating_sub(1).max(1);
    let bottom_page = bottom_h.saturating_sub(1).max(1);

    let (file_count, detail_len) = match ui.ensure_detail(model) {
        Some(v) => (v.detail.files.len(), v.lines.len()),
        None => (0, 0),
    };

    match key {
        Key::Char('q') => return true,
        Key::Tab => ui.focus = ui.focus.next(),
        Key::Char('/') => {
            ui.searching = true;
            ui.search_buf.clear();
        }
        Key::Char('n') => {
            let q = ui.last_query.clone();
            ui.run_search(model, &q, false);
        }
        Key::Char('N') => {
            let q = ui.last_query.clone();
            ui.run_search(model, &q, true);
        }
        Key::Up | Key::Char('k') => match ui.focus {
            Pane::Commits => {
                if ui.selected > 0 {
                    ui.select_commit(ui.selected - 1);
                }
            }
            Pane::Files => ui.file_sel = ui.file_sel.saturating_sub(1),
            Pane::Diff => ui.diff_scroll = ui.diff_scroll.saturating_sub(1),
        },
        Key::Down | Key::Char('j') => match ui.focus {
            Pane::Commits => {
                if ui.selected + 1 < model.commits.len() {
                    ui.select_commit(ui.selected + 1);
                }
            }
            Pane::Files => {
                if ui.file_sel + 1 < file_count {
                    ui.file_sel += 1;
                }
            }
            Pane::Diff => {
                if ui.diff_scroll + 1 < detail_len {
                    ui.diff_scroll += 1;
                }
            }
        },
        Key::PageUp => match ui.focus {
            Pane::Commits => ui.select_commit(ui.selected.saturating_sub(top_page)),
            Pane::Files => ui.file_sel = ui.file_sel.saturating_sub(bottom_page),
            Pane::Diff => ui.diff_scroll = ui.diff_scroll.saturating_sub(bottom_page),
        },
        Key::PageDown => match ui.focus {
            Pane::Commits => {
                if !model.commits.is_empty() {
                    let next = (ui.selected + top_page).min(model.commits.len() - 1);
                    ui.select_commit(next);
                }
            }
            Pane::Files => {
                if file_count > 0 {
                    ui.file_sel = (ui.file_sel + bottom_page).min(file_count - 1);
                }
            }
            Pane::Diff => {
                if detail_len > 0 {
                    ui.diff_scroll = (ui.diff_scroll + bottom_page).min(detail_len - 1);
                }
            }
        },
        Key::Home => match ui.focus {
            Pane::Commits => ui.select_commit(0),
            Pane::Files => ui.file_sel = 0,
            Pane::Diff => ui.diff_scroll = 0,
        },
        Key::End => match ui.focus {
            Pane::Commits => {
                if !model.commits.is_empty() {
                    ui.select_commit(model.commits.len() - 1);
                }
            }
            Pane::Files => {
                if file_count > 0 {
                    ui.file_sel = file_count - 1;
                }
            }
            Pane::Diff => {
                if detail_len > 0 {
                    ui.diff_scroll = detail_len - 1;
                }
            }
        },
        Key::Enter => handle_enter_key(model, ui),
        _ => {}
    }
    false
}

fn handle_enter_key(model: &GitkModel, ui: &mut UiState) {
    match ui.focus {
        Pane::Files => {
            let file_sel = ui.file_sel;
            let jump = ui.ensure_detail(model).and_then(|view| {
                view.detail
                    .file_offsets
                    .get(file_sel)
                    .map(|(path, offset)| {
                        let target = view.diff_start + *offset;
                        let max_line = view.lines.len().saturating_sub(1);
                        (path.clone(), target.min(max_line))
                    })
            });
            if let Some((path, scroll)) = jump {
                ui.diff_scroll = scroll;
                ui.focus = Pane::Diff;
                ui.status = format!("File: {path}");
            }
        }
        Pane::Commits => {
            if !model.commits.is_empty() {
                let has_files = ui
                    .ensure_detail(model)
                    .is_some_and(|v| !v.detail.files.is_empty());
                ui.focus = if has_files { Pane::Files } else { Pane::Diff };
            }
        }
        Pane::Diff => {}
    }
}

fn repo_label(model: &GitkModel) -> &str {
    model
        .repo
        .work_tree()
        .or_else(|| model.repo.git_dir().parent())
        .and_then(|p| p.file_name())
        .and_then(|n| n.to_str())
        .unwrap_or("repo")
}

fn dag_color(color: usize) -> &'static str {
    DAG_COLORS[color % DAG_COLORS.len()]
}

fn ref_color(kind: RefKind) -> &'static str {
    match kind {
        RefKind::Head => "\x1b[1;36m",
        RefKind::Branch => "\x1b[32m",
        RefKind::Tag => "\x1b[33m",
        RefKind::Remote => "\x1b[35m",
    }
}

/// Strip ANSI/VT escape sequences (CSI, OSC, DCS/SOS/PM/APC, 2-byte ESC, C1 controls)
/// and C0/C1 control characters from untrusted repository/user text so malicious commits,
/// refs, filenames, or diff lines cannot inject terminal control commands.
fn sanitize_terminal_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\x1b' => match chars.peek().copied() {
                // CSI: ESC [ ... final byte 0x40..=0x7E
                Some('[') => {
                    chars.next();
                    for ch in chars.by_ref() {
                        if ('@'..='~').contains(&ch) {
                            break;
                        }
                    }
                }
                // OSC / DCS / SOS / PM / APC: terminated by BEL or ST (ESC \)
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' || ch == '\u{9c}' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                // 2-byte or intermediate ESC sequence: ESC [0x20..=0x2F]* [0x30..=0x7E]
                Some(next) if (' '..='~').contains(&next) => {
                    for ch in chars.by_ref() {
                        if ('0'..='~').contains(&ch) {
                            break;
                        }
                        if !(' '..='/').contains(&ch) {
                            break;
                        }
                    }
                }
                _ => {}
            },
            // 8-bit C1 CSI
            '\u{9b}' => {
                for ch in chars.by_ref() {
                    if ('@'..='~').contains(&ch) {
                        break;
                    }
                }
            }
            // 8-bit C1 string sequences (DCS, SOS, OSC, PM, APC)
            '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}' => {
                while let Some(ch) = chars.next() {
                    if ch == '\x07' || ch == '\u{9c}' {
                        break;
                    }
                    if ch == '\x1b' && chars.peek() == Some(&'\\') {
                        chars.next();
                        break;
                    }
                }
            }
            '\t' => out.push('\t'),
            ch if ch.is_control() => {}
            ch => out.push(ch),
        }
    }
    out
}

/// Fit plain text (no ANSI escapes) to exact column width `w`.
fn fit_plain(s: &str, w: usize) -> String {
    let clean = sanitize_terminal_text(s);
    let mut out = String::with_capacity(w);
    let mut n = 0usize;
    for c in clean.chars() {
        if c == '\t' {
            for _ in 0..(4 - n % 4) {
                if n < w {
                    out.push(' ');
                    n += 1;
                }
            }
            continue;
        }
        if c.is_control() {
            continue;
        }
        if n >= w {
            break;
        }
        out.push(c);
        n += 1;
    }
    out.extend(std::iter::repeat_n(' ', w.saturating_sub(n)));
    out
}

/// Fit text that may contain internal SGR ANSI color codes (`\x1b[...m`) to exact visible width `w`.
/// Non-SGR CSI, OSC, DCS, and other escape sequences are stripped fail-closed.
fn fit_ansi(s: &str, w: usize) -> String {
    let mut out = String::with_capacity(s.len() + 16);
    let mut n = 0usize;
    let mut has_ansi = false;
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c == '\x1b' {
            match chars.peek().copied() {
                Some('[') => {
                    chars.next();
                    let mut seq = String::new();
                    let mut final_ch = None;
                    for esc in chars.by_ref() {
                        if ('@'..='~').contains(&esc) {
                            final_ch = Some(esc);
                            break;
                        }
                        seq.push(esc);
                    }
                    if final_ch == Some('m')
                        && seq
                            .chars()
                            .all(|ch| ch.is_ascii_digit() || ch == ';' || ch == ':')
                    {
                        has_ansi = true;
                        out.push_str("\x1b[");
                        out.push_str(&seq);
                        out.push('m');
                    }
                }
                Some(']' | 'P' | 'X' | '^' | '_') => {
                    chars.next();
                    while let Some(ch) = chars.next() {
                        if ch == '\x07' || ch == '\u{9c}' {
                            break;
                        }
                        if ch == '\x1b' && chars.peek() == Some(&'\\') {
                            chars.next();
                            break;
                        }
                    }
                }
                Some(next) if (' '..='~').contains(&next) => {
                    for ch in chars.by_ref() {
                        if ('0'..='~').contains(&ch) || !(' '..='/').contains(&ch) {
                            break;
                        }
                    }
                }
                _ => {}
            }
            continue;
        }
        if c == '\u{9b}' {
            for ch in chars.by_ref() {
                if ('@'..='~').contains(&ch) {
                    break;
                }
            }
            continue;
        }
        if matches!(c, '\u{90}' | '\u{98}' | '\u{9d}' | '\u{9e}' | '\u{9f}') {
            while let Some(ch) = chars.next() {
                if ch == '\x07' || ch == '\u{9c}' {
                    break;
                }
                if ch == '\x1b' && chars.peek() == Some(&'\\') {
                    chars.next();
                    break;
                }
            }
            continue;
        }
        if c == '\t' {
            for _ in 0..(4 - n % 4) {
                if n < w {
                    out.push(' ');
                    n += 1;
                }
            }
            continue;
        }
        if c.is_control() {
            continue;
        }
        if n >= w {
            break;
        }
        out.push(c);
        n += 1;
    }
    if has_ansi {
        out.push_str("\x1b[0m");
    }
    out.extend(std::iter::repeat_n(' ', w.saturating_sub(n)));
    out
}

fn format_commit_row(c: &CommitRow, w: usize, is_selected: bool) -> String {
    let clean_subject = sanitize_terminal_text(&c.subject);
    let clean_author = sanitize_terminal_text(&c.author_name);
    let clean_date = sanitize_terminal_text(&c.author_date);

    let mut plain_left = format!(" {} {}", c.graph_prefix, c.short_oid);
    for r in &c.refs {
        plain_left.push_str(&format!(" [{}]", sanitize_terminal_text(&r.label)));
    }
    plain_left.push(' ');
    plain_left.push_str(&clean_subject);

    let mut ansi_left = format!(
        " {}{}\x1b[0m {}",
        dag_color(c.color),
        c.graph_prefix,
        c.short_oid
    );
    for r in &c.refs {
        ansi_left.push_str(&format!(
            " {}[{}]\x1b[0m",
            ref_color(r.kind),
            sanitize_terminal_text(&r.label)
        ));
    }
    ansi_left.push(' ');
    ansi_left.push_str(&clean_subject);

    if w >= 64 {
        let date_w = if w >= 72 { 22 } else { 16 };
        let author_w = (w / 7).clamp(8, 16);
        let main_w = w.saturating_sub(author_w + date_w + 3);
        let author_col = fit_plain(&clean_author, author_w);
        let date_col = fit_plain(&clean_date, date_w);
        if is_selected {
            let main_col = fit_plain(&plain_left, main_w);
            format!(
                "\x1b[7m{}\x1b[0m",
                fit_plain(&format!("{main_col} {author_col}  {date_col}"), w)
            )
        } else {
            let main_col = fit_ansi(&ansi_left, main_w);
            format!("{main_col} {author_col}  {date_col}")
        }
    } else if is_selected {
        let text = format!("{plain_left}  {clean_author}  {clean_date}");
        format!("\x1b[7m{}\x1b[0m", fit_plain(&text, w))
    } else {
        let text = format!("{ansi_left}  {clean_author}  {clean_date}");
        fit_ansi(&text, w)
    }
}

fn diff_line_color(line: &str) -> &'static str {
    if line.starts_with("diff ")
        || line.starts_with("index ")
        || line.starts_with("--- ")
        || line.starts_with("+++ ")
    {
        "\x1b[1m"
    } else if line.starts_with("@@") {
        "\x1b[36m"
    } else if line.starts_with('+') && !line.starts_with("+++") {
        "\x1b[32m"
    } else if line.starts_with('-') && !line.starts_with("---") {
        "\x1b[31m"
    } else {
        ""
    }
}

fn render_frame(
    model: &GitkModel,
    ui: &mut UiState,
    out: &mut dyn Write,
    size: (usize, usize),
) -> CliResult<()> {
    let w = size.0;
    let (top_h, bottom_h, left_w, right_w) = layout_dims(size);
    let _ = ui.ensure_detail(model);

    let mut frame = String::from("\x1b[H");

    // 1. Header bar.
    let search_tag = if ui.last_query.is_empty() {
        String::new()
    } else {
        format!("  [/{}]", sanitize_terminal_text(&ui.last_query))
    };
    let header = format!(
        " arks gitk  {} ({} commits){search_tag}",
        sanitize_terminal_text(repo_label(model)),
        model.commits.len()
    );
    frame.push_str(&format!("\x1b[7m{}\x1b[0m\r\n", fit_plain(&header, w)));

    // 2. Top pane: commit DAG list.
    let top_header = if model.commits.is_empty() {
        " Commits (0)".to_string()
    } else {
        format!(" Commits ({}/{})", ui.selected + 1, model.commits.len())
    };
    frame.push_str(&format!("\x1b[1m{}\x1b[0m\r\n", fit_plain(&top_header, w)));

    let top_rows = top_h.saturating_sub(1);
    if model.commits.is_empty() {
        for r in 0..top_rows {
            let text = if r == 0 {
                " No commits matching filter."
            } else {
                ""
            };
            frame.push_str(&format!("{}\r\n", fit_plain(text, w)));
        }
    } else {
        let max_top = model.commits.len().saturating_sub(top_rows);
        let top_scroll = ui.selected.saturating_sub(top_rows / 2).min(max_top);
        for r in 0..top_rows {
            let row_idx = top_scroll + r;
            if let Some(c) = model.commits.get(row_idx) {
                let line = format_commit_row(c, w, row_idx == ui.selected);
                frame.push_str(&format!("{line}\r\n"));
            } else {
                frame.push_str(&format!("{}\r\n", fit_plain("", w)));
            }
        }
    }

    // 3. Horizontal separator.
    frame.push_str(&format!("{}\r\n", "─".repeat(w)));

    // 4. Bottom split panes: left (metadata + diff) and right (changed files).
    let file_count = ui.cached.as_ref().map_or(0, |(_, v)| v.detail.files.len());
    let left_hdr = fit_plain(" Commit Detail", left_w);
    let right_hdr = fit_plain(&format!(" Files ({file_count})"), right_w);
    frame.push_str(&format!(
        "\x1b[1m{left_hdr}\x1b[0m|\x1b[1m{right_hdr}\x1b[0m\r\n"
    ));

    let bottom_rows = bottom_h.saturating_sub(1);
    let file_scroll = if ui.file_sel >= bottom_rows && bottom_rows > 0 {
        ui.file_sel + 1 - bottom_rows
    } else {
        0
    };

    for r in 0..bottom_rows {
        let left_cell = match ui.cached.as_ref() {
            Some((_, view)) => {
                let idx = ui.diff_scroll + r;
                if let Some(line) = view.lines.get(idx) {
                    let fitted = fit_plain(line, left_w);
                    if idx >= view.diff_start {
                        let color = diff_line_color(line);
                        if color.is_empty() {
                            fitted
                        } else {
                            format!("{color}{fitted}\x1b[0m")
                        }
                    } else {
                        fitted
                    }
                } else {
                    fit_plain("", left_w)
                }
            }
            None => {
                let msg = if r == 0 { " No commit selected." } else { "" };
                fit_plain(msg, left_w)
            }
        };

        let right_cell = match ui.cached.as_ref() {
            Some((_, view)) => {
                let f_idx = file_scroll + r;
                if let Some(f) = view.detail.files.get(f_idx) {
                    let text = format!(
                        " {} {} (+{}/-{})",
                        f.status,
                        sanitize_terminal_text(&f.path),
                        f.insertions,
                        f.deletions
                    );
                    let fitted = fit_plain(&text, right_w);
                    if ui.focus == Pane::Files && f_idx == ui.file_sel {
                        format!("\x1b[7m{fitted}\x1b[0m")
                    } else {
                        fitted
                    }
                } else {
                    fit_plain("", right_w)
                }
            }
            None => fit_plain("", right_w),
        };

        frame.push_str(&format!("{left_cell}|{right_cell}\r\n"));
    }

    // 5. Footer keybar / search prompt + status line.
    if ui.searching {
        let prompt = format!("/{}_", sanitize_terminal_text(&ui.search_buf));
        frame.push_str(&format!("\x1b[7m{}\x1b[0m\r\n", fit_plain(&prompt, w)));
    } else {
        let hint = " Up/Down/j/k move  Tab pane  / search  n/N next/prev  Enter select  q quit";
        frame.push_str(&format!("\x1b[7m{}\x1b[0m\r\n", fit_plain(hint, w)));
    }

    let status_line = if ui.status.is_empty() {
        format!(" Pane: {}", ui.focus.label())
    } else {
        format!(
            " Pane: {} | {}",
            ui.focus.label(),
            sanitize_terminal_text(&ui.status)
        )
    };
    frame.push_str(&fit_plain(&status_line, w));

    out.write_all(frame.as_bytes())?;
    out.flush()?;
    Ok(())
}

/// Non-TTY scripted line-driven mode for `arks gitk`.
pub fn run_scripted<R: BufRead, W: Write>(
    model: &GitkModel,
    input: &mut R,
    out: &mut W,
) -> CliResult<()> {
    let mut selected = if model.commits.is_empty() {
        0
    } else {
        model.initial_selected.min(model.commits.len() - 1)
    };
    let mut line = String::new();
    let mut line_count = 0usize;

    loop {
        line.clear();
        let n = input.read_line(&mut line)?;
        if n == 0 {
            if line_count == 0 {
                script_list(model, out)?;
            }
            break;
        }
        line_count += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let (cmd, arg) = match trimmed.split_once(char::is_whitespace) {
            Some((c, rest)) => (c, rest.trim()),
            None => (trimmed, ""),
        };
        match cmd {
            "list" => script_list(model, out)?,
            "select" => {
                if model.commits.is_empty() {
                    writeln!(out, "no commits")?;
                } else if let Some(idx) = resolve_select_target(model, arg) {
                    selected = idx;
                    let c = &model.commits[selected];
                    writeln!(
                        out,
                        "selected {selected} {} {}",
                        c.short_oid,
                        sanitize_terminal_text(&c.subject)
                    )?;
                } else {
                    writeln!(
                        out,
                        "error: commit not found: {}",
                        sanitize_terminal_text(arg)
                    )?;
                }
            }
            "next" => {
                if model.commits.is_empty() {
                    writeln!(out, "no commits")?;
                } else {
                    if selected + 1 < model.commits.len() {
                        selected += 1;
                    }
                    let c = &model.commits[selected];
                    writeln!(
                        out,
                        "selected {selected} {} {}",
                        c.short_oid,
                        sanitize_terminal_text(&c.subject)
                    )?;
                }
            }
            "prev" => {
                if model.commits.is_empty() {
                    writeln!(out, "no commits")?;
                } else {
                    selected = selected.saturating_sub(1);
                    let c = &model.commits[selected];
                    writeln!(
                        out,
                        "selected {selected} {} {}",
                        c.short_oid,
                        sanitize_terminal_text(&c.subject)
                    )?;
                }
            }
            "detail" => script_detail(model, selected, out)?,
            "files" => script_files(model, selected, out)?,
            "diff" => script_diff(model, selected, arg, out)?,
            "search" => {
                if arg.is_empty() {
                    writeln!(out, "error: search requires a query")?;
                } else if let Some(idx) = model.search(arg, Some(selected), false) {
                    selected = idx;
                    let c = &model.commits[selected];
                    writeln!(
                        out,
                        "match {selected} {} {}",
                        c.short_oid,
                        sanitize_terminal_text(&c.subject)
                    )?;
                } else {
                    writeln!(out, "no match: {}", sanitize_terminal_text(arg))?;
                }
            }
            "quit" => break,
            _ => writeln!(out, "unknown command: {}", sanitize_terminal_text(trimmed))?,
        }
        out.flush()?;
    }
    out.flush()?;
    Ok(())
}

fn resolve_select_target(model: &GitkModel, arg: &str) -> Option<usize> {
    if arg.is_empty() {
        return None;
    }
    if let Ok(idx) = arg.parse::<usize>()
        && idx < model.commits.len()
    {
        return Some(idx);
    }
    let needle = arg.to_ascii_lowercase();
    model.commits.iter().position(|c| {
        c.oid.to_hex().to_ascii_lowercase().starts_with(&needle)
            || c.short_oid.eq_ignore_ascii_case(arg)
    })
}

fn script_list<W: Write>(model: &GitkModel, out: &mut W) -> CliResult<()> {
    if model.commits.is_empty() {
        writeln!(out, "No commits matching filter.")?;
        return Ok(());
    }
    for (idx, c) in model.commits.iter().enumerate() {
        let refs_str = if c.refs.is_empty() {
            String::new()
        } else {
            let joined = c
                .refs
                .iter()
                .map(|r| sanitize_terminal_text(&r.label))
                .collect::<Vec<_>>()
                .join(", ");
            format!(" [{joined}]")
        };
        writeln!(
            out,
            "{idx} {} {}{} {} ({}, {})",
            c.short_oid,
            c.graph_prefix,
            refs_str,
            sanitize_terminal_text(&c.subject),
            sanitize_terminal_text(&c.author_name),
            sanitize_terminal_text(&c.author_date)
        )?;
    }
    Ok(())
}

fn script_detail<W: Write>(model: &GitkModel, selected: usize, out: &mut W) -> CliResult<()> {
    if model.commits.is_empty() {
        writeln!(out, "no commits")?;
        return Ok(());
    }
    let detail = model.commit_detail(selected)?;
    writeln!(out, "Commit: {}", sanitize_terminal_text(&detail.oid))?;
    if detail.parents.is_empty() {
        writeln!(out, "Parents: (none)")?;
    } else {
        writeln!(out, "Parents: {}", detail.parents.join(" "))?;
    }
    if !detail.refs.is_empty() {
        let refs_str = detail
            .refs
            .iter()
            .map(|r| sanitize_terminal_text(&r.label))
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(out, "Refs: {refs_str}")?;
    }
    writeln!(
        out,
        "Author: {} {}",
        sanitize_terminal_text(&detail.author),
        sanitize_terminal_text(&detail.author_date)
    )?;
    writeln!(
        out,
        "Committer: {} {}",
        sanitize_terminal_text(&detail.committer),
        sanitize_terminal_text(&detail.committer_date)
    )?;
    writeln!(out)?;
    for msg_line in detail.message.trim_end().lines() {
        writeln!(out, "{}", sanitize_terminal_text(msg_line))?;
    }
    writeln!(out)?;
    for f in &detail.files {
        writeln!(
            out,
            "{}\t{}\t+{}/-{}",
            f.status,
            sanitize_terminal_text(&f.path),
            f.insertions,
            f.deletions
        )?;
    }
    Ok(())
}

fn script_files<W: Write>(model: &GitkModel, selected: usize, out: &mut W) -> CliResult<()> {
    if model.commits.is_empty() {
        writeln!(out, "no commits")?;
        return Ok(());
    }
    let detail = model.commit_detail(selected)?;
    for f in &detail.files {
        writeln!(
            out,
            "{}\t{}\t+{}/-{}",
            f.status,
            sanitize_terminal_text(&f.path),
            f.insertions,
            f.deletions
        )?;
    }
    Ok(())
}

fn script_diff<W: Write>(
    model: &GitkModel,
    selected: usize,
    path_filter: &str,
    out: &mut W,
) -> CliResult<()> {
    if model.commits.is_empty() {
        writeln!(out, "no commits")?;
        return Ok(());
    }
    let detail = model.commit_detail(selected)?;
    if path_filter.is_empty() {
        for line in &detail.diff_lines {
            writeln!(out, "{}", sanitize_terminal_text(line))?;
        }
        return Ok(());
    }

    let has_exact = detail.file_offsets.iter().any(|(p, _)| p == path_filter);
    let mut matched = false;
    for (idx, (path, start)) in detail.file_offsets.iter().enumerate() {
        let is_match = if has_exact {
            path == path_filter
        } else {
            path.contains(path_filter)
        };
        if !is_match {
            continue;
        }
        matched = true;
        let end = detail
            .file_offsets
            .get(idx + 1)
            .map_or(detail.diff_lines.len(), |(_, next_off)| *next_off);
        for line in &detail.diff_lines[*start..end] {
            writeln!(out, "{}", sanitize_terminal_text(line))?;
        }
    }
    if !matched {
        writeln!(out, "no diff for: {}", sanitize_terminal_text(path_filter))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{Commit, ObjectKind, RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_oid::Oid;
    use arks_repo::Repository;
    use arks_store::ObjectStore;
    use std::io::Cursor;
    use tempfile::TempDir;

    fn sig(name: &str, ts: i64) -> Signature {
        Signature {
            name: name.to_string(),
            email: format!("{}@example.com", name.to_ascii_lowercase()),
            timestamp: ts,
            timezone: "+0000".to_string(),
        }
    }

    fn init_repo() -> (TempDir, Repository) {
        let tmp = TempDir::new().unwrap();
        let gd = tmp.path().join(".git");
        std::fs::create_dir_all(gd.join("objects")).unwrap();
        std::fs::create_dir_all(gd.join("refs/heads")).unwrap();
        std::fs::create_dir_all(gd.join("refs/tags")).unwrap();
        std::fs::write(gd.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::write(
            gd.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        let repo = Repository::open(&gd).unwrap();
        (tmp, repo)
    }

    fn put_commit(
        repo: &mut Repository,
        files: &[(&str, &[u8])],
        parents: Vec<Oid>,
        author: &str,
        ts: i64,
        msg: &str,
    ) -> Oid {
        let fmt = repo.object_format();
        let mut entries = Vec::new();
        for &(name, data) in files {
            let blob = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, data))
                .unwrap();
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: name.to_string(),
                oid: blob,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let tree_bytes = Tree { entries }.encode().unwrap();
        let tree = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Tree, tree_bytes))
            .unwrap();
        let commit_bytes = Commit {
            tree,
            parents,
            author: sig(author, ts),
            committer: sig(author, ts),
            gpgsig: None,
            message: format!("{msg}\n"),
        }
        .encode()
        .unwrap();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Commit, commit_bytes))
            .unwrap()
    }

    fn sample_model() -> (TempDir, GitkModel, Vec<Oid>) {
        let (tmp, mut repo) = init_repo();
        let c1 = put_commit(
            &mut repo,
            &[("a.txt", b"line one\n"), ("b.txt", b"alpha\n")],
            vec![],
            "Alice",
            1700000000,
            "initial import",
        );
        let c2 = put_commit(
            &mut repo,
            &[
                ("a.txt", b"line one\nline two\n"),
                ("b.txt", b"alpha\nbeta needle\n"),
            ],
            vec![c1],
            "Bob",
            1700000100,
            "update both files",
        );
        repo.refs_mut()
            .update("refs/heads/main", &c2, None)
            .unwrap();
        repo.refs_mut().update("refs/tags/v0.1", &c1, None).unwrap();
        let model = GitkModel::load(repo, &GitkOpts::default()).unwrap();
        (tmp, model, vec![c2, c1])
    }

    #[test]
    fn terminal_mode_detection_honors_env_override() {
        assert!(resolve_terminal_mode(Some("force"), false));
        assert!(!resolve_terminal_mode(Some("never"), true));
        assert!(resolve_terminal_mode(None, true));
        assert!(!resolve_terminal_mode(None, false));
    }

    #[test]
    fn fit_ansi_preserves_color_and_pads_visible_width() {
        let colored = "\x1b[32m●\x1b[0m hello";
        let fitted = fit_ansi(colored, 10);
        assert!(fitted.starts_with("\x1b[32m●\x1b[0m hello"));
        assert!(fitted.ends_with("   "));

        let cut = fit_ansi("\x1b[31mabcdef", 3);
        assert_eq!(cut, "\x1b[31mabc\x1b[0m");
    }

    #[test]
    fn tui_renders_three_panes_search_and_file_jump() {
        let (_tmp, model, oids) = sample_model();
        // Start on c2 (has two files: a.txt and b.txt).
        // Sequence:
        //   Tab -> focus Files
        //   j   -> move file_sel from a.txt (0) to b.txt (1)
        //   Enter -> jump diff_scroll to b.txt diff offset and focus Diff
        //   /initial\r -> search forward to c1 ("initial import")
        //   q -> quit
        let input = b"\tj\r/initial\rq";
        let mut keys = Keys::new(&input[..], false);
        let mut out = Vec::new();
        run_screen(&model, &mut keys, &mut out, (100, 28)).unwrap();
        let rendered = String::from_utf8_lossy(&out);

        // Header, DAG graph prefix, ref badges, metadata, ANSI diff, and files pane.
        assert!(rendered.contains("arks gitk"));
        assert!(rendered.contains("●"));
        assert!(rendered.contains("HEAD -> main"));
        assert!(rendered.contains("v0.1"));
        assert!(rendered.contains(&format!("Commit: {}", oids[0].to_hex())));
        assert!(rendered.contains("Author: Bob"));
        assert!(rendered.contains("Files (2)"));
        assert!(rendered.contains("M a.txt (+1/-0)"));
        assert!(rendered.contains("M b.txt (+1/-0)"));
        assert!(rendered.contains("\x1b[1mdiff --git"));
        assert!(rendered.contains("\x1b[36m@@"));
        assert!(rendered.contains("\x1b[32m+beta needle"));

        // After Tab + j + Enter, File: b.txt status is shown and diff jumps to b.txt.
        assert!(rendered.contains("File: b.txt"));
        // After /initial + Enter, search jumped to c1 and shows Match status.
        assert!(rendered.contains("Match:"));
        assert!(rendered.contains(&format!("Commit: {}", oids[1].to_hex())));
    }

    #[test]
    fn tui_handles_empty_repo_without_panicking() {
        let (_tmp, repo) = init_repo();
        let model = GitkModel::load(repo, &GitkOpts::default()).unwrap();
        let input = b"jknN/\x1bq";
        let mut keys = Keys::new(&input[..], false);
        let mut out = Vec::new();
        run_screen(&model, &mut keys, &mut out, (80, 24)).unwrap();
        let rendered = String::from_utf8_lossy(&out);
        assert!(rendered.contains("No commits matching filter."));
        assert!(rendered.contains("Files (0)"));
    }

    #[test]
    fn scripted_empty_input_lists_commits() {
        let (_tmp, model, _) = sample_model();
        let mut input = Cursor::new(b"");
        let mut out = Vec::new();
        run_scripted(&model, &mut input, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();
        assert!(text.contains("update both files"));
        assert!(text.contains("initial import"));
        assert!(text.contains("HEAD -> main"));
    }

    #[test]
    fn scripted_commands_navigate_detail_diff_and_search() {
        let (_tmp, model, oids) = sample_model();
        let script = format!(
            "\
# comment line
list
next
prev
files
diff b.txt
search initial
select {}
detail
bogus_cmd
quit
",
            &oids[0].to_hex()[..7]
        );
        let mut input = Cursor::new(script.as_bytes());
        let mut out = Vec::new();
        run_scripted(&model, &mut input, &mut out).unwrap();
        let text = String::from_utf8(out).unwrap();

        assert!(text.contains(&format!(
            "selected 1 {} initial import",
            model.commits[1].short_oid
        )));
        assert!(text.contains(&format!(
            "selected 0 {} update both files",
            model.commits[0].short_oid
        )));
        assert!(text.contains("M\ta.txt\t+1/-0"));
        assert!(text.contains("M\tb.txt\t+1/-0"));
        assert!(text.contains("diff --git a/b.txt b/b.txt"));
        assert!(text.contains("+beta needle"));
        assert!(!text.contains("+line two\n"));
        assert!(text.contains(&format!(
            "match 1 {} initial import",
            model.commits[1].short_oid
        )));
        assert!(text.contains(&format!(
            "selected 0 {} update both files",
            model.commits[0].short_oid
        )));
        assert!(text.contains(&format!("Commit: {}", oids[0].to_hex())));
        assert!(text.contains("unknown command: bogus_cmd"));
    }

    #[test]
    fn tui_and_scripted_strip_malicious_terminal_escapes() {
        let (_tmp, mut repo) = init_repo();
        let c1 = put_commit(
            &mut repo,
            &[("evil.txt", b"\x1b[6n\x1b]0;pwned\x07safe-line\n")],
            vec![],
            "Attacker\x1b[2J\x1b[H",
            1700000000,
            "fix \x1b[2J\x1b[6n\x1b]52;c;ZWFzdGVy\x1b\\subject\u{9b}31m",
        );
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();
        let mut model = GitkModel::load(repo, &GitkOpts::default()).unwrap();
        model.commits[0].refs.push(super::super::model::RefBadge {
            kind: RefKind::Tag,
            label: "v1\x1b[6n\x1b]0;title\x07".to_string(),
        });

        // fit_ansi drops non-SGR CSI and OSC while preserving strict SGR color codes.
        assert_eq!(
            fit_ansi("\x1b[32mok\x1b[2J\x1b[6n\x1b]0;evil\x07!", 4),
            "\x1b[32mok!\x1b[0m "
        );

        // Fullscreen TUI rendering must never leak untrusted CSI/OSC commands.
        let input = b"\t\rq";
        let mut keys = Keys::new(&input[..], false);
        let mut out = Vec::new();
        run_screen(&model, &mut keys, &mut out, (100, 40)).unwrap();
        let screen = String::from_utf8_lossy(&out);
        assert!(screen.contains("fix subject"));
        assert!(screen.contains("+safe-line"));
        assert!(
            !screen.contains("\x1b[6n"),
            "DSR injection leaked: {screen}"
        );
        assert!(!screen.contains("\x1b]0;"), "OSC title leaked: {screen}");
        assert!(
            !screen.contains("\x1b]52;"),
            "OSC clipboard leaked: {screen}"
        );
        assert!(!screen.contains('\u{9b}'), "C1 CSI leaked: {screen}");

        // Tiny frame dimensions must not panic.
        let mut ui = UiState::new(&model);
        let mut tiny = Vec::new();
        render_frame(&model, &mut ui, &mut tiny, (10, 5)).unwrap();
        assert!(!tiny.is_empty());

        // Scripted mode must emit zero ESC/C1 control sequences.
        let mut script_in = Cursor::new(b"list\ndetail\ndiff\nquit\n");
        let mut script_out = Vec::new();
        run_scripted(&model, &mut script_in, &mut script_out).unwrap();
        let script_text = String::from_utf8(script_out).unwrap();
        assert!(script_text.contains("fix subject"));
        assert!(script_text.contains("+safe-line"));
        assert!(
            !script_text.contains('\x1b'),
            "ESC leaked in scripted output"
        );
        assert!(
            !script_text.contains('\u{9b}'),
            "C1 CSI leaked in scripted output"
        );
    }
}
