//! User onboarding & ergonomics commands: `arks completion`, `arks shim`, and `arks doctor`.
//!
//! Spec: `sot:root/v0-3-0-adoption-and-self-hosted-forge` (A1).

use crate::error::{CliError, CliResult};
use crate::factory::registry::CompletionEntry;
use crate::factory::{Personality, default_registry};
use crate::util::open_repo;
use std::env;
use std::fs;
use std::path::{Path, PathBuf};

fn render_bash_completion(entries: &[CompletionEntry]) -> String {
    let top_words = entries.iter().map(|e| e.name).collect::<Vec<_>>().join(" ");
    let mut out = format!(
        "_arks_completions() {{\n\
         \x20\x20local cur=\"${{COMP_WORDS[COMP_CWORD]}}\"\n\
         \x20\x20local cmd=\"${{COMP_WORDS[1]}}\"\n\
         \x20\x20if [[ $COMP_CWORD -eq 1 ]]; then\n\
         \x20\x20\x20\x20if [[ \"$cur\" == -* ]]; then\n\
         \x20\x20\x20\x20\x20\x20COMPREPLY=( $(compgen -W \"--help --version -C -c --at-op\" -- \"$cur\") )\n\
         \x20\x20\x20\x20else\n\
         \x20\x20\x20\x20\x20\x20COMPREPLY=( $(compgen -W \"{top_words}\" -- \"$cur\") )\n\
         \x20\x20\x20\x20fi\n\
         \x20\x20\x20\x20return 0\n\
         \x20\x20fi\n\
         \x20\x20case \"$cmd\" in\n"
    );
    for entry in entries {
        if entry.subcommands.is_empty() && entry.flags.is_empty() {
            continue;
        }
        let flag_words = entry.flags.join(" ");
        let sub_words = entry.subcommands.join(" ");
        out.push_str(&format!("    '{}')\n", entry.name));
        if !flag_words.is_empty() && !sub_words.is_empty() {
            out.push_str(&format!(
                "      if [[ \"$cur\" == -* ]]; then\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20COMPREPLY=( $(compgen -W \"{flag_words}\" -- \"$cur\") )\n\
                 \x20\x20\x20\x20\x20\x20elif [[ $COMP_CWORD -eq 2 ]]; then\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20COMPREPLY=( $(compgen -W \"{sub_words}\" -- \"$cur\") )\n\
                 \x20\x20\x20\x20\x20\x20fi\n"
            ));
        } else if !flag_words.is_empty() {
            out.push_str(&format!(
                "      if [[ \"$cur\" == -* ]]; then\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20COMPREPLY=( $(compgen -W \"{flag_words}\" -- \"$cur\") )\n\
                 \x20\x20\x20\x20\x20\x20fi\n"
            ));
        } else {
            out.push_str(&format!(
                "      if [[ $COMP_CWORD -eq 2 ]]; then\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20COMPREPLY=( $(compgen -W \"{sub_words}\" -- \"$cur\") )\n\
                 \x20\x20\x20\x20\x20\x20fi\n"
            ));
        }
        out.push_str("      ;;\n");
    }
    out.push_str(
        "  esac\n\
         }\n\
         complete -F _arks_completions arks",
    );
    out
}

