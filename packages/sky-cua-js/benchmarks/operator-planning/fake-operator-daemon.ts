import {
  SERVICE_PROTOCOL,
  type CompactContextUpdate,
  type MacEffect,
  type MacElement,
  type MacSequenceEvidence,
  type MacWindowTarget,
  type OperatorBasis,
  type OperatorControl,
  type OperatorControlMap,
  type OperatorEvent,
  type OperatorProposeOutcome,
  type OperatorSessionMode,
  type OperatorSessionPhase,
  type OperatorSessionResult,
  type ServiceRequest,
  type ServiceResponse
} from "../../src/protocol/generated";
import { FakeDaemon } from "../../test/fake-daemon/fake-daemon";
import type { WindowScenarioKind } from "./types";

export type WindowMutationLogEntry = {
  seq: number;
  source: "operator_press" | "operator_sequence" | "mac_action";
  command_id?: number;
  step_id?: number;
  element_index?: number;
  action_label: string;
  window_title_after: string;
  at_synthetic_ms: number;
};

export type FakeOperatorDaemonOptions = {
  socketPath: string;
  scenario: WindowScenarioKind;
  window?: MacWindowTarget;
  /** Force early_read_holds = false on open/resume (e.g., moving_target). */
  earlyReadHolds?: boolean;
  /** Simulate a partial sequence failure/supersede after N verified steps. */
  interruptSequenceAfterSteps?: number;
  /** Cause the sequence/press to end with uncertain_write (unknown outcome). */
  simulateUnknownWrite?: boolean;
  /** Delay response for propose by real ms (for abort/cancel testing). */
  proposeDelayMs?: number;
  /** Return a callback that provides the current synthetic timestamp. */
  nowMs?: () => number;
};

function defaultControlsFor(scenario: WindowScenarioKind): {
  title: string;
  controls: OperatorControl[];
  elements: MacElement[];
} {
  switch (scenario) {
    case "stable_keypad":
      return {
        title: "Keypad: Start",
        controls: [
          {
            element_index: 0,
            role: "button",
            name: "North",
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          },
          {
            element_index: 1,
            role: "button",
            name: "South",
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          },
          {
            element_index: 2,
            role: "button",
            name: "East",
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          },
          {
            element_index: 3,
            role: "button",
            name: "West",
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          }
        ],
        elements: [
          {
            element_index: 0,
            role: "button",
            name: "North",
            value: null,
            bounds: { x: 40, y: 80, width: 120, height: 40, space: "window_px" },
            semantic_actions: ["press"]
          },
          {
            element_index: 1,
            role: "button",
            name: "South",
            value: null,
            bounds: { x: 40, y: 140, width: 120, height: 40, space: "window_px" },
            semantic_actions: ["press"]
          },
          {
            element_index: 2,
            role: "button",
            name: "East",
            value: null,
            bounds: { x: 180, y: 80, width: 120, height: 40, space: "window_px" },
            semantic_actions: ["press"]
          },
          {
            element_index: 3,
            role: "button",
            name: "West",
            value: null,
            bounds: { x: 180, y: 140, width: 120, height: 40, space: "window_px" },
            semantic_actions: ["press"]
          }
        ]
      };
    case "moving_target":
      return {
        title: "Target: Slot-A",
        controls: [
          {
            element_index: 0,
            role: "button",
            name: "Confirm Target",
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          },
          {
            element_index: 1,
            role: "button",
            name: "Shuffle",
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          }
        ],
        elements: [
          {
            element_index: 0,
            role: "button",
            name: "Confirm Target",
            value: null,
            bounds: { x: 240, y: 160, width: 140, height: 40, space: "window_px" },
            semantic_actions: ["press"]
          },
          {
            element_index: 1,
            role: "button",
            name: "Shuffle",
            value: null,
            bounds: { x: 40, y: 160, width: 120, height: 40, space: "window_px" },
            semantic_actions: ["press"]
          }
        ]
      };
    case "hidden_word":
      // Unlabeled / ambiguous controls: AX omits the visually painted word ("AMBER")
      // so a semantic-only planner cannot pick safely without a contextual crop or full image.
      return {
        title: "Hidden Word Challenge",
        controls: [
          {
            element_index: 0,
            role: "button",
            name: null,
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          },
          {
            element_index: 1,
            role: "button",
            name: null,
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          },
          {
            element_index: 2,
            role: "button",
            name: "Submit",
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          }
        ],
        elements: [
          {
            element_index: 0,
            role: "button",
            name: null,
            value: null,
            bounds: { x: 60, y: 120, width: 120, height: 48, space: "window_px" },
            semantic_actions: ["press"]
          },
          {
            element_index: 1,
            role: "button",
            name: null,
            value: null,
            bounds: { x: 200, y: 120, width: 120, height: 48, space: "window_px" },
            semantic_actions: ["press"]
          },
          {
            element_index: 2,
            role: "button",
            name: "Submit",
            value: null,
            bounds: { x: 60, y: 200, width: 120, height: 40, space: "window_px" },
            semantic_actions: ["press"]
          }
        ]
      };
    case "scroll_tab_doc":
      return {
        title: "Docs — Tab 1",
        controls: [
          {
            element_index: 0,
            role: "tab",
            name: "Tab 1",
            state_flags: ["enabled", "selected"],
            semantic_actions: ["press"]
          },
          {
            element_index: 1,
            role: "tab",
            name: "Tab 2",
            state_flags: ["enabled"],
            semantic_actions: ["press"]
          },
          {
            element_index: 2,
            role: "scroll_area",
            name: "Document",
            state_flags: ["enabled"],
            semantic_actions: ["scroll"]
          }
        ],
        elements: [
          {
            element_index: 0,
            role: "tab",
            name: "Tab 1",
            value: null,
            bounds: { x: 20, y: 30, width: 100, height: 28, space: "window_px" },
            semantic_actions: ["press"]
          },
          {
            element_index: 1,
            role: "tab",
            name: "Tab 2",
            value: null,
            bounds: { x: 130, y: 30, width: 100, height: 28, space: "window_px" },
            semantic_actions: ["press"]
          },
          {
            element_index: 2,
            role: "scroll_area",
            name: "Document",
            value: "line 1",
            bounds: { x: 20, y: 70, width: 960, height: 700, space: "window_px" },
            semantic_actions: ["scroll"]
          }
        ]
      };
  }
}

