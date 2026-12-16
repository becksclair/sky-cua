//! Bind an action to the exact window and transient surfaces in its observation.

use std::time::{Duration, Instant};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode, DiagnosticBuilder};
use sky_cua_platform::model::{ActionRequest, ElementNode};

use super::element::{AxElement, as_string, cf_string};
use super::lane::{JobGuard, LaneContext};
use super::ownership::{Inventory, Scope, descends_from, inspect, optional_element};
use super::{AxRuntime, window};
use crate::types::MacWindow;
use crate::{permissions, windows};

#[derive(Debug, Clone)]
pub(super) struct Observation {
    snapshot: String,
    drag_identity: Option<windows::cross_drag::Identity>,
    pub(super) window: MacWindow,
    pub(super) scope: Scope,
    pub(super) shortcut: super::shortcut::Snapshot,
}

fn missing_observation(accessibility: bool) -> BackendError {
    if accessibility {
        stale("window observation is missing or expired")
    } else {
        permissions::missing_permission_error(permissions::Permission::Accessibility)
    }
}

pub(super) fn stale(reason: &str) -> BackendError {
    BackendError::new(
        BackendErrorCode::SnapshotStale,
        format!("macOS {reason}; observe again"),
    )
}

/// Retained only for the lifetime of a single keyboard operation.
#[derive(Debug, PartialEq)]
pub(crate) struct KeyboardRecipient {
    pub(crate) pid: i32,
    focus: AxElement,
}

impl KeyboardRecipient {
    fn read(
        context: &LaneContext,
        guard: &JobGuard<'_>,
        observed: Option<(&Scope, Option<&AxElement>)>,
    ) -> Result<Self, BackendError> {
        guard.ensure_wanted()?;
        let focus = optional_element(&context.app, "AXFocusedUIElement")?
            .ok_or_else(|| stale("no focused keyboard recipient"))?;
        if let Some((scope, target)) = observed {
            scope.check_recipient(&focus, target, guard)?;
        }
        let secure = match focus.copy_attribute(&cf_string("AXSubrole")) {
            Ok(value) => {
                let role = as_string(&value).ok_or_else(|| stale("invalid focused subrole"))?;
                super::vocab::is_secure(Some(&role))
            }
            Err(error) if error.is_unsupported() => false,
            Err(error) => return Err(super::tree::ax_error(error, "keyboard recipient")),
        };
        if secure || !super::unprotected_element(&focus)? {
            return Err(BackendError::new(
                BackendErrorCode::ActionUnsupportedForEnvironment,
                "Cannot verify that the keyboard recipient is unprotected.",
            ));
        }
        // Reading attributes can run app code and change the first responder.
        guard.ensure_wanted()?;
        if let Some((scope, _)) = observed {
            let window = optional_element(&context.app, "AXFocusedWindow")?
                .ok_or_else(|| stale("lost focused window"))?;
            if !scope.owns_focus(&window, guard)? {
                return Err(stale("keyboard focus left the observed window"));
            }
        }
        if optional_element(&context.app, "AXFocusedUIElement")?.as_ref() != Some(&focus) {
            return Err(stale("keyboard recipient changed during validation"));
        }
        Ok(Self {
            pid: context.pid,
            focus,
        })
    }
}

impl AxRuntime {
    pub(crate) async fn remember(
        &self,
        snapshot: &str,
        window: &MacWindow,
        inventory: &Inventory,
        diagnostics: &mut DiagnosticBuilder,
    ) -> Vec<MacWindow> {
        let Some(scope) = inventory.scopes.get(&window.window_id) else {
            if !inventory.accessibility {
                let error = missing_observation(false);
                diagnostics.push_code(error.code, error.message, None);
                return Vec::new();
            }
            diagnostics.push(
                BackendErrorCode::AccessibilityCoverageLimited,
                "macOS could not verify unique window and dialog ownership. Actions require a fresh observation.",
                Some(format!("window_id={}", window.window_id)),
            );
            return Vec::new();
        };
        let drag_identity = windows::cross_drag::Identity::capture(window);
        let shortcut = self.shortcut_snapshot(window, scope).await;
        let Ok(mut recent) = self.inner.observations.lock() else {
            return Vec::new();
        };
        recent.push_back(Observation {
            snapshot: snapshot.to_owned(),
            drag_identity,
            window: window.clone(),
            scope: scope.clone(),
            shortcut,
        });
        if recent.len() > super::refs::READS_TOTAL {
            recent.pop_front();
        }
        scope
            .attachments()
            .map(|child| child.surface.clone())
            .collect()
    }

