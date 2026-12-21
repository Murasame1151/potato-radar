//! What a battle and a day are called, why, and the sentences under the charts.
use super::*;

/// The five looks of a verdict tag.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Tone {
    StrongWin,
    Win,
    Loss,
    StrongLoss,
    Neutral,
}
impl Tone {
    /// Background and text.
    pub fn colors(self) -> (u32, u32) {
        match self {
            Tone::StrongWin => (WIN_GREEN, 0xffffff),
            Tone::Win => (0xe3f0ea, WIN_GREEN),
            Tone::Loss => (0xf7e6e6, LOSS_RED),
            Tone::StrongLoss => (LOSS_RED, 0xffffff),
            Tone::Neutral => (0xeceef0, 0x3d4650),
        }
    }
}

/// A battle's verdict key: its label and tone.
pub(super) const BATTLE: [(&str, &str, Tone); 24] = [
    ("miracle", "绝境翻盘", Tone::StrongWin),
    ("turned", "力挽狂澜", Tone::StrongWin),
    ("hard_carry", "海王附体", Tone::StrongWin),
    ("carry", "带飞局", Tone::StrongWin),
    ("sudden_win", "躺赢局", Tone::Win),
    ("steamroll", "平推局", Tone::Win),
    ("feast", "吃肉局", Tone::Win),
    ("carried", "被带赢", Tone::Win),
    ("easy", "顺风局", Tone::Win),
    ("win", "稳稳拿下", Tone::Win),
    ("thrown", "优势翻车", Tone::Loss),
    ("tried", "带不动", Tone::Loss),
    ("instant", "暴毙局", Tone::StrongLoss),
    ("sudden", "猝死局", Tone::StrongLoss),
    ("blame", "背锅局", Tone::StrongLoss),
    ("steamrolled", "被速通", Tone::Loss),
    ("collapse", "速崩局", Tone::Loss),
    ("fed", "逛街局", Tone::StrongLoss),
    ("rigged", "制裁局", Tone::Loss),
    ("dmg_loss", "高伤白打", Tone::Loss),
    ("helpless", "纯坐牢", Tone::Loss),
    ("close", "惜败局", Tone::Loss),
    ("loss", "没打过", Tone::StrongLoss),
    ("draw", "平局", Tone::Neutral),
];
/// A day's verdict key: its label, what it means and its tone.
const DAY: [(&str, &str, &str, Tone); 13] = [
    ("few", "小打两把", "不到3场。", Tone::Neutral),
    ("streak_down", "一跪到底", "连败过5场以上。", Tone::StrongLoss),
    ("streak_up", "赢麻了", "连胜过8场以上。", Tone::StrongWin),
    ("great", "今天吃肉", "胜率65%以上，PR满1550。", Tone::StrongWin),
    ("carried", "一路躺赢", "胜率满65%，但PR不到1550。", Tone::Win),
    ("sweet_then_sour", "高开低走", "前半段胜率比后半段高35个点以上。", Tone::Loss),
    ("warming_up", "渐入佳境", "前半段胜率比后半段低35个点以上。", Tone::Win),
    ("good", "小赢一手", "胜率55%到65%。", Tone::Win),
    ("even", "输输赢赢", "胜率45%到55%。", Tone::Neutral),
    ("rigged", "被制裁了", "胜率不到45%，分房波动满10%且偏逆风。", Tone::Loss),
    ("tried", "带不动", "胜率不到45%，但PR满1750。", Tone::Loss),
    ("bad", "今天坐牢", "胜率不到45%，PR在1100到1750。", Tone::Loss),
    ("tilt", "该歇了", "胜率不到45%，PR不到1100。", Tone::StrongLoss),
];

/// An unknown key shows itself, neutral.
pub fn battle_label(key: &str) -> &str {
    BATTLE.iter().find(|b| b.0 == key).map_or(key, |b| b.1)
}
pub fn battle_tone(key: &str) -> Tone {
    BATTLE.iter().find(|b| b.0 == key).map_or(Tone::Neutral, |b| b.2)
}
/// The full label, `今天爽吃` included; see `day_tag` for what a row shows.
pub fn day_label(key: &str) -> &str {
    DAY.iter().find(|d| d.0 == key).map_or(key, |d| d.1)
}
pub fn day_tone(key: &str) -> Tone {
    DAY.iter().find(|d| d.0 == key).map_or(Tone::Neutral, |d| d.3)
}
/// "今天…" only on today's row, and not there either at 480 and under.
pub fn day_tag(key: &str, today: bool, narrow: bool) -> &str {
    let l = day_label(key);
    if today && !narrow { l } else { l.strip_prefix("今天").unwrap_or(l) }
}
pub fn day_tip(key: &str) -> String {
    format!("这段时间{}", DAY.iter().find(|d| d.0 == key).map_or("", |d| d.2))
}

