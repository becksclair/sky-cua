use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use sky_cua_platform::backend::DesktopBackend;
use sky_cua_platform::diagnostics::BackendError;
use sky_cua_platform::model::{
    ActionName, ActionOutcome, ActionRequest, AppInfo, AppSelector, AppStateSnapshot,
    CaptureScreenMode, CoordinateSpace, CuaRequestContext, ElementNode, EnvironmentInfo,
    FocusedApp, LinuxSequence, MacEffect, MacEffectOutcome, MacSequenceStep, MacSequenceStop,
    RectF, ServiceRequest, ServiceResponse, WindowInfo, WindowTarget,
};

use super::{available_capabilities, daemon_with_backend, environment};

#[derive(Debug, Clone)]
enum PostWriteBehavior {
    /// Update window title after `delay_polls` reads of `get_app_state_for_window`.
    TransitionTitle {
        delay_polls: usize,
        next_title: String,
    },
    /// Update element value after `delay_polls` reads.
    TransitionValue {
        delay_polls: usize,
        element_index: usize,
        next_value: String,
    },
    /// Set element `selected` state flag after `delay_polls` reads.
    TransitionSelected {
        delay_polls: usize,
        element_index: usize,
        selected: bool,
    },
    /// Lose focus immediately after write.
    LoseFocus,
    /// Change window PID immediately after write.
    ChangePid(u32),
    /// Mark element protected immediately after write.
    MarkProtected(usize),
    /// Sequence of titles applied on each action call.
    ScriptedTitles(Vec<String>),
    /// Never transition (stays at baseline).
    NoChange,
}

#[derive(Debug)]
struct ScriptedLinuxState {
    windows: Vec<WindowInfo>,
    elements: Vec<ElementNode>,
    browser_url: Option<String>,
    behavior: PostWriteBehavior,
    action_calls: usize,
    polls_since_action: usize,
    window_state_calls: usize,
}

#[derive(Clone)]
struct ScriptedLinuxBackend {
    state: Arc<Mutex<ScriptedLinuxState>>,
}

impl ScriptedLinuxBackend {
    fn new(behavior: PostWriteBehavior) -> Self {
        let windows = vec![
            WindowInfo {
                window_id: "win-1".to_string(),
                title: Some("Start".to_string()),
                app_id: Some("org.example.App".to_string()),
                wm_class: Some("ExampleApp".to_string()),
                pid: Some(42),
                bounds: Some(RectF {
                    x: 0.0,
                    y: 0.0,
                    width: 800.0,
                    height: 600.0,
                    space: CoordinateSpace::DesktopLogical,
                }),
                display: None,
                display_intersections: Vec::new(),
                workspace: Some(0),
                focused: true,
                hidden: false,
                client_type: Some("wayland".to_string()),
                backend: "kwin".to_string(),
                terminal: None,
            },
            WindowInfo {
                window_id: "win-2".to_string(),
                title: Some("Other".to_string()),
                app_id: Some("org.other.App".to_string()),
                wm_class: Some("OtherApp".to_string()),
                pid: Some(99),
                bounds: None,
                display: None,
                display_intersections: Vec::new(),
                workspace: Some(0),
                focused: false,
                hidden: false,
                client_type: Some("wayland".to_string()),
                backend: "kwin".to_string(),
                terminal: None,
            },
        ];
        let elements = vec![
            make_button(0, "North", ":1.42:/org/a11y/atspi/accessible/10"),
            make_button(1, "South", ":1.42:/org/a11y/atspi/accessible/11"),
            make_button(2, "East", ":1.42:/org/a11y/atspi/accessible/12"),
            ElementNode {
                element_index: 3,
                parent_index: None,
                role: "label".to_string(),
                name: Some("Status".to_string()),
                description: None,
                value: Some("Idle".to_string()),
                text: None,
                numeric_value: None,
                supports_editable_text: false,
                state_flags: vec!["enabled".to_string(), "showing".to_string()],
                semantic_actions: Vec::new(),
                bounds: Some(RectF {
                    x: 10.0,
                    y: 60.0,
                    width: 120.0,
                    height: 24.0,
                    space: CoordinateSpace::DesktopLogical,
                }),
                backend_ref: Some(":1.42:/org/a11y/atspi/accessible/13".to_string()),
            },
            ElementNode {
                element_index: 4,
                parent_index: None,
                role: "list item".to_string(),
                name: Some("Option A".to_string()),
                description: None,
                value: None,
                text: None,
                numeric_value: None,
                supports_editable_text: false,
                state_flags: vec![
                    "enabled".to_string(),
                    "selectable".to_string(),
                    "showing".to_string(),
                ],
                semantic_actions: vec!["click".to_string(), "select".to_string()],
                bounds: Some(RectF {
                    x: 10.0,
                    y: 90.0,
                    width: 120.0,
                    height: 24.0,
                    space: CoordinateSpace::DesktopLogical,
                }),
                backend_ref: Some(":1.42:/org/a11y/atspi/accessible/14".to_string()),
            },
        ];
        Self {
            state: Arc::new(Mutex::new(ScriptedLinuxState {
                windows,
                elements,
                browser_url: None,
                behavior,
                action_calls: 0,
                polls_since_action: 0,
                window_state_calls: 0,
            })),
        }
    }

