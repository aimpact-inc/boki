# Boki 设计系统（`DESIGN.md`）

本文件定义 Boki（波奇）桌面端与移动端的唯一设计系统规范，基于纯 Rust NSH **`0.11.0`** 与精确 git rev 锁定的 **`nsh-design` `0.6.0`**（commit `22dcaf0445b73869fd0e636e1b1347ce28493636`，canonical Apache-2.0），遵循 `nsh-design-guides` 规范。

- **UI 资产来源**：[`brand/boki/`](brand/boki/README.md)（`manifest.json` v0.1）
- **架构约束**：[ADR-0001](docs/adr/0001-pure-rust-nsh-and-shell.md)、[ADR-0002](docs/adr/0002-client-identities-and-testing.md)、[ADR-0003](docs/adr/0003-mobile-remote-security-boundary.md)

---

## 1. 设计原则与界面克制

1. **控件不言自明**：一个控件只保留图标、名称和状态；不用冗余说明行堆砌解释。需要一段文字才能理解的操作，应重新设计控件而非补说明。
2. **不擅自叠加确认层**：只为真正高影响或外部副作用操作提供审批卡，不随意加二次弹窗。
3. **语义色配文字与符号**：任何状态（运行中、等待你、待查看、已阻塞、错误、离线）都必须同时提供文字标签和可辨识符号，绝不单靠颜色传递语义。
4. **产品级 UI 与业务层隔离**：页面只组合 Boki `ui` 层 / `nsh-design` 导出控件（`Button`、`IconButton`、`Input`、`Textarea`、`Field`、`Switch`、`Checkbox`、`Select`、`Tabs`、`Card`、`Dialog`、`AlertDialog`、`Sheet`、`Popover`、`DropdownMenu`、`Tooltip`、`Badge`、`Spinner`、`Skeleton`、`Toaster`、`Icon`）与基础布局原语（`View`、`Text`、`Scroll`、`List`）。页面严禁直接拼装裸 `nsh/base` 控件或手写视觉字面量。

---

## 2. 语义 Theme Token 规则（严禁在展示层写原始色值）

- **唯一色值定义处**：全部原始 hex、RGB/RGBA、HSL/HSLA 值只允许出现在唯一品牌主题定义模块中（通过 `setTheme(designTheme("soft", BOKI_BRAND_TOKENS))` 一次性注入，`nsh-design/themes` 负责浅/深双色合并）。
- **展示层强制引用 token**：组件、页面、弹层、边框、交互态一律使用语义 token（`theme()` / Tailwind 语义类如 `bg-background`、`text-foreground`、`border-border`、`text-link`、`bg-warning/15`）。禁止在页面与业务组件出现原始 hex/RGBA、`bg-zinc-*` / `bg-blue-*` 等色板类，或 `p-[13px]` / `text-[15px]` 等任意字号/间距字面量。
- **主次配色角色（继承 `desktop-bot-app` 与 `mobile-remote-app` 单一品牌板）**：
  - **墨色行动（`primary`）**：浅色 `#1a1a19` / 白字；深色 `#f4f4f2` / 深字 `#141413`。用于主按钮、开关开启态、复选框与选中标签。
  - **陶土标记（`link` / `ring` / `progress` / `status-unread` / `brand-text`）**：浅色 `#b5532f`；深色 `#d97757`。用于链接、焦点环、进度、未读标记与高亮提示。
  - **中性表面阶梯**：浅色 `background`/`card`/`popover` 为 `#ffffff`、`sidebar` 为 `#f7f7f6`、`secondary`/`muted` 为 `#f1f1ef`、`accent` 为 `#e8e8e5`、`border` 为 `#e2e2df`、`input` 为 `#d4d4d0`、`muted-foreground` 为 `#5c5c58`；深色 `background` 为 `#0e0e0e`、`card`/`popover` 为 `#1a1a19`、`secondary`/`muted` 为 `#232322`、`accent` 为 `#2e2e2c`、`border` 为 `#3a3a37`、`input` 为 `#474744`、`muted-foreground` 为 `#b4b4b0`。
  - **状态与气泡语义 token**：`destructive`（浅 `#ce2c31` / 深 `#ec5d5e`）、`success`（浅 `#22712f` / 深 `#71d083`）、`warning`（浅 `#975700` / 深 `#ffca16`）、`status-review`（浅 `#2a7e3b` / 深 `#71d083`）、`status-attention`（浅 `#ab6400` / 深 `#ffca16`）、`status-working` / `status-idle`（`var(--muted-foreground)`）、`bubble-user`（浅 `#f8ece6` / 深 `#2c1f19`）。
