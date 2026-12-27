//! The shared `config`, changed line by line for `remote`.
//!
//! Primary: <https://git-scm.com/docs/git-config#_configuration_file> (syntax).

use crate::cmd::config::{Change, shared_config};
use crate::error::CliResult;

/// Line-level editor for the `config` that all work trees share. It holds the lock of the file.
pub(super) struct SharedConfig {
    file: Change,
    lines: Vec<String>,
}

fn header_of(line: &str) -> Option<(String, Option<String>)> {
    let t = line.trim();
    if !t.starts_with('[') {
        return None;
    }
    let inner = &t[1..t.find(']')?];
    match inner.split_once(char::is_whitespace) {
        Some((sec, sub)) => Some((
            sec.to_ascii_lowercase(),
            Some(sub.trim().trim_matches('"').to_string()),
        )),
        None => match inner.split_once('.') {
            Some((sec, sub)) => Some((sec.to_ascii_lowercase(), Some(sub.to_string()))),
            None => Some((inner.to_ascii_lowercase(), None)),
        },
    }
}

fn key_of(line: &str) -> Option<(String, String)> {
    let t = line.trim();
    if t.is_empty() || t.starts_with('#') || t.starts_with(';') || t.starts_with('[') {
        return None;
    }
    match t.split_once('=') {
        Some((k, v)) => Some((k.trim().to_ascii_lowercase(), unquote(v.trim()))),
        None => Some((t.to_ascii_lowercase(), "true".into())),
    }
}

fn unquote(v: &str) -> String {
    let mut out = String::new();
    let mut quoted = false;
    let mut chars = v.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => quoted = !quoted,
            '\\' => match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some(o) => out.push(o),
                None => {}
            },
            '#' | ';' if !quoted => break,
            c => out.push(c),
        }
    }
    out.trim_end().to_string()
}

fn quote(v: &str) -> String {
    let needs = v.starts_with(char::is_whitespace)
        || v.ends_with(char::is_whitespace)
        || v.contains(['#', ';']);
    let esc = v.replace('\\', "\\\\").replace('"', "\\\"");
    if needs { format!("\"{esc}\"") } else { esc }
}

impl SharedConfig {
    pub(super) fn lock(repo: &arks_repo::Repository) -> CliResult<Self> {
        let file = Change::of_settings(&shared_config(repo))?;
        let lines = file.text().lines().map(String::from).collect();
        Ok(Self { file, lines })
    }

    pub(super) fn save(self) -> CliResult<()> {
        let mut s = self.lines.join("\n");
        if !s.is_empty() {
            s.push('\n');
        }
        self.file.save(&s)
    }

    /// Index ranges (header line, end exclusive) of matching sections.
    pub(super) fn sections(&self, sec: &str, sub: Option<&str>) -> Vec<(usize, usize)> {
        let mut out = Vec::new();
        let mut i = 0;
        while i < self.lines.len() {
            if let Some((s, b)) = header_of(&self.lines[i]) {
                let mut j = i + 1;
                while j < self.lines.len() && header_of(&self.lines[j]).is_none() {
                    j += 1;
                }
                if s == sec && b.as_deref() == sub {
                    out.push((i, j));
                }
                i = j;
            } else {
                i += 1;
            }
        }
        out
    }

    /// The section has a header at most.
    pub(super) fn is_empty(&self, sec: &str, sub: Option<&str>) -> bool {
        let blank = |(start, end): &(usize, usize)| {
            let lines = &self.lines[start + 1..*end];
            lines.iter().all(|line| line.trim().is_empty())
        };
        self.sections(sec, sub).iter().all(blank)
    }

    pub(super) fn add(&mut self, sec: &str, sub: Option<&str>, key: &str, value: &str) {
        let line = format!("\t{key} = {}", quote(value));
        match self.sections(sec, sub).last() {
            Some(&(_, end)) => {
                // Insert after the last non-blank line of the section.
                let mut at = end;
                while at > 0 && self.lines[at - 1].trim().is_empty() {
                    at -= 1;
                }
                self.lines.insert(at, line);
            }
            None => {
                self.lines.push(match sub {
                    Some(b) => format!("[{sec} \"{b}\"]"),
                    None => format!("[{sec}]"),
                });
                self.lines.push(line);
            }
        }
    }

    /// Remove `key` entries whose value passes `keep == false`.
    pub(super) fn unset_where(
        &mut self,
        sec: &str,
        sub: Option<&str>,
        key: &str,
        drop: &dyn Fn(&str) -> bool,
    ) -> usize {
        let mut removed = 0;
        for (start, end) in self.sections(sec, sub).into_iter().rev() {
            for i in (start + 1..end).rev() {
                if let Some((k, v)) = key_of(&self.lines[i])
                    && k == key.to_ascii_lowercase()
                    && drop(&v)
                {
                    self.lines.remove(i);
                    removed += 1;
                }
            }
        }
        removed
    }

    pub(super) fn get_all(&self, sec: &str, sub: Option<&str>, key: &str) -> Vec<String> {
        let mut out = Vec::new();
        for (start, end) in self.sections(sec, sub) {
            for l in &self.lines[start + 1..end] {
                if let Some((k, v)) = key_of(l)
                    && k == key.to_ascii_lowercase()
                {
                    out.push(v);
                }
            }
        }
        out
    }

    pub(super) fn remove_section(&mut self, sec: &str, sub: Option<&str>) {
        for (start, end) in self.sections(sec, sub).into_iter().rev() {
            self.lines.drain(start..end);
        }
    }

    pub(super) fn rename_section(&mut self, sec: &str, old: &str, new: &str) {
        for (start, _) in self.sections(sec, Some(old)) {
            self.lines[start] = format!("[{sec} \"{new}\"]");
        }
    }

    /// Subsection names of `sec` whose `key` equals `value`.
    pub(super) fn subs_with(&self, sec: &str, key: &str, value: &str) -> Vec<String> {
        let mut out: Vec<String> = Vec::new();
        let mut i = 0;
        while i < self.lines.len() {
            if let Some((s, Some(b))) = header_of(&self.lines[i]) {
                let mut j = i + 1;
                while j < self.lines.len() && header_of(&self.lines[j]).is_none() {
                    if s == sec
                        && key_of(&self.lines[j]).is_some_and(|(k, v)| k == key && v == value)
                        && !out.contains(&b)
                    {
                        out.push(b.clone());
                    }
                    j += 1;
                }
                i = j;
            } else {
                i += 1;
            }
        }
        out
    }

    /// Replace the first `key = old` line in the section of the remote, in place.
    pub(super) fn replace_value(&mut self, name: &str, key: &str, old: &str, new: &str) {
        for (start, end) in self.sections("remote", Some(name)) {
            for i in start + 1..end {
                if key_of(&self.lines[i]).is_some_and(|(k, v)| k == key && v == old) {
                    self.lines[i] = format!("\t{key} = {}", quote(new));
                    return;
                }
            }
        }
    }
}
