//! Off-screen renders of 战绩, 历史 and an opened battle from the saved /recent, to set beside the prototype's
//! screenshots. `cargo test -p radar-app -- --ignored`; the PNGs go to `RADAR_SHOTS` (default: target/shots).
use super::tests::{answer, fixture, logged, long_day, play};
use super::*;

/// The pinned kit cannot measure text without a window: Chinese one em, brackets 0.3, the rest 0.54
pub(super) struct Approx;
impl TextMeasure for Approx {
    fn width(&self, text: &str, _: Face, size: f32, _: u16) -> f32 {
        // % at 0.8: as drawn beside the left column's big figure (2026-12-17), 0.54 put the English word over it
        text.chars().map(|c| if "()（）·".contains(c) { 0.3 } else if c >= '\u{2e80}' { 1.0 } else if c == ' ' { 0.25 } else if c == '%' { 0.8 } else { 0.54 } * size).sum()
    }
}

/// The language of the pictures: `RADAR_SHOTS_LANG` = zh (default), en, ja or tw.
pub(super) fn lang() -> Lang {
    match std::env::var("RADAR_SHOTS_LANG").as_deref() {
        Ok("en") => Lang::En,
        Ok("ja") => Lang::Ja,
        Ok("tw") => Lang::Tw,
        _ => Lang::Zh,
    }
}
fn mini(m: &Model, v: &View, measure: &dyn TextMeasure) -> Page {
    super::mini(m, &View { prefs: Prefs { lang: lang(), ..v.prefs }, ..*v }, measure)
}

/// Captures a page at `h` (default: its full unclipped content height, or `PAGE_H` if it fits without scrolling).
fn shoot(dir: &std::path::Path, name: &str, m: &Model, d: &Lists, v: View, h: Option<f32>) {
    let v = View { prefs: Prefs { lang: lang(), ..v.prefs }, ..v };
    // a window taller than 440 folds the tables less tightly, so ask from a tall one
    let first = page(m, d, &View { size: (v.size.0, 3000.0), ..v }, &Approx);
    // all of the page when `h` is None: 战绩/设置/小本本 themselves ask for PAGE_H and scroll
    let whole = page(m, d, &View { size: (v.size.0, 441.0), ..v }, &Approx).pane.map(|b| b.content + super::NAV);
    let height = h.unwrap_or(whole.unwrap_or(first.wanted).ceil());
    let p = page(m, d, &View { size: (v.size.0, height), ..v }, &Approx);
    let png = kit::offscreen::png(&p.scene, v.size.0, 1.0, false).unwrap();
    std::fs::write(dir.join(format!("{name}-native.png")), png).unwrap();
    say(dir, &format!("{name}-native"), &p);
}

/// What a page says, beside its picture: to search a language's pages for text left untranslated, and for texts that
/// run into each other. A line each: left, top, width (as `Approx` measures it), size, region, text.
pub(super) fn say(dir: &std::path::Path, name: &str, p: &Page) {
    let said: Vec<String> = p.scene.items.iter().filter_map(|i| match &i.kind {
        Kind::Text { text, x, y, align, size, weight, .. } => {
            let w = Approx.width(text, Style::face(()), *size, *weight);
            let left = match align {
                Align::Left => *x,
                Align::Center => x - w / 2.0,
                Align::Right => x - w,
            };
            Some(format!("{left:.1}\t{y:.1}\t{w:.1}\t{size}\t{}\t{}", i.id.0, text.replace('\n', "\\n")))
        }
        _ => None,
    }).collect();
    std::fs::write(dir.join(format!("{name}.txt")), said.join("\n")).unwrap();
}

/// `RADAR_SHOTS`, or target/shots; made if missing.
fn shots_dir() -> std::path::PathBuf {
    let dir = std::env::var_os("RADAR_SHOTS").map_or_else(|| std::path::PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("../../target/shots"), std::path::PathBuf::from);
    std::fs::create_dir_all(&dir).unwrap();
    dir
}

