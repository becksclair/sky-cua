//! Targeted, read-only macOS Accessibility detail reads (`copy_multiple` and
//! `AXUIElementCopyParameterizedAttributeValue`) bound to `#166`'s retained
//! window revision on the owning process's AX lane.
//!
//! Enforces positive live scope, identity, and protection checks both BEFORE
//! and AFTER every AX getter (because getters can execute app code). Never
//! mutates the target, never evicts `RefStore` or `observations`, and never
//! grants action authority.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use objc2_core_foundation::CFType;
use serde_json::json;
use sky_cua_platform::diagnostics::BackendError;
use sky_cua_platform::process::darwin::process_generation;

use super::element::{
    AxElement, AxErr, as_bool, as_f64, as_i64, as_point, as_range, as_rect, as_size, as_string,
    cf_i64, cf_range, cf_string, cf_strings,
};
use super::identity::{RowMember, Stamp};
use super::lane::DEADLINE_GRACE;
use super::revision::{Baseline, Identity, Revision, current};
use super::target::stale;
use super::{AxRuntime, tree, unprotected_element, vocab};
use crate::compact_context::{
    BOUNDS_UNITS, CompactBounds, CompactContextBudget, ContextAuthority, ControlDetailPayload,
    ControlDetailQuery, ControlDetailResult, DetailAttribute, ScopeKey, ScopedControlId,
    TEXT_RANGE_UNITS, truncate_utf8_with_content_utf16, truncate_utf8_with_ellipsis,
};
use crate::permissions;

const DETAIL_TIMEOUT: Duration = Duration::from_millis(600);

impl AxRuntime {
    /// Executes one targeted, typed, read-only detail query against a control
    /// retained in `#166`'s live window revision.
    pub(crate) async fn read_control_detail(
        &self,
        scope: &ScopeKey,
        revision: u64,
        id: &ScopedControlId,
        query: &ControlDetailQuery,
        budget: &CompactContextBudget,
    ) -> Result<ControlDetailResult, BackendError> {
        let Some((parsed_scope, raw_node_id)) = id.parse() else {
            return Err(stale("invalid or foreign scoped control id"));
        };
        if &parsed_scope != scope {
            return Err(stale(
                "scoped control id belongs to a foreign session or window",
            ));
        }
        let scope = scope.clone();
        let id = id.clone();
        let query = query.clone();
        let budget = *budget;
        let deadline = Instant::now() + DETAIL_TIMEOUT;

        self.inner
            .lanes
            .run(
                scope.pid,
                DETAIL_TIMEOUT + DEADLINE_GRACE,
                move |context, guard| {
                    let owner = process_generation(scope.pid as u32)
                        .ok_or_else(|| stale("process exited"))?;
                    if !permissions::status().accessibility {
                        return Err(permissions::missing_permission_error(
                            permissions::Permission::Accessibility,
                        ));
                    }

                    // Borrow tracker without discarding unrelated live state on a
                    // mismatched or foreign query; clear only if genuinely expired.
                    let mut tracker_slot = context.tracker.borrow_mut();
                    if tracker_slot.as_ref().is_some_and(|t| t.expired()) {
                        *tracker_slot = None;
                    }
                    let tracker = tracker_slot
                        .as_mut()
                        .ok_or_else(|| stale("no live AX revision tracker for process"))?;
                    if tracker.owner != owner || tracker.session_id != scope.session_id {
                        return Err(stale("AX detail scope does not match active session"));
                    }

                    let (window, expected_scope) = current(context, guard, scope.window_id)?;
                    let (prev_window, prev_scope, baseline) = tracker
                        .previous
                        .as_ref()
                        .ok_or_else(|| stale("no complete AX revision retained for window"))?;
                    if prev_window.window_id != scope.window_id
                        || prev_window.bounds != window.bounds
                        || *prev_scope != expected_scope
                        || baseline.view.revision() != Some(Revision::from_raw(revision))
                    {
                        return Err(stale(
                            "AX window revision or scope changed; resync required",
                        ));
                    }

                    let idx = baseline
                        .index(Identity::from_raw(raw_node_id))
                        .ok_or_else(|| stale("control identity not found in current revision"))?;
                    let handle = baseline.handles[idx].clone();
                    // Bind bounded ancestor/row paths on demand from Baseline's
                    // unpruned Structure tree when targeting a virtualized row or
                    // descendant (S2), preserving #166's exact safety rules
                    // without modifying Output::Structure or minting authority.
                    let stamp = bind_baseline_stamp(baseline, idx)
                        .ok_or_else(|| stale("cannot verify a recycled ancestor of the target"))?;

                    let mut round_trips = 0usize;
                    // Pre-getter live identity & protection checks.
                    round_trips += stamp.verify_read_only(&handle, deadline)?;
                    let unprotected_before =
                        is_live_unprotected(&handle, deadline, &mut round_trips)?;

                    let (mut payload, mut protected, mut content_suppressed, truncated) =
                        execute_query(
                            &handle,
                            &query,
                            unprotected_before,
                            &budget,
                            deadline,
                            &mut round_trips,
                        )?;

                    guard.ensure_wanted()?;

                    // Post-getter live protection, identity, and scope checks:
                    // getters can run arbitrary app code and mutate state mid-read.
                    let unprotected_after =
                        is_live_unprotected(&handle, deadline, &mut round_trips)?;
                    if !unprotected_after {
                        protected = true;
                        let redacted = redact_payload_after_protection_change(&mut payload);
                        content_suppressed |= redacted || query_requests_sensitive(&query);
                    }

                    round_trips += stamp.verify_read_only(&handle, deadline)?;
                    let (after_window, after_scope) = current(context, guard, scope.window_id)?;
                    if after_window.bounds != window.bounds
                        || after_scope != expected_scope
                        || tracker.expired()
                    {
                        return Err(stale("AX scope changed during targeted detail read"));
                    }

                    tracker.last_used = Instant::now();
                    let mut result = ControlDetailResult {
                        authority: ContextAuthority::ReadOnlyContext,
                        untrusted_ui_data: true,
                        scope,
                        revision,
                        id,
                        protected,
                        content_suppressed,
                        truncated,
                        bounds_units: BOUNDS_UNITS.to_string(),
                        text_range_units: TEXT_RANGE_UNITS.to_string(),
                        ax_round_trips: round_trips,
                        payload,
                    };
                    enforce_detail_response_budget(&mut result, budget.detail_max_bytes);
                    Ok(result)
                },
            )
            .await
    }
}

