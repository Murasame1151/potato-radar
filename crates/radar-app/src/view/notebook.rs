//! of everyone noted, with 导入好友分组.
use super::*;
use radar_core::notes::{Line, Notes, QUICK};

/// 小本本's colour: its chips ticked, and the sticker.
pub(super) const NOTE: Color = Color::hex(0x0e7c86, 1.0);
const CHIP_INK: (f32, u16) = (13.0, 600);
/// The ＋记一条 box, and a line.
const BOX: f32 = 28.0;
const LINE_H: f32 = 26.0;
/// Lines shown before 展开全部.
const SHOWN: usize = 5;
/// A row of the page's list, a section header, and how many appear under 最近.
const ROW: f32 = 56.0;
const ROW_SHORT: f32 = 36.0;
const HEADER: f32 = 44.0;
pub(crate) const RECENT: usize = 10;

/// A tag as drawn: the quick ones are the program's words and go into the window's language, the user's stay his.
pub(super) fn tag_text(tag: &str) -> String {
    if QUICK.contains(&tag) { crate::lang::t(tag).into_owned() } else { tag.to_string() }
}

/// `12-17 · 蜜蜂 · 衣阿华`: when a line was written, and in which battle, as far as known.
pub(super) fn meta(pen: &Pen, l: &Line) -> String {
    let day = crate::recent::local_date(l.at);
    let map = (!l.map.is_empty()).then(|| crate::battle::map_name(&l.map, pen.maps));
    let ship = (!l.ship_name.is_empty()).then(|| crate::battle::local_ship_name_for(&l.ship, pen.zh, l.lesta).unwrap_or(&l.ship_name).to_string());
    [Some(day[5..].to_string()), map, ship].into_iter().flatten().collect::<Vec<_>>().join(" · ")
}

/// Where the tags to tick go, flowing over `width` from (0, 0), the chip that makes one last; and how high they are.
fn chips(pen: &Pen, choices: &[&str], width: f32) -> (Vec<Rect>, f32) {
    let (mut x, mut y, mut at) = (0.0, 0.0, Vec::new());
    for text in choices.iter().map(|t| tag_text(t)).chain([crate::lang::t("＋自定义").into_owned()]) {
        let w = pen.wide(&text, (CHIP_INK.0, CHIP_INK.1, INK)) + 16.0;
        if x > 0.0 && x + w > width {
            (x, y) = (0.0, y + 30.0);
        }
        at.push(Rect::new(x, y, w, 24.0));
        x += w + 6.0;
    }
    (at, y + 24.0)
}

/// How many of his lines are on show, and whether there are more than `SHOWN`.
fn shown(notes: &Notes, account: &str, all: bool) -> (usize, bool) {
    let n = notes.get(account).map_or(0, |n| n.lines.len());
    (if all { n } else { n.min(SHOWN) }, n > SHOWN)
}

/// How high `panel` is over `width`.
pub(super) fn panel_height(pen: &Pen, notes: &Notes, account: &str, width: f32, all: bool) -> f32 {
    let (_, high) = chips(pen, &notes.choices(account), width);
    let (lines, more) = shown(notes, account, all);
    let drop = usize::from(notes.get(account).is_some());
    high + 6.0 + BOX + 4.0 + (lines + usize::from(more) + drop) as f32 * LINE_H
}

