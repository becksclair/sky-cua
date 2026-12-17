use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant};

use objc2_application_services::AXIsProcessTrusted;
use sky_cua_platform::diagnostics::BackendError;
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};
use tokio::sync::{Semaphore, SemaphorePermit};

use super::{Baseline, Delta, Dirty, Identity, Revision, WalkMeta};
use crate::lane::{DEADLINE_GRACE, JobGuard, LaneContext};
use crate::observer::{Observer, Pending};
use crate::ownership::{Scope, inspect};
use crate::target::stale;
use crate::tree::{self, Names, WalkOutput, WalkStats};
use crate::types::MacWindow;
use crate::{
    AxRuntime, AxTree, TreeBudget, TreeRequest, chromium, hosts_chromium_engine, refs, vocab,
    walk_root,
};
use crate::{permissions, windows};

// One window per lane. Changing windows resets lineage rather than keeping
// another tree alive. The permits are independent of one-shot read eviction.
pub(super) static SLOTS: Semaphore = Semaphore::const_new(refs::READS_TOTAL);
static TRACKER_SESSION: AtomicU64 = AtomicU64::new(1);
const RESYNC: Duration = Duration::from_secs(1);

pub(crate) struct Tracker {
    pub(crate) session_id: String,
    pub(crate) owner: ProcessGeneration,
    observer: Option<Observer>,
    pub(crate) previous: Option<(MacWindow, Scope, Baseline)>,
    last_full: Instant,
    pub(crate) last_used: Instant,
    // Release capacity after the source and retained handles.
    _slot: SemaphorePermit<'static>,
}

impl Tracker {
    pub(crate) fn expired(&self) -> bool {
        self.last_used.elapsed() >= Duration::from_secs(30)
            || process_generation(self.owner.pid) != Some(self.owner)
            // SAFETY: this preflight never prompts.
            || !unsafe { AXIsProcessTrusted() }
    }

    pub(crate) fn pump(&self) {
        if let Some(observer) = &self.observer {
            observer.pump();
        }
    }

    fn new(
        context: &LaneContext,
        owner: ProcessGeneration,
        deadline: Instant,
    ) -> Result<Self, BackendError> {
        let slot = SLOTS
            .try_acquire()
            .map_err(|_| stale("AX observer limit reached"))?;
        Ok(Self {
            _slot: slot,
            session_id: format!("ax-{}", TRACKER_SESSION.fetch_add(1, Ordering::Relaxed)),
            owner,
            observer: Observer::start(context.pid, &context.app, deadline),
            previous: None,
            last_full: Instant::now(),
            last_used: Instant::now(),
        })
    }
}

pub(crate) fn current(
    context: &LaneContext,
    guard: &JobGuard<'_>,
    id: u32,
) -> Result<(MacWindow, Scope), BackendError> {
    let rows: Vec<_> = windows::candidates()
        .into_iter()
        .filter(|w| w.pid == context.pid)
        .collect();
    let scope = inspect(context, guard, &rows)?
        .scopes
        .remove(&id)
        .ok_or_else(|| stale("no exact AX window and attachment match"))?;
    let window = rows
        .into_iter()
        .find(|w| w.window_id == id)
        .ok_or_else(|| stale("window disappeared"))?;
    Ok((window, scope))
}

impl AxRuntime {
    pub async fn changes(
        &self,
        pid: i32,
        id: u32,
        base: Option<Revision>,
        target: Option<Identity>,
        budget: TreeBudget,
    ) -> Result<Delta, BackendError> {
        self.changes_with_meta(pid, id, base, target, budget)
            .await
            .map(|(delta, _)| delta)
    }