fn check_deadline(deadline: Instant) -> Result<(), BackendError> {
    if Instant::now() < deadline {
        Ok(())
    } else {
        Err(tree::ax_error(
            AxErr::CANNOT_COMPLETE,
            "targeted AX detail read",
        ))
    }
}

/// Positive live protection check: returns `Ok(true)` ONLY when `AXSubrole` is
/// not `AXSecureTextField` AND `unprotected_element` positively confirms the
/// element is unprotected (explicit `false` or `ATTRIBUTE_UNSUPPORTED`).
fn is_live_unprotected(
    element: &AxElement,
    deadline: Instant,
    round_trips: &mut usize,
) -> Result<bool, BackendError> {
    check_deadline(deadline)?;
    *round_trips += 1;
    match element.copy_attribute(&cf_string("AXSubrole")) {
        Ok(value) => match as_string(&value) {
            Some(subrole) if vocab::is_secure(Some(&subrole)) => return Ok(false),
            Some(_) => {}
            None => return Ok(false),
        },
        Err(AxErr::ATTRIBUTE_UNSUPPORTED | AxErr::NO_VALUE) => {}
        Err(err) => return Err(tree::ax_error(err, "AXSubrole protection check")),
    }
    check_deadline(deadline)?;
    *round_trips += 1;
    unprotected_element(element)
}

fn execute_query(
    handle: &AxElement,
    query: &ControlDetailQuery,
    unprotected: bool,
    budget: &CompactContextBudget,
    deadline: Instant,
    round_trips: &mut usize,
) -> Result<(ControlDetailPayload, bool, bool, bool), BackendError> {
    match query {
        ControlDetailQuery::Attributes { attributes } => read_typed_attributes(
            handle,
            attributes,
            unprotected,
            budget,
            deadline,
            round_trips,
        ),
        ControlDetailQuery::TextRange {
            start_utf16,
            length_utf16,
        } => {
            if !unprotected {
                return Ok((
                    ControlDetailPayload::Redacted {
                        reason: "protected_content".to_string(),
                    },
                    true,
                    true,
                    false,
                ));
            }
            read_text_range(
                handle,
                *start_utf16,
                *length_utf16,
                budget,
                deadline,
                round_trips,
            )
        }
        ControlDetailQuery::TextLine { index_utf16 } => {
            if !unprotected {
                return Ok((
                    ControlDetailPayload::Redacted {
                        reason: "protected_content".to_string(),
                    },
                    true,
                    true,
                    false,
                ));
            }
            read_text_line(handle, *index_utf16, budget, deadline, round_trips)
        }
        ControlDetailQuery::RangeBounds {
            start_utf16,
            length_utf16,
        } => {
            if !unprotected {
                return Ok((
                    ControlDetailPayload::Redacted {
                        reason: "protected_content".to_string(),
                    },
                    true,
                    true,
                    false,
                ));
            }
            read_range_bounds(
                handle,
                *start_utf16,
                *length_utf16,
                budget,
                deadline,
                round_trips,
            )
        }
    }
}

fn read_typed_attributes(
    handle: &AxElement,
    requested: &[DetailAttribute],
    unprotected: bool,
    budget: &CompactContextBudget,
    deadline: Instant,
    round_trips: &mut usize,
) -> Result<(ControlDetailPayload, bool, bool, bool), BackendError> {
    check_deadline(deadline)?;
    let mut ax_names: Vec<&'static str> = Vec::new();
    let mut active_attrs: Vec<DetailAttribute> = Vec::new();
    let mut suppressed = false;

    for &attr in requested {
        if !unprotected && is_sensitive_attribute(attr) {
            suppressed = true;
            continue;
        }
        if active_attrs.contains(&attr) {
            continue;
        }
        active_attrs.push(attr);
        match attr {
            DetailAttribute::Bounds => {
                ax_names.push("AXPosition");
                ax_names.push("AXSize");
            }
            other => ax_names.push(ax_name_for(other)),
        }
    }

    let mut values = BTreeMap::new();
    let mut unsupported = Vec::new();
    let mut truncated = false;

    if !ax_names.is_empty() {
        *round_trips += 1;
        let slots = handle
            .copy_multiple(&cf_strings(&ax_names))
            .map_err(|err| tree::ax_error(err, "targeted AX attribute read"))?;

        let mut slot_idx = 0usize;
        let per_string_cap = budget.detail_max_bytes.min(1024);
        for attr in active_attrs {
            if attr == DetailAttribute::Bounds {
                let pos = slots
                    .get(slot_idx)
                    .and_then(|s| s.as_deref().ok())
                    .and_then(as_point);
                let size = slots
                    .get(slot_idx + 1)
                    .and_then(|s| s.as_deref().ok())
                    .and_then(as_size);
                slot_idx += 2;
                if let (Some((x, y)), Some((w, h))) = (pos, size) {
                    values.insert(
                        "bounds".to_string(),
                        json!({"x": x, "y": y, "w": w, "h": h}),
                    );
                } else {
                    unsupported.push("bounds".to_string());
                }
                continue;
            }
            let key = key_for(attr).to_string();
            match slots.get(slot_idx) {
                Some(Ok(cf_val)) => {
                    if let Some((decoded, was_trunc)) =
                        decode_attribute(attr, cf_val, per_string_cap)
                    {
                        truncated |= was_trunc;
                        values.insert(key, decoded);
                    } else {
                        unsupported.push(key);
                    }
                }
                Some(Err(err)) if err.is_timeout() || *err == AxErr::API_DISABLED => {
                    return Err(tree::ax_error(*err, "targeted AX attribute slot"));
                }
                _ => unsupported.push(key),
            }
            slot_idx += 1;
        }
    }

    Ok((
        ControlDetailPayload::Attributes {
            values,
            unsupported,
        },
        !unprotected,
        suppressed,
        truncated,
    ))
}

