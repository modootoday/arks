//! User onboarding & ergonomics commands: `arks completion`, `arks shim`, and `arks doctor`.
//!
//! Spec: `sot:root/v0-3-0-adoption-and-self-hosted-forge` (A1).

use crate::error::{CliError, CliResult};
use crate::factory::{Personality, default_registry};
use crate::util::open_repo;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

/// `arks completion <bash|zsh|fish|powershell> [--install] [--dest <path>]` — emit or install shell tab-completion script.
pub fn cmd_completion(args: &[String]) -> CliResult<()> {
    let shell = args.first().map(String::as_str).ok_or_else(|| {
        CliError::Usage(
            "usage: arks completion <bash|zsh|fish|powershell> [--install] [--dest <path>]".into(),
        )
    })?;
    if matches!(shell, "-h" | "--help") {
        println!("usage: arks completion <bash|zsh|fish|powershell> [--install] [--dest <path>]");
        return Ok(());
    }
    let install = args.iter().any(|a| a == "--install");
    let explicit_dest = args
        .iter()
        .position(|a| a == "--dest")
        .and_then(|i| args.get(i + 1))
        .map(PathBuf::from)
        .or_else(|| env::var_os("ARKS_COMPLETION_DEST").map(PathBuf::from));

    let sorted_cmds = default_registry().completion_names(Personality::Arks);
    let words = sorted_cmds.join(" ");
    let (script, default_rel) = match shell {
        "bash" => (
            format!(
                "_arks_completions() {{\n\
                 \x20\x20local cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
                 \x20\x20if [[ $COMP_CWORD -eq 1 ]]; then\n\
                 \x20\x20\x20\x20COMPREPLY=( $(compgen -W \"{words}\" -- \"$cur\") )\n\
                 \x20\x20fi\n\
                 }}\n\
                 complete -F _arks_completions arks"
            ),
            ".bashrc",
        ),
        "zsh" => (
            format!(
                "#compdef arks\n\
                 _arks() {{\n\
                 \x20\x20local -a commands\n\
                 \x20\x20commands=({words})\n\
                 \x20\x20_describe 'command' commands\n\
                 }}\n\
                 compdef _arks arks"
            ),
            ".zshrc",
        ),
        "fish" => (
            sorted_cmds
                .iter()
                .map(|cmd| format!("complete -c arks -n '__fish_use_subcommand' -a '{cmd}'"))
                .collect::<Vec<_>>()
                .join("\n"),
            ".config/fish/completions/arks.fish",
        ),
        "powershell" | "pwsh" => {
            let quoted: Vec<String> = sorted_cmds.iter().map(|c| format!("'{c}'")).collect();
            (
                format!(
                    "Register-ArgumentCompleter -Native -CommandName arks -ScriptBlock {{\n\
                     \x20\x20param($wordToComplete, $commandAst, $cursorPosition)\n\
                     \x20\x20@({}) | Where-Object {{ $_ -like \"$wordToComplete*\" }} |\n\
                     \x20\x20\x20\x20ForEach-Object {{ [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_) }}\n\
                     }}",
                    quoted.join(", ")
                ),
                "Documents/PowerShell/Microsoft.PowerShell_profile.ps1",
            )
        }
        other => {
            return Err(CliError::Usage(format!(
                "unsupported shell '{other}' (expected bash|zsh|fish|powershell)"
            )));
        }
    };

    if !install {
        println!("{script}");
        return Ok(());
    }

    let target = if let Some(d) = explicit_dest {
        d
    } else {
        let home = env::var_os("HOME")
            .or_else(|| env::var_os("USERPROFILE"))
            .map(PathBuf::from)
            .ok_or_else(|| CliError::Msg("HOME / USERPROFILE not set".into()))?;
        home.join(default_rel)
    };
    if let Some(parent) = target.parent() {
        fs::create_dir_all(parent)?;
    }
    let existing = fs::read_to_string(&target).unwrap_or_default();
    let marker = "# >>> arks completion >>>";
    if existing.contains(marker) {
        println!("arks completion already installed in {}", target.display());
        return Ok(());
    }
    let mut updated = existing;
    if !updated.is_empty() && !updated.ends_with('\n') {
        updated.push('\n');
    }
    updated.push_str(&format!("{marker}\n{script}\n# <<< arks completion <<<\n"));
    fs::write(&target, updated)?;
    println!("installed arks {shell} completion to {}", target.display());
    Ok(())
}

/// `arks shim <install|uninstall|remove|status> [--dir <path>] [--force]` — manage `git`/`gh` drop-in shims.
pub fn cmd_shim(args: &[String]) -> CliResult<()> {
    let sub = args.first().map(String::as_str).unwrap_or("status");
    if sub == "-h" || sub == "--help" {
        println!(
            "usage: arks shim <install|uninstall|remove|status> [--dir <path>] [--force]\n\n\
             Safely create or remove `git` and `gh` drop-in symlinks pointing to `arks`."
        );
        return Ok(());
    }
    let mut target_dir: Option<PathBuf> = None;
    let mut force = false;
    let mut i = 1;
    while i < args.len() {
        match args[i].as_str() {
            "--dir" => {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("shim --dir requires a path".into()))?;
                target_dir = Some(PathBuf::from(v));
            }
            "--force" | "-f" => force = true,
            other => {
                return Err(CliError::Usage(format!("shim: unknown option '{other}'")));
            }
        }
        i += 1;
    }

    let dir = target_dir.unwrap_or_else(default_shim_dir);
    let exe =
        env::current_exe().map_err(|e| CliError::Msg(format!("cannot locate arks binary: {e}")))?;
    let shim_names: &[&str] = if cfg!(windows) {
        &["git.exe", "gh.exe"]
    } else {
        &["git", "gh"]
    };

    match sub {
        "status" => {
            println!("arks binary: {}", exe.display());
            println!("shim dir:    {}", dir.display());
            for name in shim_names {
                let link = dir.join(name);
                if link.exists() || fs::symlink_metadata(&link).is_ok() {
                    let target = fs::read_link(&link)
                        .map(|p| format!("-> {}", p.display()))
                        .unwrap_or_else(|_| "(regular file)".into());
                    println!("  {name}: installed ({target})");
                } else {
                    println!("  {name}: not installed");
                }
            }
            Ok(())
        }
        "install" => {
            fs::create_dir_all(&dir)?;
            for name in shim_names {
                let link = dir.join(name);
                if fs::symlink_metadata(&link).is_ok() {
                    let is_arks_link = fs::read_link(&link).map(|p| p == exe).unwrap_or(false);
                    if is_arks_link {
                        println!("  {name}: already points to {}", exe.display());
                        continue;
                    }
                    if !force {
                        return Err(CliError::Msg(format!(
                            "refusing to overwrite existing {} (pass --force to replace)",
                            link.display()
                        )));
                    }
                    fs::remove_file(&link)?;
                }
                create_shim(&exe, &link)?;
                println!("  {name}: linked -> {}", exe.display());
            }
            println!(
                "Ensure {} is ahead of system bin directories in PATH.",
                dir.display()
            );
            Ok(())
        }
        "uninstall" | "remove" => {
            for name in shim_names {
                let link = dir.join(name);
                if fs::symlink_metadata(&link).is_err() {
                    println!("  {name}: not present");
                    continue;
                }
                let is_arks_link = fs::read_link(&link).map(|p| p == exe).unwrap_or(false);
                if !is_arks_link && !force {
                    return Err(CliError::Msg(format!(
                        "refusing to remove {} (does not point to {}; pass --force to override)",
                        link.display(),
                        exe.display()
                    )));
                }
                fs::remove_file(&link)?;
                println!("  {name}: removed");
            }
            Ok(())
        }
        other => Err(CliError::Usage(format!(
            "shim: unknown subcommand '{other}' (expected install|uninstall|remove|status)"
        ))),
    }
}

fn default_shim_dir() -> PathBuf {
    if let Some(home) = env::var_os("HOME").or_else(|| env::var_os("USERPROFILE")) {
        PathBuf::from(home).join(".local").join("bin")
    } else {
        PathBuf::from(".local/bin")
    }
}

fn create_shim(exe: &Path, link: &Path) -> CliResult<()> {
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(exe, link)?;
        Ok(())
    }
    #[cfg(windows)]
    {
        if std::os::windows::fs::symlink_file(exe, link).is_err() {
            fs::hard_link(exe, link).or_else(|_| fs::copy(exe, link).map(|_| ()))?;
        }
        Ok(())
    }
}