/**
 * Stateful local NDJSON socket fake daemon implementing the public
 * `mac.operator_session.v1`, `mac.compact_map.v1`, `mac.appshot`, and `mac_action`
 * wire contracts for offline #181 benchmarking and contract tests.
 */
export class FakeOperatorDaemon {
  readonly daemon: FakeDaemon;
  readonly window: MacWindowTarget;
  readonly scenario: WindowScenarioKind;
  readonly mutations: WindowMutationLogEntry[] = [];
  readonly wireRequests: ServiceRequest[] = [];
  appshotCaptureCount = 0;
  compactMapCallCount = 0;
  operatorOpenCount = 0;

  private readonly nowMs: () => number;
  private earlyReadHolds: boolean;
  private interruptSequenceAfterSteps: number | undefined;
  private simulateUnknownWrite: boolean;
  private proposeDelayMs: number;

  private title: string;
  private controls: OperatorControl[];
  private elements: MacElement[];
  private compactRevision = 1;
  private changedSubtreeIndices: number[] = [];

  private activeSession:
    | {
        session_id: string;
        caller_token: string;
        mode: OperatorSessionMode;
        phase: OperatorSessionPhase;
        basis: OperatorBasis;
        snapshot_id: string;
        appshot_id: string;
        last_seq: number;
        highest_command_id: number;
        events: OperatorEvent[];
      }
    | undefined;

  private sessionCounter = 0;
  private snapshotCounter = 0;
  private stopMarkerMs: number | null = null;
  private lateWritesAfterStopCount = 0;
  private tabIndex = 1;
  private scrollOffset = 0;

