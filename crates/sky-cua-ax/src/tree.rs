//! The budgeted tree walk. Runs on a lane thread only.

use std::collections::VecDeque;
use std::time::Instant;

use objc2_core_foundation::{CFArray, CFNumber, CFRetained, CFString, CFType};
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};

use super::element::{
    self, AxElement, AxErr, as_bool, as_elements_capped, as_f64, as_point, as_range, as_size,
    as_string, cf_string, cf_strings,
};
use super::identity::{RowMember, Stamp};
use super::refs::AxRef;
use super::vocab::{self, RawAttrs, RawValue};
use super::{AxTree, MacWindow, TreeBudget};
use crate::permissions::{self, Permission};

/// Same per-node child cap as the Windows UIA walker.
pub(crate) const MAX_CHILDREN_PER_NODE: usize = 250;
/// Upper bound on elements read (kept or pruned) per emitted element, so a
/// tree of uninformative wrappers cannot consume the whole deadline.
const READ_FACTOR: usize = 4;

/// The attributes fetched for every element in one batched round trip.
/// Order matters: `Slot` indexes into it.
///
/// Measured against Chromium (Brave), a batched read costs ~13 us per message
/// plus ~2.3 us per attribute, so attributes only a few roles use are read
/// in a second, role-gated batch (`text_detail`, `RANGE_DETAIL`,
/// `ROW_DETAIL`) instead of on every element.
const ATTRIBUTES: &[&str] = &[
    "AXRole",
    "AXSubrole",
    "AXTitle",
    "AXDescription",
    "AXValue",
    "AXIdentifier",
    "AXPosition",
    "AXSize",
    "AXEnabled",
    "AXFocused",
    "AXSelected",
    "AXExpanded",
    "AXChildren",
];

#[derive(Clone, Copy)]
enum Slot {
    Role,
    Subrole,
    Title,
    Description,
    Value,
    Identifier,
    Position,
    Size,
    Enabled,
    Focused,
    Selected,
    Expanded,
    Children,
}

fn text_detail() -> [&'static str; 5] {
    // Getters can move the selection. Read the live range last, after
    // requesting the array, and require both answers to agree.
    [
        "AXNumberOfCharacters",
        "AXPlaceholderValue",
        super::protected_content_attribute(),
        "AXSelectedTextRanges",
        "AXSelectedTextRange",
    ]
}

const RANGE_DETAIL: &[&str] = &["AXMinValue", "AXMaxValue"];
const ROW_DETAIL: &[&str] = &["AXDisclosing"];

const WINDOW_ATTRIBUTES: &[&str] = &[
    "AXTitle",
    "AXPosition",
    "AXSize",
    "AXMinimized",
    "AXMain",
    "AXModal",
];

/// Interned attribute names, built once per job.
pub(crate) struct Names {
    pub batch: CFRetained<CFArray<CFString>>,
    pub text_detail: CFRetained<CFArray<CFString>>,
    pub range_detail: CFRetained<CFArray<CFString>>,
    pub row_detail: CFRetained<CFArray<CFString>>,
    pub window_batch: CFRetained<CFArray<CFString>>,
    pub windows: CFRetained<CFString>,
    pub value: CFRetained<CFString>,
    pub focused: CFRetained<CFString>,
    pub selected: CFRetained<CFString>,
    terminal: bool,
}

impl Names {
    pub(crate) fn new() -> Self {
        Self {
            batch: cf_strings(ATTRIBUTES),
            text_detail: cf_strings(&text_detail()),
            range_detail: cf_strings(RANGE_DETAIL),
            row_detail: cf_strings(ROW_DETAIL),
            window_batch: cf_strings(WINDOW_ATTRIBUTES),
            windows: cf_string("AXWindows"),
            value: cf_string("AXValue"),
            focused: cf_string("AXFocused"),
            selected: cf_string("AXSelected"),
            terminal: false,
        }
    }

    pub(crate) fn for_window(window: &MacWindow) -> Self {
        Self {
            terminal: window.bundle_id.as_deref().is_some_and(|id| {
                id.eq_ignore_ascii_case("com.apple.Terminal")
                    || id.eq_ignore_ascii_case("com.googlecode.iterm2")
            }),
            ..Self::new()
        }
    }
}

/// Maps an AX error from a call that must succeed to the contract error.
pub(crate) fn ax_error(error: AxErr, what: &str) -> BackendError {
    if error == AxErr::API_DISABLED && !permissions::accessibility() {
        return permissions::missing_permission_error(Permission::Accessibility);
    }
    let code = if error.is_timeout() {
        BackendErrorCode::DesktopRequestDeadlineExceeded
    } else if error == AxErr::INVALID_ELEMENT {
        BackendErrorCode::SnapshotStale
    } else {
        BackendErrorCode::AccessibilityUnavailable
    };
    BackendError::new(code, format!("{what}: {error}"))
}

/// One element read during the walk.
struct Visited {
    element: AxElement,
    parent: Option<usize>,
    children: Vec<usize>,
    draft: vocab::NodeDraft,
    stamp: Stamp,
    attrs: Option<RawAttrs>,
}

/// Per-walk measurements, for diagnostics and live probes.
#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct WalkStats {
    /// The root is an ordinary window rather than a dialog or panel.
    pub standard_window: bool,
    /// Missing structure cannot confirm removal, but is not a traversal cap.
    pub incomplete: bool,
    pub identity_gap: bool,
    pub read: usize,
    pub round_trips: usize,
    pub web_areas: usize,
    /// `AXWebArea` elements with no children: the signature of a Chromium
    /// web view whose accessibility tree has not been built.
    pub empty_web_areas: usize,
    /// Informative descendants of web areas retained in the output.
    pub web_elements: usize,
    /// Enabled page buttons and links, and how many of them offer a press.
    pub web_controls: usize,
    pub web_pressable: usize,
}

