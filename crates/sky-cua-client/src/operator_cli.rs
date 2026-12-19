use std::process::ExitCode;

use anyhow::{Result, anyhow, bail};
use serde_json::{Value, json};
use sky_cua_platform::model::{
    AppSelector, CaptureScreenMode, CuaRequestContext, GuidanceAnchor, GuidanceMarkInput,
    GuidanceRect, GuidanceTargetRef, MacCompactMapOptions, MacGuidanceAction, MacWindowTarget,
    OperatorCommand as OperatorSessionCommand, OperatorSessionAction, OperatorSessionMode,
    PHONE_SMS_QUERY_SCHEMA, PendingDecisionOutcome, PhoneRequest, PhoneResponse,
    PhoneSmsQueryRequest, PhoneSmsQueryResponse, ServiceRequest, ServiceResponse,
    SessionPresenceAction, SessionPresenceIntent, compact_context::PruningMode,
};

use crate::service_launcher::ServiceClient;
use sky_cua_mcp::app_state::AppStateDetail;
use sky_cua_mcp::heuristics::HeuristicsRegistry;
use sky_cua_mcp::mcp_tools::enrich_snapshot;
use sky_cua_mcp::output_shapes::{
    list_apps_error_diagnostic, setup_accessibility_is_error, setup_window_targeting_is_error,
    summary_snapshot,
};

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum CliMode {
    Mcp,
    ClearPortalTokens,
    Operator(OperatorCommand),
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) enum OperatorCommand {
    Health,
    Doctor,
    SetupAccessibility,
    SetupWindowTargeting,
    ListApps,
    ListWindows,
    FocusedWindow,
    GetAppState(GetAppStateArgs),
    MacCompactMap(Box<MacCompactMapArgs>),
    MacOperatorSession(Box<MacOperatorSessionArgs>),
    MacGuidance(Box<MacGuidanceArgs>),
    SessionPresence(SessionPresenceAction),
    CuaRequest(Box<ServiceRequest>),
    SmsQuery(PhoneSmsQueryArgs),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct GetAppStateArgs {
    selector: Option<AppSelector>,
    detail: AppStateDetail,
    capture_screen: CaptureScreenMode,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct MacCompactMapArgs {
    context: CuaRequestContext,
    target: Option<MacWindowTarget>,
    frontmost: bool,
    options: MacCompactMapOptions,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MacOperatorSessionArgs {
    context: CuaRequestContext,
    action: OperatorSessionAction,
}

#[derive(Debug, Clone, PartialEq)]
pub(crate) struct MacGuidanceArgs {
    context: CuaRequestContext,
    action: MacGuidanceAction,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct PhoneSmsQueryArgs {
    profile: String,
    start_ms: u64,
    end_ms: u64,
    limit: u32,
    cursor: Option<String>,
}

#[derive(Debug, Clone, PartialEq)]
struct RenderedResponse {
    payload: Value,
    exit_code: ExitCode,
}

impl OperatorCommand {
    pub(crate) fn service_request(&self) -> ServiceRequest {
        match self {
            Self::Health => ServiceRequest::Health,
            Self::Doctor => ServiceRequest::Doctor,
            Self::SetupAccessibility => ServiceRequest::SetupAccessibility,
            Self::SetupWindowTargeting => ServiceRequest::SetupWindowTargeting,
            Self::ListApps => ServiceRequest::ListApps,
            Self::ListWindows => ServiceRequest::ListWindows,
            Self::FocusedWindow => ServiceRequest::FocusedWindow,
            Self::GetAppState(args) => ServiceRequest::GetAppState {
                selector: args.selector.clone(),
                capture_screen: args.capture_screen,
            },
            Self::MacCompactMap(args) => ServiceRequest::MacCompactMap {
                context: args.context.clone(),
                target: args.target.clone(),
                frontmost: args.frontmost,
                options: args.options.clone(),
            },
            Self::MacOperatorSession(args) => ServiceRequest::MacOperatorSession {
                context: args.context.clone(),
                action: Box::new(args.action.clone()),
            },
            Self::MacGuidance(args) => ServiceRequest::MacGuidance {
                context: args.context.clone(),
                action: Box::new(args.action.clone()),
            },
            Self::SessionPresence(action) => ServiceRequest::SessionPresence {
                action: action.clone(),
            },
            Self::CuaRequest(request) => request.as_ref().clone(),
            Self::SmsQuery(args) => ServiceRequest::Phone {
                request: PhoneRequest::SmsQuery(PhoneSmsQueryRequest {
                    profile: args.profile.clone(),
                    start_ms: args.start_ms,
                    end_ms: args.end_ms,
                    limit: args.limit,
                    cursor: args.cursor.clone(),
                }),
                context: None,
            },
        }
    }
}

pub(crate) fn parse_cli_mode<I>(args: I) -> Result<CliMode>
where
    I: IntoIterator<Item = String>,
{
    let mut args = args.into_iter();
    let Some(mode) = args.next() else {
        return Ok(CliMode::Mcp);
    };
    let rest: Vec<String> = args.collect();
    match mode.as_str() {
        "mcp" => {
            ensure_no_extra_args(&mode, &rest)?;
            Ok(CliMode::Mcp)
        }
        "clear-portal-tokens" => {
            ensure_no_extra_args(&mode, &rest)?;
            Ok(CliMode::ClearPortalTokens)
        }
        "health" => parse_simple_mode(rest, OperatorCommand::Health),
        "doctor" => parse_simple_mode(rest, OperatorCommand::Doctor),
        "setup-accessibility" => parse_simple_mode(rest, OperatorCommand::SetupAccessibility),
        "setup-window-targeting" => parse_simple_mode(rest, OperatorCommand::SetupWindowTargeting),
        "list-apps" => parse_simple_mode(rest, OperatorCommand::ListApps),
        "list-windows" => parse_simple_mode(rest, OperatorCommand::ListWindows),
        "focused-window" => parse_simple_mode(rest, OperatorCommand::FocusedWindow),
        "get-app-state" => Ok(CliMode::Operator(OperatorCommand::GetAppState(
            parse_get_app_state_args(&rest)?,
        ))),
        "mac-compact-map" => Ok(CliMode::Operator(OperatorCommand::MacCompactMap(Box::new(
            parse_mac_compact_map_args(&rest)?,
        )))),
        "mac-operator-session" => Ok(CliMode::Operator(OperatorCommand::MacOperatorSession(
            Box::new(parse_mac_operator_session_args(&rest)?),
        ))),
        "mac-guidance" => Ok(CliMode::Operator(OperatorCommand::MacGuidance(Box::new(
            parse_mac_guidance_args(&rest)?,
        )))),
        "session-presence" => Ok(CliMode::Operator(OperatorCommand::SessionPresence(
            parse_session_presence_action(&rest)?,
        ))),
        "cua-request" => Ok(CliMode::Operator(OperatorCommand::CuaRequest(Box::new(
            parse_cua_request(&rest)?,
        )))),
        "phone" => Ok(CliMode::Operator(parse_phone_operator_command(&rest)?)),
        other => bail!("unsupported sky-cua-client mode: {other}"),
    }
}

pub(crate) fn run_clear_portal_tokens() -> Result<ExitCode> {
    let service = ServiceClient::connect_or_spawn()?;
    match service.clear_portal_tokens()? {
        ServiceResponse::ResetPortalTokens {
            cleared,
            token_path,
            dropped_cached_session,
        } => {
            println!(
                "{}",
                format_clear_portal_tokens(cleared, dropped_cached_session, &token_path)
            );
            Ok(ExitCode::SUCCESS)
        }
        other => bail!("unexpected response for clear-portal-tokens mode: {other:?}"),
    }
}

pub(crate) fn run_operator_command(command: OperatorCommand) -> Result<ExitCode> {
    let service = ServiceClient::connect_or_spawn()?;
    let response = match &command {
        OperatorCommand::MacCompactMap(args) => service.mac_compact_map(
            args.context.clone(),
            args.target.clone(),
            args.frontmost,
            args.options.clone(),
        )?,
        OperatorCommand::MacOperatorSession(args) => {
            service.mac_operator_session(args.context.clone(), args.action.clone())?
        }
        OperatorCommand::MacGuidance(args) => {
            service.mac_guidance(args.context.clone(), args.action.clone())?
        }
        _ => service.call(&command.service_request())?,
    };
    let heuristics = match (&command, &response) {
        (OperatorCommand::GetAppState(_), ServiceResponse::GetAppState { .. }) => {
            Some(HeuristicsRegistry::load_from_repo()?)
        }
        _ => None,
    };
    let rendered = render_operator_response(&command, response, heuristics.as_ref())?;
    print_json(&rendered.payload)?;
    Ok(rendered.exit_code)
}

pub(crate) fn format_clear_portal_tokens(
    cleared: bool,
    dropped_cached_session: bool,
    token_path: &str,
) -> String {
    format!(
        "cleared={} dropped_cached_session={} token_path={}",
        cleared, dropped_cached_session, token_path
    )
}

fn parse_simple_mode(args: Vec<String>, command: OperatorCommand) -> Result<CliMode> {
    ensure_no_extra_args(command_name(&command), &args)?;
    Ok(CliMode::Operator(command))
}

fn ensure_no_extra_args(mode: &str, args: &[String]) -> Result<()> {
    if let Some(arg) = args.first() {
        bail!("unexpected argument for {mode}: {arg}");
    }
    Ok(())
}

fn command_name(command: &OperatorCommand) -> &'static str {
    match command {
        OperatorCommand::Health => "health",
        OperatorCommand::Doctor => "doctor",
        OperatorCommand::SetupAccessibility => "setup-accessibility",
        OperatorCommand::SetupWindowTargeting => "setup-window-targeting",
        OperatorCommand::ListApps => "list-apps",
        OperatorCommand::ListWindows => "list-windows",
        OperatorCommand::FocusedWindow => "focused-window",
        OperatorCommand::GetAppState(_) => "get-app-state",
        OperatorCommand::MacCompactMap(_) => "mac-compact-map",
        OperatorCommand::MacOperatorSession(_) => "mac-operator-session",
        OperatorCommand::MacGuidance(_) => "mac-guidance",
        OperatorCommand::SessionPresence(_) => "session-presence",
        OperatorCommand::CuaRequest(_) => "cua-request",
        OperatorCommand::SmsQuery(_) => "phone sms query",
    }
}

fn parse_phone_operator_command(args: &[String]) -> Result<OperatorCommand> {
    if args.len() < 2 || args[0] != "sms" || args[1] != "query" {
        bail!("phone requires the command: sms query");
    }
    Ok(OperatorCommand::SmsQuery(parse_sms_query_args(&args[2..])?))
}

fn parse_sms_query_args(args: &[String]) -> Result<PhoneSmsQueryArgs> {
    let mut profile = None;
    let mut start_ms = None;
    let mut end_ms = None;
    let mut limit = 250_u32;
    let mut cursor = None;
    let mut index = 0;
    while index < args.len() {
        let flag = args[index].as_str();
        let value = next_arg_value(args, index, flag)?;
        match flag {
            "--profile" => profile = Some(value.to_owned()),
            "--start-ms" => start_ms = Some(parse_sms_u64(flag, value)?),
            "--end-ms" => end_ms = Some(parse_sms_u64(flag, value)?),
            "--limit" => {
                limit = value
                    .parse::<u32>()
                    .map_err(|_| anyhow!("invalid value for --limit: {value}"))?;
                if !(1..=500).contains(&limit) {
                    bail!("--limit must be between 1 and 500");
                }
            }
            "--cursor" => cursor = Some(value.to_owned()),
            other => bail!("unsupported phone sms query flag: {other}"),
        }
        index += 2;
    }
    let profile = profile
        .filter(|value| !value.trim().is_empty())
        .ok_or_else(|| anyhow!("phone sms query requires --profile NAME"))?;
    let start_ms = start_ms.ok_or_else(|| anyhow!("phone sms query requires --start-ms VALUE"))?;
    let end_ms = end_ms.ok_or_else(|| anyhow!("phone sms query requires --end-ms VALUE"))?;
    if start_ms >= end_ms {
        bail!("--start-ms must be before --end-ms");
    }
    Ok(PhoneSmsQueryArgs {
        profile,
        start_ms,
        end_ms,
        limit,
        cursor,
    })
}

fn parse_sms_u64(flag: &str, value: &str) -> Result<u64> {
    value
        .parse::<u64>()
        .map_err(|_| anyhow!("invalid value for {flag}: {value}"))
}

fn parse_cua_request(args: &[String]) -> Result<ServiceRequest> {
    let [json] = args else {
        bail!("cua-request requires exactly one JSON ServiceRequest argument");
    };
    let request: ServiceRequest =
        serde_json::from_str(json).map_err(|error| anyhow!("invalid cua-request JSON: {error}"))?;
    if !matches!(
        request,
        ServiceRequest::Health
            | ServiceRequest::Click { .. }
            | ServiceRequest::Drag { .. }
            | ServiceRequest::GetScreenshot { .. }
            | ServiceRequest::Move { .. }
            | ServiceRequest::PressKey { .. }
            | ServiceRequest::Scroll { .. }
            | ServiceRequest::TypeText { .. }
            | ServiceRequest::CancelTurn { .. }
    ) {
        bail!("cua-request accepts only the frozen CUA service request surface");
    }
    Ok(request)
}

fn parse_get_app_state_args(args: &[String]) -> Result<GetAppStateArgs> {
    let mut selector = AppSelector::default();
    let mut detail = AppStateDetail::Full;
    let mut capture_screen = CaptureScreenMode::default();
    let mut index = 0;

    while index < args.len() {
        let flag = args[index].as_str();
        let value = next_arg_value(args, index, flag)?;
        match flag {
            "--app-id" => selector.app_id = Some(value.to_string()),
            "--desktop-file-id" => selector.desktop_file_id = Some(value.to_string()),
            "--window-title" => selector.window_title = Some(value.to_string()),
            "--name" => selector.name = Some(value.to_string()),
            "--detail" => detail = parse_app_state_detail(value)?,
            "--capture-screen" => capture_screen = parse_capture_screen_mode(value)?,
            other => bail!("unsupported get-app-state flag: {other}"),
        }
        index += 2;
    }

    let selector = if selector == AppSelector::default() {
        None
    } else {
        Some(selector)
    };

    Ok(GetAppStateArgs {
        selector,
        detail,
        capture_screen,
    })
}

fn parse_mac_compact_map_args(args: &[String]) -> Result<MacCompactMapArgs> {
    let mut session_id = "cli-compact-map".to_string();
    let mut turn_id = "compact-map-1".to_string();
    let mut deadline_ms = None;
    let mut pid: Option<u32> = None;
    let mut window_id: Option<String> = None;
    let mut frontmost = false;
    let mut options = MacCompactMapOptions::default();
    let mut index = 0;

    while index < args.len() {
        let flag = args[index].as_str();
        if flag == "--frontmost" {
            frontmost = true;
            index += 1;
            continue;
        }
        let value = next_arg_value(args, index, flag)?;
        match flag {
            "--session-id" => session_id = value.to_string(),
            "--turn-id" => turn_id = value.to_string(),
            "--deadline-ms" => {
                deadline_ms = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| anyhow!("invalid value for --deadline-ms: {value}"))?,
                );
            }
            "--pid" => {
                pid = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| anyhow!("invalid value for --pid: {value}"))?,
                );
            }
            "--window-id" => window_id = Some(value.to_string()),
            "--base-revision" => {
                options.base_revision = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| anyhow!("invalid value for --base-revision: {value}"))?,
                );
            }
            "--max-elements" => {
                options.max_elements = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| anyhow!("invalid value for --max-elements: {value}"))?,
                );
            }
            "--max-response-bytes" => {
                options.max_response_bytes = Some(
                    value
                        .parse::<usize>()
                        .map_err(|_| anyhow!("invalid value for --max-response-bytes: {value}"))?,
                );
            }
            "--focus-id" => {
                options.focus_id = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| anyhow!("invalid value for --focus-id: {value}"))?,
                );
            }
            "--target-id" => {
                options.target_id = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| anyhow!("invalid value for --target-id: {value}"))?,
                );
            }
            "--pruning" => {
                options.pruning = Some(match value {
                    "safe" => PruningMode::Safe,
                    "preserve-hierarchy" | "preserve_hierarchy" => PruningMode::PreserveHierarchy,
                    _ => bail!("unsupported --pruning value: {value}"),
                });
            }
            other => bail!("unsupported mac-compact-map flag: {other}"),
        }
        index += 2;
    }

    let target = match (pid, window_id) {
        (Some(pid), Some(window_id)) => Some(MacWindowTarget { window_id, pid }),
        (None, None) => None,
        _ => bail!("mac-compact-map requires both --pid and --window-id when targeting a window"),
    };
    if target.is_some() == frontmost {
        bail!("mac-compact-map requires either --frontmost or both --pid and --window-id");
    }
    let context = CuaRequestContext {
        session_id,
        turn_id,
        appshot_id: None,
        deadline_ms,
    };
    context
        .validate()
        .map_err(|message| anyhow!("invalid mac-compact-map context: {message}"))?;
    options
        .validate()
        .map_err(|message| anyhow!("invalid mac-compact-map options: {message}"))?;

    Ok(MacCompactMapArgs {
        context,
        target,
        frontmost,
        options,
    })
}

