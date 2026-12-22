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
    View { size: (1060.0, 440.0), scale: 1.0, ..Default::default() }
}
fn page(m: &Model, v: &View) -> Page {
    super::page(m, &Lists::default(), v, &Flat)
}
#[test]
fn a_map_goes_by_the_name_the_settings_pick() {
    // a settings file from before the choice: the ASIA client's Chinese, as it was
    let old: Prefs = serde_json::from_str(r#"{"zh":true,"karma":false,"yuyuko":true}"#).unwrap();
    assert_eq!((old.maps, old.karma, old.model, old.personal), (Maps::Asia, false, Mode::Full, true));
    let m = Model { battle: Some(Battle { map: "34_OC_islands".into(), ..fixture() }), ..Default::default() };
    for (which, name) in [(Maps::Asia, "岛屿"), (Maps::China, "深渊之锁"), (Maps::English, "Islands")] {
        let v = View { prefs: Prefs { maps: which, ..Default::default() }, ..view() };
        assert!(texts(&page(&m, &v)).contains(&name), "{which:?}");
        // 设置 offers all three
        let p = page(&m, &View { tab: Tab::Settings, size: (840.0, 1500.0), ..v });
        assert_eq!(p.hits.iter().filter(|h| matches!(h.1, Hit::Maps(_))).count(), 3);
        // the GitHub row names the QQ group for feedback in Chinese, GitHub in English and Japanese
        assert!(p.hits.iter().filter(|h| h.1 == Hit::GitHub).count() == 1 && texts(&p).contains(&"加群反馈 274187814"));
        let en = page(&m, &View { tab: Tab::Settings, size: (840.0, 1500.0), prefs: Prefs { lang: Lang::En, ..v.prefs }, ..v });
        assert!(texts(&en).contains(&"GitHub") && !texts(&en).iter().any(|t| t.contains("274187814")));
        assert!([Hit::Export, Hit::ImportData].iter().all(|h| p.hits.iter().filter(|x| x.1 == *h).count() == 1) && ["导出数据", "导入数据"].iter().all(|t| texts(&p).contains(t)));
        assert!(["完整版胜率模型", "个人修正"].iter().all(|t| texts(&p).contains(t)));
        assert!([Toggle::Full, Toggle::Personal].iter().all(|t| p.hits.iter().any(|h| h.1 == Hit::Toggle(*t))));
    }
    assert_eq!(map_name("99_Not_Yet", Maps::China), "Not Yet");
}

#[test]
fn settings_list_the_installs_and_every_row_can_be_clicked() {
    let rows = [GameRow { path: r"D:\World_of_Warships".into(), note: "WG".into() }, GameRow { path: r"D:\SteamLibrary".into(), note: "Steam".into() }];
    let v = View { tab: Tab::Settings, size: (840.0, 900.0), ..view() };
    let picks = |n: usize| {
        let d = Lists { games: &rows[..n], game: (n > 0).then_some(0), ..Lists::default() };
        let p = super::page(&Model::default(), &d, &v, &Flat);
        (p.hits.iter().filter(|h| matches!(h.1, Hit::Game(_))).count(), texts(&p).iter().any(|t| t.starts_with("没找到游戏")))
    };
    assert_eq!([picks(2), picks(1), picks(0)], [(2, false), (1, false), (0, true)]);
}

#[test]
fn settings_cards_follow_the_grouped_order() {
    let rows = [GameRow { path: r"D:\World_of_Warships".into(), note: "WG".into() }, GameRow { path: r"D:\SteamLibrary".into(), note: "Steam".into() }];
    let d = Lists { games: &rows, game: Some(0), ..Lists::default() };
    let p = super::page(&Model::default(), &d, &View { tab: Tab::Settings, size: (840.0, 1800.0), ..view() }, &Flat);
    let top = |want: Hit| p.hits.iter().find(|h| h.1 == want).map(|h| h.0.y).unwrap_or_else(|| panic!("{want:?}"));
    let head = |title: &str| {
        p.scene
            .items
            .iter()
            .find_map(|i| match &i.kind {
                Kind::Text { text, y, .. } if text == title => Some(*y),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing heading {title}"))
    };
    let headings = ["显示", "备份与录像", "游戏目录", "上传与统计", "胜率模型", "更新与反馈", "快捷键", "实验"];
    assert!(headings.windows(2).all(|w| head(w[0]) < head(w[1])), "{:?}", texts(&p));
    assert!(!texts(&p).contains(&"高级"));
    assert!(top(Hit::Toggle(Toggle::Zh)) < top(Hit::Maps(Maps::Asia)) && top(Hit::Maps(Maps::Asia)) < top(Hit::Import));
    assert!(top(Hit::Import) < top(Hit::Export) && top(Hit::ImportData) < top(Hit::Game(0)) && top(Hit::Game(1)) < top(Hit::Toggle(Toggle::Relay)));
    assert!(top(Hit::Toggle(Toggle::Stats)) < top(Hit::Toggle(Toggle::Full)) && top(Hit::Toggle(Toggle::Personal)) < top(Hit::Toggle(Toggle::Update)));
    assert!(top(Hit::GitHub) < top(Hit::Replay));
}

#[test]
fn settings_hit_rects_do_not_overlap_at_min_width() {
    let games = [
        GameRow { path: r"D:\World_of_Warships".into(), note: "WG".into() },
        GameRow { path: r"D:\SteamLibrary".into(), note: "Steam".into() },
    ];
    let d = Lists { games: &games, game: Some(0), mod_in: true, friends: Some(radar_core::streamer::Link::Waiting), ..Lists::default() };
    let overlaps = |a: Rect, b: Rect| a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom();
    let allowed = |a: Hit, b: Hit| {
        matches!((a, b), (Hit::DropMod, Hit::Toggle(Toggle::Streamer)) | (Hit::Toggle(Toggle::Streamer), Hit::DropMod))
    };
    for lang in [Lang::Zh, Lang::Tw, Lang::En, Lang::Ja] {
        for (h, pane) in [(2000.0, Scroll::default()), (PAGE_H, Scroll::default()), (PAGE_H, down(450.0)), (PAGE_H, down(1e5))] {
            let v = View {
                tab: Tab::Settings,
                size: (crate::app::MIN.0, h),
                pane,
                prefs: Prefs { lang, streamer: true, ..Default::default() },
                ..view()
            };
            let p = super::page(&Model::default(), &d, &v, &Flat);
            let hits: Vec<_> = p.hits.iter().copied().filter(|(r, _)| r.y >= NAV).collect();
            if h == 2000.0 {
                assert!(p.pane.is_none(), "expected unclipped full Settings page at height {h} ({lang:?})");
                for want in [Hit::Toggle(Toggle::Upload(3)), Hit::Toggle(Toggle::Stats), Hit::Replay] {
                    assert!(hits.iter().any(|h| h.1 == want), "missing {want:?} in {lang:?}");
                }
            }
            for (i, &(ra, ha)) in hits.iter().enumerate() {
                for &(rb, hb) in &hits[i + 1..] {
                    assert!(
                        !overlaps(ra, rb) || allowed(ha, hb),
                        "overlapping 设置 hits in {lang:?} at {}x{h} (scroll {}): {ha:?} ({ra:?}) vs {hb:?} ({rb:?})",
                        crate::app::MIN.0,
                        pane.offset(),
                    );
                }
            }
        }
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn the_backup_rows_say_how_the_last_one_went() {
    let v = View { tab: Tab::Settings, size: (840.0, 1000.0), ..view() };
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
    let mut v: Vec<Past> = a
        .answer
        .battles
        .values()
        .filter(|b| recent::openable_in(b, false))
        .map(|b| {
            let mut battle = fixture();
            if !b.mode.is_empty() {
                battle.mode = b.mode.clone();
            }
            Past { id: b.id.clone(), battle, result: Some(if b.win == 1 { Outcome::Win } else { Outcome::Loss }), duration: b.duration, account: None }.settled()
        })
        .collect();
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
    assert!(["大势已去", "集火", "保它"].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    let curve = p.scene.find(("curve", 0)).find_map(|i| if let Kind::Line { points, dash: None, .. } = &i.kind { Some(points.len()) } else { None });
    assert_eq!(curve, Some(thin(&m.curve).len()));
    let p = page(&m, &roster);
    let struck = p.scene.items.iter().filter(|i| matches!(i.kind, Kind::Styled { style, .. } if style.strike)).count();
    assert_eq!(struck + m.frame.as_ref().unwrap().ship_weights.len(), players);

    // an opened player makes the pane taller; in a short window the pane scrolls and its first rows are out of reach
    let open = View { open: Some((true, 0)), ..roster };
    let tall = page(&m, &open);
    assert_eq!(tall.wanted, PAGE_H);
    assert!(tall.pane.unwrap().content > p.pane.map_or(0.0, |b| b.content));
    let low = page(&m, &View { pane: down(1e5), size: (1060.0, 300.0), ..open });
    // the tab bar stays: only what is under it scrolls
    assert_eq!(low.pane.unwrap().content, tall.pane.unwrap().content);
    assert!(low.hits.iter().all(|(r, h)| r.y >= 0.0 && r.bottom() <= 300.0 && *h != Hit::Player(true, 0)));
    assert!(page(&m, &View { size: (1060.0, low.pane.unwrap().content + NAV), ..open }).pane.is_none());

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

    // the mini panel: the same battle, with independent 主窗 / × / padlock controls when unlocked
    let p = mini(&m, &View { size: MINI, ..view() }, &Flat);
    let does = |p: &Page| p.hits.iter().map(|h| h.1).collect::<Vec<_>>();
    assert_eq!(does(&p), [Hit::MiniClose, Hit::Restore, Hit::Lock]);
    for pair in p.hits.windows(2) {
        assert!(!pair[0].0.contains(pair[1].0.right() - 0.1, pair[1].0.y + 10.0), "overlapping mini header hits: {:?}", p.hits);
    }
    assert!(texts(&p).contains(&"主窗"));
    // pinned, the mouse goes through all of it but the padlock
    let pinned = mini(&m, &View { size: MINI, locked: true, ..view() }, &Flat);
    assert!(does(&pinned) == [Hit::Lock] && !texts(&pinned).contains(&"主窗") && !texts(&pinned).contains(&"还原"));
    assert!(texts(&p).contains(&"大势已去") && texts(&p).iter().filter(|t| t.starts_with('+')).count() == 2);
    // main window nav bar shows 关小窗 and 锁定/解锁 while the independent mini window is open, and translates cleanly
    let open_nav = page(&m, &View { mini_open: true, locked: false, ..view() });
    assert!(texts(&open_nav).contains(&"关小窗") && texts(&open_nav).contains(&"锁定"));
    let locked_nav = page(&m, &View { mini_open: true, locked: true, ..view() });
    assert!(texts(&locked_nav).contains(&"关小窗") && texts(&locked_nav).contains(&"解锁"));
}

#[test]
fn the_goal_follows_the_chance_and_turns_gold_when_it_is_done() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    // 20 of the 60 points rest on the user: a third; even odds take 152,000, three to one 260,000; 20,000 dealt and
    // 32,000 worth of spotting and potential damage
    let mut show = |p: f64, dealt: f64, ended: bool| {
        let frame = m.frame.as_mut().unwrap();
        (frame.sec, frame.p) = (Some(600.0), Some(p));
        frame.own = Some(Own { with: 0.6, without: 0.4, target: 100_000.0, dealt, division: false, even: Some(152_000.0), sure: Some(260_000.0), credit: 32_000.0 });
        m.ended = ended;
        let (page, small) = (page(&m, &view()), mini(&m, &View { size: MINI, ..view() }, &Flat));
        let gold = page.scene.items.iter().filter(|i| matches!(i.kind, Kind::Fill { color, .. } | Kind::Text { color, .. } if color == GOLD)).count();
        let (t, s) = (texts(&page).into_iter().map(String::from).collect::<Vec<_>>(), texts(&small).into_iter().map(String::from).collect::<Vec<_>>());
        (gold, t, s)
    };
    let has = |t: &[String], words: &[&str]| words.iter().all(|w| t.iter().any(|x| x == w));
    // behind: even odds, 52,000 of 152,000 done
    let (gold, t, s) = show(0.25, 20_000.0, false);
    assert!(gold == 0 && has(&t, &["我的纸面分量", "+20.0", "五五开至少打", "15.2万", "个人还要打 10.0万"]) && has(&s, &["五五开还差 10.0万", "34%"]), "{t:?} {s:?}");
    // from 30% on: three to one
    let (_, t, s) = show(0.5, 20_000.0, false);
    assert!(has(&t, &["稳赢至少打", "26.0万", "个人还要打 20.8万"]) && !t.iter().any(|x| x.contains("胜率75%")) && has(&s, &["稳赢还得打 20.8万", "20%"]), "{t:?} {s:?}");
    // made up: the figure and the bar gold, said so, and the line under it; no "0.0万" in the mini panel
    let (gold, t, s) = show(0.5, 240_000.0, false);
    assert!(gold == 2 && has(&t, &["稳赢已达标", "105%", "目标26.0万"]) && !has(&t, &["稳赢至少打"]), "{t:?}");
    assert!(has(&s, &["稳赢伤害已够", "105%"]), "{s:?}");
    // the even-odds line made up, the same way
    let (gold, t, s) = show(0.25, 140_000.0, false);
    assert!(gold == 2 && has(&t, &["五五开已达标", "113%", "目标15.2万"]) && has(&s, &["五五开伤害已够", "113%"]), "{t:?} {s:?}");
    // from 75% on it is done
    let (gold, t, s) = show(0.8, 20_000.0, false);
    assert!(gold == 2 && has(&t, &["稳赢(75%)", "已稳"]) && has(&s, &["已稳"]), "{t:?} {s:?}");
    // a division's line is the division's, in its name and in the mini panel
    let frame = m.frame.as_mut().unwrap();
    frame.p = Some(0.5);
    frame.own.as_mut().unwrap().division = true;
    assert!(texts(&page(&m, &view())).contains(&"车队纸面分量"));
    assert!(texts(&mini(&m, &View { size: MINI, ..view() }, &Flat)).contains(&"车队稳赢差 20.8万"));
    // a log from before 2026-12-17 has no three-to-one line: even odds at any chance
    m.frame.as_mut().unwrap().own.as_mut().unwrap().sure = None;
    assert!(texts(&page(&m, &view())).contains(&"五五开至少打"));
    // and one from before 2026-12-16 no even-odds line: what the difference takes, as it was
    m.frame.as_mut().unwrap().own.as_mut().unwrap().even = None;
    let old = page(&m, &view());
    assert!(texts(&old).contains(&"要打 10.0万 · 已打够 20%") && !texts(&old).contains(&"五五开至少打"), "{:?}", texts(&old));
}

#[test]
fn the_big_figure_is_the_chance_and_the_lean_stands_under_it() {
    let word = |p: f64| verdict(Some(p)).0;
    assert_eq!([0.5, 0.56, 0.65, 0.75, 0.85, 0.95].map(word), ["胶着", "微优", "小优", "顺风", "大优", "胜券在握"]);
    assert_eq!([0.46, 0.42, 0.35, 0.25, 0.15, 0.05].map(word), ["胶着", "微劣", "小劣", "逆风", "大劣", "大势已去"]);
    assert_eq!([Some(0.48), Some(0.74), Some(0.5), Some(0.0), None].map(lean), ["−4%", "+48%", "0%", "−100%", "–"]);

    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let frame = m.frame.as_mut().unwrap();
    (frame.sec, frame.p, frame.own) = (Some(60.0), Some(0.55), Some(Own { with: 0.61, without: 0.38, target: 1e5, dealt: 0.0, division: true, even: Some(1.5e5), sure: Some(1e5), credit: 0.0 }));
    // 开局预判 is the chance of the first frame with `own` (Model::add keeps it)
    m.pre = Some(0.61);
    // the first two minutes: 分房优劣 in the big figure, its word and colour; 开局预判胜率 in the strip underneath
    let p = page(&m, &view());
    assert!(["分房优劣", "−24", "小劣", "胜率", "61%", "小优", "车队纸面分量"].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    assert!(!texts(&p).contains(&"开局预判胜率") && !texts(&p).contains(&"−24%"));
    assert_eq!(side_color(&m, true), 0xa3282a);
    assert!(p.scene.find(("side-ground", 0)).any(|i| matches!(i.kind, Kind::Fill { color, .. } if color == THEM)));
    // opposing forecast (ally) on red ground draws the left accent bar on the left column
    assert!(p.scene.items.iter().any(|i| i.id.0 == "side" && matches!(i.kind, Kind::Fill { rect, color, .. } if (rect.w - 3.5).abs() < 0.01 && (rect.h - 30.0).abs() < 0.01 && color == Color::hex(0x5be39b, 1.0))));
    let small = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(["−24", "小劣分房", "胜率", "小优", "61%"].iter().all(|t| texts(&small).contains(t)), "{:?}", texts(&small));
    let lock_hit = small.hits.iter().find(|(_, h)| *h == Hit::Lock).unwrap().0;
    let fc_pill = small.scene.items.iter().find_map(|i| match i.kind {
        Kind::Fill { rect, color, .. } if i.id.0 == "mini" && (color.a - 0.68).abs() < 0.01 => Some(rect),
        _ => None,
    }).expect("mini forecast pill");
    assert!(fc_pill.right() < lock_hit.x, "pill {:?} must stay left of lock {:?}", fc_pill, lock_hit);
    assert!(small.scene.items.iter().any(|i| i.id.0 == "mini" && matches!(i.kind, Kind::Border { rect, .. } if rect == fc_pill)), "opposing forecast in mini should have highlight border");
    let mini_en = mini(&m, &View { size: MINI, prefs: Prefs { lang: Lang::En, ..view().prefs }, ..view() }, &Flat);
    assert!(texts(&mini_en).iter().all(|t| !t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))), "{:?}", texts(&mini_en));
    // extreme lean maps ±80+ to 天胡 / 天崩 in the left column and 天胡分房 / 天崩分房 in mini
    m.frame.as_mut().unwrap().own.as_mut().unwrap().without = 0.05;
    let extreme_down = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(["−90", "天崩分房", "胜率", "小优", "61%"].iter().all(|t| texts(&extreme_down).contains(t)) && !texts(&extreme_down).contains(&"大势已去"));
    let p_down = page(&m, &view());
    assert!(["−90", "天崩", "胜率", "61%", "小优"].iter().all(|t| texts(&p_down).contains(t)));
    // damage goal during opening still follows forecast win rate (m.forecast()), not `without`
    assert!(texts(&p_down).contains(&"稳赢至少打") && !texts(&p_down).contains(&"五五开至少打"), "{:?}", texts(&p_down));
    let en_down_page = page(&m, &View { prefs: Prefs { lang: Lang::En, ..view().prefs }, ..view() });
    let en_down_mini = mini(&m, &View { size: MINI, prefs: Prefs { lang: Lang::En, ..view().prefs }, ..view() }, &Flat);
    assert!(texts(&en_down_mini).iter().all(|t| !t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))), "{:?}", texts(&en_down_mini));
    assert!(texts(&en_down_page).contains(&"Cursed") && texts(&en_down_mini).contains(&"MM: Cursed"), "{:?} / {:?}", texts(&en_down_page), texts(&en_down_mini));
    m.frame.as_mut().unwrap().own.as_mut().unwrap().without = 0.95;
    let extreme_up = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(["+90", "天胡分房", "胜率", "小优", "61%"].iter().all(|t| texts(&extreme_up).contains(t)) && !texts(&extreme_up).contains(&"胜券在握"));
    assert!(["+90", "天胡", "胜率", "61%"].iter().all(|t| texts(&page(&m, &view())).contains(t)));
    let en_up_page = page(&m, &View { prefs: Prefs { lang: Lang::En, ..view().prefs }, ..view() });
    let en_up_mini = mini(&m, &View { size: MINI, prefs: Prefs { lang: Lang::En, ..view().prefs }, ..view() }, &Flat);
    assert!(texts(&en_up_mini).iter().all(|t| !t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c))), "{:?}", texts(&en_up_mini));
    assert!(texts(&en_up_page).contains(&"Jackpot") && texts(&en_up_mini).contains(&"MM: Jackpot"), "{:?} / {:?}", texts(&en_up_page), texts(&en_up_mini));
    // an even room is grey and says so
    m.frame.as_mut().unwrap().own.as_mut().unwrap().without = 0.52;
    let even_page = page(&m, &view());
    assert!(["+4", "胶着"].iter().all(|t| texts(&even_page).contains(t)), "{:?}", texts(&even_page));
    assert!(even_page.scene.find(("side-ground", 0)).any(|i| matches!(i.kind, Kind::Fill { color, .. } if color == EVEN)));
    let even_mini = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(["+4", "分房胶着", "胜率", "小优", "61%"].iter().all(|t| texts(&even_mini).contains(t)), "{:?}", texts(&even_mini));
    // clan battle before 2:00 hides both lean and forecast
    let orig_mode = std::mem::replace(&mut m.battle.as_mut().unwrap().mode, "clan".into());
    let clan_page = page(&m, &view());
    assert!(["军团战", "–", "不预判"].iter().all(|t| texts(&clan_page).contains(t)), "{:?}", texts(&clan_page));
    let clan_mini = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(!texts(&clan_mini).iter().any(|t| t.contains("分房") || *t == "胜率"), "{:?}", texts(&clan_mini));
    m.battle.as_mut().unwrap().mode = orig_mode;
    // from 2:00 on: the live chance, which has the division in it; left column keeps compact 开局分房 anchor, mini hides it
    m.frame.as_mut().unwrap().sec = Some(120.0);
    let p = page(&m, &view());
    assert!(["实时胜率", "55%", "微优", "开局分房 +4"].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    assert!(p.scene.find(("side-ground", 0)).any(|i| matches!(i.kind, Kind::Fill { color, .. } if color == US)));
    assert!(!texts(&p).contains(&"分房优劣") && !texts(&p).contains(&"开局预判胜率") && !texts(&p).contains(&"胜率"));
    let live_mini = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(!texts(&live_mini).iter().any(|t| t.contains("分房") || *t == "胜率"), "{:?}", texts(&live_mini));
}

/// RADAR_SHOT="<live-log .jsonl>|<battle second>|<out.png>[|roster|ape|mini[|Mate1,Why,…]]" cargo test -p radar-app --
/// --ignored a_logged_moment; `roster` draws 阵容 (自定义) at 1060 instead of 重点 at 840, `ape` the same 海猴式,
/// `mini` the mini panel with the bands named (view.rs Band), else the four of old.
#[test]
#[ignore]
fn a_logged_moment_as_a_picture() {
    let Ok(shot) = std::env::var("RADAR_SHOT") else { return };
    let parts = shot.split('|').collect::<Vec<_>>();
    let [log, sec, out] = parts[..3] else { panic!("RADAR_SHOT=log|second|png[|roster|ape]") };
    let roster = matches!(parts.get(3), Some(&"roster" | &"ape"));
    // a .pack as live-log keeps a battle once it is over, or the .jsonl it writes while it runs
    let path = std::path::Path::new(log);
    let id = path.file_stem().unwrap().to_string_lossy();
    let bytes = radar_core::history::read_log(path.parent().unwrap(), &id).unwrap();
    let (text, sec) = (String::from_utf8(bytes).unwrap(), sec.parse::<f64>().unwrap());
    let mut lines = text.lines();
    let first: serde_json::Value = serde_json::from_str(lines.next().unwrap()).unwrap();
    let mut m = Model { battle: Some(serde_json::from_value(first["battle"].clone()).unwrap()), ..Default::default() };
    lines.filter_map(|l| serde_json::from_str::<Frame>(l).ok()).take_while(|f| f.live.sec.is_none_or(|s| s <= sec)).for_each(|f| m.add(f));
    let guess = super::shots::Approx;
    if parts.get(3) == Some(&"mini") {
        let mut prefs = Prefs { lang: super::shots::lang(), ..Default::default() };
        if let Some(list) = parts.get(4) {
            let named: Vec<_> = list.split(',').map(|b| serde_json::from_value(serde_json::json!(b)).unwrap()).collect();
            prefs.mini = std::array::from_fn(|i| named.get(i).copied());
        }
        let v = View { size: crate::view::mini_size(&prefs.mini), scale: 1.5, prefs, ..Default::default() };
        let p = mini(&m, &v, &guess);
        std::fs::write(out, kit::offscreen::png(&p.scene, v.size.0, v.scale, false).unwrap()).unwrap();
        return;
    }
    let mut v = View { size: (840.0, 440.0), scale: 1.5, ..Default::default() };
    if roster {
        (v.size.0, v.tab) = (1060.0, Tab::Roster);
    }
    v.prefs.lang = super::shots::lang();
    v.prefs.ape = parts.get(3) == Some(&"ape");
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
    assert_eq!(t.wanted, PAGE_H + 170.0);
    assert_eq!(page(&p.model(), &v).wanted + 170.0, at(&p).wanted);
}

#[test]
fn a_ranked_battle_says_it_is_not_fitted_for() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let note = "排位为未开发功能，可能不准";
    let v = View { size: (1060.0, 900.0), ..view() };
    assert!(!texts(&page(&m, &v)).contains(&note));
    m.battle.as_mut().unwrap().mode = "ranked".into();
    assert!(texts(&page(&m, &v)).contains(&note));
}

#[test]
fn numbers_mark_the_side_ahead() {
    let m = Model { battle: Some(fixture()), ..Default::default() };
    let p = page(&m, &View { tab: Tab::Numbers, size: (840.0, 900.0), ..view() });
    let ink = |said: &str| p.scene.items.iter().filter_map(|i| if let Kind::Text { text, color, .. } = &i.kind { (text == said).then_some(*color) } else { None }).collect::<Vec<_>>();
    // 队伍均分 755 : 972, theirs ahead; 脚本 2 : 0, fewer is better; 巡洋均分 has no figure of ours
    assert_eq!((ink("972"), ink("755")), (vec![THEM], vec![DEAD]));
    assert_eq!(ink("2"), vec![DEAD]);
    assert_eq!((ink("–"), ink("758")), (vec![INK], vec![INK]));
    // a bar out of the middle for every row with both figures, ours to the left
    let bars = |c: Color| p.scene.items.iter().filter(|i| matches!(i.kind, Kind::Fill { rect, color, .. } if color == c && rect.h == 3.0)).count();
    assert!(bars(US) >= 2 && bars(THEM) >= 3, "{} {}", bars(US), bars(THEM));
    assert_eq!(focus::ahead(Some(30.0), Some(10.0), 5.0), Some(1.0));
    assert_eq!(focus::ahead(None, Some(10.0), 5.0), None);
}

