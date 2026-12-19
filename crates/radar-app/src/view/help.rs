use super::*;
use crate::lang::{fmt, t};

#[derive(Deserialize)]
pub(super) struct Qa {
    pub q: String,
    pub a: String,
}
pub(super) static FAQ: LazyLock<Vec<Qa>> = LazyLock::new(|| serde_json::from_str(include_str!("../../assets/help.json")).unwrap_or_default());

const ROW: f32 = 48.0;
const LINE_H: f32 = 24.0;
const ANSWER: Ink = (15.0, 400, INK);
const INPUT_H: f32 = 112.0;

/// Heading ("帮助和反馈" + clickable "反馈 ›"), optional feedback card, and the FAQ card below.
pub(super) fn page(pen: &mut Pen, d: &Lists, v: &View, y: f32) -> f32 {
    pen.section("feedback");
    let (left, right) = (pen.pane.0, pen.pane.1);
    let fb = d.feedback;
    let is_open = fb.is_some_and(|f| f.open);

    // Heading row: title on the left, clickable "反馈 ›" / "收起反馈" entry on the right.
    let line = y + 14.0 + base(25.5, 17.0);
    pen.text("帮助和反馈", left + 2.0, line, Align::Left, (17.0, 600, INK));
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
    let btn_rect = Rect::new(right - ew - 16.0, y + 11.0, ew + 16.0, 30.0);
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

    let mut top = y + 14.0 + 25.5 + 6.0;
    if let Some(f) = fb.filter(|f| f.open) {
        top = feedback_card(pen, f, v, top) + 12.0;
    }

    pen.section("faq");
    let room = right - left - 32.0;
    let answer = |pen: &Pen, a: &str| -> Vec<Vec<String>> { t(a).split('\n').map(|p| wrap(p, room, &|s| pen.wide(s, ANSWER))).collect() };
    let opened = v.help.and_then(|i| FAQ.get(i).map(|qa| (i, answer(pen, &qa.a))));
    let extra = opened.as_ref().map_or(0.0, |(_, ps)| ps.iter().map(|p| p.len() as f32 * LINE_H + 6.0).sum::<f32>() + 10.0);
    pen.fill(left, top, right - left, ROW * FAQ.len() as f32 + extra, 8.0, WHITE);
    let mut y = top;
    for (i, qa) in FAQ.iter().enumerate() {
        let (hit, open) = (Hit::Help(i), v.help == Some(i));
        if i > 0 {
            pen.hairline(left + 16.0, y, right - left - 32.0);
        }
        let r = Rect::new(left, y, right - left, ROW);
        if v.hover == Some(hit) || open {
            pen.fill(r.x, r.y, r.w, r.h, 8.0, HOVER);
        }
        pen.hit(r, hit);
        let line = y + 12.0 + base(24.0, 16.0);
        pen.text(if open { "−" } else { "+" }, right - 16.0, line, Align::Right, (16.0, 500, MUTE));
        pen.ell(&qa.q, left + 16.0, line, room - 24.0, Align::Left, (16.0, 600, INK));
        y += ROW;
        if let Some((_, paragraphs)) = opened.as_ref().filter(|(at, _)| *at == i) {
            for p in paragraphs {
                for l in p {
                    pen.put(l, left + 16.0, y + base(LINE_H, ANSWER.0), Align::Left, ANSWER);
                    y += LINE_H;
                }
                y += 6.0;
            }
            y += 10.0;
        }
    }
    y + 8.0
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
