//! What 战绩, 历史 and an opened battle share: their colours, text in CSS line boxes, the section heading, the
//! verdict tag, and the battle rows of the tables.
use super::*;
use crate::recent::{Answer, Brief, Col, Tone};

/// The sentences under the charts and in an opened battle.
// shortcut: the prototype sets these, the legends and the tags in YaHei, figures too; the app's Look has one face
// (Barlow, Chinese falling back to YaHei), so their plain figures are Barlow; give `Look::Font` a YaHei face if it shows
pub(super) const SAY: Color = Color::hex(0x3d4650, 1.0);
/// A row under the pointer, the dividers, the table's last row.
pub(super) const SOFT: Color = Color::hex(0xf6f7f8, 1.0);
/// A line on `SOFT`, where `LINE` is too faint.
pub(super) const RULE: Color = Color::hex(0xd5dae0, 1.0);
/// The day picked.
pub(super) const MARK: Color = Color::hex(0xf0f2f4, 1.0);
pub(super) const FLASH: Color = Color::hex(0xe3e7eb, 1.0);
pub(super) const THUMB: Color = Color::hex(0xc9ced4, 1.0);
pub(super) const NOLOG: Color = Color::hex(recent::NOLOG, 1.0);

pub(super) fn hex(c: u32) -> Color {
    Color::hex(c, 1.0)
}
/// What the prototype's container queries measure.
pub(super) fn cq(v: &View) -> f32 {
    v.size.0 - SIDE - 26.0
}
/// At most 480 wide: the narrowest layout.
pub(super) fn narrowest(w: f32) -> bool {
    recent::narrow(f64::from(w))
}
/// At least 641 wide: the wide layout.
pub(super) fn wide(w: f32) -> bool {
    recent::wide(f64::from(w))
}
/// The window's height where the page cares: only a low window folds the tables tighter.
pub(super) fn low(v: &View) -> Option<f64> {
    (v.size.1 <= 440.0).then_some(f64::from(v.size.1))
}
pub(super) fn today(a: &Answer) -> String {
    recent::today(&a.now)
}

/// Text in a CSS line box of 1.5 times its size, centred on `c`.
pub(super) fn mid(pen: &mut Pen, text: &str, x: f32, c: f32, align: Align, ink: Ink) {
    let lh = ink.0 * 1.5;
    pen.text(text, x, c - lh / 2.0 + base(lh, ink.0), align, ink);
}
/// The same from `x`, cut with "…" to at most `room`. Returns its width.
pub(super) fn mid_ell(pen: &mut Pen, text: &str, x: f32, c: f32, room: f32, ink: Ink) -> f32 {
    let lh = ink.0 * 1.5;
    pen.ell(text, x, c - lh / 2.0 + base(lh, ink.0), room, Align::Left, ink)
}

/// Left and right edge of each column: fixed widths, and 0 for the one that takes what is left.
pub(super) fn grid(left: f32, right: f32, cols: &[f32], gap: f32) -> Vec<(f32, f32)> {
    let fixed = cols.iter().sum::<f32>() + gap * (cols.len().max(1) - 1) as f32;
    let flex = (right - left - fixed).max(0.0);
    let mut x = left;
    cols.iter()
        .map(|&w| {
            let w = if w == 0.0 { flex } else { w };
            let c = (x, x + w);
            x += w + gap;
            c
        })
        .collect()
}

/// Where `r` and `clip` overlap: what of a region can be pointed at.
pub(super) fn within(r: Rect, clip: Rect) -> Rect {
    let (x, y) = (r.x.max(clip.x), r.y.max(clip.y));
    Rect::new(x, y, (r.right().min(clip.right()) - x).max(0.0), (r.bottom().min(clip.bottom()) - y).max(0.0))
}

