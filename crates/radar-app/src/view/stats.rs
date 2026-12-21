//! 战绩, drawn with the right pane's `Pen`; 历史 is in history.rs, what both share in parts.rs. Every size and colour
use super::parts::*;
use super::*;
use crate::recent::{Answer, Card, Group};

/// What /recent said last, and whether asking again failed since.
pub struct Got {
    pub answer: Answer,
    pub down: bool,
}

/// What the pages beside the battle are drawn from.
#[derive(Clone, Copy, Default)]
pub struct Lists<'a> {
    pub history: Option<&'a [Past]>,
    pub recent: Option<&'a Got>,
    /// The recording player's name, for the day list: /recent does not carry it.
    pub me: Option<&'a str>,
    /// Active account for the top-bar account switch, set only when more than one account exists.
    pub account: Option<&'a recent::Account>,
    /// The game installs found, for 设置, and which one the server follows.
    pub games: &'a [GameRow],
    pub game: Option<usize>,
    /// Why the folder picked by hand was not taken; empty when there is nothing to say.
    pub game_pick: &'a str,
    /// What 导出数据 and 导入数据 say on their right: that one is running, or how the last one went; empty before any.
    pub backup: [&'a str; 2],
    /// The newer release found, for 设置 and the window about it.
    pub release: Option<&'a crate::update::Release>,
    /// 录像回放 (实验): the replayed battle on show, and what its row in 设置 says (that one is being prepared, or why
    /// the last one failed; empty before any).
    pub playback: Option<&'a Playback>,
    pub replay: &'a str,
    /// the last one went; empty before any.
    pub notes: Option<&'a radar_core::notes::Notes>,
    pub contacts: &'a str,
    pub watchlist: &'a str,
    /// The groups read from the game and not yet put on, to pick from; the folder the mod would go into, said in the
    /// window that asks.
    pub found: &'a [radar_core::notes::Group],
    pub found_targets: &'a [String],
    pub mod_at: &'a str,
    /// 主播模式's friends mod, for its row in 设置: none while the switch is off.
    pub friends: Option<radar_core::streamer::Link>,
    /// That mod in some build of the game, 主播模式's or 小本本's: 删除 mod beside 主播模式.
    pub mod_in: bool,
    /// 删除 mod failed (the game holding the folder, most likely): said in red in its row.
    pub drop_failed: bool,
    /// 小本本's open foldable sections (by key: `Some(tag)` or `None` for 未贴标签), opened person `(section, account)`,
    /// and the full tag pending deletion when `View::mod_ask == Some(Ask::DropTag)`.
    pub book_open: &'a [Option<String>],
    pub book: Option<&'a (BookSec, u64)>,
    pub drop_tag: Option<&'a str>,
    /// Whether the release's first answering line is GitHub itself (line 0).
    pub from_github: bool,
    /// Overrides `crate::update::running()` for offscreen shots and tests.
    pub running: Option<&'a str>,
    /// 帮助和反馈: feedback card state when on the help tab.
    pub feedback: Option<FeedbackView<'a>>,
    /// Cached `history::hist_rows` so `history` and `mode_segments` don't clone/sort every frame.
    pub hist_days: Option<&'a [(String, Vec<history::Entry>)]>,
}

/// Outcome of the last feedback send, shown in place inside the feedback card.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum FeedbackStatus {
    #[default]
    Idle,
    Sending,
    Sent(String),
    OverQuota,
    Failed(String),
}

/// Borrowed view state for the feedback card on the help page.
#[derive(Clone, Copy, Debug)]
pub struct FeedbackView<'a> {
    pub open: bool,
    pub draft: &'a str,
    pub remaining: usize,
    pub status: &'a FeedbackStatus,
}

/// An install as 设置 lists it: its folder, and where it was found and when it was last played.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct GameRow {
    pub path: String,
    pub note: String,
}

/// Segments shown in the mode switch on 战绩: modes whose 7-day summary has battles.
pub(crate) fn stats_mode_segments(a: &Answer) -> Vec<(recent::BattleMode, usize)> {
    recent::BattleMode::ALL
        .into_iter()
        .filter_map(|m| {
            let s = a.summary_for(m.key()).filter(|s| !s.days.is_empty())?;
            let n = s.periods.get("7d").and_then(Option::as_ref)?.total.battles as usize;
            (n > 0).then_some((m, n))
        })
        .collect()
}

/// The 战绩 page under the tab bar, its top at `y`. Returns its bottom.
pub(super) fn page(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    let Some(got) = d.recent else { return y };
    let a = &got.answer;
    let segments = stats_mode_segments(a);
    let mode = super::history::active_mode(v.mode, &segments);
    let clan = mode == recent::BattleMode::Clan;
    let (y, card_gap) = if segments.len() >= 2 {
        (mode_switch(pen, &segments, mode, v, pen.pane.0, y + 6.0, pen.pane.1 - pen.pane.0), 10.0)
    } else {
        (y, 12.0)
    };
    let summary = a.summary_for(mode.key());
    let week = summary.and_then(|s| s.periods.get("7d").and_then(Option::as_ref));
    let (Some(summary), Some(week), false) = (summary, week, summary.is_none_or(|s| s.days.is_empty())) else {
        let y = notice(pen, got, y);
        // the first read of old replays is not "no battles yet"
        return if a.syncing || a.import.is_some() { y } else { empty(pen, mode, y) };
    };
    let mut y = day_list(pen, d, a, summary, week, mode, v, y + card_gap);
    if mode == recent::BattleMode::Ranked {
        let line = y + 6.0 + base(20.0, 13.5);
        pen.ell("排位为未开发功能，可能不准", pen.pane.0 + 2.0, line, pen.pane.1 - pen.pane.0 - 4.0, Align::Left, (13.5, 500, Color::hex(0x9a6b00, 1.0)));
        y += 26.0;
    }
    y = notice(pen, got, y);
    let shown = v.stats.shown.and_then(|k| summary.days.get_key_value(k.as_str()));
    let (day, card) = shown.map_or((None, week), |(k, c)| (Some(k.as_str()), c));
    let logged = if day.is_some() { super::history::logged_map(d) } else { HashMap::new() };
    // the old day fades, then the new one comes in block by block
    let fx = v.fx;
    let out = if v.stats.shown != v.stats.day && fx.out < anim::DAY_OUT_D {
        1.0 - anim::ease_at(&anim::DAY_OUT, fx.out, anim::DAY_OUT_D)
    } else {
        1.0
    };
    let block = |pen: &mut Pen, i: usize, draw: &mut dyn FnMut(&mut Pen) -> f32| {
        let mut bottom = 0.0;
        let t = anim::ease_at(&anim::DATA_CARD, fx.enter - 0.03 * i as f32, anim::DATA_CARD_D);
        pen.with_group(0.0, 8.0 * (1.0 - t), 1.0, (0.0, 0.0), out * t, |pen| {
            bottom = draw(pen);
        });
        bottom
    };
    y = block(pen, 0, &mut |pen| summary_block(pen, a, card, day.is_some(), clan, v, y));
    y = block(pen, 1, &mut |pen| chart(pen, a, summary, card, day, clan, &logged, v, y));
    if day.is_some() {
        y = block(pen, 2, &mut |pen| rows_table(pen, a, card, day, mode, &logged, v, y));
    }
    y = block(pen, 3, &mut |pen| division(pen, card, day, clan, v, y));
    y = block(pen, 4, &mut |pen| ships_table(pen, a, card, day, clan, v, y));
    // what all the records say of the user: under the random week, not under one day or other modes
    if day.is_none() && mode == recent::BattleMode::Pvp { block(pen, 5, &mut |pen| super::review::portrait(pen, a, v, y)) } else { y }
}

