use super::*;
use crate::windows;
use sky_cua_platform::model::{
    CaptureBackendKind, CaptureInfo, CaptureScope, CoordinateSpace, ElementTextReadback, PixelSize,
    RectF,
};

#[tokio::test]
#[ignore = "Sky Box synthetic fixtures only"]
async fn live_unscoped_typing_limit() {
    use sky_cua_platform::backend::DesktopBackend;

    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let pid = std::env::var("TIMING_PID").unwrap().parse().unwrap();
    let (x, y): (f64, f64) = serde_json::from_str(&std::env::var("TIMING_FIELD").unwrap()).unwrap();
    let backend = crate::backend::MacosDesktopBackend::new();
    let text = "a".repeat(20_001);
    for (action, args) in [
        (ActionName::TypeText, serde_json::json!({"text": text})),
        (
            ActionName::SetValue,
            serde_json::json!({"value": text, "x": x, "y": y}),
        ),
    ] {
        assert_eq!(windows::front_process_pid(), Some(pid));
        let mut request = action_request(action, args, None, None);
        request.snapshot_id = None;
        let error = backend
            .execute_mcp_action(request, Default::default())
            .await
            .unwrap_err();
        assert_eq!(error.code, "InvalidRequest");
        assert!(error.message.contains("1001 key events"));
    }
    assert_eq!(windows::front_process_pid(), Some(pid));
}

#[tokio::test]
#[ignore = "Sky Box synthetic fixtures only"]
async fn live_protected_recipient() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let pid = std::env::var("TIMING_PID").unwrap().parse().unwrap();
    assert_eq!(windows::front_process_pid(), Some(pid));
    let mut request = action_request(ActionName::TypeText, serde_json::json!({}), None, None);
    request.snapshot_id = None;
    let err = crate::ax::AxRuntime::new()
        .keyboard_recipient(&request, None, Default::default())
        .await
        .unwrap_err();
    assert_eq!(err.code, "ActionUnsupportedForEnvironment");
    assert_eq!(
        err.message,
        "The keyboard recipient is a password field or other protected text. Showing its text does not change that. No input sent."
    );
    assert_eq!(windows::front_process_pid(), Some(pid));
}

#[test]
fn keyboard_guards_do_not_gate_pointer_dispatch() {
    let at = (1., 2.);
    for action in [
        PhysicalInput::Move { at },
        PhysicalInput::Click {
            at,
            button: MouseButton::Left,
            count: 1,
        },
        PhysicalInput::Scroll {
            at: None,
            delta_x: 0,
            delta_y: 1,
        },
        PhysicalInput::Drag {
            from: at,
            to: (3., 4.),
        },
    ] {
        assert!(!action.uses_keyboard());
    }
    assert!(
        PhysicalInput::SetValue {
            at: Some(at),
            value: String::new()
        }
        .uses_keyboard()
    );
    assert!(PhysicalInput::TypeText(String::new()).uses_keyboard());
    assert!(PhysicalInput::PressKeys(vec!["A".into()]).uses_keyboard());
}

#[test]
fn refused_window_click_never_marks_an_event_as_posted() {
    let route = DeliveryRoute::WindowClick {
        address: window_events::WindowAddress {
            pid: 0,
            window_id: 7,
            origin: (0., 0.),
        },
        activation: window_events::Activation::Primed,
    };
    let sent = std::cell::Cell::new(false);
    let input = PhysicalInput::Click {
        at: (10., 10.),
        button: MouseButton::Left,
        count: 1,
    };
    let err = perform(input, route, || true, |_| Ok(None), &sent).unwrap_err();
    assert_eq!(err.code, BackendErrorCode::InvalidRequest.as_str());
    assert!(!sent.get());
}

#[test]
fn maps_stream_pixel_action_coordinates_to_desktop_coordinates() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({ "x": 21.0, "y": 305.0 }),
        Some(capture_with_rect(420.0, 184.0, 1732.0, 1070.0, 1.0)),
        None,
    );

    assert_eq!(desktop_action_point(&request).unwrap(), (441.0, 489.0));
}

#[test]
fn maps_scaled_stream_pixel_action_coordinates_to_desktop_coordinates() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({ "x": 1280.0, "y": 720.0 }),
        Some(capture_with_rect(1920.0, 0.0, 1280.0, 720.0, 2.0)),
        None,
    );

    assert_eq!(desktop_action_point(&request).unwrap(), (2560.0, 360.0));
}

#[test]
fn maps_secondary_negative_origin_stream_pixels_to_desktop_coordinates() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({ "x": 640.0, "y": 360.0 }),
        Some(capture_with_rect(-1280.0, 0.0, 1280.0, 720.0, 1.0)),
        None,
    );

    assert_eq!(desktop_action_point(&request).unwrap(), (-640.0, 360.0));
}

