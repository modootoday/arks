//! The refs that `fetch`, `push` and `clone` move for a remote, each with an entry in its log.
//! The same for every kind of remote.
//!
//! An entry of `fetch` begins with the words of the command, or with `GIT_REFLOG_ACTION`, and
//! then says what became of the ref.
//!
//! Cite: git-reflog(1), <https://git-scm.com/docs/git-reflog>; `GIT_REFLOG_ACTION` in git(1),
//! <https://git-scm.com/docs/git>; the words are those of git 2.56.1.

use crate::cmd::opt_parse::Parsed;
use crate::cmd::shared::committer_signature;
use crate::error::{CliError, CliResult};
use crate::reflog::kept::KeptLogs;
use crate::reflog::{append_line, append_reflog, log_line, log_path_for_ref};
use arks_object::Signature;
use arks_oid::Oid;
use arks_refs::{RefTarget, RefsError};
use arks_remote::MoveRef;
use arks_repo::Repository;
use std::rc::Rc;

/// What the entries of a fetch begin with.
#[derive(Clone)]
pub(crate) enum Action {
    /// The words of `fetch` itself. With several remotes each has words of its own.
    Fetch(String),
    /// The words of a command that fetches, or of `GIT_REFLOG_ACTION`.
    Given(String),
}

impl Action {
    pub(crate) fn fetch(args: &[String]) -> Self {
        let words = args.iter().map(|word| without_user(word));
        let words = std::iter::once("fetch".into()).chain(words);
        Self::from_env(Self::Fetch(words.collect::<Vec<_>>().join(" ")))
    }

    pub(crate) fn pull(args: &[String]) -> Self {
        let words = std::iter::once("pull").chain(args.iter().map(String::as_str));
        Self::from_env(Self::Given(words.collect::<Vec<_>>().join(" ")))
    }

    fn from_env(own: Self) -> Self {
        let given = std::env::var_os("GIT_REFLOG_ACTION");
        given.map_or(own, |text| Self::Given(text.to_string_lossy().into_owned()))
    }

    /// The words for `remote`. `among` holds the options when it is one of several remotes.
    pub(crate) fn words(&self, remote: &str, among: Option<&Parsed>) -> String {
        match (self, among) {
            (Self::Fetch(_), Some(options)) => one_of_several(remote, options),
            (Self::Fetch(words) | Self::Given(words), _) => words.clone(),
        }
    }
}

/// The command that git runs for one of several remotes.
fn one_of_several(remote: &str, p: &Parsed) -> String {
    let mut words = vec!["fetch --append --no-auto-gc --no-write-commit-graph"];
    let mut add = |on: bool, word| words.extend(on.then_some(word));
    add(p.flag("prune") == Some(true), "--prune");
    add(p.flag("prune") == Some(false), "--no-prune");
    add(p.flag("prune-tags") == Some(true), "--prune-tags");
    add(p.flag("prune-tags") == Some(false), "--no-prune-tags");
    add(p.on("update-head-ok"), "--update-head-ok");
    add(p.on("force"), "--force");
    add(p.on("keep"), "--keep");
    let submodules = p.opts().rev().find(|o| o.0 == "recurse-submodules");
    match submodules {
        Some((_, None, false)) => add(true, "--recurse-submodules"),
        Some((_, Some("on-demand"), false)) => add(true, "--recurse-submodules=on-demand"),
        Some((_, Some("no"), _) | (_, _, true)) => add(true, "--no-recurse-submodules"),
        _ => add(p.on("porcelain"), "--no-recurse-submodules"),
    }
    add(!p.on("-n") && p.flag("tags") == Some(true), "--tags");
    add(p.on("-n") || p.flag("tags") == Some(false), "--no-tags");
    let quiet = p.opts().rev().find(|o| ["quiet", "verbose"].contains(&o.0));
    match quiet {
        Some(("quiet", _, false)) => add(true, "-q"),
        _ => (0..p.count("verbose")).for_each(|_| add(true, "-v")),
    }
    add(p.on("ipv4"), "--ipv4");
    add(p.on("ipv6"), "--ipv6");
    add(
        p.flag("write-fetch-head") == Some(false),
        "--no-write-fetch-head",
    );
    add(p.on("porcelain"), "--porcelain");
    words.push(remote);
    words.join(" ")
}

/// `word` without the user and the password when it is a URL.
pub(crate) fn without_user(word: &str) -> String {
    let parts = word.split_once("://");
    let parts = parts.filter(|(scheme, _)| scheme.bytes().all(|b| b.is_ascii_alphanumeric()));
    if let Some((scheme, rest)) = parts {
        let (host, path) = rest.split_at(rest.find('/').unwrap_or(rest.len()));
        if let Some((_, host)) = host.rsplit_once('@') {
            return format!("{scheme}://{host}{path}");
        }
    }
    word.into()
}

