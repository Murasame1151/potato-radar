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
    let (mut ahead, mut past) = (points(&|s| s >= p.at), points(&|s| s <= p.at));
    // the curve at the playhead, between the samples either side: both lines end there, so they meet
    if let Some(w) = p.curve.windows(2).find(|w| w[0].0 <= p.at && p.at <= w[1].0) {
        let t = if w[1].0 > w[0].0 { (p.at - w[0].0) / (w[1].0 - w[0].0) } else { 0.0 };
        let here = (at_x(p.at), at_y(w[0].1 + (w[1].1 - w[0].1) * t));
        ahead.insert(0, here);
        past.push(here);
    }
    pen.item(Kind::Line { points: ahead, width: 2.0, color: AHEAD, dash: None });
    pen.item(Kind::Line { points: past, width: 2.0, color: INK, dash: None });
    let x = at_x(p.at);
    pen.fill(x - 1.0, r.y - 6.0, 2.0, r.h + 10.0, 0.0, GOLD);
    pen.fill(x - 5.0, r.y - 12.0, 10.0, 10.0, 5.0, GOLD);
    pen.hit(Rect::new(r.x - 8.0, r.y - 14.0, r.w + 16.0, r.h + 20.0), Hit::Scrub);
    pen.tip(Rect::new(r.x - 8.0, r.y - 14.0, r.w + 16.0, r.h + 20.0), "replay_curve");
    pen.next();

    // the swings: as many chips as there is room for, the one on show among them
    let ink = |on: bool, up: bool| (13.0, 600, if on { WHITE } else if up { US } else { THEM });
    let label = |s: &Swing| format!("{}  {}", mmss(s.to), focus::moved(s));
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
    let tag_ink = (13.0, 400, MUTE);
    let tag = "录像回放 · 实验";
    pen.text(tag, x1, line, Align::Right, tag_ink);
    let Some(s) = current.map(|i| &p.swings[i]) else {
        pen.text("还没有拐点", x0, line, Align::Left, (16.0, 400, MUTE));
        return;
    };
    let when = mmss(s.to);
    pen.text(&when, x0, line, Align::Left, (16.0, 600, MUTE));
    let mut x = x0 + pen.width(&when, (16.0, 600, MUTE)) + 12.0;
    let why = why(s, b, v.prefs.zh);
    let change = format!("{} → {}", pct(Some(s.p0 * 100.0), 1), pct(Some(s.p1 * 100.0), 1));
    let change_ink = (16.0, 600, if s.p1 > s.p0 { US } else { THEM });
    let tag_w = pen.width(tag, tag_ink) + 12.0;
    let change_w = pen.width(&change, change_ink);
    let room = (x1 - tag_w - x - change_w - 14.0).max(0.0);
    if room > 0.0 {
        x += pen.cut(&why, x, line, room, Align::Left, (16.0, 600, INK)) + 14.0;
    }
    pen.text(&change, x, line, Align::Left, change_ink);
}

/// Every cause of a swing, in a line: a swing with none was left blank, and causes joined by "，" stayed Chinese in
/// the other languages, which word a line part by part at " · " (2026-12-18).
fn why(s: &Swing, b: &Battle, zh: bool) -> String {
    if s.causes.is_empty() {
        return crate::lang::t("原因不明").into_owned();
    }
    // each worded on its own: the whole line read `{letter}点{}` across the " · " ("Cap A Cap being capped by enemy · B…")
    s.causes.iter().map(|c| crate::lang::t(&focus::cause(c, b, zh)).into_owned()).collect::<Vec<_>>().join(" · ")
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::battle::Cause;

    fn swing(p0: f64, p1: f64, causes: Vec<Cause>) -> Swing {
        Swing { to: 300.0, p0, p1, causes, score: vec![] }
    }

    #[test]
    fn a_swing_is_told_in_every_language_and_never_blank() {
        let b = super::super::tests::fixture();
        assert_eq!(why(&swing(0.5, 0.6, vec![]), &b, true), "原因不明");
        let cause = |kind: &str, zone: Option<usize>, owner: Option<&str>| Cause { kind: kind.into(), account: None, ally: Some(true), zone, owner: owner.map(Into::into), hp: Some((0.4, 0.0)), seen: Some(true) };
        let both = why(&swing(0.6, 0.4, vec![cause("sink", None, None), cause("zone", Some(0), Some("enemy"))]), &b, true);
        crate::lang::set(crate::lang::Lang::En);
        let said = crate::lang::t(&both).into_owned();
        crate::lang::set(crate::lang::Lang::Zh);
        assert!(!said.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "{both} -> {said}");
        // a capture starting or stopping is named, not 原因不明 (20261218_194019 at 10:32)
        let capture = |ally: Option<bool>| why(&swing(0.45, 0.23, vec![Cause { ally, ..cause("capture", Some(0), None) }]), &b, true);
        assert_eq!([capture(Some(false)), capture(Some(true)), capture(None)], ["A点敌方开始占", "A点我方开始占", "A点没人占了"]);
        // two zones in one line: each said on its own, `{letter}点{}` not spread over the " · " (Gemini, 2026-12-19:
        // "Cap A Cap being capped by enemy · B being capped by enemy")
        let two = |first: Cause| why(&swing(0.45, 0.23, vec![first, Cause { ally: Some(false), ..cause("capture", Some(1), None) }]), &b, true);
        crate::lang::set(crate::lang::Lang::En);
        let said = [Cause { ally: Some(false), ..cause("capture", Some(0), None) }, cause("zone", Some(0), Some("enemy")), cause("pick", None, None)].map(|c| crate::lang::t(&two(c)).into_owned());
        crate::lang::set(crate::lang::Lang::Zh);
        assert_eq!(said, ["Cap A being capped by enemy · Cap B being capped by enemy", "Cap A taken by enemy · Cap B being capped by enemy", "Ally took a buff · Cap B being capped by enemy"]);
        for ally in [Some(false), Some(true), None] {
            // as 重点 writes a row with a second cause after it
            for zh in [capture(ally), capture(ally) + " 等"] {
                let said = |lang| {
                    crate::lang::set(lang);
                    let s = crate::lang::t(&zh).into_owned();
                    crate::lang::set(crate::lang::Lang::Zh);
                    s
                };
                let en = said(crate::lang::Lang::En);
                assert!(!en.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "{zh} -> {en}");
                // 我方 is written the same in 繁中
                for (lang, simplified) in [(crate::lang::Lang::Ja, &["开始占", "没人占", "敌方", "我方"][..]), (crate::lang::Lang::Tw, &["开始占", "没人占", "敌方"][..])] {
                    let s = said(lang);
                    assert!(!simplified.iter().any(|w| s.contains(w)), "{zh} -> {s}");
                }
            }
        }
    }

    /// The chip and 重点 round the two numbers before they subtract: 50.4 -> 58.6 is 50→59%, +9 on both.
    #[test]
    fn a_chip_says_the_move_as_the_turns_list_does() {
        assert_eq!(focus::moved(&swing(0.504, 0.586, vec![])), "+9");
        assert_eq!(focus::moved(&swing(0.506, 0.594, vec![])), "+8");
        assert_eq!(focus::moved(&swing(0.78, 0.46, vec![])), "−32");
    }
}
