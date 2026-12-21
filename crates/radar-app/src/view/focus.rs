//! The pages of a battle: 重点 with its swings, and 数据. 阵容 is in roster.rs.
use super::*;

/// 重点, 阵容 or 数据 of `b`.
pub(super) fn battle(pen: &mut Pen, m: &Model, b: &Battle, d: &Lists, v: &View, mut y: f32) -> f32 {
    if let (Tab::Focus, Some(brief)) = (v.tab, m.brief.as_ref().filter(|_| m.past.is_some())) {
        y = history::verdict(pen, brief, b.mode == "clan", d, v, y);
    }
    if m.past.is_none() && !b.waits("stats") {
        // a replay is not the live battle: 重查 would ask the live service
        y = failed(pen, b, y, d.playback.is_none());
    }
    if v.tab == Tab::Focus
        && let Some(bd) = mm_breakdown(m, b)
    {
        y = mm_card(pen, &bd, y);
    }
    if let (Tab::Focus, Some(f)) = (v.tab, m.frame.as_ref().filter(|_| !m.ended && m.past.is_none() && !b.waits("stats"))) {
        y = alerts(pen, f, b, v, y);
    }
    match (v.tab, m.weighed()) {
        (Tab::Roster, _) => return roster::roster(pen, m, b, d.notes, v, y + 12.0),
        (Tab::Numbers, _) | (_, None) if b.waits("stats") => return note(pen, y, "查水表中", true),
        (Tab::Numbers, _) => return numbers(pen, m, b, y + 12.0, v.prefs.new_win_model),
        (Tab::Focus, Some(f)) => {
            // a clan battle has no 保它 (user, 2026-12-17: "cw不显示我方要保的船")
            for (ally, title, hint, color, tip) in [(false, "集火", "沉了它涨多少", US, "kill_first"), (true, "保它", "它沉了掉多少", THEM, "protect")].into_iter().filter(|l| !l.0 || b.mode != "clan") {
                let row = |w: &ShipWeight| {
                    let p = b.player(w.account);
                    (p.map_or("?", |p| p.ship_name(v.prefs.zh)), p.map_or("", |p| kind_zh(&p.ship.kind)), vec![(pp(w.dp, 1), color)])
                };
                // user, 2026-12-12: "预警多显示,要保那个少显示点也可以,不怎么重要": one ally to keep, two enemies to sink
                let rows: Vec<_> = top2(&f.ship_weights, ally).into_iter().take(if ally { 1 } else { 2 }).map(row).collect();
                y = pen.list(y, title, hint, tip, 20.0, &rows);
            }
            y = turns(pen, m, b, y);
        }
        // a battle that is over is told by its swings first, then by what the review makes of it (user, 2026-12-13:
        // "这里就不显示小心了，就显示超常发挥的人和战犯以及他们的数据")
        _ if m.ended || m.past.is_some() => {
            y = turns(pen, m, b, y);
            if let Some(r) = &m.review {
                y = review::review(pen, r, b, y);
            }
        }
        _ => {
            y = turns(pen, m, b, y);
            let (threats, soft) = threats_and_soft(b);
            for (title, players, tip) in [("硬茬", threats, "careful"), ("突破口", soft, "easy")] {
                let rows: Vec<_> = players.iter().map(|p| (p.ship_name(v.prefs.zh), kind_zh(&p.ship.kind), vec![(p.key_figure(), INK)])).collect();
                y = pen.list(y, title, "", tip, 20.0, &rows);
            }
        }
    }
    y
}