#[test]
fn maps_element_center_from_stream_pixels_to_desktop_coordinates() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({}),
        Some(capture_with_rect(420.0, 184.0, 1732.0, 1070.0, 1.0)),
        Some(element(10.0, 20.0, 30.0, 40.0)),
    );

    assert_eq!(desktop_action_point(&request).unwrap(), (445.0, 224.0));
}

#[test]
fn retina_element_center_maps_to_desktop_points() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({}),
        Some(capture_with_rect(100.0, 50.0, 800.0, 600.0, 2.0)),
        Some(element(200.0, 100.0, 40.0, 20.0)),
    );

    assert_eq!(desktop_action_point(&request).unwrap(), (210.0, 105.0));
}

#[test]
fn projected_element_and_pixel_click_resolve_to_the_same_desktop_point() {
    let capture = capture_with_rect(100.0, 30.0, 480.0, 260.0, 0.75);
    let mut target = element(420.0, 70.0, 80.0, 32.0);
    target.bounds.as_mut().unwrap().space = CoordinateSpace::DesktopLogical;
    crate::coords::project_element_bounds(std::slice::from_mut(&mut target), &capture).unwrap();
    let pixel = action_request(
        ActionName::Click,
        serde_json::json!({"x": 270.0, "y": 42.0}),
        Some(capture.clone()),
        None,
    );
    let indexed = action_request(
        ActionName::Click,
        serde_json::json!({}),
        Some(capture),
        Some(target),
    );
    assert_eq!(desktop_action_point(&pixel).unwrap(), (460.0, 86.0));
    assert_eq!(desktop_action_point(&indexed).unwrap(), (460.0, 86.0));
}

#[test]
fn desktop_logical_element_center_is_not_remapped_through_the_capture() {
    let mut target = element(500.0, 300.0, 40.0, 20.0);
    target.bounds.as_mut().unwrap().space = CoordinateSpace::DesktopLogical;
    let request = action_request(
        ActionName::Click,
        serde_json::json!({}),
        Some(capture_with_rect(100.0, 50.0, 800.0, 600.0, 2.0)),
        Some(target),
    );

    assert_eq!(desktop_action_point(&request).unwrap(), (520.0, 310.0));
}

#[test]
fn oversized_scrolled_view_uses_the_center_of_its_visible_part() {
    // A text view whose AX frame is the whole 3900pt document, inside a
    // 673x439pt window at (185, 83).
    let mut document = element(185.0, 115.0, 656.0, 3900.0);
    document.bounds.as_mut().unwrap().space = CoordinateSpace::DesktopLogical;
    let request = action_request(
        ActionName::Scroll,
        serde_json::json!({}),
        Some(capture_with_rect(185.0, 83.0, 673.0, 439.0, 2.0)),
        Some(document),
    );

    assert_eq!(desktop_action_point(&request).unwrap(), (513.0, 318.5));
}

#[test]
fn element_outside_the_visible_window_is_rejected() {
    let mut below = element(185.0, 900.0, 100.0, 20.0);
    below.bounds.as_mut().unwrap().space = CoordinateSpace::DesktopLogical;
    let request = action_request(
        ActionName::Click,
        serde_json::json!({}),
        Some(capture_with_rect(185.0, 83.0, 673.0, 439.0, 2.0)),
        Some(below),
    );

    let error = desktop_action_point(&request).unwrap_err();
    assert_eq!(error.code, BackendErrorCode::InvalidRequest.as_str());
}

#[test]
fn zero_area_element_inside_the_window_keeps_its_point() {
    let mut caret = element(300.0, 200.0, 0.0, 14.0);
    caret.bounds.as_mut().unwrap().space = CoordinateSpace::DesktopLogical;
    let request = action_request(
        ActionName::Click,
        serde_json::json!({}),
        Some(capture_with_rect(185.0, 83.0, 673.0, 439.0, 2.0)),
        Some(caret),
    );

    assert_eq!(desktop_action_point(&request).unwrap(), (300.0, 207.0));
}

#[test]
fn missing_coordinates_are_invalid_requests() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({ "x": 1.0 }),
        None,
        None,
    );

    let error = plan_action(&request).unwrap_err();
    assert_eq!(error.code, BackendErrorCode::InvalidRequest.as_str());
}

#[test]
fn maps_drag_from_coordinates_from_stream_pixels_to_desktop_coordinates() {
    let request = action_request(
        ActionName::Drag,
        serde_json::json!({ "from_x": 21.0, "from_y": 305.0 }),
        Some(capture_with_rect(420.0, 184.0, 1732.0, 1070.0, 1.0)),
        None,
    );

    assert_eq!(desktop_drag_from_point(&request).unwrap(), (441.0, 489.0));
}

#[test]
fn drag_plans_from_and_to_points() {
    let request = action_request(
        ActionName::Drag,
        serde_json::json!({ "from_x": 10.0, "from_y": 20.0, "to_x": 50.0, "to_y": 60.0 }),
        Some(capture_with_rect(100.0, 100.0, 400.0, 300.0, 2.0)),
        None,
    );

    assert_eq!(
        plan_action(&request).unwrap(),
        ActionPlan::Physical(PhysicalInput::Drag {
            from: (105.0, 110.0),
            to: (125.0, 130.0),
        })
    );
}

