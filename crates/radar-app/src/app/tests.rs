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

/// The row in use, picked by itself, clicked again: the server is started when it is not running (2026-12-18: the
/// click did nothing, the player had to close the radar and open it again), left alone when it is.
#[test]
fn a_click_on_the_install_in_use_wakes_a_stopped_server() {
    let mut r = radar(1600.0);
    r.games = vec![Found { path: r"D:\wgc".into(), source: Source::GameCenter, played: None }, Found { path: r"D:\steam".into(), source: Source::Steam, played: None }];
    r.own = true;
    assert_eq!((r.chosen(), r.in_use()), (None, Some(0)));
    assert!(r.serves_on_pick(0, false) && !r.serves_on_pick(0, true));
    assert!(r.serves_on_pick(1, true));
    r.saved.game = Some(r"D:\wgc".into());
    assert!(r.serves_on_pick(0, false) && !r.serves_on_pick(0, true));
    // a window given a server of somebody else's starts none
    r.own = false;
    assert!(!r.serves_on_pick(0, false) && !r.serves_on_pick(1, false));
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
    // the download shows as it comes; one that fails says why and stays failed after 知道了
    hear(&mut r, News::Loaded(4_000_000));
    assert!(r.view.update == Update::Loading(4_000_000) && r.hits.borrow().is_empty());
    hear(&mut r, News::Taken(Err(update::BROKEN)));
    assert_eq!(r.view.update, Update::Broken(update::BROKEN));
    r.press(Hit::UpdateLater);
    assert_eq!((r.view.update, r.release.as_ref().map(|f| f.0.clone())), (Update::Failed(update::BROKEN), Some(vec![1])));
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

/// The server's word that a release is out starts a look for it: only a newer one, once per version told, with
#[test]
fn the_servers_hint_looks_for_a_newer_release_once() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.prefs.update = true;
    // not newer than this program, or not a version: nothing to look for
    assert!(!r.hint_wanted(update::running()) && !r.hint_wanted("0.0.1") && !r.hint_wanted("nonsense"));
    assert!(r.hint_wanted("999.0.0"));
    // looked for once: then only a higher one, so a server telling one and another in turn sets nothing going again
    // (Codex review); and not twice within HINT_GAP
    let base = std::time::Instant::now();
    (r.hinted, r.hint_at) = (Some("999.0.1".into()), Some(base));
    assert!(!r.hint_wanted_at("999.0.1", base + std::time::Duration::from_secs(1)));
    assert!(!r.hint_wanted_at("999.0.0", base + std::time::Duration::from_secs(1)));
    assert!(!r.hint_wanted_at("999.0.2", base + std::time::Duration::from_secs(1)));
    assert!(!r.hint_wanted_at("999.0.0", base + HINT_GAP));
    assert!(r.hint_wanted_at("999.0.2", base + HINT_GAP));
    // already found (and put off): not again; a later one is
    (r.hinted, r.hint_at, r.release, r.view.update) = (None, None, Some((vec![0], release())), Update::Found);
    assert!(!r.hint_wanted("9.9.9") && r.hint_wanted("10.0.0"));
    // while a look, the window or a download is on, or with 自动更新 off: no
    // nor over a failed update's window (Gemini review)
    for busy in [
        Update::Checking,
        Update::Asking,
        Update::Loading(1),
        Update::Waiting(true),
        Update::Waiting(false),
        Update::Broken("x"),
        Update::Broken(update::STUCK),
        Update::Failed(update::STUCK),
    ] {
        r.view.update = busy;
        assert!(!r.hint_wanted("10.0.0"), "hint_wanted must be false for {busy:?}");
    }
    r.view.update = Update::Latest;
    r.view.prefs.update = false;
    assert!(!r.hint_wanted("10.0.0"));
}

#[test]
fn news_hint_drives_check_keeps_failed_state_and_clears_owed_on_manual_ask() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.prefs.update = true;
    r.check_hook = true;

    // 1. Live News::Hint through woken() sets hinted, hint_at, hint_from, Update::Checking, and invokes check().
    tell.send(News::Hint("999.0.1".into())).unwrap();
    r.woken();
    assert_eq!(r.checks, 1);
    assert_eq!(r.view.update, Update::Checking);
    assert_eq!(r.hinted.as_deref(), Some("999.0.1"));
    let first_at = r.hint_at.expect("News::Hint must stamp monotonic hint_at");
    assert_eq!(r.hint_from, Some(Update::Idle));

    tell.send(News::Checked(Ok(None))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Idle);
    assert_eq!(r.hint_from, None);

    // 2. Advancing r.now via tick() (minimize/restore jump) must NOT bypass monotonic HINT_GAP.
    r.tick(1000.0, SIZE, 1.0);
    tell.send(News::Hint("999.0.2".into())).unwrap();
    r.woken();
    assert_eq!(r.checks, 1, "monotonic HINT_GAP must still suppress second hint");
    assert_eq!(r.view.update, Update::Idle);
    assert!(!r.hint_wanted_at("999.0.2", first_at + HINT_GAP - std::time::Duration::from_millis(1)));
    assert!(r.hint_wanted_at("999.0.2", first_at + HINT_GAP));

    // 3. Dismissed Broken -> Failed(why): a hint returning the same stale already-failed release keeps Update::Failed(why) and !owed (4.1).
    r.hint_at = None;
    r.release = Some((vec![0], release()));
    r.owed = false;
    r.view.update = Update::Broken("boom");
    r.frame();
    r.press(Hit::UpdateLater);
    assert_eq!(r.view.update, Update::Failed("boom"));

    tell.send(News::Hint("999.0.2".into())).unwrap();
    r.woken();
    assert_eq!(r.checks, 2);
    assert_eq!(r.view.update, Update::Checking);
    assert_eq!(r.hint_from, Some(Update::Failed("boom")));

    tell.send(News::Checked(Ok(Some((vec![1], release()))))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Failed("boom"), "stale release from hint must not erase Failed state");
    assert!(!r.owed);

    // A genuinely newer release found by a later hint updates to Found and sets owed.
    r.hint_at = None;
    let later: Release = serde_json::from_value(serde_json::json!({"version": "9.9.10", "exe": "radar-app.exe", "size": 1, "sha256": "", "notes": [], "sig": ""})).unwrap();
    tell.send(News::Hint("999.0.3".into())).unwrap();
    r.woken();
    assert_eq!(r.checks, 3);
    tell.send(News::Checked(Ok(Some((vec![1], later))))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Found);
    assert!(r.owed);

    // 4. Mid-battle manual ask_update (Hit::Check -> Hit::UpdateLater) clears self.owed so post-battle frame() never re-pops (4.2).
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };
    r.frame();
    r.press(Hit::Check);
    assert_eq!(r.view.update, Update::Asking);
    assert!(!r.owed, "manual ask_update must clear self.owed");
    r.press(Hit::UpdateLater);
    assert_eq!(r.view.update, Update::Found);
    assert!(!r.owed);
    r.live.battle = None;
    r.frame();
    assert_eq!(r.view.update, Update::Found, "must not auto-open after battle once manually opened");

    // Subsequent hint returning same 9.9.10 keeps !owed and Found.
    r.hint_at = None;
    let later_again: Release = serde_json::from_value(serde_json::json!({"version": "9.9.10", "exe": "radar-app.exe", "size": 1, "sha256": "", "notes": [], "sig": ""})).unwrap();
    tell.send(News::Hint("999.0.4".into())).unwrap();
    r.woken();
    tell.send(News::Checked(Ok(Some((vec![1], later_again))))).unwrap();
    r.woken();
    assert!(!r.owed);
    assert_eq!(r.view.update, Update::Found);
}