/// How many players' stats could not be read, and 重试 once nobody is being looked up any more.
fn failed(pen: &mut Pen, b: &Battle, mut y: f32, retry: bool) -> f32 {
    let failed: Vec<_> = b.everyone().filter(|p| p.status == "unavailable").collect();
    if failed.is_empty() {
        return y;
    }
    y += 12.0;
    let (text, line) = (format!("{} 人水表没查到", failed.len()), y + base(24.0, 16.0));
    let after = pen.pane.0 + pen.width(&text, (16.0, 400, MUTE)) + 12.0;
    pen.text(&text, pen.pane.0, line, Align::Left, (16.0, 400, MUTE));
    if failed.iter().any(|p| p.waits("stats")) {
        pen.spin(after, line);
    } else if retry {
        let w = pen.width("重查", (16.0, 600, INK));
        pen.styled("重查", after, line, Align::Left, (16.0, 600, INK), TextStyle { underline: true, ..Default::default() });
        pen.hit(Rect::new(after, y, w, 24.0), Hit::Retry);
    }
    y + 24.0
}

/// 预警: who stands out against his own level right now, five at most, above everything else on the page. A clan
fn alerts(pen: &mut Pen, f: &Live, b: &Battle, v: &View, y: f32) -> f32 {
    let row = |a: &Alert| {
        let (p, (why, figure)) = (b.player(a.account)?, f.says(a)?);
        let why_text = format!("{}{why}", if a.ally { "我方" } else { "敌方" });
        let reason = format!("{} · {} · {}", p.short_name(), crate::lang::t(kind_zh(&p.ship.kind)), crate::lang::t(&why_text));
        Some((p.ship_name(v.prefs.zh), reason, vec![(figure, if a.ally { US } else { THEM })]))
    };
    let (span, tip) = if b.mode == "clan" { ("近 30 秒", "clan_alerts") } else { ("近 3 分钟", "alerts") };
    let rows: Vec<_> = f.alerts.iter().filter_map(row).take(5).collect();
    if !rows.is_empty() {
        return pen.list_raw(y, "预警", span, tip, 20.0, &rows);
    }
    // user, 2026-12-12: "加一行暂无": the heading stays while nobody stands out, so that it is seen to be watched
    let y = pen.list(y, "预警", span, tip, 20.0, &[("", "", Vec::new())]);
    pen.text("平静", pen.pane.0 + 16.0, y - 36.0 + base(24.0, 16.0), Align::Left, (16.0, 400, MUTE));
    y
}

/// What a swing is put down to, in words.
pub(super) fn cause(c: &Cause, b: &Battle, zh: bool) -> String {
    let who = || format!("{} {}", if c.ally == Some(true) { "我方" } else { "敌方" }, c.account.and_then(|a| b.player(a)).map_or("?", |p| p.ship_name(zh)));
    let (before, after) = c.hp.unwrap_or((0.0, 0.0));
    let share = |v: f64| format!("{:.0}%", v * 100.0);
    match c.kind.as_str() {
        "sink" if c.seen == Some(false) && before >= 0.99 => format!("{} 沉了(没点亮过)", who()),
        "sink" if before >= 0.6 => format!("{} 被秒({}血)", who(), share(before)),
        "sink" => format!("{} 沉了", who()),
        "m5" => "5分钟模型校准".into(),
        // user, 2026-12-17: "切换模型会显示原因未知", "军备竞赛抢占buff也会显示原因未知"
        "start" => "2分钟切换实时模型".into(),
        "pick" if c.ally == Some(true) => "我方抢到增益".into(),
        "pick" => "敌方抢到增益".into(),
        "health" if c.seen == Some(false) => format!("{} 血量 {:.0}%→{:.0}%(刚点亮)", who(), before * 100.0, after * 100.0),
        "health" => format!("{} 血量 {:.0}%→{:.0}%", who(), before * 100.0, after * 100.0),
        "zone" => {
            let letter = (b'A' + c.zone.unwrap_or(0).min(25) as u8) as char;
            format!("{letter}点{}", match c.owner.as_deref() {
                Some("ally") => "被我方占领",
                Some("enemy") => "被敌方占领",
                _ => "变成中立",
            })
        }
        // the owner stays, the capturer changed (20261218_194019 at 10:32 was 原因不明)
        "capture" => {
            let letter = (b'A' + c.zone.unwrap_or(0).min(25) as u8) as char;
            format!("{letter}点{}", match c.ally {
                Some(true) => "我方开始占",
                Some(false) => "敌方开始占",
                None => "没人占了",
            })
        }
        _ => "原因不明".into(),
    }
}