pub(crate) struct WalkOutput {
    pub tree: AxTree,
    pub handles: Vec<AxElement>,
    pub(super) stamps: Vec<Stamp>,
    pub(super) attrs: Vec<RawAttrs>,
    pub stats: WalkStats,
}

/// Snapshots prune empty wrappers. Revisions must compare the exact
/// ordered children of each refreshed node, including those wrappers.
#[derive(Clone, Copy)]
pub(super) enum Output {
    Snapshot(u64),
    Sequence,
    Structure,
}

/// Breadth-first walk from `root` within `budget`, emitted in pre-order.
///
/// Breadth-first reading means a budget stop keeps the shallow structure of
/// the whole window (toolbars, sidebars, content panes) rather than one deep
/// branch; the in-memory pre-order pass afterwards yields the contract's
/// flat parent-before-child order.
pub(crate) fn walk(
    names: &Names,
    root: &AxElement,
    pid: i32,
    output: Output,
    deadline: Instant,
    budget: TreeBudget,
    attachments: Option<&[AxElement]>,
) -> Result<WalkOutput, BackendError> {
    let mut visited: Vec<Visited> = Vec::new();
    let mut queue = VecDeque::from([(root.clone(), None::<usize>, 0, false, None)]);
    let read_cap = budget.max_elements.saturating_mul(READ_FACTOR);
    let mut kept = 0usize;
    let mut truncated = false;
    let mut timed_out = false;
    let mut stats = WalkStats::default();

    while let Some((element, parent, depth, in_web_area, mut window_frame)) = queue.pop_front() {
        if kept >= budget.max_elements || visited.len() >= read_cap {
            truncated = true;
            break;
        }
        if Instant::now() >= deadline {
            timed_out = true;
            break;
        }
        let read = read_element(names, &element, deadline, &mut stats);
        let (attrs, children, children_capped) = match read {
            Ok(read) => read,
            Err(error) if error.is_timeout() => {
                timed_out = true;
                break;
            }
            Err(error) if error == AxErr::API_DISABLED => {
                return Err(ax_error(
                    error,
                    "Accessibility was disabled during the walk",
                ));
            }
            Err(error) if parent.is_none() => {
                return Err(ax_error(error, "failed to read the AX window element"));
            }
            // The element vanished between listing and reading.
            Err(_) => {
                stats.incomplete = true;
                continue;
            }
        };
        // The AX walk can discover a new or replaced surface after the
        // capture filter was chosen. Keep the rest of the document, but
        // don't issue controls or backend references for that subtree.
        let attached = matches!(attrs.role.as_deref(), Some("AXSheet" | "AXPopover"));
        if attached && attachments.is_some_and(|known| !known.contains(&element)) {
            truncated = true;
            continue;
        }
        if children_capped {
            truncated = true;
        }
        // Visibility is relative to the containing surface. An attached
        // popover or open menu can put controls outside the document frame.
        if parent.is_none() || attached {
            window_frame = vocab::desktop_frame(&attrs);
        } else if attrs.role.as_deref() == Some("AXMenu")
            && let Some(menu_frame) = vocab::desktop_frame(&attrs)
        {
            window_frame = Some(menu_frame);
        }
        if parent.is_none() {
            stats.standard_window = attrs.subrole.as_deref() == Some("AXStandardWindow");
        }
        let is_web_area = attrs.role.as_deref() == Some("AXWebArea");
        if is_web_area {
            stats.web_areas += 1;
            stats.empty_web_areas += usize::from(children.is_empty());
        }
        let draft = vocab::draft(&attrs, window_frame);
        let informative = parent.is_none() || draft.is_informative();
        if informative || matches!(output, Output::Structure) {
            kept += 1;
        }
        if informative {
            stats.web_elements += usize::from(in_web_area);
            if in_web_area
                && attrs.enabled != Some(false)
                && matches!(attrs.role.as_deref(), Some("AXButton" | "AXLink"))
            {
                stats.web_controls += 1;
                stats.web_pressable += usize::from(
                    draft
                        .semantic_actions
                        .iter()
                        .any(|action| action == "click"),
                );
            }
        }
        let index = visited.len();
        if let Some(parent) = parent {
            visited[parent].children.push(index);
        }
        visited.push(Visited {
            element,
            parent,
            children: Vec::new(),
            stamp: Stamp::from_attrs(&attrs),
            draft,
            attrs: matches!(output, Output::Sequence).then_some(attrs),
        });
        if !children.is_empty() {
            if depth + 1 > budget.max_depth {
                truncated = true;
            } else {
                for child in children {
                    queue.push_back((
                        child,
                        Some(index),
                        depth + 1,
                        in_web_area || is_web_area,
                        window_frame,
                    ));
                }
            }
        }
    }
    if visited.is_empty() {
        return Err(BackendError::new(
            BackendErrorCode::DesktopRequestDeadlineExceeded,
            format!(
                "the {} ms Accessibility budget expired before pid {pid} returned its window element",
                budget.deadline.as_millis()
            ),
        ));
    }
    if !queue.is_empty() && !timed_out {
        truncated = true;
    }

    if matches!(output, Output::Snapshot(_) | Output::Sequence)
        && !truncated
        && !timed_out
        && !stats.incomplete
        && !stats.identity_gap
    {
        bind_identified_rows(&mut visited);
    }
    let (elements, handles, stamps, attrs) =
        emit_pre_order(visited, pid, output, budget.max_elements);
    Ok(WalkOutput {
        tree: AxTree {
            elements,
            truncated,
            timed_out,
            web_gap: None,
        },
        handles,
        stamps,
        attrs,
        stats,
    })
}

