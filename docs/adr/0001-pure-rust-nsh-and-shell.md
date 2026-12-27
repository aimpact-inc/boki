# ADR-0001：纯 Rust NSH 0.11.0 宿主、桌面零网络边界、整包更新与柯基动效规则

- **状态**：已采纳（P0 基线，2026-12-25）
- **继承与修订来源**：继承 `byok-sdk/docs/adr/ADR-0052-desktop-native-ui-nsh-mixed.md` 的桌面零网络 `capabilities`、三态整包更新与 CJK 排版不变量；**取代**其 QuickJS TSX Mixed 前端形态，改为纯 Rust NSH。
- **关联文档**：[p0-capability-baseline.md](../research/p0-capability-baseline.md)、[ADR-0002](0002-client-identities-and-testing.md)、[ADR-0003](0003-mobile-remote-security-boundary.md)、[DESIGN.md](../../DESIGN.md)。

---

## 1. 背景

TS 版 `desktop-bot-app` 为复用 JS 包 `@byok-sdk/keys/model-route` 与 `zod`，采用了 NSH Mixed 模式（Rust `byok-shell` + QuickJS TSX + Node SEA Host，见 `ADR-0052:34-41, 64-72`），为此承受了四项结构性代价：

1. QuickJS 与 `byok-shell` 同进程运行，需额外维护 `bridge-contract.json`（S2）与通用 JSON RPC 序列化边界，以及凭据在 QuickJS heap 中无法清零的方案 A 残余风险（`ADR-0052:51-53`）。
2. Node Host 子进程与 `resources/host/` 带来约 `144–173 MiB` 的体积地板（`ADR-0052:150`）。
3. 桌面端需要两套编译/测试工具链（Node/tsc 与 Cargo/rustc）。
4. `byok-rust` 现已具备纯 Rust 的 `byok-device`、`byok-host`、`byok-bot-collaboration`、`byok-wire` 与 `byok-platform`，不再需要通过 QuickJS 跑 JS 规则或拉起 Node SEA 子进程。

同时，`nsh-design` 已演进至 `0.6.0`（Rust-first，`edition = 2024`，依赖 `nsh-core = "0.11"` 与 `nsh-base = "0.11"`，`nsh-design/Cargo.toml:1-38`），可直接服务纯 Rust NSH `0.11.0` 应用。

---

## 2. 决定

### D1. 纯 Rust NSH `0.11.0` 与 git-rev 锁定的 `nsh-design` `0.6.0`

