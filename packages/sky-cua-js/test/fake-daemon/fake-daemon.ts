import { createServer, type Socket, type Server } from "node:net";
import { Buffer } from "node:buffer";
import { unlinkSync } from "node:fs";

import {
  HEALTH_CAPABILITIES,
  type HealthResponse
} from "../../src/protocol/generated";
import type { TransportRequest, TransportResponse } from "../../src/window-action";

export type FakeDaemonRequest = {
  request: TransportRequest;
  socket: Socket;
};

export type FakeDaemonOptions = {
  onRequest?: (request: FakeDaemonRequest) => Promise<TransportResponse | undefined> | TransportResponse | undefined;
  fragmentResponses?: boolean;
  defaultHealth?: Partial<HealthResponse>;
};

export class FakeDaemon {
  readonly path: string;
  readonly requests: TransportRequest[] = [];
  readonly connectionIds: Socket[] = [];
  private readonly closedSockets = new WeakSet<Socket>();
  private readonly options: FakeDaemonOptions;
  private server: Server | undefined;

  constructor(path: string, options: FakeDaemonOptions = {}) {
    this.path = path;
    this.options = options;
  }

  async start(): Promise<void> {
    try {
      unlinkSync(this.path);
    } catch {
      // The test socket normally does not exist yet.
    }
    this.server = createServer((socket) => this.handleConnection(socket));
    await new Promise<void>((resolve, reject) => {
      this.server?.once("error", reject);
      this.server?.listen(this.path, resolve);
    });
  }

  async close(): Promise<void> {
    for (const socket of this.connectionIds) {
      socket.destroy();
    }
    await new Promise<void>((resolve) => {
      if (this.server === undefined) {
        resolve();
        return;
      }
      this.server.close(() => resolve());
    });
    this.server = undefined;
    try {
      unlinkSync(this.path);
    } catch {
      // The server may already have removed the socket.
    }
  }

  private handleConnection(socket: Socket): void {
    this.connectionIds.push(socket);
    socket.on("error", () => {});
    socket.once("close", () => {
      this.closedSockets.add(socket);
    });
    let buffer = "";
    socket.on("data", (chunk: Uint8Array) => {
      buffer += Buffer.from(chunk).toString("utf8");
      while (true) {
        const newline = buffer.indexOf("\n");
        if (newline < 0) {
          return;
        }
        const line = buffer.slice(0, newline);
        buffer = buffer.slice(newline + 1);
        const request = JSON.parse(line) as TransportRequest;
        this.requests.push(request);
        void this.respond(socket, request);
      }
    });
  }

  private async respond(socket: Socket, request: TransportRequest): Promise<void> {
    const custom = this.options.onRequest;
    let response = custom === undefined ? undefined : await custom({ request, socket });
    if (response === undefined && request.type === "health") {
      response = {
        type: "health",
        ok: true,
        protocol_version: 1,
        service_version: "0.1.0",
        capabilities: [...HEALTH_CAPABILITIES],
        service_socket: this.path,
        ...this.options.defaultHealth
      };
    }
    if (response === undefined) {
      response = defaultResponse(request);
    }
    if (this.closedSockets.has(socket)) {
      return;
    }
    const encoded = `${JSON.stringify(response)}\n`;
    if (this.options.fragmentResponses === true) {
      for (const byte of Buffer.from(encoded)) {
        socket.write(Buffer.from([byte]));
      }
    } else {
      socket.write(encoded);
    }
  }
}

function defaultResponse(request: TransportRequest): TransportResponse {
  switch (request.type) {
    case "mac_action":
      return {
        type: "mac_action",
        session_id: request.context.session_id,
        turn_id: request.context.turn_id,
        snapshot_id: request.snapshot_id,
        outcome: { success: true, message: "sent", code: "Completed", diagnostics: [] }
      };
    case "list_windows":
      return { type: "list_windows", windows: [], diagnostics: [] };
    case "mac_appshot":
      return { type: "error", code: "InvalidRequest", message: "Mac fixture missing" };
    case "get_screenshot":
      return {
        type: "get_screenshot",
        ok: true,
        screenshots: []
      };
    case "cancel_turn":
      return {
        type: "cancel_turn",
        ok: true,
        session_id: request.session_id,
        turn_id: request.turn_id,
        status: "cancel_requested"
      };
    case "health":
      return {
        type: "health",
        ok: true,
        protocol_version: 1,
        service_version: "0.1.0",
        capabilities: [...HEALTH_CAPABILITIES],
        service_socket: "fake"
      };
    case "activate_window":
      return {
        type: "activate_window",
        outcome: {
          success: true,
          message: "window activated",
          code: "Activated",
          diagnostics: []
        }
      };
    case "appshot_capture":
      return {
        type: "appshot_capture",
        result: {
          request_id: request.request_id,
          application: { name: "Fixture", window_id: "fixture-window" },
          image: {
            path: "/tmp/appshot.webp",
            mime_type: "image/webp",
            size_bytes: 1,
            dimensions: { width: 1, height: 1 }
          },
          ax_status: "empty",
          capture_scope: "window",
          capture_backend: "portal_pipe_wire",
          diagnostics: []
        }
      };
    case "mac_compact_map":
      return {
        type: "mac_compact_map",
        session_id: request.context.session_id,
        turn_id: request.context.turn_id,
        window: request.target ?? { window_id: "34", pid: 77 },
        update: { kind: "reset" },
        ax_round_trips: 1
      };
    case "mac_menu":
      return {
        type: "mac_menu",
        session_id: request.context.session_id,
        turn_id: request.context.turn_id,
        snapshot_id: request.snapshot_id,
        menu: { menu_id: "menu", focused: true, complete: true, commands: [] }
      };
    case "mac_operator_session":
      return {
        type: "mac_operator_session",
        session_id: request.context.session_id,
        turn_id: request.context.turn_id,
        result: {
          session_id: "op-1",
          caller_token: "tok-1",
          mode: "full",
          phase: "ready",
          basis: { observation: 1, intent: 0, control: 1 },
          window: { window_id: "34", pid: 77 },
          events: [],
          last_seq: 1,
          missed_events: 0
        }
      };
    case "mac_guidance":
      return {
        type: "mac_guidance",
        session_id: request.context.session_id,
        turn_id: request.context.turn_id,
        result: {
          op: request.action.op,
          accepted: true,
          session_id: "gd-1",
          ...(request.action.op === "open" ? { caller_token: "gd-tok-1" } : {}),
          capture_protection: "window_server_exclusion",
          host: {
            available: true,
            visible_overlay: false,
            click_through: true,
            capture_hidden: false,
            screen_locked: false,
            permission_lost: false,
            reduced_motion: false,
            active_mark_count: 0
          },
          marks: [],
          timing: { service_us: 100 },
          diagnostics: []
        }
      };
    default:
      return {
        type: request.type,
        ok: true,
        session_id: request.context.session_id,
        turn_id: request.context.turn_id
      };
  }
}
