//! Under 转折 of a finished battle: 军团战 (of a clan battle), 赛后分析, 精彩瞬间, 超常发挥 and 战犯. What they say is
//! crate::review's.
use super::parts::*;
use super::*;
use crate::review::{self, Line, Moment, Review, Stood, Tone};

/// Good news green and bad news red on a tint of the same: a stage of the strip, a moment's tag.
fn inks(tone: Tone) -> (Color, Color) {
    match tone {
        Tone::Good => (hex(0xe3f0ea), US),
        Tone::Bad => (hex(0xf7e6e6), THEM),
        Tone::Plain => (hex(0xeceef0), EVEN),
    }
}

/// Everything under 转折. Returns the bottom.
pub(super) fn review(pen: &mut Pen, r: &Review, b: &Battle, y: f32) -> f32 {
    let y = clan(pen, r, b, y);
    let y = analysis(pen, r, b, y);
    let y = moments(pen, r, b, y);
    // before the results are in nobody has been judged: that is not "nobody". Nor is a battle of which nothing is told
    let nobody = r.best.is_empty() && r.blamed.is_empty() && r.stages.is_empty();
    if r.settled && !nobody { people(pen, r, b, y) } else { y }
}

/// The stages side by side, as wide as they were long: what the chance did in each, and the ships lost.
fn strip(pen: &mut Pen, r: &Review, top: f32) -> f32 {
    let (left, right) = (pen.pane.0 + 12.0, pen.pane.1 - 12.0);
    let whole: f32 = r.stages.iter().map(|s| (s.to - s.from) as f32).sum();
    let room = right - left - 6.0 * (r.stages.len().max(1) - 1) as f32;
    let mut x = left;
    for (i, s) in r.stages.iter().enumerate() {
        let w = room * (s.to - s.from) as f32 / whole.max(1.0);
        let moved = s.p1 - s.p0;
        let tone = if moved.abs() < 0.03 { Tone::Plain } else if moved > 0.0 { Tone::Good } else { Tone::Bad };
        let (ground, ink) = inks(tone);
        pen.fill(x, top, w, 64.0, 6.0, ground);
        if r.decided == Some(i) {
            pen.item(Kind::Border { rect: Rect::new(x, top, w, 64.0), radius: 6.0, color: ink, width: 1.5 });
        }
        // a short stage has room for its name and its points only
        let line = top + 8.0 + base(22.5, 15.0);
        let name = review::STAGES[i.min(2)];
        pen.text(name, x + 10.0, line, Align::Left, (15.0, 600, INK));
        let lost = review::lost(s);
        if !lost.is_empty() && w >= 20.0 + pen.width(name, (15.0, 600, INK)) + 10.0 + pen.width(&lost, (15.0, 500, MUTE)) {
            pen.text(&lost, x + w - 10.0, line, Align::Right, (15.0, 500, MUTE));
        }
        let points = review::points(moved);
        pen.text(&points, x + 10.0, top + 29.0 + base(30.0, 24.0), Align::Left, (24.0, 600, ink));
        let span = review::span(s);
        if w >= 20.0 + pen.width(&points, (24.0, 600, ink)) + 10.0 + pen.width(&span, (15.0, 500, MUTE)) {
            pen.text(&span, x + w - 10.0, top + 34.0 + base(22.5, 15.0), Align::Right, (15.0, 500, MUTE));
        }
        x += w + 6.0;
    }
    top + 64.0
}

const LABEL: f32 = 42.0;
const SENTENCE: Ink = (16.0, 600, INK);
const SMALL: Ink = (15.0, 500, MUTE);
const FIGURE: f32 = 19.0;

/// A line of 赛后分析 in `row`: what it is about, the sentence, the small print, the number. In a row of 40 the small
/// print stands beside the sentence, in a taller one under it.
fn line(pen: &mut Pen, l: &Line, row: Rect, label: f32) {
    let c = row.y + row.h / 2.0 + pen.hair / 2.0;
    let (x, right) = (row.x + 12.0, row.right() - 12.0);
    let figure = (FIGURE, 600, inks(l.figure.1).1);
    mid(pen, &l.figure.0, right, c, Align::Right, figure);
    let (at, end) = (x + label, right - pen.width(&l.figure.0, figure) - 12.0);
    if row.h <= 40.0 {
        mid(pen, l.label, x, c, Align::Left, SMALL);
        let w = mid_ell(pen, &l.title, at, c, end - at, SENTENCE);
        mid_ell(pen, &l.detail, at + w + 10.0, c, end - at - w - 10.0, SMALL);
    } else {
        let first = row.y + 7.0 + base(24.0, 16.0);
        pen.text(l.label, x, first, Align::Left, SMALL);
        pen.ell(&l.title, at, first, end - at, Align::Left, SENTENCE);
        pen.ell(&l.detail, at, row.y + 30.0 + base(22.5, 15.0), end - at, Align::Left, SMALL);
    }
}