    pub(super) fn observation(
        &self,
        request: &ActionRequest,
    ) -> Result<Option<Observation>, BackendError> {
        let Some(id) = crate::backend::focus::request_window_id(request) else {
            return Ok(None);
        };
        self.observed_window(request.snapshot_id.as_deref(), id)
            .map(Some)
    }

    fn observed_window(
        &self,
        snapshot: Option<&str>,
        id: u32,
    ) -> Result<Observation, BackendError> {
        let observed = self
            .inner
            .observations
            .lock()
            .ok()
            .and_then(|recent| {
                recent
                    .iter()
                    .find(|o| Some(o.snapshot.as_str()) == snapshot && o.window.window_id == id)
                    .cloned()
            })
            .ok_or_else(|| missing_observation(permissions::status().accessibility))?;
        Ok(observed)
    }

    pub(crate) fn chromium_snapshot(&self, snapshot: &str, id: u32) -> Result<bool, BackendError> {
        Ok(super::hosts_chromium_engine(
            &self.observed_window(Some(snapshot), id)?.window,
        ))
    }

    pub(crate) async fn drag_endpoint(
        &self,
        snapshot: &str,
        id: u32,
        at: (f64, f64),
    ) -> Result<windows::cross_drag::Identity, BackendError> {
        let observed = self.observed_window(Some(snapshot), id)?;
        if observed.scope.attached.is_some() || observed.scope.modal {
            return Err(blocked());
        }
        let identity = observed
            .drag_identity
            .clone()
            .ok_or_else(|| stale("missing drag identity"))?;
        self.inner
            .lanes
            .run(
                observed.window.pid,
                Duration::from_millis(500),
                move |context, guard| {
                    observed.validate(context, guard, None, Some(at))?;
                    if !window::receives_pointer(
                        guard,
                        &observed.scope,
                        &observed.window.bounds,
                        at,
                    )? {
                        return Err(stale("drag point is outside the observed AX window"));
                    }
                    Ok(identity)
                },
            )
            .await
    }

    pub(crate) async fn validate_activation(
        &self,
        snapshot: &str,
        id: u32,
    ) -> Result<(), BackendError> {
        let observed = self.observed_window(Some(snapshot), id)?;
        self.inner
            .lanes
            .run(
                observed.window.pid,
                Duration::from_millis(500),
                move |context, guard| observed.validate(context, guard, None, None).map(|_| ()),
            )
            .await
    }

    /// Recheck the observed surface and return its PID only when it is
    /// the application's key window. Process clicks do not require key focus.
    pub(crate) async fn validate_action(
        &self,
        request: &ActionRequest,
        point: Option<(f64, f64)>,
        drag_end: Option<(f64, f64)>,
        fallback_keys: Option<&[String]>,
    ) -> Result<Option<i32>, BackendError> {
        self.validate_surface(request, point, drag_end, fallback_keys, false)
            .await
            .map(|(pid, _)| pid)
    }

    pub(crate) async fn keyboard_recipient(
        &self,
        request: &ActionRequest,
        fallback_keys: Option<&[String]>,
    ) -> Result<KeyboardRecipient, BackendError> {
        let (_, focused) = self
            .validate_surface(request, None, None, fallback_keys, true)
            .await?;
        focused.ok_or_else(|| stale("window lost keyboard focus"))
    }

