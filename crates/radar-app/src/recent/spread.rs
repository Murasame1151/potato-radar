//! words and the line on how many wins the rooms gave. The judging (bands, cells) is the core's; this only says it.
use super::*;

/// A card's `lean`, as `radar_core::recent::summary::Lean` sends it.
#[derive(Deserialize, Clone, Copy, Default, Debug, PartialEq)]
#[serde(default)]
pub struct Lean {
    pub n: u32,
    /// 制裁分 A, 躺赢分 B.
    pub punish: f64,
    pub carry: f64,
    /// 偏心度 R, 0..1.
    pub spread: f64,
    pub bias: f64,
    pub net: f64,
    /// [row 1..=7, column 1..=5]; `None` under three battles.
    pub cell: Option<[u8; 2]>,
    /// Wins the rooms gave, the wins, and how far the wins stray by chance.
    pub expected: f64,
    pub wins: u32,
    pub sd: f64,
}

/// Up to this many battles a cell's line says it rests on few.
const FEW_UP_TO: u32 = 5;

/// than won, otherwise].
pub const LEAN_COPY: [[[&str; 2]; 5]; 7] = [
    [
        ["发牌员今天挺老实，这口锅得自己背", "分房公道还略吃亏，赢的全是硬实力"],
        ["分房几乎均势，输了纯是今天手冷", "这点小劣，还用喊大腿？"],
        ["今天分房真公道，输了赖不着发牌员", "纯均势局稳稳吃肉，水表自己会说话"],
        ["分房够意思了，我差点意思", "均势微顺绝不翻车，稳如老舰长"],
        ["发牌员稍微放点水，愣是没游过去", "借了点顺风，赢得挺像回事"],
    ],
    [
        ["小劣也能叠伤害是吧", "小逆风一路打穿，这点阻力不够看"],
        ["逆风局稍多就崩，抗压还得再练练", "微微受阻反倒带飞，这就是大腿成色"],
        ["小亏小赚，怎么就我赔本", "顺风稳赢逆风能扛，今天就是稳"],
        ["略占上风，愣是打成了下风", "顺风绝不手软，稳稳把胜率揣兜里"],
        ["局局小优还能输多，今天操作真下饭", "局局小优稳稳收割，今天体验拉满"],
    ],
    [
        ["局局小劣，温水煮青蛙", "小劣分房当热身，紫表成色藏不住"],
        ["逆风局扎堆上门，打得血压蹭蹭涨", "偏压分房硬打赢，这波纯属带飞局"],
        ["赢的局不够赔的，发牌员太会拉扯", "顺风带节奏，逆风扛得住"],
        ["分房把肉端嘴边，你光顾着逛街了", "顺风局打出海王味，裸经验场场霸榜"],
        ["一路顺风都能翻车，真把好牌打稀碎", "把把顺风毫不手软，对面只剩拖刀份"],
    ],
    [
        ["实打实进了制裁局，怎么打都在坐牢", "顶着系统制裁硬赢，你就是全队大腿"],
        ["躺赢偶尔来，坐牢倒是常客", "制裁多过福利照样赢，纯纯海王水平"],
        ["分房今天仰卧起坐，折腾完还亏胜率", "顺风跟我推，逆风有我扛"],
        ["大半福利局还输，优势翻车成日常了", "顺风居多，正好给我刷紫"],
        ["系统喂饭喂到嘴边，愣是全给吐了", "把把顺风像逛鱼塘，躺着也能笑出声"],
    ],
    [
        ["纯纯单方面制裁，建议直接交工单", "天崩开局硬生生翻盘，紫表仙人下凡"],
        ["这匹配拿你当配平工具，快下线保命吧", "重度逆风照样杀穿，今天你就是海王"],
        ["吃肉赶不上趟，坐牢全勤", "能躺的我躺，该带的我真带"],
        ["躺赢局没少排，躺姿可能不对", "大腿分我这边，结果我更粗"],
        ["满手天胡，我打出了满屏过穿", "大腿都在我家，肉还让我抢了"],
    ],
    [
        ["战斗按钮改成入狱得了", "单人硬扛全队胜率，彩表大佬不过如此"],
        ["从头坐牢到尾，今天还是趁早关游戏", "牢坐得多了，越狱都能带团了"],
        ["天堂地狱连着切，血压直接干到顶", "局局拉扯到极致，唯独你赢到最后"],
        ["躺赢占大头，我躺到了水底", "顺风局抢输出，绝境局抢风头"],
        ["发牌员抬我上分，我挂倒挡", "今天像进了高级鱼塘，闭着眼都能赢"],
    ],
    [
        ["WG把你挂黑名单了，绝望到想笑", "地狱制裁都按不住，真就逆天改命呗"],
        ["天胡得靠开箱，天崩登录就送", "满屏绝境照样赢多，直接把系统打沉默"],
        ["天胡天崩轮着炸，损管救不了血压", "极端分房乱流里称王，稳得不像凡人"],
        ["发牌员快替你开炮了，还是没赢下来", "顺风局打出无双割草感，爽到不想下线"],
        ["系统跪着送分都送不赢，真乃翻车之王", "今天就是WG亲选之子，呼吸都在上分"],
    ],
];

