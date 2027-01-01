# 桌面验收

分别记录 SDK、真实 Worker、桌面状态测试和安装包。验收记录必须给出 Boki 提交、Cargo.lock 中的 SDK 提交、平台、命令、退出码、过滤项与证据来源。没有部署和签名分发授权时，仅制作本地测试包。在隔离的用户目录执行，避免覆盖用户已配对设备的数据。

## P1　同进程执行和恢复

1. 本版本的 [SDK 集成提交](https://github.com/aimpact-inc/byok-rust/commit/037fa70dce9376a76038c27fda73fed848a5c6cb) 包含 Windows 监听断言、进度定时器修复和手机通道。在该提交运行 `cargo test --locked -p byok-host --test in_process`。Windows 的监听检查依赖 PowerShell 和 Get-NetTCPConnection，macOS 依赖 lsof，Linux 从 /proc 读取套接字。记录平台与测试数。
2. 在 Boki 运行下列命令。Pi 路径来自本机对应平台的 [固定清单](../../scripts/pi-runtime-manifest.json)，必须包含原始可执行文件。按版本和平台核对压缩包及可执行文件 SHA-256。Unix 安装 lsof，Windows 使用系统 PowerShell。缺少工具时监听验收不能通过。
3. 用同一进程的系统监听记录核对默认关闭、显式打开远程和关闭远程，数量依次为 0、1、0。不要把测试用的模型服务监听算作 Host。隔离运行涉及端口和进程清点的测试，避免与另一个进程复用相同的 Worker 路径。

```sh
cargo build --locked -p boki-worker
# Windows 在 PowerShell 设置 $env:BOKI_PI_RUNTIME_BIN 为 pi-runtime.exe 的绝对路径
# Linux 和 macOS 可设置 BOKI_PI_RUNTIME_BIN，或使用清单对应的缓存
cargo test --locked -p boki-app --test e2e_bridge -- --test-threads=1 --skip live_tunnel_p4_round_trip_when_configured
cargo test --locked -p boki-app --test app -- --test-threads=1
```

| 验收项 | 入口 | 应观察到的结果 |
| --- | --- | --- |
| 正常关机 | `desktop_restart_preserves_host_identity_phones_revocation_and_device_state` | 关机后立即重开，无 Busy。Host 身份不变，已撤销手机在旧快照回写后仍不可用 |
| 执行中强杀 | `killed_personal_host_recovers_the_interrupted_attempt_without_reexecution` | 在真实 Worker 和 Pi 的审批点终止宿主进程，重开相同目录。原 Attempt 报 Interrupted、审批清空、没有再次执行委派任务 |
| 正常执行 | `real_boki_worker_pi_provider_live_toolgate_and_sqlite_restart_persistence` | 本地模拟模型收到真实工具结果，重开后回答和配对保持，退出后无对应的 Worker 或 Pi 进程 |
| 取消 | `bridge_cancel_turn_stops_held_gated_runtime_and_returns_idle` | 测试 Runtime 停止，线程不再保留活跃回合。真实模型端取消另验 |
| 工作台 | `tests/app.rs` | 以构建平台的桌面环境运行 Headless。覆盖明暗主题、维护锁、账号交互、插件和设备状态。Unix 文件模式和符号链接检查仅在 Unix 上适用 |

### macOS 本地临时签名包

`BOKI_PI_RUNTIME_BIN` 用于校验未重签的上游文件。测本地 ad-hoc 安装包时，指定已解压的 .app 和其中的 Worker，并保留上游清单对应的原始 Pi 缓存。测试先校验缓存文件，按打包脚本的规则重签临时副本，验证完整应用签名和包内 Pi 的字节一致性，再执行包内程序。此入口只用于本地 ad-hoc，不能验证 Developer ID 证书或公证。

```sh
export BOKI_TEST_ADHOC_APP="$PWD/.nsh/out/Boki.app"
export BOKI_WORKER_BIN="$BOKI_TEST_ADHOC_APP/Contents/MacOS/boki-worker"
cargo test --locked -p boki-app --test e2e_bridge -- bbs_ killed_personal real_boki_worker_pi_provider --test-threads=1
```

### 归档内的聊天连接

用本机隔离目录解压包。macOS 指向 `Boki.app/Contents/Resources/messenger`，Linux 和 Windows 指向 `Boki/messenger`。先核对安装包签名与摘要，再运行下列验收。仅给测试进程设置变量，产品固定从安装目录定位子进程。

```sh
export BOKI_TEST_MESSENGER_DIR="/absolute/path/to/messenger"
cargo test --locked -p boki-app --test e2e_bridge -- packaged_messenger --ignored --test-threads=1
```

第一项在真实 Node 子进程中加载全部受支持适配器，并让 Local 通过 Boki Host、模拟模型和持久投递队列往返，重连后撤销。第二项使用独立模拟 Telegram 传输，拒绝陌生人，检查群授权前后和撤销后的投递，强杀宿主并回放消息，核对收件去重和原路回复。真实外部账号、群、iMessage 授权另验。

## P2　原生桌面产品

打包入口见 [README](../../README.md)。每个平台在新目录里验证归档，不能把开发目录的副本手工补入。Windows 另安装最终的 Setup，并将安装文件与 ZIP 内的三个可执行文件逐个核对。macOS 的临时签名只证明文件完整性，不能保证重签后旧 Keychain 条目可读。

启动后用系统窗口 ID 和 PID 区分隐藏、关闭和重启。关闭窗口时保持原进程和工作。点击托盘或再次启动要恢复原窗口。没有托盘面板时用系统启动器恢复，从侧栏显式退出。退出后进程和 Worker 都应结束。远程关闭时应用启动不常驻 HTTP 端口。使用 MCP 工具后的本机 Gateway 单独记录，不能把 UI 远程端口计数用作系统监听证据。

| 场景 | 验收动作与通过条件 |
| --- | --- |
| 首次启动 | 在空数据目录启动解压产物，无测试路径覆盖。看到可操作的 Main 线程，SQLite 和系统密钥库初始化成功，默认远程关闭 |
| 任务 | 配置测试模型并发送、审批、取消，核对模型请求、消息、结果和进程退出。拒绝后没有工具副作用 |
| 账号与扩展 | 切换两个账号，核对配额和隔离，删除后不可回退。安装、升级、移除测试技能和插件，检查授权未因安装而扩大 |
| 多 Bot / BBS | 依照[产品协作基线](p0-capability-baseline.md)用独立 Bot 身份验证频道、话题、指派与最终交付。 |
| 生命周期 | 二次启动不能抢写同一目录。关窗驻留、托盘恢复、完全退出再启动，核对历史与设备身份 |
| 系统通知 | 用安装包测试，并先放进“应用程序”文件夹：未打包的程序没有通知，留在 `/tmp` 里的安装包也会被 macOS 直接拒绝授权，不出现询问。关窗后让 Bot 提问或完成一次回答，首次由系统询问是否允许。通知只写对话名和状态，不含消息正文。点击后恢复原窗口并打开对应对话。窗口在前台时没有通知，事项处理后通知自动撤下 |
| 更新 | 维护锁阻止新任务。升级成功后重新启动，模拟失败后旧包与原数据可用。仅验证按钮禁用无法证明升级回退 |
| 可用性 | 实测明暗主题、缩放、键盘焦点、长会话列表和流式更新。记录硬件、帧耗和峰值内存 |

外部隧道、真机和 Relay 属于另外的验收阶段。macOS 测试生成的临时签名 bundle 用于检验自动发现 sidecar，不能替代真实 NSH 安装包启动。

### 话题汇总与插件表格

模型菜单里的“话题汇总用”只作用于该 Bot 仍持有的汇总任务，已显式指定模型的线程继续使用其选择。专家任务与黑板汇报单独选择。“简短”会启用简短汇总的提示，要求把推导出的数字写成完整算式。它不限制推理长度，后端也可能忽略该参数。

**单次回答上限**　在“添加模型”里设置，范围 256 到 32,768，默认 8,192，推理过程计算在内。达到上限的回答报告失败，不交付半截内容，也不自动重试。共享推理槽时给专家、汇总和汇报使用的模型设 1,024，一次失控的生成才不会长时间占住一个槽。

**采样**　Ollama 的 Chat 接口在请求没有写采样参数时使用 temperature 1.0 和 top_p 1.0，忽略模型自带的设置。Messages 接口保留模型设置。事实提取和汇总应使用低温，做法是建立同一权重的标签，再以 Anthropic 协议连接，服务地址不带 `/v1`。

```sh
printf 'FROM qwen3:4b-instruct-2507-q4_K_M\nPARAMETER temperature 0\n' > Facts.Modelfile
ollama create boki-facts:4b -f Facts.Modelfile
```

复验时让三个独立 Host 同时运行 `local_model_team`，共享同一个只有两个推理槽的本地模型服务，端到端时限为 210 秒。至少连续五轮，每组每轮换一组数字，任何一次失败都重新计数。分别检查专家原始证据、Lead 发布与 Chief 答复，并在服务日志里核对实际的采样温度。答案包含正确数字但同时把收入写成利润，也算失败。保留超时和审批阻塞的原始记录。

```sh
BOKI_LOCAL_PORT=11434 BOKI_LOCAL_MODEL=qwen3:4b BOKI_DELTA_MODEL=boki-facts:4b \
BOKI_BRIEF_MESSAGES=1 BOKI_ANSWER_LIMIT=1024 BOKI_SPECIALIST_FAST=1 \
BOKI_LEAD_PROFILE=brief BOKI_LEAD_LOW=1 BOKI_FIGURES=871,358 \
cargo test --locked -p boki-app --test e2e_bridge local_model_team -- --ignored --nocapture
```

插件建档与重放均使用 SDK 的结构化调用结果。若存在 `structuredContent`，只在该对象中求 JSON Pointer，即使文本也能解析为有效表格。只有缺少结构化结果时才解析工具文本。按执行尝试查找成功调用，索引不完整或已结束时不可绑定。使用 `report_plugin_replays_the_pinned_mcp_request_after_restart` 验证混合返回、结构化路径错误、错误标记、重启和撤销授权。

## 本地隔离的整包验签

默认构建不设置 BYOK_UPDATE_FEED_URL 或 BYOK_UPDATE_PUBLIC_KEY。测试密钥在进程内临时生成，签名仅覆盖人工指定的本地测试归档。验收程序先复制基准目录到临时目录，并只在副本中改写基准版本。macOS 对临时基准执行本地 ad-hoc 签名，原应用、归档、发布配置不变。

```sh
cargo test --locked -p boki-app --lib refuses_changed_manifest_and_archive
BOKI_ACCEPT_BASE=/absolute/path/to/Boki.app \
BOKI_ACCEPT_ARCHIVE=/absolute/path/to/Boki.zip \
cargo test --locked -p boki-app --lib signed_whole_application -- --ignored --nocapture
```

Linux 使用解压的 Boki 目录和 Boki.tar.gz，Windows 使用 Boki 目录和 Boki.zip。检查签名、应用标识与版本、大小与摘要、安装锁、备份失败、交换中断、旧包完整性、成功安装后的整树摘要和快照内容。若更新失败后无法验证应用，保留恢复日志并停止接收新工作。正式更新服务器、分发证书、公证和签名变更后的既有 Keychain 不能由这项测试证明。

在真实窗口中复验时，先用旧版启动。更新清单被改动时应拒绝。暂存的新版损坏时，点“重启并更新”后应回到旧版并说明没有更新成功。正常更新后核对三个可执行文件、数据快照和 `host-identity.v1`。Linux 可以锁上登录钥匙串再启动，窗口应说明原因，解锁后点“重试”恢复同一身份。
