//! What a ranked battle's roster shows beside the random-battle numbers (test build `ranked-preview`, 2026-12-16): the
//! account's solo random battles and ranked battles, this ship's solo and ranked numbers blended, and the leagues of
//! past seasons. Asked for in ranked battles only, once everyone has been looked up. The ranked numbers are put on the
//! the roster shows and colours those, and the models read them in place of the random ones (`for_models`).
//!
//! Sources (checked 2026-12-16 on one asia account): vortex `/{id}/` has `pvp_solo` and `rank_solo` with battles, wins,
//! damage and base experience (`original_exp`); `/{id}/ships/pvp_solo/` and `/{id}/ships/rank_solo/` the same per ship.
//! Vortex has nothing per season: WG `seasons/accountinfo` has, but its `xp` is vortex's `premium_exp` (with the premium
//! bonus), so seasons give battles, wins and damage only.
use super::Clients;
use crate::api::vortex_base;
use crate::expected::ExpectedMap;
use crate::game::Region;
use serde::Serialize;
use serde_json::Value;
use std::collections::{BTreeMap, HashMap};

/// How many of this ship's solo battles count beside its ranked ones (the 20 battles an account is padded with,
pub const BLEND_SOLO: f64 = 20.0;
/// Leagues of the seasons that began in the last two years make the league cell.
const LEAGUE_YEARS: i64 = 2;
/// Seasons listed in the tip, newest first.
const SEASONS_SHOWN: usize = 6;

/// Battles, wins, damage and base experience of one mode.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Line {
    pub battles: u64,
    pub wins: u64,
    pub damage: u64,
    pub xp: u64,
}

impl Line {
    fn of(v: &Value) -> Self {
        let n = |a: &str, b: &str| v[a].as_u64().or_else(|| v[b].as_u64()).unwrap_or(0);
        let l = Line { battles: n("battles_count", "battles"), wins: n("wins", "wins"), damage: n("damage_dealt", "damage_dealt"), xp: n("original_exp", "original_exp") };
        if l.wins > l.battles { Line::default() } else { l }
    }
}

/// This ship's ranked numbers, padded with its solo ones while they are few.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct Blend {
    pub win_rate: f64,
    pub damage: f64,
    pub xp: f64,
    pub rank_battles: u64,
    /// The solo battles that went in (at most `BLEND_SOLO`'s worth).
    pub solo_battles: u64,
}

/// (n × ranked + w × solo) / (n + w), w = min(20, solo battles), per battle; None with no battles at all.
pub fn blend(rank: Line, solo: Line) -> Option<Blend> {
    let (n, w) = (rank.battles as f64, BLEND_SOLO.min(solo.battles as f64));
    if n + w == 0.0 {
        return None;
    }
    let per = |l: Line, x: u64| if l.battles == 0 { 0.0 } else { x as f64 / l.battles as f64 };
    let mix = |r: f64, s: f64| (n * r + w * s) / (n + w);
    Some(Blend {
        win_rate: 100.0 * mix(per(rank, rank.wins), per(solo, solo.wins)),
        damage: mix(per(rank, rank.damage), per(solo, solo.damage)),
        xp: mix(per(rank, rank.xp), per(solo, solo.xp)),
        rank_battles: rank.battles,
        solo_battles: w as u64,
    })
}

/// One season: the best league played in (1 gold, 2 silver, 3 bronze), the best rank reached there, and the battles.
#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Season {
    pub id: u64,
    pub name: String,
    /// Highest ship tier of that league, when the season list has it.
    pub tier: Option<u64>,
    pub league: Option<u8>,
    pub best_rank: Option<u64>,
    pub battles: u64,
    pub wins: u64,
    pub damage: u64,
}

/// The best league of the last two years and what was played in it there.
#[derive(Debug, Clone, Copy, PartialEq, Serialize)]
pub struct League {
    pub league: u8,
    pub battles: u64,
    pub wins: u64,
}

