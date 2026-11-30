//! Composable CLI `CommandLayer` implementations assembled by [`super::registry::CommandFactory`].

pub mod forge_overlap;
pub mod git_porcelain;
pub mod kinetic;
pub mod ops;

use super::core::CommandLayer;

/// Assemble the default ordered set of CLI layers.
///
/// Layer order also determines `fallback_dispatch` priority for commands not in the
/// explicit O(1) index (e.g. `ForgeClientLayer` rejects forge-only leaves under `git`
/// and non-forge commands under `gh`, before `GitPorcelainLayer` handles the full
/// 185-command Git plumbing matrix).
pub fn default_layers() -> Vec<Box<dyn CommandLayer>> {
    vec![
        Box::new(ops::HubAliasLayer),
        Box::new(ops::AgentLayer),
        Box::new(ops::OpsLayer),
        Box::new(kinetic::KineticLayer),
        Box::new(forge_overlap::OverlapLayer),
        Box::new(forge_overlap::ForgeClientLayer),
        Box::new(git_porcelain::ServeLayer),
        Box::new(git_porcelain::GitPorcelainLayer),
    ]
}
