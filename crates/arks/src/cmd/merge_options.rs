//! What the configuration says about a merge before the command line does: `merge.ff`, `pull.ff`
//! and `branch.<name>.mergeOptions`.
//!
//! Primary: <https://git-scm.com/docs/git-merge> (CONFIGURATION),
//! <https://git-scm.com/docs/git-config> (`pull.ff`).

use crate::cmd::opt_parse::{Item, Mode, Parsed, parse};
use crate::error::{CliError, CliResult};
use arks_config::ConfigSet;
use arks_refs::RefTarget;
use arks_repo::Repository;

/// Ends a merge that makes a commit before it changes a file, where the committer has no name.
pub(crate) fn needs_a_committer() -> CliResult<()> {
    let known = crate::cmd::shared::committer_signature();
    known.map(|_| ()).map_err(unknown)
}

/// The exit status 128 for a person without a name.
pub(crate) fn unknown(e: CliError) -> CliError {
    match e {
        CliError::Msg(text) => CliError::Exit(128, text),
        other => other,
    }
}

/// Whether a merge may, must or must not be a fast-forward.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Ff {
    Allow,
    Only,
    Never,
}

impl Ff {
    /// `true`, `false` or `only`; nothing for any other word. The word `only` has one spelling,
    /// a boolean has all of them.
    fn of(value: &str) -> Option<Self> {
        match value {
            "only" => Some(Ff::Only),
            _ => arks_config::parse_bool(value)
                .map(|allow| if allow { Ff::Allow } else { Ff::Never }),
        }
    }

    /// The last of `--ff`, `--no-ff` and `--ff-only`.
    pub(crate) fn asked(p: &Parsed) -> Option<Self> {
        p.opts().rev().find_map(|(key, _, neg)| match (key, neg) {
            ("ff", false) => Some(Ff::Allow),
            ("ff", true) => Some(Ff::Never),
            ("ff-only", _) => Some(Ff::Only),
            _ => None,
        })
    }

    /// `merge.ff`; a word that says nothing is passed over.
    pub(crate) fn of_merges(config: &ConfigSet) -> Self {
        let value = config.get("merge.ff");
        value.and_then(|value| Ff::of(&value)).unwrap_or(Ff::Allow)
    }

    /// `pull.ff`, which comes before `merge.ff`.
    pub(crate) fn of_pulls(config: &ConfigSet) -> CliResult<Option<Self>> {
        let Some(value) = config.get("pull.ff") else {
            return Ok(None);
        };
        match Ff::of(&value) {
            Some(ff) => Ok(Some(ff)),
            None => Err(CliError::fatal(format!(
                "invalid value for 'pull.ff': '{value}'"
            ))),
        }
    }
}

/// The options in `branch.<name>.mergeOptions` of the current branch. They stand before those of
/// the command line; words that are not options do not count.
pub(crate) fn of_branch(repo: &Repository, config: &ConfigSet) -> CliResult<Vec<Item>> {
    let Ok(RefTarget::Symbolic(name)) = repo.head_target() else {
        return Ok(Vec::new());
    };
    let Some(branch) = name.strip_prefix("refs/heads/") else {
        return Ok(Vec::new());
    };
    let key = format!("branch.{branch}.mergeoptions");
    let Some(line) = config.get(&key) else {
        return Ok(Vec::new());
    };
    let words = crate::factory::alias::split_command_line(&line).map_err(|why| {
        CliError::fatal(format!("Bad branch.{branch}.mergeoptions string: {why}"))
    })?;
    let words: Vec<String> = words.into_iter().filter(|word| !word.is_empty()).collect();
    let options = crate::cmd::porcelain_opts::MERGE;
    let mut items = parse("merge", &words, options, Mode::default())?.items;
    items.retain(|item| matches!(item, Item::Opt { .. }));
    Ok(items)
}

/// The one of `--abort`, `--quit` and `--continue` that `p` has.
pub(crate) fn operation(p: &Parsed) -> Option<&'static str> {
    let all = ["abort", "quit", "continue"];
    all.into_iter().find(|op| p.on(op))
}

/// `--abort`, `--quit` or `--continue` together with another word.
pub(crate) fn takes_no_arguments(op: &str) -> CliError {
    let usage = "usage: git merge [<options>] [<commit>...]";
    CliError::Exit(
        129,
        format!("fatal: --{op} expects no arguments\n\n{usage}"),
    )
}

/// The refusal of `--ff-only`.
pub(crate) fn cannot_fast_forward(config: &ConfigSet) -> CliError {
    const FATAL: &str = "fatal: Not possible to fast-forward, aborting.";
    if config.get_bool("advice.diverging") == Some(false) {
        return CliError::Exit(128, FATAL.into());
    }
    let hint = "hint: Diverging branches can't be fast-forwarded, you need to either:\nhint: \nhint: \tgit merge --no-ff\nhint: \nhint: or:\nhint: \nhint: \tgit rebase\nhint: \nhint: Disable this message with \"git config advice.diverging false\"";
    CliError::Exit(128, format!("{hint}\n{FATAL}"))
}

