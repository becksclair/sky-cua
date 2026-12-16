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
        let initial = snapshot
            .focused_app
            .as_ref()
            .and_then(|app| app.window_title.clone())
            .ok_or_else(|| stale("missing window title"))?;
        let title = prior.unwrap_or(&initial).to_owned();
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
                    let root = handle == &observed.scope.root;
                    let stamp_matches = if root {
                        stamp.matches_document(&live.stamps[j], &initial, &title)
                    } else {
                        stamp == &live.stamps[j]
                    };
                    if std::mem::replace(&mut seen[j], true)
                        || matches.next().is_some()
                        || generation != Some(*owner)
                        || !stamp.reusable()
                        || !stamp_matches
                        || before.supports_editable_text
                        || before.parent_index.map(|p| &retained[p].0)
                            != after.parent_index.map(|p| &live.handles[p])
                        || !unchanged(before, after, root.then_some(title.as_str()))
                    {
                        return Err(stale("document identity, state or lineage changed"));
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

// Object and parent identity were checked independently of enumeration order.
// Never make an exception for document content that happens to echo the title.
fn unchanged(before: &ElementNode, after: &ElementNode, root_title: Option<&str>) -> bool {
    let mut expected = before.clone();
    expected.element_index = after.element_index;
    expected.parent_index = after.parent_index;
    expected.backend_ref.clone_from(&after.backend_ref);
    if let Some(title) = root_title {
        expected.name = Some(title.to_owned());
    }
    expected == *after
}

#[test]
fn sequence_only_allows_the_window_title_to_change() {
    let mut before: ElementNode = serde_json::from_value(serde_json::json!({
        "element_index":0, "name":"A", "role":"window","state_flags":[], "semantic_actions":[],
        "bounds":{"x":1,"y":2,"width":5,"height":3,"space":"stream_pixels"}
    }))
    .unwrap();
    let mut after = before.clone();
    after.name = Some("B".into());
    assert!(unchanged(&before, &after, Some("B")));
    after.bounds = None;
    assert!(!unchanged(&before, &after, Some("B")));
    after.bounds = before.bounds.clone();
    before.role = "text".into();
    after.role = "text".into();
    assert!(!unchanged(&before, &after, None));
}
