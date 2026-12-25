//! The menu commands of an observed Mac window's application (`mac.menu.v1`).
use serde::{Deserialize, Serialize};

/// One command, in menu order. Its position in `MacMenu::commands` is what
/// `MacOperation::PressMenu` names.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MacMenuCommand {
    /// Titles from the menu bar down, such as `["File", "Export as PDF…"]`.
    pub path: Vec<String>,
    /// Whether the application offered the command when this was read.
    pub enabled: bool,
    /// The mark beside a command that is on, usually a check mark.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mark: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shortcut: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MacMenu {
    pub menu_id: String,
    /// The observed window had the keyboard focus of the frontmost application.
    /// Otherwise `enabled` and `mark` can describe another window.
    pub focused: bool,
    /// False when the application did not answer for part of its menus.
    pub complete: bool,
    pub commands: Vec<MacMenuCommand>,
}
