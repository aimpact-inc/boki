# P0 能力基线与缺口矩阵（TS 基线 vs `byok-rust` vs `boki`）

> **基线快照（2026-12-25）**
> - TS 参考仓：`byok-sdk`（`docs/adr/ADR-0052-desktop-native-ui-nsh-mixed.md`、`docs/adr/ADR-0079-mobile-remote-control.md`、`examples/desktop-bot-app`、`examples/mobile-remote-app`）
> - Rust SDK 基线：`byok-rust@1702bebb`（`api.tsv` 共 9 个 crate 的公开导出表）
> - 品牌动效资产：`boki/brand/boki/`（`manifest.json` v0.1、`README.md`、`product/`、`sprites/`）
> - UI 组件底座：`nsh-design` `0.6.0` @ `2980cc07aa91d6987e32f3e00c4d4d6ed15ecf18`（NSH `0.11.0`，Apache-2.0）
>
> 本文是 `boki` P0 的单一能力盘点表。状态分类固定为三档：**继承**（保留原有语义/契约与安全不变量）、**简化淘汰**（移除 TS/Electron/双栈历史包袱或未批准能力）、**新增**（Boki 纯 Rust 新架构与品牌接入引入的新能力/上游契约）。P5（`byok-relay` 可选厂商中继）明确不属于已批准范围，仅作为 P4 之后的远期可选战略项单列门禁。

---

## 1. 总览：能力对照与缺口矩阵

