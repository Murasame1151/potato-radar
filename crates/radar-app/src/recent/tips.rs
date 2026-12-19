//! What the pointer explains over a row, a group and the charts.
use super::*;

/// A row's tip: a title line, then label and value in two columns, and a last line apart.
#[derive(PartialEq, Debug)]
pub struct Tip {
    pub title: String,
    pub pairs: Vec<(String, String)>,
    pub note: Option<&'static str>,
}
fn pairs<const N: usize>(p: [(&str, String); N]) -> Vec<(String, String)> {
    p.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
}
pub const NOLOG_NOTE: &str = "没记录这局，打不开。";
pub const IMPORTED_NOTE: &str = "事后补算，用的是现在的战绩";
/// `ship` is the name as shown.
#[cfg(test)]
pub fn battle_tip(b: &Brief, ship: &str) -> Tip {
    battle_tip_for(b, ship, false)
}
pub fn battle_tip_for(b: &Brief, ship: &str, clan: bool) -> Tip {
    let is_clan = clan || b.mode == "clan";
    let bare = is_bare(b, is_clan);
    let pairs = if is_clan {
        pairs([
            ("伤害", if bare { "–".into() } else { sp(Some(b.damage)) }),
            ("击杀", if bare { "–".into() } else { b.kills.to_string() }),
            ("5分钟胜率", pc(b.p5)),
        ])
    } else {
        pairs([
            ("伤害", if bare { "–".into() } else { sp(Some(b.damage)) }),
            ("击杀", if bare { "–".into() } else { b.kills.to_string() }),
            ("队内经验", if bare { "–".into() } else { format!("第 {}", b.rank) }),
            ("分房优劣", lean(b.wo)),
            ("开局预判", pc(b.margin)),
            ("5分钟胜率", pc(b.p5)),
        ])
    };
    Tip {
        title: format!("{} · {ship} · {}", battle_when(&b.day, &b.t), result(b)),
        pairs,
        note: (!openable_in(b, is_clan)).then_some(NOLOG_NOTE),
    }
}
/// A ship row (title from `ship_title`) or a division row (title from `div_name`).
#[cfg(test)]
pub fn group_tip(title: &str, g: &Group) -> Tip {
    group_tip_for(title, g, false)
}
pub fn group_tip_for(title: &str, g: &Group, clan: bool) -> Tip {
    if clan {
        return Tip {
            title: title.into(),
            pairs: pairs([
                ("场次", g.battles.to_string()),
                ("胜率", p2(Some(g.win))),
                ("场均伤害", sp(Some(g.damage))),
                ("场均击杀", f2(Some(g.kills))),
                ("场均经验", sp(Some(g.xpw))),
                ("存活率", p2(Some(g.survive))),
                ("主炮命中", p2(g.hit)),
            ]),
            note: None,
        };
    }
    let l = level(g.pr, &PR);
    let next = match (g.pr, l) {
        (None, _) => ("离下一档", "–".into()),
        (Some(pr), Some(7)) => ("超出神佬线", sp(Some(gap(pr) as f64))),
        (Some(pr), _) => ("离下一档", format!("还差 {}", sp(Some(gap(pr) as f64)))),
    };
    Tip {
        title: title.into(),
        pairs: pairs([
            ("场次", g.battles.to_string()),
            ("PR", sp(g.pr)),
            ("评级", l.map_or("未知", |l| LEVEL_NAMES[l]).into()),
            next,
            ("胜率", p2(Some(g.win))),
            ("场均伤害", sp(Some(g.damage))),
            ("场均击杀", f2(Some(g.kills))),
            ("场均经验", sp(Some(g.xpw))),
            ("存活率", p2(Some(g.survive))),
            ("主炮命中", p2(g.hit)),
        ]),
        note: None,
    }
}
/// The 弱 ▪▪▪▪▪▪▪▪ 强 scale: label `i` gets a swatch of `LEVEL_COLORS[i]` before it.
pub fn scale_tip() -> Tip {
    Tip {
        title: "各档颜色和 PR 起步分".into(),
        pairs: (0..8).map(|i| (LEVEL_NAMES[i].to_string(), if i == 0 { "750 以下".into() } else { format!("{} 起", PR[i - 1]) })).collect(),
        note: Some("胜率、伤害、击杀也用这八档色，各有分界。"),
    }
}
pub const SCALE_ENDS: [&str; 2] = ["弱", "强"];
/// A column of the day chart.
pub fn bar_tip(b: &Brief, ship: &str) -> String {
    let wo = b.wo.map_or("没记分房".into(), |w| format!("分房优劣 {}", lean(Some(w))));
    format!("{} {ship} · {} · {wo} · {}。点一下在图下展开", b.t, if b.win == 1 { "赢" } else if b.is_draw() { "平" } else { "输" }, battle_label(&b.v))
}
/// The daily chart's dots: the day's win rate, and how its rooms leaned.
pub fn daily_win_tip(day: &str, c: &Card) -> String {
    let wo = c.lean.map_or(String::new(), |l| format!("，分房波动 {}，整体优劣 {}", spread_text(&l), net_text(&l)));
    format!("{}：{} 场，胜率 {}{wo}。点开看这天", day_name(day), c.total.battles, p2(Some(c.total.win)))
}
/// `12-13 分房波动 50%，整体优劣 −16%（制裁 16.6 / 躺赢 8.5），按分房该赢 4.3 局，实际赢了 6 局`.
pub fn daily_lean_tip(day: &str, l: &Lean) -> String {
    let (d, s, n) = (day.get(5..).unwrap_or(day), spread_text(l), net_text(l));
    format!("{d} 分房波动 {s}，整体优劣 {n}（制裁 {:.1} / 躺赢 {:.1}），按分房该赢 {:.1} 局，实际赢了 {} 局", l.punish, l.carry, l.expected, l.wins)
}