    pub(crate) async fn changes_with_meta(
        &self,
        pid: i32,
        id: u32,
        base: Option<Revision>,
        target: Option<Identity>,
        budget: TreeBudget,
    ) -> Result<(Delta, WalkMeta), BackendError> {
        let inner = self.inner.clone();
        let deadline = Instant::now() + budget.deadline;
        self.inner
            .lanes
            .run(
                pid,
                budget.deadline + DEADLINE_GRACE,
                move |context, guard| {
                    // Take first: any error or cancellation discards the old lineage.
                    let prior = context.tracker.take().filter(|t| !t.expired());
                    let owner =
                        process_generation(pid as u32).ok_or_else(|| stale("process exited"))?;
                    if !permissions::status().accessibility {
                        return Err(permissions::missing_permission_error(
                            permissions::Permission::Accessibility,
                        ));
                    }
                    let (window, scope) = current(context, guard, id)?;
                    let mut tracker = match prior {
                        Some(t) if t.owner == owner => t,
                        _ => Tracker::new(context, owner, deadline)?,
                    };
                    let pending = tracker
                        .observer
                        .as_ref()
                        .map(Observer::take)
                        .unwrap_or_default();
                    let unsupported = Observer::unsupported(tracker.observer.as_ref());
                    let mut previous = tracker
                        .previous
                        .take()
                        .filter(|(old, s, tree)| {
                            !pending.lost
                                && old.window_id == id
                                && old.bounds == window.bounds
                                && *s == scope
                                && tree.view.revision == base
                        })
                        .map(|(_, _, tree)| tree);
                    let dirty = pending.scope(previous.as_ref());
                    let mut stats = WalkStats::default();
                    let targeted = previous.as_ref().and_then(|tree| {
                        if tree.handles.len() > budget.max_elements
                            || tree.stamps.iter().any(|s| !s.reusable())
                            || tracker.last_full.elapsed() >= RESYNC
                            || matches!(dirty, Dirty::Window | Dirty::Lost)
                            || hosts_chromium_engine(&window)
                            || scope.attachments().next().is_some()
                        {
                            return None;
                        }
                        tree.refresh(&dirty, target, deadline, &mut stats)
                    });
                    let (walk, refreshed) = if let Some((output, ids)) = targeted {
                        (output, Some(ids))
                    } else {
                        let request = TreeRequest {
                            window: window.clone(),
                            app_windows: Vec::new(),
                            attachments: Some(
                                scope.attachments().map(|a| a.element.clone()).collect(),
                            ),
                            budget,
                            deadline,
                            output: tree::Output::Structure,
                        };
                        let mut walk = walk_root(
                            context,
                            guard,
                            &request,
                            &inner,
                            &Names::new(),
                            &scope.root,
                        )?;
                        if hosts_chromium_engine(&window) {
                            walk.tree.web_gap = chromium::web_gap(&walk);
                        }
                        walk.stats.round_trips += stats.round_trips;
                        tracker.last_full = Instant::now();
                        (walk, None)
                    };
                    guard.ensure_wanted()?;
                    let (after, live) = current(context, guard, id)?;
                    if after.bounds != window.bounds || live != scope || tracker.expired() {
                        return Err(stale("AX scope changed during refresh"));
                    }
                    let walk_truncated = walk.tree.truncated;
                    let walk_timed_out = walk.tree.timed_out;
                    let walk_incomplete = walk.stats.incomplete;
                    let walk_web_gap = walk.tree.web_gap;
                    let repeated_root = walk
                        .handles
                        .first()
                        .is_some_and(|root| walk.handles[1..].contains(root));
                    // A destroyed token reappearing in the walk may identify
                    // a replacement. Even an identical stamp cannot certify it.
                    let base = previous
                        .as_mut()
                        .and_then(|b| b.surviving(&pending.destroyed));
                    let (tree, mut delta) = Baseline::from_walk(walk, base);
                    delta.dirty = dirty;
                    delta.unsupported = unsupported;
                    delta.refreshed = refreshed;
                    delta.dirty_to_readable = pending.since.map(|instant| instant.elapsed());
                    let meta = WalkMeta {
                        session_id: tracker.session_id.clone(),
                        window_title: window.title.clone(),
                        window_bounds: window.bounds.clone(),
                        truncated: walk_truncated,
                        timed_out: walk_timed_out,
                        incomplete: walk_incomplete,
                        web_gap: walk_web_gap,
                        repeated_root,
                        observer_lost: pending.lost,
                    };
                    if !delta.partial {
                        tracker.previous = Some((window, scope, tree));
                    }
                    tracker.last_used = Instant::now();
                    context.tracker.replace(Some(tracker));
                    Ok((delta, meta))
                },
            )
            .await
    }
}

impl Pending {
    pub(super) fn scope(&self, base: Option<&Baseline>) -> Dirty {
        if self.lost {
            return Dirty::Lost;
        }
        if self.rescan {
            return Dirty::Window;
        }
        if self.targets.is_empty() {
            return Dirty::Unknown;
        }
        let Some(base) = base else {
            return Dirty::Window;
        };
        let mut ids = Vec::new();
        for element in &self.targets {
            let Some(i) = base.handles.iter().position(|h| h == element) else {
                return Dirty::Window;
            };
            ids.push(base.view.nodes[i].id);
        }
        Dirty::Targets(ids)
    }
}

