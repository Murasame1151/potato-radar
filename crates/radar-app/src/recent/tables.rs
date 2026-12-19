//! The day list and the tables: their columns, heads, cells, order and heights.
use super::*;

pub struct DayRow {
    pub name: String,
    pub count: String,
    pub tag: String,
    pub tone: Tone,
    pub tip: String,
    pub win: String,
    pub damage: String,
    /// Only the PR is coloured.
    pub pr: String,
    pub pr_color: u32,
}
/// A row of the day list: `day` is `None` for the 7-day total.
pub fn day_row(day: Option<&str>, c: &Card, today: &str, narrow: bool) -> DayRow {
    DayRow {
        name: day.map_or("近 7 天".into(), day_name),
        count: format!("{} 场", c.total.battles),
        tag: day_tag(&c.verdict, day == Some(today), narrow).to_string(),
        tone: day_tone(&c.verdict),
        tip: day_tip(&c.verdict),
        win: p2(Some(c.total.win)),
        damage: sp(Some(c.total.damage)),
        pr: sp(c.total.pr),
        pr_color: color(level(c.total.pr, &PR)),
    }
}
/// A day's heading in the history: `26 场 · 19 胜 7 负`, then `DAY_LINK` on the right.
pub fn day_counts(c: &Card) -> String {
    let draws = c.rows.iter().filter(|r| r.is_draw()).count() as u32;
    let losses = c.total.battles.saturating_sub(c.total.wins).saturating_sub(draws);
    if draws > 0 {
        format!("{} 场 · {} 胜 {} 负 {} 平", c.total.battles, c.total.wins, losses, draws)
    } else {
        format!("{} 场 · {} 胜 {} 负", c.total.battles, c.total.wins, losses)
    }
}
/// user, 2026-12-16: "当日详情"
pub const DAY_LINK: &str = "当日详情 ›";

// ---------- tables ----------

/// The 480 / 641 / 720 / 800 steps of the prototype's container queries (window width − 306).
pub fn narrow(w: f64) -> bool {
    w <= 480.0
}
pub fn wide(w: f64) -> bool {
    w >= 641.0
}

/// A column of the ship table to sort by.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum By {
    Battles,
    Pr,
    Win,
    Damage,
    Kills,
    Xpw,
    Survive,
    Hit,
}
impl By {
    fn of(self, g: &Group) -> Option<f64> {
        match self {
            By::Battles => Some(g.battles.into()),
            By::Pr => g.pr,
            By::Win => Some(g.win),
            By::Damage => Some(g.damage),
            By::Kills => Some(g.kills),
            By::Xpw => Some(g.xpw),
            By::Survive => Some(g.survive),
            By::Hit => g.hit,
        }
    }
}
/// The ship table's columns: what a click sorts by (`None`: back to the default), header, its name in the subtitle, tip.
pub const SHIP_HEADS: [(Option<By>, &str, &str, &str); 9] = [
    (None, "船只", "", "点这里恢复默认排序。"),
    (Some(By::Battles), "场", "场次", "开这条船打了几场。点表头按那一列排。"),
    (Some(By::Pr), "评分(PR)", "评分", "单船综合评分，1150上下是平均水平。括号里是距下一档的分差，最高档写超出多少。"),
    (Some(By::Win), "胜率", "胜率", "这条船的胜率。"),
    (Some(By::Damage), "伤害", "场均伤害", "每局平均伤害。"),
    (Some(By::Kills), "击杀", "场均击杀", "每局平均击杀。"),
    (Some(By::Xpw), "经验", "场均经验", "每局平均经验，含胜方加成，不含高账。"),
    (Some(By::Survive), "存活率", "存活率", "活到最后的局占多少。"),
    (Some(By::Hit), "命中率", "命中率", "只算主炮。"),
];
/// How many of `SHIP_HEADS` show, from the left; the ship's tier and the rating's bracket go at 480 and under.
pub fn ship_cols(w: f64) -> usize {
    match w {
        w if narrow(w) => 5,
        w if w >= 800.0 => 9,
        w if w >= 720.0 => 8,
        w if wide(w) => 7,
        _ => 6,
    }
}
/// A click on a header: the same column turns round, another starts from high to low, `None` goes back to the default.
pub fn next_sort(cur: Option<(By, bool)>, clicked: Option<By>) -> Option<(By, bool)> {
    let by = clicked?;
    Some(match cur {
        Some((c, desc)) if c == by => (by, !desc),
        _ => (by, true),
    })
}
/// The ships in the order shown, and the index the "under 3 battles" divider goes before.
/// Sorted by a column other than 场, ships with one or two battles go after the rest: their numbers say little.
pub fn sort_ships(ships: &[ShipRow], sort: Option<(By, bool)>) -> (Vec<&ShipRow>, Option<usize>) {
    let Some((by, desc)) = sort else { return (ships.iter().collect(), None) };
    let few = |s: &ShipRow| by != By::Battles && s.g.battles < 3;
    let mut v: Vec<&ShipRow> = ships.iter().collect();
    v.sort_by(|a, b| {
        let o = by.of(&a.g).unwrap_or(-1.0).total_cmp(&by.of(&b.g).unwrap_or(-1.0));
        few(a).cmp(&few(b)).then(if desc { o.reverse() } else { o })
    });
    let divider = v.iter().position(|s| few(s));
    (v, divider)
}
pub const FEW_DIVIDER: &str = "不到 3 场，图一乐";
/// The ship table's subtitle after the place; when sorted, `RESET` follows it as a link.
pub fn ships_note(place: &str, sort: Option<(By, bool)>, narrow: bool) -> String {
    match sort {
        Some((by, desc)) => {
            let name = SHIP_HEADS.iter().find(|h| h.0 == Some(by)).map_or("", |h| h.2);
            format!("{place} · 按{name}从{}", if desc { "高到低" } else { "低到高" })
        }
        None if narrow => place.to_string(),
        None => format!("{place} · 打得好、打得多的在前"),
    }
}
pub const RESET: &str = "恢复默认";
/// After the sorted column's header, above 480 only.
pub fn sort_arrow(desc: bool) -> &'static str {
    if desc { " ▾" } else { " ▴" }
}

