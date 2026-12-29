# ADR-0005：Code 模式直接操作用户自己的终端

- **状态**：已采纳（2026-12-29）
- **关联文档**：[Code mode 方案](../code-mode.md)、[ADR-0001](0001-pure-rust-nsh-and-shell.md)、[ADR-0003](0003-mobile-remote-security-boundary.md)
- **实现位置**：`src/code/`、`src/desktop/code.rs`、`src/ui/terminal.rs`，只在 macOS 编译

## 背景

用户的编码 agent 在 herdr-core（`hc`）的终端里运行。Boki 要能看到它们、在终端里答复它们。它们由用户自己启动，不是 Boki 的 Host 派出的任务。

## 决定

1. **不进 Run 账本。** 会话列表只在内存里，来源是 `hc` 的快照和事件。Boki 不写 SQLite，不记日志，也不缓存终端内容。
2. **不进远程契约。** `HostUiSnapshot` 没有 Code 模式的数据，手机的 13 个方法不变。要让手机看到它，先修订 ADR-0003。
3. **权限归 CLI。** Boki 的审批只管 Host 派出的任务。这里的权限询问由用户在终端里回答，Boki 不代答，也不加跳过权限的参数。
4. **`hc` 的话照原样用。** 状态只来自程序自己的上报。没有上报的程序不列出，不认识的状态显示「状态未知」，不从屏幕文字推断。
5. **用户选了才打开终端。** 附着会改变终端尺寸，影响同时打开它的其他程序。
6. **输入和应答分开。** 模拟器对终端查询的应答走 AUTOMATIC_INPUT，不混进用户的输入。
7. **协议不符就停用。** 代次不是 1，或缺少需要的能力，页面提示更新，不降级。
8. **测试不碰用户的终端。** 没有数据目录的 Boki（headless 测试）只认 `BOKI_HC_SOCKET`，不认 `HC_SOCKET`，因为 `hc` 会在它启动的每个终端里设置后者。`nsh run .` 与安装的 Boki 共用数据目录和钥匙串，所以实机检查用 `BOKI_HC_SOCKET=… nsh run gallery`，它不启动 Host。

## 代码放在哪个仓库

按 byok-rust 的 [ADR-0006](https://github.com/aimpact-inc/byok-rust/blob/037fa70dce9376a76038c27fda73fed848a5c6cb/docs/adr/0006-sdk-and-product-boundary.md)，一段逻辑要有两个真实下游，或由 owner 认定为核心功能，才进 SDK。

| 部分 | 位置 | 理由 |
| --- | --- | --- |
| `hc` 客户端、会话列表、界面 | Boki | 目前只有 Boki 使用 |
| 从账户记录取得登录 shell（阶段二） | `byok-platform` | 那里已有这段逻辑，只是没有公开。公开后不必在 Boki 再写一份，也不必信任 `$SHELL` |
| 进程启动时间和打开的文件（阶段三） | `byok-platform` | 它负责所有要用 `unsafe` 或按系统区分的调用。先补接口，再开始阶段三 |
| Claude Code 和 Codex 会话文件的解析（阶段三） | Boki | 只有 Boki 显示它们 |

另一个产品也要接 `hc` 时，再把 `src/code/hc.rs` 移到 SDK。它不依赖 Boki 的其他模块。

## 没有选

- **把终端包成 Bot 的 runtime。** Host 会以为自己拥有这次执行，重试和恢复会作用到用户自己的对话上。
- **写入 Herdr 的窗口布局。** 两个程序会争同一份状态。

## 后果

- 没有安装 `hc` 的电脑看不到 Code 模式。
- 退出或回退 Boki 不影响正在运行的 agent，也没有数据要迁移。
