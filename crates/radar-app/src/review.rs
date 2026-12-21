//! A finished battle told again: what radar-core's `review` answers (`GET /history/<id>/review`), and every sentence
//! the page makes of it. All the wording of 赛后分析, 军团战, 精彩瞬间, 超常发挥 and 战犯 is in this file and nowhere else,
use crate::battle::{kind_zh, mmss, wan, Battle, Outcome};
use serde::Deserialize;

/// A third of the battle: where the live chance stood at its start and its end, and the ships [we, they] lost in it.
#[derive(Deserialize, Clone, Debug)]
pub struct Stage {
    pub from: f64,
    pub to: f64,
    pub p0: f64,
    pub p1: f64,
    /// None when the log did not keep who sank when.
    pub lost: Option<[u32; 2]>,
}

/// One ship class, [ours, theirs]: damage dealt, mean seconds afloat, ships. `won`: None when the line was even.
#[derive(Deserialize, Clone, Debug)]
pub struct Class {
    pub kind: String,
    pub damage: [f64; 2],
    pub alive: [f64; 2],
    pub won: Option<bool>,
}

/// The user's ship went down at `sec`: the chance right before, and the lowest in the minute after.
#[derive(Deserialize, Clone, Debug)]
pub struct Sunk {
    pub sec: f64,
    pub before: f64,
    pub low: f64,
}

/// Did the best players of each side (by their score before the battle) do what was due of them: [delivered, counted].
#[derive(Deserialize, Clone, Debug)]
pub struct Delivered {
    pub ours: [u32; 2],
    pub theirs: [u32; 2],
    /// The one who wasted the most: account, ally, dealt over due.
    pub wasted: Option<(i64, bool, f64)>,
}

/// The user against his own average in this ship, [this battle, usually]; `battles` = how many the average is of.
#[derive(Deserialize, Clone, Debug)]
pub struct Own {
    pub damage: Option<[f64; 2]>,
    pub xp: Option<[f64; 2]>,
    pub hit: Option<[f64; 2]>,
    pub life: Option<[f64; 2]>,
}

/// Something worth telling: "burst", "fire", "melt", "zone", "spot", "tank" or "streak". `sec` is missing for the two
/// that come from the results alone; `span` = the seconds it took.
#[derive(Deserialize, Clone, Debug)]
pub struct Moment {
    pub kind: String,
    pub sec: Option<f64>,
    pub account: Option<i64>,
    pub ally: bool,
    pub value: f64,
    pub span: Option<f64>,
    pub zone: Option<usize>,
}

/// A player far above what was due of him, or one to blame.
#[derive(Deserialize, Clone, Debug)]
pub struct Stood {
    pub account: i64,
    pub ally: bool,
    pub damage: f64,
    pub xp: Option<f64>,
    pub ratio: f64,
    pub band: u8,
}

/// What a clan battle marks a player for (radar-core's `clan::Mark`): "torpedoed", "focused", "ap" (the three mistakes),
/// "one_ship", "sunk_in_one", "hurt", "early" or "fired". `cost` = what it cost his own side in win chance.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Mark {
    pub kind: String,
    pub at: Option<f64>,
    pub secs: f64,
    pub share: f64,
    pub n: usize,
    pub sunk: bool,
    pub dealt: f64,
    pub hit: f64,
    pub own_ship: bool,
    pub cost: Option<f64>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct ClanRow {
    pub account: i64,
    pub own: bool,
    pub marks: Vec<Mark>,
}

/// A clan battle told man by man.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Clan {
    pub rows: Vec<ClanRow>,
}

#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Review {
    pub clan: Option<Clan>,
    pub result: Option<Outcome>,
    /// The results are in: everyone has been judged by his final damage and experience.
    pub settled: bool,
    pub stages: Vec<Stage>,
    /// The stage the result was made in, and the one that went most against it (a comeback, a thrown lead).
    pub decided: Option<usize>,
    pub against: Option<usize>,
    pub classes: Vec<Class>,
    pub sunk: Option<Sunk>,
    pub delivered: Option<Delivered>,
    pub own: Option<Own>,
    pub moments: Vec<Moment>,
    pub best: Vec<Stood>,
    pub blamed: Vec<Stood>,
}