    fn snapshot_for(&self, window: &WindowInfo) -> AppStateSnapshot {
        let state = self.state.lock().unwrap();
        AppStateSnapshot {
            snapshot_id: sky_cua_platform::snapshot::new_snapshot_id(),
            created_at: chrono::Utc::now(),
            environment: environment(),
            capabilities: available_capabilities(),
            focused_app: Some(FocusedApp {
                app_id: window.app_id.clone().unwrap_or_else(|| "unknown".into()),
                name: window.app_id.clone().unwrap_or_else(|| "unknown".into()),
                pid: window.pid,
                desktop_file_id: None,
                app_user_model_id: None,
                window_handle: Some(window.window_id.clone()),
                toolkit_guess: Some("GTK".into()),
                window_title: window.title.clone(),
                display: None,
            }),
            capture: None,
            elements: state.elements.clone(),
            diagnostics: Vec::new(),
            app_guidance: None,
            browser_url: state.browser_url.clone(),
            doctor_report: None,
            agent_cursor: None,
        }
    }
}

fn make_button(index: usize, name: &str, backend_ref: &str) -> ElementNode {
    ElementNode {
        element_index: index,
        parent_index: None,
        role: "push button".to_string(),
        name: Some(name.to_string()),
        description: None,
        value: None,
        text: None,
        numeric_value: None,
        supports_editable_text: false,
        state_flags: vec!["enabled".to_string(), "showing".to_string()],
        semantic_actions: vec!["activate".to_string(), "click".to_string()],
        bounds: Some(RectF {
            x: 10.0 + (index as f64) * 90.0,
            y: 10.0,
            width: 80.0,
            height: 30.0,
            space: CoordinateSpace::DesktopLogical,
        }),
        backend_ref: Some(backend_ref.to_string()),
    }
}

#[async_trait::async_trait]
impl DesktopBackend for ScriptedLinuxBackend {
    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError> {
        Ok(environment())
    }

    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError> {
        Ok(Vec::new())
    }

    async fn list_windows(&self) -> Result<Vec<WindowInfo>, BackendError> {
        let mut state = self.state.lock().unwrap();
        if state.action_calls > 0 {
            let polls = state.polls_since_action;
            match state.behavior.clone() {
                PostWriteBehavior::TransitionTitle {
                    delay_polls,
                    next_title,
                } if polls >= delay_polls => {
                    state.windows[0].title = Some(next_title);
                }
                PostWriteBehavior::LoseFocus => {
                    state.windows[0].focused = false;
                }
                PostWriteBehavior::ChangePid(pid) => {
                    state.windows[0].pid = Some(pid);
                }
                _ => {}
            }
        }
        Ok(state.windows.clone())
    }

    async fn get_app_state(
        &self,
        _selector: Option<AppSelector>,
        _capture_screen: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        let win = self.state.lock().unwrap().windows[0].clone();
        Ok(self.snapshot_for(&win))
    }

