//! The window's state: what the server has said, and what the user has done to the page. Drawing is in view.rs.
mod client;
mod dialog;
mod input;
mod mini_win;
#[cfg(test)]
mod tests;
use crate::battle::{Battle, Model, Past, Playback};
use crate::recent::{self, Table};
use crate::update::{self, Release};
use crate::view::{self, Ask, Bar, BookSec, Day, FeedbackStatus, FeedbackView, Fx, GameRow, Got, Hit, HotkeyBind, Id, Lang, Layout, Lists, MINI, Mode, Prefs, Style, Tab, Toggle, Update, View};
use radar_core::game::{self, Found, Source};
use radar_core::contacts;
use radar_core::notes::{self, Notes, Place};
use kit::scene::{Rect, Scene, TextMeasure};
use kit::scroll::Scroll;
use kit::window::{App, Op, Pointer, Start, Waker};
use client::*;
use mini_win::{MiniEvent, MiniWin, clamp_mini_scale, clamp_mini_width};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, AtomicIsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

/// 1060 wide since 2026-12-16; default height `PAGE_H` since 2026-12-18.
pub const SIZE: (f32, f32) = (1060.0, view::PAGE_H);
pub const MIN: (f32, f32) = (480.0, 400.0);

const HK_TOGGLE: i32 = 1;
const HK_SWITCH: i32 = 2;

fn default_ui_scale() -> f32 {
    1.0
}

/// Seconds the pointer has to rest on something before its tip shows.
const REST: f64 = 0.5;
/// How long the old page takes to leave, and the old day to fade.
const LEAVE: f64 = 0.06;
const FADE: f64 = 0.07;

fn tab_order(tab: Tab) -> i32 {
    match tab {
        Tab::Focus => 0,
        Tab::Roster => 1,
        Tab::Numbers => 2,
        Tab::Help => 3,
        Tab::Notebook => 4,
        Tab::Stats => 5,
        Tab::History => 6,
        Tab::Settings => 7,
    }
}

/// Kept across restarts in `ui.json` beside the player cache.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Saved {
    prefs: Prefs,
    /// The install chosen in 设置; None: the one played last.
    game: Option<PathBuf>,
    /// Whether the independent mini window is open (restored on next launch).
    mini: bool,
    /// Whether the mini window lets the mouse through (remembered across toggles and restarts).
    locked: bool,
    /// Last screen position (physical pixels, top-left) of the independent mini window.
    #[serde(default)]
    mini_pos: Option<(i32, i32)>,
    /// Logical base width (DIPs) of the independent mini window; defaults to `MINI.0`.
    #[serde(default)]
    mini_width: Option<f32>,
    /// Independent scale multiplier (0.7..=2.0) of the mini window; defaults to 1.0.
    #[serde(default)]
    mini_scale: Option<f32>,
    /// Of the full window.
    width: f32,
    /// User-resized height of the full window; None on first launch (uses `SIZE.1` clamped to work area).
    #[serde(default)]
    height: Option<f32>,
    /// Global UI scale multiplier (0.8 / 0.9 / 1.0 / 1.1).
    #[serde(default = "default_ui_scale")]
    ui_scale: f32,
    /// Global hotkey to expand/collapse the click-through overlay (unbound by default).
    #[serde(default)]
    hotkey_toggle: Option<HotkeyBind>,
    /// Global hotkey to switch between Focus and Roster tabs (unbound by default).
    #[serde(default)]
    hotkey_switch: Option<HotkeyBind>,
    /// The width has been brought up to the 2026-12-16 window (1060) once; false in files from before.
    #[serde(default)]
    wide: bool,
    /// 匿名统计: the accounts this install has counted, never to be counted again.
    #[serde(default)]
    counted: Vec<String>,
    /// 个人修正 has been ticked once for a file from before it was on by default (user, 2026-12-16: "一次性都勾上").
    #[serde(default)]
    personal_on: bool,
    /// The friends mod of v0.1.12 and before (its timers piled up and lagged the game) has been taken out of every
    /// install once (`Radar::purge_mods`); false in files from before, and in a first start, and while an install
    /// would not let it go (tried again at the next start).
    #[serde(default)]
    mod_purged: bool,
    /// 主播模式 has been turned off for it and the user told, once, however many starts the taking out takes.
    #[serde(default)]
    mod_told: bool,
    /// Last version that ran, for the once-only after-update changelog window.
    #[serde(default)]
    seen: String,
    /// 海猴式 has been made the default once for a file from before it was on by default; false in files from before.
    #[serde(default)]
    ape_default_v1: bool,
}
impl Default for Saved {
    fn default() -> Self {
        Self { prefs: Prefs::default(), game: None, mini: false, locked: false, mini_pos: None, mini_width: None, mini_scale: None, width: SIZE.0, height: None, ui_scale: 1.0, hotkey_toggle: None, hotkey_switch: None, wide: true, counted: Vec::new(), personal_on: true, mod_purged: false, mod_told: false, seen: String::new(), ape_default_v1: true }
    }
}
impl Saved {
    /// A window kept narrower than the roster's centre line needs gets its width once; narrowed again, it stays.
    /// 个人修正 likewise is ticked once; unticked again, it stays.
    fn upgraded(mut self) -> Self {
        if !self.wide {
            (self.width, self.wide) = (self.width.max(SIZE.0), true);
        }
        if !self.personal_on {
            (self.prefs.personal, self.personal_on) = (true, true);
        }
        self
    }
}

/// A scroll bar held by the mouse: which, and how far below the thumb's top.
#[derive(Clone, Copy)]
struct Held {
    bar: Hit,
    below: f32,
}

/// Where each motion of the page started (`kit::motion`'s clock: seconds), and what it started from.
#[derive(Default)]
struct Marks {
    out: Option<f64>,
    enter: Option<f64>,
    grow: Option<f64>,
    marker: Option<f64>,
    fold: [Option<f64>; 2],
    pick: Option<f64>,
    leave: Option<f64>,
    arrive: Option<f64>,
    nav: Option<f64>,
    mode: Option<f64>,
    help_tab: Option<f64>,
    help_cat: Option<f64>,
    roster_open: Option<f64>,
    help_open: Option<f64>,
    feedback_open: Option<f64>,
    book_fold: (Option<usize>, Option<f64>),
    book_open: Option<f64>,
    release_fold: (Option<usize>, Option<f64>),
    modal: Option<f64>,
    had_modal: bool,
    side: Option<f64>,
    flash: Option<f64>,
    tip: Option<f64>,
    alert: Option<f64>,
    /// The mini panel's alert, by player and kind: a new one makes its band pulse.
    alerted: Option<(i64, String)>,
}

/// The id `opened` has while a replayed battle is on show: no battle of the history has it.
const REPLAY: &str = "replay";
/// At least this long between two looks for an update the server's word starts.
const HINT_GAP: std::time::Duration = std::time::Duration::from_secs(600);

/// A change of page that waits for the old one to leave.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Go {
    Tab(Tab),
    Open(Id),
    Back,
}

/// Where everything was scrolled to when a battle was opened, to be there again on the way back.
#[derive(Clone, Copy)]
struct Kept {
    pane: Scroll,
    list: Scroll,
    rows: Scroll,
    ships: Scroll,
}

#[derive(Clone, Copy, PartialEq, Eq, Default)]
enum ImportFrom {
    #[default]
    Contacts,
    WatchList,
}

/// Lightweight snapshot of every input that can change the drawn `Scene` without `fx` moving.
#[derive(Clone, PartialEq)]
struct SceneKey {
    scene_gen: u64,
    size: (u32, u32),
    scale: u32,
    mini_open: bool,
    tab: Tab,
    from: Tab,
    mode: recent::BattleMode,
    open: Option<(bool, usize)>,
    note_all: bool,
    help: Option<usize>,
    help_tab: view::HelpTab,
    help_cat: usize,
    pick: u32,
    map_open: Option<usize>,
    mod_ask: Option<Ask>,
    hover: Option<Hit>,
    tip: Option<(u32, u32)>,
    nav_menu: bool,
    ui_scale: u32,
    capturing_hotkey: Option<usize>,
    hotkeys: [Option<HotkeyBind>; 2],
    hotkey_conflict: [bool; 2],
    locked: bool,
    update: Update,
    told: bool,
    purged: bool,
    share_ask: bool,
    fold: u64,
    news: Option<&'static str>,
    prefs: Prefs,
    scrolls: [u32; 6],
    stats_day: Option<Day>,
    stats_shown: Option<Day>,
    stats_open: [bool; 2],
    stats_sort: Option<(recent::By, bool)>,
    stats_pick: Option<Id>,
    stats_flash: Option<Id>,
    turn: Option<u32>,
    breath: Option<u32>,
    hist_ptr: (usize, usize),
    recent_sig: (usize, usize, bool, bool, Option<i64>),
    live_sig: (bool, bool, bool, u64, bool, usize, usize, usize, Option<u64>),
    opened_sig: (Option<Id>, Option<u64>),
    misc_sig: ((usize, usize, usize, usize, usize, usize, usize, usize, usize), (bool, usize, usize, Option<radar_core::streamer::Link>, bool, bool, Option<i64>)),
}

