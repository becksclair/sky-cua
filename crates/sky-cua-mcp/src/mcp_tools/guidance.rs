//! macOS guide-only overlay annotations MCP tool (`desktop_guidance`, #180).
//!
//! Routes through `ServiceRequest::MacGuidance` negotiating `mac.guidance.v1`
//! alone (independent of every input/mutation grant). Guide-only marks never
//! click, type, focus, or authorize any action; `pending_decision` marks are
//! feedback only and never evidence that an action ran.

use sky_cua_platform::model::{
    CuaRequestContext, GuidanceAnchor, GuidanceMarkInput, GuidanceRect, GuidanceTargetRef,
    MacGuidanceAction, MacGuidanceResult, PendingDecisionOutcome, ServiceRequest, ServiceResponse,
};

use super::*;

fn default_desktop_logical() -> GuidanceAnchor {
    GuidanceAnchor::DesktopLogical
}

#[derive(serde::Deserialize)]
#[serde(tag = "operation", rename_all = "snake_case", deny_unknown_fields)]
#[allow(clippy::large_enum_variant)]
enum Input {
    Open {
        idle_ttl_ms: Option<u32>,
    },
    Upsert {
        session_id: String,
        caller_token: String,
        mark: Box<GuidanceMarkInput>,
        generation: Option<u64>,
        wait_ms: Option<u32>,
    },
    Remove {
        session_id: String,
        caller_token: String,
        mark_id: String,
        wait_ms: Option<u32>,
    },
    PendingDecision {
        session_id: String,
        caller_token: String,
        mark_id: String,
        decision_id: String,
        bounds: GuidanceRect,
        #[serde(default)]
        target: GuidanceTargetRef,
        screen_id: Option<String>,
        #[serde(default = "default_desktop_logical")]
        anchor: GuidanceAnchor,
        action_hint: Option<String>,
        ttl_ms: Option<u64>,
        require_capture_exclusion: Option<bool>,
        wait_ms: Option<u32>,
    },
    ResolveDecision {
        session_id: String,
        caller_token: String,
        decision_id: String,
        outcome: PendingDecisionOutcome,
        wait_ms: Option<u32>,
    },
    ClearSession {
        session_id: String,
        caller_token: String,
        generation: Option<u64>,
        wait_ms: Option<u32>,
    },
    ClearAll {
        session_id: String,
        caller_token: String,
        wait_ms: Option<u32>,
    },
    Status {
        session_id: Option<String>,
        caller_token: Option<String>,
    },
    Close {
        session_id: String,
        caller_token: String,
        wait_ms: Option<u32>,
    },
}

pub(super) fn handle(service: &impl McpService, arguments: Value) -> Result<Value> {
    let input: Input = match serde_json::from_value(arguments) {
        Ok(value) => value,
        Err(error) => {
            return invalid_request_tool_error(format!(
                "Invalid desktop_guidance arguments: {error}"
            ));
        }
    };
    let Some(session_id) = service.mac_session() else {
        return tool_error(
            "ActionUnsupportedForEnvironment",
            "desktop_guidance requires macOS",
        );
    };

    let action = into_action(input);
    if let Err(message) = action.validate() {
        return invalid_request_tool_error(message);
    }

    let context = CuaRequestContext {
        session_id,
        turn_id: uuid::Uuid::new_v4().to_string(),
        appshot_id: None,
        deadline_ms: None,
    };

    match service.call(&ServiceRequest::MacGuidance {
        context: context.clone(),
        action: Box::new(action),
    })? {
        ServiceResponse::MacGuidance {
            session_id,
            turn_id,
            result,
        } if session_id == context.session_id && turn_id == context.turn_id => {
            let summary = format_summary(&result);
            let is_error = !result.accepted;
            Ok(json!({
                "content": [{ "type": "text", "text": summary }],
                "structuredContent": serde_json::to_value(&result)?,
                "isError": is_error,
            }))
        }
        ServiceResponse::Error { code, message, .. } => tool_error(code, message),
        other => tool_error(
            "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
            format!("Unexpected desktop_guidance reply: {other:?}"),
        ),
    }
}

