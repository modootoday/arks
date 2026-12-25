//! `clone`: option table and the local-path clone (plain path or same-host
//! `file://`): repository layout (`--bare`, `--mirror`,
//! `--separate-git-dir`, `--template`), object sharing (`--shared`,
//! `--reference[-if-able]`, `--dissociate`, `--no-hardlinks`), refs and
//! config (`--origin`, `--branch`, `--single-branch`, `--no-tags`,
//! `--config`, `--recurse-submodules`), checkout (`--no-checkout`,
//! `--sparse`). Network URLs go through `arks_remote`'s claimed clients.
//!
//! Primary: <https://git-scm.com/docs/git-clone>,
//! <https://git-scm.com/docs/gitrepository-layout> (`objects/info/alternates`,
//! gitfile), <https://git-scm.com/docs/git-sparse-checkout>.

mod git_dir;

use crate::cmd::opt_parse::{Mode, OptDef, Parsed, Takes::*, o, parse};
use crate::cmd::remote_local::peel;
use crate::error::{CliError, CliResult};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::fs;
use std::path::{Path, PathBuf};

/// Every option `git clone -h` lists (pin 2.39.5 plus host 2.43 additions).
const CLONE_OPTS: &[OptDef] = &[
    o("verbose", 'v', No, true),
    o("quiet", 'q', No, true),
    o("progress", ' ', No, true),
    o("reject-shallow", ' ', No, true),
    o("no-checkout", 'n', No, true),
    o("bare", ' ', No, true),
    o("mirror", ' ', No, true),
    o("local", 'l', No, true),
    o("no-hardlinks", ' ', No, true),
    o("shared", 's', No, true),
    o("recurse-submodules", ' ', Opt, true),
    o("recursive", ' ', Opt, true),
    o("jobs", 'j', Req, true),
    o("template", ' ', Req, true),
    o("reference", ' ', Req, true),
    o("reference-if-able", ' ', Req, true),
    o("dissociate", ' ', No, true),
    o("origin", 'o', Req, true),
    o("branch", 'b', Req, true),
    o("upload-pack", 'u', Req, true),
    o("depth", ' ', Req, true),
    o("shallow-since", ' ', Req, true),
    o("shallow-exclude", ' ', Req, true),
    o("single-branch", ' ', No, true),
    o("tags", ' ', No, true),
    o("shallow-submodules", ' ', No, true),
    o("separate-git-dir", ' ', Req, true),
    o("config", 'c', Req, true),
    o("server-option", ' ', Req, true),
    o("ipv4", '4', No, true),
    o("ipv6", '6', No, true),
    o("filter", ' ', Req, true),
    o("also-filter-submodules", ' ', No, true),
    o("remote-submodules", ' ', No, true),
    o("sparse", ' ', No, true),
    o("bundle-uri", ' ', Req, true),
    o("ref-format", ' ', Req, true),
];

/// Ordered config entries written into the new repository.
#[derive(Default)]
struct ConfigOut {
    entries: Vec<(String, String)>,
}

impl ConfigOut {
    fn set(&mut self, key: &str, value: &str) {
        self.entries.push((key.to_string(), value.to_string()));
    }

    /// Render as a git config file, opening a section whenever it changes.
    fn render(&self) -> String {
        let mut out = String::new();
        let mut current = String::new();
        for (k, v) in &self.entries {
            let (head, name) = match k.rsplit_once('.') {
                Some(x) => x,
                None => continue,
            };
            let header = match head.split_once('.') {
                Some((sec, sub)) => {
                    let esc_sub = sub.replace('\\', "\\\\").replace('"', "\\\"");
                    format!("[{sec} \"{esc_sub}\"]")
                }
                None => format!("[{head}]"),
            };
            if header != current {
                out.push_str(&header);
                out.push('\n');
                current = header;
            }
            let encoded = encode_clone_config_value(v);
            out.push_str(&format!("\t{name} = {encoded}\n"));
        }
        out
    }
}

