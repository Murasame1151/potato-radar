//! 录像回放 (实验): the strip under a replayed battle. The whole curve to drag along, the swings as a row of chips
//! to jump between, and why the chance moved at the one on show (user, 2026-12-14: chose mockup C).
use super::*;

/// How tall the strip is.
pub(super) const STRIP: f32 = 170.0;
/// The part of the curve still to come.
const AHEAD: Color = Color::hex(0xc4c8ce, 1.0);

/// The strip with its top at `top`, across the whole window.
pub(super) fn strip(pen: &mut Pen, p: &Playback, v: &View, top: f32) {
    let (w, x0) = (v.size.0, 26.0);
    let x1 = w - 26.0;
    pen.section("playback");
    pen.fill(0.0, top, w, STRIP, 0.0, GROUND);
    pen.hairline(0.0, top, w);
    let b = &p.battle;
    let current = p.current();

    // the curve: what is past dark, what is to come pale, the playhead in gold
    let r = Rect::new(x0, top + 22.0, x1 - x0, 54.0);
    let end = p.end.max(1.0);
    let at_x = |sec: f64| r.x + (sec / end) as f32 * r.w;
    let at_y = |q: f64| r.y + (1.0 - q) as f32 * r.h;
    pen.item(Kind::Line { points: vec![(r.x, at_y(0.5)), (r.right(), at_y(0.5))], width: 1.0, color: Color { a: 0.6, ..DEAD }, dash: Some((4.0, 4.0)) });
    let points = |keep: &dyn Fn(f64) -> bool| p.curve.iter().filter(|(s, _)| keep(*s)).map(|(s, q)| (at_x(*s), at_y(*q))).collect::<Vec<_>>();
    pen.item(Kind::Line { points: points(&|s| s >= p.at), width: 2.0, color: AHEAD, dash: None });
    pen.item(Kind::Line { points: points(&|s| s <= p.at), width: 2.0, color: INK, dash: None });
    let x = at_x(p.at);
    pen.fill(x - 1.0, r.y - 6.0, 2.0, r.h + 10.0, 0.0, GOLD);
    pen.fill(x - 5.0, r.y - 12.0, 10.0, 10.0, 5.0, GOLD);
    pen.hit(Rect::new(r.x - 8.0, r.y - 14.0, r.w + 16.0, r.h + 20.0), Hit::Scrub);
    pen.tip(Rect::new(r.x - 8.0, r.y - 14.0, r.w + 16.0, r.h + 20.0), "replay_curve");
    pen.next();

    // the swings: as many chips as there is room for, the one on show among them
    let ink = |on: bool, up: bool| (13.0, 600, if on { WHITE } else if up { US } else { THEM });
    let label = |s: &Swing| format!("{}  {:+.0}", mmss(s.to), (s.p1 - s.p0) * 100.0).replace('-', "−");
    let widths: Vec<f32> = p.swings.iter().map(|s| pen.width(&label(s), ink(false, true)) + 16.0).collect();
    let fits = |from: usize, to: usize| widths[from..to].iter().map(|w| w + 6.0).sum::<f32>() - 6.0 <= x1 - x0;
    let mut first = current.unwrap_or(0).saturating_sub(4);
    while first > 0 && fits(first - 1, widths.len()) {
        first -= 1;
    }
    let (mut cx, cy) = (x0, top + 92.0);
    for (i, s) in p.swings.iter().enumerate().skip(first) {
        if cx + widths[i] > x1 + 0.5 {
            break;
        }
        let (on, rect) = (current == Some(i), Rect::new(cx, cy, widths[i], 26.0));
        if on {
            pen.item(Kind::Fill { rect, radius: 13.0, color: INK });
        } else {
            pen.item(Kind::Fill { rect, radius: 13.0, color: if v.hover == Some(Hit::Node(i)) { HOVER } else { WHITE } });
            pen.item(Kind::Border { rect, radius: 13.0, color: LINE, width: 1.0 });
        }
        pen.text(&label(s), cx + 8.0, cy + base(26.0, 13.0), Align::Left, ink(on, s.p1 > s.p0));
        pen.hit(rect, Hit::Node(i));
        cx += widths[i] + 6.0;
    }
    if !p.swings.is_empty() {
        pen.tip(Rect::new(x0, cy, x1 - x0, 26.0), "replay_nodes");
    }

    // why it moved at the swing on show
    let line = top + 134.0 + base(24.0, 16.0);
    pen.text("录像回放 · 实验", x1, line, Align::Right, (13.0, 400, MUTE));
    let Some(s) = current.map(|i| &p.swings[i]) else {
        pen.text("还没有拐点", x0, line, Align::Left, (16.0, 400, MUTE));
        return;
    };
    let when = mmss(s.to);
    pen.text(&when, x0, line, Align::Left, (16.0, 600, MUTE));
    let mut x = x0 + pen.width(&when, (16.0, 600, MUTE)) + 12.0;
    let why = s.causes.iter().map(|c| focus::cause(c, b, v.prefs.zh)).collect::<Vec<_>>().join("，");
    let room = x1 - 130.0 - x - 150.0;
    x += pen.ell(&why, x, line, room, Align::Left, (16.0, 600, INK)) + 14.0;
    let change = format!("{} → {}", pct(Some(s.p0 * 100.0), 1), pct(Some(s.p1 * 100.0), 1));
    pen.text(&change, x, line, Align::Left, (16.0, 600, if s.p1 > s.p0 { US } else { THEM }));
}
