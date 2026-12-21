//! Turns an arena plus fetched players into the view the UI renders.
use crate::arena::Arena;
use crate::expected::ExpectedMap;
use crate::fetch::{Combat, DeepStats, PlayerClan, RawPlayer, Recent, Status};
use crate::game::Region;
use crate::rating::{self, band, BATTLE_CUTS, PR_CUTS, WR_CUTS};
use crate::ships::{Catalog, Ship};
use serde::Serialize;
use std::collections::HashMap;

#[derive(Debug, Clone, Serialize)]
pub struct Overall {
    pub battles: u64,
    pub win_rate: f64,
    pub avg_damage: f64,
    pub survival: f64,
    pub pr: Option<f64>,
    pub solo_battles: u64,
    pub solo_win_rate: Option<f64>,
    pub avg_tier: Option<f64>,
    /// Base experience a random battle; None when vortex did not answer (the public API has none).
    pub avg_xp: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub div2_battles: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub div2_win_rate: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub div3_battles: Option<u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub div3_win_rate: Option<f64>,
    pub battles_band: u8,
    pub win_rate_band: u8,
    pub damage_band: Option<u8>,
    pub pr_band: Option<u8>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ShipStats {
    pub battles: u64,
    /// Raw values; None with zero battles.
    pub win_rate: Option<f64>,
    pub avg_damage: Option<f64>,
    pub avg_frags: Option<f64>,
    pub survival: Option<f64>,
    /// `avg_damage` over the ship's expected damage, raw: what colours the shown average.
    pub damage_ratio: Option<f64>,
    /// Shrunk values used for the score.
    pub win_rate_adj: Option<f64>,
    pub damage_ratio_adj: Option<f64>,
    pub frags_ratio_adj: Option<f64>,
    pub win_rate_band: Option<u8>,
    pub damage_band: Option<u8>,
}

#[derive(Debug, Clone, Default, Serialize)]
pub struct Flags {
    /// Fewer than 100 random battles.
    pub novice: bool,
    /// Few battles, but strong from tier 5 up: not a novice.
    pub reroll: bool,
    /// Sailing tier 8+ on numbers made at tier 5 and below.
    pub low_tier_monster: bool,
    /// 车队组件: strong in divisions, weak alone (`DIV_PART_*`); the roster shows it only when he sails alone.
    pub division_carried: bool,
    /// 超级大佬: on the bundled whitelist (`super_boss`) and not a 车队组件.
    pub super_boss: bool,
    /// Likely AFK farming bot: by this ship's own record or by the whole account (see `player_view`).
    pub afk_bot: bool,
    #[serde(skip)]
    pub afk_account: bool,
}

/// None = unknown. Never shown.
#[derive(Debug, Clone, Default)]
pub struct Inputs {
    /// Win rate (padded, percent) over the account's ships of this ship's tier ±1.
    pub band_wr: Option<f64>,
    /// Solo win rate and division win rate (all battles minus solo), padded: which of the two counts depends on
    /// whether the player is in a division in this battle (`win::team_features`).
    pub solo_wr: Option<f64>,
    pub div_wr: Option<f64>,
    /// Division battles behind `div_wr` (all battles minus solo): 0 means `div_wr` is the pad alone.
    pub div_battles: Option<u64>,
    /// The ship's strength among its tier and class at the player's own skill level, and the one for everybody
    /// (an account too small to have a level gets that).
    pub ship_str: Option<f64>,
    pub ship_std: Option<f64>,
    pub wr_raw: Option<f64>,
    pub survival_rate: Option<f64>,
    pub dmg_ratio: Option<f64>,
    pub frags_ratio: Option<f64>,
    pub overall_wins: Option<u64>,
    /// `Mode::Full` inputs (never shown).
    pub deep: Option<DeepStats>,
    pub clan: Option<PlayerClan>,
}

#[derive(Debug, Clone, Serialize)]
pub struct PlayerView {
    pub name: String,
    pub account_id: Option<String>,
    pub is_self: bool,
    pub ship: Ship,
    pub status: Status,
    pub error: Option<String>,
    pub karma: Option<i64>,
    pub recent: Option<Recent>,
    pub overall: Option<Overall>,
    pub ship_stats: Option<ShipStats>,
    pub score: Option<f64>,
    pub score_band: Option<u8>,
    pub flags: Flags,
    /// What the local table has seen of him before this battle (`seen`); filled by `radar-cli serve`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub seen: Option<crate::seen::Seen>,
    /// Ranked battles only: solo and ranked numbers beside the random ones (`fetch::ranked`); filled by `radar-cli serve`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ranked: Option<crate::fetch::ranked::Ranked>,
    #[serde(skip)]
    pub inputs: Inputs,
    /// What is still being fetched for this row (`radar-cli serve` fills rows as their data lands):
    /// "stats" = everything but seven-day stats, "extras" = those (and the karma, when only that is missing). Empty when the row is final.
    pub pending: Vec<String>,
}

#[derive(Debug, Clone, Serialize)]
pub struct TeamView {
    pub players: Vec<PlayerView>,
    pub avg_score: Option<f64>,
    pub avg_win_rate: Option<f64>,
    pub avg_damage_ratio: Option<f64>,
}

#[derive(Debug, Clone, Serialize)]
pub struct BattleView {
    pub region: Region,
    pub map: String,
    pub mode: String,
    pub date_time: String,
    pub allies: TeamView,
    pub enemies: TeamView,
    /// Our side's pre-battle win probability; filled by `win::WinModels::predict` when models are installed.
    pub win: crate::win::WinProbability,
    /// What some row is still waiting for (the union of the players' `pending`). While "stats" is here the
    /// team averages cover only the rows that have landed and the win rates are not computed yet.
    /// Rows asked for again after a failed lookup are pending on their own: `radar-cli serve` leaves them out here.
    /// Empty when the view is complete, as from the one-shot CLI.
    pub pending: Vec<String>,
}

fn pct(a: u64, b: u64) -> f64 {
    if b == 0 { 0.0 } else { a as f64 * 100.0 / b as f64 }
}

/// Below this many random battles the numbers say little and the player is mostly weak (a break in the data).
const NOVICE_BATTLES: u64 = 100;
/// A reroll has more than 20 battles (fewer prove nothing) and at most 300 (beyond, the numbers speak for themselves).
const REROLL_BATTLES: std::ops::RangeInclusive<u64> = 21..=300;
/// Its evidence is tier 5 and up (tiers 1–4 say nothing of later play): at least this many battles there,
const REROLL_MIN: u64 = 20;
/// a PR there at least this (set by hand),
const REROLL_PR: f64 = 1450.0;
/// and a win rate there with 50 even battles added at least this, percent: 60 % in 20 battles is not 60 % in 300.
const REROLL_WR: f64 = 53.0;
/// Not a reroll whose solo win rate, over this many solo battles, is below 50 %: the division won those battles.
const REROLL_SOLO: u64 = 20;
/// A low-tier monster sails tier 8+ with at least this many battles at tiers 1–5 (results there do not carry to 8+),
const MONSTER_MIN: u64 = 100;
/// strong there by PR or by win rate (set by hand),
const MONSTER_PR: f64 = 1750.0;
const MONSTER_WR: f64 = 60.0;
/// but never one who lost more than he won down there (user, 2026-12-14: "1-9都按你的推荐来"),
const MONSTER_WR_MIN: f64 = 50.0;
/// and fewer than this at tier 8+: past it the ship score has caught up by itself.
const MONSTER_HIGH: u64 = 50;
// 车队组件 (2026-12-17, user: "顺带筛选一下经常组队强但是单人表现不佳的，在单野出现时标记为车队组件"): at least this many
// solo battles, this many in divisions and this share of them, the division win rate this many points above the solo
// one, and the solo one below this. 31 of 9,927 local accounts (3.1‰), 35 of the Ofune sheet's 2,000.
const DIV_PART_SOLO: u64 = 100;
const DIV_PART_DIV: u64 = 300;
const DIV_PART_SHARE: f64 = 0.3;
const DIV_PART_GAP: f64 = 8.0;
const DIV_PART_SOLO_WR: f64 = 50.0;

/// shortcut: a bundled list that ages; to be joined by the relay's monthly solo top once its data has settled.
pub fn super_boss(id: u64) -> bool {
    #[derive(serde::Deserialize)]
    struct List {
        ids: std::collections::HashSet<u64>,
    }
    static LIST: std::sync::OnceLock<List> = std::sync::OnceLock::new();
    LIST.get_or_init(|| serde_json::from_str(include_str!("../resources/super-boss.json")).expect("super-boss.json")).ids.contains(&id)
}

/// Strong in divisions, weak alone: `DIV_PART_*`.
fn division_part(overall: Combat, solo: Combat) -> bool {
    let div = Combat { battles: overall.battles.saturating_sub(solo.battles), wins: overall.wins.saturating_sub(solo.wins), ..Default::default() };
    solo.battles >= DIV_PART_SOLO
        && div.battles >= DIV_PART_DIV
        && div.battles as f64 >= DIV_PART_SHARE * overall.battles as f64
        && pct(solo.wins, solo.battles) < DIV_PART_SOLO_WR
        && pct(div.wins, div.battles) - pct(solo.wins, solo.battles) >= DIV_PART_GAP
}

/// (battles, wins, PR) of the account's ships with expected values whose tier passes `keep` (unknown tier = 0).
fn part(ships: &HashMap<String, Combat>, expected: &ExpectedMap, catalog: &Catalog, keep: impl Fn(u8) -> bool) -> (u64, u64, Option<f64>) {
    let sub: HashMap<String, Combat> = ships.iter().filter(|(id, _)| expected.contains_key(*id) && keep(catalog.tier(id).unwrap_or(0))).map(|(id, c)| (id.clone(), *c)).collect();
    (sub.values().map(|c| c.battles).sum(), sub.values().map(|c| c.wins).sum(), rating::overall_ratios(&sub, expected).map(rating::pr))
}

pub fn player_view(raw: RawPlayer, ship: Ship, is_self: bool, catalog: &Catalog, expected: &ExpectedMap) -> PlayerView {
    let mut view = PlayerView {
        name: raw.name,
        account_id: raw.account_id,
        is_self,
        ship,
        status: raw.status,
        error: raw.error,
        karma: raw.karma,
        recent: raw.recent,
        overall: None,
        ship_stats: None,
        score: None,
        score_band: None,
        flags: Flags::default(),
        seen: None,
        ranked: None,
        inputs: Inputs::default(),
        pending: raw.pending,
    };
    // the ship is known whoever sails it; a test ship by the similar ship standing in for it
    let strength = catalog.strength(view.ship.stand_in.as_deref().unwrap_or(&view.ship.id));
    view.inputs.ship_std = strength.and_then(|s| s[3]);
    view.inputs.ship_str = view.inputs.ship_std;
    // Mode::Full clan & deep stats (including created_at on hidden profiles) are retained regardless of Ready status
    view.inputs.deep = raw.deep;
    view.inputs.clan = raw.clan;
    // the whitelist needs only the id, so a hidden profile on it is marked too
    view.flags.super_boss = view.account_id.as_deref().and_then(|a| a.parse().ok()).is_some_and(super_boss);
    if raw.status != Status::Ready {
        return view;
    }
    let o = raw.overall;
    if view.ship.tier > 0 {
        let near = raw.ships.iter().filter(|(id, _)| catalog.tier(id).filter(|t| *t > 0).is_some_and(|t| (t as i32 - view.ship.tier as i32).abs() <= 1));
        let (battles, wins) = near.fold((0, 0), |(b, w), (_, c)| (b + c.battles, w + c.wins));
        view.inputs.band_wr = Some(rating::padded_rate(wins, battles, rating::BAND_PAD));
    }
    view.inputs.solo_wr = Some(rating::padded_rate(raw.solo.wins, raw.solo.battles, rating::SOLO_PAD));
    view.inputs.div_wr = Some(rating::padded_rate(o.wins.saturating_sub(raw.solo.wins), o.battles.saturating_sub(raw.solo.battles), rating::DIV_PAD));
    view.inputs.div_battles = Some(o.battles.saturating_sub(raw.solo.battles));
    if let Some(own) = rating::level(o.wins, o.battles).and_then(|lv| strength?[lv]) {
        view.inputs.ship_str = Some(own);
    }
    // the account as it is, for the AFK rules and the damage colour; padded with average battles for the PR and the scores
    let ratios = rating::overall_ratios(&raw.ships, expected);
    view.inputs.wr_raw = Some(100.0 * (o.wins as f64 + 15.0 * 0.5) / (o.battles as f64 + 15.0));
    view.inputs.survival_rate = Some((o.survived as f64 + 15.0 * 0.35) / (o.battles as f64 + 15.0));
    view.inputs.dmg_ratio = Some(ratios.map_or(1.0, |r| r.damage));
    view.inputs.frags_ratio = Some(ratios.map_or(1.0, |r| r.frags));
    view.inputs.overall_wins = Some(o.wins);
    let solo_wr = (raw.solo.battles > 0).then(|| pct(raw.solo.wins, raw.solo.battles));
    let overall_wr = pct(o.wins, o.battles);
    let avg_tier = rating::average_tier(&raw.ships, |id| catalog.tier(id));
    let pr = rating::account_ratios(&raw.ships, expected).map(rating::pr);
    let deep_pvp = view.inputs.deep.as_ref().filter(|d| d.has_pvp);
    view.overall = Some(Overall {
        battles: o.battles,
        win_rate: overall_wr,
        avg_damage: if o.battles > 0 { o.damage as f64 / o.battles as f64 } else { 0.0 },
        survival: pct(o.survived, o.battles),
        pr,
        solo_battles: raw.solo.battles,
        solo_win_rate: solo_wr,
        avg_tier,
        avg_xp: raw.base_xp.filter(|_| o.battles > 0).map(|xp| xp as f64 / o.battles as f64),
        div2_battles: deep_pvp.map(|d| d.div2_battles),
        div2_win_rate: deep_pvp.and_then(|d| (d.div2_battles > 0).then(|| pct(d.div2_wins, d.div2_battles))),
        div3_battles: deep_pvp.map(|d| d.div3_battles),
        div3_win_rate: deep_pvp.and_then(|d| (d.div3_battles > 0).then(|| pct(d.div3_wins, d.div3_battles))),
        battles_band: band(o.battles as f64, &BATTLE_CUTS),
        win_rate_band: band(overall_wr, &WR_CUTS),
        damage_band: ratios.map(|r| rating::damage_band(r.damage)),
        pr_band: pr.map(|p| band(p, &PR_CUTS)),
    });
    let s: Combat = raw.ships.get(&view.ship.id).copied().unwrap_or_default();
    let afk_account = o.battles >= 100 && overall_wr < 45.0 && ratios.is_some_and(|r| r.damage < 0.3);
    // these accounts script some ships and play others themselves, which the account average hides
    let afk_ship = expected.get(&view.ship.id).is_some_and(|e| {
        let ratio = s.damage as f64 / s.battles as f64 / e.damage; // raw: the shrunk one is pulled towards the account's
        match s.battles {
            0..=4 => false, // a few bad games prove nothing
            5..=19 => ratio < 0.2 && ratios.is_some_and(|r| r.damage < 0.5),
            _ => ratio < 0.25 && pct(s.survived, s.battles) < 10.0,
        }
    });
    let afk_bot = afk_account || afk_ship;
    let (n5, w5, pr5) = part(&raw.ships, expected, catalog, |t| t >= 5);
    let (nlo, wlo, prlo) = part(&raw.ships, expected, catalog, |t| (1..=5).contains(&t));
    let (n8, _, _) = part(&raw.ships, expected, catalog, |t| t >= 8);
    let reroll = REROLL_BATTLES.contains(&o.battles)
        && n5 >= REROLL_MIN
        && pr5.is_some_and(|p| p >= REROLL_PR)
        && (w5 as f64 + 25.0) / (n5 as f64 + 50.0) * 100.0 >= REROLL_WR
        && !(raw.solo.battles >= REROLL_SOLO && solo_wr.is_some_and(|s| s < 50.0));
    let monster = view.ship.tier >= 8 && nlo >= MONSTER_MIN && (prlo.is_some_and(|p| p >= MONSTER_PR) || pct(wlo, nlo) >= MONSTER_WR) && pct(wlo, nlo) >= MONSTER_WR_MIN && n8 < MONSTER_HIGH;
    let part = division_part(o, raw.solo);
    view.flags = Flags {
        low_tier_monster: !afk_bot && monster,
        reroll: !afk_bot && !monster && reroll,
        novice: !afk_bot && !monster && !reroll && o.battles < NOVICE_BATTLES,
        division_carried: part,
        super_boss: !part && view.flags.super_boss,
        afk_bot,
        afk_account,
    };

    // solo once there are 50 solo battles, with the all-tier vs near-tier win-rate gap removed
    let base = if raw.solo.battles >= 50 { raw.solo } else { o };
    let base_wr = rating::padded_win_rate(base.wins as f64, base.battles);
    let prior_wr = rating::prior_win_rate(base_wr, &raw.ships, |id| catalog.tier(id), view.ship.tier);
    let prior = rating::prior(&raw.ships, expected, |id| catalog.tier(id), view.ship.tier);
    let scored = expected.get(&view.ship.id).and_then(|e| rating::ship_score(s, *e, Some(prior), prior_wr));
    let per = |v: u64| (s.battles > 0).then(|| v as f64 / s.battles as f64);
    view.ship_stats = Some(ShipStats {
        battles: s.battles,
        win_rate: (s.battles > 0).then(|| pct(s.wins, s.battles)),
        avg_damage: per(s.damage),
        avg_frags: per(s.frags),
        survival: (s.battles > 0).then(|| pct(s.survived, s.battles)),
        damage_ratio: per(s.damage).zip(expected.get(&view.ship.id)).filter(|(_, e)| e.damage > 0.0).map(|(d, e)| d / e.damage),
        win_rate_adj: scored.map(|x| x.win_rate),
        damage_ratio_adj: scored.map(|x| x.damage_ratio),
        frags_ratio_adj: scored.map(|x| x.frags_ratio),
        win_rate_band: scored.map(|x| band(x.win_rate, &WR_CUTS)),
        damage_band: scored.map(|x| rating::damage_band(x.damage_ratio)),
    });
    // Ships without expected values (brand new) fall back to the account PR.
    view.score = scored.map(|x| x.score).or(pr);
    view.score_band = view.score.map(|v| band(v, &PR_CUTS));
    view
}

fn mean(values: impl Iterator<Item = f64>) -> Option<f64> {
    let v: Vec<f64> = values.collect();
    (!v.is_empty()).then(|| v.iter().sum::<f64>() / v.len() as f64)
}

/// Carriers first, then battleships, cruisers, destroyers, submarines; higher tier first.
fn class_order(kind: &str) -> u8 {
    match kind {
        "AirCarrier" => 0,
        "Battleship" => 1,
        "Cruiser" => 2,
        "Destroyer" => 3,
        "Submarine" => 4,
        _ => 5,
    }
}

fn team(mut players: Vec<PlayerView>) -> TeamView {
    players.sort_by(|a, b| class_order(&a.ship.kind).cmp(&class_order(&b.ship.kind)).then(b.ship.tier.cmp(&a.ship.tier)).then(a.name.cmp(&b.name)));
    TeamView {
        avg_score: mean(players.iter().filter_map(|p| p.score)),
        avg_win_rate: mean(players.iter().filter_map(|p| p.overall.as_ref().map(|o| o.win_rate))),
        avg_damage_ratio: mean(players.iter().filter_map(|p| p.ship_stats.as_ref()?.damage_ratio_adj)),
        players,
    }
}

/// The ships of a battle (ally or not), with every one no table has (a test ship: ST, CC, NDA) given a stand-in: the
/// other team's ship of a tier and class this team has no other of (matchmaking mirrors the teams), else the battle's
/// commonest tier and class. Nothing of the ship itself is read, only the stand-in's tier, class, nation and specs (user,
/// 2026-12-17: "实况检测到这类船时，提醒「当前为未识别舰船，已用相似船数据进行替换」").
fn stand_ins(ships: Vec<(bool, Ship)>) -> Vec<Ship> {
    let known = |ally: bool| ships.iter().filter(|(a, s)| *a == ally && s.tier > 0).map(|(_, s)| s).collect::<Vec<_>>();
    let mut counts: HashMap<(u8, &str), usize> = HashMap::new();
    for (_, s) in ships.iter().filter(|(_, s)| s.tier > 0) {
        *counts.entry((s.tier, s.kind.as_str())).or_default() += 1;
    }
    let commonest = counts.iter().max_by_key(|(k, n)| (**n, std::cmp::Reverse(**k))).and_then(|((t, k), _)| ships.iter().map(|(_, s)| s).find(|s| s.tier == *t && s.kind == *k)).cloned();
    // the other team's ships with no counterpart here, for each team
    let unmatched = |ally: bool| {
        let mut left: Vec<Ship> = known(!ally).into_iter().cloned().collect();
        for s in known(ally) {
            if let Some(i) = left.iter().position(|t| t.tier == s.tier && t.kind == s.kind) {
                left.remove(i);
            }
        }
        left
    };
    let mut left = [unmatched(false), unmatched(true)];
    ships
        .iter()
        .map(|(ally, s)| {
            let pool = &mut left[usize::from(*ally)];
            let by = if s.tier > 0 { None } else if pool.is_empty() { commonest.clone() } else { Some(pool.remove(0)) };
            match by {
                Some(by) => Ship { tier: by.tier, kind: by.kind, nation: by.nation, stand_in: Some(by.id), ..s.clone() },
                None => s.clone(),
            }
        })
        .collect()
}

/// `raws` must be in arena vehicle order (as `cache::PlayerCache::plan` returns them).
pub fn build(arena: &Arena, region: Region, raws: Vec<RawPlayer>, catalog: &Catalog, expected: &ExpectedMap) -> BattleView {
    let (mut allies, mut enemies) = (Vec::new(), Vec::new());
    let pending = ["stats", "extras"].iter().filter(|what| raws.iter().any(|r| r.pending.iter().any(|p| p == *what))).map(|what| what.to_string()).collect();
    let ships = stand_ins(arena.vehicles.iter().map(|v| (v.is_ally(), catalog.get(&v.ship_id))).collect());
    for ((v, raw), ship) in arena.vehicles.iter().zip(raws).zip(ships) {
        let view = player_view(raw, ship, v.relation == 0, catalog, expected);
        if v.is_ally() { allies.push(view) } else { enemies.push(view) }
    }
    BattleView {
        region,
        map: arena.map_display_name.clone().or(arena.map_name.clone()).unwrap_or_default(),
        mode: arena.match_group.clone().unwrap_or_else(|| "pvp".into()),
        date_time: arena.date_time.clone().unwrap_or_default(),
        allies: team(allies),
        enemies: team(enemies),
        win: Default::default(),
        pending,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::expected::Expected;
    use std::collections::HashMap;

    #[test]
    fn a_test_ship_sails_as_the_ship_it_was_matched_against() {
        let ship = |id: &str, tier: u8, kind: &str| Ship { id: id.into(), name: "x".into(), tier, kind: kind.into(), nation: "usa".into(), stand_in: None, lesta: false };
        let unknown = |id: &str| ship(id, 0, "Unknown");
        // our side has a test ship where theirs has a tier-10 cruiser no ship of ours matches
        let got = stand_ins(vec![(true, ship("1", 10, "Battleship")), (true, unknown("99")), (false, ship("2", 10, "Battleship")), (false, ship("3", 10, "Cruiser"))]);
        assert_eq!((got[1].id.as_str(), got[1].tier, got[1].kind.as_str(), got[1].stand_in.as_deref()), ("99", 10, "Cruiser", Some("3")));
        assert!(got.iter().filter(|s| s.id != "99").all(|s| s.stand_in.is_none()));
        // nothing left unmatched: the battle's commonest tier and class
        let got = stand_ins(vec![(true, ship("1", 8, "Destroyer")), (true, unknown("99")), (false, ship("2", 8, "Destroyer")), (false, ship("4", 9, "Cruiser")), (true, ship("5", 9, "Cruiser"))]);
        assert_eq!((got[1].tier, got[1].kind.as_str()), (8, "Destroyer"));
    }

    #[test]
    fn ready_player_gets_scores_and_flags() {
        let catalog = Catalog::load(None);
        let ship = catalog.get("3248404240"); // Statenland, tier 8
        let mut ships = HashMap::new();
        ships.insert(ship.id.clone(), Combat { battles: 40, wins: 24, damage: 40 * 80_000, frags: 40, survived: 20 });
        ships.insert("low".into(), Combat { battles: 1000, wins: 600, damage: 1000 * 20_000, frags: 1000, survived: 500 });
        let mut expected = ExpectedMap::new();
        expected.insert(ship.id.clone(), Expected { damage: 60_000.0, frags: 0.8, win_rate: 50.0 });
        let raw = RawPlayer {
            account_id: Some("1".into()),
            status: Status::Ready,
            overall: Combat { battles: 1040, wins: 624, damage: 23_200_000, frags: 1040, survived: 520 },
            solo: Combat { battles: 500, wins: 240, ..Default::default() },
            ships,
            karma: Some(3),
            ..RawPlayer::new("x")
        };
        let v = player_view(raw, ship, false, &catalog, &expected);
        let s = v.ship_stats.as_ref().unwrap();
        assert_eq!(s.battles, 40);
        assert!(s.damage_ratio_adj.unwrap() > 1.0 && v.score.is_some());
        assert!(v.flags.division_carried && !v.flags.super_boss); // 48% solo, 71% in 540 division battles
        assert!(!v.flags.novice && !v.flags.reroll && !v.flags.low_tier_monster && !v.flags.afk_bot); // 1040 battles
    }

    /// 2026-12-12 02:55, Cryaday: one battle on a tier 2 ship (won, 5.27× damage, 8.9× frags) was the whole prior of
    /// a tier 9 ship he had never sailed, and scored 9,250. Padded and without his tier 2 battle it is an average player.
    #[test]
    fn one_low_tier_battle_does_not_make_a_tier_9_ace() {
        let catalog = Catalog::load(None);
        let (low, ship) = ("3768465392", catalog.get("3247387984")); // Smith, tier 2; Cordillera, tier 9
        let expected = ExpectedMap::from([(low.to_string(), Expected { damage: 15_000.0, frags: 8.0 / 8.9, win_rate: 50.0 }), (ship.id.clone(), Expected { damage: 80_000.0, frags: 0.7, win_rate: 50.0 })]);
        let one = Combat { battles: 1, wins: 1, damage: 79_050, frags: 8, survived: 1 };
        let raw = RawPlayer { status: Status::Ready, overall: one, solo: one, ships: HashMap::from([(low.to_string(), one)]), ..RawPlayer::new("Cryaday") };
        let v = player_view(raw, ship, false, &catalog, &expected);
        // the old rule: the account's raw ratios as the prior
        assert!(rating::pr(rating::Ratios { damage: 5.27, frags: 8.9, wins: 2.0 }) > 9_000.0);
        let score = v.score.unwrap();
        assert!((score - 1150.0).abs() < 50.0, "{score}");
        assert!(v.flags.novice && !v.flags.reroll && !v.flags.low_tier_monster);
        assert_eq!(v.overall.as_ref().unwrap().win_rate, 100.0); // shown as it is
        let wr = crate::win::token(&v, true).vals["wr"].unwrap();
        assert!((wr - 1100.0 / 21.0).abs() < 1e-9, "{wr}"); // 1 win + 10 of 20 average battles
    }

    #[test]
    fn marks() {
        let catalog = Catalog::load(None);
        let (t2, t5, t8, t9) = ("3768465392", "3545183952", "3248404240", "3247387984"); // Smith, HSF Hiei, Statenland, Cordillera
        let expected: ExpectedMap = [t2, t5, t8, t9].iter().map(|id| (id.to_string(), Expected { damage: 30_000.0, frags: 0.7, win_rate: 50.0 })).collect();
        let c = |battles: u64, wins: u64, ratio: f64| Combat { battles, wins, damage: (battles as f64 * ratio * 30_000.0) as u64, frags: battles, survived: battles / 3 };
        let flags = |ships: Vec<(&str, Combat)>, solo: Combat, sail: &str| {
            let overall = ships.iter().fold(Combat::default(), |a, (_, s)| Combat { battles: a.battles + s.battles, wins: a.wins + s.wins, damage: a.damage + s.damage, frags: a.frags + s.frags, survived: a.survived + s.survived });
            let ships = ships.into_iter().map(|(id, s)| (id.to_string(), s)).collect();
            let raw = RawPlayer { status: Status::Ready, overall, solo, ships, ..RawPlayer::new("x") };
            let f = player_view(raw, catalog.get(sail), false, &catalog, &expected).flags;
            (f.novice, f.reroll, f.low_tier_monster)
        };
        // 101 strong battles at tiers 2 and 5, five weak ones at tier 8: a monster in a tier 9; in a tier 5 nothing, as
        // tier 5+ alone (41 battles, 21 won) is no reroll
        let monster = vec![(t2, c(65, 45, 2.0)), (t5, c(36, 20, 1.8)), (t8, c(5, 1, 0.6))];
        assert_eq!(flags(monster.clone(), Combat::default(), t9), (false, false, true));
        assert_eq!(flags(monster, Combat::default(), t5), (false, false, false));
        // big damage down there but more lost than won: not a monster
        let loser = vec![(t2, c(65, 30, 3.0)), (t5, c(36, 15, 3.0)), (t8, c(5, 1, 0.6))];
        assert_eq!(flags(loser, Combat::default(), t9), (false, false, false));
        // 150 battles, strong from tier 5 up: a reroll, whatever the ship; with a bad solo record, nothing
        let reroll = vec![(t2, c(30, 15, 1.0)), (t5, c(60, 36, 1.6)), (t8, c(60, 36, 1.6))];
        assert_eq!(flags(reroll.clone(), Combat::default(), t9), (false, true, false));
        assert_eq!(flags(reroll, Combat { battles: 40, wins: 18, ..Default::default() }, t9), (false, false, false));
    }

    #[test]
    fn division_parts_and_the_whitelist() {
        let c = |battles: u64, wins: u64| Combat { battles, wins, ..Default::default() };
        // 1,000 battles, 400 solo at 45 %, 600 in divisions at 60 %
        assert!(division_part(c(1000, 540), c(400, 180)));
        // the same solo, divisions only 7 points better; too few division battles; too small a share; solo at 50 %
        assert!(!division_part(c(1000, 492), c(400, 180)));
        assert!(!division_part(c(650, 330), c(400, 180)));
        assert!(!division_part(c(4000, 1950), c(3000, 1350)));
        assert!(!division_part(c(1000, 560), c(400, 200)));
        // the sheet's first, TGLA; an id not on it
        assert!(super_boss(2033246478) && !super_boss(2000000001));
        // _Saki taken off the list (2026-12-19), and kept off if the list is made again
        assert!(!super_boss(2007854337));
        // on the list with a hidden profile: still marked
        let catalog = Catalog::load(None);
        let raw = RawPlayer { account_id: Some("2033246478".into()), status: Status::Hidden, ..RawPlayer::new("TGLA") };
        assert!(player_view(raw, catalog.get("3248404240"), false, &catalog, &ExpectedMap::new()).flags.super_boss);
    }

    #[test]
    fn afk_bot_flag() {
        let catalog = Catalog::load(None);
        let ship = catalog.get("3248404240");
        let mut ships = HashMap::new();
        // 1700 games at 7k damage against 50k expected, 38% wins
        ships.insert(ship.id.clone(), Combat { battles: 1700, wins: 646, damage: 1700 * 7_000, frags: 100, survived: 300 });
        let mut expected = ExpectedMap::new();
        expected.insert(ship.id.clone(), Expected { damage: 50_000.0, frags: 0.8, win_rate: 50.0 });
        let raw = RawPlayer {
            account_id: Some("2".into()),
            status: Status::Ready,
            overall: Combat { battles: 1700, wins: 646, damage: 1700 * 7_000, frags: 100, survived: 300 },
            solo: Combat { battles: 1700, wins: 646, ..Default::default() },
            ships,
            ..RawPlayer::new("farm")
        };
        let flags = player_view(raw, ship, false, &catalog, &expected).flags;
        assert!(flags.afk_bot && flags.afk_account);
    }

    /// Real accounts of 2026-12-10: (battles, damage ratio, survival %) on the ship they were sailing, and the
    /// account's damage ratio, reached here with a second ship. Only Zieten's captain meets the account-wide rule.
    /// The last case is made up: a bad start on a new ship by someone who plays the others well.
    #[test]
    fn afk_bot_by_the_ship_being_sailed() {
        let catalog = Catalog::load(None);
        let ship = catalog.get("3248404240");
        let mut expected = ExpectedMap::new();
        for id in [&ship.id, "other"] {
            expected.insert(id.to_string(), Expected { damage: 100_000.0, frags: 0.8, win_rate: 50.0 });
        }
        let cases = [
            ("kevinnet, Bismarck '41", 609, 0.13, 4, 0.49, true),
            ("dahelvguan127, Coronel Bolognesi", 350, 0.05, 2, 0.40, true),
            ("2302711995, Narai", 9, 0.13, 0, 0.46, true),
            ("3353466187, Alsace", 1, 0.14, 0, 0.86, false), // a new player's single bad game
            ("BlueGirlBeer", 29, 0.16, 55, 0.63, false),
            ("AAALiuGuang, Zieten", 168, 0.11, 3, 0.20, true),
            ("made up", 19, 0.1, 0, 0.6, false),
        ];
        for (who, battles, ratio, survival, account, flagged) in cases {
            let here = Combat { battles, wins: battles * 2 / 5, damage: (battles as f64 * ratio * 100_000.0) as u64, frags: 0, survived: battles * survival / 100 };
            // enough battles elsewhere to bring the account to its ratio
            let n = 20 * battles;
            let damage = ((battles + n) as f64 * account * 100_000.0) as u64 - here.damage;
            let other = Combat { battles: n, wins: n * 2 / 5, damage, frags: 0, survived: n / 3 };
            let overall = Combat { battles: battles + n, wins: here.wins + other.wins, damage: here.damage + other.damage, frags: 0, survived: here.survived + other.survived };
            let raw = RawPlayer { status: Status::Ready, overall, ships: HashMap::from([(ship.id.clone(), here), ("other".to_string(), other)]), ..RawPlayer::new(who) };
            let flags = player_view(raw, ship.clone(), false, &catalog, &expected).flags;
            assert_eq!((flags.afk_bot, flags.afk_account), (flagged, who.starts_with("AAA")), "{who}");
        }
    }

    #[test]
    fn audit_u18_6_win_rate_prior_ignores_low_tiers() {
        let catalog = Catalog::load(None);
        let (t2, t5, t8, t10) = ("3768465392", "3545183952", "3248404240", "4276041424"); // Smith, HSF Hiei, Statenland, Yamato
        let e = Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 };
        let expected: ExpectedMap = [t2, t5, t8, t10].iter().map(|id| (id.to_string(), e)).collect();
        let c = |battles: u64, wins: u64, ratio: f64| Combat { battles, wins, damage: (battles as f64 * ratio * 50_000.0) as u64, frags: (battles as f64 * ratio) as u64, survived: battles / 2 };
        let ships = HashMap::from([(t2.to_string(), c(500, 340, 1.5)), (t5.to_string(), c(500, 340, 1.5)), (t8.to_string(), c(10, 4, 1.0))]);
        let overall = Combat { battles: 1010, wins: 684, damage: 1010 * 50_000, frags: 1010, survived: 505 };
        let solo = Combat { battles: 600, wins: 408, ..Default::default() };
        let raw = RawPlayer { status: Status::Ready, overall, solo, ships, ..RawPlayer::new("monster") };
        let v = player_view(raw, catalog.get(t10), false, &catalog, &expected);
        assert!(v.flags.low_tier_monster);
        let wr_adj = v.ship_stats.as_ref().unwrap().win_rate_adj.unwrap();
        assert!(wr_adj < 50.0, "win_rate_adj={wr_adj}");
        assert!(v.score.unwrap() < 1150.0, "score={:?}", v.score);

        // Solo preference stays intact when all counted ships are near the sailed ship's tier.
        let high_ships = HashMap::from([(t8.to_string(), c(1000, 625, 1.0))]);
        let raw_solo = RawPlayer {
            status: Status::Ready,
            overall: Combat { battles: 1000, wins: 625, damage: 1000 * 50_000, frags: 1000, survived: 500 },
            solo: Combat { battles: 500, wins: 275, ..Default::default() },
            ships: high_ships,
            ..RawPlayer::new("solo_pref")
        };
        let v_solo = player_view(raw_solo, catalog.get(t10), false, &catalog, &expected);
        let wr_solo = v_solo.ship_stats.as_ref().unwrap().win_rate_adj.unwrap();
        assert!((wr_solo - rating::padded_win_rate(275.0, 500)).abs() < 1e-9, "wr_solo={wr_solo}");
    }

    #[test]
    fn prior_win_rate_counts_ships_without_expected_values() {
        let catalog = Catalog::load(None);
        let (t2, t5, t8, t10) = ("3768465392", "3545183952", "3248404240", "4276041424"); // Smith, HSF Hiei, Statenland, Yamato
        let e = Expected { damage: 50_000.0, frags: 1.0, win_rate: 50.0 };
        let c = |battles: u64, wins: u64| Combat { battles, wins, damage: battles * 50_000, frags: battles, survived: battles / 2 };

        // Case 1: high-tier ships without expected values (e.g. Lesta/new ships) must count in prior_win_rate like base_wr.
        let expected_high_missing: ExpectedMap = [t2, t10].iter().map(|id| (id.to_string(), e)).collect();
        let raw_high = RawPlayer {
            status: Status::Ready,
            overall: c(1100, 620),
            solo: c(1100, 620),
            ships: HashMap::from([(t2.to_string(), c(100, 70)), (t8.to_string(), c(1000, 550))]),
            ..RawPlayer::new("lesta_high")
        };
        let v_high = player_view(raw_high, catalog.get(t10), false, &catalog, &expected_high_missing);
        let wr_high = v_high.ship_stats.as_ref().unwrap().win_rate_adj.unwrap();
        assert!((wr_high - rating::padded_win_rate(550.0, 1000)).abs() < 1e-9, "wr_high={wr_high}");

        // Case 2: low-tier ships without expected values must still have their low-tier inflation removed.
        let expected_low_missing: ExpectedMap = [t8, t10].iter().map(|id| (id.to_string(), e)).collect();
        let raw_low = RawPlayer {
            status: Status::Ready,
            overall: c(510, 354),
            solo: c(510, 354),
            ships: HashMap::from([(t2.to_string(), c(250, 175)), (t5.to_string(), c(250, 175)), (t8.to_string(), c(10, 4))]),
            ..RawPlayer::new("unexpected_low")
        };
        let v_low = player_view(raw_low.clone(), catalog.get(t10), false, &catalog, &expected_low_missing);
        let wr_low = v_low.ship_stats.as_ref().unwrap().win_rate_adj.unwrap();
        assert!((wr_low - rating::padded_win_rate(4.0, 10)).abs() < 1e-9, "wr_low={wr_low}");

        // Case 3: unknown ship tier leaves base_wr unchanged.
        let unknown_t10 = Ship { tier: 0, ..catalog.get(t10) };
        let v_unk = player_view(raw_low, unknown_t10, false, &catalog, &expected_low_missing);
        let wr_unk = v_unk.ship_stats.as_ref().unwrap().win_rate_adj.unwrap();
        assert!((wr_unk - rating::padded_win_rate(354.0, 510)).abs() < 1e-9, "wr_unk={wr_unk}");
    }

    #[test]
    fn audit_s18_c5_player_view_reroll_does_not_overflow_on_large_ship_counts() {
        let ship_id = "4276041424"; // Yamato (tier 10)
        let pvp = Combat { battles: 100, wins: 60, damage: 5_000_000, frags: 100, survived: 40 };
        let big = Combat {
            battles: u64::MAX - 10,
            wins: u64::MAX - 20,
            damage: u64::MAX,
            frags: u64::MAX,
            survived: u64::MAX - 20,
        };
        let stats = relay_proto::Stats {
            account: relay_proto::Account { pvp, ..Default::default() },
            ships: [(ship_id.to_string(), big)].into_iter().collect(),
        };
        assert!(crate::relay::plausible_stats(&stats));

        let raw = RawPlayer { status: Status::Ready, overall: pvp, ships: stats.ships, ..RawPlayer::new("overflow") };
        let catalog = Catalog::load(None);
        let expected = ExpectedMap::from([(
            ship_id.to_string(),
            Expected { damage: 50_000.0, frags: 0.35, win_rate: 50.0 },
        )]);
        let v = player_view(raw, catalog.get(ship_id), false, &catalog, &expected);
        assert!(v.flags.reroll, "near-u64::MAX ship counts must neither panic nor wrap to false");
    }
}
