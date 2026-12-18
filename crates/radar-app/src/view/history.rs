//! 历史, and the head of a battle opened from it or from 战绩.
use super::*;
use super::parts::*;
use crate::recent::{Answer, Brief};

/// A battle of the history: its line in /recent (made up from the log when /recent does not know it), and whether
/// the app logged it, so that it opens.
pub struct Entry {
    pub brief: Brief,
    pub logged: bool,
    pub waiting: bool,
    pub imported: bool,
}

/// "10.12.2026 06:47:16" → ("2026-12-10", "06:47"), the day starting at 06:00.
fn day_of(date: &str) -> (String, String) {
    let part = |r| date.get(r).unwrap_or("");
    let stamp = format!("{}-{}-{}T{}", part(6..10), part(3..5), part(0..2), part(11..19));
    (recent::today(&stamp), part(11..16).to_string())
}

/// What /recent and /history know, by day, newest first. A logged battle /recent has no line for gets one from its
/// log, without verdict, damage and rank; a battle /recent has and the app did not log stays grey.
pub fn hist_rows(d: &Lists) -> Vec<(String, Vec<Entry>)> {
    let acc_filter = d.recent.and_then(|g| {
        let a = &g.answer;
        let id = a.account.or_else(|| a.accounts.first().map(|x| x.id))?;
        let is_default = a.accounts.first().is_none_or(|x| x.id == id);
        Some((id, is_default))
    });
    let logged: HashMap<&str, &Past> = d
        .history
        .unwrap_or(&[])
        .iter()
        .filter(|p| acc_filter.is_none_or(|(id, is_default)| p.account == Some(id) || (p.account.is_none() && is_default)))
        .map(|p| (p.id.as_str(), p))
        .collect();
    let waiting: std::collections::HashSet<&str> = d.recent.and_then(|g| g.answer.import.as_ref()).map(|i| i.waiting.iter().map(String::as_str).collect()).unwrap_or_default();
    let mut all: Vec<Entry> = d.recent.map_or(Vec::new(), |g| {
        g.answer
            .battles
            .values()
            .map(|b| {
                let past = logged.get(b.id.as_str());
                Entry { brief: b.clone(), logged: past.is_some(), waiting: waiting.contains(b.id.as_str()), imported: past.is_some_and(|p| p.battle.imported) }
            })
            .collect()
    });
    let known: std::collections::HashSet<String> = all.iter().map(|e| e.brief.id.clone()).collect();
    for p in logged.values().copied().filter(|p| !known.contains(&p.id)) {
        let (day, t) = day_of(&p.battle.date_time);
        let brief = Brief {
            id: p.id.clone(),
            ship: p.own().map(|o| o.ship.id.clone()).unwrap_or_default(),
            t,
            win: u8::from(p.result == Some(Outcome::Win)),
            map: p.battle.map.clone(),
            margin: p.battle.win.margin,
            day,
            ..Default::default()
        };
        all.push(Entry { brief, logged: true, waiting: waiting.contains(p.id.as_str()), imported: p.battle.imported });
    }
    // ids are yyyymmdd_hhmmss: newest first by id
    all.sort_by(|a, b| b.brief.id.cmp(&a.brief.id));
    let mut days: Vec<(String, Vec<Entry>)> = Vec::new();
    for e in all {
        match days.last_mut().filter(|d| d.0 == e.brief.day) {
            Some(d) => d.1.push(e),
            None => days.push((e.brief.day.clone(), vec![e])),
        }
    }
    days
}

