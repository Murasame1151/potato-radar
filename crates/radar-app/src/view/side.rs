//! The left column and the mini panel: their colour says how the battle stands.
use super::*;

/// The first two minutes of a running battle, when the lineups are all there is to judge: the big figure is the
/// forecast until the live chance says something.
fn opening(m: &Model) -> Option<&Own> {
    m.frame.as_ref().filter(|_| m.past.is_none() && !m.ended && m.weighed().is_none())?.own.as_ref()
}
/// The pre-battle chance, in this column and on 数据 (user, 2026-12-15: "开局预判"; 2026-12-16: "开局预判胜率"). The
/// history's column is headed 开局预判 still: its widths are set to that head.
pub(super) const FORECAST: &str = "开局预判胜率";
/// Said while a battle has a ship no table has (`radar_core::battle::stand_ins`).
pub(super) const STAND_IN: &str = "当前为未识别舰船，已用相似船数据进行替换";
/// What the big figure is called from 2:00 on (user, 2026-12-17: "2 加").
const LIVE: &str = "实时胜率";
/// WG偏心率 under the big figure, the whole battle long (user, 2026-12-17: "红绿灰中等的数字显示分房优劣", "分房+32
/// 分房优势"): a score of ±100 without a % sign, so that it is not read as a win chance.
fn lean_score(without: f64) -> (String, Side) {
    let v = ((without - 0.5) * 200.0).round();
    let text = if v == 0.0 { "0".into() } else { format!("{}{}", if v < 0.0 { "−" } else { "+" }, v.abs()) };
    (text, verdict(Some(without)).1)
}
/// Below this chance or above one less, a run of sinkings changes nothing worth telling.
const DECIDED: f64 = 0.05;
/// The big figure is the live chance: past 2:00, including the last frame of a live battle that just ended.
fn live_p(m: &Model) -> bool {
    m.past.is_none() && m.frame.as_ref().is_some_and(|f| f.sec.unwrap_or(0.0) >= 120.0)
}
/// A running clan battle before the live chance says anything: there is no forecast, the accounts are borrowed (user,
fn unforecast(m: &Model) -> bool {
    m.battle.as_ref().is_some_and(|b| b.mode == "clan") && m.past.is_none() && !live_p(m)
}
/// The big figure: our win chance the whole battle long, the forecast until 2:00 (user, 2026-12-17: "全程用胜率"), in
/// whole points as the user drew it ("62%").
fn figure(m: &Model) -> String {
    if unforecast(m) {
        return "–".into();
    }
    pct(chance_now(m).map(|p| p * 100.0), 0)
}
/// How the battle stands, in words: by the big figure.
fn now(m: &Model) -> (&'static str, Side) {
    match &m.battle {
        None => ("等待对局", Side::Even),
        _ if m.ended => ("已结束", Side::Even),
        _ if unforecast(m) => ("不预判", Side::Even),
        _ => verdict(chance_now(m)),
    }
}
/// The chance the damage goal goes by: the forecast while the battle opens, the live chance after.
fn chance_now(m: &Model) -> Option<f64> {
    if opening(m).is_some() { m.forecast() } else { m.p() }
}
/// 我的纸面分量 / 车队纸面分量 (全队要我扛 and 我得C before, a share of `with`): how many points of the pre-battle chance
/// the user or the division adds over average players in the same ships, by the general model; below 0 they pull the
/// team down. Points like the roster's 分量: the share ran away in a lost room (10% to 16% read 38%).
fn paper(o: &Own) -> String {
    let v = (o.with - o.without) * 100.0;
    format!("{}{:.1}", if v < 0.0 { "−" } else { "+" }, v.abs())
}
fn outcome(o: Outcome) -> (&'static str, Side) {
    match o {
        Outcome::Win => ("胜", Side::Ally),
        Outcome::Loss => ("负", Side::Enemy),
        Outcome::Draw => ("平", Side::Even),
    }
}
fn ground(side: Side) -> Color {
    match side {
        Side::Ally => US,
        Side::Enemy => THEM,
        Side::Even => EVEN,
    }
}

