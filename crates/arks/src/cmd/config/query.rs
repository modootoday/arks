//! Config read actions (`--get*`, `--list`, `--get-colorbool`, `--get-urlmatch`) and `--edit`.

use super::loc::{Ent, Loc, common_dir, git_dir};
use super::types::{bool_value, canonical_lookup, parse_key, typed_out, value_matcher};
use super::{Ctx, Out};
use crate::error::{CliError, CliResult};
use std::fs;
use std::io::Write;

fn emit_prefix(out: &mut Vec<u8>, e: &Ent, o: &Out) {
    let term = if o.null { b'\0' } else { b'\t' };
    if o.show_scope {
        out.extend_from_slice(e.scope.as_bytes());
        out.push(term);
    }
    if o.show_origin {
        out.extend_from_slice(e.origin.as_bytes());
        out.push(term);
    }
}

fn flush(buf: &[u8]) -> CliResult<()> {
    let mut so = std::io::stdout().lock();
    so.write_all(buf)?;
    so.flush()?;
    Ok(())
}

pub(super) fn get(
    entries: &[Ent],
    action: &str,
    pos: &[String],
    ctx: &Ctx,
    o: &Out,
    default: Option<&str>,
) -> CliResult<()> {
    let vm = pos.get(1).map(|p| value_matcher(p, ctx.fixed));
    let mut buf = Vec::new();
    let mut hits: Vec<&Ent> = Vec::new();
    if action == "get-regexp" {
        let re = crate::cmd::bre::Bre::with_mode(&pos[0], true, true);
        for e in entries {
            if re.is_match(e.key.as_bytes()) && vm.as_ref().is_none_or(|m| m(e.value.as_deref())) {
                hits.push(e);
            }
        }
    } else {
        // Lookups report every malformed key with status 1.
        let k = parse_key(&pos[0]).map_err(|e| match e {
            CliError::Exit(_, m) => CliError::Exit(1, m),
            other => other,
        })?;
        for e in entries {
            if e.key == k.canon && vm.as_ref().is_none_or(|m| m(e.value.as_deref())) {
                hits.push(e);
            }
        }
        if action == "get" && hits.len() > 1 {
            hits = vec![hits[hits.len() - 1]];
        }
    }
    let eol = if o.null { b'\0' } else { b'\n' };
    for e in &hits {
        emit_prefix(&mut buf, e, o);
        if action == "get-regexp" {
            buf.extend_from_slice(e.key.as_bytes());
            if !o.name_only && (e.value.is_some() || ctx.ty.is_some()) {
                buf.push(if o.null { b'\n' } else { b' ' });
                let v = typed_out(ctx.ty, &e.key, e.value.as_deref(), &e.origin)?;
                buf.extend_from_slice(v.as_bytes());
            }
        } else {
            let v = typed_out(ctx.ty, &e.key, e.value.as_deref(), &e.origin)?;
            buf.extend_from_slice(v.as_bytes());
        }
        buf.push(eol);
    }
    if hits.is_empty() {
        if let Some(d) = default {
            let key = canonical_lookup(&pos[0]);
            let v = typed_out(ctx.ty, &key, Some(d), "command line:")?;
            buf.extend_from_slice(v.as_bytes());
            buf.push(eol);
            return flush(&buf);
        }
        return Err(CliError::silent(1));
    }
    flush(&buf)
}

pub(super) fn list(entries: &[Ent], o: &Out) -> CliResult<()> {
    let mut buf = Vec::new();
    for e in entries {
        emit_prefix(&mut buf, e, o);
        buf.extend_from_slice(e.key.as_bytes());
        if !o.name_only {
            if let Some(v) = &e.value {
                buf.push(if o.null { b'\n' } else { b'=' });
                buf.extend_from_slice(v.as_bytes());
            }
        }
        buf.push(if o.null { b'\0' } else { b'\n' });
    }
    flush(&buf)
}

pub(super) fn colorbool(entries: &[Ent], pos: &[String]) -> CliResult<()> {
    let get = |k: &str| {
        let k = canonical_lookup(k);
        entries
            .iter()
            .rev()
            .find(|e| e.key == k)
            .map(|e| e.value.clone().unwrap_or_else(|| "true".into()))
    };
    let raw = get(&pos[0])
        .or_else(|| get("color.ui"))
        .unwrap_or_else(|| "auto".into());
    // `auto` also needs a capable terminal: an unset or `dumb` TERM means no
    // color even when the caller says stdout is a tty (observed pin 2.39.5).
    let capable_term = std::env::var("TERM").is_ok_and(|t| !t.is_empty() && t != "dumb");
    let tty = capable_term
        && match pos.get(1) {
            Some(v) => bool_value(Some(v)).unwrap_or(false),
            None => stdout_is_tty(),
        };
    let want = match raw.to_ascii_lowercase().as_str() {
        "always" => true,
        "never" => false,
        "auto" => tty,
        // Any other truth value means `auto` (git_config_colorbool).
        other => bool_value(Some(other)).unwrap_or(false) && tty,
    };
    if pos.len() == 2 {
        println!("{want}");
        return Ok(());
    }
    if want {
        Ok(())
    } else {
        Err(CliError::silent(1))
    }
}

fn stdout_is_tty() -> bool {
    use std::io::IsTerminal;
    std::io::stdout().is_terminal()
}