/// His tags to tick, ＋记一条, then his lines newest first: grey date · map · ship, what was written (a click opens the
/// system's box on it, app/input.rs; blank takes it away), ✕; past five, 展开全部(n). Returns its bottom.
pub(super) fn panel(pen: &mut Pen, v: &View, notes: &Notes, account: &str, x: f32, y: f32, width: f32) -> f32 {
    let note = notes.get(account);
    let choices = notes.choices(account);
    let (at, high) = chips(pen, &choices, width);
    let on = |t: &str| note.is_some_and(|n| n.tags.iter().any(|g| g == t));
    for (i, r) in at.iter().enumerate() {
        let r = Rect::new(x + r.x, y + r.y, r.w, r.h);
        let (hit, text, ticked) = match choices.get(i) {
            Some(t) => (Hit::NoteTag(i), tag_text(t), on(t)),
            None => (Hit::NoteMake, crate::lang::t("＋自定义").into_owned(), false),
        };
        let hover = v.hover == Some(hit);
        let (ground, ink) = match (ticked, hit) {
            (true, _) => (NOTE, WHITE),
            (false, Hit::NoteMake) => (Color { a: if hover { 0.12 } else { 0.06 }, ..INK }, MUTE),
            _ => (Color { a: if hover { 0.18 } else { 0.08 }, ..NOTE }, NOTE),
        };
        pen.fill(r.x, r.y, r.w, r.h, 4.0, ground);
        pen.put(&text, r.x + r.w / 2.0, r.y + base(24.0, CHIP_INK.0), Align::Center, (CHIP_INK.0, CHIP_INK.1, ink));
        pen.hit(r, hit);
    }
    let add = Rect::new(x, y + high + 6.0, width, BOX - 2.0);
    pen.fill(add.x, add.y, add.w, add.h, 4.0, if v.hover == Some(Hit::NoteAdd) { WHITE } else { Color { a: 0.7, ..WHITE } });
    pen.ell("＋记一条：回车保存，Esc 取消", add.x + 8.0, add.y + base(add.h, 14.0), add.w - 16.0, Align::Left, (14.0, 400, MUTE));
    pen.hit(add, Hit::NoteAdd);
    let mut y = add.y + BOX + 4.0;
    let (count, more) = shown(notes, account, v.note_all);
    for (i, l) in note.into_iter().flat_map(|n| &n.lines).take(count).enumerate() {
        let row = Rect::new(x, y, width, LINE_H);
        let (edit, del) = (Hit::NoteEdit(i), Hit::NoteDel(i));
        if v.hover == Some(edit) {
            pen.fill(row.x, row.y + 1.0, row.w - 24.0, row.h - 2.0, 4.0, Color { a: 0.7, ..WHITE });
        }
        let baseline = row.y + base(LINE_H, 14.0);
        let said = meta(pen, l);
        let grey = (12.0, 400, MUTE);
        let w = pen.cut(&said, row.x + 8.0, baseline, (row.w * 0.4).min(220.0), Align::Left, grey);
        let from = row.x + 8.0 + w + 10.0;
        pen.cut(&l.text, from, baseline, row.right() - 28.0 - from, Align::Left, (14.0, 400, INK));
        pen.hit(Rect::new(row.x, row.y, row.w - 24.0, row.h), edit);
        let cross = Rect::new(row.right() - 22.0, row.y + 3.0, 20.0, 20.0);
        pen.put("✕", cross.x + 10.0, cross.y + base(20.0, 12.0), Align::Center, (12.0, 600, if v.hover == Some(del) { THEM } else { MUTE }));
        pen.hit(cross, del);
        y += LINE_H;
    }
    if more {
        let n = note.map_or(0, |n| n.lines.len());
        let text = if v.note_all { crate::lang::t("收起").into_owned() } else { format!("{}({n})", crate::lang::t("展开全部")) };
        let ink = (13.0, 500, if v.hover == Some(Hit::NoteAll) { INK } else { LINK });
        let w = pen.wide(&text, ink);
        pen.put(&text, x + 8.0, y + base(LINE_H, 13.0), Align::Left, ink);
        pen.hit(Rect::new(x + 4.0, y, w + 8.0, LINE_H), Hit::NoteAll);
        y += LINE_H;
    }
    if note.is_some() {
        let ink = (13.0, 500, if v.hover == Some(Hit::BookDropPerson) { THEM } else { MUTE });
        let w = pen.width("从小本本删除", ink);
        pen.text("从小本本删除", x + 8.0, y + base(LINE_H, 13.0), Align::Left, ink);
        pen.hit(Rect::new(x + 4.0, y, w + 8.0, LINE_H), Hit::BookDropPerson);
        y += LINE_H;
    }
    y
}

/// Candidate target tags for a WatchList import category: the original label first, then `notes.offered()`,
/// then the current custom target if different. Built-in `QUICK` tags keep their canonical key.
pub(crate) fn target_choices<'a>(notes: &'a Notes, orig: &'a str, current: &'a str) -> Vec<&'a str> {
    let mut all: Vec<&str> = Vec::new();
    let mut push = |t: &'a str| {
        if !t.is_empty() && !all.contains(&t) {
            all.push(t);
        }
    };
    push(orig);
    for t in notes.offered() {
        push(t);
    }
    push(current);
    all
}

