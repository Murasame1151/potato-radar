//! The window's content as a draw list: a `Model` in, a `Scene` out, no window needed. Every size and colour was ported
//! from the web UI (removed on 2026-12-15; it is in Git history); where CSS laid text out, the arithmetic is written out here.
#[cfg(test)]
mod shots;
#[cfg(test)]
pub(crate) mod tests;
mod focus;
mod help;
mod history;
mod notebook;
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
pub use stats::{FeedbackStatus, FeedbackView, GameRow, Got, Lists};

/// The mini panel's default logical size, width bounds (DIPs), and independent scale bounds.
pub const MINI: (f32, f32) = (260.0, 174.0);
pub const MINI_MIN_W: f32 = 220.0;
pub const MINI_MAX_W: f32 = 560.0;
pub const MINI_MIN_SCALE: f32 = 0.7;
pub const MINI_MAX_SCALE: f32 = 2.0;
/// Width of the left column.
/// The left column; 220 since 2026-12-16 (user: "能不能加宽窗体+缩短左边的边栏来达到同样的效果", "220加这个").
const SIDE: f32 = 220.0;
/// Portrait / narrow-strip breakpoint: only below `NARROW_BP` width, or when taller than wide and narrower than
/// `PORTRAIT_BP`, does the left sidebar collapse into a compact top bar and the roster stack vertically.
pub const NARROW_BP: f32 = 640.0;
pub const PORTRAIT_BP: f32 = 720.0;

/// True only for narrow-strip or narrow-portrait windows (`w < 640` or `w < h && w < 720`).
pub fn is_compact(size: (f32, f32)) -> bool {
    size.0 < NARROW_BP || (size.0 < size.1 && size.0 < PORTRAIT_BP)
}
/// Room a scrollbar takes; the thumb has 2 left and right of it.
const BAR: f32 = 10.0;
/// Where the tab bar ends: it stays, what is under it scrolls.
const NAV: f32 = 53.0;
/// Fixed height of the main window on every tab (`12v12` 海猴式 阵容 fits without a scroll bar); taller pages scroll in `v.pane`.
pub const PAGE_H: f32 = 720.0;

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
    Chevron,
}
#[derive(Clone, PartialEq, Debug)]
pub struct Style;
impl Look for Style {
    /// Section and place in it: what is redrawn together.
    type Id = (&'static str, usize);
    type Font = ();
    type Icon = Icon;
    type Image = Picture;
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
            Icon::Chevron => "M6 4L10 8L6 12",
        }
    }
    fn icon_style(icon: Icon) -> IconStyle {
        let (side, stroke) = match icon {
            Icon::Spin => (13.0, 2.0),
            Icon::Tick => (20.0, 2.8),
            Icon::Locked | Icon::Unlocked | Icon::Chevron => (16.0, 1.8),
        };
        IconStyle { view_box: (side, side), stroke, filled: false, miter: true }
    }
    fn image(picture: Picture) -> &'static [u8] {
        match picture {
            Picture::Rainbow => include_bytes!("../assets/rainbow.png"),
            Picture::News(i) => crate::news::bytes(i),
            Picture::WechatTip => include_bytes!("../assets/wechat-tip.png"),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash, Debug)]
pub enum Picture {
    Rainbow,
    /// A picture of the release notes, as `news::picture` numbered it.
    News(u8),
    /// WeChat reward QR code shown on the 帮助/赞赏 Sponsor sub-page.
    WechatTip,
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
    Notebook,
    /// 帮助/赞赏: the questions players ask most, and the sponsor page (`help.rs`)
    Help,
}

#[derive(Clone, Copy, PartialEq, Eq, Debug, Default)]
pub enum HelpTab {
    #[default]
    Help,
    Sponsor,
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
        let mut end = s.len().min(N);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        k[..end].copy_from_slice(&s.as_bytes()[..end]);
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

/// Pre-parsed GSAP ease curves and durations for Scheme A (Snappy Spring).
pub(crate) mod anim {
    use kit::motion::{Ease, parse_ease};
    use std::sync::LazyLock;

    fn parsed(name: &str) -> Ease {
        parse_ease(name).expect("valid GSAP ease")
    }

    pub static PAGE_SLIDE: LazyLock<Ease> = LazyLock::new(|| parsed("back.out(1.15)"));
    pub static PAGE_FADE: LazyLock<Ease> = LazyLock::new(|| parsed("power2.out"));
    pub static PAGE_LEAVE: LazyLock<Ease> = LazyLock::new(|| parsed("power2.in"));
    pub static INDICATOR: LazyLock<Ease> = LazyLock::new(|| parsed("back.out(1.4)"));
    pub static DAY_MARKER: LazyLock<Ease> = LazyLock::new(|| parsed("back.out(1.35)"));
    pub static DRAWER_OPEN: LazyLock<Ease> = LazyLock::new(|| parsed("power3.out"));
    pub static DRAWER_CLOSE: LazyLock<Ease> = LazyLock::new(|| parsed("power2.inOut"));
    pub static MODAL_BG: LazyLock<Ease> = LazyLock::new(|| parsed("power2.out"));
    pub static MODAL_CARD: LazyLock<Ease> = LazyLock::new(|| parsed("back.out(1.35)"));
    pub static TIP_IN: LazyLock<Ease> = LazyLock::new(|| parsed("back.out(1.25)"));
    pub static DATA_CARD: LazyLock<Ease> = LazyLock::new(|| parsed("power3.out"));
    pub static DATA_BAR: LazyLock<Ease> = LazyLock::new(|| parsed("back.out(1.2)"));
    pub static DATA_COUNT: LazyLock<Ease> = LazyLock::new(|| parsed("power2.out"));
    pub static DAY_OUT: LazyLock<Ease> = LazyLock::new(|| parsed("power2.in"));
    pub static SIDE_COLOR: LazyLock<Ease> = LazyLock::new(|| parsed("power2.out"));
    pub static ALERT_PULSE: LazyLock<Ease> = LazyLock::new(|| parsed("power3.out"));

    pub const PAGE_SLIDE_D: f32 = 0.24;
    pub const PAGE_FADE_D: f32 = 0.18;
    pub const PAGE_LEAVE_D: f32 = 0.06;
    pub const INDICATOR_D: f32 = 0.22;
    pub const DAY_MARKER_D: f32 = 0.22;
    pub const DRAWER_OPEN_D: f32 = 0.22;
    pub const DRAWER_CLOSE_D: f32 = 0.18;
    pub const MODAL_BG_D: f32 = 0.16;
    pub const MODAL_CARD_D: f32 = 0.22;
    pub const TIP_D: f32 = 0.16;
    pub const DATA_CARD_D: f32 = 0.24;
    pub const DATA_BAR_D: f32 = 0.28;
    pub const DATA_COUNT_D: f32 = 0.32;
    pub const DAY_OUT_D: f32 = 0.07;
    pub const SIDE_COLOR_D: f32 = 0.28;