fn into_action(input: Input) -> MacGuidanceAction {
    match input {
        Input::Open { idle_ttl_ms } => MacGuidanceAction::Open { idle_ttl_ms },
        Input::Upsert {
            session_id,
            caller_token,
            mark,
            generation,
            wait_ms,
        } => MacGuidanceAction::Upsert {
            session_id,
            caller_token,
            mark,
            generation,
            wait_ms,
        },
        Input::Remove {
            session_id,
            caller_token,
            mark_id,
            wait_ms,
        } => MacGuidanceAction::Remove {
            session_id,
            caller_token,
            mark_id,
            wait_ms,
        },
        Input::PendingDecision {
            session_id,
            caller_token,
            mark_id,
            decision_id,
            bounds,
            target,
            screen_id,
            anchor,
            action_hint,
            ttl_ms,
            require_capture_exclusion,
            wait_ms,
        } => MacGuidanceAction::PendingDecision {
            session_id,
            caller_token,
            mark_id,
            decision_id,
            bounds,
            target,
            screen_id,
            anchor,
            action_hint,
            ttl_ms,
            require_capture_exclusion,
            wait_ms,
        },
        Input::ResolveDecision {
            session_id,
            caller_token,
            decision_id,
            outcome,
            wait_ms,
        } => MacGuidanceAction::ResolveDecision {
            session_id,
            caller_token,
            decision_id,
            outcome,
            wait_ms,
        },
        Input::ClearSession {
            session_id,
            caller_token,
            generation,
            wait_ms,
        } => MacGuidanceAction::ClearSession {
            session_id,
            caller_token,
            generation,
            wait_ms,
        },
        Input::ClearAll {
            session_id,
            caller_token,
            wait_ms,
        } => MacGuidanceAction::ClearAll {
            session_id,
            caller_token,
            wait_ms,
        },
        Input::Status {
            session_id,
            caller_token,
        } => MacGuidanceAction::Status {
            session_id,
            caller_token,
        },
        Input::Close {
            session_id,
            caller_token,
            wait_ms,
        } => MacGuidanceAction::Close {
            session_id,
            caller_token,
            wait_ms,
        },
    }
}

fn format_summary(result: &MacGuidanceResult) -> String {
    let visible = result.marks.iter().filter(|m| m.visible).count();
    let hidden = result.marks.len().saturating_sub(visible);
    let mut out = String::new();
    let _ = write!(
        out,
        "guidance {:?} accepted={} capture_protection={:?} visible={} hidden={}",
        result.op, result.accepted, result.capture_protection, visible, hidden
    );
    if let Some(session_id) = &result.session_id {
        let _ = write!(out, " session_id={session_id}");
    }
    if let Some(generation) = result.generation {
        let _ = write!(out, " generation={generation}");
    }
    if let Some(caller_token) = &result.caller_token {
        let _ = write!(out, " caller_token={caller_token}");
    }
    if hidden > 0 {
        let reasons: Vec<String> = result
            .marks
            .iter()
            .filter(|m| !m.visible)
            .filter_map(|m| m.hidden_reason.map(|r| format!("{r:?}")))
            .collect();
        if !reasons.is_empty() {
            let _ = write!(out, " hidden_reasons=[{}]", reasons.join(","));
        }
    }
    if let Some(presented) = result.timing.presented {
        let _ = write!(out, " presented={presented}");
    }
    if let Some(first_paint_us) = result.timing.first_paint_us {
        let _ = write!(out, " first_paint_us={first_paint_us}");
    }
    if let Some(clear_us) = result.timing.clear_us {
        let _ = write!(out, " clear_us={clear_us}");
    }
    if !result.diagnostics.is_empty() {
        let codes: Vec<&str> = result.diagnostics.iter().map(|d| d.code.as_str()).collect();
        let _ = write!(out, " diagnostics=[{}]", codes.join(","));
    }
    out
}

#[cfg(test)]
mod tests {
    use std::cell::RefCell;

    use sky_cua_platform::model::{
        GuidanceAuthority, GuidanceMarkGeometry, GuidanceMarkKindTag, MacGuidanceCaptureProtection,
        MacGuidanceHostState, MacGuidanceMark, MacGuidanceOp, MacGuidanceTiming, Point2,
    };

    use super::*;

    struct FakeGuidanceService {
        mac_session: Option<String>,
        requests: RefCell<Vec<ServiceRequest>>,
        response: RefCell<Option<ServiceResponse>>,
    }