fn parse_mac_operator_session_args(args: &[String]) -> Result<MacOperatorSessionArgs> {
    let Some(op) = args.first().map(String::as_str) else {
        bail!(
            "mac-operator-session requires one of open, poll, propose, revise, cancel, pause, resume, or close"
        );
    };
    let rest = &args[1..];
    let mut context_session_id = "cli-operator-session".to_string();
    let mut turn_id = format!("operator-{op}");
    let mut deadline_ms: Option<u32> = None;

    let mut pid: Option<u32> = None;
    let mut window_id: Option<String> = None;
    let mut frontmost = false;
    let mut mode: Option<OperatorSessionMode> = None;
    let mut ttl_ms: Option<u32> = None;
    let mut wait_ms: Option<u32> = None;
    let mut include_controls: Option<bool> = None;
    let mut session_id: Option<String> = None;
    let mut caller_token: Option<String> = None;
    let mut after_seq: Option<u64> = None;
    let mut settle_ms: Option<u32> = None;
    let mut command_id: Option<u64> = None;
    let mut command_json: Option<String> = None;

    let mut index = 0;
    while index < rest.len() {
        let flag = rest[index].as_str();
        match flag {
            "--frontmost" => {
                frontmost = true;
                index += 1;
                continue;
            }
            "--include-controls" => {
                include_controls = Some(true);
                index += 1;
                continue;
            }
            "--no-controls" => {
                include_controls = Some(false);
                index += 1;
                continue;
            }
            _ => {}
        }
        let value = next_arg_value(rest, index, flag)?;
        match flag {
            "--context-session-id" => context_session_id = value.to_string(),
            "--turn-id" => turn_id = value.to_string(),
            "--deadline-ms" => {
                deadline_ms = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| anyhow!("invalid value for --deadline-ms: {value}"))?,
                );
            }
            "--pid" => {
                pid = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| anyhow!("invalid value for --pid: {value}"))?,
                );
            }
            "--window-id" => window_id = Some(value.to_string()),
            "--mode" => {
                mode = Some(match value {
                    "full" => OperatorSessionMode::Full,
                    "read-only" | "read_only" => OperatorSessionMode::ReadOnly,
                    _ => bail!("unsupported --mode value: {value}"),
                });
            }
            "--ttl-ms" => {
                ttl_ms = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| anyhow!("invalid value for --ttl-ms: {value}"))?,
                );
            }
            "--wait-ms" => {
                wait_ms = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| anyhow!("invalid value for --wait-ms: {value}"))?,
                );
            }
            "--settle-ms" => {
                settle_ms = Some(
                    value
                        .parse::<u32>()
                        .map_err(|_| anyhow!("invalid value for --settle-ms: {value}"))?,
                );
            }
            "--session-id" => session_id = Some(value.to_string()),
            "--caller-token" => caller_token = Some(value.to_string()),
            "--after-seq" => {
                after_seq = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| anyhow!("invalid value for --after-seq: {value}"))?,
                );
            }
            "--command-id" => {
                command_id = Some(
                    value
                        .parse::<u64>()
                        .map_err(|_| anyhow!("invalid value for --command-id: {value}"))?,
                );
            }
            "--command-json" => command_json = Some(value.to_string()),
            other => bail!("unsupported mac-operator-session flag: {other}"),
        }
        index += 2;
    }

    let reject = |present: bool, flag: &str| -> Result<()> {
        if present {
            bail!("mac-operator-session {op} does not accept {flag}");
        }
        Ok(())
    };
    let reject_open_flags = || -> Result<()> {
        reject(pid.is_some(), "--pid")?;
        reject(window_id.is_some(), "--window-id")?;
        reject(frontmost, "--frontmost")?;
        reject(mode.is_some(), "--mode")?;
        reject(ttl_ms.is_some(), "--ttl-ms")
    };
    let require_owner =
        |session_id: Option<String>, caller_token: Option<String>| -> Result<(String, String)> {
            let session_id = session_id
                .ok_or_else(|| anyhow!("mac-operator-session {op} requires --session-id"))?;
            let caller_token = caller_token
                .ok_or_else(|| anyhow!("mac-operator-session {op} requires --caller-token"))?;
            Ok((session_id, caller_token))
        };

    let action = match op {
        "open" => {
            reject(session_id.is_some(), "--session-id")?;
            reject(caller_token.is_some(), "--caller-token")?;
            reject(after_seq.is_some(), "--after-seq")?;
            reject(settle_ms.is_some(), "--settle-ms")?;
            reject(command_id.is_some(), "--command-id")?;
            reject(command_json.is_some(), "--command-json")?;
            let target = match (pid, window_id) {
                (Some(pid), Some(window_id)) => Some(MacWindowTarget { window_id, pid }),
                (None, None) => None,
                _ => bail!(
                    "mac-operator-session open requires both --pid and --window-id when targeting a window"
                ),
            };
            OperatorSessionAction::Open {
                target,
                frontmost,
                mode: mode.unwrap_or(OperatorSessionMode::Full),
                ttl_ms,
                wait_ms,
                include_controls: include_controls.unwrap_or(true),
            }
        }
        "poll" => {
            reject_open_flags()?;
            reject(settle_ms.is_some(), "--settle-ms")?;
            reject(command_id.is_some(), "--command-id")?;
            reject(command_json.is_some(), "--command-json")?;
            let (session_id, caller_token) = require_owner(session_id, caller_token)?;
            OperatorSessionAction::Poll {
                session_id,
                caller_token,
                after_seq: after_seq.unwrap_or(0),
                wait_ms: wait_ms.unwrap_or(0),
                include_controls: include_controls.unwrap_or(true),
            }
        }
        "propose" => {
            reject_open_flags()?;
            reject(after_seq.is_some(), "--after-seq")?;
            reject(settle_ms.is_some(), "--settle-ms")?;
            reject(command_id.is_some(), "--command-id")?;
            let (session_id, caller_token) = require_owner(session_id, caller_token)?;
            let raw = command_json
                .ok_or_else(|| anyhow!("mac-operator-session propose requires --command-json"))?;
            let command: OperatorSessionCommand = serde_json::from_str(&raw)
                .map_err(|error| anyhow!("invalid --command-json: {error}"))?;
            OperatorSessionAction::Propose {
                session_id,
                caller_token,
                command: Box::new(command),
                wait_ms: wait_ms.unwrap_or(0),
                include_controls: include_controls.unwrap_or(false),
            }
        }
        "revise" => {
            reject_open_flags()?;
            reject(after_seq.is_some(), "--after-seq")?;
            reject(wait_ms.is_some(), "--wait-ms")?;
            reject(
                include_controls.is_some(),
                "--include-controls/--no-controls",
            )?;
            reject(settle_ms.is_some(), "--settle-ms")?;
            reject(command_id.is_some(), "--command-id")?;
            reject(command_json.is_some(), "--command-json")?;
            let (session_id, caller_token) = require_owner(session_id, caller_token)?;
            OperatorSessionAction::Revise {
                session_id,
                caller_token,
            }
        }
        "cancel" => {
            reject_open_flags()?;
            reject(after_seq.is_some(), "--after-seq")?;
            reject(wait_ms.is_some(), "--wait-ms")?;
            reject(
                include_controls.is_some(),
                "--include-controls/--no-controls",
            )?;
            reject(settle_ms.is_some(), "--settle-ms")?;
            reject(command_json.is_some(), "--command-json")?;
            let (session_id, caller_token) = require_owner(session_id, caller_token)?;
            let command_id = command_id
                .ok_or_else(|| anyhow!("mac-operator-session cancel requires --command-id"))?;
            OperatorSessionAction::Cancel {
                session_id,
                caller_token,
                command_id,
            }
        }
        "pause" => {
            reject_open_flags()?;
            reject(after_seq.is_some(), "--after-seq")?;
            reject(wait_ms.is_some(), "--wait-ms")?;
            reject(
                include_controls.is_some(),
                "--include-controls/--no-controls",
            )?;
            reject(settle_ms.is_some(), "--settle-ms")?;
            reject(command_id.is_some(), "--command-id")?;
            reject(command_json.is_some(), "--command-json")?;
            let (session_id, caller_token) = require_owner(session_id, caller_token)?;
            OperatorSessionAction::Pause {
                session_id,
                caller_token,
            }
        }
        "resume" => {
            reject_open_flags()?;
            reject(after_seq.is_some(), "--after-seq")?;
            reject(command_id.is_some(), "--command-id")?;
            reject(command_json.is_some(), "--command-json")?;
            let (session_id, caller_token) = require_owner(session_id, caller_token)?;
            OperatorSessionAction::Resume {
                session_id,
                caller_token,
                settle_ms,
                wait_ms,
                include_controls: include_controls.unwrap_or(true),
            }
        }
        "close" => {
            reject_open_flags()?;
            reject(after_seq.is_some(), "--after-seq")?;
            reject(wait_ms.is_some(), "--wait-ms")?;
            reject(
                include_controls.is_some(),
                "--include-controls/--no-controls",
            )?;
            reject(settle_ms.is_some(), "--settle-ms")?;
            reject(command_id.is_some(), "--command-id")?;
            reject(command_json.is_some(), "--command-json")?;
            let (session_id, caller_token) = require_owner(session_id, caller_token)?;
            OperatorSessionAction::Close {
                session_id,
                caller_token,
            }
        }
        other => bail!("unsupported mac-operator-session action: {other}"),
    };

    let context = CuaRequestContext {
        session_id: context_session_id,
        turn_id,
        appshot_id: None,
        deadline_ms,
    };
    context
        .validate()
        .map_err(|message| anyhow!("invalid mac-operator-session context: {message}"))?;
    action
        .validate()
        .map_err(|message| anyhow!("invalid mac-operator-session arguments: {message}"))?;

    Ok(MacOperatorSessionArgs { context, action })
}