impl Baseline {
    pub(super) fn surviving(&mut self, destroyed: &[super::AxElement]) -> Option<&Self> {
        if destroyed.is_empty() {
            return Some(self);
        }
        // Break the old lineage even if an AX token is immediately recycled.
        // Destroying the root invalidates the whole observation.
        for (i, node) in self.view.nodes.iter().enumerate() {
            if destroyed.contains(&self.handles[i])
                || node
                    .data
                    .parent_index
                    .is_some_and(|p| !self.stamps[p].reusable())
            {
                if i == 0 {
                    return None;
                }
                self.stamps[i].virtualized_parent = true;
            }
        }
        Some(self)
    }

    /// Re-read dirty subtrees and their ancestor chains. Verify each child
    /// list in order, including empty wrappers. No partial splice can delete rows.
    fn refresh(
        &self,
        scope: &Dirty,
        target: Option<Identity>,
        deadline: Instant,
        stats: &mut WalkStats,
    ) -> Option<(WalkOutput, Vec<Identity>)> {
        let names = Names::new();
        self.refresh_with_reader(scope, target, stats, |handle, stats| {
            if Instant::now() >= deadline {
                return None;
            }
            tree::read_element(&names, handle, deadline, stats).ok()
        })
    }

    pub(super) fn refresh_with_reader<F>(
        &self,
        scope: &Dirty,
        target: Option<Identity>,
        stats: &mut WalkStats,
        mut read: F,
    ) -> Option<(WalkOutput, Vec<Identity>)>
    where
        F: FnMut(
            &super::AxElement,
            &mut WalkStats,
        ) -> Option<(vocab::RawAttrs, Vec<super::AxElement>, bool)>,
    {
        let mut dirty = vec![false; self.handles.len()];
        if let Some(id) = target {
            dirty[self.index(id)?] = true;
        }
        if let Dirty::Targets(ids) = scope {
            for &id in ids {
                dirty[self.index(id)?] = true;
            }
        }
        if !dirty.contains(&true) || dirty[0] {
            return None;
        }
        let nodes = &self.view.nodes;
        let mut children = vec![Vec::new(); nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            if let Some(p) = node.data.parent_index {
                children[p].push(self.handles[i].clone());
                dirty[i] |= dirty[p];
            }
        }
        for i in (1..nodes.len()).rev() {
            if dirty[i] {
                dirty[nodes[i].data.parent_index?] = true;
            }
        }
        let mut elements = Vec::new();
        let mut refreshed = Vec::new();
        let mut surface_frames: Vec<Option<(f64, f64, f64, f64)>> = vec![None; nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            if !dirty[i] {
                elements.push(node.data.clone());
                continue;
            }
            let (attrs, listed, capped) = read(&self.handles[i], stats)?;
            if stats.incomplete
                || capped
                || listed != children[i]
                || super::Stamp::from_attrs(&attrs) != self.stamps[i]
            {
                return None;
            }
            // Mirror `tree::walk`: clip descendants against their containing
            // surface so an open `AXMenu` protruding outside the root window
            // stays onscreen across incremental refreshes.
            let mut node_frame = node
                .data
                .parent_index
                .and_then(|parent| surface_frames[parent]);
            if i == 0 {
                node_frame = Some(vocab::desktop_frame(&attrs)?);
            } else if attrs.role.as_deref() == Some("AXMenu")
                && let Some(menu_frame) = vocab::desktop_frame(&attrs)
            {
                node_frame = Some(menu_frame);
            }
            surface_frames[i] = node_frame;
            let draft = vocab::draft(&attrs, node_frame);
            elements.push(draft.into_node(i, node.data.parent_index, String::new()));
            refreshed.push(node.id);
        }
        Some((
            WalkOutput {
                tree: AxTree {
                    elements,
                    truncated: false,
                    timed_out: false,
                    web_gap: None,
                },
                handles: self.handles.clone(),
                stamps: self.stamps.clone(),
                attrs: Vec::new(),
                stats: *stats,
            },
            refreshed,
        ))
    }
}