/// A verdict tag with its left edge at `x`, centred on `c`, at most `room` wide: a longer word ("キャリー限界", "All Dmg
/// No Win") gets smaller, down to 11, then is cut. A battle the app did not log only has its outline.
#[allow(clippy::too_many_arguments)]
pub(super) fn tag(pen: &mut Pen, x: f32, c: f32, label: &str, tone: Tone, pad: f32, grey: bool, room: f32) -> Rect {
    let size = (15.0 * (room - 2.0 * pad) / pen.width(label, (15.0, 600, INK))).clamp(11.0, 15.0);
    let w = (pen.width(label, (size, 600, INK)) + 2.0 * pad).min(room);
    let r = Rect::new(x, c - 11.5, w, 23.0);
    let fg = if grey {
        pen.item(Kind::Border { rect: r, radius: 4.0, color: hex(recent::NOLOG_LINE), width: 1.0 });
        NOLOG
    } else {
        let (bg, fg) = tone.colors();
        pen.fill(r.x, r.y, r.w, r.h, 4.0, hex(bg));
        hex(fg)
    };
    pen.ell(label, x + pad, r.y + base(23.0, size), w - 2.0 * pad, Align::Left, (size, 600, fg));
    r
}

/// Text with bold parts, in lines of at most `room`, `lh` apart from the baseline `y`. Returns the number of lines.
#[allow(clippy::too_many_arguments)]
pub(super) fn flow(pen: &mut Pen, runs: &[(String, bool)], x: f32, y: f32, room: f32, lh: f32, plain: Ink, bold: Ink) -> usize {
    lay(pen, &worded(runs), x, y, room, lh, plain, bold)
}

/// Runs in the window's language: the sentence they make is worded whole, then what was bold (its figures) is found
/// in it again and made bold.
pub(super) fn worded(runs: &[(String, bool)]) -> Vec<(String, bool)> {
    let whole = plain(runs);
    let said = crate::lang::t(&whole);
    if said == whole {
        return runs.to_vec();
    }
    let (mut out, mut rest) = (Vec::new(), said.as_ref());
    for (b, _) in runs.iter().filter(|r| r.1) {
        let b = crate::lang::t(b);
        let Some(at) = rest.find(b.as_ref()).filter(|_| !b.is_empty()) else { continue };
        out.push((rest[..at].to_string(), false));
        out.push((b.to_string(), true));
        rest = &rest[at + b.len()..];
    }
    out.push((rest.to_string(), false));
    out.retain(|r| !r.0.is_empty());
    out
}

/// `flow` of runs already worded.
#[allow(clippy::too_many_arguments)]
fn lay(pen: &mut Pen, runs: &[(String, bool)], x: f32, y: f32, room: f32, lh: f32, plain: Ink, bold: Ink) -> usize {
    // pieces that stay whole, as `wrap` cuts them, each with its weight
    let mut pieces: Vec<(String, bool)> = Vec::new();
    for (text, b) in runs {
        for c in text.chars() {
            match pieces.last_mut().filter(|(last, lb)| *lb == *b && joins(last, c)) {
                Some(last) => last.0.push(c),
                None => pieces.push((c.into(), *b)),
            }
        }
    }
    // what runs on in one line and one weight is drawn as one text, so that the glyphs space themselves
    let (mut at, mut line, mut run, mut run_x, mut run_b) = (x, 0, String::new(), x, false);
    let flush = |pen: &mut Pen, run: &mut String, run_x: f32, b: bool, line: usize| {
        if !run.is_empty() {
            pen.put(run, run_x, y + lh * line as f32, Align::Left, if b { bold } else { plain });
            run.clear();
        }
    };
    for (p, b) in &pieces {
        let ink = if *b { bold } else { plain };
        let w = pen.wide(p, ink);
        let wraps = at > x && at + w > x + room;
        if wraps || *b != run_b {
            flush(pen, &mut run, run_x, run_b, line);
            if wraps {
                (at, line) = (x, line + 1);
            }
            (run_x, run_b) = (at, *b);
            if wraps && p == " " {
                continue;
            }
        }
        run.push_str(p);
        at += w;
    }
    flush(pen, &mut run, run_x, run_b, line);
    line + 1
}
/// The sentences under the charts: 24 apart, the figures in them bold.
pub(super) fn sentences(pen: &mut Pen, runs: &[(String, bool)], x: f32, y: f32, room: f32) -> usize {
    flow(pen, runs, x, y, room, 24.0, (15.0, 400, SAY), (15.0, 600, INK))
}
pub(super) fn plain(runs: &[(String, bool)]) -> String {
    runs.iter().map(|r| r.0.as_str()).collect()
}