#[test]
fn drag_target_prefers_the_resolved_target_element() {
    let mut request = action_request(
        ActionName::Drag,
        serde_json::json!({ "x": 0.0, "y": 0.0, "to_x": 999.0, "to_y": 999.0 }),
        None,
        None,
    );
    request.resolved_target_element = Some(element(10.0, 10.0, 20.0, 20.0));

    assert_eq!(desktop_target_point(&request).unwrap(), (20.0, 20.0));
}

#[test]
fn a_drag_stays_in_its_window_only_when_its_end_is_certain() {
    use sky_cua_platform::backend::DesktopBackend;

    let backend = crate::backend::MacosDesktopBackend::new();
    // The image also covers a dialog that hangs over the window's right edge.
    let mut capture = capture_with_rect(100.0, 100.0, 500.0, 300.0, 2.0);
    capture.source_logical_rect = Some(RectF {
        width: 400.0,
        ..capture.logical_rect.clone().unwrap()
    });
    let drag = |x: f64, y: f64, capture: &CaptureInfo| {
        action_request(
            ActionName::Drag,
            serde_json::json!({ "x": 1.0, "y": 1.0, "to_x": x, "to_y": y }),
            Some(capture.clone()),
            None,
        )
    };
    for (x, y, stays) in [
        (0.0, 0.0, true),
        (799.0, 599.0, true),
        (800.0, 10.0, false),
        (10.0, 600.0, false),
        (-1.0, 10.0, false),
        (10.0, -1.0, false),
    ] {
        let request = drag(x, y, &capture);
        assert_eq!(backend.drag_stays_in_window(&request), stays, "{x}, {y}");
    }

    let mut onto = drag(5000.0, 5000.0, &capture);
    onto.resolved_target_element = Some(element(10.0, 10.0, 20.0, 20.0));
    assert!(backend.drag_stays_in_window(&onto));

    capture.capture_scope = CaptureScope::PrimaryDisplay;
    assert!(!backend.drag_stays_in_window(&drag(10.0, 10.0, &capture)));
    onto.resolved_capture = None;
    assert!(!backend.drag_stays_in_window(&onto));
}

#[test]
fn drag_without_target_is_invalid() {
    let request = action_request(
        ActionName::Drag,
        serde_json::json!({ "x": 0.0, "y": 0.0 }),
        None,
        None,
    );

    let error = plan_action(&request).unwrap_err();
    assert!(error.message.contains("to_x"));
}

#[test]
fn scroll_delta_uses_direction_and_pages() {
    let request = action_request(
        ActionName::Scroll,
        serde_json::json!({ "direction": "up", "pages": 2 }),
        None,
        None,
    );
    assert_eq!(scroll_deltas(&request).unwrap(), (0, 6));

    let request = action_request(
        ActionName::Scroll,
        serde_json::json!({ "direction": "down" }),
        None,
        None,
    );
    assert_eq!(scroll_deltas(&request).unwrap(), (0, -3));

    let request = action_request(ActionName::Scroll, serde_json::json!({}), None, None);
    assert_eq!(scroll_deltas(&request).unwrap(), (0, -3));
}

#[test]
fn horizontal_scroll_directions_use_delta_x() {
    let left = action_request(
        ActionName::Scroll,
        serde_json::json!({ "direction": "left" }),
        None,
        None,
    );
    let right = action_request(
        ActionName::Scroll,
        serde_json::json!({ "direction": "right", "pages": 3 }),
        None,
        None,
    );

    assert_eq!(scroll_deltas(&left).unwrap(), (3, 0));
    assert_eq!(scroll_deltas(&right).unwrap(), (-9, 0));
}

#[test]
fn explicit_scroll_delta_takes_precedence() {
    let request = action_request(
        ActionName::Scroll,
        serde_json::json!({ "direction": "up", "pages": 2, "delta_y": -360.0 }),
        None,
        None,
    );

    assert_eq!(scroll_deltas(&request).unwrap(), (0, -9));
}

#[test]
fn small_explicit_scroll_delta_moves_at_least_one_line() {
    let request = action_request(
        ActionName::Scroll,
        serde_json::json!({ "delta_y": 10.0, "delta_x": -1.0 }),
        None,
        None,
    );

    assert_eq!(scroll_deltas(&request).unwrap(), (1, 1));
}

#[test]
fn unknown_scroll_direction_is_invalid() {
    let request = action_request(
        ActionName::Scroll,
        serde_json::json!({ "direction": "sideways" }),
        None,
        None,
    );

    assert!(scroll_deltas(&request).is_err());
}

#[test]
fn scroll_point_is_optional() {
    let request = action_request(
        ActionName::Scroll,
        serde_json::json!({ "direction": "down" }),
        None,
        None,
    );

    assert_eq!(
        plan_action(&request).unwrap(),
        ActionPlan::Physical(PhysicalInput::Scroll {
            at: None,
            delta_x: 0,
            delta_y: -3,
        })
    );
}