/// What `merge` without a name merges: the upstream of the current branch, as full names.
pub(crate) fn upstreams(repo: &Repository, config: &ConfigSet) -> CliResult<Vec<String>> {
    if let Some(value) = config.get("merge.defaulttoupstream") {
        let Some(wanted) = arks_config::parse_bool(&value) else {
            return Err(CliError::fatal(format!(
                "bad boolean config value '{value}' for 'merge.defaulttoupstream'"
            )));
        };
        if !wanted {
            return Err(CliError::fatal(
                "No commit specified and merge.defaultToUpstream not set.",
            ));
        }
    }
    let RefTarget::Symbolic(name) = repo.head_target()? else {
        return Err(CliError::fatal("No current branch."));
    };
    let branch = name.strip_prefix("refs/heads/").unwrap_or(&name);
    let Some(remote) = config.get(&format!("branch.{branch}.remote")) else {
        return Err(CliError::fatal("No remote for the current branch."));
    };
    let merges = config.get_all(&format!("branch.{branch}.merge"));
    if merges.is_empty() {
        return Err(CliError::fatal(
            "No default upstream defined for the current branch.",
        ));
    }
    let specs = config.get_all(&format!("remote.{remote}.fetch"));
    let kept_as = |theirs: String| {
        if remote == "." {
            return Ok(theirs);
        }
        let mut found = specs
            .iter()
            .filter_map(|spec| arks_remote::map_refspec(spec, &theirs));
        found.next().ok_or_else(|| {
            CliError::fatal(format!(
                "No remote-tracking branch for {theirs} from {remote}"
            ))
        })
    };
    merges.into_iter().map(kept_as).collect()
}

/// The error for a name that leads to no commit.
pub(crate) fn not_mergeable(name: &str) -> CliError {
    let error = format!("merge: {name} - not something we can merge");
    CliError::Exit(1, error)
}

/// What the message of a merge calls `name`.
pub(crate) fn label(repo: &Repository, name: &str) -> String {
    let is = |full: &str| repo.refs().resolve(full).is_ok();
    let branch = |name: &str| is(&format!("refs/heads/{name}"));
    let n = name.strip_prefix("@{-").and_then(|n| n.strip_suffix('}'));
    if let Some(n) = n.and_then(|n| n.parse().ok()).filter(|n| *n > 0)
        && let Some(before) = crate::cmd::branch::previous_branch(repo, n)
        && branch(&before)
    {
        return format!("branch '{before}'");
    }
    // `<branch>~<n>` / `<branch>^`: "branch '<branch>' (early part)".
    if let Some(cut) = name.find(['~', '^']) {
        let (start, steps) = name.split_at(cut);
        let only_steps = steps
            .chars()
            .all(|c| "~^".contains(c) || c.is_ascii_digit());
        if only_steps && steps != "^0" && !start.is_empty() && branch(start) {
            let part = if steps == "~0" { "" } else { " (early part)" };
            return format!("branch '{start}'{part}");
        }
    }
    let kinds = [
        ("refs/heads/", "branch"),
        ("refs/remotes/", "remote-tracking branch"),
        ("refs/tags/", "tag"),
    ];
    // A name below one of the three, else one that has the directory in it.
    let short = kinds.iter().find(|(dir, _)| is(&format!("{dir}{name}")));
    let long = || {
        let full = [name.to_string(), format!("refs/{name}")];
        let full = full
            .into_iter()
            .find(|full| full.starts_with("refs/") && is(full))?;
        kinds.iter().find(|(dir, _)| full.starts_with(dir))
    };
    let kind = short.or_else(long).map_or("commit", |(_, kind)| kind);
    format!("{kind} '{name}'")
}

/// Whether one of `strategies` is `ours` or `subtree`. These always make a merge commit: no
/// option and no setting for fast-forwards counts then.
pub(crate) fn makes_a_commit(strategies: &[String]) -> bool {
    let commits = |name: &String| matches!(name.as_str(), "ours" | "subtree");
    strategies.iter().any(commits)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_boolean_has_all_spellings_and_only_has_one() {
        let of = |value| match Ff::of(value) {
            Some(Ff::Allow) => "allow",
            Some(Ff::Only) => "only",
            Some(Ff::Never) => "never",
            None => "nothing",
        };
        let words = [
            "TRUE", "2", "no", "", "0", "only", "Only", "bogus", "false ",
        ];
        let want = [
            "allow", "allow", "never", "never", "never", "only", "nothing", "nothing", "nothing",
        ];
        assert_eq!(words.map(of), want);
    }
}