/// 赛后分析: the stages as a strip, then a line each for what else the data supports.
fn analysis(pen: &mut Pen, r: &Review, b: &Battle, y: f32) -> f32 {
    let lines = r.lines(b, pen.zh);
    if lines.is_empty() && r.stages.is_empty() {
        return y;
    }
    let top = pen.heading(y, review::TITLE, "");
    let card = pen.card(top);
    let (left, w) = (pen.pane.0, pen.pane.1 - pen.pane.0);
    let mut at = top;
    if !r.stages.is_empty() {
        at = strip(pen, r, top + 12.0) + 10.0;
    }
    let at = rows(pen, &lines, top, at);
    pen.grow(card, at - top);
    pen.tip(Rect::new(left, y + 14.0, w, at - y - 14.0), "review");
    at
}

/// The lines under one another from `at`, in a card that began at `top`. Returns the bottom.
fn rows(pen: &mut Pen, lines: &[Line], top: f32, mut at: f32) -> f32 {
    let (left, w) = (pen.pane.0, pen.pane.1 - pen.pane.0);
    // the labels' column as wide as the widest of them: "Normal", "時間帯" are wider than "平时"
    let label = lines.iter().map(|l| pen.width(l.label, SMALL) + 10.0).fold(LABEL, f32::max);
    // every line in one row when all of them fit so, else every line in two
    let fits = |l: &Line| label + pen.width(&l.title, SENTENCE) + 10.0 + pen.width(&l.detail, SMALL) + 12.0 + pen.width(&l.figure.0, (FIGURE, 600, INK)) <= w - 24.0;
    let h = if lines.iter().all(fits) { 40.0 } else { 56.0 };
    for (i, l) in lines.iter().enumerate() {
        if i > 0 || at > top {
            pen.hairline(left, at, w);
        }
        line(pen, l, Rect::new(left, at, w, h), label);
        at += h;
    }
    at
}

/// 长期画像 at the foot of 战绩: where the user usually loses, the ships that turn 逆风 rooms, the maps that go badly.
pub(super) fn portrait(pen: &mut Pen, a: &crate::recent::Answer, v: &View, y: f32) -> f32 {
    let zh = pen.zh;
    let lines = a.portrait.lines(&|id| recent::ship_name(id, &a.ships, zh), &|map| map_name(map, v.prefs.maps));
    if lines.is_empty() {
        return y;
    }
    let top = pen.heading(y, review::PORTRAIT, review::PORTRAIT_OF);
    let card = pen.card(top);
    let at = rows(pen, &lines, top, top);
    pen.grow(card, at - top);
    pen.tip(Rect::new(pen.pane.0, y + 14.0, pen.pane.1 - pen.pane.0, at - y - 14.0), "portrait");
    at
}

/// One moment in `row`: when, its tag in the colour of its side, the ship, who and what, the number.
fn moment(pen: &mut Pen, m: &Moment, b: &Battle, row: Rect) {
    let Some((label, what, figure)) = m.says() else { return };
    told(pen, b, row, &m.when(), (label, m.ally), m.account, &what, (&figure, INK));
}

/// Draw `text` cut to `room`, skipping it when not even one character fits before "…".
fn fit_ell(pen: &mut Pen, text: &str, x: f32, y: f32, room: f32, ink: Ink) {
    if text.is_empty() || room <= 0.0 {
        return;
    }
    let cut = ellipsis(pen.measure, text, room, Style::face(()), ink.0, ink.1);
    if cut != "…" {
        pen.put(&cut, x, y, Align::Left, ink);
    }
}

/// A line of 精彩瞬间 or 军团战 in `row`: when, the tag in the colour of its side, the ship, who and what, the number.
#[allow(clippy::too_many_arguments)]
fn told(pen: &mut Pen, b: &Battle, row: Rect, when: &str, (label, ally): (&str, bool), account: Option<i64>, what: &str, (figure, color): (&str, Color)) {
    let c = row.y + row.h / 2.0 + pen.hair / 2.0;
    let (mut x, right) = (row.x + 12.0, row.right() - 12.0);
    mid(pen, when, x, c, Align::Left, SMALL);
    x += 44.0;
    let (ground, ink) = inks(if ally { Tone::Good } else { Tone::Bad });
    let w = pen.width(label, (15.0, 600, ink)) + 12.0;
    pen.fill(x, c - 11.5, w, 23.0, 4.0, ground);
    pen.text(label, x + 6.0, c - 11.5 + base(23.0, 15.0), Align::Left, (15.0, 600, ink));
    x += w + 10.0;
    let ink = (FIGURE, 600, color);
    mid(pen, figure, right, c, Align::Right, ink);
    let end = right - pen.width(figure, ink) - 12.0;
    let p = account.and_then(|a| b.player(a));
    let w = p.map_or(0.0, |p| mid_ell(pen, p.ship_name(pen.zh), x, c, end - x, (17.0, 600, INK)) + 8.0);
    let what_t = crate::lang::t(what);
    let small = if let Some(p) = p { format!("{} · {what_t}", p.short_name()) } else { what_t.into_owned() };
    fit_ell(pen, &small, x + w, c - SMALL.0 * 0.75 + base(SMALL.0 * 1.5, SMALL.0), end - x - w, SMALL);
}

