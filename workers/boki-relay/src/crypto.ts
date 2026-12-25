const TEXT_ENCODER = new TextEncoder();

export const HOST_KEY_ID_PREFIX = "byok-direct-host-key-id-v1\n";
export const HOST_AUTH_PREFIX = "boki-relay-host-auth-v1\n";
export const HOST_KEY_ID_LENGTH = 43;
export const UNCOMPRESSED_P256_BYTES = 65;
export const P256_SIGNATURE_BYTES = 64;
export const HOST_CLOCK_SKEW_MS = 300_000;

const BASE64URL_ALPHABET = "ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789-_";
const BASE64URL_DECODE_TABLE = new Int16Array(128).fill(-1);
for (let i = 0; i < BASE64URL_ALPHABET.length; i += 1) {
  BASE64URL_DECODE_TABLE[BASE64URL_ALPHABET.charCodeAt(i)] = i;
}

const INSTANCE_ID_RE = /^[\x21-\x7e]{1,64}$/;
const HOST_KEY_ID_RE = /^[A-Za-z0-9_-]{43}$/;

export interface HostHelloMessage {
  type: "host_hello";
  version: 1;
  hostKeyId: string;
  hostSignPublicKey: string;
  hostKemPublicKey: string;
  instanceId: string;
  timestampMs: number;
  signature: string;
}

export type HostHelloAuthResult =
  | { ok: true; hello: HostHelloMessage }
  | { ok: false; reason: string };

export function encodeBase64Url(bytes: Uint8Array): string {
  let out = "";
  for (let i = 0; i < bytes.length; i += 3) {
    const b0 = bytes[i]!;
    const hasB1 = i + 1 < bytes.length;
    const hasB2 = i + 2 < bytes.length;
    const b1 = hasB1 ? bytes[i + 1]! : 0;
    const b2 = hasB2 ? bytes[i + 2]! : 0;

    out += BASE64URL_ALPHABET[b0 >> 2];
    out += BASE64URL_ALPHABET[((b0 & 0x03) << 4) | (b1 >> 4)];
    if (hasB1) {
      out += BASE64URL_ALPHABET[((b1 & 0x0f) << 2) | (b2 >> 6)];
    }
    if (hasB2) {
      out += BASE64URL_ALPHABET[b2 & 0x3f];
    }
  }
  return out;
}

/**
 * Strictly decodes unpadded RFC 4648 base64url, rejecting padding,
 * invalid alphabet characters, invalid lengths, and non-zero trailing bits.
 */
export function decodeBase64Url(input: string): Uint8Array<ArrayBuffer> | null {
  const len = input.length;
  const rem = len % 4;
  if (rem === 1) {
    return null;
  }

  const outLen = Math.floor((len * 3) / 4);
  const out = new Uint8Array(new ArrayBuffer(outLen));
  let outPos = 0;

  for (let i = 0; i < len; i += 4) {
    const c0 = readBase64UrlSextet(input, i);
    const c1 = readBase64UrlSextet(input, i + 1);
    if (c0 < 0 || c1 < 0) {
      return null;
    }

    const chunkLen = Math.min(4, len - i);
    if (chunkLen === 2) {
      // Only 2 high bits of c1 are used for the final byte.
      if ((c1 & 0x0f) !== 0) {
        return null;
      }
      out[outPos++] = (c0 << 2) | (c1 >> 4);
    } else if (chunkLen === 3) {
      const c2 = readBase64UrlSextet(input, i + 2);
      if (c2 < 0 || (c2 & 0x03) !== 0) {
        return null;
      }
      out[outPos++] = (c0 << 2) | (c1 >> 4);
      out[outPos++] = ((c1 & 0x0f) << 4) | (c2 >> 2);
    } else {
      const c2 = readBase64UrlSextet(input, i + 2);
      const c3 = readBase64UrlSextet(input, i + 3);
      if (c2 < 0 || c3 < 0) {
        return null;
      }
      out[outPos++] = (c0 << 2) | (c1 >> 4);
      out[outPos++] = ((c1 & 0x0f) << 4) | (c2 >> 2);
      out[outPos++] = ((c2 & 0x03) << 6) | c3;
    }
  }

  return out;
}

function readBase64UrlSextet(input: string, index: number): number {
  const code = input.charCodeAt(index);
  if (code >= 128) {
    return -1;
  }
  return BASE64URL_DECODE_TABLE[code] ?? -1;
}

export function isValidHostKeyId(id: string): boolean {
  if (!HOST_KEY_ID_RE.test(id)) {
    return false;
  }
  const decoded = decodeBase64Url(id);
  return decoded !== null && decoded.byteLength === 32;
}

export async function deriveHostKeyId(
  signKeyBytes: Uint8Array,
  kemKeyBytes: Uint8Array,
): Promise<string> {
  const prefix = TEXT_ENCODER.encode(HOST_KEY_ID_PREFIX);
  const material = new Uint8Array(
    new ArrayBuffer(prefix.byteLength + signKeyBytes.byteLength + kemKeyBytes.byteLength),
  );
  material.set(prefix, 0);
  material.set(signKeyBytes, prefix.byteLength);
  material.set(kemKeyBytes, prefix.byteLength + signKeyBytes.byteLength);

  const digest = await crypto.subtle.digest("SHA-256", material);
  return encodeBase64Url(new Uint8Array(digest));
}

