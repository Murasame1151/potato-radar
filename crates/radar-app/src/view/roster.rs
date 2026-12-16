//! 阵容: the two teams side by side, each player on two lines, their scores face to face on the centre line (user,
//! 2026-12-16: the 「中轴」 layout, target/proto/roster-c.html); a click opens that player under his row.
use super::*;
use crate::recent::{level, DMG, PR, WIN};

/// A row's own redraw sections, ours then theirs.
const ROWS: [[&str; 12]; 2] = [
    ["a0", "a1", "a2", "a3", "a4", "a5", "a6", "a7", "a8", "a9", "a10", "a11"],
    ["e0", "e1", "e2", "e3", "e4", "e5", "e6", "e7", "e8", "e9", "e10", "e11"],
];

/// The eight levels of the stats page as text on white: its yellow, light green and cyan darkened until each reads at
/// 4.5:1 (impeccable, 2026-12-16), the dark green pushed further to stay apart from the green.
const LT: [u32; 8] = [0xcd3333, 0xc25400, 0x8f6b00, 0x2f8000, 0x1d5c00, 0x177a93, 0x793db6, 0x582b80];
/// The damage bands (`BANDS`) as text on white, the same way.
const BT: [u32; 7] = [0xcf3030, 0xc25400, 0x8f6b00, 0x24804a, 0x2368b8, 0x7c42c4, 0x47208c];
/// A pull (points a 50:50 battle moves): where each of its eight colours starts, and the colours, grey in the middle.
const PULL: [f64; 7] = [-8.0, -4.0, -1.5, 1.5, 4.0, 8.0, 12.0];
const PULL_COLORS: [u32; 8] = [0xcd3333, 0xc25400, 0xb08a00, 0x9aa1a8, 0x2f8000, 0x177a93, 0x793db6, 0x582b80];

/// Text colour on a pull block: dark ink on the light middle bands (yellow, grey), white on the rest.
fn pull_ink(band: usize) -> Color {
    if matches!(band, 2 | 3) { INK } else { WHITE }
}

const ROW: f32 = 46.0;
/// A player who is not key in the 简约 roster: one line.
const SHORT: f32 = 26.0;
/// 场次, 胜率, 场均 / 经验.
const GRID: [f32; 3] = [48.0, 54.0, 54.0];
const GAP: f32 = 3.0;
/// Below this a half has no room for the six figures: the opened player shows them.
const ROOMY: f32 = 330.0;
const TIER_W: f32 = 30.0;
const SOFT: Color = Color::hex(0x3d4650, 1.0);
const LABEL: Color = Color::hex(0x6b747d, 1.0);
const DIVIDER: Color = Color::hex(0xe3e6ea, 1.0);
const SEPARATOR: Color = Color::hex(0xf0f2f4, 1.0);
const TIER: Color = Color::hex(0x8a929b, 1.0);
/// A good score; also the 转生 tag: not a beginner, not a star.
const GOOD: Color = Color::hex(0x2f8000, 1.0);
const BOSS: Color = Color::hex(0x793db6, 1.0);

fn lt(l: Option<usize>) -> Color {
    l.map_or(SOFT, |l| Color::hex(LT[l], 1.0))
}

/// A division as the roster draws it: its members (indices into the team), its pull and kind, and its 核心.
struct Division {
    members: Vec<usize>,
    pull: Option<f64>,
    kind: Option<&'static str>,
    core: Option<usize>,
}

fn divisions(m: &Model, players: &[Player], enemy: bool) -> Vec<Division> {
    use radar_core::live::divisions::Kind;
    let Some(f) = &m.frame else { return Vec::new() };
    let seat = |a: i64| players.iter().position(|p| account(p) == Some(a));
    let mut out: Vec<Division> = f
        .divisions
        .iter()
        .filter(|d| d.ally != enemy)
        .map(|d| {
            let mut members: Vec<usize> = d.accounts.iter().filter_map(|&a| seat(a)).collect();
            members.sort_unstable();
            let kind = match d.kind {
                Kind::Boss => "大佬车",
                Kind::Plain => "普通车",
                Kind::Toy => "玩具车",
            };
            Division { members, pull: Some(d.points), kind: Some(kind), core: d.core.and_then(seat) }
        })
        .filter(|d| d.members.len() > 1)
        .collect();
    out.sort_by(|a, b| b.pull.unwrap_or(0.0).total_cmp(&a.pull.unwrap_or(0.0)));
    out
}
fn pull(m: &Model, p: &Player) -> Option<f64> {
    let account = account(p)?;
    m.frame.as_ref()?.pulls.iter().find(|x| x.account == account).map(|x| x.points)
}

/// 阵容: both teams, ours on the left. Returns the bottom.
pub(super) fn roster(pen: &mut Pen, m: &Model, b: &Battle, v: &View, top: f32) -> f32 {
    let (left, right) = (pen.pane.0 + 10.0, pen.pane.1 - 10.0);
    let half = (right - left - 20.0) / 2.0;
    let roomy = half >= ROOMY;
    let live = !m.did.is_empty();
    let ranked = b.mode == "ranked";
    let card = pen.card(top);
    let mut y = top + 10.0;
    for (enemy, team) in [(false, &b.allies), (true, &b.enemies)] {
        head(pen, team, Column { x: if enemy { left + half + 20.0 } else { left }, w: half, enemy, roomy, live, ranked }, y);
    }
    y += if roomy { 28.0 + 32.0 } else { 28.0 };
    for x in [left, left + half + 20.0] {
        pen.fill(x, y, half, 1.0, 0.0, Color::hex(0xd9dde1, 1.0));
    }
    y += 1.0;
    let mut bottom = y;
    for (enemy, team) in [(false, &b.allies), (true, &b.enemies)] {
        let x = if enemy { left + half + 20.0 } else { left };
        let c = Column { x, w: half, enemy, roomy, live, ranked };
        bottom = bottom.max(column(pen, m, v, &team.players, &divisions(m, &team.players, enemy), c, y));
    }
    // the centre line between the teams, under the heads
    pen.fill(left + half + 10.0, y, 1.0, bottom - y, 0.0, LINE);
    bottom += 10.0;
    pen.grow(card, bottom - top);
    bottom
}

