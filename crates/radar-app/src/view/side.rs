//! The left column and the mini panel: their colour says how the battle stands.
use super::*;

/// The first two minutes of a running battle, for the mini panel's opening MM pill.
fn opening(m: &Model) -> Option<&Own> {
    m.frame.as_ref().filter(|_| m.past.is_none() && !m.ended && !live_p(m))?.own.as_ref()
}
/// The pre-battle chance, in this column and on 数据 (user, 2026-12-15: "开局预判"; 2026-12-16: "开局预判胜率"). The
/// history's column is headed 开局预判 still: its widths are set to that head.
pub(super) const FORECAST: &str = "开局预判胜率";
/// Said while a battle has a ship no table has (`radar_core::battle::stand_ins`).
pub(super) const STAND_IN: &str = "当前为未识别舰船，已用相似船数据进行替换";
/// What the big figure is called during the opening (< 2:00, non-clan, once `own` is known).
const OPENING: &str = "分房优劣";
/// What the big figure is called from 2:00 on (user, 2026-12-17: "2 加").
const LIVE: &str = "实时胜率";
/// WG偏心率 under the big figure, the whole battle long (user, 2026-12-17: "红绿灰中等的数字显示分房优劣", "分房+32
/// 分房优势"): a score of ±100 without a % sign, so that it is not read as a win chance.
pub(super) fn lean_score(without: f64) -> (String, Side) {
    let v = ((without - 0.5) * 200.0).round();
    let text = if v == 0.0 { "0".into() } else { format!("{}{}", if v < 0.0 { "−" } else { "+" }, v.abs()) };
    (text, verdict(Some(without)).1)
}
/// The mini panel's short label for WG偏心率: the 11-tier verdict words with ±80+ mapped to 天胡 / 天崩 so it stays
/// two chars and fits opening MM instead of 胜券在握 / 大势已去.
pub(super) fn lean_word(without: f64) -> &'static str {
    match verdict(Some(without)).0 {
        "胜券在握" => "天胡",
        "大势已去" => "天崩",
        w => w,
    }
}
/// The left column's 11-tier label for WG偏心率.
fn lean_label(without: f64) -> &'static str {
    match lean_word(without) {
        "胶着" => "分房胶着",
        "微优" => "微优分房",
        "小优" => "小优分房",
        "顺风" => "顺风分房",
        "大优" => "大优分房",
        "天胡" => "天胡分房",
        "微劣" => "微劣分房",
        "小劣" => "小劣分房",
        "逆风" => "逆风分房",
        "大劣" => "大劣分房",
        _ => "天崩分房",
    }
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
/// Opening phase where 分房优劣 takes the big figure and 开局预判胜率 moves underneath:
/// running non-clan battle before 2:00 once `own` is known.
fn opening_lean(m: &Model) -> Option<&Own> {
    opening(m).filter(|_| !unforecast(m))
}
/// The big figure: 分房优劣 during the opening (< 2:00, non-clan, once `own` is known), win chance otherwise.
fn figure(m: &Model, use_j04: bool) -> String {
    if unforecast(m) {
        return "–".into();
    }
    if let Some(o) = opening_lean(m) {
        return lean_score(o.without).0;
    }
    pct(display_chance_now(m, use_j04).map(|p| p * 100.0), 0)
}
/// How the battle stands, in words: by the big figure.
fn now(m: &Model, use_j04: bool) -> (&'static str, Side) {
    match &m.battle {
        None => ("等待对局", Side::Even),
        _ if m.ended => ("已结束", Side::Even),
        _ if unforecast(m) => ("不预判", Side::Even),
        _ => match opening_lean(m) {
            Some(o) => (lean_word(o.without), lean_score(o.without).1),
            None => verdict(display_chance_now(m, use_j04)),
        },
    }
}
/// The chance the damage goal goes by: the forecast until 2:00, the live chance after.
fn chance_now(m: &Model) -> Option<f64> {
    if live_p(m) { m.p() } else { m.forecast().or_else(|| m.p()) }
}
/// Display-only chance for headline & verdict: uses J04 when active and enabled, leaving `chance_now()` intact for goals/risk.
fn display_chance_now(m: &Model, use_j04: bool) -> Option<f64> {
    if live_p(m) { m.display_p_for(use_j04) } else { m.display_forecast_for(use_j04).or_else(|| m.display_p_for(use_j04)) }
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

fn block_est(est: i32) -> String {
    match crate::lang::now() {
        Lang::En | Lang::Ja => format!("~{}k", (f64::from(est) / 1000.0).round() as i64),
        Lang::Zh | Lang::Tw => format!("估{:.1}w", f64::from(est) / 1e4),
    }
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
    let use_j04 = v.prefs.new_win_model;
    let mut pen = Pen::new(v, measure);
    let (text, side) = match m.past {
        Some((Some(o), _)) => outcome(o),
        Some((None, _)) => ("已结束", Side::Even),
        None => now(m, use_j04),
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
        let p = figure(m, use_j04);
        pen.text(&p, x, line, Align::Left, white(32.0, 600));
        at += pen.width(&p, white(32.0, 600)) + 8.0;
    }
    // Top-right controls: when unlocked, padlock + 主窗 + ×; when locked, only the padlock remains clickable.
    let (mut lock, top) = (right - 16.0, pad + (head - 16.0) / 2.0);
    if !v.locked {
        let close_w = 20.0;
        let close_r = Rect::new(right - close_w + 2.0, pad + (head - 22.0) / 2.0, close_w, 22.0);
        if v.hover == Some(Hit::MiniClose) {
            pen.fill(close_r.x, close_r.y, close_r.w, close_r.h, 4.0, Color { a: 0.22, ..WHITE });
        }
        let (cx, cy, d) = (close_r.x + close_r.w / 2.0, close_r.y + close_r.h / 2.0, 3.6);
        pen.item(Kind::Line { points: vec![(cx - d, cy - d), (cx + d, cy + d)], width: 1.6, color: WHITE, dash: None });
        pen.next();
        pen.item(Kind::Line { points: vec![(cx + d, cy - d), (cx - d, cy + d)], width: 1.6, color: WHITE, dash: None });
        pen.next();
        pen.hit(close_r, Hit::MiniClose);

        let (ink, small) = (white(13.0, 500), pad + base(head, 13.0));
        let w = pen.width("主窗", ink);
        let main_right = close_r.x - 6.0;
        let main_r = Rect::new(main_right - w - 4.0, pad + (head - 22.5) / 2.0, w + 8.0, 22.5);
        if v.hover == Some(Hit::Restore) {
            pen.fill(main_r.x, main_r.y, main_r.w, main_r.h, 4.0, Color { a: 0.22, ..WHITE });
        }
        pen.text("主窗", main_right, small, Align::Right, ink);
        pen.hit(main_r, Hit::Restore);
        lock = main_r.x - 6.0 - 16.0;
    }
    let lock_hit = Rect::new(lock - 4.0, top - 4.0, 24.0, 24.0);
    if v.hover == Some(Hit::Lock) {
        pen.fill(lock_hit.x, lock_hit.y, lock_hit.w, lock_hit.h, 4.0, Color { a: 0.22, ..WHITE });
    }
    pen.fill(lock + 2.5, top + 7.2, 11.0, 7.8, 1.5, WHITE);
    let icon = if v.locked { Icon::Locked } else { Icon::Unlocked };
    pen.item(Kind::Icon { icon, rect: Rect::new(lock, top, 16.0, 16.0), color: WHITE, rotation: 0.0 });
    pen.hit(lock_hit, Hit::Lock);
    let room = (lock - 6.0 - at).max(0.0);
    if let Some(o) = opening_lean(m) {
        if let Some(fc) = m.display_forecast_for(use_j04) {
            pen.ell(lean_label(o.without), at, pad + 3.0 + base(17.0, 14.0), room, Align::Left, white(14.0, 700));
            let (fc_word, fc_side) = verdict(Some(fc));
            let fc_text = pct(Some(fc * 100.0), 0);
            let fc_pts = ((fc - 0.5) * 200.0).round().abs();
            let (pill_top, pill_h) = (pad + 23.0, 17.0);
            let key_ink = (11.0, 400, Color { a: 0.82, ..WHITE });
            let word_ink = (11.5, 700, pill(fc_side));
            let num_ink = (12.0, 700, pill(fc_side));
            let (w_key, w_word, w_num) = (pen.width("胜率", key_ink), pen.width(fc_word, word_ink), pen.width(&fc_text, num_ink));
            let w_full = 5.0 + w_key + 4.0 + w_word + 2.0 + w_num + 5.0;
            let show_word = w_full <= room;
            let pill_w = if show_word { w_full } else { 5.0 + w_key + 4.0 + w_num + 5.0 };
            let emph = fc_side != Side::Even && (fc_side != side || fc_pts >= 40.0);
            pen.fill(at, pill_top, pill_w, pill_h, 4.0, Color { a: if emph { 0.68 } else { 0.38 }, ..PANE });
            if emph {
                pen.item(Kind::Border { rect: Rect::new(at, pill_top, pill_w, pill_h), radius: 4.0, color: Color { a: 0.78, ..pill(fc_side) }, width: 1.0 });
                pen.next();
            }
            let p_line = pill_top + base(pill_h, 12.0);
            let mut px = at + 5.0;
            pen.text("胜率", px, p_line, Align::Left, key_ink);
            px += w_key + 4.0;
            if show_word {
                pen.text(fc_word, px, p_line, Align::Left, word_ink);
                px += w_word + 2.0;
            }
            pen.text(&fc_text, px, p_line, Align::Left, num_ink);
        } else {
            pen.ell(lean_label(o.without), at, line, room, Align::Left, white(16.0, 600));
        }
    } else {
        pen.ell(text, at, line, room, Align::Left, white(16.0, 600));
    }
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
                        let fade = anim::ease_at(&anim::ALERT_PULSE, v.fx.alert % ALERT_PULSE.1, ALERT_PULSE.1);
                        pen.fill(pad, top, band_w, h, 4.0, Color { a: 0.55 * (1.0 - fade), ..ALERT });
                    }
                    let right_text = format!("{} {}", crate::lang::t(why), crate::lang::t(&figure));
                    let left_text = crate::lang::fmt(if a.ally { "我方 {}" } else { "敌方 {}" }, &[p.ship_name(v.prefs.zh)]);
                    let room = (right - x - pen.wide(&right_text, ink) - 8.0).max(0.0);
                    pen.cut(&left_text, x, line, room, Align::Left, ink);
                    pen.put(&right_text, right, line, Align::Right, ink);
                }
                // a player's damage on the colour of his showing, the roster's block; settled, the replay's (user,
                // 2026-12-17: "加个组队队友实时打出的伤害"; "结算之后也有修正")
                Band::Mate1 | Band::Mate2 => {
                    let Some(p) = mates.get(usize::from(band == Band::Mate2)).copied() else { continue };
                    ground(&mut pen, top, h, band_w, 0.5);
                    let d = roster::did(m, p);
                    let est = if d.is_some_and(|d| d.exact) {
                        None
                    } else {
                        p.account_id.as_deref().and_then(|a| a.parse::<i64>().ok()).and_then(|a| m.damage_est(a))
                    };
                    let block = Rect::new(right + 6.0 - 62.0, top + 3.0, 62.0, h - 6.0);
                    let at = block.y + base(block.h, 15.0);
                    match (d, est) {
                        (Some(d), Some(est)) if d.sunk.is_some() => {
                            pen.fill(block.x, block.y, block.w, block.h, 4.0, roster::SUNK);
                            pen.put(&block_est(est), block.x + block.w / 2.0, at, Align::Center, (15.0, 600, WHITE));
                        }
                        (_, Some(est)) => pen.put(&block_est(est), right, line, Align::Right, small),
                        (Some(d), None) if d.sunk.is_some() => {
                            pen.fill(block.x, block.y, block.w, block.h, 4.0, roster::SUNK);
                            pen.text(&roster::block_wan(d), block.x + block.w / 2.0, at, Align::Center, (15.0, 600, WHITE));
                        }
                        (Some(d), None) => match d.band {
                            Some(band) => roster::pill(&mut pen, &roster::block_wan(d), band, false, block, at),
                            None => pen.text(&roster::block_wan(d), right, line, Align::Right, small),
                        },
                        (None, None) => pen.text("–", right, line, Align::Right, small),
                    }
                    let room = block.x - 8.0 - x;
                    let ship = crate::lang::t(p.ship_name(v.prefs.zh));
                    let label = format!("{ship} {}", p.shown_name());
                    let dead = d.is_some_and(|d| d.sunk.is_some());
                    pen.cut(&label, x, line, room, Align::Left, (15.0, 600, if dead { Color { a: 0.55, ..WHITE } } else { WHITE }));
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
    if !v.locked {
        let grip = Color { a: 0.38, ..WHITE };
        let (rx, by) = (v.size.0 - 3.0, v.size.1 - 3.0);
        for d in [4.5f32, 8.5] {
            pen.item(Kind::Line { points: vec![(rx - d, by), (rx, by - d)], width: 1.2, color: grip, dash: None });
            pen.next();
        }
    }
    Page { scene: Scene { height: v.size.1, items: pen.items }, hits: pen.hits, tips: Vec::new(), spinning: false, wanted: mini_size(&v.prefs.mini).1, pane: None, list: None, rows: None, ships: None, log: None, side: None, heights: [0.0; 2], has_bar: false, nav_bar: None }
}