| 能力域 | TS 基线 / 资产来源 | `byok-rust@1702bebb` 公开入口（`api.tsv`） | 处置 | 缺口与落点说明 |
| --- | --- | --- | --- | --- |
| 桌面壳与 UI 运行时 | Electron 已于 Cutover 删除；NSH Mixed（Rust `byok-shell` + QuickJS TSX，见 `ADR-0052:34-41`） | 无 UI crate（SDK 遵守 `ADR-0006` 产品与 SDK 边界） | **简化淘汰 → 新增** | 淘汰桌面 QuickJS TSX + `bridge-contract.json` stdio 双进程壳，改用纯 Rust NSH `0.11.0` + `nsh-design` `0.6.0`（见 `docs/adr/0001-pure-rust-nsh-and-shell.md`）；保留进程内/受控宿主边界与零网络 `capabilities.json` |
| 桌面端零网络权限边界 | `desktop-bot-app/nsh-app/capabilities.expected.json:1`、`nsh.json:8-22`、`ADR-0052:43-62, 239-247` | 无（由 Boki App 自身 `nsh.json` 声明） | **继承** | 桌面端永久拒绝 `network`、`process`、`fs`、`host` 与 `.nshpkg` OTA；`openUrl` 仅 `https`；`application: true`、`clipboard: true`、`notifications: true`；若无内置浏览器则不授予 `webview`，若启用则严格继承 `{ "hosts": [], "runtimeOrigin": true }` |
| 整包更新与维护锁 | `MaintenanceLock`（`byok-shell/src/maintenance.rs:77-221`）+ `nsh-updater` 三态交棒（`ADR-0052:79-125, 221-228, 255-261`） | 无（宿主外壳职责） | **继承** | 保留 `MaintenanceLock` + `nsh-updater` 整包更新、`Swapped` / `RolledBackVerified` / `InstallCorrupted` 三态判定、安装锁 `<data_dir>/updates/install-<root_hash>.lock`、`<part>.lock`、`pending-swap.json`、成对 Ed25519 输入（`BYOK_UPDATE_FEED_URL` + `BYOK_UPDATE_PUBLIC_KEY`）；禁用 `.nshpkg` OTA 与 `extensions`；禁止 `on_app_quit`（`QUIT_TIMEOUT = 200ms`）与 `installOnQuit()` |
| 客户端内嵌 HTTP 与身份打开 | TS Node Host 经 `listenLoopback` + `@byok-sdk/server` | 现有：`byok_device::http::Client::new(&str)`、`byok_device::identity::Identity::open(&DeviceRoot, Settings, Box<dyn Secrets>)` | **新增（上游待合入）** | **P1 目标入口尚未出现在 `byok-rust@1702bebb` `api.tsv`**：`Client::in_process` 与 `Identity::open_with_client`（由并行工作包 P1 补齐）。Boki 桌面端在 P1 合入前不自行复制 HTTP loopback 传输层 |
| 多账号管理（M4-13） | TS `desktop/nsh-app/src/features/settings/AgentsPanel.tsx`、`daemon.accounts`（见 `byok-rust/docs/adr/0012-placement-of-remaining-features.md`） | 规划见 `byok-rust/docs/plan.md:149`（M4-13）；`api.tsv` 尚无独立 `accounts` 模块导出 | **新增（上游跟踪）** | 按 `M4-13`：`byok-device` 管理隔离 CLI 配置目录（`CLAUDE_CONFIG_DIR`、`CODEX_HOME`）、登录与按账号读额度，`byok-platform` 负责 macOS 删号清钥匙串，`byok-worker` 按环境变量运行；`conn.hello` 报 `accounts`、`offer` 带 `account`，未知/已删账号认领前以固定错误码拒绝，**不回退到默认账号** |
| Providers / 模型路由与凭据 | TS `@byok-sdk/keys/model-route` + `custody` 子进程（`ADR-0052:49-53`） | 现有：`byok_device::providers::{Profile,KeyState,KeyChange,Place,Provider,Protocol,ProviderAccess,ProviderError}`、`byok_platform::key_store` | **继承（简化淘汰 TS 双份校验）** | 淘汰 QuickJS 侧方案 A 字符串滞留与 `model-route` TS 复写；纯 Rust 直接在宿主层消费 `byok_device::providers` 与 `byok_platform::key_store`，UI 只传递编辑动作与脱敏状态（`KeyState::{Stored,Missing,NotNeeded}`），不在 UI 日志/状态树留存明文 key |
| Skills 技能包 | TS `settings.skills` / `bot.skills` | 现有：`byok_device::skills::Skills::{new,from_root,list,pin,remove,contains}`、`PinnedSkill`、`SkillError` | **继承** | 直接调用 `byok_device::skills::Skills` 与 `TaskAdmission::with_skills`、`Introduction::with_skills`，保持技能内容锁定与按 runtime 交付 |
| Plugins 插件包 | TS 放弃 `byok.plugin.json`，迁至 Agent Plugins 1.1.0（`byok-sdk#3400`） | 现有：`byok_device::plugins::Plugins::{open,list,preview,install,remove,reserve_toolset}`（`byok-rust/docs/adr/0013-plugin-package.md:1-10`） | **继承（淘汰旧 manifest）** | 仅支持公开 Agent Plugins 1.1.0 文件夹格式；包内只声明不授权，插件自带技能与远端 MCP 经 `Plugins::skills()` / `Plugins::remote_mcp()` 接入 |
| MCP（stdio & 远端）与 `RemoteApprover` | TS `tools.*` / `connect.mcp*` | 现有：`byok_device::gateway::{Gateway::serve_remote,RemoteMcpStore,RemoteAuth,RemoteApprover,ApprovalDecision,GatePermission,Serving}`、`byok_device::toolsets::Toolsets::{plugins,with_plugins}` | **继承** | `RemoteAuth::{None,BearerToken,ApiKey,OAuth}` 凭据全归 `KeyStore`；`ApprovalDecision::AlwaysAllow`（写入 URL 绑定 allowlist）**仅限桌面端本机**，严禁暴露给移动端远程通道 |
| Bot 协作状态机与实时快照 | TS `@byok-sdk/bot-collaboration`、`@byok-sdk/cloud` 折叠（原 `ui-runtime` 已并入 `cloud`，`ADR-0052:248-253`） | 现有：`byok_bot_collaboration::turns::Turns::{create,describe,profile,say,command,answers,next_wake,advance,retry}`、`views::Views::{new,attempt,bots,locate,observed,routines}`、`rules::{Status,Need,Idle,Review,Live,Receipt,Reply,Request,decide_once}`、`byok_host::http::Live` | **继承 + 新增（上游待合入）** | 淘汰 Node 侧 `@byok-sdk/ui-runtime` / `cloud` 折叠；状态合法性只归 `byok_bot_collaboration::rules` 与 `byok-kernel`。**P3a 目标入口 `Settings::live_snapshot_bytes` 与统一 `Live` 快照导出尚未出现在 `byok-rust@1702bebb` `api.tsv`**（由并行工作包 P3a 补齐；当前仅有 `byok_bot_collaboration::rules::Live` 与 `byok_host::http::Live`） |
| Run 审批决策接口 | TS `activity.approve` / `activity.reject`（经 `RemoteBridgeHost`） | 现有：`byok_host::runs::Runs::{new,apply,submit,report,offer,cancel,get,artifacts,clean,clean_blobs,give_home,greet,next_wake,put,retire,store,blobs,take_home}` | **新增（上游待合入）** | **P3b 目标入口 `Runs::pending_approval` 与 `Runs::decide_approval` 尚未出现在 `byok-rust@1702bebb` `api.tsv`**（由并行工作包 P3b 补齐），补齐前 Boki 不得在 store 或 UI 层绕过 `byok_host::runs::Runs` 自造审批表 |
| 客户端三身份与幂等重试 | TS 依赖 `approvalId` / `cardId` / `actionKey` 与 `reactionMessageKey` | 现有：`byok_bot_collaboration::rules::{Request,Receipt,Answer,Reply::Turn,decide_once}`、`byok_bot_collaboration::TurnId`、`turns::Said` | **继承 + 新增规范** | 确立 `RequestKey` / `MessageKey` / `TurnId` 三身份与 15s watchdog 原键重试契约（见 `docs/adr/0002-client-identities-and-testing.md`），严禁通过扫描 `Views` 猜测是否提交成功 |
| 移动端远程控制（安全边界） | `ADR-0079`、`desktop-bot-app/src/host/connect/{phone-contract.ts,mobile-listener.ts,mobile-rate-limit.ts,mobile-revocations.ts,commit-fence.ts,phone-sanitize.ts,remote-bridge.ts}`、`mobile-remote-app/` | 现有：`byok_wire::direct_channel`（v1，`SUITE = "byok-direct-v1.p256.hkdf-sha256.aes-256-gcm"`、`TRUST_MODE = "qr-pinned"`、`MAX_PLAINTEXT_BYTES = 2 MiB`、`MAX_WIRE_FRAME_BYTES = 4 MiB`、`DEFAULT_MAX_FRAMES_PER_KEY = 65_536`） | **继承** | 零修改 `byok_wire::direct_channel`；纯 Rust 宿主复刻默认关闭的 `127.0.0.1` `remote-port` 监听、HTTP framing 卫生、不消耗二维码的 `429` 限流、`PHONE_REMOTE_METHODS` 13 方法白名单、`PhoneCommitCoordinator` 撤销线性化与 `remote/revocations.json`（`0600`，fsync+rename）、`phone_sanitize` 闭集投影、前台权威对账（见 `docs/adr/0003-mobile-remote-security-boundary.md`） |
| 移动端外壳与平台能力 | `mobile-remote-app/`（`nsh/mobile` `TabBar`、`nsh/base` `NavStack` + `NavPage`、`byok-keychain`、`capabilities.expected.json:1`） | 现有：`byok_wire::direct_channel::{PhoneKeys,PhoneSession,PendingPairing,PairedHost,QrPayload}` | **继承（简化淘汰 QuickJS crypto 副本）** | 保留 `44pt`/`48dp` 触控规范、单主题文件、底部三 tab（`Asks`/`Bots`/`Host`）、`NavStack` 侧滑返回、安全区、下拉刷新、`https`/`wss` `"*"` + 单一配对源站闸门、Keychain/Keystore 仅存不透明密钥；纯 Rust 移动端直接消费 `byok_wire::direct_channel`，淘汰 JS/Rust 双份协议实现风险 |
| Boki 柯基 4 态动效与品牌 | `boki/brand/boki/{README.md,manifest.json,product/,sprites/}`（当前 `desktop-bot-app` 尚未接入，`boki/README.md:5`） | 无（纯前端品牌资产） | **新增** | 接入 `idle` / `working` / `needs-you` / `ready-for-review` 四态透明动效与 `static.png`（`20 fps`、`50 ms` 单调时钟、`48–64` 逻辑像素），严格映射 Host 状态，不取代 Bot 头像与列表图标，见 §5 与 `DESIGN.md` |
| 内置浏览器 / 外部截图 / 盯盘 / 群组 | TS `ADR-0073`（`browser.*`）、`ADR-0058`（`effects.*`）、`watch.*`、`group.*`、`feishu/dingtalk/wechat/notion/google/microsoft` | `byok-rust` `ADR-0008` 明确将盯盘、做梦等排除在核心协作 crate 首版外 | **简化淘汰（P0 不包含）** | P0 聚焦个人桌面 + 移动端遥控最小闭环；上述连接器、盯盘与群组不进入 `PHONE_REMOTE_METHODS` 与 P0 桌面主路径，避免扩大能力面与 `capabilities` 授权 |
| 厂商中继 `byok-relay`（P5） | TS `ADR-0079:158-160` 明确否决vendor relay、STUN/TURN、APNs/FCM | 无 | **明确延期（非已批准范围）** | P4 先走用户自有隧道（Cloudflare Tunnel + Access WARP / `tailscale serve` / 自建 HTTPS 反代）。**P5（`byok-relay`）必须另立 ADR 并经 owner 签核隐私、成本、威胁模型后才可进入排期** |

