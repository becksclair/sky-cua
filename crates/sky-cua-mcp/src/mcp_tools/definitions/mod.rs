//! MCP tool definitions: the host-facing tool registry with input schemas
//! and annotations. Split from `mcp_tools.rs` along the contract-family
//! boundary; dispatch and response shaping stay in the parent module.

use std::collections::{BTreeMap, BTreeSet};

use serde_json::{Map, Value, json};
use sky_cua_platform::{Env, config::AgentSurfacePolicy, model::BROWSER_EVAL_ENV};

const BROWSER_RANKING_ENV: &str = "SKY_CUA_BROWSER_RANKING";

use super::annotations::{
    LOCAL_DESTRUCTIVE_ACTION, LOCAL_NAVIGATION_ACTION, LOCAL_STATEFUL_ACTION, READ_ONLY_TOOL,
    ToolAnnotations,
};
use crate::mcp_server::ModelSessionInfo;

mod browser;
mod common;
#[cfg(test)]
mod contract_fixtures;
mod desktop;
#[cfg(test)]
mod fixture_tests;
mod phone;
mod status;

use browser::*;
pub(crate) use common::schema_accepts;
use common::*;
use desktop::*;
use phone::*;
use status::*;

#[derive(Debug, Clone, Eq, PartialEq)]
pub(crate) enum McpConfigDiagnostic {
    InvalidBrowserEval { value: String },
    BrowserRankingValueInvalid { value: String },
    InvalidModelSupportsImages { value: String },
}

#[derive(Debug, Clone)]
pub(crate) struct McpProcessConfig {
    pub(crate) browse: bool,
    pub(crate) browser_eval_enabled: bool,
    pub(crate) browser_ranking_enabled: bool,
    pub(crate) surfaces: AgentSurfacePolicy,
    pub(crate) model_supports_images_override: Option<bool>,
    pub(crate) desktop_launch: DesktopLaunchSurface,
    #[allow(dead_code)]
    pub(crate) diagnostics: Vec<McpConfigDiagnostic>,
}

/// Which `desktop_launch_app` contract this process offers.
#[derive(Debug, Clone, Copy, Default, Eq, PartialEq)]
pub(crate) enum DesktopLaunchSurface {
    /// Linux isolated desktop: `command` plus `args`, refused outside the
    /// isolated session.
    #[default]
    IsolatedCommand,
    /// Shared macOS session: one installed app by `bundle_id`, advertised
    /// only when the machine-level opt-in is on.
    MacosBundle { enabled: bool },
}

impl DesktopLaunchSurface {
    /// The surface for this host, with the macOS opt-in read now.
    pub(crate) fn for_host(env: &Env) -> Self {
        if cfg!(target_os = "macos") {
            Self::MacosBundle {
                enabled: sky_cua_platform::config::resolved_macos_app_launch_with_env(env).is_ok(),
            }
        } else {
            Self::IsolatedCommand
        }
    }
}

#[derive(Debug, Clone, Copy, Eq, PartialEq)]
pub(crate) enum InactiveToolReason {
    BrowserEvalDisabled,
    BrowserRankingDisabled,
    MacosAppLaunchOptInMissing,
}

#[derive(Debug, Clone)]
pub(crate) struct McpToolRegistry {
    pub(crate) browser_eval_enabled: bool,
    pub(crate) desktop_launch: DesktopLaunchSurface,
    /// Advertised tool definitions sent to the host (`tools/list`). Their input
    /// schemas are flattened: no top-level `allOf`/`oneOf`/`anyOf`/`not`, which
    /// the Anthropic Messages API rejects (and Claude Code then drops the tool).
    tools: Value,
    /// Rich per-tool input schemas carrying the discriminated-union/exact-branch
    /// constraints. These are NOT advertised; they back `validate_arguments` so
    /// vague or cross-branch calls are still rejected at dispatch time.
    validation_schemas: BTreeMap<String, Value>,
    active_names: BTreeSet<String>,
    inactive_names: BTreeSet<String>,
}

impl McpToolRegistry {
    pub(crate) fn tools_list_result(&self) -> Value {
        json!({
            "tools": self.tools.clone()
        })
    }

    pub(crate) fn contains(&self, name: &str) -> bool {
        self.active_names.contains(name)
    }

    pub(crate) fn inactive_reason(&self, name: &str) -> Option<InactiveToolReason> {
        if !self.inactive_names.contains(name) {
            return None;
        }
        match name {
            "browser_eval" => Some(InactiveToolReason::BrowserEvalDisabled),
            "browser_rank" => Some(InactiveToolReason::BrowserRankingDisabled),
            "desktop_launch_app" => Some(InactiveToolReason::MacosAppLaunchOptInMissing),
            _ => None,
        }
    }

    pub(crate) fn validate_arguments(&self, name: &str, arguments: &Value) -> Result<(), String> {
        let Some(schema) = self.validation_schemas.get(name) else {
            return Err(format!("missing input schema for {name}"));
        };
        if schema_accepts(schema, arguments) {
            Ok(())
        } else {
            Err(schema_rejection_message(name, arguments))
        }
    }
}

fn schema_rejection_message(name: &str, arguments: &Value) -> String {
    let mut message = format!("arguments do not match the input schema for {name}");
    if let Some(hint) = schema_rejection_hint(name, arguments) {
        message.push_str(". Hint: ");
        message.push_str(hint);
    }
    message
}

