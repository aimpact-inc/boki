import { DurableObject } from "cloudflare:workers";
import {
  decodeBase64Url,
  encodeBase64Url,
  verifyHostHello,
} from "./crypto";
import {
  parseWakeTarget,
  sendWake,
  type WakeProvider,
  type WakeReason,
  type WakeTarget,
} from "./wake";

export const RELAY_VERSION = 1;
export const MAX_PHONES_PER_ROOM = 16;
export const HOST_AUTH_TIMEOUT_MS = 10_000;
export const PAIR_TIMEOUT_MS = 10_000;
const MAX_HOST_HELLO_BYTES = 4_096;
const MAX_PENDING_UNAUTH_HOSTS = 8;
const MAX_CLOSE_REASON_BYTES = 123;

const TEXT_ENCODER = new TextEncoder();

const ROOM_PATH_RE = /^\/relay\/v1\/room\/([A-Za-z0-9_-]{43})\/(host|remote\/v1\/ws)$/;

interface HostAttachment {
  role: "host";
  authed: boolean;
  hostKeyId: string;
  instanceId: string | null;
  sessionId: string | null;
  superseded: boolean;
  authDeadlineMs: number | null;
}

interface PhoneAttachment {
  role: "phone";
  connId: string;
  hostSessionId: string;
  closedByHost?: boolean;
}

type SocketAttachment = HostAttachment | PhoneAttachment;

interface ActiveHost {
  ws: WebSocket;
  attachment: HostAttachment & { authed: true; instanceId: string; sessionId: string };
}

interface PendingPair {
  hostSessionId: string;
  timer: ReturnType<typeof setTimeout>;
  resolve: (result: PairRelayResult) => void;
}

export type PairRelayResult =
  | { kind: "offline" }
  | { kind: "timeout" }
  | {
      kind: "response";
      status: number;
      retryAfterSecs: number | null;
      body: string;
    };

interface WakeTargetRow extends Record<string, SqlStorageValue> {
  provider: string;
  endpoint: string;
  opaque_token: string;
}

function jsonResponse(body: unknown, status: number): Response {
  return Response.json(body, {
    status,
    headers: {
      "Cache-Control": "no-store",
    },
  });
}

function truncateUtf8(input: string, maxBytes: number): string {
  if (TEXT_ENCODER.encode(input).byteLength <= maxBytes) {
    return input;
  }
  let end = input.length;
  while (end > 0) {
    const slice = input.slice(0, end);
    if (TEXT_ENCODER.encode(slice).byteLength <= maxBytes) {
      return slice;
    }
    end -= 1;
  }
  return "";
}

function sanitizeCloseCode(code: number): number {
  if (
    !Number.isInteger(code) ||
    code < 1000 ||
    code >= 5000 ||
    code === 1004 ||
    code === 1005 ||
    code === 1006 ||
    code === 1015
  ) {
    return 1000;
  }
  return code;
}

function safeClose(ws: WebSocket, code: number, reason: string): void {
  try {
    ws.close(sanitizeCloseCode(code), truncateUtf8(reason, MAX_CLOSE_REASON_BYTES));
  } catch {
    // Socket may already be closing or closed.
  }
}

function safeSendJson(ws: WebSocket, payload: unknown): boolean {
  try {
    ws.send(JSON.stringify(payload));
    return true;
  } catch {
    return false;
  }
}

