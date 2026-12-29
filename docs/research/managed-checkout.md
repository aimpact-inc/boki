# 受管任务能否在指定工作副本里执行

**结论仅覆盖目录准入实验。** 锁定的 byok-rust `037fa70` 能在测试 Device 中实现目录绑定，无需修改 SDK。本实验没有接入 hc 和 GitHub，不能证明 [ADR-0007](../adr/0007-code-dependencies.md) 要求的受管执行链已经成立。Boki 在 Device 外面包两层：里层 `Admission` 把交给 `TaskAdmission` 的 `Place.home` 换成工作副本，外层 `Workspaces` 管副本的独占资格。M3 PR 1 存「话题 → 工作副本」登记和认领，PR 2 把两层包装接进 `start_embedded_device`。首个执行器用内建 Pi。只给话题线程开放，主线程不要绑定副本。

实验在 [tests/managed_checkout.rs](../../tests/managed_checkout.rs)，2026-12-30 在 macOS arm64 上跑。Host、Turns、`boki-worker` 和 `pi-runtime` 都是真的，模型是本地假服务，按消息里的清单调用工具。Boki 现在没有插入包装的位置，所以测试自己组装了 Device，顺序照 `start_embedded_device`，但只装了跑任务必需的部分。产品代码没有改动。

测试的 Device 与产品的差别：

- 没有 `agents::for_execution`、`with_consent` 和 `with_accounts`。Claude 那次运行因此跳过了启动会话时的订阅复查（`src/agents.rs:350`）。
- 没有 skills、插件、远程 MCP 和 `captures.attach`。
- 工具集只有一个占位的 `byok-desktop-widgets`，没有看板和日历工具。

下文的「实测」只到这个 Device 为止，Boki 真正的启动路径要在 PR 2 接好后再测。

## 两层包装怎么接

`InCheckout` 实现 `Admission`，照原样转发 `home_use`，在 `admit` 里换掉 `Place.home`。cwd、文件工具的可写根和 stdio MCP 的目录都从这个字段来（`byok-device/src/workspaces.rs:67`，`admission.rs:296`、`387`、`427`）。`AgentWorkspaces` 自己留着原来的 Place，记忆、状态、scratch 和会话登记继续跟 Bot home 走。

`Leased` 实现 `Workspaces`。`Admission` 收不到结束通知，资格只能在这一层释放。有三条规则：

- `release` 可能早于 `admit` 返回，也可能重复，没有准入成功的资格不能由它释放。
- `expect_release(soon = true)` 之后来的人要等，其他情况直接拒绝。取消的结果会先送到 Host，那时进程还活着。
- 其余方法全部转发，漏掉的会落到 trait 的默认实现，记忆证据会悄悄变空。

可信标识是 `offer.attempt`。`Views::locate(Known::Attempt)` 从它查到 Run 和话题（`byok-bot-collaboration/src/views.rs:383`），中间每一步都是 Host 自己写的行，消息正文不参与。

## 四个条件

| 条件 | 结果 | 证据 |
| --- | --- | --- |
| 1. 可信引用贯通，文字不能改根目录 | 通过 | 消息写明「你的副本是 B」，任务仍在 A 里跑。登记在测试里是内存表，没有测持久化的行 |
| 2. cwd、文件工具和恢复都在副本 | 通过，Diff 除外 | 相对路径读写、`pwd` 都在 A。主人全部批准，读写 B 和写 Bot home 仍被 `file_scope` 拒绝。第二轮记得第一轮，仍在 A。模型拿到的是 Bot home 的 `MEMORY.md`，scratch 用完即删，A 里没有多出 `.byok` |
| 3. 独占、取消和宿主被杀 | 通过，但脱离会话的进程除外，见下文 | 主线程先占住 A，之后才来的话题任务被拒。两个请求同时抢没有测，靠的是认领时的一把锁（代码）。取消主线程后故意拦住 Worker 的结束，下一个任务一直等，放行后才拿到资格，此时没有查到 cwd 是 A 的进程。宿主被 `SIGKILL` 且旧 Worker 还活着时，重新打开会先结束它，旧任务以 `daemon_interrupted` 收尾，没有自动重跑 |
| 4. 各执行器能力 | 已列表 | 见下文，只有 Pi 和 Claude 在副本里跑过 |

去掉目录替换，或者在取消结果送出时就释放资格，对应的测试都会失败。

会碰到的限制：