    async fn get_app_state_for_window(
        &self,
        window: &WindowInfo,
        _capture_screen: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        let current_window = {
            let mut state = self.state.lock().unwrap();
            state.window_state_calls += 1;
            if state.action_calls > 0 {
                state.polls_since_action += 1;
                let polls = state.polls_since_action;
                match state.behavior.clone() {
                    PostWriteBehavior::TransitionTitle {
                        delay_polls,
                        next_title,
                    } if polls >= delay_polls => {
                        state.windows[0].title = Some(next_title);
                    }
                    PostWriteBehavior::TransitionValue {
                        delay_polls,
                        element_index,
                        next_value,
                    } if polls >= delay_polls => {
                        state.elements[element_index].value = Some(next_value);
                    }
                    PostWriteBehavior::TransitionSelected {
                        delay_polls,
                        element_index,
                        selected,
                    } if polls >= delay_polls => {
                        let flags = &mut state.elements[element_index].state_flags;
                        if selected {
                            if !flags.iter().any(|f| f == "selected") {
                                flags.push("selected".to_string());
                            }
                        } else {
                            flags.retain(|f| f != "selected");
                        }
                    }
                    PostWriteBehavior::MarkProtected(idx) => {
                        state.elements[idx]
                            .state_flags
                            .push("protected".to_string());
                    }
                    _ => {}
                }
            }
            state
                .windows
                .iter()
                .find(|w| w.window_id == window.window_id)
                .cloned()
                .unwrap_or_else(|| window.clone())
        };
        Ok(self.snapshot_for(&current_window))
    }

    async fn execute_action(&self, _request: ActionRequest) -> Result<ActionOutcome, BackendError> {
        let mut state = self.state.lock().unwrap();
        let call_idx = state.action_calls;
        state.action_calls += 1;
        state.polls_since_action = 0;
        if let PostWriteBehavior::ScriptedTitles(titles) = state.behavior.clone()
            && let Some(next_title) = titles.get(call_idx)
        {
            state.windows[0].title = Some(next_title.clone());
        }
        Ok(ActionOutcome {
            success: true,
            message: "ok".to_string(),
            code: "Ok".to_string(),
            diagnostics: Vec::new(),
            agent_cursor: None,
        })
    }
}

fn target_win1() -> WindowTarget {
    WindowTarget {
        window_id: Some("win-1".to_string()),
        pid: Some(42),
        app_id: Some("org.example.App".to_string()),
        ..Default::default()
    }
}

fn click_req(snapshot_id: &str, element_index: usize) -> Box<ActionRequest> {
    Box::new(ActionRequest {
        action: ActionName::Click,
        appshot_id: None,
        snapshot_id: Some(snapshot_id.to_string()),
        element_index: Some(element_index),
        arguments: json!({}),
        resolved_element: None,
        resolved_target_element: None,
        resolved_capture: None,
        resolved_focused_app: None,
        environment: None,
    })
}

fn deadline_in_ms(ms: u64) -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap()
        .as_millis() as u64
        + ms
}

#[tokio::test]
async fn get_app_state_for_window_resolves_strictly_and_fails_closed() {
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::NoChange);
    backend.state.lock().unwrap().browser_url = Some("https://example.test/tab".to_string());
    let daemon = daemon_with_backend(Box::new(backend.clone()));

    // Exact match succeeds and returns browser_url.
    let resp = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await;
    let ServiceResponse::GetAppStateForWindow { snapshot } = resp else {
        panic!("expected GetAppStateForWindow response, got {resp:?}");
    };
    assert_eq!(
        snapshot
            .focused_app
            .as_ref()
            .and_then(|a| a.window_handle.as_deref()),
        Some("win-1")
    );
    assert_eq!(
        snapshot.browser_url.as_deref(),
        Some("https://example.test/tab")
    );
    assert_eq!(backend.state.lock().unwrap().window_state_calls, 1);

    // Missing window_id fails closed.
    let missing_id = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: WindowTarget {
                pid: Some(42),
                ..Default::default()
            },
            capture_screen: CaptureScreenMode::Never,
        })
        .await;
    assert!(matches!(missing_id, ServiceResponse::Error { code, .. } if code == "InvalidRequest"));

    // Mismatched pid fails closed; never substitutes win-1.
    let wrong_pid = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: WindowTarget {
                window_id: Some("win-1".to_string()),
                pid: Some(999),
                ..Default::default()
            },
            capture_screen: CaptureScreenMode::Never,
        })
        .await;
    assert!(matches!(wrong_pid, ServiceResponse::Error { code, .. } if code == "InvalidRequest"));

    // Mismatched app_id fails closed.
    let wrong_app = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: WindowTarget {
                window_id: Some("win-1".to_string()),
                app_id: Some("org.wrong.App".to_string()),
                ..Default::default()
            },
            capture_screen: CaptureScreenMode::Never,
        })
        .await;
    assert!(matches!(wrong_app, ServiceResponse::Error { code, .. } if code == "InvalidRequest"));

    // Ambiguous duplicate window_id fails closed.
    {
        let mut st = backend.state.lock().unwrap();
        let dup = st.windows[0].clone();
        st.windows.push(dup);
    }
    let ambiguous = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await;
    assert!(matches!(ambiguous, ServiceResponse::Error { code, .. } if code == "InvalidRequest"));
    // None of the rejected requests invoked get_app_state_for_window.
    assert_eq!(backend.state.lock().unwrap().window_state_calls, 1);
}

