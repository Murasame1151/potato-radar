//! What vortex and the clans portal answer, read into the records both sides use. Moved here from
//! radar-core's `fetch/parse.rs` so the client, a verifying client and the server read an answer the same way.
use crate::{Account, Combat, Ships};
use radar_model_sys::{ClanInfo, DeepStats};
use serde_json::Value;

/// `v[a]`, else `v[b]`: WG and vortex name the same number differently.
fn u64_of(v: &Value, a: &str, b: &str) -> u64 {
    v[a].as_u64().or_else(|| v[b].as_u64()).unwrap_or(0)
}

/// WG names (`battles`, `survived_battles`) and vortex names (`battles_count`, `survived`).
pub fn parse_combat(v: &Value) -> Combat {
    let n = |a, b| u64_of(v, a, b);
    let c = Combat { battles: n("battles", "battles_count"), wins: n("wins", "wins"), damage: n("damage_dealt", "damage_dealt"), frags: n("frags", "frags"), survived: n("survived_battles", "survived") };
    // ApeRadar rejects impossible records instead of showing them.
    if c.wins > c.battles || c.survived > c.battles { Combat::default() } else { c }
}

pub fn is_hidden(account: &Value) -> bool {
    account["hidden_profile"].as_bool() == Some(true)
}

pub fn karma_of(account: &Value) -> Option<i64> {
    account["statistics"]["basic"]["karma"].as_i64()
}

/// Vortex `data[id]` or WG `account/info` `data[id]`.
pub fn parse_deep(account: &Value) -> Option<DeepStats> {
    if account.is_null() || account["deleted"].as_bool() == Some(true) {
        return None;
    }
    let stats = &account["statistics"];
    let created_at = stats["basic"]["created_at"].as_i64().or_else(|| account["created_at"].as_i64()).or_else(|| account["created_at"].as_f64().map(|x| x as i64));
    if is_hidden(account) || !stats["pvp"].is_object() {
        return (created_at.is_some() || is_hidden(account)).then(|| DeepStats { created_at, has_pvp: false, ..Default::default() });
    }
    let (pvp, rank, club, div2, div3) = (&stats["pvp"], &stats["rank_solo"], &stats["club"], &stats["pvp_div2"], &stats["pvp_div3"]);
    let main_hits = pvp["main_battery"]["hits"].as_u64().or_else(|| pvp["hits_by_main"].as_u64()).or_else(|| pvp["main_hits"].as_u64()).unwrap_or(0);
    let main_shots = pvp["main_battery"]["shots"].as_u64().or_else(|| pvp["shots_by_main"].as_u64()).or_else(|| pvp["main_shots"].as_u64()).unwrap_or(0);
    Some(DeepStats {
        created_at,
        has_pvp: true,
        pvp_battles: u64_of(pvp, "battles", "battles_count"),
        pvp_xp: u64_of(pvp, "xp", "premium_exp"),
        damage_scouting: u64_of(pvp, "damage_scouting", "scouting_damage"),
        art_agro: pvp["art_agro"].as_u64().unwrap_or(0),
        torpedo_agro: u64_of(pvp, "torpedo_agro", "tpd_agro"),
        capture_points: pvp["capture_points"].as_u64().unwrap_or(0),
        dropped_capture_points: pvp["dropped_capture_points"].as_u64().unwrap_or(0),
        main_hits,
        main_shots,
        rank_battles: u64_of(rank, "battles", "battles_count"),
        rank_wins: rank["wins"].as_u64().unwrap_or(0),
        rank_xp: u64_of(rank, "xp", "premium_exp"),
        club_battles: u64_of(club, "battles", "battles_count"),
        club_wins: club["wins"].as_u64().unwrap_or(0),
        div2_battles: u64_of(div2, "battles", "battles_count"),
        div2_wins: div2["wins"].as_u64().unwrap_or(0),
        div3_battles: u64_of(div3, "battles", "battles_count"),
        div3_wins: div3["wins"].as_u64().unwrap_or(0),
    })
}

/// `data[id]` of vortex `/{id}/ships/pvp/`; None when it is not a list of ships.
pub fn parse_vortex_ships(v: &Value) -> Option<Ships> {
    Some(v["statistics"].as_object()?.iter().map(|(id, ship)| (id.clone(), parse_combat(&ship["pvp"]))).filter(|(_, c)| c.battles > 0).collect())
}

/// WG clans portal `clanbase/<id>/claninfo/`.
pub fn parse_clan_info(clan_id: i64, v: &Value) -> Option<ClanInfo> {
    let cv = v.get("clanview")?;
    let (wl, mx) = (&cv["wows_ladder"], &cv["wows_ladder"]["max_position"]);
    Some(ClanInfo {
        clan_id,
        tag: cv["clan"]["tag"].as_str().filter(|s| !s.is_empty()).map(str::to_owned),
        league: wl["league"].as_i64(),
        division: wl["division"].as_i64(),
        public_rating: wl["public_rating"].as_f64(),
        max_league: mx["league"].as_i64(),
        max_division: mx["division"].as_i64(),
        max_public_rating: mx["public_rating"].as_f64(),
    })
}

impl Account {
    /// Vortex `/{id}/`'s `data[id]`, everything the cache keeps of it (karma and deep stats always: whoever reads the
    /// record decides what to use). None when it is no answer about the player's stats.
    pub fn from_vortex(account: &Value) -> Option<Account> {
        if is_hidden(account) {
            // the deep stats of a hidden profile say only that (radar-core's read_account keeps the same)
            return Some(Account { hidden: true, deep: parse_deep(account), ..Default::default() });
        }
        let stats = &account["statistics"];
        stats["pvp"].is_object().then(|| Account {
            hidden: false,
            pvp: parse_combat(&stats["pvp"]),
            solo: parse_combat(&stats["pvp_solo"]),
            karma: karma_of(account),
            base_xp: stats["pvp"]["original_exp"].as_u64(),
            deep: parse_deep(account),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn combat() {
        let c = parse_combat(&serde_json::json!({"battles": 10, "wins": 6, "damage_dealt": 500000, "frags": 8, "survived_battles": 4}));
        assert_eq!((c.battles, c.wins, c.survived), (10, 6, 4));
        let v = parse_combat(&serde_json::json!({"battles_count": 3, "wins": 2, "survived": 1}));
        assert_eq!((v.battles, v.survived), (3, 1));
        assert_eq!(parse_combat(&serde_json::json!({"battles": 1, "wins": 5})), Combat::default());
    }

    #[test]
    fn an_account_record() {
        let a = Account::from_vortex(&serde_json::json!({"statistics": {"basic": {"karma": 12, "created_at": 5}, "pvp": {"battles_count": 45, "wins": 23, "original_exp": 45900, "premium_exp": 81000}, "pvp_solo": {"battles_count": 40, "wins": 20}}})).unwrap();
        assert_eq!((a.hidden, a.pvp.battles, a.solo.wins, a.karma, a.base_xp), (false, 45, 20, Some(12), Some(45900)));
        assert_eq!(a.deep.map(|d| (d.pvp_battles, d.pvp_xp, d.created_at)), Some((45, 81000, Some(5))));
        assert!(Account::from_vortex(&serde_json::json!({"name": "x", "hidden_profile": true})).unwrap().hidden);
        assert!(Account::from_vortex(&Value::Null).is_none());
    }
}