    pub(crate) fn ease_at(curve: &LazyLock<Ease>, t: f32, d: f32) -> f32 {
        match t {
            t if t <= 0.0 => 0.0,
            t if t >= d => 1.0,
            t => curve.at(f64::from(t / d)) as f32,
        }
    }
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
    /// Active nav underline glide: seconds since the switch and starting `(x, w)`.
    pub nav: f32,
    pub nav_from: Option<(f32, f32)>,
    /// Segmented mode switch pill glide.
    pub mode: f32,
    pub mode_from: usize,
    /// Help / Sponsor sub-page switch and FAQ category switch.
    pub help_tab: f32,
    pub help_tab_dir: f32,
    pub help_cat: f32,
    pub help_cat_from: usize,
    pub help_cat_dir: f32,
    /// Drawers: roster player detail, FAQ answer, feedback card, notebook tag fold, notebook person panel, release fold.
    pub roster_open: f32,
    pub help_open: f32,
    pub feedback_open: f32,
    pub book_fold: (Option<usize>, f32),
    pub book_open: f32,
    pub release_fold: (Option<usize>, f32),
    /// Modal dialog entrance.
    pub modal: f32,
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
        Fx {
            out: done,
            enter: done,
            grow: done,
            from: [0.0; 7],
            marker: done,
            marker_from: 0.0,
            fold: [(done, 0.0); 2],
            pick: done,
            leave: done,
            arrive: done,
            dir: 1.0,
            nav: done,
            nav_from: None,
            mode: done,
            mode_from: 0,
            help_tab: done,
            help_tab_dir: 1.0,
            help_cat: done,
            help_cat_from: 0,
            help_cat_dir: 1.0,
            roster_open: done,
            help_open: done,
            feedback_open: done,
            book_fold: (None, done),
            book_open: done,
            release_fold: (None, done),
            modal: done,
            side: done,
            side_from: 0,
            flash: done,
            tip: done,
            alert: done,
        }
    }
}
impl Fx {
    /// Something is still on its way: the window needs frames.
    pub fn moving(&self) -> bool {
        self.out < anim::DAY_OUT_D
            || self.enter < 0.42
            || self.grow < 0.56
            || self.marker < anim::DAY_MARKER_D
            || self.fold.iter().any(|f| f.0 < anim::DRAWER_OPEN_D)
            || self.pick < 0.20
            || self.leave < anim::PAGE_LEAVE_D
            || self.arrive < anim::PAGE_SLIDE_D
            || (self.nav_from.is_some() && self.nav < anim::INDICATOR_D)
            || self.mode < anim::INDICATOR_D
            || self.help_tab < anim::PAGE_SLIDE_D.max(anim::INDICATOR_D)
            || self.help_cat < anim::PAGE_SLIDE_D.max(anim::INDICATOR_D)
            || self.roster_open < anim::DRAWER_OPEN_D
            || self.help_open < anim::DRAWER_OPEN_D
            || self.feedback_open < anim::DRAWER_OPEN_D
            || self.book_fold.1 < anim::DRAWER_OPEN_D
            || self.book_open < anim::DRAWER_OPEN_D
            || self.release_fold.1 < 0.20
            || self.modal < anim::MODAL_CARD_D
            || self.side < anim::SIDE_COLOR_D
            || self.flash < 0.75
            || self.tip < anim::TIP_D
            || self.alert < ALERT_PULSE.0
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Toggle {
    Zh,
    Karma,
    Yuyuko,
    /// 主播模式: the names as the streamer mod shows them.
    Streamer,
    /// Uses the new J04 joint win-rate model when on; falls back to legacy win-rate when off (D19 damage estimation stays on).
    NewModel,
    /// The full win model (Mode::Full) or the one without extra requests.
    Full,
    Personal,
    /// Looks for a newer release at every start.
    Update,
    /// 匿名统计: each account counted once in the stats release's downloads.
    Stats,
    Relay,
    /// Whether the battles of one mode go up (`radar_core::upload::MODES`, the same order as `Prefs::uploads`).
    Upload(usize),
}

/// A figure the roster can show beside a player (user, 2026-12-17: "可以把所有的字段都加到可选项目里，反正就五个，让他们自己挑").
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Fig {
    ShipBattles,
    ShipWin,
    ShipDamage,
    Battles,
    Win,
    Xp,
    Pr,
    Solo,
    SameDiv,
    Karma,
    Score,
    Pull,
    /// Known once the battle runs; a dash before.
    Dealt,
    LiveXp,
    Spot,
    Ratio,
    Hp,
}
impl Fig {
    /// In the order the layout page lists them (user, 2026-12-17: "该玩家能拿到的全部信息都作为备选字段").
    pub const ALL: [Fig; 17] = [
        Fig::ShipBattles,
        Fig::ShipWin,
        Fig::ShipDamage,
        Fig::Battles,
        Fig::Win,
        Fig::Xp,
        Fig::Pr,
        Fig::Solo,
        Fig::SameDiv,
        Fig::Karma,
        Fig::Score,
        Fig::Pull,
        Fig::Dealt,
        Fig::LiveXp,
        Fig::Spot,
        Fig::Ratio,
        Fig::Hp,
    ];
    /// The most the roster shows (user, 2026-12-17: "最多五项", then "最多显示六项").
    pub const MOST: usize = 6;
    /// Its name over its column, and in the panel that picks them.
    pub fn name(self) -> &'static str {
        match self {
            Fig::ShipBattles => "船场次",
            Fig::ShipWin => "船胜率",
            Fig::ShipDamage => "船场均",
            Fig::Battles => "总场次",
            Fig::Win => "总胜率",
            Fig::Xp => "经验",
            Fig::Pr => "PR",
            Fig::Solo => "单排",
            Fig::SameDiv => "同排",
            Fig::Karma => "人品",
            Fig::Score => "评分",
            Fig::Pull => "分量",
            Fig::Dealt => "伤害",
            Fig::LiveXp => "局经验",
            Fig::Spot => "点亮",
            Fig::Ratio => "表现",
            Fig::Hp => "血量",
        }
    }
    /// What the panel says it is.
    pub fn long(self) -> &'static str {
        match self {
            Fig::ShipBattles => "单船场次",
            Fig::ShipWin => "本船综合胜率",
            Fig::ShipDamage => "单船场均",
            Fig::Battles => "账号场次",
            Fig::Win => "账号胜率",
            Fig::Xp => "平均经验",
            Fig::Pr => "账号PR",
            Fig::Solo => "账号单排胜率",
            Fig::SameDiv => "账号同排胜率",
            Fig::Karma => "人品",
            Fig::Score => "评分",
            Fig::Pull => "分量",
            Fig::Dealt => "本局伤害",
            Fig::LiveXp => "本局经验",
            Fig::Spot => "点亮伤害",
            Fig::Ratio => "本局表现",
            Fig::Hp => "剩余血量",
        }
    }
}