fn compact_warns(m: &Model) -> (Vec<String>, bool) {
    let Some(b) = m.battle.as_ref() else {
        return (Vec::new(), false);
    };
    let stand_in = b.allies.players.iter().chain(&b.enemies.players).any(|p| p.ship.stand_in.is_some());
    let mut warns = Vec::new();
    if stand_in {
        warns.push(crate::lang::t(STAND_IN).into_owned());
    }
    if b.mode == "ranked" {
        warns.push(crate::lang::t("排位为未开发功能，可能不准").into_owned());
    } else if b.mode == "clan" {
        warns.push(crate::lang::t("军团战只看实况").into_owned());
    }
    (warns, stand_in)
}

/// Height of the compact top summary bar when `is_compact` holds.
pub(super) fn compact_h(m: &Model) -> f32 {
    if m.battle.is_none() {
        48.0
    } else if compact_warns(m).0.is_empty() {
        74.0
    } else {
        94.0
    }
}

/// Compact top summary bar for narrow-portrait / narrow-strip windows: winrate, lean, paper share, and damage goal.
pub(super) fn compact_bar(pen: &mut Pen, m: &Model, w: f32, y: f32, fx: Fx, use_j04: bool) {
    let bar_h = compact_h(m);
    let all = m.battle.as_ref().map_or(0, |b| b.everyone().count());
    let left = m.battle.as_ref().map_or(0, |b| b.everyone().filter(|p| p.waits("stats")).count());
    let loading = left > 0 && m.p().is_none();
    let (text, side) = match m.past {
        Some((Some(o), _)) => outcome(o),
        _ if loading => ("查水表中", Side::Even),
        _ => now(m, use_j04),
    };
    pen.section("side-ground");
    pen.fill(0.0, y, w, bar_h, 0.0, blend(fx.side_from, ground(side), anim::ease_at(&anim::SIDE_COLOR, fx.side, anim::SIDE_COLOR_D)));
    pen.section("side");
    let (pad_x, right) = (18.0, w - 18.0);
    if m.battle.is_none() {
        pen.text(text, pad_x, y + base(bar_h, 18.0), Align::Left, (18.0, 600, WHITE));
        return;
    }
    // Row 1: winrate + verdict on the left, matchmaking lean pill on the right.
    let big = if loading { format!("{}/{all}", all - left) } else { figure(m, use_j04) };
    let big_ink = (24.0, 700, WHITE);
    let word_ink = (15.0, 600, WHITE);
    pen.text(&big, pad_x, y + 6.0 + base(30.0, 24.0), Align::Left, big_ink);
    let wx = pad_x + pen.width(&big, big_ink) + 8.0;
    pen.text(text, wx, y + 6.0 + base(30.0, 15.0), Align::Left, word_ink);
    let left_end = wx + pen.width(text, word_ink);
    let opening_mm = (!loading).then(|| opening_lean(m)).flatten();
    if !loading && (opening_mm.is_some() || display_chance_now(m, use_j04).is_some() || unforecast(m)) {
        let tip = if unforecast(m) {
            "clan"
        } else if m.past.is_some() {
            "chance_past"
        } else if live_p(m) {
            "chance"
        } else if opening_mm.is_some() {
            "without"
        } else {
            "forecast"
        };
        pen.tip(Rect::new(pad_x, y + 4.0, (left_end - pad_x).max(40.0), 32.0), tip);
    }
    let right_pill: Option<(&str, String, Side, &str, bool, f64, &str)> = if opening_mm.is_some() {
        m.display_forecast_for(use_j04).map(|fc| {
            let (fc_word, fc_side) = verdict(Some(fc));
            ("胜率", pct(Some(fc * 100.0), 0), fc_side, fc_word, true, ((fc - 0.5) * 200.0).round().abs(), "forecast")
        })
    } else if !loading && !unforecast(m) {
        m.frame.as_ref().and_then(|f| f.own.as_ref()).map(|o| {
            let (score, lside) = lean_score(o.without);
            ("分房", score, lside, lean_label(o.without), !live_p(m), ((o.without - 0.5) * 200.0).round().abs(), "without")
        })
    } else {
        None
    };
    if let Some((key_label, score, p_side, word, show_word, pts, tip)) = right_pill {
        let (key, num) = ((12.0, 400, Color { a: 0.85, ..WHITE }), (14.5, 700, pill(p_side)));
        let kw = pen.width(key_label, key);
        let sw = pen.width(&score, num);
        let avail = (right - left_end - 8.0).max(0.0);
        let emph = show_word && p_side != Side::Even && (p_side != side || pts >= 40.0);
        let w_ink = if emph { (12.5, 600, pill(p_side)) } else { (12.5, 400, WHITE) };
        let ww = if show_word { pen.width(word, w_ink) } else { 0.0 };
        let pad_l = if emph { 10.0 } else { 8.0 };
        let full_w = pad_l + kw + 4.0 + sw + 8.0 + ww + 8.0;
        let compact_w = 7.0 + kw + 4.0 + sw + 7.0;
        let (with_word, pw) = if show_word && full_w <= avail {
            (true, full_w)
        } else {
            (false, compact_w)
        };
        if pw <= avail {
            let px = right - pw;
            let py = y + 9.0;
            pen.fill(px, py, pw, 24.0, 5.0, Color { a: if emph { 0.54 } else { 0.40 }, ..PANE });
            if emph {
                let bar_color = match p_side {
                    Side::Enemy => Color::hex(0xff6b63, 1.0),
                    Side::Ally => Color::hex(0x5be39b, 1.0),
                    Side::Even => pill(Side::Even),
                };
                pen.fill(px, py, 3.0, 24.0, 2.0, bar_color);
            }
            let kx = px + if emph { 10.0 } else { 7.0 };
            pen.text(key_label, kx, py + base(24.0, 12.0), Align::Left, key);
            pen.text(&score, kx + kw + 4.0, py + base(24.0, 14.5), Align::Left, num);
            if with_word {
                pen.text(word, right - 8.0, py + base(24.0, 12.5), Align::Right, w_ink);
            }
            pen.tip(Rect::new(px, py, pw, 24.0), tip);
        }
    }
    // Subtle divider between Row 1 and Row 2.
    pen.fill(pad_x, y + 38.0, right - pad_x, 1.0, 0.0, Color { a: 0.14, ..WHITE });
    // Row 2: paper share on the left, required damage / progress % + bar on the right.
    let own = m.frame.as_ref().and_then(|f| f.own.as_ref()).filter(|_| !loading);
    let goal_info = own.and_then(|o| o.goal(chance_now(m)).map(|g| (o, g))).map(|(o, goal)| {
        let fought = m.frame.as_ref().is_some_and(|f| f.sec.unwrap_or(0.0) >= 120.0);
        match goal {
            Goal::Done => (crate::lang::t("已稳").into_owned(), GOLD, Some(1.0)),
            Goal::Even(l) | Goal::Sure(l) => {
                let done = fought.then(|| o.done() / l);
                let made = done.is_some_and(|d| d >= 1.0);
                let prefix = if matches!(goal, Goal::Sure(_)) {
                    if made { "稳赢已达标" } else { "稳赢至少打" }
                } else if made {
                    "五五开已达标"
                } else {
                    "五五开至少打"
                };
                let prefix_t = crate::lang::t(prefix);
                let label = match done {
                    Some(d) if made => format!("{prefix_t} {:.0}%", d * 100.0),
                    Some(d) => format!("{prefix_t} {} ({:.0}%)", wan(Some(l)), d * 100.0),
                    None => format!("{prefix_t} {}", wan(Some(l))),
                };
                (label, if made { GOLD } else { WHITE }, done.map(|d| (d as f32).clamp(0.0, 1.0)))
            }
        }
    });
    let mut share_end = pad_x;
    if let Some(o) = own {
        let share_label = crate::lang::t(if o.division { "车队纸面分量" } else { "我的纸面分量" });
        let share_val = paper(o);
        let label_ink = (12.5, 400, Color { a: 0.85, ..WHITE });
        let val_ink = (14.5, 700, WHITE);
        let total_w = right - pad_x;
        let max_share_w = if goal_info.is_some() { total_w * 0.52 } else { total_w };
        let val_w = pen.width(&share_val, val_ink);
        let label_room = (max_share_w - val_w - 6.0).max(0.0);
        let line_y = y + 42.0 + base(24.0, 14.5);
        let drawn_lw = pen.ell(&share_label, pad_x, line_y, label_room, Align::Left, label_ink);
        let vx = pad_x + drawn_lw + if drawn_lw > 0.0 { 6.0 } else { 0.0 };
        pen.text(&share_val, vx, line_y, Align::Left, val_ink);
        share_end = vx + val_w;
        pen.tip(Rect::new(pad_x, y + 40.0, (share_end - pad_x).max(40.0), 28.0), "carry");
    }
    if let Some((gtext, gcolor, frac)) = &goal_info {
        let room = (right - share_end - 8.0).max(0.0);
        if room > 40.0 {
            let ink = (13.0, 600, *gcolor);
            let gw = pen.ell(gtext, right, y + 41.0 + base(18.0, 13.0), room, Align::Right, ink);
            let mut bar_left = right - gw;
            if let Some(f) = *frac {
                let bar_w = gw.max(64.0).min(room);
                let bx = right - bar_w;
                let by = y + 63.0;
                pen.fill(bx, by, bar_w, 4.0, 2.0, Color { a: 0.28, ..WHITE });
                if f > 0.0 {
                    pen.fill(bx, by, (bar_w * f).max(4.0), 4.0, 2.0, *gcolor);
                }
                bar_left = bar_left.min(bx);
            }
            pen.tip(Rect::new(bar_left, y + 40.0, right - bar_left, 28.0), "goal");
        }
    }
    let (warns, stand_in) = compact_warns(m);
    if !warns.is_empty() {
        let joined = warns.join(" · ");
        let color = if stand_in { ALERT } else { WHITE };
        pen.ell(&joined, pad_x, y + 72.0 + base(18.0, 12.5), right - pad_x, Align::Left, (12.5, 400, color));
    }
}

