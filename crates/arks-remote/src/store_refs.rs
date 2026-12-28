//! Write the refs of a fetch. A tag that is here with another object stays, as in git.
//!
//! Cite: <https://git-scm.com/docs/fetch-options> (`--tags`, `--force`) and
//! <https://git-scm.com/docs/git-fetch> (`<refspec>`: "tag updates without + in the refspec
//! or --force are rejected").

use crate::advertise::Advertisement;
use crate::config::{fetch_specs_for, map_refspec};
use crate::error::RemoteError;
use crate::fetch::FetchOptions;
use crate::local::peel_tags;
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;

/// A tag that a fetch did not move, since it names another object here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KeptTag {
    /// The ref of the remote.
    pub source: String,
    pub name: String,
    pub old: Oid,
    pub new: Oid,
}

/// What became of the refs of one fetch.
#[derive(Default)]
pub(crate) struct Stored {
    pub updated: Vec<(String, Oid)>,
    pub kept_tags: Vec<KeptTag>,
    pub asked_tags: Vec<(String, Oid)>,
}

/// The refspecs of the remote, with those for tags from the command line in front. An exact
/// one must have its ref on the remote.
pub(crate) fn specs_of(
    repo: &Repository,
    remote_name: &str,
    ad: &Advertisement,
    opts: &FetchOptions,
) -> Result<Vec<String>, RemoteError> {
    for spec in opts.tag_specs.iter().filter(|spec| !spec.contains('*')) {
        let source = source_of(spec);
        if !ad.refs.iter().any(|r| r.name == source) {
            return Err(RemoteError::Msg(format!(
                "fatal: couldn't find remote ref {source}"
            )));
        }
    }
    let of_remote = fetch_specs_for(&repo.common_dir().join("config"), remote_name);
    Ok(opts.tag_specs.iter().cloned().chain(of_remote).collect())
}

fn source_of(spec: &str) -> &str {
    let spec = spec.strip_prefix('+').unwrap_or(spec);
    spec.split_once(':').map_or(spec, |(source, _)| source)
}

/// Write each ref that a refspec maps, then the tags of `--tags` or of auto-following.
pub(crate) fn store_refs(
    repo: &mut Repository,
    ad: &Advertisement,
    specs: &[String],
    opts: &FetchOptions,
) -> Result<Stored, RemoteError> {
    let mut stored = Stored::default();
    for r in &ad.refs {
        let mapped = specs
            .iter()
            .enumerate()
            .find_map(|(at, spec)| Some((at, map_refspec(spec, &r.name)?)));
        if let Some((at, dest)) = mapped {
            if at < opts.tag_specs.len() {
                stored.asked_tags.push((r.name.clone(), r.oid));
            }
            let is_forced = opts.force || specs[at].starts_with('+');
            store_one(repo, &r.name, dest, r.oid, is_forced, opts, &mut stored)?;
        } else if r.name.starts_with("refs/tags/") && opts.tags != Some(false) {
            let is_here = repo.refs().resolve(&r.name).is_ok();
            let is_wanted = !is_here || opts.tags == Some(true);
            // What the tag names decides, not the tag alone.
            let is_followed = || repo.store().exists(&peel_tags(repo, &r.oid));
            if is_wanted && is_followed().map_err(|e| RemoteError::Msg(e.to_string()))? {
                store_one(
                    repo,
                    &r.name,
                    r.name.clone(),
                    r.oid,
                    opts.force,
                    opts,
                    &mut stored,
                )?;
            }
        }
    }
    Ok(stored)
}

fn store_one(
    repo: &mut Repository,
    source: &str,
    name: String,
    new: Oid,
    is_forced: bool,
    opts: &FetchOptions,
    stored: &mut Stored,
) -> Result<(), RemoteError> {
    if name.starts_with("refs/tags/")
        && !is_forced
        && let Ok(old) = repo.refs().resolve(&name)
        && old != new
    {
        stored.kept_tags.push(KeptTag {
            source: source.to_string(),
            name,
            old,
            new,
        });
        return Ok(());
    }
    opts.store(repo, source, &name, &new)?;
    stored.updated.push((name, new));
    Ok(())
}
