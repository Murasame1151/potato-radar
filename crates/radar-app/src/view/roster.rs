//! 阵容: the two teams side by side, each player on two lines, their scores face to face on the centre line (user,
//! 2026-12-16: the 「中轴」 layout, target/proto/roster-c.html); a click opens that player under his row.
use super::*;
use crate::recent::{level, DMG, PR, WIN};
use super::notebook::{self, NOTE};
use radar_core::notes::{Note, Notes};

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
/// The damage block's colours: `BANDS`, the green and blue darker for its white text.
const BLOCK: [u32; 7] = [0xcf3030, 0xe7781b, 0xd9a800, 0x24804a, 0x226fc2, 0x8a4ed6, 0x47208c];
/// A pull (points a 50:50 battle moves): where each of its eight colours starts, and the colours, grey in the middle.
const PULL: [f64; 7] = [-8.0, -4.0, -1.5, 1.5, 4.0, 8.0, 12.0];
const PULL_COLORS: [u32; 8] = [0xcd3333, 0xc25400, 0xb08a00, 0x9aa1a8, 0x2f8000, 0x177a93, 0x793db6, 0x582b80];
/// The same as text on their own pale ground (the front block, A 主次): each darkened to read at 4.5:1 on it.
const PULL_T: [u32; 8] = [0xb02828, 0xa04500, 0x6e5600, 0x59626b, 0x276b00, 0x11667b, 0x793db6, 0x582b80];

/// A pull colour at 14% on white: the ground of the front block.
pub(super) fn pale(hex: u32) -> Color {
    let mix = |shift: u32| (((hex >> shift) & 0xff) as f32 * 0.14 + 255.0 * 0.86).round() as u32;
    Color::hex(mix(16) << 16 | mix(8) << 8 | mix(0), 1.0)
}

/// 海猴式's division badges, on colours none of which is on the pull scale, so a badge never reads as a pull.
const DIVC: [u32; 3] = [0xd6336c, 0x495057, 0x3b5bdb];
/// The user's own row: a pale green ground and a green line round it.
const ME: Color = Color::hex(0xeef5f1, 1.0);
/// The block of a sunk player: a grey white text still reads on.
pub(super) const SUNK: Color = Color::hex(0x6b737b, 1.0);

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
const LEGEND: Color = Color::hex(PULL_COLORS[7], 1.0);
/// Below this many battles on the ship, its win rate and average damage stay ungraded (same cut as red 本船场次).
const SHIP_MIN_BATTLES: f64 = 20.0;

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

/// 阵容: both teams, ours on the left (or stacked Allies above Enemies when `is_compact`). Returns the bottom.
pub(super) fn roster(pen: &mut Pen, m: &Model, b: &Battle, notes: Option<&Notes>, v: &View, top: f32) -> f32 {
    let (left, right) = (pen.pane.0 + 10.0, pen.pane.1 - 10.0);
    let stacked = is_compact(v.size);
    let live = !m.did.is_empty();
    let ranked = b.mode == "ranked";
    let card = pen.card(top);
    let mut y = top + 10.0;
    if stacked {
        let col_w = right - left;
        let roomy = col_w >= ROOMY;
        for (idx, (enemy, team)) in [(false, &b.allies), (true, &b.enemies)].into_iter().enumerate() {
            if idx > 0 {
                y += 12.0;
                pen.fill(left, y, col_w, 1.0, 0.0, DIVIDER);
                y += 10.0;
            }
            let c = Column { x: left, w: col_w, enemy, mirror: false, roomy, live, ranked };
            head(pen, team, c, v.prefs.shown(live), y);
            y += if roomy { 28.0 + 32.0 } else { 28.0 };
            pen.fill(left, y, col_w, 1.0, 0.0, Color::hex(0xd9dde1, 1.0));
            y += 1.0;
            y = column(pen, m, b, v, notes, &team.players, &divisions(m, &team.players, enemy), c, y);
        }
        let bottom = y + 10.0;
        pen.grow(card, bottom - top);
        return bottom;
    }
    let half = (right - left - 20.0) / 2.0;
    let roomy = half >= ROOMY;
    for (enemy, team) in [(false, &b.allies), (true, &b.enemies)] {
        head(pen, team, Column { x: if enemy { left + half + 20.0 } else { left }, w: half, enemy, mirror: enemy, roomy, live, ranked }, v.prefs.shown(live), y);
    }
    y += if roomy { 28.0 + 32.0 } else { 28.0 };
    for x in [left, left + half + 20.0] {
        pen.fill(x, y, half, 1.0, 0.0, Color::hex(0xd9dde1, 1.0));
    }
    y += 1.0;
    let mut bottom = y;
    for (enemy, team) in [(false, &b.allies), (true, &b.enemies)] {
        let x = if enemy { left + half + 20.0 } else { left };
        let c = Column { x, w: half, enemy, mirror: enemy, roomy, live, ranked };
        bottom = bottom.max(column(pen, m, b, v, notes, &team.players, &divisions(m, &team.players, enemy), c, y));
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
    mirror: bool,
    roomy: bool,
    live: bool,
    /// A ranked battle: the six figures are this ship's ranked-and-solo blend over the best league's (`fetch::ranked`).
    ranked: bool,
}
impl Column {
    /// The centre figure's width.
    fn middle(self) -> f32 {
        // the damage block's width: wider, and at 1060 a mark like 团队短板 has no room left after a cut name
        if self.live { 62.0 } else { 50.0 }
    }
    /// From the half's outer edge (the ship's name) inwards.
    fn place(self, d: f32) -> f32 {
        if self.mirror { self.x + self.w - d } else { self.x + d }
    }
    fn outer(self) -> Align {
        if self.mirror { Align::Right } else { Align::Left }
    }
    /// The left edge of the six figures.
    fn grid(self) -> f32 {
        let w = GRID.iter().sum::<f32>() + 2.0 * GAP;
        if self.mirror { self.x + 6.0 + self.middle() + 6.0 } else { self.x + self.w - 6.0 - self.middle() - 6.0 - w }
    }
    /// How far the name's room reaches from the outer edge.
    fn names(self) -> f32 {
        self.w - 6.0 - self.middle() - 6.0 - if self.roomy { GRID.iter().sum::<f32>() + 2.0 * GAP + 6.0 } else { 0.0 }
    }
}

/// The team's name and averages, and the column heads over the figures.
fn head(pen: &mut Pen, team: &Team, c: Column, figs: [Option<Fig>; Fig::MOST], y: f32) {
    let Column { x, w, enemy, mirror, roomy, live, .. } = c;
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
    let mut at = if mirror { c.place(6.0 + named + 10.0) - total } else { c.place(6.0 + named + 10.0) };
    for (t, ink, gap) in parts {
        pen.text(t, at, line, Align::Left, *ink);
        at += pen.width(t, *ink) + gap;
    }
    if !roomy {
        return;
    }
    let (top, small) = (y + 28.0 + 2.0, |color| (12.0, 500, color));
    let (one, two) = (top + base(15.0, 12.0), top + 15.0 + base(15.0, 12.0));
    let mid = (one + two) / 2.0;
    let g = c.grid();
    let right = |i: usize| g + GRID[..=i].iter().sum::<f32>() + i as f32 * GAP - 5.0;
    if c.ranked {
        // 本船 over 联赛 beside the figures, then 场次 | 胜率 | 场均 over 裸经验
        let lab = if mirror { g + GRID.iter().sum::<f32>() + 2.0 * GAP + 6.0 } else { g - 6.0 };
        let lab_align = if mirror { Align::Left } else { Align::Right };
        pen.text("本船", lab, one, lab_align, (12.0, 600, INK));
        pen.text("联赛", lab, two, lab_align, small(LABEL));
        let w = pen.width("本船", (12.0, 600, INK)).max(pen.width("联赛", small(LABEL)));
        pen.tip(Rect::new(if mirror { lab } else { lab - w }, top, w, 30.0), "ranked_head");
        pen.text("场次", right(0), mid, Align::Right, small(MUTE));
        pen.text("胜率", right(1), mid, Align::Right, small(MUTE));
        pen.text("场均", right(2), one, Align::Right, small(MUTE));
        pen.text("裸经验", right(2), two, Align::Right, small(MUTE));
    } else {
        // the picked figures' names: three over line one, two over line two, a column with one name has it centred
        for k in 0..3 {
            match (figs[k], figs.get(k + 3).copied().flatten()) {
                (Some(a), Some(b)) => {
                    pen.text(a.name(), right(k), one, Align::Right, small(MUTE));
                    pen.text(b.name(), right(k), two, Align::Right, (11.0, 500, LABEL));
                }
                (Some(a), None) => pen.text(a.name(), right(k), mid, Align::Right, small(MUTE)),
                (None, Some(b)) => pen.text(b.name(), right(k), two, Align::Right, (11.0, 500, LABEL)),
                (None, None) => {}
            }
        }
    }
    let centre = if mirror { x + 6.0 + c.middle() / 2.0 } else { x + w - 6.0 - c.middle() / 2.0 };
    pen.text(if live { "本局" } else { "评分" }, centre, mid, Align::Center, small(MUTE));
}

/// One team: its divisions first, together (user, 2026-12-16: "组队的放在一起，一起染色"), then the solo players
/// by class; or, apart, everyone by class. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn column(pen: &mut Pen, m: &Model, b: &Battle, v: &View, notes: Option<&Notes>, players: &[Player], divs: &[Division], c: Column, top: f32) -> f32 {
    let mut y = top;
    // apart: divisions where their classes put them, each marked by a numbered chip (`Prefs::together`)
    let apart = !v.prefs.together();
    let row = |pen: &mut Pen, i: usize, x: f32, w: f32, y: f32, core: bool| {
        pen.section(ROWS[usize::from(c.enemy)][i.min(11)]);
        let at = Column { x, w, ..c };
        // apart: a division's members where their classes put them, a chip numbered as the division is listed
        let chip = divs.iter().enumerate().find(|(_, d)| apart && d.members.contains(&i)).map(|(k, d)| (k + 1, pull_color(d), d.kind));
        let mut y = seat(pen, m, v, note_of(notes, &players[i]), &players[i], i, at, core, chip, y);
        if v.open == Some((c.enemy, i)) {
            let start_y = y + 2.0;
            let t = anim::ease_at(&anim::DRAWER_OPEN, v.fx.roster_open, anim::DRAWER_OPEN_D);
            let a = anim::ease_at(&anim::PAGE_FADE, v.fx.roster_open, anim::PAGE_FADE_D);
            if t >= 0.999 && a >= 0.999 {
                y = detail(pen, m, b, &players[i], v, notes, x, w, start_y) + 6.0;
            } else {
                let first_item = pen.items.len();
                let first_hit = pen.hits.len();
                let first_tip = pen.tips.len();
                let full_bottom = detail(pen, m, b, &players[i], v, notes, x, w, start_y);
                let clip_h = ((full_bottom - start_y) * t).max(0.0);
                let area = Rect::new(x, start_y, w, clip_h);
                for h in &mut pen.hits[first_hit..] {
                    h.0 = parts::within(h.0, area);
                }
                for t in &mut pen.tips[first_tip..] {
                    t.0 = parts::within(t.0, area);
                }
                let id = pen.id;
                pen.items.splice(first_item..first_item, [
                    Item { id, kind: Kind::PushClip { rect: area, radius: 0.0 } },
                    Item { id, kind: Kind::PushGroup { dx: 0.0, dy: 6.0 * (1.0 - t), scale: 1.0, origin: (0.0, 0.0), opacity: a } },
                ]);
                pen.item(Kind::PopGroup);
                pen.item(Kind::PopClip);
                pen.next();
                y = start_y + clip_h + 6.0;
            }
        }
        y
    };
    // no line naming the divisions either (user, 2026-12-17: "车队也不用，大家看得懂")
    if !apart {
        for d in divs {
            y = division(pen, d, c, y, |pen, i, x, w, y| row(pen, i, x, w, y, d.core == Some(i)));
        }
    }
    // still in class order, but no line naming each class (user, 2026-12-17: "战列巡洋的分界线不要")
    for i in (0..players.len()).filter(|i| apart || !divs.iter().any(|d| d.members.contains(i))) {
        if y > top {
            pen.fill(c.x, y, c.w, 1.0, 0.0, SEPARATOR);
        }
        y = row(pen, i, c.x, c.w, y, apart && divs.iter().any(|d| d.core == Some(i)));
    }
    y
}