/// 稍后 holds against a look the server's word started that finds the same release again; a look the user starts, or
/// one that finds a later release, offers it as before (Codex review).
#[test]
fn a_look_the_server_started_does_not_undo_later() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    // a battle on: the window stays shut, so what is owed can be read
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };
    let hear = |r: &mut Radar, news: News, by_hint: bool| {
        (r.release, r.owed, r.view.update, r.hint_from) = (Some((vec![0], release())), false, Update::Found, by_hint.then_some(Update::Found));
        tell.send(news).ok().unwrap();
        r.woken();
        r.frame();
        r.owed
    };
    let later: Release = serde_json::from_value(serde_json::json!({"version": "9.9.10", "exe": "radar-app.exe", "size": 1, "sha256": "", "notes": [], "sig": ""})).unwrap();
    assert!(!hear(&mut r, News::Checked(Ok(Some((vec![1], release())))), true));
    assert!(hear(&mut r, News::Checked(Ok(Some((vec![1], release())))), false));
    assert!(hear(&mut r, News::Checked(Ok(Some((vec![1], later)))), true));
    // a look the server's word started that fails or finds nothing keeps the release found and 有新版 (Gemini review);
    // one the user started reports what it got
    for news in [News::Checked(Err("x")), News::Checked(Ok(None))] {
        hear(&mut r, news, true);
        assert!(r.view.update == Update::Found && r.release.is_some() && r.hint_from.is_none());
    }
    hear(&mut r, News::Checked(Err("x")), false);
    assert_eq!(r.view.update, Update::Failed("x"));
    hear(&mut r, News::Checked(Ok(None)), false);
    assert_eq!(r.view.update, Update::Latest);
}

#[test]
fn checked_older_release_does_not_downgrade_verified_newer_release() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };

    let rel = |v: &str| -> Release {
        serde_json::from_value(serde_json::json!({"version": v, "exe": "radar-app.exe", "size": 1, "sha256": "", "notes": [], "sig": ""})).unwrap()
    };

    // 1. Hint check returning older 9.9.9 while verified 9.9.10 is owed keeps 9.9.10, owed=true, Update::Found.
    r.release = Some((vec![0], rel("9.9.10")));
    r.owed = true;
    r.view.update = Update::Checking;
    r.hint_from = Some(Update::Found);
    tell.send(News::Checked(Ok(Some((vec![1], rel("9.9.9")))))).unwrap();
    r.woken();
    assert_eq!(r.release.as_ref().map(|(l, r)| (l.clone(), r.version.clone())), Some((vec![0], "9.9.10".into())));
    assert!(r.owed);
    assert_eq!(r.view.update, Update::Found);
    assert_eq!(r.hint_from, None);

    // 2. Hint check returning older 9.9.9 while verified 9.9.10 was deferred keeps 9.9.10, !owed, Failed("boom").
    r.release = Some((vec![0], rel("9.9.10")));
    r.owed = false;
    r.view.update = Update::Checking;
    r.hint_from = Some(Update::Failed("boom"));
    tell.send(News::Checked(Ok(Some((vec![1], rel("9.9.9")))))).unwrap();
    r.woken();
    assert_eq!(r.release.as_ref().map(|(l, r)| (l.clone(), r.version.clone())), Some((vec![0], "9.9.10".into())));
    assert!(!r.owed);
    assert_eq!(r.view.update, Update::Failed("boom"));

    // 3. Manual check returning older 9.9.9 while 9.9.10 is already verified keeps 9.9.10 and offers it (owed=true, Found).
    r.release = Some((vec![0], rel("9.9.10")));
    r.owed = false;
    r.view.update = Update::Checking;
    r.hint_from = None;
    tell.send(News::Checked(Ok(Some((vec![1], rel("9.9.9")))))).unwrap();
    r.woken();
    assert_eq!(r.release.as_ref().map(|(l, r)| (l.clone(), r.version.clone())), Some((vec![0], "9.9.10".into())));
    assert!(r.owed);
    assert_eq!(r.view.update, Update::Found);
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
fn history_refresh_upgrade_keeps_both_consent_choices_and_the_selected_modes() {
    for consent in [true, false] {
        let ui = serde_json::json!({"seen":"0.1.13","prefs":{
            "share_asked":true,"relay":consent,"stats":false,"uploads":[true,false,false,true]
        }});
        let first = serde_json::from_value::<Saved>(ui).unwrap().upgraded();
        let next = serde_json::from_slice::<Saved>(&serde_json::to_vec(&first).unwrap()).unwrap().upgraded();
        for saved in [first, next] {
            assert!(saved.prefs.share_asked);
            assert_eq!(saved.prefs.relay, consent);
            assert_eq!(saved.prefs.uploads, [true, false, false, true]);
            assert!(!saved.prefs.stats);
        }
    }
    let old = serde_json::from_str::<Saved>(r#"{"prefs":{"relay":true}}"#).unwrap();
    for saved in [old, Saved::default()] {
        assert!(!saved.upgraded().prefs.share_asked);
    }
}

#[test]
fn clicking_mode_switch_shares_mode_across_pages_and_falls_back_on_account_switch() {
    let mut r = radar(1060.0);
    r.go(Tab::Stats);
    r.settle();
    assert_eq!(r.view.mode, recent::BattleMode::Pvp);

    // Click 排位 on 战绩; switching to 历史 keeps 排位 selected
    r.press(Hit::Mode(recent::BattleMode::Ranked));
    assert_eq!(r.view.mode, recent::BattleMode::Ranked);
    assert_eq!((r.view.stats.day, r.view.stats.shown), (None, None));
    r.go(Tab::History);
    r.settle();
    assert_eq!(r.view.mode, recent::BattleMode::Ranked);
    assert!(r.hits.borrow().iter().any(|h| matches!(h.1, Hit::Mode(recent::BattleMode::Clan))));

    // Click 军团战 on 历史; switching back to 战绩 keeps 军团战 selected
    r.press(Hit::Mode(recent::BattleMode::Clan));
    assert_eq!(r.view.mode, recent::BattleMode::Clan);
    r.go(Tab::Stats);
    r.settle();
    assert_eq!(r.view.mode, recent::BattleMode::Clan);

    // Mode is session-only: Saved serialization must not include it
    let saved_val: serde_json::Value = serde_json::from_str(&serde_json::to_string(&r.saved).unwrap()).unwrap();
    assert!(saved_val.get("mode").is_none() && saved_val["prefs"].get("mode").is_none(), "{saved_val}");

    // Account switch delivering an answer with only pvp battles falls back to Pvp
    let (tell, news) = channel();
    let mut r2 = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r2.view.size = (1060.0, 720.0);
    r2.view.mode = recent::BattleMode::Clan;
    let mut pvp_only = crate::view::tests::answer().answer;
    pvp_only.summaries.clear();
    pvp_only.battles.retain(|_, b| recent::BattleMode::from_key(&b.mode) == Some(recent::BattleMode::Pvp));
    tell.send(News::Recent(Some(pvp_only))).unwrap();
    r2.woken();
    assert_eq!(r2.view.mode, recent::BattleMode::Pvp);
}

#[test]
fn review_mt1_6_history_before_recent_does_not_hijack_default_random_mode() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 720.0);
    let mut rb = crate::view::tests::fixture();
    rb.mode = "ranked".into();
    rb.date_time = "11.12.2026 18:00:00".into();
    let ranked_only = vec![Past { id: "20261211_180000".into(), battle: rb, result: Some(crate::battle::Outcome::Win), duration: Some(600.0), account: None }];
    tell.send(News::History(ranked_only)).unwrap();
    r.woken();
    assert_eq!(r.view.mode, recent::BattleMode::Pvp, "News::History before /recent must keep default 随机");
    let full = crate::view::tests::answer().answer;
    tell.send(News::Recent(Some(full))).unwrap();
    r.woken();
    assert_eq!(r.view.mode, recent::BattleMode::Pvp, "first /recent with pvp battles must stay on 随机");
}