#[derive(Debug, Clone, Default, PartialEq, Serialize)]
pub struct Ranked {
    /// Random battles alone.
    pub solo: Line,
    /// Ranked battles, every season.
    pub rank: Line,
    pub ship: Option<Blend>,
    pub league: Option<League>,
    pub seasons: Vec<Season>,
    /// This ship's ranked battles alone.
    pub ship_rank: Line,
    /// The account's PR over its ranked battles (random battles' expected values, unpadded) and the battles it counts.
    pub rank_pr: Option<f64>,
    pub rank_pr_battles: f64,
    /// The ranked numbers on the random battles' scale, mixed with the random ones (`attach`).
    pub eq: Option<Equiv>,
    /// Raw per-ship ranked combat stats kept in memory so a late `ExpectedMap` update can rescore without re-fetching.
    #[serde(skip)]
    pub rank_ships: std::sync::Arc<HashMap<String, super::Combat>>,
}

impl Ranked {
    /// Recomputes `rank_pr` and `rank_pr_battles` against `expected` and clears `eq` for the next `attach()`.
    pub fn rescore(&mut self, expected: &ExpectedMap) {
        let rank_pr_battles = crate::rating::counted(&self.rank_ships, expected);
        let rank_pr = crate::rating::overall_ratios(&self.rank_ships, expected).map(crate::rating::pr).filter(|_| rank_pr_battles > 0.0);
        self.rank_pr_battles = rank_pr_battles;
        self.rank_pr = rank_pr;
        self.eq = None;
    }
}

/// Ranked numbers on the random battles' scale (`to_random`), each (n × converted ranked + 20 × random) / (n + 20) with
/// n its ranked battles: what the roster shows and colours in a ranked battle, and what the models read there.
#[derive(Debug, Clone, Copy, Default, PartialEq, Serialize)]
pub struct Equiv {
    /// Account, percent; the random side is the solo win rate.
    pub win_rate: Option<f64>,
    pub pr: Option<f64>,
    /// The roster's score with the ranked PR in.
    pub score: Option<f64>,
    /// This ship, percent; the random side is its shrunk win rate (the one the score and the models use).
    pub ship_win_rate: Option<f64>,
    /// Base experience a battle; the random side is solo.
    pub xp: Option<f64>,
}

#[derive(Debug, Clone, Copy)]
pub enum Scale {
    Pr,
    WinRate,
    Xp,
}

#[derive(serde::Deserialize)]
struct Curves {
    pr: Vec<[f64; 2]>,
    wr: Vec<[f64; 2]>,
    xp: Vec<[f64; 2]>,
}

fn curves() -> &'static Curves {
    static CURVES: std::sync::OnceLock<Curves> = std::sync::OnceLock::new();
    CURVES.get_or_init(|| serde_json::from_str(include_str!("../../resources/ranked_link.json")).expect("resources/ranked_link.json"))
}

/// Straight lines between the knots; past either end the slope of the three outermost knots goes on.
fn along(k: &[[f64; 2]], x: f64) -> f64 {
    let slope = |a: [f64; 2], b: [f64; 2]| if b[0] > a[0] { (b[1] - a[1]) / (b[0] - a[0]) } else { 1.0 };
    let n = k.len();
    if x <= k[0][0] {
        return k[0][1] + (x - k[0][0]) * slope(k[0], k[2.min(n - 1)]);
    }
    if x >= k[n - 1][0] {
        return k[n - 1][1] + (x - k[n - 1][0]) * slope(k[n.saturating_sub(3)], k[n - 1]);
    }
    let i = k.iter().position(|p| p[0] >= x).unwrap_or(n - 1);
    k[i - 1][1] + (x - k[i - 1][0]) * slope(k[i - 1], k[i])
}

/// A ranked number on the random battles' scale: the random value as many accounts are below as are below this in ranked.
pub fn to_random(scale: Scale, x: f64) -> f64 {
    let c = curves();
    // the straight line past the lowest knot would go below zero, which none of the three can be
    along(match scale { Scale::Pr => &c.pr, Scale::WinRate => &c.wr, Scale::Xp => &c.xp }, x).max(0.0)
}

/// (n × ranked + 20 × random) / (n + 20); the ranked one alone without a random one, nothing without ranked battles.
fn mix(n: f64, ranked: f64, random: Option<f64>) -> Option<f64> {
    mix_weighed(n, ranked, random, BLEND_SOLO)
}