#[test]
fn click_reads_button_and_count() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({ "x": 5.0, "y": 6.0, "mouse_button": "right", "click_count": 2 }),
        None,
        None,
    );

    assert_eq!(
        plan_action(&request).unwrap(),
        ActionPlan::Physical(PhysicalInput::Click {
            at: (5.0, 6.0),
            button: MouseButton::Right,
            count: 2,
        })
    );
}

#[test]
fn click_defaults_to_one_left_click() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({ "x": 5.0, "y": 6.0, "click_count": 0 }),
        None,
        None,
    );

    assert_eq!(
        plan_action(&request).unwrap(),
        ActionPlan::Physical(PhysicalInput::Click {
            at: (5.0, 6.0),
            button: MouseButton::Left,
            count: 1,
        })
    );
}

#[test]
fn middle_button_is_unsupported() {
    let request = action_request(
        ActionName::Click,
        serde_json::json!({ "x": 5.0, "y": 6.0, "mouse_button": "middle" }),
        None,
        None,
    );

    let error = plan_action(&request).unwrap_err();
    assert_eq!(
        error.code,
        BackendErrorCode::ActionUnsupportedForEnvironment.as_str()
    );
}

#[test]
fn secondary_action_is_a_right_click() {
    let request = action_request(
        ActionName::PerformSecondaryAction,
        serde_json::json!({ "x": 1.0, "y": 2.0 }),
        None,
        None,
    );

    assert_eq!(
        plan_action(&request).unwrap(),
        ActionPlan::Physical(PhysicalInput::Click {
            at: (1.0, 2.0),
            button: MouseButton::Right,
            count: 1,
        })
    );
}

#[test]
fn parses_key_strings_and_arrays() {
    let request = action_request(
        ActionName::PressKey,
        serde_json::json!({ "key": "cmd + shift+z" }),
        None,
        None,
    );
    assert_eq!(
        plan_action(&request).unwrap(),
        ActionPlan::Physical(PhysicalInput::PressKeys(vec![
            "cmd".to_string(),
            "shift".to_string(),
            "z".to_string(),
        ]))
    );

    let request = action_request(
        ActionName::PressKey,
        serde_json::json!({ "keys": ["Ctrl", "A"] }),
        None,
        None,
    );
    assert_eq!(
        parse_keys(&request).unwrap(),
        vec!["Ctrl".to_string(), "A".to_string()]
    );
}

#[test]
fn press_key_requires_keys() {
    let missing = action_request(ActionName::PressKey, serde_json::json!({}), None, None);
    let empty = action_request(
        ActionName::PressKey,
        serde_json::json!({ "keys": [] }),
        None,
        None,
    );

    assert!(parse_keys(&missing).is_err());
    assert!(parse_keys(&empty).is_err());
}

#[test]
fn text_actions_require_their_argument() {
    let type_text = action_request(ActionName::TypeText, serde_json::json!({}), None, None);
    let set_value = action_request(
        ActionName::SetValue,
        serde_json::json!({ "value": "hello" }),
        None,
        None,
    );

    assert!(plan_action(&type_text).is_err());
    assert_eq!(
        plan_action(&set_value).unwrap(),
        ActionPlan::Physical(PhysicalInput::SetValue {
            at: None,
            value: "hello".to_string(),
        })
    );
}

#[test]
fn only_pointer_addressed_input_uses_a_snapshot_point() {
    let at = Some((1.0, 2.0));
    let pointed = [
        PhysicalInput::Move { at: (1.0, 2.0) },
        PhysicalInput::Click {
            at: (1.0, 2.0),
            button: MouseButton::Left,
            count: 1,
        },
        PhysicalInput::Drag {
            from: (1.0, 2.0),
            to: (3.0, 4.0),
        },
        PhysicalInput::Scroll {
            at,
            delta_x: 0,
            delta_y: 1,
        },
        PhysicalInput::SetValue {
            at,
            value: String::new(),
        },
    ];
    let keyboard = [
        PhysicalInput::TypeText("a".to_string()),
        PhysicalInput::PressKeys(vec!["Return".to_string()]),
        PhysicalInput::Scroll {
            at: None,
            delta_x: 0,
            delta_y: 1,
        },
        PhysicalInput::SetValue {
            at: None,
            value: String::new(),
        },
    ];
    assert!(pointed.iter().all(|input| input.snapshot_point() == at));
    assert!(
        keyboard
            .iter()
            .all(|input| input.snapshot_point().is_none())
    );
}

