//! `arks backfill [--min-batch-size=<n>] [--[no-]sparse]`.
//!
//! Cite: <https://git-scm.com/docs/git-backfill> (git 2.49+; G65 pin advance):
//! in a partial clone, download the blobs that are missing for paths of commits
//! reachable from `HEAD`, grouped by path for delta-compression locality and
//! batched in requests of at least `--min-batch-size` objects (default 50000)
//! from the promisor remote. `--sparse` (the default when sparse-checkout is
//! enabled) limits the paths to the sparse-checkout cone definition. An unborn
//! `HEAD` or a repository without a promisor remote has nothing to fetch.

use crate::cmd::opt_parse::{Mode, Takes, o, parse};
use crate::error::{CliError, CliResult};
use crate::util::open_repo;
use arks_object::{Commit, ObjectKind, Tree, TreeMode};
use arks_oid::Oid;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{BTreeMap, HashSet, VecDeque};

const DEFAULT_BATCH: usize = 50_000;

pub fn cmd_backfill(args: &[String]) -> CliResult<()> {
    let defs = [
        o("min-batch-size", ' ', Takes::Req, false),
        o("sparse", ' ', Takes::No, true),
    ];
    let p = parse("backfill", args, &defs, Mode::default())?;
    if !p.args().is_empty() {
        return Err(CliError::Exit(
            129,
            "usage: git backfill [--min-batch-size=<n>] [--[no-]sparse]".into(),
        ));
    }
    let batch = match p.value("min-batch-size") {
        Some(v) => v
            .parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| CliError::fatal(format!("invalid --min-batch-size value: {v}")))?,
        None => DEFAULT_BATCH,
    };
    let mut repo = open_repo()?;
    let cfg = arks_config::ConfigSet::load(Some(repo.git_dir()));
    let Some((remote_name, url)) = promisor_remote(&cfg) else {
        return Ok(());
    };
    let head = match repo.head_oid() {
        Ok(oid) => oid,
        Err(arks_repo::RepoError::Refs(arks_refs::RefsError::NotFound(_))) => {
            // Unborn HEAD (no commits yet): nothing to backfill.
            return Ok(());
        }
        Err(e) => return Err(e.into()),
    };
    let cone = resolve_sparse_cone(&repo, &cfg, p.flag("sparse"));
    let commits = reachable_commits_bfs(&repo, head)?;
    let mut prev_missing: Option<HashSet<Oid>> = None;
    // Each round can reveal more objects (missing trees hide their entries).
    for _ in 0..64 {
        let mut collector = MissingCollector::default();
        for c in &commits {
            let tree = crate::cmd::log_format::read_commit(&repo, c)?.tree;
            collect_missing_by_path(&repo, &tree, "", cone.as_deref(), &mut collector)?;
        }
        let current_missing: HashSet<Oid> = if !collector.missing_trees.is_empty() {
            collector.missing_trees.iter().copied().collect()
        } else if !collector.missing_blobs_by_path.is_empty() {
            collector
                .missing_blobs_by_path
                .values()
                .flat_map(|v| v.iter().copied())
                .collect()
        } else {
            return Ok(());
        };
        check_round_progress(&mut prev_missing, current_missing)?;
        if !collector.missing_trees.is_empty() {
            // Hydrate missing trees first so subsequent blob grouping sees the
            // full path history across all reachable commits before batching.
            for chunk in collector.missing_trees.chunks(batch) {
                fetch_batch(&mut repo, &url, &remote_name, chunk.to_vec())?;
            }
            continue;
        }
        for chunk in plan_path_grouped_batches(&collector.missing_blobs_by_path, batch) {
            fetch_batch(&mut repo, &url, &remote_name, chunk)?;
        }
    }
    Err(CliError::fatal("backfill did not converge"))
}

fn check_round_progress(
    prev_missing: &mut Option<HashSet<Oid>>,
    current_missing: HashSet<Oid>,
) -> CliResult<()> {
    if prev_missing.as_ref() == Some(&current_missing) {
        return Err(CliError::fatal(format!(
            "backfill made no progress ({} missing object(s) still absent after promisor fetch)",
            current_missing.len()
        )));
    }
    *prev_missing = Some(current_missing);
    Ok(())
}