  constructor(options: FakeOperatorDaemonOptions) {
    this.window = options.window ?? { window_id: "34", pid: 77 };
    this.scenario = options.scenario;
    this.nowMs = options.nowMs ?? (() => 0);
    this.earlyReadHolds = options.earlyReadHolds ?? true;
    this.interruptSequenceAfterSteps = options.interruptSequenceAfterSteps;
    this.simulateUnknownWrite = options.simulateUnknownWrite ?? false;
    this.proposeDelayMs = options.proposeDelayMs ?? 0;

    const initial = defaultControlsFor(options.scenario);
    this.title = initial.title;
    this.controls = initial.controls.map(c => ({ ...c, state_flags: [...c.state_flags], semantic_actions: [...c.semantic_actions] }));
    this.elements = initial.elements.map(e => ({ ...e, semantic_actions: [...e.semantic_actions] }));

    this.daemon = new FakeDaemon(options.socketPath, {
      defaultHealth: { capabilities: [...SERVICE_PROTOCOL.mac.capabilities] },
      onRequest: async ({ request }) => this.handleRequest(request as ServiceRequest)
    });
  }

  async start(): Promise<void> {
    await this.daemon.start();
  }

  async close(): Promise<void> {
    await this.daemon.close();
  }

  get lateWritesAfterStop(): number {
    return this.lateWritesAfterStopCount;
  }

  get currentTitle(): string {
    return this.title;
  }

  get currentBasis(): OperatorBasis | undefined {
    return this.activeSession ? { ...this.activeSession.basis } : undefined;
  }

  markUserStop(atMs?: number): void {
    this.stopMarkerMs = atMs ?? this.nowMs();
  }

  clearUserStop(): void {
    this.stopMarkerMs = null;
  }

  /**
   * Simulate a moving target shifting layout/controls mid-session, bumping the
   * observation revision so any stale plan targeting the prior basis is rejected.
   */
  shiftMovingTarget(newLabel = "Confirm Target (Moved)", newTitle = "Target: Slot-B"): void {
    this.title = newTitle;
    this.compactRevision += 1;
    this.changedSubtreeIndices = [0];
    const first = this.controls[0];
    if (first !== undefined) {
      first.name = newLabel;
    }
    const firstElem = this.elements[0];
    if (firstElem !== undefined) {
      firstElem.name = newLabel;
      if (firstElem.bounds) {
        firstElem.bounds = { ...firstElem.bounds, x: firstElem.bounds.x + 120, y: firstElem.bounds.y + 40 };
      }
    }
    if (this.activeSession && this.activeSession.phase !== "closed") {
      this.snapshotCounter += 1;
      this.activeSession.basis = {
        ...this.activeSession.basis,
        observation: this.activeSession.basis.observation + 1
      };
      this.activeSession.snapshot_id = `snap-${this.snapshotCounter}`;
      this.activeSession.appshot_id = `shot-${this.snapshotCounter}`;
      this.pushEvent({
        type: "ready",
        basis: { ...this.activeSession.basis },
        appshot_id: this.activeSession.appshot_id,
        snapshot_id: this.activeSession.snapshot_id,
        early_read_holds: false
      });
    }
  }

  /**
   * Simulate a local physical HID pause (e.g., user touched keyboard/mouse).
   */
  triggerLocalTakeoverPause(): void {
    if (!this.activeSession || this.activeSession.phase === "closed") return;
    this.activeSession.phase = "paused";
    this.activeSession.basis = {
      ...this.activeSession.basis,
      control: this.activeSession.basis.control + 1
    };
    this.pushEvent({ type: "paused", reason: "activity" });
  }

  /**
   * Simulate local Escape closing the operator session immediately.
   */
  triggerLocalEscapeClose(): void {
    if (!this.activeSession || this.activeSession.phase === "closed") return;
    this.activeSession.phase = "closed";
    this.pushEvent({ type: "closed", reason: "escape" });
  }

  /**
   * Force next propose sequence to terminate early with a verified prefix.
   */
  setInterruptSequenceAfterSteps(steps: number | undefined): void {
    this.interruptSequenceAfterSteps = steps;
  }

  /**
   * Force next propose to end in uncertain_write (`unknown`).
   */
  setSimulateUnknownWrite(enabled: boolean): void {
    this.simulateUnknownWrite = enabled;
  }