/// The left column's colour for `m`, where its change of colour starts from.
pub fn side_color(m: &Model, use_j04: bool) -> u32 {
    let side = match m.past {
        Some((Some(o), _)) => outcome(o).1,
        _ => now(m, use_j04).1,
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
pub(super) fn standing(pen: &mut Pen, m: &Model, bottom: f32, v: &View, fx: Fx) -> Option<Bar> {
    let (x, right) = (20.0, SIDE - 20.0);
    let white = |size| (size, 600, WHITE);
    let plain = |size| (size, 400, WHITE);
    // the forecast needs every player's stats: until then count them in
    let all = m.battle.as_ref().map_or(0, |b| b.everyone().count());
    let left = m.battle.as_ref().map_or(0, |b| b.everyone().filter(|p| p.waits("stats")).count());
    let loading = left > 0 && m.p().is_none();
    let use_j04 = v.prefs.new_win_model;
    // a battle from the history is named by how it ended; the number stays the pre-battle forecast
    let (text, side) = match m.past {
        Some((Some(o), _)) => outcome(o),
        _ if loading => ("查水表中", Side::Even),
        _ => now(m, use_j04),
    };
    pen.section("side-ground");
    pen.fill(0.0, 0.0, SIDE, bottom, 0.0, blend(fx.side_from, ground(side), anim::ease_at(&anim::SIDE_COLOR, fx.side, anim::SIDE_COLOR_D)));
    pen.section("side");
    // a long judge ("Waiting for match") gets smaller to fit the column, down to 18
    let Some(b) = &m.battle else {
        let size = (27.0 * (right - x) / pen.width(text, white(27.0))).clamp(18.0, 27.0);
        pen.text(text, x, 24.0 + base(36.0, 30.0), Align::Left, white(size));
        return None;
    };
    let opening_mm = (!loading).then(|| opening_lean(m)).flatten();
    // Dark strip underneath: forecast win chance during opening (< 2:00), WG偏心率 otherwise (e.g. past battle with `own`)
    let strip: Option<(&str, String, Side, &str, f64, &str)> = if opening_mm.is_some() {
        m.display_forecast_for(use_j04).map(|fc| {
            let (fc_word, fc_side) = verdict(Some(fc));
            let fc_text = pct(Some(fc * 100.0), 0);
            let fc_pts = ((fc - 0.5) * 200.0).round().abs();
            ("胜率", fc_text, fc_side, fc_word, fc_pts, "forecast")
        })
    } else if !loading && !unforecast(m) && !live_p(m) {
        m.frame.as_ref().and_then(|f| f.own.as_ref()).map(|o| {
            let (score, lean_side) = lean_score(o.without);
            ("分房", score, lean_side, lean_label(o.without), ((o.without - 0.5) * 200.0).round().abs(), "without")
        })
    } else {
        None
    };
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
                        _ => (
                            label,
                            done.map_or(String::new(), |_| {
                                let need = wan(Some((l - o.done()).max(0.0)));
                                if o.division { format!("车队还要打 {need}") } else { format!("个人还要打 {need}") }
                            }),
                        ),
                    };
                    lines.push((label.into(), String::new(), figure, small, done.map(|d| (d / 100.0).min(1.0) as f32), "goal"));
                }
            }
        }
    }
    let short = bottom <= 500.0;
    let scroll_all = bottom <= 440.0;
    let line_height = |small: &str, bar: Option<f32>| match (small.is_empty(), bar.is_some()) {
        (true, false) => {
            if short { 38.0 } else { 46.6 }
        }
        (false, false) | (true, true) => {
            if short { 58.0 } else { 69.1 }
        }
        (false, true) => {
            if short { 76.0 } else { 89.5 }
        }
    };
    let clock = match &m.frame {
        Some(Live { sec: Some(sec), my_team, score, .. }) if *sec > 0.0 => {
            let my = my_team.unwrap_or(0);
            let of = |team: usize| score.get(team).copied().flatten().map_or("–".into(), |s| s.to_string());
            format!("{}　{} : {}", mmss(*sec), of(my), of(1 - my.min(1)))
        }
        // the title on top says what the figure is (a clan battle has none: no forecast)
        _ => String::new(),
    };
    // in a low window the clock stands beside the map, unless the map's name is too long for that (the English ones)
    let map = map_name(&b.map, pen.maps);
    let beside = short && pen.width(&map, plain(18.0)) + pen.width(&clock, plain(18.0)) + 12.0 <= right - x;
    let foot = bottom - if short { 12.0 } else { 20.0 } - if beside { 27.0 } else { 54.0 };
    let header_h = if strip.is_some() { 150.0 } else { 116.0 };
    let scroll_top = if scroll_all { 0.0 } else { header_h };
    let display_curve = m.display_curve_for(use_j04);
    let j04_curve = use_j04 && m.past.is_none() && m.joint.as_ref().is_some_and(|j| j.active && !j.curve.is_empty());
    let curve = thin(&display_curve);
    let stop = curve.last().map_or(0.0, |c| c.0);
    let end = m.past.and_then(|p| p.1).unwrap_or(0.0).max(stop).max(1.0);
    let broke_off = curve.len() > 1 && end - stop > 15.0;
    let notices_h = (usize::from(b.mode == "ranked")
        + usize::from(b.allies.players.iter().chain(&b.enemies.players).any(|p| p.ship.stand_in.is_some()))
        + usize::from(b.mode == "clan")) as f32
        * 30.5;
    let under = lines.iter().map(|l| line_height(&l.3, l.4)).sum::<f32>()
        + if broke_off { 30.5 } else { 0.0 }
        + if risk.is_some() { 30.5 } else { 0.0 };
    let avail_h = (foot - if short { 6.0 } else { 12.0 } - scroll_top).max(0.0);
    let curve_h = if curve.len() > 1 {
        let gap = if short { 14.0 } else { 28.0 };
        (avail_h - (if scroll_all { header_h } else { 0.0 }) - notices_h - gap - under - if short { 6.0 } else { 12.0 }).clamp(if short { 44.0 } else { 70.0 }, 130.0)
    } else {
        0.0
    };
    let body_h = notices_h
        + if curve.len() > 1 {
            (if short { 14.0 } else { 28.0 }) + curve_h
        } else {
            0.0
        }
        + under
        + 8.0;
    let content_h = if scroll_all { header_h + body_h } else { body_h };
    let area = Rect::new(0.0, scroll_top, SIDE, avail_h);
    let mut at = v.side;
    let bar = Bar::new(area, content_h, &mut at);
    let prev_clip = pen.clip;
    if scroll_all {
        pen.clip = area;
        pen.item(Kind::PushClip { rect: area, radius: 0.0 });
    }
    let dy = if scroll_all { -at.offset() } else { 0.0 };
    // the user's layout (2026-12-17): what the figure is, small, on top; the figure with its word beside it; WG偏心率
    // under them. A battle from the history keeps the forecast and is named by how it ended.
    let title = if loading {
        None
    } else if unforecast(m) {
        Some("军团战")
    } else if live_p(m) {
        Some(LIVE)
    } else if opening_mm.is_some() {
        Some(OPENING)
    } else {
        display_chance_now(m, use_j04).map(|_| FORECAST)
    };
    let live_anchor = m.frame.as_ref().and_then(|f| f.own.as_ref()).filter(|_| !loading && !unforecast(m) && live_p(m) && !m.ended && m.past.is_none()).map(|o| lean_score(o.without));
    let mut title_room = right - x;
    let mut live_anchor_rect = None;
    if let Some((score, lean_side)) = &live_anchor {
        let anchor_text = crate::lang::fmt("开局分房 {}", &[score]);
        let anchor_ink = (12.0, 600, pill(*lean_side));
        let aw = pen.wide(&anchor_text, anchor_ink) + 12.0;
        let pill_rect = Rect::new(right - aw, 18.0 + dy, aw, 20.0);
        pen.fill(pill_rect.x, pill_rect.y, pill_rect.w, pill_rect.h, 4.0, Color { a: 0.36, ..PANE });
        pen.put(&anchor_text, right - 6.0, pill_rect.y + base(pill_rect.h, 12.0), Align::Right, anchor_ink);
        live_anchor_rect = Some(pill_rect);
        title_room = (pill_rect.x - 6.0 - x).max(0.0);
    }
    if let Some(title) = title {
        pen.ell(title, x, 16.0 + dy + base(24.0, 16.0), title_room, Align::Left, plain(16.0));
    }
    let big = if loading { format!("{}/{all}", all - left) } else { figure(m, use_j04) };
    // the word takes what the figure leaves, down to 18 (胜券在握), then the figure gets smaller
    let (gap, line) = (14.0, 40.0 + dy + base(74.0, 66.0));
    let wide = pen.width(&big, white(66.0));
    let word = (27.0 * (right - x - gap - wide) / pen.width(text, white(27.0))).clamp(18.0, 27.0);
    let room = right - x - gap - pen.width(text, white(word));
    let size = (66.0 * room / wide).min(66.0);
    pen.styled(&big, x, line, Align::Left, white(size), TextStyle { spacing: -size / 100.0, ..Default::default() });
    pen.text(text, right, line, Align::Right, white(word));
    if !loading && (opening_mm.is_some() || display_chance_now(m, use_j04).is_some() || unforecast(m)) {
        let tip = if unforecast(m) {
            "clan"
        } else if m.past.is_some() {
            "chance_past"
        } else if live_p(m) {
            "chance"
        } else if opening_mm.is_some() {
            "without"
        } else {
            "forecast"
        };
        pen.tip(Rect::new(0.0, 16.0 + dy, SIDE, 98.0), tip);
    }
    if let Some(r) = live_anchor_rect {
        pen.tip(r, "without");
    }
    // Dark strip underneath: forecast win chance during opening (< 2:00), WG偏心率 otherwise (e.g. past battle with `own`)
    if let Some((key_label, score, strip_side, word, pts, tip)) = &strip {
        let (top, h) = (118.0 + dy, 30.0);
        let opposes = *strip_side != Side::Even && *strip_side != side;
        let emph = *strip_side != Side::Even && (opposes || *pts >= 40.0);
        pen.fill(x, top, right - x, h, 6.0, Color { a: if emph { 0.54 } else { 0.40 }, ..PANE });
        if emph {
            let bar_color = match strip_side {
                Side::Enemy => Color::hex(0xff6b63, 1.0),
                Side::Ally => Color::hex(0x5be39b, 1.0),
                Side::Even => pill(Side::Even),
            };
            pen.fill(x, top, 3.5, h, 2.0, bar_color);
        }
        let (key, num) = ((14.0, 400, Color { a: 0.85, ..WHITE }), (20.0, 700, pill(*strip_side)));
        let kx = x + 10.0;
        let kw = pen.width(key_label, key);
        let nw = pen.width(score, num);
        pen.text(key_label, kx, top + base(h, 20.0), Align::Left, key);
        pen.text(score, kx + kw + 5.0, top + base(h, 20.0), Align::Left, num);
        let word_ink = if emph { (14.5, 600, pill(*strip_side)) } else { (15.0, 400, WHITE) };
        let word_room = (right - 8.0 - (kx + kw + 5.0 + nw + 6.0)).max(0.0);
        pen.ell(word, right - 8.0, top + base(h, 20.0), word_room, Align::Right, word_ink);
        pen.tip(Rect::new(x, top, right - x, h), tip);
    }
    if !scroll_all {
        pen.clip = area;
        pen.item(Kind::PushClip { rect: area, radius: 0.0 });
    }
    let mut y = if scroll_all { header_h + dy } else { scroll_top - at.offset() };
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
    // a past battle is drawn over its whole length, so a recording that started late or broke off leaves that part empty
    if curve.len() > 1 {
        y += if short { 14.0 } else { 28.0 };
        pen.section("curve");
        draw_curve(pen, &curve, end, Rect::new(x, y, right - x, curve_h), &told(&m.swings, usize::MAX).0, ground(side), j04_curve);
        pen.tip(Rect::new(x, y, right - x, curve_h), "curve");
        pen.section("side-low");
        y += curve_h;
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
        let gap_top = if short { 8.0 } else { 14.0 };
        let line = y + gap_top + base(31.2, 26.0);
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
        if let Some(full) = full {
            let room = right - x;
            let bar_y = y + if short { 42.0 } else { 52.0 };
            pen.fill(x, bar_y, room, 6.0, 3.0, Color { a: 0.28, ..WHITE });
            if *full > 0.0 {
                pen.fill(x, bar_y, (room * full).max(6.0), 6.0, 3.0, *color);
            }
            if !small.is_empty() {
                let sub_y = y + if short { 53.0 } else { 64.0 };
                pen.text(small, right, sub_y + base(22.5, 15.0), Align::Right, plain(15.0));
            }
        } else if !small.is_empty() {
            let sub_y = y + if short { 36.0 } else { 46.6 };
            pen.text(small, right, sub_y + base(22.5, 15.0), Align::Right, plain(15.0));
        }
        let next = y + line_height(small, *full);
        let tip_top = (y + 6.0).max(area.y);
        let tip_bot = next.min(area.bottom());
        if tip_bot - tip_top >= 4.0 {
            pen.tip(Rect::new(x, tip_top, right - x, tip_bot - tip_top), tip);
        }
        y = next;
    }
    pen.item(Kind::PopClip);
    pen.clip = prev_clip;
    if let Some(sb) = &bar {
        pen.bar(sb, &at, Hit::SideBar, Color { a: 0.45, ..WHITE });
    }
    let (cx, cy, align) = if beside { (right, foot, Align::Right) } else { (x, foot + 27.0, Align::Left) };
    pen.ell(&map, x, foot + base(27.0, 18.0), right - x, Align::Left, plain(18.0));
    pen.text(&clock, cx, cy + base(27.0, 18.0), align, plain(18.0));
    if m.p().is_some() {
        pen.tip(Rect::new(x, foot, right - x, cy + 27.0 - foot), "clock");
    }
    bar
}

