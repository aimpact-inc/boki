# ADR-0004：P5 官方和自托管加密中继（`boki-relay`）与可选 `LAN / Tailnet Direct`

- **状态**：已采纳（P5 批准实施，2026-12-25）
- **关联文档**：[ADR-0003](0003-mobile-remote-security-boundary.md)（D1–D9 安全边界基线）、[ADR-0001](0001-pure-rust-nsh-and-shell.md)、[ADR-0002](0002-client-identities-and-testing.md)。
- **实现位置**：官方服务使用 [Workers + Durable Objects](../../workers/boki-relay/README.md)，自托管使用 [Rust 服务](../../crates/boki-relay/)。两者在同一 workspace 仓库维护，同一 Relay Wire Contract v1，分别验收和发布。桌面连接中继（D4）、直连（D7）、成帧与心跳（D8）在 SDK 的 [`byok-remote`](https://github.com/aimpact-inc/byok-rust/tree/19e58f9b8158b1d4ab2d7d7245b98597df2cd698/crates/byok-remote/src)。
- **加密权威**：`byok-rust/crates/byok-wire/src/direct_channel.rs`（**零修改复用**；`boki-relay` 本身不链接任何 `direct_channel` 加解密、AES-GCM 或 HPKE 代码）。

---

## 1. 背景

P4 定义了基于用户自有隧道（Cloudflare Tunnel + Access WARP、`tailscale serve`、自建 HTTPS 反代）的移动端远程控制闭环。但在移动弱网、运营商 NAT 或无法常驻自建隧道的场景下，用户仍面临两个真实需求：

1. **免隧道可达**：无需配置 Cloudflare Tunnel 或公网域名，桌面宿主主动出站维持一条加密中继通道即可接收手机配对与控制连接。
2. **局域网 / Tailnet 低延迟直连**：当手机与桌面处于同一局域网或 Tailscale（`100.64.0.0/10`）内时，在空闲窗口无感切换为直连 E2EE 通道，掉线时无缝回落到中继或隧道。
3. **防止大消息队头阻塞**：大 JSON 载荷（如线程报告、卡片列表）不应阻塞高优先级的 RPC 控制指令、审批决策与心跳探活。

---

## 2. 决定

### D1. 同仓库收口：`crates/boki-relay`（不新建独立仓库）

- 将纯 Rust `boki-relay` 直接放入 `boki` workspace 的 `crates/boki-relay/`。桌面、手机与 Rust 服务端按同一个 SDK 提交构建，线协议不会漂移。
- 线协议类型、房间地址与 `HostHello` 签名/验签的唯一来源是 SDK 的 `byok-relay-wire`，桌面、手机与 Rust 服务端共用它。`crates/boki-relay` 只剩服务端与唤醒适配器。
- `boki-relay` 运行时仅依赖 `byok-relay-wire`、`base64`、`serde`、`serde_json`、`url`、`thiserror`、`tokio`、`tokio-tungstenite`、`tokio-rustls`、`rustls`、`webpki-roots`、`futures-util`、`uuid`、`async-trait`，**不依赖 `byok-wire`**：
  - 物理层面确保中继二进制不包含 `AES-256-GCM`、`HPKE` 或 `direct_channel` 解密逻辑；
  - 自托管 `crates/boki-relay/Dockerfile` 无需任何私有 Git 仓库凭证即可完成独立多阶段构建：`byok-relay-wire` 来自公开的 `byok-rust`，且不依赖别的 byok crate。

### D2. 非托管隐私承诺（Zero-Knowledge / Non-Custodial）

`boki-relay` 严格遵守非托管定位：

- **无明文存储**：仅在内存中瞬时路由 `pair_request`/`pair_response` 与 `direct_channel` 密文帧，不写数据库、不落盘消息日志、不保留离线消息队列。
- **无解密密钥**：不持有任何 Host 或 Phone 私钥、配对秘密或会话密钥；所有业务载荷端到端加密仍由 `byok_wire::direct_channel` 负责。
- **无 Agent 执行与无模型凭证**：不运行 LLM、不托管工具调用、不保存任何 API Key 或 OAuth token。
- **无内置推送私钥**：不包含 APNs `.p8`/`.p12` 证书或 FCM 服务账号密钥。

### D3. 冻结的 P5 Relay Wire Contract v1 与 `HostHello` 自认证房间

1. **房间 ID（`<host_key_id>`）**：
   - 使用 RFC 4648 base64url 无填充编码（`URL_SAFE_NO_PAD`）。
   - `hostSignPublicKey` 与 `hostKemPublicKey` 均为 65 字节未压缩 SEC1 P-256 公钥点（`0x04 || X_32 || Y_32`），必须位于曲线上且互不相等。
   - 房间 ID 必须严格等于 `base64url_no_pad(SHA-256(b"byok-direct-host-key-id-v1\n" || sign_65 || kem_65))`（43 字符），与 `byok_wire::direct_channel::HostIdentity::id()` 逐字节一致，且必须同时匹配 URL `<host_key_id>` 与 `HostHello.hostKeyId`。
2. **`HostHello` P-256 ECDSA 鉴权**：
   - Host 在 `GET /relay/v1/room/<host_key_id>/host` 建立 WebSocket 后的 `10s` 内必须发送首条文本 JSON `host_hello`。
   - 校验时钟偏移 `|now_ms - timestampMs| <= 300_000`（±5 分钟）及 `instanceId`（1..=64 字节可打印非空白 ASCII）。
   - 签名消息：`b"boki-relay-host-auth-v1\n"` 拼接 UTF-8 `"{hostKeyId}\n{instanceId}\n{timestampMs}"`。
   - 签名格式：64 字节定长 IEEE P1363 `(r_32 || s_32)` ECDSA-P256-SHA256。
   - 任一校验失败或超时立即以 WS close **`4001` (`"unauthorized_host"`)** 关闭。
3. **HTTP / WebSocket 路由表**：

| 路由 | 语义 | 关键约束 |
| --- | --- | --- |
| `GET /healthz` | 健康检查 | `200 {"ok":true,"service":"boki-relay","version":1}` |
| `GET /relay/v1/room/<id>/host` | Host 常驻复用 WS | 首帧 `HostHello`；回复 `host_ready`；支持 `ping`/`pong`、`wake_register`/`wake_ack` |
| `POST /relay/v1/room/<id>/remote/v1/pair` | 不透明配对转发 | body ≤ `64 KiB`；离线触发 wake 并返 `503 {"error":"host_offline"}`；`10s` 超时返 `504`；透传 Host 返回的 HTTP status、`Retry-After` 与 body |
| `GET /relay/v1/room/<id>/remote/v1/ws` | Phone `direct_channel` WS | 每房间上限 `16` 并发（超限返 `429` 或 close `1013 "room_full"`）；离线触发 wake 并返 `503` 或 close `1013 "host_offline"`；文本原样转发、二进制按 `URL_SAFE_NO_PAD` 封包 |

### D4. `4000` 抢占待机与多实例语义

当同一房间已有在线 Host WS 且新连接通过 `HostHello` 校验时：

- 若 `old.instanceId != new.instanceId`：以 **`4000` (`"superseded_by_newer_host"`)** 关闭旧 Host WS；旧 Host 进入 **Superseded 待机态，禁止自动重连**（避免两台设备互抢连接风暴），仅在用户显式 `resume_relay()` 后重新上线。
- 若 `old.instanceId == new.instanceId`：以 **`4002` (`"reconnected_same_instance"`)** 关闭旧 Host WS（同实例网络闪断重连）。
- 挂在旧 Host WS 上的全部手机 WS 统一以 **`1012` (`"host_reconnected"`)** 关闭，触发手机端重连并重新握手。
- 新 Host 收到 `{"type":"host_ready","version":1,"hostKeyId":"...","supersededPrevious":true|false}`。
- 关闭信号通过独立高优先通道下发，不会被旧连接积压帧阻塞。

### D5. Cloudflare Durable Object WebSocket Hibernation 兼容性设计

官方 Relay 与自托管 Relay 均为交付目标，用户可选择其中一项或沿用自有隧道。默认关闭远程。使用自托管时，官方服务离线也不能影响配对、执行、收发或吊销，连接失败也不得自动改走官方服务。

- [Room](../../workers/boki-relay/src/room.ts) 按 `host_key_id` 寻址。WebSocket attachment 保存恢复路由所需的连接信息。可选的 `wake_target` 在 DO SQLite 中单独保存 provider、endpoint、opaque_token 和更新时间，收到清空登记时删除。该元数据不属于会话正文，但仍需纳入隐私告知和清理验收。
- DO 从休眠唤醒后，可直接从 attachment 恢复旧 `instanceId` 以判定 `4000` vs `4002`，并继续把 `pair_request` / `frame` / `phone_close` 路由到对应连接；`ping`/`pong` 可走 DO 自动响应而不打断休眠。
- 自托管用户直接运行 `crates/boki-relay`（配合反向代理终结公网 TLS），与边缘部署共享完全相同的 Wire Contract v1。

### D6. 无密钥 `PushWakeAdapter` 边界

- Room 支持 Host 发送 `wake_register` 注册或清空（`"target": null`）一个不透明唤醒目标 `PushWakeTarget { provider, endpoint, opaqueToken }`，回复 `wake_ack { registered }`。
- `PushWakeProvider` 封闭枚举为 `noop` | `webhook` | `apns_stub` | `fcm_stub`。
- 提供三类内置适配器：
  - `NoopWakeAdapter`：默认无网络动作；
  - `MemoryWakeRecorder`：测试用内存记录器；
  - `WebhookWakeAdapter`：仅允许 `https://`（回环 `http://` 需显式开启），仅发送 `{ hostKeyId, reason, opaqueToken, timestampMs }`，绝不包含配对数据或业务载荷。
- `apns_stub` / `fcm_stub` 仅标记无密钥边界：若无外部运营商桥接服务，`WebhookWakeAdapter` 以 `WakeError::KeylessStub` 显式失败闭环，中继本身不存储任何推送证书。

### D7. 默认关闭的可选 `LAN / Tailnet Direct` 热切换

- **默认关闭**（严格保持 ADR-0003 D1 的“默认仅 `127.0.0.1`”原则）。
- 仅在用户显式开启后，桌面端额外绑定一个**仅暴露 `/remote/v1/ws`** 的直连监听器（拒绝 `/remote/v1/pair` 返回 `404`），发现并通告 RFC1918 LAN、Tailscale CGNAT **`100.64.0.0/10`**、全局单播 IPv6 与可选手工 userspace Tailnet 地址（`__bokiRoutes` 控制帧，始终走已加密 `HostSession` 内部）。
- 手机端仅在 **`in_flight_rpcs == 0` 空闲窗口**探测候选直连地址（只限局域网、Tailnet 与全局单播 IPv6），完成完整的 `PhoneSession` 双向密钥握手（严格核对固定 `PairedHost` 公钥，无明文降级），成功后原子热切换至 `TailnetDirect` / `LanDirect`；直连断开或心跳超时时自动无缝回落至中继/隧道。

### D8. `8 KiB` 双优先级成帧与 `20s` 主动心跳

- **高优先级通道**：RPC 调用、小回复（`<= 8192` 字节）、撤销通知、`__bokiRoutes` 以及每 **`20s`** 主动发送的 `{"__bokiPing":ts}` / `{"__bokiPong":ts}` 心跳（`10s` pong 超时）。
- **低优先级通道**：超过 `8192` 字节的载荷按 UTF-8 安全边界拆分为 `8192` 字节分片，会话一次只发一帧，保证任意高优先级帧最多等待一个 `8 KiB` 分片即可插队发送，消除弱网下的队头阻塞。
- 接收端重组器严格有界（总大小 `<= 2 MiB`、最多 `8` 条并发分片消息），并保持对未分片普通 JSON 帧的兼容。

---

## 3. 已接受残余风险与部署约束

- **元数据可见性**：中继运营方可见房间 ID（公钥哈希）、连接源 IP、连接时机、在线时长与密文帧长度，但无法解密载荷或冒充 Host。
- **`HostHello` 可在中继之间转交**：签名里没有中继地址。恶意中继可在 5 分钟内用它占走另一个中继上的房间，并改写那里的唤醒目标，桌面随后停在待机；它读不到内容，也不能冒充桌面。堵住它需要新的协议版本。
- **TLS 终结**：`boki-relay` 监听纯 HTTP/WS，公网自托管必须前置于可信 TLS 终结器（如 Caddy、Nginx、Traefik、Cloudflare Proxy 或 Tailscale Funnel）。
- **抗滥用**：自托管公网入口应在反代层配置连接速率限制与 IP 限流；`boki-relay` 内部已强制 `64 KiB` 配对请求体上限、`16` 并发手机上限、`64` 并发挂起配对上限及慢消费者断连保护（`1008 slow_consumer`）。
- **时钟同步**：`HostHello` 允许 ±5 分钟偏移，宿主与中继服务器需保持基础 NTP 同步。