/// Where a team's half is, and how it is drawn.
#[derive(Clone, Copy)]
struct Column {
    x: f32,
    w: f32,
    enemy: bool,
    roomy: bool,
    live: bool,
    /// A ranked battle: the six figures are this ship's ranked-and-solo blend over the best league's (`fetch::ranked`).
    ranked: bool,
}
impl Column {
    /// The centre figure's width.
    fn middle(self) -> f32 {
        if self.live { 62.0 } else { 50.0 }
    }
    /// From the half's outer edge (the ship's name) inwards.
    fn place(self, d: f32) -> f32 {
        if self.enemy { self.x + self.w - d } else { self.x + d }
    }
    fn outer(self) -> Align {
        if self.enemy { Align::Right } else { Align::Left }
    }
    /// The left edge of the six figures.
    fn grid(self) -> f32 {
        let w = GRID.iter().sum::<f32>() + 2.0 * GAP;
        if self.enemy { self.x + 6.0 + self.middle() + 6.0 } else { self.x + self.w - 6.0 - self.middle() - 6.0 - w }
    }
    /// How far the name's room reaches from the outer edge.
    fn names(self) -> f32 {
        self.w - 6.0 - self.middle() - 6.0 - if self.roomy { GRID.iter().sum::<f32>() + 2.0 * GAP + 6.0 } else { 0.0 }
    }
}

/// The team's name and averages, and the column heads over the six figures.
fn head(pen: &mut Pen, team: &Team, c: Column, y: f32) {
    let Column { x, w, enemy, roomy, live, .. } = c;
    let line = y + base(28.0, 16.0);
    let (name, color) = if enemy { ("敌方", THEM) } else { ("我方", US) };
    let named = pen.width(name, (16.0, 600, color));
    pen.text(name, c.place(6.0), line, c.outer(), (16.0, 600, color));
    // the averages read left to right on both sides: put together first, then placed
    // text, ink, the gap after it
    let parts = [
        ("均分".to_string(), (13.0, 400, MUTE), 4.0),
        (int(team.avg_score), (14.0, 600, lt(level(team.avg_score, &PR))), 14.0),
        ("账号胜率".to_string(), (13.0, 400, MUTE), 4.0),
        (pct(team.avg_win_rate, 1), (14.0, 600, lt(level(team.avg_win_rate, &WIN))), 0.0),
    ];
    let span = |pen: &Pen, parts: &[(String, (f32, u16, Color), f32)]| parts.iter().map(|(t, ink, gap)| pen.width(t, *ink) + gap).sum::<f32>();
    // a narrow half drops the win rate, then the score too
    let room = w - 6.0 - named - 10.0 - 6.0;
    let fits = (0..=2).rev().map(|n| n * 2).find(|&n| span(pen, &parts[..n]) <= room).unwrap_or(0);
    let parts = &parts[..fits];
    let total = span(pen, parts) - parts.last().map_or(0.0, |p| p.2);
    let mut at = if enemy { c.place(6.0 + named + 10.0) - total } else { c.place(6.0 + named + 10.0) };
    for (t, ink, gap) in parts {
        pen.text(t, at, line, Align::Left, *ink);
        at += pen.width(t, *ink) + gap;
    }
    if !roomy {
        return;
    }
    // 单船 over 账号 beside the figures, then 场次 | 胜率 | 场均 over 经验, then the centre figure's name
    let (top, small) = (y + 28.0 + 2.0, |color| (12.0, 500, color));
    let (one, two) = (top + base(15.0, 12.0), top + 15.0 + base(15.0, 12.0));
    let mid = (one + two) / 2.0;
    let g = c.grid();
    let lab = if enemy { g + GRID.iter().sum::<f32>() + 2.0 * GAP + 6.0 } else { g - 6.0 };
    let lab_align = if enemy { Align::Left } else { Align::Right };
    let (upper, lower) = if c.ranked { ("本船", "联赛") } else { ("单船", "账号") };
    pen.text(upper, lab, one, lab_align, (12.0, 600, INK));
    pen.text(lower, lab, two, lab_align, small(LABEL));
    if c.ranked {
        let w = pen.width("本船", (12.0, 600, INK)).max(pen.width("联赛", small(LABEL)));
        pen.tip(Rect::new(if enemy { lab } else { lab - w }, top, w, 30.0), "ranked_head");
    }
    let right = |i: usize| g + GRID[..=i].iter().sum::<f32>() + i as f32 * GAP - 5.0;
    pen.text("场次", right(0), mid, Align::Right, small(MUTE));
    pen.text("胜率", right(1), mid, Align::Right, small(MUTE));
    pen.text("场均", right(2), one, Align::Right, small(MUTE));
    pen.text(if c.ranked { "裸经验" } else { "经验" }, right(2), two, Align::Right, small(MUTE));
    let centre = if enemy { x + 6.0 + c.middle() / 2.0 } else { x + w - 6.0 - c.middle() / 2.0 };
    pen.text(if live { "本局" } else { "评分" }, centre, mid, Align::Center, small(MUTE));
}

