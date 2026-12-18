//! Verified background text operations. AppKit does not consult the inactive
//! menu bar for a posted Command-A. A menu press can also silently do nothing.
//! Never activate or replay after attempting a write.

mod edit;
mod selection;
mod typing;

pub(super) use typing::{field_selection, plain_field, typing_selection};

use std::ptr::NonNull;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2_application_services::{AXValue, AXValueType};
use objc2_core_foundation::{CFArray, CFNumber, CFRange, CFRetained, CFType};
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{ActionOutcome, ActionRequest, DiagnosticEntry};
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};

use super::element::{
    AxElement, AxErr, as_bool, as_elements_capped, as_range, as_string, cf_string, cf_strings,
};
use super::lane::{JobGuard, LaneContext};
use super::ownership::{Scope, native_editor_path, optional_element};
use super::target::stale;
use super::tree::ax_error;
use super::{AxRuntime, hosts_chromium_engine, unprotected_element, vocab};
use crate::keymap::{self, KeyTarget, Modifiers, vk};
use crate::types::MacWindow;
use crate::{input, permissions, windows};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Shortcut {
    SelectAll,
    DocumentStart,
    DocumentEnd,
    ControlA,
}

fn shortcut(keys: &[String]) -> Result<Option<Shortcut>, BackendError> {
    let chord = keymap::parse_chord(keys)?;
    let Some(KeyTarget::VirtualKey(key)) = chord.key else {
        return Ok(None);
    };
    let Modifiers {
        command,
        control,
        shift,
        option,
        function,
    } = chord.modifiers;
    Ok(match (key, command, control, shift || option || function) {
        (vk::ANSI_A, true, false, false) => Some(Shortcut::SelectAll),
        (vk::UP_ARROW, true, false, false) => Some(Shortcut::DocumentStart),
        (vk::DOWN_ARROW, true, false, false) => Some(Shortcut::DocumentEnd),
        (vk::ANSI_A, false, true, false) => Some(Shortcut::ControlA),
        _ => None,
    })
}

#[derive(Debug, Clone, PartialEq)]
pub(super) enum Snapshot {
    Foreground,
    Incomplete,
    ProtectionUnverified,
    Editor {
        process: ProcessGeneration,
        focus: AxElement,
        bindings: Bindings,
        selection: Selection,
    },
}

#[derive(Debug, Clone, Default, PartialEq)]
pub(super) struct Bindings {
    select_all: Binding,
    document_start: Binding,
    document_end: Binding,
    control: bool,
    capped: bool,
}

#[derive(Debug, Clone, Default, PartialEq)]
enum Binding {
    #[default]
    Missing,
    Enabled(AxElement, String),
    Blocked,
}

impl Binding {
    fn record(
        &mut self,
        element: AxElement,
        enabled: bool,
        identifier: Option<String>,
        expected: &str,
        title: Option<String>,
    ) {
        if enabled
            && identifier.as_deref() == Some(expected)
            && *self == Self::Missing
            && let Some(title) = title.filter(|s| !s.is_empty())
        {
            *self = Self::Enabled(element, title);
        } else {
            *self = Self::Blocked;
        }
    }

    fn allows(&self) -> Result<bool, BackendError> {
        match self {
            Self::Missing => Ok(false),
            Self::Blocked => Err(unsupported()),
            Self::Enabled(..) => Ok(true),
        }
    }
}

impl Bindings {
    fn allows(&self, key: Shortcut, stayed_foreground: bool) -> Result<bool, BackendError> {
        let allowed = match key {
            Shortcut::SelectAll => self.select_all.allows()?,
            Shortcut::DocumentStart => self.document_start.allows()?,
            Shortcut::DocumentEnd => self.document_end.allows()?,
            Shortcut::ControlA if self.control => return Err(unsupported()),
            Shortcut::ControlA => true,
        };
        // A bounded scan cannot authorize background input. Preserve
        // normal HID handling only in the already active editor.
        if self.capped && !stayed_foreground {
            return Err(unsupported());
        }
        Ok(!self.capped && allowed)
    }
}

fn unsupported() -> BackendError {
    BackendError::new(
        BackendErrorCode::ActionUnsupportedForEnvironment,
        "Cannot establish a unique enabled macOS text shortcut. No input sent.",
    )
}

