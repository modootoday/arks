//! `clone` from a server.

use super::{ConfigOut, humanish_progress, start_unfinished};
use crate::cmd::fetched_ref::log_clone;
use crate::cmd::opt_parse::Parsed;
use crate::error::{CliError, CliResult};
use arks_refs::RefTarget;
use arks_repo::Repository;
use std::fs;
use std::path::Path;

/// Network clone through the claimed `arks_remote` clients; options that
/// shape the result beyond depth / filter / no-checkout / config are refused
/// honestly.
pub(super) fn clone_network(p: &Parsed, url: &str, dest: &Path) -> CliResult<()> {
    for k in [
        "bare",
        "mirror",
        "origin",
        "branch",
        "single-branch",
        "separate-git-dir",
        "shared",
        "sparse",
        "shallow-since",
        "shallow-exclude",
    ] {
        if p.on(k) || p.value(k).is_some() {
            return Err(CliError::NotImplemented(format!(
                "clone --{k} is claimed for local-path / file:// sources only"
            )));
        }
    }
    humanish_progress(p, dest, false);
    let depth = p
        .value("depth")
        .map(|d| crate::cmd::remote::parse_depth(&d))
        .transpose()?;
    let filter = p
        .value("filter")
        .map(|f| crate::cmd::remote::parse_filter(&f))
        .transpose()?;
    let no_tags = p.flag("tags") == Some(false);
    let opts = arks_remote::FetchOptions {
        depth,
        filter,
        tags: no_tags.then_some(false),
        pack_flush: crate::cmd::plumbing_ext::flush_setting(None),
        ..Default::default()
    };
    let mut extra: Vec<String> = p.values("config");
    let _name = arks_remote::talk_to_new_remote("origin", &extra);
    let mut cloned = Ok(());
    if p.on("no-checkout") {
        clone_network_no_checkout(p, url, dest, &opts)?;
    } else {
        cloned = if arks_remote::HttpRemoteUrl::parse(url).is_ok() {
            arks_remote::clone_http_with(url, dest, &opts)
        } else if arks_remote::SshRemoteUrl::parse(url).is_ok() {
            arks_remote::clone_ssh_with(url, dest, &opts)
        } else if arks_remote::GitDaemonUrl::parse(url).is_ok() {
            arks_remote::clone_git_with(url, dest, &opts)
        } else {
            return Err(CliError::fatal(format!(
                "repository '{url}' does not exist"
            )));
        };
        // Also when only the checkout has failed: then the repository stays.
        match Repository::open(dest.join(".git")) {
            Ok(repo) => log_clone(&repo, "origin", url.trim()),
            Err(_) => return Ok(cloned?),
        }
    }
    if no_tags {
        // git clone --no-tags also records remote.origin.tagOpt for later fetches.
        extra.push("remote.origin.tagOpt=--no-tags".into());
    }
    let head = checked_out_branch(&dest.join(".git"));
    if head.is_none() && !p.on("no-checkout") && names_no_commit(&dest.join(".git")) {
        eprintln!("warning: remote HEAD refers to nonexistent ref, unable to checkout");
    }
    if !extra.is_empty() || head.is_some() {
        let cfg = dest.join(".git/config");
        let mut text = crate::cmd::config::read_to_edit(&cfg)?;
        let mut out = ConfigOut::default();
        for kv in &extra {
            let (k, v) = kv.split_once('=').unwrap_or((kv.as_str(), "true"));
            out.set(k, v);
        }
        if let Some(name) = head {
            out.set(&format!("branch.{name}.remote"), "origin");
            out.set(
                &format!("branch.{name}.merge"),
                &format!("refs/heads/{name}"),
            );
        }
        text.push_str(&out.render());
        fs::write(cfg, text)?;
    }
    Ok(cloned?)
}

/// `HEAD` has no commit, and there are refs of the server.
fn names_no_commit(git_dir: &Path) -> bool {
    Repository::open(git_dir).is_ok_and(|repo| {
        let taken = repo.refs().list_refs("refs/remotes/");
        repo.head_oid().is_err() && taken.is_ok_and(|refs| !refs.is_empty())
    })
}

