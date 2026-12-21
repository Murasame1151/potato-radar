//! `Mode::Full`'s extra inputs for minute 5: clan memberships, deep stats and the clans' ladder info, asked for
//! again while some are missing.
use super::DeepRefresh;
use super::requests::{accounts, clan_info, player_clan};
use super::{ClanInfo, Clients, DeepStats, Options, PlayerClan, RawPlayer, Status, Update};
use crate::api::{self, Http};
use crate::cache::ClanCache;
use crate::game::Region;
use crate::plan_a::{seat::FullInputs, Mode};
use futures::stream::{FuturesUnordered, StreamExt};
use std::collections::{BTreeSet, HashMap};
use std::time::Duration;

/// Fetches uncached distinct `clan_id`s from the WG clans portal, reusing 7-day cached entries. A clan the portal
/// does not know, or refuses, is cached empty; one it failed to answer for now is left out.
pub async fn fetch_clan_infos(http: &Http, region: Region, clan_ids: &[i64], cache: &mut ClanCache) -> HashMap<i64, ClanInfo> {
    let mut out = HashMap::new();
    let mut todo = BTreeSet::new();
    for &cid in clan_ids.iter().filter(|c| **c > 0) {
        match cache.get(region, cid) {
            Some(hit) => {
                out.insert(cid, hit);
            }
            None => {
                todo.insert(cid);
            }
        }
    }
    let mut work: FuturesUnordered<_> = todo.into_iter().map(|cid| async move { (cid, clan_info(http, region, cid).await) }).collect();
    while let Some((cid, res)) = work.next().await {
        let info = match res {
            Ok(Some(info)) => info,
            Err(e) if api::transient(&e) => continue,
            Ok(None) | Err(_) => ClanInfo { clan_id: cid, ..Default::default() },
        };
        cache.insert(region, info.clone());
        out.insert(cid, info);
    }
    out
}

/// When `fetch_full_inputs` tries: at once, then after each of these waits for what is still missing (the user,
/// 2026-12-12: "军团和深层信息请求失败自动重试,多次重试失败才临时回退"). All done well before minute 5.
pub const FULL_TRIES: [Duration; 4] = [Duration::ZERO, Duration::from_secs(3), Duration::from_secs(10), Duration::from_secs(30)];
/// How long one player's or the clans' lookups of a try may take (a server that hangs costs no more than this a try), and
/// after how long from the first try no other starts: the battle is at minute 5 well after. Both times `Clients::patience`.
const FULL_PATIENCE: Duration = Duration::from_secs(20);
const FULL_DEADLINE: Duration = Duration::from_secs(120);

/// What `fetch_full_inputs` brought: the clan memberships and deep stats it filled in, by roster index, the model's
/// inputs, and how many pieces were still missing after the last try (0: the full model has everything).
pub struct FullFetch {
    pub filled: Vec<(usize, Update)>,
    pub inputs: FullInputs,
    pub missing: usize,
}