---

## 2. `PHONE_REMOTE_METHODS` 13 方法逐项清单（单一权威）

以下 13 个方法逐字源自 TS 基线：
- 定义：`byok-sdk/examples/desktop-bot-app/src/host/connect/remote-bridge.ts:25-33`（`PHONE_REMOTE_METHODS`）
- 移动端无 Node 导出：`byok-sdk/examples/desktop-bot-app/src/host/connect/phone-contract.ts:1-31`（第 9 行重导出）
- 闭集投影表：`byok-sdk/examples/desktop-bot-app/src/host/connect/phone-sanitize.ts:1346-1364`（`PHONE_RESULT_PROJECTORS`，编译期穷举校验）
- 单测锁定长度 `13`：`byok-sdk/examples/desktop-bot-app/src/host/connect/remote-bridge.test.ts:192-201, 275`

| # | 方法名（逐字） | 分类 | TS 权威出处 (`file:line`) | 闭集投影器（`phone-sanitize.ts`） | 保护什么（为什么允许 / 风险边界） |
| --- | --- | --- | --- | --- | --- |
| 1 | `status` | 只读状态 | `remote-bridge.ts:26`、`phone-contract.ts:9` | `projectHostState`（`phone-sanitize.ts:141-157, 1351`） | 允许手机确认 Host 处于 `starting`/`running`/`stopped` 与 `activeWork`；只放行 `state`、`pid`、`activeWork`、固定枚举 `reason`、`storeRefused`、`storeNotBound`，防止泄漏内部异常栈 |
| 2 | `board.view` | 只读看板 | `remote-bridge.ts:26`、`phone-contract.ts:9` | `projectBoardView`（`phone-sanitize.ts:1284-1340, 1352`） | 允许手机读取 Bot 列表、线程摘要、角色/模型目录与 `{ key, label }` 封闭 `providerLabels` / `bot.threadProviders`（不含密钥或本地路径）；丢弃未声明字段并清空 `topicNeedsYou` |
| 3 | `thread.report` | 只读报告元数据 | `remote-bridge.ts:27`、`phone-contract.ts:9` | `projectReportRead`（`phone-sanitize.ts:190-200, 1353`） | 仅返回 `{ rev, summary, items: [{ ref }] }`，**主动剥离 report `surface` 正文组件树**（防止未受信/重型报表数据与绑定 payload 进入手机端），完整报告仍回桌面查看 |
| 4 | `thread.markViewed` | 最小已读标记 | `remote-bridge.ts:27`、`phone-contract.ts:9` | `projectNull`（`phone-sanitize.ts:159-161, 1354`） | 允许用户在手机端实际打开查看线程后清除未读/待审角标；仅接受空返回，不触发任务关闭、验收或归档 |
| 5 | `activity.cards` | 只读待批列表 | `remote-bridge.ts:28`、`phone-contract.ts:9` | `projectActivityCards`（`phone-sanitize.ts:435, 1355`） | 允许手机 `Asks` 页聚合待处理权限审批/活动卡片列表，受投影器字段白名单与错误文案替换保护 |
| 6 | `activity.card` | 只读单卡详情 | `remote-bridge.ts:28`、`phone-contract.ts:9` | `projectActivityCard`（`phone-sanitize.ts:410-414, 1356`） | 允许手机展示单张审批卡摘要与动作参数供人工判断；调用 `sanitizeCardDisplayText` / `containsLocalFilesystemPath` 防护本机敏感路径外泄 |
| 7 | `thread.open` | 会话控制 | `remote-bridge.ts:29`、`phone-contract.ts:9` | `projectThreadOpen`（`phone-sanitize.ts:163-166, 1357`） | 允许手机为选定 Bot 开启新线程并仅选用 `board.view` 给出的 `bot.threadProviders`；返回值只投影 `{ threadId }` |
| 8 | `thread.send` | 会话控制 | `remote-bridge.ts:29`、`phone-contract.ts:9` | `projectThreadSend`（`phone-sanitize.ts:168-171, 1358`） | 允许手机向现有线程发送一轮指令；返回值只投影 `{ turnId }`，写入路径受 `PhoneCommitCoordinator` 撤销围栏与 `guardPhoneLedgerTransaction` 保护 |
| 9 | `thread.cancel` | 会话控制 | `remote-bridge.ts:29`、`phone-contract.ts:9` | `projectThreadCancel`（`phone-sanitize.ts:179-186, 1359`） | 允许手机在外出时急停正在执行的回合；仅投影 `{ turnId, result, conclusion? }` 且 `result` 限定为 `cancelled`/`cancel_pending`/`already_settled` |
| 10 | `thread.decideCard` | 确认卡决策 | `remote-bridge.ts:30`、`phone-contract.ts:9` | `projectNull`（`phone-sanitize.ts:1360`） | 允许手机确认或拒绝 Bot 提议的确认卡（依赖 Host 端 `cardId`/`actionKey` 幂等与撤销线性化）；不包含 `thread.cancelCard`（`remote-bridge.ts:122` 显式排除） |
| 11 | `activity.approve` | 工具权限批准（单次） | `remote-bridge.ts:30`、`phone-contract.ts:9` | `projectNull`（`phone-sanitize.ts:1361`） | 允许手机对单次工具审批执行批准（`runLocalCommitUnderPhoneFence` 保护）；**不赋予永久免确认规则或 `RemoteApprover::AlwaysAllow`** |
| 12 | `activity.reject` | 工具权限拒绝 | `remote-bridge.ts:30`、`phone-contract.ts:9` | `projectNull`（`phone-sanitize.ts:1362`） | 允许手机拒绝待处理工具审批；返回值严格限定为 `null`，避免错误文本回传内部路径或凭证 |
| 13 | `thread.act` | Ask 回答（受限） | `remote-bridge.ts:31, 331-342, 372-375`、`phone-contract.ts:9` | `projectThreadAct`（`phone-sanitize.ts:173-177, 1363`） | 仅允许回答 Ask 问题：**TS 代码实现强制校验 `itemKey.startsWith('q') && action === 'answer'`**（`remote-bridge.ts:339`，移动端镜像校验见 `mobile-remote-app/src/transport/origin-gate.ts:141-154`），拒绝一切 widget 动作并返回 `remote_method_forbidden`（`setupHint: 'desktop'`）。注：`ADR-0079:99` 正文曾泛称“工具批准/拒绝与 Ask 回答”，实际代码已将工具批准/拒绝拆给 `activity.approve`/`activity.reject`，`thread.act` 仅负责 `q*` 提问回答，Boki 按更严格的代码契约继承 |