/// A band of the mini panel under its head (user, 2026-12-17: "悬浮窗也做成可以自选显示拖动的"; "加个组队队友实时打出的
/// 伤害"; "结算之后也有修正"; "时间比分不需要，加上为什么跳的字段").
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub enum Band {
    /// The enemy ship worth most to sink, and the next.
    Target1,
    Target2,
    /// 还得打: the damage line by the chance now, the band its progress.
    Goal,
    /// The most pressing alert, red.
    Alert,
    /// The user's division mates, each his damage on the colour of his showing.
    Mate1,
    Mate2,
    /// 我的纸面分量 / 车队纸面分量 (全队要我扛 before).
    Carry,
    /// 为什么跳: the newest swing and what caused it.
    Why,
}
impl Band {
    pub const ALL: [Band; 8] = [Band::Target1, Band::Target2, Band::Goal, Band::Alert, Band::Mate1, Band::Mate2, Band::Carry, Band::Why];
    /// The most bands under the head.
    pub const MOST: usize = 6;
    /// A target's band is taller: its name is larger.
    pub fn height(self) -> f32 {
        if matches!(self, Band::Target1 | Band::Target2) { 31.0 } else { 26.0 }
    }
}
/// The mini panel's bands as they were before they could be picked.
pub const BANDS_MINI: [Option<Band>; Band::MOST] = [Some(Band::Target1), Some(Band::Target2), Some(Band::Goal), Some(Band::Alert), None, None];
/// The mini panel's size for its bands: the head (44), each band and the gap of 2 over it, 4 round the edge (174 for
/// the four of old).
pub fn mini_size(bands: &[Option<Band>; Band::MOST]) -> (f32, f32) {
    (MINI.0, 4.0 + 44.0 + bands.iter().flatten().map(|b| 2.0 + b.height()).sum::<f32>() + 4.0)
}

/// The roster's layout, in `layout.json` beside ui.json: the layout page (`/layout` of the local server, a plain web
/// page, user 2026-12-17: "都不用写套壳了，就是一个网页") writes it, the window reads it and the 自定义 / 海猴式 tabs.
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Debug)]
#[serde(default)]
pub struct Layout {
    pub ape: bool,
    /// Slot k: line one for 0–2, line two for 3–5, left to right.
    #[serde(deserialize_with = "any_figs")]
    pub figs: [Option<Fig>; Fig::MOST],
    /// The six once the battle runs (`Prefs::shown`); none in a layout.json from before, which shows `figs` then too.
    #[serde(deserialize_with = "some_figs", skip_serializing_if = "Option::is_none")]
    pub figs_live: Option<[Option<Fig>; Fig::MOST]>,
    /// The mini panel's bands, top down; a layout.json from before has the four of old.
    #[serde(deserialize_with = "any_bands")]
    pub mini: [Option<Band>; Band::MOST],
    /// Divisions together on top (`Prefs::together`); none in a layout.json from before, unpicked defaults to true.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub group: Option<bool>,
}
impl Default for Layout {
    fn default() -> Self {
        Self { ape: true, figs: FIGS, figs_live: None, mini: BANDS_MINI, group: None }
    }
}
/// As `any_figs`; null (or anything not a list) is none picked.
fn some_figs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Option<[Option<Fig>; Fig::MOST]>, D::Error> {
    let saved = serde_json::Value::deserialize(d)?;
    Ok(saved.as_array().map(|s| std::array::from_fn(|i| s.get(i).and_then(|v| Fig::deserialize(v).ok()))))
}
/// As `any_figs`, the bands picked closed up: a name this version does not know is left out.
fn any_bands<'de, D: serde::Deserializer<'de>>(d: D) -> Result<[Option<Band>; Band::MOST], D::Error> {
    let saved: Vec<Band> = Vec::<serde_json::Value>::deserialize(d)?.iter().filter_map(|v| Band::deserialize(v).ok()).collect();
    Ok(std::array::from_fn(|i| saved.get(i).copied()))
}
impl Layout {
    pub const FILE: &str = "layout";
    /// From `layout.json`; None when there is none yet (or it is no JSON at all).
    pub fn read() -> Option<Self> {
        kit::platform::read(&radar_core::data::dir(), Self::FILE, |text| serde_json::from_str(text).ok())
    }
    pub fn write(self) -> std::io::Result<()> {
        let text = serde_json::to_string(&self).map_err(std::io::Error::other)?;
        kit::platform::write_atomic(&radar_core::data::dir(), Self::FILE, &text)
    }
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
    /// Display J04 win-rate when portable joint model is active; off falls back to legacy win-rate (D19 stays on).
    pub new_win_model: bool,
    pub update: bool,
    pub stats: bool,
    /// The shared stats cache: asked first, fed what this computer fetched, a check now and then between battles
    pub relay: bool,
    pub lang: Lang,
    /// The window about what goes to the author's server has been answered; till then neither 收集对局信息帮助进行改进
    /// nor 匿名统计 sends anything (user, 2026-12-17: "下次更新后直接弹框告诉用户有这回事"). Off in a ui.json from before it.
    pub share_asked: bool,
    /// The modes whose battles go up, in the order of `radar_core::upload::MODES` (random, ranked, clan, operations);
    /// with 收集对局信息帮助进行改进 only (user, 2026-12-17: "上传按各个模式区分，让玩家分别打勾选择"). All on in a
    /// ui.json from before them.
    pub uploads: [bool; 4],
    /// The roster 海猴式: divisions where their classes put them, each marked by a numbered chip, everyone on two lines.
    /// Off, it is 自定义: divisions together on top, the key players on two lines and the rest on one (user,
    /// 2026-12-17: "就是简约那个开关，切换会海猴式还是自定义的自适应式面板").
    /// Kept in `layout.json` (`Layout`); a ui.json from before it still has it, read once for the first layout.json.
    #[serde(skip_serializing)]
    pub ape: bool,
    /// The roster's figures beside each player, three on line one and three on line two; in `layout.json` as `ape`.
    #[serde(deserialize_with = "any_figs", skip_serializing)]
    pub figs: [Option<Fig>; Fig::MOST],
    /// The mini panel's bands (`Layout::mini`), never in ui.json.
    #[serde(skip)]
    pub mini: [Option<Band>; Band::MOST],
    /// `Layout::group`, never in ui.json.
    #[serde(skip)]
    pub group: Option<bool>,
    /// `Layout::figs_live`, never in ui.json.
    #[serde(skip)]
    pub figs_live: Option<[Option<Fig>; Fig::MOST]>,
    /// 主播模式: every name the streamer mod hides drawn as it shows it, `Player_007` (user, 2026-12-17: "对齐那个mod即可";
    pub streamer: bool,
}
impl Prefs {
    /// The six beside each player: once the battle runs, those picked for it (user, 2026-12-17: "不能开打前和开打后显示
    /// 不同的信息吗"), or those for before it when none were.
    pub fn shown(&self, live: bool) -> [Option<Fig>; Fig::MOST] {
        if live { self.figs_live.unwrap_or(self.figs) } else { self.figs }
    }
    /// Divisions together on top with a bar in their colour, or where their classes put them with a numbered chip
    /// (user, 2026-12-17: "自选界面里还可以选择是否把组队的放在一起显示"); unpicked defaults to grouped (`true`) in
    /// both 自定义 and 海猴式 (user, 2026-12-21: "海猴式默认车队还是放在一起显示的").
    pub fn together(&self) -> bool {
        self.group.unwrap_or(true)
    }
}
/// The figures as saved, however many there were (a ui.json from when five was the most has five): cut or padded to
/// `MOST`; a name this version does not know (from a newer one) is an empty slot.
fn any_figs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<[Option<Fig>; Fig::MOST], D::Error> {
    let saved = Vec::<serde_json::Value>::deserialize(d)?;
    Ok(std::array::from_fn(|i| saved.get(i).and_then(|v| Fig::deserialize(v).ok())))
}
impl Default for Prefs {
    fn default() -> Self {
        // user, 2026-12-12: "默认是请求军团的完整版,带勾选,去掉勾之后才不勾选"; 2026-12-16: "下版本发版默认把个人修正勾上吧"
        Self {
            zh: true,
            karma: true,
            yuyuko: true,
            maps: Maps::Asia,
            model: Mode::Full,
            personal: true,
            new_win_model: true,
            update: true,
            stats: true,
            relay: true,
            lang: Lang::Zh,
            share_asked: false,
            uploads: [true; 4],
            ape: true,
            figs: FIGS,
            mini: BANDS_MINI,
            group: None,
            figs_live: None,
            streamer: false,
        }
    }
}
/// What the roster shows before the user picks (user, 2026-12-17: "开打前默认这几项").
/// The sixth, 账号场次, is where the 中轴 roster had it, before the account's win rate.
pub const FIGS: [Option<Fig>; Fig::MOST] =
    [Some(Fig::ShipBattles), Some(Fig::ShipWin), Some(Fig::ShipDamage), Some(Fig::Battles), Some(Fig::Win), Some(Fig::Xp)];

