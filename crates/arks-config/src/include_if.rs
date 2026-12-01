//! Conditional config includes (`[includeIf "<condition>"]`).
//!
//! Primary: <https://git-scm.com/docs/git-config#_conditional_includes>.
//! Supports `gitdir:<pattern>`, `gitdir/i:<pattern>`, and `onbranch:<pattern>`.
//! Unknown condition keywords fail closed (evaluate to `false`) without error.

use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// Extract the `<condition>` subsection from an `includeIf` `path` key
/// (normalized as `includeif.<condition>.path` by `parse_config_text`).
pub fn include_if_condition(key: &str) -> Option<&str> {
    let rest = key.strip_prefix("includeif.")?;
    let cond = rest.strip_suffix(".path")?;
    if cond.is_empty() { None } else { Some(cond) }
}

/// Evaluate whether an `[includeIf "<condition>"]` directive applies for
/// `config_file` and optional repository `git_dir`.
///
/// Cite: <https://git-scm.com/docs/git-config#_conditional_includes>.
pub fn include_if_matches(condition: &str, config_file: &Path, git_dir: Option<&Path>) -> bool {
    if let Some(pat) = condition.strip_prefix("gitdir:") {
        return match_gitdir(pat, config_file, git_dir, false);
    }
    if let Some(pat) = condition.strip_prefix("gitdir/i:") {
        return match_gitdir(pat, config_file, git_dir, true);
    }
    if let Some(pat) = condition.strip_prefix("onbranch:") {
        return match_onbranch(pat, git_dir);
    }
    false
}

fn match_gitdir(pattern: &str, config_file: &Path, git_dir: Option<&Path>, icase: bool) -> bool {
    let Some(gd) = git_dir else {
        return false;
    };
    if pattern.is_empty() {
        return false;
    }

    let patterns = expand_gitdir_patterns(pattern, config_file);
    if patterns.is_empty() {
        return false;
    }

    let targets = gitdir_candidates(gd);
    for pat in &patterns {
        for tgt in &targets {
            if wildmatch_path(pat, tgt, icase) {
                return true;
            }
        }
    }
    false
}

fn match_onbranch(pattern: &str, git_dir: Option<&Path>) -> bool {
    let Some(gd) = git_dir else {
        return false;
    };
    let Some(branch) = read_head_branch(gd) else {
        return false;
    };
    let mut pat = pattern.to_string();
    if pat.ends_with('/') {
        pat.push_str("**");
    }
    wildmatch_path(&pat, &branch, false)
}

fn read_head_branch(git_dir: &Path) -> Option<String> {
    let head = fs::read_to_string(git_dir.join("HEAD")).ok()?;
    let line = head.lines().next()?.trim();
    let target = line.strip_prefix("ref:")?.trim();
    let branch = target.strip_prefix("refs/heads/")?;
    if branch.is_empty() {
        None
    } else {
        Some(branch.to_string())
    }
}

fn home_dir() -> Option<PathBuf> {
    env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .filter(|h| !h.is_empty())
        .map(PathBuf::from)
}