/// urlmatch (git-config `http.<url>.*`): best match per variable.
pub(super) fn get_urlmatch(entries: &[Ent], name: &str, url: &str, ctx: &Ctx) -> CliResult<()> {
    let (section, var) = match name.split_once('.') {
        Some((s, v)) => (s.to_ascii_lowercase(), Some(v.to_ascii_lowercase())),
        None => (name.to_ascii_lowercase(), None),
    };
    let target = UrlParts::parse(url)
        .ok_or_else(|| CliError::fatal("invalid URL scheme name or missing '://' suffix"))?;
    // var -> (score, value)
    let mut best: Vec<(String, (usize, usize), Option<String>)> = Vec::new();
    for e in entries {
        let Some(rest) = e.key.strip_prefix(&format!("{section}.")) else {
            continue;
        };
        let (pattern, v) = match rest.rfind('.') {
            Some(i) => (Some(&rest[..i]), &rest[i + 1..]),
            None => (None, rest),
        };
        if var.as_deref().is_some_and(|w| w != v) {
            continue;
        }
        let score = match pattern {
            None => (0, 0),
            Some(p) => match UrlParts::parse(p).and_then(|pp| pp.matches(&target)) {
                Some(s) => s,
                None => continue,
            },
        };
        match best.iter_mut().find(|(k, _, _)| k == v) {
            Some(slot) => {
                if score >= slot.1 {
                    slot.1 = score;
                    slot.2 = e.value.clone();
                }
            }
            None => best.push((v.to_string(), score, e.value.clone())),
        }
    }
    if best.is_empty() {
        return Err(CliError::silent(1));
    }
    best.sort_by(|a, b| a.0.cmp(&b.0));
    let mut buf = String::new();
    for (v, _, val) in &best {
        let key = format!("{section}.{v}");
        let shown_v = typed_out(ctx.ty, &key, val.as_deref(), "command line:")?;
        if var.is_some() {
            buf.push_str(&shown_v);
        } else {
            buf.push_str(&key);
            if val.is_some() || ctx.ty.is_some() {
                buf.push(' ');
                buf.push_str(&shown_v);
            }
        }
        buf.push('\n');
    }
    print!("{buf}");
    Ok(())
}

struct UrlParts {
    scheme: String,
    user: Option<String>,
    host: String,
    port: Option<String>,
    path: String,
}

impl UrlParts {
    fn parse(u: &str) -> Option<Self> {
        let (scheme, rest) = u.split_once("://")?;
        let (auth, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, "/"),
        };
        let (user, hostport) = match auth.rsplit_once('@') {
            Some((u, h)) => (Some(u.split(':').next().unwrap_or(u).to_string()), h),
            None => (None, auth),
        };
        let (host, port) = match hostport.rsplit_once(':') {
            Some((h, p)) if p.bytes().all(|b| b.is_ascii_digit()) => (h, Some(p.to_string())),
            _ => (hostport, None),
        };
        let scheme = scheme.to_ascii_lowercase();
        let default_port = match scheme.as_str() {
            "http" => Some("80"),
            "https" => Some("443"),
            _ => None,
        };
        let port = port.filter(|p| Some(p.as_str()) != default_port);
        Some(Self {
            scheme,
            user,
            host: host.to_ascii_lowercase(),
            port,
            path: path.to_string(),
        })
    }

    /// (path length, user match) score when `self` (a config pattern) matches `t`.
    fn matches(&self, t: &UrlParts) -> Option<(usize, usize)> {
        if self.scheme != t.scheme || self.port != t.port {
            return None;
        }
        let ph: Vec<&str> = self.host.split('.').collect();
        let th: Vec<&str> = t.host.split('.').collect();
        if ph.len() != th.len() || ph.iter().zip(&th).any(|(p, h)| *p != "*" && p != h) {
            return None;
        }
        if let Some(u) = &self.user {
            if t.user.as_deref() != Some(u.as_str()) {
                return None;
            }
        }
        let pp = self.path.trim_end_matches('/');
        let tp = t.path.as_str();
        let ok = pp.is_empty()
            || tp == pp
            || (tp.starts_with(pp) && tp.as_bytes().get(pp.len()) == Some(&b'/'));
        if !ok {
            return None;
        }
        Some((pp.len() + 1, usize::from(self.user.is_some())))
    }
}

fn editor() -> String {
    if let Ok(e) = std::env::var("GIT_EDITOR") {
        return e;
    }
    let cwd = std::env::current_dir().unwrap_or_default();
    if let Some(e) = arks_config::ConfigSet::load_discovered(&cwd).get("core.editor") {
        return e;
    }
    for v in ["VISUAL", "EDITOR"] {
        if let Ok(e) = std::env::var(v) {
            if !e.is_empty() {
                return e;
            }
        }
    }
    "vi".into()
}

pub(super) fn edit(loc: &Loc) -> CliResult<()> {
    let path = match loc {
        Loc::File { path, .. } => path.clone(),
        Loc::Blob(_) => return Err(CliError::fatal("editing blobs is not supported")),
        Loc::Merged => {
            let gd = git_dir().ok_or_else(|| CliError::fatal("not in a git directory"))?;
            common_dir(&gd).join("config")
        }
    };
    if !path.exists() {
        fs::write(&path, b"")?;
    }
    let ed = editor();
    if ed == ":" {
        return Ok(());
    }
    let st = std::process::Command::new("sh")
        .arg("-c")
        .arg(format!("{ed} \"$@\""))
        .arg(&ed)
        .arg(&path)
        .status()
        .map_err(|e| CliError::fatal(format!("unable to start editor '{ed}': {e}")))?;
    if !st.success() {
        return Err(CliError::fatal(format!(
            "there was a problem with the editor '{ed}'"
        )));
    }
    Ok(())
}