/// The groups read from the game (or ApeRadar WatchList), each with how many are in it, to tick; then 导入选中的.
/// When `d.found_targets` is populated (WatchList import), each category row also lets the user pick which tag to
/// import it as (including existing `QUICK` / custom tags or a new custom tag). Returns its bottom.
fn picker(pen: &mut Pen, d: &Lists, v: &View, notes: &Notes, left: f32, y: f32, width: f32) -> f32 {
    if !d.found_targets.is_empty() {
        return watchlist_picker(pen, d, v, notes, left, y, width);
    }
    let (x0, room) = (left + 16.0, width - 32.0);
    let ink = (CHIP_INK.0, CHIP_INK.1, INK);
    let labels: Vec<String> = d.found.iter().take(32).map(|g| format!("{} {}", g.tag, g.people.len())).collect();
    let (mut rects, mut x, mut row) = (Vec::new(), 0.0, 0.0);
    for l in &labels {
        let w = pen.wide(l, ink) + 16.0;
        if x > 0.0 && x + w > room {
            (x, row) = (0.0, row + 30.0);
        }
        rects.push(Rect::new(x0 + x, row, w, 24.0));
        x += w + 6.0;
    }
    let chips_at = y + 12.0 + 20.0 + 8.0;
    let button = chips_at + row + 24.0 + 12.0;
    let high = button + 32.0 + 12.0 - y;
    pen.fill(left, y, width, high, 8.0, WHITE);
    pen.text("选要导入的分组，再点「导入选中的」", x0, y + 12.0 + base(20.0, 14.0), Align::Left, (14.0, 400, MUTE));
    for (i, (r, l)) in rects.iter().zip(&labels).enumerate() {
        let r = Rect::new(r.x, chips_at + r.y, r.w, r.h);
        let (hit, ticked) = (Hit::Group(i), v.pick & (1 << i) != 0);
        let a = if v.hover == Some(hit) { 0.18 } else { 0.08 };
        let (ground, color) = if ticked { (NOTE, WHITE) } else { (Color { a, ..NOTE }, NOTE) };
        pen.fill(r.x, r.y, r.w, r.h, 4.0, ground);
        pen.put(l, r.x + r.w / 2.0, r.y + base(24.0, CHIP_INK.0), Align::Center, (CHIP_INK.0, CHIP_INK.1, color));
        pen.hit(r, hit);
    }
    let text = (14.0, 600, WHITE);
    let tw = pen.width("导入选中的", text) + 32.0;
    let r = Rect::new(left + width - 16.0 - tw, button, tw, 32.0);
    let ground = if v.pick == 0 { Color { a: 0.3, ..INK } } else if v.hover == Some(Hit::Take) { EVEN } else { NOTE };
    pen.fill(r.x, r.y, r.w, r.h, 6.0, ground);
    pen.text("导入选中的", r.x + r.w / 2.0, r.y + base(32.0, 14.0), Align::Center, text);
    pen.hit(r, Hit::Take);
    y + high
}

