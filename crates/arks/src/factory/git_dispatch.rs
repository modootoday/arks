//! Unified Git porcelain and plumbing command catalog and dispatcher.
//! Invoked by `GitPorcelainLayer` (and `OverlapFacade` Git rank-0).
//!
//! Single declarative macro binds [`GIT_LEAF_CATALOG`] and [`dispatch_git_leaf`]
//! so catalog introspection, typo suggestions, and runtime dispatch stay in
//! 100% parity by construction.

use crate::cmd;
use crate::error::{CliError, CliResult};

/// Declarative catalog entry for a Git-compatible command leaf handled by `dispatch_git_leaf`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GitLeafMeta {
    pub name: &'static str,
    pub aliases: &'static [&'static str],
    pub category: &'static str,
}

fn leaf_help_noop(_args: &[String]) -> CliResult<()> {
    Ok(())
}

fn leaf_version(_args: &[String]) -> CliResult<()> {
    println!("arks version {}", env!("CARGO_PKG_VERSION"));
    Ok(())
}

fn refuse_gitk(_args: &[String]) -> CliResult<()> {
    Err(CliError::NotImplemented(
        "gitk: external Tk viewer is not embedded in arks; use `arks gui` for terminal git-gui or `arks serve` for the embedded Web UI"
            .into(),
    ))
}

fn refuse_scalar(_args: &[String]) -> CliResult<()> {
    Err(CliError::NotImplemented(
        "scalar: external large-repo helper is not embedded; use `arks maintenance` and `arks sparse-checkout` (or `arks clone --profile <name>`)"
            .into(),
    ))
}

fn refuse_forge(_args: &[String]) -> CliResult<()> {
    Err(CliError::NotImplemented(
        "forge: trimmed from product CLI (not git/git-daemon); arks never invokes git/gh — use external tools outside arks if needed"
            .into(),
    ))
}

fn refuse_host_env(_args: &[String]) -> CliResult<()> {
    Err(CliError::NotImplemented(
        "host-env: trimmed from product CLI (not git/git-daemon); arks never invokes git/gh — use external tools outside arks if needed"
            .into(),
    ))
}

macro_rules! define_git_leaves {
    ($(($name:literal, [$($alias:literal),* $(,)?], $cat:literal => $handler:expr)),* $(,)?) => {
        /// Authoritative catalog of every Git-compatible leaf handled by [`dispatch_git_leaf`].
        pub const GIT_LEAF_CATALOG: &[GitLeafMeta] = &[
            $(
                GitLeafMeta {
                    name: $name,
                    aliases: &[$($alias),*],
                    category: $cat,
                },
            )*
        ];

        fn resolve_git_leaf_handler(cmd: &str) -> Option<fn(&[String]) -> CliResult<()>> {
            match cmd {
                $(
                    $name $(| $alias)* => Some($handler),
                )*
                _ => None,
            }
        }
    };
}