/// `mix` with the random side weighed `w`: the solo numbers are unpadded, so they count as at most their battles.
fn mix_weighed(n: f64, ranked: f64, random: Option<f64>, w: f64) -> Option<f64> {
    (n > 0.0).then(|| random.map_or(ranked, |r| (n * ranked + w * r) / (n + w)))
}

/// `Ranked::eq` from the ranked numbers and the player's random ones.
pub fn equate(r: &Ranked, overall_pr: Option<f64>, score: Option<f64>, ship_wr_adj: Option<f64>) -> Equiv {
    let rate = |l: Line| (l.battles > 0).then(|| 100.0 * l.wins as f64 / l.battles as f64);
    let per = |l: Line, x: u64| (l.battles > 0).then(|| x as f64 / l.battles as f64);
    let n = r.rank.battles as f64;
    let solo_w = BLEND_SOLO.min(r.solo.battles as f64);
    let win_rate = rate(r.rank).and_then(|w| mix_weighed(n, to_random(Scale::WinRate, w), rate(r.solo), solo_w));
    let ranked_pr = r.rank_pr.map(|p| to_random(Scale::Pr, p));
    Equiv {
        win_rate,
        pr: ranked_pr.and_then(|p| mix(r.rank_pr_battles, p, overall_pr)),
        score: ranked_pr.and_then(|p| mix(r.rank_pr_battles, p, score)),
        ship_win_rate: rate(r.ship_rank).and_then(|w| mix(r.ship_rank.battles as f64, to_random(Scale::WinRate, w), ship_wr_adj.or(win_rate))).or(ship_wr_adj),
        xp: per(r.rank, r.rank.xp).and_then(|x| mix_weighed(n, to_random(Scale::Xp, x), per(r.solo, r.solo.xp), solo_w)),
    }
}

/// Puts a ranked battle's numbers on a roster row: `ranked`, its `eq`, and the score on the random scale with its band
/// (the 大佬 tag and the centre figure follow it).
pub fn attach(p: &mut crate::battle::PlayerView, ranked: Option<Ranked>) {
    p.ranked = ranked.map(|mut r| {
        r.eq = Some(equate(&r, p.overall.as_ref().and_then(|o| o.pr), p.score, p.ship_stats.as_ref().and_then(|s| s.win_rate_adj)));
        r
    });
    if let Some(s) = p.ranked.as_ref().and_then(|r| r.eq?.score) {
        p.score = Some(s);
        p.score_band = Some(crate::rating::band(s, &crate::rating::PR_CUTS));
    }
}

/// What the models read in a ranked battle: the account win rate, PR and this ship's win rate put on the random scale
/// (the score is already, `attach`). Leaves a row without ranked numbers as it is.
pub fn for_models(p: &mut crate::battle::PlayerView) {
    let Some((e, ranked_battles)) = p.ranked.as_ref().and_then(|r| Some((r.eq?, r.rank.battles))) else { return };
    if let Some(o) = p.overall.as_mut() {
        if let Some(w) = e.win_rate {
            // the win rate stands for the ranked battles too: a mostly ranked account is not padded back to 50 %
            o.battles = o.battles.max(ranked_battles);
            let wins = w / 100.0 * o.battles as f64;
            o.win_rate = w;
            p.inputs.overall_wins = Some(wins.round() as u64);
            // as battle::build pads it
            p.inputs.wr_raw = Some(100.0 * (wins + 15.0 * 0.5) / (o.battles as f64 + 15.0));
        }
        o.pr = e.pr.or(o.pr);
    }
    if let (Some(s), Some(w)) = (p.ship_stats.as_mut(), e.ship_win_rate) {
        s.win_rate_adj = Some(w);
    }
}

/// WG `seasons/info` `data`: season id → (name, start, highest tier per league).
type Infos = HashMap<u64, (String, i64, HashMap<u8, u64>)>;

