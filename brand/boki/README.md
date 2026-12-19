# Boki 波奇 · 柯基 Motion Kit 02

先打开 Preview.gif 看四个动作。合览每 4 秒重播一轮，方便对比。产品只让待机与执行循环，另外两个动作播完停住。

## 播放与状态

以当前打开的任务为准，沿用 Host 提供的状态、原因和文案。只在 Boki 产品级提示区使用，不替换具体 Bot 头像和任务列表图标。

| 素材 | 触发条件 | 时长 | 源帧 | 静态回退 |
| --- | --- | --- | --- | --- |
| idle | 已连接、无事待办的欢迎页或空闲区 | 4.0 秒，循环 | 000–079 | 第 000 帧 |
| working | 当前任务 working，真正开始执行后 | 0.8 秒，循环 | 000–015 | 第 000 帧 |
| needs-you | needs_you 且 reason.kind 为 question、card 或 tool_approval | 1.1 秒，单次 | 000–021 | 第 021 帧 |
| ready-for-review | 非 main 任务进入 ready_for_review，有新结果待查看 | 1.6 秒，单次 | 000–031 | 第 031 帧 |

- waiting 包含排队、等待委派等情况，不播放小跑。离线、失败、阻塞、额度耗尽使用现有状态提示。
- 歪头只表示需要用户作决定。按钮和文字须写清执行者、对象、影响和选择。不得通过动画默认授权。
- 报告上的横线表示可阅读。按任务 id 与 reviewSeq 去重，避免重新渲染时重复播放。动画结束不能触发已读、验收或关闭任务。resolved 无需播放。
- 每次切换任务或离开界面时停止播放并释放计时器。启用「减少动态效果」时只用 static.png。状态文字保持可读，装饰动画无需读屏逐帧播报。

## 接入建议

只需取 product/ 和 manifest.json 中的播放参数。产品文件按 128 × 128 透明画布交付，建议在 48–64 逻辑像素区域显示。20 fps，每帧 50 ms。路径中的 {000} 代表三位十进制帧号，首帧为 000。

1. 循环动作加载 loop.webp。单次动作加载 frames/ 中的小尺寸 PNG。若客户端无法按时解码，可直接回退至同目录下的 static.png。
2. 用单调时钟计算 floor(已过毫秒数 / 50)。跳过已过期的帧，达到帧数后切换到 static.png 并停止计时。会话刷新时不要从头播放。
3. 当前 NSH 0.9.0 的 macOS 图像层对无 tint 的动画设置无限循环。单次动作请勿直接依赖 WebP 或 GIF 中的播放次数。本轮只核对源码与文件，尚未在实际客户端测量解码、功耗或无障碍行为。
4. 预览和导出的单独 GIF 使用白底，透明背景请使用 WebP 或 PNG。编码器会合并重复帧，needs-you 的 22 个源帧总长为 1100 ms。

## 文件索引

| 路径 | 内容 |
| --- | --- |
| product/ | 128 px 运行素材，两个循环 WebP、两个 PNG 序列、四个静态姿势 |
| manifest.json | 路径、持续时间、循环方式与静态帧索引 |
| gif/ · webp/ | 256 px 单独动画 |
| frames-512/ · vector/ | 512 px 透明 PNG 母版与分层 SVG 逐帧源图 |
| sprites/ | 128 px 单格的 PNG 精灵图与 JSON 坐标，按行排列，跳过尾部空格 |
| poster/ | 512 px 静态 PNG 及 SVG |
| source/ | 可编辑的动作函数、共享脸部、导出脚本 |

## 调整动作

在 source/ 中运行 node motion.cjs working 5 > frame.svg 可导出单帧，不需要额外依赖。用 Node.js 24 和 sharp 0.35.5 运行 node export.cjs，可在运行目录下重新生成 Boki-Motion/ 的基础素材，再运行 node preview.cjs 可生成合览。rig.cjs 控制耳朵、五官、报告与头部姿势。idle.cjs、working.cjs、seated.cjs 负责四种动作。金耳为 Boki 自己的右耳，不要镜像。

## 核对依据

- byok-sdk 的 docs/spec.md 中 Status and lifecycle 与 packages/bot-collaboration/src/rules/threads.ts。
- examples/desktop-bot-app/src/host/threads/project.ts 中 ThreadSummary 的状态与 reviewSeq。
- examples/desktop-bot-app/scripts/nsh-pin.json 与 nsh-platform-macos 0.9.0 的 src/decor.rs 中 set_image。
