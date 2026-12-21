//! What vortex and the clans portal answer, read into the records both sides use. Moved here from
//! radar-core's `fetch/parse.rs` so the client, a verifying client and the server read an answer the same way.
use crate::{Account, Combat, Ships};
use radar_model_sys::{ClanInfo, DeepStats, PlayerClan};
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

/// Non-hidden account object with a non-empty string `name` and a JSON object `statistics` that omits `pvp`
/// (measured 2026-12-19: Vortex omits `statistics.pvp` for an existing account with zero random battles).
pub fn is_zero_pvp_account(account: &Value) -> bool {
    !is_hidden(account)
        && account.get("name").and_then(Value::as_str).is_some_and(|s| !s.is_empty())
        && account.get("statistics").and_then(Value::as_object).is_some_and(|s| !s.contains_key("pvp"))
}

/// Vortex `data[id]` or WG `account/info` `data[id]`.
pub fn parse_deep(account: &Value) -> Option<DeepStats> {
    if account.is_null() || account["deleted"].as_bool() == Some(true) {
        return None;
    }
    let stats = &account["statistics"];
    let created_at = stats["basic"]["created_at"].as_i64().or_else(|| account["created_at"].as_i64()).or_else(|| account["created_at"].as_f64().map(|x| x as i64));
    if is_hidden(account) || (!stats["pvp"].is_object() && !is_zero_pvp_account(account)) {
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
        rank_damage: rank["damage_dealt"].as_u64(),
    })
}

/// `data[id]` of vortex `/{id}/ships/pvp/`; None when it is not a list of ships.
pub fn parse_vortex_ships(v: &Value) -> Option<Ships> {
    Some(v["statistics"].as_object()?.iter().map(|(id, ship)| (id.clone(), parse_combat(&ship["pvp"]))).filter(|(_, c)| c.battles > 0).collect())
}