#[test]
fn desktop_typing_limit_applies_before_planning_input_with_or_without_a_window() {
    // Each run takes one Unicode segment, followed by one physical Tab.
    let at_limit = "a".repeat(20) + "\t";
    let at_limit = at_limit.repeat(500);
    for (action, argument) in [
        (ActionName::TypeText, "text"),
        (ActionName::SetValue, "value"),
    ] {
        let mut request = action_request(action, serde_json::json!({}), None, None);
        for window in [None, Some("30")] {
            request.resolved_focused_app = window.map(|id| sky_cua_platform::model::FocusedApp {
                app_id: "app".to_string(),
                name: "App".to_string(),
                pid: Some(7),
                desktop_file_id: None,
                app_user_model_id: None,
                window_handle: Some(id.to_string()),
                toolkit_guess: None,
                window_title: None,
                display: None,
            });
            request.arguments = serde_json::json!({ argument: at_limit });
            assert!(plan_action(&request).is_ok());
            request.arguments = serde_json::json!({ argument: format!("{at_limit}\r\n") });
            let Err(error) = plan_action(&request) else {
                panic!("{argument} accepted 1001 events with window {window:?}");
            };
            assert_eq!(error.code, BackendErrorCode::InvalidRequest.as_str());
            assert!(error.message.contains("1001 key events"));
            assert!(error.message.contains("smaller parts"));
        }
    }
}

#[tokio::test]
async fn js_typing_limit_keeps_the_separate_turn_deadline() {
    cua::Turn::run(Default::default(), Default::default(), async {
        let request = |events| {
            action_request(
                ActionName::TypeText,
                serde_json::json!({ "text": "\n".repeat(events) }),
                None,
                None,
            )
        };
        assert!(plan_action(&request(6_250)).is_ok());
        assert_eq!(
            plan_action(&request(6_251)).unwrap_err().code,
            "InvalidRequest"
        );
        Ok(())
    })
    .await
    .unwrap();
}

#[tokio::test]
async fn retained_editor_without_an_observed_window_cannot_follow_focus() {
    let mut field = text_field(10., 10., 40., 20.);
    field.backend_ref = Some("ax:pid=7;gen=1;idx=0".into());
    let request = action_request(
        ActionName::SetValue,
        serde_json::json!({"value":"x"}),
        None,
        Some(field),
    );
    let ax = crate::ax::AxRuntime::new();
    let err = ax
        .validate_action(&request, None, None, None)
        .await
        .unwrap_err();
    assert_eq!(err.code, "SnapshotStale");
}

#[test]
fn set_value_fallback_clicks_its_target_element_first() {
    let request = action_request(
        ActionName::SetValue,
        serde_json::json!({ "value": "hello" }),
        Some(capture_with_rect(100.0, 50.0, 800.0, 600.0, 2.0)),
        Some(text_field(200.0, 100.0, 40.0, 20.0)),
    );

    assert_eq!(
        plan_action(&request).unwrap(),
        ActionPlan::Physical(PhysicalInput::SetValue {
            at: Some((210.0, 105.0)),
            value: "hello".to_string(),
        })
    );
}

#[test]
fn set_value_fallback_is_refused_for_an_element_that_is_not_a_text_control() {
    let plan_for = |target: ElementNode| {
        plan_action(&action_request(
            ActionName::SetValue,
            serde_json::json!({ "value": "hello" }),
            Some(capture_with_rect(100.0, 50.0, 800.0, 600.0, 2.0)),
            Some(target),
        ))
    };
    let button = element(200.0, 100.0, 40.0, 20.0);

    let error = plan_for(button.clone()).unwrap_err();
    assert_eq!(error.code, "ActionUnsupportedForEnvironment");
    assert!(error.message.contains("button"), "{}", error.message);

    // A static label and a pop-up button share the text field's and combo
    // box's roles but carry no text readback.
    for role in ["text", "combo_box"] {
        let not_a_field = ElementNode {
            role: role.to_string(),
            ..button.clone()
        };
        let error = plan_for(not_a_field).unwrap_err();
        assert_eq!(error.code, "ActionUnsupportedForEnvironment", "{role}");
    }

    assert!(plan_for(text_field(200.0, 100.0, 40.0, 20.0)).is_ok());
    let read_only = ElementNode {
        state_flags: vec!["readonly".to_string()],
        ..text_field(200.0, 100.0, 40.0, 20.0)
    };
    let error = plan_for(read_only).unwrap_err();
    assert_eq!(error.code, "ActionUnsupportedForEnvironment");
    let editable = ElementNode {
        role: "custom".to_string(),
        supports_editable_text: true,
        ..button
    };
    assert!(plan_for(editable).is_ok());
}

#[test]
fn a_named_target_that_cannot_be_resolved_is_never_dropped() {
    // A text field, so `set_value` reaches the point resolution under test.
    let mut below = text_field(185.0, 900.0, 100.0, 20.0);
    below.bounds.as_mut().unwrap().space = CoordinateSpace::DesktopLogical;
    for action in [ActionName::Scroll, ActionName::SetValue] {
        let out_of_view = action_request(
            action.clone(),
            serde_json::json!({ "value": "hello" }),
            Some(capture_with_rect(185.0, 83.0, 673.0, 439.0, 2.0)),
            Some(below.clone()),
        );
        let half_a_point = action_request(
            action.clone(),
            serde_json::json!({ "value": "hello", "x": 1.0 }),
            None,
            None,
        );

        let no_bounds = action_request(
            action,
            serde_json::json!({ "value": "hello" }),
            Some(capture_with_rect(185.0, 83.0, 673.0, 439.0, 2.0)),
            Some(ElementNode {
                bounds: None,
                ..below.clone()
            }),
        );
        for request in [out_of_view, half_a_point, no_bounds] {
            let error = plan_action(&request).unwrap_err();
            assert_eq!(error.code, BackendErrorCode::InvalidRequest.as_str());
        }
    }
}