/// WatchList group picker: one row per category with toggle chip on the left and clickable target-tag selector on the right.
fn watchlist_picker(pen: &mut Pen, d: &Lists, v: &View, notes: &Notes, left: f32, y: f32, width: f32) -> f32 {
    let (x0, room) = (left + 16.0, width - 32.0);
    let count = d.found.len().min(32);
    // Measure total height first so we can draw the white card background before its contents.
    let mut row_drawer_h = Vec::with_capacity(count);
    let mut content_h = 12.0 + 20.0 + 10.0;
    for i in 0..count {
        content_h += 30.0;
        let dh = if v.map_open == Some(i) {
            let cur = d.found_targets.get(i).map(String::as_str).unwrap_or(d.found[i].tag.as_str());
            let list = target_choices(notes, &d.found[i].tag, cur);
            let (_, ch) = chips(pen, &list, (room - 24.0).max(80.0));
            ch + 18.0
        } else {
            0.0
        };
        row_drawer_h.push(dh);
        content_h += dh;
    }
    let button = y + content_h + 6.0;
    let high = button + 32.0 + 12.0 - y;
    pen.fill(left, y, width, high, 8.0, WHITE);
    pen.text("选要导入的分组，点右侧标签可改导入后的标签", x0, y + 12.0 + base(20.0, 14.0), Align::Left, (14.0, 400, MUTE));

    let mut cur_y = y + 12.0 + 20.0 + 10.0;
    let chip_ink = (CHIP_INK.0, CHIP_INK.1, INK);
    let arrow_w = pen.wide("→", (13.0, 400, MUTE));
    for (i, g) in d.found.iter().take(count).enumerate() {
        let label = format!("{} {}", g.tag, g.people.len());
        let lw = pen.wide(&label, chip_ink) + 16.0;
        let gr = Rect::new(x0, cur_y, lw, 24.0);
        let (ghit, ticked) = (Hit::Group(i), v.pick & (1 << i) != 0);
        let ga = if v.hover == Some(ghit) { 0.18 } else { 0.08 };
        let (gground, gcolor) = if ticked { (NOTE, WHITE) } else { (Color { a: ga, ..NOTE }, NOTE) };
        pen.fill(gr.x, gr.y, gr.w, gr.h, 4.0, gground);
        pen.put(&label, gr.x + gr.w / 2.0, gr.y + base(24.0, CHIP_INK.0), Align::Center, (CHIP_INK.0, CHIP_INK.1, gcolor));
        pen.hit(gr, ghit);

        let arrow_x = gr.right() + 10.0;
        pen.put("→", arrow_x, cur_y + base(24.0, 13.0), Align::Left, (13.0, 400, MUTE));

        let target = d.found_targets.get(i).map(String::as_str).unwrap_or(g.tag.as_str());
        let open = v.map_open == Some(i);
        let remapped = target != g.tag;
        let tlabel = format!("{} {}", tag_text(target), if open { "▴" } else { "▾" });
        let tw = pen.wide(&tlabel, chip_ink) + 16.0;
        let tx = arrow_x + arrow_w + 10.0;
        let tr = Rect::new(tx, cur_y, tw.min((left + width - 16.0 - tx).max(40.0)), 24.0);
        let mhit = Hit::MapTag(i);
        let mhover = v.hover == Some(mhit);
        let (tground, tcolor) = if open || remapped {
            (Color { a: if mhover { 0.22 } else { 0.12 }, ..NOTE }, NOTE)
        } else {
            (Color { a: if mhover { 0.12 } else { 0.06 }, ..INK }, INK)
        };
        pen.fill(tr.x, tr.y, tr.w, tr.h, 4.0, tground);
        pen.put(&tlabel, tr.x + tr.w / 2.0, tr.y + base(24.0, CHIP_INK.0), Align::Center, (CHIP_INK.0, CHIP_INK.1, tcolor));
        pen.hit(tr, mhit);

        cur_y += 30.0;
        if open {
            let dh = row_drawer_h[i];
            let box_x = x0 + 8.0;
            let box_w = (room - 8.0).max(96.0);
            pen.fill(box_x, cur_y, box_w, dh - 6.0, 6.0, HOVER);
            let list = target_choices(notes, &g.tag, target);
            let (at, _) = chips(pen, &list, (room - 24.0).max(80.0));
            for (j, r) in at.iter().enumerate() {
                let r = Rect::new(box_x + 8.0 + r.x, cur_y + 6.0 + r.y, r.w, r.h);
                let (hit, text, selected) = match list.get(j) {
                    Some(t) => (Hit::PickTarget(i, j), tag_text(t), *t == target),
                    None => (Hit::PickTargetCustom(i), crate::lang::t("＋自定义").into_owned(), false),
                };
                let hover = v.hover == Some(hit);
                let (ground, ink) = match (selected, hit) {
                    (true, _) => (NOTE, WHITE),
                    (false, Hit::PickTargetCustom(_)) => (Color { a: if hover { 0.12 } else { 0.06 }, ..INK }, MUTE),
                    _ => (Color { a: if hover { 0.18 } else { 0.08 }, ..NOTE }, NOTE),
                };
                pen.fill(r.x, r.y, r.w, r.h, 4.0, ground);
                pen.put(&text, r.x + r.w / 2.0, r.y + base(24.0, CHIP_INK.0), Align::Center, (CHIP_INK.0, CHIP_INK.1, ink));
                pen.hit(r, hit);
            }
            cur_y += dh;
        }
    }

    let text = (14.0, 600, WHITE);
    let tw = pen.width("导入选中的", text) + 32.0;
    let r = Rect::new(left + width - 16.0 - tw, button, tw, 32.0);
    let ground = if v.pick == 0 { Color { a: 0.3, ..INK } } else if v.hover == Some(Hit::Take) { EVEN } else { NOTE };
    pen.fill(r.x, r.y, r.w, r.h, 6.0, ground);
    pen.text("导入选中的", r.x + r.w / 2.0, r.y + base(32.0, 14.0), Align::Center, text);
    pen.hit(r, Hit::Take);
    y + high
}

pub(super) const MOD_WARNS: [&str; 2] = ["装好后要重启游戏，否则插件不会加载。", "插件每次开游戏、进港后只读一次名单，之后不再读：游戏里改了好友或分组，重启游戏后才算。"];

