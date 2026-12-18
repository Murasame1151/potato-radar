//! 帮助: the questions players ask most, one opened at a time under its row. The words are in assets/help.json, asked
use super::*;
use crate::lang::t;

#[derive(Deserialize)]
pub(super) struct Qa {
    pub q: String,
    pub a: String,
}
pub(super) static FAQ: LazyLock<Vec<Qa>> = LazyLock::new(|| serde_json::from_str(include_str!("../../assets/help.json")).unwrap_or_default());

const ROW: f32 = 48.0;
const LINE_H: f32 = 24.0;
const ANSWER: Ink = (15.0, 400, INK);

/// The questions in a card; the one opened (`View::help`) has its answer under it, a paragraph per line of `a`.
pub(super) fn page(pen: &mut Pen, v: &View, y: f32) -> f32 {
    let top = pen.heading(y, "帮助", "点问题看答案");
    let (left, right) = (pen.pane.0, pen.pane.1);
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