/// A division's colour: its pull per head, so that it reads on the players' scale (three plain players add up to a
/// purple whole otherwise).
fn pull_color(d: &Division) -> Color {
    let head = d.pull.map(|p| p / d.members.len() as f64);
    Color::hex(level(head, &PULL).map_or(PULL_COLORS[3], |l| PULL_COLORS[l]), 1.0)
}

/// A division: a line naming it, its members, and a bar down its outer side in the colour of its pull.
fn division(pen: &mut Pen, d: &Division, c: Column, top: f32, mut row: impl FnMut(&mut Pen, usize, f32, f32, f32) -> f32) -> f32 {
    let color = pull_color(d);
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
    let (x, w) = (if c.mirror { c.x } else { c.x + 4.0 }, c.w - 4.0);
    for (k, &i) in d.members.iter().enumerate() {
        if k > 0 {
            pen.fill(x, y, w, 1.0, 0.0, SEPARATOR);
        }
        y = row(pen, i, x, w, y);
    }
    pen.fill(if c.mirror { c.x + c.w - 4.0 } else { c.x }, top, 4.0, y - top, 2.0, color);
    y + 4.0
}

/// How a figure is coloured: by its level of the eight, red and bold for too few battles on the ship, or plain.
enum Hue {
    Level(Option<usize>),
    Few,
    Plain,
    /// This battle's showing (`BANDS`).
    Band(Option<u8>),
    /// A pull's band (`PULL`).
    Pull(usize),
}

/// One picked figure of a player, as the opened player colours it (`tone`); None: a dash. The account's figures need
/// a public profile, the battle's (伤害, 局经验 …) a running battle.
fn figure(m: &Model, p: &Player, f: Fig) -> Option<(String, Hue)> {
    let (o, s) = (p.overall.as_ref(), p.ship_stats.as_ref());
    let ship = s.filter(|s| s.battles > 0.0);
    let d = did(m, p);
    let band = |d: &PlayerNow| Hue::Band(d.band);
    Some(match f {
        Fig::ShipBattles => {
            o?;
            let n = s.map_or(0.0, |s| s.battles);
            (int(Some(n)), if n < SHIP_MIN_BATTLES { Hue::Few } else { Hue::Plain })
        }
        Fig::ShipWin => {
            let s = ship?;
            let hue = if s.battles < SHIP_MIN_BATTLES { Hue::Plain } else { Hue::Level(level(s.win_rate, &WIN)) };
            (pct(s.win_rate, 1), hue)
        }
        Fig::ShipDamage => {
            let s = ship?;
            let hue = if s.battles < SHIP_MIN_BATTLES { Hue::Plain } else { Hue::Level(level(s.raw_ratio(), &DMG)) };
            (wan(s.avg_damage), hue)
        }
        Fig::Battles => (int(Some(o?.battles)), Hue::Plain),
        Fig::Win => (pct(Some(o?.win_rate), 1), Hue::Level(level(Some(o?.win_rate), &WIN))),
        Fig::Xp => (int(Some(o?.avg_xp?)), Hue::Plain),
        Fig::Pr => (int(Some(o?.pr?)), Hue::Level(level(o?.pr, &PR))),
        Fig::Solo => (pct(Some(o?.solo_win_rate?), 1), Hue::Level(level(o?.solo_win_rate, &WIN))),
        Fig::SameDiv => {
            let o = o?;
            let (battles, wr) = match div_size(m, p) {
                2 => (o.div2_battles.unwrap_or(0.0), o.div2_win_rate),
                n if n >= 3 => (o.div3_battles.unwrap_or(0.0), o.div3_win_rate),
                _ => (o.solo_battles, o.solo_win_rate),
            };
            let wr = wr.filter(|_| battles > 0.0)?;
            let hue = if battles < SHIP_MIN_BATTLES { Hue::Plain } else { Hue::Level(level(Some(wr), &WIN)) };
            (pct(Some(wr), 1), hue)
        }
        Fig::Karma => (p.karma?.to_string(), Hue::Plain),
        Fig::Score => {
            let score = p.score.filter(|_| o.is_some() && !p.flags.afk_bot)?;
            (int(Some(score)), Hue::Level(level(Some(score), &PR)))
        }
        Fig::Pull => {
            let x = pull(m, p)?;
            (format!("{x:+.1}"), Hue::Pull(level(Some(x), &PULL).unwrap_or(3)))
        }
        Fig::Dealt => {
            let d = d?;
            match est_for(m, p, Some(d)) {
                Some(est) => (block_est(est), Hue::Plain),
                None => (dealt(d), band(d)),
            }
        }
        Fig::LiveXp => (int(d?.xp), Hue::Plain),
        Fig::Spot => (wan(d?.spot), Hue::Plain),
        Fig::Ratio => (pct(Some(d?.ratio? * 100.0), 0), band(d?)),
        Fig::Hp => match weight(m, p)? {
            Some(w) if w.seen => (pct(Some(w.hp * 100.0), 0), Hue::Plain),
            Some(_) => ("未点亮".into(), Hue::Plain),
            None => ("已沉".into(), Hue::Plain),
        },
    })
}