/// What the shared confirm window says (already in the window's language): title, body paragraphs, optional red
/// warnings, two buttons, and whether to show `d.mod_at`.
fn ask_content(d: &Lists, ask: Ask) -> (String, Vec<String>, Vec<String>, [&'static str; 2], bool) {
    let t = |s: &str| crate::lang::t(s).into_owned();
    match ask {
        Ask::Notes => (
            t("装好友分组插件"),
            vec![
                t("导入好友分组要往游戏里装一个只读的小插件：它只读好友、分组和黑名单，写进它自己的文件夹，不改游戏别的东西。"),
                t("读到名单后插件自动删掉(开着主播模式时留给主播模式用)，下次导入要重新装。"),
            ],
            MOD_WARNS.into_iter().map(t).collect(),
            ["装", "不装"],
            true,
        ),
        Ask::Streamer => (
            t("打开主播模式"),
            vec![
                t("别人的名字从下一局起显示成编号，不用重启游戏。"),
                t("编号规则同步游戏里主播插件「主播福音-屏蔽全场id」的设置(名字前缀，本人、车队、军团改不改名)，每局开局读一次；没装它就按它的默认规则。"),
                t("好友要照常显示真名，得往游戏里装一个只读的小插件：它只读好友，写进它自己的文件夹，不改游戏别的东西。取消勾选会删掉它，小本本要用的除外。"),
            ],
            MOD_WARNS.into_iter().map(t).collect(),
            ["装并打开", "取消"],
            true,
        ),
        Ask::DropTag => {
            let raw = d.drop_tag.unwrap_or("");
            let name = tag_text(raw);
            let (mut lost, mut left) = (0usize, 0usize);
            for n in d.notes.into_iter().flat_map(|ns| ns.people.values()) {
                if n.tags.iter().any(|t| t == raw) {
                    lost += 1;
                    if n.tags.iter().all(|t| t == raw) && n.lines.is_empty() {
                        left += 1;
                    }
                }
            }
            let lost_s = lost.to_string();
            let first = if left > 0 {
                let left_s = left.to_string();
                crate::lang::fmt("{} 人会去掉「{}」标签，其中 {} 人没有别的标签和记录，会从小本本删除。", &[&lost_s, &name, &left_s])
            } else {
                crate::lang::fmt("{} 人会去掉「{}」标签，没人会从小本本删除。", &[&lost_s, &name])
            };
            (
                crate::lang::fmt("删掉「{}」这组", &[&name]),
                vec![first, t("删了没法撤销，只能从之前「导出数据」的备份里恢复。")],
                Vec::new(),
                ["删除", "取消"],
                false,
            )
        }
        Ask::DropPerson(id) => {
            let note = d.notes.and_then(|ns| ns.get(&id.to_string()));
            let name = note.filter(|n| !n.name.is_empty()).map_or_else(|| id.to_string(), |n| n.name.clone());
            let (tags, lines) = note.map_or((0, 0), |n| (n.tags.len(), n.lines.len()));
            let (tags_s, lines_s) = (tags.to_string(), lines.to_string());
            (
                crate::lang::fmt("从小本本删除 {}", &[&name]),
                vec![
                    crate::lang::fmt("会删掉他的全部 {} 个标签和 {} 条记录，把他从小本本删除。", &[&tags_s, &lines_s]),
                    t("删了没法撤销，只能从之前「导出数据」的备份里恢复。"),
                ],
                Vec::new(),
                ["删除", "取消"],
                false,
            )
        }
    }
}

/// The shared confirm window (`View::mod_ask`): mod install asks and 小本本 deletes. Over everything else.
pub(super) fn ask_mod(pen: &mut Pen, d: &Lists, v: &View) {
    let Some(ask) = v.mod_ask else { return };
    let (title, says, warns, [yes, no], show_path) = ask_content(d, ask);
    pen.cover();
    pen.section("mod-ask");
    let (w, h) = v.size;
    let bg_a = anim::ease_at(&anim::MODAL_BG, v.fx.modal, anim::MODAL_BG_D);
    let card_s = anim::ease_at(&anim::MODAL_CARD, v.fx.modal, anim::MODAL_CARD_D);
    let card_a = anim::ease_at(&anim::PAGE_FADE, v.fx.modal, anim::MODAL_BG_D);
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45 * bg_a, ..INK });
    // wider in a wider window: fewer lines
    let wide = (w - 48.0).clamp(520.0, 680.0);
    const PAD: f32 = 24.0;
    let room = wide - 2.0 * PAD;
    let say = (15.0, 400, INK);
    let warn = (15.0, 600, THEM);
    let first: Vec<Vec<String>> = says.iter().map(|s| wrap(s, room, &|t| pen.wide(t, say))).collect();
    let warns: Vec<Vec<String>> = warns.iter().map(|s| wrap(s, room, &|t| pen.wide(t, warn))).collect();
    let lines = first.iter().chain(&warns).map(Vec::len).sum::<usize>();
    let path_h = if show_path { 22.0 } else { 0.0 };
    let height = PAD + 30.0 + 12.0 + 22.0 * lines as f32 + 8.0 * (first.len() + warns.len()) as f32 + path_h + 20.0 + 36.0 + PAD;
    // no taller than the window: in a low one the text is cut above the answers, which stay in sight
    let height = height.min(h - 16.0);
    let (left, top) = ((w - wide) / 2.0, ((h - height) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + wide - PAD);
    let buttons = top + height - PAD - 36.0;
    pen.with_group(0.0, 10.0 * (1.0 - card_s), 0.96 + 0.04 * card_s, (left + wide / 2.0, top + height / 2.0), card_a, |pen| {
        pen.fill(left, top, wide, height, 12.0, WHITE);
        let whole = pen.clip;
        let text = Rect::new(left, top, wide, (buttons - 20.0 - top).max(0.0));
        pen.item(Kind::PushClip { rect: text, radius: 0.0 });
        pen.clip = super::parts::within(text, whole);
        pen.cut(&title, x, top + PAD + base(30.0, 20.0), room, Align::Left, (20.0, 600, INK));
        let mut at = top + PAD + 30.0 + 12.0;
        for (lines, ink) in first.iter().map(|l| (l, say)).chain(warns.iter().map(|l| (l, warn))) {
            for line in lines {
                pen.put(line, x, at + base(22.0, 15.0), Align::Left, ink);
                at += 22.0;
            }
            at += 8.0;
        }
        if show_path {
            pen.ell(d.mod_at, x, at + base(22.0, 13.0), room, Align::Left, (13.0, 400, MUTE));
        }
        pen.item(Kind::PopClip);
        pen.clip = whole;
        let (at, mut end) = (buttons, right);
        for (hit, label, main) in [(Hit::ModYes, yes, true), (Hit::ModNo, no, false)] {
            let ink = (15.0, 600, if main { WHITE } else { INK });
            let wide = pen.width(label, ink) + 48.0;
            let r = Rect::new(end - wide, at, wide, 36.0);
            let hover = v.hover == Some(hit);
            let ground = match (main, hover) {
                (true, false) => INK,
                (true, true) => EVEN,
                (false, false) => Color { a: 0.06, ..INK },
                (false, true) => Color { a: 0.12, ..INK },
            };
            pen.fill(r.x, r.y, r.w, r.h, 6.0, ground);
            pen.text(label, r.x + wide / 2.0, r.y + 7.0 + base(22.0, 15.0), Align::Center, ink);
            pen.hit(r, hit);
            end -= wide + 10.0;
        }
    });
}

