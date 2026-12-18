//! One observed control, one AX operation. There is deliberately no physical plan.
mod effect;
mod sequence;

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2_application_services::{AXValue, AXValueType};
use objc2_core_foundation::CFRange;
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{
    ActionOutcome, AppStateSnapshot, CaptureInfo, CaptureScope, ElementNode, MacControlAction,
    MacEffect, MacEffectReceipt,
};

use super::{begin_write, success};
use crate::element::{AxElement, cf_string};
use crate::ownership::optional_element;
use crate::refs::AxRef;
use crate::target::stale;
use crate::{ACTION_WAIT, AxRuntime, tree, vocab};
use crate::{coords, permissions};

/// Budget for an editor to publish a requested selection after acknowledging
/// `AXSelectedTextRange`. Synchronous editors return on the first read and
/// mismatched ranges fail immediately; only the unchanged pre-write range polls.
const SELECTION_SETTLE: Duration = Duration::from_millis(500);
const SELECTION_POLL: Duration = Duration::from_millis(10);

#[derive(Clone, Copy, Debug)]
pub enum IndexedAction {
    Press,
    Perform(MacControlAction),
    Select { offset: u32, length: u32 },
}

impl IndexedAction {
    fn names(self) -> (&'static str, &'static str) {
        use MacControlAction::*;
        match self {
            Self::Press => ("click", "AXPress"),
            Self::Perform(ShowMenu) => ("showmenu", "AXShowMenu"),
            Self::Perform(Pick) => ("pick", "AXPick"),
            Self::Perform(Increment) => ("increment", "AXIncrement"),
            Self::Perform(Decrement) => ("decrement", "AXDecrement"),
            Self::Select { .. } => ("select_text", "AXSelectedTextRange"),
        }
    }
}

fn unsupported(reason: &str) -> BackendError {
    BackendError::new(BackendErrorCode::ActionUnsupportedForEnvironment, reason)
}

fn unknown() -> BackendError {
    BackendError::new(
        BackendErrorCode::CuaActionOutcomeUnknown,
        "Accessibility write may have taken effect. Observe again before continuing.",
    )
}

fn control(elements: &[ElementNode], index: usize) -> Result<&ElementNode, BackendError> {
    let node = elements
        .get(index)
        .filter(|n| n.element_index == index)
        .ok_or_else(|| {
            BackendError::new(
                BackendErrorCode::InvalidRequest,
                "element_index is not in this AppShot",
            )
        })?;
    if elements
        .iter()
        .filter(|n| n.element_index == index || n.backend_ref == node.backend_ref)
        .count()
        != 1
    {
        return Err(stale("ambiguous element reference"));
    }
    Ok(node)
}

fn range(text: &str, offset: u32, length: u32) -> Result<CFRange, BackendError> {
    let invalid = || {
        BackendError::new(
            BackendErrorCode::InvalidRequest,
            "Select whole composed characters within the observed text using UTF-16 offset and length",
        )
    };
    let end = offset.checked_add(length).ok_or_else(invalid)?;
    let count = text.encode_utf16().count();
    if end as usize > count {
        return Err(invalid());
    }
    let string = cf_string(text);
    for boundary in [offset, end] {
        if (boundary as usize) < count {
            // SAFETY: the index is within the UTF-16 length of this CFString.
            let span = unsafe { string.range_of_composed_characters_at_index(boundary as isize) };
            if span.location != boundary as isize {
                return Err(invalid());
            }
        }
    }
    Ok(CFRange::new(offset as isize, length as isize))
}

fn read(element: &AxElement, deadline: Instant) -> Result<vocab::RawAttrs, BackendError> {
    read_with_names(&tree::Names::new(), element, deadline)
}

