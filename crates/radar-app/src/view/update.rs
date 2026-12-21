//! The window about a newer release, over whatever page is on show: Argus-style release log before updating and on the
//! first start after an update; then the download; then why it failed.
use super::*;
use crate::changelog::{self, Entry, Kind as LogKind, Mark};
use crate::lang;

const W: f32 = 420.0;
const CARD_W: f32 = 600.0;
const PAD: f32 = 24.0;
/// After a failed update, in 设置 and here: the newest exe over a mirror (`Hit::Manual`).
pub(super) const MANUAL: &str = "从加速站下载新版";

const GREEN_FG: Color = Color::hex(0x1a7f37, 1.0);
const GREEN_BG: Color = Color::hex(0xe6f4ea, 1.0);
const AMBER_FG: Color = Color::hex(0x9a5b00, 1.0);
const AMBER_BG: Color = Color::hex(0xfbf0e0, 1.0);
const BLUE_FG: Color = Color::hex(0x0a64c8, 1.0);
const BLUE_BG: Color = Color::hex(0xe8f0fb, 1.0);
const BLUE_LINE: Color = Color::hex(0x9cc3ee, 1.0);
const RED_BG: Color = Color::hex(0xfbe9ea, 1.0);

const GROUP_ORDER: [LogKind; 4] = [LogKind::Heed, LogKind::New, LogKind::Better, LogKind::Fix];

static OWN_LOG: LazyLock<Vec<Entry>> = LazyLock::new(|| changelog::parse(changelog::OWN));

/// Releases shown in the after-update window: after `prev` up to `running`, or just `running` when `prev` is unknown.
pub(crate) fn news_entries(prev: &str, running: &str) -> Vec<&'static Entry> {
    if prev.is_empty() {
        let ver = running.trim_start_matches('v');
        OWN_LOG.iter().filter(|e| e.version == ver).collect()
    } else {
        changelog::between(&OWN_LOG, prev, running)
    }
}

/// Releases shown in the before-update window, falling back to plain `notes` when `log()` is empty.
pub(crate) fn before_entries(r: &crate::update::Release, running: &str) -> Vec<Entry> {
    let entries = r.log(running);
    if entries.is_empty() && !r.notes.is_empty() { vec![changelog::plain(&r.version, &r.notes)] } else { entries }
}

fn kind_colors(kind: LogKind) -> (Color, Color) {
    match kind {
        LogKind::New => (GREEN_FG, GREEN_BG),
        LogKind::Better => (AMBER_FG, AMBER_BG),
        LogKind::Fix => (BLUE_FG, BLUE_BG),
        LogKind::Heed => (THEM, RED_BG),
    }
}

fn chip_width(pen: &Pen, kind: LogKind, count: usize) -> f32 {
    let name_w = pen.width(kind.name(), (13.0, 600, INK));
    let num_w = pen.wide(&count.to_string(), (13.0, 400, MUTE));
    10.0 + 6.0 + 5.0 + name_w + 6.0 + num_w + 10.0
}

fn draw_chip(pen: &mut Pen, x: f32, y: f32, kind: LogKind, count: usize) -> f32 {
    let (fg, bg) = kind_colors(kind);
    let w = chip_width(pen, kind, count);
    pen.fill(x, y, w, 24.0, 12.0, bg);
    pen.fill(x + 10.0, y + 9.0, 6.0, 6.0, 3.0, fg);
    let base_y = y + base(24.0, 13.0);
    let nx = x + 21.0;
    pen.text(kind.name(), nx, base_y, Align::Left, (13.0, 600, fg));
    let nw = pen.width(kind.name(), (13.0, 600, fg));
    pen.put(&count.to_string(), nx + nw + 6.0, base_y, Align::Left, (13.0, 400, MUTE));
    w
}

/// The lines of a note as drawn: each its pieces and how they are marked.
type Laid = Vec<Vec<(String, Mark)>>;

/// A note laid out: its lines, the lines of each point under it, its picture (number, drawn size) and its height.
struct LaidItem {
    text: Laid,
    subs: Vec<Laid>,
    picture: Option<(u8, f32, f32)>,
    height: f32,
}

struct MeasuredRelease {
    groups: Vec<(LogKind, Vec<LaidItem>)>,
    height: f32,
}

const LINE_H: f32 = 22.0;
/// The points under a note: their text this far right of the note's.
const SUB_IN: f32 = 16.0;

/// A note's pieces: the lead (up to its colon) bold, the marks of `changelog::runs` kept.
fn pieces(s: &str) -> Vec<(&str, Mark)> {
    let (lead, rest) = changelog::split(s);
    changelog::runs(lead).into_iter().map(|(s, m)| (s, if m == Mark::Plain { Mark::Bold } else { m })).chain(changelog::runs(rest)).collect()
}

/// `pieces` in lines of at most `room`, each piece keeping its mark. Measured bold throughout, so a line never runs
/// over for being bolder than measured.
fn lay(pen: &Pen, pieces: &[(&str, Mark)], room: f32) -> Laid {
    lay_by(pieces, room, &|s| pen.wide(s, (15.0, 600, INK)))
}