fn read_text_range(
    handle: &AxElement,
    start_utf16: usize,
    length_utf16: usize,
    budget: &CompactContextBudget,
    deadline: Instant,
    round_trips: &mut usize,
) -> Result<(ControlDetailPayload, bool, bool, bool), BackendError> {
    check_deadline(deadline)?;
    let clamped_len = length_utf16.min(budget.detail_max_range_utf16);
    let mut truncated = clamped_len < length_utf16;

    let start_i = isize::try_from(start_utf16).unwrap_or(isize::MAX);
    let len_i = isize::try_from(clamped_len).unwrap_or(isize::MAX);
    let param =
        cf_range(start_i, len_i).ok_or_else(|| stale("cannot construct CFRange parameter"))?;

    *round_trips += 1;
    let (raw_text, used_parameterized_read) =
        match handle.copy_parameterized_attribute(&cf_string("AXStringForRange"), &param) {
            Ok(value) => (as_string(&value), true),
            Err(
                AxErr::PARAMETERIZED_ATTRIBUTE_UNSUPPORTED
                | AxErr::ATTRIBUTE_UNSUPPORTED
                | AxErr::NOT_IMPLEMENTED,
            ) => {
                check_deadline(deadline)?;
                *round_trips += 1;
                let fallback = match handle.copy_attribute(&cf_string("AXValue")) {
                    Ok(value) => as_string(&value)
                        .map(|full| slice_utf16_range(&full, start_utf16, clamped_len)),
                    Err(err) if err.is_unsupported() => None,
                    Err(err) => return Err(tree::ax_error(err, "AXValue range fallback")),
                };
                (fallback, false)
            }
            Err(AxErr::NO_VALUE) => (None, true),
            Err(err) => return Err(tree::ax_error(err, "AXStringForRange")),
        };

    let (bounded_text, returned_utf16) = match raw_text {
        Some(text) => {
            let (bounded, consumed_utf16, was_trunc) =
                truncate_utf8_with_content_utf16(&text, budget.detail_max_bytes);
            truncated |= was_trunc;
            (Some(bounded), consumed_utf16)
        }
        None => (None, 0),
    };

    Ok((
        ControlDetailPayload::TextRange {
            requested_start_utf16: start_utf16,
            requested_length_utf16: length_utf16,
            returned_length_utf16: returned_utf16,
            text: bounded_text,
            used_parameterized_read,
        },
        false,
        false,
        truncated,
    ))
}

fn read_text_line(
    handle: &AxElement,
    index_utf16: usize,
    budget: &CompactContextBudget,
    deadline: Instant,
    round_trips: &mut usize,
) -> Result<(ControlDetailPayload, bool, bool, bool), BackendError> {
    check_deadline(deadline)?;
    let idx_num = cf_i64(i64::try_from(index_utf16).unwrap_or(i64::MAX));
    *round_trips += 1;
    let line_num = match handle.copy_parameterized_attribute(&cf_string("AXLineForIndex"), &idx_num)
    {
        Ok(value) => as_i64(&value),
        Err(
            AxErr::PARAMETERIZED_ATTRIBUTE_UNSUPPORTED
            | AxErr::ATTRIBUTE_UNSUPPORTED
            | AxErr::NOT_IMPLEMENTED
            | AxErr::NO_VALUE,
        ) => {
            return Ok((
                ControlDetailPayload::TextLine {
                    index_utf16,
                    line_number: None,
                    line_start_utf16: None,
                    line_length_utf16: None,
                    text: None,
                    used_parameterized_read: false,
                },
                false,
                false,
                false,
            ));
        }
        Err(err) => return Err(tree::ax_error(err, "AXLineForIndex")),
    };

    let Some(line) = line_num else {
        return Ok((
            ControlDetailPayload::TextLine {
                index_utf16,
                line_number: None,
                line_start_utf16: None,
                line_length_utf16: None,
                text: None,
                used_parameterized_read: true,
            },
            false,
            false,
            false,
        ));
    };

    check_deadline(deadline)?;
    *round_trips += 1;
    let line_cf = cf_i64(line);
    let range = match handle.copy_parameterized_attribute(&cf_string("AXRangeForLine"), &line_cf) {
        Ok(value) => as_range(&value),
        Err(err) if err.is_unsupported() || err == AxErr::PARAMETERIZED_ATTRIBUTE_UNSUPPORTED => {
            None
        }
        Err(err) => return Err(tree::ax_error(err, "AXRangeForLine")),
    };

    let Some((start, len)) = range.filter(|&(s, l)| s >= 0 && l >= 0) else {
        return Ok((
            ControlDetailPayload::TextLine {
                index_utf16,
                line_number: Some(line),
                line_start_utf16: None,
                line_length_utf16: None,
                text: None,
                used_parameterized_read: true,
            },
            false,
            false,
            false,
        ));
    };

    let start_u = start as usize;
    let len_u = len as usize;
    let clamped = len_u.min(budget.detail_max_range_utf16);
    let mut truncated = clamped < len_u;
    let text = if let Some(param) = cf_range(start, clamped as isize) {
        check_deadline(deadline)?;
        *round_trips += 1;
        match handle.copy_parameterized_attribute(&cf_string("AXStringForRange"), &param) {
            Ok(val) => as_string(&val).map(|s| {
                let (bounded, tr) = truncate_utf8_with_ellipsis(&s, budget.detail_max_bytes);
                truncated |= tr;
                bounded
            }),
            Err(err)
                if err.is_unsupported() || err == AxErr::PARAMETERIZED_ATTRIBUTE_UNSUPPORTED =>
            {
                None
            }
            Err(err) => return Err(tree::ax_error(err, "AXStringForRange(line)")),
        }
    } else {
        None
    };

    Ok((
        ControlDetailPayload::TextLine {
            index_utf16,
            line_number: Some(line),
            line_start_utf16: Some(start_u),
            line_length_utf16: Some(len_u),
            text,
            used_parameterized_read: true,
        },
        false,
        false,
        truncated,
    ))
}