fn schema_rejection_hint(name: &str, arguments: &Value) -> Option<&'static str> {
    match name {
        "status" => Some(
            "`status` expects top-level `component` set to `browser`, `phone`, \
             `phone_companion`, or `session_presence`; only phone status accepts \
             `refresh_devices`, and phone_companion status may include `session_id`.",
        ),
        "list_resources" => Some(
            "`list_resources` expects a valid top-level `surface`/`resource` pair. \
             Phone `apps` and `current_app` require top-level `session_id`; browser \
             `tabs` accepts only `target`, `url_contains`, `title_contains`, and \
             `limit` (limit caps the returned tab list); desktop resources do not \
             accept phone or browser fields.",
        ),
        "observe" => Some(
            "`observe` expects one surface branch: desktop uses desktop observation \
             fields, browser requires top-level `tab_id`, and phone requires \
             `session_id`, `device_id`, or `alias` (alias from [phone.aliases], e.g. \"phone\", \"tablet\") — never combine them; do not mix fields from another surface. The \
             browser branch accepts only `surface`, `tab_id`, `target`, `text_limit`, \
             `element_query`, `element_offset`, `element_limit`, and `capture_timeout_ms`. \
             Every successful \
             observe returns a canonical AppShot; image-capable hosts also receive \
             its image attachment.",
        ),
        "capture_screen" => Some(
            "`capture_screen` is only for browser or phone. Browser capture requires \
             top-level `surface=\"browser\"` and `tab_id`; phone capture requires \
             `surface=\"phone\"` and `session_id`, `device_id`, or `alias`. Use `capture_desktop` for \
             desktop screenshots.",
        ),
        "phone_pointer" if phone_snapshot_id_contains_embedded_fields(arguments) => Some(
            "`phone_snapshot_id` must be only the opaque snapshot id string; put \
             `operation`, `session_id`, coordinates, and `use_device_coordinates` as \
             separate top-level JSON keys.",
        ),
        "phone_pointer" => Some(
            "`phone_pointer` expects one flat JSON object. For tap, provide top-level \
             `operation`, `session_id` (or `device_id`/`alias` from [phone.aliases] — never combine), `x`, `y`, and either `phone_snapshot_id` or \
             `use_device_coordinates=true`.",
        ),
        "browser_scroll" => Some(
            "`browser_scroll` expects top-level `tab_id` plus non-zero `delta_x` or \
             `delta_y`. Omit `x` and `y` for viewport scroll.",
        ),
        "browser_input" => Some(
            "`browser_input` expects one flat JSON object with top-level `operation` \
             and `tab_id`; click uses top-level `x`/`y`, while type_text uses \
             top-level `text`.",
        ),
        "browser_open" => Some(
            "`browser_open` creates a new claimed tab. Omit `url` or use a top-level \
             HTTP(S) URL or `about:blank`; it returns the `tab_id` for later calls.",
        ),
        "browser_navigate" => Some(
            "`browser_navigate` expects top-level `tab_id` plus `url`; URL must be \
             HTTP(S) or exactly `about:blank`.",
        ),
        "browser_claim_tab" | "browser_move_mouse" | "browser_eval" => Some(
            "Browser tools expect top-level `tab_id` from `browser_open` or \
             `list_resources(surface=\"browser\", resource=\"tabs\")` after claiming \
             an existing tab.",
        ),
        "capture_desktop" => Some(
            "`capture_desktop` expects one flat JSON object and captures a single \
             screen. Omit selectors to capture the main display, or pass one window \
             selector or one display selector \
             (`display_id`/`display_name`/`display_index`) to target a specific \
             window or non-main monitor; do not mix them.",
        ),
        "activate_window" => Some(
            "`activate_window` expects one top-level window selector such as \
             `window_id`, `pid`, `app_id`, `wm_class`, `title`, or a terminal \
             selector from `list_resources(surface=\"desktop\", resource=\"windows\")`.",
        ),
        "desktop_pointer" if desktop_snapshot_id_contains_embedded_fields(arguments) => Some(
            "`snapshot_id` must be only the opaque desktop snapshot id string; put \
             `operation`, coordinates, `element_index`, `name`, or `text` as \
             separate top-level JSON keys.",
        ),
        "desktop_pointer" => Some(
            "`desktop_pointer` expects one flat JSON object. For click, provide \
             top-level `operation`, the `appshot_id` returned by `observe`, plus \
             one target: `snapshot_id` with `x`/`y` \
             read off that capture's screenshot (pixels are translated to the \
             screen for you — the most reliable option, and the one to use when \
             no semantic elements are exposed), or `snapshot_id` with \
             `element_index`, `name`, or `text` (semantic), or bare `x`/`y` with \
             no `snapshot_id` (raw screen coordinates — only when you have no \
             snapshot). Drag uses top-level `x`/`y`/`to_x`/`to_y` or \
             `from_x`/`from_y`/`to_x`/`to_y`, plus an optional `duration_ms` \
             on backends with adjustable timing. macOS uses fixed pacing.",
        ),
        "desktop_scroll" => Some(
            "`desktop_scroll` expects top-level `direction` plus a snapshot-resolved \
             target: `snapshot_id` with `element_index`, `name`, or `text`; it does \
             not accept freeform x/y coordinates.",
        ),
        "desktop_keyboard" => Some(
            "`desktop_keyboard` expects top-level `operation`; `type_text` uses \
             top-level `text`, while `press_key` uses top-level `key`.",
        ),
        "desktop_semantic" | "desktop_toggle" | "desktop_set_value" => Some(
            "Desktop semantic tools expect one flat JSON object with a top-level \
             target: either `element_identifier`, or `snapshot_id` with \
             `element_index`, `name`, or `text`.",
        ),
        "desktop_action" if arguments.get("operation").and_then(Value::as_str) == Some("press") => {
            Some(
                "`desktop_action(operation=\"press\")` expects `pid`, `window_id`, `appshot_id`, \
                 `snapshot_id`, plus either `element_index` + `effect` (single checked press) or \
                 `steps` (2 to 4 items, each `{element_index}` or `{element_index, effect}`) with \
                 `reversible: true`. Do not mix top-level `element_index`/`effect` with `steps`.",
            )
        }
        "desktop_action" => Some(
            "`desktop_action` expects top-level `operation` plus a semantic target. \
             `perform_action` also needs top-level `action_name` or `action_index`.",
        ),
        "desktop_guidance" => Some(
            "`desktop_guidance` expects top-level `operation` (`open`, `upsert`, `remove`, \
             `pending_decision`, `resolve_decision`, `clear_session`, `clear_all`, `status`, or \
             `close`). `open` starts a guide-only session (no input authority); all mutations \
             require `session_id` and `caller_token` returned by `open`.",
        ),
        "desktop_operator_session" => Some(
            "`desktop_operator_session` expects top-level `operation` (`open`, `poll`, \
             `propose`, `revise`, `cancel`, `pause`, `resume`, or `close`). `open` takes \
             `pid`+`window_id` or `frontmost=true`; all other operations require `session_id` \
             and `caller_token` returned by `open`.",
        ),
        "setup_desktop" => Some(
            "`setup_desktop` expects top-level `operation` set to `accessibility` or \
             `window_targeting`.",
        ),
        "session_presence" => Some(
            "`session_presence` expects top-level `operation` set to `hold`, \
             `unlock`, or `release`; hold/unlock accept inhibitor booleans, and \
             release accepts `relock`.",
        ),
        "phone_connection" => Some(
            "`phone_connection` expects top-level `operation`. `connect` may use \
             one of `serial`, `device_id`, or `alias` (alias from [phone.aliases], e.g. \"phone\", \"tablet\") as mutually exclusive target, plus `backend`, `install_companion`, and `start_scrcpy`; \
             `disconnect`/`refresh` require `session_id`, `device_id`, or `alias` and do not accept \
             connect-only fields.",
        ),
        "phone_setup" => Some(
            "`phone_setup` expects top-level `operation` and `session_id`. \
             `install_companion` accepts install flags; `open_settings` requires \
             top-level `screen`, and `screen=\"app_details\"` also needs \
             `package_name`.",
        ),
        "phone_accessibility_tree" | "phone_notifications" | "phone_app_force_stop" => Some(
            "This phone tool requires `session_id`, `device_id`, or `alias` (alias from [phone.aliases]) from \
             `phone_connection(operation=\"connect\")` — never combine them; app force-stop also requires \
             top-level `package_name`.",
        ),
        "phone_keyboard" => Some(
            "`phone_keyboard` expects `operation` and `session_id`, `device_id`, or `alias` (mutually exclusive); \
             `type_text` uses `text`, while `press_key` uses `key`.",
        ),
        "phone_notification_action" => Some(
            "`phone_notification_action` expects `operation`, `session_id`/`device_id`/`alias`, \
             and `event_id` (never combine session selectors); only `operation=\"action\"` also accepts \
             `action_id` from the same fresh notification event.",
        ),
        "phone_notification_reply" => Some(
            "`phone_notification_reply` expects `session_id`/`device_id`/`alias`, `event_id`, \
             inline-reply `action_id`, and non-empty `text` from the same fresh \
             notification event.",
        ),
        "phone_app_action" => Some(
            "`phone_app_action` expects `operation` and `session_id`, `device_id`, or `alias`; \
             `launch` requires `package_name`, while `open_intent` requires \
             `intent_uri` and may include `package_name`.",
        ),
        "phone_app_install" => Some(
            "`phone_app_install` expects `session_id`, `device_id`, or `alias` and non-empty \
             `apk_paths` array of host paths; there is no `apk_path` singular field.",
        ),
        "phone_pair_wireless" => Some(
            "`phone_pair_wireless` expects top-level `host_port` and one-time \
             `pairing_code` from Android Wireless debugging.",
        ),
        _ => None,
    }
}

