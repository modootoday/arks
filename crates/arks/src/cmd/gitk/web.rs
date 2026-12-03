//! Local loopback HTTP/SVG/JSON graph viewer for `arks gitk --web`.
//! Implemented by Layer 3 Worker B.

use super::GitkOpts;
use super::model::GitkModel;
use crate::error::CliResult;

pub fn run(_model: &mut GitkModel, _opts: &GitkOpts) -> CliResult<()> {
    Ok(())
}
