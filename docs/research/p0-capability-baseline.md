# P0 能力基线与缺口矩阵

产品验收按 [P0–P5 方案](../plan.md) 进行。下表区分继承、简化淘汰和新增。行为参考取自 [TS 桌面和手机示例](https://github.com/aimpact-inc/byok-sdk/tree/b6a75d6db91fcbbec43e65447ea2504815466bdd/examples)，SDK 公开面以 [Cargo.lock](../../Cargo.lock) 对应的 [api.tsv](https://github.com/aimpact-inc/byok-rust/blob/1bab2e03d34ade4f2ec03a27727deb662033457d/api.tsv) 为准。Boki 初始取样提交为 `9c4c237`，应用锁定 SDK 提交 `1bab2e03`，即收进手机通道的主线。

## 1. 产品行为与归属

| 能力 | 处置 | 权威与验收边界 |
| --- | --- | --- |
| 桌面与手机 | 继承 NSH，淘汰 Mixed 壳与 Node Host | [ADR-0001](../adr/0001-pure-rust-nsh-and-shell.md) 规定 Pure Rust、共享 nsh-design 和整包更新。按目标编译，桌面专属依赖不进手机。版本由 Cargo.lock 给出。 |
| 进程内通信 | 新增 | [bridge.rs](../../src/bridge.rs) 使用 SDK HTTP 入口和 DeviceRoot。淘汰桌面 UI 与设备之间的常驻 loopback 服务。远程入口、临时网关另计。 |
| 账号、厂商与额度 | 继承 | SDK Accounts 和 Providers 负责账号隔离、配置和凭据。Boki 负责登录界面、额度、显式选择与脱敏状态。指定账号不可用时禁止换号。 |
| Skills、Plugins、MCP | 继承 | 由设备锁定技能内容，安装 Agent Plugins 1.1.0 不授予任何工具权限。远端 MCP 授权绑定服务地址和工具，长期授权留在桌面。 |
| 消息与回执 | 继承并分离身份 | [ADR-0002](../adr/0002-client-identities-and-testing.md) 区分请求、消息和执行回合。两个气泡可对应同一 Turn。Views 不能代替发送回执。 |
| 进度和审批 | 新增 | SDK Live 负责有界回放，Runs 持久化队首审批。客户端从快照恢复显示，不能根据进度推断审批结果。见第 3 节。 |
| 多 Bot 工作区 | 继承 | 每个 Bot 独立拥有配置、主线程、工作线程、审批及会话。一次开出多条工作线程只能验证单 Bot 调度。 |
| 频道（BBS） | 继承 | 桌面 Host 持有频道、话题、帖子、@ 路由、来源关系和话题预算。手机方法清单单独授权，不能据此裁剪桌面能力。 |
| Chief、Topic Lead 与专家 | 新增 | Chief 可指派、可关闭。负责人直接交付，专家默认只回黑板。改派和发布使用同一事务中的版本核对。 |
| 用户隧道与单机吊销 | 继承 | [ADR-0003](../adr/0003-mobile-remote-security-boundary.md) 保留一次性配对、每手机身份、提交时授权和闭集输出。远程仅开放第 2 节的方法。 |
| 官方与自托管 Relay | 新增 | [ADR-0004](../adr/0004-p5-encrypted-relay-and-lan-direct.md) 扩展 TS ADR-0079 的连接选择。Cloudflare 与 Rust 服务共用传输契约，必须能独立运行。 |
| 品牌、动效、布局 | 新增 | 第 5 节的状态来自 Host。UI 不持有执行或授权规则。 |
| 行业功能和高权限操作 | 简化淘汰 | 盯盘、定制报告和 IM 连接器由下游或插件提供。远程桌面、任意浏览器操作和设备配置不进入手机 RPC。 |

### 多 Bot 和 BBS 的验收边界

TS [ADR-0080](https://github.com/aimpact-inc/byok-sdk/blob/b6a75d6db91fcbbec43e65447ea2504815466bdd/docs/adr/ADR-0080-remove-rooms.md) 和 [ADR-0083](https://github.com/aimpact-inc/byok-sdk/blob/b6a75d6db91fcbbec43e65447ea2504815466bdd/docs/adr/ADR-0083-remove-cross-bot-delegate.md) 将跨 Bot 协作放在桌面 Host 的 BBS。旧群聊引擎和跨 Bot delegate 已退役。保留 `@Bot` 发帖、显式转发、话题预算和防循环规则。

[桌面工作台](../../src/desktop/mod.rs) 通过 [Personal Host](../../src/bridge.rs) 按 owner 分页载入所有 Bot。归档保留证据，工作线程归属由 SDK 决定。手机只取得原有投影。见[协作与验收](bot-collaboration.md)。

以已批准的 [ADR-0022](https://github.com/aimpact-inc/byok-rust/blob/e15c9442d2f56db875fb6f25faa61fc951a22058/docs/adr/0022-chief-topic-lead-and-bbs.md) 为准。AiphaBee 的 [groups.rs](https://github.com/aimpact-inc/aiphabee/blob/ec054669c3a5aef4b48bf545014d689122728a31/desktop/host-rs/src/groups.rs) 提供行为参照。验收需让两个不同身份进入同一话题，检查成员可见性、改派后旧 Lead 只保留证据、单次交付和强杀重启。总管按变更序号读取差量，单轮最多 2,000 tokens 且不超过 8 KiB，分页读完后才推进快照水位。用 `bbs_search` 和 `bbs_inspect` 按需查证，不为汇总进度逐个唤醒专家。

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
| **Tier 2：ToolGate（运行时工具闸门）** | 执行器在调用工具前请求宿主裁决（`Allow` / `Deny { reason }`） | `byok_runtime::{ToolGate,ToolCall,Verdict}`（`crates/byok-runtime/src/lib.rs:732-746`）；`byok_runtime::Descriptor::tool_gate: bool` | 支持单次批准/拒绝及策略管理；**仅在 `tool_gate: true` 的 runtime 上生效** | 可 via `activity.approve` / `activity.reject` 做单次批准或拒绝，通过 `Runs::pending_approval` / `Runs::decide_approval` 处理队首 | **Runtime 差异写进 `Descriptor`，严禁按名字分支**：当前 `byok-worker/src/pi.rs:110` 声明 `tool_gate: true`（内置 `pi` + `Gateway` MCP 走 `GatePermission`），而 `byok-worker/src/cli.rs:253` 对 `codex` / `claude` 声明 `tool_gate: false`（`tasks.rs:140` 报 `approval_interactive: Some(runtime.tool_gate && host_approves)`，UI 不得伪造交互式逐工具拦截承诺） |
| **Tier 3：RemoteApprover（远端 MCP 授权）** | 远端 MCP server 工具调用的设备级 URL 绑定 allowlist 与授权 | `byok_device::gateway::{RemoteApprover,ApprovalDecision,RemoteMcpStore,Gateway::serve_remote}`（`crates/byok-device/src/gateway/remote.rs:85,94,104,203`） | 独占支持单次批准、拒绝与 **`ApprovalDecision::AlwaysAllow`**（写入设备本机持久化 allowlist，且 `remote/store.rs:695` 持锁防止竞态复活） | **彻底禁止**（不加入 `PHONE_REMOTE_METHODS`，手机不可触发 `AlwaysAllow` 或修改设备级远端 MCP 授权表） | `AlwaysAllow` 会把授权持久化到特定远端 MCP URL，属于设备安全策略变更，必须仅由桌面端本机主人确认 |

---

## 4. 固定版本的 SDK 接口与验收缺口

SDK `1bab2e03` 已导出下列接口。升级依赖时直接核对新提交的 `api.tsv`，不在产品仓再维护一份完整导出清单。

| 范围 | SDK 入口 | 产品验收证据与限制 |
| --- | --- | --- |
| P1 | `Client::in_process`、`Identity::open_with_client`、`App::handle` | [真实进程验收](../../tests/e2e_bridge.rs) 使用临时目录、真实 Worker 和固定 Pi。模拟模型不证明外部厂商服务可用。 |
| P2 | `Accounts::open`、`Providers`、`Workers` | 账号探测测试与真实用户登录、跨平台打包分别记录。 |
| P3 | `Settings::live_snapshot_bytes`、`App::watch`、`Runs::pending_approval`、`Runs::decide_approval` | 进程内重连和持久化审批分别验证。Host 重启不恢复内存进度。 |
| P4 | `byok_remote`、`byok_wire::direct_channel` | [手机合约](../../crates/boki-remote/src/contract.rs)、[响应过滤](../../crates/boki-remote/src/sanitize.rs)、[接到 SDK 的边界](../../crates/boki-remote/src/bridge.rs)。撤销和监听由 [SDK 测试](https://github.com/aimpact-inc/byok-rust/blob/1bab2e03d34ade4f2ec03a27727deb662033457d/crates/byok-remote/tests/host.rs) 验收。外部隧道测试未配置时会直接返回，必须另留真机证据。 |
| P5 | `byok_remote` 的中继连接和直连、`byok_relay_wire`。中继服务端仍在本仓 | [Rust 服务测试](../../crates/boki-relay/tests/relay_server.rs)、[经过真实中继的连接](../../crates/boki-remote/tests/p5_relay_and_direct.rs)、[切换与撤销](../../tests/e2e_bridge.rs)、[SDK 的调度](https://github.com/aimpact-inc/byok-rust/blob/1bab2e03d34ade4f2ec03a27727deb662033457d/crates/byok-remote/src/scheduler.rs)、[Workers 测试](../../workers/boki-relay/test/relay.spec.ts)。桌面当前需要手填地址，官方入口与实际推送另验。本地测试不证明公网部署或推送到达。 |

## 5. Boki 柯基 4 态任务映射（`brand/boki`）

来源：`boki/brand/boki/README.md:1-59` 与 `boki/brand/boki/manifest.json:1-53`。仅用于 Boki 产品级提示区（48–64 逻辑像素，128×128 透明画布，straight alpha，`20 fps` / `50 ms` 每帧），**不替换具体 Bot 头像或任务列表图标**。

| 动效状态 | 源素材 | 帧数 / 时长 / 模式 | 静态回退 | Host / `byok_bot_collaboration::rules::Status` 精确映射 | 硬性禁止项 |
| --- | --- | --- | --- | --- | --- |
| `idle` | `product/idle/loop.webp`（精灵图 `sprites/idle.png` 9×9） | `80` 帧（`000–079`），`4000 ms`，`loop` | `product/idle/static.png`（帧 `000`） | 已连接且无待办的欢迎页 / 空闲区（`Status::Idle(_)`） | 离线、报错时不得假装待机；启用减少动态效果仅渲染 `static.png` |
| `working` | `product/working/loop.webp`（精灵图 `sprites/working.png` 4×4） | `16` 帧（`000–015`），`800 ms`，`loop` | `product/working/static.png`（帧 `000`） | 当前任务真正进入 `Status::Working { .. }` 执行态 | **`Status::Waiting { .. }`（排队、等待委派等）严禁播放小跑** |
| `needs-you` | `product/needs-you/frames/{000}.png`（精灵图 `sprites/needs-you.png` 5×5） | `22` 帧（`000–021`），`1100 ms`，`once-hold` | `product/needs-you/static.png`（帧 `021`） | `Status::NeedsYou(need)` 且 `need` 为 `Need::Question`、`Need::Card` 或 `Need::Approval` | `Need::Blocked` / `Need::Quota` / `Need::Failed` 沿用现有状态提示，不播放歪头；**严禁通过动画默认授权** |
| `ready-for-review` | `product/ready-for-review/frames/{000}.png`（精灵图 `sprites/ready-for-review.png` 6×6） | `32` 帧（`000–031`），`1600 ms`，`once-hold` | `product/ready-for-review/static.png`（帧 `031`） | **非 `main` 线程**进入 `Status::ReadyForReview { .. }` 且有新 `review_seq` | 按 `(thread_id, review_seq)` 去重，重渲染不重播；**播放结束严禁自动触发已读/验收/关闭任务**；`Status::Resolved` 无需播放 |

---

## 6. 范围与发布

官方 Relay、自托管 Relay、用户自有隧道都在产品范围内。三条路径共用手机权限和撤销规则。自托管不能依赖官方服务。发布前分别验证外部连通性、唤醒目标清除和断线恢复。产品范围的批准不授权部署，详见[验收方案](../plan.md)。
