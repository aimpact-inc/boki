# Boki

Boki（波奇）是基于 [byok-rust](https://github.com/aimpact-inc/byok-rust) 的公版个人 AI Agent 客户端，采用纯 Rust **NSH `0.11.1`** 与 **`nsh-design` `0.7.0`**，在同一仓库交付 Desktop（macOS / Windows / Linux）与 Mobile Remote（iOS / Android）。

![波奇趴卧待机、小跑、歪头提问和递交报告](brand/boki/Preview.gif)

从左侧 **+** 创建独立 Bot，在 **Channels** 新建频道，点击 **@** 选择 Lead 与专家。可在 **All bots** 指派 Chief、查看待办。详见[协作与复验](docs/research/bot-collaboration.md)。

打开对话顶栏的模型菜单可以为当前 Bot 选择默认模型。线程菜单提供记忆搜索、观察模式与上下文操作。设置中的 **Routines** 管理定时任务和夜间记忆整理。按 Cmd/Ctrl + K 可搜索 Bot、频道、话题及线程。见[原版页面与 Rust 对照](docs/research/desktop-parity.md)。

## 本机 Agent

桌面端启动时通过 OAR-RS 检测已安装的 CLI。打开「设置 → 模型」可查看状态，终端登录或切换账号后点「重新检测」。标记为「仅检测到」的 CLI 没有对应的 Boki 执行驱动，不会进入模型菜单。

在聊天的模型菜单选择 Codex 或 Claude，Boki 使用该 CLI 已登录的订阅，沿用 CLI 自己的模型设置。未明确指定模型时优先选择已确认可用的本机订阅，按 Worker 顺序先 Codex 后 Claude。没有可用订阅时，默认模型仍可使用已配置的服务。明确选择的 Agent 不可用时会提示原因，不会改用 API Key。Boki 不会导入 CLI 的令牌。

Agent 自带的工具遵循各自的权限设置，Boki 提供的工具仍需授权。不能事先询问的 Agent 默认关闭，只能由本机用户逐个允许。

### 本机文本对话

按 **⌘K / Ctrl+K** 搜索 CLI，或在聊天的模型菜单选择 **文本对话**。设置 → 模型中，每个支持文本对话的 CLI 也有「打开」按钮。桌面端支持 Antigravity CLI、OpenCode、Cursor CLI、Grok CLI、DeepSeek Harness、Hermes 和 Oh My Pi。

「检查连接」不发送提示词。检查通过不代表额度充足。发送时使用所选 CLI 的账号、默认模型及计费方式，可能产生费用。只使用你信任的程序。Boki 不向这些会话提供 Bot 工具、MCP 服务或文件权限，CLI 自身仍按本机配置运行。

对话按 CLI 独立存放在桌面窗口的内存中。仅将同一对话已完成的问答附在下次输入之前，退出后清空。可以停止生成，或选择「重新开始」。这些 CLI 不参与 Bot 的自动选择、任务委派或手机远程控制。

## 架构与工作区

- **`boki-app`（根目录）**：共享 UI、状态存储、四种任务动效和六种波奇贴纸、`PersonalHostBridge`（桌面端进程内 SQLite Host，默认 `0` TCP 端口）与移动远程客户端。
- **`crates/boki-remote`**：13 方法 `PHONE_REMOTE_METHODS` 契约与出站净化（`phone_sanitize`），接到 SDK 的 `PhoneBridge`。配对、监听、吊销、中继连接与 LAN Direct 由 SDK 的 [`byok-remote`](https://github.com/aimpact-inc/byok-rust/blob/fd1b71e618ebbf0d137bd8a562ee96dce5a47771/docs/adr/0026-remote-crates.md) 提供。
- **`crates/boki-worker`**：独立 Worker 二进制，拉起经 `codeSha256` 校验的 `pi-runtime` `v0.1.5` 及其他 CLI runtime。
- **`crates/boki-relay` & `workers/boki-relay`**：可选的不存明文加密转发中继（Rust 服务端与 Cloudflare Workers + Durable Objects 版本）。

[公版方案与 P0–P5 验收](docs/plan.md) · [能力矩阵](docs/research/p0-capability-baseline.md)

设计规范见 [DESIGN.md](DESIGN.md)，架构决策记录见 [docs/adr/](docs/adr/)。

## 波奇动效

打开新对话，点一下正在摇尾的波奇，它会比心。桌面「关于」页也可以摸摸波奇。

[任务状态与播放规则](brand/boki/README.md) · [波奇贴纸动作库](brand/boki/artwork/sticker/motions/README.md)

## 开发与验收命令

[Windows、Linux 和 macOS 的 P1 / P2 验收步骤](docs/research/desktop-acceptance.md)

```bash
cargo fmt --all --check
nsh check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --lib --target aarch64-apple-ios-sim -- -D warnings
cargo build -p boki-worker --locked && cargo test --workspace --locked
nsh test
nsh run gallery   # every screen with made-up data
```

## 三端完整打包

使用目标平台的 NSH 0.11.1、Rust 和 Cargo。Windows x64 和 Linux x86_64 还需要 Python 3.11 以上，Windows 需要 Inno Setup 6 的 `ISCC.exe` 在 PATH 中。按 [Pi 清单](scripts/pi-runtime-manifest.json) 取得对应平台的原始可执行文件。输出目录必须是新路径。

```sh
# Linux
python3 scripts/package-desktop.py --offline --pi /path/to/pi-runtime --out dist/linux
# Windows
python scripts/package-desktop.py --offline --pi C:\tools\pi-runtime.exe --out dist/windows
```

也可以用 `BOKI_PI_RUNTIME_BIN` 指定 Pi。首次构建需要获取依赖时去掉 `--offline`。打包脚本从 Cargo 取得 release Worker，验证 Pi 的 SHA-256，生成完整归档再回读三个可执行文件。Windows 用最终目录重新编译安装程序。只运行 `nsh package` 不能生成完整的 Boki 包。

## macOS 打包与签名

```bash
# Ad-hoc Hardened Runtime（本地验收）
./scripts/package-macos.sh

# 证书 + RFC 3161 时间戳签名（由内向外签 pi-runtime、boki-worker 与 Boki.app）
./scripts/package-macos.sh --sign "Developer ID Application: <Team>"
```

`byok-worker` 通过 `pi-runtime` 发布清单中的签名无关摘要 `codeSha256` 校验可执行映像（见 `scripts/pi-runtime-manifest.json`），重签 sidecar 不会破坏 `Pin::Release`。

## 应用内更新

打包时同时设置更新地址和公钥，“设置 › 更新”才会出现检查按钮。两者缺一会中止打包，都不设则不带更新。

```sh
nsh keygen keys/boki                                   # 私钥 keys/boki.secret 不进仓库
export BYOK_UPDATE_FEED_URL=https://updates.example.com/boki/latest.json
export BYOK_UPDATE_PUBLIC_KEY="$(cat keys/boki.pub)"
```

发布新版本时先改 `nsh.json` 的 `version`，在各平台打包，再把归档合成一个带签名的目录，整个上传到更新地址所在的位置。

```sh
python3 scripts/update-manifest.py --key keys/boki.secret --out dist/feed \
  macos-aarch64=dist/macos/Boki.zip \
  windows-x86_64=dist/windows/Boki.zip \
  linux-x86_64=dist/linux/Boki.tar.gz
```

更新地址要能直接返回文件，不能是跳转，因此不能用 GitHub Releases 的下载链接。
