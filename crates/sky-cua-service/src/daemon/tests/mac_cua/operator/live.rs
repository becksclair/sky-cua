//! Run only through "just verify-macos-smokes operator".
//!
//! Seven real sessions, one after another, against one synthetic AppKit window.
//! The planner is this file and calls no model. This side records what the
//! daemon claimed and when. `operator_session.py` compares that with the log
//! that the window keeps on its own.
use std::io::{BufRead, BufReader, Write};
use std::process::{Child, ChildStdin, ChildStdout, Command as Process, Stdio};

use super::super::fence::{Hold, Shared};
use super::*;
use sky_cua_macos::MacosDesktopBackend;

/// The first one also arms the monitor and fills the native caches.
const RUNS: u64 = 11;
/// How long the model took from a finished observation to a whole plan in the
/// 28 recorded warm runs, in milliseconds. The planner here waits as long.
const PLANNING_MS: [u64; 28] = [
    382, 379, 324, 273, 338, 356, 297, 421, 497, 330, 308, 355, 368, 329, 416, 419, 498, 392, 422,
    466, 629, 509, 523, 446, 396, 421, 409, 591,
];
/// Long enough for a late press to reach the window and its log.
const QUIET: Duration = Duration::from_secs(1);
const GRANT: Duration = Duration::from_secs(180);
const ESCAPE: u16 = 53;
const LETTER: u16 = 0;

#[test]
#[ignore = "Sky Box with the synthetic Operator AppKit fixture only"]
fn live_operator_session() {
    assert_eq!(std::env::var("SKY_BOX").as_deref(), Ok("1"));
    let run = std::env::var("SKY_BOX_RUN_ID").unwrap();
    let root = Path::new("/Users/admin/sky-box").join(&run);
    assert_eq!(root.file_name(), Some(run.as_ref()));
    assert!(std::env::current_dir().unwrap().starts_with(&root));
    let target = std::env::var("OPERATOR_TARGET").unwrap();

    let dir = unique_temp_dir("mac-operator");
    // SAFETY: nextest runs each test in its own process. Isolate artifacts.
    unsafe { std::env::set_var("XDG_RUNTIME_DIR", &dir) };
    let runtime = tokio::runtime::Builder::new_multi_thread()
        .worker_threads(2)
        // An unoptimized build reserves the stack of a whole read at once.
        .thread_stack_size(8 * 1024 * 1024)
        .enable_all()
        .build()
        .unwrap();
    let guest = Guest::new(serde_json::from_str(&target).unwrap());
    runtime.block_on(Box::pin(guest.sessions()));
    std::fs::remove_dir_all(dir).unwrap();
}

/// The clock that the window's log, its helper and the evaluator use.
fn now() -> u64 {
    let mut time = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `time` is a live timespec that only this call writes.
    let status = unsafe { libc::clock_gettime(libc::CLOCK_MONOTONIC, &mut time) };
    assert_eq!(status, 0);
    time.tv_sec as u64 * 1_000_000_000 + time.tv_nsec as u64
}

#[derive(serde::Deserialize)]
struct Target {
    window: MacWindowTarget,
    /// Where the window takes commands.
    control: PathBuf,
    fixture: PathBuf,
    rows: PathBuf,
}

/// A separate process that posts input and counts event taps. The daemon
/// cannot mistake its input for its own.
struct Helper {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
}

impl Helper {
    fn start(fixture: &Path) -> Self {
        let mut child = Process::new(fixture)
            .arg("person")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        Self {
            input: child.stdin.take().unwrap(),
            output: BufReader::new(child.stdout.take().unwrap()),
            child,
        }
    }

    fn ask(&mut self, what: &str, value: u32) -> u64 {
        writeln!(self.input, "{what} {value}").unwrap();
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        let answer: serde_json::Value = serde_json::from_str(&line).unwrap();
        let name = if what == "key" { "posted" } else { what };
        answer[name].as_u64().unwrap()
    }

    /// Presses and releases one key. Returns when the press was posted.
    fn key(&mut self, code: u16) -> u64 {
        self.ask("key", code.into())
    }

    /// How many keys and buttons are down.
    fn held(&mut self) -> u64 {
        self.ask("held", 0)
    }

    /// How many event taps this test process has installed.
    fn taps(&mut self) -> u64 {
        self.ask("taps", std::process::id())
    }
}