/// The player's live weight: None while nobody has one, Some(None) when he lost his, which means sunk.
fn weight<'a>(m: &'a Model, p: &Player) -> Option<Option<&'a ShipWeight>> {
    let f = m.frame.as_ref().filter(|f| !m.ended && !f.ship_weights.is_empty())?;
    let account = account(p)?;
    Some(f.ship_weights.iter().find(|w| w.account == account))
}
pub(super) fn did<'a>(m: &'a Model, p: &Player) -> Option<&'a PlayerNow> {
    let account = account(p)?;
    m.did.iter().find(|x| x.account == account)
}
fn account(p: &Player) -> Option<i64> {
    p.account_id.as_ref()?.parse().ok()
}
fn est_for(m: &Model, p: &Player, d: Option<&PlayerNow>) -> Option<i32> {
    if d.is_some_and(|x| x.exact) {
        return None;
    }
    m.damage_est(account(p)?)
}
fn block_est(est: i32) -> String {
    match crate::lang::now() {
        Lang::En | Lang::Ja => format!("~{}k", (f64::from(est) / 1000.0).round() as i64),
        Lang::Zh | Lang::Tw => format!("估{:.1}w", f64::from(est) / 1e4),
    }
}
/// The client does not see every hit: without the real number a player has dealt this much or more.
fn dealt(d: &PlayerNow) -> String {
    wan(Some(d.dealt())) + if d.exact { "" } else { "+" }
}

/// The same on the roster's damage block: 9.9w+ in Chinese (user, 2026-12-17: "xx万显示成xxxw+"); non-Chinese uses 99k+.
pub(super) fn block_wan(d: &PlayerNow) -> String {
    let plus = if d.exact { "" } else { "+" };
    match crate::lang::now() {
        Lang::En | Lang::Ja => dealt(d),
        Lang::Zh | Lang::Tw => format!("{:.1}w{plus}", d.dealt() / 1e4),
    }
}

/// The damage on the colour of its band (`BANDS`; 7 = the rainbow). `faint` = much of his side's damage cannot be
/// seen from here, so the colour is only a guess: a tint, with the number in the colour.
/// White text reads on it: the green and blue darkened, orange and yellow keep ink (impeccable, 2026-12-17).
pub(super) fn pill(pen: &mut Pen, text: &str, band: u8, faint: bool, at: Rect, line: f32) {
    let middle = at.x + at.w / 2.0;
    let Some(&hex) = BLOCK.get(band as usize) else {
        pen.item(Kind::PushClip { rect: at, radius: 4.0 });
        pen.item(Kind::Image { image: Picture::Rainbow, rect: at, opacity: if faint { 0.3 } else { 1.0 } });
        pen.item(Kind::PopClip);
        if !faint {
            pen.text(text, middle + 1.0, line + 1.0, Align::Center, (15.0, 600, Color { a: 0.7, ..INK })); // the kit has no outline
        }
        return pen.text(text, middle, line, Align::Center, (15.0, 600, if faint { INK } else { WHITE }));
    };
    let color = Color::hex(hex, 1.0);
    pen.fill(at.x, at.y, at.w, at.h, 4.0, if faint { Color { a: 0.16, ..color } } else { color });
    let ink = match band {
        _ if faint => color,
        1 | 2 => INK,
        _ => WHITE,
    };
    pen.text(text, middle, line, Align::Center, (15.0, 600, ink));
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

/// Sails alone in this battle, as far as the frame's divisions tell; not known before the stream's roster.
fn alone(m: &Model, p: &Player) -> bool {
    let (Some(f), Some(_)) = (&m.frame, account(p)) else { return false };
    !(m.past.is_some() && f.divisions.is_empty()) && div_size(m, p) == 1
}

/// Division size in this battle (1, 2, or 3); defaults to 1 before the stream's roster arrives.
fn div_size(m: &Model, p: &Player) -> usize {
    let (Some(f), Some(a)) = (&m.frame, account(p)) else { return 1 };
    f.divisions.iter().find(|d| d.accounts.contains(&a)).map_or(1, |d| d.accounts.len())
}

fn rated_pull(m: &Model, p: &Player) -> Option<f64> {
    let f = &p.flags;
    // Hidden/unavailable/not-found players still get a small non-zero PlayerPull in `frame.pulls`,
    // so pull-based strength tags require a loaded profile, ready status, not afk_bot, and not self.
    let rated = p.overall.is_some() && p.status == "ready" && !f.afk_bot && !p.is_self;
    pull(m, p).filter(|_| rated).map(|v| (v * 10.0).round() / 10.0)
}

/// Whether `p` qualifies for 大佬 / 神佬 / 超级大佬, matching the roster's pull-based tag rule.
pub(super) fn is_boss(m: &Model, p: &Player) -> bool {
    p.flags.super_boss || rated_pull(m, p).is_some_and(|x| x >= PULL[5])
}

/// Whether `p` qualifies for 团队短板, matching the roster's pull-based tag rule.
pub(super) fn is_weak(m: &Model, p: &Player) -> bool {
    !p.flags.novice && rated_pull(m, p).is_some_and(|x| x < PULL[0])
}

/// The marks after a ship's name (AGENTS.md 「标记」): text, colour, tip. `core` = his division's 核心; `alone` = he
/// is known to sail alone, the one time a 车队组件 is marked (user, 2026-12-17: "在单野出现时标记为车队组件").
fn tags(m: &Model, p: &Player, core: bool, alone: bool) -> Vec<(&'static str, Color, &'static str)> {
    let f = &p.flags;
    let p_pull = rated_pull(m, p);
    [
        (core, "核心", EVEN, "tag_core"),
        (f.super_boss, "超级大佬", BOSS, "tag_super_boss"),
        (!f.super_boss && p_pull.is_some_and(|x| x >= PULL[6]), "神佬", LEGEND, "tag_legend"),
        (!f.super_boss && p_pull.is_some_and(|x| (PULL[5]..PULL[6]).contains(&x)), "大佬", BOSS, "tag_boss"),
        (f.reroll, "转生", GOOD, "tag_reroll"),
        (f.novice, "新手", WARN, "tag_novice"),
        (f.low_tier_monster, "低级炸鱼怪", WARN, "tag_monster"),
        (f.afk_bot, "脚本", WARN, "tag_script"),
        // never on the user himself (2026-12-17, "不给自己标")
        (is_weak(m, p), "团队短板", WARN, "tag_worse"),
        (f.division_carried && alone, "车队组件", THEM, "tag_carried"),
    ]
    .into_iter()
    .filter(|t| t.0)
    .map(|(_, text, color, tip)| (text, color, tip))
    .collect()
}

#[cfg(test)]
pub(super) fn tags_in(m: &Model, p: &Player) -> Vec<&'static str> {
    tags(m, p, false, alone(m, p)).into_iter().map(|t| t.0).collect()
}

/// Who keeps both lines in the 自定义 roster: the user, anyone with a mark after his ship, anyone whose pull is in a
/// dark band (±4 and more), anyone the user has noted (玩家备注).
fn key(m: &Model, p: &Player, core: bool, noted: bool) -> bool {
    p.is_self || noted || !tags(m, p, core, alone(m, p)).is_empty() || pull(m, p).is_some_and(|x| x.abs() >= PULL[1].abs())
}

