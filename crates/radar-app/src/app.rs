//! The window's state: what the server has said, and what the user has done to the page. Drawing is in view.rs.
mod client;
mod dialog;
mod input;
#[cfg(test)]
mod tests;
use crate::battle::{Battle, Model, Past, Playback};
use crate::recent::{self, Table};
use crate::update::{self, Release};
use crate::view::{self, Ask, Bar, BookSec, Day, Fx, GameRow, Got, Hit, Id, Layout, Lists, MINI, Mode, Prefs, Style, Tab, Toggle, Update, View};
use radar_core::game::{self, Found, Source};
use radar_core::contacts;
use radar_core::notes::{self, Notes, Place};
use kit::scene::{Rect, Scene, TextMeasure};
use kit::scroll::Scroll;
use kit::window::{App, Op, Pointer, Start, Waker};
use client::*;
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::cell::{Cell, RefCell};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};

/// 1060 wide since 2026-12-16; fixed height `PAGE_H` since 2026-12-18.
pub const SIZE: (f32, f32) = (1060.0, view::PAGE_H);
pub const MIN: (f32, f32) = (720.0, 400.0);

/// Seconds the pointer has to rest on something before its tip shows.
const REST: f64 = 0.5;
/// How long the old page takes to leave, and the old day to fade.
const LEAVE: f64 = 0.16;
const FADE: f64 = 0.1;

/// Kept across restarts in `ui.json` beside the player cache.
#[derive(Serialize, Deserialize, Clone)]
#[serde(default)]
struct Saved {
    prefs: Prefs,
    /// The install chosen in 设置; None: the one played last.
    game: Option<PathBuf>,
    mini: bool,
    /// The mini panel lets the mouse through.
    locked: bool,
    /// Of the full window.
    width: f32,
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
}
impl Default for Saved {
    fn default() -> Self {
        Self { prefs: Prefs::default(), game: None, mini: false, locked: false, width: SIZE.0, wide: true, counted: Vec::new(), personal_on: true, mod_purged: false, mod_told: false }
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
    side: Option<f64>,
    flash: Option<f64>,
    tip: Option<f64>,
    alert: Option<f64>,
    /// The mini panel's alert, by player and kind: a new one makes its band pulse.
    alerted: Option<(i64, String)>,
}

/// The id `opened` has while a replayed battle is on show: no battle of the history has it.
const REPLAY: &str = "replay";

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
    /// 匿名统计: the account tried this run, counted or not; one that failed is tried at the next start.
    counting: Vec<String>,
    /// by account, and the accounts still being asked for.
    sevens: std::collections::HashMap<String, Option<crate::battle::Recent>>,
    asking: std::collections::HashSet<String>,
    view: View,
    saved: Saved,
    /// The window started the server itself, and restarts it on another install.
    own: bool,
    /// When `layout.json` was last changed as this window knows, and when it was last looked at (`kit::motion`'s clock).
    layout_at: Option<std::time::SystemTime>,
    layout_looked: f64,
    /// The installs found, the one played last first, and their rows in 设置.
    games: Vec<Found>,
    game_rows: Vec<GameRow>,
    /// Why the folder picked by hand was not taken; empty before any, and once one is.
    game_pick: String,
    /// 主播模式's friends mod as last looked at, and when (`tick` looks again every few seconds while 设置 is on show).
    friends: (Option<radar_core::streamer::Link>, f64),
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
    /// 导入好友分组: the groups read and not yet put on; the folder the mod would go into.
    found: Vec<radar_core::notes::Group>,
    mod_at: String,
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
    /// The height last asked for: the window is as tall as what is on show, until the user sizes it.
    asked: f32,
    // what the last scene came out as
    hits: RefCell<Vec<(Rect, Hit)>>,
    tips: RefCell<Vec<(Rect, &'static str)>>,
    bars: Cell<[Option<Bar>; 4]>,
    heights: Cell<[f32; 2]>,
    wanted: Cell<f32>,
    spinning: Cell<bool>,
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
        if told {
            radar.view.told = true;
            radar.save();
        }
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
        radar
    }