/// No battles yet: one card.
fn empty(pen: &mut Pen, mode: recent::BattleMode, y: f32) -> f32 {
    let (left, right) = pen.pane;
    let top = y + 12.0;
    pen.fill(left, top, right - left, 25.6 + 44.0, 8.0, WHITE);
    pen.text(recent::empty_for(mode), left + 16.0, top + 22.0 + base(25.6, 16.0), Align::Left, (16.0, 400, MUTE));
    top + 25.6 + 44.0
}

/// One row a day, the 7-day total on top; the day picked has a marker that slides.
fn day_list(pen: &mut Pen, d: &Lists, a: &Answer, summary: &recent::Summary, week: &Card, mode: recent::BattleMode, v: &View, top: f32) -> f32 {
    let narrow = narrowest(cq(v));
    let clan = mode == recent::BattleMode::Clan;
    let (pad, cols): (f32, &[f32]) = match (clan, narrow) {
        (true, true) => (12.0, &[92.0, 48.0, 0.0, 62.0, 68.0]),
        (true, false) => (16.0, &[92.0, 48.0, 0.0, 68.0, 78.0]),
        (false, true) => (12.0, &[74.0, 40.0, 0.0, 62.0, 62.0, 44.0]),
        (false, false) => (16.0, &[92.0, 48.0, 0.0, 68.0, 72.0, 50.0]),
    };
    let (left, right) = pen.pane;
    let keys: Vec<Option<&String>> = std::iter::once(None).chain(summary.days.keys().rev().map(Some)).collect();
    let height = 32.0 + 40.0 * keys.len() as f32;
    let frame = Rect::new(left, top, right - left, height);
    pen.fill(frame.x, frame.y, frame.w, frame.h, 8.0, WHITE);
    let col = grid(left + pad, right - pad, cols, 0.0);
    let today = today(a);
    // the marker, under the rows
    let picked = keys.iter().position(|k| k.map(|k| Day::of(k)) == v.stats.day).unwrap_or(0) as f32;
    let at = v.fx.marker_from + (picked - v.fx.marker_from) * anim::ease_at(&anim::DAY_MARKER, v.fx.marker, anim::DAY_MARKER_D);
    pen.item(Kind::PushClip { rect: frame, radius: 8.0 });
    pen.fill(left, top + 32.0 + 40.0 * at, frame.w, 40.0, 0.0, MARK);
    pen.fill(left, top + 32.0 + 40.0 * at, 3.0, 40.0, 0.0, INK);
    pen.item(Kind::PopClip);
    let head = (15.0, 500, MUTE);
    let c = top + 16.0;
    let mode_name = crate::lang::t(mode.label());
    let me = d.me.map_or_else(|| mode_name.clone().into_owned(), |n| format!("{n} · {mode_name}"));
    pen.cut(&me, col[0].0, c - head.0 * 0.75 + base(head.0 * 1.5, head.0), col[2].1 - col[0].0, Align::Left, head);
    mid(pen, "胜率", col[3].1, c, Align::Right, head);
    mid(pen, "伤害", col[4].1, c, Align::Right, head);
    if !clan {
        mid(pen, "PR", col[5].1, c, Align::Right, head);
    }
    pen.tip(Rect::new(left, top, frame.w, 32.0), "days");
    let size = if narrow { 15.0 } else { 16.5 };
    let (vis_top, vis_bot) = (pen.clip.y - 40.0, pen.clip.bottom() + 0.5);
    for (i, key) in keys.iter().enumerate() {
        let y = top + 32.0 + 40.0 * i as f32;
        if y > vis_bot {
            break;
        }
        if y + 40.0 < vis_top {
            continue;
        }
        let hit = Hit::Day(key.map(|k| Day::of(k)));
        let on = hit == Hit::Day(v.stats.day);
        if v.hover == Some(hit) && !on {
            pen.fill(left, y, frame.w, 40.0, 0.0, SOFT);
        }
        pen.hairline(left, y, frame.w);
        let card = key.map_or(week, |k| &summary.days[k]);
        let r = recent::day_row(key.map(String::as_str), card, &today, narrow);
        let c = y + 20.0 + pen.hair / 2.0;
        // the count is right-aligned and may be wider than its column ("26 games"): the name gives way
        let count_x = col[1].1 - pen.width(&r.count, (15.0, 500, MUTE)) - 8.0;
        mid_ell(pen, &r.name, col[0].0, c, (col[0].1 - col[0].0).min(count_x - col[0].0), (size, 600, INK));
        mid(pen, &r.count, col[1].1, c, Align::Right, (15.0, 500, MUTE));
        let tag_rect = if !r.tag.is_empty() {
            let tx = col[2].0 + if narrow { 8.0 } else { 12.0 };
            Some(tag(pen, tx, c, &r.tag, r.tone, if narrow { 5.0 } else { 8.0 }, false, col[2].1 - tx))
        } else {
            None
        };
        let ink = (size, 600, if on { MUTE } else { INK });
        mid(pen, &r.win, col[3].1, c, Align::Right, ink);
        mid(pen, &r.damage, col[4].1, c, Align::Right, ink);
        if !clan {
            mid(pen, &r.pr, col[5].1, c, Align::Right, (size, 600, hex(r.pr_color)));
        }
        pen.hit(Rect::new(left, y, frame.w, 40.0), hit);
        if let Some(t) = tag_rect {
            pen.say(t, "day_tag", Words::Text(r.tip), false, 0.0);
        }
    }
    top + height
}

/// The numbers before the day changed, counted towards those of `g`.
fn counted(g: &Group, fx: Fx) -> [f32; 7] {
    let to = [recent::gap(g.pr.unwrap_or(0.0)) as f32, g.pr.unwrap_or(0.0) as f32, g.battles as f32, g.win as f32, g.damage as f32, g.kills as f32, g.xpw as f32];
    let t = anim::ease_at(&anim::DATA_COUNT, fx.enter, anim::DATA_COUNT_D);
    std::array::from_fn(|i| fx.from[i] + (to[i] - fx.from[i]) * t)
}
/// What the counters start from when the day changes: banner gap, PR, then the five tiles.
pub fn numbers(g: &Group) -> [f32; 7] {
    counted(g, Fx::default())
}

