//! The menu bar of an observed window's application: list its commands, then
//! press one of them.
//!
//! An application has one menu bar for all its windows, and a command acts on
//! whichever window has the focus. A press therefore names a listed command
//! and an observed window, and checks both again. Titles are part of that
//! check because one item can change what it does: TextEdit's "Make Plain
//! Text" and "Make Rich Text" are the same item.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use objc2_core_foundation::CFType;
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{ActionOutcome, MacMenu, MacMenuCommand};
use sky_cua_platform::process::darwin::{ProcessGeneration, process_generation};
use sky_cua_platform::snapshot::new_snapshot_id;

use crate::actions::{begin_write, success};
use crate::element::{
    AxElement, AxErr, as_bool, as_elements_capped, as_i64, as_string, cf_string, cf_strings,
};
use crate::lane::{DEADLINE_GRACE, JobGuard, LaneContext};
use crate::ownership::optional_element;
use crate::target::{Observation, stale};
use crate::tree::ax_error;
use crate::{ACTION_WAIT, AxRuntime, input, unprotected_element, windows};

/// A browser's history and bookmarks can fill its menus with thousands of
/// items. What does not fit is reported through `MacMenu::complete`.
const LIST_TIME: Duration = Duration::from_secs(3);
const LIST_ITEMS: usize = 20_000;
/// Lists kept for a later press.
const KEPT: usize = 8;

/// One element between the menu bar and a command, with the title it had.
#[derive(Clone)]
struct Step {
    element: AxElement,
    title: Option<String>,
}

#[derive(Clone)]
struct Command {
    above: Arc<Vec<Step>>,
    item: Step,
    identifier: Option<String>,
    /// Pressing a marked item usually turns something off.
    mark: Option<String>,
}

pub(super) struct ObservedMenu {
    id: String,
    owner: ProcessGeneration,
    commands: Vec<Command>,
}

fn refused(code: BackendErrorCode, message: &str) -> BackendError {
    BackendError::new(code, message)
}

fn changed() -> BackendError {
    refused(
        BackendErrorCode::SnapshotStale,
        "macOS menu changed; list its commands again",
    )
}

struct Item {
    role: String,
    title: Option<String>,
    enabled: Option<bool>,
    children: Vec<AxElement>,
    whole: bool,
    identifier: Option<String>,
    mark: Option<String>,
    key: Option<String>,
    modifiers: Option<i64>,
}

fn read(element: &AxElement) -> Result<Item, AxErr> {
    let values = element.copy_multiple(&cf_strings(&[
        "AXRole",
        "AXTitle",
        "AXEnabled",
        "AXChildren",
        "AXIdentifier",
        "AXMenuItemMarkChar",
        "AXMenuItemCmdChar",
        "AXMenuItemCmdModifiers",
    ]))?;
    let get = |index: usize| -> Result<Option<&CFType>, AxErr> {
        match values.get(index) {
            Some(Ok(value)) => Ok(Some(value)),
            Some(Err(error)) if error.is_unsupported() => Ok(None),
            Some(Err(error)) => Err(*error),
            None => Err(AxErr::FAILURE),
        }
    };
    let text = |index| Ok(get(index)?.and_then(as_string).filter(|s| !s.is_empty()));
    let (children, cut) = get(3)?.map_or_else(Default::default, |list| {
        as_elements_capped(list, LIST_ITEMS)
    });
    Ok(Item {
        role: text(0)?.ok_or(AxErr::FAILURE)?,
        title: text(1)?,
        enabled: get(2)?.and_then(as_bool),
        children,
        whole: !cut,
        identifier: text(4)?,
        mark: text(5)?,
        key: text(6)?,
        modifiers: get(7)?.and_then(as_i64),
    })
}

/// The shortcut as a user would name it, or nothing when part of it has no
/// plain name.
fn shortcut(key: &str, modifiers: i64) -> Option<String> {
    // Carbon's menu modifiers. Command is implied unless bit 3 is set.
    const NAMES: [(i64, &str); 3] = [(4, "Ctrl"), (2, "Option"), (1, "Shift")];
    if !(0..16).contains(&modifiers) {
        return None;
    }
    let mut chars = key.chars();
    let (first, None) = (chars.next()?, chars.next()) else {
        return None;
    };
    let name = match first {
        '\u{f700}' => "Up".into(),
        '\u{f701}' => "Down".into(),
        '\u{f702}' => "Left".into(),
        '\u{f703}' => "Right".into(),
        '\u{f704}'..='\u{f70f}' => format!("F{}", first as u32 - 0xf703),
        '\r' => "Return".into(),
        '\t' => "Tab".into(),
        '\u{1b}' => "Escape".into(),
        '\u{8}' | '\u{7f}' => "Delete".into(),
        ' ' => "Space".into(),
        c if c.is_control() || ('\u{e000}'..='\u{f8ff}').contains(&c) => return None,
        c => c.to_ascii_uppercase().to_string(),
    };
    let mut parts: Vec<&str> = NAMES
        .iter()
        .filter(|(bit, _)| modifiers & bit != 0)
        .map(|(_, name)| *name)
        .collect();
    if modifiers & 8 == 0 {
        parts.push("Cmd");
    }
    parts.push(&name);
    Some(parts.join("+"))
}