**明确排除在手机端之外的方法组**（返回 `remote_method_forbidden` + `setupHint`，见 `remote-bridge.ts:36-142, 353-369`）：
- `keys.*`、`agents.*`、`settings.*`、`permissions.*`、`rules.*`、`connect.*`、`effects.*`、`shell.*`、`browser.*`、`tools.*`、`plugins.*`、`google.*`、`drive.*`、`microsoft.*`、`onedrive.*`、`feishu.*`、`dingtalk.*`、`notion.*`、`wechat.*`、`dingtalkRobot.*`、`wecomRobot.*`、`imPush.*`、`usage.*`
- 以及虽在 `REMOTE_BRIDGE_METHODS` 内但超出手机职责的方法：`bot.*`、`routine.*`、`group.*`、`topic.setBudget`、`watch.view` / `watch.setState`（可能携带 Cloudflare 登录挑战）、`thread.{clear,rename,close,reopen,review,forward,cancelCard,retryReportBlock}`、`product.call`

---

## 3. 三层审批模型（Approval Tiers）

| 层级 | 触发对象与权威来源 | `byok-rust` 关键类型 / 行为证据 | 桌面端能力 | 移动端远程能力 | 安全边界 |
| --- | --- | --- | --- | --- | --- |
| **Tier 1：Bot Card / Question** | Bot 协作层的确认卡（`Card`）与向主人提问（`Question`） | `byok_bot_collaboration::rules::{Ask::Card,Ask::Question,Need::Card,Need::Question,Command::Card,Receipt,Reply}`（`rules/thread.rs:355-358`） | 可批准、拒绝、回答、取消卡、配置长期免确认规则 | 可 via `thread.decideCard` 确认/拒绝卡片，via `thread.act`（仅 `q*` + `answer`）回答提问；**禁止 `thread.cancelCard` 与改写免确认规则** | 写入须受 `RequestKey` + `digest` 幂等保护与 `PhoneCommitCoordinator` 撤销围栏；动画永不默认授权 |
| **Tier 2：ToolGate（运行时工具闸门）** | 执行器在调用工具前请求宿主裁决（`Allow` / `Deny { reason }`） | `byok_runtime::{ToolGate,ToolCall,Verdict}`（`crates/byok-runtime/src/lib.rs:732-746`）；`byok_runtime::Descriptor::tool_gate: bool` | 支持单次批准/拒绝及策略管理；**仅在 `tool_gate: true` 的 runtime 上生效** | 可 via `activity.approve` / `activity.reject` 做单次批准或拒绝（待 P3b `Runs::pending_approval` / `Runs::decide_approval` 落盘后闭环） | **Runtime 差异写进 `Descriptor`，严禁按名字分支**：当前 `byok-worker/src/pi.rs:110` 声明 `tool_gate: true`（内置 `pi` + `Gateway` MCP 走 `GatePermission`），而 `byok-worker/src/cli.rs:253` 对 `codex` / `claude` 声明 `tool_gate: false`（`tasks.rs:140` 报 `approval_interactive: Some(runtime.tool_gate && host_approves)`，UI 不得伪造交互式逐工具拦截承诺） |
| **Tier 3：RemoteApprover（远端 MCP 授权）** | 远端 MCP server 工具调用的设备级 URL 绑定 allowlist 与授权 | `byok_device::gateway::{RemoteApprover,ApprovalDecision,RemoteMcpStore,Gateway::serve_remote}`（`crates/byok-device/src/gateway/remote.rs:85,94,104,203`） | 独占支持单次批准、拒绝与 **`ApprovalDecision::AlwaysAllow`**（写入设备本机持久化 allowlist，且 `remote/store.rs:695` 持锁防止竞态复活） | **彻底禁止**（不加入 `PHONE_REMOTE_METHODS`，手机不可触发 `AlwaysAllow` 或修改设备级远端 MCP 授权表） | `AlwaysAllow` 会把授权持久化到特定远端 MCP URL，属于设备安全策略变更，必须仅由桌面端本机主人确认 |

