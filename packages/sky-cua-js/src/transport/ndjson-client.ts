import { Buffer } from "node:buffer";
import { createConnection, type Socket } from "node:net";

import {
  CANCEL_TURN_STATUSES,
  MAX_FRAME_BYTES,
  type ActionType,
  type CuaJsCapability,
  type RequestContext,
  type ServiceRequest
} from "../protocol/generated";
import { SkyCuaError, errorFromService } from "../errors";
import { serviceEndpoint } from "./endpoint";
import { isServiceError, requireCapabilities, validateHealth } from "./health";
import type { SkyConfig } from "../config";
import type { TransportRequest, TransportResponse } from "../window-action";

export class NdjsonDisconnectError extends Error {
  readonly connected: boolean;
  readonly wrote: boolean;

  constructor(message: string, options: { connected: boolean; wrote: boolean; cause?: unknown }) {
    super(message, { cause: options.cause });
    this.name = "NdjsonDisconnectError";
    this.connected = options.connected;
    this.wrote = options.wrote;
  }
}

export class NdjsonConnection {
  private readonly socket: Socket;
  private readonly connected: boolean;
  private inFlight = false;
  private closed = false;
  private broken = false;

  private constructor(socket: Socket, connected: boolean) {
    this.socket = socket;
    this.connected = connected;
    this.socket.on("error", () => {
      this.broken = true;
    });
    this.socket.once("close", () => {
      this.closed = true;
    });
  }

  static async connect(endpoint: string): Promise<NdjsonConnection> {
    let settled = false;
    let socket: Socket | undefined;
    return await new Promise<NdjsonConnection>((resolve, reject) => {
      const onConnect = (): void => {
        if (settled || socket === undefined) {
          return;
        }
        settled = true;
        socket.off("error", onError);
        socket.off("close", onClose);
        resolve(new NdjsonConnection(socket, true));
      };
      const onError = (cause: unknown): void => {
        if (settled) {
          return;
        }
        settled = true;
        reject(
          new NdjsonDisconnectError(`Unable to connect to sky-cua service at ${endpoint}.`, {
            connected: false,
            wrote: false,
            cause
          })
        );
      };
      const onClose = (): void => {
        if (settled) {
          return;
        }
        settled = true;
        reject(
          new NdjsonDisconnectError(`Sky-cua service closed before connecting to ${endpoint}.`, {
            connected: false,
            wrote: false
          })
        );
      };
      socket = createConnection({ path: endpoint });
      socket.once("connect", onConnect);
      socket.once("error", onError);
      socket.once("close", onClose);
    });
  }

  get disconnected(): boolean {
    return this.closed || this.broken;
  }