fn unverified_protection() -> BackendError {
    BackendError::new(
        BackendErrorCode::ActionUnsupportedForEnvironment,
        "Cannot verify that the macOS editor is unprotected. No input sent.",
    )
}

fn unknown() -> BackendError {
    BackendError::new(
        BackendErrorCode::CuaActionOutcomeUnknown,
        "macOS shortcut dispatch began but its selection could not be verified. Observe before further input. Do not repeat.",
    )
}

fn integer(value: &CFType) -> Option<isize> {
    value.downcast_ref::<CFNumber>()?.as_i64()?.try_into().ok()
}

type Slot = Result<CFRetained<CFType>, AxErr>;

fn slot(values: &[Slot], index: usize) -> Result<Option<&CFType>, BackendError> {
    match values.get(index) {
        Some(Ok(value)) => Ok(Some(value)),
        Some(Err(error)) if error.is_unsupported() => Ok(None),
        Some(Err(error)) => Err(ax_error(*error, "shortcut attribute")),
        None => Err(unsupported()),
    }
}

// Read the whole menu, including disabled items and submenus. A partial
// search cannot establish uniqueness for background delivery.
fn bindings(app: &AxElement, guard: &JobGuard<'_>) -> Result<Bindings, BackendError> {
    let start = Instant::now();
    let bar = optional_element(app, "AXMenuBar")?.ok_or_else(unsupported)?;
    let names = cf_strings(&[
        "AXRole",
        "AXChildren",
        "AXEnabled",
        "AXMenuItemCmdChar",
        "AXMenuItemCmdModifiers",
        "AXMenuItemCmdVirtualKey",
        "AXIdentifier",
        "AXTitle",
        "AXMenuItemCmdGlyph",
    ]);
    let mut pending = vec![(bar, true)];
    let mut left = 512;
    let mut found = Bindings::default();
    while let Some((element, parent_enabled)) = pending.pop() {
        guard.ensure_wanted()?;
        if start.elapsed() >= Duration::from_millis(220) {
            found.capped = true;
            break;
        }
        let values = element
            .copy_multiple(&names)
            .map_err(|e| ax_error(e, "shortcut menu"))?;
        let get = |i| slot(&values, i);
        let role = get(0)?.and_then(as_string).ok_or_else(unsupported)?;
        let enabled = parent_enabled && get(2)?.and_then(as_bool) == Some(true);
        if let Some(children) = get(1)? {
            let count = children
                .downcast_ref::<CFArray>()
                .ok_or_else(unsupported)?
                .len();
            let (items, capped) = as_elements_capped(children, left);
            if capped {
                found.capped = true;
                break;
            }
            if items.len() != count {
                return Err(unsupported());
            }
            left -= count;
            pending.extend(items.into_iter().map(|child| (child, enabled)));
        } else if role == "AXMenuBar" || role == "AXMenuBarItem" {
            return Err(unsupported());
        }
        if role != "AXMenuItem" {
            continue;
        }
        let letter = get(3)?
            .map(|v| as_string(v).ok_or_else(unsupported))
            .transpose()?;
        let key = get(5)?
            .map(|v| integer(v).ok_or_else(unsupported))
            .transpose()?;
        let glyph = get(8)?
            .map(|v| integer(v).ok_or_else(unsupported))
            .transpose()?;
        let a = letter
            .as_deref()
            .is_some_and(|s| s.eq_ignore_ascii_case("a"));
        // Partial matches count as competitors. Require all three AppKit
        // attributes from the foreground reference to authorize a move.
        let matches = |character: &str, code: u16, menu_glyph: isize| {
            [
                letter.as_deref() == Some(character),
                key == Some(code as isize),
                glyph == Some(menu_glyph),
            ]
        };
        // The glyphs are HIToolbox kMenuUpArrowGlyph and kMenuDownArrowGlyph.
        let up = matches("\u{f700}", vk::UP_ARROW, 0x68);
        let down = matches("\u{f701}", vk::DOWN_ARROW, 0x6a);
        let arrow = up.contains(&true) || down.contains(&true);
        if !a && key != Some(0) && !arrow {
            continue;
        }
        let modifiers = get(4)?.and_then(integer).ok_or_else(unsupported)?;
        // AXMenuItem modifiers imply Command unless NoCommand (8) is set.
        if a || key == Some(0) {
            match modifiers {
                0 => found.select_all.record(
                    element.clone(),
                    enabled && a && key.is_none_or(|k| k == 0) && !arrow,
                    get(6)?.and_then(as_string),
                    "selectAll:",
                    get(7)?.and_then(as_string),
                ),
                12 => found.control = true,
                _ => (),
            }
        }
        for (parts, binding, action) in [
            (up, &mut found.document_start, "moveToBeginningOfDocument:"),
            (down, &mut found.document_end, "moveToEndOfDocument:"),
        ] {
            if modifiers == 0 && parts.contains(&true) {
                binding.record(
                    element.clone(),
                    enabled && parts == [true; 3],
                    get(6)?.and_then(as_string),
                    action,
                    get(7)?.and_then(as_string),
                );
            }
        }
    }
    Ok(found)
}

