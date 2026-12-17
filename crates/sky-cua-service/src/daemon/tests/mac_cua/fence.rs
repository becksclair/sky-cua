//! Real AppShots of a window whose drawn and Accessibility counters change
//! independently. This records what each AppShot claimed. `fence.py` compares
//! the claims with the states that the fixture says existed.
use std::io::Write;
use std::sync::Mutex;
use std::time::Instant;

use super::operator::Gate;
use super::*;
use sky_cua_macos::{
    MacosDesktopBackend,
    preview::{Preview, Scope},
};
use sky_cua_platform::backend::ActionTargeting;
use sky_cua_platform::local_control::{Interruption, LocalControl, OnInterrupt};
use sky_cua_platform::model::{
    MacEffectReceipt, MacSequenceDispatch, ObservationClose, ObservationMark,
};
use sky_cua_platform::process::darwin::process_generation;

/// Holds the next read after its tree and pixels, before its last check.
pub(super) type Hold = Arc<Mutex<Option<Gate>>>;

/// Lets a test keep the backend that the daemon uses, or hold its next read.
pub(super) struct Shared(pub(super) Arc<MacosDesktopBackend>, pub(super) Hold);

#[async_trait::async_trait]
impl DesktopBackend for Shared {
    fn action_targeting(&self) -> ActionTargeting {
        self.0.action_targeting()
    }
    fn supports_mac_cua(&self) -> bool {
        self.0.supports_mac_cua()
    }
    async fn probe_environment(&self) -> Result<EnvironmentInfo, BackendError> {
        self.0.probe_environment().await
    }
    async fn list_apps(&self) -> Result<Vec<AppInfo>, BackendError> {
        self.0.list_apps().await
    }
    async fn focused_window(&self) -> Result<Option<WindowInfo>, BackendError> {
        self.0.focused_window().await
    }
    async fn resolve_window_target(&self, t: &WindowTarget) -> Result<WindowInfo, BackendError> {
        self.0.resolve_window_target(t).await
    }
    async fn get_app_state(
        &self,
        app: Option<AppSelector>,
        mode: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        self.0.get_app_state(app, mode).await
    }
    async fn get_app_state_for_window(
        &self,
        window: &WindowInfo,
        mode: CaptureScreenMode,
    ) -> Result<AppStateSnapshot, BackendError> {
        self.0.get_app_state_for_window(window, mode).await
    }
    async fn screenshot(
        &self,
        window: Option<WindowTarget>,
        display: Option<DisplayTarget>,
    ) -> Result<AppStateSnapshot, BackendError> {
        self.0.screenshot(window, display).await
    }
    async fn open_observation(
        &self,
        window: &WindowInfo,
    ) -> Result<Option<ObservationMark>, BackendError> {
        self.0.open_observation(window).await
    }
    async fn close_observation(
        &self,
        snapshot: &AppStateSnapshot,
        opened: &ObservationMark,
    ) -> ObservationClose {
        let hold = self.1.lock().unwrap().take();
        if let Some(gate) = hold {
            gate.pass().await;
        }
        self.0.close_observation(snapshot, opened).await
    }
    async fn sample_observation(&self, mark: &ObservationMark) -> Option<ObservationMark> {
        self.0.sample_observation(mark).await
    }
    fn discard_observation(&self, snapshot_id: &str) {
        self.0.discard_observation(snapshot_id);
    }
    async fn execute_action(&self, request: ActionRequest) -> Result<ActionOutcome, BackendError> {
        self.0.execute_action(request).await
    }
    async fn execute_sequence_step(
        &self,
        dispatch: MacSequenceDispatch<'_>,
        cancel: CuaCancellation,
    ) -> Result<MacEffectReceipt, BackendError> {
        self.0.execute_sequence_step(dispatch, cancel).await
    }
    async fn drain_sequence(&self, pid: u32) -> Result<(), BackendError> {
        self.0.drain_sequence(pid).await
    }
    async fn arm_local_control(
        &self,
        interrupted: OnInterrupt,
    ) -> Result<Box<dyn LocalControl>, Interruption> {
        self.0.arm_local_control(interrupted).await
    }
    async fn execute_cua_action(
        &self,
        request: CuaBackendRequest,
        cancel: CuaCancellation,
    ) -> Result<CuaBackendResponse, BackendError> {
        self.0.execute_cua_action(request, cancel).await
    }
    async fn reset_desktop_session_state(&self) {
        self.0.reset_desktop_session_state().await;
    }
}

