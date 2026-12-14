//! 阵容: both teams face to face, and the opened player.
use super::*;

/// A row's own redraw sections.
const ROWS: [&str; 12] = ["r0", "r1", "r2", "r3", "r4", "r5", "r6", "r7", "r8", "r9", "r10", "r11"];

/// 阵容: both teams face to face, ship against ship of the same class; a click opens that player.
pub(super) fn roster(pen: &mut Pen, m: &Model, b: &Battle, v: &View, top: f32) -> f32 {
    let (a, e) = (&b.allies.players, &b.enemies.players);
    let (left, right) = (pen.pane.0 + 10.0, pen.pane.1 - 10.0);
    let half = (right - left - 20.0) / 2.0;
    let card = pen.card(top);
    let mut y = top + 10.0;
    pen.text("我方", left + 6.0, y + base(24.0, 16.0), Align::Left, (16.0, 600, US));
    pen.text("敌方", right - 6.0, y + base(24.0, 16.0), Align::Right, (16.0, 600, THEM));
    pen.hairline(left, y + 28.0, right - left);
    y += 28.0 + pen.hair;
    let kind = |i: usize| a.get(i).or(e.get(i)).map(|p| &p.ship.kind);
    for i in 0..a.len().max(e.len()) {
        pen.section(ROWS[i.min(ROWS.len() - 1)]);
        if i > 0 && kind(i) != kind(i - 1) {
            pen.hairline(left, y, right - left);
            y += pen.hair;
        }
        for (enemy, p) in [(false, a.get(i)), (true, e.get(i))] {
            let Some(p) = p else { continue };
            let cell = Rect::new(if enemy { left + half + 20.0 } else { left }, y, half, 34.0);
            if v.hover == Some(Hit::Player(enemy, i)) || v.open == Some((enemy, i)) {
                pen.fill(cell.x, cell.y, cell.w, cell.h, 5.0, HOVER);
            }
            pen.hit(cell, Hit::Player(enemy, i));
            pen.tip(cell, "roster");
            seat(pen, m, p, enemy, cell, v.size.0 <= 800.0);
        }
        y += 34.0;
        if let Some((enemy, row)) = v.open
            && row == i
            && let Some(p) = if enemy { e.get(i) } else { a.get(i) }
        {
            y = detail(pen, m, p, v.prefs, y + 2.0) + 6.0;
        }
    }
    y += 10.0;
    pen.grow(card, y - top);
    y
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

/// One player in the table: ship, damage or 战犯, score. The enemy's half is mirrored. In a `narrow` window the names
/// need the room of the damage; the opened player still shows it.
fn seat(pen: &mut Pen, m: &Model, p: &Player, enemy: bool, cell: Rect, narrow: bool) {
    let did = did(m, p);
    let dead = matches!(weight(m, p), Some(None)) || did.is_some_and(|d| d.sunk.is_some());
    let or_dead = |color| if dead { DEAD } else { color };
    let line = cell.y + 5.0 + base(24.0, 16.0);
    // distances are counted from the cell's outer edge, where the ship's name is
    let place = |x: f32| if enemy { cell.right() - x } else { cell.x + x };
    let (outer, inner) = if enemy { (Align::Right, Align::Left) } else { (Align::Left, Align::Right) };

    let quiet = |text: &str| Some((text.to_string(), (16.0, 400, MUTE)));
    let mut is_seen = false;
    let score = match p.status.as_str() {
        "bot" => quiet("人机"),
        _ if p.waits("stats") => None, // a spinner
        "hidden" => match (!narrow).then(|| p.seen_text(true)).flatten() {
            Some(text) => {
                is_seen = true;
                Some((text, (16.0, 400, MUTE)))
            }
            None => quiet("隐藏"),
        },
        "not-found" => quiet("未找到"),
        "unavailable" => quiet("失败"),
        _ if p.is_bot() => quiet("挂机"),
        _ => p.score.map_or_else(|| quiet("–"), |s| Some((int(Some(s)), (16.0, 600, tone(s))))),
    };
    let end = cell.w - 6.0;
    let mut used = if let Some((text, (size, weight, color))) = score {
        let ink = (size, weight, or_dead(color));
        pen.text(&text, place(end), line, inner, ink);
        let w = pen.width(&text, ink);
        if is_seen {
            pen.tip(Rect::new(place(end).min(place(end - w)), cell.y + 5.0, w, 24.0), "seen");
        }
        w
    } else {
        pen.spin(place(end).min(place(end - 13.0)), line);
        13.0
    };
    if let Some(d) = did {
        used = used.max(40.0);
        let (end, ink) = (end - used - 8.0, (15.0, 400, or_dead(MUTE)));
        let line = cell.y + 5.75 + base(22.5, 15.0);
        if d.blame.is_some() {
            let w = pen.width("战犯", ink) + 10.0;
            let tag = Rect::new(place(end).min(place(end - w)), cell.y + 5.75, w, 22.5);
            pen.fill(tag.x, tag.y, tag.w, tag.h, 4.0, THEM);
            pen.tip(tag, "blame");
            pen.text("战犯", place(end - 5.0), line, inner, (15.0, 400, WHITE));
            used += w + 8.0;
        } else if let (false, Some(band)) = (narrow, d.band) {
            let text = dealt(d);
            let w = (pen.width(&text, (15.0, 600, WHITE)) + 12.0).max(52.0);
            let at = Rect::new(place(end).min(place(end - w)), cell.y + 5.75, w, 22.5);
            // [our, their] players' damage is short by what their victims lost without a name on it
            let faint = !d.exact && m.named.get(usize::from(enemy)).copied().flatten().is_some_and(|n| n < FAINT);
            pill(pen, &text, band, faint, at, line);
            pen.tip(at, "due");
            used += w + 8.0;
        } else if !narrow {
            pen.text(&dealt(d), place(end), line, inner, ink);
            used += pen.width(&dealt(d), ink) + 8.0;
        }
    }
    let ink = (16.0, if p.is_self { 700 } else { 400 }, or_dead(INK));
    let room = cell.w - 12.0 - 8.0 - used;
    let name = ellipsis(pen.measure, p.ship_name(pen.zh), room, Style::face(()), ink.0, ink.1);
    pen.styled(&name, place(6.0), line, outer, ink, TextStyle { strike: dead, ..Default::default() });
}

/// A good score; also the 转生 tag: not a beginner, not a star.
const GOOD: Color = Color::hex(0x137243, 1.0);

/// Score tone on white: weak, ordinary, good, very good.
fn tone(s: f64) -> Color {
    match s {
        s if s < 750.0 => WARN,
        s if s < 1350.0 => INK,
        s if s < 1750.0 => GOOD,
        _ => Color::hex(0x6a3cc4, 1.0),
    }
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
    if let Some(o) = &p.overall {
        let s = p.ship_stats.as_ref();
        add("本船场次", int(Some(s.map_or(0.0, |s| s.battles))));
        add("本船胜率", pct(s.and_then(|s| s.win_rate), 1));
        add("本船场均", wan(s.and_then(|s| s.avg_damage)));
        add("总场次", int(Some(o.battles)));
        add("总胜率", pct(Some(o.win_rate), 1));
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
            None => cells.push(("近7天", late("无数据"))),
        }
    }
    cells
}