fn resolve_sparse_cone(
    repo: &Repository,
    cfg: &arks_config::ConfigSet,
    sparse_flag: Option<bool>,
) -> Option<Vec<String>> {
    let sparse =
        sparse_flag.unwrap_or_else(|| cfg.get_bool("core.sparseCheckout").unwrap_or(false));
    if !sparse {
        return None;
    }
    // Non-cone sparse-checkout patterns (`core.sparseCheckoutCone = false`) use arbitrary
    // gitignore globs rather than directory prefixes; fall back safely to full-tree backfill
    // instead of silently dropping subdirectories as an empty cone.
    if !cfg.get_bool("core.sparseCheckoutCone").unwrap_or(true) {
        return None;
    }
    sparse_dirs(repo)
}

fn fetch_batch(
    repo: &mut Repository,
    url: &str,
    remote_name: &str,
    want_oids: Vec<Oid>,
) -> CliResult<()> {
    let opts = arks_remote::FetchOptions {
        want_oids: Some(want_oids),
        mark_promisor: true,
        ..Default::default()
    };
    let _name = arks_remote::talk_to_remote(remote_name);
    arks_remote::fetch_remote_with(repo, url, remote_name, &opts)
        .map_err(|e| CliError::fatal(e.to_string()))?;
    Ok(())
}

/// Walk reachable commits from `head` in deterministic BFS order so revisions
/// of each path are collected newest-to-oldest for delta locality.
fn reachable_commits_bfs(repo: &Repository, head: Oid) -> CliResult<Vec<Oid>> {
    let mut visited = HashSet::new();
    let mut queue = VecDeque::new();
    let mut order = Vec::new();
    visited.insert(head);
    queue.push_back(head);
    while let Some(oid) = queue.pop_front() {
        order.push(oid);
        if repo.is_shallow_commit(&oid) {
            continue;
        }
        let obj = repo.get_object(&oid)?;
        if obj.kind != ObjectKind::Commit {
            continue;
        }
        let commit = Commit::decode(&obj.payload)?;
        for parent in commit.parents {
            if visited.insert(parent) {
                queue.push_back(parent);
            }
        }
    }
    Ok(order)
}

/// Group missing blobs by path (`BTreeMap` ascending path order) into fetch
/// batches of at least `min_batch_size` objects per `git-backfill(1)`.
///
/// All missing revisions of a given path stay contiguous inside the same batch
/// so the promisor remote can delta-compress consecutive versions of that file;
/// a batch may therefore exceed `min_batch_size` by the trailing path's OIDs.
fn plan_path_grouped_batches(
    by_path: &BTreeMap<String, Vec<Oid>>,
    min_batch_size: usize,
) -> Vec<Vec<Oid>> {
    let threshold = min_batch_size.max(1);
    let mut batches = Vec::new();
    let mut current = Vec::new();
    for oids in by_path.values() {
        if oids.is_empty() {
            continue;
        }
        current.extend(oids.iter().copied());
        if current.len() >= threshold {
            batches.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        batches.push(current);
    }
    batches
}

/// Whether a file may be missing here and be with the other side.
pub(crate) fn is_partial_clone(repo: &arks_repo::Repository) -> bool {
    let cfg = arks_config::ConfigSet::load(Some(repo.common_dir()));
    cfg.get("extensions.partialClone").is_some() || promisor_remote(&cfg).is_some()
}

/// `(remote_name, url)` of the promisor remote (`extensions.partialClone`, else
/// the first remote with `remote.<name>.promisor = true`).
fn promisor_remote(cfg: &arks_config::ConfigSet) -> Option<(String, String)> {
    let name = cfg.get("extensions.partialClone").or_else(|| {
        cfg.entries()
            .iter()
            .filter(|e| {
                let k = e.key.to_ascii_lowercase();
                k.starts_with("remote.")
                    && k.ends_with(".promisor")
                    && e.value
                        .as_deref()
                        .is_some_and(|v| v.eq_ignore_ascii_case("true"))
            })
            .map(|e| e.key["remote.".len()..e.key.len() - ".promisor".len()].to_string())
            .next()
    })?;
    let url = cfg.get(&format!("remote.{name}.url"))?;
    Some((name, url))
}

/// Directories of a cone-mode sparse-checkout definition (`None` = all paths).
fn sparse_dirs(repo: &Repository) -> Option<Vec<String>> {
    let text = std::fs::read_to_string(repo.git_dir().join("info/sparse-checkout")).ok()?;
    Some(parse_sparse_cone(&text))
}

/// Parse recursive cone directories from `info/sparse-checkout`, omitting
/// parent-only prefix entries paired with `!/<parent>/*/`.
fn parse_sparse_cone(text: &str) -> Vec<String> {
    let mut parent_only = HashSet::new();
    let mut positive = Vec::new();
    for raw in text.lines() {
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') || line == "/*" || line == "!/*/" {
            continue;
        }
        if let Some(rest) = line.strip_prefix("!/") {
            if let Some(parent) = rest.strip_suffix("/*/") {
                let dir = parent.trim_matches('/');
                if !dir.is_empty() {
                    parent_only.insert(dir.to_string());
                }
            }
            continue;
        }
        if line.starts_with('!') {
            continue;
        }
        if line.starts_with('/') && line.ends_with('/') {
            let dir = line.trim_matches('/');
            if !dir.is_empty() && !positive.iter().any(|d: &String| d == dir) {
                positive.push(dir.to_string());
            }
        }
    }
    positive
        .into_iter()
        .filter(|d| !parent_only.contains(d))
        .collect()
}