define_git_leaves! {
    ("help", [], "core" => leaf_help_noop),
    ("version", [], "core" => leaf_version),
    ("init", ["init-db"], "porcelain" => cmd::cmd_init),
    ("hash-object", [], "plumbing" => cmd::cmd_hash_object),
    ("cat-file", [], "plumbing" => cmd::cmd_cat_file),
    ("update-ref", [], "plumbing" => cmd::cmd_update_ref),
    ("rev-parse", [], "plumbing" => cmd::cmd_rev_parse),
    ("add", ["stage"], "porcelain" => cmd::cmd_add),
    ("status", [], "porcelain" => cmd::cmd_status),
    ("lock", [], "arks-extension" => cmd::cmd_lock),
    ("lease", [], "arks-extension" => cmd::cmd_lease),
    ("commit", [], "porcelain" => cmd::cmd_commit),
    ("verify-commit", [], "plumbing" => cmd::cmd_verify_commit),
    ("log", [], "porcelain" => cmd::cmd_log),
    ("whatchanged", [], "porcelain" => cmd::cmd_whatchanged),
    ("show", [], "porcelain" => cmd::cmd_show),
    ("apply", [], "plumbing" => cmd::cmd_apply),
    ("ls-remote", [], "plumbing" => cmd::cmd_ls_remote),
    ("prune", [], "plumbing" => cmd::cmd_prune),
    ("prune-packed", [], "plumbing" => cmd::cmd_prune_packed),
    ("cherry", [], "porcelain" => cmd::cmd_cherry),
    ("check-ref-format", [], "plumbing" => cmd::cmd_check_ref_format),
    ("stripspace", [], "plumbing" => cmd::cmd_stripspace),
    ("mktag", [], "plumbing" => cmd::cmd_mktag),
    ("mktree", [], "plumbing" => cmd::cmd_mktree),
    ("diff-files", [], "plumbing" => cmd::cmd_diff_files),
    ("diff-index", [], "plumbing" => cmd::cmd_diff_index),
    ("var", [], "plumbing" => cmd::cmd_var),
    ("patch-id", [], "plumbing" => cmd::cmd_patch_id),
    ("remote", [], "porcelain" => cmd::cmd_remote),
    ("fetch", [], "porcelain" => cmd::cmd_fetch),
    ("push", [], "porcelain" => cmd::cmd_push),
    ("clone", [], "porcelain" => cmd::cmd_clone),
    ("pull", [], "porcelain" => cmd::sparse_checkout::cmd_pull),
    ("branch", [], "porcelain" => cmd::cmd_branch),
    ("checkout", [], "porcelain" => cmd::sparse_checkout::cmd_checkout),
    ("switch", [], "porcelain" => cmd::sparse_checkout::cmd_switch),
    ("restore", [], "porcelain" => cmd::cmd_restore),
    ("reset", [], "porcelain" => cmd::sparse_checkout::cmd_reset),
    ("diff", [], "porcelain" => cmd::cmd_diff),
    ("merge", [], "porcelain" => cmd::sparse_checkout::cmd_merge),
    ("rm", [], "porcelain" => cmd::cmd_rm),
    ("mv", [], "porcelain" => cmd::cmd_mv),
    ("clean", [], "porcelain" => cmd::cmd_clean),
    ("tag", [], "porcelain" => cmd::cmd_tag),
    ("describe", [], "porcelain" => cmd::cmd_describe),
    ("shortlog", [], "porcelain" => cmd::cmd_shortlog),
    ("config", [], "porcelain" => cmd::cmd_config),
    ("credential", [], "credential" => cmd::cmd_credential),
    ("credential-store", [], "credential" => cmd::cmd_credential_store),
    ("credential-wincred", [], "credential" => cmd::cmd_credential_wincred),
    ("credential-manager", [], "credential" => cmd::cmd_credential_manager),
    ("update-git-for-windows", [], "credential" => cmd::cmd_update_git_for_windows),
    ("credential-libsecret", [], "credential" => cmd::cmd_credential_libsecret),
    ("credential-osxkeychain", [], "credential" => cmd::cmd_credential_osxkeychain),
    ("grep", [], "porcelain" => cmd::cmd_grep),
    ("stash", [], "porcelain" => cmd::sparse_checkout::cmd_stash),
    ("cherry-pick", [], "porcelain" => cmd::sparse_checkout::cmd_cherry_pick),
    ("revert", [], "porcelain" => cmd::sparse_checkout::cmd_revert),
    ("rebase", [], "porcelain" => cmd::sparse_checkout::cmd_rebase),
    ("format-patch", [], "porcelain" => cmd::cmd_format_patch),
    ("am", [], "porcelain" => cmd::sparse_checkout::cmd_am),
    ("bisect", [], "porcelain" => cmd::cmd_bisect),
    ("bundle", [], "porcelain" => cmd::cmd_bundle),
    ("archive", [], "porcelain" => cmd::cmd_archive),
    ("reflog", [], "porcelain" => cmd::cmd_reflog),
    ("replace", [], "plumbing" => cmd::cmd_replace),
    ("worktree", [], "porcelain" => cmd::cmd_worktree),
    ("submodule", [], "porcelain" => cmd::cmd_submodule),
    ("write-tree", [], "plumbing" => cmd::cmd_write_tree),
    ("commit-tree", [], "plumbing" => cmd::cmd_commit_tree),
    ("ls-files", [], "plumbing" => cmd::cmd_ls_files),
    ("ls-tree", [], "plumbing" => cmd::cmd_ls_tree),
    ("symbolic-ref", [], "plumbing" => cmd::cmd_symbolic_ref),
    ("merge-base", [], "plumbing" => cmd::cmd_merge_base),
    ("show-ref", [], "plumbing" => cmd::cmd_show_ref),
    ("for-each-ref", [], "plumbing" => cmd::cmd_for_each_ref),
    ("rev-list", [], "plumbing" => cmd::cmd_rev_list),
    ("update-index", [], "plumbing" => cmd::cmd_update_index),
    ("checkout-index", [], "plumbing" => cmd::cmd_checkout_index),
    ("read-tree", [], "plumbing" => cmd::cmd_read_tree),
    ("diff-tree", [], "plumbing" => cmd::cmd_diff_tree),
    ("pack-objects", [], "plumbing" => cmd::cmd_pack_objects),
    ("index-pack", [], "plumbing" => cmd::cmd_index_pack),
    ("check-ignore", [], "plumbing" => cmd::cmd_check_ignore),
    ("name-rev", [], "plumbing" => cmd::cmd_name_rev),
    ("upload-pack", [], "server" => cmd::cmd_upload_pack),
    ("receive-pack", [], "server" => cmd::cmd_receive_pack),
    ("serve", [], "server" => cmd::cmd_serve),
    ("serve-http", [], "server" => cmd::cmd_serve_http),
    ("http-backend", [], "server" => cmd::cmd_http_backend),
    ("update-server-info", [], "server" => cmd::cmd_update_server_info),
    ("daemon", [], "server" => cmd::cmd_daemon),
    ("gc", [], "porcelain" => cmd::cmd_gc),
    ("repack", [], "plumbing" => cmd::cmd_repack),
    ("maintenance", [], "porcelain" => cmd::cmd_maintenance),
    ("sparse-checkout", [], "porcelain" => cmd::cmd_sparse_checkout),
    ("notes", [], "porcelain" => cmd::cmd_notes),
    ("range-diff", [], "porcelain" => cmd::cmd_range_diff),
    ("blame", [], "porcelain" => cmd::cmd_blame),
    ("annotate", [], "porcelain" => cmd::cmd_annotate),
    ("fsck", ["fsck-objects"], "plumbing" => cmd::cmd_fsck),
    ("count-objects", [], "plumbing" => cmd::cmd_count_objects),
    ("pack-refs", [], "plumbing" => cmd::cmd_pack_refs),
    ("verify-tag", [], "plumbing" => cmd::cmd_verify_tag),
    // Extended plumbing and utility leaves
    ("show-index", [], "plumbing" => cmd::cmd_show_index),
    ("check-attr", [], "plumbing" => cmd::cmd_check_attr),
    ("merge-file", [], "plumbing" => cmd::cmd_merge_file),
    ("merge-tree", [], "plumbing" => cmd::cmd_merge_tree),
    ("hook", [], "plumbing" => cmd::cmd_hook),
    ("unpack-objects", [], "plumbing" => cmd::cmd_unpack_objects),
    ("verify-pack", [], "plumbing" => cmd::cmd_verify_pack),
    ("show-branch", [], "porcelain" => cmd::cmd_show_branch),
    ("check-mailmap", [], "plumbing" => cmd::cmd_check_mailmap),
    ("column", [], "plumbing" => cmd::cmd_column),
    ("for-each-repo", [], "plumbing" => cmd::cmd_for_each_repo),
    ("fmt-merge-msg", [], "plumbing" => cmd::cmd_fmt_merge_msg),
    ("interpret-trailers", [], "plumbing" => cmd::cmd_interpret_trailers),
    ("mailinfo", [], "plumbing" => cmd::cmd_mailinfo),
    ("mailsplit", [], "plumbing" => cmd::cmd_mailsplit),
    ("get-tar-commit-id", [], "plumbing" => cmd::cmd_get_tar_commit_id),
    ("unpack-file", [], "plumbing" => cmd::cmd_unpack_file),
    ("request-pull", [], "porcelain" => cmd::cmd_request_pull),
    ("bugreport", [], "porcelain" => cmd::cmd_bugreport),
    ("diagnose", [], "porcelain" => cmd::cmd_diagnose),
    ("pack-redundant", [], "plumbing" => cmd::cmd_pack_redundant),
    ("shell", [], "server" => cmd::cmd_shell),
    ("upload-archive", [], "server" => cmd::cmd_upload_archive),
    ("commit-graph", [], "plumbing" => cmd::cmd_commit_graph),
    ("multi-pack-index", [], "plumbing" => cmd::cmd_multi_pack_index),
    ("rerere", [], "porcelain" => cmd::cmd_rerere),
    ("subtree", [], "porcelain" => cmd::cmd_subtree),
    ("fast-export", [], "plumbing" => cmd::cmd_fast_export),
    ("fast-import", [], "plumbing" => cmd::cmd_fast_import),
    ("fetch-pack", [], "transport" => cmd::cmd_fetch_pack),
    ("send-pack", [], "transport" => cmd::cmd_send_pack),
    ("http-fetch", [], "transport" => cmd::cmd_http_fetch),
    ("http-push", [], "transport" => cmd::cmd_http_push),
    // Modern Git 2.45+ / 2.54+ inspection and rewrite leaves
    ("repo", [], "porcelain" => cmd::cmd_repo),
    ("refs", [], "plumbing" => cmd::cmd_refs),
    ("survey", [], "porcelain" => cmd::cmd_survey),
    ("last-modified", [], "plumbing" => cmd::cmd_last_modified),
    ("history", [], "porcelain" => cmd::cmd_history),
    ("replay", ["replay-exp"], "porcelain" => cmd::cmd_git_replay),
    ("diff-pairs", [], "plumbing" => cmd::cmd_diff_pairs),
    ("format-rev", [], "plumbing" => cmd::cmd_format_rev),
    ("url-parse", [], "plumbing" => cmd::cmd_url_parse),
    // Merge strategy programs and merge helpers
    ("merge-index", [], "merge-strategy" => cmd::cmd_merge_index),
    ("merge-one-file", [], "merge-strategy" => cmd::cmd_merge_one_file),
    ("merge-octopus", [], "merge-strategy" => cmd::cmd_merge_octopus),
    ("merge-ours", [], "merge-strategy" => cmd::cmd_merge_ours),
    ("merge-recursive", [], "merge-strategy" => cmd::cmd_merge_recursive),
    ("merge-recursive-ours", [], "merge-strategy" => cmd::cmd_merge_recursive_ours),
    ("merge-recursive-theirs", [], "merge-strategy" => cmd::cmd_merge_recursive_theirs),
    ("merge-resolve", [], "merge-strategy" => cmd::cmd_merge_resolve),
    ("merge-subtree", [], "merge-strategy" => cmd::cmd_merge_subtree),
    // Internal helpers and remote transport helpers
    ("pickaxe", [], "internal-helper" => cmd::cmd_pickaxe),
    ("update", [], "internal-helper" => cmd::cmd_update),
    ("add--interactive", [], "internal-helper" => cmd::cmd_add_interactive_helper),
    ("bisect--helper", [], "internal-helper" => cmd::cmd_bisect_helper),
    ("checkout--worker", [], "internal-helper" => cmd::cmd_checkout_worker),
    ("env--helper", [], "internal-helper" => cmd::cmd_env_helper),
    ("sh-i18n--envsubst", [], "internal-helper" => cmd::cmd_sh_i18n_envsubst),
    ("submodule--helper", [], "internal-helper" => cmd::cmd_submodule_helper),
    ("upload-archive--writer", [], "internal-helper" => cmd::cmd_upload_archive_writer),
    ("fsmonitor--daemon", [], "internal-helper" => cmd::cmd_fsmonitor_daemon),
    ("backfill", [], "plumbing" => cmd::cmd_backfill),
    ("credential-cache", [], "credential" => cmd::cmd_credential_cache),
    ("credential-cache--daemon", [], "credential" => cmd::cmd_credential_cache_daemon),
    ("credential-helper-selector", [], "credential" => cmd::cmd_credential_helper_selector),
    ("remote-ext", [], "transport" => cmd::cmd_remote_ext),
    ("remote-fd", [], "transport" => cmd::cmd_remote_fd),
    ("remote-http", ["remote-https", "remote-ftp", "remote-ftps"], "transport" => cmd::cmd_remote_curl),
    // External tool bridges (never spawns git itself)
    ("difftool", [], "tool-bridge" => cmd::cmd_difftool),
    ("difftool--helper", [], "tool-bridge" => cmd::cmd_difftool_helper),
    ("mergetool", [], "tool-bridge" => cmd::cmd_mergetool),
    ("filter-branch", [], "tool-bridge" => cmd::cmd_filter_branch),
    ("quiltimport", [], "tool-bridge" => cmd::cmd_quiltimport),
    ("web--browse", [], "tool-bridge" => cmd::cmd_web_browse),
    ("instaweb", [], "tool-bridge" => cmd::cmd_instaweb),
    ("askpass", [], "tool-bridge" => cmd::cmd_askpass),
    ("askyesno", [], "tool-bridge" => cmd::cmd_askyesno),
    ("send-email", [], "tool-bridge" => cmd::cmd_send_email),
    ("imap-send", [], "tool-bridge" => cmd::cmd_imap_send),
    ("gui", ["gui.tcl"], "tool-bridge" => cmd::cmd_gui),
    ("citool", [], "tool-bridge" => cmd::cmd_citool),
    ("gui--askpass", [], "tool-bridge" => cmd::cmd_gui_askpass),
    ("gui--askyesno", [], "tool-bridge" => cmd::cmd_gui_askyesno),
    ("gitk", [], "external-refuse" => refuse_gitk),
    ("lfs", [], "porcelain" => cmd::cmd_lfs),
    // Explicit out-of-scope / external viewer refusals
    ("scalar", [], "external-refuse" => refuse_scalar),
    ("forge", [], "external-refuse" => refuse_forge),
    ("host-env", [], "external-refuse" => refuse_host_env),
}

