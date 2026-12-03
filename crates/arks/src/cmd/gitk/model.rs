//! Native `gitk` commit DAG query model, ref decorations, lane allocation,
//! pickaxe filtering, commit diff loading, and text/diff search.

use super::GitkOpts;
use crate::cmd::date_spec::strftime;
use crate::cmd::diffcore::options::{DiffOptions, Pickaxe};
use crate::cmd::diffcore::{Content, Pair, pickaxe_hit, tree_pairs};
use crate::cmd::revwalk::{Order, Walked, resolve_tips, walk};
use crate::cmd::shared::{abbrev_hex, peel_tags, resolve_rev};
use crate::cmd::unified_diff::write_file_patch_ctx;
use crate::error::CliResult;
use arks_object::{Commit, ObjectKind};
use arks_oid::Oid;
use arks_refs::RefTarget;
use arks_repo::Repository;
use arks_store::ObjectStore;
use std::collections::{HashMap, HashSet};

/// Classification for commit ref badges.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefKind {
    Head,
    Branch,
    Tag,
    Remote,
}

/// Ref badge attached to a commit row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefBadge {
    pub kind: RefKind,
    pub label: String,
}

/// Directed edge from a commit row/column to a parent row/column for SVG rendering.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SvgEdge {
    pub from_col: usize,
    pub to_col: usize,
    pub to_row: usize,
    pub color: usize,
}

/// One row in the commit DAG table.
#[derive(Clone, Debug)]
pub struct CommitRow {
    pub oid: Oid,
    pub short_oid: String,
    pub parents: Vec<Oid>,
    pub subject: String,
    pub author_name: String,
    pub author_email: String,
    pub author_date: String,
    pub committer_name: String,
    pub committer_email: String,
    pub committer_date: String,
    pub message: String,
    pub refs: Vec<RefBadge>,
    pub graph_prefix: String,
    pub lane: usize,
    pub color: usize,
    pub max_lanes: usize,
    pub edges: Vec<SvgEdge>,
}

/// Changed file entry inside a commit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct FileChange {
    pub status: char,
    pub path: String,
    pub insertions: usize,
    pub deletions: usize,
}

/// Detailed commit view: metadata, changed files, unified diff lines, and
/// line offsets per file path.
#[derive(Clone, Debug)]
pub struct CommitDetail {
    pub oid: String,
    pub short_oid: String,
    pub parents: Vec<String>,
    pub refs: Vec<RefBadge>,
    pub author: String,
    pub author_date: String,
    pub committer: String,
    pub committer_date: String,
    pub message: String,
    pub files: Vec<FileChange>,
    pub diff_lines: Vec<String>,
    pub file_offsets: Vec<(String, usize)>,
}

/// Loaded `gitk` repository state shared between TUI and `--web` modes.
pub struct GitkModel {
    pub repo: Repository,
    pub commits: Vec<CommitRow>,
    pub initial_selected: usize,
    pub specs: Vec<String>,
    pub all_refs: Vec<RefBadge>,
}

impl GitkModel {
    /// Load commits, DAG lanes, ref decorations, and optional selection index.
    pub fn load(repo: Repository, opts: &GitkOpts) -> CliResult<Self> {
        let mut rev = opts.rev.clone();
        rev.order.get_or_insert(Order::Topo);
        let cap = rev.max_count;
        if opts.pickaxe.is_some() {
            rev.max_count = None;
        }

        let explicit_revs = !rev.revs.is_empty();
        let tips = match resolve_tips(&repo, &rev, Some("HEAD")) {
            Ok(t) => t,
            Err(_) if !explicit_revs && repo.head_oid().is_err() => {
                let (_, all_refs) = collect_ref_badges(&repo)?;
                return Ok(Self {
                    repo,
                    commits: Vec::new(),
                    initial_selected: 0,
                    specs: rev.specs,
                    all_refs,
                });
            }
            Err(e) => return Err(e),
        };

        let mut walked = walk(&repo, &rev, &tips)?;
        if let Some(needle) = opts.pickaxe.as_deref() {
            walked = filter_pickaxe(&repo, walked, needle, &rev.specs)?;
            if let Some(n) = cap {
                walked.truncate(n);
            }
        }

        let (ref_map, all_refs) = collect_ref_badges(&repo)?;
        let mut commits: Vec<CommitRow> = walked
            .into_iter()
            .map(|w| row_from_walked(&repo, w, &ref_map))
            .collect();
        assign_dag_lanes(&mut commits);

        let initial_selected = if let Some(target) = opts.select_commit.as_deref() {
            if let Ok(oid) = resolve_rev(&repo, target) {
                commits.iter().position(|c| c.oid == oid).unwrap_or(0)
            } else {
                0
            }
        } else {
            0
        };

        Ok(Self {
            repo,
            commits,
            initial_selected,
            specs: rev.specs,
            all_refs,
        })
    }