/// A section's title (dotted underline: it has a tip), its note, and a link at the right that leaves `reserve` free
/// before it. `y` is the bottom of what is above; returns the top of its card.
pub(super) fn heading(pen: &mut Pen, y: f32, title: &str, tip: &'static str, note: &[(String, bool)], link: Option<(String, Hit)>, reserve: f32) -> f32 {
    let top = y + 14.0;
    let line = top + base(25.5, 17.0);
    let x = pen.pane.0 + 2.0;
    let tw = pen.width(title, (17.0, 600, INK));
    pen.text(title, x, line, Align::Left, (17.0, 600, INK));
    pen.item(Kind::Line { points: vec![(x, top + 26.0), (x + tw, top + 26.0)], width: 1.0, color: DEAD, dash: Some((1.0, 1.0)) });
    pen.tip(Rect::new(x, top, tw, 26.5), tip);
    let mut end = pen.pane.1 - 2.0 - reserve;
    if let Some((text, hit)) = link {
        let ink = (15.0, 600, INK);
        let w = pen.width(&text, ink);
        pen.text(&text, end, line, Align::Right, ink);
        pen.hit(Rect::new(end - w, top, w, 25.5), hit);
        end -= w + 10.0;
    }
    let (at, room) = (x + tw + 10.0, end - x - tw - 10.0);
    let (quiet, bold) = ((15.0, 500, MUTE), (15.0, 600, INK));
    let note = worded(note);
    let wide: f32 = note.iter().map(|(t, b)| pen.wide(t, if *b { bold } else { quiet })).sum();
    if wide <= room {
        lay(pen, &note, at, line, f32::INFINITY, 0.0, quiet, bold);
    } else if room > 0.0 {
        pen.cut(&plain(&note), at, line, room, Align::Left, quiet);
    }
    top + 26.5 + 6.0
}

/// Under the day list (or the history's title): still reading old replays, or the service stopped answering.
pub(super) fn notice(pen: &mut Pen, got: &Got, y: f32) -> f32 {
    let (x, line) = (pen.pane.0 + 2.0, y + 8.0 + base(24.0, 15.0));
    let quiet = (15.0, 400, MUTE);
    if got.down {
        // the link's own room makes this line 28 high, the words in its middle
        let line = line + 2.0;
        let text = recent::down_line(got.answer.now.get(11..16).unwrap_or("–"));
        let w = pen.width(&text, quiet);
        pen.text(&text, x, line, Align::Left, quiet);
        let link = (15.0, 600, INK);
        let lw = pen.width(recent::RETRY, link);
        pen.styled(recent::RETRY, x + w + 14.0, line, Align::Left, link, TextStyle { underline: true, ..Default::default() });
        pen.tip(Rect::new(x, y + 8.0, w + lw + 20.0, 28.0), "down");
        pen.hit(Rect::new(x + w + 8.0, y + 8.0, lw + 12.0, 28.0), Hit::Reload);
        return y + 8.0 + 28.0;
    } else if let Some(import) = &got.answer.import {
        pen.spin(x, line);
        pen.ell(&recent::import_line(import), x + 21.0, line, pen.pane.1 - (x + 21.0), Align::Left, quiet);
    } else if let (true, Some(s)) = (got.answer.syncing, got.answer.sync) {
        pen.spin(x, line);
        pen.text(&recent::sync_line(s), x + 21.0, line, Align::Left, quiet);
    } else {
        return y;
    }
    y + 8.0 + 24.0
}

/// Which kind of battle row: a column set has its widths and gaps.
#[derive(Clone, Copy, PartialEq)]
pub(super) enum Rows {
    Day,
    Pick,
    Hist,
}
pub(super) const SEG_TRACK_H: f32 = 34.0;
const SEG_H: f32 = 28.0;
const SEG_TRACK_PAD: f32 = 3.0;
const SEG_GAP: f32 = 2.0;
const SEG_PAD_X: f32 = 14.0;
const SEG_INNER_GAP: f32 = 4.0;
const SEG_LABEL: f32 = 14.0;
const SEG_COUNT: f32 = 12.0;
const SEG_TRACK: Color = Color::hex(0xe2e5e8, 1.0);
const SEG_LABEL_OFF: Color = Color::hex(0x565c62, 1.0);

