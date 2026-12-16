//! Hands out a window's Accessibility tree while its read still waits for
//! pixels.
//!
//! A listener can start planning from it. It grants nothing: the read can
//! still fail or find that the window changed, and may repeat with a new
//! snapshot. Only the finished observation supports input.

use std::future::Future;
use std::sync::Arc;

use crate::model::{ElementNode, RectF};

/// Complete as far as the read could tell. Element bounds are not in capture
/// pixels.
#[derive(Debug, Clone, Copy)]
pub struct EarlyTree<'a> {
    pub snapshot_id: &'a str,
    pub window_title: Option<&'a str>,
    /// In desktop points.
    pub window_bounds: Option<&'a RectF>,
    pub elements: &'a [ElementNode],
}

/// Runs inside the read, so it must return at once.
pub type Listener = Arc<dyn Fn(EarlyTree<'_>) + Send + Sync>;

tokio::task_local! {
    static LISTENER: Listener;
}

/// Runs `future` with `listener`, which hears only reads polled in this task.
pub async fn scope<F: Future>(listener: Listener, future: F) -> F::Output {
    LISTENER.scope(listener, future).await
}

/// Does nothing unless the request has a listener.
pub fn publish(tree: EarlyTree<'_>) {
    let _ = LISTENER.try_with(|listener| listener(tree));
}