  async request(request: TransportRequest, onWrite?: () => void): Promise<TransportResponse>;
  async request<TResponse extends { type: string }>(request: { type: string }): Promise<TResponse>;
  async request<TResponse extends { type: string } = TransportResponse>(
    request: { type: string },
    onWrite?: () => void
  ): Promise<TResponse> {
    if (this.disconnected) {
      throw new NdjsonDisconnectError("Sky-cua service socket is already closed.", {
        connected: this.connected,
        wrote: false
      });
    }
    if (this.inFlight) {
      throw new Error("NDJSON service connections allow only one in-flight request.");
    }
    this.inFlight = true;
    const line = `${JSON.stringify(request)}\n`;
    const lineBytes = Buffer.byteLength(line);
    if (lineBytes > MAX_FRAME_BYTES) {
      this.inFlight = false;
      throw new SkyCuaError(
        "SKY_CUA_FRAME_TOO_LARGE",
        `Sky-cua request frame is ${lineBytes} bytes; the limit is ${MAX_FRAME_BYTES}.`
      );
    }

    return await new Promise<TResponse>((resolve, reject) => {
      const segments: Buffer[] = [];
      let bufferedBytes = 0;
      let wrote = false;
      let settled = false;

      const cleanup = (): void => {
        this.socket.off("data", onData);
        this.socket.off("error", onError);
        this.socket.off("close", onClose);
        this.inFlight = false;
      };
      const fail = (error: unknown): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        reject(error);
      };
      const onError = (cause: unknown): void => {
        fail(
          new NdjsonDisconnectError("Sky-cua service socket reported an error.", {
            connected: this.connected,
            wrote,
            cause
          })
        );
      };
      const onClose = (): void => {
        fail(
          new NdjsonDisconnectError("Sky-cua service socket closed before a complete response.", {
            connected: this.connected,
            wrote
          })
        );
      };
      const onData = (chunk: Uint8Array): void => {
        if (settled) {
          return;
        }
        const incoming = Buffer.from(chunk);
        const newline = incoming.indexOf(0x0a);
        if (newline < 0) {
          bufferedBytes += incoming.length;
          if (bufferedBytes >= MAX_FRAME_BYTES) {
            this.socket.destroy();
            fail(
              new SkyCuaError(
                "SKY_CUA_FRAME_TOO_LARGE",
                `Sky-cua response frame exceeds ${MAX_FRAME_BYTES} bytes.`
              )
            );
            return;
          }
          segments.push(incoming);
          return;
        }

        const frameBytes = bufferedBytes + newline + 1;
        if (frameBytes > MAX_FRAME_BYTES) {
          this.socket.destroy();
          fail(
            new SkyCuaError(
              "SKY_CUA_FRAME_TOO_LARGE",
              `Sky-cua response frame is ${frameBytes} bytes; the limit is ${MAX_FRAME_BYTES}.`
            )
          );
          return;
        }

        const finalSegment = incoming.subarray(0, newline);
        let frameBuffer: Buffer;
        if (segments.length === 0) {
          frameBuffer = finalSegment;
        } else if (segments.length === 1 && finalSegment.length === 0) {
          frameBuffer = segments[0]!;
        } else {
          const frameSegments = finalSegment.length === 0
            ? segments
            : [...segments, finalSegment];
          frameBuffer = Buffer.concat(frameSegments);
        }

        let parsed: unknown;
        try {
          parsed = JSON.parse(frameBuffer.toString("utf8")) as unknown;
        } catch (cause) {
          this.socket.destroy();
          fail(
            new SkyCuaError("SKY_CUA_INVALID_REQUEST", "Sky-cua service returned malformed JSON.", {
              cause
            })
          );
          return;
        }
        if (
          typeof parsed !== "object" ||
          parsed === null ||
          typeof (parsed as { type?: unknown }).type !== "string"
        ) {
          this.socket.destroy();
          fail(
            new SkyCuaError(
              "SKY_CUA_INVALID_REQUEST",
              "Sky-cua service returned a response without a type."
            )
          );
          return;
        }
        settled = true;
        cleanup();
        resolve(parsed as TResponse);
      };

      this.socket.on("data", onData);
      this.socket.once("error", onError);
      this.socket.once("close", onClose);
      try {
        wrote = true;
        onWrite?.();
        this.socket.write(line);
      } catch (cause) {
        wrote = false;
        onError(cause);
      }
    });
  }

  close(): void {
    this.closed = true;
    this.socket.destroy();
    this.inFlight = false;
  }
}

type RequestState = {
  drain?: Promise<void>;
  active: boolean;
  cancelled: boolean;
  wrote: boolean;
};

type RequestOptions = {
  context?: RequestContext;
  requiredCapabilities?: readonly CuaJsCapability[];
  signal?: AbortSignal;
};

const DEFAULT_CANCEL_WAIT_MS = 1_000;
const ACTION_TYPES = new Set<ActionType>([
  "click",
  "drag",
  "move",
  "press_key",
  "scroll",
  "type_text"
]);
const CANCEL_TURN_STATUS_SET = new Set(CANCEL_TURN_STATUSES);

export class SkyCuaTransport {
  private readonly endpoint: string;
  private actionConnection: NdjsonConnection | undefined;
  private health: ReturnType<typeof validateHealth> | undefined;
  private actionTail: Promise<void> = Promise.resolve();

  constructor(config?: SkyConfig) {
    this.endpoint = serviceEndpoint(config);
  }