/// Foldable section keys on 小本本: each tag anyone has in `Notes::offered()` order (plus any extra tag on someone),
/// then `None` for 未贴标签 if anyone has lines with no tag.
pub(crate) fn section_keys(notes: &Notes) -> Vec<Option<String>> {
    section_keys_from(notes, None)
}

fn section_keys_from(notes: &Notes, sorted: Option<&[(&str, &radar_core::notes::Note)]>) -> Vec<Option<String>> {
    let mut present: std::collections::HashSet<&str> = std::collections::HashSet::new();
    let mut has_untagged = false;
    for n in notes.people.values() {
        if n.tags.is_empty() && !n.lines.is_empty() {
            has_untagged = true;
        }
        for t in &n.tags {
            present.insert(t.as_str());
        }
    }
    let mut out: Vec<Option<String>> = Vec::new();
    let mut seen: std::collections::HashSet<&str> = std::collections::HashSet::new();
    for t in notes.offered() {
        if present.contains(t) && seen.insert(t) {
            out.push(Some(t.to_string()));
        }
    }
    // Keep extra tags in recency order.
    let ordered;
    let people: &[(&str, &radar_core::notes::Note)] = match sorted {
        Some(s) => s,
        None => {
            ordered = notes.recent();
            &ordered
        }
    };
    for (_, n) in people {
        for t in &n.tags {
            if seen.insert(t.as_str()) {
                out.push(Some(t.clone()));
            }
        }
    }
    if has_untagged {
        out.push(None);
    }
    out
}

/// A row of the list: one line for someone with no lines written (a whole imported group of them stays short; user,
/// 2026-12-18), two with his newest line under the name.
fn row_h(n: &radar_core::notes::Note) -> f32 {
    if n.lines.is_empty() { ROW_SHORT } else { ROW }
}

fn rows_height(pen: &Pen, notes: &Notes, note_all: bool, open_id: Option<u64>, people: &[(&str, &radar_core::notes::Note)], width: f32, open_t: f32) -> f32 {
    people
        .iter()
        .filter(|(a, _)| a.parse::<u64>().is_ok())
        .map(|(a, n)| {
            let open = a.parse::<u64>().is_ok_and(|id| open_id == Some(id));
            row_h(n) + if open { (panel_height(pen, notes, a, width - 32.0, note_all) + 12.0) * open_t } else { 0.0 }
        })
        .sum()
}

