use super::*;

/// Chinese characters as wide as they are high, all others half that.
pub(crate) struct Flat;
impl TextMeasure for Flat {
    fn width(&self, text: &str, _: Face, size: f32, _: u16) -> f32 {
        text.chars().map(|c| if c >= '\u{2e80}' { size } else { size / 2.0 }).sum()
    }
}

fn texts(p: &Page) -> Vec<&str> {
    p.scene.items.iter().filter_map(|i| if let Kind::Text { text, .. } | Kind::Styled { text, .. } = &i.kind { Some(text.as_str()) } else { None }).collect()
}

fn view() -> View {
    View { size: (840.0, 440.0), scale: 1.0, ..Default::default() }
}
fn page(m: &Model, v: &View) -> Page {
    super::page(m, &Lists::default(), v, &Flat)
}
#[test]
fn a_map_goes_by_the_name_the_settings_pick() {
    // a settings file from before the choice: the ASIA client's Chinese, as it was
    let old: Prefs = serde_json::from_str(r#"{"zh":true,"karma":false,"yuyuko":true}"#).unwrap();
    assert_eq!((old.maps, old.karma, old.model, old.personal), (Maps::Asia, false, Mode::Full, false));
    let m = Model { battle: Some(Battle { map: "34_OC_islands".into(), ..fixture() }), ..Default::default() };
    for (which, name) in [(Maps::Asia, "岛屿"), (Maps::China, "深渊之锁"), (Maps::English, "Islands")] {
        let v = View { prefs: Prefs { maps: which, ..Default::default() }, ..view() };
        assert!(texts(&page(&m, &v)).contains(&name), "{which:?}");
        // 设置 offers all three
        let p = page(&m, &View { tab: Tab::Settings, size: (840.0, 1000.0), ..v });
        assert_eq!(p.hits.iter().filter(|h| matches!(h.1, Hit::Maps(_))).count(), 3);
        // the GitHub row names the QQ group for feedback in Chinese, GitHub in English and Japanese
        assert!(p.hits.iter().filter(|h| h.1 == Hit::GitHub).count() == 1 && texts(&p).contains(&"加群反馈 274187814"));
        let en = page(&m, &View { tab: Tab::Settings, size: (840.0, 1000.0), prefs: Prefs { lang: Lang::En, ..v.prefs }, ..v });
        assert!(texts(&en).contains(&"GitHub") && !texts(&en).iter().any(|t| t.contains("274187814")));
        assert!([Hit::Export, Hit::ImportData].iter().all(|h| p.hits.iter().filter(|x| x.1 == *h).count() == 1) && ["导出数据", "导入数据"].iter().all(|t| texts(&p).contains(t)));
        assert!(["完整版胜率模型", "个人修正"].iter().all(|t| texts(&p).contains(t)));
        assert!([Toggle::Full, Toggle::Personal].iter().all(|t| p.hits.iter().any(|h| h.1 == Hit::Toggle(*t))));
    }
    assert_eq!(map_name("99_Not_Yet", Maps::China), "Not Yet");
}

#[test]
fn settings_list_the_installs_and_only_several_can_be_picked() {
    let rows = [GameRow { path: r"D:\World_of_Warships".into(), note: "WG".into() }, GameRow { path: r"D:\SteamLibrary".into(), note: "Steam".into() }];
    let v = View { tab: Tab::Settings, size: (840.0, 900.0), ..view() };
    let picks = |n: usize| {
        let d = Lists { games: &rows[..n], game: (n > 0).then_some(0), ..Lists::default() };
        let p = super::page(&Model::default(), &d, &v, &Flat);
        (p.hits.iter().filter(|h| matches!(h.1, Hit::Game(_))).count(), texts(&p).iter().any(|t| t.starts_with("没找到游戏")))
    };
    assert_eq!([picks(2), picks(1), picks(0)], [(2, false), (0, false), (0, true)]);
}

#[test]
fn the_advanced_rows_sit_below_the_installs() {
    let rows = [GameRow { path: r"D:\World_of_Warships".into(), note: "WG".into() }, GameRow { path: r"D:\SteamLibrary".into(), note: "Steam".into() }];
    let d = Lists { games: &rows, game: Some(0), ..Lists::default() };
    let p = super::page(&Model::default(), &d, &View { tab: Tab::Settings, size: (840.0, 1200.0), ..view() }, &Flat);
    let top = |want: Hit| p.hits.iter().find(|h| h.1 == want).map(|h| h.0.y).unwrap_or_else(|| panic!("{want:?}"));
    let games = top(Hit::Game(1));
    for advanced in [Hit::Toggle(Toggle::Full), Hit::Toggle(Toggle::Personal), Hit::Import, Hit::Replay] {
        assert!(top(advanced) > games, "{advanced:?}");
    }
    for everyday in [Hit::Toggle(Toggle::Zh), Hit::GitHub, Hit::Export, Hit::Toggle(Toggle::Update), Hit::Check] {
        assert!(top(everyday) < top(Hit::Game(0)), "{everyday:?}");
    }
    assert!(texts(&p).contains(&"高级"));
}

#[test]
fn the_backup_rows_say_how_the_last_one_went() {
    let v = View { tab: Tab::Settings, size: (840.0, 700.0), ..view() };
    let d = Lists { backup: ["导出了 115 局 · 38.2 MB", ""], ..Lists::default() };
    let p = super::page(&Model::default(), &d, &v, &Flat);
    let t = texts(&p);
    assert!(t.contains(&"导出了 115 局 · 38.2 MB") && t.contains(&"从备份里合并 ›") && !t.contains(&"存成一个 zip ›"), "{t:?}");
}

/// The saved /recent of the 68 battles in radar-core's fixture, as of 2026-12-12 04:30.
pub(crate) fn answer() -> Got {
    Got { answer: recent::parse(include_str!("../../tests/fixtures/recent.json")).unwrap(), down: false }
}
/// A log for every battle of the answer that the app logged, all of them the same battle.
pub(crate) fn logged(a: &Got) -> Vec<Past> {
    let mut v: Vec<Past> = a.answer.battles.values().filter(|b| recent::openable(b)).map(|b| Past { id: b.id.clone(), battle: fixture(), result: Some(if b.win == 1 { Outcome::Win } else { Outcome::Loss }), duration: b.duration, account: None }.settled()).collect();
    v.reverse();
    v
}
pub(crate) fn lists<'a>(got: &'a Got, history: &'a [Past]) -> Lists<'a> {
    Lists { history: Some(history), recent: Some(got), me: Some("Player_02"), ..Lists::default() }
}
/// `at` down in something of which there is more than that.
fn down(at: f32) -> Scroll {
    let mut s = Scroll::default();
    s.fit(0.0, 1e6);
    s.jump(at);
    s
}
const BATTLE: &str = include_str!("../../../../ui/fixtures/battle-with-win.json");
pub(crate) fn fixture() -> Battle {
    serde_json::from_str(BATTLE).unwrap()
}
/// Every frame of the sample battle, in order.
pub(crate) fn play(m: &mut Model) {
    for line in include_str!("../../../../ui/fixtures/live-watch-sample.jsonl").lines() {
        m.add(serde_json::from_str(line).unwrap());
    }
}

#[test]
fn an_answer_becomes_the_page() {
    let mut m = Model::default();
    assert!(texts(&page(&m, &view())).contains(&"等待对局"));

    // a battle of which one enemy is still being looked up
    let mut b = fixture();
    let players = b.everyone().count();
    (b.pending, b.win.margin) = (vec!["stats".into()], None);
    b.enemies.players[0].pending = vec!["stats".into()];
    m.battle = Some(b);
    let roster = View { tab: Tab::Roster, ..view() };
    let p = page(&m, &roster);
    assert!(p.spinning && texts(&p).contains(&"查水表中"));
    assert_eq!(p.hits.iter().filter(|h| matches!(h.1, Hit::Player(..))).count(), players);

    // complete, before the first frame: whom to fear, and the colour of a slight lead
    let b = m.battle.as_mut().unwrap();
    (b.pending, b.win.margin) = (Vec::new(), Some(0.64));
    b.enemies.players[0].pending.clear();
    let p = page(&m, &view());
    assert!(!p.spinning && ["小优", "硬茬", "突破口", "开局预判胜率"].iter().all(|t| texts(&p).contains(t)));
    assert!(p.scene.find(("side-ground", 0)).any(|i| matches!(i.kind, Kind::Fill { color, .. } if color == US)));

    // the whole battle: the curve, what to sink first, and everyone without a weight struck out
    play(&mut m);
    let p = page(&m, &view());
    assert!(["败局已定", "集火", "保它"].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    let curve = p.scene.find(("curve", 0)).find_map(|i| if let Kind::Line { points, dash: None, .. } = &i.kind { Some(points.len()) } else { None });
    assert_eq!(curve, Some(thin(&m.curve).len()));
    let p = page(&m, &roster);
    let struck = p.scene.items.iter().filter(|i| matches!(i.kind, Kind::Styled { style, .. } if style.strike)).count();
    assert_eq!(struck + m.frame.as_ref().unwrap().ship_weights.len(), players);

    // an opened player asks for a taller window; in a short one the pane scrolls and its first rows are out of reach
    let open = View { open: Some((true, 0)), ..roster };
    let tall = page(&m, &open);
    assert!(tall.wanted > p.wanted);
    let low = page(&m, &View { pane: down(1e5), size: (840.0, 300.0), ..open });
    // the tab bar stays: only what is under it scrolls
    assert_eq!(low.pane.unwrap().content + NAV, tall.wanted);
    assert!(low.hits.iter().all(|(r, h)| r.y >= 0.0 && r.bottom() <= 300.0 && *h != Hit::Player(true, 0)));
    assert!(page(&m, &View { size: (840.0, tall.wanted), ..open }).pane.is_none());

    // who is to blame: by the damage while the battle runs, by the experience once it is settled
    let account = m.battle.as_ref().unwrap().enemies.players[0].account_id.clone().unwrap().parse().unwrap();
    let kept = std::mem::take(&mut m.did);
    let mut d = PlayerNow { account, damage: 9000.0, exact: false, sunk: Some(200.0), blame: Some((500.0, 60000.0)), ..Default::default() };
    m.did = vec![d.clone()];
    let p = page(&m, &open);
    assert!(["战犯", "0.9万+", "同水平伤害", "6.0万"].iter().all(|t| texts(&p).contains(t)) && !texts(&p).contains(&"本局经验"), "{:?}", texts(&p));
    (d.exact, d.xp, d.usual_xp) = (true, Some(331.0), Some(619.6));
    m.did = vec![d];
    let p = page(&m, &open);
    assert!(["战犯", "0.9万", "本局经验", "331", "同期沉没经验", "620"].iter().all(|t| texts(&p).contains(t)) && !texts(&p).contains(&"同水平伤害"), "{:?}", texts(&p));
    m.did = kept;

    // what is switched off is not shown, and the names change
    let off = View { prefs: Prefs { zh: false, karma: false, yuyuko: false, ..Default::default() }, ..open };
    let (with, without, name) = (page(&m, &open), page(&m, &off), &m.battle.as_ref().unwrap().enemies.players[0].ship.name);
    assert!(texts(&with).contains(&"人品") && texts(&with).iter().any(|t| t.starts_with("近7天")));
    assert!(!texts(&without).iter().any(|t| *t == "人品" || t.starts_with("近7天")));
    assert!(texts(&without).contains(&name.as_str()) && !texts(&with).contains(&name.as_str()));

    // the mini panel: the same battle, and the way back
    let p = mini(&m, &View { size: MINI, ..view() }, &Flat);
    let does = |p: &Page| p.hits.iter().map(|h| h.1).collect::<Vec<_>>();
    assert!(does(&p) == [Hit::Restore, Hit::Lock] && !p.hits[0].0.contains(p.hits[1].0.right() - 0.1, p.hits[1].0.y + 13.0));
    // pinned, the mouse goes through all of it but the padlock
    let pinned = mini(&m, &View { size: MINI, locked: true, ..view() }, &Flat);
    assert!(does(&pinned) == [Hit::Lock] && !texts(&pinned).contains(&"还原"));
    assert!(texts(&p).contains(&"败局已定") && texts(&p).iter().filter(|t| t.starts_with('+')).count() == 2);
}

#[test]
fn the_share_turns_gold_when_it_is_done() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let mut show = |dealt: f64, ended: bool| {
        m.frame.as_mut().unwrap().own = Some(Own { with: 0.6, without: 0.4, target: 100_000.0, dealt, division: false, even: Some(152_000.0) });
        m.ended = ended;
        let p = page(&m, &view());
        let gold = p.scene.items.iter().filter(|i| matches!(i.kind, Kind::Fill { color, .. } | Kind::Text { color, .. } if color == GOLD)).count();
        // 20 of the 60 points rest on them: a third; to make them up takes 100,000, and even odds 152,000
        (gold, ["我得C", "33%", "已打够 20%", "135%", "想赢至少打", "15.2万"].map(|t| texts(&p).contains(&t)))
    };
    assert_eq!(show(20_000.0, false), (0, [true, true, true, false, true, true]));
    assert_eq!(show(135_000.0, false), (2, [true, false, false, true, true, true])); // the bar and the figure
    assert_eq!(show(135_000.0, true), (2, [true, false, false, true, true, true]));
    // a log from before 2026-12-16 has no such line: what the difference takes, as it was
    m.frame.as_mut().unwrap().own.as_mut().unwrap().even = None;
    let old = page(&m, &view());
    assert!(texts(&old).contains(&"要打 10.0万") && !texts(&old).contains(&"想赢至少打"));
}

#[test]
fn the_opening_goes_by_the_lean_and_the_rest_by_the_live_chance() {
    let word = |p: f64| verdict(Some(p)).0;
    assert_eq!([0.5, 0.56, 0.65, 0.75, 0.85, 0.95].map(word), ["胶着", "微优", "小优", "顺风", "大优", "胜局已定"]);
    assert_eq!([0.46, 0.42, 0.35, 0.25, 0.15, 0.05].map(word), ["胶着", "微劣", "小劣", "逆风", "大劣", "败局已定"]);
    assert_eq!([Some(0.48), Some(0.74), Some(0.5), Some(0.0), None].map(lean), ["−4%", "+48%", "0%", "−100%", "–"]);

    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let frame = m.frame.as_mut().unwrap();
    (frame.sec, frame.p, frame.own) = (Some(60.0), Some(0.61), Some(Own { with: 0.61, without: 0.38, target: 1e5, dealt: 0.0, division: true, even: Some(1.5e5) }));
    // 开局预判 is the chance of the first frame with `own` (Model::add keeps it)
    m.pre = Some(0.61);
    // the first two minutes: the word, the colour and the big figure are the lean, the chance stands under it
    let p = page(&m, &view());
    assert!(["小劣", "分房优劣", "−24%", "开局预判胜率", "61%", "车队得C"].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    assert!(p.scene.find(("side-ground", 0)).any(|i| matches!(i.kind, Kind::Fill { color, .. } if color == THEM)));
    assert!(["−24%", "分房小劣"].iter().all(|t| texts(&mini(&m, &View { size: MINI, ..view() }, &Flat)).contains(t)));
    // from 2:00 on: the live chance, which has the division in it
    m.frame.as_mut().unwrap().sec = Some(120.0);
    let p = page(&m, &view());
    assert!(["小优", "61.0%"].iter().all(|t| texts(&p).contains(t)) && !texts(&p).contains(&"−24%") && !texts(&p).contains(&"分房优劣"), "{:?}", texts(&p));
}

/// RADAR_SHOT="<live-log .jsonl>|<battle second>|<out.png>[|roster]" cargo test -p radar-app -- --ignored a_logged_moment;
/// `roster` draws 阵容 at 1060 instead of 重点 at 840.
#[test]
#[ignore]
fn a_logged_moment_as_a_picture() {
    let Ok(shot) = std::env::var("RADAR_SHOT") else { return };
    let parts = shot.split('|').collect::<Vec<_>>();
    let [log, sec, out] = parts[..3] else { panic!("RADAR_SHOT=log|second|png[|roster|compact]") };
    let roster = matches!(parts.get(3), Some(&"roster" | &"compact"));
    let (text, sec) = (std::fs::read_to_string(log).unwrap(), sec.parse::<f64>().unwrap());
    let mut lines = text.lines();
    let first: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    let mut m = Model { battle: Some(serde_json::from_value(first["battle"].clone()).unwrap()), ..Default::default() };
    lines.filter_map(|l| serde_json::from_str::<Frame>(l).ok()).take_while(|f| f.live.sec.is_none_or(|s| s <= sec)).for_each(|f| m.add(f));
    let guess = super::shots::Approx;
    let mut v = View { size: (840.0, 440.0), scale: 1.5, ..Default::default() };
    if roster {
        (v.size.0, v.tab) = (1060.0, Tab::Roster);
    }
    v.prefs.lang = super::shots::lang();
    v.prefs.compact = parts.get(3) == Some(&"compact");
    v.size.1 = super::page(&m, &Lists::default(), &v, &guess).wanted;
    let p = super::page(&m, &Lists::default(), &v, &guess);
    std::fs::write(out, kit::offscreen::png(&p.scene, v.size.0, v.scale, false).unwrap()).unwrap();
    let out = std::path::Path::new(out);
    super::shots::say(out.parent().unwrap(), &out.file_stem().unwrap().to_string_lossy(), &p);
}

/// The sample battle as a log, with a swing at 3:20 (a point taken) and one at 6:40 (a point lost).
pub(crate) fn replayed() -> Playback {
    let frames = include_str!("../../../../ui/fixtures/live-watch-sample.jsonl");
    let battle: serde_json::Value = serde_json::from_str(BATTLE).unwrap();
    let log = format!("{}\n{frames}", serde_json::json!({ "battle": battle }));
    let swings = serde_json::from_str(r#"[
        {"to":200,"p0":0.40,"p1":0.55,"causes":[{"kind":"zone","zone":1,"owner":"ally"}],"score":[400,380]},
        {"to":400,"p0":0.55,"p1":0.41,"causes":[{"kind":"zone","zone":0,"owner":"enemy"}],"score":[480,520]}]"#).unwrap();
    Playback::of_log(log.as_bytes(), swings).unwrap()
}

/// Not a check: a replayed battle (录像回放) at one second as a picture, read the way the window reads it.
/// RADAR_REPLAY="<log folder>|<id>|<battle second>|<out.png>" cargo test -p radar-app -- --ignored a_replayed_moment
#[test]
#[ignore]
fn a_replayed_moment_as_a_picture() {
    let Ok(shot) = std::env::var("RADAR_REPLAY") else { return };
    let [dir, id, sec, out] = shot.split('|').collect::<Vec<_>>()[..] else { panic!("RADAR_REPLAY=dir|id|second|png") };
    let dir = std::path::Path::new(dir);
    let swings = serde_json::from_value(serde_json::to_value(radar_core::history::swings(dir, id).unwrap()).unwrap()).unwrap();
    let mut p = Playback::of_log(&radar_core::history::read_log(dir, id).unwrap(), swings).unwrap();
    p.at = sec.parse().unwrap();
    let guess = super::shots::Approx;
    let (m, d) = (p.model(), Lists { playback: Some(&p), ..Lists::default() });
    let mut v = View { size: (840.0, 440.0), scale: 1.5, from: Tab::Settings, ..Default::default() };
    v.prefs.lang = super::shots::lang();
    v.size.1 = super::page(&m, &d, &v, &guess).wanted;
    let page = super::page(&m, &d, &v, &guess);
    std::fs::write(out, kit::offscreen::png(&page.scene, v.size.0, v.scale, false).unwrap()).unwrap();
    let out = std::path::Path::new(out);
    super::shots::say(out.parent().unwrap(), &out.file_stem().unwrap().to_string_lossy(), &page);
}

#[test]
fn a_replayed_battle_has_its_strip_with_why_the_chance_moved() {
    let mut p = replayed();
    let v = View { size: (840.0, 900.0), from: Tab::Settings, ..view() };
    let at = |p: &Playback| super::page(&p.model(), &Lists { playback: Some(p), ..Lists::default() }, &v, &Flat);
    let t = at(&p);
    for want in ["录像回放 · 实验", "3:20  +15", "6:40  −14", "3:20", "B点被我方占领", "40.0% → 55.0%", "← 设置"] {
        assert!(texts(&t).contains(&want), "{want}: {:?}", texts(&t));
    }
    assert!(t.hits.iter().any(|h| h.1 == Hit::Scrub) && t.hits.iter().any(|h| h.1 == Hit::Node(0)) && t.hits.iter().any(|h| h.1 == Hit::Node(1)));
    p.at = 100.0;
    assert!(texts(&at(&p)).contains(&"还没有拐点"));
    // the strip is under everything, and the window grows by it
    assert!(t.wanted >= 440.0 + 170.0);
    assert_eq!(page(&p.model(), &v).wanted + 170.0, at(&p).wanted);
}

#[test]
fn a_ranked_battle_says_it_is_not_fitted_for() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let note = "排位为未开发功能，可能不准";
    let v = View { size: (840.0, 900.0), ..view() };
    assert!(!texts(&page(&m, &v)).contains(&note));
    m.battle.as_mut().unwrap().mode = "ranked".into();
    assert!(texts(&page(&m, &v)).contains(&note));
}

#[test]
fn those_who_stand_out_lead_the_page() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let accounts = |t: &Team| t.players.iter().filter_map(|p| p.account_id.as_ref()?.parse().ok()).collect::<Vec<i64>>();
    let (b, alert) = (m.battle.as_ref().unwrap(), |account, ally, kind: &str, value| Alert { account, ally, kind: kind.into(), value });
    let (foes, friends) = (accounts(&b.enemies), accounts(&b.allies));
    // beside the ship: who it is, cut short, then the class and why
    let kind = format!("{} · {}", b.player(foes[0]).unwrap().short_name(), kind_zh(&b.player(foes[0]).unwrap().ship.kind));
    let named = |name: &str| Player { name: name.into(), ..b.allies.players[0].clone() }.short_name();
    assert_eq!([named("Player_02"), named("Twelve_chars"), named("Thirteen_chars"), named("海猴通鉴的玩家名字")], ["Player_02", "Twelve_chars", "Thirteen_ch…", "海猴通鉴的…"]);
    // as the server sends them: enemies first. One kind this build does not know, and one more than there is room for
    m.frame.as_mut().unwrap().alerts = vec![
        alert(foes[0], false, "kill", 2.0),
        alert(foes[1], false, "new", 1.0),
        alert(foes[2], false, "hot", 3.24),
        alert(foes[3], false, "burst", 62_000.0),
        alert(friends[1], true, "tank", 41_000.0),
        alert(friends[2], true, "kill", 3.0),
        alert(friends[3], true, "fire", 5.0),
    ];
    let p = page(&m, &view());
    let at = |text: &str| p.scene.items.iter().find_map(|i| if let Kind::Text { text: t, y, color, .. } = &i.kind { (t == text).then_some((*y, *color)) } else { None });
    assert!(["预警", "近 3 分钟", "2 艘", "×3.2", "6.2万", "4.1万", "3 艘", &format!("{kind} · 敌方连杀")].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    assert!(!texts(&p).contains(&"5 把") && texts(&p).iter().any(|t| t.ends_with("我方抗线")));
    // user, 2026-12-12: "预警多显示,要保那个少显示点也可以": five of these, two to sink first, one to keep
    let figures = |c: Color| p.scene.items.iter().filter(|i| matches!(&i.kind, Kind::Text { size, color, .. } if *size == 21.0 && *color == c)).count();
    assert_eq!((figures(THEM), figures(US)), (3 + 1, 2 + 2));
    assert_eq!((at("2 艘").unwrap().1, at("4.1万").unwrap().1), (THEM, US));
    assert!(at("预警").unwrap().0 < at("集火").unwrap().0 && p.wanted > 440.0);
    // the battle is over, or it is one from the history: no heading either
    let mut quiet = |change: &dyn Fn(&mut Model)| {
        change(&mut m);
        !texts(&page(&m, &view())).contains(&"预警")
    };
    assert!(quiet(&|m| m.ended = true) && quiet(&|m| (m.ended, m.past) = (false, Some((None, None)))));
    // user, 2026-12-12: "加一行暂无": nobody stands out in a running battle, the heading and 暂无
    (m.past, m.frame.as_mut().unwrap().alerts) = (None, Vec::new());
    let p = page(&m, &view());
    assert!(texts(&p).contains(&"预警") && texts(&p).contains(&"平静"), "{:?}", texts(&p));
}

/// User, 2026-12-12: "越低的越红,发挥约好的越紫…超常发挥的彩色"; "伤害 xxx w(万)即可"; "上色如果有大量观察不到的伤害就显示的虚一点".
#[test]
fn damage_wears_the_colour_of_how_it_compares_and_swings_are_told() {
    let b = fixture();
    let id = |p: &Player| p.account_id.clone().unwrap().parse::<i64>().unwrap();
    let (red, rain, foe) = (id(&b.allies.players[1]), id(&b.allies.players[2]), id(&b.enemies.players[1]));
    let now = |account, damage, band| PlayerNow { account, damage, band: Some(band), ratio: Some(1.0), due: Some(50000.0), ..Default::default() };
    let mut m = Model { battle: Some(b), ..Default::default() };
    m.did = vec![now(red, 9000.0, 0), PlayerNow { credit: 20000.0, ..now(rain, 190000.0, 7) }, now(foe, 61000.0, 4)];
    m.named = vec![Some(0.9), Some(0.97)];
    let roster = View { tab: Tab::Roster, open: Some((false, 2)), size: (840.0, 900.0), ..view() };
    let ink = |p: &Page, said: &str| p.scene.items.iter().find_map(|i| if let Kind::Text { text, color, .. } = &i.kind { (text == said).then_some(*color) } else { None });
    let pictures = |p: &Page| p.scene.items.iter().filter_map(|i| if let Kind::Image { opacity, .. } = i.kind { Some(opacity) } else { None }).collect::<Vec<_>>();
    let p = page(&m, &roster);
    // the number is the damage, with what he gets for the ships he sank; in its band's colour, the rainbow on a picture
    assert!(["0.9万+", "21.0万+", "6.1万+", "按他平时", "5.0万", "表现", "100%"].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    assert_eq!((ink(&p, "0.9万+"), ink(&p, "6.1万+"), pictures(&p)), (Some(Color::hex(0xcf3030, 1.0)), Some(Color::hex(0x2368b8, 1.0)), vec![1.0]));
    // a side whose damage is mostly out of sight: paler, and the rainbow pale
    m.named = vec![Some(0.6), Some(0.97)];
    let p = page(&m, &roster);
    assert_eq!((ink(&p, "0.9万+"), ink(&p, "6.1万+"), pictures(&p)), (Some(Color::hex(0xcf3030, 0.55)), Some(Color::hex(0x2368b8, 1.0)), vec![0.3]));

    // the swings: in 重点 once the battle is over, largest six, the switch to the live number left out; dots on the curve
    let swing = |to: f64, p0: f64, p1: f64, kind: &str, account: Option<i64>| Swing { to, p0, p1, score: vec![Some(400.0), Some(950.0)],
        causes: vec![Cause { kind: kind.into(), account, ally: Some(false), zone: Some(1), owner: Some("ally".into()), hp: Some((0.67, 0.0)), seen: Some(true) }] };
    m.swings = vec![swing(120.0, 0.5, 0.6, "start", None), swing(300.0, 0.58, 0.78, "sink", Some(foe)), swing(400.0, 0.8, 0.7, "health", Some(foe)), swing(500.0, 0.7, 0.81, "zone", None)];
    m.swings.extend((0..5).map(|i| swing(600.0 + i as f64, 0.5, 0.59, "zone", None)));
    (m.curve, m.past) = (vec![(0.0, 0.5), (300.0, 0.78), (700.0, 0.6)], Some((Some(Outcome::Loss), Some(700.0))));
    let p = page(&m, &View { tab: Tab::Focus, size: (840.0, 900.0), ..view() });
    let t = texts(&p);
    assert!(t.contains(&"拐点") && t.contains(&"另有 2 处小波动") && t.contains(&"+20") && t.contains(&"−10") && t.contains(&"5:00　58→78%"), "{t:?}");
    assert!(t.contains(&"敌方 极夜 被秒(67%血)") && t.contains(&"敌方 极夜 血量 67%→0%") && t.contains(&"6:40　敌方已950分") && t.contains(&"B点被我方占领"), "{t:?}");
    let dots = p.scene.items.iter().filter(|i| i.id.0 == "curve" && matches!(i.kind, Kind::Border { .. })).count();
    assert_eq!(dots, 8);
}

#[test]
fn every_region_has_its_tip() {
    let mut b = fixture();
    // at most one of the first three in a real battle; here all of them, for their tips
    b.allies.players[0].flags = Flags { novice: true, reroll: true, low_tier_monster: true, division_carried: true, afk_bot: false };
    b.enemies.players[1].flags.afk_bot = true;
    b.enemies.players[2].seen = Some(Seen { n: 3, pct: 0.3, pr: None });
    b.allies.players[1].score = Some(2200.0); // 大佬
    let mut m = Model { battle: Some(b), ..Default::default() };
    let account = m.battle.as_ref().unwrap().allies.players[0].account_id.clone().unwrap().parse().unwrap();
    let mut seen = std::collections::BTreeSet::new();
    let got = answer();
    let history = logged(&got);
    let days: Vec<Day> = got.answer.summary.days.keys().map(|k| Day::of(k)).collect();
    let pick = got.answer.summary.days.values().last().unwrap().rows.iter().find(|r| r.wo.is_some()).map(|r| Id::of(&r.id));
    let down = Got { answer: got.answer.clone(), down: true };
    let nolog = got.answer.battles.values().find(|b| !recent::openable(b)).unwrap().id.clone();
    let importing = Got { answer: recent::Answer { import: Some(recent::Import { phase: "fill".into(), done: 3, total: 42, waiting: vec![nolog] }), ..got.answer.clone() }, down: false };
    let mut drawn = Got { answer: got.answer.clone(), down: false };
    drawn.answer.portrait = portrait();
    let replayed = replayed();
    // and every text of the same pages and tips drawn in English: what still has Chinese in it lacks a line in lang.json
    let left = std::cell::RefCell::new(std::collections::BTreeSet::new());
    let english = |v: &View| View { prefs: Prefs { lang: Lang::En, ..v.prefs }, ..*v };
    let chinese = |p: &Page, tip: bool| {
        left.borrow_mut().extend(p.scene.items.iter().filter(|i| (i.id.0 == "tip") == tip).filter_map(|i| if let Kind::Text { text, .. } | Kind::Styled { text, .. } = &i.kind { Some(text) } else { None }).filter(|t| t.chars().any(|c| c >= '\u{2e80}')).cloned());
        crate::lang::set(Lang::Zh);
    };
    let mut look = |m: &Model| {
        let mut views: Vec<(Lists, View)> = [Tab::Focus, Tab::Roster, Tab::Numbers, Tab::History, Tab::Settings, Tab::Stats].into_iter().map(|tab| (lists(&got, &history), View { tab, open: Some((false, 0)), ..view() })).collect();
        for day in days.iter().map(|d| Some(*d)).chain([None]) {
            let stats = Stats { day, shown: day, pick, open: [true, true], ..Default::default() };
            views.push((lists(&got, &history), View { tab: Tab::Stats, stats, ..view() }));
        }
        let two_acc = recent::Account { id: 2_031_646_775, region: "ASIA".into(), name: "gabale".into() };
        views.push((Lists { account: Some(&two_acc), ..lists(&got, &history) }, View { tab: Tab::Stats, ..view() }));
        views.push((lists(&down, &history), View { tab: Tab::Stats, ..view() }));
        // 设置 after an update failed: the link over a mirror
        views.push((lists(&got, &history), View { tab: Tab::Settings, update: Update::Failed(crate::update::DOWN), ..view() }));
        views.push((lists(&got, &history), View { tab: Tab::Settings, pane: self::down(1e5), ..view() }));
        // a newer release found: 有新版 in the tab bar
        views.push((lists(&got, &history), View { update: Update::Found, ..view() }));
        views.push((lists(&importing, &history), View { tab: Tab::History, list: self::down(1e5), ..view() }));
        views.push((lists(&drawn, &history), View { tab: Tab::Stats, pane: self::down(1e5), ..view() }));
        // the end of a finished battle's page
        views.push((lists(&got, &history), View { tab: Tab::Focus, pane: self::down(1e5), ..view() }));
        views.push((Lists { playback: Some(&replayed), ..lists(&got, &history) }, View { tab: Tab::Focus, ..view() }));
        // 阵容 at the width that shows all its figures
        let width = |v: &View| if v.tab == Tab::Roster { 1060.0 } else { 840.0 };
        for (d, v) in views.into_iter().flat_map(|(d, v)| [440.0, 900.0].map(|h| (d, View { size: (width(&v), h), ..v }))) {
            chinese(&super::page(m, &d, &english(&v), &Flat), false);
            let p = super::page(m, &d, &v, &Flat);
            let mut asked = HashMap::new();
            for (r, key) in &p.tips {
                assert!(r.x >= 0.0 && r.y >= 0.0 && r.right() <= v.size.0 && r.bottom() <= v.size.1, "{key} {r:?}");
                seen.insert(*key);
                // its own words, all of them, inside the window: of each kind, the first few
                let n = asked.entry(*key).or_insert(0);
                *n += 1;
                if *n > 2 {
                    continue;
                }
                let over = View { tip: Some((r.x + 1.0, r.y + 1.0)), ..v };
                chinese(&super::page(m, &d, &english(&over), &Flat), true);
                let p = super::page(m, &d, &over, &Flat);
                let said: String = p.scene.items.iter().filter(|i| i.id.0 == "tip").filter_map(|i| if let Kind::Text { text, .. } = &i.kind { Some(text.as_str()) } else { None }).collect();
                let at = p.scene.rect(("tip", 1)).unwrap();
                assert!(if TIPS.contains_key(*key) { TIPS.values().any(|t| *t == said) } else { !said.is_empty() }, "{key}: {said}");
                assert!(at.x >= 0.0 && at.y >= 0.0 && at.right() <= v.size.0 && at.bottom() <= v.size.1, "{key} {at:?}");
            }
        }
    };
    look(&m);
    play(&mut m);
    let own = Own { with: 0.6, without: 0.4, target: 1e5, dealt: 2e4, division: true, even: Some(1.5e5) };
    let frame = m.frame.as_mut().unwrap();
    // the sample ends at 0.1%: no risk line is shown in a battle that is as good as lost
    (frame.own, frame.risk, frame.p) = (Some(own), Some(Risk { ours: 0.1, theirs: 0.2, after: 0.3 }), Some(0.5));
    frame.alerts = vec![Alert { account, ally: true, kind: "burst".into(), value: 52_000.0 }];
    // our first two in a division, he its 核心: a coloured tier slot, a division line, a 核心 tag
    let mate: i64 = m.battle.as_ref().unwrap().allies.players[1].account_id.clone().unwrap().parse().unwrap();
    use radar_core::live::divisions as div;
    frame.pulls = vec![div::PlayerPull { account, points: 9.0 }, div::PlayerPull { account: mate, points: 3.0 }];
    frame.divisions = vec![div::Division { ally: true, accounts: vec![mate, account], points: 16.0, record: Some(55.0), kind: div::Kind::Boss, core: Some(account) }];
    frame.zone_weights = vec![ZoneWeight { zone: 0, owner: "neutral".into(), if_ours: Some(0.1), if_theirs: Some(-0.1) }];
    m.did = vec![PlayerNow { account, damage: 9000.0, exact: true, sunk: Some(200.0), blame: Some((500.0, 60000.0)), xp: Some(331.0), usual_xp: Some(620.0), due: Some(52000.0), due_xp: Some(900.0), ratio: Some(0.27), band: Some(0), ..Default::default() }];
    m.swings = vec![Swing { to: 200.0, p0: 0.6, p1: 0.45, causes: vec![Cause { kind: "sink".into(), account: Some(account), ally: Some(true), zone: None, owner: None, hp: Some((0.7, 0.0)), seen: Some(true) }], score: vec![Some(300.0), Some(340.0)] }];
    look(&m);
    // the small window: under the two ships what even odds still take, 15 万 less the 2 万 dealt, and the first alert
    chinese(&mini(&m, &english(&View { size: MINI, ..view() }), &Flat), false);
    let small = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(["还得打 13.0万", "13%", "5.2万"].iter().all(|t| texts(&small).contains(t)) && texts(&small).iter().any(|t| t.starts_with("我方猛打 ")), "{:?}", texts(&small));
    // a new alert pulses its band for a moment; even odds made up turn the damage band gold
    let pulsing = |p: &Page| p.scene.items.iter().any(|i| matches!(i.kind, Kind::Fill { color, .. } if color.r == 1.0 && color.a > 0.0 && color.a < 1.0));
    let fresh = View { size: MINI, fx: Fx { alert: 0.1, ..Fx::default() }, ..view() };
    assert!(pulsing(&mini(&m, &fresh, &Flat)) && !pulsing(&small));
    m.frame.as_mut().unwrap().own.as_mut().unwrap().dealt = 1.6e5;
    let made = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(texts(&made).contains(&"107%") && made.scene.items.iter().any(|i| matches!(i.kind, Kind::Fill { color, .. } if color == GOLD)));
    m.frame.as_mut().unwrap().own.as_mut().unwrap().dealt = 2e4;
    m.frame.as_mut().unwrap().sec = Some(60.0);
    look(&m);
    m.past = Some((None, None));
    m.brief = got.answer.battles.values().find(|b| recent::openable(b)).cloned();
    m.review = Some(told());
    look(&m);
    // a ranked battle: its heads, the first ally's figures and, opened, his seasons
    let mut ranked = Model { battle: m.battle.clone(), ..Default::default() };
    {
        let b = ranked.battle.as_mut().unwrap();
        b.mode = "ranked".into();
        let line = RankLine { battles: 100.0, wins: 55.0, damage: 6e6, xp: 1.4e5 };
        let season = Season { name: "S24".into(), tier: Some(10), league: Some(1), best_rank: Some(3), battles: 35.0, wins: 19.0, damage: 2.1e6 };
        b.allies.players[0].ranked = Some(Ranked { solo: line, rank: line, ship: Some(RankBlend { win_rate: 52.0, damage: 61_000.0, xp: 1500.0, rank_battles: 8.0, solo_battles: 20.0 }), league: Some(League { league: 1, battles: 120.0, wins: 65.0 }), seasons: vec![season], eq: Some(RankEquiv { win_rate: Some(53.0), pr: Some(1450.0), score: Some(1500.0), ship_win_rate: Some(51.5), xp: Some(1100.0) }) });
    }
    look(&ranked);
    // the keyed tips, and those in their own words: rows, tags, chart marks, table heads
    let own = ["bar", "daily_win", "daily_wo", "day_tag", "group", "head", "lean_tile", "reason", "row", "scale"];
    let all: std::collections::BTreeSet<_> = TIPS.keys().map(String::as_str).chain(own).collect();
    assert_eq!(seen, all);
    let mut left = left.into_inner();
    // the languages' own names in 设置 are not translated
    left.retain(|t| !["简体中文", "繁體中文", "日本語"].contains(&t.as_str()));
    if let Some(out) = std::env::var_os("RADAR_LANG_LEFT") {
        let missed = crate::lang::MISSED.with_borrow(|m| m.iter().map(|t| format!("{}\n", t.replace('\n', "\\n"))).collect::<String>());
        std::fs::write(out, missed + "---- drawn ----\n" + &left.iter().map(|t| format!("{t}\n")).collect::<String>()).unwrap();
    }
    assert!(left.is_empty(), "{} texts still in Chinese in English (RADAR_LANG_LEFT=<file> writes them out): {left:#?}", left.len());
}

#[test]
fn a_low_tier_monster_has_his_account_numbers_marked() {
    let mut b = fixture();
    b.allies.players[0].flags.low_tier_monster = true;
    let m = Model { battle: Some(b), ..Default::default() };
    let opened = View { tab: Tab::Roster, open: Some((false, 0)), size: (840.0, 900.0), ..view() };
    let p = page(&m, &opened);
    assert!(texts(&p).contains(&"低级炸鱼怪"));
    assert_eq!(texts(&p).iter().filter(|t| **t == "(虚高)").count(), 2); // by the 总胜率 and the PR
    assert_eq!(p.tips.iter().filter(|t| t.1 == "inflated").count(), 2);
    // the mark after his ship's name as well, in any window
    let p = page(&m, &View { size: (720.0, 900.0), open: None, ..opened });
    assert!(texts(&p).contains(&"低级炸鱼怪") && !texts(&p).contains(&"(虚高)"));
}

#[test]
fn a_battle_logged_before_the_three_marks_still_opens() {
    let mut old: serde_json::Value = serde_json::from_str(BATTLE).unwrap();
    old["allies"]["players"][0]["flags"] = serde_json::json!({ "division_carried": false, "seal_club": true, "afk_bot": false });
    let m = Model { battle: Some(serde_json::from_value(old).unwrap()), ..Default::default() };
    let p = page(&m, &View { tab: Tab::Roster, open: Some((false, 0)), size: (840.0, 900.0), ..view() });
    assert!(texts(&p).contains(&"总胜率"));
    assert!(!texts(&p).iter().any(|t| ["新手", "转生", "低级炸鱼怪", "(虚高)", "炸鱼"].contains(t)), "{:?}", texts(&p));
}

#[test]
fn tips_break_between_words() {
    let wide = |t: &str| Flat.width(t, Style::face(()), 10.0, 400);
    assert_eq!(wrap("对局开始，1.20表示", 40.0, &wide), ["对局开", "始，1.20", "表示"]);
    assert_eq!(wrap("我方50%线", 35.0, &wide), ["我方50%", "线"]);
    assert_eq!(wrap("", 40.0, &wide), [""]);
}

/// Every text drawn, with the box the flat measure gives it, outside the tip.
fn boxes(p: &Page) -> Vec<(String, Rect)> {
    p.scene
        .items
        .iter()
        .filter(|i| i.id.0 != "tip")
        .filter_map(|i| match &i.kind {
            Kind::Text { text, x, y, align, size, weight, .. } if !text.trim().is_empty() => {
                let w = Flat.width(text, Style::face(()), *size, *weight);
                let left = match align {
                    Align::Left => *x,
                    Align::Center => x - w / 2.0,
                    Align::Right => x - w,
                };
                Some((text.clone(), Rect::new(left, *y, w, *size)))
            }
            _ => None,
        })
        .collect()
}
fn stats_at(w: f32, h: f32, stats: Stats, tab: Tab) -> Page {
    let got = answer();
    let history = logged(&got);
    super::page(&Model::default(), &lists(&got, &history), &View { tab, stats, size: (w, h), ..view() }, &Flat)
}

#[test]
fn the_stats_page_lays_out_at_every_width() {
    let got = answer();
    let days: Vec<Option<Day>> = std::iter::once(None).chain(got.answer.summary.days.keys().map(|k| Some(Day::of(k)))).collect();
    for (w, h) in [(720.0, 3000.0), (840.0, 3000.0), (1000.0, 3000.0), (720.0, 440.0)] {
        for (day, tab) in days.iter().map(|d| (*d, Tab::Stats)).chain([(None, Tab::History)]) {
            let stats = Stats { day, shown: day, open: [true, true], ..Default::default() };
            let p = stats_at(w, h, stats, tab);
            let b = boxes(&p);
            for (i, (t, r)) in b.iter().enumerate() {
                // nothing pokes out of the right pane, and no two texts of a line run into each other
                if r.x >= SIDE {
                    assert!(r.x >= SIDE + 26.0 - 0.5 && r.right() <= w - 26.0 + 0.5, "{w}x{h} {day:?} {tab:?}: {t} {r:?}");
                }
                for (u, s) in &b[i + 1..] {
                    let same_line = (r.y - s.y).abs() < 4.0 && r.x >= SIDE && s.x >= SIDE;
                    let overlap = r.x < s.right() - 0.5 && s.x < r.right() - 0.5;
                    assert!(!(same_line && overlap), "{w}x{h} {day:?} {tab:?}: {t} {r:?} runs into {u} {s:?}");
                }
            }
            assert!(p.hits.iter().all(|(r, _)| r.x >= 0.0 && r.right() <= w + 0.5 && r.y >= 0.0 && r.bottom() <= h + 0.5));
        }
    }
}

/// The answer with its latest day made of `n` battles a quarter of an hour apart from 15:00: the rooms lean every way,
/// every seventh battle has no WG偏心率, and every third is lost.
pub(crate) fn long_day(n: usize) -> Got {
    let mut got = answer();
    let card = got.answer.summary.days.values_mut().next_back().unwrap();
    let like = card.rows.iter().find(|r| recent::openable(r)).unwrap().clone();
    let wo = [0.28, 0.62, 0.5, 0.41, 0.74, 0.12, 0.57, 0.33, 0.91];
    let at = |i: usize| (15 + i / 4, 15 * (i % 4));
    card.rows = (0..n).map(|i| recent::Brief { id: format!("20261211_{:02}{:02}00", at(i).0, at(i).1), t: format!("{:02}:{:02}", at(i).0, at(i).1), wo: (i % 7 != 6).then_some(wo[i % 9]), win: u8::from(i % 3 != 1), ..like.clone() }).collect();
    card.wo_n = card.rows.iter().filter(|r| r.wo.is_some()).count() as u32;
    got
}

#[test]
fn a_day_is_two_rows_of_tiles_read_from_the_oldest_battle() {
    for (n, w, lines) in [(11, 840.0, 1), (33, 840.0, 2), (33, 720.0, 3), (1, 840.0, 1)] {
        let got = long_day(n);
        let latest = Some(Day::of(got.answer.summary.days.keys().last().unwrap()));
        let rows = &got.answer.summary.days.values().last().unwrap().rows;
        let p = super::page(&Model::default(), &lists(&got, &[]), &View { tab: Tab::Stats, stats: Stats { day: latest, shown: latest, ..Default::default() }, size: (w, 3000.0), ..view() }, &Flat);
        let (t, b) = (texts(&p), boxes(&p));
        // the table's narrow column head is 分房 as well
        let head = usize::from(t.iter().any(|x| *x == "评价"));
        assert_eq!(["分房", "结果"].map(|s| t.iter().filter(|x| **x == s).count()), [lines + head, lines], "{n} at {w}");
        // a column a battle, in time order from the left, a later line under an earlier one
        let cols: Vec<(Rect, Id)> = p.hits.iter().filter_map(|(r, h)| if let Hit::Pick(id) = h { Some((*r, *id)) } else { None }).collect();
        // `boxes` puts a text's top at the middle of its line
        let inside = |r: &Rect| cols.iter().find(|c| c.0.y <= r.y && r.y <= c.0.bottom() && c.0.x <= r.x + r.w / 2.0 && r.x + r.w / 2.0 <= c.0.right());
        let count = |s: &str| b.iter().filter(|(text, r)| text == s && inside(r).is_some()).count();
        assert_eq!(cols.iter().map(|c| c.1).collect::<Vec<_>>(), rows.iter().map(|r| Id::of(&r.id)).collect::<Vec<_>>());
        assert!(cols.windows(2).all(|c| if c[1].0.y == c[0].0.y { c[1].0.x >= c[0].0.right() - 0.01 } else { c[1].0.y > c[0].0.bottom() && c[1].0.x < c[0].0.x }), "{n} at {w}");
        assert!(cols.iter().all(|c| f64::from(c.0.w) >= recent::TILE_MIN && c.0.right() <= w - 26.0));
        // each has its room, its result and, where the result went against the room, the word for that
        for s in ["−44", "+24", "0", "–"] {
            assert_eq!(count(s), rows.iter().filter(|r| recent::wind_text(r.wo) == s).count(), "{s}: {n} at {w}");
        }
        for s in ["翻盘", "翻车"] {
            assert_eq!(count(s), rows.iter().filter(|r| recent::upset(r) == Some(s)).count(), "{s}: {n} at {w}");
        }
        // no number runs out of its tile, and the two ends of the time axis do not meet
        assert!(b.iter().filter_map(|(_, r)| Some((r, inside(r)?))).all(|(r, c)| c.0.x <= r.x && r.right() <= c.0.right()), "{n} at {w}");
        let end = |s: &str| b.iter().find(|(text, _)| text.contains(s)).unwrap().1;
        assert!(end("最早").right() < end("最新").x && t.contains(&"15:00 最早") && t.contains(&format!("最新 {}", rows[n - 1].t).as_str()), "{n} at {w}");
    }
}

#[test]
fn unfolding_a_table_moves_no_column() {
    let latest = Some(Day::of(answer().answer.summary.days.keys().last().unwrap()));
    let xs = |open: bool| {
        let p = stats_at(840.0, 3000.0, Stats { day: latest, shown: latest, open: [open; 2], ..Default::default() }, Tab::Stats);
        let mut v: Vec<(String, i32)> = boxes(&p).into_iter().filter(|(_, r)| r.x >= SIDE).map(|(t, r)| (t, (r.x * 10.0).round() as i32)).collect();
        v.sort();
        v.dedup();
        v
    };
    let (folded, open) = (xs(false), xs(true));
    // every text of the folded page is where it is once unfolded
    let moved: Vec<_> = folded.iter().filter(|f| !f.0.starts_with("展开全部") && !open.contains(f)).collect();
    assert!(moved.is_empty(), "{moved:?}");
}

#[test]
fn a_folded_table_shows_half_a_row_and_scrolls() {
    let latest = Some(Day::of(answer().answer.summary.days.keys().last().unwrap()));
    let p = stats_at(840.0, 3000.0, Stats { day: latest, shown: latest, ..Default::default() }, Tab::Stats);
    let (rows, ships) = (p.rows.unwrap(), p.ships.unwrap());
    assert_eq!((rows.area.h, ships.area.h), (234.0, 187.0));
    assert!(rows.content > rows.area.h && ships.content > ships.area.h);
    let p = stats_at(720.0, 440.0, Stats { day: latest, shown: latest, ..Default::default() }, Tab::Stats);
    assert_eq!((p.rows.unwrap().area.h, p.ships.unwrap().area.h), (126.0, 119.0));
    let open = stats_at(840.0, 3000.0, Stats { day: latest, shown: latest, open: [true; 2], ..Default::default() }, Tab::Stats);
    assert!(open.rows.is_none() && open.ships.is_none() && texts(&open).iter().filter(|t| **t == "收起 ▴").count() == 4);
}

#[test]
fn the_stats_page_keeps_the_window_at_one_height() {
    let latest = Some(Day::of(answer().answer.summary.days.keys().last().unwrap()));
    // folded or unfolded, a day or the total: the window stays, the page scrolls
    for (day, open) in [(None, false), (latest, false), (latest, true)] {
        let p = stats_at(840.0, STATS_H, Stats { day, shown: day, open: [open; 2], ..Default::default() }, Tab::Stats);
        assert_eq!(p.wanted, STATS_H);
        assert!(p.pane.unwrap().content + NAV > STATS_H);
    }
    // little to show: no taller than it needs
    let empty = Got { answer: recent::Answer::default(), down: false };
    let p = super::page(&Model::default(), &lists(&empty, &[]), &View { tab: Tab::Stats, size: (840.0, 440.0), ..view() }, &Flat);
    assert_eq!(p.wanted, 440.0);
}

#[test]
fn the_history_sets_its_three_chances_apart() {
    for w in [720.0, 800.0, 840.0, 1000.0, 1100.0] {
        let p = stats_at(w, 440.0, Stats::default(), Tab::History);
        let text = |t: &str| p.scene.items.iter().find_map(|i| if let Kind::Text { text, x, align, .. } = &i.kind { (text == t).then_some((*x, *align)) } else { None });
        let head = |c| text(recent::head(c, f64::from(w - SIDE - 26.0))).unwrap().0;
        // the band: the card's white, then the band, both as tall
        let fills: Vec<Rect> = p.scene.items.iter().filter_map(|i| if let Kind::Fill { rect, .. } = &i.kind { Some(*rect) } else { None }).collect();
        let band = fills.iter().find(|r| r.h > 100.0 && r.right() > head(recent::Col::P5) && r.x > SIDE + 100.0).unwrap();
        // the heads of the three end inside it, 伤害 right of it, and the day's count left of it
        for c in [recent::Col::Wo, recent::Col::Margin, recent::Col::P5] {
            assert!(band.x < head(c) && head(c) < band.right(), "{w}");
        }
        assert!(text("伤害").is_none_or(|t| t.0 > band.right() + 20.0), "{w}");
        let counts = p.scene.items.iter().find_map(|i| if let Kind::Text { text, x, .. } = &i.kind { text.contains(" 场 · ").then_some(*x) } else { None }).unwrap();
        assert!(counts < band.x, "{w}");
    }
}

#[test]
fn the_history_lists_every_battle_by_day() {
    let got = answer();
    let mut history = logged(&got);
    // one the app logged that /recent does not know: it still opens
    let mut extra = history[0].clone();
    extra.id = "20261212_041500".into();
    extra.battle.date_time = "12.12.2026 04:15:00".into();
    history.insert(0, extra);
    let d = lists(&got, &history);
    let days = history::hist_rows(&d);
    assert_eq!(days.iter().map(|d| d.1.len()).sum::<usize>(), got.answer.battles.len() + 1);
    assert_eq!(days[0].1[0].brief.id, "20261212_041500");
    assert!(days[0].1[0].logged && days[0].1[0].brief.v.is_empty() && days[0].0 == "2026-12-11");
    let p = super::page(&Model::default(), &d, &View { tab: Tab::History, size: (840.0, 700.0), ..view() }, &Flat);
    assert!(p.hits.iter().any(|h| h.1 == Hit::Open(Id::of("20261212_041500"))));
    assert!(p.hits.iter().any(|h| matches!(h.1, Hit::DayLink(_))));
    // battles the app did not log cannot be opened
    let nolog = got.answer.battles.values().find(|b| !recent::openable(b)).unwrap();
    let p = super::page(&Model::default(), &d, &View { tab: Tab::History, size: (840.0, 700.0), list: down(1e5), ..view() }, &Flat);
    assert!(!p.hits.iter().any(|h| h.1 == Hit::Open(Id::of(&nolog.id))));
    // the list scrolls in its own region, the day at its top keeps its heading
    assert_eq!(p.list.unwrap().area.h, 489.0);
    assert!(texts(&p).iter().any(|t| t.starts_with("12-10")));
}

#[test]
fn an_opened_battle_says_why_first() {
    let got = answer();
    let b = got.answer.battles.values().find(|b| recent::openable(b) && b.v == "feast").unwrap().clone();
    let m = Model { battle: Some(fixture()), past: Some((Some(Outcome::Win), Some(900.0))), brief: Some(b), ..Default::default() };
    let history = logged(&got);
    let v = View { tab: Tab::Focus, from: Tab::Stats, size: (840.0, 900.0), ..view() };
    let p = super::page(&m, &lists(&got, &history), &v, &Flat);
    let t = texts(&p);
    assert!(["← 战绩", "吃肉局", "击杀", "队内经验", "剩余船数", "历史"].iter().all(|w| t.contains(w)) && !t.contains(&"战绩"), "{t:?}");
    // whom to fear is of no use once it is over (user, 2026-12-13: "这里就不显示小心了")
    assert!(!t.contains(&"硬茬") && !t.contains(&"突破口") && !t.contains(&"赛后复盘"));
}

/// What the server tells of a finished battle, here of the sample battle's first ally and first enemy.
pub(crate) fn told() -> crate::review::Review {
    let b = fixture();
    let (a, e) = (b.allies.players[0].account_id.clone().unwrap(), b.enemies.players[0].account_id.clone().unwrap());
    let text = r#"{"result":"win","settled":true,"decided":2,"against":0,
        "stages":[{"from":0,"to":420,"p0":0.64,"p1":0.09,"lost":[4,2]},{"from":420,"to":780,"p0":0.09,"p1":0.42,"lost":[3,5]},{"from":780,"to":1200,"p0":0.42,"p1":0.78,"lost":[3,4]}],
        "classes":[{"kind":"Cruiser","damage":[20651,144750],"alive":[650,1012],"won":false},{"kind":"Destroyer","damage":[9,9],"alive":[9,9],"won":null}],
        "sunk":{"sec":300,"before":0.5,"low":0.3},
        "delivered":{"ours":[3,3],"theirs":[2,3],"wasted":[E,false,0.75]},
        "own":{"damage":[197404,109911],"xp":[1694,1200],"hit":[0.38,0.3],"life":[1200,700]},
        "moments":[{"kind":"spot","sec":null,"account":A,"ally":true,"value":100386,"span":null,"zone":null},{"kind":"zone","sec":200,"account":null,"ally":false,"value":120,"span":200,"zone":1},
                   {"kind":"streak","sec":742,"account":E,"ally":false,"value":3,"span":240,"zone":null},{"kind":"new","sec":1,"account":A,"ally":true,"value":1,"span":null,"zone":null}],
        "best":[{"account":A,"ally":true,"damage":85310,"xp":1340,"ratio":1.56,"band":5}],"blamed":[]}"#;
    serde_json::from_str(&text.replace('A', &a).replace('E', &e)).unwrap()
}

fn portrait() -> crate::review::Portrait {
    serde_json::from_str(r#"{"losses":31,"lost_in":[10,13,8],"turned":[["3530471152",3,1],["3552524080",7,2]],"maps":[["34_OC_islands",40,19],["45_Zigzag",30,15]]}"#).unwrap()
}

#[test]
fn the_stats_page_ends_with_the_portrait_of_all_records() {
    let (mut got, v) = (answer(), View { tab: Tab::Stats, size: (840.0, 3000.0), ..view() });
    let history = logged(&got);
    let said = |got: &Got, v: &View| texts(&super::page(&Model::default(), &lists(got, &history), v, &Flat)).iter().map(|t| t.to_string()).collect::<Vec<_>>();
    // nothing to say yet: no card
    assert!(!said(&got, &v).contains(&"长期画像".to_string()));
    got.answer.portrait = portrait();
    let t = said(&got, &v);
    assert!(["长期画像", "输局最常输在中盘", "有记录的 31 场输局：开局 10 · 中盘 13 · 收官 8", "42%", "33%", "岛屿 赢得最少", "48%"].iter().all(|w| t.contains(&w.to_string())), "{t:?}");
    assert!(t.iter().any(|w| w.starts_with("逆风局 ") && w.ends_with(" 最能翻")) && t.iter().any(|w| w.contains(" 3局赢1 · ") && w.ends_with(" 7局赢2")), "{t:?}");
    assert!(t.iter().position(|w| w == "单船数据") < t.iter().position(|w| w == "长期画像"));
    // it is of all the records: not under one day
    let day = Day::of(got.answer.summary.days.keys().last().unwrap());
    let t = said(&got, &View { stats: Stats { day: Some(day), shown: Some(day), ..Default::default() }, ..v });
    assert!(!t.contains(&"长期画像".to_string()));
    // too few lost battles say nothing of where they are lost
    got.answer.portrait = crate::review::Portrait { losses: 4, lost_in: [4, 0, 0], ..Default::default() };
    assert!(!said(&got, &v).contains(&"长期画像".to_string()));
}

#[test]
fn a_finished_battle_is_told_again_under_its_swings() {
    let got = answer();
    let brief = got.answer.battles.values().find(|b| recent::openable(b) && b.v == "feast").unwrap().clone();
    let mut m = Model { battle: Some(fixture()), past: Some((Some(Outcome::Win), Some(1200.0))), brief: Some(brief), review: Some(told()), ..Default::default() };
    let history = logged(&got);
    let v = View { tab: Tab::Focus, from: Tab::Stats, size: (840.0, 2000.0), ..view() };
    let p = super::page(&m, &lists(&got, &history), &v, &Flat);
    let t = texts(&p);
    let at = |w: &str| t.iter().position(|x| *x == w).unwrap_or_else(|| panic!("{w} in {t:?}"));
    // top to bottom: the verdict, the analysis with its three stages, the moments, then who stood out beside who is to blame
    let order = ["吃肉局", "赛后复盘", "开局", "中盘", "收官", "开局掉了55个点，收官翻回来", "巡洋线输了", "你 5:00 沉没，当时胜率 50%", "我方前3都打出来了，敌方兑现2个", "伤害是这条船平时的 1.8 倍", "精彩瞬间", "侦察尖兵", "关键占点", "接连击沉", "超常发挥", "战犯", "×1.6", "暂无"];
    assert!(order.windows(2).all(|w| at(w[0]) < at(w[1])), "{t:?}");
    assert!(["−55", "+33", "+36", "沉 4 : 2", "64→9%", "全场", "10.0万", "拿下B点，之后进账", "120 分", "Player_03 · 4分钟连沉", "3 条", "平时 11.0万 · 经验 1200 · 命中 30% · 存活 11:40", "8.5万 · 1340经验"].iter().all(|w| t.contains(w)), "{t:?}");
    // a kind this build does not know is left out; the window stops growing and the pane scrolls
    assert!(!t.contains(&"0:01"));
    assert_eq!(super::page(&m, &lists(&got, &history), &View { size: (840.0, 440.0), ..v }, &Flat).wanted, super::STATS_H);

    // before the results are in nobody has been judged; and a battle of which nothing could be worked out says nothing
    m.review = Some(crate::review::Review { settled: false, best: Vec::new(), ..told() });
    let t = super::page(&m, &lists(&got, &history), &v, &Flat);
    assert!(texts(&t).contains(&"精彩瞬间") && !texts(&t).contains(&"超常发挥") && !texts(&t).contains(&"战犯"));
    for nothing in [Default::default(), crate::review::Review { settled: true, ..Default::default() }] {
        m.review = Some(nothing);
        let t = super::page(&m, &lists(&got, &history), &v, &Flat);
        assert!(!["赛后复盘", "精彩瞬间", "超常发挥"].iter().any(|w| texts(&t).contains(w)));
    }
    // an old log that kept nobody's sinking does not say that nobody sank
    let mut old = told();
    old.stages.iter_mut().for_each(|s| s.lost = None);
    m.review = Some(old);
    let t = super::page(&m, &lists(&got, &history), &v, &Flat);
    assert!(texts(&t).contains(&"13–20分") && !texts(&t).iter().any(|w| w.contains('沉') && !w.contains("沉没") && !w.contains("连沉") && !w.contains("击沉")), "{:?}", texts(&t));
    // the live battle that has just ended is told the same way
    let mut live = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut live);
    let mut end: Frame = serde_json::from_str(include_str!("../../../../ui/fixtures/live-watch-sample.jsonl").lines().last().unwrap()).unwrap();
    (end.clock, end.live.p) = (end.clock + 1.0, None);
    live.add(end);
    live.review = Some(told());
    let t = page(&live, &View { size: (840.0, 2000.0), ..view() });
    assert!(live.ended && texts(&t).contains(&"赛后复盘") && !texts(&t).contains(&"硬茬"), "{:?}", texts(&t));
}

#[test]
fn only_a_hidden_profile_shows_what_was_seen_of_him() {
    let mut b = fixture();
    let seen = Seen { n: 3, pct: 0.3, pr: None };
    assert_eq!(b.enemies.players[2].status, "hidden");
    assert_eq!(b.allies.players[3].status, "hidden");
    assert_eq!(b.allies.players[0].status, "ready");
    b.enemies.players[2].seen = Some(seen.clone());
    b.allies.players[0].seen = Some(seen);

    assert_eq!(b.enemies.players[2].seen_text(true).as_deref(), Some("见3局 前30%"));
    assert_eq!(b.enemies.players[2].seen_text(false).as_deref(), Some("见过 3 局 · 队内经验前 30%"));
    assert_eq!(b.allies.players[0].seen_text(true), None);
    assert_eq!(b.allies.players[0].seen_text(false), None);
    assert_eq!(b.allies.players[3].seen_text(true), None);

    let mut back = b.enemies.players[2].clone();
    back.seen.as_mut().unwrap().pct = 0.8;
    assert_eq!(back.seen_text(true).as_deref(), Some("见3局 后20%"));
    assert_eq!(back.seen_text(false).as_deref(), Some("见过 3 局 · 队内经验后 20%"));
    back.seen.as_mut().unwrap().pct = 0.0;
    assert_eq!(back.seen_text(true).as_deref(), Some("见3局 前1%"));
    back.seen.as_mut().unwrap().pct = 1.0;
    assert_eq!(back.seen_text(true).as_deref(), Some("见3局 后1%"));
    // with an estimated PR, to tens
    back.seen.as_mut().unwrap().pr = Some(SeenPr { estimate: 1184.6, low: 701.0, high: 1546.0 });
    assert_eq!(back.seen_text(true).as_deref(), Some("约1,180"));
    assert_eq!(back.seen_text(false).as_deref(), Some("预估 PR 1,180(700–1,550) · 见过 3 局 · 队内经验后 1%"));

    let m = Model { battle: Some(b), ..Default::default() };
    // where his figures would be; the centre says 隐藏 for both hidden players
    let roster = View { tab: Tab::Roster, size: (1060.0, 900.0), ..view() };
    let p = page(&m, &roster);
    let t = texts(&p);
    assert_eq!(t.iter().filter(|s| **s == "见3局 前30%").count(), 1, "{t:?}");
    assert_eq!(t.iter().filter(|s| **s == "隐藏").count(), 2, "{t:?}");
    assert_eq!(p.tips.iter().filter(|tip| tip.1 == "seen").count(), 1);

    // no room for the figures: the opened player tells it
    let narrow = page(&m, &View { size: (840.0, 900.0), ..roster });
    assert!(!texts(&narrow).contains(&"见3局 前30%"));
    assert_eq!(texts(&narrow).iter().filter(|s| **s == "隐藏").count(), 2);

    let open = page(&m, &View { open: Some((true, 2)), ..roster });
    // an estimated PR stands where a score would
    let mut guessed = m.battle.clone().unwrap();
    guessed.enemies.players[2].seen.as_mut().unwrap().pr = Some(SeenPr { estimate: 1184.6, low: 701.0, high: 1546.0 });
    let p = page(&Model { battle: Some(guessed), ..Default::default() }, &View { size: (840.0, 900.0), ..roster });
    assert!(texts(&p).contains(&"约1,180") && p.tips.iter().any(|tip| tip.1 == "seen"));
    assert!(texts(&open).contains(&"隐藏战绩 · 见过 3 局 · 队内经验前 30%"));
    assert_eq!(open.tips.iter().filter(|tip| tip.1 == "seen").count(), 2);
}

#[test]
fn the_compact_roster_keeps_two_lines_for_the_key_players_only() {
    let m = Model { battle: Some(fixture()), ..Default::default() };
    let full = View { tab: Tab::Roster, size: (1060.0, 900.0), ..view() };
    let compact = View { prefs: Prefs { compact: true, ..full.prefs }, ..full };
    let rows = |v: &View| page(&m, v).hits.into_iter().filter_map(|(r, h)| matches!(h, Hit::Player(..)).then_some((h, r.h))).collect::<Vec<_>>();
    // the pill is there on the roster only
    assert!(page(&m, &full).hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::Compact)));
    assert!(!page(&m, &View { tab: Tab::Focus, ..full }).hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::Compact)));
    assert!(rows(&full).iter().all(|r| r.1 == 46.0));
    let b = m.battle.as_ref().unwrap();
    let player = |h: Hit| match h {
        Hit::Player(enemy, i) => &if enemy { &b.enemies } else { &b.allies }.players[i],
        _ => unreachable!(),
    };
    let short = rows(&compact);
    assert!(short.iter().any(|r| r.1 == 26.0) && short.iter().any(|r| r.1 == 46.0), "{short:?}");
    let mut blue = 0;
    for (h, height) in short {
        let p = player(h);
        // no frame here, so no pull: the key ones are the user, the marked and those scored blue and up
        let scored = p.score.is_some_and(|s| s >= 1750.0) && p.overall.is_some();
        blue += usize::from(scored && super::roster::tags_of(p).is_empty());
        assert_eq!(height == 46.0, p.is_self || !super::roster::tags_of(p).is_empty() || scored, "{}", p.name);
    }
    assert!(blue > 0, "the sample has a blue score with no mark");
}