fn seg_metrics(pen: &Pen, segments: &[(recent::BattleMode, usize)], pad_x: f32, label_sz: f32, count_sz: f32) -> (Vec<f32>, f32) {
    let widths: Vec<f32> = segments
        .iter()
        .map(|(m, n)| {
            let lw = pen.width(m.label(), (label_sz, 600, INK));
            let cw = pen.width(&format!("{n} 场"), (count_sz, 500, NOLOG));
            2.0 * pad_x + lw + SEG_INNER_GAP + cw
        })
        .collect();
    let total = 2.0 * SEG_TRACK_PAD + widths.iter().sum::<f32>() + SEG_GAP * widths.len().saturating_sub(1) as f32;
    (widths, total)
}

/// Natural width of the segmented mode switch track in DIPs.
pub(super) fn mode_switch_width(pen: &Pen, segments: &[(recent::BattleMode, usize)]) -> f32 {
    seg_metrics(pen, segments, SEG_PAD_X, SEG_LABEL, SEG_COUNT).1
}

/// Segmented mode switch (approved mock variant B). Shrinks padding then font sizes if wider than `max_w`
/// so labels never clip or ellipsize in tight widths or longer languages. Returns its bottom.
pub(super) fn mode_switch(
    pen: &mut Pen,
    segments: &[(recent::BattleMode, usize)],
    active: recent::BattleMode,
    v: &View,
    x: f32,
    top: f32,
    max_w: f32,
) -> f32 {
    let (mut pad_x, mut label_sz, mut count_sz) = (SEG_PAD_X, SEG_LABEL, SEG_COUNT);
    let (mut widths, mut total) = seg_metrics(pen, segments, pad_x, label_sz, count_sz);
    if total > max_w {
        let slack = total - max_w;
        let shrink = (slack / (2.0 * segments.len() as f32)).clamp(0.0, SEG_PAD_X - 8.0);
        pad_x -= shrink;
        (widths, total) = seg_metrics(pen, segments, pad_x, label_sz, count_sz);
    }
    if total > max_w {
        let fixed = 2.0 * SEG_TRACK_PAD + segments.len() as f32 * (2.0 * pad_x + SEG_INNER_GAP) + SEG_GAP * segments.len().saturating_sub(1) as f32;
        let text_w = (total - fixed).max(1.0);
        let ratio = ((max_w - fixed) / text_w).clamp(11.0 / SEG_LABEL, 1.0);
        label_sz = (SEG_LABEL * ratio).clamp(11.0, SEG_LABEL);
        count_sz = (SEG_COUNT * ratio).clamp(10.0, SEG_COUNT);
        (widths, total) = seg_metrics(pen, segments, pad_x, label_sz, count_sz);
    }
    pen.fill(x, top, total, SEG_TRACK_H, 8.0, SEG_TRACK);
    let mut rects = Vec::with_capacity(segments.len());
    let mut sx = x + SEG_TRACK_PAD;
    for &seg_w in &widths {
        rects.push(Rect::new(sx, top + SEG_TRACK_PAD, seg_w, SEG_H));
        sx += seg_w + SEG_GAP;
    }
    if let Some(active_idx) = segments.iter().position(|(m, _)| *m == active) {
        let to = rects[active_idx];
        let from = rects.get(v.fx.mode_from).copied().unwrap_or(to);
        let t = anim::ease_at(&anim::INDICATOR, v.fx.mode, anim::INDICATOR_D);
        let pill = Rect::new(
            from.x + (to.x - from.x) * t,
            to.y,
            from.w + (to.w - from.w) * t,
            to.h,
        );
        pen.fill(pill.x, pill.y, pill.w, pill.h, 6.0, WHITE);
        pen.item(Kind::Border { rect: pill, radius: 6.0, color: RULE, width: 1.0 });
    }
    for ((m, count), r) in segments.iter().copied().zip(rects) {
        let on = m == active;
        let hover = v.hover == Some(Hit::Mode(m));
        let label_ink = (label_sz, if on { 600 } else { 500 }, if on || hover { INK } else { SEG_LABEL_OFF });
        let count_ink = (count_sz, 500, NOLOG);
        let line = r.y + base(SEG_H, label_sz);
        let lw = pen.width(m.label(), label_ink);
        pen.text(m.label(), r.x + pad_x, line, Align::Left, label_ink);
        pen.text(&format!("{count} 场"), r.x + pad_x + lw + SEG_INNER_GAP, line, Align::Left, count_ink);
        pen.hit(r, Hit::Mode(m));
        pen.tip(r, "mode_switch");
    }
    top + SEG_TRACK_H
}

