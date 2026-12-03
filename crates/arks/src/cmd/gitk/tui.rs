//! Full-screen 3-pane terminal TUI and scripted non-TTY view for `arks gitk`.
//! Implemented by Layer 3 Worker A.

use super::GitkOpts;
use super::model::GitkModel;
use crate::error::CliResult;

pub fn run(_model: &mut GitkModel, _opts: &GitkOpts) -> CliResult<()> {
    Ok(())
}
