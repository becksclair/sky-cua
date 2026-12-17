use std::collections::{BTreeMap, HashMap};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use sky_cua_capture::regions::{Limits, Regions, Request, Revision, Source};
use sky_cua_macos_core::coords::desktop_rect;
use sky_cua_macos_core::display_topology::{
    AttachedSurface, AttachedSurfaceKind, DisplayDescriptor, DisplayIdentity, InvalidationReason,
    ProjectionError, SpaceState, TopologySnapshot, TrackedWindowState,
};
use sky_cua_platform::model::{PixelSize, RectF};
use sky_cua_platform::process::darwin::ProcessGeneration;

use super::*;

#[derive(Debug, Clone)]
struct LiveStreamRecord {
    share_id: ShareId,
    target: CaptureTarget,
    fps: u32,
    generation: u64,
}

/// Deterministic synthetic capture backend recording every stream start/stop,
/// FPS downshift/wake, and per-display frame capture count.
#[derive(Default)]
struct SyntheticBackend {
    next_handle: AtomicU64,
    streams: Mutex<HashMap<StreamHandle, LiveStreamRecord>>,
    captures_by_display: Mutex<BTreeMap<u32, u64>>,
    display_marks: Mutex<HashMap<u32, [u8; 4]>>,
    topology: Mutex<Vec<DisplayDescriptor>>,
    capture_excluded_overlay: Mutex<bool>,
    scanout_overlay_probe: Mutex<Option<ScanoutOverlayProbe>>,
    fail_next_start: Mutex<bool>,
    override_thumb_presented: Mutex<Option<Duration>>,
    override_thumb_generation: Mutex<Option<u64>>,
}

impl SyntheticBackend {
    fn new(displays: Vec<DisplayDescriptor>) -> Self {
        let mut marks = HashMap::new();
        marks.insert(1, [0x20, 0xCC, 0x10, 0xFF]); // distinct green mark on primary
        marks.insert(2, [0xEE, 0x40, 0x10, 0xFF]); // distinct blue/orange mark on left external
        marks.insert(3, [0x10, 0x20, 0xEE, 0xFF]); // distinct red mark on unshared/third output
        marks.insert(77, [0xEE, 0x40, 0x10, 0xFF]); // reconnected left external
        Self {
            next_handle: AtomicU64::new(1),
            streams: Mutex::new(HashMap::new()),
            captures_by_display: Mutex::new(BTreeMap::new()),
            display_marks: Mutex::new(marks),
            topology: Mutex::new(displays),
            capture_excluded_overlay: Mutex::new(true),
            scanout_overlay_probe: Mutex::new(None),
            fail_next_start: Mutex::new(false),
            override_thumb_presented: Mutex::new(None),
            override_thumb_generation: Mutex::new(None),
        }
    }

    fn set_displays(&self, displays: Vec<DisplayDescriptor>) {
        *self.topology.lock().unwrap() = displays;
    }

    fn set_capture_excluded_overlay(&self, excluded: bool) {
        *self.capture_excluded_overlay.lock().unwrap() = excluded;
    }

    fn set_scanout_overlay_probe(&self, probe: Option<ScanoutOverlayProbe>) {
        *self.scanout_overlay_probe.lock().unwrap() = probe;
    }

    fn fail_next_start(&self) {
        *self.fail_next_start.lock().unwrap() = true;
    }

    fn active_streams(&self) -> Vec<LiveStreamRecord> {
        self.streams.lock().unwrap().values().cloned().collect()
    }

    fn record_display_capture(&self, display_id: u32) {
        *self
            .captures_by_display
            .lock()
            .unwrap()
            .entry(display_id)
            .or_insert(0) += 1;
    }
}

impl CaptureStreamBackend for SyntheticBackend {
    fn start_stream(
        &self,
        share_id: ShareId,
        target: CaptureTarget,
        fps: u32,
        generation: u64,
    ) -> Result<StreamHandle, Status> {
        let mut fail = self.fail_next_start.lock().unwrap();
        if *fail {
            *fail = false;
            return Err(Status::Lost);
        }
        drop(fail);
        let handle = StreamHandle(self.next_handle.fetch_add(1, Ordering::Relaxed));
        self.streams.lock().unwrap().insert(
            handle,
            LiveStreamRecord {
                share_id,
                target,
                fps,
                generation,
            },
        );
        Ok(handle)
    }

    fn set_stream_fps(&self, handle: StreamHandle, fps: u32) -> Result<(), Status> {
        let mut streams = self.streams.lock().unwrap();
        let entry = streams.get_mut(&handle).ok_or(Status::Lost)?;
        entry.fps = fps;
        Ok(())
    }

    fn set_stream_generation(&self, handle: StreamHandle, generation: u64) -> Result<(), Status> {
        let mut streams = self.streams.lock().unwrap();
        let entry = streams.get_mut(&handle).ok_or(Status::Lost)?;
        entry.generation = generation;
        Ok(())
    }

    fn stop_stream(&self, handle: StreamHandle) {
        self.streams.lock().unwrap().remove(&handle);
    }

    fn grab_secondary_thumbnail_frame(
        &self,
        display_id: u32,
        _identity: &DisplayIdentity,
        generation: u64,
        now: Duration,
    ) -> Result<RawBgraFrame, Status> {
        self.record_display_capture(display_id);
        let display = self
            .topology
            .lock()
            .unwrap()
            .iter()
            .find(|d| d.identity.cg_display_id == display_id)
            .cloned()
            .ok_or(Status::Lost)?;
        let mark = self
            .display_marks
            .lock()
            .unwrap()
            .get(&display_id)
            .copied()
            .unwrap_or([128, 128, 128, 255]);
        let width = 320;
        let height = 200;
        let bgra = solid_bgra_with_mark(width, height, [40, 40, 40, 255], mark);
        let presented = self.override_thumb_presented.lock().unwrap().unwrap_or(now);
        let frame_gen = self
            .override_thumb_generation
            .lock()
            .unwrap()
            .unwrap_or(generation);
        Ok(RawBgraFrame {
            generation: frame_gen,
            display_id,
            window_id: None,
            owner: None,
            presented,
            logical_rect: display.logical_rect,
            scale: display.backing_scale,
            width,
            height,
            bgra,
            capture_excluded_overlay: *self.capture_excluded_overlay.lock().unwrap(),
            scanout_overlay_probe: *self.scanout_overlay_probe.lock().unwrap(),
        })
    }

    fn active_stream_count(&self) -> usize {
        self.streams.lock().unwrap().len()
    }

    fn captured_frames_by_display(&self) -> BTreeMap<u32, u64> {
        self.captures_by_display.lock().unwrap().clone()
    }
}

/// Deterministic scene hit tester and action counters for target, sibling,
/// cover, sheet, and per-display actions.
#[derive(Default)]
struct SyntheticScene {
    result: Mutex<HitTestResult>,
    counters: Mutex<HashMap<&'static str, u64>>,
}

impl SyntheticScene {
    fn with_hit(result: HitTestResult) -> Self {
        Self {
            result: Mutex::new(result),
            counters: Mutex::new(HashMap::new()),
        }
    }

    fn set_hit(&self, result: HitTestResult) {
        *self.result.lock().unwrap() = result;
    }

    fn dispatch_if_valid(
        &self,
        router: &PreviewRouter<SyntheticBackend>,
        ticket: &ObservationTicket,
        point: (f64, f64),
        now: Duration,
        counter_name: &'static str,
    ) -> Result<ValidatedDispatch, DispatchRefusal> {
        let validated = router.validate_dispatch(ticket, point, self, now)?;
        *self
            .counters
            .lock()
            .unwrap()
            .entry(counter_name)
            .or_insert(0) += 1;
        Ok(validated)
    }

    fn count(&self, name: &'static str) -> u64 {
        *self.counters.lock().unwrap().get(name).unwrap_or(&0)
    }
}

impl TargetHitTester for SyntheticScene {
    fn hit_test(&self, _desktop_point: (f64, f64)) -> HitTestResult {
        self.result.lock().unwrap().clone()
    }
}

fn at(ms: u64) -> Duration {
    Duration::from_millis(ms)
}