#[test]
#[ignore = "writes PNGs; run by hand to compare with the prototype"]
fn render_the_recent_pages() {
    let dir = shots_dir();
    let got = answer();
    let history = logged(&got);
    let d = Lists { history: Some(&history), recent: Some(&got), me: Some("Player_02"), ..Lists::default() };
    let days: Vec<Day> = got.answer.summary.days.keys().map(|k| Day::of(k)).collect();
    let latest = days.last().copied();
    let card = &got.answer.summary.days[latest.unwrap().as_str()];
    // the prototype's "pick" clicks the second bar: the second newest battle
    let pick = card.rows.iter().rev().nth(1).map(|r| Id::of(&r.id));
    let base = View { tab: Tab::Stats, scale: 1.0, ..Default::default() };
    let day = |open: bool, pick: Option<Id>| View { stats: Stats { day: latest, shown: latest, open: [open; 2], pick, ..Default::default() }, ..base };
    let opened = card.rows.iter().rev().find(|r| recent::openable(r)).unwrap().clone();
    let battle = Model { battle: Some(history[0].battle.clone()), past: Some((Some(Outcome::Win), opened.duration)), brief: Some(opened), ..Default::default() };
    let none = Model::default();
    let syncing = Got { answer: recent::Answer { syncing: true, sync: Some(recent::Sync { done: 312, total: 1024 }), ..got.answer.clone() }, down: false };
    let down = Got { answer: got.answer.clone(), down: true };
    let empty = Got { answer: recent::Answer { now: got.answer.now.clone(), ..Default::default() }, down: false };
    let with = |g| Lists { recent: Some(g), ..d };
    for w in [720.0, 840.0, 1000.0] {
        let at = |v: View| View { size: (w, 440.0), ..v };
        shoot(&dir, &format!("total-{w}"), &none, &d, at(base), None);
        shoot(&dir, &format!("day-{w}"), &none, &d, at(day(false, None)), None);
        shoot(&dir, &format!("open-{w}"), &none, &d, at(day(true, None)), None);
        shoot(&dir, &format!("pick-{w}"), &none, &d, at(day(false, pick)), None);
        shoot(&dir, &format!("hist-{w}"), &none, &d, at(View { tab: Tab::History, ..base }), None);
        shoot(&dir, &format!("battle-{w}"), &battle, &d, at(View { tab: Tab::Focus, from: Tab::Stats, ..base }), None);
        shoot(&dir, &format!("sync-{w}"), &none, &with(&syncing), at(day(false, None)), None);
        shoot(&dir, &format!("down-{w}"), &none, &with(&down), at(day(false, None)), None);
        shoot(&dir, &format!("empty-{w}"), &none, &with(&empty), at(base), None);
    }
    // the day chart: a short day on one line of tiles, a long one wrapped; every seventh battle has no WG偏心率
    for n in [11, 33] {
        let long = long_day(n);
        for w in [720.0, 840.0] {
            shoot(&dir, &format!("tiles-{n}-{w}"), &none, &Lists { recent: Some(&long), ..d }, View { size: (w, 440.0), ..day(false, None) }, None);
        }
    }
    let games = [
        GameRow { path: r"D:\World_of_Warships".into(), note: "WG 游戏中心 · 最近一局：今天 · 自动选的".into() },
        GameRow { path: r"D:\SteamLibrary\steamapps\common\World of Warships".into(), note: "Steam · 最近一局：1 年前".into() },
    ];
    for (n, w) in [(2, 720.0), (2, 840.0), (1, 840.0), (0, 840.0)] {
        let d = Lists { games: &games[..n], game: (n > 0).then_some(0), ..Lists::default() };
        shoot(&dir, &format!("settings-{n}-{w}"), &none, &d, View { size: (w, 440.0), tab: Tab::Settings, ..base }, None);
    }
    for w in [800.0, 1100.0] {
        shoot(&dir, &format!("hist-{w}"), &none, &d, View { size: (w, 440.0), tab: Tab::History, ..base }, None);
    }
    shoot(&dir, "day-720x440", &none, &d, View { size: (720.0, 440.0), ..day(false, None) }, Some(440.0));
    shoot(&dir, "hist-720x440", &none, &d, View { size: (720.0, 440.0), tab: Tab::History, ..base }, Some(440.0));
    let waiting: Vec<String> = got.answer.battles.values().rev().filter(|b| !recent::openable(b)).take(3).map(|b| b.id.clone()).collect();
    let importing = Got { answer: recent::Answer { import: Some(recent::Import { phase: "fill".into(), done: 3, total: 42, waiting }), ..got.answer.clone() }, down: false };
    shoot(&dir, "settings-import-840", &none, &Lists { recent: Some(&importing), games: &games[..2], game: Some(0), ..Lists::default() }, View { size: (840.0, 440.0), tab: Tab::Settings, ..base }, None);
    // a new install: the older replays wait for 导入录像
    let unread = Got { answer: recent::Answer { unread_before: Some("20261217_120000".into()), ..got.answer.clone() }, down: false };
    shoot(&dir, "settings-unread-840", &none, &Lists { recent: Some(&unread), games: &games[..2], game: Some(0), ..Lists::default() }, View { size: (840.0, 440.0), tab: Tab::Settings, ..base }, None);
    let mut history_imp = history.clone();
    history_imp.last_mut().unwrap().battle.imported = true;
    history_imp[0].battle.imported = true;
    let mut bottom = Scroll::default();
    bottom.fit(0.0, 1e6);
    bottom.jump(1e5);
    shoot(&dir, "hist-waiting-840", &none, &Lists { history: Some(&history_imp), recent: Some(&importing), ..d }, View { size: (840.0, 440.0), tab: Tab::History, list: bottom, ..base }, None);
}