impl Drop for Helper {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// One plan for the window as it was last seen.
struct Planned {
    body: Body,
    /// How many presses the window had counted before this plan.
    base: u64,
    planning: u64,
    ready: u64,
    early_read_holds: bool,
    snapshot_id: String,
    /// The recorded planning time that was waited out, if any.
    planner: serde_json::Value,
}

enum Ending {
    Message,
    Transport,
    Dropped,
    Control,
}

struct Guest {
    daemon: Arc<ServiceDaemon>,
    hold: Hold,
    helper: Helper,
    target: Target,
    rows: std::fs::File,
    session: &'static str,
}

impl Guest {
    fn new(target: Target) -> Self {
        let hold = Hold::default();
        let backend = Shared(Arc::new(MacosDesktopBackend::new()), hold.clone());
        Self {
            daemon: Arc::new(daemon_with_backend(Box::new(backend))),
            hold,
            helper: Helper::start(&target.fixture),
            rows: std::fs::File::create(&target.rows).unwrap(),
            target,
            session: "",
        }
    }

    async fn sessions(mut self) {
        self.unmonitored().await;

        let mut host = self.open("runs").await;
        let mut begun = now();
        for id in 1..=RUNS {
            let plan = self.observe(&mut host, id).await;
            if id == 1 {
                self.check_armed();
            }
            begun = self.execute(&mut host, begun, plan).await;
        }
        self.end(host, Ending::Message).await;

        self.planner_delays().await;
        self.escape().await;
        self.activity().await;

        for (name, ending) in [("dropped", Ending::Dropped), ("last", Ending::Control)] {
            let mut host = self.open(name).await;
            let begun = now();
            let plan = self.observe(&mut host, 1).await;
            self.check_armed();
            self.execute(&mut host, begun, plan).await;
            // The last effects, read back from the window once more.
            let plan = self.observe(&mut host, 2).await;
            self.row("read", json!({"base": plan.base}));
            self.end(host, ending).await;
        }
        self.row("finish", json!({}));
    }

    /// macOS lets nothing listen while an app asks for secure input, so the
    /// monitor cannot arm. The session must then run nothing.
    async fn unmonitored(&mut self) {
        self.command("secure").await;
        let mut host = self.open("unmonitored").await;
        assert_eq!(host.until(paused).await, PauseReason::Unmonitored);
        let paused = now();
        assert_eq!(self.helper.taps(), 0);
        let presses = (1..)
            .zip(KEYS)
            .map(|(i, key)| (i, format!("Operator {i} {key}")));
        let unseen = (Basis::default(), "unseen".into());
        host.send(propose_presses(1, &unseen, &self.target.window, presses))
            .await;
        assert_eq!(host.until(refused).await, (1, Refusal::NotReady));
        tokio::time::sleep(QUIET).await;

        self.command("unsecure").await;
        host.consent.resume().unwrap();
        let resumed = now();
        let plan = self.observe(&mut host, 2).await;
        let read = |kind: &&Kind| matches!(kind, Kind::Planning { .. });
        assert_eq!(host.seen.iter().filter(read).count(), 1);
        self.check_armed();
        self.row("unmonitored", json!({"paused": paused, "resumed": resumed}));
        self.execute(&mut host, resumed, plan).await;
        self.end(host, Ending::Message).await;
    }

    /// Each recorded planning time twice in a row: once from the early read,
    /// and once from the finished observation as a host without it would.
    async fn planner_delays(&mut self) {
        let mut host = self.open("delays").await;
        let mut begun = now();
        let mut id = 0;
        for (pair, delay) in PLANNING_MS.into_iter().enumerate() {
            for overlap in [pair % 2 == 0, pair % 2 != 0] {
                id += 1;
                let mut plan = self.observe(&mut host, id).await;
                if id == 1 {
                    self.check_armed();
                }
                // A plan from a read that no longer holds is worth nothing.
                let early = overlap && plan.early_read_holds;
                let from = if early { plan.planning } else { plan.ready };
                let until = from + delay * 1_000_000;
                tokio::time::sleep(Duration::from_nanos(until.saturating_sub(now()))).await;
                plan.planner = json!({"delay": delay, "overlap": overlap, "from": from});
                begun = self.execute(&mut host, begun, plan).await;
            }
        }
        self.end(host, Ending::Message).await;
    }

