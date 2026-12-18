//! The window about a newer release, over whatever page is on show: what changed and the two answers; then the
//! download; then why it failed.
use super::*;

const W: f32 = 420.0;
const PAD: f32 = 24.0;
/// After a failed update, in 设置 and here: the newest exe over a mirror (`Hit::Manual`).
pub(super) const MANUAL: &str = "从加速站下载新版";

pub(super) fn window(pen: &mut Pen, d: &Lists, v: &View) {
    let (Some(r), Update::Asking | Update::Loading(_) | Update::Broken(_)) = (d.release, v.update) else { return };
    pen.cover();
    pen.section("update");
    let (w, h) = v.size;
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45, ..INK });
    let body = match v.update {
        Update::Asking => 24.0 * r.notes.len() as f32,
        Update::Loading(_) => 40.0,
        _ => 48.0,
    };
    let buttons = if matches!(v.update, Update::Loading(_)) { 0.0 } else { 20.0 + 36.0 };
    let height = PAD + 30.0 + 12.0 + body + buttons + PAD;
    let (left, top) = ((w - W) / 2.0, ((h - height) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + W - PAD);
    pen.fill(left, top, W, height, 12.0, WHITE);
    let title = match v.update {
        Update::Asking => format!("发现新版本 v{}", r.version),
        Update::Loading(_) => format!("正在更新到 v{}", r.version),
        _ => "更新没成功".into(),
    };
    pen.text(&title, x, top + PAD + base(30.0, 20.0), Align::Left, (20.0, 600, INK));
    pen.text(&format!("当前 v{}", crate::update::running()), right, top + PAD + 4.0 + base(22.0, 14.0), Align::Right, (14.0, 400, MUTE));
    let at = top + PAD + 30.0 + 12.0;
    let line = |i: usize| at + 24.0 * i as f32 + base(24.0, 15.0);
    match v.update {
        Update::Asking => {
            for (i, note) in r.notes.iter().enumerate() {
                pen.text("·", x, line(i), Align::Left, (15.0, 400, MUTE));
                pen.ell(note, x + 12.0, line(i), right - x - 12.0, Align::Left, (15.0, 400, INK));
            }
        }
        Update::Loading(got) => {
            let mb = |bytes: u64| format!("{:.1}", bytes as f64 / 1e6);
            pen.text(&format!("正在下载 {} / {} MB", mb(got), mb(r.bytes())), x, line(0), Align::Left, (15.0, 400, INK));
            pen.fill(x, at + 34.0, right - x, 6.0, 3.0, LINE);
            pen.fill(x, at + 34.0, (right - x) * (got as f32 / r.bytes().max(1) as f32).min(1.0), 6.0, 3.0, INK);
        }
        Update::Broken(why) => {
            pen.text(why, x, line(0), Align::Left, (15.0, 400, INK));
            pen.text("旧版照常使用，可以稍后再试", x, line(1), Align::Left, (15.0, 400, MUTE));
        }
        _ => {}
    }
    if buttons == 0.0 {
        return;
    }
    // the answer wanted is the dark one at the right; the other is plain text beside it
    let (row, ink) = (at + body + 20.0, (15.0, 600, WHITE));
    let (main, hit) = if v.update == Update::Asking { ("立即更新", Hit::UpdateNow) } else { ("知道了", Hit::UpdateLater) };
    let wide = pen.width(main, ink) + 36.0;
    let rect = Rect::new(right - wide, row, wide, 36.0);
    pen.item(Kind::Fill { rect, radius: 6.0, color: if v.hover == Some(hit) { EVEN } else { INK } });
    pen.next();
    pen.text(main, right - wide / 2.0, row + 7.0 + base(22.0, 15.0), Align::Center, ink);
    pen.hit(rect, hit);
    let (text, hit) = if v.update == Update::Asking { ("以后再说", Hit::UpdateLater) } else { (MANUAL, Hit::Manual) };
    let ink = choice(15.0, false, v.hover == Some(hit));
    let wide = pen.width(text, ink);
    pen.text(text, rect.x - 20.0, row + 7.0 + base(22.0, 15.0), Align::Right, ink);
    pen.hit(Rect::new(rect.x - 20.0 - wide - 8.0, row, wide + 16.0, 36.0), hit);
}

/// Once, at the first start of a version that ticked 个人修正 for those who had it unticked (user, 2026-12-16:
/// "一次性都勾上，在更新通知里标红"): the update window of the old version cannot colour a line, so the new one says it.
/// Likewise once, at the first start of the version that took the lagging friends mod out of every install (user,
/// 2026-12-18: "新版提示一定要加修复了导入黑名单/主播模式导致的游戏卡顿bug…主播模式按钮已关闭，需要的重新打开，用红字").
pub(super) fn told(pen: &mut Pen, v: &View) {
    if !(v.told || v.purged) || matches!(v.update, Update::Asking | Update::Loading(_) | Update::Broken(_)) {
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
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45, ..INK });
    let height = PAD + 30.0 + 12.0 + 24.0 * lines.len() as f32 + 20.0 + 36.0 + PAD;
    let (left, top) = ((w - W) / 2.0, ((h - height) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + W - PAD);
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
}

/// What the window about the author's server says (user, 2026-12-17: "下次更新后直接弹框告诉用户有这回事"), a paragraph each.
pub(super) const SHARE_SAYS: [&str; 3] = [
    "勾着「收集对局信息帮助进行改进」，查过的公开战绩共享缓存、进图加载更快；所选模式打完的局会加密发我这边，只用来调胜率模型，不碰录像和其他文件。",
    "「匿名统计」只记多少人、几点在用，不带名字和账号。",
    "「设置」里随时能改。",
];

/// Once, until it is answered: what goes to the author's server, and the two tick boxes of 设置 that send it, to choose
/// here ("把两个复选框都放在窗口里让用户选"). After the other two windows.
pub(super) fn share(pen: &mut Pen, v: &View) {
    if !v.share_ask || v.told || v.purged || matches!(v.update, Update::Asking | Update::Loading(_) | Update::Broken(_)) {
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
        mode_size: f32,
        btn_gap: f32,
    }
    pen.cover();
    pen.section("share");
    let (w, h) = v.size;
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45, ..INK });
    let boxes = [(Toggle::Relay, "收集对局信息帮助进行改进", v.prefs.relay), (Toggle::Stats, "匿名统计", v.prefs.stats)];
    let wide = (w - 32.0).clamp(560.0, 688.0);
    let full = (w - 16.0).clamp(560.0, 704.0);
    let default = ShareLayout {
        w: 560.0,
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
        let height = l.pad_y + l.title_h + l.title_gap + body + l.after_body + l.box_h * boxes.len() as f32 + 40.0 * strips as f32 + l.btn_gap + 36.0 + l.pad_y;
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
            settings::modes(pen, x + 32.0, at, l.mode_size, room - 32.0, v);
            at += 40.0 * strips as f32;
        }
    }
    let (row, ink) = (at + l.btn_gap, (15.0, 600, WHITE));
    let wide = pen.width("确定", ink) + 48.0;
    let rect = Rect::new(right - wide, row, wide, 36.0);
    pen.item(Kind::Fill { rect, radius: 6.0, color: if v.hover == Some(Hit::Shared) { EVEN } else { INK } });
    pen.next();
    pen.text("确定", right - wide / 2.0, row + 7.0 + base(22.0, 15.0), Align::Center, ink);
    pen.hit(rect, Hit::Shared);
}