/// Not a check: 重点 of finished battles as pictures, from what a server answered about them, saved in a folder
/// RADAR_REVIEW="<folder>|<id>,<id>" cargo test -p radar-app -- --ignored a_finished_battle
#[test]
#[ignore = "writes PNGs from answers saved by hand"]
fn a_finished_battle_as_a_picture() {
    let Ok(arg) = std::env::var("RADAR_REVIEW") else { return };
    let (folder, ids) = arg.split_once('|').expect("RADAR_REVIEW=folder|id,id");
    let read = |name: &str| std::fs::read_to_string(std::path::Path::new(folder).join(name)).ok();
    let history: Vec<Past> = serde_json::from_str(&read("history.json").unwrap()).unwrap();
    let got = Got { answer: recent::parse(&read("recent.json").unwrap()).unwrap(), down: false };
    let active = got.answer.account.and_then(|id| got.answer.accounts.iter().find(|a| a.id == id)).or_else(|| got.answer.accounts.first());
    let account = active.filter(|_| got.answer.accounts.len() > 1);
    let me = active.map(|a| a.name.as_str()).filter(|n| !n.is_empty());
    let d = Lists { history: Some(&history), recent: Some(&got), me, account, ..Lists::default() };
    let dir = shots_dir();
    // 战绩 of the same answer, whole: 长期画像 is at its foot
    let prefs = Prefs { lang: lang(), ..Default::default() };
    let v = View { size: (840.0, 720.0), scale: 1.5, tab: Tab::Stats, prefs, ..Default::default() };
    let tall = page(&Model::default(), &d, &v, &Approx).pane.map_or(720.0, |b| b.content + super::NAV).ceil();
    let p = page(&Model::default(), &d, &View { size: (840.0, tall), ..v }, &Approx);
    std::fs::write(dir.join("stats-840.png"), kit::offscreen::png(&p.scene, 840.0, v.scale, false).unwrap()).unwrap();
    // and each day of it
    for key in got.answer.summary.days.keys() {
        let day = Some(Day::of(key));
        let v = View { stats: Stats { day, shown: day, ..Default::default() }, ..v };
        let tall = page(&Model::default(), &d, &v, &Approx).pane.map_or(720.0, |b| b.content + super::NAV).ceil();
        let p = page(&Model::default(), &d, &View { size: (840.0, tall), ..v }, &Approx);
        std::fs::write(dir.join(format!("stats-{key}-840.png")), kit::offscreen::png(&p.scene, 840.0, v.scale, false).unwrap()).unwrap();
        say(&dir, &format!("stats-{key}"), &p);
    }
    for id in ids.split(',').filter(|id| !id.is_empty()) {
        fn part<T: serde::de::DeserializeOwned>(text: Option<String>) -> Option<T> {
            serde_json::from_str(&text?).ok()
        }
        let past = history.iter().find(|p| p.id == id).unwrap().clone().settled();
        let mut m = Model { brief: got.answer.battles.get(id).cloned(), review: part(read(&format!("{id}.review.json"))), ..Model::of_past(&past) };
        m.curve = part(read(&format!("{id}.curve.json"))).unwrap_or_default();
        m.did = part(read(&format!("{id}.players.json"))).unwrap_or_default();
        m.swings = part(read(&format!("{id}.swings.json"))).unwrap_or_default();
        for w in [840.0, 1000.0] {
            let v = View { size: (w, 440.0), scale: 1.5, from: Tab::History, prefs, ..Default::default() };
            let tall = page(&m, &d, &View { size: (w, 441.0), ..v }, &Approx).pane.map_or(440.0, |b| b.content + super::NAV).ceil();
            let p = page(&m, &d, &View { size: (w, tall), ..v }, &Approx);
            std::fs::write(dir.join(format!("{id}-{w}.png")), kit::offscreen::png(&p.scene, w, v.scale, false).unwrap()).unwrap();
            // and what it says, to read against the battle
            say(&dir, id, &p);
        }
    }
}