- **命令没有目录边界。** 批准一条 `cat <B 的路径>` 就能读到 B。目录边界只管文件工具，命令靠逐条审批。
- **主线程没有目录边界。** 它是写者，`place.reads` 为空，`TaskAdmission` 不给它设 `file_scope`（`admission.rs:387`）。
- **换副本不会自动换会话。** 把话题从 A 改到 B，下一轮在 B 里跑，却带着 A 的对话。登记应当不可改，或者把副本标识放进 `Place.tools_version` 让 Host 开新会话。后一种只读过代码。
- **拒绝原因到不了用户。** 话题只显示「Boki couldn’t take this on.」，而且不重试。主线程被拒会按 5 分钟、15 分钟重试。PR 1 应在创建 Run 之前查占用，Device 上的资格作最后一道检查。
- **进程可能比资格活得久。** SDK 只保证结束它看到过、或仍连在进程树上的进程。在 macOS 上，离开原会话的进程可能漏掉。宿主被 `SIGKILL` 后，恢复只认得死前写下的记录，也可能漏（`byok-platform/src/process_tree.rs` 开头的说明）。复核时复现了正常结束的情况：任务命令两次 fork 加 `setsid`，8 轮之后还有 2 个进程的 cwd 在 A，后面的任务照样拿到了 A。这些进程有没有继续写，以及取消和宿主被杀时会怎样，都没有测。
- **资格放内存只管得住 SDK 能结束的进程，而且只在一个 Device 目录内有效。** `DeviceRoot::recover` 先结束它认得的遗留进程，之后才能准入。两个不同数据目录的 Boki 指向同一副本时互相看不见，要靠 PR 1 的登记处理。

PR 1 在发放资格之前，应当查一遍 cwd 在副本或其子目录里的进程。查到就拒绝，并把进程显示给用户，由用户决定怎么处理。查询失败也要拒绝。这个检查仍会漏掉四种情况：已经换到别处、只用绝对路径或已打开的文件写入的进程，其他用户的进程，查完之后才进来的进程，以及交给 launchd、docker 这类系统服务的工作。用户自己在副本里开的终端也会被查到。

仍按 Bot home 算路径的地方：

- 附件存在 home 的 `files/` 下，给模型的是相对路径（`src/bridge.rs` 的 `keep_files`），在副本里找不到。PR 2 要改成绝对路径，Pi 可以读 home。这一条来自代码。
- 记忆留在 home，符合预期。`board.captures` 按 Attempt 记录工具结果，与目录无关。
- Boki 目前没有给受管任务读 Diff 的代码。PR 3 要从登记取目录。

## 外部评审的三点建议

| 建议 | 判断 |
| --- | --- |
| 加 `Place.work_dir: Option<PathBuf>` | 不需要。现有 `Admission` 已经能分开目录和 home |
| 并行任务以 `is_reader: true` 取记忆 | 不需要。话题线程本来就是读者（`store.rs:1743`），测试里 `place.reads` 有值。在 Device 上强行改主线程也没有好处，见下文 |
| 提高写死的 `DeviceLimit(2)` | 方向对，位置不对。2 是 Boki 自己写的（`src/bridge.rs:1442`），SDK 接受更大的值 |

强行改主线程试了三种顺序，各两轮，都是临时代码，没有提交：

| 第一轮 → 第二轮 | 第二轮的会话 |
| --- | --- |
| 读者 → 读者 | 接上了，仍在第一轮的 `.byok/runs/…` 里 |
| 读者 → 写者 | 找不到，重开 |
| 写者 → 读者 | 找不到，重开 |

丢会话只发生在读者和写者混用时。每次都改成读者，会话能续上，但主线程的 cwd 不再是 home，记忆权限仍是读写。

同一个 Bot 的主线程和一个任务可以同时在两个副本里跑。第二个任务要等，不论属于同一个 Bot 还是另一个 Bot，因为上限 2 里有 1 个位置留给主线程（`rules/slots.rs:15`、`98`）。临时改成 4 跑过一次，同一个 Bot 的第二个任务就不再等待，这次改动没有提交。另一个 Bot 的任务在 4 之下没有测到，按 `slots.rs` 也会放行。再往上的限制是每个 Bot 8 个话题线程（`slots.rs:13`）和每个 home 8 个读者（`home.rs:59`）。

文件夹提案写「Bot 的回合預設是寫者」，所以拿不到 `file_scope`。这只对主线程成立。