  async request(request: TransportRequest, options: RequestOptions = {}): Promise<TransportResponse> {
    const state: RequestState = { active: false, cancelled: false, wrote: false };
    const prior = this.actionTail;
    const run = () => {
      state.active = true;
      return this.performAction(request, options, state);
    };
    const isMacMutation =
      request.type === "mac_action" ||
      (request.type === "mac_operator_session" && request.action.op === "propose");
    const timed = (work: typeof run) =>
      this.withDeadline(work, request.type, isMacMutation, options.context, state, options.signal);
    // Darwin observations can expire while waiting. Legacy desktop calls
    // retain their negotiated budget starting when they own the connection.
    const mac =
      request.type === "mac_action" ||
      request.type === "mac_appshot" ||
      request.type === "mac_compact_map" ||
      request.type === "mac_operator_session" ||
      request.type === "mac_guidance" ||
      request.type === "list_windows";
    const queued = mac
      ? timed(() => prior.then(run))
      : prior.then(() => options.context === undefined ? run() : timed(run));
    // A queued caller can expire first. Keep the active request's slot
    // reserved and let the next live caller proceed only after both settle.
    const done = queued.then(
      () => undefined,
      () => undefined
    );
    this.actionTail = prior.then(() => done).then(() => state.drain);
    return queued;
  }

  async cancelTurn(
    context: RequestContext,
    reason: string,
    signal?: AbortSignal
  ): Promise<Extract<TransportResponse, { type: "cancel_turn" }>> {
    if (
      context.session_id.length === 0 ||
      context.turn_id.length === 0
    ) {
      throw new SkyCuaError(
        "SKY_CUA_CANCEL_TURN_INVALID_CONTEXT",
        "CancelTurn requires non-empty session_id and turn_id."
      );
    }
    if (reason.length === 0 || reason.length > 256) {
      throw new SkyCuaError(
        "SKY_CUA_CANCEL_TURN_INVALID_REASON",
        "CancelTurn reason must contain between 1 and 256 characters."
      );
    }
    const request: ServiceRequest = {
      type: "cancel_turn",
      session_id: context.session_id,
      turn_id: context.turn_id,
      reason
    };
    let lastFailure: NdjsonDisconnectError | undefined;
    for (let attempt = 0; attempt < 2; attempt += 1) {
      let connection: NdjsonConnection | undefined;
      const stop = () => connection?.close();
      try {
        connection = await NdjsonConnection.connect(this.endpoint);
        // A late control connection must never cancel a later use of this turn.
        signal?.throwIfAborted();
        signal?.addEventListener("abort", stop, { once: true });
        const response = await connection.request(request);
        if (isServiceError(response)) {
          if (response.retry === "safe_after_reconnect" && attempt === 0) {
            continue;
          }
          throw errorFromService(response);
        }
        if (
          response.type !== "cancel_turn" ||
          response.ok !== true ||
          response.session_id !== context.session_id ||
          response.turn_id !== context.turn_id ||
          !CANCEL_TURN_STATUS_SET.has(response.status)
        ) {
          throw new SkyCuaError(
            "SKY_CUA_INVALID_REQUEST",
            "Sky-cua service returned an invalid CancelTurn response."
          );
        }
        return response;
      } catch (error) {
        if (!(error instanceof NdjsonDisconnectError)) {
          throw error;
        }
        lastFailure = error;
        if (error.wrote || attempt === 1) {
          break;
        }
      } finally {
        signal?.removeEventListener("abort", stop);
        connection?.close();
      }
    }
    throw this.mapDisconnect(lastFailure ?? new NdjsonDisconnectError("CancelTurn disconnected.", {
      connected: false,
      wrote: false
    }), "cancel_turn");
  }

  close(): void {
    this.dropActionConnection();
  }

