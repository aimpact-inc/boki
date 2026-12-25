# boki-relay

Cloudflare Workers + SQLite Durable Objects WebSocket Hibernation relay for Boki remote control (P5 Relay Wire Contract v1).

## Security Boundary

`boki-relay` is an untrusted, blind transport forwarder:

- Stores **no** conversation plaintext.
- Holds **no** encryption or decryption keys.
- Executes **no** agents or tool calls.
- Stores **no** model credentials or provider API keys.
- Persists only opaque `wake_target` routing metadata (`provider`, `endpoint`, `opaque_token`, `updated_at_ms`) in Durable Object SQLite storage.
- Contains **no** hardcoded APNs/FCM secrets; `apns_stub` and `fcm_stub` are keyless adapters that emit structured logs without logging opaque tokens.

All phone-to-host RPC traffic remains end-to-end encrypted by `byok_wire::direct_channel` (`byok-direct-v1.p256.hkdf-sha256.aes-256-gcm`).

## Routes

- `GET /healthz` -> `200 {"ok":true,"service":"boki-relay","version":1}`
- `GET /relay/v1/room/<host_key_id>/host` -> Standing Host multiplex WebSocket (authenticated via `host_hello` P-256 ECDSA within 10s, ±300s clock skew)
- `POST /relay/v1/room/<host_key_id>/remote/v1/pair` -> Bounded (max 64 KiB) opaque pairing forwarder (10s timeout -> `504`; offline -> `503` + optional wake)
- `GET /relay/v1/room/<host_key_id>/remote/v1/ws` -> Phone `direct_channel` WebSocket (max 16 concurrent phones per room -> `429`; offline -> `503` + optional wake)

## Development & Verification

```bash
npm install
npm run types
npm run typecheck
npm test
```

## Notes

- Run `npm run types` (`wrangler types`) after changing bindings in `wrangler.jsonc`. Do not hand-edit `worker-configuration.d.ts`.
- Run `npm run typecheck` and `npm test` before deploying.
- Set `observability.enabled` and `observability.traces.enabled` to `true` (configured in `wrangler.jsonc`).