#[tokio::test]
async fn linux_action_verifies_window_title_value_and_selected_with_monotonic_revisions() {
    // 1. WindowTitle polling across 2 reads (16ms interval)
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::TransitionTitle {
        delay_polls: 2,
        next_title: "North".to_string(),
    });
    let daemon = daemon_with_backend(Box::new(backend.clone()));
    let ServiceResponse::GetAppStateForWindow { snapshot } = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };

    let resp = daemon
        .handle(ServiceRequest::LinuxAction {
            context: Some(CuaRequestContext {
                session_id: "s1".into(),
                turn_id: "t1".into(),
                appshot_id: None,
                deadline_ms: Some(3_000),
            }),
            window: target_win1(),
            snapshot_id: snapshot.snapshot_id.clone(),
            request: click_req(&snapshot.snapshot_id, 0),
            effect: Some(MacEffect::WindowTitle {
                expected: "North".to_string(),
            }),
            post_action_sleep_ms: Some(0),
        })
        .await;
    let ServiceResponse::LinuxAction {
        effect: Some(title_receipt),
        outcome,
        ..
    } = resp
    else {
        panic!("expected LinuxAction response, got {resp:?}");
    };
    assert_eq!(title_receipt.outcome, MacEffectOutcome::Verified);
    assert!(title_receipt.reads >= 2);
    assert!(title_receipt.fallback_reads >= 1);
    assert!(title_receipt.revision > 0);
    assert!(title_receipt.consistent_with(&outcome));

    // 2. Value transition -> strictly greater revision
    {
        let mut st = backend.state.lock().unwrap();
        st.action_calls = 0;
        st.polls_since_action = 0;
        st.behavior = PostWriteBehavior::TransitionValue {
            delay_polls: 1,
            element_index: 3,
            next_value: "Running".to_string(),
        };
    }
    let ServiceResponse::GetAppStateForWindow { snapshot: snap2 } = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };
    let resp2 = daemon
        .handle(ServiceRequest::LinuxAction {
            context: None,
            window: target_win1(),
            snapshot_id: snap2.snapshot_id.clone(),
            request: click_req(&snap2.snapshot_id, 0),
            effect: Some(MacEffect::Value {
                element_index: 3,
                expected: "Running".to_string(),
            }),
            post_action_sleep_ms: None,
        })
        .await;
    let ServiceResponse::LinuxAction {
        effect: Some(value_receipt),
        outcome: outcome2,
        ..
    } = resp2
    else {
        panic!("expected LinuxAction response, got {resp2:?}");
    };
    assert_eq!(value_receipt.outcome, MacEffectOutcome::Verified);
    assert!(value_receipt.revision > title_receipt.revision);
    assert!(value_receipt.consistent_with(&outcome2));

    // 3. Selected transition -> strictly greater revision
    {
        let mut st = backend.state.lock().unwrap();
        st.action_calls = 0;
        st.polls_since_action = 0;
        st.behavior = PostWriteBehavior::TransitionSelected {
            delay_polls: 1,
            element_index: 4,
            selected: true,
        };
    }
    let ServiceResponse::GetAppStateForWindow { snapshot: snap3 } = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };
    let resp3 = daemon
        .handle(ServiceRequest::LinuxAction {
            context: None,
            window: target_win1(),
            snapshot_id: snap3.snapshot_id.clone(),
            request: click_req(&snap3.snapshot_id, 4),
            effect: Some(MacEffect::Selected {
                element_index: 4,
                expected: true,
            }),
            post_action_sleep_ms: None,
        })
        .await;
    let ServiceResponse::LinuxAction {
        effect: Some(sel_receipt),
        outcome: outcome3,
        ..
    } = resp3
    else {
        panic!("expected LinuxAction response, got {resp3:?}");
    };
    assert_eq!(sel_receipt.outcome, MacEffectOutcome::Verified);
    assert!(sel_receipt.revision > value_receipt.revision);
    assert!(sel_receipt.consistent_with(&outcome3));
}