---

## 4. `byok-rust` 公开入口基线与上游待补缺口

### 4.1 `byok-rust@1702bebb` `api.tsv` 已就绪核心入口

- **`byok-device`**：
  - `byok_device::identity::Identity::{open,installation,pairing,has_unfinished_pairing,is_revoked,pair,resume,access_token,reject_token,sign,abandon_pairing_elsewhere,unpair}`
  - `byok_device::http::Client::{new,origin,send,upload,download}`
  - `byok_device::providers::{Profile,KeyState,KeyChange,Place,Provider,Protocol,ProviderAccess,DiscoveredModel,CacheRetention,ProviderError}`
  - `byok_device::skills::Skills::{new,from_root,list,pin,remove,contains}`
  - `byok_device::plugins::Plugins::{open,list,preview,install,remove,reserve_toolset,skills,remote_mcp}`
  - `byok_device::gateway::{Gateway::serve_remote,GatePermission,RemoteApprover,ApprovalDecision::AlwaysAllow,RemoteAuth,RemoteMcpStore,Serving}`
  - `byok_device::toolsets::Toolsets::{plugins,with_plugins}`
  - `byok_device::worker::Workers::{open,runtimes,list_providers,list_models}`
- **`byok-host`**：
  - `byok_host::runs::Runs::{new,apply,submit,report,offer,cancel,get,artifacts,clean,clean_blobs,give_home,greet,next_wake,put,retire,store,blobs,take_home}`
  - `byok_host::http::{App,Live}`
  - `byok_host::extensions::{Actions,Registry,Action,Asker,Connector,Credential}`
  - `byok_host::schedule::{Schedule,Fields,Weekday}`