/// Good or bad news for the user's side, or neither.
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Tone {
    Good,
    Bad,
    Plain,
}
fn tone(up: bool) -> Tone {
    if up { Tone::Good } else { Tone::Bad }
}

pub const TITLE: &str = "赛后复盘";
pub const MOMENTS: &str = "精彩瞬间";
pub const CLAN: &str = "军团战";
/// Beside the heading of 军团战: what the number at the right of each line is.
pub const CLAN_OF: &str = "失误在前 · 右边是胜率涨跌";
/// The lines of 军团战 at most: the mistakes first, the costliest first.
const CLAN_LINES: usize = 12;
pub const BEST: &str = "超常发挥";
pub const BLAMED: &str = "战犯";
pub const NONE: &str = "暂无";
/// What stands beside a player of 超常发挥 or 战犯.
pub const FIGURES: &str = "伤害 · 裸经验 · 发挥";
pub const STAGES: [&str; 3] = ["开局", "中盘", "收官"];
/// Beside a moment that has no time: it is of the whole battle.
pub const WHOLE: &str = "全场";

/// A change of the chance in points, signed.
pub fn points(d: f64) -> String {
    let n = (d * 100.0).round();
    if n == 0.0 { "0".into() } else { format!("{}{:.0}", if n < 0.0 { "−" } else { "+" }, n.abs()) }
}
pub fn span(s: &Stage) -> String {
    format!("{:.0}→{:.0}%", s.p0 * 100.0, s.p1 * 100.0)
}
/// "沉 4 : 2": ships lost in the stage, ours first.
pub fn lost(s: &Stage) -> String {
    s.lost.map_or(String::new(), |l| format!("沉 {} : {}", l[0], l[1]))
}
pub fn minutes(s: &Stage) -> String {
    format!("{:.0}–{:.0}分", (s.from / 60.0).floor(), (s.to / 60.0).ceil())
}

/// One line of 赛后分析: what it is about, the sentence, the small print, and the one number.
pub struct Line {
    pub label: &'static str,
    pub title: String,
    pub detail: String,
    pub figure: (String, Tone),
}

impl Review {
    pub fn won(&self) -> Option<bool> {
        self.result.and_then(|o| match o {
            Outcome::Win => Some(true),
            Outcome::Loss => Some(false),
            Outcome::Draw => None,
        })
    }

    /// The lines the data supports, in the order they are told.
    pub fn lines(&self, b: &Battle, zh: bool) -> Vec<Line> {
        [self.stage_line(), self.class_line(), self.sunk_line(), self.delivered_line(b, zh), self.own_line()].into_iter().flatten().collect()
    }

    /// 输赢在哪一段.
    fn stage_line(&self) -> Option<Line> {
        let i = self.decided?;
        let (s, name) = (self.stages.get(i)?, STAGES.get(i)?);
        let moved = s.p1 - s.p0;
        // a turn is told only when the fall (or rise) it turned came before it
        let title = match (self.won(), self.against.filter(|&a| a < i).and_then(|a| Some((self.stages.get(a)?, STAGES.get(a)?)))) {
            (Some(true), Some((a, was))) => format!("{was}掉了{}个点，{name}翻回来", points(a.p0 - a.p1).trim_start_matches(['+', '−'])),
            (Some(false), Some((a, was))) => format!("{was}涨了{}个点，{name}被翻盘", points(a.p1 - a.p0).trim_start_matches(['+', '−'])),
            (Some(true), None) => format!("赢在{name}"),
            (Some(false), None) => format!("输在{name}"),
            (None, _) => format!("{name}变化最大"),
        };
        let detail = minutes(s) + &s.lost.map_or(String::new(), |l| format!(" 我方沉{}条、敌方{}条", l[0], l[1]));
        Some(Line { label: "阶段", title, detail, figure: (points(moved), tone(moved >= 0.0)) })
    }