/// The pages of a battle, to look for text that is cut off or runs into its neighbour: waiting, before the first
/// frame, and the sample battle's last moment on 重点, 阵容 with a player opened, 数据; then 设置 and the small window.
#[test]
#[ignore = "writes PNGs; run by hand after a change of copy"]
fn render_the_battle_pages() {
    let dir = shots_dir();
    let d = Lists::default();
    let before = Model { battle: Some(fixture()), ..Default::default() };
    let mut live = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut live);
    let base = View { scale: 1.0, ..Default::default() };
    for w in [720.0, 840.0, 1000.0, 1060.0] {
        let at = |tab: Tab| View { size: (w, 440.0), tab, ..base };
        shoot(&dir, &format!("wait-{w}"), &Model::default(), &d, at(Tab::Focus), None);
        shoot(&dir, &format!("before-{w}"), &before, &d, at(Tab::Focus), None);
        shoot(&dir, &format!("focus-{w}"), &live, &d, at(Tab::Focus), None);
        shoot(&dir, &format!("roster-{w}"), &live, &d, View { open: Some((true, 0)), ..at(Tab::Roster) }, None);
        shoot(&dir, &format!("roster-pre-{w}"), &before, &d, at(Tab::Roster), None);
        shoot(&dir, &format!("numbers-{w}"), &live, &d, at(Tab::Numbers), None);
        shoot(&dir, &format!("settings-{w}"), &live, &d, at(Tab::Settings), None);
    }
    shoot(&dir, "roster-ships-off-1060", &before, &d, View { size: (1060.0, 440.0), tab: Tab::Roster, prefs: Prefs { zh: false, ..base.prefs }, ..base }, None);
    // 主播模式: everyone but the user numbered, the first ally kept as a division mate would be
    let mut streamed = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut streamed);
    let accounts: Vec<i64> = live.battle.as_ref().unwrap().everyone().filter(|p| !p.is_self).filter_map(|p| p.account_id.as_deref()?.parse().ok()).collect();
    streamed.frame.as_mut().unwrap().streamer = accounts.into_iter().enumerate().skip(1).map(|(i, a)| (a, format!("Player_{i:03}"))).collect();
    shoot(&dir, "roster-streamer-1060", &streamed, &d, View { size: (1060.0, 440.0), tab: Tab::Roster, prefs: Prefs { streamer: true, ..base.prefs }, ..base }, None);
    let backed = Lists { backup: ["导出了 115 局 · 38.2 MB", "没导入成：不是海猴通鉴的备份"], ..Lists::default() };
    shoot(&dir, "settings-backup", &live, &backed, View { size: (840.0, 440.0), tab: Tab::Settings, ..base }, None);
    // the map under its other two names, beside the clock as in a low window
    for (which, name) in [(Maps::China, "cn"), (Maps::English, "en")] {
        shoot(&dir, &format!("focus-{name}"), &live, &d, View { size: (840.0, 440.0), prefs: Prefs { maps: which, ..Default::default() }, ..base }, None);
    }
    // the first two minutes: WG偏心率 as the big figure, the forecast under it
    let mut opening = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut opening);
    let frame = opening.frame.as_mut().unwrap();
    (frame.sec, frame.p, frame.own) = (Some(60.0), Some(0.46), Some(Own { with: 0.46, without: 0.44, target: 1e5, dealt: 0.0, division: true, even: Some(1.5e5), sure: Some(2.4e5), credit: 0.0 }));
    shoot(&dir, "opening", &opening, &d, View { size: (840.0, 440.0), ..base }, None);
    // 阵容 at the loading screen with made-up pulls and divisions, for the README: two divisions a side
    let mut divided = Model { battle: Some(fixture()), frame: opening.frame.clone(), ..Default::default() };
    {
        use radar_core::live::divisions::{Division, Kind, PlayerPull};
        let b = divided.battle.clone().unwrap();
        let id = |p: &Player| p.account_id.as_ref().and_then(|a| a.parse::<i64>().ok());
        let frame = divided.frame.as_mut().unwrap();
        (frame.ship_weights, frame.alerts) = (Vec::new(), Vec::new());
        frame.pulls = b
            .everyone()
            .filter_map(|p| {
                p.score?;
                let points = match p.name.as_str() {
                    "Player_02" => 14.0,  // band 7 deep purple
                    "Player_08" => 0.5,   // band 3 grey (1-line compact)
                    "Player_04" => -10.0, // band 0 red
                    "Player_01" => -6.0,  // band 1 orange
                    "Player_10" => 5.5,   // band 5 cyan
                    "Player_06" => 9.5,   // band 6 purple
                    "Player_09" => 2.5,   // band 4 green (1-line compact)
                    "Player_05" => -2.5,  // band 2 yellow (1-line compact)
                    "Player_03" => -2.5,  // band 2 yellow
                    "Player_12" => -9.5,  // band 0 red
                    _ => 0.0,
                };
                Some(PlayerPull { account: id(p)?, points })
            })
            .collect();
        let pull = |a: i64| frame.pulls.iter().find(|p| p.account == a).map_or(0.0, |p| p.points);
        // the kind by the two-player cut-offs of radar_core::live::divisions, without a record
        let division = |ally: bool, players: &[&Player]| {
            let accounts: Vec<i64> = players.iter().filter_map(|p| id(p)).collect();
            let core = accounts.iter().copied().max_by(|a, b| pull(*a).total_cmp(&pull(*b)));
            let points = accounts.iter().map(|a| pull(*a)).sum::<f64>() * 1.2;
            let kind = if points >= 15.0 { Kind::Boss } else if points <= -8.0 { Kind::Toy } else { Kind::Plain };
            Division { ally, accounts, points, record: None, kind, core }
        };
        // ours: the two best; theirs: the two best and the two worst
        fn ranked(players: &[Player]) -> Vec<&Player> {
            let mut scored: Vec<&Player> = players.iter().filter(|p| p.score.is_some()).collect();
            scored.sort_by(|a, b| b.score.unwrap_or(0.0).total_cmp(&a.score.unwrap_or(0.0)));
            scored
        }
        let (a, e) = (ranked(&b.allies.players), ranked(&b.enemies.players));
        let divisions = vec![division(true, &a[..2]), division(false, &e[..2]), division(false, &e[e.len() - 2..])];
        divided.frame.as_mut().unwrap().divisions = divisions;
    }
    shoot(&dir, "roster-divisions-1060", &divided, &d, View { size: (1060.0, 440.0), tab: Tab::Roster, ..base }, None);
    let ape = View { size: (1060.0, 440.0), tab: Tab::Roster, prefs: Prefs { ape: true, ..base.prefs }, ..base };
    shoot(&dir, "roster-ape-1060", &divided, &d, ape, None);
    // 海猴式 rows with the divisions together, as the layout page can pick
    let grouped = View { prefs: Prefs { group: Some(true), ..ape.prefs }, ..ape };
    shoot(&dir, "roster-ape-grouped-1060", &divided, &d, grouped, None);
    // six other figures, the battle's among them: what the layout page can set
    let figs = [Some(Fig::Pr), Some(Fig::Score), Some(Fig::Dealt), Some(Fig::Pull), Some(Fig::Karma), Some(Fig::Hp)];
    let picked = View { size: (1060.0, 440.0), tab: Tab::Roster, prefs: Prefs { figs, ..base.prefs }, ..base };
    shoot(&dir, "roster-figs-1060", &divided, &d, picked, None);
    // the battle running, with six of its own (layout.json figs_live)
    let mut running = divided;
    let b = running.battle.as_ref().unwrap();
    running.did = b
        .everyone()
        .enumerate()
        .filter_map(|(i, p)| {
            let account = p.account_id.as_ref()?.parse().ok()?;
            Some(PlayerNow { account, damage: 12_000.0 * (i % 7 + 1) as f64, exact: false, band: Some((i % 7) as u8), ..Default::default() })
        })
        .collect();
    let six = [Some(Fig::Dealt), Some(Fig::Hp), Some(Fig::ShipDamage), Some(Fig::Battles), Some(Fig::Win), Some(Fig::Xp)];
    let ran = View { size: (1060.0, 440.0), tab: Tab::Roster, prefs: Prefs { figs_live: Some(six), ..base.prefs }, ..base };
    shoot(&dir, "roster-figs-live-1060", &running, &d, ran, None);
    // after them the column is at its fullest: the share with its bar, what even odds take, the risk line, and an
    // English map name that leaves the clock no room beside it
    let frame = opening.frame.as_mut().unwrap();
    (frame.sec, frame.risk) = (Some(600.0), Some(Risk { ours: 0.1, theirs: 0.2, after: 0.3 }));
    frame.own.as_mut().unwrap().dealt = 6e4;
    shoot(&dir, "carry", &opening, &d, View { size: (840.0, 440.0), prefs: Prefs { maps: Maps::English, ..Default::default() }, ..base }, None);
    // the small window with all its rows: what even odds still take, and an alert
    let account = opening.battle.as_ref().unwrap().enemies.players[0].account_id.clone().unwrap().parse().unwrap();
    opening.frame.as_mut().unwrap().alerts = vec![Alert { account, ally: false, kind: "burst".into(), value: 52_000.0 }];
    let p = mini(&opening, &View { size: MINI, ..base }, &Approx);
    std::fs::write(dir.join("mini-full-native.png"), kit::offscreen::png(&p.scene, MINI.0, 1.0, false).unwrap()).unwrap();
    say(&dir, "mini-full-native", &p);
    let p = mini(&live, &View { size: MINI, ..base }, &Approx);
    std::fs::write(dir.join("mini-native.png"), kit::offscreen::png(&p.scene, MINI.0, 1.0, false).unwrap()).unwrap();
}

