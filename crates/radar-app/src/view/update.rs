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
