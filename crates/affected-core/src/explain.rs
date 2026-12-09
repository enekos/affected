//! Every import chain from an entry to the changed files it reaches, not only the shortest.
//!
//! Simple paths in an import graph grow combinatorially, so each changed file gets at most
//! `limit` chains per revision, shortest first, and the search itself has a work bound. Either
//! cap sets [`Explanation::truncated`].

use std::cmp::Reverse;
use std::collections::{BTreeMap, BinaryHeap, VecDeque};
use std::path::{Path, PathBuf};

use rustc_hash::{FxHashMap, FxHashSet};

use crate::graph::{EdgeKind, Graph};
use crate::{Report, relative};

/// Chains per changed file and revision unless the caller asks for another number.
pub const DEFAULT_EXPLAIN_LIMIT: usize = 20;

/// Partial chains one search may create before it gives up and reports truncation.
const SEARCH_STEPS: usize = 100_000;

/// Which entries keep their whole graph for [`Report::explain`] and the graph exports.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
#[non_exhaustive]
pub enum KeepGraphs {
    /// Only the breadth-first tree behind each shortest chain, the cheapest.
    #[default]
    None,
    All,
    /// The entries with these names.
    Entries(Vec<String>),
}

impl KeepGraphs {
    pub(crate) fn keeps(&self, name: &str) -> bool {
        match self {
            Self::None => false,
            Self::All => true,
            Self::Entries(names) => names.iter().any(|kept| kept == name),
        }
    }
}

/// The revision a chain was found in.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
#[non_exhaustive]
pub enum Side {
    /// The working tree, or the head commit.
    Head,
    /// The fork point. A chain only here goes through an import the change removed.
    Base,
}

impl Side {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Head => "head",
            Self::Base => "base",
        }
    }
}

/// One import chain, entry root first, changed file last. Paths are relative to `cwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Chain {
    pub side: Side,
    pub files: Vec<String>,
}

/// Every chain from one entry to the changed files it reaches through imports.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct Explanation {
    pub entry: String,
    /// Shortest first. A base chain that head also has is listed once, as head.
    pub chains: Vec<Chain>,
    /// Whether some changed file has more chains than were listed.
    pub truncated: bool,
}

impl Explanation {
    /// `{ entry, chains: [{ side, files }], truncated }`, the documented JSON schema.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        let chains: Vec<_> = self
            .chains
            .iter()
            .map(|chain| serde_json::json!({ "side": chain.side.as_str(), "files": chain.files }))
            .collect();
        serde_json::json!({ "entry": self.entry, "chains": chains, "truncated": self.truncated })
    }

    /// One line per chain, base-only chains marked as removed imports.
    #[must_use]
    pub fn text(&self) -> String {
        let count = self.chains.len();
        let mut out = format!("{}  {count} chain{}", self.entry, if count == 1 { "" } else { "s" });
        for chain in &self.chains {
            out.push_str(&format!("\n  {}  {}", chain.side.as_str(), chain.files.join(" → ")));
            if chain.side == Side::Base {
                out.push_str("  (removed import)");
            }
        }
        if self.truncated {
            out.push_str("\n  … more chains exist; raise --explain-limit");
        }
        out
    }
}

/// Which revisions hold a node or an edge.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) struct Sides {
    pub(crate) head: bool,
    pub(crate) base: bool,
}

impl Sides {
    fn of(side: Side) -> Self {
        Self { head: side == Side::Head, base: side == Side::Base }
    }

    fn add(&mut self, side: Side) {
        match side {
            Side::Head => self.head = true,
            Side::Base => self.base = true,
        }
    }

    pub(crate) const fn has(self, side: Side) -> bool {
        match side {
            Side::Head => self.head,
            Side::Base => self.base,
        }
    }

    pub(crate) const fn as_str(self) -> &'static str {
        match (self.head, self.base) {
            (true, true) => "both",
            (false, true) => "base",
            _ => "head",
        }
    }
}

/// One entry's whole graph over both revisions, with paths relative to `cwd`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct EntryGraph {
    /// Sorted, so node ids order like their paths.
    pub(crate) nodes: Vec<String>,
    pub(crate) roots: BTreeMap<usize, Sides>,
    /// Sorted by `(from, to, kind)`.
    pub(crate) edges: Vec<(usize, usize, EdgeKind, Sides)>,
    /// Changed files in the graph, sorted.
    pub(crate) changed: Vec<usize>,
}

