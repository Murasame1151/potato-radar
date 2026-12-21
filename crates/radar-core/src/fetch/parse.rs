//! What the services answer, read into the types of `fetch`.
// moved to relay-proto, which the client, a verifier and the server all read vortex with
pub use relay_proto::vortex::{is_hidden, karma_of, parse_clan_info, parse_combat, parse_deep, parse_iso_unix, parse_vortex_clan, parse_vortex_ships};
use super::{Combat, PlayerClan, Recent, RecentMode, RecentWindow, ShipModes};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;

fn joined_at(v: &Value) -> Option<i64> {
    v["joined_at"].as_i64().or_else(|| v["joined_at"].as_str().and_then(parse_iso_unix))
}

/// WG `clans/accountinfo/` `data[id]`.
pub fn parse_wg_clan_account(v: &Value) -> PlayerClan {
    PlayerClan { clan_id: v["clan_id"].as_i64(), tag: None, role: v["role"].as_str().map(str::to_owned), joined_at: joined_at(v) }
}

/// WG `ships/stats` `data[id]` array -> per-ship combat stats.
pub fn parse_wg_ships(v: &Value) -> HashMap<String, Combat> {
    v.as_array().into_iter().flatten().filter_map(|s| Some((s["ship_id"].as_u64()?.to_string(), parse_combat(&s["pvp"])))).filter(|(_, c)| c.battles > 0).collect()
}

/// account/list: lower-case name -> account id.
pub(super) fn parse_ids(v: &Value) -> HashMap<String, String> {
    v["data"].as_array().into_iter().flatten().filter_map(|p| Some((p["nickname"].as_str()?.to_lowercase(), p["account_id"].as_u64()?.to_string()))).collect()
}

/// Vortex `search/{name}/`: the id of the one entry with exactly this name, whatever its case; None when there is
/// none. The answer stops at 20 entries, but the exact name comes first.
pub(super) fn parse_search(v: &Value, name: &str) -> Result<Option<String>> {
    let found = v["data"].as_array().context("战绩服务返回了未知内容")?;
    let hit = found.iter().find(|p| p["name"].as_str().is_some_and(|n| n.eq_ignore_ascii_case(name)));
    Ok(hit.and_then(|p| p["spa_id"].as_u64()).map(|id| id.to_string()))
}

pub(super) fn parse_recent(v: &Value) -> Option<Recent> {
    if v["code"].as_i64() != Some(200) {
        return None;
    }
    let active_days = v["data"]["recentInfo"].as_array().map_or(0, |d| d.len() as u32);
    let cap = 200 * u64::from(active_days.max(1));
    let list = &v["data"]["battleTypeInfoList"];
    // Reject the entire record if any mode reports career-scale battle counts for a single active day.
    if ["PVP", "PVP_SOLO", "RANK_SOLO"]
        .iter()
        .any(|k| list[k]["battleInfo"]["battleInfo"]["battle"].as_u64().unwrap_or(0) > cap)
    {
        return None;
    }
    let days = 7;
    let read_mode = |key: &str, require_true: bool| -> Option<(RecentMode, Option<f64>)> {
        let m = &list[key];
        if require_true && m["battle"].as_bool() != Some(true) {
            return None;
        }
        if !require_true && m["battle"].as_bool() == Some(false) {
            return None;
        }
        let b = m["battleInfo"]["battleInfo"]["battle"].as_u64().unwrap_or(0);
        if b == 0 {
            return None;
        }
        let avg = &m["battleInfo"]["avgInfo"];
        let win_rate = avg["win"]
            .as_f64()
            .or_else(|| m["battleInfo"]["battleInfo"]["wins"].as_u64().map(|w| 100.0 * w as f64 / b as f64))
            .unwrap_or(0.0);
        let avg_damage = avg["damage"]
            .as_f64()
            .or_else(|| m["battleInfo"]["battleInfo"]["damageDealt"].as_u64().map(|d| d as f64 / b as f64));
        let pr = m["prInfo"]["value"].as_f64().filter(|p| *p > 0.0);
        Some((RecentMode { battles: b, win_rate, avg_damage, avg_xp: None }, pr))
    };
    let pvp = read_mode("PVP", true);
    let solo = read_mode("PVP_SOLO", false).map(|(m, _)| m);
    let rank = read_mode("RANK_SOLO", false).map(|(m, _)| m);
    if pvp.is_none() && solo.is_none() && rank.is_none() {
        return None;
    }
    let (pvp_mode, pr) = pvp.unwrap_or_default();
    let avg_damage = pvp_mode.avg_damage.unwrap_or(0.0);
    let week = RecentWindow {
        days,
        pvp: pvp_mode.clone(),
        pr,
        solo: solo.clone(),
        rank: rank.clone(),
        ..Default::default()
    };
    Some(Recent {
        days,
        battles: pvp_mode.battles,
        win_rate: pvp_mode.win_rate,
        avg_damage,
        pr,
        solo,
        rank,
        week: Some(week),
        month: None,
        ships: HashMap::new(),
    })
}