/// Iterate every canonical name and alias in [`GIT_LEAF_CATALOG`].
#[cfg(test)]
pub fn known_git_leaf_names() -> impl Iterator<Item = &'static str> {
    GIT_LEAF_CATALOG
        .iter()
        .flat_map(|meta| std::iter::once(meta.name).chain(meta.aliases.iter().copied()))
}

/// Dispatch a git-owned leaf through the unified catalog.
/// Does **not** own hub/agent/flat-forge early exits — those stay in the Registry.
pub fn dispatch_git_leaf(cmd: &str, args: &[String]) -> CliResult<()> {
    crate::cmd::start_directory::remember(cmd, args);
    if matches!(cmd, "--help" | "-h") {
        return Ok(());
    }
    match resolve_git_leaf_handler(cmd) {
        Some(handler) => handler(args),
        None => Err(CliError::NotImplemented(format!(
            "command not implemented: {cmd}"
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::BTreeSet;

    #[test]
    fn git_leaf_catalog_has_100pct_parity_with_dispatcher_and_no_duplicates() {
        let mut seen = BTreeSet::new();
        for meta in GIT_LEAF_CATALOG {
            assert!(!meta.name.is_empty(), "empty leaf name in catalog");
            assert!(
                !meta.category.is_empty(),
                "empty category for leaf `{}`",
                meta.name
            );
            assert!(
                seen.insert(meta.name),
                "duplicate leaf name `{}` in GIT_LEAF_CATALOG",
                meta.name
            );
            assert!(
                resolve_git_leaf_handler(meta.name).is_some(),
                "dispatcher missing handler for catalog leaf `{}`",
                meta.name
            );
            for &alias in meta.aliases {
                assert!(
                    seen.insert(alias),
                    "duplicate alias `{alias}` in GIT_LEAF_CATALOG"
                );
                assert!(
                    resolve_git_leaf_handler(alias).is_some(),
                    "dispatcher missing handler for catalog alias `{alias}`"
                );
            }
        }

        let iterated: BTreeSet<&'static str> = known_git_leaf_names().collect();
        assert_eq!(iterated, seen);
        assert!(
            iterated.len() >= 180,
            "expected full Git leaf catalog (>=180 names), found {}",
            iterated.len()
        );

        // Spot-check key verbs and aliases plus unknown refusal.
        for verb in [
            "init",
            "init-db",
            "add",
            "stage",
            "commit",
            "status",
            "fsck-objects",
            "replay-exp",
            "remote-https",
            "gui.tcl",
            "lfs",
            "multi-pack-index",
        ] {
            assert!(iterated.contains(verb), "catalog missing `{verb}`");
        }
        assert!(resolve_git_leaf_handler("definitely-not-a-git-leaf").is_none());
        let err = dispatch_git_leaf("definitely-not-a-git-leaf", &[]).unwrap_err();
        assert!(
            err.to_string()
                .contains("command not implemented: definitely-not-a-git-leaf")
        );
    }
}