fn infos(v: &Value) -> Infos {
    let Some(map) = v["data"].as_object() else { return Infos::new() };
    map.iter()
        .filter_map(|(id, s)| {
            let tiers = s["leagues"].as_object().map(|l| l.iter().filter_map(|(k, x)| Some((k.parse().ok()?, x["max_ship_tier"].as_u64()?))).collect()).unwrap_or_default();
            Some((id.parse().ok()?, (s["season_name"].as_str().unwrap_or_default().to_string(), s["start_at"].as_i64().unwrap_or(0), tiers)))
        })
        .collect()
}

/// The seasons and the league cell from `data[id]` of WG `seasons/accountinfo`; `now` in unix seconds.
fn seasons(account: &Value, infos: &Infos, now: i64) -> (Vec<Season>, Option<League>) {
    // season → league → (battles, wins, best rank), summed over the sprints
    let mut leagues: BTreeMap<u64, BTreeMap<u8, (u64, u64, u64)>> = BTreeMap::new();
    for (sid, sprints) in account["rank_info"].as_object().into_iter().flatten() {
        let Ok(sid) = sid.parse::<u64>() else { continue };
        for by_league in sprints.as_object().into_iter().flat_map(|s| s.values()) {
            for (league, r) in by_league.as_object().into_iter().flatten() {
                let (Ok(league), Some(battles)) = (league.parse::<u8>(), r["battles"].as_u64()) else { continue };
                if battles == 0 {
                    continue;
                }
                let e = leagues.entry(sid).or_default().entry(league).or_insert((0, 0, u64::MAX));
                e.0 += battles;
                e.1 += r["victories"].as_u64().unwrap_or(0);
                e.2 = e.2.min(r["rank_best"].as_u64().unwrap_or(u64::MAX));
            }
        }
    }
    let mut totals: BTreeMap<u64, Line> = BTreeMap::new();
    for (sid, parts) in account["seasons"].as_object().into_iter().flatten() {
        let Ok(sid) = sid.parse::<u64>() else { continue };
        for l in parts.as_object().into_iter().flat_map(|p| p.values()).map(|p| Line::of(&p["rank_solo"])) {
            let t = totals.entry(sid).or_default();
            (t.battles, t.wins, t.damage) = (t.battles + l.battles, t.wins + l.wins, t.damage + l.damage);
        }
    }
    let ids: std::collections::BTreeSet<u64> = leagues.keys().chain(totals.keys().filter(|s| totals[s].battles > 0)).copied().collect();
    let start = |id: u64| infos.get(&id).map_or(0, |i| i.1);
    let mut list: Vec<Season> = ids
        .into_iter()
        .map(|id| {
            let best = leagues.get(&id).and_then(|l| l.iter().next());
            let t = totals.get(&id).copied().unwrap_or_default();
            let info = infos.get(&id);
            let league = best.map(|(l, _)| *l);
            Season {
                id,
                name: info.map_or_else(|| id.to_string(), |i| i.0.clone()),
                tier: info.zip(league).and_then(|(i, l)| i.2.get(&l).copied()),
                league,
                best_rank: best.map(|(_, b)| b.2).filter(|r| *r != u64::MAX),
                // the league table counts the sprints the stats table may lack, and the other way round
                battles: t.battles.max(best.map_or(0, |(_, b)| b.0)),
                wins: if t.battles > 0 { t.wins } else { best.map_or(0, |(_, b)| b.1) },
                damage: t.damage,
            }
        })
        .collect();
    list.sort_by_key(|s| std::cmp::Reverse((start(s.id), s.id)));
    let since = now - LEAGUE_YEARS * 365 * 86_400;
    let mut recent: BTreeMap<u8, (u64, u64)> = BTreeMap::new();
    for (sid, by_league) in &leagues {
        // a season the list does not know counts as recent: better a league shown than one left out
        if infos.get(sid).is_some_and(|i| i.1 < since) {
            continue;
        }
        for (l, (b, w, _)) in by_league {
            let e = recent.entry(*l).or_default();
            (e.0, e.1) = (e.0 + b, e.1 + w);
        }
    }
    let league = recent.into_iter().next().map(|(league, (battles, wins))| League { league, battles, wins });
    list.truncate(SEASONS_SHOWN);
    (list, league)
}