pub struct Radar {
    port: u16,
    news: Receiver<News>,
    /// For the threads that ask something once; None in the tests, which ask nothing.
    post: Option<(Sender<News>, Waker)>,
    /// The follow thread asks for /recent while this is set, for `chosen_account` (>0) or the default (0).
    want_recent: Arc<AtomicBool>,
    chosen_account: Arc<AtomicI64>,
    account: Option<i64>,
    measure: Box<dyn TextMeasure>,
    live: Model,
    history: Option<Vec<Past>>,
    recent: Option<Got>,
    /// Precomputed history rows by day for the current `history` / `recent`.
    hist_days: Vec<(String, Vec<view::Entry>)>,
    /// The past battle on show, by its id.
    opened: Option<(String, Model)>,
    /// 录像回放: the replayed battle, on show as `opened` with id `REPLAY` at its second; what its row in 设置 says,
    /// whether one is being prepared (its dialog included), and whether its curve is being dragged.
    playback: Option<Playback>,
    replay: String,
    replaying: Arc<AtomicBool>,
    scrubbing: bool,
    /// The newer release found, and the lines to fetch it from.
    release: Option<(Vec<usize>, Release)>,
    /// Its window is still owed: it opens once no battle is on.
    owed: bool,
    /// The highest release the shared cache told of and was looked for (`News::Hint`), and when (monotonic `Instant`).
    hinted: Option<String>,
    hint_at: Option<std::time::Instant>,
    /// The look under way was started by the server's word, and where things stood before it: what it finds does not
    /// undo a 稍后, and if it fails or finds nothing that state comes back (Gemini review).
    hint_from: Option<Update>,
    #[cfg(test)]
    checks: usize,
    #[cfg(test)]
    check_hook: bool,
    #[cfg(test)]
    restarts: usize,
    #[cfg(test)]
    restart_ok: bool,
    #[cfg(test)]
    zoomed_override: Option<bool>,
    #[cfg(test)]
    starts_override: Option<u64>,
    /// 匿名统计: the account tried this run, counted or not; one that failed is tried at the next start.
    counting: Vec<String>,
    /// by account, and the accounts still being asked for.
    sevens: std::collections::HashMap<String, Option<crate::battle::Recent>>,
    asking: std::collections::HashSet<String>,
    ship_modes: std::collections::HashMap<(String, String), crate::battle::ShipModes>,
    asking_modes: std::collections::HashSet<(String, String)>,
    view: View,
    saved: Saved,
    /// The window started the server itself, and restarts it on another install.
    own: bool,
    /// When `layout.json` was last changed as this window knows, and when it was last looked at (`kit::motion`'s clock).
    layout_at: Option<std::time::SystemTime>,
    layout_looked: f64,
    layout_checking: Arc<AtomicBool>,
    layout_epoch: u64,
    /// One 界面设置 click while the current child is starting, with an expiry on the window clock.
    layout_pending: Option<(u64, f64)>,
    /// The installs found, the one played last first, and their rows in 设置.
    games: Vec<Found>,
    game_rows: Vec<GameRow>,
    /// Why the folder picked by hand was not taken; empty before any, and once one is. Whether its dialog is open.
    game_pick: String,
    picking: Arc<AtomicBool>,
    /// 主播模式's friends mod as last looked at, and when (`tick` looks again every few seconds while 设置 is on show).
    friends: (Option<radar_core::streamer::Link>, f64),
    friends_checking: Arc<AtomicBool>,
    friends_epoch: u64,
    /// Whether any build of the install in use holds that mod, 主播模式's or 小本本's: 设置's 删除 mod shows then.
    mod_in: bool,
    /// 删除 mod could not take it all out; cleared once the mod is gone.
    drop_failed: bool,
    /// What 导出数据 and 导入数据 say on their right, and whether one of them is at work (its dialog included).
    backup: [String; 2],
    backing: Arc<AtomicBool>,
    /// whether its box is open; what 导入好友分组 said last.
    notes: Notes,
    book_open: Vec<Option<String>>,
    book: Option<(BookSec, u64)>,
    drop_tag: Option<String>,
    noting: Arc<AtomicBool>,
    contacts: String,
    watchlist: String,
    watchlist_picking: Arc<AtomicBool>,
    /// 导入好友分组 / 导入 ApeRadar 名单: the groups read and not yet put on, optional target tag per group (WatchList), and which row initiated them; the folder the mod would go into.
    found: Vec<radar_core::notes::Group>,
    found_targets: Vec<String>,
    found_from: ImportFrom,
    mod_at: String,
    /// 帮助和反馈: feedback card state, draft text, remaining today quota, live edit sync, sequence guard.
    feedback_open: bool,
    feedback_draft: String,
    feedback_before_edit: Option<(String, FeedbackStatus)>,
    feedback_status: FeedbackStatus,
    feedback_remaining: usize,
    feedback_quota_day: String,
    feedback_day_checked: f64,
    feedback_live: std::sync::Arc<std::sync::Mutex<Option<String>>>,
    feedback_hwnd: Arc<AtomicIsize>,
    note_hwnd: Arc<AtomicIsize>,
    feedback_seq: u64,
    feedback_edit_seq: Option<u64>,
    marks: Marks,
    pending: Option<Go>,
    kept: Option<Kept>,
    now: f64,
    pointer: Option<(f32, f32)>,
    pressed: Option<Hit>,
    held: Option<Held>,
    /// What the pointer is on that has a tip, and since when. Infinite after a press: no more tips of this kind until the
    /// pointer has been elsewhere.
    rest: Option<((Rect, &'static str), f64)>,
    ops: Vec<Op>,
    overlay_open: bool,
    mini_open: bool,
    mini_locked: bool,
    mini_hover: Option<Hit>,
    mini_width: f32,
    mini_scale: f32,
    mini_win: Option<MiniWin>,
    main_hwnd: isize,
    clock_sync: Option<(f64, std::time::Instant)>,
    dirty_save_at: Option<f64>,
    last_battle_tab: Tab,
    last_framed_size: (f32, f32),
    // what the last scene came out as
    hits: RefCell<Vec<(Rect, Hit)>>,
    tips: RefCell<Vec<(Rect, &'static str)>>,
    bars: Cell<[Option<Bar>; 6]>,
    heights: Cell<[f32; 2]>,
    spinning: Cell<bool>,
    bar_hint: Cell<bool>,
    nav_bar: Cell<Option<(f32, f32)>>,
    scene_gen: u64,
    scene_cache: RefCell<Option<(SceneKey, Scene<Style>)>>,
}

fn finish_note(post: &Sender<News>, wake: impl FnOnce(), noting: &AtomicBool, account: String, name: String, what: Typed, text: &str, got: Option<String>) {
    if let Some(typed) = got.filter(|t| *t != text)
        && post.send(News::Noted(account, name, what, typed)).is_ok()
    {
        wake();
        return;
    }
    noting.store(false, Ordering::Release);
}

fn finish_feedback_edit(post: &Sender<News>, wake: impl FnOnce(), noting: &AtomicBool, seq: u64, outcome: input::MultiOutcome) {
    let msg = match outcome {
        input::MultiOutcome::Send(text) => News::FeedbackEdited { seq, text, send: true },
        input::MultiOutcome::Draft(text) => News::FeedbackEdited { seq, text, send: false },
        input::MultiOutcome::Cancel => News::FeedbackCanceled { seq },
    };
    if post.send(msg).is_ok() {
        wake();
        return;
    }
    noting.store(false, Ordering::Release);
}

impl Radar {
    pub fn new(port: u16, own: bool, start: Start) -> Self {
        let (sender, news) = channel();
        let want = Arc::new(AtomicBool::new(false));
        let chosen_account = Arc::new(AtomicI64::new(0));
        let (post, waker, wanted, acc) = (sender.clone(), start.waker, want.clone(), chosen_account.clone());
        std::thread::spawn(move || {
            follow(port, &wanted, &acc, |n| {
                let heard = post.send(n).is_ok();
                waker.wake();
                heard
            })
        });
        // a first start speaks the system's language; a ui.json from before the setting stays in Chinese
        let read: Option<Saved> = kit::platform::read(&radar_core::data::dir(), "ui", |text| serde_json::from_str(text).ok());
        // a ui.json from before 个人修正 was on by default: ticked now, and said so once
        let told = read.as_ref().is_some_and(|s| !s.personal_on);
        let had = read.is_some();
        let saved = read
            .unwrap_or_else(|| {
                let mut fresh = Saved::default();
                fresh.prefs.lang = crate::lang::Lang::system();
                fresh
            })
            .upgraded();
        crate::lang::set(saved.prefs.lang);
        let mut radar = Self::bare(port, start.measure, news, Some((sender, start.waker)), saved);
        radar.want_recent = want;
        radar.chosen_account = chosen_account;
        radar.own = own;
        radar.notes = Notes::read(&radar_core::data::dir()).unwrap_or_default();
        // the layout from layout.json; the first start with it writes one from what ui.json had
        if Layout::read().is_none() {
            radar.write_layout();
        }
        radar.reread_layout();
        radar.migrate_ape_default();
        if told {
            radar.view.told = true;
            radar.save();
        }
        radar.init_news(had, update::running());
        radar.view.share_ask = !radar.view.prefs.share_asked;
        radar.relist();
        if !radar.saved.mod_purged {
            radar.purge_mods(had);
        }
        radar.friends_mod();
        if own {
            crate::serve(port, radar.chosen().map(|i| radar.games[i].path.as_path()), radar.view.prefs);
        }
        if radar.view.prefs.update {
            radar.check();
        }
        if radar.saved.mini
            && let Some((post, waker)) = &radar.post
            && post.send(News::Mini(MiniEvent::StartupOpen)).is_ok()
        {
            waker.wake();
        }
        radar
    }

    fn bump_scene(&mut self) {
        self.scene_gen = self.scene_gen.wrapping_add(1);
    }

    fn refresh_hist_days(&mut self) {
        let d = Lists { history: self.history.as_deref(), recent: self.recent.as_ref(), ..Lists::default() };
        self.hist_days = view::hist_rows(&d);
        self.bump_scene();
    }

    fn scene_key(&self) -> SceneKey {
        let v = &self.view;
        let s = &v.stats;
        let pulsing = matches!(v.update, Update::Found | Update::Asking) && v.hover != Some(Hit::Check);
        SceneKey {
            scene_gen: self.scene_gen,
            size: (v.size.0.to_bits(), v.size.1.to_bits()),
            scale: v.scale.to_bits(),
            mini_open: v.mini_open,
            tab: v.tab,
            from: v.from,
            mode: v.mode,
            open: v.open,
            note_all: v.note_all,
            help: v.help,
            help_tab: v.help_tab,
            help_cat: v.help_cat,
            pick: v.pick,
            map_open: v.map_open,
            mod_ask: v.mod_ask,
            hover: v.hover,
            tip: v.tip.map(|(x, y)| (x.to_bits(), y.to_bits())),
            nav_menu: v.nav_menu,
            ui_scale: v.ui_scale.to_bits(),
            capturing_hotkey: v.capturing_hotkey,
            hotkeys: v.hotkeys,
            hotkey_conflict: v.hotkey_conflict,
            locked: v.locked,
            update: v.update,
            told: v.told,
            purged: v.purged,
            share_ask: v.share_ask,
            fold: v.fold,
            news: v.news,
            prefs: v.prefs,
            scrolls: [
                v.pane.offset().to_bits(),
                v.list.offset().to_bits(),
                s.rows.offset().to_bits(),
                s.ships.offset().to_bits(),
                v.log.offset().to_bits(),
                v.side.offset().to_bits(),
            ],
            stats_day: s.day,
            stats_shown: s.shown,
            stats_open: s.open,
            stats_sort: s.sort,
            stats_pick: s.pick,
            stats_flash: s.flash,
            turn: self.spinning.get().then(|| v.turn.to_bits()),
            breath: pulsing.then(|| v.breath.to_bits()),
            hist_ptr: self.history.as_deref().map_or((0, 0), |h| (h.as_ptr() as usize, h.len())),
            recent_sig: self
                .recent
                .as_ref()
                .map_or((0, 0, false, false, None), |g| (g.answer.battles.len(), g.answer.accounts.len(), g.down, g.answer.syncing, g.answer.account)),
            live_sig: (
                self.live.battle.is_some(),
                self.live.frame.is_some(),
                self.live.review.is_some(),
                self.live.clock.to_bits(),
                self.live.ended,
                self.live.swings.len(),
                self.live.curve.len(),
                self.live.did.len(),
                self.live.joint.as_ref().map(|j| j.rev),
            ),
            opened_sig: (self.opened.as_ref().map(|o| Id::of(&o.0)), self.playback.as_ref().map(|p| p.at.to_bits())),
            misc_sig: (
                (
                    self.games.len(),
                    self.found.len(),
                    self.book_open.len(),
                    self.replay.len(),
                    self.contacts.len(),
                    self.watchlist.len(),
                    self.backup[0].len(),
                    self.backup[1].len(),
                    self.game_pick.len(),
                ),
                (
                    self.feedback_open,
                    self.feedback_draft.len(),
                    self.feedback_remaining,
                    self.friends.0,
                    self.mod_in,
                    self.drop_failed,
                    self.account,
                ),
            ),
        }
    }

    /// Looks for the installs again, with the one picked by hand if nothing else finds it, and words their rows.
    fn relist(&mut self) {
        self.games = game::found_games();
        if let Some(picked) = self.saved.game.clone().filter(|p| game::is_game(p) && !self.games.iter().any(|g| g.path.as_os_str().eq_ignore_ascii_case(p.as_os_str()))) {
            self.games.push(game::manual(picked));
        }
        self.word_games();
    }

    /// 游戏目录's 手动选择: a dialog on a thread of its own (as `pick_replay`), starting in the install in use. One at a time.
    fn pick_game(&mut self) {
        let Some((post, waker)) = self.post.clone() else { return };
        if self.picking.swap(true, Ordering::AcqRel) {
            return;
        }
        let (owner, lang, folder, picking) = (dialog::owner(), self.view.prefs.lang, self.in_use().map(|i| self.games[i].path.clone()), self.picking.clone());
        std::thread::spawn(move || {
            crate::lang::set(lang);
            if let Some(dir) = dialog::pick_folder(owner, folder) {
                let _ = post.send(News::GameDir(dir));
                waker.wake();
            }
            picking.store(false, Ordering::Release);
        });
    }

    /// The folder picked by hand: followed from now on if it is a game's, else 设置 says why not.
    fn take_game(&mut self, dir: PathBuf) {
        if !game::is_game(&dir) {
            self.game_pick = "这里没有 WorldOfWarships.exe，选游戏的安装文件夹".into();
            return;
        }
        self.game_pick.clear();
        self.saved.game = Some(dir);
        self.save();
        self.relist();
        self.friends_mod();
        if let (Some(i), true) = (self.chosen(), self.own) {
            crate::serve(self.port, Some(&self.games[i].path), self.view.prefs);
            self.live = Model::default();
        }
        self.bump_scene();
    }

    fn word_games(&mut self) {
        let (auto, now) = (self.chosen().is_none(), std::time::SystemTime::now());
        self.game_rows = self.games.iter().enumerate().map(|(i, g)| GameRow { path: g.path.display().to_string(), note: game_note(g, now, auto && i == 0) }).collect();
        self.bump_scene();
    }

    /// Which of `games` the user chose, if it is still there.
    fn chosen(&self) -> Option<usize> {
        let want = self.saved.game.as_ref()?;
        self.games.iter().position(|g| g.path.as_os_str().eq_ignore_ascii_case(want.as_os_str()))
    }

    /// The install the server follows.
    fn in_use(&self) -> Option<usize> {
        self.chosen().or((!self.games.is_empty()).then_some(0))
    }

    /// A click on install `i` in 设置 (re)starts the window's server when it moves to another install, or when the server
    /// is not `running`: the row in use clicked again was the player's way to wake it, and did nothing (2026-12-18).
    fn serves_on_pick(&self, i: usize, running: bool) -> bool {
        self.own && (self.in_use() != Some(i) || !running)
    }

    /// Once, at the first start of the version that mended the friends mod (user, 2026-12-18: "下次更新时自动去玩家的每个
    /// wows目录里删除旧的mod（不管有没有）"): the mod out of every build of every install found or picked, 小本本's too,
    /// and 主播模式 off, to be ticked again by whoever wants it (which puts the mended mod in). `say`, a ui.json having
    /// been there (a version before this one ran), opens the window that says so in red. One that will not go (the
    /// old mod writing in a game left open) is tried again at the next start, without turning 主播模式 off or saying
    /// so again; meanwhile `keep_mod` brings the copy in the install in use up to this version.
    fn purge_mods(&mut self, say: bool) {
        let mut clean = true;
        for found in &self.games {
            if let Err(e) = radar_core::streamer::drop_mod(&found.path, true) {
                eprintln!("old friends mod not taken out of {}: {e}", found.path.display());
                clean = false;
            }
        }
        if !self.saved.mod_told {
            (self.view.prefs.streamer, self.view.purged, self.saved.mod_told) = (false, say, true);
        }
        self.saved.mod_purged = clean;
        self.save();
    }

    fn friends_mod(&mut self) {
        let mut kept = Ok(());
        if let Some(i) = self.in_use() {
            let path = self.games[i].path.clone();
            if self.view.prefs.streamer && radar_core::streamer::is_lesta(&path) {
                self.view.prefs.streamer = false;
                self.save();
            }
            kept = crate::friends_mod(&path, self.view.prefs.streamer);
        }
        self.look_at_friends();
        // shortcut: a game folder that will not take it in says nothing; friends then show as numbers, never by name.
        // One that will not let it go says so in red, as 删除 mod does (Gemini's review, 2026-12-18); one that did
        // takes back what was said before (Gemini's second review: it stuck)
        match kept {
            Err(e) if !self.view.prefs.streamer => {
                eprintln!("friends mod not taken out as 主播模式 is off: {e}");
                self.drop_failed = true;
            }
            Err(e) => eprintln!("friends mod not put in for 主播模式: {e}"),
            Ok(()) => self.drop_failed = false,
        }
        self.bump_scene();
    }

    fn look_at_friends(&mut self) {
        self.friends_epoch = self.friends_epoch.wrapping_add(1);
        let game = self.in_use().map(|i| self.games[i].path.as_path());
        let link = game.map_or(radar_core::streamer::Link::Missing, radar_core::streamer::link);
        let show = self.view.prefs.streamer || link == radar_core::streamer::Link::Unsupported;
        self.friends = (show.then_some(link), self.now);
        self.mod_in = game.is_some_and(radar_core::streamer::mod_in);
        // said until the mod is gone after all (taken out by hand, or by the game closed and 删除 mod again), as far as
        // can be seen: a folder that cannot be looked into keeps it said. With 主播模式 on the mod is meant to be in
        self.drop_failed &= !self.view.prefs.streamer && game.is_some_and(radar_core::streamer::mod_maybe_in);
        self.bump_scene();
    }

    /// Background refresh of 主播模式's friends mod state for `tick()`; stays synchronous in unit tests (`post` is None).
    fn poll_friends(&mut self) {
        let Some((post, waker)) = self.post.clone() else {
            self.look_at_friends();
            return;
        };
        self.friends.1 = self.now;
        if self.friends_checking.swap(true, Ordering::AcqRel) {
            return;
        }
        let game = self.in_use().map(|i| self.games[i].path.clone());
        let streamer = self.view.prefs.streamer;
        let epoch = self.friends_epoch;
        let prev_friends = self.friends.0;
        let prev_mod_in = self.mod_in;
        let prev_drop_failed = self.drop_failed;
        let flag = self.friends_checking.clone();
        std::thread::spawn(move || {
            if let Some(news) = check_friends_change(game, streamer, epoch, prev_friends, prev_mod_in, prev_drop_failed) {
                let _ = post.send(news);
                waker.wake();
            }
            flag.store(false, Ordering::Release);
        });
    }

    fn bare(port: u16, measure: Box<dyn TextMeasure>, news: Receiver<News>, post: Option<(Sender<News>, Waker)>, saved: Saved) -> Self {
        Self {
            port,
            news,
            post,
            want_recent: Arc::default(),
            chosen_account: Arc::default(),
            account: None,
            measure,
            live: Model::default(),
            history: None,
            recent: None,
            hist_days: Vec::new(),
            opened: None,
            playback: None,
            replay: String::new(),
            replaying: Arc::default(),
            scrubbing: false,
            release: None,
            owed: false,
            hinted: None,
            hint_at: None,
            hint_from: None,
            #[cfg(test)]
            checks: 0,
            #[cfg(test)]
            check_hook: false,
            #[cfg(test)]
            restarts: 0,
            #[cfg(test)]
            restart_ok: true,
            #[cfg(test)]
            zoomed_override: None,
            #[cfg(test)]
            starts_override: None,
            counting: Vec::new(),
            sevens: Default::default(),
            asking: Default::default(),
            ship_modes: Default::default(),
            asking_modes: Default::default(),
            view: View {
                prefs: saved.prefs,
                mini_open: saved.mini,
                locked: saved.locked,
                size: (saved.width.max(MIN.0), saved.height.unwrap_or(SIZE.1).max(MIN.1)),
                scale: 1.0,
                ui_scale: if saved.ui_scale > 0.0 { saved.ui_scale } else { 1.0 },
                hotkeys: [saved.hotkey_toggle, saved.hotkey_switch],
                ..Default::default()
            },
            own: false,
            layout_at: None,
            layout_looked: f64::NEG_INFINITY,
            layout_checking: Arc::default(),
            layout_epoch: 0,
            layout_pending: None,
            games: Vec::new(),
            game_rows: Vec::new(),
            game_pick: String::new(),
            picking: Arc::default(),
            friends: (None, 0.0),
            friends_checking: Arc::default(),
            friends_epoch: 0,
            mod_in: false,
            drop_failed: false,
            backup: Default::default(),
            backing: Arc::default(),
            notes: Notes::default(),
            book_open: Vec::new(),
            book: None,
            drop_tag: None,
            noting: Arc::default(),
            contacts: String::new(),
            watchlist: String::new(),
            watchlist_picking: Arc::default(),
            found: Vec::new(),
            found_targets: Vec::new(),
            found_from: ImportFrom::Contacts,
            mod_at: String::new(),
            feedback_open: false,
            feedback_draft: String::new(),
            feedback_before_edit: None,
            feedback_status: FeedbackStatus::Idle,
            feedback_remaining: radar_core::feedback::DAILY_LIMIT,
            feedback_quota_day: String::new(),
            feedback_day_checked: f64::NEG_INFINITY,
            feedback_live: std::sync::Arc::default(),
            feedback_hwnd: Arc::default(),
            note_hwnd: Arc::default(),
            feedback_seq: 0,
            feedback_edit_seq: None,
            marks: Marks::default(),
            pending: None,
            kept: None,
            now: 0.0,
            pointer: None,
            pressed: None,
            held: None,
            rest: None,
            ops: {
                let scale = if saved.ui_scale > 0.0 { saved.ui_scale } else { 1.0 };
                let mut ops = vec![Op::Scale(scale), Op::Framed(saved.width.max(MIN.0), saved.height.unwrap_or(SIZE.1).max(MIN.1))];
                if let Some(b) = saved.hotkey_toggle {
                    ops.push(Op::RegisterHotKey { id: HK_TOGGLE, modifiers: b.modifiers, vk: b.vk });
                }
                if let Some(b) = saved.hotkey_switch {
                    ops.push(Op::RegisterHotKey { id: HK_SWITCH, modifiers: b.modifiers, vk: b.vk });
                }
                ops
            },
            overlay_open: false,
            mini_open: saved.mini,
            mini_locked: saved.locked,
            mini_hover: None,
            mini_width: saved.mini_width.map(clamp_mini_width).unwrap_or(MINI.0),
            mini_scale: saved.mini_scale.map(clamp_mini_scale).unwrap_or(1.0),
            mini_win: None,
            main_hwnd: 0,
            clock_sync: None,
            dirty_save_at: None,
            last_battle_tab: Tab::Focus,
            last_framed_size: (saved.width.max(MIN.0), saved.height.unwrap_or(SIZE.1).max(MIN.1)),
            hits: RefCell::default(),
            tips: RefCell::default(),
            bars: Cell::default(),
            heights: Cell::default(),
            spinning: Cell::new(false),
            bar_hint: Cell::new(false),
            nav_bar: Cell::new(None),
            scene_gen: 0,
            scene_cache: RefCell::new(None),
            saved,
        }
    }

    /// Asks the server for something once, on a thread of its own.
    fn fetch(&self, what: impl FnOnce(u16) -> Option<News> + Send + 'static) {
        let Some((post, waker)) = self.post.clone() else { return };
        let port = self.port;
        std::thread::spawn(move || {
            if let Some(news) = what(port) {
                let _ = post.send(news);
                waker.wake();
            }
        });
    }

    /// 近7天 and on-demand per-ship division modes of the live battle's opened player; bots have no account.
    fn ask_seven(&mut self, enemy: bool, row: usize) {
        let team = self.live.battle.as_ref().map(|b| if enemy { &b.enemies } else { &b.allies });
        let Some(p) = team.and_then(|t| t.players.get(row)) else { return };
        let Some(id) = p.account_id.clone() else { return };
        let ship_id = (!p.ship.id.is_empty()).then(|| p.ship.id.clone());
        let want_seven = self.view.prefs.yuyuko && !self.sevens.contains_key(&id) && self.asking.insert(id.clone());
        let want_modes = ship_id.as_ref().is_some_and(|sid| {
            let key = (id.clone(), sid.clone());
            !self.ship_modes.contains_key(&key) && self.asking_modes.insert(key)
        });
        if !want_seven && !want_modes {
            return;
        }
        self.sevens_in();
        self.fetch(move |port| Some(seven(port, id, ship_id, want_seven)));
    }

    /// Puts this battle's 近7天 and per-ship mode answers into the live rows.
    fn sevens_in(&mut self) {
        let Some(b) = self.live.battle.as_mut() else { return };
        for p in b.allies.players.iter_mut().chain(&mut b.enemies.players) {
            let Some(id) = p.account_id.as_deref() else { continue };
            p.recent = self.sevens.get(id).cloned().flatten();
            p.ship_modes = self.ship_modes.get(&(id.to_string(), p.ship.id.clone())).cloned();
            p.pending.retain(|w| w != "seven" && w != "ship_modes");
            if self.asking.contains(id) {
                p.pending.push("seven".into());
            }
            if self.asking_modes.contains(&(id.to_string(), p.ship.id.clone())) {
                p.pending.push("ship_modes".into());
            }
        }
        self.bump_scene();
    }

    /// Opens the after-update window when upgrading to a version with release notes to show; otherwise marks this
    /// version seen so the check does not stay pending when there is nothing to show.
    fn init_news(&mut self, had: bool, running: &str) {
        if let Some(prev) = after_update(had, &self.saved.seen, running) {
            self.view.news = Some(prev);
            self.view.fold = u64::MAX;
            self.view.log = Scroll::default();
            let entries = view::news_entries(prev, running);
            self.fetch(move |_| crate::news::fetch(&entries, &crate::news::dir()).then_some(News::Pictures));
        } else {
            // left by a window that was not closed with 知道了
            crate::news::clean(&crate::changelog::parse(crate::changelog::OWN), &crate::news::dir());
            if self.saved.seen != running {
                self.saved.seen = running.into();
                self.save();
            }
        }
    }

    /// Opens the before-update window with only the newest release expanded and the list at top.
    fn ask_update(&mut self) {
        self.owed = false;
        self.view.update = Update::Asking;
        self.view.fold = 1;
        self.view.log = Scroll::default();
    }

    fn can_check(&self) -> bool {
        !matches!(self.view.update, Update::Checking | Update::Asking | Update::Loading(_) | Update::Waiting(_) | Update::Broken(update::STUCK) | Update::Failed(update::STUCK))
    }

    /// Whether the server's word that `v` is out (`News::Hint`) is looked into: as at a start (the signature decides),
    /// only with 自动更新 on, only for a version above any told before and above the one found already, and at most
    /// once every `HINT_GAP`, so that a server telling one thing and another cannot set the lines asked over
    #[cfg(test)]
    fn hint_wanted(&self, v: &str) -> bool {
        self.hint_wanted_at(v, std::time::Instant::now())
    }

    /// `now` is the wall's own monotonic clock, not `self.now`: that one stands still while the window is minimized
    /// or idle, and the hint arrives in `woken` before `tick` moves it (s18-c2).
    fn hint_wanted_at(&self, v: &str, now: std::time::Instant) -> bool {
        let found = self.release.as_ref().is_some_and(|(_, r)| !update::newer(v, &r.version));
        let told = self.hinted.as_deref().is_some_and(|h| !update::newer(v, h));
        let rested = self.hint_at.is_none_or(|at| now.saturating_duration_since(at) >= HINT_GAP);
        // a failed update's window (Broken) stays until the user closes it (Gemini review)
        let broken = matches!(self.view.update, Update::Broken(_));
        self.view.prefs.update && update::newer(v, update::running()) && !found && !told && rested && !broken && self.can_check()
    }

    /// Looks for a newer release, unless that or an update is under way.
    fn check(&mut self) {
        if !self.can_check() {
            return;
        }
        #[cfg(test)]
        if self.check_hook {
            self.checks += 1;
            self.hint_from = None;
            self.view.update = Update::Checking;
            return;
        }
        if self.post.is_none() {
            return;
        }
        self.hint_from = None;
        self.view.update = Update::Checking;
        self.fetch(|_| Some(News::Checked(update::check())));
    }

    /// to the stats release's downloads; it is kept as counted once a line took it.
    fn count(&mut self) {
        let me = self.live.battle.as_ref().and_then(|b| b.allies.players.iter().find(|p| p.is_self)?.account_id.clone());
        let Some(id) = me.filter(|id| self.view.prefs.stats && self.view.prefs.share_asked && !self.saved.counted.contains(id) && !self.counting.contains(id)) else { return };
        self.counting.push(id.clone());
        self.fetch(move |_| Some(News::Counted(id, update::count())));
    }

    /// 现在更新: the new exe is fetched, checked and put in this one's place on a thread of its own.
    fn take(&mut self) {
        if matches!(self.view.update, Update::Loading(_) | Update::Waiting(_) | Update::Broken(update::STUCK) | Update::Failed(update::STUCK)) {
            return;
        }
        let (Some((order, r)), Some((post, waker))) = (self.release.clone(), self.post.clone()) else { return };
        self.view.update = Update::Loading(0);
        std::thread::spawn(move || {
            let tell = |news| {
                let _ = post.send(news);
                waker.wake();
            };
            // a frame for every hundredth of it, not for every packet
            let (step, told) = (r.bytes() / 100, Cell::new(0));
            let taken = update::take(&order, &r, &|got| {
                if got < told.get() || got - told.get() >= step {
                    told.set(got);
                    tell(News::Loaded(got));
                }
            });
            tell(News::Taken(taken));
        });
    }

    /// The new exe is in place: this program makes way for it. Its server goes first, the new one needs the port.
    fn restart(&mut self) {
        self.view.update = Update::Idle;
        let ok = {
            #[cfg(test)]
            {
                let _: fn() -> std::io::Result<()> = update::restart;
                self.restarts += 1;
                self.restart_ok
            }
            #[cfg(not(test))]
            {
                crate::stop();
                update::restart().is_ok()
            }
        };
        if ok {
            return self.ops.push(Op::Quit);
        }
        #[cfg(not(test))]
        if self.own {
            crate::serve(self.port, self.chosen().map(|i| self.games[i].path.as_path()), self.view.prefs);
        }
        self.view.update = Update::Broken(update::STUCK);
    }

    /// A battle is being played: no window about an update comes up over it.
    fn fighting(&self) -> bool {
        self.live.battle.is_some() && !self.live.ended
    }

    fn save(&mut self) {
        self.saved.prefs = self.view.prefs;
        // a setting that cannot be written is only forgotten
        if let (Ok(text), true) = (serde_json::to_string(&self.saved), self.post.is_some()) {
            let _ = kit::platform::write_atomic(&radar_core::data::dir(), "ui", &text);
        }
    }

    /// 导出数据 or 导入数据: the user picks the zip, the server writes it or takes it in, and the row says how it went.
    /// One at a time, on a thread of its own from the dialog on (`dialog::pick`).
    fn back_up(&mut self, import: bool) {
        let Some((post, waker)) = self.post.clone() else { return };
        if self.backing.swap(true, Ordering::AcqRel) {
            return;
        }
        let (port, owner, backing, lang) = (self.port, dialog::owner(), self.backing.clone(), self.view.prefs.lang);
        std::thread::spawn(move || {
            crate::lang::set(lang);
            let tell = |news: News| {
                let _ = post.send(news);
                waker.wake();
            };
            if let Some(zip) = dialog::pick(import, owner) {
                tell(News::Backup(import, if import { "正在导入…" } else { "正在导出…" }.into(), false));
                tell(backup(port, import, &zip));
            }
            backing.store(false, Ordering::Release);
        });
    }

    /// 设置 as an imported backup left them on a machine that had none: in use at once, as if read at the start. The
    /// window stays as it is (its width, the mini panel).
    fn adopt_settings(&mut self) {
        let Some(theirs) = kit::platform::read::<Saved>(&radar_core::data::dir(), "ui", |text| serde_json::from_str(text).ok()) else { return };
        let (was, used) = (self.view.prefs, self.in_use());
        (self.view.prefs, self.saved.prefs, self.saved.game) = (theirs.prefs, theirs.prefs, theirs.game);
        self.word_games();
        // the server runs one model and follows one install
        if self.own && ((was.model, was.personal) != (theirs.prefs.model, theirs.prefs.personal) || self.in_use() != used) {
            crate::serve(self.port, self.chosen().map(|i| self.games[i].path.as_path()), self.view.prefs);
            self.live = Model::default();
        }
        self.bump_scene();
    }

    /// The battle on show: the live one, or one opened from 战绩 or 历史.
    fn model(&self) -> &Model {
        self.opened.as_ref().map_or(&self.live, |o| &o.1)
    }

    fn clear_nav(&mut self) {
        self.marks.nav = None;
        self.view.fx.nav = f32::INFINITY;
        self.view.fx.nav_from = None;
        self.nav_bar.set(None);
        self.bump_scene();
    }

    fn is_zoomed(&self) -> bool {
        #[cfg(test)]
        if let Some(zoomed) = self.zoomed_override {
            return zoomed;
        }
        self.post.as_ref().is_some_and(|(_, w)| w.is_zoomed())
    }

    fn live_starts(&self) -> u64 {
        #[cfg(test)]
        if let Some(starts) = self.starts_override {
            return starts;
        }
        crate::STARTS.load(Ordering::Acquire)
    }

    fn reset_bar_hint(&mut self) {
        self.bar_hint.set(false);
        self.view.bar_hint = false;
    }

    fn hotkey_slots(&self) -> [(i32, Option<HotkeyBind>); 2] {
        [(HK_TOGGLE, self.saved.hotkey_toggle), (HK_SWITCH, self.saved.hotkey_switch)]
    }

    fn set_capturing_hotkey(&mut self, next: Option<usize>) {
        self.transition_hotkey_capture(next, None);
    }

    fn transition_hotkey_capture(&mut self, next: Option<usize>, committed: Option<usize>) {
        let was = self.view.capturing_hotkey;
        if was == next {
            return;
        }
        self.view.capturing_hotkey = next;
        let slots = self.hotkey_slots();
        match (was, next) {
            (None, Some(_)) => {
                for (id, bind) in slots {
                    if bind.is_some() {
                        self.ops.push(Op::UnregisterHotKey(id));
                    }
                }
            }
            (Some(_), None) => {
                // On commit, register the untouched slot first so a duplicate binding conflicts on the newly edited slot;
                // on cancel, keep the previously non-conflicted slot first so ownership and conflict state do not flip.
                let order = match committed {
                    Some(slot) if slot < 2 => [1 - slot, slot],
                    _ if self.view.hotkey_conflict[0] && !self.view.hotkey_conflict[1] => [1, 0],
                    _ => [0, 1],
                };
                for i in order {
                    if let Some(b) = slots[i].1 {
                        self.ops.push(Op::RegisterHotKey { id: slots[i].0, modifiers: b.modifiers, vk: b.vk });
                    }
                }
            }
            _ => {}
        }
    }

    fn go(&mut self, tab: Tab) {
        self.layout_pending = None;
        self.reset_bar_hint();
        self.view.nav_menu = false;
        self.set_capturing_hotkey(None);
        self.marks.nav = None;
        self.view.fx.nav = f32::INFINITY;
        self.view.fx.nav_from = None;
        if !matches!(tab, Tab::Focus | Tab::Roster | Tab::Numbers) {
            self.nav_bar.set(None);
        }
        self.dismiss_note_input();
        self.dismiss_feedback_input();
        if matches!(tab, Tab::Focus | Tab::Roster) {
            self.last_battle_tab = tab;
        }
        // a page change still leaving (a row clicked just before) is dropped: this one is the latest
        (self.pending, self.marks.leave) = (None, None);
        if matches!(tab, Tab::Stats | Tab::History | Tab::Settings | Tab::Notebook | Tab::Help) {
            (self.opened, self.playback) = (None, None);
        }
        if tab == Tab::Help {
            self.refresh_feedback_quota();
        }
        if tab == Tab::Settings && self.post.is_some() {
            self.relist(); // an install added or removed while the window was open
        }
        if matches!(tab, Tab::Stats | Tab::History) {
            // what was read before stays on show until the new answers are here
            self.fetch(|port| get::<Vec<Past>>(port, "/history").map(|h| News::History(h.into_iter().map(Past::settled).collect())));
            self.marks.grow = Some(self.now);
        }
        if matches!(tab, Tab::Stats | Tab::History | Tab::Settings) {
            let acc = self.account;
            self.fetch(move |port| Some(get_recent(port, acc)));
        }
        self.want_recent.store(matches!(tab, Tab::Stats | Tab::History | Tab::Settings), Ordering::Relaxed);
        let stats = view::Stats { rows: Scroll::default(), ships: Scroll::default(), flash: None, ..self.view.stats };
        self.book_open.clear();
        self.book = None;
        self.drop_tag = None;
        (self.marks.roster_open, self.marks.help_open, self.marks.book_fold, self.marks.book_open) = (None, None, (None, None), None);
        let mod_ask = self.view.mod_ask.filter(|a| !matches!(a, Ask::DropTag | Ask::DropPerson(_)));
        self.view = View { tab, open: None, note_all: false, help: None, help_cat: 0, help_tab: view::HelpTab::Help, mod_ask, pane: Scroll::default(), list: Scroll::default(), stats, bar_hint: false, ..self.view };
        self.bump_scene();
    }

    /// Immediate tab switch with directional elastic entrance (0ms leave delay).
    fn switch_tab(&mut self, tab: Tab) {
        if tab == self.view.tab && self.opened.is_none() {
            return;
        }
        let dir = if self.opened.is_some() && matches!(tab, Tab::Stats | Tab::History | Tab::Settings | Tab::Notebook | Tab::Help) {
            -1.0
        } else if tab_order(tab) >= tab_order(self.view.tab) {
            1.0
        } else {
            -1.0
        };
        let side = view::side_color(self.model(), self.view.prefs.new_win_model);
        let nav_from = (tab != self.view.tab && matches!(tab, Tab::Focus | Tab::Roster | Tab::Numbers))
            .then(|| self.nav_bar.get())
            .flatten();
        self.go(tab);
        if let Some(from) = nav_from {
            self.view.fx.nav_from = Some(from);
            self.view.fx.nav = 0.0;
            self.marks.nav = Some(self.now);
        }
        self.view.fx.dir = dir;
        if view::side_color(self.model(), self.view.prefs.new_win_model) != side {
            (self.view.fx.side_from, self.marks.side) = (side, Some(self.now));
        }
        self.marks.arrive = Some(self.now);
    }

    /// A change of page: the old one leaves first, then `go` happens.
    fn leave(&mut self, go: Go, dir: f32) {
        self.view.fx.dir = dir;
        if self.marks.leave.is_none() {
            self.marks.leave = Some(self.now);
        }
        self.pending = Some(go);
    }
    fn arrive(&mut self, go: Go) {
        let side = view::side_color(self.model(), self.view.prefs.new_win_model);
        match go {
            Go::Tab(tab) => self.go(tab),
            Go::Open(id) => self.open(id),
            Go::Back => self.back(),
        }
        if view::side_color(self.model(), self.view.prefs.new_win_model) != side {
            (self.view.fx.side_from, self.marks.side) = (side, Some(self.now));
        }
        self.marks.arrive = Some(self.now);
    }

    fn open(&mut self, id: Id) {
        let Some(past) = self.history.as_ref().and_then(|h| h.iter().find(|p| p.id == id.as_str())) else { return };
        let id = past.id.clone();
        let mut m = Model::of_past(past);
        m.brief = self.recent.as_ref().and_then(|g| g.answer.battles.get(&id)).cloned();
        let from = self.view.tab;
        self.kept = Some(Kept { pane: self.view.pane, list: self.view.list, rows: self.view.stats.rows, ships: self.view.stats.ships });
        self.go(Tab::Focus);
        self.clear_nav();
        self.want_recent.store(true, Ordering::Relaxed);
        (self.view.from, self.view.stats.flash) = (from, Some(Id::of(&id)));
        self.fetch_of(&id, "curve", News::Curve);
        self.fetch_of(&id, "pulls", News::Pulls);
        self.fetch_of(&id, "players", News::Did);
        self.fetch_of(&id, "swings", |id, s| News::Swings(Some(id), 0, s));
        self.fetch_of(&id, "review", News::Review);
        self.opened = Some((id, m));
        self.bump_scene();
    }

    /// 录像回放: the user picks a replay, the server finds or makes its log, and it opens at its first swing. One at a
    /// time, on a thread of its own from the dialog on.
    fn pick_replay(&mut self) {
        let Some((post, waker)) = self.post.clone() else { return };
        if self.replaying.swap(true, Ordering::AcqRel) {
            return;
        }
        let (port, owner, replaying, lang) = (self.port, dialog::owner(), self.replaying.clone(), self.view.prefs.lang);
        let folder = self.in_use().map(|i| self.games[i].path.join("replays"));
        std::thread::spawn(move || {
            crate::lang::set(lang);
            let tell = |news: News| {
                let _ = post.send(news);
                waker.wake();
            };
            if let Some(file) = dialog::pick_replay(owner, folder) {
                tell(News::Replay(Err("正在准备，没记录过的要重跑几十秒…".into())));
                tell(replay(port, &file));
            }
            replaying.store(false, Ordering::Release);
        });
    }

    /// A replayed battle comes in: on show at once, with the way back to 设置.
    fn show_replay(&mut self, p: Playback) {
        self.kept = Some(Kept { pane: self.view.pane, list: self.view.list, rows: self.view.stats.rows, ships: self.view.stats.ships });
        self.go(Tab::Focus);
        self.clear_nav();
        self.view.from = Tab::Settings;
        self.opened = Some((REPLAY.into(), p.model()));
        self.playback = Some(p);
        self.bump_scene();
    }

    /// The replayed battle at second `sec`, to the second.
    fn seek(&mut self, sec: f64) {
        let Some(p) = self.playback.as_mut() else { return };
        let at = sec.clamp(0.0, p.end).round();
        if at != p.at {
            p.at = at;
            self.opened = Some((REPLAY.into(), p.model()));
            self.bump_scene();
        }
    }

    /// The curve of the replay strip under the pointer at `x`: its hit area is 8 wider than the curve at each side.
    fn scrub(&mut self, x: f32) {
        let area = self.hits.borrow().iter().find(|h| h.1 == Hit::Scrub).map(|h| h.0);
        if let (Some(r), Some(end)) = (area, self.playback.as_ref().map(|p| p.end)) {
            self.seek(f64::from((x - r.x - 8.0) / (r.w - 16.0).max(1.0)) * end);
        }
    }

    /// Asks for `/history/{id}/{what}` once; `news` says what it is when it comes.
    fn fetch_of<T: DeserializeOwned + 'static>(&self, id: &str, what: &'static str, news: fn(String, T) -> News) {
        let id = id.to_string();
        self.fetch(move |port| get(port, &format!("/history/{id}/{what}")).map(|t| news(id, t)));
    }

    /// Asks for the review of the live battle if it is over and `news` says there is something new to tell it by.
    fn review_live(&self, news: bool) {
        if let Some(id) = self.live.battle.as_ref().filter(|_| news && self.live.ended).and_then(Battle::id) {
            self.fetch_of(&id, "review", News::Review);
        }
    }

    /// The battle opened, if it is still the one with this id: a slow answer must not land on the battle opened after it.
    fn opened_as(&mut self, id: &str) -> Option<&mut Model> {
        self.opened.as_mut().filter(|o| o.0 == id).map(|o| &mut o.1)
    }

    /// Back to where the battle was opened from, scrolled as it was; its row lights up.
    fn back(&mut self) {
        let flash = self.view.stats.flash;
        self.go(self.view.from);
        if let Some(k) = self.kept.take() {
            (self.view.pane, self.view.list, self.view.stats.rows, self.view.stats.ships) = (k.pane, k.list, k.rows, k.ships);
        }
        self.view.stats.flash = flash;
        self.marks.flash = Some(self.now);
    }

    /// Active mode's summary for the current account (as shown on 战绩).
    fn active_summary(&self) -> Option<&recent::Summary> {
        let g = self.recent.as_ref()?;
        let mode = view::active_mode(self.view.mode, &view::stats_mode_segments(&g.answer));
        g.answer.summary_for(mode.key())
    }

    /// Mode actually highlighted on the current page (accounting for per-page fallback).
    fn shown_mode(&self) -> recent::BattleMode {
        match self.view.tab {
            Tab::Stats => self.recent.as_ref().map_or(self.view.mode, |g| view::active_mode(self.view.mode, &view::stats_mode_segments(&g.answer))),
            Tab::History => view::active_mode(self.view.mode, &view::mode_segments(&self.lists())),
            _ => self.view.mode,
        }
    }

    /// Switches the session-only mode shared by 战绩 and 历史.
    fn set_mode(&mut self, mode: recent::BattleMode) {
        if self.view.mode == mode {
            return;
        }
        let prev_shown = self.shown_mode();
        let segs = match self.view.tab {
            Tab::Stats => self.recent.as_ref().map_or_else(Vec::new, |g| view::stats_mode_segments(&g.answer)),
            Tab::History => view::mode_segments(&self.lists()),
            _ => Vec::new(),
        };
        self.view.fx.mode_from = segs.iter().position(|(m, _)| *m == prev_shown).unwrap_or(0);
        self.view.mode = mode;
        (self.view.stats.day, self.view.stats.shown, self.view.stats.pick) = (None, None, None);
        (self.view.pane, self.view.list, self.view.stats.rows, self.view.stats.ships) = Default::default();
        self.reset_bar_hint();
        self.view.stats.open = [false; 2];
        self.view.stats.flash = None;
        if mode == recent::BattleMode::Clan && matches!(self.view.stats.sort, Some((recent::By::Pr, _))) {
            self.view.stats.sort = None;
        }
        (self.marks.out, self.marks.marker) = (None, None);
        (self.marks.mode, self.marks.enter, self.marks.grow) = (Some(self.now), Some(self.now), Some(self.now));
    }

    /// Falls back to a mode with battles when the current account has none in `self.view.mode`.
    fn sync_mode(&mut self) {
        let hist = view::mode_segments(&self.lists());
        let stats = self.recent.as_ref().map_or_else(Vec::new, |g| view::stats_mode_segments(&g.answer));
        if hist.iter().any(|(m, _)| *m == self.view.mode) || stats.iter().any(|(m, _)| *m == self.view.mode) {
            return;
        }
        let next = view::active_mode(self.view.mode, if !hist.is_empty() { &hist } else { &stats });
        if next != self.view.mode {
            self.set_mode(next);
        }
    }

    /// The rows of the day list, top down: the total, then the days newest first.
    fn day_index(&self, day: Option<Day>) -> f32 {
        let days = self.active_summary().map(|s| s.days.keys().rev().map(|k| Day::of(k)).collect::<Vec<_>>()).unwrap_or_default();
        day.and_then(|d| days.iter().position(|k| *k == d)).map_or(0.0, |i| i as f32 + 1.0)
    }

    fn pick_day(&mut self, day: Option<Day>) {
        if self.view.stats.day == day {
            return;
        }
        let target_from = self.day_index(self.view.stats.day);
        self.view.fx.marker_from = if let Some(t) = self.marks.marker
            && ((self.now - t) as f32) < view::anim::DAY_MARKER_D
        {
            let k = view::anim::ease_at(&view::anim::DAY_MARKER, (self.now - t) as f32, view::anim::DAY_MARKER_D);
            self.view.fx.marker_from + (target_from - self.view.fx.marker_from) * k
        } else {
            target_from
        };
        self.view.stats.day = day;
        self.view.stats.pick = None;
        self.reset_bar_hint();
        self.marks.marker = Some(self.now);
        self.marks.out = Some(self.now);
    }

    fn current_now(&self) -> f64 {
        self.clock_sync.map_or(self.now, |(base, at)| base + at.elapsed().as_secs_f64())
    }

    fn ensure_main_hwnd(&mut self) -> isize {
        if self.main_hwnd == 0 && self.post.is_some() {
            self.main_hwnd = mini_win::find_main_hwnd();
        }
        self.main_hwnd
    }

    fn sync_mini(&mut self) {
        if !self.mini_open {
            return;
        }
        let content_h = view::mini_size(&self.view.prefs.mini).1;
        let px_scale = self.mini_win.as_ref().map_or(self.view.scale.max(0.5), MiniWin::scale_now);
        let mini_view = View {
            prefs: self.view.prefs,
            mini_open: true,
            locked: self.mini_locked,
            hover: self.mini_hover,
            fx: self.view.fx,
            update: self.view.update,
            size: (self.mini_width, content_h),
            scale: px_scale,
            ui_scale: self.view.ui_scale * self.mini_scale,
            ..Default::default()
        };
        let page = view::mini(&self.live, &mini_view, self.measure.as_ref());
        let animating = self.view.fx.alert < view::ALERT_PULSE.0;
        if let Some(win) = &self.mini_win {
            win.set_content_height(page.wanted);
            win.update(page.scene, page.hits, animating);
        }
    }

    fn launch_mini_win(&mut self) {
        let Some((post, waker)) = self.post.clone() else { return };
        let main_hwnd = self.ensure_main_hwnd();
        let content_h = view::mini_size(&self.view.prefs.mini).1;
        if self.mini_win.is_none() {
            self.mini_win = MiniWin::open(
                main_hwnd,
                self.saved.mini_pos,
                self.mini_width,
                self.mini_scale,
                self.view.ui_scale,
                content_h,
                post,
                waker,
            );
        }
        self.sync_mini();
        if let Some(win) = &self.mini_win {
            win.set_locked(self.mini_locked);
        }
        if !self.overlay_open {
            if let Some(win) = &self.mini_win {
                win.show();
            }
            mini_win::minimize_main(main_hwnd);
        }
    }

    fn mini(&mut self, on: bool) {
        self.clear_nav();
        self.set_capturing_hotkey(None);
        self.dismiss_note_input();
        self.dismiss_feedback_input();
        self.dirty_save_at = None;
        self.saved.mini = on;
        if on {
            let (fw, fh) = if !self.overlay_open && !self.is_zoomed() && self.view.size.0 >= MIN.0 && self.view.size.1 >= MIN.1 {
                self.last_framed_size = self.view.size;
                self.view.size
            } else {
                self.last_framed_size
            };
            self.saved.width = fw;
            self.saved.height = Some(fh);
            self.mini_width = self.saved.mini_width.map(clamp_mini_width).unwrap_or(self.mini_width);
            self.mini_scale = self.saved.mini_scale.map(clamp_mini_scale).unwrap_or(self.mini_scale);
            self.mini_open = true;
            self.mini_locked = self.saved.locked;
            self.mini_hover = None;
            self.view.mini_open = true;
            self.view.locked = self.mini_locked;
            self.launch_mini_win();
        } else {
            self.mini_win = None;
            self.mini_open = false;
            self.mini_hover = None;
            self.view.mini_open = false;
            self.view.locked = self.saved.locked;
        }
        (self.pointer, self.pressed, self.held) = (None, None, None);
        self.save();
        self.bump_scene();
    }

    /// The roster's layout as `layout.json` has it now, when it changed since it was last read or written here: the
    fn reread_layout(&mut self) {
        let at = std::fs::metadata(radar_core::data::dir().join(format!("{}.json", Layout::FILE))).and_then(|m| m.modified()).ok();
        if at != self.layout_at {
            self.apply_layout(at, Layout::read());
        }
    }

    /// Background check of `layout.json` for `tick()`; posts `News::Layout` only when `modified()` changed.
    fn poll_layout(&mut self) {
        let Some((post, waker)) = self.post.clone() else { return };
        if self.layout_checking.swap(true, Ordering::AcqRel) {
            return;
        }
        let prev_at = self.layout_at;
        let epoch = self.layout_epoch;
        let flag = self.layout_checking.clone();
        std::thread::spawn(move || {
            let at = std::fs::metadata(radar_core::data::dir().join(format!("{}.json", Layout::FILE))).and_then(|m| m.modified()).ok();
            if at != prev_at {
                let layout = Layout::read();
                let _ = post.send(News::Layout { epoch, at, layout });
                waker.wake();
            }
            flag.store(false, Ordering::Release);
        });
    }

    fn apply_layout(&mut self, at: Option<std::time::SystemTime>, layout: Option<Layout>) {
        self.layout_at = at;
        if let Some(l) = layout {
            let taller = l.mini != self.view.prefs.mini;
            let p = &mut self.view.prefs;
            (p.ape, p.figs, p.figs_live, p.mini, p.group) = (l.ape, l.figs, l.figs_live, l.mini, l.group);
            self.clear_nav();
            self.bump_scene();
            // The independent mini window automatically adjusts its height to match the updated bands.
            if taller && self.mini_open {
                self.sync_mini();
            }
        }
    }
    /// One-shot migration for existing users: switch `layout.json` to 海猴式 once, keeping `figs`, `figs_live`, `mini`.
    fn migrate_ape_default(&mut self) {
        if self.saved.ape_default_v1 {
            return;
        }
        let p = self.view.prefs;
        let group = p.group;
        let migrated = Layout { ape: true, figs: p.figs, figs_live: p.figs_live, mini: p.mini, group };
        if self.write_layout_of(migrated) {
            self.view.prefs.ape = true;
            self.view.prefs.group = group;
            self.saved.ape_default_v1 = true;
            self.save();
        }
    }

    fn write_layout(&mut self) {
        let p = self.view.prefs;
        self.write_layout_of(Layout { ape: p.ape, figs: p.figs, figs_live: p.figs_live, mini: p.mini, group: p.group });
    }

    fn write_layout_of(&mut self, layout: Layout) -> bool {
        // as `save`: a window under test writes nothing
        if self.post.is_none() {
            return true;
        }
        let ok = layout.write().is_ok();
        if ok {
            self.layout_epoch = self.layout_epoch.wrapping_add(1);
            self.layout_at = std::fs::metadata(radar_core::data::dir().join(format!("{}.json", Layout::FILE))).and_then(|m| m.modified()).ok();
        }
        ok
    }

    fn take_layout_port(&mut self) -> Option<u16> {
        let (launch, deadline) = self.layout_pending?;
        if self.now >= deadline || self.pending.is_some() || launch != crate::STARTS.load(Ordering::Acquire) {
            self.layout_pending = None;
            return None;
        }
        let port = crate::server_port(self.port)?;
        self.layout_pending = None;
        Some(port)
    }

    fn open_layout_if_ready(&mut self) {
        if let Some(port) = self.take_layout_port() {
            dialog::open_url(format!("http://127.0.0.1:{port}/layout?key={}&lang={}", local_key(), self.view.prefs.lang.code()));
        }
    }

    fn click(&mut self, hit: Hit) {
        self.bump_scene();
        if hit != Hit::NavMore {
            self.view.nav_menu = false;
        }
        if !matches!(hit, Hit::HotkeyRecord(_) | Hit::HotkeyClear(_)) {
            self.set_capturing_hotkey(None);
        }
        match hit {
            Hit::NavMore => {
                self.view.nav_menu = !self.view.nav_menu;
            }
            Hit::NavDismiss => {
                self.view.nav_menu = false;
            }
            Hit::UiScale(pct) => {
                let scale = match pct {
                    80 => 0.8,
                    90 => 0.9,
                    110 => 1.1,
                    _ => 1.0,
                };
                self.saved.ui_scale = scale;
                self.view.ui_scale = scale;
                self.clear_nav();
                self.ops.push(Op::Scale(scale));
                if let Some(win) = &self.mini_win {
                    win.set_global_scale(scale);
                }
                self.sync_mini();
                self.save();
            }
            Hit::HotkeyRecord(slot) if slot < 2 => {
                let next = if self.view.capturing_hotkey == Some(slot) { None } else { Some(slot) };
                self.set_capturing_hotkey(next);
            }
            Hit::HotkeyClear(slot) if slot < 2 => {
                self.view.hotkeys[slot] = None;
                self.view.hotkey_conflict[slot] = false;
                let id = if slot == 0 {
                    self.saved.hotkey_toggle = None;
                    HK_TOGGLE
                } else {
                    self.saved.hotkey_switch = None;
                    HK_SWITCH
                };
                self.set_capturing_hotkey(None);
                self.ops.push(Op::UnregisterHotKey(id));
                self.save();
            }
            Hit::HotkeyRecord(_) | Hit::HotkeyClear(_) => {
                self.set_capturing_hotkey(None);
            }
            // ShellExecuteW hands a URL to the default browser with no console flash; the page saves with the server's key
            Hit::Figs => {
                self.layout_pending = Some((crate::STARTS.load(Ordering::Acquire), self.now + crate::PORT_WAIT.as_secs_f64()));
                self.open_layout_if_ready();
            }
            Hit::Tab(tab) => self.switch_tab(tab),
            Hit::Player(enemy, row) => {
                let this = Some((enemy, row));
                self.view.open = if self.view.open == this { None } else { this };
                self.view.note_all = false;
                self.reset_bar_hint();
                if self.view.open.is_some() {
                    self.marks.roster_open = Some(self.now);
                    if self.opened.is_none() {
                        self.ask_seven(enemy, row);
                    }
                }
            }
            Hit::Retry => self.fetch(|port| {
                ask(port, "POST /refresh");
                None
            }),
            Hit::Open(id) => {
                if self.history.as_ref().is_some_and(|h| h.iter().any(|p| p.id == id.as_str())) {
                    self.leave(Go::Open(id), 1.0);
                }
            }
            Hit::Back => self.leave(Go::Back, -1.0),
            Hit::Day(day) => self.pick_day(day),
            Hit::DayLink(day) => {
                let s = &mut self.view.stats;
                (s.day, s.shown, s.pick) = (Some(day), Some(day), None);
                self.leave(Go::Tab(Tab::Stats), 1.0);
            }
            Hit::Pick(id) => {
                let s = &mut self.view.stats;
                s.pick = if s.pick == Some(id) { None } else { Some(id) };
                self.reset_bar_hint();
                self.marks.pick = Some(self.now);
            }
            Hit::Fold(table) => {
                let i = usize::from(table == Table::Ships);
                self.view.fx.fold[i].1 = self.heights.get()[i];
                self.view.stats.open[i] = !self.view.stats.open[i];
                self.marks.fold[i] = Some(self.now);
                if !self.view.stats.open[i] {
                    let s = &mut self.view.stats;
                    *if table == Table::Rows { &mut s.rows } else { &mut s.ships } = Scroll::default();
                }
                self.reset_bar_hint();
            }
            Hit::Sort(by) => self.view.stats.sort = recent::next_sort(self.view.stats.sort, by),
            Hit::Mode(mode) => {
                if self.shown_mode() != mode {
                    self.set_mode(mode);
                }
            }
            Hit::Reload => {
                let acc = self.account;
                self.fetch(move |port| Some(get_recent(port, acc)));
            }
            Hit::Account => self.cycle_account(),
            Hit::Toggle(which) => {
                let p = &mut self.view.prefs;
                match which {
                    Toggle::Zh => p.zh = !p.zh,
                    Toggle::Karma => p.karma = !p.karma,
                    Toggle::Yuyuko => p.yuyuko = !p.yuyuko,
                    // ticked: on only once the user says yes in the window that asks (`Hit::ModYes`);
                    // Lesta installs do not support StreamerMode or its APIv1 friends mod
                    Toggle::Streamer if !p.streamer => {
                        if self.in_use().is_some_and(|i| radar_core::streamer::is_lesta(&self.games[i].path)) {
                            self.look_at_friends();
                            return;
                        }
                        self.ask_mod(Ask::Streamer);
                        return;
                    }
                    Toggle::Streamer => p.streamer = false,
                    Toggle::NewModel => p.new_win_model = !p.new_win_model,
                    Toggle::Personal => p.personal = !p.personal,
                    Toggle::Update => p.update = !p.update,
                    Toggle::Stats => p.stats = !p.stats,
                    Toggle::Relay => p.relay = !p.relay,
                    Toggle::Upload(i) => p.uploads[i] = !p.uploads[i],
                    Toggle::Full => p.model = if p.model == Mode::Full { Mode::NoApi } else { Mode::Full },
                }
                self.save();
                if which == Toggle::Streamer {
                    self.friends_mod();
                }
                // the server runs one model (and sends the online count or not); the battle on show is followed again
                // from its start by the new one
                if matches!(which, Toggle::Full | Toggle::Personal | Toggle::Relay | Toggle::Stats | Toggle::Upload(_)) && self.own {
                    crate::serve(self.port, self.chosen().map(|i| self.games[i].path.as_path()), self.view.prefs);
                    self.live = Model::default();
                }
            }
            Hit::Maps(which) => {
                self.view.prefs.maps = which;
                self.save();
            }
            Hit::Lang(which) => {
                self.view.prefs.lang = which;
                crate::lang::set(which);
                self.clear_nav();
                self.save();
            }
            // ShellExecuteW hands a URL to the default browser, and opens no console as `cmd /c start` would
            Hit::GitHub => dialog::open_url("https://github.com/Simohara/potato-radar"),
            // the newest exe over the first mirror, for whoever the program could not update
            Hit::Manual => dialog::open_url(update::manual()),
            Hit::Import => {
                let acc = self.account;
                self.fetch(move |port| {
                    ask(port, "POST /import");
                    Some(get_recent(port, acc))
                });
            }
            Hit::Export => self.back_up(false),
            Hit::ImportData => self.back_up(true),
            Hit::Check if self.view.update == Update::Found => self.ask_update(),
            Hit::Check => self.check(),
            Hit::UpdateNow => self.take(),
            Hit::UpdateLater => {
                // a failed or swapped update stays Failed on 知道了 (no 有新版 badge, manual link stays);
                // a deferred restart closes its notice; 稍后 on the before-update dialog leaves it Found
                self.view.update = match self.view.update {
                    Update::Broken(why) => Update::Failed(why),
                    Update::Waiting(_) => Update::Waiting(false),
                    _ => Update::Found,
                };
                if self.view.news.is_some() {
                    self.view.fold = u64::MAX;
                    self.view.log = Scroll::default();
                }
            }
            Hit::Release(i) if i < 64 => {
                self.view.fold ^= 1u64 << i;
                if (self.view.fold & (1u64 << i)) != 0 {
                    self.marks.release_fold = (Some(i), Some(self.now));
                }
            }
            Hit::Release(_) => {}
            Hit::FoldAll => {
                let n = if self.view.update == Update::Asking && let Some((_, r)) = &self.release {
                    view::before_entries(r, update::running()).len()
                } else if let Some(prev) = self.view.news {
                    view::news_entries(prev, update::running()).len()
                } else {
                    0
                };
                let mask = if n >= 64 { u64::MAX } else { (1u64 << n).wrapping_sub(1) };
                self.view.fold = if n > 0 && (self.view.fold & mask) == mask { 0 } else { mask };
            }
            Hit::Releases => dialog::open_url("https://github.com/Simohara/potato-radar/releases"),
            Hit::Seen => {
                self.view.news = None;
                self.view.log = Scroll::default();
                crate::news::stop();
                crate::news::clean(&crate::changelog::parse(crate::changelog::OWN), &crate::news::dir());
                let running = update::running();
                if self.saved.seen != running {
                    self.saved.seen = running.into();
                    self.save();
                }
            }
            Hit::Told => (self.view.told, self.view.purged) = (false, false),
            // the server held back what goes to the author's server till now: started again with what was chosen
            Hit::Shared => {
                (self.view.share_ask, self.view.prefs.share_asked) = (false, true);
                self.save();
                if self.own && (self.view.prefs.relay || self.view.prefs.stats) {
                    crate::serve(self.port, self.chosen().map(|i| self.games[i].path.as_path()), self.view.prefs);
                    self.live = Model::default();
                }
                // the first start: to 设置, where the switches and the unread replays are (user, 2026-12-17: "冷启动时自动跳转到设置提示一下");
                // after the restart, so that its /recent goes to the server started again
                self.go(Tab::Settings);
            }
            Hit::Game(i) if i < self.games.len() => {
                let serves = self.serves_on_pick(i, crate::running());
                if self.chosen() != Some(i) {
                    self.saved.game = Some(self.games[i].path.clone());
                    self.save();
                    self.friends_mod();
                }
                if serves {
                    crate::serve(self.port, Some(&self.games[i].path), self.view.prefs);
                    self.live = Model::default();
                }
                self.word_games();
            }
            Hit::Game(_) => {}
            Hit::GameDir => self.pick_game(),
            Hit::Mini => self.mini(!self.mini_open),
            Hit::MiniClose => self.mini(false),
            Hit::Restore => {
                let main_hwnd = self.ensure_main_hwnd();
                mini_win::restore_main(main_hwnd);
            }
            Hit::Lock if self.mini_open => {
                self.mini_locked = !self.mini_locked;
                self.saved.locked = self.mini_locked;
                self.view.locked = self.mini_locked;
                if self.mini_locked {
                    self.mini_hover = None;
                }
                self.sync_mini();
                if let Some(win) = &self.mini_win {
                    win.set_locked(self.mini_locked);
                }
                self.save();
            }
            Hit::Lock => {}
            Hit::Replay => self.pick_replay(),
            Hit::Node(i) => {
                if let Some(to) = self.playback.as_ref().and_then(|p| p.swings.get(i)).map(|s| s.to) {
                    self.seek(to);
                }
            }
            Hit::NoteTag(i) => {
                if let Some((account, name, _)) = self.noted() {
                    let tag = self.notes.choices(&account).get(i).map(|t| t.to_string());
                    self.note(&account, &name, |n, now| tag.into_iter().for_each(|t| n.toggle(&account, &name, &t, now)));
                }
            }
            // not while a line's box is open: its edit comes back by index, which a delete would shift onto the next line
            Hit::NoteDel(i) if !self.noting.load(Ordering::Acquire) => {
                if let Some((account, name, _)) = self.noted() {
                    self.note(&account, &name, |n, now| n.edit(&account, &name, i, "", now));
                }
            }
            Hit::NoteDel(_) => {}
            Hit::NoteMake | Hit::NoteAdd | Hit::NoteEdit(_) => self.type_note(hit),
            Hit::NoteAll => {
                self.view.note_all = !self.view.note_all;
                self.reset_bar_hint();
            }
            Hit::Book(sec, account) => {
                let section = if sec == 0 {
                    Some(BookSec::Recent)
                } else {
                    view::notebook_sections(&self.notes).into_iter().nth(sec - 1).map(BookSec::from_section)
                };
                if let Some(section) = section {
                    let this = (section, account);
                    self.book = if self.book.as_ref() == Some(&this) { None } else { Some(this) };
                    self.view.note_all = false;
                    self.reset_bar_hint();
                    if self.book.is_some() {
                        self.marks.book_open = Some(self.now);
                    }
                }
            }
            Hit::BookFold(i) => {
                if let Some(key) = view::notebook_sections(&self.notes).into_iter().nth(i) {
                    if let Some(pos) = self.book_open.iter().position(|k| k == &key) {
                        self.book_open.remove(pos);
                        if self.book.as_ref().is_some_and(|(sec, _)| sec.matches(&key)) {
                            self.book = None;
                            self.view.note_all = false;
                        }
                    } else {
                        self.book_open.push(key);
                        self.marks.book_fold = (Some(i), Some(self.now));
                    }
                    self.reset_bar_hint();
                }
            }
            Hit::BookDropTag(i) => {
                if let Some(Some(tag)) = view::notebook_sections(&self.notes).into_iter().nth(i) {
                    self.drop_tag = Some(tag);
                    self.view.mod_ask = Some(Ask::DropTag);
                }
            }
            Hit::BookDropPerson => {
                if let Some((account, ..)) = self.noted()
                    && let Ok(id) = account.parse::<u64>()
                {
                    self.drop_tag = None;
                    self.view.mod_ask = Some(Ask::DropPerson(id));
                }
            }
            Hit::Contacts => self.contacts(),
            Hit::WatchList => self.pick_watchlist(),
            Hit::Help(i) => {
                self.view.help = if self.view.help == Some(i) { None } else { Some(i) };
                self.reset_bar_hint();
                if self.view.help.is_some() {
                    self.marks.help_open = Some(self.now);
                }
            }
            Hit::HelpCat(c) => {
                if self.view.help_cat != c {
                    self.view.fx.help_cat_from = self.view.help_cat;
                    self.view.fx.help_cat_dir = if c >= self.view.help_cat { 1.0 } else { -1.0 };
                    self.view.help_cat = c;
                    self.view.help = None;
                    self.view.pane = Scroll::default();
                    self.reset_bar_hint();
                    self.marks.help_cat = Some(self.now);
                }
            }
            Hit::HelpTab(sub) => {
                if self.view.help_tab != sub {
                    self.dismiss_feedback_input();
                    self.view.fx.help_tab_dir = if sub == view::HelpTab::Sponsor { 1.0 } else { -1.0 };
                    self.view.help_tab = sub;
                    self.view.pane = Scroll::default();
                    self.reset_bar_hint();
                    self.marks.help_tab = Some(self.now);
                }
            }
            Hit::SponsorAfdian => dialog::open_url("https://ifdian.net/a/Tsurumi2778"),
            Hit::SponsorBmc => dialog::open_url("https://buymeacoffee.com/Simohara"),
            Hit::Feedback if self.view.prefs.share_asked => {
                self.feedback_open = !self.feedback_open;
                self.reset_bar_hint();
                if self.feedback_open {
                    self.marks.feedback_open = Some(self.now);
                    self.refresh_feedback_quota();
                    if self.feedback_remaining == 0 && matches!(self.feedback_status, FeedbackStatus::Idle) {
                        self.feedback_status = FeedbackStatus::OverQuota;
                    }
                } else {
                    self.dismiss_feedback_input();
                }
            }
            Hit::Feedback => {}
            Hit::FeedbackInput => self.open_feedback_input(),
            Hit::FeedbackSend => self.submit_feedback(),
            Hit::FeedbackCancel => {
                self.dismiss_feedback_input();
                self.feedback_seq = self.feedback_seq.wrapping_add(1);
                self.feedback_before_edit = None;
                if let Ok(mut live) = self.feedback_live.lock() {
                    *live = None;
                }
                self.feedback_open = false;
                self.reset_bar_hint();
                if matches!(self.feedback_status, FeedbackStatus::Failed(_)) {
                    self.feedback_status = FeedbackStatus::Idle;
                }
            }
            // a bit of `pick` each, for the 32 listed (Gemini's second review: unguarded)
            Hit::Group(i) if i < 32 => self.view.pick ^= 1 << i,
            Hit::Group(_) => {}
            Hit::MapTag(i) if i < self.found_targets.len() => {
                self.view.map_open = if self.view.map_open == Some(i) { None } else { Some(i) };
                self.reset_bar_hint();
            }
            Hit::MapTag(_) => {}
            Hit::PickTarget(i, choice) if i < self.found.len() && i < self.found_targets.len() => {
                let picked = view::watchlist_target_choices(&self.notes, &self.found[i].tag, &self.found_targets[i]).get(choice).map(|s| (*s).to_string());
                if let Some(tag) = picked {
                    self.found_targets[i] = tag;
                    if i < 32 {
                        self.view.pick |= 1 << i;
                    }
                    self.view.map_open = None;
                    self.reset_bar_hint();
                }
            }
            Hit::PickTarget(_, _) => {}
            Hit::PickTargetCustom(i) => self.type_target(i),
            Hit::Take if self.view.pick != 0 => {
                let pick = self.view.pick;
                let targets = std::mem::take(&mut self.found_targets);
                // the 32 listed only: `pick` has a bit each (Gemini's review, 2026-12-18: a 33rd shifted past it)
                let chosen = std::mem::take(&mut self.found)
                    .into_iter()
                    .take(32)
                    .enumerate()
                    .filter(|(i, _)| pick & (1 << i) != 0)
                    .map(|(i, mut g)| {
                        if let Some(t) = targets.get(i).filter(|t| !t.is_empty()) {
                            g.tag = t.clone();
                        }
                        g
                    })
                    .collect();
                self.view.pick = 0;
                self.view.map_open = None;
                self.took(chosen);
            }
            Hit::Take => {}
            Hit::ModYes => match self.view.mod_ask.take() {
                Some(Ask::Streamer) => {
                    self.view.prefs.streamer = true;
                    self.save();
                    self.friends_mod();
                }
                Some(Ask::Notes) => {
                    let Some(game) = self.in_use().map(|i| self.games[i].path.clone()) else { return };
                    let said = match contacts::install(&game) {
                        Ok(_) => "mod 已装好：重启游戏、进港后再点一次导入",
                        Err(e) => {
                            eprintln!("friends mod not installed in {}: {e}", game.display());
                            "mod 没装上，游戏目录写不进去"
                        }
                    };
                    self.contacts = crate::lang::t(said).into_owned();
                    self.look_at_friends();
                }
                Some(Ask::DropTag) => {
                    if let Some(tag) = self.drop_tag.take() {
                        self.note("", "", |n, _| {
                            n.drop_tag(&tag);
                        });
                    }
                }
                Some(Ask::DropPerson(id)) => {
                    let acc = id.to_string();
                    self.note(&acc, "", |n, _| n.remove(&acc));
                }
                None => {}
            },
            // the mod out of every build, whoever put it in; 主播模式 off too, as on it would put the mod back at the next start
            Hit::DropMod => {
                self.view.prefs.streamer = false;
                self.save();
                let gone = self.in_use().map(|i| self.games[i].path.clone()).map_or(Ok(()), |game| {
                    let gone = radar_core::streamer::drop_mod(&game, true);
                    if let Err(e) = &gone {
                        eprintln!("friends mod not taken out of {}: {e}", game.display());
                    }
                    gone
                });
                self.look_at_friends();
                // after the look: a folder it could not see into is no reason to say it went (Gemini's second review)
                self.drop_failed = gone.is_err();
                // the groups it read, not yet put on, go with it (user, 2026-12-18: "加上"), once it has gone
                if gone.is_ok() && !self.mod_in {
                    self.found.clear();
                    self.view.pick = 0;
                }
            }
            // 主播模式 stays off: on, it would put the mod in at every start; deletes leave everything unchanged
            Hit::ModNo => {
                self.drop_tag = None;
                if self.view.mod_ask.take() == Some(Ask::Notes) {
                    self.contacts = crate::lang::t("没装 mod，没导入").into_owned();
                }
            }
            Hit::Scrub | Hit::PaneBar | Hit::ListBar | Hit::RowsBar | Hit::ShipsBar | Hit::LogBar | Hit::SideBar => {}
        }
    }

    /// Whom 小本本 is about, by account and name: the player opened in 小本本's page, or in the battle on show; and the
    /// battle a line written now is written in (his map and ship, when he is in the one on show).
    fn noted(&self) -> Option<(String, String, Place)> {
        let b = self.model().battle.as_ref();
        let place = |p: &crate::battle::Player| Place { map: b.map_or_else(String::new, |b| b.map.clone()), ship: p.ship.id.clone(), ship_name: p.ship.name.clone(), lesta: p.ship.lesta };
        if self.view.tab == Tab::Notebook {
            let account = self.book.as_ref()?.1;
            let name = self.notes.get(&account.to_string()).map(|n| n.name.clone()).unwrap_or_default();
            let here = b.and_then(|b| b.player(account as i64)).map(place).unwrap_or_default();
            return Some((account.to_string(), name, here));
        }
        let (enemy, row) = self.view.open?;
        let b = b?;
        let p = if enemy { &b.enemies } else { &b.allies }.players.get(row)?;
        Some((p.account_id.clone()?, p.name.clone(), place(p)))
    }

    /// Drops open foldable sections and an opened person row that no longer exist in `self.notes`.
    fn prune_book(&mut self) {
        let secs = view::notebook_sections(&self.notes);
        self.book_open.retain(|k| secs.contains(k));
        if let Some((sec, id)) = self.book.as_ref() {
            let acc = id.to_string();
            let keep = match sec {
                BookSec::Recent => self.notes.recent().iter().take(view::NOTEBOOK_RECENT).any(|(a, _)| *a == acc),
                BookSec::Tag(tag) => self.notes.get(&acc).is_some_and(|n| n.tags.iter().any(|t| t == tag)),
                BookSec::Untagged => self.notes.get(&acc).is_some_and(|n| n.tags.is_empty() && !n.lines.is_empty()),
            };
            if !keep {
                self.book = None;
                self.view.note_all = false;
            }
        }
    }

    /// from. Without this version of the mod in the build the game runs, the window asking whether to put it in opens
    /// (user, 2026-12-17: "要确认安装mod"; "弹窗要标红显示重启游戏，否则mod不会加载，mod只读一次").
    fn contacts(&mut self) {
        let Some(game) = self.in_use().map(|i| self.games[i].path.clone()) else {
            self.contacts = crate::lang::t("没找到游戏目录").into_owned();
            return;
        };
        if radar_core::streamer::is_lesta(&game) {
            self.contacts = crate::lang::t("莱服暂不支持导入好友分组").into_owned();
            return;
        }
        if !contacts::installed(&game) {
            self.ask_mod(Ask::Notes);
            return;
        }
        let t = |s: &str| crate::lang::t(s).into_owned();
        match contacts::read(&game) {
            Some(c) if c.how == "hub" => {
                let groups = c.groups(&t("好友"), &t("黑名单"));
                let read = !groups.is_empty();
                self.found(groups);
                // read into memory first, then the mod out of the game (主播模式 on: kept for it). An empty list is
                // not done: its read 5 minutes on may still find the groups (Gemini's review, 2026-12-18)
                let used = if read { contacts::used(&game, self.view.prefs.streamer) } else { Ok(()) };
                self.look_at_friends();
                if let Err(e) = used {
                    eprintln!("friends mod not taken out of {} after the import: {e}", game.display());
                    // 主播模式 on keeps the mod anyway: only the 小本本 mark failed to go, nothing to tell
                    if !self.view.prefs.streamer {
                        // 设置 shows 删除 mod while it says so, even where the folder could not be looked into
                        self.drop_failed = true;
                        self.contacts = t("读到了，但 mod 没删掉：先导入，再关游戏到 设置 → 主播模式 点「删除 mod」");
                    }
                }
            }
            _ => self.contacts = t("mod 已装好，还没读到名单：重启游戏、进港后再点一次"),
        }
    }

    /// The window asking whether the friends mod may go into the game, saying where it would go.
    fn ask_mod(&mut self, ask: Ask) {
        self.drop_tag = None;
        let game = self.in_use().map(|i| self.games[i].path.clone());
        self.mod_at = game.map_or_else(String::new, |g| contacts::dir(&g).map_or_else(|| g.display().to_string(), |d| d.display().to_string()));
        self.view.mod_ask = Some(ask);
    }

    /// 导入 ApeRadar 名单: picks a `WatchList.json` on a thread of its own (read-only) and parses its categories for the group picker.
    fn pick_watchlist(&mut self) {
        let Some((post, waker)) = self.post.clone() else { return };
        if self.watchlist_picking.swap(true, Ordering::AcqRel) {
            return;
        }
        let (owner, picking, lang) = (dialog::owner(), self.watchlist_picking.clone(), self.view.prefs.lang);
        std::thread::spawn(move || {
            crate::lang::set(lang);
            if let Some(path) = dialog::pick_watchlist(owner) {
                let t = |s: &str| crate::lang::t(s).into_owned();
                let res = notes::read_aperadar_watchlist(&path, &t("正面"), &t("负面"), &t("外挂/脚本")).map_err(|e| {
                    eprintln!("ApeRadar WatchList not read ({}): {e}", path.display());
                    if e.kind() == std::io::ErrorKind::InvalidData {
                        t("文件格式不对，请选 ApeRadar 的 WatchList.json")
                    } else {
                        t("文件没读出来")
                    }
                });
                let _ = post.send(News::WatchList(res));
                waker.wake();
            }
            picking.store(false, Ordering::Release);
        });
    }

    /// The groups read from the game, to pick from before any goes on.
    fn found(&mut self, groups: Vec<radar_core::notes::Group>) {
        self.found_from = ImportFrom::Contacts;
        self.view.pick = 0;
        self.view.map_open = None;
        self.found_targets.clear();
        self.contacts = crate::lang::t(if groups.is_empty() { "游戏里没读到好友和分组" } else { "读到了，选要导入的分组" }).into_owned();
        self.found = groups;
    }

    /// The groups read from an ApeRadar `WatchList.json`, to pick from before any goes on.
    fn found_watchlist(&mut self, groups: Vec<radar_core::notes::Group>) {
        self.found_from = ImportFrom::WatchList;
        self.view.pick = 0;
        self.view.map_open = None;
        self.found_targets = groups.iter().map(|g| g.tag.clone()).collect();
        self.watchlist = crate::lang::t(if groups.is_empty() { "文件里没有可导入的名单" } else { "读到了，选要导入的分组" }).into_owned();
        self.found = groups;
        self.bump_scene();
    }

    /// The groups picked for import, put on: how many people that changed, and how many each group has.
    fn took(&mut self, groups: Vec<radar_core::notes::Group>) {
        if groups.is_empty() {
            let empty = crate::lang::t(match self.found_from {
                ImportFrom::Contacts => "游戏里没读到好友和分组",
                ImportFrom::WatchList => "文件里没有可导入的名单",
            })
            .into_owned();
            match self.found_from {
                ImportFrom::Contacts => self.contacts = empty,
                ImportFrom::WatchList => self.watchlist = empty,
            }
            return;
        }
        let mut changed = 0;
        self.note("", "", |n, now| changed = n.import(&groups, now));
        let each: Vec<String> = groups
            .iter()
            .map(|g| {
                let shown = if notes::QUICK.contains(&g.tag.as_str()) { crate::lang::t(&g.tag).into_owned() } else { g.tag.clone() };
                format!("{shown} {}", g.people.len())
            })
            .collect();
        let summary = format!("{} · {}", crate::lang::t(&format!("新贴了 {} 人", changed)), each.join(" · "));
        match self.found_from {
            ImportFrom::Contacts => self.contacts = summary,
            ImportFrom::WatchList => self.watchlist = summary,
        }
    }

    /// 玩家备注: `f` on the notes as the file has them now (an import may have changed it since), then written back.
    /// Notes that cannot be read stay as they are, unchanged. The tests write nothing.
    fn note(&mut self, account: &str, name: &str, f: impl FnOnce(&mut Notes, u64)) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if self.post.is_none() {
            f(&mut self.notes, now);
            self.prune_book();
            self.bump_scene();
            return;
        }
        let dir = radar_core::data::dir();
        // the notes are changed all the same when the lock cannot be had: the user's edit is not dropped for it
        let _lock = Notes::lock(&dir).inspect_err(|e| eprintln!("player notes not locked ({account} {name}): {e}"));
        match Notes::read(&dir) {
            Ok(mut notes) => {
                f(&mut notes, now);
                if let Err(e) = notes.write(&dir) {
                    eprintln!("player notes not written ({account} {name}): {e}");
                }
                self.notes = notes;
                self.prune_book();
                self.bump_scene();
            }
            Err(e) => eprintln!("player notes unreadable, left unchanged ({account} {name}): {e}"),
        }
    }

    /// The system's one-line box over the chip or the text line just clicked (`input::ask`), on a thread of its own;
    /// what is typed comes back as `News::Noted`. One at a time.
    fn type_note(&mut self, hit: Hit) {
        let Some((post, waker)) = self.post.clone() else { return };
        let (Some((account, name, place)), Some(mut at)) = (self.noted(), self.hits.borrow().iter().find(|h| h.1 == hit).map(|h| h.0)) else { return };
        let line = |i: usize| self.notes.get(&account).and_then(|n| n.lines.get(i)).map(|l| l.text.clone());
        let (what, text, max) = match hit {
            Hit::NoteMake => (Typed::Tag, String::new(), notes::TAG_MAX),
            Hit::NoteEdit(i) => match line(i) {
                Some(text) => (Typed::Edit(i), text, notes::TEXT_MAX),
                None => return,
            },
            _ => (Typed::Add(place), String::new(), notes::TEXT_MAX),
        };
        if self.noting.swap(true, Ordering::AcqRel) {
            return;
        }
        if hit == Hit::NoteMake {
            (at.y, at.w, at.h) = (at.y - 2.0, at.w.max(140.0), at.h + 4.0);
        }
        input::arm_multiline(&self.note_hwnd);
        let (owner, scale, noting, hwnd_slot) = (dialog::owner(), self.view.scale.max(0.5), self.noting.clone(), self.note_hwnd.clone());
        std::thread::spawn(move || {
            let got = input::ask(owner, at, scale, &text, max, hwnd_slot);
            finish_note(&post, || waker.wake(), &noting, account, name, what, &text, got);
        });
    }

    /// One-line input box over `＋自定义` in the WatchList target-tag selector.
    fn type_target(&mut self, idx: usize) {
        let Some((post, waker)) = self.post.clone() else { return };
        if idx >= self.found_targets.len() {
            return;
        }
        let Some(mut at) = self.hits.borrow().iter().find(|h| h.1 == Hit::PickTargetCustom(idx)).map(|h| h.0) else { return };
        if self.noting.swap(true, Ordering::AcqRel) {
            return;
        }
        (at.y, at.w, at.h) = (at.y - 2.0, at.w.max(140.0), at.h + 4.0);
        input::arm_multiline(&self.note_hwnd);
        let (owner, scale, noting, hwnd_slot) = (dialog::owner(), self.view.scale.max(0.5), self.noting.clone(), self.note_hwnd.clone());
        std::thread::spawn(move || {
            let got = input::ask(owner, at, scale, "", notes::TAG_MAX, hwnd_slot);
            finish_note(&post, || waker.wake(), &noting, String::new(), String::new(), Typed::MapTag(idx), "", got);
        });
    }

    fn dismiss_note_input(&self) {
        input::dismiss_multiline(&self.note_hwnd);
    }

    fn dismiss_feedback_input(&self) {
        input::dismiss_multiline(&self.feedback_hwnd);
    }

    fn apply_feedback_quota(&mut self, remaining: usize) {
        self.feedback_remaining = remaining;
        if remaining > 0 && matches!(self.feedback_status, FeedbackStatus::OverQuota) {
            self.feedback_status = FeedbackStatus::Idle;
        }
        self.bump_scene();
    }

    fn refresh_feedback_quota_for_day(&mut self, data_dir: &std::path::Path, today: &str) {
        self.feedback_quota_day.clear();
        self.feedback_quota_day.push_str(today);
        self.feedback_day_checked = self.now;
        let remaining = radar_core::feedback::quota_remaining(data_dir, today);
        self.apply_feedback_quota(remaining);
    }

    fn refresh_feedback_quota(&mut self) {
        let today = local_today();
        self.refresh_feedback_quota_for_day(&radar_core::data::dir(), &today);
    }

    fn check_feedback_day_rollover(&mut self, now: f64, data_dir: &std::path::Path, today: &str) {
        if self.view.tab == Tab::Help && self.view.help_tab == view::HelpTab::Help && self.feedback_open && now - self.feedback_day_checked >= 5.0 {
            self.feedback_day_checked = now;
            if self.feedback_quota_day != today {
                self.refresh_feedback_quota_for_day(data_dir, today);
            }
        }
    }

    fn begin_feedback_edit(&mut self) -> (u64, String) {
        self.feedback_seq = self.feedback_seq.wrapping_add(1);
        let seq = self.feedback_seq;
        self.feedback_edit_seq = Some(seq);
        input::arm_multiline(&self.feedback_hwnd);
        let draft = self.feedback_draft.clone();
        self.feedback_before_edit = Some((draft.clone(), self.feedback_status.clone()));
        if let Ok(mut live) = self.feedback_live.lock() {
            *live = Some(draft.clone());
        }
        (seq, draft)
    }

    fn open_feedback_input(&mut self) {
        if matches!(self.feedback_status, FeedbackStatus::Sending) {
            return;
        }
        let Some((post, waker)) = self.post.clone() else { return };
        let Some(at) = self.hits.borrow().iter().find(|h| h.1 == Hit::FeedbackInput).map(|h| h.0) else { return };
        if self.noting.swap(true, Ordering::AcqRel) {
            return;
        }
        let (seq, draft) = self.begin_feedback_edit();
        let (owner, scale, noting, live, hwnd_slot) = (dialog::owner(), self.view.scale.max(0.5), self.noting.clone(), self.feedback_live.clone(), self.feedback_hwnd.clone());
        let (post_live, waker_live) = (post.clone(), waker);
        std::thread::spawn(move || {
            let outcome = input::ask_multiline(owner, at, scale, &draft, radar_core::feedback::MAX_CHARS, live, hwnd_slot, move |text| {
                let _ = post_live.send(News::FeedbackLive { seq, text });
                waker_live.wake();
            });
            finish_feedback_edit(&post, || waker.wake(), &noting, seq, outcome);
        });
    }

    fn submit_feedback(&mut self) {
        if !self.view.prefs.share_asked || matches!(self.feedback_status, FeedbackStatus::Sending) {
            return;
        }
        self.dismiss_feedback_input();
        self.feedback_before_edit = None;
        if let Ok(mut live) = self.feedback_live.lock()
            && let Some(text) = live.take()
        {
            self.feedback_draft = text;
        }
        self.refresh_feedback_quota();
        if self.feedback_remaining == 0 {
            self.feedback_status = FeedbackStatus::OverQuota;
            return;
        }
        let Ok(normalized) = radar_core::feedback::normalize_text(&self.feedback_draft) else {
            if !self.feedback_draft.trim().is_empty() {
                self.feedback_status = FeedbackStatus::Failed("输入超 500 字或 30 行".into());
            }
            return;
        };
        self.feedback_seq = self.feedback_seq.wrapping_add(1);
        self.feedback_status = FeedbackStatus::Sending;
        let ui_lang = match self.view.prefs.lang {
            Lang::Zh => "zh",
            Lang::En => "en",
            Lang::Ja => "ja",
            Lang::Tw => "tw",
        };
        let ship_name_lang = if self.view.prefs.zh { "zh" } else { "en" };
        let app_version = crate::update::running();
        self.fetch(move |port| Some(send_feedback(port, &normalized, app_version, ui_lang, ship_name_lang)));
    }

    /// What a scroll bar moves.
    fn scroll(&mut self, bar: Hit) -> Option<(&mut Scroll, Bar)> {
        let [pane, list, rows, ships, log, side] = self.bars.get();
        match bar {
            Hit::PaneBar => Some((&mut self.view.pane, pane?)),
            Hit::ListBar => Some((&mut self.view.list, list?)),
            Hit::RowsBar => Some((&mut self.view.stats.rows, rows?)),
            Hit::ShipsBar => Some((&mut self.view.stats.ships, ships?)),
            Hit::LogBar => Some((&mut self.view.log, log?)),
            Hit::SideBar => Some((&mut self.view.side, side?)),
            _ => None,
        }
    }

    fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        self.hits.borrow().iter().find(|(r, _)| r.contains(x, y)).map(|h| h.1)
    }