/// A class divider with its name in the middle. Returns the bottom.
fn divider(pen: &mut Pen, name: &str, x: f32, w: f32, y: f32) -> f32 {
    let ink = (12.0, 400, LABEL);
    let named = pen.width(name, ink) + 20.0;
    let side = (w - named) / 2.0;
    pen.fill(x, y + 10.5, side, 1.0, 0.0, DIVIDER);
    pen.fill(x + side + named, y + 10.5, side, 1.0, 0.0, DIVIDER);
    pen.text(name, x + w / 2.0, y + 2.0 + base(17.0, 12.0), Align::Center, ink);
    y + 21.0
}

fn class_name(kind: &str) -> &'static str {
    match kind {
        "AirCarrier" => "航母",
        "Battleship" => "战列",
        "Cruiser" => "巡洋",
        "Destroyer" => "驱逐",
        "Submarine" => "潜艇",
        _ => "其他",
    }
}

/// One team: its divisions first, together (user, 2026-12-16: "组队的放在一起，一起染色"), then the solo players
/// by class. Returns the bottom.
fn column(pen: &mut Pen, m: &Model, v: &View, players: &[Player], divs: &[Division], c: Column, top: f32) -> f32 {
    let mut y = top;
    let row = |pen: &mut Pen, i: usize, x: f32, w: f32, y: f32, core: bool| {
        pen.section(ROWS[usize::from(c.enemy)][i.min(11)]);
        let at = Column { x, w, ..c };
        let mut y = seat(pen, m, v, &players[i], i, at, core, y);
        if v.open == Some((c.enemy, i)) {
            y = detail(pen, m, &players[i], v.prefs, x, w, y + 2.0) + 6.0;
        }
        y
    };
    if !divs.is_empty() {
        y = divider(pen, "车队", c.x, c.w, y);
        for d in divs {
            y = division(pen, d, c, y, |pen, i, x, w, y| row(pen, i, x, w, y, d.core == Some(i)));
        }
    }
    let mut last = None;
    for i in (0..players.len()).filter(|i| !divs.iter().any(|d| d.members.contains(i))) {
        let class = class_name(&players[i].ship.kind);
        if last != Some(class) {
            y = divider(pen, class, c.x, c.w, y);
            last = Some(class);
        } else {
            pen.fill(c.x, y, c.w, 1.0, 0.0, SEPARATOR);
        }
        y = row(pen, i, c.x, c.w, y, false);
    }
    y
}

/// A division: a line naming it, its members, and a bar down its outer side in the colour of its pull.
fn division(pen: &mut Pen, d: &Division, c: Column, top: f32, mut row: impl FnMut(&mut Pen, usize, f32, f32, f32) -> f32) -> f32 {
    // per head, so a division reads on the players' scale: three plain players add up to a purple whole otherwise
    let head = d.pull.map(|p| p / d.members.len() as f64);
    let color = Color::hex(level(head, &PULL).map_or(PULL_COLORS[3], |l| PULL_COLORS[l]), 1.0);
    let line = top + 2.0 + base(16.0, 12.0);
    let kind = format!("{}人{}", d.members.len(), d.kind.unwrap_or("车队"));
    let ink = (12.0, 700, color);
    pen.text(&kind, c.place(12.0), line, c.outer(), ink);
    if let Some(p) = d.pull {
        let figure = format!("分量 {p:+.1}");
        pen.text(&figure, c.place(12.0 + pen.width(&kind, ink) + 8.0), line, c.outer(), (12.0, 600, MUTE));
    }
    pen.tip(Rect::new(c.x, top, c.w, 18.0), "division");
    let mut y = top + 18.0;
    let (x, w) = (if c.enemy { c.x } else { c.x + 4.0 }, c.w - 4.0);
    for (k, &i) in d.members.iter().enumerate() {
        if k > 0 {
            pen.fill(x, y, w, 1.0, 0.0, SEPARATOR);
        }
        y = row(pen, i, x, w, y);
    }
    pen.fill(if c.enemy { c.x + c.w - 4.0 } else { c.x }, top, 4.0, y - top, 2.0, color);
    y + 4.0
}

/// The player's live weight: None while nobody has one, Some(None) when he lost his, which means sunk.
fn weight<'a>(m: &'a Model, p: &Player) -> Option<Option<&'a ShipWeight>> {
    let f = m.frame.as_ref().filter(|f| !m.ended && !f.ship_weights.is_empty())?;
    let account = account(p)?;
    Some(f.ship_weights.iter().find(|w| w.account == account))
}
fn did<'a>(m: &'a Model, p: &Player) -> Option<&'a PlayerNow> {
    let account = account(p)?;
    m.did.iter().find(|x| x.account == account)
}
fn account(p: &Player) -> Option<i64> {
    p.account_id.as_ref()?.parse().ok()
}
/// The client does not see every hit: without the real number a player has dealt this much or more.
fn dealt(d: &PlayerNow) -> String {
    wan(Some(d.dealt())) + if d.exact { "" } else { "+" }
}

/// The damage on the colour of its band (`BANDS`; 7 = the rainbow). `faint` = much of his side's damage cannot be
/// seen from here, so the colour is only a guess: a tint, with the number in the colour.
pub(super) fn pill(pen: &mut Pen, text: &str, band: u8, faint: bool, at: Rect, line: f32) {
    let middle = at.x + at.w / 2.0;
    let Some(&hex) = BANDS.get(band as usize) else {
        pen.item(Kind::PushClip { rect: at, radius: 4.0 });
        pen.item(Kind::Image { image: (), rect: at, opacity: if faint { 0.3 } else { 1.0 } });
        pen.item(Kind::PopClip);
        if !faint {
            pen.text(text, middle + 1.0, line + 1.0, Align::Center, (15.0, 600, Color { a: 0.7, ..INK })); // the kit has no outline
        }
        return pen.text(text, middle, line, Align::Center, (15.0, 600, if faint { INK } else { WHITE }));
    };
    let color = Color::hex(hex, 1.0);
    pen.fill(at.x, at.y, at.w, at.h, 4.0, if faint { Color { a: 0.16, ..color } } else { color });
    pen.text(text, middle, line, Align::Center, (15.0, 600, if faint { color } else { WHITE }));
}

