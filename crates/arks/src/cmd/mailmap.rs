//! `.mailmap` identity mapping: `%aN`, `log`, `shortlog`, `blame`, `check-mailmap` and others.
//!
//! Line forms: `Proper Name <commit@email>`, `<proper@email> <commit@email>`,
//! `Proper Name <proper@email> <commit@email>` and
//! `Proper Name <proper@email> Commit Name <commit@email>`; names and emails compare in any
//! case of letters.
//!
//! Primary: <https://git-scm.com/docs/gitmailmap>.

use arks_repo::Repository;
use std::collections::HashMap;
use std::path::Path;

/// What stands for a person, as far as an entry says it: name and email.
#[derive(Clone, Debug, Default)]
struct Proper(Option<String>, Option<String>);

impl Proper {
    /// A later entry counts for the parts that it names.
    fn add(&mut self, name: &str, email: Option<&str>) {
        let given = |text: &str| (!text.is_empty()).then(|| text.to_string());
        self.0 = given(name).or(self.0.take());
        self.1 = email.and_then(given).or(self.1.take());
    }
}

/// The entries for one email of commits.
#[derive(Clone, Debug, Default)]
struct Entries {
    any: Proper,
    /// By the name in the commit, in small letters; such an entry goes before `any`.
    named: HashMap<String, Proper>,
}

#[derive(Clone, Debug, Default)]
pub struct Mailmap {
    /// By the email in the commit, in small letters.
    emails: HashMap<String, Entries>,
}

/// The name and the email at the start of `text`, and what follows.
fn person(text: &str) -> Option<(&str, &str, &str)> {
    let (name, rest) = text.split_once('<')?;
    let (email, rest) = rest.split_once('>')?;
    Some((name.trim_ascii(), email, rest))
}

impl Mailmap {
    /// The file `.mailmap` at the top of the work tree, then `mailmap.blob`, which is
    /// `HEAD:.mailmap` in a bare repository, then `mailmap.file`.
    pub fn load(repo: &Repository, cfg: &arks_config::ConfigSet) -> Self {
        let mut map = Mailmap::default();
        let work = crate::util::work_tree(repo).ok();
        if let Some(work) = &work {
            let file = work.join(".mailmap");
            // See the notes of gitmailmap.
            if std::fs::symlink_metadata(&file).is_ok_and(|found| found.is_file()) {
                map.read(&file);
            }
        }
        let default = || repo.is_bare().then(|| "HEAD:.mailmap".to_string());
        if let Some(blob) = cfg.get("mailmap.blob").or_else(default)
            && let Ok(id) = crate::cmd::shared::resolve_rev(repo, &blob)
            && let Ok(object) = repo.get_object(&id)
            && object.kind == arks_object::ObjectKind::Blob
        {
            map.add(&object.payload);
        }
        if let Some(file) = cfg.get_path("mailmap.file") {
            map.read(&work.unwrap_or_default().join(file));
        }
        map
    }

    fn read(&mut self, file: &Path) {
        if let Ok(bytes) = std::fs::read(file) {
            self.add(&bytes);
        }
    }

    /// Add the lines of a mailmap.
    pub fn add(&mut self, bytes: &[u8]) {
        for line in String::from_utf8_lossy(bytes).lines() {
            if !line.starts_with('#') {
                self.add_line(line);
            }
        }
    }

    fn add_line(&mut self, line: &str) {
        let Some((name, email, rest)) = person(line) else {
            return;
        };
        let second = person(rest);
        let in_commit = second.map_or(email, |(_, email, _)| email);
        let entries = self
            .emails
            .entry(in_commit.to_ascii_lowercase())
            .or_default();
        match second {
            None => entries.any.add(name, None),
            Some(("", _, _)) => entries.any.add(name, Some(email)),
            Some((old, _, _)) => entries
                .named
                .entry(old.to_ascii_lowercase())
                .or_default()
                .add(name, Some(email)),
        }
    }

    /// `name <email>`, mapped when there is a mailmap.
    pub fn person(map: Option<&Self>, who: &arks_object::Signature) -> String {
        let (name, email) = match map {
            Some(map) => map.map(&who.name, &who.email),
            None => (who.name.clone(), who.email.clone()),
        };
        format!("{name} <{email}>")
    }

    /// Mapped `(name, email)`.
    pub fn map(&self, name: &str, email: &str) -> (String, String) {
        let found = self.emails.get(&email.to_ascii_lowercase()).map(|entries| {
            let named = entries.named.get(&name.to_ascii_lowercase());
            named.unwrap_or(&entries.any)
        });
        let Proper(new_name, new_email) = found.cloned().unwrap_or_default();
        (
            new_name.unwrap_or_else(|| name.to_string()),
            new_email.unwrap_or_else(|| email.to_string()),
        )
    }
}