#[test]
fn a_clan_battle_has_no_forecast() {
    let mut b = fixture();
    (b.mode, b.win.margin) = ("clan".into(), None);
    let mut m = Model { battle: Some(b), ..Default::default() };
    let v = View { size: (1060.0, 900.0), ..view() };
    // before the live chance says anything: no number, here and in the mini panel, and what it will go by
    let opens = |m: &Model| {
        let (t, small) = (page(m, &v), mini(m, &view(), &Flat));
        for want in ["不预判", "军团战", "军团战只看实况", "–"] {
            assert!(texts(&t).contains(&want), "{want}: {:?}", texts(&t));
        }
        assert!(texts(&small).contains(&"不预判") && texts(&small).contains(&"–"), "{:?}", texts(&small));
        assert!(!texts(&t).iter().any(|s| s.contains("开局预判") || s.contains("纸面分量") || s.contains("分房")), "{:?}", texts(&t));
        assert!(!texts(&page(m, &View { tab: Tab::Numbers, ..v })).iter().any(|s| s.contains("开局预判")));
    };
    opens(&m);
    // the frames of its first two minutes carry a number the window does not show; nothing rests on anyone
    let frames: Vec<Frame> = include_str!("../../../../ui/fixtures/live-watch-sample.jsonl").lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let stripped = |mut f: Frame| {
        f.live.own = None;
        f
    };
    for f in frames.iter().filter(|f| f.live.sec.is_none_or(|s| s < 120.0)) {
        m.add(stripped(f.clone()));
    }
    assert!(m.frame.is_some());
    opens(&m);
    // from two minutes on the live chance, as in any battle
    frames.into_iter().for_each(|f| m.add(stripped(f)));
    let t = page(&m, &v);
    assert!(!texts(&t).contains(&"不预判") && texts(&t).contains(&"军团战只看实况"), "{:?}", texts(&t));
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
    assert!(["预警", "近 3 分钟", "2 艘", "3.2倍", "6.2万", "4.1万", "3 艘", &format!("{kind} · 敌方连杀")].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    assert!(!texts(&p).contains(&"5 把") && texts(&p).iter().any(|t| t.ends_with("我方抗线")) && texts(&p).iter().any(|t| t.ends_with("敌方超常发挥")) && texts(&p).iter().any(|t| t.ends_with("敌方爆发")));
    crate::lang::set(Lang::En);
    assert_eq!(crate::lang::t("3.2倍"), "3.2x");
    assert!(!crate::lang::t("敌方超常发挥").chars().any(|c| c >= '\u{2e80}'));
    for key in ["without", "n_without", "alerts"] {
        assert!(!crate::lang::t(TIPS[key].as_str()).chars().any(|c| c >= '\u{2e80}'), "untranslated tip {key}");
    }
    crate::lang::set(Lang::Zh);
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
    assert!(texts(&p).contains(&"保它") && p.tips.iter().any(|t| t.1 == "alerts"));
    // a clan battle: of the last half minute, whoever has just sunk by it told as sunk, and no ship to keep (user,
    // 2026-12-17: "全都要实时+赛后一起报", "cw不显示我方要保的船")
    let alert = |account, ally, kind: &str, value| Alert { account, ally, kind: kind.into(), value };
    m.battle.as_mut().unwrap().mode = "clan".into();
    let f = m.frame.as_mut().unwrap();
    f.alerts = vec![alert(foes[0], false, "torpedoed", 2.0), alert(foes[1], false, "ap", 0.41), alert(friends[1], true, "sunk_in_one", 0.6)];
    f.players = [foes[0], friends[1]].map(|account| PlayerNow { account, sunk: Some(300.0), ..Default::default() }).to_vec();
    let p = page(&m, &view());
    assert!(["预警", "近 30 秒", "沉了", "41%", "60%", "集火"].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    assert!(!texts(&p).contains(&"保它") && !texts(&p).contains(&"2 条") && !texts(&p).contains(&"近 3 分钟"), "{:?}", texts(&p));
    assert!(p.tips.iter().any(|t| t.1 == "clan_alerts") && !p.tips.iter().any(|t| t.1 == "alerts" || t.1 == "protect"));
    // a wave keeps its first name: a big loss that went on to sink him is told as sunk, not by the share
    m.frame.as_mut().unwrap().alerts = vec![alert(friends[1], true, "hurt", 0.6)];
    let p = page(&m, &view());
    assert!(texts(&p).iter().any(|t| t.contains("大掉血")) && texts(&p).contains(&"沉了") && !texts(&p).contains(&"60%"), "{:?}", texts(&p));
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
    // the number is the damage, with what he gets for the ships he sank, on a block of its band's colour (user, 2026-12-17:
    // "用 A 色块"), the rainbow a picture; written 0.9w+ there ("xx万显示成xxxw+"), 21.0万+ in the opened player
    assert!(["0.9w+", "21.0w+", "6.1w+", "21.0万+", "按他平时", "5.0万", "表现", "100%"].iter().all(|t| texts(&p).contains(t)), "{:?}", texts(&p));
    let block = |p: &Page, c: u32, a: f32| p.scene.items.iter().any(|i| matches!(i.kind, Kind::Fill { color, rect, .. } if color == Color::hex(c, a) && rect.w == 62.0));
    // the blue darker for its white text (impeccable, 2026-12-17)
    assert!(block(&p, 0xcf3030, 1.0) && block(&p, 0x226fc2, 1.0));
    assert_eq!((ink(&p, "0.9w+"), ink(&p, "6.1w+"), pictures(&p)), (Some(WHITE), Some(WHITE), vec![1.0]));
    // a side whose damage is mostly out of sight: the block pale with the figure in its colour, and the rainbow pale
    m.named = vec![Some(0.6), Some(0.97)];
    let p = page(&m, &roster);
    assert!(block(&p, 0xcf3030, 0.16) && block(&p, 0x226fc2, 1.0));
    assert_eq!((ink(&p, "0.9w+"), ink(&p, "6.1w+"), pictures(&p)), (Some(Color::hex(0xcf3030, 1.0)), Some(WHITE), vec![0.3]));

    // the swings: in 重点 once the battle is over, largest six, the switch to the live number left out; dots on the curve
    let swing = |to: f64, p0: f64, p1: f64, kind: &str, account: Option<i64>| Swing { to, p0, p1, score: vec![Some(400.0), Some(950.0)],
        causes: vec![Cause { kind: kind.into(), account, ally: Some(false), zone: Some(1), owner: Some("ally".into()), hp: Some((0.67, 0.0)), seen: Some(true) }] };
    m.swings = vec![swing(120.0, 0.5, 0.6, "start", None), swing(300.0, 0.58, 0.78, "sink", Some(foe)), swing(400.0, 0.8, 0.7, "health", Some(foe)), swing(500.0, 0.7, 0.81, "zone", None)];
    m.swings.extend((0..5).map(|i| swing(600.0 + i as f64, 0.5, 0.59, "zone", None)));
    (m.curve, m.past) = (vec![(0.0, 0.5), (300.0, 0.78), (700.0, 0.6)], Some((Some(Outcome::Loss), Some(700.0))));
    let p = page(&m, &View { tab: Tab::Focus, size: (1060.0, 900.0), ..view() });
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
    b.allies.players[0].flags = Flags { novice: true, reroll: true, low_tier_monster: true, division_carried: true, super_boss: false, afk_bot: false };
    b.enemies.players[1].flags.afk_bot = true;
    b.enemies.players[0].flags.super_boss = true;
    // a 车队组件 sailing alone, once the frame tells who is in a division
    for p in b.enemies.players.iter_mut().skip(3) {
        p.flags.division_carried = true;
    }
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
    let mut book = radar_core::notes::Notes::default();
    // what the user writes stays his: English here, so that only the program's words are looked for
    book.toggle("11", "Wang", "大佬", 5);
    book.add("11", "Wang", "calls spots", &radar_core::notes::Place { map: "16_OC_bees_to_honey".into(), ship: "PASB018".into(), ship_name: "Iowa".into(), lesta: false }, 9);
    book.add("12", "Li", "runs early", &radar_core::notes::Place::default(), 4);
    // as the app makes them: its own two in the window's language, the user's group by its own name
    let found = [radar_core::notes::Group { tag: "Friends".into(), people: vec![("11".into(), "Wang".into())] }, radar_core::notes::Group { tag: "DAlao".into(), people: vec![] }];
    // and every text of the same pages and tips drawn in English: what still has Chinese in it lacks a line in lang.json
    let left = std::cell::RefCell::new(std::collections::BTreeSet::new());
    let english = |v: &View| View { prefs: Prefs { lang: Lang::En, ..v.prefs }, ..*v };
    let chinese = |p: &Page, tip: bool| {
        left.borrow_mut().extend(p.scene.items.iter().filter(|i| (i.id.0 == "tip") == tip && i.id.0 != "faq").filter_map(|i| if let Kind::Text { text, .. } | Kind::Styled { text, .. } = &i.kind { Some(text) } else { None }).filter(|t| t.chars().any(|c| c >= '\u{2e80}')).cloned());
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
        for mode in [recent::BattleMode::Ranked, recent::BattleMode::Clan] {
            views.push((lists(&got, &history), View { tab: Tab::Stats, mode, ..view() }));
            views.push((lists(&got, &history), View { tab: Tab::History, mode, ..view() }));
            if let Some(d_key) = got.answer.summary_for(mode.key()).and_then(|s| s.days.keys().last()) {
                let d_day = Some(Day::of(d_key));
                views.push((lists(&got, &history), View { tab: Tab::Stats, mode, stats: Stats { day: d_day, shown: d_day, ..Default::default() }, ..view() }));
            }
        }
        views.push((lists(&down, &history), View { tab: Tab::Stats, ..view() }));
        // 设置 scrolled to middle and bottom (incl. Update::Failed's manual link and Update::Waiting)
        views.push((lists(&got, &history), View { tab: Tab::Settings, pane: self::down(450.0), ..view() }));
        views.push((lists(&got, &history), View { tab: Tab::Settings, update: Update::Failed(crate::update::DOWN), pane: self::down(1e5), ..view() }));
        let wait_r: crate::update::Release = serde_json::from_value(serde_json::json!({"version": "9.9.9", "exe": "radar-app.exe", "size": 8_000_000, "sha256": "", "notes": [], "sig": ""})).unwrap();
        views.push((Lists { release: Some(&wait_r), ..lists(&got, &history) }, View { tab: Tab::Settings, update: Update::Waiting(false), pane: self::down(1e5), ..view() }));
        views.push((Lists { release: Some(&wait_r), ..lists(&got, &history) }, View { tab: Tab::Settings, update: Update::Waiting(true), ..view() }));
        // a newer release found: 有新版 in the tab bar
        views.push((lists(&got, &history), View { update: Update::Found, ..view() }));
        views.push((lists(&importing, &history), View { tab: Tab::History, list: self::down(1e5), ..view() }));
        views.push((lists(&drawn, &history), View { tab: Tab::Stats, pane: self::down(1e5), ..view() }));
        // the end of a finished battle's page
        views.push((lists(&got, &history), View { tab: Tab::Focus, pane: self::down(1e5), ..view() }));
        views.push((Lists { playback: Some(&replayed), ..lists(&got, &history) }, View { tab: Tab::Focus, ..view() }));
        // 小本本, someone opened in it, a foldable tag section open, and both delete confirms
        let open_dalao = [Some("大佬".to_string())];
        let opened_wang = (BookSec::Recent, 11);
        views.push((Lists { notes: Some(&book), book: Some(&opened_wang), ..lists(&got, &history) }, View { tab: Tab::Notebook, ..view() }));
        views.push((Lists { notes: Some(&book), book_open: &open_dalao, ..lists(&got, &history) }, View { tab: Tab::Notebook, ..view() }));
        views.push((Lists { notes: Some(&book), drop_tag: Some("大佬"), ..lists(&got, &history) }, View { tab: Tab::Notebook, mod_ask: Some(Ask::DropTag), ..view() }));
        views.push((Lists { notes: Some(&book), ..lists(&got, &history) }, View { tab: Tab::Notebook, mod_ask: Some(Ask::DropPerson(11)), ..view() }));
        // its groups read from the game to pick from, one ticked; and the window that asks before the mod goes in
        views.push((Lists { notes: Some(&book), found: &found, ..lists(&got, &history) }, View { tab: Tab::Notebook, pick: 1, ..view() }));
        views.push((Lists { notes: Some(&book), mod_at: r"D:\Games\bin\1\res_mods\PnFMods\PotatoRadarFriends", ..lists(&got, &history) }, View { tab: Tab::Notebook, mod_ask: Some(Ask::Notes), ..view() }));
        views.push((Lists { mod_at: r"D:\Games\bin\1\res_mods\PnFMods\PotatoRadarFriends", ..lists(&got, &history) }, View { tab: Tab::Settings, mod_ask: Some(Ask::Streamer), ..view() }));
        // 删除 mod beside 主播模式, the mod in the game
        views.push((Lists { mod_in: true, friends: Some(radar_core::streamer::Link::Waiting), ..lists(&got, &history) }, View { tab: Tab::Settings, ..view() }));
        views.push((Lists { mod_in: true, drop_failed: true, ..lists(&got, &history) }, View { tab: Tab::Settings, ..view() }));
        // the one-time window after an update, both its messages
        views.push((lists(&got, &history), View { told: true, purged: true, ..view() }));
        // 阵容 laid out 海猴式, everyone on two lines with his division's chip, and with all the battle's figures
        views.push((lists(&got, &history), View { tab: Tab::Roster, prefs: Prefs { ape: true, group: Some(false), ..Prefs::default() }, ..view() }));
        let live = [Some(Fig::Dealt), Some(Fig::LiveXp), Some(Fig::Spot), Some(Fig::Ratio), Some(Fig::Hp), Some(Fig::Pull)];
        views.push((lists(&got, &history), View { tab: Tab::Roster, prefs: Prefs { figs: live, ..Prefs::default() }, ..view() }));
        // 阵容 at the width that shows all its figures
        let width = |_v: &View| 1060.0;
        let fb_idle = FeedbackStatus::Idle;
        let fb_sending = FeedbackStatus::Sending;
        let fb_sent = FeedbackStatus::Sent("F20261218-01020304".into());
        let fb_quota = FeedbackStatus::OverQuota;
        let fb_fail = FeedbackStatus::Failed("服务器暂不可用 (502)".into());
        views.push((lists(&got, &history), View { tab: Tab::Help, help_tab: HelpTab::Sponsor, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() }));
        views.push((lists(&got, &history), View { tab: Tab::Help, prefs: Prefs { share_asked: false, ..Prefs::default() }, ..view() }));
        views.push((lists(&got, &history), View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() }));
        views.push((Lists { feedback: Some(FeedbackView { open: true, draft: "", remaining: 3, status: &fb_idle }), ..lists(&got, &history) }, View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() }));
        views.push((Lists { feedback: Some(FeedbackView { open: true, draft: "hello", remaining: 2, status: &fb_sending }), ..lists(&got, &history) }, View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() }));
        views.push((Lists { feedback: Some(FeedbackView { open: true, draft: "", remaining: 2, status: &fb_sent }), ..lists(&got, &history) }, View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() }));
        views.push((Lists { feedback: Some(FeedbackView { open: true, draft: "hello", remaining: 0, status: &fb_quota }), ..lists(&got, &history) }, View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() }));
        views.push((Lists { feedback: Some(FeedbackView { open: true, draft: "hello", remaining: 2, status: &fb_fail }), ..lists(&got, &history) }, View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() }));
        let limit_msgs = ["内容序列化失败", "内容超出大小限制", "日志打包失败", "配置打包失败", "日志超出大小限制"];
        let limit_statuses: Vec<FeedbackStatus> = limit_msgs.iter().map(|m| FeedbackStatus::Failed((*m).into())).collect();
        for st in &limit_statuses {
            views.push((Lists { feedback: Some(FeedbackView { open: true, draft: "hello", remaining: 2, status: st }), ..lists(&got, &history) }, View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() }));
        }
        for (d, v) in views.into_iter().flat_map(|(d, v)| [440.0, 900.0].map(|h| (d, View { size: (width(&v), h), ..v }))) {
            let en = super::page(m, &d, &english(&v), &Flat);
            chinese(&en, false);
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
            for (r, key) in &en.tips {
                seen.insert(*key);
                if !p.tips.iter().any(|(_, k)| k == key) {
                    let over = english(&View { tip: Some((r.x + 1.0, r.y + 1.0)), ..v });
                    chinese(&super::page(m, &d, &over, &Flat), true);
                }
            }
        }
    };
    look(&m);
    play(&mut m);
    let own = Own { with: 0.6, without: 0.4, target: 1e5, dealt: 2e4, division: true, even: Some(1.5e5), sure: None, credit: 0.0 };
    let frame = m.frame.as_mut().unwrap();
    // the sample ends at 0.1%: no risk line is shown in a battle that is as good as lost
    (frame.own, frame.risk, frame.p) = (Some(own), Some(Risk { ours: 0.1, theirs: 0.2, after: 0.3 }), Some(0.5));
    frame.alerts = vec![Alert { account, ally: true, kind: "burst".into(), value: 52_000.0 }];
    // our first two in a division, he its 核心: a coloured tier slot, a division line, a 核心 tag; plus 神佬 and 团队短板 tips
    let mate: i64 = m.battle.as_ref().unwrap().allies.players[1].account_id.clone().unwrap().parse().unwrap();
    let legend: i64 = m.battle.as_ref().unwrap().everyone()
        .find(|p| p.overall.is_some() && p.status == "ready" && !p.is_self && !p.flags.super_boss && !p.flags.afk_bot && p.account_id.as_deref().and_then(|s| s.parse::<i64>().ok()).is_some_and(|id| id != account && id != mate))
        .and_then(|p| p.account_id.as_deref()?.parse().ok())
        .unwrap();
    let worse: i64 = m.battle.as_ref().unwrap().enemies.players[3].account_id.clone().unwrap().parse().unwrap();
    use radar_core::live::divisions as div;
    frame.pulls = vec![
        div::PlayerPull { account, points: 9.0 },
        div::PlayerPull { account: mate, points: 9.0 },
        div::PlayerPull { account: legend, points: 12.5 },
        div::PlayerPull { account: worse, points: -9.0 },
    ];
    frame.divisions = vec![div::Division { ally: true, accounts: vec![mate, account], points: 16.0, record: Some(55.0), kind: div::Kind::Boss, core: Some(account) }];
    frame.zone_weights = vec![ZoneWeight { zone: 0, owner: "neutral".into(), if_ours: Some(0.1), if_theirs: Some(-0.1) }];
    m.did = vec![PlayerNow { account, damage: 9000.0, exact: true, sunk: Some(200.0), blame: Some((500.0, 60000.0)), xp: Some(331.0), usual_xp: Some(620.0), due: Some(52000.0), due_xp: Some(900.0), ratio: Some(0.27), band: Some(0), ..Default::default() }];
    m.swings = vec![Swing { to: 200.0, p0: 0.6, p1: 0.45, causes: vec![Cause { kind: "sink".into(), account: Some(account), ally: Some(true), zone: None, owner: None, hp: Some((0.7, 0.0)), seen: Some(true) }], score: vec![Some(300.0), Some(340.0)] }];
    look(&m);
    // the small window: under the two ships what even odds still take, 15 万 less the 2 万 dealt, and the first alert
    chinese(&mini(&m, &english(&View { size: MINI, ..view() }), &Flat), false);
    chinese(&page(&m, &english(&View { mini_open: true, locked: false, ..view() })), false);
    chinese(&page(&m, &english(&View { mini_open: true, locked: true, ..view() })), false);
    // and every band that can be picked has its words too
    use crate::view::Band;
    for bands in [[0, 1, 2, 3, 4, 5], [6, 7, 0, 0, 0, 0]] {
        let mini_bands = bands.map(|i| Some(Band::ALL[i]));
        chinese(&mini(&m, &english(&View { size: MINI, prefs: Prefs { mini: mini_bands, ..view().prefs }, ..view() }), &Flat), false);
    }
    let small = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(["五五开还差 13.0万", "13%", "爆发 5.2万"].iter().all(|t| texts(&small).contains(t)) && texts(&small).iter().any(|t| t.starts_with("我方 ")), "{:?}", texts(&small));
    let saved_alerts = std::mem::replace(&mut m.frame.as_mut().unwrap().alerts, vec![Alert { account: worse, ally: false, kind: "hot".into(), value: 3.24 }]);
    let hot_mini = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(texts(&hot_mini).contains(&"超常发挥 3.2倍") && texts(&hot_mini).iter().any(|t| t.starts_with("敌方 ")), "{:?}", texts(&hot_mini));
    chinese(&mini(&m, &english(&View { size: MINI, ..view() }), &Flat), false);
    m.frame.as_mut().unwrap().alerts = saved_alerts;
    // a new alert pulses its band for a moment; even odds made up turn the damage band gold
    let pulsing = |p: &Page| p.scene.items.iter().any(|i| matches!(i.kind, Kind::Fill { color, .. } if color.r == 1.0 && color.a > 0.0 && color.a < 1.0));
    let fresh = View { size: MINI, fx: Fx { alert: 0.1, ..Fx::default() }, ..view() };
    assert!(pulsing(&mini(&m, &fresh, &Flat)) && !pulsing(&small));
    m.frame.as_mut().unwrap().own.as_mut().unwrap().dealt = 1.6e5;
    let made = mini(&m, &View { size: MINI, ..view() }, &Flat);
    assert!(texts(&made).contains(&"107%") && made.scene.items.iter().any(|i| matches!(i.kind, Kind::Fill { color, .. } if color == GOLD)));
    m.frame.as_mut().unwrap().own.as_mut().unwrap().dealt = 2e4;
    {
        let orig_ended = std::mem::replace(&mut m.ended, false);
        let f = m.frame.as_mut().unwrap();
        let orig_wo = f.own.as_ref().unwrap().without;
        f.sec = Some(60.0);
        f.own.as_mut().unwrap().without = 0.25;
        look(&m);
        m.frame.as_mut().unwrap().own.as_mut().unwrap().without = orig_wo;
        m.ended = orig_ended;
    }
    m.frame.as_mut().unwrap().sec = Some(60.0);
    m.did.push(PlayerNow { account: worse, damage: 5000.0, exact: false, band: Some(2), ..Default::default() });
    m.joint = Some(crate::battle::JointDisplay {
        rev: 1,
        active: true,
        damage_est: vec![(worse, 42_000)],
        ..Default::default()
    });
    look(&m);
    m.did.pop();
    m.joint = None;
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
    // a clan battle: what its figure goes by
    let mut clan = Model { battle: m.battle.clone(), ..Default::default() };
    clan.battle.as_mut().unwrap().mode = "clan".into();
    look(&clan);
    // running: its alerts are of the last half minute
    clan.frame = m.frame.clone();
    look(&clan);
    // and over, told man by man
    (clan.frame, clan.past, clan.review) = (None, Some((None, None)), Some(crate::review::Review { clan: Some(marked()), ..told() }));
    look(&clan);
    // the keyed tips, and those in their own words: rows, tags, chart marks, table heads
    let own = ["bar", "daily_win", "daily_wo", "day_tag", "group", "head", "lean_tile", "reason", "row", "scale"];
    let mut all: std::collections::BTreeSet<_> = TIPS.keys().map(String::as_str).chain(own).collect();
    if !radar_cli::linked_external() {
        all.remove("set_new_model");
    }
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
                let pane_left = if super::is_compact((w, h)) { 0.0 } else { SIDE };
                // nothing pokes out of the right pane, and no two texts of a line run into each other
                if r.x >= pane_left && r.y > NAV + if super::is_compact((w, h)) { super::side::compact_h(&Model::default()) } else { 0.0 } {
                    assert!(r.x >= pane_left + 26.0 - 0.5 && r.right() <= w - 26.0 + 0.5, "{w}x{h} {day:?} {tab:?}: {t} {r:?}");
                }
                for (u, s) in &b[i + 1..] {
                    let same_line = (r.y - s.y).abs() < 4.0 && r.x >= pane_left && s.x >= pane_left;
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
    for (n, w, lines) in [(11, 840.0, 1), (33, 840.0, 2), (33, 480.0, 3), (1, 840.0, 1)] {
        let got = long_day(n);
        let latest = Some(Day::of(got.answer.summary.days.keys().last().unwrap()));
        let rows = &got.answer.summary.days.values().last().unwrap().rows;
        let p = super::page(&Model::default(), &lists(&got, &[]), &View { tab: Tab::Stats, stats: Stats { day: latest, shown: latest, ..Default::default() }, size: (w, 3000.0), ..view() }, &Flat);
        let (t, b) = (texts(&p), boxes(&p));
        // the table's narrow column head is 分房 as well
        let head = usize::from(t.contains(&"评价"));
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
        let p = stats_at(840.0, PAGE_H, Stats { day, shown: day, open: [open; 2], ..Default::default() }, Tab::Stats);
        assert_eq!(p.wanted, PAGE_H);
        assert!(p.pane.unwrap().content + NAV > PAGE_H);
    }
    // little to show: still the fixed height
    let empty = Got { answer: recent::Answer::default(), down: false };
    let p = super::page(&Model::default(), &lists(&empty, &[]), &View { tab: Tab::Stats, size: (840.0, 440.0), ..view() }, &Flat);
    assert_eq!(p.wanted, PAGE_H);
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
fn audit_u18_7_a_logged_battle_without_its_result_is_not_a_loss() {
    // 2026-12-18: a Lesta battle left before the results screen showed as 负 though it was won
    let got = answer();
    let base = logged(&got)[0].clone();
    use crate::battle::Outcome;
    let history: Vec<_> = [None, Some(Outcome::Draw), Some(Outcome::Win), Some(Outcome::Loss)]
        .into_iter()
        .enumerate()
        .map(|(i, result)| {
            let mut p = base.clone();
            p.id = format!("20261212_04150{i}");
            p.battle.date_time = format!("12.12.2026 04:15:0{i}");
            p.result = result;
            p
        })
        .collect();
    let d = lists(&got, &history);
    let shown: std::collections::HashMap<String, &str> = history::hist_rows(&d).iter().flat_map(|(_, es)| es).map(|e| (e.brief.id.clone(), recent::result(&e.brief))).collect();
    for (i, want) in ["–", "平", "胜", "负"].into_iter().enumerate() {
        assert_eq!(shown[&format!("20261212_04150{i}")], want);
    }
    let colour = |i: usize| recent::result_color(&history::hist_rows(&d).iter().flat_map(|(_, es)| es).find(|e| e.brief.id == format!("20261212_04150{i}")).unwrap().brief);
    assert!(colour(0) != recent::LOSS_RED && colour(1) != recent::LOSS_RED);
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
    // it reaches down to the pane's bottom margin, however tall the window, and the pane itself does not scroll
    assert_eq!((p.list.unwrap().area.bottom(), p.pane.is_none()), (700.0 - 22.0, true));
    let tall = super::page(&Model::default(), &d, &View { tab: Tab::History, size: (840.0, 1000.0), ..view() }, &Flat);
    assert_eq!((tall.list.unwrap().area.bottom(), tall.pane.is_none()), (1000.0 - 22.0, true));
    // a lower window is grown to the list's 489 (the page asks for it), a screen too low for that fits it
    let short = super::page(&Model::default(), &d, &View { tab: Tab::History, size: (1060.0, 600.0), ..view() }, &Flat);
    assert_eq!((short.list.unwrap().area.h, short.wanted > 600.0), (489.0, true));
    let low = super::page(&Model::default(), &d, &View { tab: Tab::History, size: (840.0, 400.0), ..view() }, &Flat);
    assert_eq!(low.list.unwrap().area.bottom(), 400.0 - 22.0);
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

/// 军团战 stands first under 转折: the three mistakes before the rest, each kind the costliest to its own side first, and
/// at the right what each moved our chance by.
fn marked() -> crate::review::Clan {
    let b = fixture();
    let (a, e) = (b.allies.players[0].account_id.clone().unwrap(), b.enemies.players[0].account_id.clone().unwrap());
    let rows = r#"{"rows":[
        {"account":A,"own":true,"marks":[{"kind":"hurt","at":300,"secs":25,"share":0.5,"n":2,"cost":-0.2},{"kind":"torpedoed","share":0.31,"n":2,"cost":-0.04},{"kind":"early","at":412,"dealt":0.35,"sunk":true}]},
        {"account":E,"own":false,"marks":[{"kind":"focused","at":120,"secs":30,"share":0.62,"n":3,"sunk":true,"cost":-0.11},{"kind":"fired","n":180,"hit":0.25,"share":0.3,"dealt":21000,"own_ship":true},
                                          {"kind":"ap","at":500,"secs":12,"share":0.4,"cost":null},{"kind":"new"}]}]}"#;
    serde_json::from_str(&rows.replace('A', &a).replace('E', &e)).unwrap()
}

#[test]
fn a_clan_battle_tells_its_mistakes_first_and_what_each_moved() {
    let m = Model { battle: Some(fixture()), past: Some((Some(Outcome::Win), Some(1200.0))), review: Some(crate::review::Review { clan: Some(marked()), ..told() }), ..Default::default() };
    let (got, v) = (answer(), View { tab: Tab::Focus, from: Tab::Stats, size: (840.0, 2000.0), ..view() });
    let p = super::page(&m, &lists(&got, &logged(&got)), &v, &Flat);
    let t = texts(&p);
    // the last of them is cut short at this width
    let at = |w: &str| t.iter().position(|x| x.contains(w)).unwrap_or_else(|| panic!("{w} in {t:?}"));
    let order = ["军团战", "30秒被3条船打掉62%血，沉了", "吃了2条雷，掉31%血", "12秒吃穿甲弹掉40%血", "25秒被2条船打掉50%血", "沉前打掉对面0.35条船的血", "主炮180发命中25%，分均伤害仅同", "赛后复盘"];
    assert!(order.windows(2).all(|w| at(w[0]) < at(w[1])), "{t:?}");
    // their destroyer focused down is ours to gain, our own mistakes are ours to lose; unpriced, the health or the damage
    assert!(["被集火", "+11", "吃雷", "−4", "吃AP", "40%", "大掉血", "−20", "早沉", "6:52", "没输出", "2.1万", "2:00", "全场"].iter().all(|w| t.contains(w)), "{t:?}");
    assert!(p.tips.iter().any(|tip| tip.1 == "clan_marks"));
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
    let order = ["吃肉局", "赛后复盘", "开局", "中盘", "收官", "开局掉了55个点，收官翻回来", "巡洋线输了", "你 5:00 沉没，当时胜率 50%", "我方前3都打出来了，敌方兑现2个", "伤害是这条船平时的 1.8 倍", "精彩瞬间", "侦察尖兵", "关键占点", "接连击沉", "超常发挥", "战犯", "1.6倍", "暂无"];
    assert!(order.windows(2).all(|w| at(w[0]) < at(w[1])), "{t:?}");
    assert!(["−55", "+33", "+36", "沉 4 : 2", "64→9%", "全场", "10.0万", "拿下B点，之后进账", "120 分", "Player_03 · 4分钟连沉", "3 条", "平时 11.0万 · 经验 1200 · 命中 30% · 存活 11:40", "8.5万 · 1340经验"].iter().all(|w| t.contains(w)), "{t:?}");
    // a kind this build does not know is left out; the window stops growing and the pane scrolls
    assert!(!t.contains(&"0:01"));
    assert_eq!(super::page(&m, &lists(&got, &history), &View { size: (840.0, 440.0), ..v }, &Flat).wanted, super::PAGE_H);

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
    // where his figures would be (海猴式: every player has two lines); the centre says 隐藏 for both hidden players
    let roster = View { tab: Tab::Roster, size: (1060.0, 900.0), prefs: Prefs { ape: true, ..Default::default() }, ..view() };
    let p = page(&m, &roster);
    let t = texts(&p);
    assert_eq!(t.iter().filter(|s| **s == "见3局 前30%").count(), 1, "{t:?}");
    assert_eq!(t.iter().filter(|s| **s == "隐藏").count(), 2, "{t:?}");
    assert_eq!(p.tips.iter().filter(|tip| tip.1 == "seen").count(), 1);

    // compact top bar at 480x900 reclaims 220 DIP so all 6 stat figures stay visible
    let narrow = page(&m, &View { size: (480.0, 900.0), ..roster });
    assert!(texts(&narrow).contains(&"见3局 前30%"));
    assert_eq!(texts(&narrow).iter().filter(|s| **s == "隐藏").count(), 2);

    let open = page(&m, &View { open: Some((true, 2)), ..roster });
    // an estimated PR stands where a score would
    let mut guessed = m.battle.clone().unwrap();
    guessed.enemies.players[2].seen.as_mut().unwrap().pr = Some(SeenPr { estimate: 1184.6, low: 701.0, high: 1546.0 });
    let p = page(&Model { battle: Some(guessed), ..Default::default() }, &View { size: (480.0, 900.0), ..roster });
    assert!(texts(&p).contains(&"约1,180") && p.tips.iter().any(|tip| tip.1 == "seen"));
    assert!(texts(&open).contains(&"隐藏战绩 · 见过 3 局 · 队内经验前 30%"));
    assert_eq!(open.tips.iter().filter(|tip| tip.1 == "seen").count(), 2);
}