/// Encode a git config value per `git-config(1)` syntax so backslashes (Windows paths),
/// quotes, comment characters, and edge whitespace parse cleanly in stock Git and arks.
fn encode_clone_config_value(v: &str) -> String {
    let quote = v.starts_with(|c: char| c.is_ascii_whitespace())
        || v.ends_with(|c: char| c.is_ascii_whitespace())
        || v.contains(';')
        || v.contains('#');
    let mut s = String::with_capacity(v.len() + 2);
    if quote {
        s.push('"');
    }
    for c in v.chars() {
        match c {
            '\n' => s.push_str("\\n"),
            '\t' => s.push_str("\\t"),
            '"' => s.push_str("\\\""),
            '\\' => s.push_str("\\\\"),
            c => s.push(c),
        }
    }
    if quote {
        s.push('"');
    }
    s
}

pub fn cmd_clone(args: &[String]) -> CliResult<()> {
    clone_new(args, false)
}

/// `clone`, or the clone of a submodule, for which `GIT_INDEX_FILE` does not count.
pub(crate) fn clone_new(args: &[String], submodule: bool) -> CliResult<()> {
    let p = parse("clone", args, CLONE_OPTS, Mode::default())?;
    let operands = p.operands();
    if operands.is_empty() {
        return Err(CliError::Exit(
            129,
            "fatal: You must specify a repository to clone.".into(),
        ));
    }
    if operands.len() > 2 {
        return Err(CliError::Exit(129, "fatal: Too many arguments.".into()));
    }
    let bare = p.on("bare") || p.on("mirror");
    if bare && p.flag("origin").is_some() {
        return Err(CliError::fatal(
            "options '--bare' and '--origin foo' cannot be used together",
        ));
    }
    if bare && p.flag("separate-git-dir").is_some() {
        return Err(CliError::fatal(
            "options '--bare' and '--separate-git-dir' cannot be used together",
        ));
    }
    if p.on("also-filter-submodules") && !p.flag("filter").is_some() {
        return Err(CliError::fatal(
            "the option '--also-filter-submodules' requires '--filter'",
        ));
    }
    if p.on("also-filter-submodules")
        && !(p.flag("recurse-submodules").is_some() || p.flag("recursive").is_some())
    {
        return Err(CliError::fatal(
            "the option '--also-filter-submodules' requires '--recurse-submodules'",
        ));
    }
    let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
    let clone_cfg = arks_config::ConfigSet::load_discovered(&cwd);
    let url = arks_net::rewrite_url_instead_of_from_config(&clone_cfg, &operands[0], false);
    let dest = match operands.get(1) {
        Some(d) => PathBuf::from(d),
        None => {
            let base = crate::cmd::remote::clone_dest_name(&url);
            PathBuf::from(if bare { format!("{base}.git") } else { base })
        }
    };
    if let Some(r) = p.value("reference") {
        crate::cmd::remote::refuse_busy_reference(Path::new(&r))?;
    }
    // NET-009: early refuse when dest already non-empty (before transport).
    if dest.exists() {
        let empty = dest.is_dir()
            && fs::read_dir(&dest)
                .map(|mut d| d.next().is_none())
                .unwrap_or(false);
        if !empty {
            return Err(CliError::fatal(format!(
                "destination path '{}' already exists and is not an empty directory.",
                dest.display()
            )));
        }
    }
    let local = arks_remote::LocalRemoteUrl::parse(&url).ok();
    let missing = |p: &Path| !p.exists() || (p.is_dir() && Repository::discover(p).is_err());
    if local.as_ref().is_some_and(|l| missing(&l.path)) {
        return Err(CliError::fatal(format!(
            "repository '{url}' does not exist"
        )));
    }
    if !submodule {
        let git_dir = p.value("separate-git-dir").map(PathBuf::from);
        git_dir::refuse_taken(git_dir.as_deref(), &cwd, &dest)?;
        arks_repo::index_file_for_made(&cwd.join(git_dir.unwrap_or_else(|| dest.join(".git"))));
    }
    match local {
        Some(l) => clone_local(&p, &url, &l.path, &dest, bare)?,
        None => clone_network(&p, &url, &dest)?,
    }
    if let Some(bundle) = p.value("bundle-uri") {
        crate::cmd::remote::seed_bundle_uri(&bundle, &dest)?;
    }
    Ok(())
}

fn humanish_progress(p: &Parsed, dest: &Path, bare: bool) {
    if p.on("quiet") {
        return;
    }
    let kind = if bare { "bare repository " } else { "" };
    eprintln!("Cloning into {kind}'{}'...", dest.display());
}