#[allow(clippy::too_many_arguments)]
fn draw_rows(pen: &mut Pen, v: &View, notes: &Notes, sec: usize, open_id: Option<u64>, people: &[(&str, &radar_core::notes::Note)], left: f32, right: f32, mut y: f32, first_hairline: bool) -> f32 {
    let vis_top = pen.clip.y;
    let vis_bot = pen.clip.bottom() + 0.5;
    let mut drawn = 0usize;
    let open_t = anim::ease_at(&anim::DRAWER_OPEN, v.fx.book_open, anim::DRAWER_OPEN_D);
    let open_a = anim::ease_at(&anim::PAGE_FADE, v.fx.book_open, anim::PAGE_FADE_D);
    for (account, n) in people {
        let Ok(id) = account.parse::<u64>() else { continue };
        let is_open = open_id == Some(id);
        let rh = row_h(n);
        let extra = if is_open { (panel_height(pen, notes, account, right - left - 32.0, v.note_all) + 12.0) * open_t } else { 0.0 };
        let end_y = y + rh + extra;
        if end_y < vis_top || y > vis_bot {
            drawn += 1;
            y = end_y;
            continue;
        }
        let hit = Hit::Book(sec, id);
        if first_hairline || drawn > 0 {
            pen.hairline(left + 16.0, y, right - left - 32.0);
        }
        drawn += 1;
        let r = Rect::new(left, y, right - left, rh);
        if v.hover == Some(hit) || is_open {
            pen.fill(r.x, r.y, r.w, r.h, 8.0, HOVER);
        }
        pen.hit(r, hit);
        let (x, first) = (left + 16.0, y + 6.0 + base(22.0, 16.0));
        let count = format!("{} 条", n.lines.len());
        let cw = pen.width(&count, (14.0, 400, MUTE));
        pen.text(&count, right - 16.0, first, Align::Right, (14.0, 400, MUTE));
        let name = if n.name.is_empty() { *account } else { n.name.as_str() };
        let mut at = x + pen.cut(name, x, first, (right - x - 16.0 - cw) * 0.5, Align::Left, (16.0, 600, INK)) + 10.0;
        for tag in &n.tags {
            let text = tag_text(tag);
            let ink = (12.0, 600, WHITE);
            let w = pen.wide(&text, ink) + 10.0;
            if at + w > right - 24.0 - cw {
                break;
            }
            pen.fill(at, y + 8.0, w, 18.0, 3.0, NOTE);
            pen.put(&text, at + w / 2.0, y + 8.0 + base(18.0, 12.0), Align::Center, ink);
            at += w + 4.0;
        }
        if let Some(l) = n.lines.first() {
            let said = format!("{}  {}", meta(pen, l), l.text);
            pen.cut(&said, x, y + 30.0 + base(22.0, 14.0), right - x - 16.0, Align::Left, (14.0, 400, MUTE));
        }
        y += rh;
        if is_open {
            let x = left + 16.0;
            let start_y = y + 4.0;
            if open_t >= 0.999 && open_a >= 0.999 {
                y = panel(pen, v, notes, account, x, start_y, right - left - 32.0) + 8.0;
            } else {
                let first_item = pen.items.len();
                let first_hit = pen.hits.len();
                let full_bottom = panel(pen, v, notes, account, x, start_y, right - left - 32.0) + 8.0;
                let clip_h = ((full_bottom - y) * open_t).max(0.0);
                let area = Rect::new(left, y, right - left, clip_h);
                for h in &mut pen.hits[first_hit..] {
                    h.0 = super::parts::within(h.0, area);
                }
                let id = pen.id;
                pen.items.splice(first_item..first_item, [
                    Item { id, kind: Kind::PushClip { rect: area, radius: 0.0 } },
                    Item { id, kind: Kind::PushGroup { dx: 0.0, dy: 6.0 * (1.0 - open_t), scale: 1.0, origin: (0.0, 0.0), opacity: open_a } },
                ]);
                pen.item(Kind::PopGroup);
                pen.item(Kind::PopClip);
                pen.next();
                y += clip_h;
            }
        }
    }
    y
}