const MAC_GUIDANCE_USAGE: &str = "mac-guidance requires one of open, status, upsert, remove, \
     pending-decision, resolve-decision, clear-session, clear-all, or close";

/// Flags every `mac-guidance` operation accepts (request context only).
const MAC_GUIDANCE_CONTEXT_FLAGS: [&str; 3] =
    ["--context-session-id", "--turn-id", "--deadline-ms"];

const MAC_GUIDANCE_FLAGS: [&str; 16] = [
    "--idle-ttl-ms",
    "--session-id",
    "--caller-token",
    "--mark-json",
    "--generation",
    "--wait-ms",
    "--mark-id",
    "--decision-id",
    "--bounds",
    "--target-json",
    "--screen-id",
    "--anchor-json",
    "--action-hint",
    "--ttl-ms",
    "--outcome",
    "--require-capture-exclusion",
];

/// Guide-only overlay marks. Every flag takes a value; a flag that does not
/// apply to the chosen operation is rejected rather than ignored.
fn parse_mac_guidance_args(args: &[String]) -> Result<MacGuidanceArgs> {
    let Some(raw_op) = args.first().map(String::as_str) else {
        bail!("{MAC_GUIDANCE_USAGE}");
    };
    let op = raw_op.replace('_', "-");
    let allowed: &[&str] = match op.as_str() {
        "open" => &["--idle-ttl-ms"],
        "status" => &["--session-id", "--caller-token"],
        "upsert" => &[
            "--session-id",
            "--caller-token",
            "--mark-json",
            "--generation",
            "--wait-ms",
        ],
        "remove" => &["--session-id", "--caller-token", "--mark-id", "--wait-ms"],
        "pending-decision" => &[
            "--session-id",
            "--caller-token",
            "--mark-id",
            "--decision-id",
            "--bounds",
            "--target-json",
            "--screen-id",
            "--anchor-json",
            "--action-hint",
            "--ttl-ms",
            "--require-capture-exclusion",
            "--wait-ms",
        ],
        "resolve-decision" => &[
            "--session-id",
            "--caller-token",
            "--decision-id",
            "--outcome",
            "--wait-ms",
        ],
        "clear-session" => &[
            "--session-id",
            "--caller-token",
            "--generation",
            "--wait-ms",
        ],
        "clear-all" | "close" => &["--session-id", "--caller-token", "--wait-ms"],
        other => bail!("unsupported mac-guidance action: {other}; {MAC_GUIDANCE_USAGE}"),
    };

    let rest = &args[1..];
    let mut flags: std::collections::BTreeMap<&str, &str> = std::collections::BTreeMap::new();
    let mut index = 0;
    while index < rest.len() {
        let flag = rest[index].as_str();
        if !MAC_GUIDANCE_FLAGS.contains(&flag) && !MAC_GUIDANCE_CONTEXT_FLAGS.contains(&flag) {
            bail!("unsupported mac-guidance flag: {flag}");
        }
        if !allowed.contains(&flag) && !MAC_GUIDANCE_CONTEXT_FLAGS.contains(&flag) {
            bail!("mac-guidance {op} does not accept {flag}");
        }
        let value = next_arg_value(rest, index, flag)?;
        if flags.insert(flag, value).is_some() {
            bail!("mac-guidance flag given more than once: {flag}");
        }
        index += 2;
    }

    let text = |flag: &str| flags.get(flag).map(|value| (*value).to_string());
    let required = |flag: &str| -> Result<String> {
        text(flag).ok_or_else(|| anyhow!("mac-guidance {op} requires {flag}"))
    };
    let owner = || -> Result<(String, String)> {
        Ok((required("--session-id")?, required("--caller-token")?))
    };
    let wait_ms = parse_guidance_number::<u32>(&flags, "--wait-ms")?;

    let action = match op.as_str() {
        "open" => MacGuidanceAction::Open {
            idle_ttl_ms: parse_guidance_number(&flags, "--idle-ttl-ms")?,
        },
        "status" => MacGuidanceAction::Status {
            session_id: text("--session-id"),
            caller_token: text("--caller-token"),
        },
        "upsert" => {
            let (session_id, caller_token) = owner()?;
            let raw = required("--mark-json")?;
            let mark: GuidanceMarkInput = serde_json::from_str(&raw)
                .map_err(|error| anyhow!("invalid --mark-json: {error}"))?;
            MacGuidanceAction::Upsert {
                session_id,
                caller_token,
                mark: Box::new(mark),
                generation: parse_guidance_number(&flags, "--generation")?,
                wait_ms,
            }
        }
        "remove" => {
            let (session_id, caller_token) = owner()?;
            MacGuidanceAction::Remove {
                session_id,
                caller_token,
                mark_id: required("--mark-id")?,
                wait_ms,
            }
        }
        "pending-decision" => {
            let (session_id, caller_token) = owner()?;
            let require_capture_exclusion = match flags.get("--require-capture-exclusion") {
                None => None,
                Some(&"true") => Some(true),
                Some(&"false") => Some(false),
                Some(other) => bail!("invalid value for --require-capture-exclusion: {other}"),
            };
            let target = match flags.get("--target-json") {
                None => GuidanceTargetRef::default(),
                Some(raw) => serde_json::from_str(raw)
                    .map_err(|error| anyhow!("invalid --target-json: {error}"))?,
            };
            let anchor = match flags.get("--anchor-json") {
                None => GuidanceAnchor::DesktopLogical,
                Some(raw) => serde_json::from_str(raw)
                    .map_err(|error| anyhow!("invalid --anchor-json: {error}"))?,
            };
            MacGuidanceAction::PendingDecision {
                session_id,
                caller_token,
                mark_id: required("--mark-id")?,
                decision_id: required("--decision-id")?,
                bounds: parse_guidance_bounds(&required("--bounds")?)?,
                target,
                screen_id: text("--screen-id"),
                anchor,
                action_hint: text("--action-hint"),
                ttl_ms: parse_guidance_number(&flags, "--ttl-ms")?,
                require_capture_exclusion,
                wait_ms,
            }
        }
        "resolve-decision" => {
            let (session_id, caller_token) = owner()?;
            let raw = required("--outcome")?;
            let outcome = match raw.as_str() {
                "approved" => PendingDecisionOutcome::Approved,
                "refused" => PendingDecisionOutcome::Refused,
                "stopped" => PendingDecisionOutcome::Stopped,
                "superseded" => PendingDecisionOutcome::Superseded,
                "target_stale" | "target-stale" => PendingDecisionOutcome::TargetStale,
                other => bail!("unsupported --outcome value: {other}"),
            };
            MacGuidanceAction::ResolveDecision {
                session_id,
                caller_token,
                decision_id: required("--decision-id")?,
                outcome,
                wait_ms,
            }
        }
        "clear-session" => {
            let (session_id, caller_token) = owner()?;
            MacGuidanceAction::ClearSession {
                session_id,
                caller_token,
                generation: parse_guidance_number(&flags, "--generation")?,
                wait_ms,
            }
        }
        "clear-all" => {
            let (session_id, caller_token) = owner()?;
            MacGuidanceAction::ClearAll {
                session_id,
                caller_token,
                wait_ms,
            }
        }
        "close" => {
            let (session_id, caller_token) = owner()?;
            MacGuidanceAction::Close {
                session_id,
                caller_token,
                wait_ms,
            }
        }
        _ => unreachable!("op was matched against the allowed-flag table"),
    };

    let context = CuaRequestContext {
        session_id: text("--context-session-id").unwrap_or_else(|| "cli-guidance".to_string()),
        turn_id: text("--turn-id").unwrap_or_else(|| format!("guidance-{op}")),
        appshot_id: None,
        deadline_ms: parse_guidance_number(&flags, "--deadline-ms")?,
    };
    context
        .validate()
        .map_err(|message| anyhow!("invalid mac-guidance context: {message}"))?;
    action
        .validate()
        .map_err(|message| anyhow!("invalid mac-guidance arguments: {message}"))?;

    Ok(MacGuidanceArgs { context, action })
}

