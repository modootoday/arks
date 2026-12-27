//! What the receiving end of a push has, as the push sees it.

use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use std::collections::HashMap;
use std::ops::Deref;

/// The refs of the receiving end, for the names, `--prune`, `--mirror` and the decision on each
/// ref: those of a repository by path, or the receive-pack advertisement of a server.
pub(crate) struct PeerRefs {
    url: String,
    refs: Vec<(String, Oid)>,
    /// For a server that only hands out files: the refs whose own file was asked for, and
    /// whether it is there.
    asked: Option<HashMap<String, bool>>,
}

impl Deref for PeerRefs {
    type Target = [(String, Oid)];

    fn deref(&self) -> &Self::Target {
        &self.refs
    }
}

impl PeerRefs {
    pub fn of(url: &str) -> CliResult<Self> {
        let (refs, plain) = if arks_remote::is_local_remote(url) {
            let repo =
                arks_remote::open_local_remote(url).map_err(|e| CliError::fatal(e.to_string()))?;
            (repo.refs().list_refs("refs/")?, false)
        } else {
            let (refs, plain) = arks_remote::ls_remote_for_push(url)?;
            let below = refs.into_iter().filter(|r| r.name.starts_with("refs/"));
            (below.map(|r| (r.name, r.oid)).collect(), plain)
        };
        Ok(Self {
            url: url.to_string(),
            refs,
            asked: plain.then(HashMap::new),
        })
    }

    /// The listing of a plain server is as old as its last writer, and a push of ours is none: there
    /// the file of each of these refs counts. Another peer has told its refs already.
    pub fn ask(&mut self, names: impl IntoIterator<Item = String>) -> CliResult<()> {
        let Some(asked) = &mut self.asked else {
            return Ok(());
        };
        let mut new = Vec::new();
        for name in names {
            // A second question leaves the answer to the first one alone.
            if !asked.contains_key(&name) {
                asked.insert(name.clone(), false);
                new.push(name);
            }
        }
        for (name, id) in arks_remote::own_files_of_refs(&self.url, &new)? {
            asked.insert(name.clone(), true);
            match self.refs.iter_mut().find(|(n, _)| *n == name) {
                Some(known) => known.1 = id,
                None => self.refs.push((name, id)),
            }
        }
        Ok(())
    }

    /// The same for the refs that `dst` can mean.
    pub fn ask_short(&mut self, dst: &str) -> CliResult<()> {
        if dst.is_empty() || dst.starts_with("refs/") {
            return Ok(());
        }
        self.ask(["heads", "tags"].map(|kind| format!("refs/{kind}/{dst}")))
    }

    /// Can these refs be deleted? As with git, not on a plain server where the branch of `HEAD` has
    /// no file. A ref that has none itself is refused later and alone, but `--dry-run` does not
    /// know that.
    pub fn check_deletions(&self, names: &[&str], dry_run: bool) -> CliResult<()> {
        let Some(asked) = &self.asked else {
            return Ok(());
        };
        let to_delete = |name: &&str| dry_run || asked.get(*name) == Some(&true);
        if !names.iter().any(to_delete) {
            return Ok(());
        }
        match arks_remote::head_branch_without_file(&self.url)? {
            Some(head) => Err(CliError::Exit(
                1,
                format!(
                    "error: cannot delete a ref: '{head}', the branch of HEAD, has no file on the server\nerror: failed to push some refs to '{}'",
                    self.url
                ),
            )),
            None => Ok(()),
        }
    }
}