    /// What there has a tip.
    fn told(&self, x: f32, y: f32) -> Option<(Rect, &'static str)> {
        self.tips.borrow().iter().rev().find(|(r, _)| r.contains(x, y)).copied()
    }

    /// The motions as seconds since they started, for the view.
    fn sample(&mut self, now: f64) {
        let since = |m: Option<f64>| m.map_or(f32::INFINITY, |t| (now - t) as f32);
        let m = &self.marks;
        let nav = since(m.nav);
        let nav_from = (nav < view::anim::INDICATOR_D).then_some(self.view.fx.nav_from).flatten();
        let fx = Fx {
            out: since(m.out),
            enter: since(m.enter),
            grow: since(m.grow),
            marker: since(m.marker),
            fold: [(since(m.fold[0]), self.view.fx.fold[0].1), (since(m.fold[1]), self.view.fx.fold[1].1)],
            pick: since(m.pick),
            leave: since(m.leave),
            arrive: since(m.arrive),
            nav,
            nav_from,
            mode: since(m.mode),
            help_tab: since(m.help_tab),
            help_cat: since(m.help_cat),
            roster_open: since(m.roster_open),
            help_open: since(m.help_open),
            feedback_open: since(m.feedback_open),
            book_fold: (m.book_fold.0, since(m.book_fold.1)),
            book_open: since(m.book_open),
            release_fold: (m.release_fold.0, since(m.release_fold.1)),
            modal: since(m.modal),
            side: since(m.side),
            flash: since(m.flash),
            tip: since(m.tip),
            alert: since(m.alert),
            ..self.view.fx
        };
        self.view.fx = fx;
    }

