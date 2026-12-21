//! The right pane's pen: what is drawn, pointed at and explained, and the text arithmetic of CSS.
use super::*;
use crate::lang::t;

/// Where the baseline of a CSS line box lies below its top. The line's main font is Barlow: ascent 1, descent .2,
/// each rounded to a whole pixel by the browser.
pub(super) fn base(line: f32, size: f32) -> f32 {
    let (up, down) = (size.round(), (size * 0.2).round());
    (line - up - down) / 2.0 + up
}

pub(super) struct Pen<'a> {
    pub(super) items: Vec<Item<Style>>,
    pub(super) hits: Vec<(Rect, Hit)>,
    pub(super) tips: Vec<(Rect, &'static str)>,
    pub(super) measure: &'a dyn TextMeasure,
    /// Section and running number of the next item.
    pub(super) id: (&'static str, usize),
    /// Only what lies in here can be pointed at.
    pub(super) clip: Rect,
    /// Left and right edge of what is in the right pane.
    pub(super) pane: (f32, f32),
    /// A hairline: whole pixels, at most 1 DIP.
    pub(super) hair: f32,
    pub(super) scale: f32,
    pub(super) zh: bool,
    pub(super) maps: Maps,
    pub(super) turn: f32,
    pub(super) spinning: bool,
    pub(super) list: Option<Bar>,
    pub(super) rows: Option<Bar>,
    pub(super) ships: Option<Bar>,
    /// The releases listed in the window about an update.
    pub(super) log: Option<Bar>,
    pub(super) heights: [f32; 2],
    /// What a tip says when it is not a key of `TIPS`, by the index in `tips`.
    said: Vec<Option<Said>>,
}

/// A tip of its own words: a sentence, or a title over pairs of label and value. `up`: it opens above its region
/// unless that would go over `floor`.
#[derive(Debug)]
struct Said {
    words: Words,
    up: bool,
    floor: f32,
}
#[derive(Debug)]
pub(super) enum Words {
    Text(String),
    /// With a swatch of the level colour before each label (the colour scale).
    Table(recent::Tip, bool),
}

/// Size, weight and colour of a text.
pub(super) type Ink = (f32, u16, Color);

/// One of several to pick from, as a tab is: the one on show bold and dark, one under the pointer dark.
pub(super) fn choice(size: f32, on: bool, hover: bool) -> Ink {
    (size, if on { 600 } else { 400 }, if on || hover { INK } else { MUTE })
}

impl<'a> Pen<'a> {
    pub(super) fn new(v: &View, measure: &'a dyn TextMeasure) -> Self {
        crate::lang::set(v.prefs.lang);
        let scale = v.scale.max(0.5);
        let left = if is_compact(v.size) { 26.0 } else { SIDE + 26.0 };
        Pen {
            items: Vec::new(),
            hits: Vec::new(),
            tips: Vec::new(),
            measure,
            id: ("", 0),
            clip: Rect::new(0.0, 0.0, v.size.0, v.size.1),
            pane: (left, v.size.0 - 26.0),
            hair: if scale >= 1.0 { scale.floor() / scale } else { 1.0 },
            scale,
            zh: v.prefs.zh,
            maps: v.prefs.maps,
            turn: v.turn,
            spinning: false,
            list: None,
            rows: None,
            ships: None,
            log: None,
            heights: [0.0; 2],
            said: Vec::new(),
        }
    }
    /// What of `r` can be pointed at.
    pub(super) fn seen(&self, r: Rect) -> Option<Rect> {
        let (x, y) = (r.x.max(self.clip.x), r.y.max(self.clip.y));
        Some(Rect::new(x, y, r.right().min(self.clip.right()) - x, r.bottom().min(self.clip.bottom()) - y)).filter(|s| s.w > 0.0 && s.h > 0.0)
    }
    pub(super) fn hit(&mut self, r: Rect, hit: Hit) {
        self.hits.extend(self.seen(r).map(|r| (r, hit)));
    }
    pub(super) fn tip(&mut self, r: Rect, key: &'static str) {
        if let Some(r) = self.seen(r) {
            self.tips.push((r, key));
            self.said.push(None);
        }
    }
    /// Nothing drawn so far answers the pointer any more: what comes next lies over all of it.
    pub(super) fn cover(&mut self) {
        self.hits.clear();
        self.tips.clear();
        self.said.clear();
    }
    /// A tip in its own words; `kind` stands for it where the app asks what the pointer is on.
    pub(super) fn say(&mut self, r: Rect, kind: &'static str, words: Words, up: bool, floor: f32) {
        if let Some(r) = self.seen(r) {
            self.tips.push((r, kind));
            self.said.push(Some(Said { words, up, floor }));
        }
    }
    /// The tip of what the pointer rests on: under it, else above it, else over it. Rows and tags open above.
    pub(super) fn bubble(&mut self, v: &View) {
        let Some((x, y)) = v.tip else { return };
        let Some(i) = self.tips.iter().rposition(|(r, _)| r.contains(x, y)) else { return };
        let (of, key) = self.tips[i];
        let said = self.said[i].take();
        let ink = (15.0, 400, WHITE);
        let (w, h, body) = match said.as_ref().map(|s| &s.words) {
            Some(Words::Table(t, swatch)) => {
                let (w, h) = self.table_size(t, *swatch);
                (w, h, None)
            }
            words => {
                let text = match words {
                    Some(Words::Text(t)) => t.as_str(),
                    _ => match TIPS.get(key) {
                        Some(t) => t.as_str(),
                        None => return,
                    },
                };
                let lines = wrap(&t(text), 270.0, &|t| self.wide(t, ink));
                let wide = lines.iter().map(|l| self.wide(l, ink)).fold(0.0, f32::max);
                (wide + 24.0, 23.0 * lines.len() as f32 + 18.0, Some(lines))
            }
        };
        let x = (of.x + (of.w - w) / 2.0).min(v.size.0 - 8.0 - w).max(8.0);
        let (under, above) = (of.bottom() + 6.0, of.y - 6.0 - h);
        let y = match &said {
            Some(s) if s.up && above >= s.floor => above,
            Some(s) if s.up && under + h <= v.size.1 - 6.0 => under,
            Some(s) if s.up => (v.size.1 - 6.0 - h).max(6.0),
            _ if under + h <= v.size.1 - 6.0 => under,
            _ if above >= 6.0 => above,
            _ => (v.size.1 - 6.0 - h).max(6.0),
        };
        self.section("tip");
        let s = anim::ease_at(&anim::TIP_IN, v.fx.tip, anim::TIP_D);
        let a = anim::ease_at(&anim::MODAL_BG, v.fx.tip, anim::TIP_D);
        self.with_group(0.0, 4.0 * (1.0 - s), 0.97 + 0.03 * s, (x + w / 2.0, y + h / 2.0), a, |pen| {
            pen.fill(x - 1.0, y - 1.0, w + 2.0, h + 2.0, 7.0, Color { a: 0.35, ..WHITE }); // stands out on the dark column too
            pen.fill(x, y, w, h, 6.0, Color::hex(0x1d2228, 1.0));
            match (body, said.map(|s| s.words)) {
                (Some(lines), _) => {
                    for (i, line) in lines.iter().enumerate() {
                        pen.put(line, x + 12.0, y + 9.0 + 23.0 * i as f32 + base(23.0, 15.0), Align::Left, ink);
                    }
                }
                (None, Some(Words::Table(t, swatch))) => pen.table_tip(&t, swatch, x, y, w),
                _ => {}
            }
        });
    }
    /// How wide the labels and the values of a table tip are: of the first pair of each line, then of the second.
    fn table_cols(&self, t: &recent::Tip, swatch: bool) -> [f32; 4] {
        let col = |k: usize, value: bool| {
            let (ink, extra) = if value { ((15.0, 600, WHITE), 0.0) } else { ((15.0, 400, WHITE), if swatch { 16.0 } else { 0.0 }) };
            t.pairs.iter().skip(k).step_by(2).map(|p| self.width(if value { &p.1 } else { &p.0 }, ink) + extra).fold(0.0, f32::max)
        };
        [col(0, false), col(0, true), col(1, false), col(1, true)]
    }
    /// A table tip: its title line, the pairs two to a line, and the note apart.
    pub(super) fn table_size(&self, t: &recent::Tip, swatch: bool) -> (f32, f32) {
        let (label, value) = ((15.0, 400, WHITE), (15.0, 600, WHITE));
        let [l0, v0, l1, v1] = self.table_cols(t, swatch);
        let grid = l0 + 10.0 + v0 + 22.0 + l1 + 10.0 + v1;
        let title = self.width(&t.title, value);
        let note = t.note.map_or(0.0, |n| self.width(n, label));
        let w = grid.max(title.min(340.0 - 24.0)).max(note.min(340.0 - 24.0)) + 24.0;
        let lines = t.note.map_or(0, |n| wrap(&crate::lang::t(n), w - 24.0, &|s| self.wide(s, label)).len());
        let rows = t.pairs.len().div_ceil(2) as f32;
        let h = 18.0 + 23.0 + 11.0 + 23.0 * rows + if lines > 0 { 11.0 + 23.0 * lines as f32 } else { 0.0 };
        (w, h)
    }
    pub(super) fn table_tip(&mut self, t: &recent::Tip, swatch: bool, x: f32, y: f32, w: f32) {
        let (label, value) = ((15.0, 400, Color { a: 0.65, ..WHITE }), (15.0, 600, WHITE));
        let thin = Color { a: 0.2, ..WHITE };
        let (left, inner) = (x + 12.0, w - 24.0);
        self.ell(&t.title, left, y + 9.0 + base(23.0, 15.0), inner, Align::Left, value);
        self.fill(left, y + 9.0 + 28.0, inner, 1.0, 0.0, thin);
        // label, value right-aligned after it, then the second pair
        let [w0, wv0, w1, wv1] = self.table_cols(t, swatch);
        let v0 = left + w0 + 10.0 + wv0;
        let l1 = v0 + 22.0;
        let v1 = l1 + w1 + 10.0 + wv1;
        let top = y + 9.0 + 34.0;
        for (i, (k, val)) in t.pairs.iter().enumerate() {
            let line = top + 23.0 * (i / 2) as f32 + base(23.0, 15.0);
            let (lx, vx) = if i % 2 == 0 { (left, v0) } else { (l1, v1) };
            let mut at = lx;
            if swatch {
                self.fill(lx, line - 11.0, 10.0, 10.0, 2.0, Color::hex(recent::LEVEL_COLORS[i.min(7)], 1.0));
                at += 16.0;
            }
            self.text(k, at, line, Align::Left, label);
            self.text(val, vx, line, Align::Right, value);
        }
        if let Some(note) = t.note {
            let below = top + 23.0 * t.pairs.len().div_ceil(2) as f32 + 5.0;
            self.fill(left, below, inner, 1.0, 0.0, thin);
            for (i, line) in wrap(&crate::lang::t(note), inner, &|s| self.wide(s, label)).iter().enumerate() {
                self.put(line, left, below + 6.0 + 23.0 * i as f32 + base(23.0, 15.0), Align::Left, (15.0, 400, WHITE));
            }
        }
    }
    /// A scrollbar's thumb: the right pane's is a shade darker than those of 战绩 and 历史, as in the prototypes.
    pub(super) fn bar(&mut self, bar: &Bar, at: &Scroll, hit: Hit, color: Color) {
        let Some(t) = at.thumb(bar.track()) else { return };
        self.fill(t.x + 2.0, t.y + 2.0, t.w - 4.0, t.h - 4.0, 3.0, color);
        self.hit(t, hit);
    }
    /// A white card across the pane whose height is known only once its content is drawn: `grow` sets it.
    pub(super) fn card(&mut self, top: f32) -> usize {
        let at = self.items.len();
        self.fill(self.pane.0, top, self.pane.1 - self.pane.0, 0.0, 8.0, WHITE);
        at
    }
    pub(super) fn grow(&mut self, at: usize, h: f32) {
        if let Kind::Fill { rect, .. } = &mut self.items[at].kind {
            rect.h = h;
        }
    }
    /// A tick box of 设置: dark with a tick when `on`.
    pub(super) fn check(&mut self, rect: Rect, radius: f32, on: bool) {
        if on {
            self.item(Kind::Fill { rect, radius, color: INK });
            self.item(Kind::Icon { icon: Icon::Tick, rect, color: WHITE, rotation: 0.0 });
        } else {
            self.item(Kind::Border { rect, radius, color: Color::hex(0x767676, 1.0), width: 1.0 });
        }
        self.next();
    }
    pub(super) fn section(&mut self, name: &'static str) {
        self.id = (name, 0);
    }
    pub(super) fn item(&mut self, kind: Kind<Style>) {
        self.items.push(Item { id: self.id, kind });
    }
    pub(super) fn next(&mut self) {
        self.id.1 += 1;
    }
    /// Wraps `draw` in `PushGroup`/`PopGroup` only when a transform or opacity is actually active.
    pub(super) fn with_group(&mut self, dx: f32, dy: f32, scale: f32, origin: (f32, f32), opacity: f32, draw: impl FnOnce(&mut Self)) {
        let active = opacity < 0.999 || dx.abs() > 0.01 || dy.abs() > 0.01 || (scale - 1.0).abs() > 1e-4;
        if active {
            self.item(Kind::PushGroup { dx, dy, scale, origin, opacity: opacity.clamp(0.0, 1.0) });
            self.next();
        }
        draw(self);
        if active {
            self.item(Kind::PopGroup);
            self.next();
        }
    }
    /// Every text is written in Chinese and drawn and measured in the language of 设置 (`lang::t`); `wide` and `put`
    /// take one already worded.
    pub(super) fn width(&self, text: &str, ink: Ink) -> f32 {
        self.wide(&t(text), ink)
    }
    pub(super) fn wide(&self, text: &str, (size, weight, _): Ink) -> f32 {
        self.measure.width(text, Style::face(()), size, weight)
    }
    /// `y` is the baseline. The kit puts it 0.3806 em below the middle of the line.
    pub(super) fn text(&mut self, text: &str, x: f32, y: f32, align: Align, ink: Ink) {
        self.put(&t(text), x, y, align, ink);
    }
    pub(super) fn put(&mut self, text: &str, x: f32, y: f32, align: Align, (size, weight, color): Ink) {
        self.item(Kind::Text { text: text.into(), x, y: y - 0.3806 * size, align, font: (), size, weight, line_height: 0.0, color });
        self.next();
    }
    /// The same, with letter spacing or a line.
    pub(super) fn styled(&mut self, text: &str, x: f32, y: f32, align: Align, (size, weight, color): Ink, style: TextStyle) {
        self.item(Kind::Styled { text: t(text).into(), x, y: y - 0.3806 * size, align, font: (), size, weight, line_height: 0.0, color, style });
        self.next();
    }
    pub(super) fn fill(&mut self, x: f32, y: f32, w: f32, h: f32, radius: f32, color: Color) {
        self.item(Kind::Fill { rect: Rect::new(x, y, w, h), radius, color });
        self.next();
    }
    /// On the pixel grid, as the browser draws a 1px border.
    pub(super) fn hairline(&mut self, x: f32, y: f32, w: f32) {
        self.fill(x, (y * self.scale).round() / self.scale, w, self.hair, 0.0, LINE);
    }
    /// Text cut with "…" to at most `room`. Returns its width.
    pub(super) fn ell(&mut self, text: &str, x: f32, y: f32, room: f32, align: Align, ink: Ink) -> f32 {
        self.cut(&t(text), x, y, room, align, ink)
    }
    /// The same of a text already worded.
    pub(super) fn cut(&mut self, text: &str, x: f32, y: f32, room: f32, align: Align, ink: Ink) -> f32 {
        let cut = ellipsis(self.measure, text, room, Style::face(()), ink.0, ink.1);
        self.put(&cut, x, y, align, ink);
        self.wide(&cut, ink)
    }
    /// The 13px ring in a line of text with baseline `y`.
    pub(super) fn spin(&mut self, x: f32, y: f32) {
        let rect = Rect::new(x, y - 12.0, 13.0, 13.0);
        self.item(Kind::Border { rect, radius: 6.5, color: Color::hex(0xd4d8dd, 1.0), width: 2.0 });
        self.item(Kind::Icon { icon: Icon::Spin, rect, color: MUTE, rotation: self.turn * 360.0 });
        self.next();
        self.spinning = true;
    }
    /// A heading with a note at its right; `y` is the bottom of what is above. Returns the card's top.
    pub(super) fn heading(&mut self, y: f32, title: &str, note: &str) -> f32 {
        let line = y + 14.0 + base(25.5, 17.0);
        self.text(title, self.pane.0 + 2.0, line, Align::Left, (17.0, 600, INK));
        self.text(note, self.pane.1 - 16.0, line, Align::Right, (15.0, 400, MUTE));
        y + 14.0 + 25.5 + 6.0
    }
    /// A titled card of name, class and figures; the names in `size`. Returns its bottom.
    pub(super) fn list(&mut self, y: f32, title: &str, note: &str, tip: &'static str, size: f32, rows: &[(impl AsRef<str>, impl AsRef<str>, Vec<(String, Color)>)]) -> f32 {
        self.list_inner(y, title, note, tip, size, rows, false)
    }
    /// Like `list`, but `kind` is already worded (e.g. contains raw player names) and is not passed through `lang::t`.
    pub(super) fn list_raw(&mut self, y: f32, title: &str, note: &str, tip: &'static str, size: f32, rows: &[(impl AsRef<str>, impl AsRef<str>, Vec<(String, Color)>)]) -> f32 {
        self.list_inner(y, title, note, tip, size, rows, true)
    }
    fn list_inner(&mut self, y: f32, title: &str, note: &str, tip: &'static str, size: f32, rows: &[(impl AsRef<str>, impl AsRef<str>, Vec<(String, Color)>)], raw_kind: bool) -> f32 {
        let top = self.heading(y, title, note);
        if !rows.is_empty() {
            self.fill(self.pane.0, top, self.pane.1 - self.pane.0, 48.0 * rows.len() as f32, 8.0, WHITE);
        }
        for (i, (name, kind, figures)) in rows.iter().enumerate() {
            let (name, kind) = (name.as_ref(), kind.as_ref());
            let row = top + 48.0 * i as f32;
            let c = row + 24.0 + if i > 0 { self.hair / 2.0 } else { 0.0 }; // the hairline is part of the row
            if i > 0 {
                self.hairline(self.pane.0, row, self.pane.1 - self.pane.0);
            }
            let mut right = self.pane.1 - 16.0;
            for (figure, color) in figures.iter().rev() {
                let ink = (21.0, 600, *color);
                self.text(figure, right, c - 15.75 + base(31.5, 21.0), Align::Right, ink);
                right -= self.width(figure, ink) + 14.0;
            }
            let (x, kind_ink) = (self.pane.0 + 16.0, (16.0, 400, MUTE));
            let fig_left = if figures.is_empty() { self.pane.1 - 16.0 } else { right + 14.0 - 10.0 };
            let avail = (fig_left - x).max(0.0);
            let kind_w = if kind.is_empty() {
                0.0
            } else if raw_kind {
                self.wide(kind, kind_ink)
            } else {
                self.width(kind, kind_ink)
            };
            let room = if kind.is_empty() {
                avail
            } else {
                // Cap kind's reservation so long alert reasons truncate instead of dropping name.
                let usable = (avail - 10.0).max(0.0);
                usable - kind_w.min(usable * 0.5)
            };
            let w = if room > 0.0 && !name.is_empty() {
                self.ell(name, x, c - size * 0.75 + base(size * 1.5, size), room, Align::Left, (size, 600, INK))
            } else {
                0.0
            };
            let kind_x = if w > 0.0 { x + w + 10.0 } else { x };
            let kind_room = (fig_left - kind_x).max(0.0);
            if kind_room > 0.0 && !kind.is_empty() {
                let kind_y = c - 12.0 + base(24.0, 16.0);
                if raw_kind {
                    self.cut(kind, kind_x, kind_y, kind_room, Align::Left, kind_ink);
                } else {
                    self.ell(kind, kind_x, kind_y, kind_room, Align::Left, kind_ink);
                }
            }
        }
        let bottom = top + 48.0 * rows.len() as f32;
        self.tip(Rect::new(self.pane.0, y + 14.0, self.pane.1 - self.pane.0, bottom - y - 14.0), tip);
        bottom
    }
}

/// What was drawn, made `alpha` as opaque and moved by `dx`, `dy`: the toolkit has no layer opacity or transform,
/// so motion is done on the items themselves.
pub(super) fn shade(items: &mut [Item<Style>], alpha: f32, dx: f32, dy: f32) {
    if alpha >= 1.0 && dx == 0.0 && dy == 0.0 {
        return;
    }
    let move_by = |r: &mut Rect| (r.x, r.y) = (r.x + dx, r.y + dy);
    let mut group_depth = 0usize;
    for item in items {
        let a = if group_depth == 0 { alpha } else { 1.0 };
        match &mut item.kind {
            Kind::Fill { rect, color, .. } | Kind::Border { rect, color, .. } | Kind::Icon { rect, color, .. } => {
                if group_depth == 0 {
                    move_by(rect);
                }
                color.a *= a;
            }
            Kind::Text { x, y, color, .. } | Kind::Styled { x, y, color, .. } => {
                if group_depth == 0 {
                    (*x, *y) = (*x + dx, *y + dy);
                }
                color.a *= a;
            }
            Kind::Line { points, color, .. } => {
                if group_depth == 0 {
                    points.iter_mut().for_each(|p| *p = (p.0 + dx, p.1 + dy));
                }
                color.a *= a;
            }
            Kind::Image { rect, opacity, .. } => {
                if group_depth == 0 {
                    move_by(rect);
                }
                *opacity *= a;
            }
            Kind::PushClip { rect, .. } => {
                if group_depth == 0 {
                    move_by(rect);
                }
            }
            Kind::PushGroup { dx: gx, dy: gy, opacity, .. } => {
                if group_depth == 0 {
                    *gx += dx;
                    *gy += dy;
                    *opacity *= alpha;
                }
                group_depth += 1;
            }
            Kind::PopClip => {}
            Kind::PopGroup => {
                group_depth = group_depth.saturating_sub(1);
            }
        }
    }
}

/// `c` goes on the piece before it rather than start a new one: a closing mark, or more of a figure or a Latin word.
pub(super) fn joins(piece: &str, c: char) -> bool {
    "，。：；、）」".contains(c) || c.is_ascii_graphic() && piece.ends_with(|c: char| c.is_ascii_graphic())
}

/// `text` in lines of at most `room`. Figures and Latin words stay whole, and a closing mark stays with the character
/// before it.
pub(super) fn wrap(text: &str, room: f32, width: &dyn Fn(&str) -> f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    let mut piece_start: Option<usize> = None;

    let mut push_piece = |piece: &str| {
        let prev_len = line.len();
        line.push_str(piece);
        if prev_len > 0 && width(&line) > room {
            line.truncate(prev_len);
            lines.push(std::mem::take(&mut line));
            // an English line does not start with the space it broke at
            if piece != " " {
                line.push_str(piece);
            }
        }
    };

    for (i, c) in text.char_indices() {
        if let Some(start) = piece_start {
            if joins(&text[start..i], c) {
                continue;
            }
            push_piece(&text[start..i]);
        }
        piece_start = Some(i);
    }
    if let Some(start) = piece_start {
        push_piece(&text[start..]);
    }
    lines.push(line);
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    fn wrap_ref(text: &str, room: f32, width: &dyn Fn(&str) -> f32) -> Vec<String> {
        let mut pieces: Vec<String> = Vec::new();
        for c in text.chars() {
            let whole = pieces.last().is_some_and(|p| joins(p, c));
            match pieces.last_mut().filter(|_| whole) {
                Some(p) => p.push(c),
                None => pieces.push(c.into()),
            }
        }
        let mut lines = vec![String::new()];
        for p in pieces {
            let line = lines.last_mut().unwrap();
            if !line.is_empty() && width(&(line.clone() + &p)) > room {
                lines.push(if p == " " { String::new() } else { p });
            } else {
                line.push_str(&p);
            }
        }
        lines
    }

    #[test]
    fn wrap_matches_reference_across_scripts_and_edge_cases() {
        let wide = |s: &str| s.chars().map(|c| if c.is_ascii() { 6.0 } else { 10.0 }).sum::<f32>();
        let cases = [
            ("", 40.0),
            ("对局开始，1.20表示", 40.0),
            ("我方50%线", 35.0),
            ("hello world well-known ship", 60.0),
            ("a superlongunbreakableword next", 50.0),
            ("a  b\nc d", 12.0),
            ("line1\nline2", 40.0),
            ("a ", 10.0),
            ("测", 5.0),
            ("中文。", 20.0),
            ("foo。」bar", 35.0),
        ];
        for (text, room) in cases {
            assert_eq!(wrap(text, room, &wide), wrap_ref(text, room, &wide), "text={text:?} room={room}");
        }
    }
}
