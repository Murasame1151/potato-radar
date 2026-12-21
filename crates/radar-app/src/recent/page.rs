//! The charts' scales, the states of the page, and an opened battle's head.
use super::*;

/// The 7-day chart's height: lower with fewer than 3 days.
pub fn daily_height(days: usize) -> f64 {
    if days < 3 { 146.0 } else { 168.0 }
}
/// The 7-day chart's vertical range (0..1), from each day's (win %, 偏心度), 50% always in: from 0, where the spread's columns stand, to a tenth over the highest of the win rates (percent) and spreads.
pub fn daily_axis(days: &[(f64, Option<f64>)]) -> (f64, f64) {
    let max = days.iter().flat_map(|&(w, s)| [Some(w / 100.0), s]).flatten().fold(0.5f64, f64::max);
    (0.0, ((max * 10.0 + 1.0).ceil() / 10.0).min(1.0))
}
// The day chart (user, 2026-12-13): two rows of tiles read column by column, the oldest battle at the left. The room
// (WG偏心率) on top, the result under it, and a word under a column whose result went against its room.

/// A tile's slot is never narrower than this, so `−44` stays readable, and never wider than `TILE_MAX`.
pub const TILE_MIN: f64 = 25.0;
pub const TILE_MAX: f64 = 44.0;
/// How `n` battles are laid out in `room`: battles to a line and a slot's width. A day too long for one line wraps
/// into more pairs of rows, as even as they can be, instead of shrinking the numbers away.
pub fn tile_lines(n: usize, room: f64) -> (usize, f64) {
    let cap = ((room / TILE_MIN) as usize).max(1);
    let per = n.div_ceil(n.div_ceil(cap).max(1)).max(1);
    (per, (room / per as f64).min(TILE_MAX))
}
/// The two hues of the 分房 row, from the level scale: neither the win green nor the loss red.
pub const TAIL_WIND: u32 = LEVEL_COLORS[5];
pub const HEAD_WIND: u32 = LEVEL_COLORS[1];
/// How much of its hue a tile takes at each of the five bands.
pub const WIND_TINT: [f32; 5] = [0.22, 0.4, 0.6, 0.8, 1.0];
/// Which way a room leaned (true: for the player) and how far, 1..=5 by the verdict's bands (±10, 20, 40, 60, 80).
/// `None` within ±10 and without the number: a neutral tile. The limits are `say`'s, so the two count alike.
pub fn wind(wo: Option<f64>) -> Option<(bool, usize)> {
    let w = wo?;
    let far = if w > 0.55 { w } else if w < 0.45 { 1.0 - w } else { return None };
    Some((w > 0.5, 1 + [0.6, 0.7, 0.8, 0.9].iter().filter(|c| far >= **c).count()))
}
/// A 分房 tile's text: the lean as a signed whole number, `−44`, `+24`, `0`; `–` without it.
pub fn wind_text(wo: Option<f64>) -> String {
    lean(wo).trim_end_matches('%').to_string()
}
/// Under a column: a win in a room that leaned against, a loss in one that leaned for.
pub fn upset(b: &Brief) -> Option<&'static str> {
    if b.is_draw() {
        return None;
    }
    match (wind(b.wo)?.0, b.win == 1) {
        (false, true) => Some("翻盘"),
        (true, false) => Some("翻车"),
        _ => None,
    }
}
/// Under a line of tiles (oldest first), the times of its two ends; the day's two ends say so: `15:09 最早`, `最新 21:58`.
pub fn hand_ends(line: &[Brief], first: bool, last: bool) -> (String, String) {
    let (from, to) = (line.first().map_or("", |b| &b.t), line.last().map_or("", |b| &b.t));
    (format!("{from}{}", if first { " 最早" } else { "" }), format!("{}{to}", if last { "最新 " } else { "" }))
}

// ---------- states ----------