#[test]
fn the_layout_file_sets_the_six_figures_and_tolerates_old_and_newer_ones() {
    use crate::view::{Fig, FIGS, Layout};
    // what the layout page writes
    let l: Layout = serde_json::from_str(r#"{"ape": true, "figs": ["Pr", null, "Dealt", "Hp", "Karma", "Score"]}"#).unwrap();
    assert_eq!((l.ape, l.figs), (true, [Some(Fig::Pr), None, Some(Fig::Dealt), Some(Fig::Hp), Some(Fig::Karma), Some(Fig::Score)]));
    // a field from a newer version is an empty slot, not a broken file; a missing one is the default
    let newer: Layout = serde_json::from_str(r#"{"figs": ["Pr", "Recent7", "Win"]}"#).unwrap();
    assert_eq!(newer.figs, [Some(Fig::Pr), None, Some(Fig::Win), None, None, None]);
    assert_eq!(serde_json::from_str::<Layout>("{}").unwrap(), Layout::default());
    assert_eq!(Layout::default().figs, FIGS);
    // a ui.json from when five was the most still loads, the sixth left empty; ui.json no longer keeps them
    let old: Prefs = serde_json::from_str(r#"{"figs": ["Pr", "Karma", null, null, null], "ape": true}"#).unwrap();
    assert_eq!((old.figs, old.ape), ([Some(Fig::Pr), Some(Fig::Karma), None, None, None, None], true));
    let written = serde_json::to_string(&old).unwrap();
    assert!(!written.contains("figs") && !written.contains("ape"), "{written}");
    // the heads are what was picked: 3 over 3; 界面设置 opens the page
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let prefs = Prefs { figs: [Some(Fig::Pr), Some(Fig::Karma), None, None, None, None], ..Default::default() };
    let p = page(&m, &View { tab: Tab::Roster, prefs, size: (1060.0, 700.0), ..view() });
    assert!(texts(&p).contains(&"PR") && texts(&p).contains(&"人品") && !texts(&p).contains(&"船场次"), "{:?}", texts(&p));
    assert!(texts(&p).contains(&"界面设置") && p.hits.iter().any(|h| h.1 == Hit::Figs));
}

#[test]
fn the_battles_figures_are_dashes_before_it_runs_and_numbers_after() {
    use crate::view::Fig;
    let figs = [Some(Fig::Dealt), Some(Fig::LiveXp), Some(Fig::Hp), None, None, None];
    let v = View { tab: Tab::Roster, prefs: Prefs { figs, ..Default::default() }, size: (1060.0, 900.0), ..view() };
    let before = Model { battle: Some(fixture()), ..Default::default() };
    let p = page(&before, &v);
    assert!(texts(&p).contains(&"伤害") && texts(&p).contains(&"局经验") && texts(&p).contains(&"血量"));
    assert!(!texts(&p).iter().any(|t| t.ends_with('万') || t.ends_with("万+")), "{:?}", texts(&p));
    let mut m = before;
    let account = m.battle.as_ref().unwrap().allies.players[1].account_id.clone().unwrap().parse().unwrap();
    m.did = vec![PlayerNow { account, damage: 52000.0, exact: true, xp: Some(1234.0), band: Some(3), ..Default::default() }];
    let p = page(&m, &v);
    assert!(texts(&p).contains(&"5.2万") && texts(&p).contains(&"1,234"), "{:?}", texts(&p));
}

#[test]
fn the_battle_has_six_figures_of_its_own_and_an_older_file_keeps_the_one_set() {
    use crate::view::{Fig, Layout};
    // user, 2026-12-17: "不能开打前和开打后显示不同的信息吗"
    let l: Layout = serde_json::from_str(r#"{"figs": ["Pr", "Karma"], "figs_live": ["Dealt", "Hp"]}"#).unwrap();
    assert_eq!(l.figs_live, Some([Some(Fig::Dealt), Some(Fig::Hp), None, None, None, None]));
    // a layout.json from before has none, and the battle shows what was picked for before it
    let old: Layout = serde_json::from_str(r#"{"figs": ["Pr", "Karma"]}"#).unwrap();
    assert_eq!(old.figs_live, None);
    let nulled: Layout = serde_json::from_str(r#"{"ape": true, "figs_live": null}"#).unwrap();
    assert_eq!((nulled.ape, nulled.figs_live), (true, None));
    assert!(!serde_json::to_string(&old).unwrap().contains("figs_live"));
    let mut prefs = Prefs { figs: l.figs, figs_live: l.figs_live, ..Default::default() };
    let v = View { tab: Tab::Roster, prefs, size: (1060.0, 900.0), ..view() };
    let before = Model { battle: Some(fixture()), ..Default::default() };
    let t = texts(&page(&before, &v)).into_iter().map(String::from).collect::<Vec<_>>();
    assert!(t.contains(&"PR".into()) && t.contains(&"人品".into()) && !t.contains(&"血量".into()), "{t:?}");
    let mut m = before;
    let account = m.battle.as_ref().unwrap().allies.players[1].account_id.clone().unwrap().parse().unwrap();
    m.did = vec![PlayerNow { account, damage: 52000.0, exact: true, band: Some(3), ..Default::default() }];
    let t = texts(&page(&m, &v)).into_iter().map(String::from).collect::<Vec<_>>();
    assert!(t.contains(&"血量".into()) && t.contains(&"5.2万".into()) && !t.contains(&"人品".into()), "{t:?}");
    prefs.figs_live = None;
    let t = texts(&page(&m, &View { prefs, ..v })).into_iter().map(String::from).collect::<Vec<_>>();
    assert!(t.contains(&"人品".into()) && !t.contains(&"血量".into()), "{t:?}");
}

#[test]
fn the_custom_roster_keeps_two_lines_for_the_key_players_only() {
    let mut b = fixture();
    let p1 = &mut b.allies.players[1];
    p1.is_self = false;
    p1.flags = Flags::default();
    p1.score = Some(1900.0);
    let m = Model { battle: Some(b), ..Default::default() };
    let full = View { tab: Tab::Roster, size: (1060.0, 900.0), prefs: Prefs { ape: true, ..Default::default() }, ..view() };
    let compact = View { prefs: Prefs { ape: false, ..full.prefs }, ..full };
    let rows = |v: &View| page(&m, v).hits.into_iter().filter_map(|(r, h)| matches!(h, Hit::Player(..)).then_some((h, r.h))).collect::<Vec<_>>();
    // the button to the layout page, where the mode is picked, is there on the roster only
    assert!(page(&m, &full).hits.iter().any(|h| h.1 == Hit::Figs));
    assert!(!page(&m, &View { tab: Tab::Focus, ..full }).hits.iter().any(|h| h.1 == Hit::Figs));
    assert!(rows(&full).iter().all(|r| r.1 == 46.0));
    let b = m.battle.as_ref().unwrap();
    let player = |h: Hit| match h {
        Hit::Player(enemy, i) => &if enemy { &b.enemies } else { &b.allies }.players[i],
        _ => unreachable!(),
    };
    let short = rows(&compact);
    assert!(short.iter().any(|r| r.1 == 26.0) && short.iter().any(|r| r.1 == 46.0), "{short:?}");
    let mut high_score_short = 0;
    for (h, height) in short {
        let p = player(h);
        // no frame here, so no pull: score >= 1750 alone no longer expands; only self or marked expands
        let is_key = p.is_self || !super::roster::tags_in(&m, p).is_empty();
        high_score_short += usize::from(!is_key && p.score.is_some_and(|s| s >= 1750.0) && p.overall.is_some());
        assert_eq!(height == 46.0, is_key, "{}", p.name);
    }
    assert!(high_score_short > 0, "the sample has a high-PR unmarked player kept to one line without pulls");
    // with a frame, pull.abs() >= 4.0 expands to two lines even without tags/notes/is_self
    let mut m_pull = Model { battle: Some(b.clone()), ..Default::default() };
    play(&mut m_pull);
    let target_idx = b.allies.players.iter().position(|p| !p.is_self && super::roster::tags_in(&m_pull, p).is_empty() && p.account_id.is_some()).unwrap();
    let target_id: i64 = b.allies.players[target_idx].account_id.as_ref().unwrap().parse().unwrap();
    m_pull.frame.as_mut().unwrap().pulls = vec![radar_core::live::divisions::PlayerPull { account: target_id, points: 4.5 }];
    let with_pull = page(&m_pull, &compact).hits.into_iter().find(|(_, h)| *h == Hit::Player(false, target_idx)).unwrap().0.h;
    assert_eq!(with_pull, 46.0);
}

/// 玩家备注: a noted player wears a sticker over his tier slot and keeps both lines in the 简约 roster; the opened
/// player has his tags to tick, the chip that makes one, and the line of text; one without an account has none of it.
#[test]
fn a_noted_player_wears_a_sticker_and_the_opened_one_can_be_noted() {
    let mut b = fixture();
    b.enemies.players[2].account_id = None;
    let roster = View { tab: Tab::Roster, size: (1060.0, 900.0), ..view() };
    // 自定义 (not 海猴式) is what 简约 was
    let compact = View { prefs: Prefs { ape: false, ..roster.prefs }, ..roster };
    let row = |p: &Page, i: usize| p.hits.iter().find(|h| h.1 == Hit::Player(false, i)).unwrap().0;
    // an ally nothing else makes key: one line in the 简约 roster
    let plain = Model { battle: Some(b.clone()), ..Default::default() };
    let unnoted = super::page(&plain, &Lists::default(), &compact, &Flat);
    let i = (0..b.allies.players.len()).find(|&i| row(&unnoted, i).h == 26.0).expect("the sample has an ally on one line");
    b.allies.players[i].account_id = Some("3001".into());
    let mut notes = radar_core::notes::Notes::default();
    notes.toggle("3001", "x", "海猴", 0);
    notes.make("3001", "x", "打野王", 0);
    for k in 0..7 {
        notes.add("3001", "x", &format!("第{k}条"), &radar_core::notes::Place { map: b.map.clone(), ..Default::default() }, k);
    }
    let m = Model { battle: Some(b), ..Default::default() };
    let d = Lists { notes: Some(&notes), ..Lists::default() };
    let at = |v: &View| super::page(&m, &d, v, &Flat);
    let p = at(&roster);
    assert_eq!(p.tips.iter().filter(|t| t.1 == "note").count(), 1);
    // the sticker sits on the row's top edge, over the tier slot's outer corner
    let (seat, sticker) = (row(&p, i), p.tips.iter().find(|t| t.1 == "note").unwrap().0);
    assert!(sticker.y < seat.y && sticker.bottom() > seat.y && (sticker.x - seat.x).abs() < 6.0, "{sticker:?} {seat:?}");
    // 简约: he keeps two lines now
    assert_eq!(row(&at(&compact), i).h, 46.0);

    let opened = View { open: Some((false, i)), ..roster };
    let open = at(&opened);
    let ticks = open.hits.iter().filter(|h| matches!(h.1, Hit::NoteTag(_))).count();
    assert_eq!(ticks, notes.choices("3001").len());
    assert!([Hit::NoteMake, Hit::NoteAdd, Hit::NoteAll].iter().all(|w| open.hits.iter().any(|h| h.1 == *w)));
    // five of his seven lines, newest first, each to say anew or take away; 展开全部 shows the rest
    let lines = |p: &Page| p.hits.iter().filter(|h| matches!(h.1, Hit::NoteDel(_))).count();
    assert_eq!((lines(&open), open.hits.iter().filter(|h| matches!(h.1, Hit::NoteEdit(_))).count()), (5, 5));
    let all = at(&View { note_all: true, ..opened });
    assert_eq!(lines(&all), 7);
    let content = |v: &View| super::page(&m, &d, &View { size: (1060.0, 200.0), ..*v }, &Flat).pane.unwrap().content;
    assert!(content(&View { note_all: true, ..opened }) > content(&opened) + 40.0);
    // the opened player's panel grows by the notes
    let bare = super::page(&m, &Lists::default(), &View { size: (1060.0, 200.0), ..opened }, &Flat);
    assert!(content(&opened) > bare.pane.unwrap().content + 60.0);
    assert!(!bare.hits.iter().any(|h| matches!(h.1, Hit::NoteTag(_) | Hit::NoteAdd)));
    let nobody = at(&View { open: Some((true, 2)), ..roster });
    assert!(!nobody.hits.iter().any(|h| matches!(h.1, Hit::NoteTag(_) | Hit::NoteMake | Hit::NoteAdd)));
}

/// 帮助: 5 category pills; each category lists its questions and opens the clicked answer inside the card.
#[test]
fn help_lists_the_questions_and_opens_one() {
    let faq = &*super::help::FAQ;
    let cats = &*super::help::CATS;
    assert!(faq.len() >= 2 && faq.iter().all(|qa| !qa.q.is_empty() && !qa.a.is_empty()), "help.json read");
    assert_eq!(cats.len(), 5, "expected 5 help categories");
    let v = View { tab: Tab::Help, size: (840.0, 3000.0), ..view() };
    let at = |p: &Page, i: usize| p.hits.iter().find(|h| h.1 == Hit::Help(i)).map(|h| h.0);
    let shut = super::page(&Model::default(), &Lists::default(), &v, &Flat);
    assert!((0..cats.len()).all(|c| shut.hits.iter().any(|h| h.1 == Hit::HelpCat(c))));
    assert!(cats[0].items.iter().all(|&i| at(&shut, i).is_some()));
    let mut covered: Vec<usize> = Vec::new();
    for (c, cat) in cats.iter().enumerate() {
        let p = super::page(&Model::default(), &Lists::default(), &View { help_cat: c, ..v }, &Flat);
        for &idx in &cat.items {
            assert!(at(&p, idx).is_some(), "cat {c} missing Hit::Help({idx})");
            covered.push(idx);
        }
    }
    covered.sort_unstable();
    assert_eq!(covered, (0..faq.len()).collect::<Vec<_>>());
    let open = super::page(&Model::default(), &Lists::default(), &View { help: Some(0), ..v }, &Flat);
    let first: String = faq[0].a.chars().filter(|c| *c != '\n').take(4).collect();
    assert!(open.scene.items.iter().any(|i| matches!(&i.kind, Kind::Text { text, .. } if text.starts_with(&first))), "answer drawn");
    assert!(at(&open, 1).unwrap().y >= at(&shut, 1).unwrap().y + 24.0, "the rows below make room");
}

#[test]
fn the_notebook_lists_everyone_noted_and_opens_one() {
    let mut notes = radar_core::notes::Notes::default();
    notes.toggle("11", "老王", "大佬", 5);
    notes.add("22", "小李", "开局就冲", &radar_core::notes::Place::default(), 9);
    let d = Lists { notes: Some(&notes), contacts: "新贴了 2 人", ..Lists::default() };
    let v = View { tab: Tab::Notebook, size: (1060.0, 1500.0), ..view() };
    let p = super::page(&Model::default(), &d, &v, &Flat);
    // 最近 is open (sec 0); the tag section (sec 1) and 未贴标签 (sec 2) are folded by default
    let rows: Vec<Hit> = p.hits.iter().map(|h| h.1).filter(|h| matches!(h, Hit::Book(..))).collect();
    assert_eq!(rows, [Hit::Book(0, 22), Hit::Book(0, 11)], "the last changed first in 最近");
    // someone with no line written takes one line, someone with lines two (user, 2026-12-18: an imported group of
    // 0 条 rows made the page long)
    let high = |hit: Hit| p.hits.iter().find(|h| h.1 == hit).unwrap().0.h;
    assert!(high(Hit::Book(0, 11)) < 40.0 && high(Hit::Book(0, 22)) > 50.0, "{} {}", high(Hit::Book(0, 11)), high(Hit::Book(0, 22)));
    let folds: Vec<Hit> = p.hits.iter().map(|h| h.1).filter(|h| matches!(h, Hit::BookFold(_))).collect();
    assert_eq!(folds, [Hit::BookFold(0), Hit::BookFold(1)]);
    assert!(texts(&p).contains(&"最近") && texts(&p).contains(&"未贴标签"));
    assert!(!p.hits.iter().any(|h| matches!(h.1, Hit::BookDropTag(_) | Hit::BookDropPerson | Hit::NoteAdd)));
    assert!(p.hits.iter().any(|h| h.1 == Hit::Contacts) && p.hits.iter().any(|h| h.1 == Hit::WatchList) && p.hits.iter().any(|h| h.1 == Hit::Tab(Tab::Notebook)));
    assert!(p.tips.iter().any(|(_, k)| *k == "book_watchlist"));
    // opening the tag section shows its rows and 删掉这组; opening 未贴标签 has no 删掉这组
    let both_secs = [Some("大佬".to_string()), None];
    let open_sec = super::page(&Model::default(), &Lists { book_open: &both_secs, ..d }, &v, &Flat);
    assert!(open_sec.hits.iter().any(|h| h.1 == Hit::Book(1, 11)) && open_sec.hits.iter().any(|h| h.1 == Hit::Book(2, 22)));
    assert_eq!(open_sec.hits.iter().filter(|h| matches!(h.1, Hit::BookDropTag(_))).map(|h| h.1).collect::<Vec<_>>(), [Hit::BookDropTag(0)]);
    // opening a person shows his panel and 从小本本删除
    let opened_11 = (BookSec::Recent, 11);
    let opened = super::page(&Model::default(), &Lists { book: Some(&opened_11), ..d }, &v, &Flat);
    let bottom = |p: &Page| p.hits.iter().map(|h| h.0.bottom()).fold(0.0, f32::max);
    assert!(opened.hits.iter().any(|h| h.1 == Hit::NoteAdd) && opened.hits.iter().any(|h| h.1 == Hit::BookDropPerson) && bottom(&opened) >= bottom(&p) + 60.0);
    // nobody yet: a line that says how to begin
    let empty = radar_core::notes::Notes::default();
    let none = super::page(&Model::default(), &Lists { notes: Some(&empty), ..Lists::default() }, &v, &Flat);
    assert!(!none.hits.iter().any(|h| matches!(h.1, Hit::Book(..))));
    // the groups read from the game: one chip each and 导入选中的, above the list
    let g = |tag: &str| radar_core::notes::Group { tag: tag.into(), people: vec![("1".into(), String::new())] };
    let found = [g("好友"), g("黑名单"), g("DAlao")];
    let picking = super::page(&Model::default(), &Lists { found: &found, ..d }, &v, &Flat);
    let hits: Vec<Hit> = picking.hits.iter().map(|h| h.1).filter(|h| matches!(h, Hit::Group(_) | Hit::Take)).collect();
    assert_eq!(hits, [Hit::Group(0), Hit::Group(1), Hit::Group(2), Hit::Take]);
    let at = |p: &Page, hit: Hit| p.hits.iter().find(|h| h.1 == hit).unwrap().0.y;
    assert!(at(&picking, Hit::Take) < at(&picking, Hit::Book(0, 22)));
    // WatchList picker with target-tag selector expanded shows MapTag, PickTarget, and PickTargetCustom
    let wl_found = [g("正面"), g("负面")];
    let wl_targets = ["大佬".to_string(), "负面".to_string()];
    let wl_page = super::page(
        &Model::default(),
        &Lists { found: &wl_found, found_targets: &wl_targets, ..d },
        &View { map_open: Some(0), ..v },
        &Flat,
    );
    assert!(wl_page.hits.iter().any(|h| h.1 == Hit::MapTag(0)) && wl_page.hits.iter().any(|h| h.1 == Hit::MapTag(1)));
    assert!(wl_page.hits.iter().any(|h| matches!(h.1, Hit::PickTarget(0, _))) && wl_page.hits.iter().any(|h| h.1 == Hit::PickTargetCustom(0)));
    // the window that asks: only 装 and 不装 answer, the warnings in red
    let asking = super::page(&Model::default(), &Lists { mod_at: r"D:\g\PotatoRadarFriends", ..d }, &View { mod_ask: Some(Ask::Notes), ..v }, &Flat);
    let hits: Vec<Hit> = asking.hits.iter().map(|h| h.1).collect();
    assert_eq!(hits, [Hit::ModYes, Hit::ModNo]);
    let red: Vec<&str> = asking.scene.items.iter().filter_map(|i| match &i.kind { Kind::Text { text, color, .. } if *color == THEM => Some(text.as_str()), _ => None }).collect();
    assert!(red.concat().contains("重启游戏") && red.concat().contains("只读一次"), "{red:?}");
    // the shared confirm window for deleting a group or a person has no red MOD_WARNS
    let drop_tag = super::page(&Model::default(), &Lists { drop_tag: Some("大佬"), ..d }, &View { mod_ask: Some(Ask::DropTag), ..v }, &Flat);
    assert_eq!(drop_tag.hits.iter().map(|h| h.1).collect::<Vec<_>>(), [Hit::ModYes, Hit::ModNo]);
    assert!(texts(&drop_tag).contains(&"删掉「大佬」这组") && texts(&drop_tag).contains(&"删除") && texts(&drop_tag).contains(&"取消"));
    assert!(!drop_tag.scene.items.iter().any(|i| matches!(&i.kind, Kind::Text { color, .. } if *color == THEM)));
    let drop_person = super::page(&Model::default(), &d, &View { mod_ask: Some(Ask::DropPerson(11)), ..v }, &Flat);
    assert!(texts(&drop_person).contains(&"从小本本删除 老王") && texts(&drop_person).contains(&"删除"));
    assert!(!drop_person.scene.items.iter().any(|i| matches!(&i.kind, Kind::Text { color, .. } if *color == THEM)));
}

/// Guards the fixed window height (`PAGE_H`) across every tab and verifies it fits 12v12 海猴式 阵容 with no scroll bar.
#[test]
fn every_tab_asks_for_the_same_fixed_height() {
    let mut b = fixture();
    let double = |team: &mut Vec<Player>, prefix: &str| {
        let base = team.clone();
        for (i, mut p) in base.into_iter().enumerate() {
            p.is_self = false;
            p.account_id = Some(format!("{prefix}{i}"));
            p.name = format!("{prefix}_{i}");
            team.push(p);
        }
    };
    double(&mut b.allies.players, "90");
    double(&mut b.enemies.players, "91");
    assert_eq!((b.allies.players.len(), b.enemies.players.len()), (12, 12));
    let m_12 = Model { battle: Some(b), ..Default::default() };
    let ape_fit = super::page(&m_12, &Lists::default(), &View { tab: Tab::Roster, size: (1060.0, PAGE_H), prefs: Prefs { ape: true, ..Default::default() }, ..view() }, &Flat);
    assert!(ape_fit.pane.is_none(), "12v12 海猴式 阵容 must fit in PAGE_H={PAGE_H} without a scroll bar");
    let ape_tight = super::page(&m_12, &Lists::default(), &View { tab: Tab::Roster, size: (1060.0, PAGE_H - 1.0), prefs: Prefs { ape: true, ..Default::default() }, ..view() }, &Flat);
    assert!(ape_tight.pane.is_some(), "PAGE_H={PAGE_H} should be the smallest height without a scroll bar");
    const { assert!(PAGE_H >= 720.0); }

    let mut notes = radar_core::notes::Notes::default();
    for i in 1..=97 {
        notes.toggle(&format!("{}", 10_000 + i), &format!("Friend_{i}"), "好友", i);
    }
    for i in 1..=23 {
        notes.toggle(&format!("{}", 20_000 + i), &format!("Blocked_{i}"), "黑名单", 100 + i);
    }
    notes.add("30001", "Solo", "line", &radar_core::notes::Place::default(), 200);
    let got = answer();
    let history = logged(&got);
    let d_full = Lists { notes: Some(&notes), ..lists(&got, &history) };
    let empty_notes = radar_core::notes::Notes::default();
    let empty_got = Got { answer: recent::Answer::default(), down: false };
    let d_empty = Lists { notes: Some(&empty_notes), ..lists(&empty_got, &[]) };
    let mut m_live = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m_live);
    let m_review = Model { battle: Some(fixture()), past: Some((Some(Outcome::Win), Some(1200.0))), review: Some(told()), ..Default::default() };

    let open_friend = [Some("好友".to_string())];
    for (tab, m, d, open) in [
        (Tab::Roster, &m_12, &d_full, false),
        (Tab::Focus, &Model::default(), &d_empty, false),
        (Tab::Focus, &m_live, &d_full, false),
        (Tab::Focus, &m_review, &d_full, false),
        (Tab::Numbers, &m_live, &d_full, false),
        (Tab::History, &Model::default(), &d_full, false),
        (Tab::Stats, &Model::default(), &d_empty, false),
        (Tab::Stats, &Model::default(), &d_full, false),
        (Tab::Settings, &Model::default(), &d_full, false),
        (Tab::Notebook, &Model::default(), &d_empty, false),
        (Tab::Notebook, &Model::default(), &d_full, false),
        (Tab::Notebook, &Model::default(), &d_full, true),
        (Tab::Help, &Model::default(), &d_full, false),
    ] {
        let lists = Lists { book_open: if open { &open_friend } else { &[] }, ..*d };
        let p = super::page(m, &lists, &View { tab, size: (1060.0, 440.0), ..view() }, &Flat);
        assert_eq!(p.wanted, PAGE_H, "{tab:?} open={open}");
    }
    let replay = replayed();
    let p = super::page(&replay.model(), &Lists { playback: Some(&replay), ..d_full }, &View { tab: Tab::Focus, from: Tab::Settings, size: (1060.0, 440.0), ..view() }, &Flat);
    assert_eq!(p.wanted, PAGE_H + playback::STRIP);
}

#[test]
fn a_division_part_is_marked_only_alone_and_a_super_unicum_over_a_unicum() {
    let b = fixture();
    let mut p = b.allies.players[0].clone();
    (p.flags, p.score) = (Flags { division_carried: true, ..Flags::default() }, Some(2200.0));
    p.overall.as_mut().unwrap().solo_win_rate = Some(56.0);
    let account: i64 = p.account_id.clone().unwrap().parse().unwrap();
    // no frame yet: who sails with whom is not known, and no pull-based strength tags
    assert!(super::roster::tags_in(&Model::default(), &p).is_empty());
    let mut m = Model::default();
    play(&mut m);
    use radar_core::live::divisions as div;
    m.frame.as_mut().unwrap().pulls = vec![div::PlayerPull { account, points: 9.0 }];
    m.frame.as_mut().unwrap().divisions.clear();
    assert_eq!(super::roster::tags_in(&m, &p), ["大佬", "车队组件"]);
    m.frame.as_mut().unwrap().divisions = vec![div::Division { ally: true, accounts: vec![account, 7], points: 1.0, record: None, kind: div::Kind::Plain, core: None }];
    assert_eq!(super::roster::tags_in(&m, &p), ["大佬"]);
    let star = crate::battle::Player { flags: Flags { super_boss: true, ..Flags::default() }, ..p };
    assert_eq!(super::roster::tags_in(&m, &star), ["超级大佬"]);
}

#[test]
fn divisions_go_together_or_apart_as_picked_whichever_the_rows() {
    use crate::view::Layout;
    use radar_core::live::divisions as div;
    // a layout.json from before has no pick: unpicked defaults to grouped together; one written without a pick keeps none
    let old: Layout = serde_json::from_str(r#"{"ape": true}"#).unwrap();
    assert_eq!(old.group, None);
    assert!(!serde_json::to_string(&Layout::default()).unwrap().contains("group"));
    assert_eq!(serde_json::from_str::<Layout>(r#"{"group": false}"#).unwrap().group, Some(false));
    assert!(Prefs::default().together() && Prefs { ape: false, ..Prefs::default() }.together());
    assert!(!Prefs { ape: true, group: Some(false), ..Prefs::default() }.together());

    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let allies = &m.battle.as_ref().unwrap().allies.players;
    let (a, b) = (allies.len() - 2, allies.len() - 1);
    let id = |i: usize| -> i64 { allies[i].account_id.clone().unwrap().parse().unwrap() };
    let accounts = vec![id(a), id(b)];
    m.frame.as_mut().unwrap().divisions = vec![div::Division { ally: true, accounts, points: 5.0, record: None, kind: div::Kind::Plain, core: None }];
    // the allies' rows top down
    let order = |v: &View| {
        let mut rows: Vec<(f32, usize)> = page(&m, v).hits.into_iter().filter_map(|(r, h)| match h { Hit::Player(false, i) => Some((r.y, i)), _ => None }).collect();
        rows.sort_by(|x, y| x.0.total_cmp(&y.0));
        rows.into_iter().map(|r| r.1).collect::<Vec<_>>()
    };
    let roster = |ape, group| View { tab: Tab::Roster, size: (1060.0, 1200.0), prefs: Prefs { ape, group, ..Prefs::default() }, ..view() };
    let chips = |v: &View| page(&m, v).tips.iter().filter(|t| t.1 == "division_chip").count();
    // 海猴式 rows, the division together: the two on top under its line, no chip
    let v = roster(true, Some(true));
    assert_eq!(order(&v)[..2], [a, b]);
    assert!(texts(&page(&m, &v)).contains(&"2人普通车") && chips(&v) == 0);
    // 自定义 rows, the division apart: where their classes put them, each with a chip
    let v = roster(false, Some(false));
    assert_eq!(order(&v)[order(&v).len() - 2..], [a, b]);
    assert!(!texts(&page(&m, &v)).contains(&"2人普通车") && chips(&v) == 2);
    // unpicked: both 海猴式 and 自定义 keep divisions grouped together; explicit false in 海猴式 draws chips
    assert_eq!(order(&roster(true, None))[..2], [a, b]);
    assert_eq!(chips(&roster(true, None)), 0);
    assert_eq!(order(&roster(false, None))[..2], [a, b]);
    assert_eq!(chips(&roster(false, None)), 0);
    assert_eq!(chips(&roster(true, Some(false))), 2);
}

#[test]
fn a_mark_with_no_room_beside_the_ship_goes_after_the_name() {
    let b = fixture();
    let mut m = Model { battle: Some(b), did: vec![crate::battle::PlayerNow { account: 1, ..Default::default() }], ..Default::default() };
    play(&mut m);
    {
        let p = &mut m.battle.as_mut().unwrap().allies.players[0];
        // a 3-character ship keeps 45 of the ~98 the names have; 团队短板 takes 55
        (p.ship.id, p.ship.name, p.is_self) = ("no-such-ship".into(), "莫斯科".into(), false);
        (p.flags.novice, p.flags.afk_bot) = (false, false);
        let account: i64 = p.account_id.as_ref().unwrap().parse().unwrap();
        m.frame.as_mut().unwrap().pulls = vec![radar_core::live::divisions::PlayerPull { account, points: -9.0 }];
    }
    let p = &m.battle.as_ref().unwrap().allies.players[0];
    assert!(p.overall.is_some() && super::roster::tags_in(&m, p) == ["团队短板"]);
    // the user himself is never marked 团队短板
    let me = crate::battle::Player { is_self: true, ..p.clone() };
    assert!(super::roster::tags_in(&m, &me).is_empty());
    // a battle under way: its centre figure is 12 wider, which leaves the names ~90 at 1060
    let roster = View { tab: Tab::Roster, size: (1060.0, 900.0), ..view() };
    let p = page(&m, &roster);
    // the ship is drawn styled, so the name is what the mark is checked against: on its line, after it, the name cut
    let name = m.battle.as_ref().unwrap().allies.players[0].name.clone();
    let find = |f: &dyn Fn(&str) -> bool| boxes(&p).into_iter().find(|b| f(&b.0)).unwrap_or_else(|| panic!("{:?}", texts(&p))).1;
    let (name, mark) = (find(&|t| t.ends_with('…') && name.starts_with(t.trim_end_matches('…'))), find(&|t| t == "团队短板"));
    assert!((mark.y - name.y).abs() < 4.0 && mark.x > name.x + name.w, "{name:?} {mark:?}");
}

#[test]
fn a_new_install_says_its_older_replays_wait_for_the_import() {
    let got = answer();
    let history = logged(&got);
    let fresh = Got { answer: recent::Answer { unread_before: Some("20261217_200000".into()), ..got.answer.clone() }, down: false };
    let settings = |g: &Got| super::page(&Model::default(), &lists(g, &history), &View { tab: Tab::Settings, size: (840.0, 1500.0), ..view() }, &Flat);
    assert!(texts(&settings(&fresh)).contains(&settings::UNREAD));
    assert!(!texts(&settings(&got)).contains(&settings::UNREAD) && texts(&settings(&got)).contains(&"补近 30 天的历史 ›"));
}

/// Bug (2026-12-18): a first start jumps to 设置 to point at 导入录像, but with the window at its fixed height the row was
/// below the fold, in the third card. It must be whole on show unscrolled, in every language and at either width.
#[test]
fn a_first_start_sees_import_unscrolled() {
    let got = answer();
    let history = logged(&got);
    let fresh = Got { answer: recent::Answer { unread_before: Some("20261217_200000".into()), ..got.answer.clone() }, down: false };
    for lang in [Lang::Zh, Lang::Tw, Lang::En, Lang::Ja] {
        for w in [840.0, 1060.0] {
            let d = Lists { mod_in: true, friends: Some(radar_core::streamer::Link::Waiting), ..lists(&fresh, &history) };
            let v = View { tab: Tab::Settings, size: (w, super::PAGE_H), prefs: Prefs { lang, streamer: true, ..Default::default() }, ..view() };
            let p = super::page(&Model::default(), &d, &v, &Flat);
            let r = p.hits.iter().find(|h| h.1 == Hit::Import).unwrap_or_else(|| panic!("no 导入录像 in {lang:?} at {w}")).0;
            assert!(r.y >= super::NAV && r.y + r.h <= super::PAGE_H, "导入录像 at {r:?} is off the unscrolled page ({lang:?}, {w} wide)");
            // the card's own title, not the 数据 tab's "Numbers"
            assert!(lang != Lang::En || texts(&p).contains(&"Backup & Replays"), "{:?}", texts(&p));
        }
    }
}

#[test]
fn replay_import_shows_progress_waiting_and_imported_tip() {
    assert!(!fixture().imported);
    let mut raw: serde_json::Value = serde_json::from_str(BATTLE).unwrap();
    raw["imported"] = serde_json::json!(true);
    assert!(serde_json::from_value::<Battle>(raw).unwrap().imported);

    let got = answer();
    let mut history = logged(&got);
    let waiting: Vec<String> = got.answer.battles.values().rev().filter(|b| recent::BattleMode::from_key(&b.mode) == Some(recent::BattleMode::Pvp) && !recent::openable(b)).take(2).map(|b| b.id.clone()).collect();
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
    let idle = super::page(&Model::default(), &lists(&got, &history), &View { tab: Tab::Settings, size: (840.0, 1500.0), ..view() }, &Flat);
    assert_eq!(idle.hits.iter().filter(|h| h.1 == Hit::Import).count(), 1);
    assert!(["导入录像", "补近 30 天的历史 ›"].iter().all(|t| texts(&idle).contains(t)));
    let busy = super::page(&Model::default(), &lists(&importing, &history), &View { tab: Tab::Settings, size: (840.0, 1500.0), ..view() }, &Flat);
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
        // Respect PushClip/PopClip so rows scrolled above the list viewport aren't compared with the fixed header
        let mut clips: Vec<Rect> = Vec::new();
        let mut b: Vec<(String, Rect)> = Vec::new();
        for i in &p.scene.items {
            match &i.kind {
                Kind::PushClip { rect, .. } => clips.push(*rect),
                Kind::PopClip => {
                    clips.pop();
                }
                Kind::Text { text, x, y, align, size, weight, .. } if i.id.0 != "tip" && !text.trim().is_empty() => {
                    let w = Flat.width(text, Style::face(()), *size, *weight);
                    let left = match align {
                        Align::Left => *x,
                        Align::Center => x - w / 2.0,
                        Align::Right => x - w,
                    };
                    let r = Rect::new(left, *y, w, *size);
                    // `y` is the baseline: the glyph sits roughly in [y - size, y].
                    if clips.iter().all(|c| r.y > c.y && r.y - r.h < c.bottom()) {
                        b.push((text.clone(), r));
                    }
                }
                _ => {}
            }
        }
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
    let at = |d: Lists, update: Update| super::page(&Model::default(), &d, &View { tab: Tab::Settings, size: (840.0, 1500.0), update, ..view() }, &Flat);
    let (none, found) = (Lists::default(), Lists { release: Some(&r), ..Lists::default() });
    let row = |d: Lists, update: Update| texts(&at(d, update)).iter().find_map(|t| t.strip_prefix(&format!("v{} · ", running()))).map(str::to_owned).unwrap();
    assert_eq!([row(none, Update::Idle), row(none, Update::Checking), row(none, Update::Latest), row(none, Update::Failed(DOWN))], ["点一下检查 ›", "正在检查 ›", "已是最新 ›", "连不上更新服务器 ›"]);
    assert_eq!(row(found, Update::Found), "有新版 v9.9.9 ›");
    let p = at(none, Update::Latest);
    assert!(texts(&p).contains(&"自动更新") && p.hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::Update)) && p.hits.iter().any(|h| h.1 == Hit::Check));
    assert!(serde_json::from_str::<Prefs>("{}").unwrap().update, "a settings file from before the choice: on");
    // the window: Argus-style before-update dialog with fallback notes when no changelog is attached
    let p = at(found, Update::Asking);
    assert!(["海猴通鉴 v9.9.9 已准备就绪", "重启并更新", "稍后"].iter().all(|t| texts(&p).contains(t)));
    assert_eq!((p.hits.iter().map(|h| h.1).collect::<Vec<_>>(), p.tips.len()), (vec![Hit::FoldAll, Hit::Release(0), Hit::Releases, Hit::UpdateNow, Hit::UpdateLater], 0));
    let p_open = super::page(&Model::default(), &found, &View { tab: Tab::Settings, size: (840.0, 1500.0), update: Update::Asking, fold: 1, ..view() }, &Flat);
    assert!(["修了一个问题", "加了自动更新", "折叠所有"].iter().all(|t| texts(&p_open).contains(t)));
    // the one-time window that says 个人修正 is now on: alone it answers only 知道了; the update window goes first
    let told = |update| super::page(&Model::default(), &none, &View { told: true, update, ..view() }, &Flat);
    let p = told(Update::Idle);
    assert!(["「个人修正」已默认打开", "知道了"].iter().all(|t| texts(&p).contains(t)) && p.hits.iter().map(|h| h.1).eq([Hit::Told]));
    assert!(!texts(&super::page(&Model::default(), &found, &View { told: true, update: Update::Asking, ..view() }, &Flat)).contains(&"知道了"));
    // the old friends mod taken out: said in red, with 个人修正's lines under it when both are due, and one 知道了
    let both = super::page(&Model::default(), &none, &View { told: true, purged: true, ..view() }, &Flat);
    let said = ["修复了导入黑名单/主播模式导致的游戏卡顿bug", "「主播模式」已关闭，需要的请在 设置 里重新打开", "「个人修正」已默认打开", "知道了"];
    assert!(said.iter().all(|t| texts(&both).contains(t)) && both.hits.iter().map(|h| h.1).eq([Hit::Told]));
    let alone = super::page(&Model::default(), &none, &View { purged: true, ..view() }, &Flat);
    assert!(texts(&alone).contains(&said[0]) && !texts(&alone).contains(&said[2]));
    assert!(!texts(&super::page(&Model::default(), &none, &View { share_ask: true, purged: true, ..view() }, &Flat)).contains(&"确定"), "after it");
    // the one-time window about the author's server: the two tick boxes as they stand and 确定, after the one above
    assert!(!serde_json::from_str::<Prefs>("{}").unwrap().share_asked, "a settings file from before it: asked");
    let share = |told, relay| super::page(&Model::default(), &none, &View { share_ask: true, told, prefs: Prefs { relay, ..Prefs::default() }, ..view() }, &Flat);
    let p = share(false, false);
    let modes = (0..4).map(|i| Hit::Toggle(Toggle::Upload(i)));
    let want: Vec<Hit> = [Hit::Toggle(Toggle::Relay)].into_iter().chain(modes).chain([Hit::Toggle(Toggle::Stats), Hit::Shared]).collect();
    assert!(texts(&p).contains(&"对局数据上传") && p.hits.iter().map(|h| h.1).eq(want));
    assert_eq!(p.scene.items.iter().filter(|i| matches!(i.kind, Kind::Icon { icon: Icon::Tick, .. })).count(), 5, "the four modes and 匿名统计 ticked, the switch not");
    assert!(share(true, true).hits.iter().map(|h| h.1).eq([Hit::Told]));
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
    // deferred restart after download while a battle is running: non-clickable settings row, waiting dialog when open
    for open in [true, false] {
        assert_eq!(row(found, Update::Waiting(open)), "这局打完后自动重启");
    }
    let p_wait_closed = at(found, Update::Waiting(false));
    assert!(!p_wait_closed.hits.iter().any(|h| matches!(h.1, Hit::Check | Hit::Manual | Hit::UpdateLater)));
    assert!(!texts(&p_wait_closed).contains(&"有新版"));
    let p_wait_open = at(found, Update::Waiting(true));
    assert!(["已更新到 v9.9.9", "这局打完后自动重启", "知道了"].iter().all(|t| texts(&p_wait_open).contains(t)));
    assert_eq!(p_wait_open.hits.iter().map(|h| h.1).collect::<Vec<_>>(), vec![Hit::UpdateLater]);
}

#[test]
fn update_and_news_dialogs_draw_changelog_scroll_and_translate() {
    let r: crate::update::Release = serde_json::from_value(serde_json::json!({
        "version": "0.1.13",
        "exe": "radar-app.exe",
        "size": 8_252_416,
        "sha256": "",
        "notes": ["fallback"],
        "sig": "",
        "changelog": crate::changelog::OWN,
    }))
    .unwrap();
    let d = Lists { release: Some(&r), from_github: true, running: Some("0.1.10"), ..Lists::default() };
    // collapsed: only row 0 expanded, 新版本 badge present once, meta row says GitHub + 8.3 MB
    let collapsed = super::page(&Model::default(), &d, &View { update: Update::Asking, fold: 1, size: (840.0, PAGE_H), ..view() }, &Flat);
    let t = texts(&collapsed);
    assert!(["海猴通鉴 v0.1.13 已准备就绪", "2026-12-18 发布", "0.1.10", "0.1.13", "下载 8.3 MB", "发布签名有效", "优先 GitHub", "展开所有", "v0.1.13", "v0.1.12", "v0.1.11", "在 GitHub 上查看", "重启并更新", "稍后"].iter().all(|s| t.contains(s)), "{t:?}");
    assert_eq!(t.iter().filter(|s| **s == "新版本").count(), 2); // right card label + row 0 badge
    assert!(t.contains(&"主播模式已关闭：") && !t.contains(&"国服和莱服："));

    // mirror + all expanded at app::MIN: card stays within window, scrollbar exists, groups ordered 注意 -> 新功能 -> 改进 -> 修复
    let mirror = Lists { from_github: false, ..d };
    let min_p = super::page(&Model::default(), &mirror, &View { update: Update::Asking, fold: u64::MAX, size: crate::app::MIN, ..view() }, &Flat);
    let mt = texts(&min_p);
    assert!(mt.contains(&"优先加速站") && mt.contains(&"折叠所有") && min_p.log.is_some());
    let card = min_p.scene.items.iter().find_map(|i| match i.kind {
        Kind::Fill { rect, radius: 12.0, .. } => Some(rect),
        _ => None,
    }).unwrap();
    assert!(card.y >= 8.0 && card.bottom() <= crate::app::MIN.1 - 8.0, "{card:?}");

    // after-update dialog: previous unknown -> 旧版; precedence Update::Asking > news > told > share
    let news_d = Lists { running: Some("0.1.13"), ..Lists::default() };
    let news_unknown = super::page(&Model::default(), &news_d, &View { news: Some(""), fold: u64::MAX, told: true, share_ask: true, size: (840.0, PAGE_H), ..view() }, &Flat);
    let nt = texts(&news_unknown);
    assert!(["海猴通鉴 v0.1.13 的更新内容", "更新前", "旧版", "当前版本", "0.1.13", "知道了"].iter().all(|s| nt.contains(s)));
    assert!(!nt.contains(&"「个人修正」已默认打开") && !nt.contains(&"确定") && !nt.contains(&"稍后"));
    // an update waiting on the battle to end goes before all three, as a failed one does
    let waiting = super::page(&Model::default(), &Lists { release: d.release, ..news_d }, &View { update: Update::Waiting(true), news: Some(""), told: true, share_ask: true, size: (840.0, PAGE_H), ..view() }, &Flat);
    let wt = texts(&waiting);
    assert!(wt.contains(&"这局打完后自动重启") && !wt.contains(&"海猴通鉴 v0.1.13 的更新内容") && !wt.contains(&"确定") && !wt.contains(&"「个人修正」已默认打开"), "{wt:?}");
    assert_eq!(news_unknown.hits.iter().filter(|h| h.1 == Hit::Seen).count(), 1);

    // Update::Asking beats news
    let blocked = super::page(&Model::default(), &d, &View { update: Update::Asking, news: Some("0.1.10"), fold: 1, size: (840.0, PAGE_H), ..view() }, &Flat);
    assert!(texts(&blocked).contains(&"重启并更新") && !texts(&blocked).contains(&"知道了"));

    // English & Japanese translations leave no Chinese behind on both dialogs
    let han = |s: &str| s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));
    for l in [Lang::En, Lang::Ja] {
        let before_l = super::page(&Model::default(), &d, &View { update: Update::Asking, fold: u64::MAX, size: (840.0, PAGE_H), prefs: Prefs { lang: l, ..Default::default() }, ..view() }, &Flat);
        let after_l = super::page(&Model::default(), &news_d, &View { news: Some("0.1.10"), fold: u64::MAX, size: (840.0, PAGE_H), prefs: Prefs { lang: l, ..Default::default() }, ..view() }, &Flat);
        if l == Lang::En {
            for p in [&before_l, &after_l] {
                let left: Vec<_> = texts(p).into_iter().filter(|s| han(s)).collect();
                assert!(left.is_empty(), "Chinese left in English dialog: {left:?}");
            }
        } else {
            assert!(texts(&after_l).contains(&"すべて折りたたむ"));
        }
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn roster_pull_dyes_one_pale_block_under_tier_ship_and_name() {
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
    let mut weights: Vec<ShipWeight> = b.everyone().map(|p| ShipWeight { account: id(p), ally: true, hp: 1.0, seen: true, dp: 0.0 }).collect();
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
        streamer: vec![],
        alerts: vec![],
        pulls,
        divisions: vec![],
    });
    let compact = View { tab: Tab::Roster, size: (1060.0, 1200.0), prefs: Prefs { ape: false, ..Default::default() }, ..view() };
    let p = page(&m, &compact);
    // A 主次 (user, 2026-12-17: "前面需要整体染色"; "染色块淡点"): one pale block under tier, ship and name, the name
    // in the pull's dark; a sunk player's block fainter and his name grey
    let block = |hex: u32, alpha: f32| p.scene.items.iter().filter(|i| matches!(i.kind, Kind::Fill { radius, color, .. } if radius == 6.0 && color == Color { a: alpha, ..roster::pale(hex) })).count();
    let text_color = |s: &str| {
        p.scene.items.iter().find_map(|i| match &i.kind {
            Kind::Text { text, color, .. } if text == s => Some(*color),
            _ => None,
        })
    };
    assert_eq!((block(0xcd3333, 1.0), text_color(&b.allies.players[0].name)), (1, Some(Color::hex(0xb02828, 1.0))));
    assert_eq!((block(0x9aa1a8, 1.0), text_color(&b.allies.players[4].name)), (1, Some(Color::hex(0x59626b, 1.0))));
    assert_eq!((block(0xb08a00, 0.75), text_color(&b.enemies.players[0].name)), (1, Some(DEAD)));
    assert_eq!((block(0x2f8000, 1.0), text_color(&b.enemies.players[3].name)), (1, Some(Color::hex(0x276b00, 1.0))));
    // no pull: grey MUTE name
    assert_eq!(text_color(&b.allies.players[3].name), Some(MUTE));
    // the tier column of each pulled player tells what the colour is
    assert_eq!(p.tips.iter().filter(|t| t.1 == "pull").count(), 4);
}

#[test]
fn traditional_ui_shows_chinese_ship_name_toggle_without_map_row() {
    let tw_settings = super::page(
        &Model::default(),
        &Lists::default(),
        &View { tab: Tab::Settings, size: (840.0, 1500.0), prefs: Prefs { lang: Lang::Tw, ..Default::default() }, ..view() },
        &Flat,
    );
    let en_settings = super::page(
        &Model::default(),
        &Lists::default(),
        &View { tab: Tab::Settings, size: (840.0, 1500.0), prefs: Prefs { lang: Lang::En, ..Default::default() }, ..view() },
        &Flat,
    );
    let ja_settings = super::page(
        &Model::default(),
        &Lists::default(),
        &View { tab: Tab::Settings, size: (840.0, 1500.0), prefs: Prefs { lang: Lang::Ja, ..Default::default() }, ..view() },
        &Flat,
    );
    // Tw keeps 中文船名 and hides 地图名; check the 显示 card bottom sits above 游戏目录
    assert!(tw_settings.hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::Zh)) && texts(&tw_settings).contains(&"中文船名"));
    assert!(!tw_settings.hits.iter().any(|h| matches!(h.1, Hit::Maps(_))));
    let streamer_bottom = tw_settings.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Streamer)).unwrap().0.bottom();
    let dir_y = tw_settings.scene.items.iter().find_map(|i| match &i.kind {
        Kind::Text { text, y, .. } if text == "遊戲目錄" => Some(*y),
        _ => None,
    }).unwrap();
    assert!(dir_y > streamer_bottom);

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
        assert!(texts(&p).iter().any(|t| t.starts_with("亚服 · ga")), "{:?}", texts(&p));
        let none = super::page(&Model::default(), &without, &View { tab, size: (840.0, 440.0), ..view() }, &Flat);
        assert!(!none.hits.iter().any(|h| h.1 == Hit::Account));
    }
    for tab in [Tab::Focus, Tab::Roster, Tab::Settings] {
        let p = super::page(&Model::default(), &with_acc, &View { tab, size: (840.0, 440.0), ..view() }, &Flat);
        assert!(!p.hits.iter().any(|h| h.1 == Hit::Account), "{tab:?}");
    }
}

