//! `arks http-push <url> <ref>`: push one ref to a server over http.
//!
//! Cite: <https://git-scm.com/docs/git-http-push>. Only the plain form is there: one local ref,
//! which goes to the ref of the same name when that is a fast-forward or new, on a server with
//! WebDAV locks. Everything else ends with an error before anything is sent.

use crate::cmd::push_peer::PeerRefs;
use crate::cmd::shared::is_ancestor;
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_oid::Oid;
use arks_repo::Repository;

const USE_PUSH: &str = "use `arks push`";

/// `arks http-push [-v] <url> <ref>`.
pub fn cmd_http_push(args: &[String]) -> CliResult<()> {
    let mut words = Vec::new();
    for a in args {
        match a.as_str() {
            "-v" | "--verbose" => {}
            _ if a.starts_with('-') => {
                return Err(CliError::fatal(format!(
                    "http-push does not support {a}; {USE_PUSH}"
                )));
            }
            _ => words.push(a.as_str()),
        }
    }
    let (url, name) = match words[..] {
        [] => {
            return Err(CliError::Exit(
                129,
                "usage: git http-push <remote-url> <ref>".into(),
            ));
        }
        [url, name] => (url, name),
        _ => {
            return Err(CliError::fatal(format!(
                "http-push supports exactly one ref; {USE_PUSH}"
            )));
        }
    };
    let scheme = url.split_once("://").map(|(s, _)| s.to_ascii_lowercase());
    if !matches!(scheme.as_deref(), Some("http" | "https")) {
        return Err(CliError::fatal("http-push needs an http or https address"));
    }
    let refname = match name.strip_prefix("refs/") {
        Some(_) => name.to_string(),
        None => format!("refs/heads/{name}"),
    };
    let repo = open_repo()?;
    // `HEAD`, `+main`, `main:new` and `main~1` are no names of branches.
    let Ok(new_oid) = repo.refs().resolve(&refname) else {
        return Err(CliError::fatal(format!(
            "http-push supports only a branch or the full name of a ref, not '{name}'; {USE_PUSH}"
        )));
    };
    let Some(lock) = arks_remote::ListingLock::take(url)? else {
        return Err(CliError::Exit(
            1,
            "error: cannot lock existing info/refs".into(),
        ));
    };
    let end = send(&repo, url, &refname, new_oid);
    lock.release();
    end?;
    println!("ok {refname}");
    Ok(())
}

fn send(repo: &Repository, url: &str, refname: &str, new_oid: Oid) -> CliResult<()> {
    let mut seen = PeerRefs::of(url)?;
    seen.ask([refname.to_string()])?;
    let old = seen.iter().find(|(n, _)| *n == refname).map(|(_, id)| *id);
    if let Some(old) = old
        && !is_ancestor(repo, &old, &new_oid)?
    {
        return Err(CliError::Exit(
            254,
            format!(
                "error: remote '{refname}' is not an ancestor of\n local '{refname}'.\n \
                 Maybe you are not up-to-date and need to pull first?"
            ),
        ));
    }
    let updates = [arks_remote::PushUpdate {
        refname: refname.to_string(),
        new_oid,
        expected_old: None,
    }];
    let opts = arks_remote::PushOptions {
        seen: Some(seen.to_vec()),
        ..Default::default()
    };
    arks_remote::push_http_with(repo, url, &updates, &opts)
        .map_err(|e| CliError::Msg(e.to_string()))
}
