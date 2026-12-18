//! Strict input has no route into ordinary semantic or physical fallback.
//! In particular, ordinary text AXValue first tries to set AXFocused.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{ActionName, ActionOutcome, ActionRequest};

use super::element::{
    AxElement, AxErr, as_bool, as_f64, as_string, cf_number, cf_string, cf_strings,
};
use super::refs::AxRef;
use super::target::stale;
use super::tree::ax_error;
use super::{ACTION_WAIT, AxRuntime, actions};
use crate::permissions::{self, Permission};
use crate::windows;

mod scroll;

pub fn background_unavailable(reason: &str) -> BackendError {
    BackendError::new(BackendErrorCode::BackgroundOnlyUnavailable, reason)
}

fn eligible(
    accessibility: bool,
    action: &ActionName,
    button: Option<&str>,
) -> Result<(), BackendError> {
    if !accessibility {
        return Err(permissions::missing_permission_error(
            Permission::Accessibility,
        ));
    }
    if !matches!(
        action,
        ActionName::SetValue | ActionName::Scroll | ActionName::PressKey | ActionName::TypeText
    ) {
        return Err(background_unavailable(match action {
            ActionName::Click if button != Some("right") => {
                "Sky cannot verify a covered click through Accessibility"
            }
            ActionName::Click | ActionName::PerformSecondaryAction => {
                "Sky cannot verify a covered menu without activation notices"
            }
            ActionName::Drag => "Sky cannot verify a covered drop without activation notices",
            ActionName::Move => {
                "Sky cannot trigger hover in a covered window without physical pointer motion"
            }
            _ => "This action has no verified inactive-window route",
        }));
    }
    Ok(())
}

fn slider_read<T>(result: Result<T, AxErr>) -> Result<T, BackendError> {
    result.map_err(|error| {
        if error.is_unsupported() {
            background_unavailable("The slider does not expose a writable numeric value")
        } else {
            ax_error(error, "reading slider attributes")
        }
    })
}

impl AxRuntime {
    fn retained(&self, pid: i32, reference: Option<&str>) -> Result<AxElement, BackendError> {
        let reference = reference
            .and_then(AxRef::parse)
            .filter(|r| r.pid == pid)
            .ok_or_else(|| {
                background_unavailable("Expected a retained element of the observed window")
            })?;
        self.inner
            .refs
            .lock()
            .ok()
            .and_then(|refs| refs.get(&reference))
            .ok_or_else(|| stale("element reference expired"))
    }