    fn has_modal(&self) -> bool {
        let update_modal = matches!(self.view.update, Update::Asking | Update::Loading(_) | Update::Broken(_) | Update::Waiting(true));
        update_modal || self.view.news.is_some() || self.view.told || self.view.purged || self.view.share_ask || self.view.mod_ask.is_some()
    }

    /// The old day has faded: the new one comes in, its numbers counting from the old ones.
    fn swap_day(&mut self, now: f64) {
        let s = self.view.stats;
        if s.shown == s.day || self.marks.out.is_some_and(|t| now - t < FADE) {
            return;
        }
        if let Some(sum) = self.active_summary() {
            let card = |d: Option<Day>| d.and_then(|d| sum.days.get(d.as_str())).or(sum.periods.get("7d").and_then(Option::as_ref));
            if let Some(old) = card(s.shown) {
                self.view.fx.from = view::stats::numbers(&old.total);
            }
        }
        self.view.stats.shown = s.day;
        self.reset_bar_hint();
        (self.marks.enter, self.marks.grow) = (Some(now), Some(now));
    }

    fn lists(&self) -> Lists<'_> {
        let answer = self.recent.as_ref().map(|g| &g.answer);
        let active_acc = answer.and_then(|a| {
            let want = self.account.or(a.account);
            want.and_then(|id| a.accounts.iter().find(|x| x.id == id)).or_else(|| a.accounts.first())
        });
        let account = active_acc.filter(|_| answer.is_some_and(|a| a.accounts.len() > 1));
        let me = if matches!(self.view.tab, Tab::Stats | Tab::History) {
            active_acc.map(|a| a.name.as_str()).filter(|n| !n.is_empty())
        } else {
            None
        }
        .or_else(|| self.live.battle.as_ref().and_then(|b| b.allies.players.iter().find(|p| p.is_self)).or_else(|| self.history.as_ref()?.first()?.own()).map(|p| p.name.as_str()));
        let feedback = (self.view.tab == Tab::Help && self.view.help_tab == view::HelpTab::Help).then_some(FeedbackView {
            open: self.feedback_open,
            draft: &self.feedback_draft,
            remaining: self.feedback_remaining,
            status: &self.feedback_status,
        });
        Lists { history: self.history.as_deref(), recent: self.recent.as_ref(), hist_days: (!self.hist_days.is_empty()).then_some(self.hist_days.as_slice()), me, account, games: &self.game_rows, game: self.in_use(), game_pick: &self.game_pick, backup: [&self.backup[0], &self.backup[1]], release: self.release.as_ref().map(|r| &r.1), playback: self.playback.as_ref().filter(|_| self.opened.as_ref().is_some_and(|o| o.0 == REPLAY)), replay: &self.replay, notes: Some(&self.notes), contacts: &self.contacts, watchlist: &self.watchlist, found: &self.found, found_targets: &self.found_targets, mod_at: &self.mod_at, friends: self.friends.0.filter(|l| self.view.prefs.streamer || *l == radar_core::streamer::Link::Unsupported), mod_in: self.mod_in, drop_failed: self.drop_failed, book_open: &self.book_open, book: self.book.as_ref(), drop_tag: self.drop_tag.as_deref(), from_github: self.release.as_ref().is_some_and(|r| r.0.first() == Some(&0)), running: None, feedback }
    }

    fn cycle_account(&mut self) {
        let Some(g) = self.recent.as_ref() else { return };
        let accounts = &g.answer.accounts;
        if accounts.len() <= 1 {
            return;
        }
        let cur = self.account.or(g.answer.account);
        let next = match cur.and_then(|id| accounts.iter().position(|a| a.id == id)) {
            Some(i) => accounts[(i + 1) % accounts.len()].id,
            None => accounts[0].id,
        };
        self.account = Some(next);
        self.chosen_account.store(next, Ordering::Relaxed);
        self.refresh_hist_days();
        (self.view.stats.day, self.view.stats.shown, self.view.stats.pick) = (None, None, None);
        (self.view.pane, self.view.list, self.view.stats.rows, self.view.stats.ships) = Default::default();
        self.reset_bar_hint();
        self.fetch(move |port| Some(get_recent(port, Some(next))));
    }
}