fn lay_by(pieces: &[(&str, Mark)], room: f32, width: &dyn Fn(&str) -> f32) -> Laid {
    let whole: String = pieces.iter().map(|p| p.0).collect();
    let marks: Vec<Mark> = pieces.iter().flat_map(|&(s, m)| std::iter::repeat_n(m, s.len())).collect();
    let mut at = 0;
    wrap(&whole, room, width)
        .into_iter()
        .map(|line| {
            // `wrap` leaves out the spaces it broke at, one or several: the line is found again past them. Not found
            // (no such text is known), it is drawn as it is, unmarked, rather than cut off a character's edge.
            let Some(skip) = whole[at..].find(line.as_str()).filter(|&s| whole[at..at + s].bytes().all(|b| b == b' ')) else {
                return vec![(line, Mark::Plain)];
            };
            at += skip;
            let end = at + line.len();
            let mut out = Vec::new();
            while at < end {
                let m = marks[at];
                let next = (at..end).find(|&k| marks[k] != m).unwrap_or(end);
                out.push((whole[at..next].to_string(), m));
                at = next;
            }
            out
        })
        .collect()
}

fn ink(mark: Mark, hue: Color) -> Ink {
    match mark {
        Mark::Plain => (15.0, 400, INK),
        Mark::Bold => (15.0, 600, INK),
        Mark::Hue => (15.0, 600, hue),
    }
}

fn draw_laid(pen: &mut Pen, laid: &Laid, hue: Color, tx: f32, mut y: f32) -> f32 {
    for line in laid {
        let mut x = tx;
        for (s, mark) in line {
            pen.put(s, x, y + base(LINE_H, 15.0), Align::Left, ink(*mark, hue));
            x += pen.wide(s, ink(*mark, hue));
        }
        y += LINE_H;
    }
    y
}

fn measure_release(pen: &Pen, entry: &Entry, open: bool, box_w: f32) -> MeasuredRelease {
    if !open {
        return MeasuredRelease { groups: Vec::new(), height: 40.0 };
    }
    let text_w = (box_w - 44.0 - 14.0).max(60.0);
    let lang = crate::lang::now();
    let mut groups = Vec::new();
    let mut h = 40.0;
    for kind in GROUP_ORDER {
        let items: Vec<_> = entry.items.iter().filter(|i| i.kind == kind).collect();
        if items.is_empty() {
            continue;
        }
        if !groups.is_empty() {
            h += 6.0;
        }
        h += 24.0 + 6.0;
        let mut laid = Vec::with_capacity(items.len());
        for item in items {
            let (lead, rest) = item.text(lang);
            let text = lay(pen, &pieces(&format!("{lead}{rest}")), text_w);
            let subs: Vec<Laid> = item.subs(lang).map(|s| lay(pen, &pieces(s), text_w - SUB_IN)).collect();
            // a picture is there once `news::fetch` took it in; till then the note goes without
            let picture = item.img(lang).and_then(|(_, sha)| crate::news::picture(sha)).map(|(i, (pw, ph))| {
                let w = (pw as f32 / crate::news::SHARP).min(text_w);
                (i, w, w * ph as f32 / pw as f32)
            });
            let lines = text.len().max(1) + subs.iter().map(Vec::len).sum::<usize>();
            let height = LINE_H * lines as f32 + 4.0 + picture.map_or(0.0, |p| 6.0 + p.2 + 8.0);
            h += height;
            laid.push(LaidItem { text, subs, picture, height });
        }
        groups.push((kind, laid));
    }
    h += 10.0;
    MeasuredRelease { groups, height: h }
}

fn draw_item(pen: &mut Pen, item: &LaidItem, hue: Color, x: f32, y: f32) {
    let tx = x + 44.0;
    pen.fill(x + 30.0, y + 8.0, 6.0, 6.0, 3.0, hue);
    let mut at = draw_laid(pen, &item.text, hue, tx, y);
    for sub in &item.subs {
        pen.fill(tx + 4.0, at + 9.0, 4.0, 4.0, 2.0, MUTE);
        at = draw_laid(pen, sub, hue, tx + SUB_IN, at);
    }
    if let Some((i, w, h)) = item.picture {
        // the picture brings its own grey ground and rounded card: no border of ours
        pen.item(Kind::Image { image: Picture::News(i), rect: Rect::new(tx, at + 6.0, w, h), opacity: 1.0 });
        pen.next();
    }
}

struct LogDialog<'a> {
    before: bool,
    title: String,
    subtitle: String,
    left_label: &'static str,
    left_value: &'a str,
    left_translate: bool,
    right_label: &'static str,
    right_value: &'a str,
    bytes: u64,
    from_github: bool,
    entries: &'a [Entry],
}

fn modal_fx(v: &View) -> (f32, f32, f32) {
    (
        anim::ease_at(&anim::MODAL_BG, v.fx.modal, anim::MODAL_BG_D),
        anim::ease_at(&anim::MODAL_CARD, v.fx.modal, anim::MODAL_CARD_D),
        anim::ease_at(&anim::PAGE_FADE, v.fx.modal, anim::MODAL_BG_D),
    )
}