/// The mini panel's ground and the bands on it: a dark pane the game shows through, each line on a band of its own
/// so it reads over a bright sky as well (user, 2026-12-16: picked A3 of the prototype, "底色60% 色带50%").
const PANE: Color = Color::hex(0x14171b, 1.0);
/// WG偏心率's score in the left column, by its side: light enough to read on the dark pill over any ground.
fn pill(side: Side) -> Color {
    match side {
        Side::Ally => Color::hex(0x7fe3ab, 1.0),
        Side::Enemy => Color::hex(0xff9a92, 1.0),
        Side::Even => Color::hex(0xd3d9e0, 1.0),
    }
}
/// The alert's words, red on the dark band (user, 2026-12-16: "需要重点关注的加个红色字体").
const ALERT: Color = Color::hex(0xff7a70, 1.0);
/// Height of the head band; those under it are `Band::height`.
const HEAD_H: f32 = 44.0;
/// How long a new alert's band pulses, and how long each of its three pulses lasts.
pub const ALERT_PULSE: (f32, f32) = (1.5, 0.5);

/// The alert the mini panel shows: the first whose player and kind are known.
pub fn pressing(m: &Model) -> Option<(&Player, &Alert, (&'static str, String))> {
    let (b, f) = (m.battle.as_ref()?, m.frame.as_ref()?);
    f.alerts.iter().find_map(|a| Some((b.player(a.account)?, a, f.says(a)?)))
}

/// The user's division mates, in the order of the roster; none when he plays alone.
fn mates<'a>(m: &Model, b: &'a Battle) -> Vec<&'a Player> {
    let id = |p: &Player| p.account_id.as_ref().and_then(|a| a.parse::<i64>().ok());
    let Some(me) = b.allies.players.iter().find(|p| p.is_self).and_then(id) else { return Vec::new() };
    let Some(d) = m.frame.as_ref().and_then(|f| f.divisions.iter().find(|d| d.ally && d.accounts.contains(&me))) else { return Vec::new() };
    b.allies.players.iter().filter(|p| id(p).is_some_and(|a| a != me && d.accounts.contains(&a))).collect()
}

/// The crosshair before a target's name, 15 across about (`cx`, `cy`).
fn aim(pen: &mut Pen, cx: f32, cy: f32) {
    pen.item(Kind::Border { rect: Rect::new(cx - 4.7, cy - 4.7, 9.4, 9.4), radius: 4.7, color: WHITE, width: 1.7 });
    for (dx, dy) in [(0.0, -1.0), (0.0, 1.0), (-1.0, 0.0), (1.0, 0.0)] {
        pen.item(Kind::Line { points: vec![(cx + dx * 7.5, cy + dy * 7.5), (cx + dx * 3.8, cy + dy * 3.8)], width: 1.7, color: WHITE, dash: None });
    }
    pen.next();
}