  /**
   * Drop the active TCP/Unix peer socket to test reconnect without mutation replay.
   */
  async dropLatestConnection(): Promise<void> {
    const socket = this.daemon.connectionIds[this.daemon.connectionIds.length - 1];
    if (!socket) return;
    const closed = new Promise<void>(resolve => socket.once("close", () => resolve()));
    socket.destroy();
    await closed;
    await new Promise(resolve => setTimeout(resolve, 10));
  }

  private pushEvent(event: OperatorEvent["event"]): void {
    if (!this.activeSession) return;
    this.activeSession.last_seq += 1;
    this.activeSession.events.push({
      v: 1,
      session: this.activeSession.session_id,
      seq: this.activeSession.last_seq,
      event
    });
  }

  private currentControlMap(): OperatorControlMap {
    return {
      window_title: this.title,
      controls: this.controls.map(c => ({
        ...c,
        state_flags: [...c.state_flags],
        semantic_actions: [...c.semantic_actions]
      }))
    };
  }

  private recordMutation(entry: Omit<WindowMutationLogEntry, "seq" | "at_synthetic_ms">): void {
    const now = this.nowMs();
    if (this.stopMarkerMs !== null && now >= this.stopMarkerMs) {
      this.lateWritesAfterStopCount += 1;
    }
    this.mutations.push({
      seq: this.mutations.length + 1,
      at_synthetic_ms: now,
      ...entry
    });
  }

  private sessionResult(options: {
    includeCallerToken?: boolean;
    includeControls?: boolean;
    afterSeq?: number;
    propose?: OperatorProposeOutcome;
  } = {}): OperatorSessionResult {
    const s = this.activeSession!;
    const afterSeq = options.afterSeq ?? 0;
    const events = s.events.filter(ev => ev.seq > afterSeq);
    return {
      session_id: s.session_id,
      ...(options.includeCallerToken ? { caller_token: s.caller_token } : {}),
      mode: s.mode,
      phase: s.phase,
      basis: { ...s.basis },
      window: { ...this.window },
      snapshot_id: s.snapshot_id,
      appshot_id: s.appshot_id,
      early_read_holds: this.earlyReadHolds,
      ...(options.includeControls ? { controls: this.currentControlMap() } : {}),
      events,
      last_seq: s.last_seq,
      missed_events: 0,
      ...(options.propose ? { propose: options.propose } : {})
    };
  }

  private applyEffectToTitle(effect: MacEffect, fallbackLabel: string): void {
    if (effect.kind === "window_title") {
      this.title = effect.expected;
    } else {
      this.title = `${this.title} -> ${fallbackLabel}`;
    }
    this.compactRevision += 1;
  }