/// One player on two lines: tier, ship and marks over his name; the picked figures; the centre figure. The enemy's half
/// is mirrored, the figures are not. In the 自定义 roster a player who is not `key` gets one line: tier, ship, name and
/// the centre figure. `chip`: divisions apart, his division's number, colour and kind. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn seat(pen: &mut Pen, m: &Model, v: &View, note: Option<&Note>, p: &Player, i: usize, c: Column, core: bool, chip: Option<(usize, Color, Option<&'static str>)>, top: f32) -> f32 {
    let did = did(m, p);
    let dead = matches!(weight(m, p), Some(None)) || did.is_some_and(|d| d.sunk.is_some());
    let or_dead = |color| if dead { DEAD } else { color };
    let short = !v.prefs.ape && !key(m, p, core, note.is_some());
    let h = if short { SHORT } else { ROW };
    let cell = Rect::new(c.x, top, c.w, h);
    if v.hover == Some(Hit::Player(c.enemy, i)) || v.open == Some((c.enemy, i)) {
        pen.fill(cell.x, cell.y, cell.w, cell.h, 5.0, HOVER);
    } else if p.is_self {
        pen.fill(cell.x, cell.y, cell.w, cell.h, 6.0, ME);
        pen.item(Kind::Border { rect: cell, radius: 6.0, color: Color { a: 0.45, ..US }, width: 1.5 });
    }
    pen.hit(cell, Hit::Player(c.enemy, i));
    pen.tip(cell, "roster");
    let y = top + if short { 3.0 } else { 5.0 };
    let (one, two) = (y + base(20.0, 15.0), y + 20.0 + base(17.0, 13.0));

    // tier, ship and name one block on the pale of his pull, the tier and the name in its dark (A 主次, user
    // 2026-12-17: "前面需要整体染色"; "染色块淡点"; "色块不加框线")
    let reach = if short { c.w - 6.0 - c.middle() - 6.0 } else { c.names() };
    let pull_band = pull(m, p).map(|pl| level(Some(pl), &PULL).unwrap_or(3));
    let dark = |l: usize| or_dead(Color::hex(PULL_T[l], 1.0));
    if let Some(l) = pull_band {
        let r = Rect::new(if c.mirror { c.place(reach) } else { c.place(2.0) }, top + 3.0, reach - 2.0, h - 6.0);
        pen.fill(r.x, r.y, r.w, r.h, 6.0, Color { a: if dead { 0.75 } else { 1.0 }, ..pale(PULL_COLORS[l]) });
    }
    let tier = roman(p.ship.tier);
    let tier_ink = pull_band.map_or((12.0, 600, or_dead(TIER)), |l| (13.0, 700, dark(l)));
    pen.text(tier, c.place(6.0 + TIER_W / 2.0), top + (h - 20.0) / 2.0 + base(20.0, tier_ink.0), Align::Center, tier_ink);
    if pull_band.is_some() {
        pen.tip(Rect::new(if c.mirror { c.place(6.0 + TIER_W) } else { c.place(6.0) }, top, TIER_W, h), "pull");
    }

    // 海猴式: the division's number on a badge at the block's outer top corner, in a colour of its own, off the pull
    // scale (user, 2026-12-17: "船名旁边的染颜色的组队标识（带数字区分哪一队）"; "车队标记单独的底色画上去")
    if let Some((n, _, _)) = chip {
        let r = Rect::new(if c.mirror { c.x + c.w - 13.0 } else { c.x - 4.0 }, top - 1.0, 17.0, 17.0);
        pen.fill(r.x - 2.0, r.y - 2.0, r.w + 4.0, r.h + 4.0, 6.0, WHITE);
        pen.fill(r.x, r.y, r.w, r.h, 4.0, Color::hex(DIVC[(n - 1) % DIVC.len()], if dead { 0.4 } else { 1.0 }));
        pen.text(&n.to_string(), r.x + r.w / 2.0, r.y + base(17.0, 11.0), Align::Center, (11.0, 700, WHITE));
        pen.tip(r, "division_chip");
    }
    // the ship and its marks, then the player
    // one line has the figures' room too: the ship, then his name after it
    let names = reach - (6.0 + TIER_W + 6.0);
    let chip_w = |pen: &Pen, t: &str| pen.width(t, (11.0, 600, INK)) + 6.0;
    let ink = (15.0, if p.is_self { 700 } else { 400 }, or_dead(INK));
    // the ship keeps three characters; marks that do not fit beside it go after his name on line two, which is cut
    // for them down to 30, about four letters (user, 2026-12-16: "放不下就写到id那里，省略部分id，展开位置大就能显示全了"); what still
    // does not fit is left to the opened player. A one-line row has no marks: a marked player is key.
    let keep = pen.width(p.ship_name(pen.zh), ink).min(45.0);
    let (mut marked, mut moved) = (0.0, 0.0);
    let (mut marks, mut later) = (Vec::new(), Vec::new());
    let mut all = tags(m, p, core, alone(m, p));
    // 海猴式 has no line naming the division: its kind goes with the marks, but for a plain one
    if !short && let Some((_, color, Some(kind @ ("大佬车" | "玩具车")))) = chip {
        all.push((kind, color, "division"));
    }
    for m in all {
        let w = chip_w(pen, m.0) + 5.0;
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
    // a mark `at` from the outer edge, its top at `ty`, solid in its colour with white text so it stands off the pale
    // block (user, 2026-12-17: "标签单独加色块"); returns where the next one goes
    let put = |pen: &mut Pen, at: f32, ty: f32, (text, color, tip): (&'static str, Color, &'static str)| {
        let w = chip_w(pen, text);
        let r = Rect::new(if c.mirror { c.place(at + w) } else { c.place(at) }, ty, w, 15.0);
        pen.fill(r.x, r.y, r.w, r.h, 3.0, or_dead(if text == "核心" { INK } else { color }));
        pen.text(text, r.x + r.w / 2.0, r.y + base(15.0, 11.0), Align::Center, (11.0, 600, WHITE));
        pen.tip(r, tip);
        at + w + 5.0
    };
    let mut at = from + pen.width(&ship, ink) + 5.0;
    for m in marks {
        at = put(pen, at, y + 2.5, m);
    }
    let name = p.shown_name();
    let name_ink = pull_band.map_or((13.0, 400, or_dead(MUTE)), |l| (13.0, 600, dark(l)));
    if short {
        let shipped = pen.width(&ship, ink) + 8.0;
        pen.cut(&name, c.place(from + shipped), one, names - shipped, c.outer(), name_ink);
    } else {
        let named = pen.cut(&name, c.place(from), two, names - moved, c.outer(), name_ink);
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
            // a hidden profile the local table has seen: what it saw, where his figures would be
            (None, _) if p.seen_text(true).is_some_and(|t| !t.starts_with('约')) => {
                let text = p.seen_text(true).unwrap_or_default();
                let ink = (13.0, 400, or_dead(MUTE));
                let tw = pen.ell(&text, right(2), one, GRID.iter().sum::<f32>(), Align::Right, ink);
                pen.tip(Rect::new(right(2) - tw, y, tw, 20.0), "seen");
            }
            // the heads say 本船 / 联赛: random numbers under them would read as ranked ones
            (_, _) if c.ranked => {
                for k in 0..3 {
                    dash(pen, k, one, 14.0);
                    dash(pen, k, two, 13.0);
                }
            }
            // the picked figures, three over three (A 主次, user 2026-12-17: "用A"): line one 14/600 in ink or its level,
            // line two 12 in grey, coloured only at the ends of the scale, so the eye reads line one first
            _ => {
                for (k, f) in v.prefs.shown(c.live).iter().enumerate().filter_map(|(k, f)| Some((k, (*f)?))) {
                    let first = k < 3;
                    let (line, size) = if first { (one, 14.0) } else { (two, 12.0) };
                    let Some((text, tone)) = figure(m, p, f) else {
                        dash(pen, k % 3, line, size);
                        continue;
                    };
                    let band = |b: Option<u8>| b.map(|b| Color::hex(*BT.get(usize::from(b)).unwrap_or(&BT[6]), 1.0));
                    let (color, end) = match tone {
                        Hue::Level(l) => (l.map(|l| Color::hex(LT[l], 1.0)), matches!(l, Some(0 | 7))),
                        Hue::Few => (Some(Color::hex(LT[0], 1.0)), true),
                        Hue::Plain => (None, false),
                        Hue::Band(b) => (band(b), matches!(b, Some(0) | Some(6..))),
                        Hue::Pull(l) => (Some(Color::hex(PULL_T[l], 1.0)), matches!(l, 0 | 7)),
                    };
                    let ink = match color {
                        Some(color) if first || end => (size, if matches!(tone, Hue::Few) { 700 } else { 600 }, or_dead(color)),
                        _ if first => (size, 600, or_dead(INK)),
                        _ => (size, 500, or_dead(LABEL)),
                    };
                    let room = GRID[k % 3];
                    let ink = if pen.width(&text, ink) > room { (12.0_f32.min(ink.0), ink.1, ink.2) } else { ink };
                    pen.ell(&text, right(k % 3), line, room, Align::Right, ink);
                }
            }
        }
    }

    // the centre figure: his score, or once the battle runs his damage over it
    let w = c.middle();
    let (mx, malign) = if c.mirror { (c.x + 6.0, Align::Left) } else { (c.x + c.w - 6.0, Align::Right) };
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
        // a block of one width in the band's colour, the score centred under it (prototype A, user 2026-12-17: "用 A 色块")
        Some(d) => {
            let ph = if short { 20.0 } else { 22.0 };
            let at = Rect::new(if c.mirror { mx } else { mx - w }, if short { top + (h - ph) / 2.0 } else { y }, w, ph);
            let line = at.y + base(ph, 15.0);
            let middle = at.x + w / 2.0;
            if d.blame.is_some() {
                pen.fill(at.x, at.y, w, ph, 4.0, if dead { SUNK } else { THEM });
                pen.text("战犯", middle, line, Align::Center, (15.0, 600, WHITE));
                pen.tip(at, "blame");
            } else if let Some(est) = est_for(m, p, Some(d)) {
                let text = block_est(est);
                pen.fill(at.x, at.y, w, ph, 4.0, if dead { SUNK } else { DIVIDER });
                pen.text(&text, middle, line, Align::Center, (15.0, 600, if dead { WHITE } else { INK }));
                pen.tip(at, "due_est");
            } else {
                let text = block_wan(d);
                // [our, their] players' damage is short by what their victims lost without a name on it
                let faint = !d.exact && m.named.get(usize::from(c.enemy)).copied().flatten().is_some_and(|n| n < FAINT);
                match d.band.filter(|_| !dead) {
                    Some(b) if (b as usize) <= BANDS.len() => pill(pen, &text, b, faint, at, line),
                    // sunk, or no yardstick for him yet: grey
                    _ => {
                        pen.fill(at.x, at.y, w, ph, 4.0, if dead { SUNK } else { DIVIDER });
                        pen.text(&text, middle, line, Align::Center, (15.0, 600, if dead { WHITE } else { SOFT }));
                    }
                }
                pen.tip(at, "due");
            }
            // a size up from 11, and in its colour when he is sunk too: the score still says who he was
            if let Some((text, (_, _, color))) = score.as_ref().filter(|_| !short) {
                pen.text(text, middle, y + ph + 1.0 + base(14.0, 12.0), Align::Center, (12.0, 600, *color));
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
                    pen.tip(Rect::new(if c.mirror { mx } else { mx - tw }, y, tw, h - 10.0), "seen");
                }
            }
            None => pen.spin(if c.mirror { mx } else { mx - 13.0 }, alone),
        },
    }
    if let Some(n) = note {
        // 小本本's sticker on the tier's outer top corner, moved inwards past a 海猴式 division chip
        let inward = if chip.is_some() { 14.0 } else { 0.0 };
        let slot = Rect::new(if c.mirror { c.place(6.0 + TIER_W) - inward } else { c.place(6.0) + inward }, y + 1.0, TIER_W, 18.0);
        sticker(pen, n, slot, c.mirror);
    }
    top + h
}

