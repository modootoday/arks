//! `alias.*` expansion for names that are not commands.
//!
//! Git: a built-in command always wins over an alias of the same name; an
//! alias value is split like a shell command line and replaces the alias
//! name, and a value starting with `!` runs as a shell command from the top
//! of the work tree with the remaining arguments appended.
//! Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-alias>

use std::process::{Command, ExitCode};

/// What an alias value asks for.
pub enum Alias {
    /// Words that replace the alias name (the caller appends the arguments).
    Words(Vec<String>),
    /// `!<command>`: a shell command line.
    Shell(String),
}

/// The value configured for the alias `name`, if any (`-c alias.x=...` included).
pub fn value_of(name: &str) -> Option<String> {
    // Section and variable names cannot hold these; not a config lookup.
    if name.is_empty() || name.starts_with('-') || name.contains(['=', '\n']) {
        return None;
    }
    let cwd = std::env::current_dir().ok()?;
    arks_config::ConfigSet::load_discovered(&cwd).get(&format!("alias.{name}"))
}

/// What `help <alias>` says, and `<alias> --help` and `<alias> -h` before their help.
/// Cite: <https://git-scm.com/docs/git-help>
pub fn described(name: &str, value: &str) -> String {
    format!("'{name}' is aliased to '{value}'")
}

/// `<alias> --help`: the words of the help to show, or how it ended.
pub fn help_words(name: &str, value: &str) -> Result<Vec<String>, ExitCode> {
    if value.trim_start().starts_with('!') {
        println!("{}", described(name, value));
        return Err(ExitCode::SUCCESS);
    }
    eprintln!("{}", described(name, value));
    match split_command_line(value) {
        Ok(words) => Ok(words),
        Err(e) => {
            eprintln!("fatal: bad alias.{name} string: {e}");
            Err(ExitCode::from(128))
        }
    }
}

/// What the alias `name` with this value stands for.
pub fn parse(name: &str, value: &str) -> Result<Alias, String> {
    let value = value.trim_start();
    if let Some(shell) = value.strip_prefix('!') {
        return Ok(Alias::Shell(shell.to_string()));
    }
    match split_command_line(value) {
        Ok(words) if words.is_empty() => Err(format!("empty alias for {name}")),
        Ok(words) => Ok(Alias::Words(words)),
        Err(e) => Err(format!("bad alias.{name} string: {e}")),
    }
}

/// Split like Git's `split_cmdline`: blanks separate words, single quotes are
/// literal, double quotes allow backslash escapes, a backslash outside quotes
/// takes the next character literally.
pub fn split_command_line(line: &str) -> Result<Vec<String>, &'static str> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut in_word = false;
    let mut chars = line.chars();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_whitespace() => {
                if in_word {
                    words.push(std::mem::take(&mut cur));
                    in_word = false;
                }
            }
            '\'' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('\'') => break,
                        Some(c) => cur.push(c),
                        None => return Err("unclosed quote"),
                    }
                }
            }
            '"' => {
                in_word = true;
                loop {
                    match chars.next() {
                        Some('"') => break,
                        Some('\\') => match chars.next() {
                            Some(c) => cur.push(c),
                            None => return Err("cmdline ends with \\"),
                        },
                        Some(c) => cur.push(c),
                        None => return Err("unclosed quote"),
                    }
                }
            }
            '\\' => {
                in_word = true;
                match chars.next() {
                    Some(c) => cur.push(c),
                    None => return Err("cmdline ends with \\"),
                }
            }
            c => {
                in_word = true;
                cur.push(c);
            }
        }
    }
    if in_word {
        words.push(cur);
    }
    Ok(words)
}

/// Run a `!` alias: `sh -c '<command> "$@"' '<command>' <args>` from the top
/// of the work tree, with `GIT_PREFIX` naming the directory it was called in.
pub fn run_shell(command: &str, args: &[String]) -> ExitCode {
    let mut sh = Command::new(crate::cmd::bridge::proc::shell_path());
    sh.arg("-c")
        .arg(format!("{command} \"$@\""))
        .arg(command)
        .args(args);
    crate::util::apply_global_child_env(&mut sh);
    crate::util::export_named_repository(&mut sh);
    crate::cmd::pathspec_args::export_options(&mut sh);
    if let Ok(cwd) = std::env::current_dir()
        && let Ok(repo) = arks_repo::Repository::discover(&cwd)
        && let Some(top) = repo.work_tree()
    {
        let cwd = std::fs::canonicalize(&cwd).unwrap_or(cwd);
        let top_abs = std::fs::canonicalize(top).unwrap_or_else(|_| top.to_path_buf());
        let prefix = cwd
            .strip_prefix(&top_abs)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .filter(|p| !p.is_empty())
            .map(|p| format!("{p}/"))
            .unwrap_or_default();
        sh.env("GIT_PREFIX", prefix).current_dir(top);
    }
    match crate::cmd::bridge::proc::run(sh) {
        Ok(st) => ExitCode::from(crate::cmd::bridge::proc::code_of(&st).clamp(0, 255) as u8),
        Err(e) => {
            eprintln!("{e}");
            ExitCode::from(128)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::split_command_line;

    #[test]
    fn splits_like_a_shell_command_line() {
        let w = |s| split_command_line(s).unwrap();
        assert_eq!(w("commit -qam"), ["commit", "-qam"]);
        assert_eq!(w("  log   --format='%h %s' "), ["log", "--format=%h %s"]);
        assert_eq!(w(r#"commit -m "a \"b\" c""#), ["commit", "-m", "a \"b\" c"]);
        assert_eq!(w(r"grep a\ b ''"), ["grep", "a b", ""]);
        assert!(w("   ").is_empty());
        assert!(split_command_line("log 'x").is_err());
        assert!(split_command_line("log \\").is_err());
    }
}
