//! Localize interface copy at its source. Model messages, account labels and tool data
//! never pass through this table.
use std::sync::atomic::{AtomicU8, Ordering};
static DESKTOP_LANGUAGE: AtomicU8 = AtomicU8::new(0);

fn current() -> u8 {
    let lang = nsh_core::element::locale();
    if lang.language() != "zh" {
        return 0;
    }
    if lang.as_str().contains("Hant") || matches!(lang.region(), Some("TW" | "HK" | "MO")) {
        2
    } else {
        1
    }
}
pub(crate) fn sync_language() {
    DESKTOP_LANGUAGE.store(current(), Ordering::Release);
}
pub(crate) fn language() -> u8 {
    if nsh_core::element::try_os().is_some() {
        current()
    } else {
        DESKTOP_LANGUAGE.load(Ordering::Acquire)
    }
}
pub(crate) fn l(key: &'static str) -> &'static str {
    let lang = language();
    if lang == 0 {
        return key;
    }
    let pair = match key {
        "Topic Lead model" => ["话题负责人模型", "話題負責人模型"],
        "Use bot model" => ["跟随机器人模型", "跟隨機器人模型"],
        "Low reasoning effort" => ["简短汇总 · 低推理强度", "簡短彙總 · 低推理強度"],
        "Provider default" => ["供应商默认设置", "供應商預設設定"],
        "Specialist calls · Use bot model" => {
            ["专家任务 · 跟随机器人模型", "專家任務 · 跟隨機器人模型"]
        }
        "BBS briefing · Use bot model" => {
            ["黑板汇报 · 跟随机器人模型", "黑板彙報 · 跟隨機器人模型"]
        }
        "Next page" => ["下一页", "下一頁"],
        "Previous page" => ["上一页", "上一頁"],
        "No data" => ["暂无数据", "暫無資料"],
        "Plugin data" => ["插件数据", "外掛資料"],
        "Arguments (JSON object)" => ["参数（JSON 对象）", "參數（JSON 物件）"],
        "JSON pointer (optional)" => ["JSON 指针（可选）", "JSON 指標（選填）"],
        "Run and attach" => ["执行并添加", "執行並加入"],
        "Use a JSON object for arguments." => {
            ["请使用 JSON 对象填写参数。", "請使用 JSON 物件填寫參數。"]
        }
        "The request is saved with this report. Keep credentials in the connector." => [
            "请求会随报告保存。请将凭据留在连接器中。",
            "請求會隨報告儲存。請將憑證留在連接器中。",
        ],
        "Replay request" => ["重放请求", "重播請求"],
        "Invalid plugin table" => ["插件返回的表格无效", "外掛回傳的表格無效"],
        "Plugin columns changed" => ["插件表格的列已更改", "外掛表格的欄位已變更"],
        "Invalid JSON pointer" => ["JSON 指针无效", "JSON 指標無效"],
        "Plugin call failed" => ["插件调用失败", "外掛呼叫失敗"],
        "Source unavailable" => ["数据源不可用", "資料來源無法使用"],
        "Refresh data" => ["刷新数据", "重新整理資料"],
        "Tabbed dashboard" => ["分栏看板", "分頁儀表板"],
        "Edit block" => ["编辑区块", "編輯區塊"],
        "Block title" => ["区块标题", "區塊標題"],
        "Retry limit reached" => ["已达到重试上限", "已達重試上限"],
        "Summary" => ["摘要", "摘要"],
        "Reports" => ["报告", "報告"],
        "Report" => ["报告", "報告"],
        "rows" => ["行", "列"],
        "Data" => ["数据", "資料"],
        "New report" => ["新建报告", "新增報告"],
        "Create report from reply" => ["根据答复创建报告", "從答覆建立報告"],
        "Close reports" => ["关闭报告面板", "關閉報告面板"],
        "Report title" => ["报告标题", "報告標題"],
        "Data as of" => ["数据截至", "資料截至"],
        "Edit" => ["编辑", "編輯"],
        "Save report" => ["保存报告", "儲存報告"],
        "Discard draft" => ["放弃草稿", "捨棄草稿"],
        "Resume draft" => ["继续编辑", "繼續編輯"],
        "Pin report" => ["固定报告", "釘選報告"],
        "Unpin report" => ["取消固定", "取消釘選"],
        "Import CSV" => ["导入 CSV", "匯入 CSV"],
        "Remove data" => ["移除数据", "移除資料"],
        "Filter data" => ["筛选数据", "篩選資料"],
        "Export" => ["导出", "匯出"],
        "Bold" => ["粗体", "粗體"],
        "Italic" => ["斜体", "斜體"],
        "Undo" => ["撤销", "復原"],
        "Redo" => ["重做", "重做"],
        "Auto-sync reports" => ["自动同步报告", "自動同步報告"],
        "Linked files" => ["已关联文件", "已連結檔案"],
        "Stop syncing" => ["停止同步", "停止同步"],
        "No linked files." => ["尚未关联文件。", "尚未連結檔案。"],
        "Sync changes to this file while Boki is running" => [
            "Boki 运行时同步此文件的更改",
            "在 Boki 執行期間同步此檔案的變更",
        ],
        "Could not load file links." => ["无法读取文件关联。", "無法讀取檔案連結。"],
        "Check the report title, text and data (64 KiB maximum)." => [
            "请检查标题、正文和数据，报告上限为 64 KiB。",
            "請檢查標題、內文與資料，報告上限為 64 KiB。",
        ],
        "This report changed. Reload it before saving." => [
            "报告已更新，请重新打开后再保存。",
            "報告已更新，請重新開啟後再儲存。",
        ],
        "Pin up to three reports per bot." => [
            "每个机器人最多固定三份报告。",
            "每個機器人最多釘選三份報告。",
        ],
        "Finish the open report draft first." => {
            ["请先完成当前报告草稿。", "請先完成目前的報告草稿。"]
        }
        "Cannot open this report." => ["无法打开这份报告。", "無法開啟這份報告。"],
        "Cannot save this report." => ["无法保存这份报告。", "無法儲存這份報告。"],
        "Choose a UTF-8 CSV with unique headers and up to 16 columns." => [
            "请选择 UTF-8 CSV 文件，列名不能重复，最多 16 列。",
            "請選擇 UTF-8 CSV 檔案，欄名不可重複，最多 16 欄。",
        ],
        "Unsupported formatting. Simplify the content before saving." => [
            "包含不支持的格式，请简化内容后保存。",
            "包含不支援的格式，請簡化內容後儲存。",
        ],
        "No reports yet. Create one here or from a reply." => [
            "还没有报告。可在这里新建，或从答复创建。",
            "尚無報告。可在這裡新增，或從答覆建立。",
        ],
        "Report exported" => ["已导出报告", "已匯出報告"],
        "Export failed. Check the file and browser." => [
            "导出失败，请检查文件和浏览器。",
            "匯出失敗，請檢查檔案與瀏覽器。",
        ],
        "Install Chrome, Edge or Chromium to export PDF." => [
            "导出 PDF 需安装 Chrome、Edge 或 Chromium。",
            "匯出 PDF 需安裝 Chrome、Edge 或 Chromium。",
        ],

        "Save sync setting" => ["保存同步设置", "儲存同步設定"],
        "Sync future reports from this Lead" => [
            "同步此负责人在本话题的后续汇报",
            "同步此負責人在本話題的後續匯報",
        ],
        "A newer report has already been synced." => ["已同步更新的汇报。", "已同步較新的匯報。"],
        "Create email drafts with approval and read calendar events. No mail sending." => [
            "经确认后创建邮件草稿，读取日程。不会发送邮件。",
            "經確認後建立郵件草稿，讀取行程。不會寄出郵件。",
        ],
        "Choose a valid supported file up to 64 MiB." => [
            "请选择有效的受支持文件，最大 64 MiB。",
            "請選擇有效的支援檔案，最大 64 MiB。",
        ],
        "An earlier upload is unconfirmed. Check the destination before creating another copy." => {
            [
                "上次上传结果未知，请先检查目标位置。",
                "上次上傳結果未知，請先檢查目標位置。",
            ]
        }
        "Already synced" => ["已同步", "已同步"],
        "Overwrite existing file" => ["覆盖已有文件", "覆寫現有檔案"],
        "This replaces the linked file in this account." => [
            "将替换此账号中已关联的文件。",
            "將取代此帳號中已關聯的檔案。",
        ],
        "Upload attachment" => ["上传附件", "上傳附件"],
        "Choose attachment" => ["选择附件", "選擇附件"],
        "Report attachments" => ["报告附件", "報告附件"],
        "Device" => ["设备", "裝置"],
        "Personal Host running" => ["本机服务运行中", "本機服務運行中"],
        "Personal Host unavailable" => ["本机服务不可用", "本機服務不可用"],
        "This count covers remote pairing and LAN connections. Tools can open a separate temporary local gateway." => {
            [
                "这里只统计手机配对与局域网监听。工具可以临时打开独立的本机网关。",
                "這裡只統計手機配對與局域網監聽。工具可以臨時打開獨立的本機網關。",
            ]
        }
        "Models and tools" => ["模型与工具", "模型與工具"],
        "Manage providers" => ["管理模型服务", "管理模型服務"],
        "Manage accounts" => ["管理账号", "管理帳號"],
        "Mobile Remote" => ["手机远程", "手機遠程"],
        "Copy diagnostics · version, system and counts only" => [
            "复制诊断信息，仅包含版本、系统和数量",
            "複製診斷資訊，僅包含版本、系統和數量",
        ],
        "Standing rules" => ["长期规则", "長期規則"],
        "No standing rules." => ["暂无长期规则", "暫無長期規則"],
        "Revoke" => ["撤销", "撤銷"],
        "Enter the time as HH:MM" => ["请按 HH:MM 格式输入时间", "請按 HH:MM 格式輸入時間"],
        "Invalid hour" => ["小时无效", "小時無效"],
        "Invalid minute" => ["分钟无效", "分鐘無效"],
        "Routines" => ["定时任务", "排程任務"],
        "Daily at" => ["每天执行时间", "每天執行時間"],
        "Time zone" => ["时区", "時區"],
        "Task" => ["任务", "任務"],
        "What should this bot do each day?" => {
            ["这个机器人每天要做什么？", "這個機器人每天要做什麼？"]
        }
        "Schedule task" => ["创建定时任务", "創建排程任務"],
        "Paused" => ["已暂停", "已暫停"],
        "Open thread" => ["打开会话", "打開會話"],
        "Resume" => ["继续", "繼續"],
        "Pause" => ["暂停", "暫停"],
        "End task" => ["结束任务", "結束任務"],
        "Dreaming" => ["夜间记忆整理", "夜間記憶整理"],
        "Consolidate memory overnight" => ["夜间整理记忆", "夜間整理記憶"],
        "Uses the selected bot’s model at the time and in the time zone above." => [
            "使用所选机器人的模型，按上方的时间和时区执行。",
            "使用所選機器人的模型，按上方的時間和時區執行。",
        ],
        "Off" => ["关闭", "關閉"],
        "Apply new time" => ["应用新时间", "應用新時間"],
        "Default model" => ["默认模型", "預設模型"],
        "Device default" => ["设备默认", "裝置預設"],
        "Manage providers…" => ["管理模型服务…", "管理模型服務…"],
        "Thread and memory" => ["会话与记忆", "會話與記憶"],
        "Memory…" => ["记忆…", "記憶…"],
        "Routines and dreaming" => ["定时任务与记忆整理", "排程任務與記憶整理"],
        "Allow autonomous work" => ["允许自主工作", "允許自主工作"],
        "Observe only" => ["仅观察", "僅觀察"],
        "Rename…" => ["重命名…", "重命名…"],
        "Close thread" => ["关闭会话", "關閉會話"],
        "Reopen thread" => ["重新打开会话", "重新打開會話"],
        "Mark result read" => ["标记结果已读", "標記結果已讀"],
        "Review later" => ["稍后审阅", "稍後審閱"],
        "Park result" => ["暂存结果", "暫存結果"],
        "Resume review" => ["继续审阅", "繼續審閱"],
        "Finish review" => ["完成审阅", "完成審閱"],
        "Clear context…" => ["清除上下文…", "清除上下文…"],
        "Bot memory" => ["机器人记忆", "機器人記憶"],
        "Search notes" => ["搜索笔记", "搜尋筆記"],
        "Words or a phrase" => ["输入关键词或短语", "輸入關鍵詞或短語"],
        "Search" => ["搜索", "搜尋"],
        "Reading…" => ["正在读取…", "正在讀取…"],
        "No matching memory." => ["没有匹配的记忆", "沒有匹配的記憶"],
        "Done" => ["完成", "完成"],
        "Clear context?" => ["清除上下文？", "清除上下文？"],
        "Rename thread" => ["重命名会话", "重命名會話"],
        "The next turn starts a fresh context. Existing messages remain in history." => [
            "下一轮将从新的上下文开始，历史消息会保留。",
            "下一輪將從新的上下文開始，歷史訊息會保留。",
        ],
        "Title" => ["标题", "標題"],
        "Thread title" => ["会话标题", "會話標題"],
        "Cancel" => ["取消", "取消"],
        "Clear context" => ["清除上下文", "清除上下文"],
        "Rename" => ["重命名", "重命名"],
        "Connect a model" => ["连接模型", "連線模型"],
        "Start with a local endpoint or a provider you already use. You can organize bots and groups before connecting." => {
            [
                "可使用本地模型地址或已有的模型服务。连接前也可以创建机器人和群组。",
                "可使用本機模型位址或已有的模型服務。連線前也可以創建機器人和群組。",
            ]
        }
        "Set up a model" => ["设置模型", "設定模型"],
        "Accounts" => ["账号", "帳號"],
        "Later" => ["稍后", "稍後"],
        "Use with bots" => ["供机器人使用", "供機器人使用"],
        "Only selected bots can request this server. Its existing tool permissions still apply." => {
            [
                "仅所选机器人可以请求此服务，原有工具权限仍然有效。",
                "僅所選機器人可以請求此服務，原有工具權限仍然有效。",
            ]
        }
        "Disconnect unavailable server" => ["断开不可用的服务", "斷開不可用的服務"],
        "Coming up" => ["即将执行", "即將執行"],
        "Recent results" => ["最近的结果", "最近的結果"],
        "Choose a bot" => ["选择机器人", "選擇機器人"],
        "Channels" => ["消息渠道", "訊息渠道"],
        "Forward final answers from one bot. Incoming commands, tool requests and approvals stay off." => {
            [
                "转发单个机器人的最终答复。外部指令、工具请求和审批均不转发。",
                "轉發單個機器人的最終答復。外部指令、工具請求和審批均不轉發。",
            ]
        }
        "Create an active bot first." => {
            ["请先创建一个可用的机器人。", "請先創建一個可用的機器人。"]
        }
        "Stop forwarding" => ["停止转发", "停止轉發"],
        "Feishu" => ["飞书", "飛書"],
        "Open ID" => ["用户 Open ID", "使用者 Open ID"],
        "Configure lark-cli as a bot on this device." => [
            "请先在这台设备上配置 lark-cli 的机器人身份。",
            "請先在這台裝置上設定 lark-cli 的機器人身份。",
        ],
        "Chat ID" => ["会话 ID", "會話 ID"],
        "Use a registered WeCom robot for a direct chat." => [
            "使用已注册的企业微信机器人进行单聊。",
            "使用已註冊的企業微信機器人進行單聊。",
        ],
        "Staff ID" => ["员工 ID", "員工 ID"],
        "Use an approved DingTalk enterprise robot with direct messaging enabled." => [
            "使用已获批准且允许单聊的钉钉企业机器人。",
            "使用已獲批准且允許單聊的釘釘企業機器人。",
        ],
        "App key" => ["应用标识", "應用識別碼"],
        "Bot ID" => ["机器人 ID", "機器人 ID"],
        "Secret" => ["密钥", "金鑰"],
        "Robot secret" => ["机器人密钥", "機器人金鑰"],
        "Enable forwarding" => ["开启转发", "開啓轉發"],
        "Recent deliveries" => ["最近投递", "最近投遞"],
        "Send again" => ["再次发送", "再次發送"],
        "No deliveries yet." => ["暂无投递记录", "暫無投遞記錄"],
        "Personal WeChat" => ["个人微信", "個人微信"],
        "Scan with WeChat to send messages to yourself. Messages from WeChat cannot start tasks." => {
            [
                "用微信扫码后可以给自己发消息。微信来信不能启动任务。",
                "用微信掃碼後可以給自己發訊息。微信來信不能啓動任務。",
            ]
        }
        "Connect WeChat" => ["连接微信", "連線微信"],
        "Reconnect WeChat" => ["重新连接微信", "重新連線微信"],
        "Scan with WeChat" => ["微信扫码", "微信掃碼"],
        "Confirm on your phone." => ["请在手机上确认。", "請在手機上確認。"],
        "Preparing QR code" => ["正在准备二维码", "正在準備QR 碼"],
        "Send a message to the bot in WeChat to complete the connection." => [
            "请先在微信里给机器人发一条消息以完成连接。",
            "請先在微信里給機器人發一條訊息以完成連線。",
        ],
        "WeChat disconnected. Unlock the key store to finish cleanup." => [
            "微信已断开。请解锁密钥库以完成清理。",
            "微信已斷開。請解鎖金鑰庫以完成清理。",
        ],
        "Unlock the key store to restore WeChat." => [
            "请解锁密钥库以恢复微信连接。",
            "請解鎖金鑰庫以恢復微信連線。",
        ],
        "Retry" => ["重试", "重試"],
        "Request WeChat Keychain access" => ["请求访问微信钥匙串条目", "請求存取微信鑰匙串條目"],
        "Try again" => ["再试一次", "再試一次"],
        "Sent to your WeChat." => ["已发送到你的微信", "已發送到你的微信"],
        "Connected" => ["已连接", "已連線"],
        "Message to myself" => ["发给自己", "發給自己"],
        "Write a message" => ["输入消息", "輸入訊息"],
        "Send to myself" => ["发送给自己", "發送給自己"],
        "Disconnect" => ["断开连接", "斷開連線"],
        "No active bots." => ["暂无可用的机器人", "暫無可用的機器人"],
        "Tool approvals and standing rules still apply." => [
            "工具审批和长期规则仍然有效。",
            "工具審批和長期規則仍然有效。",
        ],
        "Tool access by bot" => ["各机器人的工具权限", "各機器人的工具權限"],
        "No enabled MCP servers." => ["尚未启用 MCP 服务", "尚未啟用 MCP 服務"],
        "Manage MCP servers" => ["管理 MCP 服务", "管理 MCP 服務"],
        "Standing rules · all bots" => ["长期规则 · 全部机器人", "長期規則 · 全部機器人"],
        "No thread selected" => ["未选择会话", "未選擇會話"],
        "Cancel turn" => ["取消本轮", "取消本輪"],
        "No runtime" => ["无可用运行时", "無可用執行環境"],
        "Update handover lock active" => ["更新交接期间已锁定", "更新交接期間已鎖定"],
        "Waiting for live steps" => ["等待实时进度", "等待實時進度"],
        "System" => ["系统", "系統"],
        "No messages in this thread yet." => ["此会话暂无消息", "此會話暫無訊息"],
        "Message" => ["消息", "訊息"],
        "Write a message…" => ["输入消息…", "輸入訊息…"],
        "Sending…" => ["发送中…", "發送中…"],
        "Use suggestion" => ["使用建议", "使用建議"],
        "Send" => ["发送", "傳送"],
        "Copy message" => ["复制消息", "複製訊息"],
        "Groups" => ["群组", "群組"],
        "New group" => ["新建群组", "新建群組"],
        "No groups yet" => ["暂无群组", "暫無群組"],
        "1 topic" => ["1 个话题", "1 個話題"],
        "Group unavailable" => ["群组不可用", "群組不可用"],
        "Edit group" => ["编辑群组", "編輯群組"],
        "Topics" => ["话题", "話題"],
        "Start the first topic above. Type @ to bring in a bot." => [
            "在上方发起第一个话题。输入 @ 邀请机器人。",
            "在上方發起第一個話題。輸入 @ 邀請機器人。",
        ],
        "Needs you" => ["需要你处理", "需要你處理"],
        "Ready for review" => ["待审阅", "待審閱"],
        "Working" => ["工作中", "工作中"],
        "Archived" => ["已归档", "已歸檔"],
        "Blocked" => ["受阻", "受阻"],
        "Failed" => ["失败", "失敗"],
        "Waiting" => ["等待中", "等待中"],
        "Verification" => ["核验", "核驗"],
        "Lead delivery" => ["负责人交付", "負責人交付"],
        "Evidence only" => ["仅作依据", "僅作依據"],
        "Specialist" => ["专家", "專家"],
        "Open source thread" => ["打开来源会话", "打開來源會話"],
        "No answer. Check the source thread." => {
            ["暂无答复，请查看来源会话。", "暫無答復，請檢視來源會話。"]
        }
        "Unpin" => ["取消置顶", "取消置頂"],
        "Pin & verify" => ["置顶并核验", "置頂並核驗"],
        "Reopen" => ["重新打开", "重新打開"],
        "Archive" => ["归档", "歸檔"],
        "Post to group" => ["发布到群组", "發佈到群組"],
        "Start a topic. Type @ to call a bot." => [
            "发起话题。输入 @ 邀请机器人。",
            "發起話題。輸入 @ 邀請機器人。",
        ],
        "Reply to this topic…" => ["回复话题…", "回復話題…"],
        "Mention a bot" => ["提及机器人", "提及機器人"],
        "Post" => ["发布", "發佈"],
        "Reply" => ["回复", "回復"],
        "Needs attention" => ["待处理", "待處理"],
        "Answer" => ["回答", "回答"],
        "Tool approval" => ["工具审批", "工具審批"],
        "Question" => ["提问", "提問"],
        "Decision" => ["决策", "決策"],
        "Review" => ["审阅", "審閱"],
        "Open" => ["打开", "打開"],
        "Mark seen" => ["标记为已读", "標記為已讀"],
        "Resolve" => ["解决", "解決"],
        "Your reply" => ["你的回复", "你的回復"],
        "Approve once" => ["仅批准此次", "僅批准此次"],
        "Reject" => ["拒绝", "拒絕"],
        "Bots" => ["机器人", "機器人"],
        "Threads" => ["会话", "會話"],
        "Workspace" => ["工作区", "工作區"],
        "Search bots, groups, topics and threads…" => [
            "搜索机器人、群组、话题和会话…",
            "搜尋機器人、群組、話題和會話…",
        ],
        "The QR code is too large." => ["二维码内容过长", "QR 碼內容過長"],
        "Default-off remote transports" => ["远程连接默认关闭", "遠程連線預設關閉"],
        "Remote access is off by default. Loopback and LAN can listen for connections. Relay is outbound. Local tools may use a separate gateway." => {
            [
                "仅在开启后监听本机或局域网。中继使用出站连接，本地工具可使用独立网关。",
                "僅在開啓後監聽本機或局域網。中繼使用出站連線，本機工具可使用獨立網關。",
            ]
        }
        "Encrypted Relay" => ["加密中继", "加密中繼"],
        "Outbound WebSocket relay (0 listening ports; stores no keys or plaintext)." => [
            "主动建立 WebSocket 连接，不监听端口，不存储密钥或明文。",
            "主動建立 WebSocket 連線，不監聽端口，不存儲金鑰或明文。",
        ],
        "Enable Encrypted Relay" => ["开启加密中继", "開啓加密中繼"],
        "Relay URL (HTTPS/WSS)" => ["中继地址（HTTPS/WSS）", "中繼位址（HTTPS/WSS）"],
        "Room URL is derived from this Host's P-256 identity." => [
            "房间地址由本机的 P-256 身份生成。",
            "房間位址由本機的 P-256 身份生成。",
        ],
        "Relay superseded" => ["中继连接已被接替", "中繼連線已被接替"],
        "Another host claimed this room. Standby uses zero auto-reconnect until you resume." => [
            "另一台主机已接管此房间。请手动恢复连接。",
            "另一台主機已接管此房間。請手動恢復連線。",
        ],
        "Resume Relay" => ["恢复中继", "恢復中繼"],
        "LAN / Tailnet Direct" => ["局域网或 Tailnet 直连", "局域網或 Tailnet 直連"],
        "Opt-in /remote/v1/ws-only fast path for same-LAN or Tailscale devices." => [
            "开启后，同一局域网或 Tailscale 的设备只能通过 /remote/v1/ws 直连。",
            "開啓後，同一局域網或 Tailscale 的裝置只能通過 /remote/v1/ws 直連。",
        ],
        "Allow LAN / Tailnet Direct" => ["允许局域网或 Tailnet 直连", "允許局域網或 Tailnet 直連"],
        "Tailscale address" => ["Tailscale 地址", "Tailscale 位址"],
        "Optional userspace Tailscale address (ip or ip:port)." => [
            "可选。填写用户空间 Tailscale 地址，格式为 IP 或 IP:端口。",
            "可選。填寫使用者空間 Tailscale 位址，格式為 IP 或 IP:端口。",
        ],
        "No direct routes advertised." => ["暂无直连地址", "暫無直連位址"],
        "Loopback listener" => ["本机监听", "本機監聽"],
        "Opt-in P4 user-owned HTTPS/WSS tunnel." => [
            "可选用自己的 HTTPS/WSS 隧道。",
            "可選用自己的 HTTPS/WSS 隧道。",
        ],
        "Enable 127.0.0.1 remote listener" => {
            ["开启 127.0.0.1 远程监听", "開啓 127.0.0.1 遠程監聽"]
        }
        "Tunnel URL (HTTPS/WSS)" => ["隧道地址（HTTPS/WSS）", "隧道位址（HTTPS/WSS）"],
        "User-owned tunnel endpoint embedded in the pairing QR." => [
            "此隧道地址将写入配对二维码。",
            "此隧道位址將寫入配對QR 碼。",
        ],
        "Pairing QR & URI" => ["配对二维码和链接", "配對QR 碼和連結"],
        "429 scanner noise never consumes or invalidates the active QR." => [
            "扫码过于频繁时不会消耗或废止当前二维码。",
            "掃碼過於頻繁時不會消耗或廢止當前QR 碼。",
        ],
        "Pairing QR payload" => ["配对二维码内容", "配對QR 碼內容"],
        "Scan to pair a phone" => ["扫码配对手机", "掃碼配對手機"],
        "QR Pairing Ready" => ["配对二维码已就绪", "配對QR 碼已就緒"],
        "Single-use QR redeemed or waiting for HTTPS tunnel / Relay room URL" => [
            "一次性二维码已使用，或仍在等待 HTTPS 隧道或中继房间地址",
            "一次性QR 碼已使用，或仍在等待 HTTPS 隧道或中繼房間位址",
        ],
        "Copy pairing URI" => ["复制配对链接", "複製配對連結"],
        "Pairing URI copied" => ["已复制配对链接", "已複製配對連結"],
        "New pairing QR" => ["新建配对二维码", "新建配對QR 碼"],
        "Active paired phones" => ["已配对的手机", "已配對的手機"],
        "Revocation persists outside snapshot backups with 0600 mode." => [
            "撤销记录单独保存，不会随快照恢复。",
            "撤銷記錄單獨儲存，不會隨快照恢復。",
        ],
        "No paired phones yet." => ["尚未配对手机", "尚未配對手機"],
        "Revoked" => ["已撤销", "已撤銷"],
        "Saved settings could not be read." => ["无法读取已保存的设置", "無法讀取已儲存的設定"],
        "Could not open saved settings." => ["无法打开已保存的设置", "無法打開已儲存的設定"],
        "Settings could not be saved." => ["设置保存失败", "設定儲存失敗"],
        "Launch at login" => ["登录时启动", "登入時啓動"],
        "Could not save appearance." => ["无法保存外观", "無法儲存外觀"],
        "Suggest next message" => ["建议下一句", "建議下一句"],
        "Personal Host" => ["本机服务", "本機服務"],
        "Select a connection to review accounts, credentials and access on this device." => [
            "选择一项连接，查看这台设备的账号、凭据和访问权限。",
            "選擇一項連線，檢視這台裝置的帳號、憑據和存取權限。",
        ],
        "Quit and reopen the original installation. If your system key store is locked, unlock it first. Keep the existing profile and pairing data." => {
            [
                "请退出后重新打开原安装版本。如系统密钥库已锁定，请先解锁。保留现有配置和配对数据。",
                "請結束後重新打開原安裝版本。如系統金鑰庫已鎖定，請先解鎖。保留現有設定和配對資料。",
            ]
        }
        "Quit Boki" => ["退出 Boki", "結束 Boki"],
        "Resize columns" => ["调整列宽", "調整列寬"],
        "After a signing change, macOS may ask about existing Boki items. Review the app identity in each prompt. Background startup requires lasting access. Cancel to keep your profile unchanged." => {
            [
                "签名变更后，macOS 可能要求确认 Boki 的现有条目。请逐项核对应用身份。后台启动需要持续访问权限，取消会保留原配置。",
                "簽名變更後，macOS 可能要求確認 Boki 的現有條目。請逐項核對應用身份。後台啓動需要持續存取權限，取消會保留原設定。",
            ]
        }
        "Request Keychain access" => ["请求访问钥匙串", "請求存取鑰匙串"],
        "No matching settings" => ["没有匹配的设置", "沒有匹配的設定"],
        "Settings" => ["设置", "設定"],
        "Quick switch" => ["快速切换", "快速切換"],
        "New bot" => ["新建机器人", "新建機器人"],
        "Search bots" => ["搜索机器人", "搜尋機器人"],
        "All bots" => ["全部机器人", "全部機器人"],
        "No matching bots" => ["没有匹配的机器人", "沒有匹配的機器人"],
        "Toggle sidebar" => ["切换侧栏", "切換側欄"],
        "Toggle inspector" => ["切换检查器", "切換檢查器"],
        "View topic" => ["查看话题", "檢視話題"],
        "Main" => ["主会话", "主會話"],
        "Browser" => ["浏览器", "瀏覽器"],
        "New thread" => ["新建会话", "新建會話"],
        "Bot settings" => ["机器人设置", "機器人設定"],
        "Edit bot" => ["编辑机器人", "編輯機器人"],
        "Archive bot…" => ["归档机器人…", "歸檔機器人…"],
        "Close inspector" => ["关闭检查器", "關閉檢查器"],
        "Save bot" => ["保存机器人", "儲存機器人"],
        "Save group" => ["保存群组", "儲存群組"],
        "Create thread" => ["创建会话", "創建會話"],
        "Archive bot?" => ["归档机器人？", "歸檔機器人？"],
        "Archive permanently" => ["永久归档", "永久歸檔"],
        "Topic budget" => ["话题预算", "話題預算"],
        "Save budget" => ["保存预算", "儲存預算"],
        "Name" => ["名称", "名稱"],
        "Display name" => ["显示名称", "顯示名稱"],
        "Group name" => ["群组名称", "群組名稱"],
        "Tokens" => ["Token 数量", "Token 數量"],
        "Leave blank for unlimited" => ["留空表示不限制", "留空表示不限制"],
        "Instructions" => ["指令", "指令"],
        "Describe this bot’s role and how it should work" => [
            "描述这个机器人的职责和工作方式",
            "描述這個機器人的職責和工作方式",
        ],
        "Announcement" => ["公告", "公告"],
        "What should every bot called here know?" => [
            "希望每个参与的机器人知道什么？",
            "希望每個參與的機器人知道什麼？",
        ],
        "Enter a whole number of tokens." => ["请输入整数 Token 数量。", "請輸入整數 Token 數量。"],
        "Check microphone and speech recognition permissions." => [
            "请检查麦克风和语音识别权限。",
            "請檢查麥克風和語音識別權限。",
        ],
        "No speech detected." => ["没有检测到语音", "沒有檢測到語音"],
        "Microphone unavailable." => ["麦克风不可用", "麥克風不可用"],
        "Dictation language unavailable." => ["当前听写语言不可用", "當前聽寫語言不可用"],
        "Speech recognition could not reach the network." => {
            ["语音识别服务无法连接网络", "語音識別服務無法連線網路"]
        }
        "Speech recognition unavailable." => ["语音识别不可用", "語音識別不可用"],
        "Dictate" => ["听写", "聽寫"],
        "Notice" => ["提示", "提示"],
        "Accounts (M4-13)" => ["账号", "帳號"],
        "Personal Host runs in-process on desktop with single-writer DeviceRoot ownership." => [
            "本机服务随桌面应用运行，设备目录仅由当前进程写入。",
            "本機服務隨桌面應用運行，裝置目錄僅由當前進程寫入。",
        ],
        "Authorization code submitted; verifying account identity…" => {
            ["授权码已提交，正在验证账号…", "授權碼已提交，正在驗證帳號…"]
        }
        "Open the verified HTTPS sign-in link in your browser to continue." => [
            "请在浏览器中打开已核验的 HTTPS 登录链接。",
            "請在瀏覽器中打開已核驗的 HTTPS 登入連結。",
        ],
        "Waiting for sign-in link from runtime…" => ["正在等待登录链接…", "正在等待登入連結…"],
        "Sign-in in progress" => ["正在登录", "正在登入"],
        "Copy sign-in URL" => ["复制登录链接", "複製登入連結"],
        "Sign-in URL copied" => ["已复制登录链接", "已複製登入連結"],
        "Copy code" => ["复制验证码", "複製驗證碼"],
        "Verification code copied" => ["已复制验证码", "已複製驗證碼"],
        "Authorization code (if prompted)" => ["授权码（如需要）", "授權碼（如需要）"],
        "Paste one-time authorization code" => ["粘贴一次性授权码", "粘貼一次性授權碼"],
        "Submit code" => ["提交授权码", "提交授權碼"],
        "Cancel sign-in" => ["取消登录", "取消登入"],
        "Only HTTPS sign-in links matching the runtime descriptor's login origins are displayed." => {
            [
                "仅显示与运行时声明的登录来源一致的 HTTPS 链接。",
                "僅顯示與執行環境聲明的登入來源一致的 HTTPS 連結。",
            ]
        }
        "Account signed in" => ["已登录", "已登入"],
        "Dismiss" => ["关闭", "關閉"],
        "Add managed account" => ["添加托管账号", "添加托管帳號"],
        "Each managed account uses an isolated 0700 home directory under DeviceRoot." => [
            "每个托管账号在设备目录中使用独立的私有主目录。",
            "每個托管帳號在裝置目錄中使用獨立的私有主目錄。",
        ],
        "Runtime" => ["运行时", "執行環境"],
        "Optional display label" => ["显示名称（可选）", "顯示名稱（可選）"],
        "Work Account" => ["工作账号", "工作帳號"],
        "Leave blank to use the account email reported after sign-in." => [
            "留空将使用登录后返回的账号邮箱。",
            "留空將使用登入後返回的帳號郵箱。",
        ],
        "Sign in new account" => ["登录新账号", "登入新帳號"],
        "No accounts loaded yet." => ["暂无账号", "暫無帳號"],
        "Needs re-auth" => ["需要重新验证", "需要重新驗證"],
        "Active" => ["使用中", "使用中"],
        "Inactive" => ["未启用", "未啟用"],
        "System default" => ["系统默认", "系統預設"],
        "Check quota" => ["查看额度", "檢視額度"],
        "Sign in default" => ["登录默认账号", "登入預設帳號"],
        "Re-authenticate" => ["重新验证", "重新驗證"],
        "Delete" => ["删除", "刪除"],
        "Display label" => ["显示名称", "顯示名稱"],
        "Providers" => ["模型服务", "模型服務"],
        "Provider keys remain desktop-only in OS KeyStore and are never projected to mobile or UI state." => {
            [
                "密钥只保存在桌面系统密钥库中，不同步到手机或界面状态。",
                "金鑰只儲存在桌面系統金鑰庫中，不同步到手機或界面狀態。",
            ]
        }
        "Add or update provider" => ["添加或更新模型服务", "添加或更新模型服務"],
        "Supports OpenAI Chat, OpenAI Responses, Anthropic Messages, and Google Generative AI with SSRF endpoint checks." => {
            [
                "支持 OpenAI Chat、OpenAI Responses、Anthropic Messages 和 Google 生成式 AI，连接前将检查服务地址。",
                "支援 OpenAI Chat、OpenAI Responses、Anthropic Messages 和 Google 生成式 AI，連線前將檢查服務位址。",
            ]
        }
        "Profile ref" => ["配置标识", "設定識別碼"],
        "Lowercase slug (letters, digits, hyphens, underscores)." => [
            "使用小写字母、数字、连字符或下划线。",
            "使用小寫字母、數字、連字符或下划線。",
        ],
        "Protocol" => ["协议", "協議"],
        "Base URL" => ["服务地址", "服務位址"],
        "Model" => ["模型", "模型"],
        "API key" => ["API 密钥", "API 金鑰"],
        "Optional API key (cleared immediately on save)" => {
            ["可选，保存后立即清空输入框", "可選，儲存後立即清空輸入框"]
        }
        "Save provider" => ["保存模型服务", "儲存模型服務"],
        "No provider profiles configured." => ["尚未配置模型服务", "尚未設定模型服務"],
        "Remove" => ["移除", "移除"],
        "Skills" => ["技能", "技能"],
        "Validates SKILL.md frontmatter and pins SHA-256 digests with symlink rejection." => [
            "校验 SKILL.md 的元数据和 SHA-256 摘要，不接受符号链接。",
            "校驗 SKILL.md 的元資料和 SHA-256 摘要，不接受符號連結。",
        ],
        "Pin local skill" => ["固定本地技能", "固定本機技能"],
        "Provide an absolute path to a directory containing SKILL.md." => [
            "输入包含 SKILL.md 的文件夹绝对路径。",
            "輸入包含 SKILL.md 的資料夾絕對路徑。",
        ],
        "Skill ID" => ["技能标识", "技能識別碼"],
        "Skill directory path" => ["技能目录", "技能目錄"],
        "Pin skill" => ["固定技能", "固定技能"],
        "No skills pinned." => ["暂未固定技能", "暫未固定技能"],
        "Plugins" => ["插件", "外掛"],
        "Installs Agent Plugins 1.1.0 folders via preview -> copy -> digest verification." => [
            "安装前预览并复制 Agent Plugins 1.1.0 文件夹，随后核对摘要。",
            "安裝前預覽並複製 Agent Plugins 1.1.0 資料夾，隨後核對摘要。",
        ],
        "Install plugin package" => ["安装插件包", "安裝外掛包"],
        "Provide an absolute path to a plugin directory containing plugin.json." => [
            "输入包含 plugin.json 的插件目录绝对路径。",
            "輸入包含 plugin.json 的外掛目錄絕對路徑。",
        ],
        "Plugin directory path" => ["插件目录", "外掛目錄"],
        "Install plugin" => ["安装插件", "安裝外掛"],
        "No plugins installed." => ["暂未安装插件", "暫未安裝外掛"],
        "MCP & RemoteApprover" => ["MCP 与远程审批", "MCP 與遠程審批"],
        "Desktop-only AlwaysAllow" => ["仅桌面端可设置始终允许", "僅桌面版可設定始終允許"],
        "Paired phones can only approve or reject single ToolGate requests; AlwaysAllow lives strictly on desktop." => {
            [
                "配对手机只能批准或拒绝单次工具请求。长期授权只能在桌面端设置。",
                "配對手機只能批准或拒絕單次工具請求。長期授權只能在桌面版設定。",
            ]
        }
        "Register remote MCP server" => ["添加远程 MCP 服务", "添加遠程 MCP 服務"],
        "Streamable HTTP only (HTTPS or loopback HTTP; no fixed headers)." => [
            "仅支持流式 HTTP，使用 HTTPS 或本机回环 HTTP，不提供固定请求头。",
            "僅支援流式 HTTP，使用 HTTPS 或本機回環 HTTP，不提供固定請求頭。",
        ],
        "Server name" => ["服务名称", "服務名稱"],
        "Letters, digits, underscores, or hyphens." => [
            "使用字母、数字、下划线或连字符。",
            "使用字母、數字、下划線或連字符。",
        ],
        "Server URL" => ["服务地址", "服務位址"],
        "Bearer token" => ["Bearer 令牌", "Bearer 權杖"],
        "Optional bearer token (stored in KeyStore)" => {
            ["可选，令牌保存在系统密钥库", "可選，權杖儲存在系統金鑰庫"]
        }
        "Add MCP server" => ["添加 MCP 服务", "添加 MCP 服務"],
        "No remote MCP servers registered." => ["尚未添加远程 MCP 服务", "尚未添加遠程 MCP 服務"],
        "Target for allowlist" => ["允许列表目标", "允許列表目標"],
        "Tool allowlist (ADR-0013)" => ["工具允许列表", "工具允許列表"],
        "Bound to (canonical_server_url, tool_name). Defaults to the first registered server if URL is blank." => {
            [
                "权限按服务地址和工具名称绑定。地址留空时使用第一个已注册服务。",
                "權限按服務位址和工具名稱綁定。位址留空時使用第一個已註冊服務。",
            ]
        }
        "Server URL override" => ["指定服务地址", "指定服務位址"],
        "Leave blank to use first registered server" => {
            ["留空使用第一个已注册服务", "留空使用第一個已註冊服務"]
        }
        "Tool name" => ["工具名称", "工具名稱"],
        "Allow tool" => ["允许工具", "允許工具"],
        "No allowlisted MCP tools." => ["暂无已授权的 MCP 工具", "暫無已授權的 MCP 工具"],
        "Software update" => ["软件更新", "軟體更新"],
        "Only signed, complete application bundles are accepted." => [
            "仅接受签名完整的应用安装包。",
            "僅接受簽名完整的應用安裝包。",
        ],
        "This local build has no configured release channel. Automatic updates are off." => [
            "此版本未配置正式更新渠道，自动更新已关闭。",
            "此版本未設定正式更新渠道，自動更新已關閉。",
        ],
        "Check for updates" => ["检查更新", "檢查更新"],
        "Maintenance" => ["维护", "維護"],
        "Pause new desktop requests before maintenance. Existing work must finish before installation." => {
            [
                "维护前暂停新的桌面请求，等待现有任务完成后再安装。",
                "維護前暫停新的桌面請求，等待現有任務完成後再安裝。",
            ]
        }
        "Pause new requests" => ["暂停新请求", "暫停新請求"],
        "Preparing native package handover" => ["正在准备安装包交接", "正在準備安裝包交接"],
        "Install and restart" => ["安装并重启", "安裝並重啓"],
        "Resume without installing" => ["放弃安装并恢复", "放棄安裝並恢復"],
        "New tab" => ["新标签页", "新標籤頁"],
        "Close tab" => ["关闭标签页", "關閉標籤頁"],
        "Close browser" => ["关闭浏览器", "關閉瀏覽器"],
        "Browser tabs" => ["浏览器标签", "瀏覽器標籤"],
        "Browser is not ready." => ["浏览器尚未就绪", "瀏覽器尚未就緒"],
        "Enter a web address or search terms." => ["请输入网址或搜索词。", "請輸入網址或搜尋詞。"],
        "This build does not have permission to show a browser." => {
            ["此版本未获准显示浏览器。", "此版本未獲准顯示瀏覽器。"]
        }
        "Install the system WebView before opening the browser." => {
            ["请先安装系统 WebView。", "請先安裝系統 WebView。"]
        }
        "Browser disconnected. Close the pane and reopen it to retry." => [
            "浏览器已断开，请关闭面板后重新打开。",
            "瀏覽器已斷開，請關閉面板後重新打開。",
        ],
        "Could not start a private browser. Check that Chrome, Chromium or Edge is installed." => [
            "无法启动私密浏览器，请检查是否安装了 Chrome、Chromium 或 Edge。",
            "無法啓動私密瀏覽器，請檢查是否安裝了 Chrome、Chromium 或 Edge。",
        ],
        "Back" => ["后退", "後退"],
        "Forward" => ["前进", "前進"],
        "Reload" => ["重新加载", "重新加載"],
        "Search or enter address" => ["搜索或输入网址", "搜尋或輸入網址"],
        "Go" => ["前往", "前往"],
        "Could not load the private viewer." => ["无法加载私密查看器", "無法加載私密檢視器"],
        "System WebView unavailable." => ["系统 WebView 不可用", "系統 WebView 不可用"],
        "Starting a private browser…" => ["正在启动私密浏览器…", "正在啓動私密瀏覽器…"],
        "Host initializing…" => ["正在初始化本机服务…", "正在初始化本機服務…"],
        "Open Boki" => ["打开 Boki", "打開 Boki"],
        "Ready" => ["就绪", "就緒"],
        "Resolved" => ["已解决", "已解決"],
        "Offline" => ["离线", "離線"],
        "Card decision" => ["卡片决策", "卡片決策"],
        "Checking signed releases…" => ["正在检查签名版本…", "正在檢查簽名版本…"],
        "Installing verified update…" => ["正在安装已验证的更新…", "正在安裝已驗證的更新…"],
        "Key stored" => ["已保存密钥", "已儲存金鑰"],
        "Key missing" => ["缺少密钥", "缺少金鑰"],
        "No key needed" => ["无需密钥", "無需金鑰"],
        "Disabled" => ["已停用", "已停用"],
        "Connecting" => ["连接中", "連線中"],
        "Superseded" => ["已被接替", "已被接替"],
        "Not paired" => ["未配对", "未配對"],
        "Syncing Host state" => ["正在同步本机状态", "正在同步本機狀態"],
        "Device revoked" => ["设备已撤销", "裝置已撤銷"],
        "Abilities" => ["能力与权限", "能力與權限"],
        "Connections" => ["连接", "連線"],
        "General" => ["通用", "通用"],
        "Chat" => ["对话", "對話"],
        "Updates" => ["更新", "更新"],
        "Messaging backend unavailable" => ["消息服务不可用", "訊息服務不可用"],
        "Approval backend unavailable" => ["审批服务不可用", "審批服務不可用"],
        "Remote listener unavailable" => ["远程监听不可用", "遠程監聽不可用"],
        "Mobile transport unavailable" => ["手机连接不可用", "手機連線不可用"],
        "Assistant" => ["助手", "助手"],
        "Cannot allocate a message identity" => ["无法创建消息标识", "無法創建訊息識別碼"],
        "empty message" => ["消息不能为空", "訊息不能為空"],
        "maintenance lock active" => ["正在维护", "正在維護"],
        "mobile host state not reconciled" => ["尚未同步手机状态", "尚未同步手機狀態"],
        "Awaiting receipt" => ["正在等待回执", "正在等待回執"],
        "no pending approval" => ["暂无待审批请求", "暫無待審批請求"],
        "stale approval id" => ["审批请求已失效", "審批請求已失效"],
        "unknown approval choice" => ["未知的审批选项", "未知的審批選項"],
        "AlwaysAllow is desktop-only" => ["长期授权只适用于桌面端", "長期授權只適用於桌面版"],
        "Executing approved step" => ["正在执行已批准的操作", "正在執行已批准的操作"],
        "Rejected by owner" => ["已由本人拒绝", "已由本人拒絕"],
        "Starting loopback listener on 127.0.0.1" => {
            ["正在 127.0.0.1 启动本机监听", "正在 127.0.0.1 啓動本機監聽"]
        }
        "Mobile Remote disabled (0 remote listeners)" => [
            "手机远程已关闭（0 个远程监听端口）",
            "手機遠程已關閉（0 個遠程監聽端口）",
        ],
        "Loopback listener disabled" => ["本机监听已关闭", "本機監聽已關閉"],
        "An update is in progress. Finish it before quitting." => [
            "正在更新，请完成更新后再退出。",
            "正在更新，請完成更新後再結束。",
        ],
        "An update is in progress." => ["正在更新", "正在更新"],
        "not run" => ["未执行", "未執行"],
        "Checking quota…" => ["正在检查额度…", "正在檢查額度…"],
        "Always allow (Desktop)" => ["始终允许（仅限桌面）", "始終允許（僅限桌面）"],
        "secret stored" => ["已保存密钥", "已儲存金鑰"],
        "no secret" => ["无密钥", "無金鑰"],
        "Desktop host unavailable." => ["桌面服务不可用", "桌面服務不可用"],
        "Host unavailable" => ["本机服务不可用", "本機服務不可用"],
        "Desktop host stopped" => ["本机服务已停止", "本機服務已停止"],
        "Finish maintenance before changing this workspace." => {
            ["请先结束维护再更改工作区。", "請先結束維護再更改工作區。"]
        }
        "WeChat is busy. Try again." => ["微信服务繁忙，请重试。", "微信服務繁忙，請重試。"],
        "This version is up to date." => ["当前已是最新版本。", "當前已是最新版本。"],
        "No verified update is staged." => ["尚无通过验证的更新。", "尚無通過驗證的更新。"],
        "Finish pending work before installing." => {
            ["请先完成待处理任务再安装。", "請先完成待處理任務再安裝。"]
        }
        "Host did not stop in time" => ["本机服务未能及时停止", "本機服務未能及時停止"],
        "Enter a Relay URL (https://...) first." => [
            "请先输入中继地址（https://…）。",
            "請先輸入中繼位址（https://…）。",
        ],
        "Loopback HTTP relay connected; enter an HTTPS room URL above to mint a pairing QR." => [
            "本地测试中继已连接。请填写 HTTPS 房间地址以生成配对二维码。",
            "本機測試中繼已連線。請填寫 HTTPS 房間位址以生成配對QR 碼。",
        ],
        "Enable the loopback listener or connect a Relay first." => [
            "请先开启本机监听或连接中继。",
            "請先開啓本機監聽或連線中繼。",
        ],
        "Enter an HTTPS tunnel URL to mint a pairing QR." => [
            "请输入 HTTPS 隧道地址以生成配对二维码。",
            "請輸入 HTTPS 隧道位址以生成配對QR 碼。",
        ],
        "Check system key store access and try again." => [
            "请检查系统密钥库权限后重试。",
            "請檢查系統金鑰庫權限後重試。",
        ],
        "WeChat is unavailable. Check your connection and retry." => [
            "微信不可用，请检查网络后重试。",
            "微信不可用，請檢查網路後重試。",
        ],
        "WeChat returned an invalid response." => ["微信返回的内容无效", "微信返回的內容無效"],
        "Delivery unconfirmed. Check WeChat before retrying." => [
            "投递结果未知，请先在微信中确认，再决定是否重试。",
            "投遞結果未知，請先在微信中確認，再決定是否重試。",
        ],
        "Install WebKitGTK 6.0 (libwebkitgtk-6.0-4) and restart Boki." => [
            "请安装 WebKitGTK 6.0（libwebkitgtk-6.0-4），然后重新启动 Boki。",
            "請安裝 WebKitGTK 6.0（libwebkitgtk-6.0-4），然後重新啓動 Boki。",
        ],
        "Waiting for Keychain access…" => ["等待钥匙串授权…", "等待鑰匙串授權…"],
        "Unlocked" => ["未锁定", "未鎖定"],
        "Delivered" => ["已投递", "已投遞"],
        "Sending" => ["投递中", "投遞中"],
        "Replaced" => ["已替换", "已替換"],
        "Not delivered" => ["未投递", "未投遞"],
        "Unconfirmed · check before resending" => {
            ["结果待确认，请先核实再重发", "結果待確認，請先覈實再重發"]
        }
        "Unverified" => ["未验证", "未驗證"],
        "Connecting…" => ["连接中…", "連線中…"],
        "Remote" => ["远程", "遠程"],

        "Install the pinned CLI for this device." => [
            "请在此设备上安装指定版本的命令行工具。",
            "請在此裝置上安裝指定版本的命令列工具。",
        ],
        "Installation failed. Check Node.js, npm and the connection." => [
            "安装失败，请检查 Node.js、npm 和网络。",
            "安裝失敗，請檢查 Node.js、npm 和網路。",
        ],
        "Organization approval is required." => ["需要组织管理员批准。", "需要組織管理員核准。"],
        "The account changed. Check the connection again." => [
            "账号已变更，请重新检查连接。",
            "帳號已變更，請重新檢查連線。",
        ],
        "The request expired. Try again." => ["请求已过期，请重试。", "請求已過期，請重試。"],
        "Another MCP server already uses the name notion." => [
            "已有其他 MCP 服务使用 notion 名称。",
            "已有其他 MCP 服務使用 notion 名稱。",
        ],
        "Authorization failed. Check the account and try again." => [
            "授权失败，请检查账号后重试。",
            "授權失敗，請檢查帳號後重試。",
        ],
        "Save unconfirmed. Check the destination before retrying." => [
            "保存结果未确认。请先检查目标位置，再决定是否重试。",
            "保存結果未確認。請先檢查目標位置，再決定是否重試。",
        ],
        "The service returned an invalid response." => {
            ["服务返回的内容无效。", "服務返回的內容無效。"]
        }
        "The connector could not complete the request." => {
            ["连接器未能完成请求。", "連線器未能完成請求。"]
        }
        "Authorize Notion tools, then choose which bots can use them in Abilities." => [
            "授权 Notion 后，可在“能力与权限”中选择能使用这些工具的机器人。",
            "授權 Notion 後，可在“能力與權限”中選擇能使用這些工具的機器人。",
        ],
        "Save replies to Feishu Docs with a separate lark-cli profile." => [
            "使用独立的 lark-cli 配置将答复保存到飞书文档。",
            "使用獨立的 lark-cli 設定將答復保存到飛書檔案。",
        ],
        "Save replies to DingTalk Docs. Robot delivery is managed separately." => [
            "将答复保存到钉钉文档。机器人推送单独管理。",
            "將答復保存到釘釘檔案。機器人推送單獨管理。",
        ],
        "Only files created or opened with this app." => [
            "仅访问通过本应用创建或打开的文件。",
            "僅存取通過本應用創建或打開的檔案。",
        ],
        "Access only the Boki folder in OneDrive." => [
            "仅访问 OneDrive 的 Boki 文件夹。",
            "僅存取 OneDrive 的 Boki 資料夾。",
        ],
        "Read and edit mail, and read calendars. No mail sending." => [
            "可读写邮件和读取日历，无权发送邮件。",
            "可讀寫郵件和讀取日曆，無權發送郵件。",
        ],
        "Scan to sign in" => ["扫码登录", "掃碼登入"],
        "Copy the link and authorize in a browser on this computer." => [
            "请复制链接，在这台电脑的浏览器中完成授权。",
            "請複製鏈接，在這台電腦的瀏覽器中完成授權。",
        ],
        "Refresh" => ["刷新", "重新整理"],
        "Install CLI" => ["安装命令行工具", "安裝命令列工具"],
        "Connect" => ["连接", "連線"],
        "Check connection" => ["检查连接", "檢查連線"],
        "Save to…" => ["另存到…", "另存到…"],
        "Save reply" => ["保存答复", "保存答復"],
        "Document title" => ["文档标题", "檔案標題"],
        "Create document" => ["创建文档", "創建檔案"],
        "Feishu Docs" => ["飞书文档", "飛書檔案"],
        "DingTalk Docs" => ["钉钉文档", "釘釘檔案"],
        "Document saved" => ["文档已保存", "檔案已保存"],
        "Use connected account" => ["使用已连接的账号", "使用已連線的帳號"],
        "Turn budget exhausted." => ["本轮预算已用完。", "本輪預算已用完。"],
        "Provider quota exhausted." => ["模型服务额度已用完。", "模型服務額度已用完。"],
        "Device declined the task." => ["设备拒绝了任务。", "裝置拒絕了任務。"],
        "Task expired before the device started it." => [
            "任务在设备开始执行前已过期。",
            "任務在裝置開始執行前已過期。",
        ],
        "Task result is no longer available." => ["任务结果已不可用。", "任務結果已不可用。"],
        "Tool approval required" => ["需要批准工具调用", "需要核准工具調用"],
        "Question waiting for your answer" => ["有问题待你回答", "有問題待你回答"],
        "Action card waiting for approval" => ["操作卡片待审批", "操作卡片待審批"],
        "Running approved action" => ["正在执行已批准的操作", "正在執行已核准的操作"],
        "Waiting to start" => ["等待开始", "等待開始"],
        "Scheduled" => ["已排期", "已排期"],
        "Unknown" => ["未知", "未知"],
        "Not configured" => ["未配置", "未設定"],
        "Configure a model provider or sign in to a supported runtime." => [
            "请配置模型服务或登录可用的运行时。",
            "請設定模型服務或登入可用的運行時。",
        ],
        "Personal Host device is not paired yet." => ["本机设备尚未配对。", "本機裝置尚未配對。"],
        "No provider configured" => ["未配置模型服务", "未設定模型服務"],
        "Always allow" => ["始终允许", "始終允許"],
        "Allow once" => ["仅允许此次", "僅允許此次"],
        "Decline" => ["拒绝", "拒絕"],
        "Approved" => ["已批准", "已核准"],
        "Rejected" => ["已拒绝", "已拒絕"],
        "Cancelled" => ["已取消", "已取消"],
        "Interrupted" => ["已中断", "已中斷"],
        "In progress" => ["进行中", "進行中"],
        "No results" => ["没有结果", "沒有結果"],
        "No actions" => ["没有可用操作", "沒有可用操作"],
        "Search or enter an address" => ["搜索或输入网址", "搜索或輸入網址"],
        "Microsoft 365" => ["Microsoft 365", "Microsoft 365"],
        "Bot name is required" => ["请填写机器人名称", "請填寫機器人名稱"],
        "Choose a unique bot name so @mentions have one recipient" => [
            "请使用唯一的机器人名称，确保每次 @ 只提及一个人。",
            "請使用唯一的機器人名稱，確保每次 @ 只提及一個人。",
        ],
        "Select a Topic Lead or @mention one" => [
            "请选择话题负责人或用 @ 提及一位机器人。",
            "請選擇話題負責人或用 @ 提及一位機器人。",
        ],
        "Provide a post ID and 1–32768 bytes of text" => [
            "请填写帖子标识及 1 到 32768 字节的正文。",
            "請填寫貼文識別碼及 1 到 32768 位元組的內文。",
        ],
        "request ID required" => ["缺少请求标识", "缺少請求識別碼"],
        _ => return key,
    };
    pair[(lang - 1) as usize]
}
macro_rules! local_format {
    ($en:literal,$cn:literal,$tw:literal $(,$v:expr)* $(,)?)=>{
        match $crate::ui::locale::language() {
            1=>format!($cn $(,$v)*),2=>format!($tw $(,$v)*),_=>format!($en $(,$v)*)
        }
    };
}
pub(crate) use local_format;