/// The league's metal: gold, silver, bronze.
fn league_color(league: u8) -> Color {
    Color::hex(
        match league {
            1 => 0xb8860b,
            2 => 0x7d8a96,
            _ => 0xa0623a,
        },
        1.0,
    )
}

fn roman(tier: u8) -> &'static str {
    ["", "I", "II", "III", "IV", "V", "VI", "VII", "VIII", "IX", "X", "★"].get(usize::from(tier)).copied().unwrap_or("")
}

/// The marks after a ship's name (AGENTS.md 「标记」): text, colour, tip. `core` = his division's 核心.
fn tags(p: &Player, core: bool) -> Vec<(&'static str, Color, &'static str)> {
    let f = &p.flags;
    let rated = p.overall.is_some() && !f.afk_bot;
    let score = p.score.filter(|_| rated);
    [
        (core, "核心", EVEN, "tag_core"),
        (score.is_some_and(|s| s >= PR[5]), "大佬", BOSS, "tag_boss"),
        (f.reroll, "转生", GOOD, "tag_reroll"),
        (f.novice, "新手", WARN, "tag_novice"),
        (f.low_tier_monster, "低级炸鱼怪", WARN, "tag_monster"),
        (f.afk_bot, "脚本", WARN, "tag_script"),
        (score.is_some_and(|s| s < PR[0]) && !f.novice, "不如脚本", WARN, "tag_worse"),
        (f.division_carried, "靠车队", THEM, "tag_carried"),
    ]
    .into_iter()
    .filter(|t| t.0)
    .map(|(_, text, color, tip)| (text, color, tip))
    .collect()
}

#[cfg(test)]
pub(super) fn tags_of(p: &Player) -> Vec<&'static str> {
    tags(p, false).into_iter().map(|t| t.0).collect()
}

/// Who keeps both lines in the 简约 roster: the user, anyone with a mark after his ship, anyone whose pull is in a
/// dark band (±4 and more), anyone scored blue and up (1,750; user, 2026-12-16: "蓝色评分也算").
fn key(m: &Model, p: &Player, core: bool) -> bool {
    let scored = p.score.filter(|_| p.overall.is_some() && !p.flags.afk_bot);
    p.is_self || !tags(p, core).is_empty() || pull(m, p).is_some_and(|x| x.abs() >= PULL[1].abs()) || scored.is_some_and(|s| s >= PR[4])
}

