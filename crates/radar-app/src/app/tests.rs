use super::*;
use crate::view::tests::{Flat, answer, logged, replayed};
use std::time::Duration;

#[test]
fn the_friends_mod_goes_to_the_install_found_as_well_as_one_picked() {
    // the install found, none picked by hand (2026-12-17: the test exe skipped it, `chosen` being none)
    let game = std::env::temp_dir().join(format!("potato-radar-friends-app-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&game);
    std::fs::create_dir_all(game.join("bin").join("1")).unwrap();
    let ours = game.join(r"bin\1\res_mods\PnFMods\PotatoRadarFriends");
    let mut r = radar(1600.0);
    r.games = vec![Found { path: game.clone(), source: Source::GameCenter, played: None }];
    assert_eq!((r.saved.game.as_ref(), r.in_use()), (None, Some(0)));
    r.word_games();
    r.go(Tab::Settings);
    r.settle();
    // ticked: the window shared with 小本本 asks first (user, 2026-12-17: "换成共用确认窗"); 取消 leaves it all off
    use crate::view::Ask;
    use radar_core::streamer::Link;
    r.press(Hit::Toggle(Toggle::Streamer));
    assert_eq!((r.view.mod_ask, r.view.prefs.streamer), (Some(Ask::Streamer), false));
    assert!(r.mod_at.ends_with("PotatoRadarFriends") && !ours.exists());
    r.press(Hit::ModNo);
    assert_eq!((r.view.mod_ask, r.view.prefs.streamer, r.contacts.as_str()), (None, false, ""));
    assert!(!ours.exists());
    // 装并打开: on, the mod in; 设置 says it waits for the game
    r.press(Hit::Toggle(Toggle::Streamer));
    r.press(Hit::ModYes);
    assert!(r.view.prefs.streamer && r.view.mod_ask.is_none() && ours.join("Main.py").is_file());
    assert_eq!(r.lists().friends, Some(Link::Waiting));
    // the game started and wrote its friends: 设置 follows within seconds
    std::fs::write(ours.join("friends.json"), r#"{"time": 1, "friends": [1, 2, 3], "how": "hub", "error": ""}"#).unwrap();
    let later = r.now + 5.0;
    r.tick(later, r.view.size, 1.0);
    assert_eq!(r.lists().friends, Some(Link::Friends(3)));
    // unticked: no window, no row, the mod out
    r.press(Hit::Toggle(Toggle::Streamer));
    assert!(!ours.exists());
    assert_eq!((r.view.mod_ask, r.lists().friends), (None, None));
    // 删除 mod (user, 2026-12-18: "给个按钮可以删掉mod，就在主播模式那里"): shown only with the mod in, 小本本's
    // too, and it takes the mod out and 主播模式 off
    assert!(!r.lists().mod_in);
    r.press(Hit::Toggle(Toggle::Streamer));
    r.press(Hit::ModYes);
    radar_core::contacts::install(&game).unwrap();
    r.look_at_friends();
    assert!(r.lists().mod_in);
    // a file in it held: said in red, the mod still there; let go, a second click takes it out, and the groups read
    // and not yet put on with it
    use std::os::windows::fs::OpenOptionsExt;
    let held = std::fs::OpenOptions::new().read(true).share_mode(0).open(ours.join("Main.py")).unwrap();
    r.found = vec![radar_core::notes::Group { tag: "队友".into(), people: vec![("1".into(), "a".into())] }];
    r.press(Hit::DropMod);
    assert!(r.lists().drop_failed && r.lists().mod_in && !r.view.prefs.streamer && r.found.len() == 1);
    drop(held);
    r.press(Hit::DropMod);
    assert!(!ours.exists() && !r.view.prefs.streamer && !r.lists().mod_in && !r.lists().drop_failed && r.found.is_empty());
}

#[test]
fn the_import_takes_the_mod_out_once_it_has_read() {
    // user, 2026-12-18: "那个mod应该用完一次就直接删掉，而不是永久留在游戏里面，除非你开着主播模式才会留着"
    use crate::view::Ask;
    use radar_core::contacts;
    let game = std::env::temp_dir().join(format!("potato-radar-import-once-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&game);
    for b in ["1", "2"] {
        std::fs::create_dir_all(game.join("bin").join(b).join(r"res_mods\PnFMods\TeamHP")).unwrap();
    }
    let (ours, older) = (game.join(r"bin\2\res_mods\PnFMods\PotatoRadarFriends"), game.join(r"bin\1\res_mods\PnFMods\PotatoRadarFriends"));
    let listed = r#"{"time": 1, "friends": [1, 2], "names": [[1, "a"], [2, "b"]], "groups": [], "how": "hub", "error": ""}"#;
    let mut r = radar(1110.0);
    r.games = vec![Found { path: game.clone(), source: Source::GameCenter, played: None }];
    // 主播模式 off: not read yet, it stays; read, the groups are offered and the mod is gone from every build, the
    // other mods and the loader left
    contacts::install(&game).unwrap();
    // one left by 小本本 in a build before the game's update
    std::fs::create_dir_all(&older).unwrap();
    std::fs::write(older.join(contacts::KEPT), "").unwrap();
    r.contacts();
    assert!(ours.join("Main.py").is_file() && r.found.is_empty());
    std::fs::write(ours.join("friends.json"), r#"{"time": 1, "friends": [], "how": "none", "error": "hub: x"}"#).unwrap();
    r.contacts();
    assert!(ours.join("Main.py").is_file() && r.found.is_empty(), "nothing read: kept to try again");
    // read, but nobody in it yet: kept for its read 5 minutes on (Gemini's review)
    std::fs::write(ours.join("friends.json"), r#"{"time": 1, "friends": [], "groups": [], "how": "hub", "error": ""}"#).unwrap();
    r.contacts();
    assert!(ours.join("Main.py").is_file() && r.found.is_empty() && !r.drop_failed);
    std::fs::write(ours.join("friends.json"), listed).unwrap();
    r.contacts();
    assert_eq!(r.found.len(), 1);
    assert!(!ours.exists() && !older.exists() && !r.mod_in && !r.drop_failed);
    for b in ["1", "2"] {
        assert!(game.join("bin").join(b).join(r"res_mods\PnFMods\TeamHP").is_dir());
    }
    assert!(game.join(r"bin\2\res_mods\PnFModsLoader.py").is_file());
    // the next import asks to put it in again
    r.contacts();
    assert_eq!(r.view.mod_ask, Some(Ask::Notes));
    r.view.mod_ask = None;
    // a file of it held: the groups are still offered, and the user told where to take it out
    contacts::install(&game).unwrap();
    std::fs::write(ours.join("friends.json"), listed).unwrap();
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(ours.join("friends.json.tmp")).unwrap()
    };
    r.found.clear();
    r.contacts();
    // told to import before 删除 mod, which lets the groups go (Gemini's review)
    assert!(r.found.len() == 1 && r.drop_failed && r.mod_in && r.contacts.contains("先导入"));
    r.view.pick = 1;
    r.click(Hit::Take);
    assert!(r.found.is_empty() && r.notes.get("1").is_some());
    drop(held);
    r.click(Hit::DropMod);
    assert!(!ours.exists() && !r.drop_failed && !r.mod_in);
    // 主播模式 on: kept for it, no longer 小本本's in any build, so unticking it takes it out of every one
    r.view.prefs.streamer = true;
    r.friends_mod();
    contacts::install(&game).unwrap();
    std::fs::create_dir_all(&older).unwrap();
    std::fs::write(older.join(contacts::KEPT), "").unwrap();
    std::fs::write(ours.join("friends.json"), listed).unwrap();
    r.contacts();
    assert!(r.found.len() == 1 && ours.join("Main.py").is_file() && ours.join("friends.json").is_file());
    assert!(!ours.join(contacts::KEPT).exists() && !older.join(contacts::KEPT).exists() && !r.drop_failed);
    // a mark that will not go (a folder of the name) is not "the mod not taken out": 主播模式 keeps it anyway
    std::fs::create_dir_all(ours.join(contacts::KEPT)).unwrap();
    r.contacts();
    assert!(ours.join("Main.py").is_file() && !r.drop_failed && !r.contacts.contains("没删掉"));
    std::fs::remove_dir(ours.join(contacts::KEPT)).unwrap();
    // unticked with a file held: said in red (it used to be dropped silently)
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(ours.join("friends.json.tmp")).unwrap()
    };
    r.view.prefs.streamer = false;
    r.friends_mod();
    assert!(r.drop_failed && r.mod_in);
    // ticked again: the mod is meant to be in, the red goes (Gemini's second review: it stuck)
    r.view.prefs.streamer = true;
    r.friends_mod();
    assert!(!r.drop_failed && r.mod_in);
    r.view.prefs.streamer = false;
    r.friends_mod();
    assert!(r.drop_failed);
    drop(held);
    r.friends_mod();
    assert!(!ours.exists() && !older.exists() && !r.mod_in && !r.drop_failed);
    std::fs::remove_dir_all(&game).unwrap();
}

#[test]
fn more_groups_than_listed_take_only_those_picked() {
    // 32 listed, a bit of `pick` each; a 33rd shifted past it and panicked (Gemini's review, 2026-12-18)
    let mut r = radar(1110.0);
    r.found = (0..40).map(|i| radar_core::notes::Group { tag: format!("g{i}"), people: vec![(format!("{}", 100 + i), "x".into())] }).collect();
    // a tick past the 32 changes nothing (and does not panic)
    r.click(Hit::Group(40));
    assert_eq!(r.view.pick, 0);
    r.click(Hit::Group(1));
    r.click(Hit::Take);
    assert!(r.notes.get("101").is_some() && ["100", "132", "133"].iter().all(|a| r.notes.get(a).is_none()));
}

#[test]
fn the_old_friends_mod_goes_from_every_install_once() {
    // user, 2026-12-18: "下次更新时自动去玩家的每个wows目录里删除旧的mod（不管有没有）"
    let root = std::env::temp_dir().join(format!("potato-radar-purge-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    let (a, b, bare) = (root.join("a"), root.join("b"), root.join("bare"));
    let mods = |game: &std::path::Path, build: &str| game.join("bin").join(build).join(r"res_mods\PnFMods");
    for (game, build) in [(&a, "1"), (&a, "2"), (&b, "9")] {
        std::fs::create_dir_all(mods(game, build).join("PotatoRadarFriends")).unwrap();
        std::fs::write(mods(game, build).join(r"PotatoRadarFriends\Main.py"), "old").unwrap();
        std::fs::create_dir_all(mods(game, build).join("TeamHP")).unwrap();
    }
    std::fs::write(mods(&a, "2").join(r"PotatoRadarFriends\kept-for-notes"), "").unwrap();
    std::fs::create_dir_all(bare.join("bin")).unwrap();
    // a file of the name is not ours to take, nor a junction of it, nor what it points at (Gemini's second review:
    // nothing at or through a link is touched); and an install whose bin is a junction holds nothing to take, which is
    // no failure to be tried again at every start
    let junction = |at: &std::path::Path, to: &std::path::Path| {
        let made = std::process::Command::new("cmd").args(["/C", "mklink", "/J"]).arg(at).arg(to).output().unwrap();
        assert!(made.status.success() && at.exists(), "{made:?}");
    };
    std::fs::create_dir_all(mods(&b, "3")).unwrap();
    std::fs::write(mods(&b, "3").join("PotatoRadarFriends"), "a file").unwrap();
    let outside = root.join("outside");
    std::fs::create_dir_all(&outside).unwrap();
    for f in ["keep.txt", "Main.py", "kept-for-notes"] {
        std::fs::write(outside.join(f), "keep").unwrap();
    }
    std::fs::create_dir_all(mods(&b, "4")).unwrap();
    let link = mods(&b, "4").join("PotatoRadarFriends");
    junction(&link, &outside);
    let (linked, shared) = (root.join("linked"), root.join("shared-bin"));
    std::fs::create_dir_all(shared.join(r"7\res_mods\PnFMods\PotatoRadarFriends")).unwrap();
    std::fs::create_dir_all(&linked).unwrap();
    junction(&linked.join("bin"), &shared);
    let mut r = radar(1110.0);
    r.games = [&a, &b, &bare, &linked, &root.join("gone")].map(|p| Found { path: p.to_path_buf(), source: Source::GameCenter, played: None }).to_vec();
    r.view.prefs.streamer = true;
    // the old mod writing in a game left open: that install's is kept for the next start
    let held = {
        use std::os::windows::fs::OpenOptionsExt;
        std::fs::OpenOptions::new().write(true).create(true).truncate(true).share_mode(0).open(mods(&b, "9").join(r"PotatoRadarFriends\friends.json")).unwrap()
    };
    r.purge_mods(true);
    for (game, build) in [(&a, "1"), (&a, "2")] {
        assert!(!mods(game, build).join("PotatoRadarFriends").exists() && mods(game, build).join("TeamHP").is_dir(), "{game:?} {build}");
    }
    assert!(mods(&b, "3").join("PotatoRadarFriends").is_file());
    assert!(link.exists() && ["keep.txt", "Main.py", "kept-for-notes"].iter().all(|f| outside.join(f).is_file()));
    assert!(shared.join(r"7\res_mods\PnFMods\PotatoRadarFriends").is_dir());
    assert!(!r.view.prefs.streamer && r.view.purged && !r.saved.mod_purged && r.saved.mod_told);
    // the next start: taken out then, 主播模式 ticked again in between left ticked, and nothing said twice
    drop(held);
    (r.view.prefs.streamer, r.view.purged) = (true, false);
    r.purge_mods(true);
    assert!(!mods(&b, "9").join("PotatoRadarFriends").exists() && mods(&b, "9").join("TeamHP").is_dir());
    assert!(r.view.prefs.streamer && !r.view.purged && r.saved.mod_purged);
    r.view.purged = true;
    // the window says so in red, and one click closes it
    r.settle();
    r.press(Hit::Told);
    assert!(!r.view.purged);
    // the junctions taken out by hand first: remove_dir on a junction takes the link alone
    std::fs::remove_dir(&link).unwrap();
    std::fs::remove_dir(linked.join("bin")).unwrap();
    std::fs::remove_dir_all(&root).unwrap();
}

#[test]
fn a_click_on_another_install_is_kept_and_followed() {
    let mut r = radar(1600.0);
    let ago = |days: u64| Some(std::time::SystemTime::now() - Duration::from_secs(days * 86_400));
    r.games = vec![
        Found { path: r"D:\wgc".into(), source: Source::GameCenter, played: ago(0) },
        Found { path: r"D:\steam".into(), source: Source::Steam, played: ago(400) },
    ];
    r.word_games();
    r.go(Tab::Settings);
    r.settle();
    assert!(r.want_recent.load(Ordering::Relaxed));
    assert_eq!((r.in_use(), r.game_rows[0].note.as_str(), r.game_rows[1].note.as_str()), (Some(0), "WG 游戏中心 · 最近一局：今天 · 自动选的", "Steam · 最近一局：1 年前"));
    r.press(Hit::Game(1));
    r.frame();
    assert_eq!((r.saved.game.as_deref(), r.in_use()), (Some(std::path::Path::new(r"D:\steam")), Some(1)));
    assert!(!r.game_rows.iter().any(|g| g.note.contains("自动")));
    r.saved.game = Some(r"D:\gone".into()); // uninstalled since: the one played last again
    assert_eq!(r.in_use(), Some(0));
    // the same page: a map's name the way the China server has it, and kept
    r.press(Hit::Maps(crate::battle::Maps::China));
    assert_eq!((r.view.prefs.maps, r.saved.prefs.maps), (crate::battle::Maps::China, crate::battle::Maps::China));
    // and the win model: both on until unticked, kept like the rest
    assert_eq!((r.view.prefs.model, r.view.prefs.personal), (Mode::Full, true));
    r.press(Hit::Toggle(Toggle::Full));
    assert_eq!((r.view.prefs.model, r.saved.prefs.model, r.view.prefs.personal), (Mode::NoApi, Mode::NoApi, true));
    r.press(Hit::Toggle(Toggle::Personal));
    assert_eq!((r.saved.prefs.model, r.saved.prefs.personal), (Mode::NoApi, false));
    r.go(Tab::Focus);
    assert!(!r.want_recent.load(Ordering::Relaxed));
}

/// 手动选择: a folder without the client says so; a China server one that nothing finds is listed and followed.
#[test]
fn a_folder_picked_by_hand_is_listed_and_followed() {
    let mut r = radar(1600.0);
    let root = std::env::temp_dir().join(format!("potato-radar-pick-{}", std::process::id()));
    let cn = root.join("World_of_Warships_CN360");
    std::fs::create_dir_all(&cn).unwrap();
    std::fs::File::create(cn.join("WorldOfWarships.exe")).unwrap();
    r.take_game(root.join("nothing"));
    let refused = (r.game_pick.clone(), r.saved.game.clone());
    r.take_game(cn.clone());
    let picked = r.in_use().map(|i| (r.games[i].source, r.game_rows[i].note.clone()));
    r.go(Tab::Settings);
    r.settle();
    std::fs::remove_dir_all(&root).unwrap();
    assert!(refused.0.contains("WorldOfWarships.exe") && refused.1.is_none(), "{refused:?}");
    assert_eq!((r.game_pick.as_str(), r.saved.game.as_deref()), ("", Some(cn.as_path())));
    assert_eq!(picked, Some((Source::Manual, "手动选的 · 没有对局".into())));
    assert!(r.at(Hit::GameDir).is_some());
}

#[test]
fn a_replay_opens_at_its_first_swing_and_goes_wherever_it_is_dragged_or_sent() {
    let mut r = radar(1600.0);
    r.go(Tab::Settings);
    r.settle();
    assert!(r.at(Hit::Replay).is_some());
    r.show_replay(replayed());
    r.settle();
    let sec = |r: &Radar| r.model().frame.as_ref().and_then(|f| f.sec).unwrap();
    let shown = |r: &Radar| r.model().swings.len();
    // opened at the first swing after the opening minutes: the page is the window of that second
    assert_eq!((r.view.tab, r.playback.as_ref().unwrap().at, shown(&r)), (Tab::Focus, 200.0, 1));
    assert!(sec(&r) <= 200.0 && sec(&r) > 180.0, "{}", sec(&r));
    // a chip: to its second
    r.press(Hit::Node(1));
    assert_eq!((r.playback.as_ref().unwrap().at, shown(&r)), (400.0, 2));
    assert!(sec(&r) <= 400.0 && sec(&r) > 380.0);
    // the curve: held at its left end, dragged past its right one
    let c = r.at(Hit::Scrub).unwrap();
    r.pointer(Pointer::Down, c.x + 8.0, c.y + 20.0);
    assert_eq!((r.playback.as_ref().unwrap().at, shown(&r)), (0.0, 0));
    r.pointer(Pointer::Move, c.right() + 40.0, c.y - 300.0);
    r.pointer(Pointer::Up, c.right() + 40.0, c.y - 300.0);
    let end = r.playback.as_ref().unwrap().end;
    assert_eq!((r.playback.as_ref().unwrap().at, sec(&r), end), (576.0, 576.0, 576.0));
    // a move with nothing held moves nothing
    r.pointer(Pointer::Move, c.x + 8.0, c.y + 20.0);
    assert_eq!(r.playback.as_ref().unwrap().at, 576.0);
    // back to 设置, and the replay is gone
    r.press(Hit::Back);
    assert_eq!((r.view.tab, r.playback.is_none(), r.lists().playback.is_none()), (Tab::Settings, true, true));
}

/// 战绩 over the saved /recent, in a window `h` high, asking nothing of a server.
fn radar(h: f32) -> Radar {
    let (_, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    let got = answer();
    r.history = Some(logged(&got));
    r.recent = Some(got);
    r.view.tab = Tab::Stats;
    r.view.size = (840.0, h);
    r.frame();
    r
}
impl Radar {
    fn frame(&mut self) {
        let (size, now) = (self.view.size, self.now + 1.0 / 60.0);
        self.tick(now, size, 1.0);
        self.scene();
    }
    /// Frames until nothing moves; at most three seconds of them.
    fn settle(&mut self) {
        for _ in 0..180 {
            self.frame();
            // a spinner or a breathing 有新版 moves for as long as it is on show: not a motion to wait out
            self.spinning.set(false);
            if !self.animating() {
                return;
            }
        }
        panic!("still moving after three seconds");
    }
    fn at(&self, hit: Hit) -> Option<Rect> {
        self.hits.borrow().iter().find(|h| h.1 == hit).map(|h| h.0)
    }
    fn press(&mut self, hit: Hit) {
        let r = self.at(hit).unwrap_or_else(|| panic!("{hit:?} is not on the page"));
        let (x, y) = (r.x + r.w / 2.0, r.y + r.h / 2.0);
        self.pointer(Pointer::Down, x, y);
        self.pointer(Pointer::Up, x, y);
        self.settle();
    }
    fn marker(&self) -> Rect {
        let mark = kit::scene::Color::hex(0xf0f2f4, 1.0);
        let scene = self.scene();
        scene.items.iter().find_map(|i| match i.kind {
            kit::scene::Kind::Fill { rect, color, .. } if color == mark && rect.h == 40.0 => Some(rect),
            _ => None,
        }).unwrap()
    }
}

#[test]
fn the_marker_follows_the_day_picked_and_back() {
    let mut r = radar(3000.0);
    let latest = Day::of(r.recent.as_ref().unwrap().answer.summary.days.keys().last().unwrap());
    assert_eq!(r.marker().y, r.at(Hit::Day(None)).unwrap().y);
    r.press(Hit::Day(Some(latest)));
    assert_eq!((r.view.stats.day, r.view.stats.shown), (Some(latest), Some(latest)));
    assert_eq!(r.marker().y, r.at(Hit::Day(Some(latest))).unwrap().y);
    r.press(Hit::Day(None));
    assert_eq!(r.marker().y, r.at(Hit::Day(None)).unwrap().y);
    assert!(r.at(Hit::Fold(Table::Rows)).is_none(), "the total has no per-battle table");
}

#[test]
fn a_bar_shows_its_battle_under_the_chart_and_the_page_stays() {
    let mut r = radar(600.0);
    r.press(Hit::Day(Some(Day::of(r.recent.as_ref().unwrap().answer.summary.days.keys().last().unwrap()))));
    r.view.pane.jump(250.0);
    r.settle();
    let bars: Vec<(Rect, Hit)> = r.hits.borrow().iter().filter(|h| matches!(h.1, Hit::Pick(_))).copied().collect();
    // the newest battle: the last column of the last line
    let (at, Hit::Pick(id)) = bars[bars.len() - 1] else { unreachable!() };
    r.press(Hit::Pick(id));
    assert_eq!((r.view.pane.offset(), r.at(Hit::Pick(id)).unwrap().y), (250.0, at.y));
    assert_eq!(r.view.stats.pick, Some(id));
    // the picked battle is a row under the bars that opens it
    let row = r.hits.borrow().iter().find(|h| h.1 == Hit::Open(id) && h.0.y > at.bottom() && h.0.y < at.bottom() + 120.0).map(|h| h.0);
    assert!(row.is_some());
    r.press(Hit::Pick(id));
    assert_eq!(r.view.stats.pick, None);
}

#[test]
fn coming_back_from_a_battle_restores_every_scroll() {
    let mut r = radar(600.0);
    r.press(Hit::Day(Some(Day::of(r.recent.as_ref().unwrap().answer.summary.days.keys().last().unwrap()))));
    r.view.pane.jump(330.0);
    r.view.stats.rows.jump(72.0);
    r.settle();
    let id = r.hits.borrow().iter().find_map(|h| match h.1 {
        Hit::Open(id) if h.0.y > 300.0 => Some(id),
        _ => None,
    }).unwrap();
    r.press(Hit::Open(id));
    assert!(r.opened.is_some() && r.view.tab == Tab::Focus && r.view.from == Tab::Stats);
    assert_eq!(r.view.pane.offset(), 0.0);
    r.press(Hit::Back);
    assert!(r.opened.is_none() && r.view.tab == Tab::Stats);
    assert_eq!((r.view.pane.offset(), r.view.stats.rows.offset(), r.view.stats.flash), (330.0, 72.0, Some(id)));
}

#[test]
fn a_folded_table_takes_the_wheel_only_when_all_of_it_is_seen() {
    let mut r = radar(600.0);
    r.press(Hit::Day(Some(Day::of(r.recent.as_ref().unwrap().answer.summary.days.keys().last().unwrap()))));
    let rows = |r: &Radar| r.bars.get()[2].unwrap();
    // the table runs off the bottom of the window: the page scrolls
    let pane_to = |r: &mut Radar, top: f32| {
        let off = r.view.pane.offset() + rows(r).area.y - top;
        r.view.pane.jump(off);
        r.settle();
    };
    pane_to(&mut r, 500.0);
    let (before, area) = (r.view.pane.offset(), rows(&r).area);
    r.wheel(area.x + 50.0, area.y + 20.0, -1.0);
    r.settle();
    assert!(r.view.pane.offset() > before && r.view.stats.rows.offset() == 0.0);
    // all of it in sight: the table scrolls, the page does not
    pane_to(&mut r, 200.0);
    let (before, area) = (r.view.pane.offset(), rows(&r).area);
    r.wheel(area.x + 50.0, area.y + 20.0, -1.0);
    r.settle();
    assert!(r.view.pane.offset() == before && r.view.stats.rows.offset() > 0.0);
    // at its end the wheel goes on to the page
    r.view.stats.rows.jump(1e6);
    r.settle();
    let area = rows(&r).area;
    r.wheel(area.x + 50.0, area.y + 20.0, -1.0);
    r.settle();
    assert!(r.view.pane.offset() > before);
}

#[test]
fn nothing_is_drawn_while_nothing_moves() {
    let mut r = radar(600.0);
    r.settle();
    assert!(!r.animating());
    // a new day moves things for a while, then the window is idle again
    let day = Day::of(r.recent.as_ref().unwrap().answer.summary.days.keys().next().unwrap());
    r.click(Hit::Day(Some(day)));
    r.frame();
    assert!(r.animating());
    r.settle();
    assert!(!r.animating());
    r.click(Hit::Fold(Table::Ships));
    r.frame();
    assert!(r.animating());
    r.settle();
    assert!(!r.animating() && r.view.stats.open[1]);
}

#[test]
fn the_backup_rows_word_what_the_server_said() {
    use serde_json::json;
    let note = |import: bool, answer: serde_json::Value| backup_note(import, Some(answer));
    assert_eq!(note(false, json!({ "battles": 115, "files": 120, "bytes": 40_055_603 })), "导出了 115 局 · 38.2 MB");
    assert_eq!(note(false, json!({ "battles": 44, "files": 2, "bytes": 3_696 })), "导出了 44 局 · 4 KB");
    assert_eq!(note(true, json!({ "battles": 37, "other": true })), "导入了 37 局");
    assert_eq!(note(true, json!({ "battles": 0, "other": true })), "对局都已有，补上了其余记录");
    assert_eq!(note(true, json!({ "battles": 0, "other": false })), "没有新东西，什么都没动");
    assert_eq!(note(true, json!({ "error": "不是海猴通鉴的备份" })), "没导入成：不是海猴通鉴的备份");
    assert_eq!(backup_note(false, None), "没导出成：后台没有回应");
    // what the thread brings back lands on its row; a click in the tests opens no dialog and asks nothing
    let mut r = radar(1000.0);
    r.go(Tab::Settings);
    r.settle();
    r.press(Hit::ImportData);
    assert!(!r.backing.load(Ordering::Acquire) && r.backup[1].is_empty());
    r.backup[1] = "导入了 37 局".into();
    assert_eq!(r.lists().backup, ["", "导入了 37 局"]);
}
/// A release newer than this program, as a look for one brings it.
fn release() -> Release {
    serde_json::from_value(serde_json::json!({"version": "9.9.9", "exe": "radar-app.exe", "size": 8_000_000, "sha256": "", "notes": ["修了一个问题"], "sig": ""})).unwrap()
}

#[test]
fn a_newer_release_asks_once_and_never_over_a_battle() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 1600.0);
    let hear = |r: &mut Radar, news: News| {
        tell.send(news).ok().unwrap();
        r.woken();
        r.frame();
    };
    // found while a battle is on: 设置 has it, its window waits
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };
    hear(&mut r, News::Checked(Ok(Some((vec![1], release())))));
    assert_eq!((r.view.update, r.owed, r.at(Hit::UpdateNow)), (Update::Found, true, None));
    // nor does it open in the small window, where it has no room
    (r.live.ended, r.saved.mini) = (true, true);
    r.frame();
    assert_eq!(r.view.update, Update::Found);
    r.saved.mini = false;
    r.frame();
    r.frame();
    assert!(r.view.update == Update::Asking && r.at(Hit::UpdateNow).is_some());
    assert!(r.at(Hit::Tab(Tab::Settings)).is_none(), "nothing under the window answers");
    // 以后再说: not again while the program runs, but 设置 still opens it
    r.press(Hit::UpdateLater);
    assert_eq!((r.view.update, r.owed, r.at(Hit::UpdateNow)), (Update::Found, false, None));
    // 有新版 in the tab bar opens it from any page, over a battle too
    assert_eq!(r.view.tab, Tab::Focus);
    r.press(Hit::Check);
    assert_eq!(r.view.update, Update::Asking);
    r.press(Hit::UpdateLater);
    r.press(Hit::Tab(Tab::Settings));
    r.press(Hit::Check);
    assert_eq!(r.view.update, Update::Asking);
    // the download shows as it comes; one that fails says why and leaves the offer in 设置
    hear(&mut r, News::Loaded(4_000_000));
    assert!(r.view.update == Update::Loading(4_000_000) && r.hits.borrow().is_empty());
    hear(&mut r, News::Taken(Err(update::BROKEN)));
    assert_eq!(r.view.update, Update::Broken(update::BROKEN));
    r.press(Hit::UpdateLater);
    assert_eq!((r.view.update, r.release.as_ref().map(|f| f.0.clone())), (Update::Found, Some(vec![1])));
    // a look that fails, and one that finds nothing newer
    hear(&mut r, News::Checked(Err(update::DOWN)));
    assert_eq!(r.view.update, Update::Failed(update::DOWN));
    hear(&mut r, News::Checked(Ok(None)));
    assert_eq!(r.view.update, Update::Latest);
    r.press(Hit::Tab(Tab::Focus));
    assert!(r.at(Hit::Check).is_none(), "no 有新版 once nothing is newer");
    r.press(Hit::Tab(Tab::Settings));
    // 自动更新 is on until unticked, and kept
    assert!(r.saved.prefs.update);
    r.press(Hit::Toggle(Toggle::Update));
    assert!(!r.saved.prefs.update && !r.view.prefs.update);
}

/// 近7天 is asked for when a live row is opened, once a battle, and the answer outlives the server's next lineups.
#[test]
fn seven_day_stats_are_asked_for_when_a_row_is_opened() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    let mut b = crate::view::tests::fixture();
    b.enemies.players[0].account_id = Some("2001".into());
    r.live = Model { battle: Some(b.clone()), ..Default::default() };
    let first = |r: &Radar| r.live.battle.as_ref().unwrap().enemies.players[0].clone();
    r.click(Hit::Player(true, 0));
    assert!(r.asking.contains("2001") && first(&r).waits("seven") && first(&r).recent.is_none());
    r.click(Hit::Player(true, 0)); // closed and opened again: still on its way, not asked twice
    r.click(Hit::Player(true, 0));
    assert_eq!(r.asking.len(), 1);
    let recent = crate::battle::Recent { battles: 12.0, win_rate: 58.3, avg_damage: 61_000.0 };
    tell.send(News::Seven("2001".into(), Some(Some(recent)))).unwrap();
    r.woken();
    assert!(r.asking.is_empty() && !first(&r).waits("seven") && first(&r).recent.as_ref().unwrap().battles == 12.0);
    tell.send(News::Update(b.clone())).unwrap(); // the server's rows come without it
    r.woken();
    assert_eq!(first(&r).recent.unwrap().battles, 12.0);
    // a failed ask keeps nothing; the next battle asks again
    tell.send(News::Seven("2002".into(), None)).unwrap();
    tell.send(News::Battle(b, Vec::new())).unwrap();
    r.woken();
    assert!(r.sevens.is_empty() && first(&r).recent.is_none());
    // 近7天 off: nothing is asked
    r.view.prefs.yuyuko = false;
    r.click(Hit::Player(true, 0));
    assert!(r.asking.is_empty());
}

/// 玩家备注: a chip of the opened player ticks and unticks its tag, and what the box sends back is kept, by account.
#[test]
fn a_note_is_kept_on_the_opened_player() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    let mut b = crate::view::tests::fixture();
    b.enemies.players[0].account_id = Some("2001".into());
    r.live = Model { battle: Some(b), ..Default::default() };
    r.click(Hit::NoteTag(0)); // nobody opened: nothing
    assert!(r.notes.people.is_empty());
    r.click(Hit::Player(true, 0));
    r.click(Hit::NoteTag(1));
    assert_eq!(r.notes.get("2001").unwrap().tags, [radar_core::notes::QUICK[1]]);
    // the place a line is written in comes from the battle on show
    let (_, _, place) = r.noted().unwrap();
    assert_eq!((place.map.as_str(), place.ship.as_str()), (r.live.battle.as_ref().unwrap().map.as_str(), r.live.battle.as_ref().unwrap().enemies.players[0].ship.id.as_str()));
    tell.send(News::Noted("2001".into(), "x".into(), Typed::Add(place.clone()), "会报点".into())).unwrap();
    tell.send(News::Noted("2001".into(), "x".into(), Typed::Add(place), "又遇到了".into())).unwrap();
    tell.send(News::Noted("2001".into(), "x".into(), Typed::Tag, "打野王".into())).unwrap();
    tell.send(News::Noted("2001".into(), "x".into(), Typed::Edit(1), "很会报点".into())).unwrap();
    r.woken();
    let n = r.notes.get("2001").unwrap();
    assert_eq!(n.lines.iter().map(|l| l.text.as_str()).collect::<Vec<_>>(), ["又遇到了", "很会报点"]);
    assert_eq!((n.tags.len(), r.notes.custom.as_slice()), (2, &["打野王".to_string()][..]));
    r.click(Hit::NoteDel(0));
    r.click(Hit::NoteTag(1));
    assert_eq!(r.notes.get("2001").map(|n| (n.tags.clone(), n.lines.len())), Some((vec!["打野王".to_string()], 1)));
    // 小本本's page: whom it opens is the one noted, the battle's player or not
    r.click(Hit::Tab(Tab::Notebook));
    assert!(r.noted().is_none());
    r.click(Hit::Book(0, 2001));
    // by the name he had when last noted: the battle's, which the clicks there passed
    let name = r.live.battle.as_ref().unwrap().enemies.players[0].name.clone();
    assert_eq!(r.noted().map(|n| (n.0, n.1)), Some(("2001".into(), name)));
    r.click(Hit::NoteDel(0));
    r.click(Hit::NoteTag(QUICK_LEN));
    assert!(r.notes.people.is_empty(), "the last tag and line gone: he is out of 小本本");
}

const QUICK_LEN: usize = radar_core::notes::QUICK.len();

/// 导入好友分组: the groups the mod wrote go on as tags, and the page says how many.
#[test]
fn the_games_groups_are_put_on() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    let g = |tag: &str, ids: &[&str]| radar_core::notes::Group { tag: tag.into(), people: ids.iter().map(|i| (i.to_string(), format!("p{i}"))).collect() };
    // read from the game: listed, nothing put on until picked (user, 2026-12-17: "拉的时候没有让我选分组再导入")
    r.found(vec![g("好友", &["1", "2"]), g("黑名单", &["3"]), g("DAlao", &["1"])]);
    assert!(r.notes.people.is_empty() && r.found.len() == 3);
    r.click(Hit::Take);
    assert!(r.notes.people.is_empty(), "nothing picked");
    r.click(Hit::Group(1));
    r.click(Hit::Group(2));
    r.click(Hit::Group(0));
    r.click(Hit::Group(0));
    r.click(Hit::Take);
    assert_eq!(r.notes.people.len(), 2);
    assert_eq!(r.contacts, "新贴了 2 人 · 黑名单 1 · DAlao 1");
    assert!(r.found.is_empty() && r.view.pick == 0);
    // the window asking before the mod goes in: 不装 closes it and says so
    r.view.mod_ask = Some(crate::view::Ask::Notes);
    r.click(Hit::ModNo);
    assert!(r.view.mod_ask.is_none() && r.contacts == "没装 mod，没导入");
}

#[test]
fn an_account_is_counted_once_and_only_with_the_switch_on() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    let mut b = crate::view::tests::fixture();
    b.allies.players.iter_mut().find(|p| p.is_self).unwrap().account_id = Some("2007854337".into());
    r.live = Model { battle: Some(b), ..Default::default() };
    // not before the window about the author's server is answered
    r.woken();
    assert!(r.counting.is_empty());
    r.view.prefs.share_asked = true;
    r.woken();
    assert_eq!(r.counting, ["2007854337"]);
    // no line took it: not kept, and not asked again before the next start
    tell.send(News::Counted("2007854337".into(), false)).unwrap();
    r.woken();
    assert!(r.saved.counted.is_empty() && r.counting.len() == 1);
    // the next start asks again; a line takes it, and it is kept for good
    r.counting.clear();
    r.woken();
    tell.send(News::Counted("2007854337".into(), true)).unwrap();
    r.woken();
    assert_eq!(r.saved.counted, ["2007854337"]);
    r.counting.clear();
    r.woken();
    assert!(r.counting.is_empty());
    // 匿名统计 off: nothing is asked
    r.saved.counted.clear();
    r.view.size = (840.0, 1600.0);
    r.frame();
    r.press(Hit::Tab(Tab::Settings));
    r.press(Hit::Toggle(Toggle::Stats));
    assert!(!r.view.prefs.stats);
    r.woken();
    assert!(r.counting.is_empty());
}

#[test]
fn a_window_kept_from_before_the_centre_line_roster_is_widened_once() {
    let read = |text: &str| serde_json::from_str::<Saved>(text).unwrap().upgraded();
    // a file from before 2026-12-16: brought up to the new width
    let old = read(r#"{"width": 840.0}"#);
    assert_eq!((old.width, old.wide), (SIZE.0, true));
    // narrowed again after that: it stays
    let after = read(&serde_json::to_string(&Saved { width: 900.0, ..old }).unwrap());
    assert_eq!(after.width, 900.0);
    // wider already: untouched
    assert_eq!(read(r#"{"width": 1300.0}"#).width, 1300.0);
}

#[test]
fn the_personal_correction_is_ticked_once_for_a_file_from_before() {
    let read = |text: &str| serde_json::from_str::<Saved>(text).unwrap().upgraded();
    // saved unticked before it was on by default: ticked
    let old = read(r#"{"prefs": {"personal": false}}"#);
    assert!(old.prefs.personal && old.personal_on);
    // unticked again after that: it stays
    let mut off = old;
    off.prefs.personal = false;
    assert!(!read(&serde_json::to_string(&off).unwrap()).prefs.personal);
    // a first start: on
    assert!(Saved::default().upgraded().prefs.personal);
}

#[test]
fn clicking_account_switch_cycles_accounts_and_resets_stats_day() {
    let mut r = radar(900.0);
    let got = r.recent.as_mut().unwrap();
    got.answer.accounts = vec![
        recent::Account { id: 2_031_646_775, region: "ASIA".into(), name: "gabale".into() },
        recent::Account { id: 676_290_577, region: "EU".into(), name: "gabaleuro".into() },
    ];
    got.answer.account = Some(2_031_646_775);
    let day = Day::of(got.answer.summary.days.keys().next().unwrap());
    r.view.stats.day = Some(day);
    r.view.stats.shown = Some(day);
    r.frame();
    assert_eq!(r.lists().account.map(|a| a.id), Some(2_031_646_775));
    r.press(Hit::Account);
    assert_eq!(r.account, Some(676_290_577));
    assert_eq!(r.chosen_account.load(Ordering::Relaxed), 676_290_577);
    assert_eq!((r.view.stats.day, r.view.stats.shown), (None, None));
    assert_eq!(r.lists().account.map(|a| a.id), Some(676_290_577));
    r.press(Hit::Account);
    assert_eq!(r.account, Some(2_031_646_775));
}

#[test]
fn the_first_start_ends_on_settings_once_the_window_is_answered() {
    let mut r = radar(1060.0);
    r.view.share_ask = true;
    r.frame();
    r.press(Hit::Shared);
    assert!(r.view.prefs.share_asked && !r.view.share_ask);
    assert_eq!(r.view.tab, Tab::Settings);
}

#[test]
fn notebook_sections_fold_and_both_deletes_confirm_before_changing() {
    use crate::view::Ask;
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 1500.0);
    r.notes.toggle("1", "Alpha", "黑名单", 10);
    r.notes.toggle("2", "Bravo", "黑名单", 20);
    r.notes.toggle("2", "Bravo", "大佬", 20);
    r.notes.add("3", "Charlie", "keeps me", &Place::default(), 30);
    r.notes.toggle("3", "Charlie", "黑名单", 30);
    r.go(Tab::Notebook);
    r.settle();

    // sections start folded; BookFold toggles open/closed and resets when leaving the tab
    let black_idx = crate::view::notebook_sections(&r.notes).iter().position(|k| k.as_deref() == Some("黑名单")).unwrap();
    assert!(r.book_open.is_empty());
    assert!(r.at(Hit::BookDropTag(black_idx)).is_none());
    r.press(Hit::BookFold(black_idx));
    assert!(r.book_open.contains(&Some("黑名单".to_string())));
    assert!(r.at(Hit::Book(black_idx + 1, 1)).is_some());
    assert!(r.at(Hit::BookDropTag(black_idx)).is_some());
    r.press(Hit::BookFold(black_idx));
    assert!(r.book_open.is_empty());
    assert!(r.at(Hit::Book(black_idx + 1, 1)).is_none());

    r.press(Hit::BookFold(black_idx));
    r.press(Hit::Tab(Tab::Focus));
    assert!(r.book_open.is_empty());
    r.press(Hit::Tab(Tab::Notebook));
    assert!(r.book_open.is_empty());

    // deleting a group asks first; 取消 changes nothing; 删除 drops the tag
    r.press(Hit::BookFold(black_idx));
    r.press(Hit::BookDropTag(black_idx));
    assert_eq!((r.view.mod_ask, r.drop_tag.as_deref()), (Some(Ask::DropTag), Some("黑名单")));
    r.press(Hit::ModNo);
    assert!(r.view.mod_ask.is_none() && r.drop_tag.is_none() && r.notes.get("1").is_some() && r.notes.get("2").unwrap().tags.contains(&"黑名单".to_string()));

    r.press(Hit::BookDropTag(black_idx));
    r.press(Hit::ModYes);
    assert!(r.view.mod_ask.is_none());
    assert!(r.notes.get("1").is_none());
    assert_eq!(r.notes.get("2").unwrap().tags, ["大佬"]);
    assert!(r.notes.get("3").unwrap().tags.is_empty() && r.notes.get("3").unwrap().lines.len() == 1);

    // deleting a person from his opened panel asks first; 取消 keeps him; 删除 removes him
    r.press(Hit::Book(0, 2));
    assert_eq!(r.book, Some((BookSec::Recent, 2)));
    r.press(Hit::BookDropPerson);
    assert_eq!(r.view.mod_ask, Some(Ask::DropPerson(2)));
    r.press(Hit::ModNo);
    assert!(r.view.mod_ask.is_none() && r.notes.get("2").is_some());

    r.press(Hit::BookDropPerson);
    r.press(Hit::ModYes);
    assert!(r.view.mod_ask.is_none() && r.book.is_none() && r.notes.get("2").is_none());
    assert!(r.notes.get("3").is_some());
}

#[test]
fn review_note_tag_shift_corrupts_book_open_and_open_panel() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 1500.0);
    r.notes.toggle("1", "Alpha", "海猴", 10);
    r.notes.toggle("2", "Bravo", "黑名单", 20);
    r.go(Tab::Notebook);
    r.settle();

    // Initially sections are [Some("海猴"), Some("黑名单")] (indices 0 and 1).
    r.press(Hit::BookFold(1));
    r.press(Hit::Book(2, 2));
    // Ticking QUICK[0] ("大佬") inserts a new section at index 0, shifting "海猴"->1 and "黑名单"->2.
    r.press(Hit::NoteTag(0));

    let secs = crate::view::notebook_sections(&r.notes);
    let black_idx = secs.iter().position(|k| k.as_deref() == Some("黑名单")).unwrap();
    let monkey_idx = secs.iter().position(|k| k.as_deref() == Some("海猴")).unwrap();
    assert!(
        r.book_open.contains(&Some("黑名单".to_string()))
            && !r.book_open.contains(&Some("海猴".to_string()))
            && r.book == Some((BookSec::Tag("黑名单".into()), 2))
            && r.at(Hit::Book(black_idx + 1, 2)).is_some()
            && r.at(Hit::NoteAdd).is_some()
            && r.at(Hit::Book(monkey_idx + 1, 1)).is_none(),
        "toggling a tag shifted section indices without preserving open section or view.book: \
         secs={secs:?}, book_open={:?}, book={:?}",
        r.book_open,
        r.book
    );
}

#[test]
fn review_contacts_import_shifts_open_notebook_section() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 1500.0);
    r.notes.add("1", "Alpha", "note only", &Place::default(), 10);
    r.go(Tab::Notebook);
    r.settle();

    // Only 未贴标签 exists at index 0; unfold it.
    r.press(Hit::BookFold(0));
    r.found = vec![radar_core::notes::Group { tag: "好友".into(), people: vec![("2".into(), "Bob".into())] }];
    r.settle();
    r.press(Hit::Group(0));
    r.press(Hit::Take);

    // After importing "好友", sections are [Some("好友"), None] (indices 0 and 1).
    assert!(
        r.book_open.contains(&None)
            && !r.book_open.contains(&Some("好友".to_string()))
            && r.at(Hit::Book(2, 1)).is_some()
            && r.at(Hit::Book(1, 2)).is_none(),
        "importing contacts shifted section indices without preserving open section: \
         secs={:?}, book_open={:?} (expected only 未贴标签 open)",
        crate::view::notebook_sections(&r.notes),
        r.book_open
    );
}

