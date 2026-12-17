//! macOS interruptible operator session MCP tool (`desktop_operator_session`).
//!
//! Routes through `ServiceRequest::MacOperatorSession` with `mac.operator_session.v1`
//! capability negotiation and returns both structured JSON and a compact text
//! summary including verified prefixes on partial failures.

use std::time::{SystemTime, UNIX_EPOCH};

use sky_cua_platform::model::{
    CuaRequestContext, MacWindowTarget, OperatorCommand, OperatorControlMap,
    OperatorProposeOutcome, OperatorProposeStatus, OperatorSessionAction, OperatorSessionMode,
    OperatorSessionResult, ServiceRequest, ServiceResponse,
};

use super::*;

const MCP_PROPOSE_DEFAULT_WAIT_MS: u32 = 4_500;
const MCP_SEQUENCE_DEFAULT_DEADLINE_MS: u64 = 4_500;

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
enum Input {
    Open {
        pid: Option<u32>,
        window_id: Option<String>,
        #[serde(default)]
        frontmost: bool,
        #[serde(default)]
        mode: OperatorSessionMode,
        ttl_ms: Option<u32>,
        wait_ms: Option<u32>,
        include_controls: Option<bool>,
    },
    Poll {
        session_id: String,
        caller_token: String,
        #[serde(default)]
        after_seq: u64,
        #[serde(default)]
        wait_ms: u32,
        include_controls: Option<bool>,
    },
    Propose {
        session_id: String,
        caller_token: String,
        command: Value,
        wait_ms: Option<u32>,
        include_controls: Option<bool>,
    },
    Revise {
        session_id: String,
        caller_token: String,
    },
    Cancel {
        session_id: String,
        caller_token: String,
        command_id: u64,
    },
    Pause {
        session_id: String,
        caller_token: String,
    },
    Resume {
        session_id: String,
        caller_token: String,
        settle_ms: Option<u32>,
        wait_ms: Option<u32>,
        include_controls: Option<bool>,
    },
    Close {
        session_id: String,
        caller_token: String,
    },
}

pub(super) fn handle(service: &impl McpService, arguments: Value) -> Result<Value> {
    let input: Input = match serde_json::from_value(arguments) {
        Ok(value) => value,
        Err(error) => {
            return invalid_request_tool_error(format!(
                "Invalid desktop_operator_session arguments: {error}"
            ));
        }
    };
    let Some(session_id) = service.mac_session() else {
        return tool_error(
            "ActionUnsupportedForEnvironment",
            "desktop_operator_session requires macOS",
        );
    };

    let action = match parse_action(input) {
        Ok(action) => action,
        Err(message) => return invalid_request_tool_error(message),
    };
    if let Err(message) = action.validate() {
        return invalid_request_tool_error(message);
    }

    let context = CuaRequestContext {
        session_id,
        turn_id: uuid::Uuid::new_v4().to_string(),
        appshot_id: None,
        deadline_ms: None,
    };

    match service.call(&ServiceRequest::MacOperatorSession {
        context: context.clone(),
        action: Box::new(action),
    })? {
        ServiceResponse::MacOperatorSession {
            session_id,
            turn_id,
            result,
        } if session_id == context.session_id && turn_id == context.turn_id => {
            let is_error = result.propose.as_ref().is_some_and(|p| {
                matches!(
                    p.status,
                    OperatorProposeStatus::Refused
                        | OperatorProposeStatus::Cancelled
                        | OperatorProposeStatus::Unknown
                )
            });
            let summary = format_summary(&result);
            Ok(json!({
                "content": [{ "type": "text", "text": summary }],
                "structuredContent": serde_json::to_value(&result)?,
                "isError": is_error,
            }))
        }
        ServiceResponse::Error { code, message, .. } => tool_error(code, message),
        other => tool_error(
            "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
            format!("Unexpected desktop_operator_session reply: {other:?}"),
        ),
    }
}

