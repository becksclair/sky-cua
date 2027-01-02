use std::collections::BTreeMap;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

use serde::{Deserialize, Serialize};

use super::browser::BrowserRequestContext;
use super::{
    AccessibilitySetupReport, ActionOutcome, ActionRequest, AgentCursorCapabilities,
    AgentCursorState, AppInfo, AppSelector, AppShotEnvelope, AppShotRequired, AppStateSnapshot,
    BrowserRequest, BrowserResponse, BrowserSessionIdentity, CaptureBackendKind, CaptureScope,
    CaptureScreenMode, DiagnosticEntry, DisplayRef, DisplayTarget, DoctorReport, EnvironmentInfo,
    InputBackendKind, MacEffect, MacEffectReceipt, PhoneEnrollmentPayload, PhoneRequest,
    PhoneResponse, PixelSize, SemanticBackendKind, SessionPresenceIntent, SessionPresenceStatus,
    WindowInfo, WindowTarget, WindowTargetingSetupReport,
};
use crate::config::BrowserControlMode;

pub const CUA_SERVICE_PROTOCOL_VERSION: u32 = 1;
pub const CUA_SERVICE_VERSION: &str = "0.1.0";
pub const CUA_SERVICE_MAX_DEADLINE_MS: u32 = 30_000;
pub const CUA_SERVICE_DEFAULT_MOUSE_SIZE_PX: u32 = 12;
pub const BROWSER_CONTROL_CAPABILITY_V1: &str = "browser_control.v1";
pub const APPSHOT_CAPTURE_CAPABILITY_V1: &str = "appshot_capture.v1";
pub const MAC_EFFECT_V1: &str = "mac.effect.v1";
pub const MAC_BACKGROUND_ONLY_V1: &str = "mac.background_only.v1";
pub const MAC_COMPACT_MAP_V1: &str = "mac.compact_map.v1";
/// Lists an observed application's menu commands and presses one of them.
pub const MAC_MENU_V1: &str = "mac.menu.v1";
pub const MAC_OPERATOR_SESSION_V1: &str = "mac.operator_session.v1";
pub const LINUX_BROWSER_URL_V1: &str = "linux.browser_url.v1";
pub const LINUX_EFFECT_V1: &str = "linux.effect.v1";
pub const LINUX_SEQUENCE_V1: &str = "linux.sequence.v1";
pub const LINUX_WINDOW_STATE_V1: &str = "linux.window_state.v1";
/// A separate set so an old or permission-denied service can never be
/// mistaken for a Linux input backend. Grants are checked at dispatch.
pub const MAC_CUA_CAPABILITIES: &[&str] = &[
    "action.post_action_sleep_ms",
    APPSHOT_CAPTURE_CAPABILITY_V1,
    "mac.list_windows",
    "mac.appshot",
    MAC_BACKGROUND_ONLY_V1,
    MAC_COMPACT_MAP_V1,
    "mac.activate_window",
    "mac.click",
    "mac.drag",
    "mac.drag_between.v1",
    MAC_EFFECT_V1,
    MAC_MENU_V1,
    "mac.move",
    MAC_OPERATOR_SESSION_V1,
    "mac.perform_action",
    "mac.press",
    "mac.press_key",
    "mac.scroll",
    "mac.select_text",
    "mac.sequence.v1",
    "mac.set_value",
    "mac.type_text",
    "transport.max_frame_64_mib",
    "transport.ndjson",
    "turn.cancel",
];
const BROWSER_CONTROL_MODE_CAPABILITY_PREFIX: &str = "browser_control.mode=";

pub const CUA_SERVICE_CAPABILITIES: &[&str] = &[
    "action.held_key",
    "action.post_action_sleep_ms",
    APPSHOT_CAPTURE_CAPABILITY_V1,
    "linux.activate_window",
    LINUX_BROWSER_URL_V1,
    "linux.click",
    "linux.click.button",
    "linux.click.count",
    "linux.drag",
    LINUX_EFFECT_V1,
    "linux.get_screenshot",
    "linux.move",
    "linux.press_key",
    "linux.scroll",
    "linux.scroll.direction",
    "linux.scroll.origin",
    "linux.scroll.pixels",
    LINUX_SEQUENCE_V1,
    "linux.type_text",
    LINUX_WINDOW_STATE_V1,
    "screen.cursor_size",
    "screenshot.webp",
    "transport.max_frame_64_mib",
    "transport.ndjson",
    "turn.cancel",
];

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct AppShotCaptureFlags {
    #[serde(default = "default_true")]
    pub include_ax_text: bool,
}

impl Default for AppShotCaptureFlags {
    fn default() -> Self {
        Self {
            include_ax_text: true,
        }
    }
}