#[test]
fn review_mt1_7_account_click_with_two_account_history_falls_back_mode() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 720.0);
    let acc_a = recent::Account { id: 1001, region: "ASIA".into(), name: "alpha".into() };
    let acc_b = recent::Account { id: 2002, region: "EU".into(), name: "beta".into() };
    let mut ans_a = crate::view::tests::answer().answer;
    ans_a.accounts = vec![acc_a.clone(), acc_b.clone()];
    ans_a.account = Some(acc_a.id);
    let mut ans_b = ans_a.clone();
    ans_b.account = Some(acc_b.id);
    ans_b.summaries.clear();
    ans_b.battles.retain(|_, b| recent::BattleMode::from_key(&b.mode) == Some(recent::BattleMode::Pvp));
    let mut cb = crate::view::tests::fixture();
    cb.mode = "clan".into();
    cb.date_time = "11.12.2026 19:00:00".into();
    let mut pb = crate::view::tests::fixture();
    pb.mode = "pvp".into();
    pb.date_time = "12.12.2026 04:29:00".into();
    let hist = vec![
        Past { id: "20261211_190000".into(), account: Some(acc_a.id), battle: cb, result: Some(crate::battle::Outcome::Win), duration: Some(600.0) },
        Past { id: "20261212_042900".into(), account: Some(acc_b.id), battle: pb, result: Some(crate::battle::Outcome::Win), duration: Some(600.0) },
    ];
    tell.send(News::History(hist)).unwrap();
    tell.send(News::Recent(Some(ans_a))).unwrap();
    r.woken();
    r.go(Tab::History);
    r.settle();
    r.press(Hit::Mode(recent::BattleMode::Clan));
    assert_eq!(r.view.mode, recent::BattleMode::Clan);
    r.press(Hit::Account);
    assert_eq!(r.account, Some(acc_b.id));
    tell.send(News::Recent(Some(ans_b))).unwrap();
    r.woken();
    r.settle();
    assert_eq!(r.view.mode, recent::BattleMode::Pvp);
    assert!(!r.hits.borrow().iter().any(|h| matches!(h.1, Hit::Mode(_))));
    assert!(r.hits.borrow().iter().any(|h| h.1 == Hit::Open(Id::of("20261212_042900"))));
    assert!(!r.hits.borrow().iter().any(|h| h.1 == Hit::Open(Id::of("20261211_190000"))));
}

#[test]
fn review_mt2_3_clicking_fallback_selected_segment_on_stats_is_noop() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 900.0);
    let mut ans = crate::view::tests::answer().answer;
    // Remove clan from 7d summaries so it exists only in History (e.g. older than 7 days)
    ans.summaries.remove("clan");
    let day = Day::of(ans.summary.days.keys().next_back().unwrap());
    tell.send(News::Recent(Some(ans))).unwrap();
    r.woken();
    r.go(Tab::History);
    r.settle();
    r.press(Hit::Mode(recent::BattleMode::Clan));
    assert_eq!(r.view.mode, recent::BattleMode::Clan);
    r.go(Tab::Stats);
    r.settle();
    r.press(Hit::Day(Some(day)));
    assert_eq!(r.view.stats.day, Some(day));
    // Clicking the fallback-highlighted 随机 segment must not reset day/state or flip 历史's mode
    r.press(Hit::Mode(recent::BattleMode::Pvp));
    assert_eq!(r.view.stats.day, Some(day));
    assert_eq!(r.view.mode, recent::BattleMode::Clan);
    // Clicking the unselected 排位 segment still switches mode and resets day
    r.press(Hit::Mode(recent::BattleMode::Ranked));
    assert_eq!(r.view.mode, recent::BattleMode::Ranked);
    assert_eq!(r.view.stats.day, None);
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

#[test]
fn feedback_r1_5_click_send_and_cancel_while_editing_not_swallowed() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 900.0);
    r.view.prefs.share_asked = true;
    r.go(Tab::Help);
    r.settle();
    r.press(Hit::Feedback);
    assert!(r.feedback_open && r.feedback_draft.is_empty());

    // Live typing updates draft and activates Hit::FeedbackSend without leaving the EDIT box first.
    let seq = r.feedback_seq;
    tell.send(News::FeedbackLive { seq, text: "实时输入建议".into() }).unwrap();
    r.woken();
    r.frame();
    let send_rect = r.at(Hit::FeedbackSend).expect("send button enabled by live draft");

    // Simulate clicking 发送 while EDIT box is open: Down sets pressed, WM_KILLFOCUS posts FeedbackEdited, then Up fires.
    r.noting.store(true, Ordering::Release);
    let (sx, sy) = (send_rect.x + send_rect.w / 2.0, send_rect.y + send_rect.h / 2.0);
    r.pointer(Pointer::Down, sx, sy);
    tell.send(News::FeedbackEdited { seq, text: "实时输入建议".into(), send: false }).unwrap();
    r.woken();
    assert_eq!(r.pressed, Some(Hit::FeedbackSend));
    r.pointer(Pointer::Up, sx, sy);
    assert_eq!(r.feedback_status, FeedbackStatus::Sending);

    // Same focus-loss sequence when clicking 取消 must close the card on the first click.
    r.feedback_status = FeedbackStatus::Idle;
    r.frame();
    let cancel_rect = r.at(Hit::FeedbackCancel).expect("cancel button");
    let (cx, cy) = (cancel_rect.x + cancel_rect.w / 2.0, cancel_rect.y + cancel_rect.h / 2.0);
    r.noting.store(true, Ordering::Release);
    r.pointer(Pointer::Down, cx, cy);
    tell.send(News::FeedbackEdited { seq: r.feedback_seq, text: "实时输入建议".into(), send: false }).unwrap();
    r.woken();
    assert_eq!(r.pressed, Some(Hit::FeedbackCancel));
    r.pointer(Pointer::Up, cx, cy);
    assert!(!r.feedback_open);
}

#[test]
fn feedback_r1_6_dismisses_floating_input_on_scroll_resize_tab_and_modal() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 900.0);
    r.view.prefs.share_asked = true;
    r.go(Tab::Help);
    r.settle();
    r.press(Hit::Feedback);

    // 1. Wheel scroll over the help pane clears the tracked HWND handle.
    r.feedback_hwnd.store(0x1234, Ordering::Release);
    let box_rect = r.at(Hit::FeedbackInput).unwrap();
    r.wheel(box_rect.x + 10.0, box_rect.y + 10.0, -1.0);
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);

    // 2. Window resize or DPI scale change in tick() clears it.
    r.feedback_hwnd.store(0x1234, Ordering::Release);
    r.tick(r.now + 0.1, (900.0, 900.0), 1.0);
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);

    r.feedback_hwnd.store(0x1234, Ordering::Release);
    r.tick(r.now + 0.1, (900.0, 900.0), 1.25);
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);

    // 3. Modal open (Update::Asking) clears it.
    r.feedback_hwnd.store(0x1234, Ordering::Release);
    r.view.update = Update::Found;
    r.owed = true;
    r.tick(r.now + 0.1, (900.0, 900.0), 1.25);
    assert_eq!(r.view.update, Update::Asking);
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);

    // 4. Programmatic tab switch clears it.
    r.view.update = Update::Idle;
    r.feedback_hwnd.store(0x1234, Ordering::Release);
    r.go(Tab::Focus);
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);
}

