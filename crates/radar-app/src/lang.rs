//! every text as it draws it: a whole string in `assets/lang.json`, else a sentence with figures in it against the
//! table's templates (`"按分房该赢 {} 局"`), its figures carried over and its words looked up in turn.
use serde::{Deserialize, Serialize};
use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, VecDeque};
use std::rc::Rc;
use std::sync::{LazyLock, OnceLock};

#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Hash, Debug, Default)]
pub enum Lang {
    #[default]
    Zh,
    En,
    Ja,
    /// Traditional Chinese, in Taiwan's words (for the Bahamut board).
    Tw,
}
impl Lang {
    /// In the order 设置 lists them, each in its own words.
    pub const ALL: [(Lang, &'static str); 4] = [(Lang::Zh, "简体中文"), (Lang::Tw, "繁體中文"), (Lang::En, "English"), (Lang::Ja, "日本語")];
    /// The system's display language: Chinese of Taiwan, Hong Kong and Macao in Traditional, other Chinese in
    /// Simplified, Japanese, and anything else English.
    pub fn system() -> Lang {
        // SAFETY: takes nothing
        let id = unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() };
        match (id & 0x3ff, id >> 10) {
            (0x04, 1 | 3 | 5) => Lang::Tw,
            (0x04, _) => Lang::Zh,
            (0x11, _) => Lang::Ja,
            _ => Lang::En,
        }
    }
    /// The `?lang=` the 界面设置 page takes (radar-cli layout.html `LANG`).
    pub fn code(self) -> &'static str {
        match self {
            Lang::Zh => "zh",
            Lang::Tw => "tw",
            Lang::En => "en",
            Lang::Ja => "ja",
        }
    }
}

const CACHE_MAX_ENTRIES: usize = 2048;
const CACHE_MAX_BYTES: usize = 512 * 1024;

/// Bounded FIFO translation cache: lookups borrow `&str` without allocating.
struct BoundedCache {
    entries: [HashMap<Rc<str>, String>; 3],
    order: VecDeque<(usize, Rc<str>)>,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}
impl Default for BoundedCache {
    fn default() -> Self {
        Self::new(CACHE_MAX_ENTRIES, CACHE_MAX_BYTES)
    }
}
impl BoundedCache {
    fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self { entries: Default::default(), order: VecDeque::new(), bytes: 0, max_entries, max_bytes }
    }
    fn get(&self, lang: Lang, key: &str) -> Option<&str> {
        self.entries[lang as usize - 1].get(key).map(String::as_str)
    }
    fn insert(&mut self, lang: Lang, key: &str, val: &str) {
        let col = lang as usize - 1;
        let added = key.len().saturating_add(val.len());
        if self.max_entries == 0 || added > self.max_bytes {
            return;
        }
        if let Some(old) = self.entries[col].get_mut(key) {
            let old_bytes = key.len().saturating_add(old.len());
            old.clear();
            old.push_str(val);
            self.bytes = self.bytes.saturating_sub(old_bytes).saturating_add(added);
            while self.bytes > self.max_bytes {
                if !self.evict_one() {
                    break;
                }
            }
            return;
        }
        while self.order.len() >= self.max_entries || self.bytes.saturating_add(added) > self.max_bytes {
            if !self.evict_one() {
                break;
            }
        }
        let k: Rc<str> = Rc::from(key);
        self.entries[col].insert(Rc::clone(&k), val.to_string());
        self.order.push_back((col, k));
        self.bytes = self.bytes.saturating_add(added);
    }
    fn evict_one(&mut self) -> bool {
        while let Some((col, old_key)) = self.order.pop_front() {
            if let Some(old_val) = self.entries[col].remove(old_key.as_ref()) {
                self.bytes = self.bytes.saturating_sub(old_key.len().saturating_add(old_val.len()));
                return true;
            }
        }
        false
    }
    #[cfg(test)]
    fn len(&self) -> usize {
        self.entries.iter().map(HashMap::len).sum()
    }
}

thread_local! {
    /// Per thread: the window's sets it at every frame (`Pen::new`), a dialog's thread when it starts.
    static NOW: Cell<Lang> = const { Cell::new(Lang::Zh) };
    /// Sentences already worded: the same few are drawn every frame, bounded by entry count and bytes.
    static SEEN: RefCell<BoundedCache> = RefCell::default();
}
#[cfg(test)]
thread_local! {
    /// What an English window still drew in Chinese, as the code wrote it: what lang.json lacks.
    pub(crate) static MISSED: RefCell<std::collections::BTreeSet<String>> = RefCell::default();
}
pub fn set(lang: Lang) {
    NOW.set(lang);
}
pub fn now() -> Lang {
    NOW.get()
}

/// `zh` in the language of this thread.
pub fn t(zh: &str) -> Cow<'_, str> {
    let lang = now();
    if lang == Lang::Zh || !zh.chars().any(han) {
        return Cow::Borrowed(zh);
    }
    if let Some(to) = TABLE.exact.get(zh) {
        return Cow::Borrowed(&to[lang as usize - 1]);
    }
    if let Some(said) = SEEN.with_borrow(|s| s.get(lang, zh).map(str::to_owned)) {
        return Cow::Owned(said);
    }
    let said = TABLE.word(zh, lang, 3).into_owned();
    #[cfg(test)]
    if said.chars().any(han) && lang == Lang::En {
        MISSED.with_borrow_mut(|m| m.insert(zh.to_string()));
    }
    SEEN.with_borrow_mut(|s| s.insert(lang, zh, &said));
    Cow::Owned(said)
}

/// `zh` in the language of this thread, with `args` filled into its template holes verbatim.
pub fn fmt(zh: &str, args: &[&str]) -> String {
    TABLE.fmt(zh, args, now())
}

/// Chinese and Japanese script, and their punctuation: what a Chinese text has and an English one has not.
fn han(c: char) -> bool {
    c >= '\u{2e80}'
}

