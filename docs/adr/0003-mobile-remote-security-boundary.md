# ADR-0003：移动端远程控制安全边界（继承 TS `ADR-0079`）

- **状态**：已采纳（P0 基线，2026-12-25）
- **继承来源**：`byok-sdk/docs/adr/ADR-0079-mobile-remote-control.md` 与 TS 参考实现：
  - `byok-sdk/examples/desktop-bot-app/src/host/connect/mobile-listener.ts:1-518`
  - `byok-sdk/examples/desktop-bot-app/src/host/connect/mobile-rate-limit.ts:1-200`
  - `byok-sdk/examples/desktop-bot-app/src/host/connect/mobile-revocations.ts:1-249`
  - `byok-sdk/examples/desktop-bot-app/src/host/connect/commit-fence.ts:1-154`
  - `byok-sdk/examples/desktop-bot-app/src/host/connect/phone-contract.ts:1-31`
  - `byok-sdk/examples/desktop-bot-app/src/host/connect/remote-bridge.ts:25-389`
  - `byok-sdk/examples/desktop-bot-app/src/host/connect/phone-sanitize.ts:1-1426`
  - `byok-sdk/examples/mobile-remote-app/src/transport/origin-gate.ts:1-154`
  - `byok-sdk/examples/mobile-remote-app/src/platform/lifecycle.ts:1-23`
  - `byok-sdk/examples/mobile-remote-app/src/state/store.ts:382,477,776`