/// The four tiles under a card's rooms (user 2026-12-14: "这几个就行"; names and hover lines picked from
pub const LEAN_TILES: [(&str, &str); 4] = [
    ("分房波动", "每局两边实力平均差多远，不管谁占优；越小越五五开，越大局越一边倒。"),
    ("整体优劣", "顺风和逆风抵消后的总体结果，相当于每局净占优或吃亏这么多；正顺负逆。"),
    ("预期 / 实赢", "左边是按分房本来该赢的局数，右边是你实际赢的局数，越超左边打得越好。"),
    ("超出预期", "实际比预期多赢或少赢的程度，含实力和运气；±1σ内算正常，超±2σ算明显。"),
];

/// `−16%` of the net lean, `0%` when it rounds to nothing.
pub fn net_text(l: &Lean) -> String {
    let net = (l.net * 100.0).round();
    if net == 0.0 { "0%".into() } else { format!("{}{}%", if net < 0.0 { "−" } else { "+" }, net.abs()) }
}

/// The tiles' figures, in `LEAN_TILES`' order: `50%`, `−8%`, `4.3 / 6`, `+1.2σ`.
pub fn lean_figures(l: &Lean) -> [String; 4] {
    let signed = |v: f64, unit: &str| if v.abs() < 0.05 { format!("0{unit}") } else { format!("{}{:.1}{unit}", if v < 0.0 { "−" } else { "+" }, v.abs()) };
    [
        spread_text(l),
        net_text(l),
        format!("{:.1} / {}", l.expected, l.wins),
        if l.sd > 0.0 { signed((f64::from(l.wins) - l.expected) / l.sd, "σ") } else { "—".into() },
    ]
}

/// `53%` of the spread.
pub fn spread_text(l: &Lean) -> String {
    format!("{}%", (l.spread * 100.0).round())
}

/// More losses than wins in a card: the cell's line mocks, else it brags (draws are neither).
pub fn lost_more(c: &Card) -> bool {
    let losses = c.rows.iter().filter(|r| r.win == 0 && r.v != "draw").count();
    losses > c.rows.iter().filter(|r| r.win == 1).count()
}

/// The cell's line, `（局数少，仅供参考）` after it on few battles; `None` under three.
pub fn cell_line(l: &Lean, lost_more: bool) -> Option<String> {
    let [row, col] = l.cell?;
    let line = LEAN_COPY[usize::from(row.clamp(1, 7)) - 1][usize::from(col.clamp(1, 5)) - 1][usize::from(!lost_more)];
    Some(if l.n <= FEW_UP_TO { format!("{line}（局数少，仅供参考）") } else { line.to_string() })
}

/// `按分房该赢 4.3 局，实际赢了 6 局，跟预期差不多。`: within one σ about even, two σ more or fewer by a lot.
pub fn due_line(l: &Lean) -> Runs {
    let (t, b) = (|s: &str| (s.to_string(), false), |s: String| (s, true));
    let mut r = vec![t("按分房该赢 "), b(format!("{:.1}", l.expected)), t(" 局，实际赢了 "), b(l.wins.to_string()), t(" 局")];
    if l.cell.is_some() {
        let d = f64::from(l.wins) - l.expected;
        let sd = l.sd.max(1e-9);
        r.push(t(if d.abs() < sd {
            "，跟预期差不多"
        } else if d.abs() < 2.0 * sd {
            if d > 0.0 { "，比预期多赢一点" } else { "，比预期少赢一点" }
        } else if d > 0.0 {
            "，多赢了不少"
        } else {
            "，少赢了不少"
        }));
    }
    r.push(t("。"));
    r
}
