//! A notification only schedules a read. The identity-bound transition from
//! the observed baseline to the requested value is the evidence.
use super::*;
use crate::element::{as_bool, as_f64, as_string};
use crate::identity::Stamp;
use crate::lane::{JobGuard, LaneContext, PRESS_ERR};
use crate::observer::Observer;
use crate::ownership::descends_from;
use crate::target::Observation;
use sky_cua_platform::model::MacEffectOutcome;
use sky_cua_platform::process::darwin::ProcessGeneration;
use std::sync::atomic::{AtomicU8, AtomicU64};

const FALLBACK: Duration = Duration::from_millis(16);
const MAX_READS: u32 = 96;
static REVISION: AtomicU64 = AtomicU64::new(1);

#[derive(PartialEq)]
enum State {
    Text(String),
    Selected(bool),
}

impl State {
    fn text(s: Option<&str>) -> Result<Self, BackendError> {
        s.filter(|v| (1..=256).contains(&v.len()))
            .map(|v| Self::Text(v.to_owned()))
            .ok_or_else(|| stale("missing or oversized effect evidence"))
    }
}

pub(super) struct Target {
    element: AxElement,
    stamp: Option<Stamp>,
    owner: ProcessGeneration,
    before: State,
    expected: State,
}

impl Target {
    pub(super) fn bind(
        ax: &AxRuntime,
        snapshot: &AppStateSnapshot,
        observed: &Observation,
        action: AxRef,
        owner: ProcessGeneration,
        effect: &MacEffect,
        prior_title: Option<&str>,
    ) -> Result<Self, BackendError> {
        effect.validate().map_err(unsupported)?;
        if observed.scope.attached.is_some() || observed.scope.modal {
            return Err(unsupported(
                "Effect verification requires an unobstructed document window",
            ));
        }
        let (index, expected) = match effect {
            MacEffect::WindowTitle { expected } => {
                let title =
                    prior_title.or_else(|| snapshot.focused_app.as_ref()?.window_title.as_deref());
                return Ok(Self {
                    element: observed.scope.root.clone(),
                    stamp: None,
                    owner,
                    before: State::text(title)?,
                    expected: State::Text(expected.clone()),
                });
            }
            MacEffect::Value {
                element_index,
                expected,
            } => (*element_index, State::Text(expected.clone())),
            MacEffect::Selected {
                element_index,
                expected,
            } => (*element_index, State::Selected(*expected)),
        };
        let node = control(&snapshot.elements, index)?;
        let reference = node
            .backend_ref
            .as_deref()
            .and_then(AxRef::parse)
            .filter(|r| {
                r.index == index && r.pid == action.pid && r.generation == action.generation
            })
            .ok_or_else(|| stale("effect requires the same observed tree"))?;
        let (element, stamp, generation) = ax
            .inner
            .refs
            .lock()
            .ok()
            .and_then(|refs| refs.bound(&reference))
            .ok_or_else(|| stale("effect reference expired"))?;
        if generation != owner
            || node
                .state_flags
                .iter()
                .any(|f| matches!(f.as_str(), "password" | "protection_unknown" | "offscreen"))
        {
            return Err(stale("invalid effect owner or control"));
        }
        let before = match expected {
            State::Selected(_) => State::Selected(node.state_flags.iter().any(|f| f == "selected")),
            State::Text(_) => {
                if !stamp.supports_effect_value() {
                    return Err(unsupported(
                        "Value checks require static text or a numeric control",
                    ));
                }
                State::text(node.value.as_deref().or(node.name.as_deref()))?
            }
        };
        Ok(Self {
            element,
            stamp: Some(stamp),
            owner,
            before,
            expected,
        })
    }