- **实现位置**：D1–D3 与 D5 的监听、限流、会话和撤销在 SDK 的 `byok-remote`（[SDK ADR-0026](https://github.com/aimpact-inc/byok-rust/blob/fe8d24ef58224c4273e41bdba0e51289f95049a6/docs/adr/0026-remote-crates.md)）。D4 的方法清单和 D6 的过滤在本仓 `crates/boki-remote`，由 `BokiPhones` 接上
- **加密权威**：`byok-rust/crates/byok-wire/src/direct_channel.rs:1-67`（**零修改复用**）
- **关联文档**：[p0-capability-baseline.md](../research/p0-capability-baseline.md)、[ADR-0001](0001-pure-rust-nsh-and-shell.md)、[ADR-0002](0002-client-identities-and-testing.md)。

---

## 1. 背景

用户需要用手机查看 Bot 与线程、发送回合、取消执行以及处理待办 Ask（工具权限单次审批、确认卡决策与提问回答），而执行器、凭证和账本始终留在用户自己的桌面宿主上。因为 `cloudflared`、`tailscale serve` 或反向代理都会把远程流量以 `127.0.0.1` 来源转发到本机并可能改写 `Host` 头，远程入站不能信任来源 IP 或 `Host` 头，也不能复用本地回环管理端口。

---

## 2. 决定

### D1. 默认关闭、仅绑 `127.0.0.1` 的独立 `remote-port` 监听器

- **默认关闭**：桌面端未显式开启远程控制前，不绑定任何远程监听端口；关闭时立即断开全部已配对手机会话并关闭监听器，不中断正在运行的 Bot 或本地服务（`ADR-0079:46-49`）。
- **独立持久化端口**：监听端口独立持久化于 `<hostStorageRoot>/host/remote-port`（`mobile-listener.ts:25-26`），与本地回环管理端口、内置浏览器查看端口、inbound MCP 端口彻底分离，且严格绑定 **`127.0.0.1`（`exclusive: true`）**，严禁绑定 LAN 网卡（`mobile-listener.ts:446`）。
- **前置于公网可信 TLS 终结器**：所有远程路径必须由用户自有 TLS 终结器转发至 `http://127.0.0.1:<remote-port>`：
  - (a) 用户自有 Cloudflare Tunnel public hostname + Access 策略（Cloudflare One Agent / WARP 设备身份，手机端零 Cloudflare 凭证）；
  - (b) 用户自有 Tailscale `tailscale serve`（`*.ts.net` HTTPS）；
  - (c) 用户自建 VPS / 反向代理（公网可信 TLS 证书）。
  - 裸 LAN IP、WARP 内网 IP 路由与裸 tailnet IP 因无法提供平台根证书信任的 TLS 证书，明确不支持。
- **仅允许 HTTP 与 WebSocket**：排斥裸 TCP 与 QUIC；隧道配置指引只展示 `remote-port`，并严禁用户将隧道指向本地回环管理端口。

### D2. HTTP Framing 卫生检查（不把 `Host` / `127.0.0.1` 当作认证边界）

每条 HTTP 请求与 WebSocket Upgrade 在进入业务或密码学代码之前，必须通过等价于 `checkHttpFraming`（`mobile-listener.ts:117-205`）的严格校验：

1. **规范路径与空查询**：拒绝非 `/` 开头、`//` 开头、反斜杠、控制字符、dot-segment、百分号编码斜杠、任何 query string 与 `#` 片段（`400` / `404`）。
2. **极窄路由表**：仅响应 `POST /remote/v1/pair` 与 `GET /remote/v1/ws`（WebSocket Upgrade，非 Upgrade 请求返回 `426`）；其余路径一律 `404`（`mobile-listener.ts:22-23, 299-316`）。
3. **阻断跨站浏览器环境与走私头**：
   - 仅允许恰有一个非空、无空白/控制字符的 `Host` 头（仅作 HTTP 协议合法性校验，绝不用于授权判断）。
   - 拒绝 `Cookie`、`Origin`、`OPTIONS`、`Access-Control-Request-Method`、`Access-Control-Request-Headers` 与重复/非预期的 `sec-fetch-*` 头（仅放行无 `Origin` 时原生客户端携带的 `sec-fetch-mode: cors` 或 upgrade `websocket`，见 `mobile-listener.ts:154-179`）。
   - 拒绝重复 `Content-Length` 以及 `Content-Length` 与 `Transfer-Encoding` 并存；`GET`/`HEAD`/Upgrade 严禁携带请求体（`400`）。
   - 严格体积上限：配对请求体最大 `64 KiB`（`413`），握手期 WS 消息最大 `64 KiB`（`mobile-listener.ts:28-29`）。

### D3. 强制、不消耗二维码的 `429` 准入限流

限流器不可关闭，且运行于**读取请求体、执行非对称密码学与查询持久化存储之前**（`mobile-listener.ts:318-405`、`mobile-rate-limit.ts:124-196`）：

1. **Active-QR 门控**：无活跃配对二维码时，`/remote/v1/pair` 立即返回 `404 { error: "pairing_inactive" }`。
2. **监听级配对令牌桶（不消耗/不作废二维码）**：默认 `0.5 req/s`、突发 `5`、`maxTrackedKeys: 1`；超限返回 `429` + `Retry-After`。未通过或无效的配对请求绝不作废当前二维码——二维码仅在 10 分钟 TTL 到期、主人手动取消或一次原子兑换成功后结束（**已接受残余风险**：可达公网入口的泛洪可临时耗尽桶预算并拖慢配对，但无法毁掉有效二维码）。
3. **监听级握手 Upgrade 令牌桶与并发槽位**：默认 `10/s`、突发 `30`、`maxTrackedKeys: 1`；待握手 WS 上限 `32`，总活跃 WS 上限 `64`（`mobile-listener.ts:30-31, 398`）。
4. **按声称 `phoneId` 的握手桶**（`1/s`、突发 `5`、`maxTrackedKeys: 1024`）与**已认证会话帧桶**（`60/s`、突发 `120`、`maxTrackedKeys: 1024`），内存严格有界防 Sybil 撑爆。
5. 撤销隐私：未通过该手机私钥 PoP 证明之前，未知手机与已撤销手机返回完全相同的 `Error::HandshakeRejected`（`direct_channel.rs:34-35, 45`）。

### D4. `PHONE_REMOTE_METHODS` 13 方法白名单

严格采用 `remote-bridge.ts:25-33` 与 `phone-contract.ts:9` 定义的 13 个方法闭集，逐项理由与投影器见 [p0-capability-baseline.md §2](../research/p0-capability-baseline.md)：

`status`、`board.view`、`thread.report`、`thread.markViewed`、`activity.cards`、`activity.card`、`thread.open`、`thread.send`、`thread.cancel`、`thread.decideCard`、`activity.approve`、`activity.reject`、`thread.act`。

- 任何不在清单内的方法在分发前直接返回 `remote_method_forbidden` + `setupHint`。
- `thread.act` 额外强制 `itemKey.startsWith("q") && action == "answer"`（拒绝一切 widget 动作，`remote-bridge.ts:331-342`）；`thread.cancelCard`、所有 `bot.*`、`routine.*`、`group.*`、`watch.*`、`usage.*`、`keys.*`、`settings.*` 与桌面专属 **`RemoteApprover::AlwaysAllow`** 一律禁止。

### D5. `PhoneCommitCoordinator` 撤销线性化与快照外撤销账本

1. **内存提交围栏（`commit-fence.ts:33-154`）**：
   - `beginRevocation(phoneId)` **同步**将 `phoneId` 加入 `#fenced` 集合、中止该手机全部活跃会话的 `AbortController`，并先把撤销写进磁盘，再等这支手机正在执行的写入结束；不等读取，也不等其他手机或本地桌面任务。
   - `runLocalCommitUnderPhoneFence` 保护 `approve`/`reject` 等短提交；`guardPhoneLedgerTransaction` 只守护该手机发起的初始账本事务，一旦同步提交即置 `ledgerCommitted = true`，防止后续后台 Bot 推进因手机掉线/被撤销而受影响。
   - 任何撤销赢下竞态的调用必须 fail closed（`phone_revoked`），不写入存储，也不向被撤销手机发送回复或推送事件。
2. **快照外部的持久化单调撤销账本（`mobile-revocations.ts:11-249`）**：
   - 固定保存在 **`<hostStorageRoot>/remote/revocations.json`**，位于 S1 `snapshotStores`/`restoreSnapshot` 覆盖范围 `<hostStorageRoot>/host/` 之外，因此回滚旧快照绝不会复活已撤销手机。
   - Schema 封闭校验：`schemaVersion: 1`、单调递增 `generation`、`revocations: [{ phoneId, revokedAtMs, phoneSignPublicKeyHex? }]`；拒绝未知字段、重复项与符号链接。
   - 原子落盘：同目录唯一临时文件（`wx` + **`0600`**）→ 写入 → `fsync` 文件 → `rename` 覆盖 → `fsync` 父目录。
   - **Fail-closed**：当远程控制开启且 `revocations.json` 损坏或非普通文件时，抛 `RevocationLedgerDamagedError` 并拒绝启动远程监听器。启动加载时先围栏全部已列 `phoneId`，再清理恢复出来的旧存储中的残留行。
3. **手机端遗忘配对规则**：手机**仅**在收到经 Host 认证签名的撤销通知（`PhoneSession::receive_revocation`）或用户显式点击 Unpair 时删除本地配对信息；未认证的代理/边缘 `401`/`403`（如 Cloudflare Access 过期）**绝不视为撤销**，保留配对并提示检查隧道或登录态。

### D6. `phone_sanitize` 闭集出站投影

所有 RPC 回复与推送事件在加密出站前必须经过等价于 `phone-sanitize.ts:1346-1426` 的闭集 allowlist 投影：
- 按全部 13 个 `PhoneRemoteMethod` 穷举映射 `PHONE_RESULT_PROJECTORS`，新增方法缺少投影器即编译失败。
- 推送事件仅接受封闭的 `state` / `changed` / `draft` 三类（丢弃 `watch.auth`、登录挑战及包含额外 `event` 字段的载荷）。
- 错误文本按 `ERROR_LABELS` 映射为固定通用标签；剥离 report `surface` 组件正文、验证 URL、OAuth/device-code 登录挑战、bearer token 与本地文件系统路径。

### D7. 零修改复用 `byok_wire::direct_channel`

- 移动端与桌面端直接复用 **`byok-rust/crates/byok-wire/src/direct_channel.rs`**，本工作包与 P4 对 `byok_wire::direct_channel` **零修改**。
- 关键协议常量保持不变：
  - `VERSION = 1`
  - `SUITE = "byok-direct-v1.p256.hkdf-sha256.aes-256-gcm"`
  - `TRUST_MODE = "qr-pinned"`
  - `MAX_PLAINTEXT_BYTES = 2 MiB`、`MAX_WIRE_FRAME_BYTES = 4 MiB`（低于 NSH WebSocket `8 MiB` 上限）
  - `DEFAULT_MAX_FRAMES_PER_KEY = 65_536`
  - 无明文回退，严格拒绝 `Replayed`、`OutOfOrder`、`FrameLimitReached`、`DecryptFailed`。
- 移动端 `nsh.json` 声明 `network.http` `"*"` 仅限 `https`/`wss` 协议，并在唯一传输层执行 `assertPairedOrigin`（`origin-gate.ts:100-136`）锁死到 Keychain 中的已配对 Host origin；移动端原生插件仅负责 iOS Keychain（非同步本机项）与 Android Keystore 的不透明密钥读写，不含任何加解密或成帧代码。

### D8. 移动端前台权威对账（无后台保活与推送）

- 不引入 APNs/FCM 或后台执行任务；依赖 NSH `lifecycle()`、`wakeCount()` 与 `network()`（`lifecycle.ts:1-23`）。
- 回到前台时：丢弃已死 WebSocket → 建立新会话与临时密钥握手 → 重新订阅 → 依次拉取 `status`、`board.view`、`activity.cards` 与当前线程权威状态后，才允许渲染并激活待处理 Ask 操作（`store.ts:382,477,776`）。
- 点击批准/拒绝/回答期间断网未收到回执时：不做乐观完成，重连后不自动重发，先执行权威对账。

### D9. P4 与 P5 演进门禁

- **P4（隧道直连基线）**：优先交付用户自有隧道直连（Cloudflare Tunnel + Access WARP / `tailscale serve` / 自建 HTTPS 反代）以及上述完整安全边界。
- **P5（`boki-relay` 零知识中继与可选 `LAN / Tailnet Direct` — 已批准）**：详见 [ADR-0004](0004-p5-encrypted-relay-and-lan-direct.md)。P5 在 `boki` workspace 内新增纯 Rust `crates/boki-relay`（零解密密钥、不链接 `direct_channel` 加解密代码、支持 `HostHello` P-256 自认证房间、`4000` 抢占待机与无密钥 `PushWakeAdapter`），并允许默认关闭的 `LAN / Tailnet Direct`（`100.64.0.0/10`）E2EE 热切换与 `8 KiB` 双优先级成帧；上述 P0–P4 安全边界、`byok_wire::direct_channel` 零修改约束与 13 方法闭集保持不变。

---

## 3. 验收与验证

- 监听端口独立于本地 loopback 端口，默认关闭；关闭后立刻断开所有 WS 会话。
- 伪造 `Host`、`Cookie`、`Origin`、`OPTIONS`、`sec-fetch-site`、编码路径、超大 body（`>64 KiB`）全部在密码学与存储访问前拒止。
- 无活跃二维码返回 `404`；配对泛洪触发 `429` + `Retry-After` 但合法持有二维码者桶恢复后仍可完成一次原子兑换。
- 撤销线性化单测：撤销与 `approve`/`send` 竞态时，赢下的撤销阻止写入且无事件/回复外泄；模拟 S1 回滚恢复旧快照后，`<hostStorageRoot>/remote/revocations.json` 仍有效并阻断被撤销手机；损坏撤销账本拒绝启动监听。
- `PHONE_REMOTE_METHODS` 闭集与 `phone_sanitize` 测试覆盖全部 13 方法、拒绝 `thread.act` widget 动作、拒绝 `AlwaysAllow`、剥离report正文与认证材料。
- `byok_wire::direct_channel` 保持零 diff。
