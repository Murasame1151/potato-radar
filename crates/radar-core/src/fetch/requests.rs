//! The single requests a lookup is made of, beyond vortex's own (`progressive::Vortex`).
use super::parse::{parse_clan_info, parse_recent, parse_wg_clan_account, parse_wg_ships};
use super::{ClanInfo, Combat, PlayerClan, Recent};
use crate::api::{self, clans_base, vortex_base, wg_base, Http};
use crate::game::Region;
use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;

pub const YUYUKO_URL: &str = "https://v3-api.wows.shinoaki.com/public/wows/account/day/list/info";

/// account/list of the public API: the account ids of a comma-separated list of names.
pub(super) async fn account_list(http: &Http, region: Region, names: &str) -> Result<Value> {
    http.wg_json(&http.wg_url(region, "account/list", &[("type", "exact"), ("search", names)])?).await
}

/// account/info of the public API for a comma-separated list of account ids; `full` adds what `parse_deep` reads.
pub(super) async fn accounts(http: &Http, region: Region, ids: &str, full: bool) -> Result<Value> {
    if full {
        let extra = "statistics.pvp_solo,statistics.pvp_div2,statistics.pvp_div3,statistics.rank_solo,statistics.club";
        http.wg_json(&http.wg_url(region, "account/info", &[("account_id", ids), ("extra", extra)])?).await
    } else {
        let fields = "hidden_profile,statistics.pvp.battles,statistics.pvp.wins,statistics.pvp.damage_dealt,statistics.pvp.frags,statistics.pvp.survived_battles,statistics.pvp_solo.battles,statistics.pvp_solo.wins";
        http.wg_json(&http.wg_url(region, "account/info", &[("account_id", ids), ("extra", "statistics.pvp_solo"), ("fields", fields)])?).await
    }
}

/// WG `clans/accountinfo` for a comma-separated list of account ids.
pub(super) async fn wg_account_clans(http: &Http, region: Region, ids: &str) -> Result<Value> {
    http.wg_json(&http.wg_url(region, "clans/accountinfo", &[("account_id", ids)])?).await
}

/// One player's clan membership: vortex first, then the public API.
pub(super) async fn player_clan(vortex: &Http, wg: &Http, region: Region, id: &str) -> Option<PlayerClan> {
    if let Some(clan) = vortex_clan(region, vortex.wg_json(&format!("{}{id}/clans/", vortex_base(region))).await) {
        return Some(clan);
    }
    wg_account_clans(wg, region, id).await.ok().map(|v| parse_wg_clan_account(&v["data"][id]))
}

/// Vortex's `/{id}/clans/` answer. One refused for good (a 404 for an account vortex keeps no clan record of, as
/// 7050000004 on the China server) is no clan where no public API can say otherwise; None for "ask again".
pub(super) fn vortex_clan(region: Region, answer: Result<Value>) -> Option<PlayerClan> {
    match answer {
        Ok(v) => crate::relay::parse_checked_vortex_clan(&v),
        Err(e) if !api::transient(&e) && wg_base(region).is_none() => Some(PlayerClan::default()),
        Err(_) => None,
    }
}

/// WG clans portal `clanbase/<clan_id>/claninfo/` (one call per distinct clan).
pub async fn clan_info(http: &Http, region: Region, clan_id: i64) -> Result<Option<ClanInfo>> {
    let Some(base) = clans_base(region) else { return Ok(None) };
    let v = http.json(&format!("{base}{clan_id}/claninfo/"), &[], false).await?;
    Ok(parse_clan_info(clan_id, &v))
}

/// ships/stats of the public API: every ship of one account.
pub(super) async fn ship_stats(http: &Http, region: Region, id: &str, ship_id: Option<u64>) -> Result<(HashMap<String, Combat>, super::evidence::ShipEvidence)> {
    let fields = "ship_id,pvp.battles,pvp.wins,pvp.damage_dealt,pvp.frags,pvp.survived_battles";
    let v = http.wg_json(&http.wg_url(region, "ships/stats", &[("account_id", id), ("fields", fields)])?).await?;
    let at = super::evidence::now();
    let records = &v["data"][id];
    let list = records.as_array().filter(|l| l.len() <= 2048);
    let mut seen = std::collections::HashSet::new();
    let complete = list.is_some_and(|list| list.iter().all(|r| r["ship_id"].as_u64().is_some_and(|n| n > 0 && seen.insert(n)) && super::evidence::five(&r["pvp"])));
    let ship = ship_id.and_then(|n| {
        // A malformed or ambiguous reply must not fall back to the last duplicate as a known ship.
        let Some(list) = list else { return Some(&Value::Null) };
        let mut rows = list.iter().filter(|s| s["ship_id"].as_u64() == Some(n));
        let row = rows.next()?;
        Some(if rows.next().is_none() { row } else { &Value::Null })
    });
    Ok((parse_wg_ships(records), super::evidence::ShipEvidence::read(ship, at, complete)))
}

