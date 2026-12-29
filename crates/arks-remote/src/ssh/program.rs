//! Which program is started for ssh, and which arguments it takes.
//!
//! Cite: `GIT_SSH`, `GIT_SSH_COMMAND` and `GIT_SSH_VARIANT` in
//! <https://git-scm.com/docs/git#_environment_variables>, and the variants in
//! <https://git-scm.com/docs/git-config#Documentation/git-config.txt-sshvariant>.

use super::resolve_effective_ssh_target_from_env;
use crate::error::RemoteError;
use crate::url::SshRemoteUrl;
use crate::win_shell;
use std::ffi::{OsStr, OsString};
use std::io;
use std::process::{Command, Stdio};

/// What the environment names.
enum Program {
    /// `GIT_SSH_COMMAND` or `ARKS_SSH_COMMAND`: a command for the shell.
    Shell(String),
    /// `GIT_SSH`: a program, started without a shell.
    File(OsString),
    /// Nothing: `ssh`.
    Ssh,
}

/// The arguments that a program for ssh takes.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Variant {
    /// `[-p <port>] [<user>@]<host> <command>`, and options of OpenSSH.
    OpenSsh,
    /// `-P` for the port.
    Plink,
    /// `-P` for the port, and `-batch`.
    TortoisePlink,
    /// `[<user>@]<host> <command>` alone.
    Simple,
}

impl Variant {
    /// What `GIT_SSH_VARIANT` says, `None` for `auto`. An unknown name counts as `ssh`.
    fn named(name: &str) -> Option<Self> {
        match name {
            "auto" => None,
            "plink" | "putty" => Some(Self::Plink),
            "tortoiseplink" => Some(Self::TortoisePlink),
            "simple" => Some(Self::Simple),
            _ => Some(Self::OpenSsh),
        }
    }

    /// What the name of the program says, `None` when the program has to be asked.
    fn of_program(program: &str) -> Option<Self> {
        let windows = cfg!(windows);
        let name = program
            .rsplit(|c| c == '/' || windows && c == '\\')
            .next()
            .unwrap_or(program)
            .to_ascii_lowercase();
        match name.strip_suffix(".exe").unwrap_or(&name) {
            "ssh" => Some(Self::OpenSsh),
            "plink" => Some(Self::Plink),
            "tortoiseplink" => Some(Self::TortoisePlink),
            _ => None,
        }
    }
}

impl Program {
    fn from_env() -> Self {
        let command =
            std::env::var("GIT_SSH_COMMAND").or_else(|_| std::env::var("ARKS_SSH_COMMAND"));
        match (command, std::env::var_os("GIT_SSH")) {
            (Ok(command), _) => Self::Shell(command),
            (Err(_), Some(file)) => Self::File(file),
            (Err(_), None) => Self::Ssh,
        }
    }

    /// The name that tells the variant.
    fn name(&self) -> String {
        match self {
            Self::Shell(command) => first_word(command),
            Self::File(file) => file.to_string_lossy().into_owned(),
            Self::Ssh => "ssh".to_string(),
        }
    }

    /// The program without arguments of ours.
    fn command(&self) -> Command {
        match self {
            // As git: `sh -c '<command> "$@"' <name> <argument>...`.
            Self::Shell(command) => {
                let mut c = win_shell::shell_command();
                c.arg("-c").arg(format!("{command} \"$@\"")).arg("sh");
                c
            }
            Self::File(file) => found(file),
            Self::Ssh => found(OsStr::new("ssh")),
        }
    }

    /// Ask a program with an unknown name whether it takes the options of OpenSSH: one that does
    /// ends `-G <host>` well.
    fn ask(&self, port: Option<u16>, host: &str, protocol_v2: bool) -> Variant {
        let mut c = self.command();
        c.arg("-G");
        add_options(&mut c, port, protocol_v2);
        c.arg(host);
        let status = self.run(c, |c| {
            c.stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
        });
        match status {
            Ok(status) if status.success() => Variant::OpenSsh,
            Ok(_) => Variant::Simple,
            Err(error) => {
                eprintln!("{}", self.not_started(&error));
                Variant::Simple
            }
        }
    }

