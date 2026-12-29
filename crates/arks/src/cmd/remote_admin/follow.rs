//! The settings that name a remote or its refs, when the remote gets another name or goes.

use crate::cmd::config::{Change, Key, ManyValues};
use arks_config::{ConfigScope, ConfigSet};

/// A setting of which the value is the name of the remote.
pub(super) enum Follower {
    /// `branch.<name>.remote`.
    Branch(String),
    /// `branch.<name>.pushRemote`.
    Push(String),
    /// `remote.pushDefault`.
    Default,
}

impl Follower {
    /// The settings that name `remote`. Of several values the last one counts.
    pub(super) fn all(cfg: &ConfigSet, remote: &str) -> Vec<Self> {
        let mut found = Vec::new();
        let mut seen: Vec<&str> = Vec::new();
        for entry in cfg.entries() {
            let key = &entry.key;
            let Some((branch, name)) = key
                .strip_prefix("branch.")
                .and_then(|rest| rest.rsplit_once('.'))
                .filter(|(_, name)| matches!(*name, "remote" | "pushremote"))
            else {
                continue;
            };
            if seen.contains(&key.as_str()) {
                eprintln!("warning: more than one {key}");
                continue;
            }
            seen.push(key);
            if cfg.get(key).as_deref() == Some(remote) {
                found.push(match name {
                    "remote" => Self::Branch(branch.into()),
                    _ => Self::Push(branch.into()),
                });
            }
        }
        // Only the files of the repository are changed.
        let of_repository = |scope| matches!(scope, ConfigScope::Local | ConfigScope::Worktree);
        let default = cfg
            .entries()
            .iter()
            .rfind(|e| e.key == "remote.pushdefault");
        if default.is_some_and(|e| of_repository(e.scope) && e.value.as_deref() == Some(remote)) {
            found.push(Self::Default);
        }
        found
    }

    /// The setting as messages name it.
    pub(super) fn typed(&self) -> String {
        match self {
            Self::Branch(name) => format!("branch.{name}.remote"),
            Self::Push(name) => format!("branch.{name}.pushRemote"),
            Self::Default => "remote.pushDefault".into(),
        }
    }

    fn key(&self) -> Key {
        match self {
            Self::Branch(name) => Key::of("branch", name, "remote"),
            Self::Push(name) => Key::of("branch", name, "pushRemote"),
            Self::Default => Key::in_section("remote", "pushDefault"),
        }
    }

    /// Lets the setting name `new`. An error if it has several values and git ends there.
    pub(super) fn rename(&self, file: &mut Change, new: &str) -> Result<(), ManyValues> {
        let key = self.key();
        let done = file.set(&key, new, None).inspect_err(|_| warn(&key));
        match self {
            Self::Default => Ok(()),
            _ => done,
        }
    }

    /// Takes the setting away, and with the remote of a branch what it merges. One with several
    /// values stays, with a warning.
    pub(super) fn remove(&self, file: &mut Change) {
        let merge = match self {
            Self::Branch(name) => Some(Key::of("branch", name, "merge")),
            _ => None,
        };
        for key in [Some(self.key()), merge].into_iter().flatten() {
            if file.unset(&key).is_err() {
                warn(&key);
            }
        }
    }
}

fn warn(key: &Key) {
    eprintln!("warning: {} has multiple values", key.lower());
}

/// Whether the refspec stores refs below `refs`, which ends with a slash.
pub(super) fn ends_in(spec: &str, refs: &str) -> bool {
    spec.contains(&format!(":{refs}"))
}

/// Writes the refspecs of the remote again: those that end in the refs of `old` end in the refs
/// of `new`. The others stay as they are, and git names them.
pub(super) fn rename_specs(file: &mut Change, specs: &[String], old: &str, new: &str) {
    let key = Key::of("remote", new, "fetch");
    let from = format!("refs/remotes/{old}/");
    let to = format!("refs/remotes/{new}/");
    if !specs.is_empty() {
        file.unset_all(&key, None);
    }
    for spec in specs {
        if ends_in(spec, &from) {
            file.add(
                &key,
                &spec.replacen(&format!(":{from}"), &format!(":{to}"), 1),
            );
            continue;
        }
        eprintln!(
            "warning: Not updating non-default fetch refspec\n\t{spec}\n\tPlease update the configuration manually if necessary."
        );
        file.add(&key, spec);
    }
}