    /// 舰种对位: the lines that were lost and won, and the damage of the most lopsided one.
    fn class_line(&self) -> Option<Line> {
        let told = |won: bool, word: &str| {
            let kinds: Vec<&str> = self.classes.iter().filter(|c| c.won == Some(won)).map(|c| kind_zh(&c.kind)).collect();
            (!kinds.is_empty()).then(|| format!("{}线{word}", kinds.join("、")))
        };
        let title = [told(false, "输了"), told(true, "赢了")].into_iter().flatten().collect::<Vec<_>>().join("，");
        let share = |c: &Class| c.damage[0] / (c.damage[0] + c.damage[1]).max(1.0);
        let worst = self.classes.iter().filter(|c| c.won.is_some()).max_by(|a, b| (share(a) - 0.5).abs().total_cmp(&(share(b) - 0.5).abs()))?;
        let detail = format!("{}伤害 {} : {}，平均存活 {} : {}", kind_zh(&worst.kind), wan(Some(worst.damage[0])), wan(Some(worst.damage[1])), mmss(worst.alive[0]), mmss(worst.alive[1]));
        let gap = worst.damage[0] - worst.damage[1];
        Some(Line { label: "对位", title, detail, figure: (format!("{}{}", if gap < 0.0 { "−" } else { "+" }, wan(Some(gap.abs()))), tone(gap >= 0.0)) })
    }

    /// 你沉没的代价.
    fn sunk_line(&self) -> Option<Line> {
        let s = self.sunk.as_ref()?;
        let fell = s.low - s.before;
        let title = format!("你 {} 沉没，当时胜率 {:.0}%", mmss(s.sec), s.before * 100.0);
        let detail = if fell <= -0.005 { format!("之后一分钟最低 {:.0}%", s.low * 100.0) } else { "之后没有再跌".into() };
        Some(Line { label: "沉没", title, detail, figure: (points(fell.min(0.0)), if fell <= -0.005 { Tone::Bad } else { Tone::Plain }) })
    }

    /// 分房兑现了没有.
    fn delivered_line(&self, b: &Battle, zh: bool) -> Option<Line> {
        let d = self.delivered.as_ref()?;
        let all = |x: [u32; 2]| if x[0] == x[1] { "都打出来了".to_string() } else { format!("兑现{}个", x[0]) };
        // the enemy's count said too when it is not ours (fewer of them have open stats)
        let theirs = match d.theirs {
            x if x[1] == d.ours[1] => all(x),
            [n, of] if n == of => format!("前{of}都打出来了"),
            [n, of] => format!("前{of}兑现{n}个"),
        };
        let title = format!("我方前{}{}，敌方{}", d.ours[1], all(d.ours), theirs);
        let detail = d.wasted.and_then(|(account, ally, ratio)| {
            let p = b.player(account)?;
            let who = if p.is_self { "你".to_string() } else { format!("{} {}", if ally { "我方" } else { "敌方" }, p.ship_name(zh)) };
            Some(format!("{who} 只打出该打的 {:.0}%", ratio * 100.0))
        });
        let ahead = d.ours[0] as f64 / d.ours[1].max(1) as f64 - d.theirs[0] as f64 / d.theirs[1].max(1) as f64;
        let side = if ahead > 0.0 { Tone::Good } else if ahead < 0.0 { Tone::Bad } else { Tone::Plain };
        Some(Line { label: "分房", title, detail: detail.unwrap_or_default(), figure: (format!("{} : {}", d.ours[0], d.theirs[0]), side) })
    }

    /// 和自己平时比: the damage leads, the rest follows as far as there is an average for it.
    fn own_line(&self) -> Option<Line> {
        let o = self.own.as_ref()?;
        let [now, usual] = o.damage.filter(|d| d[1] > 0.0)?;
        let times = now / usual;
        let title = if times >= 1.0 { format!("伤害是这条船平时的 {times:.1} 倍") } else { format!("伤害只有这条船平时的 {:.0}%", times * 100.0) };
        // what he usually gets; this battle's own numbers are in the cells at the top of the page
        let mut parts = vec![format!("平时 {}", wan(Some(usual)))];
        parts.extend(o.xp.map(|x| format!("经验 {:.0}", x[1])));
        parts.extend(o.hit.map(|h| format!("命中 {:.0}%", h[1] * 100.0)));
        parts.extend(o.life.map(|l| format!("存活 {}", mmss(l[1]))));
        Some(Line { label: "平时", title, detail: parts.join(" · "), figure: (format!("{times:.1}倍"), tone(times >= 1.0)) })
    }
}

