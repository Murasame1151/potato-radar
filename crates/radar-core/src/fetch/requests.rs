//! The single requests a lookup is made of, beyond vortex's own (`progressive::Vortex`).
use super::parse::{parse_clan_info, parse_recent, parse_vortex_clan, parse_wg_clan_account, parse_wg_ships};
use super::{ClanInfo, Combat, PlayerClan, Recent};
use crate::api::{clans_base, vortex_base, Http};
use crate::game::Region;
use anyhow::Result;
use serde_json::Value;
use std::collections::HashMap;

pub const YUYUKO_URL: &str = "https://v3-api.wows.shinoaki.com/public/wows/account/day/list/info";

/// account/list of the public API: the account ids of a comma-separated list of names.
pub(super) async fn account_list(http: &Http, region: Region, names: &str) -> Result<Value> {
    anyhow::ensure!(region != Region::Ru, "俄服暂不支持");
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
    anyhow::ensure!(region != Region::Ru, "俄服暂不支持");
    http.wg_json(&http.wg_url(region, "clans/accountinfo", &[("account_id", ids)])?).await
}

/// One player's clan membership: vortex first, then the public API.
pub(super) async fn player_clan(vortex: &Http, wg: &Http, region: Region, id: &str) -> Option<PlayerClan> {
    if let Ok(v) = vortex.wg_json(&format!("{}{id}/clans/", vortex_base(region))).await {
        return Some(parse_vortex_clan(&v));
    }
    wg_account_clans(wg, region, id).await.ok().map(|v| parse_wg_clan_account(&v["data"][id]))
}

/// WG clans portal `clanbase/<clan_id>/claninfo/` (one call per distinct clan).
pub async fn clan_info(http: &Http, region: Region, clan_id: i64) -> Result<Option<ClanInfo>> {
    let Some(base) = clans_base(region) else { return Ok(None) };
    let v = http.json(&format!("{base}{clan_id}/claninfo/"), &[], false).await?;
    Ok(parse_clan_info(clan_id, &v))
}

/// ships/stats of the public API: every ship of one account.
pub(super) async fn ship_stats(http: &Http, region: Region, id: &str) -> Result<HashMap<String, Combat>> {
    let fields = "ship_id,pvp.battles,pvp.wins,pvp.damage_dealt,pvp.frags,pvp.survived_battles";
    let v = http.wg_json(&http.wg_url(region, "ships/stats", &[("account_id", id), ("fields", fields)])?).await?;
    Ok(parse_wg_ships(&v["data"][id]))
}

/// The public endpoint behind the "七天" tab of wows.shinoaki.com; no token needed.
/// Untracked accounts answer with a non-200 `code` (seen: 405, 412).
pub(super) async fn yuyuko_recent(http: &Http, region: Region, id: &str) -> Result<Option<Recent>> {
    let mut url = reqwest::Url::parse(YUYUKO_URL)?;
    url.query_pairs_mut().append_pair("server", region.code()).append_pair("accountId", id);
    let v = http.json(url.as_str(), &[], false).await?;
    anyhow::ensure!(matches!(v["code"].as_i64(), Some(200 | 405 | 412)), "近期战绩服务返回 {}", v["code"]);
    Ok(parse_recent(&v))
}
