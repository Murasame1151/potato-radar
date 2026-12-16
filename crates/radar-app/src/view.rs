//! The window's content as a draw list: a `Model` in, a `Scene` out, no window needed. Every size and colour was ported
//! from the web UI (removed on 2026-12-15; it is in Git history); where CSS laid text out, the arithmetic is written out here.
#[cfg(test)]
mod shots;
#[cfg(test)]
pub(crate) mod tests;
mod focus;
mod history;
mod parts;
mod pen;
mod playback;
mod review;
mod roster;
mod settings;
mod side;
pub mod stats;
mod update;
use crate::battle::*;
pub use crate::lang::Lang;
use crate::recent::{self, By, Table};
pub use radar_core::plan_a::Mode;
use kit::scene::{Align, Color, Face, IconStyle, Item, Kind, Look, Rect, Scene, TextMeasure, TextStyle};
use kit::scroll::Scroll;
use kit::text::ellipsis;
use pen::*;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::sync::LazyLock;
pub use side::{ALERT_PULSE, mini, pressing, side_color};
pub use stats::{GameRow, Got, Lists};

/// The mini panel.
pub const MINI: (f32, f32) = (260.0, 174.0);
/// Width of the left column.
/// The left column; 220 since 2026-12-16 (user: "能不能加宽窗体+缩短左边的边栏来达到同样的效果", "220加这个").
const SIDE: f32 = 220.0;
/// Room a scrollbar takes; the thumb has 2 left and right of it.
const BAR: f32 = 10.0;
/// Where the tab bar ends: it stays, what is under it scrolls.
const NAV: f32 = 53.0;
/// 战绩 never asks for a taller window than this; the rest of it scrolls. Every other page asks for all of its content.
const STATS_H: f32 = 720.0;

const INK: Color = Color::hex(0x14171a, 1.0);
const MUTE: Color = Color::hex(0x59626b, 1.0);
const LINE: Color = Color::hex(0xe8ebee, 1.0);
const HOVER: Color = Color::hex(0xf0f2f4, 1.0);
const GROUND: Color = Color::hex(0xf6f7f8, 1.0);
const WHITE: Color = Color::hex(0xffffff, 1.0);
const US: Color = Color::hex(0x11603f, 1.0);
const THEM: Color = Color::hex(0xa3282a, 1.0);
const EVEN: Color = Color::hex(0x3d4650, 1.0);
const DEAD: Color = Color::hex(0x9aa2ab, 1.0);
/// A weak score, and the marks that say a player's numbers flatter him.
const WARN: Color = Color::hex(0xbd4312, 1.0);
/// The user's share is done.
const GOLD: Color = Color::hex(0xffc94d, 1.0);
/// 有新版 in the tab bar.
const LINK: Color = Color::hex(0x1f6feb, 1.0);
/// Dealt against due, from far below to far above: red, orange, yellow, green, blue, purple, deep purple. Above
/// that the ground is the rainbow picture.
const BANDS: [u32; 7] = [0xcf3030, 0xe7781b, 0xd9a800, 0x2f9a56, 0x2a7bd6, 0x8a4ed6, 0x47208c];
/// A side with less than this share of its known damage named is drawn faint: much of it cannot be seen from here.
const FAINT: f64 = 0.8;
/// Swings listed before the rest is summed up in one line.
const TOLD: usize = 6;