/// `Mode::Full`'s inputs for the roster: each player's clan membership and deep stats where the stats lookup left them
/// out, and the clans' ladder info; what is missing is asked again after each wait of `tries`. `None` (no request at
/// all) in `Mode::NoApi`. Players without stats (bots, failed lookups) are not asked: the no-request model lacks them too.
pub async fn fetch_full_inputs(clients: &Clients, region: Region, players: &[RawPlayer], opts: Options, now_utc: f64, clan_cache: &mut ClanCache, tries: &[Duration]) -> Option<FullFetch> {
    if opts.mode == Mode::NoApi {
        return None;
    }
    // shortcut: unavailable rows do not count as missing, revisit when a different minute-5 prediction is allowed.
    let asked = |p: &RawPlayer| matches!(p.status, Status::Ready | Status::Hidden) && p.account_id.is_some();
    let lacks = |p: &RawPlayer| asked(p) && (p.deep.is_none() || p.clan.is_none());
    let row_region = |p: &RawPlayer| if region.is_wg() { p.wg_region().unwrap_or(region) } else { region };
    let mut rows = players.to_vec();
    let (mut filled, mut clans, mut missing) = (BTreeSet::new(), HashMap::new(), 0);
    let started = tokio::time::Instant::now();
    let (patience, deadline) = (FULL_PATIENCE * clients.patience, FULL_DEADLINE * clients.patience);
    for (n, wait) in tries.iter().enumerate() {
        if n > 0 && started.elapsed() + *wait > deadline {
            break;
        }
        tokio::time::sleep(*wait).await;
        let todo: Vec<usize> = (0..rows.len()).filter(|&i| lacks(&rows[i])).collect();
        let ask = |i: usize| tokio::time::timeout(patience, full_extras(clients, row_region(&rows[i]), &rows[i]));
        let found: Vec<_> = futures::future::join_all(todo.iter().map(|&i| ask(i))).await.into_iter().map(|r| r.unwrap_or((None, None))).collect();
        for (&i, (deep, clan)) in todo.iter().zip(found) {
            if deep.is_some() || clan.is_some() {
                filled.insert(i);
            }
            let p = &mut rows[i];
            let (deep, refresh) = deep.unzip();
            if deep.is_some() {
                p.evidence.deep_refresh = refresh;
            }
            (p.deep, p.clan) = (deep.or(p.deep.take()), clan.or(p.clan.take()));
        }
        // cached clans cost nothing, so asking for all of them again only sends the ones that failed
        let mut by_region: Vec<(Region, BTreeSet<i64>)> = Vec::new();
        let mut all_ids: BTreeSet<i64> = BTreeSet::new();
        for p in &rows {
            if let Some(cid) = p.clan.as_ref().and_then(|c| c.clan_id).filter(|c| *c > 0) {
                all_ids.insert(cid);
                let target = row_region(p);
                if let Some((_, set)) = by_region.iter_mut().find(|(r, _)| *r == target) {
                    set.insert(cid);
                } else {
                    by_region.push((target, BTreeSet::from([cid])));
                }
            }
        }
        // a try that runs out of time keeps the clans of the one before (those it got went into the cache anyway)
        for (target, set) in by_region {
            let asked: Vec<i64> = set.into_iter().collect();
            if let Ok(got) = tokio::time::timeout(patience, fetch_clan_infos(&clients.clans, target, &asked, clan_cache)).await {
                clans.extend(got);
            }
        }
        missing = rows.iter().filter(|p| lacks(p)).count() + all_ids.iter().filter(|c| !clans.contains_key(c)).count();
        if missing == 0 {
            break;
        }
    }
    // The caller may have refreshed the row during our retries. Return only what we fetched.
    let filled = filled.into_iter().map(|i| {
        let p = &mut rows[i];
        let deep = p.deep.take().filter(|_| players[i].deep.is_none());
        let deep_refresh = p.evidence.deep_refresh.take().filter(|_| deep.is_some());
        let clan = p.clan.take().filter(|_| players[i].clan.is_none());
        (i, Update::ExtrasFull { karma: None, recent: None, deep, deep_refresh, clan })
    }).collect();
    Some(FullFetch { filled, inputs: FullInputs { clans, now_utc }, missing })
}