    pub async fn background_action(
        &self,
        request: &ActionRequest,
    ) -> Result<ActionOutcome, BackendError> {
        eligible(
            permissions::status().accessibility,
            &request.action,
            request
                .arguments
                .get("mouse_button")
                .and_then(|b| b.as_str()),
        )?;
        let observed = self
            .observation(request)?
            .ok_or_else(|| stale("no window observation"))?;
        let pid = observed.window.pid;
        if observed.scope.attached.is_some()
            || observed.scope.modal
            || request.resolved_focused_app.as_ref().and_then(|a| a.pid) != u32::try_from(pid).ok()
        {
            return Err(background_unavailable(
                "An exact window without a dialog is required",
            ));
        }
        if request.action == ActionName::TypeText {
            let text = request
                .arguments
                .get("text")
                .and_then(serde_json::Value::as_str)
                .ok_or_else(|| {
                    background_unavailable("Expected plain text for the inactive editor")
                })?;
            return self.strict_insert(request, observed, text, false).await;
        }
        if request.action == ActionName::PressKey {
            let keys = sky_cua_macos_core::request::parse_keys(request)?;
            if let [key] = keys.as_slice()
                && key.len() == 1
            {
                return self.strict_insert(request, observed, key, true).await;
            }
            return match self.try_shortcut(request, &keys, true).await {
                Ok(Some(outcome)) => Ok(outcome),
                Ok(None) => Err(background_unavailable(
                    "The inactive editor and shortcut have no verified selection route",
                )),
                Err(e) if e.code == BackendErrorCode::ActionUnsupportedForEnvironment.as_str() => {
                    Err(background_unavailable(&e.message))
                }
                Err(e) => Err(e),
            };
        }
        if request.action == ActionName::Scroll {
            return self.strict_scroll(request, observed).await;
        }
        let unavailable =
            || background_unavailable("Expected a writable numeric slider in an inactive window");
        let node = request
            .resolved_element
            .as_ref()
            .filter(|n| n.role == "slider")
            .ok_or_else(unavailable)?;
        let range = node.numeric_value.as_ref().ok_or_else(unavailable)?;
        let number = request.arguments["value"]
            .as_str()
            .and_then(|v| v.trim().parse::<f64>().ok())
            .filter(|v| v.is_finite() && (range.minimum..=range.maximum).contains(v))
            .ok_or_else(|| {
                background_unavailable("Expected a finite value within the observed slider range")
            })?;
        let (current, minimum, maximum) = (range.current, range.minimum, range.maximum);
        let element = self.retained(pid, node.backend_ref.as_deref())?;
        let sent = Arc::new(AtomicBool::new(false));
        let writing = sent.clone();
        let result = self
            .inner
            .lanes
            .run(pid, ACTION_WAIT, move |context, guard| {
                let front = windows::front_process_pid()
                    .filter(|p| *p != pid)
                    .ok_or_else(unavailable)?;
                let attribute = cf_string("AXValue");
                if !slider_read(element.is_settable(&attribute))? {
                    return Err(unavailable());
                }
                let attrs = slider_read(element.copy_multiple(&cf_strings(&[
                    "AXRole",
                    "AXEnabled",
                    "AXValue",
                    "AXMinValue",
                    "AXMaxValue",
                ])))?;
                let get = |i: usize| {
                    let value = attrs.get(i).ok_or_else(unavailable)?;
                    slider_read(value.as_deref().map_err(|e| *e))
                };
                if as_string(get(0)?).as_deref() != Some("AXSlider")
                    || as_bool(get(1)?) != Some(true)
                    || as_f64(get(2)?) != Some(current)
                    || as_f64(get(3)?) != Some(minimum)
                    || as_f64(get(4)?) != Some(maximum)
                {
                    return Err(stale("slider changed since observation"));
                }
                observed.validate(context, guard, Some(&element), None)?;
                if windows::front_process_pid() != Some(front) {
                    return Err(unavailable());
                }
                if current == number {
                    return Ok(actions::success(
                        "Slider already at the requested value. Nothing sent.".into(),
                    ));
                }
                guard.begin_write()?;
                writing.store(true, Ordering::SeqCst);
                guard.ensure_wanted()?;
                if element
                    .set_attribute(&attribute, &cf_number(number))
                    .is_err()
                    || element
                        .copy_attribute(&attribute)
                        .ok()
                        .and_then(|v| as_f64(&v))
                        != Some(number)
                {
                    return Err(unknown());
                }
                guard.confirm_effect();
                Ok(actions::success(
                    "Verified the slider value through macOS Accessibility.".into(),
                ))
            })
            .await;
        match result {
            Err(_) if sent.load(Ordering::SeqCst) => Err(unknown()),
            other => other,
        }
    }
}

fn unknown() -> BackendError {
    BackendError::new(
        BackendErrorCode::CuaActionOutcomeUnknown,
        "Could not verify the slider after a possible write. Observe again before continuing.",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn background_only_preserves_stale_and_timeout_errors_before_writing() {
        for (error, code) in [
            (AxErr::INVALID_ELEMENT, "SnapshotStale"),
            (AxErr::CANNOT_COMPLETE, "DesktopRequestDeadlineExceeded"),
            (
                AxErr::ATTRIBUTE_UNSUPPORTED,
                "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
            ),
        ] {
            assert_eq!(slider_read::<bool>(Err(error)).unwrap_err().code, code);
        }
    }

    #[test]
    fn pointer_refusals_explain_the_missing_route() {
        for (action, button, reason) in [
            (ActionName::Click, None, "covered click"),
            (ActionName::Click, Some("right"), "covered menu"),
            (ActionName::PerformSecondaryAction, None, "covered menu"),
            (ActionName::Drag, None, "covered drop"),
            (ActionName::Move, None, "hover in a covered window"),
        ] {
            let error = eligible(true, &action, button).unwrap_err();
            assert_eq!(error.code, "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE");
            assert!(error.message.contains(reason));
        }
    }

    #[test]
    fn permission_precedes_strict_route_selection() {
        use ActionName::*;
        for action in [
            Click,
            Move,
            PressKey,
            TypeText,
            Drag,
            Scroll,
            PerformSecondaryAction,
            ActivateElement,
            FocusElement,
            SelectElement,
            ToggleElement,
            ExpandElement,
            CollapseElement,
            PerformAction,
            SetValue,
        ] {
            assert_eq!(
                eligible(false, &action, None).unwrap_err().code,
                "PermissionRequired"
            );
            if !matches!(action, SetValue | Scroll | PressKey | TypeText) {
                assert_eq!(
                    eligible(true, &action, None).unwrap_err().code,
                    "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE"
                );
            }
        }
        assert!(eligible(true, &SetValue, None).is_ok());
        assert!(eligible(true, &Scroll, None).is_ok());
        assert!(eligible(true, &PressKey, None).is_ok());
        assert!(eligible(true, &TypeText, None).is_ok());
    }
}