#[test]
fn feedback_r1_8_local_timeout_covers_relay_fallback() {
    assert!(client::FEEDBACK_TIMEOUT >= Duration::from_secs(60));
}

#[test]
fn feedback_r1_10_day_rollover_clears_over_quota() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.feedback_remaining = 0;
    r.feedback_status = FeedbackStatus::OverQuota;

    r.apply_feedback_quota(0);
    assert_eq!(r.feedback_status, FeedbackStatus::OverQuota);

    r.apply_feedback_quota(3);
    assert_eq!(r.feedback_remaining, 3);
    assert_eq!(r.feedback_status, FeedbackStatus::Idle);
}

#[test]
fn feedback_r5_3_day_rollover_refreshes_quota_while_on_help_tab() {
    let dir = std::env::temp_dir().join(format!("potato-radar-r5-3-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    radar_core::feedback::mark_today_full(&dir, "2026-12-18", 1_000).unwrap();

    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 900.0);
    r.view.prefs.share_asked = true;
    r.go(Tab::Help);
    r.settle();
    r.press(Hit::Feedback);
    r.feedback_draft = "hello".into();

    r.refresh_feedback_quota_for_day(&dir, "2026-12-18");
    r.feedback_status = FeedbackStatus::OverQuota;
    assert_eq!(r.feedback_remaining, 0);
    r.frame();
    assert!(r.at(Hit::FeedbackSend).is_none());

    // Throttled within 5 seconds -> does not refresh yet.
    r.check_feedback_day_rollover(r.now + 1.0, &dir, "2026-12-19");
    assert_eq!(r.feedback_remaining, 0);
    assert_eq!(r.feedback_status, FeedbackStatus::OverQuota);

    // Same day after 5 seconds -> still 0 and OverQuota.
    r.check_feedback_day_rollover(r.now + 6.0, &dir, "2026-12-18");
    assert_eq!(r.feedback_remaining, 0);
    assert_eq!(r.feedback_status, FeedbackStatus::OverQuota);

    // Next day after 5 seconds while staying on Tab::Help with card open -> refreshes to 3 and Idle.
    r.check_feedback_day_rollover(r.now + 12.0, &dir, "2026-12-19");
    assert_eq!(r.feedback_remaining, 3);
    assert_eq!(r.feedback_status, FeedbackStatus::Idle);
    assert_eq!(r.feedback_quota_day, "2026-12-19");
    r.frame();
    assert!(r.at(Hit::FeedbackSend).is_some());

    // Verify tick() does not refresh when card is closed, and does when open.
    r.feedback_open = false;
    r.feedback_quota_day = "1999-01-01".into();
    r.feedback_day_checked = 0.0;
    r.tick(20.0, (1060.0, 900.0), 1.0);
    assert_eq!(r.feedback_quota_day, "1999-01-01");

    r.feedback_open = true;
    r.feedback_remaining = 0;
    r.feedback_status = FeedbackStatus::OverQuota;
    let expected_today = radar_core::feedback::quota_remaining(&radar_core::data::dir(), &local_today());
    r.tick(20.0, (1060.0, 900.0), 1.0);
    assert_eq!(r.feedback_quota_day, local_today());
    assert_eq!(r.feedback_remaining, expected_today);
    if expected_today > 0 {
        assert_eq!(r.feedback_status, FeedbackStatus::Idle);
        r.frame();
        assert!(r.at(Hit::FeedbackSend).is_some());
    }

    let _ = std::fs::remove_dir_all(&dir);
}

#[test]
fn feedback_r1_16_draft_kept_on_failure_cleared_on_success_and_consent_gate() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 900.0);
    r.go(Tab::Help);
    r.settle();

    // Consent gate: share_asked == false blocks Hit::Feedback and submit_feedback.
    r.view.prefs.share_asked = false;
    r.click(Hit::Feedback);
    assert!(!r.feedback_open);
    r.feedback_draft = "未确认前不能发".into();
    r.submit_feedback();
    assert_eq!(r.feedback_status, FeedbackStatus::Idle);

    // Failure keeps draft; quota keeps draft; success clears draft.
    r.view.prefs.share_asked = true;
    r.click(Hit::Feedback);
    r.submit_feedback();
    assert_eq!(r.feedback_status, FeedbackStatus::Sending);

    tell.send(News::FeedbackDone(client::FeedbackReply::Failed("连不上服务器".into()))).unwrap();
    r.woken();
    assert_eq!(r.feedback_draft, "未确认前不能发");
    assert_eq!(r.feedback_status, FeedbackStatus::Failed("连不上服务器".into()));

    tell.send(News::FeedbackDone(client::FeedbackReply::Quota)).unwrap();
    r.woken();
    assert_eq!(r.feedback_draft, "未确认前不能发");
    assert_eq!(r.feedback_remaining, 0);
    assert_eq!(r.feedback_status, FeedbackStatus::OverQuota);

    tell.send(News::FeedbackDone(client::FeedbackReply::Sent { id: "F20261218-01020304".into(), remaining: 2 })).unwrap();
    r.woken();
    assert!(r.feedback_draft.is_empty());
    assert_eq!(r.feedback_remaining, 2);
    assert_eq!(r.feedback_status, FeedbackStatus::Sent("F20261218-01020304".into()));
}

#[test]
fn feedback_r2_3_escape_restores_draft_and_status_and_clears_live() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 900.0);
    r.view.prefs.share_asked = true;
    r.feedback_open = true;
    r.feedback_draft = "old".into();
    r.feedback_status = FeedbackStatus::Failed("连不上服务器".into());

    let (seq, _) = r.begin_feedback_edit();
    r.noting.store(true, Ordering::Release);
    r.pressed = Some(Hit::FeedbackInput);

    *r.feedback_live.lock().unwrap() = Some("mistake".into());
    tell.send(News::FeedbackLive { seq, text: "mistake".into() }).unwrap();
    r.woken();
    assert_eq!(r.feedback_draft, "mistake");
    assert_eq!(r.feedback_status, FeedbackStatus::Idle);

    *r.feedback_live.lock().unwrap() = None;
    tell.send(News::FeedbackCanceled { seq }).unwrap();
    r.woken();
    assert_eq!(r.feedback_draft, "old");
    assert_eq!(r.feedback_status, FeedbackStatus::Failed("连不上服务器".into()));
    assert!(r.feedback_live.lock().unwrap().is_none());
    assert!(!r.noting.load(Ordering::Acquire));
    assert!(r.pressed.is_none());

    // Stale cancel from an older edit sequence must not overwrite a newer draft.
    r.feedback_seq = r.feedback_seq.wrapping_add(1);
    r.feedback_draft = "fresh".into();
    tell.send(News::FeedbackCanceled { seq }).unwrap();
    r.woken();
    assert_eq!(r.feedback_draft, "fresh");
}

