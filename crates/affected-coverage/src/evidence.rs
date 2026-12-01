//! What reports said about one source file, before it is read against the file itself.

use std::path::PathBuf;
use std::time::SystemTime;

use rustc_hash::FxHashMap;

/// Counts read from V8 at the probes of [`crate::syntax::Syntax`].
#[derive(Debug, Default)]
pub(crate) struct Slots {
    pub hits: Vec<u64>,
    /// False where no process could answer: nothing was generated for the probe.
    pub seen: Vec<bool>,
}

impl Slots {
    pub(crate) fn new(slots: usize) -> Self {
        Self { hits: vec![0; slots], seen: vec![false; slots] }
    }

    pub(crate) fn add(&mut self, slot: u32, hits: u64) {
        if let (Some(total), Some(seen)) = (self.hits.get_mut(slot as usize), self.seen.get_mut(slot as usize)) {
            *total = total.saturating_add(hits);
            *seen = true;
        }
    }

    pub(crate) fn get(&self, slot: u32) -> Option<u64> {
        self.seen.get(slot as usize).copied().unwrap_or(false).then(|| self.hits.get(slot as usize).copied()).flatten()
    }

    fn merge(&mut self, other: &Self) {
        if self.hits.len() < other.hits.len() {
            self.hits.resize(other.hits.len(), 0);
            self.seen.resize(other.seen.len(), false);
        }
        for (slot, (hits, seen)) in other.hits.iter().zip(&other.seen).enumerate() {
            if *seen {
                self.add(crate::text::to_u32(slot), *hits);
            }
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Branch {
    pub kind: Option<Box<str>>,
    pub arms: Vec<u64>,
}

/// A span in 1-based lines and 0-based UTF-16 columns: start, then end.
pub(crate) type Span = (u32, u32, u32, u32);

/// Counts an lcov or Istanbul report gives by line and position.
#[derive(Debug, Default)]
pub(crate) struct Positional {
    pub lines: FxHashMap<u32, u64>,
    /// Statements and functions with their extent, when the report carries it.
    pub spans: FxHashMap<Span, u64>,
    pub functions: FxHashMap<(u32, Box<str>), u64>,
    pub branches: FxHashMap<(u32, Box<str>), Branch>,
}

impl Positional {
    fn merge(&mut self, other: Self) {
        for (line, hits) in other.lines {
            let total = self.lines.entry(line).or_default();
            *total = total.saturating_add(hits);
        }
        for (span, hits) in other.spans {
            let total = self.spans.entry(span).or_default();
            *total = total.saturating_add(hits);
        }
        for (function, hits) in other.functions {
            let total = self.functions.entry(function).or_default();
            *total = total.saturating_add(hits);
        }
        for (key, branch) in other.branches {
            let total = self.branches.entry(key).or_default();
            total.kind = total.kind.take().or(branch.kind);
            if total.arms.len() < branch.arms.len() {
                total.arms.resize(branch.arms.len(), 0);
            }
            for (total, hits) in total.arms.iter_mut().zip(&branch.arms) {
                *total = total.saturating_add(*hits);
            }
        }
    }
}

#[derive(Debug, Default)]
pub(crate) struct Evidence {
    pub slots: Option<Slots>,
    pub positional: Option<Positional>,
    /// Why the counts cannot be placed on the file as it is now.
    pub stale: Option<&'static str>,
    /// When the oldest report that counted the file was written.
    pub recorded: Option<SystemTime>,
}

impl Evidence {
    pub(crate) fn merge(&mut self, other: Self) {
        match (&mut self.slots, other.slots) {
            (Some(slots), Some(other)) => slots.merge(&other),
            (slots @ None, other) => *slots = other,
            (Some(_), None) => {}
        }
        match (&mut self.positional, other.positional) {
            (Some(positional), Some(other)) => positional.merge(other),
            (positional @ None, other) => *positional = other,
            (Some(_), None) => {}
        }
        self.stale = self.stale.or(other.stale);
        self.recorded = match (self.recorded, other.recorded) {
            (Some(left), Some(right)) => Some(left.min(right)),
            (left, right) => left.or(right),
        };
    }
}

/// Evidence by source file: an absolute path when the file was found, else the name the report used.
pub(crate) type EvidenceMap = FxHashMap<PathBuf, Evidence>;

pub(crate) fn merge(mut into: EvidenceMap, from: EvidenceMap) -> EvidenceMap {
    if into.len() < from.len() {
        return merge(from, into);
    }
    for (path, evidence) in from {
        into.entry(path).or_default().merge(evidence);
    }
    into
}