    impl McpService for FakeGuidanceService {
        fn call(&self, request: &ServiceRequest) -> Result<ServiceResponse> {
            self.requests.borrow_mut().push(request.clone());
            let mut reply = self.response.borrow_mut().take().expect("queued response");
            if let (
                ServiceRequest::MacGuidance { context, .. },
                ServiceResponse::MacGuidance {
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

    fn sample_result(op: MacGuidanceOp, accepted: bool) -> MacGuidanceResult {
        MacGuidanceResult {
            op,
            accepted,
            session_id: Some("sess-1".to_string()),
            caller_token: (op == MacGuidanceOp::Open).then(|| "tok-1".to_string()),
            generation: Some(1),
            capabilities: None,
            capture_protection: MacGuidanceCaptureProtection::WindowServerExclusion,
            host: MacGuidanceHostState {
                available: true,
                visible_overlay: true,
                click_through: true,
                ..MacGuidanceHostState::default()
            },
            marks: vec![MacGuidanceMark {
                id: "m1".to_string(),
                generation: 1,
                kind: GuidanceMarkKindTag::Point,
                authority: GuidanceAuthority::GuideOnly,
                visible: true,
                hidden_reason: None,
                decision_id: None,
                first_paint_us: Some(4200),
                expires_at_ms: 999_999,
            }],
            timing: MacGuidanceTiming {
                service_us: 5000,
                host_round_trip_us: Some(250),
                presented: Some(true),
                present_us: Some(4500),
                first_paint_us: Some(4200),
                clear_us: None,
            },
            diagnostics: Vec::new(),
        }
    }

    #[test]
    fn desktop_guidance_routes_upsert_and_formats_summary() {
        let service = FakeGuidanceService {
            mac_session: Some("mcp-test".to_string()),
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(Some(ServiceResponse::MacGuidance {
                session_id: String::new(),
                turn_id: String::new(),
                result: Box::new(sample_result(MacGuidanceOp::Upsert, true)),
            })),
        };
        let args = json!({
            "operation": "upsert",
            "session_id": "sess-1",
            "caller_token": "tok-1",
            "mark": {
                "id": "m1",
                "geometry": { "kind": "point", "position": { "x": 100.0, "y": 200.0 } }
            },
            "wait_ms": 500
        });
        let reply = handle(&service, args).expect("handle upsert");
        assert_eq!(reply["isError"], false);
        assert_eq!(reply["structuredContent"]["op"], "upsert");
        let text = reply["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("first_paint_us=4200"), "{text}");
        assert!(text.contains("visible=1"), "{text}");

        let requests = service.requests.borrow();
        assert_eq!(requests.len(), 1);
        match &requests[0] {
            ServiceRequest::MacGuidance { action, .. } => match action.as_ref() {
                MacGuidanceAction::Upsert {
                    session_id,
                    caller_token,
                    mark,
                    wait_ms,
                    ..
                } => {
                    assert_eq!(session_id, "sess-1");
                    assert_eq!(caller_token, "tok-1");
                    assert_eq!(mark.id, "m1");
                    assert_eq!(
                        mark.geometry,
                        GuidanceMarkGeometry::Point {
                            position: Point2 { x: 100.0, y: 200.0 },
                            radius_px: None,
                        }
                    );
                    assert_eq!(*wait_ms, Some(500));
                }
                other => panic!("unexpected action: {other:?}"),
            },
            other => panic!("unexpected request: {other:?}"),
        }
    }

    #[test]
    fn desktop_guidance_refuses_non_mac_and_validates_locally() {
        let non_mac = FakeGuidanceService {
            mac_session: None,
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(None),
        };
        let reply = handle(&non_mac, json!({"operation": "open"})).expect("error");
        assert_eq!(reply["isError"], true);
        assert_eq!(
            reply["structuredContent"]["code"],
            "ActionUnsupportedForEnvironment"
        );
        assert!(non_mac.requests.borrow().is_empty());

        let mac = FakeGuidanceService {
            mac_session: Some("mcp-test".to_string()),
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(None),
        };
        let invalid = handle(
            &mac,
            json!({
                "operation": "remove",
                "session_id": "sess-1",
                "caller_token": "tok-1",
                "mark_id": "m1",
                "wait_ms": 9999
            }),
        )
        .expect("validation error");
        assert_eq!(invalid["isError"], true);
        assert_eq!(invalid["structuredContent"]["code"], "InvalidRequest");
        assert!(mac.requests.borrow().is_empty());
    }

    #[test]
    fn desktop_guidance_marks_rejected_host_reply_as_error_with_structured_payload() {
        let service = FakeGuidanceService {
            mac_session: Some("mcp-test".to_string()),
            requests: RefCell::new(Vec::new()),
            response: RefCell::new(Some(ServiceResponse::MacGuidance {
                session_id: String::new(),
                turn_id: String::new(),
                result: Box::new(sample_result(MacGuidanceOp::Upsert, false)),
            })),
        };
        let reply = handle(
            &service,
            json!({
                "operation": "upsert",
                "session_id": "sess-1",
                "caller_token": "tok-1",
                "mark": {
                    "id": "m1",
                    "geometry": { "kind": "point", "position": { "x": 10.0, "y": 20.0 } }
                }
            }),
        )
        .expect("handle rejected upsert");
        assert_eq!(reply["isError"], true);
        assert_eq!(reply["structuredContent"]["accepted"], false);
    }
}