#[test]
fn feedback_r2_6_smooth_scroll_momentum_dismisses_floating_input() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (720.0, 320.0);
    r.view.prefs.share_asked = true;
    r.go(Tab::Help);
    r.settle();
    r.press(Hit::Feedback);
    r.frame();

    r.view.pane.wheel(-4.0);
    r.tick(r.now + 0.016, (720.0, 320.0), 1.0);
    r.feedback_hwnd.store(0x1234, Ordering::Release);
    r.tick(r.now + 0.05, (720.0, 320.0), 1.0);
    assert!(r.view.pane.offset() > 0.5, "expected pane scroll momentum offset > 0.5, got {}", r.view.pane.offset());
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);
}

#[test]
fn feedback_r3_2_stale_edit_completion_keeps_active_session_and_noting_lock() {
    // 1. finish_feedback_edit keeps noting=true while the message is queued for woken(),
    // and only clears it on send failure (matching finish_note).
    let (tx, rx) = channel();
    let noting = AtomicBool::new(true);
    let mut woke = false;
    finish_feedback_edit(&tx, || woke = true, &noting, 1, input::MultiOutcome::Draft("s1".into()));
    assert!(woke);
    assert!(noting.load(Ordering::Acquire));
    assert!(matches!(rx.try_recv(), Ok(News::FeedbackEdited { seq: 1, text, send: false }) if text == "s1"));
    drop(rx);
    finish_feedback_edit(&tx, || {}, &noting, 2, input::MultiOutcome::Cancel);
    assert!(!noting.load(Ordering::Acquire));

    // 2. Stale FeedbackEdited / FeedbackCanceled from session 1 must not clobber session 2's
    // noting lock, pressed state, draft, live text, or before_edit snapshot.
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 900.0);
    r.view.prefs.share_asked = true;
    r.feedback_open = true;

    r.feedback_draft = "s1_orig".into();
    let (seq1, _) = r.begin_feedback_edit();
    r.feedback_draft = "s2".into();
    r.feedback_status = FeedbackStatus::Failed("连不上服务器".into());
    let (seq2, _) = r.begin_feedback_edit();
    assert_ne!(seq2, seq1);
    r.noting.store(true, Ordering::Release);
    r.pressed = Some(Hit::FeedbackInput);

    tell.send(News::FeedbackEdited { seq: seq1, text: "stale_edit".into(), send: false }).unwrap();
    tell.send(News::FeedbackCanceled { seq: seq1 }).unwrap();
    r.woken();

    assert!(r.noting.load(Ordering::Acquire), "stale completion must not unlock active session");
    assert_eq!(r.pressed, Some(Hit::FeedbackInput));
    assert_eq!(r.feedback_draft, "s2");
    assert_eq!(*r.feedback_live.lock().unwrap(), Some("s2".into()));
    assert_eq!(r.feedback_before_edit, Some(("s2".into(), FeedbackStatus::Failed("连不上服务器".into()))));

    // 3. Clicking FeedbackCancel while session 2 is open advances feedback_seq, yet session 2's
    // arriving completion still releases `noting` cleanly without applying the canceled edit.
    r.go(Tab::Help);
    r.settle();
    r.press(Hit::FeedbackCancel);
    assert!(!r.feedback_open);
    tell.send(News::FeedbackEdited { seq: seq2, text: "late_from_s2".into(), send: false }).unwrap();
    r.woken();
    assert!(!r.noting.load(Ordering::Acquire), "cancel during edit must not deadlock noting");
    assert_ne!(r.feedback_draft, "late_from_s2");
}

#[test]
fn feedback_r4_3_dismiss_before_hwnd_creation_aborts_popup() {
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (1060.0, 900.0);
    r.view.prefs.share_asked = true;
    r.go(Tab::Help);
    r.settle();
    r.press(Hit::Feedback);

    // 1. Dismissing while idle leaves slot at 0 and does not poison the next edit session.
    r.dismiss_feedback_input();
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);

    // 2. Resize between begin_feedback_edit() and publish_multiline() aborts popup creation.
    let _ = r.begin_feedback_edit();
    r.tick(r.now + 0.1, (900.0, 900.0), 1.0);
    assert!(!input::publish_multiline(&r.feedback_hwnd, 0x1234));
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);

    // 3. Wheel scroll between begin_feedback_edit() and publish_multiline() aborts popup creation.
    let _ = r.begin_feedback_edit();
    let box_rect = r.at(Hit::FeedbackInput).unwrap();
    r.wheel(box_rect.x + 10.0, box_rect.y + 10.0, -1.0);
    assert!(!input::publish_multiline(&r.feedback_hwnd, 0x5678));
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);

    // 4. Normal path without dismissal publishes the HWND and a later dismiss claims it.
    let _ = r.begin_feedback_edit();
    assert!(input::publish_multiline(&r.feedback_hwnd, 0x9abc));
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0x9abc);
    assert_eq!(input::take_dismiss_target(&r.feedback_hwnd), Some(0x9abc));
    assert_eq!(r.feedback_hwnd.load(Ordering::Acquire), 0);
}

#[test]
fn update_dialogs_fold_scroll_wheel_and_startup_detection() {
    // after_update detection cases
    assert_eq!(after_update(false, "", "0.1.13"), None);
    assert_eq!(after_update(true, "", "0.1.13"), Some(""));
    assert_eq!(after_update(true, "0.1.10", "0.1.13"), Some("0.1.10"));
    assert_eq!(after_update(true, "0.1.13", "0.1.13"), None);
    assert_eq!(after_update(true, "9.9.9", "0.1.13"), None);
    assert_eq!(after_update(true, "0.0.1", "0.0.9"), None);

    let multi_log = "## 9.9.9 2026-12-20\n新功能 第一条：说明文字\n  en First: details\n修复 第二条：继续\n  en Second: more\n## 9.9.8 2026-12-19\n改进 第三条：更长的内容\n  en Third: longer line\n改进 第四条：再来一行\n改进 第五条：继续撑开高度以出现滚动条\n";
    let r_log: Release = serde_json::from_value(serde_json::json!({
        "version": "9.9.9",
        "exe": "radar-app.exe",
        "size": 8_252_416,
        "sha256": "",
        "notes": ["fallback"],
        "sig": "",
        "changelog": multi_log,
    }))
    .unwrap();
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (720.0, 400.0);
    r.go(Tab::Settings);
    r.settle();
    r.release = Some((vec![0], r_log));
    r.view.update = Update::Found;
    r.view.fold = 0b1111;
    r.view.log.fit(0.0, 1e6);
    r.view.log.jump(50.0);
    r.frame();
    // opening before-window resets fold = 1 and log = 0
    r.press(Hit::Check);
    assert_eq!((r.view.update, r.view.fold, r.view.log.offset()), (Update::Asking, 1, 0.0));

    // Release(0) collapses row 0 so row 1 comes into view at MIN height; Release(1) opens row 1; FoldAll expands all
    r.press(Hit::Release(0));
    assert_eq!(r.view.fold, 0);
    r.press(Hit::Release(1));
    assert_eq!(r.view.fold, 0b10);
    r.press(Hit::FoldAll);
    let n = view::before_entries(&r.release.as_ref().unwrap().1, update::running()).len();
    let mask = (1u64 << n) - 1;
    assert_eq!(r.view.fold, mask);

    // wheel goes only to view.log when over its area, never to view.pane beneath
    r.view.pane.fit(0.0, 1e6);
    r.view.pane.jump(100.0);
    let bar = r.bars.get()[4].expect("log bar at MIN");
    let before_pane = r.view.pane.offset();
    r.wheel(bar.area.x + 10.0, bar.area.y + 10.0, -3.0);
    r.settle();
    assert!(r.view.log.offset() > 0.0 && r.view.pane.offset() == before_pane);
    r.wheel(5.0, 5.0, -3.0);
    r.settle();
    assert_eq!(r.view.pane.offset(), before_pane);

    r.press(Hit::FoldAll);
    assert_eq!(r.view.fold, 0);
    r.press(Hit::UpdateLater);
    assert_eq!(r.view.update, Update::Found);

    // after-update dialog: wheel isolation and Seen closes it
    r.view.news = Some("0.1.10");
    r.view.fold = u64::MAX;
    r.view.log = Scroll::default();
    r.frame();
    let bar = r.bars.get()[4].expect("news log bar");
    r.wheel(bar.area.x + 10.0, bar.area.y + 10.0, -3.0);
    r.settle();
    assert!(r.view.log.offset() > 0.0 && r.view.pane.offset() == before_pane);
    r.press(Hit::Seen);
    assert_eq!((r.view.news, r.view.log.offset()), (None, 0.0));
}