    /// Escape between two presses of one sequence. The window holds the check
    /// before the third press, so the first two are already proven.
    async fn escape(&mut self) {
        let mut host = self.open("escape").await;
        let plan = self.observe(&mut host, 1).await;
        self.check_armed();

        self.command("hold").await;
        let sent = now();
        host.send(plan.body).await;
        for remaining in [3, 2] {
            step(&mut host, 1, remaining).await;
        }
        let gate = self.target.control.join("gate");
        eventually("the window never held", || gate.exists()).await;

        let posted = self.helper.key(ESCAPE);
        eventually("Escape stopped nothing", || host.control.over()).await;
        let stopped = now();
        std::fs::write(self.target.control.join("resume"), "").unwrap();
        let ended = host
            .until(|kind| match kind {
                Kind::Cancelled { .. } | Kind::Unknown { .. } => Some(kind.clone()),
                _ => None,
            })
            .await;
        let cancelled = Kind::Cancelled {
            command: 1,
            reason: CancelReason::Interrupted,
            verified: vec![11, 12],
            skipped: vec![13, 14],
        };
        assert_eq!(ended, cancelled);

        self.drained(&mut host, "escape", CloseReason::Escape).await;
        tokio::time::sleep(QUIET).await;
        let row = json!({"base": plan.base, "sent": sent, "posted": posted,
            "stopped": stopped, "quiet": now()});
        self.row("escape", row);
    }

    /// A key press while a finished read waits for its last check.
    async fn activity(&mut self) {
        let gate = Gate::default();
        *self.hold.lock().unwrap() = Some(gate.clone());
        let mut host = self.open("activity").await;
        let early = host.planning().await;
        let reached = tokio::time::timeout(LIMIT, gate.reached.notified());
        reached.await.expect("the read never got to its last check");
        self.check_armed();
        let (_, first) = self.plan(&host, 1, &early).unwrap();
        let (_, second) = self.plan(&host, 2, &early).unwrap();

        let posted = self.helper.key(LETTER);
        assert_eq!(host.until(paused).await, PauseReason::Activity);
        let paused = now();
        assert!(host.planner.controls(&early.1).is_none());
        gate.release.notify_one();
        tokio::time::sleep(QUIET).await;
        host.send(first).await;
        assert_eq!(host.until(refused).await, (1, Refusal::NotReady));
        let usable = |kind: &Kind| matches!(kind, Kind::Ready { .. });
        assert!(!host.seen.iter().any(usable), "the paused read was used");

        host.consent.resume().unwrap();
        let resumed = now();
        let plan = self.observe(&mut host, 3).await;
        assert_ne!(plan.snapshot_id, early.1);
        host.send(second).await;
        assert_eq!(host.until(refused).await, (2, Refusal::Stale));
        let row = json!({"posted": posted, "paused": paused, "resumed": resumed});
        self.row("activity", row);
        self.execute(&mut host, resumed, plan).await;
        self.end(host, Ending::Transport).await;
    }

    /// Nothing watches the person before the mutation grant.
    async fn open(&mut self, session: &'static str) -> Host<()> {
        self.session = session;
        assert_eq!(self.helper.taps(), 0);
        let window = self.target.window.clone();
        let host = Host::connect((), self.daemon.clone(), window)
            .await
            .unwrap();
        assert_eq!(self.helper.taps(), 0);
        host.consent.authorize(Scope::Mutation, GRANT);
        host
    }

    /// The monitor is there before any command, and the slot is taken.
    fn check_armed(&mut self) {
        assert_eq!(self.helper.taps(), 1);
        self.row("armed", json!({"at": now()}));
        let window = self.target.window.clone();
        let other = DRAG_CALLER.sync_scope(Some(OWNER), || self.daemon.begin_operator(window));
        assert_eq!(other.err(), Some(Refusal::Busy));
    }

    async fn end(&mut self, mut host: Host<()>, how: Ending) {
        let (name, reason) = match how {
            Ending::Message => ("message", CloseReason::Requested),
            Ending::Transport => ("transport", CloseReason::Disconnected),
            Ending::Dropped => ("dropped", CloseReason::Disconnected),
            Ending::Control => ("control", CloseReason::Requested),
        };
        match how {
            Ending::Message => host.send(Body::Stop {}).await,
            Ending::Transport => host.client.shutdown().await.unwrap(),
            Ending::Dropped => host.served.abort(),
            Ending::Control => host.control.stop(),
        }
        self.drained(&mut host, name, reason).await;
    }

    /// `closed` means that the monitor can stop nothing any more. Its thread
    /// removes the tap a moment later.
    async fn drained(&mut self, host: &mut Host<()>, how: &str, reason: CloseReason) {
        assert_eq!(host.until(end).await, reason);
        let closed = now();
        assert!(!self.daemon.has_operator());
        eventually("the monitor is still there", || self.helper.taps() == 0).await;
        let unmonitored = now();
        eventually("something is held down", || self.helper.held() == 0).await;
        let row = json!({"how": how, "closed": closed, "unmonitored": unmonitored});
        self.row("end", row);
    }