fn snapshot(
    context: &LaneContext,
    guard: &JobGuard<'_>,
    root: &AxElement,
) -> Result<Snapshot, BackendError> {
    if optional_element(&context.app, "AXFocusedWindow")?.as_ref() != Some(root) {
        return Ok(Snapshot::Foreground);
    }
    let Some(focus) = optional_element(&context.app, "AXFocusedUIElement")? else {
        return Ok(Snapshot::Foreground);
    };
    if !focused_text_area(&focus)? {
        return Ok(Snapshot::Foreground);
    }
    // Keep only the reason, never the editor or its selection. A missing
    // value does not establish whether the app protects this field unless
    // its attribute catalog omits the protection attribute cleanly.
    if !unprotected_element(&focus)? {
        return Ok(Snapshot::ProtectionUnverified);
    }
    // WebKit text areas expose AXTextArea inside an AXWebArea and omit
    // AXSelectedTextRanges; they never qualify for background native shortcuts,
    // so hand verified unprotected web editors (including deep DOM trees) back
    // to ordinary foreground input.
    match native_editor_path(&focus, root, guard) {
        Ok(true) => {}
        Ok(false) => return Ok(Snapshot::Foreground),
        Err(error) if error.code == BackendErrorCode::AccessibilityCoverageLimited.as_str() => {
            return Ok(Snapshot::Foreground);
        }
        Err(error) => return Err(error),
    }
    Ok(Snapshot::Editor {
        process: u32::try_from(context.pid)
            .ok()
            .and_then(process_generation)
            .ok_or_else(unsupported)?,
        selection: selection::read(&focus, true)?,
        focus,
        bindings: bindings(&context.app, guard)?,
    })
}

fn focused_text_area(focus: &AxElement) -> Result<bool, BackendError> {
    let attrs = focus
        .copy_multiple(&cf_strings(&[
            "AXRole",
            "AXSubrole",
            "AXEnabled",
            "AXFocused",
        ]))
        .map_err(|e| ax_error(e, "shortcut editor"))?;
    if slot(&attrs, 0)?.and_then(as_string).as_deref() != Some("AXTextArea") {
        return Ok(false);
    }
    if vocab::is_secure(slot(&attrs, 1)?.and_then(as_string).as_deref())
        || slot(&attrs, 2)?.is_some_and(|v| as_bool(v) != Some(true))
        || slot(&attrs, 3)?.and_then(as_bool) != Some(true)
    {
        return Err(unsupported());
    }
    Ok(true)
}

fn eligible(focus: &AxElement) -> Result<bool, BackendError> {
    if !focused_text_area(focus)? {
        return Ok(false);
    }
    check_protection(focus)?;
    Ok(true)
}

fn check_protection(focus: &AxElement) -> Result<(), BackendError> {
    unprotected_element(focus)?
        .then_some(())
        .ok_or_else(unverified_protection)
}

#[derive(Debug, Clone, PartialEq)]
pub(super) struct Selection {
    range: (isize, isize),
    length: isize,
    first_line: bool,
    confirmed_single: bool,
}

impl Selection {
    fn require_single(&self) -> Result<(), BackendError> {
        self.confirmed_single.then_some(()).ok_or_else(|| BackendError::new(
            BackendErrorCode::ActionUnsupportedForEnvironment,
            "The editor must report exactly one selection for background-only input. No input sent.",
        ))
    }

