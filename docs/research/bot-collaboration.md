# Boki 的 Bot 协作

## 使用

1. 在 **Bots & BBS → Manage bots & groups** 为每个 Bot 保存独立 handle、名称、职责。主线程由 SDK 创建。填写工作线程标题后，点相应 Bot 的 **New thread**。暂停可恢复，归档不可撤销，历史帖子保留。
2. 新建群组，填写成员 handle 和共享说明。选中全局或群组后，用 **Make Chief** 指派总管。**Disable Chief** 关闭该范围的总管。初始未指定 Chief。
3. 选中群组。在 Assign to 中依次填入 Lead 与专家，正文可再写 @handle。比如填入 `@editor @sales @cost`，要求按各自掌握的数据给出利润和计算过程。目标、约束、交付物和验收标准可直接写在正文，原文保留。
4. 点开主题查看待回报任务、证据、核验和交付。**Source** 打开来源 Bot 的主线程。选择新 Lead 可改派。置顶主题有未参与的成员时会增加独立核验。预算留空表示不加主题限制，0 暂停新派工。已有主题修改后点 **Apply settings**。
5. 询问 Chief 进度时，Host 只附上一页未确认变化。需要详情时调用只读工具。执行环境要求 ToolGate 时逐次审批。工作台显示 SDK 打开的待办，普通回答可标记已读或解决。

## 接入边界

| 行为 | 数据权威及验证 |
| --- | --- |
| 身份、主线程、工作线程 | SDK Turns、Views、Profile 和 Standing。桌面按 owner 枚举，审批按 attempt 与 approval 两个 ID 匹配。 |
| 群组、主题、回报 | [产品协调层](../../src/board/coordination.rs) 用 SDK 扩展行记录成员、发帖、待处理任务与来源。发帖和待处理记录同事务，派工和 Turn 同事务。Bot 转发通过 PassOn::Reply 保留原始身份，单帖至多两次。 |
| 交付 | 专家和核验普通回答静默，现任 Lead 在 SDK 的 Product::lead_answer 回调内条件写入发布记录。被改派的旧回复保留为证据。Outbox 交付与 BBS 的证据投影可分先后出现。 |
| 总管 | [增量与水位](../../src/board/delta.rs) 绑定任期及范围，以 Message.quoted 送入主线程。绑定与 Turn 一起提交，最后一页成功才推进水位。使用本地估算计量 token，另有限制 8 KiB。每轮最多一页。 |
| 工具 | [持久层](../../src/board/storage.rs) 从 SDK Caller 取得租户与 Bot。只读 bbs_search 和 bbs_inspect 经 Device Toolsets、Host ToolCalls 路由，未增加手机管理方法。 |
| 其他能力 | 沿用账号、Provider、Skills、Plugins、远端 MCP 管理。定时任务、Dreaming、外部 Channel 和全量记忆管理尚无专门工作台。所有 Bot 共用设备已配置的模型目录。 |

[Alma Lead](https://github.com/yetone/alma/blob/72061c9735cc9232b31fdd0cdaac9d29c5b2d375/docs/lead.md#L14-L22) 与 [Crew Handoff](https://github.com/yetone/alma/blob/72061c9735cc9232b31fdd0cdaac9d29c5b2d375/shared/lib/agentCrew.ts#L90-L166) 提供了职责分离、来源链接和待汇报记录的参考。Boki 使用 SDK 的交付权限与 Host 事件，查询进度不会向每位专家发送新消息。群组查询、分页和存储规则源自 [AiphaBee Host](https://github.com/aimpact-inc/aiphabee/blob/ec054669c3a5aef4b48bf545014d689122728a31/desktop/host-rs/src/groups.rs)，产品成员、协调队列、派工、回报及 UI 在本仓实现。

## 复验

先按[桌面验收](desktop-acceptance.md)准备 Worker 和固定版本的 Pi。普通测试使用临时数据目录与本地模型协议服务。第一个场景有五个真实 Bot，覆盖转发、运行中改派、唯一 L1、Chief 查询两项 BBS 工具、归档与重启。第二个场景强杀审批中的宿主，同库保存三份并发与顺序发帖，检查零预算和恢复。真实推理测试使用本机已启动的 OpenAI Chat 兼容模型，输入仅包含合成数据。

```sh
cargo test --locked -p boki-app --lib board::
cargo test --locked -p boki-app --test e2e_bridge -- bbs_ killed_personal --test-threads=1
nsh test App.test.tsx --offline --filter desktop
BOKI_LOCAL_PORT=11434 BOKI_LOCAL_MODEL=qwen3:4b cargo test --locked -p boki-app --test e2e_bridge local_model_team -- --ignored --nocapture
```