#[test]
fn a_mark_with_no_room_beside_the_ship_goes_after_the_name() {
    let mut b = fixture();
    let p = &mut b.allies.players[0];
    // a 3-character ship keeps 45 of the ~98 the names have; 不如脚本 takes 55
    (p.ship.id, p.ship.name, p.score) = ("no-such-ship".into(), "莫斯科".into(), Some(600.0));
    (p.flags.novice, p.flags.afk_bot) = (false, false);
    assert!(p.overall.is_some() && super::roster::tags_of(p) == ["不如脚本"]);
    // a battle under way: its centre figure is 12 wider, which leaves the names ~90 at 1060
    let m = Model { battle: Some(b), did: vec![crate::battle::PlayerNow { account: 1, ..Default::default() }], ..Default::default() };
    let roster = View { tab: Tab::Roster, size: (1060.0, 900.0), ..view() };
    let p = page(&m, &roster);
    // the ship is drawn styled, so the name is what the mark is checked against: on its line, after it, the name cut
    let name = m.battle.as_ref().unwrap().allies.players[0].name.clone();
    let find = |f: &dyn Fn(&str) -> bool| boxes(&p).into_iter().find(|b| f(&b.0)).unwrap_or_else(|| panic!("{:?}", texts(&p))).1;
    let (name, mark) = (find(&|t| t.ends_with('…') && name.starts_with(t.trim_end_matches('…'))), find(&|t| t == "不如脚本"));
    assert!((mark.y - name.y).abs() < 4.0 && mark.x > name.x + name.w, "{name:?} {mark:?}");
}