/// Linearly interpolates `curve`'s probability at `sec`, or `None` outside its drawn span.
fn curve_at(curve: &[(f64, f64)], sec: f64) -> Option<f64> {
    let w = curve.windows(2).find(|w| w[0].0 <= sec && sec <= w[1].0)?;
    if w[1].0 <= w[0].0 {
        return Some(w[1].1);
    }
    let t = (sec - w[0].0) / (w[1].0 - w[0].0);
    Some(w[0].1 + (w[1].1 - w[0].1) * t)
}

/// `<svg viewBox="0 -2 300 104" preserveAspectRatio="none">` in `r`, `end` seconds wide: the dashed 50% line, then the curve.
/// A dot where the chance swung: full when it rose, hollow when it fell.
fn draw_curve(pen: &mut Pen, curve: &[(f64, f64)], end: f64, r: Rect, swings: &[&Swing], ground: Color, snap_y: bool) {
    let at_y = |p: f64| r.y + ((1.0 - p.clamp(0.0, 1.0)) * 100.0 + 2.0) as f32 / 104.0 * r.h;
    let even = vec![(r.x, at_y(0.5)), (r.right(), at_y(0.5))];
    pen.item(Kind::Line { points: even, width: 1.0, color: Color { a: 0.35, ..WHITE }, dash: Some((4.0, 4.0)) });
    let points = curve.iter().map(|(sec, p)| (r.x + (sec / end) as f32 * r.w, at_y(*p))).collect();
    pen.item(Kind::Line { points, width: 2.5, color: WHITE, dash: None });
    for s in swings {
        if !(0.0..=end).contains(&s.to) {
            continue;
        }
        let p = if snap_y {
            let Some(p) = curve_at(curve, s.to) else { continue };
            p
        } else {
            s.p1
        };
        if !p.is_finite() {
            continue;
        }
        let rect = Rect::new(r.x + (s.to / end) as f32 * r.w - 3.5, at_y(p) - 3.5, 7.0, 7.0);
        pen.item(Kind::Fill { rect, radius: 3.5, color: if s.p1 > s.p0 { WHITE } else { ground } });
        pen.item(Kind::Border { rect, radius: 3.5, color: WHITE, width: 1.8 });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::{Flat, fixture, play};

    fn swing(to: f64, p0: f64, p1: f64) -> Swing {
        Swing { to, p0, p1, causes: vec![Cause { kind: "zone".into(), account: None, ally: None, zone: Some(0), owner: None, hp: None, seen: None }], score: vec![] }
    }

    #[test]
    fn wr_m1_curve_swing_dots_snap_to_j04_curve_and_stay_in_bounds() {
        let mut m = Model { battle: Some(fixture()), ..Default::default() };
        play(&mut m);
        m.curve = vec![(0.0, 0.50), (180.0, 0.25), (240.0, 0.20), (360.0, 0.35)];
        m.swings = vec![
            swing(180.0, 0.50, 0.25), // exact J04 sample: base 0.25 vs J04 0.80
            swing(240.0, 0.25, 0.20), // midpoint between 180s (0.80) and 300s (0.60) -> 0.70
            swing(350.0, 0.20, 0.35), // beyond J04 curve end (300s) -> must be skipped
            swing(-10.0, 0.50, 0.40), // negative sec -> must be skipped
        ];
        m.joint = Some(JointDisplay {
            rev: 1,
            active: true,
            p: Some(0.60),
            opening: Some(0.50),
            curve: vec![(0, 0, 0.50), (180, 100, 0.80), (300, 200, 0.60)],
            ..Default::default()
        });
        let v = View { tab: Tab::Focus, size: (1060.0, PAGE_H), ..Default::default() };
        let p = super::super::page(&m, &Lists::default(), &v, &Flat);
        let r = p.tips.iter().find_map(|(rect, key)| (*key == "curve").then_some(*rect)).expect("curve rect");
        let at_y = |prob: f64| r.y + ((1.0 - prob) * 100.0 + 2.0) as f32 / 104.0 * r.h;
        let dots: Vec<(f32, f32)> = p
            .scene
            .items
            .iter()
            .filter_map(|i| match i.kind {
                Kind::Border { rect, .. } if i.id.0 == "curve" => Some((rect.x + rect.w / 2.0, rect.y + rect.h / 2.0)),
                _ => None,
            })
            .collect();
        assert_eq!(dots.len(), 2, "out-of-bounds swings must be skipped: {dots:?}");
        for &(cx, cy) in &dots {
            assert!(cx >= r.x - 0.5 && cx <= r.right() + 0.5 && cy >= r.y - 0.5 && cy <= r.bottom() + 0.5, "dot ({cx}, {cy}) outside curve rect {r:?}");
        }
        assert!((dots[0].1 - at_y(0.80)).abs() < 0.5, "dot 0 must snap to J04 0.80 ({}), got {}", at_y(0.80), dots[0].1);
        assert!((dots[1].1 - at_y(0.70)).abs() < 0.5, "dot 1 must interpolate J04 0.70 ({}), got {}", at_y(0.70), dots[1].1);

        // J04 curve starting late at 120s must not plot an earlier swing at 60s
        m.joint.as_mut().unwrap().curve = vec![(120, 0, 0.60), (240, 100, 0.80)];
        m.swings = vec![swing(60.0, 0.50, 0.40), swing(180.0, 0.40, 0.55)];
        let p_late = super::super::page(&m, &Lists::default(), &v, &Flat);
        let late_dots: Vec<_> = p_late.scene.items.iter().filter(|i| i.id.0 == "curve" && matches!(i.kind, Kind::Border { .. })).collect();
        assert_eq!(late_dots.len(), 1, "swing before J04 curve start must be skipped");

        // Non-J04 mode must still clamp/skip swings outside [0, end] while keeping base p1 for in-bounds dots
        m.joint = None;
        m.curve = vec![(0.0, 0.50), (200.0, 0.60)];
        m.swings = vec![swing(-5.0, 0.50, 0.45), swing(150.0, 0.50, 0.75), swing(260.0, 0.75, 0.85)];
        let p_base = super::super::page(&m, &Lists::default(), &v, &Flat);
        let r_base = p_base.tips.iter().find_map(|(rect, key)| (*key == "curve").then_some(*rect)).expect("base curve rect");
        let base_at_y = |prob: f64| r_base.y + ((1.0 - prob) * 100.0 + 2.0) as f32 / 104.0 * r_base.h;
        let base_dots: Vec<(f32, f32)> = p_base
            .scene
            .items
            .iter()
            .filter_map(|i| match i.kind {
                Kind::Border { rect, .. } if i.id.0 == "curve" => Some((rect.x + rect.w / 2.0, rect.y + rect.h / 2.0)),
                _ => None,
            })
            .collect();
        assert_eq!(base_dots.len(), 1, "non-J04 out-of-bounds swings must be skipped: {base_dots:?}");
        assert!((base_dots[0].1 - base_at_y(0.75)).abs() < 0.5, "non-J04 in-bounds dot must keep s.p1");
    }

    fn page_texts(p: &Page) -> Vec<&str> {
        p.scene
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                Kind::Text { text, .. } | Kind::Styled { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn wr_l1_ended_before_two_minutes_keeps_forecast_title_lean_and_figure_consistent() {
        let texts = page_texts;
        let mut m = Model { battle: Some(fixture()), ..Default::default() };
        play(&mut m);
        let f = m.frame.as_mut().unwrap();
        (f.sec, f.p, f.own) = (
            Some(60.0),
            Some(0.42),
            Some(Own { with: 0.58, without: 0.38, target: 1e5, dealt: 0.0, division: false, even: Some(1.5e5), sure: None, credit: 0.0 }),
        );
        m.pre = Some(0.58);
        m.ended = true;
        m.joint = Some(JointDisplay { rev: 1, active: true, opening: Some(0.64), p: Some(0.81), ..Default::default() });

        let wide = View { tab: Tab::Focus, size: (1060.0, PAGE_H), ..Default::default() };
        let narrow = View { tab: Tab::Focus, size: (840.0, PAGE_H), ..Default::default() };
        let small_v = View { size: MINI, ..Default::default() };

        // J04 active, ended before 2:00: headline, title, lean, tooltip all stay on opening forecast (64%)
        let p = super::super::page(&m, &Lists::default(), &wide, &Flat);
        let t = texts(&p);
        assert!(["开局预判胜率", "64%", "已结束", "分房", "−24"].iter().all(|w| t.contains(w)), "{t:?}");
        assert!(!t.contains(&"81%") && !t.contains(&"实时胜率"), "must not mix J04 live p into forecast header: {t:?}");
        assert!(p.tips.iter().any(|(_, k)| *k == "forecast") && !p.tips.iter().any(|(_, k)| *k == "chance"), "{:?}", p.tips);
        let pc = super::super::page(&m, &Lists::default(), &narrow, &Flat);
        let tc = texts(&pc);
        assert!(["64%", "已结束", "分房", "−24"].iter().all(|w| tc.contains(w)) && !tc.contains(&"81%"), "{tc:?}");
        let pm = mini(&m, &small_v, &Flat);
        let tm = texts(&pm);
        assert!(tm.contains(&"64%") && tm.contains(&"已结束") && !tm.contains(&"81%"), "{tm:?}");

        // J04 inactive, ended before 2:00: headline stays on base forecast (58%), not frame.p (42%)
        m.joint = None;
        let p_base = super::super::page(&m, &Lists::default(), &wide, &Flat);
        let tb = texts(&p_base);
        assert!(["开局预判胜率", "58%", "已结束", "分房", "−24"].iter().all(|w| tb.contains(w)) && !tb.contains(&"42%"), "{tb:?}");
        assert!(p_base.tips.iter().any(|(_, k)| *k == "forecast"), "{:?}", p_base.tips);
        let pbc = super::super::page(&m, &Lists::default(), &narrow, &Flat);
        let tbc = texts(&pbc);
        assert!(["58%", "已结束", "分房", "−24"].iter().all(|w| tbc.contains(w)) && !tbc.contains(&"42%"), "{tbc:?}");

        // Ended at >= 2:00 with J04 active: headline, title, lean, tooltip switch together to live (81%)
        m.frame.as_mut().unwrap().sec = Some(180.0);
        m.joint = Some(JointDisplay { rev: 1, active: true, opening: Some(0.64), p: Some(0.81), ..Default::default() });
        let p_live = super::super::page(&m, &Lists::default(), &wide, &Flat);
        let tl = texts(&p_live);
        assert!(["实时胜率", "81%", "已结束"].iter().all(|w| tl.contains(w)), "{tl:?}");
        assert!(!tl.contains(&"开局预判胜率") && !tl.contains(&"64%") && !tl.contains(&"分房"), "{tl:?}");
        assert!(p_live.tips.iter().any(|(_, k)| *k == "chance") && !p_live.tips.iter().any(|(_, k)| *k == "forecast"), "{:?}", p_live.tips);
    }

    #[test]
    fn wr_l2_mini_mates_show_d19_estimate_when_not_exact() {
        use radar_core::live::divisions as div;

        let mut m = Model { battle: Some(fixture()), ..Default::default() };
        play(&mut m);
        let id = |p: &Player| -> i64 { p.account_id.as_ref().unwrap().parse().unwrap() };
        let allies = &m.battle.as_ref().unwrap().allies.players;
        let me_id = id(allies.iter().find(|p| p.is_self).unwrap());
        let mut others = allies.iter().filter(|p| !p.is_self);
        let (mate1_id, mate2_id) = (id(others.next().unwrap()), id(others.next().unwrap()));
        m.frame.as_mut().unwrap().divisions =
            vec![div::Division { ally: true, accounts: vec![me_id, mate1_id, mate2_id], points: 8.0, record: None, kind: div::Kind::Plain, core: None }];
        m.did = vec![
            PlayerNow { account: mate1_id, damage: 5_000.0, exact: false, band: Some(0), ..Default::default() },
            PlayerNow { account: mate2_id, damage: 81_000.0, exact: true, band: Some(5), ..Default::default() },
        ];
        m.joint = Some(JointDisplay {
            rev: 1,
            active: true,
            p: Some(0.60),
            opening: Some(0.55),
            damage_est: vec![(mate1_id, 42_000), (mate2_id, 99_000)],
            ..Default::default()
        });
        let bands = [Some(Band::Mate1), Some(Band::Mate2), None, None, None, None];
        let view_for = |lang| View { size: mini_size(&bands), prefs: Prefs { lang, mini: bands, ..Default::default() }, ..Default::default() };

        // Zh: !exact mate uses D19 估4.2w without red observed-damage pill; exact mate keeps 8.1w
        let p_zh = mini(&m, &view_for(Lang::Zh), &Flat);
        let t_zh = page_texts(&p_zh);
        assert!(t_zh.contains(&"估4.2w") && !t_zh.contains(&"0.5w+"), "non-exact mate must show D19 estimate: {t_zh:?}");
        assert!(t_zh.contains(&"8.1w") && !t_zh.contains(&"估9.9w"), "exact mate must stay unchanged: {t_zh:?}");
        let red_pill = p_zh.scene.items.iter().any(|i| matches!(i.kind, Kind::Fill { color, rect, .. } if color == Color::hex(BANDS[0], 1.0) && rect.w == 62.0));
        assert!(!red_pill, "D19 estimate must not wear observed-damage band pill");

        // En and Ja: use ~42k (no Chinese 估 or w), exact mate keeps 81k
        for lang in [Lang::En, Lang::Ja] {
            let p_l = mini(&m, &view_for(lang), &Flat);
            let t_l = page_texts(&p_l);
            assert!(t_l.contains(&"~42k") && !t_l.contains(&"估4.2w") && !t_l.contains(&"5k+"), "{lang:?}: {t_l:?}");
            assert!(t_l.contains(&"81k") && !t_l.contains(&"~99k"), "{lang:?}: {t_l:?}");
        }

        // Sunk !exact mate keeps SUNK pill with D19 estimate text
        m.did[0].sunk = Some(240.0);
        let p_sunk = mini(&m, &view_for(Lang::Zh), &Flat);
        let t_sunk = page_texts(&p_sunk);
        assert!(t_sunk.contains(&"估4.2w") && !t_sunk.contains(&"0.5w+"), "sunk !exact mate must show D19 estimate: {t_sunk:?}");
        assert!(p_sunk.scene.items.iter().any(|i| matches!(i.kind, Kind::Fill { color, rect, .. } if color == roster::SUNK && rect.w == 62.0)));

        // Stopping D19 falls back immediately to observed damage
        m.did[0].sunk = None;
        m.joint.as_mut().unwrap().d19_stop = Some("boundary".into());
        let p_stop = mini(&m, &view_for(Lang::Zh), &Flat);
        let t_stop = page_texts(&p_stop);
        assert!(t_stop.contains(&"0.5w+") && !t_stop.contains(&"估4.2w"), "stopped D19 must fall back to observed damage: {t_stop:?}");

        crate::lang::set(Lang::Zh);
    }
}