- **`byok-bot-collaboration`**：
  - `byok_bot_collaboration::{BotId,CardId,QuestionId,ThreadId,TurnId,PersonId}`
  - `byok_bot_collaboration::turns::{Turns,Parts,Said,Place,Choice,Answer,Approved,DeviceLimit}`
  - `byok_bot_collaboration::views::Views::{new,attempt,bots,locate,observed,routines}`
  - `byok_bot_collaboration::rules::{Request,Receipt,Answer,Reply,Decision,Command,Status,Need,Idle,Review,Live,Ask,Card,Question,Coalesce,decide_once}`
  - `byok_bot_collaboration::channel::{Channels,Channel,Incoming,Outgoing,Reply,Became}`
- **`byok-wire`**：
  - `byok_wire::direct_channel::{HostIdentity,HostKeyId,HostKeys,PhoneId,PhoneKeys,PairingSecret,QrPayload,PendingPairing,PairedHost,Redemption,redeem,HostSession,PhoneSession,PhoneStatus,SessionId,ServerAnswer,HelloAnswer,ConfirmAnswer,FenceResult,Error,DEFAULT_MAX_FRAMES_PER_KEY,MAX_PLAINTEXT_BYTES,MAX_WIRE_FRAME_BYTES}`

### 4.2 上游并行缺口（`api.tsv@1702bebb` 尚未合并，严禁在 Boki 侧伪造替身）