#[test]
fn replay_import_shows_progress_waiting_and_imported_tip() {
    assert!(!fixture().imported);
    let mut raw: serde_json::Value = serde_json::from_str(BATTLE).unwrap();
    raw["imported"] = serde_json::json!(true);
    assert!(serde_json::from_value::<Battle>(raw).unwrap().imported);

    let got = answer();
    let mut history = logged(&got);
    let waiting: Vec<String> = got.answer.battles.values().rev().filter(|b| !recent::openable(b)).take(2).map(|b| b.id.clone()).collect();
    let importing = Got {
        answer: recent::Answer {
            syncing: true,
            sync: Some(recent::Sync { done: 10, total: 20 }),
            import: Some(recent::Import { phase: "fill".into(), done: 3, total: 42, waiting: waiting.clone() }),
            ..got.answer.clone()
        },
        down: false,
    };
    let parsing = Got {
        answer: recent::Answer {
            import: Some(recent::Import { phase: "parse".into(), done: 3, total: 42, waiting: vec![] }),
            ..importing.answer.clone()
        },
        down: false,
    };

    // 设置: idle has Hit::Import + idle copy; importing has no Hit::Import + progress copy
    let idle = super::page(&Model::default(), &lists(&got, &history), &View { tab: Tab::Settings, size: (840.0, 1000.0), ..view() }, &Flat);
    assert_eq!(idle.hits.iter().filter(|h| h.1 == Hit::Import).count(), 1);
    assert!(["导入录像", "补近 30 天的历史 ›"].iter().all(|t| texts(&idle).contains(t)));
    let busy = super::page(&Model::default(), &lists(&importing, &history), &View { tab: Tab::Settings, size: (840.0, 1000.0), ..view() }, &Flat);
    assert_eq!(busy.hits.iter().filter(|h| h.1 == Hit::Import).count(), 0);
    assert!(texts(&busy).contains(&"正在导入（3 / 42）") && !texts(&busy).contains(&"补近 30 天的历史 ›"));

    // 战绩 & 历史 notice: import replaces sync_line for both phases
    for tab in [Tab::Stats, Tab::History] {
        let p = super::page(&Model::default(), &lists(&parsing, &history), &View { tab, ..view() }, &Flat);
        assert!(p.spinning && texts(&p).contains(&"正在导入（3 / 42）：在读录像。"));
        let p = super::page(&Model::default(), &lists(&importing, &history), &View { tab, ..view() }, &Flat);
        assert!(p.spinning && texts(&p).contains(&"正在导入（3 / 42）：战绩已补全，胜率在后台补算。"));
    }

    // 历史: hist_rows marks exact waiting ids and imported battle
    let imported_id = history.last().unwrap().id.clone();
    history.last_mut().unwrap().battle.imported = true;
    let d = lists(&importing, &history);
    let rows = history::hist_rows(&d);
    let got_waiting: Vec<String> = rows.iter().flat_map(|(_, es)| es).filter(|e| e.waiting).map(|e| e.brief.id.clone()).collect();
    let got_imported: Vec<String> = rows.iter().flat_map(|(_, es)| es).filter(|e| e.imported).map(|e| e.brief.id.clone()).collect();
    assert_eq!(got_waiting, waiting);
    assert_eq!(got_imported, vec![imported_id.clone()]);

    // rendered at 720, 840, 1000: two 待补 marks, no text overlap, tip on 待补 and imported note on imported row
    for w in [720.0, 840.0, 1000.0] {
        let v = View { tab: Tab::History, list: down(1e5), size: (w, 700.0), ..view() };
        let p = super::page(&Model::default(), &d, &v, &Flat);
        assert_eq!(texts(&p).iter().filter(|t| **t == "待补").count(), 2, "{w}");
        assert_eq!(p.tips.iter().filter(|t| t.1 == "hist_waiting").count(), 2, "{w}");
        let b = boxes(&p);
        for (i, (t, r)) in b.iter().enumerate() {
            if r.x >= SIDE {
                assert!(r.x >= SIDE + 26.0 - 0.5 && r.right() <= w - 26.0 + 0.5, "{w}: {t} {r:?}");
            }
            for (u, s) in &b[i + 1..] {
                let same_line = (r.y - s.y).abs() < 4.0 && r.x >= SIDE && s.x >= SIDE;
                let overlap = r.x < s.right() - 0.5 && s.x < r.right() - 0.5;
                assert!(!(same_line && overlap), "{w}: {t} {r:?} runs into {u} {s:?}");
            }
        }
    }

    let v = View { tab: Tab::History, list: down(1e5), size: (840.0, 700.0), ..view() };
    let p = super::page(&Model::default(), &d, &v, &Flat);
    let wait_r = p.tips.iter().find(|t| t.1 == "hist_waiting").unwrap().0;
    let tip_of = |x: f32, y: f32| -> String {
        let p = super::page(&Model::default(), &d, &View { tip: Some((x, y)), ..v }, &Flat);
        p.scene.items.iter().filter(|i| i.id.0 == "tip").filter_map(|i| if let Kind::Text { text, .. } = &i.kind { Some(text.as_str()) } else { None }).collect()
    };
    assert_eq!(tip_of(wait_r.x + 1.0, wait_r.y + 1.0), TIPS["hist_waiting"]);
    let imp_r = p.hits.iter().find(|h| h.1 == Hit::Open(Id::of(&imported_id))).unwrap().0;
    assert!(tip_of(imp_r.x + 10.0, imp_r.y + 10.0).ends_with("事后补算，用的是现在的战绩"));
    let plain_r = p.hits.iter().find(|h| matches!(h.1, Hit::Open(id) if id != Id::of(&imported_id))).unwrap().0;
    assert!(!tip_of(plain_r.x + 10.0, plain_r.y + 10.0).contains("事后补算"));
}