/// The coloured banner (omitted for clan battles), the five tiles and the period under them.
fn summary_block(pen: &mut Pen, a: &Answer, card: &Card, one_day: bool, clan: bool, v: &View, y: f32) -> f32 {
    let (cw, narrow) = (cq(v), narrowest(cq(v)));
    let (left, right) = pen.pane;
    let g = &card.total;
    let n = counted(g, v.fx);
    let mut top = y + 14.0;
    if !clan {
        let b = recent::banner(g.pr, narrow);
        pen.fill(left, top, right - left, 49.0, 6.0, hex(b.color));
        let line = top + 34.0;
        let white = |size, weight| (size, weight, WHITE);
        let nw = pen.width(&b.name, white(if narrow { 20.0 } else { 22.0 }, 700));
        pen.text(&b.name, left + 14.0, line, Align::Left, white(if narrow { 20.0 } else { 22.0 }, 700));
        let lead = b.gap.map_or(b.lead.clone(), |_| format!("{}{}", b.lead, n[0].round()));
        pen.text(&lead, left + 14.0 + nw + 8.0, line, Align::Left, white(15.0, 500));
        let pr = if g.pr.is_some() { recent::sp(Some(f64::from(n[1]))) } else { b.pr.clone() };
        let pw = pen.width(&pr, white(26.0, 700));
        pen.text(&pr, right - 14.0, line, Align::Right, white(26.0, 700));
        pen.text("PR: ", right - 14.0 - pw, line, Align::Right, white(16.0, 600));
        pen.tip(Rect::new(left, top, right - left, 49.0), "pr");
        top += 49.0 + 8.0;
    }

    let tiles = recent::tiles(g);
    let shown = [n[2].round().to_string(), recent::p2(Some(f64::from(n[3]))), recent::sp(Some(f64::from(n[4]))), recent::f2(Some(f64::from(n[5]))), recent::sp(Some(f64::from(n[6])))];
    let gap = if narrow { 6.0 } else { 8.0 };
    let (pad, size, numline, h) = match cw {
        _ if narrow => (5.0, 19.0, 24.0, 55.5),
        w if wide(w) => (6.0, 28.0, 33.0, 66.5),
        _ => (6.0, 24.0, 29.0, 62.5),
    };
    let tw = (right - left - 4.0 * gap) / 5.0;
    for (i, (label, _, color)) in tiles.iter().enumerate() {
        let x = left + (tw + gap) * i as f32;
        pen.fill(x, top, tw, h, 8.0, WHITE);
        pen.text(label, x + tw / 2.0, top + pad + base(22.5, 15.0), Align::Center, (15.0, 500, MUTE));
        pen.tip(Rect::new(x, top + pad, tw, 22.5), "tiles");
        let fg = match color {
            Some(c) if !(clan && matches!(i, 2 | 3)) => hex(*c),
            _ => INK,
        };
        pen.text(&shown[i], x + tw / 2.0, top + pad + 22.5 + base(numline, size), Align::Center, (size, 700, fg));
    }
    let top = top + h + 8.0;
    let span = recent::span(&card.from, &card.to, one_day) + if a.syncing { recent::STILL_READING } else { "" };
    pen.text(&span, (left + right) / 2.0, top + base(22.5, 15.0), Align::Center, (15.0, 500, MUTE));
    top + 22.5
}

/// The chart: each day's win rate for the 7-day total, a column of two tiles a battle for a day.
#[allow(clippy::too_many_arguments)]
fn chart(pen: &mut Pen, a: &Answer, summary: &recent::Summary, card: &Card, day: Option<&str>, clan: bool, logged: &HashMap<&str, &Past>, v: &View, y: f32) -> f32 {
    let place = recent::place(day);
    let Some(day) = day else {
        let top = heading(pen, y, "每日胜率", if clan { "daily_clan" } else { "daily" }, &[(place, false)], None, 0.0);
        return daily(pen, summary, card, clan, v, top);
    };
    if clan {
        return y;
    }
    let title = recent::hand_title(day == today(a));
    if card.wo_n == 0 {
        let top = heading(pen, y, title, "hand", &[(place, false)], None, 0.0);
        let (left, right) = pen.pane;
        let lines = wrap(&crate::lang::t(recent::NO_WO_DAY), right - left - 32.0, &|t| pen.wide(t, (15.0, 400, SAY))).len() as f32;
        pen.fill(left, top, right - left, 20.0 + 24.0 * lines, 8.0, WHITE);
        sentences(pen, &[(recent::NO_WO_DAY.into(), false)], left + 16.0, top + 10.0 + base(24.0, 15.0), right - left - 32.0);
        return top + 20.0 + 24.0 * lines;
    }
    let top = heading(pen, y, title, "hand", &recent::lean_line(&place, card.lean.as_ref()), None, 0.0);
    hand(pen, a, card, logged, v, top)
}

/// Swatches and words over a chart; returns the chart's top.
fn legend(pen: &mut Pen, x: f32, room: f32, top: f32, items: &[(Option<(Color, bool)>, &str)]) -> f32 {
    let ink = (15.0, 400, MUTE);
    let line = top + base(19.0, 15.0);
    pen.item(Kind::PushClip { rect: Rect::new(x, top, room, 19.0), radius: 0.0 });
    let mut at = x;
    for (swatch, text) in items {
        if let Some((color, round)) = swatch {
            pen.fill(at, top + 6.0, 10.0, 10.0, if *round { 5.0 } else { 2.0 }, *color);
            at += 15.0;
        }
        pen.text(text, at, line, Align::Left, ink);
        at += pen.width(text, ink) + 14.0;
    }
    pen.item(Kind::PopClip);
    top + 19.0 + 4.0
}

