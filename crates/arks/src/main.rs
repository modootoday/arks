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
mod ending;
mod error;
mod factory;
mod gap_log;
mod index_lock;
mod reflog;
mod repository_in_use;
mod start_of_paths;
mod util;
mod write_tree;

use std::process::ExitCode;

fn install_broken_pipe_guard() {
    // Keep Rust's default `SIGPIPE = SIG_IGN`: restoring `SIG_DFL` globally would
    // terminate `arks` on `EPIPE` when writing to child-process stdin pipes
    // (e.g., `pre-push` hooks, clean/smudge filters, credential helpers).
    // Closed stdout pipes are instead handled via the panic hook below and
    // `ErrorKind::BrokenPipe` -> silent exit(0).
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
            arks_index::remove_index_locks();
            std::process::exit(0);
        }
        prev(info);
    }));
}

fn main() -> ExitCode {
    install_broken_pipe_guard();
    arks_remote::start_relative_paths_at(start_of_paths::of_a_remote);
    arks_index::before_index_lock(index_lock::end_with_the_process);
    factory::dispatch_argv()
}