    // Keep ownership, menu and responder checks in one lane job with one deadline.
    async fn validate_surface(
        &self,
        request: &ActionRequest,
        point: Option<(f64, f64)>,
        drag_end: Option<(f64, f64)>,
        fallback_keys: Option<&[String]>,
        keyboard: bool,
    ) -> Result<(Option<i32>, Option<KeyboardRecipient>), BackendError> {
        let retained = |node: Option<&ElementNode>| {
            node.and_then(|e| e.backend_ref.as_deref())
                .and_then(super::refs::AxRef::parse)
                .map(|reference| {
                    self.inner
                        .refs
                        .lock()
                        .ok()
                        .and_then(|refs| refs.bound(&reference))
                        .ok_or_else(|| stale("element reference expired"))
                })
                .transpose()
        };
        let target = retained(request.resolved_element.as_ref())?;
        let destination = retained(request.resolved_target_element.as_ref())?;
        let Some(observed) = self.observation(request)? else {
            if target.is_some() || destination.is_some() {
                return Err(stale("missing window observation"));
            }
            if !keyboard {
                return Ok((None, None));
            }
            let pid =
                windows::front_process_pid().ok_or_else(|| stale("missing foreground process"))?;
            return self
                .inner
                .lanes
                .run(pid, Duration::from_millis(500), |context, guard| {
                    Ok((
                        Some(context.pid),
                        Some(KeyboardRecipient::read(context, guard, None)?),
                    ))
                })
                .await;
        };
        let recheck_editor = fallback_keys
            .map(super::shortcut::is_candidate)
            .transpose()?
            .unwrap_or(false);
        let check_path = [&target, &destination]
            .into_iter()
            .flatten()
            .any(|(_, stamp, _)| stamp.needs_path());
        let deadline = Instant::now() + Duration::from_millis(500);
        self.inner
            .lanes
            .run_validation(
                observed.window.pid,
                deadline,
                if check_path {
                    super::lane::DEADLINE_GRACE
                } else {
                    Duration::ZERO
                },
                move |context, guard| {
                    let recipient =
                        observed.validate(context, guard, target.as_ref().map(|t| &t.0), point)?;
                    for (bound, at) in [(target.as_ref(), point), (destination.as_ref(), drag_end)]
                    {
                        let Some((element, stamp, owner)) = bound else {
                            continue;
                        };
                        guard.ensure_wanted()?;
                        stamp.verify_until(element, deadline)?;
                        if super::process_generation(owner.pid) != Some(*owner) {
                            return Err(stale("process incarnation changed"));
                        }
                        if let Some((x, y)) = at {
                            guard.ensure_wanted()?;
                            // The process route can intentionally reach behind another
                            // app. Check the recipient inside this app at the old point.
                            let hit = context.app.element_at_position(x, y).map_err(|_| {
                                stale("cannot confirm the target at the observed point")
                            })?;
                            if !descends_from(&hit, element, guard)? {
                                return Err(stale(
                                    "another element now occupies the observed point",
                                ));
                            }
                        }
                    }
                    if let Some(end) = drag_end {
                        observed.check_dialog_point(context, guard, end)?;
                    }
                    // Activation can change first responder within the same window.
                    if recheck_editor {
                        observed
                            .shortcut
                            .recheck(context, guard, &observed.scope.root)?;
                    }
                    let focused = if keyboard && recipient.is_some() {
                        Some(KeyboardRecipient::read(
                            context,
                            guard,
                            Some((&observed.scope, target.as_ref().map(|t| &t.0))),
                        )?)
                    } else {
                        None
                    };
                    Ok((recipient, focused))
                },
            )
            .await
    }
}

