//! The commits below the tips: which tip contains which, their order and their names.

use super::tips::Tip;
use crate::cmd::shared::read_commit_lite_only;
use crate::error::CliResult;
use arks_oid::Oid;
use arks_repo::Repository;
use std::cmp::Reverse;
use std::collections::{BinaryHeap, HashMap, HashSet};

struct Node {
    parents: Vec<Oid>,
    date: i64,
    /// One bit for every tip that contains the commit.
    holders: u32,
    /// Whether the walk still has to look at the parents.
    waiting: bool,
}

/// The commits from the tips down to where all histories have become one.
pub(super) struct History {
    nodes: HashMap<Oid, Node>,
    /// The commits, the newest first; of equal ones the one that was met last.
    reached: Vec<Oid>,
    everyone: u32,
    /// How many commits wait that not all tips contain.
    apart: usize,
}

/// Commits in the order of their dates, the newest first and equal ones as they came.
#[derive(Default)]
struct ByDate {
    heap: BinaryHeap<(i64, Reverse<usize>)>,
    ids: Vec<Oid>,
}

impl ByDate {
    fn push(&mut self, date: i64, id: Oid) {
        self.heap.push((date, Reverse(self.ids.len())));
        self.ids.push(id);
    }

    fn pop(&mut self) -> Option<Oid> {
        self.heap.pop().map(|(_, Reverse(n))| self.ids[n])
    }
}

impl History {
    /// Read the history of `tips` until all of them contain every commit that is left, and
    /// `more` commits beyond that.
    pub fn walk(repo: &Repository, tips: &[Tip], more: usize) -> CliResult<Self> {
        let mut history = Self {
            nodes: HashMap::new(),
            reached: Vec::new(),
            everyone: u32::MAX >> (32 - tips.len()),
            apart: 0,
        };
        let mut queue = ByDate::default();
        for (col, tip) in tips.iter().enumerate() {
            history.meet(repo, tip.commit, 1 << col, &mut queue)?;
        }
        let mut left = more;
        loop {
            if history.apart == 0 {
                if left == 0 {
                    break;
                }
                left -= 1;
            }
            let Some(id) = queue.pop() else { break };
            let Some(node) = history.nodes.get_mut(&id) else {
                continue;
            };
            node.waiting = false;
            history.apart -= usize::from(node.holders != history.everyone);
            let (parents, holders) = (node.parents.clone(), node.holders);
            for parent in parents {
                history.meet(repo, parent, holders, &mut queue)?;
            }
        }
        history.reached.reverse();
        let nodes = &history.nodes;
        history.reached.sort_by_key(|id| Reverse(nodes[id].date));
        Ok(history)
    }

    /// Note that `holders` contain `id` too, and everything known below it.
    fn meet(
        &mut self,
        repo: &Repository,
        id: Oid,
        holders: u32,
        queue: &mut ByDate,
    ) -> CliResult<()> {
        if !self.nodes.contains_key(&id) {
            let commit = read_commit_lite_only(repo, &id)?;
            queue.push(commit.committer_ts, id);
            self.reached.push(id);
            self.apart += usize::from(holders != self.everyone);
            let node = Node {
                parents: commit.parents,
                date: commit.committer_ts,
                holders,
                waiting: true,
            };
            self.nodes.insert(id, node);
            return Ok(());
        }
        let mut open = vec![id];
        while let Some(id) = open.pop() {
            if let Some(node) = self.nodes.get_mut(&id)
                && node.holders | holders != node.holders
            {
                node.holders |= holders;
                if node.waiting && node.holders == self.everyone {
                    self.apart -= 1;
                }
                open.extend(&node.parents);
            }
        }
        Ok(())
    }

    pub fn holds(&self, col: usize, id: &Oid) -> bool {
        self.nodes
            .get(id)
            .is_some_and(|n| n.holders >> col & 1 == 1)
    }

    pub fn holders(&self, id: &Oid) -> u32 {
        self.nodes[id].holders.count_ones()
    }

    pub fn is_common(&self, id: &Oid) -> bool {
        self.nodes[id].holders == self.everyone
    }

