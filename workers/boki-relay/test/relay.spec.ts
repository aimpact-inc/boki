import {
  evictDurableObject,
  runDurableObjectAlarm,
  runInDurableObject,
} from "cloudflare:test";
import { env, exports } from "cloudflare:workers";
import { afterEach, describe, expect, it, vi } from "vitest";
import {
  buildHostAuthPayload,
  decodeBase64Url,
  deriveHostKeyId,
  encodeBase64Url,
} from "../src/crypto";

interface TestHostIdentity {
  hostKeyId: string;
  signPublicKeyBytes: Uint8Array;
  kemPublicKeyBytes: Uint8Array;
  signPublicKeyB64: string;
  kemPublicKeyB64: string;
  signPrivateKey: CryptoKey;
}

async function createHostIdentity(): Promise<TestHostIdentity> {
  const signPair = (await crypto.subtle.generateKey(
    { name: "ECDSA", namedCurve: "P-256" },
    true,
    ["sign", "verify"],
  )) as CryptoKeyPair;
  const kemPair = (await crypto.subtle.generateKey(
    { name: "ECDH", namedCurve: "P-256" },
    true,
    ["deriveBits"],
  )) as CryptoKeyPair;

  const signPublicKeyBytes = new Uint8Array(
    (await crypto.subtle.exportKey("raw", signPair.publicKey)) as ArrayBuffer,
  );
  const kemPublicKeyBytes = new Uint8Array(
    (await crypto.subtle.exportKey("raw", kemPair.publicKey)) as ArrayBuffer,
  );
  const hostKeyId = await deriveHostKeyId(signPublicKeyBytes, kemPublicKeyBytes);

  return {
    hostKeyId,
    signPublicKeyBytes,
    kemPublicKeyBytes,
    signPublicKeyB64: encodeBase64Url(signPublicKeyBytes),
    kemPublicKeyB64: encodeBase64Url(kemPublicKeyBytes),
    signPrivateKey: signPair.privateKey,
  };
}

async function buildSignedHello(
  identity: TestHostIdentity,
  overrides: Partial<{
    hostKeyId: string;
    hostSignPublicKey: string;
    hostKemPublicKey: string;
    instanceId: string;
    timestampMs: number;
    signature: string;
    signWithKey: CryptoKey;
    payloadOverride: string;
  }> = {},
): Promise<Record<string, unknown>> {
  const hostKeyId = overrides.hostKeyId ?? identity.hostKeyId;
  const instanceId = overrides.instanceId ?? "desktop-inst-1";
  const timestampMs = overrides.timestampMs ?? Date.now();
  const signingKey = overrides.signWithKey ?? identity.signPrivateKey;

  let signature = overrides.signature;
  if (!signature) {
    const payload =
      overrides.payloadOverride !== undefined
        ? new TextEncoder().encode(overrides.payloadOverride)
        : buildHostAuthPayload(hostKeyId, instanceId, timestampMs);
    const sigBuf = await crypto.subtle.sign(
      { name: "ECDSA", hash: "SHA-256" },
      signingKey,
      payload,
    );
    signature = encodeBase64Url(new Uint8Array(sigBuf));
  }

  return {
    type: "host_hello",
    version: 1,
    hostKeyId,
    hostSignPublicKey: overrides.hostSignPublicKey ?? identity.signPublicKeyB64,
    hostKemPublicKey: overrides.hostKemPublicKey ?? identity.kemPublicKeyB64,
    instanceId,
    timestampMs,
    signature,
  };
}

class WsClient {
  readonly ws: WebSocket;
  private readonly queue: MessageEvent[] = [];
  private readonly waiters: Array<{
    resolve: (event: MessageEvent) => void;
    reject: (error: Error) => void;
    timer: ReturnType<typeof setTimeout>;
  }> = [];
  private closeEvent: CloseEvent | null = null;
  private readonly closeWaiters: Array<{
    resolve: (event: CloseEvent) => void;
    reject: (error: Error) => void;
    timer: ReturnType<typeof setTimeout>;
  }> = [];