/// New headings and 小本本 copy merged into `TABLE` so `assets/lang.json` stays untouched.
const EXTRA: &[(&str, [&str; 3])] = &[
    ("主窗", ["Main", "メイン", "主視窗"]),
    ("关小窗", ["Close Mini", "ミニを閉じる", "關小窗"]),
    ("锁定", ["Lock", "ロック", "鎖定"]),
    ("解锁", ["Unlock", "ロック解除", "解鎖"]),
    ("显示", ["Display", "表示", "顯示"]),
    ("备份与录像", ["Backup & Replays", "バックアップとリプレイ", "備份與錄像"]),
    ("上传与统计", ["Upload & Stats", "送信と統計", "上傳與統計"]),
    ("胜率模型", ["Win Model", "勝率モデル", "勝率模型"]),
    ("更新与反馈", ["Updates & Feedback", "更新と要望", "更新與回報"]),
    ("实验", ["Experimental", "実験機能", "實驗"]),
    ("界面缩放", ["UI Scale", "UI倍率", "介面縮放"]),
    ("快捷键", ["Hotkeys", "ショートカット", "快捷鍵"]),
    ("展开/收起浮窗", ["Toggle overlay", "オーバーレイ切替", "展開/收起浮窗"]),
    ("切换重点/阵容", ["Switch Focus/Roster", "注目/編成切替", "切換重點/陣容"]),
    ("未绑定", ["Unbound", "未設定", "未綁定"]),
    ("请按键...", ["Press key...", "キー入力...", "請按鍵..."]),
    ("清除", ["Clear", "解除", "清除"]),
    ("快捷键冲突", ["Hotkey conflict", "キー競合", "快捷鍵衝突"]),
    (
        "按 80% 到 110% 整体缩放界面文字与窗口大小，方便高分屏或小屏观看。",
        [
            "Scale the entire UI and window from 80% to 110% for high-DPI or compact screens.",
            "UI全体とウィンドウサイズを80%〜110%で拡大縮小します。",
            "按 80% 到 110% 整體縮放介面文字與視窗大小，方便高分屏或小螢幕觀看。",
        ],
    ),
    ("最近", ["Recent", "最近", "最近"]),
    ("未贴标签", ["Untagged", "タグなし", "未貼標籤"]),
    ("莱服暂不支持主播模式", ["Streamer mode is not supported on Lesta", "Lesta では配信者モード非対応", "萊服暫不支援主播模式"]),
    ("莱服暂不支持导入好友分组", ["Importing friend groups is not supported on Lesta", "Lesta ではフレンドグループの取り込み非対応", "萊服暫不支援匯入好友分組"]),
    ("导入 ApeRadar 名单", ["Import ApeRadar WatchList", "ApeRadar リスト取込", "匯入 ApeRadar 名單"]),
    ("选 WatchList.json 导入 ›", ["Pick WatchList.json ›", "WatchList.json を選択 ›", "選 WatchList.json 匯入 ›"]),
    (
        "选要导入的分组，点右侧标签可改导入后的标签",
        [
            "Pick groups to import; click the right tag to remap",
            "取り込む区分を選択（右のタグで変更可）",
            "選要匯入的分組，點右側標籤可改匯入後的標籤",
        ],
    ),
    ("ApeRadar 关注名单 (*.json)", ["ApeRadar WatchList (*.json)", "ApeRadar ウォッチリスト (*.json)", "ApeRadar 關注名單 (*.json)"]),
    ("正面", ["Positive", "好印象", "正面"]),
    ("负面", ["Negative", "要注意", "負面"]),
    ("外挂/脚本", ["Cheater", "チーター", "外掛/腳本"]),
    ("文件里没有可导入的名单", ["No watch list entries found in file", "取り込める項目がありません", "檔案裡沒有可匯入的名單"]),
    (
        "文件格式不对，请选 ApeRadar 的 WatchList.json",
        [
            "Invalid format; pick ApeRadar WatchList.json",
            "形式が不正です。WatchList.json を選んでください",
            "檔案格式不對，請選 ApeRadar 的 WatchList.json",
        ],
    ),
    ("文件没读出来", ["Could not read file", "ファイルを読み込めませんでした", "檔案沒讀出來"]),
    (
        "点一下选 ApeRadar（海猴雷达） 的 WatchList.json 文件（明文直接保存在程序同级目录下），按类别勾选后导入小本本标签（正面、负面、外挂/脚本）。",
        [
            "Pick ApeRadar's WatchList.json file (stored as plain JSON next to ApeRadar.exe) and choose categories to import as notebook tags (Positive, Negative, Cheater).",
            "ApeRadar の WatchList.json（実行ファイルと同階層に平文保存）を選び、区分を選んでメモ帳のタグ（好印象・要注意・チーター）として取り込みます。",
            "點一下選 ApeRadar（海猴雷達） 的 WatchList.json 檔案（明文直接儲存在程式同級目錄下），按類別勾選後匯入小本本標籤（正面、負面、外掛/腳本）。",
        ],
    ),
    ("删掉这组", ["Delete group", "グループ削除", "刪掉這組"]),
    ("从小本本删除", ["Remove from notebook", "メモ帳から削除", "從小本本刪除"]),
    ("删除", ["Delete", "削除", "刪除"]),
    ("删掉「{}」这组", ["Delete group \"{}\"", "グループ「{}」を削除", "刪掉「{}」這組"]),
    ("从小本本删除 {}", ["Remove {} from notebook", "{} をメモ帳から削除", "從小本本刪除 {}"]),
    (
        "{} 人会去掉「{}」标签，其中 {} 人没有别的标签和记录，会从小本本删除。",
        [
            "{} players will lose the \"{}\" tag; {} of them have no other tags or lines and will leave the notebook.",
            "{} 人から「{}」タグを外します。そのうち {} 人は他のタグもメモもないためメモ帳から削除されます。",
            "{} 人會去掉「{}」標籤，其中 {} 人沒有別的標籤和記錄，會從小本本刪除。",
        ],
    ),
    (
        "{} 人会去掉「{}」标签，没人会从小本本删除。",
        [
            "{} players will lose the \"{}\" tag; nobody will leave the notebook.",
            "{} 人から「{}」タグを外します。メモ帳から削除される人はいません。",
            "{} 人會去掉「{}」標籤，沒人會從小本本刪除。",
        ],
    ),
    (
        "会删掉他的全部 {} 个标签和 {} 条记录，把他从小本本删除。",
        [
            "All {} tags and {} lines for this player will be removed from the notebook.",
            "このプレイヤーのタグ {} 件とメモ {} 件をすべてメモ帳から削除します。",
            "會刪掉他的全部 {} 個標籤和 {} 條記錄，把他從小本本刪除。",
        ],
    ),
    (
        "删了没法撤销，只能从之前「导出数据」的备份里恢复。",
        [
            "This cannot be undone, except by restoring from a backup made with Export Data.",
            "取り消せません。「データ書出」のバックアップからのみ復元できます。",
            "刪了沒法撤銷，只能從之前「匯出資料」的備份裡恢復。",
        ],
    ),
    ("帮助和反馈", ["Help & Feedback", "ヘルプとご意見", "說明與回饋"]),
    ("帮助/赞赏", ["Help/Tip", "ヘルプ/支援", "說明/贊賞"]),
    ("赞赏", ["Tip", "支援", "贊賞"]),
    ("支持海猴通鉴", ["Support Potato Radar", "海猿図鑑を支援", "支持海猴通鑑"]),
    ("免费 · 无广告 · 永无付费墙", ["Free · Ad-free · No paywalls", "無料・広告なし・課金要素なし", "免費 · 無廣告 · 永無付費牆"]),
    (
        "海猴通鉴最初只是我业余写给自己打随机战的小工具。它一直免费、无广告，以后也不会设任何付费门槛，所有功能大家放心白嫖。",
        [
            "Potato Radar started as a little side tool I wrote for my own Random Battles. It has always been free and ad-free, and no feature will ever be paywalled — enjoy everything completely free.",
            "海猿図鑑は元々自分のランダム戦用に趣味で作った小さなツールです。ずっと無料・広告なしで、今後も有料機能を設けることはありません。全機能を気兼ねなくお使いください。",
            "海猴通鑑最初只是我業餘寫給自己打隨機戰的小工具。它一直免費、無廣告，以後也不會設任何付費門檻，所有功能大家放心白嫖。",
        ],
    ),
    (
        "不过缓存服务器和 AI Token 每月都有固定开销。如果它曾帮你避过坑、看过局，方便的话可以请我喝杯咖啡，顺便给服务器续口命。赞赏全凭自愿，玩得开心最重要，祝各位舰长把把顺风！",
        [
            "Running the cache server and AI tokens still brings fixed monthly costs. If it has ever helped you dodge a trap or read a match, feel free to buy me a coffee to help keep the server alive. Tipping is completely optional — having fun comes first. Fair seas, Captains!",
            "ただ、キャッシュサーバーと AI トークンには毎月固定の維持費がかかります。地雷回避や戦況把握のお役に立てていれば、サーバー維持のためコーヒー一杯おごっていただけると嬉しいです。支援は完全に任意です。楽しむのが一番、艦長の皆さんに良き戦果を！",
            "不過快取伺服器與 AI Token 每月都有固定開銷。如果它曾幫你避過坑、看過局，方便的話可以請我喝杯咖啡，順便給伺服器續口命。贊賞全憑自願，玩得開心最重要，祝各位艦長把把順風！",
        ],
    ),
    ("微信赞赏", ["WeChat Tip", "WeChat 支援", "微信贊賞"]),
    ("微信扫一扫，金额随意", ["Scan with WeChat · any amount", "WeChat でスキャン（金額自由）", "微信掃一掃，金額隨意"]),
    ("爱发电", ["Afdian", "Afdian（愛発電）", "愛發電"]),
    (
        "支持微信 / 支付宝 · 单次或按月",
        [
            "WeChat / Alipay · one-time or monthly",
            "WeChat・Alipay 対応・単発／月額",
            "支援微信 / 支付寶 · 單次或按月",
        ],
    ),
    ("前往爱发电 ›", ["Open Afdian ›", "Afdian を開く ›", "前往愛發電 ›"]),
    (
        "在浏览器打开作者的爱发电主页",
        [
            "Open the author's Afdian page in your browser",
            "ブラウザで作者の Afdian ページを開きます",
            "在瀏覽器開啟作者的愛發電主頁",
        ],
    ),
    (
        "支持国际卡 / Apple Pay / Google Pay",
        [
            "Cards / Apple Pay / Google Pay",
            "クレカ・Apple Pay・Google Pay 対応",
            "支援國際卡 / Apple Pay / Google Pay",
        ],
    ),
    (
        "在浏览器打开作者的 Buy Me a Coffee 主页",
        [
            "Open the author's Buy Me a Coffee page in your browser",
            "ブラウザで作者の Buy Me a Coffee ページを開きます",
            "在瀏覽器開啟作者的 Buy Me a Coffee 主頁",
        ],
    ),
    ("反馈 ›", ["Feedback ›", "ご意見 ›", "回饋 ›"]),
    ("收起反馈", ["Close feedback", "閉じる", "收起回饋"]),
    (
        "输入建议、吐槽或遇到的问题（最多 500 字，Ctrl+Enter 发送）",
        [
            "Share a feature idea, feedback, or bug (up to 500 chars, Ctrl+Enter to send)",
            "ご要望・ご意見・不具合を入力（最大 500 文字、Ctrl+Enter で送信）",
            "輸入建議、想法或遇到的問題（最多 500 字，Ctrl+Enter 發送）",
        ],
    ),
    (
        "会附上：程序日志、设置、版本和系统信息、游戏账号名和区服",
        [
            "Attached: app log, settings, version & OS info, player name & region",
            "添付：ログ、設定、バージョンとOS情報、プレイヤー名とサーバー",
            "會附上：程式日誌、設定、版本與系統資訊、遊戲帳號名與伺服器",
        ],
    ),
    ("今天还能发 {} 条", ["{} left today", "本日あと {} 件", "今天還能發 {} 則"]),
    ("发送", ["Send", "送信", "發送"]),
    ("正在发送…", ["Sending…", "送信中…", "正在發送…"]),
    ("已发送，编号 {}", ["Sent, ID {}", "送信済み、ID {}", "已發送，編號 {}"]),
    (
        "今天已经发了 3 条，明天再来",
        [
            "3 sent today — try again tomorrow",
            "本日は 3 件送信済みです。明日またお試しください",
            "今天已經發了 3 則，明天再來",
        ],
    ),
    (
        "没发出去：{}，文字已保留，稍后再试",
        [
            "Not sent: {} — text kept, try again later",
            "送信できませんでした：{}（入力内容は保持しています）",
            "沒發出去：{}，文字已保留，稍後再試",
        ],
    ),
    ("后台没有回应", ["no response from local service", "ローカルサービスが応答しません", "後台沒有回應"]),
    ("连不上服务器", ["cannot reach server", "サーバーに接続できません", "連不上伺服器"]),
    ("服务器暂不可用 ({})", ["server unavailable ({})", "サーバー一時利用不可 ({})", "伺服器暫時無法使用 ({})"]),
    ("无法加密反馈", ["cannot seal feedback", "暗号化できません", "無法加密回饋"]),
    ("内容超出限制", ["content exceeds limit", "サイズ上限を超えています", "內容超出限制"]),
    ("内容不能为空", ["message is empty", "内容が空です", "內容不能為空"]),
    ("字数不能超过 500 字", ["over 500 chars", "500 文字以内にしてください", "字數不能超過 500 字"]),
    ("行数不能超过 30 行", ["over 30 lines", "30 行以内にしてください", "行數不能超過 30 行"]),
    ("请 {} 秒后再试", ["wait {} s", "{} 秒後にお試しください", "請 {} 秒後再試"]),
    ("输入超 500 字或 30 行", ["over 500 chars or 30 lines", "500 文字または 30 行を超えています", "輸入超過 500 字或 30 行"]),
    ("内容序列化失败", ["failed to encode message", "内容のエンコードに失敗しました", "內容序列化失敗"]),
    ("内容超出大小限制", ["message exceeds size limit", "内容がサイズ上限を超えています", "內容超出大小限制"]),
    ("日志打包失败", ["failed to pack logs", "ログの圧縮に失敗しました", "日誌打包失敗"]),
    ("配置打包失败", ["failed to pack settings", "設定の圧縮に失敗しました", "設定打包失敗"]),
    ("日志超出大小限制", ["logs exceed size limit", "ログがサイズ上限を超えています", "日誌超出大小限制"]),
    ("请求格式不对", ["invalid request", "リクエスト形式が不正です", "請求格式不對"]),
    (
        "点击写意见或报 bug：会自动附上程序日志、设置、版本和系统信息、当前账号和区服，加密后发给作者。每天最多 3 条。",
        [
            "Send feedback or report a bug: attaches app log, settings, version/OS, and current account/region, encrypted for the author. Up to 3 per day.",
            "ご意見や不具合を送信します：ログ、設定、バージョン/OS、現在のアカウントとサーバーを暗号化して作者へ送ります（1日3件まで）。",
            "點擊寫意見或回報 bug：會自動附上程式日誌、設定、版本與系統資訊、目前帳號與伺服器，加密後發給作者。每天最多 3 則。",
        ],
    ),
    (
        "请先在「对局数据上传」弹窗点确定，再发送反馈。",
        [
            "Please confirm the upload notice dialog before sending feedback.",
            "フィードバックを送る前に、まずデータ送信の確認ウィンドウで「OK」を押してください。",
            "請先在「對局資料上傳」視窗點確定，再發送回饋。",
        ],
    ),
    ("海猴通鉴 v{} 已准备就绪", ["Potato Radar v{} is ready", "海猿図鑑 v{} の準備ができました", "海猴通鑑 v{} 已準備就緒"]),
    ("海猴通鉴 v{} 的更新内容", ["What's new in Potato Radar v{}", "海猿図鑑 v{} の更新内容", "海猴通鑑 v{} 的更新內容"]),
    ("{} 发布", ["Released {}", "{} 公開", "{} 發布"]),
    ("当前版本", ["Current", "現在のバージョン", "目前版本"]),
    ("新版本", ["New", "新バージョン", "新版本"]),
    ("更新前", ["Before", "更新前", "更新前"]),
    ("旧版", ["Older", "旧版", "舊版"]),
    ("下载 {} MB", ["{} MB download", "ダウンロード {} MB", "下載 {} MB"]),
    ("发布签名有效", ["Release signature valid", "リリース署名は有効", "發布簽章有效"]),
    ("优先 GitHub", ["GitHub first", "GitHub を優先", "優先 GitHub"]),
    ("优先加速站", ["Mirror first", "ミラーを優先", "優先加速站"]),
    ("展开所有", ["Expand all", "すべて展開", "展開所有"]),
    ("折叠所有", ["Collapse all", "すべて折りたたむ", "摺疊所有"]),
    ("{} 项更改", ["{} changes", "{} 件の変更", "{} 項更改"]),
    ("在 GitHub 上查看", ["View on GitHub", "GitHub で見る", "在 GitHub 上查看"]),
    ("重启并更新", ["Restart and update", "再起動して更新", "重新啟動並更新"]),
    ("稍后", ["Later", "後で", "稍後"]),
    ("新功能", ["New", "新機能", "新功能"]),
    ("改进", ["Improved", "改善", "改進"]),
    ("修复", ["Fixed", "修正", "修復"]),
    ("注意", ["Note", "注意", "注意"]),
];

