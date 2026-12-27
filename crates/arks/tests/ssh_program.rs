//! `GIT_SSH` names the program for ssh, `GIT_SSH_VARIANT` its arguments.
//!
//! Cite: <https://git-scm.com/docs/git#_environment_variables>. The rows are measured with git
//! 2.43.0 and 2.56.1. The programs are scripts that write their arguments down and connect nowhere.
#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::process::Command;
use tempfile::TempDir;

struct Place {
    tmp: TempDir,
}

impl Place {
    /// Each program writes its name and its arguments. `old` does not know `-G`.
    fn new() -> Self {
        let tmp = TempDir::new().unwrap();
        for name in [
            "ssh",
            "other",
            "old",
            "plink",
            "PLINK.EXE",
            "tortoiseplink",
            "a b",
        ] {
            let known = if name == "old" { 1 } else { 0 };
            let text = format!(
                "#!/bin/sh\nprintf '{name}' >>\"$HOME/log\"\nprintf ' <%s>' \"$@\" >>\"$HOME/log\"\n\
                 echo >>\"$HOME/log\"\n[ \"$1\" = -G ] && exit {known}\nexit 3\n"
            );
            let path = tmp.path().join(name);
            fs::write(&path, text).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
        }
        Self { tmp }
    }

    /// What was started for `address`, and what was said. `~/` in a value is this place.
    fn asked(&self, address: &str, env: &[(&str, &str)]) -> (String, String) {
        let home = self.tmp.path();
        let path = std::env::var("PATH").unwrap();
        let mut command = Command::new(env!("CARGO_BIN_EXE_arks"));
        command
            .args(["ls-remote", address])
            .current_dir(home)
            .env("ARKS_PERSONALITY", "git")
            .env("HOME", home)
            .env("PATH", format!("{}:{path}", home.display()))
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env(
                "GIT_CONFIG_GLOBAL",
                concat!(env!("CARGO_MANIFEST_DIR"), "/tests/stock-git.config"),
            );
        for name in ["GIT_SSH", "GIT_SSH_COMMAND", "GIT_SSH_VARIANT", "GIT_DIR"] {
            command.env_remove(name);
        }
        for (name, value) in env {
            command.env(name, value.replace("~/", &format!("{}/", home.display())));
        }
        let out = command.output().unwrap();
        assert_eq!(out.status.code(), Some(128), "{env:?}: {out:?}");
        let log = home.join("log");
        // `-o` with a value has to do with the protocol, or with `ssh` alone.
        let started = fs::read_to_string(&log)
            .unwrap_or_default()
            .replace(" <-o> <SendEnv=GIT_PROTOCOL>", "")
            .replace(" <-o> <BatchMode=yes>", "");
        let _ = fs::remove_file(log);
        (started, String::from_utf8_lossy(&out.stderr).into_owned())
    }
}

const WITH_PORT: &str = "ssh://u@h:22/b";
const PACK: &str = "<git-upload-pack '/b'>\n";

#[test]
fn a_command_comes_before_a_program_and_that_before_ssh() {
    let place = Place::new();
    for (env, name) in [
        (&[][..], "ssh"),
        (&[("GIT_SSH", "~/a b")], "a b"),
        (&[("GIT_SSH", "plink")], "plink"),
        (&[("GIT_SSH_COMMAND", "~/other")], "other"),
        (
            &[("GIT_SSH_COMMAND", "~/other"), ("GIT_SSH", "plink")],
            "other",
        ),
        (&[("GIT_SSH_COMMAND", "'~/a b'")], "a b"),
    ] {
        let (started, _) = place.asked("ssh://u@h/b", env);
        let last = started.lines().last().unwrap_or_default();
        assert_eq!(
            format!("{last}\n"),
            format!("{name} <u@h> {PACK}"),
            "{env:?}"
        );
    }
}