fn parse_guidance_number<T: std::str::FromStr>(
    flags: &std::collections::BTreeMap<&str, &str>,
    flag: &str,
) -> Result<Option<T>> {
    flags
        .get(flag)
        .map(|value| {
            value
                .parse::<T>()
                .map_err(|_| anyhow!("invalid value for {flag}: {value}"))
        })
        .transpose()
}

fn parse_guidance_bounds(value: &str) -> Result<GuidanceRect> {
    let parts: Vec<f64> = value
        .split(',')
        .map(|part| part.trim().parse::<f64>())
        .collect::<std::result::Result<_, _>>()
        .map_err(|_| anyhow!("invalid value for --bounds (expected x,y,w,h): {value}"))?;
    let [x, y, width, height] = parts[..] else {
        bail!("invalid value for --bounds (expected x,y,w,h): {value}");
    };
    Ok(GuidanceRect {
        x,
        y,
        width,
        height,
    })
}

fn next_arg_value<'a>(args: &'a [String], index: usize, flag: &str) -> Result<&'a str> {
    args.get(index + 1)
        .map(String::as_str)
        .ok_or_else(|| anyhow!("missing value for {flag}"))
}

fn parse_app_state_detail(value: &str) -> Result<AppStateDetail> {
    match value {
        "full" => Ok(AppStateDetail::Full),
        "compact" => Ok(AppStateDetail::Compact),
        _ => bail!("unsupported detail value: {value}"),
    }
}

fn parse_capture_screen_mode(value: &str) -> Result<CaptureScreenMode> {
    match value {
        "auto" => Ok(CaptureScreenMode::Auto),
        "if-changed" | "if_changed" => Ok(CaptureScreenMode::IfChanged),
        "always" => Ok(CaptureScreenMode::Always),
        "never" => Ok(CaptureScreenMode::Never),
        _ => bail!("unsupported capture-screen value: {value}"),
    }
}

fn parse_session_presence_action(args: &[String]) -> Result<SessionPresenceAction> {
    let Some(command) = args.first().map(String::as_str) else {
        bail!("session-presence requires one of ensure, release, or status");
    };

    match command {
        "ensure" | "hold" => parse_session_presence_ensure(&args[1..]),
        "release" => parse_session_presence_release(&args[1..]),
        "status" => {
            ensure_no_extra_session_presence_args(command, &args[1..])?;
            Ok(SessionPresenceAction::Status)
        }
        other => bail!("unsupported session-presence action: {other}"),
    }
}

fn parse_session_presence_ensure(args: &[String]) -> Result<SessionPresenceAction> {
    let mut intent = SessionPresenceIntent {
        unlock: true,
        inhibit_lock: true,
        inhibit_suspend: true,
    };
    for arg in args {
        match arg.as_str() {
            "--unlock" => intent.unlock = true,
            "--no-unlock" => intent.unlock = false,
            "--inhibit-lock" => intent.inhibit_lock = true,
            "--no-inhibit-lock" => intent.inhibit_lock = false,
            "--inhibit-suspend" => intent.inhibit_suspend = true,
            "--no-inhibit-suspend" => intent.inhibit_suspend = false,
            other => bail!("unsupported session-presence ensure flag: {other}"),
        }
    }
    Ok(SessionPresenceAction::Ensure(intent))
}

fn parse_session_presence_release(args: &[String]) -> Result<SessionPresenceAction> {
    let mut relock = false;
    for arg in args {
        match arg.as_str() {
            "--relock" => relock = true,
            "--no-relock" => relock = false,
            other => bail!("unsupported session-presence release flag: {other}"),
        }
    }
    Ok(SessionPresenceAction::Release { relock })
}

fn ensure_no_extra_session_presence_args(command: &str, args: &[String]) -> Result<()> {
    if let Some(arg) = args.first() {
        bail!("unexpected argument for session-presence {command}: {arg}");
    }
    Ok(())
}