struct Listing {
    commands: Vec<Command>,
    shown: Vec<MacMenuCommand>,
    complete: bool,
}

fn list(bar: AxElement, guard: &JobGuard<'_>) -> Result<Listing, BackendError> {
    let deadline = Instant::now() + LIST_TIME;
    let mut listing = Listing {
        commands: Vec::new(),
        shown: Vec::new(),
        complete: true,
    };
    let mut left = LIST_ITEMS;
    let mut pending = vec![(bar, Arc::new(Vec::<Step>::new()), true)];
    while let Some((element, above, offered)) = pending.pop() {
        guard.ensure_wanted()?;
        if left == 0 || Instant::now() >= deadline {
            listing.complete = false;
            break;
        }
        left -= 1;
        let item = match read(&element) {
            Ok(item) => item,
            // An application can rebuild one menu while another is read.
            Err(error) => {
                listing.complete = false;
                if error.is_timeout() {
                    break;
                }
                continue;
            }
        };
        listing.complete &= item.whole;
        let step = Step {
            element,
            title: item.title,
        };
        if item.role == "AXMenuItem" && item.children.is_empty() {
            // A separator has no title.
            let Some(title) = step.title.clone() else {
                continue;
            };
            listing.shown.push(MacMenuCommand {
                path: above
                    .iter()
                    .filter_map(|s| s.title.clone())
                    .chain([title])
                    .collect(),
                enabled: offered && item.enabled == Some(true),
                mark: item.mark.clone(),
                shortcut: item
                    .key
                    .and_then(|key| shortcut(&key, item.modifiers.unwrap_or(0))),
            });
            listing.commands.push(Command {
                above,
                item: step,
                identifier: item.identifier,
                mark: item.mark,
            });
            continue;
        }
        // The first menu is the Apple menu. It belongs to macOS, not to the
        // application, and holds Shut Down, Restart and Log Out.
        let skip = usize::from(item.role == "AXMenuBar");
        let above = Arc::new(above.iter().cloned().chain([step]).collect::<Vec<_>>());
        let offered = offered && item.enabled != Some(false);
        pending.extend(
            item.children
                .into_iter()
                .skip(skip)
                .rev()
                .map(|child| (child, Arc::clone(&above), offered)),
        );
    }
    Ok(listing)
}

impl Command {
    /// The command is still where it was listed, with the same titles and mark.
    fn check(&self, app: &AxElement, guard: &JobGuard<'_>) -> Result<(), BackendError> {
        let read = |step: &Step| {
            guard.ensure_wanted()?;
            read(&step.element).map_err(|error| match error {
                AxErr::INVALID_ELEMENT => changed(),
                error => ax_error(error, "menu"),
            })
        };
        let bar = optional_element(app, "AXMenuBar")?;
        if bar.as_ref() != self.above.first().map(|step| &step.element) {
            return Err(changed());
        }
        let below = self.above.iter().skip(1).chain([&self.item]);
        let mut offered = true;
        for (step, next) in self.above.iter().zip(below) {
            let item = read(step)?;
            if item.title != step.title || !item.children.contains(&next.element) {
                return Err(changed());
            }
            offered &= item.enabled != Some(false);
        }
        let item = read(&self.item)?;
        if item.role != "AXMenuItem"
            || item.title != self.item.title
            || item.identifier != self.identifier
            || item.mark != self.mark
            || !item.children.is_empty()
        {
            return Err(changed());
        }
        if !offered || item.enabled != Some(true) {
            return Err(refused(
                BackendErrorCode::ActionUnsupportedForEnvironment,
                "The menu command is not enabled. Nothing was pressed.",
            ));
        }
        Ok(())
    }
}

fn has_focus(
    context: &LaneContext,
    guard: &JobGuard<'_>,
    observed: &Observation,
) -> Result<bool, BackendError> {
    Ok(windows::front_process_pid() == Some(context.pid)
        && match optional_element(&context.app, "AXFocusedWindow")? {
            Some(window) => observed.scope.owns_focus(&window, guard)?,
            None => false,
        })
}

