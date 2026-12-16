//! Read-only AX deltas. Only an exact base can accept an edit script. Node
//! indices describe the resulting projection and are never lookup keys.
#[cfg(test)]
mod live;
mod refresh;
#[cfg(test)]
mod tests;

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::Duration;

use sky_cua_platform::model::ElementNode;

use super::element::AxElement;
use super::identity::Stamp;
use super::tree::WalkOutput;
pub(super) use refresh::{Tracker, current};

static SERIAL: AtomicU64 = AtomicU64::new(1);

#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Revision(u64);
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub struct Identity(u64);

impl Revision {
    #[must_use]
    pub fn raw(self) -> u64 {
        self.0
    }

    pub(in crate::ax) fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

impl Identity {
    #[must_use]
    pub fn raw(self) -> u64 {
        self.0
    }

    pub(in crate::ax) fn from_raw(raw: u64) -> Self {
        Self(raw)
    }
}

#[derive(Clone, Debug, PartialEq)]
pub struct Node {
    pub id: Identity,
    pub parent: Option<Identity>,
    /// Desktop bounds. No backend reference or snapshot authority.
    pub data: ElementNode,
}

#[derive(Clone, Debug, PartialEq)]
pub enum Change {
    Reset(Vec<Node>),
    Insert(Node),
    Update(Node),
    /// Carries the complete new row, including any simultaneous update.
    Reparent(Node),
    Remove(Identity),
}

/// Observer hints refer to the base revision. Silence never proves freshness.
#[derive(Debug, PartialEq)]
pub enum Dirty {
    Unknown,
    Window,
    Targets(Vec<Identity>),
    Lost,
}

#[derive(Debug)]
pub struct Delta {
    /// None means replace the projection. A partial reset is never a base.
    pub base: Option<Revision>,
    pub next: Revision,
    pub changes: Vec<Change>,
    pub partial: bool,
    pub dirty: Dirty,
    /// None for a full walk. Otherwise only these nodes were re-read.
    pub refreshed: Option<Vec<Identity>>,
    pub unsupported: Vec<&'static str>,
    pub dirty_to_readable: Option<Duration>,
    /// Walker calls only. Excludes ownership and subscription setup.
    pub round_trips: usize,
    pub retained: usize,
}

#[derive(Default)]
pub struct Projection {
    revision: Option<Revision>,
    partial: bool,
    nodes: Vec<Node>,
}

impl Projection {
    pub fn revision(&self) -> Option<Revision> {
        self.revision.filter(|_| !self.partial)
    }

    pub fn is_partial(&self) -> bool {
        self.partial
    }

    pub fn nodes(&self) -> &[Node] {
        &self.nodes
    }

    pub fn lookup(&self, revision: Revision, id: Identity) -> Option<&Node> {
        if self.revision() != Some(revision) {
            return None;
        }
        self.nodes.iter().find(|node| node.id == id)
    }

    /// Reject duplicate, stale and out-of-order edits without changing state.
    #[must_use]
    pub fn apply(&mut self, delta: &Delta) -> bool {
        if self.revision.is_some_and(|r| r.0 >= delta.next.0) {
            return false;
        }
        if let [Change::Reset(nodes)] = &delta.changes[..] {
            self.nodes.clone_from(nodes);
        } else {
            if delta.base.is_none()
                || delta.base != self.revision()
                || delta.partial
                || delta.changes.iter().any(|c| matches!(c, Change::Reset(_)))
            {
                return false;
            }
            let mut rows: HashMap<_, _> = self.nodes.drain(..).map(|row| (row.id, row)).collect();
            for change in &delta.changes {
                match change {
                    Change::Remove(id) => {
                        rows.remove(id);
                    }
                    Change::Insert(node) | Change::Reparent(node) | Change::Update(node) => {
                        rows.insert(node.id, node.clone());
                    }
                    Change::Reset(_) => unreachable!("a reset is always the only operation"),
                }
            }
            self.nodes.extend(rows.into_values());
            self.nodes
                .sort_unstable_by_key(|row| row.data.element_index);
        }
        self.partial = delta.partial;
        self.revision = Some(delta.next);
        true
    }
}

pub(in crate::ax) struct Baseline {
    pub(in crate::ax) view: Projection,
    pub(in crate::ax) handles: Vec<AxElement>,
    pub(in crate::ax) stamps: Vec<Stamp>,
    pub(in crate::ax) identity_gap: bool,
}

/// Read-only walk metadata paired with a `#166` `Delta` for compact context
/// projection without changing `Delta`'s public struct layout.
#[derive(Debug, Clone)]
pub(crate) struct WalkMeta {
    pub session_id: String,
    pub window_title: Option<String>,
    pub window_bounds: sky_cua_platform::model::RectF,
    pub truncated: bool,
    pub timed_out: bool,
    pub incomplete: bool,
    pub web_gap: Option<super::WebGap>,
    pub repeated_root: bool,
    pub observer_lost: bool,
}

impl Baseline {
    pub(in crate::ax) fn index(&self, id: Identity) -> Option<usize> {
        self.view.nodes.iter().position(|row| row.id == id)
    }