/// Network clone through the claimed `arks_remote` clients; options that
/// shape the result beyond depth / filter / no-checkout / config are refused
/// honestly.
fn clone_network(p: &Parsed, url: &str, dest: &Path) -> CliResult<()> {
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
    if p.on("no-checkout") {
        let head_branch = clone_network_no_checkout(p, url, dest, &opts)?;
        if let Some(short) = head_branch
            .as_deref()
            .and_then(|b| b.strip_prefix("refs/heads/"))
        {
            extra.push(format!("branch.{short}.remote=origin"));
            extra.push(format!("branch.{short}.merge=refs/heads/{short}"));
        }
    } else if arks_remote::HttpRemoteUrl::parse(url).is_ok() {
        arks_remote::clone_http_with(url, dest, &opts)?;
    } else if arks_remote::SshRemoteUrl::parse(url).is_ok() {
        arks_remote::clone_ssh_with(url, dest, &opts)?;
    } else if arks_remote::GitDaemonUrl::parse(url).is_ok() {
        arks_remote::clone_git_with(url, dest, &opts)?;
    } else {
        return Err(CliError::fatal(format!(
            "repository '{url}' does not exist"
        )));
    }
    if no_tags {
        // git clone --no-tags also records remote.origin.tagOpt for later fetches.
        extra.push("remote.origin.tagOpt=--no-tags".into());
    }
    if !extra.is_empty() {
        let cfg = dest.join(".git/config");
        let mut text = crate::cmd::config::read_to_edit(&cfg)?;
        let mut out = ConfigOut::default();
        for kv in &extra {
            let (k, v) = kv.split_once('=').unwrap_or((kv.as_str(), "true"));
            out.set(k, v);
        }
        text.push_str(&out.render());
        fs::write(cfg, text)?;
    }
    Ok(())
}

/// Network clone with `--no-checkout`: initializes `.git`, configures `origin`,
/// fetches objects/refs/tags over HTTP(S)/SSH/`git://`, updates `HEAD` and the
/// default branch ref, and skips worktree materialization and index population.
fn clone_network_no_checkout(
    p: &Parsed,
    url: &str,
    dest: &Path,
    opts: &arks_remote::FetchOptions,
) -> CliResult<Option<String>> {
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

    let dest_existed = dest.exists();
    let git_dir = dest.join(".git");
    let cleanup = |dest_existed: bool, dest: &Path, git_dir: &Path| {
        if !dest_existed {
            let _ = fs::remove_dir_all(dest);
        } else {
            let _ = fs::remove_dir_all(git_dir);
        }
    };

    let run = || -> CliResult<Option<String>> {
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
        core_cfg.set("core.repositoryformatversion", "0");
        core_cfg.set("core.filemode", if cfg!(unix) { "true" } else { "false" });
        core_cfg.set("core.bare", "false");
        core_cfg.set("core.logallrefupdates", "true");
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

        let message = format!("clone: from {}", url.trim());
        match (outcome.head_branch.clone(), outcome.head_oid) {
            (Some(branch), Some(oid)) => {
                repo.refs_mut().update(&branch, &oid, None)?;
                repo.refs_mut().set_symbolic("HEAD", &branch)?;
                let _ = crate::reflog::append_reflog(&repo, &branch, None, &oid, &message);
                let _ = crate::reflog::append_reflog(&repo, "HEAD", None, &oid, &message);
                Ok(Some(branch))
            }
            (None, Some(oid)) => {
                repo.refs_mut().update("HEAD", &oid, None)?;
                let _ = crate::reflog::append_reflog(&repo, "HEAD", None, &oid, &message);
                Ok(None)
            }
            (_, None) => {
                if !p.on("quiet") {
                    eprintln!("warning: You appear to have cloned an empty repository.");
                }
                Ok(outcome.head_branch)
            }
        }
    };

    match run() {
        Ok(branch) => Ok(branch),
        Err(err) => {
            cleanup(dest_existed, dest, &git_dir);
            Err(err)
        }
    }
}

/// Hardlink (or copy) every file under `src` into `dst`.
fn copy_tree(src: &Path, dst: &Path, hardlink: bool) -> CliResult<()> {
    fs::create_dir_all(dst)?;
    for e in fs::read_dir(src)? {
        let e = e?;
        let from = e.path();
        let to = dst.join(e.file_name());
        if e.file_type()?.is_dir() {
            copy_tree(&from, &to, hardlink)?;
        } else if to.exists() {
            continue;
        } else if !hardlink || fs::hard_link(&from, &to).is_err() {
            fs::copy(&from, &to)?;
        }
    }
    Ok(())
}