fn owner(pid: u32) -> ProcessGeneration {
    ProcessGeneration {
        pid,
        started_at_micros: 1_000_000 + u64::from(pid),
    }
}

fn primary_2x_display() -> DisplayDescriptor {
    DisplayDescriptor {
        identity: DisplayIdentity {
            cg_display_id: 1,
            uuid: Some("AAAA-1111-PRIMARY".into()),
            vendor: 0x0610,
            model: 0xA032,
            serial: 0,
            unit: 0,
            builtin: true,
        },
        index: 0,
        name: Some("Built-in Display".into()),
        primary: true,
        logical_rect: desktop_rect(0.0, 0.0, 1440.0, 900.0),
        pixel_size: PixelSize {
            width: 2880,
            height: 1800,
        },
        backing_scale: 2.0,
        rotation_degrees: 0.0,
        mode_id: 100,
        refresh_hz: 120.0,
        online: true,
        active: true,
        asleep: false,
        mirrored_of: None,
    }
}

fn left_1x_display(cg_id: u32) -> DisplayDescriptor {
    DisplayDescriptor {
        identity: DisplayIdentity {
            cg_display_id: cg_id,
            uuid: Some("BBBB-2222-EXTERNAL-LEFT".into()),
            vendor: 0x10AC,
            model: 0xD0B1,
            serial: 424_242,
            unit: 1,
            builtin: false,
        },
        index: 1,
        name: Some("External 1x Left".into()),
        primary: false,
        logical_rect: desktop_rect(-1920.0, 0.0, 1920.0, 1080.0),
        pixel_size: PixelSize {
            width: 1920,
            height: 1080,
        },
        backing_scale: 1.0,
        rotation_degrees: 0.0,
        mode_id: 200,
        refresh_hz: 60.0,
        online: true,
        active: true,
        asleep: false,
        mirrored_of: None,
    }
}

fn right_unshared_display() -> DisplayDescriptor {
    DisplayDescriptor {
        identity: DisplayIdentity {
            cg_display_id: 3,
            uuid: Some("CCCC-3333-EXTERNAL-RIGHT".into()),
            vendor: 0x1E6D,
            model: 0x5B11,
            serial: 777_888,
            unit: 2,
            builtin: false,
        },
        index: 2,
        name: Some("Unshared External Right".into()),
        primary: false,
        logical_rect: desktop_rect(1440.0, 0.0, 1920.0, 1080.0),
        pixel_size: PixelSize {
            width: 1920,
            height: 1080,
        },
        backing_scale: 1.0,
        rotation_degrees: 0.0,
        mode_id: 300,
        refresh_hz: 60.0,
        online: true,
        active: true,
        asleep: false,
        mirrored_of: None,
    }
}

fn dual_topology() -> TopologySnapshot {
    TopologySnapshot {
        displays: vec![primary_2x_display(), left_1x_display(2)],
        space: SpaceState {
            space_generation: 1,
            separate_spaces: false,
            active_space_by_display: BTreeMap::from([(1, 10), (2, 20)]),
        },
        session_locked: false,
        consent_generation: 1,
    }
}

fn window_state(owner: ProcessGeneration, window_id: u32, frame: RectF) -> TrackedWindowState {
    TrackedWindowState {
        owner_pid: owner.pid,
        owner_started_at_micros: owner.started_at_micros,
        window_id,
        frame,
        on_screen: true,
        space_id: Some(10),
        attached_surfaces: vec![],
        visible_display_hint: None,
    }
}

fn solid_bgra_with_mark(width: u32, height: u32, bg: [u8; 4], mark: [u8; 4]) -> Arc<[u8]> {
    let mut data = vec![0u8; width as usize * height as usize * 4];
    for y in 0..height {
        for x in 0..width {
            let offset = (y as usize * width as usize + x as usize) * 4;
            let pixel = if (16..48).contains(&x) && (16..48).contains(&y) {
                mark
            } else {
                bg
            };
            data[offset..offset + 4].copy_from_slice(&pixel);
        }
    }
    Arc::from(data)
}

fn window_frame(
    generation: u64,
    display_id: u32,
    win: &TrackedWindowState,
    scale: f64,
    presented: Duration,
    mark: [u8; 4],
) -> RawBgraFrame {
    let width = (win.frame.width * scale).round() as u32;
    let height = (win.frame.height * scale).round() as u32;
    RawBgraFrame {
        generation,
        display_id,
        window_id: Some(win.window_id),
        owner: Some(ProcessGeneration {
            pid: win.owner_pid,
            started_at_micros: win.owner_started_at_micros,
        }),
        presented,
        logical_rect: win.frame.clone(),
        scale,
        width,
        height,
        bgra: solid_bgra_with_mark(width, height, [180, 180, 180, 255], mark),
        capture_excluded_overlay: true,
        scanout_overlay_probe: None,
    }
}

