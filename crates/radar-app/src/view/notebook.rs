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
/// A row of the page's list.
const ROW: f32 = 56.0;

/// A tag as drawn: the quick ones are the program's words and go into the window's language, the user's stay his.
pub(super) fn tag_text(tag: &str) -> String {
    if QUICK.contains(&tag) { crate::lang::t(tag).into_owned() } else { tag.to_string() }
}

/// `12-17 · 蜜蜂 · 衣阿华`: when a line was written, and in which battle, as far as known.
pub(super) fn meta(pen: &Pen, l: &Line) -> String {
    let day = crate::recent::local_date(l.at);
    let map = (!l.map.is_empty()).then(|| crate::battle::map_name(&l.map, pen.maps));
    let ship = (!l.ship_name.is_empty()).then(|| crate::battle::local_ship_name(&l.ship, pen.zh).unwrap_or(&l.ship_name).to_string());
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
    high + 6.0 + BOX + 4.0 + lines as f32 * LINE_H + if more { LINE_H } else { 0.0 }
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
    pen.text("＋记一条：回车保存，Esc 取消", add.x + 8.0, add.y + base(add.h, 14.0), Align::Left, (14.0, 400, MUTE));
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
    y
}

/// The groups read from the game, each with how many are in it, to tick; then 导入选中的 (user, 2026-12-17: "拉的时候没有
/// 让我选分组再导入"). Returns its bottom.
fn picker(pen: &mut Pen, d: &Lists, v: &View, left: f32, y: f32, width: f32) -> f32 {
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

/// What the window that asks before the mod goes into the game says, for each that asks: its title, what the mod is
/// for, and its two answers; then in red, for both, what the user must know (user, 2026-12-17: "弹窗要标红显示重启
/// 游戏，否则mod不会加载，mod只读一次").
fn mod_says(ask: Ask) -> (&'static str, &'static [&'static str], [&'static str; 2]) {
    match ask {
        Ask::Notes => ("装好友分组插件", &["导入好友分组要往游戏里装一个只读的小插件：它只读好友、分组和黑名单，写进它自己的文件夹，不改游戏别的东西。"], ["装", "不装"]),
        Ask::Streamer => (
            "打开主播模式",
            &[
                "别人的名字从下一局起显示成编号，不用重启游戏。",
                "编号规则同步游戏里主播插件「主播福音-屏蔽全场id」的设置(名字前缀，本人、车队、军团改不改名)，每局开局读一次；没装它就按它的默认规则。",
                "好友要照常显示真名，得往游戏里装一个只读的小插件：它只读好友，写进它自己的文件夹，不改游戏别的东西。取消勾选会删掉它，小本本要用的除外。",
            ],
            ["装并打开", "取消"],
        ),
    }
}
pub(super) const MOD_WARNS: [&str; 2] = ["装好后要重启游戏，否则插件不会加载。", "插件每次开游戏、进港后只读一次名单，之后不再读：游戏里改了好友或分组，重启游戏后才算。"];

/// The window asking whether the mod may go into the game (`View::mod_ask`): yes or no. Over everything else.
pub(super) fn ask_mod(pen: &mut Pen, d: &Lists, v: &View) {
    let Some(ask) = v.mod_ask else { return };
    let (title, says, [yes, no]) = mod_says(ask);
    pen.cover();
    pen.section("mod-ask");
    let (w, h) = v.size;
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45, ..INK });
    const W: f32 = 520.0;
    const PAD: f32 = 24.0;
    let room = W - 2.0 * PAD;
    let say = (15.0, 400, INK);
    let warn = (15.0, 600, THEM);
    let first: Vec<Vec<String>> = says.iter().map(|s| wrap(&crate::lang::t(s), room, &|t| pen.wide(t, say))).collect();
    let warns: Vec<Vec<String>> = MOD_WARNS.iter().map(|s| wrap(&crate::lang::t(s), room, &|t| pen.wide(t, warn))).collect();
    let lines = first.iter().chain(&warns).map(Vec::len).sum::<usize>();
    let height = PAD + 30.0 + 12.0 + 22.0 * lines as f32 + 8.0 * (first.len() + warns.len()) as f32 + 22.0 + 20.0 + 36.0 + PAD;
    let (left, top) = ((w - W) / 2.0, ((h - height) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + W - PAD);
    pen.fill(left, top, W, height, 12.0, WHITE);
    pen.text(title, x, top + PAD + base(30.0, 20.0), Align::Left, (20.0, 600, INK));
    let mut at = top + PAD + 30.0 + 12.0;
    for (lines, ink) in first.iter().map(|l| (l, say)).chain(warns.iter().map(|l| (l, warn))) {
        for line in lines {
            pen.put(line, x, at + base(22.0, 15.0), Align::Left, ink);
            at += 22.0;
        }
        at += 8.0;
    }
    pen.ell(d.mod_at, x, at + base(22.0, 13.0), room, Align::Left, (13.0, 400, MUTE));
    at += 22.0 + 20.0;
    let mut end = right;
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
}