fn render_operator_response(
    command: &OperatorCommand,
    response: ServiceResponse,
    heuristics: Option<&HeuristicsRegistry>,
) -> Result<RenderedResponse> {
    match (command, response) {
        (
            OperatorCommand::Health,
            ServiceResponse::Health {
                ok,
                service_socket,
                desktop_env,
                ..
            },
        ) => Ok(RenderedResponse {
            payload: json!({
                "ok": ok,
                "service_socket": service_socket,
                "desktop_env": desktop_env,
            }),
            exit_code: ExitCode::SUCCESS,
        }),
        (OperatorCommand::Doctor, ServiceResponse::Doctor { report }) => Ok(RenderedResponse {
            payload: serde_json::to_value(report)?,
            exit_code: ExitCode::SUCCESS,
        }),
        (OperatorCommand::SetupAccessibility, ServiceResponse::SetupAccessibility { report }) => {
            Ok(RenderedResponse {
                payload: serde_json::to_value(&report)?,
                exit_code: exit_code(!setup_accessibility_is_error(&report)),
            })
        }
        (
            OperatorCommand::SetupWindowTargeting,
            ServiceResponse::SetupWindowTargeting { report },
        ) => Ok(RenderedResponse {
            payload: serde_json::to_value(&report)?,
            exit_code: exit_code(!setup_window_targeting_is_error(&report)),
        }),
        (
            OperatorCommand::ListApps,
            ServiceResponse::ListApps {
                environment,
                apps,
                diagnostics,
            },
        ) => Ok(RenderedResponse {
            payload: json!({
                "environment": environment,
                "apps": apps,
                "diagnostics": diagnostics,
            }),
            exit_code: exit_code(list_apps_error_diagnostic(&diagnostics).is_none()),
        }),
        (
            OperatorCommand::ListWindows,
            ServiceResponse::ListWindows {
                environment,
                windows,
                diagnostics,
            },
        ) => Ok(RenderedResponse {
            payload: json!({
                "environment": environment,
                "windows": windows,
                "diagnostics": diagnostics,
            }),
            exit_code: exit_code(diagnostics.is_empty()),
        }),
        (
            OperatorCommand::FocusedWindow,
            ServiceResponse::FocusedWindow {
                environment,
                window,
                diagnostics,
            },
        ) => Ok(RenderedResponse {
            payload: json!({
                "environment": environment,
                "window": window,
                "diagnostics": diagnostics,
            }),
            exit_code: exit_code(diagnostics.is_empty()),
        }),
        (OperatorCommand::GetAppState(args), ServiceResponse::GetAppState { mut snapshot }) => {
            if let Some(heuristics) = heuristics {
                enrich_snapshot(heuristics, &mut snapshot);
            }
            let payload = match args.detail {
                AppStateDetail::Full => serde_json::to_value(&snapshot)?,
                AppStateDetail::Compact => summary_snapshot(&snapshot),
            };
            Ok(RenderedResponse {
                payload,
                exit_code: ExitCode::SUCCESS,
            })
        }
        (OperatorCommand::MacCompactMap(_), response @ ServiceResponse::MacCompactMap { .. }) => {
            Ok(RenderedResponse {
                payload: serde_json::to_value(response)?,
                exit_code: ExitCode::SUCCESS,
            })
        }
        (
            OperatorCommand::MacOperatorSession(_),
            response @ ServiceResponse::MacOperatorSession { .. },
        ) => Ok(RenderedResponse {
            payload: serde_json::to_value(response)?,
            exit_code: ExitCode::SUCCESS,
        }),
        (OperatorCommand::MacGuidance(_), response @ ServiceResponse::MacGuidance { .. }) => {
            Ok(RenderedResponse {
                payload: serde_json::to_value(response)?,
                exit_code: ExitCode::SUCCESS,
            })
        }
        (OperatorCommand::SessionPresence(_), ServiceResponse::SessionPresence { status }) => {
            Ok(RenderedResponse {
                payload: serde_json::to_value(status)?,
                exit_code: ExitCode::SUCCESS,
            })
        }
        (
            OperatorCommand::SmsQuery(args),
            ServiceResponse::Phone {
                response: PhoneResponse::SmsQuery(response),
            },
        ) => Ok(render_sms_query_response(args, response)),
        (OperatorCommand::CuaRequest(_), response) => {
            let success = !matches!(response, ServiceResponse::Error { .. });
            Ok(RenderedResponse {
                payload: serde_json::to_value(response)?,
                exit_code: exit_code(success),
            })
        }
        (OperatorCommand::SmsQuery(_), ServiceResponse::Error { code, message, .. }) => {
            Ok(RenderedResponse {
                payload: json!({
                    "schema": PHONE_SMS_QUERY_SCHEMA,
                    "ok": false,
                    "error": {
                        "code": code,
                        "message": message,
                        "retryable": sms_error_retryable(&code),
                    },
                }),
                exit_code: ExitCode::from(1),
            })
        }
        (_, ServiceResponse::Error { code, message, .. }) => Ok(RenderedResponse {
            payload: json!({
                "code": code,
                "message": message,
            }),
            exit_code: ExitCode::from(1),
        }),
        (other_command, other_response) => bail!(
            "unexpected response for {}: {other_response:?}",
            command_name(other_command)
        ),
    }
}

fn render_sms_query_response(
    args: &PhoneSmsQueryArgs,
    response: PhoneSmsQueryResponse,
) -> RenderedResponse {
    let Some(error) = response.error else {
        let scan_valid = response.scan.as_ref().is_some_and(|scan| {
            !scan.snapshot
                && scan.has_more != scan.exhausted_as_observed
                && scan.has_more == response.next_cursor.is_some()
        });
        let authority_valid = response
            .device_id
            .as_deref()
            .is_some_and(|value| !value.trim().is_empty())
            && response.schema == PHONE_SMS_QUERY_SCHEMA
            && response.profile == args.profile
            && response.transport.as_deref() == Some("companion_direct")
            && response.access.as_deref() == Some("observation_only")
            && response.messages.len() <= args.limit as usize
            && response
                .next_cursor
                .as_deref()
                .is_none_or(|value| !value.trim().is_empty())
            && scan_valid;
        if !authority_valid {
            return RenderedResponse {
                payload: json!({
                    "schema": PHONE_SMS_QUERY_SCHEMA,
                    "ok": false,
                    "error": {
                        "code": "PROTOCOL_ERROR",
                        "message": "sms.query success omitted or changed its direct observation authority",
                        "retryable": false,
                    },
                }),
                exit_code: ExitCode::from(1),
            };
        }
        return RenderedResponse {
            payload: json!({
                "schema": PHONE_SMS_QUERY_SCHEMA,
                "ok": true,
                "profile": response.profile,
                "device_id": response.device_id,
                "transport": response.transport,
                "access": response.access,
                "page": {
                    "messages": response.messages,
                    "next_cursor": response.next_cursor,
                    "scan": response.scan,
                },
            }),
            exit_code: ExitCode::SUCCESS,
        };
    };
    RenderedResponse {
        payload: json!({
            "schema": PHONE_SMS_QUERY_SCHEMA,
            "ok": false,
            "error": {
                "code": error.code,
                "message": error.message,
                "retryable": sms_error_retryable(&error.code),
            },
        }),
        exit_code: ExitCode::from(1),
    }
}

fn sms_error_retryable(code: &str) -> bool {
    matches!(
        code,
        "DEVICE_OFFLINE" | "SMS_PROVIDER_UNAVAILABLE" | "SMS_QUERY_FAILED" | "DEADLINE_EXCEEDED"
    )
}

