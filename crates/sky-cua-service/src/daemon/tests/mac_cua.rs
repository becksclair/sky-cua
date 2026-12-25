use super::*;
mod operator;
mod sequence;
use sky_cua_platform::model::{MacOperation, MacWindowTarget, ObservationMark};

/// The captured window is covered. Looking up the frontmost window to
/// authorize input here would target the wrong client.
#[derive(Clone, Debug)]
struct WindowBackend {
    dir: PathBuf,
    writes: Arc<AtomicUsize>,
    releases: Arc<AtomicUsize>,
    down: Arc<Notify>,
    samples: Arc<AtomicUsize>,
    drains: Arc<AtomicUsize>,
    drain_error: bool,
    fault: Option<sequence::Fault>,
}

impl WindowBackend {
    fn new() -> Self {
        Self {
            dir: unique_temp_dir("mac-cua"),
            writes: Arc::default(),
            releases: Arc::default(),
            down: Arc::default(),
            samples: Arc::default(),
            drains: Arc::default(),
            drain_error: false,
            fault: None,
        }
    }

    fn daemon(&self) -> ServiceDaemon {
        daemon_with_backend(Box::new(self.clone())).with_artifacts_in(&self.dir)
    }

    fn image(&self) -> AppStateSnapshot {
        let id = sky_cua_platform::snapshot::new_snapshot_id();
        let path = self.dir.join(format!("{id}.jpg"));
        std::fs::write(&path, b"fixture").unwrap();
        let mut capture = capture_with_path(&path);
        capture.capture_scope = CaptureScope::Window;
        let mut state = snapshot(Some(capture), vec![]);
        state.snapshot_id = id;
        if self.fault.is_some() {
            state.elements = sequence::controls();
        }
        state.focused_app = Some(FocusedApp {
            window_handle: Some("34".into()),
            ..fake_focused_app()
        });
        state
    }
}

#[async_trait::async_trait]
impl DesktopBackend for WindowBackend {
    fn supports_mac_cua(&self) -> bool {
        true
    }

    async fn mac_menu(
        &self,
        snapshot: &AppStateSnapshot,
        window: &MacWindowTarget,
    ) -> Result<sky_cua_platform::model::MacMenu, BackendError> {
        assert_eq!(window.window_id, "34");
        Ok(sky_cua_platform::model::MacMenu {
            menu_id: format!("menu-{}", snapshot.snapshot_id),
            focused: true,
            complete: true,
            commands: vec![sky_cua_platform::model::MacMenuCommand {
                path: vec!["File".into(), "Export as PDF…".into()],
                enabled: true,
                mark: None,
                shortcut: None,
            }],
        })
    }

