# Boki 公版客户端与远程连接方案

Boki 让用户在自己的电脑上运行 Agent，离开电脑后，仍能用手机查看进度、答复提问和决定单次工具调用。没有手机、没有公网或关闭远程时，本机仍能工作。调用在线模型取决于用户配置的模型服务。

**官方 Relay 和自托管 Relay 都是交付目标。** 远程功能默认关闭。用户可以选择官方服务、自己的 Relay 或已有 HTTPS 隧道。自托管不需要官方账号、官方推送密钥或官方服务在线。产品范围的批准不包含生产部署、签名或发布授权。

本文规定交付顺序与验收条件。实现边界由 [ADR](adr/) 决定，行为对照见 [P0 能力矩阵](research/p0-capability-baseline.md)。进度、提交和测试结果记在 [验收跟踪 issue](https://github.com/aimpact-inc/boki/issues/15)。P0–P5 指本产品的阶段，不改变 SDK 的 M4、M5 顺序或缺陷优先级。

## 组件和数据流

| 组件 | 负责 | 不持有的权限或数据 |
| --- | --- | --- |
| Desktop | Pure Rust NSH、nsh-design、托盘、配置、设备授权、本地 SQLite 和 Personal Host | 不把设备控制接口开放给浏览器或手机 |
| Mobile | 同一工程内的 iOS / Android 布局、配对、远程操作、前台同步 | 不运行 Agent，不持有模型凭据，不改长期权限 |
| boki-worker | 独立进程运行 CLI 或固定版本的 Pi，使用 SDK 的进程树与管道 | 不决定 Run 状态 |
| boki-remote | 13 个手机方法、响应字段过滤。配对、监听、撤销与写入顺序、直连和中继连接由 SDK 的 `byok-remote` 负责 | 不提供通用 Host HTTP 代理 |
| boki-relay | 官方 Cloudflare Workers + Durable Objects 与自托管 Rust 服务共用 Relay Contract v1，Rust 侧的权威是 SDK 的 `byok-relay-wire` | 不持有会话解密密钥，不执行工具，不保存对话正文 |

桌面和移动按编译目标隔离依赖。许可、配对、会话记录和工具裁决以桌面 Host 的持久状态为准。行业数据、专有报表和连接器留给插件或下游产品。直接连接 SaaS Host 需要产品自己的登录和授权契约，当前手机验收只覆盖 Personal Host。

```mermaid
flowchart LR
  UI[Desktop] --> Bridge[PersonalHostBridge]
  Phone[Mobile] -->|用户隧道或可选直连| Remote[byok-remote + boki-remote]
  Phone -->|选择一条路径| Relay[官方或自托管 Relay]
  Remote -->|桌面主动建立 WSS| Relay
  Remote -->|手机方法子集| Bridge
  Bridge --> Host[App / Turns / Runs]
  Host --> SQL[(SQLite)]
  Device[Device] -->|进程内 HTTP| Host
  Bridge --> Device
  Device -->|私有管道| Worker[boki-worker]
  Worker --> Agent[用户的 Agent]
```

Host 与 Device 使用 wire v10，Worker 使用 Brain 握手。手机与 Host 用 direct-channel v1 建立加密会话，业务请求受手机 RPC 合约约束。Relay 只处理路由、连接与转发。分片、心跳、直连地址的选择和连接中继由 SDK 的 `byok-remote` 负责，不改 wire major。用哪个中继、怎样部署由应用决定。

## 六阶段验收

### P0　锁定行为和产品边界

以 TS Desktop 和 Mobile Remote 为行为参考，对照 Cargo.lock 的 SDK 提交及其 api.tsv。每项能力在矩阵里归到继承、简化淘汰或新增，标出验证入口、未验证情形和责任仓。升级 SDK 时重新核对公开面及受影响的验收。Rust 与 TS 的共用规则遵循 [SDK ADR-0007](https://github.com/aimpact-inc/byok-rust/blob/main/docs/adr/0007-carry-results-back.md)。

保留原有用户隧道、手机方法边界和单机吊销。Boki 依据 [ADR-0004](adr/0004-p5-encrypted-relay-and-lan-direct.md) 增加可选的官方及自托管路径。该决定只扩展 Boki 的部署选择，不替 TS 示例切换服务。

**通过条件**　13 个方法与源表逐项一致，工具审批与持久授权分开，所有 SDK 调用均能在固定版本的公开接口中定位。SDK 主线证据与产品实际依赖分别记录。

### P1　同进程 Personal Host

[PersonalHostBridge](../src/bridge.rs) 独占 DeviceRoot，在进程内把 Client 接到 App::handle。配对、续期、Blob、信箱和任务都走相同的授权和协议处理。进程内来源固定为 `https://byok.internal`，默认拒绝外部 Blob 地址。桌面不常驻 Host HTTP 端口。显式开启的手机监听、任务网关和登录回调有单独的生命周期。

同一目录已由服务或其他实例占用时报告占用，不抢锁。正常退出停止接单并关闭执行循环。强杀后先恢复进程树和账本，再恢复投递。等待审批时被中断的 Attempt 应留下 Interrupted，不能自动再次执行，也不能保留可操作的旧审批。

**通过条件**　SDK 证明限流、超时、丢弃请求、续期、Blob、取消、无监听及强杀恢复。产品另用真实 Worker 和 Pi、临时 SQLite 与本地模拟模型服务，验证正常重开和执行中强杀两条路径。分别检查同一个 Attempt 的结局、审批、重试次数和模型请求。Unix 使用 SIGKILL，Windows 使用 TerminateProcess。两者均须通过操作系统观察 TCP 监听。测试宿主和实际安装包分别验收，见[三端复验步骤](research/desktop-acceptance.md)。

### P2　桌面工作台

共用 [UI 与进程边界](adr/0001-pure-rust-nsh-and-shell.md)。先完成选择账号与模型、发起对话、查看流式结果、取消、重开历史，再验收多账号、Skills、Plugins 和 MCP 管理。关窗驻留与完全退出分开。缺少 Worker、运行时不支持某能力或凭据不可用时，显示可处理的原因。

**通过条件**　macOS、Windows 和 Linux 分别用打包产物从空目录走通上述路径。包含后台驻留、重复启动、凭据隔离和升级失败回滚。使用虚拟列表与稳定消息身份。Headless 验证状态更新范围，真机另测长会话的帧耗时和内存。120 Hz 是支持该刷新率设备上的测量目标。

**多 Bot 协作单独验收。** 按[能力基线](research/p0-capability-baseline.md)和 [#21](https://github.com/aimpact-inc/boki/issues/21) 验证多 Bot 切换、频道 BBS、Topic Lead 改派、专家回报、可选 Chief 的态势差量与只读查询。单 Bot 的 Main 和工作线程通过后，这项仍须单列。手机远程权限维持 [ADR-0003](adr/0003-mobile-remote-security-boundary.md) 的边界。

### P3　恢复进展、发送回执与审批

- 进展按租户、Run 和当前 Attempt 隔离。缓存上限为每次尝试 16 条、64 KiB，进程默认 16 MiB。仅明文允许提取 Todo，密文保持不透明。先读 Run，再处理缺口和增量。丢失缓存、切换实例或重启后，显示持久状态，不拼造丢失的输出。
- 一次发送保存独立 RequestKey 和 MessageKey。多个消息可以归入同一 TurnId。只用权威回执确认，超时后复用原键和摘要。失效回执提示重新核对，禁止自动换键重发。详见 [ADR-0002](adr/0002-client-identities-and-testing.md)。
- Bot 卡片、Runtime ToolGate 和设备 MCP 名单分开。仅在 Descriptor 声明支持时发起 Runtime 审批。Host 只裁决队首，后续请求留在设备队列。决定与投递原子提交，取消和终态关闭待批项。手机无权改长期权限。

**通过条件**　覆盖先发后订阅、重试换 Attempt、重复回执、断线时提交成功但响应丢失、桌面与手机并发裁决、撤销与取消。每个外部动作最多执行一次。重开后以持久审批为准，进度缓存不参与授权。

### P4　手机通过用户隧道连接

桌面明确开启远程后才启用独立入口。通过用户配置的 HTTPS 隧道一次扫码配对，每台手机持有独立身份。断线后重新握手并刷新权威状态。撤销与写入在提交处排序，先撤销则拒绝未提交写入，已提交的工作按 Host 记录继续。过滤回复和事件中的凭据、登录挑战和本机路径。详见 [ADR-0003](adr/0003-mobile-remote-security-boundary.md)。

**通过条件**　iOS 和 Android 真机分别在外部隧道完成配对、发消息、取消、审批和重连。两台手机同时在线，撤销其中一台后验证其在途写入及重连均符合上述规则，另一台仍可工作。记录目标设备和真实隧道请求，未配置而提前返回的测试不计入验收。

### P5　官方 Relay 与自托管

| 选择 | 入口与持久化 | 独立验收 |
| --- | --- | --- |
| [官方 Relay](../workers/boki-relay/README.md) | Workers + SQLite Durable Objects。按房间路由，连接信息可随 WebSocket attachment 恢复，可选唤醒目标写入 SQLite | 休眠后恢复、替换连接、费用与容量、关闭和删除唤醒目标、合规日志及故障回滚 |
| [自托管 Relay](../crates/boki-relay/) | Rust 二进制或容器，公网用可信 TLS 反代。允许不配置推送 | 屏蔽官方服务后独立启动、配对、收发、重启重连与吊销 |
| LAN / Tailnet Direct | 默认关闭，用户开启后才探测和监听 | 只在空闲窗口切换，重建加密会话后再发业务请求。失败仅回用户选定的路径 |

**产品入口**　[桌面设置](../src/desktop/phones.rs) 目前需要手填 Relay URL，[桌面运行时](../src/desktop_runtime.rs) 拒绝空地址。官方上线时提供显式的「官方」和「自托管」选项，前者使用已发布的官方端点，后者由用户指定 HTTPS 地址。不能把空地址解释成同意连接官方服务。切换服务前显示目的地，关闭旧连接，按新地址重新校验配对，禁止把唤醒目标静默转移给另一服务。

两种 Relay 运行同一组黑盒场景。桌面主动出站，手机加入相同房间。测试离线、配对超限、慢消费者、替换旧连接、断线重连，以及单机撤销。选择自托管或自有隧道后，不得因连接失败把流量转给官方服务。全部远程路径不可用时保留本机运行能力。

**隐私和运维**　运营方能看到房间标识、IP、时序及帧大小。唤醒目标属于路由元数据，登记须可撤销。上线前验证清理期限、日志字段、连接和流量上限，按活跃房间、请求量、时长、存储和流量分别估算成本。APNs/FCM 目前为占位适配器，单独验收真实投递。核心操作必须能靠主动重连完成。通知只提示刷新，客户端从 Host 重新获取内容。

**弱网验收**　复用 [SDK 的调度器](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/crates/byok-remote/src/scheduler.rs) 的 8 KiB 分片与控制消息优先级，会话一次只发一帧。在 32 KiB/s 下，一个满分片仅传输就要 250 ms，两个分片需要 500 ms，尚未计入 RTT 与协议开销。并发传输大消息和审批时记录排队字节、RTT、控制请求 p50/p95、心跳误断与峰值内存。测量后再定窗口。大于单条重组上限的负载用连续合法消息模拟，不假设手机已有文件下载权限。

**上线和回退**　官方部署须单独获得生产授权。先在获准的测试环境与自托管实例上跑相同用例，分别留存版本、配置和回退记录。故障时可关闭对应入口，保留设备本地数据、配对和撤销账本。禁用 Relay 不改变用户已选的信任边界，不回退到明文。

## 最小复验

在 SDK 仓使用待验收提交，在产品仓按 Cargo.lock 构建。两边各自记录提交、平台、被过滤的用例和退出码。

```bash
# byok-rust
cargo test -p byok-host --locked --test in_process
cargo test -p byok-remote -p byok-relay-wire --locked

# boki，先按 scripts/pi-runtime-manifest.json 准备对应平台的 Pi
cargo build --locked -p boki-worker
cargo test --locked -p boki-app --test e2e_bridge -- --test-threads=1 \
  real_boki_worker_pi_provider_live_toolgate_and_sqlite_restart_persistence \
  killed_personal_host_recovers_the_interrupted_attempt_without_reexecution \
  bridge_cancel_turn_stops_held_gated_runtime_and_returns_idle
cargo test --locked -p boki-remote -p boki-relay
```

这些命令没有覆盖外部隧道、真机、签名包、Cloudflare 部署和推送投递。官方实现的本地检查命令见 [Workers README](../workers/boki-relay/README.md)。