#[test]
fn audit_i01_1_single_install_row_has_hit_and_wakes_stopped_server() {
    let mut r = radar(1600.0);
    r.games = vec![Found { path: r"D:\wgc".into(), source: Source::GameCenter, played: None }];
    r.word_games();
    r.go(Tab::Settings);
    r.settle();
    assert!(r.at(Hit::Game(0)).is_some(), "single listed install must expose Hit::Game(0)");
    r.press(Hit::Game(0));
    assert_eq!(r.saved.game.as_deref(), Some(std::path::Path::new(r"D:\wgc")));
    assert_eq!(r.chosen(), Some(0));
    r.own = true;
    assert!(r.serves_on_pick(0, false) && !r.serves_on_pick(0, true));
}

#[test]
fn audit_i01_4_after_update_seen_persists_only_on_dismiss_or_nothing_to_show() {
    let running = update::running();

    // Case 1: upgraded from 0.1.10, starts in mini mode -> after-update dialog is queued, seen is NOT persisted yet
    let (_tell, news) = channel();
    let saved = Saved { seen: "0.1.10".into(), mini: true, ..Default::default() };
    let mut r = Radar::bare(0, Box::new(Flat), news, None, saved);
    r.view.size = (340.0, 220.0);
    r.init_news(true, running);
    r.frame();
    assert_eq!(r.view.news, Some("0.1.10"));
    assert!(r.at(Hit::Seen).is_none(), "mini mode does not show the after-update dialog");
    assert_eq!(r.saved.seen, "0.1.10", "seen must not be persisted before the user dismisses the dialog");

    // Relaunch in full window -> dialog is still shown, and dismissing via Hit::Seen persists seen
    let (_tell, news) = channel();
    let mut saved2 = r.saved.clone();
    saved2.mini = false;
    let mut r2 = Radar::bare(0, Box::new(Flat), news, None, saved2);
    r2.view.size = (840.0, 900.0);
    r2.init_news(true, running);
    r2.frame();
    assert_eq!(r2.view.news, Some("0.1.10"));
    assert!(r2.at(Hit::Seen).is_some());
    r2.press(Hit::Seen);
    assert_eq!(r2.view.news, None);
    assert_eq!(r2.saved.seen, running);

    // Subsequent launch after dismissal -> shown once, not shown again
    let (_tell, news) = channel();
    let mut r3 = Radar::bare(0, Box::new(Flat), news, None, r2.saved.clone());
    r3.init_news(true, running);
    assert_eq!(r3.view.news, None);
    assert_eq!(r3.saved.seen, running);

    // Case 2: fresh install (had == false) -> nothing to show, seen persists immediately
    let (_tell, news) = channel();
    let mut r_fresh = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r_fresh.init_news(false, running);
    assert_eq!(r_fresh.view.news, None);
    assert_eq!(r_fresh.saved.seen, running);

    // Case 3: upgrade with no release notes to show -> seen persists immediately
    let (_tell, news) = channel();
    let saved_empty = Saved { seen: "0.0.1".into(), ..Default::default() };
    let mut r_empty = Radar::bare(0, Box::new(Flat), news, None, saved_empty);
    r_empty.init_news(true, "0.0.9");
    assert_eq!(r_empty.view.news, None);
    assert_eq!(r_empty.saved.seen, "0.0.9");
}

#[test]
fn audit_i01_7_dismissing_stuck_notice_restores_news_fold_and_scroll() {
    let r_log: Release = serde_json::from_value(serde_json::json!({
        "version": "9.9.9",
        "exe": "radar-app.exe",
        "size": 8_252_416,
        "sha256": "",
        "notes": ["note"],
        "sig": "",
    }))
    .unwrap();
    let (_tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 600.0);
    r.release = Some((vec![0], r_log));
    r.view.news = Some("0.1.10");
    r.view.fold = u64::MAX;
    r.view.log = Scroll::default();

    r.ask_update();
    assert_eq!(r.view.fold, 1);
    r.view.log.fit(0.0, 1e6);
    r.view.log.jump(40.0);
    assert!(r.view.log.offset() > 0.0);

    r.view.update = Update::Broken(update::STUCK);
    r.frame();
    r.press(Hit::UpdateLater);

    assert_eq!(r.view.update, Update::Failed(update::STUCK));
    assert_eq!(r.view.fold, u64::MAX, "dismissing STUCK notice must restore fold = u64::MAX for waiting news dialog");
    assert_eq!(r.view.log.offset(), 0.0, "dismissing STUCK notice must reset news log scroll");
}

#[test]
fn failed_update_dismiss_stays_failed_without_badge_and_retries_on_check() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 1600.0);
    r.view.tab = Tab::Settings;
    let hear = |r: &mut Radar, msg: News| {
        tell.send(msg).ok().unwrap();
        r.woken();
        r.frame();
    };
    let drawn = |r: &Radar| {
        r.scene().items.into_iter().filter_map(|i| match i.kind {
            kit::scene::Kind::Text { text, .. } | kit::scene::Kind::Styled { text, .. } => Some(text),
            _ => None,
        }).collect::<Vec<_>>()
    };

    hear(&mut r, News::Checked(Ok(Some((vec![1], release())))));
    assert_eq!(r.view.update, Update::Asking);
    hear(&mut r, News::Loaded(4_000_000));
    hear(&mut r, News::Taken(Err(update::BROKEN)));
    assert_eq!(r.view.update, Update::Broken(update::BROKEN));

    r.press(Hit::UpdateLater);
    assert_eq!(r.view.update, Update::Failed(update::BROKEN));
    assert!(!drawn(&r).iter().any(|t| t == "有新版"), "no 有新版 badge after failed update");
    assert!(r.at(Hit::Manual).is_some(), "manual link stays on settings after failed update");
    assert!(drawn(&r).iter().any(|t| t.contains(update::BROKEN)));
    assert!(r.at(Hit::Check).is_some(), "检查更新 row stays clickable to retry");

    r.press(Hit::Tab(Tab::Focus));
    assert!(r.at(Hit::Check).is_none(), "no 有新版 hit on non-settings tab");
    r.press(Hit::Tab(Tab::Settings));

    // a bare Radar has no thread to look on (`post` is None): what is checked is that a look may start
    assert!(r.can_check(), "a failed update can be checked again");
}

