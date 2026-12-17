//! Recheck the small document against the original retained objects. The
//! private walk publishes no references and never replaces an AppShot.
use std::sync::atomic::AtomicU8;

use super::*;
use crate::TreeBudget;
use crate::element::{AxErr, as_element};
use crate::lane::{PRESS_ERR, PRESS_OK, PRESS_RUNNING};
use sky_cua_platform::model::{MacEffectOutcome, MacSequenceDispatch};

const MAX_NODES: usize = 96;

// Emit fixed gate codes only. Native error messages can include app content.
fn denied(gate: &'static str) {
    tracing::info!(gate, "macOS sequence stopped");
}

fn refusal(gate: &'static str) -> BackendError {
    denied(gate);
    stale("sequence preflight failed")
}

// Some windows advertise AXTitleUIElement but return kAXErrorFailure
// when the title is absent from AXChildren. Without an object, every
// non-window node must match exactly. A later read cannot change the pin.
fn title_label_index(
    read: Result<Option<usize>, AxErr>,
    position: usize,
    pinned: Option<usize>,
) -> Result<Option<usize>, BackendError> {
    let label = match read {
        Ok(Some(index)) => Some(index),
        Ok(None) => return Err(refusal("title_link_unbound")),
        Err(error) if error == AxErr::FAILURE || error.is_unsupported() => None,
        Err(error) => {
            denied("title_link_read");
            return Err(tree::ax_error(error, "AXTitleUIElement"));
        }
    };
    if position != 0 && label != pinned {
        return Err(refusal("title_link_changed"));
    }
    Ok(label)
}

