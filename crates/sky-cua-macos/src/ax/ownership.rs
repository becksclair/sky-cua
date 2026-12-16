//! Map AX surfaces to server windows without assuming that the first window
//! in a process is its key window. AX objects stay private to the backend.

use std::collections::{HashMap, HashSet};
use std::time::Duration;

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use tokio::task::JoinSet;

use super::element::{
    AxElement, AxErr, as_element, as_elements_capped, as_point, as_size, as_string, cf_string,
    cf_strings,
};
use super::lane::{JobGuard, LaneContext};
use super::tree::{MAX_CHILDREN_PER_NODE, Names, ax_error};
use super::{AxRuntime, window};
use crate::types::MacWindow;
use crate::window_match::{AxWindowCandidate, WindowMatch, frame_matches, match_ax_window};
use crate::{permissions, windows};

#[derive(Debug, Clone)]
pub(crate) struct Attachment {
    pub surface: MacWindow,
    pub element: AxElement,
    parent: u32,
}

impl PartialEq for Attachment {
    fn eq(&self, other: &Self) -> bool {
        self.parent == other.parent
            && self.element == other.element
            && self.surface.window_id == other.surface.window_id
            && self.surface.bounds == other.surface.bounds
    }
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct Scope {
    pub root: AxElement,
    /// Only the active leaf can receive input. Keep all other verified
    /// surfaces for capture and for comparing the next inspection.
    pub attached: Option<Attachment>,
    inactive: Vec<Attachment>,
    pub modal: bool,
    pub blocked: bool,
}

#[derive(Default)]
pub(crate) struct Inventory {
    pub accessibility: bool,
    front_error: Option<BackendError>,
    pub rows: Vec<MacWindow>,
    pub scopes: HashMap<u32, Scope>,
}

impl Inventory {
    pub(crate) fn into_focused_window(self) -> Result<Option<MacWindow>, BackendError> {
        if !self.accessibility {
            return Err(permissions::missing_permission_error(
                permissions::Permission::Accessibility,
            ));
        }
        if let Some(error) = self.front_error {
            return Err(error);
        }
        Ok(self.rows.into_iter().find(|row| row.focused))
    }
}

#[derive(Default)]
pub(super) struct App {
    pub(super) scopes: HashMap<u32, Scope>,
    pub(super) failures: HashMap<u32, BackendError>,
    children: HashSet<u32>,
    pub(super) focus: Option<u32>,
}

fn uncertain() -> BackendError {
    BackendError::new(
        BackendErrorCode::AccessibilityCoverageLimited,
        "ambiguous macOS window or attached dialog ownership",
    )
}

pub(super) fn optional_attribute<T>(
    name: &str,
    value: Result<T, AxErr>,
) -> Result<Option<T>, BackendError> {
    match value {
        Ok(value) => Ok(Some(value)),
        Err(error) if error.is_unsupported() => Ok(None),
        Err(error) => Err(ax_error(error, name)),
    }
}

pub(super) fn optional_element(
    element: &AxElement,
    name: &str,
) -> Result<Option<AxElement>, BackendError> {
    Ok(optional_attribute(name, element.copy_attribute(&cf_string(name)))?.and_then(as_element))
}

/// A sheet control's AXWindow can be the document underneath. Require a
/// bounded parent path to the specific sheet or popover before acting.
pub(super) fn descends_from(
    element: &AxElement,
    root: &AxElement,
    guard: &JobGuard<'_>,
) -> Result<bool, BackendError> {
    Ok(find_ancestor(element, guard, |node| Ok((node == root).then_some(())))?.is_some())
}

/// WebKit text controls can report the same AX role and writable selection
/// as an AppKit editor. Require a complete native path to this exact root.
pub(super) fn native_editor_path(
    editor: &AxElement,
    root: &AxElement,
    guard: &JobGuard<'_>,
) -> Result<bool, BackendError> {
    Ok(find_ancestor(editor, guard, |node| {
        if node == root {
            return Ok(Some(true));
        }
        let role = optional_attribute("AXRole", node.copy_attribute(&cf_string("AXRole")))?
            .as_deref()
            .and_then(as_string);
        Ok(match role.as_deref() {
            None | Some("AXWebArea" | "AXWindow" | "AXApplication") => Some(false),
            Some(_) => None,
        })
    })? == Some(true))
}

fn find_ancestor<T>(
    element: &AxElement,
    guard: &JobGuard<'_>,
    identify: impl Fn(&AxElement) -> Result<Option<T>, BackendError>,
) -> Result<Option<T>, BackendError> {
    walk_parents(
        element.clone(),
        |node| {
            guard.ensure_wanted()?;
            identify(node)
        },
        |node| optional_element(node, "AXParent"),
    )
}

fn walk_parents<N: PartialEq, T>(
    mut node: N,
    identify: impl Fn(&N) -> Result<Option<T>, BackendError>,
    parent_of: impl Fn(&N) -> Result<Option<N>, BackendError>,
) -> Result<Option<T>, BackendError> {
    let max_depth = super::TreeBudget::default().max_depth;
    for depth in 0..=max_depth {
        if let Some(found) = identify(&node)? {
            return Ok(Some(found));
        }
        if depth == max_depth {
            break;
        }
        let Some(parent) = parent_of(&node)? else {
            return Ok(None);
        };
        if parent == node {
            break;
        }
        node = parent;
    }
    Err(BackendError::new(
        BackendErrorCode::AccessibilityCoverageLimited,
        format!("could not verify AXParent ancestry within {max_depth} steps"),
    ))
}

struct AttachmentSearch<'a> {
    windows: &'a [MacWindow],
    claimed: HashSet<u32>,
    incomplete: HashSet<u32>,
}