static TABLE: LazyLock<Table> = LazyLock::new(|| {
    let mut rows: HashMap<String, [String; 3]> = serde_json::from_str(include_str!("../assets/lang.json")).unwrap_or_default();
    for (zh, to) in EXTRA {
        rows.entry((*zh).into()).or_insert_with(|| to.map(String::from));
    }
    Table::new(rows)
});

/// `{"中文": ["English", "日本語"]}`; a key with `{…}` in it is a template.
pub(crate) struct Table {
    exact: HashMap<String, [String; 3]>,
    /// The ones with the most fixed text first: the most particular wins.
    templates: Vec<Template>,
    /// Maps each template's Chinese pattern to its index in `templates` for O(1) `fmt()` lookup.
    by_zh: HashMap<String, usize>,
}
struct ParsedTo {
    pieces: Vec<String>,
    holes: Vec<String>,
    /// Pre-parsed `{@n}` (0-based index, `n.wrapping_sub(1)`).
    explicit: Vec<Option<usize>>,
    /// Pre-resolved hole indices for the common `values.len() == template.holes.len()` case.
    resolved: Vec<Option<usize>>,
}
impl ParsedTo {
    fn parse(to: &str, src_holes: &[String]) -> Self {
        let (pieces, holes) = split(to);
        Self::from_parts(pieces, holes, src_holes)
    }
    fn from_parts(pieces: Vec<String>, holes: Vec<String>, src_holes: &[String]) -> Self {
        let explicit: Vec<Option<usize>> = holes
            .iter()
            .map(|h| h.strip_prefix("{@").and_then(|s| s.strip_suffix('}')).and_then(|n| n.parse::<usize>().ok()).map(|n| n.wrapping_sub(1)))
            .collect();
        let mut used = vec![false; src_holes.len()];
        let resolved = holes
            .iter()
            .zip(&explicit)
            .map(|(hole, &exp)| {
                let at = exp
                    .or_else(|| (0..src_holes.len()).find(|&i| !used[i] && src_holes[i] == *hole))
                    .or_else(|| used.iter().position(|u| !u))
                    .filter(|&i| i < src_holes.len());
                if let Some(i) = at {
                    used[i] = true;
                }
                at
            })
            .collect();
        ParsedTo { pieces, holes, explicit, resolved }
    }
    fn fill(&self, src_holes: &[String], values: &[Cow<'_, str>]) -> String {
        let extra_len: usize = values.iter().map(|v| v.len()).sum();
        let fixed_len: usize = self.pieces.iter().map(String::len).sum();
        let mut out = String::with_capacity(fixed_len + extra_len);
        out.push_str(&self.pieces[0]);
        if values.len() == src_holes.len() {
            for (slot, piece) in self.resolved.iter().zip(&self.pieces[1..]) {
                if let Some(i) = *slot {
                    out.push_str(&values[i]);
                }
                out.push_str(piece);
            }
            return out;
        }
        let mut used = vec![false; values.len()];
        for ((hole, &exp), piece) in self.holes.iter().zip(&self.explicit).zip(&self.pieces[1..]) {
            let at = exp
                .or_else(|| (0..values.len()).find(|&i| !used[i] && src_holes.get(i).is_some_and(|sh| sh == hole)))
                .or_else(|| used.iter().position(|u| !u));
            if let Some(i) = at.filter(|&i| i < values.len()) {
                used[i] = true;
                out.push_str(&values[i]);
            }
            out.push_str(piece);
        }
        out
    }
}
struct Template {
    zh: String,
    /// The fixed text around the holes: one more than there are holes.
    pieces: Vec<String>,
    holes: Vec<String>,
    fixed_han: usize,
    min_len: usize,
    to: [String; 3],
    to_parsed: [OnceLock<ParsedTo>; 3],
    zh_parsed: OnceLock<ParsedTo>,
}

impl Table {
    pub(crate) fn new(rows: HashMap<String, [String; 3]>) -> Table {
        let (mut exact, mut templates) = (HashMap::new(), Vec::new());
        let count_han = |s: &str| s.chars().filter(|c| han(*c)).count();
        for (zh, to) in rows {
            let (pieces, holes) = split(&zh);
            if holes.is_empty() {
                exact.insert(zh, to);
            } else if pieces[1..pieces.len() - 1].iter().all(|p| !p.is_empty()) && pieces.iter().any(|p| !p.is_empty()) {
                // two holes side by side cannot be told apart, and holes alone say nothing
                let fixed_han = pieces.iter().map(|p| count_han(p)).sum();
                let min_len = pieces.iter().map(String::len).sum::<usize>() + holes.len();
                templates.push(Template {
                    zh,
                    pieces,
                    holes,
                    fixed_han,
                    min_len,
                    to,
                    to_parsed: Default::default(),
                    zh_parsed: OnceLock::new(),
                });
            }
        }
        // ties by the text itself: the rows come from a map, and the same sentence must read the same every run
        templates.sort_by_cached_key(|t| (std::cmp::Reverse(t.pieces.iter().map(|p| p.chars().count()).sum::<usize>()), t.pieces.clone()));
        let by_zh = templates.iter().enumerate().map(|(i, t)| (t.zh.clone(), i)).collect();
        Table { exact, templates, by_zh }
    }

