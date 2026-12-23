//! Credential store, mailmap, column layout, and merge message formatting helpers.

use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_repo::Repository;

/// `~` / `~/` expansion for paths taken from config or the command line.
pub(crate) fn expand_home(p: &str) -> String {
    let home = std::env::var("HOME").unwrap_or_default();
    if p == "~" {
        return home;
    }
    match p.strip_prefix("~/") {
        Some(rest) => format!("{home}/{rest}"),
        None => p.to_string(),
    }
}

/// `git credential-store` actions over `<proto>://<user>:<pass>@<host>[/<path>]` lines.
pub(crate) fn credential_store(
    op: &str,
    desc: &arks_remote::Credential,
    paths: &[std::path::PathBuf],
) -> CliResult<()> {
    let enc = |s: &str| -> String {
        s.bytes()
            .map(|b| {
                if b.is_ascii_alphanumeric() || b"-._~".contains(&b) {
                    (b as char).to_string()
                } else {
                    format!("%{b:02X}")
                }
            })
            .collect()
    };
    let dec = |s: &str| -> String {
        let b = s.as_bytes();
        let mut out = Vec::new();
        let mut i = 0;
        while i < b.len() {
            if b[i] == b'%'
                && i + 2 < b.len()
                && let Ok(v) = u8::from_str_radix(&s[i + 1..i + 3], 16)
            {
                out.push(v);
                i += 3;
                continue;
            }
            out.push(b[i]);
            i += 1;
        }
        String::from_utf8_lossy(&out).into_owned()
    };
    // (protocol, user, pass, host, path)
    let parse = |line: &str| -> Option<(String, String, String, String, String)> {
        let (proto, rest) = line.split_once("://")?;
        let (auth, hostpath) = rest.rsplit_once('@')?;
        let (user, pass) = auth.split_once(':')?;
        let (host, path) = match hostpath.split_once('/') {
            Some((h, p)) => (h.to_string(), p.to_string()),
            None => (hostpath.to_string(), String::new()),
        };
        Some((proto.to_string(), dec(user), dec(pass), host, dec(&path)))
    };
    let proto = desc.protocol.clone().unwrap_or_default();
    let host = desc.host.clone().unwrap_or_default();
    let want_path = desc.path.clone().unwrap_or_default();
    let matches = |e: &(String, String, String, String, String)| {
        e.0 == proto
            && e.3 == host
            && (e.4.is_empty() || e.4 == want_path)
            && desc.username.as_deref().is_none_or(|u| u == e.1)
    };
    match op {
        "get" => {
            for p in paths {
                let Ok(text) = std::fs::read_to_string(p) else {
                    continue;
                };
                if let Some(e) = text.lines().filter_map(parse).find(|e| matches(e)) {
                    println!("username={}", e.1);
                    println!("password={}", e.2);
                    return Ok(());
                }
            }
            Ok(())
        }
        "store" | "erase" => {
            if op == "store"
                && (desc.username.is_none() || desc.password.is_none() || proto.is_empty())
            {
                return Ok(());
            }
            // erase never creates a credential file.
            if op == "erase" && !paths.iter().any(|p| p.exists()) {
                return Ok(());
            }
            let target = paths
                .iter()
                .find(|p| p.exists())
                .unwrap_or(&paths[0])
                .clone();
            let text = std::fs::read_to_string(&target).unwrap_or_default();
            let mut lines: Vec<String> = text
                .lines()
                .filter(|l| !parse(l).is_some_and(|e| matches(&e)))
                .map(str::to_string)
                .collect();
            if op == "store" {
                let mut line = format!(
                    "{proto}://{}:{}@{host}",
                    enc(desc.username.as_deref().unwrap_or("")),
                    enc(desc.password.as_deref().unwrap_or(""))
                );
                if !want_path.is_empty() {
                    line.push('/');
                    line.push_str(&enc(&want_path).replace("%2F", "/"));
                }
                lines.insert(0, line);
            }
            let mut out = lines.join("\n");
            if !out.is_empty() {
                out.push('\n');
            }
            if let Some(parent) = target.parent()
                && !parent.as_os_str().is_empty()
            {
                std::fs::create_dir_all(parent)?;
            }
            std::fs::write(&target, out)?;
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                let _ = std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o600));
            }
            Ok(())
        }
        // Unknown actions are ignored, as the credential helper protocol requires.
        _ => Ok(()),
    }
}

/// `(proper name, proper email, commit name, commit email)`.
type MailmapRule = (Option<String>, String, Option<String>, Option<String>);