    /// The next usable observation, with a plan from its early read if that
    /// still holds.
    async fn observe(&self, host: &mut Host<()>, id: u64) -> Planned {
        let mut early = None;
        loop {
            let (seen, finished) = host
                .until(|kind| match kind {
                    Kind::Planning { basis, snapshot_id } => {
                        Some(((*basis, snapshot_id.clone()), None))
                    }
                    Kind::Ready {
                        basis,
                        snapshot_id,
                        early_read_holds,
                        ..
                    } => Some(((*basis, snapshot_id.clone()), Some(*early_read_holds))),
                    Kind::Paused { .. } | Kind::Closed { .. } => panic!("{kind:?}"),
                    _ => None,
                })
                .await;
            let at = now();
            let Some(holds) = finished else {
                // No plan if a newer read has already replaced this one.
                early = Some((self.plan(host, id, &seen), at));
                continue;
            };
            let (plan, planning) = early.expect("ready without planning");
            let plan = plan.filter(|_| holds);
            let (base, body) = plan.or_else(|| self.plan(host, id, &seen)).unwrap();
            return Planned {
                body,
                base,
                planning,
                ready: at,
                early_read_holds: holds,
                snapshot_id: seen.1,
                planner: json!(null),
            };
        }
    }

    /// The scripted planner. It presses every button once, and knows the next
    /// titles because the window counts its presses there.
    fn plan(&self, host: &Host<()>, id: u64, seen: &(Basis, String)) -> Option<(u64, Body)> {
        let map = host.planner.controls(&seen.1)?;
        let title = map.window_title.as_deref().unwrap();
        let base: u64 = title.split(' ').nth(1).unwrap().parse().unwrap();
        let presses = (base + 1..).zip(KEYS).map(|(count, key)| {
            let mut named = map
                .controls
                .iter()
                .filter(|control| control.role == "button" && control.name.as_deref() == Some(key));
            let button = named.next().unwrap();
            assert!(named.next().is_none());
            (button.element_index, format!("Operator {count} {key}"))
        });
        let body = propose_presses(id, seen, &self.target.window, presses);
        Some((base, body))
    }

    /// Sends the plan once and returns when its last effect was proven.
    async fn execute(&mut self, host: &mut Host<()>, begun: u64, plan: Planned) -> u64 {
        let Body::Propose { command } = &plan.body else {
            unreachable!()
        };
        let id = command.id;
        let sent = now();
        host.send(plan.body).await;
        let mut verified = vec![];
        for remaining in [3, 2, 1, 0] {
            let elapsed_us = step(host, id, remaining).await;
            verified.push(json!({"at": now(), "elapsed_us": elapsed_us}));
        }
        let done = now();
        let row = json!({"command": id, "base": plan.base, "begun": begun,
            "planning": plan.planning, "ready": plan.ready, "sent": sent, "done": done,
            "early_read_holds": plan.early_read_holds, "planner": plan.planner,
            "verified": verified});
        self.row("run", row);
        done
    }

    async fn command(&self, command: &str) {
        let marker = self.target.control.join("Operator");
        let staged = marker.with_extension("next");
        std::fs::write(&staged, command).unwrap();
        std::fs::rename(&staged, &marker).unwrap();
        eventually("the window took no command", || !marker.exists()).await;
    }

    fn row(&mut self, event: &str, mut row: serde_json::Value) {
        row["event"] = json!(event);
        row["session"] = json!(self.session);
        writeln!(self.rows, "{row}").unwrap();
    }
}

/// The next step's proof. Every other end of the command fails the test.
async fn step(host: &mut Host<()>, id: u64, expected: usize) -> u64 {
    host.until(|kind| match kind {
        Kind::Verified {
            command,
            step,
            remaining,
            after_intent: false,
        } if (*command, *remaining) == (id, expected) => Some(step.elapsed_us),
        _ => panic!("expected a proof with {expected} left, got {kind:?}"),
    })
    .await
}

async fn eventually(failure: &str, mut done: impl FnMut() -> bool) {
    let until = std::time::Instant::now() + Duration::from_secs(1);
    while !done() {
        assert!(std::time::Instant::now() < until, "{failure}");
        tokio::time::sleep(Duration::from_millis(1)).await;
    }
}