/// What the hover tips say: crates/radar-app/assets/tips.json, written by Gemini for the user.
static TIPS: LazyLock<HashMap<String, String>> = LazyLock::new(|| serde_json::from_str(include_str!("../assets/tips.json")).unwrap_or_default());

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Icon {
    /// The top quarter of the spinner's ring.
    Spin,
    Tick,
    /// The shackle of a padlock: closed, and swung up out of one side. The body is a `Fill` under it.
    Locked,
    Unlocked,
}
#[derive(Clone, PartialEq, Debug)]
pub struct Style;
impl Look for Style {
    /// Section and place in it: what is redrawn together.
    type Id = (&'static str, usize);
    type Font = ();
    type Icon = Icon;
    type Image = ();
    fn font_files() -> &'static [&'static [u8]] {
        &[include_bytes!("../assets/barlow-500.ttf"), include_bytes!("../assets/barlow-600.ttf"), include_bytes!("../assets/barlow-700.ttf")]
    }
    /// Kanji in a Japanese window are drawn as Japan writes them, Traditional Chinese as Taiwan does.
    fn face((): ()) -> Face {
        let cjk = match crate::lang::now() {
            Lang::Ja => "Yu Gothic UI",
            Lang::Tw => "Microsoft JhengHei UI",
            _ => "Microsoft YaHei UI",
        };
        Face { family: "Barlow", max_weight: 700, fallback: Some((|c| c >= '\u{2e80}', cjk)) }
    }
    fn icon(icon: Icon) -> &'static str {
        match icon {
            Icon::Spin => "M2.611 2.611A5.5 5.5 0 0 1 10.389 2.611",
            Icon::Tick => "M3.8 10.1L8.1 14.2L16 4.2",
            Icon::Locked => "M4.6 8V5A3.4 3.4 0 0 1 11.4 5V8",
            Icon::Unlocked => "M4.6 8V4.2A3.4 3.4 0 0 1 11.2 3.1",
        }
    }
    fn icon_style(icon: Icon) -> IconStyle {
        let (side, stroke) = match icon {
            Icon::Spin => (13.0, 2.0),
            Icon::Tick => (20.0, 2.8),
            Icon::Locked | Icon::Unlocked => (16.0, 1.8),
        };
        IconStyle { view_box: (side, side), stroke, filled: false, miter: true }
    }
    fn image((): ()) -> &'static [u8] {
        include_bytes!("../assets/rainbow.png")
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum Tab {
    #[default]
    Focus,
    Roster,
    Numbers,
    /// 战绩
    Stats,
    History,
    Settings,
}

/// A day (`2026-12-11`) or a battle (`20261211_025530`) as a key that can be copied.
#[derive(Clone, Copy, PartialEq, Eq, Debug, Hash)]
pub struct Key<const N: usize>(pub [u8; N]);
impl<const N: usize> Default for Key<N> {
    fn default() -> Self {
        Key([0; N])
    }
}
pub type Day = Key<10>;
pub type Id = Key<15>;
impl<const N: usize> Key<N> {
    pub fn of(s: &str) -> Self {
        let mut k = [0; N];
        let b = s.as_bytes();
        k[..b.len().min(N)].copy_from_slice(&b[..b.len().min(N)]);
        Key(k)
    }
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.0).unwrap_or("").trim_end_matches('\0')
    }
}

/// What the user has done to the 战绩 page; it outlives a look at a battle and a change of day.
#[derive(Clone, Copy, Default, Debug, PartialEq)]
pub struct Stats {
    /// The day picked, None for the 7-day total; `shown` follows it once the old one has faded.
    pub day: Option<Day>,
    pub shown: Option<Day>,
    /// The per-battle table and the ship table unfolded.
    pub open: [bool; 2],
    pub sort: Option<(By, bool)>,
    /// The column picked in the day chart.
    pub pick: Option<Id>,
    pub rows: Scroll,
    pub ships: Scroll,
    /// The row a battle was opened from: it lights up on the way back.
    pub flash: Option<Id>,
}

/// Seconds since each motion started (infinite: done), and where it started from. Sampled by the app once a frame,
/// so that the page stays a pure function of the view.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fx {
    /// The detail fades out; then the new one comes in block by block, its numbers counting from `from`.
    pub out: f32,
    pub enter: f32,
    /// The bars and the daily lines grow: on a new day, and on coming to the page.
    pub grow: f32,
    /// Banner gap, PR, then the five tiles, before the day changed.
    pub from: [f32; 7],
    /// The day marker: the row it slides from.
    pub marker: f32,
    pub marker_from: f32,
    /// Unfolding: since, and the height it starts from; per table.
    pub fold: [(f32, f32); 2],
    pub pick: f32,
    /// Leaving a page, then entering the next, and which way (1: deeper, −1: back).
    pub leave: f32,
    pub arrive: f32,
    pub dir: f32,
    /// The left column's colour going from `side_from`.
    pub side: f32,
    pub side_from: u32,
    pub flash: f32,
    /// Since the tip showed.
    pub tip: f32,
    /// Since the mini panel's alert changed to a new one.
    pub alert: f32,
}
impl Default for Fx {
    fn default() -> Self {
        let done = f32::INFINITY;
        Fx { out: done, enter: done, grow: done, from: [0.0; 7], marker: done, marker_from: 0.0, fold: [(done, 0.0); 2], pick: done, leave: done, arrive: done, dir: 1.0, side: done, side_from: 0, flash: done, tip: done, alert: done }
    }
}
impl Fx {
    /// Something is still on its way: the window needs frames.
    pub fn moving(&self) -> bool {
        self.out < 0.1 || self.enter < 0.4 || self.grow < 0.56 || self.marker < 0.25 || self.fold.iter().any(|f| f.0 < 0.3) || self.pick < 0.2 || self.leave < 0.16 || self.arrive < 0.24 || self.side < 0.3 || self.flash < 0.8 || self.tip < 0.15 || self.alert < ALERT_PULSE.0
    }
}