/// The opened player under his row. Returns the bottom.
fn detail(pen: &mut Pen, m: &Model, p: &Player, prefs: Prefs, top: f32) -> f32 {
    let cells = cells(m, p, prefs);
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
    let (left, width) = (pen.pane.0 + 10.0, pen.pane.1 - pen.pane.0 - 20.0);
    let height = 20.0 + 24.0 + if why.is_some() { 30.0 } else { 0.0 } + cells.len().div_ceil(4) as f32 * 51.0;
    pen.fill(left, top, width, height, 5.0, HOVER);
    let (x, mut y) = (left + 12.0, top + 10.0);
    let f = &p.flags;
    let tags: Vec<_> = [
        (f.novice, "新手", WARN, "tag_novice"),
        (f.reroll, "转生", GOOD, "tag_reroll"),
        (f.low_tier_monster, "低级炸鱼怪", WARN, "tag_monster"),
        (f.division_carried, "靠车队", THEM, "tag_carried"),
    ]
    .into_iter()
    .filter(|t| t.0)
    .map(|(_, text, color, tip)| (text, (16.0, 600, color), tip))
    .collect();
    let room = tags.iter().map(|&(text, ink, _)| 8.0 + pen.width(text, ink)).sum::<f32>();
    let mut at = x + pen.ell(&p.name, x, y + base(24.0, 16.0), width - 24.0 - room, Align::Left, (16.0, 600, INK));
    for (text, ink, tip) in tags {
        at += 8.0;
        let w = pen.width(text, ink);
        pen.text(text, at, y + base(24.0, 16.0), Align::Left, ink);
        pen.tip(Rect::new(at, y, w, 24.0), tip);
        at += w;
    }
    y += 30.0;
    if let Some(why) = why {
        let w = pen.ell(&why, x, y + base(24.0, 16.0), width - 24.0, Align::Left, (16.0, 400, MUTE));
        if seen_tip {
            pen.tip(Rect::new(x, y, w, 24.0), "seen");
        }
        y += 30.0;
    }
    for (i, (name, value)) in cells.iter().enumerate() {
        let (x, y) = (x + (width - 12.0) / 4.0 * (i % 4) as f32, y + 51.0 * (i / 4) as f32);
        pen.text(name, x, y + base(19.5, 15.0), Align::Left, (15.0, 400, MUTE));
        let tip = match *name {
            "剩余血量" | "本局伤害" | "本局经验" | "沉没时间" | "同水平沉于" | "同水平伤害" | "同期沉没经验" => "detail_battle",
            "按他平时" | "按同船平均" | "应得经验" | "表现" => "due",
            "人品" => "detail_karma",
            n if n.starts_with("本船") => "detail_ship",
            n if n.starts_with("近7天") => "detail_recent",
            _ => "detail_account",
        };
        pen.tip(Rect::new(x - 6.0, y - 2.0, (width - 12.0) / 4.0, 51.0), tip);
        match value {
            Some(value) => pen.text(value, x, y + 19.5 + base(25.5, 17.0), Align::Left, (17.0, 600, INK)),
            None => pen.spin(x, y + 19.5 + base(25.5, 17.0)),
        }
        // the account-wide numbers of a 低级炸鱼怪 were farmed in low tiers; in a narrow window his tag alone says it
        if let (true, "总胜率" | "PR", Some(value)) = (p.flags.low_tier_monster, *name, value) {
            let (at, ink) = (x + pen.width(value, (17.0, 600, INK)) + 3.0, (15.0, 400, WARN));
            let w = pen.width("(虚高)", ink);
            if at + w <= x + (width - 12.0) / 4.0 - 6.0 {
                pen.text("(虚高)", at, y + 19.5 + base(25.5, 15.0), Align::Left, ink);
                pen.tip(Rect::new(at, y + 19.5, w, 25.5), "inflated");
            }
        }
    }
    top + height
}