fn phone_snapshot_id_contains_embedded_fields(arguments: &Value) -> bool {
    let Some(snapshot_id) = arguments.get("phone_snapshot_id").and_then(Value::as_str) else {
        return false;
    };
    string_contains_embedded_argument_fields(snapshot_id)
}

fn desktop_snapshot_id_contains_embedded_fields(arguments: &Value) -> bool {
    let Some(snapshot_id) = arguments.get("snapshot_id").and_then(Value::as_str) else {
        return false;
    };
    string_contains_embedded_argument_fields(snapshot_id)
}

fn string_contains_embedded_argument_fields(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    value.contains('\n')
        || lower.contains("\"operation\"")
        || lower.contains("\"x\"")
        || lower.contains("\"y\"")
        || lower.contains("\"element_index\"")
        || lower.contains("\"name\"")
        || lower.contains("\"text\"")
        || lower.contains("\"use_device_coordinates\"")
}

pub(crate) fn mcp_process_config_from_env() -> Result<McpProcessConfig, String> {
    mcp_process_config_with_env(&Env::process())
}

pub(crate) fn mcp_process_config_with_env(env: &Env) -> Result<McpProcessConfig, String> {
    let mut diagnostics = Vec::new();
    // Enabled by default; only an explicit off/0/false disables it. An invalid
    // value is reported and falls back to the enabled default.
    let browser_eval_enabled = match env.var(BROWSER_EVAL_ENV) {
        Ok(value) => match parse_feature_switch(&value) {
            Some(value) => value,
            None => {
                diagnostics.push(McpConfigDiagnostic::InvalidBrowserEval { value });
                true
            }
        },
        Err(_) => true,
    };
    let browser_ranking_enabled = match env.var(BROWSER_RANKING_ENV) {
        Ok(value) => match parse_feature_switch(&value) {
            Some(value) => value,
            None => {
                diagnostics.push(McpConfigDiagnostic::BrowserRankingValueInvalid { value });
                false
            }
        },
        Err(std::env::VarError::NotPresent) => {
            sky_cua_platform::config::load_machine_config_with_env(env)?
                .browser_ranking
                .unwrap_or(false)
        }
        Err(std::env::VarError::NotUnicode(value)) => {
            diagnostics.push(McpConfigDiagnostic::BrowserRankingValueInvalid {
                value: value.to_string_lossy().into_owned(),
            });
            false
        }
    };
    let model_supports_images_override = match env.var("SKY_CUA_MODEL_SUPPORTS_IMAGES") {
        Ok(value) => match parse_bool_runtime(&value) {
            Some(value) => Some(value),
            None => {
                diagnostics.push(McpConfigDiagnostic::InvalidModelSupportsImages { value });
                None
            }
        },
        Err(_) => None,
    };

    let surfaces = sky_cua_platform::config::resolved_agent_surface_policy_with_env(env)?;
    if surfaces.browser {
        sky_cua_platform::config::resolved_browser_control_config_with_env(env)?;
    }
    Ok(McpProcessConfig {
        browse: true,
        browser_eval_enabled,
        browser_ranking_enabled,
        surfaces,
        model_supports_images_override,
        desktop_launch: DesktopLaunchSurface::for_host(env),
        diagnostics,
    })
}

fn parse_bool_runtime(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "supported" | "enabled" => Some(true),
        "0" | "false" | "no" | "off" | "unsupported" | "disabled" => Some(false),
        _ => None,
    }
}

/// Strict on/off parser for browser feature switches (`SKY_CUA_BROWSER_EVAL`,
/// `SKY_CUA_BROWSER_RANKING`); anything else is reported as invalid.
fn parse_feature_switch(value: &str) -> Option<bool> {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "on" => Some(true),
        "0" | "false" | "off" => Some(false),
        _ => None,
    }
}

pub(crate) fn build_tool_registry(
    process: &McpProcessConfig,
    model: &ModelSessionInfo,
) -> McpToolRegistry {
    let can_receive_images = model.can_receive_images();
    let browser_eval_enabled = process.browser_eval_enabled && !process.browse;
    let browser_ranking_enabled = process.browser_ranking_enabled && !process.browse;
    let (mut tools, mut validation_schemas) = build_tool_definitions_split(
        can_receive_images,
        browser_eval_enabled,
        browser_ranking_enabled,
        process.surfaces,
    );
    if process.browse {
        tools
            .as_array_mut()
            .expect("tool array")
            .retain(|t| t["name"] != "browser_move_mouse");
        validation_schemas.remove("browser_move_mouse");
    }
    let mut inactive_names = BTreeSet::new();
    apply_desktop_surface(
        process.desktop_launch,
        process.surfaces,
        &mut tools,
        &mut validation_schemas,
        &mut inactive_names,
    );
    let active_names = tool_names(&tools);
    if process.surfaces.browser && !browser_eval_enabled && !active_names.contains("browser_eval") {
        inactive_names.insert("browser_eval".to_string());
    }

    if process.surfaces.browser && !browser_ranking_enabled {
        inactive_names.insert("browser_rank".to_string());
    }

    McpToolRegistry {
        browser_eval_enabled,
        desktop_launch: process.desktop_launch,
        tools,
        validation_schemas,
        active_names,
        inactive_names,
    }
}