    fn from_walk(mut walk: WalkOutput, previous: Option<&Self>) -> (Self, Delta) {
        let mut distinct = HashSet::new();
        let repeated: HashSet<_> = walk
            .handles
            .iter()
            .filter(|h| !distinct.insert(*h))
            .collect();
        let partial = walk.tree.truncated
            || walk.stats.incomplete
            || walk.tree.timed_out
            || walk.tree.web_gap.is_some()
            || walk
                .handles
                .first()
                .is_some_and(|root| repeated.contains(root));
        let previous = previous.filter(|_| !partial);
        let old: HashMap<_, _> = previous
            .into_iter()
            .flat_map(|b| {
                b.handles
                    .iter()
                    .enumerate()
                    .map(|(i, h)| (h, (&b.view.nodes[i], &b.stamps[i])))
            })
            .collect();
        let mut nodes: Vec<Node> = Vec::new();
        for (i, mut data) in walk.tree.elements.drain(..).enumerate() {
            data.backend_ref = None;
            // Some tables expose a cell on multiple paths. Neither path can
            // prove continuity, but the rest of the window can still update.
            if repeated.contains(&walk.handles[i])
                || data
                    .parent_index
                    .is_some_and(|p| !walk.stamps[p].reusable())
            {
                walk.stamps[i].virtualized_parent = true;
            }
            let stamp = &walk.stamps[i];
            let id = old
                .get(&walk.handles[i])
                .filter(|(_, s)| stamp.reusable() && *s == stamp)
                .map_or_else(
                    || Identity(SERIAL.fetch_add(1, Ordering::Relaxed)),
                    |(n, _)| n.id,
                );
            nodes.push(Node {
                id,
                parent: data.parent_index.map(|p| nodes[p].id),
                data,
            });
        }
        let next = Revision(SERIAL.fetch_add(1, Ordering::Relaxed));
        let changes = match previous {
            None => vec![Change::Reset(nodes.clone())],
            Some(base) => diff(&base.view.nodes, &nodes),
        };
        let delta = Delta {
            base: previous.and_then(|b| b.view.revision),
            next,
            changes,
            partial,
            dirty: Dirty::Unknown,
            refreshed: None,
            unsupported: Vec::new(),
            dirty_to_readable: None,
            round_trips: walk.stats.round_trips,
            retained: if partial { 0 } else { nodes.len() },
        };
        (
            Self {
                view: Projection {
                    revision: Some(next),
                    partial,
                    nodes,
                },
                handles: walk.handles,
                stamps: walk.stamps,
                identity_gap: walk.stats.identity_gap,
            },
            delta,
        )
    }
}

fn diff(before: &[Node], after: &[Node]) -> Vec<Change> {
    let mut previous: HashMap<_, _> = before.iter().map(|n| (n.id, n)).collect();
    let mut changes = Vec::new();
    for row in after {
        match previous.remove(&row.id) {
            None => changes.push(Change::Insert(row.clone())),
            Some(old) if old.parent != row.parent => changes.push(Change::Reparent(row.clone())),
            Some(old) if old != row => changes.push(Change::Update(row.clone())),
            _ => {}
        }
    }
    changes.extend(
        before
            .iter()
            .filter(|n| previous.contains_key(&n.id))
            .map(|n| Change::Remove(n.id)),
    );
    changes
}