fn read_range_bounds(
    handle: &AxElement,
    start_utf16: usize,
    length_utf16: usize,
    budget: &CompactContextBudget,
    deadline: Instant,
    round_trips: &mut usize,
) -> Result<(ControlDetailPayload, bool, bool, bool), BackendError> {
    check_deadline(deadline)?;
    let clamped_len = length_utf16.min(budget.detail_max_range_utf16);
    let truncated = clamped_len < length_utf16;
    let param = cf_range(
        isize::try_from(start_utf16).unwrap_or(isize::MAX),
        isize::try_from(clamped_len).unwrap_or(isize::MAX),
    )
    .ok_or_else(|| stale("cannot construct CFRange parameter"))?;

    *round_trips += 1;
    let (bounds, used_parameterized_read) =
        match handle.copy_parameterized_attribute(&cf_string("AXBoundsForRange"), &param) {
            Ok(value) => (
                as_rect(&value).map(|(x, y, w, h)| CompactBounds { x, y, w, h }),
                true,
            ),
            Err(
                AxErr::PARAMETERIZED_ATTRIBUTE_UNSUPPORTED
                | AxErr::ATTRIBUTE_UNSUPPORTED
                | AxErr::NOT_IMPLEMENTED
                | AxErr::NO_VALUE,
            ) => (None, false),
            Err(err) => return Err(tree::ax_error(err, "AXBoundsForRange")),
        };

    Ok((
        ControlDetailPayload::RangeBounds {
            start_utf16,
            length_utf16: clamped_len,
            bounds,
            used_parameterized_read,
        },
        false,
        false,
        truncated,
    ))
}

fn redact_payload_after_protection_change(payload: &mut ControlDetailPayload) -> bool {
    match payload {
        ControlDetailPayload::Attributes { values, .. } => {
            let mut removed = false;
            for key in ["value", "value_description", "selected_text_range"] {
                removed |= values.remove(key).is_some();
            }
            removed
        }
        ControlDetailPayload::TextRange { .. }
        | ControlDetailPayload::TextLine { .. }
        | ControlDetailPayload::RangeBounds { .. } => {
            *payload = ControlDetailPayload::Redacted {
                reason: "protection_changed_during_read".to_string(),
            };
            true
        }
        ControlDetailPayload::Redacted { .. } => true,
    }
}

fn query_requests_sensitive(query: &ControlDetailQuery) -> bool {
    match query {
        ControlDetailQuery::Attributes { attributes } => {
            attributes.iter().any(|&attr| is_sensitive_attribute(attr))
        }
        ControlDetailQuery::TextRange { .. }
        | ControlDetailQuery::TextLine { .. }
        | ControlDetailQuery::RangeBounds { .. } => true,
    }
}

fn is_sensitive_attribute(attr: DetailAttribute) -> bool {
    matches!(
        attr,
        DetailAttribute::Value
            | DetailAttribute::ValueDescription
            | DetailAttribute::SelectedTextRange
    )
}

