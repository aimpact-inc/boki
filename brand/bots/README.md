# Boki Bot 头像

![六款 Bot 头像的安静、未读和待办状态](Preview.gif)

从左至右为 Boki（柯基）、Sprout（金毛）、Luna（哈士奇）、Momo（斑点狗）、Tide（比格）和 Pico（黑柴）。头像与波奇任务贴纸共用 [五官、渐变和裁切位置](../boki/artwork/sticker/motions/puppy.cjs) 以及 [白色贴纸边和焦糖色轮廓](../boki/artwork/sticker/motions/sticker.cjs)。Boki 的安静头像和托盘图标一致，其他五款用毛色、耳形和斑纹区分。

桌面端按 Bot ID 分配头像，侧栏、首页、频道、提及菜单和设置使用同一份分配结果。默认的 Boki 使用柯基，其他 Bot 优先使用还没分配的头像。五款都用过后，优先复用出现次数最少的款式。已归档的 Bot 最后分配。改名或调整列表显示顺序不改变现有 Bot 的 ID，增删和归档可能影响头像分配。

| 侧栏状态 | 显示 | 退出条件 |
| --- | --- | --- |
| quiet | 静止 | 收到主对话未读或出现待办 |
| unread | 抬眼、动耳、轻弹，金色星光 | 未读清除，或待办优先显示 |
| waiting | 歪头，红色感叹号 | 待办清零后重新判断未读 |

通知循环长 3.6 秒，动作后停留约 2 秒。跟随应用内的未读标记与收件箱数量，动画不写入已读状态。减少动态效果时用同状态 PNG。侧栏以外只显示安静头像。桌面对话的顶栏和空闲新对话显示所属 Bot 的头像，默认的 Boki 在这两处使用波奇的全身贴纸。手机只收到 Bot 名称，两处都显示波奇。

- [`assets/brand/bots/product/`](../../assets/brand/bots/product) 是客户端用的 128 px 透明 PNG 和 WebP。
- `gif/` 是可单独分享的透明动图，`svg/` 是可编辑的静态矢量稿。
- 使用 Node 24，在本目录执行以下命令重新导出。

```sh
tools=$(mktemp -d)
npm install --prefix "$tools" sharp@0.35.6
NODE_PATH="$tools/node_modules" node render.cjs
```