    async fn mac_compact_map(
        &self,
        session_id: &str,
        target: Option<&MacWindowTarget>,
        frontmost: bool,
        options: &sky_cua_platform::model::MacCompactMapOptions,
    ) -> Result<
        (
            MacWindowTarget,
            sky_cua_platform::model::CompactContextUpdate,
            usize,
        ),
        BackendError,
    > {
        let resolved = match (target, frontmost) {
            (Some(target), false) => target.clone(),
            (None, true) => MacWindowTarget {
                window_id: "34".to_string(),
                pid: 42,
            },
            _ => unreachable!("daemon validates target vs frontmost"),
        };
        let scope = sky_cua_platform::model::ScopeKey::new(
            format!("ax-{session_id}"),
            resolved.pid as i32,
            resolved.window_id.parse::<u32>().unwrap(),
        );
        let menu_id = sky_cua_platform::model::ScopedControlId::new(&scope, 2);
        let item_id = sky_cua_platform::model::ScopedControlId::new(&scope, 3);
        let rev = options.base_revision.map_or(1, |base| base + 1);
        let map = sky_cua_platform::model::CompactContextMap {
            authority: sky_cua_platform::model::compact_context::ContextAuthority::ReadOnlyContext,
            untrusted_ui_data: true,
            data_notice: sky_cua_platform::model::compact_context::UNTRUSTED_UI_DATA_NOTICE
                .to_string(),
            scope,
            base_revision: None,
            revision: rev,
            completeness: sky_cua_platform::model::Completeness::Complete,
            bounds_units: sky_cua_platform::model::compact_context::BOUNDS_UNITS.to_string(),
            text_range_units: sky_cua_platform::model::compact_context::TEXT_RANGE_UNITS
                .to_string(),
            window_title: Some("Demo".to_string()),
            window_bounds: None,
            focus_id: None,
            target_id: None,
            active_dialogs: Vec::new(),
            active_menus: vec![sky_cua_platform::model::compact_context::DialogSummary {
                id: menu_id.clone(),
                role: "menu".to_string(),
                label: None,
                bounds: None,
            }],
            omissions: sky_cua_platform::model::compact_context::CompactContextOmissions {
                source_node_count: 3,
                projected_control_count: 2,
                ..Default::default()
            },
            surface_signals: sky_cua_platform::model::compact_context::SurfaceSignals {
                actionable_controls: 1,
                labeled_controls: 1,
                has_active_menu: true,
                ..Default::default()
            },
            refreshed_ids: None,
            controls: vec![
                sky_cua_platform::model::CompactControl {
                    id: menu_id.clone(),
                    parent_id: None,
                    display_index: 0,
                    layer: sky_cua_platform::model::ControlLayer::Menu,
                    role: "menu".to_string(),
                    label: None,
                    label_truncated: false,
                    ancestry: Vec::new(),
                    dialog: None,
                    dialog_truncated: false,
                    state: sky_cua_platform::model::compact_context::ControlState::default(),
                    actions: vec!["cancel".to_string()],
                    bounds: None,
                    value: None,
                    value_truncated: false,
                    text: None,
                    numeric: None,
                    disambiguation: Default::default(),
                    detail_available: false,
                },
                sky_cua_platform::model::CompactControl {
                    id: item_id,
                    parent_id: Some(menu_id),
                    display_index: 1,
                    layer: sky_cua_platform::model::ControlLayer::Menu,
                    role: "menu_item".to_string(),
                    label: Some("Delete".to_string()),
                    label_truncated: false,
                    ancestry: vec![sky_cua_platform::model::compact_context::AncestryStep {
                        role: "menu".to_string(),
                        label: None,
                        label_truncated: false,
                        identifier: None,
                    }],
                    dialog: None,
                    dialog_truncated: false,
                    state: sky_cua_platform::model::compact_context::ControlState::default(),
                    actions: vec!["click".to_string(), "activate".to_string()],
                    bounds: None,
                    value: None,
                    value_truncated: false,
                    text: None,
                    numeric: None,
                    disambiguation: Default::default(),
                    detail_available: false,
                },
            ],
        };
        Ok((
            resolved,
            sky_cua_platform::model::CompactContextUpdate::Reset(map),
            4,
        ))
    }

    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError> {
        Ok(environment())
    }

    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError> {
        Ok(vec![])
    }

    async fn focused_window(&self) -> Result<Option<WindowInfo>, BackendError> {
        panic!("an exact target must not fall through to the active application");
    }

    async fn resolve_window_target(
        &self,
        target: &WindowTarget,
    ) -> Result<WindowInfo, BackendError> {
        assert!(matches!(
            (target.window_id.as_deref(), target.pid),
            (Some("34"), Some(42)) | (Some("35"), Some(43))
        ));
        Ok(WindowInfo {
            window_id: target.window_id.clone().unwrap(),
            pid: target.pid,
            focused: false,
            ..fake_window()
        })
    }

    async fn get_app_state(
        &self,
        _: Option<AppSelector>,
        _: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        unreachable!()
    }

    async fn screenshot(
        &self,
        target: Option<WindowTarget>,
        _: Option<DisplayTarget>,
    ) -> Result<AppStateSnapshot, BackendError> {
        let mut shot = self.image();
        if target.and_then(|t| t.window_id).as_deref() == Some("35") {
            let app = shot.focused_app.as_mut().unwrap();
            app.pid = Some(43);
            app.window_handle = Some("35".into());
        }
        Ok(shot)
    }

    async fn get_app_state_for_window(
        &self,
        _: &WindowInfo,
        _: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        Ok(self.image())
    }

    async fn open_observation(
        &self,
        _: &WindowInfo,
    ) -> Result<Option<ObservationMark>, BackendError> {
        Ok(sequence::mark(self))
    }

