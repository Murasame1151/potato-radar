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
pub(super) fn told(pen: &mut Pen, v: &View) {
    if !v.told || matches!(v.update, Update::Asking | Update::Loading(_) | Update::Broken(_)) {
        return;
    }
    pen.cover();
    pen.section("told");
    let (w, h) = v.size;
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45, ..INK });
    let height = PAD + 30.0 + 12.0 + 48.0 + 20.0 + 36.0 + PAD;
    let (left, top) = ((w - W) / 2.0, ((h - height) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + W - PAD);
    pen.fill(left, top, W, height, 12.0, WHITE);
    pen.text(&format!("已更新到 v{}", crate::update::running()), x, top + PAD + base(30.0, 20.0), Align::Left, (20.0, 600, INK));
    let at = top + PAD + 30.0 + 12.0;
    pen.ell("「个人修正」已默认打开", x, at + base(24.0, 15.0), right - x, Align::Left, (15.0, 600, THEM));
    pen.ell("不想要可在 设置 → 高级 里关掉", x, at + 24.0 + base(24.0, 15.0), right - x, Align::Left, (15.0, 400, MUTE));
    let (row, ink) = (at + 48.0 + 20.0, (15.0, 600, WHITE));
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
    if !v.share_ask || v.told || matches!(v.update, Update::Asking | Update::Loading(_) | Update::Broken(_)) {
        return;
    }
    pen.cover();
    pen.section("share");
    let (w, h) = v.size;
    pen.fill(0.0, 0.0, w, h, 0.0, Color { a: 0.45, ..INK });
    let say = (15.0, 400, INK);
    // wider than the other windows so that it fits the smallest window (app::MIN, 720 × 400) in every language
    const W: f32 = 560.0;
    let room = W - 2.0 * PAD;
    let paragraphs: Vec<Vec<String>> = SHARE_SAYS.iter().map(|s| wrap(&crate::lang::t(s), room, &|t| pen.wide(t, say))).collect();
    let lines = paragraphs.iter().map(Vec::len).sum::<usize>() as f32;
    let body = 22.0 * lines + 8.0 * (paragraphs.len() - 1) as f32;
    let boxes = [(Toggle::Relay, "收集对局信息帮助进行改进", v.prefs.relay), (Toggle::Stats, "匿名统计", v.prefs.stats)];
    // the modes' boxes under the first, indented as its words are
    let strips = settings::mode_strips(pen, 15.0, room - 32.0);
    let height = PAD + 30.0 + 12.0 + body + 12.0 + 34.0 * (boxes.len() + strips) as f32 + 20.0 + 36.0 + PAD;
    let (left, top) = ((w - W) / 2.0, ((h - height) / 2.0).max(8.0));
    let (x, right) = (left + PAD, left + W - PAD);
    pen.fill(left, top, W, height, 12.0, WHITE);
    pen.text("对局数据上传", x, top + PAD + base(30.0, 20.0), Align::Left, (20.0, 600, INK));
    let mut at = top + PAD + 30.0 + 12.0;
    for (i, lines) in paragraphs.iter().enumerate() {
        let ink = if i == 0 { say } else { (15.0, 400, MUTE) };
        for line in lines {
            pen.put(line, x, at + base(22.0, 15.0), Align::Left, ink);
            at += 22.0;
        }
        at += 8.0;
    }
    at += 4.0;
    for (which, text, on) in boxes {
        let rect = Rect::new(x - 8.0, at - 3.0, right - x + 16.0, 40.0);
        pen.hit(rect, Hit::Toggle(which));
        pen.check(Rect::new(x, at + 7.0, 20.0, 20.0), 2.0, on);
        pen.ell(text, x + 32.0, at + 5.0 + base(24.0, 15.0), right - x - 32.0, Align::Left, choice(15.0, false, v.hover == Some(Hit::Toggle(which))));
        at += 34.0;
        if which == Toggle::Relay {
            settings::modes(pen, x + 32.0, at - 3.0, 15.0, room - 32.0, v);
            at += 34.0 * strips as f32;
        }
    }
    let (row, ink) = (at + 20.0, (15.0, 600, WHITE));
    let wide = pen.width("确定", ink) + 48.0;
    let rect = Rect::new(right - wide, row, wide, 36.0);
    pen.item(Kind::Fill { rect, radius: 6.0, color: if v.hover == Some(Hit::Shared) { EVEN } else { INK } });
    pen.next();
    pen.text("确定", right - wide / 2.0, row + 7.0 + base(22.0, 15.0), Align::Center, ink);
    pen.hit(rect, Hit::Shared);
}