#[test]
fn a_clan_battles_alerts_are_told() {
    let says = |kind: &str, value| Alert { account: 1, ally: true, kind: kind.into(), value }.says().map(|s| format!("{} {}", s.0, s.1)).unwrap();
    assert_eq!([says("torpedoed", 2.0), says("hurt", 0.52), says("fired", 0.31)], ["吃雷 2 条", "大掉血 52%", "没输出 命中31%"]);
    assert_eq!([says("ap", 0.41), says("focused", 0.5), says("one_ship", 0.62), says("sunk_in_one", 0.7)], ["吃AP 41%", "被集火 50%", "被打穿 62%", "一波沉 70%"]);
}

#[test]
fn the_mini_panel_shows_the_bands_picked_in_their_order_and_the_settled_damage_after() {
    use crate::view::{Band, Layout, BANDS_MINI, mini_size};
    // the layout file: a layout.json from before has the four of old; a band this version does not know is left out
    assert_eq!(serde_json::from_str::<Layout>(r#"{"figs": []}"#).unwrap().mini, BANDS_MINI);
    // Own and Ships were bands until the user dropped them (2026-12-17: "这俩不需要")
    let l: Layout = serde_json::from_str(r#"{"mini": ["Own", "Clock", "Mate1", "Ships", "Carry", "Why"]}"#).unwrap();
    assert_eq!(l.mini, [Some(Band::Mate1), Some(Band::Carry), Some(Band::Why), None, None, None]);
    // the window is as tall as its bands: 174 for the four of old
    assert_eq!(mini_size(&BANDS_MINI), MINI);
    assert_eq!(mini_size(&[None; 6]).1, 52.0);
    assert_eq!(mini_size(&l.mini).1, 52.0 + 3.0 * 28.0);

    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let id = |p: &crate::view::Player| -> i64 { p.account_id.clone().unwrap().parse().unwrap() };
    let allies = &m.battle.as_ref().unwrap().allies.players;
    let me = allies.iter().find(|p| p.is_self).unwrap();
    let mate = allies.iter().find(|p| !p.is_self).unwrap();
    let (me_id, mate_id, mate_name) = (id(me), id(mate), mate.name.clone());
    use radar_core::live::divisions as div;
    let frame = m.frame.as_mut().unwrap();
    frame.divisions = vec![div::Division { ally: true, accounts: vec![mate_id, me_id], points: 8.0, record: None, kind: div::Kind::Plain, core: None }];
    frame.own = Some(Own { with: 0.6, without: 0.4, target: 1e5, dealt: 2e4, division: true, even: Some(1.5e5), sure: None, credit: 0.0 });
    m.swings = vec![Swing { to: 300.0, p0: 0.5, p1: 0.62, causes: vec![Cause { kind: "sink".into(), account: Some(mate_id), ally: Some(false), zone: None, owner: None, hp: Some((0.4, 0.0)), seen: Some(true) }], score: vec![] }];
    m.did = vec![
        PlayerNow { account: me_id, damage: 46_000.0, exact: false, ratio: Some(0.92), band: Some(3), ..Default::default() },
        PlayerNow { account: mate_id, damage: 73_000.0, exact: false, band: Some(5), ..Default::default() },
    ];
    let bands = [Some(Band::Mate1), Some(Band::Carry), Some(Band::Why), Some(Band::Goal), None, None];
    let v = View { size: mini_size(&bands), prefs: Prefs { mini: bands, ..Default::default() }, ..view() };
    let p = mini(&m, &v, &Flat);
    let t = texts(&p);
    for w in ["7.3w+", "车队纸面分量", "+20.0", "+12%", "五五开还差 13.0万"] {
        assert!(t.contains(&w), "{w}: {t:?}");
    }
    assert!(t.iter().any(|x| x.contains(&mate_name)), "{t:?}");
    // in the order picked: the mate above the share, the swing above the line
    let y = |w: &str| p.scene.items.iter().find_map(|i| match &i.kind { Kind::Text { text, y, .. } if text.contains(w) => Some(*y), _ => None }).unwrap();
    assert!(y(&mate_name) < y("车队纸面分量") && y("车队纸面分量") < y("+12%") && y("+12%") < y("五五开还差"));
    assert_eq!(p.wanted, v.size.1);
    // alone, no mate band; the targets and the alert are not picked, so not drawn
    m.frame.as_mut().unwrap().divisions.clear();
    let alone = texts(&mini(&m, &v, &Flat)).into_iter().map(String::from).collect::<Vec<_>>();
    assert!(!alone.iter().any(|x| x.contains(&mate_name)) && !alone.iter().any(|x| x.starts_with('+') && x.len() > 4 && x != "+12%" && x != "+20.0"), "{alone:?}");
    // settled: the replay's damage without the plus, how much of the line was dealt, no swing any more
    m.frame.as_mut().unwrap().divisions = vec![div::Division { ally: true, accounts: vec![mate_id, me_id], points: 8.0, record: None, kind: div::Kind::Plain, core: None }];
    m.ended = true;
    m.did[0] = PlayerNow { account: me_id, damage: 51_000.0, exact: true, ratio: Some(1.1), band: Some(4), ..Default::default() };
    m.did[1] = PlayerNow { account: mate_id, damage: 81_000.0, exact: true, band: Some(6), ..Default::default() };
    let t = texts(&mini(&m, &v, &Flat)).into_iter().map(String::from).collect::<Vec<_>>();
    for w in ["8.1w", "已打够 13%"] {
        assert!(t.iter().any(|x| x == w), "{w}: {t:?}");
    }
    assert!(!t.iter().any(|x| x.ends_with("w+") || x == "+12%" || x.starts_with("五五开还差")), "{t:?}");
}

/// before the roster is in, nobody's name but the user's; off, everyone's.
#[test]
fn the_streamer_mode_draws_the_names_as_the_mod_shows_them() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let b = m.battle.as_ref().unwrap();
    let me = b.everyone().find(|p| p.is_self).unwrap().name.clone();
    let others: Vec<(String, i64)> = b.everyone().filter(|p| !p.is_self && p.status != "bot").filter_map(|p| Some((p.name.clone(), p.account_id.as_deref()?.parse().ok()?))).collect();
    let start = |n: &str| n.chars().take(4).collect::<String>();
    let shows = |t: &[&str], n: &str| t.iter().any(|x| x.contains(&start(n)));
    // the first of them kept, as a division mate is, the rest by their places in the roster
    m.frame.as_mut().unwrap().streamer = others[1..].iter().enumerate().map(|(i, (_, a))| (*a, format!("Player_{:03}", i + 3))).collect();
    let mut on = View { tab: Tab::Roster, ..view() };
    on.prefs.streamer = true;
    let p = page(&m, &on);
    let t = texts(&p);
    assert!(shows(&t, &me) && shows(&t, &others[0].0) && t.contains(&"Player_003"), "{t:?}");
    // the sample's own names are Player_02 and the like, so whole texts are compared; the mod's have three figures
    assert!(others[1..].iter().all(|(n, _)| !t.contains(&n.as_str())), "{t:?}");
    // the mod without TTaroModUtils renames the user too, by the prefix it is set to
    let my_account: i64 = b.everyone().find(|p| p.is_self).unwrap().account_id.as_deref().unwrap().parse().unwrap();
    m.frame.as_mut().unwrap().streamer.push((my_account, "Anon005".into()));
    let t = texts(&page(&m, &on)).into_iter().map(String::from).collect::<Vec<_>>();
    assert!(t.contains(&"Anon005".to_string()) && !t.contains(&me), "{t:?}");
    // before the roster: nobody's but the user's
    m.frame.as_mut().unwrap().streamer.clear();
    let t = texts(&page(&m, &on)).into_iter().map(String::from).collect::<Vec<_>>();
    assert!(t.iter().any(|x| x == "Player_???") && others.iter().all(|(n, _)| !t.contains(n)) && t.contains(&me), "{t:?}");
    // off: as they are
    let t = texts(&page(&m, &View { tab: Tab::Roster, ..view() })).into_iter().map(String::from).collect::<Vec<_>>();
    assert!(!t.iter().any(|x| x == "Player_???" || x == "Player_003") && t.contains(&others[1].0), "{t:?}");
}

#[test]
fn review_settings_upload_modes_overlap_stats_row_when_wrapped() {
    let p = super::page(
        &Model::default(),
        &Lists::default(),
        &View { tab: Tab::Settings, size: (720.0, PAGE_H), pane: down(450.0), prefs: Prefs { lang: Lang::En, ..Default::default() }, ..view() },
        &Flat,
    );
    crate::lang::set(Lang::Zh);
    let upload3 = p.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Upload(3))).map(|h| h.0).expect("Upload(3) hit missing");
    let stats = p.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Stats)).map(|h| h.0).expect("Stats hit missing");
    let click_on_stats = (upload3.x + 10.0, stats.y + stats.h / 2.0);
    let winner = p.hits.iter().find(|h| h.0.contains(click_on_stats.0, click_on_stats.1)).map(|h| h.1);
    assert!(
        upload3.bottom() <= stats.y && winner == Some(Hit::Toggle(Toggle::Stats)),
        "wrapped Upload(3) mode checkbox overlaps 匿名统计 row and steals its clicks: \
         upload3={upload3:?}, stats={stats:?}, click_at={click_on_stats:?} hits {winner:?}"
    );
}

#[test]
fn review_pane_scroll_range_ignores_narrowed_second_pass_height() {
    let mut notes = radar_core::notes::Notes::default();
    for i in 1..=12 {
        notes.toggle(&i.to_string(), &format!("Player{i}"), "黑名单", i);
    }
    for i in 1..=5 {
        notes.custom.push(format!("t{i:02}"));
    }
    notes.custom.push("a".into());
    let found: Vec<radar_core::notes::Group> = (0..25)
        .map(|_| radar_core::notes::Group { tag: "a".repeat(18), people: vec![("1".into(), "Player1".into())] })
        .collect();

    let open_black = [Some("黑名单".to_string())];
    let opened_one = (BookSec::Tag("黑名单".into()), 1);
    let d = Lists { notes: Some(&notes), found: &found, book_open: &open_black, book: Some(&opened_one), ..Lists::default() };
    let v = View { tab: Tab::Notebook, size: (1060.0, PAGE_H), pane: down(1e5), ..view() };
    let p = super::page(&Model::default(), &d, &v, &Flat);
    let pane = p.pane.expect("Notebook page should scroll");
    assert!(
        p.hits.iter().any(|h| h.1 == Hit::BookDropPerson),
        "Pass 1 ignored the 10px scrollbar narrowing of Pass 2, making pane.content ({}) too short \
         and clipping 从小本本删除 out of reach at max scroll",
        pane.content
    );
}

#[test]
fn max_scroll_shows_last_hit_on_settings_and_notebook_at_every_width() {
    let mut notes = radar_core::notes::Notes::default();
    for i in 1..=12 {
        notes.toggle(&i.to_string(), &format!("Player{i}"), "黑名单", i);
    }
    for i in 1..=10 {
        notes.custom.push(format!("tag_{i:02}"));
    }
    let found: Vec<radar_core::notes::Group> = (0..25)
        .map(|_| radar_core::notes::Group { tag: "a".repeat(18), people: vec![("1".into(), "Player1".into())] })
        .collect();
    let d = Lists { notes: Some(&notes), found: &found, ..Lists::default() };

    for w in [720.0, 840.0, 1060.0] {
        let pane_left = if super::is_compact((w, PAGE_H)) { 0.0 } else { SIDE };
        let vs = View { tab: Tab::Settings, size: (w, PAGE_H), pane: down(1e5), ..view() };
        let ps = super::page(&Model::default(), &Lists::default(), &vs, &Flat);
        let pane_s = ps.pane.expect("Settings should scroll at PAGE_H");
        let (last_rect_s, last_hit_s) = ps.hits.iter().take_while(|h| h.1 != Hit::PaneBar).last().copied().expect("Settings should have body hits");
        assert_eq!(last_hit_s, Hit::Replay, "Settings last hit at width {w}");
        assert!(
            last_rect_s.y >= NAV && last_rect_s.bottom() <= PAGE_H && (last_rect_s.h - 48.0).abs() < 0.01 && last_rect_s.x >= pane_left && last_rect_s.right() <= pane_s.track().x,
            "Settings last hit {last_rect_s:?} not fully visible at max scroll (width {w}, pane {pane_s:?})"
        );

        // the first tag section open, and person 1 opened in it (merged onto the key-based fold state)
        let first = super::notebook_sections(&notes)[0].clone();
        let open = [first.clone()];
        let opened = (first.map_or(BookSec::Untagged, BookSec::Tag), 1);
        let vn = View { tab: Tab::Notebook, size: (w, PAGE_H), pane: down(1e5), ..view() };
        let pn = super::page(&Model::default(), &Lists { book_open: &open, book: Some(&opened), ..d }, &vn, &Flat);
        let pane_n = pn.pane.expect("Notebook should scroll at PAGE_H");
        let (last_rect_n, last_hit_n) = pn.hits.iter().take_while(|h| h.1 != Hit::PaneBar).last().copied().expect("Notebook should have body hits");
        assert_eq!(last_hit_n, Hit::BookDropPerson, "Notebook last hit at width {w}");
        assert!(
            last_rect_n.y >= NAV && last_rect_n.bottom() <= PAGE_H && (last_rect_n.h - 26.0).abs() < 0.01 && last_rect_n.x >= pane_left && last_rect_n.right() <= pane_n.track().x,
            "Notebook last hit {last_rect_n:?} not fully visible at max scroll (width {w}, pane {pane_n:?})"
        );
    }
}

#[test]
fn review_delete_confirm_title_fails_translation_for_long_cjk_tag_or_name() {
    let mut notes = radar_core::notes::Notes::default();
    notes.make("1", "戦艦大和の艦長さん", "亚服开黑车队分组", 10);
    notes.make("2", "Bob", "排位", 20);
    let d = Lists { notes: Some(&notes), ..Lists::default() };

    for lang in [Lang::En, Lang::Ja, Lang::Tw] {
        let drop_tag = super::page(
            &Model::default(),
            &Lists { drop_tag: Some("亚服开黑车队分组"), ..d },
            &View { tab: Tab::Notebook, size: (1060.0, PAGE_H), prefs: Prefs { lang, ..Default::default() }, mod_ask: Some(Ask::DropTag), ..view() },
            &Flat,
        );
        let t_tag = texts(&drop_tag);
        assert!(
            !t_tag.iter().any(|s| s.contains("删掉「") || s.contains("」这组")),
            "DropTag title remained in Simplified Chinese for {lang:?}: {t_tag:?}"
        );

        let drop_person = super::page(
            &Model::default(),
            &d,
            &View { tab: Tab::Notebook, size: (1060.0, PAGE_H), prefs: Prefs { lang, ..Default::default() }, mod_ask: Some(Ask::DropPerson(1)), ..view() },
            &Flat,
        );
        let t_person = texts(&drop_person);
        assert!(
            !t_person.iter().any(|s| s.contains("从小本本删除 ")),
            "DropPerson title remained in Simplified Chinese for {lang:?}: {t_person:?}"
        );
    }

    let custom_match = super::page(
        &Model::default(),
        &Lists { drop_tag: Some("排位"), ..d },
        &View { tab: Tab::Notebook, size: (1060.0, PAGE_H), prefs: Prefs { lang: Lang::En, ..Default::default() }, mod_ask: Some(Ask::DropTag), ..view() },
        &Flat,
    );
    let t_custom = texts(&custom_match);
    crate::lang::set(Lang::Zh);
    assert!(
        t_custom.iter().any(|s| s.contains("排位")) && !t_custom.iter().any(|s| s.contains("Ranked")),
        "custom tag \"排位\" was wrongly translated via lang.json in DropTag confirm title: {t_custom:?}"
    );
}

#[test]
fn review_settings_data_card_heading_translated_as_numbers_in_english() {
    let p = super::page(
        &Model::default(),
        &Lists::default(),
        &View { tab: Tab::Settings, size: (1060.0, 1500.0), prefs: Prefs { lang: Lang::En, ..Default::default() }, ..view() },
        &Flat,
    );
    crate::lang::set(Lang::Zh);
    let pane_numbers: Vec<(&str, f32)> = p
        .scene
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            Kind::Text { text, y, .. } if *y >= NAV && text == "Numbers" => Some((text.as_str(), *y)),
            _ => None,
        })
        .collect();
    assert!(
        pane_numbers.is_empty(),
        "Settings 数据 card heading was translated as \"Numbers\" (from Tab::Numbers) instead of \"Data\": {pane_numbers:?}"
    );
}

fn roomy_boundary_roster() -> Model {
    use radar_core::live::divisions as div;
    let mut b = fixture();
    b.allies.players.extend(b.allies.players.clone());
    b.enemies.players.extend(b.enemies.players.clone());
    let sample_overall = b.allies.players.iter().find_map(|p| p.overall.clone()).expect("fixture overall");
    for (i, p) in b.allies.players.iter_mut().enumerate() {
        p.account_id = Some(format!("{}", 1001 + i));
        p.status = "ready".into();
        p.pending.clear();
        p.is_self = false;
        p.flags = Flags::default();
        p.score = Some(if i < 10 { 2000.0 } else { 1000.0 });
        p.overall.get_or_insert_with(|| sample_overall.clone());
    }
    for (i, p) in b.enemies.players.iter_mut().enumerate() {
        p.account_id = Some(format!("{}", 2001 + i));
        p.status = "ready".into();
        p.pending.clear();
        p.is_self = false;
        p.flags = Flags::default();
        p.score = Some(1000.0);
        p.overall.get_or_insert_with(|| sample_overall.clone());
    }
    let mut m = Model { battle: Some(b), ..Default::default() };
    play(&mut m);
    let frame = m.frame.as_mut().unwrap();
    frame.pulls = (1001..=1010).map(|account| div::PlayerPull { account, points: 5.0 }).collect();
    frame.divisions = vec![
        div::Division { ally: true, accounts: vec![1001, 1002], points: 2.0, record: None, kind: div::Kind::Plain, core: None },
        div::Division { ally: true, accounts: vec![1003, 1004], points: 2.0, record: None, kind: div::Kind::Plain, core: None },
        div::Division { ally: true, accounts: vec![1005, 1006], points: 2.0, record: None, kind: div::Kind::Plain, core: None },
    ];
    m
}

#[test]
fn review2_narrowed_pass_shrinking_below_viewport_returns_unscrollable_overflow() {
    let m = roomy_boundary_roster();
    // At w=976: wide half=332 >= ROOMY(330) -> roomy header (+32px) -> bottom=724 > PAGE_H(720), content=693 > area.h(667).
    // Narrowed by BAR=10: half=327 < ROOMY(330) -> compact header -> bottom=692, content=661 < area.h(667) -> pane flips to None.
    let v = View { tab: Tab::Roster, size: (976.0, PAGE_H), ..view() };
    let p = super::page(&m, &Lists::default(), &v, &Flat);
    let card_bottom = p
        .scene
        .items
        .iter()
        .filter_map(|i| match &i.kind {
            Kind::Fill { rect, color, .. } if *color == WHITE && rect.x >= SIDE => Some(rect.bottom()),
            _ => None,
        })
        .fold(0.0f32, f32::max);
    assert!(
        p.pane.is_some() || card_bottom <= PAGE_H,
        "narrowed Pass 2 shrank Roster across ROOMY so pane flipped to None, leaving Pass 1's overflowing \
         wide card (bottom={card_bottom:.1} > PAGE_H={PAGE_H}) unclipped and with no scrollbar (pane={:?})",
        p.pane
    );
}

#[test]
fn page_scroll_pass_invariant_across_widths() {
    let roster_m = roomy_boundary_roster();

    let mut notes = radar_core::notes::Notes::default();
    for i in 1..=12 {
        notes.toggle(&i.to_string(), &format!("Player{i}"), "黑名单", i);
    }
    for i in 1..=10 {
        notes.custom.push(format!("tag_{i:02}"));
    }
    let found: Vec<radar_core::notes::Group> = (0..25)
        .map(|_| radar_core::notes::Group { tag: "a".repeat(18), people: vec![("1".into(), "Player1".into())] })
        .collect();
    let first = super::notebook_sections(&notes)[0].clone();
    let open = [first.clone()];
    let opened = (first.map_or(BookSec::Untagged, BookSec::Tag), 1);
    let notebook_d = Lists { notes: Some(&notes), found: &found, book_open: &open, book: Some(&opened), ..Lists::default() };

    let card_bottom = |p: &Page| {
        p.scene
            .items
            .iter()
            .filter_map(|i| match &i.kind {
                Kind::Fill { rect, color, .. } if *color == WHITE && rect.x >= SIDE => Some(rect.bottom()),
                _ => None,
            })
            .fold(0.0f32, f32::max)
    };

    let empty_m = Model::default();
    let empty_d = Lists::default();
    let cases: [(&str, &Model, &Lists, Tab); 3] = [
        ("阵容", &roster_m, &empty_d, Tab::Roster),
        ("设置", &empty_m, &empty_d, Tab::Settings),
        ("小本本", &empty_m, &notebook_d, Tab::Notebook),
    ];

    let mut roster_saw_none = false;
    let mut roster_saw_some = false;

    for (name, m, d, tab) in cases {
        let base_view = View { tab, prefs: Prefs { ape: false, ..Prefs::default() }, ..view() };
        for w_int in (crate::app::MIN.0 as usize..=1200).step_by(2) {
            let w = w_int as f32;
            let p0 = super::page(m, d, &View { size: (w, PAGE_H), ..base_view }, &Flat);
            if let Some(bar) = p0.pane {
                if tab == Tab::Roster {
                    roster_saw_some = true;
                }
                let p_max = super::page(m, d, &View { size: (w, PAGE_H), pane: down(1e5), ..base_view }, &Flat);
                assert_eq!(p_max.pane, Some(bar), "{name} width {w}: bar mismatch at max scroll");

                let full = super::page(m, d, &View { size: (w - BAR, 4000.0), ..base_view }, &Flat);
                assert!(full.pane.is_none(), "{name} width {w}: reference tall page should not scroll");

                let (ref_rect, ref_hit) = full
                    .hits
                    .iter()
                    .copied()
                    .filter(|(r, _)| r.y >= NAV)
                    .max_by(|(a, _), (b, _)| a.bottom().total_cmp(&b.bottom()))
                    .unwrap_or_else(|| panic!("{name} width {w}: reference should have body hits"));

                let max_body_hits: Vec<_> = p_max.hits.iter().copied().take_while(|h| h.1 != Hit::PaneBar).collect();
                let (shown_rect, _) = max_body_hits
                    .iter()
                    .copied()
                    .filter(|(_, h)| *h == ref_hit)
                    .max_by(|(a, _), (b, _)| a.bottom().total_cmp(&b.bottom()))
                    .unwrap_or_else(|| {
                        panic!("{name} width {w}: bottom-most hit {ref_hit:?} missing at max scroll (bar={bar:?})")
                    });
                assert!(
                    shown_rect.y >= NAV
                        && shown_rect.bottom() <= PAGE_H
                        && (shown_rect.h - ref_rect.h).abs() < 0.01
                        && shown_rect.x >= if super::is_compact((w, PAGE_H)) { 0.0 } else { SIDE }
                        && shown_rect.right() <= bar.track().x,
                    "{name} width {w}: bottom-most hit {ref_hit:?} ({shown_rect:?}, expected h={}) not fully visible at max scroll (bar={bar:?})",
                    ref_rect.h
                );

                let (last_rect, last_hit) = max_body_hits
                    .last()
                    .copied()
                    .unwrap_or_else(|| panic!("{name} width {w}: max scroll should have body hits"));
                assert!(
                    last_rect.y >= NAV && last_rect.bottom() <= PAGE_H,
                    "{name} width {w}: last body hit {last_hit:?} ({last_rect:?}) out of viewport at max scroll"
                );
            } else {
                if tab == Tab::Roster {
                    roster_saw_none = true;
                }
                for (r, hit) in &p0.hits {
                    assert!(
                        r.bottom() <= PAGE_H,
                        "{name} width {w}: unclipped hit {hit:?} ({r:?}) overflows PAGE_H={PAGE_H}"
                    );
                }
                let bottom = card_bottom(&p0);
                assert!(
                    bottom <= PAGE_H,
                    "{name} width {w}: unclipped card bottom ({bottom:.1}) > PAGE_H={PAGE_H}"
                );

                let p_down = super::page(m, d, &View { size: (w, PAGE_H), pane: down(1e5), ..base_view }, &Flat);
                assert!(
                    p_down.pane.is_none(),
                    "{name} width {w}: pane should stay None when already scrolled"
                );
                for (r, hit) in &p_down.hits {
                    assert!(
                        r.bottom() <= PAGE_H,
                        "{name} width {w}: scrolled-to-fit hit {hit:?} ({r:?}) overflows PAGE_H={PAGE_H}"
                    );
                }
                let down_bottom = card_bottom(&p_down);
                assert!(
                    down_bottom <= PAGE_H,
                    "{name} width {w}: scrolled-to-fit card bottom ({down_bottom:.1}) > PAGE_H={PAGE_H}"
                );
            }
        }
    }

    assert!(
        roster_saw_none || roster_saw_some,
        "Roster width sweep should exercise at least one scroll state (none={roster_saw_none}, some={roster_saw_some})"
    );
    assert!(roster_saw_some, "12v12 roster with divisions should scroll at PAGE_H");
}

#[test]
fn review2_share_dialog_upload_modes_overlap_stats_and_relay() {
    let overlaps = |a: Rect, b: Rect| a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom();
    let card_of = |p: &Page| {
        p.scene
            .items
            .iter()
            .find_map(|i| match &i.kind {
                Kind::Fill { rect, color, .. } if i.id.0 == "share" && *color == WHITE => Some(*rect),
                _ => None,
            })
            .expect("share white card")
    };

    // 1. Even on a single strip with Flat, 34px row step vs 40px hit rects causes 6px overlaps with both Relay and Stats.
    let p1 = super::page(
        &Model::default(),
        &Lists::default(),
        &View { share_ask: true, size: (720.0, PAGE_H), ..view() },
        &Flat,
    );
    let relay = p1.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Relay)).map(|h| h.0).expect("Relay hit");
    let up0 = p1.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Upload(0))).map(|h| h.0).expect("Upload(0) hit");
    let stats1 = p1.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Stats)).map(|h| h.0).expect("Stats hit");
    let shared1 = p1.hits.iter().find(|h| h.1 == Hit::Shared).map(|h| h.0).expect("Shared hit");
    let card1 = card_of(&p1);
    for (i, &(ra, ha)) in p1.hits.iter().enumerate() {
        for &(rb, hb) in &p1.hits[i + 1..] {
            assert!(!overlaps(ra, rb), "single-strip share hits overlap: {ha:?} ({ra:?}) vs {hb:?} ({rb:?})");
        }
    }
    assert!(shared1.bottom() + 24.0 <= card1.bottom() + 0.5, "shared1={shared1:?} card1={card1:?}");

    // 2. When mode labels wrap to 2 strips (e.g. Japanese font 1.1x wider than Flat), settings::modes steps by 40px
    // while share() only advances by 34px * strips, so strip 1 overlaps 匿名统计 by 12px and steals clicks on its box.
    struct WideJa;
    impl TextMeasure for WideJa {
        fn width(&self, text: &str, face: Face, size: f32, weight: u16) -> f32 {
            Flat.width(text, face, size, weight) * 1.1
        }
    }
    let p2 = super::page(
        &Model::default(),
        &Lists::default(),
        &View { share_ask: true, size: (720.0, PAGE_H), prefs: Prefs { lang: Lang::Ja, ..Default::default() }, ..view() },
        &WideJa,
    );
    crate::lang::set(Lang::Zh);
    let up3 = p2.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Upload(3))).map(|h| h.0).expect("Upload(3) hit");
    let stats2 = p2.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Stats)).map(|h| h.0).expect("Stats hit");
    let shared2 = p2.hits.iter().find(|h| h.1 == Hit::Shared).map(|h| h.0).expect("Shared hit");
    let card2 = card_of(&p2);
    let click_stats_box_top = (up3.x + 10.0, stats2.y + 10.0);
    let winner = p2.hits.iter().find(|h| h.0.contains(click_stats_box_top.0, click_stats_box_top.1)).map(|h| h.1);
    for (i, &(ra, ha)) in p2.hits.iter().enumerate() {
        for &(rb, hb) in &p2.hits[i + 1..] {
            assert!(!overlaps(ra, rb), "wrapped 2-strip share hits overlap: {ha:?} ({ra:?}) vs {hb:?} ({rb:?})");
        }
    }
    assert!(card2.h > card1.h && shared2.bottom() + 24.0 <= card2.bottom() + 0.5, "card1={card1:?} card2={card2:?} shared2={shared2:?}");

    assert!(
        relay.bottom() <= up0.y && up0.bottom() <= stats1.y && up3.bottom() <= stats2.y && winner == Some(Hit::Toggle(Toggle::Stats)),
        "first-start share() dialog sizes mode strips by 34px instead of 40px: single-strip relay={relay:?} \
         upload0={up0:?} stats={stats1:?}; wrapped 2-strip upload3={up3:?} stats={stats2:?} click@{click_stats_box_top:?} -> {winner:?}"
    );
}