struct DetailCell {
    name: String,
    value: Option<String>,
    color: Color,
    tip: &'static str,
    inflated: bool,
}

struct DetailSection {
    title: &'static str,
    cells: Vec<DetailCell>,
}

fn mode_wr_cell(name: String, battles: f64, wr: Option<f64>, tip: &'static str) -> DetailCell {
    let (value, color) = match wr.filter(|_| battles > 0.0) {
        Some(w) => (
            format!("{:.0}% ({})", w, battles.round() as u64),
            if battles < SHIP_MIN_BATTLES { LABEL } else { lt(level(Some(w), &WIN)) },
        ),
        None => ("–".into(), MUTE),
    };
    DetailCell { name, value: Some(value), color, tip, inflated: false }
}

fn career_mode_cell(name: &'static str, battles: Option<f64>, wr: Option<f64>) -> DetailCell {
    let b = battles.unwrap_or(0.0);
    let (value, color) = match wr.filter(|_| b > 0.0) {
        Some(w) => (pct(Some(w), 1), if b < SHIP_MIN_BATTLES { LABEL } else { lt(level(Some(w), &WIN)) }),
        None => ("–".into(), MUTE),
    };
    DetailCell { name: name.into(), value: Some(value), color, tip: "detail_account", inflated: false }
}

fn recent_mode_row(
    cells: &mut Vec<DetailCell>,
    label: String,
    mode: &crate::battle::RecentMode,
    tip: &'static str,
    with_xp: bool,
    with_dmg: bool,
) {
    let color = if mode.battles < SHIP_MIN_BATTLES { LABEL } else { lt(level(Some(mode.win_rate), &WIN)) };
    cells.push(DetailCell {
        name: label.clone(),
        value: Some(format!("{} ({})", pct(Some(mode.win_rate), 1), int(Some(mode.battles)))),
        color,
        tip,
        inflated: false,
    });
    if with_xp && mode.avg_xp.is_some() {
        cells.push(DetailCell {
            name: format!("{label}经验"),
            value: Some(int(mode.avg_xp)),
            color: INK,
            tip,
            inflated: false,
        });
    }
    if with_dmg && mode.avg_damage.is_some() {
        cells.push(DetailCell {
            name: format!("{label}场均"),
            value: Some(wan(mode.avg_damage)),
            color: INK,
            tip,
            inflated: false,
        });
    }
}

fn tone(m: &Model, p: &Player, name: &str) -> Color {
    let (o, s) = (p.overall.as_ref(), p.ship_stats.as_ref());
    let enough = s.filter(|s| s.battles >= SHIP_MIN_BATTLES);
    match name {
        "本局伤害" | "表现" => did(m, p).and_then(|d| d.band).and_then(|b| BT.get(usize::from(b)).or(BT.last())).map_or(INK, |&h| Color::hex(h, 1.0)),
        "本船场次" if s.map_or(0.0, |s| s.battles) < SHIP_MIN_BATTLES => Color::hex(LT[0], 1.0),
        "本船胜率" if enough.is_some() => lt(level(enough.and_then(|s| s.win_rate), &WIN)),
        "本船场均" if enough.is_some() => lt(level(enough.and_then(|s| s.raw_ratio()), &DMG)),
        "总胜率" => lt(level(o.map(|o| o.win_rate), &WIN)),
        "单排胜率" => lt(level(o.and_then(|o| o.solo_win_rate), &WIN)),
        "PR" => lt(level(o.and_then(|o| o.pr), &PR)),
        "近7天胜率" => lt(level(p.recent.as_ref().map(|r| r.win_rate), &WIN)),
        "加权胜率" => lt(level(p.ranked.as_ref().and_then(|r| r.eq.and_then(|e| e.ship_win_rate).or(r.ship.map(|s| s.win_rate))), &WIN)),
        "折算胜率" => lt(level(p.ranked.as_ref().and_then(|r| r.eq?.win_rate), &WIN)),
        "折算PR" => lt(level(p.ranked.as_ref().and_then(|r| r.eq?.pr), &PR)),
        _ => INK,
    }
}

