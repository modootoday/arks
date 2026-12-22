//! Where code that 1.x and 2.x share calls what only this line has.
//!
//! Both lines have this file with the same items; only the values and bodies differ.
//! Shared files call it and never name a 2.x module themselves.

use crate::leaves::{Ctx, Res};
use std::io::Write;

/// End of the `arks auth` help: further commands of this line and its token sources.
/// Starts with a line break.
pub(crate) const AUTH_HELP_TAIL: &str = "
  arks auth app login --app-id <id> --installation-id <id> --key-file <pem> [--host <host>]
  arks auth app token [--installation-id <id>] [--host <host>]
  arks auth app status [--host <host>]

Token sources: standard input (--with-token), ARKS_HUB_TOKEN, GitHub App RS256 JWT
(auth app / ARKS_APP_ID + ARKS_APP_INSTALLATION_ID + ARKS_APP_PRIVATE_KEY[_FILE]),
or RFC 8628 OAuth 2.0 Device Authorization Grant (--web).
arks never spawns a browser, openssl, git, or gh.";

/// Runs an `arks auth` command that only this line has; `None` if there is no such command.
pub(crate) fn auth_command(
    ctx: &Ctx,
    name: &str,
    args: &[String],
    out: &mut dyn Write,
) -> Option<Res> {
    match name {
        "app" => Some(crate::github_app::cli::auth_app(ctx, args, out)),
        _ => None,
    }
}