/// `arks doctor [--json] [--fix] [--self-host <url>]` — diagnose & auto-remediate environment health.
pub fn cmd_doctor(args: &[String]) -> CliResult<()> {
    let json_mode = args.iter().any(|a| a == "--json");
    let fix_mode = args.iter().any(|a| a == "--fix");
    let self_host = args
        .iter()
        .position(|a| a == "--self-host")
        .and_then(|i| args.get(i + 1))
        .cloned();
    if args.iter().any(|a| a == "-h" || a == "--help") {
        println!(
            "usage: arks doctor [--json] [--fix] [--self-host <url>]\n\n\
             Diagnose arks environment, PATH, SSH, TLS, self-host connectivity, and repository health."
        );
        return Ok(());
    }

    let exe = env::current_exe()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "unknown".into());
    let personality = env::var("ARKS_PERSONALITY").unwrap_or_else(|_| "arks (default)".into());
    let ssh_agent = env::var("SSH_AUTH_SOCK").is_ok();
    let ssh_config_exists = env::var_os("HOME")
        .or_else(|| env::var_os("USERPROFILE"))
        .map(|h| PathBuf::from(h).join(".ssh").join("config").is_file())
        .unwrap_or(false);
    let ssl_ca = env::var("GIT_SSL_CAINFO")
        .or_else(|_| env::var("SSL_CERT_FILE"))
        .ok();

    let (
        in_repo,
        obj_fmt,
        ref_fmt,
        has_lfs,
        kinetic_enabled,
        kinetic_heads,
        kinetic_workspaces,
        kinetic_conflicts,
    ) = match open_repo() {
        Ok(repo) => {
            let fmt = format!("{:?}", repo.object_format());
            let is_rt = repo
                .common_dir()
                .join("reftable")
                .join("tables.list")
                .is_file();
            let lfs = repo.common_dir().join("lfs").join("objects").is_dir();
            let k_en = arks_kinetic::is_kinetic_enabled(repo.common_dir());
            let (k_heads, k_ws, k_conf) = if k_en {
                let heads = arks_kinetic::KineticStore::open(repo.common_dir())
                    .ok()
                    .and_then(|ks| ks.journal().current_view().ok())
                    .map(|(h, _)| h.len())
                    .unwrap_or(0);
                let ws_n = arks_kinetic::list_workspace_records(repo.common_dir())
                    .map(|v| v.len())
                    .unwrap_or(0);
                let conf_n = arks_kinetic::KineticStore::open(repo.common_dir())
                    .ok()
                    .and_then(|ks| {
                        let (_, view) = ks.journal().current_view().ok()?;
                        let mut count = 0usize;
                        for oid_hex in view.visible_heads.iter() {
                            if let Ok(oid) = arks_oid::Oid::from_hex(oid_hex) {
                                if let Ok(Some(env)) = ks.get_envelope(&oid) {
                                    if env.conflict_ref.is_some() {
                                        count += 1;
                                    }
                                }
                            }
                        }
                        Some(count)
                    })
                    .unwrap_or(0);
                (heads, ws_n, conf_n)
            } else {
                (0, 0, 0)
            };
            (
                true,
                fmt,
                if is_rt { "reftable" } else { "files" },
                lfs,
                k_en,
                k_heads,
                k_ws,
                k_conf,
            )
        }
        Err(_) => (false, "none".into(), "none", false, false, 0, 0, 0),
    };

    if json_mode {
        let payload = serde_json::json!({
            "arks_version": env!("CARGO_PKG_VERSION"),
            "git_compat_version": format!("2.39.5.arks.{}", env!("CARGO_PKG_VERSION")),
            "binary": exe,
            "personality": personality,
            "ssh_agent": ssh_agent,
            "ssh_config": ssh_config_exists,
            "ssl_cainfo": ssl_ca,
            "repository": {
                "detected": in_repo,
                "object_format": obj_fmt,
                "ref_storage": ref_fmt,
                "lfs_store": has_lfs,
                "kinetic": {
                    "enabled": kinetic_enabled,
                    "journal_heads": kinetic_heads,
                    "workspaces": kinetic_workspaces,
                    "unresolved_conflicts": kinetic_conflicts
                }
            }
        });
        println!(
            "{}",
            serde_json::to_string_pretty(&payload).map_err(|e| CliError::Msg(e.to_string()))?
        );
        return Ok(());
    }

    println!("arks doctor (v{})", env!("CARGO_PKG_VERSION"));
    println!("  binary:          {exe}");
    println!("  personality:     {personality}");
    println!(
        "  git compat ver:  git version 2.39.5.arks.{}",
        env!("CARGO_PKG_VERSION")
    );
    println!(
        "  ssh-agent:       {}",
        if ssh_agent {
            "detected (SSH_AUTH_SOCK)"
        } else {
            "not detected"
        }
    );
    println!(
        "  ~/.ssh/config:   {}",
        if ssh_config_exists {
            "present"
        } else {
            "absent"
        }
    );
    println!(
        "  TLS CA override: {}",
        ssl_ca.as_deref().unwrap_or("system / bundled webpki-roots")
    );
    if in_repo {
        println!("  repository:      detected");
        println!("    objectFormat:  {obj_fmt}");
        println!("    refStorage:    {ref_fmt}");
        println!(
            "    LFS store:     {}",
            if has_lfs { "active" } else { "ready (empty)" }
        );
        if kinetic_enabled {
            println!(
                "    Kinetic mode:  enabled (journal_heads={kinetic_heads}, workspaces={kinetic_workspaces}, conflicts={kinetic_conflicts})"
            );
        } else {
            println!("    Kinetic mode:  disabled (run `arks kinetic enable` to opt in)");
        }
        if ref_fmt == "reftable" {
            println!(
                "    note:          reftable requires Git >= 2.45; use `arks refs migrate --ref-format=files` for older tools"
            );
        }
    } else {
        println!("  repository:      not inside a Git repository");
    }
    if let Some(ref url) = self_host {
        let trimmed = url.trim_end_matches('/');
        let probe = format!("{trimmed}/healthz");
        let agent = ureq::AgentBuilder::new()
            .timeout_connect(std::time::Duration::from_secs(2))
            .timeout(std::time::Duration::from_secs(2))
            .build();
        match agent.get(&probe).call() {
            Ok(resp) => println!(
                "  self-host:       reachable ({probe} -> HTTP {})",
                resp.status()
            ),
            Err(e) => println!("  self-host:       unreachable ({probe}: {e})"),
        }
    }
    if fix_mode {
        let shim_dir = env::var_os("ARKS_SHIM_DIR")
            .map(PathBuf::from)
            .unwrap_or_else(default_shim_dir);
        let install_args = vec![
            "install".to_string(),
            "--dir".to_string(),
            shim_dir.display().to_string(),
            "--force".to_string(),
        ];
        match cmd_shim(&install_args) {
            Ok(()) => println!(
                "  auto-fix:        shims refreshed in {}",
                shim_dir.display()
            ),
            Err(e) => println!("  auto-fix:        shim refresh skipped ({e})"),
        }
    }
    Ok(())
}