fn render_zsh_completion(entries: &[CompletionEntry]) -> String {
    let top_words = entries.iter().map(|e| e.name).collect::<Vec<_>>().join(" ");
    let mut out = format!(
        "#compdef arks\n\
         _arks() {{\n\
         \x20\x20local -a commands subcommands flags\n\
         \x20\x20commands=({top_words})\n\
         \x20\x20if (( CURRENT == 2 )); then\n\
         \x20\x20\x20\x20if [[ \"${{words[CURRENT]}}\" == -* ]]; then\n\
         \x20\x20\x20\x20\x20\x20flags=(--help --version -C -c --at-op)\n\
         \x20\x20\x20\x20\x20\x20_describe 'option' flags\n\
         \x20\x20\x20\x20else\n\
         \x20\x20\x20\x20\x20\x20_describe 'command' commands\n\
         \x20\x20\x20\x20fi\n\
         \x20\x20\x20\x20return\n\
         \x20\x20fi\n\
         \x20\x20case \"${{words[2]}}\" in\n"
    );
    for entry in entries {
        if entry.subcommands.is_empty() && entry.flags.is_empty() {
            continue;
        }
        let sub_words = entry.subcommands.join(" ");
        let flag_words = entry.flags.join(" ");
        out.push_str(&format!("    '{}')\n", entry.name));
        if !sub_words.is_empty() {
            out.push_str(&format!("      subcommands=({sub_words})\n"));
        }
        if !flag_words.is_empty() {
            out.push_str(&format!("      flags=({flag_words})\n"));
        }
        if !flag_words.is_empty() && !sub_words.is_empty() {
            out.push_str(
                "      if [[ \"${words[CURRENT]}\" == -* ]]; then\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20_describe 'option' flags\n\
                 \x20\x20\x20\x20\x20\x20elif (( CURRENT == 3 )); then\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20_describe 'subcommand' subcommands\n\
                 \x20\x20\x20\x20\x20\x20fi\n",
            );
        } else if !flag_words.is_empty() {
            out.push_str(
                "      if [[ \"${words[CURRENT]}\" == -* ]]; then\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20_describe 'option' flags\n\
                 \x20\x20\x20\x20\x20\x20fi\n",
            );
        } else {
            out.push_str(
                "      if (( CURRENT == 3 )); then\n\
                 \x20\x20\x20\x20\x20\x20\x20\x20_describe 'subcommand' subcommands\n\
                 \x20\x20\x20\x20\x20\x20fi\n",
            );
        }
        out.push_str("      ;;\n");
    }
    out.push_str(
        "  esac\n\
         }\n\
         compdef _arks arks",
    );
    out
}

fn render_fish_completion(entries: &[CompletionEntry]) -> String {
    let mut lines = Vec::new();
    for entry in entries {
        let name = entry.name;
        lines.push(format!(
            "complete -c arks -n '__fish_use_subcommand' -a '{name}'"
        ));
        if !entry.subcommands.is_empty() {
            let sub_words = entry.subcommands.join(" ");
            lines.push(format!(
                "complete -c arks -n '__fish_seen_subcommand_from {name}; and not __fish_seen_subcommand_from {sub_words}' -a '{sub_words}'"
            ));
        }
        for &flag in &entry.flags {
            if let Some(long) = flag.strip_prefix("--") {
                lines.push(format!(
                    "complete -c arks -n '__fish_seen_subcommand_from {name}' -l '{long}' -d 'Option --{long}'"
                ));
            } else if let Some(short) = flag.strip_prefix('-')
                && short.len() == 1
            {
                lines.push(format!(
                        "complete -c arks -n '__fish_seen_subcommand_from {name}' -s '{short}' -d 'Option -{short}'"
                    ));
            }
        }
    }
    lines.join("\n")
}