/// One player on two lines: tier, ship and marks over his name; the six figures; the centre figure. The enemy's half
/// is mirrored, the figures are not. In the 简约 roster a player who is not `key` gets one line: tier, ship, name and
/// the centre figure. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn seat(pen: &mut Pen, m: &Model, v: &View, p: &Player, i: usize, c: Column, core: bool, top: f32) -> f32 {
    let did = did(m, p);
    let dead = matches!(weight(m, p), Some(None)) || did.is_some_and(|d| d.sunk.is_some());
    let or_dead = |color| if dead { DEAD } else { color };
    let short = v.prefs.compact && !key(m, p, core);
    let h = if short { SHORT } else { ROW };
    let cell = Rect::new(c.x, top, c.w, h);
    if v.hover == Some(Hit::Player(c.enemy, i)) || v.open == Some((c.enemy, i)) {
        pen.fill(cell.x, cell.y, cell.w, cell.h, 5.0, HOVER);
    } else if p.is_self {
        pen.fill(cell.x, cell.y, cell.w, cell.h, 5.0, Color { a: 0.08, ..US });
    }
    pen.hit(cell, Hit::Player(c.enemy, i));
    pen.tip(cell, "roster");
    let y = top + if short { 3.0 } else { 5.0 };
    let (one, two) = (y + base(20.0, 15.0), y + 20.0 + base(17.0, 13.0));

    // the tier slot, in the colour of his pull
    let tier = roman(p.ship.tier);
    let slot = Rect::new(if c.enemy { c.place(6.0 + TIER_W) } else { c.place(6.0) }, y + 1.0, TIER_W, 18.0);
    let pull_band = pull(m, p).map(|pl| level(Some(pl), &PULL).unwrap_or(3));
    match pull_band {
        Some(l) => {
            pen.fill(slot.x, slot.y, slot.w, slot.h, 3.0, Color::hex(PULL_COLORS[l], if dead { 0.4 } else { 1.0 }));
            pen.text(tier, slot.x + slot.w / 2.0, slot.y + base(18.0, 11.0), Align::Center, (11.0, 700, pull_ink(l)));
            pen.tip(slot, "pull");
        }
        None => pen.text(tier, c.place(6.0), one, c.outer(), (12.0, 600, or_dead(TIER))),
    }

    // the ship and its marks, then the player
    // one line has the figures' room too: the ship, then his name after it
    let names = if short { c.w - 6.0 - c.middle() - 6.0 } else { c.names() } - (6.0 + TIER_W + 6.0);
    let chip = |pen: &Pen, t: &str| pen.width(t, (11.0, 600, INK)) + 6.0;
    let ink = (15.0, if p.is_self { 700 } else { 400 }, or_dead(INK));
    // the ship keeps three characters; marks that do not fit beside it go after his name on line two, which is cut
    // for them down to 30, about four letters (user, 2026-12-16: "放不下就写到id那里，省略部分id，展开位置大就能显示全了"); what still
    // does not fit is left to the opened player. A one-line row has no marks: a marked player is key.
    let keep = pen.width(p.ship_name(pen.zh), ink).min(45.0);
    let (mut marked, mut moved) = (0.0, 0.0);
    let (mut marks, mut later) = (Vec::new(), Vec::new());
    for m in tags(p, core) {
        let w = chip(pen, m.0) + 5.0;
        if keep + marked + w <= names {
            marked += w;
            marks.push(m);
        } else if !short && 30.0 + moved + w <= names {
            moved += w;
            later.push(m);
        }
    }
    let room = if short { names * 0.55 } else { names - marked };
    let ship = ellipsis(pen.measure, p.ship_name(pen.zh), room, Style::face(()), ink.0, ink.1);
    let from = 6.0 + TIER_W + 6.0;
    pen.styled(&ship, c.place(from), one, c.outer(), ink, TextStyle { strike: dead, ..Default::default() });
    // a chip `at` from the outer edge, its top at `ty`; returns where the next one goes
    let put = |pen: &mut Pen, at: f32, ty: f32, (text, color, tip): (&'static str, Color, &'static str)| {
        let w = chip(pen, text);
        let r = Rect::new(if c.enemy { c.place(at + w) } else { c.place(at) }, ty, w, 15.0);
        let (ground, ink) = if text == "核心" { (or_dead(color), WHITE) } else { (Color { a: 0.1, ..color }, or_dead(color)) };
        pen.fill(r.x, r.y, r.w, r.h, 3.0, ground);
        pen.text(text, r.x + r.w / 2.0, r.y + base(15.0, 11.0), Align::Center, (11.0, 600, ink));
        pen.tip(r, tip);
        at + w + 5.0
    };
    let mut at = from + pen.width(&ship, ink) + 5.0;
    for m in marks {
        at = put(pen, at, y + 2.5, m);
    }
    let name_cell = |pen: &mut Pen, start: f32, avail: f32, line: f32, by: f32, bh: f32| match pull_band {
        Some(l) => {
            let ink = (13.0, 400, pull_ink(l));
            let cut = ellipsis(pen.measure, &p.name, (avail - 8.0).max(0.0), Style::face(()), ink.0, ink.1);
            let tw = pen.wide(&cut, ink);
            if tw <= 0.0 {
                return 0.0;
            }
            let bw = tw + 8.0;
            let r = Rect::new(if c.enemy { c.place(start + bw) } else { c.place(start) }, by, bw, bh);
            pen.fill(r.x, r.y, r.w, r.h, 3.0, Color::hex(PULL_COLORS[l], if dead { 0.4 } else { 1.0 }));
            pen.put(&cut, r.x + r.w / 2.0, by + base(bh, 13.0), Align::Center, ink);
            pen.tip(r, "pull");
            bw
        }
        None => pen.cut(&p.name, c.place(start), line, avail, c.outer(), (13.0, 400, or_dead(MUTE))),
    };
    if short {
        let shipped = pen.width(&ship, ink) + 8.0;
        name_cell(pen, from + shipped, names - shipped, one, y + 2.0, 16.0);
    } else {
        let named = name_cell(pen, from, names - moved, two, y + 19.5, 18.0);
        let mut at = from + named + 5.0;
        for m in later {
            at = put(pen, at, y + 21.0, m);
        }
    }

    // the six figures: the ship's over the account's
    if c.roomy && !short {
        let g = c.grid();
        let right = |k: usize| g + GRID[..=k].iter().sum::<f32>() + k as f32 * GAP - 5.0;
        let plain = |size: f32, color| (size, 500, or_dead(color));
        let colored = |size: f32, l: Option<usize>| (size, 600, or_dead(lt(l)));
        let dash = |pen: &mut Pen, k: usize, line: f32, size: f32| pen.text("–", right(k), line, Align::Right, plain(size, SOFT));
        // a ranked battle: the win rate and base experience put on the random scale (`fetch::ranked`), so the eight bands hold;
        // the damage stays raw (no curve for it)
        let ranked = p.ranked.as_ref().filter(|_| c.ranked);
        match (&p.overall, p.ship_stats.as_ref()) {
            (_, _) if ranked.is_some() => {
                let r = ranked.unwrap();
                let eq = r.eq.unwrap_or_default();
                let few = (14.0, 700, or_dead(Color::hex(LT[0], 1.0)));
                match r.ship {
                    Some(s) => {
                        pen.text(&int(Some(s.rank_battles)), right(0), one, Align::Right, if s.rank_battles < 20.0 { few } else { plain(14.0, INK) });
                        let wr = eq.ship_win_rate.or(Some(s.win_rate));
                        pen.text(&pct(wr, 1), right(1), one, Align::Right, colored(14.0, level(wr, &WIN)));
                        pen.text(&wan(Some(s.damage)), right(2), one, Align::Right, plain(14.0, INK));
                    }
                    None => (0..3).for_each(|k| dash(pen, k, one, 14.0)),
                }
                match r.league {
                    Some(l) => {
                        let grey = l.battles < 20.0;
                        let ink = if grey { plain(13.0, SOFT) } else { (13.0, 700, or_dead(league_color(l.league))) };
                        pen.text(&int(Some(l.battles)), right(0), two, Align::Right, ink);
                        pen.text(&pct(Some(l.wins * 100.0 / l.battles.max(1.0)), 1), right(1), two, Align::Right, if grey { plain(13.0, SOFT) } else { plain(13.0, LABEL) });
                    }
                    None => {
                        dash(pen, 0, two, 13.0);
                        dash(pen, 1, two, 13.0);
                    }
                }
                pen.text(&int(eq.xp.or(r.rank.avg(r.rank.xp))), right(2), two, Align::Right, plain(13.0, LABEL));
                pen.tip(Rect::new(right(0) - GRID[0], y, GRID.iter().sum::<f32>() + 2.0 * GAP, 40.0), "ranked_row");
            }
            // the heads say 本船 / 联赛: random numbers under them would read as ranked ones
            (Some(_), _) if c.ranked => {
                for k in 0..3 {
                    dash(pen, k, one, 14.0);
                    dash(pen, k, two, 13.0);
                }
            }
            (Some(o), s) => {
                let battles = s.map_or(0.0, |s| s.battles);
                let few = (14.0, 700, or_dead(Color::hex(LT[0], 1.0)));
                pen.text(&int(Some(battles)), right(0), one, Align::Right, if battles < 20.0 { few } else { plain(14.0, SOFT) });
                match s.filter(|s| s.battles > 0.0) {
                    Some(s) => {
                        pen.text(&pct(s.win_rate, 1), right(1), one, Align::Right, colored(14.0, level(s.win_rate, &WIN)));
                        pen.text(&wan(s.avg_damage), right(2), one, Align::Right, colored(14.0, level(s.damage_ratio_adj, &DMG)));
                    }
                    None => {
                        dash(pen, 1, one, 14.0);
                        dash(pen, 2, one, 14.0);
                    }
                }
                pen.text(&int(Some(o.battles)), right(0), two, Align::Right, plain(13.0, LABEL));
                pen.text(&pct(Some(o.win_rate), 1), right(1), two, Align::Right, colored(13.0, level(Some(o.win_rate), &WIN)));
                pen.text(&int(o.avg_xp), right(2), two, Align::Right, plain(13.0, LABEL));
            }
            // a hidden profile the local table has seen: what it saw, where his figures would be
            (None, _) => match p.seen_text(true).filter(|t| !t.starts_with('约')) {
                Some(text) => {
                    let ink = (13.0, 400, or_dead(MUTE));
                    let tw = pen.ell(&text, right(2), one, GRID.iter().sum::<f32>(), Align::Right, ink);
                    pen.tip(Rect::new(right(2) - tw, y, tw, 20.0), "seen");
                }
                None => {
                    for k in 0..3 {
                        dash(pen, k, one, 14.0);
                        dash(pen, k, two, 13.0);
                    }
                }
            },
        }
    }

    // the centre figure: his score, or once the battle runs his damage over it
    let w = c.middle();
    let (mx, malign) = if c.enemy { (c.x + 6.0, Align::Left) } else { (c.x + c.w - 6.0, Align::Right) };
    // one line: the figure a size smaller, alone in the middle of the row; the score under the damage is left out
    let big_size = if short { 16.0 } else { 19.0 };
    let alone = top + (h - 22.0) / 2.0 + base(22.0, big_size);
    let quiet = |text: &str| Some((text.to_string(), (15.0, 400, MUTE)));
    let mut is_seen = false;
    let score = match p.status.as_str() {
        "bot" => quiet("人机"),
        _ if p.waits("stats") => None, // a spinner
        // the estimated PR stands where a score would; the longer 见n局 line goes by the figures
        "hidden" => match p.seen_text(true).filter(|t| t.starts_with('约')) {
            Some(text) => {
                is_seen = true;
                Some((text, (15.0, 400, MUTE)))
            }
            None => quiet("隐藏"),
        },
        "not-found" => quiet("未找到"),
        "unavailable" => quiet("失败"),
        _ => p.score.map_or_else(|| quiet("–"), |s| Some((int(Some(s)), (big_size, 700, lt(level(Some(s), &PR)))))),
    };
    match did {
        Some(d) => {
            let (big, small) = (if short { alone } else { y + base(22.0, 19.0) }, y + 22.0 + base(14.0, 12.0));
            if d.blame.is_some() {
                pen.text("战犯", mx, big, malign, (big_size, 700, THEM));
                pen.tip(Rect::new(if c.enemy { mx } else { mx - w }, y, w, 22.0), "blame");
            } else {
                let text = dealt(d);
                // [our, their] players' damage is short by what their victims lost without a name on it
                let faint = !d.exact && m.named.get(usize::from(c.enemy)).copied().flatten().is_some_and(|n| n < FAINT);
                match d.band {
                    Some(7) => {
                        let tw = (pen.width(&text, (15.0, 600, WHITE)) + 10.0).min(w);
                        let ph = if short { 20.0 } else { 22.0 };
                        let at = Rect::new(if c.enemy { mx } else { mx - tw }, y, tw, ph);
                        pill(pen, &text, 7, faint, at, y + base(ph, 15.0));
                    }
                    band => {
                        let color = band.and_then(|b| BT.get(b as usize)).map_or(SOFT, |&h| Color::hex(h, if faint { 0.55 } else { 1.0 }));
                        pen.text(&text, mx, big, malign, (big_size, 700, or_dead(color)));
                    }
                }
                pen.tip(Rect::new(if c.enemy { mx } else { mx - w }, y, w, 22.0), "due");
            }
            if let Some((text, (_, _, color))) = score.as_ref().filter(|_| !short) {
                pen.text(text, mx, small, malign, (12.0, 500, or_dead(*color)));
            }
        }
        None => match score {
            Some((text, ink)) => {
                let ink = (ink.0, ink.1, or_dead(ink.2));
                // a score is never cut: it may lean past the column into the gap beside it
                let tw = if is_seen || p.score.is_some() && p.status == "ready" {
                    pen.text(&text, mx, alone, malign, ink);
                    pen.width(&text, ink)
                } else {
                    pen.ell(&text, mx, alone, w, malign, ink)
                };
                if is_seen {
                    pen.tip(Rect::new(if c.enemy { mx } else { mx - tw }, y, tw, h - 10.0), "seen");
                }
            }
            None => pen.spin(if c.enemy { mx } else { mx - 13.0 }, alone),
        },
    }
    top + h
}