| 工作包 | 目标公开入口 | 阻塞的 Boki 能力 | 对齐依据 |
| --- | --- | --- | --- |
| **P1** | `Client::in_process`、`Identity::open_with_client`（`byok-device`） | 桌面端零网络 `capabilities.json` 下进程内直连本地 Host/Store，不经过 OS TCP loopback `Client::new` | 并行分支 `swarm-p1-inproc-6feb0914` |
| **P3a** | `Live`、`Settings::live_snapshot_bytes` | 桌面/移动端以单调字节快照读取实时运行态与设置，避免 UI 拆散多处轮询 | 并行分支 `swarm-p3a-live-3b2823e9` |
| **P3b** | `Runs::pending_approval`、`Runs::decide_approval`（`byok-host::runs::Runs`） | 统一读取与裁决 `ToolGate` 待审批 Run，打通桌面端与手机端 `activity.approve`/`activity.reject` 真实闭环 | 并行分支 `swarm-p3b-approval-eda55a52` |
| **M4-13** | 多账号隔离目录 / `conn.hello.accounts` / `offer.account` / 按账号额度（`byok-device`、`byok-worker`、`byok-platform`） | Settings 多账号新增、重登、改名、暂停、删除与额度展示 | `byok-rust/docs/plan.md:149`、`docs/adr/0012-placement-of-remaining-features.md` |