/// `objects/` directory of a repository path (work tree or bare).
fn objects_dir_of(path: &Path) -> Option<PathBuf> {
    if !path.is_dir() {
        return None;
    }
    let repo = Repository::discover(path).ok()?;
    repo.common_dir().join("objects").canonicalize().ok()
}

fn clone_local(p: &Parsed, url: &str, src_path: &Path, dest: &Path, bare: bool) -> CliResult<()> {
    if src_path.is_file() && crate::cmd::bundle::is_bundle_file(src_path) {
        return clone_bundle(p, url, src_path, dest, bare);
    }
    let src = Repository::discover(src_path)
        .map_err(|_| CliError::fatal(format!("repository '{url}' does not exist")))?;
    let src_shallow = src.common_dir().join("shallow").is_file();
    if p.on("reject-shallow") && src_shallow {
        return Err(CliError::fatal(
            "source repository is shallow, reject to clone.",
        ));
    }
    let is_file_url = url.starts_with("file://");
    let mut single = p.flag("single-branch");
    for (k, flag) in [
        ("depth", "--depth"),
        ("shallow-since", "--shallow-since"),
        ("shallow-exclude", "--shallow-exclude"),
    ] {
        if p.value(k).is_some() {
            if single.is_none() {
                single = Some(true);
            }
            if !is_file_url {
                eprintln!("warning: {flag} is ignored in local clones; use file:// instead.");
            }
        }
    }
    if let Some(d) = p.value("depth") {
        crate::cmd::remote::parse_depth(&d)?;
    }
    if p.value("filter").is_some() && !is_file_url {
        eprintln!("warning: --filter is ignored in local clones; use file:// instead.");
    }
    let single = single.unwrap_or(false);
    let mirror = p.on("mirror");
    let origin = p.value("origin").unwrap_or_else(|| "origin".to_string());
    if origin.is_empty() || origin.contains(char::is_whitespace) || origin.contains("..") {
        return Err(CliError::fatal(format!(
            "'{origin}' is not a valid remote name"
        )));
    }

    // Choose what to check out before touching the destination.
    let src_refs = src.refs().list_refs("refs/")?;
    let head_branch = match src.head_target() {
        Ok(RefTarget::Symbolic(s)) if src_refs.iter().any(|(n, _)| *n == s) => Some(s),
        _ => None,
    };
    let (branch, detach): (Option<String>, Option<Oid>) = match p.value("branch") {
        Some(b) => {
            let head = format!("refs/heads/{b}");
            let tag = format!("refs/tags/{b}");
            if src_refs.iter().any(|(n, _)| *n == head) {
                (Some(head), None)
            } else if let Some((_, o)) = src_refs.iter().find(|(n, _)| *n == tag) {
                (None, Some(peel(&src, o)))
            } else {
                return Err(CliError::fatal(format!(
                    "Remote branch {b} not found in upstream {origin}"
                )));
            }
        }
        None => (head_branch.clone(), None),
    };
    let detach = detach.or_else(|| {
        if branch.is_none() && p.value("branch").is_none() {
            src.head_oid().ok()
        } else {
            None
        }
    });

    humanish_progress(p, dest, bare);
    let created = !dest.exists();
    fs::create_dir_all(dest)?;
    let res = clone_into(
        p,
        url,
        &src,
        &src_refs,
        dest,
        bare,
        mirror,
        single,
        &origin,
        &branch,
        &head_branch,
        detach,
    );
    if res.is_err() {
        if created {
            let _ = fs::remove_dir_all(dest);
        }
        if let Some(sep) = p.value("separate-git-dir") {
            let _ = fs::remove_dir_all(sep);
        }
    } else if !p.on("quiet") {
        eprintln!("done.");
    }
    res
}

