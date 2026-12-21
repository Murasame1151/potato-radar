//! 帮助/赞赏: segmented switcher for FAQ + feedback (`assets/help.json`) and the Sponsor page.
use super::parts::{NOLOG, RULE};
use super::*;
use crate::lang::{fmt, t};

#[derive(Deserialize)]
pub(super) struct Qa {
    #[serde(default)]
    pub cat: String,
    pub q: String,
    pub a: String,
}
pub(super) static FAQ: LazyLock<Vec<Qa>> = LazyLock::new(|| serde_json::from_str(include_str!("../../assets/help.json")).unwrap_or_default());
static FAQ_TW: LazyLock<Vec<Qa>> = LazyLock::new(|| serde_json::from_str(include_str!("../../assets/help-tw.json")).unwrap_or_default());
static FAQ_EN: LazyLock<Vec<Qa>> = LazyLock::new(|| serde_json::from_str(include_str!("../../assets/help-en.json")).unwrap_or_default());
static FAQ_JA: LazyLock<Vec<Qa>> = LazyLock::new(|| serde_json::from_str(include_str!("../../assets/help-ja.json")).unwrap_or_default());

pub(super) struct HelpCategory {
    pub name: String,
    pub items: Vec<usize>,
}

fn build_cats(faq: &[Qa]) -> Vec<HelpCategory> {
    let mut cats: Vec<HelpCategory> = Vec::new();
    for (idx, qa) in faq.iter().enumerate() {
        let name = if qa.cat.trim().is_empty() { "其他" } else { qa.cat.trim() };
        if let Some(c) = cats.iter_mut().find(|c| c.name == name) {
            c.items.push(idx);
        } else {
            cats.push(HelpCategory { name: name.to_string(), items: vec![idx] });
        }
    }
    cats
}

pub(super) static CATS: LazyLock<Vec<HelpCategory>> = LazyLock::new(|| build_cats(&FAQ));
static CATS_TW: LazyLock<Vec<HelpCategory>> = LazyLock::new(|| build_cats(&FAQ_TW));
static CATS_EN: LazyLock<Vec<HelpCategory>> = LazyLock::new(|| build_cats(&FAQ_EN));
static CATS_JA: LazyLock<Vec<HelpCategory>> = LazyLock::new(|| build_cats(&FAQ_JA));

pub(super) fn faq_for(lang: Lang) -> &'static [Qa] {
    let pick = match lang {
        Lang::Zh => return &FAQ,
        Lang::Tw => &FAQ_TW,
        Lang::En => &FAQ_EN,
        Lang::Ja => &FAQ_JA,
    };
    if pick.len() == FAQ.len() { pick } else { &FAQ }
}

pub(super) fn cats_for(lang: Lang) -> &'static [HelpCategory] {
    let (faq, cats) = match lang {
        Lang::Zh => return &CATS,
        Lang::Tw => (&FAQ_TW, &CATS_TW),
        Lang::En => (&FAQ_EN, &CATS_EN),
        Lang::Ja => (&FAQ_JA, &CATS_JA),
    };
    if faq.len() == FAQ.len() && cats.len() == CATS.len() { cats } else { &CATS }
}

#[cfg(test)]
pub(super) fn cat_of(faq_idx: usize) -> usize {
    CATS.iter().position(|c| c.items.contains(&faq_idx)).unwrap_or(0)
}

const ROW: f32 = 48.0;
const LINE_H: f32 = 24.0;
const ANSWER: Ink = (15.0, 400, INK);
const SUBHEADING_INK: Ink = (14.5, 600, INK);
const SUBHEADING_H: f32 = 22.0;
const CALLOUT_INK: Ink = (14.5, 500, INK);
const CALLOUT_H: f32 = 22.0;
const TABLE_LINE_H: f32 = 20.0;
const TABLE_PAD_X: f32 = 10.0;
const TABLE_PAD_Y: f32 = 6.0;
const INPUT_H: f32 = 112.0;
const SEG_TRACK: Color = Color::hex(0xe2e5e8, 1.0);
const SEG_LABEL_OFF: Color = Color::hex(0x565c62, 1.0);
const SPONSOR_BADGE_BG: Color = Color::hex(0xe6f4ea, 1.0);
const AFDIAN_BG: Color = Color::hex(0x793db6, 1.0);
const AFDIAN_HOVER: Color = Color::hex(0x633099, 1.0);
const BMC_BG: Color = Color::hex(0xffdd00, 1.0);
const BMC_HOVER: Color = Color::hex(0xf2cf00, 1.0);
const SPONSOR_COPY: Ink = (14.5, 400, EVEN);