/// Whether the first start of a newer version should open the after-update window, and with which previous version.
fn after_update(had: bool, seen: &str, running: &str) -> Option<&'static str> {
    if !had {
        return None;
    }
    if !seen.is_empty() && !update::newer(running, seen) {
        return None;
    }
    if view::news_entries(seen, running).is_empty() {
        return None;
    }
    Some(if seen.is_empty() { "" } else { Box::leak(seen.to_owned().into_boxed_str()) })
}

/// Where an install was found and when it was last played; `auto` when the server follows it without being told to.
fn game_note(g: &Found, now: std::time::SystemTime, auto: bool) -> String {
    let source = match g.source {
        Source::GameCenter => "WG 游戏中心",
        Source::Steam => "Steam",
        Source::Beside => "本程序所在的文件夹",
        Source::Manual => "手动选的",
    };
    let days = g.played.and_then(|t| now.duration_since(t).ok()).map(|d| d.as_secs() / 86_400);
    let when = match days {
        None if g.played.is_some() => "最近一局：今天".into(), // a clock set back
        None => "没有对局".into(),
        Some(0) => "最近一局：今天".into(),
        Some(d @ 1..=29) => format!("最近一局：{d} 天前"),
        Some(d @ 30..=364) => format!("最近一局：{} 个月前", d / 30),
        Some(d) => format!("最近一局：{} 年前", d / 365),
    };
    if auto { format!("{source} · {when} · 自动选的") } else { format!("{source} · {when}") }
}