#[allow(clippy::too_many_arguments)]
fn clone_into(
    p: &Parsed,
    url: &str,
    src: &Repository,
    src_refs: &[(String, Oid)],
    dest: &Path,
    bare: bool,
    mirror: bool,
    single: bool,
    origin: &str,
    branch: &Option<String>,
    head_branch: &Option<String>,
    detach: Option<Oid>,
) -> CliResult<()> {
    let (dest_abs, git_dir, remote_url) =
        init_clone_layout_and_config(p, url, dest, bare, mirror, single, origin, branch)?;

    // Objects: alternates for --shared / --reference, else hardlink or copy.
    let src_objects = src.common_dir().join("objects").canonicalize()?;
    let mut alternates: Vec<PathBuf> = Vec::new();
    if p.on("shared") {
        alternates.push(src_objects.clone());
    }
    for r in p.values("reference") {
        let o = objects_dir_of(Path::new(&r)).ok_or_else(|| {
            CliError::fatal(format!(
                "reference repository '{r}' is not a local repository."
            ))
        })?;
        alternates.push(o);
    }
    for r in p.values("reference-if-able") {
        match objects_dir_of(Path::new(&r)) {
            Some(o) => alternates.push(o),
            None => eprintln!(
                "info: Could not add alternate for '{r}': reference repository '{r}' is not a local repository."
            ),
        }
    }
    if !alternates.is_empty() {
        let body: String = alternates
            .iter()
            .map(|a| format!("{}\n", a.display()))
            .collect();
        fs::write(git_dir.join("objects/info/alternates"), body)?;
    }
    if !p.on("shared") {
        let hardlink = !p.on("no-hardlinks") && !url.starts_with("file://");
        copy_tree(&src_objects, &git_dir.join("objects"), hardlink)?;
    }
    if p.on("dissociate") && !alternates.is_empty() {
        for a in &alternates {
            copy_tree(a, &git_dir.join("objects"), false)?;
        }
        let _ = fs::remove_file(git_dir.join("objects/info/alternates"));
    }
    if src.common_dir().join("shallow").is_file() {
        fs::copy(src.common_dir().join("shallow"), git_dir.join("shallow"))?;
    }

    let branch_oid = branch
        .as_deref()
        .map(|b| src.refs().resolve(b))
        .transpose()?;
    apply_cloned_refs_and_checkout(
        p,
        &dest_abs,
        &git_dir,
        &remote_url,
        src_refs,
        bare,
        mirror,
        single,
        origin,
        branch,
        branch_oid,
        head_branch,
        detach,
    )
}

