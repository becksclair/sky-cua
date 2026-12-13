//! Bind an action to the exact window and transient surfaces in its observation.

use std::time::Duration;

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode, DiagnosticBuilder};
use sky_cua_platform::model::ActionRequest;

use super::element::AxElement;
use super::lane::{JobGuard, LaneContext};
use super::ownership::{Inventory, Scope, descends_from, inspect, optional_element};
use super::{AxRuntime, window};
use crate::types::MacWindow;
use crate::{permissions, windows};

#[derive(Debug, Clone)]
pub(super) struct Observation {
    snapshot: String,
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

impl AxRuntime {
    pub(crate) async fn remember(
        &self,
        snapshot: &str,
        window: &MacWindow,
        inventory: &Inventory,
        diagnostics: &mut DiagnosticBuilder,
    ) -> Option<MacWindow> {
        let Some(scope) = inventory.scopes.get(&window.window_id) else {
            if !inventory.accessibility {
                let error = missing_observation(false);
                diagnostics.push_code(error.code, error.message, None);
                return None;
            }
            diagnostics.push(
                BackendErrorCode::AccessibilityCoverageLimited,
                "macOS could not verify unique window and dialog ownership. Actions require a fresh observation.",
                Some(format!("window_id={}", window.window_id)),
            );
            return None;
        };
        let shortcut = self.shortcut_snapshot(window, scope).await;
        let mut recent = self.inner.observations.lock().ok()?;
        recent.push_back(Observation {
            snapshot: snapshot.to_owned(),
            window: window.clone(),
            scope: scope.clone(),
            shortcut,
        });
        if recent.len() > super::refs::READS_TOTAL {
            recent.pop_front();
        }
        scope.attached.as_ref().map(|child| child.surface.clone())
    }

    pub(super) fn observation(
        &self,
        request: &ActionRequest,
    ) -> Result<Option<Observation>, BackendError> {
        let Some(id) = crate::backend::focus::request_window_id(request) else {
            return Ok(None);
        };
        let observed = self
            .inner
            .observations
            .lock()
            .ok()
            .and_then(|recent| {
                recent
                    .iter()
                    .find(|o| {
                        Some(&o.snapshot) == request.snapshot_id.as_ref()
                            && o.window.window_id == id
                    })
                    .cloned()
            })
            .ok_or_else(|| missing_observation(permissions::status().accessibility))?;
        Ok(Some(observed))
    }

    /// Recheck the observed surface and return its PID only when it is
    /// the application's key window. Process clicks do not require key focus.
    pub(crate) async fn validate_action(
        &self,
        request: &ActionRequest,
        point: Option<(f64, f64)>,
        fallback_keys: Option<&[String]>,
    ) -> Result<Option<i32>, BackendError> {
        let Some(observed) = self.observation(request)? else {
            return Ok(None);
        };
        let target = request
            .resolved_element
            .as_ref()
            .and_then(|e| e.backend_ref.as_deref())
            .and_then(super::refs::AxRef::parse)
            .map(|reference| {
                self.inner
                    .refs
                    .lock()
                    .ok()
                    .and_then(|refs| refs.get(&reference))
                    .ok_or_else(|| stale("element reference expired"))
            })
            .transpose()?;
        let recheck_editor = fallback_keys
            .map(super::shortcut::is_candidate)
            .transpose()?
            .unwrap_or(false);
        self.inner
            .lanes
            .run(
                observed.window.pid,
                Duration::from_millis(500),
                move |context, guard| {
                    let recipient = observed.validate(context, guard, target.as_ref(), point)?;
                    // Activation can change first responder within the same window.
                    if recheck_editor {
                        observed
                            .shortcut
                            .recheck(context, guard, &observed.scope.root)?;
                    }
                    Ok(recipient)
                },
            )
            .await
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
        // Keyboard input follows the verified key window when a document
        // moves. Coordinates and dialog observations still pin their frames.
        let pin_frame = point.is_some() || self.scope.modal || self.scope.attached.is_some();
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
        let active = scope
            .attached
            .as_ref()
            .map_or(&scope.root, |child| &child.element);
        if let Some(target) = target
            && !descends_from(target, active, guard)?
        {
            return Err(blocked());
        }
        if let Some(child) = &scope.attached {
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
            if let Some((x, y)) = point {
                if !window::contains(&child.surface.bounds, (x, y)) {
                    return Err(blocked());
                }
                let hit = context
                    .app
                    .element_at_position(x, y)
                    .map_err(|error| super::tree::ax_error(error, "AX dialog hit test"))?;
                if !descends_from(&hit, active, guard)? {
                    return Err(blocked());
                }
            }
        }
        Ok((app.focus == Some(id)).then_some(pid))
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
