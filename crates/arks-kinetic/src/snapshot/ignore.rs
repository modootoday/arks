//! Gitignore rule parsing, matching, and `[core]` Git config key resolution.

use arks_repo::Repository;
use std::fs;
use std::path::{Component, Path, PathBuf};

#[derive(Debug, Clone)]
pub(crate) struct IgnoreRule {
    /// Directory relative to worktree root where the `.gitignore` lives (`""` for root / info/exclude).
    pub(super) base_dir: String,
    pub(super) pattern: String,
    pub(super) negated: bool,
    pub(super) dir_only: bool,
    pub(super) anchored: bool,
}

pub(crate) fn load_initial_ignore_rules(repo: &Repository, work_tree: &Path) -> Vec<IgnoreRule> {
    let mut rules = Vec::new();
    // Lowest precedence per gitignore(5): `core.excludesFile` (or XDG default).
    if let Some(excludes_path) = resolve_excludes_file_path(repo, work_tree) {
        append_ignore_file(&excludes_path, "", &mut rules);
    }
    let common_exclude = repo.common_dir().join("info").join("exclude");
    append_ignore_file(&common_exclude, "", &mut rules);
    if repo.git_dir() != repo.common_dir() {
        let private_exclude = repo.git_dir().join("info").join("exclude");
        append_ignore_file(&private_exclude, "", &mut rules);
    }
    append_ignore_file(&work_tree.join(".gitignore"), "", &mut rules);
    rules
}

fn env_var_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
}

fn home_dir() -> Option<PathBuf> {
    env_var_path("HOME").or_else(|| env_var_path("USERPROFILE"))
}

fn resolve_excludes_file_path(repo: &Repository, work_tree: &Path) -> Option<PathBuf> {
    let configured = read_effective_core_key(repo, "excludesfile");
    resolve_excludes_file_value(
        configured.as_deref(),
        work_tree,
        env_var_path("XDG_CONFIG_HOME").as_deref(),
        home_dir().as_deref(),
    )
}

fn join_rel_normalized(base: &Path, rel: &str) -> PathBuf {
    let mut out = base.to_path_buf();
    for comp in rel.split(['/', '\\']) {
        match comp {
            "" | "." => {}
            ".." => {
                if matches!(out.components().next_back(), Some(Component::Normal(_))) {
                    out.pop();
                } else if !out.has_root() {
                    out.push("..");
                }
            }
            normal => out.push(normal),
        }
    }
    out
}

pub(super) fn resolve_excludes_file_value(
    configured: Option<&str>,
    work_tree: &Path,
    xdg_config_home: Option<&Path>,
    home: Option<&Path>,
) -> Option<PathBuf> {
    if let Some(raw) = configured {
        let val = raw.trim();
        if val.is_empty() {
            // Explicitly setting `core.excludesFile = ""` disables global excludes.
            return None;
        }
        if let Some(rest) = val.strip_prefix("~/").or_else(|| {
            if cfg!(windows) {
                val.strip_prefix("~\\")
            } else {
                None
            }
        }) {
            return home.map(|h| join_rel_normalized(h, rest));
        }
        if val == "~" || val.starts_with('~') {
            // Refuse unresolved `~` / `~user` forms rather than misinterpreting as relative.
            return None;
        }
        let path = PathBuf::from(val);
        return Some(if path.is_absolute() {
            path
        } else {
            join_rel_normalized(work_tree, val)
        });
    }

    // Default per gitignore(5): `$XDG_CONFIG_HOME/git/ignore` or `$HOME/.config/git/ignore`.
    if let Some(xdg) = xdg_config_home {
        return Some(xdg.join("git").join("ignore"));
    }
    home.map(|h| h.join(".config").join("git").join("ignore"))
}

/// Resolve `core.symlinks` across global/local/worktree/env Git configs (default `true`).
pub(crate) fn resolve_core_symlinks(repo: &Repository) -> bool {
    match read_effective_core_key(repo, "symlinks") {
        Some(raw) => {
            let trimmed = raw.trim();
            !(trimmed.eq_ignore_ascii_case("false")
                || trimmed == "0"
                || trimmed.eq_ignore_ascii_case("no")
                || trimmed.eq_ignore_ascii_case("off"))
        }
        None => true,
    }
}