fn draw_log_dialog(pen: &mut Pen, v: &View, dlg: LogDialog<'_>) {
    pen.cover();
    pen.section(if dlg.before { "update" } else { "news" });
    let (w, h) = v.size;
    let (bg_a, card_s, card_a) = modal_fx(v);
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45 * bg_a, ..INK });

    let card_w = CARD_W.min((w - 16.0).max(320.0));
    let inner = card_w - 2.0 * PAD;
    let refs: Vec<&Entry> = dlg.entries.iter().collect();
    let total_counts = changelog::counts(&refs);
    let n = dlg.entries.len();
    let mask = if n >= 64 { u64::MAX } else { (1u64 << n).wrapping_sub(1) };
    let all_open = n > 0 && (v.fold & mask) == mask;
    let is_open = |i: usize| i < 64 && (v.fold & (1u64 << i)) != 0;

    let toggle_label = if all_open { "折叠所有" } else { "展开所有" };
    let toggle_w = pen.width(toggle_label, (14.0, 400, INK));
    let chips_room = (inner - toggle_w - 12.0).max(80.0);
    let mut chip_rows = 0usize;
    let mut chip_x = 0.0f32;
    if !total_counts.is_empty() {
        chip_rows = 1;
        for &(kind, count) in &total_counts {
            let cw = chip_width(pen, kind, count);
            if chip_x > 0.0 && chip_x + cw > chips_room {
                chip_rows += 1;
                chip_x = 0.0;
            }
            chip_x += cw + 8.0;
        }
    }
    let chips_h = if chip_rows == 0 {
        24.0
    } else {
        chip_rows as f32 * 24.0 + (chip_rows - 1) as f32 * 6.0
    };

    let has_sub = !dlg.subtitle.is_empty();
    let chrome_h = PAD
        + 26.0
        + if has_sub { 2.0 + 18.0 } else { 0.0 }
        + 12.0
        + 64.0
        + 10.0
        + if dlg.before { 20.0 + 8.0 } else { 0.0 }
        + chips_h
        + 10.0
        + 16.0
        + 36.0
        + PAD;
    let max_card_h = (h - 16.0).max(chrome_h);
    let avail_list_h = (max_card_h - chrome_h).max(0.0);

    let mut measured: Vec<MeasuredRelease> = dlg.entries.iter().enumerate().map(|(i, e)| measure_release(pen, e, is_open(i), inner)).collect();
    let row_height = |i: usize, m: &MeasuredRelease| {
        if is_open(i) && v.fx.release_fold.0 == Some(i) {
            let t = anim::ease_at(&anim::DRAWER_OPEN, v.fx.release_fold.1, 0.20);
            40.0 + (m.height - 40.0) * t
        } else {
            m.height
        }
    };
    let mut content_h: f32 = measured.iter().enumerate().map(|(i, m)| row_height(i, m)).sum();
    if content_h - avail_list_h >= 0.5 && avail_list_h > 0.0 {
        measured = dlg.entries.iter().enumerate().map(|(i, e)| measure_release(pen, e, is_open(i), inner - BAR)).collect();
        content_h = measured.iter().enumerate().map(|(i, m)| row_height(i, m)).sum();
    }
    let list_h = if dlg.entries.is_empty() { 0.0 } else { content_h.min(avail_list_h) };
    let card_h = chrome_h + list_h;
    let (left, top) = (((w - card_w) / 2.0).max(8.0), ((h - card_h) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + card_w - PAD);

    pen.with_group(0.0, 10.0 * (1.0 - card_s), 0.96 + 0.04 * card_s, (left + card_w / 2.0, top + card_h / 2.0), card_a, |pen| {
    pen.fill(left, top, card_w, card_h, 12.0, WHITE);

    let mut at = top + PAD;
    pen.cut(&dlg.title, x, at + base(26.0, 20.0), inner, Align::Left, (20.0, 600, INK));
    at += 26.0;
    if has_sub {
        at += 2.0;
        pen.put(&dlg.subtitle, x, at + base(18.0, 14.0), Align::Left, (14.0, 400, MUTE));
        at += 18.0;
    }
    at += 12.0;

    // Two version cards side by side, 36px gap with centered → arrow
    let ver_w = (inner - 36.0) / 2.0;
    let l_rect = Rect::new(x, at, ver_w, 64.0);
    pen.fill(l_rect.x, l_rect.y, l_rect.w, l_rect.h, 8.0, WHITE);
    pen.item(Kind::Border { rect: l_rect, radius: 8.0, color: LINE, width: 1.0 });
    pen.next();
    pen.text(dlg.left_label, l_rect.x + 14.0, l_rect.y + 10.0 + base(18.0, 13.0), Align::Left, (13.0, 400, MUTE));
    if dlg.left_translate {
        pen.ell(dlg.left_value, l_rect.x + 14.0, l_rect.y + 30.0 + base(26.0, 20.0), ver_w - 28.0, Align::Left, (20.0, 600, INK));
    } else {
        pen.cut(dlg.left_value, l_rect.x + 14.0, l_rect.y + 30.0 + base(26.0, 20.0), ver_w - 28.0, Align::Left, (20.0, 600, INK));
    }

    pen.put("→", x + ver_w + 18.0, at + base(64.0, 16.0), Align::Center, (16.0, 400, MUTE));

    let r_rect = Rect::new(x + ver_w + 36.0, at, ver_w, 64.0);
    pen.fill(r_rect.x, r_rect.y, r_rect.w, r_rect.h, 8.0, BLUE_BG);
    pen.item(Kind::Border { rect: r_rect, radius: 8.0, color: BLUE_LINE, width: 1.0 });
    pen.next();
    pen.text(dlg.right_label, r_rect.x + 14.0, r_rect.y + 10.0 + base(18.0, 13.0), Align::Left, (13.0, 400, MUTE));
    pen.cut(dlg.right_value, r_rect.x + 14.0, r_rect.y + 30.0 + base(26.0, 20.0), ver_w - 28.0, Align::Left, (20.0, 600, BLUE_FG));
    at += 64.0 + 10.0;

    // Meta row (before only)
    if dlg.before {
        let mb = format!("{:.1}", dlg.bytes as f64 / 1e6);
        let dl = lang::fmt("下载 {} MB", &[&mb]);
        let base_y = at + base(20.0, 14.0);
        let mut mx = x;
        pen.put(&dl, mx, base_y, Align::Left, (14.0, 400, MUTE));
        mx += pen.wide(&dl, (14.0, 400, MUTE)) + 16.0;
        pen.item(Kind::Icon { icon: Icon::Tick, rect: Rect::new(mx, at + 3.0, 14.0, 14.0), color: GREEN_FG, rotation: 0.0 });
        pen.next();
        mx += 18.0;
        pen.text("发布签名有效", mx, base_y, Align::Left, (14.0, 400, GREEN_FG));
        mx += pen.width("发布签名有效", (14.0, 400, GREEN_FG)) + 16.0;
        let src = if dlg.from_github { "优先 GitHub" } else { "优先加速站" };
        pen.text(src, mx, base_y, Align::Left, (14.0, 400, MUTE));
        at += 20.0 + 8.0;
    }

    // Kind chips row + Expand/Collapse toggle on the right
    if !total_counts.is_empty() {
        let mut cx = x;
        let mut cy = at;
        for &(kind, count) in &total_counts {
            let cw = chip_width(pen, kind, count);
            if cx > x && cx + cw > x + chips_room {
                cx = x;
                cy += 30.0;
            }
            draw_chip(pen, cx, cy, kind, count);
            cx += cw + 8.0;
        }
    }
    if n > 0 {
        let toggle_ink = (14.0, 400, if v.hover == Some(Hit::FoldAll) { INK } else { MUTE });
        pen.text(toggle_label, right, at + base(24.0, 14.0), Align::Right, toggle_ink);
        pen.hit(Rect::new(right - toggle_w - 6.0, at, toggle_w + 12.0, 24.0), Hit::FoldAll);
    }
    at += chips_h + 10.0;

    // Release list box
    let area = Rect::new(x, at, inner, list_h);
    let mut scroll = v.log;
    pen.log = if list_h > 0.0 { Bar::new(area, content_h, &mut scroll) } else { None };
    if list_h > 0.0 {
        let whole = pen.clip;
        pen.item(Kind::PushClip { rect: area, radius: 8.0 });
        pen.clip = parts::within(area, whole);
        let box_right = if pen.log.is_some() { x + inner - BAR } else { x + inner };
        let mut cur_y = area.y - scroll.offset();
        for (i, (entry, m)) in dlg.entries.iter().zip(&measured).enumerate() {
            let open = is_open(i);
            let rh = row_height(i, m);
            let visible = cur_y + rh >= area.y && cur_y <= area.bottom();
            if visible {
                if i > 0 {
                    pen.hairline(x, cur_y, inner);
                }
                let hdr = Rect::new(x, cur_y, box_right - x, 40.0);
                if v.hover == Some(Hit::Release(i)) {
                    pen.fill(hdr.x, hdr.y, hdr.w, hdr.h, 0.0, HOVER);
                }
                pen.hit(hdr, Hit::Release(i));
                pen.item(Kind::Icon {
                    icon: Icon::Chevron,
                    rect: Rect::new(x + 12.0, cur_y + 12.0, 16.0, 16.0),
                    color: MUTE,
                    rotation: if open { 90.0 } else { 0.0 },
                });
                pen.next();

                let hdr_base = cur_y + base(40.0, 15.0);
                let ver_text = format!("v{}", entry.version.trim_start_matches('v'));
                let mut hx = x + 34.0;
                pen.put(&ver_text, hx, hdr_base, Align::Left, (15.0, 600, INK));
                hx += pen.wide(&ver_text, (15.0, 600, INK)) + 8.0;

                if dlg.before && i == 0 {
                    let badge_ink = (12.0, 600, BLUE_FG);
                    let bw = pen.width("新版本", badge_ink) + 12.0;
                    pen.fill(hx, cur_y + 10.0, bw, 20.0, 4.0, BLUE_BG);
                    pen.text("新版本", hx + bw / 2.0, cur_y + 10.0 + base(20.0, 12.0), Align::Center, badge_ink);
                    hx += bw + 8.0;
                }

                let count_text = lang::fmt("{} 项更改", &[&entry.items.len().to_string()]);
                let count_w = pen.wide(&count_text, (14.0, 400, MUTE));
                pen.put(&count_text, box_right - 14.0, hdr_base, Align::Right, (14.0, 400, MUTE));

                if !entry.date.is_empty() {
                    let date_room = (box_right - 14.0 - count_w - 8.0 - hx).max(0.0);
                    if date_room > 20.0 {
                        pen.cut(&entry.date, hx, hdr_base, date_room, Align::Left, (14.0, 400, MUTE));
                    }
                }
            }
            let mut body_y = cur_y + 40.0;
            if open && visible {
                let fold_t = if v.fx.release_fold.0 == Some(i) {
                    anim::ease_at(&anim::DRAWER_OPEN, v.fx.release_fold.1, 0.20)
                } else {
                    1.0
                };
                let body_clip = Rect::new(x, body_y, inner, (rh - 40.0).max(0.0));
                let mut draw_body = |pen: &mut Pen| {
                    for (gi, (kind, items)) in m.groups.iter().enumerate() {
                        if gi > 0 {
                            body_y += 6.0;
                        }
                        draw_chip(pen, x + 28.0, body_y, *kind, items.len());
                        body_y += 24.0 + 6.0;
                        let (fg, _) = kind_colors(*kind);
                        for item in items {
                            draw_item(pen, item, fg, x, body_y);
                            body_y += item.height;
                        }
                    }
                };
                if fold_t >= 0.999 {
                    draw_body(pen);
                } else {
                    let prev_clip = pen.clip;
                    pen.item(Kind::PushClip { rect: body_clip, radius: 0.0 });
                    pen.clip = parts::within(body_clip, prev_clip);
                    pen.with_group(0.0, 5.0 * (1.0 - fold_t), 1.0, (0.0, 0.0), fold_t, |pen| {
                        draw_body(pen);
                    });
                    pen.item(Kind::PopClip);
                    pen.clip = prev_clip;
                }
            }
            cur_y += rh;
        }
        pen.item(Kind::PopClip);
        pen.clip = whole;
        pen.item(Kind::Border { rect: area, radius: 8.0, color: LINE, width: 1.0 });
        pen.next();
        if let Some(bar) = pen.log {
            pen.bar(&bar, &scroll, Hit::LogBar, parts::THUMB);
        }
    }

    // Footer row
    let footer_y = area.bottom() + 16.0;
    let btn_base = footer_y + 7.0 + base(22.0, 15.0);
    let link_ink = (15.0, 400, LINK);
    let link_w = pen.width("在 GitHub 上查看", link_ink);
    pen.text("在 GitHub 上查看", x, btn_base, Align::Left, link_ink);
    if v.hover == Some(Hit::Releases) {
        pen.fill(x, btn_base + 2.0, link_w, 1.0, 0.0, LINK);
    }
    pen.hit(Rect::new(x - 4.0, footer_y, link_w + 8.0, 36.0), Hit::Releases);

    let (main, hit) = if dlg.before { ("重启并更新", Hit::UpdateNow) } else { ("知道了", Hit::Seen) };
    let ink = (15.0, 600, WHITE);
    let wide = pen.width(main, ink) + 36.0;
    let rect = Rect::new(right - wide, footer_y, wide, 36.0);
    pen.item(Kind::Fill { rect, radius: 6.0, color: if v.hover == Some(hit) { EVEN } else { INK } });
    pen.next();
    pen.text(main, right - wide / 2.0, btn_base, Align::Center, ink);
    pen.hit(rect, hit);

    if dlg.before {
        let ink = choice(15.0, false, v.hover == Some(Hit::UpdateLater));
        let lw = pen.width("稍后", ink);
        pen.text("稍后", rect.x - 20.0, btn_base, Align::Right, ink);
        pen.hit(Rect::new(rect.x - 20.0 - lw - 8.0, footer_y, lw + 16.0, 36.0), Hit::UpdateLater);
    }
    });
}