/// Exact branches have their own closed property sets. Extend those as
/// well as the flattened tools/list schema, only for the Mac surface.
fn add_macos_boolean_option(schema: &mut Value, name: &str, description: &str) {
    add_macos_option(
        schema,
        name,
        &json!({
            "type": "boolean",
            "description": description
        }),
    );
}

/// A branch that already defines the property keeps its own contract.
fn add_macos_option(schema: &mut Value, name: &str, property: &Value) {
    if schema["additionalProperties"] == false && schema["properties"].get(name).is_none() {
        schema["properties"][name] = property.clone();
    }
    for key in ["allOf", "oneOf"] {
        if let Some(branches) = schema.get_mut(key).and_then(Value::as_array_mut) {
            for branch in branches {
                add_macos_option(branch, name, property);
            }
        }
    }
}

/// Agents that pick a window by PID and window ID repeat both on the action.
/// Accept them as a check against the referenced observation.
fn add_window_check(schema: &mut Value) {
    add_macos_option(
        schema,
        "pid",
        &json!({
            "type": "integer",
            "minimum": 1,
            "description": "Optional check: refuse before input unless the observation named by appshot_id belongs to this process."
        }),
    );
    add_macos_option(
        schema,
        "window_id",
        &json!({
            "type": "string",
            "minLength": 1,
            "description": "Optional check: refuse before input unless the observation named by appshot_id belongs to this window."
        }),
    );
}

fn add_background_policy(schema: &mut Value) {
    add_macos_boolean_option(
        schema,
        "background_only",
        "macOS only. Require a verified inactive-window route. Use a writable numeric slider or vertical scrolling on a pane with a writable AX scroll bar or a fully visible named region of web text rows. In an existing, unprotected AppKit text editor, use Command+A/Down/Up, Control+A, short plain text or one unmodified lowercase ASCII letter on a matching layout. Other actions fail before input.",
    );
}

fn add_include_observation(schema: &mut Value) {
    add_macos_boolean_option(
        schema,
        "include_observation",
        "macOS only. Defaults to true. After the action completes, capture the same window and return what changed plus fresh appshot_id and snapshot_id for the next action (with an image only when controls cannot explain the result). Set false to return only the action outcome.",
    );
}

/// Swap `desktop_launch_app` to the macOS bundle contract, or withdraw it
/// while the macOS opt-in is off. The Linux contract is left untouched.
fn apply_desktop_surface(
    surface: DesktopLaunchSurface,
    surfaces: AgentSurfacePolicy,
    tools: &mut Value,
    validation_schemas: &mut BTreeMap<String, Value>,
    inactive_names: &mut BTreeSet<String>,
) {
    let DesktopLaunchSurface::MacosBundle { enabled } = surface else {
        return;
    };
    let tools = tools.as_array_mut().expect("tool array");
    if surfaces.desktop {
        let (advertised, validation) = macos_operator_session_tool();
        validation_schemas.insert("desktop_operator_session".to_string(), validation);
        tools.push(advertised);

        let (guidance_advertised, guidance_validation) = macos_guidance_tool();
        validation_schemas.insert("desktop_guidance".to_string(), guidance_validation);
        tools.push(guidance_advertised);
    }
    for tool in &mut *tools {
        let Some(name) = tool["name"].as_str() else {
            continue;
        };
        if matches!(
            name,
            "activate_window"
                | "desktop_action"
                | "desktop_pointer"
                | "desktop_keyboard"
                | "desktop_semantic"
                | "desktop_toggle"
                | "desktop_scroll"
                | "desktop_set_value"
        ) {
            let validation = validation_schemas.get_mut(name).expect("desktop schema");
            let returns_observation = name != "activate_window";
            if name == "desktop_pointer" {
                add_drag_between(validation, &mut tool["inputSchema"]);
                tool["description"] = json!(
                    "Click, secondary-click, or drag on macOS. For named Accessibility controls, prefer desktop_action (operation=\"press\" with steps and reversible=true for 2 to 4 visible reversible buttons in one call, operation=\"press\" by element_index with an effect when verifying one control, or operation=\"activate\" / \"perform_action\" otherwise). Use desktop_pointer with appshot_id, snapshot_id, and image x/y pixels for canvases, unlabeled controls, partial trees, secondary clicks, and drags (or drag_between across two observed windows). capture_desktop snapshot ids are rejected; observe again after any capture. Bare x/y with no snapshot_id are raw screen coordinates and should be used only when you have no snapshot. By default on macOS, returns what changed and fresh appshot_id/snapshot_id for the next action (set include_observation=false to opt out). Do not call with only operation."
                );
            } else if name == "desktop_action" {
                add_checked_press(validation, &mut tool["inputSchema"]);
                tool["description"] = json!(
                    "Preferred for named macOS controls. When you already know the next 2 to 4 visible reversible buttons to press in order (for example a keypad sequence or filter/item buttons), press them in one call with operation=\"press\", exact pid, window_id, appshot_id, snapshot_id, reversible=true, and steps=[{\"element_index\": ...}, ...]—no expected effect is needed (each step reports changed; optional effect per step reports verified). Sky re-finds each later control by role, name, and hierarchy and stops if any press changes nothing visible or a later control disappears, duplicates, disables, or hides; never include approvals, submission, deletion, purchases, or controls not yet seen. For one control, use operation=\"press\" with element_index and an expected effect (window_title, value, or selected) to verify in one call, or operation=\"activate\" (invokes AXPress) / operation=\"perform_action\" (e.g. showmenu, pick, increment, decrement) when the next control is not known yet or the action is not reversible. By default on macOS, returns what changed and fresh appshot_id/snapshot_id for the next action (set include_observation=false to opt out). Do not call with only operation."
                );
            } else if name == "desktop_scroll" {
                tool["description"] = json!(
                    "Scroll a snapshot-resolved desktop element on macOS. Pass direction and snapshot_id plus element_index, name, or text. Use the fresh snapshot_id and element_index returned with the action, or observe again if no update was returned."
                );
            }
            add_background_policy(validation);
            add_background_policy(&mut tool["inputSchema"]);
            if returns_observation {
                add_include_observation(validation);
                add_include_observation(&mut tool["inputSchema"]);
                add_window_check(validation);
                add_window_check(&mut tool["inputSchema"]);
            }
        }
    }
    let Some(index) = tools
        .iter()
        .position(|tool| tool["name"] == "desktop_launch_app")
    else {
        return;
    };
    if enabled {
        let tool = macos_desktop_launch_app_tool();
        validation_schemas.insert(
            "desktop_launch_app".to_string(),
            tool["inputSchema"].clone(),
        );
        tools[index] = tool;
    } else {
        tools.remove(index);
        validation_schemas.remove("desktop_launch_app");
        inactive_names.insert("desktop_launch_app".to_string());
    }
}