/// Why a battle got its verdict: the condition that fired, with its own numbers.
pub fn reason(b: &Brief) -> String {
    let x = |v: Option<f64>| format!("{:.1}", v.unwrap_or(0.0));
    let at = |s: Option<f64>| s.map_or("–".into(), mmss);
    // without the team size (older answers) nobody is in the last ranks
    let last = b.team_n.is_some_and(|n| radar_core::recent::verdict::is_bottom(&b.mode, b.rank as usize, n as usize));
    let bottom_n = b.team_n.map_or(4, |n| radar_core::recent::verdict::bottom_count(&b.mode, n as usize));
    let pair = |p: Option<[u32; 2]>, i: usize| p.map_or("–".into(), |p| p[i].to_string());
    let (rank, life) = (b.rank, mmss(b.life));
    match b.v.as_str() {
        "miracle" => format!("赢了，4 分钟后胜率最低到 {}，绝境翻盘。", pc(b.pmin)),
        "turned" => format!("赢了，胜率曾跌到 {}，裸经验第 {rank} 硬扛回来。", pc(b.pmin)),
        // user, 2026-12-16: "才区区-46%"
        "hard_carry" => format!("赢了，分房优劣才区区 {}，你经验全队第一硬C下来。", lean(b.wo)),
        "carry" => "赢了，全队经验拿第一。".into(),
        "sudden_win" => format!("赢了，你 {life} 就沉，躺的。"),
        "steamroll" => format!("赢了，{} 速推，剩 {} 比 {}。", at(b.duration), pair(b.left, 0), pair(b.left, 1)),
        "feast" if rank <= 3 => format!("赢了，队内经验打到第 {rank}。"),
        "feast" if b.dr.is_some_and(|d| d >= 1.5) => format!("赢了，伤害打到同船平均 {} 倍。", x(b.dr)),
        "feast" => format!("赢了，带走 {} 条船。", b.kills),
        "carried" if last => match bottom_n {
            2 => format!("赢了，裸经验排第 {rank}（倒数两名），躺赢。"),
            4 => format!("赢了，裸经验排第 {rank}（倒数四名），躺赢。"),
            n => format!("赢了，裸经验排第 {rank}（倒数 {n} 名），躺赢。"),
        },
        "carried" if b.dr.is_some() => format!("赢了，但伤害才同船平均 {} 倍。", x(b.dr)),
        "carried" => "赢了，躺赢。".into(),
        "easy" if b.wo.is_some_and(|w| w >= 0.7) => format!("赢了，分房优劣 {}，开局就顺风。", lean(b.wo)),
        "easy" => format!("赢了，4 分钟后胜率一直没低于 {}。", pc(b.pmin)),
        "win" => "赢了，正常发挥。".into(),
        "thrown" => format!("输了，胜率到过 {}，翻车了。", pc(b.pmax)),
        "tried" => format!("输了，经验排第 {rank} 尽力了。"),
        "instant" => format!("输了，才 {life} 就白给了。"),
        "sudden" if b.dr.is_some() => format!("输了，{life} 就白给了，伤害仅同船场均 {} 倍。", x(b.dr)),
        "sudden" => format!("输了，{life} 就白给了。"),
        "blame" => "输了，这局背了战犯，比同水平沉得早很多、没打出作用。".into(),
        "steamrolled" => format!("输了，{} 速崩，剩 {} 比 {}。", at(b.duration), pair(b.left, 0), pair(b.left, 1)),
        "collapse" => format!("输了，前 7 分钟我方沉了 {} 条，敌方只沉 {} 条。", pair(b.lost7, 0), pair(b.lost7, 1)),
        "fed" if last => match bottom_n {
            2 => format!("输了，队内经验排第 {rank}，掉到倒数两名了。"),
            4 => format!("输了，队内经验排第 {rank}，掉到倒数四名了。"),
            n => format!("输了，队内经验排第 {rank}，掉到倒数 {n} 名了。"),
        },
        "fed" if b.dr.is_some() => format!("输了，伤害才打到同船平均 {} 倍。", x(b.dr)),
        "fed" => "输了，没打出作用。".into(),
        "rigged" => format!("输了，开局分房优劣才 {}。", lean(b.wo)),
        "dmg_loss" => format!("输了，伤害打了同船平均 {} 倍，可队内经验只排第 {rank}。", x(b.dr)),
        "helpless" => format!("输了，4 分钟后胜率最高也就 {}。", pc(b.pmax)),
        "close" => "输了，打到快结束还在五五开。".into(),
        "loss" => "输了，正常一局。".into(),
        "draw" => "平局。".into(),
        _ => String::new(),
    }
}

