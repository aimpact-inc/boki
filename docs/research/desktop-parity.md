# 桌面端与 BYOK 示例的对照

AiphaBee 的 [UPSTREAM.json](https://github.com/aimpact-inc/aiphabee/blob/ec054669c3a5aef4b48bf545014d689122728a31/desktop/UPSTREAM.json) 记录使用 [v0.57.1 的桌面示例](https://github.com/aimpact-inc/byok-sdk/tree/470817addccba720e01249dfdffb978f559defe1/examples/desktop-bot-app/nsh-app/src/features)。下表以该提交的 features 目录为起点。界面调用 NSH 0.11 与 nsh-design 的 Rust 控件。执行由 Personal Host 和 Cargo.lock 固定的 SDK 负责。手机远程方法仍为 13 项。

| TSX 页面 | Rust 入口 | 使用与边界 |
| --- | --- | --- |
| shell/HostStateScreen、onboarding/OnboardingScreen | [mod.rs](../../src/desktop/mod.rs)、[home.rs](../../src/desktop/home.rs) | 启动失败显示原因与恢复引导。未配置模型时提供本地端点和账号入口，可先建 Bot。尚无自动导入其它客户端配置的向导。 |
| shell/ShellSidebar、Inspector | [mod.rs](../../src/desktop/mod.rs) | 240 pt 侧栏、360 pt 右栏、可调列宽。隐藏检查器不挂载线程列表。中间只放 Bot 的主线程，工作线程在右栏打开并有自己的输入框。列表按 thread ID 虚拟化。全局搜索使用 NSH CommandDialog。 |
| threads/BoardScreen、Inbox | [home.rs](../../src/desktop/home.rs) | All bots 显示待处理、即将执行、最近交付和线程。SDK Outbox 提供已读及解决状态。 |
| conversation/Transcript、Composer、MessageMenu | [chat.rs](../../src/desktop/chat.rs) | 按消息 ID 保留顺序，只读取可视消息的正文。助手答复用 NSH TextView 渲染 Markdown，支持选中、复制。草稿按线程隔离。未覆盖语音、表情、浏览器和富媒体附件。 |
| conversation/BotSettingsPane、BotMemoryPanel | [chat.rs](../../src/desktop/chat.rs)、[bridge.rs](../../src/bridge.rs) | 自主或观察模式、Bot 默认 Provider、主线程清空上下文、工作线程的命名与开关、结果复核。已有工作线程优先沿用固定模型。读取和搜索只允许 owner 对应的 Bot 目录，不向手机投影记忆。 |
| groups/GroupList、GroupDialog、GroupScreen、TopicBudget | [channels.rs](../../src/desktop/channels.rs)、[协作说明](bot-collaboration.md) | 按显示名选择收件人、话题相似度、标签、改派、独立核验、来源跳转与预算。Lead 的最终摘要与发布标记同事务写入。 |
| threads/Routines、settings/DreamingForm | [controls.rs](../../src/board/controls.rs)、[automation.rs](../../src/desktop/automation.rs) | 使用 SDK Routines、Dreaming、Nightly 和 Host 调度。界面可创建每日任务，暂停、恢复、结束，按 Bot 启停夜间记忆整理。关闭后 SDK 仍可保留上次时间，开关读取 is_enabled。周/月表达式和单独的夜间模型未提供专页。 |
| settings/DevicePanel、StandingRules | [automation.rs](../../src/desktop/automation.rs) | 设备状态、已配置能力、撤销长期规则。Remote listeners 只统计远程接入的 loopback 与 LAN 监听，工具网关可能另外监听。 |
| settings/ProvidersSection、AccountSection、SkillsPanel、McpPanel | [settings.rs](../../src/desktop/settings.rs)、[tools.rs](../../src/desktop/tools.rs) | 沿用账号、模型、Skills 和 Plugins 管理。用户选择某 Bot 的 MCP 服务器后才能进入任务候选，继续受原有 URL 绑定和工具许可约束。已移除或改址的绑定需要显式断开。 |
| settings/MobileRemoteSection | [phones.rs](../../src/desktop/phones.rs) | 延续二维码配对、撤销、Relay 和直连控制。真机与外部隧道另验。 |
| settings/UpdateSettings、UpdateFailure | [updates.rs](../../src/updates.rs) | 无签名来源时关闭更新。已配置版本使用 SDK HTTP 客户端和 nsh-updater，人工触发、校验、暂存及重启。实际发行源、自动下载和生产签名不在本地验收中。 |

## 复验入口

见[桌面验收](desktop-acceptance.md)。要让 Chief 使用单独的本地模型，可以给 local_model_team 同时传入 BOKI_LOCAL_MODEL 和 BOKI_CHIEF_MODEL。测试通过产品的每 Bot 选模入口设置角色，不读取用户凭据。保留 210 秒整组限时。一个任意模型的正确率或延迟不能由同一道题的重复成功推断。