impl App for Radar {
    type Look = Style;

    fn tick(&mut self, now: f64, size: (f32, f32), scale: f32) {
        let moved = size != self.view.size || scale != self.view.scale;
        self.now = now;
        self.clock_sync = Some((now, std::time::Instant::now()));
        self.open_layout_if_ready();
        (self.view.size, self.view.scale) = (size, scale);
        if moved {
            self.reset_bar_hint();
            self.clear_nav();
        }
        let zoomed = self.is_zoomed();
        if !self.overlay_open && !zoomed && size != self.last_framed_size && size.0 >= MIN.0 && size.1 >= MIN.1 {
            self.last_framed_size = size;
            self.saved.width = size.0;
            self.saved.height = Some(size.1);
            self.dirty_save_at = Some(now);
        }
        if let Some(at) = self.dirty_save_at
            && now - at >= 0.4
        {
            self.dirty_save_at = None;
            self.save();
        }
        self.view.turn = (now / 0.8).fract() as f32;
        self.view.breath = (now / 2.4).fract() as f32;
        let prev_pane = self.view.pane.offset();
        let [pane, list, rows, ships, log, side] = self.bars.get();
        self.view.bar_hint = self.bar_hint.get();
        let s = &mut self.view.stats;
        for (scroll, bar) in [(&mut self.view.pane, pane), (&mut self.view.list, list), (&mut s.rows, rows), (&mut s.ships, ships), (&mut self.view.log, log), (&mut self.view.side, side)] {
            Bar::fit(bar, scroll);
            scroll.tick(now);
        }
        let pane_moved = (self.view.pane.offset() - prev_pane).abs() > 0.5;
        if let (Some(go), Some(t)) = (self.pending, self.marks.leave)
            && now - t >= LEAVE
        {
            (self.pending, self.marks.leave) = (None, None);
            self.arrive(go);
        }
        self.swap_day(now);
        // Keep full-width re-measurement active through a closing Stats table animation and its final frame.
        for i in 0..2 {
            if !self.view.stats.open[i]
                && let Some(t) = self.marks.fold[i]
            {
                self.reset_bar_hint();
                if (now - t) as f32 >= view::anim::DRAWER_CLOSE_D {
                    self.marks.fold[i] = None;
                }
            }
        }
        if self.view.tab == Tab::Help && self.view.help_tab == view::HelpTab::Help && self.feedback_open && now - self.feedback_day_checked >= 5.0 {
            self.check_feedback_day_rollover(now, &radar_core::data::dir(), &local_today());
        }
        // saved from the layout page: on show within a second
        if self.post.is_some() && now - self.layout_looked >= 1.0 {
            self.layout_looked = now;
            self.poll_layout();
        }
        // the game writes friends.json some seconds after it starts, and the mod may be taken out by hand: 设置 follows
        // (and a failed delete is looked at again while said, though no mod could be seen: Gemini's third review)
        if self.view.tab == Tab::Settings && (self.view.prefs.streamer || self.mod_in || self.drop_failed) && now - self.friends.1 >= 3.0 {
            self.poll_friends();
        }
        if self.owed && self.view.update == Update::Found && !self.fighting() {
            self.ask_update();
        }
        // any window over the page (the update ones as view/update.rs draws them) takes the floating box away
        let update_window = matches!(self.view.update, Update::Asking | Update::Loading(_) | Update::Broken(_) | Update::Waiting(true));
        if moved || pane_moved || self.view.tab != Tab::Help || self.view.help_tab != view::HelpTab::Help || !self.feedback_open || update_window || self.view.news.is_some() || self.view.mod_ask.is_some() || self.view.share_ask || self.view.purged || self.view.told {
            self.dismiss_feedback_input();
        }
        let on = self.pointer.filter(|_| self.held.is_none()).and_then(|(x, y)| self.told(x, y));
        if on != self.rest.map(|r| r.0) {
            let quiet = self.rest.filter(|r| r.1.is_infinite()).map(|r| r.0.1);
            self.rest = on.map(|t| (t, if quiet == Some(t.1) { f64::INFINITY } else { now }));
        }
        let tip = self.pointer.filter(|_| self.rest.is_some_and(|(_, since)| now - since >= REST));
        self.marks.tip = match (tip, self.view.tip) {
            (Some(_), None) => Some(now),
            (Some(_), Some(_)) => self.marks.tip,
            (None, _) => None,
        };
        self.view.tip = tip;
        let modal_now = self.has_modal();
        if modal_now || self.view.tab != Tab::Settings {
            self.set_capturing_hotkey(None);
        }
        if !self.marks.had_modal && modal_now {
            self.marks.modal = Some(now);
        }
        self.marks.had_modal = modal_now;
        self.sample(now);
        self.view.hover = self.held.map(|h| h.bar).or_else(|| self.pointer.and_then(|(x, y)| self.hit(x, y)));
        self.sync_mini();
    }