fn render_powershell_completion(entries: &[CompletionEntry]) -> String {
    let top_quoted: Vec<String> = entries.iter().map(|e| format!("'{}'", e.name)).collect();
    let mut sub_rows = Vec::new();
    let mut flag_rows = Vec::new();
    for entry in entries {
        if !entry.subcommands.is_empty() {
            let items: Vec<String> = entry.subcommands.iter().map(|s| format!("'{s}'")).collect();
            sub_rows.push(format!("    '{}' = @({})", entry.name, items.join(", ")));
        }
        if !entry.flags.is_empty() {
            let items: Vec<String> = entry.flags.iter().map(|f| format!("'{f}'")).collect();
            flag_rows.push(format!("    '{}' = @({})", entry.name, items.join(", ")));
        }
    }
    format!(
        "Register-ArgumentCompleter -Native -CommandName arks -ScriptBlock {{\n\
         \x20\x20param($wordToComplete, $commandAst, $cursorPosition)\n\
         \x20\x20$tokens = $commandAst.CommandElements | ForEach-Object {{ $_.Extent.Text }}\n\
         \x20\x20$topCommands = @({top})\n\
         \x20\x20$subcommands = @{{\n\
         {subs}\n\
         \x20\x20}}\n\
         \x20\x20$flags = @{{\n\
         {flags}\n\
         \x20\x20}}\n\
         \x20\x20$candidates = @()\n\
         \x20\x20if ($tokens.Count -le 1 -or ($tokens.Count -eq 2 -and $wordToComplete -ne '')) {{\n\
         \x20\x20\x20\x20if ($wordToComplete -like '-*') {{\n\
         \x20\x20\x20\x20\x20\x20$candidates = @('--help', '--version', '-C', '-c', '--at-op')\n\
         \x20\x20\x20\x20}} else {{\n\
         \x20\x20\x20\x20\x20\x20$candidates = $topCommands\n\
         \x20\x20\x20\x20}}\n\
         \x20\x20}} else {{\n\
         \x20\x20\x20\x20$cmd = $tokens[1]\n\
         \x20\x20\x20\x20if ($wordToComplete -like '-*' -and $flags.ContainsKey($cmd)) {{\n\
         \x20\x20\x20\x20\x20\x20$candidates = $flags[$cmd]\n\
         \x20\x20\x20\x20}} elseif (($tokens.Count -eq 2 -or ($tokens.Count -eq 3 -and $wordToComplete -ne '')) -and $subcommands.ContainsKey($cmd)) {{\n\
         \x20\x20\x20\x20\x20\x20$candidates = $subcommands[$cmd]\n\
         \x20\x20\x20\x20}} elseif ($flags.ContainsKey($cmd)) {{\n\
         \x20\x20\x20\x20\x20\x20$candidates = $flags[$cmd]\n\
         \x20\x20\x20\x20}}\n\
         \x20\x20}}\n\
         \x20\x20$candidates | Where-Object {{ $_ -like \"$wordToComplete*\" }} |\n\
         \x20\x20\x20\x20ForEach-Object {{ [System.Management.Automation.CompletionResult]::new($_, $_, 'ParameterValue', $_) }}\n\
         }}",
        top = top_quoted.join(", "),
        subs = sub_rows.join("\n"),
        flags = flag_rows.join("\n"),
    )
}