/// How far a swing moved the chance, as its two ends are shown rounded: "+9", "−32". The replay's chips subtracted
/// first and could say one point other than 重点 for the same swing.
pub(super) fn moved(s: &Swing) -> String {
    let (from, to) = ((s.p0 * 100.0).round(), (s.p1 * 100.0).round());
    format!("{}{:.0}", if to > from { "+" } else { "−" }, (to - from).abs())
}

/// 转折: where the win chance swung and why, under `y`. Returns the bottom; `y` itself when there is none.
fn turns(pen: &mut Pen, m: &Model, b: &Battle, y: f32) -> f32 {
    let (shown, more) = told(&m.swings, TOLD);
    if shown.is_empty() {
        return y;
    }
    let rows: Vec<_> = shown.iter().map(|s| {
        let (from, to) = ((s.p0 * 100.0).round(), (s.p1 * 100.0).round());
        // the largest cause; a row has no room for the second
        let why = s.causes.first().map_or("原因不明".into(), |c| cause(c, b, pen.zh)) + if s.causes.len() > 1 { " 等" } else { "" };
        // a side about to win on points: that, not the last ships, is what the chance goes by
        let close = |i: usize| s.score.get(i).copied().flatten().filter(|v| *v >= 900.0);
        let beside = match (to > from, close(0), close(1)) {
            (true, Some(ours), _) => format!("我方已{ours:.0}分"),
            (false, _, Some(theirs)) => format!("敌方已{theirs:.0}分"),
            _ => format!("{from:.0}→{to:.0}%"),
        };
        (why, format!("{}　{beside}", mmss(s.to)), vec![(moved(s), if to > from { US } else { THEM })])
    }).collect();
    let note = if more > 0 { format!("另有 {more} 处小波动") } else { "10秒内变8个点以上".into() };
    pen.list(y, "拐点", &note, "swings", 17.0, &rows)
}

/// The track under each name of 数据, half of it each side's.
const TRACK: f32 = 96.0;

/// How far we are ahead, −1 (they lead by `full` or more) to 1; none when a side has no figure.
pub(super) fn ahead(ours: Option<f64>, theirs: Option<f64>, full: f64) -> Option<f64> {
    Some(((ours? - theirs?) / full).clamp(-1.0, 1.0))
}