pub(super) fn window(pen: &mut Pen, d: &Lists, v: &View) {
    let (Some(r), Update::Asking | Update::Loading(_) | Update::Broken(_) | Update::Waiting(true)) = (d.release, v.update) else { return };
    if v.update == Update::Asking {
        let running = d.running.unwrap_or(crate::update::running());
        let entries = before_entries(r, running);
        let top_date = entries.first().map_or("", |e| e.date.as_str());
        let subtitle = if top_date.is_empty() { String::new() } else { lang::fmt("{} 发布", &[top_date]) };
        let new_ver = r.version.trim_start_matches('v');
        let running_ver = running.trim_start_matches('v');
        draw_log_dialog(
            pen,
            v,
            LogDialog {
                before: true,
                title: lang::fmt("海猴通鉴 v{} 已准备就绪", &[new_ver]),
                subtitle,
                left_label: "当前版本",
                left_value: running_ver,
                left_translate: false,
                right_label: "新版本",
                right_value: new_ver,
                bytes: r.bytes(),
                from_github: d.from_github,
                entries: &entries,
            },
        );
        return;
    }
    pen.cover();
    pen.section("update");
    let (w, h) = v.size;
    let (bg_a, card_s, card_a) = modal_fx(v);
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45 * bg_a, ..INK });
    let body = match v.update {
        Update::Loading(_) => 40.0,
        _ => 48.0,
    };
    let buttons = if matches!(v.update, Update::Loading(_)) { 0.0 } else { 20.0 + 36.0 };
    let height = PAD + 30.0 + 12.0 + body + buttons + PAD;
    let (left, top) = ((w - W) / 2.0, ((h - height) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + W - PAD);
    pen.with_group(0.0, 10.0 * (1.0 - card_s), 0.96 + 0.04 * card_s, (left + W / 2.0, top + height / 2.0), card_a, |pen| {
    pen.fill(left, top, W, height, 12.0, WHITE);
    // the new exe is in place and only would not start or waits on a battle: not a failed update, nothing to download again
    let in_place = matches!(v.update, Update::Broken(crate::update::STUCK) | Update::Waiting(_));
    let title = match v.update {
        Update::Loading(_) => format!("正在更新到 v{}", r.version),
        _ if in_place => format!("已更新到 v{}", r.version),
        _ => "更新没成功".into(),
    };
    pen.text(&title, x, top + PAD + base(30.0, 20.0), Align::Left, (20.0, 600, INK));
    pen.text(&format!("当前 v{}", crate::update::running()), right, top + PAD + 4.0 + base(22.0, 14.0), Align::Right, (14.0, 400, MUTE));
    let at = top + PAD + 30.0 + 12.0;
    let line = |i: usize| at + 24.0 * i as f32 + base(24.0, 15.0);
    match v.update {
        Update::Loading(got) => {
            let mb = |bytes: u64| format!("{:.1}", bytes as f64 / 1e6);
            pen.text(&format!("正在下载 {} / {} MB", mb(got), mb(r.bytes())), x, line(0), Align::Left, (15.0, 400, INK));
            pen.fill(x, at + 34.0, right - x, 6.0, 3.0, LINE);
            pen.fill(x, at + 34.0, (right - x) * (got as f32 / r.bytes().max(1) as f32).min(1.0), 6.0, 3.0, INK);
        }
        Update::Broken(why) => {
            pen.text(why, x, line(0), Align::Left, (15.0, 400, INK));
            if !in_place {
                pen.text("旧版照常使用，可以稍后再试", x, line(1), Align::Left, (15.0, 400, MUTE));
            }
        }
        Update::Waiting(_) => {
            pen.text("这局打完后自动重启", x, line(0), Align::Left, (15.0, 400, INK));
        }
        _ => {}
    }
    if buttons == 0.0 {
        return;
    }
    // the answer wanted is the dark one at the right; the other is plain text beside it
    let (row, ink) = (at + body + 20.0, (15.0, 600, WHITE));
    let wide = pen.width("知道了", ink) + 36.0;
    let rect = Rect::new(right - wide, row, wide, 36.0);
    pen.item(Kind::Fill { rect, radius: 6.0, color: if v.hover == Some(Hit::UpdateLater) { EVEN } else { INK } });
    pen.next();
    pen.text("知道了", right - wide / 2.0, row + 7.0 + base(22.0, 15.0), Align::Center, ink);
    pen.hit(rect, Hit::UpdateLater);
    if in_place {
        return;
    }
    let ink = choice(15.0, false, v.hover == Some(Hit::Manual));
    let wide = pen.width(MANUAL, ink);
    pen.text(MANUAL, rect.x - 20.0, row + 7.0 + base(22.0, 15.0), Align::Right, ink);
    pen.hit(Rect::new(rect.x - 20.0 - wide - 8.0, row, wide + 16.0, 36.0), Hit::Manual);
    });
}

