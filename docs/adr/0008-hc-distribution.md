# ADR-0008：hc 随 Boki 一起安装，已有的 hc 不动

- **状态**：已采纳（2026-12-30）
- **关联文档**：[ADR-0005](0005-code-mode-boundary.md)、[ADR-0007](0007-code-dependencies.md)、[DESIGN.md](../../DESIGN.md)
- **实现位置**：`scripts/hc-manifest.json`、`scripts/package-macos.sh`、`src/code/install.rs`、`src/desktop/terminals.rs`，只在 macOS 编译。第 9 条的 socket 在 `src/tasks/deps.rs`

## 背景

Code 模式的终端由 herdr-core（`hc`）运行。让用户自己先装好它，多数人到不了第一个终端。`hc` 是 Herdr 的开源程序（Apache-2.0），有自己的安装方式、更新方式和用户，不能当成 Boki 的内部文件处理。

## 决定

1. **随包携带一个固定版本。** 版本、地址和 SHA-256 写在 `scripts/hc-manifest.json`。`Herdr Core.app` 原样放进 `Boki.app/Contents/Helpers`，保留 Herdr 的签名和公证，不重签。许可文本放在 `Contents/Resources/licenses/herdr-core`。打包前、签名后和回读归档时各核对一次签名者。
2. **第一次启动装一次。** 打包的 Boki 首次启动时，电脑上没有 `hc` 就在后台装上并启动，不挡住 Boki 的启动，失败也不影响。做过的标记是数据目录里的空文件 `hc-offered`。读不到登录 shell 的环境时（超过 5 秒，或 shell 是 nu、tcsh 等），Boki 不知道用户有没有把 `hc` 装在别处，所以不自动安装，也不留标记，以后能读到时再装。用户自己按过「安装」就留下标记。用户以后删掉 `hc`，Boki 不会自动装回，设置 › 通用里可以一键安装。
3. **已有的 `hc` 一律不动。** 不替换、不降级、不更新、不重启、不停止，不论它来自哪里。查找的位置有：`~/.local/bin`、`~/.nix-profile/bin`、`~/.local/share/mise/shims`、`~/.cargo/bin`、`~/bin`，Homebrew、MacPorts、`/usr/local` 和 Nix 的目录，Boki 和登录 shell 的 `PATH` 与 `HC_INSTALL_DIR`，`~/.local/share/herdr-core`，还有正在应答的 socket。运行安装程序前再查一次文件。链接指向的程序不在时（例如磁盘没有接上）也算已有，只说明是哪个链接，不覆盖它。名叫 `hc` 而不指向 `herdr-core` 的程序属于别人，既不算数，也不运行它。
4. **只装自带的那一份。** 运行它之前核对签名：标识 `dev.herdr.core`，团队 `2W9652Q7QR`。不联网，不用 sudo，不经过 shell。安装由 `hc` 自己的 `--hc-install-bundle` 完成，位置与官方安装相同。没有自带副本的构建（`nsh run`）只说明情况，没有安装按钮，也不留标记。
5. **启动时用登录 shell 的环境。** 从 Finder 打开的程序没有用户的 `PATH`，`hc server start` 会照搬这个环境，终端里就找不到 `claude` 和 `codex`。所以用 `hc server status` 启动：没有 core 时，`hc` 按登录 shell 的环境启动一个，已有的 core 只会应答。这个行为从 0.1.23 开始，更早的 `hc` 会照搬 Boki 的环境，只有 `PATH` 是对的。它不读 `.zshrc`，因此 Boki 另取交互式登录 shell 的 `PATH` 传给它，`hc` 把多出的目录接在后面。`HC_SOCKET`、`HC_SESSION`、`XDG_STATE_HOME`、`XDG_CONFIG_HOME` 和 `XDG_RUNTIME_DIR` 也用登录 shell 的值，查找和启动都一样，这样不会在用户的 core 旁边再启动一个。`hc` 配置文件里的 `socket` 从运行中的 core 写下的 `core.lock` 得知；启动 Boki 时没有 core 在运行，就要在按「启动」后重新启动 Boki 才能连上。读不到登录 shell 时只能用 Boki 自己的环境：如果用户只在 shell 里改了 `XDG_STATE_HOME`，Boki 看不到那个 core，按「启动」或「安装」会多出一个。
6. **装了但没在运行时，由用户按「启动」。** 例如重启电脑以后。Boki 不自动启动它，因为用户可能是有意停掉的。
7. **更新归 `hc`。** 用户用 `hc update` 或原来的包管理器更新。协议代次不符或缺少能力时，设置页和 Code 说明版本不能用，Boki 不代为更新。由 Homebrew、Nix 或 mise 安装的，提示用对应的包管理器。升级随包版本只影响还没有 `hc` 的电脑。
8. **其他机器的连接归 `hc`。** 登录、配对、网络和中转都用 `hc` 的功能，Boki 不另做一套，也不保存凭据。以后显示其他机器时，用 `hello` 返回的 core 永久 ID 辨认，不用名称或地址。Code 是否可用只看本机的 core，一台远程机器连不上，只影响那台机器上的内容。
9. **Boki 每次运行只用一个 socket。** 启动时先看 Boki 自己的环境，没有 core 应答再看登录 shell 和 `core.lock`，定下 socket 以后 Code 才列出对话，直到 Boki 退出都不换。定下的 socket 只说一次（`CoreSocket`），会话列表、打开终端和 Host 的依赖检查读的都是它，项目登记、任务命令、受管 Worker 的启动和审批再从依赖检查得到它，没有第二处自己去找。定下之前，Host 报告「正在检查」，不报告「没有安装」。先定 socket，再找程序，两步各最多 10 秒：文件夹在连不上的网络磁盘上时，查找不会结束。第一步没有结果就用 Boki 自己的环境定下 socket，第二步没有结果就当作不知道有没有安装，不自动安装，用户可以重试。Host 和普通对话不等它。安装或启动成功后，Host 在同一个 socket 上继续，不用重新启动 Boki。设了 `BOKI_HC_SOCKET` 的 headless 运行直接用那一个。受管任务记下启动它的 core ID 和 socket，核对、停止和离线恢复只找那一个，换了 core 就拒绝，不会改到新定下的 core 上。打开终端时先核对 core ID，不是列出会话的那一个就不发请求。会话靠地址辨认，而每个 core 都从 `t1` 编起，换了 socket，用户的输入就可能进到另一个 core 的终端。之后若发现另一个 core 在运行，设置页和 Code 只提示重新启动 Boki 后使用它。安装或启动时，也用已经定下的环境。

