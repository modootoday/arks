//! `alias.*` expansion for names that are not commands.
//!
//! Git: a built-in command always wins over an alias of the same name; an
//! alias value is split like a shell command line and replaces the alias
//! name, and a value starting with `!` runs as a shell command from the top
//! of the work tree with the remaining arguments appended. An alias is
//! `alias.<name>` or `alias.<name>.command`; the later one of the two counts.
//! Cite: <https://git-scm.com/docs/git-config#Documentation/git-config.txt-alias>

use crate::cmd::whitespace::last_value;
use crate::error::CliResult;
use arks_repo::GitDirKind;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, ExitStatus};

/// What an alias value asks for.
pub enum Alias {
    /// Words that replace the alias name (the caller appends the arguments).
    Words(Vec<String>),
    /// `!<command>`: a shell command line.
    Shell(String),
}

/// The value configured for the alias `name`, if any (`-c alias.x=...` included). A key without
/// a value is an error.
pub fn value_of(name: &str) -> CliResult<Option<String>> {
    // Section and variable names cannot hold these; not a config lookup.
    if name.is_empty() || name.starts_with('-') || name.contains(['=', '\n']) {
        return Ok(None);
    }
    let Ok(cwd) = std::env::current_dir() else {
        return Ok(None);
    };
    let config = arks_config::ConfigSet::load_discovered(&cwd);
    let (plain, command) = (plain_key(name), format!("alias.{name}.command"));
    let last = config.entries().iter().rev().find_map(|entry| {
        let named = entry.key == command || (entry.key == plain && !is_command_key(&plain));
        named.then_some(&entry.key)
    });
    match last {
        Some(key) => last_value(&config, key),
        None => Ok(None),
    }
}

/// `alias.<name>` as the configuration spells it: only a part between two dots has a case.
fn plain_key(name: &str) -> String {
    match name.rsplit_once('.') {
        Some((middle, last)) => format!("alias.{middle}.{}", last.to_ascii_lowercase()),
        None => format!("alias.{}", name.to_ascii_lowercase()),
    }
}

/// Whether `key` is an `alias.<name>.command`, which is the alias `<name>`.
fn is_command_key(key: &str) -> bool {
    key.strip_suffix(".command")
        .is_some_and(|k| k.contains('.'))
}

/// What `help <alias>` says, and `<alias> --help` and `<alias> -h` before their help.
/// Cite: <https://git-scm.com/docs/git-help>
pub fn described(name: &str, value: &str) -> String {
    format!("'{name}' is aliased to '{value}'")
}

/// `<alias> --help`: the words of the help to show, or how it ended.
pub fn help_words(name: &str, value: &str) -> Result<Vec<String>, ExitCode> {
    if value.starts_with('!') {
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
    if let Some(shell) = value.strip_prefix('!') {
        return Ok(Alias::Shell(shell.to_string()));
    }
    match split_command_line(value) {
        Ok(words) => Ok(Alias::Words(words)),
        Err(e) => Err(format!("bad alias.{name} string: {e}")),
    }
}

/// An alias that was called as `name` leads to `command`, which is none.
pub fn leads_nowhere(name: &str, command: &str) -> ExitCode {
    eprintln!("expansion of alias '{name}' failed; '{command}' is not a git command");
    ExitCode::from(1)
}

/// The global options that are handed on to every program, which an alias cannot do.
const FOR_PROGRAMS: [&str; 18] = [
    "-P",
    "--no-pager",
    "-C",
    "--git-dir",
    "--work-tree",
    "--namespace",
    "--bare",
    "--attr-source",
    "--no-replace-objects",
    "--no-optional-locks",
    "--no-lazy-fetch",
    "--no-advice",
    "--literal-pathspecs",
    "--no-literal-pathspecs",
    "--glob-pathspecs",
    "--noglob-pathspecs",
    "--icase-pathspecs",
    "--no-icase-pathspecs",
];

/// The word after the global options at the front of the alias `alias`, called as `name`; an
/// option that git does not take there ends the command.
pub fn command_word<'w>(
    name: &str,
    alias: &str,
    words: &'w [String],
) -> Result<&'w String, ExitCode> {
    let mut rest = words;
    while let Some(word) = rest.first() {
        let option = word
            .split_once('=')
            .map_or(word.as_str(), |(option, _)| option);
        let taken = match option {
            _ if !word.starts_with('-') => return Ok(word),
            // The parser of the options says that the value is missing.
            "-c" | "--config-env" if word == option && rest.len() == 1 => return Ok(word),
            "-c" | "--config-env" if word == option => 2,
            "--config-env" | "--exec-path" | "-p" | "--paginate" | "--at-op" => 1,
            "--html-path" | "--man-path" | "--info-path" => return Ok(word),
            "-v" | "--version" | "-h" | "--help" => return Err(leads_nowhere(name, word)),
            _ if FOR_PROGRAMS.contains(&option) => {
                eprintln!("fatal: alias '{alias}' changes environment variables.");
                eprintln!("You can use '!git' in the alias to do this");
                return Err(ExitCode::from(128));
            }
            _ => {
                eprintln!("unknown option: {word}");
                return Err(ExitCode::from(129));
            }
        };
        if word == "--exec-path" {
            return Ok(word);
        }
        rest = &rest[taken..];
    }
    eprintln!("fatal: empty alias for {alias}");
    Err(ExitCode::from(128))
}