/// gitmailmap(5) rules from `.mailmap`, `mailmap.file` and `mailmap.blob`.
pub(crate) struct Mailmap {
    /// (old name, old email lowercase, new name, new email)
    rules: Vec<MailmapRule>,
}

impl Mailmap {
    pub(crate) fn load(repo: &Repository) -> Self {
        let mut texts: Vec<String> = Vec::new();
        let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
        if let Ok(wt) = crate::util::work_tree(repo) {
            if let Ok(t) = std::fs::read_to_string(wt.join(".mailmap")) {
                texts.push(t);
            }
        } else if let Some(t) = cfg
            .get("mailmap.blob")
            .or_else(|| Some("HEAD:.mailmap".into()))
            .and_then(|b| crate::cmd::shared::resolve_rev(repo, &b).ok())
            .and_then(|o| repo.get_object(&o).ok())
            .map(|o| String::from_utf8_lossy(&o.payload).into_owned())
        {
            texts.push(t);
        }
        if let Some(b) = cfg
            .get("mailmap.blob")
            .filter(|_| crate::util::work_tree(repo).is_ok())
            && let Some(t) = crate::cmd::shared::resolve_rev(repo, &b)
                .ok()
                .and_then(|o| repo.get_object(&o).ok())
        {
            texts.push(String::from_utf8_lossy(&t.payload).into_owned());
        }
        if let Some(f) = cfg.get("mailmap.file")
            && let Ok(t) = std::fs::read_to_string(expand_home(&f))
        {
            texts.push(t);
        }
        let mut rules = Vec::new();
        for text in texts {
            for line in text.lines() {
                let line = line.split('#').next().unwrap_or("");
                let mut parts = Vec::new();
                let mut rest = line;
                while let Some(lt) = rest.find('<') {
                    let Some(gt) = rest[lt..].find('>') else {
                        break;
                    };
                    let name = rest[..lt].trim();
                    let email = &rest[lt + 1..lt + gt];
                    parts.push((
                        (!name.is_empty()).then(|| name.to_string()),
                        email.to_string(),
                    ));
                    rest = &rest[lt + gt + 1..];
                }
                match parts.as_slice() {
                    [(name, email)] => rules.push((None, email.to_lowercase(), name.clone(), None)),
                    [(new_name, new_email), (old_name, old_email)] => rules.push((
                        old_name.clone(),
                        old_email.to_lowercase(),
                        new_name.clone(),
                        Some(new_email.clone()),
                    )),
                    _ => {}
                }
            }
        }
        Self { rules }
    }

    /// Map one `Name <email>` contact (fatal when unparsable).
    pub(crate) fn check(&self, contact: &str) -> CliResult<String> {
        let (name, email) = match (contact.find('<'), contact.rfind('>')) {
            (Some(a), Some(b)) if b > a => (contact[..a].trim().to_string(), &contact[a + 1..b]),
            _ => {
                return Err(CliError::fatal(format!(
                    "unable to parse contact: {contact}"
                )));
            }
        };
        let le = email.to_lowercase();
        // A rule with an old name is more specific; later rules win.
        let hit = self
            .rules
            .iter()
            .rev()
            .find(|r| {
                r.1 == le
                    && r.0
                        .as_deref()
                        .is_some_and(|n| n.eq_ignore_ascii_case(&name))
            })
            .or_else(|| self.rules.iter().rev().find(|r| r.1 == le && r.0.is_none()));
        let (n, e) = match hit {
            Some((_, _, nn, ne)) => (
                nn.clone().unwrap_or_else(|| name.clone()),
                ne.clone().unwrap_or_else(|| email.to_string()),
            ),
            None => (name.clone(), email.to_string()),
        };
        Ok(if n.is_empty() {
            format!("<{e}>")
        } else {
            format!("{n} <{e}>")
        })
    }
}

/// `column` options independent of the layout.
pub(crate) struct ColumnOpts {
    pub width: Option<usize>,
    pub indent: String,
    pub nl: Option<String>,
    pub padding: i64,
}

impl Default for ColumnOpts {
    fn default() -> Self {
        Self {
            width: None,
            indent: String::new(),
            nl: None,
            padding: 1,
        }
    }
}

/// `column.ui`-style layout: enable (always/never/auto), column|row|plain, dense.
#[derive(Default, Clone, Copy)]
pub(crate) struct ColumnLayout {
    pub enabled: Option<bool>,
    pub row: bool,
    pub plain: bool,
    pub dense: bool,
}

