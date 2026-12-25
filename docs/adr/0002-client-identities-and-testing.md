# ADR-0002：客户端三身份模型、15s Watchdog 与双轨测试策略

- **状态**：已采纳（P0 基线，2026-12-25）
- **关联文档**：[p0-capability-baseline.md](../research/p0-capability-baseline.md)、[ADR-0001](0001-pure-rust-nsh-and-shell.md)、[ADR-0003](0003-mobile-remote-security-boundary.md)、[DESIGN.md](../../DESIGN.md)。
- **权威代码出处**：
  - `byok-rust/crates/byok-bot-collaboration/src/rules/mod.rs:392-406, 468-514`（`Reply::Turn`、`Request<'a>`、`decide_once`）
  - `byok-rust/crates/byok-bot-collaboration/src/rules/retention.rs:13-72`（持久化 `Receipt` 与 `Answer`）
  - `byok-rust/crates/byok-bot-collaboration/src/turns.rs:1160-1166`（`Said` 与 `new: TurnId`）
  - `byok-rust/crates/byok-bot-collaboration/tests/ts/record.ts:61, 101`（TS `reactionMessageKey` 证据）

---

## 1. 背景

在 AI Agent 协作会话中，客户端发起一条命令或发送一条消息时，同时面临两类不可消除的事实：

1. **消息合并（Coalescing）**：当线程正在忙碌或处于收件合并窗口时，`byok_bot_collaboration` 会把多条并发或相继到达的消息并入同一个回合执行。`turns::Said` 携带候选 `new: TurnId`（`turns.rs:1163`），但 `rules::decide_once` 最终返回的 `Reply::Turn(turn_id)`（`rules/mod.rs:396`）可能是**已经存在的另一个 `TurnId`**。如果客户端把「客户端请求键」「单条消息标识」与「执行回合 ID」混成同一个 ID，就会在合并、重试或表情回应时发生身份错位。
2. **弱网丢包与进程挂起**：请求可能在服务端已提交持久化账本之后、回执抵达客户端之前断开（移动端切后台尤为常见）。如果客户端在超时后生成新键重发，就会重复执行副作用；如果客户端转而轮询 `Views` 猜测是否成功，则会因为合并、延迟或并发消息而误判。

同时，在 NSH `0.11.0` + `nsh-design` `0.6.0` 的纯 Rust 架构下，需要清晰划分无头逻辑测试与原生目标渲染测试的职责，避免在 SDK 契约里写死 `120Hz` 等硬件刷新率假设。

---

## 2. 决定

### D1. 客户端三身份模型（`RequestKey` / `MessageKey` / `TurnId`）

客户端在发送、展示、合并与审计全链路严格区分以下三个正交身份，任何一层不得互相替代或隐式转换：

| 身份 | 产生方与生命周期 | 对应 `byok-rust` 权威类型 | 核心职责与不变式 |
| --- | --- | --- | --- |
| **`RequestKey`** | 客户端在用户动作发起瞬间生成一次（跨网络重试不变，直到收到权威 `Receipt` 或用户取消） | `byok_bot_collaboration::rules::Request<'a> { key, digest, receipt }`（`rules/mod.rs:468-475`） | **幂等重试与动作去重键**。`decide_once` 对同 `key` + 同 `digest` 返回 `Decision::Unchanged(answer.reply)`；同 `key` + 不同 `digest` 拒绝为 `Refusal::RequestReused`；已过期回执拒绝为 `Refusal::RequestExpired`；任何拒绝不写入 `Receipt`（`rules/mod.rs:480-514`） |
| **`MessageKey`** | 客户端或入站消息边界为每条独立消息赋予的逻辑键 | 展示层/回应键（对应 TS `reactionMessageKey({ turnId, inputId })`，见 `record.ts:61,101`） | **消息级寻址与 UI 渲染去重键**。当多条用户消息合并入同一 `TurnId` 时，每条消息仍保留各自的 `MessageKey`，用于 `List` 稳定行 key、消息回应（reaction）与草稿对齐，不与 `RequestKey` 或 `TurnId` 混用 |
| **`TurnId`** | 服务端/协作账本在决定提交后确认（`Said.new` 仅作新回合候选） | `byok_bot_collaboration::TurnId`、`rules::Reply::Turn(TurnId)`（`rules/mod.rs:396`、`turns.rs:1163`） | **执行回合权威身份**。多个 `RequestKey` / `MessageKey` 可映射到同一个 `TurnId`；客户端以 `Reply::Turn(turn_id)` 为准绑定合并后的流式输出、取消与待审状态 |

**`Receipt` 持久化规则**：
- `byok_bot_collaboration::rules::Receipt`（`retention.rs:13-28`）只持久化 `key` 与可选 `Answer { digest, reply, at, look_at }`；`answer` 到期被 `Receipt::forget` 清理后，**`key` 本身永久保留**，保证重复投递永不再执行副作用（`retention.rs:3-4`）。
- 对外部动作 `Reply::Act { card, until }`，重放请求在 `decide_once` 中改存 `Reply::Done`（`rules/mod.rs:502-505`），确保外部动作绝不因客户端重试而执行第二次。

### D2. 权威 `Receipt` 确认、15s Watchdog 与禁止 `Views` 猜测