    /// Translates the template pattern `zh` to `lang` and fills its holes with `args` verbatim.
    pub(crate) fn fmt(&self, zh: &str, args: &[&str], lang: Lang) -> String {
        let vals: Vec<Cow<'_, str>> = args.iter().map(|&a| Cow::Borrowed(a)).collect();
        if let Some(&idx) = self.by_zh.get(zh) {
            return self.templates[idx].fill_lang(lang, &vals);
        }
        #[cfg(test)]
        if lang == Lang::En && zh.chars().any(han) {
            MISSED.with_borrow_mut(|m| m.insert(zh.to_string()));
        }
        let (pieces, holes) = split(zh);
        let src = holes.clone();
        ParsedTo::from_parts(pieces, holes, &src).fill(&src, &vals)
    }

    /// `s` in `lang`; `depth` how many times a figure's own words may be looked up again.
    pub(crate) fn word<'a>(&'a self, s: &'a str, lang: Lang, depth: u8) -> Cow<'a, str> {
        self.said(s, lang, depth).0
    }

    /// `word`, and how many of the Chinese characters of `s` it still says in Chinese.
    fn said<'a>(&'a self, s: &'a str, lang: Lang, depth: u8) -> (Cow<'a, str>, usize) {
        // a ship's or a map's own name in that language is said as it is
        if lang == Lang::Zh
            || !s.chars().any(han)
            || (matches!(lang, Lang::Ja | Lang::Tw) && crate::battle::is_ship_name(s))
            || (lang == Lang::Ja && crate::battle::is_map_name(s))
        {
            return (Cow::Borrowed(s), 0);
        }
        let col = lang as usize - 1;
        if let Some(to) = self.exact.get(s) {
            return (Cow::Borrowed(&to[col]), 0);
        }
        let count = |s: &str| s.chars().filter(|c| han(*c)).count();
        if depth == 0 {
            return (Cow::Borrowed(s), count(s));
        }
        // a template whose figures are all worded wins; else the one that leaves the fewest characters in Chinese,
        // as long as it says more Chinese of its own than it leaves: `{}点{}` is no way to read a long sentence. Then
        // `a · b`, each part on its own. A figure half worded counts what it left, not nothing.
        let mut best: Option<(usize, String)> = None;
        for t in &self.templates {
            let Some(values) = t.find(s) else { continue };
            let parts: Vec<_> = values.into_iter().map(|v| self.said(v, lang, depth - 1)).collect();
            let n = parts.iter().map(|p| p.1).sum::<usize>();
            if n <= t.fixed_han && best.as_ref().is_none_or(|b| n < b.0) {
                let worded: Vec<_> = parts.into_iter().map(|p| p.0).collect();
                best = Some((n, t.fill_lang(lang, &worded)));
            }
            if n == 0 {
                break;
            }
        }
        if s.contains(" · ") && best.as_ref().is_none_or(|b| b.0 > 0) {
            let parts: Vec<_> = s.split(" · ").map(|p| self.said(p, lang, depth - 1)).collect();
            let n = parts.iter().map(|p| p.1).sum::<usize>();
            if best.as_ref().is_none_or(|b| n < b.0) {
                best = Some((n, parts.into_iter().map(|p| p.0).collect::<Vec<_>>().join(" · ")));
            }
        }
        // sentences put together (a day's few lines), then, if that still leaves Chinese, clauses or a list
        // (`战列、巡洋线输了，驱逐线赢了`): each on its own, an English one ended the English way
        for ends in [&['。', '；'][..], &['，', '、'][..]] {
            if !s.trim_end_matches(ends).contains(ends) || best.as_ref().is_some_and(|b| b.0 == 0) {
                continue;
            }
            let parts: Vec<_> = s.split_inclusive(ends).map(|p| {
                let (body, end) = p.strip_suffix(ends).map_or((p, ""), |b| (b, &p[b.len()..]));
                (self.said(body, lang, depth - 1), end)
            }).collect();
            let n = parts.iter().map(|p| p.0 .1).sum::<usize>();
            if best.as_ref().is_none_or(|b| n < b.0) {
                let said = parts.iter().map(|((w, _), end)| match (lang, *end) {
                    (Lang::En, "") => w.to_string(),
                    (Lang::En, "。") => format!("{}. ", w.trim_end_matches('.')),
                    (Lang::En, "；") => format!("{}; ", w.trim_end_matches(['.', ';'])),
                    (Lang::En, _) => format!("{}, ", w.trim_end_matches(['.', ','])),
                    (Lang::Ja, "，") => format!("{w}、"),
                    _ => format!("{w}{end}"),
                });
                best = Some((n, said.collect::<String>().trim_end().to_string()));
            }
        }
        best.map_or((Cow::Borrowed(s), count(s)), |b| (Cow::Owned(b.1), b.0))
    }
}