/// Moves refs with an entry in their logs.
pub(crate) struct Mover {
    /// A repository of its own for the logs, for the time in which the ref is locked.
    logs: Repository,
    kept: KeptLogs,
    /// Without a name and an address for the committer there is no entry.
    who: Option<Signature>,
}

impl Mover {
    pub(crate) fn new(repo: &Repository) -> CliResult<Self> {
        Ok(Self {
            logs: Repository::open(repo.git_dir()).map_err(|e| CliError::Msg(e.to_string()))?,
            kept: KeptLogs::of(repo)?,
            who: committer_signature().ok(),
        })
    }

    /// Move `name` to `to`, with the entry `message`. The entry comes first, and without it the
    /// ref stays. A ref that is there already gets none.
    pub(crate) fn move_ref(
        &self,
        repo: &mut Repository,
        name: &str,
        to: &Oid,
        message: &str,
    ) -> CliResult<()> {
        if repo.refs().resolve(name).ok().as_ref() == Some(to) {
            return Ok(());
        }
        let kept = self.kept.takes(repo, name);
        let who = self.who.as_ref().filter(|_| kept);
        let message: Vec<&str> = message.split_ascii_whitespace().collect();
        let message = message.join(" ");
        let mut why = None;
        let entry = |before: Option<&RefTarget>| {
            let old = match before {
                Some(RefTarget::Direct(old)) => Some(old),
                _ => None,
            };
            let Some(who) = who else { return Ok(()) };
            let line = log_line(old, to, who, &message);
            arks_refs::remove_empty_directories(&log_path_for_ref(&self.logs, name));
            append_line(&self.logs, name, &line).map_err(|e| {
                why = Some(e.to_string());
                RefsError::Io(String::new())
            })
        };
        let moved = repo.refs_mut().update_with(name, to, None, entry);
        moved.map_err(|e| match why {
            Some(why) => CliError::Msg(format!("cannot update the ref '{name}': {why}")),
            None => e.into(),
        })
    }

    /// The same for a ref that was fetched from `source`.
    fn fetched(
        &self,
        repo: &mut Repository,
        action: &str,
        (source, name): (&str, &str),
        to: &Oid,
    ) -> CliResult<()> {
        let what = match repo.refs().resolve(name).ok() {
            Some(old) if old == *to => return Ok(()),
            None if source.starts_with("refs/tags/") => "storing tag",
            None if source.starts_with("refs/heads/") => "storing head",
            None => "storing ref",
            Some(_) if name.starts_with("refs/tags/") => "updating tag",
            Some(old) if follows(repo, &old, to) => "fast-forward",
            Some(_) => "forced-update",
        };
        self.move_ref(repo, name, to, &format!("{action}: {what}"))
    }
}

fn follows(repo: &Repository, old: &Oid, new: &Oid) -> bool {
    arks_repo::merge_bases(repo, old, new).is_ok_and(|bases| bases.contains(old))
}

/// How a fetch into `repo` moves a ref: from the ref of the remote, to the own one.
pub(crate) fn mover(repo: &Repository, action: String) -> CliResult<MoveRef> {
    let mover = Mover::new(repo)?;
    Ok(MoveRef::new(Rc::new(move |repo, source, name, to| {
        let moved = mover.fetched(repo, &action, (source, name), to);
        moved.map_err(|e| e.to_string())
    })))
}

/// The entries of a new clone: for `HEAD`, its branch, and the branch that the remote has.
pub(crate) fn log_clone(repo: &Repository, origin: &str, url: &str) {
    let Ok(kept) = KeptLogs::of(repo) else { return };
    let message = format!("clone: from {}", without_user(url));
    let branch = match repo.head_target() {
        Ok(RefTarget::Symbolic(name)) => Some(name),
        _ => None,
    };
    let remote = format!("refs/remotes/{origin}/HEAD");
    for name in branch.iter().map(String::as_str).chain(["HEAD", &remote]) {
        if kept.takes(repo, name)
            && let Ok(oid) = repo.refs().resolve(name)
        {
            let _ = append_reflog(repo, name, None, &oid, &message);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_address_loses_its_user() {
        for (word, shown) in [
            ("https://joe:x@host/r.git", "https://host/r.git"),
            ("https://joe@host", "https://host"),
            ("https://host/a@b", "https://host/a@b"),
            ("git@host:r.git", "git@host:r.git"),
            (
                "--server-option=http://j:x@h/r",
                "--server-option=http://j:x@h/r",
            ),
        ] {
            assert_eq!(without_user(word), shown);
        }
    }
}