    pub fn is_merge(&self, id: &Oid) -> bool {
        self.nodes[id].parents.len() > 1
    }

    /// The commits that all tips contain and that are not below another such commit.
    pub fn best_common(&self) -> Vec<Oid> {
        let common = |id: &&Oid| self.is_common(id);
        let mut below: HashSet<Oid> = HashSet::new();
        for id in self.reached.iter().filter(common) {
            let mut open = self.nodes[id].parents.clone();
            while let Some(id) = open.pop() {
                if below.insert(id)
                    && let Some(node) = self.nodes.get(&id)
                {
                    open.extend(&node.parents);
                }
            }
        }
        self.reached
            .iter()
            .filter(common)
            .filter(|id| !below.contains(id))
            .copied()
            .collect()
    }

    /// Children before their parents: the newest of the commits that are free comes first,
    /// or, without `by_date`, the one that became free last.
    pub fn ordered(&self, by_date: bool) -> Vec<Oid> {
        let mut children: HashMap<Oid, usize> = self.reached.iter().map(|id| (*id, 0)).collect();
        for id in &self.reached {
            for parent in &self.nodes[id].parents {
                if let Some(n) = children.get_mut(parent) {
                    *n += 1;
                }
            }
        }
        let free: Vec<Oid> = self
            .reached
            .iter()
            .filter(|id| children[*id] == 0)
            .copied()
            .collect();
        let mut stack: Vec<Oid> = free.iter().rev().copied().collect();
        let mut dates = ByDate::default();
        for id in free {
            dates.push(self.nodes[&id].date, id);
        }
        let mut out = Vec::with_capacity(self.reached.len());
        while let Some(id) = if by_date { dates.pop() } else { stack.pop() } {
            out.push(id);
            for parent in &self.nodes[&id].parents {
                let Some(n) = children.get_mut(parent) else {
                    continue;
                };
                *n -= 1;
                if *n == 0 {
                    stack.push(*parent);
                    dates.push(self.nodes[parent].date, *parent);
                }
            }
        }
        out
    }

    /// A name for every commit of `order` from the tips above it. First the names of the tips
    /// go down the lines of first parents, then the other parents of merges get one, which
    /// goes down their own line at once.
    pub fn names(&self, tips: &[Tip], order: &[Oid]) -> HashMap<Oid, Name> {
        let mut names: HashMap<Oid, Name> = HashMap::new();
        for tip in tips {
            names.entry(tip.commit).or_insert_with(|| Name {
                from: tip.name.clone(),
                steps: 0,
            });
        }
        for id in order {
            self.hand_down(&mut names, *id);
        }
        loop {
            let named = names.len();
            for id in order {
                let Some(name) = names.get(id).map(Name::to_string) else {
                    continue;
                };
                for (n, parent) in self.nodes[id].parents.iter().enumerate().skip(1) {
                    if self.nodes.contains_key(parent) && !names.contains_key(parent) {
                        let from = format!("{name}^{}", n + 1);
                        names.insert(*parent, Name { from, steps: 0 });
                        self.hand_down(&mut names, *parent);
                    }
                }
            }
            if names.len() == named {
                return names;
            }
        }
    }

    /// Name the first parents of `id` after it as far as they are known and have no name.
    fn hand_down(&self, names: &mut HashMap<Oid, Name>, id: Oid) {
        let Some(mut name) = names.get(&id).cloned() else {
            return;
        };
        let mut at = id;
        while let Some(first) = self.nodes[&at].parents.first()
            && self.nodes.contains_key(first)
            && !names.contains_key(first)
        {
            name.steps += 1;
            names.insert(*first, name.clone());
            at = *first;
        }
    }
}

/// `<from>`, `<from>^` or `<from>~<steps>`.
#[derive(Clone)]
pub(super) struct Name {
    from: String,
    steps: usize,
}

impl std::fmt::Display for Name {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self.steps {
            0 => write!(f, "{}", self.from),
            1 => write!(f, "{}^", self.from),
            n => write!(f, "{}~{n}", self.from),
        }
    }
}