impl Template {
    /// What fills each hole when `s` is this template filled in.
    fn find<'a>(&self, s: &'a str) -> Option<Vec<&'a str>> {
        if s.len() < self.min_len {
            return None;
        }
        let last = self.pieces.len() - 1;
        let rest = s.strip_prefix(self.pieces[0].as_str())?;
        let mut rest = rest.strip_suffix(self.pieces[last].as_str())?;
        if last == 1 {
            return (!rest.is_empty()).then(|| vec![rest]);
        }
        let mut values = Vec::with_capacity(last);
        for piece in &self.pieces[1..last] {
            let at = rest.find(piece.as_str())?;
            // a hole left empty is another sentence: `我方{} {}` is not `我方 大和`
            if at == 0 {
                return None;
            }
            values.push(&rest[..at]);
            rest = &rest[at + piece.len()..];
        }
        if rest.is_empty() {
            return None;
        }
        values.push(rest);
        Some(values)
    }

    fn parsed(&self, lang: Lang) -> &ParsedTo {
        if lang == Lang::Zh {
            self.zh_parsed.get_or_init(|| ParsedTo::from_parts(self.pieces.clone(), self.holes.clone(), &self.holes))
        } else {
            let col = lang as usize - 1;
            self.to_parsed[col].get_or_init(|| ParsedTo::parse(&self.to[col], &self.holes))
        }
    }

    /// `to` with the values put in its holes: `{@2}` is the second hole of the Chinese, any other hole the next one
    /// written the same way, else the next one not used yet.
    fn fill_lang(&self, lang: Lang, values: &[Cow<'_, str>]) -> String {
        self.parsed(lang).fill(&self.holes, values)
    }
}

