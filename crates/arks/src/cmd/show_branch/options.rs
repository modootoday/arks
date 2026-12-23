//! The command line of `show-branch` and the settings that go with it.

use crate::cmd::opt_parse::{Item, Mode, OptDef, Takes, o, parse};
use crate::error::{CliError, CliResult};
use arks_config::{ConfigSet, parse_bool};
use std::io::IsTerminal as _;

const USAGE: &str = "\
usage: git show-branch [-a | --all] [-r | --remotes] [--topo-order | --date-order]
                       [--current] [--color[=<when>] | --no-color] [--sparse]
                       [--more=<n> | --list | --independent | --merge-base]
                       [--no-name | --sha1-name] [--topics]
                       [(<rev> | <glob>)...]
   or: git show-branch (-g | --reflog)[=<n>[,<base>]] [--list] [<ref>]

    -a, --[no-]all        show remote-tracking and local branches
    -r, --[no-]remotes    show remote-tracking branches
    --[no-]color[=<when>] color '*!+-' corresponding to the branch
    --[no-]more[=<n>]     show <n> more commits after the common ancestor
    --[no-]list           synonym to more=-1
    --no-name             suppress naming strings
    --name                opposite of --no-name
    --[no-]current        include the current branch
    --[no-]sha1-name      name commits with their object names
    --[no-]merge-base     show possible merge bases
    --[no-]independent    show refs unreachable from any other ref
    --topo-order          show commits in topological order
    --[no-]topics         show only commits not on the first branch
    --[no-]sparse         show merges reachable from only one tip
    --date-order          topologically sort, maintaining date order where possible
    -g, --reflog[=<n>[,<base>]]
                          show <n> most recent ref-log entries starting at base
";

const OPTIONS: &[OptDef] = &[
    o("all", 'a', Takes::No, true),
    o("remotes", 'r', Takes::No, true),
    o("color", ' ', Takes::Opt, true),
    o("more", ' ', Takes::Opt, true),
    o("list", ' ', Takes::No, true),
    o("no-name", ' ', Takes::No, true),
    o("current", ' ', Takes::No, true),
    o("sha1-name", ' ', Takes::No, true),
    o("merge-base", ' ', Takes::No, true),
    o("independent", ' ', Takes::No, true),
    o("topo-order", ' ', Takes::No, false),
    o("topics", ' ', Takes::No, true),
    o("sparse", ' ', Takes::No, true),
    o("date-order", ' ', Takes::No, false),
    o("reflog", 'g', Takes::Opt, false),
];

/// How many columns there can be.
pub(super) const MOST_TIPS: usize = 26;
/// How many entries `--reflog` shows when no number is given.
const REFLOG_ENTRIES: usize = 4;

/// What is printed for the chosen tips.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Listing {
    /// The commits, and so many after the first one that all tips contain.
    Commits { more: usize },
    /// `--list`.
    Names,
    /// `--merge-base`.
    MergeBases,
    /// `--independent`.
    Independent,
}

/// What stands in brackets before a subject.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Naming {
    FromTips,
    /// `--sha1-name`.
    Ids,
    /// `--no-name`.
    Off,
}

/// `--reflog=<n>,<base>`.
#[derive(Debug, PartialEq, Eq)]
pub(super) struct ReflogRange {
    pub count: usize,
    pub base: String,
}

pub(super) struct Options {
    pub listing: Listing,
    pub naming: Naming,
    pub heads: bool,
    pub remotes: bool,
    pub current: bool,
    pub topics: bool,
    pub sparse: bool,
    pub by_date: bool,
    pub colour: bool,
    pub reflog: Option<ReflogRange>,
    pub revs: Vec<String>,
}