/// First start of a newer version: what changed since the previous version, all expanded.
pub(super) fn news(pen: &mut Pen, d: &Lists, v: &View) {
    let Some(prev) = v.news else { return };
    if d.release.is_some() && matches!(v.update, Update::Asking | Update::Loading(_) | Update::Broken(_) | Update::Waiting(true)) {
        return;
    }
    let running = d.running.unwrap_or(crate::update::running());
    let entries: Vec<Entry> = news_entries(prev, running).into_iter().cloned().collect();
    if entries.is_empty() {
        return;
    }
    let top_date = entries.first().map_or("", |e| e.date.as_str());
    let subtitle = if top_date.is_empty() { String::new() } else { lang::fmt("{} 发布", &[top_date]) };
    let running_ver = running.trim_start_matches('v');
    let prev_ver = prev.trim_start_matches('v');
    draw_log_dialog(
        pen,
        v,
        LogDialog {
            before: false,
            title: lang::fmt("海猴通鉴 v{} 的更新内容", &[running_ver]),
            subtitle,
            left_label: "更新前",
            left_value: if prev_ver.is_empty() { "旧版" } else { prev_ver },
            left_translate: prev_ver.is_empty(),
            right_label: "当前版本",
            right_value: running_ver,
            bytes: 0,
            from_github: false,
            entries: &entries,
        },
    );
}