- **圆角 token**：基准 `--radius: 0.625rem`；`rounded-sm` `6`、`rounded-md` `8`（控件/菜单行/tab）、`rounded-lg` `10`（弹层/popover）、`rounded-xl` `14`（卡片/分组）、`rounded-2xl`（输入框/消息气泡）、`rounded-full`（开关/徽章/头像/发送按钮）。
- **对比度门禁（Track A 自动校验）**：浅/深双外观下正文、`muted-foreground`、`link`、`success`、`warning`、`destructive`（含 `/15` 徽章底）均须达到 WCAG **`>= 4.5:1`**；焦点环与非文本标记达到 **`>= 3:1`**。
- **外观模式**：默认跟随系统（`system`），通过统一的 `setColorScheme` 切换 `light` / `dark`。

---

## 3. 排版、图标与 Windows CJK 不变量

- **界面字体栈**（窗口根视图按界面语言一次性挂载并全局继承，覆盖 `Input`、`Textarea` 与正文，杜绝 Windows `"Segoe UI"` 中文豆腐块 `□□□□` 与简繁混排）：
  - 简体（`ui-hans`）：`Geist, PingFang SC, Microsoft YaHei UI, Noto Sans CJK SC, system-ui, sans-serif`
  - 繁体（`ui-hant`）：`Geist, PingFang TC, Microsoft JhengHei UI, Noto Sans CJK TC, system-ui, sans-serif`
- **等宽字体**：`JetBrains Mono, SF Mono, Menlo, Consolas, monospace`，仅用于标识符、方法名、快捷键 `Kbd` 与 `tabular-nums` 对齐数值。
- **NSH 0.11.0 输入不变量**：所有需逐字保留的输入（URL、主机名、技能 id、工具名、登录码、模型路由字段）显式设置 `autoCorrect={false}`；密码字段使用 `masked`，提交前清空 UI 受控状态，不在日志或错误提示中回显。
- **图标**：统一使用 `nsh-design/icons` 内置 Lucide 矢量 `Icon`，按文字前景色着色，不使用模糊的文本 emoji 充当设置/导航图标。

---

## 4. Desktop vs Mobile 目标适配矩阵

共享同一套语义 token、组件名、状态机与无障碍语义，**按平台家族调整密度、导航与交互，不把桌面 UI 缩小塞给手机**：

| 维度 | Desktop（macOS / Windows / Linux） | Mobile（iOS / Android） |
| --- | --- | --- |
| 最小视口 / 布局骨架 | 最小基线 **`840 × 560 pt`**：紧凑侧栏（默认 `240 pt`，可拖 `200–400 pt`）+ 会话工作台（最小 `400 pt`，吞吐富余宽度）+ 检查器（默认 `360 pt`，可拖 `320–960 pt`，窗口 `< 1100 pt` 自动折叠） | 单列全宽内容 + 安全区（刘海/Home Indicator 避让）；底部 **`TabBar`**（`Asks` 带待批角标 / `Bots` / `Host`）；每 Tab 独立 **`NavStack`** 支持原生返回与侧滑返回；列表支持下拉刷新 |
| 控件高度与间距 | 紧凑工作台密度：`Button` `xs 24 / sm 32 / default 36 / lg 40 pt`，`Input` / `Select` `36 pt`（`sm 32 pt`），列表行 `28–36 pt`，页面内边距 `p-6`，卡片内边距 `p-4` | **触控热区硬下限：iOS `44 × 44 pt` / Android `48 × 48 dp`**（绘制尺寸较小时以 `hitSlop` 补齐）；列表行 `44–56 pt`；使用 `<Switch size="lg">` |
| 字号与图标 | 正文/控件 `14 pt`（`text-sm`），角标/辅助 `12 pt`（`text-xs`），图标 `16 pt`（`size-4`） | 正文至少 **`16 pt`**，辅助说明 `13–14 pt`，图标 `20–24 pt` |
| 指针 / 键盘 / 触控 | 指针悬停态、可见焦点环（`3 px ring/50`）、`Escape` 关闭弹层、快捷键、右键菜单、仅图标按钮挂 `Tooltip`；普通按钮保持默认光标，链接用指针光标 | **无 hover、无 tooltip、无纯指针操作**；菜单、选择器与次级面板一律呈现为 **`Sheet`** 或独立栈页；长按/滑动提供等价可见按钮 |
| 能力与信息范围 | 完整工作台：多账号（M4-13）、Providers、Skills、Plugins、MCP（含桌面独占 `RemoteApprover::AlwaysAllow`）、更新、远程配对与撤销 | 仅限 `PHONE_REMOTE_METHODS` 13 方法：待办审批/提问/确认卡（`Asks`）、Bot 线程对话与只读报告摘要（`Bots`）、连接状态/重连/解绑（`Host`） |