  private async performAction(
    request: TransportRequest,
    options: RequestOptions,
    state: RequestState
  ): Promise<TransportResponse> {
    if (state.cancelled) {
      throw new SkyCuaError(
        "SKY_CUA_TURN_CANCELLED",
        "The sky-cua turn was cancelled before the action started.",
        {
          session_id: options.context?.session_id,
          turn_id: options.context?.turn_id
        }
      );
    }
    let lastFailure: NdjsonDisconnectError | undefined;
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        const health = await this.ensureHealth(state);
        if (state.cancelled) throw new SkyCuaError("SKY_CUA_TURN_CANCELLED", "Cancelled before dispatch.");
        if (options.requiredCapabilities !== undefined) {
          requireCapabilities(health, options.requiredCapabilities);
        }
        // Use the very connection whose capabilities we negotiated. An
        // expired health probe must never resume on a later turn's socket.
        const connection = this.actionConnection!;
        const response = await connection.request(request, () => { state.wrote = true; }).catch((error: unknown) => {
          const isMacMutation =
            request.type === "mac_action" ||
            (request.type === "mac_operator_session" && request.action.op === "propose");
          if (!state.cancelled && isMacMutation && state.wrote) {
            this.dropActionConnection();
            throw this.unknownOutcome(request.context, error);
          }
          throw error;
        });
        if (isServiceError(response)) {
          if (
            request.type === "mac_action" ||
            request.type === "mac_compact_map" ||
            request.type === "mac_operator_session" ||
            request.type === "mac_guidance"
          ) {
            // Protocol v1 serializes errors as {type, code, message}. There
            // is one outstanding request on this connection. If a peer
            // supplies correlation fields, require both to agree.
            const { session_id, turn_id } = request.context;
            const correlated = response.session_id !== undefined || response.turn_id !== undefined;
            if ((correlated && (response.session_id !== session_id || response.turn_id !== turn_id)) ||
                typeof response.code !== "string" || typeof response.message !== "string") {
              throw this.unknownOutcome(request.context);
            }
            throw errorFromService({ ...response, session_id, turn_id, retry: "never" });
          }
          if (
            response.retry === "safe_after_reconnect" &&
            attempt === 0 &&
            !state.cancelled
          ) {
            this.dropActionConnection();
            continue;
          }
          throw errorFromService(response);
        }
        this.validateActionResponse(request, response);
        return response;
      } catch (error) {
        if (state.cancelled || !(error instanceof NdjsonDisconnectError)) {
          throw error;
        }
        lastFailure = error;
        this.dropActionConnection();
        if (error.wrote || attempt === 1) {
          break;
        }
      }
    }
    throw this.mapDisconnect(
      lastFailure ?? new NdjsonDisconnectError("Sky-cua action disconnected.", {
        connected: false,
        wrote: false
      }),
      request.type,
      options.context
    );
  }

  private async ensureHealth(state: RequestState): Promise<ReturnType<typeof validateHealth>> {
    // A cached refusal can prevent the write that would otherwise detect a dead peer.
    if (this.actionConnection?.disconnected) {
      this.dropActionConnection();
    }
    if (this.actionConnection !== undefined && this.health !== undefined) {
      return this.health;
    }
    let lastFailure: NdjsonDisconnectError | undefined;
    for (let attempt = 0; attempt < 2; attempt += 1) {
      try {
        const connection = await this.getActionConnection(state);
        const response = await connection.request({ type: "health" });
        if (state.cancelled) throw new SkyCuaError("SKY_CUA_TURN_CANCELLED", "Expired health probe.");
        this.health = validateHealth(response);
        return this.health;
      } catch (error) {
        if (state.cancelled) throw error;
        if (!(error instanceof NdjsonDisconnectError)) {
          this.dropActionConnection();
          throw error;
        }
        lastFailure = error;
        this.dropActionConnection();
        if (!error.wrote && attempt === 0) {
          continue;
        }
        break;
      }
    }
    throw this.mapDisconnect(
      lastFailure ?? new NdjsonDisconnectError("Sky-cua health disconnected.", {
        connected: false,
        wrote: false
      }),
      "health"
    );
  }

  private async getActionConnection(state: RequestState): Promise<NdjsonConnection> {
    if (this.actionConnection !== undefined) {
      return this.actionConnection;
    }
    const connection = await NdjsonConnection.connect(this.endpoint);
    if (state.cancelled) {
      connection.close();
      throw new SkyCuaError("SKY_CUA_TURN_CANCELLED", "Expired connection attempt.");
    }
    this.actionConnection = connection;
    return this.actionConnection;
  }

  private dropActionConnection(): void {
    this.actionConnection?.close();
    this.actionConnection = undefined;
    this.health = undefined;
  }

  private mapDisconnect(
    failure: NdjsonDisconnectError,
    requestType: string,
    context?: RequestContext
  ): SkyCuaError {
    if (requestType === "health" || !failure.connected) {
      return new SkyCuaError(
        "SKY_CUA_SERVICE_RESTART_REQUIRED",
        "The sky-cua service socket is unavailable; the host-owned service must be restarted.",
        { retry: "caller_must_restart_service", cause: failure }
      );
    }
    const nonIdempotentMutation = new Set([
      "click",
      "drag",
      "press_key",
      "scroll",
      "type_text"
    ]);
    if (nonIdempotentMutation.has(requestType) && failure.wrote) {
      return new SkyCuaError(
        "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
        "The action may have completed before the service disconnected.",
        {
          session_id: context?.session_id,
          turn_id: context?.turn_id,
          cause: failure
        }
      );
    }
    return new SkyCuaError(
      "SKY_CUA_SERVICE_DISCONNECTED",
      "The sky-cua service connection closed before a complete response.",
      {
        retry: "never",
        session_id: context?.session_id,
        turn_id: context?.turn_id,
        cause: failure
      }
    );
  }

  private async withDeadline(
    operation: () => Promise<TransportResponse>,
    type: TransportRequest["type"],
    isMacMutation: boolean,
    context: RequestContext | undefined,
    state: RequestState,
    signal?: AbortSignal
  ): Promise<TransportResponse> {
    const deadlineMs = context?.deadline_ms ?? 30_000;
    return await new Promise<TransportResponse>((resolve, reject) => {
      let settled = false;
      let timer: ReturnType<typeof setTimeout> | undefined;
      const cleanup = (): void => {
        if (timer !== undefined) {
          clearTimeout(timer);
        }
        signal?.removeEventListener("abort", onAbort);
      };
      const finish = (callback: () => void): void => {
        if (settled) {
          return;
        }
        settled = true;
        cleanup();
        callback();
      };
      const cancellationError = (reason: "deadline" | "cancelled"): SkyCuaError =>
        new SkyCuaError(
          reason === "deadline" ? "SKY_CUA_DEADLINE_EXCEEDED" : "SKY_CUA_TURN_CANCELLED",
          reason === "deadline"
            ? `The sky-cua action exceeded its ${deadlineMs}ms deadline.`
            : "The sky-cua turn was cancelled.",
          { session_id: context?.session_id, turn_id: context?.turn_id }
        );
      let original: Promise<TransportResponse>;
      const cancelAndReject = (reason: "deadline" | "cancelled"): void => {
        if (settled || state.cancelled) {
          return;
        }
        state.cancelled = true;
        const draining =
          state.wrote &&
          (type === "mac_action" ||
            type === "mac_appshot" ||
            type === "mac_compact_map" ||
            type === "mac_operator_session" ||
            type === "mac_guidance");
        if (draining) {
          // CancelTurn acknowledges the signal, not release of the turn ID.
          // Let the caller return promptly but keep the queue reserved until
          // this response arrives, including any overlay or button cleanup.
          state.drain = this.drainMacReply(original, deadlineMs);
        } else if (state.active) {
          this.dropActionConnection();
        }
        if (!context || !state.wrote) {
          finish(() => reject(cancellationError(reason)));
          return;
        }
        if (draining) {
          const error = cancellationError(reason);
          const failure = isMacMutation ? this.unknownOutcome(context, error) : error;
          if (type === "mac_guidance" && !this.health?.capabilities.includes("turn.cancel")) {
            this.dropActionConnection();
            finish(() => reject(failure));
            return;
          }
          void this.waitForCancel(context, reason).catch(() => false).then((registered) => {
            // CancelTurn can reach the daemon before dispatch registration.
            // In that case EOF still cancels this specific request.
            if (!registered) this.dropActionConnection();
            finish(() => reject(failure));
          });
          return;
        }
        void this.waitForCancel(context, reason).then(
          () => finish(() => reject(cancellationError(reason))),
          (error: unknown) => finish(() => reject(error))
        );
      };
      const onAbort = (): void => cancelAndReject("cancelled");
      if (signal?.aborted === true) {
        onAbort();
        return;
      }
      signal?.addEventListener("abort", onAbort, { once: true });
      timer = setTimeout(() => cancelAndReject("deadline"), deadlineMs);
      original = operation();
      original.then(
        (response) => {
          if (state.cancelled) {
            return;
          }
          finish(() => resolve(response));
        },
        (error: unknown) => {
          if (state.cancelled) {
            return;
          }
          finish(() => reject(error));
        }
      );
    });
  }

  private async drainMacReply(original: Promise<TransportResponse>, deadlineMs: number): Promise<void> {
    // A hung peer must not permanently block later calls. Closing the
    // dispatch socket signals the same turn in the daemon.
    const timer = setTimeout(() => this.dropActionConnection(), deadlineMs + DEFAULT_CANCEL_WAIT_MS);
    try {
      await original;
    } catch (error) {
      if (error instanceof NdjsonDisconnectError) this.dropActionConnection();
    } finally {
      clearTimeout(timer);
    }
  }

  private async waitForCancel(context: RequestContext, reason: "deadline" | "cancelled"): Promise<boolean> {
    const controller = new AbortController();
    const timer = setTimeout(() => controller.abort(), DEFAULT_CANCEL_WAIT_MS);
    try {
      const cancellation = this.cancelTurn(context, reason === "deadline" ? "deadline" : "user_cancelled", controller.signal);
      return await Promise.race([
        cancellation.then(reply => reply.status !== "not_found"),
        new Promise<false>(resolve => controller.signal.addEventListener("abort", () => resolve(false)))
      ]);
    } finally {
      clearTimeout(timer);
    }
  }

  private unknownOutcome(context: RequestContext, cause?: unknown): SkyCuaError {
    return new SkyCuaError(
      "SKY_CUA_ACTION_OUTCOME_UNKNOWN",
      "The Mac action may have been delivered. Observe the window again before taking further action.",
      { session_id: context.session_id, turn_id: context.turn_id, cause }
    );
  }

  private validateActionResponse(request: TransportRequest, response: TransportResponse): void {
    if (request.type === "mac_action") {
      if (response.type !== "mac_action" || response.session_id !== request.context.session_id ||
          response.turn_id !== request.context.turn_id || response.snapshot_id !== request.snapshot_id) {
        throw this.unknownOutcome(request.context);
      }
      return;
    }
    if (request.type === "mac_compact_map") {
      if (
        response.type !== "mac_compact_map" ||
        response.session_id !== request.context.session_id ||
        response.turn_id !== request.context.turn_id
      ) {
        throw new SkyCuaError(
          "SKY_CUA_INVALID_REQUEST",
          "The sky-cua service returned an invalid or mismatched compact map response."
        );
      }
      return;
    }
    if (request.type === "mac_operator_session") {
      if (
        response.type !== "mac_operator_session" ||
        response.session_id !== request.context.session_id ||
        response.turn_id !== request.context.turn_id ||
        typeof response.result !== "object" ||
        response.result === null
      ) {
        throw request.action.op === "propose"
          ? this.unknownOutcome(request.context)
          : new SkyCuaError(
              "SKY_CUA_INVALID_REQUEST",
              "The sky-cua service returned an invalid or mismatched operator session response."
            );
      }
      return;
    }
    if (request.type === "mac_guidance") {
      if (
        response.type !== "mac_guidance" ||
        response.session_id !== request.context.session_id ||
        response.turn_id !== request.context.turn_id ||
        typeof response.result !== "object" ||
        response.result === null ||
        response.result.op !== request.action.op
      ) {
        throw new SkyCuaError(
          "SKY_CUA_INVALID_REQUEST",
          "The sky-cua service returned an invalid or mismatched guidance response."
        );
      }
      return;
    }
    if (!ACTION_TYPES.has(request.type as ActionType)) {
      return;
    }
    const actionRequest = request as Extract<ServiceRequest, { type: ActionType }>;
    if (
      response.type !== actionRequest.type ||
      response.ok !== true ||
      !("session_id" in response) ||
      response.session_id !== actionRequest.context.session_id ||
      !("turn_id" in response) ||
      response.turn_id !== actionRequest.context.turn_id
    ) {
      throw new SkyCuaError(
        "SKY_CUA_INVALID_REQUEST",
        "The sky-cua service returned an invalid or mismatched action response."
      );
    }
  }
}