#[test]
fn review_long_tag_delete_truncates_and_hits_wrong_tag() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 1500.0);
    let short = "a".repeat(64);
    let long = format!("{short}_extra");
    r.notes.toggle("1", "Alpha", &short, 10);
    r.notes.toggle("3", "Charlie", &short, 15);
    r.notes.toggle("2", "Bravo", &long, 20);
    r.go(Tab::Notebook);
    r.settle();

    let long_idx = crate::view::notebook_sections(&r.notes).iter().position(|k| k.as_deref() == Some(long.as_str())).unwrap();
    r.press(Hit::BookFold(long_idx));
    r.press(Hit::BookDropTag(long_idx));
    let scene = r.scene();
    let ask_texts: String = scene
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            kit::scene::Kind::Text { text, .. } | kit::scene::Kind::Styled { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        ask_texts.contains(&format!("1 人会去掉「{long}」标签")),
        "confirm window should count only the full >64-byte tag (1 人), got: {ask_texts}"
    );
    r.press(Hit::ModYes);

    assert!(
        r.notes.get("2").is_none()
            && r.notes.get("1").is_some_and(|n| n.tags == vec![short.clone()])
            && r.notes.get("3").is_some_and(|n| n.tags == vec![short.clone()]),
        "Key<64> truncated the >64-byte tag and deleted the wrong 64-byte prefix tag instead: \
         person1={:?}, person2={:?}, person3={:?}",
        r.notes.get("1"),
        r.notes.get("2"),
        r.notes.get("3")
    );
}

