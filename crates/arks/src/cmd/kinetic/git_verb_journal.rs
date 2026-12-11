#![forbid(unsafe_code)]
//! Record the ref changes of a Git-shaped `arks` verb as an operation of that
//! verb (#976).
//!
//! The K-Journal learns about `arks commit`, `arks merge` and the other
//! Git-shaped verbs by comparing the live refs with its view. Without an
//! origin that comparison is indistinguishable from a change made with Git
//! outside arks, which `arks undo` reverses only with `--include-external`.
//! [`GitVerbJournal`] brackets the verb: changes that were already pending are
//! imported as external first, and the verb's own changes are recorded under
//! its name afterwards.
//!
//! Spec: `.spec/sot/arks-v2-nextgen-kinetic-architecture.sot.md` (Safe undo).

use crate::cmd::kinetic::{colocated, default_actor};
use crate::factory::effects::{
    EFF_HEAD_MOVE, EFF_REF_DELETE, EFF_REF_MOVE, EFF_SIDECAR, command_effects,
};
use arks_kinetic::{KineticStore, is_kinetic_enabled};

/// A Git-shaped verb running in a Kinetic repository under the `arks` personality.
pub struct GitVerbJournal {
    verb: Option<String>,
}

/// True for verbs that move or delete refs and do not write the K-Journal themselves.
fn moves_refs_without_journal(verb: &str) -> bool {
    let effects = command_effects(verb);
    !effects.contains(&EFF_SIDECAR)
        && effects
            .iter()
            .any(|e| [EFF_REF_MOVE, EFF_HEAD_MOVE, EFF_REF_DELETE].contains(e))
}

impl GitVerbJournal {
    /// Import ref changes that are already pending as external, before the verb runs.
    pub fn begin(eligible: bool, verb: &str) -> Self {
        if !eligible || !moves_refs_without_journal(verb) {
            return Self { verb: None };
        }
        let Ok(repo) = crate::util::open_repo() else {
            return Self { verb: None };
        };
        if !is_kinetic_enabled(repo.common_dir()) {
            return Self { verb: None };
        }
        if let Ok(kstore) = KineticStore::open(repo.common_dir()) {
            let ws = colocated::workspace_id_for_repo(&repo);
            let _ = kstore.reconcile_external_git(&repo, &ws);
        }
        Self {
            verb: Some(verb.to_string()),
        }
    }

    /// Record what the verb changed. Call only when the verb succeeded.
    pub fn finish(self) {
        let Some(verb) = self.verb else {
            return;
        };
        let Ok(repo) = crate::util::open_repo() else {
            return;
        };
        if !is_kinetic_enabled(repo.common_dir()) {
            return;
        }
        if let Ok(kstore) = KineticStore::open(repo.common_dir()) {
            let ws = colocated::workspace_id_for_repo(&repo);
            let _ = kstore.reconcile_arks_git_verb(
                &repo,
                &ws,
                &default_actor(),
                vec!["arks".into(), verb],
            );
        }
    }
}