/// Once, at the first start of a version that ticked 个人修正 for those who had it unticked (user, 2026-12-16:
/// "一次性都勾上，在更新通知里标红"): the update window of the old version cannot colour a line, so the new one says it.
/// Likewise once, at the first start of the version that took the lagging friends mod out of every install (user,
/// 2026-12-18: "新版提示一定要加修复了导入黑名单/主播模式导致的游戏卡顿bug…主播模式按钮已关闭，需要的重新打开，用红字").
pub(super) fn told(pen: &mut Pen, v: &View) {
    if !(v.told || v.purged) || v.news.is_some() || matches!(v.update, Update::Asking | Update::Loading(_) | Update::Broken(_) | Update::Waiting(true)) {
        return;
    }
    pen.cover();
    pen.section("told");
    let mut lines: Vec<(&str, Ink)> = Vec::new();
    if v.purged {
        lines.push(("修复了导入黑名单/主播模式导致的游戏卡顿bug", (15.0, 600, THEM)));
        lines.push(("「主播模式」已关闭，需要的请在 设置 里重新打开", (15.0, 400, THEM)));
    }
    if v.told {
        lines.push(("「个人修正」已默认打开", (15.0, 600, THEM)));
        lines.push(("不想要可在 设置 → 高级 里关掉", (15.0, 400, MUTE)));
    }
    let (w, h) = v.size;
    let (bg_a, card_s, card_a) = modal_fx(v);
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45 * bg_a, ..INK });
    let height = PAD + 30.0 + 12.0 + 24.0 * lines.len() as f32 + 20.0 + 36.0 + PAD;
    let (left, top) = ((w - W) / 2.0, ((h - height) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + W - PAD);
    pen.with_group(0.0, 10.0 * (1.0 - card_s), 0.96 + 0.04 * card_s, (left + W / 2.0, top + height / 2.0), card_a, |pen| {
        pen.fill(left, top, W, height, 12.0, WHITE);
        pen.text(&format!("已更新到 v{}", crate::update::running()), x, top + PAD + base(30.0, 20.0), Align::Left, (20.0, 600, INK));
        let at = top + PAD + 30.0 + 12.0;
        for (i, (line, ink)) in lines.iter().enumerate() {
            pen.ell(line, x, at + 24.0 * i as f32 + base(24.0, 15.0), right - x, Align::Left, *ink);
        }
        let (row, ink) = (at + 24.0 * lines.len() as f32 + 20.0, (15.0, 600, WHITE));
        let wide = pen.width("知道了", ink) + 36.0;
        let rect = Rect::new(right - wide, row, wide, 36.0);
        pen.item(Kind::Fill { rect, radius: 6.0, color: if v.hover == Some(Hit::Told) { EVEN } else { INK } });
        pen.next();
        pen.text("知道了", right - wide / 2.0, row + 7.0 + base(22.0, 15.0), Align::Center, ink);
        pen.hit(rect, Hit::Told);
    });
}