/// Split like Git's `split_cmdline`: blanks separate words, single quotes are
/// literal, double quotes allow backslash escapes, a backslash outside quotes
/// takes the next character literally. Blanks at the beginning or at the end
/// leave an empty word there.
pub fn split_command_line(line: &str) -> Result<Vec<String>, &'static str> {
    let mut words = Vec::new();
    let mut cur = String::new();
    let mut chars = line.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            c if c.is_ascii_whitespace() => {
                while chars.next_if(char::is_ascii_whitespace).is_some() {}
                words.push(std::mem::take(&mut cur));
            }
            '\'' => loop {
                match chars.next() {
                    Some('\'') => break,
                    Some(c) => cur.push(c),
                    None => return Err("unclosed quote"),
                }
            },
            '"' => loop {
                match chars.next() {
                    Some('"') => break,
                    Some('\\') => match chars.next() {
                        Some(c) => cur.push(c),
                        None => return Err("cmdline ends with \\"),
                    },
                    Some(c) => cur.push(c),
                    None => return Err("unclosed quote"),
                }
            },
            '\\' => match chars.next() {
                Some(c) => cur.push(c),
                None => return Err("cmdline ends with \\"),
            },
            c => {
                cur.push(c);
            }
        }
    }
    words.push(cur);
    Ok(words)
}

/// Run the `!` alias `name`: `sh -c '<command> "$@"' '<command>' <args>`, or the program itself
/// where the command has no character that means something to a shell.
pub fn run_shell(name: &str, command: &str, args: &[String]) -> ExitCode {
    // Cite: https://pubs.opengroup.org/onlinepubs/9799919799/utilities/V3_chap02.html (2.2)
    let quoted = |c: char| c.is_whitespace() || "|&;<>()$`\\\"'*?[]#~=%".contains(c);
    let direct = cfg!(unix) && !command.contains(quoted);
    let mut program = if direct {
        Command::new(command)
    } else {
        let mut sh = Command::new(crate::cmd::bridge::proc::shell_path());
        sh.arg("-c").arg(format!("{command} \"$@\"")).arg(command);
        sh
    };
    program.args(args);
    crate::util::apply_global_child_env(&mut program);
    crate::cmd::pathspec_args::export_options(&mut program);
    if let Some(settings) = crate::cmd::bridge::proc::config_parameters() {
        program.env("GIT_CONFIG_PARAMETERS", settings);
    }
    name_the_repository(&mut program);
    let _ = std::io::stdout().flush();
    match program.status() {
        Ok(status) => {
            if let Some(signal) = loud_signal(&status) {
                eprintln!("error: {command} died of signal {signal}");
            }
            let code = crate::cmd::bridge::proc::code_of(&status);
            ExitCode::from(code.clamp(0, 255) as u8)
        }
        Err(e) => {
            let why = crate::cmd::mail::plain_io(&e);
            if e.kind() == std::io::ErrorKind::NotFound && !command.contains('/') {
                eprintln!("error: cannot run {command}: {why}");
            } else {
                eprintln!("fatal: cannot exec '{command}': {why}");
            }
            eprintln!("fatal: while expanding alias '{name}': '{command}': {why}");
            ExitCode::from(128)
        }
    }
}