/// 长期画像 on 战绩: what radar-core's `recent::portrait` counts over every recorded random battle.
#[derive(Deserialize, Clone, Debug, Default)]
#[serde(default)]
pub struct Portrait {
    /// Lost battles with a logged chance, and how many of them fell most in the opening, the middle, the end.
    pub losses: u32,
    pub lost_in: [u32; 3],
    /// (ship id, 逆风 rooms, won), best first; (map, battles, won), worst first.
    pub turned: Vec<(String, u32, u32)>,
    pub maps: Vec<(String, u32, u32)>,
}

pub const PORTRAIT: &str = "长期画像";
pub const PORTRAIT_OF: &str = "全部随机战记录";
/// Fewer lost battles than this say nothing of where the user loses.
const LOSSES: u32 = 5;

impl Portrait {
    /// The lines the records support; `ship` and `map` give the names to show.
    pub fn lines(&self, ship: &dyn Fn(&str) -> String, map: &dyn Fn(&str) -> String) -> Vec<Line> {
        let share = |n: u32, of: u32| format!("{:.0}%", n as f64 / of.max(1) as f64 * 100.0);
        let listed = |v: &[(String, u32, u32)], name: &dyn Fn(&str) -> String| v.iter().map(|(k, n, won)| format!("{} {n}局赢{won}", name(k))).collect::<Vec<_>>().join(" · ");
        let mut lines = Vec::new();
        if self.losses >= LOSSES {
            let most = (0..3).max_by_key(|i| (self.lost_in[*i], 3 - i)).unwrap_or(0);
            let detail = format!("有记录的 {} 场输局：{}", self.losses, (0..3).map(|i| format!("{} {}", STAGES[i], self.lost_in[i])).collect::<Vec<_>>().join(" · "));
            lines.push(Line { label: "常输", title: format!("输局最常输在{}", STAGES[most]), detail, figure: (share(self.lost_in[most], self.losses), Tone::Bad) });
        }
        if let Some((id, n, won)) = self.turned.first() {
            lines.push(Line { label: "逆风", title: format!("逆风局 {} 最能翻", ship(id)), detail: listed(&self.turned, ship), figure: (share(*won, *n), Tone::Good) });
        }
        if let Some((name, n, won)) = self.maps.first() {
            lines.push(Line { label: "地图", title: format!("{} 赢得最少", map(name)), detail: listed(&self.maps, map), figure: (share(*won, *n), Tone::Bad) });
        }
        lines
    }
}

impl Mark {
    /// One of the three things done against what the moment asked for (user, 2026-12-17: "做了相反的动作 比如说吃雷，
    /// dd被集火掉大血, ca/bb短时间吃到大量ap伤害").
    fn mistake(&self) -> bool {
        matches!(self.kind.as_str(), "torpedoed" | "focused" | "ap")
    }

    /// The tag, what happened in a few words, and the number where the model was not asked what it cost; None for a
    /// kind this build does not know.
    pub fn says(&self) -> Option<(&'static str, String, String)> {
        let pct = |x: f64| format!("{:.0}", x * 100.0);
        let (secs, share, lost) = (self.secs, pct(self.share), pct(self.share) + "%");
        // by how many ships, where any were seen shooting at him
        let drop = match (self.n > 0, self.sunk) {
            (true, true) => format!("{:.0}秒被{}条船打掉{}%血，沉了", secs, self.n, share),
            (true, false) => format!("{:.0}秒被{}条船打掉{}%血", secs, self.n, share),
            (false, true) => format!("{:.0}秒掉{}%血，沉了", secs, share),
            (false, false) => format!("{:.0}秒掉{}%血", secs, share),
        };
        Some(match self.kind.as_str() {
            "torpedoed" => ("吃雷", format!("吃了{}条雷，掉{}%血", self.n, share), lost),
            "focused" => ("被集火", drop, lost),
            "ap" if self.sunk => ("吃AP", format!("{:.0}秒吃穿甲弹掉{}%血，沉了", secs, share), lost),
            "ap" => ("吃AP", format!("{:.0}秒吃穿甲弹掉{}%血", secs, share), lost),
            "one_ship" if self.sunk => ("被打穿", format!("{:.0}秒被一条船打掉{}%血，沉了", secs, share), lost),
            "one_ship" => ("被打穿", format!("{:.0}秒被一条船打掉{}%血", secs, share), lost),
            "sunk_in_one" => ("一波沉", drop, lost),
            "hurt" => ("大掉血", drop, lost),
            "early" => ("早沉", format!("沉前打掉对面{:.2}条船的血", self.dealt), String::new()),
            "fired" if self.own_ship => ("没输出", format!("主炮{}发命中{}%，分均伤害仅同船的{}%", self.n, pct(self.hit), share), wan(Some(self.dealt))),
            "fired" => ("没输出", format!("主炮{}发命中{}%，分均伤害仅同舰种的{}%", self.n, pct(self.hit), share), wan(Some(self.dealt))),
            _ => return None,
        })
    }
    pub fn when(&self) -> String {
        self.at.map_or(WHOLE.into(), mmss)
    }
}