#[test]
fn review_notebook_section_beyond_128_cannot_be_opened() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 9000.0);
    for i in 0..128 {
        r.notes.make(&format!("{}", i + 1), &format!("P{i}"), &format!("t{i:03}"), (i + 1) as u64);
    }
    r.notes.add("9999", "Untagged", "memo", &Place::default(), 200);
    r.go(Tab::Notebook);
    r.settle();

    let secs = crate::view::notebook_sections(&r.notes);
    assert_eq!(secs.len(), 129);
    assert_eq!(secs[128], None);
    r.press(Hit::BookFold(128));

    assert!(
        r.at(Hit::Book(129, 9999)).is_some(),
        "section 128 (未贴标签) could not be unfolded (book_open={:?})",
        r.book_open
    );
}

#[test]
fn review2_roster_note_mutation_collapses_note_all() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 1500.0);
    let mut b = crate::view::tests::fixture();
    b.enemies.players[0].account_id = Some("2001".into());
    r.live = Model { battle: Some(b), ..Default::default() };
    for i in 1..=7 {
        r.notes.add("2001", "Target", &format!("line {i}"), &Place::default(), i);
    }
    r.go(Tab::Roster);
    r.settle();
    r.press(Hit::Player(true, 0));
    r.press(Hit::NoteAll);
    assert!(r.view.note_all && r.at(Hit::NoteDel(6)).is_some(), "precondition: all 7 lines expanded on Roster");

    // Toggling a tag on Roster calls self.note() -> self.prune_book(), which resets view.note_all because self.book is None.
    r.press(Hit::NoteTag(0));
    assert!(
        r.view.note_all && r.at(Hit::NoteDel(6)).is_some(),
        "toggling a tag in Roster's notebook panel collapsed 展开全部 back to 5 lines because \
         prune_book resets view.note_all whenever self.book is None (note_all={}, has_line6={})",
        r.view.note_all,
        r.at(Hit::NoteDel(6)).is_some()
    );
}