/// Clone directly from a local v2/v3 Git bundle file.
fn clone_bundle(p: &Parsed, url: &str, src_path: &Path, dest: &Path, bare: bool) -> CliResult<()> {
    let bundle_path = src_path.to_string_lossy();
    let bundle = crate::cmd::bundle::read_bundle(&bundle_path)?;
    if !bundle.prereqs.is_empty() {
        return Err(CliError::fatal(
            "cannot clone from a bundle with prerequisites",
        ));
    }
    let _ = bundle.version;
    let single = p.flag("single-branch").unwrap_or(false);
    let mirror = p.on("mirror");
    let origin = p.value("origin").unwrap_or_else(|| "origin".to_string());
    if origin.is_empty() || origin.contains(char::is_whitespace) || origin.contains("..") {
        return Err(CliError::fatal(format!(
            "'{origin}' is not a valid remote name"
        )));
    }

    let mut head_oid: Option<Oid> = None;
    let mut src_refs: Vec<(String, Oid)> = Vec::new();
    for (oid, name) in &bundle.refs {
        if name == "HEAD" {
            head_oid = Some(*oid);
        } else {
            src_refs.push((name.clone(), *oid));
        }
    }
    let head_branch = if let Some(h) = head_oid {
        ["refs/heads/main", "refs/heads/master"]
            .iter()
            .find(|cand| src_refs.iter().any(|(n, o)| n == *cand && *o == h))
            .map(|s| (*s).to_string())
            .or_else(|| {
                src_refs
                    .iter()
                    .find(|(n, o)| n.starts_with("refs/heads/") && *o == h)
                    .map(|(n, _)| n.clone())
            })
    } else {
        ["refs/heads/main", "refs/heads/master"]
            .iter()
            .find(|cand| src_refs.iter().any(|(n, _)| n == *cand))
            .map(|s| (*s).to_string())
            .or_else(|| {
                src_refs
                    .iter()
                    .find(|(n, _)| n.starts_with("refs/heads/"))
                    .map(|(n, _)| n.clone())
            })
    };

    let (branch, detach): (Option<String>, Option<Oid>) = match p.value("branch") {
        Some(b) => {
            let head = format!("refs/heads/{b}");
            let tag = format!("refs/tags/{b}");
            if src_refs.iter().any(|(n, _)| *n == head) {
                (Some(head), None)
            } else if let Some((_, o)) = src_refs.iter().find(|(n, _)| *n == tag) {
                (None, Some(*o))
            } else {
                return Err(CliError::fatal(format!(
                    "Remote branch {b} not found in upstream {origin}"
                )));
            }
        }
        None => (head_branch.clone(), None),
    };
    let detach = detach.or_else(|| {
        if branch.is_none() && p.value("branch").is_none() {
            head_oid
        } else {
            None
        }
    });

    humanish_progress(p, dest, bare);
    let created = !dest.exists();
    fs::create_dir_all(dest)?;
    let res = (|| -> CliResult<()> {
        let (dest_abs, git_dir, remote_url) =
            init_clone_layout_and_config(p, url, dest, bare, mirror, single, &origin, &branch)?;
        let mut repo = Repository::open(&git_dir).map_err(|e| CliError::Msg(e.to_string()))?;
        let format = repo.object_format();
        let decoded = arks_pack::DecodedPack::decode(&bundle.pack, format)?;
        for object in &decoded.objects {
            let stored = repo.store_mut().put(format, &object.object)?;
            if stored != object.oid {
                return Err(CliError::Msg(format!(
                    "pack object id mismatch for {}",
                    object.oid.to_hex()
                )));
            }
        }
        drop(repo);

        let branch_oid = branch
            .as_deref()
            .and_then(|b| src_refs.iter().find(|(n, _)| n == b).map(|(_, o)| *o));
        let mut detach = detach;
        if let (None, Some(tag_oid)) = (&branch, detach) {
            let open_r = Repository::open(&git_dir).map_err(|e| CliError::Msg(e.to_string()))?;
            detach = Some(peel(&open_r, &tag_oid));
        }
        apply_cloned_refs_and_checkout(
            p,
            &dest_abs,
            &git_dir,
            &remote_url,
            &src_refs,
            bare,
            mirror,
            single,
            &origin,
            &branch,
            branch_oid,
            &head_branch,
            detach,
        )
    })();
    if res.is_err() {
        if created {
            let _ = fs::remove_dir_all(dest);
        }
        if let Some(sep) = p.value("separate-git-dir") {
            let _ = fs::remove_dir_all(sep);
        }
    } else if !p.on("quiet") {
        eprintln!("done.");
    }
    res
}