impl Clan {
    /// (the player's row, his mark) as they are told: the three mistakes first, then the rest, each the costliest to
    /// its own side first; `CLAN_LINES` at most.
    pub fn told(&self) -> Vec<(&ClanRow, &Mark)> {
        let mut all: Vec<(&ClanRow, &Mark)> = self.rows.iter().flat_map(|r| r.marks.iter().map(move |m| (r, m))).filter(|(_, m)| m.says().is_some()).collect();
        all.sort_by(|a, b| (!a.1.mistake()).cmp(&!b.1.mistake()).then(a.1.cost.unwrap_or(0.0).total_cmp(&b.1.cost.unwrap_or(0.0))));
        all.truncate(CLAN_LINES);
        all
    }
}

impl ClanRow {
    /// What `m` moved the user's chance by, in points: a mistake of theirs is a gain of ours.
    pub fn moved(&self, m: &Mark) -> Option<(String, Tone)> {
        let d = m.cost.map(|c| if self.own { c } else { -c })?;
        Some((points(d), if (d * 100.0).round() == 0.0 { Tone::Plain } else { tone(d > 0.0) }))
    }
}

impl Moment {
    /// The tag, what happened in a few words, and the one number; None for a kind this build does not know.
    pub fn says(&self) -> Option<(&'static str, String, String)> {
        let took = |s: Option<f64>| s.map_or(String::new(), |s| if s >= 90.0 { format!("{:.0}分钟", (s / 60.0).round()) } else { format!("{s:.0}秒") });
        let letter = || "ABCDEFGH".get(self.zone?..=self.zone?).map(str::to_owned);
        Some(match self.kind.as_str() {
            "burst" => ("爆发", format!("{}打出", took(self.span)), wan(Some(self.value))),
            "fire" => ("纵火犯", format!("{}点着", took(self.span)), format!("{:.0} 把", self.value)),
            "melt" => ("融化", format!("被集火，{}掉血", took(self.span)), format!("{:.0}%", self.value * 100.0)),
            "zone" => ("关键占点", format!("拿下{}点，之后进账", letter().unwrap_or_default()), format!("{:.0} 分", self.value)),
            "spot" => ("侦察尖兵", "点亮伤害".into(), wan(Some(self.value))),
            "tank" => ("挨打王", "潜在伤害".into(), wan(Some(self.value))),
            "streak" => ("接连击沉", format!("{}连沉", took(self.span.filter(|s| *s >= 1.0))), format!("{:.0} 条", self.value)),
            _ => return None,
        })
    }
    /// When it happened, or that it is of the whole battle.
    pub fn when(&self) -> String {
        self.sec.map_or(WHOLE.into(), mmss)
    }
}

impl Stood {
    /// "1.5倍": dealt over due.
    pub fn times(&self) -> String {
        format!("{:.1}倍", self.ratio)
    }
    /// "19.7万 · 1694经验".
    pub fn figures(&self) -> String {
        wan(Some(self.damage)) + &self.xp.map_or(String::new(), |x| format!(" · {x:.0}经验"))
    }
}