1. **Pending 账本状态**：客户端发起可变命令（`thread.send`、`thread.decideCard`、`activity.approve`/`reject`、`thread.act` 等）前，将 `{ requestKey, digest, messageKey?, submittedAtMs }` 记录到客户端 in-flight 表（桌面与移动各自维护，不写入伪造的「已完成」业务状态）。
2. **15s Watchdog 原键重试策略（桌面/长连接交互消息）**：
   - 若发出后 **15 秒**仍未收到权威 `Receipt` / `Reply` 且传输连接发生断开或超时，watchdog 触发**使用完全相同的原 `RequestKey` 与原 `digest` 重试**。
   - **严禁**在重试时生成新的 `RequestKey`；**严禁**修改请求载荷而沿用旧 `RequestKey`（否则触发 `Refusal::RequestReused`）。
   - 仅当服务端返回权威 `Receipt` 对应结果（如 `Reply::Turn(turn_id)`、`Reply::Done`、`Reply::Thread(thread_id)`）或明确业务拒绝（如 `Refusal::*` / `remote_method_forbidden` / `phone_revoked`）时，才从 in-flight 表结算该 `RequestKey`。
   - **移动端审批/Ask 特例（与 ADR-0003 / TS ADR-0079 D7 对齐）**：移动端从后台恢复时，对尚未确认的 Ask 决策（`activity.approve`/`reject`、`thread.decideCard`、`thread.act`）**不得盲目自动重放**，而是先向 Host 拉取权威状态完成对账（若桌面端已完成则直接更新为终态；若仍待批才重新开放操作），避免用户在不知情状态下跨端覆盖决策。
3. **禁止通过 `Views` 猜测提交结果**：
   - `byok_bot_collaboration::views::Views` 是读模型投影，**不是幂等确认权威**。
   - 客户端不得因「在 `Views` 列表中暂时没看到某条消息」就判定未提交并换键重发，也不得因「看到了相似文本」就假定某次 `RequestKey` 已成功。
   - 唯一允许用来推进 pending 状态机的来源是权威 `Receipt` / `Reply` 回执（以及移动端前后台恢复时用于**核销过期卡片可交互性**的权威快照对账）。

### D3. 双轨测试策略（`Headless` vs `--target`）与刷新率无关契约

Boki 采用互不替代的双轨测试：

| 轨道 | 工具与形态 | 覆盖范围 | 明确不负责什么 |
| --- | --- | --- | --- |
| **Track A：纯 Rust 逻辑与无头 UI 测试** | `cargo test` + `nsh_testing::Headless`（`nsh-testing = "0.11"`） | 三身份映射与 `Reply::Turn` 合并、15s watchdog 原键重试与 `Receipt` 结算、禁止 `Views` 猜测不变量、`PHONE_REMOTE_METHODS` 闭集与 `phone_sanitize` 脱敏、`PhoneCommitCoordinator` 撤销线性化、`UpdateInstaller` 三态故障注入、无障碍名称/角色与键盘聚焦逻辑、主题对比度（WCAG `>=4.5:1` / `>=3:1`）数值断言 | 不验证真实 GPU 合成、150% DPI 字体光栅化、中文豆腐块、真实触摸物理惯性或原生 `Sheet`/`NavStack` 系统转场 |
| **Track B：目标平台视觉与追踪测试** | `*.test.tsx` + `nsh test --target <macos\|windows\|linux\|ios\|android>`（产出截图与 `--trace`） | Windows/macOS/Linux CJK 字体渲染与 DPI 布局对齐、浅/深双色外观视觉核对、移动端 `44pt`/`48dp` 触控区与安全区避让、弹层进入/退出与柯基 4 态动效在 `--trace` 中的帧推进与 `reduceMotion()` 回退、真机/模拟器生命周期切前后台对账 | 不替代 Track A 对状态机转移表的穷举验证 |

**刷新率无关硬性规则**：
- **禁止在 SDK 接口、测试断言或 Boki 设计契约中硬编码 `120Hz`（或 `8.33ms` 帧预算）**。不同设备涵盖 60Hz、90Hz、120Hz、可变刷新率与无头测试时钟。
- UI 动效一律基于语义时长 token（`100–500 ms`）与单调时钟；Boki 柯基资产动画一律严格遵循素材本身 `20 fps`（`50 ms` / 帧）与 `floor(elapsed_ms / 50)` 跳帧算法。
- `--trace` 检查断言状态转移顺序、定时器启停（切页释放、Reduced Motion 不起定时器）与终态停帧，不断言固定硬件刷新率。

---

## 3. 后果与验证

- **收益**：并发发消息与弱网重试在数学上具备「至多执行一次」保证；消息合并不会破坏 UI 列表 key 或回应绑定；逻辑测试保持毫秒级确定性，平台渲染回归由截图与 `--trace` 兜底。
- **验收**：
  - Track A 必须覆盖：多消息合并返回同一 `TurnId` 时保留各自 `MessageKey`；模拟回执丢失触发 15s watchdog 原键重试并得到同一 `Reply::Turn`；模拟 `Views` 未出现新行时严禁换键重发；`RequestKey` 复用不同 `digest` 暴露 `RequestReused`。
  - Track B 必须留存桌面端 light/dark 与移动端 `Asks`/`Bots`/`Host` 截图及柯基动效 `--trace` 证据（未在真实目标机跑过的项目在报告中显式注明“视觉验证未覆盖”）。