fn build_sections(m: &Model, b: &Battle, p: &Player, prefs: Prefs) -> Vec<DetailSection> {
    let mut sections = Vec::new();
    let plain = |name: &str, value: String, tip: &'static str| DetailCell {
        name: name.into(),
        value: Some(value),
        color: INK,
        tip,
        inflated: false,
    };

    // 1. 本局 (when live/ended)
    let mut battle_cells = Vec::new();
    if let Some(w) = weight(m, p) {
        let hp = |w: &ShipWeight| if w.seen { pct(Some(w.hp * 100.0), 0) } else { "未点亮".into() };
        battle_cells.push(plain("剩余血量", w.map_or("已沉".into(), hp), "detail_battle"));
    }
    if let Some(d) = did(m, p) {
        let band_color = d.band.and_then(|b| BT.get(usize::from(b)).or(BT.last())).map_or(INK, |&h| Color::hex(h, 1.0));
        battle_cells.push(DetailCell { name: "本局伤害".into(), value: Some(dealt(d)), color: band_color, tip: "detail_battle", inflated: false });
        if let Some(est) = est_for(m, p, Some(d)) {
            battle_cells.push(plain("实时估算", wan(Some(f64::from(est))), "due_est"));
        }
        if d.due.is_some() {
            battle_cells.push(plain(if p.status == "hidden" { "按同船平均" } else { "按他平时" }, wan(d.due), "due"));
        }
        if d.xp.is_some() {
            battle_cells.push(plain("本局经验", int(d.xp), "detail_battle"));
        }
        if d.due_xp.is_some() {
            battle_cells.push(plain("应得经验", int(d.due_xp), "due"));
        }
        if d.spot.is_some() {
            battle_cells.push(plain("点亮伤害", wan(d.spot), "detail_battle"));
        }
        if let Some(r) = d.ratio {
            battle_cells.push(DetailCell { name: "表现".into(), value: Some(pct(Some(r * 100.0), 0)), color: band_color, tip: "due", inflated: false });
        }
        if let Some(sec) = d.sunk {
            battle_cells.push(plain("沉没时间", mmss(sec), "detail_battle"));
        }
        if let Some((sec, damage)) = d.blame {
            battle_cells.push(plain("同水平沉于", mmss(sec.round()), "detail_battle"));
            match d.usual_xp {
                Some(_) => battle_cells.push(plain("同期沉没经验", int(d.usual_xp), "detail_battle")),
                None => battle_cells.push(plain("同水平伤害", wan(Some(damage)), "detail_battle")),
            }
        }
    }
    if !battle_cells.is_empty() {
        sections.push(DetailSection { title: "本局", cells: battle_cells });
    }

    // 2. 本船 (shown when career overall or ranked ship stats are available)
    if p.overall.is_some() || (b.mode == "ranked" && p.ranked.as_ref().and_then(|r| r.ship).is_some()) {
        let mut ship_cells = Vec::new();
        if p.overall.is_some() {
            let s = p.ship_stats.as_ref();
            ship_cells.push(DetailCell {
                name: "本船场次".into(),
                value: Some(int(Some(s.map_or(0.0, |s| s.battles)))),
                color: tone(m, p, "本船场次"),
                tip: "detail_ship",
                inflated: false,
            });
            ship_cells.push(DetailCell {
                name: "本船胜率".into(),
                value: Some(pct(s.and_then(|s| s.win_rate), 1)),
                color: tone(m, p, "本船胜率"),
                tip: "detail_ship",
                inflated: false,
            });
            ship_cells.push(DetailCell {
                name: "本船场均".into(),
                value: Some(wan(s.and_then(|s| s.avg_damage))),
                color: tone(m, p, "本船场均"),
                tip: "detail_ship",
                inflated: false,
            });
        }
        if b.mode == "ranked"
            && let Some(r) = &p.ranked
            && let Some(rs) = r.ship
        {
            ship_cells.push(plain("本船排位", int(Some(rs.rank_battles)), "ranked_row"));
            ship_cells.push(DetailCell { name: "加权胜率".into(), value: Some(pct(r.eq.and_then(|e| e.ship_win_rate).or(Some(rs.win_rate)), 1)), color: tone(m, p, "加权胜率"), tip: "ranked_row", inflated: false });
            ship_cells.push(plain("加权场均", wan(Some(rs.damage)), "ranked_row"));
        }
        if p.overall.is_some() {
            if let Some(sm) = &p.ship_modes {
                for (label, c) in [("本船单排", &sm.solo), ("本船双排", &sm.div2), ("本船三排", &sm.div3)] {
                    ship_cells.push(mode_wr_cell(label.into(), c.battles, (c.battles > 0.0).then(|| c.wins * 100.0 / c.battles), "detail_ship"));
                }
            } else if p.waits("ship_modes") {
                for label in ["本船单排", "本船双排", "本船三排"] {
                    ship_cells.push(DetailCell { name: label.into(), value: None, color: INK, tip: "detail_ship", inflated: false });
                }
            } else {
                for label in ["本船单排", "本船双排", "本船三排"] {
                    ship_cells.push(DetailCell { name: label.into(), value: Some("–".into()), color: MUTE, tip: "detail_ship", inflated: false });
                }
            }
            if prefs.yuyuko
                && let Some((days, rs)) = p.recent.as_ref().and_then(|r| r.ships.get(&p.ship.id).map(|rs| (r.days, rs)))
            {
                let wr_color = if rs.battles < SHIP_MIN_BATTLES { LABEL } else { lt(level(Some(rs.win_rate), &WIN)) };
                ship_cells.push(plain(&format!("近{days}天本船场次"), int(Some(rs.battles)), "detail_ship"));
                ship_cells.push(DetailCell { name: format!("近{days}天本船胜率"), value: Some(pct(Some(rs.win_rate), 1)), color: wr_color, tip: "detail_ship", inflated: false });
                ship_cells.push(plain(&format!("近{days}天本船场均"), wan(Some(rs.avg_damage)), "detail_ship"));
            }
        }
        sections.push(DetailSection { title: "本船", cells: ship_cells });
    }

    // 3. 近期表现 (近 7 天 & 近 30 天并列，不足满天按实际跨度标「近N天」)
    if prefs.yuyuko && (p.overall.is_some() || p.ranked.is_some()) {
        let mut recent_cells = Vec::new();
        match &p.recent {
            None if m.past.is_some() => {}
            None => {
                recent_cells.push(DetailCell {
                    name: "近7天".into(),
                    value: (!p.waits("seven")).then(|| "无数据".to_string()),
                    color: MUTE,
                    tip: "detail_recent",
                    inflated: false,
                });
            }
            Some(r) => {
                let week_win = r.week.clone().or_else(|| {
                    (r.battles > 0.0 || r.solo.is_some() || r.rank.is_some()).then(|| crate::battle::RecentWindow {
                        days: r.days,
                        pvp: crate::battle::RecentMode { battles: r.battles, win_rate: r.win_rate, avg_damage: Some(r.avg_damage), avg_xp: None },
                        pr: r.pr,
                        solo: r.solo.clone(),
                        rank: r.rank.clone(),
                        ..Default::default()
                    })
                });
                let month_win = r.month.clone().filter(|mw| {
                    week_win.as_ref().is_none_or(|ww| {
                        ww.days != mw.days
                            || ww.pvp.battles != mw.pvp.battles
                            || ww.solo.as_ref().map(|s| s.battles) != mw.solo.as_ref().map(|s| s.battles)
                            || ww.rank.as_ref().map(|rk| rk.battles) != mw.rank.as_ref().map(|rk| rk.battles)
                            || ww.club.as_ref().map(|cl| cl.battles) != mw.club.as_ref().map(|cl| cl.battles)
                    })
                });
                let pick_solo = [month_win.as_ref(), week_win.as_ref()]
                    .into_iter()
                    .flatten()
                    .find_map(|w| w.solo.as_ref().filter(|s| s.battles > 0.0).map(|s| (w.days, s)));
                match b.mode.as_str() {
                    "ranked" => {
                        for w in [week_win.as_ref(), month_win.as_ref()].into_iter().flatten() {
                            if let Some(rk) = &w.rank {
                                recent_mode_row(&mut recent_cells, format!("近{}天排位", w.days), rk, "detail_recent", true, true);
                            }
                        }
                        if let Some((d, solo)) = pick_solo {
                            recent_mode_row(&mut recent_cells, format!("近{d}天单野"), solo, "detail_recent", false, true);
                        }
                    }
                    "clan" => {
                        if let Some((d, cl)) = [month_win.as_ref(), week_win.as_ref()]
                            .into_iter()
                            .flatten()
                            .find_map(|w| w.club.as_ref().filter(|c| c.battles > 0.0).map(|c| (w.days, c)))
                        {
                            recent_mode_row(&mut recent_cells, format!("近{d}天军团"), cl, "detail_recent", false, false);
                        }
                        if let Some((d, solo)) = pick_solo {
                            recent_mode_row(&mut recent_cells, format!("近{d}天单野"), solo, "detail_recent", false, true);
                        }
                    }
                    _ => {
                        for w in [week_win.as_ref(), month_win.as_ref()].into_iter().flatten() {
                            if w.pvp.battles > 0.0 {
                                let d = w.days;
                                let wr_color = if w.pvp.battles < SHIP_MIN_BATTLES { LABEL } else { lt(level(Some(w.pvp.win_rate), &WIN)) };
                                recent_cells.push(plain(&format!("近{d}天场次"), int(Some(w.pvp.battles)), "detail_recent"));
                                recent_cells.push(DetailCell { name: format!("近{d}天胜率"), value: Some(pct(Some(w.pvp.win_rate), 1)), color: wr_color, tip: "detail_recent", inflated: false });
                                recent_cells.push(plain(&format!("近{d}天场均"), wan(w.pvp.avg_damage), "detail_recent"));
                                if w.pr.is_some() {
                                    recent_cells.push(DetailCell { name: format!("近{d}天PR"), value: Some(int(w.pr)), color: lt(level(w.pr, &PR)), tip: "detail_recent", inflated: false });
                                }
                            }
                            if let Some(solo) = w.solo.as_ref().filter(|s| s.battles > 0.0) {
                                recent_mode_row(&mut recent_cells, format!("近{}天单排", w.days), solo, "detail_recent", false, true);
                            }
                        }
                    }
                }
                if recent_cells.is_empty() {
                    recent_cells.push(DetailCell { name: "近7天".into(), value: Some("无数据".into()), color: MUTE, tip: "detail_recent", inflated: false });
                }
            }
        }
        if !recent_cells.is_empty() {
            sections.push(DetailSection { title: "近期表现", cells: recent_cells });
        }
    }

    // 4. 账号生涯 (still shown for Ranked-only accounts even when p.overall is None)
    if p.overall.is_some() || p.ranked.is_some() {
        let mut acct_cells = Vec::new();
        if let Some(o) = &p.overall {
            acct_cells.push(plain("总场次", int(Some(o.battles)), "detail_account"));
            acct_cells.push(DetailCell { name: "总胜率".into(), value: Some(pct(Some(o.win_rate), 1)), color: tone(m, p, "总胜率"), tip: "detail_account", inflated: p.flags.low_tier_monster });
            acct_cells.push(plain("平均经验", int(o.avg_xp), "detail_account"));
            acct_cells.push(DetailCell { name: "PR".into(), value: Some(int(o.pr)), color: tone(m, p, "PR"), tip: "detail_account", inflated: p.flags.low_tier_monster });
            acct_cells.push(career_mode_cell("单排胜率", Some(o.solo_battles), o.solo_win_rate));
            acct_cells.push(career_mode_cell("双排胜率", o.div2_battles, o.div2_win_rate));
            acct_cells.push(career_mode_cell("三排胜率", o.div3_battles, o.div3_win_rate));
            if prefs.karma {
                acct_cells.push(DetailCell {
                    name: "人品".into(),
                    value: p.karma.map(|k| k.to_string()).or_else(|| (!p.waits("extras")).then(|| "–".to_string())),
                    color: INK,
                    tip: "detail_karma",
                    inflated: false,
                });
            }
        }
        if let Some(r) = &p.ranked {
            let eq = r.eq.unwrap_or_default();
            if r.eq.is_some() {
                acct_cells.push(DetailCell { name: "折算胜率".into(), value: Some(pct(eq.win_rate, 1)), color: tone(m, p, "折算胜率"), tip: "ranked_row", inflated: false });
                acct_cells.push(DetailCell { name: "折算PR".into(), value: Some(int(eq.pr)), color: tone(m, p, "折算PR"), tip: "ranked_row", inflated: false });
                acct_cells.push(plain("折算裸经验", int(eq.xp), "ranked_row"));
            }
            if let Some(l) = r.league {
                acct_cells.push(plain("最高联赛", league_name(l.league).into(), "ranked_row"));
                acct_cells.push(plain("联赛场次", int(Some(l.battles)), "ranked_row"));
                acct_cells.push(plain("联赛胜率", pct(Some(l.wins * 100.0 / l.battles.max(1.0)), 1), "ranked_row"));
            }
            acct_cells.push(plain("排位场次", int(Some(r.rank.battles)), "ranked_row"));
            acct_cells.push(plain("排位胜率", pct(r.rank.win_rate(), 1), "ranked_row"));
            acct_cells.push(plain("排位场均", wan(r.rank.avg(r.rank.damage)), "ranked_row"));
            acct_cells.push(plain("排位裸经验", int(r.rank.avg(r.rank.xp)), "ranked_row"));
            acct_cells.push(plain("单野场次", int(Some(r.solo.battles)), "ranked_row"));
            acct_cells.push(plain("单野胜率", pct(r.solo.win_rate(), 1), "ranked_row"));
            acct_cells.push(plain("单野场均", wan(r.solo.avg(r.solo.damage)), "ranked_row"));
            acct_cells.push(plain("单野裸经验", int(r.solo.avg(r.solo.xp)), "ranked_row"));
        }
        sections.push(DetailSection { title: "账号生涯", cells: acct_cells });
    }
    sections
}