    fn notifications(&self) -> &'static [&'static str] {
        match (&self.stamp, &self.expected) {
            (None, _) => &["AXTitleChanged"],
            (_, State::Selected(_)) => &["AXSelectedChildrenChanged", "AXSelectedRowsChanged"],
            _ => &["AXValueChanged"],
        }
    }

    fn read(&self, deadline: Instant) -> Result<State, BackendError> {
        let attr = match (&self.stamp, &self.expected) {
            (None, _) => "AXTitle",
            (_, State::Selected(_)) => "AXSelected",
            _ => "AXValue",
        };
        if let Some(stamp) = &self.stamp {
            stamp.verify_until(&self.element, deadline)?;
            if !crate::unprotected_element(&self.element)? {
                return Err(stale("effect evidence became protected"));
            }
        }
        let value = self
            .element
            .copy_attribute(&cf_string(attr))
            .map_err(|_| stale("effect evidence unavailable"))?;
        if self.stamp.is_some() && !crate::unprotected_element(&self.element)? {
            return Err(stale("effect evidence became protected while reading"));
        }
        if let State::Selected(_) = self.expected {
            return as_bool(&value)
                .map(State::Selected)
                .ok_or_else(|| stale("selection unavailable"));
        }
        if let Some(number) = as_f64(&value).filter(|n| n.is_finite())
            && self.stamp.is_some()
        {
            return Ok(State::Text(number.to_string()));
        }
        let text = value
            .downcast_ref::<objc2_core_foundation::CFString>()
            .filter(|s| s.length() <= 256)
            .and_then(|_| as_string(&value));
        State::text(text.as_deref())
    }

    fn validate(
        &self,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        observed: &Observation,
        press: Option<(&AxElement, &Stamp)>,
        deadline: Instant,
    ) -> Result<(), BackendError> {
        // A getter can change focus, detach a control or install a sheet.
        // Recheck the evidence and its window after reading at both boundaries.
        guard.ensure_wanted()?;
        if let Some(stamp) = &self.stamp {
            stamp.verify_until(&self.element, deadline)?;
            if !descends_from(&self.element, &observed.scope.root, guard)?
                || !crate::unprotected_element(&self.element)?
            {
                return Err(stale("effect evidence left its window or became protected"));
            }
        }
        // A successful press may rename, disable or remove its own button.
        // Only the pre-write check requires it to remain available.
        if let Some((control, stamp)) = press {
            stamp.verify_until(control, deadline)?;
        }
        let control = press.map(|(control, _)| control);
        if observed.validate(context, guard, control, None)? != Some(context.pid)
            || crate::windows::front_process_pid() != Some(context.pid)
            || crate::process_generation(self.owner.pid) != Some(self.owner)
            || !permissions::accessibility()
        {
            return Err(stale("effect window lost focus, ownership or permission"));
        }
        guard.ensure_wanted()
    }

    pub(super) fn watch(&self, context: &LaneContext, deadline: Instant) -> Watch<'_> {
        let observer =
            Observer::subscribe(context.pid, &context.app, deadline, self.notifications());
        Watch {
            target: self,
            observer,
            deadline,
        }
    }
}

pub(super) struct Watch<'a> {
    target: &'a Target,
    observer: Option<Observer>,
    deadline: Instant,
}

impl Watch<'_> {
    pub(super) fn baseline(&self, guard: &JobGuard<'_>) -> Result<(), BackendError> {
        guard.ensure_wanted()?;
        if self.target.before == self.target.expected
            || self.target.read(self.deadline)? != self.target.before
        {
            return Err(stale("effect already present or baseline changed"));
        }
        guard.ensure_wanted()
    }

    pub(super) fn before_press(
        &self,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        observed: &Observation,
        control: &AxElement,
        stamp: &Stamp,
    ) -> Result<(), BackendError> {
        self.target.validate(
            context,
            guard,
            observed,
            Some((control, stamp)),
            self.deadline,
        )
    }

    fn wait(&self, guard: &JobGuard<'_>, press_status: Option<&AtomicU8>) -> Option<bool> {
        let until = self.deadline.min(Instant::now() + FALLBACK);
        while Instant::now() < until {
            if guard.is_abandoned()
                || press_status.is_some_and(|s| s.load(Ordering::Acquire) == PRESS_ERR)
            {
                return None;
            }
            let slice = until
                .saturating_duration_since(Instant::now())
                .min(Duration::from_millis(4));
            if let Some(observer) = &self.observer {
                observer.wait(slice);
                let dirty = observer.take();
                // Lists post selection changes on the container. This observer
                // subscribes only to selection notifications for that predicate.
                // A wake always leads to a read of the original element.
                if dirty.targets.contains(&self.target.element)
                    || (matches!(self.target.expected, State::Selected(_))
                        && !dirty.targets.is_empty())
                {
                    return Some(false);
                }
            } else {
                std::thread::sleep(slice);
            }
        }
        Some(true)
    }

    pub(super) fn verify(
        &self,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        observed: &Observation,
    ) -> MacEffectReceipt {
        self.verify_with_press(context, guard, observed, None)
    }

    pub(super) fn verify_with_press(
        &self,
        context: &LaneContext,
        guard: &JobGuard<'_>,
        observed: &Observation,
        press_status: Option<&AtomicU8>,
    ) -> MacEffectReceipt {
        let mut receipt = MacEffectReceipt {
            outcome: MacEffectOutcome::Unknown,
            possible_write: true,
            revision: 0,
            reads: 0,
            fallback_reads: 0,
        };
        let press_failed = || press_status.is_some_and(|s| s.load(Ordering::Acquire) == PRESS_ERR);
        while !guard.is_abandoned() && !press_failed() && receipt.reads < MAX_READS {
            if receipt.reads != 0 {
                let Some(fallback) = self.wait(guard, press_status) else {
                    break;
                };
                if guard.is_abandoned() || press_failed() {
                    break;
                }
                receipt.fallback_reads += u32::from(fallback);
            }
            receipt.reads += 1;
            let Ok(value) = self.target.read(self.deadline) else {
                break;
            };
            receipt.revision = REVISION.fetch_add(1, Ordering::Relaxed);
            if value == self.target.before {
                continue;
            }
            if value != self.target.expected {
                break;
            }
            sky_cua_platform::effect_trace::record(
                0,
                sky_cua_platform::effect_trace::Event::AxEffectRead,
            );
            if !press_failed()
                && self
                    .target
                    .validate(context, guard, observed, None, self.deadline)
                    .is_ok()
                && !press_failed()
            {
                receipt.outcome = MacEffectOutcome::Verified;
                guard.confirm_effect();
            }
            break;
        }
        receipt
    }
}