/// A column of the per-battle table, the picked battle under the chart, or a history row.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Col {
    Time,
    /// 胜 / 负 in green or red; where it is left out the time takes that colour (history under 641).
    Result,
    Ship,
    Tag,
    Damage,
    Rank,
    Wo,
    Margin,
    P5,
    /// 打开 › / 没记录
    Open,
}
/// The day's table; `wo` is whether the day has any WG偏心率.
pub fn battle_cols(w: f64, wo: bool) -> Vec<Col> {
    use Col::*;
    match (wo, narrow(w)) {
        (true, true) => vec![Time, Result, Ship, Tag, Damage, Wo],
        (true, false) => vec![Time, Result, Ship, Tag, Damage, Rank, Wo],
        (false, _) => vec![Time, Result, Ship, Tag, Damage, Rank],
    }
}
pub fn battle_cols_for(w: f64, wo: bool, mode: BattleMode) -> Vec<Col> {
    if mode == BattleMode::Clan {
        vec![Col::Time, Col::Result, Col::Ship, Col::P5, Col::Damage]
    } else {
        battle_cols(w, wo)
    }
}
/// The battle picked from the chart.
pub fn picked_cols(w: f64) -> Vec<Col> {
    use Col::*;
    if narrow(w) { vec![Time, Result, Ship, Tag, Open] } else { vec![Time, Result, Ship, Tag, Damage, Open] }
}
pub fn hist_cols(w: f64) -> Vec<Col> {
    use Col::*;
    match w {
        w if narrow(w) => vec![Time, Ship, Tag, Wo, Margin, P5],
        w if wide(w) => vec![Time, Result, Ship, Tag, Wo, Margin, P5, Damage, Rank],
        _ => vec![Time, Ship, Tag, Wo, Margin, P5, Damage],
    }
}
pub fn hist_cols_for(w: f64, mode: BattleMode) -> Vec<Col> {
    if mode == BattleMode::Clan {
        vec![Col::Time, Col::Result, Col::Ship, Col::P5, Col::Damage]
    } else {
        hist_cols(w)
    }
}
/// Header text: the three chances are spelt out from 641 up. A line sits left of `P5` in the history.
pub fn head(c: Col, w: f64) -> &'static str {
    let full = wide(w);
    match c {
        Col::Time => "开战",
        Col::Result | Col::Open => "",
        Col::Ship => "船",
        Col::Tag => "评价",
        Col::Damage => "伤害",
        Col::Rank => "队内",
        Col::Wo if full => "分房优劣",
        Col::Wo => "分房",
        Col::Margin if full => "开局预判",
        Col::Margin => "预判",
        Col::P5 if full => "5分钟胜率",
        Col::P5 => "5分",
    }
}
pub fn head_tip(c: Col, hist: bool) -> Option<&'static str> {
    match c {
        Col::Rank => Some("队内裸经验排名。"),
        Col::Wo if hist => Some("这房本身顺不顺：正顺风，负逆风。"),
        Col::Wo => Some("把你和车队换成路人后的赛前胜率，负得越多越逆风。"),
        Col::Margin => Some("算上你们的开局胜率。"),
        Col::P5 => Some("开战5分钟时的实况胜率。"),
        _ => None,
    }
}
/// A battle's cell as text. `Rank` is `第 3` with `第` in the dimmer colour; `Tag` is the label (tone from
/// `battle_tone`, tip from `reason`); a dash is drawn dim.
pub fn cell(b: &Brief, c: Col, ship: &str, narrow: bool) -> String {
    match c {
        Col::Time => b.t.clone(),
        Col::Result => result(b).into(),
        Col::Ship => ship.into(),
        Col::Tag => battle_label(&b.v).into(),
        Col::Damage => sp(Some(b.damage)),
        Col::Rank => format!("第 {}", b.rank),
        // a battle the app did not log says so where there is room
        Col::Wo if b.wo.is_none() && !openable(b) && !narrow => "没记录".into(),
        Col::Wo => lean(b.wo),
        Col::Margin => pc(b.margin),
        Col::P5 => pc(b.p5),
        Col::Open if openable(b) => "打开 ›".into(),
        Col::Open => "没记录".into(),
    }
}
/// 胜 / 负, 平 for a draw, – where the end is not known yet.
pub fn result(b: &Brief) -> &'static str {
    if b.win == 1 {
        "胜"
    } else if b.unsettled {
        "–"
    } else if b.is_draw() {
        "平"
    } else {
        "负"
    }
}
pub fn result_color(b: &Brief) -> u32 {
    if b.win == 1 {
        WIN_GREEN
    } else if b.unsettled || b.is_draw() {
        GREY
    } else {
        LOSS_RED
    }
}
/// Settled clan battles carry no verdict (`v == ""`), so only treat them as bare when they lack result figures.
pub fn is_bare(b: &Brief, clan: bool) -> bool {
    if !b.v.is_empty() {
        return false;
    }
    !(clan || b.mode == "clan")
        || b.unsettled
        || (b.damage == 0.0 && b.kills == 0 && b.duration.is_none() && b.xp.is_none() && b.xpw == 0.0)
}
/// The app logged it, so it has a page; a row that cannot be opened is grey and has no hover.
pub fn openable(b: &Brief) -> bool {
    openable_in(b, false)
}
pub fn openable_in(b: &Brief, clan: bool) -> bool {
    b.margin.is_some() || ((clan || b.mode == "clan") && b.p5.is_some())
}
/// A card's battles as the lists show them; the day chart goes the other way, oldest first.
pub fn newest_first(rows: &[Brief]) -> Vec<&Brief> {
    rows.iter().rev().collect()
}
/// In a newest-first list of one day, the index the "0 点" divider goes before: after the last battle past midnight.
pub fn midnight(rows: &[&Brief]) -> Option<usize> {
    (1..rows.len()).find(|&i| rows[i - 1].t.as_str() < "06:00" && rows[i].t.as_str() >= "06:00")
}
pub const MIDNIGHT: &str = "0 点 · 上面是次日凌晨";

/// The two tables with a fixed height.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Table {
    Ships,
    Rows,
}
pub fn row_h(t: Table) -> f64 {
    if t == Table::Ships { 34.0 } else { 36.0 }
}
/// Folded: whole rows and half of the next, so it is plain there are more; 3½ rows in a window 440 high or lower.
/// `win_h` `None`: the window as tall as its content.
pub fn folded(t: Table, win_h: Option<f64>) -> f64 {
    let rows = if win_h.is_some_and(|h| h <= 440.0) { 3.0 } else if t == Table::Ships { 5.0 } else { 6.0 };
    row_h(t) * (rows + 0.5)
}
/// Folds only when more than one row would be hidden.
pub fn long(t: Table, n: usize, win_h: Option<f64>) -> bool {
    n as f64 * row_h(t) > folded(t, win_h) + row_h(t)
}
/// The link at the table's top right; when open, a `收起 ▴` row ends the table as well.
pub fn more(t: Table, n: usize, open: bool) -> String {
    if open { "收起 ▴".into() } else { format!("展开全部 {n} {} ▾", if t == Table::Ships { "条" } else { "局" }) }
}