/// The macOS `desktop_launch_app` contract: one installed app by bundle
/// identifier, never a command line.
fn macos_desktop_launch_app_tool() -> Value {
    grouped_tool(
        "desktop_launch_app",
        "Open an installed macOS app by bundle_id (e.g. com.apple.TextEdit) or reuse its single running instance. Sky requests a background launch, but the app can activate itself in this shared session. Returns the PID and an AppShot for a single verified window, or a DestinationAppShotUnavailable diagnostic. Commands, paths and arguments are refused.",
        LOCAL_DESTRUCTIVE_ACTION,
        json!({
            "bundle_id": {
                "type": "string",
                "minLength": 3,
                "maxLength": 255,
                "pattern": BUNDLE_ID_PATTERN,
                "description": "Bundle identifier of exactly one installed application."
            }
        }),
        json!(["bundle_id"]),
    )
}

fn tool_names(tools: &Value) -> BTreeSet<String> {
    tools
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|tool| tool.get("name").and_then(Value::as_str))
        .map(ToOwned::to_owned)
        .collect()
}

#[cfg(test)]
pub(crate) fn tool_definitions(model: &ModelSessionInfo) -> Value {
    build_tool_definitions(
        model.can_receive_images(),
        sky_cua_platform::model::browser_eval_enabled(),
    )
}

#[cfg(test)]
pub(crate) fn tools_list_result(model: &ModelSessionInfo) -> Value {
    json!({
        "tools": tool_definitions(model)
    })
}

#[cfg(test)]
pub(crate) fn build_tool_definitions(
    can_receive_images: bool,
    browser_eval_enabled: bool,
) -> Value {
    build_tool_definitions_split(
        can_receive_images,
        browser_eval_enabled,
        false,
        AgentSurfacePolicy::default(),
    )
    .0
}

/// Tool definitions whose `inputSchema` is the rich validation schema rather
/// than the flattened advertised one. For tests that assert the per-branch
/// constraint shape (which moved out of the advertised surface).
#[cfg(test)]
pub(crate) fn validation_tool_definitions(
    can_receive_images: bool,
    browser_eval_enabled: bool,
) -> Value {
    let (mut tools, validation) = build_tool_definitions_split(
        can_receive_images,
        browser_eval_enabled,
        false,
        AgentSurfacePolicy::default(),
    );
    for tool in tools
        .as_array_mut()
        .expect("tool definitions must be an array")
    {
        let name = tool["name"].as_str().expect("tool name").to_string();
        if let Some(rich) = validation.get(&name) {
            tool["inputSchema"] = rich.clone();
        }
    }
    tools
}

/// Build the advertised tool list (flattened input schemas) alongside the rich
/// per-tool validation schemas.
///
/// The grouped builders produce schemas whose root carries the exact-branch
/// discriminated union (`allOf`/`oneOf`), plus `capture_desktop`'s root `not`.
/// The Anthropic Messages API rejects top-level `allOf`/`oneOf`/`anyOf` in a
/// tool `input_schema` ("input_schema does not support oneOf, allOf, or anyOf at
/// the top level"), and under Claude Code's deferred loading the tool silently
/// never surfaces. We therefore advertise a flattened schema (the root object's
/// `properties`/`required` already enumerate every field) and keep the rich
/// schema only for runtime argument validation, so the per-branch guardrails
/// (e.g. "a click needs coordinates or a selector") still reject vague calls.
fn build_tool_definitions_split(
    can_receive_images: bool,
    browser_eval_enabled: bool,
    browser_ranking_enabled: bool,
    surfaces: AgentSurfacePolicy,
) -> (Value, BTreeMap<String, Value>) {
    let mut tools = build_grouped_tool_definitions(
        can_receive_images,
        browser_eval_enabled,
        browser_ranking_enabled,
        surfaces,
    );
    let mut validation_schemas = BTreeMap::new();
    for tool in tools
        .as_array_mut()
        .expect("tool definitions must be an array")
    {
        let name = tool
            .get("name")
            .and_then(Value::as_str)
            .expect("tool must have a name")
            .to_string();
        if let Some(schema) = tool.get("inputSchema").cloned() {
            validation_schemas.insert(name, schema);
        }
        if let Some(schema) = tool.get_mut("inputSchema").and_then(Value::as_object_mut) {
            flatten_advertised_input_schema(schema);
        }
    }
    (tools, validation_schemas)
}

/// Strip the root-level schema combinators the Anthropic Messages API rejects.
/// The root `properties`/`required` already describe the full field set, so the
/// remaining flat schema stays a valid, self-describing object schema.
fn flatten_advertised_input_schema(schema: &mut Map<String, Value>) {
    for key in ["allOf", "oneOf", "anyOf", "not"] {
        schema.remove(key);
    }
}