/// Civil date-time to Unix seconds (Howard Hinnant's `days_from_civil`); no range checks.
fn civil_unix(y: i64, m: i64, d: i64, hh: i64, mm: i64, ss: i64) -> i64 {
    let y = y - i64::from(m <= 2);
    let (era, yoe) = (y.div_euclid(400), y.rem_euclid(400));
    let doy = (153 * (m + if m > 2 { -3 } else { 9 }) + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    days * 86_400 + hh * 3600 + mm * 60 + ss
}

/// Civil date-time `YYYY-MM-DDTHH:MM:SS...` to Unix seconds.
pub fn parse_iso_unix(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    Some(civil_unix(num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?))
}

/// Vortex `accounts/{id}/clans/`: `None` unless `v` is a non-error JSON object whose `data` object carries
pub fn parse_vortex_clan_checked(v: &Value) -> Option<PlayerClan> {
    if !v.is_object() || v["status"].as_str() == Some("error") {
        return None;
    }
    let d = v.get("data")?.as_object()?;
    let raw_id = d.get("clan_id")?;
    if raw_id.is_null() {
        return Some(PlayerClan::default());
    }
    let id = raw_id
        .as_i64()
        .filter(|&id| u64::try_from(id).is_ok_and(crate::check::valid_account_id))?;
    let joined_at = d
        .get("joined_at")
        .and_then(|j| j.as_i64().or_else(|| j.as_str().and_then(parse_iso_unix)));
    Some(PlayerClan {
        clan_id: Some(id),
        tag: d
            .get("clan")
            .and_then(|c| c.get("tag"))
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
            .map(str::to_owned),
        role: d.get("role").and_then(Value::as_str).map(str::to_owned),
        joined_at,
    })
}

/// Vortex `accounts/{id}/clans/` (infallible wrapper; returns `PlayerClan::default()` when invalid).
pub fn parse_vortex_clan(v: &Value) -> PlayerClan {
    parse_vortex_clan_checked(v).unwrap_or_default()
}

/// WG clans portal `clanbase/<id>/claninfo/`.
pub fn parse_clan_info(clan_id: i64, v: &Value) -> Option<ClanInfo> {
    if !v.is_object() || v["status"].as_str() == Some("error") {
        return None;
    }
    let cv = v.get("clanview").filter(|cv| cv.is_object())?;
    let (wl, mx) = (&cv["wows_ladder"], &cv["wows_ladder"]["max_position"]);
    let info = ClanInfo {
        clan_id,
        tag: cv["clan"]["tag"].as_str().filter(|s| !s.trim().is_empty()).map(str::to_owned),
        league: wl["league"].as_i64(),
        division: wl["division"].as_i64(),
        public_rating: wl["public_rating"].as_f64(),
        max_league: mx["league"].as_i64(),
        max_division: mx["division"].as_i64(),
        max_public_rating: mx["public_rating"].as_f64(),
    };
    let has_data = info.tag.is_some()
        || info.league.is_some()
        || info.division.is_some()
        || info.public_rating.is_some()
        || info.max_league.is_some()
        || info.max_division.is_some()
        || info.max_public_rating.is_some();
    has_data.then_some(info)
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
        if stats["pvp"].is_object() {
            Some(Account {
                hidden: false,
                pvp: parse_combat(&stats["pvp"]),
                solo: parse_combat(&stats["pvp_solo"]),
                karma: karma_of(account),
                base_xp: stats["pvp"]["original_exp"].as_u64(),
                deep: parse_deep(account),
                last_battle: stats["basic"]["last_battle_time"].as_u64(),
            })
        } else if is_zero_pvp_account(account) {
            Some(Account {
                hidden: false,
                karma: karma_of(account),
                deep: parse_deep(account),
                last_battle: stats["basic"]["last_battle_time"].as_u64(),
                ..Default::default()
            })
        } else {
            None
        }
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

    #[test]
    fn vortex_clan() {
        let iso = parse_vortex_clan(&serde_json::json!({"data": {"clan_id": 42, "role": "private", "joined_at": "2024-01-01T00:00:00+00:00", "clan": {"tag": "TAG"}}}));
        assert_eq!(iso, PlayerClan { clan_id: Some(42), tag: Some("TAG".into()), role: Some("private".into()), joined_at: Some(1_704_067_200) });
        let num = parse_vortex_clan(&serde_json::json!({"data": {"clan_id": 42, "role": "commander", "joined_at": 1_700_000_000, "clan": {"tag": ""}}}));
        assert_eq!(num, PlayerClan { clan_id: Some(42), tag: None, role: Some("commander".into()), joined_at: Some(1_700_000_000) });
        let none = parse_vortex_clan(&serde_json::json!({"data": {"clan_id": null, "role": null, "joined_at": null, "clan": {}}}));
        assert_eq!(none, PlayerClan::default());

        let max_id = crate::check::MAX_ACCOUNT_ID as i64;
        assert_eq!(parse_vortex_clan_checked(&serde_json::json!({"status": "ok", "data": {"clan_id": 1}})), Some(PlayerClan { clan_id: Some(1), ..Default::default() }));
        assert_eq!(parse_vortex_clan_checked(&serde_json::json!({"status": "ok", "data": {"clan_id": max_id}})), Some(PlayerClan { clan_id: Some(max_id), ..Default::default() }));
        assert_eq!(parse_vortex_clan_checked(&serde_json::json!({"status": "ok", "data": {"clan_id": null, "clan": {"tag": "IGNORED"}}})), Some(PlayerClan::default()));
        for bad in [
            serde_json::json!({"status": "ok", "data": {}}),
            serde_json::json!({"status": "ok", "data": {"clan_id": "42"}}),
            serde_json::json!({"status": "ok", "data": {"clan_id": false}}),
            serde_json::json!({"status": "ok", "data": {"clan_id": {}}}),
            serde_json::json!({"status": "ok", "data": {"clan_id": []}}),
            serde_json::json!({"status": "ok", "data": {"clan_id": 42.5}}),
            serde_json::json!({"status": "ok", "data": {"clan_id": 0}}),
            serde_json::json!({"status": "ok", "data": {"clan_id": -1}}),
            serde_json::json!({"status": "ok", "data": {"clan_id": max_id + 1}}),
            serde_json::json!({"status": "error", "data": {"clan_id": null}}),
            serde_json::json!({"status": "error", "data": {"clan_id": 42}}),
            Value::Null,
            serde_json::json!([]),
        ] {
            assert_eq!(parse_vortex_clan_checked(&bad), None, "must reject {bad}");
        }
    }

    #[test]
    #[ignore = "release gate p20-5"]
    fn audit_p20_empty_clanview_is_not_a_ladder() {
        for cv in [serde_json::json!({}), serde_json::json!({"clan":{"tag":" "},"wows_ladder":{}})] {
            assert!(parse_clan_info(42, &serde_json::json!({"clanview": cv})).is_none());
        }
        for cv in [serde_json::json!({"clan":{"tag":"ABC"}}), serde_json::json!({"wows_ladder":{"max_position":{"league":0}}})] {
            assert!(parse_clan_info(42, &serde_json::json!({"clanview": cv})).is_some());
        }
    }

    #[test]
    fn clan_info_validation() {
        for bad in [
            serde_json::json!({"clanview": null}),
            serde_json::json!({"clanview": []}),
            serde_json::json!({"clanview": "bad"}),
            serde_json::json!({"status": "error", "clanview": {"clan": {"tag": "TAG"}}}),
            Value::Null,
            serde_json::json!([]),
        ] {
            assert_eq!(parse_clan_info(42, &bad), None, "must reject {bad}");
        }
        let ok = parse_clan_info(42, &serde_json::json!({"clanview": {"clan": {"tag": "TAG"}, "wows_ladder": {"league": 1}}})).unwrap();
        assert_eq!((ok.clan_id, ok.tag.as_deref(), ok.league), (42, Some("TAG"), Some(1)));
    }

    #[test]
    fn zero_battle_account_without_pvp_reads_as_zero_and_malformed_shapes_stay_none() {
        let zero_json = serde_json::json!({
            "statistics": {
                "mastery_sign": "…",
                "mark_of_excellence": {"personal": {}, "division": {}}
            },
            "name": "Player_9235170860",
            "created_at": 1_718_576_136.0,
            "activated_at": 1_718_576_136.0,
            "visibility_settings": false
        });
        let a = Account::from_vortex(&zero_json).expect("zero-battle account without statistics.pvp must parse");
        assert!(!a.hidden);
        assert_eq!(a.pvp, Combat::default());
        assert_eq!(a.solo, Combat::default());
        assert_eq!(a.base_xp, None);
        assert_eq!(a.deep, Some(DeepStats { created_at: Some(1_718_576_136), has_pvp: true, ..Default::default() }));
        assert!(crate::check::sound(&crate::Stats { account: a, ships: crate::Ships::new() }));

        for bad in [
            serde_json::json!({"name": "Player_1"}),
            serde_json::json!({"name": "Player_1", "statistics": null}),
            serde_json::json!({"name": "Player_1", "statistics": []}),
            serde_json::json!({"statistics": {}}),
            serde_json::json!({"name": null, "statistics": {}}),
            serde_json::json!({"name": "", "statistics": {}}),
            serde_json::json!({"name": "Player_1", "statistics": {"pvp": null}}),
            serde_json::json!({"name": "Player_1", "statistics": {"pvp": []}}),
            serde_json::json!({"name": "Player_1", "statistics": {"pvp": 0}}),
        ] {
            assert!(Account::from_vortex(&bad).is_none(), "must reject {bad}");
        }

        let hidden = Account::from_vortex(&serde_json::json!({"name": "Player_1", "hidden_profile": true, "created_at": 100})).unwrap();
        assert!(hidden.hidden);
        assert_eq!(hidden.deep.map(|d| (d.has_pvp, d.created_at)), Some((false, Some(100))));
    }

    #[test]
    fn parse_deep_reads_rank_damage_and_preserves_legacy_serde() {
        let v = serde_json::json!({
            "statistics": {
                "pvp": {"battles_count": 20, "wins": 10},
                "rank_solo": {"battles_count": 12, "wins": 7, "premium_exp": 18000, "damage_dealt": 720000}
            }
        });
        let d = parse_deep(&v).unwrap();
        assert_eq!((d.rank_battles, d.rank_wins, d.rank_xp, d.rank_damage), (12, 7, 18000, Some(720_000)));
        let mut legacy_val = serde_json::to_value(DeepStats { has_pvp: true, rank_battles: 5, ..Default::default() }).unwrap();
        legacy_val.as_object_mut().unwrap().remove("rank_damage");
        let legacy: DeepStats = serde_json::from_value(legacy_val).unwrap();
        assert_eq!(legacy.rank_damage, None);
    }
}