/// 小本本: 导入好友分组, then 最近 (10 people, always open), then foldable tag sections and 未贴标签.
pub(super) fn page(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    let Some(notes) = d.notes else { return y };
    let everyone = notes.recent();
    let top = pen.heading(y, "小本本", &format!("{} 人", everyone.len()));
    let (left, right) = (pen.pane.0, pen.pane.1);
    // 导入好友分组 + 导入 ApeRadar 名单: one two-row card, both feeding into the group picker below.
    let pitch = 48.0 + pen.hair;
    pen.fill(left, top, right - left, 48.0 + pitch, 8.0, WHITE);
    let r = Rect::new(left, top, right - left, 48.0);
    pen.hit(r, Hit::Contacts);
    pen.tip(r, "book_import");
    pen.text("导入好友分组", left + 16.0, top + 12.0 + base(24.0, 16.0), Align::Left, (16.0, 500, INK));
    let said = if d.contacts.is_empty() { "从游戏里读好友、分组和黑名单 ›" } else { d.contacts };
    let label = pen.width("导入好友分组", (16.0, 500, INK));
    pen.ell(said, right - 16.0, top + 12.0 + base(24.0, 16.0), right - left - 64.0 - label, Align::Right, choice(16.0, false, v.hover == Some(Hit::Contacts)));
    let wl_top = top + pitch;
    pen.hairline(left, wl_top - pen.hair, right - left);
    let wr = Rect::new(left, wl_top, right - left, 48.0);
    pen.hit(wr, Hit::WatchList);
    pen.tip(wr, "book_watchlist");
    pen.text("导入 ApeRadar 名单", left + 16.0, wl_top + 12.0 + base(24.0, 16.0), Align::Left, (16.0, 500, INK));
    let wl_said = if d.watchlist.is_empty() { "选 WatchList.json 导入 ›" } else { d.watchlist };
    let wl_label = pen.width("导入 ApeRadar 名单", (16.0, 500, INK));
    pen.ell(wl_said, right - 16.0, wl_top + 12.0 + base(24.0, 16.0), right - left - 64.0 - wl_label, Align::Right, choice(16.0, false, v.hover == Some(Hit::WatchList)));
    let mut y = wl_top + 48.0 + 14.0;
    if !d.found.is_empty() {
        y = picker(pen, d, v, notes, left, y, right - left) + 14.0;
    }
    if everyone.is_empty() {
        pen.text("还没记过人：在阵容里点开某人，就能贴标签、记一条", left + 2.0, y + 12.0 + base(24.0, 15.0), Align::Left, (15.0, 400, MUTE));
        return y + 48.0;
    }
    // 最近: the 10 most recently changed people, always open
    let recent = &everyone[..everyone.len().min(RECENT)];
    let top = pen.heading(y - 14.0, "最近", "");
    let open_recent = d.book.and_then(|(s, id)| (*s == BookSec::Recent).then_some(*id));
    let open_t = anim::ease_at(&anim::DRAWER_OPEN, v.fx.book_open, anim::DRAWER_OPEN_D);
    let height = rows_height(pen, notes, v.note_all, open_recent, recent, right - left, open_t);
    pen.fill(left, top, right - left, height, 8.0, WHITE);
    let mut y = draw_rows(pen, v, notes, 0, open_recent, recent, left, right, top, false) + 12.0;

    // One foldable section per tag in offered() order, then 未贴标签
    for (i, key) in section_keys_from(notes, Some(&everyone)).into_iter().enumerate() {
        let people: Vec<_> = everyone
            .iter()
            .copied()
            .filter(|(_, n)| match &key {
                Some(tag) => n.tags.iter().any(|t| t == tag),
                None => n.tags.is_empty() && !n.lines.is_empty(),
            })
            .collect();
        let open = d.book_open.contains(&key);
        let open_id = d.book.and_then(|(s, id)| s.matches(&key).then_some(*id));
        let (fold_t, fold_a) = if v.fx.book_fold.0 == Some(i) {
            (
                anim::ease_at(&anim::DRAWER_OPEN, v.fx.book_fold.1, anim::DRAWER_OPEN_D),
                anim::ease_at(&anim::PAGE_FADE, v.fx.book_fold.1, anim::PAGE_FADE_D),
            )
        } else {
            (1.0, 1.0)
        };
        let full_body_h = if open { rows_height(pen, notes, v.note_all, open_id, &people, right - left, open_t) } else { 0.0 };
        let body_h = full_body_h * fold_t;
        pen.fill(left, y, right - left, HEADER + body_h, 8.0, WHITE);
        let hr = Rect::new(left, y, right - left, HEADER);
        let hovered = v.hover == Some(Hit::BookFold(i)) || (key.is_some() && v.hover == Some(Hit::BookDropTag(i)));
        if hovered {
            pen.fill(hr.x, hr.y, hr.w, hr.h, 8.0, HOVER);
        }
        pen.put(if open { "▾" } else { "▸" }, left + 16.0, y + base(HEADER, 14.0), Align::Left, (14.0, 600, MUTE));
        let title = match &key {
            Some(tag) => tag_text(tag),
            None => crate::lang::t("未贴标签").into_owned(),
        };
        let tw = pen.wide(&title, (16.0, 600, INK));
        pen.put(&title, left + 34.0, y + base(HEADER, 16.0), Align::Left, (16.0, 600, INK));
        let count = format!("· {}", crate::lang::t(&format!("{} 人", people.len())));
        pen.put(&count, left + 34.0 + tw + 8.0, y + base(HEADER, 14.0), Align::Left, (14.0, 400, MUTE));
        if key.is_some() && (open || hovered) {
            let ink = (13.0, 500, if v.hover == Some(Hit::BookDropTag(i)) { THEM } else { MUTE });
            let dw = pen.width("删掉这组", ink);
            // Registered before BookFold so clicking 删掉这组 wins over toggling the header.
            pen.hit(Rect::new(right - 16.0 - dw - 8.0, y, dw + 16.0, HEADER), Hit::BookDropTag(i));
            pen.text("删掉这组", right - 16.0, y + base(HEADER, 13.0), Align::Right, ink);
        }
        pen.hit(hr, Hit::BookFold(i));
        y += HEADER;
        if open {
            if fold_t >= 0.999 && fold_a >= 0.999 {
                y = draw_rows(pen, v, notes, i + 1, open_id, &people, left, right, y, true);
            } else {
                let whole = pen.clip;
                let area = Rect::new(left, y, right - left, body_h);
                pen.item(Kind::PushClip { rect: area, radius: 0.0 });
                pen.clip = super::parts::within(area, whole);
                pen.with_group(0.0, 6.0 * (1.0 - fold_t), 1.0, (0.0, 0.0), fold_a, |pen| {
                    draw_rows(pen, v, notes, i + 1, open_id, &people, left, right, y, true);
                });
                pen.item(Kind::PopClip);
                pen.clip = whole;
                y += body_h;
            }
        }
        y += 8.0;
    }
    y
}