struct Scene {
    backend: Arc<MacosDesktopBackend>,
    daemon: ServiceDaemon,
    pid: u32,
    window_id: u32,
    command: PathBuf,
    rows: std::fs::File,
    preview: Option<Preview>,
}

impl Scene {
    async fn send(&self, operation: &str) {
        let staged = self.command.with_extension("next");
        std::fs::write(&staged, operation).unwrap();
        std::fs::rename(&staged, &self.command).unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while self.command.exists() {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("fixture command");
    }

    fn target(&self) -> WindowTarget {
        WindowTarget {
            pid: Some(self.pid),
            window_id: Some(self.window_id.to_string()),
            ..Default::default()
        }
    }

    /// Keeps the caller's share alive, or opens it again after a change that
    /// ends it. A still window has no new frame to read, which is not a loss.
    async fn share(&mut self) {
        let until = Instant::now() + Duration::from_secs(10);
        loop {
            if let Some(preview) = &mut self.preview {
                match preview.read(|_, _| ()).await {
                    Err(status) if status.terminal() => self.preview = None,
                    _ if preview.counts().0 > 0 => return,
                    _ => {}
                }
            } else {
                let window = self.backend.resolve_window_target(&self.target()).await;
                let scope = Scope {
                    owner: process_generation(self.pid).unwrap(),
                    window_id: self.window_id,
                    bounds: window.unwrap().bounds.unwrap(),
                };
                let started = self.backend.start_preview(scope, CuaCancellation::new());
                self.preview = started.await.ok();
            }
            assert!(Instant::now() < until, "no preview of the fixture");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    }

    async fn shot(&mut self, phase: &str) -> Option<serde_json::Value> {
        let mut request = capture();
        let ServiceRequest::MacAppShot { target, flags, .. } = &mut request else {
            unreachable!()
        };
        *target = Some(MacWindowTarget {
            window_id: self.window_id.to_string(),
            pid: self.pid,
        });
        flags.include_ax_text = true;

        let start = Instant::now();
        let reply = Box::pin(self.daemon.handle(request)).await;
        let mut row = json!({"phase": phase, "ms": start.elapsed().as_secs_f64() * 1000.0});
        let shot = match reply {
            ServiceResponse::AppShotCapture { result } => {
                let shot = serde_json::to_value(result.appshot.unwrap()).unwrap();
                let elements = shot["semantic_projection"]["elements"].as_array().unwrap();
                row["pixels"] = json!(marker(&result.image.path));
                row["semantics"] = json!(
                    elements
                        .iter()
                        .flat_map(|e| [&e["value"], &e["name"]])
                        .find_map(|text| text.as_str()?.strip_prefix("Semantic "))
                        .and_then(|value| value.parse::<u32>().ok())
                );
                row["sheet"] = json!(elements.iter().any(|e| e["name"] == "Sheet"));
                row["observation"] = shot["observation"].clone();
                row["consistency"] = shot["consistency"].clone();
                row["x"] = shot["bounds"]["x"].clone();
                Some(shot)
            }
            ServiceResponse::Error { code, message, .. } => {
                row["code"] = json!(code);
                row["message"] = json!(message);
                None
            }
            other => panic!("{other:?}"),
        };
        writeln!(self.rows, "{row}").unwrap();
        shot
    }

    /// Presses the button of one observation by its index.
    async fn press(&mut self, phase: &str, shot: &serde_json::Value) {
        let index = &button(shot, "Count")["element_index"];
        let operation = json!({"kind": "press", "element_index": index});
        self.act(phase, shot, operation, None).await;
    }

    /// Clicks the middle of the same button, by its place in the image.
    async fn click(&mut self, phase: &str, shot: &serde_json::Value) {
        let bounds = &button(shot, "Count")["bounds"];
        assert_eq!(bounds["space"], "stream_pixels");
        let middle = |at: &str, size: &str| {
            bounds[at].as_f64().unwrap() + bounds[size].as_f64().unwrap() / 2.0
        };
        let operation =
            json!({"kind": "click", "x": middle("x", "width"), "y": middle("y", "height")});
        self.act(phase, shot, operation, None).await;
    }

    async fn act(
        &mut self,
        phase: &str,
        shot: &serde_json::Value,
        operation: serde_json::Value,
        effect: Option<serde_json::Value>,
    ) {
        let mut frame = json!({
            "type": "mac_action",
            "window": {"window_id": self.window_id.to_string(), "pid": self.pid},
            "context": {"session_id": "ours", "turn_id": phase, "appshot_id": shot["appshot_id"]},
            "snapshot_id": shot["action_snapshot"]["snapshot_id"],
            "operation": operation,
            "post_action_sleep_ms": 0,
        });
        if let Some(effect) = effect {
            frame["effect"] = effect;
        }
        let mut row = json!({"phase": phase});
        match Box::pin(self.daemon.handle(request(&frame))).await {
            ServiceResponse::MacAction {
                outcome, effect, ..
            } => {
                row["press"] = json!(outcome.code);
                row["effect"] = json!(effect);
            }
            ServiceResponse::Error { code, .. } => row["press"] = json!(code),
            other => panic!("{other:?}"),
        }
        writeln!(self.rows, "{row}").unwrap();
    }

    async fn shots(&mut self, phase: &str) -> serde_json::Value {
        let mut last = None;
        for _ in 0..10 {
            self.share().await;
            last = self.shot(phase).await;
        }
        last.expect("the window held still")
    }
}

fn button<'a>(shot: &'a serde_json::Value, name: &str) -> &'a serde_json::Value {
    let elements = shot["semantic_projection"]["elements"].as_array().unwrap();
    elements.iter().find(|e| e["name"] == name).unwrap()
}