/// 小本本: 导入好友分组, then everyone noted, the last changed first; a click opens him under his row.
pub(super) fn page(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    let Some(notes) = d.notes else { return y };
    let everyone = notes.recent();
    let top = pen.heading(y, "小本本", &format!("{} 人", everyone.len()));
    let (left, right) = (pen.pane.0, pen.pane.1);
    // 导入好友分组: the game's friends, groups and 黑名单 as tags, by the radar's own mod (app.rs `contacts`)
    pen.fill(left, top, right - left, 48.0, 8.0, WHITE);
    let r = Rect::new(left, top, right - left, 48.0);
    pen.hit(r, Hit::Contacts);
    pen.tip(r, "book_import");
    pen.text("导入好友分组", left + 16.0, top + 12.0 + base(24.0, 16.0), Align::Left, (16.0, 500, INK));
    let said = if d.contacts.is_empty() { "从游戏里读好友、分组和黑名单 ›" } else { d.contacts };
    let label = pen.width("导入好友分组", (16.0, 500, INK));
    pen.ell(said, right - 16.0, top + 12.0 + base(24.0, 16.0), right - left - 64.0 - label, Align::Right, choice(16.0, false, v.hover == Some(Hit::Contacts)));
    let mut y = top + 48.0 + 14.0;
    if !d.found.is_empty() {
        y = picker(pen, d, v, left, y, right - left) + 14.0;
    }
    if everyone.is_empty() {
        pen.text("还没记过人：在阵容里点开某人，就能贴标签、记一条", left + 2.0, y + 12.0 + base(24.0, 15.0), Align::Left, (15.0, 400, MUTE));
        return y + 48.0;
    }
    let open = |a: &str| v.book.is_some_and(|b| b.to_string() == a);
    let height: f32 = everyone.iter().map(|(a, _)| ROW + if open(a) { panel_height(pen, notes, a, right - left - 32.0, v.note_all) + 12.0 } else { 0.0 }).sum();
    pen.fill(left, y, right - left, height, 8.0, WHITE);
    for (i, (account, n)) in everyone.iter().enumerate() {
        let Ok(id) = account.parse::<u64>() else { continue };
        let hit = Hit::Book(id);
        if i > 0 {
            pen.hairline(left + 16.0, y, right - left - 32.0);
        }
        let r = Rect::new(left, y, right - left, ROW);
        if v.hover == Some(hit) || open(account) {
            pen.fill(r.x, r.y, r.w, r.h, 8.0, HOVER);
        }
        pen.hit(r, hit);
        let (x, first) = (left + 16.0, y + 6.0 + base(22.0, 16.0));
        let count = format!("{} 条", n.lines.len());
        let cw = pen.width(&count, (14.0, 400, MUTE));
        pen.text(&count, right - 16.0, first, Align::Right, (14.0, 400, MUTE));
        let name = if n.name.is_empty() { account.to_string() } else { n.name.clone() };
        let mut at = x + pen.cut(&name, x, first, (right - x - 16.0 - cw) * 0.5, Align::Left, (16.0, 600, INK)) + 10.0;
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
        y += ROW;
        if open(account) {
            y = panel(pen, v, notes, account, x, y + 4.0, right - left - 32.0) + 8.0;
        }
    }
    y + 8.0
}