/// `ranked` for one account from vortex's account (`data[id]`) and ship answers, plus WG's season answer (`Value::Null` when failed).
#[allow(clippy::too_many_arguments)]
fn read(id: &str, ship: &str, acc: &Value, ship_solo: &Value, ship_rank: &Value, season: &Value, infos: &Infos, now: i64, expected: &ExpectedMap) -> Option<Ranked> {
    if acc["hidden_profile"].as_bool() == Some(true) || !acc["statistics"].is_object() {
        return None;
    }
    let stats = &acc["statistics"];
    let per_ship = |v: &Value, mode: &str| Line::of(&v["data"][id]["statistics"][ship][mode]);
    let (ship_solo, ship_rank_line) = (per_ship(ship_solo, "pvp_solo"), per_ship(ship_rank, "rank_solo"));
    let (seasons, league) = seasons(&season["data"][id], infos, now);
    // the account's ranked PR, as the curve was made: every ranked ship with expected values, nothing padded
    let ships: HashMap<String, super::Combat> = ship_rank["data"][id]["statistics"].as_object().into_iter().flatten().map(|(sid, v)| (sid.clone(), super::parse::parse_combat(&v["rank_solo"]))).collect();
    let mut ranked = Ranked {
        solo: Line::of(&stats["pvp_solo"]),
        rank: Line::of(&stats["rank_solo"]),
        ship: blend(ship_rank_line, ship_solo),
        league,
        seasons,
        ship_rank: ship_rank_line,
        rank_pr: None,
        rank_pr_battles: 0.0,
        eq: None,
        rank_ships: std::sync::Arc::new(ships),
    };
    ranked.rescore(expected);
    Some(ranked)
}

