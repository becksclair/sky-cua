//! A single observed pane, a single document and one direct AX write.
//! This path never requests a wheel or searches an enclosing scroll area.
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{ActionOutcome, ActionRequest};

use super::background_unavailable;
use crate::ax::element::{
    AxElement, AxErr, as_bool, as_elements_capped, as_f64, as_string, cf_number, cf_string,
};
use crate::ax::lane::JobGuard;
use crate::ax::ownership::{descends_from, optional_element};
use crate::ax::scroll::{
    Direction, Rect, SETTLE, frame, plan_scroll_bar, same_frame, scroll_bar_progress, scroll_range,
};
use crate::ax::target::{Observation, stale};
use crate::ax::tree::ax_error;
use crate::ax::{ACTION_WAIT, AxRuntime, actions, hosts_chromium_engine};
use crate::backend::actions::{element_desktop_rect, scroll_deltas};
use crate::permissions::{self, Permission};
use crate::windows;

fn unavailable() -> BackendError {
    background_unavailable(
        "Expected an observed scroll pane with a writable vertical AX scroll bar and one measurable document",
    )
}

fn read<T>(result: Result<T, AxErr>) -> Result<T, BackendError> {
    result.map_err(|e| {
        if e.is_unsupported() {
            unavailable()
        } else {
            ax_error(e, "reading scroll area")
        }
    })
}

const DOCUMENT_LIMIT: usize = 64;

// An image point is ambiguous if the observation omitted an inner pane.
// Check the live subtree as well, without changing ordinary AX tree pruning.
fn exclude_nested_pane(document: &AxElement, guard: &JobGuard<'_>) -> Result<(), BackendError> {
    inspect_document(document.clone(), |node| {
        guard.ensure_wanted()?;
        let role = read(node.copy_attribute(&cf_string("AXRole")))?;
        if as_string(&role).is_none_or(|role| role == "AXScrollArea") {
            return Err(background_unavailable(
                "Cannot target nested scroll panes by image point",
            ));
        }
        let children = match node.copy_attribute(&cf_string("AXChildren")) {
            Err(e) if e.is_unsupported() => return Ok((vec![], false)),
            result => read(result)?,
        };
        Ok(as_elements_capped(&children, DOCUMENT_LIMIT))
    })
}

fn inspect_document<T>(
    root: T,
    mut inspect: impl FnMut(T) -> Result<(Vec<T>, bool), BackendError>,
) -> Result<(), BackendError> {
    let mut pending = vec![root];
    let mut inspected = 0;
    while let Some(node) = pending.pop() {
        let (children, dropped) = inspect(node)?;
        inspected += 1;
        if dropped || inspected + pending.len() + children.len() > DOCUMENT_LIMIT {
            return Err(background_unavailable(
                "Cannot rule out nested panes within the inspection limit",
            ));
        }
        pending.extend(children);
    }
    Ok(())
}

#[derive(PartialEq)]
struct Bar {
    bar: AxElement,
    document: AxElement,
    content: Rect,
    value: f64,
}

impl Bar {
    fn inspect(
        area: &AxElement,
        viewport: Rect,
        guard: &JobGuard<'_>,
    ) -> Result<Self, BackendError> {
        let role = |element: &AxElement| {
            read(element.copy_attribute(&cf_string("AXRole"))).map(|v| as_string(&v))
        };
        if role(area)?.as_deref() != Some("AXScrollArea")
            || !same_frame(frame(area), Some(viewport))
        {
            return Err(stale("scroll area moved or changed"));
        }
        let bar = optional_element(area, "AXVerticalScrollBar")?.ok_or_else(unavailable)?;
        let contents = read(area.copy_attribute(&cf_string("AXContents")))?;
        let (documents, dropped) = as_elements_capped(&contents, 1);
        let document = documents.into_iter().next().ok_or_else(unavailable)?;
        if dropped
            || role(&bar)?.as_deref() != Some("AXScrollBar")
            || !descends_from(&bar, area, guard)?
            || !descends_from(&document, area, guard)?
            || as_bool(&*read(bar.copy_attribute(&cf_string("AXEnabled")))?) != Some(true)
            || !read(bar.is_settable(&cf_string("AXValue")))?
        {
            return Err(unavailable());
        }
        // AppKit's vertical NSScroller normally omits both limits. As on
        // the ordinary route its value is a fraction. Reject contrary limits,
        // missing values and transport errors instead of guessing a scale.
        let limit = |name, expected| match bar.copy_attribute(&cf_string(name)) {
            Err(e) if e.is_unsupported() => Ok(true),
            result => Ok::<_, BackendError>(as_f64(&*read(result)?) == Some(expected)),
        };
        let value =
            as_f64(&*read(bar.copy_attribute(&cf_string("AXValue")))?).ok_or_else(unavailable)?;
        if !limit("AXMinValue", 0.0)?
            || !limit("AXMaxValue", 1.0)?
            || !(0.0..=1.0).contains(&value)
            || as_string(&*read(bar.copy_attribute(&cf_string("AXOrientation")))?).as_deref()
                != Some("AXVerticalOrientation")
        {
            return Err(background_unavailable(
                "Expected a normalized vertical scroll bar",
            ));
        }
        Ok(Self {
            bar,
            content: frame(&document).ok_or_else(unavailable)?,
            document,
            value,
        })
    }
}

fn plan(
    direction: Direction,
    distance: f64,
    range: f64,
    value: f64,
) -> Result<Option<f64>, BackendError> {
    if !matches!(direction, Direction::Up | Direction::Down) || !range.is_finite() || range <= 0.0 {
        return Err(unavailable());
    }
    let next = plan_scroll_bar(value, 0.0, 1.0, direction, distance, range);
    if next.is_none() && value != if direction == Direction::Up { 0.0 } else { 1.0 } {
        return Err(background_unavailable("Cannot confirm the scroll boundary"));
    }
    Ok(next)
}

