//! What the command line of `blame` asks for.

use crate::cmd::opt_parse::{Item, Mode, OptDef, Takes, o, parse};
use crate::error::{CliError, CliResult};

pub(super) const USAGE: &str = "usage: git blame [<options>] [<rev-opts>] [<rev>] [--] <file>\n\n    <rev-opts> are documented in git-rev-list(1)\n";

const OPTS: &[OptDef] = &[
    o("incremental", ' ', Takes::No, true),
    o("-b", 'b', Takes::No, false),
    o("root", ' ', Takes::No, true),
    o("show-stats", ' ', Takes::No, true),
    o("progress", ' ', Takes::No, true),
    o("score-debug", ' ', Takes::No, true),
    o("show-name", 'f', Takes::No, true),
    o("show-number", 'n', Takes::No, true),
    o("porcelain", 'p', Takes::No, true),
    o("line-porcelain", ' ', Takes::No, true),
    o("-c", 'c', Takes::No, false),
    o("-t", 't', Takes::No, false),
    o("-l", 'l', Takes::No, false),
    o("-s", 's', Takes::No, false),
    o("show-email", 'e', Takes::No, true),
    o("-w", 'w', Takes::No, false),
    o("ignore-rev", ' ', Takes::Req, true),
    o("ignore-revs-file", ' ', Takes::Req, true),
    o("color-lines", ' ', Takes::No, true),
    o("color-by-age", ' ', Takes::No, true),
    o("minimal", ' ', Takes::No, true),
    o("-S", 'S', Takes::Req, false),
    o("contents", ' ', Takes::Req, true),
    o("-C", 'C', Takes::Opt, false),
    o("-M", 'M', Takes::Opt, false),
    o("-L", 'L', Takes::Req, false),
    o("abbrev", ' ', Takes::Opt, true),
];

const DEFAULT_MOVE_SCORE: usize = 20;
const DEFAULT_COPY_SCORE: usize = 40;

/// The form of the output.
#[derive(Default)]
pub(super) struct Settings {
    pub(super) incremental: bool,
    pub(super) blank_boundary: bool,
    pub(super) show_root: bool,
    pub(super) show_stats: bool,
    pub(super) score_debug: bool,
    pub(super) show_name: Option<bool>,
    pub(super) show_number: bool,
    pub(super) porcelain: bool,
    pub(super) line_porcelain: bool,
    pub(super) compat: bool,
    pub(super) raw_time: bool,
    pub(super) long_names: bool,
    pub(super) suppress: bool,
    pub(super) email: bool,
    pub(super) color_lines: bool,
    pub(super) color_by_age: bool,
    pub(super) abbrev: Option<usize>,
    pub(super) date: String,
}

pub(super) fn usage_err(msg: &str) -> CliError {
    CliError::Exit(129, format!("{msg}\n{USAGE}"))
}

/// Revision options blame takes from the rev-list family.
pub(super) struct RevOpts {
    pub(super) reverse: bool,
    pub(super) first_parent: bool,
    pub(super) date: Option<String>,
    pub(super) since: Option<i64>,
    /// Convert with `diff.<driver>.textconv`.
    pub(super) textconv: bool,
}

fn take_rev_opts(unknown: &[String]) -> CliResult<RevOpts> {
    let mut r = RevOpts {
        reverse: false,
        first_parent: false,
        date: None,
        since: None,
        textconv: true,
    };
    for u in unknown {
        match u.as_str() {
            "--reverse" => r.reverse = true,
            "--first-parent" => r.first_parent = true,
            "--relative-date" => r.date = Some("relative".into()),
            "--textconv" => r.textconv = true,
            "--no-textconv" => r.textconv = false,
            _ => {
                if let Some(v) = u.strip_prefix("--date=") {
                    r.date = Some(v.to_string());
                } else if u.starts_with("--encoding=") {
                } else if let Some(v) = u
                    .strip_prefix("--since=")
                    .or_else(|| u.strip_prefix("--after="))
                    .or_else(|| u.strip_prefix("--max-age="))
                {
                    r.since = Some(crate::cmd::date_text::read(v));
                } else {
                    return Err(usage_err(&format!("error: unknown option `{u}'")));
                }
            }
        }
    }
    Ok(r)
}

/// The options and the arguments of one run.
pub(super) struct Request {
    pub(super) form: Settings,
    pub(super) rev: RevOpts,
    pub(super) move_score: Option<usize>,
    pub(super) copy_level: usize,
    pub(super) copy_score: usize,
    pub(super) ranges: Vec<String>,
    pub(super) ignore_revs: Vec<String>,
    pub(super) ignore_files: Vec<String>,
    /// `--no-ignore-revs-file` was given: the files of the configuration are not read.
    pub(super) without_ignore_files: bool,
    pub(super) contents: Option<String>,
    pub(super) graft_file: Option<String>,
    pub(super) minimal: bool,
    pub(super) ignore_all_space: bool,
    /// The arguments before `--`, or all of them without one.
    pub(super) before: Vec<String>,
    pub(super) after: Vec<String>,
}