#[test]
fn settings_tell_the_version_and_a_newer_release_has_its_window() {
    use crate::update::{BROKEN, DOWN, running};
    let r: crate::update::Release = serde_json::from_value(serde_json::json!({"version": "9.9.9", "exe": "radar-app.exe", "size": 8_000_000, "sha256": "", "notes": ["修了一个问题", "加了自动更新"], "sig": ""})).unwrap();
    let at = |d: Lists, update: Update| super::page(&Model::default(), &d, &View { tab: Tab::Settings, size: (840.0, 700.0), update, ..view() }, &Flat);
    let (none, found) = (Lists::default(), Lists { release: Some(&r), ..Lists::default() });
    let row = |d: Lists, update: Update| texts(&at(d, update)).iter().find_map(|t| t.strip_prefix(&format!("v{} · ", running()))).map(str::to_owned).unwrap();
    assert_eq!([row(none, Update::Idle), row(none, Update::Checking), row(none, Update::Latest), row(none, Update::Failed(DOWN))], ["点一下检查 ›", "正在检查 ›", "已是最新 ›", "连不上更新服务器 ›"]);
    assert_eq!(row(found, Update::Found), "有新版 v9.9.9 ›");
    let p = at(none, Update::Latest);
    assert!(texts(&p).contains(&"自动更新") && p.hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::Update)) && p.hits.iter().any(|h| h.1 == Hit::Check));
    assert!(serde_json::from_str::<Prefs>("{}").unwrap().update, "a settings file from before the choice: on");
    // the window: what changed and the two answers, and nothing else answers
    let p = at(found, Update::Asking);
    assert!(["发现新版本 v9.9.9", "修了一个问题", "加了自动更新", "立即更新", "以后再说"].iter().all(|t| texts(&p).contains(t)));
    assert_eq!((p.hits.iter().map(|h| h.1).collect::<Vec<_>>(), p.tips.len()), (vec![Hit::UpdateNow, Hit::UpdateLater], 0));
    let p = at(found, Update::Loading(4_000_000));
    assert!(texts(&p).contains(&"正在下载 4.0 / 8.0 MB") && p.hits.is_empty());
    let p = at(found, Update::Broken(BROKEN));
    assert!(texts(&p).contains(&BROKEN) && p.hits.iter().map(|h| h.1).eq([Hit::UpdateLater, Hit::Manual]));
    // once an update failed, 设置 offers the newest exe over a mirror beside the GitHub link; not before
    let manual = |update| at(none, update).hits.iter().filter(|h| h.1 == Hit::Manual).count();
    assert_eq!([manual(Update::Failed(DOWN)), manual(Update::Latest), manual(Update::Idle)], [1, 0, 0]);
    let p = at(none, Update::Failed(DOWN));
    let link = p.hits.iter().find(|h| h.1 == Hit::Manual).unwrap().0;
    assert!(texts(&p).contains(&"从加速站下载新版") && p.hits.iter().any(|h| h.1 == Hit::GitHub));
    assert_eq!(p.hits.iter().find(|h| h.0.contains(link.x + link.w / 2.0, link.y + 24.0)).map(|h| h.1), Some(Hit::Manual));
    assert!(p.tips.iter().rev().find(|t| t.0.contains(link.x + link.w / 2.0, link.y + 24.0)).is_some_and(|t| t.1 == "set_manual"));
    // nothing found, nothing to ask about
    assert!(at(none, Update::Asking).hits.len() > 2);
    // the small window only says so
    let small = |update| texts(&mini(&Model::default(), &View { size: MINI, update, ..view() }, &Flat)).contains(&"有新版，还原后更新");
    assert!(small(Update::Found) && !small(Update::Latest));
}