/// What the window about the author's server says (user, 2026-12-17: "下次更新后直接弹框告诉用户有这回事"), a paragraph each.
pub(super) const SHARE_SAYS: [&str; 3] = [
    "共享公开战绩。所选模式加密上传可关联账号与来源的对局数据，用于模型研究。详情见设置，不上传录像。",
    "「匿名统计」只记多少人、几点在用，不带名字和账号。",
    "「设置」里随时能改。",
];

/// Once, until it is answered: what goes to the author's server, and the two tick boxes of 设置 that send it, to choose
/// here ("把两个复选框都放在窗口里让用户选"). After the other two windows.
pub(super) fn share(pen: &mut Pen, v: &View) {
    if !v.share_ask || v.told || v.purged || v.news.is_some() || matches!(v.update, Update::Asking | Update::Loading(_) | Update::Broken(_) | Update::Waiting(true)) {
        return;
    }
    struct ShareLayout {
        w: f32,
        pad_x: f32,
        pad_y: f32,
        title_size: f32,
        title_h: f32,
        title_gap: f32,
        body_size: f32,
        line_h: f32,
        para_gap: f32,
        after_body: f32,
        box_h: f32,
        mode_h: f32,
        mode_size: f32,
        btn_gap: f32,
    }
    pen.cover();
    pen.section("share");
    let (w, h) = v.size;
    let (bg_a, card_s, card_a) = modal_fx(v);
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45 * bg_a, ..INK });
    let boxes = [(Toggle::Relay, "收集对局信息帮助进行改进", v.prefs.relay), (Toggle::Stats, "匿名统计", v.prefs.stats)];
    let base_w = (w - 32.0).min(560.0);
    let wide = (w - 32.0).clamp(base_w, 688.0);
    let full = (w - 16.0).clamp(base_w, 704.0);
    let default = ShareLayout {
        w: base_w,
        pad_x: PAD,
        pad_y: PAD,
        title_size: 20.0,
        title_h: 30.0,
        title_gap: 12.0,
        body_size: 15.0,
        line_h: 22.0,
        para_gap: 8.0,
        after_body: 12.0,
        box_h: 40.0,
        mode_h: 40.0,
        mode_size: 15.0,
        btn_gap: 20.0,
    };
    let presets = [
        ShareLayout { ..default },
        ShareLayout { w: wide, ..default },
        ShareLayout {
            w: wide,
            pad_x: 20.0,
            pad_y: 16.0,
            title_size: 18.0,
            title_h: 24.0,
            title_gap: 6.0,
            body_size: 14.0,
            line_h: 19.0,
            para_gap: 4.0,
            after_body: 6.0,
            box_h: 30.0,
            mode_h: 30.0,
            mode_size: 14.0,
            btn_gap: 10.0,
        },
        ShareLayout {
            w: full,
            pad_x: 16.0,
            pad_y: 12.0,
            title_size: 17.0,
            title_h: 22.0,
            title_gap: 4.0,
            body_size: 12.5,
            line_h: 16.0,
            para_gap: 3.0,
            after_body: 4.0,
            box_h: 26.0,
            mode_h: 26.0,
            mode_size: 12.5,
            btn_gap: 8.0,
        },
    ];
    let measure = |l: &ShareLayout| {
        let room = l.w - 2.0 * l.pad_x;
        let say = (l.body_size, 400, INK);
        let paragraphs: Vec<Vec<String>> = SHARE_SAYS.iter().map(|s| wrap(&crate::lang::t(s), room, &|t| pen.wide(t, say))).collect();
        let lines = paragraphs.iter().map(Vec::len).sum::<usize>() as f32;
        let body = l.line_h * lines + l.para_gap * (paragraphs.len() - 1) as f32;
        let strips = settings::mode_strips(pen, l.mode_size, room - 32.0);
        let height = l.pad_y + l.title_h + l.title_gap + body + l.after_body + l.box_h * boxes.len() as f32 + l.mode_h * strips as f32 + l.btn_gap + 36.0 + l.pad_y;
        (room, paragraphs, strips, height)
    };
    let mut picked = None;
    for l in &presets {
        let m = measure(l);
        if m.3 + 16.0 <= h {
            picked = Some((l, m));
            break;
        }
    }
    let (l, (room, paragraphs, strips, height)) = picked.unwrap_or_else(|| {
        let l = presets.last().unwrap();
        (l, measure(l))
    });
    let (left, top) = ((w - l.w) / 2.0, ((h - height) / 2.0).max(0.0));
    let (x, right) = (left + l.pad_x, left + l.w - l.pad_x);
    pen.with_group(0.0, 10.0 * (1.0 - card_s), 0.96 + 0.04 * card_s, (left + l.w / 2.0, top + height / 2.0), card_a, |pen| {
        pen.fill(left, top, l.w, height, 12.0, WHITE);
        pen.text("对局数据上传", x, top + l.pad_y + base(l.title_h, l.title_size), Align::Left, (l.title_size, 600, INK));
        let mut at = top + l.pad_y + l.title_h + l.title_gap;
        for (i, lines) in paragraphs.iter().enumerate() {
            let ink = if i == 0 { (l.body_size, 400, INK) } else { (l.body_size, 400, MUTE) };
            for line in lines {
                pen.put(line, x, at + base(l.line_h, l.body_size), Align::Left, ink);
                at += l.line_h;
            }
            if i + 1 < paragraphs.len() {
                at += l.para_gap;
            }
        }
        at += l.after_body;
        for (which, text, on) in boxes {
            let rect = Rect::new(x - 8.0, at, right - x + 16.0, l.box_h);
            pen.hit(rect, Hit::Toggle(which));
            pen.check(Rect::new(x, at + (l.box_h - 20.0) / 2.0, 20.0, 20.0), 2.0, on);
            pen.ell(text, x + 32.0, at + base(l.box_h, l.body_size), right - x - 32.0, Align::Left, choice(l.body_size, false, v.hover == Some(Hit::Toggle(which))));
            at += l.box_h;
            if which == Toggle::Relay {
                settings::modes(pen, x + 32.0, at, l.mode_size, room - 32.0, l.mode_h, v);
                at += l.mode_h * strips as f32;
            }
        }
        let (row, ink) = (at + l.btn_gap, (15.0, 600, WHITE));
        let wide = pen.width("确定", ink) + 48.0;
        let rect = Rect::new(right - wide, row, wide, 36.0);
        pen.item(Kind::Fill { rect, radius: 6.0, color: if v.hover == Some(Hit::Shared) { EVEN } else { INK } });
        pen.next();
        pen.text("确定", right - wide / 2.0, row + 7.0 + base(22.0, 15.0), Align::Center, ink);
        pen.hit(rect, Hit::Shared);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Gemini review 2026-12-18: runs of spaces where lines break put the cut off a character's edge (a panic); each
    /// line now keeps its own text and marks, whatever spaces `wrap` left out.
    #[test]
    fn spaces_at_the_breaks_never_cut_a_character() {
        let width = |s: &str| s.chars().count() as f32;
        for spaces in 1..12 {
            let text = format!("1234567{}中文==红==**粗**", " ".repeat(spaces));
            let runs = changelog::runs(&text);
            for room in 3..12 {
                let laid = lay_by(&runs, room as f32, &width);
                let drawn: String = laid.iter().flatten().map(|p| p.0.as_str()).collect();
                assert_eq!(drawn.replace(' ', ""), "1234567中文红粗", "{spaces} {room}");
                assert!(laid.iter().flatten().any(|p| p.0.contains('红') && p.1 == Mark::Hue), "{spaces} {room}");
            }
        }
    }
}