/// Two rows of tiles, a column a battle, the oldest at the left: how the room leaned on top, the result under it.
/// A day too long for one line goes on in a second pair of rows.
fn hand(pen: &mut Pen, a: &Answer, card: &Card, logged: &HashMap<&str, &Past>, v: &View, top: f32) -> f32 {
    let (left, right) = pen.pane;
    let card_at = pen.card(top);
    let (ox, wd) = (left + 16.0, right - left - 32.0);
    let hue = |tail: bool| hex(if tail { recent::TAIL_WIND } else { recent::HEAD_WIND });
    let mut items = vec![(Some((hue(true), false)), recent::HAND_LEGEND[0]), (Some((hue(false), false)), recent::HAND_LEGEND[1]), (None, recent::HAND_LEGEND[2])];
    if (card.wo_n as usize) < card.rows.len() {
        items.push((None, recent::HAND_LEGEND[3]));
    }
    let oy = legend(pen, ox, wd, top + 10.0, &items);
    let quiet = (15.0, 500, MUTE);
    // the row names' column, a tile's height, the gap between tiles
    // the row names' column is as wide as its longer name ("マッチ" is wider than "分房")
    let l = recent::HAND_ROWS.iter().map(|t| pen.width(t, quiet) + 6.0).fold(36.0, f32::max);
    let (th, gap) = (26.0, 2.0);
    let (per, slot) = recent::tile_lines(card.rows.len(), f64::from(wd - l));
    // a narrow slot takes smaller figures; the two-character word under a column leaves 3 between it and its neighbour's
    let (slot, size, small) = (slot as f32, if slot >= 32.0 { 15.0 } else { 13.0 }, ((slot as f32 - 3.0) / 2.0).floor().clamp(11.0, 13.0));
    // a word wider than its column ("Clutch") goes on a second line under every other column, so neighbours do not meet
    let words: Vec<&str> = card.rows.iter().filter_map(recent::upset).collect();
    let staggered = words.iter().any(|w| pen.width(w, (small, 600, INK)) > slot - 3.0);
    let word_h = if words.is_empty() { 0.0 } else if staggered { 30.0 } else { 16.0 };
    let (plain, n) = (recent::Tone::Neutral.colors(), card.rows.len() as f32);
    let lines = card.rows.len().div_ceil(per);
    let mut y = oy + 4.0;
    for (k, line) in card.rows.chunks(per).enumerate() {
        let low = y + th + gap;
        mid(pen, recent::HAND_ROWS[0], ox, y + th / 2.0, Align::Left, quiet);
        mid(pen, recent::HAND_ROWS[1], ox, low + th / 2.0, Align::Left, quiet);
        for (i, row) in line.iter().enumerate() {
            let (x, w, id) = (ox + l + slot * i as f32, slot - gap, Id::of(&row.id));
            let first = pen.items.len();
            let wind = recent::wind(row.wo);
            let ground = wind.map_or(hex(plain.0), |(tail, far)| Color { a: recent::WIND_TINT[far - 1], ..hue(tail) });
            pen.fill(x, y, w, th, 3.0, ground);
            mid(pen, &recent::wind_text(row.wo), x + w / 2.0, y + th / 2.0, Align::Center, (size, 600, if wind.is_some() { INK } else { hex(plain.1) }));
            let result = hex(recent::result_color(row));
            pen.fill(x, low, w, th, 3.0, result);
            mid(pen, recent::result(row), x + w / 2.0, low + th / 2.0, Align::Center, (size, 600, WHITE));
            if let Some(word) = recent::upset(row) {
                let down = if staggered && i % 2 == 1 { 14.0 } else { 0.0 };
                mid(pen, word, x + w / 2.0, low + th + 9.0 + down, Align::Center, (small, 600, result));
            }
            let column = Rect::new(x, y, w, 2.0 * th + gap);
            if v.stats.pick == Some(id) {
                pen.item(Kind::Border { rect: Rect::new(x - 1.0, y - 1.0, w + 2.0, column.h + 2.0), radius: 4.0, color: INK, width: 2.0 });
            } else if v.hover == Some(Hit::Pick(id)) {
                pen.fill(column.x, column.y, column.w, column.h, 3.0, Color { a: 0.14, ..INK });
            }
            // the columns come in one after the other, the oldest first
            let delay = 0.04 + 0.18 * (k * per + i) as f32 / n.max(1.0);
            let g = anim::ease_at(&anim::DATA_BAR, v.fx.grow - delay, anim::DATA_BAR_D);
            shade(&mut pen.items[first..], g.clamp(0.0, 1.0), 0.0, 4.0 * (1.0 - g));
            let area = Rect::new(x, y, slot, column.h + word_h);
            pen.hit(area, Hit::Pick(id));
            let ship = recent::ship_name(&row.ship, &a.ships, pen.zh);
            pen.say(area, "bar", Words::Text(recent::bar_tip(row, &ship)), true, NAV - 17.0);
        }
        // the time axis: this line's two ends; the right one keeps clear of the left one under a short line
        let (from, to) = recent::hand_ends(line, k == 0, k + 1 == lines);
        let at = low + th + word_h + base(22.0, 15.0);
        pen.text(&from, ox + l, at, Align::Left, quiet);
        let end = (ox + l + slot * line.len() as f32 - gap).max(ox + l + pen.width(&from, quiet) + 16.0 + pen.width(&to, quiet));
        pen.text(&to, end, at, Align::Right, quiet);
        y = low + th + word_h + 22.0 + if k + 1 < lines { 8.0 } else { 0.0 };
    }
    let say_top = y + 6.0;
    let lines = sentences(pen, &recent::say(card), ox, say_top + base(24.0, 15.0), wd);
    let mut bottom = say_top + 24.0 * lines as f32 + 10.0;
    // the battle picked from the chart, as a row right under it
    if let Some(row) = v.stats.pick.and_then(|p| card.rows.iter().find(|r| Id::of(&r.id) == p)) {
        let y = bottom - 2.0;
        let cols = recent::picked_cols(f64::from(cq(v)));
        let past = logged.get(row.id.as_str());
        let k = anim::ease_at(&anim::DRAWER_OPEN, v.fx.pick, 0.20);
        pen.with_group(0.0, 6.0 * (1.0 - k), 1.0, (0.0, 0.0), k, |pen| {
            battle_row(pen, a, row, &cols, Rect::new(left, y, right - left, 36.0), 16.0, Rows::Pick, v, past.is_some(), false, past.is_some_and(|p| p.battle.imported));
        });
        bottom = y + 36.0 + 10.0;
    }
    if let Some(l) = card.lean {
        bottom = lean_tiles(pen, &l, ox, wd, bottom) + 12.0;
    }
    pen.grow(card_at, bottom - top);
    bottom
}