/// The mini panel, for the small always-on-top window: our win chance, two enemy ships, what even odds still take and
/// the most pressing alert. Only the head band takes the battle's colour; the targets are framed and aimed at, the
/// alert is red and pulses when it comes (user, 2026-12-16: "实时胜率的染色只染胜率和评价", "突发情况些微闪烁一下",
/// "主要进攻目标感觉还能更明显些", picked A3).
pub fn mini(m: &Model, v: &View, measure: &dyn TextMeasure) -> Page {
    crate::battle::streamer(m, v.prefs.streamer);
    let mut pen = Pen::new(v, measure);
    let (text, side) = match m.past {
        Some((Some(o), _)) => outcome(o),
        Some((None, _)) => ("已结束", Side::Even),
        None => now(m),
    };
    let (pad, gap) = (4.0, 2.0);
    let (x, right, band_w) = (pad + 10.0, v.size.0 - pad - 10.0, v.size.0 - 2.0 * pad);
    let white = |size, weight| (size, weight, WHITE);
    pen.section("mini-ground");
    pen.fill(0.0, 0.0, v.size.0, v.size.1, 0.0, Color { a: 0.6, ..PANE });
    pen.section("mini");
    let head = HEAD_H;
    pen.fill(pad, pad, band_w, head, 4.0, Color { a: 0.88, ..ground(side) });
    let line = pad + base(head, 32.0);
    let mut at = x;
    if m.battle.is_some() {
        let p = figure(m);
        pen.text(&p, x, line, Align::Left, white(32.0, 600));
        at += pen.width(&p, white(32.0, 600)) + 8.0;
    }
    pen.text(text, at, line, Align::Left, white(16.0, 600));
    // the padlock beside 还原, alone in the corner once it is locked
    let (mut lock, top) = (right - 16.0, pad + (head - 16.0) / 2.0);
    if !v.locked {
        let (ink, small) = (white(13.0, 500), pad + base(head, 13.0));
        let w = pen.width("还原", ink);
        pen.text("还原", right, small, Align::Right, ink);
        pen.hit(Rect::new(right - w, pad + (head - 22.5) / 2.0, w, 22.5), Hit::Restore);
        lock = right - w - 8.0 - 16.0;
    }
    pen.fill(lock + 2.5, top + 7.2, 11.0, 7.8, 1.5, WHITE);
    let icon = if v.locked { Icon::Locked } else { Icon::Unlocked };
    pen.item(Kind::Icon { icon, rect: Rect::new(lock, top, 16.0, 16.0), color: WHITE, rotation: 0.0 });
    pen.hit(Rect::new(lock - 5.0, top - 5.0, 26.0, 26.0), Hit::Lock);
    let bands: Vec<Band> = v.prefs.mini.iter().flatten().copied().collect();
    let mut tops = Vec::new();
    let mut y = pad + head + gap;
    for band in &bands {
        tops.push(y);
        y += band.height() + gap;
    }
    let ground = |pen: &mut Pen, top: f32, h: f32, w: f32, a: f32| pen.fill(pad, top, w, h, 4.0, Color { a, ..PANE });
    let live = !m.ended && m.past.is_none();
    // the window needs the full one for an update: said in the last band while there is no battle running
    let notice = (v.update == Update::Found && (m.battle.is_none() || !live)).then(|| tops.len().checked_sub(1)).flatten();
    if let Some(b) = m.battle.as_ref() {
        let targets: Vec<(String, String)> = match m.weighed() {
            _ if !live => Vec::new(),
            Some(f) => top2(&f.ship_weights, false).into_iter().map(|w| (b.player(w.account).map_or("?", |p| p.ship_name(v.prefs.zh)).to_owned(), pp(w.dp, 1))).collect(),
            None if b.waits("stats") => vec![("查水表中".into(), String::new())],
            None => threats_and_soft(b).0.into_iter().take(2).map(|p| (p.ship_name(v.prefs.zh).to_owned(), p.key_figure())).collect(),
        };
        let mates = mates(m, b);
        let small = white(15.0, 600);
        for (k, (&band, &top)) in bands.iter().zip(&tops).enumerate() {
            if notice == Some(k) {
                ground(&mut pen, top, band.height(), band_w, 0.5);
                pen.text("有新版，还原后更新", x, top + base(band.height(), 15.0), Align::Left, white(15.0, 500));
                continue;
            }
            let h = band.height();
            let line = top + base(h, 15.0);
            match band {
                // the two ships to go for, framed and aimed at (user, 2026-12-16: "主要进攻目标感觉还能更明显些")
                Band::Target1 | Band::Target2 => {
                    let Some((name, figure)) = targets.get(usize::from(band == Band::Target2)) else { continue };
                    let ink = white(18.0, 700);
                    ground(&mut pen, top, h, band_w, 0.85);
                    pen.item(Kind::Border { rect: Rect::new(pad, top, band_w, h), radius: 4.0, color: Color { a: 0.55, ..WHITE }, width: 1.0 });
                    aim(&mut pen, x + 7.5, top + h / 2.0);
                    let line = top + base(h, 18.0);
                    let room = right - x - 21.0 - pen.width(figure, ink) - 8.0;
                    pen.ell(name, x + 21.0, line, room, Align::Left, ink);
                    pen.text(figure, right, line, Align::Right, ink);
                }
                // the band is the progress itself: what is dealt is solid, the rest half see-through, all gold once done
                // (user, 2026-12-16: "伤害完成百分比就透明底"); towards even odds or three to one, by the chance now; once
                // the battle is over, how much of the last line was dealt
                Band::Goal => {
                    let Some((o, goal)) = m.frame.as_ref().and_then(|f| f.own.as_ref()).and_then(|o| Some((o, o.goal(chance_now(m))?))) else { continue };
                    let (text, done) = match goal {
                        Goal::Even(l) | Goal::Sure(l) if !live => (format!("已打够 {}", pct(Some(o.done() / l * 100.0), 0)), o.done() / l),
                        // user, 2026-12-17: "五五开还差 3.2万 45%"; made up, the same way ("一起改")
                        Goal::Even(l) if o.done() >= l => ("五五开伤害已够".into(), o.done() / l),
                        Goal::Even(l) => (format!("五五开还差 {}", wan(Some((l - o.done()).max(0.0)))), o.done() / l),
                        // made up: what is done and no "0.0万"; a division's line is the whole division's (user,
                        // 2026-12-17: "≥100% 改「稳赢伤害已够 112%」；组队写「车队稳赢差 x.x万」")
                        Goal::Sure(l) if o.done() >= l => ("稳赢伤害已够".into(), o.done() / l),
                        Goal::Sure(l) if o.division => (format!("车队稳赢差 {}", wan(Some(l - o.done()))), o.done() / l),
                        Goal::Sure(l) => (format!("稳赢还得打 {}", wan(Some((l - o.done()).max(0.0)))), o.done() / l),
                        Goal::Done => ("已稳".into(), 1.0),
                    };
                    let ink = if done >= 1.0 {
                        pen.fill(pad, top, band_w, h, 4.0, GOLD);
                        (15.0, 600, INK)
                    } else {
                        ground(&mut pen, top, h, band_w, 0.225);
                        ground(&mut pen, top, h, band_w * done.max(0.0) as f32, 0.5);
                        small
                    };
                    pen.text(&text, x, line, Align::Left, ink);
                    if goal != Goal::Done && live {
                        pen.text(&format!("{:.0}%", done.max(0.0) * 100.0), right, line, Align::Right, ink);
                    }
                }
                // red, and it pulses when it comes (user, 2026-12-16: "突发情况些微闪烁一下")
                Band::Alert if live => {
                    let Some((p, a, (why, figure))) = pressing(m) else { continue };
                    let ink = (15.0, 600, ALERT);
                    ground(&mut pen, top, h, band_w, 0.5);
                    if v.fx.alert < ALERT_PULSE.0 {
                        let fade = ease("power3.out", v.fx.alert % ALERT_PULSE.1, ALERT_PULSE.1);
                        pen.fill(pad, top, band_w, h, 4.0, Color { a: 0.55 * (1.0 - fade), ..ALERT });
                    }
                    let room = right - x - pen.width(&figure, ink) - 8.0;
                    pen.ell(&format!("{}{why} {}", if a.ally { "我方" } else { "敌方" }, p.ship_name(v.prefs.zh)), x, line, room, Align::Left, ink);
                    pen.text(&figure, right, line, Align::Right, ink);
                }
                // a player's damage on the colour of his showing, the roster's block; settled, the replay's (user,
                // 2026-12-17: "加个组队队友实时打出的伤害"; "结算之后也有修正")
                Band::Mate1 | Band::Mate2 => {
                    let Some(p) = mates.get(usize::from(band == Band::Mate2)).copied() else { continue };
                    ground(&mut pen, top, h, band_w, 0.5);
                    let d = roster::did(m, p);
                    let block = Rect::new(right + 6.0 - 62.0, top + 3.0, 62.0, h - 6.0);
                    let at = block.y + base(block.h, 15.0);
                    match d {
                        Some(d) if d.sunk.is_some() => {
                            pen.fill(block.x, block.y, block.w, block.h, 4.0, roster::SUNK);
                            pen.text(&roster::block_wan(d), block.x + block.w / 2.0, at, Align::Center, (15.0, 600, WHITE));
                        }
                        Some(d) => match d.band {
                            Some(band) => roster::pill(&mut pen, &roster::block_wan(d), band, false, block, at),
                            None => pen.text(&roster::block_wan(d), right, line, Align::Right, small),
                        },
                        None => pen.text("–", right, line, Align::Right, small),
                    }
                    let room = block.x - 8.0 - x;
                    let label = format!("{} {}", p.ship_name(v.prefs.zh), p.shown_name());
                    let dead = d.is_some_and(|d| d.sunk.is_some());
                    pen.ell(&label, x, line, room, Align::Left, (15.0, 600, if dead { Color { a: 0.55, ..WHITE } } else { WHITE }));
                }
                Band::Carry => {
                    let Some(o) = m.frame.as_ref().and_then(|f| f.own.as_ref()) else { continue };
                    ground(&mut pen, top, h, band_w, 0.5);
                    // the left column's words (user, 2026-12-17: "用 我的纸面分量 6 车队纸面分量（6）")
                    pen.text(if o.division { "车队纸面分量" } else { "我的纸面分量" }, x, line, Align::Left, small);
                    pen.text(&paper(o), right, line, Align::Right, small);
                }
                // 为什么跳: the newest swing, the largest of its causes, and by how much
                Band::Why if live => {
                    let Some(s) = m.swings.iter().rev().find(|s| s.causes.first().is_none_or(|c| c.kind != "start")) else { continue };
                    let (from, to) = ((s.p0 * 100.0).round(), (s.p1 * 100.0).round());
                    let moved = format!("{}{:.0}%", if to > from { "+" } else { "−" }, (to - from).abs());
                    let ink = (15.0, 700, Color::hex(if to > from { 0x6fd39a } else { 0xff7a70 }, 1.0));
                    ground(&mut pen, top, h, band_w, 0.5);
                    pen.text(&moved, right, line, Align::Right, ink);
                    let why = s.causes.first().map_or("原因不明".into(), |c| focus::cause(c, b, v.prefs.zh));
                    pen.ell(&why, x, line, right - x - pen.width(&moved, ink) - 8.0, Align::Left, small);
                }
                Band::Alert | Band::Why => {}
            }
        }
    } else if let Some(k) = notice {
        let (top, h) = (tops[k], bands[k].height());
        ground(&mut pen, top, h, band_w, 0.5);
        pen.text("有新版，还原后更新", x, top + base(h, 15.0), Align::Left, white(15.0, 500));
    }
    Page { scene: Scene { height: v.size.1, items: pen.items }, hits: pen.hits, tips: Vec::new(), spinning: false, wanted: mini_size(&v.prefs.mini).1, pane: None, list: None, rows: None, ships: None, log: None, heights: [0.0; 2] }
}