#[test]
fn extreme_explicit_scroll_deltas_saturate() {
    let request = action_request(
        ActionName::Scroll,
        serde_json::json!({ "delta_x": -1.0e300, "delta_y": 1.0e300 }),
        None,
        None,
    );

    assert_eq!(scroll_deltas(&request).unwrap(), (i32::MAX, i32::MAX));
}

#[test]
fn semantic_primitives_have_no_physical_plan() {
    for action in [
        ActionName::FocusElement,
        ActionName::ActivateElement,
        ActionName::SelectElement,
        ActionName::ExpandElement,
        ActionName::CollapseElement,
        ActionName::ToggleElement,
        ActionName::PerformAction,
    ] {
        let request = action_request(action, serde_json::json!({}), None, None);
        assert_eq!(
            plan_action(&request).unwrap(),
            ActionPlan::RequiresAccessibility
        );
    }
}

fn action_request(
    action: ActionName,
    arguments: serde_json::Value,
    resolved_capture: Option<CaptureInfo>,
    resolved_element: Option<ElementNode>,
) -> ActionRequest {
    ActionRequest {
        action,
        appshot_id: None,
        snapshot_id: Some("snapshot".to_string()),
        element_index: None,
        arguments,
        resolved_element,
        resolved_target_element: None,
        resolved_capture,
        resolved_focused_app: None,
        environment: None,
    }
}

fn element(x: f64, y: f64, width: f64, height: f64) -> ElementNode {
    ElementNode {
        element_index: 0,
        parent_index: None,
        role: "button".to_string(),
        name: Some("Settings".to_string()),
        description: None,
        value: None,
        text: None,
        numeric_value: None,
        supports_editable_text: false,
        state_flags: Vec::new(),
        semantic_actions: Vec::new(),
        bounds: Some(RectF {
            x,
            y,
            width,
            height,
            space: CoordinateSpace::StreamPixels,
        }),
        backend_ref: None,
    }
}

/// A text field Accessibility could not classify as settable or read-only:
/// it has text readback but does not report editable text.
fn text_field(x: f64, y: f64, width: f64, height: f64) -> ElementNode {
    ElementNode {
        role: "text".to_string(),
        text: Some(ElementTextReadback {
            character_count: 0,
            caret_offset: None,
            content: Some(String::new()),
            content_suppressed: false,
            truncated: false,
            selections: Vec::new(),
        }),
        ..element(x, y, width, height)
    }
}

fn capture_with_rect(x: f64, y: f64, width: f64, height: f64, scale: f64) -> CaptureInfo {
    CaptureInfo {
        backend: CaptureBackendKind::ScreenCaptureKit,
        image_backend: Some(CaptureBackendKind::ScreenCaptureKit),
        capture_scope: CaptureScope::Window,
        display: None,
        coordinate_space: Some(CoordinateSpace::StreamPixels),
        stream_id: None,
        source_type: None,
        mapping_id: None,
        logical_rect: Some(RectF {
            x,
            y,
            width,
            height,
            space: CoordinateSpace::DesktopLogical,
        }),
        source_logical_rect: None,
        pixel_size: Some(PixelSize {
            width: (width * scale) as u32,
            height: (height * scale) as u32,
        }),
        original_pixel_size: None,
        logical_to_pixel_scale: Some(scale),
        screenshot_path: None,
        original_screenshot_path: None,
        model_image_format: None,
        model_image_quality: None,
        model_image_bytes: None,
        model_image_encode_ms: None,
    }
}

