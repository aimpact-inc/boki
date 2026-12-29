# Boki Code 实现调研

[产品与架构](../boki-code.md) · [分阶段计划](../boki-code-plan.md)

**最重要的结论**是把「能看到」「能执行」「能交付」拆开验证。Alma 擅长让人看见正在发生的事，RH 把自动推进建立在可核对的身份和证据上。Boki 已有执行与协作底座，缺的是从用户意图到一次具体代码变更的可靠关联。

## 范围和证据

静态阅读本机干净源码、已有测试和复盘。下文的执行链是按源码追踪的例子。本次没有启动真实 Agent、执行付费请求、操作项目或验证已安装二进制。链接都固定到读取时的版本。Boki 之后合入的 [#76](https://github.com/aimpact-inc/boki/pull/76) 改了会话分组，不影响下面的结论。

| 样本 | 基线 | 选取依据 |
| --- | --- | --- |
| Boki | [a5d3ae2](https://github.com/aimpact-inc/boki/commit/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df) | main 已包含 #75，与 Code 分支 5377bcb 的文件树相同 |
| BYOK Rust | `037fa70d` | 依照 [Cargo.toml](../../Cargo.toml) 的锁定 revision，未用相邻仓库更新的 main 替代 |
| Alma | `e88830a4` | [打包默认值](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/desktop-native/cmd/almapack/gs1_goserver.go#L11)和 [Board 注册条件](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/server/g162_boardgo.go#L47)指向原生 UI 与 Go 服务。存在可切换的服务实现 |
| repo-harness | `6fbf4e841` | 分开检查 core 判定、effects 实际写入和重启测试。仓库人工流程不自动成为 Boki 的产品规则 |

## 1. Boki 已经有两条执行路径

### 用户打开一个正在等待的 Codex

1. [应用入口](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/lib.rs#L68)在 macOS 检查 socket 所在目录并提供 CodeStore。目录存在仅代表可以尝试连接。
2. [hc 客户端](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/code/hc.rs#L178)订阅快照和事件。[Session::of](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/code/mod.rs#L51)只纳入本机 live 且带 app 上报的终端。前台 cwd 优先，未知状态和无状态程序的处理不同。
3. [事件应用](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/code/mod.rs#L202)按地址更新，无法解释的变化重新订阅。断线时列表清空。因此掉线要显示观测中断，不能宣布任务全部完成。
4. [桌面页](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/desktop/code.rs#L117)等用户选中才 attach，终端尺寸会影响其他查看者。[CodeStore::status](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/code/mod.rs#L329)把看过的 done 显示为空闲，仍为 blocked 的会话不会因看过而解除。
5. [回归测试](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/tests/code_mode.rs#L240)覆盖本机过滤、事件计数、重连、协议不符、终端输入和模式切换。[既有验收记录](../code-mode.md#阶段一的检查结果)区分 gallery 和安装包。中文输入法已由用户验证，真实 Codex、系统剪贴板、真实多查看者和完整动效检查仍需补证据。

**取舍**。先用同一内存快照计算收件箱和计数。当前 [Terminal](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/code/hc.rs#L50) 没有任务、角色或可靠的问题选项。即使启动接口支持 parent 和 label，父进程关系也不能证明项目所有权。外部会话不批量落库，不读取屏幕推断权限。

### 用户在 Boki 里回答一个问题，或者请 Chief 派工

- [Home](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/desktop/home.rs#L49)已经区分 Question、Card、ToolApproval、Failed、Blocked、Review 等。[BoardAction](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/board/coordination.rs#L480)把 Answer、Decide、Acknowledge 分开处理。已读不会替代授权。
- [Desktop runtime](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/desktop_runtime.rs#L580)用 FIFO 发送命令，[PersonalHostBridge](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/bridge.rs#L5217)执行产品动作。[Host 主循环](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/bridge.rs#L3663)推进定时工作、协作、动作恢复和 Turns。长时间等待 Git、CI 或终端输出会妨碍普通对话，必须移出主循环的同步等待段。
- [Coordinator::advance](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/board/coordination.rs#L809)按顺序读取待办工作，同一主题限制并进，通过 root 和 turn end 查找结果。[ChannelsStore](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/board/storage.rs#L384)和 [Chief 游标](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/board/storage.rs#L650)提供版本化写入和增量阅读的先例。
- [Board 快照](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/board/coordination.rs#L1241)组装频道、话题和 Outbox，当前只请求 50 条打开的收件项。[系统通知](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/desktop/notices.rs#L35)按会话定位。若直接拿这一页做全局计数，或按线程合并多个任务，会遗漏事项。
- [BBS 指引](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/board/mod.rs#L20)明确把帖子当资料。[协作使用方式](bot-collaboration.md)允许关闭 Chief。Code 不能要求先建频道、指派 Chief 或把审批变成一条帖子。

**取舍**。保留普通 Bot 执行生命周期。需要跨轮跟踪的目标才有产品 Task，引用已有 root、thread、subject。任务看板从 Task 查询，协作 BBS 继续负责消息。一个操作只交给原来的处理者执行一次。

### 为什么今天不能直接让 Worker 在任意仓库写代码

| 位置 | 实际约束 | 对设计的影响 |
| --- | --- | --- |
| [BokiSeat](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/bridge.rs#L1297) 和 [Turns](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-bot-collaboration/src/turns.rs#L137) | 选择已授权执行器、账号和工具。TurnPlace 不含任意 cwd。Boki 当前传入 DeviceLimit 2，[调度](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-bot-collaboration/src/turns.rs#L865)保留主线程容量 | 看板的并发数字不能直接等于实际 Worker 数 |
| [Device 组装](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/bridge.rs#L3611) 和 [Worker 入口](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/crates/boki-worker/src/main.rs#L5) | Boki 组装 TaskAdmission、AgentWorkspaces、journal、Executions。Worker 入口很薄 | 在可信执行准入点绑定任务和目录，不在界面另起一条 shell 派发路径 |
| [Workspaces](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-device/src/workspaces.rs#L23) 和 [Admission](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-device/src/admission.rs#L387) | Place 默认用 home 作 cwd。HomeUse.project 用于项目记忆。工具根、文件范围与 home 有关联 | 仅修改提示词或 cwd 会让 Agent、文件工具和恢复位置分叉。目录一致性已由[后续实验](managed-checkout.md)验证，Boki 自己包一层准入即可 |
| [CLI 能力](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-worker/src/cli.rs#L476) 和 [运行时准入](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/agents.rs#L346) | 各 CLI 的文件范围和审批支持不同。订阅需要启动时再核验 | Worktree 提供变更隔离，不能宣称具备文件系统沙箱。无法落实要求时拒绝自动执行 |
| [Run 写入](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-store/src/runs.rs#L536) | 支持带版本检查的扩展行和 Run 共同提交，重复请求要校验内容 | 外部 Git 操作没有共同事务。先存意图，后查实际结果 |

### 额度为什么要先改读取路径

[当前 probe](https://github.com/aimpact-inc/boki/blob/a5d3ae222ba7cea3bd59a9eb01b7d74b382837df/src/bridge.rs#L4439)查询账号状态和用量后只缓存展示摘要，默认账号还会调用 `retry_blocked()`。将它直接接到底栏定时器可能引发重试。[AccountUsageWindow](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-runtime/src/lib.rs#L185)已经提供比例、范围、重置点和可选时长。[PaceRouter](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-device/src/pace.rs#L1238)与[费用限制](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-device/src/pace.rs#L1455)值得复用。先分离只读观察和显式重试，保留结构化数据。接入前逐个验证 provider 的能力和费用保证。

## 2. Alma 如何让几十个会话可读

| 真实路径 | 可借鉴的行为 | Boki 的限制 |
| --- | --- | --- |
| [注意力分组](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/desktop-native/internal/app/hds_attention.go#L96) · [项目折叠](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/desktop-native/internal/app/hds_sidebar.go#L1423) · [视觉降权](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/desktop-native/internal/app/hds_sidebar.go#L1984) | 子会话阻塞会提升整个组，打开的行保持位置，折叠项目仍有提示。工作行普通态透明度为 0.55，悬停恢复 | 保留稳定排列和可发现性。复用 Boki 的文字、图标和颜色，避免整行低对比度 |
| [导入会话](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/board/gather.go#L64) · [归档](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/board/service.go#L1015) | 跨看板按 pane 去重，先落 tracked 卡，再让助手补标题。外部会话不会被随卡归档 | 导入遍历本机 Agent，不能由此证明仓库归属。Boki 默认即见，显式选择后才建立持久任务 |
| [看板默认值](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/board/board.go#L36) · [启动和推进](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/board/service.go#L1319) · [停顿](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/board/service.go#L1403) | 每板默认并行 5，计入 starting。工作停止约 4 秒或多次观察不到 pane 可进 Review 并补位 | 26 张活跃板若各自有足量待办，仅此规则允许 130 个占位。Boki 需要全局限额。停顿只能提示有结果可看 |
| [Legion 项目识别](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/legion/place.go#L16) · [派发](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/legion/ops.go#L1186) · [回报](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/lead/watch.go#L602) | 解析实际目录和关联 checkout，执行前检查暂停与计划，合并子报告，过滤过期回报 | 每次派工记录明确引用，不采用[按标题找成员](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/legion/ops.go#L637)的做法 |
| [问题提交](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/lead/ask.go#L307) · [成员答复](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/legion/ops.go#L1850) | 重读当前问题、验证选项，过期时拒绝，发送失败保留待办 | 只有权威结构化问题才画选项。终端仍由本人输入 |
| [Swarm 消息](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/swarm/core.go#L196) · [启动](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/swarm/actions.go#L183) · [唤醒](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/server-go/internal/swarm/service.go#L507) | 提及、未读、开进程和工作副本是分开的动作 | 提及不等于免费并发。BBS 留言不能自动开进程 |
| [分支提示](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/desktop-native/internal/app/hds_landed.go#L3) · [用量](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/desktop-native/internal/app/quota_glance.go#L176) | dirty、ahead、landed 是 Git 快照。额度在组内取最紧窗口再选剩余最多的组 | 分支图标不能证明 PR 已合入。底栏数字不能统一解释成周余额 |

**反例**。同名项目误派见 [531](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/postmortem/531-legion-took-the-only-squad-there-was.md#L7)，计划修订和问题丢失见 [618](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/postmortem/618-legion-flow-and-question-fixes.md#L15)，输入被解释为命令见 [638](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/postmortem/638-herdr-agent-message-routing.md#L15)，陈旧额度见 [591](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/postmortem/591-codex-quota-after-an-early-reset.md#L7)。这些场景进入实施计划的验收集。

## 3. RH 如何让自动推进可以停下和恢复

按一张卡从认领到合并的顺序检查。下表的链接指向可执行代码，角色任命、联署和人工授权仍属于工作流程。

| 步骤 | 实现依据 | Boki 采用的最小规则 |
| --- | --- | --- |
| 选择工作 | [计划判定](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/core/board/seats-dispatch/dispatch.ts#L307) · [执行](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/effects/board/seats-dispatch/dispatch.ts#L269) | 先查依赖、暂停和占用。先记本次认领和可恢复身份，再启动。明确未发出才可以释放 |
| 隔离与收尾 | [目录身份](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/scripts/contract-worktree-runtime.ts#L74) · [清理条件](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/effects/terminal/runtime-closeout.ts#L495) | 目录身份无法证明、进程未停或内容未保全时保留现场。交付与清理分开 |
| 换会话 | [交接](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/effects/board/seats-dispatch/seat-reset.ts#L144) · [重查](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/effects/board/seats-dispatch/seat-reset.ts#L486) | 保存目标、已完成步骤、证据和下一动作。确认新执行身份后才继续 |
| 注意力 | [负责人收件箱](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/core/board/attention-inbox/owner-inbox.ts#L64) · [通知](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/core/board/attention-inbox/owner-inbox.ts#L1084) | 项目、问题、影响、建议和来源同屏。进入收件箱和发送系统通知分开 |
| 修复 | [选择接收者](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/core/board/attention-inbox/attention-engine.ts#L78) · [发送去重](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/effects/board/attention-inbox/attention-engine.ts#L309) | 仅关联到同一变更且空闲的执行者才能接手。对同一证据只派一次。传输成功不证明修复完成 |
| 调度 | [配速与占用](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/core/board/seats-dispatch/seat-routing.ts#L283) | 先排除不合格候选，再比较周配速、短期限流、预留和空闲容量 |
| 复核 | [验收](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/core/board/acceptance-gate/review-rules.ts#L551) · [身份条件](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/core/board/acceptance-gate/review-acceptance-predicates.ts#L29) | 审核绑定版本、覆盖范围、执行身份及模型关系。按项目要求选择独立或跨模型审核。RH 有条件第三轮，当前工作流上限两轮 |
| 交付 | [条件](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/core/board/acceptance-gate/merge.ts#L74) · [写前重查](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/effects/publication/merge-executor.ts#L559) · [操作记录](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/src/effects/board/attention-inbox/attention-engine.ts#L357) · [重启测试](https://github.com/aimpact-inc/repo-harness/blob/6fbf4e84126adfccc84415d4120bb72b5f00320b/tests/effects/attention-engine-state.test.ts#L115) | 写前重新核对目标、版本、权限和检查。写入结果未知只查不重发。合并回执与待收尾一起保存 |

## 4. 集成结论

Boki 需要实现的新增部分集中在任务与执行的关联、收件箱投影、项目执行准入、交付判定和故障恢复。普通 Bot 的权限、用量能力、Run journal、终端协议、Git 引用和托管平台的 PR 状态各由原系统维护。无需安装 RH 或 Alma，无需复制它们的服务、指令模板、仓库目录或专有事件格式。

依照 [ADR-0007](../adr/0007-code-dependencies.md)，独立性验证只排除 RH 与 Alma。在 hc 正常、GitHub 已授权且目标仓库可读的环境里完成任务、查看变更并验证恢复。分别移除任一依赖，验证不会切到本地独立执行。