#[test]
fn taken_update_waits_for_live_battle_then_restarts_once() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 1600.0);
    r.release = Some((vec![1], release()));
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };
    r.view.update = Update::Loading(8_000_000);
    let drawn = |r: &Radar| {
        r.scene().items.into_iter().filter_map(|i| match i.kind {
            kit::scene::Kind::Text { text, .. } | kit::scene::Kind::Styled { text, .. } => Some(text),
            _ => None,
        }).collect::<Vec<_>>()
    };

    tell.send(News::Taken(Ok(()))).ok().unwrap();
    r.woken();
    r.frame();

    assert_eq!(r.restarts, 0, "must not restart while a battle is running");
    assert!(!r.ops.iter().any(|op| matches!(op, Op::Quit)), "must not push Op::Quit during a live battle");
    assert_eq!(r.view.update, Update::Waiting(true));
    assert!(!r.can_check());
    let win_texts = drawn(&r);
    assert!(win_texts.iter().any(|t| t == "已更新到 v9.9.9") && win_texts.iter().any(|t| t == "这局打完后自动重启"));
    assert!(!win_texts.iter().any(|t| t == "更新没成功"));
    assert!(r.at(Hit::UpdateLater).is_some() && r.at(Hit::Manual).is_none());

    // dismissing 知道了 closes the waiting window and keeps it closed during the battle
    r.press(Hit::UpdateLater);
    assert_eq!(r.view.update, Update::Waiting(false));
    assert!(r.at(Hit::UpdateLater).is_none());
    r.frame();
    assert_eq!((r.view.update, r.restarts, r.at(Hit::UpdateLater)), (Update::Waiting(false), 0, None));
    assert!(!drawn(&r).iter().any(|t| t == "有新版"));

    // settings shows waiting status, not clickable, no manual link; new check/take cannot hijack state
    r.press(Hit::Tab(Tab::Settings));
    assert!(r.at(Hit::Check).is_none() && r.at(Hit::Manual).is_none() && !r.can_check());
    tell.send(News::Checked(Ok(Some((vec![1], release()))))).ok().unwrap();
    r.woken();
    r.take();
    assert_eq!(r.view.update, Update::Waiting(false));

    // once the battle ends, restart runs once and never loops; its frames come through woken, also while minimized
    // (no frame then)
    r.live.ended = true;
    r.woken();
    assert_eq!(r.restarts, 1);
    assert!(r.ops.iter().any(|op| matches!(op, Op::Quit)));
    r.frame();
    r.woken();
    assert_eq!(r.restarts, 1, "must restart exactly once");

    // failure path (restart_ok = false) and battle cleared while Waiting(true)
    let (tell2, news2) = channel();
    let mut r2 = Radar::bare(0, Box::new(Flat), news2, None, Saved::default());
    r2.view.size = (840.0, 1600.0);
    r2.release = Some((vec![1], release()));
    r2.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };
    r2.view.update = Update::Loading(8_000_000);
    r2.restart_ok = false;

    tell2.send(News::Taken(Ok(()))).ok().unwrap();
    r2.woken();
    r2.frame();
    assert_eq!((r2.view.update, r2.restarts), (Update::Waiting(true), 0));

    // a setting that restarts the server clears the battle from the page while it is still played: no restart
    // (Codex review: that used to read as the battle's end)
    r2.live = Model::default();
    r2.woken();
    r2.frame();
    assert_eq!((r2.view.update, r2.restarts), (Update::Waiting(true), 0), "a cleared page is not the battle's end");
    // followed again from its start, then over
    r2.live = Model { battle: Some(crate::view::tests::fixture()), ended: true, ..Default::default() };
    r2.woken();
    assert_eq!((r2.restarts, r2.view.update), (1, Update::Broken(update::STUCK)));
    assert!(!r2.ops.iter().any(|op| matches!(op, Op::Quit)));
    r2.frame();
    r2.woken();
    assert_eq!(r2.restarts, 1, "failed restart must not loop");
}

#[test]
fn audit_s18_c1_hint_check_preserves_found_release_and_owed_popup() {
    let mk_rel = |v: &str| -> Release {
        serde_json::from_value(serde_json::json!({
            "version": v,
            "exe": "radar-app.exe",
            "size": 1,
            "sha256": "",
            "notes": [],
            "sig": ""
        }))
        .unwrap()
    };

    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 900.0);
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };

    // 1. Err(update::DOWN) on hint check preserves already-found release, Update::Found, and owed popup.
    r.release = Some((vec![0], mk_rel("9.9.10")));
    r.owed = true;
    r.view.update = Update::Checking;
    r.hint_from = Some(Update::Found);
    tell.send(News::Checked(Err(update::DOWN))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Found);
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.10");
    assert!(r.owed);
    assert!(r.hint_from.is_none());
    r.live.ended = true;
    r.frame();
    assert_eq!(r.view.update, Update::Asking);

    // 2. Ok(None) on hint check preserves already-found release and keeps owed = false (稍后).
    r.live.ended = false;
    r.release = Some((vec![0], mk_rel("9.9.10")));
    r.owed = false;
    r.view.update = Update::Checking;
    r.hint_from = Some(Update::Found);
    tell.send(News::Checked(Ok(None))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Found);
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.10");
    assert!(!r.owed);
    assert!(r.hint_from.is_none());

    // 3. Stale mirror replay Ok(Some(older)) does not downgrade release, for both owed = true and owed = false.
    for owed in [true, false] {
        r.release = Some((vec![0], mk_rel("9.9.10")));
        r.owed = owed;
        r.view.update = Update::Checking;
        r.hint_from = Some(Update::Found);
        tell.send(News::Checked(Ok(Some((vec![1], mk_rel("9.9.9")))))).unwrap();
        r.woken();
        assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.10");
        assert_eq!(r.view.update, Update::Found);
        assert_eq!(r.owed, owed);
        assert!(r.hint_from.is_none());
    }

    // 4. A stuck update's window is not touched by a late answer (the next check() clears hint_from).
    r.view.update = Update::Failed(update::STUCK);
    r.hint_from = Some(Update::Found);
    tell.send(News::Checked(Err(update::DOWN))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Failed(update::STUCK));
}

#[test]
fn audit_s18_c2_hint_cooldown_uses_monotonic_clock_not_tick_now() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.prefs.update = true;
    // Window sits idle from t = 5s to t = 900s, so self.now stays 5.0 when News::Hint wakes it.
    r.tick(5.0, (840.0, 900.0), 1.0);
    tell.send(News::Hint("999.0.1".into())).unwrap();
    r.woken();
    r.tick(900.0, (840.0, 900.0), 1.0);
    r.tick(910.0, (840.0, 900.0), 1.0);
    assert!(!r.hint_wanted("999.0.2"), "hint 10s after prior hint must not bypass 10-minute cooldown");
    // Minimized window: self.now stays frozen at 910.0, yet monotonic elapsed >= 600s unblocks.
    let at = r.hint_at.expect("first hint must record Instant");
    assert!(!r.hint_wanted_at("999.0.2", at + std::time::Duration::from_secs(599)));
    assert!(r.hint_wanted_at("999.0.2", at + std::time::Duration::from_secs(600)));
}