fn read_with_names(
    names: &tree::Names,
    element: &AxElement,
    deadline: Instant,
) -> Result<vocab::RawAttrs, BackendError> {
    tree::read_element(names, element, deadline, &mut tree::WalkStats::default())
        .map(|(attrs, _, _)| attrs)
        .map_err(|error| tree::ax_error(error, "indexed control"))
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum SelectionPoll {
    Matched,
    Unchanged,
    Unknown,
}

fn verify_selection_attrs(
    before: &vocab::RawAttrs,
    after: &vocab::RawAttrs,
    expected: (isize, isize),
) -> SelectionPoll {
    if !after.selection_settable
        || after.number_of_characters != before.number_of_characters
        || after.value != before.value
        || !after.protection.is_unprotected()
        || after.subrole != before.subrole
        || after.role != before.role
    {
        return SelectionPoll::Unknown;
    }
    if after.selected_text_range == Some(expected) {
        return SelectionPoll::Matched;
    }
    if after.selected_text_range == before.selected_text_range {
        return SelectionPoll::Unchanged;
    }
    SelectionPoll::Unknown
}

fn settle_selection(
    before: &vocab::RawAttrs,
    expected: (isize, isize),
    settle: Instant,
    deadline: Instant,
    mut now: impl FnMut() -> Instant,
    mut read_once: impl FnMut() -> Result<vocab::RawAttrs, BackendError>,
    mut sleep: impl FnMut(Duration),
) -> Result<(), BackendError> {
    let limit = settle.min(deadline);
    loop {
        if now() >= deadline {
            return Err(unknown());
        }
        let after = read_once()?;
        if now() >= deadline {
            return Err(unknown());
        }
        match verify_selection_attrs(before, &after, expected) {
            SelectionPoll::Matched => return Ok(()),
            SelectionPoll::Unknown => return Err(unknown()),
            SelectionPoll::Unchanged => {}
        }
        let remaining = limit.saturating_duration_since(now());
        if remaining.is_zero() {
            return Err(unknown());
        }
        sleep(SELECTION_POLL.min(remaining));
    }
}

fn validate_control(
    node: &ElementNode,
    attrs: &vocab::RawAttrs,
    capture: &CaptureInfo,
    action: IndexedAction,
) -> Result<(), BackendError> {
    let (offered, native) = action.names();
    let live = vocab::draft(attrs, None);
    let (x, y, w, h) = live
        .frame
        .ok_or_else(|| stale("control bounds unavailable"))?;
    let bounds = coords::element_bounds(&coords::desktop_rect(x, y, w, h), Some(capture))?;
    if node.role != live.role
        || node.name != live.name
        || node.description != live.description
        || node.bounds.as_ref() != Some(&bounds)
        || node.value != live.value
        || node.text != live.text
    {
        return Err(stale("control, geometry or editor state changed"));
    }
    if attrs.enabled != Some(true)
        || !node.state_flags.iter().any(|f| f == "enabled")
        || node
            .state_flags
            .iter()
            .any(|f| matches!(f.as_str(), "password" | "protection_unknown" | "offscreen"))
        || live
            .state_flags
            .iter()
            .any(|f| matches!(f.as_str(), "password" | "protection_unknown"))
    {
        return Err(unsupported(
            "The control must be enabled, on screen and unprotected",
        ));
    }
    if !node.semantic_actions.iter().any(|name| name == offered)
        || !live.semantic_actions.iter().any(|name| name == offered)
        || (!matches!(action, IndexedAction::Select { .. })
            && attrs
                .actions
                .iter()
                .filter(|name| name.as_str() == native)
                .count()
                != 1)
    {
        return Err(unsupported(&format!(
            "The observed control must still offer {offered}"
        )));
    }
    Ok(())
}

enum ResultKind {
    Acknowledged(String),
    Effect(MacEffectReceipt),
}

impl AxRuntime {
    /// Success means AX acknowledged the action, with verified readback for selection.
    /// All errors after the write boundary are uncertain, including a lost lane reply.
    pub async fn indexed_action(
        &self,
        snapshot: &AppStateSnapshot,
        window: u32,
        index: usize,
        action: IndexedAction,
    ) -> Result<ActionOutcome, BackendError> {
        match self
            .run_indexed(snapshot, window, index, action, None)
            .await?
        {
            ResultKind::Acknowledged(message) => Ok(success(message)),
            ResultKind::Effect(_) => Err(unknown()),
        }
    }

    /// The caller must await cleanup, including on cancellation. Only the
    /// sequence executor may supply the last independently verified title.
    #[allow(clippy::too_many_arguments)]
    pub async fn indexed_action_with_effect(
        &self,
        snapshot: &AppStateSnapshot,
        window: u32,
        index: usize,
        action: IndexedAction,
        effect: &MacEffect,
        prior_title: Option<&str>,
        deadline: Instant,
    ) -> Result<MacEffectReceipt, BackendError> {
        if matches!(action, IndexedAction::Select { .. }) {
            return Err(unsupported("Selection already uses exact editor readback"));
        }
        match self
            .run_indexed(
                snapshot,
                window,
                index,
                action,
                Some((effect, prior_title, deadline)),
            )
            .await?
        {
            ResultKind::Effect(receipt) if Instant::now() < deadline => Ok(receipt),
            _ => Err(unknown()),
        }
    }

    async fn run_indexed(
        &self,
        snapshot: &AppStateSnapshot,
        window: u32,
        index: usize,
        action: IndexedAction,
        check: Option<(&MacEffect, Option<&str>, Instant)>,
    ) -> Result<ResultKind, BackendError> {
        let node = control(&snapshot.elements, index)?.clone();
        let target = node
            .backend_ref
            .as_deref()
            .and_then(AxRef::parse)
            .ok_or_else(|| unsupported("An observed Accessibility control is required"))?;
        let observed = self.observed_window(Some(&snapshot.snapshot_id), window)?;
        if target.index != index
            || target.pid != observed.window.pid
            || snapshot.focused_app.as_ref().and_then(|app| app.pid) != Some(target.pid as u32)
        {
            return Err(stale("control does not belong to this window"));
        }
        let capture = snapshot
            .capture
            .as_ref()
            .filter(|c| c.capture_scope == CaptureScope::Window)
            .ok_or_else(|| stale("window capture unavailable"))?
            .clone();
        if coords::CaptureGeometry::from_capture(&capture)?.is_none() {
            return Err(stale("window transform unavailable"));
        }
        let (element, stamp, owner) = self
            .inner
            .refs
            .lock()
            .ok()
            .and_then(|refs| refs.bound(&target))
            .ok_or_else(|| stale("control reference expired"))?;
        let sent = Arc::new(AtomicBool::new(false));
        let writing = Arc::clone(&sent);
        let deadline =
            check.map_or_else(|| Instant::now() + ACTION_WAIT, |(_, _, deadline)| deadline);
        let evidence = check
            .map(|(effect, prior_title, _)| {
                effect::Target::bind(
                    self,
                    snapshot,
                    &observed,
                    target,
                    owner,
                    effect,
                    prior_title,
                )
            })
            .transpose()?;
        let job = move |context: &crate::LaneContext, guard: &crate::JobGuard<'_>| {
            let _ = context.drain_pending_presses();
            let watch = evidence
                .as_ref()
                .map(|target| target.watch(context, deadline));
            let initial_focus = if watch.is_none() {
                observed.validate(context, guard, Some(&element), None)?
            } else {
                None
            };
            let check_editor = || {
                guard.ensure_wanted()?;
                if !crate::unprotected_element(&element)? {
                    return Err(stale("editor became protected"));
                }
                if initial_focus != Some(target.pid)
                    || optional_element(&context.app, "AXFocusedUIElement")?.as_ref()
                        != Some(&element)
                {
                    return Err(stale("editor lost focus"));
                }
                // An app can still report the old responder after a window switch.
                let focused = optional_element(&context.app, "AXFocusedWindow")?
                    .ok_or_else(|| stale("editor lost its focused window"))?;
                if !observed.scope.owns_focus(&focused, guard)? {
                    return Err(stale("focus left the observed window"));
                }
                Ok(())
            };
            let names = tree::Names::new();
            let attrs = read_with_names(&names, &element, deadline)?;
            if matches!(action, IndexedAction::Select { .. })
                && node
                    .semantic_actions
                    .iter()
                    .any(|name| name == "select_text")
                && attrs.focused != Some(true)
            {
                return Err(stale("editor lost focus"));
            }
            validate_control(&node, &attrs, &capture, action)?;
            let name = cf_string(action.names().1);
            let selection = if let IndexedAction::Select { offset, length } = action {
                let content = node
                    .text
                    .as_ref()
                    .and_then(vocab::selectable_text)
                    .ok_or_else(|| unsupported("A complete unprotected editor is required"))?;
                let mut span = range(content, offset, length)?;
                // SAFETY: AXValue copies the matching CFRange during creation.
                let value =
                    unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&mut span).cast()) }
                        .ok_or_else(|| unsupported("Cannot encode selection"))?;
                Some((value, span))
            } else {
                None
            };
            stamp.verify(&element)?;
            if crate::process_generation(owner.pid) != Some(owner) {
                return Err(stale("control process identity changed"));
            }
            if !permissions::accessibility() {
                return Err(permissions::missing_permission_error(
                    permissions::Permission::Accessibility,
                ));
            }
            if selection.is_some() {
                // AX getters can change protection or focus during validation.
                check_editor()?;
            }
            if let Some(watch) = &watch {
                watch.baseline(guard)?;
                // A separate evidence getter can move the same retained
                // control or withdraw its action without changing its stamp.
                validate_control(
                    &node,
                    &read_with_names(&names, &element, deadline)?,
                    &capture,
                    action,
                )?;
                watch.before_press(context, guard, &observed, &element, &stamp)?;
            }
            begin_write(&writing, guard)?;
            if let Some((value, span)) = selection {
                element
                    .set_attribute(&name, &value)
                    .map_err(|_| unknown())?;
                // Some editors acknowledge the write before publishing
                // the range. Only the unchanged old range warrants a reread.
                let settle = deadline.min(Instant::now() + SELECTION_SETTLE);
                settle_selection(
                    &attrs,
                    (span.location, span.length),
                    settle,
                    deadline,
                    Instant::now,
                    || {
                        guard.ensure_wanted()?;
                        check_editor()?;
                        let after = read_with_names(&names, &element, deadline)?;
                        // A readback getter can switch windows while publishing the range.
                        check_editor()?;
                        guard.ensure_wanted()?;
                        Ok(after)
                    },
                    std::thread::sleep,
                )?;
                guard.confirm_effect();
                return Ok(ResultKind::Acknowledged(format!(
                    "Verified UTF-16 selection at offset {} with length {}.",
                    span.location, span.length
                )));
            }
            element.perform(&name).map_err(|_| unknown())?;
            sky_cua_platform::effect_trace::record(
                0,
                sky_cua_platform::effect_trace::Event::AxActionReturn,
            );
            if let Some(watch) = watch {
                return Ok(ResultKind::Effect(watch.verify(context, guard, &observed)));
            }
            Ok(ResultKind::Acknowledged(format!(
                "Accessibility acknowledged {}.",
                action.names().0
            )))
        };
        let result = if check.is_some() {
            self.inner.lanes.run_effect(target.pid, deadline, job).await
        } else {
            self.inner.lanes.run(target.pid, ACTION_WAIT, job).await
        };
        result.map_err(|error| {
            if sent.load(Ordering::SeqCst) {
                unknown()
            } else {
                error
            }
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use vocab::{RawAttrs, RawValue};

    #[test]
    fn composed_utf16_ranges_and_carets() {
        let text = "a😀e\u{301}\nz";
        for (start, length) in [(0, 0), (1, 2), (3, 2), (1, 6), (7, 0)] {
            let span = range(text, start, length).unwrap();
            assert_eq!(
                (span.location, span.length),
                (start as isize, length as isize)
            );
        }
        for (start, length) in [(1, 1), (2, 0), (4, 1), (3, 1), (7, 1), (u32::MAX, 1)] {
            assert!(range(text, start, length).is_err());
        }
        assert!(range("", 0, 0).is_ok());
    }

    fn attrs() -> RawAttrs {
        RawAttrs {
            role: Some("AXButton".into()),
            title: Some("Seven".into()),
            enabled: Some(true),
            position: Some((0., 0.)),
            size: Some((40., 20.)),
            actions: vec!["AXPress".into()],
            ..Default::default()
        }
    }

    fn validate(
        attrs: &RawAttrs,
        changed: &RawAttrs,
        action: IndexedAction,
    ) -> Result<(), BackendError> {
        let capture =
            serde_json::from_value(serde_json::json!({"backend":"screen_capture_kit"})).unwrap();
        let node = vocab::draft(attrs, None).into_node(0, None, "ref".into());
        validate_control(&node, changed, &capture, action)
    }

    #[test]
    fn reject_reuse_and_ambiguous_indices() {
        let node = vocab::draft(&attrs(), None).into_node(0, None, "ref".into());
        assert!(control(&[], 0).is_err());
        assert!(control(std::slice::from_ref(&node), 1).is_err());
        assert!(control(&[node.clone(), node], 0).is_err());
        let before = attrs();
        let press = IndexedAction::Press;
        assert!(validate(&before, &before, press).is_ok());
        for changed in [
            RawAttrs {
                enabled: Some(false),
                ..attrs()
            },
            RawAttrs {
                role: Some("AXMenuButton".into()),
                ..attrs()
            },
            RawAttrs {
                position: Some((2., 4.)),
                ..attrs()
            },
            RawAttrs {
                title: Some("%".into()),
                ..attrs()
            },
            RawAttrs {
                actions: vec!["AXRaise".into()],
                ..attrs()
            },
            RawAttrs {
                actions: vec!["AXPress".into(); 2],
                ..attrs()
            },
        ] {
            assert!(validate(&before, &changed, press).is_err());
        }
    }

    #[test]
    fn named_actions_require_both_exact_offers() {
        for name in [
            MacControlAction::ShowMenu,
            MacControlAction::Pick,
            MacControlAction::Increment,
            MacControlAction::Decrement,
        ] {
            let action = IndexedAction::Perform(name);
            let mut offered = attrs();
            offered.actions.push(action.names().1.into());
            assert!(validate(&offered, &offered, action).is_ok());
            assert!(validate(&offered, &attrs(), action).is_err());
            assert!(validate(&attrs(), &offered, action).is_err());
        }
    }

    #[test]
    fn selection_requires_complete_matching_editor_and_range() {
        let editor = RawAttrs {
            role: Some("AXTextArea".into()),
            value: Some(RawValue::Text("abc".into())),
            selected_text_range: Some((0, 0)),
            value_settable: Some(true),
            selection_settable: true,
            focused: Some(true),
            ..attrs()
        };
        let select = IndexedAction::Select {
            offset: 1,
            length: 0,
        };
        assert!(validate(&editor, &editor, select).is_ok());
        for changed in [
            RawAttrs {
                value: Some(RawValue::Text("abd".into())),
                ..editor.clone()
            },
            RawAttrs {
                selected_text_range: Some((1, 0)),
                ..editor.clone()
            },
        ] {
            assert!(validate(&editor, &changed, select).is_err());
        }
        for unavailable in [
            RawAttrs {
                subrole: Some("AXSecureTextField".into()),
                ..editor.clone()
            },
            RawAttrs {
                protection: crate::ProtectionState::Protected,
                ..editor.clone()
            },
            RawAttrs {
                protection: crate::ProtectionState::Unknown,
                ..editor.clone()
            },
            RawAttrs {
                number_of_characters: Some(9999),
                ..editor.clone()
            },
            RawAttrs {
                number_of_characters: Some(2),
                ..editor.clone()
            },
            RawAttrs {
                selected_text_range: Some((3, 1)),
                ..editor.clone()
            },
            RawAttrs {
                selection_settable: false,
                ..editor.clone()
            },
        ] {
            assert!(validate(&unavailable, &unavailable, select).is_err());
        }
    }

    fn editor_attrs(selected_text_range: Option<(isize, isize)>) -> RawAttrs {
        RawAttrs {
            role: Some("AXTextArea".into()),
            value: Some(RawValue::Text("a😀e\u{301}\nz".into())),
            number_of_characters: Some(7),
            selected_text_range,
            value_settable: Some(true),
            selection_settable: true,
            focused: Some(true),
            ..attrs()
        }
    }

    #[test]
    fn selection_settle_accepts_late_match_including_final_read_after_oversleep() {
        let before = editor_attrs(Some((0, 0)));
        let matched = editor_attrs(Some((1, 2)));
        let start = Instant::now();
        let settle = start + SELECTION_SETTLE;
        let deadline = start + ACTION_WAIT;

        let mut sleeps = 0;
        settle_selection(
            &before,
            (1, 2),
            settle,
            deadline,
            || start,
            || Ok(matched.clone()),
            |_| sleeps += 1,
        )
        .unwrap();
        assert_eq!(sleeps, 0);

        settle_selection(
            &before,
            (0, 0),
            settle,
            deadline,
            || start,
            || Ok(before.clone()),
            |_| panic!("same-range selection should not sleep"),
        )
        .unwrap();

        // Simulate macOS timer coalescing oversleeping each 10 ms poll to 40 ms
        // so the final sleep wakes past `settle` (before `deadline`) after the
        // editor publishes the requested range.
        let clock = std::cell::Cell::new(start);
        let mut reads = 0usize;
        let mut sleep_calls = 0usize;
        settle_selection(
            &before,
            (1, 2),
            settle,
            deadline,
            || clock.get(),
            || {
                reads += 1;
                if clock.get() >= settle {
                    Ok(matched.clone())
                } else {
                    Ok(before.clone())
                }
            },
            |delay| {
                assert!(delay <= SELECTION_POLL);
                sleep_calls += 1;
                clock.set(clock.get() + Duration::from_millis(40));
            },
        )
        .unwrap();
        assert!(clock.get() >= settle && clock.get() < deadline);
        assert_eq!(reads, sleep_calls + 1);
    }

    #[test]
    fn selection_settle_rejects_wrong_range_immediately_without_retrying() {
        let before = editor_attrs(Some((0, 0)));
        let start = Instant::now();
        let settle = start + SELECTION_SETTLE;
        let deadline = start + ACTION_WAIT;

        for wrong in [Some((3, 2)), Some((1, 4)), Some((3, 4)), None] {
            let err = settle_selection(
                &before,
                (1, 2),
                settle,
                deadline,
                || start,
                || Ok(editor_attrs(wrong)),
                |_| panic!("wrong range must not retry"),
            )
            .unwrap_err();
            assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
        }

        let clock = std::cell::Cell::new(start);
        let mut reads = 0usize;
        let err = settle_selection(
            &before,
            (1, 2),
            settle,
            deadline,
            || clock.get(),
            || {
                reads += 1;
                if reads < 3 {
                    Ok(before.clone())
                } else {
                    Ok(editor_attrs(Some((3, 4))))
                }
            },
            |delay| clock.set(clock.get() + delay),
        )
        .unwrap_err();
        assert_eq!(reads, 3);
        assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
    }

    #[test]
    fn selection_settle_fails_closed_on_timeout_deadline_or_editor_change() {
        let before = editor_attrs(Some((0, 0)));
        let matched = editor_attrs(Some((1, 2)));
        let start = Instant::now();
        let settle = start + SELECTION_SETTLE;
        let deadline = start + ACTION_WAIT;

        let clock = std::cell::Cell::new(start);
        let mut reads = 0usize;
        let mut sleeps = 0usize;
        let err = settle_selection(
            &before,
            (1, 2),
            settle,
            deadline,
            || clock.get(),
            || {
                reads += 1;
                Ok(before.clone())
            },
            |_| {
                sleeps += 1;
                clock.set(clock.get() + Duration::from_millis(120));
            },
        )
        .unwrap_err();
        assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
        assert!(clock.get() >= settle);
        assert_eq!(reads, sleeps + 1);

        let err = settle_selection(
            &before,
            (1, 2),
            settle,
            start,
            || start,
            || panic!("expired deadline must not read"),
            |_| panic!("expired deadline must not sleep"),
        )
        .unwrap_err();
        assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());

        let clock = std::cell::Cell::new(start);
        let err = settle_selection(
            &before,
            (1, 2),
            settle,
            deadline,
            || clock.get(),
            || {
                clock.set(deadline);
                Ok(matched.clone())
            },
            |_| panic!("expired deadline must not sleep"),
        )
        .unwrap_err();
        assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());

        for bad in [
            RawAttrs {
                selection_settable: false,
                ..matched.clone()
            },
            RawAttrs {
                number_of_characters: Some(6),
                ..matched.clone()
            },
            RawAttrs {
                value: Some(RawValue::Text("other".into())),
                ..matched.clone()
            },
            RawAttrs {
                protection: crate::ProtectionState::Protected,
                ..matched.clone()
            },
            RawAttrs {
                protection: crate::ProtectionState::Unknown,
                ..matched.clone()
            },
            RawAttrs {
                subrole: Some("AXSecureTextField".into()),
                ..matched.clone()
            },
            RawAttrs {
                role: Some("AXTextField".into()),
                ..matched.clone()
            },
        ] {
            let err = settle_selection(
                &before,
                (1, 2),
                settle,
                deadline,
                || start,
                || Ok(bad.clone()),
                |_| panic!("invalid post-write state must not retry"),
            )
            .unwrap_err();
            assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
        }
    }
}