pub(super) fn row_grid(kind: Rows, cols: &[Col], w: f32) -> (&'static [f32], f32) {
    let (narrow, wide) = (narrowest(w), wide(w));
    if !cols.contains(&Col::Tag) {
        return match (narrow, wide) {
            (true, _) => (&[40.0, 20.0, 0.0, 52.0, 70.0], 6.0),
            (_, false) => (&[44.0, 22.0, 0.0, 56.0, 74.0], 6.0),
            (_, true) => (&[46.0, 22.0, 0.0, 82.0, 82.0], 6.0),
        };
    }
    let wo = cols.contains(&Col::Wo);
    match (kind, narrow, wide) {
        (Rows::Day, true, _) => (&[38.0, 18.0, 0.0, 70.0, 56.0, 42.0], 4.0),
        (Rows::Day, _, false) if wo => (&[46.0, 22.0, 0.0, 76.0, 62.0, 48.0, 50.0], 6.0),
        (Rows::Day, _, false) => (&[46.0, 22.0, 0.0, 76.0, 62.0, 48.0], 6.0),
        (Rows::Day, _, true) if wo => (&[50.0, 24.0, 0.0, 96.0, 80.0, 56.0, 78.0], 6.0),
        (Rows::Day, _, true) => (&[50.0, 24.0, 0.0, 96.0, 80.0, 56.0], 6.0),
        (Rows::Pick, true, _) => (&[38.0, 18.0, 0.0, 70.0, 56.0], 4.0),
        (Rows::Pick, _, false) => (&[46.0, 22.0, 0.0, 76.0, 66.0, 60.0], 6.0),
        (Rows::Pick, _, true) => (&[50.0, 24.0, 0.0, 96.0, 80.0, 64.0], 6.0),
        // the three chances are as wide as their heads and what sets them apart; 伤害 keeps `BAND` clear of them
        (Rows::Hist, true, _) => (&[40.0, 0.0, 72.0, 42.0, 36.0, 40.0], 5.0),
        (Rows::Hist, _, false) => (&[44.0, 0.0, 76.0, 48.0, 42.0, 46.0, 64.0], 4.0),
        (Rows::Hist, _, true) => (&[46.0, 22.0, 0.0, 80.0, 78.0, 74.0, 82.0, 70.0, 48.0], 4.0),
    }
}
/// Columns at the left are left-aligned, the figures right-aligned.
pub(super) fn left_col(c: Col) -> bool {
    matches!(c, Col::Time | Col::Result | Col::Ship | Col::Tag)
}
/// The history's three chances lie on a band that reaches this far past the last of them.
pub(super) const BAND: f32 = 6.0;
pub(super) const HEAD: Ink = (15.0, 500, MUTE);
/// The left and right edge of that band.
pub(super) fn band(cols: &[Col], spans: &[(f32, f32)]) -> Option<(f32, f32)> {
    let at = |c| cols.iter().position(|x| *x == c).map(|i| spans[i]);
    Some((at(Col::Wo)?.0, at(Col::P5)?.1 + BAND))
}
/// A chance in the history under its head: how far its figures stand in from the column's right edge, so that two
/// digits are centred under a longer head, and where the line left of 5分钟胜率 goes, halfway to the column before.
pub(super) fn chance(pen: &Pen, col: Col, w: f32, span: (f32, f32), gap: f32, size: f32) -> (f32, f32) {
    // a head wider than its column ("Forecast") is drawn smaller to fit it: see `heads`
    let head = pen.width(recent::head(col, f64::from(w)), HEAD).min(span.1 - span.0);
    let inset = ((head - pen.width("00%", (size, 600, INK))) / 2.0).max(0.0).round();
    let widest = head.max(pen.width("100%", (size, 600, INK)) + inset);
    (inset, ((span.0 - gap + span.1 - widest) / 2.0).round())
}