fn build_grouped_tool_definitions(
    can_receive_images: bool,
    browser_eval_enabled: bool,
    browser_ranking_enabled: bool,
    surfaces: AgentSurfacePolicy,
) -> Value {
    let mut tools = json!([
        grouped_tool(
            "doctor",
            "Run sky-cua runtime readiness diagnostics for the current machine.",
            READ_ONLY_TOOL,
            json!({}),
            json!([])
        ),
        grouped_tool_with_constraints(
            "status",
            &status_description(surfaces),
            READ_ONLY_TOOL,
            status_properties(surfaces),
            json!(["component"]),
            status_constraints(surfaces)
        ),
        grouped_tool_with_constraints(
            "list_resources",
            &list_resources_description(surfaces),
            READ_ONLY_TOOL,
            list_resources_properties(surfaces),
            json!(["surface", "resource"]),
            list_resources_constraints(surfaces)
        ),
        grouped_tool_with_constraints(
            "observe",
            &observe_description(surfaces),
            READ_ONLY_TOOL,
            observe_properties(can_receive_images, surfaces),
            json!(["surface"]),
            observe_constraints(can_receive_images, surfaces)
        ),
        grouped_tool_with_constraints(
            "capture_screen",
            &capture_screen_description(surfaces),
            READ_ONLY_TOOL,
            capture_screen_properties(surfaces),
            json!(["surface"]),
            capture_screen_constraints(surfaces)
        ),
        grouped_tool_with_constraints(
            "phone_accessibility_tree",
            "Read the connected phone accessibility tree, optionally bounded by node_limit. Uses an alias from [phone.aliases] (e.g. \"phone\", \"tablet\"), a direct device_id, or an existing session_id — never combine them.",
            READ_ONLY_TOOL,
            with_phone_session(json!({"node_limit": optional_limit_schema()})),
            json!([]),
            phone_selector_alternatives(json!({"required": ["session_id"]}))
        ),
        grouped_tool_with_constraints(
            "phone_notifications",
            "Read recent connected-phone notifications. Uses an alias from [phone.aliases], a direct device_id, or a session_id.",
            READ_ONLY_TOOL,
            with_phone_session(json!({"limit": optional_limit_schema()})),
            json!([]),
            phone_selector_alternatives(json!({"required": ["session_id"]}))
        ),
        grouped_tool_with_constraints(
            "capture_desktop",
            "Capture a fresh desktop frame and return a snapshot_id for pixel actions. Captures exactly one screen, never the whole multi-monitor desktop. With no selector it captures the main display. To drive or verify a specific application, target it instead of relying on the default: pass one window selector (window_id/pid/app_id/wm_class/title) to capture only that window, which is brought to the front first where the platform needs that, or one display selector (display_id/display_name/display_index) for a specific monitor. An application on a secondary monitor will not appear in the default main-display capture.",
            LOCAL_NAVIGATION_ACTION,
            screenshot_properties(can_receive_images),
            json!([]),
            screenshot_constraints()
        ),
        grouped_tool(
            "setup_desktop",
            "Set up desktop accessibility or window targeting.",
            LOCAL_NAVIGATION_ACTION,
            json!({"operation": {"type": "string", "enum": ["accessibility", "window_targeting"]}}),
            json!(["operation"])
        ),
        grouped_tool_with_constraints(
            "session_presence",
            "Hold, unlock, or release session-presence inhibitors.",
            LOCAL_NAVIGATION_ACTION,
            json!({
                "operation": {"type": "string", "enum": ["hold", "unlock", "release"]},
                "unlock": {"type": "boolean", "description": "For hold only, unlock before holding inhibitors when supported."},
                "inhibit_lock": {"type": "boolean", "description": "Defaults to true for hold/unlock."},
                "inhibit_suspend": {"type": "boolean", "description": "Defaults to true for hold/unlock."},
                "relock": {"type": "boolean", "description": "For release only, relock after releasing when supported."}
            }),
            json!(["operation"]),
            session_presence_constraints()
        ),
        grouped_tool_with_constraints(
            "activate_window",
            "Activate a desktop window by exact id or selector.",
            LOCAL_NAVIGATION_ACTION,
            window_target_schema(),
            json!([]),
            window_target_constraint()
        ),
        grouped_tool_with_constraints(
            "desktop_semantic",
            "Focus, select, expand, or collapse a desktop element from observe(surface=\"desktop\").",
            LOCAL_NAVIGATION_ACTION,
            desktop_semantic_properties(
                json!({"operation": {"type": "string", "enum": ["focus", "select", "expand", "collapse"]}})
            ),
            json!(["operation", "appshot_id"]),
            desktop_selector_constraint()
        ),
        grouped_tool(
            "browser_claim_tab",
            "Claim an explicitly lent user tab. Never claim an already owned tab.",
            LOCAL_NAVIGATION_ACTION,
            browser_tab_properties(),
            json!(["tab_id"])
        ),
        grouped_tool(
            "browser_move_mouse",
            "Move the visible browser agent cursor in CSS-pixel coordinates without clicking.",
            LOCAL_NAVIGATION_ACTION,
            browser_point_properties(),
            json!(["tab_id", "x", "y", "appshot_id"])
        ),
        grouped_tool_with_constraints(
            "phone_connection",
            "Connect, disconnect, or refresh a phone session.",
            LOCAL_NAVIGATION_ACTION,
            phone_connection_properties(),
            json!(["operation"]),
            phone_connection_constraints()
        ),
        grouped_tool(
            "phone_pair_wireless",
            "Pair Android wireless debugging using a host:port and one-time pairing code.",
            LOCAL_NAVIGATION_ACTION,
            json!({"host_port": non_blank_string_schema(), "pairing_code": non_blank_string_schema()}),
            json!(["host_port", "pairing_code"])
        ),
        grouped_tool_with_constraints(
            "phone_setup",
            "Install the phone companion app or open a required Android settings screen.",
            ToolAnnotations {
                read_only: false,
                destructive: true,
                idempotent: true,
                open_world: false
            },
            phone_setup_properties(),
            json!(["operation"]),
            phone_setup_constraints()
        ),
        grouped_tool(
            "phone_app_force_stop",
            "Force-stop a connected phone app.",
            ToolAnnotations {
                read_only: false,
                destructive: true,
                idempotent: true,
                open_world: false
            },
            with_phone_selector(json!({"package_name": non_blank_string_schema()})),
            json!(["session_id", "package_name", "appshot_id"])
        ),
        grouped_tool_with_constraints(
            "desktop_toggle",
            "Toggle a desktop element from observe(surface=\"desktop\").",
            LOCAL_STATEFUL_ACTION,
            desktop_semantic_properties(json!({})),
            json!(["appshot_id"]),
            desktop_selector_constraint()
        ),
        grouped_tool_with_constraints(
            "desktop_scroll",
            "Scroll a snapshot-resolved desktop element. Pass direction and snapshot_id plus element_index, name, or text. Re-observe before reusing an element index.",
            LOCAL_STATEFUL_ACTION,
            desktop_semantic_properties(json!({
                "direction": {"type": "string", "enum": ["up", "down", "left", "right"]},
                "pages": {"type": "integer", "minimum": 1, "description": "Page-sized scroll steps. Defaults to 1."}
            })),
            json!(["direction", "appshot_id"]),
            desktop_snapshot_selector_constraint()
        ),
        grouped_tool_with_constraints(
            "browser_scroll",
            "Scroll the viewport. Omit x/y and provide a non-zero delta_x or delta_y.",
            ToolAnnotations {
                read_only: false,
                destructive: false,
                idempotent: false,
                open_world: true
            },
            browser_scroll_properties(),
            json!(["tab_id", "appshot_id"]),
            browser_scroll_constraints()
        ),
        grouped_tool_with_constraints(
            "desktop_pointer",
            "Click, secondary-click, or drag on the desktop. Preferred: pass the appshot_id and snapshot_id from the latest observe(surface=\"desktop\") plus x/y read off its image; those pixels are translated to the screen for you and work even when no semantic elements are exposed (e.g. Wayland apps with no matched AT-SPI tree). capture_desktop snapshot ids are rejected; observe again after any capture. Or pass snapshot_id plus element_index/name/text for a semantic target. Bare x/y with no snapshot_id are raw screen coordinates and should be used only when you have no snapshot. Do not call with only operation.",
            LOCAL_DESTRUCTIVE_ACTION,
            desktop_pointer_properties(),
            json!(["operation", "appshot_id"]),
            desktop_pointer_constraints()
        ),
        grouped_tool_with_constraints(
            "desktop_keyboard",
            "Type text or press a key on the desktop. Focus first; text for type_text, key for press_key, e.g. Enter, Escape, Tab, Ctrl+A, Meta+A.",
            LOCAL_DESTRUCTIVE_ACTION,
            desktop_keyboard_properties(),
            json!(["operation", "appshot_id"]),
            desktop_keyboard_constraints()
        ),
        grouped_tool_with_constraints(
            "desktop_action",
            "Activate a desktop element or perform its named/indexed action from observe(surface=\"desktop\"); do not call with only operation.",
            LOCAL_DESTRUCTIVE_ACTION,
            desktop_action_properties(),
            json!(["operation", "appshot_id"]),
            desktop_action_constraints()
        ),
        grouped_tool(
            "desktop_launch_app",
            "Launch an application into the agent's private isolated desktop (e.g. a browser, file manager, or editor). Only available in isolated mode; it never launches onto the user's live session. Pass the executable as command and any arguments as args.",
            LOCAL_DESTRUCTIVE_ACTION,
            json!({
                "command": non_blank_string_schema(),
                "args": {
                    "type": "array",
                    "items": non_blank_string_schema(),
                    "description": "Command-line arguments passed to the application."
                }
            }),
            json!(["command"])
        ),
        grouped_tool_with_constraints(
            "desktop_set_value",
            "Set a desktop element value. Include replacement value plus target from observe(surface=\"desktop\").",
            ToolAnnotations {
                read_only: false,
                destructive: true,
                idempotent: true,
                open_world: false
            },
            desktop_semantic_properties(json!({
                "value": {
                    "type": "string",
                    "description": "Replacement value to write. The text selector still identifies the target element."
                }
            })),
            json!(["value", "appshot_id"]),
            desktop_selector_constraint()
        ),
        grouped_tool(
            "browser_open",
            "Create an owned browser tab at url or about:blank. Reuse its tab_id without claiming it again.",
            ToolAnnotations {
                read_only: false,
                destructive: false,
                idempotent: false,
                open_world: true
            },
            browser_target_url_properties(false),
            json!([])
        ),
        grouped_tool(
            "browser_navigate",
            "Navigate an opened or claimed browser tab to an HTTP(S) URL or about:blank.",
            ToolAnnotations {
                read_only: false,
                destructive: false,
                idempotent: true,
                open_world: true
            },
            browser_target_url_properties(true),
            json!(["tab_id", "url"])
        ),
        grouped_tool_with_constraints(
            "browser_input",
            "Click, type text, or press a key in an owned or claimed browser tab. Prefer a fresh ref for controls. Use CSS pixels for point clicks.",
            super::annotations::OPEN_WORLD_DESTRUCTIVE_ACTION,
            browser_input_properties(),
            json!(["operation", "tab_id", "appshot_id"]),
            browser_input_constraints()
        ),
        grouped_tool_with_constraints(
            "phone_pointer",
            "Tap or swipe on a connected phone. Use phone_snapshot_id for screenshot pixels or use_device_coordinates for raw pixels.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_pointer_properties(),
            json!(["operation"]),
            phone_pointer_constraints()
        ),
        grouped_tool_with_constraints(
            "phone_keyboard",
            "Type text or press a key on a connected phone. Focus first; press_key accepts KEYCODE_* names, aliases, or numeric keycodes.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_keyboard_properties(),
            json!(["operation"]),
            phone_keyboard_constraints()
        ),
        grouped_tool_with_constraints(
            "phone_notification_action",
            "Open, dismiss, or run an action on a connected-phone notification.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_notification_action_properties(),
            json!(["operation"]),
            phone_notification_action_constraints()
        ),
        grouped_tool(
            "phone_notification_reply",
            "Reply inline to a connected-phone notification using event_id and inline-reply action_id from the same fresh event.",
            LOCAL_DESTRUCTIVE_ACTION,
            with_phone_selector(json!({
                "event_id": {
                    "type": "string",
                    "minLength": 1,
                    "pattern": ".*\\S.*",
                    "description": "event_id from fresh phone notifications."
                },
                "action_id": {
                    "type": "string",
                    "minLength": 1,
                    "pattern": ".*\\S.*",
                    "description": "Inline-reply action_id from that event."
                },
                "text": {
                    "type": "string",
                    "minLength": 1,
                    "description": "Reply text."
                }
            })),
            json!(["session_id", "event_id", "action_id", "text"])
        ),
        grouped_tool_with_constraints(
            "phone_app_action",
            "Launch a phone app or open an Android intent.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_app_action_properties(),
            json!(["operation"]),
            phone_app_action_constraints()
        ),
        grouped_tool_with_constraints(
            "phone_app_install",
            "Install an APK on a connected phone.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_app_install_properties(),
            json!([]),
            phone_app_install_constraints()
        ),
        grouped_tool_with_constraints(
            "phone_content",
            "Describe, explicitly transfer, export, or release Companion content. Camera capture returns a phone-local ContentRef; export_host_file is the separate operation that transfers its bytes to the host.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_content_properties(),
            json!(["operation"]),
            phone_feature_constraints(&["describe"])
        ),
        grouped_tool_with_constraints(
            "phone_clipboard",
            "Read, replace, clear, or watch the Android clipboard.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_clipboard_properties(),
            json!(["operation"]),
            phone_feature_constraints(&["get", "changes"])
        ),
        grouped_tool_with_constraints(
            "phone_editor",
            "Inspect or operate the focused Android editor, including selection and rich insertion when supported.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_editor_properties(),
            json!(["operation"]),
            phone_feature_constraints(&["context"])
        ),
        grouped_tool_with_constraints(
            "phone_camera",
            "Enumerate and control Android cameras, capture bounded phone-local media, and request preview frames. V1 capture is at most 1920x1080 (or portrait 1080x1920), video auto-stops at 60 seconds, and capture never automatically transfers media to the host.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_camera_properties(),
            json!(["operation"]),
            phone_camera_constraints()
        ),
        grouped_tool_with_constraints(
            "phone_storage",
            "Browse and mutate permitted Android virtual storage roots.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_storage_properties(),
            json!(["operation"]),
            phone_feature_constraints(&[
                "roots",
                "list",
                "stat",
                "read",
                "hash",
                "search",
                "thumbnail",
                "metadata",
                "list_saf_roots",
            ])
        ),
        grouped_tool_with_constraints(
            "phone_node_action",
            "Perform a semantic accessibility action on a phone node (long_click for Telegram selection, click, scroll, etc.). Prefer stable view_id for playground targets; appshot_id+node_id requires a fresh AppShot.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_node_action_properties(),
            json!(["action"]),
            phone_node_action_constraints()
        ),
        grouped_tool_with_constraints(
            "phone_global_action",
            "Perform a global accessibility action (back, home, notifications, lock_screen, etc.). Fails visibly with permission_denied if not allowed.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_global_action_properties(),
            json!(["action"]),
            phone_global_action_constraints()
        ),
        grouped_tool_with_constraints(
            "phone_key_event",
            "Inject a raw Android keycode (KEYCODE_VOLUME_UP or numeric 24) on a connected phone. Direct global keys work over CompanionDirect; volume/media keys fall back to ADB serial.",
            LOCAL_DESTRUCTIVE_ACTION,
            phone_key_event_properties(),
            json!(["key_code"]),
            phone_key_event_constraints()
        )
    ]);
    if surfaces.browser && browser_eval_enabled {
        tools.as_array_mut().expect("tool array").push(grouped_tool(
            "browser_eval",
            "Evaluate JavaScript in a claimed browser tab. This is hidden unless browser eval is explicitly enabled.",
            super::annotations::OPEN_WORLD_DESTRUCTIVE_ACTION,
            merge_properties(
                browser_tab_properties(),
                json!({"expression": non_empty_string_schema(), "appshot_id": non_blank_string_schema()})
            ),
            json!(["tab_id", "expression", "appshot_id"]),
        ));
    }
    if surfaces.browser && browser_ranking_enabled {
        tools.as_array_mut().expect("tool array").push(grouped_tool_with_constraints(
            "browser_rank",
            "Rank visible elements in a claimed browser tab for an intent. Returns advisory candidates and a fresh AppShot; verify the result before acting. Optional exact_name and exact_role select an exact semantic match.",
            READ_ONLY_TOOL,
            browser_rank_properties(),
            json!(["tab_id", "intent"]),
            json!({"allOf": [{"if": {"required": ["exact_role"]}, "then": {"required": ["exact_name"]}}]}),
        ));
    }
    tools.as_array_mut().expect("tool array").retain(|tool| {
        tool.get("name")
            .and_then(Value::as_str)
            .is_some_and(|name| tool_enabled_for_surfaces(name, surfaces))
    });
    tools
}