#[test]
fn review2_tab_transition_leaves_mod_ask_open_with_empty_drop_tag() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 1500.0);
    r.notes.toggle("1", "Alpha", "黑名单", 10);
    r.go(Tab::Notebook);
    r.settle();
    r.press(Hit::BookFold(0));

    // Click Stats to start the 160ms leave transition, then click 删掉这组 before arrive fires.
    let tab = r.at(Hit::Tab(Tab::Stats)).expect("Stats tab hit");
    r.pointer(Pointer::Down, tab.x + tab.w / 2.0, tab.y + tab.h / 2.0);
    r.pointer(Pointer::Up, tab.x + tab.w / 2.0, tab.y + tab.h / 2.0);
    r.frame();

    let drop = r.at(Hit::BookDropTag(0)).expect("BookDropTag hit during leave fade");
    r.pointer(Pointer::Down, drop.x + drop.w / 2.0, drop.y + drop.h / 2.0);
    r.pointer(Pointer::Up, drop.x + drop.w / 2.0, drop.y + drop.h / 2.0);
    assert_eq!((r.view.mod_ask, r.drop_tag.as_deref()), (Some(Ask::DropTag), Some("黑名单")));

    // Let leave finish -> arrive(Go::Tab(Tab::Stats)) -> go(Tab::Stats).
    r.settle();
    let scene = r.scene();
    let modal_texts: Vec<&str> = scene
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            kit::scene::Kind::Text { text, .. } | kit::scene::Kind::Styled { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(
        r.view.mod_ask.is_none(),
        "Radar::go cleared drop_tag ({:?}) without clearing view.mod_ask ({:?}), leaving a broken \
         empty-tag delete modal open on {:?}: texts={:?}",
        r.drop_tag,
        r.view.mod_ask,
        r.view.tab,
        modal_texts
    );
}