#[test]
#[ignore = "writes PNG; run by hand to inspect a seen hidden player"]
fn render_a_seen_hidden_player() {
    let dir = shots_dir();
    let mut b = fixture();
    b.enemies.players[2].seen = Some(Seen { n: 3, pct: 0.3, pr: Some(SeenPr { estimate: 1184.6, low: 701.0, high: 1546.0 }) });
    let mut live = Model { battle: Some(b), ..Default::default() };
    play(&mut live);
    let v = View { size: (840.0, 440.0), scale: 1.0, tab: Tab::Roster, open: Some((true, 2)), ..Default::default() };
    shoot(&dir, "roster-seen", &live, &Lists::default(), v, None);
}
#[test]
#[ignore = "writes PNG; run by hand to inspect 玩家备注"]
fn render_noted_players() {
    let dir = shots_dir();
    let mut b = fixture();
    let mut notes = radar_core::notes::Notes::default();
    for (team, i, id) in [(0, 1, "7001"), (0, 4, "7002"), (1, 0, "7003"), (1, 3, "7004")] {
        let p = &mut if team == 0 { &mut b.allies } else { &mut b.enemies }.players[i];
        p.account_id = Some(id.into());
    }
    let at = |map: &str, ship: &str, name: &str| radar_core::notes::Place { map: map.into(), ship: ship.into(), ship_name: name.into() };
    let day = 1_797_400_000;
    notes.toggle("7001", "a", "好队友", day);
    notes.add("7001", "a", "会报点，跟得上", &at("16_OC_bees_to_honey", "PASB018", "Iowa"), day);
    notes.add("7002", "b", "上次开局就冲", &at("", "", ""), day);
    notes.add("7002", "b", "这次又冲了", &at("17_NA_fault_line", "", ""), day + 86_400);
    notes.toggle("7003", "c", "海猴", day);
    notes.make("7003", "c", "打野王", day);
    for (k, text) in ["开局就冲进 B 点送了", "又是他，打野不推点", "这把居然在报点", "老样子", "压着打了一整局", "最后救了一手", "第七条"].iter().enumerate() {
        notes.add("7003", "c", text, &at("19_OC_prey", "PJSD012", "Shimakaze"), day + k as u64 * 86_400);
    }
    notes.toggle("7004", "d", "大佬", day);
    let mut live = Model { battle: Some(b), ..Default::default() };
    play(&mut live);
    let d = Lists { notes: Some(&notes), contacts: "新贴了 23 人 · 好友 20 · 黑名单 3", ..Lists::default() };
    let v = View { size: (1060.0, 440.0), scale: 1.0, tab: Tab::Roster, open: Some((true, 0)), ..Default::default() };
    shoot(&dir, "roster-notes", &live, &d, v, None);
    let opened_7003 = (BookSec::Recent, 7003);
    shoot(&dir, "notebook", &live, &Lists { book: Some(&opened_7003), ..d }, View { tab: Tab::Notebook, open: None, ..v }, None);
    // 导入好友分组: the groups read, two ticked; and the window that asks before the mod goes in
    let g = |tag: &str, n: usize| radar_core::notes::Group { tag: tag.into(), people: (0..n).map(|i| (i.to_string(), String::new())).collect() };
    let found = [g("好友", 97), g("黑名单", 23), g("DAlao", 12)];
    let picking = Lists { found: &found, contacts: "读到了，选要导入的分组", ..d };
    shoot(&dir, "notebook-groups", &live, &picking, View { tab: Tab::Notebook, open: None, pick: 0b101, ..v }, None);
    let asking = Lists { mod_at: r"D:\World_of_Warships\bin\13699633\res_mods\PnFMods\PotatoRadarFriends", ..d };
    shoot(&dir, "notebook-mod-ask", &live, &asking, View { tab: Tab::Notebook, open: None, mod_ask: Some(crate::view::Ask::Notes), ..v }, Some(440.0));
    // 帮助, the third question opened
    shoot(&dir, "help", &live, &d, View { tab: Tab::Help, open: None, help: Some(2), ..v }, None);
}
#[test]
#[ignore = "writes PNGs; run by hand to inspect a ranked roster"]
fn render_a_ranked_roster() {
    let dir = shots_dir();
    let mut b = fixture();
    b.mode = "ranked".into();
    // made-up numbers: a grinder in gold, a few rows short of ranked games, one without a league, one never asked
    for (i, p) in b.allies.players.iter_mut().chain(b.enemies.players.iter_mut()).enumerate() {
        if i == 5 {
            continue;
        }
        let f = i as f64;
        let league = match i % 4 {
            0 => Some(League { league: 1, battles: 140.0 + f, wins: 78.0 }),
            1 => Some(League { league: 1, battles: 12.0, wins: 4.0 }),
            2 => Some(League { league: 2, battles: 60.0, wins: 31.0 + f }),
            _ => None,
        };
        p.ranked = Some(Ranked {
            solo: RankLine { battles: 3000.0 + 100.0 * f, wins: 1600.0, damage: 2.1e8, xp: 3.6e6 },
            rank: RankLine { battles: 200.0 + 10.0 * f, wins: 110.0, damage: 1.2e7, xp: 2.9e5 },
            ship: Some(RankBlend { win_rate: 48.0 + f, damage: 52_000.0 + 3000.0 * f, xp: 1400.0, rank_battles: if i % 3 == 0 { 6.0 } else { 45.0 }, solo_battles: 20.0 }),
            league,
            seasons: vec![
                Season { name: "第24赛季".into(), tier: Some(10), league: Some(1), best_rank: Some(3), battles: 35.0, wins: 19.0, damage: 2.1e6 },
                Season { name: "第23赛季".into(), tier: Some(8), league: Some(2), best_rank: None, battles: 12.0, wins: 5.0, damage: 0.0 },
            ],
            eq: Some(RankEquiv { win_rate: Some(47.0 + 0.8 * f), pr: Some(900.0 + 90.0 * f), score: p.score, ship_win_rate: Some(46.0 + 0.9 * f), xp: Some(950.0 + 30.0 * f) }),
        });
    }
    let before = Model { battle: Some(b), ..Default::default() };
    let v = View { size: (1060.0, 440.0), scale: 1.0, tab: Tab::Roster, ..Default::default() };
    shoot(&dir, "roster-ranked-1060", &before, &Lists::default(), v, None);
    shoot(&dir, "roster-ranked-open", &before, &Lists::default(), View { open: Some((true, 0)), size: (1060.0, 700.0), ..v }, None);
}