/// A global hotkey binding (Win32 `MOD_*` flags + virtual key code).
#[derive(Serialize, Deserialize, Clone, Copy, PartialEq, Eq, Debug)]
pub struct HotkeyBind {
    pub modifiers: u32,
    pub vk: u32,
}
impl HotkeyBind {
    pub fn format(self) -> String {
        let mut parts = Vec::new();
        if self.modifiers & 0x0002 != 0 {
            parts.push("Ctrl");
        }
        if self.modifiers & 0x0001 != 0 {
            parts.push("Alt");
        }
        if self.modifiers & 0x0004 != 0 {
            parts.push("Shift");
        }
        if self.modifiers & 0x0008 != 0 {
            parts.push("Win");
        }
        let key = match self.vk {
            0x08 => "Backspace".into(),
            0x09 => "Tab".into(),
            0x0D => "Enter".into(),
            0x1B => "Esc".into(),
            0x20 => "Space".into(),
            0x21 => "PgUp".into(),
            0x22 => "PgDn".into(),
            0x23 => "End".into(),
            0x24 => "Home".into(),
            0x25 => "Left".into(),
            0x26 => "Up".into(),
            0x27 => "Right".into(),
            0x28 => "Down".into(),
            0x2D => "Ins".into(),
            0x2E => "Del".into(),
            0x70..=0x87 => format!("F{}", self.vk - 0x6F),
            0x30..=0x39 | 0x41..=0x5A => String::from(self.vk as u8 as char),
            0x60..=0x69 => format!("Num{}", self.vk - 0x60),
            0xC0 => "`".into(),
            0xBD => "-".into(),
            0xBB => "=".into(),
            0xDB => "[".into(),
            0xDD => "]".into(),
            0xDC => "\\".into(),
            0xBA => ";".into(),
            0xDE => "'".into(),
            0xBC => ",".into(),
            0xBE => ".".into(),
            0xBF => "/".into(),
            _ => format!("VK_{:02X}", self.vk),
        };
        parts.push(&key);
        parts.join("+")
    }
}

