//! Map AX surfaces to server windows without assuming that the first window
//! in a process is its key window. AX objects stay private to the backend.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use tokio::task::JoinSet;

use super::element::{
    AxElement, as_element, as_elements_capped, as_point, as_size, as_string, cf_string, cf_strings,
};
use super::lane::{JobGuard, LaneContext};
use super::tree::{Names, ax_error};
use super::{AxRuntime, window};
use crate::types::MacWindow;
use crate::window_match::{AxWindowCandidate, WindowMatch, frame_matches, match_ax_window};
use crate::{permissions, windows};

#[derive(Debug, Clone)]
pub(crate) struct Attachment {
    pub surface: MacWindow,
    pub element: AxElement,
}

impl PartialEq for Attachment {
    fn eq(&self, other: &Self) -> bool {
        self.element == other.element
            && self.surface.window_id == other.surface.window_id
            && self.surface.bounds == other.surface.bounds
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Scope {
    pub root: AxElement,
    pub attached: Option<Attachment>,
    pub modal: bool,
    pub blocked: bool,
}

#[derive(Default)]
pub(crate) struct Inventory {
    pub accessibility: bool,
    pub rows: Vec<MacWindow>,
    pub scopes: HashMap<u32, Scope>,
}

impl Inventory {
    pub(crate) fn focused_window(&self) -> Result<Option<&MacWindow>, BackendError> {
        if !self.accessibility {
            return Err(permissions::missing_permission_error(
                permissions::Permission::Accessibility,
            ));
        }
        Ok(self.rows.iter().find(|row| row.focused))
    }
}

#[derive(Default)]
pub(super) struct App {
    pub(super) scopes: HashMap<u32, Scope>,
    children: HashSet<u32>,
    pub(super) focus: Option<u32>,
}

fn uncertain() -> BackendError {
    BackendError::new(
        BackendErrorCode::AccessibilityCoverageLimited,
        "ambiguous macOS window or attached dialog ownership",
    )
}

pub(super) fn optional_element(
    element: &AxElement,
    name: &str,
) -> Result<Option<AxElement>, BackendError> {
    match element.copy_attribute(&cf_string(name)) {
        Ok(value) => Ok(as_element(value)),
        Err(error) if error.is_unsupported() => Ok(None),
        Err(error) => Err(ax_error(error, name)),
    }
}

/// A sheet control's AXWindow can be the document underneath. Require a
/// bounded parent path to the specific sheet or popover before acting.
pub(super) fn descends_from(element: &AxElement, root: &AxElement, guard: &JobGuard<'_>) -> bool {
    let mut node = element.clone();
    for _ in 0..32 {
        if node == *root {
            return true;
        }
        if guard.is_abandoned() {
            return false;
        }
        let Ok(Some(parent)) = optional_element(&node, "AXParent") else {
            return false;
        };
        if parent == node {
            return false;
        }
        node = parent;
    }
    false
}

fn attached(
    root: &AxElement,
    windows: &[MacWindow],
    guard: &JobGuard<'_>,
) -> Result<Option<Attachment>, BackendError> {
    let mut children = Vec::new();
    for name in ["AXChildren", "AXSheets"] {
        guard.ensure_wanted()?;
        match root.copy_attribute(&cf_string(name)) {
            Ok(values) => {
                let (items, capped) = as_elements_capped(&values, 64);
                if capped {
                    return Err(uncertain());
                }
                for child in items {
                    if !children.contains(&child) {
                        children.push(child);
                    }
                }
            }
            Err(error) if error.is_unsupported() => (),
            Err(error) => return Err(ax_error(error, name)),
        }
    }
    let batch = cf_strings(&["AXRole", "AXPosition", "AXSize"]);
    let mut found = None;
    for child in children {
        guard.ensure_wanted()?;
        let values = child
            .copy_multiple(&batch)
            .map_err(|error| ax_error(error, "AX child role"))?;
        let get = |i: usize| values.get(i).and_then(|v| v.as_ref().ok());
        if !matches!(
            get(0).and_then(|v| as_string(v)).as_deref(),
            Some("AXSheet" | "AXPopover")
        ) {
            continue;
        }
        let candidate = AxWindowCandidate {
            title: None,
            position: get(1).and_then(|v| as_point(v)),
            size: get(2).and_then(|v| as_size(v)),
            minimized: false,
            main: false,
        };
        let mut matches = windows.iter().filter(|w| frame_matches(w, &candidate));
        let surface = matches.next().ok_or_else(uncertain)?;
        if matches.next().is_some() || found.is_some() || !descends_from(&child, root, guard) {
            return Err(uncertain());
        }
        found = Some(Attachment {
            surface: surface.clone(),
            element: child,
        });
    }
    Ok(found)
}

pub(super) fn inspect(
    context: &LaneContext,
    guard: &JobGuard<'_>,
    windows: &[MacWindow],
) -> Result<App, BackendError> {
    let candidates = window::candidates(context, guard, &Names::new())?;
    let focused = optional_element(&context.app, "AXFocusedWindow")?;
    let mut app = App::default();
    for row in windows {
        let WindowMatch::Exact(index) = match_ax_window(row, windows, &candidates.frames) else {
            continue;
        };
        let root = candidates.elements[index].clone();
        let modal = candidates.modal.contains(&root);
        let blocked = !candidates.modal.is_empty() && (!modal || candidates.modal.len() != 1);
        app.scopes.insert(
            row.window_id,
            Scope {
                root,
                attached: None,
                modal,
                blocked,
            },
        );
    }

    // Only unmatched server surfaces can be attachments. A second document
    // with an exact AX match must never be swallowed by a sheet's frame.
    let independent: HashSet<_> = app.scopes.keys().copied().collect();
    for (&id, scope) in &mut app.scopes {
        scope.attached = attached(&scope.root, windows, guard)?;
        if let Some(child) = &scope.attached {
            let child_id = child.surface.window_id;
            if independent.contains(&child_id) || !app.children.insert(child_id) {
                return Err(uncertain());
            }
        }
        if let Some(focused) = &focused
            && (focused == &scope.root
                || scope
                    .attached
                    .as_ref()
                    .is_some_and(|a| a.element == *focused))
            && app.focus.replace(id).is_some()
        {
            return Err(uncertain());
        }
    }
    Ok(app)
}

impl AxRuntime {
    async fn inspect_app(&self, pid: i32, rows: Vec<MacWindow>) -> Result<App, BackendError> {
        self.inner
            .lanes
            .run(pid, Duration::from_millis(300), move |context, guard| {
                inspect(context, guard, &rows)
            })
            .await
    }

    /// Probe each candidate process on its own lane, under one shared bound.
    /// Without AX, normal windows stay visible but focus remains unknown.
    pub(crate) async fn windows(&self) -> Inventory {
        let rows = windows::candidates();
        let front = windows::front_process_pid();
        let mut jobs = JoinSet::new();
        let accessibility = permissions::status().accessibility;
        if accessibility {
            let mut apps = HashMap::<_, Vec<_>>::new();
            for row in &rows {
                apps.entry(row.pid).or_default().push(row.clone());
            }
            for (pid, rows) in apps {
                let ax = self.clone();
                jobs.spawn(async move { (pid, ax.inspect_app(pid, rows).await) });
            }
        }
        let mut inventory = Inventory {
            accessibility,
            ..Inventory::default()
        };
        let mut children = HashSet::new();
        let mut focus = None;
        while let Some(result) = jobs.join_next().await {
            if let Ok((pid, Ok(app))) = result {
                if Some(pid) == front {
                    focus = app.focus;
                }
                inventory.scopes.extend(app.scopes);
                children.extend(app.children);
            }
        }
        inventory.rows = rows
            .into_iter()
            .filter(|w| {
                !children.contains(&w.window_id)
                    && (windows::is_document(w)
                        || (w.layer != 0 && inventory.scopes.contains_key(&w.window_id)))
            })
            .collect();
        let front = windows::front_process_pid();
        for row in &mut inventory.rows {
            row.focused = focus == Some(row.window_id) && Some(row.pid) == front;
        }
        inventory
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn frontmost_observation_distinguishes_denied_accessibility_from_no_focus() {
        let mut inventory = Inventory::default();
        let error = inventory.focused_window().unwrap_err();
        assert_eq!(error.code, "PermissionRequired");
        assert!(error.message.contains("Accessibility"));
        inventory.accessibility = true;
        assert!(inventory.focused_window().unwrap().is_none());
    }
}