/// The left column's colour for `m`, where its change of colour starts from.
pub fn side_color(m: &Model) -> u32 {
    let side = match m.past {
        Some((Some(o), _)) => outcome(o).1,
        _ => now(m).1,
    };
    match side {
        Side::Ally => 0x11603f,
        Side::Enemy => 0xa3282a,
        Side::Even => 0x3d4650,
    }
}

/// `to` from `from` (0xrrggbb), `t` of the way.
fn blend(from: u32, to: Color, t: f32) -> Color {
    let f = Color::hex(from, 1.0);
    let mix = |a: f32, b: f32| a + (b - a) * t;
    Color { r: mix(f.r, to.r), g: mix(f.g, to.g), b: mix(f.b, to.b), a: 1.0 }
}

/// The left column: its colour alone says how the battle stands. `bottom` = the window's.
pub(super) fn standing(pen: &mut Pen, m: &Model, bottom: f32, fx: Fx) {
    let (x, right) = (20.0, SIDE - 20.0);
    let white = |size| (size, 600, WHITE);
    let plain = |size| (size, 400, WHITE);
    // the forecast needs every player's stats: until then count them in
    let all = m.battle.as_ref().map_or(0, |b| b.everyone().count());
    let left = m.battle.as_ref().map_or(0, |b| b.everyone().filter(|p| p.waits("stats")).count());
    let loading = left > 0 && m.p().is_none();
    // a battle from the history is named by how it ended; the number stays the pre-battle forecast
    let (text, side) = match m.past {
        Some((Some(o), _)) => outcome(o),
        _ if loading => ("查水表中", Side::Even),
        _ => now(m),
    };
    pen.section("side-ground");
    pen.fill(0.0, 0.0, SIDE, bottom, 0.0, blend(fx.side_from, ground(side), ease("power2.out", fx.side, 0.3)));
    pen.section("side");
    // a long judge ("Waiting for match") gets smaller to fit the column, down to 18
    let Some(b) = &m.battle else {
        let size = (27.0 * (right - x) / pen.width(text, white(27.0))).clamp(18.0, 27.0);
        pen.text(text, x, 24.0 + base(36.0, 30.0), Align::Left, white(size));
        return;
    };
    // the user's layout (2026-12-17): what the figure is, small, on top; the figure with its word beside it; WG偏心率
    // under them. A battle from the history keeps the forecast and is named by how it ended.
    let title = if loading {
        None
    } else if unforecast(m) {
        Some("军团战")
    } else if live_p(m) {
        Some(LIVE)
    } else {
        m.p().map(|_| FORECAST)
    };
    if let Some(title) = title {
        pen.ell(title, x, 16.0 + base(24.0, 16.0), right - x, Align::Left, plain(16.0));
    }
    let big = if loading { format!("{}/{all}", all - left) } else { figure(m) };
    // the word takes what the figure leaves, down to 18 (胜局已定), then the figure gets smaller
    let (gap, line) = (14.0, 40.0 + base(74.0, 66.0));
    let wide = pen.width(&big, white(66.0));
    let word = (27.0 * (right - x - gap - wide) / pen.width(text, white(27.0))).clamp(18.0, 27.0);
    let room = right - x - gap - pen.width(text, white(word));
    let size = (66.0 * room / wide).min(66.0);
    pen.styled(&big, x, line, Align::Left, white(size), TextStyle { spacing: -size / 100.0, ..Default::default() });
    pen.text(text, right, line, Align::Right, white(word));
    if !loading && (m.p().is_some() || unforecast(m)) {
        let tip = if unforecast(m) { "clan" } else if m.past.is_some() { "chance_past" } else if live_p(m) { "chance" } else { "forecast" };
        pen.tip(Rect::new(0.0, 16.0, SIDE, 98.0), tip);
    }
    // WG偏心率: a score in the colour of its side on a dark pill, so that it reads on any ground, and its word
    // only while the forecast is the figure: not once the live chance is (user, 2026-12-17: "实时的时候分房不显示")
    let lean = m.frame.as_ref().and_then(|f| f.own.as_ref()).filter(|_| !loading && !unforecast(m) && !live_p(m)).map(|o| lean_score(o.without));
    if let Some((score, side)) = &lean {
        let (top, h) = (118.0, 30.0);
        let (key, num) = ((15.0, 400, Color { a: 0.85, ..WHITE }), (22.0, 700, pill(*side)));
        let w = 8.0 + pen.width("分房", key) + 6.0 + pen.width(score, num) + 8.0;
        pen.fill(x, top, w, h, 6.0, Color { a: 0.38, ..PANE });
        pen.text("分房", x + 8.0, top + base(h, 22.0), Align::Left, key);
        pen.text(score, x + w - 8.0, top + base(h, 22.0), Align::Right, num);
        let said = match side {
            Side::Ally => "分房优势",
            Side::Enemy => "分房劣势",
            Side::Even => "分房胶着",
        };
        pen.text(said, right, top + base(h, 22.0), Align::Right, white(16.0));
        pen.tip(Rect::new(x, top, right - x, h), "without");
    }

    // what stands under the curve comes first, so that the curve can take the room that is left
    let own = m.frame.as_ref().and_then(|f| f.own.as_ref()).filter(|_| !loading);
    // a small line under the curve, not a figure of its own, and none once the battle is as good as decided (user,
    // 2026-12-15: "2 A")
    let risk = m.weighed().and_then(|f| f.risk.as_ref()).filter(|_| m.p().is_some_and(|p| (DECIDED..=1.0 - DECIDED).contains(&p)));
    // user, 2026-12-17: "改「2分连沉风险18%，胜率至35%」"
    let risk = risk.map(|r| format!("2分连沉风险{}，胜率至{}", pct(Some(r.ours * 100.0), 0), pct(Some(r.after * 100.0), 0)));
    // label, small print beside it, figure, small print under it, how much of the bar beside that is full, tip
    let mut lines: Vec<(String, String, (String, Color), String, Option<f32>, &str)> = Vec::new();
    if let Some(o) = own {
        // stays after the end: how much of it they did
        let fought = m.frame.as_ref().is_some_and(|f| f.sec.unwrap_or(0.0) >= 120.0);
        // what the user or the division adds to the forecast, by the stats (user, 2026-12-17: "用 我的纸面分量 6
        // 车队纸面分量（6）")
        let share = if o.division { "车队纸面分量" } else { "我的纸面分量" }.to_string();
        match o.goal(chance_now(m)) {
            // a log from before 2026-12-16 has no even-odds line: what the difference takes, as it was
            None => {
                let done = (fought && o.target > 0.0).then(|| (o.dealt / o.target * 100.0).round());
                // what it takes goes in the small print: the label leaves no room beside it
                let need = (o.target > 0.0).then(|| format!("要打 {}", wan(Some(o.target))));
                let (figure, small) = match done {
                    Some(d) if d >= 100.0 => ((pct(done, 0), GOLD), String::new()),
                    _ => ((paper(o), WHITE), need.into_iter().chain(done.map(|_| format!("已打够 {}", pct(done, 0)))).collect::<Vec<_>>().join(" · ")),
                };
                lines.push((share, String::new(), figure, small, done.map(|d| (d / 100.0).min(1.0) as f32), "carry"));
            }
            // then the goal on a line of its own, its bar what counts towards it so far
            Some(goal) => {
                lines.push((share, String::new(), (paper(o), WHITE), String::new(), None, "carry"));
                let (label, l) = match goal {
                    Goal::Even(l) => ("五五开至少打", l),
                    Goal::Sure(l) => ("稳赢至少打", l),
                    Goal::Done => ("稳赢(75%)", 0.0),
                };
                if goal == Goal::Done {
                    lines.push((label.into(), String::new(), ("已稳".into(), GOLD), String::new(), Some(1.0), "goal"));
                } else {
                    let done = fought.then(|| (o.done() / l * 100.0).round());
                    let made = done.is_some_and(|d| d >= 100.0);
                    let figure = if made { (pct(done, 0), GOLD) } else { (wan(Some(l)), WHITE) };
                    // the bar's small print is what is done, no 胜率75% (user, 2026-12-17: "胜率进度条不显示胜率xxx");
                    // three to one made up is said so, the line under it (user, 2026-12-17: "稳赢已达标 112%", "目标8.5万")
                    let (label, small) = match (made, goal) {
                        (true, Goal::Sure(_)) => ("稳赢已达标", format!("目标{}", wan(Some(l)))),
                        (true, _) => ("五五开已达标", format!("目标{}", wan(Some(l)))),
                        _ => (label, done.map_or(String::new(), |_| format!("已打够 {}", pct(done, 0)))),
                    };
                    lines.push((label.into(), String::new(), figure, small, done.map(|d| (d / 100.0).min(1.0) as f32), "goal"));
                }
            }
        }
    }
    let line_height = |small: &str, bar: Option<f32>| if small.is_empty() && bar.is_none() { 46.6 } else { 69.1 };
    let clock = match &m.frame {
        Some(Live { sec: Some(sec), my_team, score, .. }) if *sec > 0.0 => {
            let my = my_team.unwrap_or(0);
            let of = |team: usize| score.get(team).copied().flatten().map_or("–".into(), |s| s.to_string());
            format!("{}　{} : {}", mmss(*sec), of(my), of(1 - my.min(1)))
        }
        // the title on top says what the figure is (a clan battle has none: no forecast)
        _ => String::new(),
    };
    let short = bottom <= 460.0;
    // in a low window the clock stands beside the map, unless the map's name is too long for that (the English ones)
    let map = map_name(&b.map, pen.maps);
    let beside = short && pen.width(&map, plain(18.0)) + pen.width(&clock, plain(18.0)) + 12.0 <= right - x;
    let foot = bottom - 20.0 - if beside { 27.0 } else { 54.0 };
    let mut y = if lean.is_some() { 150.0 } else { 116.0 };
    // the models know random battles only (user, 2026-12-14: "排位可以记录，但是提示排位为未开发功能，可能不准")
    if b.mode == "ranked" {
        pen.text("排位为未开发功能，可能不准", x, y + 8.0 + base(22.5, 15.0), Align::Left, plain(15.0));
        y += 30.5;
    }
    // a test ship (user, 2026-12-17: "实况检测到这类船时，提醒「当前为未识别舰船，已用相似船数据进行替换」")
    if b.allies.players.iter().chain(&b.enemies.players).any(|p| p.ship.stand_in.is_some()) {
        pen.ell(STAND_IN, x, y + 8.0 + base(22.5, 15.0), right - x, Align::Left, (15.0, 400, ALERT));
        y += 30.5;
    }
    // a clan battle: what the figure goes by, the whole battle long
    if b.mode == "clan" {
        pen.text("军团战只看实况", x, y + 8.0 + base(22.5, 15.0), Align::Left, plain(15.0));
        pen.tip(Rect::new(x, y + 4.0, right - x, 26.5), "clan");
        y += 30.5;
    }
    let curve = thin(&m.curve);
    // a past battle is drawn over its whole length, so a recording that started late or broke off leaves that part empty
    let stop = curve.last().map_or(0.0, |c| c.0);
    let end = m.past.and_then(|p| p.1).unwrap_or(0.0).max(stop).max(1.0);
    if curve.len() > 1 {
        y += if short { 22.0 } else { 28.0 };
        let broke_off = end - stop > 15.0;
        let under = lines.iter().map(|l| line_height(&l.3, l.4)).sum::<f32>() + if broke_off { 30.5 } else { 0.0 } + if risk.is_some() { 30.5 } else { 0.0 };
        let room = foot - if short { 12.0 } else { 18.0 } - under - y;
        let h = room.clamp(if short { 48.0 } else { 70.0 }, 130.0);
        pen.section("curve");
        draw_curve(pen, &curve, end, Rect::new(x, y, right - x, h), &told(&m.swings, usize::MAX).0, ground(side));
        pen.tip(Rect::new(x, y, right - x, h), "curve");
        pen.section("side-low");
        y += h;
        if broke_off {
            pen.text(&format!("止于 {}", mmss(stop)), x, y + 8.0 + base(22.5, 15.0), Align::Left, plain(15.0));
            y += 30.5;
        }
    }
    if let Some(risk) = &risk {
        // a little smaller when the column is too narrow for it, down to 12
        let size = (15.0 * (right - x) / pen.width(risk, plain(15.0))).clamp(12.0, 15.0);
        pen.text(risk, x, y + 8.0 + base(22.5, 15.0), Align::Left, plain(size));
        pen.tip(Rect::new(x, y + 4.0, right - x, 26.5), "risk");
        y += 30.5;
    }
    for (label, aside, (figure, color), small, full, tip) in &lines {
        let line = y + 14.0 + base(31.2, 26.0);
        pen.text(label, x, line, Align::Left, plain(18.0));
        // the small print takes what the figure leaves: "Goal 120k" and "目安 12.0万" are longer than "要打 12.0万"
        let from = x + pen.width(label, plain(18.0)) + 10.0;
        let room = right - pen.width(figure, (24.0, 600, *color)) - 8.0 - from;
        // smaller, down to 11, else left out: only a log from before 2026-12-16 has it, and a bare "…" says nothing
        let size = (15.0 * room / pen.width(aside, plain(15.0))).min(15.0);
        if !aside.is_empty() && size >= 11.0 {
            pen.text(aside, from, line, Align::Left, plain(size));
        }
        pen.text(figure, right, line, Align::Right, (24.0, 600, *color));
        pen.text(small, right, y + 46.6 + base(22.5, 15.0), Align::Right, plain(15.0));
        if let Some(full) = full {
            let room = right - x - if small.is_empty() { 0.0 } else { pen.width(small, plain(15.0)) + 10.0 };
            pen.fill(x, y + 55.0, room, 6.0, 3.0, Color { a: 0.28, ..WHITE });
            if *full > 0.0 {
                pen.fill(x, y + 55.0, (room * full).max(6.0), 6.0, 3.0, *color);
            }
        }
        let next = y + line_height(small, *full);
        pen.tip(Rect::new(x, y + 10.0, right - x, next - y - 8.0), tip);
        y = next;
    }
    let (cx, cy, align) = if beside { (right, foot, Align::Right) } else { (x, foot + 27.0, Align::Left) };
    pen.ell(&map, x, foot + base(27.0, 18.0), right - x, Align::Left, plain(18.0));
    pen.text(&clock, cx, cy + base(27.0, 18.0), align, plain(18.0));
    if m.p().is_some() {
        pen.tip(Rect::new(x, foot, right - x, cy + 27.0 - foot), "clock");
    }
}

