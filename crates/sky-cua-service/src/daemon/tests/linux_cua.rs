use std::sync::{Arc, Mutex};
use std::time::{SystemTime, UNIX_EPOCH};

use serde_json::json;
use sky_cua_platform::backend::DesktopBackend;
use sky_cua_platform::diagnostics::{BackendError, BackendErrorCode};
use sky_cua_platform::model::{
    ActionName, ActionOutcome, ActionRequest, AppInfo, AppSelector, AppShotActionSnapshot,
    AppShotCapture, AppShotConsistency, AppShotCoverage, AppShotEnvelope, AppShotTrigger,
    AppStateSnapshot, CaptureScreenMode, ContentPersistence, ContentRef, ContentSource,
    CoordinateSpace, CuaRequestContext, ElementNode, EnvironmentInfo, FocusedApp, LinuxSequence,
    MacEffect, MacEffectOutcome, MacSequenceStep, MacSequenceStop, RectF, ServiceRequest,
    ServiceResponse, WindowInfo, WindowTarget,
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
    /// Sequence of titles applied on successive polls after a single action call.
    PollTitles(Vec<String>),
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
    drag_stays_in_window: bool,
    execute_error: Option<BackendErrorCode>,
    dispatched_elements: Vec<Option<ElementNode>>,
    list_windows_calls_after_action: usize,
    confirm_list_delay_ms: Option<u64>,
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
                drag_stays_in_window: false,
                execute_error: None,
                dispatched_elements: Vec::new(),
                list_windows_calls_after_action: 0,
                confirm_list_delay_ms: None,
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
        let (windows, delay_ms) = {
            let mut state = self.state.lock().unwrap();
            let mut delay_ms = None;
            if state.action_calls > 0 {
                state.list_windows_calls_after_action += 1;
                if state.list_windows_calls_after_action >= 2 {
                    delay_ms = state.confirm_list_delay_ms;
                }
                let polls = state.polls_since_action;
                match state.behavior.clone() {
                    PostWriteBehavior::TransitionTitle {
                        delay_polls,
                        next_title,
                    } if polls >= delay_polls => {
                        state.windows[0].title = Some(next_title);
                    }
                    PostWriteBehavior::PollTitles(titles) if !titles.is_empty() => {
                        let idx = polls.min(titles.len() - 1);
                        state.windows[0].title = Some(titles[idx].clone());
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
            (state.windows.clone(), delay_ms)
        };
        if let Some(ms) = delay_ms {
            tokio::time::sleep(std::time::Duration::from_millis(ms)).await;
        }
        Ok(windows)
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
                    PostWriteBehavior::PollTitles(titles) if !titles.is_empty() => {
                        let idx = (polls.saturating_sub(1)).min(titles.len() - 1);
                        state.windows[0].title = Some(titles[idx].clone());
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

    fn drag_stays_in_window(&self, _request: &ActionRequest) -> bool {
        self.state.lock().unwrap().drag_stays_in_window
    }

    async fn execute_action(&self, request: ActionRequest) -> Result<ActionOutcome, BackendError> {
        let mut state = self.state.lock().unwrap();
        let call_idx = state.action_calls;
        state.action_calls += 1;
        state.polls_since_action = 0;
        state.list_windows_calls_after_action = 0;
        state.dispatched_elements.push(request.resolved_element);
        if let Some(code) = state.execute_error {
            return Err(BackendError::new(code, "simulated backend refusal"));
        }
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
                    deadline_ms: Some(250),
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
async fn linux_action_continues_polling_across_transient_intermediate_states() {
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::PollTitles(vec![
        "Loading...".to_string(),
        "Still loading...".to_string(),
        "North".to_string(),
    ]));
    let daemon = daemon_with_backend(Box::new(backend));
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
                turn_id: "t-transient".into(),
                appshot_id: None,
                deadline_ms: Some(1_000),
            }),
            window: target_win1(),
            snapshot_id: snapshot.snapshot_id.clone(),
            request: click_req(&snapshot.snapshot_id, 0),
            effect: Some(MacEffect::WindowTitle {
                expected: "North".into(),
            }),
            post_action_sleep_ms: None,
        })
        .await;
    let ServiceResponse::LinuxAction {
        effect: Some(receipt),
        outcome,
        ..
    } = resp
    else {
        panic!("expected verified LinuxAction across transient titles, got {resp:?}");
    };
    assert_eq!(receipt.outcome, MacEffectOutcome::Verified);
    assert!(receipt.reads >= 3);
    assert!(outcome.success);
    assert!(receipt.consistent_with(&outcome));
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

fn make_test_appshot(
    appshot_id: &str,
    snapshot_id: &str,
    window_id: &str,
    session_id: &str,
    semantics_complete: bool,
    projection_truncated: bool,
) -> AppShotEnvelope {
    AppShotEnvelope {
        appshot_id: appshot_id.to_string(),
        trigger: AppShotTrigger::Observe,
        captured_at: chrono::Utc::now(),
        consistency: AppShotConsistency::Stable,
        capture: AppShotCapture::Desktop {
            app_id: "org.example.App".to_string(),
            window_id: window_id.to_string(),
            title: Some("Start".to_string()),
            bounds: RectF {
                x: 0.0,
                y: 0.0,
                width: 800.0,
                height: 600.0,
                space: CoordinateSpace::DesktopLogical,
            },
            semantic_projection: json!({}),
        },
        image: ContentRef {
            content_id: format!("content-{appshot_id}"),
            device_id: None,
            link_epoch: None,
            mime_type: "image/webp".to_string(),
            filename: None,
            size_bytes: 1,
            sha256: "00".repeat(32),
            source: ContentSource::Screenshot,
            expires_at_ms: None,
            persistence: ContentPersistence::Temporary,
        },
        action_snapshot: AppShotActionSnapshot {
            snapshot_id: snapshot_id.to_string(),
            session_id: Some(session_id.to_string()),
            subject_generation: None,
        },
        coverage: AppShotCoverage {
            pixels_complete: true,
            semantics_complete,
            secure_regions_redacted: false,
            projection_truncated,
            total_semantic_nodes: Some(5),
            projected_semantic_nodes: Some(5),
        },
        capability_profile_id: "desktop:linux".to_string(),
        observation: None,
        diagnostics: Vec::new(),
    }
}

#[tokio::test]
async fn s1_linux_action_enforces_effect_action_element_and_reserved_window_hardening() {
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::TransitionTitle {
        delay_polls: 1,
        next_title: "North".into(),
    });
    {
        let mut st = backend.state.lock().unwrap();
        let mut protected_btn = make_button(5, "Secret", ":1.42:/org/a11y/atspi/accessible/15");
        protected_btn.state_flags.push("protected".into());
        st.elements.push(protected_btn);
        let mut offscreen_btn = make_button(6, "Hidden", ":1.42:/org/a11y/atspi/accessible/16");
        offscreen_btn.state_flags.push("offscreen".into());
        st.elements.push(offscreen_btn);
    }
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

    // 1. Disallowed actions with effect.is_some() are rejected.
    for action in [
        ActionName::TypeText,
        ActionName::PressKey,
        ActionName::Drag,
        ActionName::Scroll,
        ActionName::Move,
        ActionName::FocusElement,
    ] {
        let mut req = click_req(&snapshot.snapshot_id, 0);
        req.action = action;
        let resp = daemon
            .handle(ServiceRequest::LinuxAction {
                context: None,
                window: target_win1(),
                snapshot_id: snapshot.snapshot_id.clone(),
                request: req,
                effect: Some(MacEffect::WindowTitle {
                    expected: "North".into(),
                }),
                post_action_sleep_ms: None,
            })
            .await;
        assert!(
            matches!(&resp, ServiceResponse::Error { code, .. } if code == "SKY_CUA_INVALID_ARGUMENT"),
            "expected disallowed action with effect to fail, got {resp:?}"
        );
    }

    // 2. Allowed action with effect.is_some() but missing element_index is rejected.
    let mut missing_idx = click_req(&snapshot.snapshot_id, 0);
    missing_idx.element_index = None;
    let resp = daemon
        .handle(ServiceRequest::LinuxAction {
            context: None,
            window: target_win1(),
            snapshot_id: snapshot.snapshot_id.clone(),
            request: missing_idx,
            effect: Some(MacEffect::WindowTitle {
                expected: "North".into(),
            }),
            post_action_sleep_ms: None,
        })
        .await;
    assert!(
        matches!(resp, ServiceResponse::Error { code, .. } if code == "SKY_CUA_INVALID_ARGUMENT")
    );

    // 3. element_identifier in request.arguments is rejected when effect.is_some().
    let mut with_ident = click_req(&snapshot.snapshot_id, 0);
    with_ident.arguments = json!({ "element_identifier": ":1.42:/org/a11y/atspi/accessible/10" });
    let resp = daemon
        .handle(ServiceRequest::LinuxAction {
            context: None,
            window: target_win1(),
            snapshot_id: snapshot.snapshot_id.clone(),
            request: with_ident,
            effect: Some(MacEffect::WindowTitle {
                expected: "North".into(),
            }),
            post_action_sleep_ms: None,
        })
        .await;
    assert!(
        matches!(resp, ServiceResponse::Error { code, .. } if code == "SKY_CUA_INVALID_ARGUMENT")
    );

    // 4. Protected or offscreen resolved_element is rejected before dispatch when effect.is_some().
    for idx in [5usize, 6usize] {
        let resp = daemon
            .handle(ServiceRequest::LinuxAction {
                context: None,
                window: target_win1(),
                snapshot_id: snapshot.snapshot_id.clone(),
                request: click_req(&snapshot.snapshot_id, idx),
                effect: Some(MacEffect::WindowTitle {
                    expected: "North".into(),
                }),
                post_action_sleep_ms: None,
            })
            .await;
        assert!(
            matches!(&resp, ServiceResponse::Error { code, .. } if code == "SnapshotStale"),
            "expected protected/offscreen element {idx} rejected, got {resp:?}"
        );
    }

    // 5. Window-targeting override keys in request.arguments are unconditionally rejected.
    for key in [
        "window_id",
        "pid",
        "app_id",
        "wm_class",
        "title",
        "window_title",
        "desktop_file_id",
        "tty",
        "terminal_pid",
        "terminal_command",
        "terminal_cwd",
    ] {
        let mut req = click_req(&snapshot.snapshot_id, 0);
        req.arguments = json!({ key: "win-reserved" });
        let resp = daemon
            .handle(ServiceRequest::LinuxAction {
                context: None,
                window: target_win1(),
                snapshot_id: snapshot.snapshot_id.clone(),
                request: req,
                effect: None,
                post_action_sleep_ms: None,
            })
            .await;
        assert!(
            matches!(&resp, ServiceResponse::Error { code, .. } if code == "SKY_CUA_INVALID_ARGUMENT"),
            "expected forbidden arg key {key} rejected, got {resp:?}"
        );
    }
    assert_eq!(backend.state.lock().unwrap().action_calls, 0);

    // 6. Drag leaving an unreserved window is blocked when another window is reserved.
    daemon.reserve_window_for_test("win-reserved");
    let mut drag_req = click_req(&snapshot.snapshot_id, 0);
    drag_req.action = ActionName::Drag;
    let blocked_drag = daemon
        .handle(ServiceRequest::LinuxAction {
            context: None,
            window: target_win1(),
            snapshot_id: snapshot.snapshot_id.clone(),
            request: drag_req.clone(),
            effect: None,
            post_action_sleep_ms: None,
        })
        .await;
    assert!(
        matches!(&blocked_drag, ServiceResponse::Error { code, .. } if code == "WindowInOperatorSession"),
        "expected leaving drag blocked by reserved window, got {blocked_drag:?}"
    );
    assert_eq!(backend.state.lock().unwrap().action_calls, 0);

    // When backend confirms drag stays inside win-1, it is permitted.
    backend.state.lock().unwrap().drag_stays_in_window = true;
    let allowed_drag = daemon
        .handle(ServiceRequest::LinuxAction {
            context: None,
            window: target_win1(),
            snapshot_id: snapshot.snapshot_id.clone(),
            request: drag_req,
            effect: None,
            post_action_sleep_ms: None,
        })
        .await;
    assert!(
        matches!(allowed_drag, ServiceResponse::LinuxAction { outcome, .. } if outcome.success)
    );
    assert_eq!(backend.state.lock().unwrap().action_calls, 1);
}

#[tokio::test]
async fn s2_linux_sequence_grounds_before_consuming_checks_appshot_coverage_and_blocks_replay() {
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::ScriptedTitles(vec![
        "North".into(),
        "South".into(),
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

    // Store three AppShots for this snapshot: incomplete, truncated, and valid.
    {
        let mut snapshots = daemon.snapshots.lock().await;
        snapshots.store_appshot(make_test_appshot(
            "shot-incomplete",
            &snapshot.snapshot_id,
            "win-1",
            "s1",
            false,
            false,
        ));
        snapshots.store_appshot(make_test_appshot(
            "shot-truncated",
            &snapshot.snapshot_id,
            "win-1",
            "s1",
            true,
            true,
        ));
        snapshots.store_appshot(make_test_appshot(
            "shot-valid",
            &snapshot.snapshot_id,
            "win-1",
            "s1",
            true,
            false,
        ));
    }

    let valid_plan = LinuxSequence {
        window: target_win1(),
        snapshot_id: snapshot.snapshot_id.clone(),
        deadline_unix_ms: deadline_in_ms(4_000),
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

    // 1. Incomplete and truncated AppShots are refused without burning anything.
    for (idx, bad_shot) in ["shot-incomplete", "shot-truncated"]
        .into_iter()
        .enumerate()
    {
        let resp = daemon
            .handle(ServiceRequest::LinuxSequence {
                context: Some(CuaRequestContext {
                    session_id: "s1".into(),
                    turn_id: format!("bad-{idx}"),
                    appshot_id: Some(bad_shot.into()),
                    deadline_ms: Some(4_000),
                }),
                plan: Box::new(valid_plan.clone()),
            })
            .await;
        let ServiceResponse::LinuxSequence { receipt, .. } = resp else {
            panic!("expected LinuxSequence response, got {resp:?}");
        };
        assert_eq!(receipt.stop, MacSequenceStop::Refused, "{bad_shot}");
        assert_eq!(backend.state.lock().unwrap().action_calls, 0);
    }

    // 2. An ungrounded plan with the VALID AppShot is refused WITHOUT burning `shot-valid`.
    let mut ungrounded_plan = valid_plan.clone();
    ungrounded_plan.reversible_presses = vec!["DoesNotExist".into()];
    let resp = daemon
        .handle(ServiceRequest::LinuxSequence {
            context: Some(CuaRequestContext {
                session_id: "s1".into(),
                turn_id: "ungrounded".into(),
                appshot_id: Some("shot-valid".into()),
                deadline_ms: Some(4_000),
            }),
            plan: Box::new(ungrounded_plan),
        })
        .await;
    let ServiceResponse::LinuxSequence { receipt, .. } = resp else {
        panic!("expected LinuxSequence response, got {resp:?}");
    };
    assert_eq!(receipt.stop, MacSequenceStop::Refused);
    assert!(
        daemon
            .snapshots
            .lock()
            .await
            .appshot("shot-valid")
            .is_some(),
        "ungrounded plan must not burn a valid AppShot"
    );

    // 3. The valid plan using `shot-valid` now succeeds.
    let resp = daemon
        .handle(ServiceRequest::LinuxSequence {
            context: Some(CuaRequestContext {
                session_id: "s1".into(),
                turn_id: "valid".into(),
                appshot_id: Some("shot-valid".into()),
                deadline_ms: Some(4_000),
            }),
            plan: Box::new(valid_plan.clone()),
        })
        .await;
    let ServiceResponse::LinuxSequence { receipt, .. } = resp else {
        panic!("expected LinuxSequence response, got {resp:?}");
    };
    assert_eq!(receipt.stop, MacSequenceStop::Complete);
    assert_eq!(backend.state.lock().unwrap().action_calls, 2);

    // 4. Replaying the same snapshot_id WITHOUT context/appshot_id is unconditionally refused!
    let replay = daemon
        .handle(ServiceRequest::LinuxSequence {
            context: None,
            plan: Box::new(valid_plan),
        })
        .await;
    let ServiceResponse::LinuxSequence { receipt, .. } = replay else {
        panic!("expected LinuxSequence response, got {replay:?}");
    };
    assert_eq!(receipt.stop, MacSequenceStop::Refused);
    assert_eq!(backend.state.lock().unwrap().action_calls, 2);
}

#[tokio::test]
async fn s4_rejects_zero_pid_and_terminal_fields_and_preserves_immutable_identity_on_title_change()
{
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::TransitionTitle {
        delay_polls: 1,
        next_title: "North".into(),
    });
    let daemon = daemon_with_backend(Box::new(backend.clone()));

    let bad_targets = [
        WindowTarget {
            window_id: Some("win-1".into()),
            pid: Some(0),
            ..Default::default()
        },
        WindowTarget {
            window_id: Some("win-1".into()),
            tty: Some("/dev/pts/1".into()),
            ..Default::default()
        },
        WindowTarget {
            window_id: Some("win-1".into()),
            terminal_pid: Some(0),
            ..Default::default()
        },
        WindowTarget {
            window_id: Some("win-1".into()),
            terminal_pid: Some(1234),
            ..Default::default()
        },
        WindowTarget {
            window_id: Some("win-1".into()),
            terminal_command: Some("bash".into()),
            ..Default::default()
        },
        WindowTarget {
            window_id: Some("win-1".into()),
            terminal_cwd: Some("/tmp".into()),
            ..Default::default()
        },
    ];

    for bad in &bad_targets {
        let resp = daemon
            .handle(ServiceRequest::GetAppStateForWindow {
                target: bad.clone(),
                capture_screen: CaptureScreenMode::Never,
            })
            .await;
        assert!(
            matches!(&resp, ServiceResponse::Error { code, .. } if code == "InvalidRequest"),
            "expected GetAppStateForWindow to reject {bad:?}, got {resp:?}"
        );
    }

    // Valid snapshot with caller-supplied title on WindowTarget.
    let mut titled_target = target_win1();
    titled_target.title = Some("Start".into());
    let ServiceResponse::GetAppStateForWindow { snapshot } = daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: titled_target.clone(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };

    for bad in &bad_targets {
        let resp = daemon
            .handle(ServiceRequest::LinuxAction {
                context: None,
                window: bad.clone(),
                snapshot_id: snapshot.snapshot_id.clone(),
                request: click_req(&snapshot.snapshot_id, 0),
                effect: None,
                post_action_sleep_ms: None,
            })
            .await;
        assert!(
            matches!(&resp, ServiceResponse::Error { code, .. } if code == "SKY_CUA_INVALID_ARGUMENT"),
            "expected LinuxAction to reject {bad:?}, got {resp:?}"
        );
    }

    // WindowTitle effect succeeds even when the caller supplied `window.title = Some("Start")`!
    let resp = daemon
        .handle(ServiceRequest::LinuxAction {
            context: None,
            window: titled_target.clone(),
            snapshot_id: snapshot.snapshot_id.clone(),
            request: click_req(&snapshot.snapshot_id, 0),
            effect: Some(MacEffect::WindowTitle {
                expected: "North".into(),
            }),
            post_action_sleep_ms: None,
        })
        .await;
    let ServiceResponse::LinuxAction {
        effect: Some(receipt),
        outcome,
        ..
    } = resp
    else {
        panic!("expected LinuxAction verified response, got {resp:?}");
    };
    assert_eq!(receipt.outcome, MacEffectOutcome::Verified);
    assert!(outcome.success);

    // LinuxSequence with caller-supplied `window.title = Some("Start")` completes across title mutations.
    let seq_backend = ScriptedLinuxBackend::new(PostWriteBehavior::ScriptedTitles(vec![
        "North".into(),
        "South".into(),
    ]));
    let seq_daemon = daemon_with_backend(Box::new(seq_backend));
    let ServiceResponse::GetAppStateForWindow { snapshot: seq_snap } = seq_daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: titled_target.clone(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };
    let seq_plan = LinuxSequence {
        window: titled_target,
        snapshot_id: seq_snap.snapshot_id.clone(),
        deadline_unix_ms: deadline_in_ms(4_000),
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
    let seq_resp = seq_daemon
        .handle(ServiceRequest::LinuxSequence {
            context: None,
            plan: Box::new(seq_plan),
        })
        .await;
    let ServiceResponse::LinuxSequence { receipt, .. } = seq_resp else {
        panic!("expected LinuxSequence response, got {seq_resp:?}");
    };
    assert_eq!(receipt.stop, MacSequenceStop::Complete);
    assert_eq!(receipt.verified.len(), 2);
}

#[tokio::test]
async fn s6_live_button_dispatch_bounds_guard_post_dispatch_errors_and_deadline_guard() {
    // 1. Sequence dispatches live_button (not stale orig_node) and rejects missing/shifted bounds.
    let backend = ScriptedLinuxBackend::new(PostWriteBehavior::ScriptedTitles(vec![
        "North".into(),
        "South".into(),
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

    // Mutate live button 0 to have fresh description & focused state (within 1px bounds).
    {
        let mut st = backend.state.lock().unwrap();
        st.elements[0].description = Some("live-updated".into());
        st.elements[0].state_flags.push("focused".into());
        if let Some(bounds) = st.elements[0].bounds.as_mut() {
            bounds.x += 1.0;
        }
    }
    let plan = LinuxSequence {
        window: target_win1(),
        snapshot_id: snapshot.snapshot_id.clone(),
        deadline_unix_ms: deadline_in_ms(4_000),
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
    let resp = daemon
        .handle(ServiceRequest::LinuxSequence {
            context: None,
            plan: Box::new(plan),
        })
        .await;
    let ServiceResponse::LinuxSequence { receipt, .. } = resp else {
        panic!("expected LinuxSequence response, got {resp:?}");
    };
    assert_eq!(receipt.stop, MacSequenceStop::Complete);
    let dispatched = backend.state.lock().unwrap().dispatched_elements[0]
        .clone()
        .expect("step 0 resolved element");
    assert_eq!(dispatched.description.as_deref(), Some("live-updated"));
    assert_eq!(dispatched.bounds.as_ref().map(|b| b.x), Some(11.0));

    // Missing or drastically shifted live bounds must refuse before dispatch.
    for (label, mutated_bounds) in [
        ("missing_bounds", None),
        (
            "shifted_bounds",
            Some(RectF {
                x: 500.0,
                y: 400.0,
                width: 80.0,
                height: 30.0,
                space: CoordinateSpace::DesktopLogical,
            }),
        ),
        (
            "zero_width_bounds",
            Some(RectF {
                x: 10.0,
                y: 10.0,
                width: 0.0,
                height: 30.0,
                space: CoordinateSpace::DesktopLogical,
            }),
        ),
    ] {
        let b = ScriptedLinuxBackend::new(PostWriteBehavior::ScriptedTitles(vec![
            "North".into(),
            "South".into(),
        ]));
        let d = daemon_with_backend(Box::new(b.clone()));
        let ServiceResponse::GetAppStateForWindow { snapshot: snap } = d
            .handle(ServiceRequest::GetAppStateForWindow {
                target: target_win1(),
                capture_screen: CaptureScreenMode::Never,
            })
            .await
        else {
            panic!("expected snapshot for {label}");
        };
        b.state.lock().unwrap().elements[0].bounds = mutated_bounds;
        let p = LinuxSequence {
            window: target_win1(),
            snapshot_id: snap.snapshot_id.clone(),
            deadline_unix_ms: deadline_in_ms(4_000),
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
        let r = d
            .handle(ServiceRequest::LinuxSequence {
                context: None,
                plan: Box::new(p),
            })
            .await;
        let ServiceResponse::LinuxSequence { receipt, .. } = r else {
            panic!("expected LinuxSequence response for {label}, got {r:?}");
        };
        assert_eq!(receipt.stop, MacSequenceStop::Refused, "{label}");
        assert_eq!(b.state.lock().unwrap().action_calls, 0, "{label}");
    }

    // 2. ActionRequiresPhysicalInput and ActionUnsupportedForEnvironment are NOT pre-write refusals.
    for err_code in [
        BackendErrorCode::ActionRequiresPhysicalInput,
        BackendErrorCode::ActionUnsupportedForEnvironment,
    ] {
        let b = ScriptedLinuxBackend::new(PostWriteBehavior::NoChange);
        b.state.lock().unwrap().execute_error = Some(err_code);
        let d = daemon_with_backend(Box::new(b));
        let ServiceResponse::GetAppStateForWindow { snapshot: snap } = d
            .handle(ServiceRequest::GetAppStateForWindow {
                target: target_win1(),
                capture_screen: CaptureScreenMode::Never,
            })
            .await
        else {
            panic!("expected snapshot");
        };

        let act_resp = d
            .handle(ServiceRequest::LinuxAction {
                context: None,
                window: target_win1(),
                snapshot_id: snap.snapshot_id.clone(),
                request: click_req(&snap.snapshot_id, 0),
                effect: Some(MacEffect::WindowTitle {
                    expected: "North".into(),
                }),
                post_action_sleep_ms: None,
            })
            .await;
        let ServiceResponse::LinuxAction {
            effect: Some(receipt),
            outcome,
            ..
        } = act_resp
        else {
            panic!("expected Unknown LinuxAction for {err_code:?}, got {act_resp:?}");
        };
        assert_eq!(receipt.outcome, MacEffectOutcome::Unknown);
        assert!(receipt.possible_write);
        assert_eq!(outcome.code, "SKY_CUA_ACTION_OUTCOME_UNKNOWN");

        // Same check on LinuxSequence -> Stop::Unknown + last_possible_write = Some(1).
        let seq_resp = d
            .handle(ServiceRequest::LinuxSequence {
                context: None,
                plan: Box::new(LinuxSequence {
                    window: target_win1(),
                    snapshot_id: snap.snapshot_id.clone(),
                    deadline_unix_ms: deadline_in_ms(4_000),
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
                }),
            })
            .await;
        let ServiceResponse::LinuxSequence { receipt, .. } = seq_resp else {
            panic!("expected LinuxSequence response for {err_code:?}, got {seq_resp:?}");
        };
        assert_eq!(receipt.stop, MacSequenceStop::Unknown);
        assert_eq!(receipt.last_possible_write, Some(1));
    }

    // 3. Deadline expiring during post-action confirmation read fails closed (Unknown, never Verified).
    let slow_backend = ScriptedLinuxBackend::new(PostWriteBehavior::TransitionTitle {
        delay_polls: 1,
        next_title: "North".into(),
    });
    slow_backend.state.lock().unwrap().confirm_list_delay_ms = Some(150);
    let slow_daemon = daemon_with_backend(Box::new(slow_backend));
    let ServiceResponse::GetAppStateForWindow {
        snapshot: slow_snap,
    } = slow_daemon
        .handle(ServiceRequest::GetAppStateForWindow {
            target: target_win1(),
            capture_screen: CaptureScreenMode::Never,
        })
        .await
    else {
        panic!("expected snapshot");
    };
    let slow_resp = slow_daemon
        .handle(ServiceRequest::LinuxAction {
            context: Some(CuaRequestContext {
                session_id: "s1".into(),
                turn_id: "deadline-confirm".into(),
                appshot_id: None,
                deadline_ms: Some(100),
            }),
            window: target_win1(),
            snapshot_id: slow_snap.snapshot_id.clone(),
            request: click_req(&slow_snap.snapshot_id, 0),
            effect: Some(MacEffect::WindowTitle {
                expected: "North".into(),
            }),
            post_action_sleep_ms: None,
        })
        .await;
    let ServiceResponse::LinuxAction {
        effect: Some(receipt),
        outcome,
        ..
    } = slow_resp
    else {
        panic!("expected Unknown LinuxAction on confirm deadline, got {slow_resp:?}");
    };
    assert_eq!(receipt.outcome, MacEffectOutcome::Unknown);
    assert!(receipt.possible_write);
    assert_eq!(outcome.code, "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
}