impl AxRuntime {
    pub(super) async fn strict_scroll(
        &self,
        request: &ActionRequest,
        observed: Observation,
    ) -> Result<ActionOutcome, BackendError> {
        let (dx, dy) = scroll_deltas(request)?;
        let web = hosts_chromium_engine(&observed.window);
        let unsupported_target = || {
            if web {
                background_unavailable(
                    "Select one fully visible, named region of web text rows for vertical scrolling",
                )
            } else {
                unavailable()
            }
        };
        let (direction, distance) = Direction::from_lines(dx, dy).ok_or_else(unsupported_target)?;
        let node = request
            .resolved_element
            .as_ref()
            .filter(|n| {
                if web {
                    n.role == "group" && n.name.as_ref().is_some_and(|name| !name.trim().is_empty())
                } else {
                    n.role == "pane"
                }
            })
            .ok_or_else(unsupported_target)?;
        let rect = element_desktop_rect(
            request,
            node.bounds.as_ref().ok_or_else(unsupported_target)?,
        )?;
        let viewport = [rect.x, rect.y, rect.width, rect.height];
        let pid = observed.window.pid;
        let area = self.retained(pid, node.backend_ref.as_deref())?;
        let by_point = request.arguments.get("x").is_some();
        let point = if web && by_point {
            let number = |name: &str| {
                request.arguments[name]
                    .as_f64()
                    .ok_or_else(unsupported_target)
            };
            Some(crate::coords::action_point_to_desktop(
                (number("x")?, number("y")?),
                request.resolved_capture.as_ref(),
            )?)
        } else {
            None
        };
        let sent = Arc::new(AtomicBool::new(false));
        let writing = sent.clone();
        let result = self
            .inner
            .lanes
            .run(pid, ACTION_WAIT, move |context, guard| {
                let front = windows::front_process_pid()
                    .filter(|p| *p != pid)
                    .ok_or_else(unavailable)?;
                if web {
                    use crate::ax::scroll::{BackgroundScroll, Region};
                    let region = Region {
                        observed: &observed,
                        root: &area,
                        frame: viewport,
                        point,
                        front,
                    };
                    return match region.reveal(context, guard, &writing, direction, distance)? {
                        BackgroundScroll::Moved { message }
                        | BackgroundScroll::AtBoundary { message } => Ok(actions::success(message)),
                        BackgroundScroll::Unavailable(reason) => {
                            Err(background_unavailable(&reason))
                        }
                    };
                }
                let before = Bar::inspect(&area, viewport, guard)?;
                if by_point {
                    exclude_nested_pane(&before.document, guard)?;
                }
                let range =
                    scroll_range(direction, viewport, &[before.content]).ok_or_else(unavailable)?;
                let next = plan(direction, distance, range, before.value)?;
                observed.validate(context, guard, Some(&area), None)?;
                // Recheck identity after walking the live document and window.
                if Bar::inspect(&area, viewport, guard)? != before {
                    return Err(stale("scroll bar or content changed"));
                }
                if !permissions::status().accessibility {
                    return Err(permissions::missing_permission_error(
                        Permission::Accessibility,
                    ));
                }
                if windows::front_process_pid() != Some(front) {
                    return Err(unavailable());
                }
                let Some(next) = next else {
                    return Ok(actions::success(
                        "Nothing was scrolled. Already at the requested edge.".into(),
                    ));
                };
                guard.begin_write()?;
                writing.store(true, Ordering::SeqCst);
                guard.ensure_wanted()?;
                read(
                    before
                        .bar
                        .set_attribute(&cf_string("AXValue"), &cf_number(next)),
                )?;
                std::thread::sleep(SETTLE);
                let after = Bar::inspect(&area, viewport, guard)?;
                if before.bar != after.bar
                    || before.document != after.document
                    || scroll_bar_progress(before.value, after.value, 0.0, 1.0, direction, range)
                        .is_none()
                    || after.content[1] == before.content[1]
                    || (after.content[1] < before.content[1]) != (direction == Direction::Down)
                {
                    return Err(unavailable());
                }
                guard.confirm_effect();
                Ok(actions::success(
                    "Verified scroll bar and document movement through macOS Accessibility.".into(),
                ))
            })
            .await;
        match result {
            Err(_) if sent.load(Ordering::SeqCst) => Err(BackendError::new(
                BackendErrorCode::CuaActionOutcomeUnknown,
                "Could not verify the scroll after a possible write. Observe again before continuing.",
            )),
            other => other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_complete_walk_at_the_document_limit_is_allowed() {
        let walk = |count: usize| inspect_document(count - 1, |n| Ok((vec![0; n], false)));
        assert!(walk(DOCUMENT_LIMIT - 1).is_ok());
        assert!(walk(DOCUMENT_LIMIT).is_ok());
        assert!(walk(DOCUMENT_LIMIT + 1).is_err());
        assert!(inspect_document((), |_| Ok((vec![], true))).is_err());
    }

    #[test]
    fn only_a_confirmed_vertical_edge_is_a_no_op() {
        assert_eq!(plan(Direction::Up, 30., 100., 0.).unwrap(), None);
        assert_eq!(plan(Direction::Down, 30., 100., 1.).unwrap(), None);
        assert_eq!(plan(Direction::Down, 30., 100., 0.).unwrap(), Some(0.3));
        assert!(plan(Direction::Right, 30., 100., 0.).is_err());
        assert!(plan(Direction::Down, 30., 0., 0.).is_err());
        assert!(plan(Direction::Up, 30., 100., 0.001).is_err());
    }
}