    /// Compute full metadata, changed file list, and unified diff lines for commit `idx`.
    pub fn commit_detail(&self, idx: usize) -> CliResult<CommitDetail> {
        let row = self.commits.get(idx).ok_or_else(|| {
            crate::error::CliError::Msg(format!("commit index out of bounds: {idx}"))
        })?;
        let commit_obj = self.repo.get_object(&row.oid)?;
        let commit = Commit::decode(&commit_obj.payload)?;
        let parent_tree = if !self.repo.is_shallow_commit(&row.oid)
            && let Some(p) = commit.parents.first()
        {
            let pobj = self.repo.get_object(p)?;
            Some(Commit::decode(&pobj.payload)?.tree)
        } else {
            None
        };

        let pairs = tree_pairs(
            &self.repo,
            parent_tree.as_ref(),
            Some(&commit.tree),
            true,
            false,
            &self.specs,
        )?;
        let content = Content::new(&self.repo);
        let fmt = self.repo.object_format();

        let mut files = Vec::with_capacity(pairs.len());
        let mut diff_lines = Vec::new();
        let mut file_offsets = Vec::with_capacity(pairs.len());

        for pair in &pairs {
            let status = pair.status();
            let path = pair.path().to_string();
            let old_bytes = match &pair.old {
                Some(s) if !s.is_tree() => Some(content.bytes(s)?),
                _ => None,
            };
            let new_bytes = match &pair.new {
                Some(s) if !s.is_tree() => Some(content.bytes(s)?),
                _ => None,
            };
            let mut buf = Vec::new();
            write_file_patch_ctx(
                &mut buf,
                fmt,
                &path,
                old_bytes.as_deref().map(Vec::as_slice),
                new_bytes.as_deref().map(Vec::as_slice),
                3,
            )?;
            let patch_text = String::from_utf8_lossy(&buf);
            let offset = diff_lines.len();
            file_offsets.push((path.clone(), offset));
            let (mut insertions, mut deletions) = (0usize, 0usize);
            for line in patch_text.lines() {
                if line.starts_with('+') && !line.starts_with("+++") {
                    insertions += 1;
                } else if line.starts_with('-') && !line.starts_with("---") {
                    deletions += 1;
                }
                diff_lines.push(line.to_string());
            }
            files.push(FileChange {
                status,
                path,
                insertions,
                deletions,
            });
        }

        Ok(CommitDetail {
            oid: row.oid.to_hex(),
            short_oid: row.short_oid.clone(),
            parents: row.parents.iter().map(Oid::to_hex).collect(),
            refs: row.refs.clone(),
            author: format!("{} <{}>", row.author_name, row.author_email),
            author_date: row.author_date.clone(),
            committer: format!("{} <{}>", row.committer_name, row.committer_email),
            committer_date: row.committer_date.clone(),
            message: row.message.clone(),
            files,
            diff_lines,
            file_offsets,
        })
    }

    /// Find the next (or previous) commit matching `query` across OID, author,
    /// refs, commit message, or unified diff text.
    pub fn search(
        &self,
        query: &str,
        start_after: Option<usize>,
        backwards: bool,
    ) -> Option<usize> {
        let q = query.trim().to_ascii_lowercase();
        if q.is_empty() || self.commits.is_empty() {
            return None;
        }
        let n = self.commits.len();
        let start = start_after
            .map(|i| i % n)
            .unwrap_or(if backwards { 0 } else { n - 1 });
        for step in 1..=n {
            let idx = if backwards {
                (start + n - (step % n)) % n
            } else {
                (start + step) % n
            };
            if self.commit_matches(idx, &q) {
                return Some(idx);
            }
        }
        None
    }