    fn scene(&self) -> Scene<Style> {
        let fx_active = self.view.fx.moving();
        let key = (!fx_active).then(|| self.scene_key());
        if let Some(ref k) = key
            && let Some((ref cached_k, ref cached_scene)) = *self.scene_cache.borrow()
            && cached_k == k
        {
            return cached_scene.clone();
        }
        let page = view::page(self.model(), &self.lists(), &self.view, self.measure.as_ref());
        let has_spinner = page.spinning
            && page.scene.items.iter().any(|item| matches!(item.kind, kit::scene::Kind::Icon { icon: view::Icon::Spin, .. }));
        self.hits.replace(page.hits);
        self.tips.replace(page.tips);
        self.bars.set([page.pane, page.list, page.rows, page.ships, page.log, page.side]);
        self.heights.set(page.heights);
        self.spinning.set(has_spinner);
        self.bar_hint.set(page.has_bar);
        self.nav_bar.set(page.nav_bar);
        let scene = page.scene;
        *self.scene_cache.borrow_mut() = if !fx_active {
            // Recompute key after updating `spinning` so a newly appeared spinner invalidates on the next turn.
            Some((self.scene_key(), scene.clone()))
        } else {
            None
        };
        scene
    }

    fn animating(&self) -> bool {
        let s = &self.view.stats;
        let scrolls = [self.view.pane, self.view.list, s.rows, s.ships, self.view.log, self.view.side].iter().any(Scroll::moving);
        self.spinning.get() || scrolls || self.view.fx.moving() || self.pending.is_some() || self.layout_pending.is_some() || s.shown != s.day
    }

    fn next_wake(&self) -> Option<f64> {
        let mut soonest: Option<f64> = None;
        let mut want = |secs: f64| {
            let s = secs.max(0.016);
            soonest = Some(soonest.map_or(s, |cur| cur.min(s)));
        };
        if self.view.tip.is_none()
            && let Some((_, since)) = self.rest
            && since.is_finite()
        {
            want(since + REST - self.now);
        }
        if matches!(self.view.update, Update::Found | Update::Asking) && self.view.hover != Some(Hit::Check) {
            want(0.08);
        }
        if let Some(at) = self.dirty_save_at {
            want(at + 0.4 - self.now);
        }
        if self.post.is_some() {
            want(self.layout_looked + 1.0 - self.now);
        }
        soonest
    }

