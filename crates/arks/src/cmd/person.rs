//! Who stands in a line of a reflog, and who made an entry of the stash.
//!
//! A commit without a name and an address is refused. A line of a log is not: what is not set
//! comes from the account and the host, whatever `user.useConfigOnly` says.
//!
//! Cite: git-commit-tree(1) "COMMIT INFORMATION", git-config(1) `user.name`, `author.name`,
//! `committer.name`, <https://git-scm.com/docs/git-commit-tree>.

use crate::cmd::shared::ident_date;
use crate::error::{CliError, CliResult};
use account::Account;
use arks_config::{ConfigSet, IdentError, IdentRole};
use arks_object::Signature;

mod account;

/// The person and the date of a reflog line. The line is made first, before the ref is
/// written, and only when one is due.
pub(crate) fn log_identity() -> CliResult<Signature> {
    let date = ident_date(IdentRole::Committer)?;
    let cfg = config();
    // With only an author, the other half of that person is empty and not made up.
    let half = |part: &str| {
        let is_set = |section: &str| cfg.get(&format!("{section}.{part}")).is_some();
        (is_set("author") || is_set("committer")).then(String::new)
    };
    let name = set(&cfg, IdentRole::Committer, "name").or_else(|| half("name"));
    let name = match name {
        Some(name) if name.is_empty() => Account::own().login,
        Some(name) => name,
        None => Account::own().full_name(),
    };
    let email = set(&cfg, IdentRole::Committer, "email")
        .or_else(|| half("email"))
        .or_else(|| variable("EMAIL").filter(|email| !email.is_empty()))
        .unwrap_or_else(|| Account::own().address());
    Ok(signature(&name, &email, date))
}

const OMIT: &str = "Omit --global to set the identity only in this repository.";

/// The person that is set, with `name` and `email` for the parts that are not. `EMAIL` does not
/// count. An empty name is refused.
pub(crate) fn identity_or(role: IdentRole, name: &str, email: &str) -> CliResult<Signature> {
    let date = ident_date(role)?;
    let cfg = config();
    let email = set(&cfg, role, "email").unwrap_or_else(|| email.to_string());
    let own = set(&cfg, role, "name");
    let who = signature(own.as_deref().unwrap_or(name), &email, date);
    if own.is_some_and(|name| name.is_empty()) {
        let why = format!("fatal: empty ident name (for <{}>) not allowed", who.email);
        let help = match variable(&format!("{}_NAME", prefix(role))) {
            Some(_) => String::new(),
            None => format!("{}\n{}\n\n", IdentError { role }, OMIT),
        };
        return Err(CliError::Exit(128, format!("{help}{why}")));
    }
    Ok(who)
}

fn prefix(role: IdentRole) -> &'static str {
    match role {
        IdentRole::Author => "GIT_AUTHOR",
        IdentRole::Committer => "GIT_COMMITTER",
    }
}

fn config() -> ConfigSet {
    let cwd = std::env::current_dir().unwrap_or_else(|_| ".".into());
    ConfigSet::load_discovered(&cwd)
}

/// The `name` or `email` of `role`: the variable, else the section of the role unless that is
/// empty, else `user`. `Some` of an empty text when it is set to nothing.
fn set(cfg: &ConfigSet, role: IdentRole, part: &str) -> Option<String> {
    let section = match role {
        IdentRole::Author => "author",
        IdentRole::Committer => "committer",
    };
    let own = || cfg.get(&format!("{section}.{part}"));
    variable(&format!("{}_{}", prefix(role), part.to_uppercase()))
        .or_else(|| own().filter(|text| !text.is_empty()))
        .or_else(|| cfg.get(&format!("user.{part}")))
}

fn variable(name: &str) -> Option<String> {
    std::env::var_os(name).map(|text| text.to_string_lossy().into_owned())
}

fn signature(name: &str, email: &str, (timestamp, timezone): (i64, String)) -> Signature {
    Signature {
        name: clean(name),
        email: clean(email),
        timestamp,
        timezone,
    }
}

/// Without the marks at both ends that git takes away, and without what would end the field.
fn clean(text: &str) -> String {
    let mark = |c: char| c <= ' ' || ",:;<>\"\\'".contains(c);
    let text = text.trim_matches(mark);
    text.chars().filter(|c| !"\n<>".contains(*c)).collect()
}

#[cfg(test)]
mod tests {
    use super::clean;

    #[test]
    fn marks_at_the_ends_go_away() {
        for (text, want) in [
            (" .,N, Jr. ", ".,N, Jr."),
            ("a<b>c\nd", "abcd"),
            ("<e@x>", "e@x"),
            ("  ", ""),
            ("\u{e9};", "\u{e9}"),
        ] {
            assert_eq!(clean(text), want, "{text:?}");
        }
    }
}