#[tokio::test]
async fn linux_action_refuses_baseline_equal_to_expected_before_write() {
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::NoChange);
    let daemon = daemon_with_backend(Box::new(backend.clone()));
    let ServiceResponse::GetAppStateForWindow { snapshot } = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };

    let resp = daemon
        .handle(ServiceRequest::LinuxAction {
            context: None,
            window: target_win1(),
            snapshot_id: snapshot.snapshot_id.clone(),
            request: click_req(&snapshot.snapshot_id, 0),
            effect: Some(MacEffect::WindowTitle {
                expected: "Start".to_string(),
            }),
            post_action_sleep_ms: None,
        })
        .await;
    assert!(matches!(resp, ServiceResponse::Error { code, .. } if code == "SnapshotStale"));
    assert_eq!(backend.state.lock().unwrap().action_calls, 0);
}

#[tokio::test]
async fn linux_action_fails_closed_with_unknown_on_post_write_ambiguity() {
    for (label, behavior, effect) in [
        (
            "focus_loss",
            PostWriteBehavior::LoseFocus,
            MacEffect::WindowTitle {
                expected: "North".into(),
            },
        ),
        (
            "pid_change",
            PostWriteBehavior::ChangePid(777),
            MacEffect::WindowTitle {
                expected: "North".into(),
            },
        ),
        (
            "element_protected",
            PostWriteBehavior::MarkProtected(3),
            MacEffect::Value {
                element_index: 3,
                expected: "Running".into(),
            },
        ),
        (
            "wrong_title",
            PostWriteBehavior::TransitionTitle {
                delay_polls: 1,
                next_title: "Unexpected".into(),
            },
            MacEffect::WindowTitle {
                expected: "North".into(),
            },
        ),
    ] {
        let backend = ScriptedLinuxBackend::new(behavior);
        let daemon = daemon_with_backend(Box::new(backend));
        let ServiceResponse::GetAppStateForWindow { snapshot } = daemon
            .handle(ServiceRequest::GetAppStateForWindow {
                target: target_win1(),
                capture_screen: CaptureScreenMode::Never,
            })
            .await
        else {
            panic!("expected snapshot for {label}");
        };

        let resp = daemon
            .handle(ServiceRequest::LinuxAction {
                context: Some(CuaRequestContext {
                    session_id: "s1".into(),
                    turn_id: format!("t-{label}"),
                    appshot_id: None,
                    deadline_ms: Some(1_000),
                }),
                window: target_win1(),
                snapshot_id: snapshot.snapshot_id.clone(),
                request: click_req(&snapshot.snapshot_id, 0),
                effect: Some(effect),
                post_action_sleep_ms: None,
            })
            .await;
        let ServiceResponse::LinuxAction {
            effect: Some(receipt),
            outcome,
            ..
        } = resp
        else {
            panic!("expected LinuxAction unknown response for {label}, got {resp:?}");
        };
        assert_eq!(receipt.outcome, MacEffectOutcome::Unknown, "{label}");
        assert!(receipt.possible_write, "{label}");
        assert!(!outcome.success, "{label}");
        assert_eq!(outcome.code, "SKY_CUA_ACTION_OUTCOME_UNKNOWN", "{label}");
        assert!(receipt.consistent_with(&outcome), "{label}");
    }
}