impl EntryGraph {
    pub(crate) fn new(cwd: &Path, changed: &[PathBuf], head: &Graph, base: Option<&Graph>) -> Self {
        let sides = [Some((Side::Head, head)), base.map(|graph| (Side::Base, graph))];
        let local: Vec<(Side, &Graph, Vec<String>)> = sides
            .into_iter()
            .flatten()
            .map(|(side, graph)| (side, graph, graph.files.iter().map(|path| relative(cwd, path)).collect()))
            .collect();
        let mut nodes: Vec<String> = local.iter().flat_map(|(.., paths)| paths.iter().cloned()).collect();
        nodes.sort();
        nodes.dedup();
        let index: FxHashMap<&str, usize> = nodes.iter().enumerate().map(|(id, path)| (path.as_str(), id)).collect();
        let mut roots: BTreeMap<usize, Sides> = BTreeMap::new();
        let mut edges: BTreeMap<(usize, usize, EdgeKind), Sides> = BTreeMap::new();
        for (side, graph, paths) in &local {
            let global = |id: usize| paths.get(id).and_then(|path| index.get(path.as_str()).copied());
            for root in graph.roots().filter_map(global) {
                roots.entry(root).and_modify(|sides| sides.add(*side)).or_insert(Sides::of(*side));
            }
            for &(from, to, kind) in graph.edges.iter().flatten() {
                if let (Some(from), Some(to)) = (global(from), global(to)) {
                    edges.entry((from, to, kind)).and_modify(|sides| sides.add(*side)).or_insert(Sides::of(*side));
                }
            }
        }
        let mut changed: Vec<usize> =
            changed.iter().filter_map(|path| index.get(relative(cwd, path).as_str()).copied()).collect();
        changed.sort_unstable();
        changed.dedup();
        let edges = edges.into_iter().map(|((from, to, kind), sides)| (from, to, kind, sides)).collect();
        Self { nodes, roots, edges, changed }
    }

    /// Whether the fork point's graph was built too.
    pub(crate) fn has_base(&self) -> bool {
        self.roots.values().any(|sides| sides.base) || self.edges.iter().any(|edge| edge.3.base)
    }

    /// The graph of one revision, ready for chain searches.
    fn side(&self, side: Side) -> Walk {
        let mut importers: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        let mut imports: Vec<Vec<usize>> = vec![Vec::new(); self.nodes.len()];
        for &(from, to, _, sides) in &self.edges {
            if sides.has(side) && from != to {
                if let Some(list) = importers.get_mut(to) {
                    list.push(from);
                }
                if let Some(list) = imports.get_mut(from) {
                    list.push(to);
                }
            }
        }
        // Edges arrive sorted, so the kinds of one pair are adjacent.
        for list in importers.iter_mut().chain(imports.iter_mut()) {
            list.dedup();
        }
        let mut root = vec![false; self.nodes.len()];
        let mut depth = vec![usize::MAX; self.nodes.len()];
        let mut queue: VecDeque<usize> = VecDeque::new();
        for (&id, _) in self.roots.iter().filter(|(_, sides)| sides.has(side)) {
            if let (Some(slot), Some(flag)) = (depth.get_mut(id), root.get_mut(id)) {
                *slot = 0;
                *flag = true;
                queue.push_back(id);
            }
        }
        while let Some(node) = queue.pop_front() {
            let next = depth.get(node).copied().unwrap_or(usize::MAX).saturating_add(1);
            for &to in imports.get(node).into_iter().flatten() {
                if let Some(slot) = depth.get_mut(to)
                    && *slot == usize::MAX
                {
                    *slot = next;
                    queue.push_back(to);
                }
            }
        }
        Walk { importers, root, depth }
    }

