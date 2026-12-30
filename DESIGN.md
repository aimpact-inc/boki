# Boki 设计系统

桌面端与移动端共用这一套。底座是 NSH `0.11.1` 和 [`nsh-design`](https://github.com/aimpact-inc/nsh-design)（`Cargo.toml` 锁定 rev），Boki 自己的部分在 [`src/ui/`](src/ui)。

- 品牌素材：[`brand/boki/`](brand/boki/README.md)，字体：[`brand/fonts/`](brand/fonts)
- 色值：[`theme.json`](theme.json)，文案：[`locales/`](locales)
- 架构约束：[ADR-0001](docs/adr/0001-pure-rust-nsh-and-shell.md)、[ADR-0002](docs/adr/0002-client-identities-and-testing.md)、[ADR-0003](docs/adr/0003-mobile-remote-security-boundary.md)

## 1. 原则

1. **界面自己说话。** 一个控件只有图标、名称和状态。需要一段说明才看得懂，就改控件，不补说明。
2. **不说实现。** 端口、协议、摘要、锁、编号、里程碑都不上屏。用户看到的是“能不能用”和“下一步”。
3. **一屏一件主事。** 一个区域只有一个实心按钮。其余动作收进 ⋯ 菜单。
4. **区域靠留白和底色分开。** 设置里的一组行放在一张卡片里，细线只留在行与行之间，不贯穿窗口。其他有边框的都是自成一件的东西：二维码、登录、提问、右侧面板。
5. **表单用时才开。** 新增和修改都在弹窗里，页面上不常驻输入框。有两处例外：Bot 的资料在右侧面板里打开，改的时候看得到对话；「消息」页的字段直接排在卡片里，因为要对着别家的后台逐个抄，每一行写明去哪里找。
6. **状态是图形加文字。** 颜色只是重复它们，而且只给需要用户看见的状态。

## 2. 颜色

色值只写在 `theme.json`。代码里只用语义类，例如 `bg-card`、`text-muted-foreground`。

| 角色 | Token | 用在哪 |
| --- | --- | --- |
| 蜜橘 | `primary` | 主按钮、开关、进度条 |
| 深蜜橘 | `status-unread` | 未读的数字和圆点 |
| 焦糖 | `link` `ring` | 链接、焦点环 |
| 深棕 | `foreground` `primary-foreground` `status-unread-foreground` | 正文、蜜橘上的字和图标 |
| 面 | `background` `card` `muted` `accent` `sidebar` | 页面、卡片、助手气泡、悬停、侧栏 |
| 线 | `border` `input` `sidebar-border` | 分隔、输入框、侧栏边 |
| 气泡 | `bubble-user` | 用户自己的话 |
| 终端 | `terminal` `terminal-foreground` | 终端的底和字，两种主题下都是深色：程序启动时就选好了颜色，多半按深色底选 |
| 状态 | `status-*` `success` `warning` `destructive` | 见第 5 节 |

颜色取自波奇：毛色是蜜橘，眼睛是深棕，气泡是胸口的奶油色。以白为主：页面、卡片和面板是纯白，侧栏和悬停只带一点暖。蜜橘在白底上读不清，不当文字色，也不用来铺底。

正文与次要文字在它们出现的每个面上对比度不低于 4.5:1，焦点环和状态图形不低于 3:1。浅色和深色都由 `tests/design_system.rs` 检查。

圆角：`sm` 8、`md` 10（控件、菜单行）、`lg` 12（弹层、提示条）、`xl` 16（卡片、右侧面板）、`2xl` 20（气泡）、`3xl` 24（输入框）。

层次：页面是平的。输入框浮在对话上，用淡边框加一层散开的影子（`shade`）；菜单和弹窗用 `nsh-design` 自带的影子；其他东西没有影子。深色下影子看不出来，靠边框和 `card` 的底色分层。

## 3. 字体

| 用途 | 组件 | 大小 |
| --- | --- | --- |
| 页面标题 | `page_title` | 30，衬线（Source Serif 4 / Noto Serif SC） |
| 分组标题 | `heading` | 16，半粗 |
| 对话正文 | `READING` | 15，行距放宽 |
| 界面文字 | `label` `label_strong` | 14 |
| 状态、时间、数量 | `caption` | 12 |
| 地址、代码 | `mono` | 12，JetBrains Mono |

界面字体是 Geist 加系统中文黑体。简体和繁体各用各的中文字体，一个窗口里不混。衬线只出现在页面标题和欢迎语。

## 4. 组件

先用 `nsh-design`；通用而它没有的，加到上游；只跟 Boki 有关的，放在 `src/ui/`。页面只组合组件，不自己拼按钮、行和气泡。

| 要做什么 | 用什么 | 在哪 |
| --- | --- | --- |
| 侧栏、列表行、空状态的骨架 | `sidebar*` `item*` `empty*` | `nsh-design` |
| 设置页 | `page` → `section` → `rows` → `row` | `surface.rs` |
| 一行的图标、名称和说明 | `icon_tile` `row_text` | `surface.rs` |
| 一行会变的状态：在查、能用、要处理 | `row_state`，图形用 `StatusLook` 的 `BUSY` `GOOD` `ATTENTION`，没事时 `QUIET` 不画 | `surface.rs` `status.rs` |
| 一行里还有东西：服务器和它的工具 | `row_open` + `open_btn`，里面用 `inner_row`，说明用 `summary`，最多两行 | `surface.rs` `action.rs` |
| 名称、去哪里找、输入框排成一行 | `field_row` | `form.rs` |
| 空列表和它的下一步 | `empty`；整个面板都空时用 `empty_pane`，放在正中 | `surface.rs` |
| 页面顶栏：标题在左，动作在右，也是窗口的标题栏 | `bar` `bar_title` | `surface.rs` |
| 没有顶栏的页面和侧栏的顶端：可以拖动窗口，让开红绿灯 | `title_strip` | `surface.rs` |
| 右侧面板和它的顶栏 | `inset` `inset_bar` | `surface.rs` |
| Bot 的其他对话：主对话留在中间，这些在右侧面板里打开，有自己的输入框，返回就是列表 | `side_chat` `chats_pane` | `desktop/bots.rs` |
| Bot 的资料：人设、工具、记忆。开关即时生效，名称和人设改过才出现「保存」 | `profile::pane`，用 `Nav::open_profile` 打开 | `desktop/profile.rs` |
| 对话、话题、报告、首页的正文宽度 | `column` | `surface.rs` |
| 标签 | `badge_text` | `surface.rs` |
| 自成一件的东西（登录、配对码） | `panel` | `surface.rs` |
| 只有一件事的整页（首次启动、手机配对） | `centered_panel` | `surface.rs` |
| 需要先看到的事 | `notice`，最多带一个按钮 | `surface.rs` |
| 主按钮 / 次按钮 / 图标按钮 | `primary_btn` / `quiet_btn` / `icon_btn`，图标用次要文字色，打开时变深 | `action.rs` |
| 收起、打开左右两栏 | `sidebar_btn` 在顶栏最左，`panel_btn` 在最右，主页、频道、话题、对话都有 | `nav.rs` |
| 顶栏里打开某一种内容（报告、浏览器） | `pane_btn` | `action.rs` |
| 复制 | `copy_btn` `copy_icon` | `action.rs` |
| 从几个里选一个 | `pick_btn`（即选即用，另一项选择用 `Pick::More` 放进子菜单，一项里还分几种的用 `Pick::Kinds`，例如 Agent 和它的模型）`choice_input`（在表单里） | `action.rs` `form.rs` |
| 一行的其他动作 | `row_menu`，删除类排最后、标红 | `action.rs` |
| 输入框左下的「+」：文件、工具 | `plus_menu` | `action.rs` |
| 不能撤销的事 | `confirm`，系统原生对话框 | `action.rs` |
| 即开即关 | `toggle`；同一种排成一列时用 `toggle_named`，名称说清是哪一个 | `action.rs` |
| 新增、修改 | `form_dialog` + `form_field`；要等结果的用 `held_dialog` | `form.rs` |
| 时刻 | `time_input` | `form.rs` |
| 密钥、口令 | `secret_input`，提交前先清空 | `form.rs` |
| 选文件夹 | `folder_input` | `form.rs` |
| 侧栏里的去处和对话 | `nav_row` `nav_item` `search_row` `host_status` | `nav.rs` |
| 两行的列表：对话、话题、报告 | `line_row` `thread_line` | `nav.rs` |
| 代表好几个的一行，点开才逐个列出 | `line_fold`，里面放在 `collapsible` 里 | `nav.rs` |
| Bot 头像 | `face` 按 Bot ID 分配[贴纸头像](brand/bots/README.md)，侧栏 `bot_face` 按待办、未读、安静的优先级切换，减少动态效果时保留静态标记 | `nav.rs` |
| 手机底栏 | `tab_bar` | `nav.rs` |
| 输入框 | `composer`：上面是要带的文件，左下是「+」，右下是模型、麦克风和发送 | `chat.rs` |
| 对话 | `owner_bubble` `remark` `composer` `turn_progress` `chat_empty` | `chat.rs` |
| 机器人写的正文 | `prose`，滚动时复用同一行，只换文字 | `prose.rs` |
| 后端传来的话 | `say`，`said.*` 里有译文；时刻换成当地时间 | `i18n.rs` |
| 等用户决定 | `approval_card` | `chat.rs` |
| 配对码 | `qr_code` | `qr.rs` |
| 终端：程序自己的画面 | `terminal_screen` | `terminal.rs` |
| 等用户处理的数量：没有就不画，连不上、数不出来时是灰底的「?」 | `waiting_count` | `nav.rs` |
| Boki 和 Code 之间的切换，带等用户处理的数量 | `mode_switch`，在两种侧栏的顶端，设置里没有 | `desktop/code.rs` |
| Code 的收件箱：需要你处理、未完成、状态未知、新结果，进行中的收成一行 | `inbox`，没有选会话时的主页面，每行按一下就打开那个终端 | `desktop/code.rs` |
| 按项目筛选：「全部」加放得下的项目，其余在「+N」里搜索 | `project_filter`，在 Code 侧栏的收件箱下面，同时管侧栏和收件箱 | `desktop/code.rs` |
| 任务的版本：阶段、还缺什么、检查和它的输出、复核者和他们的意见、不再有效的结果 | `work::panel`，按钮只来自 `Verdict::steps`；复核和交付各有自己的文件 | `desktop/tasks/work.rs` `review.rs` `delivery.rs` |
| 验收和合入本地分支：会改什么、被什么挡住、结果和能做的事 | `delivery::facts`、`delivery::actions`：实心按钮只有一个，写明目标分支，内容只来自 Host 的 `Preview` | `desktop/tasks/delivery.rs` |
| 项目规则：检查、复核、有效期 | `rules::page`，从看板的项目行或任务里打开，返回到来处 | `desktop/tasks/rules.rs` |
| 看不到的项目里有事等你 | `mark`，琥珀叹号，跟在收起的项目、筛选项和「+N」后面 | `desktop/code.rs` |

## 5. 对话状态

`thread_look` 是唯一的对照表。

| 状态 | 图形 | 颜色 |
| --- | --- | --- |
| 空闲 | 没有，只显示最后一句 | |
| 排队 | 暂停 | 灰 |
| 进行中 | 转圈 | 灰 |
| 等你 | 叹号 | 琥珀 |
| 可以看了、完成 | 圆点、勾 | 绿 |
| 没完成 | 叉 | 红 |
| 停下 | 暂停 | 琥珀 |
| 离线 | 叉 | 灰 |

消息下面只写用户必须知道的：正在发、还在重试、没发出去。送达就什么都不写。

### 工具、应用和消息

连不上时，这一行说出原因，旁边只放一个能解决它的动作；其余在 ⋯ 里。

| 状态 | 图形 | 旁边的动作 |
| --- | --- | --- |
| 在查 | 转圈 | |
| 能用 | 工具页没有图形，写地址；应用页打勾 | 「N 个工具」展开 |
| 要登录或换令牌 | 叹号 | 自己加的「更换令牌」，应用带来的「登录」 |
| 连不上 | 叹号 | 「重试」 |

- 工具来自谁，就在谁那里断开：插件带来的去「插件」，应用带来的去「应用」。
- 始终允许的工具，服务器不在线时也能收回；「权限」页列出全部。

## 6. 动效与两种尺寸

- 悬停变色 100 ms，按下 150 ms 并轻微缩小。弹窗和菜单用 `nsh-design` 自带的进出场。
- 工具列表展开和收起由 `nsh-design` 的 `collapsible` 带动，箭头一起转；开关滑动；在查时转圈。标签页切换、行的状态变化直接换，不加动效。
- 系统要求减弱动效时全部静止，任务动效显示 `static.png`，场景贴纸显示同名 PNG。

| | 桌面 | 手机 |
| --- | --- | --- |
| 标题栏 | 系统标题栏隐藏，只有一条 56 pt 的顶栏，红绿灯在侧栏顶端；侧栏收起时顶栏让开红绿灯 | 系统的 |
| 骨架 | 侧栏 256 pt + 内容 + 右侧面板（其他对话、资料、报告、浏览器，一次一个，四周内缩 8 pt），最小窗口 840 × 560。不到 976 pt 时面板打开，侧栏让位 | 单列 + 底栏，进入对话后底栏让位 |
| 控件 | 32–36 pt | 触控区不小于 44 pt |
| 列表行 | 侧栏 32 pt，对话两行 | 64 pt |
| 次要动作 | ⋯ 菜单，图标按钮有名称 | ⋯ 菜单，没有悬停 |
| 范围 | 全部设置 | 对话、允许或拒绝、连接状态。没有“始终允许”、密钥和账号 |

宽度小于 768 pt 的窗口用手机布局。

### Code 模式的动效

| 变化 | 做法 | 减弱动效时 |
| --- | --- | --- |
| 切换 Boki 和 Code | 选中的底色滑过去，用 `tabs` 自带的 | 直接到位 |
| 悬停和按下会话 | 与其他 `line_row` 相同 | 只变色 |
| 状态改变 | 图形和文字一起换，进行中转圈 | 不转 |
| 项目、共用 worktree 的几个会话、收件箱里进行中的一组展开和收起 | `collapsible` 带动，箭头一起转 | 直接到位 |
| 换项目、在收件箱和终端之间切换 | 直接换，不加动效 | 相同 |
| 会话出现、消失或换位置 | 没有动效：列表由外部程序决定，动起来会让人点错 | 相同 |
| 终端内容 | 没有动效：每秒变化多次 | 相同 |
| 光标 | 有焦点时闪烁，用 `Terminal` 自带的 | 不闪 |
| 正在连接 | 转圈 | 静止 |

### 任务页和项目规则的动效

| 变化 | 做法 | 减弱动效时 |
| --- | --- | --- |
| 悬停和按下按钮 | 与其他按钮相同 | 只变色 |
| 检查从没跑、在跑到有结果 | 图形和文字一起换，在跑时转圈 | 不转 |
| 「运行检查」换成「停止检查」 | 直接换：两个是不同的动作，过渡会让人点错 | 相同 |
| 打开一项检查的输出 | `collapsible` 带动，箭头一起转；同时只开一项 | 直接到位 |
| 复核者排队、阅读、答复 | 图形和文字一起换，阅读时转圈 | 不转 |
| 「请求复核」换成「停止复核」 | 直接换，理由与检查相同 | 相同 |
| 打开一份答复 | 与检查的输出相同，和它共用「同时只开一项」 | 直接到位 |
| 「退回」对话框打开和关闭 | `dialog` 自带的，焦点进到对话框里，关闭后回到按钮 | 直接到位 |
| 退回后版本和检查消失、换任务、进出项目规则 | 直接换，不加动效 | 相同 |
| 添加、删除一项检查 | 没有动效：新的一项在最后，其余不动 | 相同 |
| 复核方式改变，出现「另一个模型」或理由 | 直接换 | 相同 |
| 保存中 | 顶端转圈，按钮停用 | 静止 |
| 正在合入，正在检查工作副本能否移除 | 行首图形转圈，有结果后图形和文字一起换 | 不转 |
| 「验收并合入」换成「合入」，合入后按钮消失 | 直接换：两个是不同的动作 | 相同 |
| 验收了但没有合入 | 顶端说明原因，留到下一次按下；下面换成现在的状态 | 相同 |
| 「不再核对」的确认 | `alert_dialog` 自带的，关闭后回到按钮 | 直接到位 |

正常的验收和合入没有确认框。会改动你的文件夹时，在按钮下面当场说明是哪个文件夹。

任务、检查、复核、合入或移除工作副本在进行时，页面每两秒看一次，没有变化就不重画，焦点和打开的输出都留着。「退回」的理由先填好必须修改的意见，用户写过的字不会被换掉。没有改过的意见不算用户的话，下一次执行会把它们当作复核者的意见收到。没有拖动，也没有声音。

终端有焦点时，`Tab` 和 `Esc` 归程序。`⌘⇧C` 切换模式，`⌘K` 打开搜索，都能只用键盘离开终端。搜索里有收件箱、项目和编码对话。Code 页面自己没有快捷键，所以不会抢走终端、输入框和输入法的按键。筛选项之间用方向键移动。

## 7. 柯基 4 态动效（`20 fps` 单调时钟）

统一规则：仅在默认 Boki 的对话顶栏展示（**`48–64` 逻辑像素**，`128 × 128` 透明画布，straight alpha），桌面端其他 Bot 的顶栏和右侧面板里的对话不播放，状态由图形和文字表达，前者带它自己的安静头像，侧栏与列表用同风格的头像；波奇采用白色贴纸边、蜜桃粉内耳和白鼻梁，保留原画朝向；装饰性动效对读屏隐藏逐帧变化（`accessibilityElementsHidden`），依赖邻近文字播报状态；单调时钟按 **`floor(elapsed_ms / 50)`** 计算帧号并跳过过期帧；离开界面或切换任务立即停播并释放计时器；**任何解码失败回退同目录 `static.png`**。

| 柯基状态 | 素材路径（相对 `brand/boki/`） | 精灵图网格 | 帧率 / 时长 / 模式 | 触发条件与精确约束 | Reduced Motion 回退 |
| --- | --- | --- | --- | --- | --- |
| **`idle`** | `product/idle/loop.webp` | `sprites/idle.png`（`9 × 9`） | `20 fps`（`50 ms`/帧），`80` 帧（`000–079`），`4000 ms`，**`loop`** | 已连接且无待办的欢迎页或空闲区；离线/错误/阻塞不得播放 | `product/idle/static.png`（帧 `000`），不起计时器 |
| **`working`** | `product/working/loop.webp` | `sprites/working.png`（`4 × 4`） | `20 fps`（`50 ms`/帧），`16` 帧（`000–015`），`800 ms`，**`loop`** | 当前打开任务进入 `working` 且真正开始执行；**明确排除 `waiting`**（排队/等委派不小跑） | `product/working/static.png`（帧 `000`），不起计时器 |
| **`needs-you`** | `product/needs-you/frames/{000}.png` | `sprites/needs-you.png`（`5 × 5`） | `20 fps`（`50 ms`/帧），`22` 帧（`000–021`），`1100 ms`，**`once-hold`（停在 `021`）** | `needs_you` 且原因仅限 `question` / `card` / `tool_approval`；**歪头只表示需主人决定，绝不默认授权**；`blocked`/`quota`/`failed` 不播放 | `product/needs-you/static.png`（帧 `021`），不起计时器 |
| **`ready-for-review`** | `product/ready-for-review/frames/{000}.png` | `sprites/ready-for-review.png`（`6 × 6`） | `20 fps`（`50 ms`/帧），`32` 帧（`000–031`），`1600 ms`，**`once-hold`（停在 `031`）** | **仅非 `main` 线程**进入 `ready_for_review` 且有新结果；按 **`(thread_id, review_seq)`** 去重防重渲重播；**播放结束严禁自动已读/验收/关闭任务**；`resolved` 不播放 | `product/ready-for-review/static.png`（帧 `031`），不起计时器 |

### 场景贴纸

默认 Boki 的空闲新对话在欢迎语上方显示回头摇尾的波奇，桌面宽 112 pt，手机宽 88 pt。点按后比心两秒，随后恢复摇尾。此时顶栏保留状态文字，隐藏重复的待机图。第一条消息出现时移除互动区。桌面「关于」页在没有更新任务时也能摸摸波奇。

桌面端其他 Bot 的空闲新对话在同一位置显示它自己的头像，不能点按。

配对、同步、查找记忆和空列表有各自的[场景贴纸](brand/boki/artwork/sticker/motions/README.md)。它们不取代状态文字、任务动效或 Bot 头像。

## 8. 提交前

- 文案三种语言都有，占位符一致；屏幕上没有写死的文字。
- 浅色、深色、840 × 560 和 390 × 844 都看过。`nsh run gallery` 用假数据显示每个画面：F2 换画面，F3 换深浅，F4 换语言，窗口拖窄就是手机。
- 只用键盘能走完；`Escape` 关弹窗；每个按钮、输入框和开关都有读屏名称。
- 图标只用 `nsh-design` 图标集里有的，缺的加到上游。
- 逐字输入（地址、代码、密钥）关闭自动纠正。