    fn check_insertion(&self, actual: &Self) -> Result<(), BackendError> {
        // Wrapping changes the line without changing the expected UTF-16 position.
        if actual.range != self.range || actual.length != self.length || !actual.confirmed_single {
            return Err(stale("editor selection changed"));
        }
        Ok(())
    }

    fn destination(&self, key: Shortcut) -> Option<((isize, isize), &'static str)> {
        match key {
            Shortcut::SelectAll => Some(((0, self.length), "Accessibility selected all text")),
            // The foreground command collapses any selection to the start.
            Shortcut::DocumentStart => Some((
                (0, 0),
                "Accessibility moved the caret to the document start",
            )),
            Shortcut::DocumentEnd if self.range.1 == 0 => Some((
                (self.length, 0),
                "Accessibility moved the caret to the document end",
            )),
            Shortcut::ControlA if self.first_line && self.range.1 == 0 => {
                Some(((0, 0), "Process Control+A moved the caret to the start"))
            }
            Shortcut::ControlA | Shortcut::DocumentEnd => None,
        }
    }

    fn verify(&self, after: &Self, destination: (isize, isize)) -> Result<(), BackendError> {
        if after.range == destination
            && after.length == self.length
            && after.confirmed_single == self.confirmed_single
        {
            Ok(())
        } else {
            Err(unknown())
        }
    }
}

fn check_permissions(status: permissions::PermissionStatus) -> Result<(), BackendError> {
    for permission in [
        permissions::Permission::Accessibility,
        permissions::Permission::PostEvent,
    ] {
        if !status.granted(permission) {
            return Err(permissions::missing_permission_error(permission));
        }
    }
    Ok(())
}

impl Snapshot {
    // Only reject a known failure here. Other snapshots must still pass
    // their own eligibility and recipient checks.
    fn require_unprotected(&self) -> Result<(), BackendError> {
        if matches!(self, Self::ProtectionUnverified) {
            return Err(unverified_protection());
        }
        Ok(())
    }

    pub(super) fn recheck(
        &self,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        root: &AxElement,
    ) -> Result<(), BackendError> {
        let Self::Editor { focus, process, .. } = self else {
            return Ok(());
        };
        let front = windows::front_process_pid().ok_or_else(unsupported)?;
        let current = snapshot(context, guard, root)?;
        current.require_unprotected()?;
        if current != *self {
            return Err(stale("shortcut focus, selection or binding changed"));
        }
        // The ordinary keyboard fallback can dispatch directly after this
        // check. Selection and menu getters may have changed the recipient
        // or its protection without changing the values they returned.
        check_recipient(context, guard, root, focus, *process, front)
    }
}

// AX getters can run app code and redirect the next event to another
// responder or another window, even while the target remains inactive.
fn check_recipient(
    context: &LaneContext,
    guard: &JobGuard<'_>,
    root: &AxElement,
    focus: &AxElement,
    process: ProcessGeneration,
    front: i32,
) -> Result<(), BackendError> {
    guard.ensure_wanted()?;
    // Reading the selection may have changed protection. Check it before
    // confirming the final recipient, since this getter can also run app code.
    check_protection(focus)?;
    if optional_element(&context.app, "AXFocusedWindow")?.as_ref() != Some(root)
        || optional_element(&context.app, "AXFocusedUIElement")?.as_ref() != Some(focus)
        || process_generation(process.pid) != Some(process)
        || windows::front_process_pid() != Some(front)
    {
        return Err(stale("editor or key window changed"));
    }
    Ok(())
}

pub(super) fn is_candidate(keys: &[String]) -> Result<bool, BackendError> {
    Ok(shortcut(keys)?.is_some())
}

impl AxRuntime {
    pub(super) async fn shortcut_snapshot(&self, window: &MacWindow, scope: &Scope) -> Snapshot {
        if hosts_chromium_engine(window) || scope.modal || scope.attached.is_some() || scope.blocked
        {
            return Snapshot::Foreground;
        }
        let root = scope.root.clone();
        self.inner
            .lanes
            .run(
                window.pid,
                Duration::from_millis(300),
                move |context, guard| snapshot(context, guard, &root),
            )
            .await
            .unwrap_or(Snapshot::Incomplete)
    }

