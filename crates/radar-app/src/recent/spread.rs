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

/// more than won, otherwise].
pub const LEAN_COPY: [[[&str; 2]; 5]; 7] = [
    [
        ["发牌员今天挺老实，这口锅得自己背", "分房公道还略吃亏，赢的全是硬实力"],
        ["分房几乎均势，输了纯是今天手冷", "局局五五开，赢多输少全靠手艺"],
        ["今天分房真公道，输了赖不着发牌员", "纯均势局稳稳吃肉，水表自己会说话"],
        ["发牌员悄悄递梯子，你自己没爬上去", "分房公道略偏你，稳稳吃肉"],
        ["分房还偏你一点，硬生生打成惜败", "公平局里赢麻了，水平摆在这"],
    ],
    [
        ["局局纸面差一截，小刀割肉真坐牢", "小逆风一路打穿，这点阻力不够看"],
        ["分房稍压你，手也没跟上", "分房稍微刁难一下，顺手就给破局"],
        ["有来有回的分房，输在自己没抓住", "发牌员小试牛刀，被你轻松化解"],
        ["小优局没打出来，回头查查自己水表", "分房刚给点顺风，你就直接带飞节奏"],
        ["全天顺水行舟，自己偏把舵打歪了", "局局小优稳稳收割，今天体验拉满"],
    ],
    [
        ["局局小劣，温水煮青蛙", "发牌员成心压胜率，被你反手踢翻"],
        ["逆风局扎堆上门，打得血压蹭蹭涨", "偏压分房硬打赢，这波纯属带飞局"],
        ["赢的局不够赔的，发牌员太会拉扯", "顺风带节奏，逆风扛得住"],
        ["分房把肉端嘴边，你光顾着逛街了", "偏顺分房火力全开，把把吃肉爽翻"],
        ["发牌员给你铺红毯，你非往鱼雷里撞", "发牌员今天够意思，躺着也能赚大肉"],
    ],
    [
        ["实打实进了制裁局，怎么打都在坐牢", "发牌员使劲按头，愣被你反手翻盘"],
        ["发牌员给的甜头都不够交维修费", "分房偏压算什么，照样把对面打服"],
        ["上把吃肉下把坐牢，合着白忙", "大起大落全盘兜住，过山车当游船坐"],
        ["顺风多吹了会儿，直接撞山了", "顺风局给得多，吃肉吃到撑"],
        ["系统喂饭喂到嘴边，愣是全给吐了", "把把顺风像逛鱼塘，躺着也能笑出声"],
    ],
    [
        ["点的随机战，排的牢房号", "被制裁一天还赢多，逆天改命"],
        ["天胡是试用的，制裁是包月的", "发牌员玩命压你，照样被你反手带飞"],
        ["天胡和天崩对冲，最后只剩心态爆炸", "天胡平推天崩硬扛，两边都让你赢麻"],
        ["躺赢局没少排，躺姿可能不对", "发牌员重手偏心，咱顺势把鱼塘清干"],
        ["保送局都给你输穿，发牌员彻底无语", "发牌员追着喂天胡，躺赢也是真本事"],
    ],
    [
        ["战斗按钮改成入狱得了", "局局天崩还赢多，你才是发牌员"],
        ["天胡刚读完条，天崩又续费了", "发牌员把把上难度，偏偏你越战越勇"],
        ["天堂地狱连着切，血压直接干到顶", "坐完地狱坐火箭，稳稳下车还赚翻了"],
        ["天胡局当主食，愣是吃出饥荒", "满手大优局肆意收割，对面全是经验包"],
        ["分房抬着你冲终点，你半路自己跳海", "今天像进了高级鱼塘，闭着眼都能赢"],
    ],
    [
        ["WG把你挂黑名单了，绝望到想笑", "局局败局已定你还赢多，离谱"],
        ["被系统按在海底摩擦，快下线护血压", "硬从地狱分房抢胜率，这技术没得挑"],
        ["天胡天崩轮着炸，损管救不了血压", "极端分房乱流里称王，稳得不像凡人"],
        ["发牌员快替你开炮了，还是没赢下来", "天胡砸脸配猛输出，胜率直接坐火箭"],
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