## 执行器能力

「实测」是这次在副本里跑过，「提案」是 2026-12-29 文件夹提案里的结论（那份文档不在仓库里），「代码」只读过 `037fa70`。所有执行器的 cwd 都来自同一个字段（代码）。

| 执行器 | 副本目录 | 文件权限 | 只读 | 恢复 |
| --- | --- | --- | --- | --- |
| 内建 Pi | 实测可用 | 文件工具限定在副本，home 只读（实测）。命令逐条审批，没有边界（实测） | 支持（代码） | 实测可用。不检查目录是否变过 |
| Claude Code 2.1.358 | 实测可用 | `acceptEdits`，写文件直接通过，要审批的命令被自动拒绝（运行记录里看到一次，测试没有断言）。未授权读写被挡（提案） | 守得住（提案） | 支持（代码），副本里没测 |
| Codex 0.180.0 | 代码。会在副本里临时放 `.agents/skills/byok-*`，宿主被杀时可能留下 | 沙箱挡写不挡读（提案）。它按用户的配置跑，配置成 `danger-full-access` 就没有沙箱（提案） | 守得住（提案） | 支持（代码） |
| Grok 1.0.122 | 代码 | Worker 自动答复：副本内的文件可写，用户规则没放行的命令和其他写入一律拒绝，不会问到 Boki 的 Host（代码） | 不支持（代码） | 支持（代码） |
| OpenCode 2.6.7 | 代码 | 没有沙箱（提案），只能在不审批时用（代码） | 不支持（代码） | 支持（代码） |
| agy 1.6.5 | 代码。副本里有带 hooks 或插件的 `.agents` 等目录时拒绝启动 | 没有沙箱，读写都挡不住（提案），只能在不审批时用（代码） | 不支持（代码） | 支持（代码） |
| dsh、Hermes、omp | 代码。同样检查 `.agents` 等目录 | 没有沙箱（提案） | 不支持（代码） | 不支持（代码） |

Claude 另有两点，来自唯一一次真实运行。测试只断言了副本里的 `CLAUDE.md` 没有生效，其余是从运行记录里读到的：

- 副本里的 `CLAUDE.md` 没有生效，用户自己的 `CLAUDE.md`、hooks 和 MCP 连接器都加载了。项目规则要由 Boki 放进任务说明。
- 它的自动记忆按主仓库存放，不按副本。同一仓库的任务会共用一份，也会和用户自己开的 Claude 共用。程序里有 `CLAUDE_CODE_DISABLE_AUTO_MEMORY`，效果没有测。

目录和文件夹提案是两件事：副本是 cwd，文件夹是 cwd 以外的根，两边可以分开做。worktree 的 `.git` 只是一个文件，提交会写进主仓库的 `.git/worktrees`。提案测到 Claude 和 Codex 都写不了 `.git`，所以提交应由 Boki 来做。

## 没有验证的部分

- 除 Pi 和 Claude 外，没有执行器在副本里跑过。Claude 只跑了一轮，没有测恢复、取消和宿主被杀。
- 没有测 Worker 结束不了的情况（`close` 返回 `StillRunning`，接着是 `expect_release(false)`）。按代码，内核会反复发出 `StopWorker`（`byok-kernel/src/device.rs:580`），哪次 `close` 成功就释放资格，这期间后来的请求直接被拒。只有 `stuck` 会一直占到 Device 重启：执行中 panic，或者启动失败又无法证明进程已结束（`byok-device/src/executions.rs:828`、`1836`）。PR 1 要把这种状态显示出来。
- 「副本里没有进程」是用 `lsof` 查 cwd 正好等于副本根目录的进程，在子目录里或换到别处的都查不到。
- 没有测 Linux 和 Windows。Windows 不编译这组测试。
- 没有测 stdio MCP 的目录、Pi 子任务和 Diff。
- 没有测持久化登记、换副本时用 `tools_version` 开新会话，以及两个 Boki 实例争用同一副本。

## 重跑

```sh
cargo build --locked -p boki-worker
cargo test --locked --test managed_checkout

# 会用掉一次很短的订阅额度，并在 ~/.claude/projects 留下记录
BOKI_TEST_CLAUDE=/path/to/claude cargo test --locked --test managed_checkout -- --ignored
```

另外需要 `lsof` 和锁定版本的 `pi-runtime`，与 `tests/e2e_bridge.rs` 相同。