#[test]
fn matrix_mixed_scale_swap_primary_reversed_travel_and_boundary_spanning() {
    let mut topo = dual_topology();
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        ScopeBudget::default(),
        SecondaryLocatorBudget::default(),
    );
    let consumer = Arc::new(FakeGenerationConsumer::new(router.generation()));
    router.register_consumer(Arc::clone(&consumer) as Arc<dyn GenerationConsumer>);

    let app = owner(42);
    let win_on_primary = window_state(app, 100, desktop_rect(100.0, 100.0, 400.0, 300.0));
    let share_id = router
        .authorize_window_share(app, win_on_primary.clone(), true, at(10))
        .unwrap();
    assert_eq!(backend.active_stream_count(), 1);
    let active_rec = &backend.active_streams()[0];
    assert_eq!(active_rec.share_id, share_id);
    assert_eq!(active_rec.generation, router.generation());
    assert!(matches!(
        active_rec.target,
        CaptureTarget::Window { window_id: 100, .. }
    ));

    let scene = SyntheticScene::with_hit(HitTestResult::MatchedWindow {
        display_id: 1,
        owner: app,
        window_id: 100,
    });
    let ticket_primary = router
        .issue_full_resolution_observation(share_id, at(20))
        .unwrap();
    consumer.record_held_observation(ticket_primary.generation);
    assert!(consumer.accepts_observation(ticket_primary.generation));
    let ok = scene
        .dispatch_if_valid(&router, &ticket_primary, (200.0, 200.0), at(30), "target")
        .unwrap();
    assert_eq!(ok.display_id, 1);
    assert_eq!(ok.desktop_point, (200.0, 200.0));
    assert_eq!(scene.count("target"), 1);

    // 1. Move window to straddle the boundary between 1x left (-1920..0) and 2x primary (0..1440).
    let win_spanning = window_state(app, 100, desktop_rect(-200.0, 100.0, 400.0, 300.0));
    let event = router
        .reconcile(topo.clone(), std::slice::from_ref(&win_spanning), at(40))
        .expect("boundary span must publish new generation");
    assert!(
        event
            .reasons
            .contains(&InvalidationReason::WindowFrameChanged)
    );
    assert!(
        event
            .reasons
            .contains(&InvalidationReason::WindowSpanChanged)
    );
    assert!(!consumer.accepts_observation(ticket_primary.generation));

    // Old ticket is refused; counter unchanged.
    assert!(matches!(
        scene.dispatch_if_valid(&router, &ticket_primary, (200.0, 200.0), at(45), "target"),
        Err(DispatchRefusal::StaleGeneration { .. })
    ));
    assert_eq!(scene.count("target"), 1);

    // Window-only share stays strictly window-only across the boundary!
    assert_eq!(backend.active_stream_count(), 1);
    let active_rec = &backend.active_streams()[0];
    assert_eq!(active_rec.share_id, share_id);
    assert!(matches!(
        active_rec.target,
        CaptureTarget::Window { window_id: 100, .. }
    ));
    let boundary = router.share_boundary(share_id).unwrap();
    assert!(boundary.straddles_boundary);
    assert_eq!(boundary.slices.len(), 2);

    // Fresh observation dispatches cleanly on the negative-origin left side.
    let ticket_span = router
        .issue_full_resolution_observation(share_id, at(50))
        .unwrap();
    scene.set_hit(HitTestResult::MatchedWindow {
        display_id: 2,
        owner: app,
        window_id: 100,
    });
    let left_click = scene
        .dispatch_if_valid(&router, &ticket_span, (50.0, 100.0), at(60), "target")
        .unwrap();
    assert_eq!(left_click.display_id, 2);
    assert!(left_click.desktop_point.0 < 0.0);
    assert_eq!(scene.count("target"), 2);

    // Under separate Spaces with visible_display_hint = Some(1), the clipped
    // negative-x left side is refused while the visible right side succeeds.
    topo.space.separate_spaces = true;
    let mut win_sep = win_spanning.clone();
    win_sep.visible_display_hint = Some(1);
    let _ = router
        .reconcile(topo.clone(), std::slice::from_ref(&win_sep), at(70))
        .unwrap();
    let ticket_sep = router
        .issue_full_resolution_observation(share_id, at(75))
        .unwrap();
    assert_eq!(
        scene.dispatch_if_valid(&router, &ticket_sep, (50.0, 100.0), at(80), "target"),
        Err(DispatchRefusal::OutOfBoundsOrClipped(
            ProjectionError::ClippedBySeparateSpaces { display_id: 2 }
        ))
    );
    scene.set_hit(HitTestResult::MatchedWindow {
        display_id: 1,
        owner: app,
        window_id: 100,
    });
    let right_click = scene
        .dispatch_if_valid(&router, &ticket_sep, (600.0, 100.0), at(85), "target")
        .unwrap();
    assert_eq!(right_click.display_id, 1);
    assert_eq!(scene.count("target"), 3);

    // 2. Travel fully onto the 1x left display (negative origin) then reverse
    // back onto primary.
    topo.space.separate_spaces = false;
    let win_left = window_state(app, 100, desktop_rect(-1200.0, 200.0, 400.0, 300.0));
    let ev_left = router
        .reconcile(topo.clone(), std::slice::from_ref(&win_left), at(100))
        .unwrap();
    assert!(
        ev_left
            .reasons
            .contains(&InvalidationReason::WindowMovedAcrossDisplay)
    );
    assert!(matches!(
        scene.dispatch_if_valid(&router, &ticket_sep, (600.0, 100.0), at(105), "target"),
        Err(DispatchRefusal::StaleGeneration { .. })
    ));
    let ticket_left = router
        .issue_full_resolution_observation(share_id, at(110))
        .unwrap();
    scene.set_hit(HitTestResult::MatchedWindow {
        display_id: 2,
        owner: app,
        window_id: 100,
    });
    let click_left = scene
        .dispatch_if_valid(&router, &ticket_left, (100.0, 100.0), at(115), "target")
        .unwrap();
    assert_eq!(click_left.display_id, 2);
    assert_eq!(click_left.desktop_point, (-1100.0, 300.0));
    assert_eq!(scene.count("target"), 4);

    // Reverse travel back to primary.
    let ev_back = router
        .reconcile(topo.clone(), std::slice::from_ref(&win_on_primary), at(120))
        .unwrap();
    assert!(
        ev_back
            .reasons
            .contains(&InvalidationReason::WindowMovedAcrossDisplay)
    );
    assert!(matches!(
        scene.dispatch_if_valid(&router, &ticket_left, (100.0, 100.0), at(125), "target"),
        Err(DispatchRefusal::StaleGeneration { .. })
    ));

    // 3. Swap primary: external 1x becomes primary (0,0), built-in 2x moves right (1920,0).
    let mut swapped = topo.clone();
    swapped.displays[0].primary = false;
    swapped.displays[0].logical_rect = desktop_rect(1920.0, 0.0, 1440.0, 900.0);
    swapped.displays[1].primary = true;
    swapped.displays[1].logical_rect = desktop_rect(0.0, 0.0, 1920.0, 1080.0);
    backend.set_displays(swapped.displays.clone());
    let win_on_swapped_builtin = window_state(app, 100, desktop_rect(2020.0, 100.0, 400.0, 300.0));
    let ev_swap = router
        .reconcile(
            swapped,
            std::slice::from_ref(&win_on_swapped_builtin),
            at(140),
        )
        .unwrap();
    assert!(
        ev_swap
            .reasons
            .contains(&InvalidationReason::PrimaryDisplayChanged)
    );
    assert!(
        ev_swap
            .reasons
            .contains(&InvalidationReason::DisplayOriginChanged)
    );
    let ticket_swapped = router
        .issue_full_resolution_observation(share_id, at(150))
        .unwrap();
    scene.set_hit(HitTestResult::MatchedWindow {
        display_id: 1,
        owner: app,
        window_id: 100,
    });
    let click_swapped = scene
        .dispatch_if_valid(&router, &ticket_swapped, (200.0, 200.0), at(155), "target")
        .unwrap();
    assert_eq!(click_swapped.display_id, 1);
    assert_eq!(click_swapped.desktop_point, (2120.0, 200.0));
    assert_eq!(scene.count("target"), 5);
}

#[test]
fn matrix_resolution_rotation_single_display_fallback_and_reconnect_identity() {
    let topo = dual_topology();
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        ScopeBudget::default(),
        SecondaryLocatorBudget::default(),
    );
    let consumer = Arc::new(FakeGenerationConsumer::new(router.generation()));
    router.register_consumer(Arc::clone(&consumer) as Arc<dyn GenerationConsumer>);

    let primary_share = router
        .authorize_display_share(topo.displays[0].identity.clone(), true, at(10))
        .unwrap();
    let external_share = router
        .authorize_display_share(topo.displays[1].identity.clone(), false, at(15))
        .unwrap();
    let scene = SyntheticScene::with_hit(HitTestResult::MatchedDisplay { display_id: 1 });
    let old_ticket = router
        .issue_full_resolution_observation(primary_share, at(20))
        .unwrap();

    // Resolution/mode + rotation change.
    let mut changed = topo.clone();
    changed.displays[0].backing_scale = 1.0;
    changed.displays[0].pixel_size = PixelSize {
        width: 1440,
        height: 900,
    };
    changed.displays[0].mode_id = 101;
    changed.displays[1].rotation_degrees = 90.0;
    backend.set_displays(changed.displays.clone());
    let ev = router.reconcile(changed.clone(), &[], at(30)).unwrap();
    assert!(
        ev.reasons
            .contains(&InvalidationReason::DisplayModeOrScaleChanged)
    );
    assert!(
        ev.reasons
            .contains(&InvalidationReason::DisplayRotationChanged)
    );
    assert!(matches!(
        scene.dispatch_if_valid(&router, &old_ticket, (100.0, 100.0), at(35), "primary"),
        Err(DispatchRefusal::StaleGeneration { .. })
    ));
    let fresh_ticket = router
        .issue_full_resolution_observation(primary_share, at(40))
        .unwrap();
    assert!(
        scene
            .dispatch_if_valid(&router, &fresh_ticket, (100.0, 100.0), at(45), "primary")
            .is_ok()
    );
    assert_eq!(scene.count("primary"), 1);

    // Reconnect same physical external display under a NEW CGDirectDisplayID (2 -> 77).
    let mut reconnected = changed.clone();
    reconnected.displays[1] = left_1x_display(77);
    reconnected.displays[1].rotation_degrees = 90.0;
    backend.set_displays(reconnected.displays.clone());
    let ev_reconnect = router.reconcile(reconnected.clone(), &[], at(60)).unwrap();
    assert!(
        ev_reconnect
            .reasons
            .contains(&InvalidationReason::DisplayReconnected)
    );
    assert!(router.share_is_live(external_share));
    // Reconnected external can still provide an on-demand locator thumbnail.
    let thumb = router
        .request_secondary_thumbnail(external_share, at(600))
        .unwrap();
    assert_eq!(thumb.display_id, 77);
    assert_eq!(router.active_target(), Some(primary_share));

    // Single-display fallback: external disconnects completely.
    let mut single = reconnected.clone();
    single.displays.retain(|d| d.identity.builtin);
    backend.set_displays(single.displays.clone());
    let ev_single = router.reconcile(single.clone(), &[], at(700)).unwrap();
    assert!(
        ev_single
            .reasons
            .contains(&InvalidationReason::DisplayRemoved)
    );
    assert!(!router.share_is_live(external_share));
    assert!(router.share_is_live(primary_share));
    assert_eq!(backend.active_stream_count(), 1);

    // Impostor / unserialized display attaches at the SAME list index,
    // resolution, and name: must be rejected and never inherit authority.
    let unserialized_impostor = DisplayDescriptor {
        identity: DisplayIdentity {
            cg_display_id: 77,
            uuid: None,
            vendor: 0x10AC,
            model: 0xD0B1,
            serial: 0,
            unit: 1,
            builtin: false,
        },
        index: 1,
        name: Some("External 1x Left".into()),
        primary: false,
        logical_rect: desktop_rect(-1920.0, 0.0, 1920.0, 1080.0),
        pixel_size: PixelSize {
            width: 1920,
            height: 1080,
        },
        backing_scale: 1.0,
        rotation_degrees: 0.0,
        mode_id: 200,
        refresh_hz: 60.0,
        online: true,
        active: true,
        asleep: false,
        mirrored_of: None,
    };
    let mut with_impostor = single.clone();
    with_impostor.displays.push(unserialized_impostor.clone());
    backend.set_displays(with_impostor.displays.clone());
    let _ = router.reconcile(with_impostor, &[], at(800)).unwrap();
    assert_eq!(
        router.authorize_display_share(unserialized_impostor.identity, false, at(810)),
        Err(RoutingError::UnverifiableDisplayIdentity)
    );
    assert!(!router.share_is_live(external_share));
}