fn default_true() -> bool {
    true
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum AppShotAccessibilityStatus {
    Available,
    Empty,
    Unavailable,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppShotApplication {
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub app_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub desktop_file_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct AppShotImage {
    pub path: String,
    pub mime_type: String,
    pub size_bytes: u64,
    pub dimensions: PixelSize,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct AppShotCaptureResult {
    pub request_id: String,
    pub application: AppShotApplication,
    pub image: AppShotImage,
    pub ax_status: AppShotAccessibilityStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ax_text: Option<String>,
    pub capture_scope: CaptureScope,
    pub capture_backend: CaptureBackendKind,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub image_backend: Option<CaptureBackendKind>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub display: Option<DisplayRef>,
    #[serde(default)]
    pub diagnostics: Vec<DiagnosticEntry>,
    /// Canonical host-independent AppShot returned by MCP `observe`. The
    /// legacy fields above remain for existing AppShot capture consumers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appshot: Option<Box<AppShotEnvelope>>,
}

#[must_use]
pub fn cua_service_capabilities() -> Vec<String> {
    CUA_SERVICE_CAPABILITIES
        .iter()
        .map(|capability| (*capability).to_string())
        .collect()
}

#[must_use]
pub fn cua_service_capabilities_for_input_backend(backend: &InputBackendKind) -> Vec<String> {
    let semantic = if matches!(
        backend,
        InputBackendKind::PortalRemoteDesktop
            | InputBackendKind::XTest
            | InputBackendKind::LinuxVirtualInput
    ) {
        SemanticBackendKind::Atspi
    } else {
        SemanticBackendKind::None
    };
    cua_service_capabilities_for_backends(backend, &semantic)
}

#[must_use]
pub fn cua_service_capabilities_for_backends(
    backend: &InputBackendKind,
    semantic: &SemanticBackendKind,
) -> Vec<String> {
    let supports_linux_input = matches!(
        backend,
        InputBackendKind::PortalRemoteDesktop
            | InputBackendKind::XTest
            | InputBackendKind::LinuxVirtualInput
    );
    let supports_atspi = *semantic == SemanticBackendKind::Atspi;
    CUA_SERVICE_CAPABILITIES
        .iter()
        .filter(|capability| {
            (**capability != APPSHOT_CAPTURE_CAPABILITY_V1
                || cfg!(any(target_os = "linux", target_os = "macos")))
                && match **capability {
                    "linux.activate_window" | "linux.get_screenshot" | LINUX_WINDOW_STATE_V1 => {
                        true
                    }
                    LINUX_BROWSER_URL_V1 => supports_atspi,
                    LINUX_EFFECT_V1 | LINUX_SEQUENCE_V1 => supports_linux_input && supports_atspi,
                    "linux.scroll.pixels" => *backend == InputBackendKind::PortalRemoteDesktop,
                    other if other.starts_with("linux.") => supports_linux_input,
                    _ => true,
                }
        })
        .map(|capability| (*capability).to_string())
        .collect()
}

#[must_use]
pub fn browser_control_mode_capability(mode: BrowserControlMode) -> String {
    format!(
        "{BROWSER_CONTROL_MODE_CAPABILITY_PREFIX}{}",
        match mode {
            BrowserControlMode::Browse => "browse",
        }
    )
}

#[must_use]
pub fn browser_control_mode_from_capabilities(
    capabilities: &[String],
) -> Option<BrowserControlMode> {
    capabilities.iter().find_map(|capability| {
        match capability.strip_prefix(BROWSER_CONTROL_MODE_CAPABILITY_PREFIX)? {
            "browse" => Some(BrowserControlMode::Browse),
            _ => None,
        }
    })
}

fn default_cua_protocol_version() -> u32 {
    CUA_SERVICE_PROTOCOL_VERSION
}

fn default_cua_service_version() -> String {
    CUA_SERVICE_VERSION.to_string()
}

fn default_cua_capabilities() -> Vec<String> {
    cua_service_capabilities()
}

fn default_cua_deadline_ms() -> u32 {
    CUA_SERVICE_MAX_DEADLINE_MS
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CuaRequestContext {
    pub session_id: String,
    pub turn_id: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub appshot_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub deadline_ms: Option<u32>,
}

impl CuaRequestContext {
    pub fn validate(&self) -> Result<(), &'static str> {
        if self.session_id.trim().is_empty() || self.turn_id.trim().is_empty() {
            return Err("session_id and turn_id must be non-empty");
        }
        if let Some(deadline_ms) = self.deadline_ms
            && !(1..=CUA_SERVICE_MAX_DEADLINE_MS).contains(&deadline_ms)
        {
            return Err("deadline_ms must be between 1 and 30000");
        }
        Ok(())
    }

    #[must_use]
    pub fn deadline_ms(&self) -> u32 {
        self.deadline_ms.unwrap_or_else(default_cua_deadline_ms)
    }

    #[must_use]
    pub fn turn_key(&self) -> (String, String) {
        (self.session_id.clone(), self.turn_id.clone())
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CuaMouseButton {
    Left,
    Right,
    Middle,
    #[serde(rename = "l")]
    L,
    #[serde(rename = "r")]
    R,
    #[serde(rename = "m")]
    M,
}

impl CuaMouseButton {
    #[must_use]
    pub fn canonical(self) -> Self {
        match self {
            Self::L => Self::Left,
            Self::R => Self::Right,
            Self::M => Self::Middle,
            button => button,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CuaScrollDirection {
    Up,
    Down,
    Left,
    Right,
    #[serde(rename = "u")]
    U,
    #[serde(rename = "d")]
    D,
    #[serde(rename = "l")]
    L,
    #[serde(rename = "r")]
    R,
}

impl CuaScrollDirection {
    #[must_use]
    pub fn canonical(self) -> Self {
        match self {
            Self::U => Self::Up,
            Self::D => Self::Down,
            Self::L => Self::Left,
            Self::R => Self::Right,
            direction => direction,
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum CuaActionRequest {
    Click {
        context: CuaRequestContext,
        x: f64,
        y: f64,
        mouse_button: Option<CuaMouseButton>,
        click_count: Option<u32>,
        key: Option<String>,
        post_action_sleep_ms: Option<u32>,
    },
    Drag {
        context: CuaRequestContext,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        key: Option<String>,
        post_action_sleep_ms: Option<u32>,
    },
    Move {
        context: CuaRequestContext,
        x: f64,
        y: f64,
        key: Option<String>,
        post_action_sleep_ms: Option<u32>,
    },
    PressKey {
        context: CuaRequestContext,
        key: String,
        post_action_sleep_ms: Option<u32>,
    },
    Scroll {
        context: CuaRequestContext,
        direction: CuaScrollDirection,
        pixels: Option<u32>,
        x: Option<f64>,
        y: Option<f64>,
        key: Option<String>,
        post_action_sleep_ms: Option<u32>,
    },
    TypeText {
        context: CuaRequestContext,
        text: String,
        post_action_sleep_ms: Option<u32>,
    },
}

impl CuaActionRequest {
    #[must_use]
    pub fn context(&self) -> &CuaRequestContext {
        match self {
            Self::Click { context, .. }
            | Self::Drag { context, .. }
            | Self::Move { context, .. }
            | Self::PressKey { context, .. }
            | Self::Scroll { context, .. }
            | Self::TypeText { context, .. } => context,
        }
    }

    #[must_use]
    pub fn post_action_sleep_ms(&self) -> Option<u32> {
        match self {
            Self::Click {
                post_action_sleep_ms,
                ..
            }
            | Self::Drag {
                post_action_sleep_ms,
                ..
            }
            | Self::Move {
                post_action_sleep_ms,
                ..
            }
            | Self::PressKey {
                post_action_sleep_ms,
                ..
            }
            | Self::Scroll {
                post_action_sleep_ms,
                ..
            }
            | Self::TypeText {
                post_action_sleep_ms,
                ..
            } => *post_action_sleep_ms,
        }
    }
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum CuaCancelStatus {
    CancelRequested,
    AlreadyCancelled,
    NotFound,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct CuaScreenshot {
    pub filepath: String,
    pub bytes_base64: String,
    pub mime_type: String,
    pub width: u32,
    pub height: u32,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MacWindowTarget {
    pub window_id: String,
    pub pid: u32,
}

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum MacControlAction {
    ShowMenu,
    Pick,
    Increment,
    Decrement,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum MacOperation {
    Press {
        element_index: usize,
    },
    PerformAction {
        element_index: usize,
        action: MacControlAction,
    },
    /// Both fields count UTF-16 code units in the observed editor.
    SelectText {
        element_index: usize,
        offset: u32,
        length: u32,
    },
    /// A command listed by `mac_menu`, by its position in that list.
    PressMenu {
        menu_id: String,
        command: usize,
    },
    DragBetween {
        from_x: f64,
        from_y: f64,
        destination: MacDragDestination,
        to_x: f64,
        to_y: f64,
    },
    ActivateWindow {},
    Click {
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mouse_button: Option<CuaMouseButton>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        click_count: Option<u32>,
    },
    Drag {
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
    },
    Move {
        x: f64,
        y: f64,
    },
    PressKey {
        key: String,
    },
    Scroll {
        x: f64,
        y: f64,
        direction: CuaScrollDirection,
    },
    SetValue {
        element_index: usize,
        value: String,
    },
    TypeText {
        text: String,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
pub struct MacDragDestination {
    pub window_id: String,
    pub pid: u32,
    pub appshot_id: String,
    pub snapshot_id: String,
}

/// Only the daemon can attach a snapshot. Never deserialize resolved
/// Accessibility references, window ownership or coordinate transforms.
#[derive(Debug)]
pub enum CuaBackendRequest {
    DragBetween {
        source: Box<AppStateSnapshot>,
        from: (f64, f64),
        destination: Box<AppStateSnapshot>,
        to: (f64, f64),
    },
    Desktop(CuaActionRequest),
    Window {
        operation: MacOperation,
        effect: Option<(MacEffect, std::time::Instant)>,
        background_only: bool,
        snapshot: Box<AppStateSnapshot>,
    },
}

#[derive(Debug, Clone, PartialEq)]
pub enum CuaBackendResponse {
    Action,
    Window(Box<ActionOutcome>),
    Effect(Box<ActionOutcome>, MacEffectReceipt),
    Screenshots(Vec<CuaScreenshot>),
}

#[derive(Debug, Clone)]
pub struct CuaCancellation(Arc<AtomicBool>, Arc<tokio::sync::Notify>);

impl CuaCancellation {
    #[must_use]
    pub fn new() -> Self {
        Self(Arc::new(AtomicBool::new(false)), Arc::default())
    }

    #[must_use]
    pub fn is_cancelled(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }

    pub fn cancel(&self) {
        self.0.store(true, Ordering::Release);
        self.1.notify_waiters();
    }

    pub async fn cancelled(&self) {
        let notified = self.1.notified();
        if !self.is_cancelled() {
            notified.await;
        }
    }
}

impl Default for CuaCancellation {
    fn default() -> Self {
        Self::new()
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
pub enum ServiceRequest {
    Health,
    #[serde(rename = "mac_appshot")]
    MacAppShot {
        context: CuaRequestContext,
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<MacWindowTarget>,
        #[serde(default)]
        frontmost: bool,
        #[serde(default)]
        flags: AppShotCaptureFlags,
        /// Follows a `background_only` action, so it takes no presence hold.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        background_only: bool,
    },
    #[serde(rename = "mac_compact_map")]
    MacCompactMap {
        context: CuaRequestContext,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<MacWindowTarget>,
        #[serde(default)]
        frontmost: bool,
        #[serde(default)]
        options: super::MacCompactMapOptions,
    },
    /// The menu commands of the observed window's application (`mac.menu.v1`).
    /// It opens no menu and sends no input.
    MacMenu {
        context: CuaRequestContext,
        window: MacWindowTarget,
        snapshot_id: String,
    },
    #[serde(rename = "mac_operator_session")]
    MacOperatorSession {
        context: CuaRequestContext,
        action: Box<super::OperatorSessionAction>,
    },
    /// Guide-only overlay annotations (`mac.guidance.v1`). Carries no input,
    /// focus, activation, or sleep-prevention authority.
    #[serde(rename = "mac_guidance")]
    MacGuidance {
        context: CuaRequestContext,
        action: Box<super::MacGuidanceAction>,
    },
    MacSequence {
        context: CuaRequestContext,
        plan: Box<super::MacSequence>,
    },
    MacAction {
        #[serde(default, skip_serializing_if = "super::is_false")]
        background_only: bool,
        context: CuaRequestContext,
        window: MacWindowTarget,
        snapshot_id: String,
        operation: MacOperation,
        #[serde(
            default,
            deserialize_with = "super::mac_effect::present",
            skip_serializing_if = "Option::is_none"
        )]
        effect: Option<MacEffect>,
        #[serde(default)]
        post_action_sleep_ms: u32,
    },
    Click {
        context: CuaRequestContext,
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mouse_button: Option<CuaMouseButton>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        click_count: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_action_sleep_ms: Option<u32>,
    },
    Drag {
        context: CuaRequestContext,
        from_x: f64,
        from_y: f64,
        to_x: f64,
        to_y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_action_sleep_ms: Option<u32>,
    },
    GetScreenshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<CuaRequestContext>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        mouse_size_px: Option<u32>,
    },
    Move {
        context: CuaRequestContext,
        x: f64,
        y: f64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_action_sleep_ms: Option<u32>,
    },
    PressKey {
        context: CuaRequestContext,
        key: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_action_sleep_ms: Option<u32>,
    },
    Scroll {
        context: CuaRequestContext,
        direction: CuaScrollDirection,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        pixels: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        x: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        y: Option<f64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        key: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_action_sleep_ms: Option<u32>,
    },
    TypeText {
        context: CuaRequestContext,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_action_sleep_ms: Option<u32>,
    },
    CancelTurn {
        session_id: String,
        turn_id: String,
        reason: String,
    },
    Doctor,
    SetupAccessibility,
    SetupWindowTargeting,
    LaunchApplication {
        command: String,
        #[serde(default)]
        args: Vec<String>,
    },
    /// Launch or reuse one installed application, identified on macOS by its
    /// bundle identifier and on Linux by the name of its desktop entry.
    /// Accepts no command line or arguments.
    LaunchInstalledApplication {
        bundle_id: String,
    },
    ListApps,
    ListWindows,
    FocusedWindow,
    ActivateWindow {
        #[serde(default, skip_serializing_if = "super::is_false")]
        background_only: bool,
        #[serde(default)]
        target: WindowTarget,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<CuaRequestContext>,
    },
    GetAppState {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        selector: Option<AppSelector>,
        #[serde(default, skip_serializing_if = "is_default_capture_screen")]
        capture_screen: CaptureScreenMode,
    },
    GetAppStateForWindow {
        target: WindowTarget,
        #[serde(default, skip_serializing_if = "is_default_capture_screen")]
        capture_screen: CaptureScreenMode,
    },
    LinuxAction {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<CuaRequestContext>,
        window: WindowTarget,
        snapshot_id: String,
        request: Box<ActionRequest>,
        #[serde(
            default,
            deserialize_with = "super::mac_effect::present",
            skip_serializing_if = "Option::is_none"
        )]
        effect: Option<MacEffect>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        post_action_sleep_ms: Option<u64>,
    },
    LinuxSequence {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<CuaRequestContext>,
        plan: Box<super::LinuxSequence>,
    },
    Screenshot {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<WindowTarget>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        display_target: Option<DisplayTarget>,
    },
    #[serde(rename = "appshot_capture")]
    AppShotCapture {
        request_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        target: Option<WindowTarget>,
        #[serde(default)]
        frontmost: bool,
        #[serde(default)]
        flags: AppShotCaptureFlags,
    },
    PhoneDirectCreateEnrollment,
    ResetPortalTokens,
    AgentCursorStatus,
    SetAgentCursor {
        state: AgentCursorState,
    },
    HideAgentCursor {
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    ShowAgentCursor,
    Browser {
        request: BrowserRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        identity: Option<BrowserSessionIdentity>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<BrowserRequestContext>,
    },
    CancelBrowserOperation {
        connection_id: String,
        operation_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    BrowserClientDisconnected {
        connection_id: String,
    },
    Phone {
        request: PhoneRequest,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        context: Option<super::PhoneRequestContext>,
    },
    SessionPresence {
        action: SessionPresenceAction,
    },
    /// A single-use MCP connection. A write-half close withdraws this
    /// action but leaves the response channel open for the final outcome.
    McpAction {
        #[serde(default, skip_serializing_if = "super::is_false")]
        background_only: bool,
        request: Box<ActionRequest>,
    },
    ExecuteAction {
        request: Box<ActionRequest>,
    },
}

fn is_default_capture_screen(mode: &CaptureScreenMode) -> bool {
    *mode == CaptureScreenMode::default()
}

impl ServiceRequest {
    /// Whether re-sending this exact request after an ambiguous failure (one
    /// where the daemon may already have received and executed it) is safe.
    ///
    /// Idempotent requests converge to the same observable state no matter how
    /// many times they run (reads, status/listing, focus-set, cursor-set,
    /// setup convergence). Non-idempotent requests perform an action whose
    /// effect compounds on repetition (a click, a keystroke, launching a
    /// process) — retrying those blind after a lost response can double-execute
    /// them. New variants are forced through this match at compile time so an
    /// addition can never silently default to "safe to retry".
    #[must_use]
    pub fn is_idempotent(&self) -> bool {
        match self {
            Self::Health
            | Self::GetScreenshot { .. }
            | Self::Doctor
            | Self::ListApps
            | Self::ListWindows
            | Self::FocusedWindow
            | Self::GetAppState { .. }
            | Self::GetAppStateForWindow { .. }
            | Self::Screenshot { .. }
            | Self::AppShotCapture { .. }
            | Self::MacAppShot { .. }
            | Self::MacCompactMap { .. }
            | Self::MacMenu { .. }
            | Self::AgentCursorStatus
            | Self::SetAgentCursor { .. }
            | Self::HideAgentCursor { .. }
            | Self::ShowAgentCursor
            | Self::SetupAccessibility
            | Self::SetupWindowTargeting
            | Self::CancelBrowserOperation { .. }
            | Self::BrowserClientDisconnected { .. }
            // Focus-set converges: activating the same window twice ends in
            // the same focused state as activating it once.
            | Self::ActivateWindow { .. } => true,
            Self::Move { .. } => true,
            Self::LaunchApplication { .. }
            | Self::LaunchInstalledApplication { .. }
            | Self::PhoneDirectCreateEnrollment
            | Self::ResetPortalTokens
            | Self::SessionPresence { .. }
            | Self::McpAction { .. }
            | Self::ExecuteAction { .. }
            | Self::LinuxAction { .. }
            | Self::LinuxSequence { .. }
            | Self::MacSequence { .. }
            | Self::MacAction { .. }
            | Self::Click { .. }
            | Self::Drag { .. }
            | Self::PressKey { .. }
            | Self::Scroll { .. }
            | Self::TypeText { .. } => false,
            Self::CancelTurn { .. } => true,
            Self::MacOperatorSession { action, .. } => action.is_idempotent(),
            Self::MacGuidance { action, .. } => action.is_idempotent(),
            Self::Browser { request, .. } => request.is_idempotent(),
            Self::Phone { request, .. } => request.is_idempotent(),
        }
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
#[serde(tag = "type", rename_all = "snake_case", deny_unknown_fields)]
// boxing would churn the wire/model contract; revisit if size matters
#[allow(clippy::large_enum_variant)]
pub enum ServiceResponse {
    MacSequence {
        session_id: String,
        turn_id: String,
        snapshot_id: String,
        receipt: super::MacSequenceReceipt,
    },
    #[serde(rename = "mac_compact_map")]
    MacCompactMap {
        session_id: String,
        turn_id: String,
        window: MacWindowTarget,
        update: Box<super::CompactContextUpdate>,
        ax_round_trips: usize,
    },
    MacMenu {
        session_id: String,
        turn_id: String,
        snapshot_id: String,
        menu: super::MacMenu,
    },
    #[serde(rename = "mac_operator_session")]
    MacOperatorSession {
        session_id: String,
        turn_id: String,
        result: Box<super::OperatorSessionResult>,
    },
    #[serde(rename = "mac_guidance")]
    MacGuidance {
        session_id: String,
        turn_id: String,
        result: Box<super::MacGuidanceResult>,
    },
    MacAction {
        session_id: String,
        turn_id: String,
        snapshot_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effect: Option<MacEffectReceipt>,
        outcome: Box<ActionOutcome>,
    },
    Health {
        ok: bool,
        service_socket: String,
        #[serde(default = "default_cua_protocol_version")]
        protocol_version: u32,
        #[serde(default = "default_cua_service_version")]
        service_version: String,
        #[serde(default = "default_cua_capabilities")]
        capabilities: Vec<String>,
        #[serde(default)]
        desktop_env: BTreeMap<String, String>,
        #[serde(default)]
        browser_env: BTreeMap<String, String>,
    },
    Click {
        ok: bool,
        session_id: String,
        turn_id: String,
    },
    Drag {
        ok: bool,
        session_id: String,
        turn_id: String,
    },
    GetScreenshot {
        ok: bool,
        screenshots: Vec<CuaScreenshot>,
    },
    Move {
        ok: bool,
        session_id: String,
        turn_id: String,
    },
    PressKey {
        ok: bool,
        session_id: String,
        turn_id: String,
    },
    Scroll {
        ok: bool,
        session_id: String,
        turn_id: String,
    },
    TypeText {
        ok: bool,
        session_id: String,
        turn_id: String,
    },
    CancelTurn {
        ok: bool,
        session_id: String,
        turn_id: String,
        status: CuaCancelStatus,
    },
    Doctor {
        report: Box<DoctorReport>,
    },
    SetupAccessibility {
        report: Box<AccessibilitySetupReport>,
    },
    SetupWindowTargeting {
        report: Box<WindowTargetingSetupReport>,
    },
    LaunchApplication {
        pid: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination_appshot: Option<Box<AppShotEnvelope>>,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        diagnostics: Vec<DiagnosticEntry>,
        /// The request matched an instance that was already running, so
        /// nothing new was launched.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        reused_running_instance: bool,
        /// Whether the application was observed frontmost after the launch;
        /// absent when it could not be measured.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        frontmost: Option<bool>,
    },
    ListApps {
        environment: EnvironmentInfo,
        apps: Vec<AppInfo>,
        diagnostics: Vec<DiagnosticEntry>,
    },
    ListWindows {
        environment: EnvironmentInfo,
        windows: Vec<WindowInfo>,
        diagnostics: Vec<DiagnosticEntry>,
    },
    FocusedWindow {
        environment: EnvironmentInfo,
        window: Option<Box<WindowInfo>>,
        diagnostics: Vec<DiagnosticEntry>,
    },
    ActivateWindow {
        outcome: ActionOutcome,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        destination_appshot: Option<Box<AppShotEnvelope>>,
    },
    AppShotRequired {
        rejection: Box<AppShotRequired>,
    },
    GetAppState {
        snapshot: Box<AppStateSnapshot>,
    },
    GetAppStateForWindow {
        snapshot: Box<AppStateSnapshot>,
    },
    LinuxAction {
        snapshot_id: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        effect: Option<MacEffectReceipt>,
        outcome: ActionOutcome,
    },
    LinuxSequence {
        snapshot_id: String,
        receipt: super::MacSequenceReceipt,
    },
    Screenshot {
        snapshot: Box<AppStateSnapshot>,
    },
    #[serde(rename = "appshot_capture")]
    AppShotCapture {
        result: Box<AppShotCaptureResult>,
    },
    PhoneDirectEnrollment {
        payload: Box<PhoneEnrollmentPayload>,
    },
    ResetPortalTokens {
        cleared: bool,
        token_path: String,
        dropped_cached_session: bool,
    },
    AgentCursorStatus {
        capabilities: AgentCursorCapabilities,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<AgentCursorState>,
        diagnostics: Vec<DiagnosticEntry>,
    },
    SetAgentCursor {
        capabilities: AgentCursorCapabilities,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<AgentCursorState>,
        diagnostics: Vec<DiagnosticEntry>,
    },
    HideAgentCursor {
        capabilities: AgentCursorCapabilities,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<AgentCursorState>,
        diagnostics: Vec<DiagnosticEntry>,
    },
    ShowAgentCursor {
        capabilities: AgentCursorCapabilities,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        state: Option<AgentCursorState>,
        diagnostics: Vec<DiagnosticEntry>,
    },
    Browser {
        response: BrowserResponse,
    },
    Phone {
        response: PhoneResponse,
    },
    SessionPresence {
        status: SessionPresenceStatus,
    },
    ExecuteAction {
        outcome: ActionOutcome,
    },
    Error {
        #[serde(default, skip_serializing)]
        ok: bool,
        code: String,
        message: String,
        #[serde(default, skip_serializing)]
        session_id: Option<String>,
        #[serde(default, skip_serializing)]
        turn_id: Option<String>,
        #[serde(default, skip_serializing)]
        retry: Option<String>,
    },
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum SessionPresenceAction {
    Ensure(SessionPresenceIntent),
    Release {
        #[serde(default)]
        relock: bool,
    },
    Status,
}

#[cfg(test)]
mod tests {
    use serde_json::json;

    use super::super::test_support::{
        action_outcome, app_state_snapshot, cursor_capabilities, cursor_state, doctor_report,
        environment_info, setup_command_report, window_info,
    };
    use super::super::{ObservationCause, ObservationStatus};
    use super::*;
    use crate::{
        AccessibilitySetupReport, ActionName, BrowserClaimTabResponse, BrowserListTabsResponse,
        BrowserMoveMouseResponse, BrowserOpenResponse, BrowserRequest, BrowserResponse,
        BrowserStatusReport, BrowserTab, BrowserTargetAvailability, BrowserTargetKind,
        PhoneBackendKind, PhoneCallerProvenance, PhoneListDevicesRequest, PhoneListDevicesResponse,
        PhoneMcpClientInfo, PhoneRequest, PhoneRequestContext, PhoneResponse, PhoneSessionSelector,
        PhoneStatusReport, PhoneStatusRequest, PhoneTapRequest, WindowTargetingSetupReport,
    };

    #[test]
    fn browser_control_mode_capability_round_trips_and_ignores_legacy_health() {
        {
            let mode = BrowserControlMode::Browse;
            let capabilities = vec![
                BROWSER_CONTROL_CAPABILITY_V1.to_owned(),
                browser_control_mode_capability(mode),
            ];
            assert_eq!(
                browser_control_mode_from_capabilities(&capabilities),
                Some(mode)
            );
        }
        assert_eq!(browser_control_mode_from_capabilities(&[]), None);
    }

    #[test]
    fn service_request_idempotency_matches_the_classification_table() {
        let idempotent = [
            ServiceRequest::Health,
            ServiceRequest::Doctor,
            ServiceRequest::SetupAccessibility,
            ServiceRequest::SetupWindowTargeting,
            ServiceRequest::ListApps,
            ServiceRequest::ListWindows,
            ServiceRequest::FocusedWindow,
            ServiceRequest::ActivateWindow {
                background_only: false,
                target: WindowTarget::default(),
                context: None,
            },
            ServiceRequest::GetAppState {
                selector: None,
                capture_screen: CaptureScreenMode::default(),
            },
            ServiceRequest::GetAppStateForWindow {
                target: WindowTarget {
                    window_id: Some("w1".to_string()),
                    ..Default::default()
                },
                capture_screen: CaptureScreenMode::Never,
            },
            ServiceRequest::Screenshot {
                target: None,
                display_target: None,
            },
            ServiceRequest::AgentCursorStatus,
            ServiceRequest::SetAgentCursor {
                state: cursor_state(),
            },
            ServiceRequest::HideAgentCursor { reason: None },
            ServiceRequest::ShowAgentCursor,
            ServiceRequest::Browser {
                request: BrowserRequest::Status,
                identity: None,
                context: None,
            },
            ServiceRequest::Phone {
                request: PhoneRequest::Status(PhoneStatusRequest::default()),
                context: None,
            },
        ];
        for request in idempotent {
            assert!(request.is_idempotent(), "expected idempotent: {request:?}");
        }

        let non_idempotent = [
            ServiceRequest::PhoneDirectCreateEnrollment,
            ServiceRequest::LaunchApplication {
                command: "kcalc".to_string(),
                args: Vec::new(),
            },
            ServiceRequest::LaunchInstalledApplication {
                bundle_id: "com.example.Fixture".to_string(),
            },
            ServiceRequest::ResetPortalTokens,
            ServiceRequest::SessionPresence {
                action: SessionPresenceAction::Status,
            },
            ServiceRequest::ExecuteAction {
                request: Box::new(ActionRequest {
                    action: ActionName::Click,
                    appshot_id: None,
                    snapshot_id: None,
                    element_index: None,
                    arguments: json!({}),
                    resolved_element: None,
                    resolved_target_element: None,
                    resolved_capture: None,
                    resolved_focused_app: None,
                    environment: None,
                }),
            },
            ServiceRequest::LinuxAction {
                context: None,
                window: WindowTarget {
                    window_id: Some("w1".to_string()),
                    ..Default::default()
                },
                snapshot_id: "snap-1".to_string(),
                request: Box::new(ActionRequest {
                    action: ActionName::Click,
                    appshot_id: None,
                    snapshot_id: Some("snap-1".to_string()),
                    element_index: Some(0),
                    arguments: json!({}),
                    resolved_element: None,
                    resolved_target_element: None,
                    resolved_capture: None,
                    resolved_focused_app: None,
                    environment: None,
                }),
                effect: None,
                post_action_sleep_ms: None,
            },
            ServiceRequest::LinuxSequence {
                context: None,
                plan: Box::new(super::super::LinuxSequence {
                    window: WindowTarget {
                        window_id: Some("w1".to_string()),
                        ..Default::default()
                    },
                    snapshot_id: "snap-1".to_string(),
                    deadline_unix_ms: 1_800_000_000_000,
                    background_only: false,
                    reversible_presses: vec!["A".to_string(), "B".to_string()],
                    steps: vec![
                        super::super::MacSequenceStep {
                            id: 1,
                            element_index: 0,
                            effect: MacEffect::WindowTitle {
                                expected: "A".to_string(),
                            },
                        },
                        super::super::MacSequenceStep {
                            id: 2,
                            element_index: 1,
                            effect: MacEffect::WindowTitle {
                                expected: "B".to_string(),
                            },
                        },
                    ],
                }),
            },
            ServiceRequest::Browser {
                identity: None,
                context: None,
                request: BrowserRequest::Click {
                    target: Some(BrowserTargetKind::UserChrome),
                    tab_id: "123".to_string(),
                    appshot_id: None,
                    x: 10.0,
                    y: 10.0,
                },
            },
            ServiceRequest::Phone {
                request: PhoneRequest::Tap(PhoneTapRequest {
                    session: PhoneSessionSelector::default(),
                    phone_snapshot_id: None,
                    x: 10.0,
                    y: 10.0,
                    use_device_coordinates: false,
                }),
                context: None,
            },
        ];
        for request in non_idempotent {
            assert!(
                !request.is_idempotent(),
                "expected non-idempotent: {request:?}"
            );
        }
    }

    #[test]
    fn service_request_variants_preserve_type_tags() {
        let requests = [
            (ServiceRequest::Health, "health"),
            (ServiceRequest::Doctor, "doctor"),
            (ServiceRequest::SetupAccessibility, "setup_accessibility"),
            (
                ServiceRequest::SetupWindowTargeting,
                "setup_window_targeting",
            ),
            (
                ServiceRequest::LaunchApplication {
                    command: "kcalc".to_string(),
                    args: vec!["--help".to_string()],
                },
                "launch_application",
            ),
            (
                ServiceRequest::LaunchInstalledApplication {
                    bundle_id: "com.example.Fixture".to_string(),
                },
                "launch_installed_application",
            ),
            (ServiceRequest::ListApps, "list_apps"),
            (ServiceRequest::ListWindows, "list_windows"),
            (ServiceRequest::FocusedWindow, "focused_window"),
            (
                ServiceRequest::ActivateWindow {
                    background_only: false,
                    target: WindowTarget {
                        window_id: Some("w1".to_string()),
                        ..Default::default()
                    },
                    context: None,
                },
                "activate_window",
            ),
            (
                ServiceRequest::GetAppState {
                    selector: None,
                    capture_screen: CaptureScreenMode::Always,
                },
                "get_app_state",
            ),
            (
                ServiceRequest::Screenshot {
                    target: Some(WindowTarget {
                        window_id: Some("w1".to_string()),
                        ..Default::default()
                    }),
                    display_target: None,
                },
                "screenshot",
            ),
            (ServiceRequest::ResetPortalTokens, "reset_portal_tokens"),
            (ServiceRequest::AgentCursorStatus, "agent_cursor_status"),
            (
                ServiceRequest::SetAgentCursor {
                    state: cursor_state(),
                },
                "set_agent_cursor",
            ),
            (
                ServiceRequest::HideAgentCursor {
                    reason: Some("test".to_string()),
                },
                "hide_agent_cursor",
            ),
            (ServiceRequest::ShowAgentCursor, "show_agent_cursor"),
            (
                ServiceRequest::Browser {
                    request: BrowserRequest::Status,
                    identity: None,
                    context: None,
                },
                "browser",
            ),
            (
                ServiceRequest::Browser {
                    identity: None,
                    context: None,
                    request: BrowserRequest::ListTabs {
                        target: Some(BrowserTargetKind::UserChrome),
                    },
                },
                "browser",
            ),
            (
                ServiceRequest::Browser {
                    identity: None,
                    context: None,
                    request: BrowserRequest::Open {
                        target: Some(BrowserTargetKind::UserChrome),
                        url: Some("https://example.test/".to_string()),
                    },
                },
                "browser",
            ),
            (
                ServiceRequest::Browser {
                    identity: None,
                    context: None,
                    request: BrowserRequest::ClaimTab {
                        target: Some(BrowserTargetKind::UserChrome),
                        tab_id: "123".to_string(),
                    },
                },
                "browser",
            ),
            (
                ServiceRequest::Browser {
                    identity: None,
                    context: None,
                    request: BrowserRequest::MoveMouse {
                        target: Some(BrowserTargetKind::UserChrome),
                        tab_id: "123".to_string(),
                        appshot_id: None,
                        x: 240.0,
                        y: 160.0,
                        wait_for_arrival: true,
                    },
                },
                "browser",
            ),
            (
                ServiceRequest::Phone {
                    request: PhoneRequest::Status(PhoneStatusRequest::default()),
                    context: None,
                },
                "phone",
            ),
            (
                ServiceRequest::Phone {
                    request: PhoneRequest::ListDevices(PhoneListDevicesRequest::default()),
                    context: None,
                },
                "phone",
            ),
            (
                ServiceRequest::PhoneDirectCreateEnrollment,
                "phone_direct_create_enrollment",
            ),
            (
                ServiceRequest::SessionPresence {
                    action: SessionPresenceAction::Ensure(SessionPresenceIntent {
                        unlock: true,
                        inhibit_lock: true,
                        inhibit_suspend: true,
                    }),
                },
                "session_presence",
            ),
            (
                ServiceRequest::ExecuteAction {
                    request: Box::new(ActionRequest {
                        action: ActionName::Click,
                        appshot_id: None,
                        snapshot_id: None,
                        element_index: None,
                        arguments: json!({}),
                        resolved_element: None,
                        resolved_target_element: None,
                        resolved_capture: None,
                        resolved_focused_app: None,
                        environment: None,
                    }),
                },
                "execute_action",
            ),
        ];

        for (request, expected_type) in requests {
            let rendered = serde_json::to_value(request).expect("request should serialize");
            assert_eq!(rendered["type"], expected_type);
        }
    }

    #[test]
    fn screenshot_request_serializes_display_selectors() {
        let rendered = serde_json::to_value(ServiceRequest::Screenshot {
            target: None,
            display_target: Some(DisplayTarget {
                display_id: Some("kwin:HDMI-A-1".to_string()),
                display_name: None,
                display_index: None,
            }),
        })
        .expect("screenshot request should serialize");

        assert_eq!(rendered["type"], "screenshot");
        assert_eq!(rendered["display_target"]["display_id"], "kwin:HDMI-A-1");
        assert!(rendered.get("capture_all_displays").is_none());

        let rendered = serde_json::to_value(ServiceRequest::Screenshot {
            target: None,
            display_target: None,
        })
        .expect("primary screenshot request should serialize");

        assert_eq!(rendered["type"], "screenshot");
        assert!(rendered.get("display_target").is_none());
    }

    #[test]
    fn appshot_capture_capability_is_independent_of_input_permission() {
        for backend in [InputBackendKind::None, InputBackendKind::CgEvent] {
            let capabilities = cua_service_capabilities_for_input_backend(&backend);
            assert_eq!(
                capabilities
                    .iter()
                    .any(|c| c == APPSHOT_CAPTURE_CAPABILITY_V1),
                cfg!(any(target_os = "linux", target_os = "macos"))
            );
        }
    }

    #[test]
    fn appshot_capture_contract_round_trips() {
        let request = ServiceRequest::AppShotCapture {
            request_id: "composer-request-1".to_string(),
            target: Some(WindowTarget {
                window_id: Some("kwin:42".to_string()),
                ..Default::default()
            }),
            frontmost: false,
            flags: AppShotCaptureFlags {
                include_ax_text: false,
            },
        };
        let rendered = serde_json::to_value(&request).expect("AppShot request serializes");
        assert_eq!(rendered["type"], "appshot_capture");
        assert_eq!(rendered["request_id"], "composer-request-1");
        assert_eq!(rendered["target"]["window_id"], "kwin:42");
        assert_eq!(rendered["flags"]["include_ax_text"], false);
        assert!(rendered.get("frontmost").is_some());
        assert_eq!(
            serde_json::from_value::<ServiceRequest>(rendered).expect("AppShot round trip"),
            request
        );
        assert!(request.is_idempotent());
    }

    #[test]
    fn browser_service_request_uses_nested_type_tag() {
        let rendered = serde_json::to_value(ServiceRequest::Browser {
            identity: None,
            context: None,
            request: BrowserRequest::Open {
                target: Some(BrowserTargetKind::UserChrome),
                url: Some("https://example.test/".to_string()),
            },
        })
        .expect("browser request should serialize");

        assert_eq!(rendered["type"], "browser");
        assert_eq!(rendered["request"]["type"], "open");
        assert_eq!(rendered["request"]["target"], "user_chrome");
        assert_eq!(rendered["request"]["url"], "https://example.test/");
    }

    #[test]
    fn browser_cancellation_and_disconnect_requests_have_stable_wire_shapes() {
        let cancellation = ServiceRequest::CancelBrowserOperation {
            connection_id: "mcp-connection".to_string(),
            operation_id: "op-mcp-connection-0001".to_string(),
            reason: Some("caller cancelled".to_string()),
        };
        let rendered = serde_json::to_value(&cancellation).expect("cancellation serializes");
        assert_eq!(
            rendered,
            json!({
                "type": "cancel_browser_operation",
                "connection_id": "mcp-connection",
                "operation_id": "op-mcp-connection-0001",
                "reason": "caller cancelled"
            })
        );
        assert_eq!(
            serde_json::from_value::<ServiceRequest>(rendered).expect("cancellation round trip"),
            cancellation
        );

        let without_reason = serde_json::to_value(ServiceRequest::CancelBrowserOperation {
            connection_id: "mcp-connection".to_string(),
            operation_id: "op-mcp-connection-0002".to_string(),
            reason: None,
        })
        .expect("reasonless cancellation serializes");
        assert!(without_reason.get("reason").is_none());

        let disconnected = ServiceRequest::BrowserClientDisconnected {
            connection_id: "mcp-connection".to_string(),
        };
        let rendered = serde_json::to_value(&disconnected).expect("disconnect serializes");
        assert_eq!(
            rendered,
            json!({
                "type": "browser_client_disconnected",
                "connection_id": "mcp-connection"
            })
        );
        assert_eq!(
            serde_json::from_value::<ServiceRequest>(rendered).expect("disconnect round trip"),
            disconnected
        );
        assert!(cancellation.is_idempotent());
        assert!(disconnected.is_idempotent());
    }

    #[test]
    fn browser_service_request_context_round_trips_and_legacy_request_stays_readable() {
        let request = ServiceRequest::Browser {
            request: BrowserRequest::Status,
            identity: Some(BrowserSessionIdentity {
                session_id: "codex-session".to_string(),
                turn_id: "codex-turn".to_string(),
                thread_id: Some("codex-thread".to_string()),
            }),
            context: Some(BrowserRequestContext {
                provenance: super::super::browser::BrowserCallerProvenance {
                    caller: super::super::browser::BrowserCallerKind::CodexDesktop,
                    source: super::super::browser::BrowserProvenanceSource::InstallerDeclaration,
                    connection_id: "mcp-connection".to_string(),
                    declared_caller: Some("codex_desktop".to_string()),
                    client_info: Some(super::super::browser::BrowserMcpClientInfo {
                        name: "codex".to_string(),
                        version: "1.2.3".to_string(),
                        title: Some("Codex Desktop".to_string()),
                    }),
                },
                logical_identity: super::super::browser::BrowserLogicalIdentity {
                    session_id: "codex-session".to_string(),
                    thread_id: Some("codex-thread".to_string()),
                    turn_id: Some("codex-turn".to_string()),
                },
                operation_identity: super::super::browser::BrowserOperationIdentity {
                    operation_id: "mcp:mcp-connection:abcd".to_string(),
                    request_id_fingerprint: "abcd".to_string(),
                },
            }),
        };

        let rendered = serde_json::to_value(&request).expect("browser context should serialize");
        assert_eq!(rendered["identity"]["session_id"], "codex-session");
        assert_eq!(rendered["context"]["provenance"]["caller"], "codex_desktop");
        assert_eq!(
            rendered["context"]["provenance"]["connection_id"],
            "mcp-connection"
        );
        assert!(
            rendered["context"]["provenance"]
                .get("mcp_connection_id")
                .is_none()
        );
        assert_eq!(
            rendered["context"]["provenance"]["client_info"]["title"],
            "Codex Desktop"
        );
        assert_eq!(
            rendered["context"]["operation_identity"]["operation_id"],
            "mcp:mcp-connection:abcd"
        );
        assert_eq!(
            serde_json::from_value::<ServiceRequest>(rendered).expect("new request round trip"),
            request
        );

        let legacy = serde_json::from_value::<ServiceRequest>(json!({
            "type": "browser",
            "request": { "type": "status" },
            "identity": {
                "session_id": "legacy-session",
                "turn_id": "legacy-turn"
            }
        }))
        .expect("legacy browser request should remain readable");
        assert!(matches!(
            legacy,
            ServiceRequest::Browser {
                context: None,
                identity: Some(_),
                ..
            }
        ));
    }

    #[test]
    fn activate_window_context_round_trips_and_legacy_request_stays_readable() {
        let context = CuaRequestContext {
            session_id: "node-repl-session".to_string(),
            appshot_id: None,
            turn_id: "node-repl-turn".to_string(),
            deadline_ms: Some(1_234),
        };
        let request = ServiceRequest::ActivateWindow {
            background_only: false,
            target: WindowTarget {
                window_id: Some("window-1".to_string()),
                ..Default::default()
            },
            context: Some(context.clone()),
        };

        let rendered = serde_json::to_value(&request).expect("window context should serialize");
        assert_eq!(rendered["context"]["session_id"], "node-repl-session");
        assert_eq!(rendered["context"]["turn_id"], "node-repl-turn");
        assert_eq!(rendered["context"]["deadline_ms"], 1_234);
        assert_eq!(
            serde_json::from_value::<ServiceRequest>(rendered)
                .expect("context-bearing window request should round trip"),
            request
        );

        let legacy = serde_json::from_value::<ServiceRequest>(json!({
            "type": "activate_window",
            "target": { "window_id": "legacy-window" }
        }))
        .expect("legacy context-free window request should remain readable");
        assert_eq!(
            legacy,
            ServiceRequest::ActivateWindow {
                background_only: false,
                target: WindowTarget {
                    window_id: Some("legacy-window".to_string()),
                    ..Default::default()
                },
                context: None,
            }
        );
        let rendered_legacy =
            serde_json::to_value(legacy).expect("legacy window request should serialize");
        assert!(rendered_legacy.get("context").is_none());
    }

    #[test]
    fn browser_scroll_request_preserves_optional_target_point() {
        let viewport_scroll = BrowserRequest::Scroll {
            target: Some(BrowserTargetKind::UserChrome),
            tab_id: "123".to_string(),
            appshot_id: None,
            delta_x: 0.0,
            delta_y: 400.0,
            x: None,
            y: None,
        };
        let rendered =
            serde_json::to_value(&viewport_scroll).expect("browser request should serialize");
        assert!(rendered.get("x").is_none());
        assert!(rendered.get("y").is_none());

        let parsed: BrowserRequest = serde_json::from_value(json!({
            "type": "scroll",
            "target": "user_chrome",
            "tab_id": "123",
            "delta_x": 0.0,
            "delta_y": 400.0
        }))
        .expect("missing target point should deserialize");
        assert_eq!(parsed, viewport_scroll);

        let targeted_scroll = BrowserRequest::Scroll {
            target: Some(BrowserTargetKind::UserChrome),
            tab_id: "123".to_string(),
            appshot_id: None,
            delta_x: 0.0,
            delta_y: 400.0,
            x: Some(10.0),
            y: Some(20.0),
        };
        let rendered =
            serde_json::to_value(targeted_scroll).expect("browser request should serialize");
        assert_eq!(rendered["x"], 10.0);
        assert_eq!(rendered["y"], 20.0);
    }

    #[test]
    fn browser_snapshot_request_preserves_optional_text_limit() {
        let default_snapshot = BrowserRequest::Snapshot {
            target: Some(BrowserTargetKind::UserChrome),
            tab_id: "123".to_string(),
            text_limit: None,
            element_offset: None,
            element_limit: None,
            element_query: None,
        };
        let rendered =
            serde_json::to_value(&default_snapshot).expect("browser request should serialize");
        assert!(rendered.get("text_limit").is_none());
        assert!(rendered.get("element_offset").is_none());
        assert!(rendered.get("element_limit").is_none());
        assert!(rendered.get("element_query").is_none());

        let parsed: BrowserRequest = serde_json::from_value(json!({
            "type": "snapshot",
            "target": "user_chrome",
            "tab_id": "123"
        }))
        .expect("missing text_limit should deserialize");
        assert_eq!(parsed, default_snapshot);

        let limited_snapshot = BrowserRequest::Snapshot {
            target: Some(BrowserTargetKind::UserChrome),
            tab_id: "123".to_string(),
            text_limit: Some(4000),
            element_offset: Some(5),
            element_limit: Some(25),
            element_query: Some("settings".to_string()),
        };
        let rendered =
            serde_json::to_value(limited_snapshot).expect("browser request should serialize");
        assert_eq!(rendered["text_limit"], 4000);
        assert_eq!(rendered["element_offset"], 5);
        assert_eq!(rendered["element_limit"], 25);
        assert_eq!(rendered["element_query"], "settings");
    }

    #[test]
    fn browser_screenshot_request_defaults_to_returning_image_data() {
        let default_screenshot = BrowserRequest::Screenshot {
            target: Some(BrowserTargetKind::UserChrome),
            tab_id: "123".to_string(),
            include_image_data: true,
        };
        let rendered =
            serde_json::to_value(&default_screenshot).expect("browser request should serialize");
        assert!(rendered.get("include_image_data").is_none());

        let parsed: BrowserRequest = serde_json::from_value(json!({
            "type": "screenshot",
            "target": "user_chrome",
            "tab_id": "123"
        }))
        .expect("missing include_image_data should deserialize");
        assert_eq!(parsed, default_screenshot);

        let path_only_screenshot = BrowserRequest::Screenshot {
            target: Some(BrowserTargetKind::UserChrome),
            tab_id: "123".to_string(),
            include_image_data: false,
        };
        let rendered =
            serde_json::to_value(path_only_screenshot).expect("browser request should serialize");
        assert_eq!(rendered["include_image_data"], false);
    }

    #[test]
    fn browser_move_mouse_request_defaults_to_waiting_for_arrival() {
        let parsed: BrowserRequest = serde_json::from_value(json!({
            "type": "move_mouse",
            "target": "user_chrome",
            "tab_id": "123",
            "x": 240.0,
            "y": 160.0
        }))
        .expect("missing wait_for_arrival should deserialize");

        assert_eq!(
            parsed,
            BrowserRequest::MoveMouse {
                target: Some(BrowserTargetKind::UserChrome),
                tab_id: "123".to_string(),
                appshot_id: None,
                x: 240.0,
                y: 160.0,
                wait_for_arrival: true,
            }
        );
    }

    #[test]
    fn service_response_variants_preserve_type_tags() {
        let environment = environment_info();
        let diagnostics = Vec::new();
        let cursor_capabilities = cursor_capabilities();
        let cursor_state = Some(cursor_state());
        let responses = [
            (
                ServiceResponse::Health {
                    ok: true,
                    service_socket: "/tmp/socket".to_string(),
                    protocol_version: CUA_SERVICE_PROTOCOL_VERSION,
                    service_version: CUA_SERVICE_VERSION.to_string(),
                    capabilities: cua_service_capabilities(),
                    desktop_env: Default::default(),
                    browser_env: Default::default(),
                },
                "health",
            ),
            (
                ServiceResponse::Doctor {
                    report: Box::new(doctor_report()),
                },
                "doctor",
            ),
            (
                ServiceResponse::SetupAccessibility {
                    report: Box::new(AccessibilitySetupReport {
                        before: Box::new(doctor_report()),
                        accessibility_command: setup_command_report(),
                        after: Box::new(doctor_report()),
                        changed: false,
                        requires_restart: false,
                    }),
                },
                "setup_accessibility",
            ),
            (
                ServiceResponse::SetupWindowTargeting {
                    report: Box::new(WindowTargetingSetupReport {
                        extension_dir: "/tmp/ext".to_string(),
                        wrote_files: false,
                        enable_command: setup_command_report(),
                        windows: Vec::new(),
                        windows_error: None,
                        requires_shell_reload: false,
                        message: "ok".to_string(),
                        permissions_hint: None,
                    }),
                },
                "setup_window_targeting",
            ),
            (
                ServiceResponse::LaunchApplication {
                    pid: 4321,
                    destination_appshot: None,
                    diagnostics: vec![],
                    reused_running_instance: false,
                    frontmost: None,
                },
                "launch_application",
            ),
            (
                ServiceResponse::ListApps {
                    environment: environment.clone(),
                    apps: Vec::new(),
                    diagnostics: diagnostics.clone(),
                },
                "list_apps",
            ),
            (
                ServiceResponse::ListWindows {
                    environment: environment.clone(),
                    windows: vec![window_info()],
                    diagnostics: diagnostics.clone(),
                },
                "list_windows",
            ),
            (
                ServiceResponse::FocusedWindow {
                    environment: environment.clone(),
                    window: Some(Box::new(window_info())),
                    diagnostics: diagnostics.clone(),
                },
                "focused_window",
            ),
            (
                ServiceResponse::ActivateWindow {
                    outcome: action_outcome(),
                    destination_appshot: None,
                },
                "activate_window",
            ),
            (
                ServiceResponse::GetAppState {
                    snapshot: Box::new(app_state_snapshot()),
                },
                "get_app_state",
            ),
            (
                ServiceResponse::Screenshot {
                    snapshot: Box::new(app_state_snapshot()),
                },
                "screenshot",
            ),
            (
                ServiceResponse::ResetPortalTokens {
                    cleared: true,
                    token_path: "/tmp/tokens".to_string(),
                    dropped_cached_session: true,
                },
                "reset_portal_tokens",
            ),
            (
                ServiceResponse::AgentCursorStatus {
                    capabilities: cursor_capabilities.clone(),
                    state: cursor_state.clone(),
                    diagnostics: diagnostics.clone(),
                },
                "agent_cursor_status",
            ),
            (
                ServiceResponse::SetAgentCursor {
                    capabilities: cursor_capabilities.clone(),
                    state: cursor_state.clone(),
                    diagnostics: diagnostics.clone(),
                },
                "set_agent_cursor",
            ),
            (
                ServiceResponse::HideAgentCursor {
                    capabilities: cursor_capabilities.clone(),
                    state: cursor_state.clone(),
                    diagnostics: diagnostics.clone(),
                },
                "hide_agent_cursor",
            ),
            (
                ServiceResponse::ShowAgentCursor {
                    capabilities: cursor_capabilities,
                    state: cursor_state,
                    diagnostics,
                },
                "show_agent_cursor",
            ),
            (browser_status_response(), "browser"),
            (
                ServiceResponse::Browser {
                    response: BrowserResponse::ListTabs {
                        response: BrowserListTabsResponse {
                            target: None,
                            tabs: Vec::new(),
                            total: 0,
                            diagnostics: Vec::new(),
                        },
                    },
                },
                "browser",
            ),
            (
                ServiceResponse::Browser {
                    response: BrowserResponse::Open {
                        response: BrowserOpenResponse {
                            target: BrowserTargetKind::UserChrome,
                            tab: Some(browser_tab()),
                            destination_appshot: None,
                            diagnostics: Vec::new(),
                        },
                    },
                },
                "browser",
            ),
            (
                ServiceResponse::Browser {
                    response: BrowserResponse::ClaimTab {
                        response: BrowserClaimTabResponse {
                            target: BrowserTargetKind::UserChrome,
                            tab: Some(browser_tab()),
                            diagnostics: Vec::new(),
                        },
                    },
                },
                "browser",
            ),
            (
                ServiceResponse::Browser {
                    response: BrowserResponse::MoveMouse {
                        response: BrowserMoveMouseResponse {
                            target: BrowserTargetKind::UserChrome,
                            tab_id: "tab-1".to_string(),
                            x: 240.0,
                            y: 160.0,
                            wait_for_arrival: true,
                            diagnostics: Vec::new(),
                        },
                    },
                },
                "browser",
            ),
            (phone_status_response(), "phone"),
            (
                ServiceResponse::Phone {
                    response: PhoneResponse::Devices(PhoneListDevicesResponse {
                        devices: Vec::new(),
                        adb_path: None,
                        adb_version: None,
                        diagnostics: Vec::new(),
                    }),
                },
                "phone",
            ),
            (
                ServiceResponse::SessionPresence {
                    status: SessionPresenceStatus::unsupported("none"),
                },
                "session_presence",
            ),
            (
                ServiceResponse::ExecuteAction {
                    outcome: action_outcome(),
                },
                "execute_action",
            ),
            (
                ServiceResponse::Error {
                    ok: false,
                    code: "Failed".to_string(),
                    message: "boom".to_string(),
                    session_id: None,
                    turn_id: None,
                    retry: None,
                },
                "error",
            ),
        ];

        for (response, expected_type) in responses {
            let rendered = serde_json::to_value(response).expect("response should serialize");
            assert_eq!(rendered["type"], expected_type);
        }
    }

    #[test]
    fn browser_service_response_uses_nested_type_tag() {
        let rendered = serde_json::to_value(browser_status_response())
            .expect("browser response should serialize");

        assert_eq!(rendered["type"], "browser");
        assert_eq!(rendered["response"]["type"], "status");
        assert_eq!(rendered["response"]["report"]["enabled"], true);
    }

    #[test]
    fn phone_service_request_uses_nested_type_tag() {
        let rendered = serde_json::to_value(ServiceRequest::Phone {
            request: PhoneRequest::ListDevices(PhoneListDevicesRequest::default()),
            context: None,
        })
        .expect("phone request should serialize");

        assert_eq!(rendered["type"], "phone");
        assert_eq!(rendered["request"]["type"], "list_devices");
        assert!(rendered.get("context").is_none());

        let legacy: ServiceRequest = serde_json::from_value(json!({
            "type": "phone",
            "request": { "type": "status", "refresh_devices": false }
        }))
        .expect("legacy phone envelope without context should remain valid");
        assert_eq!(
            legacy,
            ServiceRequest::Phone {
                request: PhoneRequest::Status(PhoneStatusRequest::default()),
                context: None,
            }
        );
    }

    #[test]
    fn phone_service_request_context_has_exact_stable_wire_shape() {
        let context = PhoneRequestContext {
            session_id: Some("session-1".to_string()),
            turn_id: Some("turn-2".to_string()),
            caller_provenance: Some(PhoneCallerProvenance::OpenCode),
            identity_synthetic: Some(true),
            client_info: Some(PhoneMcpClientInfo {
                name: "opencode".to_string(),
                version: "1.4.0".to_string(),
                title: Some("OpenCode".to_string()),
            }),
        };
        let request = ServiceRequest::Phone {
            request: PhoneRequest::Status(PhoneStatusRequest::default()),
            context: Some(context.clone()),
        };
        let rendered = serde_json::to_value(&request).expect("phone context should serialize");
        assert_eq!(
            rendered,
            json!({
                "type": "phone",
                "request": { "type": "status" },
                "context": {
                    "session_id": "session-1",
                    "turn_id": "turn-2",
                    "caller_provenance": "opencode",
                    "identity_synthetic": true,
                    "client_info": {
                        "name": "opencode",
                        "version": "1.4.0",
                        "title": "OpenCode"
                    }
                }
            })
        );
        assert_eq!(
            serde_json::from_value::<ServiceRequest>(rendered)
                .expect("phone context should deserialize"),
            request
        );

        let partial: ServiceRequest = serde_json::from_value(json!({
            "type": "phone",
            "request": { "type": "status" },
            "context": {
                "session_id": "partial-session",
                "client_info": { "name": "node_repl", "version": "1" }
            }
        }))
        .expect("partial Phone context should remain valid");
        let ServiceRequest::Phone {
            context: Some(partial),
            ..
        } = partial
        else {
            panic!("expected contextual Phone request");
        };
        assert_eq!(partial.session_id.as_deref(), Some("partial-session"));
        assert_eq!(partial.turn_id, None);
        assert_eq!(partial.caller_provenance, None);
        assert_eq!(partial.identity_synthetic, None);

        let empty: ServiceRequest = serde_json::from_value(json!({
            "type": "phone",
            "request": { "type": "status" },
            "context": {}
        }))
        .expect("empty Phone context should remain valid");
        let ServiceRequest::Phone {
            context: Some(empty),
            ..
        } = empty
        else {
            panic!("expected empty contextual Phone request");
        };
        assert_eq!(
            empty,
            PhoneRequestContext {
                session_id: None,
                turn_id: None,
                caller_provenance: None,
                identity_synthetic: None,
                client_info: None,
            }
        );
    }

    #[test]
    fn phone_service_response_uses_nested_type_tag() {
        let rendered =
            serde_json::to_value(phone_status_response()).expect("phone response should serialize");

        // `ServiceResponse::Phone` wraps the inner enum under `response`. The
        // inner `PhoneResponse` is an internally-tagged newtype enum, so the
        // payload's own fields flatten next to its `type` tag.
        assert_eq!(rendered["type"], "phone");
        assert_eq!(rendered["response"]["type"], "status");
        assert_eq!(rendered["response"]["enabled"], true);
    }

    #[test]
    fn mac_window_protocol_is_strict_and_never_replays_input() {
        let frame = json!({
            "type": "mac_action",
            "context": {"session_id":"s","turn_id":"t","appshot_id":"shot"},
            "window": {"window_id":"34","pid":77},
            "snapshot_id":"state",
            "operation":{"kind":"click","x":33.5,"y":44.0},
            "post_action_sleep_ms":0
        });
        let request: ServiceRequest = serde_json::from_value(frame.clone()).unwrap();
        assert!(!request.is_idempotent());
        assert_eq!(serde_json::to_value(request).unwrap(), frame);
        for flag in [true, false] {
            let mut input = frame.clone();
            input["background_only"] = json!(flag);
            let request: ServiceRequest = serde_json::from_value(input.clone()).unwrap();
            assert!(!request.is_idempotent());
            assert_eq!(
                serde_json::to_value(request).unwrap(),
                if flag { input } else { frame.clone() }
            );
        }
        for invalid in [json!("true"), json!(null), json!(1)] {
            let mut input = frame.clone();
            input["background_only"] = invalid;
            assert!(serde_json::from_value::<ServiceRequest>(input).is_err());
        }
        for operation in [
            json!({"kind":"press","element_index":0,"x":1,"y":1}),
            json!({"kind":"press","backend_ref":"foreign"}),
            json!({"kind":"click","x":1,"y":1,"element_index":2}),
            json!({"kind":"perform_action","element_index":2,"action":"AXRaise"}),
            json!({"kind":"select_text","element_index":2,"offset":0,"length":-1}),
        ] {
            assert!(serde_json::from_value::<MacOperation>(operation).is_err());
        }
        for key in ["key", "element_identifier", "resolved_capture"] {
            let mut invalid = frame.clone();
            invalid["operation"][key] = json!("foreign");
            assert!(serde_json::from_value::<ServiceRequest>(invalid).is_err());
        }
    }

    #[test]
    fn cua_service_fixture_and_backward_health_shape_round_trip() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/service-protocol-cua-js.json"
        )))
        .expect("frozen CUA service fixture must remain valid JSON");
        assert_eq!(fixture["schema_version"], 1);
        assert_eq!(fixture["mac"]["capabilities"], json!(MAC_CUA_CAPABILITIES));
        let words = &fixture["mac"]["observation"];
        for (confidence, reuse) in [("verified", "revalidate"), ("unverified", "read_only")] {
            let value =
                json!({"confidence": confidence, "reuse": reuse, "causes": words["causes"]});
            let status: ObservationStatus = serde_json::from_value(value.clone()).unwrap();
            assert_eq!(
                status.causes.len(),
                ObservationCause::SemanticsUnconfirmed as usize + 1
            );
            assert_eq!(serde_json::to_value(status).unwrap(), value);
        }
        assert_eq!(words["confidence"], json!(["verified", "unverified"]));
        assert_eq!(words["reuse"], json!(["revalidate", "read_only"]));
        for (name, value) in fixture["mac"]["requests"].as_object().unwrap() {
            let request: ServiceRequest = serde_json::from_value(value.clone()).expect(name);
            assert_eq!(
                request.is_idempotent(),
                ["capture", "list", "menu"].contains(&name.as_str()),
                "{name}"
            );
            assert_eq!(serde_json::to_value(request).unwrap(), *value);
        }
        assert_eq!(fixture["protocol"]["version"], CUA_SERVICE_PROTOCOL_VERSION);
        assert_eq!(fixture["wire"]["max_frame_bytes"], 64 * 1024 * 1024);
        assert_eq!(
            fixture["health"]["example"]["capabilities"],
            serde_json::to_value(cua_service_capabilities()).expect("capabilities serialize")
        );

        let health_request: ServiceRequest =
            serde_json::from_value(fixture["health"]["request"].clone())
                .expect("health request should decode");
        assert_eq!(health_request, ServiceRequest::Health);

        let health_response: ServiceResponse =
            serde_json::from_value(fixture["health"]["example"].clone())
                .expect("health response example should decode");
        let ServiceResponse::Health {
            protocol_version,
            service_version,
            capabilities,
            ..
        } = health_response
        else {
            panic!("fixture health response should use the health tag");
        };
        assert_eq!(protocol_version, CUA_SERVICE_PROTOCOL_VERSION);
        assert_eq!(service_version, CUA_SERVICE_VERSION);
        assert_eq!(capabilities, cua_service_capabilities());

        let old_health: ServiceResponse = serde_json::from_value(json!({
            "type": "health",
            "ok": true,
            "service_socket": "/tmp/sky-cua/service.sock"
        }))
        .expect("old health response must remain decodable");
        let ServiceResponse::Health {
            protocol_version,
            service_version,
            capabilities,
            ..
        } = old_health
        else {
            panic!("old health response should use the health tag");
        };
        assert_eq!(protocol_version, CUA_SERVICE_PROTOCOL_VERSION);
        assert_eq!(service_version, CUA_SERVICE_VERSION);
        assert_eq!(capabilities, cua_service_capabilities());
    }

    #[test]
    fn cua_screenshot_serializes_one_base64_payload_and_accepts_legacy_data_url() {
        let screenshot = CuaScreenshot {
            filepath: "/tmp/capture.webp".to_string(),
            bytes_base64: "UklGRg==".to_string(),
            mime_type: "image/webp".to_string(),
            width: 800,
            height: 600,
        };
        let rendered = serde_json::to_value(&screenshot).expect("screenshot should serialize");
        assert_eq!(rendered["bytes_base64"], "UklGRg==");
        assert!(rendered.get("data_url").is_none());

        let legacy: CuaScreenshot = serde_json::from_value(json!({
            "filepath": "/tmp/capture.webp",
            "bytes_base64": "UklGRg==",
            "data_url": "data:image/webp;base64,UklGRg==",
            "mime_type": "image/webp",
            "width": 800,
            "height": 600
        }))
        .expect("legacy duplicated data_url should remain accepted");
        assert_eq!(legacy, screenshot);
    }

    #[test]
    fn cua_requests_encode_context_and_aliases_without_wire_drift() {
        let context = CuaRequestContext {
            session_id: "session-1".to_string(),
            appshot_id: None,
            turn_id: "turn-1".to_string(),
            deadline_ms: Some(30_000),
        };
        let rendered = serde_json::to_value(ServiceRequest::Click {
            context: context.clone(),
            x: 10.5,
            y: 20.25,
            mouse_button: Some(CuaMouseButton::M),
            click_count: Some(2),
            key: Some("Ctrl".to_string()),
            post_action_sleep_ms: Some(0),
        })
        .expect("CUA click should serialize");
        assert_eq!(rendered["type"], "click");
        assert_eq!(rendered["context"]["session_id"], "session-1");
        assert_eq!(rendered["context"]["deadline_ms"], 30_000);
        assert_eq!(rendered["mouse_button"], "m");
        assert_eq!(rendered["click_count"], 2);

        let cancel: ServiceRequest = serde_json::from_value(json!({
            "type": "cancel_turn",
            "session_id": "session-1",
            "turn_id": "turn-1",
            "reason": "deadline"
        }))
        .expect("CancelTurn should decode");
        assert!(cancel.is_idempotent());
        assert!(
            ServiceRequest::Move {
                context,
                x: 1.0,
                y: 2.0,
                key: None,
                post_action_sleep_ms: None,
            }
            .is_idempotent()
        );
    }

    #[test]
    fn cua_scroll_pixel_capability_tracks_active_input_backend() {
        let portal =
            cua_service_capabilities_for_input_backend(&InputBackendKind::PortalRemoteDesktop);
        assert!(portal.iter().any(|value| value == "linux.scroll.pixels"));

        for backend in [InputBackendKind::XTest, InputBackendKind::LinuxVirtualInput] {
            let capabilities = cua_service_capabilities_for_input_backend(&backend);
            assert!(
                !capabilities
                    .iter()
                    .any(|value| value == "linux.scroll.pixels")
            );
            assert!(
                capabilities
                    .iter()
                    .any(|value| value == "linux.scroll.direction")
            );
        }

        let unavailable = cua_service_capabilities_for_input_backend(&InputBackendKind::None);
        assert!(!unavailable.iter().any(|value| value == "linux.scroll"));
        assert!(
            unavailable
                .iter()
                .any(|value| value == "linux.activate_window")
        );
        assert!(
            unavailable
                .iter()
                .any(|value| value == "linux.get_screenshot")
        );
        assert!(
            unavailable
                .iter()
                .any(|value| value == LINUX_WINDOW_STATE_V1)
        );
        assert!(
            !unavailable
                .iter()
                .any(|value| value == LINUX_BROWSER_URL_V1)
        );
        assert!(!unavailable.iter().any(|value| value == LINUX_EFFECT_V1));
        assert!(!unavailable.iter().any(|value| value == LINUX_SEQUENCE_V1));

        // AT-SPI without input exposes browser URL + window state, not verified writes.
        let atspi_only = cua_service_capabilities_for_backends(
            &InputBackendKind::None,
            &SemanticBackendKind::Atspi,
        );
        assert!(atspi_only.iter().any(|v| v == LINUX_WINDOW_STATE_V1));
        assert!(atspi_only.iter().any(|v| v == LINUX_BROWSER_URL_V1));
        assert!(!atspi_only.iter().any(|v| v == LINUX_EFFECT_V1));
        assert!(!atspi_only.iter().any(|v| v == LINUX_SEQUENCE_V1));

        // Input without AT-SPI does not advertise AT-SPI-dependent capabilities.
        let input_only = cua_service_capabilities_for_backends(
            &InputBackendKind::PortalRemoteDesktop,
            &SemanticBackendKind::None,
        );
        assert!(input_only.iter().any(|v| v == LINUX_WINDOW_STATE_V1));
        assert!(!input_only.iter().any(|v| v == LINUX_BROWSER_URL_V1));
        assert!(!input_only.iter().any(|v| v == LINUX_EFFECT_V1));
        assert!(!input_only.iter().any(|v| v == LINUX_SEQUENCE_V1));

        // Full Linux readiness advertises all four capabilities.
        let full_linux = cua_service_capabilities_for_backends(
            &InputBackendKind::PortalRemoteDesktop,
            &SemanticBackendKind::Atspi,
        );
        for cap in [
            LINUX_WINDOW_STATE_V1,
            LINUX_BROWSER_URL_V1,
            LINUX_EFFECT_V1,
            LINUX_SEQUENCE_V1,
        ] {
            assert!(full_linux.iter().any(|v| v == cap), "missing {cap}");
        }
    }

    #[test]
    fn linux_action_rejects_explicit_null_effect_and_browser_url_omits_none() {
        let bad_null = json!({
            "type": "linux_action",
            "window": { "window_id": "w1" },
            "snapshot_id": "snap-1",
            "request": {
                "action": "click",
                "snapshot_id": "snap-1",
                "element_index": 0,
                "arguments": {}
            },
            "effect": null
        });
        assert!(serde_json::from_value::<ServiceRequest>(bad_null).is_err());

        let mut snap = app_state_snapshot();
        let without_url = serde_json::to_value(&snap).unwrap();
        assert!(without_url.get("browser_url").is_none());

        snap.browser_url = Some("https://example.test/docs".to_string());
        let with_url = serde_json::to_value(&snap).unwrap();
        assert_eq!(with_url["browser_url"], "https://example.test/docs");
        let decoded: AppStateSnapshot = serde_json::from_value(with_url).unwrap();
        assert_eq!(
            decoded.browser_url.as_deref(),
            Some("https://example.test/docs")
        );
    }

    #[test]
    fn protocol_v1_error_serialization_preserves_legacy_shape() {
        let rendered = serde_json::to_value(ServiceResponse::Error {
            ok: false,
            code: "SKY_CUA_INVALID_CONTEXT".to_string(),
            message: "invalid".to_string(),
            session_id: Some("session".to_string()),
            turn_id: Some("turn".to_string()),
            retry: Some("never".to_string()),
        })
        .expect("error response should serialize");
        assert_eq!(
            rendered,
            json!({
                "type": "error",
                "code": "SKY_CUA_INVALID_CONTEXT",
                "message": "invalid"
            })
        );
    }

    #[test]
    fn mac_compact_map_wire_fixture_round_trips_and_validates() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/mac-compact-map-v1.json"
        )))
        .expect("mac compact map fixture must remain valid JSON");
        assert_eq!(fixture["capability"], MAC_COMPACT_MAP_V1);
        assert!(MAC_CUA_CAPABILITIES.contains(&MAC_COMPACT_MAP_V1));

        for key in ["request", "frontmost_request"] {
            let request: ServiceRequest = serde_json::from_value(fixture[key].clone()).expect(key);
            assert!(request.is_idempotent());
            assert_eq!(serde_json::to_value(&request).unwrap(), fixture[key]);
        }

        let response: ServiceResponse =
            serde_json::from_value(fixture["response"].clone()).expect("response decodes");
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            fixture["response"]
        );

        let mut bad = fixture["request"].clone();
        bad["unexpected"] = json!(true);
        assert!(serde_json::from_value::<ServiceRequest>(bad).is_err());

        let mut bad_opts = super::super::MacCompactMapOptions {
            max_elements: Some(0),
            ..Default::default()
        };
        assert!(bad_opts.validate().is_err());
        bad_opts.max_elements = Some(super::super::COMPACT_MAP_MAX_ELEMENTS_LIMIT + 1);
        assert!(bad_opts.validate().is_err());
        bad_opts.max_elements = Some(32);
        bad_opts.max_response_bytes = Some(128);
        assert!(bad_opts.validate().is_err());
        bad_opts.max_response_bytes = Some(8192);
        assert!(bad_opts.validate().is_ok());
    }

    #[test]
    fn mac_guidance_wire_fixture_round_trips_and_validates() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/mac-guidance-v1.json"
        )))
        .expect("mac guidance fixture must remain valid JSON");
        assert_eq!(fixture["capability"], super::super::MAC_GUIDANCE_V1);
        // Independent of the input capability set: never implied by it.
        assert!(!MAC_CUA_CAPABILITIES.contains(&super::super::MAC_GUIDANCE_V1));

        for (key, expected_idempotent) in [
            ("open_request", false),
            ("upsert_request", false),
            ("pending_decision_request", false),
            ("resolve_decision_request", true),
            ("status_request", true),
            ("close_request", true),
        ] {
            let request: ServiceRequest = serde_json::from_value(fixture[key].clone()).expect(key);
            assert_eq!(request.is_idempotent(), expected_idempotent, "{key}");
            let ServiceRequest::MacGuidance { action, .. } = &request else {
                panic!("expected MacGuidance for {key}");
            };
            action.validate().expect(key);
        }

        let response: ServiceResponse =
            serde_json::from_value(fixture["upsert_response"].clone()).expect("upsert_response");
        assert_eq!(
            serde_json::to_value(&response).unwrap(),
            fixture["upsert_response"]
        );

        let mut smuggled = fixture["upsert_request"].clone();
        smuggled["action"]["mark"]["authority"] = json!("pending_decision_feedback_only");
        assert!(serde_json::from_value::<ServiceRequest>(smuggled).is_err());
        let mut unknown = fixture["open_request"].clone();
        unknown["action"]["click"] = json!(true);
        assert!(serde_json::from_value::<ServiceRequest>(unknown).is_err());
    }

    #[test]
    fn mac_operator_session_wire_fixture_round_trips_and_validates() {
        let fixture: serde_json::Value = serde_json::from_str(include_str!(concat!(
            env!("CARGO_MANIFEST_DIR"),
            "/tests/fixtures/mac-operator-session-v1.json"
        )))
        .expect("mac operator session fixture must remain valid JSON");
        assert_eq!(fixture["capability"], MAC_OPERATOR_SESSION_V1);
        assert!(MAC_CUA_CAPABILITIES.contains(&MAC_OPERATOR_SESSION_V1));

        for (key, expected_idempotent) in [
            ("open_request", false),
            ("poll_request", true),
            ("propose_request", false),
            ("resume_request", false),
            ("close_request", false),
        ] {
            let request: ServiceRequest = serde_json::from_value(fixture[key].clone()).expect(key);
            assert_eq!(request.is_idempotent(), expected_idempotent, "{key}");
            if let ServiceRequest::MacOperatorSession { action, .. } = &request {
                action.validate().expect(key);
            } else {
                panic!("expected MacOperatorSession for {key}");
            }
            assert_eq!(serde_json::to_value(&request).unwrap(), fixture[key]);
        }

        for key in ["open_response", "propose_response"] {
            let response: ServiceResponse =
                serde_json::from_value(fixture[key].clone()).expect(key);
            assert_eq!(serde_json::to_value(&response).unwrap(), fixture[key]);
        }

        let mut bad = fixture["open_request"].clone();
        bad["action"]["unexpected"] = json!(true);
        assert!(serde_json::from_value::<ServiceRequest>(bad).is_err());

        let bad_wait: ServiceRequest = serde_json::from_value(json!({
            "type": "mac_operator_session",
            "context": { "session_id": "s", "turn_id": "t" },
            "action": {
                "op": "poll",
                "session_id": "op-1",
                "caller_token": "tok-1",
                "wait_ms": 5001
            }
        }))
        .unwrap();
        let ServiceRequest::MacOperatorSession { action, .. } = bad_wait else {
            unreachable!()
        };
        assert!(action.validate().is_err());

        let bad_settle: ServiceRequest = serde_json::from_value(json!({
            "type": "mac_operator_session",
            "context": { "session_id": "s", "turn_id": "t" },
            "action": {
                "op": "resume",
                "session_id": "op-1",
                "caller_token": "tok-1",
                "settle_ms": 2001
            }
        }))
        .unwrap();
        let ServiceRequest::MacOperatorSession { action, .. } = bad_settle else {
            unreachable!()
        };
        assert!(action.validate().is_err());
    }

    fn phone_status_response() -> ServiceResponse {
        ServiceResponse::Phone {
            response: PhoneResponse::Status(PhoneStatusReport {
                enabled: true,
                adb_available: false,
                adb_path: None,
                adb_version: None,
                adb_server_running: None,
                scrcpy_available: false,
                scrcpy_path: None,
                scrcpy_version: None,
                companion_enabled: true,
                mdns_available: false,
                default_serial: None,
                default_backend: PhoneBackendKind::Auto,
                sessions: Vec::new(),
                devices: Vec::new(),
                diagnostics: Vec::new(),
            }),
        }
    }

    fn browser_status_response() -> ServiceResponse {
        ServiceResponse::Browser {
            response: BrowserResponse::Status {
                report: BrowserStatusReport {
                    enabled: true,
                    available_targets: vec![BrowserTargetAvailability {
                        target: BrowserTargetKind::UserChrome,
                        available: true,
                        detail: "ok".to_string(),
                    }],
                    tabs_known: Some(0),
                    browser_integration: None,
                    control_plane: None,
                    diagnostics: Vec::new(),
                },
            },
        }
    }

    fn browser_tab() -> BrowserTab {
        BrowserTab {
            tab_id: "tab-1".to_string(),
            target: BrowserTargetKind::UserChrome,
            title: Some("Example".to_string()),
            url: Some("https://example.test/".to_string()),
            active: true,
        }
    }
}