/// The short name of the branch that `HEAD` names, when it has a commit.
fn checked_out_branch(git_dir: &Path) -> Option<String> {
    let repo = Repository::open(git_dir).ok()?;
    let Ok(RefTarget::Symbolic(full)) = repo.head_target() else {
        return None;
    };
    repo.refs().resolve(&full).ok()?;
    full.strip_prefix("refs/heads/").map(String::from)
}

/// Network clone with `--no-checkout`: initializes `.git`, configures `origin`,
/// fetches objects/refs/tags over HTTP(S)/SSH/`git://`, updates `HEAD` and the
/// default branch ref, and skips worktree materialization and index population.
fn clone_network_no_checkout(
    p: &Parsed,
    url: &str,
    dest: &Path,
    opts: &arks_remote::FetchOptions,
) -> CliResult<()> {
    enum NetTransport {
        Http,
        Ssh,
        Git,
    }
    let transport = if arks_remote::HttpRemoteUrl::parse(url).is_ok() {
        NetTransport::Http
    } else if arks_remote::SshRemoteUrl::parse(url).is_ok() {
        NetTransport::Ssh
    } else if arks_remote::GitDaemonUrl::parse(url).is_ok() {
        NetTransport::Git
    } else {
        return Err(CliError::fatal(format!(
            "repository '{url}' does not exist"
        )));
    };

    let git_dir = dest.join(".git");
    let unfinished = start_unfinished(p, dest, false)?;

    let run = || -> CliResult<()> {
        fs::create_dir_all(git_dir.join("objects/info"))?;
        fs::create_dir_all(git_dir.join("objects/pack"))?;
        fs::create_dir_all(git_dir.join("refs/heads"))?;
        fs::create_dir_all(git_dir.join("refs/tags"))?;
        fs::create_dir_all(git_dir.join("info"))?;
        fs::create_dir_all(git_dir.join("hooks"))?;
        fs::write(git_dir.join("HEAD"), b"ref: refs/heads/main\n")?;
        fs::write(
            git_dir.join("description"),
            b"Unnamed repository; edit this file 'description' to name the repository.\n",
        )?;
        let mut core_cfg = ConfigOut::default();
        core_cfg.set_core(&git_dir, "0", false)?;
        let config_path = git_dir.join("config");
        fs::write(&config_path, core_cfg.render())?;
        arks_remote::add_remote(&config_path, "origin", url.trim())?;

        let mut repo = Repository::open(&git_dir).map_err(|e| CliError::Msg(e.to_string()))?;
        let mut fetch_opts = opts.clone();
        fetch_opts.defer_pack_disk = false;
        // git clone copies every tag unless --no-tags.
        fetch_opts.tags = fetch_opts.tags.or(Some(true));

        let outcome = match transport {
            NetTransport::Http => {
                arks_remote::fetch_http_with(&mut repo, url, "origin", &fetch_opts)?
            }
            NetTransport::Ssh => {
                arks_remote::fetch_ssh_with(&mut repo, url, "origin", &fetch_opts)?
            }
            NetTransport::Git => {
                arks_remote::fetch_git_with(&mut repo, url, "origin", &fetch_opts)?
            }
        };

        match (outcome.head_branch, outcome.head_oid) {
            (Some(branch), Some(oid)) => {
                repo.refs_mut().update(&branch, &oid, None)?;
                repo.refs_mut().set_symbolic("HEAD", &branch)?;
            }
            (None, Some(oid)) => {
                repo.refs_mut().update("HEAD", &oid, None)?;
            }
            (_, None) => {
                if outcome.updated.is_empty() && !p.on("quiet") {
                    eprintln!("warning: You appear to have cloned an empty repository.");
                }
            }
        }
        log_clone(&repo, "origin", url.trim());
        Ok(())
    };

    run()?;
    unfinished.keep();
    Ok(())
}