impl ColumnLayout {
    /// Apply a comma/space separated mode list; the bad token on error.
    pub(crate) fn apply(&mut self, spec: &str) -> Result<(), String> {
        for tok in spec.split([',', ' ']).filter(|t| !t.is_empty()) {
            let (neg, t) = match tok.strip_prefix("no") {
                Some(r) if r == "dense" => (true, r),
                _ => (false, tok),
            };
            match t {
                "always" => self.enabled = Some(true),
                "never" => self.enabled = Some(false),
                "auto" => self.enabled = Some(false),
                "column" => {
                    self.row = false;
                    self.plain = false;
                    self.enabled.get_or_insert(true);
                }
                "row" => {
                    self.row = true;
                    self.plain = false;
                    self.enabled.get_or_insert(true);
                }
                "plain" => {
                    self.plain = true;
                    self.enabled.get_or_insert(true);
                }
                "dense" => self.dense = !neg,
                _ => return Err(tok.to_string()),
            }
        }
        Ok(())
    }

    /// `--raw-mode` bits (COL_ENABLED 0x10, layout mask 0x0F: column 0,
    /// row 1, plain 15; COL_DENSE 0x20).
    pub(crate) fn from_raw(r: u32) -> Self {
        let layout = r & 0x0f;
        Self {
            enabled: Some(r & 0x10 != 0 || r & 0x30 == 0x30),
            row: layout == 1,
            plain: layout == 15,
            dense: r & 0x20 != 0,
        }
    }
}

/// Render `items` like git's `print_columns` (column.c `display_table`):
/// cols = (width - indent) / (longest + padding), rows = ceil(n / cols);
/// `dense` shrinks rows while the per-column widths still fit; cells are
/// padded against the initial uniform width.
pub(crate) fn render_columns(items: &[&str], l: &ColumnLayout, o: &ColumnOpts) -> String {
    let nl = o.nl.clone().unwrap_or_else(|| "\n".into());
    let mut out = String::new();
    if items.is_empty() {
        return out;
    }
    if !l.enabled.unwrap_or(false) || l.plain {
        for it in items {
            out.push_str(&o.indent);
            out.push_str(it);
            out.push_str(&nl);
        }
        return out;
    }
    let width = o
        .width
        .or_else(|| std::env::var("COLUMNS").ok().and_then(|c| c.parse().ok()))
        .unwrap_or(80) as i64;
    let pad = o.padding;
    let n = items.len();
    let lens: Vec<i64> = items.iter().map(|s| s.chars().count() as i64).collect();
    let indent_len = o.indent.chars().count() as i64;
    let initial = lens.iter().copied().max().unwrap_or(0) + pad;
    let mut cols = if initial > 0 {
        ((width - indent_len) / initial).max(1) as usize
    } else {
        1
    };
    let mut rows = n.div_ceil(cols);
    let lin = |x: usize, y: usize, rows: usize, cols: usize| {
        if l.row { y * cols + x } else { x * rows + y }
    };
    // Index of the longest cell per column.
    let col_widths = |rows: usize, cols: usize| -> Vec<usize> {
        (0..cols)
            .map(|x| {
                let mut best = lin(x, 0, rows, cols);
                for y in 0..rows {
                    let i = lin(x, y, rows, cols);
                    if i < n && best < n && lens[best] < lens[i] {
                        best = i;
                    }
                }
                best
            })
            .collect()
    };
    let mut widths: Option<Vec<usize>> = None;
    if l.dense {
        while rows > 1 {
            let (r0, c0) = (rows, cols);
            rows -= 1;
            cols = n.div_ceil(rows);
            let w = col_widths(rows, cols);
            let total: i64 = indent_len
                + w.iter()
                    .map(|&i| lens.get(i).copied().unwrap_or(0) + pad)
                    .sum::<i64>();
            if total > width {
                rows = r0;
                cols = c0;
                break;
            }
        }
        widths = Some(col_widths(rows, cols));
    }
    'rows: for y in 0..rows {
        for x in 0..cols {
            let i = lin(x, y, rows, cols);
            if i >= n {
                break;
            }
            let mut len = lens[i];
            if let Some(w) = &widths {
                let cw = lens.get(w[x]).copied().unwrap_or(0);
                if cw < initial {
                    len += initial - cw;
                    len -= pad;
                }
            }
            let newline = if l.row {
                x == cols - 1 || i == n - 1
            } else {
                i + rows >= n
            };
            if x == 0 {
                out.push_str(&o.indent);
            }
            out.push_str(items[i]);
            if newline {
                out.push_str(&nl);
                continue 'rows;
            }
            out.push_str(&" ".repeat((initial - len).max(0) as usize));
        }
    }
    out
}