/// Builds a bounded read-only verification [`Stamp`] for `idx` directly from
/// `#166`'s unpruned `Baseline` (`Output::Structure`) tree, binding ancestor
/// row paths and direct row members on demand using the same safety limits as
/// `tree::bind_identified_rows` (`<= 8` ancestors, `<= 32` children per parent,
/// unique labeled `AXRow` identifiers, `<= 32` row subtree nodes, and no
/// `identity_gap`).
fn bind_baseline_stamp(baseline: &Baseline, idx: usize) -> Option<Stamp> {
    let mut stamp = baseline.stamps.get(idx)?.clone();
    if !stamp.needs_path() {
        return Some(stamp);
    }
    if baseline.identity_gap {
        return None;
    }

    let nodes = baseline.view.nodes();
    let mut children: Vec<Vec<usize>> = vec![Vec::new(); nodes.len()];
    for (i, node) in nodes.iter().enumerate() {
        if let Some(p) = node.data.parent_index
            && p < nodes.len()
            && p != i
        {
            children[p].push(i);
        }
    }

    let unique_row = |row: usize| -> bool {
        let Some(parent) = nodes[row].data.parent_index else {
            return false;
        };
        let siblings = &children[parent];
        siblings.len() <= 32
            && siblings.iter().all(|&j| {
                j == row
                    || (baseline.handles[j] != baseline.handles[row]
                        && !baseline.stamps[row].conflicts_with(&baseline.stamps[j]))
            })
    };

    let bare_unvirtualized = |i: usize| -> Stamp {
        let mut s = baseline.stamps[i].bare();
        s.virtualized_parent = false;
        s
    };

    let mut identified = stamp.is_row();
    if identified && (!stamp.labeled_row() || !unique_row(idx)) {
        return None;
    }

    let mut path = Vec::new();
    let mut parent = nodes[idx].data.parent_index;
    while let Some(p) = parent {
        if path.len() == 8 || children[p].len() > 32 {
            return None;
        }
        let p_stamp = &baseline.stamps[p];
        if !p_stamp.reusable() {
            if !p_stamp.labeled_row() || p_stamp.row_id().is_none() || !unique_row(p) {
                return None;
            }
            identified = true;
        }
        path.push((baseline.handles[p].clone(), bare_unvirtualized(p)));
        parent = nodes[p].data.parent_index;
    }
    if !identified {
        return None;
    }

    if stamp.is_row() {
        let mut members: Vec<RowMember> = Vec::new();
        let mut pending = vec![idx];
        while let Some(curr) = pending.pop() {
            let kids = &children[curr];
            if members.len() + pending.len() + kids.len() >= 32
                || members.iter().any(|m| m.handle == baseline.handles[curr])
            {
                return None;
            }
            pending.extend(kids.iter().copied());
            members.push(RowMember {
                handle: baseline.handles[curr].clone(),
                stamp: bare_unvirtualized(curr),
                children: kids.iter().map(|&k| baseline.handles[k].clone()).collect(),
            });
        }
        stamp.row = Some(members.into());
    }

    path.reverse();
    stamp.bind_path(path);
    Some(stamp)
}

/// Ensures the entire serialized [`ControlDetailResult`] JSON (including
/// envelope metadata and JSON string escapes) fits strictly within `max_bytes`.
/// Updates `returned_length_utf16` to count ONLY consumed source content UTF-16
/// code units (never any appended `'…'`).
fn enforce_detail_response_budget(result: &mut ControlDetailResult, max_bytes: usize) {
    if serde_json::to_string(result).is_ok_and(|s| s.len() <= max_bytes) {
        return;
    }
    result.truncated = true;

    let text_range_base = match &result.payload {
        ControlDetailPayload::TextRange {
            text: Some(current),
            ..
        } => Some(
            current
                .strip_suffix('…')
                .unwrap_or(current.as_str())
                .to_string(),
        ),
        _ => None,
    };
    if let Some(base) = text_range_base {
        let mut low = 0usize;
        let mut high = base.len();
        let mut best = 0usize;
        while low <= high {
            let mut mid = low + (high - low) / 2;
            while !base.is_char_boundary(mid) {
                mid -= 1;
            }
            let mut candidate = String::with_capacity(mid + '…'.len_utf8());
            candidate.push_str(&base[..mid]);
            candidate.push('…');
            let units = base[..mid].encode_utf16().count();
            if let ControlDetailPayload::TextRange {
                text,
                returned_length_utf16,
                ..
            } = &mut result.payload
            {
                *text = Some(candidate);
                *returned_length_utf16 = units;
            }
            if serde_json::to_string(result).is_ok_and(|s| s.len() <= max_bytes) {
                best = mid;
                if mid == base.len() {
                    break;
                }
                let step = base[mid..].chars().next().map_or(1, char::len_utf8);
                low = mid + step;
            } else if mid == 0 {
                break;
            } else {
                high = mid - 1;
            }
        }
        let mut final_text = String::with_capacity(best + '…'.len_utf8());
        final_text.push_str(&base[..best]);
        final_text.push('…');
        let final_units = base[..best].encode_utf16().count();
        if let ControlDetailPayload::TextRange {
            text,
            returned_length_utf16,
            ..
        } = &mut result.payload
        {
            *text = Some(final_text);
            *returned_length_utf16 = final_units;
        }
        if serde_json::to_string(result).is_ok_and(|s| s.len() > max_bytes)
            && let ControlDetailPayload::TextRange {
                text,
                returned_length_utf16,
                ..
            } = &mut result.payload
        {
            *text = Some(String::new());
            *returned_length_utf16 = 0;
        }
        return;
    }

    let text_line_base = match &result.payload {
        ControlDetailPayload::TextLine {
            text: Some(current),
            ..
        } => Some(
            current
                .strip_suffix('…')
                .unwrap_or(current.as_str())
                .to_string(),
        ),
        _ => None,
    };
    if let Some(base) = text_line_base {
        let mut low = 0usize;
        let mut high = base.len();
        let mut best = 0usize;
        while low <= high {
            let mut mid = low + (high - low) / 2;
            while !base.is_char_boundary(mid) {
                mid -= 1;
            }
            let mut candidate = String::with_capacity(mid + '…'.len_utf8());
            candidate.push_str(&base[..mid]);
            candidate.push('…');
            if let ControlDetailPayload::TextLine { text, .. } = &mut result.payload {
                *text = Some(candidate);
            }
            if serde_json::to_string(result).is_ok_and(|s| s.len() <= max_bytes) {
                best = mid;
                if mid == base.len() {
                    break;
                }
                let step = base[mid..].chars().next().map_or(1, char::len_utf8);
                low = mid + step;
            } else if mid == 0 {
                break;
            } else {
                high = mid - 1;
            }
        }
        let mut final_text = String::with_capacity(best + '…'.len_utf8());
        final_text.push_str(&base[..best]);
        final_text.push('…');
        if let ControlDetailPayload::TextLine { text, .. } = &mut result.payload {
            *text = Some(final_text);
        }
        if serde_json::to_string(result).is_ok_and(|s| s.len() > max_bytes)
            && let ControlDetailPayload::TextLine { text, .. } = &mut result.payload
        {
            *text = Some(String::new());
        }
        return;
    }

    if matches!(result.payload, ControlDetailPayload::Attributes { .. }) {
        while serde_json::to_string(result).is_ok_and(|s| s.len() > max_bytes) {
            let ControlDetailPayload::Attributes { values, .. } = &mut result.payload else {
                break;
            };
            let longest = values
                .iter()
                .filter_map(|(k, v)| v.as_str().map(|s| (k.clone(), s.len())))
                .filter(|(_, len)| *len > 8)
                .max_by_key(|(_, len)| *len);
            if let Some((key, len)) = longest {
                if let Some(serde_json::Value::String(s)) = values.get_mut(&key) {
                    let raw = s.strip_suffix('…').unwrap_or(s.as_str()).to_string();
                    let next_cap = (len / 2).max(4);
                    let (short, _) = truncate_utf8_with_ellipsis(&raw, next_cap);
                    *s = short;
                }
            } else if let Some(last_key) = values.keys().next_back().cloned() {
                values.remove(&last_key);
            } else {
                break;
            }
        }
    }
}

