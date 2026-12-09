//! The kept entry graphs as JSON or Graphviz, merged across entries.

use std::collections::{BTreeMap, BTreeSet};

use crate::Report;
use crate::explain::Sides;
use crate::graph::EdgeKind;
use crate::manifest;

const CHANGED_FILL: &str = "#f8d7da";
const CHANGED_LINE: &str = "#b02a37";

impl EdgeKind {
    const fn as_str(self) -> &'static str {
        match self {
            Self::Import => "import",
            Self::Link => "link",
            Self::Trace => "trace",
        }
    }
}

/// Every kept entry graph merged by path.
#[derive(Default)]
struct Merged<'a> {
    /// Path to (entry root, changed).
    nodes: BTreeMap<&'a str, (bool, bool)>,
    edges: BTreeMap<(&'a str, &'a str, EdgeKind), Sides>,
    entries: Vec<(&'a str, Vec<&'a str>)>,
}

impl<'a> Merged<'a> {
    fn of(report: &'a Report) -> Self {
        let mut merged = Self::default();
        for entry in &report.entries {
            let Some(graph) = &entry.graph else { continue };
            let path = |id: usize| graph.nodes.get(id).map_or("", String::as_str);
            let roots: BTreeSet<&str> = graph.roots.keys().map(|&id| path(id)).collect();
            let changed: BTreeSet<&str> = graph.changed.iter().map(|&id| path(id)).collect();
            for node in &graph.nodes {
                let flags = merged.nodes.entry(node).or_default();
                flags.0 |= roots.contains(node.as_str());
                flags.1 |= changed.contains(node.as_str());
            }
            for &(from, to, kind, sides) in &graph.edges {
                let slot = merged.edges.entry((path(from), path(to), kind)).or_insert(sides);
                slot.head |= sides.head;
                slot.base |= sides.base;
            }
            merged.entries.push((&entry.name, roots.into_iter().collect()));
        }
        merged
    }
}

fn kind(path: &str, root: bool) -> &'static str {
    if root {
        "entry"
    } else if manifest::is_dependency_node(path.as_ref()) {
        "dependency"
    } else {
        "file"
    }
}

/// A Graphviz double-quoted string.
fn quote(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for ch in text.chars() {
        match ch {
            '"' | '\\' => {
                out.push('\\');
                out.push(ch);
            }
            '\n' | '\r' => out.push(' '),
            ch => out.push(ch),
        }
    }
    out.push('"');
    out
}

/// Every kept entry graph merged by path, as [`Report::graph`] returns it.
#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GraphExport {
    pub entries: Vec<GraphEntry>,
    /// Sorted by path.
    pub nodes: Vec<GraphNode>,
    /// Sorted by `(from, to, kind)`.
    pub edges: Vec<GraphEdge>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GraphEntry {
    pub name: String,
    pub roots: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GraphNode {
    pub path: String,
    /// `entry` (a root), `file`, or `dependency` (a package a `package.json` declares).
    pub kind: &'static str,
    pub changed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
#[non_exhaustive]
pub struct GraphEdge {
    pub from: String,
    pub to: String,
    /// `import`, `link` or `trace`.
    pub kind: &'static str,
    /// `head`, `base` (an import the change removed) or `both`.
    pub side: &'static str,
}

impl GraphExport {
    /// `{ entries: [{ name, roots }], nodes: [{ path, kind, changed }], edges: [{ from, to, kind, side }] }`.
    /// Keys keep this order when `serde_json`'s `preserve_order` feature is on.
    #[must_use]
    pub fn to_json(&self) -> serde_json::Value {
        let entries: Vec<_> =
            self.entries.iter().map(|e| serde_json::json!({ "name": e.name, "roots": e.roots })).collect();
        let nodes: Vec<_> = self
            .nodes
            .iter()
            .map(|n| serde_json::json!({ "path": n.path, "kind": n.kind, "changed": n.changed }))
            .collect();
        let edges: Vec<_> = self
            .edges
            .iter()
            .map(|e| serde_json::json!({ "from": e.from, "to": e.to, "kind": e.kind, "side": e.side }))
            .collect();
        serde_json::json!({ "entries": entries, "nodes": nodes, "edges": edges })
    }
}

impl Report {
    /// Every entry graph that was kept (see [`crate::KeepGraphs`]), merged by path.
    #[must_use]
    pub fn graph(&self) -> GraphExport {
        let merged = Merged::of(self);
        GraphExport {
            entries: merged
                .entries
                .iter()
                .map(|(name, roots)| GraphEntry {
                    name: (*name).to_owned(),
                    roots: roots.iter().map(|root| (*root).to_owned()).collect(),
                })
                .collect(),
            nodes: merged
                .nodes
                .iter()
                .map(|(path, (root, changed))| GraphNode {
                    path: (*path).to_owned(),
                    kind: kind(path, *root),
                    changed: *changed,
                })
                .collect(),
            edges: merged
                .edges
                .iter()
                .map(|((from, to, kind), sides)| GraphEdge {
                    from: (*from).to_owned(),
                    to: (*to).to_owned(),
                    kind: kind.as_str(),
                    side: sides.as_str(),
                })
                .collect(),
        }
    }

    /// The kept entry graphs as a Graphviz digraph: entries as octagons pointing at their roots,
    /// changed files filled red, base-only edges dashed and head-only edges bold.
    #[must_use]
    pub fn dot(&self) -> String {
        let merged = Merged::of(self);
        let ids: BTreeMap<&str, usize> = merged.nodes.keys().enumerate().map(|(id, path)| (*path, id)).collect();
        let mut out = String::from("digraph affected {\n  rankdir=LR;\n  node [shape=box, fontname=\"Helvetica\"];\n");
        for (id, (name, roots)) in merged.entries.iter().enumerate() {
            out.push_str(&format!("  e{id} [label={}, shape=octagon];\n", quote(name)));
            for root in roots {
                if let Some(node) = ids.get(root) {
                    out.push_str(&format!("  e{id} -> n{node} [style=dotted];\n"));
                }
            }
        }
        for (id, (path, (_, changed))) in merged.nodes.iter().enumerate() {
            let style = if *changed {
                format!(", style=filled, fillcolor=\"{CHANGED_FILL}\", color=\"{CHANGED_LINE}\"")
            } else {
                String::new()
            };
            out.push_str(&format!("  n{id} [label={}{style}];\n", quote(path)));
        }
        let compared = self.entries.iter().any(|entry| entry.graph.as_ref().is_some_and(|graph| graph.has_base()));
        for ((from, to, kind), sides) in &merged.edges {
            let (Some(from), Some(to)) = (ids.get(from), ids.get(to)) else { continue };
            let mut attributes = Vec::new();
            if *kind != EdgeKind::Import {
                attributes.push(format!("label={}", quote(kind.as_str())));
            }
            match (sides.head, sides.base) {
                (false, true) => attributes.push("style=dashed".to_owned()),
                (true, false) if compared => {
                    attributes.push("style=bold".to_owned());
                }
                _ => {}
            }
            let attributes =
                if attributes.is_empty() { String::new() } else { format!(" [{}]", attributes.join(", ")) };
            out.push_str(&format!("  n{from} -> n{to}{attributes};\n"));
        }
        out.push('}');
        out
    }
}