/// Each day's win rate, and how far the day's rooms leaned (分房波动) in grey beside it, with its two parts — against
fn daily(pen: &mut Pen, summary: &recent::Summary, card: &Card, clan: bool, v: &View, top: f32) -> f32 {
    let (left, right) = pen.pane;
    let card_at = pen.card(top);
    let (ox, wd) = (left + 16.0, right - left - 32.0);
    let dark = hex(0x3d4650);
    let (against, for_) = (hex(recent::HEAD_WIND), hex(recent::TAIL_WIND));
    // the legend: a line and a dashed line, each before its words, then the two parts' swatches
    let oy = top + 10.0 + 19.0 + 4.0;
    pen.item(Kind::PushClip { rect: Rect::new(ox, top + 10.0, wd, 19.0), radius: 0.0 });
    let ink = (15.0, 400, MUTE);
    let line = top + 10.0 + base(19.0, 15.0);
    pen.fill(ox, top + 18.0, 18.0, 3.0, 0.0, dark);
    pen.text(recent::DAILY_LEGEND[0], ox + 23.0, line, Align::Left, ink);
    if !clan {
        let x2 = ox + 23.0 + pen.width(recent::DAILY_LEGEND[0], ink) + 14.0;
        pen.item(Kind::Line { points: vec![(x2, top + 20.0), (x2 + 18.0, top + 20.0)], width: 2.0, color: DEAD, dash: None });
        pen.text(recent::DAILY_LEGEND[1], x2 + 23.0, line, Align::Left, ink);
        let mut x3 = x2 + 23.0 + pen.width(recent::DAILY_LEGEND[1], ink) + 14.0;
        for (color, text) in [(against, recent::DAILY_LEGEND[2]), (for_, recent::DAILY_LEGEND[3])] {
            pen.fill(x3, top + 16.0, 10.0, 10.0, 2.0, color);
            pen.text(text, x3 + 15.0, line, Align::Left, ink);
            x3 += 15.0 + pen.width(text, ink) + 14.0;
        }
    }
    pen.item(Kind::PopClip);

    let days: Vec<(&String, &Card)> = summary.days.iter().collect();
    let n = days.len();
    let hh = recent::daily_height(n) as f32;
    let (l, r, t, b) = (44.0, 14.0, 30.0, 44.0);
    let ins = if n > 1 { (56.0f32).min((wd - l - r) / (2.0 * n as f32)) } else { 0.0 };
    let x = |i: usize| ox + l + ins + (wd - l - r - 2.0 * ins) * if n == 1 { 0.5 } else { i as f32 / (n - 1) as f32 };
    let (lo, hi) = recent::daily_axis(&days.iter().map(|(_, c)| (c.total.win, c.lean.map(|l| l.spread))).collect::<Vec<_>>());
    let y = |p: f64| oy + t + (hh - t - b) * (1.0 - ((p - lo) / (hi - lo)) as f32);
    let quiet = (15.0, 500, MUTE);
    for p in [lo, 0.5, hi] {
        let dash = (p == 0.5).then_some((4.0, 4.0));
        pen.item(Kind::Line { points: vec![(ox + l, y(p)), (ox + wd - r, y(p))], width: 1.0, color: if p == 0.5 { DEAD } else { LINE }, dash });
        pen.text(&format!("{}%", (p * 100.0).round()), ox + l - 8.0, y(p) + 5.0, Align::Right, quiet);
    }
    // the lines come in from the left
    let reveal = anim::ease_at(&anim::DATA_COUNT, v.fx.grow - 0.04, 0.36);
    pen.item(Kind::PushClip { rect: Rect::new(ox, oy, wd * reveal, hh), radius: 0.0 });
    // the columns first, under the lines: against at the bottom, for on top, as tall together as the spread
    for (i, (_, c)) in days.iter().enumerate() {
        let Some(l) = c.lean.filter(|l| l.punish + l.carry > 0.0) else { continue };
        let (bottom, peak) = (y(0.0), y(l.spread));
        let split = bottom - (bottom - peak) * (l.punish / (l.punish + l.carry)) as f32;
        pen.fill(x(i) - 6.0, split, 12.0, bottom - split, 0.0, against);
        pen.fill(x(i) - 6.0, peak, 12.0, split - peak, 0.0, for_);
    }
    let wo: Vec<(f32, f32)> = days.iter().enumerate().filter_map(|(i, (_, c))| c.lean.map(|l| (x(i), y(l.spread)))).collect();
    match wo.len() {
        0 => {}
        // solid: the dashed line across is the 50% of the win rate
        1 => pen.item(Kind::Line { points: vec![(wo[0].0 - 18.0, wo[0].1), (wo[0].0 + 18.0, wo[0].1)], width: 2.0, color: DEAD, dash: None }),
        _ => pen.item(Kind::Line { points: wo, width: 2.0, color: DEAD, dash: None }),
    }
    if n > 1 {
        pen.item(Kind::Line { points: days.iter().enumerate().map(|(i, (_, c))| (x(i), y(c.total.win / 100.0))).collect(), width: 2.5, color: dark, dash: None });
    }
    pen.item(Kind::PopClip);
    let dots = pen.items.len();
    for (i, (key, c)) in days.iter().enumerate() {
        // the higher of a day's two dots has its number above, the lower below: they never sit on each other
        // (the prototype always put the dashed one's below, which real data overlapped)
        let wo_up = c.lean.is_some_and(|l| l.spread > c.total.win / 100.0);
        if let Some(l) = c.lean {
            let (cx, cy) = (x(i), y(l.spread));
            pen.fill(cx - 5.0, cy - 5.0, 10.0, 10.0, 5.0, WHITE);
            pen.item(Kind::Border { rect: Rect::new(cx - 5.0, cy - 5.0, 10.0, 10.0), radius: 5.0, color: DEAD, width: 2.0 });
            // beside the dot, clear of its column
            pen.text(&recent::spread_text(&l), cx + 10.0, cy + 5.0, Align::Left, quiet);
            pen.say(Rect::new(cx - 6.0, cy - 6.0, 12.0, 12.0), "daily_wo", Words::Text(recent::daily_lean_tip(key, &l)), false, 0.0);
        }
        let (cx, cy) = (x(i), y(c.total.win / 100.0));
        let color = if c.total.win >= 50.0 { recent::WIN_GREEN } else { recent::LOSS_RED };
        pen.fill(cx - 7.0, cy - 7.0, 14.0, 14.0, 7.0, hex(color));
        pen.item(Kind::Border { rect: Rect::new(cx - 7.75, cy - 7.75, 15.5, 15.5), radius: 7.75, color: WHITE, width: 1.5 });
        let below = wo_up && cy + 23.0 <= oy + hh - 38.0;
        pen.text(&recent::p2(Some(c.total.win)), cx, cy + if below { 23.0 } else { -12.0 }, Align::Center, (15.0, 600, INK));
        let hit = Rect::new(cx - 14.0, cy - 14.0, 28.0, 28.0);
        pen.hit(hit, Hit::Day(Some(Day::of(key))));
        pen.say(hit, "daily_win", Words::Text(recent::daily_win_tip(key, c)), false, 0.0);
    }
    shade(&mut pen.items[dots..], anim::ease_at(&anim::PAGE_FADE, v.fx.grow - 0.26, 0.20), 0.0, 0.0);
    for (i, (key, c)) in days.iter().enumerate() {
        pen.text(key.get(5..).unwrap_or(key), x(i), oy + hh - 22.0, Align::Center, quiet);
        pen.text(&format!("{} 场", c.total.battles), x(i), oy + hh - 4.0, Align::Center, quiet);
    }
    let mut bottom = oy + hh + 10.0;
    if !clan {
        let missing: Vec<&str> = days.iter().filter(|(_, c)| c.lean.is_none()).map(|(k, _)| k.as_str()).collect();
        if let Some(text) = recent::no_wo_days(&missing) {
            let lines = sentences(pen, &[(text, false)], ox, oy + hh + 8.0 + base(24.0, 15.0), wd);
            bottom = oy + hh + 8.0 + 24.0 * lines as f32 + 10.0;
        }
    }
    // the whole span's rooms
    if let Some(l) = card.lean {
        bottom = lean_tiles(pen, &l, ox, wd, bottom) + 12.0;
    }
    pen.grow(card_at, bottom - top);
    bottom
}