/// What can be pointed at.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Hit {
    Tab(Tab),
    /// Overflow `···` menu in the nav bar, and its full-window dismiss backdrop.
    NavMore,
    NavDismiss,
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
    /// Switches the active battle mode (随机 / 排位 / 军团战) on 战绩 and 历史.
    Mode(recent::BattleMode),
    /// Switches the active account on 战绩 and 历史 when rows from more than one account exist.
    Account,
    /// Asks /recent again after it failed.
    Reload,
    Toggle(Toggle),
    /// 界面设置 by the roster's tabs: the layout page in the browser.
    Figs,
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
    /// Closes the one-time window that says 个人修正 is now on.
    Told,
    /// 确定 of the one-time window about what goes to the author's server.
    Shared,
    /// Toggle the independent mini window, bring the main window forward from it, or close it.
    Mini,
    MiniClose,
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
    /// the user's own, ＋记一条, one of his lines to say anew or take away (newest first), and 展开全部 / 收起.
    NoteTag(usize),
    NoteMake,
    NoteAdd,
    NoteEdit(usize),
    NoteDel(usize),
    NoteAll,
    /// 小本本's page: someone in section `0` (最近) or `1 + i` (foldable section `i`), opened under his row or closed;
    /// 导入好友分组; foldable section header; delete a tag group; delete a person from his opened panel.
    Book(usize, u64),
    BookFold(usize),
    BookDropTag(usize),
    BookDropPerson,
    Contacts,
    WatchList,
    /// A question of 帮助, opened under its row or closed, and its top-level category pill.
    Help(usize),
    HelpCat(usize),
    /// 帮助/赞赏: switch between 帮助 and 赞赏 sub-pages, and open the Afdian or Buy Me a Coffee page.
    HelpTab(HelpTab),
    SponsorAfdian,
    SponsorBmc,
    /// 帮助和反馈: the 反馈 entry, multi-line input box, send and cancel buttons.
    Feedback,
    FeedbackInput,
    FeedbackSend,
    FeedbackCancel,
    /// 导入好友分组's groups read from the game, one to tick (`View::pick`; `Pick` above is 阵容's), and 导入选中的; the window that asks
    /// before the mod goes into the game: 装 and 不装.
    Group(usize),
    MapTag(usize),
    PickTarget(usize, usize),
    PickTargetCustom(usize),
    Take,
    ModYes,
    ModNo,
    /// 设置's 删除 mod beside 主播模式: the friends mod out of every build, 主播模式 off.
    DropMod,
    /// The scrollbar thumbs of the right pane, the history in it, the two tables of 战绩, the release log, and the left sidebar.
    PaneBar,
    ListBar,
    RowsBar,
    ShipsBar,
    LogBar,
    SideBar,
    /// Global UI scale percentage (80, 90, 100, 110) in 设置.
    UiScale(u8),
    /// Global hotkey recorder and clear buttons in 设置 (0 = toggle overlay, 1 = switch Focus/Roster).
    HotkeyRecord(usize),
    HotkeyClear(usize),
    /// Release log dialogs: toggle row `i`, toggle all, open GitHub releases, close after-update dialog.
    Release(usize),
    FoldAll,
    Releases,
    Seen,
}
impl Hit {
    pub fn is_bar(self) -> bool {
        matches!(self, Hit::PaneBar | Hit::ListBar | Hit::RowsBar | Hit::ShipsBar | Hit::LogBar | Hit::SideBar)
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
    /// The new exe is in place, waiting for the current battle to end before restarting; `true` while its notice is open.
    Waiting(bool),
}

/// What the user has done to the page, how far round the spinners are (0..1), and the window's client area: its size
/// in DIPs, and pixels per DIP.
#[derive(Clone, Copy, Default)]
pub struct View {
    pub tab: Tab,
    pub open: Option<(bool, usize)>,
    /// 小本本's page: whether the opened player's lines are all on show (opened person and open sections live in `Radar` / `Lists`).
    pub note_all: bool,
    /// 帮助: the question opened, the active category, and the active sub-page (帮助 / 赞赏).
    pub help: Option<usize>,
    pub help_cat: usize,
    pub help_tab: HelpTab,
    /// 导入好友分组: the groups ticked, a bit each by their place in `Lists::found`; the window asking whether the
    /// mod may go into the game is open, and for which of the two that use it.
    pub pick: u32,
    /// WatchList import: which row currently has its target-tag selector expanded.
    pub map_open: Option<usize>,
    pub mod_ask: Option<Ask>,
    pub hover: Option<Hit>,
    /// Where the pointer has rested long enough for a tip.
    pub tip: Option<(f32, f32)>,
    pub turn: f32,
    /// Where 有新版 is in its breath, 0 to 1.
    pub breath: f32,
    /// Of the right pane, and of the history in it, and of the left sidebar.
    pub pane: Scroll,
    pub list: Scroll,
    pub side: Scroll,
    pub nav_menu: bool,
    pub ui_scale: f32,
    pub capturing_hotkey: Option<usize>,
    pub hotkeys: [Option<HotkeyBind>; 2],
    pub hotkey_conflict: [bool; 2],
    pub stats: Stats,
    /// Active battle mode shared by 战绩 and 历史; session-only.
    pub mode: recent::BattleMode,
    pub fx: Fx,
    /// The page a battle was opened from: the back link names it.
    pub from: Tab,
    pub prefs: Prefs,
    /// Whether the independent mini window is currently open.
    pub mini_open: bool,
    /// The mini panel is pinned: only its padlock answers.
    pub locked: bool,
    pub update: Update,
    /// The one-time window that says 个人修正 is now on is open (`update::told`).
    pub told: bool,
    /// The same window, saying in red that the lagging friends mod is mended and 主播模式 off (`Radar::purge_mods`).
    pub purged: bool,
    /// The one-time window about what goes to the author's server is open (`update::share`).
    pub share_ask: bool,
    /// Release log dialog state: bit `i` = release row `i` open (row 0 newest), list scroll, after-update previous version.
    pub fold: u64,
    pub log: Scroll,
    pub news: Option<&'static str>,
    pub size: (f32, f32),
    pub scale: f32,
    /// Previous frame's scrollbar presence: lets `page()` lay out at the narrowed width in one pass.
    pub bar_hint: bool,
}

/// Which section of 小本本 a row belongs to, by stable key rather than its current index.
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum BookSec {
    Recent,
    Tag(String),
    Untagged,
}
impl BookSec {
    pub(crate) fn from_section(key: Option<String>) -> Self {
        match key {
            Some(tag) => Self::Tag(tag),
            None => Self::Untagged,
        }
    }
    pub(crate) fn matches(&self, key: &Option<String>) -> bool {
        match (self, key) {
            (Self::Tag(a), Some(b)) => a == b,
            (Self::Untagged, None) => true,
            _ => false,
        }
    }
}

/// Who opens the shared confirm window (`notebook::ask_mod`, `View::mod_ask`):
/// putting the friends mod in for 小本本 or 主播模式, or confirming a delete in 小本本.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum Ask {
    Notes,
    Streamer,
    DropTag,
    DropPerson(u64),
}

pub(crate) use history::{active_mode, hist_rows, mode_segments, Entry};
pub(crate) use stats::stats_mode_segments;
pub(crate) use notebook::RECENT as NOTEBOOK_RECENT;
pub(crate) use notebook::section_keys as notebook_sections;
pub(crate) use notebook::target_choices as watchlist_target_choices;
pub(crate) use update::{before_entries, news_entries};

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
    #[cfg_attr(not(test), allow(dead_code))]
    pub wanted: f32,
    pub pane: Option<Bar>,
    /// Whether the right pane committed to a vertical scrollbar (feed back into `View::bar_hint`).
    pub has_bar: bool,
    pub list: Option<Bar>,
    /// The two tables of 战绩 that scroll on their own while folded.
    pub rows: Option<Bar>,
    pub ships: Option<Bar>,
    /// The release list in the update / after-update dialog.
    pub log: Option<Bar>,
    /// The left sidebar scrollbar when content exceeds short window height.
    pub side: Option<Bar>,
    /// How tall the two tables of 战绩 are drawn: an unfolding starts from there.
    pub heights: [f32; 2],
    /// Drawn `(x, w)` of the active nav tab underline (if an underlined tab is active).
    pub nav_bar: Option<(f32, f32)>,
}

