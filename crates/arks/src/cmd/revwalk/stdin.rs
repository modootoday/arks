//! Arguments from standard input.
//!
//! Cite: <https://git-scm.com/docs/git-rev-list> (`--stdin`).

use super::RevOpts;
use crate::cmd::diffcore::options::Args;
use crate::error::{CliError, CliResult};
use std::io::BufRead;

/// The options that standard input may give, without a value or with `=<value>`.
const OPTIONS: &str = "--all --alternate-refs --bisect --branches --do-walk --exclude \
    --exclude-hidden --glob --indexed-objects --no-walk --not --reflog --remotes \
    --single-worktree --tags";

impl RevOpts {
    /// Read revisions, and after a line `--` paths. An empty line ends the revisions. `--not`
    /// counts on its own side only.
    pub(super) fn take_stdin(&mut self) -> CliResult<()> {
        if self.stdin {
            return Err(CliError::fatal("--stdin given twice?"));
        }
        self.stdin = true;
        let outside = std::mem::take(&mut self.negate);
        let from = self.revs.len();
        let (mut options, mut paths) = (true, false);
        for line in std::io::stdin().lock().lines() {
            let line = line?;
            if paths {
                if line.is_empty() {
                    return Err(CliError::fatal(
                        "empty string is not a valid pathspec. \
                         please use . instead if you meant to match all paths",
                    ));
                }
                self.specs.push(line);
            } else if line.is_empty() {
                break;
            } else if line == "--" {
                paths = true;
            } else if options && line == "--end-of-options" {
                options = false;
            } else if options && line.starts_with('-') {
                self.take_line(line)?;
            } else {
                self.push_rev(&line);
            }
        }
        self.negate = outside;
        if !self.ignore_missing {
            self.from_stdin = from..self.revs.len();
        }
        Ok(())
    }

    fn take_line(&mut self, line: String) -> CliResult<()> {
        let name = line.split('=').next().unwrap_or(&line);
        let known = OPTIONS.split_whitespace().any(|option| option == name);
        if matches!(line.as_str(), "--exclude" | "--exclude-hidden" | "--glob") {
            return Err(CliError::fatal(format!("Option '{line}' requires a value")));
        }
        let line = [line];
        if known && self.take(&mut Args::new(&line))? {
            return Ok(());
        }
        Err(CliError::fatal(format!(
            "invalid option '{}' in --stdin mode",
            line[0]
        )))
    }
}