#[test]
fn mac_cua_coordinates_use_the_returned_image_and_element_indices_are_snapshot_local() {
    use crate::backend::{PermissionStatus, capabilities, cua::window_action, environment_from};
    use sky_cua_platform::model::{AppStateSnapshot, MacOperation};

    let environment = environment_from(
        PermissionStatus {
            accessibility: true,
            screen_capture: true,
            post_event: true,
        },
        vec![],
    );
    let state = AppStateSnapshot {
        snapshot_id: "state".into(),
        created_at: chrono::Utc::now(),
        capabilities: capabilities(&environment),
        environment,
        focused_app: Some(
            serde_json::from_value(serde_json::json!({
                "name":"Test","app_id":"org.test","pid":77,"window_handle":"34"
            }))
            .unwrap(),
        ),
        capture: Some(capture_with_rect(100., 30., 480., 260., 0.75)),
        elements: vec![text_field(0., 0., 40., 18.)],
        diagnostics: vec![],
        app_guidance: None,
        browser_url: None,
        doctor_report: None,
        agent_cursor: None,
    };
    // A strict scroll must identify the same single pane whether the AX
    // tree arrived before or after the captured pixels.
    let mut panes = state.clone();
    panes.elements[0].role = "pane".into();
    panes.elements[0].bounds = Some(crate::coords::desktop_rect(120., 50., 40., 20.));
    let at = |s: &AppStateSnapshot, x| crate::backend::cua::scroll_pane(s, (x, 20.), false);
    assert_eq!(at(&panes, 16.).unwrap(), panes.elements[0]);
    assert!(at(&panes, 45.).is_err());
    crate::coords::project_element_bounds(&mut panes.elements, panes.capture.as_ref().unwrap())
        .unwrap();
    assert_eq!(at(&panes, 16.).unwrap(), panes.elements[0]);
    panes.elements.push(panes.elements[0].clone());
    assert_eq!(
        at(&panes, 16.).unwrap_err().code,
        "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE"
    );
    let at = |s: &AppStateSnapshot, x| crate::backend::cua::scroll_pane(s, (x, 20.), true);
    let mut web = panes.clone();
    web.elements[0].role = "document".into();
    web.elements[1].role = "group".into();
    web.elements[1].name = Some("List".into());
    web.elements[1].parent_index = Some(0);
    assert_eq!(at(&web, 16.).unwrap(), web.elements[1]);
    web.elements[1].name = None;
    assert!(at(&web, 16.).is_err());
    web.elements[1].name = Some("List".into());
    web.elements[1].parent_index = Some(1);
    assert!(at(&web, 16.).is_err());
    web.elements[1].parent_index = Some(0);
    web.elements.push(web.elements[1].clone());
    assert!(at(&web, 16.).is_err());

    let action = |op| window_action(op, state.clone());
    let drag = |x| {
        action(MacOperation::Drag {
            from_x: 12.,
            from_y: 21.,
            to_x: x,
            to_y: 99.,
        })
    };
    let request = drag(90.).unwrap();
    assert_eq!(request.snapshot_id.as_deref(), Some("state"));
    assert_eq!(
        sky_cua_macos_core::request::request_window_id(&request),
        Some(34)
    );
    assert_eq!(
        plan_action(&request).unwrap(),
        ActionPlan::Physical(PhysicalInput::Drag {
            from: (116., 58.),
            to: (220., 162.)
        })
    );
    for outside in [-1., 360., f64::NAN] {
        assert_eq!(drag(outside).unwrap_err().code, "InvalidRequest");
    }
    let set = |element_index| {
        action(MacOperation::SetValue {
            element_index,
            value: "after".into(),
        })
    };
    assert_eq!(
        set(0).unwrap().resolved_element,
        Some(state.elements[0].clone())
    );
    assert_eq!(set(1).unwrap_err().code, "InvalidRequest");
}

#[test]
fn background_candidates_exclude_shortcuts_and_repeated_secondary_clicks() {
    let keys =
        |keys: &[&str]| PhysicalInput::PressKeys(keys.iter().map(ToString::to_string).collect());
    let background = |input: PhysicalInput| input.background().unwrap();
    let click = |button, count| PhysicalInput::Click {
        at: (1.0, 2.0),
        button,
        count,
    };

    assert_eq!(
        background(PhysicalInput::TypeText("text".to_string())),
        Background::Keys
    );
    assert_eq!(background(keys(&["Shift", "Tab"])), Background::Keys);
    assert_eq!(
        background(click(MouseButton::Left, 1)),
        Background::LeftClick
    );
    assert_eq!(
        background(click(MouseButton::Left, 2)),
        Background::LeftClick
    );

    assert_eq!(
        background(PhysicalInput::Move { at: (1.0, 2.0) }),
        Background::Move
    );
    for input in [
        click(MouseButton::Right, 1),
        PhysicalInput::Drag {
            from: (1.0, 2.0),
            to: (3.0, 4.0),
        },
    ] {
        assert!(matches!(background(input), Background::Gesture(_)));
    }

    for input in [
        click(MouseButton::Right, 2),
        PhysicalInput::Scroll {
            at: None,
            delta_x: 0,
            delta_y: 3,
        },
        PhysicalInput::SetValue {
            at: None,
            value: "value".to_string(),
        },
        keys(&["Cmd", "A"]),
        keys(&["Ctrl", "Tab"]),
    ] {
        assert_eq!(background(input.clone()), Background::None, "{input:?}");
    }

    let invalid = keys(&["Shift", "Nope"]).background();
    assert_eq!(invalid.unwrap_err().code, "InvalidRequest");
}