pub fn page(m: &Model, d: &Lists, v: &View, measure: &dyn TextMeasure) -> Page {
    crate::battle::streamer(m, v.prefs.streamer);
    // a replayed battle has its strip under all of it
    let strip = d.playback.map_or(0.0, |_| playback::STRIP);
    let (w, h) = (v.size.0, v.size.1 - strip);
    let compact = is_compact(v.size);
    let pane_left = if compact { 0.0 } else { SIDE };
    let content_top = NAV + if compact { side::compact_h(m) } else { 0.0 };
    let area = Rect::new(pane_left, content_top, w - pane_left, (h - content_top).max(0.0));
    let draw_body = |offset: f32, narrow: bool| {
        let mut pen = Pen::new(v, measure);
        pen.clip = area;
        let content = if narrow {
            pen.pane.1 -= BAR;
            pen.section("pane");
            pen.item(Kind::PushClip { rect: area, radius: 0.0 });
            let start = content_top - offset;
            let content = body(&mut pen, m, d, v, start) - start + 22.0;
            pen.item(Kind::PopClip);
            content
        } else {
            body(&mut pen, m, d, v, content_top) - content_top + 22.0
        };
        (pen, content)
    };
    // Measure once when `bar_hint` matches reality; only re-run when scrollbar presence or clamped offset changes.
    let (mut pen, pane, at) = if v.bar_hint {
        let tried = v.pane.offset();
        let (narrow, content) = draw_body(tried, true);
        let mut at = v.pane;
        let pane = Bar::new(area, content, &mut at);
        if pane.is_some() {
            let offset = at.offset();
            let pen = if offset == tried { narrow } else { draw_body(offset, true).0 };
            (pen, pane, at)
        } else {
            // Re-check at full width so non-scrolling frames keep full width, and rare
            // full-overflow / narrow-fit cases match the 2-pass layout by committing to narrow.
            let (full, full_content) = draw_body(0.0, false);
            let mut full_at = v.pane;
            if Bar::new(area, full_content, &mut full_at).is_some() {
                let pen = if tried == 0.0 { narrow } else { draw_body(0.0, true).0 };
                (pen, None, at)
            } else {
                (full, None, full_at)
            }
        }
    } else {
        let (full, content) = draw_body(0.0, false);
        let mut at = v.pane;
        let mut pane = Bar::new(area, content, &mut at);
        if pane.is_some() {
            // Commit to narrowed width even if narrowing makes it fit (e.g. Roster crossing ROOMY).
            let tried = at.offset();
            let (narrow, content) = draw_body(tried, true);
            at = v.pane;
            pane = Bar::new(area, content, &mut at);
            let offset = if pane.is_some() { at.offset() } else { 0.0 };
            let pen = if offset == tried { narrow } else { draw_body(offset, true).0 };
            (pen, pane, at)
        } else {
            (full, pane, at)
        }
    };
    pen.clip = Rect::new(0.0, 0.0, w, h);
    if let Some(bar) = &pane {
        pen.section("pane-bar");
        pen.bar(bar, &at, Hit::PaneBar, Color::hex(0xc3c7cd, 1.0));
    }
    // the tab bar stays where it is
    let (_, overflow, more_rect, nav_bar) = nav(&mut pen, m, d, v, d.playback.is_some());
    // underneath: the ground and the left column (or compact top summary bar)
    let mut items = std::mem::take(&mut pen.items);
    pen.section("ground");
    pen.fill(pane_left, 0.0, w - pane_left, h, 0.0, GROUND);
    let side_bar = if compact {
        side::compact_bar(&mut pen, m, w, NAV, v.fx, v.prefs.new_win_model);
        None
    } else {
        side::standing(&mut pen, m, h, v, v.fx)
    };
    pen.items.append(&mut items);
    if v.nav_menu && !overflow.is_empty() && let Some(anchor) = more_rect {
        nav_menu(&mut pen, anchor, &overflow, v);
    }
    if let Some(p) = d.playback {
        pen.clip = Rect::new(0.0, 0.0, w, v.size.1);
        playback::strip(&mut pen, p, v, h);
    }
    update::window(&mut pen, d, v);
    update::news(&mut pen, d, v);
    update::told(&mut pen, v);
    update::share(&mut pen, v);
    notebook::ask_mod(&mut pen, d, v);
    pen.bubble(v);
    let wanted = PAGE_H + strip;
    let has_bar = pane.is_some();
    Page { scene: Scene { height: v.size.1, items: pen.items }, hits: pen.hits, tips: pen.tips, spinning: pen.spinning, wanted, pane, has_bar, list: pen.list, rows: pen.rows, ships: pen.ships, log: pen.log, side: side_bar, heights: pen.heights, nav_bar }
}

