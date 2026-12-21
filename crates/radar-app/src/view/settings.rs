//! 设置: seven titled cards (显示, 备份与录像, 游戏目录, 上传与统计, 胜率模型, 更新与反馈, 实验) that scroll in the fixed-height window.
use super::*;
use radar_core::streamer::Link;

pub(super) fn settings(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    let (left, right, pitch) = (pen.pane.0, pen.pane.1, 48.0 + pen.hair);
    let card = |pen: &mut Pen, y: f32, title: &str, rows: usize| -> f32 {
        let top = pen.heading(y, title, "");
        pen.fill(left, top, right - left, pitch * rows as f32 - pen.hair, 8.0, WHITE);
        top
    };
    let toggle_row = |pen: &mut Pen, top: f32, i: usize, which: Toggle, text: &str, on: bool, tip: &'static str| {
        let row = slot(pen, top, i);
        toggle(pen, row, which, text, on, tip);
        row
    };

    // 1. 显示
    let lang = crate::lang::now();
    // an English window names ships and maps in English (neither row); Traditional Chinese keeps the ship-name switch
    // (zh_sg converted to Traditional vs zh_tw) while its maps stay English
    let ship_names = matches!(lang, Lang::Zh | Lang::Tw | Lang::Ja);
    let map_names = matches!(lang, Lang::Zh | Lang::Ja);
    let display_rows = 5 + usize::from(ship_names) + usize::from(map_names);
    let top = card(pen, y, "显示", display_rows);
    let mut n = 0;
    let mut next = |pen: &mut Pen| {
        n += 1;
        slot(pen, top, n - 1)
    };
    // 语言: each language in its own words, never translated
    let row = next(pen);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_lang");
    label(pen, "语言", row);
    choices(pen, row, Lang::ALL.map(|(which, text)| (Hit::Lang(which), text, v.prefs.lang == which)).into_iter(), v.hover);
    if ship_names {
        let row = next(pen);
        toggle(pen, row, Toggle::Zh, "中文船名", v.prefs.zh, "set_zh");
    }
    // 地图名: one of three, the one in use dark and underlined as the tab on show is; Japanese or English in a
    // Japanese window, where Asia and China both stand for the Japanese name
    if map_names {
        let row = next(pen);
        pen.tip(Rect::new(left, row, right - left, 48.0), "set_maps");
        label(pen, "地图名", row);
        let ja = [(Maps::Asia, "日本語"), (Maps::English, "English")];
        let shown: Vec<_> = if lang == Lang::Ja { ja.to_vec() } else { Maps::ALL.to_vec() };
        let on = |which: Maps| v.prefs.maps == which || lang == Lang::Ja && which == Maps::Asia && v.prefs.maps == Maps::China;
        choices(pen, row, shown.into_iter().map(|(which, text)| (Hit::Maps(which), text, on(which))), v.hover);
    }
    let row = next(pen);
    toggle(pen, row, Toggle::Karma, "显示人品", v.prefs.karma, "set_karma");
    let row = next(pen);
    toggle(pen, row, Toggle::Yuyuko, "近7天战绩", v.prefs.yuyuko, "set_recent");
    let row = next(pen);
    // 删除 mod right of 主播模式's name, its hit before the row's (the first hit wins) and its tip after (the last wins)
    // shown while a delete is said to have failed too: the red text sends the user here (Gemini's second review)
    let drop = (d.mod_in || d.drop_failed).then(|| {
        let ink = choice(16.0, false, v.hover == Some(Hit::DropMod));
        let x = left + 32.0 + pen.width("主播模式", (18.0, 400, INK));
        let r = Rect::new(x - 8.0, row, pen.width("删除 mod", ink) + 16.0, 48.0);
        pen.hit(r, Hit::DropMod);
        (r, x, ink)
    });
    toggle(pen, row, Toggle::Streamer, "主播模式", v.prefs.streamer, "set_streamer");
    if let Some((r, x, ink)) = drop {
        pen.tip(r, "set_drop_mod");
        pen.text("删除 mod", x, row + 12.0 + base(24.0, 16.0), Align::Left, ink);
    }
    friends(pen, row, d.friends, d.drop_failed, drop.map_or(left + 148.0, |(r, ..)| r.right() + 16.0));
    let row = next(pen);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_scale");
    label(pen, "界面缩放", row);
    let cur_scale = if v.ui_scale <= 0.0 { 1.0 } else { v.ui_scale };
    let scale_opts = [(80u8, "80%"), (90, "90%"), (100, "100%"), (110, "110%")];
    choices(
        pen,
        row,
        scale_opts.into_iter().map(|(pct, text)| (Hit::UiScale(pct), text, ((cur_scale * 100.0).round() as u8) == pct)),
        v.hover,
    );
    pen.next();

    // 2. 备份与录像, right under 显示 so that 导入录像, its first row, is on show without scrolling when a first start
    // jumps here (user, 2026-12-18: "3要加入clippy当bug来修"; checked by `a_first_start_sees_import_unscrolled`).
    // Not called 数据, which is the 数据 tab's name and its translation.
    let top = card(pen, top + pitch * display_rows as f32 - pen.hair, "备份与录像", 3);
    let room = right - left - 32.0 - 110.0;
    for (i, (text, hit, tip, idle)) in [("导出数据", Hit::Export, "set_export", "存成一个 zip ›"), ("导入数据", Hit::ImportData, "set_import_data", "从备份里合并 ›")].into_iter().enumerate() {
        let row = slot(pen, top, i + 1);
        pen.hit(Rect::new(left, row, right - left, 48.0), hit);
        pen.tip(Rect::new(left, row, right - left, 48.0), tip);
        label(pen, text, row);
        let note = if d.backup[i].is_empty() { idle } else { d.backup[i] };
        pen.ell(note, right - 16.0, row + 12.0 + base(24.0, 16.0), room, Align::Right, choice(16.0, false, v.hover == Some(hit)));
    }
    // 导入录像: pull the last 30 days' replays into the history
    let row = slot(pen, top, 0);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_import");
    label(pen, "导入录像", row);
    let import_room = (right - left - 48.0 - pen.width("导入录像", (18.0, 400, INK))).max(0.0);
    if let Some(import) = d.recent.and_then(|g| g.answer.import.as_ref()) {
        pen.ell(&recent::import_progress(import), right - 16.0, row + 12.0 + base(24.0, 16.0), import_room, Align::Right, (16.0, 400, MUTE));
    } else {
        pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Import);
        let done = d.recent.and_then(|g| g.answer.import_last.as_ref()).map(recent::import_done);
        // a new install has not read the older replays: said in bold until they are asked for
        let unread = done.is_none() && d.recent.is_some_and(|g| g.answer.unread_before.is_some());
        let say = done.as_deref().unwrap_or(if unread { UNREAD } else { "补近 30 天的历史 ›" });
        pen.ell(say, right - 16.0, row + 12.0 + base(24.0, 16.0), import_room, Align::Right, choice(16.0, unread, v.hover == Some(Hit::Import)));
    }

    // 3. 游戏目录
    let y = games(pen, d, v, top + pitch * 3.0 - pen.hair);

    // 4. 上传与统计: the mode boxes wrap to more strips of 40 in narrow windows or longer languages
    let modes_room = right - left - 64.0;
    let modes_h = 40.0 * mode_strips(pen, 16.0, modes_room) as f32 + 8.0;
    let upload_h = pitch * 2.0 + modes_h;
    let top = pen.heading(y, "上传与统计", "");
    pen.fill(left, top, right - left, upload_h, 8.0, WHITE);
    toggle_row(pen, top, 0, Toggle::Relay, "收集对局信息帮助进行改进", v.prefs.relay, "set_relay");
    // the modes whose battles go up, a box each, on the row under it and indented as belonging to it
    let row = slot(pen, top, 1);
    pen.tip(Rect::new(left, row, right - left, modes_h), "set_upload");
    modes(pen, left + 48.0, row + 4.0, 16.0, modes_room, 40.0, v);
    let stats_row = row + modes_h + pen.hair;
    pen.hairline(left, stats_row - pen.hair, right - left);
    toggle(pen, stats_row, Toggle::Stats, "匿名统计", v.prefs.stats, "set_stats");

    // 5. 胜率模型
    let external = radar_cli::linked_external();
    let model_note = if external { "" } else { "开源版（旧模型）" };
    let model_rows = if external { 3 } else { 2 };
    let top = pen.heading(top + upload_h, "胜率模型", model_note);
    pen.fill(left, top, right - left, pitch * model_rows as f32 - pen.hair, 8.0, WHITE);
    let mut row_i = 0;
    if external {
        toggle_row(pen, top, row_i, Toggle::NewModel, "新版胜率模型", v.prefs.new_win_model, "set_new_model");
        row_i += 1;
    }
    toggle_row(pen, top, row_i, Toggle::Full, "完整版胜率模型", v.prefs.model == Mode::Full, "set_model");
    toggle_row(pen, top, row_i + 1, Toggle::Personal, "个人修正", v.prefs.personal, "set_personal");

    // 6. 更新与反馈
    let top = card(pen, top + pitch * model_rows as f32 - pen.hair, "更新与反馈", 3);
    toggle_row(pen, top, 0, Toggle::Update, "自动更新", v.prefs.update, "set_update");
    // 检查更新: the running version and what the last look found; a click looks again, or opens the window
    let row = slot(pen, top, 1);
    let stuck = matches!(v.update, Update::Failed(crate::update::STUCK) | Update::Broken(crate::update::STUCK) | Update::Waiting(_));
    if !stuck {
        pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Check);
    }
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_check");
    label(pen, "检查更新", row);
    let found = d.release.map(|r| format!("有新版 v{}", r.version));
    let (stands, new) = match v.update {
        Update::Idle => ("点一下检查", false),
        Update::Checking => ("正在检查", false),
        Update::Latest => ("已是最新", false),
        Update::Failed(why) => (why, false),
        Update::Loading(_) => ("正在更新", true),
        Update::Waiting(_) => ("这局打完后自动重启", false),
        Update::Found | Update::Asking | Update::Broken(_) => (found.as_deref().unwrap_or_default(), true),
    };
    let stands = if stuck {
        format!("v{} · {stands}", crate::update::running())
    } else {
        format!("v{} · {stands} ›", crate::update::running())
    };
    pen.text(&stands, right - 16.0, row + 12.0 + base(24.0, 16.0), Align::Right, choice(16.0, new, !stuck && v.hover == Some(Hit::Check)));
    // GitHub: the project's page, in the browser; after an update failed, the newest exe over a mirror beside it
    let row = slot(pen, top, 2);
    let link = "Simohara/potato-radar ›";
    // the first hit and the last tip that hold the pointer win
    let manual = matches!(v.update, Update::Failed(why) | Update::Broken(why) if why != crate::update::STUCK).then(|| {
        let ink = choice(16.0, true, v.hover == Some(Hit::Manual));
        let (x, w) = (right - 16.0 - pen.width(link, ink) - 24.0, pen.width(update::MANUAL, ink));
        pen.text(update::MANUAL, x, row + 12.0 + base(24.0, 16.0), Align::Right, ink);
        let rect = Rect::new(x - w - 8.0, row, w + 16.0, 48.0);
        pen.hit(rect, Hit::Manual);
        rect
    });
    pen.hit(Rect::new(left, row, right - left, 48.0), Hit::GitHub);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_github");
    if let Some(rect) = manual {
        pen.tip(rect, "set_manual");
    }
    // the QQ group for feedback, to Chinese readers only (user, 2026-12-16: "英文和日语不写qq群只有github")
    label(pen, if matches!(lang, Lang::Zh | Lang::Tw) { "加群反馈 274187814" } else { "GitHub" }, row);
    pen.text(link, right - 16.0, row + 12.0 + base(24.0, 16.0), Align::Right, choice(16.0, false, v.hover == Some(Hit::GitHub)));
    // 7. 快捷键
    let top = card(pen, top + pitch * 3.0 - pen.hair, "快捷键", 2);
    for (slot_idx, name) in [(0usize, "展开/收起浮窗"), (1usize, "切换重点/阵容")] {
        let row = slot(pen, top, slot_idx);
        label(pen, name, row);
        let mut rx = right - 16.0;
        let line_y = row + 12.0 + base(24.0, 16.0);
        if v.hotkeys[slot_idx].is_some() {
            let clear_ink = choice(14.0, false, v.hover == Some(Hit::HotkeyClear(slot_idx)));
            let cw = pen.width("清除", clear_ink);
            pen.text("清除", rx, line_y, Align::Right, clear_ink);
            pen.hit(Rect::new(rx - cw - 6.0, row, cw + 12.0, 48.0), Hit::HotkeyClear(slot_idx));
            rx -= cw + 14.0;
        }
        let capturing = v.capturing_hotkey == Some(slot_idx);
        let bound_text = if capturing {
            "请按键...".to_string()
        } else if let Some(b) = v.hotkeys[slot_idx] {
            b.format()
        } else {
            "未绑定".to_string()
        };
        let rec_ink = if capturing {
            (15.0, 600, LINK)
        } else {
            choice(15.0, v.hotkeys[slot_idx].is_some(), v.hover == Some(Hit::HotkeyRecord(slot_idx)))
        };
        let bw = pen.width(&bound_text, rec_ink).max(64.0) + 18.0;
        let bx = rx - bw;
        pen.fill(bx, row + 10.0, bw, 28.0, 6.0, Color::hex(if v.hover == Some(Hit::HotkeyRecord(slot_idx)) { 0xdde1e5 } else { 0xe6e9ec }, 1.0));
        pen.text(&bound_text, bx + bw / 2.0, row + 10.0 + base(28.0, 15.0), Align::Center, rec_ink);
        pen.hit(Rect::new(bx, row, bw, 48.0), Hit::HotkeyRecord(slot_idx));
        if v.hotkey_conflict[slot_idx] {
            let warn_x = bx - 10.0;
            pen.text("快捷键冲突", warn_x, line_y, Align::Right, (13.0, 600, WARN));
        }
    }

    // 8. 实验
    let top = card(pen, top + pitch * 2.0 - pen.hair, "实验", 1);
    let row = slot(pen, top, 0);
    pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Replay);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_replay");
    label(pen, "录像回放（实验）", row);
    let note = if d.replay.is_empty() { "选一份录像 ›" } else { d.replay };
    pen.ell(note, right - 16.0, row + 12.0 + base(24.0, 16.0), room, Align::Right, choice(16.0, false, v.hover == Some(Hit::Replay)));
    top + 48.0
}