// Retain a bounded, complete subtree for a direct row action. Strip
// descendant paths so the evidence never owns nested observations.
fn row_members(nodes: &[Visited], row: usize) -> Option<Vec<RowMember>> {
    let mut members = Vec::new();
    let mut pending = vec![row];
    while let Some(index) = pending.pop() {
        let node = &nodes[index];
        if members.len() + pending.len() + node.children.len() >= 32
            || members.iter().any(|m: &RowMember| m.handle == node.element)
        {
            return None;
        }
        pending.extend(&node.children);
        members.push(RowMember {
            handle: node.element.clone(),
            stamp: node.stamp.bare(),
            children: node
                .children
                .iter()
                .map(|&i| nodes[i].element.clone())
                .collect(),
        });
    }
    Some(members)
}

// Record unpruned ancestry only for one-shot writes. Walking backwards
// keeps ancestors free of nested paths and bounds retained data per target.
fn bind_identified_rows(nodes: &mut [Visited]) {
    if !nodes.iter().any(|n| n.stamp.is_row()) {
        return;
    }
    let unique = |nodes: &[Visited], row: usize| {
        let Some(parent) = nodes[row].parent else {
            return false;
        };
        let siblings = &nodes[parent].children;
        siblings.len() <= 32
            && siblings.iter().all(|&j| {
                j == row
                    || (nodes[j].element != nodes[row].element
                        && !nodes[row].stamp.conflicts_with(&nodes[j].stamp))
            })
    };
    'targets: for i in (1..nodes.len()).rev() {
        let mut path = Vec::new();
        let mut parent = nodes[i].parent;
        let mut identified = nodes[i].stamp.is_row();
        if identified && (!nodes[i].stamp.labeled_row() || !unique(nodes, i)) {
            continue;
        }
        while let Some(p) = parent {
            let node = &nodes[p];
            if path.len() == 8 || node.children.len() > 32 {
                continue 'targets;
            }
            if !node.stamp.reusable() {
                if !node.stamp.labeled_row() || node.stamp.row_id().is_none() || !unique(nodes, p) {
                    continue 'targets;
                }
                identified = true;
            }
            path.push((node.element.clone(), node.stamp.clone()));
            parent = node.parent;
        }
        if identified {
            if nodes[i].stamp.is_row() {
                let Some(members) = row_members(nodes, i) else {
                    continue;
                };
                nodes[i].stamp.row = Some(members.into());
            }
            path.reverse();
            nodes[i].stamp.bind_path(path);
        }
    }
}

fn emit_pre_order(
    mut visited: Vec<Visited>,
    pid: i32,
    output: Output,
    max_elements: usize,
) -> (
    Vec<sky_cua_platform::model::ElementNode>,
    Vec<AxElement>,
    Vec<Stamp>,
    Vec<RawAttrs>,
) {
    let mut elements = Vec::new();
    let mut handles = Vec::new();
    let mut stamps = Vec::new();
    let mut attrs = Vec::new();
    // Carry row/cell ancestry even through wrappers omitted from the output.
    let mut stack = vec![(0usize, None, false)];
    while let Some((index, parent_out, virtualized_parent)) = stack.pop() {
        let node = &mut visited[index];
        node.stamp.virtualized_parent = virtualized_parent;
        let unstable = !node.stamp.reusable();
        let keep = matches!(output, Output::Structure)
            || node.parent.is_none()
            || node.draft.is_informative();
        let child_parent = if keep && elements.len() < max_elements {
            let out = elements.len();
            let draft = std::mem::replace(&mut node.draft, empty_draft());
            let reference = match output {
                Output::Snapshot(generation) => AxRef {
                    pid,
                    generation,
                    index: out,
                }
                .format(),
                Output::Sequence => AxRef {
                    pid,
                    generation: 0,
                    index: out,
                }
                .format(),
                Output::Structure => String::new(),
            };
            elements.push(draft.into_node(out, parent_out, reference));
            handles.push(node.element.clone());
            stamps.push(std::mem::take(&mut node.stamp));
            if let Some(raw) = node.attrs.take() {
                attrs.push(raw);
            }
            Some(out)
        } else if keep {
            // Over the emission cap: drop this subtree.
            continue;
        } else {
            parent_out
        };
        for &child in node.children.iter().rev() {
            stack.push((child, child_parent, unstable));
        }
    }
    (elements, handles, stamps, attrs)
}

fn empty_draft() -> vocab::NodeDraft {
    vocab::NodeDraft {
        role: String::new(),
        name: None,
        description: None,
        value: None,
        text: None,
        numeric_value: None,
        supports_editable_text: false,
        state_flags: Vec::new(),
        semantic_actions: Vec::new(),
        frame: None,
    }
}