    fn explain(&self, entry: &str, hits: &[String], limit: usize) -> Explanation {
        let head_walk = self.side(Side::Head);
        let base_walk = self.has_base().then(|| self.side(Side::Base));
        let head_edges: FxHashSet<(usize, usize)> =
            self.edges.iter().filter(|edge| edge.3.head).map(|&(from, to, ..)| (from, to)).collect();
        // A base chain whose every step is also on head was listed as head already.
        let on_head = |chain: &[usize]| {
            chain.first().is_some_and(|root| self.roots.get(root).is_some_and(|sides| sides.head))
                && chain.windows(2).all(|pair| matches!(pair, [from, to] if head_edges.contains(&(*from, *to))))
        };
        let mut chains: Vec<(Side, Vec<usize>)> = Vec::new();
        let mut truncated = false;
        for &target in &self.changed {
            if self.nodes.get(target).is_none_or(|path| !hits.contains(path)) {
                continue;
            }
            let (head, more) = head_walk.chains(target, limit, &|_| false);
            truncated |= more;
            if let Some(base_walk) = &base_walk {
                let (base, more) = base_walk.chains(target, limit, &on_head);
                truncated |= more;
                chains.extend(base.into_iter().map(|chain| (Side::Base, chain)));
            }
            chains.extend(head.into_iter().map(|chain| (Side::Head, chain)));
        }
        let path = |id: &usize| self.nodes.get(*id).cloned().unwrap_or_default();
        let mut chains: Vec<Chain> =
            chains.into_iter().map(|(side, chain)| Chain { side, files: chain.iter().map(path).collect() }).collect();
        chains.sort_by(|a, b| {
            (a.files.len(), a.files.last(), a.side, &a.files).cmp(&(b.files.len(), b.files.last(), b.side, &b.files))
        });
        Explanation { entry: entry.to_owned(), chains, truncated }
    }
}

/// One revision's importers of each node, its roots, and each node's distance from the nearest root.
struct Walk {
    importers: Vec<Vec<usize>>,
    root: Vec<bool>,
    /// Edges from the nearest root: an exact lower bound for what is left of a chain, so the
    /// best-first search yields chains in order of length.
    depth: Vec<usize>,
}

impl Walk {
    /// Up to `limit` chains from a root to `target`, shortest first, leaving out those `skip`
    /// rejects, and whether more exist or the search stopped early.
    fn chains(&self, target: usize, limit: usize, skip: &dyn Fn(&[usize]) -> bool) -> (Vec<Vec<usize>>, bool) {
        let depth = |id: usize| self.depth.get(id).copied().unwrap_or(usize::MAX);
        if depth(target) == usize::MAX {
            return (Vec::new(), false);
        }
        // Partial chains grow back from the target: (node, previous step, edges so far).
        let mut steps: Vec<(usize, Option<usize>, usize)> = vec![(target, None, 0)];
        let mut open = BinaryHeap::from([Reverse((depth(target), 0_usize))]);
        let mut found = Vec::new();
        while let Some(Reverse((_, step))) = open.pop() {
            let Some(&(node, _, length)) = steps.get(step) else { continue };
            if self.root.get(node).copied().unwrap_or(false) {
                let chain: Vec<usize> = trail(&steps, step).collect();
                if skip(&chain) {
                    continue;
                }
                if found.len() == limit {
                    return (found, true);
                }
                found.push(chain);
                continue;
            }
            for &from in self.importers.get(node).into_iter().flatten() {
                if depth(from) == usize::MAX || trail(&steps, step).any(|id| id == from) {
                    continue;
                }
                if steps.len() == SEARCH_STEPS {
                    return (found, true);
                }
                open.push(Reverse((length + 1 + depth(from), steps.len())));
                steps.push((from, Some(step), length + 1));
            }
        }
        (found, false)
    }
}

/// The nodes of a partial chain, from `step` back to the target.
fn trail(steps: &[(usize, Option<usize>, usize)], step: usize) -> impl Iterator<Item = usize> + '_ {
    std::iter::successors(steps.get(step), |&&(_, previous, _)| previous.and_then(|at| steps.get(at)))
        .map(|step| step.0)
}

impl Report {
    /// Every chain from entry `name` to the changed files it reaches through imports, links and
    /// traces, up to `limit` per changed file and revision. `None` when there is no such entry or
    /// its graph was not kept (see [`KeepGraphs`]).
    ///
    /// Configured inputs, globals and lockfiles hit without a chain; the entry's `reason` says so.
    #[must_use]
    pub fn explain(&self, name: &str, limit: usize) -> Option<Explanation> {
        let entry = self.entries.iter().find(|entry| entry.name == name)?;
        Some(entry.graph.as_ref()?.explain(name, &entry.hits, limit))
    }
}
