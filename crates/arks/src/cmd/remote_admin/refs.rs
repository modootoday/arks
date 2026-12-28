//! The refs that follow a remote, when the remote gets another name or goes.

use super::known::remote_names;
use crate::cmd::delete_ref::{delete_renamed_ref, delete_stale_refs};
use crate::cmd::remote_local::{Refspec, parse_refspec};
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::collections::BTreeSet;
use std::fs;

/// The refs below `refs/remotes/<old>/` that get names below `refs/remotes/<new>/`.
#[derive(Default)]
pub(super) struct Moved {
    from: String,
    to: String,
    refs: Vec<(String, Oid)>,
}

impl Moved {
    pub(super) fn plan(repo: &Repository, old: &str, new: &str) -> CliResult<Self> {
        let from = format!("refs/remotes/{old}/");
        Ok(Self {
            refs: repo.refs().list_refs(&from)?,
            to: format!("refs/remotes/{new}/"),
            from,
        })
    }

    fn renamed(&self, name: &str) -> String {
        format!("{}{}", self.to, &name[self.from.len()..])
    }

    /// Why git moves none of the refs, if a ref is in the way of one of them.
    pub(super) fn in_the_way(&self, repo: &Repository) -> CliResult<Option<String>> {
        for (name, _) in &self.refs {
            let name = self.renamed(name);
            let (why, hint) = match repo.refs().read(&name) {
                Ok(RefTarget::Symbolic(_)) if repo.refs().resolve(&name).is_err() => {
                    ("dangling symref already exists".into(), "")
                }
                Ok(_) => ("reference already exists".into(), ""),
                Err(_) => match beside(repo, &name)? {
                    Some(other) => (
                        format!("'{other}' exists; cannot create '{name}'"),
                        CONFLICT_HINT,
                    ),
                    None => continue,
                },
            };
            return Ok(Some(format!(
                "error: renaming remote references failed: cannot lock ref '{name}': {why}{hint}"
            )));
        }
        Ok(None)
    }

    pub(super) fn carry_out(self, repo: &mut Repository) -> CliResult<()> {
        let head = format!("{}HEAD", self.from);
        let head_target = match repo.refs().read(&head) {
            Ok(RefTarget::Symbolic(target)) if !self.refs.is_empty() => Some(target),
            _ => None,
        };
        for (name, oid) in self.refs.iter().filter(|(name, _)| *name != head) {
            repo.refs_mut().update_if_absent(&self.renamed(name), oid)?;
            delete_renamed_ref(repo, name)?;
        }
        if let Some(target) = head_target {
            let _ = fs::remove_file(repo.common_dir().join(&head));
            let target = target.replacen(&self.from, &self.to, 1);
            repo.refs_mut()
                .set_symbolic(&format!("{}HEAD", self.to), &target)?;
        }
        Ok(())
    }
}

const CONFLICT_HINT: &str = "
hint: The remote you are trying to rename has conflicting references in the
hint: new target refspec. This is most likely caused by you trying to nest
hint: a remote into itself, e.g. by renaming 'parent' into 'parent/child'
hint: or by unnesting a remote, e.g. the other way round.
hint:
hint: If that is the case, you can address this by first renaming the
hint: remote to a different name.";

/// The ref that lies where `name` needs a directory, or below `name`.
fn beside(repo: &Repository, name: &str) -> CliResult<Option<String>> {
    let above = name
        .match_indices('/')
        .skip(1)
        .map(|(at, _)| &name[..at])
        .find(|above| repo.refs().read(above).is_ok());
    if let Some(above) = above {
        return Ok(Some(above.into()));
    }
    let below = repo.refs().list_refs(&format!("{name}/"))?;
    Ok(below.into_iter().next().map(|(name, _)| name))
}

/// Deletes the refs that the refspecs of the remote `name` store below `refs/remotes/`, if no
/// other remote stores them. All of them stay when one is locked.
/// Prints the note of git on the branches that stay, also then.
pub(super) fn delete_followed(repo: &mut Repository, cfg: &ConfigSet, name: &str) -> CliResult<()> {
    let specs_of = |remote: &str| {
        let specs = cfg.get_all(&format!("remote.{remote}.fetch"));
        specs
            .iter()
            .map(|spec| parse_refspec(spec))
            .collect::<Vec<_>>()
    };
    let own = specs_of(name);
    let others: Vec<_> = remote_names(cfg)
        .iter()
        .filter(|other| *other != name)
        .flat_map(|other| specs_of(other))
        .collect();
    let stores = |specs: &[Refspec], r: &str| {
        specs
            .iter()
            .any(|spec| spec.map_dst(r).is_some() || spec.dst.as_deref() == Some(r))
    };
    let mut stale = BTreeSet::new();
    let mut branches = Vec::new();
    for (r, _) in repo.refs().list_refs("refs/")? {
        if !stores(&own, &r) || stores(&others, &r) {
            continue;
        }
        if r.starts_with("refs/remotes/") {
            stale.insert(r);
        } else if let Some(branch) = r.strip_prefix("refs/heads/") {
            branches.push(format!("\n  git branch -d {branch}"));
        }
    }
    let note = match branches.len() {
        0 => String::new(),
        1 => {
            "\nNote: A branch outside the refs/remotes/ hierarchy was not removed;\nto delete it, use:"
                .into()
        }
        _ => {
            "\nNote: Some branches outside the refs/remotes/ hierarchy were not removed;\nto delete them, use:"
                .into()
        }
    } + &branches.concat();
    match delete_stale_refs(repo, &stale) {
        Err(CliError::Msg(why)) => Err(CliError::Exit(1, format!("error: {why}{note}"))),
        Err(other) => Err(other),
        Ok(()) => {
            if !note.is_empty() {
                eprintln!("{}", note.trim_start());
            }
            Ok(())
        }
    }
}
