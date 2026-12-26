# Boki 桌面接入和原生性能测量

## 行为来源

- AiphaBee 上游固定为 [desktop-bot-app 470817ad](https://github.com/aimpact-inc/byok-sdk/tree/470817addccba720e01249dfdffb978f559defe1/examples/desktop-bot-app)。iLink 接入按 `src/host/wechat/ilink.ts` 和 `service.ts` 处理登录状态、过期和本人发来的会话上下文。登录过程中只有一个轮询任务。取消直接丢弃旧的请求，不能把晚到的响应写回系统密钥库。聊天消息不进入 Bot 指令流。设置中的发送只面向本人。
- [Alma 的微信实现](https://github.com/yetone/alma/blob/325af81c7b02ca1be11b2ace75a8b3bf0a394401/server-go/internal/weixin/weixin.go#L289-L346) 和 [设置搜索](https://github.com/yetone/alma/blob/325af81c7b02ca1be11b2ace75a8b3bf0a394401/desktop-native/internal/app/settings_search.go#L347-L459) 用于对照扫码代次和多词筛选。采用原版 NSH 的组件和三种语言偏好，设置翻译来自上游 locales 的设置相关子集。
- [Alma 的页签选择](https://github.com/yetone/alma/blob/325af81c7b02ca1be11b2ace75a8b3bf0a394401/desktop-native/internal/app/bp_state.go#L345-L366) 在关闭时优先选择右邻，关闭最后一页后新建空白页。Boki 只挂载当前标签的 viewer。每个标签持有自己的 Chrome target，切换时保留页面及导航历史。关闭整个面板后结束临时浏览器，凭据、浏览历史和登录资料不从系统浏览器导入。
- [Alma 的 Keychain 接口](https://github.com/yetone/alma/blob/325af81c7b02ca1be11b2ace75a8b3bf0a394401/desktop-native/third_party/mygo/internal/darwin/secrets.go#L94-L150) 不提供自动的跨签名移交。Boki 首次启动沿用 SDK 的静默读取。仅在系统要求用户介入且启动失败后提供恢复按钮。点击会让系统确认原条目的访问权，仍需 SDK 能再次静默读取，HostKeyId 必须与已知身份一致。拒绝授权不会创建新身份。没有导出步骤或应用自行改写访问控制的路径。

## 原生负载

在仓库外用 `python3 scripts/history/stage.py <新目录>` 生成独立原生窗口工程。它使用应用自己的 desktop shell 和列表，只替换入口及给列表增加滚动引用，不连接真实 Host。用与桌面包相同的 NSH 版本和目标平台构建，应用标识固定为 `com.aimpact.boki.history`。不要把这个工程当作安装包分发。

仅在测量进程开启 `NSH_FPS=hidden` 与 `RUST_LOG=nsh::fps=info,nsh::startup=info`，确保窗口可见。场景创建 2,000 个线程、50,000 条消息和 10,000 条当前线程消息。进度每 33 ms 更新一次，预热 2 秒后每个显示帧请求滚动，运行 16 秒后退出。核对隔离数据目录中的 `measurement.json` 和 `logs/app.log`，消息、线程、滚动次数及更新次数都要实际读回。

NSH 每个报告窗口的 `frame` 和 `gap` 分别为主线程工作时间和变化帧间隔。四个值依次为平均数、P50、P95 和最大值，单位毫秒。分别记录显示刷新率、稳定期每窗 P95、超预算比例和内存。窗口样本重叠，不把各窗 P95 的平均数写成全程 P95。合成窗口不能证明生产数据库读取、原生安装流程或 120 Hz 硬件表现。