#[test]
fn matrix_space_move_lock_wake_and_queued_encode_purge() {
    let topo = dual_topology();
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        ScopeBudget::default(),
        SecondaryLocatorBudget::default(),
    );
    let consumer = Arc::new(FakeGenerationConsumer::new(router.generation()));
    router.register_consumer(Arc::clone(&consumer) as Arc<dyn GenerationConsumer>);

    let primary_share = router
        .authorize_display_share(topo.displays[0].identity.clone(), true, at(10))
        .unwrap();
    let secondary_share = router
        .authorize_display_share(topo.displays[1].identity.clone(), false, at(15))
        .unwrap();

    // Populate primary buffer, Regions baseline, secondary thumbnail, and a queued encode.
    let f1 = RawBgraFrame {
        generation: router.generation(),
        display_id: 1,
        window_id: None,
        owner: None,
        presented: at(20),
        logical_rect: topo.displays[0].logical_rect.clone(),
        scale: 2.0,
        width: 320,
        height: 200,
        bgra: solid_bgra_with_mark(320, 200, [100, 100, 100, 255], [0, 255, 0, 255]),
        capture_excluded_overlay: true,
        scanout_overlay_probe: None,
    };
    router.ingest_frame(primary_share, f1, at(25)).unwrap();
    let _ = router
        .poll_primary_update(primary_share, Request::Composite(None), at(30))
        .unwrap();
    let _ = router
        .request_secondary_thumbnail(secondary_share, at(35))
        .unwrap();
    let encode_guard = router.begin_queued_encode(primary_share).unwrap();
    assert!(encode_guard.is_live());
    assert!(router.metrics().retained_bytes > 0);
    assert_eq!(router.metrics().queued_encodes, 1);

    let pre_lock_ticket = router
        .issue_full_resolution_observation(primary_share, at(40))
        .unwrap();
    let scene = SyntheticScene::with_hit(HitTestResult::MatchedDisplay { display_id: 1 });

    // Lock screen: immediately stops all streams and purges buffers, crops,
    // thumbnails, and queued encodes.
    let mut locked = topo.clone();
    locked.session_locked = true;
    let ev_lock = router.reconcile(locked.clone(), &[], at(50)).unwrap();
    assert!(ev_lock.reasons.contains(&InvalidationReason::SessionLocked));
    assert!(ev_lock.purged_buffers >= 2);
    assert_eq!(ev_lock.cancelled_encodes, 1);
    assert!(!encode_guard.is_live());
    assert_eq!(
        router.finish_queued_encode(encode_guard),
        Err(RoutingError::Invalidated)
    );
    let m = router.metrics();
    assert_eq!(m.active_streams, 0);
    assert_eq!(m.retained_bytes, 0);
    assert_eq!(m.queued_encodes, 0);
    assert_eq!(
        scene.dispatch_if_valid(&router, &pre_lock_ticket, (100.0, 100.0), at(55), "primary"),
        Err(DispatchRefusal::SessionLocked)
    );

    // Unlock without explicit revalidation: still refuses capture and dispatch.
    let mut unlocked = locked.clone();
    unlocked.session_locked = false;
    let ev_unlock = router.reconcile(unlocked.clone(), &[], at(100)).unwrap();
    assert!(
        ev_unlock
            .reasons
            .contains(&InvalidationReason::SessionUnlockedNeedsRevalidation)
    );
    assert_eq!(backend.active_stream_count(), 0);
    assert_eq!(
        router.request_secondary_thumbnail(secondary_share, at(700)),
        Err(RoutingError::RevalidationRequired)
    );
    assert_eq!(
        scene.dispatch_if_valid(
            &router,
            &pre_lock_ticket,
            (100.0, 100.0),
            at(105),
            "primary"
        ),
        Err(DispatchRefusal::RevalidationRequired)
    );

    // Explicit wake revalidation restarts only the active target and bumps generation.
    let _ev_reval = router
        .revalidate_after_wake(unlocked.clone(), &[], at(110))
        .unwrap();
    assert_eq!(backend.active_stream_count(), 1);
    assert!(matches!(
        scene.dispatch_if_valid(
            &router,
            &pre_lock_ticket,
            (100.0, 100.0),
            at(115),
            "primary"
        ),
        Err(DispatchRefusal::StaleGeneration { .. })
    ));
    let fresh_after_wake = router
        .issue_full_resolution_observation(primary_share, at(120))
        .unwrap();
    assert!(
        scene
            .dispatch_if_valid(
                &router,
                &fresh_after_wake,
                (100.0, 100.0),
                at(125),
                "primary"
            )
            .is_ok()
    );
    assert_eq!(scene.count("primary"), 1);

    // Space move invalidates active observation and off-Space window.
    let mut moved_space = unlocked.clone();
    moved_space.space.space_generation = 2;
    moved_space.space.active_space_by_display.insert(1, 99);
    let ev_space = router.reconcile(moved_space, &[], at(140)).unwrap();
    assert!(
        ev_space
            .reasons
            .contains(&InvalidationReason::ActiveSpaceChanged)
    );
    assert!(matches!(
        scene.dispatch_if_valid(
            &router,
            &fresh_after_wake,
            (100.0, 100.0),
            at(145),
            "primary"
        ),
        Err(DispatchRefusal::StaleGeneration { .. })
    ));
}

#[test]
fn matrix_revoke_one_share_while_another_remains_live_and_no_orphan_streams() {
    let topo = dual_topology();
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        ScopeBudget::default(),
        SecondaryLocatorBudget::default(),
    );

    let share_a = router
        .authorize_display_share(topo.displays[0].identity.clone(), true, at(10))
        .unwrap();
    let share_b = router
        .authorize_display_share(topo.displays[1].identity.clone(), false, at(15))
        .unwrap();
    let guard_a = router.begin_queued_encode(share_a).unwrap();

    // Revoke share A while share B remains live.
    let ev = router.revoke_share(share_a, at(50)).unwrap();
    assert_eq!(ev.reasons, vec![InvalidationReason::ShareRevoked]);
    assert_eq!(ev.affected_shares, vec![share_a]);
    assert_eq!(ev.cancelled_encodes, 1);
    assert!(!guard_a.is_live());
    assert!(!router.share_is_live(share_a));
    assert!(router.share_is_live(share_b));
    assert_eq!(backend.active_stream_count(), 0);

    // Share B can still produce a secondary locator thumbnail or be explicitly promoted.
    let thumb_b = router.request_secondary_thumbnail(share_b, at(60)).unwrap();
    assert_eq!(thumb_b.display_id, 2);
    assert_eq!(router.active_target(), None);

    router.switch_active_target(share_b, at(70)).unwrap();
    assert_eq!(router.active_target(), Some(share_b));
    assert_eq!(backend.active_stream_count(), 1);

    // Stop all leaves zero orphan streams and zero retained bytes.
    let _ = router.stop_all(at(80));
    let m = router.metrics();
    assert_eq!(m.active_streams, 0);
    assert_eq!(m.retained_bytes, 0);
    assert_eq!(m.queued_encodes, 0);
}