/// Reads one element: one batched attribute round trip, one for its action
/// names, and settability probes only where they decide an advertised
/// action. Returns its attributes, its first [`MAX_CHILDREN_PER_NODE`]
/// children, and whether children past that cap were dropped.
///
/// One element costs up to six round trips, so `deadline` is checked before
/// each follow-up one and reported as a timeout. The walk then overruns its
/// deadline by at most one message, which is what the lane's
/// `DEADLINE_GRACE` allows for; without the check a slow application could
/// hold the lane past the caller's wait and lose the partial tree.
pub(super) fn read_element(
    names: &Names,
    element: &AxElement,
    deadline: Instant,
    stats: &mut WalkStats,
) -> Result<(RawAttrs, Vec<AxElement>, bool), AxErr> {
    stats.read += 1;
    stats.round_trips += 1;
    let values = element.copy_multiple(&names.batch)?;
    let slot = |slot: Slot| -> Option<&CFRetained<CFType>> {
        values
            .get(slot as usize)
            .and_then(|value| value.as_ref().ok())
    };
    // A dead or hung element reports the error in every slot.
    if let Some(Err(error)) = values.get(Slot::Role as usize)
        && (*error == AxErr::INVALID_ELEMENT || error.is_timeout())
    {
        return Err(*error);
    }
    let text = |slot_id: Slot| slot(slot_id).and_then(|value| as_string(value));
    let flag = |slot_id: Slot| slot(slot_id).and_then(|value| as_bool(value));
    let value = slot(Slot::Value).and_then(|value| {
        as_string(value)
            .map(RawValue::Text)
            .or_else(|| element::is_number(value).then(|| as_f64(value).map(RawValue::Number))?)
    });
    let mut attrs = RawAttrs {
        role: text(Slot::Role),
        subrole: text(Slot::Subrole),
        title: text(Slot::Title),
        description: text(Slot::Description),
        value,
        identifier: text(Slot::Identifier),
        position: slot(Slot::Position).and_then(|value| as_point(value)),
        size: slot(Slot::Size).and_then(|value| as_size(value)),
        enabled: flag(Slot::Enabled),
        focused: flag(Slot::Focused),
        selected: flag(Slot::Selected),
        expanded: flag(Slot::Expanded),
        ..RawAttrs::default()
    };
    // AppKit can fail AXIdentifier on a sibling NSTextView. Only rows
    // compete for a row ID. A failed read on a peer row still bars a write.
    let unreadable = |slot: Slot| match values.get(slot as usize) {
        Some(Ok(value)) => value.downcast_ref::<CFString>().is_none(),
        Some(Err(error)) => !error.is_unsupported(),
        None => true,
    };
    stats.identity_gap |= match attrs.role.as_deref() {
        Some("AXRow") => [
            Slot::Identifier,
            Slot::Title,
            Slot::Description,
            Slot::Subrole,
        ]
        .into_iter()
        .any(unreadable),
        Some("AXList") => unreadable(Slot::Subrole),
        _ => false,
    };
    let (children, children_capped) = match values.get(Slot::Children as usize) {
        Some(Ok(value)) => as_elements_capped(value, MAX_CHILDREN_PER_NODE),
        Some(Err(AxErr::ATTRIBUTE_UNSUPPORTED | AxErr::NO_VALUE)) => (Vec::new(), false),
        Some(Err(error)) if error.is_timeout() || *error == AxErr::API_DISABLED => {
            return Err(*error);
        }
        _ => {
            stats.incomplete = true;
            (Vec::new(), false)
        }
    };
    stats.incomplete |=
        attrs.role.is_none() || (children_capped && children.len() < MAX_CHILDREN_PER_NODE);
    let children_capped = children_capped && children.len() == MAX_CHILDREN_PER_NODE;

    // Holds even if this read could not establish what the element is.
    if super::protected::was_secure(element) {
        attrs.protection = crate::ProtectionState::Protected;
    }
    let role = attrs.role.clone().unwrap_or_default();
    match vocab::value_kind(&role, attrs.subrole.as_deref()) {
        vocab::ValueKind::Text => {
            let detail = read_detail(element, &names.text_detail, deadline, stats)?;
            attrs.number_of_characters = detail.character_count();
            let selection = detail.selection(attrs.value.as_ref());
            attrs.selected_text_range = selection
                .filter(|s| s.listed != Listed::NoValue)
                .map(|s| s.primary);
            attrs.placeholder = detail.get(1).and_then(as_string);
            attrs.protection = if attrs.protection == crate::ProtectionState::Protected
                || vocab::is_secure(attrs.subrole.as_deref())
            {
                crate::ProtectionState::Protected
            } else if unreadable(Slot::Subrole) {
                crate::ProtectionState::Unknown
            } else {
                match detail.text_protection()? {
                    TextProtection::Resolved(state) => state,
                    TextProtection::MissingFlag => {
                        within(deadline)?;
                        stats.round_trips += 1;
                        match element.attribute_names() {
                            Ok(catalog) => super::resolve_missing_protection(Ok(&catalog), false)
                                .unwrap_or(crate::ProtectionState::Unknown),
                            Err(
                                error @ (AxErr::CANNOT_COMPLETE
                                | AxErr::INVALID_ELEMENT
                                | AxErr::API_DISABLED),
                            ) => return Err(error),
                            Err(_) => crate::ProtectionState::Unknown,
                        }
                    }
                }
            };
            if let Some(selection) = selection
                && attrs.enabled == Some(true)
                && attrs.focused == Some(true)
                && attrs.protection.is_unprotected()
                && !vocab::is_secure(attrs.subrole.as_deref())
            {
                let settable_range =
                    match page_selection(element, &attrs, selection.primary, deadline, stats) {
                        PageSelection::Native => selection.listed == Listed::Single,
                        PageSelection::Matches => {
                            attrs.selected_text_range = Some(selection.primary);
                            true
                        }
                        PageSelection::Elsewhere => {
                            attrs.selected_text_range = None;
                            false
                        }
                    };
                if settable_range {
                    stats.round_trips += 1;
                    attrs.selection_settable =
                        settable(element, &cf_string("AXSelectedTextRange"), deadline)?
                            == Some(true);
                }
            }
        }
        vocab::ValueKind::Range => {
            let detail = read_detail(element, &names.range_detail, deadline, stats)?;
            attrs.min_value = detail.get(0).and_then(as_f64);
            attrs.max_value = detail.get(1).and_then(as_f64);
        }
        _ if role == "AXRow" && attrs.subrole.as_deref() == Some("AXOutlineRow") => {
            let detail = read_detail(element, &names.row_detail, deadline, stats)?;
            attrs.disclosing = detail.get(0).and_then(as_bool);
        }
        _ => {}
    }
    let probe_actions = vocab::wants_action_probes(&role);
    if probe_actions {
        within(deadline)?;
        stats.round_trips += 1;
        attrs.actions = match element.action_names() {
            Ok(actions) => actions,
            Err(error) if error.is_timeout() => return Err(error),
            Err(_) => Vec::new(),
        };
    }
    if vocab::wants_value_settable(&role, attrs.subrole.as_deref()) {
        stats.round_trips += 1;
        attrs.value_settable = settable(element, &names.value, deadline)?;
    }
    if probe_actions && attrs.focused.is_some() {
        // An element without an AXFocused value cannot take focus.
        stats.round_trips += 1;
        attrs.focus_settable = settable(element, &names.focused, deadline)?;
    }
    if vocab::wants_selected_settable(&attrs) {
        stats.round_trips += 1;
        attrs.selected_settable = settable(element, &names.selected, deadline)?;
    }
    attrs.terminal_output =
        names.terminal && role == "AXTextArea" && attrs.value_settable == Some(false);
    if attrs.terminal_output
        && attrs.protection.is_unprotected()
        && matches!(attrs.value, Some(RawValue::Text(_)))
        && within(deadline).is_ok()
    {
        stats.round_trips += 1;
        // Viewport information is optional. Keep the text already read if the
        // application cannot supply a range within the observation budget.
        attrs.terminal_visible_range = element
            .copy_attribute(&cf_string("AXVisibleCharacterRange"))
            .ok()
            .as_deref()
            .and_then(as_range);
    }
    Ok((attrs, children, children_capped))
}