---

## 5. Motion Tokens 与刷新率政策

对齐 `nsh-design/src/motion.ts:5-16` 与 `nsh-design-guides` 的动效分级，**严禁在任何契约或组件里硬编码 `120Hz`**：

| Token | 典型值 | 缓动曲线 | 用途 |
| --- | --- | --- | --- |
| `instant` | `100–120 ms`（`duration-100`） | `ease-out` | hover 底色冲洗、边框/文字颜色变化 |
| `fast` | `150–180 ms`（`duration-150`） | `ease-out` / `ease-in` / soft settle `cubic-bezier(0.22, 1, 0.36, 1)` | 按钮按压缩放（`0.97`，图标按钮 `0.95`）、弹层退场、复制确认 |
| `base` | `200–240 ms`（`duration-200`） | `ease-in-out` / `ease-out` | `Switch` 滑块位移、选区滑条、图标互换、侧栏收起展开 |
| `slow` | `300–360 ms`（`duration-300`） | `ease-out` | `Dialog` / `Sheet` 进场、`Popover` 生长入场、新消息上移淡入 |
| `slower` | `500 ms` | `ease-out` | 首屏列表波浪进场（每项延迟 `50 ms`，最多前 10–12 项封顶） |
| 距离 / 缩放 | `4 / 8 / 16 pt`；press `0.95–0.97`；enter `0.95–0.97` | — | 仅动画化 `opacity` 与 `transform`，避免频繁触发布局重算 |
| **Reduced motion** | `motion-reduce:*` / `reduceMotion()` | 无过渡（瞬时） | 所有过渡/缩放/波浪关闭，`dialogAnimation()` 返回 `"none"`，柯基动效锁定 `static.png` |

---

## 6. Motion Inventory（完整清单，编码前定义、完成后逐项验证）

### 6.1 控件状态（Controls）

| 控件 / 状态变化 | 使用工具与 Token | 方向 / 细节 | Reduced Motion 行为 |
| --- | --- | --- | --- |
| `Button` hover | 过渡 `instant`（`duration-100 ease-out`） | 半透明底色冲洗，不改变控件尺寸或挤动邻居 | 瞬时切换状态底色，无过渡 |
| `Button` press | 过渡 `fast`（`duration-150` soft settle） | `active:scale-[0.97]` 并加深底色；桌面与移动均由组件自带 | `scale-100`，仅静态颜色变化 |
| `IconButton` press | 过渡 `fast`（`duration-150` soft settle） | `active:scale-[0.95]` | `scale-100`，无过渡 |
| `Button` loading | `Spinner` + disabled | 保持原按钮宽度避免布局抖动，文字与禁用语义清晰 | `Spinner` 静止，保留 busy 与文字状态 |
| `Switch` 开关切换 | `transition-transform` `base`（`duration-200 ease-in-out`） | 滑块水平位移至终点（移动端 `size="lg"`） | 瞬时跳至终点位置 |
| `Checkbox` / `Radio` 勾选 | 过渡 `fast`（`duration-150 ease-out`） | 勾号/圆点淡入缩放 | 瞬时显示选中态 |
| `Input` / `Textarea` focus & invalid | 过渡 `instant`（`duration-100 ease-out`） | 边框与 `ring/50` 焦点环淡入；校验错误就地以 `role="alert"` 呈现不跳动 | 瞬时显隐焦点环与错误边框 |
| `CopyButton` / 发送 ↔ 停止图标互换 | 图标 swap，`base`（`duration-200 ease-in-out`） | 旧图标缩小淡出，新图标放大淡入 | 瞬时替换图标，保留文字/读屏标签 |
| 列表行 / `Item` hover & selected | 过渡 `instant`（`duration-100 ease-out`） | 底色冲洗；卡片本身不抬升、不缩放 | 瞬时切换选中/悬停底色 |
| 状态徽章 / 待批计数 `Badge` 更新 | 文本淡入微移（`4 pt`，`fast`） | 高频连续更新（如 token 统计）设为**无动效**防抖动 | 瞬时更新文本与数值 |