/// A card's four room figures in a row of tiles at `top`, each explained on hover; returns their bottom.
fn lean_tiles(pen: &mut Pen, l: &recent::Lean, ox: f32, wd: f32, top: f32) -> f32 {
    let (gap, h) = (8.0, 54.0);
    let tw = (wd - 3.0 * gap) / 4.0;
    let ground = hex(recent::Tone::Neutral.colors().0);
    for (i, ((label, tip), figure)) in recent::LEAN_TILES.iter().zip(recent::lean_figures(l)).enumerate() {
        let x = ox + (tw + gap) * i as f32;
        pen.fill(x, top, tw, h, 6.0, ground);
        mid(pen, label, x + tw / 2.0, top + 16.0, Align::Center, (14.0, 500, MUTE));
        mid(pen, &figure, x + tw / 2.0, top + 37.0, Align::Center, (20.0, 700, INK));
        pen.say(Rect::new(x, top, tw, h), "lean_tile", Words::Text((*tip).into()), false, 0.0);
    }
    top + h
}

/// A table of fixed height under its heads at `top`: `content` is what it holds, `draw` puts that at its top `y`
/// (already scrolled). Folded, it scrolls on its own and shows half of the next row; `open` it is as tall as all of
/// it with a 收起 row at the end. Returns its bottom.
#[allow(clippy::too_many_arguments)]
fn region(pen: &mut Pen, which: Table, top: f32, rows: usize, content: f32, v: &View, draw: &mut dyn FnMut(&mut Pen, f32)) -> f32 {
    let (left, right) = pen.pane;
    let i = if which == Table::Rows { 0 } else { 1 };
    let long = recent::long(which, rows, low(v));
    let open = v.stats.open[i] && long;
    let full = content + if open { 34.0 } else { 0.0 };
    let target = if long && !open { recent::folded(which, low(v)) as f32 } else { full };
    let (since, from) = v.fx.fold[i];
    let dur = if open { anim::DRAWER_OPEN_D } else { anim::DRAWER_CLOSE_D };
    let curve = if open { &anim::DRAWER_OPEN } else { &anim::DRAWER_CLOSE };
    let h = from + (target - from) * anim::ease_at(curve, since, dur);
    let h = if since >= dur { target } else { h };
    let area = Rect::new(left, top, right - left, h);
    pen.heights[i] = h;
    let mut at = if which == Table::Rows { v.stats.rows } else { v.stats.ships };
    let bar = if long && !open { Bar::new(area, content, &mut at) } else { None };
    let whole = pen.clip;
    pen.item(Kind::PushClip { rect: area, radius: 0.0 });
    pen.clip = within(area, whole);
    draw(pen, top - if bar.is_some() { at.offset() } else { 0.0 });
    if open {
        let y = top + content;
        let row = Rect::new(left, y, right - left - BAR, 34.0);
        if v.hover == Some(Hit::Fold(which)) {
            pen.fill(row.x, row.y, row.w, row.h, 0.0, SOFT);
        }
        pen.hairline(row.x, row.y, row.w);
        mid(pen, "收起 ▴", row.x + row.w / 2.0, y + 17.0, Align::Center, (15.0, 600, INK));
        pen.hit(row, Hit::Fold(which));
    }
    pen.item(Kind::PopClip);
    pen.clip = whole;
    if let Some(bar) = bar {
        pen.bar(&bar, &at, if which == Table::Rows { Hit::RowsBar } else { Hit::ShipsBar }, THUMB);
        if which == Table::Rows {
            pen.rows = Some(bar);
        } else {
            pen.ships = Some(bar);
        }
    }
    top + h
}

/// 每局: the day's battles, newest first, as tall as six and a half of them until unfolded.
#[allow(clippy::too_many_arguments)]
fn rows_table(pen: &mut Pen, a: &Answer, card: &Card, day: Option<&str>, mode: recent::BattleMode, logged: &HashMap<&str, &Past>, v: &View, y: f32) -> f32 {
    let w = cq(v);
    let narrow = narrowest(w);
    let rows = recent::newest_first(&card.rows);
    let long = recent::long(Table::Rows, rows.len(), low(v));
    let note = recent::place(day) + if narrow { "" } else { " · 点行看详情" };
    let link = long.then(|| (recent::more(Table::Rows, rows.len(), v.stats.open[0]), Hit::Fold(Table::Rows)));
    let top = heading(pen, y, "每局", if mode == recent::BattleMode::Clan { "rows_clan" } else { "rows" }, &[(note, false)], link, 0.0);
    let card_at = pen.card(top);
    let cols = recent::battle_cols_for(f64::from(w), card.wo_n > 0, mode);
    battle_heads(pen, &cols, Rows::Day, top, v);
    let midnight = recent::midnight(&rows);
    let content = 36.0 * rows.len() as f32 + if midnight.is_some() { 24.0 } else { 0.0 };
    let (left, right) = pen.pane;
    let bottom = region(pen, Table::Rows, top + 32.0, rows.len(), content, v, &mut |pen, mut y| {
        if pen.clip.h <= 0.0 {
            return;
        }
        // 1-row margin above absorbs `fx.enter` downward shift; bottom stays tight so no text emits past `PAGE_H`.
        let (vis_top, vis_bot) = (pen.clip.y - 36.0, pen.clip.bottom() + 0.5);
        for (i, b) in rows.iter().enumerate() {
            if y > vis_bot {
                break;
            }
            if midnight == Some(i) {
                if y + 24.0 >= vis_top {
                    divider(pen, left, right - BAR, y, recent::MIDNIGHT);
                }
                y += 24.0;
                if y > vis_bot {
                    break;
                }
            }
            if y + 36.0 >= vis_top {
                let past = logged.get(b.id.as_str());
                battle_row(pen, a, b, &cols, Rect::new(left, y, right - left - BAR, 36.0), 12.0, Rows::Day, v, past.is_some(), false, past.is_some_and(|p| p.battle.imported));
            }
            y += 36.0;
        }
    });
    pen.grow(card_at, bottom - top);
    bottom
}