/// 历史: every battle, a heading for each day that stays at the top while its day scrolls by.
pub(super) fn history(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    let w = cq(v);
    let top = heading(pen, y, "历史", "hist", &[("点行看详情".into(), false)], None, 0.0);
    // a notice goes between the title and the card
    let title = top - 6.0;
    let below = d.recent.map_or(title, |got| notice(pen, got, title));
    let noticed = below > title;
    let top = if noticed { below + 8.0 } else { top };
    let days = hist_rows(d);
    if days.is_empty() {
        return note(pen, top - 8.0, "暂无历史", false);
    }
    let (left, right) = pen.pane;
    let cols = recent::hist_cols(f64::from(w));
    let card_at = pen.card(top);
    // the three chances on a band from the heads to the end of the list; a day's heading lies over it
    let (widths, gap) = row_grid(Rows::Hist, &cols, w);
    let band_at = pen.items.len();
    if let Some((x0, x1)) = band(&cols, &grid(left + 12.0, right - 12.0 - BAR, widths, gap)) {
        pen.fill(x0, top, x1 - x0, 0.0, 0.0, SOFT);
    }
    battle_heads(pen, &cols, Rows::Hist, top, v);
    let a = d.recent.map(|g| &g.answer);
    let empty = Answer::default();
    let a = a.unwrap_or(&empty);
    // where each day's heading and each battle lie in the list, and where each day passes midnight
    let mut heads = Vec::new();
    let mut nights = Vec::new();
    let mut at = 0.0;
    for (day, entries) in &days {
        heads.push((at, day.as_str()));
        let newest: Vec<&Brief> = entries.iter().map(|e| &e.brief).collect();
        let midnight = recent::midnight(&newest);
        at += 34.0 + 36.0 * entries.len() as f32;
        at += if midnight.is_some() { 24.0 } else { 0.0 };
        nights.push(midnight);
    }
    let content = at;
    // down to the pane's bottom margin of 22 (see page), from where the list stands in the page so a scrolled pane keeps it
    let floor = v.size.1 - d.playback.map_or(0.0, |_| playback::STRIP) - 22.0;
    let fill = (floor - (top + 32.0 - y + NAV)).max(180.0);
    // the window height is fixed (`PAGE_H`), so the list fills what it has (at least 489 unless the window is very low)
    let room = if low(v).is_some() { fill } else { fill.max(489.0) };
    let area = Rect::new(left, top + 32.0, right - left, content.min(room));
    let mut scroll = v.list;
    pen.list = Bar::new(area, content, &mut scroll);
    let whole = pen.clip;
    pen.item(Kind::PushClip { rect: area, radius: 0.0 });
    pen.clip = within(area, whole);
    let mut y = area.y - scroll.offset();
    let row_right = right - BAR;
    for ((day, entries), &midnight) in days.iter().zip(&nights) {
        if y + 34.0 >= area.y && y <= area.bottom() {
            day_head(pen, a, day, Rect::new(left, y, row_right - left, 34.0), v);
        }
        y += 34.0;
        for (i, e) in entries.iter().enumerate() {
            if midnight == Some(i) {
                divider(pen, left, row_right, y, recent::MIDNIGHT);
                y += 24.0;
            }
            if y + 36.0 >= area.y && y <= area.bottom() {
                battle_row(pen, a, &e.brief, &cols, Rect::new(left, y, row_right - left, 36.0), 12.0, Rows::Hist, v, e.logged, e.waiting, e.imported);
            }
            y += 36.0;
        }
    }
    // the heading of the day at the top stays there, pushed up by the next one
    let off = scroll.offset();
    if let Some(i) = heads.iter().rposition(|h| h.0 <= off).filter(|&i| heads[i].0 < off) {
        let next = heads.get(i + 1).map_or(f32::INFINITY, |h| h.0 - off);
        let y = area.y + (next - 34.0).min(0.0);
        day_head(pen, a, heads[i].1, Rect::new(left, y, row_right - left, 34.0), v);
    }
    pen.item(Kind::PopClip);
    pen.clip = whole;
    if let Some(bar) = pen.list {
        pen.bar(&bar, &scroll, Hit::ListBar, THUMB);
    }
    pen.grow(card_at, area.bottom() - top);
    pen.grow(band_at, area.bottom() - top);
    area.bottom()
}