#[test]
fn matrix_cover_sibling_sheet_distinct_marks_overlay_contract_and_unshared_display() {
    let mut topo = dual_topology();
    topo.displays.push(right_unshared_display());
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        ScopeBudget::default(),
        SecondaryLocatorBudget::default(),
    );

    let app = owner(55);
    let win = window_state(app, 200, desktop_rect(100.0, 100.0, 320.0, 200.0));
    let win_share = router
        .authorize_window_share(app, win.clone(), true, at(10))
        .unwrap();
    let left_share = router
        .authorize_display_share(topo.displays[1].identity.clone(), false, at(15))
        .unwrap();

    // Unshared display 3: zero capture or action may ever begin on it.
    assert_eq!(
        router.request_thumbnail_for_display_id(3, at(20)),
        Err(RoutingError::UnsharedDisplay(3))
    );
    assert_eq!(backend.captured_frames_by_display().get(&3), None);

    // Distinct marks per output & no cross-display pixel leak:
    // A frame from another window or display is rejected for win_share.
    let foreign_display_frame = RawBgraFrame {
        generation: router.generation(),
        display_id: 2,
        window_id: None,
        owner: None,
        presented: at(25),
        logical_rect: topo.displays[1].logical_rect.clone(),
        scale: 1.0,
        width: 320,
        height: 200,
        bgra: solid_bgra_with_mark(320, 200, [50, 50, 50, 255], [0xEE, 0x40, 0x10, 255]),
        capture_excluded_overlay: true,
        scanout_overlay_probe: None,
    };
    assert_eq!(
        router.ingest_frame(win_share, foreign_display_frame, at(30)),
        Err(RoutingError::SourceMismatch)
    );

    // Valid window frame carries distinct green mark and #132/#41 contract:
    // window capture NEVER proves scanout overlay absence.
    let own_frame = window_frame(
        router.generation(),
        1,
        &win,
        1.0,
        at(30),
        [0x20, 0xCC, 0x10, 0xFF],
    );
    router.ingest_frame(win_share, own_frame, at(35)).unwrap();
    let routed = router
        .poll_primary_update(win_share, Request::Composite(None), at(40))
        .unwrap();
    assert_eq!(
        routed.overlay,
        OverlayObservationState::UnknownFromWindowCapture
    );
    assert!(!routed.overlay.proves_scanout_absence());
    assert_eq!(routed.authority, PreviewAuthority::ReadOnlyPrimary);

    // Decode encoded primary image and confirm distinct green mark (no leak
    // from external display's blue/orange mark).
    let primary_img = image::load_from_memory(&routed.update.images()[0].bytes)
        .unwrap()
        .to_rgb8();
    let p_mark = primary_img.get_pixel(32, 32);
    assert!(
        p_mark[1] > 160 && p_mark[0] < 60 && p_mark[2] < 60,
        "primary mark {p_mark:?}"
    );

    // Secondary thumbnail on explicitly shared Display 2 carries #132 contract
    // (capture-excluded display also cannot prove scanout overlay absence),
    // never switches active_target, and is refused for dispatch live AND expired.
    let thumb = router
        .request_secondary_thumbnail(left_share, at(50))
        .unwrap();
    assert_eq!(router.active_target(), Some(win_share));
    assert_eq!(thumb.authority, PreviewAuthority::LocatorOnly);
    assert!(thumb.region.whole.0 <= 320 && thumb.region.whole.1 <= 200);
    assert_eq!(
        thumb.overlay,
        OverlayObservationState::UnknownFromCaptureExcludedDisplay
    );
    assert!(!thumb.overlay.proves_scanout_absence());
    assert!(thumb.is_usable(router.generation(), at(100)));

    // Decode secondary thumbnail WebP and confirm Display 2's distinct mark
    // (BGRA [0xEE, 0x40, 0x10, 0xFF] -> RGB [0x10, 0x40, 0xEE] blue-dominant).
    let thumb_img = image::load_from_memory(&thumb.region.bytes)
        .unwrap()
        .to_rgb8();
    let s_mark = thumb_img.get_pixel(32, 32);
    assert!(
        s_mark[2] > 170 && s_mark[0] < 60,
        "secondary mark {s_mark:?}"
    );

    // Rapid second request is rate-limited.
    assert!(matches!(
        router.request_secondary_thumbnail(left_share, at(100)),
        Err(RoutingError::RateLimited { .. })
    ));

    // Without an explicit #41 scanout probe, even capture_excluded_overlay=false
    // CANNOT prove scanout overlay absence.
    backend.set_capture_excluded_overlay(false);
    let thumb_unprobed = router
        .request_secondary_thumbnail(left_share, at(600))
        .unwrap();
    assert_eq!(
        thumb_unprobed.overlay,
        OverlayObservationState::UnknownFromDisplayCapture
    );
    assert!(!thumb_unprobed.overlay.proves_scanout_absence());

    // An explicit #41 scanout probe reporting visible_in_scanout=true still
    // does not prove absence.
    backend.set_scanout_overlay_probe(Some(ScanoutOverlayProbe {
        visible_in_scanout: true,
        capture_excluded: true,
    }));
    let thumb_probed_present = router
        .request_secondary_thumbnail(left_share, at(1200))
        .unwrap();
    assert_eq!(
        thumb_probed_present.overlay,
        OverlayObservationState::IndependentlyObserved {
            visible_in_scanout: true,
            capture_excluded: true,
        }
    );
    assert!(!thumb_probed_present.overlay.proves_scanout_absence());

    // Only an explicit #41 scanout probe confirming visible_in_scanout=false
    // establishes scanout absence.
    backend.set_scanout_overlay_probe(Some(ScanoutOverlayProbe {
        visible_in_scanout: false,
        capture_excluded: false,
    }));
    let thumb_probed_absent = router
        .request_secondary_thumbnail(left_share, at(1800))
        .unwrap();
    assert!(thumb_probed_absent.overlay.proves_scanout_absence());
    backend.set_scanout_overlay_probe(None);
    backend.set_capture_excluded_overlay(true);

    let scene = SyntheticScene::with_hit(HitTestResult::MatchedDisplay { display_id: 2 });
    let thumb_ticket = ObservationTicket::from_secondary_thumbnail(&thumb, topo.consent_generation);
    assert_eq!(
        scene.dispatch_if_valid(&router, &thumb_ticket, (10.0, 10.0), at(100), "left"),
        Err(DispatchRefusal::SecondaryThumbnailRequiresFreshObservation)
    );
    // Once expired past TTL (1500 ms), refused as ExpiredSecondaryThumbnail.
    assert!(!thumb.is_usable(router.generation(), at(1600)));
    assert_eq!(
        scene.dispatch_if_valid(&router, &thumb_ticket, (10.0, 10.0), at(1600), "left"),
        Err(DispatchRefusal::ExpiredSecondaryThumbnail)
    );
    assert_eq!(scene.count("left"), 0);

    // Stale small-image coordinate or preview update ticket is refused.
    let mut small_ticket = router
        .issue_full_resolution_observation(win_share, at(100))
        .unwrap();
    small_ticket.is_small_image = true;
    assert_eq!(
        scene.dispatch_if_valid(&router, &small_ticket, (10.0, 10.0), at(110), "target"),
        Err(DispatchRefusal::SmallImageNotDispatchable)
    );
    let mut preview_ticket = router
        .issue_full_resolution_observation(win_share, at(100))
        .unwrap();
    preview_ticket.view_kind = ViewKind::PreviewStreamUpdate;
    assert_eq!(
        scene.dispatch_if_valid(&router, &preview_ticket, (10.0, 10.0), at(110), "target"),
        Err(DispatchRefusal::PreviewNotDispatchable)
    );

    // Cover, sibling, and sheet refusal checks on a fresh full-res observation.
    let full_ticket = router
        .issue_full_resolution_observation(win_share, at(100))
        .unwrap();
    scene.set_hit(HitTestResult::OccludedByCover {
        cover_window_id: 901,
        display_id: 1,
    });
    assert_eq!(
        scene.dispatch_if_valid(&router, &full_ticket, (50.0, 50.0), at(110), "target"),
        Err(DispatchRefusal::OccludedByCover {
            cover_window_id: 901
        })
    );
    scene.set_hit(HitTestResult::WrongTargetWindow {
        hit_window_id: 201,
        display_id: 1,
    });
    assert_eq!(
        scene.dispatch_if_valid(&router, &full_ticket, (50.0, 50.0), at(115), "target"),
        Err(DispatchRefusal::WrongTargetWindow { hit_window_id: 201 })
    );
    scene.set_hit(HitTestResult::BlockedBySheet {
        sheet_window_id: 202,
        display_id: 1,
    });
    assert_eq!(
        scene.dispatch_if_valid(&router, &full_ticket, (50.0, 50.0), at(120), "target"),
        Err(DispatchRefusal::BlockedBySheet {
            sheet_window_id: 202
        })
    );
    assert_eq!(scene.count("target"), 0);

    // Opening an attached sheet during reconciliation immediately invalidates
    // and purges the window share.
    let mut with_sheet = win.clone();
    with_sheet.attached_surfaces.push(AttachedSurface {
        window_id: 202,
        frame: desktop_rect(120.0, 120.0, 200.0, 120.0),
        kind: AttachedSurfaceKind::Sheet,
    });
    let ev_sheet = router
        .reconcile(topo, std::slice::from_ref(&with_sheet), at(130))
        .unwrap();
    assert!(
        ev_sheet
            .reasons
            .contains(&InvalidationReason::AttachedSurfaceChanged)
    );
    assert!(!router.share_is_live(win_share));
    assert_eq!(backend.active_stream_count(), 0);
}

