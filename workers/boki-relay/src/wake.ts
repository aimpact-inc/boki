export type WakeProvider = "noop" | "webhook" | "apns_stub" | "fcm_stub";

export interface WakeTarget {
  provider: WakeProvider;
  endpoint: string;
  opaqueToken: string;
}

export type WakeReason = "pair_request" | "phone_ws";

export interface WakeEvent {
  hostKeyId: string;
  reason: WakeReason;
  timestampMs: number;
}

export interface WakeDispatchResult {
  ok: boolean;
  dispatched: boolean;
  provider: WakeProvider;
  status?: number;
}

const VALID_PROVIDERS = new Set<WakeProvider>([
  "noop",
  "webhook",
  "apns_stub",
  "fcm_stub",
]);

const MAX_ENDPOINT_BYTES = 2048;
const MAX_OPAQUE_TOKEN_BYTES = 1024;
const CONTROL_CHAR_RE = /[\x00-\x1f\x7f]/;
const WEBHOOK_TIMEOUT_MS = 5_000;

const TEXT_ENCODER = new TextEncoder();

export function parseWakeTarget(raw: unknown): WakeTarget | null {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return null;
  }
  const record = raw as Record<string, unknown>;
  if (
    typeof record.provider !== "string" ||
    !VALID_PROVIDERS.has(record.provider as WakeProvider)
  ) {
    return null;
  }
  const provider = record.provider as WakeProvider;

  if (typeof record.endpoint !== "string" || typeof record.opaqueToken !== "string") {
    return null;
  }
  if (
    CONTROL_CHAR_RE.test(record.endpoint) ||
    CONTROL_CHAR_RE.test(record.opaqueToken)
  ) {
    return null;
  }
  if (
    TEXT_ENCODER.encode(record.endpoint).byteLength > MAX_ENDPOINT_BYTES ||
    TEXT_ENCODER.encode(record.opaqueToken).byteLength > MAX_OPAQUE_TOKEN_BYTES
  ) {
    return null;
  }

  if (provider === "webhook") {
    try {
      const parsed = new URL(record.endpoint);
      if (parsed.protocol !== "https:") {
        return null;
      }
    } catch {
      return null;
    }
  }

  return {
    provider,
    endpoint: record.endpoint,
    opaqueToken: record.opaqueToken,
  };
}

/**
 * Keyless wake dispatcher. Never embeds APNs/FCM secrets and never emits
 * opaque tokens, pairing bodies, or frame payloads into logs.
 */
export async function sendWake(
  target: WakeTarget,
  event: WakeEvent,
): Promise<WakeDispatchResult> {
  if (target.provider === "noop") {
    console.log(
      JSON.stringify({
        event: "wake_skipped",
        provider: "noop",
        reason: event.reason,
        hostKeyId: event.hostKeyId,
      }),
    );
    return { ok: true, dispatched: false, provider: "noop" };
  }

  if (target.provider === "apns_stub" || target.provider === "fcm_stub") {
    console.log(
      JSON.stringify({
        event: "wake_stub",
        provider: target.provider,
        reason: event.reason,
        hostKeyId: event.hostKeyId,
      }),
    );
    return { ok: true, dispatched: false, provider: target.provider };
  }

  try {
    const response = await fetch(target.endpoint, {
      method: "POST",
      headers: {
        "Content-Type": "application/json",
      },
      body: JSON.stringify({
        version: 1,
        hostKeyId: event.hostKeyId,
        reason: event.reason,
        timestampMs: event.timestampMs,
        opaqueToken: target.opaqueToken,
      }),
      signal: AbortSignal.timeout(WEBHOOK_TIMEOUT_MS),
    });

    await response.body?.cancel();
    console.log(
      JSON.stringify({
        event: "wake_webhook",
        provider: "webhook",
        reason: event.reason,
        hostKeyId: event.hostKeyId,
        status: response.status,
      }),
    );
    return {
      ok: response.ok,
      dispatched: true,
      provider: "webhook",
      status: response.status,
    };
  } catch (error) {
    console.error(
      JSON.stringify({
        event: "wake_webhook_failed",
        provider: "webhook",
        reason: event.reason,
        hostKeyId: event.hostKeyId,
        error: error instanceof Error ? error.message : String(error),
      }),
    );
    return { ok: false, dispatched: true, provider: "webhook" };
  }
}