/// One player's deep stats and clan membership, those of the two `p` lacks: vortex first, then the public API.
async fn full_extras(clients: &Clients, region: Region, p: &RawPlayer) -> (Option<(DeepStats, DeepRefresh)>, Option<PlayerClan>) {
    // shortcut: per-player calls share the normal slots, revisit batching and early failover with live outage data.
    let id = p.account_id.clone().unwrap_or_default();
    let deep = async {
        if p.deep.is_some() {
            return None;
        }
        if let Some(d) = clients.vortex_account(region, &id).await.ok().and_then(|acc| DeepRefresh::read(&acc, "vortex")) {
            return Some(d);
        }
        accounts(&clients.wg, region, &id, true).await.ok().and_then(|v| DeepRefresh::read(&v["data"][&id], "wg"))
    };
    let clan = async { if p.clan.is_some() { None } else { player_clan(&clients.vortex, &clients.wg, region, &id).await } };
    tokio::join!(deep, clan)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::fetch::fetch_progressive;
    use crate::fetch::tests::{clients, paused, quick_http};
    use std::sync::atomic::Ordering;

    #[test]
    fn full_mode_fetches_clans_and_deep_noapi_sends_nothing_extra() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            if url.contains("vortex") && url.contains("accounts/3/") && !url.contains("/clans/") {
                return (Duration::ZERO, None); // player 3 fails vortex stats -> WG fallback
            }
            let id = url.split("accounts/").nth(1).map(|u| u.split('/').next().unwrap()).unwrap_or_default();
            if url.contains("claninfo/") {
                let cid: i64 = url.split("clanbase/").nth(1).and_then(|s| s.split('/').next()).and_then(|s| s.parse().ok()).unwrap_or(0);
                return (
                    Duration::ZERO,
                    Some(serde_json::json!({
                        "clanview": {
                            "clan": {"tag": format!("TAG{cid}")},
                            "wows_ladder": {"league": 2, "division": 1, "public_rating": 1450, "max_position": {"league": 1, "division": 1, "public_rating": 1600}}
                        }
                    })),
                );
            }
            if url.contains("vortex") && url.contains("/clans/") {
                let cid = if id == "2" { 2001 } else { 2000 };
                return (
                    Duration::ZERO,
                    Some(serde_json::json!({
                        "status": "ok",
                        "data": {"clan_id": cid, "role": "commander", "joined_at": "2024-01-01T00:00:00", "clan": {"tag": format!("TAG{cid}")}}
                    })),
                );
            }
            let data = if url.contains("clans/accountinfo") {
                serde_json::json!({"3": {"clan_id": 2000, "role": "private", "joined_at": 1_700_000_000}})
            } else if let Some(name) = url.split("search/p").nth(1) {
                serde_json::json!([{"name": format!("P{}", name.trim_end_matches('/')), "spa_id": name.trim_end_matches('/').parse::<u64>().unwrap()}])
            } else if url.contains("account/info") {
                serde_json::json!({"3": {
                    "created_at": 1_500_000_000,
                    "statistics": {
                        "pvp": {"battles": 100, "wins": 55, "damage_dealt": 5_000_000, "frags": 90, "survived_battles": 45, "xp": 150_000, "damage_scouting": 1_000_000, "art_agro": 2_000_000, "torpedo_agro": 500_000, "capture_points": 200, "dropped_capture_points": 150, "main_battery": {"hits": 3000, "shots": 10000}},
                        "pvp_solo": {"battles": 60, "wins": 33},
                        "pvp_div2": {"battles": 25, "wins": 14},
                        "pvp_div3": {"battles": 15, "wins": 8},
                        "rank_solo": {"battles": 20, "wins": 12, "xp": 30_000},
                        "club": {"battles": 5, "wins": 3}
                    }
                }})
            } else if url.contains("ships/stats") {
                serde_json::json!({"3": [{"ship_id": 99, "pvp": {"battles": 10, "wins": 5}}]})
            } else if url.contains("ships/pvp") {
                serde_json::json!({id: {"statistics": {"99": {"pvp": {"battles_count": 10, "wins": 5}}}}})
            } else if id == "4" {
                serde_json::json!({id: {"name": "P4", "hidden_profile": true, "created_at": 1_600_000_000}})
            } else {
                serde_json::json!({id: {"statistics": {
                    "basic": {"karma": 7, "created_at": 1_435_274_153},
                    "pvp": {"battles_count": 50, "wins": 30, "premium_exp": 80_000, "scouting_damage": 500_000, "art_agro": 1_000_000, "tpd_agro": 200_000, "capture_points": 40, "dropped_capture_points": 30, "hits_by_main": 1000, "shots_by_main": 3000},
                    "pvp_solo": {"battles_count": 30, "wins": 18},
                    "pvp_div2": {"battles_count": 12, "wins": 7},
                    "pvp_div3": {"battles_count": 8, "wins": 5},
                    "rank_solo": {"battles_count": 10, "wins": 6, "premium_exp": 15_000}
                }}})
            };
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": data})))
        }));
        let clients = clients(http);
        let names: Vec<String> = (1..=4).map(|n| format!("p{n}")).collect();
        let rt = paused();

        // 1) Mode::NoApi: zero extra requests (no /clans/, no claninfo, no pvp_div2/rank_solo even on WG fallback)
        let noapi = Options { karma: true, yuyuko: false, mode: Mode::NoApi };
        let plan_no = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, noapi, crate::cache::KEEP_SECS);
        let mut rows_no = plan_no.players.clone();
        let mut cc = ClanCache::load(None);
        let extra_no = rt.block_on(async {
            fetch_progressive(&clients, Region::Asia, &plan_no, noapi, |i, u| rows_no[i].apply(u)).await;
            fetch_full_inputs(&clients, Region::Asia, &rows_no, noapi, 1_797_000_000.0, &mut cc, &FULL_TRIES).await
        });
        assert!(extra_no.is_none());
        assert!(rows_no.iter().all(|p| p.deep.is_none() && p.clan.is_none()));
        {
            let sent = log.lock().unwrap();
            assert!(!sent.iter().any(|u| u.contains("/clans/") || u.contains("claninfo") || u.contains("clans/accountinfo") || u.contains("pvp_div2") || u.contains("rank_solo")), "{sent:?}");
        }
        log.lock().unwrap().clear();

        // 2) Mode::Full: parses deep from Vortex /{id}/, fetches /clans/ (incl. hidden p4), WG fallback for p3, deduplicates claninfo
        let full = Options { karma: true, yuyuko: false, mode: Mode::Full };
        let plan_full = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, full, crate::cache::KEEP_SECS);
        let mut rows_full = plan_full.players.clone();
        let extra_full = rt
            .block_on(async {
                fetch_progressive(&clients, Region::Asia, &plan_full, full, |i, u| rows_full[i].apply(u)).await;
                fetch_full_inputs(&clients, Region::Asia, &rows_full, full, 1_797_000_000.0, &mut cc, &FULL_TRIES).await
            })
            .unwrap();
        assert_eq!(rows_full[0].deep.as_ref().unwrap().pvp_xp, 80_000);
        assert_eq!(rows_full[0].deep.as_ref().unwrap().created_at, Some(1_435_274_153));
        assert_eq!(rows_full[0].clan.as_ref().unwrap().clan_id, Some(2000));
        assert_eq!(rows_full[2].status, Status::Ready);
        assert_eq!(rows_full[2].deep.as_ref().unwrap().club_battles, 5);
        assert_eq!(rows_full[2].clan.as_ref().unwrap().clan_id, Some(2000));
        assert_eq!(rows_full[3].status, Status::Hidden);
        assert_eq!(rows_full[3].deep.as_ref().unwrap().created_at, Some(1_600_000_000));
        assert_eq!(rows_full[3].clan.as_ref().unwrap().clan_id, Some(2000));
        assert_eq!(extra_full.missing, 0);
        assert_eq!(extra_full.inputs.clans.len(), 2);
        assert_eq!(extra_full.inputs.clans[&2000].league, Some(2));
        // p1, p3, p4 all share clan 2000; p2 has clan 2001 -> only 2 claninfo calls total
        assert_eq!(log.lock().unwrap().iter().filter(|u| u.contains("claninfo/")).count(), 2);
        // a second fetch_full_inputs takes the clans from the ClanCache: no claninfo call
        log.lock().unwrap().clear();
        let extra_cached = rt.block_on(fetch_full_inputs(&clients, Region::Asia, &rows_full, full, 1_797_000_000.0, &mut cc, &FULL_TRIES)).unwrap();
        assert_eq!(extra_cached.inputs.clans.len(), 2);
        assert_eq!(log.lock().unwrap().iter().filter(|u| u.contains("claninfo/")).count(), 0);
    }

    /// Clan membership down for a while: asked again until it answers; down for good: every try is used, and what is
    /// still missing is counted, for the battle to fall back on the no-request model.
    #[test]
    fn full_inputs_are_asked_again_until_they_come_or_the_tries_run_out() {
        let run = |answers_from: usize| {
            let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
            let seen = calls.clone();
            let mut http = quick_http();
            http.answer = Some(std::sync::Arc::new(move |url: &str| {
                if url.contains("clans") {
                    // the vortex and the public API call of one try count as one
                    let n = if url.contains("accountinfo") { seen.load(Ordering::SeqCst) } else { seen.fetch_add(1, Ordering::SeqCst) + 1 };
                    return (Duration::ZERO, (n >= answers_from).then(|| serde_json::json!({"status": "ok", "data": {"1": null}})));
                }
                (Duration::ZERO, None)
            }));
            let deep = DeepStats { has_pvp: true, ..Default::default() };
            let players = vec![RawPlayer { account_id: Some("1".into()), status: Status::Ready, deep: Some(deep), ..RawPlayer::new("p1") }, RawPlayer { status: Status::Bot, ..RawPlayer::new(":bot:") }];
            let full = Options { mode: Mode::Full, ..Default::default() };
            let got = paused().block_on(fetch_full_inputs(&clients(http), Region::Asia, &players, full, 0.0, &mut ClanCache::load(None), &FULL_TRIES)).unwrap();
            (got, calls.load(Ordering::SeqCst))
        };
        let (got, calls) = run(3);
        assert_eq!((got.missing, calls), (0, 3));
        assert_eq!(got.filled.len(), 1);
        assert!(matches!(&got.filled[0], (0, Update::ExtrasFull { clan: Some(c), deep: None, deep_refresh: None, .. }) if c.clan_id.is_none()));
        let (got, calls) = run(usize::MAX);
        assert_eq!((got.missing, calls, got.filled.len()), (1, FULL_TRIES.len(), 0));
    }

    #[test]
    fn audit_x19_cb3_clan_response_keeps_fresh_deep_origin() {
        use serde_json::json;
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(|_| (Duration::ZERO, Some(json!({"status":"ok","data":{"clan_id":null}})))));
        let opts = Options { mode: Mode::Full, ..Default::default() };
        let p = RawPlayer { account_id: Some("1".into()), status: Status::Ready, deep: Some(DeepStats::default()), ..RawPlayer::new("A") };
        let got = paused().block_on(fetch_full_inputs(&clients(http), Region::Asia, &[p], opts, 0., &mut ClanCache::load(None), &[Duration::ZERO])).unwrap();
        let mut current = RawPlayer::new("A");
        let account = json!({"statistics":{"pvp":{"battles":72,"xp":500}}});
        assert!(current.read_account(&account, opts));
        current.evidence.account(&account, "wg", Some(1700001000));
        for (_, update) in got.filled {
            current.apply(update);
        }
        assert!(current.clan.is_some());
        assert_eq!(current.deep.as_ref().unwrap().pvp_xp, 500);
        let catalog = crate::ships::Catalog::load(None);
        let report = current.research("99", &catalog);
        assert_eq!(report["deep_origin"]["source"], "wg");
        assert_eq!(report["deep_origin"]["fetched_at"], 1700001000);
        current.apply(Update::ExtrasFull { karma: None, recent: None, deep: Some(DeepStats::default()), deep_refresh: None, clan: None });
        assert!(current.research("99", &catalog)["deep_origin"].is_null());
    }

    #[test]
    fn research_distinguishes_a_deep_refresh_from_cached_counts() {
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(|_| {
            let v = serde_json::json!({"status":"ok","data":{"1":{"statistics":{"pvp":{"battles_count":72,"art_agro":4_000_000_001_u64}}}}});
            (Duration::ZERO, Some(v))
        }));
        let mut p = RawPlayer {
            status: Status::Ready, account_id: Some("1".into()), clan: Some(PlayerClan::default()),
            evidence: crate::fetch::Evidence::cached("local", 100, Some(50)),
            ..RawPlayer::new("Abc")
        };
        let opts = Options { mode: Mode::Full, ..Default::default() };
        let mut cache = ClanCache::load(None);
        let got = paused().block_on(fetch_full_inputs(&clients(http), Region::Asia, &[p.clone()], opts, 100., &mut cache, &[Duration::ZERO])).unwrap();
        for (_, update) in got.filled {
            p.apply(update);
        }
        let report = p.research("99", &crate::ships::Catalog::load(None));
        assert_eq!(report["source"], "local");
        assert_eq!(report["pvp"]["battles"], 0);
        assert_eq!(report["deep_refresh"]["source"], "vortex");
        assert_eq!(report["deep_refresh"]["pvp"]["battles"], 72);
        assert_eq!(report["deep_refresh"]["pvp"]["capped_mask"], 256);
        assert_eq!(report["art_agro_cap"], true);
        assert_eq!(report["deep_origin"]["kind"], "refresh");
        assert_eq!(report["deep_origin"]["capped_mask"], 8);
        assert_eq!(report["deep_origin"]["default_mask"], (1 << 18) - 1 - 9);
    }

    /// A server that takes its time on every request: each try gives up after FULL_PATIENCE, and no try starts after
    /// FULL_DEADLINE, so the battle is told well before minute 5.
    #[test]
    fn full_inputs_give_up_in_time_on_a_server_that_hangs() {
        let mut http = Http::new(crate::api::ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, timeout: Duration::from_secs(600), ..Default::default() }).unwrap();
        http.answer = Some(std::sync::Arc::new(|_: &str| (Duration::from_secs(500), None)));
        let players = vec![RawPlayer { account_id: Some("1".into()), status: Status::Ready, ..RawPlayer::new("p1") }];
        let full = Options { mode: Mode::Full, ..Default::default() };
        let took = paused().block_on(async {
            let t = tokio::time::Instant::now();
            let got = fetch_full_inputs(&clients(http), Region::Asia, &players, full, 0.0, &mut ClanCache::load(None), &FULL_TRIES).await.unwrap();
            assert_eq!(got.missing, 1);
            t.elapsed()
        });
        assert!(took < Duration::from_secs(240), "{took:?}");
    }

    #[test]
    fn full_only_missing_clan_skips_account_and_only_missing_deep_skips_clan() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            if url.contains("/clans/") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"clan_id": null}})));
            }
            let id = url.split("accounts/").nth(1).and_then(|s| s.split('/').next()).unwrap_or_default();
            (
                Duration::ZERO,
                Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"basic": {"created_at": 1_700_000_000}, "pvp": {"battles": 10, "premium_exp": 1000}}}}})),
            )
        }));
        let players = vec![
            // Player 1 already has deep, only missing clan.
            RawPlayer { account_id: Some("1".into()), status: Status::Ready, deep: Some(DeepStats::default()), clan: None, ..RawPlayer::new("p1") },
            // Player 2 already has confirmed no-clan, only missing deep.
            RawPlayer { account_id: Some("2".into()), status: Status::Ready, deep: None, clan: Some(PlayerClan::default()), ..RawPlayer::new("p2") },
            // Player 3 has both deep and confirmed no-clan -> zero requests!
            RawPlayer { account_id: Some("3".into()), status: Status::Ready, deep: Some(DeepStats::default()), clan: Some(PlayerClan::default()), ..RawPlayer::new("p3") },
        ];
        let full = Options { mode: Mode::Full, ..Default::default() };
        let got = paused().block_on(fetch_full_inputs(&clients(http), Region::Asia, &players, full, 0.0, &mut ClanCache::load(None), &FULL_TRIES)).unwrap();
        assert_eq!(got.missing, 0);
        let sent = log.lock().unwrap().clone();
        assert!(!sent.iter().any(|u| u.ends_with("/1/")), "p1 already has deep: {sent:?}");
        assert!(sent.iter().any(|u| u.ends_with("/1/clans/")), "p1 missing clan: {sent:?}");
        assert!(sent.iter().any(|u| u.ends_with("/2/")), "p2 missing deep: {sent:?}");
        assert!(!sent.iter().any(|u| u.ends_with("/2/clans/")), "p2 already has confirmed no-clan: {sent:?}");
        assert!(!sent.iter().any(|u| u.contains("/3/")), "p3 already complete: {sent:?}");
    }

    #[test]
    fn full_mode_routes_foreign_wg_players_to_their_real_realm() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            if url.contains("/clans/") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"clan_id": null}})));
            }
            let id = url.split("accounts/").nth(1).and_then(|s| s.split('/').next()).unwrap_or_default();
            (
                Duration::ZERO,
                Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"basic": {"created_at": 1_700_000_000}, "pvp": {"battles": 10, "premium_exp": 1000}}}}})),
            )
        }));
        let players = vec![
            RawPlayer { account_id: Some("2007854337".into()), status: Status::Ready, ..RawPlayer::new("_Saki") },
            RawPlayer { account_id: Some("749059438".into()), status: Status::Ready, ..RawPlayer::new("Player_001") },
        ];
        let full = Options { mode: Mode::Full, ..Default::default() };
        let got = paused().block_on(fetch_full_inputs(&clients(http), Region::Asia, &players, full, 0.0, &mut ClanCache::load(None), &FULL_TRIES)).unwrap();
        assert_eq!(got.missing, 0);
        let sent = log.lock().unwrap().clone();
        assert!(sent.iter().any(|u| u.contains("vortex.worldofwarships.asia/api/accounts/2007854337/")), "{sent:?}");
        assert!(sent.iter().any(|u| u.contains("vortex.worldofwarships.eu/api/accounts/749059438/")), "{sent:?}");
        assert!(sent.iter().any(|u| u.contains("vortex.worldofwarships.eu/api/accounts/749059438/clans/")), "{sent:?}");
        assert!(!sent.iter().any(|u| u.contains("worldofwarships.asia") && u.contains("749059438")), "{sent:?}");
    }
}