/// `args` with the value of `--date x` and its like in the same word: the rev-list family takes
/// it as a word of its own.
fn with_joined_values(args: &[String]) -> Vec<String> {
    let mut argv: Vec<String> = Vec::new();
    let mut i = 0;
    while i < args.len() {
        let a = &args[i];
        if (a == "--date" || a == "--encoding" || a == "--since" || a == "--after")
            && i + 1 < args.len()
        {
            argv.push(format!("{a}={}", args[i + 1]));
            i += 2;
            continue;
        }
        argv.push(a.clone());
        i += 1;
    }
    argv
}

/// The number of `-M<n>` or `-C<n>`.
fn score(option: char, value: &str) -> CliResult<usize> {
    let text = format!("error: switch `{option}' expects a numerical value");
    value.parse().map_err(|_| usage_err(&text))
}

/// Adds `value` to `list`, or empties the list for the `--no-` form.
fn add_to(list: &mut Vec<String>, value: Option<&String>, neg: bool) {
    if neg {
        list.clear();
    } else {
        list.extend(value.cloned());
    }
}

impl Request {
    pub(super) fn read(args: &[String], annotate: bool) -> CliResult<Self> {
        let p = parse(
            "blame",
            &with_joined_values(args),
            OPTS,
            Mode {
                keep_unknown: true,
                ..Mode::default()
            },
        )
        .map_err(|e| match e {
            CliError::Exit(129, m) => usage_err(m.split("\nusage:").next().unwrap_or("")),
            other => other,
        })?;
        let mut request = Request {
            form: Settings {
                compat: annotate,
                date: "iso".into(),
                ..Settings::default()
            },
            rev: take_rev_opts(&p.unknown())?,
            move_score: None,
            copy_level: 0,
            copy_score: DEFAULT_COPY_SCORE,
            ranges: Vec::new(),
            ignore_revs: Vec::new(),
            ignore_files: Vec::new(),
            without_ignore_files: false,
            contents: None,
            graft_file: None,
            minimal: false,
            ignore_all_space: false,
            before: p.args(),
            after: p.after_dashdash(),
        };
        for it in &p.items {
            if let Item::Opt { key, val, neg } = it {
                request.take(key, val.as_ref(), *neg)?;
            }
        }
        let form = &mut request.form;
        if let Some(d) = &request.rev.date {
            form.date = d.clone();
        }
        if form.raw_time {
            form.date = "raw".into();
        }
        if !crate::cmd::date_spec::valid(&form.date) {
            return Err(CliError::fatal(format!(
                "unknown date format {}",
                form.date
            )));
        }
        Ok(request)
    }

    fn take(&mut self, key: &str, val: Option<&String>, neg: bool) -> CliResult<()> {
        let on = !neg;
        let form = &mut self.form;
        match key {
            "incremental" => form.incremental = on,
            "-b" => form.blank_boundary = true,
            "root" => form.show_root = on,
            "show-stats" => form.show_stats = on,
            "progress" => {}
            "score-debug" => form.score_debug = on,
            "show-name" => form.show_name = Some(on),
            "show-number" => form.show_number = on,
            "porcelain" => form.porcelain = on,
            "line-porcelain" => {
                form.line_porcelain = on;
                form.porcelain = on;
            }
            "-c" => form.compat = true,
            "-t" => form.raw_time = true,
            "-l" => form.long_names = true,
            "-s" => form.suppress = true,
            "show-email" => form.email = on,
            "-w" => self.ignore_all_space = true,
            "ignore-rev" => add_to(&mut self.ignore_revs, val, neg),
            "ignore-revs-file" => {
                self.without_ignore_files |= neg;
                add_to(&mut self.ignore_files, val, neg);
            }
            "color-lines" => form.color_lines = on,
            "color-by-age" => form.color_by_age = on,
            "minimal" => self.minimal = on,
            "-S" => self.graft_file = val.cloned(),
            "contents" => self.contents = if neg { None } else { val.cloned() },
            "-C" => {
                self.copy_level += 1;
                self.move_score = self.move_score.or(Some(DEFAULT_MOVE_SCORE));
                if let Some(v) = val {
                    self.copy_score = score('C', v)?;
                }
            }
            "-M" => {
                self.move_score = Some(match val {
                    Some(v) => score('M', v)?,
                    None => DEFAULT_MOVE_SCORE,
                });
            }
            "-L" => self.ranges.extend(val.cloned()),
            "abbrev" => {
                form.abbrev = Some(match val {
                    _ if neg => usize::MAX,
                    None => 7,
                    Some(v) => v.parse().map_err(|_| {
                        usage_err("error: option `abbrev' expects a numerical value")
                    })?,
                });
            }
            _ => {}
        }
        Ok(())
    }
}