function isObjectRecord(value: unknown): value is Record<string, unknown> {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

/**
 * Per-host Durable Object relay using WebSocket Hibernation.
 * Persists only wake_target metadata in SQLite; never persists conversation
 * plaintext, decryption keys, or frame payloads.
 */
export class RelayRoom extends DurableObject<Env> {
  private readonly pendingPairs = new Map<string, PendingPair>();

  constructor(ctx: DurableObjectState, env: Env) {
    super(ctx, env);
    this.ctx.blockConcurrencyWhile(async () => {
      this.ctx.storage.sql.exec(`
        CREATE TABLE IF NOT EXISTS wake_target (
          id INTEGER PRIMARY KEY CHECK (id = 1),
          provider TEXT NOT NULL,
          endpoint TEXT NOT NULL,
          opaque_token TEXT NOT NULL,
          updated_at_ms INTEGER NOT NULL
        )
      `);
    });
  }

  override async fetch(request: Request): Promise<Response> {
    const url = new URL(request.url);
    const match = ROOM_PATH_RE.exec(url.pathname);
    if (!match) {
      return jsonResponse({ error: "not_found" }, 404);
    }

    const hostKeyId = match[1]!;
    const route = match[2]!;
    if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
      return jsonResponse({ error: "upgrade_required" }, 426);
    }

    if (route === "host") {
      return this.acceptHostSocket(hostKeyId);
    }
    return this.acceptPhoneSocket(hostKeyId);
  }

  async forwardPair(hostKeyId: string, body: string): Promise<PairRelayResult> {
    const activeHost = this.getActiveHost();
    if (!activeHost) {
      this.triggerWakeIfRegistered(hostKeyId, "pair_request");
      return { kind: "offline" };
    }

    const reqId = crypto.randomUUID();
    return new Promise<PairRelayResult>((resolve) => {
      const timer = setTimeout(() => {
        const pending = this.pendingPairs.get(reqId);
        if (!pending) {
          return;
        }
        this.pendingPairs.delete(reqId);
        pending.resolve({ kind: "timeout" });
      }, PAIR_TIMEOUT_MS);

      this.pendingPairs.set(reqId, {
        hostSessionId: activeHost.attachment.sessionId,
        timer,
        resolve,
      });

      const sent = safeSendJson(activeHost.ws, {
        type: "pair_request",
        reqId,
        body,
      });
      if (!sent) {
        clearTimeout(timer);
        this.pendingPairs.delete(reqId);
        this.triggerWakeIfRegistered(hostKeyId, "pair_request");
        resolve({ kind: "offline" });
      }
    });
  }

  override async webSocketMessage(
    ws: WebSocket,
    message: string | ArrayBuffer,
  ): Promise<void> {
    const attachment = ws.deserializeAttachment() as SocketAttachment | null;
    if (!attachment) {
      safeClose(ws, 1011, "missing_attachment");
      return;
    }

    if (attachment.role === "host") {
      await this.handleHostMessage(ws, attachment, message);
      return;
    }
    this.handlePhoneMessage(ws, attachment, message);
  }

  override async webSocketClose(
    ws: WebSocket,
    code: number,
    reason: string,
    _wasClean: boolean,
  ): Promise<void> {
    const attachment = ws.deserializeAttachment() as SocketAttachment | null;
    if (attachment?.role === "host") {
      if (attachment.authed && !attachment.superseded && attachment.sessionId) {
        this.failPendingPairs(attachment.sessionId, { kind: "offline" });
        this.closePhonesForSession(attachment.sessionId, 1012, "host_offline");
      }
      await this.rescheduleAuthAlarm();
    } else if (attachment?.role === "phone") {
      if (!attachment.closedByHost) {
        const activeHost = this.getActiveHost();
        if (activeHost && activeHost.attachment.sessionId === attachment.hostSessionId) {
          safeSendJson(activeHost.ws, {
            type: "phone_close",
            connId: attachment.connId,
            code: sanitizeCloseCode(code),
            reason: reason ?? "",
          });
        }
      }
    }
    safeClose(ws, code, reason ?? "");
  }

  override async webSocketError(ws: WebSocket, error: unknown): Promise<void> {
    const attachment = ws.deserializeAttachment() as SocketAttachment | null;
    console.error(
      JSON.stringify({
        event: "ws_error",
        role: attachment?.role ?? "unknown",
        error: error instanceof Error ? error.message : String(error),
      }),
    );

    if (attachment?.role === "host") {
      if (attachment.authed && !attachment.superseded && attachment.sessionId) {
        this.failPendingPairs(attachment.sessionId, { kind: "offline" });
        this.closePhonesForSession(attachment.sessionId, 1012, "host_offline");
      }
      await this.rescheduleAuthAlarm();
    } else if (attachment?.role === "phone") {
      if (!attachment.closedByHost) {
        const activeHost = this.getActiveHost();
        if (activeHost && activeHost.attachment.sessionId === attachment.hostSessionId) {
          safeSendJson(activeHost.ws, {
            type: "phone_close",
            connId: attachment.connId,
            code: 1011,
            reason: "socket_error",
          });
        }
      }
    }
    safeClose(ws, 1011, "socket_error");
  }

  override async alarm(): Promise<void> {
    const now = Date.now();
    for (const ws of this.ctx.getWebSockets("host")) {
      const att = ws.deserializeAttachment() as HostAttachment | null;
      if (
        att &&
        att.role === "host" &&
        !att.authed &&
        !att.superseded &&
        att.authDeadlineMs !== null &&
        now >= att.authDeadlineMs
      ) {
        ws.serializeAttachment({
          ...att,
          superseded: true,
          authDeadlineMs: null,
        } satisfies HostAttachment);
        safeClose(ws, 4001, "unauthorized_host");
      }
    }
    await this.rescheduleAuthAlarm();
  }

  private async acceptHostSocket(hostKeyId: string): Promise<Response> {
    this.evictExcessPendingHosts();

    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];
    this.ctx.acceptWebSocket(server, ["host"]);

    const attachment: HostAttachment = {
      role: "host",
      authed: false,
      hostKeyId,
      instanceId: null,
      sessionId: null,
      superseded: false,
      authDeadlineMs: Date.now() + HOST_AUTH_TIMEOUT_MS,
    };
    server.serializeAttachment(attachment);
    await this.rescheduleAuthAlarm();

    return new Response(null, { status: 101, webSocket: client });
  }

  private evictExcessPendingHosts(): void {
    const pending: Array<{ ws: WebSocket; deadline: number }> = [];
    for (const ws of this.ctx.getWebSockets("host")) {
      const att = ws.deserializeAttachment() as HostAttachment | null;
      if (att && att.role === "host" && !att.authed && !att.superseded) {
        pending.push({ ws, deadline: att.authDeadlineMs ?? 0 });
      }
    }
    if (pending.length < MAX_PENDING_UNAUTH_HOSTS) {
      return;
    }
    pending.sort((a, b) => a.deadline - b.deadline);
    const excess = pending.length - MAX_PENDING_UNAUTH_HOSTS + 1;
    for (let i = 0; i < excess; i += 1) {
      const target = pending[i]!;
      const att = target.ws.deserializeAttachment() as HostAttachment | null;
      if (att) {
        target.ws.serializeAttachment({
          ...att,
          superseded: true,
          authDeadlineMs: null,
        } satisfies HostAttachment);
      }
      safeClose(target.ws, 4001, "unauthorized_host");
    }
  }

  private acceptPhoneSocket(hostKeyId: string): Response {
    const activeHost = this.getActiveHost();
    if (!activeHost) {
      this.triggerWakeIfRegistered(hostKeyId, "phone_ws");
      return jsonResponse({ error: "host_offline" }, 503);
    }

    const activePhones = this.getAttachedPhones(activeHost.attachment.sessionId).filter(
      (ws) => !(ws.deserializeAttachment() as PhoneAttachment | null)?.closedByHost,
    );
    if (activePhones.length >= MAX_PHONES_PER_ROOM) {
      return jsonResponse({ error: "room_full" }, 429);
    }

    const pair = new WebSocketPair();
    const client = pair[0];
    const server = pair[1];
    this.ctx.acceptWebSocket(server, ["phone"]);

    const connId = crypto.randomUUID();
    const attachment: PhoneAttachment = {
      role: "phone",
      connId,
      hostSessionId: activeHost.attachment.sessionId,
    };
    server.serializeAttachment(attachment);

    if (!safeSendJson(activeHost.ws, { type: "phone_open", connId })) {
      safeClose(server, 1012, "host_offline");
      this.triggerWakeIfRegistered(hostKeyId, "phone_ws");
      return jsonResponse({ error: "host_offline" }, 503);
    }

    return new Response(null, { status: 101, webSocket: client });
  }

  private async handleHostMessage(
    ws: WebSocket,
    attachment: HostAttachment,
    message: string | ArrayBuffer,
  ): Promise<void> {
    if (attachment.superseded) {
      safeClose(ws, 4000, "superseded_by_newer_host");
      return;
    }

    if (!attachment.authed) {
      await this.handleHostHello(ws, attachment, message);
      return;
    }

    if (typeof message !== "string") {
      safeClose(ws, 1003, "expected_text_envelope");
      return;
    }

    let parsed: unknown;
    try {
      parsed = JSON.parse(message);
    } catch {
      return;
    }
    if (!isObjectRecord(parsed) || typeof parsed.type !== "string") {
      return;
    }

    const sessionId = attachment.sessionId!;
    switch (parsed.type) {
      case "host_hello":
        safeClose(ws, 4001, "unauthorized_host");
        return;

      case "ping":
        if (typeof parsed.ts === "number" && Number.isFinite(parsed.ts)) {
          safeSendJson(ws, { type: "pong", ts: parsed.ts });
        }
        return;

      case "wake_register":
        this.handleWakeRegister(ws, parsed);
        return;

      case "pair_response":
        this.handlePairResponse(sessionId, parsed);
        return;

      case "frame":
        this.handleHostFrame(sessionId, parsed);
        return;

      case "phone_close":
        this.handleHostPhoneClose(sessionId, parsed);
        return;

      default:
        return;
    }
  }

  private async handleHostHello(
    ws: WebSocket,
    attachment: HostAttachment,
    message: string | ArrayBuffer,
  ): Promise<void> {
    if (
      typeof message !== "string" ||
      TEXT_ENCODER.encode(message).byteLength > MAX_HOST_HELLO_BYTES
    ) {
      await this.rejectHostAuth(ws, attachment);
      return;
    }

    let parsed: unknown;
    try {
      parsed = JSON.parse(message);
    } catch {
      await this.rejectHostAuth(ws, attachment);
      return;
    }

    const nowMs = Date.now();
    const auth = await verifyHostHello(parsed, attachment.hostKeyId, nowMs);
    if (!auth.ok) {
      console.log(
        JSON.stringify({
          event: "host_auth_rejected",
          hostKeyId: attachment.hostKeyId,
          reason: auth.reason,
        }),
      );
      await this.rejectHostAuth(ws, attachment);
      return;
    }

    // Re-check attachment after async WebCrypto verification in case socket was closed or timed out.
    const latest = ws.deserializeAttachment() as HostAttachment | null;
    if (!latest || latest.superseded) {
      safeClose(ws, 4001, "unauthorized_host");
      return;
    }

    let supersededPrevious = false;
    for (const candidate of this.ctx.getWebSockets("host")) {
      if (candidate === ws) {
        continue;
      }
      const oldAtt = candidate.deserializeAttachment() as HostAttachment | null;
      if (!oldAtt || oldAtt.role !== "host" || !oldAtt.authed || oldAtt.superseded) {
        continue;
      }

      supersededPrevious = true;
      const oldSessionId = oldAtt.sessionId;
      candidate.serializeAttachment({
        ...oldAtt,
        authed: false,
        superseded: true,
        authDeadlineMs: null,
      } satisfies HostAttachment);

      const sameInstance = oldAtt.instanceId === auth.hello.instanceId;
      safeClose(
        candidate,
        sameInstance ? 4002 : 4000,
        sameInstance ? "reconnected_same_instance" : "superseded_by_newer_host",
      );

      if (oldSessionId) {
        this.failPendingPairs(oldSessionId, { kind: "offline" });
        this.closePhonesForSession(oldSessionId, 1012, "host_reconnected");
      }
    }

    const newSessionId = crypto.randomUUID();
    ws.serializeAttachment({
      role: "host",
      authed: true,
      hostKeyId: auth.hello.hostKeyId,
      instanceId: auth.hello.instanceId,
      sessionId: newSessionId,
      superseded: false,
      authDeadlineMs: null,
    } satisfies HostAttachment);

    await this.rescheduleAuthAlarm();

    safeSendJson(ws, {
      type: "host_ready",
      version: RELAY_VERSION,
      hostKeyId: auth.hello.hostKeyId,
      supersededPrevious,
    });
  }

  private async rejectHostAuth(
    ws: WebSocket,
    attachment: HostAttachment,
  ): Promise<void> {
    ws.serializeAttachment({
      ...attachment,
      superseded: true,
      authDeadlineMs: null,
    } satisfies HostAttachment);
    safeClose(ws, 4001, "unauthorized_host");
    await this.rescheduleAuthAlarm();
  }

  private handleWakeRegister(
    ws: WebSocket,
    parsed: Record<string, unknown>,
  ): void {
    if (!("target" in parsed)) {
      safeSendJson(ws, { type: "error", error: "invalid_wake_target" });
      return;
    }

    if (parsed.target === null) {
      this.ctx.storage.sql.exec("DELETE FROM wake_target WHERE id = 1");
      safeSendJson(ws, { type: "wake_ack", registered: false });
      return;
    }

    const target = parseWakeTarget(parsed.target);
    if (!target) {
      safeSendJson(ws, { type: "error", error: "invalid_wake_target" });
      return;
    }

    this.ctx.storage.sql.exec(
      `INSERT INTO wake_target (id, provider, endpoint, opaque_token, updated_at_ms)
       VALUES (1, ?, ?, ?, ?)
       ON CONFLICT(id) DO UPDATE SET
         provider = excluded.provider,
         endpoint = excluded.endpoint,
         opaque_token = excluded.opaque_token,
         updated_at_ms = excluded.updated_at_ms`,
      target.provider,
      target.endpoint,
      target.opaqueToken,
      Date.now(),
    );
    safeSendJson(ws, { type: "wake_ack", registered: true });
  }

  private handlePairResponse(
    senderSessionId: string,
    parsed: Record<string, unknown>,
  ): void {
    if (
      typeof parsed.reqId !== "string" ||
      typeof parsed.status !== "number" ||
      !Number.isInteger(parsed.status) ||
      parsed.status < 200 ||
      parsed.status > 599 ||
      typeof parsed.body !== "string"
    ) {
      return;
    }

    let retryAfterSecs: number | null = null;
    if (parsed.retryAfterSecs !== null && parsed.retryAfterSecs !== undefined) {
      if (
        typeof parsed.retryAfterSecs !== "number" ||
        !Number.isInteger(parsed.retryAfterSecs) ||
        parsed.retryAfterSecs < 0
      ) {
        return;
      }
      retryAfterSecs = parsed.retryAfterSecs;
    }

    const pending = this.pendingPairs.get(parsed.reqId);
    if (!pending || pending.hostSessionId !== senderSessionId) {
      return;
    }

    clearTimeout(pending.timer);
    this.pendingPairs.delete(parsed.reqId);
    pending.resolve({
      kind: "response",
      status: parsed.status,
      retryAfterSecs,
      body: parsed.body,
    });
  }

  private handleHostFrame(
    senderSessionId: string,
    parsed: Record<string, unknown>,
  ): void {
    if (
      typeof parsed.connId !== "string" ||
      (parsed.kind !== "text" && parsed.kind !== "binary") ||
      typeof parsed.data !== "string"
    ) {
      return;
    }

    const phoneWs = this.findPhoneSocket(senderSessionId, parsed.connId);
    if (!phoneWs) {
      return;
    }

    try {
      if (parsed.kind === "text") {
        phoneWs.send(parsed.data);
      } else {
        const bytes = decodeBase64Url(parsed.data);
        if (!bytes) {
          safeClose(phoneWs, 1011, "invalid_frame");
          return;
        }
        phoneWs.send(bytes);
      }
    } catch {
      safeClose(phoneWs, 1011, "phone_send_failed");
    }
  }

  private handleHostPhoneClose(
    senderSessionId: string,
    parsed: Record<string, unknown>,
  ): void {
    if (typeof parsed.connId !== "string") {
      return;
    }
    const phoneWs = this.findPhoneSocket(senderSessionId, parsed.connId);
    if (!phoneWs) {
      return;
    }
    const att = phoneWs.deserializeAttachment() as PhoneAttachment | null;
    if (att) {
      phoneWs.serializeAttachment({
        ...att,
        closedByHost: true,
      } satisfies PhoneAttachment);
    }
    const code = typeof parsed.code === "number" ? parsed.code : 1000;
    const reason = typeof parsed.reason === "string" ? parsed.reason : "";
    safeClose(phoneWs, code, reason);
  }

  private handlePhoneMessage(
    ws: WebSocket,
    attachment: PhoneAttachment,
    message: string | ArrayBuffer,
  ): void {
    if (attachment.closedByHost) {
      safeClose(ws, 1000, "closed_by_host");
      return;
    }
    const activeHost = this.getActiveHost();
    if (!activeHost) {
      safeClose(ws, 1012, "host_offline");
      return;
    }
    if (activeHost.attachment.sessionId !== attachment.hostSessionId) {
      safeClose(ws, 1012, "host_reconnected");
      return;
    }

    const payload =
      typeof message === "string"
        ? {
            type: "frame",
            connId: attachment.connId,
            kind: "text",
            data: message,
          }
        : {
            type: "frame",
            connId: attachment.connId,
            kind: "binary",
            data: encodeBase64Url(new Uint8Array(message)),
          };

    if (!safeSendJson(activeHost.ws, payload)) {
      safeClose(ws, 1012, "host_offline");
    }
  }

  private getActiveHost(): ActiveHost | null {
    for (const ws of this.ctx.getWebSockets("host")) {
      const att = ws.deserializeAttachment() as HostAttachment | null;
      if (
        att &&
        att.role === "host" &&
        att.authed &&
        !att.superseded &&
        att.instanceId !== null &&
        att.sessionId !== null
      ) {
        return {
          ws,
          attachment: att as HostAttachment & {
            authed: true;
            instanceId: string;
            sessionId: string;
          },
        };
      }
    }
    return null;
  }

  private getAttachedPhones(hostSessionId: string): WebSocket[] {
    const result: WebSocket[] = [];
    for (const ws of this.ctx.getWebSockets("phone")) {
      const att = ws.deserializeAttachment() as PhoneAttachment | null;
      if (att && att.role === "phone" && att.hostSessionId === hostSessionId) {
        result.push(ws);
      }
    }
    return result;
  }

  private findPhoneSocket(hostSessionId: string, connId: string): WebSocket | null {
    for (const ws of this.ctx.getWebSockets("phone")) {
      const att = ws.deserializeAttachment() as PhoneAttachment | null;
      if (
        att &&
        att.role === "phone" &&
        att.hostSessionId === hostSessionId &&
        att.connId === connId
      ) {
        return ws;
      }
    }
    return null;
  }

  private closePhonesForSession(
    hostSessionId: string,
    code: number,
    reason: string,
  ): void {
    for (const phoneWs of this.getAttachedPhones(hostSessionId)) {
      safeClose(phoneWs, code, reason);
    }
  }

  private failPendingPairs(hostSessionId: string, result: PairRelayResult): void {
    for (const [reqId, pending] of this.pendingPairs) {
      if (pending.hostSessionId !== hostSessionId) {
        continue;
      }
      clearTimeout(pending.timer);
      this.pendingPairs.delete(reqId);
      pending.resolve(result);
    }
  }

  private readWakeTarget(): WakeTarget | null {
    const rows = this.ctx.storage.sql
      .exec<WakeTargetRow>(
        "SELECT provider, endpoint, opaque_token FROM wake_target WHERE id = 1",
      )
      .toArray();
    const row = rows[0];
    if (!row) {
      return null;
    }
    return {
      provider: row.provider as WakeProvider,
      endpoint: row.endpoint,
      opaqueToken: row.opaque_token,
    };
  }

  private triggerWakeIfRegistered(hostKeyId: string, reason: WakeReason): void {
    const target = this.readWakeTarget();
    if (!target) {
      return;
    }
    this.ctx.waitUntil(
      sendWake(target, {
        hostKeyId,
        reason,
        timestampMs: Date.now(),
      }),
    );
  }

  private async rescheduleAuthAlarm(): Promise<void> {
    let earliest: number | null = null;
    for (const ws of this.ctx.getWebSockets("host")) {
      const att = ws.deserializeAttachment() as HostAttachment | null;
      if (
        att &&
        att.role === "host" &&
        !att.authed &&
        !att.superseded &&
        att.authDeadlineMs !== null
      ) {
        earliest = earliest === null ? att.authDeadlineMs : Math.min(earliest, att.authDeadlineMs);
      }
    }
    if (earliest === null) {
      await this.ctx.storage.deleteAlarm();
    } else {
      await this.ctx.storage.setAlarm(earliest);
    }
  }
}