/// The tab bar over the right pane. A battle opened from 战绩 or 历史 has the way back at the left, and that page is
/// not repeated at the right. Returns `(figs_here, overflow_links, more_button_rect, nav_bar)`.
fn nav(pen: &mut Pen, m: &Model, d: &Lists, v: &View, replay: bool) -> (bool, Vec<(Hit, String)>, Option<Rect>, Option<(f32, f32)>) {
    pen.section("nav");
    let compact = is_compact(v.size);
    let narrow = compact || recent::narrow(f64::from(v.size.0 - SIDE - 26.0));
    let top = 16.0;
    let (gap, right_gap) = if narrow { (10.0, 8.0) } else { (22.0, 14.0) };
    let start_x = if compact { 26.0 } else { SIDE + 26.0 };
    let right_edge = v.size.0 - 26.0;
    let avail = (right_edge - start_x).max(0.0);
    let back = (m.past.is_some() || replay).then_some((Hit::Back, match v.from {
        Tab::Stats => "← 战绩",
        Tab::Settings => "← 设置",
        _ => "← 历史",
    }));
    let tabs = [(Hit::Tab(Tab::Focus), "重点"), (Hit::Tab(Tab::Roster), "阵容"), (Hit::Tab(Tab::Numbers), "数据")];
    let left_items: Vec<(Hit, &str)> = back.into_iter().chain(tabs).collect();
    let from = (m.past.is_some() || replay).then_some(Hit::Tab(v.from));
    let mini_label = if v.mini_open { "关小窗" } else { "小窗" };
    let mut all_links: Vec<(Hit, &str)> = vec![(Hit::Mini, mini_label)];
    if v.mini_open {
        all_links.push((Hit::Lock, if v.locked { "解锁" } else { "锁定" }));
    }
    all_links.extend([
        (Hit::Tab(Tab::Settings), "设置"),
        (Hit::Tab(Tab::History), "历史"),
        (Hit::Tab(Tab::Stats), "战绩"),
        (Hit::Tab(Tab::Notebook), "小本本"),
        (Hit::Tab(Tab::Help), "帮助/赞赏"),
    ]);
    let mut shown_links: Vec<(Hit, &str)> = all_links.into_iter().filter(|(hit, _)| Some(*hit) != from).collect();
    let found = matches!(v.update, Update::Found | Update::Asking);
    let collapse_order = [
        Hit::Tab(Tab::Help),
        Hit::Tab(Tab::Notebook),
        Hit::Tab(Tab::Settings),
        Hit::Tab(Tab::History),
        Hit::Tab(Tab::Stats),
        Hit::Lock,
        Hit::Mini,
    ];
    let left_width = |tab_sz: f32| -> f32 {
        let sum: f32 = left_items.iter().map(|(_, t)| pen.width(t, choice(tab_sz, true, false)) + gap).sum();
        (sum - gap).max(0.0)
    };
    let right_width = |links: &[(Hit, &str)], has_more: bool, link_sz: f32| -> f32 {
        let mut w = 0.0;
        let mut count = 0usize;
        if found {
            w += pen.width("有新版", (link_sz, 600, LINK));
            count += 1;
        }
        if has_more {
            if count > 0 {
                w += right_gap;
            }
            w += pen.width("···", (link_sz, 600, INK)) + 8.0;
            count += 1;
        }
        for (_, t) in links {
            if count > 0 {
                w += right_gap;
            }
            w += pen.width(t, choice(link_sz, true, false));
            count += 1;
        }
        w
    };
    let figs = if v.tab == Tab::Roster { pen.width("界面设置", (13.0, 600, INK)) + 20.0 } else { 0.0 };
    let acc_reserve = if matches!(v.tab, Tab::Stats | Tab::History) && d.account.is_some() { 80.0 } else { 0.0 };
    let min_gap = 12.0;
    // Shrink font smoothly (15 -> 12.5 for right links, 18 -> 13.5 for left tabs) as width narrows.
    let mut tab_sz = 18.0f32;
    let mut link_sz = 15.0f32;
    let need_full = left_width(tab_sz) + acc_reserve + figs + if figs > 0.0 { 12.0 } else { 0.0 } + min_gap + right_width(&shown_links, false, link_sz);
    if need_full > avail {
        let need_no_figs = left_width(tab_sz) + acc_reserve + min_gap + right_width(&shown_links, false, link_sz);
        if need_no_figs > avail && need_no_figs > 0.0 {
            let ratio = (avail / need_no_figs).clamp(0.75, 1.0);
            tab_sz = (18.0 * ratio).clamp(13.5, 18.0);
            link_sz = (15.0 * ratio).clamp(12.5, 15.0);
        } else {
            tab_sz = 15.0;
            link_sz = 14.0;
        }
    }
    let mut overflow: Vec<(Hit, String)> = Vec::new();
    for drop_hit in collapse_order {
        if left_width(tab_sz) + acc_reserve + min_gap + right_width(&shown_links, !overflow.is_empty(), link_sz) <= avail {
            break;
        }
        if let Some(pos) = shown_links.iter().position(|(h, _)| *h == drop_hit) {
            let (h, t) = shown_links.remove(pos);
            overflow.push((h, t.to_string()));
            tab_sz = 13.5;
            link_sz = 12.5;
        }
    }
    let taken = right_width(&shown_links, !overflow.is_empty(), link_sz);
    let mut x = start_x;
    let mut nav_bar = None;
    for (hit, text) in &left_items {
        let on = *hit == Hit::Tab(v.tab);
        let ink = choice(tab_sz, on, v.hover == Some(*hit));
        let w = pen.width(text, ink);
        pen.text(text, x, top + 4.0 + base(27.0, tab_sz), Align::Left, ink);
        if on {
            nav_bar = Some((x, w));
        }
        pen.hit(Rect::new(x, top, w, 37.0), *hit);
        x += w + gap;
    }
    let left_end = x - gap;
    if let Some((tx, tw)) = nav_bar {
        let (bx, bw) = match v.fx.nav_from {
            Some((fx, fw)) if v.fx.nav < anim::INDICATOR_D => {
                let t = anim::ease_at(&anim::INDICATOR, v.fx.nav, anim::INDICATOR_D);
                (fx + (tx - fx) * t, (fw + (tw - fw) * t).max(0.0))
            }
            _ => (tx, tw),
        };
        nav_bar = Some((bx, bw));
        pen.fill(bx, top + 35.0, bw, 2.0, 0.0, INK);
    }
    let figs_here = figs > 0.0 && left_end + 10.0 + figs + min_gap + taken <= right_edge;
    if v.tab == Tab::Roster && figs_here {
        figs_button(pen, left_end + 10.0, top + 7.0, v);
    }
    if matches!(v.tab, Tab::Stats | Tab::History)
        && let Some(acc) = d.account
    {
        let hovered = v.hover == Some(Hit::Account);
        let ink = (link_sz, 500, if hovered { INK } else { MUTE });
        let short = crate::lang::t(recent::region_short(&acc.region));
        let label = if short.is_empty() { format!("{} ▸", acc.name) } else { format!("{short} · {} ▸", acc.name) };
        let room = (right_edge - taken - min_gap - x).max(0.0);
        if room > 12.0 {
            let w = pen.cut(&label, x, top + 7.25 + base(22.5, link_sz), room, Align::Left, ink);
            if hovered {
                pen.fill(x, top + 7.25 + 21.5, w, 1.0, 0.0, INK);
            }
            let rect = Rect::new(x, top + 7.25, w, 22.5);
            pen.hit(rect, Hit::Account);
            pen.tip(rect, "account");
        } else {
            overflow.push((Hit::Account, label));
        }
    }
    let mut rx = right_edge;
    let mut more_rect = None;
    if !overflow.is_empty() {
        let ink = (link_sz, 600, if v.nav_menu || v.hover == Some(Hit::NavMore) { INK } else { MUTE });
        let w = pen.width("···", ink) + 8.0;
        let rect = Rect::new(rx - w, top + 7.25, w, 22.5);
        if v.nav_menu || v.hover == Some(Hit::NavMore) {
            pen.fill(rect.x, rect.y, rect.w, rect.h, 5.0, HOVER);
        }
        pen.text("···", rect.x + rect.w / 2.0, top + 7.25 + base(22.5, link_sz), Align::Center, ink);
        pen.hit(rect, Hit::NavMore);
        more_rect = Some(rect);
        rx -= w + right_gap;
    }
    for (hit, text) in &shown_links {
        let on = *hit == Hit::Tab(v.tab) || (*hit == Hit::Mini && v.mini_open) || (*hit == Hit::Lock && v.locked);
        let ink = choice(link_sz, on, v.hover == Some(*hit));
        let w = pen.width(text, ink);
        pen.text(text, rx, top + 7.25 + base(22.5, link_sz), Align::Right, ink);
        pen.hit(Rect::new(rx - w, top + 7.25, w, 22.5), *hit);
        rx -= w + right_gap;
    }
    if found {
        let lit = if v.hover == Some(Hit::Check) { 1.0 } else { 0.675 + 0.325 * (v.breath * std::f32::consts::TAU).cos() };
        let ink = (link_sz, 600, Color { a: lit, ..LINK });
        pen.spinning = true;
        let w = pen.width("有新版", ink);
        pen.text("有新版", rx, top + 7.25 + base(22.5, link_sz), Align::Right, ink);
        let rect = Rect::new(rx - w, top + 7.25, w, 22.5);
        pen.hit(rect, Hit::Check);
        pen.tip(rect, "nav_update");
    }
    (figs_here, overflow, more_rect, nav_bar)
}