/// The figures of the opened player, name and value; None while it is still being fetched.
fn cells(m: &Model, p: &Player, prefs: Prefs) -> Vec<(&'static str, Option<String>)> {
    let mut cells = Vec::new();
    let mut add = |name, value| cells.push((name, Some(value)));
    if let Some(w) = weight(m, p) {
        let hp = |w: &ShipWeight| if w.seen { pct(Some(w.hp * 100.0), 0) } else { "未点亮".into() };
        add("剩余血量", w.map_or("已沉".into(), hp));
    }
    if let Some(d) = did(m, p) {
        add("本局伤害", dealt(d));
        if d.due.is_some() {
            add(if p.status == "hidden" { "按同船平均" } else { "按他平时" }, wan(d.due));
        }
        if d.xp.is_some() {
            add("本局经验", int(d.xp));
        }
        if d.due_xp.is_some() {
            add("应得经验", int(d.due_xp));
        }
        if d.spot.is_some() {
            add("点亮伤害", wan(d.spot));
        }
        if let Some(r) = d.ratio {
            add("表现", pct(Some(r * 100.0), 0));
        }
        if let Some(sec) = d.sunk {
            add("沉没时间", mmss(sec));
        }
        if let Some((sec, damage)) = d.blame {
            add("同水平沉于", mmss(sec.round()));
            match d.usual_xp {
                Some(_) => add("同期沉没经验", int(d.usual_xp)),
                None => add("同水平伤害", wan(Some(damage))),
            }
        }
    }
    // ranked battles: the blend, the best league, the account's ranked and solo numbers (base experience, not with premium)
    if let Some(r) = &p.ranked {
        let eq = r.eq.unwrap_or_default();
        if let Some(s) = r.ship {
            add("本船排位", int(Some(s.rank_battles)));
            add("加权胜率", pct(eq.ship_win_rate.or(Some(s.win_rate)), 1));
            add("加权场均", wan(Some(s.damage)));
        }
        // the account on the random scale, mixed with the random numbers: what the models read in a ranked battle
        if r.eq.is_some() {
            add("折算胜率", pct(eq.win_rate, 1));
            add("折算PR", int(eq.pr));
            add("折算裸经验", int(eq.xp));
        }
        if let Some(l) = r.league {
            add("最高联赛", league_name(l.league).into());
            add("联赛场次", int(Some(l.battles)));
            add("联赛胜率", pct(Some(l.wins * 100.0 / l.battles.max(1.0)), 1));
        }
        add("排位场次", int(Some(r.rank.battles)));
        add("排位胜率", pct(r.rank.win_rate(), 1));
        add("排位场均", wan(r.rank.avg(r.rank.damage)));
        add("排位裸经验", int(r.rank.avg(r.rank.xp)));
        add("单野场次", int(Some(r.solo.battles)));
        add("单野胜率", pct(r.solo.win_rate(), 1));
        add("单野场均", wan(r.solo.avg(r.solo.damage)));
        add("单野裸经验", int(r.solo.avg(r.solo.xp)));
    }
    if let Some(o) = &p.overall {
        let s = p.ship_stats.as_ref();
        add("本船场次", int(Some(s.map_or(0.0, |s| s.battles))));
        add("本船胜率", pct(s.and_then(|s| s.win_rate), 1));
        add("本船场均", wan(s.and_then(|s| s.avg_damage)));
        add("总场次", int(Some(o.battles)));
        add("总胜率", pct(Some(o.win_rate), 1));
        add("平均经验", int(o.avg_xp));
        add("PR", int(o.pr));
        add("单排胜率", pct(o.solo_win_rate, 1));
        let late = |none: &str| (!p.waits("extras")).then(|| none.to_string());
        if prefs.karma {
            cells.push(("人品", p.karma.map(|k| k.to_string()).or_else(|| late("–"))));
        }
        match &p.recent {
            _ if !prefs.yuyuko => {}
            Some(r) => {
                cells.push(("近7天场次", Some(int(Some(r.battles)))));
                cells.push(("近7天胜率", Some(pct(Some(r.win_rate), 1))));
                cells.push(("近7天场均", Some(wan(Some(r.avg_damage)))));
            }
            // a past battle's log has what was asked for then
            None if m.past.is_some() => {}
            None =>cells.push(("近7天", (!p.waits("seven")).then(|| "无数据".to_string()))),
        }
    }
    cells
}