fn ax_name_for(attr: DetailAttribute) -> &'static str {
    match attr {
        DetailAttribute::Title => "AXTitle",
        DetailAttribute::Description => "AXDescription",
        DetailAttribute::Help => "AXHelp",
        DetailAttribute::Placeholder => "AXPlaceholderValue",
        DetailAttribute::RoleDescription => "AXRoleDescription",
        DetailAttribute::ValueDescription => "AXValueDescription",
        DetailAttribute::Value => "AXValue",
        DetailAttribute::NumberOfCharacters => "AXNumberOfCharacters",
        DetailAttribute::VisibleCharacterRange => "AXVisibleCharacterRange",
        DetailAttribute::SelectedTextRange => "AXSelectedTextRange",
        DetailAttribute::MinValue => "AXMinValue",
        DetailAttribute::MaxValue => "AXMaxValue",
        DetailAttribute::Enabled => "AXEnabled",
        DetailAttribute::Focused => "AXFocused",
        DetailAttribute::Selected => "AXSelected",
        DetailAttribute::Expanded => "AXExpanded",
        DetailAttribute::Bounds => "AXPosition",
    }
}

fn key_for(attr: DetailAttribute) -> &'static str {
    match attr {
        DetailAttribute::Title => "title",
        DetailAttribute::Description => "description",
        DetailAttribute::Help => "help",
        DetailAttribute::Placeholder => "placeholder",
        DetailAttribute::RoleDescription => "role_description",
        DetailAttribute::ValueDescription => "value_description",
        DetailAttribute::Value => "value",
        DetailAttribute::NumberOfCharacters => "number_of_characters",
        DetailAttribute::VisibleCharacterRange => "visible_character_range",
        DetailAttribute::SelectedTextRange => "selected_text_range",
        DetailAttribute::MinValue => "min_value",
        DetailAttribute::MaxValue => "max_value",
        DetailAttribute::Enabled => "enabled",
        DetailAttribute::Focused => "focused",
        DetailAttribute::Selected => "selected",
        DetailAttribute::Expanded => "expanded",
        DetailAttribute::Bounds => "bounds",
    }
}

fn decode_attribute(
    attr: DetailAttribute,
    value: &CFType,
    max_string_bytes: usize,
) -> Option<(serde_json::Value, bool)> {
    match attr {
        DetailAttribute::Title
        | DetailAttribute::Description
        | DetailAttribute::Help
        | DetailAttribute::Placeholder
        | DetailAttribute::RoleDescription
        | DetailAttribute::ValueDescription => {
            let text = as_string(value)?;
            let (bounded, tr) = truncate_utf8_with_ellipsis(&text, max_string_bytes);
            Some((serde_json::Value::String(bounded), tr))
        }
        DetailAttribute::Value => {
            if let Some(text) = as_string(value) {
                let (bounded, tr) = truncate_utf8_with_ellipsis(&text, max_string_bytes);
                return Some((serde_json::Value::String(bounded), tr));
            }
            as_f64(value).map(|n| (json!(n), false))
        }
        DetailAttribute::NumberOfCharacters => as_i64(value).map(|n| (json!(n), false)),
        DetailAttribute::VisibleCharacterRange | DetailAttribute::SelectedTextRange => {
            let (start, len) = as_range(value)?;
            Some((json!({"start_utf16": start, "length_utf16": len}), false))
        }
        DetailAttribute::MinValue | DetailAttribute::MaxValue => {
            as_f64(value).map(|n| (json!(n), false))
        }
        DetailAttribute::Enabled
        | DetailAttribute::Focused
        | DetailAttribute::Selected
        | DetailAttribute::Expanded => as_bool(value).map(|b| (json!(b), false)),
        DetailAttribute::Bounds => None,
    }
}