export function buildHostAuthPayload(
  hostKeyId: string,
  instanceId: string,
  timestampMs: number,
): Uint8Array<ArrayBuffer> {
  const text = `${HOST_AUTH_PREFIX}${hostKeyId}\n${instanceId}\n${timestampMs}`;
  const encoded = TEXT_ENCODER.encode(text);
  const out = new Uint8Array(new ArrayBuffer(encoded.byteLength));
  out.set(encoded);
  return out;
}

function bytesEqual(a: Uint8Array<ArrayBuffer>, b: Uint8Array<ArrayBuffer>): boolean {
  if (a.byteLength !== b.byteLength) {
    return false;
  }
  return crypto.subtle.timingSafeEqual(a, b);
}

function parseHostHello(raw: unknown): HostHelloMessage | null {
  if (typeof raw !== "object" || raw === null || Array.isArray(raw)) {
    return null;
  }
  const record = raw as Record<string, unknown>;
  if (record.type !== "host_hello" || record.version !== 1) {
    return null;
  }
  if (
    typeof record.hostKeyId !== "string" ||
    typeof record.hostSignPublicKey !== "string" ||
    typeof record.hostKemPublicKey !== "string" ||
    typeof record.instanceId !== "string" ||
    typeof record.timestampMs !== "number" ||
    typeof record.signature !== "string"
  ) {
    return null;
  }
  if (!isValidHostKeyId(record.hostKeyId)) {
    return null;
  }
  if (!INSTANCE_ID_RE.test(record.instanceId)) {
    return null;
  }
  if (!Number.isSafeInteger(record.timestampMs) || record.timestampMs < 0) {
    return null;
  }
  return {
    type: "host_hello",
    version: 1,
    hostKeyId: record.hostKeyId,
    hostSignPublicKey: record.hostSignPublicKey,
    hostKemPublicKey: record.hostKemPublicKey,
    instanceId: record.instanceId,
    timestampMs: record.timestampMs,
    signature: record.signature,
  };
}

export async function verifyHostHello(
  raw: unknown,
  expectedRoomId: string,
  nowMs: number,
): Promise<HostHelloAuthResult> {
  const hello = parseHostHello(raw);
  if (!hello) {
    return { ok: false, reason: "invalid_hello_shape" };
  }

  if (hello.hostKeyId !== expectedRoomId) {
    return { ok: false, reason: "room_id_mismatch" };
  }

  if (Math.abs(nowMs - hello.timestampMs) > HOST_CLOCK_SKEW_MS) {
    return { ok: false, reason: "clock_skew_exceeded" };
  }

  const signBytes = decodeBase64Url(hello.hostSignPublicKey);
  const kemBytes = decodeBase64Url(hello.hostKemPublicKey);
  const sigBytes = decodeBase64Url(hello.signature);

  if (
    !signBytes ||
    signBytes.byteLength !== UNCOMPRESSED_P256_BYTES ||
    signBytes[0] !== 0x04
  ) {
    return { ok: false, reason: "invalid_sign_key" };
  }
  if (
    !kemBytes ||
    kemBytes.byteLength !== UNCOMPRESSED_P256_BYTES ||
    kemBytes[0] !== 0x04
  ) {
    return { ok: false, reason: "invalid_kem_key" };
  }
  if (bytesEqual(signBytes, kemBytes)) {
    return { ok: false, reason: "duplicate_public_keys" };
  }
  if (!sigBytes || sigBytes.byteLength !== P256_SIGNATURE_BYTES) {
    return { ok: false, reason: "invalid_signature_length" };
  }

  let signKey: CryptoKey;
  try {
    signKey = await crypto.subtle.importKey(
      "raw",
      signBytes,
      { name: "ECDSA", namedCurve: "P-256" },
      false,
      ["verify"],
    );
    await crypto.subtle.importKey(
      "raw",
      kemBytes,
      { name: "ECDH", namedCurve: "P-256" },
      false,
      [],
    );
  } catch {
    return { ok: false, reason: "invalid_p256_point" };
  }

  const derivedId = await deriveHostKeyId(signBytes, kemBytes);
  const derivedBytes = decodeBase64Url(derivedId);
  const expectedBytes = decodeBase64Url(expectedRoomId);
  if (!derivedBytes || !expectedBytes || !bytesEqual(derivedBytes, expectedBytes)) {
    return { ok: false, reason: "host_key_id_mismatch" };
  }

  const payload = buildHostAuthPayload(
    hello.hostKeyId,
    hello.instanceId,
    hello.timestampMs,
  );

  let validSignature = false;
  try {
    validSignature = await crypto.subtle.verify(
      { name: "ECDSA", hash: "SHA-256" },
      signKey,
      sigBytes,
      payload,
    );
  } catch {
    return { ok: false, reason: "signature_verify_error" };
  }

  if (!validSignature) {
    return { ok: false, reason: "invalid_signature" };
  }

  return { ok: true, hello };
}