/// The public endpoint behind the "七天" tab of wows.shinoaki.com; no token needed.
/// Untracked accounts answer with a non-200 `code` (seen: 405, 412).
pub(super) async fn yuyuko_recent(http: &Http, region: Region, id: &str) -> Result<Option<Recent>> {
    Ok(parse_recent(&yuyuko_answer(http, region, id).await?))
}

/// Yuyuko's whole answer, for the shared cache (`relay_proto::yuyuko_slim`).
pub(super) async fn yuyuko_answer(http: &Http, region: Region, id: &str) -> Result<Value> {
    let mut url = reqwest::Url::parse(YUYUKO_URL)?;
    url.query_pairs_mut().append_pair("server", region.code()).append_pair("accountId", id);
    let v = http.json(url.as_str(), &[], false).await?;
    // 541: a hidden profile, nothing to show (and to keep: the shared cache stops asking for a day)
    anyhow::ensure!(matches!(v["code"].as_i64(), Some(200 | 405 | 412 | 541)), "近期战绩服务返回 {}", v["code"]);
    Ok(v)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn research_does_not_assign_a_duplicate_wg_ship_to_a_player() {
        let mut http = crate::fetch::tests::quick_http();
        http.answer = Some(Arc::new(|_| {
            let v = serde_json::json!({"status":"ok","data":{"1":[
                {"ship_id":99,"pvp":{"battles":42}},
                {"ship_id":99,"pvp":{"battles":7}}
            ]}});
            (Duration::ZERO, Some(v))
        }));
        let (ships, raw) = crate::fetch::tests::paused().block_on(ship_stats(&http, Region::Asia, "1", Some(99))).unwrap();
        assert_eq!(ships["99"].battles, 7); // unchanged legacy row
        assert_eq!(raw.raw, Some(Value::Null));
        use crate::fetch::{RawPlayer, Status};
        let mut p=RawPlayer::new("A");
        p.status=Status::Ready;
        p.ships=ships;
        p.evidence.ship_id=Some(99);
        p.evidence.account(&serde_json::json!({"statistics":{"pvp":{"battles":7}}}),"wg",Some(1700000000));
        p.evidence.ships(raw);
        let saved=serde_json::to_string(&p.evidence.hint).unwrap();
        let catalog=crate::ships::Catalog::load(None);
        assert_eq!(p.research("99",&catalog)["solo"]["missing_mask"],(1<<20)-1);
        p.evidence=crate::fetch::Evidence::cached("local",1700000010,Some(10));
        p.evidence.hint=serde_json::from_str(&saved).unwrap();
        let hit=p.research("99",&catalog);
        assert_eq!(hit["ship_status"],"invalid");
        assert!(hit["ship"].is_null());
        assert_eq!(hit["solo"]["default_mask"],31);
        assert_ne!(p.research("100",&catalog)["ship_status"],"invalid");
    }

    #[test]
    fn vortex_clan_requires_clan_id_key() {
        assert!(vortex_clan(Region::Asia, Ok(serde_json::json!({"status": "ok", "data": {}}))).is_none());
        assert!(vortex_clan(Region::Cn, Ok(serde_json::json!({"status": "ok", "data": {}}))).is_none());
        assert!(vortex_clan(Region::Asia, Ok(serde_json::json!({"status": "ok", "data": null}))).is_none());
        assert!(vortex_clan(Region::Asia, Ok(serde_json::json!({"status": "ok", "data": {"other": 1}}))).is_none());
        assert_eq!(
            vortex_clan(Region::Asia, Ok(serde_json::json!({"status": "ok", "data": {"clan_id": null}}))),
            Some(PlayerClan::default()),
        );
        // Non-null non-integer or out-of-range clan_id must be rejected in both Asia and Cn.
        for bad_clan_id in [
            serde_json::json!("42"),
            serde_json::json!(false),
            serde_json::json!(true),
            serde_json::json!({}),
            serde_json::json!([]),
            serde_json::json!(42.5),
            serde_json::json!(0),
            serde_json::json!(-1),
            serde_json::json!(10_000_000_001i64),
        ] {
            let v = serde_json::json!({"status": "ok", "data": {"clan_id": bad_clan_id, "clan": {"tag": "BAD"}, "role": "officer"}});
            assert!(vortex_clan(Region::Asia, Ok(v.clone())).is_none(), "Asia must reject {bad_clan_id}");
            assert!(vortex_clan(Region::Cn, Ok(v)).is_none(), "Cn must reject {bad_clan_id}");
        }
        assert_eq!(
            vortex_clan(
                Region::Asia,
                Ok(serde_json::json!({
                    "status": "ok",
                    "data": {"clan_id": 10_000_000_000i64, "clan": {"tag": "MAX"}, "role": "officer"}
                })),
            ),
            Some(PlayerClan {
                clan_id: Some(10_000_000_000),
                tag: Some("MAX".into()),
                role: Some("officer".into()),
                joined_at: None,
            }),
        );
        assert_eq!(
            vortex_clan(
                Region::Asia,
                Ok(serde_json::json!({
                    "status": "ok",
                    "data": {"clan_id": 42, "clan": {"tag": "TAG"}, "role": "officer"}
                })),
            ),
            Some(PlayerClan {
                clan_id: Some(42),
                tag: Some("TAG".into()),
                role: Some("officer".into()),
                joined_at: None,
            }),
        );
        assert_eq!(
            vortex_clan(Region::Cn, Err(anyhow::anyhow!("战绩服务返回 HTTP 404"))),
            Some(PlayerClan::default()),
        );
        assert!(vortex_clan(Region::Asia, Err(anyhow::anyhow!("战绩服务返回 HTTP 404"))).is_none());
    }

    #[tokio::test]
    async fn player_clan_falls_back_to_wg_when_vortex_lacks_clan_id() {
        let mut http = crate::fetch::tests::quick_http();
        let sent = Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = sent.clone();
        http.answer = Some(Arc::new(move |url: &str| {
            log.lock().unwrap().push(url.to_string());
            if url.contains("vortex") && url.contains("/clans/") {
                (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {}})))
            } else if url.contains("clans/accountinfo") {
                (
                    Duration::ZERO,
                    Some(serde_json::json!({"status": "ok", "data": {"42": {"clan_id": 777, "role": "private", "joined_at": 1_700_000_000}}})),
                )
            } else {
                (Duration::ZERO, None)
            }
        }));

        assert_eq!(
            player_clan(&http, &http, Region::Asia, "42").await,
            Some(PlayerClan {
                clan_id: Some(777),
                tag: None,
                role: Some("private".into()),
                joined_at: Some(1_700_000_000),
            }),
        );
        {
            let urls = sent.lock().unwrap();
            assert_eq!(urls.len(), 2);
            assert!(urls[0].contains("vortex") && urls[0].contains("/clans/"));
            assert!(urls[1].contains("clans/accountinfo"));
        }

        // Non-integer or zero clan_id from Vortex must also trigger WG clans/accountinfo fallback.
        for bad in [serde_json::json!("42"), serde_json::json!(0)] {
            sent.lock().unwrap().clear();
            let mut http2 = crate::fetch::tests::quick_http();
            let log2 = sent.clone();
            http2.answer = Some(Arc::new(move |url: &str| {
                log2.lock().unwrap().push(url.to_string());
                if url.contains("vortex") && url.contains("/clans/") {
                    (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"clan_id": bad}})))
                } else if url.contains("clans/accountinfo") {
                    (
                        Duration::ZERO,
                        Some(serde_json::json!({"status": "ok", "data": {"42": {"clan_id": 888, "role": "commander", "joined_at": 1_700_000_001}}})),
                    )
                } else {
                    (Duration::ZERO, None)
                }
            }));
            let got = player_clan(&http2, &http2, Region::Asia, "42").await;
            assert_eq!(got.as_ref().and_then(|c| c.clan_id), Some(888));
            assert_eq!(sent.lock().unwrap().len(), 2);
        }
    }
}