/// Parses Vortex `/{id}/ships/{ship_id}/` or `/{id}/ships/` summary for one ship's division & ranked totals.
pub(super) fn parse_vortex_ship_modes(v: &Value, id: &str, ship_id: &str) -> Option<ShipModes> {
    if v["status"].as_str() == Some("error") {
        return None;
    }
    let player = &v["data"][id];
    if player.is_null() || is_hidden(player) {
        return None;
    }
    let stats = player["statistics"].as_object()?;
    let ship = stats.get(ship_id)?;
    let has_mode = ["pvp_solo", "pvp_div2", "pvp_div3", "rank_solo"]
        .iter()
        .any(|k| ship.get(*k).is_some_and(Value::is_object));
    if !has_mode {
        return None;
    }
    let rank = parse_combat(&ship["rank_solo"]);
    Some(ShipModes {
        solo: parse_combat(&ship["pvp_solo"]),
        div2: parse_combat(&ship["pvp_div2"]),
        div3: parse_combat(&ship["pvp_div3"]),
        rank: (rank.battles > 0).then_some(rank),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::{Options, RawPlayer, Status};
    use crate::plan_a::Mode;

    const ACCOUNT: &str = r#"{"status":"ok","data":{"7":{"name":"Abc","statistics":{"basic":{"karma":12,"leveling_tier":17},
        "pvp":{"battles_count":45,"wins":23,"damage_dealt":1432228,"frags":13,"survived":17,"original_exp":45900,"premium_exp":81000},"pvp_solo":{"battles_count":40,"wins":20}}}}}"#;
    const SHIPS: &str = r#"{"status":"ok","data":{"7":{"name":"Abc","statistics":{
        "3679369200":{"pvp":{"battles_count":2,"wins":1,"damage_dealt":9000,"frags":1,"survived":0},"mastery_sign":{}},
        "3763288016":{"pvp":{},"mastery_sign":{}}}}}}"#;
    /// What both vortex calls answer for a hidden profile.
    const HIDDEN: &str = r#"{"status":"ok","data":{"7":{"name":"Abc","hidden_profile":true}}}"#;

    #[test]
    fn malformed_iso_seconds_are_rejected() {
        assert_eq!(parse_iso_unix("2026-12-12T08:00:1猫"), None);
        assert_eq!(parse_iso_unix("2024-01-01T00:00:00"), Some(1_704_067_200));
    }

    #[test]
    fn research_does_not_report_an_impossible_row_as_five_real_cache_zeros() {
        let input = serde_json::json!({"statistics":{"pvp":{"battles_count":8,"wins":9,"survived":1,"frags":0,"damage_dealt":0}}});
        let mut p = RawPlayer::new("A");
        assert!(p.read_account(&input, Options::default()));
        p.evidence.account(&input, "vortex", Some(1700001000));
        let catalog = crate::ships::Catalog::load(None);
        let raw = p.research("99", &catalog);
        assert_eq!(raw["pvp"]["wins"], 9);
        assert_eq!(raw["pvp"]["default_mask"], 31);
        let mut cache = crate::cache::PlayerCache::load(None);
        let region = crate::game::Region::Asia;
        cache.refreshed(region,&p,Options::default(),true);
        let plan = cache.plan(region,&["A".into()],Options::default(),u64::MAX);
        let cached = plan.players[0].research("99", &catalog);
        assert_eq!(cached["pvp"]["wins"], 0);
        assert_eq!(cached["pvp"]["default_mask"],31);
        assert_ne!(cached["ship_coverage"],"matched");
    }

    #[test]
    fn audit_x19_cb2_cached_ship_keeps_status_and_masks() {
        use serde_json::json;
        let catalog = crate::ships::Catalog::load(None);
        let region = crate::game::Region::Asia;
        let opts = Options::default();
        for (pvp, status, defaults) in [
            (json!({"battles_count":8,"wins":9,"survived":1,"damage_dealt":5,"frags":1}), "invalid", 31),
            (json!({"battles":0,"wins":5}), "invalid", 31),
            (json!({"battles":2,"survived_battles":3}), "invalid", 31),
            (json!({}), "unknown", 31),
            (json!({"battles":0}), "zero", 30),
        ] {
            let mut p = RawPlayer::new("A");
            let account = json!({"statistics":{"pvp":{"battles_count":8}}});
            assert!(p.read_account(&account, opts));
            p.evidence.ship_id = Some(99);
            p.evidence.account(&account, "vortex", Some(1700001000));
            let ships = json!({"statistics":{"99":{"pvp":pvp}}});
            p.ships = parse_vortex_ships(&ships).unwrap();
            p.evidence.ships(crate::fetch::evidence::ShipEvidence::read(Some(&ships["statistics"]["99"]), Some(1700001000), false));
            let raw = p.research("99", &catalog);
            let mut cache = crate::cache::PlayerCache::load(None);
            cache.refreshed(region, &p, opts, true);
            let plan = cache.plan(region, &["A".into()], opts, u64::MAX);
            let hit = plan.players[0].research("99", &catalog);
            assert_eq!(hit["ship_status"], status, "{pvp}");
            assert_eq!(raw["ship_status"], status);
            assert_eq!(hit["ship"]["default_mask"], defaults);
            for key in ["missing_mask", "capped_mask", "default_mask"] {
                assert_eq!(hit["ship"][key], raw["ship"][key]);
            }
            assert_eq!(plan.players[0].research("100", &catalog)["ship_status"], "no_record");
        }
    }

    #[test]
    fn research_keeps_the_origin_of_retained_values_and_zeros() {
        let catalog = crate::ships::Catalog::load(None);
        let first = serde_json::json!({"last_battle_time":1700000001,"statistics":{"pvp":{
            "battles_count":12,"wins":5,"original_exp":12000,"art_agro":0,"torpedo_agro":4000000001_u64
        }}});
        let second = serde_json::json!({"updated_at":1700001100,"statistics":{"pvp":{"battles":12,"wins":5}}});
        let mut p = RawPlayer::new("A");
        let mut fresh = RawPlayer::new("A");
        assert!(p.read_account(&first, Options { mode: Mode::Full, ..Default::default() }));
        p.evidence.account(&first, "vortex", Some(1700001000));
        let before = p.research("99", &catalog);
        assert_eq!(before["deep_origin"]["kind"],"account");
        assert_eq!(before["deep_origin"]["default_mask"],(1 << 18) - 1 - 25);
        assert_eq!(before["deep_origin"]["capped_mask"],16);
        assert!(fresh.read_account(&second, Options::default()));
        fresh.evidence.account(&second, "wg", Some(1700001300));
        p.apply(crate::fetch::Update::Stats(fresh));
        let got = p.research("99", &catalog);
        assert_eq!(got["deep_origin"]["kind"],"retained");
        assert_eq!(got["deep_origin"]["last_battle_time"], 1700000001);
        assert_eq!(got["base_xp_retained"]["source"], "vortex");
        assert_eq!(got["base_xp_retained"]["fetched_at"],1700001000);
        assert_eq!(got["account_updated_at"],1700001100);
        assert_eq!(got["base_xp_applied"], 12000);
        assert!(got["last_battle_time"].is_null());
    }

    #[test]
    fn vortex_answers() {
        let json = |s: &str| serde_json::from_str::<Value>(s).unwrap();
        let on = Options { karma: true, yuyuko: false, mode: Mode::NoApi };
        let mut p = RawPlayer::new("Abc");
        assert!(p.read_account(&json(ACCOUNT)["data"]["7"], on));
        assert_eq!((p.status, p.overall.battles, p.overall.survived, p.solo.wins, p.karma), (Status::Ready, 45, 17, 20, Some(12)));
        assert!(p.deep.is_none());
        assert_eq!(p.base_xp, Some(45900)); // base experience, not the premium one
        // the public API's account/info has the same shape but no base experience
        let wg = json(r#"{"statistics":{"pvp":{"battles":45,"wins":23,"xp":81000}}}"#);
        let mut from_wg = RawPlayer::new("Abc");
        assert!(from_wg.read_account(&wg, on));
        assert_eq!(from_wg.base_xp, None);
        // a refresh from the public API keeps vortex's number
        let mut cached = p.clone();
        cached.apply(crate::fetch::Update::Stats(from_wg));
        assert_eq!(cached.base_xp, Some(45900));
        assert!(p.read_account(&json(ACCOUNT)["data"]["7"], Options::default()) && p.karma.is_none()); // karma switched off
        assert!(p.read_account(&json(HIDDEN)["data"]["7"], on) && p.status == Status::Hidden);
        assert!(!p.read_account(&Value::Null, on));

        let ships = parse_vortex_ships(&json(SHIPS)["data"]["7"]).unwrap();
        assert_eq!(ships, HashMap::from([("3679369200".to_string(), Combat { battles: 2, wins: 1, damage: 9000, frags: 1, survived: 0 })]));
        assert!(parse_vortex_ships(&json(HIDDEN)["data"]["7"]).is_none());

        let search = json(r#"{"data":[{"spa_id":8,"name":"abc_2"},{"spa_id":7,"name":"aBC"}]}"#);
        assert_eq!((parse_search(&search, "Abc").unwrap(), parse_search(&search, "ab").unwrap()), (Some("7".into()), None));
        assert!(parse_search(&json("{}"), "Abc").is_err());
    }

    #[test]
    fn recent() {
        let ok = serde_json::json!({"code": 200, "data": {"recentInfo": [{}, {}, {}, {}, {}], "battleTypeInfoList": {"PVP": {"battle": true, "prInfo": {"value": 1874}, "battleInfo": {"battleInfo": {"battle": 17}, "avgInfo": {"win": 58.82, "damage": 53498}}}}}});
        let r = parse_recent(&ok).unwrap();
        assert_eq!((r.days, r.battles, r.pr), (7, 17, Some(1874.0)));
        assert!(parse_recent(&serde_json::json!({"code": 412, "data": {}})).is_none());
        // 7050205088 (China) on 2026-12-16: one day, 8,627 battles = his career (must reject RANK_SOLO too)
        let career = serde_json::json!({"code": 200, "data": {"recentInfo": [{}], "battleTypeInfoList": {
            "PVP": {"battle": true, "prInfo": {"value": 817}, "battleInfo": {"battleInfo": {"battle": 8627}, "avgInfo": {"win": 50.25, "damage": 40000}}},
            "RANK_SOLO": {"battle": true, "battleInfo": {"battleInfo": {"battle": 80}, "avgInfo": {"win": 55.0, "damage": 50000}}}
        }}});
        assert!(parse_recent(&career).is_none());

        // PVP_SOLO and RANK_SOLO alongside PVP (and RANK_SOLO alone when PVP == 0)
        let with_rank = serde_json::json!({
            "code": 200,
            "data": {
                "recentInfo": [{}, {}, {}, {}, {}, {}, {}],
                "battleTypeInfoList": {
                    "PVP": {"battle": true, "prInfo": {"value": 1600}, "battleInfo": {"battleInfo": {"battle": 10}, "avgInfo": {"win": 60.0, "damage": 70000}}},
                    "PVP_SOLO": {"battle": true, "battleInfo": {"battleInfo": {"battle": 6}, "avgInfo": {"win": 50.0, "damage": 65000}}},
                    "RANK_SOLO": {"battle": true, "battleInfo": {"battleInfo": {"battle": 14, "wins": 9, "damageDealt": 910000}, "avgInfo": {"win": 64.3, "damage": 65000}}}
                }
            }
        });
        let r = parse_recent(&with_rank).unwrap();
        assert_eq!(r.solo.as_ref().map(|s| (s.battles, s.win_rate, s.avg_damage)), Some((6, 50.0, Some(65000.0))));
        assert_eq!(r.rank.as_ref().map(|rk| (rk.battles, rk.win_rate, rk.avg_damage)), Some((14, 64.3, Some(65000.0))));

        let rank_only = serde_json::json!({
            "code": 200,
            "data": {
                "recentInfo": [{}, {}, {}],
                "battleTypeInfoList": {
                    "PVP": {"battle": false, "battleInfo": {"battleInfo": {"battle": 0}}},
                    "RANK_SOLO": {"battle": true, "battleInfo": {"battleInfo": {"battle": 8, "wins": 5, "damageDealt": 480000}, "avgInfo": {"win": 62.5, "damage": 60000}}}
                }
            }
        });
        let ro = parse_recent(&rank_only).unwrap();
        assert_eq!((ro.days, ro.battles), (7, 0));
        assert_eq!(ro.rank.as_ref().map(|rk| (rk.battles, rk.avg_damage)), Some((8, Some(60000.0))));
    }
}