/// The signal that ended a program, except for those that a user or a closed pipe sends.
fn loud_signal(status: &ExitStatus) -> Option<i32> {
    #[cfg(unix)]
    {
        use std::os::unix::process::ExitStatusExt;
        const SILENT: [i32; 3] = [2, 3, 13];
        status.signal().filter(|signal| !SILENT.contains(signal))
    }
    #[cfg(not(unix))]
    {
        let _ = status;
        None
    }
}

/// The directory of a `!` alias and the variables that name the repository: it runs at the top of
/// the work tree, with the way back in `GIT_PREFIX`, or where it was called if that is outside.
/// `GIT_DIR` is there when the repository cannot be found from that place alone.
fn name_the_repository(program: &mut Command) {
    let real = |path: &Path| {
        let path = std::fs::canonicalize(path).unwrap_or_else(|_| path.to_path_buf());
        arks_repo::without_verbatim_prefix(path)
    };
    program.env("GIT_PREFIX", "");
    if let Some(dir) = crate::util::asked_work_tree() {
        program.env("GIT_WORK_TREE", dir);
    }
    let given = crate::util::effective_git_dir();
    if let Some(dir) = &given {
        program.env("GIT_DIR", dir);
    }
    let (Ok(cwd), Ok(repo)) = (crate::util::cwd(), crate::util::open_repo()) else {
        return;
    };
    let (cwd, git_dir) = (real(&cwd), real(repo.git_dir()));
    let top = repo.work_tree().map(real);
    let below = top.as_ref().and_then(|top| cwd.strip_prefix(top).ok());
    let below = below.filter(|path| !path.as_os_str().is_empty());
    if let (Some(top), Some(below)) = (&top, below) {
        let prefix = below.to_string_lossy().replace('\\', "/");
        program
            .current_dir(top)
            .env("GIT_PREFIX", format!("{prefix}/"));
    }
    let moved = below.is_some();
    // A short name, as long as it leads there.
    let short = |name: &str| {
        let leads = !moved && real(&cwd.join(name)) == git_dir;
        Some(if leads {
            PathBuf::from(name)
        } else {
            git_dir.clone()
        })
    };
    let named = match (
        &given,
        arks_repo::discover(&cwd).ok().map(|found| found.kind),
    ) {
        (Some(dir), _) if moved && dir.is_relative() => Some(git_dir.clone()),
        // A `.git` file.
        (Some(dir), _) => cwd.join(dir).is_file().then(|| git_dir.clone()),
        (None, Some(GitDirKind::Bare)) => short("."),
        (None, Some(GitDirKind::DotGitFile)) => Some(git_dir.clone()),
        (None, _) if crate::util::work_tree_is_configured(&repo) => short(".git"),
        (None, _) => None,
    };
    if let Some(dir) = named {
        program.env("GIT_DIR", crate::cmd::hooks::hook_env_path(&dir));
    }
}

#[cfg(test)]
mod tests {
    use super::split_command_line;

    #[test]
    fn splits_like_a_shell_command_line() {
        let w = |s| split_command_line(s).unwrap();
        assert_eq!(w("commit -qam"), ["commit", "-qam"]);
        assert_eq!(w("log   --format='%h %s'"), ["log", "--format=%h %s"]);
        assert_eq!(w("  log -1\t "), ["", "log", "-1", ""]);
        assert_eq!(w(r#"commit -m "a \"b\" c""#), ["commit", "-m", "a \"b\" c"]);
        assert_eq!(w(r"grep a\ b ''"), ["grep", "a b", ""]);
        assert_eq!(w(""), [""]);
        assert!(split_command_line("log 'x").is_err());
        assert!(split_command_line("log \\").is_err());
    }
}