/// 设置 with its two update rows, and the window about a newer release: asking, fetching, and refused.
#[test]
#[ignore = "writes PNGs; run by hand after a change of the update window"]
fn render_the_update_window() {
    let dir = shots_dir();
    let notes = ["修了对局结束后伤害不更新的问题", "设置里新增自动更新", "启动更快"];
    let r: crate::update::Release = serde_json::from_value(serde_json::json!({"version": "0.1.1", "exe": "radar-app.exe", "size": 8_252_416, "sha256": "", "notes": notes, "sig": ""})).unwrap();
    let (none, found) = (Lists::default(), Lists { release: Some(&r), ..Lists::default() });
    let base = View { scale: 1.0, size: (840.0, 440.0), ..Default::default() };
    let m = Model::default();
    shoot(&dir, "update-settings-latest", &m, &none, View { tab: Tab::Settings, update: Update::Latest, ..base }, None);
    shoot(&dir, "update-settings-found", &m, &found, View { tab: Tab::Settings, update: Update::Found, ..base }, None);
    for (name, update) in [("asking", Update::Asking), ("loading", Update::Loading(3_400_000)), ("broken", Update::Broken(crate::update::BROKEN))] {
        shoot(&dir, &format!("update-{name}"), &m, &found, View { update, ..base }, Some(440.0));
    }
    shoot(&dir, "update-told", &m, &none, View { told: true, ..base }, Some(440.0));
    shoot(&dir, "update-purged", &m, &none, View { purged: true, ..base }, Some(440.0));
    shoot(&dir, "update-share", &m, &none, View { share_ask: true, ..base }, Some(440.0));
    // 主播模式 being ticked: the window shared with 小本本 asks first; and 设置 with the friends mod's row
    use radar_core::streamer::Link;
    let asking = Lists { mod_at: r"D:\World_of_Warships\bin\13699633\res_mods\PnFMods\PotatoRadarFriends", ..none };
    shoot(&dir, "streamer-ask", &m, &asking, View { tab: Tab::Settings, mod_ask: Some(crate::view::Ask::Streamer), ..base }, Some(560.0));
    let streamer = View { tab: Tab::Settings, prefs: Prefs { streamer: true, ..base.prefs }, ..base };
    shoot(&dir, "streamer-settings-linked", &m, &Lists { friends: Some(Link::Friends(97)), mod_in: true, ..none }, streamer, None);
    shoot(&dir, "streamer-drop-failed", &m, &Lists { mod_in: true, drop_failed: true, ..none }, View { tab: Tab::Settings, ..base }, Some(400.0));
    shoot(&dir, "update-share-smallest", &m, &none, View { share_ask: true, size: crate::app::MIN, ..base }, Some(crate::app::MIN.1));
    let p = mini(&m, &View { size: MINI, update: Update::Found, ..base }, &Approx);
    std::fs::write(dir.join("update-mini-native.png"), kit::offscreen::png(&p.scene, MINI.0, 1.0, false).unwrap()).unwrap();
}