pub(crate) fn read_effective_core_key(repo: &Repository, target_key: &str) -> Option<String> {
    let mut val: Option<String> = None;

    // 1. Global Git config (`$GIT_CONFIG_GLOBAL` replaces XDG + `~/.gitconfig`).
    if let Some(global_override) = std::env::var_os("GIT_CONFIG_GLOBAL") {
        if !global_override.is_empty()
            && let Some(found) = read_core_key_from_path(Path::new(&global_override), target_key)
        {
            val = Some(found);
        }
    } else {
        let xdg_cfg = env_var_path("XDG_CONFIG_HOME")
            .map(|x| x.join("git").join("config"))
            .or_else(|| home_dir().map(|h| h.join(".config").join("git").join("config")));
        if let Some(p) = xdg_cfg
            && let Some(found) = read_core_key_from_path(&p, target_key)
        {
            val = Some(found);
        }
        if let Some(h) = home_dir()
            && let Some(found) = read_core_key_from_path(&h.join(".gitconfig"), target_key)
        {
            val = Some(found);
        }
    }

    // 2. Repository-local config (`$GIT_COMMON_DIR/config`, then optional worktree overlay).
    if let Some(found) = read_core_key_from_path(&repo.common_dir().join("config"), target_key) {
        val = Some(found);
    }
    let wt_cfg = repo.git_dir().join("config.worktree");
    if wt_cfg.is_file()
        && let Some(found) = read_core_key_from_path(&wt_cfg, target_key)
    {
        val = Some(found);
    }

    // 3. Environment config overrides (`GIT_CONFIG_COUNT` / `GIT_CONFIG_KEY_i` / `GIT_CONFIG_VALUE_i`).
    if let Some(count) = std::env::var("GIT_CONFIG_COUNT")
        .ok()
        .and_then(|c| c.trim().parse::<usize>().ok())
    {
        let full_key = format!("core.{target_key}");
        for i in 0..count {
            let Ok(k) = std::env::var(format!("GIT_CONFIG_KEY_{i}")) else {
                continue;
            };
            if k.trim().eq_ignore_ascii_case(&full_key)
                && let Ok(v) = std::env::var(format!("GIT_CONFIG_VALUE_{i}"))
            {
                val = Some(v);
            }
        }
    }

    val
}

fn read_core_key_from_path(path: &Path, target_key: &str) -> Option<String> {
    let text = fs::read_to_string(path).ok()?;
    parse_core_key_from_text(&text, target_key)
}

#[cfg(test)]
pub(super) fn parse_core_excludes_file_from_text(text: &str) -> Option<String> {
    parse_core_key_from_text(text, "excludesfile")
}

pub(super) fn parse_core_key_from_text(text: &str, target_key: &str) -> Option<String> {
    let mut in_core = false;
    let mut found: Option<String> = None;
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i].trim_start_matches('\u{feff}');
        i += 1;
        let mut rest = raw.trim_start();
        if rest.is_empty() || rest.starts_with('#') || rest.starts_with(';') {
            continue;
        }
        if let Some(after_open) = rest.strip_prefix('[') {
            let Some(close_idx) = find_section_close(after_open) else {
                in_core = false;
                continue;
            };
            let header = after_open[..close_idx].trim();
            in_core = header.eq_ignore_ascii_case("core");
            rest = after_open[close_idx + 1..].trim_start();
            if rest.is_empty() || rest.starts_with('#') || rest.starts_with(';') {
                continue;
            }
        }
        if !in_core {
            continue;
        }
        let name_end = rest
            .find(|c: char| !(c.is_ascii_alphanumeric() || c == '-'))
            .unwrap_or(rest.len());
        let name = &rest[..name_end];
        if !name.eq_ignore_ascii_case(target_key) {
            continue;
        }
        let after_name = rest[name_end..].trim_start();
        let Some(val_src) = after_name.strip_prefix('=') else {
            continue;
        };
        let mut logical = val_src.trim_end_matches('\r').to_string();
        while ends_with_unescaped_backslash(&logical) && i < lines.len() {
            logical.pop();
            logical.push_str(lines[i].trim_end_matches('\r'));
            i += 1;
        }
        if let Some(parsed) = parse_git_config_value(&logical) {
            found = Some(parsed);
        }
    }
    found
}

fn find_section_close(after_open: &str) -> Option<usize> {
    let mut in_quote = false;
    let mut escaped = false;
    for (idx, ch) in after_open.char_indices() {
        if escaped {
            escaped = false;
            continue;
        }
        match ch {
            '\\' if in_quote => escaped = true,
            '"' => in_quote = !in_quote,
            ']' if !in_quote => return Some(idx),
            _ => {}
        }
    }
    None
}