fn exit_code(success: bool) -> ExitCode {
    if success {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn print_json(value: &Value) -> Result<()> {
    let stdout = std::io::stdout();
    let mut stdout = stdout.lock();
    serde_json::to_writer_pretty(&mut stdout, value)?;
    use std::io::Write;
    writeln!(&mut stdout)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use chrono::Utc;
    use sky_cua_platform::model::{
        AccessibilitySetupReport, CaptureBackendKind, DiagnosticEntry, DoctorCheck,
        DoctorReadiness, DoctorReport, EnvironmentInfo, FocusedApp, InputBackendKind,
        PortalCapabilities, SemanticBackendKind, SessionKind, SessionPresenceStatus,
        SetupCommandReport, ToolAvailability, ToolCapabilities, WindowTargetingSetupReport,
    };

    use super::*;

    #[test]
    fn defaults_to_mcp_mode() {
        assert_eq!(parse_cli_mode(Vec::<String>::new()).unwrap(), CliMode::Mcp);
    }

    #[test]
    fn parses_get_app_state_defaults() {
        let mode = parse_cli_mode(["get-app-state"].into_iter().map(str::to_string)).unwrap();
        assert_eq!(
            mode,
            CliMode::Operator(OperatorCommand::GetAppState(GetAppStateArgs {
                selector: None,
                detail: AppStateDetail::Full,
                capture_screen: CaptureScreenMode::IfChanged,
            }))
        );
    }

    #[test]
    fn parses_frozen_cua_request_json_for_live_testing() {
        let mode = parse_cli_mode(
            [
                "cua-request",
                r#"{"type":"get_screenshot","context":{"session_id":"live","turn_id":"shot"}}"#,
            ]
            .into_iter()
            .map(str::to_string),
        )
        .expect("CUA request should parse");
        let CliMode::Operator(OperatorCommand::CuaRequest(request)) = mode else {
            panic!("mode should be a CUA request");
        };
        assert!(matches!(*request, ServiceRequest::GetScreenshot { .. }));
    }

    #[test]
    fn parses_phone_sms_query_with_required_profile_and_fixed_window() {
        let mode = parse_cli_mode(
            [
                "phone",
                "sms",
                "query",
                "--profile",
                "primary",
                "--start-ms",
                "100",
                "--end-ms",
                "200",
                "--limit",
                "7",
                "--cursor",
                "opaque",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .expect("SMS query parses");
        let CliMode::Operator(OperatorCommand::SmsQuery(args)) = mode else {
            panic!("expected SMS query command");
        };
        assert_eq!(args.profile, "primary");
        assert_eq!(args.start_ms, 100);
        assert_eq!(args.end_ms, 200);
        assert_eq!(args.limit, 7);
        assert_eq!(args.cursor.as_deref(), Some("opaque"));
    }

    #[test]
    fn sms_renderer_fails_closed_when_authority_fields_are_missing() {
        let args = PhoneSmsQueryArgs {
            profile: "primary".to_owned(),
            start_ms: 100,
            end_ms: 200,
            limit: 250,
            cursor: None,
        };
        let rendered = render_sms_query_response(
            &args,
            PhoneSmsQueryResponse {
                schema: PHONE_SMS_QUERY_SCHEMA.to_owned(),
                profile: "primary".to_owned(),
                device_id: None,
                transport: None,
                access: None,
                messages: Vec::new(),
                next_cursor: None,
                scan: None,
                error: None,
            },
        );
        assert_eq!(rendered.exit_code, ExitCode::from(1));
        assert_eq!(rendered.payload["ok"], false);
        assert_eq!(rendered.payload["error"]["code"], "PROTOCOL_ERROR");
    }

    #[test]
    fn sms_renderer_rejects_contradictory_page_evidence() {
        let args = PhoneSmsQueryArgs {
            profile: "primary".to_owned(),
            start_ms: 100,
            end_ms: 200,
            limit: 1,
            cursor: None,
        };
        let rendered = render_sms_query_response(
            &args,
            PhoneSmsQueryResponse {
                schema: PHONE_SMS_QUERY_SCHEMA.to_owned(),
                profile: "primary".to_owned(),
                device_id: Some("device-1".to_owned()),
                transport: Some("companion_direct".to_owned()),
                access: Some("observation_only".to_owned()),
                messages: Vec::new(),
                next_cursor: None,
                scan: Some(sky_cua_platform::model::PhoneSmsScan {
                    has_more: true,
                    exhausted_as_observed: false,
                    snapshot: false,
                    observed_at_ms: 300,
                }),
                error: None,
            },
        );

        assert_eq!(rendered.exit_code, ExitCode::from(1));
        assert_eq!(rendered.payload["error"]["code"], "PROTOCOL_ERROR");
    }

    #[test]
    fn cua_request_live_helper_rejects_non_cua_protocol_variants() {
        let error = parse_cli_mode(
            ["cua-request", r#"{"type":"doctor"}"#]
                .into_iter()
                .map(str::to_string),
        )
        .expect_err("non-CUA request should be rejected");
        assert!(
            error
                .to_string()
                .contains("frozen CUA service request surface")
        );
    }

    #[test]
    fn parses_get_app_state_flags() {
        let mode = parse_cli_mode(
            [
                "get-app-state",
                "--app-id",
                "org.kde.kate",
                "--detail",
                "compact",
                "--capture-screen",
                "always",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap();

        assert_eq!(
            mode,
            CliMode::Operator(OperatorCommand::GetAppState(GetAppStateArgs {
                selector: Some(AppSelector {
                    app_id: Some("org.kde.kate".to_string()),
                    desktop_file_id: None,
                    window_title: None,
                    name: None,
                }),
                detail: AppStateDetail::Compact,
                capture_screen: CaptureScreenMode::Always,
            }))
        );
    }

    #[test]
    fn parses_session_presence_status() {
        let mode = parse_cli_mode(
            ["session-presence", "status"]
                .into_iter()
                .map(str::to_string),
        )
        .unwrap();

        assert_eq!(
            mode,
            CliMode::Operator(OperatorCommand::SessionPresence(
                SessionPresenceAction::Status
            ))
        );
    }

    #[test]
    fn parses_session_presence_ensure_flags() {
        let mode = parse_cli_mode(
            [
                "session-presence",
                "ensure",
                "--no-unlock",
                "--no-inhibit-suspend",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap();

        assert_eq!(
            mode,
            CliMode::Operator(OperatorCommand::SessionPresence(
                SessionPresenceAction::Ensure(SessionPresenceIntent {
                    unlock: false,
                    inhibit_lock: true,
                    inhibit_suspend: false,
                })
            ))
        );
    }

    #[test]
    fn parses_session_presence_release_flags() {
        let mode = parse_cli_mode(
            ["session-presence", "release", "--relock"]
                .into_iter()
                .map(str::to_string),
        )
        .unwrap();

        assert_eq!(
            mode,
            CliMode::Operator(OperatorCommand::SessionPresence(
                SessionPresenceAction::Release { relock: true }
            ))
        );
    }

    #[test]
    fn rejects_unsupported_mode() {
        let error = parse_cli_mode(["wat"].into_iter().map(str::to_string)).unwrap_err();
        assert!(
            error
                .to_string()
                .contains("unsupported sky-cua-client mode")
        );
    }

    #[test]
    fn rejects_missing_flag_value() {
        let error = parse_cli_mode(
            ["get-app-state", "--app-id"]
                .into_iter()
                .map(str::to_string),
        )
        .unwrap_err();
        assert!(error.to_string().contains("missing value for --app-id"));
    }

    #[test]
    fn rejects_extra_args_for_simple_mode() {
        let error =
            parse_cli_mode(["health", "extra"].into_iter().map(str::to_string)).unwrap_err();
        assert!(error.to_string().contains("unexpected argument for health"));
    }

    #[test]
    fn maps_each_operator_command_to_service_request() {
        let cases = vec![
            (OperatorCommand::Health, ServiceRequest::Health),
            (OperatorCommand::Doctor, ServiceRequest::Doctor),
            (
                OperatorCommand::SetupAccessibility,
                ServiceRequest::SetupAccessibility,
            ),
            (
                OperatorCommand::SetupWindowTargeting,
                ServiceRequest::SetupWindowTargeting,
            ),
            (OperatorCommand::ListApps, ServiceRequest::ListApps),
            (OperatorCommand::ListWindows, ServiceRequest::ListWindows),
            (
                OperatorCommand::FocusedWindow,
                ServiceRequest::FocusedWindow,
            ),
            (
                OperatorCommand::GetAppState(GetAppStateArgs {
                    selector: Some(AppSelector {
                        app_id: Some("app".to_string()),
                        desktop_file_id: None,
                        window_title: None,
                        name: None,
                    }),
                    detail: AppStateDetail::Compact,
                    capture_screen: CaptureScreenMode::Never,
                }),
                ServiceRequest::GetAppState {
                    selector: Some(AppSelector {
                        app_id: Some("app".to_string()),
                        desktop_file_id: None,
                        window_title: None,
                        name: None,
                    }),
                    capture_screen: CaptureScreenMode::Never,
                },
            ),
            (
                OperatorCommand::SessionPresence(SessionPresenceAction::Ensure(
                    SessionPresenceIntent {
                        unlock: true,
                        inhibit_lock: true,
                        inhibit_suspend: true,
                    },
                )),
                ServiceRequest::SessionPresence {
                    action: SessionPresenceAction::Ensure(SessionPresenceIntent {
                        unlock: true,
                        inhibit_lock: true,
                        inhibit_suspend: true,
                    }),
                },
            ),
        ];

        for (command, expected) in cases {
            assert_eq!(command.service_request(), expected);
        }
    }

    #[test]
    fn full_get_app_state_returns_full_snapshot_json() {
        let snapshot = sample_snapshot();
        let expected = serde_json::to_value(&snapshot).unwrap();
        let rendered = render_operator_response(
            &OperatorCommand::GetAppState(GetAppStateArgs {
                selector: None,
                detail: AppStateDetail::Full,
                capture_screen: CaptureScreenMode::IfChanged,
            }),
            ServiceResponse::GetAppState {
                snapshot: Box::new(snapshot),
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.payload, expected);
        assert_eq!(rendered.exit_code, ExitCode::SUCCESS);
    }

    #[test]
    fn summary_get_app_state_matches_shared_summary_shape() {
        let snapshot = sample_snapshot();
        let expected = summary_snapshot(&snapshot);
        let rendered = render_operator_response(
            &OperatorCommand::GetAppState(GetAppStateArgs {
                selector: None,
                detail: AppStateDetail::Compact,
                capture_screen: CaptureScreenMode::IfChanged,
            }),
            ServiceResponse::GetAppState {
                snapshot: Box::new(snapshot),
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.payload, expected);
        assert_eq!(rendered.exit_code, ExitCode::SUCCESS);
    }

    #[test]
    fn session_presence_response_returns_status_json() {
        let status = sample_session_presence_status();
        let rendered = render_operator_response(
            &OperatorCommand::SessionPresence(SessionPresenceAction::Status),
            ServiceResponse::SessionPresence {
                status: status.clone(),
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.payload, serde_json::to_value(status).unwrap());
        assert_eq!(rendered.exit_code, ExitCode::SUCCESS);
    }

    #[test]
    fn capture_screen_flag_maps_correctly() {
        let cases = vec![
            ("auto", CaptureScreenMode::Auto),
            ("if-changed", CaptureScreenMode::IfChanged),
            ("always", CaptureScreenMode::Always),
            ("never", CaptureScreenMode::Never),
        ];

        for (value, expected) in cases {
            let mode = parse_capture_screen_mode(value).unwrap();
            assert_eq!(mode, expected);
        }
    }

    #[test]
    fn setup_accessibility_failure_exits_non_zero() {
        let rendered = render_operator_response(
            &OperatorCommand::SetupAccessibility,
            ServiceResponse::SetupAccessibility {
                report: Box::new(AccessibilitySetupReport {
                    before: Box::new(sample_doctor_report(true)),
                    accessibility_command: SetupCommandReport {
                        ok: false,
                        detail: "failed".to_string(),
                    },
                    after: Box::new(sample_doctor_report(false)),
                    changed: false,
                    requires_restart: true,
                }),
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.exit_code, ExitCode::from(1));
    }

    #[test]
    fn setup_window_targeting_failure_exits_non_zero() {
        let rendered = render_operator_response(
            &OperatorCommand::SetupWindowTargeting,
            ServiceResponse::SetupWindowTargeting {
                report: Box::new(WindowTargetingSetupReport {
                    extension_dir: "/tmp/ext".to_string(),
                    wrote_files: true,
                    enable_command: SetupCommandReport {
                        ok: true,
                        detail: "enabled".to_string(),
                    },
                    windows: vec![],
                    windows_error: Some("extension unavailable".to_string()),
                    requires_shell_reload: false,
                    message: "extension unavailable".to_string(),
                    permissions_hint: None,
                }),
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.exit_code, ExitCode::from(1));
    }

    #[test]
    fn degraded_list_apps_exits_non_zero() {
        let rendered = render_operator_response(
            &OperatorCommand::ListApps,
            ServiceResponse::ListApps {
                environment: sample_environment(),
                apps: vec![],
                diagnostics: vec![DiagnosticEntry {
                    code: "WindowBackendUnavailable".to_string(),
                    message: "window backend unavailable".to_string(),
                    details: None,
                }],
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.exit_code, ExitCode::from(1));
    }

    #[test]
    fn session_env_repaired_list_apps_context_exits_successfully() {
        let rendered = render_operator_response(
            &OperatorCommand::ListApps,
            ServiceResponse::ListApps {
                environment: sample_environment(),
                apps: vec![],
                diagnostics: vec![DiagnosticEntry {
                    code: "SessionEnvRepaired".to_string(),
                    message: "detached desktop session environment was repaired".to_string(),
                    details: None,
                }],
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.exit_code, ExitCode::SUCCESS);
    }

    #[test]
    fn degraded_list_windows_exits_non_zero() {
        let rendered = render_operator_response(
            &OperatorCommand::ListWindows,
            ServiceResponse::ListWindows {
                environment: sample_environment(),
                windows: vec![],
                diagnostics: vec![DiagnosticEntry {
                    code: "WindowBackendUnavailable".to_string(),
                    message: "window backend unavailable".to_string(),
                    details: None,
                }],
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.exit_code, ExitCode::from(1));
    }

    #[test]
    fn degraded_focused_window_exits_non_zero() {
        let rendered = render_operator_response(
            &OperatorCommand::FocusedWindow,
            ServiceResponse::FocusedWindow {
                environment: sample_environment(),
                window: None,
                diagnostics: vec![DiagnosticEntry {
                    code: "WindowBackendUnavailable".to_string(),
                    message: "window backend unavailable".to_string(),
                    details: None,
                }],
            },
            None,
        )
        .unwrap();

        assert_eq!(rendered.exit_code, ExitCode::from(1));
    }

    #[test]
    fn error_response_exits_non_zero_and_prints_json_payload() {
        let rendered = render_operator_response(
            &OperatorCommand::Doctor,
            ServiceResponse::Error {
                ok: false,
                code: "Boom".to_string(),
                message: "service failed".to_string(),
                session_id: None,
                turn_id: None,
                retry: None,
            },
            None,
        )
        .unwrap();

        assert_eq!(
            rendered.payload,
            json!({
                "code": "Boom",
                "message": "service failed",
            })
        );
        assert_eq!(rendered.exit_code, ExitCode::from(1));
    }

    #[test]
    fn mcp_and_clear_portal_modes_still_parse() {
        assert_eq!(
            parse_cli_mode(["mcp"].into_iter().map(str::to_string)).unwrap(),
            CliMode::Mcp
        );
        assert_eq!(
            parse_cli_mode(["clear-portal-tokens"].into_iter().map(str::to_string)).unwrap(),
            CliMode::ClearPortalTokens
        );
    }

    #[test]
    fn clear_portal_tokens_output_shape_is_unchanged() {
        assert_eq!(
            format_clear_portal_tokens(true, false, "/tmp/tokens.json"),
            "cleared=true dropped_cached_session=false token_path=/tmp/tokens.json"
        );
    }

    #[test]
    fn mac_compact_map_cli_mode_parses_and_validates_flags() {
        let frontmost = parse_cli_mode(
            [
                "mac-compact-map",
                "--frontmost",
                "--session-id",
                "overseer-1",
                "--turn-id",
                "turn-9",
                "--max-elements",
                "32",
                "--base-revision",
                "4",
                "--pruning",
                "preserve-hierarchy",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap();
        assert_eq!(
            frontmost,
            CliMode::Operator(OperatorCommand::MacCompactMap(Box::new(
                MacCompactMapArgs {
                    context: CuaRequestContext {
                        session_id: "overseer-1".to_string(),
                        turn_id: "turn-9".to_string(),
                        appshot_id: None,
                        deadline_ms: None,
                    },
                    target: None,
                    frontmost: true,
                    options: MacCompactMapOptions {
                        base_revision: Some(4),
                        max_elements: Some(32),
                        max_response_bytes: None,
                        focus_id: None,
                        target_id: None,
                        pruning: Some(PruningMode::PreserveHierarchy),
                    },
                }
            )))
        );

        let exact = parse_cli_mode(
            ["mac-compact-map", "--pid", "77", "--window-id", "34"]
                .into_iter()
                .map(str::to_string),
        )
        .unwrap();
        let CliMode::Operator(OperatorCommand::MacCompactMap(exact_args)) = exact else {
            panic!("expected MacCompactMap command");
        };
        assert_eq!(
            exact_args.target,
            Some(MacWindowTarget {
                pid: 77,
                window_id: "34".to_string(),
            })
        );
        assert!(!exact_args.frontmost);

        for invalid in [
            vec!["mac-compact-map"],
            vec![
                "mac-compact-map",
                "--frontmost",
                "--pid",
                "77",
                "--window-id",
                "34",
            ],
            vec!["mac-compact-map", "--pid", "77"],
            vec!["mac-compact-map", "--frontmost", "--max-elements", "0"],
        ] {
            assert!(
                parse_cli_mode(invalid.into_iter().map(str::to_string)).is_err(),
                "expected invalid mac-compact-map args to fail"
            );
        }
    }

    #[test]
    fn mac_operator_session_cli_mode_parses_and_validates_actions() {
        let open = parse_cli_mode(
            [
                "mac-operator-session",
                "open",
                "--pid",
                "77",
                "--window-id",
                "34",
                "--mode",
                "read_only",
                "--ttl-ms",
                "15000",
                "--wait-ms",
                "1000",
                "--no-controls",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap();
        let CliMode::Operator(OperatorCommand::MacOperatorSession(open_args)) = open else {
            panic!("expected MacOperatorSession");
        };
        assert_eq!(
            open_args.action,
            OperatorSessionAction::Open {
                target: Some(MacWindowTarget {
                    window_id: "34".to_string(),
                    pid: 77,
                }),
                frontmost: false,
                mode: OperatorSessionMode::ReadOnly,
                ttl_ms: Some(15_000),
                wait_ms: Some(1_000),
                include_controls: false,
            }
        );

        let resume = parse_cli_mode(
            [
                "mac-operator-session",
                "resume",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--settle-ms",
                "300",
                "--wait-ms",
                "2000",
            ]
            .into_iter()
            .map(str::to_string),
        )
        .unwrap();
        let CliMode::Operator(OperatorCommand::MacOperatorSession(resume_args)) = resume else {
            panic!("expected MacOperatorSession");
        };
        assert_eq!(
            resume_args.action,
            OperatorSessionAction::Resume {
                session_id: "op-1".to_string(),
                caller_token: "tok-1".to_string(),
                settle_ms: Some(300),
                wait_ms: Some(2_000),
                include_controls: true,
            }
        );

        for invalid in [
            vec!["mac-operator-session"],
            vec!["mac-operator-session", "open"],
            vec![
                "mac-operator-session",
                "open",
                "--frontmost",
                "--pid",
                "77",
                "--window-id",
                "34",
            ],
            vec![
                "mac-operator-session",
                "poll",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--wait-ms",
                "5001",
            ],
            vec![
                "mac-operator-session",
                "close",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--wait-ms",
                "500",
            ],
            vec![
                "mac-operator-session",
                "open",
                "--frontmost",
                "--session-id",
                "op-1",
            ],
            vec![
                "mac-operator-session",
                "poll",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--settle-ms",
                "100",
            ],
            vec![
                "mac-operator-session",
                "pause",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--no-controls",
            ],
            vec![
                "mac-operator-session",
                "resume",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--after-seq",
                "1",
            ],
            vec![
                "mac-operator-session",
                "cancel",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--command-id",
                "1",
                "--wait-ms",
                "100",
            ],
            vec![
                "mac-operator-session",
                "resume",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--settle-ms",
                "2001",
            ],
            vec![
                "mac-operator-session",
                "cancel",
                "--session-id",
                "op-1",
                "--caller-token",
                "tok-1",
                "--command-id",
                "0",
            ],
        ] {
            assert!(
                parse_cli_mode(invalid.iter().map(|s| (*s).to_string())).is_err(),
                "expected invalid mac-operator-session args to fail: {invalid:?}"
            );
        }
    }

    fn parse_guidance(args: &[&str]) -> Result<MacGuidanceArgs> {
        match parse_cli_mode(
            std::iter::once("mac-guidance")
                .chain(args.iter().copied())
                .map(str::to_string),
        )? {
            CliMode::Operator(OperatorCommand::MacGuidance(args)) => Ok(*args),
            other => panic!("expected MacGuidance, got {other:?}"),
        }
    }

    const OWNER: [&str; 4] = ["--session-id", "s-1", "--caller-token", "tok-1"];

    fn owned<'a>(op: &'a str, extra: &[&'a str]) -> Vec<&'a str> {
        let mut args = vec![op];
        args.extend(OWNER);
        args.extend(extra);
        args
    }

    #[test]
    fn mac_guidance_cli_parses_every_operation() {
        let open = parse_guidance(&["open", "--idle-ttl-ms", "60000"]).unwrap();
        assert_eq!(
            open.action,
            MacGuidanceAction::Open {
                idle_ttl_ms: Some(60_000)
            }
        );
        assert_eq!(open.context.session_id, "cli-guidance");
        assert_eq!(open.context.turn_id, "guidance-open");
        assert_eq!(
            OperatorCommand::MacGuidance(Box::new(open.clone())).service_request(),
            ServiceRequest::MacGuidance {
                context: open.context.clone(),
                action: Box::new(open.action.clone()),
            }
        );

        assert_eq!(
            parse_guidance(&["status"]).unwrap().action,
            MacGuidanceAction::Status {
                session_id: None,
                caller_token: None,
            }
        );
        assert_eq!(
            parse_guidance(&owned("status", &[])).unwrap().action,
            MacGuidanceAction::Status {
                session_id: Some("s-1".into()),
                caller_token: Some("tok-1".into()),
            }
        );

        let upsert = parse_guidance(&owned(
            "upsert",
            &[
                "--mark-json",
                r#"{"id":"step-1","geometry":{"kind":"point","position":{"x":10.0,"y":20.0}}}"#,
                "--generation",
                "2",
                "--wait-ms",
                "500",
            ],
        ))
        .unwrap();
        let MacGuidanceAction::Upsert {
            mark,
            generation,
            wait_ms,
            ..
        } = &upsert.action
        else {
            panic!("expected upsert, got {:?}", upsert.action);
        };
        assert_eq!(mark.id, "step-1");
        assert_eq!(mark.anchor, GuidanceAnchor::DesktopLogical);
        assert_eq!((*generation, *wait_ms), (Some(2), Some(500)));

        assert_eq!(
            parse_guidance(&owned("remove", &["--mark-id", "step-1"]))
                .unwrap()
                .action,
            MacGuidanceAction::Remove {
                session_id: "s-1".into(),
                caller_token: "tok-1".into(),
                mark_id: "step-1".into(),
                wait_ms: None,
            }
        );

        let pending = parse_guidance(&owned(
            "pending-decision",
            &[
                "--mark-id",
                "p-1",
                "--decision-id",
                "d-1",
                "--bounds",
                "10,20,100,40",
                "--target-json",
                r#"{"window_id":"42","owner_pid":77}"#,
                "--screen-id",
                "1",
                "--anchor-json",
                r#"{"mode":"target_relative","normalized":true}"#,
                "--action-hint",
                "Approve Send",
                "--ttl-ms",
                "5000",
            ],
        ))
        .unwrap();
        assert_eq!(
            pending.action,
            MacGuidanceAction::PendingDecision {
                session_id: "s-1".into(),
                caller_token: "tok-1".into(),
                mark_id: "p-1".into(),
                decision_id: "d-1".into(),
                bounds: GuidanceRect {
                    x: 10.0,
                    y: 20.0,
                    width: 100.0,
                    height: 40.0,
                },
                target: GuidanceTargetRef {
                    window_id: Some("42".into()),
                    control_id: None,
                    target_revision: None,
                    owner_pid: Some(77),
                },
                screen_id: Some("1".into()),
                anchor: GuidanceAnchor::TargetRelative { normalized: true },
                action_hint: Some("Approve Send".into()),
                ttl_ms: Some(5_000),
                require_capture_exclusion: None,
                wait_ms: None,
            }
        );

        assert_eq!(
            parse_guidance(&owned(
                "resolve-decision",
                &["--decision-id", "d-1", "--outcome", "target_stale"],
            ))
            .unwrap()
            .action,
            MacGuidanceAction::ResolveDecision {
                session_id: "s-1".into(),
                caller_token: "tok-1".into(),
                decision_id: "d-1".into(),
                outcome: PendingDecisionOutcome::TargetStale,
                wait_ms: None,
            }
        );
        assert_eq!(
            parse_guidance(&owned("clear-session", &["--generation", "3"]))
                .unwrap()
                .action,
            MacGuidanceAction::ClearSession {
                session_id: "s-1".into(),
                caller_token: "tok-1".into(),
                generation: Some(3),
                wait_ms: None,
            }
        );
        assert_eq!(
            parse_guidance(&owned("clear-all", &["--wait-ms", "2000"]))
                .unwrap()
                .action,
            MacGuidanceAction::ClearAll {
                session_id: "s-1".into(),
                caller_token: "tok-1".into(),
                wait_ms: Some(2_000),
            }
        );
        let close = parse_guidance(&owned("close", &["--turn-id", "t-9"])).unwrap();
        assert_eq!(close.context.turn_id, "t-9");
        assert_eq!(
            close.action,
            MacGuidanceAction::Close {
                session_id: "s-1".into(),
                caller_token: "tok-1".into(),
                wait_ms: None,
            }
        );
    }

    #[test]
    fn mac_guidance_cli_rejects_inapplicable_flags_and_invalid_values() {
        let point = r#"{"id":"m","geometry":{"kind":"point","position":{"x":1.0,"y":1.0}}}"#;
        for invalid in [
            vec![],
            vec!["click"],
            // Flags that do not apply to the operation.
            vec!["open", "--session-id", "s-1"],
            vec!["open", "--wait-ms", "100"],
            owned("close", &["--mark-id", "m"]),
            owned("clear-all", &["--generation", "2"]),
            owned("remove", &["--mark-id", "m", "--generation", "2"]),
            vec!["status", "--wait-ms", "100"],
            owned(
                "resolve-decision",
                &[
                    "--decision-id",
                    "d",
                    "--outcome",
                    "approved",
                    "--mark-id",
                    "m",
                ],
            ),
            // Unknown or duplicated flags.
            vec!["open", "--pid", "77"],
            vec!["open", "--idle-ttl-ms", "5000", "--idle-ttl-ms", "6000"],
            // Missing ownership or required values.
            vec!["close", "--session-id", "s-1"],
            vec!["status", "--session-id", "s-1"],
            owned("upsert", &[]),
            owned("remove", &[]),
            owned(
                "pending-decision",
                &["--mark-id", "p", "--decision-id", "d"],
            ),
            owned("resolve-decision", &["--decision-id", "d"]),
            // Client-side validation before anything is sent.
            vec!["open", "--idle-ttl-ms", "10"],
            owned("upsert", &["--mark-json", point, "--wait-ms", "2001"]),
            owned("upsert", &["--mark-json", point, "--generation", "0"]),
            owned(
                "upsert",
                &[
                    "--mark-json",
                    r#"{"id":"m","authority":"guide_only","geometry":{"kind":"point","position":{"x":1.0,"y":1.0}}}"#,
                ],
            ),
            owned("upsert", &["--mark-json", "not json"]),
            owned(
                "pending-decision",
                &[
                    "--mark-id",
                    "p",
                    "--decision-id",
                    "d",
                    "--bounds",
                    "0,0,0,10",
                ],
            ),
            owned(
                "pending-decision",
                &["--mark-id", "p", "--decision-id", "d", "--bounds", "0,0,10"],
            ),
            owned(
                "pending-decision",
                &[
                    "--mark-id",
                    "p",
                    "--decision-id",
                    "d",
                    "--bounds",
                    "1,2,3,4",
                    "--ttl-ms",
                    "30001",
                ],
            ),
            owned(
                "resolve-decision",
                &["--decision-id", "d", "--outcome", "maybe"],
            ),
            owned("clear-session", &["--wait-ms", "nope"]),
        ] {
            let args: Vec<String> = std::iter::once("mac-guidance")
                .chain(invalid.iter().copied())
                .map(str::to_string)
                .collect();
            assert!(
                parse_cli_mode(args).is_err(),
                "expected invalid mac-guidance args to fail: {invalid:?}"
            );
        }
    }

    #[test]
    fn get_app_state_service_error_does_not_require_heuristics_loading() {
        let rendered = render_operator_response(
            &OperatorCommand::GetAppState(GetAppStateArgs {
                selector: None,
                detail: AppStateDetail::Full,
                capture_screen: CaptureScreenMode::IfChanged,
            }),
            ServiceResponse::Error {
                ok: false,
                code: "ServiceUnavailable".to_string(),
                message: "backend not ready".to_string(),
                session_id: None,
                turn_id: None,
                retry: None,
            },
            None,
        )
        .unwrap();

        assert_eq!(
            rendered.payload,
            json!({
                "code": "ServiceUnavailable",
                "message": "backend not ready",
            })
        );
        assert_eq!(rendered.exit_code, ExitCode::from(1));
    }

    fn sample_snapshot() -> sky_cua_platform::model::AppStateSnapshot {
        sky_cua_platform::model::AppStateSnapshot {
            snapshot_id: "snap-1".to_string(),
            created_at: Utc::now(),
            environment: sample_environment(),
            capabilities: sample_capabilities(),
            focused_app: Some(FocusedApp {
                app_id: "org.kde.kate".to_string(),
                name: "Kate".to_string(),
                pid: Some(100),
                desktop_file_id: Some("org.kde.kate.desktop".to_string()),
                app_user_model_id: None,
                window_handle: None,
                toolkit_guess: Some("Qt".to_string()),
                window_title: Some("notes.txt".to_string()),
                display: None,
            }),
            capture: None,
            elements: vec![],
            diagnostics: vec![],
            app_guidance: None,
            browser_url: None,
            doctor_report: None,
            agent_cursor: None,
        }
    }

    fn sample_capabilities() -> ToolCapabilities {
        fn available() -> ToolAvailability {
            ToolAvailability {
                available: true,
                reason: None,
            }
        }

        ToolCapabilities {
            list_apps: available(),
            get_app_state: available(),
            focus_element: available(),
            activate_element: available(),
            select_element: available(),
            expand_element: available(),
            collapse_element: available(),
            toggle_element: available(),
            click: available(),
            perform_action: available(),
            perform_secondary_action: available(),
            scroll: available(),
            supported_scroll_directions: vec![
                sky_cua_platform::model::ScrollDirection::Up,
                sky_cua_platform::model::ScrollDirection::Down,
            ],
            drag: available(),
            type_text: available(),
            press_key: available(),
            set_value: available(),
        }
    }

    fn sample_environment() -> EnvironmentInfo {
        EnvironmentInfo {
            session_kind: SessionKind::Wayland,
            compositor: Some("kde-kwin-wayland".to_string()),
            desktop_environment: Some("KDE".to_string()),
            capture_backend: CaptureBackendKind::PortalPipeWire,
            input_backend: InputBackendKind::PortalRemoteDesktop,
            semantic_backend: SemanticBackendKind::Atspi,
            portal_capabilities: PortalCapabilities {
                screencast_version: Some(5),
                remote_desktop_version: Some(2),
                screenshot_version: Some(2),
                available_source_types: None,
                available_cursor_modes: None,
                available_device_types: None,
            },
            xdg_session_type: Some("wayland".to_string()),
            display: None,
            wayland_display: Some("wayland-0".to_string()),
            displays: Vec::new(),
        }
    }

    fn sample_doctor_report(can_build_accessibility_tree: bool) -> DoctorReport {
        DoctorReport {
            environment: sample_environment(),
            checks: vec![DoctorCheck {
                name: "atspi".to_string(),
                ok: can_build_accessibility_tree,
                detail: "check".to_string(),
            }],
            readiness: DoctorReadiness {
                can_register_mcp_tools: true,
                can_build_accessibility_tree,
                can_capture_screen: true,
                can_send_input: true,
                can_list_windows: true,
                can_target_windows: true,
                can_inhibit_presence: false,
                can_unlock_session: false,
                recommended_next_step: "ready".to_string(),
                blockers: vec![],
            },
            platform: None,
            display_topology: None,
            session_env: None,
            portal: None,
            accessibility: None,
            windowing: None,
            input: None,
            browser_integration: None,
            session_presence: None,
        }
    }

    fn sample_session_presence_status() -> SessionPresenceStatus {
        SessionPresenceStatus {
            backend: "fake".to_string(),
            supported: true,
            unlock_supported: true,
            locked: Some(false),
            lock_inhibited: true,
            suspend_inhibited: true,
            detail: "fake hold".to_string(),
        }
    }
}