#[test]
#[ignore = "writes PNGs; run by hand to inspect 小本本分组与设置滚动"]
fn render_notebook_and_settings_tidy() {
    let dir = shots_dir();
    let mut notes = radar_core::notes::Notes::default();
    let day = 1_797_400_000u64;
    let place = |map: &str, ship: &str, name: &str| radar_core::notes::Place { map: map.into(), ship: ship.into(), ship_name: name.into() };
    let mut groups = Vec::new();
    groups.push(radar_core::notes::Group {
        tag: "好友".into(),
        people: (1..=97).map(|i| (format!("{}", 10_000 + i), format!("Friend_{i:02}"))).collect(),
    });
    groups.push(radar_core::notes::Group {
        tag: "黑名单".into(),
        people: (1..=23).map(|i| (format!("{}", 20_000 + i), format!("Blacklisted_{i:02}"))).collect(),
    });
    let dalao: Vec<_> = (1..=6)
        .map(|i| (format!("{}", 10_000 + i), format!("Friend_{i:02}")))
        .chain((1..=6).map(|i| (format!("{}", 30_000 + i), format!("DAlao_{i:02}"))))
        .collect();
    groups.push(radar_core::notes::Group { tag: "DAlao".into(), people: dalao });
    notes.import(&groups, day);
    notes.add("20001", "Blacklisted_01", "开局送一血还喷队友", &place("16_OC_bees_to_honey", "PASB018", "Iowa"), day + 10);
    notes.add("10001", "Friend_01", "配合默契，防空护航", &place("19_OC_prey", "PJSD012", "Shimakaze"), day + 20);
    notes.add("30001", "DAlao_01", "会看小地图转场", &place("34_OC_islands", "PASC020", "Des Moines"), day + 30);
    notes.add("40001", "Untagged_01", "没贴标签但记了一条", &place("17_NA_fault_line", "", ""), day + 40);

    let scrolled = |offset: f32| {
        let mut s = Scroll::default();
        s.fit(0.0, 1e6);
        s.jump(offset);
        s
    };
    let d = Lists { notes: Some(&notes), contacts: "新贴了 126 人 · 好友 97 · 黑名单 23 · DAlao 12", ..Lists::default() };
    let base = View { size: (1060.0, PAGE_H), scale: 1.0, tab: Tab::Notebook, ..Default::default() };
    shoot(&dir, "notebook-folded-1060", &Model::default(), &d, View { pane: scrolled(1e5), ..base }, Some(PAGE_H));
    shoot(&dir, "notebook-folded-full-1060", &Model::default(), &d, base, None);

    let black_idx = super::notebook::section_keys(&notes).iter().position(|k| k.as_deref() == Some("黑名单")).unwrap();
    let open_black = [Some("黑名单".to_string())];
    let d_open = Lists { book_open: &open_black, ..d };
    let probe = page(&Model::default(), &d_open, &View { size: (1060.0, 3000.0), ..base }, &Approx);
    let fold_y = probe.hits.iter().find(|h| h.1 == Hit::BookFold(black_idx)).unwrap().0.y;
    let black_view = View { pane: scrolled((fold_y - NAV - 12.0).max(0.0)), ..base };
    shoot(&dir, "notebook-blacklist-open-1060", &Model::default(), &d_open, black_view, Some(PAGE_H));
    shoot(&dir, "notebook-drop-tag-ask-1060", &Model::default(), &Lists { drop_tag: Some("黑名单"), ..d_open }, View { mod_ask: Some(Ask::DropTag), ..black_view }, Some(PAGE_H));

    let games = [
        GameRow { path: r"D:\World_of_Warships".into(), note: "WG 游戏中心 · 最近一局：今天 · 自动选的".into() },
        GameRow { path: r"D:\SteamLibrary\steamapps\common\World of Warships".into(), note: "Steam · 最近一局：1 年前".into() },
    ];
    let sd = Lists { games: &games, game: Some(0), ..Lists::default() };
    let sbase = View { size: (1060.0, PAGE_H), scale: 1.0, tab: Tab::Settings, ..Default::default() };
    shoot(&dir, "settings-top-1060", &Model::default(), &sd, sbase, Some(PAGE_H));
    shoot(&dir, "settings-bottom-1060", &Model::default(), &sd, View { pane: scrolled(1e5), ..sbase }, Some(PAGE_H));
}
