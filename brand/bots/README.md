# Boki Bot 头像

打开 [Preview.gif](Preview.gif) 对照六款头像。从左至右为 Boki（柯基）、Sprout（金毛）、Luna（哈士奇）、Momo（斑点狗）、Tide（比格）、Pico（黑柴）。Boki 复用 `../boki/source/rig.cjs` 中的柯基脸部和金耳标记，其他 Bot 按显示名稳定映射到其余五款，可能重样，改名后可能改变。

| 侧栏状态 | 显示 | 退出条件 |
| --- | --- | --- |
| quiet | 静止 | 收到主对话未读或出现待办 |
| unread | 抬眼、动耳、轻弹，金色星光 | 未读清除，或待办优先显示 |
| waiting | 歪头，红色感叹号 | 待办清零后重新判断未读 |

通知循环长 3.6 秒，动作后停留约 2 秒。跟随应用内的未读标记与收件箱数量，动画不写入已读状态。减少动态效果时用同状态 PNG。侧栏以外只显示安静头像。顶部任务提示仍使用独立的柯基。

- `product/` 是客户端用的 128 px 透明 PNG 和 WebP。
- `gif/` 是可单独分享的透明动图，`svg/` 是可编辑的静态矢量稿。
- 使用 Node 24，在本目录执行以下命令重新导出。

```sh
tools=$(mktemp -d)
npm install --prefix "$tools" sharp@0.35.6
NODE_PATH="$tools/node_modules" node render.cjs
```