impl AxRuntime {
    pub async fn sequence_press(
        &self,
        dispatch: MacSequenceDispatch<'_>,
    ) -> Result<MacEffectReceipt, BackendError> {
        let MacSequenceDispatch {
            snapshot,
            plan,
            position,
            title_label,
            deadline,
        } = dispatch;
        if plan.background_only {
            return Err(crate::background_unavailable(
                "Verified presses require foreground delivery",
            ));
        }
        let window = plan
            .window
            .window_id
            .parse()
            .map_err(|_| refusal("window_id"))?;
        let observed = self
            .observed_window(Some(&snapshot.snapshot_id), window)
            .inspect_err(|_| denied("observation"))?;
        if !observed.window.focused
            || observed.scope.modal
            || observed.scope.attached.is_some()
            || snapshot.elements.len() > MAX_NODES
        {
            return Err(refusal("document"));
        }
        if !permissions::accessibility() {
            return Err(refusal("permissions"));
        }
        let pid = observed.window.pid;
        if snapshot.focused_app.as_ref().and_then(|app| app.pid) != Some(pid as u32) {
            return Err(refusal("observation"));
        }
        let capture = snapshot
            .capture
            .as_ref()
            .filter(|c| c.capture_scope == CaptureScope::Window)
            .ok_or_else(|| refusal("capture"))?
            .clone();
        if coords::CaptureGeometry::from_capture(&capture)
            .inspect_err(|_| denied("capture"))?
            .is_none()
        {
            return Err(refusal("capture"));
        }
        let original = snapshot.elements.clone();
        let retained = {
            let refs = self.inner.refs.lock().map_err(|_| refusal("references"))?;
            original
                .iter()
                .enumerate()
                .map(|(i, node)| {
                    let key = node
                        .backend_ref
                        .as_deref()
                        .and_then(AxRef::parse)
                        .filter(|r| r.index == i && r.pid == pid)
                        .ok_or_else(|| refusal("reference_key"))?;
                    refs.bound(&key).ok_or_else(|| refusal("expired_reference"))
                })
                .collect::<Result<Vec<_>, BackendError>>()?
        };
        let step = &plan.steps[position];
        let step_index = step.element_index;
        let step_node = control(&original, step_index).inspect_err(|_| denied("checked_press"))?;
        let step_ref = step_node
            .backend_ref
            .as_deref()
            .and_then(AxRef::parse)
            .ok_or_else(|| refusal("reference_key"))?;
        let indices: Vec<_> = plan.steps.iter().map(|s| s.element_index).collect();
        let prior = position.checked_sub(1).and_then(|i| plan.steps[i].title());
        let initial = snapshot
            .focused_app
            .as_ref()
            .and_then(|app| app.window_title.clone())
            .ok_or_else(|| refusal("baseline"))?;
        let title = prior.unwrap_or(&initial).to_owned();
        let evidence = effect::Target::bind(
            self,
            snapshot,
            &observed,
            step_ref,
            retained[step_index].2,
            &step.effect,
            prior,
        )
        .inspect_err(|_| denied("checked_press"))?;
        let last_step = position + 1 == plan.steps.len();
        let pinned = *title_label;
        let sent = Arc::new(AtomicBool::new(false));
        let writing = Arc::clone(&sent);
        let result = self
            .inner
            .lanes
            .run_effect(pid, deadline, move |context, guard| {
                check_prior_presses(context, position)?;
                let step_result =
                    (|| -> Result<(Option<usize>, MacEffectReceipt), BackendError> {
                        if crate::windows::front_process_pid() != Some(pid) {
                            return Err(refusal("focus"));
                        }
                        // Ask the original window directly. Never infer a title label
                        // from its name, location or position in the live walk.
                        let link = observed
                            .scope
                            .root
                            .copy_attribute(&cf_string("AXTitleUIElement"));
                        guard.ensure_wanted()?;
                        let label = title_label_index(
                            link.map(|value| {
                                let target = as_element(value)?;
                                retained.iter().position(|(handle, ..)| handle == &target)
                            }),
                            position,
                            pinned,
                        )?;
                        let budget = TreeBudget {
                            deadline: deadline.saturating_duration_since(Instant::now()),
                            max_elements: MAX_NODES,
                            max_depth: 16,
                        };
                        let mut live = tree::walk(
                            &tree::Names::new(),
                            &observed.scope.root,
                            pid,
                            tree::Output::Sequence,
                            deadline,
                            budget,
                            Some(&[]),
                        )
                        .inspect_err(|_| denied("walk"))?;
                        guard.ensure_wanted()?;
                        if !live.stats.standard_window
                            || live.stats.incomplete
                            || live.stats.identity_gap
                            || live.stats.web_areas != 0
                            || live.tree.truncated
                            || live.tree.timed_out
                            || live.handles.len() != original.len()
                            || live.attrs.len() != original.len()
                        {
                            return Err(refusal("coverage"));
                        }
                        coords::project_element_bounds(&mut live.tree.elements, &capture)
                            .inspect_err(|_| denied("projection"))?;
                        let generation = crate::process_generation(pid as u32);
                        let mut seen = [false; MAX_NODES];
                        for (i, (handle, stamp, owner)) in retained.iter().enumerate() {
                            let mut matches = live
                                .handles
                                .iter()
                                .enumerate()
                                .filter(|(_, h)| *h == handle);
                            let Some((j, _)) = matches.next() else {
                                return Err(refusal("object"));
                            };
                            let before = &original[i];
                            let after = &live.tree.elements[j];
                            let root = handle == &observed.scope.root;
                            let stamp_matches = if root {
                                stamp.matches_document(&live.stamps[j], &initial, &title)
                            } else {
                                stamp == &live.stamps[j]
                            };
                            let title_change = if root {
                                TitleChange::Window(&title)
                            } else if label == Some(i) {
                                let Some(parent) = before.parent_index else {
                                    return Err(refusal("title_parent"));
                                };
                                if !stamp.is_static_label()
                                    || retained[parent].0 != observed.scope.root
                                {
                                    return Err(refusal("title_role"));
                                }
                                TitleChange::Label {
                                    initial: &initial,
                                    current: &title,
                                    window: &original[parent],
                                }
                            } else {
                                TitleChange::None
                            };
                            if std::mem::replace(&mut seen[j], true)
                                || matches.next().is_some()
                                || generation != Some(*owner)
                                || !stamp.reusable()
                            {
                                return Err(refusal("identity"));
                            }
                            if !stamp_matches {
                                return Err(refusal(if root {
                                    "window_stamp"
                                } else {
                                    "control_stamp"
                                }));
                            }
                            if before.supports_editable_text
                                || before.parent_index.map(|p| &retained[p].0)
                                    != after.parent_index.map(|p| &live.handles[p])
                            {
                                return Err(refusal("lineage_or_editable"));
                            }
                            if !unchanged(before, after, title_change) {
                                return Err(refusal(if root {
                                    "window_state"
                                } else if label == Some(i) {
                                    "title_state"
                                } else {
                                    "control_state"
                                }));
                            }
                            if indices.contains(&i) {
                                let attrs = &live.attrs[j];
                                if attrs.role.as_deref() != Some("AXButton")
                                    || attrs.subrole.is_some()
                                {
                                    denied("button_role");
                                    return Err(unsupported(
                                        "Only ordinary buttons support sequences",
                                    ));
                                }
                                validate_control(before, attrs, &capture, IndexedAction::Press)
                                    .inspect_err(|_| denied("button_eligibility"))?;
                            }
                        }
                        let watch = evidence.watch(context, deadline);
                        watch
                            .baseline(guard)
                            .inspect_err(|_| denied("checked_press"))?;
                        // This is a key into the pinned, immutable read. The live ordinal
                        // may differ and is never used to select the dispatch recipient.
                        let (element, stamp, _) = &retained[step_index];
                        let attrs =
                            read(element, deadline).inspect_err(|_| denied("checked_press"))?;
                        validate_control(
                            &original[step_index],
                            &attrs,
                            &capture,
                            IndexedAction::Press,
                        )
                        .inspect_err(|_| denied("checked_press"))?;
                        watch
                            .before_press(context, guard, &observed, element, stamp)
                            .inspect_err(|_| denied("checked_press"))?;
                        begin_write(&writing, guard)?;
                        // AppKit runs a button highlight delay inside AXPress after
                        // invoking the action and updating AXTitle, while pumping its
                        // run loop. Run AXPress on a helper thread so the lane can
                        // verify the effect immediately, and drain every press handle
                        // on completion, failure, or any subsequent lane job.
                        let press_status = Arc::new(AtomicU8::new(PRESS_RUNNING));
                        let worker_status = Arc::clone(&press_status);
                        let press_el = element.clone();
                        let handle = std::thread::Builder::new()
                            .name(format!("sky-cua-ax-press-{pid}"))
                            .spawn(move || {
                                let ok = press_el.perform(&cf_string("AXPress")).is_ok();
                                sky_cua_platform::effect_trace::record(
                                    0,
                                    sky_cua_platform::effect_trace::Event::AxActionReturn,
                                );
                                worker_status.store(
                                    if ok { PRESS_OK } else { PRESS_ERR },
                                    Ordering::Release,
                                );
                            })
                            .map_err(|_| unknown())?;
                        context.push_pending_press(handle, Arc::clone(&press_status));
                        let mut receipt = watch.verify_with_press(
                            context,
                            guard,
                            &observed,
                            Some(press_status.as_ref()),
                        );
                        drop(watch);
                        if (last_step || receipt.outcome != MacEffectOutcome::Verified)
                            && context.drain_pending_presses().is_err()
                        {
                            receipt.outcome = MacEffectOutcome::Unknown;
                        }
                        Ok((label, receipt))
                    })();
                finalize_step_result(context, step_result)
            })
            .await
            .map_err(|error| {
                if sent.load(Ordering::SeqCst) {
                    unknown()
                } else {
                    error
                }
            })?;
        *title_label = result.0;
        if Instant::now() < deadline {
            Ok(result.1)
        } else {
            Err(unknown())
        }
    }
}

