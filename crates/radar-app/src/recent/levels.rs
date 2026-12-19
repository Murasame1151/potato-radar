//! The eight levels of the colour scale, and the figures of a group in them.
use super::*;

/// Where each of the eight levels starts.
pub const PR: [f64; 7] = [750.0, 1100.0, 1350.0, 1550.0, 1750.0, 2100.0, 2450.0];
pub const WIN: [f64; 7] = [45.0, 49.0, 51.0, 52.5, 55.0, 60.0, 70.0];
pub const DMG: [f64; 7] = [0.8, 0.95, 1.0, 1.1, 1.2, 1.4, 1.7];
pub const FRAG: [f64; 7] = [0.2, 0.3, 0.6, 1.0, 1.3, 1.5, 2.0];
pub const LEVEL_NAMES: [&str; 8] = ["还需努力", "低于平均", "平均水平", "好", "很好", "非常好", "大佬平均", "神佬平均"];
pub const LEVEL_COLORS: [u32; 8] = [0xcd3333, 0xfe7903, 0xe0a800, 0x44b300, 0x318000, 0x2aa7c0, 0x793db6, 0x582b80];
/// An unknown level.
pub const GREY: u32 = 0x828282;
pub const WIN_GREEN: u32 = 0x11603f;
pub const LOSS_RED: u32 = 0xa3282a;
/// A battle the app did not log: its whole row; its tag is only an outline of `NOLOG_LINE`.
pub const NOLOG: u32 = 0x8a929b;
pub const NOLOG_LINE: u32 = 0xc5cad0;

/// 0..=7, `None` when there is no value.
pub fn level(v: Option<f64>, cuts: &[f64; 7]) -> Option<usize> {
    v.map(|v| cuts.iter().filter(|c| v >= **c).count())
}
pub fn color(l: Option<usize>) -> u32 {
    l.map_or(GREY, |l| LEVEL_COLORS[l])
}
pub fn level_name(l: Option<usize>) -> &'static str {
    l.map_or("水平未知", |l| LEVEL_NAMES[l])
}
/// Points short of the next level; at the top level, points over its line.
pub fn gap(pr: f64) -> i64 {
    match level(Some(pr), &PR) {
        Some(l) if l < 7 => (PR[l] - pr).ceil() as i64,
        _ => (pr - PR[6]).round() as i64,
    }
}
/// A table's rating cell: `非常好(+61)`, `神佬平均(超1077)`, `水平未知`; the bracket is left out at 480 and under.
pub fn rating_cell(pr: Option<f64>, bracket: bool) -> (String, u32) {
    let l = level(pr, &PR);
    let mut s = level_name(l).to_string();
    if let (Some(pr), true) = (pr, bracket) {
        s += &format!("({}{})", if l == Some(7) { "超" } else { "+" }, gap(pr));
    }
    (s, color(l))
}

/// The coloured banner: `「非常好」` and, after it, `lead` then `gap` (counted up and down as a number), and `PR: <pr>`.
pub struct Banner {
    pub name: String,
    pub lead: String,
    pub gap: Option<i64>,
    pub pr: String,
    pub color: u32,
}
pub fn banner(pr: Option<f64>, narrow: bool) -> Banner {
    let l = level(pr, &PR);
    let lead = match l {
        None => String::new(),
        Some(7) => "超出神佬线 ".into(),
        Some(l) if narrow => format!("距 {} ", LEVEL_NAMES[l + 1]),
        Some(l) => format!("距「{}」差 ", LEVEL_NAMES[l + 1]),
    };
    Banner { name: format!("「{}」", level_name(l)), lead, gap: pr.map(gap), pr: sp(pr), color: color(l) }
}

/// The five tiles under the banner: label, value, colour (`None`: the plain text colour).
pub fn tiles(g: &Group) -> [(&'static str, String, Option<u32>); 5] {
    [
        ("战斗场数", g.battles.to_string(), None),
        ("平均胜率", p2(Some(g.win)), Some(color(level(Some(g.win), &WIN)))),
        ("场均伤害", sp(Some(g.damage)), Some(color(level(g.dr, &DMG)))),
        ("场均击杀", f2(Some(g.kills)), Some(color(level(g.fr, &FRAG)))),
        ("场均经验", sp(Some(g.xpw)), None),
    ]
}

/// A group's cells after its name, in the ship table's order: 场, 评分, 胜率, 伤害, 击杀, 经验, 存活率, 命中率.
/// The division table shows the first six.
pub fn cells(g: &Group, bracket: bool) -> [(String, Option<u32>); 8] {
    let (rating, rc) = rating_cell(g.pr, bracket);
    [
        (g.battles.to_string(), None),
        (rating, Some(rc)),
        (p2(Some(g.win)), Some(color(level(Some(g.win), &WIN)))),
        (sp(Some(g.damage)), Some(color(level(g.dr, &DMG)))),
        (f2(Some(g.kills)), Some(color(level(g.fr, &FRAG)))),
        (sp(Some(g.xpw)), None),
        (p2(Some(g.survive)), None),
        (p2(g.hit), None),
    ]
}

/// The division table's first column.
pub fn div_name(k: &str) -> &'static str {
    match k {
        "1" => "单野",
        "2" => "双排",
        "3" => "三排",
        _ => "",
    }
}