fn tool_enabled_for_surfaces(name: &str, surfaces: AgentSurfacePolicy) -> bool {
    match name {
        "doctor" => true,
        "status" | "list_resources" | "observe" => {
            surfaces.desktop || surfaces.browser || surfaces.phone
        }
        "capture_screen" => surfaces.browser || surfaces.phone,
        "capture_desktop" | "setup_desktop" | "session_presence" | "activate_window" => {
            surfaces.desktop
        }
        name if name.starts_with("desktop_") => surfaces.desktop,
        name if name.starts_with("browser_") => surfaces.browser,
        name if name.starts_with("phone_") => surfaces.phone,
        other => panic!(
            "public MCP tool {other:?} has no surface classification; classify it before advertising it"
        ),
    }
}

fn enabled_surface_names(surfaces: AgentSurfacePolicy) -> Vec<&'static str> {
    let mut names = Vec::new();
    if surfaces.desktop {
        names.push("desktop");
    }
    if surfaces.browser {
        names.push("browser");
    }
    if surfaces.phone {
        names.push("phone");
    }
    names
}

fn status_description(surfaces: AgentSurfacePolicy) -> String {
    format!(
        "Report health for enabled sky-cua components on the {} surface set.",
        enabled_surface_names(surfaces).join(", ")
    )
}