    async fn sample_observation(&self, _: &ObservationMark) -> Option<ObservationMark> {
        self.samples.fetch_add(1, Ordering::SeqCst);
        sequence::mark(self)
    }

    async fn execute_action(&self, _: ActionRequest) -> Result<ActionOutcome, BackendError> {
        unreachable!()
    }

    async fn execute_sequence_step(
        &self,
        dispatch: sky_cua_platform::model::MacSequenceDispatch<'_>,
        cancellation: CuaCancellation,
    ) -> Result<sky_cua_platform::model::MacEffectReceipt, BackendError> {
        sequence::dispatch(self, dispatch, cancellation).await
    }

    async fn drain_sequence(&self, _pid: u32) -> Result<(), BackendError> {
        self.drains.fetch_add(1, Ordering::SeqCst);
        if self.drain_error {
            return Err(BackendError::new(
                BackendErrorCode::CuaActionOutcomeUnknown,
                "drained press failed",
            ));
        }
        Ok(())
    }

    async fn execute_cua_action(
        &self,
        action: CuaBackendRequest,
        cancel: CuaCancellation,
    ) -> Result<CuaBackendResponse, BackendError> {
        if let CuaBackendRequest::DragBetween {
            source,
            destination,
            ..
        } = &action
        {
            assert_eq!(source.focused_app.as_ref().unwrap().pid, Some(42));
            assert_eq!(destination.focused_app.as_ref().unwrap().pid, Some(43));
            self.writes.fetch_add(1, Ordering::SeqCst);
            return Ok(CuaBackendResponse::Window(Box::new(success_outcome())));
        }
        let CuaBackendRequest::Window {
            operation,
            snapshot,
            background_only,
            ..
        } = action
        else {
            panic!()
        };
        assert_eq!(snapshot.focused_app.as_ref().unwrap().pid, Some(42));
        match operation {
            MacOperation::Press { element_index: 98 } => {
                self.writes.fetch_add(1, Ordering::SeqCst);
                Ok(CuaBackendResponse::Window(Box::new(success_outcome())))
            }
            MacOperation::Press { element_index: 99 } => Err(BackendError::new(
                BackendErrorCode::PermissionRequired,
                "Accessibility denied",
            )),
            MacOperation::PressKey { .. } => Err(BackendError::new(
                BackendErrorCode::PermissionRequired,
                "Post Event denied",
            )),
            _ if background_only => Err(BackendError::new(
                BackendErrorCode::BackgroundOnlyUnavailable,
                "strict",
            )),
            MacOperation::Drag { .. } | MacOperation::Press { .. } => {
                self.writes.fetch_add(1, Ordering::SeqCst);
                self.down.notify_one();
                cancel.cancelled().await;
                self.releases.fetch_add(1, Ordering::SeqCst);
                Err(BackendError::new(
                    BackendErrorCode::CuaActionOutcomeUnknown,
                    "released",
                ))
            }
            _ => {
                self.writes.fetch_add(1, Ordering::SeqCst);
                Ok(CuaBackendResponse::Window(Box::new(success_outcome())))
            }
        }
    }
}

fn capture() -> ServiceRequest {
    ServiceRequest::MacAppShot {
        request_id: "same-label".into(),
        context: CuaRequestContext {
            session_id: "ours".into(),
            turn_id: "read".into(),
            deadline_ms: None,
            appshot_id: None,
        },
        frontmost: false,
        target: Some(MacWindowTarget {
            window_id: "34".into(),
            pid: 42,
        }),
        flags: AppShotCaptureFlags {
            include_ax_text: false,
        },
        background_only: false,
    }
}

async fn observe(daemon: &ServiceDaemon) -> serde_json::Value {
    let reply = daemon.handle(capture()).await;
    let ServiceResponse::AppShotCapture { result } = reply else {
        panic!("{reply:?}")
    };
    let shot = result.appshot.unwrap();
    assert_eq!(shot.action_snapshot.session_id.as_deref(), Some("ours"));
    json!({
        "type":"mac_action", "window":{"window_id":"34","pid":42},
        "context":{"session_id":"ours","turn_id":"act","appshot_id":shot.appshot_id},
        "snapshot_id":shot.action_snapshot.snapshot_id,
        "operation":{"kind":"click","x":5,"y":1},
    })
}