#[test]
fn roster_pull_blocks_cover_names_with_dark_ink_on_light_bands() {
    use radar_core::live::divisions::PlayerPull;
    let b = fixture();
    let id = |p: &Player| p.account_id.as_ref().unwrap().parse::<i64>().unwrap();
    // 0: ally[0] red (-10, alive, 2-line), 1: ally[4] grey (+0.5, alive, compact 1-line),
    // 2: enemy[0] yellow (-2.5, dead via weight, 2-line), 3: enemy[3] green (+2.5, alive, compact 1-line),
    // 4: ally[3] (hidden, no pull)
    let mut m = Model { battle: Some(b.clone()), ..Default::default() };
    let pulls = vec![
        PlayerPull { account: id(&b.allies.players[0]), points: -10.0 },
        PlayerPull { account: id(&b.allies.players[4]), points: 0.5 },
        PlayerPull { account: id(&b.enemies.players[0]), points: -2.5 },
        PlayerPull { account: id(&b.enemies.players[3]), points: 2.5 },
    ];
    let mut weights: Vec<ShipWeight> = b.everyone().filter_map(|p| Some(ShipWeight { account: id(p), ally: true, hp: 1.0, seen: true, dp: 0.0 })).collect();
    let dead_id = id(&b.enemies.players[0]);
    weights.retain(|w| w.account != dead_id);
    m.frame = Some(Live {
        sec: Some(200.0),
        my_team: Some(0),
        p: Some(0.5),
        risk: None,
        score: vec![],
        players: vec![],
        named: vec![],
        own: None,
        ship_weights: weights,
        zone_weights: vec![],
        alerts: vec![],
        pulls,
        divisions: vec![],
    });
    let compact = View { tab: Tab::Roster, size: (1060.0, 1200.0), prefs: Prefs { compact: true, ..Default::default() }, ..view() };
    let p = page(&m, &compact);
    let fill_for = |hex: u32, alpha: f32, h: f32| {
        p.scene.items.iter().filter(|i| matches!(i.kind, Kind::Fill { rect, radius, color } if radius == 3.0 && (rect.h - h).abs() < 0.1 && color == Color::hex(hex, alpha))).count()
    };
    let text_color = |s: &str| {
        p.scene.items.iter().find_map(|i| match &i.kind {
            Kind::Text { text, color, .. } if text == s => Some(*color),
            _ => None,
        })
    };
    // red (band 0, 2-line): tier + name both 18px high, white text
    assert_eq!(fill_for(0xcd3333, 1.0, 18.0), 2);
    assert_eq!(text_color(&b.allies.players[0].name), Some(WHITE));
    // grey (band 3, compact 1-line): tier 18px + name 16px, dark ink text on both
    assert_eq!((fill_for(0x9aa1a8, 1.0, 18.0), fill_for(0x9aa1a8, 1.0, 16.0)), (1, 1));
    assert_eq!(text_color(&b.allies.players[4].name), Some(INK));
    // yellow (band 2, dead, 2-line): both tier + name at 0.4 alpha, dark ink text
    assert_eq!(fill_for(0xb08a00, 0.4, 18.0), 2);
    assert_eq!(text_color(&b.enemies.players[0].name), Some(INK));
    // green (band 4, compact 1-line): tier 18px + name 16px, white text
    assert_eq!((fill_for(0x2f8000, 1.0, 18.0), fill_for(0x2f8000, 1.0, 16.0)), (1, 1));
    assert_eq!(text_color(&b.enemies.players[3].name), Some(WHITE));
    // no pull: grey MUTE name, no pull fill
    assert_eq!(text_color(&b.allies.players[3].name), Some(MUTE));
    // both tier and name blocks register the "pull" tip
    assert_eq!(p.tips.iter().filter(|t| t.1 == "pull").count(), 8);
}

