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

/// Logged battles visible under the currently selected account, keyed by battle id.
pub(super) fn logged_map<'a>(d: &'a Lists<'a>) -> HashMap<&'a str, &'a Past> {
    let acc_filter = d.recent.and_then(|g| {
        let a = &g.answer;
        let id = a.account.or_else(|| a.accounts.first().map(|x| x.id))?;
        let is_default = a.accounts.first().is_none_or(|x| x.id == id);
        Some((id, is_default))
    });
    d.history
        .unwrap_or(&[])
        .iter()
        .filter(|p| acc_filter.is_none_or(|(id, is_default)| p.account == Some(id) || (p.account.is_none() && is_default)))
        .map(|p| (p.id.as_str(), p))
        .collect()
}

/// What /recent and /history know, by day, newest first. A logged battle /recent has no line for gets one from its
/// log, without verdict, damage and rank; a battle /recent has and the app did not log stays grey.
pub fn hist_rows(d: &Lists) -> Vec<(String, Vec<Entry>)> {
    let logged = logged_map(d);
    let waiting: std::collections::HashSet<&str> = d.recent.and_then(|g| g.answer.import.as_ref()).map(|i| i.waiting.iter().map(String::as_str).collect()).unwrap_or_default();
    let mut all: Vec<Entry> = d.recent.map_or(Vec::new(), |g| {
        g.answer
            .battles
            .values()
            .map(|b| {
                let past = logged.get(b.id.as_str());
                let mut brief = b.clone();
                if let Some(m) = past.map(|p| p.battle.mode.as_str()).filter(|m| !m.is_empty()) {
                    brief.mode = m.to_string();
                } else if brief.mode.is_empty() {
                    brief.mode = "pvp".into();
                }
                Entry { brief, logged: past.is_some(), waiting: waiting.contains(b.id.as_str()), imported: past.is_some_and(|p| p.battle.imported) }
            })
            .collect()
    });
    let known: std::collections::HashSet<&str> = d.recent.into_iter().flat_map(|g| g.answer.battles.values().map(|b| b.id.as_str())).collect();
    for p in logged.values().copied().filter(|p| !known.contains(p.id.as_str())) {
        let (day, t) = day_of(&p.battle.date_time);
        let brief = Brief {
            id: p.id.clone(),
            ship: p.own().map(|o| o.ship.id.clone()).unwrap_or_default(),
            own_ship: p.own().map(|o| recent::ShipInfo { name: o.ship.name.clone(), tier: o.ship.tier, kind: o.ship.kind.clone(), lesta: o.ship.lesta, ..Default::default() }),
            t,
            win: u8::from(p.result == Some(Outcome::Win)),
            draw: p.result == Some(Outcome::Draw),
            unsettled: p.result.is_none(),
            v: String::new(),
            map: p.battle.map.clone(),
            margin: p.battle.win.margin,
            mode: if p.battle.mode.is_empty() { "pvp".into() } else { p.battle.mode.clone() },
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

/// Counts per supported mode (`pvp`, `ranked`, `clan`), omitting zero-count modes and ignoring others (`pve`).
pub(super) fn mode_counts(days: &[(String, Vec<Entry>)]) -> Vec<(recent::BattleMode, usize)> {
    let mut counts = [0usize; 3];
    for (_, entries) in days {
        for e in entries {
            if let Some(m) = recent::BattleMode::from_key(&e.brief.mode) {
                let i = recent::BattleMode::ALL.iter().position(|x| *x == m).unwrap();
                counts[i] += 1;
            }
        }
    }
    recent::BattleMode::ALL.into_iter().zip(counts).filter(|(_, n)| *n > 0).collect()
}

/// Segments shown in the mode switch for the current account, in order (随机 / 排位 / 军团战).
pub fn mode_segments(d: &Lists) -> Vec<(recent::BattleMode, usize)> {
    match d.hist_days {
        Some(days) => mode_counts(days),
        None => mode_counts(&hist_rows(d)),
    }
}

/// The mode actually displayed: `wanted` if it has battles, else the first mode that does.
pub fn active_mode(wanted: recent::BattleMode, segments: &[(recent::BattleMode, usize)]) -> recent::BattleMode {
    if segments.iter().any(|(m, _)| *m == wanted) {
        wanted
    } else {
        segments.first().map_or(wanted, |(m, _)| *m)
    }
}

/// 历史: battles of the active mode, a heading for each day that stays at the top while its day scrolls by.
pub(super) fn history(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    let w = cq(v);
    let owned_days;
    let all_days = match d.hist_days {
        Some(cached) => cached,
        None => {
            owned_days = hist_rows(d);
            &owned_days
        }
    };
    let segments = mode_counts(all_days);
    let mode = active_mode(v.mode, &segments);
    let hist_tip = if mode == recent::BattleMode::Clan { "hist_clan" } else { "hist" };
    let (title_bottom, top) = if segments.len() < 2 {
        let top = heading(pen, y, "历史", hist_tip, &[], None, 0.0);
        (top - 6.0, top)
    } else {
        let title_x = pen.pane.0 + 2.0;
        let tw = pen.width("历史", (17.0, 600, INK));
        let sw_x = title_x + tw + 14.0;
        let sw_w = mode_switch_width(pen, &segments);
        if sw_x + sw_w <= pen.pane.1 {
            let row_top = y + 10.0;
            let t_top = row_top + (SEG_TRACK_H - 26.5) / 2.0;
            let line = t_top + base(25.5, 17.0);
            pen.text("历史", title_x, line, Align::Left, (17.0, 600, INK));
            pen.item(Kind::Line { points: vec![(title_x, t_top + 26.0), (title_x + tw, t_top + 26.0)], width: 1.0, color: DEAD, dash: Some((1.0, 1.0)) });
            pen.tip(Rect::new(title_x, t_top, tw, 26.5), hist_tip);
            let bottom = mode_switch(pen, &segments, mode, v, sw_x, row_top, pen.pane.1 - sw_x);
            (bottom, bottom + 10.0)
        } else {
            let title_below = heading(pen, y, "历史", hist_tip, &[], None, 0.0);
            let bottom = mode_switch(pen, &segments, mode, v, pen.pane.0, title_below + 2.0, pen.pane.1 - pen.pane.0);
            (bottom, bottom + 10.0)
        }
    };
    // a notice goes between the title and the card
    let below = d.recent.map_or(title_bottom, |got| notice(pen, got, title_bottom));
    let top = if below > title_bottom { below + 8.0 } else { top };
    let days: Vec<(&str, Vec<&Entry>)> = all_days
        .iter()
        .filter_map(|(day, entries)| {
            let filtered: Vec<&Entry> = entries.iter().filter(|e| recent::BattleMode::from_key(&e.brief.mode) == Some(mode)).collect();
            (!filtered.is_empty()).then_some((day.as_str(), filtered))
        })
        .collect();
    if days.is_empty() {
        return note(pen, top - 8.0, "暂无历史", false);
    }
    let (left, right) = pen.pane;
    let cols = recent::hist_cols_for(f64::from(w), mode);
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
    let mut heads = Vec::with_capacity(days.len());
    let mut nights = Vec::with_capacity(days.len());
    let mut newest = Vec::new();
    let mut at = 0.0;
    for (day, entries) in &days {
        heads.push((at, *day));
        newest.clear();
        newest.extend(entries.iter().map(|e| &e.brief));
        let midnight = recent::midnight(&newest);
        at += 34.0 + 36.0 * entries.len() as f32;
        at += if midnight.is_some() { 24.0 } else { 0.0 };
        nights.push(midnight);
    }
    let content = at;
    // down to the pane's bottom margin of 22 (see page), from where the list stands in the page so a scrolled pane keeps it
    let compact = is_compact(v.size);
    let content_top = pen.clip.y;
    let floor = v.size.1 - d.playback.map_or(0.0, |_| playback::STRIP) - 22.0;
    let fill = (floor - (top + 32.0 - y + content_top)).max(180.0);
    // the window height is fixed (`PAGE_H`), so the list fills what it has (at least 489 unless the window is very low or compact)
    let room = if low(v).is_some() || compact { fill } else { fill.max(489.0) };
    let area = Rect::new(left, top + 32.0, right - left, content.min(room));
    let mut scroll = v.list;
    pen.list = Bar::new(area, content, &mut scroll);
    let whole = pen.clip;
    pen.item(Kind::PushClip { rect: area, radius: 0.0 });
    pen.clip = within(area, whole);
    let mut y = area.y - scroll.offset();
    let row_right = right - BAR;
    // the heading of the day at the top stays there, pushed up by the next one; drawn over the rows after them, so
    // the rows answer the pointer only below it
    let off = scroll.offset();
    let sticky = heads.iter().rposition(|h| h.0 <= off).filter(|&i| heads[i].0 < off).map(|i| {
        let next = heads.get(i + 1).map_or(f32::INFINITY, |h| h.0 - off);
        (i, area.y + (next - 34.0).min(0.0))
    });
    if let Some((_, at)) = sticky {
        let sub = within(Rect::new(area.x, at + 34.0, area.w, (area.bottom() - at - 34.0).max(0.0)), whole);
        pen.clip = sub;
        pen.item(Kind::PushClip { rect: sub, radius: 0.0 });
    }
    let (vis_top, vis_bot) = (pen.clip.y, pen.clip.bottom());
    if pen.clip.h > 0.0 {
        for ((day, entries), &midnight) in days.iter().zip(&nights) {
            if y > vis_bot {
                break;
            }
            let day_h = 34.0 + 36.0 * entries.len() as f32 + if midnight.is_some() { 24.0 } else { 0.0 };
            if y + day_h < vis_top {
                y += day_h;
                continue;
            }
            if y + 34.0 >= vis_top && y <= vis_bot {
                day_head(pen, a, mode, day, Rect::new(left, y, row_right - left, 34.0), v);
            }
            y += 34.0;
            for (i, e) in entries.iter().enumerate() {
                if y > vis_bot {
                    break;
                }
                if midnight == Some(i) {
                    if y + 24.0 >= vis_top {
                        divider(pen, left, row_right, y, recent::MIDNIGHT);
                    }
                    y += 24.0;
                    if y > vis_bot {
                        break;
                    }
                }
                if y + 36.0 >= vis_top {
                    battle_row(pen, a, &e.brief, &cols, Rect::new(left, y, row_right - left, 36.0), 12.0, Rows::Hist, v, e.logged, e.waiting, e.imported);
                }
                y += 36.0;
            }
        }
    }
    if let Some((i, y)) = sticky {
        pen.item(Kind::PopClip);
        pen.clip = within(area, whole);
        day_head(pen, a, mode, heads[i].1, Rect::new(left, y, row_right - left, 34.0), v);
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
fn day_head(pen: &mut Pen, a: &Answer, mode: recent::BattleMode, day: &str, row: Rect, v: &View) {
    let narrow = narrowest(cq(v));
    pen.fill(row.x, row.y, row.w, row.h, 0.0, SOFT);
    pen.hairline(row.x, row.y, row.w);
    let c = row.y + 17.0 + pen.hair / 2.0;
    let card = a.summary_for(mode.key()).and_then(|s| s.days.get(day));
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
        let mut at = row.x + 12.0 + pen.width(&name, ink) + 10.0;
        let label = recent::day_tag(&card.verdict, day == today(a), narrow);
        if !label.is_empty() {
            let x = row.x + 12.0 + pen.width(&name, ink) + 4.0;
            let t = tag(pen, x, c, label, recent::day_tone(&card.verdict), if narrow { 5.0 } else { 8.0 }, false, f32::INFINITY);
            pen.say(t, "day_tag", Words::Text(recent::day_tip(&card.verdict)), false, 0.0);
            at = t.right() + 10.0;
        }
        // beside the day, clear of the figures' columns
        mid_ell(pen, &recent::day_counts(card), at, c, right - at, (15.0, 500, MUTE));
    }
}

/// At the top of an opened battle's 重点: its ship, its verdict and why, and its fact tiles. Returns the bottom.
pub(super) fn verdict(pen: &mut Pen, b: &Brief, clan: bool, d: &Lists, v: &View, y: f32) -> f32 {
    let is_clan = clan || b.mode == "clan";
    let empty = Answer::default();
    let a = d.recent.map_or(&empty, |g| &g.answer);
    let narrow = narrowest(cq(v));
    let (left, right) = pen.pane;
    let top = y + 14.0;
    let line = top + base(25.5, 17.0);
    let name = recent::brief_ship_name(b, &a.ships, pen.zh);
    let title = (17.0, 600, INK);
    let nw = pen.width(&name, title);
    pen.text(&name, left + 2.0, line, Align::Left, title);
    let tier = a.ships.get(&b.ship).map_or(0, |s| s.tier);
    pen.ell(&recent::battle_subtitle_for(b, tier, is_clan), left + 2.0 + nw + 10.0, line, right - left - nw - 14.0, Align::Left, (15.0, 500, MUTE));

    let mut top = top + 26.5 + 6.0;
    if !b.v.is_empty() && !is_clan {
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
        top += h + 14.0;
    }

    let facts = recent::facts_for(b, is_clan);
    let rows = facts.chunks(3).count();
    let block = Rect::new(left, top, right - left, rows as f32 * 68.0 + rows.saturating_sub(1) as f32);
    pen.item(Kind::PushClip { rect: block, radius: 8.0 });
    pen.fill(block.x, block.y, block.w, block.h, 0.0, LINE);
    let px = if narrow { 10.0 } else { 14.0 };
    for (row_i, chunk) in facts.chunks(3).enumerate() {
        let cols = chunk.len();
        let cw = (right - left - cols.saturating_sub(1) as f32) / cols as f32;
        for (col_i, (label, value, small)) in chunk.iter().enumerate() {
            let (x, y) = (left + (cw + 1.0) * col_i as f32, top + 69.0 * row_i as f32);
            pen.fill(x, y, cw, 68.0, 0.0, WHITE);
            pen.text(label, x + px, y + 8.0 + base(22.5, 15.0), Align::Left, (15.0, 500, MUTE));
            let (ink, line) = ((19.0, 600, INK), y + 8.0 + 22.5 + base(28.5, 19.0));
            pen.text(value, x + px, line, Align::Left, ink);
            if let Some(small) = small {
                pen.text(small, x + px + pen.width(value, ink) + 4.0, line, Align::Left, (15.0, 500, MUTE));
            }
        }
    }
    pen.item(Kind::PopClip);
    block.bottom()
}

#[cfg(test)]
mod perf_tests {
    use super::super::tests::{Flat, answer, lists, logged};
    use super::*;

    #[test]
    fn hist_days_matches_hist_rows_fallback() {
        let got = answer();
        let hist = logged(&got);
        let d = lists(&got, &hist);
        let cached = hist_rows(&d);
        let d_cached = Lists { hist_days: Some(&cached), ..d };
        assert_eq!(mode_segments(&d_cached), mode_segments(&d));

        let mut scrolled = Scroll::default();
        scrolled.fit(400.0, 2000.0);
        scrolled.jump(150.0);
        for list in [Scroll::default(), scrolled] {
            let v = View { tab: Tab::History, size: (840.0, 700.0), scale: 1.0, list, ..Default::default() };
            let fallback_p = super::super::page(&Model::default(), &d, &v, &Flat);
            let cached_p = super::super::page(&Model::default(), &d_cached, &v, &Flat);
            assert_eq!(cached_p.scene.items, fallback_p.scene.items);
            assert_eq!(cached_p.hits, fallback_p.hits);
            assert_eq!(cached_p.tips, fallback_p.tips);
            assert_eq!(cached_p.list, fallback_p.list);
            assert_eq!(cached_p.pane, fallback_p.pane);
        }
    }

    #[test]
    fn history_culls_offscreen_days_and_keeps_content_height() {
        let got = answer();
        let hist = logged(&got);
        let base_days = hist_rows(&lists(&got, &hist));
        let sample = &base_days[0].1[0];
        let days: Vec<(String, Vec<Entry>)> = (0..30)
            .map(|d| {
                let day = format!("2026-11-{:02}", 30 - d);
                let entries = (0..4)
                    .map(|k| Entry {
                        brief: Brief {
                            id: format!("202611{:02}_{:02}0000", 30 - d, 20 - k),
                            day: day.clone(),
                            t: format!("{:02}:00", 20 - k),
                            mode: "pvp".into(),
                            margin: Some(0.5),
                            ..sample.brief.clone()
                        },
                        logged: true,
                        waiting: false,
                        imported: false,
                    })
                    .collect();
                (day, entries)
            })
            .collect();
        let d = Lists { hist_days: Some(&days), recent: Some(&got), ..Lists::default() };
        let expected_h = 30.0 * (34.0 + 4.0 * 36.0);
        let v_top = View { tab: Tab::History, size: (840.0, PAGE_H), scale: 1.0, ..Default::default() };
        let p_top = super::super::page(&Model::default(), &d, &v_top, &Flat);
        let mut list = Scroll::default();
        list.fit(100.0, 1e5);
        list.jump(1e5);
        let p_bot = super::super::page(&Model::default(), &d, &View { list, ..v_top }, &Flat);

        assert_eq!(p_top.list.unwrap().content, expected_h);
        assert_eq!(p_bot.list.unwrap().content, expected_h);
        let open_count = |p: &Page| p.hits.iter().filter(|(_, h)| matches!(h, Hit::Open(_))).count();
        assert!(open_count(&p_top) < 25, "expected culled history at top, got {}", open_count(&p_top));
        assert!(open_count(&p_bot) < 25, "expected culled history at bottom, got {}", open_count(&p_bot));
        assert!(p_top.hits.iter().any(|(_, h)| *h == Hit::Open(Id::of("20261130_200000"))));
        assert!(!p_bot.hits.iter().any(|(_, h)| *h == Hit::Open(Id::of("20261130_200000"))));
        assert!(p_bot.hits.iter().any(|(_, h)| *h == Hit::Open(Id::of("20261101_170000"))));
    }
}