/// `name` eased over `d` seconds, `t` seconds in: 0 before, 1 after.
fn ease(name: &str, t: f32, d: f32) -> f32 {
    match t {
        t if t <= 0.0 => 0.0,
        t if t >= d => 1.0,
        t => kit::motion::parse_ease(name).map_or(t / d, |e| e.at(f64::from(t / d)) as f32),
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Toggle {
    Zh,
    Karma,
    Yuyuko,
    /// The full win model (Mode::Full) or the one without extra requests.
    Full,
    Personal,
    /// Looks for a newer release at every start.
    Update,
    /// 匿名统计: each account counted once in the stats release's downloads.
    Stats,
    /// 简约 by the tabs: the roster draws only the key players in full.
    Compact,
}

/// The settings: Chinese ship names, and what an opened player shows.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(default)]
pub struct Prefs {
    pub zh: bool,
    pub karma: bool,
    pub yuyuko: bool,
    /// Which name a map goes by.
    pub maps: Maps,
    pub model: Mode,
    pub personal: bool,
    pub update: bool,
    pub stats: bool,
    pub lang: Lang,
    /// The roster's 简约 version: players with no mark and little pull on one line, ship, name and score
    /// (user, 2026-12-16: "只显示关键人的数据即可，普通人就略过写个pr").
    pub compact: bool,
}
impl Default for Prefs {
    fn default() -> Self {
        // user, 2026-12-12: "默认是请求军团的完整版,带勾选,去掉勾之后才不勾选"
        Self { zh: true, karma: true, yuyuko: true, maps: Maps::Asia, model: Mode::Full, personal: false, update: true, stats: true, lang: Lang::Zh, compact: false }
    }
}

/// What can be pointed at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Tab(Tab),
    /// A player: enemy or not, and the row.
    Player(bool, usize),
    Retry,
    /// A battle of 战绩 or 历史, to open; and the way back from it.
    Open(Id),
    Back,
    /// A row of the day list: a day, or the 7-day total.
    Day(Option<Day>),
    /// A day's heading in the history: to that day's stats.
    DayLink(Day),
    /// A column of the day chart.
    Pick(Id),
    Fold(Table),
    /// A ship table header: sort by it, or back to the default order.
    Sort(Option<By>),
    /// Switches the active account on 战绩 and 历史 when rows from more than one account exist.
    Account,
    /// Asks /recent again after it failed.
    Reload,
    Toggle(Toggle),
    /// One of the three names a map goes by, in 设置.
    Maps(Maps),
    /// One of the three languages, in 设置.
    Lang(Lang),
    /// The project's page on GitHub, in 设置.
    GitHub,
    /// The newest exe over a mirror, offered in 设置 and in the window when an update could not be done.
    Manual,
    /// Starts importing the last 30 days' replays, in 设置.
    Import,
    Export,
    ImportData,
    /// 检查更新 in 设置: looks for a newer release, or opens the window about the one found.
    Check,
    /// The two answers of that window; the second also closes it after a failure.
    UpdateNow,
    UpdateLater,
    /// To the mini panel, and back from it.
    Mini,
    Restore,
    /// One of the game installs in 设置, and the row under them that picks a folder by hand.
    Game(usize),
    GameDir,
    /// Pins the mini panel, so that the mouse goes through it, and frees it again.
    Lock,
    /// 录像回放 (实验): the row in 设置 that picks a replay; the curve of the strip, to drag along; one of its swings.
    Replay,
    Scrub,
    Node(usize),
    /// The scrollbar thumbs of the right pane, the history in it, and the two tables of 战绩.
    PaneBar,
    ListBar,
    RowsBar,
    ShipsBar,
}
impl Hit {
    pub fn is_bar(self) -> bool {
        matches!(self, Hit::PaneBar | Hit::ListBar | Hit::RowsBar | Hit::ShipsBar)
    }
}

#[derive(Clone, Copy, PartialEq, Debug, Default)]
pub enum Update {
    #[default]
    Idle,
    Checking,
    Latest,
    /// The check failed: why.
    Failed(&'static str),
    /// A newer release is known and its window is not open: a battle is on, or the user said later.
    Found,
    /// The window is open: the notes and the two answers; then the download, in bytes so far; then why it failed.
    Asking,
    Loading(u64),
    Broken(&'static str),
}

/// What the user has done to the page, how far round the spinners are (0..1), and the window's client area: its size
/// in DIPs, and pixels per DIP.
#[derive(Clone, Copy, Default)]
pub struct View {
    pub tab: Tab,
    pub open: Option<(bool, usize)>,
    pub hover: Option<Hit>,
    /// Where the pointer has rested long enough for a tip.
    pub tip: Option<(f32, f32)>,
    pub turn: f32,
    /// Where 有新版 is in its breath, 0 to 1.
    pub breath: f32,
    /// Of the right pane, and of the history in it.
    pub pane: Scroll,
    pub list: Scroll,
    pub stats: Stats,
    pub fx: Fx,
    /// The page a battle was opened from: the back link names it.
    pub from: Tab,
    pub prefs: Prefs,
    /// The mini panel is pinned: only its padlock answers.
    pub locked: bool,
    pub update: Update,
    pub size: (f32, f32),
    pub scale: f32,
}

/// Something that scrolls: where it is seen, and how high all of it is.
#[derive(Clone, Copy, PartialEq, Debug)]
pub struct Bar {
    pub area: Rect,
    pub content: f32,
}
impl Bar {
    /// None when `area` shows all of `content`. `at` is made to fit.
    fn new(area: Rect, content: f32, at: &mut Scroll) -> Option<Bar> {
        let bar = Some(Bar { area, content }).filter(|b| b.content - b.area.h >= 0.5);
        Bar::fit(bar, at);
        bar
    }
    pub fn fit(bar: Option<Bar>, at: &mut Scroll) {
        let (view, content) = bar.map_or((0.0, 0.0), |b| (b.area.h, b.content));
        at.fit(view, content);
    }
    pub fn track(&self) -> Rect {
        Rect::new(self.area.right() - BAR, self.area.y, BAR, self.area.h)
    }
}

pub struct Page {
    pub scene: Scene<Style>,
    pub hits: Vec<(Rect, Hit)>,
    /// What has a tip, by its key in `TIPS`; the last one that holds the pointer counts.
    pub tips: Vec<(Rect, &'static str)>,
    pub spinning: bool,
    /// The height the content asks of the window.
    pub wanted: f32,
    pub pane: Option<Bar>,
    pub list: Option<Bar>,
    /// The two tables of 战绩 that scroll on their own while folded.
    pub rows: Option<Bar>,
    pub ships: Option<Bar>,
    /// How tall the two tables of 战绩 are drawn: an unfolding starts from there.
    pub heights: [f32; 2],
}

pub fn page(m: &Model, d: &Lists, v: &View, measure: &dyn TextMeasure) -> Page {
    // a replayed battle has its strip under all of it
    let strip = d.playback.map_or(0.0, |_| playback::STRIP);
    let (w, h) = (v.size.0, v.size.1 - strip);
    let area = Rect::new(SIDE, NAV, w - SIDE, h - NAV);
    let mut pen = Pen::new(v, measure);
    pen.clip = area;
    let content = body(&mut pen, m, d, v, NAV) - NAV + 22.0;
    let mut at = v.pane;
    let pane = Bar::new(area, content, &mut at);
    if pane.is_some() {
        // once more, with the bar taking its room
        pen = Pen::new(v, measure);
        pen.pane.1 -= BAR;
        pen.clip = area;
        pen.section("pane");
        pen.item(Kind::PushClip { rect: area, radius: 0.0 });
        body(&mut pen, m, d, v, NAV - at.offset());
        pen.item(Kind::PopClip);
    }
    pen.clip = Rect::new(0.0, 0.0, w, h);
    if let Some(bar) = &pane {
        pen.section("pane-bar");
        pen.bar(bar, &at, Hit::PaneBar, Color::hex(0xc3c7cd, 1.0));
    }
    // the tab bar stays where it is
    nav(&mut pen, m, d, v, d.playback.is_some());
    // underneath: the ground and the left column
    let mut items = std::mem::take(&mut pen.items);
    pen.section("ground");
    pen.fill(SIDE, 0.0, w - SIDE, h, 0.0, GROUND);
    side::standing(&mut pen, m, h, v.fx);
    pen.items.append(&mut items);
    if let Some(p) = d.playback {
        pen.clip = Rect::new(0.0, 0.0, w, v.size.1);
        playback::strip(&mut pen, p, v, h);
    }
    update::window(&mut pen, d, v);
    pen.bubble(v);
    // 战绩, and a finished battle told in full, are taller than a screen: the window stops growing and the pane scrolls
    let tall = v.tab == Tab::Stats || (v.tab == Tab::Focus && m.review.is_some());
    let wanted = (NAV + content).max(440.0).min(if tall { STATS_H } else { f32::INFINITY }) + strip;
    Page { scene: Scene { height: v.size.1, items: pen.items }, hits: pen.hits, tips: pen.tips, spinning: pen.spinning, wanted, pane, list: pen.list, rows: pen.rows, ships: pen.ships, heights: pen.heights }
}

/// The tab bar over the right pane. A battle opened from 战绩 or 历史 has the way back at the left, and that page is
/// not repeated at the right.
fn nav(pen: &mut Pen, m: &Model, d: &Lists, v: &View, replay: bool) {
    pen.section("nav");
    let (top, narrow) = (16.0, recent::narrow(f64::from(v.size.0 - SIDE - 26.0)));
    let (gap, right_gap) = if narrow { (12.0, 10.0) } else { (22.0, 14.0) };
    let mut x = SIDE + 26.0;
    let back = (m.past.is_some() || replay).then_some((Hit::Back, match v.from {
        Tab::Stats => "← 战绩",
        Tab::Settings => "← 设置",
        _ => "← 历史",
    }));
    let tabs = [(Hit::Tab(Tab::Focus), "重点"), (Hit::Tab(Tab::Roster), "阵容"), (Hit::Tab(Tab::Numbers), "数据")];
    let from = (m.past.is_some() || replay).then_some(Hit::Tab(v.from));
    let links = [(Hit::Mini, "小窗"), (Hit::Tab(Tab::Settings), "设置"), (Hit::Tab(Tab::History), "历史"), (Hit::Tab(Tab::Stats), "战绩")];
    let links: Vec<_> = links.into_iter().filter(|(hit, _)| Some(*hit) != from).collect();
    // the tabs get smaller, down to 15, where they would run into the links at the right (English at 720)
    let found = matches!(v.update, Update::Found | Update::Asking);
    let taken: f32 = links.iter().map(|(_, t)| pen.width(t, choice(15.0, true, false)) + right_gap).sum::<f32>()
        + if found { pen.width("有新版", (15.0, 600, LINK)) } else { 0.0 };
    let wanted: f32 = back.into_iter().chain(tabs).map(|(_, t)| pen.width(t, choice(18.0, true, false)) + gap).sum();
    let size = (18.0 * (v.size.0 - 26.0 - taken - 8.0 - x) / wanted).clamp(15.0, 18.0);
    for (hit, text) in back.into_iter().chain(tabs) {
        let on = hit == Hit::Tab(v.tab);
        let ink = choice(size, on, v.hover == Some(hit));
        let w = pen.width(text, ink);
        pen.text(text, x, top + 4.0 + base(27.0, 18.0), Align::Left, ink);
        if on {
            pen.fill(x, top + 35.0, w, 2.0, 0.0, INK);
        }
        pen.hit(Rect::new(x, top, w, 37.0), hit);
        x += w + gap;
    }
    // 简约 after the tabs while the roster is on show: its name, then a switch (user, 2026-12-16: "做成一个开关样式")
    if v.tab == Tab::Roster {
        let (hit, on) = (Hit::Toggle(Toggle::Compact), v.prefs.compact);
        let ink = (14.0, 500, if on || v.hover == Some(hit) { INK } else { MUTE });
        let named = pen.width("简约", ink);
        let (track, knob) = ((32.0, 18.0), 14.0);
        let r = Rect::new(x, top + 7.5, named + 6.0 + track.0, 22.0);
        pen.text("简约", x, r.y + base(22.0, 14.0), Align::Left, ink);
        let (tx, ty) = (x + named + 6.0, r.y + (r.h - track.1) / 2.0);
        pen.fill(tx, ty, track.0, track.1, track.1 / 2.0, if on { US } else { Color::hex(0xc4cad0, 1.0) });
        let kx = if on { tx + track.0 - 2.0 - knob } else { tx + 2.0 };
        pen.fill(kx, ty + 2.0, knob, knob, knob / 2.0, WHITE);
        pen.hit(r, hit);
        pen.tip(r, "compact");
    }
    if matches!(v.tab, Tab::Stats | Tab::History)
        && let Some(acc) = d.account
    {
        let hovered = v.hover == Some(Hit::Account);
        let ink = (15.0, 500, if hovered { INK } else { MUTE });
        let short = recent::region_short(&acc.region);
        let label = if short.is_empty() { format!("{} ▸", acc.name) } else { format!("{short} · {} ▸", acc.name) };
        let room = (v.size.0 - 26.0 - taken - x).max(0.0);
        if room > 12.0 {
            let w = pen.ell(&label, x, top + 7.25 + base(22.5, 15.0), room, Align::Left, ink);
            if hovered {
                pen.fill(x, top + 7.25 + 21.5, w, 1.0, 0.0, INK);
            }
            let rect = Rect::new(x, top + 7.25, w, 22.5);
            pen.hit(rect, Hit::Account);
            pen.tip(rect, "account");
        }
    }
    let mut x = v.size.0 - 26.0;
    for (hit, text) in links {
        let on = hit == Hit::Tab(v.tab);
        let ink = choice(15.0, on, v.hover == Some(hit));
        let w = pen.width(text, ink);
        pen.text(text, x, top + 7.25 + base(22.5, 15.0), Align::Right, ink);
        pen.hit(Rect::new(x - w, top + 7.25, w, 22.5), hit);
        x -= w + right_gap;
    }
    // 有新版: a release was found and not taken; a click opens the update window, as 检查更新 in 设置 does
    // it breathes, 35 to 100%, unless the pointer is on it (user, 2026-12-16: "新版本的字会呼吸闪动")
    if found {
        let lit = if v.hover == Some(Hit::Check) { 1.0 } else { 0.675 + 0.325 * (v.breath * std::f32::consts::TAU).cos() };
        let ink = (15.0, 600, Color { a: lit, ..LINK });
        pen.spinning = true;
        let w = pen.width("有新版", ink);
        pen.text("有新版", x, top + 7.25 + base(22.5, 15.0), Align::Right, ink);
        let rect = Rect::new(x - w, top + 7.25, w, 22.5);
        pen.hit(rect, Hit::Check);
        pen.tip(rect, "nav_update");
    }
}

/// What is under the tab bar, its top at `y`. Returns its bottom.
fn body(pen: &mut Pen, m: &Model, d: &Lists, v: &View, y: f32) -> f32 {
    pen.section("page");
    let first = pen.items.len();
    let bottom = match v.tab {
        Tab::History if d.history.is_none() && d.recent.is_none() => note(pen, y, "读取历史", true),
        Tab::History => history::history(pen, d, v, y),
        Tab::Stats if d.recent.is_none() => note(pen, y, "读取战绩", true),
        Tab::Stats => stats::page(pen, d, v, y),
        Tab::Settings => settings::settings(pen, d, v, y),
        _ => match &m.battle {
            Some(b) => focus::battle(pen, m, b, d, v, y),
            None => note(pen, y, "进入对局后自动显示", false),
        },
    };
    // going from page to page: the old one slides away and fades, the new one comes in from the other side
    let (fx, dir) = (v.fx, v.fx.dir);
    let (alpha, dx) = if fx.leave < 0.16 {
        let t = ease("power2.in", fx.leave, 0.16);
        (1.0 - t, -16.0 * dir * t)
    } else {
        let t = ease("power2.out", fx.arrive, 0.24);
        (t, 16.0 * dir * (1.0 - t))
    };
    shade(&mut pen.items[first..], alpha, dx, 0.0);
    bottom
}

/// A line in place of a page that has nothing to show yet.
fn note(pen: &mut Pen, y: f32, text: &str, spin: bool) -> f32 {
    let (x, line) = (pen.pane.0 + 2.0, y + 8.0 + 24.0 + base(24.0, 16.0));
    if spin {
        pen.spin(x, line);
    }
    pen.text(text, x + if spin { 21.0 } else { 0.0 }, line, Align::Left, (16.0, 400, MUTE));
    y + 8.0 + 72.0
}
