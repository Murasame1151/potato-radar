//! What the services answer, read into the types of `fetch`.
// moved to relay-proto, which the client, a verifier and the server all read vortex with
pub use relay_proto::vortex::{is_hidden, karma_of, parse_clan_info, parse_combat, parse_deep, parse_vortex_ships};
use super::{Combat, PlayerClan, Recent};
use anyhow::{Context, Result};
use serde_json::Value;
use std::collections::HashMap;

/// Civil date-time `YYYY-MM-DDTHH:MM:SS...` to Unix seconds.
pub fn parse_iso_unix(s: &str) -> Option<i64> {
    let b = s.as_bytes();
    if b.len() < 19 || b[4] != b'-' || b[7] != b'-' || (b[10] != b'T' && b[10] != b' ') || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let num = |r: std::ops::Range<usize>| s.get(r)?.parse::<i64>().ok();
    Some(crate::civil::unix(num(0..4)?, num(5..7)?, num(8..10)?, num(11..13)?, num(14..16)?, num(17..19)?))
}

fn joined_at(v: &Value) -> Option<i64> {
    v["joined_at"].as_i64().or_else(|| v["joined_at"].as_str().and_then(parse_iso_unix))
}

/// Vortex `accounts/{id}/clans/`.
pub fn parse_vortex_clan(v: &Value) -> PlayerClan {
    let d = &v["data"];
    PlayerClan { clan_id: d["clan_id"].as_i64(), tag: d["clan"]["tag"].as_str().filter(|s| !s.is_empty()).map(str::to_owned), role: d["role"].as_str().map(str::to_owned), joined_at: joined_at(d) }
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
    let pvp = &v["data"]["battleTypeInfoList"]["PVP"];
    let battles = pvp["battleInfo"]["battleInfo"]["battle"].as_u64().unwrap_or(0);
    if pvp["battle"].as_bool() != Some(true) || battles == 0 {
        return None;
    }
    let days = v["data"]["recentInfo"].as_array().map_or(0, |d| d.len() as u32);
    // an account Yuyuko has just started tracking reports its whole career as one day
    if battles > 200 * u64::from(days.max(1)) {
        return None;
    }
    let avg = &pvp["battleInfo"]["avgInfo"];
    Some(Recent {
        days,
        battles,
        win_rate: avg["win"].as_f64().unwrap_or(0.0),
        avg_damage: avg["damage"].as_f64().unwrap_or(0.0),
        pr: pvp["prInfo"]["value"].as_f64().filter(|p| *p > 0.0),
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
        assert_eq!((r.days, r.battles, r.pr), (5, 17, Some(1874.0)));
        assert!(parse_recent(&serde_json::json!({"code": 412, "data": {}})).is_none());
        // 7050205088 (China) on 2026-12-16: one day, 8,627 battles = his career
        let career = serde_json::json!({"code": 200, "data": {"recentInfo": [{}], "battleTypeInfoList": {"PVP": {"battle": true, "prInfo": {"value": 817}, "battleInfo": {"battleInfo": {"battle": 8627}, "avgInfo": {"win": 50.25, "damage": 40000}}}}}});
        assert!(parse_recent(&career).is_none());
    }
}