/// One battle in `row` (whose left and right edges include the padding `pad`): a click opens it unless the app did
/// not log it. `bare`: a battle the app logged that /recent does not know, so there is no verdict and no damage.
#[allow(clippy::too_many_arguments)]
pub(super) fn battle_row(pen: &mut Pen, a: &Answer, b: &Brief, cols: &[Col], row: Rect, pad: f32, kind: Rows, v: &View, logged: bool, waiting: bool, imported: bool) {
    let w = cq(v);
    let narrow = narrowest(w);
    let (widths, gap) = row_grid(kind, cols, w);
    let spans = grid(row.x + pad, row.right() - pad, widths, gap);
    let id = Id::of(&b.id);
    let clan = !cols.contains(&Col::Tag) || b.mode == "clan";
    let bare = recent::is_bare(b, clan);
    let openable = recent::openable_in(b, clan);
    let grey = !openable && !logged;
    let hit = Hit::Open(id);
    if logged || openable {
        if v.hover == Some(hit) {
            pen.fill(row.x, row.y, row.w, row.h, 0.0, SOFT);
        }
        pen.hit(row, hit);
    }
    if v.stats.flash == Some(id) && v.fx.flash < 0.75 {
        pen.fill(row.x, row.y, row.w, row.h, 0.0, Color { a: 1.0 - anim::ease_at(&anim::PAGE_FADE, v.fx.flash - 0.15, 0.6), ..FLASH });
    }
    pen.hairline(row.x, row.y, row.w);
    let c = row.y + row.h / 2.0 + pen.hair / 2.0;
    let size = if narrow { 15.0 } else { 16.0 };
    let paint = |c: Color| if grey { NOLOG } else { c };
    let (big, quiet) = ((size, 600, paint(INK)), (15.0, 500, paint(MUTE)));
    let ship = recent::brief_ship_name(b, &a.ships, pen.zh);
    let result = hex(recent::result_color(b));
    let floor = if kind == Rows::Hist { pen.clip.y + 38.0 } else { NAV - 17.0 };
    let has_pre = cols.contains(&Col::Margin);
    let mut tag_rect = None;
    for (col, &(x0, x1)) in cols.iter().zip(&spans) {
        if kind == Rows::Hist && waiting && matches!(col, Col::Wo | Col::Margin | Col::P5) {
            continue;
        }
        let set = (kind == Rows::Hist && has_pre && matches!(col, Col::Wo | Col::Margin | Col::P5)).then(|| chance(pen, *col, w, (x0, x1), gap, size));
        let x = if left_col(*col) { x0 } else { x1 - set.map_or(0.0, |s| s.0) };
        let align = if left_col(*col) { Align::Left } else { Align::Right };
        let text = if bare && matches!(col, Col::Damage | Col::Rank) { "–".to_string() } else { recent::cell(b, *col, &ship, narrow) };
        // 分房优劣 is a ±100 scale beside two chances: tinted as in the day's two rows, so it reads as one of its own
        // (user, 2026-12-15: "分房优劣」列上底色")
        if let (Col::Wo, Rows::Hist, Some((tail, far))) = (col, kind, recent::wind(b.wo)) {
            let (tw, hue) = (pen.width(&text, big), hex(if tail { recent::TAIL_WIND } else { recent::HEAD_WIND }));
            pen.fill(x - tw - 6.0, c - 12.0, tw + 12.0, 24.0, 4.0, Color { a: recent::WIND_TINT[far - 1], ..hue });
        }
        match col {
            Col::Time if kind == Rows::Hist && !cols.contains(&Col::Result) => mid(pen, &text, x, c, align, (15.0, 600, paint(result))),
            Col::Time => mid(pen, &text, x, c, align, quiet),
            Col::Result => mid(pen, &text, x, c, align, (size, 600, paint(result))),
            Col::Ship => {
                mid_ell(pen, &text, x, c, x1 - x, big);
            }
            Col::Tag if bare => {}
            Col::Tag => {
                tag_rect = Some(tag(pen, x, c, &text, recent::battle_tone(&b.v), if narrow { 5.0 } else { 8.0 }, grey, x1 - x0));
            }
            Col::Rank if !bare => {
                let n = format!(" {}", b.rank);
                mid(pen, &n, x, c, Align::Right, big);
                mid(pen, "第", x - pen.width(&n, big), c, Align::Right, (size, 500, paint(MUTE)));
            }
            Col::Open => {
                let text = if logged || openable { "打开 ›" } else { "没记录" };
                mid(pen, text, x, c, align, if logged || openable { big } else { quiet });
            }
            _ => mid(pen, &text, x, c, align, if text == "–" || text == "没记录" { (size, 500, paint(MUTE)) } else { big }),
        }
        if let (Col::P5, Some((_, line))) = (col, set) {
            pen.fill(line, c - size * 0.75, pen.hair, size * 1.5, 0.0, RULE);
        }
    }
    let mut tip = recent::battle_tip_for(b, &ship, clan);
    if logged {
        tip.note = imported.then_some(recent::IMPORTED_NOTE);
    }
    pen.say(row, "row", Words::Table(tip, false), true, floor);
    // after "row" so hovering the verdict tag picks its own reason tip
    if let Some(t) = tag_rect {
        pen.say(t, "reason", Words::Text(recent::reason(b)), true, floor);
    }
    // after "row" so hovering the badge picks its own tip
    if kind == Rows::Hist
        && waiting
        && let Some((x0, x1)) = band(cols, &spans)
    {
        let ink = (13.0, 500, MUTE);
        let mw = pen.width("待补", ink) + 10.0;
        let r = Rect::new((x0 + x1 - mw) / 2.0, c - 10.0, mw, 20.0);
        pen.fill(r.x, r.y, r.w, r.h, 4.0, MARK);
        mid(pen, "待补", (x0 + x1) / 2.0, c, Align::Center, ink);
        pen.tip(r, "hist_waiting");
    }
}