/// `fmt-merge-msg`: FETCH_HEAD lines → message (`Merge branch 'x' [of <url>] [into <dst>]`
/// plus an optional shortlog with `# By` / `# Via` credit lines).
/// Behaviour derived from observed stock git output (see family-plumbing corpus).
pub(crate) fn fmt_merge_msg(
    repo: &Repository,
    input: &str,
    message: Option<&str>,
    into: Option<&str>,
    log: Option<usize>,
) -> CliResult<String> {
    #[derive(Clone, Copy, PartialEq)]
    enum Kind {
        Branch,
        Rtb,
        Tag,
        Commit,
        Raw,
    }
    struct Entry {
        oid: Oid,
        kind: Kind,
        /// Name after the kind prefix, as written (quotes kept).
        name: String,
        /// Source after ` of `; for `Raw` the whole description.
        src: String,
    }
    let head = repo.head_oid().ok();
    let mut entries: Vec<Entry> = Vec::new();
    for (n, line) in input.lines().enumerate() {
        let bad = || CliError::fatal(format!("error in line {}: {line}", n + 1));
        let mut f = line.splitn(3, '\t');
        let (Some(hex), Some(flag), Some(desc)) = (f.next(), f.next(), f.next()) else {
            return Err(bad());
        };
        let oid = Oid::from_hex(hex).map_err(|_| bad())?;
        match flag {
            "" => {}
            "not-for-merge" => continue,
            _ => return Err(bad()),
        }
        let Some((what, src)) = desc.rsplit_once(" of ") else {
            entries.push(Entry {
                oid,
                kind: Kind::Raw,
                name: desc.to_string(),
                src: desc.to_string(),
            });
            continue;
        };
        let (kind, name) = if let Some(n) = what.strip_prefix("branch ") {
            (Kind::Branch, n)
        } else if let Some(n) = what.strip_prefix("remote-tracking branch ") {
            (Kind::Rtb, n)
        } else if let Some(n) = what.strip_prefix("tag ") {
            (Kind::Tag, n)
        } else {
            (Kind::Commit, what)
        };
        entries.push(Entry {
            oid,
            kind,
            name: name.to_string(),
            src: src.to_string(),
        });
    }
    // Drop strict ancestors of HEAD and parents reachable from another parent.
    let is_anc = |a: &Oid, b: &Oid| crate::cmd::shared::is_ancestor(repo, a, b).unwrap_or(false);
    let keep: Vec<bool> = entries
        .iter()
        .enumerate()
        .map(|(i, e)| {
            let in_head = head
                .as_ref()
                .is_some_and(|h| *h != e.oid && is_anc(&e.oid, h));
            let in_other = entries
                .iter()
                .enumerate()
                .any(|(j, p)| j != i && p.oid != e.oid && is_anc(&e.oid, &p.oid));
            !in_head && !in_other
        })
        .collect();
    let kept: Vec<&Entry> = entries
        .iter()
        .zip(&keep)
        .filter(|(_, k)| **k)
        .map(|(e, _)| e)
        .collect();
    let mut out = String::new();
    if let Some(m) = message {
        out.push_str(m);
        if !m.ends_with('\n') {
            out.push('\n');
        }
    }
    if kept.is_empty() {
        return Ok(out);
    }
    if message.is_none() {
        // Group by source in order of first appearance.
        let mut groups: Vec<&str> = Vec::new();
        for e in &kept {
            if !groups.contains(&e.src.as_str()) {
                groups.push(&e.src);
            }
        }
        let join = |one: &str, many: &str, names: &[&str]| -> String {
            match names {
                [n] => format!("{one} {n}"),
                [rest @ .., last] => format!("{many} {} and {last}", rest.join(", ")),
                [] => String::new(),
            }
        };
        let mut parts = Vec::new();
        for src in &groups {
            let names = |k: Kind| -> Vec<&str> {
                kept.iter()
                    .filter(|e| e.kind == k && e.src == *src)
                    .map(|e| e.name.as_str())
                    .collect()
            };
            let mut sub = Vec::new();
            // The source itself stands for its HEAD; alone it needs no name.
            if !names(Kind::Raw).is_empty() {
                sub.push("HEAD".to_string());
            }
            for (k, one, many) in [
                (Kind::Branch, "branch", "branches"),
                (
                    Kind::Rtb,
                    "remote-tracking branch",
                    "remote-tracking branches",
                ),
                (Kind::Tag, "tag", "tags"),
                (Kind::Commit, "commit", "commits"),
            ] {
                let n = names(k);
                if !n.is_empty() {
                    sub.push(join(one, many, &n));
                }
            }
            if sub == ["HEAD"] {
                parts.push((*src).to_string());
                continue;
            }
            let mut p = sub.join(", ");
            if *src != "." {
                p.push_str(&format!(" of {src}"));
            }
            parts.push(p);
        }
        out.push_str("Merge ");
        out.push_str(&parts.join("; "));
        let dest = match into {
            Some(i) => i.to_string(),
            None => match repo.head_target() {
                Ok(arks_refs::RefTarget::Symbolic(t)) => t
                    .strip_prefix("refs/heads/")
                    .map(str::to_string)
                    .unwrap_or(t),
                _ => "HEAD".to_string(),
            },
        };
        let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
        let suppress = cfg.get_all("merge.suppressdest");
        let suppressed = if suppress.is_empty() {
            dest == "main" || dest == "master"
        } else {
            suppress.contains(&dest)
        };
        if !suppressed {
            out.push_str(&format!(" into {dest}"));
        }
        out.push('\n');
    }
    let Some(limit) = log else {
        return Ok(out);
    };
    let limit = limit.max(1);
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
    let comment = cfg
        .get("core.commentchar")
        .and_then(|c| c.chars().next())
        .unwrap_or('#');
    let me_author = crate::cmd::shared::commit_signature().ok().map(|s| s.name);
    let me_committer = crate::cmd::shared::committer_signature()
        .ok()
        .map(|s| s.name);
    for e in &kept {
        let label = match e.kind {
            Kind::Raw => e.src.clone(),
            Kind::Branch | Kind::Rtb if e.src == "." => e.name.trim_matches('\'').to_string(),
            Kind::Branch | Kind::Rtb => format!("{} of {}", e.name, e.src),
            Kind::Tag if e.src == "." => format!("tag {}", e.name),
            Kind::Tag => format!("tag {} of {}", e.name, e.src),
            Kind::Commit => e.src.clone(),
        };
        // Walk commits not reachable from HEAD, newest first.
        let mut seen = std::collections::HashSet::new();
        let mut stack = vec![e.oid];
        let mut commits: Vec<(i64, arks_object::Commit)> = Vec::new();
        while let Some(c) = stack.pop() {
            if !seen.insert(c) || head.as_ref().is_some_and(|h| is_anc(&c, h)) {
                continue;
            }
            let Ok(obj) = repo.get_object(&c) else {
                continue;
            };
            let Ok(cm) = arks_object::Commit::decode(&obj.payload) else {
                continue;
            };
            stack.extend(cm.parents.iter().copied());
            commits.push((cm.committer.timestamp, cm));
        }
        commits.sort_by_key(|c| std::cmp::Reverse(c.0));
        // Credits: authors of listed commits; committers of merges and of the tip.
        let mut authors: Vec<(String, usize)> = Vec::new();
        let mut committers: Vec<(String, usize)> = Vec::new();
        let bump = |list: &mut Vec<(String, usize)>, name: &str| match list
            .iter_mut()
            .find(|(n, _)| n == name)
        {
            Some(p) => p.1 += 1,
            None => list.push((name.to_string(), 1)),
        };
        let mut subjects = Vec::new();
        for (_, cm) in &commits {
            if cm.parents.len() > 1 {
                bump(&mut committers, &cm.committer.name);
                continue;
            }
            if subjects.is_empty() {
                bump(&mut committers, &cm.committer.name);
            }
            bump(&mut authors, &cm.author.name);
            subjects.push(cm.message.lines().next().unwrap_or("").to_string());
        }
        out.push('\n');
        for (label_word, mut people, me) in [
            ("By", authors, &me_author),
            ("Via", committers, &me_committer),
        ] {
            if people.is_empty()
                || (people.len() == 1 && me.as_deref() == Some(people[0].0.as_str()))
            {
                continue;
            }
            people.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
            let text = match people.as_slice() {
                [(n, _)] => n.clone(),
                [(a, x), (b, y)] => format!("{a} ({x}) and {b} ({y})"),
                [(a, x), ..] => format!("{a} ({x}) and others"),
                [] => String::new(),
            };
            out.push_str(&format!("{comment} {label_word} {text}\n"));
        }
        let total = subjects.len();
        if total > limit {
            out.push_str(&format!("* {label}: ({total} commits)\n"));
        } else {
            out.push_str(&format!("* {label}:\n"));
        }
        for s in subjects.iter().take(limit) {
            out.push_str(&format!("  {s}\n"));
        }
        if total > limit {
            out.push_str("  ...\n");
        }
    }
    Ok(out)
}