/// 数据: the two sides in numbers, and what each zone is worth while the battle runs.
fn numbers(pen: &mut Pen, m: &Model, b: &Battle, top: f32, use_j04: bool) -> f32 {
    let (a, e) = (&b.allies, &b.enemies);
    let share = |p: Option<f64>| (pct(p.map(|p| p * 100.0), 1), pct(p.map(|p| 100.0 - p * 100.0), 1));
    let ratio = |t: &Team| t.avg_damage_ratio.map_or("–".into(), |r| format!("{r:.2}"));
    let bots = |t: &Team| t.players.iter().filter(|p| p.is_bot()).count() as f64;
    // the gap against the larger of the two, full at half of it
    let rel = |o: Option<f64>, t: Option<f64>| {
        let most = o?.max(t?);
        ahead(Some(o? / most), Some(t? / most), 0.5).filter(|_| most > 0.0)
    };
    let mut rows: Vec<(String, (String, String), &str, Option<f64>)> = Vec::new();
    if let Some(r) = m.weighed().and_then(|f| f.risk.as_ref()) {
        // fewer is better
        rows.push(("2分钟连沉风险".into(), (pct(Some(r.ours * 100.0), 0), pct(Some(r.theirs * 100.0), 0)), "n_risk", ahead(Some(r.theirs * 100.0), Some(r.ours * 100.0), 20.0)));
    }
    if b.mode != "clan" {
        let fc = m.display_forecast_for(use_j04);
        let p = fc.map(|p| p * 100.0);
        rows.push((side::FORECAST.into(), share(fc), "n_forecast", ahead(p, p.map(|p| 100.0 - p), 20.0)));
    }
    // a battle from the history has no frame: its line in /recent has the same number (user, 2026-12-15: "加")
    let without = m.frame.as_ref().and_then(|f| f.own.as_ref()).map(|o| o.without).or_else(|| m.brief.as_ref().filter(|_| m.past.is_some())?.wo);
    if let Some(w) = without {
        // the same ±% as the big figure: one side's gain is the other's loss; ±20 % is as full as 60 : 40
        rows.push(("分房优劣".into(), (lean(Some(w)), lean(Some(1.0 - w))), "n_without", ahead(Some(w * 100.0), Some(100.0 - w * 100.0), 20.0)));
    }
    rows.push(("队伍均分".into(), (int(a.avg_score), int(e.avg_score)), "n_score", rel(a.avg_score, e.avg_score)));
    // two teams' averages are rarely more than a few points apart
    rows.push(("平均胜率".into(), (pct(a.avg_win_rate, 1), pct(e.avg_win_rate, 1)), "n_winrate", ahead(a.avg_win_rate, e.avg_win_rate, 5.0)));
    rows.push(("同船场均比".into(), (ratio(a), ratio(e)), "n_ratio", rel(a.avg_damage_ratio, e.avg_damage_ratio)));
    rows.extend(classes(b).into_iter().map(|(kind, ours, theirs)| (format!("{kind}均分"), (int(ours), int(theirs)), "n_class", rel(ours, theirs))));
    if bots(a) + bots(e) > 0.0 {
        rows.push(("脚本".into(), (bots(a).to_string(), bots(e).to_string()), "n_afk", ahead(Some(bots(e)), Some(bots(a)), 3.0)));
    }
    let (left, right) = (pen.pane.0 + 10.0, pen.pane.1 - 10.0);
    let middle = (right - left - 120.0) / 4.0; // of the columns beside the 120 wide one
    let head = 22.0;
    let mut y = top + 20.0 + head + 36.0 * rows.len() as f32;
    pen.fill(pen.pane.0, top, pen.pane.1 - pen.pane.0, y - top, 8.0, WHITE);
    let said = top + 10.0 + head / 2.0 - 9.75 + base(19.5, 13.0);
    pen.text("我方", left + middle, said, Align::Center, (13.0, 400, MUTE));
    pen.text("敌方", right - middle, said, Align::Center, (13.0, 400, MUTE));
    for (i, (name, (ours, theirs), tip, lead)) in rows.iter().enumerate() {
        let row = top + 10.0 + head + 36.0 * i as f32;
        let c = row + 18.0 + if i > 0 { pen.hair / 2.0 } else { 0.0 };
        if i > 0 {
            pen.hairline(left, row, right - left);
        }
        pen.tip(Rect::new(left, row, right - left, 36.0), tip);
        // C1 (user, 2026-12-17): the side ahead in its colour, the other grey, and a bar out of the middle towards it
        let lead = lead.filter(|l| *l != 0.0);
        let ink = |ahead: bool| match lead {
            None => (17.0, 600, INK),
            Some(l) if (l > 0.0) == ahead => (17.0, 600, if ahead { US } else { THEM }),
            _ => (17.0, 400, DEAD),
        };
        let figure = c - 12.75 + base(25.5, 17.0);
        pen.text(ours, left + middle, figure, Align::Center, ink(true));
        pen.text(theirs, right - middle, figure, Align::Center, ink(false));
        let mid = (left + right) / 2.0;
        pen.text(name, mid, c - 4.0 - 11.25 + base(22.5, 15.0), Align::Center, (15.0, 400, MUTE));
        pen.fill(mid - TRACK / 2.0, c + 9.0, TRACK, 3.0, 1.5, LINE);
        pen.fill(mid - 0.5, c + 7.0, 1.0, 7.0, 0.0, DEAD);
        if let Some(l) = lead {
            let w = (l.abs() as f32 * TRACK / 2.0).max(3.0);
            pen.fill(if l > 0.0 { mid - w } else { mid }, c + 9.0, w, 3.0, 1.5, if l > 0.0 { US } else { THEM });
        }
    }
    if let Some(f) = m.weighed().filter(|f| !f.zone_weights.is_empty()) {
        let row = |z: &ZoneWeight| {
            let owner = match z.owner.as_str() {
                "ally" => "我方",
                "enemy" => "敌方",
                _ => "中立",
            };
            let figure = |d: Option<f64>, word, color| Some((format!("{word} {}", pp(d?, 1)), color));
            let figures = [figure(z.if_ours, "占", US), figure(z.if_theirs, "丢", THEM)];
            ("ABCDEFGH".get(z.zone..=z.zone).unwrap_or("?"), owner, figures.into_iter().flatten().collect())
        };
        y = pen.list(y, "占点", "易手后胜率变化", "zones", 20.0, &f.zone_weights.iter().map(row).collect::<Vec<_>>());
    }
    y
}