  constructor(ws: WebSocket) {
    this.ws = ws;
    this.ws.binaryType = "arraybuffer";
    this.ws.addEventListener("message", (event) => {
      const waiter = this.waiters.shift();
      if (waiter) {
        clearTimeout(waiter.timer);
        waiter.resolve(event);
      } else {
        this.queue.push(event);
      }
    });
    this.ws.addEventListener("close", (event) => {
      this.closeEvent = event;
      for (const waiter of this.waiters.splice(0)) {
        clearTimeout(waiter.timer);
        waiter.reject(
          new Error(`WebSocket closed unexpectedly: ${event.code} ${event.reason}`),
        );
      }
      for (const waiter of this.closeWaiters.splice(0)) {
        clearTimeout(waiter.timer);
        waiter.resolve(event);
      }
    });
    this.ws.accept();
  }

  send(data: string | ArrayBuffer | ArrayBufferView): void {
    this.ws.send(data);
  }

  close(code = 1000, reason = "test_done"): void {
    try {
      this.ws.close(code, reason);
    } catch {
      // Already closed.
    }
  }

  nextMessage(timeoutMs = 3_000): Promise<MessageEvent> {
    const queued = this.queue.shift();
    if (queued) {
      return Promise.resolve(queued);
    }
    if (this.closeEvent) {
      return Promise.reject(
        new Error(
          `WebSocket already closed: ${this.closeEvent.code} ${this.closeEvent.reason}`,
        ),
      );
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const idx = this.waiters.findIndex((item) => item.timer === timer);
        if (idx >= 0) {
          this.waiters.splice(idx, 1);
        }
        reject(new Error(`Timed out waiting for WebSocket message after ${timeoutMs}ms`));
      }, timeoutMs);
      this.waiters.push({ resolve, reject, timer });
    });
  }

  async nextJson(timeoutMs = 3_000): Promise<Record<string, unknown>> {
    const event = await this.nextMessage(timeoutMs);
    if (typeof event.data !== "string") {
      throw new Error("Expected text JSON frame");
    }
    return JSON.parse(event.data) as Record<string, unknown>;
  }

  waitForClose(timeoutMs = 3_000): Promise<CloseEvent> {
    if (this.closeEvent) {
      return Promise.resolve(this.closeEvent);
    }
    return new Promise((resolve, reject) => {
      const timer = setTimeout(() => {
        const idx = this.closeWaiters.findIndex((item) => item.timer === timer);
        if (idx >= 0) {
          this.closeWaiters.splice(idx, 1);
        }
        reject(new Error(`Timed out waiting for WebSocket close after ${timeoutMs}ms`));
      }, timeoutMs);
      this.closeWaiters.push({ resolve, reject, timer });
    });
  }
}

async function openSocket(path: string): Promise<{ response: Response; client: WsClient | null }> {
  const response = await exports.default.fetch(`https://relay.example.test${path}`, {
    headers: { Upgrade: "websocket" },
  });
  const ws = response.webSocket ?? null;
  return { response, client: ws ? new WsClient(ws) : null };
}

async function connectAuthedHost(
  identity: TestHostIdentity,
  instanceId = "desktop-inst-1",
): Promise<{ client: WsClient; ready: Record<string, unknown> }> {
  const { response, client } = await openSocket(`/relay/v1/room/${identity.hostKeyId}/host`);
  expect(response.status).toBe(101);
  expect(client).not.toBeNull();

  const hello = await buildSignedHello(identity, { instanceId });
  client!.send(JSON.stringify(hello));
  const ready = await client!.nextJson();
  expect(ready.type).toBe("host_ready");
  expect(ready.version).toBe(1);
  expect(ready.hostKeyId).toBe(identity.hostKeyId);
  return { client: client!, ready };
}