/// The column heads of a battle table, `pad` in from the card at the left and `pad + BAR` at the right.
pub(super) fn battle_heads(pen: &mut Pen, cols: &[Col], kind: Rows, top: f32, v: &View) {
    let w = cq(v);
    let (left, right) = pen.pane;
    let (widths, gap) = row_grid(kind, cols, w);
    let spans = grid(left + 12.0, right - 12.0 - BAR, widths, gap);
    let has_pre = cols.contains(&Col::Margin);
    let ink = HEAD;
    for (col, &(x0, x1)) in cols.iter().zip(&spans) {
        let text = recent::head(*col, f64::from(w));
        let x = if left_col(*col) { x0 } else { x1 };
        if left_col(*col) {
            mid(pen, text, x, top + 16.0, Align::Left, ink);
        } else {
            // a figure's head stays in its column ("Forecast" over a narrow 预判): smaller, down to 11, then cut
            let room = x1 - x0;
            let ink = ((ink.0 * room / pen.width(text, ink)).clamp(11.0, ink.0), ink.1, ink.2);
            let lh = ink.0 * 1.5;
            pen.ell(text, x, top + 16.0 - lh / 2.0 + base(lh, ink.0), room, Align::Right, ink);
        }
        if kind == Rows::Hist && has_pre && *col == Col::P5 {
            let size = if narrowest(w) { 15.0 } else { 16.0 };
            let line = chance(pen, *col, w, (x0, x1), gap, size).1;
            pen.fill(line, top + 16.0 - 11.25, pen.hair, 22.5, 0.0, RULE);
        }
        if let Some(t) = recent::head_tip(*col, kind == Rows::Hist) {
            let tw = pen.width(text, ink);
            let r = if left_col(*col) { Rect::new(x0, top + 4.75, tw, 22.5) } else { Rect::new(x1 - tw, top + 4.75, tw, 22.5) };
            pen.say(r, "head", Words::Text(t.into()), false, 0.0);
        }
    }
}

/// A grey strip across a table that says what changes below it.
pub(super) fn divider(pen: &mut Pen, left: f32, right: f32, y: f32, text: &str) {
    pen.fill(left, y, right - left, 24.0, 0.0, SOFT);
    pen.hairline(left, y, right - left);
    pen.text(text, (left + right) / 2.0, y + base(24.0, 15.0), Align::Center, (15.0, 500, MUTE));
}