/// Row `i` of the card that starts at `top`, with the hairline above all but the first.
fn slot(pen: &mut Pen, top: f32, i: usize) -> f32 {
    let row = top + (48.0 + pen.hair) * i as f32;
    if i > 0 {
        pen.hairline(pen.pane.0, row - pen.hair, pen.pane.1 - pen.pane.0);
    }
    row
}

/// Choices at the right of a row, as they are written: the one in use dark and underlined.
fn choices(pen: &mut Pen, row: f32, list: impl DoubleEndedIterator<Item = (Hit, &'static str, bool)>, hover: Option<Hit>) {
    let mut x = pen.pane.1 - 16.0;
    for (hit, text, on) in list.rev() {
        let ink = choice(16.0, on, hover == Some(hit));
        let w = pen.wide(text, ink);
        pen.put(text, x, row + 12.0 + base(24.0, 16.0), Align::Right, ink);
        if on {
            pen.fill(x - w, row + 37.0, w, 2.0, 0.0, INK);
        }
        pen.hit(Rect::new(x - w - 8.0, row, w + 16.0, 48.0), hit);
        x -= w + 16.0;
    }
}

/// A row's name on the left.
fn label(pen: &mut Pen, text: &str, row: f32) {
    pen.text(text, pen.pane.0 + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
}

/// The 导入录像 row of a new install, whose older replays wait for it.
pub(super) const UNREAD: &str = "旧录像默认不读，点这里补近 30 天 ›";

/// The modes whose battles go up, in 设置 and in the window about the author's server.
const MODE_NAMES: [&str; 4] = ["随机", "排位", "军团战", "行动"];

/// Where each mode goes within `room`: (from the left, which strip), on to a new strip when the next does not fit.
fn mode_places(pen: &Pen, size: f32, room: f32) -> [(f32, usize); 4] {
    let (mut x, mut strip) = (0.0, 0);
    MODE_NAMES.map(|name| {
        let w = 28.0 + pen.width(name, (size, 400, INK));
        if x > 0.0 && x + w > room {
            (x, strip) = (0.0, strip + 1);
        }
        let at = (x, strip);
        x += w + 20.0;
        at
    })
}

/// How many strips `modes` takes within `room`.
pub(super) fn mode_strips(pen: &Pen, size: f32, room: f32) -> usize {
    mode_places(pen, size, room).iter().map(|p| p.1).max().unwrap_or(0) + 1
}

/// A box and the name of each mode, from `x`, in strips `step` high from `top`; each a click (`Toggle::Upload`) no
/// taller than its strip.
pub(super) fn modes(pen: &mut Pen, x: f32, top: f32, size: f32, room: f32, step: f32, v: &View) {
    for (i, (name, (dx, strip))) in MODE_NAMES.iter().zip(mode_places(pen, size, room)).enumerate() {
        let which = Hit::Toggle(Toggle::Upload(i));
        let ink = choice(size, false, v.hover == Some(which));
        let (x, top) = (x + dx, top + step * strip as f32);
        let w = 28.0 + pen.width(name, ink);
        pen.hit(Rect::new(x - 4.0, top, w + 8.0, step), which);
        pen.check(Rect::new(x, top + step / 2.0 - 10.0, 20.0, 20.0), 2.0, v.prefs.uploads[i]);
        pen.text(name, x + 28.0, top + (step - 24.0) / 2.0 + base(24.0, size), Align::Left, ink);
    }
}

/// A switch: the whole row a click, the box on the right.
fn toggle(pen: &mut Pen, row: f32, which: Toggle, text: &str, on: bool, tip: &'static str) {
    let (left, right) = pen.pane;
    pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Toggle(which));
    pen.tip(Rect::new(left, row, right - left, 48.0), tip);
    label(pen, text, row);
    pen.check(Rect::new(right - 36.0, row + 14.0, 20.0, 20.0), 2.0, on);
}

/// Left of 主播模式's box: 删除 mod having failed, else whether its friends mod is in the game and has read the friends
fn friends(pen: &mut Pen, row: f32, link: Option<Link>, failed: bool, from: f32) {
    let (text, color) = match link {
        _ if failed => ("删除失败，游戏开着请先关游戏".into(), THEM),
        Some(Link::Friends(n)) => (format!("好友 mod 已连接 · {n} 位好友"), US),
        Some(Link::Waiting) => ("好友 mod 已装，重启游戏后连上".into(), MUTE),
        Some(Link::Unread) => ("好友 mod 读不到好友".into(), THEM),
        Some(Link::Missing) => ("好友 mod 没装上".into(), THEM),
        Some(Link::Unsupported) => ("莱服暂不支持主播模式".into(), MUTE),
        None => return,
    };
    let right = pen.pane.1;
    pen.ell(&text, right - 52.0, row + 12.0 + base(24.0, 14.0), (right - 52.0 - from).max(0.0), Align::Right, (14.0, 400, color));
}

/// 游戏目录: the installs found; every listed row is clickable (with more than one to switch, and with one to wake
/// a stopped backend). Under them a row that picks a folder by hand (the China server's and Lesta's clients are not
/// found by themselves).
fn games(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    let many = d.games.len() > 1;
    let top = pen.heading(y, "游戏目录", if many { "找到多个，点一下换" } else { "" });
    let (left, right, pitch) = (pen.pane.0, pen.pane.1, 60.0 + pen.hair);
    let rows = d.games.len().max(1);
    let listed = pitch * rows as f32;
    let height = listed + 48.0;
    pen.fill(left, top, right - left, height, 8.0, WHITE);
    let row = top + listed;
    pen.hairline(left, row - pen.hair, right - left);
    pen.hit(Rect::new(left, row, right - left, 48.0), Hit::GameDir);
    pen.tip(Rect::new(left, row, right - left, 48.0), "game_pick");
    label(pen, "手动选择", row);
    let note = if d.game_pick.is_empty() { "选游戏文件夹 ›" } else { d.game_pick };
    pen.ell(note, right - 16.0, row + 12.0 + base(24.0, 16.0), right - left - 32.0 - 110.0, Align::Right, choice(16.0, false, v.hover == Some(Hit::GameDir)));
    if d.games.is_empty() {
        pen.text("没找到游戏，可以在下面手动选", left + 16.0, top + 18.0 + base(24.0, 16.0), Align::Left, (16.0, 400, MUTE));
        pen.tip(Rect::new(left, top, right - left, 60.0), "game_dir");
        return top + height;
    }
    for (i, g) in d.games.iter().enumerate() {
        let row = top + pitch * i as f32;
        if i > 0 {
            pen.hairline(left, row - pen.hair, right - left);
        }
        let rect = Rect::new(left, row, right - left, 60.0);
        pen.hit(rect, Hit::Game(i));
        pen.tip(rect, "game_dir");
        let room = right - left - 16.0 - 52.0;
        pen.ell(&g.path, left + 16.0, row + 8.0 + base(24.0, 16.0), room, Align::Left, (16.0, 400, INK));
        pen.ell(&g.note, left + 16.0, row + 33.0 + base(19.0, 13.0), room, Align::Left, (13.0, 400, MUTE));
        pen.check(Rect::new(right - 36.0, row + 20.0, 20.0, 20.0), 10.0, d.game == Some(i));
    }
    top + height
}
