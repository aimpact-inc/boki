# Boki 的 Bot 协作

## 使用

1. 点左侧 Boki 旁的 **+**，输入 Bot 名称、职责并保存。名字用于 @ 提及，内部 ID 由程序生成。点头像切换 Bot。会话顶栏可新建工作线程，也可编辑、暂停或归档 Bot。工作线程在右侧面板打开，有自己的输入框，改名和归档在面板的 ⋯ 菜单里。归档不可撤销，已有证据保留。
2. 点 **Channels** 旁的 **+**，填写名称和可选公告。频道没有固定成员。通过 **All bots** 指派全局 Chief，或在频道标题处指派该频道的 Chief。初始均关闭。
3. 在频道输入框点 **@** 选 Bot，也可直接输入显示名。新主题首位被点名的 Bot 为 Lead，其余是专家。没有点名时新主题使用 Boki，追帖保留参与者。比如请 Editor 核对 Sales 和 Cost 各自掌握的数字，要求标注单位、来源和结论。
4. 点开主题，点击回复来源箭头在右侧查看原会话。点 **Lead** 选择新负责人。置顶主题有未参与的 Bot 时会请求独立核验。点用量修改预算，留空表示不加主题限制，0 暂停新派工。
5. 直接询问 Chief 时，Host 只附加一页未确认变化。需要详情时可使用只读工具。执行环境要求 ToolGate 时逐次审批。**All bots** 显示打开的待办，普通回答可标记已读或解决。

## NSH 组件与原版入口

AiphaBee 的 [UPSTREAM.json](https://github.com/aimpact-inc/aiphabee/blob/ec054669c3a5aef4b48bf545014d689122728a31/desktop/UPSTREAM.json) 指向 [BYOK 桌面示例](https://github.com/aimpact-inc/byok-sdk/tree/470817addccba720e01249dfdffb978f559defe1/examples/desktop-bot-app/nsh-app)。保留 Boki 的品牌、进程内 Host 与移动端权限边界。参考示例交互，用同一套 NSH 组件的 Rust 接口组合。

| 示例 | Rust 入口 | 复用控件 |
| --- | --- | --- |
| ShellSidebar、ColumnHeader、paneWidths | [mod.rs](../../src/desktop/mod.rs) | ResizablePanelGroup、ResizablePanel、Avatar、原生 List 和 Item 样式、IconButton、Dialog、DropdownMenu |
| GroupList、GroupDialog、GroupScreen、TopicBudget | [channels.rs](../../src/desktop/channels.rs) 和 [bots.rs](../../src/desktop/bots.rs) | ScrollArea、InputGroup、InputGroupTextarea、InputGroupAddon、DropdownMenuItem、Field |
| ConversationScreen、Composer、Transcript | [chat.rs](../../src/desktop/chat.rs) | 虚拟列表、头像、输入组合和原有审批组件 |

侧栏初始 240 pt，右侧检查器 360 pt。保留示例的设置导航和主体切换，尚未覆盖所有 TSX 入口、文案语言及窗口样式。

## 接入边界

| 行为 | 数据权威及验证 |
| --- | --- |
| 身份、主线程、工作线程 | SDK Turns、Views、Profile 和 Standing。桌面按 owner 枚举，审批按 attempt 与 approval 两个 ID 匹配。 |
| 频道、主题、回报 | [产品协调层](../../src/board/coordination.rs) 用 SDK 扩展行记录参与者、发帖、待处理任务与来源。发帖和待处理记录同事务，派工和 Turn 同事务。Bot 转发通过 PassOn::Reply 保留原始身份，单帖至多两次。 |
| 交付 | 专家和核验普通回答静默，现任 Lead 在 SDK 的 Product::lead_answer 回调内条件写入发布记录。被改派的旧回复保留为证据。授权回调将 Lead 的原始答复摘要、交付标记和 Outbox 在同一事务写入。证据帖可随后出现。长文本保留首尾，并明确标出省略部分。 |
| 总管 | [增量与水位](../../src/board/delta.rs) 绑定任期及范围，以 Message.quoted 送入主线程。绑定与 Turn 一起提交，最后一页成功才推进水位。使用本地估算计量 token，另有限制 8 KiB。每轮最多一页。 |
| 工具 | [持久层](../../src/board/storage.rs) 从 SDK Caller 取得租户与 Bot。只读 bbs_search 和 bbs_inspect 经 Device Toolsets、Host ToolCalls 路由，未增加手机管理方法。 |
| 其他能力 | 沿用账号、Provider、Skills、Plugins、远端 MCP 管理。Bot 可选独立的默认模型，可以读取自己的驻留记忆并检索笔记。Settings → Routines 管理日程和 Dreaming，Device 可撤销既有规则。外部消息平台和完整记忆编辑没有公版界面。 |

[Alma Lead](https://github.com/yetone/alma/blob/72061c9735cc9232b31fdd0cdaac9d29c5b2d375/docs/lead.md#L14-L22) 与 [Crew Handoff](https://github.com/yetone/alma/blob/72061c9735cc9232b31fdd0cdaac9d29c5b2d375/shared/lib/agentCrew.ts#L90-L166) 提供了职责分离、来源链接和待汇报记录的参考。Boki 使用 SDK 的交付权限与 Host 事件，查询进度不会向每位专家发送新消息。群组查询、分页和存储规则源自 [AiphaBee Host](https://github.com/aimpact-inc/aiphabee/blob/ec054669c3a5aef4b48bf545014d689122728a31/desktop/host-rs/src/groups.rs)，协调队列、派工、回报及 UI 在本仓实现。

## 复验

先按[桌面验收](desktop-acceptance.md)准备 Worker 和固定版本的 Pi。普通测试使用临时数据目录与本地模型协议服务。第一个场景有五个真实 Bot，覆盖转发、运行中改派、唯一 L1、Chief 查询两项 BBS 工具、归档与重启。第二个场景强杀审批中的宿主，同库保存三份并发与顺序发帖，检查零预算和恢复。另在正数限额待写入时中断，复查先改派后执行和限额恢复。真实推理测试使用本机已启动的 OpenAI Chat 兼容模型，输入仅包含合成数据。

```sh
cargo test --locked -p boki-app --lib board::
cargo test --locked -p boki-app --test e2e_bridge -- bbs_ killed_personal --test-threads=1
nsh test App.test.tsx --offline --filter desktop
BOKI_LOCAL_PORT=11434 BOKI_LOCAL_MODEL=qwen3:4b cargo test --locked -p boki-app --test e2e_bridge local_model_team -- --ignored --nocapture
```