fn list_resources_description(surfaces: AgentSurfacePolicy) -> String {
    let mut families = Vec::new();
    if surfaces.desktop {
        families.push("desktop apps/windows/focused_window");
    }
    if surfaces.browser {
        families.push("browser tabs");
    }
    if surfaces.phone {
        families.push("phone devices/apps/current_app");
    }
    format!(
        "List bounded resources. Valid enabled families: {}.",
        families.join("; ")
    )
}

fn observe_description(surfaces: AgentSurfacePolicy) -> String {
    let mut detail = Vec::new();
    if surfaces.desktop {
        detail.push("Desktop supports exact window selectors and bounded semantic projection.");
    }
    if surfaces.browser {
        detail.push(
            "Browser requires tab_id and binds pixels and semantics to one document generation.",
        );
    }
    if surfaces.phone {
        detail.push("Phone requires session_id and can include accessibility and notifications.");
    }
    format!(
        "Capture one canonical AppShot on an enabled surface. The result binds surface identity, semantic state, action snapshot identity, consistency, and diagnostics; image-capable hosts also receive the same AppShot image as an attachment. {}",
        detail.join(" ")
    )
}

fn capture_screen_description(surfaces: AgentSurfacePolicy) -> String {
    match (surfaces.browser, surfaces.phone) {
        (true, true) => "Capture a browser-tab or phone image only. Browser requires tab_id. Use capture_desktop for desktop screenshots.".to_string(),
        (true, false) => "Capture a browser-tab image only. Browser requires tab_id. Use capture_desktop for desktop screenshots when the desktop surface is enabled.".to_string(),
        (false, true) => "Capture a phone image only. Phone requires session_id.".to_string(),
        (false, false) => String::new(),
    }
}

fn grouped_tool(
    name: &str,
    description: &str,
    annotations: ToolAnnotations,
    properties: Value,
    required: Value,
) -> Value {
    json!({
        "name": name,
        "description": description,
        "annotations": annotations.to_value(),
        "inputSchema": {
            "type": "object",
            "properties": properties,
            "required": required,
            "additionalProperties": false
        }
    })
}

fn grouped_tool_with_constraints(
    name: &str,
    description: &str,
    annotations: ToolAnnotations,
    properties: Value,
    required: Value,
    constraints: Value,
) -> Value {
    let mut tool = grouped_tool(name, description, annotations, properties, required);
    let input_schema = tool
        .get_mut("inputSchema")
        .and_then(Value::as_object_mut)
        .expect("tool inputSchema must be an object");
    let constraints = constraints
        .as_object()
        .unwrap_or_else(|| panic!("tool constraints must be object: {constraints:?}"));
    input_schema.extend(constraints.clone());
    normalize_root_composition_schema(input_schema);
    normalize_required_property_schemas(input_schema);
    tool
}