/// Heading row (`帮助 | 赞赏` segmented pill + clickable `"反馈 ›"` on the Help sub-page), then active sub-page.
pub(super) fn page(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    pen.section("feedback");
    let (left, right) = (pen.pane.0, pen.pane.1);
    let top_row = y + 10.0;
    help_switch(pen, v, left, top_row);

    if v.help_tab == HelpTab::Sponsor {
        let top = top_row + 32.0 + 12.0;
        let s = anim::ease_at(&anim::PAGE_SLIDE, v.fx.help_tab, anim::PAGE_SLIDE_D);
        let a = anim::ease_at(&anim::PAGE_FADE, v.fx.help_tab, anim::PAGE_FADE_D);
        let mut bottom = top;
        pen.with_group(12.0 * v.fx.help_tab_dir * (1.0 - s), 0.0, 1.0, (0.0, 0.0), a, |pen| {
            bottom = sponsor_card(pen, v, top);
        });
        return bottom;
    }

    let fb = d.feedback;
    let is_open = fb.is_some_and(|f| f.open);
    let entry_label = if is_open { "收起反馈" } else { "反馈 ›" };
    let entry_ink = (
        15.0,
        600,
        if !v.prefs.share_asked {
            DEAD
        } else if v.hover == Some(Hit::Feedback) || is_open {
            INK
        } else {
            LINK
        },
    );
    let ew = pen.width(entry_label, entry_ink);
    let btn_rect = Rect::new(right - ew - 16.0, top_row + 1.0, ew + 16.0, 30.0);
    let line = btn_rect.y + base(30.0, 15.0);
    if v.prefs.share_asked && (v.hover == Some(Hit::Feedback) || is_open) {
        pen.fill(btn_rect.x, btn_rect.y, btn_rect.w, btn_rect.h, 6.0, HOVER);
    }
    pen.text(entry_label, right - 8.0, line, Align::Right, entry_ink);
    if v.prefs.share_asked {
        pen.hit(btn_rect, Hit::Feedback);
        pen.tip(btn_rect, "help_feedback");
    } else {
        pen.tip(btn_rect, "help_feedback_consent");
    }

    let mut bottom = top_row + 32.0 + 12.0;
    let s_tab = anim::ease_at(&anim::PAGE_SLIDE, v.fx.help_tab, anim::PAGE_SLIDE_D);
    let a_tab = anim::ease_at(&anim::PAGE_FADE, v.fx.help_tab, anim::PAGE_FADE_D);
    pen.with_group(12.0 * v.fx.help_tab_dir * (1.0 - s_tab), 0.0, 1.0, (0.0, 0.0), a_tab, |pen| {
        let mut top = bottom;
        if let Some(f) = fb.filter(|f| f.open) {
            let t = anim::ease_at(&anim::DRAWER_OPEN, v.fx.feedback_open, anim::DRAWER_OPEN_D);
            let a = anim::ease_at(&anim::PAGE_FADE, v.fx.feedback_open, anim::PAGE_FADE_D);
            if t >= 0.999 && a >= 0.999 {
                top = feedback_card(pen, f, v, top) + 12.0;
            } else {
                let first_item = pen.items.len();
                let first_hit = pen.hits.len();
                let first_tip = pen.tips.len();
                let full_bottom = feedback_card(pen, f, v, top);
                let clip_h = ((full_bottom - top) * t).max(0.0);
                let area = Rect::new(left, top, right - left, clip_h);
                for h in &mut pen.hits[first_hit..] {
                    h.0 = parts::within(h.0, area);
                }
                for tp in &mut pen.tips[first_tip..] {
                    tp.0 = parts::within(tp.0, area);
                }
                let id = pen.id;
                pen.items.splice(first_item..first_item, [
                    Item { id, kind: Kind::PushClip { rect: area, radius: 0.0 } },
                    Item { id, kind: Kind::PushGroup { dx: 0.0, dy: 6.0 * (1.0 - t), scale: 1.0, origin: (0.0, 0.0), opacity: a } },
                ]);
                pen.item(Kind::PopGroup);
                pen.item(Kind::PopClip);
                pen.next();
                top = top + clip_h + 12.0;
            }
        }

        pen.section("faq");
        let faq = faq_for(v.prefs.lang);
        let cats = cats_for(v.prefs.lang);
        let active_cat = if cats.is_empty() { 0 } else { v.help_cat.min(cats.len() - 1) };
        let top = category_bar(pen, v, cats, active_cat, left, right, top) + 10.0;
        let active_items: &[usize] = cats.get(active_cat).map_or(&[], |c| c.items.as_slice());
        let room = right - left - 32.0;
        let opened = v.help.filter(|i| active_items.contains(i)).and_then(|i| faq.get(i).map(|qa| (i, cached_answer(pen, i, v.prefs.lang, &qa.a, room))));
        let ans_t = anim::ease_at(&anim::DRAWER_OPEN, v.fx.help_open, anim::DRAWER_OPEN_D);
        let ans_a = anim::ease_at(&anim::PAGE_FADE, v.fx.help_open, anim::PAGE_FADE_D);
        let extra = opened.as_ref().map_or(0.0, |(_, layout)| (layout.height + 10.0) * ans_t);
        let s_cat = anim::ease_at(&anim::PAGE_SLIDE, v.fx.help_cat, anim::PAGE_SLIDE_D);
        let a_cat = anim::ease_at(&anim::PAGE_FADE, v.fx.help_cat, anim::PAGE_FADE_D);
        pen.with_group(10.0 * v.fx.help_cat_dir * (1.0 - s_cat), 0.0, 1.0, (0.0, 0.0), a_cat, |pen| {
            pen.fill(left, top, right - left, ROW * active_items.len() as f32 + extra, 8.0, WHITE);
            let mut y = top;
            for (pos, &i) in active_items.iter().enumerate() {
                let Some(qa) = faq.get(i) else { continue };
                let (hit, open) = (Hit::Help(i), v.help == Some(i));
                if pos > 0 {
                    pen.hairline(left + 16.0, y, right - left - 32.0);
                }
                let r = Rect::new(left, y, right - left, ROW);
                if v.hover == Some(hit) || open {
                    pen.fill(r.x, r.y, r.w, r.h, 8.0, HOVER);
                }
                pen.hit(r, hit);
                let line = y + 12.0 + base(24.0, 16.0);
                pen.text(if open { "−" } else { "+" }, right - 16.0, line, Align::Right, (16.0, 500, MUTE));
                pen.cut(&qa.q, left + 16.0, line, room - 24.0, Align::Left, (16.0, 600, INK));
                y += ROW;
                if let Some((_, layout)) = opened.as_ref().filter(|(at, _)| *at == i) {
                    let clip_h = ((layout.height + 10.0) * ans_t).max(0.0);
                    if ans_t >= 0.999 && ans_a >= 0.999 {
                        y = draw_answer(pen, layout, left + 16.0, y) + 10.0;
                    } else {
                        let whole = pen.clip;
                        let area = Rect::new(left, y, right - left, clip_h);
                        pen.item(Kind::PushClip { rect: area, radius: 0.0 });
                        pen.clip = parts::within(area, whole);
                        pen.with_group(0.0, 6.0 * (1.0 - ans_t), 1.0, (0.0, 0.0), ans_a, |pen| {
                            draw_answer(pen, layout, left + 16.0, y);
                        });
                        pen.item(Kind::PopClip);
                        pen.clip = whole;
                        y += clip_h;
                    }
                }
            }
            bottom = y + 8.0;
        });
    });
    bottom
}

fn category_bar(pen: &mut Pen, v: &View, cats: &[HelpCategory], active_cat: usize, left: f32, right: f32, top: f32) -> f32 {
    if cats.is_empty() {
        return top;
    }
    let (pill_h, pad_x, gap_x, gap_y) = (30.0, 12.0, 8.0, 8.0);
    let mut cx = left;
    let mut cy = top;
    let mut rects = Vec::with_capacity(cats.len());
    for (c, cat) in cats.iter().enumerate() {
        let on = c == active_cat;
        let hover = v.hover == Some(Hit::HelpCat(c));
        let ink = (14.0, if on { 600 } else { 500 }, if on { WHITE } else if hover { INK } else { SEG_LABEL_OFF });
        let pill_w = (pen.wide(&cat.name, ink) + 2.0 * pad_x).min((right - left).max(16.0));
        if cx > left && cx + pill_w > right + 0.5 {
            cx = left;
            cy += pill_h + gap_y;
        }
        rects.push((Rect::new(cx, cy, pill_w, pill_h), ink, on, hover));
        cx += pill_w + gap_x;
    }
    let to = rects[active_cat].0;
    let from = rects.get(v.fx.help_cat_from).map(|x| x.0).filter(|f| (f.y - to.y).abs() < 1.0).unwrap_or(to);
    let t = anim::ease_at(&anim::INDICATOR, v.fx.help_cat, anim::INDICATOR_D);
    let gliding = v.fx.help_cat < anim::INDICATOR_D && (from.y - to.y).abs() < 1.0;
    for (c, (r, _, on, hover)) in rects.iter().enumerate() {
        if !(*on && !gliding) {
            pen.fill(r.x, r.y, r.w, r.h, 6.0, if *hover { HOVER } else { WHITE });
            pen.item(Kind::Border { rect: *r, radius: 6.0, color: RULE, width: 1.0 });
            pen.next();
        }
        let _ = c;
    }
    if gliding {
        let pill = Rect::new(from.x + (to.x - from.x) * t, to.y, from.w + (to.w - from.w) * t, to.h);
        pen.fill(pill.x, pill.y, pill.w, pill.h, 6.0, INK);
    } else {
        pen.fill(to.x, to.y, to.w, to.h, 6.0, INK);
    }
    for (c, ((r, ink, _, _), cat)) in rects.into_iter().zip(cats.iter()).enumerate() {
        pen.put(&cat.name, r.x + r.w / 2.0, r.y + base(pill_h, 14.0), Align::Center, ink);
        pen.hit(r, Hit::HelpCat(c));
    }
    cy + pill_h
}