/// The opened player under his row, across his team's half, in 5 grouped blocks. Returns the bottom.
#[allow(clippy::too_many_arguments)]
fn detail(pen: &mut Pen, m: &Model, b: &Battle, p: &Player, v: &View, notes: Option<&Notes>, left: f32, width: f32, top: f32) -> f32 {
    let prefs = v.prefs;
    let sections = build_sections(m, b, p, prefs);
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
    let sec_h: f32 = sections.iter().enumerate().map(|(idx, s)| {
        (if idx > 0 { 6.0 } else { 0.0 }) + 18.0 + s.cells.len().div_ceil(per) as f32 * 44.0
    }).sum();
    let height = 16.0 + 28.0 + if why.is_some() { 26.0 } else { 0.0 } + sec_h + if seasons.is_empty() { 0.0 } else { 6.0 + 22.0 * (seasons.len() + 1) as f32 };
    // 5. 小本本 under all of it, for anyone with an account
    let noting = notes.zip(p.account_id.as_deref());
    let (figures, height) = (height, height + noting.map_or(0.0, |(n, a)| 12.0 + notebook::panel_height(pen, n, a, width - 24.0, v.note_all)));
    pen.fill(left, top, width, height, 5.0, HOVER);
    if let Some((notes, account)) = noting {
        let y = top + figures - 10.0 + 12.0;
        pen.fill(left + 12.0, y - 6.0, width - 24.0, 1.0, 0.0, DIVIDER);
        notebook::panel(pen, v, notes, account, left + 12.0, y, width - 24.0);
    }
    let (x, mut y) = (left + 12.0, top + 10.0);
    let marks: Vec<_> = tags(m, p, false, alone(m, p)).into_iter().map(|(text, color, tip)| (text, (15.0, 600, color), tip)).collect();
    let room = marks.iter().map(|&(text, ink, _)| 8.0 + pen.width(text, ink)).sum::<f32>();
    let mut at = x + pen.cut(&p.shown_name(), x, y + base(24.0, 16.0), width - 24.0 - room, Align::Left, (16.0, 600, INK));
    for (text, ink, tip) in marks {
        at += 8.0;
        let w = pen.width(text, ink);
        pen.text(text, at, y + base(24.0, 16.0), Align::Left, ink);
        pen.tip(Rect::new(at, y, w, 24.0), tip);
        at += w;
    }
    y += 28.0;
    if let Some(why) = why {
        let w = pen.ell(&why, x, y + base(22.0, 15.0), width - 24.0, Align::Left, (15.0, 400, MUTE));
        if seen_tip {
            pen.tip(Rect::new(x, y, w, 22.0), "seen");
        }
        y += 26.0;
    }
    let col = (width - 12.0) / per as f32;
    for (idx, sec) in sections.iter().enumerate() {
        if idx > 0 {
            y += 3.0;
            pen.fill(x, y, width - 24.0, 1.0, 0.0, DIVIDER);
            y += 2.0;
        }
        pen.text(sec.title, x, y + base(18.0, 12.5), Align::Left, (12.5, 700, SOFT));
        y += 18.0;
        for (i, cell) in sec.cells.iter().enumerate() {
            let (cx, cy) = (x + col * (i % per) as f32, y + 44.0 * (i / per) as f32);
            pen.text(&cell.name, cx, cy + base(18.5, 14.0), Align::Left, (14.0, 400, MUTE));
            let tip = match cell.name.as_str() {
                "剩余血量" | "本局伤害" | "本局经验" | "点亮伤害" | "沉没时间" | "同水平沉于" | "同水平伤害" | "同期沉没经验" => "detail_battle",
                "按他平时" | "按同船平均" | "应得经验" | "表现" => "due",
                "人品" => "detail_karma",
                _ => cell.tip,
            };
            pen.tip(Rect::new(cx - 6.0, cy - 2.0, col, 44.0), tip);
            match &cell.value {
                Some(value) => pen.text(value, cx, cy + 18.5 + base(23.5, 17.0), Align::Left, (17.0, 600, cell.color)),
                None => pen.spin(cx, cy + 18.5 + base(23.5, 17.0)),
            }
            if cell.inflated && let Some(value) = &cell.value {
                let (at, ink) = (cx + pen.width(value, (17.0, 600, INK)) + 3.0, (14.0, 400, WARN));
                let w = pen.width("(虚高)", ink);
                if at + w <= cx + col - 6.0 {
                    pen.text("(虚高)", at, cy + 18.5 + base(23.5, 14.0), Align::Left, ink);
                    pen.tip(Rect::new(at, cy + 18.5, w, 23.5), "inflated");
                }
            }
        }
        y += 44.0 * sec.cells.len().div_ceil(per) as f32;
    }
    // the seasons, newest first, one line each across the width
    if !seasons.is_empty() {
        y += 6.0;
        pen.text("历届排位", x, y + base(22.0, 14.0), Align::Left, (14.0, 400, MUTE));
        pen.tip(Rect::new(x, y, width - 24.0, 22.0 * (seasons.len() + 1) as f32), "ranked_seasons");
        for line in &seasons {
            y += 22.0;
            pen.ell(line, x, y + base(22.0, 15.0), width - 24.0, Align::Left, (15.0, 400, INK));
        }
    }
    top + height
}