impl AttachmentSearch<'_> {
    fn has_unclaimed(&self) -> bool {
        self.claimed.len() < self.windows.len()
    }
}

// An AXPopover can be a child of its anchor button. Follow controls
// only while a server surface is missing from the AX window inventory.
// Stop at the next sheet or popover so it becomes the parent of its
// own attachments. Bound the total search per surface, including cycles.
fn direct_attachments(
    root: &AxElement,
    parent: u32,
    guard: &JobGuard<'_>,
    search: &mut AttachmentSearch<'_>,
) -> Result<Vec<Attachment>, BackendError> {
    let mut children = Vec::new();
    for name in ["AXChildren", "AXSheets"] {
        guard.ensure_wanted()?;
        match root.copy_attribute(&cf_string(name)) {
            Ok(values) => {
                let (items, capped) = as_elements_capped(&values, MAX_CHILDREN_PER_NODE);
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
    let direct = children.len();
    let budget = super::TreeBudget::default().max_elements;
    let batch = if search.has_unclaimed() {
        cf_strings(&["AXRole", "AXPosition", "AXSize", "AXChildren"])
    } else {
        cf_strings(&["AXRole", "AXPosition", "AXSize"])
    };
    let mut found = Vec::new();
    let mut index = 0;
    while let Some(child) = children.get(index).cloned() {
        if index >= direct && !search.has_unclaimed() {
            break;
        }
        index += 1;
        guard.ensure_wanted()?;
        let values = child
            .copy_multiple(&batch)
            .map_err(|error| ax_error(error, "AX child role"))?;
        let get = |i: usize| values.get(i).and_then(|v| v.as_ref().ok());
        if !matches!(
            get(0).and_then(|v| as_string(v)).as_deref(),
            Some("AXSheet" | "AXPopover")
        ) {
            if search.has_unclaimed()
                && let Some(descendants) = get(3)
            {
                let remaining = budget.saturating_sub(children.len());
                let (items, capped) =
                    as_elements_capped(descendants, remaining.min(MAX_CHILDREN_PER_NODE));
                if capped {
                    search.incomplete.insert(parent);
                }
                children.extend(items);
            }
            continue;
        }
        let candidate = AxWindowCandidate {
            title: None,
            position: get(1).and_then(|v| as_point(v)),
            size: get(2).and_then(|v| as_size(v)),
            minimized: false,
            main: false,
        };
        // Frame twins are unsafe to capture and must not reappear as
        // standalone documents just because their attachment failed.
        let matches: Vec<_> = search
            .windows
            .iter()
            .filter(|w| frame_matches(w, &candidate))
            .collect();
        search.claimed.extend(matches.iter().map(|w| w.window_id));
        let &[surface] = matches.as_slice() else {
            return Err(uncertain());
        };
        if !descends_from(&child, root, guard)? {
            return Err(uncertain());
        }
        found.push(Attachment {
            surface: surface.clone(),
            element: child,
            parent,
        });
    }
    Ok(found)
}

impl Scope {
    pub(super) fn attachments(&self) -> impl Iterator<Item = &Attachment> {
        self.attached.iter().chain(&self.inactive)
    }

    pub(super) fn owns_focus(
        &self,
        focused: &AxElement,
        guard: &JobGuard<'_>,
    ) -> Result<bool, BackendError> {
        if focused == &self.root {
            return Ok(true);
        }
        // A popover on a sheet can leave the sheet as AXFocusedWindow.
        if let Some(active) = &self.attached
            && self.attachments().any(|a| a.element == *focused)
        {
            return descends_from(&active.element, focused, guard);
        }
        Ok(false)
    }

    fn resolve_attachments(
        &mut self,
        owner: u32,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        search: &mut AttachmentSearch<'_>,
    ) -> Result<(), BackendError> {
        self.inactive = direct_attachments(&self.root, owner, guard, search)?;
        if self.inactive.is_empty() {
            return Ok(());
        }
        let mut seen = HashSet::from([owner]);
        let mut index = 0;
        while let Some(child) = self.inactive.get(index) {
            let id = child.surface.window_id;
            if !seen.insert(id) {
                return Err(uncertain());
            }
            let nested = direct_attachments(&child.element, id, guard, search)?;
            self.inactive.extend(nested);
            index += 1;
        }
        // AXChildren order can change without any ownership change.
        self.inactive.sort_by_key(|child| child.surface.window_id);
        let parents = self
            .inactive
            .iter()
            .map(|a| a.parent)
            .collect::<HashSet<_>>();
        let mut leaves = self
            .inactive
            .iter()
            .enumerate()
            .filter(|(_, child)| !parents.contains(&child.surface.window_id));
        let (first, _) = leaves.next().ok_or_else(uncertain)?;
        let active = if leaves.next().is_none() {
            Some(first)
        } else {
            // A missing or too-deep focus path blocks input without
            // discarding surfaces whose ownership was already verified.
            let focused = optional_element(&context.app, "AXFocusedUIElement")
                .and_then(|focus| {
                    let Some(focus) = focus else { return Ok(None) };
                    find_ancestor(&focus, guard, |node| {
                        Ok(self.inactive.iter().position(|a| a.element == *node))
                    })
                })
                .unwrap_or(None);
            guard.ensure_wanted()?;
            focused.filter(|i| !parents.contains(&self.inactive[*i].surface.window_id))
        };
        if let Some(index) = active {
            self.attached = Some(self.inactive.remove(index));
        }
        self.blocked |= self.attached.is_none();
        Ok(())
    }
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
                inactive: Vec::new(),
                modal,
                blocked,
            },
        );
    }

    // A bad attachment invalidates only its owner. Conflicting claims
    // invalidate both claimants, regardless of iteration order.
    let mut search = AttachmentSearch {
        windows,
        claimed: app.scopes.keys().copied().collect(),
        incomplete: HashSet::new(),
    };
    let mut owners = HashMap::new();
    for (&id, scope) in &mut app.scopes {
        if let Err(error) = scope.resolve_attachments(id, context, guard, &mut search) {
            guard.ensure_wanted()?;
            app.failures.insert(id, error);
        }
        for child in scope.attachments() {
            let child_id = child.surface.window_id;
            if let Some(other) = owners.insert(child_id, id) {
                app.failures.insert(other, uncertain());
                app.failures.insert(id, uncertain());
            }
        }
    }
    // A later sheet or sibling may account for the last server surface.
    // Only then can we tell whether a capped search could hide a popover.
    if search.has_unclaimed() {
        for id in search.incomplete {
            let owner = owners.get(&id).copied().unwrap_or(id);
            app.failures.entry(owner).or_insert_with(uncertain);
        }
    }
    for (child, owner) in owners {
        if app.scopes.contains_key(&child) {
            app.failures.insert(child, uncertain());
            app.failures.insert(owner, uncertain());
        }
    }
    // A distinct title can still prove an independent AXWindow in a frame tie.
    search.claimed.retain(|id| !app.scopes.contains_key(id));
    app.children = search.claimed;
    app.scopes.retain(|id, _| !app.failures.contains_key(id));
    for (&id, scope) in &app.scopes {
        if let Some(focused) = &focused
            && scope.owns_focus(focused, guard)?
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

    #[cfg(test)]
    pub(crate) async fn hold_preview_lane(&self, pid: i32, ms: u64) -> tokio::task::JoinHandle<()> {
        let lanes = self.inner.lanes.clone();
        let (tx, rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            let first = lanes
                .run(pid, Duration::from_millis(ms + 2000), move |_, _| {
                    tx.send(()).unwrap();
                    std::thread::sleep(Duration::from_millis(ms));
                    Ok(std::thread::current().id())
                })
                .await
                .unwrap();
            let next = lanes
                .run(pid, Duration::from_secs(2), |_, _| {
                    Ok(std::thread::current().id())
                })
                .await
                .unwrap();
            assert_eq!(first, next, "preview detached a busy action lane");
        });
        rx.await.unwrap();
        task
    }

    /// Inspect ownership without registering an observation. Refuse even a
    /// verified sheet or popover.
    pub(crate) async fn preview_root(
        &self,
        pid: i32,
        id: u32,
    ) -> Result<Option<AxElement>, BackendError> {
        self.inner
            .lanes
            .probe(pid, move |context, guard| {
                let rows = windows::candidates_for(Some(pid));
                if !rows
                    .iter()
                    .any(|w| w.window_id == id && windows::is_document(w))
                {
                    return Ok(None);
                }
                let mut app = inspect(context, guard, &rows)?;
                if let Some(error) = app.failures.remove(&id) {
                    return Err(error);
                }
                Ok(app
                    .scopes
                    .remove(&id)
                    .filter(|s| !s.modal && !s.blocked && s.attachments().next().is_none())
                    .map(|s| s.root))
            })
            .await
    }

    /// Probe each candidate process on its own lane, under one shared bound.
    /// Without AX, normal windows stay visible but focus remains unknown.
    pub(crate) async fn windows(&self) -> Inventory {
        let rows = windows::candidates();
        let front = windows::front_process_pid();
        let mut jobs = JoinSet::new();
        let accessibility = permissions::accessibility();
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
            match result {
                Ok((pid, Ok(app))) => {
                    if Some(pid) == front {
                        focus = app.focus;
                    }
                    inventory.scopes.extend(app.scopes);
                    children.extend(app.children);
                }
                Ok((pid, Err(error))) if Some(pid) == front => inventory.front_error = Some(error),
                _ => (),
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
        if front != windows::front_process_pid() {
            inventory.front_error = None;
            return inventory;
        }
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
    fn hit_ancestry_covers_the_entire_tree_budget_and_stops_at_its_limit() {
        let depth = crate::ax::TreeBudget::default().max_depth;
        let walk = |start| {
            walk_parents(
                start,
                |n| Ok((*n == 0).then_some(())),
                |n: &usize| Ok(n.checked_sub(1)),
            )
        };
        assert_eq!(walk(depth).unwrap(), Some(()));
        assert_eq!(
            walk(depth + 1).unwrap_err().code,
            "AccessibilityCoverageLimited"
        );
    }

    #[test]
    fn editor_ancestry_preserves_ax_read_errors() {
        for (error, code) in [
            (
                AxErr::CANNOT_COMPLETE,
                BackendErrorCode::DesktopRequestDeadlineExceeded,
            ),
            (AxErr::INVALID_ELEMENT, BackendErrorCode::SnapshotStale),
            (AxErr::FAILURE, BackendErrorCode::AccessibilityUnavailable),
        ] {
            let result = optional_attribute::<()>("AXRole", Err(error));
            assert_eq!(result.unwrap_err().code, code.as_str());
        }
        for error in [AxErr::NO_VALUE, AxErr::ATTRIBUTE_UNSUPPORTED] {
            assert_eq!(
                optional_attribute::<()>("AXRole", Err(error)).unwrap(),
                None
            );
        }
        assert_eq!(
            optional_attribute("AXRole", Ok("AXWebArea")).unwrap(),
            Some("AXWebArea")
        );
    }

    #[test]
    fn frontmost_observation_distinguishes_denied_accessibility_from_no_focus() {
        let error = Inventory::default().into_focused_window().unwrap_err();
        assert_eq!(error.code, "PermissionRequired");
        assert!(error.message.contains("Accessibility"));
        let inventory = |front_error| Inventory {
            accessibility: true,
            front_error,
            ..Inventory::default()
        };
        assert!(inventory(None).into_focused_window().unwrap().is_none());
        let error = inventory(Some(uncertain()))
            .into_focused_window()
            .unwrap_err();
        assert_eq!(error.code, "AccessibilityCoverageLimited");
    }
}