#[derive(Clone)]
pub(super) struct AnswerLayout {
    pub(super) height: f32,
    room: f32,
    blocks: Vec<AnswerBlock>,
}

#[derive(Clone)]
enum AnswerBlock {
    Paragraph { lines: Vec<String> },
    Subheading { lines: Vec<String> },
    Bullet { lines: Vec<String> },
    Callout { lines: Vec<String>, height: f32 },
    Table(TableLayout),
}

#[derive(Clone)]
struct TableLayout {
    width: f32,
    col_w: Vec<f32>,
    row_heights: Vec<f32>,
    cells: Vec<Vec<Vec<String>>>,
    total_h: f32,
}

fn cached_answer(pen: &Pen, idx: usize, lang: Lang, text: &str, room: f32) -> AnswerLayout {
    use std::cell::RefCell;
    thread_local! {
        static CACHE: RefCell<Option<(usize, Lang, u32, AnswerLayout)>> = const { RefCell::new(None) };
    }
    let bits = room.to_bits();
    if let Some(hit) = CACHE.with(|c| {
        c.borrow().as_ref().and_then(|(i, l, b, layout)| (*i == idx && *l == lang && *b == bits).then(|| layout.clone()))
    }) {
        return hit;
    }
    let built = layout_answer(pen, text, room);
    CACHE.with(|c| *c.borrow_mut() = Some((idx, lang, bits, built.clone())));
    built
}

pub(super) fn layout_answer(pen: &Pen, text: &str, room: f32) -> AnswerLayout {
    let room = room.max(0.0);
    let raw_lines: Vec<&str> = text.split('\n').map(|l| l.trim_end_matches('\r')).collect();
    let mut blocks = Vec::new();
    let mut idx = 0;

    while idx < raw_lines.len() {
        let line = raw_lines[idx];
        if line.trim().is_empty() {
            idx += 1;
            continue;
        }
        if let Some(rest) = line.strip_prefix("## ") {
            blocks.push(AnswerBlock::Subheading { lines: wrap(rest, room.max(16.0), &|s| pen.wide(s, SUBHEADING_INK)) });
            idx += 1;
        } else if let Some(rest) = line.strip_prefix("- ") {
            blocks.push(AnswerBlock::Bullet { lines: wrap(rest, (room - 16.0).max(16.0), &|s| pen.wide(s, ANSWER)) });
            idx += 1;
        } else if line.starts_with("> ") {
            let wrap_w = (room - 24.0).max(16.0);
            let mut lines = Vec::new();
            while idx < raw_lines.len() {
                if let Some(rest) = raw_lines[idx].strip_prefix("> ") {
                    lines.extend(wrap(rest, wrap_w, &|s| pen.wide(s, CALLOUT_INK)));
                    idx += 1;
                } else {
                    break;
                }
            }
            let height = lines.len().max(1) as f32 * CALLOUT_H + 16.0;
            blocks.push(AnswerBlock::Callout { lines, height });
        } else if line.trim_start().starts_with('|') {
            let start = idx;
            while idx < raw_lines.len() && raw_lines[idx].trim_start().starts_with('|') {
                idx += 1;
            }
            let table_raw = &raw_lines[start..idx];
            if let Some(table) = layout_table(pen, table_raw, room) {
                blocks.push(AnswerBlock::Table(table));
            } else {
                for &raw in table_raw {
                    blocks.push(AnswerBlock::Paragraph { lines: wrap(raw, room.max(16.0), &|s| pen.wide(s, ANSWER)) });
                }
            }
        } else {
            blocks.push(AnswerBlock::Paragraph { lines: wrap(line, room.max(16.0), &|s| pen.wide(s, ANSWER)) });
            idx += 1;
        }
    }

    let mut height = 0.0;
    for (i, block) in blocks.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|p| blocks.get(p));
        height += block_gap(prev, block) + block_height(block);
    }

    AnswerLayout { height, room, blocks }
}

pub(super) fn draw_answer(pen: &mut Pen, layout: &AnswerLayout, x: f32, y: f32) -> f32 {
    let mut cur_y = y;
    for (i, block) in layout.blocks.iter().enumerate() {
        let prev = i.checked_sub(1).and_then(|p| layout.blocks.get(p));
        cur_y += block_gap(prev, block);
        match block {
            AnswerBlock::Paragraph { lines } => {
                for l in lines {
                    pen.put(l, x, cur_y + base(LINE_H, ANSWER.0), Align::Left, ANSWER);
                    cur_y += LINE_H;
                }
            }
            AnswerBlock::Subheading { lines } => {
                for l in lines {
                    pen.put(l, x, cur_y + base(SUBHEADING_H, SUBHEADING_INK.0), Align::Left, SUBHEADING_INK);
                    cur_y += SUBHEADING_H;
                }
            }
            AnswerBlock::Bullet { lines } => {
                pen.put("•", x + 4.0, cur_y + base(LINE_H, ANSWER.0), Align::Left, ANSWER);
                for l in lines {
                    pen.put(l, x + 16.0, cur_y + base(LINE_H, ANSWER.0), Align::Left, ANSWER);
                    cur_y += LINE_H;
                }
            }
            AnswerBlock::Callout { lines, height } => {
                pen.fill(x, cur_y, layout.room, *height, 6.0, GROUND);
                pen.fill(x, cur_y, 3.0, *height, 1.5, EVEN);
                let mut ty = cur_y + 8.0;
                for l in lines {
                    pen.put(l, x + 14.0, ty + base(CALLOUT_H, CALLOUT_INK.0), Align::Left, CALLOUT_INK);
                    ty += CALLOUT_H;
                }
                cur_y += *height;
            }
            AnswerBlock::Table(t) => {
                draw_table(pen, t, x, cur_y);
                cur_y += t.total_h;
            }
        }
    }
    cur_y
}

fn block_gap(prev: Option<&AnswerBlock>, cur: &AnswerBlock) -> f32 {
    let Some(prev) = prev else { return 0.0 };
    let base_gap = match (prev, cur) {
        (AnswerBlock::Bullet { .. }, AnswerBlock::Bullet { .. }) => 4.0,
        (AnswerBlock::Subheading { .. }, _) => 4.0,
        _ => 8.0,
    };
    let sub_top = if matches!(cur, AnswerBlock::Subheading { .. }) { 4.0 } else { 0.0 };
    base_gap + sub_top
}