#[test]
fn idle_downshift_wake_latency_and_idle_expiry() {
    let topo = dual_topology();
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let budget = ScopeBudget {
        active_max_fps: 30,
        idle_fps: 2,
        idle_downshift_after: Duration::from_millis(1000),
        idle_expiry: Duration::from_millis(5000),
        ..ScopeBudget::default()
    };
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        budget,
        SecondaryLocatorBudget::default(),
    );
    let share = router
        .authorize_display_share(topo.displays[0].identity.clone(), true, at(0))
        .unwrap();
    assert_eq!(
        router.metrics().active_pacing,
        StreamPacing::Active { fps: 30 }
    );

    // After 1000ms idle, stream downshifts to 2 fps without dropping share.
    assert!(router.tick(at(1050)).is_none());
    assert_eq!(
        router.metrics().active_pacing,
        StreamPacing::IdleDownshifted { fps: 2 }
    );
    assert_eq!(backend.active_streams()[0].fps, 2);

    // Reader poll wakes the stream back to 30 fps; next frame records wake latency.
    assert_eq!(
        router
            .poll_primary_update(share, Request::Composite(None), at(1200))
            .err(),
        Some(RoutingError::NoFrameAvailable(Status::Starting))
    );
    assert_eq!(
        router.metrics().active_pacing,
        StreamPacing::Active { fps: 30 }
    );
    assert_eq!(backend.active_streams()[0].fps, 30);

    let woke_frame = RawBgraFrame {
        generation: router.generation(),
        display_id: 1,
        window_id: None,
        owner: None,
        presented: at(1218),
        logical_rect: topo.displays[0].logical_rect.clone(),
        scale: 2.0,
        width: 320,
        height: 200,
        bgra: solid_bgra_with_mark(320, 200, [100, 100, 100, 255], [0, 255, 0, 255]),
        capture_excluded_overlay: true,
        scanout_overlay_probe: None,
    };
    router.ingest_frame(share, woke_frame, at(1220)).unwrap();
    assert_eq!(
        router.metrics().last_wake_latency,
        Some(Duration::from_millis(20))
    );

    // After 5000ms without any reader activity, stream expires and stops cleanly.
    let ev_expire = router.tick(at(6250)).expect("idle expiry must stop stream");
    assert!(
        ev_expire
            .reasons
            .contains(&InvalidationReason::StreamStopped)
    );
    assert_eq!(backend.active_stream_count(), 0);
    assert_eq!(router.metrics().retained_bytes, 0);
}

fn thread_cpu_ns() -> u64 {
    // SAFETY: valid timespec pointer with CLOCK_THREAD_CPUTIME_ID.
    unsafe {
        let mut ts = std::mem::zeroed::<libc::timespec>();
        if libc::clock_gettime(libc::CLOCK_THREAD_CPUTIME_ID, &mut ts) == 0 {
            ts.tv_sec as u64 * 1_000_000_000 + ts.tv_nsec as u64
        } else {
            0
        }
    }
}