#[allow(clippy::too_many_arguments)]
fn init_clone_layout_and_config(
    p: &Parsed,
    url: &str,
    dest: &Path,
    bare: bool,
    mirror: bool,
    single: bool,
    origin: &str,
    branch: &Option<String>,
) -> CliResult<(PathBuf, PathBuf, String)> {
    let dest_abs = dest.canonicalize()?;
    let git_dir = if bare {
        dest_abs.clone()
    } else if let Some(sep) = p.value("separate-git-dir") {
        fs::create_dir_all(&sep)?;
        let sep_abs = Path::new(&sep).canonicalize()?;
        fs::write(
            dest_abs.join(".git"),
            format!("gitdir: {}\n", sep_abs.display()),
        )?;
        sep_abs
    } else {
        dest_abs.join(".git")
    };
    for d in [
        "objects/info",
        "objects/pack",
        "refs/heads",
        "refs/tags",
        "info",
        "hooks",
    ] {
        fs::create_dir_all(git_dir.join(d))?;
    }
    fs::write(
        git_dir.join("description"),
        "Unnamed repository; edit this file 'description' to name the repository.\n",
    )?;
    if let Some(t) = p.value("template").filter(|t| !t.is_empty()) {
        if Path::new(&t).is_dir() {
            copy_tree(Path::new(&t), &git_dir, false)?;
        } else {
            eprintln!("warning: templates not found in {t}");
        }
    }
    fs::write(git_dir.join("HEAD"), "ref: refs/heads/main\n")?;

    // Config, in the order stock git writes it.
    let mut cfg = ConfigOut::default();
    let format_version = if p.value("filter").is_some() {
        "1"
    } else {
        "0"
    };
    cfg.set("core.repositoryformatversion", format_version);
    cfg.set("core.filemode", if cfg!(unix) { "true" } else { "false" });
    cfg.set("core.bare", if bare { "true" } else { "false" });
    cfg.set("core.logallrefupdates", "true");
    for kv in p.values("config") {
        let (k, v) = kv.split_once('=').unwrap_or((kv.as_str(), "true"));
        cfg.set(k, v);
    }
    let recurse = p.flag("recurse-submodules").is_some() || p.flag("recursive").is_some();
    if recurse && (p.on("recurse-submodules") || p.on("recursive")) {
        let spec = p
            .value("recurse-submodules")
            .or_else(|| p.value("recursive"))
            .unwrap_or_else(|| ".".into());
        cfg.set("submodule.active", &spec);
    }
    // Local paths are recorded absolute but not normalized (`<cwd>/.` stays).
    let remote_url = if url.contains("://") || Path::new(url).is_absolute() {
        url.trim_end_matches('/').to_string()
    } else {
        std::env::current_dir()?
            .join(url.trim_end_matches('/'))
            .display()
            .to_string()
    };
    cfg.set(&format!("remote.{origin}.url"), &remote_url);
    if p.flag("tags") == Some(false) {
        cfg.set(&format!("remote.{origin}.tagOpt"), "--no-tags");
    }
    let fetch_spec = if mirror {
        Some("+refs/*:refs/*".to_string())
    } else if bare {
        None
    } else if single {
        branch
            .as_deref()
            .and_then(|b| b.strip_prefix("refs/heads/"))
            .map(|b| format!("+refs/heads/{b}:refs/remotes/{origin}/{b}"))
    } else {
        Some(format!("+refs/heads/*:refs/remotes/{origin}/*"))
    };
    if let Some(f) = &fetch_spec {
        cfg.set(&format!("remote.{origin}.fetch"), f);
    }
    if mirror {
        cfg.set(&format!("remote.{origin}.mirror"), "true");
    }
    // git records the partial-clone remote even when a local clone ignores
    // the filter (format version 1, promisor + filter on the remote).
    if let Some(f) = p.value("filter") {
        cfg.set(&format!("remote.{origin}.promisor"), "true");
        cfg.set(&format!("remote.{origin}.partialclonefilter"), &f);
    }
    if p.on("sparse") && !bare && !p.on("no-checkout") {
        cfg.set("extensions.worktreeConfig", "true");
    }
    if let Some(b) = branch
        .as_deref()
        .and_then(|b| b.strip_prefix("refs/heads/"))
        && !bare
    {
        cfg.set(&format!("branch.{b}.remote"), origin);
        cfg.set(&format!("branch.{b}.merge"), &format!("refs/heads/{b}"));
    }
    fs::write(git_dir.join("config"), cfg.render())?;
    Ok((dest_abs, git_dir, remote_url))
}