    fn woken(&mut self) {
        if self.mini_open {
            self.now = self.current_now();
        }
        while let Ok(news) = self.news.try_recv() {
            match news {
                News::Battle(starts, b, frames) => {
                    if starts != self.live_starts() {
                        continue;
                    }
                    self.bump_scene();
                    self.live = Model { battle: Some(b), ..Default::default() };
                    // a new battle asks again; what the server kept from the last day answers at once
                    (self.sevens, self.asking, self.ship_modes, self.asking_modes) = Default::default();
                    self.sevens_in();
                    frames.into_iter().for_each(|f| self.live.add(f));
                    self.review_live(true);
                    if self.opened.is_none() {
                        self.view.open = None;
                    }
                }
                News::Update(starts, b) => {
                    if starts != self.live_starts() {
                        continue;
                    }
                    self.live.battle = Some(b);
                    self.sevens_in();
                }
                News::Joint(starts, j) => {
                    if starts != self.live_starts() {
                        continue;
                    }
                    self.live.joint = Some(j);
                }
                News::Seven(id, recent, ship_id, modes) => {
                    self.asking.remove(&id);
                    if let Some(sid) = &ship_id {
                        self.asking_modes.remove(&(id.clone(), sid.clone()));
                        if let Some(m) = modes {
                            self.ship_modes.insert((id.clone(), sid.clone()), m);
                        }
                    }
                    if let Some(recent) = recent {
                        self.sevens.insert(id, recent);
                    }
                    self.sevens_in();
                }
                // the first frame is taken whatever its clock (a new battle's may be 0.0, `Model::default`'s clock)
                News::Frame(starts, f) if starts == self.live_starts() && (self.live.frame.is_none() || f.clock != self.live.clock) => {
                    self.bump_scene();
                    // once when the battle ends, and again when its results are in
                    let news = !self.live.ended || !f.live.players.is_empty();
                    self.live.add(f);
                    let alerted = view::pressing(&self.live).filter(|_| !self.live.ended).map(|(_, a, _)| (a.account, a.kind.clone()));
                    if alerted != self.marks.alerted {
                        self.marks.alert = alerted.as_ref().map(|_| self.now);
                        self.marks.alerted = alerted;
                    }
                    self.review_live(news);
                }
                News::Frame(_, _) => {}
                News::History(list) => {
                    self.history = Some(list);
                    self.refresh_hist_days();
                    if self.recent.is_some() {
                        self.sync_mode();
                    }
                }
                // a failed ask keeps what was read before, and says so
                News::Recent(None) => {
                    if let Some(g) = self.recent.as_mut() {
                        g.down = true;
                        self.bump_scene();
                    }
                }
                News::Recent(Some(answer)) => {
                    // Drop a stale in-flight response for another account when the user just switched.
                    if let (Some(want), Some(got)) = (self.account, answer.account)
                        && want != got
                        && answer.accounts.iter().any(|a| a.id == want)
                    {
                        continue;
                    }
                    if self.account.is_some_and(|want| !answer.accounts.iter().any(|a| a.id == want)) {
                        self.account = answer.account;
                        self.chosen_account.store(self.account.unwrap_or(0), Ordering::Relaxed);
                    }
                    if let Some((id, m)) = self.opened.as_mut().filter(|o| o.1.brief.is_none()) {
                        m.brief = answer.battles.get(id).cloned();
                    }
                    self.recent = Some(Got { answer, down: false });
                    self.refresh_hist_days();
                    self.sync_mode();
                }
                News::Curve(id, curve) => {
                    if let Some(m) = self.opened_as(&id) {
                        m.curve = curve;
                        self.bump_scene();
                    }
                }
                News::Pulls(id, pulls) => {
                    if let Some(m) = self.opened_as(&id)
                        && !pulls.is_empty()
                    {
                        m.frame.get_or_insert_with(Default::default).pulls = pulls;
                        self.bump_scene();
                    }
                }
                News::Did(id, did) => {
                    if let Some(m) = self.opened_as(&id) {
                        m.did = did;
                        self.bump_scene();
                    }
                }
                News::Swings(None, starts, swings) => {
                    if starts != self.live_starts() {
                        continue;
                    }
                    self.live.swings = swings;
                    self.bump_scene();
                }
                News::Backup(import, note, settings) => {
                    self.backup[usize::from(import)] = note;
                    if let (true, Ok(notes)) = (import, Notes::read(&radar_core::data::dir())) {
                        self.notes = notes;
                        self.prune_book();
                    }
                    if settings {
                        self.adopt_settings();
                    }
                    self.bump_scene();
                }
                News::Checked(_) if matches!(self.view.update, Update::Broken(update::STUCK) | Update::Failed(update::STUCK) | Update::Waiting(_)) => {}
                News::Checked(Ok(Some(found))) => {
                    // a look the server's word started that brings no release above the one put off with 稍后: still
                    // put off (Codex review); any other look offers what it found, as before
                    let hint_from = self.hint_from.take();
                    let older = self.release.as_ref().is_some_and(|(_, r)| update::newer(&r.version, &found.1.version));
                    let held = self.release.as_ref().is_some_and(|(_, r)| !update::newer(&found.1.version, &r.version));
                    if let (Some(was), true) = (hint_from, held) {
                        // a stale line answering with the release held already, or an older one: keep the held one,
                        // its prior update state, and whether its window is owed (s18-c1, s19-c1)
                        self.view.update = was;
                    } else {
                        if !older {
                            self.release = Some(found);
                        }
                        (self.owed, self.view.update) = (true, Update::Found);
                        self.bump_scene();
                    }
                }
                // a look the server's word started that fails or finds nothing leaves things as they were
                News::Checked(Ok(None)) => self.view.update = self.hint_from.take().unwrap_or(Update::Latest),
                News::Checked(Err(why)) => self.view.update = self.hint_from.take().unwrap_or(Update::Failed(why)),
                News::Loaded(got) => self.view.update = Update::Loading(got),
                News::Counted(id, true) => {
                    self.saved.counted.push(id);
                    self.save();
                }
                News::Counted(_, false) => {}
                News::Hint(v) => {
                    let now = std::time::Instant::now();
                    if self.hint_wanted_at(&v, now) {
                        let was = self.view.update;
                        (self.hinted, self.hint_at) = (Some(v), Some(now));
                        self.check();
                        self.hint_from = (self.view.update == Update::Checking).then_some(was);
                    }
                }
                // the window was closed before they came: they go at once, not at the next start
                News::Pictures if self.view.news.is_none() => crate::news::clean(&crate::changelog::parse(crate::changelog::OWN), &crate::news::dir()),
                News::Pictures => self.bump_scene(),
                News::Taken(Ok(())) if self.fighting() => self.view.update = Update::Waiting(true),
                News::Taken(Ok(())) => self.restart(),
                News::Taken(Err(why)) => self.view.update = Update::Broken(why),
                News::Review(id, review) => {
                    if self.live.battle.as_ref().and_then(Battle::id).is_some_and(|live| live == id) {
                        self.live.review = Some(review.clone());
                        self.bump_scene();
                    }
                    if let Some(m) = self.opened_as(&id) {
                        m.review = Some(review);
                        self.bump_scene();
                    }
                }
                News::Replay(Ok((p, note))) => {
                    self.replay = note;
                    self.show_replay(p);
                }
                News::Replay(Err(why)) => {
                    self.replay = why;
                    self.bump_scene();
                }
                News::GameDir(dir) => self.take_game(dir),
                News::Noted(account, name, what, typed) => {
                    self.noting.store(false, Ordering::Release);
                    self.pressed = None;
                    if let Typed::MapTag(idx) = what {
                        let tag: String = typed.split_whitespace().collect::<Vec<_>>().join(" ").chars().take(notes::TAG_MAX).collect();
                        if !tag.is_empty() && idx < self.found_targets.len() {
                            self.found_targets[idx] = tag;
                            if idx < 32 {
                                self.view.pick |= 1 << idx;
                            }
                            self.view.map_open = None;
                            self.reset_bar_hint();
                            self.bump_scene();
                        }
                    } else {
                        self.note(&account, &name, |n, now| match what {
                            Typed::Tag => n.make(&account, &name, &typed, now),
                            Typed::Add(place) => n.add(&account, &name, &typed, &place, now),
                            Typed::Edit(i) => n.edit(&account, &name, i, &typed, now),
                            Typed::MapTag(_) => unreachable!(),
                        });
                    }
                }
                News::WatchList(Ok(groups)) => self.found_watchlist(groups),
                News::WatchList(Err(why)) => {
                    self.found.clear();
                    self.found_targets.clear();
                    self.view.pick = 0;
                    self.view.map_open = None;
                    self.watchlist = why;
                    self.bump_scene();
                }
                News::Swings(Some(id), _, swings) => {
                    if let Some(m) = self.opened_as(&id) {
                        m.swings = swings;
                        self.bump_scene();
                    }
                }
                News::FeedbackLive { seq, text } => {
                    if seq == self.feedback_seq {
                        self.feedback_draft = text;
                        if matches!(self.feedback_status, FeedbackStatus::Sent(_) | FeedbackStatus::Failed(_)) {
                            self.feedback_status = FeedbackStatus::Idle;
                        }
                        self.bump_scene();
                    }
                }
                News::FeedbackEdited { seq, text, send } => {
                    if self.feedback_edit_seq == Some(seq) {
                        self.feedback_edit_seq = None;
                        self.noting.store(false, Ordering::Release);
                        if self.pressed == Some(Hit::FeedbackInput) {
                            self.pressed = None;
                        }
                    }
                    if seq == self.feedback_seq {
                        self.feedback_before_edit = None;
                        if let Ok(mut live) = self.feedback_live.lock() {
                            *live = None;
                        }
                        self.feedback_draft = text;
                        if matches!(self.feedback_status, FeedbackStatus::Sent(_) | FeedbackStatus::Failed(_)) {
                            self.feedback_status = FeedbackStatus::Idle;
                        }
                        self.bump_scene();
                        if send {
                            self.submit_feedback();
                        }
                    }
                }
                News::FeedbackCanceled { seq } => {
                    if self.feedback_edit_seq == Some(seq) {
                        self.feedback_edit_seq = None;
                        self.noting.store(false, Ordering::Release);
                        if self.pressed == Some(Hit::FeedbackInput) {
                            self.pressed = None;
                        }
                    }
                    if seq == self.feedback_seq {
                        if let Ok(mut live) = self.feedback_live.lock() {
                            *live = None;
                        }
                        if let Some((draft, status)) = self.feedback_before_edit.take() {
                            self.feedback_draft = draft;
                            self.feedback_status = status;
                        }
                        self.bump_scene();
                    }
                }
                News::FeedbackDone(reply) => {
                    self.feedback_before_edit = None;
                    match reply {
                        FeedbackReply::Sent { id, remaining } => {
                            self.feedback_draft.clear();
                            self.feedback_remaining = remaining;
                            self.feedback_quota_day = local_today();
                            self.feedback_day_checked = self.now;
                            self.feedback_status = FeedbackStatus::Sent(id);
                        }
                        FeedbackReply::Quota => {
                            self.feedback_remaining = 0;
                            self.feedback_quota_day = local_today();
                            self.feedback_day_checked = self.now;
                            self.feedback_status = FeedbackStatus::OverQuota;
                        }
                        FeedbackReply::Failed(reason) => {
                            self.feedback_status = FeedbackStatus::Failed(reason);
                        }
                    }
                    self.bump_scene();
                }
                News::Layout { epoch, at, layout } => {
                    if epoch == self.layout_epoch {
                        self.apply_layout(at, layout);
                    }
                }
                News::Friends { epoch, game, streamer, link, mod_in, maybe_in } => {
                    let cur_game = self.in_use().map(|i| self.games[i].path.as_path());
                    if epoch == self.friends_epoch && cur_game == game.as_deref() && streamer == self.view.prefs.streamer {
                        let next_friends = (streamer || link == radar_core::streamer::Link::Unsupported).then_some(link);
                        let next_drop_failed = self.drop_failed && !streamer && maybe_in;
                        if self.friends.0 != next_friends || self.mod_in != mod_in || self.drop_failed != next_drop_failed {
                            self.bump_scene();
                        }
                        self.friends.0 = next_friends;
                        self.mod_in = mod_in;
                        self.drop_failed = next_drop_failed;
                    }
                }
                News::Mini(ev) => match ev {
                    MiniEvent::StartupOpen => {
                        if self.mini_open && self.mini_win.is_none() {
                            self.launch_mini_win();
                        }
                    }
                    MiniEvent::Hover(h) => {
                        self.mini_hover = h;
                    }
                    MiniEvent::Click(hit) => match hit {
                        Hit::Lock | Hit::Restore | Hit::MiniClose => self.click(hit),
                        _ => {}
                    },
                    MiniEvent::Sizing { width, scale } => {
                        self.mini_width = clamp_mini_width(width);
                        self.mini_scale = clamp_mini_scale(scale);
                    }
                    MiniEvent::Settled { pos, width, scale } => {
                        self.mini_width = clamp_mini_width(width);
                        self.mini_scale = clamp_mini_scale(scale);
                        self.saved.mini_pos = Some(pos);
                        self.saved.mini_width = Some(self.mini_width);
                        self.saved.mini_scale = Some(self.mini_scale);
                        self.save();
                    }
                    MiniEvent::Tick => {}
                    MiniEvent::Poll => {
                        let now = self.current_now();
                        if self.post.is_some() && now - self.layout_looked >= 1.0 {
                            self.layout_looked = now;
                            self.poll_layout();
                        }
                    }
                    MiniEvent::Closed => self.mini(false),
                },
            }
        }
        // the new exe waits for this battle's end: seen in its frames, which come here also while minimized (no tick
        // then). A battle cleared from the page (a setting that restarts the server, another game) is not over:
        // it is waited for again (Codex review)
        if matches!(self.view.update, Update::Waiting(_)) && self.live.battle.is_some() && self.live.ended {
            self.restart();
        }
        self.count();
        if self.mini_open {
            let now = self.current_now();
            self.now = now;
            self.sample(now);
            self.sync_mini();
        }
    }

    fn pointer(&mut self, kind: Pointer, x: f32, y: f32) {
        let hit = if kind == Pointer::Leave { None } else { self.hit(x, y) };
        self.pointer = (kind != Pointer::Leave).then_some((x, y));
        match kind {
            Pointer::Down => {
                if hit.is_none() {
                    self.view.nav_menu = false;
                    self.set_capturing_hotkey(None);
                }
                self.pressed = hit;
                self.rest = self.told(x, y).map(|t| (t, f64::INFINITY));
                self.held = hit.and_then(|bar| {
                    let (scroll, b) = self.scroll(bar)?;
                    Some(Held { bar, below: y - scroll.thumb(b.track())?.y })
                });
                self.scrubbing = hit == Some(Hit::Scrub);
                if self.scrubbing {
                    self.scrub(x);
                }
            }
            Pointer::Move if self.scrubbing => self.scrub(x),
            Pointer::Move => {
                if let Some(held) = self.held
                    && let Some((scroll, b)) = self.scroll(held.bar)
                {
                    scroll.drag(b.track(), y - held.below);
                }
            }
            Pointer::Up => {
                (self.held, self.scrubbing) = (None, false);
                if let Some(hit) = self.pressed.take().filter(|p| Some(*p) == hit) {
                    self.click(hit);
                }
            }
            Pointer::Leave => {}
        }
    }

    fn wheel(&mut self, x: f32, y: f32, notches: f32) {
        let [pane, list, rows, ships, log, side] = self.bars.get();
        let h = self.view.size.1;
        let on = |b: Option<Bar>| b.is_some_and(|b| b.area.contains(x, y));
        if (self.view.update == Update::Asking && self.release.is_some()) || self.view.news.is_some() {
            if on(log) {
                Bar::fit(log, &mut self.view.log);
                self.view.log.wheel(notches);
            }
            return;
        }
        if on(side) && self.view.side.wheel(notches) {
            return;
        }
        // a folded table takes the wheel only while all of it is in sight, and gives it to the page at its end
        let whole = |b: Option<Bar>| b.is_some_and(|b| b.area.y >= 52.5 && b.area.bottom() <= h + 0.5);
        let s = &mut self.view.stats;
        let taken = (on(rows) && whole(rows) && s.rows.wheel(notches)) || (on(ships) && whole(ships) && s.ships.wheel(notches)) || (on(list) && self.view.list.wheel(notches));
        if !taken && on(pane) {
            self.dismiss_feedback_input();
            self.view.pane.wheel(notches);
        }
    }

    fn hand(&self) -> bool {
        self.view.hover.is_some_and(|h| !h.is_bar() && h != Hit::NavDismiss)
    }

    fn is_drag_area(&self, x: f32, y: f32) -> bool {
        self.hit(x, y).is_none()
    }

    fn double_click(&mut self) {}

    fn hotkey(&mut self, id: i32) {
        self.set_capturing_hotkey(None);
        self.view.nav_menu = false;
        self.dismiss_note_input();
        self.dismiss_feedback_input();
        (self.pending, self.marks.leave) = (None, None);
        match id {
            HK_TOGGLE => {
                self.clear_nav();
                if !self.overlay_open {
                    if matches!(self.view.tab, Tab::Focus | Tab::Roster) {
                        self.last_battle_tab = self.view.tab;
                    } else {
                        self.go(self.last_battle_tab);
                    }
                    self.overlay_open = true;
                    if let Some(win) = &self.mini_win {
                        win.hide();
                    }
                    let w = self.saved.width.max(MIN.0);
                    let h = self.saved.height.unwrap_or(SIZE.1).max(MIN.1);
                    self.ops.push(Op::OverlayExpand { width: w, height: h, from_mini: false });
                } else {
                    self.overlay_open = false;
                    let (w, h) = (self.saved.width.max(MIN.0), self.saved.height.unwrap_or(SIZE.1).max(MIN.1));
                    self.ops.push(Op::OverlayCollapse { width: w, height: h, to_mini: false });
                    if self.mini_open {
                        if let Some(win) = &self.mini_win {
                            win.show();
                        }
                        self.sync_mini();
                    }
                }
            }
            HK_SWITCH => {
                let next = if self.view.tab == Tab::Focus { Tab::Roster } else { Tab::Focus };
                self.go(next);
            }
            _ => {}
        }
    }

    fn hotkey_registered(&mut self, id: i32, ok: bool) {
        if id == HK_TOGGLE {
            self.view.hotkey_conflict[0] = !ok;
        } else if id == HK_SWITCH {
            self.view.hotkey_conflict[1] = !ok;
        }
    }

    fn focus_lost(&mut self) {
        self.set_capturing_hotkey(None);
    }

    fn key_down(&mut self, vk: u32, modifiers: u32) -> bool {
        let Some(slot) = self.view.capturing_hotkey else {
            return false;
        };
        // Ignore standalone modifier key presses and synthetic/IME virtual keys (0, VK_PROCESSKEY, VK_PACKET).
        if matches!(vk, 0 | 0x10..=0x12 | 0xA0..=0xA5 | 0x5B | 0x5C | 0xE5 | 0xE7) {
            return true;
        }
        if vk == 0x1B && modifiers == 0 {
            self.set_capturing_hotkey(None);
            return true;
        }
        let bind = HotkeyBind { modifiers, vk };
        self.view.hotkeys[slot] = Some(bind);
        self.view.hotkey_conflict[slot] = false;
        if slot == 0 {
            self.saved.hotkey_toggle = Some(bind);
        } else {
            self.saved.hotkey_switch = Some(bind);
        }
        self.transition_hotkey_capture(None, Some(slot));
        self.save();
        true
    }

    fn take_ops(&mut self) -> Vec<Op> {
        std::mem::take(&mut self.ops)
    }
}

fn check_friends_change(
    game: Option<PathBuf>,
    streamer: bool,
    epoch: u64,
    prev_friends: Option<radar_core::streamer::Link>,
    prev_mod_in: bool,
    prev_drop_failed: bool,
) -> Option<News> {
    let link = game.as_deref().map_or(radar_core::streamer::Link::Missing, radar_core::streamer::link);
    let mod_in = game.as_deref().is_some_and(radar_core::streamer::mod_in);
    let maybe_in = !streamer && game.as_deref().is_some_and(radar_core::streamer::mod_maybe_in);
    let next_friends = (streamer || link == radar_core::streamer::Link::Unsupported).then_some(link);
    let next_drop_failed = prev_drop_failed && !streamer && maybe_in;
    (next_friends != prev_friends || mod_in != prev_mod_in || next_drop_failed != prev_drop_failed)
        .then_some(News::Friends { epoch, game, streamer, link, mod_in, maybe_in })
}

fn local_today() -> String {
    // SAFETY: GetLocalTime has no preconditions.
    let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
    format!("{:04}-{:02}-{:02}", t.wYear, t.wMonth, t.wDay)
}