    /// Run `c`, the program with its arguments. A script without a `#!` line is no program for
    /// the system: as with git, the shell runs it then. Its path is an argument of the shell.
    fn run<T>(&self, mut c: Command, go: fn(&mut Command) -> io::Result<T>) -> io::Result<T> {
        let file = match self {
            Self::File(file) => file.as_os_str(),
            Self::Ssh => OsStr::new("ssh"),
            Self::Shell(_) => return go(&mut c),
        };
        match go(&mut c) {
            Err(error) if is_no_program(&error) => {
                let mut shell = win_shell::shell_command();
                shell.arg("-c").arg("exec \"$0\" \"$@\"").arg(file);
                shell.args(c.get_args());
                shell.envs(
                    c.get_envs()
                        .filter_map(|(name, value)| Some((name, value?))),
                );
                go(&mut shell)
            }
            done => done,
        }
    }

    fn not_started(&self, error: &io::Error) -> String {
        let why = match error.kind() {
            io::ErrorKind::NotFound => "No such file or directory".to_string(),
            io::ErrorKind::PermissionDenied => "Permission denied".to_string(),
            _ => error.to_string(),
        };
        let name = self.name();
        match name.contains('/') {
            true => format!("fatal: cannot exec '{name}': {why}"),
            false => format!("error: cannot run {name}: {why}"),
        }
    }
}

/// The system knows no way to run the file (`ENOEXEC`, 8 on Linux, macOS and the BSDs).
fn is_no_program(error: &io::Error) -> bool {
    cfg!(unix) && error.raw_os_error() == Some(8)
}

/// Start the program for `url`. An address goes as it is written to a program that the
/// environment names; for `ssh` itself, arks reads the host, the user, the port and the key in
/// `~/.ssh/config`.
pub(super) fn start(
    url: &SshRemoteUrl,
    remote_cmd: &str,
    protocol_v2: bool,
) -> Result<std::process::Child, RemoteError> {
    let program = Program::from_env();
    let (host, port, identity) = match program {
        Program::Ssh => resolve_effective_ssh_target_from_env(url),
        _ => (url.destination(), url.port, None),
    };
    let variant = match std::env::var("GIT_SSH_VARIANT") {
        Ok(name) => Variant::named(&name),
        Err(_) => Variant::of_program(&program.name()),
    };
    let variant = variant.unwrap_or_else(|| program.ask(port, &host, protocol_v2));
    let mut c = program.command();
    if matches!(program, Program::Ssh) && variant == Variant::OpenSsh {
        c.arg("-o").arg("BatchMode=yes");
        if let Some(key) = identity {
            c.arg("-i").arg(key).arg("-o").arg("IdentitiesOnly=yes");
        }
    }
    add_arguments(&mut c, variant, port, protocol_v2)?;
    c.arg(&host).arg(remote_cmd);
    if protocol_v2 {
        c.env("GIT_PROTOCOL", "version=2");
    }
    let child = program.run(c, |c| {
        c.stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::inherit())
            .spawn()
    });
    child.map_err(|error| {
        eprintln!("{}", program.not_started(&error));
        RemoteError::Msg("unable to fork".into())
    })
}

/// The arguments before the host.
fn add_arguments(
    c: &mut Command,
    variant: Variant,
    port: Option<u16>,
    protocol_v2: bool,
) -> Result<(), RemoteError> {
    match variant {
        Variant::OpenSsh => {
            add_options(c, port, protocol_v2);
        }
        Variant::Plink => add_port(c, "-P", port),
        Variant::TortoisePlink => {
            c.arg("-batch");
            add_port(c, "-P", port);
        }
        Variant::Simple if port.is_some() => {
            let message = "ssh variant 'simple' does not support setting port";
            return Err(RemoteError::Msg(message.into()));
        }
        Variant::Simple => {}
    }
    Ok(())
}

