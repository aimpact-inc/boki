# Boki 波奇 · 贴纸动效

![趴卧待机、小跑、歪头和递交报告](Preview.gif)

合览每 4 秒重播一轮，方便对比。四种任务动效中，待机与执行循环，另外两个动作播完停住。

## 播放与状态

以当前打开的任务为准，沿用 Host 提供的状态、原因和文案。全身动作显示在产品提示区。侧栏和列表使用同风格的 [Bot 头像](../bots/README.md)。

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

## 场景互动

在空闲的新对话中，波奇会回头摇尾。点击或用键盘激活「摸摸波奇」，它会比心两秒再恢复摇尾。这个动作不发送消息，也不会改动草稿。桌面「关于」页也可以互动。

[六种场景贴纸](artwork/sticker/motions/README.md)读取 [`assets/brand/boki/product/`](../../assets/brand/boki/product) 中 `scenes/` 下的 WebP，开启「减少动态效果」时使用同名 PNG。它们不改变任务状态、连接状态或审批结果。

## 客户端素材

[播放清单](manifest.json)记录每个动作的路径、时长、静态帧和精灵图网格。客户端从 `assets/brand/boki/product/` 加载 128 × 128 透明素材。待机和小跑使用循环 WebP。歪头和递报告使用 PNG 序列，每帧 50 毫秒，单调时钟跳过已过期的帧。配对异常时保留待机静帧。

应用图标 `icon.svg` 和桌面托盘 `assets/brand/boki/product/tray.png` 共用波奇的笑脸。应用图标用暖黄底，托盘用透明底。图标与十种动作共用 `sticker.cjs` 的白边和焦糖色外轮廓，便于在浅色背景上辨认。

## 重新生成

在仓库根目录使用 Node.js 24 运行以下命令。导出会更新 `icon.svg`、`assets/brand/boki/product/`、`sprites/` 和本页预览。

```sh
tools=$(mktemp -d)
npm install --prefix "$tools" sharp@0.34.5
NODE_PATH="$tools/node_modules" node brand/boki/source/export.cjs
```

[贴纸动作库](artwork/sticker/motions/README.md)与客户端共用一套绘图函数。修改五官和毛色用 `puppy.cjs`，调整小跑和摇尾用 `stride.cjs`，其他动作见 `poses.cjs`。单独导出的 GIF 供预览和分享，客户端不打包这些 GIF。