/// The counter drawn in the published image. `None` when its checksum fails.
fn marker(path: &str) -> Option<u32> {
    let image = image::open(path).unwrap().to_rgb8();
    let scale = f64::from(image.width()) / 420.0;
    let top = f64::from(image.height()) / scale - 300.0;
    let bits = (0..24).fold(0, |bits, index| {
        let x = (20 + 16 + index % 8 * 24 + 12) as f64 * scale;
        let y = (top + (46 + 16 + index / 8 * 24 + 12) as f64) * scale;
        bits << 1 | u32::from(image.get_pixel(x as u32, y as u32)[1] > 160)
    });
    let count = bits >> 8;
    ((count >> 8 ^ count ^ 0xA5) & 0xFF == bits & 0xFF).then_some(count)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
#[ignore = "Sky Box fence fixture only"]
async fn live_observation_fence() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let var = |name: &str| std::env::var(name).unwrap();
    let guest = Guest {
        pid: var("FENCE_PID").parse().unwrap(),
        window_id: var("FENCE_WINDOW").parse().unwrap(),
        command: PathBuf::from(var("FENCE_COMMAND")),
        rows: PathBuf::from(var("FENCE_ROWS")),
        chrome: std::env::var_os("FENCE_CHROME").is_some(),
    };
    crate::snapshot_manager::DRAG_CALLER
        .scope(Some((16, 1)), Box::pin(observe_changes(Some(guest))))
        .await;
}

/// The fixture to observe. Only the guest test above creates one.
struct Guest {
    pid: u32,
    window_id: u32,
    command: PathBuf,
    rows: PathBuf,
    chrome: bool,
}

/// An unoptimized build reserves the stack for every step on entry. A request
/// needs most of a 2 MiB thread, so the probe itself has to stay small.
/// Without a guest it reserves the same stack and returns at once.
#[test]
fn observation_fence_leaves_its_requests_enough_stack() {
    let enter = || {
        let runtime = tokio::runtime::Builder::new_current_thread().build();
        runtime.unwrap().block_on(Box::pin(observe_changes(None)));
    };
    let thread = std::thread::Builder::new().stack_size(256 * 1024);
    thread.spawn(enter).unwrap().join().unwrap();
}