/// 总体数据: solo and divisions, with the colour scale at the title's right.
fn division(pen: &mut Pen, card: &Card, day: Option<&str>, clan: bool, v: &View, y: f32) -> f32 {
    if clan || card.div.is_empty() {
        return y;
    }
    let w = cq(v);
    let narrow = narrowest(w);
    // 弱 ▪▪▪▪▪▪▪▪ 强, from the right
    let quiet = (15.0, 500, MUTE);
    let [weak, strong] = recent::SCALE_ENDS;
    let scale_w = pen.width(weak, quiet) + pen.width(strong, quiet) + 8.0 * 12.0 + 9.0 * 3.0;
    let top = heading(pen, y, "总体数据", "all", &[(recent::place(day), false)], None, scale_w + 10.0);
    let line = top - 6.0 - 26.5 + base(25.5, 17.0);
    let mut x = pen.pane.1 - 2.0 - scale_w;
    let start = x;
    pen.text(weak, x, line, Align::Left, quiet);
    x += pen.width(weak, quiet) + 3.0;
    for c in recent::LEVEL_COLORS {
        pen.fill(x, line - 11.25 - 0.5, 12.0, 12.0, 2.0, hex(c));
        x += 15.0;
    }
    pen.text(strong, x, line, Align::Left, quiet);
    pen.say(Rect::new(start, top - 32.5, scale_w, 25.5), "scale", Words::Table(recent::scale_tip(), true), true, NAV - 17.0);

    let (left, right) = pen.pane;
    let cols: &[f32] = match (narrow, wide(w)) {
        (true, _) => &[40.0, 26.0, 0.0, 62.0, 60.0, 40.0, 46.0],
        (_, true) => &[110.0, 44.0, 0.0, 84.0, 84.0, 60.0, 64.0],
        (_, false) => &[90.0, 34.0, 0.0, 68.0, 70.0, 44.0, 50.0],
    };
    let spans = grid(left + 12.0, right - 12.0, cols, 0.0);
    let groups: Vec<(&String, &Group)> = card.div.iter().collect();
    let height = 32.0 + 34.0 * groups.len() as f32;
    pen.fill(left, top, right - left, height, 8.0, WHITE);
    let heads = ["类型", "场", "评分(PR)", "胜率", "伤害", "击杀", "经验"];
    for (i, text) in heads.iter().enumerate() {
        let (x, align) = head_at(&spans, i, false);
        mid(pen, text, x, top + 16.0, align, quiet);
    }
    let size = if narrow { 15.0 } else { 16.0 };
    for (i, (k, g)) in groups.iter().enumerate() {
        let y = top + 32.0 + 34.0 * i as f32;
        pen.hairline(left, y, right - left);
        let c = y + 17.0 + pen.hair / 2.0;
        let name = recent::div_name(k);
        mid(pen, name, spans[0].0, c, Align::Left, (size, 600, INK));
        figures(pen, g, &spans, 6, size, c, narrow, false);
        pen.say(Rect::new(left, y, right - left, 34.0), "group", Words::Table(recent::group_tip_for(name, g, false), false), true, NAV - 17.0);
    }
    top + height
}

/// 单船数据: every ship, played well and played a lot first; a click on a head sorts by it.
fn ships_table(pen: &mut Pen, a: &Answer, card: &Card, day: Option<&str>, clan: bool, v: &View, y: f32) -> f32 {
    let w = cq(v);
    let narrow = narrowest(w);
    let n = card.ships.len();
    let sort = if clan && matches!(v.stats.sort, Some((By::Pr, _))) { None } else { v.stats.sort };
    let long = recent::long(Table::Ships, n, low(v));
    let note = vec![(recent::ships_note(&recent::place(day), sort, narrow), false)];
    let link = long.then(|| (recent::more(Table::Ships, n, v.stats.open[1]), Hit::Fold(Table::Ships)));
    let top = if sort.is_some() {
        // 恢复默认 follows the note, stopping left of 展开全部 so the note gives way instead of overlapping it
        let ink = (15.0, 600, INK);
        let rw = pen.width(recent::RESET, ink);
        let lw = link.as_ref().map_or(0.0, |(t, _)| pen.width(t, ink) + 10.0);
        let top = heading(pen, y, "单船数据", "ships", &note, None, lw + rw + 8.0);
        let line = top - 6.0 - 26.5 + base(25.5, 17.0);
        let end = pen.pane.1 - 2.0;
        if let Some((text, hit)) = link {
            let w = pen.width(&text, ink);
            pen.text(&text, end, line, Align::Right, ink);
            pen.hit(Rect::new(end - w, top - 32.5, w, 25.5), hit);
        }
        let at = pen.pane.0 + 2.0 + pen.width("单船数据", (17.0, 600, INK)) + 10.0;
        let x = (at + pen.width(&note[0].0, (15.0, 500, MUTE)) + 8.0).min(end - lw - rw);
        pen.text(recent::RESET, x, line, Align::Left, ink);
        pen.hit(Rect::new(x, top - 32.5, rw, 25.5), Hit::Sort(None));
        top
    } else {
        heading(pen, y, "单船数据", "ships", &note, link, 0.0)
    };
    let (left, right) = pen.pane;
    let k = recent::ship_cols(f64::from(w));
    let (cols, gap): (Vec<f32>, f32) = match w {
        _ if narrow => (vec![0.0, 22.0, 62.0, 58.0, 54.0], 5.0),
        w if w >= 800.0 => (vec![0.0, 34.0, 132.0, 72.0, 72.0, 46.0, 56.0, 72.0, 66.0], 6.0),
        w if w >= 720.0 => (vec![0.0, 30.0, 128.0, 68.0, 68.0, 42.0, 52.0, 68.0], 6.0),
        w if wide(w) => (vec![0.0, 26.0, 124.0, 64.0, 64.0, 40.0, 50.0], 6.0),
        _ => (vec![0.0, 24.0, 124.0, 56.0, 54.0, 32.0], 6.0),
    };
    let (cols, head_indices): (Vec<f32>, Vec<usize>) = (0..k)
        .filter(|&i| !(clan && i == 2))
        .map(|i| (cols[i], i))
        .unzip();
    let spans = grid(left + 12.0, right - 12.0 - BAR, &cols, gap);
    let card_at = pen.card(top);
    let quiet = (15.0, 500, MUTE);
    for (i, &hi) in head_indices.iter().enumerate() {
        let (by, text, _, tip) = recent::SHIP_HEADS[hi];
        let (x0, x1) = spans[i];
        let on = by.is_some() && by == sort.map(|s| s.0);
        let ink = if on { (15.0, 600, INK) } else { quiet };
        let label = if on && !narrow { format!("{text}{}", recent::sort_arrow(sort.is_some_and(|s| s.1))) } else { text.to_string() };
        let (x, align) = head_at(&spans, i, clan);
        mid(pen, &label, x, top + 16.0, align, if v.hover == Some(Hit::Sort(by)) { (ink.0, ink.1, INK) } else { ink });
        if on {
            pen.fill(x0, top + 30.0, x1 - x0, 2.0, 0.0, INK);
        }
        let cell = Rect::new(x0, top, x1 - x0, 32.0);
        pen.hit(cell, Hit::Sort(by));
        pen.say(cell, "head", Words::Text(tip.into()), false, 0.0);
    }
    let (list, few_at) = recent::sort_ships(&card.ships, sort);
    let content = 34.0 * n as f32 + if few_at.is_some() { 24.0 } else { 0.0 };
    let size = if wide(w) { 16.0 } else { 15.0 };
    let bottom = region(pen, Table::Ships, top + 32.0, n, content, v, &mut |pen, mut y| {
        if pen.clip.h <= 0.0 {
            return;
        }
        let (vis_top, vis_bot) = (pen.clip.y - 34.0, pen.clip.bottom() + 0.5);
        for (i, s) in list.iter().enumerate() {
            if y > vis_bot {
                break;
            }
            if few_at == Some(i) {
                if y + 24.0 >= vis_top {
                    divider(pen, left, right - BAR, y, recent::FEW_DIVIDER);
                }
                y += 24.0;
                if y > vis_bot {
                    break;
                }
            }
            if y + 34.0 >= vis_top {
                let few = few_at.is_some_and(|f| i >= f);
                let row = Rect::new(left, y, right - left - BAR, 34.0);
                pen.hairline(row.x, row.y, row.w);
                let c = y + 17.0 + pen.hair / 2.0;
                let info = a.ships.get(&s.ship);
                let tier = info.map_or("", |i| recent::tier(i.tier));
                let name = recent::ship_name(&s.ship, &a.ships, pen.zh);
                let mut x = spans[0].0;
                if !narrow {
                    mid(pen, tier, x, c, Align::Left, quiet);
                    x += pen.width(tier, quiet).max(24.0) + 4.0;
                }
                mid_ell(pen, &name, x, c, spans[0].1 - x, (size, 600, if few { MUTE } else { INK }));
                figures(pen, &s.g, &spans, head_indices.len() - 1, size, c, narrow, clan);
                let title = recent::ship_title(info.map_or(0, |i| i.tier), &name);
                pen.say(row, "group", Words::Table(recent::group_tip_for(&title, &s.g, clan), false), true, NAV - 17.0);
            }
            y += 34.0;
        }
    });
    pen.grow(card_at, bottom - top);
    bottom
}