fn parse_action(input: Input) -> std::result::Result<OperatorSessionAction, String> {
    match input {
        Input::Open {
            pid,
            window_id,
            frontmost,
            mode,
            ttl_ms,
            wait_ms,
            include_controls,
        } => {
            let target = match (pid, window_id) {
                (Some(pid), Some(window_id)) => Some(MacWindowTarget { window_id, pid }),
                (None, None) => None,
                _ => {
                    return Err(
                        "open requires both pid and window_id when targeting an exact window"
                            .to_string(),
                    );
                }
            };
            Ok(OperatorSessionAction::Open {
                target,
                frontmost,
                mode,
                ttl_ms,
                wait_ms,
                include_controls: include_controls.unwrap_or(true),
            })
        }
        Input::Poll {
            session_id,
            caller_token,
            after_seq,
            wait_ms,
            include_controls,
        } => Ok(OperatorSessionAction::Poll {
            session_id,
            caller_token,
            after_seq,
            wait_ms,
            include_controls: include_controls.unwrap_or(true),
        }),
        Input::Propose {
            session_id,
            caller_token,
            mut command,
            wait_ms,
            include_controls,
        } => {
            fill_default_sequence_deadline(&mut command);
            let parsed: OperatorCommand = serde_json::from_value(command)
                .map_err(|error| format!("Invalid operator command: {error}"))?;
            Ok(OperatorSessionAction::Propose {
                session_id,
                caller_token,
                command: Box::new(parsed),
                wait_ms: wait_ms.unwrap_or(MCP_PROPOSE_DEFAULT_WAIT_MS),
                include_controls: include_controls.unwrap_or(true),
            })
        }
        Input::Revise {
            session_id,
            caller_token,
        } => Ok(OperatorSessionAction::Revise {
            session_id,
            caller_token,
        }),
        Input::Cancel {
            session_id,
            caller_token,
            command_id,
        } => Ok(OperatorSessionAction::Cancel {
            session_id,
            caller_token,
            command_id,
        }),
        Input::Pause {
            session_id,
            caller_token,
        } => Ok(OperatorSessionAction::Pause {
            session_id,
            caller_token,
        }),
        Input::Resume {
            session_id,
            caller_token,
            settle_ms,
            wait_ms,
            include_controls,
        } => Ok(OperatorSessionAction::Resume {
            session_id,
            caller_token,
            settle_ms,
            wait_ms,
            include_controls: include_controls.unwrap_or(true),
        }),
        Input::Close {
            session_id,
            caller_token,
        } => Ok(OperatorSessionAction::Close {
            session_id,
            caller_token,
        }),
    }
}

fn fill_default_sequence_deadline(command: &mut Value) {
    let Some(plan) = command.get_mut("plan").and_then(Value::as_object_mut) else {
        return;
    };
    if plan.get("kind").and_then(Value::as_str) != Some("sequence") {
        return;
    }
    if plan.get("deadline_unix_ms").is_none() {
        let now_ms = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis() as u64;
        plan.insert(
            "deadline_unix_ms".to_string(),
            Value::from(now_ms + MCP_SEQUENCE_DEFAULT_DEADLINE_MS),
        );
    }
    if plan.get("background_only").is_none() {
        plan.insert("background_only".to_string(), Value::Bool(false));
    }
}

fn format_summary(result: &OperatorSessionResult) -> String {
    let mut out = String::new();
    let _ = write!(
        out,
        "operator session {} ({:?}, phase={:?}, basis={}/{}/{}, window={}:{}, last_seq={})",
        result.session_id,
        result.mode,
        result.phase,
        result.basis.observation,
        result.basis.intent,
        result.basis.control,
        result.window.pid,
        result.window.window_id,
        result.last_seq,
    );
    if let Some(caller_token) = &result.caller_token {
        let _ = write!(out, ", caller_token={caller_token}");
    }
    if let Some(snapshot_id) = &result.snapshot_id {
        let _ = write!(out, ", snapshot_id={snapshot_id}");
    }
    if let Some(propose) = &result.propose {
        append_propose_summary(&mut out, propose);
    }
    if let Some(controls) = &result.controls {
        append_controls_summary(&mut out, controls);
    }
    out
}

fn append_propose_summary(out: &mut String, propose: &OperatorProposeOutcome) {
    let _ = write!(
        out,
        "\npropose command {}: {:?} (verified={}, skipped={:?})",
        propose.command_id,
        propose.status,
        propose.verified.len(),
        propose.skipped,
    );
    if let Some(refusal) = propose.refusal {
        let _ = write!(out, ", refusal={refusal:?}");
    }
    if let Some(reason) = propose.cancel_reason {
        let _ = write!(out, ", cancel_reason={reason:?}");
    }
    if let Some(pw) = propose.possible_write {
        let _ = write!(out, ", possible_write={pw}");
    }
}

