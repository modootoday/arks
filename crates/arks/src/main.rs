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
mod index_lock;
mod reflog;
mod repository_in_use;
mod start_of_paths;
mod util;
mod write_tree;

use std::process::ExitCode;

fn main() -> ExitCode {
    arks_remote::start_relative_paths_at(start_of_paths::of_a_remote);
    arks_index::before_index_lock(index_lock::end_with_the_process);
    factory::dispatch_argv()
}