/// Where a head of 总体数据 and 单船数据 goes: the first at the left, 评分 centred (when shown), the figures at the right.
fn head_at(spans: &[(f32, f32)], i: usize, clan: bool) -> (f32, Align) {
    match i {
        0 => (spans[0].0, Align::Left),
        2 if !clan => ((spans[2].0 + spans[2].1) / 2.0, Align::Center),
        _ => (spans[i].1, Align::Right),
    }
}

/// The first `n` figures of a row of 总体数据 or 单船数据 in the columns after the name, centred on `c`.
#[allow(clippy::too_many_arguments)]
fn figures(pen: &mut Pen, g: &Group, spans: &[(f32, f32)], n: usize, size: f32, c: f32, narrow: bool, clan: bool) {
    let all = recent::cells(g, !narrow);
    for (j, (text, color)) in all.iter().enumerate().filter(|&(j, _)| !(clan && j == 1)).map(|(_, cell)| cell).take(n).enumerate() {
        let is_pr = !clan && j == 1;
        let fg = match color {
            Some(c) if !(clan && matches!(j, 2 | 3)) => hex(*c),
            _ => INK,
        };
        let ink = (if is_pr { 15.0 } else { size }, 600, fg);
        let (x, align) = head_at(spans, j + 1, clan);
        // a rating whose bracket does not fit (`Super Unicum (+553)`) goes without it
        let bare;
        let text = if is_pr && pen.width(text, ink) > spans[2].1 - spans[2].0 {
            bare = recent::rating_cell(g.pr, false).0;
            &bare
        } else {
            text
        };
        if is_pr {
            // still too wide without it ("Super Unicum" in the narrowest table): smaller, down to 11
            let room = spans[2].1 - spans[2].0;
            let ink = ((ink.0 * room / pen.width(text, ink)).clamp(11.0, ink.0), ink.1, ink.2);
            let lh = ink.0 * 1.5;
            pen.ell(text, x, c - lh / 2.0 + base(lh, ink.0), room, Align::Center, ink);
            continue;
        }
        mid(pen, text, x, c, align, ink);
    }
}

#[cfg(test)]
mod perf_tests {
    use super::super::tests::{Flat, lists, long_day};
    use super::*;

    fn scrolled(at: f32) -> Scroll {
        let mut s = Scroll::default();
        s.fit(100.0, 1e5);
        s.jump(at);
        s
    }

    #[test]
    fn viewport_culling_keeps_height_and_skips_offscreen_rows() {
        let mut got = long_day(36);
        let (day_key, newest_id, oldest_id) = {
            let (k, card) = got.answer.summary.days.iter_mut().next_back().unwrap();
            if let Some(base) = card.ships.first().cloned() {
                card.ships = (0..30).map(|i| recent::ShipRow { ship: format!("perf_ship_{i}"), ..base.clone() }).collect();
            }
            let newest = card.rows.last().unwrap().id.clone();
            let oldest = card.rows.first().unwrap().id.clone();
            (k.clone(), newest, oldest)
        };
        let day = Some(Day::of(&day_key));
        let d = lists(&got, &[]);
        let open_hits = |p: &Page| p.hits.iter().filter(|(_, h)| matches!(h, Hit::Open(_))).count();

        let top_v = View { tab: Tab::Stats, size: (840.0, 3000.0), scale: 1.0, stats: Stats { day, shown: day, ..Default::default() }, ..Default::default() };
        let top_p = super::super::page(&Model::default(), &d, &top_v, &Flat);
        let bot_v = View { stats: Stats { rows: scrolled(1e5), ships: scrolled(1e5), ..top_v.stats }, ..top_v };
        let bot_p = super::super::page(&Model::default(), &d, &bot_v, &Flat);

        // Heights and scrollbar metrics are identical regardless of scroll offset.
        assert_eq!(top_p.heights, bot_p.heights);
        assert_eq!(top_p.rows, bot_p.rows);
        assert_eq!(top_p.ships, bot_p.ships);
        assert_eq!(top_p.rows.unwrap().content, 36.0 * 36.0);
        // Culled folded tables emit only visible rows (plus 1-row top margin), never all 36 battles.
        assert!(open_hits(&top_p) < 16, "expected culled rows at top, got {}", open_hits(&top_p));
        assert!(open_hits(&bot_p) < 16, "expected culled rows at bottom, got {}", open_hits(&bot_p));
        assert!(top_p.hits.iter().any(|(_, h)| *h == Hit::Open(Id::of(&newest_id))));
        assert!(!top_p.hits.iter().any(|(_, h)| *h == Hit::Open(Id::of(&oldest_id))));
        assert!(!bot_p.hits.iter().any(|(_, h)| *h == Hit::Open(Id::of(&newest_id))));
        assert!(bot_p.hits.iter().any(|(_, h)| *h == Hit::Open(Id::of(&oldest_id))));

        // Unfolded inside PAGE_H: pane content height matches unclipped layout while offscreen rows are skipped.
        let tall_v = View { tab: Tab::Stats, size: (840.0, 4000.0), scale: 1.0, stats: Stats { day, shown: day, open: [true; 2], ..Default::default() }, ..Default::default() };
        let tall_p = super::super::page(&Model::default(), &d, &tall_v, &Flat);
        let clip_top = super::super::page(&Model::default(), &d, &View { size: (840.0, PAGE_H), ..tall_v }, &Flat);
        let clip_bot = super::super::page(&Model::default(), &d, &View { size: (840.0, PAGE_H), pane: scrolled(1e5), ..tall_v }, &Flat);
        assert_eq!(clip_top.heights, tall_p.heights);
        assert_eq!(clip_top.pane.unwrap().content, clip_bot.pane.unwrap().content);
        assert!(clip_top.scene.items.len() < tall_p.scene.items.len());
        assert!(clip_bot.scene.items.len() < tall_p.scene.items.len());
    }
}