#[tokio::test]
async fn linux_sequence_completes_verified_steps_and_stops_closed_on_failure() {
    // 1. Happy path: 3 reversible steps all transition and verify monotonically.
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::ScriptedTitles(vec![
        "North".into(),
        "South".into(),
        "East".into(),
    ]));
    let daemon = daemon_with_backend(Box::new(backend.clone()));
    let ServiceResponse::GetAppStateForWindow { snapshot } = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };

    let plan = LinuxSequence {
        window: target_win1(),
        snapshot_id: snapshot.snapshot_id.clone(),
        deadline_unix_ms: deadline_in_ms(4_000),
        background_only: false,
        reversible_presses: vec!["North".into(), "South".into(), "East".into()],
        steps: vec![
            MacSequenceStep {
                id: 10,
                element_index: 0,
                effect: MacEffect::WindowTitle {
                    expected: "North".into(),
                },
            },
            MacSequenceStep {
                id: 20,
                element_index: 1,
                effect: MacEffect::WindowTitle {
                    expected: "South".into(),
                },
            },
            MacSequenceStep {
                id: 30,
                element_index: 2,
                effect: MacEffect::WindowTitle {
                    expected: "East".into(),
                },
            },
        ],
    };

    let resp = daemon
        .handle(ServiceRequest::LinuxSequence {
            context: Some(CuaRequestContext {
                session_id: "s1".into(),
                turn_id: "seq-1".into(),
                appshot_id: None,
                deadline_ms: Some(4_000),
            }),
            plan: Box::new(plan),
        })
        .await;
    let ServiceResponse::LinuxSequence { receipt, .. } = resp else {
        panic!("expected LinuxSequence response, got {resp:?}");
    };
    assert_eq!(receipt.stop, MacSequenceStop::Complete);
    assert_eq!(receipt.verified.len(), 3);
    assert!(receipt.skipped.is_empty());
    assert_eq!(receipt.last_possible_write, Some(30));
    assert!(receipt.verified[0].effect.revision < receipt.verified[1].effect.revision);
    assert!(receipt.verified[1].effect.revision < receipt.verified[2].effect.revision);
    assert_eq!(receipt.revision, Some(receipt.verified[2].effect.revision));

    // 2. Step 2 fails to match expected title -> stops early with Unknown, step 3 skipped & never dispatched.
    let failing_backend = ScriptedLinuxBackend::new(PostWriteBehavior::ScriptedTitles(vec![
        "North".into(),
        "WrongTitle".into(),
        "East".into(),
    ]));
    let failing_daemon = daemon_with_backend(Box::new(failing_backend.clone()));
    let ServiceResponse::GetAppStateForWindow { snapshot: snap2 } = failing_daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };
    let failing_plan = LinuxSequence {
        window: target_win1(),
        snapshot_id: snap2.snapshot_id.clone(),
        deadline_unix_ms: deadline_in_ms(4_000),
        background_only: false,
        reversible_presses: vec!["North".into(), "South".into(), "East".into()],
        steps: vec![
            MacSequenceStep {
                id: 10,
                element_index: 0,
                effect: MacEffect::WindowTitle {
                    expected: "North".into(),
                },
            },
            MacSequenceStep {
                id: 20,
                element_index: 1,
                effect: MacEffect::WindowTitle {
                    expected: "South".into(),
                },
            },
            MacSequenceStep {
                id: 30,
                element_index: 2,
                effect: MacEffect::WindowTitle {
                    expected: "East".into(),
                },
            },
        ],
    };
    let resp2 = failing_daemon
        .handle(ServiceRequest::LinuxSequence {
            context: None,
            plan: Box::new(failing_plan),
        })
        .await;
    let ServiceResponse::LinuxSequence {
        receipt: receipt2, ..
    } = resp2
    else {
        panic!("expected LinuxSequence response, got {resp2:?}");
    };
    assert_eq!(receipt2.stop, MacSequenceStop::Unknown);
    assert_eq!(receipt2.verified.len(), 1);
    assert_eq!(receipt2.verified[0].id, 10);
    assert_eq!(receipt2.last_possible_write, Some(20));
    assert_eq!(receipt2.skipped, vec![30]);
    assert_eq!(failing_backend.state.lock().unwrap().action_calls, 2);

    // 3. Deadline > 5s rejected with SKY_CUA_INVALID_ARGUMENT and zero writes.
    let too_long = LinuxSequence {
        window: target_win1(),
        snapshot_id: snap2.snapshot_id.clone(),
        deadline_unix_ms: deadline_in_ms(10_000),
        background_only: false,
        reversible_presses: vec!["North".into(), "South".into()],
        steps: vec![
            MacSequenceStep {
                id: 1,
                element_index: 0,
                effect: MacEffect::WindowTitle {
                    expected: "North".into(),
                },
            },
            MacSequenceStep {
                id: 2,
                element_index: 1,
                effect: MacEffect::WindowTitle {
                    expected: "South".into(),
                },
            },
        ],
    };
    let resp3 = failing_daemon
        .handle(ServiceRequest::LinuxSequence {
            context: None,
            plan: Box::new(too_long),
        })
        .await;
    assert!(
        matches!(resp3, ServiceResponse::Error { code, .. } if code == "SKY_CUA_INVALID_ARGUMENT")
    );
}