    /// Only None permits the ordinary foreground path. No write can return None.
    pub async fn try_shortcut(
        &self,
        request: &ActionRequest,
        keys: &[String],
        strict: bool,
    ) -> Result<Option<ActionOutcome>, BackendError> {
        let Some(key) = shortcut(keys)? else {
            return Ok(None);
        };
        let Some(observed) = self.observation(request)? else {
            return Ok(None);
        };
        let pid = observed.window.pid;
        if request.resolved_focused_app.as_ref().and_then(|a| a.pid) != u32::try_from(pid).ok() {
            return Err(stale("shortcut PID changed"));
        }
        match observed.shortcut {
            Snapshot::Foreground => return Ok(None),
            Snapshot::Incomplete => return Err(unsupported()),
            Snapshot::ProtectionUnverified => return Err(unverified_protection()),
            Snapshot::Editor { ref selection, .. } if strict => selection.require_single()?,
            Snapshot::Editor { .. } => (),
        }
        let chord = keymap::parse_chord(keys)?;
        let dispatched = Arc::new(AtomicBool::new(false));
        let sent = Arc::clone(&dispatched);
        let ax = self.clone();
        let request = request.clone();
        let result = self
            .inner
            .lanes
            .run(pid, Duration::from_secs(2), move |context, guard| {
                let Snapshot::Editor {
                    ref focus,
                    ref bindings,
                    selection: ref before,
                    process,
                } = observed.shortcut
                else {
                    unreachable!()
                };
                let front = windows::front_process_pid().ok_or_else(unsupported)?;
                let target = cf_string("AXSelectedTextRange");
                observed
                    .shortcut
                    .recheck(context, guard, &observed.scope.root)?;
                if !bindings.allows(key, observed.window.focused && front == pid)?
                    || front == pid
                    || !focus
                        .is_settable(&target)
                        .map_err(|e| ax_error(e, "selection settability"))?
                {
                    return Ok(None);
                }
                let Some((destination, message)) = before.destination(key) else {
                    return Ok(None);
                };
                let mut range = CFRange::new(destination.0, destination.1);
                // SAFETY: AXValueCreate copies the matching CFRange during this call.
                let value =
                    unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&mut range).cast()) }
                        .ok_or_else(unsupported)?;
                let post = (key == Shortcut::ControlA)
                    .then(|| input::control_a(pid))
                    .transpose()?;
                if strict && !native_editor_path(focus, &observed.scope.root, guard)? {
                    return Ok(None);
                }
                check_permissions(permissions::status())?;
                input::check_keyboard()?;
                input::layout::prepare(&chord)?;
                if observed.validate(context, guard, Some(focus), None)? != Some(pid)
                    || optional_element(&context.app, "AXFocusedUIElement")?.as_ref() != Some(focus)
                    || !eligible(focus)?
                    || selection::read(focus, true)? != *before
                {
                    return Err(stale("shortcut recipient or selection changed"));
                }
                check_recipient(context, guard, &observed.scope.root, focus, process, front)?;
                ax.observation(&request)?
                    .ok_or_else(|| stale("shortcut observation expired"))?;
                if before.range == destination {
                    return Ok(Some(verified(
                        "Selection already at shortcut destination. No input sent.",
                    )));
                }
                // Publish before the final cancellation check. The lane closes
                // its receiver before our caller examines this flag on timeout.
                input::check_keyboard()?;
                guard.begin_write()?;
                sent.store(true, Ordering::SeqCst);
                guard.ensure_wanted()?;
                if let Some(post) = post {
                    post();
                    std::thread::sleep(Duration::from_millis(80));
                } else {
                    focus
                        .set_attribute(&target, &value)
                        .map_err(|_| unknown())?;
                }
                check_protection(focus)?;
                if optional_element(&context.app, "AXFocusedUIElement")?.as_ref() != Some(focus) {
                    return Err(unknown());
                }
                let after = selection::read(focus, true)?;
                before.verify(&after, destination)?;
                guard.confirm_effect();
                Ok(Some(verified(message)))
            })
            .await;
        match result {
            Err(_) if dispatched.load(Ordering::SeqCst) => Err(unknown()),
            other => other,
        }
    }
}

fn verified(message: &str) -> ActionOutcome {
    let mut outcome = super::actions::success(message.to_owned());
    outcome.diagnostics.push(DiagnosticEntry {
        code: "ShortcutEffectVerified".into(),
        message: message.into(),
        details: None,
    });
    outcome
}