/// `Ok` while `deadline` has not passed; afterwards the timeout error the
/// walk already treats as "stop and keep what was read".
fn within(deadline: Instant) -> Result<(), AxErr> {
    if Instant::now() < deadline {
        Ok(())
    } else {
        Err(AxErr::CANNOT_COMPLETE)
    }
}

/// Keep the error slots so a missing protection flag cannot look unsupported.
struct Details(Vec<Result<CFRetained<CFType>, AxErr>>);

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
struct Selection {
    primary: (isize, isize),
    listed: Listed,
}

/// What `AXSelectedTextRanges` says about the primary range.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum Listed {
    /// It is the only range.
    Single,
    Unsupported,
    /// Safari's answer for an attribute it does not have. A native editor may be hiding ranges.
    NoValue,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum TextProtection {
    Resolved(crate::ProtectionState),
    MissingFlag,
}

impl Details {
    fn get(&self, index: usize) -> Option<&CFType> {
        self.0.get(index)?.as_deref().ok()
    }

    fn character_count(&self) -> Option<i64> {
        self.get(0)?.downcast_ref::<CFNumber>()?.as_i64()
    }

    fn selection(&self, value: Option<&RawValue>) -> Option<Selection> {
        let [count, _, _, ranges, range] = self.0.as_slice() else {
            return None;
        };
        let (start, length) = as_range(range.as_deref().ok()?)?;
        if start < 0 || length < 0 {
            return None;
        }
        let end = start.checked_add(length)?;
        let limit = match (count, value) {
            (Err(AxErr::ATTRIBUTE_UNSUPPORTED), Some(RawValue::Text(text))) => {
                isize::try_from(text.encode_utf16().count()).ok()?
            }
            _ => isize::try_from(self.character_count()?).ok()?,
        };
        if end > limit {
            return None;
        }
        // A singular-only native editor can hide disjoint ranges. Keep the primary
        // range for observation, but require a matching list to write or verify.
        let primary = (start, length);
        let listed = match ranges {
            Err(AxErr::ATTRIBUTE_UNSUPPORTED) => Listed::Unsupported,
            Err(AxErr::NO_VALUE) => Listed::NoValue,
            Ok(array) if element::as_single_range(array)? == primary => Listed::Single,
            _ => return None,
        };
        Some(Selection { primary, listed })
    }

    fn text_protection(&self) -> Result<TextProtection, AxErr> {
        // Keep the control and its descendants on inconclusive detail reads,
        // but suppress its value and withhold selection.
        let [count, _, flag, ranges, range] = self.0.as_slice() else {
            return Ok(TextProtection::Resolved(crate::ProtectionState::Unknown));
        };
        for error in [flag, ranges, range, count]
            .into_iter()
            .filter_map(|slot| slot.as_ref().err())
        {
            if matches!(
                *error,
                AxErr::CANNOT_COMPLETE | AxErr::INVALID_ELEMENT | AxErr::API_DISABLED
            ) {
                return Err(*error);
            }
        }
        if matches!(flag, Err(AxErr::NO_VALUE)) {
            if matches!(ranges, Err(error) if !error.is_unsupported()) {
                return Ok(TextProtection::Resolved(crate::ProtectionState::Unknown));
            }
            return Ok(TextProtection::MissingFlag);
        }
        let state = match super::protection_from_value(flag.as_deref().map_err(|e| *e)) {
            Ok(state) => state,
            Err(_) => crate::ProtectionState::Unknown,
        };
        if state == crate::ProtectionState::Protected {
            return Ok(TextProtection::Resolved(crate::ProtectionState::Protected));
        }
        if matches!(ranges, Err(error) if !error.is_unsupported()) {
            return Ok(TextProtection::Resolved(crate::ProtectionState::Unknown));
        }
        Ok(TextProtection::Resolved(state))
    }
}

fn read_detail(
    element: &AxElement,
    attributes: &CFArray<CFString>,
    deadline: Instant,
    stats: &mut WalkStats,
) -> Result<Details, AxErr> {
    within(deadline)?;
    stats.round_trips += 1;
    match element.copy_multiple(attributes) {
        Ok(values) => Ok(Details(values)),
        Err(error @ (AxErr::CANNOT_COMPLETE | AxErr::API_DISABLED | AxErr::INVALID_ELEMENT)) => {
            Err(error)
        }
        Err(_) => Ok(Details(Vec::new())),
    }
}

/// What a browser reports about the selection of a focused editor.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
enum PageSelection {
    /// Not a web page.
    Native,
    /// The page's own selection. A page has one range at most, so a missing
    /// `AXSelectedTextRanges` hides nothing.
    Matches,
    /// The selected words are not the ones at that range of the value. Chromium counts the breaks
    /// between paragraphs in one and not in the other, and reads back the range it was given.
    Elsewhere,
}