/// `ranked` for every unique (account id, ship id) of a ranked roster: reuses the battle's vortex account lookup when
/// already fetched, plus two per-ship vortex requests a player and two WG ones in all.
/// A player whose account answer failed or is hidden is left out.
pub async fn fetch_ranked(clients: &Clients, region: Region, players: &[(String, String)], expected: &ExpectedMap) -> HashMap<String, Ranked> {
    let base = vortex_base(region);
    let mut seen = std::collections::HashSet::new();
    let unique: Vec<&(String, String)> = players.iter().filter(|(id, _)| seen.insert(id.as_str())).collect();
    let ids = unique.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>().join(",");
    let wg = &clients.wg;
    let wg_call = |method: &'static str, params: Vec<(&'static str, String)>| async move {
        let params: Vec<(&str, &str)> = params.iter().map(|(k, v)| (*k, v.as_str())).collect();
        match wg.wg_url(region, method, &params) {
            Ok(url) => wg.wg_json(&url).await.unwrap_or_else(|e| {
                eprintln!("排位：WG {method} 没查到: {e:#}");
                Value::Null
            }),
            Err(_) => Value::Null,
        }
    };
    // shortcut: season names in Chinese whatever the UI language, fine for a test build; pass the UI's language when it ships
    let wg_side = async { tokio::join!(wg_call("seasons/accountinfo", vec![("account_id", ids.clone())]), wg_call("seasons/info", vec![("language", "zh-cn".into())])) };
    let vortex_side = futures::future::join_all(unique.iter().map(|(id, _)| async move {
        let acc = async { clients.vortex_account(region, id).await.ok() };
        let get = |path: String| async move { clients.vortex.wg_json(&path).await.unwrap_or(Value::Null) };
        tokio::join!(acc, get(format!("{base}{id}/ships/pvp_solo/")), get(format!("{base}{id}/ships/rank_solo/")))
    }));
    let ((season, info), answers) = tokio::join!(wg_side, vortex_side);
    let (infos, now) = (infos(&info), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs() as i64));
    unique
        .into_iter()
        .zip(answers)
        .filter_map(|((id, ship), (account, solo, rank))| {
            let acc = account.as_deref().unwrap_or(&Value::Null);
            Some((id.clone(), read(id, ship, acc, &solo, &rank, &season, &infos, now, expected)?))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn few_ranked_battles_lean_on_solo_ones() {
        let rank = Line { battles: 5, wins: 5, damage: 500_000, xp: 10_000 };
        let solo = Line { battles: 400, wins: 200, damage: 20_000_000, xp: 600_000 };
        let b = blend(rank, solo).unwrap();
        // (5 × 100% + 20 × 50%) / 25 = 60%; damage (5 × 100k + 20 × 50k) / 25 = 60k
        assert!((b.win_rate - 60.0).abs() < 1e-9 && (b.damage - 60_000.0).abs() < 1e-9 && (b.xp - 1_600.0).abs() < 1e-9);
        assert_eq!((b.rank_battles, b.solo_battles), (5, 20));
        // many ranked battles: nearly the ranked numbers; no solo ones: exactly them
        assert!(blend(Line { battles: 980, ..rank }, solo).unwrap().solo_battles == 20);
        assert_eq!(blend(rank, Line::default()).unwrap().win_rate, 100.0);
        // no ranked battle on this ship: the solo numbers
        assert_eq!(blend(Line::default(), Line { battles: 8, wins: 2, damage: 80, xp: 8 }).unwrap().win_rate, 25.0);
        assert!(blend(Line::default(), Line::default()).is_none());
    }

    #[test]
    fn seasons_take_the_best_league_and_recent_leagues_only() {
        let now = 1_800_000_000;
        let infos = infos(&json!({ "data": {
            "1020": { "season_name": "老赛季", "start_at": now - 3 * 365 * 86_400, "leagues": { "1": { "max_ship_tier": 10 } } },
            "1030": { "season_name": "新赛季", "start_at": now - 30 * 86_400, "leagues": { "1": { "max_ship_tier": 8 }, "2": { "max_ship_tier": 8 } } }
        }}));
        let account = json!({
            "rank_info": {
                "1020": { "0": { "1": { "battles": 50, "victories": 30, "rank_best": 1 } } },
                "1030": {
                    "0": { "3": { "battles": 10, "victories": 6, "rank_best": 1 }, "2": { "battles": 20, "victories": 11, "rank_best": 4 } },
                    "1": { "2": { "battles": 5, "victories": 2, "rank_best": 2 }, "1": { "battles": 0, "victories": 0, "rank_best": 10 } }
                }
            },
            "seasons": { "1030": { "0": { "rank_solo": { "battles": 35, "wins": 19, "damage_dealt": 2_100_000 } } } }
        });
        let (list, league) = seasons(&account, &infos, now);
        // newest first; the new season's best league is silver (gold had no battle), best rank 2 over both sprints
        assert_eq!(list[0], Season { id: 1030, name: "新赛季".into(), tier: Some(8), league: Some(2), best_rank: Some(2), battles: 35, wins: 19, damage: 2_100_000 });
        assert_eq!((list[1].league, list[1].tier, list[1].battles, list[1].wins), (Some(1), Some(10), 50, 30));
        // the gold of three years ago is too old: the league cell is the recent silver, 25 battles 13 wins
        assert_eq!(league, Some(League { league: 2, battles: 25, wins: 13 }));
    }

    #[test]
    fn a_hidden_or_failed_account_has_nothing() {
        let hidden = json!({ "hidden_profile": true });
        let none = ExpectedMap::new();
        assert!(read("7", "1", &hidden, &Value::Null, &Value::Null, &Value::Null, &Infos::new(), 0, &none).is_none());
        assert!(read("7", "1", &Value::Null, &Value::Null, &Value::Null, &Value::Null, &Infos::new(), 0, &none).is_none());
        let account = json!({ "statistics": {
            "pvp_solo": { "battles_count": 100, "wins": 55, "damage_dealt": 5_000_000, "original_exp": 120_000 },
            "rank_solo": { "battles_count": 10, "wins": 6, "damage_dealt": 600_000, "original_exp": 15_000 }
        }});
        let ship = |mode: &str| json!({ "data": { "7": { "statistics": { "1": { mode: { "battles_count": 4, "wins": 2, "damage_dealt": 200_000, "frags": 4, "original_exp": 4_000 } } } } } });
        let expected = ExpectedMap::from([("1".to_string(), crate::expected::Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 })]);
        let got = read("7", "1", &account, &ship("pvp_solo"), &ship("rank_solo"), &Value::Null, &Infos::new(), 0, &expected).unwrap();
        assert_eq!((got.solo.battles, got.solo.xp, got.rank.wins), (100, 120_000, 6));
        // 4 ranked + 4 solo (all it has, under 20) battles on the ship
        assert_eq!(got.ship.map(|b| (b.rank_battles, b.solo_battles)), Some((4, 4)));
        assert!(got.seasons.is_empty() && got.league.is_none());
        // ranked PR on the one ship with expected values: everything at expectation is 700 + 300 + 150
        assert_eq!((got.ship_rank.battles, got.rank_pr_battles), (4, 4.0));
        assert!((got.rank_pr.unwrap() - 1150.0).abs() < 1e-6);
        assert!(read("7", "1", &account, &ship("pvp_solo"), &ship("rank_solo"), &Value::Null, &Infos::new(), 0, &none).unwrap().rank_pr.is_none());
    }

    #[test]
    fn the_curves_rise_and_squeeze_ranked_win_rates() {
        for scale in [Scale::Pr, Scale::WinRate, Scale::Xp] {
            let ys: Vec<f64> = (0..400).map(|i| to_random(scale, i as f64 * 10.0)).collect();
            assert!(ys.windows(2).all(|w| w[1] >= w[0]), "{scale:?}");
        }
        let wr = |x| to_random(Scale::WinRate, x);
        assert!((wr(47.0) - 48.1).abs() < 0.5 && (wr(50.0) - 50.3).abs() < 0.5 && (wr(60.0) - 57.5).abs() < 0.5);
        assert!((to_random(Scale::Pr, 1000.0) - 988.0).abs() < 30.0);
        // past the ends it goes on, gently
        assert!(wr(75.0) > wr(65.0) && wr(75.0) < 70.0 && to_random(Scale::Pr, 3000.0) > 2500.0);
    }

    #[test]
    fn few_ranked_battles_keep_the_random_numbers() {
        let l = |battles, wins| Line { battles, wins, damage: 0, xp: battles * 1000 };
        let r = |n| Ranked { solo: l(1000, 500), rank: l(n, n * 3 / 5), ship_rank: l(n, n * 3 / 5), rank_pr: Some(1750.0), rank_pr_battles: n as f64, ..Default::default() };
        // no ranked battle: nothing ranked to show, the ship keeps its random win rate
        let e = equate(&r(0), Some(1200.0), Some(1300.0), Some(52.0));
        assert_eq!((e.win_rate, e.pr, e.score, e.ship_win_rate), (None, None, None, Some(52.0)));
        // 5 ranked battles: a fifth of the way from the random number to the converted ranked one
        let few = equate(&r(5), Some(1200.0), Some(1300.0), Some(52.0));
        let ranked_pr = to_random(Scale::Pr, 1750.0);
        assert!((few.score.unwrap() - (5.0 * ranked_pr + 20.0 * 1300.0) / 25.0).abs() < 1e-9);
        assert!((few.win_rate.unwrap() - (5.0 * to_random(Scale::WinRate, 60.0) + 20.0 * 50.0) / 25.0).abs() < 1e-9);
        // 500: nearly the converted ranked numbers
        let many = equate(&r(500), Some(1200.0), Some(1300.0), Some(52.0));
        assert!((many.pr.unwrap() - ranked_pr).abs() < 0.05 * ranked_pr && many.ship_win_rate.unwrap() > 56.0);
    }

    #[test]
    fn the_models_read_the_ranked_numbers_and_the_row_its_score() {
        let catalog = crate::ships::Catalog::load(None);
        let fought = super::super::Combat { battles: 1000, wins: 500, damage: 50_000_000, frags: 700, survived: 300 };
        let raw = super::super::RawPlayer { status: super::super::Status::Ready, overall: fought, solo: fought, ..super::super::RawPlayer::new("ranked") };
        let mut p = crate::battle::player_view(raw, catalog.get("3248404240"), false, &catalog, &Default::default());
        assert_eq!(p.overall.as_ref().map(|o| o.win_rate), Some(50.0));
        let l = |battles, wins| Line { battles, wins, damage: 0, xp: battles * 1000 };
        attach(&mut p, Some(Ranked { solo: l(1000, 500), rank: l(500, 300), ship_rank: l(500, 300), rank_pr: Some(1750.0), rank_pr_battles: 500.0, ..Default::default() }));
        let e = p.ranked.as_ref().unwrap().eq.unwrap();
        assert_eq!((p.score, p.score_band), (e.score, Some(crate::rating::band(e.score.unwrap(), &crate::rating::PR_CUTS))));
        // the row keeps the random account numbers; the models' copy has the ranked ones
        assert_eq!(p.overall.as_ref().unwrap().win_rate, 50.0);
        for_models(&mut p);
        let o = p.overall.as_ref().unwrap();
        assert_eq!((Some(o.win_rate), o.pr), (e.win_rate, e.pr));
        assert_eq!(p.inputs.overall_wins, Some((e.win_rate.unwrap() * 10.0).round() as u64));
    }

    #[test]
    fn ranked_reuses_battle_vortex_account_and_fetches_when_missing() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = crate::fetch::tests::quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            if url.contains("seasons/") {
                return (std::time::Duration::ZERO, Some(json!({"status": "ok", "data": {}})));
            }
            let id = url.split("accounts/").nth(1).and_then(|s| s.split('/').next()).unwrap_or_default();
            if url.contains("/ships/pvp_solo/") {
                return (std::time::Duration::ZERO, Some(json!({"status": "ok", "data": {id: {"statistics": {"1": {"pvp_solo": {"battles_count": 20, "wins": 11, "damage_dealt": 1_000_000, "original_exp": 20_000}}}}}})));
            }
            if url.contains("/ships/rank_solo/") {
                return (std::time::Duration::ZERO, Some(json!({"status": "ok", "data": {id: {"statistics": {"1": {"rank_solo": {"battles_count": 10, "wins": 6, "damage_dealt": 600_000, "original_exp": 15_000}}}}}})));
            }
            (
                std::time::Duration::ZERO,
                Some(json!({"status": "ok", "data": {id: {"statistics": {
                    "pvp": {"battles_count": 100, "wins": 55},
                    "pvp_solo": {"battles_count": 100, "wins": 55, "damage_dealt": 5_000_000, "original_exp": 120_000},
                    "rank_solo": {"battles_count": 10, "wins": 6, "damage_dealt": 600_000, "original_exp": 15_000}
                }}}})),
            )
        }));
        let mut c = crate::fetch::tests::clients(http);
        c.begin_battle(Vec::new());
        let expected = ExpectedMap::from([("1".to_string(), crate::expected::Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 })]);

        let got = crate::fetch::tests::paused().block_on(async {
            // Player 7 already fetched in opening battle lookup; player 8 came from compressed shared cache (not in battle map).
            let _ = c.vortex_account(Region::Asia, "7").await.unwrap();
            log.lock().unwrap().clear();
            // Duplicate seat for player 7 must be deduplicated too.
            let asked = vec![("7".into(), "1".into()), ("7".into(), "1".into()), ("8".into(), "1".into())];
            fetch_ranked(&c, Region::Asia, &asked, &expected).await
        });

        assert_eq!(got.len(), 2);
        assert_eq!(got["7"].solo.xp, 120_000);
        assert_eq!(got["8"].solo.xp, 120_000);
        let sent = log.lock().unwrap().clone();
        assert_eq!(sent.iter().filter(|u| u.ends_with("/7/")).count(), 0, "player 7 account should be reused: {sent:?}");
        assert_eq!(sent.iter().filter(|u| u.ends_with("/7/ships/pvp_solo/")).count(), 1, "duplicate seat should be deduped: {sent:?}");
        assert_eq!(sent.iter().filter(|u| u.ends_with("/7/ships/rank_solo/")).count(), 1);
        assert_eq!(sent.iter().filter(|u| u.ends_with("/8/")).count(), 1, "missing raw account should be fetched once: {sent:?}");
    }
}