/// A day's heading in the history: the day with its verdict, how it went, and the way to its stats.
fn day_head(pen: &mut Pen, a: &Answer, day: &str, row: Rect, v: &View) {
    let narrow = narrowest(cq(v));
    pen.fill(row.x, row.y, row.w, row.h, 0.0, SOFT);
    pen.hairline(row.x, row.y, row.w);
    let c = row.y + 17.0 + pen.hair / 2.0;
    let card = a.summary.days.get(day);
    let mut right = row.right() - 12.0;
    if card.is_some() {
        let ink = (15.0, 600, INK);
        let w = pen.width(recent::DAY_LINK, ink);
        mid(pen, recent::DAY_LINK, right, c, Align::Right, ink);
        pen.hit(Rect::new(right - w, row.y + 1.0, w, 33.0), Hit::DayLink(Day::of(day)));
        right -= w + 14.0;
    }
    let name = recent::day_name(day);
    let ink = (15.0, 600, INK);
    mid(pen, &name, row.x + 12.0, c, Align::Left, ink);
    if let Some(card) = card {
        let x = row.x + 12.0 + pen.width(&name, ink) + 4.0;
        let label = recent::day_tag(&card.verdict, day == today(a), narrow);
        let t = tag(pen, x, c, label, recent::day_tone(&card.verdict), if narrow { 5.0 } else { 8.0 }, false, f32::INFINITY);
        pen.say(t, "day_tag", Words::Text(recent::day_tip(&card.verdict)), false, 0.0);
        // beside the day, clear of the figures' columns
        let at = t.right() + 10.0;
        mid_ell(pen, &recent::day_counts(card), at, c, right - at, (15.0, 500, MUTE));
    }
}

/// At the top of an opened battle's 重点: its ship, its verdict and why, and nine facts. Returns the bottom.
pub(super) fn verdict(pen: &mut Pen, b: &Brief, d: &Lists, v: &View, y: f32) -> f32 {
    let empty = Answer::default();
    let a = d.recent.map_or(&empty, |g| &g.answer);
    let narrow = narrowest(cq(v));
    let (left, right) = pen.pane;
    let top = y + 14.0;
    let line = top + base(25.5, 17.0);
    let name = recent::ship_name(&b.ship, &a.ships, pen.zh);
    let title = (17.0, 600, INK);
    let nw = pen.width(&name, title);
    pen.text(&name, left + 2.0, line, Align::Left, title);
    let tier = a.ships.get(&b.ship).map_or(0, |s| s.tier);
    pen.ell(&recent::battle_subtitle(b, tier), left + 2.0 + nw + 10.0, line, right - left - nw - 14.0, Align::Left, (15.0, 500, MUTE));

    let top = top + 26.5 + 6.0;
    let reason = recent::reason(b);
    let label = recent::battle_label(&b.v);
    let pad = if narrow { 5.0 } else { 8.0 };
    let tw = pen.width(label, (15.0, 600, INK)) + 2.0 * pad;
    let (tx, room) = (left + 16.0 + tw + 12.0, right - 16.0 - (left + 16.0 + tw + 12.0));
    let say = (15.0, 400, SAY);
    let lines = wrap(&crate::lang::t(&reason), room, &|t| pen.wide(t, say)).len().max(1) as f32;
    let h = 24.0 + 24.0 * lines;
    pen.fill(left, top, right - left, h, 8.0, WHITE);
    let t = tag(pen, left + 16.0, top + h / 2.0, label, recent::battle_tone(&b.v), pad, false, tw);
    pen.say(t, "reason", Words::Text(reason.clone()), true, NAV - 17.0);
    flow(pen, &[(reason, false)], tx, top + 12.0 + base(24.0, 15.0), room, 24.0, say, say);

    let top = top + h + 14.0;
    let facts = recent::facts(b);
    let cw = (right - left - 2.0) / 3.0;
    let block = Rect::new(left, top, right - left, 3.0 * 68.0 + 2.0);
    pen.item(Kind::PushClip { rect: block, radius: 8.0 });
    pen.fill(block.x, block.y, block.w, block.h, 0.0, LINE);
    let px = if narrow { 10.0 } else { 14.0 };
    for (i, (label, value, small)) in facts.iter().enumerate() {
        let (x, y) = (left + (cw + 1.0) * (i % 3) as f32, top + 69.0 * (i / 3) as f32);
        pen.fill(x, y, cw, 68.0, 0.0, WHITE);
        pen.text(label, x + px, y + 8.0 + base(22.5, 15.0), Align::Left, (15.0, 500, MUTE));
        let (ink, line) = ((19.0, 600, INK), y + 8.0 + 22.5 + base(28.5, 19.0));
        pen.text(value, x + px, line, Align::Left, ink);
        if let Some(small) = small {
            pen.text(small, x + px + pen.width(value, ink) + 4.0, line, Align::Left, (15.0, 500, MUTE));
        }
    }
    pen.item(Kind::PopClip);
    block.bottom()
}