fn slice_utf16_range(text: &str, start_utf16: usize, length_utf16: usize) -> String {
    let units: Vec<u16> = text.encode_utf16().collect();
    if start_utf16 >= units.len() || length_utf16 == 0 {
        return String::new();
    }
    let end = start_utf16.saturating_add(length_utf16).min(units.len());
    String::from_utf16_lossy(&units[start_utf16..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn utf16_slice_handles_surrogate_pairs_and_bounds() {
        let s = "A🦀B";
        // 'A' = 1 unit, '🦀' = 2 units, 'B' = 1 unit.
        assert_eq!(slice_utf16_range(s, 0, 1), "A");
        assert_eq!(slice_utf16_range(s, 1, 2), "🦀");
        assert_eq!(slice_utf16_range(s, 3, 5), "B");
        assert_eq!(slice_utf16_range(s, 10, 5), "");
    }

    #[test]
    fn protection_change_redacts_text_value_and_value_description() {
        assert!(is_sensitive_attribute(DetailAttribute::Value));
        assert!(is_sensitive_attribute(DetailAttribute::ValueDescription));
        assert!(is_sensitive_attribute(DetailAttribute::SelectedTextRange));
        assert!(!is_sensitive_attribute(DetailAttribute::Title));

        let mut range = ControlDetailPayload::TextRange {
            requested_start_utf16: 0,
            requested_length_utf16: 10,
            returned_length_utf16: 6,
            text: Some("secret".into()),
            used_parameterized_read: true,
        };
        assert!(redact_payload_after_protection_change(&mut range));
        assert!(matches!(range, ControlDetailPayload::Redacted { .. }));

        let mut attrs = ControlDetailPayload::Attributes {
            values: BTreeMap::from([
                ("title".into(), json!("Password")),
                ("value".into(), json!("SKY_SENTINEL_SECRET_174_DO_NOT_LEAK")),
                (
                    "value_description".into(),
                    json!("SKY_SENTINEL_SECRET_174_DO_NOT_LEAK"),
                ),
                (
                    "selected_text_range".into(),
                    json!({"start_utf16": 0, "length_utf16": 6}),
                ),
            ]),
            unsupported: vec![],
        };
        assert!(redact_payload_after_protection_change(&mut attrs));
        let serialized = serde_json::to_string(&attrs).unwrap();
        assert!(!serialized.contains("SKY_SENTINEL_SECRET_174_DO_NOT_LEAK"));
        let ControlDetailPayload::Attributes { values, .. } = attrs else {
            panic!("expected attributes");
        };
        assert!(values.contains_key("title"));
        assert!(!values.contains_key("value"));
        assert!(!values.contains_key("value_description"));
        assert!(!values.contains_key("selected_text_range"));
    }

    #[test]
    fn detail_budget_caps_serialized_bytes_and_counts_consumed_utf16_without_ellipsis() {
        let scope = ScopeKey::new("det-cap", 42, 7);
        let id = ScopedControlId::new(&scope, 9);
        // Non-BMP emoji + JSON-escaped quotes so serialized bytes exceed raw bytes.
        let raw = "🦀\"alpha\"\n".repeat(400);
        let (bounded, consumed_utf16, truncated) = truncate_utf8_with_content_utf16(&raw, 4096);
        assert!(truncated);
        assert!(bounded.ends_with('…'));
        assert_eq!(
            consumed_utf16,
            bounded.strip_suffix('…').unwrap().encode_utf16().count()
        );
        assert_eq!(consumed_utf16 + 1, bounded.encode_utf16().count());

        let mut result = ControlDetailResult {
            authority: ContextAuthority::ReadOnlyContext,
            untrusted_ui_data: true,
            scope: scope.clone(),
            revision: 1,
            id: id.clone(),
            protected: false,
            content_suppressed: false,
            truncated,
            bounds_units: BOUNDS_UNITS.to_string(),
            text_range_units: TEXT_RANGE_UNITS.to_string(),
            ax_round_trips: 7,
            payload: ControlDetailPayload::TextRange {
                requested_start_utf16: 0,
                requested_length_utf16: 2048,
                returned_length_utf16: consumed_utf16,
                text: Some(bounded),
                used_parameterized_read: true,
            },
        };
        enforce_detail_response_budget(&mut result, 4096);
        let encoded = serde_json::to_string(&result).unwrap();
        assert!(encoded.len() <= 4096, "encoded len={}", encoded.len());
        assert!(result.truncated);
        let ControlDetailPayload::TextRange {
            text: Some(final_text),
            returned_length_utf16,
            ..
        } = &result.payload
        else {
            panic!("expected TextRange");
        };
        assert!(final_text.ends_with('…'));
        let prefix = final_text.strip_suffix('…').unwrap();
        assert_eq!(*returned_length_utf16, prefix.encode_utf16().count());
        assert!(raw.starts_with(prefix));

        // Multi-attribute payload also shrinks below 4 KiB cleanly.
        let mut attr_result = ControlDetailResult {
            authority: ContextAuthority::ReadOnlyContext,
            untrusted_ui_data: true,
            scope,
            revision: 1,
            id,
            protected: false,
            content_suppressed: false,
            truncated: false,
            bounds_units: BOUNDS_UNITS.to_string(),
            text_range_units: TEXT_RANGE_UNITS.to_string(),
            ax_round_trips: 5,
            payload: ControlDetailPayload::Attributes {
                values: BTreeMap::from([
                    ("title".into(), json!("é\"".repeat(900))),
                    ("description".into(), json!("🦀\\".repeat(900))),
                    ("help".into(), json!("text\n".repeat(900))),
                ]),
                unsupported: vec![],
            },
        };
        enforce_detail_response_budget(&mut attr_result, 4096);
        let encoded_attrs = serde_json::to_string(&attr_result).unwrap();
        assert!(
            encoded_attrs.len() <= 4096,
            "encoded attrs len={}",
            encoded_attrs.len()
        );
        assert!(attr_result.truncated);
    }

    #[test]
    fn bind_baseline_stamp_binds_identified_rows_and_refuses_unidentified_or_duplicate() {
        use super::super::revision::{Change, Delta, Dirty, Node, Projection};
        use super::super::vocab;

        struct RowSpec<'a> {
            token: i32,
            parent: Option<usize>,
            role: &'a str,
            title: Option<&'a str>,
            identifier: Option<&'a str>,
        }

        let make_baseline = |rows: &[RowSpec<'_>], identity_gap: bool| {
            let mut nodes = Vec::new();
            let mut handles = Vec::new();
            let mut stamps: Vec<Stamp> = Vec::new();
            for (i, row) in rows.iter().enumerate() {
                let attrs = vocab::RawAttrs {
                    role: Some(row.role.into()),
                    title: row.title.map(Into::into),
                    identifier: row.identifier.map(Into::into),
                    ..Default::default()
                };
                handles.push(AxElement::application(row.token));
                let mut stamp = Stamp::from_attrs(&attrs);
                stamp.virtualized_parent = row.parent.is_some_and(|p| !stamps[p].reusable());
                stamps.push(stamp);
                nodes.push(Node {
                    id: Identity::from_raw((i + 1) as u64),
                    parent: row.parent.map(|p| Identity::from_raw((p + 1) as u64)),
                    data: vocab::draft(&attrs, None).into_node(i, row.parent, String::new()),
                });
            }
            let mut view = Projection::default();
            let delta = Delta {
                base: None,
                next: Revision::from_raw(1),
                changes: vec![Change::Reset(nodes)],
                partial: false,
                dirty: Dirty::Unknown,
                refreshed: None,
                unsupported: vec![],
                dirty_to_readable: None,
                round_trips: 1,
                retained: rows.len(),
            };
            assert!(view.apply(&delta));
            Baseline {
                view,
                handles,
                stamps,
                identity_gap,
            }
        };

        // 1. Identified row descendant binds cleanly when unique and no identity_gap.
        let ok_base = make_baseline(
            &[
                RowSpec {
                    token: 1,
                    parent: None,
                    role: "AXWindow",
                    title: Some("Win"),
                    identifier: None,
                },
                RowSpec {
                    token: 2,
                    parent: Some(0),
                    role: "AXRow",
                    title: Some("Folder A"),
                    identifier: Some("row-a"),
                },
                RowSpec {
                    token: 3,
                    parent: Some(1),
                    role: "AXButton",
                    title: Some("Details"),
                    identifier: Some("details"),
                },
                RowSpec {
                    token: 4,
                    parent: Some(0),
                    role: "AXRow",
                    title: Some("Folder B"),
                    identifier: Some("row-b"),
                },
            ],
            false,
        );
        let bound = bind_baseline_stamp(&ok_base, 2).expect("identified row should bind");
        assert!(bound.needs_path());

        // 2. identity_gap refuses binding.
        let gap_base = make_baseline(
            &[
                RowSpec {
                    token: 1,
                    parent: None,
                    role: "AXWindow",
                    title: Some("Win"),
                    identifier: None,
                },
                RowSpec {
                    token: 2,
                    parent: Some(0),
                    role: "AXRow",
                    title: Some("Folder A"),
                    identifier: Some("row-a"),
                },
                RowSpec {
                    token: 3,
                    parent: Some(1),
                    role: "AXButton",
                    title: Some("Details"),
                    identifier: Some("details"),
                },
            ],
            true,
        );
        assert!(bind_baseline_stamp(&gap_base, 2).is_none());

        // 3. Unidentified row refuses binding for descendant.
        let unid_base = make_baseline(
            &[
                RowSpec {
                    token: 1,
                    parent: None,
                    role: "AXWindow",
                    title: Some("Win"),
                    identifier: None,
                },
                RowSpec {
                    token: 2,
                    parent: Some(0),
                    role: "AXRow",
                    title: Some("Folder A"),
                    identifier: None,
                },
                RowSpec {
                    token: 3,
                    parent: Some(1),
                    role: "AXButton",
                    title: Some("Details"),
                    identifier: Some("details"),
                },
            ],
            false,
        );
        assert!(bind_baseline_stamp(&unid_base, 2).is_none());

        // 4. Duplicate sibling row identifier refuses binding.
        let dup_base = make_baseline(
            &[
                RowSpec {
                    token: 1,
                    parent: None,
                    role: "AXWindow",
                    title: Some("Win"),
                    identifier: None,
                },
                RowSpec {
                    token: 2,
                    parent: Some(0),
                    role: "AXRow",
                    title: Some("Folder A"),
                    identifier: Some("same-id"),
                },
                RowSpec {
                    token: 3,
                    parent: Some(1),
                    role: "AXButton",
                    title: Some("Details"),
                    identifier: Some("details"),
                },
                RowSpec {
                    token: 4,
                    parent: Some(0),
                    role: "AXRow",
                    title: Some("Folder B"),
                    identifier: Some("same-id"),
                },
            ],
            false,
        );
        assert!(bind_baseline_stamp(&dup_base, 2).is_none());
    }
}