#[test]
fn traditional_ui_shows_chinese_ship_name_toggle_without_map_row() {
    let tw_settings = super::page(
        &Model::default(),
        &Lists::default(),
        &View { tab: Tab::Settings, size: (840.0, 1000.0), prefs: Prefs { lang: Lang::Tw, ..Default::default() }, ..view() },
        &Flat,
    );
    let en_settings = super::page(
        &Model::default(),
        &Lists::default(),
        &View { tab: Tab::Settings, size: (840.0, 1000.0), prefs: Prefs { lang: Lang::En, ..Default::default() }, ..view() },
        &Flat,
    );
    let ja_settings = super::page(
        &Model::default(),
        &Lists::default(),
        &View { tab: Tab::Settings, size: (840.0, 1000.0), prefs: Prefs { lang: Lang::Ja, ..Default::default() }, ..view() },
        &Flat,
    );
    // Tw keeps 中文船名 and hides 地图名; check the Settings card bottom sits above 游戏目录
    assert!(tw_settings.hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::Zh)) && texts(&tw_settings).contains(&"中文船名"));
    assert!(!tw_settings.hits.iter().any(|h| matches!(h.1, Hit::Maps(_))));
    let check_bottom = tw_settings.hits.iter().find(|h| h.1 == Hit::Check).unwrap().0.bottom();
    let dir_y = tw_settings.scene.items.iter().find_map(|i| match &i.kind {
        Kind::Text { text, y, .. } if text == "遊戲目錄" => Some(*y),
        _ => None,
    }).unwrap();
    assert!(dir_y > check_bottom);

    assert!(!en_settings.hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::Zh) || matches!(h.1, Hit::Maps(_))));
    assert!(ja_settings.hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::Zh)) && ja_settings.hits.iter().any(|h| matches!(h.1, Hit::Maps(_))));

    // Roster in Tw switches between Traditional converted names (zh=true) and zh_tw client names (zh=false)
    let m = Model { battle: Some(fixture()), ..Default::default() };
    let on = super::page(&m, &Lists::default(), &View { tab: Tab::Roster, size: (1060.0, 900.0), prefs: Prefs { lang: Lang::Tw, zh: true, ..Default::default() }, ..view() }, &Flat);
    let off = super::page(&m, &Lists::default(), &View { tab: Tab::Roster, size: (1060.0, 900.0), prefs: Prefs { lang: Lang::Tw, zh: false, ..Default::default() }, ..view() }, &Flat);
    assert!(["極夜", "俾斯麥41", "愛宕"].iter().all(|s| texts(&on).contains(s)), "{:?}", texts(&on));
    assert!(["Nuit Polaire", "Atago", "洛陽 B"].iter().all(|s| texts(&off).contains(s)), "{:?}", texts(&off));
    crate::lang::set(Lang::Zh);
}