/// `<svg viewBox="0 -2 300 104" preserveAspectRatio="none">` in `r`, `end` seconds wide: the dashed 50% line, then the curve.
/// A dot where the chance swung: full when it rose, hollow when it fell.
fn draw_curve(pen: &mut Pen, curve: &[(f64, f64)], end: f64, r: Rect, swings: &[&Swing], ground: Color) {
    let at_y = |p: f64| r.y + ((1.0 - p) * 100.0 + 2.0) as f32 / 104.0 * r.h;
    let even = vec![(r.x, at_y(0.5)), (r.right(), at_y(0.5))];
    pen.item(Kind::Line { points: even, width: 1.0, color: Color { a: 0.35, ..WHITE }, dash: Some((4.0, 4.0)) });
    let points = curve.iter().map(|(sec, p)| (r.x + (sec / end) as f32 * r.w, at_y(*p))).collect();
    pen.item(Kind::Line { points, width: 2.5, color: WHITE, dash: None });
    for s in swings {
        let rect = Rect::new(r.x + (s.to / end) as f32 * r.w - 3.5, at_y(s.p1) - 3.5, 7.0, 7.0);
        pen.item(Kind::Fill { rect, radius: 3.5, color: if s.p1 > s.p0 { WHITE } else { ground } });
        pen.item(Kind::Border { rect, radius: 3.5, color: WHITE, width: 1.8 });
    }
}