    /// Looks for the installs again, with the one picked by hand if nothing else finds it, and words their rows.
    fn relist(&mut self) {
        self.games = game::found_games();
        if let Some(picked) = self.saved.game.clone().filter(|p| game::is_game(p) && !self.games.iter().any(|g| g.path.as_os_str().eq_ignore_ascii_case(p.as_os_str()))) {
            self.games.push(game::manual(picked));
        }
        self.word_games();
    }

    /// 游戏目录's 手动选择: a dialog on a thread of its own (as `pick_replay`), starting in the install in use.
    fn pick_game(&mut self) {
        let Some((post, waker)) = self.post.clone() else { return };
        let (owner, lang, folder) = (dialog::owner(), self.view.prefs.lang, self.in_use().map(|i| self.games[i].path.clone()));
        std::thread::spawn(move || {
            crate::lang::set(lang);
            if let Some(dir) = dialog::pick_folder(owner, folder) {
                let _ = post.send(News::GameDir(dir));
                waker.wake();
            }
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
    }

    fn word_games(&mut self) {
        let (auto, now) = (self.chosen().is_none(), std::time::SystemTime::now());
        self.game_rows = self.games.iter().enumerate().map(|(i, g)| GameRow { path: g.path.display().to_string(), note: game_note(g, now, auto && i == 0) }).collect();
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
            kept = crate::friends_mod(&self.games[i].path, self.view.prefs.streamer);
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
    }

    fn look_at_friends(&mut self) {
        let game = self.in_use().map(|i| self.games[i].path.as_path());
        let link = game.map_or(radar_core::streamer::Link::Missing, radar_core::streamer::link);
        self.friends = (self.view.prefs.streamer.then_some(link), self.now);
        self.mod_in = game.is_some_and(radar_core::streamer::mod_in);
        // said until the mod is gone after all (taken out by hand, or by the game closed and 删除 mod again), as far as
        // can be seen: a folder that cannot be looked into keeps it said. With 主播模式 on the mod is meant to be in
        self.drop_failed &= !self.view.prefs.streamer && game.is_some_and(radar_core::streamer::mod_maybe_in);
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
            opened: None,
            playback: None,
            replay: String::new(),
            replaying: Arc::default(),
            scrubbing: false,
            release: None,
            owed: false,
            counting: Vec::new(),
            sevens: Default::default(),
            asking: Default::default(),
            view: View { prefs: saved.prefs, locked: saved.locked, size: SIZE, scale: 1.0, ..Default::default() },
            own: false,
            layout_at: None,
            layout_looked: f64::NEG_INFINITY,
            games: Vec::new(),
            game_rows: Vec::new(),
            game_pick: String::new(),
            friends: (None, 0.0),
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
            found: Vec::new(),
            mod_at: String::new(),
            marks: Marks::default(),
            pending: None,
            kept: None,
            now: 0.0,
            pointer: None,
            pressed: None,
            held: None,
            rest: None,
            ops: if saved.mini { vec![Op::Panel(MINI.0, view::mini_size(&saved.prefs.mini).1), Op::Through(saved.locked)] } else { vec![Op::Framed(saved.width.max(MIN.0), SIZE.1)] },
            asked: SIZE.1,
            hits: RefCell::default(),
            tips: RefCell::default(),
            bars: Cell::default(),
            heights: Cell::default(),
            wanted: Cell::new(SIZE.1),
            spinning: Cell::new(false),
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

    /// 近7天 of the live battle's opened player, unless it is here or on its way, or the switch is off; bots have no account.
    fn ask_seven(&mut self, enemy: bool, row: usize) {
        let team = self.live.battle.as_ref().map(|b| if enemy { &b.enemies } else { &b.allies });
        let Some(id) = team.and_then(|t| t.players.get(row)?.account_id.clone()) else { return };
        if !self.view.prefs.yuyuko || self.sevens.contains_key(&id) || !self.asking.insert(id.clone()) {
            return;
        }
        self.sevens_in();
        self.fetch(move |port| Some(seven(port, id)));
    }

    /// Puts this battle's 近7天 answers into the live rows (the server sends none), with those still being asked for
    /// waiting for "seven".
    fn sevens_in(&mut self) {
        let Some(b) = self.live.battle.as_mut() else { return };
        for p in b.allies.players.iter_mut().chain(&mut b.enemies.players) {
            let Some(id) = p.account_id.as_deref() else { continue };
            p.recent = self.sevens.get(id).cloned().flatten();
            p.pending.retain(|w| w != "seven");
            if self.asking.contains(id) {
                p.pending.push("seven".into());
            }
        }
    }

    /// Looks for a newer release, unless that or an update is under way.
    fn check(&mut self) {
        if matches!(self.view.update, Update::Checking | Update::Asking | Update::Loading(_)) || self.post.is_none() {
            return;
        }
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
        crate::stop();
        if update::restart().is_ok() {
            return self.ops.push(Op::Quit);
        }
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
    }

    /// The battle on show: the live one, or one opened from 战绩 or 历史.
    fn model(&self) -> &Model {
        self.opened.as_ref().map_or(&self.live, |o| &o.1)
    }

    fn go(&mut self, tab: Tab) {
        if matches!(tab, Tab::Stats | Tab::History | Tab::Settings | Tab::Notebook | Tab::Help) {
            (self.opened, self.playback) = (None, None);
        }
        if tab == Tab::Settings && self.post.is_some() {
            self.relist(); // an install added or removed while the window was open
        }
        if matches!(tab, Tab::Stats | Tab::History) {
            // what was read before stays on show until the new answers are here
            self.fetch(|port| Some(News::History(get::<Vec<Past>>(port, "/history").unwrap_or_default().into_iter().map(Past::settled).collect())));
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
        let mod_ask = self.view.mod_ask.filter(|a| !matches!(a, Ask::DropTag | Ask::DropPerson(_)));
        self.view = View { tab, open: None, note_all: false, help: None, mod_ask, pane: Scroll::default(), list: Scroll::default(), stats, ..self.view };
    }

    /// A change of page: the old one leaves first, then `go` happens.
    fn leave(&mut self, go: Go, dir: f32) {
        self.view.fx.dir = dir;
        self.marks.leave = Some(self.now);
        self.pending = Some(go);
    }
    fn arrive(&mut self, go: Go) {
        let side = view::side_color(self.model());
        match go {
            Go::Tab(tab) => self.go(tab),
            Go::Open(id) => self.open(id),
            Go::Back => self.back(),
        }
        if view::side_color(self.model()) != side {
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
        self.want_recent.store(true, Ordering::Relaxed);
        (self.view.from, self.view.stats.flash) = (from, Some(Id::of(&id)));
        self.fetch_of(&id, "curve", News::Curve);
        self.fetch_of(&id, "players", News::Did);
        self.fetch_of(&id, "swings", |id, s| News::Swings(Some(id), s));
        self.fetch_of(&id, "review", News::Review);
        self.opened = Some((id, m));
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
        self.view.from = Tab::Settings;
        self.opened = Some((REPLAY.into(), p.model()));
        self.playback = Some(p);
    }

    /// The replayed battle at second `sec`, to the second.
    fn seek(&mut self, sec: f64) {
        let Some(p) = self.playback.as_mut() else { return };
        let at = sec.clamp(0.0, p.end).round();
        if at != p.at {
            p.at = at;
            self.opened = Some((REPLAY.into(), p.model()));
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

    /// The rows of the day list, top down: the total, then the days newest first.
    fn day_index(&self, day: Option<Day>) -> f32 {
        let days = self.recent.as_ref().map(|g| g.answer.summary.days.keys().rev().map(|k| Day::of(k)).collect::<Vec<_>>()).unwrap_or_default();
        day.and_then(|d| days.iter().position(|k| *k == d)).map_or(0.0, |i| i as f32 + 1.0)
    }

    fn pick_day(&mut self, day: Option<Day>) {
        if self.view.stats.day == day {
            return;
        }
        self.view.fx.marker_from = self.day_index(self.view.stats.day);
        self.view.stats.day = day;
        self.view.stats.pick = None;
        self.marks.marker = Some(self.now);
        self.marks.out = Some(self.now);
    }

    fn mini(&mut self, on: bool) {
        if on {
            self.saved.width = self.view.size.0;
            let (w, h) = view::mini_size(&self.view.prefs.mini);
            self.ops.push(Op::Panel(w, h));
        } else {
            self.ops.push(Op::Framed(self.saved.width.max(MIN.0), self.asked));
        }
        self.saved.mini = on;
        (self.pointer, self.pressed, self.held) = (None, None, None);
        self.save();
    }

    /// The roster's layout as `layout.json` has it now, when it changed since it was last read or written here: the
    fn reread_layout(&mut self) {
        let at = std::fs::metadata(radar_core::data::dir().join(format!("{}.json", Layout::FILE))).and_then(|m| m.modified()).ok();
        if at != self.layout_at {
            self.layout_at = at;
            if let Some(l) = Layout::read() {
                let taller = l.mini != self.view.prefs.mini;
                let p = &mut self.view.prefs;
                (p.ape, p.figs, p.figs_live, p.mini, p.group) = (l.ape, l.figs, l.figs_live, l.mini, l.group);
                // the mini panel on show takes its new height
                if taller && self.saved.mini {
                    let (w, h) = view::mini_size(&l.mini);
                    self.ops.push(Op::Panel(w, h));
                }
            }
        }
    }
    fn write_layout(&mut self) {
        // as `save`: a window under test writes nothing
        if self.post.is_none() {
            return;
        }
        let p = self.view.prefs;
        Layout { ape: p.ape, figs: p.figs, figs_live: p.figs_live, mini: p.mini, group: p.group }.write();
        self.layout_at = std::fs::metadata(radar_core::data::dir().join(format!("{}.json", Layout::FILE))).and_then(|m| m.modified()).ok();
    }

    fn click(&mut self, hit: Hit) {
        match hit {
            // explorer hands a URL to the default browser (as 打开 GitHub)
            Hit::Figs => drop(std::process::Command::new("explorer").arg(format!("http://127.0.0.1:{}/layout", self.port)).spawn()),
            Hit::Tab(tab @ (Tab::Stats | Tab::History)) if tab != self.view.tab || self.opened.is_some() => self.leave(Go::Tab(tab), if self.opened.is_some() { -1.0 } else { 1.0 }),
            Hit::Tab(tab) => self.go(tab),
            Hit::Player(enemy, row) => {
                let this = Some((enemy, row));
                self.view.open = if self.view.open == this { None } else { this };
                self.view.note_all = false;
                if self.view.open.is_some() && self.opened.is_none() {
                    self.ask_seven(enemy, row);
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
            }
            Hit::Sort(by) => self.view.stats.sort = recent::next_sort(self.view.stats.sort, by),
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
                    // ticked: on only once the user says yes in the window that asks (`Hit::ModYes`)
                    Toggle::Streamer if !p.streamer => {
                        self.ask_mod(Ask::Streamer);
                        return;
                    }
                    Toggle::Streamer => p.streamer = false,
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
                self.save();
            }
            // explorer hands a URL to the default browser, and opens no console as `cmd /c start` would
            Hit::GitHub => drop(std::process::Command::new("explorer").arg("https://github.com/Simohara/potato-radar").spawn()),
            // the newest exe over the first mirror, for whoever the program could not update
            Hit::Manual => drop(std::process::Command::new("explorer").arg(update::manual()).spawn()),
            Hit::Import => {
                let acc = self.account;
                self.fetch(move |port| {
                    ask(port, "POST /import");
                    Some(get_recent(port, acc))
                });
            }
            Hit::Export => self.back_up(false),
            Hit::ImportData => self.back_up(true),
            Hit::Check if self.view.update == Update::Found => self.view.update = Update::Asking,
            Hit::Check => self.check(),
            Hit::UpdateNow => self.take(),
            // asked again at the next start; until then 设置 still has it
            Hit::UpdateLater => self.view.update = Update::Found,
            Hit::Told => (self.view.told, self.view.purged) = (false, false),
            // the server held back what goes to the author's server till now: started again with what was chosen
            Hit::Shared => {
                (self.view.share_ask, self.view.prefs.share_asked) = (false, true);
                self.save();
                // the first start: to 设置, where the switches and the unread replays are (user, 2026-12-17: "冷启动时自动跳转到设置提示一下")
                self.go(Tab::Settings);
                if self.own && (self.view.prefs.relay || self.view.prefs.stats) {
                    crate::serve(self.port, self.chosen().map(|i| self.games[i].path.as_path()), self.view.prefs);
                    self.live = Model::default();
                }
            }
            Hit::Game(i) if i < self.games.len() && self.chosen() != Some(i) => {
                let moved = self.in_use() != Some(i);
                self.saved.game = Some(self.games[i].path.clone());
                self.save();
                self.friends_mod();
                if moved && self.own {
                    crate::serve(self.port, Some(&self.games[i].path), self.view.prefs);
                    self.live = Model::default();
                }
                self.word_games();
            }
            Hit::Game(_) => {}
            Hit::GameDir => self.pick_game(),
            Hit::Mini => self.mini(true),
            Hit::Restore => self.mini(false),
            Hit::Lock => {
                self.saved.locked = !self.saved.locked;
                self.view.locked = self.saved.locked;
                self.ops.push(Op::Through(self.saved.locked));
                self.save();
            }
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
            Hit::NoteDel(i) => {
                if let Some((account, name, _)) = self.noted() {
                    self.note(&account, &name, |n, now| n.edit(&account, &name, i, "", now));
                }
            }
            Hit::NoteMake | Hit::NoteAdd | Hit::NoteEdit(_) => self.type_note(hit),
            Hit::NoteAll => self.view.note_all = !self.view.note_all,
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
                    }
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
            Hit::Help(i) => self.view.help = if self.view.help == Some(i) { None } else { Some(i) },
            // a bit of `pick` each, for the 32 listed (Gemini's second review: unguarded)
            Hit::Group(i) if i < 32 => self.view.pick ^= 1 << i,
            Hit::Group(_) => {}
            Hit::Take if self.view.pick != 0 => {
                let pick = self.view.pick;
                // the 32 listed only: `pick` has a bit each (Gemini's review, 2026-12-18: a 33rd shifted past it)
                let chosen = std::mem::take(&mut self.found).into_iter().take(32).enumerate().filter(|(i, _)| pick & (1 << i) != 0).map(|(_, g)| g).collect();
                self.view.pick = 0;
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
            Hit::Scrub | Hit::PaneBar | Hit::ListBar | Hit::RowsBar | Hit::ShipsBar => {}
        }
    }

    /// Whom 小本本 is about, by account and name: the player opened in 小本本's page, or in the battle on show; and the
    /// battle a line written now is written in (his map and ship, when he is in the one on show).
    fn noted(&self) -> Option<(String, String, Place)> {
        let b = self.model().battle.as_ref();
        let place = |p: &crate::battle::Player| Place { map: b.map_or_else(String::new, |b| b.map.clone()), ship: p.ship.id.clone(), ship_name: p.ship.name.clone() };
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

    /// The groups read from the game, to pick from before any goes on.
    fn found(&mut self, groups: Vec<radar_core::notes::Group>) {
        self.view.pick = 0;
        self.contacts = crate::lang::t(if groups.is_empty() { "游戏里没读到好友和分组" } else { "读到了，选要导入的分组" }).into_owned();
        self.found = groups;
    }

    /// The groups the mod wrote, put on: how many people that changed, and how many each group has.
    fn took(&mut self, groups: Vec<radar_core::notes::Group>) {
        if groups.is_empty() {
            self.contacts = crate::lang::t("游戏里没读到好友和分组").into_owned();
            return;
        }
        let mut changed = 0;
        self.note("", "", |n, now| changed = n.import(&groups, now));
        let each: Vec<String> = groups.iter().map(|g| format!("{} {}", g.tag, g.people.len())).collect();
        self.contacts = format!("{} · {}", crate::lang::t(&format!("新贴了 {} 人", changed)), each.join(" · "));
    }

    /// 玩家备注: `f` on the notes as the file has them now (an import may have changed it since), then written back.
    /// Notes that cannot be read stay as they are, unchanged. The tests write nothing.
    fn note(&mut self, account: &str, name: &str, f: impl FnOnce(&mut Notes, u64)) {
        let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        if self.post.is_none() {
            f(&mut self.notes, now);
            self.prune_book();
            return;
        }
        let dir = radar_core::data::dir();
        match Notes::read(&dir) {
            Ok(mut notes) => {
                f(&mut notes, now);
                if let Err(e) = notes.write(&dir) {
                    eprintln!("player notes not written ({account} {name}): {e}");
                }
                self.notes = notes;
                self.prune_book();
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
        let (owner, scale, noting) = (dialog::owner(), self.view.scale.max(1.0), self.noting.clone());
        std::thread::spawn(move || {
            if let Some(typed) = input::ask(owner, at, scale, &text, max).filter(|t| *t != text) {
                let _ = post.send(News::Noted(account, name, what, typed));
                waker.wake();
            }
            noting.store(false, Ordering::Release);
        });
    }

    /// What a scroll bar moves.
    fn scroll(&mut self, bar: Hit) -> Option<(&mut Scroll, Bar)> {
        let [pane, list, rows, ships] = self.bars.get();
        match bar {
            Hit::PaneBar => Some((&mut self.view.pane, pane?)),
            Hit::ListBar => Some((&mut self.view.list, list?)),
            Hit::RowsBar => Some((&mut self.view.stats.rows, rows?)),
            Hit::ShipsBar => Some((&mut self.view.stats.ships, ships?)),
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
        let fx = Fx {
            out: since(m.out),
            enter: since(m.enter),
            grow: since(m.grow),
            marker: since(m.marker),
            fold: [(since(m.fold[0]), self.view.fx.fold[0].1), (since(m.fold[1]), self.view.fx.fold[1].1)],
            pick: since(m.pick),
            leave: since(m.leave),
            arrive: since(m.arrive),
            side: since(m.side),
            flash: since(m.flash),
            tip: since(m.tip),
            alert: since(m.alert),
            ..self.view.fx
        };
        self.view.fx = fx;
    }

    /// The old day has faded: the new one comes in, its numbers counting from the old ones.
    fn swap_day(&mut self, now: f64) {
        let s = self.view.stats;
        if s.shown == s.day || self.marks.out.is_some_and(|t| now - t < FADE) {
            return;
        }
        if let Some(g) = &self.recent {
            let card = |d: Option<Day>| d.and_then(|d| g.answer.summary.days.get(d.as_str())).or(g.answer.summary.periods.get("7d").and_then(Option::as_ref));
            if let Some(old) = card(s.shown) {
                self.view.fx.from = view::stats::numbers(&old.total);
            }
        }
        self.view.stats.shown = s.day;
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
        Lists { history: self.history.as_deref(), recent: self.recent.as_ref(), me, account, games: &self.game_rows, game: self.in_use(), game_pick: &self.game_pick, backup: [&self.backup[0], &self.backup[1]], release: self.release.as_ref().map(|r| &r.1), playback: self.playback.as_ref().filter(|_| self.opened.as_ref().is_some_and(|o| o.0 == REPLAY)), replay: &self.replay, notes: Some(&self.notes), contacts: &self.contacts, found: &self.found, mod_at: &self.mod_at, friends: self.friends.0.filter(|_| self.view.prefs.streamer), mod_in: self.mod_in, drop_failed: self.drop_failed, book_open: &self.book_open, book: self.book.as_ref(), drop_tag: self.drop_tag.as_deref() }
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
        (self.view.stats.day, self.view.stats.shown, self.view.stats.pick) = (None, None, None);
        (self.view.pane, self.view.list, self.view.stats.rows, self.view.stats.ships) = Default::default();
        self.fetch(move |port| Some(get_recent(port, Some(next))));
    }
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
        self.now = now;
        (self.view.size, self.view.scale) = (size, scale);
        self.view.turn = (now / 0.8).fract() as f32;
        self.view.breath = (now / 2.4).fract() as f32;
        let [pane, list, rows, ships] = self.bars.get();
        let s = &mut self.view.stats;
        for (scroll, bar) in [(&mut self.view.pane, pane), (&mut self.view.list, list), (&mut s.rows, rows), (&mut s.ships, ships)] {
            Bar::fit(bar, scroll);
            scroll.tick(now);
        }
        if let (Some(go), Some(t)) = (self.pending, self.marks.leave)
            && now - t >= LEAVE
        {
            (self.pending, self.marks.leave) = (None, None);
            self.arrive(go);
        }
        self.swap_day(now);
        // saved from the layout page: on show within a second
        if self.post.is_some() && now - self.layout_looked >= 1.0 {
            self.layout_looked = now;
            self.reread_layout();
        }
        // the game writes friends.json some seconds after it starts, and the mod may be taken out by hand: 设置 follows
        // (and a failed delete is looked at again while said, though no mod could be seen: Gemini's third review)
        if self.view.tab == Tab::Settings && (self.view.prefs.streamer || self.mod_in || self.drop_failed) && now - self.friends.1 >= 3.0 {
            self.look_at_friends();
        }
        if self.owed && self.view.update == Update::Found && !self.saved.mini && !self.fighting() {
            (self.owed, self.view.update) = (false, Update::Asking);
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
        self.sample(now);
        self.view.hover = self.held.map(|h| h.bar).or_else(|| self.pointer.and_then(|(x, y)| self.hit(x, y)));
    }

    fn scene(&self) -> Scene<Style> {
        let model = self.model();
        let page = if self.saved.mini {
            view::mini(model, &self.view, self.measure.as_ref())
        } else {
            let page = view::page(model, &self.lists(), &self.view, self.measure.as_ref());
            self.wanted.set(page.wanted.ceil()); // a window half a pixel too low would get a scroll bar
            page
        };
        self.hits.replace(page.hits);
        self.tips.replace(page.tips);
        self.bars.set([page.pane, page.list, page.rows, page.ships]);
        self.heights.set(page.heights);
        self.spinning.set(page.spinning);
        page.scene
    }

    fn animating(&self) -> bool {
        let waits = self.view.tip.is_none() && self.rest.is_some_and(|r| r.1.is_finite());
        let s = &self.view.stats;
        let scrolls = [self.view.pane, self.view.list, s.rows, s.ships].iter().any(Scroll::moving);
        waits || self.spinning.get() || scrolls || self.view.fx.moving() || self.pending.is_some() || s.shown != s.day
    }

    fn woken(&mut self) {
        while let Ok(news) = self.news.try_recv() {
            match news {
                News::Battle(b, frames) => {
                    self.live = Model { battle: Some(b), ..Default::default() };
                    // a new battle asks again; what the server kept from the last day answers at once
                    (self.sevens, self.asking) = Default::default();
                    self.sevens_in();
                    frames.into_iter().for_each(|f| self.live.add(f));
                    self.review_live(true);
                    if self.opened.is_none() {
                        self.view.open = None;
                    }
                }
                News::Update(b) => {
                    self.live.battle = Some(b);
                    self.sevens_in();
                }
                News::Seven(id, recent) => {
                    self.asking.remove(&id);
                    if let Some(recent) = recent {
                        self.sevens.insert(id, recent);
                    }
                    self.sevens_in();
                }
                News::Frame(f) if f.clock != self.live.clock => {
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
                News::Frame(_) => {}
                News::History(list) => self.history = Some(list),
                // a failed ask keeps what was read before, and says so
                News::Recent(None) => {
                    if let Some(g) = self.recent.as_mut() {
                        g.down = true;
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
                }
                News::Curve(id, curve) => {
                    if let Some(m) = self.opened_as(&id) {
                        m.curve = curve;
                    }
                }
                News::Did(id, did) => {
                    if let Some(m) = self.opened_as(&id) {
                        m.did = did;
                    }
                }
                News::Swings(None, swings) => self.live.swings = swings,
                News::Backup(import, note, settings) => {
                    self.backup[usize::from(import)] = note;
                    if let (true, Ok(notes)) = (import, Notes::read(&radar_core::data::dir())) {
                        self.notes = notes;
                        self.prune_book();
                    }
                    if settings {
                        self.adopt_settings();
                    }
                }
                News::Checked(Ok(Some(found))) => (self.release, self.owed, self.view.update) = (Some(found), true, Update::Found),
                News::Checked(Ok(None)) => self.view.update = Update::Latest,
                News::Checked(Err(why)) => self.view.update = Update::Failed(why),
                News::Loaded(got) => self.view.update = Update::Loading(got),
                News::Counted(id, true) => {
                    self.saved.counted.push(id);
                    self.save();
                }
                News::Counted(_, false) => {}
                News::Taken(Ok(())) => self.restart(),
                News::Taken(Err(why)) => self.view.update = Update::Broken(why),
                News::Review(id, review) => {
                    if self.live.battle.as_ref().and_then(Battle::id).is_some_and(|live| live == id) {
                        self.live.review = Some(review.clone());
                    }
                    if let Some(m) = self.opened_as(&id) {
                        m.review = Some(review);
                    }
                }
                News::Replay(Ok((p, note))) => {
                    self.replay = note;
                    self.show_replay(p);
                }
                News::Replay(Err(why)) => self.replay = why,
                News::GameDir(dir) => self.take_game(dir),
                News::Noted(account, name, what, typed) => self.note(&account, &name, |n, now| match what {
                    Typed::Tag => n.make(&account, &name, &typed, now),
                    Typed::Add(place) => n.add(&account, &name, &typed, &place, now),
                    Typed::Edit(i) => n.edit(&account, &name, i, &typed, now),
                }),
                News::Swings(Some(id), swings) => {
                    if let Some(m) = self.opened_as(&id) {
                        m.swings = swings;
                    }
                }
            }
        }
        self.count();
    }

    fn pointer(&mut self, kind: Pointer, x: f32, y: f32) {
        let hit = if kind == Pointer::Leave { None } else { self.hit(x, y) };
        self.pointer = (kind != Pointer::Leave).then_some((x, y));
        match kind {
            Pointer::Down => {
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
        let [pane, list, rows, ships] = self.bars.get();
        let h = self.view.size.1;
        let on = |b: Option<Bar>| b.is_some_and(|b| b.area.contains(x, y));
        // a folded table takes the wheel only while all of it is in sight, and gives it to the page at its end
        let whole = |b: Option<Bar>| b.is_some_and(|b| b.area.y >= 52.5 && b.area.bottom() <= h + 0.5);
        let s = &mut self.view.stats;
        let taken = (on(rows) && whole(rows) && s.rows.wheel(notches)) || (on(ships) && whole(ships) && s.ships.wheel(notches)) || (on(list) && self.view.list.wheel(notches));
        if !taken && on(pane) {
            self.view.pane.wheel(notches);
        }
    }

    fn hand(&self) -> bool {
        self.view.hover.is_some_and(|h| !h.is_bar())
    }

    fn is_drag_area(&self, x: f32, y: f32) -> bool {
        self.hit(x, y).is_none()
    }

    fn double_click(&mut self) {
        self.mini(false);
    }

    fn take_ops(&mut self) -> Vec<Op> {
        let mut ops = std::mem::take(&mut self.ops);
        if !self.saved.mini && self.wanted.get() != self.asked {
            self.asked = self.wanted.get();
            ops.push(Op::Height(self.asked));
        }
        ops
    }
}