fn note_of<'a>(notes: Option<&'a Notes>, p: &Player) -> Option<&'a Note> {
    notes?.get(p.account_id.as_deref()?)
}

/// 小本本's sticker: his first tag (and how many more), or 本本 n for lines alone, on the outer top corner of the tier
/// slot, floating over the edge of the row and outside its layout (user, 2026-12-17: "默认挂在等级两侧上浮动，不需要遵循框架").
/// Its tip has his tags and newest three lines.
/// shortcut: the tip goes through `lang::t` as every tip does, so outside Chinese a note can lose a phrase to the
/// table; give `Words` a kind that is drawn as it is if that is seen.
fn sticker(pen: &mut Pen, n: &Note, slot: Rect, enemy: bool) {
    let mut text = n.tags.first().map_or_else(|| format!("{} {}", crate::lang::t("本本"), n.lines.len()), |t| notebook::tag_text(t));
    if n.tags.len() > 1 {
        text += &format!("+{}", n.tags.len() - 1);
    }
    let ink = (10.0, 700, WHITE);
    let (w, h) = (pen.wide(&text, ink) + 8.0, 14.0);
    let r = Rect::new(if enemy { slot.right() + 3.0 - w } else { slot.x - 3.0 }, slot.y - 11.0, w, h);
    pen.fill(r.x, r.y, r.w, r.h, 3.0, NOTE);
    pen.put(&text, r.x + w / 2.0, r.y + base(h, 10.0), Align::Center, ink);
    let tags: Vec<String> = n.tags.iter().map(|t| notebook::tag_text(t)).collect();
    let lines = n.lines.iter().take(3).map(|l| format!("{} {}", &crate::recent::local_date(l.at)[5..], l.text));
    let said = [tags.join("、")].into_iter().chain(lines).filter(|s| !s.is_empty()).collect::<Vec<_>>().join("；");
    pen.say(r, "note", Words::Text(said), false, 0.0);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_dark_of_each_pull_reads_on_its_pale_block() {
        let lum = |c: Color| {
            let f = |v: f32| if v <= 0.03928 { v / 12.92 } else { ((v + 0.055) / 1.055).powf(2.4) };
            0.2126 * f(c.r) + 0.7152 * f(c.g) + 0.0722 * f(c.b)
        };
        for (&ground, &text) in PULL_COLORS.iter().zip(&PULL_T) {
            let (a, b) = (lum(pale(ground)), lum(Color::hex(text, 1.0)));
            let ratio = (a.max(b) + 0.05) / (a.min(b) + 0.05);
            assert!(ratio >= 4.5, "{text:06x} on the pale of {ground:06x}: {ratio:.2}");
        }
    }

    struct LangReset(Lang);
    impl Drop for LangReset {
        fn drop(&mut self) {
            crate::lang::set(self.0);
        }
    }

    #[test]
    fn block_est_uses_k_for_en_and_ja_and_w_for_zh_and_tw() {
        let _guard = LangReset(crate::lang::now());
        for (lang, cases) in [
            (Lang::Ja, [(32_000, "~32k"), (123_400, "~123k"), (300_000, "~300k")]),
            (Lang::En, [(32_000, "~32k"), (123_400, "~123k"), (300_000, "~300k")]),
            (Lang::Zh, [(32_000, "估3.2w"), (123_400, "估12.3w"), (300_000, "估30.0w")]),
            (Lang::Tw, [(32_000, "估3.2w"), (123_400, "估12.3w"), (300_000, "估30.0w")]),
        ] {
            crate::lang::set(lang);
            for (est, want) in cases {
                assert_eq!(block_est(est), want, "{lang:?} est={est}");
            }
        }
    }

    #[test]
    fn fig_dealt_d19_estimate_is_compact_and_fits_grid_column() {
        let _guard = LangReset(crate::lang::now());
        let mut b = super::super::tests::fixture();
        b.enemies.players[0].account_id = Some("200".into());
        let mut m = Model { battle: Some(b), ..Default::default() };
        super::super::tests::play(&mut m);
        m.did = vec![PlayerNow { account: 200, damage: 5_000.0, exact: false, ..Default::default() }];
        m.joint = Some(crate::battle::JointDisplay {
            rev: 1,
            active: true,
            lib_id: "test".into(),
            p: Some(0.55),
            opening: Some(0.52),
            five: None,
            has_credit: true,
            curve: vec![],
            damage_est: vec![(200, 300_000)],
            d19_stop: None,
        });
        let enemy = m.battle.as_ref().unwrap().enemies.players[0].clone();
        let figs = [Some(Fig::Dealt), Some(Fig::Dealt), Some(Fig::LiveXp), Some(Fig::Dealt), None, None];

        for (lang, want) in [(Lang::Zh, "估30.0w"), (Lang::Tw, "估30.0w"), (Lang::En, "~300k"), (Lang::Ja, "~300k")] {
            crate::lang::set(lang);
            let got = figure(&m, &enemy, Fig::Dealt).expect("Fig::Dealt");
            assert_eq!(got.0, want, "{lang:?} Fig::Dealt must use compact block_est");
            assert!(matches!(got.1, Hue::Plain));

            let v = View {
                tab: Tab::Roster,
                size: (1060.0, 900.0),
                scale: 1.0,
                prefs: Prefs { lang, ape: true, figs, figs_live: Some(figs), ..Prefs::default() },
                ..View::default()
            };
            let p = super::super::page(&m, &Lists::default(), &v, &super::super::shots::Approx);
            let hits: Vec<(&str, f32, f32, f32)> = p
                .scene
                .items
                .iter()
                .filter(|i| i.id.0 == "e0")
                .filter_map(|i| match &i.kind {
                    Kind::Text { text, x, size, weight, align: Align::Right, .. } if text == want => {
                        let w = super::super::shots::Approx.width(text, Style::face(()), *size, *weight);
                        Some((text.as_str(), *x, w, *size))
                    }
                    _ => None,
                })
                .collect();
            // Three Fig::Dealt slots: k=0 (GRID[0]=48), k=1 (GRID[1]=54), k=3 (GRID[0]=48, row 2).
            assert_eq!(hits.len(), 3, "{lang:?}: expected 3 un-truncated '{want}' cells in e0, got {hits:?}");
            for &(_, _, w, size) in &hits {
                assert!(w <= GRID[1], "{lang:?} size={size}: '{want}' width {w} exceeds max column");
            }
            // Slot 0 and slot 3 share column 0's right x and must fit within GRID[0] = 48.0 without clipping.
            let min_x = hits.iter().map(|h| h.1).fold(f32::INFINITY, f32::min);
            let col0: Vec<_> = hits.iter().filter(|h| (h.1 - min_x).abs() < 0.5).collect();
            let col1: Vec<_> = hits.iter().filter(|h| (h.1 - min_x).abs() >= 0.5).collect();
            assert_eq!((col0.len(), col1.len()), (2, 1), "{lang:?}: {hits:?}");
            for h in &col0 {
                assert!(h.2 <= GRID[0], "{lang:?}: '{want}' width {} exceeds GRID[0]={}", h.2, GRID[0]);
            }
            assert!(col1[0].1 - col1[0].2 >= col0[0].1 + GAP - 0.1, "{lang:?}: col1 overlaps col0: {hits:?}");
        }
    }

    #[test]
    fn localized_help_weak_link_threshold_matches_pull_constant() {
        let cut = (-PULL[0]).round() as i64;
        let files: [(&str, &str, &str); 4] = [
            ("help.json", include_str!("../../assets/help.json"), "团队短板"),
            ("help-en.json", include_str!("../../assets/help-en.json"), "Weak Link"),
            ("help-ja.json", include_str!("../../assets/help-ja.json"), "チームの穴"),
            ("help-tw.json", include_str!("../../assets/help-tw.json"), "團隊短板"),
        ];
        for (name, raw, label) in files {
            let faq: Vec<super::super::help::Qa> = serde_json::from_str(raw).unwrap_or_else(|e| panic!("{name}: invalid JSON: {e}"));
            let row_prefix = format!("| {label} |");
            let line = faq[5]
                .a
                .lines()
                .find(|l| l.starts_with(&row_prefix))
                .unwrap_or_else(|| panic!("{name}: FAQ[5] missing '{row_prefix}' row"));
            let has_cut = line.contains(&format!("-{cut}")) || line.contains(&format!("−{cut}"));
            assert!(has_cut, "{name}: Weak Link row should reference -{cut}: {line}");
            assert!(!line.contains("-6") && !line.contains("−6"), "{name}: stale -6 threshold in Weak Link row: {line}");
        }
    }
}