fn block_height(block: &AnswerBlock) -> f32 {
    match block {
        AnswerBlock::Paragraph { lines } | AnswerBlock::Bullet { lines } => lines.len().max(1) as f32 * LINE_H,
        AnswerBlock::Subheading { lines } => lines.len().max(1) as f32 * SUBHEADING_H,
        AnswerBlock::Callout { height, .. } => *height,
        AnswerBlock::Table(t) => t.total_h,
    }
}

fn table_cell_ink(row: usize, col: usize) -> Ink {
    if row == 0 || col == 0 {
        (13.5, 600, INK)
    } else {
        (13.5, 400, INK)
    }
}

fn parse_table_row(line: &str) -> Vec<String> {
    let s = line.trim();
    let s = s.strip_prefix('|').unwrap_or(s);
    let s = s.strip_suffix('|').unwrap_or(s);
    s.split('|').map(|c| c.trim().to_string()).collect()
}

fn is_table_divider(cells: &[String]) -> bool {
    !cells.is_empty() && cells.iter().all(|c| c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')) && cells.iter().any(|c| c.contains('-'))
}

fn layout_table(pen: &Pen, raw_lines: &[&str], room: f32) -> Option<TableLayout> {
    let mut rows: Vec<Vec<String>> = raw_lines.iter().map(|l| parse_table_row(l)).filter(|cells| !is_table_divider(cells)).collect();
    let ncols = rows.first()?.len();
    if ncols < 2 {
        return None;
    }
    for row in &mut rows {
        row.resize(ncols, String::new());
    }

    let natural: Vec<f32> = (0..ncols)
        .map(|c| rows.iter().enumerate().map(|(r, row)| pen.wide(&row[c], table_cell_ink(r, c)) + 2.0 * TABLE_PAD_X).fold(0.0_f32, f32::max))
        .collect();

    let min_col = (room / ncols as f32).min(54.0);
    let total_natural: f32 = natural.iter().sum();
    let mut col_w = vec![0.0_f32; ncols];

    if total_natural <= room {
        let leftover = (room - total_natural).max(0.0);
        for (c, &nat) in natural.iter().enumerate() {
            let share = if total_natural > 0.0 { nat / total_natural } else { 1.0 / ncols as f32 };
            col_w[c] = nat + leftover * share;
        }
    } else {
        let compact: Vec<bool> = natural.iter().map(|&n| n <= min_col * 1.6).collect();
        let compact_sum: f32 = natural.iter().zip(&compact).filter(|&(_, &is_c)| is_c).map(|(&n, _)| n.max(min_col)).sum();
        let wide_count = compact.iter().filter(|&&is_c| !is_c).count();

        if wide_count > 0 && room - compact_sum >= wide_count as f32 * min_col {
            let rem = room - compact_sum;
            let excess_rem = (rem - wide_count as f32 * min_col).max(0.0);
            let wide_nat_excess: f32 = natural
                .iter()
                .zip(&compact)
                .filter(|&(_, &is_c)| !is_c)
                .map(|(&n, _)| (n - min_col).max(0.0))
                .sum();
            for c in 0..ncols {
                if compact[c] {
                    col_w[c] = natural[c].max(min_col);
                } else {
                    let share = if wide_nat_excess > 0.0 {
                        (natural[c] - min_col).max(0.0) / wide_nat_excess
                    } else {
                        1.0 / wide_count as f32
                    };
                    col_w[c] = min_col + excess_rem * share;
                }
            }
        } else {
            let excess_rem = (room - ncols as f32 * min_col).max(0.0);
            let nat_excess: f32 = natural.iter().map(|&n| (n - min_col).max(0.0)).sum();
            for c in 0..ncols {
                let share = if nat_excess > 0.0 {
                    (natural[c] - min_col).max(0.0) / nat_excess
                } else {
                    1.0 / ncols as f32
                };
                col_w[c] = min_col + excess_rem * share;
            }
        }
    }

    let sum_init: f32 = col_w[..ncols - 1].iter().sum();
    col_w[ncols - 1] = (room - sum_init).max(0.0);

    let mut cells = Vec::with_capacity(rows.len());
    let mut row_heights = Vec::with_capacity(rows.len());
    for (r, row) in rows.iter().enumerate() {
        let mut wrapped_row = Vec::with_capacity(ncols);
        let mut max_lines = 1_usize;
        for (c, cell) in row.iter().enumerate() {
            let ink = table_cell_ink(r, c);
            let wrap_w = (col_w[c] - 2.0 * TABLE_PAD_X).max(1.0);
            let wrapped = wrap(cell, wrap_w, &|s| pen.wide(s, ink));
            max_lines = max_lines.max(wrapped.len());
            wrapped_row.push(wrapped);
        }
        row_heights.push(max_lines as f32 * TABLE_LINE_H + 2.0 * TABLE_PAD_Y);
        cells.push(wrapped_row);
    }

    let total_h: f32 = row_heights.iter().sum();
    Some(TableLayout { width: room, col_w, row_heights, cells, total_h })
}

fn draw_table(pen: &mut Pen, t: &TableLayout, x: f32, y: f32) {
    pen.fill(x, y, t.width, t.total_h, 6.0, WHITE);
    let hdr_h = t.row_heights[0];
    pen.fill(x, y, t.width, hdr_h, 6.0, GROUND);
    if t.row_heights.len() > 1 && hdr_h > 12.0 {
        pen.fill(x, y + 6.0, t.width, hdr_h - 6.0, 0.0, GROUND);
    }
    let mut row_y = y;
    for (r, (row, &rh)) in t.cells.iter().zip(&t.row_heights).enumerate() {
        if r > 0 {
            pen.hairline(x, row_y, t.width);
        }
        let mut col_x = x;
        for (c, (cell_lines, &cw)) in row.iter().zip(&t.col_w).enumerate() {
            let ink = table_cell_ink(r, c);
            pen.item(Kind::PushClip { rect: Rect::new(col_x + 2.0, row_y, (cw - 4.0).max(0.0), rh), radius: 0.0 });
            for (li, line_str) in cell_lines.iter().enumerate() {
                let baseline = row_y + TABLE_PAD_Y + li as f32 * TABLE_LINE_H + base(TABLE_LINE_H, ink.0);
                pen.put(line_str, col_x + TABLE_PAD_X, baseline, Align::Left, ink);
            }
            pen.item(Kind::PopClip);
            col_x += cw;
        }
        row_y += rh;
    }
    let mut col_x = x;
    for &cw in t.col_w.iter().take(t.col_w.len().saturating_sub(1)) {
        col_x += cw;
        pen.fill(col_x, y, pen.hair, t.total_h, 0.0, LINE);
    }
    pen.item(Kind::Border { rect: Rect::new(x, y, t.width, t.total_h), radius: 6.0, color: RULE, width: 1.0 });
    pen.next();
}

fn feedback_card(pen: &mut Pen, f: FeedbackView<'_>, v: &View, top: f32) -> f32 {
    let (left, right) = (pen.pane.0, pen.pane.1);
    let card_at = pen.card(top);
    let inner_x = left + 16.0;
    let inner_w = right - left - 32.0;
    let mut cur = top + 16.0;

    // Multi-line input box
    let sending = matches!(f.status, FeedbackStatus::Sending);
    let box_rect = Rect::new(inner_x, cur, inner_w, INPUT_H);
    pen.fill(box_rect.x, box_rect.y, box_rect.w, box_rect.h, 6.0, GROUND);
    let border_col = if !sending && v.hover == Some(Hit::FeedbackInput) {
        MUTE
    } else {
        Color::hex(0xd4d8dd, 1.0)
    };
    pen.item(Kind::Border { rect: box_rect, radius: 6.0, color: border_col, width: 1.0 });
    pen.next();
    if !sending {
        pen.hit(box_rect, Hit::FeedbackInput);
    }

    let text_ink = (14.5, 400, INK);
    let ph_ink = (14.5, 400, MUTE);
    let normalized = f.draft.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    let chars = trimmed.chars().count();
    let lines_count = trimmed.lines().count();

    pen.item(Kind::PushClip { rect: Rect::new(box_rect.x + 8.0, box_rect.y + 6.0, box_rect.w - 16.0, box_rect.h - 24.0), radius: 0.0 });
    if f.draft.is_empty() {
        let ph = t("输入建议、吐槽或遇到的问题（最多 500 字，Ctrl+Enter 发送）");
        let wrapped = wrap(&ph, inner_w - 20.0, &|s| pen.wide(s, ph_ink));
        for (i, line_str) in wrapped.iter().take(4).enumerate() {
            pen.put(line_str, box_rect.x + 10.0, box_rect.y + 8.0 + i as f32 * 20.0 + base(20.0, 14.5), Align::Left, ph_ink);
        }
    } else {
        let mut draw_y = box_rect.y + 8.0;
        for para in normalized.split('\n') {
            if para.is_empty() {
                draw_y += 20.0;
                continue;
            }
            for line_str in wrap(para, inner_w - 20.0, &|s| pen.wide(s, text_ink)) {
                if draw_y + 20.0 <= box_rect.bottom() - 16.0 {
                    pen.put(&line_str, box_rect.x + 10.0, draw_y + base(20.0, 14.5), Align::Left, text_ink);
                }
                draw_y += 20.0;
            }
        }
    }
    pen.item(Kind::PopClip);

    let count_col = if chars > 500 || lines_count > 30 { THEM } else { MUTE };
    pen.put(&format!("{chars}/500"), box_rect.right() - 8.0, box_rect.bottom() - 18.0 + base(16.0, 12.0), Align::Right, (12.0, 500, count_col));
    cur += INPUT_H + 10.0;

    // Muted attachment + daily quota line
    let attach = t("会附上：程序日志、设置、版本和系统信息、游戏账号名和区服");
    let quota = fmt("今天还能发 {} 条", &[&f.remaining.to_string()]);
    let note_text = format!("{attach} · {quota}");
    let note_ink = (13.0, 400, MUTE);
    for l in wrap(&note_text, inner_w, &|s| pen.wide(s, note_ink)) {
        pen.put(&l, inner_x, cur + base(19.0, 13.0), Align::Left, note_ink);
        cur += 19.0;
    }

    // Status message in place (if any)
    let status_line: Option<(String, Color, bool)> = match f.status {
        FeedbackStatus::Idle => (f.remaining == 0).then(|| (t("今天已经发了 3 条，明天再来").into_owned(), WARN, false)),
        FeedbackStatus::Sending => Some((t("正在发送…").into_owned(), MUTE, true)),
        FeedbackStatus::Sent(id) => Some((fmt("已发送，编号 {}", &[id]), US, false)),
        FeedbackStatus::OverQuota => Some((t("今天已经发了 3 条，明天再来").into_owned(), WARN, false)),
        FeedbackStatus::Failed(reason) => Some((fmt("没发出去：{}，文字已保留，稍后再试", &[&t(reason)]), THEM, false)),
    };
    if let Some((msg, col, spin)) = status_line {
        cur += 6.0;
        let msg_ink = (14.0, 500, col);
        let msg_x = inner_x + if spin { 20.0 } else { 0.0 };
        let lines = wrap(&msg, inner_w - if spin { 20.0 } else { 0.0 }, &|s| pen.wide(s, msg_ink));
        if spin {
            pen.spin(inner_x, cur + base(20.0, 14.0));
        }
        for l in lines {
            pen.put(&l, msg_x, cur + base(20.0, 14.0), Align::Left, msg_ink);
            cur += 20.0;
        }
    }

    // Action buttons at bottom right: 取消 and 发送
    cur += 12.0;
    let can_send = v.prefs.share_asked && !sending && f.remaining > 0 && !trimmed.is_empty() && chars <= 500 && lines_count <= 30;
    let send_ink = (14.5, 600, if can_send { WHITE } else { MUTE });
    let send_w = (pen.width("发送", send_ink) + 32.0).max(76.0);
    let send_rect = Rect::new(right - 16.0 - send_w, cur, send_w, 34.0);
    let send_bg = if !can_send {
        Color::hex(0xd4d8dd, 1.0)
    } else if v.hover == Some(Hit::FeedbackSend) {
        EVEN
    } else {
        INK
    };
    pen.item(Kind::Fill { rect: send_rect, radius: 6.0, color: send_bg });
    pen.next();
    pen.text("发送", send_rect.x + send_rect.w / 2.0, cur + 6.0 + base(22.0, 14.5), Align::Center, send_ink);
    if can_send {
        pen.hit(send_rect, Hit::FeedbackSend);
    } else if !v.prefs.share_asked {
        pen.tip(send_rect, "help_feedback_consent");
    }

    let cancel_ink = choice(14.5, false, v.hover == Some(Hit::FeedbackCancel));
    let cancel_w = pen.width("取消", cancel_ink) + 20.0;
    let cancel_rect = Rect::new(send_rect.x - 10.0 - cancel_w, cur, cancel_w, 34.0);
    if v.hover == Some(Hit::FeedbackCancel) {
        pen.fill(cancel_rect.x, cancel_rect.y, cancel_rect.w, cancel_rect.h, 6.0, HOVER);
    }
    pen.text("取消", cancel_rect.x + cancel_rect.w / 2.0, cur + 6.0 + base(22.0, 14.5), Align::Center, cancel_ink);
    pen.hit(cancel_rect, Hit::FeedbackCancel);

    let bottom = cur + 34.0 + 16.0;
    pen.grow(card_at, bottom - top);
    bottom
}

fn help_switch(pen: &mut Pen, v: &View, x: f32, top: f32) {
    let items = [(HelpTab::Help, "帮助"), (HelpTab::Sponsor, "赞赏")];
    let (pad_x, track_pad, gap, seg_h, track_h) = (14.0, 3.0, 2.0, 26.0, 32.0);
    let widths: Vec<f32> = items.iter().map(|(_, label)| 2.0 * pad_x + pen.width(label, (14.0, 600, INK))).collect();
    let total = 2.0 * track_pad + widths.iter().sum::<f32>() + gap;
    pen.fill(x, top, total, track_h, 8.0, SEG_TRACK);
    let mut rects = Vec::with_capacity(2);
    let mut sx = x + track_pad;
    for &seg_w in &widths {
        rects.push(Rect::new(sx, top + track_pad, seg_w, seg_h));
        sx += seg_w + gap;
    }
    let active_idx = usize::from(v.help_tab == HelpTab::Sponsor);
    let from_idx = 1 - active_idx;
    let to = rects[active_idx];
    let from = rects[from_idx];
    let t = anim::ease_at(&anim::INDICATOR, v.fx.help_tab, anim::INDICATOR_D);
    let pill = Rect::new(from.x + (to.x - from.x) * t, to.y, from.w + (to.w - from.w) * t, to.h);
    pen.fill(pill.x, pill.y, pill.w, pill.h, 6.0, WHITE);
    pen.item(Kind::Border { rect: pill, radius: 6.0, color: RULE, width: 1.0 });
    for ((sub, label), r) in items.into_iter().zip(rects) {
        let on = sub == v.help_tab;
        let hover = v.hover == Some(Hit::HelpTab(sub));
        let ink = (14.0, if on { 600 } else { 500 }, if on || hover { INK } else { SEG_LABEL_OFF });
        pen.text(label, r.x + r.w / 2.0, r.y + base(seg_h, 14.0), Align::Center, ink);
        pen.hit(r, Hit::HelpTab(sub));
    }
}

fn sponsor_card(pen: &mut Pen, v: &View, top: f32) -> f32 {
    pen.section("sponsor");
    let (left, right) = (pen.pane.0, pen.pane.1);
    let card_at = pen.card(top);
    let wide = right - left - 48.0 >= 560.0;
    let zh = v.prefs.lang == Lang::Zh;

    let bottom = if !zh {
        if wide {
            let inner_x = left + 24.0;
            let inner_w = right - left - 48.0;
            let body_top = top + 24.0;
            let mut cur = draw_sponsor_heading(pen, inner_x, body_top, inner_w);
            cur = draw_sponsor_copy(pen, inner_x, cur, inner_w, 23.5);
            cur += 16.0;
            pen.hairline(inner_x, cur, inner_w);
            cur += 16.0;
            let gap = 24.0;
            let col_w = (inner_w - gap * 2.0 - 1.0) / 2.0;
            let left_bottom = draw_afdian_section(pen, v, inner_x, cur, col_w);
            let col2_x = inner_x + col_w + gap + 1.0 + gap;
            let right_bottom = draw_bmc_section(pen, v, col2_x, cur, col_w);
            let row_h = (left_bottom - cur).max(right_bottom - cur);
            pen.fill(inner_x + col_w + gap, cur, 1.0, row_h, 0.0, LINE);
            cur + row_h + 24.0
        } else {
            let inner_x = left + 20.0;
            let inner_w = right - left - 40.0;
            let mut cur = draw_sponsor_heading(pen, inner_x, top + 20.0, inner_w);
            cur = draw_sponsor_copy(pen, inner_x, cur, inner_w, 22.5);
            cur += 12.0;
            pen.hairline(inner_x, cur, inner_w);
            cur += 14.0;
            cur = draw_afdian_section(pen, v, inner_x, cur, inner_w);
            cur += 14.0;
            pen.hairline(inner_x, cur, inner_w);
            cur += 14.0;
            cur = draw_bmc_section(pen, v, inner_x, cur, inner_w);
            cur + 20.0
        }
    } else if wide {
        let inner_x = left + 24.0;
        let inner_w = right - left - 48.0;
        let body_top = top + 24.0;
        let (qr_col_w, gap) = (216.0, 24.0);
        let left_w = inner_w - qr_col_w - gap * 2.0 - 1.0;

        let mut cur = draw_sponsor_heading(pen, inner_x, body_top, left_w);
        cur = draw_sponsor_copy(pen, inner_x, cur, left_w, 23.5);
        cur += 16.0;
        pen.hairline(inner_x, cur, left_w);
        cur += 16.0;
        let left_bottom = draw_afdian_section(pen, v, inner_x, cur, left_w);

        let qr_size = 172.0;
        let cap_ink = (12.5, 400, MUTE);
        let cap_lines = wrap(&t("微信扫一扫，金额随意"), qr_col_w, &|s| pen.wide(s, cap_ink));
        let qr_block_h = qr_size + 10.0 + 21.0 + 3.0 + cap_lines.len().max(1) as f32 * 18.0;
        let content_h = (left_bottom - body_top).max(qr_block_h);

        pen.fill(inner_x + left_w + gap, body_top, 1.0, content_h, 0.0, LINE);

        let qr_col_x = inner_x + left_w + gap + 1.0 + gap;
        let qr_cx = qr_col_x + qr_col_w / 2.0;
        let mut qy = body_top + (content_h - qr_block_h) / 2.0;
        pen.item(Kind::Image { image: Picture::WechatTip, rect: Rect::new(qr_cx - qr_size / 2.0, qy, qr_size, qr_size), opacity: 1.0 });
        qy += qr_size + 10.0;

        let lbl_ink = (15.0, 600, INK);
        let lbl_w = pen.width("微信赞赏", lbl_ink);
        let row_w = 6.0 + 7.0 + lbl_w;
        let row_x = qr_cx - row_w / 2.0;
        pen.fill(row_x, qy + (21.0 - 6.0) / 2.0, 6.0, 6.0, 3.0, US);
        pen.text("微信赞赏", row_x + 13.0, qy + base(21.0, lbl_ink.0), Align::Left, lbl_ink);
        qy += 21.0 + 3.0;

        for line_str in cap_lines {
            pen.put(&line_str, qr_cx, qy + base(18.0, cap_ink.0), Align::Center, cap_ink);
            qy += 18.0;
        }
        body_top + content_h + 24.0
    } else {
        let inner_x = left + 20.0;
        let inner_w = right - left - 40.0;
        let mut cur = draw_sponsor_heading(pen, inner_x, top + 20.0, inner_w);
        cur = draw_sponsor_copy(pen, inner_x, cur, inner_w, 22.5);
        cur += 12.0;
        pen.hairline(inner_x, cur, inner_w);
        cur += 14.0;
        cur = draw_afdian_section(pen, v, inner_x, cur, inner_w);
        cur += 14.0;
        pen.hairline(inner_x, cur, inner_w);
        cur += 14.0;

        let qr_size = 124.0;
        let cap_ink = (13.0, 400, MUTE);
        if inner_w >= 260.0 {
            pen.item(Kind::Image { image: Picture::WechatTip, rect: Rect::new(inner_x, cur, qr_size, qr_size), opacity: 1.0 });
            let tx = inner_x + qr_size + 16.0;
            let tw = (inner_x + inner_w - tx).max(60.0);
            let cap_lines = wrap(&t("微信扫一扫，金额随意"), tw, &|s| pen.wide(s, cap_ink));
            let text_h = 21.0 + 5.0 + cap_lines.len().max(1) as f32 * 19.0;
            let mut ty = cur + (qr_size - text_h) / 2.0;
            pen.fill(tx, ty + (21.0 - 6.0) / 2.0, 6.0, 6.0, 3.0, US);
            pen.text("微信赞赏", tx + 13.0, ty + base(21.0, 15.0), Align::Left, (15.0, 600, INK));
            ty += 21.0 + 5.0;
            for line_str in cap_lines {
                pen.put(&line_str, tx, ty + base(19.0, cap_ink.0), Align::Left, cap_ink);
                ty += 19.0;
            }
            cur + qr_size + 20.0
        } else {
            let cx = inner_x + inner_w / 2.0;
            pen.item(Kind::Image { image: Picture::WechatTip, rect: Rect::new(cx - qr_size / 2.0, cur, qr_size, qr_size), opacity: 1.0 });
            cur += qr_size + 10.0;
            let lbl_ink = (15.0, 600, INK);
            let row_w = 6.0 + 7.0 + pen.width("微信赞赏", lbl_ink);
            let row_x = cx - row_w / 2.0;
            pen.fill(row_x, cur + (21.0 - 6.0) / 2.0, 6.0, 6.0, 3.0, US);
            pen.text("微信赞赏", row_x + 13.0, cur + base(21.0, lbl_ink.0), Align::Left, lbl_ink);
            cur += 21.0 + 3.0;
            for line_str in wrap(&t("微信扫一扫，金额随意"), inner_w, &|s| pen.wide(s, cap_ink)) {
                pen.put(&line_str, cx, cur + base(19.0, cap_ink.0), Align::Center, cap_ink);
                cur += 19.0;
            }
            cur + 20.0
        }
    };

    pen.grow(card_at, bottom - top);
    bottom + 8.0
}

fn draw_sponsor_heading(pen: &mut Pen, x: f32, y: f32, w: f32) -> f32 {
    let title_ink = (18.0, 700, INK);
    let badge_ink = (12.0, 600, US);
    pen.text("支持海猴通鉴", x, y + base(26.0, title_ink.0), Align::Left, title_ink);
    let title_w = pen.width("支持海猴通鉴", title_ink);
    let pill_w = (pen.width("免费 · 无广告 · 永无付费墙", badge_ink) + 16.0).min(w);
    let (px, py) = if title_w + 10.0 + pill_w <= w { (x + title_w + 10.0, y + 2.0) } else { (x, y + 26.0 + 6.0) };
    pen.fill(px, py, pill_w, 22.0, 4.0, SPONSOR_BADGE_BG);
    pen.ell("免费 · 无广告 · 永无付费墙", px + 8.0, py + base(22.0, badge_ink.0), (pill_w - 16.0).max(0.0), Align::Left, badge_ink);
    py + 22.0 + 12.0
}

fn draw_sponsor_copy(pen: &mut Pen, x: f32, mut y: f32, w: f32, line_h: f32) -> f32 {
    let paras = [
        "海猴通鉴最初只是我业余写给自己打随机战的小工具。它一直免费、无广告，以后也不会设任何付费门槛，所有功能大家放心白嫖。",
        "不过缓存服务器和 AI Token 每月都有固定开销。如果它曾帮你避过坑、看过局，方便的话可以请我喝杯咖啡，顺便给服务器续口命。赞赏全凭自愿，玩得开心最重要，祝各位舰长把把顺风！",
    ];
    for (i, para) in paras.iter().enumerate() {
        for line_str in wrap(&t(para), w, &|s| pen.wide(s, SPONSOR_COPY)) {
            pen.put(&line_str, x, y + base(line_h, SPONSOR_COPY.0), Align::Left, SPONSOR_COPY);
            y += line_h;
        }
        if i == 0 {
            y += 8.0;
        }
    }
    y
}

fn draw_afdian_section(pen: &mut Pen, v: &View, x: f32, mut y: f32, w: f32) -> f32 {
    let title_ink = (15.0, 600, INK);
    let note_ink = (13.0, 400, MUTE);
    pen.text("爱发电", x, y + base(21.0, title_ink.0), Align::Left, title_ink);
    let title_w = pen.width("爱发电", title_ink);
    let note_w = pen.width("支持微信 / 支付宝 · 单次或按月", note_ink);
    if title_w + 10.0 + note_w <= w {
        pen.text("支持微信 / 支付宝 · 单次或按月", x + title_w + 10.0, y + base(21.0, note_ink.0), Align::Left, note_ink);
        y += 21.0;
    } else {
        y += 21.0 + 4.0;
        for line_str in wrap(&t("支持微信 / 支付宝 · 单次或按月"), w, &|s| pen.wide(s, note_ink)) {
            pen.put(&line_str, x, y + base(19.0, note_ink.0), Align::Left, note_ink);
            y += 19.0;
        }
    }
    y += 12.0;

    let btn_ink = (14.0, 600, WHITE);
    let btn_w = (pen.width("前往爱发电 ›", btn_ink) + 32.0).max(128.0).min(w);
    let btn_rect = Rect::new(x, y, btn_w, 36.0);
    let bg = if v.hover == Some(Hit::SponsorAfdian) { AFDIAN_HOVER } else { AFDIAN_BG };
    pen.item(Kind::Fill { rect: btn_rect, radius: 6.0, color: bg });
    pen.next();
    pen.text("前往爱发电 ›", btn_rect.x + btn_rect.w / 2.0, y + base(36.0, btn_ink.0), Align::Center, btn_ink);
    pen.hit(btn_rect, Hit::SponsorAfdian);
    pen.tip(btn_rect, "sponsor_afdian");

    let url_ink = (13.0, 400, NOLOG);
    let url_w = pen.wide("ifdian.net/a/Tsurumi2778", url_ink);
    if btn_w + 14.0 + url_w <= w {
        pen.put("ifdian.net/a/Tsurumi2778", x + btn_w + 14.0, y + base(36.0, url_ink.0), Align::Left, url_ink);
        y + 36.0
    } else {
        y += 36.0 + 8.0;
        pen.put("ifdian.net/a/Tsurumi2778", x, y + base(18.0, url_ink.0), Align::Left, url_ink);
        y + 18.0
    }
}

fn draw_bmc_section(pen: &mut Pen, v: &View, x: f32, mut y: f32, w: f32) -> f32 {
    let title_ink = (15.0, 600, INK);
    let note_ink = (13.0, 400, MUTE);
    pen.put("Buy Me a Coffee", x, y + base(21.0, title_ink.0), Align::Left, title_ink);
    let title_w = pen.wide("Buy Me a Coffee", title_ink);
    let note_w = pen.width("支持国际卡 / Apple Pay / Google Pay", note_ink);
    if title_w + 10.0 + note_w <= w {
        pen.text("支持国际卡 / Apple Pay / Google Pay", x + title_w + 10.0, y + base(21.0, note_ink.0), Align::Left, note_ink);
        y += 21.0;
    } else {
        y += 21.0 + 4.0;
        for line_str in wrap(&t("支持国际卡 / Apple Pay / Google Pay"), w, &|s| pen.wide(s, note_ink)) {
            pen.put(&line_str, x, y + base(19.0, note_ink.0), Align::Left, note_ink);
            y += 19.0;
        }
    }
    y += 12.0;

    let btn_ink = (14.0, 600, INK);
    let btn_w = (pen.wide("Buy Me a Coffee ›", btn_ink) + 32.0).max(128.0).min(w);
    let btn_rect = Rect::new(x, y, btn_w, 36.0);
    let bg = if v.hover == Some(Hit::SponsorBmc) { BMC_HOVER } else { BMC_BG };
    pen.item(Kind::Fill { rect: btn_rect, radius: 6.0, color: bg });
    pen.next();
    pen.put("Buy Me a Coffee ›", btn_rect.x + btn_rect.w / 2.0, y + base(36.0, btn_ink.0), Align::Center, btn_ink);
    pen.hit(btn_rect, Hit::SponsorBmc);
    pen.tip(btn_rect, "sponsor_bmc");

    let url_ink = (13.0, 400, NOLOG);
    let url_w = pen.wide("buymeacoffee.com/Simohara", url_ink);
    if btn_w + 14.0 + url_w <= w {
        pen.put("buymeacoffee.com/Simohara", x + btn_w + 14.0, y + base(36.0, url_ink.0), Align::Left, url_ink);
        y + 36.0
    } else {
        y += 36.0 + 8.0;
        pen.put("buymeacoffee.com/Simohara", x, y + base(18.0, url_ink.0), Align::Left, url_ink);
        y + 18.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::view::tests::Flat;

    fn test_pen() -> Pen<'static> {
        let v = View { size: (840.0, 720.0), scale: 1.0, ..Default::default() };
        Pen::new(&v, &Flat)
    }

    #[test]
    fn empty_and_whitespace_answers_do_not_panic() {
        let mut pen = test_pen();
        for text in ["", "   \n\n  \r\n "] {
            let layout = layout_answer(&pen, text, 400.0);
            assert_eq!(layout.height, 0.0);
            let end_y = draw_answer(&mut pen, &layout, 20.0, 50.0);
            assert_eq!(end_y, 50.0);
        }
    }

    #[test]
    fn blocks_layout_and_draw_advance_exact_height() {
        let mut pen = test_pen();
        let md = "\
Intro paragraph.

## Subheading
- First bullet
- Second bullet

> Callout line 1
> Callout line 2

| Col A | Col B |
| :---: | --- |
| Val 1 | Val 2 |";
        let layout = layout_answer(&pen, md, 480.0);
        // Intro (24) + gap(8+4=12) + Subheading(22) + gap(4) + Bullet1(24) + gap(4) + Bullet2(24)
        // + gap(8) + Callout(2*22+16=60) + gap(8) + Table(2*(20+12)=64) = 254
        assert_eq!(layout.height, 254.0);
        let end_y = draw_answer(&mut pen, &layout, 16.0, 100.0);
        assert_eq!(end_y, 354.0);
    }

    #[test]
    fn table_widths_sum_to_room_and_fallback_on_malformed() {
        let mut pen = test_pen();
        // Normal wide table exceeding room -> proportional clamping, sum == room
        let wide_md = "| ID | VeryLongColumnHeaderName | AnotherVeryLongColumnWithLotsOfText |\n| --- | --- | --- |\n| 1 | short | some longer body text that wraps across lines |";
        for room in [480.0, 220.0, 80.0] {
            let layout = layout_answer(&pen, wide_md, room);
            let Some(AnswerBlock::Table(t)) = layout.blocks.first() else { panic!("expected table") };
            let sum: f32 = t.col_w.iter().sum();
            assert!((sum - room).abs() < 1e-3, "sum {sum} != room {room}");
            let end_y = draw_answer(&mut pen, &layout, 0.0, 0.0);
            assert!((end_y - layout.height).abs() < 1e-3);
        }

        // Ragged rows padded/truncated to header ncols
        let ragged_md = "| A | B |\n| - | - |\n| only_one |\n| 1 | 2 | 3 |";
        let ragged = layout_answer(&pen, ragged_md, 300.0);
        let Some(AnswerBlock::Table(t)) = ragged.blocks.first() else { panic!("expected table") };
        assert_eq!(t.cells.len(), 3);
        assert!(t.cells.iter().all(|r| r.len() == 2));

        // Malformed (< 2 columns) -> falls back to Paragraph lines
        let single_col = "| only one |\n| --- |\n| row |";
        let fallback = layout_answer(&pen, single_col, 300.0);
        assert_eq!(fallback.blocks.len(), 3);
        assert!(fallback.blocks.iter().all(|b| matches!(b, AnswerBlock::Paragraph { .. })));
    }

    #[test]
    fn header_only_table_omits_square_bottom_cover_fill() {
        let mut pen = test_pen();
        let md = "| Col A | Col B |\n| --- | --- |";
        let layout = layout_answer(&pen, md, 300.0);
        let Some(AnswerBlock::Table(t)) = layout.blocks.first() else { panic!("expected table") };
        assert_eq!(t.row_heights.len(), 1);
        draw_answer(&mut pen, &layout, 10.0, 20.0);
        let square_ground_fills = pen
            .items
            .iter()
            .filter(|it| matches!(it.kind, Kind::Fill { radius, color, .. } if radius == 0.0 && color == GROUND))
            .count();
        assert_eq!(square_ground_fills, 0);
    }

    #[test]
    fn table_cells_emit_matching_clips_within_column_bounds() {
        let mut pen = test_pen();
        let md = "| Col A | Col B |\n| --- | --- |\n| UnbreakableLongTokenValue1234567890 | Short |";
        let layout = layout_answer(&pen, md, 160.0);
        let Some(AnswerBlock::Table(t)) = layout.blocks.first() else { panic!("expected table") };
        let origin_x = 12.0;
        let origin_y = 24.0;
        draw_table(&mut pen, t, origin_x, origin_y);

        let mut push_rects = Vec::new();
        let mut depth = 0_i32;
        for item in &pen.items {
            match item.kind {
                Kind::PushClip { rect, radius } => {
                    assert_eq!(radius, 0.0);
                    depth += 1;
                    assert_eq!(depth, 1);
                    push_rects.push(rect);
                }
                Kind::PopClip => {
                    depth -= 1;
                    assert_eq!(depth, 0);
                }
                _ => {}
            }
        }
        assert_eq!(depth, 0);
        assert_eq!(push_rects.len(), t.row_heights.len() * t.col_w.len());

        let mut idx = 0;
        let mut row_y = origin_y;
        for &rh in &t.row_heights {
            let mut col_x = origin_x;
            for &cw in &t.col_w {
                let clip = push_rects[idx];
                assert!(clip.x >= col_x && clip.right() <= col_x + cw + 1e-4, "clip {clip:?} outside [{col_x}, {}]", col_x + cw);
                assert!(clip.y >= row_y && clip.bottom() <= row_y + rh + 1e-4, "clip {clip:?} outside [{row_y}, {}]", row_y + rh);
                idx += 1;
                col_x += cw;
            }
            row_y += rh;
        }
    }
}