### 6.2 页面、导航与弹层转场（Screens & Overlays）

| 界面 / 状态变化 | 使用工具与 Token | 方向 / 细节 | Reduced Motion 行为 |
| --- | --- | --- | --- |
| 话题负责人模型与推理强度 | NSH DropdownMenuSub 与 DropdownMenuItem | 在现有模型菜单里选择模型，切换仅对之后匹配的汇总任务生效 | 使用现有菜单的减少动态效果设置 |
| 聊天行复用与协作模型 | NSH List、DropdownMenu、CopyButton | 消息滚动时复用稳定结构，复制反馈跟随原消息。切换协作模型只在随后匹配的任务生效 | 不增加转场 |
| 动态报告的布局、分块编辑、筛选与重试 | gen-ui-nsh Surface、NSH DropdownMenu 与 RichEditor | 切换布局和刷新数据时原位替换内容，读者选择保留在当前报告中 | 不对容器大小或数据变化做动画 |
| 报告详情、编辑和数据预览 | NSH ResizablePanel、Tabs、RichEditor 与 Dialog | 报告卡片在当前对话右侧打开，切换页签保留草稿和筛选。保存状态就地更新，文件关联与冲突使用确认弹窗 | 遵循系统减少动态效果，不对重排和同步进度做动画 |
| 保存答复、附件与覆盖确认 | 沿用 NSH Dialog 与系统文件选择器 | 选择文件后只更新当前对话框，核对版本期间禁用提交，关闭后丢弃预览 | 跟随系统和 Dialog 的减少动效设置 |
| 桌面侧栏折叠 / 检查器显隐 | `LayoutAnimation` `base`（`duration-200`） | 仅响应用户主动切换或断点折叠，**不绑定连续拖拽 resize**（拖拽 1:1 跟随指针） | 瞬时展开/收起 |
| 桌面 Tabs / 侧栏当前会话指示器 | 单一共享背景 `timing` `base`（`ease-in-out`） | 单一选区平滑滑动至选中项，而非每行独立闪烁 | 瞬时移动至目标项 |
| 桌面兄弟设置页切换 | 淡入淡出 `fast`（`duration-150`） | 不做左右滑动，保持工作台稳定 | 瞬时切换 |
| 移动端 `TabBar` 切换 | 瞬时切换，每 Tab 保留各自 `NavStack` 状态 | 不重建滚动位置与栈历史 | 相同（无过渡） |
| 移动端 `NavStack` Push/Pop 与侧滑返回 | 原生栈转场 + 手势 1:1 跟手，松手按速度交由临界阻尼 `spring` | 前进向右入、返回向右出；未达阈值回弹 | 无位移动画，瞬时切换栈页 |
| 移动端下拉刷新（Pull-to-refresh） | 原生弹性滚动 + `Spinner` | 释放触发 Host 权威状态拉取 | 静止进度指示与刷新中文字 |
| `Dialog` / `AlertDialog` 打开与关闭 | `dialogAnimation()`，`slow` 进 / `fast` 出 | 遮罩 fade，主体上移约 `10 pt` + `0.97 → 1.0` 缩放 | `dialogAnimation() === "none"`，瞬时显隐 |
| `Sheet`（桌面侧滑 / 移动底弹） | `dialogAnimation()` / 手势 `spring` | 从所属边缘滑入，移动端支持拖动手势关闭（近临界阻尼） | 瞬时出现/消失 |
| `Popover` / `DropdownMenu` / `Select` | `popupStartingStyle` / `popupEndingStyle`，`fast`（`150 ms`） | 从触发角 `0.95 → 1.0` + `8 pt` 位移淡入淡出，退场更快 | 瞬时显隐 |
| `Tooltip`（仅桌面） | 延迟显示 + `instant` 淡入 | 鼠标在相邻图标间移动时原地更新内容，避免反复闪退 | 瞬时显隐 |
| `Toaster` 通知条 | 从贴附边缘滑入淡入，`base` 进 / `fast` 出 | 不遮挡核心操作与底部输入区 | 瞬时出现/移除 |
| 新用户消息入列 | `createMotion` 上移 `8 pt` + 淡入，`slow`（`ease-out`） | 仅首次发出播放；回收复用cell与重渲染绝不重播 | 瞬时显示在列表末尾 |
| 流式回复输出 & 完成后动作条 | 增量更新块 + 静态 `▍` 光标；完成后动作条 `fast` 淡入 | 不做打字机逐字动画、光标不闪烁，保持阅读稳定 | 相同（文本直接追加，动作条瞬时出现） |
| `Skeleton` 加载占位 | 低频 `animate-pulse` 淡出换入内容 | 加载态让位于真实内容，不突变跳高 | `motion-reduce:animate-none` 静态占位 |
| 首屏 `List` 进入 | 可选波浪入场，`slower`（每项 `50 ms`，前 10–12 项封顶） | 仅页面初次进入一次；数据刷新与滚动回收无动效 | 瞬时呈现列表 |
| 15s watchdog 重试 / 移动端前后台对账 | 状态条文本原位切换 + 按钮禁用态（无晃动/闪烁） | 对账未完成前禁用旧 Ask 操作按钮，完成后切为真实权威终态 | 相同（状态文字与禁用态清晰可读） |

