//! `arks` — Wave L+H+Pa+Pb+Pc + Sv CLI.
//!
//! M9 = CLI-parity production (client). M10 leases via `arks-lease`. M11
//! production-server via Wave Sv (`upload-pack` / `receive-pack` / `serve`).
//! Cite: `.spec/sot/arks.sot.md`, `.spec/sot/cli-surface.sot.md`,
//! `.spec/sot/arks-cli-personality-factory.sot.md`,
//! `.spec/sot/arks-cli-output-exit-contract.sot.md`
//! No CELIR product path. No `gix`. Single release binary.
//!
//! Dispatch: PersonalityResolver → Registry / OverlapFacade → layers.
//! Git porcelain remains Claimed-path via factory::git_dispatch.

mod cmd;
mod error;
mod factory;
mod gap_log;
mod reflog;
mod util;
mod write_tree;

use std::process::ExitCode;

fn install_broken_pipe_guard() {
    let first_arg = std::env::args().nth(1);
    let is_long_lived_io = matches!(
        first_arg.as_deref(),
        Some("serve" | "daemon" | "mcp" | "agent")
    );
    #[cfg(unix)]
    if !is_long_lived_io {
        // Restore OS SIGPIPE semantics for CLI invocations so downstream pipe
        // closure (`| head -1`) terminates cleanly like stock `git` without panicking.
        unsafe {
            libc::signal(libc::SIGPIPE, libc::SIG_DFL);
        }
    }
    let _ = is_long_lived_io;

    let prev = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let payload = info
            .payload()
            .downcast_ref::<&str>()
            .copied()
            .or_else(|| info.payload().downcast_ref::<String>().map(String::as_str))
            .unwrap_or("");
        let full = info.to_string();
        if payload.contains("Broken pipe")
            || payload.contains("failed printing to stdout")
            || payload.contains("The pipe is being closed")
            || full.contains("Broken pipe")
            || full.contains("failed printing to stdout")
            || full.contains("The pipe is being closed")
        {
            std::process::exit(0);
        }
        prev(info);
    }));
}

fn main() -> ExitCode {
    install_broken_pipe_guard();
    factory::dispatch_argv()
}