fn append_controls_summary(out: &mut String, controls: &OperatorControlMap) {
    let title = controls.window_title.as_deref().unwrap_or("<untitled>");
    let _ = write!(
        out,
        "\nwindow_title={title:?}, controls={}",
        controls.controls.len()
    );
    for control in controls.controls.iter().take(24) {
        let name = control.name.as_deref().unwrap_or("");
        let _ = write!(
            out,
            "\n  [{}] {} {:?}",
            control.element_index, control.role, name
        );
    }
    if controls.controls.len() > 24 {
        let _ = write!(out, "\n  ... ({} more)", controls.controls.len() - 24);
    }
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use sky_cua_platform::model::{
        MacEffectOutcome, MacEffectReceipt, MacSequenceEvidence, OperatorBasis,
        OperatorCancelReason, OperatorControl, OperatorSessionPhase,
    };

    use super::*;

    struct FakeOperatorService {
        mac_session: Option<String>,
        requests: RefCell<Vec<ServiceRequest>>,
        response: RefCell<Option<ServiceResponse>>,
    }

    impl McpService for FakeOperatorService {
        fn call(&self, request: &ServiceRequest) -> Result<ServiceResponse> {
            self.requests.borrow_mut().push(request.clone());
            let mut reply = self.response.borrow_mut().take().expect("queued response");
            if let (
                ServiceRequest::MacOperatorSession { context, .. },
                ServiceResponse::MacOperatorSession {
                    session_id,
                    turn_id,
                    ..
                },
            ) = (request, &mut reply)
            {
                *session_id = context.session_id.clone();
                *turn_id = context.turn_id.clone();
            }
            Ok(reply)
        }

        fn mac_session(&self) -> Option<String> {
            self.mac_session.clone()
        }
    }

    fn base_result(propose: Option<OperatorProposeOutcome>) -> OperatorSessionResult {
        OperatorSessionResult {
            session_id: "op-1".into(),
            caller_token: Some("tok-1".into()),
            mode: OperatorSessionMode::Full,
            phase: OperatorSessionPhase::Ready,
            basis: OperatorBasis {
                observation: 1,
                intent: 0,
                control: 1,
            },
            window: MacWindowTarget {
                window_id: "34".into(),
                pid: 77,
            },
            snapshot_id: Some("snap-1".into()),
            appshot_id: Some("shot-1".into()),
            early_read_holds: Some(true),
            controls: Some(OperatorControlMap {
                window_title: Some("Start".into()),
                controls: vec![OperatorControl {
                    element_index: 0,
                    role: "button".into(),
                    name: Some("North".into()),
                    state_flags: vec!["enabled".into()],
                    semantic_actions: vec!["click".into()],
                }],
            }),
            events: vec![],
            last_seq: 3,
            missed_events: 0,
            propose,
        }
    }

    fn mac_registry() -> crate::mcp_tools::definitions::McpToolRegistry {
        let mut config = crate::mcp_tools::definitions::mcp_process_config_with_env(
            &sky_cua_platform::Env::empty(),
        )
        .unwrap();
        config.desktop_launch =
            crate::mcp_tools::definitions::DesktopLaunchSurface::MacosBundle { enabled: false };
        crate::mcp_tools::definitions::build_tool_registry(
            &config,
            &crate::mcp_tools::ModelSessionInfo::default(),
        )
    }

    #[test]
    fn mcp_operator_session_propose_fills_sequence_deadline_and_surfaces_verified_prefix() {
        let service = FakeOperatorService {
            mac_session: Some("mcp-1".into()),
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(Some(ServiceResponse::MacOperatorSession {
                session_id: String::new(),
                turn_id: String::new(),
                result: Box::new(base_result(Some(OperatorProposeOutcome {
                    command_id: 1,
                    status: OperatorProposeStatus::Cancelled,
                    refusal: None,
                    cancel_reason: Some(OperatorCancelReason::Refused),
                    verified: vec![MacSequenceEvidence {
                        id: 1,
                        elapsed_us: 1200,
                        effect: MacEffectReceipt {
                            outcome: MacEffectOutcome::Verified,
                            possible_write: true,
                            revision: 2,
                            reads: 1,
                            fallback_reads: 0,
                        },
                    }],
                    skipped: vec![2],
                    possible_write: None,
                }))),
            })),
        };

        let registry = mac_registry();
        let args = json!({
            "operation": "propose",
            "session_id": "op-1",
            "caller_token": "tok-1",
            "command": {
                "id": 1,
                "basis": {"observation": 1, "intent": 0, "control": 1},
                "plan": {
                    "kind": "sequence",
                    "window": {"pid": 77, "window_id": "34"},
                    "snapshot_id": "snap-1",
                    "reversible_presses": ["North", "South"],
                    "steps": [
                        {"id": 1, "element_index": 0, "effect": {"kind": "window_title", "expected": "North"}},
                        {"id": 2, "element_index": 1, "effect": {"kind": "window_title", "expected": "South"}}
                    ]
                }
            }
        });
        assert!(
            registry
                .validate_arguments("desktop_operator_session", &args)
                .is_ok(),
            "propose payload must pass desktop_operator_session JSON schema"
        );
        let out = handle(&service, args).unwrap();

        assert_eq!(out["isError"], true);
        assert_eq!(out["structuredContent"]["propose"]["status"], "cancelled");
        assert_eq!(
            out["structuredContent"]["propose"]["verified"]
                .as_array()
                .unwrap()
                .len(),
            1
        );
        assert_eq!(out["structuredContent"]["propose"]["skipped"], json!([2]));
        assert!(
            out["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("verified=1")
        );

        let sent = service.requests.borrow();
        let ServiceRequest::MacOperatorSession { action, .. } = &sent[0] else {
            panic!("expected MacOperatorSession");
        };
        assert!(matches!(
            action.as_ref(),
            OperatorSessionAction::Propose {
                wait_ms: MCP_PROPOSE_DEFAULT_WAIT_MS,
                include_controls: true,
                ..
            }
        ));
    }

    #[test]
    fn mcp_operator_session_refuses_non_mac_and_forwards_capability_missing() {
        let non_mac = FakeOperatorService {
            mac_session: None,
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(None),
        };
        let registry = mac_registry();
        let open_args = json!({"operation": "open", "frontmost": true});
        assert!(
            registry
                .validate_arguments("desktop_operator_session", &open_args)
                .is_ok(),
            "open payload must pass desktop_operator_session JSON schema"
        );
        let err = handle(&non_mac, open_args.clone()).unwrap();
        assert_eq!(err["isError"], true);
        assert_eq!(
            err["structuredContent"]["code"],
            "ActionUnsupportedForEnvironment"
        );

        let older_daemon = FakeOperatorService {
            mac_session: Some("mcp-1".into()),
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(Some(ServiceResponse::Error {
                ok: false,
                code: "SKY_CUA_CAPABILITY_MISSING".into(),
                message: "Service must support mac.operator_session.v1".into(),
                session_id: None,
                turn_id: None,
                retry: Some("never".into()),
            })),
        };
        let err = handle(&older_daemon, open_args).unwrap();
        assert_eq!(err["isError"], true);
        assert_eq!(
            err["structuredContent"]["code"],
            "SKY_CUA_CAPABILITY_MISSING"
        );
    }

    #[test]
    fn mcp_operator_session_text_summary_includes_caller_token_only_on_open() {
        let registry = mac_registry();
        let mut open_result = base_result(None);
        open_result.caller_token = Some("secret-tok-1".into());
        let open_service = FakeOperatorService {
            mac_session: Some("mcp-1".into()),
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(Some(ServiceResponse::MacOperatorSession {
                session_id: String::new(),
                turn_id: String::new(),
                result: Box::new(open_result),
            })),
        };
        let open_args = json!({"operation": "open", "frontmost": true});
        assert!(
            registry
                .validate_arguments("desktop_operator_session", &open_args)
                .is_ok()
        );
        let open_out = handle(&open_service, open_args).unwrap();
        assert_eq!(open_out["isError"], false);
        assert!(
            open_out["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("caller_token=secret-tok-1")
        );

        let mut poll_result = base_result(None);
        poll_result.caller_token = None;
        let poll_service = FakeOperatorService {
            mac_session: Some("mcp-1".into()),
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(Some(ServiceResponse::MacOperatorSession {
                session_id: String::new(),
                turn_id: String::new(),
                result: Box::new(poll_result),
            })),
        };
        let poll_args = json!({
            "operation": "poll",
            "session_id": "op-1",
            "caller_token": "secret-tok-1"
        });
        assert!(
            registry
                .validate_arguments("desktop_operator_session", &poll_args)
                .is_ok()
        );
        let poll_out = handle(&poll_service, poll_args).unwrap();
        assert_eq!(poll_out["isError"], false);
        assert!(
            !poll_out["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("caller_token=")
        );
    }
}