fn check_prior_presses(context: &crate::LaneContext, position: usize) -> Result<(), BackendError> {
    if position == 0 {
        let _ = context.drain_pending_presses();
        Ok(())
    } else if context.reap_finished_presses().is_err() {
        denied("prior_press");
        Err(unknown())
    } else {
        Ok(())
    }
}

fn finalize_step_result<T>(
    context: &crate::LaneContext,
    step_result: Result<T, BackendError>,
) -> Result<T, BackendError> {
    if step_result.is_err() && context.drain_pending_presses().is_err() {
        denied("prior_press");
        return Err(unknown());
    }
    step_result
}

enum TitleChange<'a> {
    None,
    Window(&'a str),
    Label {
        initial: &'a str,
        current: &'a str,
        window: &'a ElementNode,
    },
}

// Object and parent identity were checked independently of enumeration order.
// Never make an exception for document content that happens to echo the title.
fn unchanged(before: &ElementNode, after: &ElementNode, change: TitleChange<'_>) -> bool {
    let mut expected = before.clone();
    expected.element_index = after.element_index;
    expected.parent_index = after.parent_index;
    expected.backend_ref.clone_from(&after.backend_ref);
    match change {
        TitleChange::None => {}
        TitleChange::Window(title) => expected.name = Some(title.to_owned()),
        TitleChange::Label {
            initial,
            current,
            window,
        } => {
            if before.role != "text"
                || before.name.as_deref() != Some(initial)
                || before.state_flags != ["ax", "enabled"]
                || !before.semantic_actions.is_empty()
                || before.supports_editable_text
                || before.value.is_some()
                || before.text.is_some()
                || before.numeric_value.is_some()
            {
                return false;
            }
            // AppKit resizes the linked static text to fit the title. No
            // translation, height change, new action or other drift is valid.
            let (Some(old), Some(new), Some(frame)) =
                (&mut expected.bounds, &after.bounds, &window.bounds)
            else {
                return false;
            };
            if initial != current {
                if !(new.width > 0.0 && new.right() <= frame.right()) {
                    return false;
                }
                old.width = new.width;
                expected.name = Some(current.to_owned());
            }
        }
    }
    expected == *after
}