/// Under the day list while old replays are still being read; the period line then ends in `STILL_READING`.
pub fn sync_line(s: Sync) -> String {
    if s.total == 0 {
        return "正在整理历史…".into();
    }
    format!("正在读旧录像（{} / {}），更早的还要等会。", sp(Some(s.done.into())), sp(Some(s.total.into())))
}
/// In 设置 while an import is running.
pub fn import_progress(i: &Import) -> String {
    format!("正在导入（{} / {}）", sp(Some(i.done.into())), sp(Some(i.total.into())))
}
/// In 设置 after an import, until the next: what it did, so a click that found nothing does not look ignored.
pub fn import_done(l: &ImportLast) -> String {
    match (l.filled, l.left) {
        (0, 0) => "没有要补的局 · 再查 ›".into(),
        (n, 0) => format!("补了 {n} 局 · 再查 ›"),
        (n, left) => format!("补了 {n} 局，{left} 局没查到 · 再补 ›"),
    }
}
/// In 战绩 and 历史 while an import is running, in place of `sync_line`.
pub fn import_line(i: &Import) -> String {
    let head = import_progress(i);
    match i.phase.as_str() {
        "parse" => format!("{head}：在读录像。"),
        _ => format!("{head}：战绩已补全，胜率在后台补算。"),
    }
}
pub const STILL_READING: &str = " · 还在读";
pub const EMPTY: &str = "还没随机战记录，打完一局就有了。";
pub fn empty_for(mode: BattleMode) -> &'static str {
    match mode {
        BattleMode::Pvp => EMPTY,
        BattleMode::Ranked => "还没排位记录，打完一局就有了。",
        BattleMode::Clan => "还没军团战记录，打完一局就有了。",
    }
}
/// The service stopped answering: `at` is when the numbers shown were read (`10:42`); `RETRY` follows as a link, and
/// the tip is `down` in assets/tips.json.
pub fn down_line(at: &str) -> String {
    format!("后台没回应，这是 {at} 的旧数。")
}
pub const RETRY: &str = "重试";

// ---------- one battle's page ----------

/// Under the ship's name: `VIII · 双排 · 12-11 21:05` (no division for clan battles).
pub fn battle_subtitle_for(b: &Brief, t: u8, clan: bool) -> String {
    let when = battle_when(&b.day, &b.t);
    let div = if clan || b.mode == "clan" { "" } else { div_name(&b.div.to_string()) };
    [tier(t), div, &when].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" · ")
}
/// Under the ship's name: `VIII · 双排 · 12-11 21:05`.
#[cfg(test)]
pub fn battle_subtitle(b: &Brief, t: u8) -> String {
    battle_subtitle_for(b, t, b.mode == "clan")
}
/// The facts shown at the top of an opened battle: nine for random/ranked, eight without XP/rank for clan.
pub fn facts_for(b: &Brief, clan: bool) -> Vec<(&'static str, String, Option<String>)> {
    if clan || b.mode == "clan" {
        vec![
            ("伤害", sp(Some(b.damage)), None),
            ("击杀", b.kills.to_string(), None),
            ("主炮命中", if b.shots > 0 { p2(Some(100.0 * f64::from(b.hits) / f64::from(b.shots))) } else { "–".into() }, None),
            (if b.alive { "存活" } else { "沉没于" }, if b.alive { "到最后".into() } else { mmss(b.life) }, None),
            ("5分钟胜率", pc(b.p5), None),
            ("实况最低/最高", if b.pmin.or(b.pmax).is_some() { format!("{} – {}", pc(b.pmin), pc(b.pmax)) } else { "–".into() }, None),
            ("对局时长", b.duration.map_or("–".into(), mmss), None),
            ("剩余船数", b.left.map_or("–".into(), |l| format!("{} : {}", l[0], l[1])), None),
        ]
    } else {
        facts(b).into_iter().collect()
    }
}
/// The nine facts, three to a row: label, value, and a smaller grey part after it (`/ 12`).
pub fn facts(b: &Brief) -> [(&'static str, String, Option<String>); 9] {
    [
        ("击杀", b.kills.to_string(), None),
        ("队内经验", format!("第 {}", b.rank), b.team_n.map(|n| format!("/ {n}"))),
        ("裸经验", sp(b.xp), None),
        ("主炮命中", if b.shots > 0 { p2(Some(100.0 * f64::from(b.hits) / f64::from(b.shots))) } else { "–".into() }, None),
        (if b.alive { "存活" } else { "沉没于" }, if b.alive { "到最后".into() } else { mmss(b.life) }, None),
        ("5分钟胜率", pc(b.p5), None),
        ("实况最低/最高", if b.pmin.or(b.pmax).is_some() { format!("{} – {}", pc(b.pmin), pc(b.pmax)) } else { "–".into() }, None),
        ("对局时长", b.duration.map_or("–".into(), mmss), None),
        ("剩余船数", b.left.map_or("–".into(), |l| format!("{} : {}", l[0], l[1])), None),
    ]
}
/// The left column for a past battle.
// shortcut: the left column was left as it is (not part of the 战绩 page), so nothing draws this yet; use it when it is redone
#[allow(dead_code)]
pub struct LeftPast {
    pub result: &'static str,
    pub big: String,
    pub under: &'static str,
    pub rows: [(&'static str, String); 2],
    pub map: String,
    pub when: String,
    pub background: u32,
}
#[allow(dead_code)]
pub fn left_past(b: &Brief) -> LeftPast {
    LeftPast {
        result: result(b),
        big: pc(b.margin),
        under: "开局预判",
        rows: [("分房优劣", lean(b.wo)), ("伤害", sp(Some(b.damage)))],
        map: map_name(&b.map, Default::default()),
        when: battle_when(&b.day, &b.t),
        background: result_color(b),
    }
}