/// One row of the opening matchmaking breakdown card on 重点.
pub(super) struct MmRow {
    pub label: &'static str,
    pub detail: String,
    pub right: String,
    pub side: Side,
}

/// Opening matchmaking breakdown (方案 C): explains why `without` leans when |分房| >= 20, excluding the user's own
/// division, for the first 2 minutes of a random/ranked battle.
pub(super) struct MmBreakdown {
    pub word: &'static str,
    pub score: String,
    pub side: Side,
    pub wo_pct: String,
    pub wi_pct: String,
    pub division: bool,
    pub delta: String,
    pub rows: Vec<MmRow>,
}

fn signed_int(v: f64) -> String {
    let r = v.round();
    if r == 0.0 { "0".into() } else { format!("{}{}", if r < 0.0 { "−" } else { "+" }, r.abs()) }
}

/// Pure data builder for the opening matchmaking breakdown card; `None` after 2:00, in clan battles, or when |分房| < 20.
pub(super) fn mm_breakdown(m: &Model, b: &Battle) -> Option<MmBreakdown> {
    if m.ended || m.past.is_some() || b.mode == "clan" || b.waits("stats") {
        return None;
    }
    let f = m.frame.as_ref()?;
    if f.sec.is_some_and(|s| s >= 120.0) || f.pulls.is_empty() {
        return None;
    }
    let o = f.own.as_ref()?;
    if ((o.without - 0.5) * 200.0).round().abs() < 20.0 {
        return None;
    }
    let (score, lean_side) = side::lean_score(o.without);
    let word = side::lean_word(o.without);

    let parse_id = |p: &Player| p.account_id.as_deref()?.parse::<i64>().ok();
    let me = b.allies.players.iter().find(|p| p.is_self).and_then(parse_id);
    let mut my_group: std::collections::HashSet<i64> = std::collections::HashSet::new();
    if let Some(me_id) = me {
        if let Some(div) = f.divisions.iter().find(|d| d.ally && d.accounts.contains(&me_id)) {
            my_group.extend(div.accounts.iter().copied());
        } else {
            my_group.insert(me_id);
        }
    }

    let mut rows = Vec::new();

    // 1. 车队对位 (excluding my_group)
    {
        use radar_core::live::divisions::{Division, Kind};
        let ally_divs: Vec<&Division> = f.divisions.iter().filter(|d| d.ally && !d.accounts.iter().any(|a| my_group.contains(a))).collect();
        let enemy_divs: Vec<&Division> = f.divisions.iter().filter(|d| !d.ally).collect();
        let ally_sum: f64 = ally_divs.iter().map(|d| d.points).sum();
        let enemy_sum: f64 = enemy_divs.iter().map(|d| d.points).sum();
        let net = ally_sum - enemy_sum;
        let has_notable = ally_divs.iter().chain(&enemy_divs).any(|d| matches!(d.kind, Kind::Boss | Kind::Toy));
        if net.abs() >= 6.0 || has_notable {
            let desc = |divs: &[&Division], empty: &str| -> String {
                let Some(top) = divs.iter().max_by(|a, b| a.points.abs().total_cmp(&b.points.abs())) else {
                    return crate::lang::t(empty).into_owned();
                };
                let kind_name = match top.kind {
                    Kind::Boss => "大佬车",
                    Kind::Plain => "普通车",
                    Kind::Toy => "玩具车",
                };
                crate::lang::fmt("{}人{}", &[&top.accounts.len().to_string(), crate::lang::t(kind_name).as_ref()])
            };
            let detail = if ally_divs.is_empty() && !enemy_divs.is_empty() {
                crate::lang::fmt("敌方 {}（分量 {}）", &[&desc(&enemy_divs, "无车队"), &signed_int(enemy_sum)])
            } else if !ally_divs.is_empty() && enemy_divs.is_empty() {
                crate::lang::fmt("我方路人 {}（分量 {}）", &[&desc(&ally_divs, "无路人车队"), &signed_int(ally_sum)])
            } else {
                crate::lang::fmt("我方 {} vs 敌方 {}", &[&desc(&ally_divs, "无路人车队"), &desc(&enemy_divs, "无车队")])
            };
            let net_r = net.round();
            rows.push(MmRow {
                label: "车队对位",
                detail,
                right: crate::lang::fmt("分量 {}", &[&signed_int(net)]),
                side: if net_r > 0.0 { Side::Ally } else if net_r < 0.0 { Side::Enemy } else { Side::Even },
            });
        }
    }

    // 2. 关键舰种 (by pull sum excluding my_group; display class avg score)
    {
        let pull_of = |a: i64| f.pulls.iter().find(|x| x.account == a).map(|x| x.points).unwrap_or(0.0);
        let class_stats = |players: &[Player], kind_key: &str, exclude: bool| -> (f64, Option<f64>) {
            let mut psum = 0.0;
            let mut scores = Vec::new();
            for p in players {
                if p.ship.kind != kind_key {
                    continue;
                }
                let id = parse_id(p);
                if exclude && id.is_some_and(|a| my_group.contains(&a)) {
                    continue;
                }
                if let Some(a) = id {
                    psum += pull_of(a);
                }
                if !p.is_bot()
                    && let Some(s) = p.score
                {
                    scores.push(s);
                }
            }
            let avg = (!scores.is_empty()).then(|| scores.iter().sum::<f64>() / scores.len() as f64);
            (psum, avg)
        };
        let mut classes_diff: Vec<(&'static str, f64, Option<f64>, Option<f64>)> = ["AirCarrier", "Battleship", "Cruiser", "Destroyer", "Submarine"]
            .iter()
            .filter_map(|k| {
                let (ap, aa) = class_stats(&b.allies.players, k, true);
                let (ep, ea) = class_stats(&b.enemies.players, k, false);
                let diff = ap - ep;
                (diff.abs() >= 4.0).then_some((kind_zh(k), diff, aa, ea))
            })
            .collect();
        classes_diff.sort_by(|a, b| b.1.abs().total_cmp(&a.1.abs()));
        let picked = classes_diff
            .iter()
            .find(|(_, d, _, _)| (*d > 0.0 && lean_side == Side::Ally) || (*d < 0.0 && lean_side == Side::Enemy))
            .or_else(|| classes_diff.iter().find(|(_, d, _, _)| d.abs() >= 6.0));
        if let Some((kind_name, diff, aa, ea)) = picked {
            let k_tr = crate::lang::t(kind_name);
            let (detail, right) = match (aa, ea) {
                (Some(a), Some(e)) if (*a - *e) * *diff > 0.0 && (*a - *e).round() != 0.0 => (
                    crate::lang::fmt("我方{}均分 {} vs 敌方 {}", &[k_tr.as_ref(), &int(Some(*a)), &int(Some(*e))]),
                    crate::lang::fmt("均分 {}", &[&signed_int(a - e)]),
                ),
                _ => (
                    crate::lang::fmt("{}路人模型分量差较大", &[k_tr.as_ref()]),
                    crate::lang::fmt("分量 {}", &[&signed_int(*diff)]),
                ),
            };
            rows.push(MmRow {
                label: "关键舰种",
                detail,
                right,
                side: if *diff >= 0.0 { Side::Ally } else { Side::Enemy },
            });
        }
    }

    // 3. 路人成色 (weak / boss / bot counts excluding my_group)
    {
        let counts = |players: &[Player], exclude: bool| -> (usize, usize, usize) {
            let (mut weak, mut boss, mut bot) = (0, 0, 0);
            for p in players {
                if exclude && parse_id(p).is_some_and(|a| my_group.contains(&a)) {
                    continue;
                }
                if p.flags.afk_bot {
                    bot += 1;
                } else if roster::is_weak(m, p) {
                    weak += 1;
                }
                if roster::is_boss(m, p) {
                    boss += 1;
                }
            }
            (weak, boss, bot)
        };
        let (aw, ab, abot) = counts(&b.allies.players, true);
        let (ew, eb, ebot) = counts(&b.enemies.players, false);
        let net_q = (ab as i32 - eb as i32) - ((aw + abot) as i32 - (ew + ebot) as i32);
        if net_q != 0 && (aw + ew + ab + eb + abot + ebot) > 0 {
            let fmt_side = |w: usize, bs: usize, bt: usize| {
                if bt > 0 {
                    crate::lang::fmt("{}短板·{}大佬·{}脚本", &[&w.to_string(), &bs.to_string(), &bt.to_string()])
                } else {
                    crate::lang::fmt("{}短板·{}大佬", &[&w.to_string(), &bs.to_string()])
                }
            };
            let right = match net_q {
                q if q >= 2 => "明显占优",
                1 => "占优",
                -1 => "偏弱",
                _ => "明显被压",
            };
            rows.push(MmRow {
                label: "路人成色",
                detail: crate::lang::fmt("我方 {} vs 敌方 {}", &[&fmt_side(aw, ab, abot), &fmt_side(ew, eb, ebot)]),
                right: crate::lang::t(right).into_owned(),
                side: if net_q > 0 { Side::Ally } else { Side::Enemy },
            });
        }
    }

    if rows.is_empty() {
        rows.push(MmRow {
            label: "说明",
            detail: crate::lang::t("路人纸面接近，差距主要来自舰船强弱或隐性特征").into_owned(),
            right: String::new(),
            side: Side::Even,
        });
    }

    let delta = (o.with - o.without) * 100.0;
    let delta_str = format!("{}{:.1}", if delta < 0.0 { "−" } else { "+" }, delta.abs());
    Some(MmBreakdown {
        word,
        score,
        side: lean_side,
        wo_pct: format!("{:.0}", o.without * 100.0),
        wi_pct: format!("{:.0}", o.with * 100.0),
        division: o.division,
        delta: delta_str,
        rows,
    })
}

/// Renders the opening matchmaking breakdown card at the top of 重点.
fn mm_card(pen: &mut Pen, bd: &MmBreakdown, y: f32) -> f32 {
    let top = y + 12.0;
    let (left, right) = pen.pane;
    let card_w = right - left;
    let card = pen.card(top);

    let (accent, chip_bg, chip_ink) = match bd.side {
        Side::Ally => (US, Color::hex(0xe5f5ec, 1.0), US),
        Side::Enemy => (THEM, Color::hex(0xfde8e8, 1.0), THEM),
        Side::Even => (MUTE, Color::hex(0xe8ebee, 1.0), EVEN),
    };

    let x = left + 16.0;
    let rx = right - 14.0;
    let title_ink = (16.0, 700, INK);
    let chip_txt = crate::lang::fmt("{} · 分房 {}", &[crate::lang::t(bd.word).as_ref(), &bd.score]);
    let chip_style = (12.0, 700, chip_ink);
    let chip_w = pen.wide(&chip_txt, chip_style) + 14.0;
    let who = if bd.division { "车队" } else { "本人" };
    let sum_txt = crate::lang::fmt("路人 {}% → 含你 {}%（{} {}）", &[&bd.wo_pct, &bd.wi_pct, crate::lang::t(who).as_ref(), &bd.delta]);
    let sum_ink = (13.0, 500, MUTE);

    let title_w = pen.width("开局分房拆解", title_ink);
    let header_left_end = x + title_w + 8.0 + chip_w;
    let sum_w = pen.wide(&sum_txt, sum_ink);
    let two_line_head = header_left_end + 12.0 + sum_w > rx;

    let head_y = top + 12.0;
    pen.text("开局分房拆解", x, head_y + base(22.0, 16.0), Align::Left, title_ink);
    let cx = x + title_w + 8.0;
    pen.fill(cx, head_y + 1.0, chip_w, 20.0, 4.0, chip_bg);
    pen.put(&chip_txt, cx + 7.0, head_y + 1.0 + base(20.0, 12.0), Align::Left, chip_style);

    let mut cy = head_y + 22.0;
    if two_line_head {
        cy += 4.0;
        pen.cut(&sum_txt, x, cy + base(18.0, 13.0), rx - x, Align::Left, sum_ink);
        cy += 18.0;
    } else {
        pen.put(&sum_txt, rx, head_y + base(22.0, 13.0), Align::Right, sum_ink);
    }

    cy += 8.0;
    pen.hairline(left + 12.0, cy, card_w - 24.0);
    cy += 6.0;

    let lbl_ink = (13.5, 600, MUTE);
    let val_ink = (13.5, 400, INK);
    let max_lbl = bd.rows.iter().map(|r| pen.width(r.label, lbl_ink)).fold(60.0, f32::max);
    let lbl_w = (max_lbl + 12.0).min(115.0);

    for r in &bd.rows {
        let baseline = cy + base(24.0, 13.5);
        pen.ell(r.label, x, baseline, lbl_w - 6.0, Align::Left, lbl_ink);
        let right_color = match r.side {
            Side::Ally => US,
            Side::Enemy => THEM,
            Side::Even => MUTE,
        };
        let r_ink = (13.5, 700, right_color);
        let rw = if r.right.is_empty() { 0.0 } else { pen.wide(&r.right, r_ink) + 10.0 };
        if !r.right.is_empty() {
            pen.put(&r.right, rx, baseline, Align::Right, r_ink);
        }
        let detail_x = x + lbl_w;
        let detail_room = (rx - rw - detail_x).max(0.0);
        pen.cut(&r.detail, detail_x, baseline, detail_room, Align::Left, val_ink);
        cy += 24.0;
    }

    let bottom = cy + 10.0;
    pen.grow(card, bottom - top);
    pen.item(Kind::Border { rect: Rect::new(left, top, card_w, bottom - top), radius: 8.0, color: LINE, width: 1.0 });
    pen.next();
    pen.fill(left, top, 4.0, bottom - top, 2.0, accent);
    pen.tip(Rect::new(left, top, card_w, bottom - top), "mm_breakdown");
    bottom
}