/// Synthetic 3-display benchmark comparing bounded routed preview (1 active
/// output with idle downshift + on-demand secondary locator thumbnail) against
/// an all-outputs full-rate control.
#[test]
fn synthetic_routed_vs_all_outputs_control_benchmark() {
    let mut topo = dual_topology();
    topo.displays.push(right_unshared_display());
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let budget = ScopeBudget {
        active_max_fps: 30,
        idle_fps: 2,
        idle_downshift_after: Duration::from_millis(400),
        idle_expiry: Duration::from_secs(10),
        ..ScopeBudget::default()
    };
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        budget,
        SecondaryLocatorBudget::default(),
    );
    let primary_share = router
        .authorize_display_share(topo.displays[0].identity.clone(), true, at(0))
        .unwrap();
    let secondary_share = router
        .authorize_display_share(topo.displays[1].identity.clone(), false, at(0))
        .unwrap();

    let (w, h) = (640u32, 360u32);
    let make_frame = |display_id: u32, tick: u32, rect: RectF, gen_id: u64, presented: Duration| {
        let shade = ((tick * 17 + display_id * 41) % 250) as u8;
        RawBgraFrame {
            generation: gen_id,
            display_id,
            window_id: None,
            owner: None,
            presented,
            logical_rect: rect,
            scale: if display_id == 1 { 2.0 } else { 1.0 },
            width: w,
            height: h,
            bgra: solid_bgra_with_mark(w, h, [200, 200, 200, 255], [shade, 80, 200, 255]),
            capture_excluded_overlay: true,
            scanout_overlay_probe: None,
        }
    };

    // --- Routed workload: 12 active ticks (33ms apart), 12 idle ticks (downshifted
    // to 2 fps -> 1 capture), 1 wake, and 2 on-demand secondary thumbnails. ---
    let routed_cpu_start = thread_cpu_ns();
    let routed_wall_start = Instant::now();
    let mut held = None;
    let mut routed_encoded_bytes = 0usize;
    let mut routed_frame_ages = Vec::new();
    let mut routed_encodes = 0usize;

    for tick in 1..=12u32 {
        let now = at(u64::from(tick) * 33);
        let presented = now - Duration::from_millis(12);
        let frame = make_frame(
            1,
            tick,
            topo.displays[0].logical_rect.clone(),
            router.generation(),
            presented,
        );
        router.ingest_frame(primary_share, frame, now).unwrap();
        let update = router
            .poll_primary_update(primary_share, Request::Composite(held), now)
            .unwrap();
        held = Some(update.update.revision());
        routed_encoded_bytes += update.update.encoded_bytes();
        routed_frame_ages.push(update.frame_age);
        routed_encodes += 1;
    }
    // Strictly monotonic synthetic clock for two on-demand secondary thumbnails.
    let thumb_1 = router
        .request_secondary_thumbnail(secondary_share, at(420))
        .unwrap();
    routed_encoded_bytes += thumb_1.region.bytes.len();
    routed_encodes += 1;
    let thumb_2 = router
        .request_secondary_thumbnail(secondary_share, at(950))
        .unwrap();
    routed_encoded_bytes += thumb_2.region.bytes.len();
    routed_encodes += 1;
    // Idle window triggers downshift to 2 fps.
    let _ = router.tick(at(1000));
    assert_eq!(
        router.metrics().active_pacing,
        StreamPacing::IdleDownshifted { fps: 2 }
    );
    // Wake on reader demand.
    let wake_t = at(1200);
    let _ = router.poll_primary_update(primary_share, Request::Composite(held), wake_t);
    let wake_frame = make_frame(
        1,
        13,
        topo.displays[0].logical_rect.clone(),
        router.generation(),
        at(1214),
    );
    router
        .ingest_frame(primary_share, wake_frame, at(1216))
        .unwrap();
    let wake_update = router
        .poll_primary_update(primary_share, Request::Composite(held), at(1218))
        .unwrap();
    routed_encoded_bytes += wake_update.update.encoded_bytes();
    routed_frame_ages.push(wake_update.frame_age);
    routed_encodes += 1;

    let routed_retained_bytes = router.metrics().retained_bytes;
    let routed_wake_latency = router.metrics().last_wake_latency.unwrap();
    let routed_cpu_ns = thread_cpu_ns().saturating_sub(routed_cpu_start);
    let routed_wall_us = routed_wall_start.elapsed().as_micros();

    // --- All-outputs control: full-rate capture + Regions encode across ALL 3
    // displays for every tick (24 ticks x 3 outputs = 72 frame encodes), keeping
    // buffers and baselines for every output simultaneously. ---
    let control_cpu_start = thread_cpu_ns();
    let control_wall_start = Instant::now();
    let mut control_trackers: Vec<(u32, Regions, Option<Revision>, Option<RawBgraFrame>)> = topo
        .displays
        .iter()
        .map(|d| {
            (
                d.identity.cg_display_id,
                Regions::new(Limits::model()),
                None,
                None,
            )
        })
        .collect();
    let mut control_encoded_bytes = 0usize;
    let mut control_encodes = 0usize;

    for tick in 1..=24u32 {
        let now = at(u64::from(tick) * 33);
        let presented = now - Duration::from_millis(12);
        for (idx, (display_id, tracker, held_rev, latest_buf)) in
            control_trackers.iter_mut().enumerate()
        {
            let frame = make_frame(
                *display_id,
                tick,
                topo.displays[idx].logical_rect.clone(),
                1,
                presented,
            );
            let source = Source {
                revision: Revision {
                    generation: 1,
                    sequence: u64::from(tick),
                },
                presented,
                width: frame.width,
                height: frame.height,
                bounds: frame.logical_rect.clone(),
            };
            let draft = tracker
                .prepare(source, &frame, Request::Composite(*held_rev))
                .unwrap();
            let encoded = draft.encode(|| true).unwrap();
            let update = tracker.publish(encoded);
            *held_rev = Some(update.revision());
            control_encoded_bytes += update.encoded_bytes();
            control_encodes += 1;
            *latest_buf = Some(frame);
        }
    }
    let control_retained_bytes: usize = control_trackers
        .iter()
        .map(|(_, tracker, _, buf)| {
            tracker.retained_bytes() + buf.as_ref().map_or(0, RawBgraFrame::byte_len)
        })
        .sum();
    let control_cpu_ns = thread_cpu_ns().saturating_sub(control_cpu_start);
    let control_wall_us = control_wall_start.elapsed().as_micros();

    let max_active_age = routed_frame_ages.iter().copied().max().unwrap();
    eprintln!(
        "routing_benchmark: routed={{encodes:{routed_encodes}, encoded_bytes:{routed_encoded_bytes}, retained_bytes:{routed_retained_bytes}, max_age_ms:{}, wake_latency_ms:{}, cpu_ms:{:.2}, wall_ms:{:.2}}} control={{encodes:{control_encodes}, encoded_bytes:{control_encoded_bytes}, retained_bytes:{control_retained_bytes}, cpu_ms:{:.2}, wall_ms:{:.2}}}",
        max_active_age.as_millis(),
        routed_wake_latency.as_millis(),
        routed_cpu_ns as f64 / 1_000_000.0,
        routed_wall_us as f64 / 1_000.0,
        control_cpu_ns as f64 / 1_000_000.0,
        control_wall_us as f64 / 1_000.0,
    );

    assert!(max_active_age <= budget.max_frame_age);
    assert!(routed_wake_latency <= Duration::from_millis(50));
    assert!(routed_retained_bytes < control_retained_bytes);
    assert!(routed_encodes < control_encodes / 3);
    assert!(routed_encoded_bytes < control_encoded_bytes);
    // Unshared display 3 had zero captures in routed mode.
    assert_eq!(backend.captured_frames_by_display().get(&3), None);
}

#[test]
fn app_lifetime_pid_reuse_off_space_window_consent_regrant_and_direct_wake_revalidation() {
    let topo = dual_topology();
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        ScopeBudget::default(),
        SecondaryLocatorBudget::default(),
    );
    let app = owner(77);
    let win = window_state(app, 300, desktop_rect(100.0, 100.0, 400.0, 300.0));
    let win_share = router
        .authorize_window_share(app, win.clone(), true, at(10))
        .unwrap();

    // 1. Direct lock -> revalidate_after_wake(unlocked) cleanly clears wake flag.
    let mut locked = topo.clone();
    locked.session_locked = true;
    let _ = router
        .reconcile(locked, std::slice::from_ref(&win), at(20))
        .unwrap();
    assert!(router.metrics().needs_wake_revalidation);
    let _ = router
        .revalidate_after_wake(topo.clone(), std::slice::from_ref(&win), at(30))
        .unwrap();
    assert!(!router.metrics().needs_wake_revalidation);
    assert_eq!(backend.active_stream_count(), 1);

    // 2. Window moving off the active Space stops and purges its share.
    let mut switched_space = topo.clone();
    switched_space.space.space_generation = 2;
    switched_space.space.active_space_by_display = BTreeMap::from([(1, 99), (2, 100)]);
    let ev_space = router
        .reconcile(switched_space, std::slice::from_ref(&win), at(40))
        .unwrap();
    assert!(
        ev_space
            .reasons
            .contains(&InvalidationReason::ActiveSpaceChanged)
    );
    assert!(!router.share_is_live(win_share));
    assert_eq!(backend.active_stream_count(), 0);

    // 3. PID reuse with same PID + window_id + frame but different started_at
    // immediately invalidates the window share with AppLifetimeChanged.
    let mut win_share_2 = router
        .authorize_window_share(app, win.clone(), true, at(50))
        .unwrap();
    let mut reused_pid_win = win.clone();
    reused_pid_win.owner_started_at_micros += 500;
    let ev_pid = router
        .reconcile(topo.clone(), std::slice::from_ref(&reused_pid_win), at(60))
        .unwrap();
    assert!(
        ev_pid
            .reasons
            .contains(&InvalidationReason::AppLifetimeChanged)
    );
    assert!(!router.share_is_live(win_share_2));
    assert_eq!(backend.active_stream_count(), 0);

    // 4. Consent change (revoke then re-grant) permanently invalidates older
    // shares and observation tickets.
    win_share_2 = router
        .authorize_window_share(app, win.clone(), true, at(70))
        .unwrap();
    let pre_consent_ticket = router
        .issue_full_resolution_observation(win_share_2, at(75))
        .unwrap();
    let mut revoked_consent = topo.clone();
    revoked_consent.consent_generation = 2;
    let ev_consent = router
        .reconcile(revoked_consent, std::slice::from_ref(&win), at(80))
        .unwrap();
    assert!(
        ev_consent
            .reasons
            .contains(&InvalidationReason::ConsentChanged)
    );
    assert!(!router.share_is_live(win_share_2));
    let mut regranted_consent = topo;
    regranted_consent.consent_generation = 3;
    let _ = router
        .reconcile(regranted_consent, std::slice::from_ref(&win), at(90))
        .unwrap();
    let scene = SyntheticScene::with_hit(HitTestResult::MatchedWindow {
        display_id: 1,
        owner: app,
        window_id: 300,
    });
    assert_eq!(
        scene.dispatch_if_valid(
            &router,
            &pre_consent_ticket,
            (100.0, 100.0),
            at(95),
            "target"
        ),
        Err(DispatchRefusal::ConsentChanged)
    );
    assert_eq!(scene.count("target"), 0);
}