#[test]
fn review2_settings_import_row_unread_text_overlaps_label() {
    let got = answer();
    let history = logged(&got);
    let fresh = Got { answer: recent::Answer { unread_before: Some("20261217_200000".into()), ..got.answer.clone() }, down: false };
    let d = lists(&fresh, &history);
    let find_row = |p: &Page, label_text: &str, full_text: &str| {
        let (lx, ly, lsize, lweight) = p
            .scene
            .items
            .iter()
            .find_map(|i| match &i.kind {
                Kind::Text { text, x, y, size, weight, .. } if text == label_text => Some((*x, *y, *size, *weight)),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing label {label_text:?}"));
        let (drawn, rx, rsize, rweight) = p
            .scene
            .items
            .iter()
            .find_map(|i| match &i.kind {
                Kind::Text { text, x, y, align, size, weight, .. }
                    if (*y - ly).abs() < 6.0
                        && *align == Align::Right
                        && (text == full_text
                            || text.strip_suffix('…').is_some_and(|head| !head.is_empty() && full_text.starts_with(head))) =>
                {
                    Some((text.as_str(), *x, *size, *weight))
                }
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing right-aligned text for {full_text:?}"));
        let label_right = lx + Flat.width(label_text, Style::face(()), lsize, lweight);
        let say_left = rx - Flat.width(drawn, Style::face(()), rsize, rweight);
        (drawn.to_owned(), label_right, say_left, rweight)
    };

    for (lang, w, label_text, unread_text) in [
        (Lang::Ja, 840.0, "リプレイ取込", "古いリプレイは読み込みません。ここで直近 30 日分を補完 ›"),
        (Lang::Ja, 720.0, "リプレイ取込", "古いリプレイは読み込みません。ここで直近 30 日分を補完 ›"),
        (Lang::En, 720.0, "Import Replays", "Older replays are not read; tap to fill 30 days ›"),
    ] {
        let v = View { tab: Tab::Settings, size: (w, PAGE_H), prefs: Prefs { lang, ..Default::default() }, ..view() };
        let p = super::page(&Model::default(), &d, &v, &Flat);
        crate::lang::set(Lang::Zh);
        let (_drawn, label_right, say_left, _) = find_row(&p, label_text, unread_text);
        let pane_left = if super::is_compact((w, PAGE_H)) { 0.0 } else { SIDE };
        assert!(
            say_left >= label_right + 8.0 && say_left >= pane_left + 26.0,
            "导入录像 row right-aligned UNREAD text uses pen.text without ellipsis and overlaps the left label \
             in {lang:?} at width {w}: label_right={label_right:.1}, say_left={say_left:.1}, card_left={:.1}",
            pane_left + 26.0
        );
    }

    // At 1060 wide in Chinese, the bold first-start UNREAD text must still fit uncut and remain readable.
    let v_zh = View { tab: Tab::Settings, size: (1060.0, PAGE_H), prefs: Prefs { lang: Lang::Zh, ..Default::default() }, ..view() };
    let p_zh = super::page(&Model::default(), &d, &v_zh, &Flat);
    let (drawn_zh, label_right_zh, say_left_zh, weight_zh) = find_row(&p_zh, "导入录像", settings::UNREAD);
    assert_eq!(drawn_zh, settings::UNREAD);
    assert_eq!(weight_zh, 600);
    assert!(say_left_zh >= label_right_zh + 8.0, "zh 1060: label_right={label_right_zh:.1} say_left={say_left_zh:.1}");

    // At 720 wide in Japanese, progress and last-import result texts must also stay clear of the label.
    let importing = Got {
        answer: recent::Answer { import: Some(recent::Import { phase: "fill".into(), done: 123, total: 1024, waiting: vec![] }), ..got.answer.clone() },
        down: false,
    };
    let done_got = Got {
        answer: recent::Answer { import_last: Some(recent::ImportLast { filled: 12, skipped: 0, left: 3 }), ..got.answer.clone() },
        down: false,
    };
    for (g, full_zh) in [(&importing, "正在导入（123 / 1 024）"), (&done_got, "补了 12 局，3 局没查到 · 再补 ›")] {
        crate::lang::set(Lang::Ja);
        let full_ja = crate::lang::t(full_zh);
        crate::lang::set(Lang::Zh);
        let v_ja = View { tab: Tab::Settings, size: (720.0, PAGE_H), prefs: Prefs { lang: Lang::Ja, ..Default::default() }, ..view() };
        let p_ja = super::page(&Model::default(), &lists(g, &history), &v_ja, &Flat);
        crate::lang::set(Lang::Zh);
        let (_drawn, label_right, say_left, _) = find_row(&p_ja, "リプレイ取込", &full_ja);
        assert!(say_left >= label_right + 8.0 && say_left >= SIDE + 26.0, "ja 720 {full_ja:?}: label_right={label_right:.1} say_left={say_left:.1}");
    }
}

#[test]
fn audit_u18_2_strength_tags_use_individual_pull() {
    use radar_core::live::divisions::PlayerPull;
    let b = fixture();
    let mut base = b.allies.players[1].clone();
    base.flags = Flags::default();
    base.is_self = false;
    base.status = "ready".into();
    let account: i64 = base.account_id.as_ref().unwrap().parse().unwrap();

    let model_with_pull = |points: f64| {
        let mut m = Model { battle: Some(b.clone()), ..Default::default() };
        play(&mut m);
        m.frame.as_mut().unwrap().pulls = vec![PlayerPull { account, points }];
        m
    };

    // pull >= 12.0 -> 神佬 (with 1-decimal rounding matching log_pack / UI display)
    assert_eq!(super::roster::tags_in(&model_with_pull(12.0), &base), ["神佬"]);
    assert_eq!(super::roster::tags_in(&model_with_pull(11.99), &base), ["神佬"]);
    assert_eq!(super::roster::tags_in(&model_with_pull(15.3), &base), ["神佬"]);
    // 8.0 <= pull < 12.0 -> 大佬
    assert_eq!(super::roster::tags_in(&model_with_pull(8.0), &base), ["大佬"]);
    assert_eq!(super::roster::tags_in(&model_with_pull(7.99), &base), ["大佬"]);
    assert_eq!(super::roster::tags_in(&model_with_pull(11.94), &base), ["大佬"]);
    // -8.0 <= pull < 8.0 -> no strength tag
    for mid in [-8.01, -8.0, -4.0, 0.0, 4.0, 7.94] {
        assert!(super::roster::tags_in(&model_with_pull(mid), &base).is_empty(), "mid={mid}");
    }
    // pull < -8.0 -> 团队短板
    assert_eq!(super::roster::tags_in(&model_with_pull(-8.06), &base), ["团队短板"]);
    assert_eq!(super::roster::tags_in(&model_with_pull(-12.0), &base), ["团队短板"]);

    // super_boss precedence over both 神佬 and 大佬
    let mut star = base.clone();
    star.flags.super_boss = true;
    assert_eq!(super::roster::tags_in(&model_with_pull(14.0), &star), ["超级大佬"]);
    assert_eq!(super::roster::tags_in(&model_with_pull(9.0), &star), ["超级大佬"]);

    // hidden / unavailable / not-found profile excluded even when PlayerPull exists
    let mut hidden = base.clone();
    hidden.overall = None;
    hidden.status = "hidden".into();
    assert!(super::roster::tags_in(&model_with_pull(14.0), &hidden).is_empty());
    assert!(super::roster::tags_in(&model_with_pull(-10.0), &hidden).is_empty());
    let mut ready_no_overall = base.clone();
    ready_no_overall.overall = None;
    assert!(super::roster::tags_in(&model_with_pull(14.0), &ready_no_overall).is_empty());
    let mut not_ready = base.clone();
    not_ready.status = "unavailable".into();
    assert!(super::roster::tags_in(&model_with_pull(14.0), &not_ready).is_empty());

    // missing pulls (pre-frame or CW empty pulls) shows no strength tags even with high/low PR
    let mut high_pr = base.clone();
    high_pr.score = Some(2600.0);
    assert!(super::roster::tags_in(&Model::default(), &high_pr).is_empty());
    let mut cw = Model { battle: Some(b.clone()), ..Default::default() };
    cw.battle.as_mut().unwrap().mode = "clan".into();
    play(&mut cw);
    cw.frame.as_mut().unwrap().pulls.clear();
    assert!(super::roster::tags_in(&cw, &high_pr).is_empty());

    // self excluded from all pull-based strength tags
    let mut me = base.clone();
    me.is_self = true;
    for pts in [14.0, 9.0, -10.0] {
        assert!(super::roster::tags_in(&model_with_pull(pts), &me).is_empty(), "pts={pts}");
    }

    // novice and afk_bot excluded from 不如脚本; afk_bot excluded from 大佬/神佬
    let mut novice = base.clone();
    novice.flags.novice = true;
    assert_eq!(super::roster::tags_in(&model_with_pull(-10.0), &novice), ["新手"]);
    let mut bot = base.clone();
    bot.flags.afk_bot = true;
    assert_eq!(super::roster::tags_in(&model_with_pull(-10.0), &bot), ["脚本"]);
    assert_eq!(super::roster::tags_in(&model_with_pull(14.0), &bot), ["脚本"]);

    // updated tips translate in every language without leaving Chinese in English
    for key in ["tag_legend", "tag_boss", "tag_worse"] {
        let tip = super::TIPS[key].as_str();
        for lang in [Lang::En, Lang::Ja, Lang::Tw] {
            crate::lang::set(lang);
            let t = crate::lang::t(tip);
            assert_ne!(t, tip, "{key} {lang:?}");
            if lang == Lang::En {
                assert!(!t.chars().any(|c| c >= '\u{2e80}'), "{key}: {t}");
            }
        }
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn audit_u18_3_ship_win_and_damage_coloured_by_what_they_show() {
    let mut b = fixture();
    let render = |b: &Battle| {
        let m = Model { battle: Some(b.clone()), ..Default::default() };
        page(&m, &View { tab: Tab::Roster, size: (1060.0, 1200.0), open: Some((false, 1)), ..view() })
    };
    let color_of = |p: &Page, text: &str, size: f32| {
        p.scene
            .items
            .iter()
            .find_map(|i| match &i.kind {
                Kind::Text { text: t, size: s, color, .. } if i.id.0 == "a1" && t == text && (*s - size).abs() < 0.1 => Some(*color),
                _ => None,
            })
            .unwrap_or_else(|| panic!("missing {text:?} at size {size} in section a1"))
    };
    let red = Color::hex(0xcd3333, 1.0);
    // 1 battle, 100% WR, 8,000 dmg (shrunk ratio 1.05): ungraded (INK) in both roster (14) and card (17); battles still red
    for battles in [1.0, 19.0] {
        b.allies.players[1].ship_stats = Some(crate::battle::ShipStats {
            battles,
            win_rate: Some(100.0),
            avg_damage: Some(8000.0),
            damage_ratio: Some(0.1),
            damage_ratio_adj: Some(1.05),
        });
        let p = render(&b);
        let n = format!("{battles:.0}");
        assert_eq!(color_of(&p, &n, 14.0), red);
        assert_eq!(color_of(&p, &n, 17.0), red);
        assert_eq!(color_of(&p, "100.0%", 14.0), INK, "roster ship WR at {battles} battles");
        assert_eq!(color_of(&p, "100.0%", 17.0), INK, "card ship WR at {battles} battles");
        assert_eq!(color_of(&p, "0.8万", 14.0), INK, "roster ship damage at {battles} battles");
        assert_eq!(color_of(&p, "0.8万", 17.0), INK, "card ship damage at {battles} battles");
    }
    // 20 and 30 battles: graded by the eight-level scale in both roster and card, the damage by the raw ratio it
    // shows (0.70 red although shrunk 1.45), the shrunk one only for a log without the raw ratio
    let cyan = Color::hex(0x177a93, 1.0);
    let purple = Color::hex(0x793db6, 1.0);
    for (battles, raw, dmg) in [(20.0, Some(0.70), red), (30.0, None, purple)] {
        b.allies.players[1].ship_stats = Some(crate::battle::ShipStats {
            battles,
            win_rate: Some(57.0),
            avg_damage: Some(110000.0),
            damage_ratio: raw,
            damage_ratio_adj: Some(1.45),
        });
        let p = render(&b);
        let n = format!("{battles:.0}");
        assert_eq!(color_of(&p, &n, 14.0), INK);
        assert_eq!(color_of(&p, &n, 17.0), INK);
        assert_eq!(color_of(&p, "57.0%", 14.0), cyan, "roster ship WR at {battles} battles");
        assert_eq!(color_of(&p, "57.0%", 17.0), cyan, "card ship WR at {battles} battles");
        assert_eq!(color_of(&p, "11.0万", 14.0), dmg, "roster ship damage at {battles} battles");
        assert_eq!(color_of(&p, "11.0万", 17.0), dmg, "card ship damage at {battles} battles");
    }
}

#[test]
fn ranked_strength_marks_still_follow_pull_when_available() {
    use radar_core::live::divisions::PlayerPull;
    let b = fixture();
    let mut p = b.allies.players[1].clone();
    p.flags = Flags::default();
    p.is_self = false;
    p.status = "ready".into();
    p.ranked = Some(Ranked {
        eq: Some(RankEquiv { win_rate: Some(49.5), score: Some(2150.0), ..Default::default() }),
        ..Default::default()
    });
    let account: i64 = p.account_id.as_ref().unwrap().parse().unwrap();
    let mut m = Model { battle: Some(b), ..Default::default() };
    play(&mut m);
    m.frame.as_mut().unwrap().pulls = vec![PlayerPull { account, points: 9.0 }];
    assert_eq!(super::roster::tags_in(&m, &p), ["大佬"]);
    m.frame.as_mut().unwrap().pulls = vec![PlayerPull { account, points: 12.5 }];
    assert_eq!(super::roster::tags_in(&m, &p), ["神佬"]);
}

#[test]
fn of_past_frame_pulls_preserve_strength_tags_and_forecast() {
    use radar_core::live::divisions::PlayerPull;
    let mut b = fixture();
    let p = &mut b.allies.players[1];
    p.flags = Flags { division_carried: true, ..Flags::default() };
    p.is_self = false;
    p.status = "ready".into();
    let account: i64 = p.account_id.as_ref().unwrap().parse().unwrap();
    let past = crate::battle::Past {
        id: "20261220_120000".into(),
        battle: b,
        result: Some(crate::battle::Outcome::Win),
        duration: Some(600.0),
        account: None,
    };
    let mut m = Model::of_past(&past);
    m.frame.get_or_insert_with(Default::default).pulls = vec![PlayerPull { account, points: 12.4 }];
    assert_eq!(super::roster::tags_in(&m, &m.battle.as_ref().unwrap().allies.players[1]), ["神佬"]);
    assert_eq!(m.p(), m.forecast());
}

#[test]
fn review3_share_dialog_overflows_min_window_and_clips_ok_button() {
    struct WideJa;
    impl TextMeasure for WideJa {
        fn width(&self, text: &str, face: Face, size: f32, weight: u16) -> f32 {
            Flat.width(text, face, size, weight) * 1.1
        }
    }
    struct VeryWideJa;
    impl TextMeasure for VeryWideJa {
        fn width(&self, text: &str, face: Face, size: f32, weight: u16) -> f32 {
            Flat.width(text, face, size, weight) * 2.0
        }
    }

    let overlaps = |a: Rect, b: Rect| a.x < b.right() && b.x < a.right() && a.y < b.bottom() && b.y < a.bottom();
    let card_of = |p: &Page| {
        p.scene
            .items
            .iter()
            .find_map(|i| match &i.kind {
                Kind::Fill { rect, color, .. } if i.id.0 == "share" && *color == WHITE => Some(*rect),
                _ => None,
            })
            .expect("share white card")
    };

    let min = crate::app::MIN;
    let check = |label: &str, lang: Lang, measure: &dyn TextMeasure| -> Option<(Page, String)> {
        let p = super::page(
            &Model::default(),
            &Lists::default(),
            &View { share_ask: true, size: min, prefs: Prefs { lang, ..Default::default() }, ..view() },
            measure,
        );
        crate::lang::set(Lang::Zh);
        let card = card_of(&p);
        let shared = p.hits.iter().find(|h| h.1 == Hit::Shared).map(|h| h.0);
        let ok_fits = shared.is_some_and(|r| r.h >= 35.5 && r.bottom() <= min.1 + 0.5);
        let fits_bounds = card.x >= 0.0 && card.right() <= min.0 + 0.5 && card.y >= 0.0 && card.bottom() <= min.1 + 0.5;
        let mut overlap_msg = None;
        for (i, &(ra, ha)) in p.hits.iter().enumerate() {
            for &(rb, hb) in &p.hits[i + 1..] {
                if overlaps(ra, rb) {
                    overlap_msg = Some(format!("{label}: hits overlap {ha:?} ({ra:?}) vs {hb:?} ({rb:?})"));
                    break;
                }
            }
            if overlap_msg.is_some() {
                break;
            }
        }
        if let Some(msg) = overlap_msg {
            Some((p, msg))
        } else if !fits_bounds || !ok_fits {
            Some((
                p,
                format!(
                    "{label}: card={card:?} (bottom={:.1}, min={min:?}), Hit::Shared={shared:?}",
                    card.bottom(),
                ),
            ))
        } else {
            None
        }
    };

    let mut bad = Vec::new();
    for (label, lang) in [("Zh", Lang::Zh), ("Tw", Lang::Tw), ("En", Lang::En), ("Ja(Flat)", Lang::Ja)] {
        if let Some((_, msg)) = check(label, lang, &Flat) {
            bad.push(msg);
        }
    }
    if let Some((_, msg)) = check("Ja(WideJa)", Lang::Ja, &WideJa) {
        bad.push(msg);
    }
    if let Some((_, msg)) = check("Ja(VeryWideJa 2-strip)", Lang::Ja, &VeryWideJa) {
        bad.push(msg);
    }

    assert!(
        bad.is_empty(),
        "first-start share() dialog overflows app::MIN ({}x{}) or overlaps hits, clipping/hiding 确定/OK (Hit::Shared): {}",
        min.0,
        min.1,
        bad.join("; ")
    );

    // Forced 2-strip check at app::MIN: verify modes actually wrapped onto 2 strips without overflow or overlap.
    let p_wrap = super::page(
        &Model::default(),
        &Lists::default(),
        &View { share_ask: true, size: min, prefs: Prefs { lang: Lang::Ja, ..Default::default() }, ..view() },
        &VeryWideJa,
    );
    crate::lang::set(Lang::Zh);
    let up0 = p_wrap.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Upload(0))).map(|h| h.0).expect("Upload(0) hit");
    let up3 = p_wrap.hits.iter().find(|h| h.1 == Hit::Toggle(Toggle::Upload(3))).map(|h| h.0).expect("Upload(3) hit");
    assert!(up3.y >= up0.bottom(), "expected Upload(3) on a second strip: up0={up0:?} up3={up3:?}");

    // Normal 720-high window keeps the default 560-wide card.
    let p_norm = super::page(
        &Model::default(),
        &Lists::default(),
        &View { share_ask: true, size: (720.0, PAGE_H), ..view() },
        &Flat,
    );
    assert!((card_of(&p_norm).w - 560.0).abs() < 0.5, "normal height card width changed: {:?}", card_of(&p_norm));
}

#[test]
fn help_feedback_card_and_consent_states() {
    let blocked_v = View { tab: Tab::Help, size: (840.0, 1200.0), prefs: Prefs { share_asked: false, ..Prefs::default() }, ..view() };
    let blocked = super::page(&Model::default(), &Lists::default(), &blocked_v, &Flat);
    assert!(!blocked.hits.iter().any(|h| h.1 == Hit::Feedback));
    assert!(blocked.tips.iter().any(|(_, k)| *k == "help_feedback_consent"));
    assert!(blocked.hits.iter().any(|h| h.1 == Hit::HelpTab(HelpTab::Help)));
    assert!(blocked.hits.iter().any(|h| h.1 == Hit::HelpTab(HelpTab::Sponsor)));
    assert!(texts(&blocked).contains(&"帮助"));
    assert!(texts(&blocked).contains(&"赞赏"));

    let allowed_v = View { prefs: Prefs { share_asked: true, ..Prefs::default() }, ..blocked_v };
    let closed = super::page(&Model::default(), &Lists::default(), &allowed_v, &Flat);
    assert!(closed.hits.iter().any(|h| h.1 == Hit::Feedback));
    assert!(closed.tips.iter().any(|(_, k)| *k == "help_feedback"));
    let faq0_closed = closed.hits.iter().find(|h| h.1 == Hit::Help(0)).unwrap().0.y;

    let idle = FeedbackStatus::Idle;
    let empty_d = Lists { feedback: Some(FeedbackView { open: true, draft: "  \n ", remaining: 3, status: &idle }), ..Lists::default() };
    let empty_p = super::page(&Model::default(), &empty_d, &allowed_v, &Flat);
    assert!(empty_p.hits.iter().any(|h| h.1 == Hit::FeedbackInput));
    assert!(empty_p.hits.iter().any(|h| h.1 == Hit::FeedbackCancel));
    assert!(!empty_p.hits.iter().any(|h| h.1 == Hit::FeedbackSend), "blank draft disables send");
    assert!(empty_p.hits.iter().find(|h| h.1 == Hit::Help(0)).unwrap().0.y > faq0_closed + 100.0);

    let ready_d = Lists { feedback: Some(FeedbackView { open: true, draft: "建议加个功能", remaining: 2, status: &idle }), ..Lists::default() };
    let ready_p = super::page(&Model::default(), &ready_d, &allowed_v, &Flat);
    assert!(ready_p.hits.iter().any(|h| h.1 == Hit::FeedbackSend));
    assert!(texts(&ready_p).iter().any(|t| t.contains("今天还能发 2 条")));

    let quota_d = Lists { feedback: Some(FeedbackView { open: true, draft: "建议加个功能", remaining: 0, status: &FeedbackStatus::OverQuota }), ..Lists::default() };
    let quota_p = super::page(&Model::default(), &quota_d, &allowed_v, &Flat);
    assert!(!quota_p.hits.iter().any(|h| h.1 == Hit::FeedbackSend));
    assert!(texts(&quota_p).contains(&"今天已经发了 3 条，明天再来"));

    let sent_d = Lists { feedback: Some(FeedbackView { open: true, draft: "", remaining: 1, status: &FeedbackStatus::Sent("F20261218-a1b2c3d4".into()) }), ..Lists::default() };
    let sent_p = super::page(&Model::default(), &sent_d, &allowed_v, &Flat);
    assert!(texts(&sent_p).contains(&"已发送，编号 F20261218-a1b2c3d4"));

    let fail_d = Lists { feedback: Some(FeedbackView { open: true, draft: "保留这段话", remaining: 2, status: &FeedbackStatus::Failed("连不上服务器".into()) }), ..Lists::default() };
    let fail_p = super::page(&Model::default(), &fail_d, &allowed_v, &Flat);
    assert!(texts(&fail_p).contains(&"没发出去：连不上服务器，文字已保留，稍后再试"));
}

#[test]
fn nav_keeps_short_help_label_because_full_label_overflows_720() {
    let measure = &super::shots::Approx;
    let nav_room = 720.0 - SIDE - 52.0; // 448 DIP
    for lang in [Lang::Zh, Lang::Tw, Lang::En, Lang::Ja] {
        crate::lang::set(lang);
        let tabs: f32 = ["重点", "阵容", "数据"].iter().map(|s| measure.width(&crate::lang::t(s), Style::face(()), 15.0, 600) + 12.0).sum();
        let other_links: f32 = ["小窗", "设置", "历史", "战绩", "小本本"].iter().map(|s| measure.width(&crate::lang::t(s), Style::face(()), 15.0, 400) + 10.0).sum();
        let full_help = measure.width(&crate::lang::t("帮助和反馈"), Style::face(()), 15.0, 600);
        if matches!(lang, Lang::En | Lang::Ja) {
            assert!(tabs + other_links + full_help > nav_room, "{lang:?} fits unexpectedly: {}", tabs + other_links + full_help);
        }
        if matches!(lang, Lang::Zh | Lang::Tw | Lang::Ja) {
            let p = super::page(&Model::default(), &Lists::default(), &View { tab: Tab::Help, size: (720.0, PAGE_H), prefs: Prefs { lang, share_asked: true, ..Prefs::default() }, ..view() }, measure);
            let mut nav_boxes: Vec<(f32, f32, String)> = p.scene.items.iter().filter(|i| i.id.0 == "nav").filter_map(|i| match &i.kind {
                Kind::Text { text, x, align, size, weight, .. } => {
                    let w = measure.width(text, Style::face(()), *size, *weight);
                    let l = match align { Align::Left => *x, Align::Center => x - w / 2.0, Align::Right => x - w };
                    Some((l, l + w, text.clone()))
                }
                _ => None,
            }).collect();
            nav_boxes.sort_by(|a, b| a.0.total_cmp(&b.0));
            for pair in nav_boxes.windows(2) {
                assert!(pair[0].1 <= pair[1].0 + 0.5, "{lang:?} nav overlap: {:?} vs {:?}", pair[0], pair[1]);
            }
        }
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn help_sponsor_subpage_renders_qr_afdian_and_copy_at_narrow_and_wide() {
    for w in [480.0, 720.0, 1060.0] {
        let v = View { tab: Tab::Help, help_tab: HelpTab::Sponsor, size: (w, 1200.0), prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() };
        let p = super::page(&Model::default(), &Lists::default(), &v, &Flat);
        assert!(p.hits.iter().any(|h| h.1 == Hit::HelpTab(HelpTab::Help)));
        assert!(p.hits.iter().any(|h| h.1 == Hit::HelpTab(HelpTab::Sponsor)));
        assert!(!p.hits.iter().any(|h| h.1 == Hit::Feedback), "feedback button must be hidden on sponsor tab");
        assert!(p.hits.iter().any(|h| h.1 == Hit::SponsorAfdian));
        assert!(!p.hits.iter().any(|h| h.1 == Hit::SponsorBmc));
        assert!(p.tips.iter().any(|(_, k)| *k == "sponsor_afdian"));
        assert!(p.scene.items.iter().any(|i| matches!(i.kind, Kind::Image { image: Picture::WechatTip, .. })));
        let all = texts(&p);
        assert!(all.contains(&"支持海猴通鉴"));
        assert!(all.contains(&"免费 · 无广告 · 永无付费墙"));
        assert!(all.contains(&"微信赞赏"));
        assert!(all.contains(&"微信扫一扫，金额随意"));
        assert!(all.contains(&"爱发电"));
        assert!(all.contains(&"ifdian.net/a/Tsurumi2778"));
        assert!(all.contains(&"前往爱发电 ›"));
        assert!(all.iter().any(|t| t.contains("不过缓存服务器和 AI Token 每月都有固定开销")));
        let nested_borders = p
            .scene
            .items
            .iter()
            .filter(|i| i.id.0 == "sponsor" && matches!(i.kind, Kind::Border { .. }))
            .count();
        assert_eq!(nested_borders, 0, "sponsor section should not render nested card borders at width {w}");
        let qr = p
            .scene
            .items
            .iter()
            .find_map(|i| match i.kind {
                Kind::Image { image: Picture::WechatTip, rect, .. } => Some(rect),
                _ => None,
            })
            .unwrap();
        let afdian = p.hits.iter().find(|h| h.1 == Hit::SponsorAfdian).unwrap().0;
        if w >= 1060.0 {
            assert!(qr.x > afdian.right(), "wide layout places QR on the right: qr={qr:?}, afdian={afdian:?}");
            assert!(p.wanted <= 720.0, "sponsor page at width {w} should fit in 720px viewport, got {}", p.wanted);
        } else {
            assert!(qr.y > afdian.bottom(), "narrow layout stacks QR below Afdian: qr={qr:?}, afdian={afdian:?}");
        }
        for lang in [Lang::Tw, Lang::En, Lang::Ja] {
            crate::lang::set(lang);
            let lv = View { prefs: Prefs { lang, ..v.prefs }, ..v };
            let lp = super::page(&Model::default(), &Lists::default(), &lv, &Flat);
            assert!(lp.hits.iter().any(|h| h.1 == Hit::SponsorAfdian), "{lang:?} w={w}: missing Afdian");
            assert!(lp.hits.iter().any(|h| h.1 == Hit::SponsorBmc), "{lang:?} w={w}: missing BMC");
            assert!(lp.tips.iter().any(|(_, k)| *k == "sponsor_bmc"), "{lang:?} w={w}: missing sponsor_bmc tip");
            assert!(!lp.scene.items.iter().any(|i| matches!(i.kind, Kind::Image { image: Picture::WechatTip, .. })), "{lang:?} w={w}: QR must be hidden");
            let l_texts = texts(&lp);
            assert!(l_texts.contains(&"Buy Me a Coffee ›"), "{lang:?} w={w}: missing BMC button");
            assert!(l_texts.contains(&"buymeacoffee.com/Simohara"), "{lang:?} w={w}: missing BMC url");
            let l_borders = lp.scene.items.iter().filter(|i| i.id.0 == "sponsor" && matches!(i.kind, Kind::Border { .. })).count();
            assert_eq!(l_borders, 0, "{lang:?} w={w}: nested card borders");
            let l_afdian = lp.hits.iter().find(|h| h.1 == Hit::SponsorAfdian).unwrap().0;
            let l_bmc = lp.hits.iter().find(|h| h.1 == Hit::SponsorBmc).unwrap().0;
            if w >= 1060.0 {
                assert!(l_bmc.x > l_afdian.right(), "{lang:?} wide places BMC on right: bmc={l_bmc:?}, afdian={l_afdian:?}");
                assert!(lp.wanted <= 720.0, "{lang:?} sponsor page at width {w} should fit in 720px, got {}", lp.wanted);
            } else {
                assert!(l_bmc.y > l_afdian.bottom(), "{lang:?} narrow stacks BMC below Afdian: bmc={l_bmc:?}, afdian={l_afdian:?}");
            }
            if lang == Lang::En {
                assert!(l_texts.iter().all(|t| !t.chars().any(|c| c >= '\u{2e80}')), "Chinese leaked in En sponsor page: {l_texts:?}");
            }
        }
        crate::lang::set(Lang::Zh);
    }
}

#[test]
fn feedback_r1_13_trimmed_counts_and_disabled_input_while_sending() {
    let v = View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() };
    let idle = FeedbackStatus::Idle;
    let mut padded = "中".repeat(500);
    padded.push_str("  \n\n  ");
    let d_trim = Lists { feedback: Some(FeedbackView { open: true, draft: &padded, remaining: 3, status: &idle }), ..Lists::default() };
    let p_trim = super::page(&Model::default(), &d_trim, &v, &Flat);
    assert!(p_trim.hits.iter().any(|h| h.1 == Hit::FeedbackSend), "trimmed 500 chars with trailing spaces/newlines must allow send");
    assert!(texts(&p_trim).contains(&"500/500"));

    let mut lines_30 = vec!["a"; 30].join("\n");
    lines_30.push_str("\n\n");
    let d_lines = Lists { feedback: Some(FeedbackView { open: true, draft: &lines_30, remaining: 3, status: &idle }), ..Lists::default() };
    let p_lines = super::page(&Model::default(), &d_lines, &v, &Flat);
    assert!(p_lines.hits.iter().any(|h| h.1 == Hit::FeedbackSend), "trimmed 30 lines with trailing blank lines must allow send");

    let sending = FeedbackStatus::Sending;
    let d_sending = Lists { feedback: Some(FeedbackView { open: true, draft: "sending", remaining: 3, status: &sending }), ..Lists::default() };
    let p_sending = super::page(&Model::default(), &d_sending, &v, &Flat);
    assert!(!p_sending.hits.iter().any(|h| h.1 == Hit::FeedbackInput), "input box must not be clickable while sending");
    assert!(!p_sending.hits.iter().any(|h| h.1 == Hit::FeedbackSend));
}

#[test]
fn feedback_r2_8_all_limit_errors_translated() {
    let limit_msgs = ["内容序列化失败", "内容超出大小限制", "日志打包失败", "配置打包失败", "日志超出大小限制"];
    for msg in limit_msgs {
        let failed = FeedbackStatus::Failed(msg.into());
        let d = Lists { feedback: Some(FeedbackView { open: true, draft: "hello", remaining: 2, status: &failed }), ..Lists::default() };
        for lang in [Lang::En, Lang::Ja, Lang::Tw] {
            let v = View { tab: Tab::Help, size: (840.0, 900.0), prefs: Prefs { lang, share_asked: true, ..Prefs::default() }, ..view() };
            let p = super::page(&Model::default(), &d, &v, &Flat);
            let translated = crate::lang::t(msg);
            if matches!(lang, Lang::En) {
                let fb_cjk: Vec<String> = p
                    .scene
                    .items
                    .iter()
                    .filter(|i| i.id.0 == "feedback")
                    .filter_map(|i| match &i.kind {
                        Kind::Text { text, .. } | Kind::Styled { text, .. } => Some(text.clone()),
                        _ => None,
                    })
                    .filter(|t| t.chars().any(|c| c >= '\u{2e80}'))
                    .collect();
                assert!(fb_cjk.is_empty(), "English feedback section kept CJK for {msg}: {fb_cjk:?}");
            }
            assert_ne!(translated.as_ref(), msg, "missing {lang:?} translation for {msg}");
        }
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn feedback_r5_6_bare_cr_draft_renders_separate_lines() {
    let v = View { tab: Tab::Help, prefs: Prefs { share_asked: true, ..Prefs::default() }, ..view() };
    let idle = FeedbackStatus::Idle;
    let d = Lists { feedback: Some(FeedbackView { open: true, draft: "alpha\rbeta", remaining: 3, status: &idle }), ..Lists::default() };
    let p = super::page(&Model::default(), &d, &v, &Flat);
    let rendered: Vec<(String, f32)> = p
        .scene
        .items
        .iter()
        .filter(|i| i.id.0 == "feedback")
        .filter_map(|i| match &i.kind {
            Kind::Text { text, y, .. } => Some((text.clone(), *y)),
            _ => None,
        })
        .collect();
    assert!(!rendered.iter().any(|(t, _)| t == "alpha\rbeta"), "bare CR draft was not split: {rendered:?}");
    let y_alpha = rendered.iter().find(|(t, _)| t == "alpha").map(|(_, y)| *y).expect("alpha line");
    let y_beta = rendered.iter().find(|(t, _)| t == "beta").map(|(_, y)| *y).expect("beta line");
    assert!(y_beta > y_alpha, "expected beta below alpha: alpha={y_alpha}, beta={y_beta}");
}

#[test]
fn history_rows_label_modes_and_filter_accounts() {
    let mut got = answer();
    let acc_a = recent::Account { id: 2_031_646_775, region: "ASIA".into(), name: "gabale".into() };
    let acc_b = recent::Account { id: 676_290_577, region: "EU".into(), name: "gabaleuro".into() };
    got.answer.accounts = vec![acc_a.clone(), acc_b.clone()];
    got.answer.account = Some(acc_a.id);

    // Keep only two /recent battles for account A: one logged pvp, one unlogged pvp only in /recent.
    let sample_logged = got.answer.battles.values().find(|b| recent::openable(b)).unwrap().clone();
    let sample_nolog = got.answer.battles.values().find(|b| !recent::openable(b)).unwrap().clone();
    let mut b_pvp_logged = sample_logged.clone();
    b_pvp_logged.id = "20261211_210000".into();
    b_pvp_logged.day = "2026-12-11".into();
    b_pvp_logged.t = "21:00".into();
    let mut b_pvp_nolog = sample_nolog.clone();
    b_pvp_nolog.id = "20261211_200000".into();
    b_pvp_nolog.day = "2026-12-11".into();
    b_pvp_nolog.t = "20:00".into();
    got.answer.battles = std::collections::BTreeMap::from([
        (b_pvp_logged.id.clone(), b_pvp_logged.clone()),
        (b_pvp_nolog.id.clone(), b_pvp_nolog.clone()),
    ]);

    let mk_past = |id: &str, mode: &str, dt: &str, acc: i64| {
        let mut b = fixture();
        b.mode = mode.into();
        b.date_time = dt.into();
        Past { id: id.into(), battle: b, result: Some(Outcome::Win), duration: Some(700.0), account: Some(acc) }.settled()
    };
    let history = vec![
        mk_past("20261211_210000", "pvp", "11.12.2026 21:00:00", acc_a.id),
        mk_past("20261211_213000", "ranked", "11.12.2026 21:30:00", acc_a.id),
        mk_past("20261211_220000", "clan", "11.12.2026 22:00:00", acc_a.id),
        mk_past("20261211_223000", "pve", "11.12.2026 22:30:00", acc_a.id),
        // Second account's battles: must be filtered out when account A is active.
        mk_past("20261211_230000", "pvp", "11.12.2026 23:00:00", acc_b.id),
        mk_past("20261211_233000", "ranked", "11.12.2026 23:30:00", acc_b.id),
    ];

    // Account A selected: 5 battles (4 logged of A + 1 unlogged of A in /recent)
    let d_a = Lists { account: Some(&acc_a), ..lists(&got, &history) };
    let rows_a = history::hist_rows(&d_a);
    let ids_a: Vec<(&str, &str)> = rows_a.iter().flat_map(|(_, es)| es).map(|e| (e.brief.id.as_str(), e.brief.mode.as_str())).collect();
    assert_eq!(
        ids_a,
        [
            ("20261211_223000", "pve"),
            ("20261211_220000", "clan"),
            ("20261211_213000", "ranked"),
            ("20261211_210000", "pvp"),
            ("20261211_200000", "pvp"),
        ]
    );

    // Account B selected: only account B's battles
    let mut got_b = Got { answer: got.answer.clone(), down: got.down };
    got_b.answer.account = Some(acc_b.id);
    let mut b_other = b_pvp_logged.clone();
    b_other.id = "20261211_230000".into();
    b_other.t = "23:00".into();
    got_b.answer.battles = std::collections::BTreeMap::from([(b_other.id.clone(), b_other)]);
    let d_b = Lists { account: Some(&acc_b), ..lists(&got_b, &history) };
    let rows_b = history::hist_rows(&d_b);
    let ids_b: Vec<&str> = rows_b.iter().flat_map(|(_, es)| es).map(|e| e.brief.id.as_str()).collect();
    assert_eq!(ids_b, ["20261211_233000", "20261211_230000"]);

    // Segments and counts per account (pve excluded)
    assert_eq!(
        history::mode_segments(&d_a),
        [(recent::BattleMode::Pvp, 2), (recent::BattleMode::Ranked, 1), (recent::BattleMode::Clan, 1)]
    );
    assert_eq!(
        history::mode_segments(&d_b),
        [(recent::BattleMode::Pvp, 1), (recent::BattleMode::Ranked, 1)]
    );
    assert_eq!(history::active_mode(recent::BattleMode::Clan, &history::mode_segments(&d_b)), recent::BattleMode::Pvp);

    // Render 历史 at wide, medium and narrow widths: segmented switch, no 点行看详情, no overlap, only selected mode's rows
    for w in [720.0, 840.0, 1000.0] {
        let p = super::page(&Model::default(), &d_a, &View { tab: Tab::History, mode: recent::BattleMode::Pvp, size: (w, 700.0), ..view() }, &Flat);
        let t = texts(&p);
        assert!(!t.contains(&"点行看详情"), "{w}: 点行看详情 must be removed on 历史");
        for want in ["随机", "排位", "军团战", "2 场", "1 场"] {
            assert!(t.contains(&want), "{w}: missing switch text {want} in {t:?}");
        }
        for forbidden in ["剧情", "剧"] {
            assert!(!t.contains(&forbidden), "{w}: pve must not render {forbidden}");
        }
        // Only pvp rows are openable (20261211_210000); ranked/clan/pve must not appear as Hit::Open
        assert!(p.hits.iter().any(|h| h.1 == Hit::Open(Id::of("20261211_210000"))));
        assert!(!p.hits.iter().any(|h| h.1 == Hit::Open(Id::of("20261211_213000"))));
        assert!(!p.hits.iter().any(|h| h.1 == Hit::Open(Id::of("20261211_220000"))));
        assert!(!p.hits.iter().any(|h| h.1 == Hit::Open(Id::of("20261211_223000"))));
        let b = boxes(&p);
        for (i, (label, r)) in b.iter().enumerate() {
            if r.x >= SIDE {
                assert!(r.x >= SIDE + 26.0 - 0.5 && r.right() <= w - 26.0 + 0.5, "{w}: {label} {r:?}");
            }
            for (u, s) in &b[i + 1..] {
                let same_line = (r.y - s.y).abs() < 4.0 && r.y > NAV && s.y > NAV && r.x >= SIDE && s.x >= SIDE;
                let overlap = r.x < s.right() - 0.5 && s.x < r.right() - 0.5;
                assert!(!(same_line && overlap), "{w}: {label} {r:?} overlaps {u} {s:?}");
            }
        }
    }

    // Single-mode account: no segmented switch drawn on either 战绩 or 历史
    let mut got_one = Got { answer: got.answer.clone(), down: false };
    got_one.answer.summaries.clear();
    got_one.answer.battles.retain(|_, b| recent::BattleMode::from_key(&b.mode) == Some(recent::BattleMode::Pvp));
    let hist_one: Vec<Past> = history.iter().filter(|p| p.account == Some(acc_a.id) && p.battle.mode == "pvp").cloned().collect();
    let d_one = Lists { account: Some(&acc_a), ..lists(&got_one, &hist_one) };
    for tab in [Tab::Stats, Tab::History] {
        let p = super::page(&Model::default(), &d_one, &View { tab, size: (840.0, 700.0), ..view() }, &Flat);
        assert!(!p.hits.iter().any(|h| matches!(h.1, Hit::Mode(_))), "{tab:?}: single-mode must not draw mode switch");
    }
}

#[test]
fn mode_switch_updates_stats_and_history_per_mode() {
    let mut got = answer();
    got.answer.portrait = portrait();
    let history = logged(&got);
    let d = lists(&got, &history);

    // Switch segments match fixture counts: pvp 67, ranked 12, clan 5
    assert_eq!(history::mode_segments(&d), [(recent::BattleMode::Pvp, 67), (recent::BattleMode::Ranked, 12), (recent::BattleMode::Clan, 5)]);
    assert_eq!(stats::stats_mode_segments(&got.answer), [(recent::BattleMode::Pvp, 67), (recent::BattleMode::Ranked, 12), (recent::BattleMode::Clan, 5)]);

    // 战绩: header shows selected mode; ranked note only for ranked; clan hides PR banner, PR col, verdicts and portrait
    for (mode, label, has_ranked_note, has_pr_banner, has_portrait) in [
        (recent::BattleMode::Pvp, "Player_02 · 随机", false, true, true),
        (recent::BattleMode::Ranked, "Player_02 · 排位", true, true, false),
        (recent::BattleMode::Clan, "Player_02 · 军团战", false, false, false),
    ] {
        let day_key = got.answer.summary_for(mode.key()).and_then(|s| s.days.keys().next_back()).map(|k| Day::of(k));
        for w in [480.0, 720.0, 1060.0] {
            for picked_day in [None, day_key] {
                let stats_state = Stats { day: picked_day, shown: picked_day, ..Default::default() };
                let p = super::page(&Model::default(), &d, &View { tab: Tab::Stats, mode, stats: stats_state, size: (w, 3000.0), ..view() }, &Flat);
                let t = texts(&p);
                assert!(t.contains(&label), "{mode:?} w={w} day={picked_day:?}: missing header {label} in {t:?}");
                assert_eq!(t.contains(&"排位为未开发功能，可能不准"), has_ranked_note, "{mode:?} w={w}: ranked note mismatch");
                assert_eq!(t.contains(&"PR: "), has_pr_banner, "{mode:?} w={w}: PR banner mismatch");
                assert_eq!(t.contains(&"PR"), has_pr_banner, "{mode:?} w={w}: PR column header mismatch");
                let expect_portrait = has_portrait && picked_day.is_none();
                assert_eq!(t.contains(&"长期画像"), expect_portrait, "{mode:?} w={w} day={picked_day:?}: portrait heading mismatch");
                assert_eq!(p.tips.iter().any(|(_, k)| *k == "portrait"), expect_portrait, "{mode:?} w={w} day={picked_day:?}: portrait tip mismatch");
                if mode == recent::BattleMode::Clan {
                    for tile in ["战斗场数", "平均胜率", "场均伤害", "场均击杀", "场均经验"] {
                        assert!(t.contains(&tile), "clan stats missing tile {tile}");
                    }
                    assert!(!t.contains(&"评分(PR)"), "clan ships table must not show PR column");
                    assert!(!t.contains(&"总体数据"), "clan stats must not show division table");
                    assert!(!p.tips.iter().any(|(_, k)| *k == "day_tag"), "clan stats must not draw verdict tags");
                    if picked_day.is_none() {
                        assert!(t.contains(&"67 359"), "expected clan 7d avg damage 67 359 in {t:?}");
                    }
                }
                // No overlap in right pane (respect PushClip/PopClip for scrolled tables)
                let mut clips: Vec<Rect> = Vec::new();
                let mut b: Vec<(String, Rect)> = Vec::new();
                for item in &p.scene.items {
                    match &item.kind {
                        Kind::PushClip { rect, .. } => clips.push(*rect),
                        Kind::PopClip => {
                            clips.pop();
                        }
                        Kind::Text { text, x, y, align, size, weight, .. } if item.id.0 != "tip" && !text.trim().is_empty() => {
                            let tw = Flat.width(text, Style::face(()), *size, *weight);
                            let left = match align {
                                Align::Left => *x,
                                Align::Center => x - tw / 2.0,
                                Align::Right => x - tw,
                            };
                            let r = Rect::new(left, *y, tw, *size);
                            if clips.iter().all(|c| r.y > c.y && r.y - r.h < c.bottom()) {
                                b.push((text.clone(), r));
                            }
                        }
                        _ => {}
                    }
                }
                for (i, (txt, r)) in b.iter().enumerate() {
                    let pane_left = if super::is_compact((w, PAGE_H)) { 0.0 } else { SIDE };
                    let content_top = NAV + if super::is_compact((w, PAGE_H)) { super::side::compact_h(&Model::default()) } else { 0.0 };
                    if r.x >= pane_left && r.y > content_top {
                        assert!(r.x >= pane_left + 26.0 - 0.5 && r.right() <= w - 26.0 + 0.5, "{mode:?} w={w} day={picked_day:?}: {txt} {r:?}");
                    }
                    for (u, s) in &b[i + 1..] {
                        let same_line = (r.y - s.y).abs() < 4.0 && r.y > content_top && s.y > content_top && r.x >= pane_left && s.x >= pane_left;
                        let overlap = r.x < s.right() - 0.5 && s.x < r.right() - 0.5;
                        assert!(!(same_line && overlap), "{mode:?} w={w} day={picked_day:?}: {txt} {r:?} overlaps {u} {s:?}");
                    }
                }
            }
        }
    }

    // 历史 for Clan: no 分房优劣 / 分房 / 开局预判 / 预判 / 队内 / 评价 / 点行看详情, keeps real damage & 5m WR
    for w in [480.0, 720.0, 1060.0] {
        let p = super::page(&Model::default(), &d, &View { tab: Tab::History, mode: recent::BattleMode::Clan, size: (w, 720.0), ..view() }, &Flat);
        let t = texts(&p);
        assert!(!t.contains(&"点行看详情"), "{w}: 点行看详情 must be absent");
        for forbidden in ["分房优劣", "分房", "开局预判", "预判", "队内", "评价"] {
            assert!(!t.contains(&forbidden), "{w}: clan history must not contain {forbidden}");
        }
        assert!(t.contains(&"开战") && t.contains(&"船") && t.contains(&"伤害"), "{w}: missing clan headers in {t:?}");
        assert!(t.contains(&"5分钟胜率") || t.contains(&"5分"), "{w}: missing 5m WR header in {t:?}");
        assert!(t.contains(&"64 310") && t.contains(&"62%"), "{w}: clan battle row values missing in {t:?}");
        assert!(!p.tips.iter().any(|(_, k)| *k == "reason"), "{w}: clan history must not draw verdict tags");
    }

    // English narrow 历史 (480): switch wraps onto its own row under 历史 title without overlap
    let p_en = super::page(&Model::default(), &d, &View { tab: Tab::History, mode: recent::BattleMode::Ranked, size: (480.0, 720.0), prefs: Prefs { lang: Lang::En, ..Default::default() }, ..view() }, &Flat);
    crate::lang::set(Lang::Zh);
    let title_y = p_en.scene.items.iter().find_map(|i| if let Kind::Text { text, y, .. } = &i.kind { (text == "History").then_some(*y) } else { None }).unwrap();
    let first_seg = p_en.hits.iter().find(|h| h.1 == Hit::Mode(recent::BattleMode::Pvp)).unwrap().0;
    assert!(first_seg.y > title_y + 10.0, "expected English switch at 480 to wrap below title: title_y={title_y}, seg={first_seg:?}");
    assert!(p_en.hits.iter().filter(|h| matches!(h.1, Hit::Mode(_))).all(|(r, _)| r.right() <= 480.0 - 26.0 + 0.5));
}

#[test]
fn review_mt1_2_stats_switch_tracks_seven_day_summaries() {
    let mut got = answer();
    let mut history = logged(&got);
    // Remove clan summary from 7d and trim ranked 7d total to 4 battles while history still has 12 ranked & 5 clan
    got.answer.summaries.remove("clan");
    if let Some(Some(card)) = got.answer.summaries.get_mut("ranked").and_then(|s| s.periods.get_mut("7d")) {
        card.total.battles = 4;
    }
    let mut b = fixture();
    b.mode = "clan".into();
    b.date_time = "01.11.2026 20:00:00".into();
    let old_clan = Past { id: "20261101_200000".into(), battle: b, result: Some(Outcome::Win), duration: Some(600.0), account: None };
    history.push(old_clan);
    let d = lists(&got, &history);

    assert_eq!(stats::stats_mode_segments(&got.answer), [(recent::BattleMode::Pvp, 67), (recent::BattleMode::Ranked, 4)]);
    // 战绩 falls back independently to Pvp when shared mode is Clan (missing from 7d summaries)
    let ps = super::page(&Model::default(), &d, &View { tab: Tab::Stats, mode: recent::BattleMode::Clan, size: (1060.0, 2000.0), ..view() }, &Flat);
    let ts = texts(&ps);
    assert!(ts.contains(&"Player_02 · 随机"), "expected stats fallback to 随机 in {ts:?}");
    assert!(ps.hits.iter().any(|h| h.1 == Hit::Mode(recent::BattleMode::Ranked)));
    assert!(!ps.hits.iter().any(|h| h.1 == Hit::Mode(recent::BattleMode::Clan)));
    assert!(ts.contains(&"4 场"), "stats switch must show 7d count 4 场 in {ts:?}");
    // 历史 still stays on Clan and shows the logged clan battle
    let ph = super::page(&Model::default(), &d, &View { tab: Tab::History, mode: recent::BattleMode::Clan, size: (1060.0, 720.0), ..view() }, &Flat);
    assert!(ph.hits.iter().any(|h| h.1 == Hit::Mode(recent::BattleMode::Clan)));
    assert!(ph.hits.iter().any(|h| h.1 == Hit::Open(Id::of("20261101_200000"))));

    // Older backend without summaries: only Pvp can have a summary -> no switch on 战绩
    let mut old = got;
    old.answer.summaries.clear();
    let d_old = lists(&old, &history);
    assert_eq!(stats::stats_mode_segments(&old.answer), [(recent::BattleMode::Pvp, 67)]);
    let po = super::page(&Model::default(), &d_old, &View { tab: Tab::Stats, mode: recent::BattleMode::Pvp, size: (1060.0, 2000.0), ..view() }, &Flat);
    assert!(!po.hits.iter().any(|h| matches!(h.1, Hit::Mode(_))));
}

#[test]
fn review_mt1_3_short_logged_clan_battle_opens_from_stats_day_table() {
    let mut got = answer();
    let clan_sum = got.answer.summaries.get_mut("clan").unwrap();
    let day_key = clan_sum.days.keys().next_back().unwrap().clone();
    let short_id = "20261211_235900";
    clan_sum.days.get_mut(&day_key).unwrap().rows.push(recent::Brief {
        id: short_id.into(),
        ship: "3552524080".into(),
        t: "23:59".into(),
        win: 1,
        damage: 42000.0,
        mode: "clan".into(),
        day: day_key.clone(),
        ..Default::default()
    });
    let mut history = logged(&got);
    let mut hb = fixture();
    hb.mode = "clan".into();
    hb.imported = true;
    history.push(Past { id: short_id.into(), battle: hb, result: Some(Outcome::Win), duration: Some(240.0), account: None });
    let d = lists(&got, &history);
    let day = Day::of(&day_key);
    let v = View { tab: Tab::Stats, mode: recent::BattleMode::Clan, stats: Stats { day: Some(day), shown: Some(day), ..Default::default() }, size: (1060.0, 2400.0), ..view() };
    let p = super::page(&Model::default(), &d, &v, &Flat);
    let open_r = p.hits.iter().find(|h| h.1 == Hit::Open(Id::of(short_id))).expect("short logged clan battle must be openable from stats day table").0;
    assert!(p.tips.iter().any(|(_, k)| *k == "row"));
    let tip_page = super::page(&Model::default(), &d, &View { tip: Some((open_r.x + 10.0, open_r.y + 10.0)), ..v }, &Flat);
    let tip_text: String = tip_page.scene.items.iter().filter(|i| i.id.0 == "tip").filter_map(|i| if let Kind::Text { text, .. } = &i.kind { Some(text.as_str()) } else { None }).collect();
    assert!(!tip_text.contains(recent::NOLOG_NOTE), "logged clan battle tip must not say unlogged: {tip_text}");
    assert!(tip_text.contains(recent::IMPORTED_NOTE), "expected imported note in tip: {tip_text}");
}

#[test]
fn review_mt1_4_clan_stats_uses_plain_ink_for_dmg_kills_and_hides_division() {
    let mut got = answer();
    let clan_card = got.answer.summaries.get_mut("clan").unwrap().periods.get_mut("7d").unwrap().as_mut().unwrap();
    clan_card.total.dr = Some(3.0);
    clan_card.total.fr = Some(3.0);
    clan_card.div.insert("1".into(), recent::Group { battles: 5, wins: 3, win: 60.0, ..Default::default() });
    for s in &mut clan_card.ships {
        s.g.dr = Some(3.0);
        s.g.fr = Some(3.0);
    }
    let dmg_text = recent::sp(Some(clan_card.total.damage));
    let kills_text = recent::f2(Some(clan_card.total.kills));
    let ship_figs: Vec<(String, String)> = clan_card.ships.iter().map(|s| (recent::sp(Some(s.g.damage)), recent::f2(Some(s.g.kills)))).collect();
    let history = logged(&got);
    let d = lists(&got, &history);
    let p = super::page(&Model::default(), &d, &View { tab: Tab::Stats, mode: recent::BattleMode::Clan, size: (1060.0, 2400.0), ..view() }, &Flat);
    let t = texts(&p);
    assert!(!t.contains(&"总体数据"), "clan stats must hide 总体数据 even when div is present");
    assert!(!t.contains(&"单野"), "clan stats must hide 单野 row");
    // Damage tile value & kills tile value must be plain INK (day_list rows use MUTE), never a banded LEVEL_COLORS hue
    let dmg_colors: Vec<Color> = p.scene.items.iter().filter_map(|i| if let Kind::Text { text, color, .. } = &i.kind { (text == &dmg_text).then_some(*color) } else { None }).collect();
    let kills_colors: Vec<Color> = p.scene.items.iter().filter_map(|i| if let Kind::Text { text, color, .. } = &i.kind { (text == &kills_text).then_some(*color) } else { None }).collect();
    assert!(dmg_colors.contains(&INK) && dmg_colors.iter().all(|c| *c == INK || *c == MUTE), "clan damage must not use band color: {dmg_colors:?}");
    assert!(kills_colors.contains(&INK) && kills_colors.iter().all(|c| *c == INK || *c == MUTE), "clan kills must not use band color: {kills_colors:?}");
    // Every ship row's damage and kills must also be exact INK (never banded LEVEL_COLORS)
    for (sdmg, skills) in ship_figs {
        let sdc: Vec<Color> = p.scene.items.iter().filter_map(|i| if let Kind::Text { text, color, .. } = &i.kind { (text == &sdmg).then_some(*color) } else { None }).collect();
        let skc: Vec<Color> = p.scene.items.iter().filter_map(|i| if let Kind::Text { text, color, .. } = &i.kind { (text == &skills).then_some(*color) } else { None }).collect();
        assert!(!sdc.is_empty() && sdc.iter().all(|c| *c == INK), "clan ship damage {sdmg} must use plain INK: {sdc:?}");
        assert!(!skc.is_empty() && skc.iter().all(|c| *c == INK), "clan ship kills {skills} must use plain INK: {skc:?}");
    }
}

#[test]
fn review_mt1_5_opened_clan_battle_omits_division_and_xp_facts() {
    let got = answer();
    let history = logged(&got);
    let d = lists(&got, &history);
    let b = recent::Brief {
        id: "20261211_210000".into(),
        ship: "3552524080".into(),
        t: "21:00".into(),
        win: 1,
        damage: 64310.0,
        kills: 2,
        rank: 2,
        team_n: Some(7),
        xp: Some(1234.0),
        div: 1,
        mode: "clan".into(),
        day: "2026-12-11".into(),
        hits: 30,
        shots: 100,
        alive: true,
        duration: Some(900.0),
        left: Some([5, 0]),
        ..Default::default()
    };
    let mut cb = fixture();
    cb.mode = "clan".into();
    let mut m = Model::of_past(&Past { id: b.id.clone(), battle: cb, result: Some(Outcome::Win), duration: b.duration, account: None });
    m.brief = Some(b.clone());
    let p = super::page(&m, &d, &View { tab: Tab::Focus, size: (1060.0, 1200.0), ..view() }, &Flat);
    let t = texts(&p);
    assert_eq!(recent::facts_for(&b, true).len(), 8);
    assert!(!recent::battle_subtitle_for(&b, 10, true).contains("单野"));
    for forbidden in ["单野", "双排", "队内经验", "裸经验", "第 2", "/ 7", "1 234"] {
        assert!(!t.contains(&forbidden), "opened clan battle must not contain {forbidden} in {t:?}");
    }
    for required in ["伤害", "击杀", "主炮命中", "对局时长"] {
        assert!(t.contains(&required), "opened clan battle missing {required} in {t:?}");
    }
}

fn research_tsvs() -> Option<(String, String)> {
    let read = |name: &str| std::fs::read_to_string(format!("{}/../../docs/research/{name}", env!("CARGO_MANIFEST_DIR"))).ok();
    Some((read("i18n-extra.tsv")?, read("i18n-tw.tsv")?))
}

#[test]
fn review_mt1_8_tiles_tip_is_mode_agnostic_and_tsv_synced() {
    let tip = &super::TIPS["tiles"];
    assert!(!tip.contains("随机战"), "tiles tip must not hardcode 随机战: {tip}");
    assert!(tip.contains("当前模式"), "tiles tip should refer to 当前模式: {tip}");
    for lang in [Lang::En, Lang::Ja, Lang::Tw] {
        crate::lang::set(lang);
        let tr = crate::lang::t(tip);
        assert_ne!(tr.as_ref(), tip.as_str(), "{lang:?}: tiles tip missing translation");
    }
    crate::lang::set(Lang::Zh);
    let Some((extra, tw)) = research_tsvs() else { return };
    for key in [
        "{n} · 排位",
        "{n} · 军团战",
        "还没排位记录，打完一局就有了。",
        "还没军团战记录，打完一局就有了。",
        "切换随机、排位或军团战，战绩页和历史页只显示当前模式的对局。",
        "按分房该赢 {} 局，实际赢了 {} 局",
        "只算这段时间当前模式的对局。场均经验带胜方加成，不带高账。",
    ] {
        assert!(extra.contains(&format!("\n{key}\t")), "i18n-extra.tsv missing {key}");
        assert!(tw.contains(&format!("\t{key}\t")), "i18n-tw.tsv missing {key}");
    }
}

#[test]
fn review_mt2_2_placeholder_draw_row_is_bare_and_hides_zero_stats() {
    let mut b = fixture();
    b.mode = "pvp".into();
    b.date_time = "11.12.2026 22:00:00".into();
    let hist = vec![Past { id: "20261211_220000".into(), battle: b, result: Some(Outcome::Draw), duration: Some(900.0), account: None }];
    let d = Lists { history: Some(&hist), ..Lists::default() };
    let rows = history::hist_rows(&d);
    let entry = &rows[0].1[0];
    assert!(entry.brief.draw);
    assert!(entry.brief.v.is_empty());
    assert!(recent::is_bare(&entry.brief, false));
    let p = super::page(&Model::default(), &d, &View { tab: Tab::History, size: (1060.0, 720.0), ..view() }, &Flat);
    let t = texts(&p);
    assert!(t.contains(&"平"), "draw placeholder must show 平 in {t:?}");
    assert!(!t.contains(&"第 0") && !t.contains(&"0"), "draw placeholder must not show zero damage/rank in {t:?}");
}

#[test]
fn review_mt2_4_clan_tips_omit_mm_and_verdict_wording() {
    let got = answer();
    let history = logged(&got);
    let d = lists(&got, &history);
    let day_key = got.answer.summary_for("clan").unwrap().days.keys().next_back().unwrap();
    let day = Day::of(day_key);
    let tip_text = |v: View, key: &'static str| -> String {
        let p = super::page(&Model::default(), &d, &v, &Flat);
        let r = p.tips.iter().find(|t| t.1 == key).unwrap_or_else(|| panic!("missing tip {key} in {:?}", p.tips)).0;
        let hp = super::page(&Model::default(), &d, &View { tip: Some((r.x + 1.0, r.y + 1.0)), ..v }, &Flat);
        hp.scene.items.iter().filter(|i| i.id.0 == "tip").filter_map(|i| if let Kind::Text { text, .. } = &i.kind { Some(text.as_str()) } else { None }).collect()
    };
    let v7 = View { tab: Tab::Stats, mode: recent::BattleMode::Clan, size: (1060.0, 2000.0), ..view() };
    let p7 = super::page(&Model::default(), &d, &v7, &Flat);
    assert!(!p7.tips.iter().any(|t| t.1 == "daily"), "clan 7d stats must not use random daily tip");
    let daily_tip = tip_text(v7, "daily_clan");
    for w in ["分房波动", "制裁", "躺赢"] {
        assert!(!daily_tip.contains(w), "daily_clan tip must not contain {w}: {daily_tip}");
    }
    let vd = View { tab: Tab::Stats, mode: recent::BattleMode::Clan, stats: Stats { day: Some(day), shown: Some(day), ..Default::default() }, size: (1060.0, 2000.0), ..view() };
    let pd = super::page(&Model::default(), &d, &vd, &Flat);
    assert!(!pd.tips.iter().any(|t| t.1 == "rows"), "clan day stats must not use random rows tip");
    let rows_tip = tip_text(vd, "rows_clan");
    assert!(!rows_tip.contains("停在评价上看原因"), "rows_clan tip must not mention verdicts: {rows_tip}");
    let vh = View { tab: Tab::History, mode: recent::BattleMode::Clan, size: (1060.0, 720.0), ..view() };
    let ph = super::page(&Model::default(), &d, &vh, &Flat);
    assert!(!ph.tips.iter().any(|t| t.1 == "hist"), "clan history must not use random hist tip");
    let hist_tip = tip_text(vh, "hist_clan");
    for w in ["分房优劣", "开局预判"] {
        assert!(!hist_tip.contains(w), "hist_clan tip must not contain {w}: {hist_tip}");
    }
    let tsvs = research_tsvs();
    for key in ["daily_clan", "rows_clan", "hist_clan"] {
        let s = &super::TIPS[key];
        for lang in [Lang::En, Lang::Ja, Lang::Tw] {
            crate::lang::set(lang);
            let tr = crate::lang::t(s);
            assert_ne!(tr.as_ref(), s.as_str(), "{lang:?}: {key} missing translation");
        }
        if let Some((extra, tw)) = &tsvs {
            assert!(extra.contains(&format!("\n{s}\t")), "i18n-extra.tsv missing {key}");
            assert!(tw.contains(&format!("\t{s}\t")), "i18n-tw.tsv missing {key}");
        }
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn audit_h01_6_history_mode_tags_never_vanish_or_truncate_across_widths() {
    let mut got = answer();
    let acc = recent::Account { id: 2_031_646_775, region: "ASIA".into(), name: "gabale".into() };
    got.answer.accounts = vec![acc.clone()];
    got.answer.account = Some(acc.id);
    got.answer.battles.clear();

    let mk_past = |id: &str, mode: &str, dt: &str| {
        let mut b = fixture();
        b.mode = mode.into();
        b.date_time = dt.into();
        Past { id: id.into(), battle: b, result: Some(Outcome::Win), duration: Some(700.0), account: Some(acc.id) }.settled()
    };
    let history = vec![
        mk_past("20261211_210000", "pvp", "11.12.2026 21:00:00"),
        mk_past("20261211_213000", "ranked", "11.12.2026 21:30:00"),
        mk_past("20261211_220000", "clan", "11.12.2026 22:00:00"),
        mk_past("20261211_223000", "pve", "11.12.2026 22:30:00"),
    ];
    let d = Lists { account: Some(&acc), ..lists(&got, &history) };

    let cases: &[(Lang, &str, &[(&str, &str)], &[f32])] = &[
        (Lang::Zh, "zh", &[("随机", "随"), ("排位", "排"), ("军团战", "军")], &[]),
        (Lang::En, "en", &[("Random", "Rnd"), ("Ranked", "Rnk"), ("Clan Battle", "CW")], &[]),
        (Lang::Tw, "tw", &[("隨機", "隨"), ("排名戰", "排"), ("軍團戰", "軍")], &[720.0, 727.0, 840.0, 887.0, 900.0, 1000.0]),
        (Lang::Ja, "ja", &[("ランダム", "PVP"), ("ランク戦", "RK"), ("クラン戦", "CW")], &[720.0, 727.0, 840.0, 887.0, 900.0, 1000.0]),
    ];

    let full_widths: Vec<f32> = (720..=920).step_by(1).chain((930..=1200).step_by(10)).map(|w| w as f32).collect();
    for &(lang, name, expected, subset) in cases {
        let widths: &[f32] = if subset.is_empty() { &full_widths } else { subset };
        for &w in widths {
            let p = super::page(
                &Model::default(),
                &d,
                &View { tab: Tab::History, size: (w, 700.0), prefs: Prefs { lang, ..Default::default() }, ..view() },
                &Flat,
            );
            crate::lang::set(Lang::Zh);
            let t = texts(&p);
            for forbidden in ["剧情", "剧"] {
                assert!(!t.contains(&forbidden), "{name} w={w}: pve mode must not emit {forbidden}");
            }
            for &(full, short) in expected {
                assert!(
                    t.contains(&full) || t.contains(&short),
                    "{name} w={w}: missing untruncated mode tag ({full} / {short}) in {t:?}"
                );
            }
            let b = boxes(&p);
            for (i, (label, r)) in b.iter().enumerate() {
                for (u, s) in &b[i + 1..] {
                    let same_line = (r.y - s.y).abs() < 4.0 && r.y > NAV && s.y > NAV && r.x >= SIDE && s.x >= SIDE;
                    let overlap = r.x < s.right() - 0.5 && s.x < r.right() - 0.5;
                    assert!(!(same_line && overlap), "{name} w={w}: {label} {r:?} overlaps {u} {s:?}");
                }
            }
        }
    }
}

#[test]
fn left_panel_goal_bar_is_full_width_below_label_and_words_solo_vs_div() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    for (division, want_sub) in [(false, "个人还要打 10.0万"), (true, "车队还要打 10.0万")] {
        let frame = m.frame.as_mut().unwrap();
        (frame.sec, frame.p) = (Some(600.0), Some(0.25));
        frame.own = Some(Own {
            with: 0.6,
            without: 0.4,
            target: 100_000.0,
            dealt: 20_000.0,
            division,
            even: Some(152_000.0),
            sure: Some(260_000.0),
            credit: 32_000.0,
        });
        let p = page(&m, &view());
        assert!(texts(&p).contains(&want_sub), "missing {want_sub} in {:?}", texts(&p));
        let bar = p.scene.items.iter().find_map(|i| match &i.kind {
            Kind::Fill { rect, color, .. } if rect.x < SIDE && (rect.h - 6.0).abs() < 0.1 && (color.a - 0.28).abs() < 0.05 => Some(*rect),
            _ => None,
        }).expect("goal bar track");
        assert!((bar.w - (SIDE - 40.0)).abs() < 0.5, "bar must be full width (right - x), got {}", bar.w);
        let small_box = boxes(&p).into_iter().find(|(t, _)| t == want_sub).map(|(_, r)| r).expect("small status text box");
        assert!(small_box.y >= bar.bottom() - 0.5, "small text {small_box:?} must sit below bar {bar:?}");
        let map_box = boxes(&p).into_iter().find(|(t, _)| t == "隔海相望").map(|(_, r)| r).expect("footer map box");
        assert!(small_box.bottom() <= map_box.y + 0.5, "small text {small_box:?} overlaps footer {map_box:?}");
    }
    crate::lang::set(Lang::En);
    assert_eq!(crate::lang::t("个人还要打 10.0万"), "Solo needs 10.0k");
    assert_eq!(crate::lang::t("车队还要打 10.0万"), "Div needs 10.0k");
    crate::lang::set(Lang::Zh);
}

#[test]
fn playback_and_pen_list_never_overlap_at_narrow_width_or_in_english() {
    let pb = replayed();
    let m = pb.model();
    let d = Lists { playback: Some(&pb), ..Lists::default() };
    crate::lang::set(Lang::En);
    for w in [580.0, 720.0, 900.0] {
        let p = super::page(&m, &d, &View { size: (w, 720.0), from: Tab::Settings, prefs: Prefs { lang: Lang::En, ..Prefs::default() }, ..view() }, &Flat);
        let mut pb_boxes: Vec<(&str, Rect)> = p.scene.items.iter().filter(|i| i.id.0 == "playback").filter_map(|i| match &i.kind {
            Kind::Text { text, x, y, align, size, weight, .. } if *y > 670.0 => {
                let tw = Flat.width(text, Style::face(()), *size, *weight);
                let left = match align { Align::Left => *x, Align::Center => *x - tw / 2.0, Align::Right => *x - tw };
                Some((text.as_str(), Rect::new(left, *y, tw, *size * 1.2)))
            }
            _ => None,
        }).collect();
        pb_boxes.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
        for pair in pb_boxes.windows(2) {
            assert!(pair[0].1.right() <= pair[1].1.x + 0.5, "w={w} playback overlap {:?} vs {:?}", pair[0], pair[1]);
        }
    }
    // Pen::list on a narrow pane: name + kind must not overlap figure
    let v_narrow = View { size: (440.0, 720.0), prefs: Prefs { lang: Lang::En, ..Prefs::default() }, ..view() };
    let mut pen = Pen::new(&v_narrow, &Flat);
    pen.pane = (SIDE, 440.0);
    pen.list(0.0, "预警", "近 3 分钟", "alerts", 20.0, &[("VeryLongShipNameHere", "VeryLongReasonTextThatWouldOverflow", vec![("3.0".into(), US)])]);
    let mut row_boxes: Vec<(String, Rect)> = pen.items.iter().filter_map(|i| match &i.kind {
        Kind::Text { text, x, y, align, size, weight, .. } if *y > 40.0 => {
            let tw = Flat.width(text, Style::face(()), *size, *weight);
            let left = match align { Align::Left => *x, Align::Center => *x - tw / 2.0, Align::Right => *x - tw };
            Some((text.clone(), Rect::new(left, *y, tw, *size * 1.2)))
        }
        _ => None,
    }).collect();
    assert!(row_boxes.len() >= 2, "{row_boxes:?}");
    row_boxes.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
    for pair in row_boxes.windows(2) {
        assert!(pair[0].1.right() <= pair[1].1.x + 0.5, "Pen::list overlap {:?} vs {:?}", pair[0], pair[1]);
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn translatable_cjk_player_names_are_never_translated_in_en() {
    use radar_core::live::divisions as div;
    let mut b = fixture();
    let me_idx = b.allies.players.iter().position(|p| p.is_self).unwrap();
    let mate_idx = b.allies.players.iter().position(|p| !p.is_self && p.account_id.is_some()).unwrap();
    let acc_id: i64 = b.allies.players[mate_idx].account_id.as_deref().unwrap().parse().unwrap();
    b.allies.players[mate_idx].name = "大佬".into();
    let mate_id = acc_id;
    let me_id: i64 = b.allies.players[me_idx].account_id.as_deref().unwrap().parse().unwrap();

    let mut m = Model { battle: Some(b), ..Default::default() };
    play(&mut m);
    m.frame.as_mut().unwrap().alerts = vec![crate::battle::Alert { account: acc_id, ally: true, kind: "burst".into(), value: 52_000.0 }];
    m.frame.as_mut().unwrap().divisions = vec![div::Division {
        ally: true,
        accounts: vec![me_id, mate_id],
        points: 5.0,
        record: None,
        kind: div::Kind::Plain,
        core: None,
    }];
    m.review = Some(crate::review::Review {
        moments: vec![crate::review::Moment {
            sec: Some(120.0),
            kind: "burst".into(),
            ally: true,
            account: Some(acc_id),
            value: 20_000.0,
            span: Some(12.0),
            zone: None,
        }],
        ..Default::default()
    });

    let mut d = Lists::default();
    let acc = recent::Account { id: acc_id, region: "ASIA".into(), name: "我方".into() };
    d.account = Some(&acc);

    crate::lang::set(Lang::En);
    let en_view = |tab| View { tab, size: (1060.0, 900.0), prefs: Prefs { lang: Lang::En, zh: false, ..Prefs::default() }, ..view() };
    // 1. focus::alerts (live)
    let p_focus = super::page(&m, &d, &en_view(Tab::Focus), &Flat);
    let t_focus = texts(&p_focus);
    assert!(t_focus.iter().any(|s| s.starts_with("大佬 · ")), "focus alert translated player name: {t_focus:?}");
    // 2. side::mini mate (live)
    let p_mini = mini(&m, &View { size: MINI, prefs: Prefs { lang: Lang::En, zh: false, mini: [Some(Band::Mate1), None, None, None, None, None], ..Prefs::default() }, ..view() }, &Flat);
    let t_mini = texts(&p_mini);
    assert!(t_mini.iter().any(|s| s.ends_with(" 大佬")), "mini mate translated player name: {t_mini:?}");
    // 3. review::told (ended)
    m.ended = true;
    let p_review = super::page(&m, &d, &en_view(Tab::Focus), &Flat);
    let t_review = texts(&p_review);
    assert!(t_review.iter().any(|s| s.starts_with("大佬 · ")), "review moment translated player name: {t_review:?}");
    // 4. view::head account switcher
    let p_stats = super::page(&m, &d, &en_view(Tab::Stats), &Flat);
    let t_stats = texts(&p_stats);
    assert!(t_stats.iter().any(|s| s.contains(" · 我方 ▸")), "account button translated player name: {t_stats:?}");
    // 5. stats::days header with d.me
    let got = answer();
    d.recent = Some(&got);
    d.me = Some("大佬");
    let p_stats_me = super::page(&m, &d, &en_view(Tab::Stats), &Flat);
    let t_stats_me = texts(&p_stats_me);
    assert!(t_stats_me.iter().any(|s| s.starts_with("大佬 · ")), "stats header translated player name: {t_stats_me:?}");
    crate::lang::set(Lang::Zh);
}

#[test]
fn left_panel_at_720x400_with_curve_risk_and_goal_never_overlaps_footer() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    m.curve = (0..10).map(|i| (i as f64 * 60.0, 0.5)).collect();
    let frame = m.frame.as_mut().unwrap();
    (frame.sec, frame.p) = (Some(600.0), Some(0.45));
    frame.risk = Some(crate::battle::Risk { ours: 0.18, theirs: 0.05, after: 0.35 });
    frame.own = Some(Own {
        with: 0.6,
        without: 0.4,
        target: 100_000.0,
        dealt: 20_000.0,
        division: false,
        even: Some(152_000.0),
        sure: Some(260_000.0),
        credit: 32_000.0,
    });
    let p = page(&m, &View { size: (984.0, 400.0), ..view() });
    let small_box = boxes(&p).into_iter().find(|(t, _)| t == "个人还要打 20.8万").map(|(_, r)| r).expect("goal small status");
    let map_box = boxes(&p).into_iter().find(|(t, _)| t == "隔海相望").map(|(_, r)| r).expect("footer map");
    assert!(small_box.bottom() <= map_box.y + 0.5 || small_box.y >= map_box.y - 6.0, "984x400 goal {small_box:?} overlaps footer {map_box:?}");
}

#[test]
fn same_div_roster_figure_adapts_to_division_size_and_battles_count() {
    let mut b = fixture();
    let p = &mut b.allies.players[0];
    p.account_id = Some("1001".into());
    let o = p.overall.as_mut().unwrap();
    o.solo_battles = 150.0;
    o.solo_win_rate = Some(52.4);
    o.div2_battles = Some(12.0);
    o.div2_win_rate = Some(66.7);
    o.div3_battles = Some(0.0);
    o.div3_win_rate = None;

    let prefs = Prefs { figs: [Some(Fig::SameDiv), None, None, None, None, None], ..Default::default() };
    let v = View { tab: Tab::Roster, prefs, size: (1060.0, 900.0), ..view() };

    // Pre-stream: falls back to solo (52.4%)
    let pre = page(&Model { battle: Some(b.clone()), ..Default::default() }, &v);
    assert!(texts(&pre).contains(&"52.4%"), "{:?}", texts(&pre));

    // In 2-man div with <20 battles: shows 66.7% (grey uncolored)
    let mk_frame = |accounts: &[i64]| -> Frame {
        serde_json::from_value(serde_json::json!({
            "clock": 1.0,
            "live": {
                "score": [],
                "ship_weights": [],
                "zone_weights": [],
                "divisions": [{
                    "ally": true,
                    "accounts": accounts,
                    "kind": "plain",
                    "points": 0.0
                }]
            }
        }))
        .unwrap()
    };
    let in_div2 = page(&Model { battle: Some(b.clone()), frame: Some(mk_frame(&[1001, 1002]).live), ..Default::default() }, &v);
    assert!(texts(&in_div2).contains(&"66.7%"), "{:?}", texts(&in_div2));

    // In 3-man div with 0 battles: shows –
    let in_div3 = page(&Model { battle: Some(b), frame: Some(mk_frame(&[1001, 1002, 1003]).live), ..Default::default() }, &v);
    assert!(!texts(&in_div3).contains(&"52.4%") && !texts(&in_div3).contains(&"66.7%"));
}

#[test]
fn detail_5_blocks_render_across_random_ranked_and_clan() {
    let mut b = fixture();
    let ship_id = b.allies.players[0].ship.id.clone();
    {
        let p = &mut b.allies.players[0];
        p.account_id = Some("1001".into());
        let o = p.overall.as_mut().unwrap();
        o.solo_battles = 100.0;
        o.solo_win_rate = Some(53.0);
        o.div2_battles = Some(40.0);
        o.div2_win_rate = Some(57.5);
        o.div3_battles = Some(10.0);
        o.div3_win_rate = Some(60.0);
        p.ship_modes = Some(ShipModes {
            solo: ShipModeCombat { battles: 12.0, wins: 7.0, damage: 700_000.0 },
            div2: ShipModeCombat { battles: 30.0, wins: 18.0, damage: 1_800_000.0 },
            div3: ShipModeCombat::default(),
            rank: None,
        });
        p.recent = Some(Recent {
            days: 5,
            battles: 10.0,
            win_rate: 60.0,
            avg_damage: 65_000.0,
            pr: Some(1500.0),
            solo: Some(RecentMode { battles: 6.0, win_rate: 50.0, avg_damage: Some(60_000.0), avg_xp: None }),
            rank: Some(RecentMode { battles: 8.0, win_rate: 62.5, avg_damage: Some(72_000.0), avg_xp: Some(1450.0) }),
            week: Some(RecentWindow {
                days: 5,
                pvp: RecentMode { battles: 10.0, win_rate: 60.0, avg_damage: Some(65_000.0), avg_xp: None },
                pr: Some(1500.0),
                solo: Some(RecentMode { battles: 6.0, win_rate: 50.0, avg_damage: Some(60_000.0), avg_xp: None }),
                rank: Some(RecentMode { battles: 8.0, win_rate: 62.5, avg_damage: Some(72_000.0), avg_xp: Some(1450.0) }),
                ..Default::default()
            }),
            month: Some(RecentWindow {
                days: 22,
                pvp: RecentMode { battles: 40.0, win_rate: 55.0, avg_damage: Some(62_000.0), avg_xp: None },
                pr: Some(1420.0),
                solo: Some(RecentMode { battles: 25.0, win_rate: 52.0, avg_damage: Some(59_000.0), avg_xp: None }),
                rank: Some(RecentMode { battles: 18.0, win_rate: 61.1, avg_damage: Some(70_000.0), avg_xp: Some(1400.0) }),
                club: Some(RecentMode { battles: 12.0, win_rate: 66.7, avg_damage: None, avg_xp: None }),
                ..Default::default()
            }),
            ships: [(ship_id, RecentShip { battles: 4.0, win_rate: 75.0, avg_damage: 80_000.0, pr: Some(1700.0) })].into(),
        });
    }
    let opened = View { tab: Tab::Roster, open: Some((false, 0)), size: (1060.0, 900.0), ..view() };

    // Random: 本船 + 近期表现 (近5天 & 近22天) + 账号生涯 + 本船单排/双排/三排
    let rand_page = page(&Model { battle: Some(b.clone()), ..Default::default() }, &opened);
    let rt = texts(&rand_page);
    for expected in ["本船", "近期表现", "账号生涯", "本船单排", "58% (12)", "本船双排", "60% (30)", "本船三排", "近5天本船场次", "近5天场次", "近22天场次", "近5天单排", "单排胜率", "双排胜率", "三排胜率"] {
        assert!(rt.contains(&expected), "Random missing {expected} in {rt:?}");
    }

    // Ranked: 近期表现 shows 近5天排位 / 近22天排位 + 近22天单野
    let mut ranked_b = b.clone();
    ranked_b.mode = "ranked".into();
    let ranked_page = page(&Model { battle: Some(ranked_b), ..Default::default() }, &opened);
    let rkt = texts(&ranked_page);
    for expected in ["近5天排位", "近5天排位经验", "近5天排位场均", "近22天排位", "近22天单野"] {
        assert!(rkt.contains(&expected), "Ranked missing {expected} in {rkt:?}");
    }

    // Clan: 近期表现 shows 近22天军团 + 近22天单野
    let mut clan_b = b.clone();
    clan_b.mode = "clan".into();
    let clan_page = page(&Model { battle: Some(clan_b), ..Default::default() }, &opened);
    let clt = texts(&clan_page);
    for expected in ["近22天军团", "近22天单野"] {
        assert!(clt.contains(&expected), "Clan missing {expected} in {clt:?}");
    }

    // M4: prefs.yuyuko == false hides cached recent stats (both 近7天本船 and 近期表现)
    let off_yuyuko = View { prefs: Prefs { yuyuko: false, ..opened.prefs }, ..opened };
    let off_page = page(&Model { battle: Some(b.clone()), ..Default::default() }, &off_yuyuko);
    let ot = texts(&off_page);
    assert!(!ot.iter().any(|t| *t == "近期表现" || t.starts_with("近5天")), "{ot:?}");

    // M6: Ranked/Clan fall back per-mode when month lacks solo/club but week has it
    let mut b_m6 = b.clone();
    b_m6.mode = "clan".into();
    let r_m6 = b_m6.allies.players[0].recent.as_mut().unwrap();
    r_m6.month.as_mut().unwrap().club = None;
    r_m6.month.as_mut().unwrap().solo = None;
    r_m6.week.as_mut().unwrap().club = Some(RecentMode { battles: 4.0, win_rate: 75.0, avg_damage: None, avg_xp: None });
    let m6_page = page(&Model { battle: Some(b_m6), ..Default::default() }, &opened);
    let m6t = texts(&m6_page);
    assert!(m6t.contains(&"近5天军团") && m6t.contains(&"近5天单野"), "{m6t:?}");

    // M9: Ranked career & seasons still render when p.overall is None
    let mut b_m9 = b;
    b_m9.mode = "ranked".into();
    let p9 = &mut b_m9.allies.players[0];
    p9.overall = None;
    let line = RankLine { battles: 40.0, wins: 22.0, damage: 2_400_000.0, xp: 56_000.0 };
    p9.ranked = Some(Ranked {
        solo: line,
        rank: line,
        ship: None,
        league: None,
        seasons: vec![Season { name: "S24".into(), tier: Some(10), league: Some(1), best_rank: Some(2), battles: 40.0, wins: 22.0, damage: 2_400_000.0 }],
        eq: None,
    });
    let m9_page = page(&Model { battle: Some(b_m9), ..Default::default() }, &opened);
    let m9t = texts(&m9_page);
    assert!(m9t.contains(&"账号生涯") && m9t.contains(&"排位场次") && m9t.contains(&"历届排位"), "{m9t:?}");
}

#[test]
fn bug5_responsive_nav_has_zero_overlap_across_languages_and_widths() {
    let m = Model { battle: Some(fixture()), ..Default::default() };
    let d = Lists::default();
    for lang in [Lang::En, Lang::Zh, Lang::Ja, Lang::Tw] {
        for tab in [Tab::Focus, Tab::Roster, Tab::Stats] {
            for w in [480.0, 600.0, 720.0, 864.0, 960.0, 1060.0] {
                let v = View { tab, size: (w, PAGE_H), prefs: Prefs { lang, ..Default::default() }, ..view() };
                let p = super::page(&m, &d, &v, &Flat);
                let nav_hits: Vec<(Rect, Hit)> = p.hits.iter().copied().filter(|(r, _)| r.y < NAV).collect();
                for (i, (a, ha)) in nav_hits.iter().enumerate() {
                    assert!(a.x >= 0.0 && a.right() <= w + 0.5, "{lang:?} {tab:?} w={w}: {ha:?} out of bounds {a:?}");
                    for (b, hb) in &nav_hits[i + 1..] {
                        let overlap = a.x < b.right() - 0.5 && b.x < a.right() - 0.5 && a.y < b.bottom() - 0.5 && b.y < a.bottom() - 0.5;
                        assert!(!overlap, "{lang:?} {tab:?} w={w}: nav hit {ha:?} {a:?} overlaps {hb:?} {b:?}");
                    }
                }
                if lang == Lang::En && w == 1060.0 {
                    let t = texts(&p);
                    assert!(t.contains(&"Data") && t.contains(&"Notes"), "English nav labels should be shortened: {t:?}");
                    assert!(!t.contains(&"Numbers") && !t.contains(&"Notebook"));
                }
            }
        }
    }
}

#[test]
fn help_renders_tables_quotes_and_all_faqs_within_card_at_narrow_and_wide() {
    let faq = &*super::help::FAQ;
    assert!(!faq.is_empty());
    let at = |p: &Page, i: usize| p.hits.iter().find(|h| h.1 == Hit::Help(i)).map(|h| h.0);

    for (i, qa) in faq.iter().enumerate() {
        assert!(!qa.a.contains("**"), "FAQ {i} contains raw '**': {}", qa.q);
    }

    for w in [720.0, 840.0, 1060.0] {
        let base = View { tab: Tab::Help, size: (w, 4000.0), ..view() };
        let cats = &*super::help::CATS;

        for (c, cat) in cats.iter().enumerate() {
            let cat_base = View { help_cat: c, ..base };
            let shut = super::page(&Model::default(), &Lists::default(), &cat_base, &Flat);
            let first_idx = cat.items[0];
            let first_hit = at(&shut, first_idx).unwrap_or_else(|| panic!("w={w} cat={c}: missing Hit::Help({first_idx})"));
            let (pane_left, pane_right) = (first_hit.x, first_hit.right());
            for ci in 0..cats.len() {
                let pill = shut
                    .hits
                    .iter()
                    .find(|h| h.1 == Hit::HelpCat(ci))
                    .map(|h| h.0)
                    .unwrap_or_else(|| panic!("w={w} cat={c}: missing Hit::HelpCat({ci})"));
                assert!(
                    pill.x >= pane_left - 0.5 && pill.right() <= pane_right + 0.5,
                    "w={w} cat={c}: pill {ci} {pill:?} overflows [{pane_left}..{pane_right}]"
                );
            }

            for (pos, &i) in cat.items.iter().enumerate() {
                let qa = &faq[i];
                let open = super::page(&Model::default(), &Lists::default(), &View { help: Some(i), ..cat_base }, &Flat);
                let hit_i = at(&open, i).unwrap_or_else(|| panic!("w={w} faq={i}: missing Hit::Help({i})"));
                let card = open
                    .scene
                    .items
                    .iter()
                    .filter(|item| item.id.0 == "faq")
                    .find_map(|item| match item.kind {
                        Kind::Fill { rect, color, .. } if color == WHITE && rect.w >= pane_right - pane_left - 1.0 && rect.y >= hit_i.y - 48.0 * pos as f32 - 1.0 => Some(rect),
                        _ => None,
                    })
                    .unwrap_or_else(|| panic!("w={w} faq={i}: missing white FAQ card"));

                let faq_texts: Vec<(&str, f32, f32, f32)> = open
                    .scene
                    .items
                    .iter()
                    .filter(|item| item.id.0 == "faq")
                    .filter_map(|item| match &item.kind {
                        Kind::Text { text, x, y, align, size, weight, .. } => {
                            let tw = Flat.width(text, Style::face(()), *size, *weight);
                            let left = match align {
                                Align::Left => *x,
                                Align::Center => x - tw / 2.0,
                                Align::Right => x - tw,
                            };
                            Some((text.as_str(), left, left + tw, *y))
                        }
                        _ => None,
                    })
                    .collect();

                for &(text, left, right, y) in &faq_texts {
                    assert!(
                        left >= pane_left - 0.5 && right <= pane_right + 0.5,
                        "w={w} faq={i}: text '{text}' [{left}..{right}] overflows [{pane_left}..{pane_right}]"
                    );
                    if y >= card.y - 0.5 {
                        assert!(
                            y <= card.bottom(),
                            "w={w} faq={i}: text '{text}' y={y} outside card [{}, {}]",
                            card.y,
                            card.bottom()
                        );
                    }
                    assert!(!text.contains("**"), "w={w} faq={i}: raw '**' in drawn text '{text}'");
                }

                if let Some(&next_idx) = cat.items.get(pos + 1) {
                    let next_open = at(&open, next_idx).unwrap_or_else(|| panic!("w={w} faq={i}: missing Hit::Help({next_idx})"));
                    let next_shut = at(&shut, next_idx).unwrap_or_else(|| panic!("w={w} shut: missing Hit::Help({next_idx})"));
                    assert!(
                        next_open.y > next_shut.y,
                        "w={w} faq={i}: next row y={} must be below closed y={}",
                        next_open.y,
                        next_shut.y
                    );
                    let q_i_idx = open
                        .scene
                        .items
                        .iter()
                        .position(|item| {
                            item.id.0 == "faq"
                                && matches!(item.kind, Kind::Text { align: Align::Left, y, .. } if y >= hit_i.y && y <= hit_i.bottom())
                        })
                        .unwrap_or_else(|| panic!("w={w} faq={i}: missing question text in 'faq'"));
                    let q_next_idx = open
                        .scene
                        .items
                        .iter()
                        .position(|item| {
                            item.id.0 == "faq"
                                && matches!(item.kind, Kind::Text { align: Align::Left, y, .. } if y >= next_open.y && y <= next_open.bottom())
                        })
                        .unwrap_or_else(|| panic!("w={w} faq={i}: missing next question text in 'faq'"));
                    assert!(q_i_idx < q_next_idx, "w={w} faq={i}: FAQ items out of order");
                    let answer_end = if q_next_idx > 0
                        && open.scene.items[q_next_idx - 1].id.0 == "faq"
                        && matches!(&open.scene.items[q_next_idx - 1].kind, Kind::Text { text, align: Align::Right, .. } if text == "+")
                    {
                        q_next_idx - 1
                    } else {
                        q_next_idx
                    };
                    for item in &open.scene.items[q_i_idx + 1..answer_end] {
                        if item.id.0 != "faq" {
                            continue;
                        }
                        if let Kind::Text { text, y, .. } = &item.kind {
                            assert!(
                                *y >= hit_i.bottom() && *y <= next_open.y,
                                "w={w} faq={i}: answer text '{text}' y={y} outside [{}, {}]",
                                hit_i.bottom(),
                                next_open.y
                            );
                        }
                    }
                }

                if qa.a.contains("\n|") {
                    let has_border = open
                        .scene
                        .items
                        .iter()
                        .any(|item| item.id.0 == "faq" && matches!(item.kind, Kind::Border { rect, .. } if rect.y >= card.y - 0.5));
                    assert!(has_border, "w={w} faq={i}: table FAQ must emit Kind::Border in section 'faq'");
                    for &(text, _, _, _) in &faq_texts {
                        assert!(!text.contains('|'), "w={w} faq={i}: raw '|' left in drawn text '{text}'");
                    }
                    let mut push_clips = 0usize;
                    let mut pop_clips = 0usize;
                    for item in open.scene.items.iter().filter(|item| item.id.0 == "faq") {
                        match item.kind {
                            Kind::PushClip { rect, .. } => {
                                push_clips += 1;
                                assert!(
                                    rect.x >= pane_left - 0.5 && rect.right() <= pane_right + 0.5,
                                    "w={w} faq={i}: PushClip {rect:?} overflows [{pane_left}..{pane_right}]"
                                );
                                assert!(
                                    rect.y >= card.y - 0.5 && rect.bottom() <= card.bottom() + 0.5,
                                    "w={w} faq={i}: PushClip {rect:?} outside card [{}, {}]",
                                    card.y,
                                    card.bottom()
                                );
                            }
                            Kind::PopClip => pop_clips += 1,
                            _ => {}
                        }
                    }
                    assert!(push_clips > 0 && push_clips == pop_clips, "w={w} faq={i}: PushClip({push_clips}) != PopClip({pop_clips})");
                }

                if qa.a.contains("\n> ") {
                    for &(text, _, _, _) in &faq_texts {
                        assert!(!text.starts_with("> "), "w={w} faq={i}: unstripped '> ' prefix in drawn text '{text}'");
                    }
                }
            }
        }
    }

    for idx in [0, 4.min(faq.len() - 1)] {
        let scroll_v = View { tab: Tab::Help, size: (720.0, 720.0), help_cat: super::help::cat_of(idx), help: Some(idx), ..view() };
        let open = super::page(&Model::default(), &Lists::default(), &scroll_v, &Flat);
        let hit_i = at(&open, idx).unwrap_or_else(|| panic!("720x720 faq={idx}: missing Hit::Help({idx})"));
        let (pane_left, pane_right) = (hit_i.x, hit_i.right());
        for item in open.scene.items.iter().filter(|item| item.id.0 == "faq") {
            if let Kind::Text { text, x, align, size, weight, .. } = &item.kind {
                let tw = Flat.width(text, Style::face(()), *size, *weight);
                let left = match align {
                    Align::Left => *x,
                    Align::Center => x - tw / 2.0,
                    Align::Right => x - tw,
                };
                let right = left + tw;
                assert!(
                    left >= pane_left - 0.5 && right <= pane_right + 0.5,
                    "720x720 faq={idx}: text '{text}' [{left}..{right}] overflows [{pane_left}..{pane_right}]"
                );
            }
        }
    }
}

#[test]
fn help_faq_is_not_mangled_in_non_zh_languages() {
    let faq_texts = |lang: Lang, idx: usize| -> Vec<String> {
        let cats = super::help::cats_for(lang);
        let cat = cats.iter().position(|c| c.items.contains(&idx)).unwrap_or(0);
        let mut v = View { tab: Tab::Help, size: (1060.0, 4000.0), help_cat: cat, help: Some(idx), ..view() };
        v.prefs.lang = lang;
        let p = super::page(&Model::default(), &Lists::default(), &v, &Flat);
        p.scene
            .items
            .iter()
            .filter(|item| item.id.0 == "faq")
            .filter_map(|item| match &item.kind {
                Kind::Text { text, .. } => Some(text.clone()),
                _ => None,
            })
            .collect()
    };
    let zh_faq = super::help::faq_for(Lang::Zh);
    let zh_cats: Vec<&[usize]> = super::help::cats_for(Lang::Zh).iter().map(|c| c.items.as_slice()).collect();
    let han = |s: &str| s.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c));

    for lang in [Lang::Tw, Lang::En, Lang::Ja] {
        let faq = super::help::faq_for(lang);
        assert_eq!(faq.len(), zh_faq.len(), "{lang:?} FAQ length mismatch");
        let cats: Vec<&[usize]> = super::help::cats_for(lang).iter().map(|c| c.items.as_slice()).collect();
        assert_eq!(cats, zh_cats, "{lang:?} FAQ category grouping mismatch");
        for (i, qa) in faq.iter().enumerate() {
            assert!(!qa.cat.trim().is_empty() && !qa.q.trim().is_empty() && !qa.a.trim().is_empty(), "{lang:?} FAQ[{i}] has empty field");
            assert!(!qa.a.contains("**"), "{lang:?} FAQ[{i}] contains raw '**'");
            if lang == Lang::En {
                assert!(!han(&qa.cat) && !han(&qa.q) && !han(&qa.a), "En FAQ[{i}] contains Han characters");
            }
            if matches!(lang, Lang::En | Lang::Ja) {
                assert!(!qa.q.contains('万') && !qa.a.contains('万') && !qa.a.contains("w+"), "{lang:?} FAQ[{i}] uses Chinese damage unit");
            }
        }
        if matches!(lang, Lang::En | Lang::Ja) {
            assert!(faq[7].a.contains("52k+"), "{lang:?} FAQ[7] missing 52k+");
        }
    }

    for idx in [0, 8, 15] {
        let zh = faq_texts(Lang::Zh, idx);
        assert!(!zh.is_empty(), "faq={idx}: no 'faq' text items");
        for lang in [Lang::En, Lang::Ja, Lang::Tw] {
            let got = faq_texts(lang, idx);
            assert!(!got.is_empty(), "faq={idx} in {lang:?} empty");
            assert_ne!(got, zh, "faq={idx} in {lang:?} was not localized");
            if lang == Lang::En {
                assert!(got.iter().all(|s| !han(s)), "En faq={idx} rendered Han text: {got:?}");
            }
        }
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn non_chinese_damage_uses_k_not_wan_or_w() {
    let exact = crate::battle::PlayerNow { damage: 123_400.0, exact: true, ..Default::default() };
    let approx = crate::battle::PlayerNow { damage: 123_400.0, exact: false, ..Default::default() };
    for (lang, wan_exp, block_exact, block_approx) in [
        (Lang::Zh, "12.3万", "12.3w", "12.3w+"),
        (Lang::Tw, "12.3萬", "12.3w", "12.3w+"),
        (Lang::En, "123k", "123k", "123k+"),
        (Lang::Ja, "123k", "123k", "123k+"),
    ] {
        crate::lang::set(lang);
        assert_eq!(crate::battle::wan(Some(123_400.0)), wan_exp, "{lang:?} wan");
        assert_eq!(super::roster::block_wan(&exact), block_exact, "{lang:?} block exact");
        assert_eq!(super::roster::block_wan(&approx), block_approx, "{lang:?} block approx");
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn help_json_matches_code_tiers_and_alerts() {
    let faq = &*super::help::FAQ;
    let mut seen = std::collections::BTreeSet::new();
    for pct in 0..=100 {
        let (label, _) = crate::battle::verdict(Some(pct as f64 / 100.0));
        seen.insert(label);
        assert!(faq[0].a.contains(label), "FAQ[0] missing verdict label '{label}' (from {pct}%)");
    }
    let expected_verdicts = ["胜券在握", "大优", "顺风", "小优", "微优", "胶着", "微劣", "小劣", "逆风", "大劣", "大势已去"];
    assert_eq!(seen.len(), expected_verdicts.len(), "unexpected verdict label count: {seen:?}");
    for label in expected_verdicts {
        assert!(seen.contains(label), "battle::verdict never returned '{label}'");
        assert!(faq[0].a.contains(label), "FAQ[0] missing '{label}'");
    }

    for token in ["红", "橙", "黄", "绿", "蓝", "紫", "深紫", "彩虹", "5.2w+"] {
        assert!(faq[7].a.contains(token), "FAQ[7] missing '{token}'");
    }

    for alert in ["连杀", "爆发", "超常发挥", "点火", "抗线"] {
        assert!(faq[8].a.contains(alert), "FAQ[8] missing alert '{alert}'");
    }
    assert!(!faq[8].a.contains("连沉预警"), "FAQ[8] must not contain '连沉预警'");
}

#[test]
fn feature14_responsive_breakpoints_and_short_sidebar_no_overlap() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    let d = Lists::default();
    // 984: 2-column desktop layout with left SIDE=220 and side-by-side roster with 6 stat figures
    let p_984 = super::page(&m, &d, &View { tab: Tab::Roster, size: (984.0, PAGE_H), ..view() }, &Flat);
    let ally_0 = p_984.hits.iter().find(|h| h.1 == Hit::Player(false, 0)).unwrap().0;
    let enemy_0 = p_984.hits.iter().find(|h| h.1 == Hit::Player(true, 0)).unwrap().0;
    assert!(ally_0.x >= SIDE && (ally_0.y - enemy_0.y).abs() < 1.0, "at 984 allies and enemies sit side-by-side right of SIDE");
    assert!(texts(&p_984).contains(&"船场均") && texts(&p_984).contains(&"经验"), "984 keeps all 6 stat figures");

    // 850.67 and 720: landscape/square windows always keep the 220px left sidebar and side-by-side roster
    for w in [850.67, 720.0] {
        let p = super::page(&m, &d, &View { tab: Tab::Roster, size: (w, PAGE_H), ..view() }, &Flat);
        let ally_0 = p.hits.iter().find(|h| h.1 == Hit::Player(false, 0)).unwrap().0;
        let enemy_0 = p.hits.iter().find(|h| h.1 == Hit::Player(true, 0)).unwrap().0;
        assert!(ally_0.x >= SIDE && (ally_0.y - enemy_0.y).abs() < 1.0, "at {w}x{PAGE_H} allies and enemies sit side-by-side right of SIDE");
    }

    // 480x720 and 680x900 (narrow-strip / narrow-portrait): compact top bar + stacked roster keeping all 6 stat figures
    for (w, h) in [(480.0, PAGE_H), (680.0, 900.0)] {
        let p = super::page(&m, &d, &View { tab: Tab::Roster, size: (w, h), ..view() }, &Flat);
        let ally_0 = p.hits.iter().find(|h| h.1 == Hit::Player(false, 0)).unwrap().0;
        let enemy_0 = p.hits.iter().find(|h| h.1 == Hit::Player(true, 0)).unwrap().0;
        assert!(ally_0.x < 100.0 && enemy_0.y > ally_0.bottom() + 20.0, "at {w}x{h} compact bar stacks enemies below allies");
        assert!(texts(&p).contains(&"船场均") && texts(&p).contains(&"经验"), "{w}x{h} stacked roster keeps all 6 stat figures");
    }

    // 480x720 compact top bar shows opening MM lean + 胜率 pill before 2:00, and winrate + 分房 pill from 2:00 on without overlap
    m.pre = Some(0.37);
    if let Some(f) = m.frame.as_mut() {
        f.sec = Some(60.0);
        f.p = Some(0.37);
        f.own = Some(Own { with: 0.37, without: 0.28, target: 100_000.0, dealt: 80_000.0, division: false, even: Some(150_000.0), sure: Some(295_000.0), credit: 20_000.0 });
    }
    let side_items_of = |p: &Page| -> Vec<(String, Rect)> {
        p.scene
            .items
            .iter()
            .filter(|i| i.id.0 == "side")
            .filter_map(|i| match &i.kind {
                Kind::Text { text, x, y, align, size, weight, .. } if !text.trim().is_empty() => {
                    let tw = Flat.width(text, Style::face(()), *size, *weight);
                    let left = match align {
                        Align::Left => *x,
                        Align::Center => x - tw / 2.0,
                        Align::Right => x - tw,
                    };
                    Some((text.clone(), Rect::new(left, *y - *size, tw, *size)))
                }
                _ => None,
            })
            .collect()
    };
    let check_no_overlap = |items: &[(String, Rect)], label: &str| {
        for (i, (t1, r1)) in items.iter().enumerate() {
            for (t2, r2) in &items[i + 1..] {
                if (r1.y - r2.y).abs() < 6.0 {
                    assert!(r1.right() <= r2.x + 0.5 || r2.right() <= r1.x + 0.5, "compact bar overlap ({label}) at 480: {t1} {r1:?} vs {t2} {r2:?}");
                }
            }
        }
    };
    let p_480 = super::page(&m, &d, &View { tab: Tab::Roster, size: (480.0, PAGE_H), ..view() }, &Flat);
    let side_items = side_items_of(&p_480);
    let side_joined: Vec<&str> = side_items.iter().map(|(t, _)| t.as_str()).collect();
    assert!(side_joined.contains(&"−44"), "compact bar opening shows MM lean: {side_joined:?}");
    assert!(side_joined.contains(&"胜率") && side_joined.contains(&"37%"), "compact bar opening shows 胜率 pill: {side_joined:?}");
    assert!(p_480.tips.iter().any(|(_, k)| *k == "without") && p_480.tips.iter().any(|(_, k)| *k == "forecast"), "{:?}", p_480.tips);
    assert!(side_joined.iter().any(|t| t.contains("纸面分量")), "compact bar shows paper share: {side_joined:?}");
    assert!(side_joined.iter().any(|t| t.contains("稳赢") || t.contains("五五开") || t.contains("已稳")), "compact bar shows damage goal: {side_joined:?}");
    check_no_overlap(&side_items, "opening");

    m.frame.as_mut().unwrap().sec = Some(180.0);
    let p_480_live = super::page(&m, &d, &View { tab: Tab::Roster, size: (480.0, PAGE_H), ..view() }, &Flat);
    let live_items = side_items_of(&p_480_live);
    let live_joined: Vec<&str> = live_items.iter().map(|(t, _)| t.as_str()).collect();
    assert!(live_joined.iter().any(|t| t.contains('%')), "compact bar live shows winrate: {live_joined:?}");
    assert!(live_joined.contains(&"分房") && live_joined.contains(&"−44"), "compact bar live shows 分房 pill: {live_joined:?}");
    check_no_overlap(&live_items, "live");
    m.frame.as_mut().unwrap().sec = Some(60.0);

    // Short desktop window (1060x400): damage goal never collides with map/clock footer, and even shorter (340px / replay strip) enables sidebar scrolling
    m.curve = vec![(0.0, 0.5), (180.0, 0.62)];
    m.battle.as_mut().unwrap().mode = "ranked".into();
    let p_400 = super::page(&m, &d, &View { tab: Tab::Focus, size: (1060.0, 400.0), ..view() }, &Flat);
    let p_340 = super::page(&m, &d, &View { tab: Tab::Focus, size: (1060.0, 340.0), ..view() }, &Flat);
    assert!(p_340.side.is_some(), "very short desktop sidebar enables vertical scrolling");
    let side_texts: Vec<(String, Rect)> = p_400
        .scene
        .items
        .iter()
        .filter(|i| i.id.0 == "side" || i.id.0 == "side-low")
        .filter_map(|i| match &i.kind {
            Kind::Text { text, x, y, size, .. } if !text.trim().is_empty() => Some((text.clone(), Rect::new(*x, *y - *size, 180.0, *size))),
            _ => None,
        })
        .collect();
    let clock_r = p_400.tips.iter().find(|t| t.1 == "clock").unwrap().0;
    for (txt, r) in &side_texts {
        if txt.contains("至少打") || txt.contains("纸面分量") || txt.contains("已打够") {
            assert!(r.y + r.h <= clock_r.y + 0.5, "sidebar goal {txt} {r:?} collides with clock footer {clock_r:?}");
        }
    }
}

#[test]
fn h1_nav_overflow_menu_hits_precede_underlying_controls() {
    let m = Model { battle: Some(fixture()), ..Default::default() };
    let v = View { tab: Tab::Settings, size: (480.0, PAGE_H), nav_menu: true, prefs: Prefs { lang: Lang::En, ..Default::default() }, ..view() };
    let p = super::page(&m, &Lists::default(), &v, &Flat);
    let dismiss_idx = p.hits.iter().position(|h| h.1 == Hit::NavDismiss).expect("NavDismiss backdrop");
    let help_idx = p.hits.iter().position(|h| h.1 == Hit::Tab(Tab::Help)).expect("Help in overflow menu");
    assert!(help_idx < dismiss_idx, "menu items must precede NavDismiss backdrop");
    let (hr, _) = p.hits[help_idx];
    let cx = hr.x + hr.w / 2.0;
    let cy = hr.y + hr.h / 2.0;
    let first_match = p.hits.iter().find(|(r, _)| r.contains(cx, cy)).map(|h| h.1);
    assert_eq!(first_match, Some(Hit::Tab(Tab::Help)), "clicking overflow item must not pass through");
}

#[test]
fn m10_l2_compact_bar_shows_warnings_and_translates_goal_at_480() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    m.battle.as_mut().unwrap().mode = "ranked".into();
    let p_ranked = super::page(&m, &Lists::default(), &View { size: (480.0, PAGE_H), ..view() }, &Flat);
    assert!(texts(&p_ranked).contains(&"排位为未开发功能，可能不准"), "compact bar shows ranked warning at 480");

    m.battle.as_mut().unwrap().mode = "clan".into();
    m.frame.as_mut().unwrap().sec = Some(60.0);
    let p_clan = super::page(&m, &Lists::default(), &View { size: (480.0, PAGE_H), ..view() }, &Flat);
    assert!(texts(&p_clan).contains(&"军团战只看实况"), "compact bar shows clan warning at 480");

    m.battle.as_mut().unwrap().mode = "pvp".into();
    m.frame.as_mut().unwrap().sec = Some(180.0);
    let p_en = super::page(&m, &Lists::default(), &View { size: (480.0, PAGE_H), prefs: Prefs { lang: Lang::En, ..Default::default() }, ..view() }, &Flat);
    crate::lang::set(Lang::Zh);
    for t in texts(&p_en) {
        assert!(!t.chars().any(|c| ('\u{4e00}'..='\u{9fff}').contains(&c)), "English compact bar leaked Chinese: {t}");
    }
}

#[test]
fn m11_short_window_with_replay_strip_keeps_usable_sidebar_viewport() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    m.curve = vec![(0.0, 0.5), (180.0, 0.62)];
    m.battle.as_mut().unwrap().mode = "ranked".into();
    let pb = replayed();
    let d = Lists { playback: Some(&pb), ..Lists::default() };
    let p = super::page(&m, &d, &View { tab: Tab::Focus, size: (1060.0, 400.0), ..view() }, &Flat);
    let bar = p.side.expect("400px window with replay strip should enable sidebar scroll");
    assert!(bar.area.h > 60.0, "sidebar scroll viewport too small: {:?}", bar.area);
}

#[test]
fn m4_breakpoints_with_scrollbar_preserve_six_figures() {
    let mut m = Model { battle: Some(fixture()), ..Default::default() };
    play(&mut m);
    for w in [480.0, 984.0] {
        let p = super::page(&m, &Lists::default(), &View { tab: Tab::Roster, size: (w, 400.0), ..view() }, &Flat);
        assert!(p.pane.is_some(), "400px height at {w} should have scrollbar");
        assert!(texts(&p).contains(&"船场均") && texts(&p).contains(&"经验"), "at {w}x400 with scrollbar, all 6 figures must remain visible");
    }
}

#[test]
fn m5_compact_bar_joins_standin_and_mode_warnings() {
    let mut b = fixture();
    b.mode = "ranked".into();
    b.allies.players[0].ship.stand_in = Some("TestShip".into());
    let mut m = Model { battle: Some(b), ..Default::default() };
    play(&mut m);
    let p = super::page(&m, &Lists::default(), &View { size: (480.0, PAGE_H), ..view() }, &Flat);
    let joined = texts(&p).into_iter().find(|t| t.contains("未识别舰船") && t.contains("排位为未开发功能")).unwrap_or("");
    assert!(!joined.is_empty(), "compact bar must join stand-in and ranked warnings: {:?}", texts(&p));
}

#[test]
fn m6_account_selector_stays_reachable_at_480_with_update_found() {
    let got = answer();
    let history = logged(&got);
    let mut d = lists(&got, &history);
    let acc = recent::Account { region: "asia".into(), id: 1, name: "TestPlayer".into() };
    d.account = Some(&acc);
    let v = View { tab: Tab::Stats, size: (480.0, PAGE_H), update: Update::Found, nav_menu: true, ..view() };
    let p = super::page(&Model::default(), &d, &v, &Flat);
    assert!(p.hits.iter().any(|h| h.1 == Hit::Account), "Hit::Account must remain reachable at 480 with Update::Found");
}

#[test]
fn mm_breakdown_excludes_user_division_and_hides_after_two_minutes() {
    use radar_core::live::divisions as div;

    let mut b = fixture();
    for (i, p) in b.allies.players.iter_mut().enumerate() {
        p.account_id = Some(format!("{}", 100 + i));
        p.status = "ready".into();
        p.is_self = i == 0;
        p.flags = Flags::default();
        p.overall = Some(Overall { battles: 1000.0, win_rate: 50.0, pr: Some(1200.0), solo_battles: 1000.0, solo_win_rate: Some(50.0), avg_xp: None, div2_battles: None, div2_win_rate: None, div3_battles: None, div3_win_rate: None });
        p.score = Some(1200.0);
        if i < 3 {
            p.ship.kind = "Destroyer".into();
            p.flags.super_boss = true;
            p.score = Some(2600.0);
        } else if i == 3 {
            p.ship.kind = "Destroyer".into();
            p.score = Some(900.0);
        } else if i == 4 {
            p.ship.kind = "Cruiser".into();
            p.score = Some(800.0);
        }
    }
    for (i, p) in b.enemies.players.iter_mut().enumerate() {
        p.account_id = Some(format!("{}", 200 + i));
        p.status = "ready".into();
        p.is_self = false;
        p.flags = Flags::default();
        p.overall = Some(Overall { battles: 1000.0, win_rate: 54.0, pr: Some(1500.0), solo_battles: 1000.0, solo_win_rate: Some(54.0), avg_xp: None, div2_battles: None, div2_win_rate: None, div3_battles: None, div3_win_rate: None });
        p.score = Some(1400.0);
        if i < 3 {
            p.ship.kind = "Battleship".into();
            p.flags.super_boss = i < 2;
            p.score = Some(2300.0);
        } else if i == 3 {
            p.ship.kind = "Destroyer".into();
            p.score = Some(1900.0);
        }
    }

    let mut m = Model { battle: Some(b.clone()), pre: Some(0.56), ..Default::default() };
    play(&mut m);
    let f = m.frame.as_mut().unwrap();
    f.sec = Some(60.0);
    f.own = Some(Own { with: 0.56, without: 0.21, target: 1e5, dealt: 0.0, division: true, even: Some(1.2e5), sure: Some(1.8e5), credit: 0.0 });
    f.divisions = vec![
        div::Division { ally: true, accounts: vec![100, 101, 102], points: 35.0, record: Some(65.0), kind: div::Kind::Boss, core: Some(100) },
        div::Division { ally: false, accounts: vec![200, 201, 202], points: 22.0, record: Some(60.0), kind: div::Kind::Boss, core: Some(200) },
    ];
    f.pulls = vec![
        div::PlayerPull { account: 100, points: 14.0 },
        div::PlayerPull { account: 101, points: 11.0 },
        div::PlayerPull { account: 102, points: 10.0 },
        div::PlayerPull { account: 103, points: -15.0 },
        div::PlayerPull { account: 104, points: -8.5 },
        div::PlayerPull { account: 200, points: 9.0 },
        div::PlayerPull { account: 201, points: 8.0 },
        div::PlayerPull { account: 202, points: 5.0 },
        div::PlayerPull { account: 203, points: 15.0 },
    ];

    crate::lang::set(Lang::Zh);
    let bd = super::focus::mm_breakdown(&m, m.battle.as_ref().unwrap()).expect("opening breakdown");
    assert_eq!(bd.rows.len(), 3, "expected all 3 breakdown rows");
    assert_eq!(bd.rows[0].label, "车队对位");
    assert!(bd.rows[0].detail.contains("敌方 3人大佬车") && bd.rows[0].right.contains("−22"), "{:?}", bd.rows[0].detail);
    assert_eq!(bd.rows[1].label, "关键舰种");
    assert!(bd.rows[1].detail.contains("我方驱逐均分 1,050 vs 敌方 1,567"), "{:?}", bd.rows[1].detail);
    assert_eq!(bd.rows[2].label, "路人成色");
    assert!(bd.rows[2].detail.contains("我方 2短板·0大佬 vs 敌方 0短板·3大佬"), "{:?}", bd.rows[2].detail);

    // Hides after 2:00
    m.frame.as_mut().unwrap().sec = Some(120.0);
    assert!(super::focus::mm_breakdown(&m, m.battle.as_ref().unwrap()).is_none());

    // Multi-language & width layout verification (720 and 1060 in Zh, En, Ja, Tw)
    crate::lang::MISSED.with_borrow_mut(|s| s.clear());
    for lang in [Lang::Zh, Lang::En, Lang::Ja, Lang::Tw] {
        for w in [720.0, 1060.0] {
            let v = View { tab: Tab::Focus, size: (w, PAGE_H), prefs: Prefs { lang, ..view().prefs }, ..view() };
            m.frame.as_mut().unwrap().sec = Some(60.0);
            let p = super::page(&m, &Lists::default(), &v, &Flat);
            assert!(texts(&p).len() > 5);
            m.frame.as_mut().unwrap().sec = Some(120.0);
            let p_live = super::page(&m, &Lists::default(), &v, &Flat);
            let side_texts: Vec<_> = p_live.scene.items.iter().filter_map(|i| match &i.kind {
                Kind::Text { text, x, y, size, weight, .. } if i.id.0 == "side" && *y < 40.0 => {
                    Some((text.clone(), *x, Flat.width(text, Style::face(()), *size, *weight)))
                }
                _ => None,
            }).collect();
            if side_texts.len() == 2 {
                let left_end = side_texts[1].1 + side_texts[1].2;
                let right_start = side_texts[0].1 - side_texts[0].2;
                assert!(left_end <= right_start, "overlap in {lang:?} at {w}: {side_texts:?}");
            }
        }
    }
    let missed = crate::lang::MISSED.with_borrow(|s| s.iter().cloned().collect::<Vec<_>>());
    assert!(missed.is_empty(), "English translations missing: {missed:?}");
    crate::lang::set(Lang::Zh);

    // Hides when |lean| < 20
    m.frame.as_mut().unwrap().sec = Some(60.0);
    m.frame.as_mut().unwrap().own.as_mut().unwrap().without = 0.52;
    assert!(super::focus::mm_breakdown(&m, m.battle.as_ref().unwrap()).is_none());
    m.frame.as_mut().unwrap().own.as_mut().unwrap().without = 0.21;

    // Hides in clan mode
    let orig_mode = std::mem::replace(&mut m.battle.as_mut().unwrap().mode, "clan".into());
    assert!(super::focus::mm_breakdown(&m, m.battle.as_ref().unwrap()).is_none());
    m.battle.as_mut().unwrap().mode = orig_mode;

    // Fallback row when |lean| >= 20 but pulls near 0 and no divisions/boss/weak imbalance
    let f_fb = m.frame.as_mut().unwrap();
    f_fb.divisions.clear();
    f_fb.pulls = vec![div::PlayerPull { account: 103, points: 0.5 }];
    let b_fb = m.battle.as_mut().unwrap();
    for p in b_fb.allies.players.iter_mut().chain(b_fb.enemies.players.iter_mut()) {
        p.flags = Flags::default();
        p.score = Some(1300.0);
    }
    let fb = super::focus::mm_breakdown(&m, m.battle.as_ref().unwrap()).expect("fallback breakdown");
    assert_eq!(fb.rows.len(), 1);
    assert_eq!(fb.rows[0].label, "说明");

    // Hides when pulls is empty
    m.frame.as_mut().unwrap().pulls.clear();
    assert!(super::focus::mm_breakdown(&m, m.battle.as_ref().unwrap()).is_none());
}

#[test]
fn mm_blind_review_regressions() {
    use radar_core::live::divisions as div;

    // Bug 1: hovering the live 开局分房 anchor pill at sec >= 120.0 must resolve to "without", not "chance"
    let mut m = Model { battle: Some(fixture()), pre: Some(0.56), ..Default::default() };
    play(&mut m);
    let f = m.frame.as_mut().unwrap();
    (f.sec, f.p, f.own) = (Some(120.0), Some(0.55), Some(Own { with: 0.56, without: 0.38, target: 1e5, dealt: 0.0, division: true, even: Some(1.2e5), sure: None, credit: 0.0 }));
    let p_live = page(&m, &view());
    let anchor_rect = p_live.tips.iter().find_map(|(r, k)| (*k == "without").then_some(*r)).expect("live anchor tip rect");
    let cx = anchor_rect.x + anchor_rect.w / 2.0;
    let cy = anchor_rect.y + anchor_rect.h / 2.0;
    let hit_idx = p_live.tips.iter().rposition(|(r, _)| cx >= r.x && cx <= r.right() && cy >= r.y && cy <= r.bottom()).unwrap();
    assert_eq!(p_live.tips[hit_idx].1, "without", "live anchor tip was shadowed by {:?}", p_live.tips[hit_idx].1);
    let over = View { tip: Some((cx, cy)), ..view() };
    let hovered = page(&m, &over);
    let tip_text: String = hovered.scene.items.iter().filter(|i| i.id.0 == "tip").filter_map(|i| match &i.kind { Kind::Text { text, .. } => Some(text.as_str()), _ => None }).collect();
    assert_eq!(tip_text, TIPS["without"]);

    // Bug 2: 关键舰种 falls back to pull diff when PR average diff has opposite sign (never red +50)
    let mut b = fixture();
    for (i, p) in b.allies.players.iter_mut().enumerate() {
        p.account_id = Some(format!("{}", 300 + i));
        p.status = "ready".into();
        p.is_self = i == 0;
        p.flags = Flags::default();
        p.ship.kind = if i < 4 { "Destroyer".into() } else { "Battleship".into() };
        p.score = Some(if i == 3 { 1600.0 } else { 1300.0 });
    }
    for (i, p) in b.enemies.players.iter_mut().enumerate() {
        p.account_id = Some(format!("{}", 400 + i));
        p.status = "ready".into();
        p.is_self = false;
        p.flags = Flags::default();
        p.ship.kind = if i < 3 { "Destroyer".into() } else { "Battleship".into() };
        p.score = Some(if i < 3 { 1550.0 } else { 1300.0 });
    }
    let mut m2 = Model { battle: Some(b), pre: Some(0.55), ..Default::default() };
    play(&mut m2);
    let f2 = m2.frame.as_mut().unwrap();
    f2.sec = Some(60.0);
    f2.own = Some(Own { with: 0.55, without: 0.25, target: 1e5, dealt: 0.0, division: true, even: Some(1.2e5), sure: None, credit: 0.0 });
    f2.divisions = vec![div::Division { ally: true, accounts: vec![300, 301, 302], points: 25.0, record: Some(60.0), kind: div::Kind::Boss, core: Some(300) }];
    f2.pulls = vec![
        div::PlayerPull { account: 303, points: 2.0 },
        div::PlayerPull { account: 400, points: 4.0 },
        div::PlayerPull { account: 401, points: 4.0 },
        div::PlayerPull { account: 402, points: 4.0 },
    ];
    crate::lang::set(Lang::Zh);
    let bd2 = super::focus::mm_breakdown(&m2, m2.battle.as_ref().unwrap()).unwrap();
    let cls_row = bd2.rows.iter().find(|r| r.label == "关键舰种").expect("class row");
    assert_eq!(cls_row.right, "分量 −10");
    assert_eq!(cls_row.side, Side::Enemy);

    // Bug 5: tied 车队对位 (net.round() == 0.0) uses Side::Even
    let f2 = m2.frame.as_mut().unwrap();
    f2.divisions.push(div::Division { ally: true, accounts: vec![304, 305], points: 16.0, record: Some(55.0), kind: div::Kind::Boss, core: Some(304) });
    f2.divisions.push(div::Division { ally: false, accounts: vec![404, 405], points: 16.2, record: Some(55.0), kind: div::Kind::Boss, core: Some(404) });
    let bd5 = super::focus::mm_breakdown(&m2, m2.battle.as_ref().unwrap()).unwrap();
    let div_row = bd5.rows.iter().find(|r| r.label == "车队对位").expect("div row");
    assert_eq!(div_row.right, "分量 0");
    assert_eq!(div_row.side, Side::Even);

    // Bug 3: none of the 11 lean labels truncate with '…' in any language using realistic Approx widths
    m2.frame.as_mut().unwrap().own.as_mut().unwrap().with = 0.56;
    for lang in [Lang::Zh, Lang::Tw, Lang::En, Lang::Ja] {
        for wo in [0.05, 0.15, 0.25, 0.35, 0.42, 0.50, 0.58, 0.65, 0.75, 0.85, 0.95] {
            m2.frame.as_mut().unwrap().own.as_mut().unwrap().without = wo;
            let p = super::page(&m2, &Lists::default(), &View { tab: Tab::Focus, size: (1060.0, PAGE_H), prefs: Prefs { lang, ..view().prefs }, ..view() }, &super::shots::Approx);
            let strip_texts: Vec<&str> = p.scene.items.iter().filter_map(|i| match &i.kind {
                Kind::Text { text, y, .. } if i.id.0 == "side" && *y >= 115.0 && *y <= 150.0 => Some(text.as_str()),
                _ => None,
            }).collect();
            assert!(!strip_texts.is_empty(), "missing strip for {lang:?} wo={wo}");
            assert!(strip_texts.iter().all(|t| !t.contains('…')), "truncated lean label in {lang:?} wo={wo}: {strip_texts:?}");
        }
    }

    // Bug 4: no duplicate "{}人{}" in lang.json and English renders "{}-man {}"
    let raw_lang = include_str!("../../assets/lang.json");
    assert_eq!(raw_lang.matches("\"{}人{}\":").count(), 1, "duplicate {{}}人{{}} key in lang.json");
    crate::lang::set(Lang::En);
    assert_eq!(crate::lang::fmt("{}人{}", &["3", "Carry Div"]), "3-man Carry Div");
    crate::lang::set(Lang::Zh);
}

#[test]
fn joint_display_and_d19_estimate_are_isolated_and_labeled() {
    let mut b = fixture();
    b.allies.players[0].is_self = true;
    b.allies.players[0].account_id = Some("100".into());
    b.enemies.players[0].account_id = Some("200".into());
    b.enemies.players[1].account_id = Some("201".into());
    let mut m = Model { battle: Some(b), ..Default::default() };
    play(&mut m);
    m.did = vec![
        PlayerNow { account: 100, damage: 15_000.0, exact: true, ..Default::default() },
        PlayerNow { account: 200, damage: 5_000.0, exact: false, ..Default::default() },
        PlayerNow { account: 201, damage: 45_000.0, exact: true, ..Default::default() },
    ];
    let orig_p = m.p();
    let orig_forecast = m.forecast();
    m.joint = Some(crate::battle::JointDisplay {
        rev: 1,
        active: true,
        lib_id: "f4d0db7783d763bc".into(),
        p: Some(0.72),
        opening: Some(0.64),
        five: Some(0.70),
        has_credit: true,
        curve: vec![(0, 100, 0.64), (180, 200, 0.72)],
        damage_est: vec![(100, 99_999), (200, 32_000), (201, 88_000)],
        d19_stop: None,
    });
    // Original model accessors remain untouched
    assert_eq!(m.p(), orig_p);
    assert_eq!(m.forecast(), orig_forecast);
    assert_eq!(m.display_p(), Some(0.72));
    assert_eq!(m.display_forecast(), Some(0.64));
    assert_eq!(m.damage_est(200), Some(32_000));

    let p = super::page(&m, &Lists::default(), &View { tab: Tab::Roster, ..view() }, &Flat);
    let rendered = texts(&p);
    assert!(rendered.contains(&"72%"), "headline must use J04 display_p: {rendered:?}");
    assert!(rendered.contains(&"估3.2w"), "non-exact enemy with positive D19 estimate must show 估3.2w: {rendered:?}");
    assert!(!rendered.contains(&"估8.8w"), "exact player must never be overwritten by D19 estimate");
    assert!(!rendered.contains(&"估10.0w"), "self exact player must never show D19 estimate");

    // Stopping D19 clears damage_est immediately while J04 remains active
    m.joint.as_mut().unwrap().d19_stop = Some("boundary".into());
    assert_eq!(m.damage_est(200), None);
    let p2 = super::page(&m, &Lists::default(), &View { tab: Tab::Roster, ..view() }, &Flat);
    assert!(texts(&p2).contains(&"72%"));
    assert!(!texts(&p2).contains(&"估3.2w"));

    // Focus tab opening forecast matches display_forecast (64% / 36%)
    let p_focus = super::page(&m, &Lists::default(), &View { tab: Tab::Numbers, ..view() }, &Flat);
    let focus_txt = texts(&p_focus);
    assert!(focus_txt.contains(&"64.0%"), "focus opening forecast must use J04 display_forecast: {focus_txt:?}");

    // Ended live battle keeps headline consistent with J04 curve while clearing D19 estimate
    m.joint.as_mut().unwrap().d19_stop = None;
    m.ended = true;
    assert_eq!(m.display_p(), Some(0.72));
    assert_eq!(m.damage_est(200), None);
}

#[test]
fn push_group_emits_only_while_animating() {
    let m = Model { battle: Some(fixture()), ..Default::default() };
    let has_group = |p: &Page| p.scene.items.iter().any(|i| matches!(i.kind, Kind::PushGroup { .. }));
    let settled = View { tab: Tab::Roster, open: Some((false, 0)), size: (1060.0, PAGE_H), ..view() };
    assert!(!has_group(&page(&m, &settled)), "settled scene must not emit PushGroup");

    let arriving = View { tab: Tab::Roster, size: (1060.0, PAGE_H), fx: Fx { arrive: 0.05, dir: 1.0, ..Fx::default() }, ..view() };
    assert!(has_group(&page(&m, &arriving)), "arriving page should emit PushGroup");

    let drawer = View { tab: Tab::Roster, open: Some((false, 0)), size: (1060.0, PAGE_H), fx: Fx { roster_open: 0.05, ..Fx::default() }, ..view() };
    assert!(has_group(&page(&m, &drawer)), "opening roster drawer should emit PushGroup");

    let modal = View { tab: Tab::Focus, told: true, size: (1060.0, PAGE_H), fx: Fx { modal: 0.05, ..Fx::default() }, ..view() };
    assert!(has_group(&page(&m, &modal)), "opening modal should emit PushGroup");
}

#[test]
fn help_tab_and_cat_keep_moving_through_page_slide_tail() {
    // M7: view/help.rs slides over PAGE_SLIDE_D (0.24s) while INDICATOR_D is 0.22s.
    let mid_tab = Fx { help_tab: 0.23, help_tab_dir: 1.0, ..Fx::default() };
    let mid_cat = Fx { help_cat: 0.23, help_cat_dir: 1.0, ..Fx::default() };
    assert!(mid_tab.moving(), "help_tab must remain moving at t=0.23s (< PAGE_SLIDE_D)");
    assert!(mid_cat.moving(), "help_cat must remain moving at t=0.23s (< PAGE_SLIDE_D)");
    assert!(!Fx { help_tab: anim::PAGE_SLIDE_D, ..Fx::default() }.moving());
    assert!(!Fx { help_cat: anim::PAGE_SLIDE_D, ..Fx::default() }.moving());

    let has_slide = |p: &Page| p.scene.items.iter().any(|i| matches!(i.kind, Kind::PushGroup { dx, .. } if dx.abs() > 0.01));
    let v_tab = View { tab: Tab::Help, help_tab: HelpTab::Sponsor, size: (1060.0, PAGE_H), fx: mid_tab, ..view() };
    let v_cat = View { tab: Tab::Help, help_tab: HelpTab::Help, help_cat: 1, size: (1060.0, PAGE_H), fx: mid_cat, ..view() };
    assert!(has_slide(&page(&Model::default(), &v_tab)), "help_tab slide is still mid-overshoot at t=0.23s");
    assert!(has_slide(&page(&Model::default(), &v_cat)), "help_cat slide is still mid-overshoot at t=0.23s");
}

#[test]
fn notebook_culled_open_drawer_advances_by_scaled_height() {
    // M10: when an animating open drawer is scrolled above the viewport, draw_rows must advance by extra * open_t.
    let mut notes = radar_core::notes::Notes::default();
    for id in 101..=110u64 {
        let acc = id.to_string();
        notes.add(&acc, &format!("玩家{id}"), "开局就冲", &radar_core::notes::Place::default(), id);
    }
    let opened = (BookSec::Recent, 110u64);
    let d = Lists { notes: Some(&notes), book: Some(&opened), ..Lists::default() };
    let fx = Fx { book_open: 0.04, ..Fx::default() }; // mid-animation (open_t ~ 0.45)

    let full = super::page(&Model::default(), &d, &View { tab: Tab::Notebook, size: (1060.0, 2000.0), fx, ..view() }, &Flat);
    let settled = super::page(&Model::default(), &d, &View { tab: Tab::Notebook, size: (1060.0, 2000.0), ..view() }, &Flat);
    let y_full = full.hits.iter().find(|h| h.1 == Hit::Book(0, 101)).expect("row 101 in full view").0.y;
    let y_settled = settled.hits.iter().find(|h| h.1 == Hit::Book(0, 101)).expect("row 101 in settled view").0.y;
    assert!(y_settled - y_full > 40.0, "setup: animating drawer must be meaningfully shorter than settled ({y_full} vs {y_settled})");

    // Scroll far enough that even the unscaled drawer bottom would lie above vis_top, forcing the culled branch.
    let scroll_y = 400.0;
    let scrolled = super::page(&Model::default(), &d, &View { tab: Tab::Notebook, size: (1060.0, 460.0), pane: down(scroll_y), fx, ..view() }, &Flat);
    assert!(!scrolled.hits.iter().any(|h| h.1 == Hit::Book(0, 110)), "open drawer row 110 should be culled above viewport");
    let y_scrolled = scrolled.hits.iter().find(|h| h.1 == Hit::Book(0, 101)).expect("row 101 visible in scrolled view").0.y;
    assert!(
        ((y_scrolled + scroll_y) - y_full).abs() < 0.5,
        "culled open drawer desynced row 101 y: scrolled+offset={} vs full={}",
        y_scrolled + scroll_y,
        y_full
    );
}

#[test]
fn list_inner_preserves_ship_name_on_narrow_alert_row() {
    // M11: long alert reasons must not consume avail and drop the ship name at 480-540 DIPs.
    let long_reason = "VeryLongPlayerName · Battleship · Enemy hitting well above average";
    for w in [480.0, 540.0] {
        let v = View { size: (w, 720.0), prefs: Prefs { lang: Lang::En, ..Prefs::default() }, ..view() };
        let mut pen = Pen::new(&v, &Flat);
        let avail = (pen.pane.1 - pen.pane.0) - 32.0 - Flat.width("5.2w", Style::face(()), 21.0, 600) - 10.0;
        let kind_w = Flat.width(long_reason, Style::face(()), 16.0, 400);
        assert!(kind_w + 10.0 > avail, "setup: kind ({kind_w}) must exceed avail ({avail}) at w={w}");
        pen.list_raw(0.0, "预警", "近 3 分钟", "alerts", 20.0, &[("Hindenburg", long_reason, vec![("5.2w".into(), THEM)])]);
        let mut boxes: Vec<(String, Rect)> = pen.items.iter().filter_map(|i| match &i.kind {
            Kind::Text { text, x, y, align, size, weight, .. } if *y > 40.0 => {
                let tw = Flat.width(text, Style::face(()), *size, *weight);
                let left = match align { Align::Left => *x, Align::Center => *x - tw / 2.0, Align::Right => *x - tw };
                Some((text.clone(), Rect::new(left, *y, tw, *size * 1.2)))
            }
            _ => None,
        }).collect();
        assert_eq!(boxes.len(), 3, "expected ship name, reason, and figure at w={w}: {boxes:?}");
        assert!(boxes.iter().any(|(t, _)| t == "Hindenburg"), "ship name dropped or needlessly cut at w={w}: {boxes:?}");
        assert!(boxes.iter().any(|(t, _)| t.starts_with("VeryLong") && t.ends_with('…')), "reason should truncate cleanly at w={w}: {boxes:?}");
        boxes.sort_by(|a, b| a.1.x.total_cmp(&b.1.x));
        for pair in boxes.windows(2) {
            assert!(pair[0].1.right() <= pair[1].1.x + 0.5, "overlap at w={w}: {:?} vs {:?}", pair[0], pair[1]);
        }
    }

    // Also check Focus 预警 page end-to-end at narrow widths.
    let mut b = fixture();
    let idx = b.enemies.players.iter().position(|p| p.account_id.is_some()).unwrap();
    let acc_id: i64 = b.enemies.players[idx].account_id.as_deref().unwrap().parse().unwrap();
    b.enemies.players[idx].ship.id = "no-such-ship".into();
    b.enemies.players[idx].ship.name = "Hindenburg".into();
    b.enemies.players[idx].name = "VeryLongPlayerName_12345".into();
    let mut m = Model { battle: Some(b), ..Default::default() };
    play(&mut m);
    m.frame.as_mut().unwrap().alerts = vec![crate::battle::Alert { account: acc_id, ally: false, kind: "burst".into(), value: 52_000.0 }];
    for lang in [Lang::Zh, Lang::En] {
        let v = View { tab: Tab::Focus, size: (480.0, 900.0), prefs: Prefs { lang, zh: false, ..Prefs::default() }, ..view() };
        let p = super::page(&m, &Lists::default(), &v, &Flat);
        let txt = texts(&p);
        assert!(txt.iter().any(|t| t.starts_with("Hinden")), "ship name dropped at 480 ({lang:?}): {txt:?}");
        assert!(txt.iter().any(|t| t.starts_with("VeryLong")), "alert reason missing at 480 ({lang:?}): {txt:?}");
    }
    crate::lang::set(Lang::Zh);
}

#[test]
fn settings_distinguishes_open_source_legacy_edition() {
    let p = super::page(&Model::default(), &Lists::default(), &View { tab: Tab::Settings, size: (840.0, 1500.0), ..view() }, &Flat);
    let external = radar_cli::linked_external();
    let txt = texts(&p);
    assert_eq!(txt.contains(&"开源版（旧模型）"), !external);
    assert_eq!(txt.contains(&"新版胜率模型"), external);
    assert_eq!(p.hits.iter().any(|h| h.1 == Hit::Toggle(Toggle::NewModel)), external);
}

#[test]
fn new_win_model_toggle_switches_win_rate_only_and_keeps_d19_damage_estimate() {
    use crate::battle::PlayerNow;

    let mut b = fixture();
    b.allies.players[0].account_id = Some("100".into());
    b.enemies.players[0].account_id = Some("200".into());
    let mut m = Model { battle: Some(b), ..Default::default() };
    play(&mut m);
    m.frame.as_mut().unwrap().p = Some(0.42);
    m.pre = Some(0.45);
    m.curve = vec![(0.0, 0.45), (180.0, 0.42)];
    m.did = vec![
        PlayerNow { account: 100, damage: 15_000.0, exact: true, ..Default::default() },
        PlayerNow { account: 200, damage: 5_000.0, exact: false, ..Default::default() },
    ];
    m.joint = Some(crate::battle::JointDisplay {
        rev: 1,
        active: true,
        lib_id: "f4d0db7783d763bc".into(),
        p: Some(0.72),
        opening: Some(0.64),
        five: Some(0.70),
        has_credit: true,
        curve: vec![(0, 100, 0.64), (180, 200, 0.72)],
        damage_est: vec![(200, 32_000)],
        d19_stop: None,
    });

    let v_on = View { tab: Tab::Roster, prefs: Prefs { new_win_model: true, ..Prefs::default() }, ..view() };
    let p_on = super::page(&m, &Lists::default(), &v_on, &Flat);
    let t_on = texts(&p_on);
    assert!(t_on.contains(&"72%"), "new model on should show J04 72%: {t_on:?}");
    assert!(t_on.contains(&"估3.2w"), "new model on should show D19 估3.2w: {t_on:?}");
    assert_eq!(side_color(&m, true), 0x11603f);

    let v_off = View { tab: Tab::Roster, prefs: Prefs { new_win_model: false, ..Prefs::default() }, ..view() };
    let p_off = super::page(&m, &Lists::default(), &v_off, &Flat);
    let t_off = texts(&p_off);
    assert!(t_off.contains(&"42%"), "new model off should fall back to legacy 42%: {t_off:?}");
    assert!(!t_off.contains(&"72%"), "new model off must not show J04 72%: {t_off:?}");
    assert!(t_off.contains(&"估3.2w"), "new model off must still keep D19 估3.2w: {t_off:?}");
    assert_eq!(side_color(&m, false), 0xa3282a);
    assert_eq!(m.display_curve_for(false), m.curve);

    let p_focus = super::page(&m, &Lists::default(), &View { tab: Tab::Numbers, ..v_off }, &Flat);
    let focus_off = texts(&p_focus);
    assert!(focus_off.contains(&"45.0%"), "focus opening forecast should fall back to legacy 45.0%: {focus_off:?}");
    assert!(!focus_off.contains(&"64.0%"));

    // Opening (< 2:00) with `own`: big figure is MM lean (-24), while the 胜率 strip/mini/compact pill follows new_win_model
    m.frame.as_mut().unwrap().sec = Some(60.0);
    m.frame.as_mut().unwrap().own = Some(Own { with: 0.45, without: 0.38, target: 1e5, dealt: 0.0, division: false, even: Some(1.5e5), sure: Some(2.0e5), credit: 0.0 });
    for (on, want, drop) in [(true, "64%", "45%"), (false, "45%", "64%")] {
        let v_wide = View { tab: Tab::Roster, prefs: Prefs { new_win_model: on, ..Prefs::default() }, ..view() };
        let p_wide = super::page(&m, &Lists::default(), &v_wide, &Flat);
        let t_wide = texts(&p_wide);
        assert!(t_wide.contains(&"−24") && t_wide.contains(&want) && !t_wide.contains(&drop), "opening wide ({on}): {t_wide:?}");
        let v_compact = View { tab: Tab::Roster, size: (480.0, PAGE_H), prefs: Prefs { new_win_model: on, ..Prefs::default() }, ..view() };
        let p_compact = super::page(&m, &Lists::default(), &v_compact, &Flat);
        let t_compact = texts(&p_compact);
        assert!(t_compact.contains(&"−24") && t_compact.contains(&want) && !t_compact.contains(&drop), "opening compact ({on}): {t_compact:?}");
        let p_mini = super::side::mini(&m, &View { size: MINI, prefs: Prefs { new_win_model: on, ..Prefs::default() }, ..view() }, &Flat);
        let t_mini = texts(&p_mini);
        assert!(t_mini.contains(&"−24") && t_mini.contains(&want) && !t_mini.contains(&drop), "opening mini ({on}): {t_mini:?}");
    }
}