fn clan(pen: &mut Pen, r: &Review, b: &Battle, y: f32) -> f32 {
    let lines = r.clan.as_ref().map(|c| c.told()).unwrap_or_default();
    if lines.is_empty() {
        return y;
    }
    let top = pen.heading(y, review::CLAN, review::CLAN_OF);
    let (left, w) = (pen.pane.0, pen.pane.1 - pen.pane.0);
    let h = 44.0 * lines.len() as f32;
    pen.fill(left, top, w, h, 8.0, WHITE);
    for (i, (who, m)) in lines.into_iter().enumerate() {
        let Some((label, what, figure)) = m.says() else { continue };
        let row = Rect::new(left, top + 44.0 * i as f32, w, 44.0);
        if i > 0 {
            pen.hairline(row.x, row.y, row.w);
        }
        // what it moved the chance by; where the model was not asked, the health it cost or the damage dealt
        let (figure, color) = who.moved(m).map_or((figure, INK), |(points, tone)| (points, inks(tone).1));
        told(pen, b, row, &m.when(), (label, who.own), Some(who.account), &what, (&figure, color));
    }
    pen.tip(Rect::new(left, y + 14.0, w, top + h - y - 14.0), "clan_marks");
    top + h
}

/// 精彩瞬间: the biggest first.
fn moments(pen: &mut Pen, r: &Review, b: &Battle, y: f32) -> f32 {
    // a kind this build has no words for is left out
    let told: Vec<&Moment> = r.moments.iter().filter(|m| m.says().is_some()).collect();
    if told.is_empty() {
        return y;
    }
    let top = pen.heading(y, review::MOMENTS, "");
    let (left, w) = (pen.pane.0, pen.pane.1 - pen.pane.0);
    let h = 44.0 * told.len() as f32;
    pen.fill(left, top, w, h, 8.0, WHITE);
    for (i, m) in told.into_iter().enumerate() {
        let row = Rect::new(left, top + 44.0 * i as f32, w, 44.0);
        if i > 0 {
            pen.hairline(row.x, row.y, row.w);
        }
        moment(pen, m, b, row);
    }
    pen.tip(Rect::new(left, y + 14.0, w, top + h - y - 14.0), "moments");
    top + h
}

/// One of 超常发挥 or 战犯 in `cell`: the ship and how many times his due, then whose he is, who, and his numbers.
fn stood(pen: &mut Pen, s: &Stood, b: &Battle, cell: Rect) {
    let Some(p) = b.player(s.account) else { return };
    let (x, right) = (cell.x + 12.0, cell.right() - 12.0);
    let times = s.times();
    let w = (pen.width(&times, (15.0, 600, WHITE)) + 12.0).max(52.0);
    let at = Rect::new(right - w, cell.y + 7.0, w, 22.5);
    roster::pill(pen, &times, s.band, false, at, at.y + base(22.5, 15.0));
    pen.ell(p.ship_name(pen.zh), x, cell.y + 6.0 + base(24.0, 16.0), at.x - 8.0 - x, Align::Left, (16.0, 600, INK));
    let line = cell.y + 30.0 + base(22.5, 15.0);
    let (word, color) = if s.ally { ("我方", US) } else { ("敌方", THEM) };
    pen.text(word, x, line, Align::Left, (15.0, 600, color));
    // the numbers whole, the name as far as there is room left
    let figures = s.figures();
    pen.text(&figures, right, line, Align::Right, SMALL);
    let after = x + pen.width(word, (15.0, 600, color)) + 6.0;
    fit_ell(pen, &p.short_name(), after, line, right - pen.width(&figures, SMALL) - 10.0 - after, SMALL);
}

/// 超常发挥 and 战犯 face to face: who carried and who is to blame, of both sides.
fn people(pen: &mut Pen, r: &Review, b: &Battle, y: f32) -> f32 {
    let (left, right) = pen.pane;
    let half = (right - left) / 2.0;
    let top = y + 14.0;
    let line = top + base(25.5, 17.0);
    pen.text(review::BEST, left + 2.0, line, Align::Left, (17.0, 600, INK));
    pen.text(review::BLAMED, left + half + 2.0, line, Align::Left, (17.0, 600, INK));
    pen.text(review::FIGURES, right - 16.0, line, Align::Right, (15.0, 400, MUTE));
    let top = top + 25.5 + 6.0;
    let rows = r.best.len().max(r.blamed.len()).max(1) as f32;
    let h = 56.0 * rows;
    pen.fill(left, top, right - left, h, 8.0, WHITE);
    pen.fill(left + half, top + 8.0, pen.hair, h - 16.0, 0.0, LINE);
    for (k, (list, tip)) in [(&r.best, "best"), (&r.blamed, "blamed")].into_iter().enumerate() {
        let x = left + half * k as f32;
        for (i, s) in list.iter().enumerate() {
            stood(pen, s, b, Rect::new(x, top + 56.0 * i as f32, half, 56.0));
        }
        if list.is_empty() {
            pen.text(review::NONE, x + 12.0, top + 16.0 + base(24.0, 16.0), Align::Left, (16.0, 400, MUTE));
        }
        pen.tip(Rect::new(x, y + 14.0, half, top + h - y - 14.0), tip);
    }
    top + h
}