/// The options of OpenSSH.
fn add_options(c: &mut Command, port: Option<u16>, protocol_v2: bool) {
    if protocol_v2 {
        c.arg("-o").arg("SendEnv=GIT_PROTOCOL");
    }
    add_port(c, "-p", port);
}

fn add_port(c: &mut Command, option: &str, port: Option<u16>) {
    if let Some(port) = port {
        c.arg(option).arg(port.to_string());
    }
}

/// On Windows, a bare name is looked for where Git for Windows and OpenSSH put their programs too.
fn found(program: &OsStr) -> Command {
    let there = program
        .to_str()
        .and_then(win_shell::resolve_windows_program);
    let mut c = Command::new(there.as_deref().map_or(program, |path| path.as_os_str()));
    win_shell::apply_windows_shell_path(&mut c);
    c
}

/// The first word of a command, without the quotes of the shell.
fn first_word(command: &str) -> String {
    let mut word = String::new();
    let mut quote = None;
    let mut chars = command.trim_start().chars();
    while let Some(c) = chars.next() {
        match (quote, c) {
            (Some(open), c) if c == open => quote = None,
            (None, '\'' | '"') => quote = Some(c),
            (None | Some('"'), '\\') => word.extend(chars.next()),
            (None, c) if c.is_whitespace() => break,
            _ => word.push(c),
        }
    }
    word
}

#[cfg(test)]
mod tests {
    use super::*;

    fn arguments(variant: Variant, port: Option<u16>, protocol_v2: bool) -> Vec<String> {
        let mut c = Command::new("x");
        add_arguments(&mut c, variant, port, protocol_v2).unwrap();
        c.get_args()
            .map(|a| a.to_string_lossy().into_owned())
            .collect()
    }

    #[test]
    fn each_variant_has_its_arguments() {
        let port = Some(22);
        assert_eq!(arguments(Variant::OpenSsh, port, false), ["-p", "22"]);
        let sent = ["-o", "SendEnv=GIT_PROTOCOL", "-p", "22"];
        assert_eq!(arguments(Variant::OpenSsh, port, true), sent);
        assert_eq!(arguments(Variant::Plink, port, true), ["-P", "22"]);
        let batch = ["-batch", "-P", "22"];
        assert_eq!(arguments(Variant::TortoisePlink, port, true), batch);
        assert!(arguments(Variant::Simple, None, true).is_empty());
        let refused = add_arguments(&mut Command::new("x"), Variant::Simple, port, false);
        assert_eq!(
            refused.unwrap_err().to_string(),
            "ssh variant 'simple' does not support setting port"
        );
    }

    #[test]
    fn the_name_of_the_program_tells_the_variant() {
        for (program, variant) in [
            ("ssh", Some(Variant::OpenSsh)),
            ("/usr/bin/ssh", Some(Variant::OpenSsh)),
            ("ssh.exe", Some(Variant::OpenSsh)),
            ("a/PLINK.EXE", Some(Variant::Plink)),
            ("TortoisePlink.exe", Some(Variant::TortoisePlink)),
            ("openssh", None),
            ("ssh/other", None),
        ] {
            assert_eq!(Variant::of_program(program), variant, "{program}");
        }
        let there = Variant::of_program(r"C:\tools\plink.exe");
        assert_eq!(there.is_some(), cfg!(windows));
    }

    #[test]
    fn a_command_goes_through_the_shell() {
        let program = Program::Shell("'/a b/ssh' -v".into());
        assert_eq!(program.name(), "/a b/ssh");
        let c = program.command();
        assert_eq!(c.get_program(), win_shell::resolve_windows_sh());
        let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy()).collect();
        assert_eq!(args, ["-c", "'/a b/ssh' -v \"$@\"", "sh"]);
        assert_eq!(first_word(r#"  "a \"b" c"#), "a \"b");
        assert_eq!(first_word(r"a\ b c"), "a b");
    }
}
