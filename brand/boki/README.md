# Boki 波奇 · 柯基动效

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

只需取 product/ 和 manifest.json 中的播放参数。产品文件按 288 × 288 透明画布交付。画面是 48 × 48 格的像素画，每格 6 px，所以只在 48 逻辑像素区域显示，手机配对页用两倍的 96。20 fps，每帧 50 ms。路径中的 {000} 代表三位十进制帧号，首帧为 000。

1. 循环动作加载 loop.webp。单次动作加载 frames/ 中的小尺寸 PNG。若客户端无法按时解码，可直接回退至同目录下的 static.png。
2. 用单调时钟计算 floor(已过毫秒数 / 50)。跳过已过期的帧，达到帧数后切换到 static.png 并停止计时。会话刷新时不要从头播放。
3. 单次动作由客户端控制停止时间，避免图片组件自动循环播放。尚未在实际客户端测量解码、功耗或无障碍行为。
4. 透明背景请使用 WebP 或 PNG。编码器会合并重复帧，needs-you 的 22 个源帧总长为 1100 ms。

## 文件索引

| 路径 | 内容 |
| --- | --- |
| product/ | 288 px 运行素材，两个循环 WebP、两个 PNG 序列、四个静态姿势 |
| manifest.json | 路径、持续时间、循环方式与静态帧索引 |
| artwork/ | 早期矢量风格的角色设定、动作和表情稿，以及绘图提示词。应用图标仍取自这一版 |
| sprites/ | 144 px 单格的 PNG 精灵图与 JSON 坐标，按行排列，跳过尾部空格 |
| source/ | `pups.cjs` 是六只狗的像素画与动作，`export.cjs` 导出全部素材 |

## 调整动作

`source/pups.cjs` 里一个字符就是一格像素，改字符就是改画。Boki 的四个动作在 `bodies`，头像的三种状态在 `faces`。动作按每秒 10 帧画，应用按 50 ms 计帧，所以每个画面占两帧。钥匙孔在 Boki 自己的右耳，避免镜像。

使用 Node.js 24，在仓库根目录运行以下命令。它会重写这里和 `brand/bots/` 的 `product/`、`Preview.gif`，以及 `sprites/` 和 `manifest.json`。

```sh
tools=$(mktemp -d)
npm install --prefix "$tools" sharp@0.35.6
NODE_PATH="$tools/node_modules" node brand/boki/source/export.cjs
```

## 核对依据

- byok-sdk 的 docs/spec.md 中 Status and lifecycle 与 packages/bot-collaboration/src/rules/threads.ts。
- examples/desktop-bot-app/src/host/threads/project.ts 中 ThreadSummary 的状态与 reviewSeq。