describe("boki-relay", () => {
  afterEach(() => {
    vi.restoreAllMocks();
  });

  it("enforces strict unpadded base64url", () => {
    const raw = new Uint8Array([0xfb, 0xff, 0xfe, 0x01]);
    const encoded = encodeBase64Url(raw);
    expect(encoded).toBe("-__-AQ");
    expect(encoded.includes("=")).toBe(false);
    expect(decodeBase64Url(encoded)).toEqual(raw);

    expect(decodeBase64Url("-__-AQ==")).toBeNull();
    expect(decodeBase64Url("+///")).toBeNull();
    expect(decodeBase64Url("abcde")).toBeNull();
    // Non-zero trailing unused bits in 2-char chunk ("AB" has 0b0001 low bits).
    expect(decodeBase64Url("AB")).toBeNull();
  });

  it("serves /healthz and rejects bad routes/methods/room IDs", async () => {
    const ok = await exports.default.fetch("https://relay.example.test/healthz");
    expect(ok.status).toBe(200);
    expect(await ok.json()).toEqual({
      ok: true,
      service: "boki-relay",
      version: 1,
    });

    const wrongMethod = await exports.default.fetch("https://relay.example.test/healthz", {
      method: "POST",
    });
    expect(wrongMethod.status).toBe(405);

    const notFound = await exports.default.fetch("https://relay.example.test/nope");
    expect(notFound.status).toBe(404);

    const badRoom = await exports.default.fetch(
      "https://relay.example.test/relay/v1/room/short/host",
      { headers: { Upgrade: "websocket" } },
    );
    expect(badRoom.status).toBe(400);

    const id = await createHostIdentity();
    const noUpgrade = await exports.default.fetch(
      `https://relay.example.test/relay/v1/room/${id.hostKeyId}/host`,
    );
    expect(noUpgrade.status).toBe(426);
  });

  it("authenticates HostHello and responds to ping/pong", async () => {
    const id = await createHostIdentity();
    const { client, ready } = await connectAuthedHost(id, "mac-01");
    expect(ready.supersededPrevious).toBe(false);

    client.send(JSON.stringify({ type: "ping", ts: 123456 }));
    const pong = await client.nextJson();
    expect(pong).toEqual({ type: "pong", ts: 123456 });

    client.close();
  });

  it("rejects mismatched hostKeyId, clock skew, bad signatures, duplicate keys, invalid curve points, and non-hello first message with 4001", async () => {
    const id = await createHostIdentity();
    const other = await createHostIdentity();

    const cases: Array<{ roomId: string; makeMsg: () => Promise<unknown> }> = [
      // Mismatched room ID / hostKeyId
      { roomId: id.hostKeyId, makeMsg: () => buildSignedHello(other) },
      // Derived hostKeyId mismatch (swap KEM key)
      {
        roomId: id.hostKeyId,
        makeMsg: () => buildSignedHello(id, { hostKemPublicKey: other.kemPublicKeyB64 }),
      },
      // Clock skew too far in the past
      {
        roomId: id.hostKeyId,
        makeMsg: () => buildSignedHello(id, { timestampMs: Date.now() - 301_000 }),
      },
      // Clock skew too far in the future
      {
        roomId: id.hostKeyId,
        makeMsg: () => buildSignedHello(id, { timestampMs: Date.now() + 301_000 }),
      },
      // Wrong signing key
      {
        roomId: id.hostKeyId,
        makeMsg: () => buildSignedHello(id, { signWithKey: other.signPrivateKey }),
      },
      // Duplicate sign and kem keys
      {
        roomId: id.hostKeyId,
        makeMsg: () => buildSignedHello(id, { hostKemPublicKey: id.signPublicKeyB64 }),
      },
      // Invalid off-curve P-256 point
      {
        roomId: await (async () => {
          const fakePoint = new Uint8Array(65);
          fakePoint[0] = 0x04;
          fakePoint.fill(0x01, 1);
          return deriveHostKeyId(id.signPublicKeyBytes, fakePoint);
        })(),
        makeMsg: async () => {
          const fakePoint = new Uint8Array(65);
          fakePoint[0] = 0x04;
          fakePoint.fill(0x01, 1);
          const fakeB64 = encodeBase64Url(fakePoint);
          const fakeId = await deriveHostKeyId(id.signPublicKeyBytes, fakePoint);
          return buildSignedHello(id, { hostKeyId: fakeId, hostKemPublicKey: fakeB64 });
        },
      },
      // Non-hello first message
      { roomId: id.hostKeyId, makeMsg: async () => ({ type: "ping", ts: 1 }) },
    ];

    for (const testCase of cases) {
      const msg = await testCase.makeMsg();
      const { client } = await openSocket(`/relay/v1/room/${testCase.roomId}/host`);
      const closePromise = client!.waitForClose();
      client!.send(JSON.stringify(msg));
      const closeEvent = await closePromise;
      expect(closeEvent.code).toBe(4001);
      expect(closeEvent.reason).toBe("unauthorized_host");
    }
  });

  it("closes unauthenticated host socket on auth timeout alarm with 4001", async () => {
    const id = await createHostIdentity();
    const { client } = await openSocket(`/relay/v1/room/${id.hostKeyId}/host`);
    const closePromise = client!.waitForClose();

    const stub = env.RELAY_ROOM.getByName(id.hostKeyId);
    await runInDurableObject(stub, async (_instance, state) => {
      for (const socket of state.getWebSockets("host")) {
        const att = socket.deserializeAttachment() as Record<string, unknown>;
        socket.serializeAttachment({ ...att, authDeadlineMs: Date.now() - 1 });
      }
      await state.storage.setAlarm(Date.now());
    });
    const ran = await runDurableObjectAlarm(stub);
    expect(ran).toBe(true);

    const closeEvent = await closePromise;
    expect(closeEvent.code).toBe(4001);
    expect(closeEvent.reason).toBe("unauthorized_host");
  });

  it("supersedes different instanceId with 4000 and same instanceId with 4002, closing old phones with 1012", async () => {
    const id = await createHostIdentity();
    const first = await connectAuthedHost(id, "inst-a");

    const phone1 = await openSocket(`/relay/v1/room/${id.hostKeyId}/remote/v1/ws`);
    expect(phone1.response.status).toBe(101);
    const openMsg1 = await first.client.nextJson();
    expect(openMsg1.type).toBe("phone_open");

    const firstClosePromise = first.client.waitForClose();
    const phone1ClosePromise = phone1.client!.waitForClose();

    const second = await connectAuthedHost(id, "inst-b");
    expect(second.ready.supersededPrevious).toBe(true);

    const firstClose = await firstClosePromise;
    expect(firstClose.code).toBe(4000);
    expect(firstClose.reason).toBe("superseded_by_newer_host");

    const phone1Close = await phone1ClosePromise;
    expect(phone1Close.code).toBe(1012);
    expect(phone1Close.reason).toBe("host_reconnected");

    // Reconnect with same instanceId -> 4002
    const phone2 = await openSocket(`/relay/v1/room/${id.hostKeyId}/remote/v1/ws`);
    expect(phone2.response.status).toBe(101);
    expect((await second.client.nextJson()).type).toBe("phone_open");

    const secondClosePromise = second.client.waitForClose();
    const phone2ClosePromise = phone2.client!.waitForClose();

    const third = await connectAuthedHost(id, "inst-b");
    expect(third.ready.supersededPrevious).toBe(true);

    const secondClose = await secondClosePromise;
    expect(secondClose.code).toBe(4002);
    expect(secondClose.reason).toBe("reconnected_same_instance");

    const phone2Close = await phone2ClosePromise;
    expect(phone2Close.code).toBe(1012);
    expect(phone2Close.reason).toBe("host_reconnected");

    // Phone connected to the newest host stays open.
    const phone3 = await openSocket(`/relay/v1/room/${id.hostKeyId}/remote/v1/ws`);
    expect(phone3.response.status).toBe(101);
    const openMsg3 = await third.client.nextJson();
    expect(openMsg3.type).toBe("phone_open");
    phone3.client!.send("alive");
    const frame = await third.client.nextJson();
    expect(frame).toEqual({
      type: "frame",
      connId: openMsg3.connId,
      kind: "text",
      data: "alive",
    });

    phone3.client!.close();
    third.client.close();
  });

  it("forwards opaque /remote/v1/pair requests, preserves 429/Retry-After, enforces 64 KiB cap, and triggers wake when offline", async () => {
    const id = await createHostIdentity();
    const fetchSpy = vi.spyOn(globalThis, "fetch").mockImplementation(async () => {
      return new Response("ok", { status: 200 });
    });

    const host = await connectAuthedHost(id, "inst-pair");
    host.client.send(
      JSON.stringify({
        type: "wake_register",
        target: {
          provider: "webhook",
          endpoint: "https://wake.example.test/hook",
          opaqueToken: "opaque-tok-123",
        },
      }),
    );
    expect(await host.client.nextJson()).toEqual({ type: "wake_ack", registered: true });

    // 200 forwarding
    const pairBody = JSON.stringify({ opaque: "cipher-blob", v: 1 });
    const pairPromise = exports.default.fetch(
      `https://relay.example.test/relay/v1/room/${id.hostKeyId}/remote/v1/pair`,
      {
        method: "POST",
        headers: { "Content-Type": "application/json" },
        body: pairBody,
      },
    );
    const reqMsg = await host.client.nextJson();
    expect(reqMsg.type).toBe("pair_request");
    expect(reqMsg.body).toBe(pairBody);
    host.client.send(
      JSON.stringify({
        type: "pair_response",
        reqId: reqMsg.reqId,
        status: 200,
        retryAfterSecs: null,
        body: '{"paired":true}',
      }),
    );
    const pairResp = await pairPromise;
    expect(pairResp.status).toBe(200);
    expect(pairResp.headers.get("Retry-After")).toBeNull();
    expect(await pairResp.text()).toBe('{"paired":true}');

    // 429 + Retry-After forwarding
    const rlPromise = exports.default.fetch(
      `https://relay.example.test/relay/v1/room/${id.hostKeyId}/remote/v1/pair`,
      {
        method: "POST",
        body: "{}",
      },
    );
    const rlReq = await host.client.nextJson();
    host.client.send(
      JSON.stringify({
        type: "pair_response",
        reqId: rlReq.reqId,
        status: 429,
        retryAfterSecs: 17,
        body: '{"error":"rate_limited"}',
      }),
    );
    const rlResp = await rlPromise;
    expect(rlResp.status).toBe(429);
    expect(rlResp.headers.get("Retry-After")).toBe("17");
    expect(await rlResp.text()).toBe('{"error":"rate_limited"}');

    // Oversized > 64 KiB streaming body rejected (413) without buffering unbounded data
    const oversized = new ReadableStream<Uint8Array>({
      start(controller) {
        controller.enqueue(new Uint8Array(40_000).fill(0x61));
        controller.enqueue(new Uint8Array(30_000).fill(0x62));
        controller.close();
      },
    });
    const tooLargeResp = await exports.default.fetch(
      `https://relay.example.test/relay/v1/room/${id.hostKeyId}/remote/v1/pair`,
      {
        method: "POST",
        body: oversized,
      },
    );
    expect(tooLargeResp.status).toBe(413);

    // Disconnect host and verify 503 + webhook wake dispatch for both pair and phone WS
    const closed = host.client.waitForClose();
    host.client.close(1000, "going_offline");
    await closed;

    const offlineResp = await exports.default.fetch(
      `https://relay.example.test/relay/v1/room/${id.hostKeyId}/remote/v1/pair`,
      {
        method: "POST",
        body: "{}",
      },
    );
    expect(offlineResp.status).toBe(503);
    expect(await offlineResp.json()).toEqual({ error: "host_offline" });

    const offlineWsResp = await exports.default.fetch(
      `https://relay.example.test/relay/v1/room/${id.hostKeyId}/remote/v1/ws`,
      { headers: { Upgrade: "websocket" } },
    );
    expect(offlineWsResp.status).toBe(503);

    await vi.waitFor(() => {
      expect(fetchSpy).toHaveBeenCalledTimes(2);
    });
    const firstCallBody = JSON.parse(String(fetchSpy.mock.calls[0]?.[1]?.body));
    const secondCallBody = JSON.parse(String(fetchSpy.mock.calls[1]?.[1]?.body));
    expect(firstCallBody).toMatchObject({
      version: 1,
      hostKeyId: id.hostKeyId,
      reason: "pair_request",
      opaqueToken: "opaque-tok-123",
    });
    expect(secondCallBody).toMatchObject({
      version: 1,
      hostKeyId: id.hostKeyId,
      reason: "phone_ws",
      opaqueToken: "opaque-tok-123",
    });

    // Clear wake target and verify ack false
    const hostAgain = await connectAuthedHost(id, "inst-pair");
    hostAgain.client.send(JSON.stringify({ type: "wake_register", target: null }));
    expect(await hostAgain.client.nextJson()).toEqual({ type: "wake_ack", registered: false });
    hostAgain.client.close();
  });

  it("multiplexes phone text and binary frames and enforces 16-phone cap", async () => {
    const id = await createHostIdentity();
    const host = await connectAuthedHost(id, "inst-mux");

    const phones: WsClient[] = [];
    const connIds: string[] = [];

    for (let i = 0; i < 16; i += 1) {
      const opened = await openSocket(`/relay/v1/room/${id.hostKeyId}/remote/v1/ws`);
      expect(opened.response.status).toBe(101);
      const phoneOpen = await host.client.nextJson();
      expect(phoneOpen.type).toBe("phone_open");
      phones.push(opened.client!);
      connIds.push(String(phoneOpen.connId));
    }

    // 17th phone is rejected with 429 room_full
    const overflow = await openSocket(`/relay/v1/room/${id.hostKeyId}/remote/v1/ws`);
    expect(overflow.response.status).toBe(429);
    expect(await overflow.response.json()).toEqual({ error: "room_full" });

    // Text frame phone -> host
    phones[0]!.send("hello-from-phone-0");
    expect(await host.client.nextJson()).toEqual({
      type: "frame",
      connId: connIds[0],
      kind: "text",
      data: "hello-from-phone-0",
    });

    // Binary frame phone -> host (base64url no padding)
    const binUp = new Uint8Array([0x00, 0xfb, 0xff, 0xfe, 0x42]);
    phones[1]!.send(binUp);
    const binFrame = await host.client.nextJson();
    expect(binFrame).toEqual({
      type: "frame",
      connId: connIds[1],
      kind: "binary",
      data: encodeBase64Url(binUp),
    });

    // Text frame host -> phone
    host.client.send(
      JSON.stringify({
        type: "frame",
        connId: connIds[0],
        kind: "text",
        data: "hello-from-host",
      }),
    );
    expect((await phones[0]!.nextMessage()).data).toBe("hello-from-host");

    // Binary frame host -> phone
    const binDown = new Uint8Array([0xde, 0xad, 0xbe, 0xef, 0x01]);
    host.client.send(
      JSON.stringify({
        type: "frame",
        connId: connIds[1],
        kind: "binary",
        data: encodeBase64Url(binDown),
      }),
    );
    const phone1Event = await phones[1]!.nextMessage();
    expect(phone1Event.data).toBeInstanceOf(ArrayBuffer);
    expect(new Uint8Array(phone1Event.data as ArrayBuffer)).toEqual(binDown);

    // Host closes phone 0 -> phone receives close
    const phone0Closed = phones[0]!.waitForClose();
    host.client.send(
      JSON.stringify({
        type: "phone_close",
        connId: connIds[0],
        code: 1000,
        reason: "bye",
      }),
    );
    const close0 = await phone0Closed;
    expect(close0.code).toBe(1000);
    expect(close0.reason).toBe("bye");

    // Phone 1 closes -> host receives phone_close
    phones[1]!.close(1000, "phone_left");
    const hostCloseNotice = await host.client.nextJson();
    expect(hostCloseNotice).toMatchObject({
      type: "phone_close",
      connId: connIds[1],
      code: 1000,
      reason: "phone_left",
    });

    // After closing phones, a new phone can connect again.
    const replacement = await openSocket(`/relay/v1/room/${id.hostKeyId}/remote/v1/ws`);
    expect(replacement.response.status).toBe(101);
    const replacementOpen = await host.client.nextJson();
    expect(replacementOpen.type).toBe("phone_open");

    replacement.client!.close();
    for (let i = 2; i < phones.length; i += 1) {
      phones[i]!.close();
    }
    host.client.close();
  });

  it("restores authenticated host, attached phones, and SQLite wake_target across Durable Object eviction", async () => {
    const id = await createHostIdentity();
    const host = await connectAuthedHost(id, "inst-hib");

    host.client.send(
      JSON.stringify({
        type: "wake_register",
        target: {
          provider: "apns_stub",
          endpoint: "apns://sandbox",
          opaqueToken: "device-token-stub",
        },
      }),
    );
    expect(await host.client.nextJson()).toEqual({ type: "wake_ack", registered: true });

    const phone = await openSocket(`/relay/v1/room/${id.hostKeyId}/remote/v1/ws`);
    expect(phone.response.status).toBe(101);
    const openMsg = await host.client.nextJson();
    expect(openMsg.type).toBe("phone_open");
    const connId = String(openMsg.connId);

    const stub = env.RELAY_ROOM.getByName(id.hostKeyId);
    await evictDurableObject(stub, { webSockets: "hibernate" });

    // Forward text and binary after eviction/rehydration.
    phone.client!.send("after-hibernate");
    expect(await host.client.nextJson()).toEqual({
      type: "frame",
      connId,
      kind: "text",
      data: "after-hibernate",
    });

    const payload = new Uint8Array([1, 2, 3, 250, 251, 252]);
    host.client.send(
      JSON.stringify({
        type: "frame",
        connId,
        kind: "binary",
        data: encodeBase64Url(payload),
      }),
    );
    expect(new Uint8Array((await phone.client!.nextMessage()).data as ArrayBuffer)).toEqual(
      payload,
    );

    // Inspect SQLite schema: only wake_target exists and survived eviction.
    const sqlState = await runInDurableObject(stub, (_instance, state) => {
      const tables = state.storage.sql
        .exec<{ name: string }>(
          "SELECT name FROM sqlite_master WHERE type = 'table' AND name NOT LIKE 'sqlite_%' AND name NOT LIKE '_cf_%'",
        )
        .toArray()
        .map((row) => row.name);
      const rows = state.storage.sql
        .exec<{ provider: string; endpoint: string }>(
          "SELECT provider, endpoint FROM wake_target",
        )
        .toArray();
      return { tables, rows };
    });
    expect(sqlState.tables).toEqual(["wake_target"]);
    expect(sqlState.rows).toEqual([
      { provider: "apns_stub", endpoint: "apns://sandbox" },
    ]);

    phone.client!.close();
    host.client.close();
  });

  it("restores pending host roomId across eviction before host_hello completes", async () => {
    const id = await createHostIdentity();
    const { client } = await openSocket(`/relay/v1/room/${id.hostKeyId}/host`);
    const stub = env.RELAY_ROOM.getByName(id.hostKeyId);
    await evictDurableObject(stub, { webSockets: "hibernate" });

    const hello = await buildSignedHello(id, { instanceId: "inst-late-hello" });
    client!.send(JSON.stringify(hello));
    const ready = await client!.nextJson();
    expect(ready).toEqual({
      type: "host_ready",
      version: 1,
      hostKeyId: id.hostKeyId,
      supersededPrevious: false,
    });
    client!.close();
  });
});
