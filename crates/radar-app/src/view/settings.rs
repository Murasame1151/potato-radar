//! 设置: the switches, the map names and the game installs.
use super::*;

pub(super) fn settings(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    let top = pen.heading(y, "设置", "");
    let (left, right, pitch) = (pen.pane.0, pen.pane.1, 48.0 + pen.hair);
    let rows = [
        (Toggle::Zh, "中文船名", v.prefs.zh, "set_zh"),
        (Toggle::Karma, "显示人品", v.prefs.karma, "set_karma"),
        (Toggle::Yuyuko, "近7天战绩", v.prefs.yuyuko, "set_recent"),
        (Toggle::Full, "完整版胜率模型", v.prefs.model == Mode::Full, "set_model"),
        (Toggle::Personal, "个人修正", v.prefs.personal, "set_personal"),
    ];
    let count = rows.len();
    let height = pitch * (count + 8) as f32 - pen.hair;
    pen.fill(left, top, right - left, height, 8.0, WHITE);
    for (i, (toggle, text, on, tip)) in rows.into_iter().enumerate() {
        let row = top + pitch * i as f32;
        if i > 0 {
            pen.hairline(left, row - pen.hair, right - left);
        }
        pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Toggle(toggle));
        pen.tip(Rect::new(left, row, right - left, 48.0), tip);
        pen.text(text, left + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
        pen.check(Rect::new(right - 36.0, row + 14.0, 20.0, 20.0), 2.0, on);
    }
    // 地图名: one of three, the one in use dark and underlined as the tab on show is
    let row = top + pitch * count as f32;
    pen.hairline(left, row - pen.hair, right - left);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_maps");
    pen.text("地图名", left + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
    let mut x = right - 16.0;
    for (which, text) in Maps::ALL.into_iter().rev() {
        let (on, hit) = (v.prefs.maps == which, Hit::Maps(which));
        let ink = choice(16.0, on, v.hover == Some(hit));
        let w = pen.width(text, ink);
        pen.text(text, x, row + 12.0 + base(24.0, 16.0), Align::Right, ink);
        if on {
            pen.fill(x - w, row + 37.0, w, 2.0, 0.0, INK);
        }
        pen.hit(Rect::new(x - w - 8.0, row, w + 16.0, 48.0), hit);
        x -= w + 16.0;
    }
    // GitHub: the project's page, in the browser; after an update failed, the newest exe over a mirror beside it
    let row = row + pitch;
    pen.hairline(left, row - pen.hair, right - left);
    let link = "Simohara/potato-radar ›";
    // the first hit and the last tip that hold the pointer win
    let manual = matches!(v.update, Update::Failed(_) | Update::Broken(_)).then(|| {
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
    pen.text("GitHub", left + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
    pen.text(link, right - 16.0, row + 12.0 + base(24.0, 16.0), Align::Right, choice(16.0, false, v.hover == Some(Hit::GitHub)));
    // 导入录像: pull the last 30 days' replays into the history
    let row = row + pitch;
    pen.hairline(left, row - pen.hair, right - left);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_import");
    pen.text("导入录像", left + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
    if let Some(import) = d.recent.and_then(|g| g.answer.import.as_ref()) {
        pen.text(&recent::import_progress(import), right - 16.0, row + 12.0 + base(24.0, 16.0), Align::Right, (16.0, 400, MUTE));
    } else {
        pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Import);
        pen.text("补近 30 天的历史 ›", right - 16.0, row + 12.0 + base(24.0, 16.0), Align::Right, choice(16.0, false, v.hover == Some(Hit::Import)));
    }
    // 导出数据 / 导入数据: the user's own battles, to a zip and back
    let room = right - left - 32.0 - 110.0;
    for (i, (label, hit, tip, idle)) in [("导出数据", Hit::Export, "set_export", "存成一个 zip ›"), ("导入数据", Hit::ImportData, "set_import_data", "从备份里合并 ›")].into_iter().enumerate() {
        let row = row + pitch * (i + 1) as f32;
        pen.hairline(left, row - pen.hair, right - left);
        pen.hit(Rect::new(left, row, right - left, 48.0), hit);
        pen.tip(Rect::new(left, row, right - left, 48.0), tip);
        pen.text(label, left + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
        let note = if d.backup[i].is_empty() { idle } else { d.backup[i] };
        pen.ell(note, right - 16.0, row + 12.0 + base(24.0, 16.0), room, Align::Right, choice(16.0, false, v.hover == Some(hit)));
    }
    // 录像回放 (实验): one replay, second by second
    let row = row + pitch * 3.0;
    pen.hairline(left, row - pen.hair, right - left);
    pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Replay);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_replay");
    pen.text("录像回放（实验）", left + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
    let note = if d.replay.is_empty() { "选一份录像 ›" } else { d.replay };
    pen.ell(note, right - 16.0, row + 12.0 + base(24.0, 16.0), room, Align::Right, choice(16.0, false, v.hover == Some(Hit::Replay)));
    // 自动更新: looks for a newer release at every start
    let row = row + pitch;
    pen.hairline(left, row - pen.hair, right - left);
    pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Toggle(Toggle::Update));
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_update");
    pen.text("自动更新", left + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
    pen.check(Rect::new(right - 36.0, row + 14.0, 20.0, 20.0), 2.0, v.prefs.update);
    // 检查更新: the running version and what the last look found; a click looks again, or opens the window
    let row = row + pitch;
    pen.hairline(left, row - pen.hair, right - left);
    pen.hit(Rect::new(left, row, right - left, 48.0), Hit::Check);
    pen.tip(Rect::new(left, row, right - left, 48.0), "set_check");
    pen.text("检查更新", left + 16.0, row + 10.5 + base(27.0, 18.0), Align::Left, (18.0, 400, INK));
    let found = d.release.map(|r| format!("有新版 v{}", r.version));
    let (stands, new) = match v.update {
        Update::Idle => ("点一下检查", false),
        Update::Checking => ("正在检查", false),
        Update::Latest => ("已是最新", false),
        Update::Failed(why) => (why, false),
        Update::Loading(_) => ("正在更新", true),
        Update::Found | Update::Asking | Update::Broken(_) => (found.as_deref().unwrap_or_default(), true),
    };
    let stands = format!("v{} · {stands} ›", crate::update::running());
    pen.text(&stands, right - 16.0, row + 12.0 + base(24.0, 16.0), Align::Right, choice(16.0, new, v.hover == Some(Hit::Check)));
    pen.next();
    games(pen, d, top + height)
}

/// 游戏目录: the installs found; with more than one, a click picks the one to follow.
fn games(pen: &mut Pen, d: &Lists, y: f32) -> f32 {
    let many = d.games.len() > 1;
    let top = pen.heading(y, "游戏目录", if many { "找到多个，点一下换" } else { "" });
    let (left, right, pitch) = (pen.pane.0, pen.pane.1, 60.0 + pen.hair);
    let rows = d.games.len().max(1);
    let height = pitch * rows as f32 - pen.hair;
    pen.fill(left, top, right - left, height, 8.0, WHITE);
    if d.games.is_empty() {
        pen.text("没找到游戏，装好后重开本程序", left + 16.0, top + 18.0 + base(24.0, 16.0), Align::Left, (16.0, 400, MUTE));
        pen.tip(Rect::new(left, top, right - left, 60.0), "game_dir");
        return top + height;
    }
    for (i, g) in d.games.iter().enumerate() {
        let row = top + pitch * i as f32;
        if i > 0 {
            pen.hairline(left, row - pen.hair, right - left);
        }
        let rect = Rect::new(left, row, right - left, 60.0);
        if many {
            pen.hit(rect, Hit::Game(i));
        }
        pen.tip(rect, "game_dir");
        let room = right - left - 16.0 - 52.0;
        pen.ell(&g.path, left + 16.0, row + 8.0 + base(24.0, 16.0), room, Align::Left, (16.0, 400, INK));
        pen.ell(&g.note, left + 16.0, row + 33.0 + base(19.0, 13.0), room, Align::Left, (13.0, 400, MUTE));
        pen.check(Rect::new(right - 36.0, row + 20.0, 20.0, 20.0), 10.0, d.game == Some(i));
    }
    top + height
}