    fn commit_matches(&self, idx: usize, q_lower: &str) -> bool {
        let c = &self.commits[idx];
        if c.oid.to_hex().to_ascii_lowercase().contains(q_lower)
            || c.subject.to_ascii_lowercase().contains(q_lower)
            || c.message.to_ascii_lowercase().contains(q_lower)
            || c.author_name.to_ascii_lowercase().contains(q_lower)
            || c.author_email.to_ascii_lowercase().contains(q_lower)
            || c.refs
                .iter()
                .any(|r| r.label.to_ascii_lowercase().contains(q_lower))
        {
            return true;
        }
        if let Ok(detail) = self.commit_detail(idx) {
            if detail
                .files
                .iter()
                .any(|f| f.path.to_ascii_lowercase().contains(q_lower))
            {
                return true;
            }
            if detail
                .diff_lines
                .iter()
                .any(|l| l.to_ascii_lowercase().contains(q_lower))
            {
                return true;
            }
        }
        false
    }
}

fn filter_pickaxe(
    repo: &Repository,
    walked: Vec<Walked>,
    needle: &str,
    specs: &[String],
) -> CliResult<Vec<Walked>> {
    let content = Content::new(repo);
    let diff_opts = DiffOptions {
        pickaxe: Some(Pickaxe::Count(needle.to_string())),
        ..Default::default()
    };
    let mut out = Vec::new();
    for w in walked {
        let parent_tree = if !repo.is_shallow_commit(&w.oid)
            && let Some(p) = w.commit.parents.first()
        {
            let pobj = repo.get_object(p)?;
            Some(Commit::decode(&pobj.payload)?.tree)
        } else {
            None
        };
        let pairs: Vec<Pair> = tree_pairs(
            repo,
            parent_tree.as_ref(),
            Some(&w.commit.tree),
            true,
            false,
            specs,
        )?;
        let mut hit = false;
        for pair in &pairs {
            if pickaxe_hit(&content, &diff_opts, pair)? {
                hit = true;
                break;
            }
        }
        if hit {
            out.push(w);
        }
    }
    Ok(out)
}

type RefBadgesByOid = (HashMap<Oid, Vec<RefBadge>>, Vec<RefBadge>);

fn collect_ref_badges(repo: &Repository) -> CliResult<RefBadgesByOid> {
    let mut map: HashMap<Oid, Vec<RefBadge>> = HashMap::new();
    let mut all_refs = Vec::new();
    let head_branch = match repo.head_target() {
        Ok(RefTarget::Symbolic(s)) => Some(s),
        _ => None,
    };

    let mut refs = repo.refs().list_refs("refs/")?;
    refs.sort_by(|a, b| a.0.cmp(&b.0));

    if let Ok(head_oid) = repo.head_oid() {
        let label = match &head_branch {
            Some(b) => format!("HEAD -> {}", b.strip_prefix("refs/heads/").unwrap_or(b)),
            None => "HEAD".to_string(),
        };
        let badge = RefBadge {
            kind: RefKind::Head,
            label,
        };
        map.entry(head_oid).or_default().push(badge.clone());
        all_refs.push(badge);
    }

    for (name, oid) in refs {
        let (kind, label) = if let Some(t) = name.strip_prefix("refs/tags/") {
            (RefKind::Tag, t.to_string())
        } else if let Some(h) = name.strip_prefix("refs/heads/") {
            (RefKind::Branch, h.to_string())
        } else if let Some(r) = name.strip_prefix("refs/remotes/") {
            (RefKind::Remote, r.to_string())
        } else {
            (RefKind::Branch, name.clone())
        };
        let mut target = oid;
        if kind == RefKind::Tag
            && let Ok(obj) = repo.store().get(&oid)
            && obj.kind == ObjectKind::Tag
            && let Ok(peeled) = peel_tags(repo, &oid)
        {
            target = peeled;
        }
        let badge = RefBadge { kind, label };
        all_refs.push(badge.clone());
        if Some(&name) == head_branch.as_ref() {
            continue;
        }
        map.entry(target).or_default().push(badge);
    }

    Ok((map, all_refs))
}