#[cfg(test)]
mod tests {
    use super::*;
    use Shortcut::{ControlA, DocumentEnd, DocumentStart, SelectAll};

    #[test]
    fn protection_refusal_does_not_claim_the_field_is_protected() {
        let error = Snapshot::ProtectionUnverified
            .require_unprotected()
            .unwrap_err();
        assert_eq!(
            error.code,
            BackendErrorCode::ActionUnsupportedForEnvironment.as_str()
        );
        assert_eq!(
            error.message,
            "Cannot verify that the macOS editor is unprotected. No input sent."
        );
        assert_ne!(error.message, unsupported().message);
        assert_ne!(error.message, unknown().message);
    }

    #[test]
    fn protected_content_requires_a_real_boolean_or_an_unsupported_attribute() {
        use crate::element::cf_number;
        use crate::{protected_content_attribute, unprotected_content};
        use objc2_core_foundation::CFBoolean;

        assert_eq!(protected_content_attribute(), "AXContainsProtectedContent");
        assert!(unprotected_content(Err(AxErr::ATTRIBUTE_UNSUPPORTED)).unwrap());
        assert!(unprotected_content(Ok(CFBoolean::new(false))).unwrap());
        assert!(!unprotected_content(Ok(CFBoolean::new(true))).unwrap());
        assert!(!unprotected_content(Ok(&cf_string("false"))).unwrap());
        assert!(!unprotected_content(Ok(&cf_number(0.0))).unwrap());
        assert!(!unprotected_content(Err(AxErr::NO_VALUE)).unwrap());
        for (error, code) in [
            (AxErr::INVALID_ELEMENT, BackendErrorCode::SnapshotStale),
            (
                AxErr::CANNOT_COMPLETE,
                BackendErrorCode::DesktopRequestDeadlineExceeded,
            ),
            (AxErr::FAILURE, BackendErrorCode::AccessibilityUnavailable),
        ] {
            assert_eq!(
                unprotected_content(Err(error)).unwrap_err().code,
                code.as_str()
            );
        }
    }

    #[test]
    fn missing_protection_attribute_uses_attribute_catalog_and_secure_subrole() {
        use crate::{ProtectionState, protected_content_attribute, resolve_missing_protection};

        let webkit_catalog = vec![
            "AXRole".to_string(),
            "AXValue".to_string(),
            "AXSelectedTextRange".to_string(),
        ];
        assert_eq!(
            resolve_missing_protection(Ok(&webkit_catalog), false).unwrap(),
            ProtectionState::Unprotected
        );
        // Secure subrole is always Protected even when the catalog omits the flag.
        assert_eq!(
            resolve_missing_protection(Ok(&webkit_catalog), true).unwrap(),
            ProtectionState::Protected
        );
        // Listing AXContainsProtectedContent while returning NO_VALUE stays Unknown.
        let listed_catalog = vec![
            "AXRole".to_string(),
            protected_content_attribute().to_string(),
        ];
        assert_eq!(
            resolve_missing_protection(Ok(&listed_catalog), false).unwrap(),
            ProtectionState::Unknown
        );
        // Empty or suspicious catalog without AXRole stays Unknown.
        assert_eq!(
            resolve_missing_protection(Ok(&[]), false).unwrap(),
            ProtectionState::Unknown
        );
        assert_eq!(
            resolve_missing_protection(Ok(&["AXValue".to_string()]), false).unwrap(),
            ProtectionState::Unknown
        );
        // Non-fatal catalog error stays Unknown; fatal AX errors propagate.
        assert_eq!(
            resolve_missing_protection(Err(AxErr::FAILURE), false).unwrap(),
            ProtectionState::Unknown
        );
        assert_eq!(
            resolve_missing_protection(Err(AxErr::NO_VALUE), false).unwrap(),
            ProtectionState::Unknown
        );
        for (error, code) in [
            (AxErr::INVALID_ELEMENT, BackendErrorCode::SnapshotStale),
            (
                AxErr::CANNOT_COMPLETE,
                BackendErrorCode::DesktopRequestDeadlineExceeded,
            ),
        ] {
            assert_eq!(
                resolve_missing_protection(Err(error), false)
                    .unwrap_err()
                    .code,
                code.as_str()
            );
        }
    }