/// Text with some of it bold: (text, bold).
pub type Runs = Vec<(String, bool)>;

/// The sentences under a day's chart: the rooms counted, the grid cell's line, then the wins the rooms gave against
pub fn say(c: &Card) -> Runs {
    let k: Vec<&Brief> = c.rows.iter().filter(|r| r.wo.is_some() && !r.is_draw()).collect();
    let bad: Vec<&&Brief> = k.iter().filter(|r| r.wo.is_some_and(|w| w < 0.45)).collect();
    let good: Vec<&&Brief> = k.iter().filter(|r| r.wo.is_some_and(|w| w > 0.55)).collect();
    let bw = bad.iter().filter(|r| r.win == 1).count();
    let gl = good.iter().filter(|r| r.win == 0).count();
    let (t, b) = (|s: &str| (s.to_string(), false), |n: usize| (n.to_string(), true));
    let mut r = vec![b(bad.len()), t(" 局逆风，拿下 "), b(bw), t(" 局；")];
    r.extend([b(good.len()), t(" 局顺风，")]);
    if gl > 0 {
        r.extend([t("输掉 "), b(gl), t(" 局。")]);
    } else {
        r.push(t("输掉 0 局。"));
    }
    if let Some(l) = &c.lean {
        if let Some(line) = cell_line(l, lost_more(c)) {
            r.push(t(&format!("{line}。")));
        }
        r.extend(due_line(l));
    }
    r
}

/// The day chart's subtitle: `12-11 · 分房波动 **53%** · 整体优劣 **−16%**`.
pub fn lean_line(place: &str, lean: Option<&Lean>) -> Runs {
    let Some(l) = lean else { return vec![(place.to_string(), false)] };
    vec![(format!("{place} · 分房波动 "), false), (spread_text(l), true), (" · 整体优劣 ".into(), false), (net_text(l), true)]
}
/// The subtitles' "where": the period or the day.
pub fn place(day: Option<&str>) -> String {
    day.map_or("近 7 天".into(), |d| d.get(5..).unwrap_or(d).to_string())
}
/// The day chart's title.
pub fn hand_title(today: bool) -> &'static str {
    if today { "今天分房顺不顺" } else { "这天分房顺不顺" }
}
/// Instead of the day chart, for a day without WG偏心率.
pub const NO_WO_DAY: &str = "这天没记分房优劣，12-11 晚起才有。";
/// Under the 7-day chart: `12-09、12-10 没有 WG偏心率的记录。`
pub fn no_wo_days(days: &[&str]) -> Option<String> {
    (!days.is_empty()).then(|| format!("{} 没记分房优劣。", days.iter().map(|d| d.get(5..).unwrap_or(d)).collect::<Vec<_>>().join("、")))
}
/// The 7-day chart: the win-rate line, the spread's dashed line, and the two parts stacked under it.
pub const DAILY_LEGEND: [&str; 4] = ["实际胜率", "分房波动", "制裁", "躺赢"];
/// The two hues of the 分房 row, how to read them, and the tile of a battle without the number (only when some are).
pub const HAND_LEGEND: [&str; 4] = ["顺风", "逆风", "越深越狠", "– 无记录"];
/// The day chart's two rows, top to bottom.
pub const HAND_ROWS: [&str; 2] = ["分房", "结果"];
