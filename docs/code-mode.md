# Code mode 方案

- **状态**：已批准（2026-12-29）。阶段一已实现，真机检查还剩几项，见[阶段一的检查结果](#阶段一的检查结果)
- **基线**：`main` 的 `1352d8e`。实现要从最新 `main` 新开 worktree
- **范围**：macOS 桌面端，本机上由 herdr-core（`hc`）托管的编码对话
- **关联**：[ADR-0001](adr/0001-pure-rust-nsh-and-shell.md)、[ADR-0003](adr/0003-mobile-remote-security-boundary.md)、[ADR-0005](adr/0005-code-mode-boundary.md)、[DESIGN.md](../DESIGN.md)

Boki 增加一个顶层的 Code 模式，用来直接操作 `hc` 里的编码 agent。现有的主页、机器人和频道不变。

`main` 已经能让 Claude Code、Codex 和 Grok Build 主持 Bot 对话。两种用法并存：

| | Boki 模式 | Code 模式 |
| --- | --- | --- |
| 用户操作的对象 | Bot | CLI 对话 |
| 谁来运行 | `byok-host`、`boki-worker` | `hc` 里的终端 |
| 对话存在哪 | Boki 的 SQLite | CLI 自己的会话文件 |
| 权限 | CLI 自身规则，加上 Boki 工具的审批 | CLI 自己询问，在终端里回答 |
| 退出 Boki | 随 Host 停止 | 继续运行 |

## 第一版范围

| 能力 | 内容 | 阶段 |
| --- | --- | --- |
| 列表 | 所有向 `hc` 报告状态的本机 agent。等你处理的排在最上面，其余按项目分组 | 一 |
| 收件箱 | 没有选会话时的主页面，列出哪些会话需要用户、哪些有新结果 | 一 |
| 真实终端 | 可输入，批准权限和回答提问都在这里做 | 一 |
| 新建对话 | 选文件夹，选 Claude Code 或 Codex | 二 |
| 读对话、发消息、停止 | Claude Code 和 Codex | 三 |

先交付终端，因为它对每一种 agent 都有效，也不依赖 CLI 的内部文件格式。

第一版不做：

- Bot 派工、手机访问、其他机器、Windows 和 Linux。
- Git 改动、文件浏览和 worktree 管理。
- 把编码对话并入 Boki 侧栏，或在主页显示摘要。模式切换上已经有「等你」的数量，先看是否够用。
- 安装或启动 `hc`，写入 Herdr 的窗口布局，关闭或归档对话。

## 实测依据

2026-12-29 在开发机上只读检查，`hc` 0.1.23、Claude Code 2.1.358、Codex 0.180.0。没有启动、输入或关闭任何对话。

| 问题 | 结果 |
| --- | --- |
| 状态从哪来 | Claude Code 和 Codex 的程序内置了状态上报，不依赖本机 hook。本机的 pi 和 Antigravity 也有上报 |
| Claude Code 对应哪个会话 | 3 个样本都有 `~/.claude/sessions/<pid>.json`，并能找到对应的会话文件 |
| Codex 对应哪个会话 | 4 个样本的前台进程各自恰好打开一个 rollout。其中 3 个在同一文件夹，对应 3 个不同文件 |
| 变化怎么通知 | `events.subscribe` 先发完整快照，再推送变化 |
| 终端怎么画 | `nsh-base` 0.11.1 的 `term` feature 自带 `Terminal`，能接收原始字节 |
| Codex 记录是否完整 | 近期 120 个非子 agent 的 rollout 里，119 个能从 `item_completed` 读到用户消息，全部能读到有回复的助手消息 |
| Claude Code 排队的消息 | 274 条里有 232 条写成 `user`，41 条写成 `queued_command` 附件，1 条没有找到 |
| 会话文件多大 | 近期文件里最大 62 MB |

**最脆弱的前提是会话能精确配对。** 当前版本成立，但 Alma 记录过 Codex 0.165 之后由后台进程统一写 rollout，造成同一文件夹的对话[串线](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/postmortem/339-herdr-codex-pane-thread-reviewer-sync.md)。证据不唯一时，Boki 只显示终端，不按文件夹或时间猜测。

## 结构

```mermaid
flowchart LR
  UI[Code 页面] -->|命令| Service[code::Service]
  Service -->|CodeStore| UI
  Service -->|JSON-RPC / 帧| HC[(hc socket)]
  Service -->|只读| Files[(CLI 会话文件)]
  HC --> PTY[编码 agent]
  PTY --> Files
```

| 位置 | 负责 | 阶段 |
| --- | --- | --- |
| `src/code/hc.rs` | 单次调用、事件订阅、终端附着。只懂协议 | 一 |
| `src/code/mod.rs` | `Service`、`Command` 和 `CodeStore` | 一 |
| `src/desktop/code.rs` | 侧栏列表、终端页，后续加入新建和对话页 | 一 |
| `src/code/sessions.rs` | 由前台进程找到唯一的会话文件，找不到就返回原因 | 三 |
| `src/code/transcript.rs` | 把两种会话文件读成同一种条目 | 三 |

`Service` 在桌面运行时里开自己的任务，不进入现有的命令队列。一次发送可能等待一分钟，终端输出也很密集，两者都不能挡住 Bot 的工作。

需要改动的现有文件是 `Cargo.toml`、`src/lib.rs`、`src/desktop_runtime.rs`、`src/store/types.rs`、`src/desktop/mod.rs`、`src/desktop/nav.rs`、三份文案、`gallery/` 和 `DESIGN.md`。合计超过 8 个文件，没有新服务、新端口或数据库改动。

## 关键决定

### 1. 两边的数据不混

`CodeStore` 是独立的 signal，只在内存里。它不写入 Boki 的 SQLite，也不进入 `HostUiSnapshot`，所以不会流向手机，13 个远程方法不变。

Boki 的审批管不到这些对话。阶段一用 ADR-0005 记录这条边界，以及编码对话不进入 Run 账本的原因。

### 2. 列表只认 `hc` 报告的状态

列出 `state` 为 `live` 且有 `status.app` 的终端。地址带 `/` 的属于其他机器，跳过。

| `hc` | Boki |
| --- | --- |
| `idle` | 空闲 |
| `working` | 进行中 |
| `blocked` | 等你 |
| `done` | 可以看了，打开后变为空闲 |
| `error` | 没完成 |

没有报告过状态的程序不列出。Claude Code 启动后立即报告，但环境里设了 `CLAUDE_CODE_DISABLE_TERMINAL_TITLE` 时从不报告，这样的对话在 Boki 里看不到。

排列：

- 每个会话属于一类，由 `src/code/mod.rs` 的 `Class` 决定，角标、侧栏和收件箱都用它：

| 类 | 状态 | 计入角标 |
| --- | --- | --- |
| 需要你处理 | 等你 | 是 |
| 未完成 | 没完成 | 是 |
| 新结果 | 可以看了，还没打开过 | 否 |
| 进行中 | 进行中 | 否 |
| 其他 | 空闲、看过的结果、状态未知 | 否 |

- 前两类离开原来的项目，排到侧栏最上面。先是等你的，再是没完成的，各自等得最久的在前，状态后面写项目名。`hc` 报告新状态后才回到项目里，打开终端不算处理。
- 项目是对话所在的 git 仓库。`src/code/place.rs` 只读 `.git` 里的文件，linked worktree 归到主文件夹，子文件夹归到仓库。不在仓库里的文件夹自成一个项目。
- 同一个 linked worktree 里有两个以上对话时收成一行，点开才逐个列出。等你处理的已经排到最上面，这一行的状态从剩下的里取：进行中、可以看了、状态未知、空闲。主文件夹里的对话不收，它们多半互不相关。
- 项目可以收起，也可以只看一个。筛选同时作用于侧栏和收件箱，角标不受影响，收件箱会写明其他项目还有几件。收起或放不下的项目里有事等你时，名称后面带叹号，顺序不变。
- 不读其他工具写在 `hc` 上的标签，所以用哪一套流程启动 agent，列表都一样。

例外是 Boki 自己新建的对话，它们带有 Boki 的标签，在首次报告前显示「状态未知」。

`hc` 的状态也会出错。Alma 遇到过 Claude Code 已得到回答但仍是 `blocked`，以及还有提问却报告 `done`。前者由第 6 条的「仍要发送」解决，后者是已知限制，不用屏幕文字修正。

#### 收件箱

没有选会话时，主页面是收件箱，依次列出需要你处理的、未完成的、新结果，进行中的收成一行。每行写标题、agent、状态、项目和从几点开始，按一下打开终端。外部终端里的问题只能在终端里回答，所以这里不显示问题内容，也没有选项。

- 出现在收件箱里不算看过。打开终端后，这一次的结果才变为空闲。
- 用户选了一个会话，Boki 才附着它的终端。
- 顶栏的返回按钮、侧栏的「收件箱」和 `⌘K` 都能回来，筛选保持不变。对话结束后的页面也有返回按钮。
- 类别、筛选、收起的项目和看过的结果只在内存里，退出 Boki 后不保留。

### 3. 终端由 `hc` 决定怎样应答

终端页使用帧连接：`hello` 时设 `framed: true`，再调用 `terminal.attach`。用户输入发 DATA 帧，尺寸变化发 RESIZE 帧。把字节交给控件后才发 CREDIT，输出过快时由 `hc` 等待。

NSH 会把模拟器对终端查询的应答和用户输入合并成一种事件。用 `TerminalEmulatorFactory` 包一层取出 `Reply`，单独作为 AUTOMATIC_INPUT 帧（kind 6）发给 `hc`。连接不支持它时停用终端页，不混进用户输入。

两个已知影响：

- NSH 的 `Terminal` 不上报鼠标。Claude Code 和 Codex 使用全屏画面，滚轮不能翻看它们的历史，只能用键盘。阶段三的对话页解决阅读历史的问题。
- 附着后，终端尺寸跟随 Boki 窗口，同时打开它的 Alma 或 Herdr 会看到宽度变化。离开页面即断开，程序继续运行。

### 4. 新建对话由用户的登录 shell 启动

`terminal.run` 的参数是用户 shell 加 `-lic "exec claude"` 或 `-lic "exec codex"`，并设 `cwd`、`keep: true` 和 Boki 标签。这样能取得用户的 `PATH`，前台进程就是 CLI 本身。不附加任何跳过权限的参数。

创建后进入终端页，首次信任文件夹和登录都由用户在那里完成。命令不存在时终端会直接退出，页面显示退出前的输出。

### 5. 配对要有唯一证据

- **Claude Code**：读取前台 pid 对应的会话文件，要求 `startedAt` 不早于进程启动时间，以排除 pid 复用。再按 `sessionId` 在 `~/.claude/projects/` 找到唯一的文件。
- **Codex**：用 `lsof` 列出前台进程打开的 rollout，去掉 `thread_source` 为 `subagent` 的，剩下的必须恰好一个，且 `history_mode` 为 `paginated`。

只为打开的对话配对。状态、轮次或标题变化时重新核对，`/clear` 和 `/resume` 之后会换到新会话。使用自定义 `CLAUDE_CONFIG_DIR` 的对话在第一版只有终端。

### 6. 对话和发送都以会话文件为准

读取规则：

- Claude Code 取 `user`、`assistant` 行，以及 `commandMode` 为 `prompt` 的 `queued_command` 附件。跳过 `isMeta` 和 `isSidechain`。`isCompactSummary` 显示为一条「已压缩」分隔。
- Codex 取 `item_completed` 里的 `UserMessage`、`AgentMessage`、`CommandExecution`、`McpToolCall` 和 `FileChange`。
- 不认识的行跳过。整个文件没有能认出的内容时，只显示终端。
- 先读尾部 2 MB，向上滚动时再读前面的 2 MB。打开期间每 500 ms 检查长度，只解析新增的完整行。文件变短或更换时重新加载。

思考内容不显示。Claude Code 回退后被放弃的消息仍会留在对话里，这是已知限制。

发送步骤：

1. 重新读取终端，核对 pid 和会话仍与页面一致。变了就保留草稿，提示对话已更换。
2. 记下会话文件的当前长度，再调用 `terminal.send`。`hc` 最长约等 60 秒，调用超时设为 75 秒。
3. 返回 `blocked` 时保留草稿，请用户到终端处理。用户看过终端后可以选「仍要发送」，只有这时使用 `force`。
4. 在记下的位置之后找到去除空白后完全相同的用户消息，才算送达。空闲时 15 秒没找到就提示去终端查看，忙碌时显示排队中。
5. 结果不明时不自动重发。

以 `/` 开头的命令不一定写入会话文件，`hc` 接受后清空草稿，不显示送达状态。停止按钮调用 `terminal.interrupt`。

### 7. 入口和切换

依次查找 `HC_SOCKET`、`$XDG_STATE_HOME/herdr-core/default/default.sock` 和 `~/.local/state/herdr-core/default/default.sock`。所在目录存在时，侧栏顶部才出现「Boki / Code」切换和等你处理的数量，快捷键 `mod+shift+c`。

两边各自记住上次的页面、选中的对话和草稿。Code 的草稿按终端和会话保存在内存里。

| 情况 | 页面 |
| --- | --- |
| 连不上 | 说明编码对话没在运行，也不知道有什么需要处理，带重试按钮。角标显示「?」，不归零。后台从 1 秒开始递增重连，最长 30 秒 |
| 协议代次不是 1，或缺少 `framed`、`attach`、`events`、`status`、`automatic_input` | 说明需要更新，不尝试降级。角标同上 |
| 没有对话 | 空状态，阶段二起带「新建」按钮 |
| 无法配对 | 只有终端 |

界面不出现 `hc`、socket、pid 或 rollout 等词。

## 没选的做法

**移植 Alma 的配对和状态推断。** 它能覆盖更多 agent 和旧版本。代价是 23 个相关 Go 文件共 1.6 万行，并要跟随 CLI 的界面文案修改。当前两种 CLI 已有精确证据，先不需要这些规则。真实使用中经常无法配对时，再针对失败的那一种补证据来源。

**先做结构化对话。** 它更接近 Alma 的体验，但整个模式会依赖两家 CLI 的内部文件格式。终端先行时，格式变化只影响阶段三。

## 分阶段交付

每个阶段一个 PR，可以单独合并和回退。

| 阶段 | 交付 | 完成标志 |
| --- | --- | --- |
| 一 | ADR-0005、协议层、模式切换、列表、终端 | 已在运行的 agent 打开 Boki 就能看到，并能直接答复 |
| 二 | 新建对话 | 从 Boki 新建的对话在退出 Boki 后继续运行，重新打开能找回 |
| 三 | 会话配对、对话页、发送和停止 | 同一文件夹的多个对话不串线，消息不丢不重 |

## 验收

### 自动测试

新增 `tests/code_mode.rs`，用临时 Unix socket 上的假 `hc` 和手写的会话文件，样本里不放真实对话。

| 阶段 | 场景 | 期望 |
| --- | --- | --- |
| 一 | 快照混有普通 shell、远程终端和已结束的终端 | 只列出本机有状态的 agent |
| 一 | 收到 `blocked` 事件 | 该行变为等你，数量加一 |
| 一 | 一个对话开始等用户，另一个得到答复 | 前者移到最上面并写出项目名，后者回到项目里 |
| 一 | 对话分别在主文件夹、子文件夹和两个 worktree 里 | 同在一个项目下，共用 worktree 的收成一行，点开后都在 |
| 一 | 26 个文件夹、60 个对话，3 个等你、2 个没完成、4 个可以看了、51 个进行中 | 角标 5，新结果 4。重放事件和重连后不变。打开一个结果后新结果剩 3，打开等你的不变，直到它报告新状态 |
| 一 | 只看一个项目 | 角标不变，写明其他项目还有几件 |
| 一 | 收起的项目里有对话开始等你，用户打开它，它继续工作 | 角标从 0 到 1 再到 0，没有打开别的终端，也没有送出输入 |
| 一 | 连接断开 | 角标显示未知，不显示「没有需要你处理的」 |
| 一 | 从终端用键盘、从已结束的对话回到收件箱 | 筛选保持不变 |
| 一 | 连接断开后恢复 | 列表重建，没有重复行 |
| 一 | 帧被拆成多段，或多帧一起到达 | 终端字节顺序和内容不变 |
| 一 | 程序发出终端查询 | 应答只走 AUTOMATIC_INPUT |
| 一 | 来回切换模式，终端有焦点时也用快捷键 | 各自回到原来的页面 |
| 一 | 收到心跳 | 连接和终端保持原样 |
| 一 | 粘贴多行 | 程序要求时带上粘贴标记，不会逐行执行 |
| 二 | 新建 Codex 对话 | 请求带有所选文件夹，没有跳过权限的参数 |
| 三 | 前台进程没有会话，有两个候选，或会话早于进程 | 只显示终端 |
| 三 | 会话文件末尾是半行 | 写完后显示，只出现一次 |
| 三 | 忙碌时发送，随后写成 `queued_command` | 从排队中变为送达，只有一条气泡 |
| 三 | 发送返回 `blocked`、超时或会话已更换 | 草稿还在，没有第二次发送调用 |

```bash
cargo fmt --all --check
nsh check
cargo clippy --workspace --all-targets -- -D warnings
cargo clippy --workspace --lib --target aarch64-apple-ios-sim -- -D warnings
cargo test --locked -p boki-app --test code_mode
cargo test --locked -p boki-app --test app --test design_system
```

### 真机检查

在 macOS 打包产物上，用临时文件夹里新开的对话检查：

1. 阶段一：触发权限询问并在终端批准。用中文输入法输入和粘贴，确认没有多余字符。
2. 阶段一：Boki、Alma 和 Herdr 同时打开一个终端，确认离开 Boki 后尺寸能恢复。
3. 阶段二：分别新建 Claude Code 和 Codex，确认能找到命令和登录状态。退出再打开 Boki。
4. 阶段三：执行 `/clear` 和 `/resume`，确认对话跟到新会话。在同一文件夹开两个 Codex，确认内容不串。
5. 阶段三：回答 Claude Code 的提问后立刻发送，确认「仍要发送」可用。
6. 阶段三：打开大于 50 MB 的对话，记录首屏时间和内存。
7. 阶段三：同一个 Codex 对话在 ChatGPT 中打开时发送。Alma 在这里把消息里的 `f`、`q` 当成了[快捷键](https://github.com/yetone/alma/blob/e88830a48d4f98e50a4a8af6ced610fe16eb09e2/postmortem/638-herdr-agent-message-routing.md)。如果 `hc` 没有把这个画面报告为 `blocked`，阶段三不得合并。

### 阶段一的检查结果

2026-12-30 用 gallery 连接隔离的 `hc` 0.1.23 和 Claude Code 2.1.358 检查，没有用打包产物。

| 项目 | 结果 |
| --- | --- |
| 触发权限询问，用方向键选择并回车 | 通过，选的是「No」 |
| 权限询问打开时切换对话、改尺寸、接上第二个查看者 | 没有被自动回答。Boki 只送出了用户的按键 |
| 第二个程序打开同一个终端再离开 | 尺寸恢复 |
| 直接送入中文、宽字符对齐 | 通过 |
| 浅色、深色、840 × 560、三种语言 | 通过 |
| 中文输入法组字 | 通过，由用户检查 |
| 用系统剪贴板粘贴 | 未检查，只有自动测试 |
| Alma 和 Herdr 同时打开 | 未检查，用脚本代替了第二个程序 |
| 真实的 Codex | 未检查 |
| DESIGN.md 里的动效清单 | 未逐项检查 |

## 风险与回退

| 风险 | 处理 |
| --- | --- |
| CLI 改了会话文件格式，或不再保留配对证据 | 自动只剩终端，不会串线。发版前用当时的 CLI 重跑检查 |
| `hc` 协议升级 | 代次不符就停用 Code 模式，其余功能不受影响 |
| 会话文件含敏感内容 | 只读、不落盘、不写日志、不发给手机 |

回退时撤销对应 PR。没有数据迁移，`hc` 里的对话不受影响。方案不需要新的密钥、账号或付费服务。

## 后续版本

| 方向 | 开始前要决定 |
| --- | --- |
| Chief 派工和结果回报 | 哪些 Bot 可以派工、允许在哪些文件夹运行、停下后由谁回报 |
| Git 改动、文件和 worktree | 只读查看，还是允许暂存和提交 |
| 多机器和手机 | 新的远程权限契约，修订 ADR-0003 |

派工可以参考 Alma 的任务跟踪，但不照搬它的自动代答。Alma 会让 Bot 替用户回答权限询问和普通问题。Boki 里，权限、凭据、发布和删除始终由用户决定，授权和回报走现有的协作账本。