async fn observe_changes(guest: Option<Guest>) {
    let Some(guest) = guest else { return };
    let captures =
        || std::fs::read_dir(sky_cua_platform::capture_artifacts_dir()).map_or(0, Iterator::count);
    let captures_before = captures();
    let backend = Arc::new(MacosDesktopBackend::new());
    let mut scene = Scene {
        daemon: daemon_with_backend(Box::new(Shared(backend.clone(), Hold::default()))),
        backend,
        pid: guest.pid,
        window_id: guest.window_id,
        command: guest.command,
        rows: std::fs::File::create(guest.rows).unwrap(),
        preview: None,
    };

    // Ordinary title bar buttons. Only the claims are recorded.
    if guest.chrome {
        for _ in 0..20 {
            scene.share().await;
            scene.shot("chrome").await;
        }
        return;
    }

    for _ in 0..40 {
        scene.shot("bare").await;
    }
    for _ in 0..40 {
        scene.share().await;
        scene.shot("steady").await;
    }

    for operation in ["pixels", "semantics", "both", "flash"] {
        for _ in 0..10 {
            scene.share().await;
            scene.send(&format!("arm {operation}")).await;
            scene.shot(operation).await;
            tokio::time::sleep(Duration::from_millis(80)).await;
        }
    }
    for _ in 0..40 {
        scene.share().await;
        scene.send("arm late").await;
        scene.shot("late").await;
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    for operation in ["move", "sheet"] {
        for _ in 0..5 {
            scene.share().await;
            scene.send(&format!("arm {operation}")).await;
            scene.shot(operation).await;
            if operation == "sheet" {
                tokio::time::sleep(Duration::from_millis(400)).await;
                scene.send("arm replace").await;
                scene.shot("replace").await;
                tokio::time::sleep(Duration::from_millis(600)).await;
                scene.send("dismiss").await;
                tokio::time::sleep(Duration::from_millis(600)).await;
            }
        }
    }

    scene.send("churn").await;
    for _ in 0..240 {
        scene.share().await;
        scene.shot("churn").await;
    }
    scene.send("rest").await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    // Nothing was sent to the window yet, so each input below is the only
    // reason for what the AppShots after it say.
    let clean = scene.shots("clean").await;
    scene.send("move").await;
    scene.click("click-refused", &clean).await;
    scene.share().await;
    let clean = scene.shots("after-refusal").await;
    // A posted event, which no Accessibility write accompanies.
    scene.click("click", &clean).await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    let clicked = scene.shots("after-click").await;
    // The button read back its own effect. A later frame then settles both.
    let index = &button(&clicked, "Rename")["element_index"];
    let operation = json!({"kind": "press", "element_index": index});
    let effect = json!({"kind": "window_title", "expected": "Renamed"});
    scene
        .act("checked", &clicked, operation, Some(effect))
        .await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    scene.send("both").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    scene.shots("settled").await;
    scene.send("restore").await;
    tokio::time::sleep(Duration::from_millis(400)).await;

    // One valid observation outlives repaints that only the preview sees.
    scene.share().await;
    let held = scene.shot("held").await.unwrap();
    scene.send("churn").await;
    let until = Instant::now() + Duration::from_secs(4);
    while Instant::now() < until {
        scene.share().await;
        tokio::time::sleep(Duration::from_millis(30)).await;
    }
    scene.send("rest").await;
    tokio::time::sleep(Duration::from_millis(400)).await;
    scene.press("held", &held).await;

    scene.share().await;
    let old = scene.shot("after-input").await.unwrap();
    let new = scene.shot("superseding").await.unwrap();
    scene.press("superseded", &old).await;
    scene.press("current", &new).await;

    // A second window that only its window ID distinguishes.
    scene.preview = None;
    scene.send("twin").await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    for _ in 0..5 {
        scene.shot("twin").await;
    }
    scene.send("untwin").await;

    let raw = captures().saturating_sub(captures_before);
    writeln!(scene.rows, "{}", json!({"phase": "end", "captures": raw})).unwrap();
}