- Boki 桌面端与移动端外壳均采用**纯 Rust NSH `0.11.0`**（`nsh-core`、`nsh-base`、`nsh-engine`、`nsh-testing` 对齐 `0.11`），主应用不再引入 QuickJS TSX 运行时、Node SEA Host 或 `bridge-contract.json` stdio 协议。
- UI 组件库与语义主题底座锁定 [`aimpact-inc/nsh-design`](https://github.com/aimpact-inc/nsh-design) **`0.6.0` 的精确 40 位 git commit**：
  ```toml
  nsh-design = { git = "https://github.com/aimpact-inc/nsh-design", rev = "22dcaf0445b73869fd0e636e1b1347ce28493636" }
  ```
  严禁使用浮动分支名或可变 tag，升级 pin 须在同一提交中同步更新 `Cargo.toml`、`Cargo.lock` 与 `DESIGN.md` 中的版本说明及许可证核对记录（canonical Apache-2.0）。
- UI 无关的业务编排、持久化、更新状态机、远程监听与协议校验继续与 `nsh-*` 解耦，保持后续需要时可在同一核心层上替换 UI 壳层的接缝。

### D2. 继承 `ADR-0052` 桌面零网络 `capabilities` 与进程边界

- **桌面端 `nsh.json` `capabilities` 严格维持零网络**（对齐 `desktop-bot-app/nsh-app/capabilities.expected.json:1` 与 `ADR-0052:54-62, 176-180, 239-247`）：
  - 永久禁止授予 `network`（`network.hosts: []`、`network.http: []`）、`process`（`execute: []`、`exit: false`、`env: []`）、`fs`（`read: []`、`write: []`）与 `host`。
  - 允许 `application: true`（主窗口、菜单、托盘、系统退出 `on_quit_request` 与 `QuitRequestOptions::default().system(true)`，macOS/Windows/Linux 退出语义见 `ADR-0052:57, 62`）。
  - 允许 `openUrl: { schemes: ["https"] }`，且必须经过应用内单一外链入口校验 `origin` 白名单；禁止在富文本视图开启无约束 `links="open"`。
  - 允许 `notifications: true`（仅用于应用图标角标 / 桌面提醒）与 `clipboard: true`（仅响应用户显式点击复制按钮时写入，不主动读取）。
  - **禁止 `.nshpkg` OTA 与 `extensions`**：构建与运行期门禁必须断言 `updater.packages` 与 `extensions` 不存在，且 `Config::package_roots().is_empty()` 与 `config.extension_roots().is_empty()`（`ADR-0052:56, 86, 259`）。
  - 若桌面端不包含内置浏览器，则完全不声明 `webview`；若后续启用仅限本机回环查看页的内置浏览器，严格继承 `{ "hosts": [], "runtimeOrigin": true }`。
- **与 `byok-rust` 通信方式**：纯 Rust 桌面端直接经 **P1 的 `Client::in_process` 与 `Identity::open_with_client`**在进程内访问 `byok-host` / `byok-device`；Provider API Key 等秘密只经 `byok_platform::key_store` 与临时清零缓冲流转，不落盘明文、不进入 UI 日志或渲染状态。
- **发布期隔离验收**：以 `capabilities.expected.json` 作为 CI/发布检查的 golden 断言基准，验证构建输出 `capabilities.json` 中 `network`、`process`、`fs` 为空且 `openUrl` 仅允许 `https`。

### D3. 继承 `MaintenanceLock` + `nsh-updater` 三态整包更新交棒契约

严格继承 `ADR-0052:79-125, 221-228` 已验证的整包更新机制，不引入 `cargo-packager-updater` 或 `tokio`/`reqwest` 第二套 HTTP/TLS 栈：

1. **配置与签名（单一来源）**：
   - 更新清单使用成对环境变量注入：`BYOK_UPDATE_FEED_URL`（规范化映射为 `https://.../latest.json`，拒绝非 `https://`、查询串或片段）与 `BYOK_UPDATE_PUBLIC_KEY`（Ed25519 公钥）。仅设其一在打包期 fail-closed 报错；均未设置时不打包更新器。
   - 强制验签并额外校验 `manifest.id` 与编译期从 `nsh.json` 读取的 `id` 一致；拒绝携带 `package` / `extensions` 字段的清单。
   - 自动检查与后台下载/暂存开关默认开启，状态写入应用数据目录 `update-preference.json`（缺失/不可读视为开启）；**交棒安装仍只允许由显式用户命令触发，或在已启用的空闲安装策略下执行**，**严禁在 `on_app_quit` 或 `installOnQuit()` 中交棒**（NSH 在 Windows/Linux `quit.rs:29` 硬编码 `QUIT_TIMEOUT = 200ms`，无法承载优雅停机、快照与交换校验）。
2. **安装形态准入与手动下载降级**：
   - `inAppEligible == true` 仅限：macOS 可写 `.app`（排除 DMG / App Translocation）、Windows 非管理员每用户可写目录、Linux 独立用户可写 `.tar.gz` 解包目录（排除 `AppImage` / `/usr/` / `/opt/` `.deb`），且须通过目录交换完整性检验与故障注入测试。
   - 不可原地替换的形态（`.deb`、`AppImage`、只读系统目录）只展示版本说明与**经白名单校验的固定 HTTPS 发布页 URL**，绝不向 UI 暴露或打开 manifest 里的原始归档下载 URL，也不使用 `osascript`/`pkexec` 提权覆写。
3. **准备与暂存串行化**：
   - 进程内单状态机互斥（并发请求直接返回 `update_in_progress`）。
   - 跨进程安装根锁 `<data_dir>/updates/install-<root_hash>.lock`（OS 文件锁）与下载分片锁 `<part>.lock`；在持有安装锁且确认无未解决的交换日志时才清理经证实陈旧的残留目录，绝不盲删其他存活 PID 的 `.nsh-updater-staged-*` 或 `.nsh-updater-old-*`。
   - 交换前校验下载归档的唯一顶层目录名与当前安装根一致、主可执行相对路径与 `program_path()` 匹配，并在 macOS 对解包暂存执行 `/usr/bin/codesign --verify --deep --strict`。
4. **交棒顺序与三态结果（NSH 目录交换非崩溃原子）**：
   - 检查、下载和暂存不占用维护锁，期间照常工作。维护锁从用户点“重启并更新”开始。还有任务在跑时不交棒，已暂存的更新保留。
   - 顺序：`MaintenanceLock::try_begin()` → `begin_pending()` → 宿主优雅停机（`10s` 超时） → S1 数据快照 `<current_version>` → 退出竞态复核（若 `is_quitting()` 则释放锁并正常退出） → `remember_program()` + 捕获 `expected_program = program_path()?` + 持久化 `<data_dir>/updates/pending-swap-<root_hash>.json`（每个安装目录一份，互不阻塞） → 经可注入 `UpdateInstaller` 执行 `Staged::finish()`。
   - **`Swapped { executable }`**：`Ok(new_exe)` 且规范化路径与 `expected_program` 一致、磁盘确认新主程序存在 → 清除 `pending-swap.json` → `guard.confirm()` → **`drop(guard)`** → `desktop::restart()`（避免 `drain_for_quit` 死锁）。
   - **`RolledBackVerified`**：交换返回 `Err` 且在**持续持有 `MaintenanceGuard` 的维护窗内**校验旧包完整可执行（版本 `id` 一致、macOS 通过 `codesign --verify --deep --strict`、关键文件无混杂残留）→ 清除 `pending-swap.json`、`guard.cancel_pending()`、在持锁状态下确认未收到退出请求后重启旧宿主并等待就绪（重启后告诉用户仍是原版本；成功才报 `hostRecovered: true`，失败并列上报 `update_host_recovery_failed`）→ 最后 `drop(guard)`。
   - **`InstallCorrupted`**：交换失败且旧包完整性校验未通过（如两次 rename 间进程中止、Windows `swap_entries` 静默忽略回退 rename 错误导致目录残缺）→ 保留 `pending-swap.json`、`guard.cancel_pending()`、`drop(guard)`、上报 **`update_install_corrupted`** 并引导用户从白名单发布页重装，**严禁调用重启或宣称旧宿主已恢复**。
   - **启动时的未决日志**：安装与日志中的旧版或新版完全一致时清除日志。文件混杂时拒绝启动并请用户重装。重装成其他版本（或 macOS 整包签名验证通过）即视为恢复。
5. **升级后数据回滚**：新版不提供直接恢复旧版本快照的按钮；需先重装 `<old_version>`，再由旧版执行 `shell.restore` 恢复 `<old_version>` 快照。

### D4. Boki 柯基 4 态动效运行规则

依据 `brand/boki/README.md:1-59` 与 `brand/boki/manifest.json:1-53`：

- 画布与帧率：`128 × 128` 透明画布（straight alpha），建议展示尺寸 `48–64` 逻辑像素，固定 **`20 fps`（每帧 `50 ms`）**。
- 单调时钟调度：使用单调时钟按 `floor(elapsed_ms / 50)` 计算目标帧号，自动跳过已过期帧；会话刷新不得把已播放完毕的 `once-hold` 动画重置回第 `000` 帧。
- 四态播放规则与停止条件：
  - `idle`（`product/idle/loop.webp`，`000–079`，`4000 ms` 循环，静帧 `000`）。
  - `working`（`product/working/loop.webp`，`000–015`，`800 ms` 循环，静帧 `000`；**排除 `waiting`**）。
  - `needs-you`（`product/needs-you/frames/{000}.png`，`000–021`，`1100 ms` 单次播放后停在 `021` 帧；仅用于 `question`/`card`/`tool_approval`，动画永不默认授权）。
  - `ready-for-review`（`product/ready-for-review/frames/{000}.png`，`000–031`，`1600 ms` 单次播放后停在 `031` 帧；仅非 `main` 线程，按 `(thread_id, review_seq)` 去重，播放完成严禁自动标记已读/验收/关闭任务）。
- 解码与生命周期：解码失败回退同目录 `static.png`；切换任务或离开界面时立即停止播放并释放计时器；启用「减少动态效果」（`reduceMotion()`）时仅渲染 `static.png` 且不启动计时器。
- 方向与无障碍：金耳为 Boki 自己的右耳，严禁水平镜像；装饰动效不向读屏软件逐帧播报，相邻状态文字保持完整可读。

### D5. Desktop 与 Mobile 目标平台与布局边界

| 维度 | Desktop（macOS / Windows / Linux） | Mobile（iOS / Android） |
| --- | --- | --- |
| 角色定位 | 完整宿主（运行本地 `byok-device` / `byok-host`、`KeyStore`、多账号、Skills/Plugins/MCP 与 `RemoteApprover`） | 纯远程客户端（无本地执行器/密钥库业务秘密，经用户自有隧道连接桌面宿主） |
| `nsh.json` `network` | **永久拒绝**（`hosts: []`、`http: []`） | 仅放行 `https` / `wss` `"*"` 并由单一传输层 origin gate 锁死为 Keychain 中已配对 Host origin（见 ADR-0003） |
| 导航与布局 | 持久侧栏（`240 pt`，可拖 `200–400`）+ 会话主区（最小 `400 pt`）+ 右侧检查器（`360 pt`，`<1100 pt` 自动折叠）；窗口基线 `840 × 560 pt` | 底部 `TabBar`（`Asks` / `Bots` / `Host`）+ 每 Tab 独立 `NavStack` 支持侧滑返回 + 安全区 + 下拉刷新；次级菜单/选择器转为 `Sheet` 或全屏页 |
| 密度与触控 | 控件高度 `24/32/36/40 pt`（默认 `32/36 pt`），行高 `28–36 pt`，正文字号 `14 pt`，图标 `16 pt`，指针悬停 + 键盘焦点环 + `Escape` | 触控热区至少 `44 × 44 pt`（iOS）/ `48 × 48 dp`（Android），行高 `44–56 pt`，正文字号 `>=16 pt`，`<Switch size="lg">`，无 hover / tooltip |
| CJK 与输入 | 窗口根视图按界面语言设置 `ui-hans` / `ui-hant` 字体栈并全局继承，杜绝 Windows `"Segoe UI"` 中文豆腐块；逐字输入字段设 `autoCorrect={false}`（NSH 0.11.0） | 同一语义字体栈配合系统字体回退、软键盘避让、`keyboardType` / `returnKeyType` 适配 |

---

## 3. 不在本 ADR 批准范围内的事项

- 官方与自托管 Relay 的决定见 [ADR-0004](0004-p5-encrypted-relay-and-lan-direct.md)。两者与用户自有隧道共用 [ADR-0003](0003-mobile-remote-security-boundary.md) 的手机权限边界。
- **TS 旧版 Electron 升级脚本**：Boki 为独立纯 Rust 客户端仓库，不维护 `electron-updater` 桥接或旧 Chromium 缓存兼容。

---

## 4. 后果与验证

- **收益**：消除 QuickJS/Rust 双边界与 Node SEA 体积地板，秘密不进入 JS 引擎 heap，复用单一 Rust 类型系统与 `byok-rust` 权威状态机。
- **代价**：所有消费者依赖 `cargo` + `rustc`（edition 2024）与 GTK4/平台 SDK；`nsh-design` 升级须同步验证 `nsh-core = "0.11"` 兼容与许可证原文。
- **验收**：发布前校验 `capabilities.json` golden、`config.package_roots().is_empty()` 与 `config.extension_roots().is_empty()`、注入式 `UpdateInstaller` 三态故障恢复测试（含 `pending-swap.json` 与 `update_install_corrupted`），以及桌面/移动双轨测试（见 ADR-0002）。