#[test]
fn sequence_no_title_link_never_grants_or_replaces_a_pin() {
    for absent in [
        AxErr::FAILURE,
        AxErr::NO_VALUE,
        AxErr::ATTRIBUTE_UNSUPPORTED,
    ] {
        assert_eq!(title_label_index(Err(absent), 0, None).unwrap(), None);
        assert_eq!(title_label_index(Err(absent), 1, None).unwrap(), None);
        assert!(title_label_index(Err(absent), 1, Some(3)).is_err());
    }
    assert_eq!(title_label_index(Ok(Some(3)), 0, None).unwrap(), Some(3));
    assert_eq!(title_label_index(Ok(Some(3)), 1, Some(3)).unwrap(), Some(3));
    assert!(title_label_index(Ok(Some(3)), 1, None).is_err());
    assert!(title_label_index(Ok(Some(4)), 1, Some(3)).is_err());
    assert!(title_label_index(Ok(None), 0, None).is_err());
    for error in [
        AxErr::CANNOT_COMPLETE,
        AxErr::INVALID_ELEMENT,
        AxErr(-25201),
    ] {
        assert!(title_label_index(Err(error), 0, None).is_err());
    }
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
    assert!(unchanged(&before, &after, TitleChange::Window("B")));
    after.bounds = None;
    assert!(!unchanged(&before, &after, TitleChange::Window("B")));
    after.bounds = before.bounds.clone();
    before.role = "text".into();
    after.role = "text".into();
    assert!(!unchanged(&before, &after, TitleChange::None));
}

#[test]
fn sequence_linked_static_title_can_only_resize_with_verified_text() {
    let window: ElementNode = serde_json::from_value(serde_json::json!({
        "element_index":0, "name":"A", "role":"window","state_flags":["ax"], "semantic_actions":[],
        "bounds":{"x":0,"y":0,"width":480,"height":332,"space":"stream_pixels"}
    }))
    .unwrap();
    let mut before = window.clone();
    before.role = "text".into();
    before.parent_index = Some(0);
    before.element_index = 1;
    before.state_flags.push("enabled".into());
    let bounds = before.bounds.as_mut().unwrap();
    bounds.x = 82.0;
    bounds.y = 8.0;
    bounds.width = 84.0;
    bounds.height = 16.0;
    let mut after = before.clone();
    after.name = Some("B".into());
    after.bounds.as_mut().unwrap().width = 148.0;
    let label = || TitleChange::Label {
        initial: "A",
        current: "B",
        window: &window,
    };
    assert!(unchanged(&before, &after, label()));
    assert!(!unchanged(&before, &after, TitleChange::None));
    let mut resized = before.clone();
    resized.bounds = after.bounds.clone();
    assert!(!unchanged(
        &before,
        &resized,
        TitleChange::Label {
            initial: "A",
            current: "A",
            window: &window
        }
    ));
    let alterations: [fn(&mut ElementNode); 8] = [
        |n| n.name = Some("C".into()),
        |n| n.bounds.as_mut().unwrap().x += 1.0,
        |n| n.bounds.as_mut().unwrap().height += 1.0,
        |n| n.bounds.as_mut().unwrap().width = 500.0,
        |n| n.value = Some("C".into()),
        |n| n.state_flags.push("focused".into()),
        |n| n.semantic_actions.push("click".into()),
        |n| n.supports_editable_text = true,
    ];
    for alter in alterations {
        let mut changed = after.clone();
        alter(&mut changed);
        assert!(!unchanged(&before, &changed, label()));
    }
}

#[tokio::test(flavor = "current_thread")]
async fn prior_press_failure_before_next_step_returns_unknown_not_refused() {
    let lanes = crate::lane::Lanes::default();
    let before_step = lanes
        .run_effect(-197, Instant::now() + Duration::from_secs(2), |ctx, _| {
            let err_status = Arc::new(AtomicU8::new(PRESS_ERR));
            ctx.push_pending_press(std::thread::spawn(|| {}), err_status);
            Ok(check_prior_presses(ctx, 1))
        })
        .await
        .unwrap();
    let error = before_step.unwrap_err();
    assert_eq!(
        error.code,
        sky_cua_platform::diagnostics::BackendErrorCode::CuaActionOutcomeUnknown.as_str(),
        "late prior-press failure must fail closed with Unknown, never SnapshotStale/Refused"
    );

    // A pre-dispatch refusal on step k+1 must also upgrade to Unknown if
    // draining an in-flight prior press reveals an error.
    let upgraded = lanes
        .run_effect(-197, Instant::now() + Duration::from_secs(2), |ctx, _| {
            let err_status = Arc::new(AtomicU8::new(PRESS_RUNNING));
            let worker = Arc::clone(&err_status);
            ctx.push_pending_press(
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(5));
                    worker.store(PRESS_ERR, Ordering::Release);
                }),
                err_status,
            );
            Ok(finalize_step_result::<()>(ctx, Err(refusal("focus"))))
        })
        .await
        .unwrap();
    assert_eq!(
        upgraded.unwrap_err().code,
        sky_cua_platform::diagnostics::BackendErrorCode::CuaActionOutcomeUnknown.as_str()
    );
}