#[test]
fn account_switch_is_shown_on_stats_and_history_only_with_multiple_accounts() {
    let acc = recent::Account { id: 2_031_646_775, region: "ASIA".into(), name: "gabale".into() };
    let got = answer();
    let history = logged(&got);
    let with_acc = Lists { account: Some(&acc), ..lists(&got, &history) };
    let without = lists(&got, &history);
    for tab in [Tab::Stats, Tab::History] {
        let p = super::page(&Model::default(), &with_acc, &View { tab, size: (840.0, 440.0), ..view() }, &Flat);
        assert!(p.hits.iter().any(|h| h.1 == Hit::Account), "{tab:?}");
        assert!(texts(&p).contains(&"亚服 · gabale ▸"), "{:?}", texts(&p));
        let none = super::page(&Model::default(), &without, &View { tab, size: (840.0, 440.0), ..view() }, &Flat);
        assert!(!none.hits.iter().any(|h| h.1 == Hit::Account));
    }
    for tab in [Tab::Focus, Tab::Roster, Tab::Settings] {
        let p = super::page(&Model::default(), &with_acc, &View { tab, size: (840.0, 440.0), ..view() }, &Flat);
        assert!(!p.hits.iter().any(|h| h.1 == Hit::Account), "{tab:?}");
    }
}