#[test]
fn review_regressions_wake_failure_forged_tickets_popover_locked_noop_and_demote_event() {
    let topo = dual_topology();
    let backend = Arc::new(SyntheticBackend::new(topo.displays.clone()));
    let mut router = PreviewRouter::new(
        Arc::clone(&backend),
        topo.clone(),
        ScopeBudget::default(),
        SecondaryLocatorBudget::default(),
    );
    let consumer = Arc::new(FakeGenerationConsumer::new(router.generation()));
    router.register_consumer(Arc::clone(&consumer) as Arc<dyn GenerationConsumer>);

    let app = owner(88);
    let win = window_state(app, 400, desktop_rect(100.0, 100.0, 400.0, 300.0));
    let win_share = router
        .authorize_window_share(app, win.clone(), true, at(10))
        .unwrap();
    let left_share = router
        .authorize_display_share(topo.displays[1].identity.clone(), false, at(15))
        .unwrap();
    let scene = SyntheticScene::with_hit(HitTestResult::MatchedWindow {
        display_id: 1,
        owner: app,
        window_id: 400,
    });

    // 1. Non-blocking Popover attach & detach bumps generation, keeps stream
    // live and synchronized, and continues ingesting + polling frames cleanly.
    let mut with_popover = win.clone();
    with_popover.attached_surfaces.push(AttachedSurface {
        window_id: 401,
        frame: desktop_rect(420.0, 120.0, 120.0, 80.0),
        kind: AttachedSurfaceKind::Popover,
    });
    let ev_pop = router
        .reconcile(topo.clone(), std::slice::from_ref(&with_popover), at(20))
        .unwrap();
    assert!(
        ev_pop
            .reasons
            .contains(&InvalidationReason::AttachedSurfaceChanged)
    );
    assert!(router.share_is_live(win_share));
    assert_eq!(backend.active_stream_count(), 1);
    assert_eq!(backend.active_streams()[0].generation, router.generation());
    let pop_frame = window_frame(
        router.generation(),
        1,
        &with_popover,
        2.0,
        at(25),
        [0x20, 0xCC, 0x10, 0xFF],
    );
    router.ingest_frame(win_share, pop_frame, at(28)).unwrap();
    assert!(
        router
            .poll_primary_update(win_share, Request::Composite(None), at(30))
            .is_ok()
    );
    // Detach popover: stream stays live and keeps accepting frames.
    let _ = router
        .reconcile(topo.clone(), std::slice::from_ref(&win), at(35))
        .unwrap();
    assert_eq!(backend.active_stream_count(), 1);
    assert_eq!(backend.active_streams()[0].generation, router.generation());

    // 2. Forged ObservationTicket checks (max_age, future observed_at,
    // expires_at, forged boundary, downscaled whole_px, wrong window ID).
    let valid_ticket = router
        .issue_full_resolution_observation(win_share, at(40))
        .unwrap();
    let mut forged_max_age = valid_ticket.clone();
    forged_max_age.max_age = Duration::from_secs(3600);
    assert_eq!(
        scene.dispatch_if_valid(&router, &forged_max_age, (100.0, 100.0), at(400), "t"),
        Err(DispatchRefusal::ObservationExpired)
    );
    let mut future_ticket = valid_ticket.clone();
    future_ticket.observed_at = at(200);
    assert_eq!(
        scene.dispatch_if_valid(&router, &future_ticket, (100.0, 100.0), at(50), "t"),
        Err(DispatchRefusal::ObservationExpired)
    );
    let mut expiring_ticket = valid_ticket.clone();
    expiring_ticket.expires_at = Some(at(45));
    assert_eq!(
        scene.dispatch_if_valid(&router, &expiring_ticket, (100.0, 100.0), at(50), "t"),
        Err(DispatchRefusal::ObservationExpired)
    );
    let mut small_px_window = valid_ticket.clone();
    small_px_window.whole_px = (320, 200);
    small_px_window.is_small_image = false;
    assert_eq!(
        scene.dispatch_if_valid(&router, &small_px_window, (100.0, 100.0), at(50), "t"),
        Err(DispatchRefusal::SmallImageNotDispatchable)
    );
    let mut wrong_win_id = valid_ticket.clone();
    wrong_win_id.target_window_id = Some(999);
    assert_eq!(
        scene.dispatch_if_valid(&router, &wrong_win_id, (100.0, 100.0), at(50), "t"),
        Err(DispatchRefusal::TargetMismatch)
    );
    let mut forged_boundary = valid_ticket.clone();
    forged_boundary.boundary.as_mut().unwrap().window_frame.x = -500.0;
    assert_eq!(
        scene.dispatch_if_valid(&router, &forged_boundary, (100.0, 100.0), at(50), "t"),
        Err(DispatchRefusal::TargetMismatch)
    );
    // Display ticket with downscaled whole_px (forged is_small_image: false).
    let mut small_px_display = router
        .issue_full_resolution_observation(left_share, at(40))
        .unwrap();
    small_px_display.whole_px = (320, 180);
    small_px_display.is_small_image = false;
    assert_eq!(
        scene.dispatch_if_valid(&router, &small_px_display, (10.0, 10.0), at(50), "t"),
        Err(DispatchRefusal::SmallImageNotDispatchable)
    );

    // 3. Secondary thumbnail rejects stale/future/wrong-generation backend frames.
    *backend.override_thumb_generation.lock().unwrap() = Some(router.generation() - 1);
    assert_eq!(
        router.request_secondary_thumbnail(left_share, at(60)),
        Err(RoutingError::Invalidated)
    );
    *backend.override_thumb_generation.lock().unwrap() = None;
    *backend.override_thumb_presented.lock().unwrap() = Some(at(900)); // future
    assert_eq!(
        router.request_secondary_thumbnail(left_share, at(60)),
        Err(RoutingError::FrameStale)
    );
    *backend.override_thumb_presented.lock().unwrap() = None;

    // 4. Demote-before-start error in switch_active_target still publishes a
    // GenerationChangeEvent for the demoted previous active share.
    let events_before = consumer.events().len();
    backend.fail_next_start();
    assert_eq!(
        router.switch_active_target(left_share, at(70)),
        Err(RoutingError::Backend(Status::Lost))
    );
    assert_eq!(backend.active_stream_count(), 0);
    assert_eq!(consumer.events().len(), events_before + 1);
    assert_eq!(
        consumer.events().last().unwrap().affected_shares,
        vec![win_share]
    );

    // Re-activate win_share for the lock/wake failure check.
    router.switch_active_target(win_share, at(80)).unwrap();

    // 5. No-op reconcile while already locked emits None (no empty-reasons event).
    let mut locked = topo.clone();
    locked.session_locked = true;
    let ev_lock = router
        .reconcile(locked.clone(), std::slice::from_ref(&win), at(90))
        .unwrap();
    assert!(ev_lock.reasons.contains(&InvalidationReason::SessionLocked));
    assert!(
        router
            .reconcile(locked, std::slice::from_ref(&win), at(95))
            .is_none()
    );

    // 6. Failed start_stream during revalidate_after_wake keeps
    // needs_wake_revalidation == true and continues refusing dispatch/thumbnails.
    backend.fail_next_start();
    assert_eq!(
        router.revalidate_after_wake(topo.clone(), std::slice::from_ref(&win), at(100)),
        Err(RoutingError::Backend(Status::Lost))
    );
    assert!(router.metrics().needs_wake_revalidation);
    assert_eq!(backend.active_stream_count(), 0);
    assert_eq!(
        router.request_secondary_thumbnail(left_share, at(700)),
        Err(RoutingError::RevalidationRequired)
    );
    assert_eq!(
        scene.dispatch_if_valid(&router, &valid_ticket, (100.0, 100.0), at(105), "t"),
        Err(DispatchRefusal::RevalidationRequired)
    );
    assert_eq!(scene.count("t"), 0);
}