fn page_selection(
    element: &AxElement,
    attrs: &RawAttrs,
    range: (isize, isize),
    deadline: Instant,
    stats: &mut WalkStats,
) -> PageSelection {
    let mut read = |name: &str| {
        within(deadline)?;
        stats.round_trips += 1;
        element.copy_attribute(&cf_string(name))
    };
    // Only browser engines describe their selection with text markers. These reads are optional, so
    // an app that is slow to answer loses the selection, not the rest of its window.
    match read("AXSelectedTextMarkerRange") {
        Ok(_) if range.1 == 0 => return PageSelection::Matches,
        Ok(_) => {}
        Err(error) if error.is_timeout() => return PageSelection::Elsewhere,
        Err(_) => return PageSelection::Native,
    }
    let selected = read("AXSelectedText").ok().as_deref().and_then(as_string);
    match (&attrs.value, selected) {
        (Some(RawValue::Text(text)), Some(selected)) if selects(text, range, &selected) => {
            PageSelection::Matches
        }
        _ => PageSelection::Elsewhere,
    }
}

/// Whether the UTF-16 range of `text` holds exactly `selected`.
fn selects(text: &str, (start, length): (isize, isize), selected: &str) -> bool {
    let (Ok(start), Ok(length)) = (usize::try_from(start), usize::try_from(length)) else {
        return false;
    };
    selected.encode_utf16().count() == length
        && text
            .encode_utf16()
            .skip(start)
            .take(length)
            .eq(selected.encode_utf16())
}