impl AxRuntime {
    /// Lists the commands in the menu bar of the observed window's application.
    pub async fn menu(&self, snapshot: &str, window: u32) -> Result<MacMenu, BackendError> {
        let observed = self.observed_window(Some(snapshot), window)?;
        let pid = observed.window.pid;
        let owner = process_generation(pid as u32).ok_or_else(|| stale("process ended"))?;
        let (listing, focused) = self
            .inner
            .lanes
            .run(pid, LIST_TIME + DEADLINE_GRACE, move |context, guard| {
                if !windows::candidates_for(Some(pid))
                    .iter()
                    .any(|w| w.window_id == window)
                {
                    return Err(stale("window changed owner or closed"));
                }
                let bar = optional_element(&context.app, "AXMenuBar")?.ok_or_else(|| {
                    refused(
                        BackendErrorCode::ActionUnsupportedForEnvironment,
                        "The application has no menu bar",
                    )
                })?;
                Ok((list(bar, guard)?, has_focus(context, guard, &observed)?))
            })
            .await?;
        if process_generation(owner.pid) != Some(owner) {
            return Err(stale("process changed during menu read"));
        }
        let menu = MacMenu {
            menu_id: new_snapshot_id(),
            focused,
            complete: listing.complete,
            commands: listing.shown,
        };
        if let Ok(mut menus) = self.inner.menus.lock() {
            keep(
                &mut menus,
                ObservedMenu {
                    id: menu.menu_id.clone(),
                    owner,
                    commands: listing.commands,
                },
            );
        }
        Ok(menu)
    }

    /// Fails unless `command` was listed for this running process.
    pub fn listed_command(
        &self,
        menu: &str,
        window: &sky_cua_platform::model::FocusedApp,
        command: usize,
    ) -> Result<(), BackendError> {
        self.command(menu, window.pid, command).map(|_| ())
    }

    fn command(
        &self,
        menu: &str,
        pid: Option<u32>,
        command: usize,
    ) -> Result<(ProcessGeneration, Command), BackendError> {
        let menus = self.inner.menus.lock().map_err(|_| changed())?;
        let menu = menus
            .iter()
            .find(|m| m.id == menu && Some(m.owner.pid) == pid)
            .filter(|m| process_generation(m.owner.pid) == Some(m.owner))
            .ok_or_else(changed)?;
        let command = menu.commands.get(command).ok_or_else(|| {
            refused(
                BackendErrorCode::InvalidRequest,
                "command is not in this menu list",
            )
        })?;
        Ok((menu.owner, command.clone()))
    }

    /// Presses a listed command. The observed window must already have the
    /// focus. Success means that the application acknowledged the press.
    pub async fn press_menu(
        &self,
        snapshot: &str,
        window: u32,
        menu: &str,
        command: usize,
    ) -> Result<ActionOutcome, BackendError> {
        let observed = self.observed_window(Some(snapshot), window)?;
        let pid = observed.window.pid;
        let (owner, command) = self.command(menu, u32::try_from(pid).ok(), command)?;
        let sent = Arc::new(AtomicBool::new(false));
        let writing = Arc::clone(&sent);
        self.inner
            .lanes
            .run(pid, ACTION_WAIT, move |context, guard| {
                observed.validate(context, guard, None, None)?;
                command.check(&context.app, guard)?;
                // A command such as Paste goes to the focused control, like a key.
                // An application without one can still run its commands.
                if let Some(focus) = optional_element(&context.app, "AXFocusedUIElement")?
                    && !unprotected_element(&focus)?
                {
                    return Err(refused(
                        BackendErrorCode::ActionUnsupportedForEnvironment,
                        "Cannot verify that the keyboard recipient is unprotected.",
                    ));
                }
                if !has_focus(context, guard, &observed)? {
                    return Err(stale("focus left the observed window"));
                }
                if process_generation(owner.pid) != Some(owner) {
                    return Err(stale("process incarnation changed"));
                }
                input::check_keyboard()?;
                begin_write(&writing, guard)?;
                command
                    .item
                    .element
                    .perform(&cf_string("AXPress"))
                    .map_err(|error| ax_error(error, "menu command"))?;
                Ok(success(
                    "Accessibility acknowledged the menu command.".into(),
                ))
            })
            .await
            .map_err(|error| {
                if sent.load(Ordering::SeqCst) {
                    refused(
                        BackendErrorCode::CuaActionOutcomeUnknown,
                        "The menu command may have run. Observe again before continuing.",
                    )
                } else {
                    error
                }
            })
    }
}

fn keep(menus: &mut VecDeque<ObservedMenu>, menu: ObservedMenu) {
    menus.push_back(menu);
    if menus.len() > KEPT {
        menus.pop_front();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_shortcuts_the_way_people_do() {
        for (key, modifiers, name) in [
            ("s", 0, Some("Cmd+S")),
            ("S", 1, Some("Shift+Cmd+S")),
            ("f", 4, Some("Ctrl+Cmd+F")),
            ("v", 3, Some("Option+Shift+Cmd+V")),
            ("\u{f700}", 0, Some("Cmd+Up")),
            ("\u{f704}", 8, Some("F1")),
            ("\u{f70f}", 0, Some("Cmd+F12")),
            ("\u{8}", 0, Some("Cmd+Delete")),
            (" ", 12, Some("Ctrl+Space")),
            ("ß", 0, Some("Cmd+ß")),
            // Neither a guess nor half a shortcut.
            ("\u{f739}", 0, None),
            ("s", 16, None),
            ("ab", 0, None),
            ("", 0, None),
        ] {
            assert_eq!(shortcut(key, modifiers).as_deref(), name, "{key:?}");
        }
    }
}