#[test]
fn the_variant_states_the_arguments() {
    let place = Place::new();
    for (variant, options) in [
        ("ssh", "<-p> <22>"),
        ("plink", "<-P> <22>"),
        ("putty", "<-P> <22>"),
        ("tortoiseplink", "<-batch> <-P> <22>"),
        ("unknown", "<-p> <22>"),
        ("PLINK", "<-p> <22>"),
        ("", "<-p> <22>"),
    ] {
        for of in ["GIT_SSH", "GIT_SSH_COMMAND"] {
            let env = [(of, "~/other"), ("GIT_SSH_VARIANT", variant)];
            let (started, _) = place.asked(WITH_PORT, &env);
            assert_eq!(started, format!("other {options} <u@h> {PACK}"), "{env:?}");
        }
    }
    let (started, _) = place.asked(WITH_PORT, &[("GIT_SSH_VARIANT", "plink")]);
    assert_eq!(started, format!("ssh <-P> <22> <u@h> {PACK}"));

    let env = [("GIT_SSH", "~/other"), ("GIT_SSH_VARIANT", "simple")];
    let (started, _) = place.asked("ssh://h/b", &env);
    assert_eq!(started, format!("other <h> {PACK}"));
    let (started, said) = place.asked(WITH_PORT, &env);
    assert_eq!(started, "");
    let refused = "fatal: ssh variant 'simple' does not support setting port";
    assert!(said.contains(refused), "{said}");
}

#[test]
fn without_a_variant_the_name_decides_or_the_program_is_asked() {
    let place = Place::new();
    let asked = format!("other <-G> <-p> <22> <u@h>\nother <-p> <22> <u@h> {PACK}");
    for (program, started) in [
        ("~/ssh", format!("ssh <-p> <22> <u@h> {PACK}")),
        ("~/plink", format!("plink <-P> <22> <u@h> {PACK}")),
        ("~/PLINK.EXE", format!("PLINK.EXE <-P> <22> <u@h> {PACK}")),
        (
            "~/tortoiseplink",
            format!("tortoiseplink <-batch> <-P> <22> <u@h> {PACK}"),
        ),
        ("~/other", asked.clone()),
        ("~/old", "old <-G> <-p> <22> <u@h>\n".to_string()),
    ] {
        for of in ["GIT_SSH", "GIT_SSH_COMMAND"] {
            let (log, _) = place.asked(WITH_PORT, &[(of, program)]);
            assert_eq!(log, started, "{of}={program}");
        }
    }
    let env = [("GIT_SSH", "~/other"), ("GIT_SSH_VARIANT", "auto")];
    assert_eq!(place.asked(WITH_PORT, &env).0, asked);
    let (log, _) = place.asked("ssh://h/b", &[("GIT_SSH", "~/old")]);
    assert_eq!(log, format!("old <-G> <h>\nold <h> {PACK}"));
}

#[test]
fn a_program_that_is_not_there() {
    let place = Place::new();
    for (program, missing) in [
        ("no-such-program", "error: cannot run no-such-program: "),
        (
            "./no-such-program",
            "fatal: cannot exec './no-such-program': ",
        ),
    ] {
        let (log, said) = place.asked("ssh://h/b", &[("GIT_SSH", program)]);
        assert_eq!(log, "");
        let missing = format!("{missing}No such file or directory\n");
        assert!(said.contains(&missing), "{said}");
        assert!(said.contains("fatal: unable to fork"), "{said}");
    }
}

#[test]
fn a_script_without_its_first_line_runs_in_the_shell() {
    let place = Place::new();
    for name in ["ssh", "a b"] {
        let path = place.tmp.path().join(name);
        let text = fs::read_to_string(&path).unwrap();
        fs::write(&path, text.strip_prefix("#!/bin/sh\n").unwrap()).unwrap();
    }
    let ssh = format!("ssh <-p> <22> <u@h> {PACK}");
    assert_eq!(place.asked(WITH_PORT, &[("GIT_SSH", "~/ssh")]).0, ssh);
    assert_eq!(place.asked(WITH_PORT, &[("GIT_SSH", "ssh")]).0, ssh);
    let other = format!("a b <-G> <-p> <22> <u@h>\na b <-p> <22> <u@h> {PACK}");
    assert_eq!(place.asked(WITH_PORT, &[("GIT_SSH", "~/a b")]).0, other);
}