#[test]
fn audit_s18_c3_hint_does_not_dismiss_broken_update_modal() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 900.0);
    r.view.prefs.update = true;
    r.release = Some((vec![0], release()));

    for why in [update::BROKEN, update::DOWN, update::SHUT, update::STUCK] {
        tell.send(News::Taken(Err(why))).unwrap();
        r.woken();
        assert_eq!(r.view.update, Update::Broken(why));
        assert!(!r.hint_wanted("999.0.0"));

        tell.send(News::Hint("999.0.0".into())).unwrap();
        r.woken();
        assert_eq!(r.view.update, Update::Broken(why));
        assert!(r.hinted.is_none());
    }

    r.view.update = Update::Failed(update::DOWN);
    assert!(r.can_check());
}

#[test]
fn audit_s19_c1_hint_stale_mirror_restores_failed_and_latest_state() {
    let mk_rel = |v: &str| -> Release {
        serde_json::from_value(serde_json::json!({
            "version": v,
            "exe": "radar-app.exe",
            "size": 1,
            "sha256": "",
            "notes": [],
            "sig": ""
        }))
        .unwrap()
    };

    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 900.0);
    r.view.prefs.update = true;
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };

    // 1. After dismissing a failed update during a battle (owed still true), a hint-triggered check answered
    //    by a stale mirror with the same version must restore Update::Failed(BROKEN), not clobber it to
    //    Update::Found (which would drop the failure state and auto-open Asking when the battle ends).
    r.release = Some((vec![0], mk_rel("9.9.10")));
    r.owed = true;
    r.view.update = Update::Failed(update::BROKEN);
    assert!(r.hint_wanted("9.9.11"));
    r.view.update = Update::Checking;
    r.hint_from = Some(Update::Failed(update::BROKEN));
    tell.send(News::Checked(Ok(Some((vec![1], mk_rel("9.9.10")))))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Failed(update::BROKEN));
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.10");
    assert_eq!(r.release.as_ref().unwrap().0, vec![0]);
    assert!(r.hint_from.is_none());
    r.live.ended = true;
    r.frame();
    assert_eq!(r.view.update, Update::Failed(update::BROKEN), "battle end must not auto-open Asking for failed release");
    assert!(r.at(Hit::Check).is_none(), "no 有新版 badge in tab bar for failed update");
    r.view.size = (840.0, 1600.0);
    r.press(Hit::Tab(Tab::Settings));
    r.press(Hit::Check);
    assert_eq!(r.view.update, Update::Failed(update::BROKEN), "Hit::Check on Settings must not open Asking as if Update::Found");

    // 2. Stale mirror answering with an older version also restores Update::Failed(DOWN).
    r.view.update = Update::Checking;
    r.hint_from = Some(Update::Failed(update::DOWN));
    tell.send(News::Checked(Ok(Some((vec![2], mk_rel("9.9.9")))))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Failed(update::DOWN));
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.10");
    assert!(r.hint_from.is_none());

    // 3. Prior Update::Latest (while release still holds 9.9.10) is also restored on stale mirror answer.
    r.view.update = Update::Latest;
    r.owed = false;
    assert!(r.hint_wanted("9.9.11"));
    r.view.update = Update::Checking;
    r.hint_from = Some(Update::Latest);
    tell.send(News::Checked(Ok(Some((vec![1], mk_rel("9.9.10")))))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Latest);
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.10");
    assert!(!r.owed);
    assert!(r.hint_from.is_none());

    // 4. Positive control: a hint check that finds a strictly newer release updates release and becomes Found.
    r.view.update = Update::Checking;
    r.hint_from = Some(Update::Failed(update::BROKEN));
    r.owed = false;
    tell.send(News::Checked(Ok(Some((vec![2], mk_rel("9.9.11")))))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Found);
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.11");
    assert!(r.owed);
    assert!(r.hint_from.is_none());
}

#[test]
fn audit_s19_c2_manual_check_stale_mirror_does_not_downgrade_release() {
    let mk_rel = |v: &str| -> Release {
        serde_json::from_value(serde_json::json!({
            "version": v,
            "exe": "radar-app.exe",
            "size": 1,
            "sha256": "",
            "notes": [],
            "sig": ""
        }))
        .unwrap()
    };

    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 900.0);
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };

    // 1. Manual check (hint_from == None) receiving a strictly older signed release from a stale mirror
    //    must keep the already-held newer release (no downgrade) while still offering Found/owed.
    r.release = Some((vec![0], mk_rel("9.9.10")));
    r.owed = false;
    r.view.update = Update::Checking;
    r.hint_from = None;
    tell.send(News::Checked(Ok(Some((vec![2], mk_rel("9.9.9")))))).unwrap();
    r.woken();
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.10", "manual check must not downgrade held release");
    assert_eq!(r.release.as_ref().unwrap().0, vec![0]);
    assert_eq!(r.view.update, Update::Found);
    assert!(r.owed);

    // 2. Manual check receiving the same version refreshes the mirror order and still offers Found/owed.
    r.owed = false;
    r.view.update = Update::Checking;
    r.hint_from = None;
    tell.send(News::Checked(Ok(Some((vec![2, 0], mk_rel("9.9.10")))))).unwrap();
    r.woken();
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.10");
    assert_eq!(r.release.as_ref().unwrap().0, vec![2, 0]);
    assert_eq!(r.view.update, Update::Found);
    assert!(r.owed);

    // 3. Manual check receiving a strictly newer version updates self.release and offers Found/owed.
    r.owed = false;
    r.view.update = Update::Checking;
    r.hint_from = None;
    tell.send(News::Checked(Ok(Some((vec![1], mk_rel("9.9.11")))))).unwrap();
    r.woken();
    assert_eq!(r.release.as_ref().unwrap().1.version, "9.9.11");
    assert_eq!(r.release.as_ref().unwrap().0, vec![1]);
    assert_eq!(r.view.update, Update::Found);
    assert!(r.owed);
}

#[test]
fn audit_s20_c1_manual_update_open_during_battle_clears_owed() {
    let (tell, news) = channel();
    let mut r = Radar::bare(0, Box::new(Flat), news, None, Saved::default());
    r.view.size = (840.0, 900.0);
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };

    // 1. Update check succeeds during an active battle -> deferred with owed = true.
    tell.send(News::Checked(Ok(Some((vec![0], release()))))).unwrap();
    r.woken();
    r.frame();
    assert_eq!(r.view.update, Update::Found);
    assert!(r.owed);

    // 2. User manually clicks 有新版 during the battle -> opens Asking and consumes owed.
    r.press(Hit::Check);
    assert_eq!(r.view.update, Update::Asking);
    assert!(!r.owed, "opening update dialog manually must clear self.owed");

    // 3. User dismisses with 稍后 -> returns to Found with owed = false.
    r.press(Hit::UpdateLater);
    assert_eq!(r.view.update, Update::Found);
    assert!(!r.owed);

    // 4. Battle ends -> must NOT auto-reopen Asking.
    r.live.ended = true;
    r.frame();
    assert_eq!(r.view.update, Update::Found, "dismissed update modal must not auto-reopen when battle ends");

    // 5. Same for UpdateNow -> Broken(DOWN) -> UpdateLater after manual open during another battle.
    r.live = Model { battle: Some(crate::view::tests::fixture()), ..Default::default() };
    r.owed = true;
    r.frame();
    r.press(Hit::Check);
    assert_eq!(r.view.update, Update::Asking);
    assert!(!r.owed);
    tell.send(News::Taken(Err(update::DOWN))).unwrap();
    r.woken();
    assert_eq!(r.view.update, Update::Broken(update::DOWN));
    r.frame();
    r.press(Hit::UpdateLater);
    assert_eq!(r.view.update, Update::Failed(update::DOWN));
    assert!(!r.owed);
}