fn nav_menu(pen: &mut Pen, anchor: Rect, items: &[(Hit, String)], v: &View) {
    pen.section("nav-menu");
    let before_hits = std::mem::take(&mut pen.hits);
    let item_h = 36.0;
    let w = items
        .iter()
        .map(|(_, t)| pen.width(t, (14.0, 500, INK)))
        .fold(96.0f32, f32::max)
        + 28.0;
    let h = items.len() as f32 * item_h + 8.0;
    let x = (anchor.right() - w).max(8.0);
    let y = anchor.bottom() + 6.0;
    pen.fill(x, y, w, h, 8.0, WHITE);
    pen.item(Kind::Border { rect: Rect::new(x, y, w, h), radius: 8.0, color: Color::hex(0xd0d5dc, 1.0), width: 1.0 });
    for (i, (hit, text)) in items.iter().enumerate() {
        let ry = y + 4.0 + i as f32 * item_h;
        let r = Rect::new(x + 4.0, ry, w - 8.0, item_h);
        if v.hover == Some(*hit) || *hit == Hit::Tab(v.tab) {
            pen.fill(r.x, r.y, r.w, r.h, 5.0, HOVER);
        }
        pen.text(text, x + 14.0, ry + base(item_h, 14.0), Align::Left, choice(14.0, *hit == Hit::Tab(v.tab), v.hover == Some(*hit)));
        pen.hit(r, *hit);
    }
    // Backdrop hit after menu items (so menu items win first), and both prepended ahead of underlying page hits.
    pen.hits.push((Rect::new(0.0, 0.0, v.size.0, v.size.1), Hit::NavDismiss));
    pen.hits.extend(before_hits);
}

/// 界面设置, its top left at `x`, `y`.
fn figs_button(pen: &mut Pen, x: f32, y: f32, v: &View) {
    let ink = (13.0, 600, INK);
    let label = "界面设置";
    let r = Rect::new(x, y, pen.width(label, ink) + 20.0, 24.0);
    pen.fill(r.x, r.y, r.w, r.h, 6.0, Color::hex(if v.hover == Some(Hit::Figs) { 0xdde1e5 } else { 0xe6e9ec }, 1.0));
    pen.text(label, r.x + r.w / 2.0, r.y + base(24.0, 13.0), Align::Center, ink);
    pen.hit(r, Hit::Figs);
    pen.tip(r, "figs");
}

/// What is under the tab bar, its top at `y`. Returns its bottom.
fn body(pen: &mut Pen, m: &Model, d: &Lists, v: &View, mut y: f32) -> f32 {
    pen.section("page");
    let figs_here = v.tab != Tab::Roster || nav(&mut Pen::new(v, pen.measure), m, d, v, d.playback.is_some()).0;
    // going from page to page: the old one slides away and fades, the new one comes in from the other side
    let (fx, dir) = (v.fx, v.fx.dir);
    let (alpha, dx) = if fx.leave < anim::PAGE_LEAVE_D {
        let t = anim::ease_at(&anim::PAGE_LEAVE, fx.leave, anim::PAGE_LEAVE_D);
        (1.0 - t, -10.0 * dir * t)
    } else {
        let s = anim::ease_at(&anim::PAGE_SLIDE, fx.arrive, anim::PAGE_SLIDE_D);
        let a = anim::ease_at(&anim::PAGE_FADE, fx.arrive, anim::PAGE_FADE_D);
        (a, 14.0 * dir * (1.0 - s))
    };
    let mut bottom = y;
    pen.with_group(dx, 0.0, 1.0, (0.0, 0.0), alpha, |pen| {
        // 界面设置 with no room in the tab bar: on a row of its own, at the right
        if v.tab == Tab::Roster && !figs_here {
            let w = pen.width("界面设置", (13.0, 600, INK)) + 20.0;
            figs_button(pen, pen.pane.1 - w, y + 8.0, v);
            y += 32.0;
        }
        bottom = match v.tab {
            Tab::History if d.history.is_none() && d.recent.is_none() => note(pen, y, "读取历史", true),
            Tab::History => history::history(pen, d, v, y),
            Tab::Stats if d.recent.is_none() => note(pen, y, "读取战绩", true),
            Tab::Stats => stats::page(pen, d, v, y),
            Tab::Settings => settings::settings(pen, d, v, y),
            Tab::Notebook => notebook::page(pen, d, v, y),
            Tab::Help => help::page(pen, d, v, y),
            _ => match &m.battle {
                Some(b) => focus::battle(pen, m, b, d, v, y),
                None => note(pen, y, "进入对局后自动显示", false),
            },
        };
    });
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

#[cfg(test)]
mod perf_tests {
    use super::tests::{Flat, lists, long_day};
    use super::*;

    fn assert_same_page(a: &Page, b: &Page) {
        assert_eq!(a.has_bar, b.has_bar);
        assert_eq!(a.pane, b.pane);
        assert_eq!(a.wanted, b.wanted);
        assert_eq!(a.heights, b.heights);
        assert_eq!(a.hits, b.hits);
        assert_eq!(a.tips, b.tips);
        assert_eq!(a.scene.items, b.scene.items);
    }

    #[test]
    fn bar_hint_single_pass_matches_two_pass() {
        let got = long_day(36);
        let day = Some(Day::of(got.answer.summary.days.keys().last().unwrap()));
        let d = lists(&got, &[]);
        let mut mid_scroll = Scroll::default();
        mid_scroll.fit(PAGE_H - NAV, 5000.0);
        mid_scroll.jump(300.0);
        let mut end_scroll = Scroll::default();
        end_scroll.fit(PAGE_H - NAV, 1e6);
        end_scroll.jump(1e6);

        for pane in [Scroll::default(), mid_scroll, end_scroll] {
            let base = View {
                tab: Tab::Stats,
                size: (840.0, PAGE_H),
                scale: 1.0,
                pane,
                bar_hint: false,
                stats: Stats { day, shown: day, open: [true; 2], ..Default::default() },
                ..Default::default()
            };
            let two = page(&Model::default(), &d, &base, &Flat);
            let one = page(&Model::default(), &d, &View { bar_hint: true, ..base }, &Flat);
            assert!(two.has_bar && two.pane.is_some());
            assert_same_page(&one, &two);
        }

        // Non-scrolling page: both bar_hint=false and bar_hint=true transition cleanly to has_bar=false.
        let idle = View { tab: Tab::Focus, size: (840.0, PAGE_H), scale: 1.0, bar_hint: false, ..Default::default() };
        let two = page(&Model::default(), &Lists::default(), &idle, &Flat);
        let one = page(&Model::default(), &Lists::default(), &View { bar_hint: true, ..idle }, &Flat);
        assert!(!two.has_bar && two.pane.is_none());
        assert_same_page(&one, &two);
    }
}
