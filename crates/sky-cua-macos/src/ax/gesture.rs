//! Limit window gestures to renderer content. A Chromium process also owns
//! native toolbars, palettes and window controls with different tracking rules.

use super::*;
use crate::input::window_events::Gesture;

impl AxRuntime {
    pub(crate) async fn gesture_in_document(
        &self,
        window: &MacWindow,
        app_windows: &[MacWindow],
        gesture: Gesture,
    ) -> Result<bool, BackendError> {
        let window = window.clone();
        let app_windows = app_windows.to_vec();
        let budget = TreeBudget {
            deadline: Duration::from_millis(650),
            max_elements: 160,
            ..TreeBudget::default()
        };
        let deadline = Instant::now() + budget.deadline;
        self.inner
            .lanes
            .run(
                window.pid,
                budget.deadline + DEADLINE_GRACE,
                move |context, guard| {
                    let names = Names::new();
                    let root = window::find_window(context, guard, &names, &window, &app_windows)?;
                    guard.ensure_wanted()?;
                    // This read must neither wake the renderer nor evict live snapshot references.
                    let output = tree::walk(
                        &names,
                        &root,
                        context.pid,
                        tree::Output::Snapshot(0),
                        deadline,
                        budget,
                        None,
                    )?;
                    Ok(output.tree.elements.iter().any(|node| {
                        node.role == "document"
                            && node.bounds.as_ref().is_some_and(|b| gesture.within(b))
                    }))
                },
            )
            .await
    }
}
