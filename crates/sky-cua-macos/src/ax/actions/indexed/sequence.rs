//! Recheck the small document against the original retained objects. The
//! private walk publishes no references and never replaces an AppShot.
use super::*;
use crate::ax::{TreeBudget, lane::DEADLINE_GRACE};
use sky_cua_platform::model::MacSequenceDispatch;

const MAX_NODES: usize = 96;

impl AxRuntime {
    pub(crate) async fn sequence_press(
        &self,
        dispatch: MacSequenceDispatch<'_>,
    ) -> Result<MacEffectReceipt, BackendError> {
        let MacSequenceDispatch {
            snapshot,
            plan,
            position,
            deadline,
        } = dispatch;
        if plan.background_only {
            return Err(crate::ax::background_unavailable(
                "Verified presses require foreground delivery",
            ));
        }
        let window = plan
            .window
            .window_id
            .parse()
            .map_err(|_| stale("invalid window"))?;
        let observed = self.observed_window(Some(&snapshot.snapshot_id), window)?;
        if !observed.window.focused
            || observed.scope.modal
            || observed.scope.attached.is_some()
            || snapshot.elements.len() > MAX_NODES
        {
            return Err(stale("sequence requires a small focused document"));
        }
        let rights = permissions::status();
        if !rights.accessibility || !rights.screen_capture {
            return Err(stale("sequence permission lost"));
        }
        let pid = observed.window.pid;
        let capture = snapshot
            .capture
            .as_ref()
            .ok_or_else(|| stale("no window capture"))?
            .clone();
        let original = snapshot.elements.clone();
        let retained = {
            let refs = self
                .inner
                .refs
                .lock()
                .map_err(|_| stale("missing references"))?;
            original
                .iter()
                .enumerate()
                .map(|(i, node)| {
                    let key = node
                        .backend_ref
                        .as_deref()
                        .and_then(AxRef::parse)
                        .filter(|r| r.index == i && r.pid == pid)
                        .ok_or_else(|| stale("missing original identity"))?;
                    refs.bound(&key).ok_or_else(|| stale("expired control"))
                })
                .collect::<Result<Vec<_>, BackendError>>()?
        };
        let indices: Vec<_> = plan.steps.iter().map(|s| s.element_index).collect();
        let prior = position.checked_sub(1).and_then(|i| plan.steps[i].title());
        let title = prior
            .or_else(|| snapshot.focused_app.as_ref()?.window_title.as_deref())
            .ok_or_else(|| stale("missing window title"))?
            .to_owned();
        self.inner
            .lanes
            .run_validation(pid, deadline, DEADLINE_GRACE, move |context, guard| {
                if observed.validate(context, guard, None, None)? != Some(pid)
                    || crate::windows::front_process_pid() != Some(pid)
                {
                    return Err(stale("window lost focus"));
                }
                let budget = TreeBudget {
                    deadline: deadline.saturating_duration_since(Instant::now()),
                    max_elements: MAX_NODES,
                    max_depth: 16,
                };
                let mut live = tree::walk(
                    &tree::Names::new(),
                    &observed.scope.root,
                    pid,
                    tree::Output::Snapshot(0),
                    deadline,
                    budget,
                    Some(&[]),
                )?;
                guard.ensure_wanted()?;
                if !live.stats.standard_window
                    || live.stats.incomplete
                    || live.stats.identity_gap
                    || live.stats.web_areas != 0
                    || live.tree.truncated
                    || live.tree.timed_out
                    || live.handles.len() != original.len()
                {
                    return Err(stale("incomplete or changed document"));
                }
                coords::project_element_bounds(&mut live.tree.elements, &capture)?;
                let generation = crate::ax::process_generation(pid as u32);
                let mut seen = [false; MAX_NODES];
                for (i, (handle, stamp, owner)) in retained.iter().enumerate() {
                    let mut matches = live
                        .handles
                        .iter()
                        .enumerate()
                        .filter(|(_, h)| *h == handle);
                    let Some((j, _)) = matches.next() else {
                        return Err(stale("control disappeared"));
                    };
                    let before = &original[i];
                    let after = &live.tree.elements[j];
                    if std::mem::replace(&mut seen[j], true)
                        || matches.next().is_some()
                        || generation != Some(*owner)
                        || !stamp.reusable()
                        || before.supports_editable_text
                        || before.parent_index.map(|p| &retained[p].0)
                            != after.parent_index.map(|p| &live.handles[p])
                        || before.role != after.role
                        || before.state_flags != after.state_flags
                        || before.semantic_actions != after.semantic_actions
                    {
                        return Err(stale("document identity, state or lineage changed"));
                    }
                    // The window and its title-bar label can reflect the one
                    // explicitly verified transition. No other changes are planned.
                    let title_label = before.role == "text"
                        && before.name.as_ref() == observed.window.title.as_ref()
                        && after.name.as_ref() == Some(&title);
                    if i != 0
                        && !title_label
                        && (stamp != &live.stamps[j]
                            || before.bounds != after.bounds
                            || before.value != after.value
                            || before.name != after.name
                            || before.text != after.text)
                    {
                        return Err(stale("unexpected control change"));
                    }
                    if indices.contains(&i) {
                        guard.ensure_wanted()?;
                        let attrs = read(handle, deadline)?;
                        if attrs.role.as_deref() != Some("AXButton") || attrs.subrole.is_some() {
                            return Err(unsupported("Only ordinary buttons support sequences"));
                        }
                        validate_control(before, &attrs, &capture, IndexedAction::Press)?;
                    }
                }
                Ok(())
            })
            .await?;
        // This is a key into the pinned, immutable read. The live ordinal
        // may differ and is never used to select the dispatch recipient.
        let step = &plan.steps[position];
        self.indexed_action_with_effect(
            snapshot,
            window,
            step.element_index,
            IndexedAction::Press,
            &step.effect,
            prior,
            deadline,
        )
        .await
    }
}
