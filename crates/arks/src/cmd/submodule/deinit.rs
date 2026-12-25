//! `git submodule deinit`: what it clears, and what it refuses to.
//!
//! Cite: https://git-scm.com/docs/git-submodule

use super::why_kept::why_kept;
use super::*;

pub(super) fn sm_deinit(args: &[String]) -> CliResult<()> {
    let o = Opts::parse(args, &["-q", "--quiet", "-f", "--force", "--all"], &[])?;
    let all = o.on(&["--all"]);
    if all && !o.args.is_empty() {
        return Err(CliError::fatal("paths are ignored with --all"));
    }
    if !all && o.args.is_empty() {
        return Err(CliError::fatal(
            "Use '--all' if you really want to deinitialize all submodules",
        ));
    }
    let quiet = o.on(&["-q", "--quiet"]);
    let force = o.on(&["-f", "--force"]);
    let sp = Super::open()?;
    let list = module_list(&sp, &o.args)?;
    crate::cmd::config::read_to_edit(&sp.config_path())?;
    let head = match force {
        true => HashMap::new(),
        false => crate::cmd::shared::head_blob_map(&sp.repo)?,
    };
    for e in &list {
        let Some(m) = &e.module else { continue };
        let display = sp.display(&e.path);
        let abs = sp.work.join(&e.path);
        if abs.join(".git").is_dir() {
            return Err(CliError::fatal(format!(
                "Submodule work tree '{display}' contains a .git directory. This will be replaced with a .git file by using absorbgitdirs."
            )));
        }
        let why = match force {
            true => Ok(None),
            false => why_kept(&sp, e, &head),
        };
        if !matches!(why, Ok(None)) {
            match why {
                Err(why) => eprintln!("{why}"),
                Ok(why) => eprintln!(
                    "error: the following file has {}:\n    {display}\n({} to force removal)",
                    why.unwrap_or_default(),
                    match why {
                        Some(why) if why.contains('\n') => "use -f",
                        _ => "use --cached to keep the file, or -f",
                    }
                ),
            }
            return Err(CliError::fatal(format!(
                "Submodule work tree '{display}' contains local modifications; use '-f' to discard them"
            )));
        }
        if abs.is_dir() {
            for entry in fs::read_dir(&abs)? {
                let p = entry?.path();
                if p.is_dir() && !p.is_symlink() {
                    fs::remove_dir_all(&p)?;
                } else {
                    fs::remove_file(&p)?;
                }
            }
            if !quiet {
                println!("Cleared directory '{display}'");
            }
            let mcfg = sp.module_dir(&m.name).join("config");
            match fs::read_to_string(&mcfg) {
                Ok(t) => {
                    if let Some(n) = cfg_unset(&t, "core", "worktree") {
                        fs::write(&mcfg, n)?;
                    }
                }
                Err(_) => {
                    eprintln!(
                        "error: could not lock config file .git/modules/{}/config: No such file or directory",
                        m.name
                    );
                    eprintln!(
                        "warning: Could not unset core.worktree setting in submodule '{display}'"
                    );
                }
            }
        }
        let cfg = sp.config();
        if let Some(url) = cfg.get(&format!("submodule.{}.url", m.name)) {
            let _ = url;
            edit_file(&sp.config_path(), |t| {
                cfg_remove_section(t, &format!("submodule.{}", m.name))
            })?;
            if !quiet {
                println!(
                    "Submodule '{}' ({}) unregistered for path '{display}'",
                    m.name, m.url
                );
            }
        }
    }
    Ok(())
}
