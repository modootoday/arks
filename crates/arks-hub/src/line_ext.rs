//! Where code that 1.x and 2.x share calls what only this line has.
//!
//! Both lines have this file with the same items; only the values and bodies differ.
//! Shared files call it and never name a 2.x module themselves.

use crate::leaves::{Ctx, Res};
use std::io::Write;

/// End of the `arks auth` help: further commands of this line and its token sources.
/// Starts with a line break.
pub(crate) const AUTH_HELP_TAIL: &str = "

Token sources: standard input (--with-token), ARKS_HUB_TOKEN, or RFC 8628
OAuth 2.0 Device Authorization Grant (--web with ARKS_OAUTH_CLIENT_ID / --client-id).
arks never spawns a browser, git, or gh.";

/// Runs an `arks auth` command that only this line has; `None` if there is no such command.
pub(crate) fn auth_command(
    _ctx: &Ctx,
    _name: &str,
    _args: &[String],
    _out: &mut dyn Write,
) -> Option<Res> {
    None
}