fn ends_with_unescaped_backslash(s: &str) -> bool {
    s.bytes().rev().take_while(|b| *b == b'\\').count() % 2 == 1
}

fn parse_git_config_value(src: &str) -> Option<String> {
    let mut out = String::new();
    let mut in_quote = false;
    let mut pending_ws = String::new();
    let mut started = false;
    let mut chars = src.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                in_quote = !in_quote;
                started = true;
            }
            '\\' => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                started = true;
                match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some('b') => {
                        out.pop();
                    }
                    Some('\\') => out.push('\\'),
                    Some('"') => out.push('"'),
                    Some('\n') => {}
                    Some(_) => return None,
                    None => {}
                }
            }
            '#' | ';' if !in_quote => break,
            c if c.is_whitespace() && !in_quote => {
                if started {
                    pending_ws.push(c);
                }
            }
            c => {
                out.push_str(&pending_ws);
                pending_ws.clear();
                out.push(c);
                started = true;
            }
        }
    }
    if in_quote {
        return None;
    }
    Some(out)
}

pub(crate) fn append_ignore_file(path: &Path, base_dir: &str, out: &mut Vec<IgnoreRule>) {
    let Ok(text) = fs::read_to_string(path) else {
        return;
    };
    for raw_line in text.lines() {
        if let Some(rule) = parse_ignore_rule(raw_line, base_dir) {
            out.push(rule);
        }
    }
}

pub(super) fn parse_ignore_rule(raw_line: &str, base_dir: &str) -> Option<IgnoreRule> {
    let line = raw_line.trim_end_matches('\r');
    let line = trim_unescaped_trailing_spaces(line);
    if line.is_empty() || line.starts_with('#') {
        return None;
    }

    let (negated, rest) = if let Some(stripped) = line.strip_prefix('!') {
        (true, stripped)
    } else if line.starts_with("\\!") || line.starts_with("\\#") {
        (false, &line[1..])
    } else {
        (false, line)
    };

    if rest.is_empty() {
        return None;
    }

    let (dir_only, trimmed) = match rest.strip_suffix('/') {
        Some(s) => (true, s),
        None => (false, rest),
    };
    if trimmed.is_empty() {
        return None;
    }

    let anchored = trimmed.contains('/');
    let pattern = trimmed.strip_prefix('/').unwrap_or(trimmed);
    if pattern.is_empty() {
        return None;
    }

    Some(IgnoreRule {
        base_dir: base_dir.to_string(),
        pattern: pattern.to_string(),
        negated,
        dir_only,
        anchored,
    })
}

fn trim_unescaped_trailing_spaces(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut end = bytes.len();
    while end > 0 && bytes[end - 1] == b' ' {
        let mut bs = 0usize;
        let mut i = end - 1;
        while i > 0 && bytes[i - 1] == b'\\' {
            bs += 1;
            i -= 1;
        }
        if bs % 2 == 1 {
            break;
        }
        end -= 1;
    }
    &s[..end]
}

/// Check whether a repository-relative path (or any ancestor directory of it) matches
/// standard Git ignore rules (`core.excludesFile`, `info/exclude`, and `.gitignore`).
pub fn is_path_gitignored(
    repo: &Repository,
    work_tree: &Path,
    rel_path: &str,
    is_dir: bool,
) -> bool {
    let clean = rel_path.replace('\\', "/");
    let parts: Vec<&str> = clean
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if parts.is_empty() {
        return false;
    }
    let mut rules = load_initial_ignore_rules(repo, work_tree);
    let mut acc = String::new();
    for (idx, part) in parts.iter().enumerate() {
        if !acc.is_empty() {
            acc.push('/');
        }
        acc.push_str(part);
        let part_is_dir = idx + 1 < parts.len() || is_dir;
        if is_ignored_path(&acc, part_is_dir, &rules) {
            return true;
        }
        if part_is_dir {
            let nested_gi = work_tree.join(&acc).join(".gitignore");
            if nested_gi.is_file() {
                append_ignore_file(&nested_gi, &acc, &mut rules);
            }
        }
    }
    false
}