fn request(frame: &serde_json::Value) -> ServiceRequest {
    serde_json::from_value(frame.clone()).unwrap()
}

fn refusal(reply: ServiceResponse, expected: &str) {
    let ServiceResponse::Error { code, retry, .. } = reply else {
        panic!("{reply:?}")
    };
    assert_eq!(code, expected);
    assert_eq!(retry.as_deref(), Some("never"));
}

#[tokio::test]
async fn mac_cua_only_dispatches_a_current_exact_session_observation() {
    let backend = WindowBackend::new();
    let daemon = backend.daemon();
    let ServiceResponse::Health { capabilities, .. } = daemon.handle(ServiceRequest::Health).await
    else {
        panic!()
    };
    assert!(capabilities.iter().any(|c| c == "mac.click"));
    assert!(capabilities.iter().any(|c| c == "mac.background_only.v1"));
    assert!(
        !capabilities
            .iter()
            .any(|c| c.starts_with("linux.") || c == "action.held_key")
    );
    let first = observe(&daemon).await;
    let current = observe(&daemon).await;
    for operation in [
        json!({"kind":"press","element_index":0}),
        json!({"kind":"perform_action","element_index":0,"action":"pick"}),
        json!({"kind":"select_text","element_index":0,"offset":0,"length":0}),
    ] {
        let mut stale = first.clone();
        stale["operation"] = operation;
        refusal(daemon.handle(request(&stale)).await, "SnapshotStale");
    }
    assert_ne!(
        first["context"]["appshot_id"],
        current["context"]["appshot_id"]
    );
    refusal(daemon.handle(request(&first)).await, "SnapshotStale");
    for (field, invalid) in [
        ("/window/pid", json!(43)),
        ("/window/window_id", json!("35")),
        ("/context/session_id", json!("theirs")),
        (
            "/context/appshot_id",
            first["context"]["appshot_id"].clone(),
        ),
        ("/snapshot_id", first["snapshot_id"].clone()),
    ] {
        let mut other = current.clone();
        *other.pointer_mut(field).unwrap() = invalid;
        refusal(daemon.handle(request(&other)).await, "SnapshotStale");
        other["background_only"] = json!(true);
        refusal(daemon.handle(request(&other)).await, "SnapshotStale");
    }
    let mut strict = first.clone();
    strict["background_only"] = json!(true);
    refusal(daemon.handle(request(&strict)).await, "SnapshotStale");
    let mut strict = current.clone();
    strict["background_only"] = json!(true);
    refusal(
        daemon.handle(request(&strict)).await,
        "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
    );
    let mut denied = current.clone();
    denied["operation"] = json!({"kind":"press","element_index":99});
    refusal(daemon.handle(request(&denied)).await, "PermissionRequired");
    denied["operation"] = json!({"kind":"press_key","key":"A"});
    refusal(daemon.handle(request(&denied)).await, "PermissionRequired");
    denied["background_only"] = json!(true);
    refusal(daemon.handle(request(&denied)).await, "PermissionRequired");
    let restarted = backend.daemon();
    refusal(restarted.handle(request(&current)).await, "SnapshotStale");
    assert_eq!(backend.writes.load(Ordering::SeqCst), 0);
    assert!(
        matches!(daemon.handle(request(&current)).await,ServiceResponse::MacAction {snapshot_id, ..} if snapshot_id == current["snapshot_id"])
    );
    assert_eq!(backend.writes.load(Ordering::SeqCst), 1);
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test]
async fn mac_cua_cancellation_and_deadline_cover_queue_and_release() {
    let backend = WindowBackend::new();
    let daemon = Arc::new(backend.daemon());
    let mut frame = observe(&daemon).await;
    frame["operation"] = json!({"kind":"drag","from_x":1,"from_y":3,"to_x":4,"to_y":6});
    let cancel = || ServiceRequest::CancelTurn {
        session_id: "ours".into(),
        turn_id: "act".into(),
        reason: "stop".into(),
    };
    let lane = daemon.desktop_lane.lock().await;
    frame["context"]["deadline_ms"] = json!(10);
    refusal(
        daemon.handle(request(&frame)).await,
        "SKY_CUA_DEADLINE_EXCEEDED",
    );
    frame["context"]["deadline_ms"] = json!(2000);
    let queued = daemon.handle(request(&frame));
    tokio::pin!(queued);
    tokio::select! {
        biased;
        _ = &mut queued => panic!("lane held"),
        () = tokio::task::yield_now() => {}
    }
    daemon.handle(cancel()).await;
    refusal(queued.await, "SKY_CUA_TURN_CANCELLED");
    assert_eq!(backend.writes.load(Ordering::SeqCst), 0);
    drop(lane);
    for (i, deadline) in [2000, 25].into_iter().enumerate() {
        frame["context"]["deadline_ms"] = json!(deadline);
        let task = tokio::spawn({
            let daemon = daemon.clone();
            let request = request(&frame);
            async move { daemon.handle(request).await }
        });
        tokio::time::timeout(Duration::from_secs(2), backend.down.notified())
            .await
            .unwrap();
        if i == 0 {
            refusal(
                daemon.handle(request(&frame)).await,
                "SKY_CUA_DUPLICATE_ACTIVE_TURN",
            );
            daemon.handle(cancel()).await;
        }
        refusal(task.await.unwrap(), "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
        assert_eq!(backend.writes.load(Ordering::SeqCst), i + 1);
        assert_eq!(backend.releases.load(Ordering::SeqCst), i + 1);
        assert!(daemon.cua_cancellations.lock().unwrap().is_empty());
    }
    std::fs::remove_dir_all(backend.dir).unwrap();
}

async fn disconnect_kernel(queued: bool, indexed: bool) {
    use tokio::io::AsyncWriteExt;
    let backend = WindowBackend::new();
    let daemon = Arc::new(backend.daemon());
    let mut frame = observe(&daemon).await;
    frame["context"]["deadline_ms"] = json!(5000);
    if indexed {
        frame["operation"] = json!({"kind":"press","element_index":0});
    } else if !queued {
        frame["operation"] = json!({"kind":"drag","from_x":1,"from_y":3,"to_x":4,"to_y":6});
    }
    let lock = if queued {
        Some(daemon.desktop_lane.lock().await)
    } else {
        None
    };
    let (mut client, server) = tokio::io::duplex(8192);
    let dispatch = tokio::spawn(crate::ipc_server::handle_stream(server, daemon.clone()));
    client
        .write_all(format!("{frame}\n").as_bytes())
        .await
        .unwrap();
    let limit = Duration::from_secs(2);
    tokio::time::timeout(limit, async {
        if queued {
            while daemon.cua_cancellations.lock().unwrap().is_empty() {
                tokio::task::yield_now().await;
            }
        } else {
            backend.down.notified().await;
        }
    })
    .await
    .expect("turn started");
    // A terminated REPL kernel cannot send CancelTurn or read the reply.
    drop(client);
    tokio::time::timeout(limit, dispatch)
        .await
        .expect("disconnect must cancel before the normal deadline")
        .unwrap()
        .ok();
    drop(lock);
    let expected = usize::from(!queued);
    assert_eq!(backend.writes.load(Ordering::SeqCst), expected);
    assert_eq!(backend.releases.load(Ordering::SeqCst), expected);
    assert!(daemon.cua_cancellations.lock().unwrap().is_empty());
    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test]
async fn indexed_press_reader_loss_skips_queued_and_never_repeats_a_write() {
    disconnect_kernel(true, true).await;
    disconnect_kernel(false, true).await;
}

#[tokio::test]
async fn mac_cua_kernel_exit_cancels_queued_input() {
    disconnect_kernel(true, false).await;
}

#[tokio::test]
async fn mac_cua_kernel_exit_releases_held_drag() {
    disconnect_kernel(false, false).await;
}

async fn pair(daemon: &ServiceDaemon, owner: &str) -> serde_json::Value {
    let mut action = observe(daemon).await;
    let mut capture = capture();
    let ServiceRequest::MacAppShot {
        context, target, ..
    } = &mut capture
    else {
        unreachable!()
    };
    context.session_id = owner.into();
    *target = Some(MacWindowTarget {
        pid: 43,
        window_id: "35".into(),
    });
    let reply = daemon.handle(capture).await;
    let ServiceResponse::AppShotCapture { result } = reply else {
        panic!("{reply:?}")
    };
    let shot = result.appshot.unwrap();
    action["operation"] = json!({
        "kind":"drag_between", "from_x":1,"from_y":2,"to_x":4,"to_y":6,
        "destination":{"pid":43,"window_id":"35","snapshot_id":shot.action_snapshot.snapshot_id,"appshot_id":shot.appshot_id}
    });
    action
}

#[tokio::test]
async fn cross_window_requires_two_owned_consecutive_observations_and_consumes_them_once() {
    crate::snapshot_manager::DRAG_CALLER
        .scope(Some((15, 1)), Box::pin(check_drag_pair()))
        .await;
}

async fn check_drag_pair() {
    let backend = WindowBackend::new();
    let daemon = backend.daemon();
    let foreign = pair(&daemon, "other").await;
    refusal(daemon.handle(request(&foreign)).await, "SnapshotStale");
    let intervened = pair(&daemon, "ours").await;
    observe(&daemon).await;
    refusal(daemon.handle(request(&intervened)).await, "SnapshotStale");
    let valid = pair(&daemon, "ours").await;
    let mut strict = valid.clone();
    strict["background_only"] = json!(true);
    refusal(
        daemon.handle(request(&strict)).await,
        "SKY_CUA_BACKGROUND_ONLY_UNAVAILABLE",
    );
    strict["context"]["session_id"] = json!("stranger");
    refusal(daemon.handle(request(&strict)).await, "SnapshotStale");
    for (field, value) in [
        ("/context/session_id", json!("stranger")),
        ("/window/pid", json!(43)),
        ("/operation/destination/window_id", json!("34")),
        (
            "/operation/destination/appshot_id",
            valid["context"]["appshot_id"].clone(),
        ),
        (
            "/operation/destination/snapshot_id",
            valid["snapshot_id"].clone(),
        ),
    ] {
        let mut invalid = valid.clone();
        *invalid.pointer_mut(field).unwrap() = value;
        refusal(daemon.handle(request(&invalid)).await, "SnapshotStale");
    }
    let other = crate::snapshot_manager::DRAG_CALLER
        .scope(Some((15, 2)), Box::pin(daemon.handle(request(&valid))))
        .await;
    refusal(other, "SnapshotStale");
    let fresh = backend.daemon();
    refusal(fresh.handle(request(&valid)).await, "SnapshotStale");
    assert_eq!(backend.writes.load(Ordering::SeqCst), 0);
    let response = daemon.handle(request(&valid)).await;
    assert!(
        matches!(response, ServiceResponse::MacAction { .. }),
        "{response:?}"
    );
    refusal(daemon.handle(request(&valid)).await, "SnapshotStale");
    assert_eq!(backend.writes.load(Ordering::SeqCst), 1);
}

#[cfg(target_os = "macos")]
mod fence;
#[cfg(target_os = "macos")]
mod preview;

#[tokio::test]
async fn checked_press_cannot_downgrade_to_dispatch_or_retry() {
    let backend = WindowBackend::new();
    let daemon = backend.daemon();
    let mut frame = observe(&daemon).await;
    for invalid in [
        json!(null),
        json!({"kind":"script","expected":"x"}),
        json!({"kind":"window_title","expected":"x","extra":false}),
    ] {
        frame["effect"] = invalid;
        assert!(serde_json::from_value::<ServiceRequest>(frame.clone()).is_err());
    }
    frame["effect"] = json!({"kind":"window_title","expected":"Next"});
    assert!(matches!(
        daemon.handle(request(&frame)).await,
        ServiceResponse::Error { .. }
    ));
    frame["operation"] = json!({"kind":"press","element_index":98});
    frame["effect"]["expected"] = json!("é".repeat(129));
    assert!(matches!(
        daemon.handle(request(&frame)).await,
        ServiceResponse::Error { .. }
    ));
    assert_eq!(backend.writes.load(Ordering::SeqCst), 0);
    frame["effect"]["expected"] = json!("Next");
    refusal(
        daemon.handle(request(&frame)).await,
        "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
    );
    assert_eq!(backend.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mac_cua_explicit_dwell_yields_writer_and_next_turn_revalidates() {
    let backend = WindowBackend::new();
    let daemon = backend.daemon();
    let mut frame = observe(&daemon).await;
    frame["post_action_sleep_ms"] = json!(5000);
    let work = daemon.handle(request(&frame));
    tokio::pin!(work);
    tokio::select! {
        biased;
        _=&mut work=>panic!("pacing skipped"),
        ()=tokio::task::yield_now()=>{}
    }
    assert_eq!(backend.writes.load(Ordering::SeqCst), 1);
    drop(
        daemon
            .desktop_lane
            .try_lock()
            .expect("writer held during dwell"),
    );
    let _ = observe(&daemon).await;
    frame["context"]["turn_id"] = json!("next");
    refusal(daemon.handle(request(&frame)).await, "SnapshotStale");
    daemon
        .handle(ServiceRequest::CancelTurn {
            session_id: "ours".into(),
            turn_id: "act".into(),
            reason: "stop".into(),
        })
        .await;
    refusal(work.await, "SKY_CUA_ACTION_OUTCOME_UNKNOWN");
    assert_eq!(backend.writes.load(Ordering::SeqCst), 1);
}

#[tokio::test]
async fn mac_compact_map_advertises_capability_validates_inputs_and_stays_read_only() {
    use sky_cua_platform::model::{
        COMPACT_MAP_MAX_ELEMENTS_LIMIT, CompactContextUpdate, ControlLayer, MAC_COMPACT_MAP_V1,
        MacCompactMapOptions,
    };

    let backend = WindowBackend::new();
    let daemon = backend.daemon();

    // 1. Health advertises `mac.compact_map.v1` on macOS-capable daemon.
    let ServiceResponse::Health { capabilities, .. } = daemon.handle(ServiceRequest::Health).await
    else {
        panic!("expected Health response");
    };
    assert!(capabilities.iter().any(|cap| cap == MAC_COMPACT_MAP_V1));

    // 2. Non-Mac daemon omits capability and refuses `mac_compact_map`.
    let non_mac_daemon = daemon_with_backend(Box::new(FakeBackend {
        snapshot: snapshot(None, vec![]),
        outcome: success_outcome(),
        presence: None,
        recorded_action: None,
    }));
    let ServiceResponse::Health {
        capabilities: non_mac_caps,
        ..
    } = non_mac_daemon.handle(ServiceRequest::Health).await
    else {
        panic!("expected Health response");
    };
    assert!(!non_mac_caps.iter().any(|cap| cap == MAC_COMPACT_MAP_V1));
    refusal(
        non_mac_daemon
            .handle(ServiceRequest::MacCompactMap {
                context: CuaRequestContext {
                    session_id: "overseer".to_string(),
                    turn_id: "t1".to_string(),
                    appshot_id: None,
                    deadline_ms: None,
                },
                target: None,
                frontmost: true,
                options: MacCompactMapOptions::default(),
            })
            .await,
        "SKY_CUA_TARGET_UNAVAILABLE",
    );

    // 3. Invalid request combinations fail closed before backend dispatch.
    let bad_requests = [
        ServiceRequest::MacCompactMap {
            context: CuaRequestContext {
                session_id: "overseer".to_string(),
                turn_id: "bad-1".to_string(),
                appshot_id: None,
                deadline_ms: None,
            },
            target: None,
            frontmost: false,
            options: MacCompactMapOptions::default(),
        },
        ServiceRequest::MacCompactMap {
            context: CuaRequestContext {
                session_id: "overseer".to_string(),
                turn_id: "bad-2".to_string(),
                appshot_id: None,
                deadline_ms: None,
            },
            target: Some(MacWindowTarget {
                window_id: "34".to_string(),
                pid: 42,
            }),
            frontmost: true,
            options: MacCompactMapOptions::default(),
        },
        ServiceRequest::MacCompactMap {
            context: CuaRequestContext {
                session_id: "overseer".to_string(),
                turn_id: "bad-3".to_string(),
                appshot_id: Some("shot-1".to_string()),
                deadline_ms: None,
            },
            target: None,
            frontmost: true,
            options: MacCompactMapOptions::default(),
        },
        ServiceRequest::MacCompactMap {
            context: CuaRequestContext {
                session_id: "overseer".to_string(),
                turn_id: "bad-4".to_string(),
                appshot_id: None,
                deadline_ms: None,
            },
            target: None,
            frontmost: true,
            options: MacCompactMapOptions {
                max_elements: Some(COMPACT_MAP_MAX_ELEMENTS_LIMIT + 1),
                ..Default::default()
            },
        },
    ];
    for req in bad_requests {
        assert!(!super::super::session_presence::request_should_hold_presence(&req));
        refusal(daemon.handle(req).await, "SKY_CUA_INVALID_ARGUMENT");
    }

    // 4. Valid exact-window and frontmost requests return typed compact maps
    // without touching existing AppShots or holding presence.
    let valid_exact = ServiceRequest::MacCompactMap {
        context: CuaRequestContext {
            session_id: "overseer".to_string(),
            turn_id: "map-1".to_string(),
            appshot_id: None,
            deadline_ms: Some(5_000),
        },
        target: Some(MacWindowTarget {
            window_id: "34".to_string(),
            pid: 42,
        }),
        frontmost: false,
        options: MacCompactMapOptions {
            max_elements: Some(32),
            ..Default::default()
        },
    };
    assert!(valid_exact.is_idempotent());
    assert!(!super::super::session_presence::request_should_hold_presence(&valid_exact));

    let ServiceResponse::MacCompactMap {
        session_id,
        turn_id,
        window,
        update,
        ax_round_trips,
    } = daemon.handle(valid_exact).await
    else {
        panic!("expected MacCompactMap response");
    };
    assert_eq!(session_id, "overseer");
    assert_eq!(turn_id, "map-1");
    assert_eq!(window.window_id, "34");
    assert_eq!(window.pid, 42);
    assert_eq!(ax_round_trips, 4);
    let CompactContextUpdate::Reset(map) = *update else {
        panic!("expected Reset compact map");
    };
    assert!(map.surface_signals.has_active_menu);
    assert_eq!(map.controls[1].layer, ControlLayer::Menu);
    assert_eq!(map.controls[1].label.as_deref(), Some("Delete"));

    std::fs::remove_dir_all(backend.dir).unwrap();
}

#[tokio::test]
async fn mac_menu_reads_only_the_menus_of_an_owned_current_observation() {
    let backend = WindowBackend::new();
    let daemon = backend.daemon();
    let act = observe(&daemon).await;
    let mut frame = json!({
        "type":"mac_menu", "context":act["context"], "window":act["window"],
        "snapshot_id":act["snapshot_id"],
    });
    let read = request(&frame);
    assert!(read.is_idempotent());
    assert!(!super::super::session_presence::request_should_hold_presence(&read));
    let ServiceResponse::MacMenu {
        snapshot_id, menu, ..
    } = daemon.handle(read).await
    else {
        panic!("expected MacMenu response");
    };
    assert_eq!(json!(snapshot_id), act["snapshot_id"]);
    assert_eq!(menu.commands[0].path, ["File", "Export as PDF…"]);
    assert_eq!(backend.writes.load(Ordering::SeqCst), 0);

    // Reading the menus does not use up the observation the press needs.
    let mut press = act.clone();
    press["context"]["turn_id"] = json!("press");
    press["operation"] = json!({"kind":"press_menu","menu_id":menu.menu_id,"command":0});
    assert!(!request(&press).is_idempotent());
    let ServiceResponse::MacAction { outcome, .. } = daemon.handle(request(&press)).await else {
        panic!("expected MacAction response");
    };
    assert!(outcome.success);
    assert_eq!(backend.writes.load(Ordering::SeqCst), 1);

    for (at, value) in [
        ("/context/session_id", json!("theirs")),
        ("/context/appshot_id", json!("other")),
        ("/window/pid", json!(43)),
        ("/snapshot_id", json!("other")),
    ] {
        let mut foreign = frame.clone();
        foreign["context"]["turn_id"] = json!("foreign");
        *foreign.pointer_mut(at).unwrap() = value;
        refusal(daemon.handle(request(&foreign)).await, "SnapshotStale");
    }
    observe(&daemon).await;
    frame["context"]["turn_id"] = json!("late");
    refusal(daemon.handle(request(&frame)).await, "SnapshotStale");

    std::fs::remove_dir_all(backend.dir).unwrap();
}