/// True when a tree directory `path` should be traversed under `cone`.
fn wanted_tree(path: &str, cone: Option<&[String]>) -> bool {
    match cone {
        None => true,
        Some(dirs) => dirs.iter().any(|d| {
            d == path || path.starts_with(&format!("{d}/")) || d.starts_with(&format!("{path}/"))
        }),
    }
}

/// True when a blob at `path` belongs to the cone-mode sparse-checkout set.
fn wanted_blob(path: &str, cone: Option<&[String]>) -> bool {
    match cone {
        None => true,
        Some(dirs) => {
            let Some((parent, _)) = path.rsplit_once('/') else {
                // Top-level files are always included in cone mode.
                return true;
            };
            dirs.iter().any(|d| {
                d == parent
                    || parent.starts_with(&format!("{d}/"))
                    || d.starts_with(&format!("{parent}/"))
            })
        }
    }
}

/// True when `prefix` is already inside a recursive cone directory (or full-tree mode),
/// meaning every descendant of the tree at `prefix` is unconditionally wanted.
fn is_inside_recursive_cone(prefix: &str, cone: Option<&[String]>) -> bool {
    match cone {
        None => true,
        Some(dirs) => {
            !prefix.is_empty()
                && dirs
                    .iter()
                    .any(|d| d == prefix || prefix.starts_with(&format!("{d}/")))
        }
    }
}

#[derive(Default)]
struct MissingCollector {
    /// Visited `(tree_oid, optional_parent_prefix)` pairs: `None` means the tree was
    /// fully walked inside a recursive cone (or full-tree mode); `Some(prefix)` means
    /// it was walked partially under a specific parent-only cone prefix.
    seen_trees: HashSet<(Oid, Option<String>)>,
    seen_missing_trees: HashSet<Oid>,
    seen_blobs: HashSet<Oid>,
    missing_trees: Vec<Oid>,
    missing_blobs_by_path: BTreeMap<String, Vec<Oid>>,
}

