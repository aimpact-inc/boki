# Boki

Boki（波奇）是基于 [byok-rust](https://github.com/aimpact-inc/byok-rust) 的公版个人 AI Agent 客户端，采用纯 Rust **NSH `0.11.0`** 与 **`nsh-design` `0.6.0`**，在同一仓库交付 Desktop（macOS / Windows / Linux）与 Mobile Remote（iOS / Android）。

![Boki 正坐、站立、侧走和趴卧](brand/boki/artwork/Turnaround.png)

## 架构与工作区

- **`boki-app`（根目录）**：共享 UI、状态存储、柯基四态动效、`PersonalHostBridge`（桌面端进程内 SQLite Host，默认 `0` TCP 端口）与移动远程客户端。
- **`crates/boki-remote`**：基于 `byok_wire::direct_channel` 的 13 方法 `PHONE_REMOTE_METHODS` 契约、出站净化（`phone_sanitize`）、吊销线性化栅栏、加密中继客户端与 LAN Direct 路由。
- **`crates/boki-worker`**：独立 Worker 二进制，拉起经 `codeSha256` 校验的 `pi-runtime` `v0.1.3` 及其他 CLI runtime。
- **`crates/boki-relay` & `workers/boki-relay`**：可选的不存明文加密转发中继（Rust 服务端与 Cloudflare Workers + Durable Objects 版本）。

[公版方案与 P0–P5 验收](docs/plan.md) · [能力矩阵](docs/research/p0-capability-baseline.md)

设计规范见 [DESIGN.md](DESIGN.md)，架构决策记录见 [docs/adr/](docs/adr/)。

## 任务状态动效

![待机、执行、等待决定和结果待查看](brand/boki/Preview.gif)

[动作与播放规则](brand/boki/README.md) · [动作贴图](brand/boki/artwork/Actions.png) · [表情贴图](brand/boki/artwork/Expressions.png)

## 开发与验收命令

[Windows、Linux 和 macOS 的 P1 / P2 验收步骤](docs/research/desktop-acceptance.md)

```bash
cargo fmt --all --check
nsh check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --lib --target aarch64-apple-ios-sim -- -D warnings
cargo build -p boki-worker --locked && cargo test --workspace --locked
nsh test
```

## macOS 打包与签名

```bash
# Ad-hoc Hardened Runtime（本地验收）
./scripts/package-macos.sh

# 证书 + RFC 3161 时间戳签名（由内向外签 pi-runtime、boki-worker 与 Boki.app）
./scripts/package-macos.sh --sign "Developer ID Application: <Team>"
```

`byok-worker` 通过 `pi-runtime` 发布清单中的签名无关摘要 `codeSha256` 校验可执行映像（见 `scripts/pi-runtime-manifest.json`），重签 sidecar 不会破坏 `Pin::Release`。
