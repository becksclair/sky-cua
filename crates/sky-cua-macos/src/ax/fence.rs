//! Checks that Accessibility stayed the same around one tree read.
//!
//! Silence from an observer never proves freshness, so a second full walk has
//! to agree as well. Neither result can authorize an action.
use std::time::{Duration, Instant};

use sky_cua_platform::model::{ElementNode, ObservationEvidence as Evidence};

use super::lane::DEADLINE_GRACE;
use super::observer::Observer;
use super::refs::AxRef;
use super::tree::{self, Names};
use super::{AxRuntime, TreeBudget, ownership::Attachment};
use crate::types::MacWindow;

const SETUP: Duration = Duration::from_millis(500);
/// Longer than any request. An abandoned read must not keep a subscription.
const LIFETIME: Duration = Duration::from_secs(30);

pub(super) struct Watch {
    observer: Observer,
    started: Instant,
}

impl Watch {
    pub(super) fn expired(&self) -> bool {
        self.started.elapsed() >= LIFETIME
    }
}

pub(crate) enum Reread {
    Same(Vec<ElementNode>),
    Changed,
    Unconfirmed,
}

impl AxRuntime {
    /// Collects change notifications from `pid` until `signals` takes them.
    pub(crate) async fn watch(&self, pid: i32) {
        let deadline = Instant::now() + SETUP;
        let started = self
            .inner
            .lanes
            .run(pid, SETUP + DEADLINE_GRACE, move |context, _| {
                let watch = Observer::start(context.pid, &context.app, deadline)
                    .filter(|observer| Observer::unsupported(Some(observer)).is_empty())
                    .map(|observer| Watch {
                        observer,
                        started: Instant::now(),
                    });
                let complete = watch.is_some();
                context.watch.replace(watch);
                Ok(complete)
            })
            .await;
        tracing::debug!(pid, complete = ?started.ok(), "watching Accessibility changes");
    }

    /// `Unconfirmed` when no complete subscription covered the read.
    pub(crate) async fn signals(&self, pid: i32) -> Evidence {
        self.inner
            .lanes
            .run(pid, SETUP + DEADLINE_GRACE, |context, _| {
                Ok(context.watch.take().map_or(Evidence::Unconfirmed, |watch| {
                    let seen = watch.observer.take();
                    if seen.since.is_some() || seen.lost {
                        Evidence::Changed
                    } else {
                        Evidence::Unchanged
                    }
                }))
            })
            .await
            .unwrap_or(Evidence::Unconfirmed)
    }

    /// Walks the observed window again and compares retained identities.
    /// `Same` carries the new elements in desktop points.
    pub(crate) async fn reread(&self, snapshot: &str, id: u32, reference: &str) -> Reread {
        let budget = TreeBudget::default();
        let deadline = Instant::now() + budget.deadline;
        let before = AxRef::parse(reference)
            .and_then(|r| self.inner.refs.lock().ok()?.read(r.pid, r.generation));
        let (Some((handles, stamps)), Ok(observed)) =
            (before, self.observed_window(Some(snapshot), id))
        else {
            return Reread::Unconfirmed;
        };
        self.inner
            .lanes
            .run(
                observed.window.pid,
                budget.deadline + DEADLINE_GRACE,
                move |context, _| {
                    let attachments: Vec<_> = observed
                        .scope
                        .attachments()
                        .map(|child| child.element.clone())
                        .collect();
                    let again = tree::walk(
                        &Names::new(),
                        &observed.scope.root,
                        context.pid,
                        tree::Output::Snapshot(0),
                        deadline,
                        budget,
                        Some(&attachments),
                    )?;
                    Ok(
                        if again.tree.truncated || again.tree.timed_out || again.stats.incomplete {
                            Reread::Unconfirmed
                        } else if again.handles != handles || again.stamps != stamps {
                            Reread::Changed
                        } else {
                            Reread::Same(again.tree.elements)
                        },
                    )
                },
            )
            .await
            .unwrap_or(Reread::Unconfirmed)
    }

    /// The sheets and popovers retained with `snapshot`. `None` when its
    /// ownership was never verified.
    pub(crate) fn attached(&self, snapshot: &str, id: u32) -> Option<Vec<MacWindow>> {
        let observed = self.observed_window(Some(snapshot), id).ok()?;
        let surface = |child: &Attachment| child.surface.clone();
        Some(observed.scope.attachments().map(surface).collect())
    }

    /// Releases what one unpublished read retained.
    pub(crate) fn forget(&self, snapshot: &str, reference: Option<&str>) {
        if let Ok(mut observations) = self.inner.observations.lock() {
            observations.retain(|observed| !observed.is(snapshot));
        }
        if let Some(read) = reference.and_then(AxRef::parse)
            && let Ok(mut refs) = self.inner.refs.lock()
        {
            refs.remove(read.pid, read.generation);
        }
    }
}