/// The colour of an opened player's figure, as his row colours it (user, 2026-12-16: "这个地方也要把字染色"): the
/// eight bands for rates, PR and the ship's damage, the band of his showing for this battle, red for few battles on
/// the ship; the rest ink.
fn tone(m: &Model, p: &Player, name: &str) -> Color {
    let (o, s) = (p.overall.as_ref(), p.ship_stats.as_ref());
    match name {
        "本局伤害" | "表现" => did(m, p).and_then(|d| d.band).and_then(|b| BT.get(usize::from(b)).or(BT.last())).map_or(INK, |&h| Color::hex(h, 1.0)),
        "本船场次" if s.map_or(0.0, |s| s.battles) < 20.0 => Color::hex(LT[0], 1.0),
        "本船胜率" => lt(level(s.and_then(|s| s.win_rate), &WIN)),
        "本船场均" => lt(level(s.and_then(|s| s.damage_ratio_adj), &DMG)),
        "总胜率" => lt(level(o.map(|o| o.win_rate), &WIN)),
        "单排胜率" => lt(level(o.and_then(|o| o.solo_win_rate), &WIN)),
        "PR" => lt(level(o.and_then(|o| o.pr), &PR)),
        "近7天胜率" => lt(level(p.recent.as_ref().map(|r| r.win_rate), &WIN)),
        "加权胜率" => lt(level(p.ranked.as_ref().and_then(|r| r.eq?.ship_win_rate), &WIN)),
        "折算胜率" => lt(level(p.ranked.as_ref().and_then(|r| r.eq?.win_rate), &WIN)),
        "折算PR" => lt(level(p.ranked.as_ref().and_then(|r| r.eq?.pr), &PR)),
        _ => INK,
    }
}