fn row_from_walked(
    repo: &Repository,
    w: Walked,
    ref_map: &HashMap<Oid, Vec<RefBadge>>,
) -> CommitRow {
    let short_oid = abbrev_hex(repo, &w.oid, 7);
    let subject = w
        .commit
        .message
        .lines()
        .next()
        .unwrap_or("")
        .trim_end()
        .to_string();
    let author_date = strftime(
        "%Y-%m-%d %H:%M %z",
        w.commit.author.timestamp,
        &w.commit.author.timezone,
    );
    let committer_date = strftime(
        "%Y-%m-%d %H:%M %z",
        w.commit.committer.timestamp,
        &w.commit.committer.timezone,
    );
    let refs = ref_map.get(&w.oid).cloned().unwrap_or_default();
    CommitRow {
        oid: w.oid,
        short_oid,
        parents: w.parents,
        subject,
        author_name: w.commit.author.name,
        author_email: w.commit.author.email,
        author_date,
        committer_name: w.commit.committer.name,
        committer_email: w.commit.committer.email,
        committer_date,
        message: w.commit.message,
        refs,
        graph_prefix: String::new(),
        lane: 0,
        color: 0,
        max_lanes: 1,
        edges: Vec::new(),
    }
}

/// Assign deterministic DAG lanes, Unicode graph prefixes, and SVG parent edges.
pub fn assign_dag_lanes(commits: &mut [CommitRow]) {
    if commits.is_empty() {
        return;
    }
    let mut row_by_oid: HashMap<Oid, usize> = HashMap::with_capacity(commits.len());
    for (idx, c) in commits.iter().enumerate() {
        row_by_oid.insert(c.oid, idx);
    }

    let mut active: Vec<Oid> = Vec::new();
    let mut active_colors: Vec<usize> = Vec::new();
    let mut next_color = 0usize;
    let mut max_width = 1usize;

    for commit in commits.iter_mut() {
        let oid = commit.oid;
        let parents = commit.parents.clone();

        let (lane, color) = if let Some(pos) = active.iter().position(|x| *x == oid) {
            (pos, active_colors[pos])
        } else {
            let pos = active.len();
            let c = next_color % 6;
            next_color += 1;
            active.push(oid);
            active_colors.push(c);
            (pos, c)
        };

        let before_len = active.len();
        let mut prefix = String::with_capacity(before_len * 2 + 4);
        for (col, &lane_oid) in active.iter().enumerate() {
            if col == lane {
                prefix.push('●');
            } else if lane_oid == oid {
                prefix.push('╯');
            } else {
                prefix.push('│');
            }
            if col + 1 < before_len {
                if col == lane && parents.len() > 1 {
                    prefix.push('╮');
                } else {
                    prefix.push(' ');
                }
            }
        }
        if parents.len() > 1 && lane + 1 == before_len {
            prefix.push('╮');
        }

        let mut next_active: Vec<Oid> = Vec::with_capacity(before_len + parents.len());
        let mut next_colors: Vec<usize> = Vec::with_capacity(before_len + parents.len());
        let mut seen_next: HashSet<Oid> = HashSet::new();

        for (col, (&lane_oid, &lane_col)) in active.iter().zip(active_colors.iter()).enumerate() {
            if col == lane {
                for (p_idx, &p_oid) in parents.iter().enumerate() {
                    if seen_next.insert(p_oid) {
                        let p_color = if p_idx == 0 {
                            lane_col
                        } else {
                            let c = next_color % 6;
                            next_color += 1;
                            c
                        };
                        next_active.push(p_oid);
                        next_colors.push(p_color);
                    }
                }
            } else if lane_oid != oid && seen_next.insert(lane_oid) {
                next_active.push(lane_oid);
                next_colors.push(lane_col);
            }
        }

        max_width = max_width.max(before_len).max(next_active.len()).max(1);
        commit.lane = lane;
        commit.color = color;
        commit.graph_prefix = prefix;

        active = next_active;
        active_colors = next_colors;
    }

    for row_idx in 0..commits.len() {
        commits[row_idx].max_lanes = max_width;
        let from_col = commits[row_idx].lane;
        let color = commits[row_idx].color;
        let parents = commits[row_idx].parents.clone();
        let mut edges = Vec::with_capacity(parents.len());
        for p in parents {
            if let Some(&to_row) = row_by_oid.get(&p) {
                let to_col = commits[to_row].lane;
                edges.push(SvgEdge {
                    from_col,
                    to_col,
                    to_row,
                    color,
                });
            }
        }
        commits[row_idx].edges = edges;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use arks_object::{RawObject, Signature, Tree, TreeEntry, TreeMode};
    use arks_store::ObjectStore;
    use tempfile::TempDir;

    fn sig(name: &str, ts: i64) -> Signature {
        Signature {
            name: name.to_string(),
            email: format!("{}@example.com", name.to_ascii_lowercase()),
            timestamp: ts,
            timezone: "+0000".to_string(),
        }
    }

    fn init_test_repo() -> (TempDir, Repository) {
        let tmp = TempDir::new().unwrap();
        let gd = tmp.path().join(".git");
        std::fs::create_dir_all(gd.join("objects")).unwrap();
        std::fs::create_dir_all(gd.join("refs/heads")).unwrap();
        std::fs::create_dir_all(gd.join("refs/tags")).unwrap();
        std::fs::write(gd.join("HEAD"), b"ref: refs/heads/main\n").unwrap();
        std::fs::write(
            gd.join("config"),
            b"[core]\n\trepositoryformatversion = 0\n\tbare = false\n",
        )
        .unwrap();
        let repo = Repository::open(&gd).unwrap();
        (tmp, repo)
    }

    fn put_commit(
        repo: &mut Repository,
        files: &[(&str, &[u8])],
        parents: Vec<Oid>,
        author: &str,
        ts: i64,
        msg: &str,
    ) -> Oid {
        let fmt = repo.object_format();
        let mut entries = Vec::new();
        for &(name, data) in files {
            let blob = repo
                .store_mut()
                .put(fmt, &RawObject::new(ObjectKind::Blob, data))
                .unwrap();
            entries.push(TreeEntry {
                mode: TreeMode::File,
                name: name.to_string(),
                oid: blob,
            });
        }
        entries.sort_by(|a, b| a.name.cmp(&b.name));
        let tree_bytes = Tree { entries }.encode().unwrap();
        let tree = repo
            .store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Tree, tree_bytes))
            .unwrap();
        let commit_bytes = Commit {
            tree,
            parents,
            author: sig(author, ts),
            committer: sig(author, ts),
            gpgsig: None,
            message: format!("{msg}\n"),
        }
        .encode()
        .unwrap();
        repo.store_mut()
            .put(fmt, &RawObject::new(ObjectKind::Commit, commit_bytes))
            .unwrap()
    }

    #[test]
    fn loads_dag_lanes_decorations_pickaxe_detail_and_search() {
        let (_tmp, mut repo) = init_test_repo();
        let c1 = put_commit(
            &mut repo,
            &[("a.txt", b"hello\n")],
            vec![],
            "Alice",
            1700000000,
            "initial commit",
        );
        let c2 = put_commit(
            &mut repo,
            &[("a.txt", b"hello\n"), ("b.txt", b"feature needle\n")],
            vec![c1],
            "Bob",
            1700000100,
            "add feature branch",
        );
        let c3 = put_commit(
            &mut repo,
            &[("a.txt", b"hello main\n")],
            vec![c1],
            "Alice",
            1700000200,
            "mainline hotfix",
        );
        let c4 = put_commit(
            &mut repo,
            &[("a.txt", b"hello main\n"), ("b.txt", b"feature needle\n")],
            vec![c3, c2],
            "Alice",
            1700000300,
            "merge feature into main",
        );
        repo.refs_mut()
            .update("refs/heads/main", &c4, None)
            .unwrap();
        repo.refs_mut()
            .update("refs/heads/feat", &c2, None)
            .unwrap();
        repo.refs_mut().update("refs/tags/v0.1", &c1, None).unwrap();

        let opts = GitkOpts {
            select_commit: Some(c2.to_hex()),
            ..Default::default()
        };
        let model = GitkModel::load(repo, &opts).unwrap();
        assert_eq!(model.commits.len(), 4);
        assert_eq!(model.commits[0].oid, c4);
        assert!(model.commits[0].graph_prefix.contains('●'));
        assert!(model.commits[0].graph_prefix.contains('╮'));
        assert!(model.commits[0].max_lanes >= 2);
        assert_eq!(model.commits[0].edges.len(), 2);
        assert!(
            model.commits[0]
                .refs
                .iter()
                .any(|r| r.kind == RefKind::Head && r.label == "HEAD -> main")
        );
        assert_eq!(model.commits[model.initial_selected].oid, c2);

        // Diff detail + file offsets.
        let feat_detail = model.commit_detail(model.initial_selected).unwrap();
        assert_eq!(feat_detail.files.len(), 1);
        assert_eq!(feat_detail.files[0].status, 'A');
        assert_eq!(feat_detail.files[0].path, "b.txt");
        assert_eq!(feat_detail.files[0].insertions, 1);
        assert_eq!(feat_detail.file_offsets.len(), 1);
        assert!(
            feat_detail
                .diff_lines
                .iter()
                .any(|l| l.contains("+feature needle"))
        );

        // Search across message and diff.
        let hit = model.search("hotfix", Some(0), false);
        assert!(hit.is_some());
        assert_eq!(model.commits[hit.unwrap()].oid, c3);
        let diff_hit = model.search("feature needle", None, false);
        assert!(diff_hit.is_some());

        // Pickaxe -S filters only commits changing occurrences of `needle`.
        let pick_opts = GitkOpts {
            pickaxe: Some("needle".to_string()),
            ..Default::default()
        };
        let repo2 = Repository::open(model.repo.git_dir()).unwrap();
        let pick_model = GitkModel::load(repo2, &pick_opts).unwrap();
        assert!(!pick_model.commits.is_empty());
        assert!(
            pick_model
                .commits
                .iter()
                .all(|c| c.oid != c1 && c.oid != c3)
        );
    }

    #[test]
    fn handles_unborn_repo_gracefully() {
        let (_tmp, repo) = init_test_repo();
        let model = GitkModel::load(repo, &GitkOpts::default()).unwrap();
        assert!(model.commits.is_empty());
        assert_eq!(model.initial_selected, 0);
        assert!(model.search("anything", None, false).is_none());
        assert!(model.commit_detail(0).is_err());
    }

    #[test]
    fn shallow_commit_detail_and_pickaxe_do_not_fail_on_missing_parent() {
        let (_tmp, mut repo) = init_test_repo();
        let missing_parent = Oid::from_hex("1111111111111111111111111111111111111111").unwrap();
        let c1 = put_commit(
            &mut repo,
            &[("shallow.txt", b"graft needle\n")],
            vec![missing_parent],
            "Alice",
            1700000000,
            "shallow boundary commit",
        );
        repo.refs_mut()
            .update("refs/heads/main", &c1, None)
            .unwrap();
        std::fs::write(repo.git_dir().join("shallow"), format!("{}\n", c1.to_hex())).unwrap();

        let git_dir = repo.git_dir().to_path_buf();
        let reopened = Repository::open(&git_dir).unwrap();
        let model = GitkModel::load(reopened, &GitkOpts::default()).unwrap();
        assert_eq!(model.commits.len(), 1);
        let detail = model.commit_detail(0).unwrap();
        assert_eq!(detail.files.len(), 1);
        assert_eq!(detail.files[0].status, 'A');
        assert_eq!(detail.files[0].path, "shallow.txt");
        assert!(
            detail
                .diff_lines
                .iter()
                .any(|l| l.contains("+graft needle"))
        );
        assert!(model.commit_detail(99).is_err());

        let reopened2 = Repository::open(&git_dir).unwrap();
        let pick = GitkModel::load(
            reopened2,
            &GitkOpts {
                pickaxe: Some("graft needle".to_string()),
                ..Default::default()
            },
        )
        .unwrap();
        assert_eq!(pick.commits.len(), 1);
        assert_eq!(pick.commits[0].oid, c1);
    }
}