async fn fixture_request(
    backend: &crate::backend::MacosDesktopBackend,
    action: ActionName,
) -> ActionRequest {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let window_id: u32 = std::env::var("GESTURE_WINDOW").unwrap().parse().unwrap();
    let inventory = backend.ax.windows().await;
    let window = inventory
        .rows
        .iter()
        .find(|w| {
            w.window_id == window_id
                && !w.focused
                && w.title
                    .as_deref()
                    .is_some_and(|t| t.starts_with("SkyTarget "))
        })
        .unwrap();
    let arguments = serde_json::from_str(&std::env::var("GESTURE_POINT").unwrap()).unwrap();
    let mut request = action_request(action, arguments, None, None);
    backend
        .ax
        .remember(
            request.snapshot_id.as_deref().unwrap(),
            window,
            &inventory,
            &mut sky_cua_platform::diagnostics::DiagnosticBuilder::new(),
        )
        .await;
    request.resolved_focused_app = Some(windows::window_to_focused_app(window, &[]));
    request
}

/// The grouped desktop MCP pointer tool has no move operation. Exercise the
/// same window-targeted backend entry point directly in the disposable guest.
#[tokio::test]
#[ignore = "Sky Box gesture fixture only"]
async fn live_covered_move() {
    use crate::backend::MacosDesktopBackend;
    use sky_cua_platform::backend::DesktopBackend;

    let backend = MacosDesktopBackend::new();
    let request = fixture_request(&backend, ActionName::Move).await;
    let outcome = backend.execute_action(request).await.unwrap();
    assert!(
        outcome
            .diagnostics
            .iter()
            .any(|d| d.code == "ProcessTargetedInputUnavailable"
                && d.details
                    .as_deref()
                    .is_some_and(|reason| reason.contains("hover"))),
        "{outcome:?}"
    );
}

#[tokio::test]
#[ignore = "Sky Box gesture fixture only"]
async fn live_cancel_drag() {
    use crate::backend::MacosDesktopBackend;
    use sky_cua_platform::backend::DesktopBackend;

    let backend = MacosDesktopBackend::new();
    let request = fixture_request(&backend, ActionName::Drag).await;
    let id = sky_cua_macos_core::request::request_window_id(&request).unwrap();
    tokio::select! {
        result = backend.execute_action(request) => panic!("drag ended before cancellation: {result:?}"),
        () = async {
            while !windows::candidates().iter().any(|w| {
                w.window_id == id && w.title.as_deref() == Some("SkyTarget hold cancel")
            }) {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        } => {}
    }
    // Dropping execute_action must cause a prompt release, not completion
    // of the drag. The fixture records the release point independently.
}

#[test]
fn replacement_after_select_all_reports_unconfirmed_selection_and_empty_delete_failures() {
    // Unconfirmed Select All withholds Backspace for an empty value and reports Unknown.
    let deleted = std::cell::Cell::new(false);
    let err = replace_after_select_all(
        "",
        &|check| {
            assert!(matches!(check, input::TextCheck::Replace));
            Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "selection did not cover field",
            ))
        },
        |confirm| {
            confirm()?;
            deleted.set(true);
            Ok(())
        },
        |_, _| panic!("empty replacement must delete, not type"),
    )
    .unwrap_err();
    assert!(!deleted.get());
    assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
    assert!(err.message.contains("Select All"), "{}", err.message);

    // Dropped Backspace fails PlainEnd(0) with Unknown and never repeats Backspace.
    let deletes = std::cell::Cell::new(0);
    let err = replace_after_select_all(
        "",
        &|check| match check {
            input::TextCheck::Replace => Ok(None),
            input::TextCheck::PlainEnd(0) => Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "field still has old selection",
            )),
            _ => panic!("unexpected check for empty replacement"),
        },
        |confirm| {
            confirm()?;
            deletes.set(deletes.get() + 1);
            Ok(())
        },
        |_, _| panic!("empty replacement must delete, not type"),
    )
    .unwrap_err();
    assert_eq!(deletes.get(), 1);
    assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
    assert!(err.message.contains("Do not repeat"), "{}", err.message);

    // Post-select Unknown error passes through; non-Unknown maps to interrupted after select-all.
    let err = replace_after_select_all(
        "ok",
        &|_| Ok(None),
        |_| panic!("non-empty replacement must type"),
        |_, recheck| {
            recheck(input::TextCheck::Replace)?;
            Err(BackendError::new(
                BackendErrorCode::CuaActionOutcomeUnknown,
                "specific unknown reason",
            ))
        },
    )
    .unwrap_err();
    assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
    assert_eq!(err.message, "specific unknown reason");

    let err = replace_after_select_all(
        "ok",
        &|_| Ok(None),
        |_| panic!("non-empty replacement must type"),
        |_, recheck| {
            recheck(input::TextCheck::Replace)?;
            Err(BackendError::new(
                BackendErrorCode::SnapshotStale,
                "focus left window",
            ))
        },
    )
    .unwrap_err();
    assert_eq!(err.code, BackendErrorCode::CuaActionOutcomeUnknown.as_str());
    assert!(
        err.message.contains("interrupted after select-all"),
        "{}",
        err.message
    );
}