ADR-0005 和 ADR-0007 允许缺少 `hc` 时隐藏 Code。安装的 Boki 不隐藏它：缺少、没有运行或版本不能用时，Code 页直接给出安装、启动或该做什么，与设置页用同样的说明和按钮。`hc` 能用以后就能查看和答复本机对话，任务还要 GitHub 就绪，在那之前看板显示 GitHub 缺什么。设置页的「运行中」只说 `hc`，不表示任务可用。

## 没有选

- **首次使用时下载。** 不增加包的大小，但没有网络时装不上，还要多信任一个下载过程。
- **只在 Boki 里运行，不装到用户目录。** Boki 更新时会替换正在运行的程序，用户在自己的终端里也用不到 `hc`。
- **改用 Boki 的签名。** 会失去 Herdr 的公证，`hc` 的更新和系统权限都按原签名辨认它。

## 后果

- 下载约大 3 MB，安装后约大 8 MB。发布里多了一个第三方程序，它的安全修复要靠 `hc update`，或等我们升级随包版本。
- 升级随包版本时改 `scripts/hc-manifest.json`，然后在临时目录里跑一遍安装，见下。
- 卸载 Boki 不会带走 `hc`：`~/.local/share/herdr-core`、`~/.local/bin` 里的 `hc` 和 `herdr-core`、`~/.local/state/herdr-core` 都会留下，正在运行的终端继续运行。要删除时先运行 `hc server stop`。
- 系统询问权限时显示的是「Herdr Core」，不是 Boki。
- `docs/code-mode.md` 规定界面不出现 `hc`。设置 › 通用的这一行是例外：用户要知道装了什么、什么版本、用哪条命令更新。Code 页叫它编码终端，只在要运行的命令和链接的路径里出现。

## 核对随包的 hc

自动测试只用假程序。真实安装写入 `$HOME`，所以只手动运行，路径要短，因为 socket 路径有长度限制：

```bash
t=/tmp/boki-hc && mkdir -p $t/state
cargo test --locked -p boki-app --test code_mode --no-run   # 记下测试程序的路径
env -i USER="$USER" LOGNAME="$USER" HOME=$t XDG_STATE_HOME=$t/state PATH=/usr/bin:/bin \
  BOKI_HC_APP="<Boki.app>/Contents/Helpers/Herdr Core.app" <测试程序> --ignored
env -i HOME=$t XDG_STATE_HOME=$t/state $t/.local/bin/hc server stop
# 安装会向系统登记这份副本，删除前先注销
/System/Library/Frameworks/CoreServices.framework/Frameworks/LaunchServices.framework/Support/lsregister \
  -u "/private$t/.local/share/herdr-core/active/Herdr Core.app"
rm -rf $t
```