impl Scope {
    fn check_recipient(
        &self,
        focus: &AxElement,
        target: Option<&AxElement>,
        guard: &JobGuard<'_>,
    ) -> Result<(), BackendError> {
        // A web editor can have dozens of AX parents. A window match is
        // sufficient only for a plain document, never a sheet or a named field.
        let belongs = if target.is_none()
            && !self.modal
            && self.attached.is_none()
            && let Some(window) = optional_element(focus, "AXWindow")?
        {
            window == self.root
        } else {
            descends_from(focus, target.unwrap_or_else(|| self.active()), guard)?
        };
        if !belongs {
            return Err(stale("keyboard focus left the observed target"));
        }
        Ok(())
    }

    fn active(&self) -> &AxElement {
        self.attached
            .as_ref()
            .map_or(&self.root, |child| &child.element)
    }
}

impl Observation {
    /// Run on the target process lane after queueing, before the first write.
    pub(super) fn validate(
        &self,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        target: Option<&AxElement>,
        point: Option<(f64, f64)>,
    ) -> Result<Option<i32>, BackendError> {
        let id = self.window.window_id;
        if context.pid != self.window.pid {
            return Err(stale("element belongs to another process"));
        }
        let pid = self.window.pid;
        let rows: Vec<_> = windows::candidates()
            .into_iter()
            .filter(|w| w.pid == pid)
            .collect();
        // The JS observation pins the whole window even for non-point actions.
        // Ordinary MCP keyboard input can follow a moved document.
        let pin_frame = guard.requires_snapshot_frame()
            || point.is_some()
            || self.scope.modal
            || self.scope.attached.is_some();
        if !rows
            .iter()
            .any(|w| w.window_id == id && (!pin_frame || w.bounds == self.window.bounds))
        {
            return Err(stale("window changed owner, moved or closed"));
        }
        let mut app = inspect(context, guard, &rows)?;
        if let Some(error) = app.failures.remove(&id) {
            return Err(
                if error.code == BackendErrorCode::AccessibilityCoverageLimited.as_str() {
                    stale("dialog ownership is ambiguous")
                } else {
                    error
                },
            );
        }
        let scope = app
            .scopes
            .get(&id)
            .ok_or_else(|| stale("window no longer has a unique AX match"))?;
        if *scope != self.scope {
            return Err(stale("window or dialog identity changed"));
        }
        if scope.blocked {
            return Err(blocked());
        }
        let active = scope.active();
        if let Some(target) = target
            && !descends_from(target, active, guard)?
        {
            return Err(blocked());
        }
        if scope.attached.is_some() || scope.modal {
            if app.focus != Some(id) {
                return Err(blocked());
            }
            if point.is_none() && target.is_none() {
                let focused =
                    optional_element(&context.app, "AXFocusedUIElement")?.ok_or_else(blocked)?;
                if !descends_from(&focused, active, guard)? {
                    return Err(blocked());
                }
            }
            if let Some(point) = point {
                self.check_dialog_point(context, guard, point)?;
            }
        }
        Ok((app.focus == Some(id)).then_some(pid))
    }

    fn check_dialog_point(
        &self,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        (x, y): (f64, f64),
    ) -> Result<(), BackendError> {
        let (surface, active) = match &self.scope.attached {
            Some(child) => (&child.surface, &child.element),
            None if self.scope.modal => (&self.window, &self.scope.root),
            None => return Ok(()),
        };
        if !window::contains(&surface.bounds, (x, y)) {
            return Err(blocked());
        }
        let hit = context
            .app
            .element_at_position(x, y)
            .map_err(|error| super::tree::ax_error(error, "AX dialog hit test"))?;
        if !descends_from(&hit, active, guard)? {
            return Err(blocked());
        }
        Ok(())
    }
}

fn blocked() -> BackendError {
    BackendError::new(
        BackendErrorCode::ActionRequiresPhysicalInput,
        "a macOS dialog blocks the requested control; observe and target the dialog",
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn denied_accessibility_requires_a_grant_instead_of_another_snapshot() {
        let denied = missing_observation(false);
        assert_eq!(denied.code, "PermissionRequired");
        assert!(denied.message.contains("Accessibility"));
        assert_eq!(missing_observation(true).code, "SnapshotStale");
    }
}
