//! `--author`, `--committer` and `--grep`: the commits whose header or message fits.
//!
//! Primary doc: <https://git-scm.com/docs/git-log> (§Commit Limiting).

use super::{RegexMode, RevOpts};
use crate::cmd::bre::Bre;
use arks_object::Commit;

pub(crate) fn compile(p: &str, o: &RevOpts) -> Bre {
    match o.regex {
        RegexMode::Fixed => {
            let mut esc = String::new();
            for ch in p.chars() {
                if "\\.[]*^$+?|(){}".contains(ch) {
                    esc.push('\\');
                }
                esc.push(ch);
            }
            Bre::with_mode(&esc, o.icase, false)
        }
        RegexMode::Extended | RegexMode::Perl => Bre::with_mode(p, o.icase, true),
        RegexMode::Basic => Bre::with_mode(p, o.icase, false),
    }
}

/// Header / message filters (`--author`, `--committer`, `--grep`).
pub fn message_filter(o: &RevOpts) -> impl Fn(&Commit) -> bool + '_ {
    let authors: Vec<Bre> = o.authors.iter().map(|p| compile(p, o)).collect();
    let committers: Vec<Bre> = o.committers.iter().map(|p| compile(p, o)).collect();
    let greps: Vec<Bre> = o.greps.iter().map(|p| compile(p, o)).collect();
    move |c: &Commit| {
        let who = |s: &arks_object::Signature| match &o.mailmap {
            Some(names) => {
                let (name, email) = names.map(&s.name, &s.email);
                format!("{name} <{email}>")
            }
            None => format!("{} <{}>", s.name, s.email),
        };
        if !authors.is_empty() {
            let w = who(&c.author);
            if !authors.iter().any(|r| r.is_match(w.as_bytes())) {
                return false;
            }
        }
        if !committers.is_empty() {
            let w = who(&c.committer);
            if !committers.iter().any(|r| r.is_match(w.as_bytes())) {
                return false;
            }
        }
        if greps.is_empty() {
            return true;
        }
        let hit = |r: &Bre| c.message.lines().any(|l| r.is_match(l.as_bytes()));
        let ok = if o.all_match {
            greps.iter().all(hit)
        } else {
            greps.iter().any(hit)
        };
        ok != o.invert_grep
    }
}