#[test]
fn prune_book_resets_note_all_when_notebook_person_pruned() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 1500.0);
    for i in 1..=7 {
        r.notes.add("2001", "Target", &format!("line {i}"), &Place::default(), i);
    }
    r.notes.toggle("2001", "Target", "大佬", 10);
    r.go(Tab::Notebook);
    r.settle();

    let idx = crate::view::notebook_sections(&r.notes).iter().position(|k| k.as_deref() == Some("大佬")).unwrap();
    r.press(Hit::BookFold(idx));
    r.press(Hit::Book(idx + 1, 2001));
    r.press(Hit::NoteAll);
    assert!(r.view.note_all && r.book == Some((BookSec::Tag("大佬".into()), 2001)));

    // Unticking 大佬 moves 2001 out of that tag section, so prune_book closes both self.book and view.note_all.
    r.press(Hit::NoteTag(0));
    assert!(r.book.is_none() && !r.view.note_all);
}

#[test]
fn tab_transition_closes_drop_person_and_keeps_mod_asks() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 1500.0);
    r.notes.toggle("1", "Alpha", "黑名单", 10);
    r.go(Tab::Notebook);
    r.settle();
    r.press(Hit::Book(0, 1));
    r.press(Hit::BookDropPerson);
    assert_eq!(r.view.mod_ask, Some(Ask::DropPerson(1)));

    r.go(Tab::Stats);
    assert!(r.view.mod_ask.is_none());

    r.ask_mod(Ask::Notes);
    r.go(Tab::Settings);
    assert_eq!(r.view.mod_ask, Some(Ask::Notes));

    r.ask_mod(Ask::Streamer);
    r.go(Tab::Focus);
    assert_eq!(r.view.mod_ask, Some(Ask::Streamer));
}