impl Options {
    pub fn read(args: &[String], cfg: &ConfigSet) -> CliResult<Self> {
        let configured = configured_colour(cfg)?;
        let mode = Mode {
            stop_at_non_option: true,
            ..Mode::default()
        };
        let parsed = parse("show-branch", args, OPTIONS, mode).map_err(with_usage)?;
        let on = |key| parsed.flag(key) == Some(true);
        let (mut more, mut colour, mut by_date, mut reflog) = (0i64, configured, false, None);
        let mut revs = Vec::new();
        for item in &parsed.items {
            let (key, val, neg) = match item {
                Item::Opt { key, val, neg } => (*key, val.as_deref(), *neg),
                Item::Arg(a) | Item::AfterDashDash(a) => {
                    revs.push(a.clone());
                    continue;
                }
                Item::Unknown(_) | Item::Number(_) => continue,
            };
            match key {
                "more" if neg => more = 0,
                "more" => more = val.map_or(Ok(1), extra_commits)?,
                "list" => more = if neg { 0 } else { -1 },
                "color" => colour = !neg && colour_when(val)?,
                "topo-order" => by_date = false,
                "date-order" => by_date = true,
                "reflog" => reflog = Some(ReflogRange::read(val.unwrap_or_default())?),
                _ => {}
            }
        }
        let (merge_base, independent) = (on("merge-base"), on("independent"));
        if (merge_base || independent) && (more != 0 || reflog.is_some()) {
            return Err(CliError::Exit(129, USAGE.to_string()));
        }
        let (heads, remotes) = (on("all"), on("all") || on("remotes"));
        if reflog.is_some() {
            let clash = if remotes || more > 0 {
                "--all/--remotes/--independent/--merge-base"
            } else if on("current") {
                "--current"
            } else {
                ""
            };
            if !clash.is_empty() {
                return Err(CliError::fatal(format!(
                    "options '--reflog' and '{clash}' cannot be used together"
                )));
            }
        }
        Ok(Self {
            listing: if merge_base {
                Listing::MergeBases
            } else if independent {
                Listing::Independent
            } else {
                usize::try_from(more).map_or(Listing::Names, |more| Listing::Commits { more })
            },
            naming: if on("no-name") {
                Naming::Off
            } else if on("sha1-name") {
                Naming::Ids
            } else {
                Naming::FromTips
            },
            heads,
            remotes,
            current: on("current"),
            topics: on("topics"),
            sparse: on("sparse"),
            by_date,
            colour,
            reflog,
            revs,
        })
    }
}

impl ReflogRange {
    /// `<n>`, `<n>,<base>` or `,<base>`; a number below one stands for the usual one.
    fn read(text: &str) -> CliResult<Self> {
        let (count, base) = text.split_once(',').unwrap_or((text, ""));
        let count = if count.is_empty() {
            Ok(0)
        } else {
            count.parse::<i64>()
        };
        let Ok(count) = count else {
            return Err(option_error(&format!("unrecognized reflog param '{text}'")));
        };
        Ok(Self {
            count: usize::try_from(count)
                .ok()
                .filter(|n| *n > 0)
                .unwrap_or(REFLOG_ENTRIES),
            base: base.to_string(),
        })
    }
}

fn extra_commits(text: &str) -> CliResult<i64> {
    text.parse()
        .map_err(|_| option_error("option `more' expects a numerical value"))
}

fn colour_when(when: Option<&str>) -> CliResult<bool> {
    match when {
        None | Some("always") => Ok(true),
        Some("never") => Ok(false),
        Some("auto") => Ok(std::io::stdout().is_terminal()),
        Some(_) => Err(option_error(
            "option `color' expects \"always\", \"auto\", or \"never\"",
        )),
    }
}

/// `color.showBranch`, otherwise `color.ui`: `always`, `auto`, `never` or a boolean, of
/// which true means `auto`.
fn configured_colour(cfg: &ConfigSet) -> CliResult<bool> {
    let mut colour = None;
    for key in ["color.ui", "color.showbranch"] {
        let Some(value) = cfg.get(key) else { continue };
        let when = match value.to_ascii_lowercase().as_str() {
            "always" => "always",
            "never" => "never",
            "auto" => "auto",
            other => match parse_bool(other) {
                Some(true) => "auto",
                Some(false) => "never",
                None => {
                    return Err(CliError::fatal(format!(
                        "bad boolean config value '{value}' for '{key}'"
                    )));
                }
            },
        };
        colour = Some(when);
    }
    colour_when(Some(colour.unwrap_or("auto")))
}

fn option_error(text: &str) -> CliError {
    CliError::Exit(129, format!("error: {text}"))
}

/// An error of the option parser in git's words: the usage of this command follows an unknown
/// option, and goes to standard output for an ambiguous one.
fn with_usage(err: CliError) -> CliError {
    let CliError::Exit(129, text) = err else {
        return err;
    };
    let first = text.lines().next().unwrap_or_default();
    if first.starts_with("error: ambiguous option") {
        println!("{USAGE}");
    } else if first.starts_with("error: unknown") {
        return CliError::Exit(129, format!("{first}\n{USAGE}"));
    }
    CliError::Exit(129, first.to_string())
}