---

## 5. Boki 柯基 4 态任务映射（`brand/boki`）

来源：`boki/brand/boki/README.md:1-59` 与 `boki/brand/boki/manifest.json:1-53`。仅用于 Boki 产品级提示区（48–64 逻辑像素，128×128 透明画布，straight alpha，`20 fps` / `50 ms` 每帧），**不替换具体 Bot 头像或任务列表图标**。

| 动效状态 | 源素材 | 帧数 / 时长 / 模式 | 静态回退 | Host / `byok_bot_collaboration::rules::Status` 精确映射 | 硬性禁止项 |
| --- | --- | --- | --- | --- | --- |
| `idle` | `product/idle/loop.webp`（精灵图 `sprites/idle.png` 9×9） | `80` 帧（`000–079`），`4000 ms`，`loop` | `product/idle/static.png`（帧 `000`） | 已连接且无待办的欢迎页 / 空闲区（`Status::Idle(_)`） | 离线、报错时不得假装待机；启用减少动态效果仅渲染 `static.png` |
| `working` | `product/working/loop.webp`（精灵图 `sprites/working.png` 4×4） | `16` 帧（`000–015`），`800 ms`，`loop` | `product/working/static.png`（帧 `000`） | 当前任务真正进入 `Status::Working { .. }` 执行态 | **`Status::Waiting { .. }`（排队、等待委派等）严禁播放小跑** |
| `needs-you` | `product/needs-you/frames/{000}.png`（精灵图 `sprites/needs-you.png` 5×5） | `22` 帧（`000–021`），`1100 ms`，`once-hold` | `product/needs-you/static.png`（帧 `021`） | `Status::NeedsYou(need)` 且 `need` 为 `Need::Question`、`Need::Card` 或 `Need::Approval` | `Need::Blocked` / `Need::Quota` / `Need::Failed` 沿用现有状态提示，不播放歪头；**严禁通过动画默认授权** |
| `ready-for-review` | `product/ready-for-review/frames/{000}.png`（精灵图 `sprites/ready-for-review.png` 6×6） | `32` 帧（`000–031`），`1600 ms`，`once-hold` | `product/ready-for-review/static.png`（帧 `031`） | **非 `main` 线程**进入 `Status::ReadyForReview { .. }` 且有新 `review_seq` | 按 `(thread_id, review_seq)` 去重，重渲染不重播；**播放结束严禁自动触发已读/验收/关闭任务**；`Status::Resolved` 无需播放 |

---

## 6. 范围门禁

- **P0–P4 已批准主线**：文档与契约（P0）→ 进程内直连（P1）→ 纯 Rust 桌面外壳与 `ui`（P2）→ `Live` 与 `ToolGate` 审批打通（P3a/P3b）→ 用户自有隧道手机远程直连（P4）。
- **P5（`byok-relay`）未获批准**：仅记录为 P4 验证完成后的远期可选战略项。在立项 ADR 经 owner 批准前，不创建 relay crate、不预留 relay wire 字段、不引入厂商服务器或 APNs/FCM 依赖。