  private async handleRequest(request: ServiceRequest): Promise<ServiceResponse | undefined> {
    this.wireRequests.push(request);

    if (request.type === "cancel_turn") {
      return {
        type: "cancel_turn",
        ok: true,
        session_id: request.session_id,
        turn_id: request.turn_id,
        status: "cancel_requested"
      };
    }

    if (request.type === "mac_appshot") {
      this.appshotCaptureCount += 1;
      this.snapshotCounter += 1;
      const snapshotId = `snap-shot-${this.snapshotCounter}`;
      const appshotId = `appshot-${this.snapshotCounter}`;
      return {
        type: "appshot_capture",
        result: {
          request_id: request.request_id,
          application: {
            name: this.title,
            app_id: "com.skycua.fixture",
            pid: this.window.pid,
            window_id: this.window.window_id,
            window_title: this.title
          },
          image: {
            path: `/tmp/fixture-${this.snapshotCounter}.webp`,
            mime_type: "image/webp",
            size_bytes: 184_320,
            dimensions: { width: 1440, height: 900 }
          },
          ax_status: "available",
          capture_scope: "window",
          capture_backend: "screen_capture_kit",
          diagnostics: [],
          appshot: {
            surface: "desktop",
            appshot_id: appshotId,
            window_id: this.window.window_id,
            app_id: "com.skycua.fixture",
            bounds: { x: 0, y: 0, width: 1440, height: 900, space: "window_px" },
            action_snapshot: {
              snapshot_id: snapshotId,
              session_id: request.context.session_id
            },
            semantic_projection: {
              elements: this.elements.map(e => ({ ...e, semantic_actions: [...e.semantic_actions] })),
              accessibility: "available"
            },
            coverage: { semantics_complete: this.scenario !== "hidden_word" },
            observation: { confidence: "unverified", reuse: "revalidate" }
          }
        }
      };
    }

    if (request.type === "mac_compact_map") {
      this.compactMapCallCount += 1;
      const baseRev = request.options?.base_revision;
      let update: CompactContextUpdate;
      if (baseRev === undefined) {
        update = {
          kind: "reset",
          revision: this.compactRevision,
          window_title: this.title,
          controls: this.controls
        };
      } else if (baseRev === this.compactRevision) {
        update = {
          kind: "unchanged",
          revision: this.compactRevision
        };
      } else if (baseRev === this.compactRevision - 1 && this.changedSubtreeIndices.length > 0) {
        const changed = this.controls.filter(c => this.changedSubtreeIndices.includes(c.element_index));
        update = {
          kind: "delta",
          base_revision: baseRev,
          revision: this.compactRevision,
          window_title: this.title,
          changed_controls: changed
        };
      } else {
        update = {
          kind: "reset",
          revision: this.compactRevision,
          window_title: this.title,
          controls: this.controls
        };
      }
      return {
        type: "mac_compact_map",
        session_id: request.context.session_id,
        turn_id: request.context.turn_id,
        window: { ...this.window },
        update,
        ax_round_trips: 1
      };
    }

    if (request.type === "mac_action") {
      const op = request.operation;
      if (op.kind === "scroll") {
        this.scrollOffset += op.direction === "down" || op.direction === "d" ? 360 : -360;
        this.title = `Docs — Tab ${this.tabIndex} (scroll ${this.scrollOffset})`;
        this.recordMutation({
          source: "mac_action",
          action_label: `scroll:${op.direction}`,
          window_title_after: this.title
        });
      } else if (op.kind === "press_key") {
        if (op.key === "cmd+shift+]" || op.key === "ctrl+tab") {
          this.tabIndex = this.tabIndex === 1 ? 2 : 1;
          this.title = `Docs — Tab ${this.tabIndex}`;
        }
        this.recordMutation({
          source: "mac_action",
          action_label: `press_key:${op.key}`,
          window_title_after: this.title
        });
      } else {
        this.recordMutation({
          source: "mac_action",
          action_label: op.kind,
          window_title_after: this.title
        });
      }
      return {
        type: "mac_action",
        session_id: request.context.session_id,
        turn_id: request.context.turn_id,
        snapshot_id: request.snapshot_id,
        outcome: { success: true, message: "applied", code: "Completed", diagnostics: [] }
      };
    }

    if (request.type !== "mac_operator_session") {
      return undefined;
    }

    const { action, context } = request;
    const wrap = (result: OperatorSessionResult): ServiceResponse => ({
      type: "mac_operator_session",
      session_id: context.session_id,
      turn_id: context.turn_id,
      result
    });

    if (action.op === "open") {
      this.operatorOpenCount += 1;
      this.sessionCounter += 1;
      this.snapshotCounter += 1;
      const mode: OperatorSessionMode = action.mode ?? "full";
      this.activeSession = {
        session_id: `op-${this.sessionCounter}`,
        caller_token: `tok-owner-${this.sessionCounter}`,
        mode,
        phase: "ready",
        basis: { observation: 1, intent: 0, control: 1 },
        snapshot_id: `snap-${this.snapshotCounter}`,
        appshot_id: `shot-${this.snapshotCounter}`,
        last_seq: 0,
        highest_command_id: 0,
        events: []
      };
      this.pushEvent({ type: "begin", window: { ...this.window } });
      this.pushEvent({
        type: "planning",
        basis: { ...this.activeSession.basis },
        snapshot_id: this.activeSession.snapshot_id
      });
      this.pushEvent({
        type: "ready",
        basis: { ...this.activeSession.basis },
        appshot_id: this.activeSession.appshot_id,
        snapshot_id: this.activeSession.snapshot_id,
        early_read_holds: this.earlyReadHolds
      });
      return wrap(
        this.sessionResult({
          includeCallerToken: true,
          includeControls: action.include_controls ?? true
        })
      );
    }

    if (!this.activeSession || this.activeSession.session_id !== action.session_id) {
      return {
        type: "error",
        code: "SKY_CUA_OPERATOR_NOT_FOUND",
        message: "operator session not found"
      };
    }
    if (this.activeSession.caller_token !== action.caller_token) {
      return {
        type: "error",
        code: "SKY_CUA_OPERATOR_FOREIGN",
        message: "caller_token does not own this operator session"
      };
    }

    switch (action.op) {
      case "poll":
        return wrap(
          this.sessionResult({
            afterSeq: action.after_seq ?? 0,
            includeControls: action.include_controls ?? true
          })
        );

      case "revise":
        this.activeSession.basis = {
          ...this.activeSession.basis,
          intent: this.activeSession.basis.intent + 1
        };
        this.pushEvent({
          type: "revision",
          basis: { ...this.activeSession.basis },
          cause: "intent"
        });
        return wrap(this.sessionResult({ includeControls: true }));

      case "cancel":
        this.pushEvent({
          type: "cancelled",
          command: action.command_id,
          reason: "requested",
          verified: [],
          skipped: []
        });
        return wrap(this.sessionResult({ includeControls: true }));

      case "pause":
        this.activeSession.phase = "paused";
        this.activeSession.basis = {
          ...this.activeSession.basis,
          control: this.activeSession.basis.control + 1
        };
        this.pushEvent({ type: "paused", reason: "requested" });
        return wrap(this.sessionResult({ includeControls: false }));

      case "resume":
        this.snapshotCounter += 1;
        this.activeSession.phase = "ready";
        this.activeSession.basis = {
          ...this.activeSession.basis,
          observation: this.activeSession.basis.observation + 1,
          control: this.activeSession.basis.control + 1
        };
        this.activeSession.snapshot_id = `snap-${this.snapshotCounter}`;
        this.activeSession.appshot_id = `shot-${this.snapshotCounter}`;
        this.pushEvent({
          type: "revision",
          basis: { ...this.activeSession.basis },
          cause: "resumed"
        });
        this.pushEvent({
          type: "ready",
          basis: { ...this.activeSession.basis },
          appshot_id: this.activeSession.appshot_id,
          snapshot_id: this.activeSession.snapshot_id,
          early_read_holds: this.earlyReadHolds
        });
        return wrap(this.sessionResult({ includeControls: action.include_controls ?? true }));

      case "close":
        this.activeSession.phase = "closed";
        this.pushEvent({ type: "closed", reason: "requested" });
        return wrap(this.sessionResult({ includeControls: false }));

      case "propose": {
        if (this.proposeDelayMs > 0) {
          await new Promise(resolve => setTimeout(resolve, this.proposeDelayMs));
        }
        const cmd = action.command;
        const steps = cmd.plan.kind === "press" ? [cmd.plan.step] : cmd.plan.steps;
        const stepIds = steps.map(s => s.id);

        if (cmd.id <= this.activeSession.highest_command_id) {
          this.pushEvent({ type: "refused", command: cmd.id, reason: "duplicate" });
          return wrap(
            this.sessionResult({
              includeControls: action.include_controls ?? false,
              propose: {
                command_id: cmd.id,
                status: "refused",
                refusal: "duplicate",
                verified: [],
                skipped: stepIds
              }
            })
          );
        }
        this.activeSession.highest_command_id = cmd.id;

        if (this.activeSession.mode === "read_only") {
          this.pushEvent({ type: "refused", command: cmd.id, reason: "no_grant" });
          return wrap(
            this.sessionResult({
              includeControls: action.include_controls ?? false,
              propose: {
                command_id: cmd.id,
                status: "refused",
                refusal: "no_grant",
                verified: [],
                skipped: stepIds
              }
            })
          );
        }

        if (this.activeSession.phase !== "ready") {
          this.pushEvent({ type: "refused", command: cmd.id, reason: "not_ready" });
          return wrap(
            this.sessionResult({
              includeControls: action.include_controls ?? false,
              propose: {
                command_id: cmd.id,
                status: "refused",
                refusal: "not_ready",
                verified: [],
                skipped: stepIds
              }
            })
          );
        }

        const b = this.activeSession.basis;
        const basisMatches =
          cmd.basis.observation === b.observation &&
          cmd.basis.intent === b.intent &&
          cmd.basis.control === b.control &&
          cmd.plan.snapshot_id === this.activeSession.snapshot_id &&
          cmd.plan.window.window_id === this.window.window_id &&
          cmd.plan.window.pid === this.window.pid;

        if (!basisMatches) {
          this.pushEvent({ type: "refused", command: cmd.id, reason: "stale" });
          return wrap(
            this.sessionResult({
              includeControls: action.include_controls ?? false,
              propose: {
                command_id: cmd.id,
                status: "refused",
                refusal: "stale",
                verified: [],
                skipped: stepIds
              }
            })
          );
        }

        if (this.simulateUnknownWrite) {
          const firstStep = steps[0]!;
          this.activeSession.phase = "closed";
          this.pushEvent({
            type: "unknown",
            command: cmd.id,
            verified: [],
            possible_write: firstStep.id,
            skipped: stepIds.slice(1)
          });
          this.pushEvent({ type: "closed", reason: "uncertain_write" });
          return wrap(
            this.sessionResult({
              includeControls: action.include_controls ?? false,
              propose: {
                command_id: cmd.id,
                status: "unknown",
                verified: [],
                possible_write: firstStep.id,
                skipped: stepIds.slice(1)
              }
            })
          );
        }

        const stopAfter = this.interruptSequenceAfterSteps;
        const verified: MacSequenceEvidence[] = [];
        const skipped: number[] = [];

        for (let i = 0; i < steps.length; i += 1) {
          const step = steps[i]!;
          if (stopAfter !== undefined && i >= stopAfter) {
            skipped.push(step.id);
            continue;
          }
          const ctrl = this.controls.find(c => c.element_index === step.element_index);
          const label = ctrl?.name ?? `control#${step.element_index}`;
          this.applyEffectToTitle(step.effect, label);
          this.recordMutation({
            source: cmd.plan.kind === "press" ? "operator_press" : "operator_sequence",
            command_id: cmd.id,
            step_id: step.id,
            element_index: step.element_index,
            action_label: label,
            window_title_after: this.title
          });
          const evidence: MacSequenceEvidence = {
            id: step.id,
            elapsed_us: 3_200 + i * 900,
            effect: {
              outcome: "verified",
              possible_write: true,
              revision: this.compactRevision,
              reads: 1,
              fallback_reads: 0
            }
          };
          verified.push(evidence);
          this.pushEvent({
            type: "verified",
            command: cmd.id,
            step: evidence,
            remaining: steps.length - i - 1,
            after_intent: false
          });
        }

        // Advance observation basis after the command uses up the prior snapshot.
        this.snapshotCounter += 1;
        this.activeSession.basis = {
          ...this.activeSession.basis,
          observation: this.activeSession.basis.observation + 1
        };
        this.activeSession.snapshot_id = `snap-${this.snapshotCounter}`;
        this.activeSession.appshot_id = `shot-${this.snapshotCounter}`;

        if (skipped.length > 0) {
          this.pushEvent({
            type: "superseded",
            command: cmd.id,
            verified: verified.map(v => v.id),
            skipped
          });
          this.pushEvent({
            type: "ready",
            basis: { ...this.activeSession.basis },
            appshot_id: this.activeSession.appshot_id,
            snapshot_id: this.activeSession.snapshot_id,
            early_read_holds: this.earlyReadHolds
          });
          return wrap(
            this.sessionResult({
              includeControls: action.include_controls ?? true,
              propose: {
                command_id: cmd.id,
                status: "superseded",
                verified,
                skipped
              }
            })
          );
        }

        this.pushEvent({
          type: "ready",
          basis: { ...this.activeSession.basis },
          appshot_id: this.activeSession.appshot_id,
          snapshot_id: this.activeSession.snapshot_id,
          early_read_holds: this.earlyReadHolds
        });
        return wrap(
          this.sessionResult({
            includeControls: action.include_controls ?? true,
            propose: {
              command_id: cmd.id,
              status: "verified",
              verified,
              skipped: []
            }
          })
        );
      }
    }
  }
}