/// `arks completion <bash|zsh|fish|powershell> [--install] [--dest <path>]` — emit or install multi-level shell tab-completion script.
pub fn cmd_completion(args: &[String]) -> CliResult<()> {
    if args.is_empty() {
        return Err(CliError::Usage(
            "usage: arks completion <bash|zsh|fish|powershell> [--install] [--dest <path>]".into(),
        ));
    }

    let mut shell: Option<&str> = None;
    let mut install = false;
    let mut explicit_dest: Option<PathBuf> = None;
    let mut after_double_dash = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if !after_double_dash {
            if arg == "--" {
                after_double_dash = true;
                i += 1;
                continue;
            } else if matches!(arg, "-h" | "--help") {
                println!(
                    "usage: arks completion <bash|zsh|fish|powershell> [--install] [--dest <path>]"
                );
                return Ok(());
            } else if arg == "--install" {
                install = true;
                i += 1;
                continue;
            } else if arg == "--dest" {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("completion --dest requires a path".into()))?;
                if v.is_empty() {
                    return Err(CliError::Usage("completion --dest requires a path".into()));
                }
                explicit_dest = Some(PathBuf::from(v));
                i += 1;
                continue;
            } else if let Some(v) = arg.strip_prefix("--dest=") {
                if v.is_empty() {
                    return Err(CliError::Usage("completion --dest requires a path".into()));
                }
                explicit_dest = Some(PathBuf::from(v));
                i += 1;
                continue;
            } else if arg.starts_with('-') {
                return Err(CliError::Usage(format!(
                    "unknown option `{arg}` for `completion`; run `arks completion --help` for valid options"
                )));
            }
        }
        if shell.is_none() {
            shell = Some(arg);
        } else {
            return Err(CliError::Usage(format!(
                "unexpected argument `{arg}` for `completion`; run `arks completion --help` for valid options"
            )));
        }
        i += 1;
    }

    let shell = shell.ok_or_else(|| {
        CliError::Usage(
            "usage: arks completion <bash|zsh|fish|powershell> [--install] [--dest <path>]".into(),
        )
    })?;
    let explicit_dest =
        explicit_dest.or_else(|| env::var_os("ARKS_COMPLETION_DEST").map(PathBuf::from));

    let entries = default_registry().completion_tree(Personality::Arks);
    let (script, default_rel) = match shell {
        "bash" => (render_bash_completion(&entries), ".bashrc"),
        "zsh" => (render_zsh_completion(&entries), ".zshrc"),
        "fish" => (
            render_fish_completion(&entries),
            ".config/fish/completions/arks.fish",
        ),
        "powershell" | "pwsh" => (
            render_powershell_completion(&entries),
            "Documents/PowerShell/Microsoft.PowerShell_profile.ps1",
        ),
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

/// `arks shim <install|uninstall|remove|status> [--dir <path>] [--only <git|gh|both>] [--force]` — manage `git`/`gh` drop-in shims.
pub fn cmd_shim(args: &[String]) -> CliResult<()> {
    let mut sub: Option<&str> = None;
    let mut target_dir: Option<PathBuf> = None;
    let mut only = "both".to_string();
    let mut force = false;
    let mut after_double_dash = false;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if !after_double_dash {
            if arg == "--" {
                after_double_dash = true;
                i += 1;
                continue;
            } else if matches!(arg, "-h" | "--help") {
                println!(
                    "usage: arks shim <install|uninstall|remove|status> [--dir <path>] [--only <git|gh|both>] [--force]\n\n\
                     Safely create or remove `git` and `gh` drop-in symlinks pointing to `arks`."
                );
                return Ok(());
            } else if arg == "--dir" {
                i += 1;
                let v = args
                    .get(i)
                    .ok_or_else(|| CliError::Usage("shim --dir requires a path".into()))?;
                if v.is_empty() {
                    return Err(CliError::Usage("shim --dir requires a path".into()));
                }
                target_dir = Some(PathBuf::from(v));
                i += 1;
                continue;
            } else if let Some(v) = arg.strip_prefix("--dir=") {
                if v.is_empty() {
                    return Err(CliError::Usage("shim --dir requires a path".into()));
                }
                target_dir = Some(PathBuf::from(v));
                i += 1;
                continue;
            } else if arg == "--only" {
                i += 1;
                let v = args.get(i).ok_or_else(|| {
                    CliError::Usage("shim --only requires git, gh, or both".into())
                })?;
                if v.is_empty() {
                    return Err(CliError::Usage(
                        "shim --only requires git, gh, or both".into(),
                    ));
                }
                only = v.to_ascii_lowercase();
                i += 1;
                continue;
            } else if let Some(v) = arg.strip_prefix("--only=") {
                if v.is_empty() {
                    return Err(CliError::Usage(
                        "shim --only requires git, gh, or both".into(),
                    ));
                }
                only = v.to_ascii_lowercase();
                i += 1;
                continue;
            } else if arg == "--force" || arg == "-f" {
                force = true;
                i += 1;
                continue;
            } else if arg.starts_with('-') {
                return Err(CliError::Usage(format!(
                    "unknown option `{arg}` for `shim`; run `arks shim --help` for valid options"
                )));
            }
        }
        if sub.is_none() {
            sub = Some(arg);
        } else {
            return Err(CliError::Usage(format!(
                "unexpected argument `{arg}` for `shim`; run `arks shim --help` for valid options"
            )));
        }
        i += 1;
    }
    let sub = sub.unwrap_or("status");

    let dir = target_dir.unwrap_or_else(default_shim_dir);
    let exe =
        env::current_exe().map_err(|e| CliError::Msg(format!("cannot locate arks binary: {e}")))?;
    let git_bin = if cfg!(windows) { "git.exe" } else { "git" };
    let gh_bin = if cfg!(windows) { "gh.exe" } else { "gh" };
    let shim_names: Vec<&str> = match only.as_str() {
        "git" => vec![git_bin],
        "gh" => vec![gh_bin],
        "both" => vec![git_bin, gh_bin],
        other => {
            return Err(CliError::Usage(format!(
                "shim: invalid --only value '{other}' (expected git|gh|both)"
            )));
        }
    };

    match sub {
        "status" => {
            let readiness = inspect_shims_readiness(&dir);
            println!("arks binary: {}", exe.display());
            println!("shim dir:    {}", dir.display());
            println!(
                "PATH status: {}",
                if readiness.dir_in_path {
                    "in PATH"
                } else {
                    "not in PATH"
                }
            );
            for name in &shim_names {
                let link = dir.join(name);
                if link.exists() || fs::symlink_metadata(&link).is_ok() {
                    let target = match fs::read_link(&link) {
                        Ok(p) => format!("-> {}", p.display()),
                        Err(_) if is_arks_shim(&link, &exe) => {
                            format!("-> {} (hardlink/copy)", exe.display())
                        }
                        Err(_) => "(regular file)".into(),
                    };
                    let prec = if *name == git_bin {
                        readiness.git_precedes_system
                    } else {
                        readiness.gh_precedes_system
                    };
                    let prec_label = if prec {
                        "precedes system"
                    } else {
                        "shadowed or not in PATH"
                    };
                    println!("  {name}: installed ({target}; {prec_label})");
                } else {
                    println!("  {name}: not installed");
                }
            }
            Ok(())
        }
        "install" => {
            fs::create_dir_all(&dir)?;
            for name in &shim_names {
                let link = dir.join(name);
                if fs::symlink_metadata(&link).is_ok() {
                    if is_arks_shim(&link, &exe) {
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
            let readiness = inspect_shims_readiness(&dir);
            if readiness.dir_in_path {
                println!("PATH already includes {}.", dir.display());
            } else {
                println!(
                    "Ensure {} is ahead of system bin directories in PATH.",
                    dir.display()
                );
            }
            Ok(())
        }
        "uninstall" | "remove" => {
            for name in &shim_names {
                let link = dir.join(name);
                if fs::symlink_metadata(&link).is_err() {
                    println!("  {name}: not present");
                    continue;
                }
                if !is_arks_shim(&link, &exe) && !force {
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

struct ShimReadiness {
    dir: PathBuf,
    git_installed: bool,
    gh_installed: bool,
    dir_in_path: bool,
    git_precedes_system: bool,
    gh_precedes_system: bool,
}

fn paths_match(a: &Path, b: &Path) -> bool {
    if a == b {
        return true;
    }
    match (fs::canonicalize(a), fs::canonicalize(b)) {
        (Ok(ca), Ok(cb)) => ca == cb,
        _ => false,
    }
}

fn files_identical(a: &Path, b: &Path) -> bool {
    use std::io::Read;
    let Ok(mut fa) = fs::File::open(a) else {
        return false;
    };
    let Ok(mut fb) = fs::File::open(b) else {
        return false;
    };
    let mut buf_a = [0u8; 65536];
    let mut buf_b = [0u8; 65536];
    loop {
        let Ok(na) = fa.read(&mut buf_a) else {
            return false;
        };
        let Ok(nb) = fb.read(&mut buf_b) else {
            return false;
        };
        if na == 0 && nb == 0 {
            return true;
        }
        if na != nb || buf_a[..na] != buf_b[..nb] {
            return false;
        }
    }
}

fn is_arks_shim(link: &Path, exe: &Path) -> bool {
    let Ok(link_meta) = fs::symlink_metadata(link) else {
        return false;
    };
    if link_meta.file_type().is_symlink() {
        let Ok(target) = fs::read_link(link) else {
            return false;
        };
        let resolved = if target.is_relative() {
            link.parent().map(|d| d.join(&target)).unwrap_or(target)
        } else {
            target
        };
        return paths_match(&resolved, exe);
    }
    if !link_meta.is_file() {
        return false;
    }
    if paths_match(link, exe) {
        return true;
    }
    let Ok(exe_meta) = fs::metadata(exe) else {
        return false;
    };
    if link_meta.len() != exe_meta.len() {
        return false;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::MetadataExt;
        if link_meta.dev() == exe_meta.dev() && link_meta.ino() == exe_meta.ino() {
            return true;
        }
    }
    files_identical(link, exe)
}

fn bin_exists_in_dir(dir: &Path, name: &str) -> bool {
    let p = dir.join(name);
    p.is_file() || fs::symlink_metadata(&p).is_ok()
}

fn dir_precedes_on_path(shim_dir: &Path, bin_name: &str, path_entries: &[PathBuf]) -> bool {
    if !bin_exists_in_dir(shim_dir, bin_name) {
        return false;
    }
    for entry in path_entries {
        if paths_match(entry, shim_dir) {
            return true;
        }
        if bin_exists_in_dir(entry, bin_name) {
            return false;
        }
    }
    false
}

fn inspect_shims_readiness(shim_dir: &Path) -> ShimReadiness {
    let git_bin = if cfg!(windows) { "git.exe" } else { "git" };
    let gh_bin = if cfg!(windows) { "gh.exe" } else { "gh" };
    let path_entries: Vec<PathBuf> = env::var_os("PATH")
        .map(|p| env::split_paths(&p).collect())
        .unwrap_or_default();
    let git_installed = bin_exists_in_dir(shim_dir, git_bin);
    let gh_installed = bin_exists_in_dir(shim_dir, gh_bin);
    let dir_in_path = path_entries.iter().any(|e| paths_match(e, shim_dir));
    let git_precedes_system = dir_precedes_on_path(shim_dir, git_bin, &path_entries);
    let gh_precedes_system = dir_precedes_on_path(shim_dir, gh_bin, &path_entries);
    ShimReadiness {
        dir: shim_dir.to_path_buf(),
        git_installed,
        gh_installed,
        dir_in_path,
        git_precedes_system,
        gh_precedes_system,
    }
}

struct RemoteReadiness {
    origin_url: Option<String>,
    hub_token_configured: bool,
    hub_api_override: bool,
}

fn redact_url_credentials(raw: &str) -> String {
    if let Some((scheme, rest)) = raw.split_once("://") {
        let authority_end = rest.find('/').unwrap_or(rest.len());
        let authority = &rest[..authority_end];
        if let Some((_, host)) = authority.rsplit_once('@') {
            return format!("{scheme}://***@{host}{}", &rest[authority_end..]);
        }
    }
    raw.to_string()
}

fn read_origin_url(repo: &arks_repo::Repository) -> Option<String> {
    let text = fs::read_to_string(repo.common_dir().join("config")).ok()?;
    let mut in_origin = false;
    let mut found = None;
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
            continue;
        }
        if line.starts_with('[') && line.ends_with(']') {
            let inner = line[1..line.len() - 1].trim();
            in_origin = if let Some((sec, rest)) = inner.split_once('"') {
                sec.trim().eq_ignore_ascii_case("remote")
                    && rest.rfind('"').is_some_and(|e| &rest[..e] == "origin")
            } else {
                false
            };
            continue;
        }
        if in_origin
            && let Some((k, v)) = line.split_once('=')
            && k.trim().eq_ignore_ascii_case("url")
        {
            let val = v.trim().trim_matches('"');
            if !val.is_empty() {
                found = Some(redact_url_credentials(val));
            }
        }
    }
    found
}

fn hub_token_present() -> bool {
    for var in ["ARKS_HUB_TOKEN", "GH_TOKEN", "GITHUB_TOKEN"] {
        if env::var(var).ok().is_some_and(|v| !v.trim().is_empty()) {
            return true;
        }
    }
    let token_path = env::var("ARKS_HUB_TOKEN_FILE")
        .ok()
        .filter(|s| !s.trim().is_empty())
        .map(PathBuf::from)
        .or_else(|| {
            env::var_os("HOME")
                .or_else(|| env::var_os("USERPROFILE"))
                .map(|h| {
                    PathBuf::from(h)
                        .join(".config")
                        .join("arks")
                        .join("hub-token")
                })
        });
    token_path
        .and_then(|p| fs::read_to_string(p).ok())
        .is_some_and(|s| !s.trim().is_empty())
}

fn inspect_remote_readiness(repo: Option<&arks_repo::Repository>) -> RemoteReadiness {
    RemoteReadiness {
        origin_url: repo.and_then(read_origin_url),
        hub_token_configured: hub_token_present(),
        hub_api_override: env::var("ARKS_HUB_API")
            .ok()
            .is_some_and(|v| !v.trim().is_empty()),
    }
}

/// `arks doctor [--json] [--fix] [--self-host <url>]` — diagnose & auto-remediate environment health.
/// Per-lane findings for `arks doctor`: a missing lane ref, a base or head
/// commit that is not in the object store, and applied lane content that is
/// absent from the working tree (#998). Read-only; a repository without a
/// working tree reports the ref and object checks only.
fn kinetic_lane_health_warnings() -> Vec<String> {
    let Ok(mut repo) = open_repo() else {
        return Vec::new();
    };
    let Ok(lanes) = arks_kinetic::list_lanes(repo.common_dir()) else {
        return vec!["lane manifests could not be read".into()];
    };
    let mut warns = Vec::new();
    for lane in &lanes {
        for (label, hex) in [
            ("base", &lane.base_commit_oid),
            ("head", &lane.head_commit_oid),
        ] {
            let present = arks_oid::Oid::from_hex(hex)
                .ok()
                .is_some_and(|oid| repo.get_object(&oid).is_ok());
            if !present {
                warns.push(format!(
                    "lane `{}`: {label} commit {} is not in the object store",
                    lane.name,
                    &hex[..hex.len().min(12)]
                ));
            }
        }
    }
    let status = repo.work_tree().map(Path::to_path_buf).map(|wt| {
        arks_kinetic::lane_status_with_converter(
            &mut repo,
            &wt,
            None,
            Some(&crate::cmd::kinetic::lane::lane_checkin_converter),
        )
    });
    match status {
        Some(Err(e)) => warns.push(format!("lane status could not be computed: {e}")),
        Some(Ok(report)) => {
            for entry in &report.lanes {
                for w in &entry.warnings {
                    warns.push(format!("lane `{}`: {w}", entry.lane.name));
                }
            }
        }
        None => {
            for lane in &lanes {
                if arks_kinetic::lane_ref_missing(&repo, lane) {
                    warns.push(format!(
                        "lane `{}`: lane ref is missing; run `arks lane repair {}` to restore it",
                        lane.name, lane.name
                    ));
                }
            }
        }
    }
    warns
}

pub fn cmd_doctor(args: &[String]) -> CliResult<()> {
    let mut json_mode = false;
    let mut fix_mode = false;
    let mut self_host: Option<String> = None;
    let mut i = 0;
    while i < args.len() {
        let arg = args[i].as_str();
        if matches!(arg, "-h" | "--help") {
            println!(
                "usage: arks doctor [--json] [--fix] [--self-host <url>]\n\n\
                 Diagnose arks environment, PATH, shims, SSH, TLS, remote/hub readiness, self-host connectivity, and repository health."
            );
            return Ok(());
        } else if arg == "--json" {
            json_mode = true;
        } else if arg == "--fix" {
            fix_mode = true;
        } else if arg == "--self-host" {
            i += 1;
            let v = args
                .get(i)
                .ok_or_else(|| CliError::Usage("doctor --self-host requires a URL".into()))?;
            if v.is_empty() || v.starts_with("--") {
                return Err(CliError::Usage("doctor --self-host requires a URL".into()));
            }
            self_host = Some(v.clone());
        } else if let Some(v) = arg.strip_prefix("--self-host=") {
            if v.is_empty() {
                return Err(CliError::Usage("doctor --self-host requires a URL".into()));
            }
            self_host = Some(v.to_string());
        } else {
            return Err(CliError::Usage(format!(
                "unknown option `{arg}` for `doctor`; run `arks doctor --help` for valid options"
            )));
        }
        i += 1;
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
    let shim_dir = env::var_os("ARKS_SHIM_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(default_shim_dir);
    let shims = inspect_shims_readiness(&shim_dir);

    let repo_opt = open_repo().ok();
    let remote = inspect_remote_readiness(repo_opt.as_ref());
    let (
        in_repo,
        obj_fmt,
        ref_fmt,
        has_lfs,
        kinetic_enabled,
        kinetic_heads,
        kinetic_workspaces,
        kinetic_conflicts,
        kinetic_warnings,
    ) = match repo_opt.as_ref() {
        Some(repo) => {
            let fmt = format!("{:?}", repo.object_format());
            let is_rt = repo
                .common_dir()
                .join("reftable")
                .join("tables.list")
                .is_file();
            let lfs = repo.common_dir().join("lfs").join("objects").is_dir();
            let k_en = arks_kinetic::is_kinetic_enabled(repo.common_dir());
            let (k_heads, k_ws, k_conf, k_warns) = if k_en {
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
                            if let Ok(oid) = arks_oid::Oid::from_hex(oid_hex)
                                && let Ok(Some(env)) = ks.get_envelope(&oid)
                                && env.conflict_ref.is_some()
                            {
                                count += 1;
                            }
                        }
                        Some(count)
                    })
                    .unwrap_or(0);
                let mut warns =
                    crate::cmd::kinetic::colocated::collect_mirror_or_wildcard_push_warnings(repo);
                warns.extend(kinetic_lane_health_warnings());
                (heads, ws_n, conf_n, warns)
            } else {
                (0, 0, 0, Vec::new())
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
                k_warns,
            )
        }
        None => (
            false,
            "none".into(),
            "none",
            false,
            false,
            0,
            0,
            0,
            Vec::new(),
        ),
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
            "shims": {
                "dir": shims.dir.display().to_string(),
                "git_installed": shims.git_installed,
                "gh_installed": shims.gh_installed,
                "dir_in_path": shims.dir_in_path,
                "git_precedes_system": shims.git_precedes_system,
                "gh_precedes_system": shims.gh_precedes_system
            },
            "remote": {
                "origin_url": remote.origin_url,
                "hub_token_configured": remote.hub_token_configured,
                "hub_api_override": remote.hub_api_override
            },
            "repository": {
                "detected": in_repo,
                "object_format": obj_fmt,
                "ref_storage": ref_fmt,
                "lfs_store": has_lfs,
                "kinetic": {
                    "enabled": kinetic_enabled,
                    "journal_heads": kinetic_heads,
                    "workspaces": kinetic_workspaces,
                    "unresolved_conflicts": kinetic_conflicts,
                    "warnings": kinetic_warnings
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
        "  shims:           dir={} git={} gh={} in_path={} git_precedes={} gh_precedes={}",
        shims.dir.display(),
        shims.git_installed,
        shims.gh_installed,
        shims.dir_in_path,
        shims.git_precedes_system,
        shims.gh_precedes_system
    );
    println!(
        "  remote:          origin={} hub_token={}",
        remote.origin_url.as_deref().unwrap_or("none"),
        if remote.hub_token_configured {
            "configured"
        } else {
            "not configured"
        }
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
            for w in &kinetic_warnings {
                println!("    warning:       {w}");
            }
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
        let agent = ureq::Agent::config_builder()
            .timeout_connect(Some(std::time::Duration::from_secs(2)))
            .timeout_global(Some(std::time::Duration::from_secs(2)))
            .http_status_as_error(false)
            .build()
            .new_agent();
        match agent.get(&probe).call() {
            Ok(resp) => println!(
                "  self-host:       reachable ({probe} -> HTTP {})",
                resp.status().as_u16()
            ),
            Err(e) => println!("  self-host:       unreachable ({probe}: {e})"),
        }
    }
    if fix_mode {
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
