# Boki

本分支的项目代码采用 [AGPL-3.0-only](LICENSE)。另见[商业授权](COMMERCIAL.md)和[贡献协议](CONTRIBUTING.md)。

Boki（波奇）是基于 [byok-rust](https://github.com/aimpact-inc/byok-rust) 的公版个人 AI Agent 客户端，采用纯 Rust **NSH `0.12.0`** 与 **`nsh-design` `0.8.0`**，在同一仓库交付 Desktop（macOS / Windows / Linux）与 Mobile Remote（iOS / Android）。

![波奇趴卧待机、小跑、歪头提问和递交报告](brand/boki/Preview.gif)

从左侧 **+** 创建独立 Bot，在 **Channels** 新建频道，点击 **@** 选择 Lead 与专家。可在 **All bots** 指派 Chief、查看待办。详见[协作与复验](docs/research/bot-collaboration.md)。

Boki 可以直接用按自身权限规则运行的 Claude Code、Codex 和 Grok Build 主持 Bot 对话或执行委派任务，无需额外开关。OpenCode、Antigravity CLI、DeepSeek Harness、Hermes 和 Oh My Pi 不会事先询问，在 **设置 → 模型** 中提供一个开关（确认一次后同时允许主对话和任务，关闭则同时撤销）。更改从下一轮生效。

Grok Build 使用本机的 `grok` 命令。Boki 通过 Worker 查询它报告的登录状态，登录成功不代表有付费订阅。未登录时在终端运行 `grok login`，然后到 **设置 → 模型** 重新检测。旧版单独选择 Cursor 的 Bot 需要重新选定主模型或任务执行器，原有授权不会转给 Grok Build。

主对话和任务使用统一边界：主 Agent 可以直接调用工具，也可以委派子任务并接收结果。**任务执行器** 可指定另一位 Agent 或让 Bot 自行选择。来自外部的输入与夜间记忆整理仍保持只读；Boki 接入的外部工具仍需逐次批准。登录和费用取决于本机 CLI 设置，模型默认也是，检测到安装不代表已登录。

输入框右下角的模型菜单为当前 Bot 选择默认模型，能列出模型的 Agent 可以再选具体模型，左下角的 **+** 可以添加文件：文件会复制到这个 Bot 的工作目录，单个最大 100 MB。线程菜单的 **编辑机器人** 在右侧打开它的资料，分人设、工具和记忆三页。设置中的 **Routines** 管理定时任务和夜间记忆整理。按 Cmd/Ctrl + K 可搜索 Bot、频道、话题及线程。见[原版页面与 Rust 对照](docs/research/desktop-parity.md)。

## 桌面聊天连接

在 **设置 → 消息 → 聊天连接** 选平台和接收私信的 Bot。新连接默认绑定 Main，与桌面正在看的聊天无关。私聊发送 `/switch` 查看编号，再发送 `/switch 2` 选择第二个 Bot。切换只改变这条私聊连接的目标，重启后保留选择，不改群聊绑定。Local 在本机收发，无需平台账号。微信、企业微信、飞书、钉钉、QQ、Slack、Discord、Telegram 和 macOS 的 iMessage 按引导扫码、填写凭据或授权。需要认领时，把桌面显示的一次性验证码私发给机器人。不要在群里发送验证码。个人微信的旧登录入口与微信 Bot 连接不能并用。

群和话题默认不收消息。经验证的主人第一次点名或回复 Bot 后，在桌面批准该房间。Boki 为它新建独立 Bot 和主线程，再次点名才会执行。审批需回到 Boki。未确认送达的回复先到原会话核实，避免重复发送。平台可能在交给 Host 前确认消息，此时强杀可能丢失尚未入库的输入。当前只接入文字，外部账号需要逐平台实测。

本试用版要求 Host、设备和 Worker 同时使用 Brain、wire v10。升级前先在 v9 完成或取消待办并退出旧应用。v10 使用独立的 `wire-v10/personal-host` 数据目录、系统钥匙串命名空间和更新快照，不导入旧消息。回退时退出试用版，重新打开原 v9 应用，保留两份目录。

## 架构与工作区

- **`boki-app`（根目录）**：共享 UI、状态存储、四种任务动效和六种波奇贴纸、`PersonalHostBridge`（桌面端进程内 SQLite Host，默认 `0` TCP 端口）与移动远程客户端。
- **`crates/boki-remote`**：13 方法 `PHONE_REMOTE_METHODS` 契约与出站净化（`phone_sanitize`），接到 SDK 的 `PhoneBridge`。配对、监听、吊销、中继连接与 LAN Direct 由 SDK 的 [`byok-remote`](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/docs/adr/0026-remote-crates.md) 提供。
- **`crates/boki-worker`**：独立 Worker 二进制，拉起经 `codeSha256` 校验的 `pi-runtime` `v0.1.6` 及其他 CLI runtime。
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

使用目标平台的 NSH 0.12.0、Rust、Cargo 和官方 Node 24 以上发行包（含 npm 和 LICENSE）。`BOKI_NODE_BIN` 可指定对应架构的 Node 可执行文件。打包时从 Cargo 锁定的 byok-channels 构建独立聊天子进程，安装后无需系统 Node。离线构建需将 `BOKI_MINGLE_CHECKOUT` 指向含 SDK 指定提交的仓库，并预热 npm 缓存。

Linux x86_64 需满足所选 Node 发行包的动态库要求（例如 Debian Bookworm 上的 Node 26 需要 libatomic1）。Windows x64 和 Linux x86_64 还需要 Python 3.11 以上，Windows 需要 Inno Setup 6 的 `ISCC.exe` 在 PATH 中。按 [Pi 清单](scripts/pi-runtime-manifest.json) 取得对应平台的原始可执行文件。输出目录必须是新路径。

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

包里带有固定版本的 `Herdr Core.app`（`hc`），Code 模式的终端由它运行。版本见 `scripts/hc-manifest.json`，签名保持 Herdr 原样，不重签。安装规则见 [ADR-0008](docs/adr/0008-hc-distribution.md)。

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

Boki 的界面是编译进原生二进制的纯 Rust NSH 代码，不是可独立发布的 TSX；
NSH 的 `.nshpkg` OTA 不适用。应用内更新可使用 NSH 0.12 的整应用
二进制增量下载，仍然经过同一条签名、验包、停 Host、数据快照和整目录替换链。
保留每个平台上一次**实际公开的完整归档**，发布时传入同平台、明确版本的原始归档
（不能用临时 NSH shell 包，也不能用改过的本地应用）：

```sh
python3 scripts/update-manifest.py --key keys/boki.secret --out dist/feed \
  --previous linux-x86_64=0.1.0=previous/linux/Boki.tar.gz \
  linux-x86_64=dist/linux/Boki.tar.gz
```

`--previous` 可重复，NSH 只生成有价值的补丁，并把基线、补丁和重建结果的
SHA-256 及补丁大小写入签名清单。先上传不可变的版本化整包和补丁，再更新清单与签名；
旧版本没有匹配补丁时使用完整归档。已安装应用与补丁基线不符、或在进入 NSH
暂存之前下载、校验、重建失败时，只有重新取得安装锁并确认原应用完整、没有未决
暂存和更新日志，才下载完整归档。正在更新、暂存失败或结果不明时停止，不重复下载。
增量只减少网络下载，不意味着更换 Rust 代码时无需重启；原生 Worker、Host、
权限与 wire 变更仍须以整应用版本的方式验收。