fn collect_missing_by_path(
    repo: &Repository,
    tree: &Oid,
    prefix: &str,
    cone: Option<&[String]>,
    out: &mut MissingCollector,
) -> CliResult<()> {
    if out.seen_trees.contains(&(*tree, None)) {
        return Ok(());
    }
    let visit_key = if is_inside_recursive_cone(prefix, cone) {
        (*tree, None)
    } else {
        (*tree, Some(prefix.to_string()))
    };
    if !out.seen_trees.insert(visit_key) {
        return Ok(());
    }
    if !repo.store().exists(tree)? {
        if out.seen_missing_trees.insert(*tree) {
            out.missing_trees.push(*tree);
        }
        return Ok(());
    }
    let obj = repo.get_object(tree)?;
    if obj.kind != ObjectKind::Tree {
        return Ok(());
    }
    for e in Tree::decode(&obj.payload, repo.oid_kind())?.entries {
        let path = if prefix.is_empty() {
            e.name.clone()
        } else {
            format!("{prefix}/{}", e.name)
        };
        match e.mode {
            TreeMode::Tree => {
                if !wanted_tree(&path, cone) {
                    continue;
                }
                collect_missing_by_path(repo, &e.oid, &path, cone, out)?;
            }
            TreeMode::Gitlink => {}
            _ => {
                if !wanted_blob(&path, cone) {
                    continue;
                }
                if out.seen_blobs.insert(e.oid) && !repo.store().exists(&e.oid)? {
                    out.missing_blobs_by_path
                        .entry(path)
                        .or_default()
                        .push(e.oid);
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::{
        MissingCollector, check_round_progress, collect_missing_by_path, parse_sparse_cone,
        plan_path_grouped_batches, resolve_sparse_cone, wanted_blob, wanted_tree,
    };
    use arks_config::{ConfigScope, ConfigSet};
    use arks_object::{ObjectKind, RawObject, Tree, TreeEntry, TreeMode};
    use arks_oid::Oid;
    use arks_repo::Repository;
    use arks_store::{ObjectFormat, ObjectStore};
    use std::collections::{BTreeMap, HashSet};
    use tempfile::TempDir;

    fn oid(n: u8) -> Oid {
        Oid::from_hex(&format!("{n:040x}")).unwrap()
    }

    fn seed_bare_repo() -> (TempDir, Repository) {
        let tmp = TempDir::new().unwrap();
        let git = tmp.path();
        std::fs::create_dir_all(git.join("objects")).unwrap();
        std::fs::create_dir_all(git.join("refs/heads")).unwrap();
        std::fs::create_dir_all(git.join("info")).unwrap();
        std::fs::write(git.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::write(
            git.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = true\n",
        )
        .unwrap();
        let repo = Repository::open(git).unwrap();
        (tmp, repo)
    }

    fn store_tree(repo: &mut Repository, entries: Vec<TreeEntry>) -> Oid {
        let tree = Tree::new(entries).unwrap();
        repo.store_mut()
            .put(
                ObjectFormat::Sha1,
                &RawObject::new(ObjectKind::Tree, tree.encode().unwrap()),
            )
            .unwrap()
    }

    #[test]
    fn cone_paths_simple_and_nested() {
        let simple = vec!["src".to_string()];
        assert!(wanted_blob("README", Some(&simple)));
        assert!(wanted_blob("src/a.rs", Some(&simple)));
        assert!(wanted_blob("src/sub/b.rs", Some(&simple)));
        assert!(!wanted_blob("docs/x.md", Some(&simple)));
        assert!(wanted_blob("docs/x.md", None));
        assert!(wanted_tree("src", Some(&simple)));
        assert!(wanted_tree("src/sub", Some(&simple)));
        assert!(!wanted_tree("docs", Some(&simple)));

        // Nested cone `/src/` + `!/src/*/` + `/src/core/`:
        // root files, immediate `src/*` files, and everything under `src/core/`
        // are included; sibling subtrees like `src/other/` are excluded.
        let cone_text = "/*\n!/*/\n/src/\n!/src/*/\n/src/core/\n";
        let nested = parse_sparse_cone(cone_text);
        assert_eq!(nested, vec!["src/core".to_string()]);
        assert!(wanted_tree("src", Some(&nested)));
        assert!(wanted_tree("src/core", Some(&nested)));
        assert!(wanted_tree("src/core/sub", Some(&nested)));
        assert!(!wanted_tree("src/other", Some(&nested)));
        assert!(wanted_blob("README.md", Some(&nested)));
        assert!(wanted_blob("src/lib.rs", Some(&nested)));
        assert!(wanted_blob("src/core/a.rs", Some(&nested)));
        assert!(wanted_blob("src/core/sub/b.rs", Some(&nested)));
        assert!(!wanted_blob("src/other/c.rs", Some(&nested)));
        assert!(!wanted_blob("docs/guide.md", Some(&nested)));
    }

    #[test]
    fn path_grouped_batches_preserve_path_order_and_delta_locality() {
        let mut by_path: BTreeMap<String, Vec<Oid>> = BTreeMap::new();
        by_path.insert("src/z.rs".into(), vec![oid(10), oid(11)]);
        by_path.insert("README.md".into(), vec![oid(1)]);
        by_path.insert("docs/a.md".into(), vec![oid(2), oid(3), oid(4)]);
        by_path.insert("src/a.rs".into(), vec![oid(5)]);

        // Lexicographical path order: README.md (1), docs/a.md (3), src/a.rs (1), src/z.rs (2).
        // With min_batch_size = 2:
        // - Batch 1: README.md + all 3 revisions of docs/a.md (len 4 >= 2; never splits docs/a.md)
        // - Batch 2: src/a.rs + all 2 revisions of src/z.rs (len 3 >= 2)
        let batches = plan_path_grouped_batches(&by_path, 2);
        assert_eq!(
            batches,
            vec![
                vec![oid(1), oid(2), oid(3), oid(4)],
                vec![oid(5), oid(10), oid(11)],
            ]
        );

        // With min_batch_size = 1: one batch per path, in sorted path order.
        let per_path = plan_path_grouped_batches(&by_path, 1);
        assert_eq!(
            per_path,
            vec![
                vec![oid(1)],
                vec![oid(2), oid(3), oid(4)],
                vec![oid(5)],
                vec![oid(10), oid(11)],
            ]
        );

        // With min_batch_size larger than total objects: single path-ordered batch.
        let single = plan_path_grouped_batches(&by_path, 100);
        assert_eq!(
            single,
            vec![vec![
                oid(1),
                oid(2),
                oid(3),
                oid(4),
                oid(5),
                oid(10),
                oid(11)
            ]]
        );
    }

    #[test]
    fn empty_cone_includes_only_root_files() {
        let empty = parse_sparse_cone("/*\n!/*/\n");
        assert!(empty.is_empty());
        assert!(wanted_blob("README.md", Some(&empty)));
        assert!(!wanted_blob("src/main.rs", Some(&empty)));
        assert!(!wanted_tree("src", Some(&empty)));
    }

    #[test]
    fn nested_cone_shared_tree_oid_not_skipped_across_prefixes() {
        let (_tmp, mut repo) = seed_bare_repo();

        // Missing blobs referenced from trees (intentionally not written to object store).
        let core_blob = oid(0xa1);
        let sub_blob = oid(0xa2);
        let imm_blob = oid(0xa3);
        let excluded_blob = oid(0xa4);

        let core_tree = store_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "core.rs".into(),
                oid: core_blob,
            }],
        );
        let sub_tree = store_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "deep.rs".into(),
                oid: sub_blob,
            }],
        );
        let other_tree = store_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::File,
                name: "skip.rs".into(),
                oid: excluded_blob,
            }],
        );

        // Shared tree reused at multiple prefixes in the same root tree.
        let shared_tree = store_tree(
            &mut repo,
            vec![
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "core".into(),
                    oid: core_tree,
                },
                TreeEntry {
                    mode: TreeMode::File,
                    name: "imm.txt".into(),
                    oid: imm_blob,
                },
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "other".into(),
                    oid: other_tree,
                },
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "sub".into(),
                    oid: sub_tree,
                },
            ],
        );

        let alpha_tree = store_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::Tree,
                name: "shared".into(),
                oid: shared_tree,
            }],
        );
        let beta_tree = store_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::Tree,
                name: "shared".into(),
                oid: shared_tree,
            }],
        );
        let gamma_tree = store_tree(
            &mut repo,
            vec![TreeEntry {
                mode: TreeMode::Tree,
                name: "shared".into(),
                oid: shared_tree,
            }],
        );

        let root_tree = store_tree(
            &mut repo,
            vec![
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "alpha".into(),
                    oid: alpha_tree,
                },
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "beta".into(),
                    oid: beta_tree,
                },
                TreeEntry {
                    mode: TreeMode::Tree,
                    name: "gamma".into(),
                    oid: gamma_tree,
                },
            ],
        );

        // Case 1: `shared_tree` visited first under parent-only prefix `alpha/shared`
        // (for nested cone `alpha/shared/core`), then again inside recursive cone `beta`
        // (`beta/shared`). Must NOT skip `beta/shared/sub/deep.rs` or `beta/shared/other/skip.rs`!
        let cone1 = vec!["alpha/shared/core".to_string(), "beta".to_string()];
        let mut c1 = MissingCollector::default();
        collect_missing_by_path(&repo, &root_tree, "", Some(&cone1), &mut c1).unwrap();
        let got1: HashSet<Oid> = c1
            .missing_blobs_by_path
            .values()
            .flat_map(|v| v.iter().copied())
            .collect();
        assert!(got1.contains(&core_blob));
        assert!(got1.contains(&imm_blob));
        assert!(got1.contains(&sub_blob));
        assert!(got1.contains(&excluded_blob));

        // Case 2: `shared_tree` visited under TWO distinct parent-only prefixes
        // (`alpha/shared` for `alpha/shared/core` and `gamma/shared` for `gamma/shared/sub`).
        // Both `core_blob` and `sub_blob` MUST be collected while `excluded_blob` stays excluded.
        let cone2 = vec![
            "alpha/shared/core".to_string(),
            "gamma/shared/sub".to_string(),
        ];
        let mut c2 = MissingCollector::default();
        collect_missing_by_path(&repo, &root_tree, "", Some(&cone2), &mut c2).unwrap();
        let got2: HashSet<Oid> = c2
            .missing_blobs_by_path
            .values()
            .flat_map(|v| v.iter().copied())
            .collect();
        assert!(got2.contains(&core_blob));
        assert!(got2.contains(&imm_blob));
        assert!(got2.contains(&sub_blob));
        assert!(!got2.contains(&excluded_blob));
    }

    #[test]
    fn sparse_config_bool_variants_and_non_cone_fallback() {
        let (_tmp, repo) = seed_bare_repo();
        std::fs::write(
            repo.git_dir().join("info/sparse-checkout"),
            "/*\n!/*/\n/src/\n",
        )
        .unwrap();

        // Honors `1` / `yes` / `on` for `core.sparseCheckout`.
        for truthy in ["1", "yes", "on", "true"] {
            let mut cfg = ConfigSet::new();
            cfg.push(
                "core.sparseCheckout".into(),
                Some(truthy.into()),
                ConfigScope::Local,
            );
            assert_eq!(
                resolve_sparse_cone(&repo, &cfg, None),
                Some(vec!["src".to_string()]),
                "truthy={truthy}"
            );
        }

        // Non-cone mode (`core.sparseCheckoutCone = false`) falls back safely to full-tree (`None`).
        let mut non_cone = ConfigSet::new();
        non_cone.push(
            "core.sparseCheckout".into(),
            Some("true".into()),
            ConfigScope::Local,
        );
        non_cone.push(
            "core.sparseCheckoutCone".into(),
            Some("false".into()),
            ConfigScope::Local,
        );
        assert_eq!(resolve_sparse_cone(&repo, &non_cone, None), None);
        assert_eq!(resolve_sparse_cone(&repo, &non_cone, Some(true)), None);
    }

    #[test]
    fn zero_progress_round_fails_fast() {
        let mut prev = None;
        let round1: HashSet<Oid> = [oid(1), oid(2)].into_iter().collect();
        check_round_progress(&mut prev, round1.clone()).unwrap();
        // Progress (shrinking set) succeeds.
        let round2: HashSet<Oid> = [oid(2)].into_iter().collect();
        check_round_progress(&mut prev, round2.clone()).unwrap();
        // Identical missing set twice in a row fails fast.
        let err = check_round_progress(&mut prev, round2)
            .unwrap_err()
            .to_string();
        assert!(err.contains("no progress"), "{err}");
    }
}