fn normalize_slashes(path: &Path) -> String {
    let s = path.to_string_lossy();
    let stripped = s.strip_prefix(r"\\?\").unwrap_or(&s);
    let mut norm = stripped.replace('\\', "/");
    while norm.len() > 1 && norm.ends_with('/') {
        norm.pop();
    }
    norm
}

fn is_windows_drive_path(s: &str) -> bool {
    let b = s.as_bytes();
    b.len() >= 3 && b[0].is_ascii_alphabetic() && b[1] == b':' && (b[2] == b'/' || b[2] == b'\\')
}

fn expand_gitdir_patterns(raw_pattern: &str, config_file: &Path) -> Vec<String> {
    let pat_str = if cfg!(windows) {
        raw_pattern.replace('\\', "/")
    } else {
        raw_pattern.to_string()
    };

    let mut out = Vec::new();
    let push_final = |mut p: String, out: &mut Vec<String>| {
        if p.ends_with('/') {
            p.push_str("**");
        }
        if !out.contains(&p) {
            out.push(p);
        }
    };

    if let Some(rest) = pat_str.strip_prefix("~/") {
        let Some(home) = home_dir() else {
            return out;
        };
        let home_abs = if home.is_relative() {
            env::current_dir().map(|c| c.join(&home)).unwrap_or(home)
        } else {
            home
        };
        let base_raw = normalize_slashes(&home_abs);
        push_final(
            format!("{}/{}", base_raw.trim_end_matches('/'), rest),
            &mut out,
        );
        if let Ok(canon) = fs::canonicalize(&home_abs) {
            let base_canon = normalize_slashes(&canon);
            push_final(
                format!("{}/{}", base_canon.trim_end_matches('/'), rest),
                &mut out,
            );
        }
        return out;
    }

    if let Some(rest) = pat_str.strip_prefix("./") {
        let parent = config_file.parent().unwrap_or_else(|| Path::new("."));
        let parent_abs = if parent.is_relative() {
            env::current_dir()
                .map(|c| c.join(parent))
                .unwrap_or_else(|_| parent.to_path_buf())
        } else {
            parent.to_path_buf()
        };
        let base_raw = normalize_slashes(&parent_abs);
        push_final(
            format!("{}/{}", base_raw.trim_end_matches('/'), rest),
            &mut out,
        );
        if let Ok(canon) = fs::canonicalize(&parent_abs) {
            let base_canon = normalize_slashes(&canon);
            push_final(
                format!("{}/{}", base_canon.trim_end_matches('/'), rest),
                &mut out,
            );
        }
        return out;
    }

    let prefixed = if pat_str.starts_with('/') || is_windows_drive_path(&pat_str) {
        if !pat_str.contains(['*', '?', '[']) {
            let trimmed = pat_str.trim_end_matches('/');
            if let Ok(canon) = fs::canonicalize(trimmed) {
                let mut c = normalize_slashes(&canon);
                if pat_str.ends_with('/') {
                    c.push('/');
                }
                push_final(c, &mut out);
            }
        }
        pat_str
    } else {
        format!("**/{pat_str}")
    };
    push_final(prefixed, &mut out);
    out
}

fn gitdir_candidates(git_dir: &Path) -> Vec<String> {
    let mut out = Vec::new();
    let abs = if git_dir.is_relative() {
        env::current_dir()
            .map(|c| c.join(git_dir))
            .unwrap_or_else(|_| git_dir.to_path_buf())
    } else {
        git_dir.to_path_buf()
    };
    let raw = normalize_slashes(&abs);
    out.push(raw);
    if let Ok(canon) = fs::canonicalize(&abs) {
        let c = normalize_slashes(&canon);
        if !out.contains(&c) {
            out.push(c);
        }
    }
    out
}

/// Polynomial-time Git wildmatch (`WM_PATHNAME` semantics):
/// - `**` as a whole path segment matches zero or more path segments.
/// - `*` matches any sequence of non-`/` characters.
/// - `?` matches any single non-`/` character.
/// - `[...]` / `[!...]` / `[^...]` matches a single non-`/` character class.
/// - `\` escapes the next character (on non-Windows).
pub(crate) fn wildmatch_path(pattern: &str, text: &str, icase: bool) -> bool {
    let pat_owned;
    let txt_owned;
    let (pat, txt) = if icase {
        pat_owned = pattern.to_lowercase();
        txt_owned = text.to_lowercase();
        (pat_owned.as_str(), txt_owned.as_str())
    } else {
        (pattern, text)
    };

    let p_segs: Vec<&str> = pat.split('/').collect();
    let t_segs: Vec<&str> = txt.split('/').collect();
    let tn = t_segs.len();

    // DP over path segments so `**` matches 0..N segments in O(pn * tn).
    let mut prev = vec![false; tn + 1];
    let mut cur = vec![false; tn + 1];
    prev[0] = true;

    for p in &p_segs {
        cur.fill(false);
        if *p == "**" {
            let mut seen = false;
            for j in 0..=tn {
                if prev[j] {
                    seen = true;
                }
                cur[j] = seen;
            }
        } else {
            for j in 1..=tn {
                if prev[j - 1] && match_segment(p, t_segs[j - 1]) {
                    cur[j] = true;
                }
            }
        }
        std::mem::swap(&mut prev, &mut cur);
    }

    prev[tn]
}

fn match_segment(pat: &str, text: &str) -> bool {
    let p: Vec<char> = pat.chars().collect();
    let t: Vec<char> = text.chars().collect();
    let mut pi = 0usize;
    let mut ti = 0usize;
    let mut star_pi: Option<usize> = None;
    let mut star_ti = 0usize;

    while ti < t.len() {
        if pi < p.len() {
            match p[pi] {
                '*' => {
                    star_pi = Some(pi);
                    star_ti = ti;
                    pi += 1;
                    continue;
                }
                '?' => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                '\\' if !cfg!(windows) && pi + 1 < p.len() => {
                    if p[pi + 1] == t[ti] {
                        pi += 2;
                        ti += 1;
                        continue;
                    }
                }
                '[' => {
                    if let Some((matched, next_pi)) = match_char_class(&p, pi + 1, t[ti]) {
                        if matched {
                            pi = next_pi;
                            ti += 1;
                            continue;
                        }
                    } else if t[ti] == '[' {
                        pi += 1;
                        ti += 1;
                        continue;
                    }
                }
                c if c == t[ti] => {
                    pi += 1;
                    ti += 1;
                    continue;
                }
                _ => {}
            }
        }
        if let Some(sp) = star_pi {
            star_ti += 1;
            ti = star_ti;
            pi = sp + 1;
        } else {
            return false;
        }
    }

    while pi < p.len() && p[pi] == '*' {
        pi += 1;
    }
    pi == p.len()
}

fn match_char_class(p: &[char], start: usize, ch: char) -> Option<(bool, usize)> {
    let mut i = start;
    if i >= p.len() {
        return None;
    }
    let negate = p[i] == '!' || p[i] == '^';
    if negate {
        i += 1;
    }
    let mut matched = false;
    let mut first = true;
    while i < p.len() {
        if p[i] == ']' && !first {
            return Some((if negate { !matched } else { matched }, i + 1));
        }
        first = false;
        let c = if p[i] == '\\' && !cfg!(windows) && i + 1 < p.len() {
            i += 1;
            p[i]
        } else {
            p[i]
        };
        if i + 2 < p.len() && p[i + 1] == '-' && p[i + 2] != ']' {
            let end_c = p[i + 2];
            if c <= ch && ch <= end_c {
                matched = true;
            }
            i += 3;
        } else {
            if c == ch {
                matched = true;
            }
            i += 1;
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn extracts_include_if_condition_preserving_case_and_dots() {
        assert_eq!(
            include_if_condition("includeif.gitdir:/tmp/My.Work/.path"),
            Some("gitdir:/tmp/My.Work/")
        );
        assert_eq!(
            include_if_condition("includeif.gitdir/i:~/Work/.path"),
            Some("gitdir/i:~/Work/")
        );
        assert_eq!(
            include_if_condition("includeif.onbranch:feature/.path"),
            Some("onbranch:feature/")
        );
        assert_eq!(include_if_condition("include.path"), None);
        assert_eq!(include_if_condition("includeif..path"), None);
    }

    #[test]
    fn wildmatch_handles_doublestar_star_qmark_and_classes() {
        assert!(wildmatch_path("/work/**", "/work/repo/.git", false));
        assert!(wildmatch_path("/work/**", "/work/.git", false));
        assert!(!wildmatch_path("/work/**", "/other/repo/.git", false));
        assert!(wildmatch_path("**/work/**", "/a/b/work/repo/.git", false));
        assert!(wildmatch_path("**/work/.git", "/a/b/work/.git", false));
        assert!(wildmatch_path("feature/**", "feature/demo", false));
        assert!(wildmatch_path("feature/**", "feature/a/b", false));
        assert!(!wildmatch_path("feature/**", "features/demo", false));
        assert!(wildmatch_path("release/v?", "release/v1", false));
        assert!(!wildmatch_path("release/v?", "release/v10", false));
        assert!(wildmatch_path("release/v[1-3]", "release/v2", false));
        assert!(!wildmatch_path("release/v[!1-3]", "release/v2", false));
        assert!(wildmatch_path("/WORK/**", "/work/repo/.git", true));
        assert!(!wildmatch_path("/WORK/**", "/work/repo/.git", false));
    }

    #[test]
    fn gitdir_relative_and_onbranch_evaluation() {
        let root = tempfile::tempdir().unwrap();
        let work = root.path().join("work/app/.git");
        let other = root.path().join("other/app/.git");
        fs::create_dir_all(&work).unwrap();
        fs::create_dir_all(&other).unwrap();
        fs::write(work.join("HEAD"), "ref: refs/heads/feature/demo\n").unwrap();
        fs::write(other.join("HEAD"), "ref: refs/heads/main\n").unwrap();

        let cfg = root.path().join("work/.gitconfig");
        fs::write(&cfg, "").unwrap();

        let work_slash = format!("{}/", normalize_slashes(&root.path().join("work")));
        assert!(include_if_matches(
            &format!("gitdir:{work_slash}"),
            &cfg,
            Some(&work)
        ));
        assert!(!include_if_matches(
            &format!("gitdir:{work_slash}"),
            &cfg,
            Some(&other)
        ));
        assert!(include_if_matches(
            &format!("gitdir/i:{}", work_slash.to_uppercase()),
            &cfg,
            Some(&work)
        ));
        assert!(include_if_matches("gitdir:./app/", &cfg, Some(&work)));
        assert!(!include_if_matches("gitdir:./app/", &cfg, Some(&other)));
        assert!(include_if_matches("gitdir:work/", &cfg, Some(&work)));
        assert!(include_if_matches("onbranch:feature/", &cfg, Some(&work)));
        assert!(!include_if_matches("onbranch:feature/", &cfg, Some(&other)));
        assert!(!include_if_matches("onbranch:feature/", &cfg, None));
        assert!(!include_if_matches("unknown:foo", &cfg, Some(&work)));
    }
}