#[allow(clippy::too_many_arguments)]
fn apply_cloned_refs_and_checkout(
    p: &Parsed,
    dest_abs: &Path,
    git_dir: &Path,
    remote_url: &str,
    src_refs: &[(String, Oid)],
    bare: bool,
    mirror: bool,
    single: bool,
    origin: &str,
    branch: &Option<String>,
    branch_oid: Option<Oid>,
    head_branch: &Option<String>,
    detach: Option<Oid>,
) -> CliResult<()> {
    // Refs.
    let mut repo = Repository::open(git_dir).map_err(|e| CliError::Msg(e.to_string()))?;
    let no_tags = p.flag("tags") == Some(false);
    let mut wrote: Vec<(String, Oid)> = Vec::new();
    for (n, oid) in src_refs {
        let dst = if mirror {
            Some(n.clone())
        } else if let Some(b) = n.strip_prefix("refs/heads/") {
            if bare {
                Some(n.clone())
            } else if single && branch.as_deref() != Some(n.as_str()) {
                None
            } else {
                Some(format!("refs/remotes/{origin}/{b}"))
            }
        } else if n.starts_with("refs/tags/") {
            (!no_tags).then(|| n.clone())
        } else {
            None
        };
        if let Some(d) = dst {
            repo.refs_mut().update(&d, oid, None)?;
            wrote.push((d, *oid));
        }
    }
    if !bare
        && let Some(hb) = head_branch
            .as_deref()
            .and_then(|h| h.strip_prefix("refs/heads/"))
    {
        let tracking = format!("refs/remotes/{origin}/{hb}");
        let explicit_other = p.value("branch").is_some() && single;
        if wrote.iter().any(|(n, _)| *n == tracking) && !explicit_other {
            repo.refs_mut()
                .set_symbolic(&format!("refs/remotes/{origin}/HEAD"), &tracking)?;
        }
    }
    let message = format!("clone: from {remote_url}");
    let checkout_oid = match (branch, branch_oid, detach) {
        (Some(b), Some(oid), _) => {
            repo.refs_mut().update(b, &oid, None)?;
            repo.refs_mut().set_symbolic("HEAD", b)?;
            if !bare {
                let _ = crate::reflog::append_reflog(&repo, b, None, &oid, &message);
                let _ = crate::reflog::append_reflog(&repo, "HEAD", None, &oid, &message);
            }
            Some(oid)
        }
        (None, _, Some(oid)) => {
            fs::write(git_dir.join("HEAD"), format!("{}\n", oid.to_hex()))?;
            if !bare {
                let _ = crate::reflog::append_reflog(&repo, "HEAD", None, &oid, &message);
            }
            Some(oid)
        }
        _ => {
            eprintln!("warning: You appear to have cloned an empty repository.");
            None
        }
    };
    if bare || p.on("no-checkout") {
        return Ok(());
    }
    let Some(oid) = checkout_oid else {
        return Ok(());
    };
    arks_remote::checkout_commit(&repo, dest_abs, &oid)?;
    if p.on("sparse") {
        sparse_top_level(&repo, git_dir, dest_abs)?;
    }
    Ok(())
}

/// `clone --sparse`: cone mode with only the top-level files checked out
/// (`/*`, `!/*/`); deeper paths get skip-worktree and leave the work tree.
fn sparse_top_level(repo: &Repository, git_dir: &Path, work: &Path) -> CliResult<()> {
    const CE_SKIP_WORKTREE: u16 = 0x4000;
    fs::write(
        git_dir.join("config.worktree"),
        "[core]\n\tsparseCheckout = true\n\tsparseCheckoutCone = true\n",
    )?;
    fs::write(git_dir.join("info/sparse-checkout"), "/*\n!/*/\n")?;
    let mut index = crate::util::read_index(repo)?;
    if index.version < 3 {
        index.version = 3;
    }
    for e in index.entries.iter_mut().filter(|e| e.path.contains('/')) {
        e.flags |= arks_index::CE_EXTENDED;
        e.flags_extended = Some(e.flags_extended.unwrap_or(0) | CE_SKIP_WORKTREE);
        let abs = work.join(&e.path);
        let _ = fs::remove_file(&abs);
        let mut dir = abs.parent();
        while let Some(d) = dir {
            if d == work || fs::remove_dir(d).is_err() {
                break;
            }
            dir = d.parent();
        }
    }
    crate::util::write_index(repo, &index)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn config_out_escapes_windows_backslashes_and_special_chars() {
        let mut cfg = ConfigOut::default();
        cfg.set("core.repositoryformatversion", "0");
        cfg.set(
            "remote.origin.url",
            r"C:\Users\runner\AppData\Local\Temp\repo.git",
        );
        cfg.set("remote.origin.fetch", "+refs/heads/*:refs/remotes/origin/*");
        cfg.set("branch.feat#1.description", "  hello # world  ");

        let rendered = cfg.render();
        assert!(
            rendered.contains(r"C:\\Users\\runner\\AppData\\Local\\Temp\\repo.git"),
            "Windows backslashes must be escaped for git-config syntax:\n{rendered}"
        );
        let parsed = arks_config::parse_config_text(&rendered)
            .expect("rendered config must parse cleanly under git-config rules");
        let url = parsed
            .iter()
            .find(|e| e.key == "remote.origin.url")
            .and_then(|e| e.value.as_deref());
        assert_eq!(url, Some(r"C:\Users\runner\AppData\Local\Temp\repo.git"));
        let desc = parsed
            .iter()
            .find(|e| e.key == "branch.feat#1.description")
            .and_then(|e| e.value.as_deref());
        assert_eq!(desc, Some("  hello # world  "));
    }
}
