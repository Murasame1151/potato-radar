//! The left column and the mini panel: their colour says how the battle stands.
use super::*;

/// The first two minutes of a running battle, when the lineups are all there is to judge (user, 2026-12-13): it goes
/// by WG偏心率, and the user's division counts from the live chance on.
fn opening(m: &Model) -> Option<&Own> {
    m.frame.as_ref().filter(|_| m.past.is_none() && !m.ended && m.weighed().is_none())?.own.as_ref()
}
/// What the big figure is called while the battle opens. The mini panel has no room for a title: its verdict says
/// 分房 instead (user, 2026-12-15).
const OPENING: &str = "分房优劣";
/// The pre-battle chance, in this column and on 数据 (user, 2026-12-15: "开局预判"; 2026-12-16: "开局预判胜率"). The
/// history's column is headed 开局预判 still: its widths are set to that head.
pub(super) const FORECAST: &str = "开局预判胜率";
/// Below this chance or above one less, a run of sinkings changes nothing worth telling.
const DECIDED: f64 = 0.05;
/// The big figure: WG偏心率 while the battle opens, our win chance after.
fn figure(m: &Model) -> String {
    opening(m).map_or_else(|| chance(m.p()), |o| lean(Some(o.without)))
}
/// How the battle stands, in words.
fn now(m: &Model) -> (&'static str, Side) {
    match &m.battle {
        None => ("等待对局", Side::Even),
        _ if m.ended => ("已结束", Side::Even),
        _ => verdict(opening(m).map_or(m.p(), |o| Some(o.without))),
    }
}
/// 我得C: the share of our pre-battle chance that rests on the user or the division, by the general model (user,
/// 2026-12-15: "改成应该C全队的百分比", the chance and not the damage). Below 0 they pull the team down.
fn carried(o: &Own) -> String {
    if o.with <= 0.0 {
        return "–".into();
    }
    let v = ((o.with - o.without) / o.with * 100.0).round();
    if v < 0.0 { format!("−{}%", -v) } else { format!("{v}%") }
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
/// The alert's words, red on the dark band (user, 2026-12-16: "需要重点关注的加个红色字体").
const ALERT: Color = Color::hex(0xff7a70, 1.0);
/// Heights of the head band, the two target bands and the two short ones; the window is 174 high with the padding.
const BANDS_H: [f32; 5] = [44.0, 31.0, 31.0, 26.0, 26.0];
/// How long a new alert's band pulses, and how long each of its three pulses lasts.
pub const ALERT_PULSE: (f32, f32) = (1.5, 0.5);

/// The alert the mini panel shows: the first whose player and kind are known.
pub fn pressing(m: &Model) -> Option<(&Player, &Alert, (&'static str, String))> {
    let b = m.battle.as_ref()?;
    m.frame.as_ref()?.alerts.iter().find_map(|a| Some((b.player(a.account)?, a, a.says()?)))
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
    let mut pen = Pen::new(v, measure);
    let ((text, side), (pad, gap)) = (now(m), (4.0, 2.0));
    let (x, right, band_w) = (pad + 10.0, v.size.0 - pad - 10.0, v.size.0 - 2.0 * pad);
    // the same place holds WG偏心率 first and the win chance after: the verdict says which (user, 2026-12-15: "加")
    let text = if opening(m).is_some() { format!("分房{text}") } else { text.to_string() };
    let text = text.as_str();
    let white = |size, weight| (size, weight, WHITE);
    pen.section("mini-ground");
    pen.fill(0.0, 0.0, v.size.0, v.size.1, 0.0, Color { a: 0.6, ..PANE });
    pen.section("mini");
    let head = BANDS_H[0];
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
    // where each band below the head starts
    let mut tops = [0.0; 4];
    let mut y = pad + head + gap;
    for (t, h) in tops.iter_mut().zip(&BANDS_H[1..]) {
        *t = y;
        y += h + gap;
    }
    let band = |pen: &mut Pen, i: usize, w: f32, a: f32| pen.fill(pad, tops[i], w, BANDS_H[i + 1], 4.0, Color { a, ..PANE });
    if let Some(b) = m.battle.as_ref().filter(|_| !m.ended) {
        let rows: Vec<(String, String)> = match m.weighed() {
            Some(f) => top2(&f.ship_weights, false).into_iter().map(|w| (b.player(w.account).map_or("?", |p| p.ship_name(v.prefs.zh)).to_owned(), pp(w.dp, 1))).collect(),
            None if b.waits("stats") => vec![("查水表中".into(), String::new())],
            None => threats_and_soft(b).0.into_iter().take(2).map(|p| (p.ship_name(v.prefs.zh).to_owned(), p.key_figure())).collect(),
        };
        let ink = white(18.0, 700);
        for (i, (name, figure)) in rows.iter().enumerate().take(2) {
            let h = BANDS_H[i + 1];
            band(&mut pen, i, band_w, 0.85);
            pen.item(Kind::Border { rect: Rect::new(pad, tops[i], band_w, h), radius: 4.0, color: Color { a: 0.55, ..WHITE }, width: 1.0 });
            aim(&mut pen, x + 7.5, tops[i] + h / 2.0);
            let line = tops[i] + base(h, 18.0);
            let room = right - x - 21.0 - pen.width(figure, ink) - 8.0;
            pen.ell(name, x + 21.0, line, room, Align::Left, ink);
            pen.text(figure, right, line, Align::Right, ink);
        }
        // these two keep their places under the two ships, the alert last: it is the one that comes and goes
        let (small, frame) = (white(15.0, 600), m.frame.as_ref());
        if let Some((o, even)) = frame.and_then(|f| f.own.as_ref()).and_then(|o| Some((o, o.even.filter(|e| o.target > 0.0 && *e > 0.0)?))) {
            // the band is the progress itself: what is dealt is solid, the rest half see-through, all gold once done
            // (user, 2026-12-16: "伤害完成百分比就透明底")
            let (done, line) = (o.dealt / even, tops[2] + base(BANDS_H[3], 15.0));
            let ink = if done >= 1.0 {
                pen.fill(pad, tops[2], band_w, BANDS_H[3], 4.0, GOLD);
                (15.0, 600, INK)
            } else {
                band(&mut pen, 2, band_w, 0.225);
                band(&mut pen, 2, band_w * done.max(0.0) as f32, 0.5);
                small
            };
            pen.text(&format!("还得打 {}", wan(Some((even - o.dealt).max(0.0)))), x, line, Align::Left, ink);
            pen.text(&format!("{:.0}%", done.max(0.0) * 100.0), right, line, Align::Right, ink);
        }
        if let Some((p, a, (why, figure))) = pressing(m) {
            let (h, ink) = (BANDS_H[4], (15.0, 600, ALERT));
            band(&mut pen, 3, band_w, 0.5);
            if v.fx.alert < ALERT_PULSE.0 {
                let fade = ease("power3.out", v.fx.alert % ALERT_PULSE.1, ALERT_PULSE.1);
                pen.fill(pad, tops[3], band_w, h, 4.0, Color { a: 0.55 * (1.0 - fade), ..ALERT });
            }
            let line = tops[3] + base(h, 15.0);
            let room = right - x - pen.width(&figure, ink) - 8.0;
            pen.ell(&format!("{}{why} {}", if a.ally { "我方" } else { "敌方" }, p.ship_name(v.prefs.zh)), x, line, room, Align::Left, ink);
            pen.text(&figure, right, line, Align::Right, ink);
        }
    } else if v.update == Update::Found {
        // its window needs the full one
        band(&mut pen, 0, band_w, 0.5);
        pen.text("有新版，还原后更新", x, tops[0] + base(BANDS_H[1], 15.0), Align::Left, white(15.0, 500));
    }
    Page { scene: Scene { height: v.size.1, items: pen.items }, hits: pen.hits, tips: Vec::new(), spinning: false, wanted: MINI.1, pane: None, list: None, rows: None, ships: None, heights: [0.0; 2] }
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
    let size = (27.0 * (right - x) / pen.width(text, white(27.0))).clamp(18.0, 27.0);
    pen.text(text, x, 24.0 + base(36.0, 30.0), Align::Left, white(size));
    let Some(b) = &m.battle else { return };
    // while the battle opens the big figure is not the win chance: it gets its name (user, 2026-12-13); nor is it in a
    // battle from the history, which is named by how it ended (user, 2026-12-15: "加")
    let title = if opening(m).is_some() { Some(OPENING) } else { m.past.and(m.p()).map(|_| FORECAST) };
    if let Some(title) = title.filter(|_| !loading) {
        // beside a long judge in the 220 column (やや不利) the title gets smaller, down to 11, else it is left out
        let room = right - x - pen.width(text, white(27.0)) - 8.0;
        let size = (16.0 * room / pen.width(title, plain(16.0))).min(16.0);
        if size >= 11.0 {
            pen.text(title, right, 24.0 + base(36.0, 30.0), Align::Right, plain(size));
        }
    }
    let big = if loading { format!("{}/{all}", all - left) } else { figure(m) };
    pen.styled(&big, x, 68.0 + base(80.0, 66.0), Align::Left, white(66.0), TextStyle { spacing: -0.66, ..Default::default() });
    if !loading && m.p().is_some() {
        let tip = if m.past.is_some() { "chance_past" } else if opening(m).is_some() { "without" } else { "chance" };
        pen.tip(Rect::new(0.0, 16.0, SIDE, 136.0), tip);
    }

    // what stands under the curve comes first, so that the curve can take the room that is left
    let own = m.frame.as_ref().and_then(|f| f.own.as_ref()).filter(|_| !loading);
    let us = if own.is_some_and(|o| o.division) { "车队" } else { "我" };
    // a small line under the curve, not a figure of its own, and none once the battle is as good as decided (user,
    // 2026-12-15: "2 A")
    let risk = m.weighed().and_then(|f| f.risk.as_ref()).filter(|_| m.p().is_some_and(|p| (DECIDED..=1.0 - DECIDED).contains(&p)));
    let risk = risk.map(|r| format!("2分钟内连沉 {}，沉了剩 {}", pct(Some(r.ours * 100.0), 0), pct(Some(r.after * 100.0), 0)));
    // label, small print beside it, figure, small print under it, how much of the bar beside that is full, tip
    let mut lines: Vec<(String, String, (String, Color), String, Option<f32>, &str)> = Vec::new();
    if let Some(o) = own {
        if opening(m).is_some() {
            lines.push((FORECAST.into(), String::new(), (pct(m.forecast().map(|p| p * 100.0), 0), WHITE), String::new(), None, "n_forecast"));
        }
        // stays after the end: how much of it they did
        let fought = m.frame.as_ref().is_some_and(|f| f.sec.unwrap_or(0.0) >= 120.0);
        let done = Some((o.dealt / o.target * 100.0).round()).filter(|_| fought && o.target > 0.0);
        let (figure, small) = match done {
            Some(d) if d >= 100.0 => ((pct(done, 0), GOLD), String::new()),
            _ => ((carried(o), WHITE), done.map_or(String::new(), |_| format!("已打够 {}", pct(done, 0)))),
        };
        // a log from before 2026-12-16 has no even-odds line: what the difference takes, as it was
        let aside = if o.even.is_none() && o.target > 0.0 { format!("要打 {}", wan(Some(o.target))) } else { String::new() };
        lines.push((format!("{us}得C"), aside, figure, small, done.map(|d| (d / 100.0).min(1.0) as f32), "carry"));
        // what even odds take, on a line of its own: these words do not fit beside the label (user, 2026-12-16:
        // "按五五开线开工", "不是要赢,想赢至少打"); the bar above still goes by `target`
        if let Some(even) = o.even.filter(|_| o.target > 0.0) {
            lines.push(("想赢至少打".into(), String::new(), (wan(Some(even)), WHITE), String::new(), None, "carry"));
        }
    }
    let line_height = |small: &str, bar: Option<f32>| if small.is_empty() && bar.is_none() { 46.6 } else { 69.1 };
    let clock = match &m.frame {
        Some(Live { sec: Some(sec), my_team, score, .. }) if *sec > 0.0 => {
            let my = my_team.unwrap_or(0);
            let of = |team: usize| score.get(team).copied().flatten().map_or("–".into(), |s| s.to_string());
            format!("{}　{} : {}", mmss(*sec), of(my), of(1 - my.min(1)))
        }
        _ => FORECAST.into(),
    };
    let short = bottom <= 460.0;
    // in a low window the clock stands beside the map, unless the map's name is too long for that (the English ones)
    let map = map_name(&b.map, pen.maps);
    let beside = short && pen.width(&map, plain(18.0)) + pen.width(&clock, plain(18.0)) + 12.0 <= right - x;
    let foot = bottom - 20.0 - if beside { 27.0 } else { 54.0 };
    let mut y = 148.0;
    // the models know random battles only (user, 2026-12-14: "排位可以记录，但是提示排位为未开发功能，可能不准")
    if b.mode == "ranked" {
        pen.text("排位为未开发功能，可能不准", x, y + 8.0 + base(22.5, 15.0), Align::Left, plain(15.0));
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
        pen.text(risk, x, y + 8.0 + base(22.5, 15.0), Align::Left, plain(15.0));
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