fn settable(
    element: &AxElement,
    attribute: &CFString,
    deadline: Instant,
) -> Result<Option<bool>, AxErr> {
    within(deadline)?;
    match element.is_settable(attribute) {
        Ok(settable) => Ok(Some(settable)),
        Err(error) if error.is_timeout() => Err(error),
        Err(_) => Ok(None),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use objc2_application_services::{AXValue, AXValueType};
    use objc2_core_foundation::CFRange;
    use std::ptr::NonNull;

    fn span(start: isize, length: isize) -> CFRetained<CFType> {
        let mut range = CFRange::new(start, length);
        // SAFETY: AXValue copies the matching CFRange during creation.
        unsafe { AXValue::new(AXValueType::CFRange, NonNull::from(&mut range).cast()) }
            .unwrap()
            .into()
    }

    fn array(values: &[CFRetained<CFType>]) -> CFRetained<CFType> {
        CFArray::from_retained_objects(values).as_opaque().into()
    }

    #[test]
    fn only_a_matching_singleton_authorizes_selection() {
        assert_eq!(
            &text_detail()[3..],
            ["AXSelectedTextRanges", "AXSelectedTextRange"]
        );
        let absent = Err(AxErr::ATTRIBUTE_UNSUPPORTED);
        let mut detail = Details(vec![
            Ok(CFNumber::new_i64(3).into()),
            absent.clone(),
            absent.clone(),
            Ok(array(&[span(1, 2)])),
            Ok(span(1, 2)),
        ]);
        assert_eq!(
            detail.selection(None),
            Some(Selection {
                primary: (1, 2),
                listed: Listed::Single,
            })
        );
        for plural in [
            Ok(array(&[span(0, 0)])),
            Ok(array(&[span(1, 1)])),
            Ok(array(&[span(1, 2), span(1, 2)])),
            Ok(array(&[])),
            Ok(array(&[cf_string("wrong type").into()])),
            Ok(span(1, 2)),
            Err(AxErr::FAILURE),
            Err(AxErr::NOT_IMPLEMENTED),
            Err(AxErr::ACTION_UNSUPPORTED),
            Err(AxErr::CANNOT_COMPLETE),
        ] {
            detail.0[3] = plural;
            assert_eq!(detail.selection(None), None);
        }
        for (answer, listed) in [
            (AxErr::ATTRIBUTE_UNSUPPORTED, Listed::Unsupported),
            (AxErr::NO_VALUE, Listed::NoValue),
        ] {
            detail.0[3] = Err(answer);
            assert_eq!(
                detail.selection(None),
                Some(Selection {
                    primary: (1, 2),
                    listed,
                })
            );
        }
        detail.0[4] = Ok(cf_string("wrong type").into());
        assert_eq!(detail.selection(None), None);
        detail.0[4] = absent;
        assert_eq!(detail.selection(None), None);
        detail.0.truncate(3);
        assert_eq!(detail.selection(None), None);
    }

    #[test]
    fn a_page_selection_counts_only_with_the_words_at_its_range() {
        let text = "First 🎉 line\nSecond Window";
        assert!(selects(text, (21, 6), "Window"));
        assert!(selects(text, (6, 7), "🎉 line"));
        assert!(selects(text, (6, 9), "🎉 line\nS"));
        // What Chromium selects there when it skips the paragraph break.
        assert!(!selects(text, (21, 6), "indow "));
        assert!(!selects(text, (21, 6), "indow"));
        assert!(!selects(text, (21, 6), ""));
        assert!(!selects(text, (23, 6), "ndow"));
        assert!(!selects(text, (-1, 1), "F"));
    }

    #[test]
    fn selection_checks_integer_count_and_utf16_bounds_before_authorizing() {
        let text = RawValue::Text("A😀".into());
        let absent = Err(AxErr::ATTRIBUTE_UNSUPPORTED);
        let mut detail = Details(vec![absent.clone(); 5]);
        detail.0[4] = Ok(span(3, 0));
        assert_eq!(detail.selection(Some(&text)).unwrap().primary, (3, 0));
        assert_eq!(detail.selection(None), None);
        for count in [
            Err(AxErr::NO_VALUE),
            Ok(cf_string("3").into()),
            Ok(element::cf_number(3.5).into()),
            Ok(CFNumber::new_i64(-1).into()),
        ] {
            detail.0[0] = count;
            assert_eq!(detail.selection(Some(&text)), None);
        }
        detail.0[0] = Ok(CFNumber::new_i64(3).into());
        for (start, length) in [(-1, 1), (1, -1), (3, 1), (isize::MAX, 1)] {
            detail.0[3] = Ok(array(&[span(start, length)]));
            detail.0[4] = Ok(span(start, length));
            assert_eq!(detail.selection(Some(&text)), None);
        }
    }

    #[test]
    fn incomplete_text_details_do_not_establish_an_unprotected_editor() {
        use crate::ProtectionState;
        use objc2_core_foundation::CFBoolean;

        let count = text_detail().len();
        let mut slots = vec![Err(AxErr::ATTRIBUTE_UNSUPPORTED); count];
        assert_eq!(
            Details(slots.clone()).text_protection(),
            Ok(TextProtection::Resolved(ProtectionState::Unprotected))
        );
        slots[2] = Ok(CFBoolean::new(true).into());
        assert_eq!(
            Details(slots.clone()).text_protection(),
            Ok(TextProtection::Resolved(ProtectionState::Protected))
        );
        slots[2] = Err(AxErr::ATTRIBUTE_UNSUPPORTED);
        for index in [0, 2, 3, 4] {
            for error in [
                AxErr::CANNOT_COMPLETE,
                AxErr::INVALID_ELEMENT,
                AxErr::API_DISABLED,
            ] {
                slots[index] = Err(error);
                assert_eq!(Details(slots.clone()).text_protection(), Err(error));
            }
            slots[index] = Err(AxErr::ATTRIBUTE_UNSUPPORTED);
        }
        for index in [2, 3] {
            slots[index] = Err(AxErr::FAILURE);
            assert_eq!(
                Details(slots.clone()).text_protection(),
                Ok(TextProtection::Resolved(ProtectionState::Unknown))
            );
            slots[index] = Err(AxErr::ATTRIBUTE_UNSUPPORTED);
        }
        slots[2] = Err(AxErr::NO_VALUE);
        assert_eq!(
            Details(slots.clone()).text_protection(),
            Ok(TextProtection::MissingFlag)
        );
        slots[3] = Err(AxErr::FAILURE);
        assert_eq!(
            Details(slots).text_protection(),
            Ok(TextProtection::Resolved(ProtectionState::Unknown))
        );
        for n in [0, 3, 4] {
            assert_eq!(
                Details(vec![Err(AxErr::NO_VALUE); n]).text_protection(),
                Ok(TextProtection::Resolved(ProtectionState::Unknown))
            );
        }
    }

    fn named(name: Option<&str>) -> vocab::NodeDraft {
        vocab::NodeDraft {
            role: "group".to_string(),
            name: name.map(str::to_string),
            ..empty_draft()
        }
    }

    /// Builds a visited list from `(parent, name)` pairs in read order;
    /// AX handles are local application references (no IPC).
    fn visited(nodes: &[(Option<usize>, Option<&str>)]) -> Vec<Visited> {
        let mut visited: Vec<Visited> = Vec::new();
        for (index, (parent, name)) in nodes.iter().enumerate() {
            if let Some(parent) = parent {
                visited[*parent].children.push(index);
            }
            visited.push(Visited {
                element: AxElement::application(-1),
                parent: *parent,
                children: Vec::new(),
                draft: named(*name),
                stamp: Stamp::default(),
                attrs: None,
            });
        }
        visited
    }

    #[test]
    fn structure_keeps_the_direct_child_lists_needed_for_targeted_refresh() {
        let nodes = visited(&[(None, None), (Some(0), None), (Some(1), Some("7"))]);
        let (rows, _, _, _) = emit_pre_order(nodes, 42, Output::Structure, 100);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[2].parent_index, Some(1));
    }

    #[test]
    fn only_a_unique_labeled_row_can_bind_the_unpruned_path() {
        let stamp = |role: &str, id: &str| {
            Stamp::from_attrs(&RawAttrs {
                role: Some(role.into()),
                identifier: Some(id.into()),
                description: Some("Folder".into()),
                ..Default::default()
            })
        };
        for (role, peer_id, allowed) in [
            ("AXRow", "b", true),
            ("AXRow", "a", false),
            ("AXCell", "b", false),
        ] {
            let mut nodes = visited(&[
                (None, None),
                (Some(0), None),
                (Some(0), None),
                (Some(1), None),
                (Some(3), Some("Details")),
            ]);
            for (index, node) in nodes.iter_mut().enumerate() {
                node.element = AxElement::application(-10 - index as i32);
            }
            nodes[0].stamp = stamp("AXWindow", "w");
            nodes[1].stamp = stamp(role, "a");
            nodes[2].stamp = stamp("AXRow", peer_id);
            nodes[3].stamp = stamp("AXUnknown", "wrapper");
            nodes[4].stamp = stamp("AXButton", "details");
            let mut expected = nodes[4].stamp.clone();
            if allowed {
                expected.bind_path(
                    [0, 1, 3]
                        .map(|i| (nodes[i].element.clone(), nodes[i].stamp.clone()))
                        .into(),
                );
            }
            let mut direct = nodes[1].stamp.clone();
            if allowed {
                direct.bind_path(vec![(nodes[0].element.clone(), nodes[0].stamp.clone())]);
                direct.row = Some(row_members(&nodes, 1).unwrap().into());
            }
            bind_identified_rows(&mut nodes);
            assert!(
                nodes[1].stamp == direct,
                "direct {role} with peer {peer_id}"
            );
            assert!(nodes[4].stamp == expected, "{role} with peer {peer_id}");
        }
    }

    #[test]
    fn anonymous_row_requires_distinguishing_evidence_and_cannot_bind_a_button() {
        for (label, allowed) in [
            (None, false),
            (Some("Other"), false),
            (Some("Folder"), true),
        ] {
            let mut nodes = visited(&[
                (None, None),
                (Some(0), None),
                (Some(0), None),
                (Some(1), None),
            ]);
            nodes[0].stamp = Stamp::from_attrs(&RawAttrs {
                role: Some("AXTable".into()),
                ..Default::default()
            });
            for (index, node) in nodes.iter_mut().enumerate() {
                node.element = AxElement::application(-10 - index as i32);
            }
            for (index, title) in [(1, label), (2, Some("Other"))] {
                nodes[index].stamp = Stamp::from_attrs(&RawAttrs {
                    role: Some("AXRow".into()),
                    title: title.map(String::from),
                    ..Default::default()
                });
            }
            let direct = nodes[1].stamp.clone();
            let child = nodes[3].stamp.clone();
            bind_identified_rows(&mut nodes);
            assert_eq!(nodes[1].stamp != direct, allowed);
            assert!(nodes[3].stamp == child);
        }
    }

    #[test]
    fn pruning_a_recycled_wrapper_does_not_make_its_child_stable() {
        let mut nodes = visited(&[(None, None), (Some(0), None), (Some(1), Some("7"))]);
        for (node, role) in nodes.iter_mut().zip(["AXWindow", "AXRow", "AXButton"]) {
            node.stamp = Stamp::from_attrs(&RawAttrs {
                role: Some(role.into()),
                ..Default::default()
            });
        }
        let (_, _, stamps, _) = emit_pre_order(nodes, 42, Output::Snapshot(9), 100);
        assert_eq!(stamps.len(), 2);
        assert!(stamps[0].reusable());
        assert!(!stamps[1].reusable());
    }

    #[test]
    fn breadth_first_reads_are_emitted_in_pre_order_with_pruned_wrappers_skipped() {
        // Read order (breadth-first):
        // 0 window -> [1 toolbar, 2 unnamed wrapper]
        // 1 toolbar -> [3 Back]
        // 2 wrapper -> [4 Content]
        let nodes = visited(&[
            (None, Some("Window")),
            (Some(0), Some("Toolbar")),
            (Some(0), None),
            (Some(1), Some("Back")),
            (Some(2), Some("Content")),
        ]);
        let (elements, handles, stamps, _) = emit_pre_order(nodes, 42, Output::Snapshot(9), 100);
        let summary: Vec<(usize, Option<usize>, Option<&str>)> = elements
            .iter()
            .map(|node| (node.element_index, node.parent_index, node.name.as_deref()))
            .collect();
        assert_eq!(
            summary,
            vec![
                (0, None, Some("Window")),
                (1, Some(0), Some("Toolbar")),
                (2, Some(1), Some("Back")),
                // The unnamed wrapper is pruned; its child re-parents to 0.
                (3, Some(0), Some("Content")),
            ]
        );
        assert_eq!(handles.len(), elements.len());
        assert_eq!(stamps.len(), elements.len());
        assert_eq!(
            elements[3].backend_ref.as_deref(),
            Some("ax:pid=42;gen=9;idx=3")
        );
    }

    #[test]
    fn the_root_is_kept_even_when_uninformative_and_the_cap_drops_whole_subtrees() {
        let nodes = visited(&[
            (None, None),
            (Some(0), Some("A")),
            (Some(0), Some("B")),
            (Some(1), Some("A1")),
        ]);
        let (elements, _, _, _) = emit_pre_order(nodes, 1, Output::Snapshot(1), 2);
        let names: Vec<Option<&str>> = elements.iter().map(|node| node.name.as_deref()).collect();
        assert_eq!(names, vec![None, Some("A")]);
    }

    #[test]
    fn sequence_output_emits_aligned_raw_attrs_and_skips_pruned_wrappers() {
        let mut nodes = visited(&[
            (None, Some("Window")),
            (Some(0), None),
            (Some(1), Some("Press")),
        ]);
        for (node, role) in nodes.iter_mut().zip(["AXWindow", "AXGroup", "AXButton"]) {
            node.attrs = Some(RawAttrs {
                role: Some(role.into()),
                ..Default::default()
            });
        }
        let (elements, handles, stamps, attrs) = emit_pre_order(nodes, 7, Output::Sequence, 10);
        assert_eq!(elements.len(), 2);
        assert_eq!(handles.len(), 2);
        assert_eq!(stamps.len(), 2);
        assert_eq!(attrs.len(), 2);
        assert_eq!(attrs[0].role.as_deref(), Some("AXWindow"));
        assert_eq!(attrs[1].role.as_deref(), Some("AXButton"));
    }

    #[test]
    fn an_expired_deadline_stops_an_element_read_as_a_timeout() {
        let later = Instant::now() + std::time::Duration::from_secs(3600);
        assert!(within(later).is_ok());
        // The walk keeps the elements already read when a read times out.
        assert!(within(Instant::now()).unwrap_err().is_timeout());
    }

    #[test]
    fn children_past_the_per_node_cap_are_reported_as_dropped() {
        let (rows, dropped) = element::take_at_most(0..1000, MAX_CHILDREN_PER_NODE);
        assert_eq!(rows.len(), MAX_CHILDREN_PER_NODE);
        assert_eq!(rows.last(), Some(&(MAX_CHILDREN_PER_NODE - 1)));
        assert!(
            dropped,
            "a 1000-row table capped at the per-node limit is truncated"
        );

        let (rows, dropped) =
            element::take_at_most(0..MAX_CHILDREN_PER_NODE, MAX_CHILDREN_PER_NODE);
        assert_eq!(rows.len(), MAX_CHILDREN_PER_NODE);
        assert!(!dropped, "exactly the cap drops nothing");

        let (rows, dropped) = element::take_at_most(0..3, MAX_CHILDREN_PER_NODE);
        assert_eq!(rows, vec![0, 1, 2]);
        assert!(!dropped);
    }
}
