import { isValidHostKeyId } from "./crypto";
import { RELAY_VERSION, RelayRoom } from "./room";

export { RelayRoom };

const MAX_PAIR_BODY_BYTES = 65_536;
const TEXT_DECODER = new TextDecoder("utf-8", { fatal: true });

const ROOM_ROUTE_RE =
  /^\/relay\/v1\/room\/([^/]+)\/(host|remote\/v1\/pair|remote\/v1\/ws)$/;

function jsonResponse(body: unknown, status: number): Response {
  return Response.json(body, {
    status,
    headers: {
      "Cache-Control": "no-store",
    },
  });
}

type BoundedBodyResult =
  | { ok: true; text: string }
  | { ok: false; status: number; error: string };

async function readBoundedUtf8Body(
  request: Request,
  maxBytes: number,
): Promise<BoundedBodyResult> {
  const contentLengthHeader = request.headers.get("Content-Length");
  if (contentLengthHeader !== null) {
    if (!/^\d+$/.test(contentLengthHeader.trim())) {
      return { ok: false, status: 400, error: "invalid_content_length" };
    }
    const declaredLength = Number(contentLengthHeader.trim());
    if (!Number.isSafeInteger(declaredLength) || declaredLength > maxBytes) {
      return { ok: false, status: 413, error: "payload_too_large" };
    }
  }

  if (!request.body) {
    return { ok: true, text: "" };
  }

  const reader = request.body.getReader();
  const chunks: Uint8Array[] = [];
  let totalBytes = 0;

  try {
    while (true) {
      const { done, value } = await reader.read();
      if (done) {
        break;
      }
      totalBytes += value.byteLength;
      if (totalBytes > maxBytes) {
        await reader.cancel();
        return { ok: false, status: 413, error: "payload_too_large" };
      }
      chunks.push(value);
    }
  } finally {
    reader.releaseLock();
  }

  const combined = new Uint8Array(totalBytes);
  let offset = 0;
  for (const chunk of chunks) {
    combined.set(chunk, offset);
    offset += chunk.byteLength;
  }

  try {
    return { ok: true, text: TEXT_DECODER.decode(combined) };
  } catch {
    return { ok: false, status: 400, error: "invalid_utf8" };
  }
}

function isNullBodyStatus(status: number): boolean {
  return status === 204 || status === 205 || status === 304;
}

export default {
  async fetch(request: Request, env: Env): Promise<Response> {
    try {
      const url = new URL(request.url);
      if (url.pathname === "/healthz") {
        if (request.method !== "GET") {
          return jsonResponse({ error: "method_not_allowed" }, 405);
        }
        return jsonResponse(
          { ok: true, service: "boki-relay", version: RELAY_VERSION },
          200,
        );
      }

      const match = ROOM_ROUTE_RE.exec(url.pathname);
      if (!match) {
        return jsonResponse({ error: "not_found" }, 404);
      }

      const hostKeyId = match[1]!;
      const route = match[2]!;
      if (!isValidHostKeyId(hostKeyId)) {
        return jsonResponse({ error: "invalid_room_id" }, 400);
      }

      const stub = env.RELAY_ROOM.getByName(hostKeyId);

      if (route === "host" || route === "remote/v1/ws") {
        if (request.method !== "GET") {
          return jsonResponse({ error: "method_not_allowed" }, 405);
        }
        if (request.headers.get("Upgrade")?.toLowerCase() !== "websocket") {
          return jsonResponse({ error: "upgrade_required" }, 426);
        }
        return await stub.fetch(request);
      }

      if (request.method !== "POST") {
        return jsonResponse({ error: "method_not_allowed" }, 405);
      }

      const bodyResult = await readBoundedUtf8Body(request, MAX_PAIR_BODY_BYTES);
      if (!bodyResult.ok) {
        return jsonResponse({ error: bodyResult.error }, bodyResult.status);
      }

      const relayResult = await stub.forwardPair(hostKeyId, bodyResult.text);
      if (relayResult.kind === "offline") {
        return jsonResponse({ error: "host_offline" }, 503);
      }
      if (relayResult.kind === "timeout") {
        return jsonResponse({ error: "host_timeout" }, 504);
      }

      const headers = new Headers({
        "Content-Type": "application/json",
        "Cache-Control": "no-store",
      });
      if (relayResult.retryAfterSecs !== null) {
        headers.set("Retry-After", String(relayResult.retryAfterSecs));
      }
      return new Response(
        isNullBodyStatus(relayResult.status) ? null : relayResult.body,
        {
          status: relayResult.status,
          headers,
        },
      );
    } catch (error) {
      console.error(
        JSON.stringify({
          event: "unhandled_error",
          error: error instanceof Error ? error.message : String(error),
        }),
      );
      return jsonResponse({ error: "internal_error" }, 500);
    }
  },
} satisfies ExportedHandler<Env>;