/// The fixed pieces of a format string and its holes (`{}`, `{name}`, `{:.1}`, `{@2}`); `{{` and `}}` are braces.
fn split(s: &str) -> (Vec<String>, Vec<String>) {
    let (mut pieces, mut holes, mut piece) = (Vec::new(), Vec::new(), String::new());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '{' if chars.peek() == Some(&'{') => {
                chars.next();
                piece.push('{');
            }
            '}' if chars.peek() == Some(&'}') => {
                chars.next();
                piece.push('}');
            }
            '{' => {
                let mut hole = String::from("{");
                for c in chars.by_ref() {
                    hole.push(c);
                    if c == '}' {
                        break;
                    }
                }
                pieces.push(std::mem::take(&mut piece));
                holes.push(hole);
            }
            c => piece.push(c),
        }
    }
    pieces.push(piece);
    (pieces, holes)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn table() -> Table {
        let rows = [
            ("胜", ["W", "勝"]),
            ("逆风", ["Uphill", "逆風"]),
            ("按分房该赢 {} 局，实际赢了 {} 局", ["MM said {} wins, you got {}", "期待 {} 勝、実際 {} 勝"]),
            ("{who} 只打出该打的 {:.0}%", ["{who} did just {:.0}% of par", "{who}は期待の{:.0}%だけ"]),
            ("{}线{word}", ["{word} on the {} flank", "{}側で{word}"]),
            ("第 {} 帧和第 {} 帧", ["frame {@2} before {@1}", "{}と{}"]),
            ("{}{why}", ["x", "x"]),
            ("{}：{}", ["{}: {}", "{}：{}"]),
            ("没打开：{why}", ["Can't open: {why}", "開けない：{why}"]),
        ];
        // Traditional Chinese: the key itself, enough for the matching
        Table::new(rows.into_iter().map(|(k, [en, ja])| (k.to_string(), [en.into(), ja.into(), k.into()])).collect())
    }

    #[test]
    fn words_and_sentences_are_looked_up() {
        let t = table();
        assert_eq!(t.word("胜", Lang::En, 2), "W");
        assert_eq!(t.word("胜", Lang::Zh, 2), "胜");
        assert_eq!(t.word("按分房该赢 5.2 局，实际赢了 7 局", Lang::En, 2), "MM said 5.2 wins, you got 7");
        assert_eq!(t.word("按分房该赢 5.2 局，实际赢了 7 局", Lang::Ja, 2), "期待 5.2 勝、実際 7 勝");
        // a figure that is a word is looked up too; holes are put back by their names, and by `{@n}`
        assert_eq!(t.word("逆风线胜", Lang::En, 2), "W on the Uphill flank");
        assert_eq!(t.word("第 3 帧和第 9 帧", Lang::En, 2), "frame 9 before 3");
        // the more particular template wins over `{}：{}`; one that would leave Chinese in a figure loses to one that
        // does not, else it is the best there is unless it leaves more Chinese than it has of its own
        assert_eq!(t.word("没打开：逆风", Lang::En, 2), "Can't open: Uphill");
        assert_eq!(t.word("别：胜", Lang::En, 2), "别: W");
        assert_eq!(t.word("没打开：别的", Lang::En, 2), "Can't open: 别的");
        assert_eq!(t.word("别的：胜", Lang::En, 2), "别的：胜");
        assert_eq!(t.word("逆风线赢了", Lang::En, 2), "逆风线赢了");
        // sentences one by one
        assert_eq!(t.word("胜。逆风；没打开：逆风。", Lang::En, 2), "W. Uphill; Can't open: Uphill.");
        assert_eq!(t.word("胜。逆风；没打开：逆风。", Lang::Ja, 2), "勝。逆風；開けない：逆風。");
        // parts of `a · b`, and what is not in the table stays
        assert_eq!(t.word("胜 · 逆风 · 12.3k", Lang::En, 2), "W · Uphill · 12.3k");
        assert_eq!(t.word("Missouri", Lang::En, 2), "Missouri");
        assert_eq!(t.word("不在表里", Lang::Ja, 2), "不在表里");
    }

    #[test]
    fn format_strings_split_into_pieces_and_holes() {
        assert_eq!(split("{a} 和 {:.1}s{{x}}"), (vec!["".into(), " 和 ".into(), "s{x}".into()], vec!["{a}".into(), "{:.1}".into()]));
    }

    /// 拐点's rows, as view::focus::cause and turns write them, read whole in the real table.
    #[test]
    fn swing_causes_are_translated_whole() {
        let rows = ["敌方 Musashi 血量 67%→21%", "敌方 Bismarck 血量 100%→20%(刚点亮) 等", "我方 Salem 沉了 等", "我方 Takahashi 被秒(100%血)"];
        for row in rows {
            set(Lang::En);
            assert!(!t(row).chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "en: {row} → {}", t(row));
            set(Lang::Ja);
            assert!(["血量", "刚", "敌方", "我方", "等"].iter().all(|w| !t(row).contains(w)), "ja: {row} → {}", t(row));
            set(Lang::Tw);
            assert!(["刚", "敌"].iter().all(|w| !t(row).contains(w)), "tw: {row} → {}", t(row));
        }
        // the side is not `我方{} {}` with a hole left empty; a ship named in kanji is a name, not Chinese left over
        set(Lang::En);
        assert_eq!(t("我方 Izumo 沉了"), "Ally Izumo sunk");
        set(Lang::Ja);
        assert_eq!(t("敌方 五ヶ瀬 沉了"), "敵 五ヶ瀬 沈没");
        set(Lang::Tw);
        assert_eq!(t("我方 諸葛巧思 被秒(100%血)"), "我方 諸葛巧思 被秒(100%血)");
        assert_eq!(t("敌方 諸葛巧思 血量 80%→10%(刚点亮)"), "敵方 諸葛巧思 血量 80%→10%(剛點亮)");
        set(Lang::Zh);
    }

    #[test]
    fn fmt_translates_pattern_and_keeps_args_verbatim() {
        for (lang, expected_tag, expected_person, expected_ranked) in [
            (Lang::Zh, "删掉「亚服开黑车队分组」这组", "从小本本删除 戦艦大和の艦長さん", "删掉「排位」这组"),
            (Lang::En, "Delete group \"亚服开黑车队分组\"", "Remove 戦艦大和の艦長さん from notebook", "Delete group \"排位\""),
            (Lang::Ja, "グループ「亚服开黑车队分组」を削除", "戦艦大和の艦長さん をメモ帳から削除", "グループ「排位」を削除"),
            (Lang::Tw, "刪掉「亚服开黑车队分组」這組", "從小本本刪除 戦艦大和の艦長さん", "刪掉「排位」這組"),
        ] {
            set(lang);
            assert_eq!(fmt("删掉「{}」这组", &["亚服开黑车队分组"]), expected_tag);
            assert_eq!(fmt("从小本本删除 {}", &["戦艦大和の艦長さん"]), expected_person);
            assert_eq!(fmt("删掉「{}」这组", &["排位"]), expected_ranked);
        }
        set(Lang::Zh);
    }

    #[test]
    fn pre_parsed_template_matches_and_lazy_caches_per_lang() {
        let mut rows = HashMap::new();
        rows.insert(
            "第 {} 帧和第 {} 帧".to_string(),
            ["frame {@2} before {@1}".into(), "{}と{}".into(), "第 {} 影格與第 {} 影格".into()],
        );
        rows.insert("{who} 命中 {n} 次".to_string(), ["{n} hits by {who} ({@0}/{@9})".into(), "{who}が{n}回".into(), "{who} 命中 {n} 次".into()]);
        let tbl = Table::new(rows);
        let idx = tbl.by_zh["第 {} 帧和第 {} 帧"];
        assert!(tbl.templates[idx].to_parsed[0].get().is_none());
        assert_eq!(tbl.fmt("第 {} 帧和第 {} 帧", &["3", "9"], Lang::En), "frame 9 before 3");
        assert!(tbl.templates[idx].to_parsed[0].get().is_some());
        assert!(tbl.templates[idx].to_parsed[1].get().is_none());
        assert_eq!(tbl.fmt("第 {} 帧和第 {} 帧", &["3", "9"], Lang::Zh), "第 3 帧和第 9 帧");
        // mismatched arg counts and out-of-range {@n} fall back without panicking
        assert_eq!(tbl.fmt("{who} 命中 {n} 次", &["Alice", "4"], Lang::En), "4 hits by Alice (/)");
        assert_eq!(tbl.fmt("{who} 命中 {n} 次", &["Alice"], Lang::En), "Alice hits by  (/)");
        assert_eq!(tbl.fmt("{who} 命中 {n} 次", &["Alice", "4", "extra"], Lang::Ja), "Aliceが4回");
        // unknown template pattern falls back to formatting `zh` verbatim
        assert_eq!(tbl.fmt("未知 {} -> {}", &["a", "b"], Lang::En), "未知 a -> b");
    }

    #[test]
    fn bounded_cache_evicts_fifo_and_respects_byte_cap() {
        let mut cache = BoundedCache::new(3, 24);
        cache.insert(Lang::En, "甲", "one"); // 3 + 3 = 6
        cache.insert(Lang::En, "乙", "two"); // 6 + 6 = 12
        cache.insert(Lang::Ja, "甲", "いち"); // 3 + 6 = 9 -> total 21
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(Lang::En, "甲"), Some("one"));
        assert_eq!(cache.get(Lang::Ja, "甲"), Some("いち"));
        // 4th entry exceeds max_entries (3) -> oldest (En, "甲") evicted
        cache.insert(Lang::Tw, "丙", "三"); // 3 + 3 = 6 -> evict En:"甲" (21-6+6=21)
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(Lang::En, "甲"), None);
        assert_eq!(cache.get(Lang::En, "乙"), Some("two"));
        assert_eq!(cache.get(Lang::Ja, "甲"), Some("いち"));
        assert_eq!(cache.get(Lang::Tw, "丙"), Some("三"));
        // oversized entry (> 24 bytes) is ignored without clearing existing entries
        cache.insert(Lang::En, "长", "012345678901234567890123");
        assert_eq!(cache.len(), 3);
        assert_eq!(cache.get(Lang::En, "乙"), Some("two"));
        // byte-cap eviction: adding 12 bytes to 21 evicts oldest until <= 24
        cache.insert(Lang::En, "丁", "123456789"); // 3 + 9 = 12
        assert!(cache.bytes <= 24);
        assert_eq!(cache.get(Lang::En, "乙"), None);
        assert_eq!(cache.get(Lang::En, "丁"), Some("123456789"));
        // updating existing key updates value and stays within cap
        cache.insert(Lang::En, "丁", "abcdefghi");
        assert_eq!(cache.get(Lang::En, "丁"), Some("abcdefghi"));
        assert!(cache.bytes <= 24);
        // zero-entry cache stores nothing
        let mut zero = BoundedCache::new(0, 24);
        zero.insert(Lang::En, "甲", "one");
        assert_eq!(zero.len(), 0);
    }
}