    #[test]
    fn only_exact_editing_chords_are_candidates() {
        let parse = |s: &str| shortcut(&[s.into()]).unwrap();
        assert_eq!(parse("Meta+a"), Some(SelectAll));
        assert_eq!(parse("Ctrl+A"), Some(ControlA));
        assert_eq!(parse("Command+ArrowDown"), Some(DocumentEnd));
        assert_eq!(parse("Command+ArrowUp"), Some(DocumentStart));
        for other in [
            "ctrl+down",
            "cmd+shift+down",
            "fn+cmd+down",
            "ctrl+up",
            "cmd+shift+up",
            "cmd+alt+up",
            "a",
            "shift+a",
            "cmd+alt+a",
            "ctrl+cmd+a",
            "cmd+j",
            "ctrl+tab",
            "fn+ctrl+a",
        ] {
            assert_eq!(parse(other), None);
        }
    }

    #[test]
    fn menu_identity_must_be_unique_enabled_and_standard() {
        let mut menu = Bindings::default();
        assert!(!menu.allows(SelectAll, false).unwrap());
        assert!(menu.allows(ControlA, false).unwrap());
        let add = |menu: &mut Bindings, enabled, action: &str| {
            menu.select_all.record(
                AxElement::application(123),
                enabled,
                Some(action.into()),
                "selectAll:",
                Some("Select All".into()),
            );
        };
        add(&mut menu, true, "selectAll:");
        assert!(menu.allows(SelectAll, false).unwrap());
        add(&mut menu, true, "selectAll:");
        assert!(menu.allows(SelectAll, false).is_err());
        for (enabled, action) in [(false, "selectAll:"), (true, "unrelated:")] {
            let mut menu = Bindings::default();
            add(&mut menu, enabled, action);
            assert!(menu.allows(SelectAll, false).is_err());
        }
        let mut capped = Bindings {
            capped: true,
            ..Default::default()
        };
        for key in [SelectAll, ControlA, DocumentStart, DocumentEnd] {
            assert!(capped.allows(key, false).is_err());
            assert!(!capped.allows(key, true).unwrap());
        }
        add(&mut capped, false, "selectAll:");
        assert!(capped.allows(SelectAll, true).is_err());
        menu.control = true;
        assert!(menu.allows(ControlA, false).is_err());
    }

    #[test]
    fn selection_is_verified_in_utf16_and_never_replayed_on_mismatch() {
        let mut before = Selection {
            range: (5, 0),
            length: "sky🌙text".encode_utf16().count() as isize,
            first_line: true,
            confirmed_single: true,
        };
        assert_eq!(before.destination(SelectAll).unwrap().0, (0, 9));
        assert_eq!(before.destination(ControlA).unwrap().0, (0, 0));
        let mut after = Selection {
            range: (0, 9),
            ..before
        };
        before.verify(&after, (0, 9)).unwrap();
        for range in [(0, 8), (5, 0), (0, 0)] {
            after.range = range;
            assert_eq!(
                before.verify(&after, (0, 9)).unwrap_err().code,
                "CuaActionOutcomeUnknown"
            );
        }
        before.first_line = false;
        let end = before.destination(DocumentEnd).unwrap().0;
        assert_eq!(end, (9, 0));
        assert!(before.verify(&after, end).is_err());
        after.range = end;
        before.verify(&after, end).unwrap();
        after.length += 1;
        assert!(before.verify(&after, end).is_err());
        assert!(before.destination(ControlA).is_none());
        before.first_line = true;
        before.range = (0, 2);
        assert!(before.destination(DocumentEnd).is_none());
        let start = before.destination(DocumentStart).unwrap().0;
        assert_eq!(start, (0, 0));
        // A selection that merely begins at the start has not collapsed.
        after.range = before.range;
        after.length = before.length;
        assert!(before.verify(&after, start).is_err());
        after.range = start;
        before.verify(&after, start).unwrap();
        assert!(before.destination(ControlA).is_none());
    }

    #[test]
    fn grant_loss_blocks_dispatch() {
        for (accessibility, post_event) in [(false, true), (true, false)] {
            let status = permissions::PermissionStatus {
                accessibility,
                screen_capture: true,
                post_event,
            };
            assert_eq!(
                check_permissions(status).unwrap_err().code,
                "PermissionRequired"
            );
        }
    }
}