pub(crate) fn is_ignored_path(rel: &str, is_dir: bool, rules: &[IgnoreRule]) -> bool {
    let mut ignored = false;
    for rule in rules {
        if rule.dir_only && !is_dir {
            continue;
        }
        let sub_rel = if rule.base_dir.is_empty() {
            rel
        } else if let Some(rest) = rel.strip_prefix(&rule.base_dir) {
            if let Some(after_slash) = rest.strip_prefix('/') {
                after_slash
            } else {
                continue;
            }
        } else {
            continue;
        };

        let matched = if rule.anchored {
            gitignore_glob_match(&rule.pattern, sub_rel)
        } else {
            let basename = sub_rel.rsplit('/').next().unwrap_or(sub_rel);
            segment_glob_match(&rule.pattern, basename)
        };
        if matched {
            ignored = !rule.negated;
        }
    }
    ignored
}

fn gitignore_glob_match(pattern: &str, path: &str) -> bool {
    let p_segs: Vec<&str> = pattern.split('/').collect();
    let t_segs: Vec<&str> = path.split('/').filter(|s| !s.is_empty()).collect();
    if p_segs.is_empty() {
        return t_segs.is_empty();
    }
    let pn = p_segs.len();
    let tn = t_segs.len();
    let trailing_doublestar = p_segs.last() == Some(&"**") && pn > 1;

    // dp[pi][ti] = whether p_segs[pi..] matches t_segs[ti..].
    let mut dp = vec![vec![false; tn + 1]; pn + 1];
    dp[pn][tn] = true;

    for pi in (0..pn).rev() {
        let is_ds = p_segs[pi] == "**";
        for ti in (0..=tn).rev() {
            if is_ds {
                if trailing_doublestar && pi == pn - 1 {
                    // `foo/**` matches everything strictly inside `foo/` (>= 1 segment).
                    dp[pi][ti] = ti < tn;
                } else {
                    let match_zero = dp[pi + 1][ti];
                    let match_more = ti < tn && dp[pi][ti + 1];
                    dp[pi][ti] = match_zero || match_more;
                }
            } else if ti < tn && segment_glob_match(p_segs[pi], t_segs[ti]) {
                dp[pi][ti] = dp[pi + 1][ti + 1];
            }
        }
    }
    dp[0][0]
}

fn segment_glob_match(pattern: &str, text: &str) -> bool {
    let p: Vec<char> = pattern.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut memo: Vec<Vec<Option<bool>>> = vec![vec![None; t.len() + 1]; p.len() + 1];
    seg_match_rec(&p, &t, 0, 0, &mut memo)
}

fn seg_match_rec(
    p: &[char],
    t: &[char],
    pi: usize,
    ti: usize,
    memo: &mut [Vec<Option<bool>>],
) -> bool {
    if let Some(cached) = memo[pi][ti] {
        return cached;
    }
    let ans = if pi == p.len() {
        ti == t.len()
    } else if p[pi] == '*' {
        seg_match_rec(p, t, pi + 1, ti, memo)
            || (ti < t.len() && seg_match_rec(p, t, pi, ti + 1, memo))
    } else if ti == t.len() {
        false
    } else if p[pi] == '?' {
        seg_match_rec(p, t, pi + 1, ti + 1, memo)
    } else if p[pi] == '[' {
        if let Some((matched, next_pi)) = match_char_class(p, pi, t[ti]) {
            matched && seg_match_rec(p, t, next_pi, ti + 1, memo)
        } else {
            t[ti] == '[' && seg_match_rec(p, t, pi + 1, ti + 1, memo)
        }
    } else if p[pi] == '\\' && pi + 1 < p.len() {
        t[ti] == p[pi + 1] && seg_match_rec(p, t, pi + 2, ti + 1, memo)
    } else {
        p[pi] == t[ti] && seg_match_rec(p, t, pi + 1, ti + 1, memo)
    };
    memo[pi][ti] = Some(ans);
    ans
}

fn match_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = start + 1;
    if i >= p.len() {
        return None;
    }
    let negated = p[i] == '!' || p[i] == '^';
    if negated {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        if p[i] == ']' && !first {
            return Some((if negated { !matched } else { matched }, i + 1));
        }
        first = false;
        let lo = if p[i] == '\\' && i + 1 < p.len() {
            i += 1;
            p[i]
        } else {
            p[i]
        };
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let (hi, next_i) = if p[i + 2] == '\\' && i + 3 < p.len() {
                (p[i + 3], i + 4)
            } else {
                (p[i + 2], i + 3)
            };
            if (lo..=hi).contains(&ch) {
                matched = true;
            }
            i = next_i;
        } else {
            if ch == lo {
                matched = true;
            }
            i += 1;
        }
    }
    None
}