/// The opened player under his row, across his team's half. Returns the bottom.
fn detail(pen: &mut Pen, m: &Model, p: &Player, prefs: Prefs, left: f32, width: f32, top: f32) -> f32 {
    let cells = cells(m, p, prefs);
    let per = if width >= ROOMY { 3 } else { 2 };
    let mut seen_tip = false;
    let why: Option<String> = p.error.clone().or_else(|| match p.status.as_str() {
        _ if p.overall.is_some() || p.waits("stats") => None,
        "hidden" => Some(match p.seen_text(false) {
            Some(s) => {
                seen_tip = true;
                format!("隐藏战绩 · {s}")
            }
            None => "隐藏战绩".into(),
        }),
        "not-found" => Some("未找到玩家".into()),
        "bot" => Some("人机".into()),
        "unavailable" => Some("读取失败".into()),
        _ => None,
    });
    let seasons: Vec<String> = p.ranked.iter().flat_map(|r| &r.seasons).map(season_line).collect();
    let height = 20.0 + 24.0 + if why.is_some() { 30.0 } else { 0.0 } + cells.len().div_ceil(per) as f32 * 51.0 + if seasons.is_empty() { 0.0 } else { 8.0 + 24.0 * (seasons.len() + 1) as f32 };
    pen.fill(left, top, width, height, 5.0, HOVER);
    let (x, mut y) = (left + 12.0, top + 10.0);
    let marks: Vec<_> = tags(p, false).into_iter().map(|(text, color, tip)| (text, (15.0, 600, color), tip)).collect();
    let room = marks.iter().map(|&(text, ink, _)| 8.0 + pen.width(text, ink)).sum::<f32>();
    let mut at = x + pen.cut(&p.name, x, y + base(24.0, 16.0), width - 24.0 - room, Align::Left, (16.0, 600, INK));
    for (text, ink, tip) in marks {
        at += 8.0;
        let w = pen.width(text, ink);
        pen.text(text, at, y + base(24.0, 16.0), Align::Left, ink);
        pen.tip(Rect::new(at, y, w, 24.0), tip);
        at += w;
    }
    y += 30.0;
    if let Some(why) = why {
        let w = pen.ell(&why, x, y + base(24.0, 16.0), width - 24.0, Align::Left, (15.0, 400, MUTE));
        if seen_tip {
            pen.tip(Rect::new(x, y, w, 24.0), "seen");
        }
        y += 30.0;
    }
    let col = (width - 12.0) / per as f32;
    for (i, (name, value)) in cells.iter().enumerate() {
        let (x, y) = (x + col * (i % per) as f32, y + 51.0 * (i / per) as f32);
        pen.text(name, x, y + base(19.5, 14.0), Align::Left, (14.0, 400, MUTE));
        let tip = match *name {
            "剩余血量" | "本局伤害" | "本局经验" | "沉没时间" | "同水平沉于" | "同水平伤害" | "同期沉没经验" => "detail_battle",
            "按他平时" | "按同船平均" | "应得经验" | "表现" => "due",
            "人品" => "detail_karma",
            "本船排位" | "加权胜率" | "加权场均" | "折算胜率" | "折算PR" | "折算裸经验" => "ranked_row",
            n if ["排位", "单野", "联赛", "最高联赛"].iter().any(|k| n.starts_with(k)) => "ranked_row",
            n if n.starts_with("本船") => "detail_ship",
            n if n.starts_with("近7天") => "detail_recent",
            _ => "detail_account",
        };
        pen.tip(Rect::new(x - 6.0, y - 2.0, col, 51.0), tip);
        match value {
            Some(value) => pen.text(value, x, y + 19.5 + base(25.5, 17.0), Align::Left, (17.0, 600, tone(m, p, name))),
            None => pen.spin(x, y + 19.5 + base(25.5, 17.0)),
        }
        // the account-wide numbers of a 低级炸鱼怪 were farmed in low tiers; in a narrow pane his tag alone says it
        if let (true, "总胜率" | "PR", Some(value)) = (p.flags.low_tier_monster, *name, value) {
            let (at, ink) = (x + pen.width(value, (17.0, 600, INK)) + 3.0, (14.0, 400, WARN));
            let w = pen.width("(虚高)", ink);
            if at + w <= x + col - 6.0 {
                pen.text("(虚高)", at, y + 19.5 + base(25.5, 14.0), Align::Left, ink);
                pen.tip(Rect::new(at, y + 19.5, w, 25.5), "inflated");
            }
        }
    }
    // the seasons, newest first, one line each across the width
    if !seasons.is_empty() {
        let mut y = y + 51.0 * cells.len().div_ceil(per) as f32 + 8.0;
        pen.text("历届排位", x, y + base(24.0, 14.0), Align::Left, (14.0, 400, MUTE));
        pen.tip(Rect::new(x, y, width - 24.0, 24.0 * (seasons.len() + 1) as f32), "ranked_seasons");
        for line in &seasons {
            y += 24.0;
            pen.ell(line, x, y + base(24.0, 15.0), width - 24.0, Align::Left, (15.0, 400, INK));
        }
    }
    top + height
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pull_ink_uses_dark_text_on_light_bands() {
        let got: Vec<Color> = (0..PULL_COLORS.len()).map(pull_ink).collect();
        assert_eq!(got, vec![WHITE, WHITE, INK, INK, WHITE, WHITE, WHITE, WHITE]);
    }
}