### 6.3 Boki 柯基 4 态产品动效（`20 fps` 单调时钟）

统一规则：仅在 Boki 产品级提示区展示（**`48–64` 逻辑像素**，`128 × 128` 透明画布，straight alpha），**不替换具体 Bot 头像与列表图标**；**金耳为 Boki 自己的右耳，严禁镜像**；装饰性动效对读屏隐藏逐帧变化（`accessibilityElementsHidden`），依赖邻近文字播报状态；单调时钟按 **`floor(elapsed_ms / 50)`** 计算帧号并跳过过期帧；离开界面或切换任务立即停播并释放计时器；**任何解码失败回退同目录 `static.png`**。

| 柯基状态 | 素材路径（相对 `brand/boki/`） | 精灵图网格 | 帧率 / 时长 / 模式 | 触发条件与精确约束 | Reduced Motion 回退 |
| --- | --- | --- | --- | --- | --- |
| **`idle`** | `product/idle/loop.webp` | `sprites/idle.png`（`9 × 9`） | `20 fps`（`50 ms`/帧），`80` 帧（`000–079`），`4000 ms`，**`loop`** | 已连接且无待办的欢迎页或空闲区；离线/错误/阻塞不得播放 | `product/idle/static.png`（帧 `000`），不起计时器 |
| **`working`** | `product/working/loop.webp` | `sprites/working.png`（`4 × 4`） | `20 fps`（`50 ms`/帧），`16` 帧（`000–015`），`800 ms`，**`loop`** | 当前打开任务进入 `working` 且真正开始执行；**明确排除 `waiting`**（排队/等委派不小跑） | `product/working/static.png`（帧 `000`），不起计时器 |
| **`needs-you`** | `product/needs-you/frames/{000}.png` | `sprites/needs-you.png`（`5 × 5`） | `20 fps`（`50 ms`/帧），`22` 帧（`000–021`），`1100 ms`，**`once-hold`（停在 `021`）** | `needs_you` 且原因仅限 `question` / `card` / `tool_approval`；**歪头只表示需主人决定，绝不默认授权**；`blocked`/`quota`/`failed` 不播放 | `product/needs-you/static.png`（帧 `021`），不起计时器 |
| **`ready-for-review`** | `product/ready-for-review/frames/{000}.png` | `sprites/ready-for-review.png`（`6 × 6`） | `20 fps`（`50 ms`/帧），`32` 帧（`000–031`），`1600 ms`，**`once-hold`（停在 `031`）** | **仅非 `main` 线程**进入 `ready_for_review` 且有新结果；按 **`(thread_id, review_seq)`** 去重防重渲重播；**播放结束严禁自动已读/验收/关闭任务**；`resolved` 不播放 | `product/ready-for-review/static.png`（帧 `031`），不起计时器 |

---

## 7. 无障碍与完成前检查表

每个页面在提交前须逐项核对（来自 `nsh-design-guides`）：

- [ ] 仅使用语义 token，展示层无原始 hex/RGBA 与任意尺寸字面量；light 与 dark 对比度达标。
- [ ] Desktop 全流程支持纯键盘操作（焦点环可见、`Escape` 关闭弹层）；Mobile 所有交互热区 `>= 44 pt` / `48 dp`。
- [ ] 全部按钮、输入框、图标按钮、开关与状态具备准确的读屏名称与角色；柯基动效不对读屏逐帧播报。
- [ ] 上述 Motion Inventory 每行已在运行态或 `--trace` 中验证；Reduced Motion 下全部过渡静止且柯基显示 `static.png`。
- [ ] Windows CJK 输入无 `□□□□` 豆腐块；`autoCorrect={false}` 已覆盖全部逐字技术输入字段。
