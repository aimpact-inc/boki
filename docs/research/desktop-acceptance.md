# 桌面验收

分别记录 SDK、真实 Worker、桌面状态测试和安装包。验收记录必须给出 Boki 提交、Cargo.lock 中的 SDK 提交、平台、命令、退出码、过滤项与证据来源。没有部署和签名分发授权时，仅制作本地测试包。在隔离的用户目录执行，避免覆盖用户已配对设备的数据。

## P1　同进程执行和恢复

1. 在 SDK 运行 `cargo test --locked -p byok-host --test in_process`。Windows 的监听检查依赖 PowerShell 和 Get-NetTCPConnection，macOS 依赖 lsof，Linux 从 /proc 读取套接字。记录平台与测试数。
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

## P2　原生桌面产品

每个平台使用其本机 NSH 打包。macOS 运行 `./scripts/package-macos.sh --offline` 并核对 app 和两个 sidecar 的签名。Windows 和 Linux 分别运行 `nsh package --target windows` 和 `nsh package --target linux`，核对归档内是否实际包含与启动器同目录的 boki-worker 和 pi-runtime。仅生成壳、手工补入的文件、使用环境变量指定 Worker，均不得记为完整安装包通过。

| 场景 | 验收动作与通过条件 |
| --- | --- |
| 首次启动 | 在空数据目录启动解压产物，无测试路径覆盖。看到可操作的 Main 线程，SQLite 和系统密钥库初始化成功，默认远程关闭 |
| 任务 | 配置测试模型并发送、审批、取消，核对模型请求、消息、结果和进程退出。拒绝后没有工具副作用 |
| 账号与扩展 | 切换两个账号，核对配额和隔离，删除后不可回退。安装、升级、移除测试技能和插件，检查授权未因安装而扩大 |
| 生命周期 | 二次启动不能抢写同一目录。关窗驻留、托盘恢复、完全退出再启动，核对历史与设备身份 |
| 更新 | 维护锁阻止新任务。升级成功后重新启动，模拟失败后旧包与原数据可用。仅验证按钮禁用无法证明升级回退 |
| 可用性 | 实测明暗主题、缩放、键盘焦点、长会话列表和流式更新。记录硬件、帧耗和峰值内存 |

外部隧道、真机和 Relay 属于另外的验收阶段。macOS 测试生成的临时签名 bundle 用于检验自动发现 sidecar，不能替代真实 NSH 安装包启动。
