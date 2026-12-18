//! The roster's lookups, reported player by player as they land.
use super::parse::{karma_of, parse_deep, parse_ids, parse_search, parse_vortex_clan, parse_vortex_ships, parse_wg_clan_account, is_hidden};
use super::requests::{account_list, accounts, player_clan, ship_stats, wg_account_clans, yuyuko_recent};
use super::{Clients, Combat, Options, Plan, PlayerClan, RawPlayer, Status, Update};
use crate::api::{self, vortex_base, wg_base, Http};
use crate::game::Region;
use crate::plan_a::Mode;
use anyhow::{Context, Result};
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::Value;
use std::collections::HashMap;
use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::time::Duration;
use tokio::sync::Semaphore;

/// How long one player's vortex lookup may take before the public API is asked for them instead (times
/// `Clients::patience`).
const VORTEX_PATIENCE: Duration = Duration::from_secs(10);
/// The same where no public API is there to ask instead (Lesta, China): waiting is all there is, and a slow line needs
/// it (a player in China: 1.4–3.9 s a request, 10 s timed 23 of 24 out, 2026-12-18).
const ALONE_PATIENCE: Duration = Duration::from_secs(30);
/// After this many failed lookups in one fetch vortex counts as down, and the rest go straight to the public API. Where
/// there is none only errors count: a slow lookup is waited for.
const VORTEX_GIVE_UP: u32 = 3;

/// The account, its ships and (in `Mode::Full`) its clan; None when nobody has that name.
type Found = Result<Option<(Value, HashMap<String, Combat>, Option<PlayerClan>)>>;

struct Vortex<'a> {
    http: &'a Http,
    region: Region,
    /// Players being looked up at once: enough to keep all of `http`'s slots busy, and few enough that most are
    /// still waiting here, not in `http`'s queue, when vortex turns out to be down.
    turns: Semaphore,
    failures: AtomicU32,
    patience: Duration,
    sink: Option<std::sync::Arc<std::sync::Mutex<crate::relay::Sink>>>,
}

impl Vortex<'_> {
    async fn ask<T>(&self, lookup: impl Future<Output = Result<T>>) -> Result<T> {
        let _turn = self.turns.acquire().await?;
        if self.failures.load(Ordering::Relaxed) >= VORTEX_GIVE_UP {
            return Err(api::busy("战绩服务连接失败：Vortex 暂时不可用"));
        }
        let alone = api::wg_base(self.region).is_none();
        let (result, slow) = match tokio::time::timeout(self.patience, lookup).await {
            Ok(r) => (r, false),
            Err(_) => (Err(api::busy("战绩服务连接失败：Vortex 超时")), true),
        };
        // an unknown name or account says nothing about the service
        if result.as_ref().is_err_and(api::transient) && !(slow && alone) {
            self.failures.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    /// Looks one player up: the account id first unless it is known (the search matches prefixes), then `/{id}/`
    /// and every ship of `/{id}/ships/pvp/`; no ships for a hidden profile. With `full` also `/{id}/clans/`, whose
    /// failure never fails the stats. The id comes back even when the rest fails.
    async fn player(&self, name: &str, mut id: Option<String>, full: bool) -> (Option<String>, Found) {
        let base = vortex_base(self.region);
        let found = self
            .ask(async {
                if id.is_none() {
                    anyhow::ensure!(self.region != Region::Cn, "国服只能按录像里的账号编号查，名单还没读到");
                    let search = self.http.wg_json(&format!("{base}search/{name}/")).await?;
                    id = parse_search(&search, name)?;
                }
                let Some(id) = id.as_deref() else { return Ok(None) };
                let (account_url, ships_url) = (format!("{base}{id}/"), format!("{base}{id}/ships/pvp/"));
                let stats = async { tokio::try_join!(self.http.wg_json(&account_url), self.http.wg_json(&ships_url)) };
                let clan = async { if full { self.http.wg_json(&format!("{base}{id}/clans/")).await.ok().map(|v| parse_vortex_clan(&v)) } else { None } };
                let (stats, clan) = tokio::join!(stats, clan);
                let (mut account, ships) = stats?;
                let account = account.get_mut("data").and_then(|d| d.get_mut(id)).context("战绩服务返回了未知内容")?.take();
                let ships = if is_hidden(&account) { HashMap::new() } else { parse_vortex_ships(&ships["data"][id]).context("战绩服务返回了未知内容")? };
                if let (Some(sink), Some(record), Ok(n)) = (&self.sink, relay_proto::Account::from_vortex(&account), id.parse::<u64>()) {
                    let mut sink = sink.lock().unwrap();
                    sink.stats.push((n, relay_proto::Stats { account: record, ships: ships.clone() }));
                    sink.clans.extend(clan.clone().map(|c| (n, c)));
                }
                Ok(Some((account, ships, clan)))
            })
            .await;
        (id, found)
    }
}

/// Fetches what `plan` needs and calls `on(roster index, update)` as each player's data lands, so a UI can
/// fill its rows one by one. Several players are looked up at once, each from start to finish: name -> account id
/// -> stats with karma and every ship, all on vortex. Only who fails there is asked of the public API: account/list
/// and account/info for everyone waiting at that moment, then one ships/stats per player.
/// Every index flagged in `plan` gets exactly one update of that kind, also on failure.
pub async fn fetch_progressive(clients: &Clients, region: Region, plan: &Plan, opts: Options, mut on: impl FnMut(usize, Update)) {
    enum Step {
        Vortex(usize, Option<String>, Found),
        /// The public API's answers for the players in `listing` and in `asking`.
        Ids(Result<Value>),
        Accounts(Result<Value>, Option<Value>),
        Ships(usize, Result<HashMap<String, Combat>>),
        Extras(usize, Update),
    }
    let Clients { vortex, wg, yuyuko, .. } = clients;
    let vortex = &Vortex { http: vortex, region, turns: Semaphore::new(vortex.config.concurrency), failures: AtomicU32::new(0), patience: if api::wg_base(region).is_some() { VORTEX_PATIENCE } else { ALONE_PATIENCE } * clients.patience, sink: clients.sink.clone() };
    let full = opts.mode == Mode::Full;
    let mut players = plan.players.clone();
    let mut extras_left = plan.need_extras.clone();
    let mut work: FuturesUnordered<BoxFuture<'_, Step>> = FuturesUnordered::new();
    // Players vortex failed for, by what is asked of the public API: waiting for the next call, and in the one under way.
    let (mut unnamed, mut listing): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    let (mut waiting, mut asking): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());

    let extras_job = |i: usize, p: &RawPlayer| {
        // a player whose stats are being fetched gets the karma with them
        let karma = opts.karma && !plan.need_stats[i] && p.karma.is_none();
        let need_deep = full && !plan.need_stats[i] && p.deep.is_none() && matches!(p.status, Status::Ready | Status::Hidden);
        let need_clan = full && !plan.need_stats[i] && p.clan.is_none();
        let id = p.account_id.clone().unwrap_or_default();
        async move {
            let account = async {
                if !karma && !need_deep {
                    return (None, None);
                }
                if let Ok(v) = vortex.http.wg_json(&format!("{}{id}/", vortex_base(region))).await {
                    let acc = &v["data"][&id];
                    return (karma_of(acc).filter(|_| karma), if need_deep { parse_deep(acc) } else { None });
                }
                if need_deep {
                    if let Ok(v) = accounts(wg, region, &id, true).await {
                        return (None, parse_deep(&v["data"][&id]));
                    }
                }
                (None, None)
            };
            let recent = async { if opts.yuyuko { yuyuko_recent(yuyuko, region, &id).await.ok() } else { None } };
            let clan = async { if need_clan { player_clan(vortex.http, wg, region, &id).await } else { None } };
            let ((karma, deep), recent, clan) = tokio::join!(account, recent, clan);
            let update = if full && (deep.is_some() || clan.is_some()) { Update::ExtrasFull { karma, recent, deep, clan } } else { Update::Extras(karma, recent) };
            Step::Extras(i, update)
        }
        .boxed()
    };
    let vortex_job = |i: usize, p: &RawPlayer| {
        let (name, id) = (p.name.clone(), p.account_id.clone());
        async move {
            let (id, found) = vortex.player(&name, id, full).await;
            Step::Vortex(i, id, found)
        }
        .boxed()
    };
    let ships_job = |i: usize, id: String| async move { Step::Ships(i, ship_stats(wg, region, &id).await) }.boxed();
    let fail = |p: &mut RawPlayer, e: &anyhow::Error| {
        p.status = Status::Unavailable;
        (p.error, p.transient) = (Some(e.to_string()), api::transient(e));
    };

    for (i, p) in players.iter_mut().enumerate() {
        if plan.need_stats[i] {
            (p.error, p.transient) = (None, false); // a refetched player's last failure
            work.push(vortex_job(i, p));
        }
        // players whose stats came from the cache already have an account id
        if extras_left[i] && p.account_id.is_some() {
            work.push(extras_job(i, p));
        }
    }

    while let Some(step) = work.next().await {
        // the player whose stats lookup this step ended
        let done = match step {
            Step::Vortex(i, id, found) => {
                let p = &mut players[i];
                if p.account_id.is_none() && id.is_some() {
                    p.account_id = id;
                    if extras_left[i] {
                        work.push(extras_job(i, p));
                    }
                }
                match (found, p.account_id.clone()) {
                    (Ok(Some((account, ships, clan))), _) if p.read_account(&account, opts) => {
                        p.ships = ships;
                        if full {
                            p.clan = clan;
                        }
                        Some(i)
                    }
                    (Ok(None), _) => {
                        p.not_found();
                        Some(i)
                    }
                    // China and Lesta have no public API to fall back on: vortex's own error stands, transient or not
                    (Err(e), _) if wg_base(region).is_none() => {
                        fail(p, &e);
                        Some(i)
                    }
                    (_, None) => {
                        unnamed.push(i);
                        None
                    }
                    // a refetched player: account/info answered last time, only ships/stats did not
                    (_, Some(id)) if p.overall.battles > 0 => {
                        work.push(ships_job(i, id));
                        None
                    }
                    _ => {
                        waiting.push(i);
                        None
                    }
                }
            }
            Step::Ids(Err(e)) => {
                for i in listing.drain(..) {
                    fail(&mut players[i], &e);
                    on(i, Update::Stats(players[i].clone()));
                }
                None
            }
            Step::Ids(Ok(found)) => {
                let ids = parse_ids(&found);
                for i in listing.drain(..) {
                    let p = &mut players[i];
                    p.account_id = ids.get(&p.name.to_lowercase()).cloned();
                    if p.account_id.is_none() {
                        p.not_found();
                        on(i, Update::Stats(p.clone()));
                        continue;
                    }
                    if extras_left[i] {
                        work.push(extras_job(i, p));
                    }
                    work.push(vortex_job(i, p)); // moves on to the public API by itself when vortex is down
                }
                None
            }
            Step::Accounts(Err(e), _) => {
                for i in asking.drain(..) {
                    fail(&mut players[i], &e);
                    on(i, Update::Stats(players[i].clone()));
                }
                None
            }
            Step::Accounts(Ok(accounts), clans) => {
                for i in asking.drain(..) {
                    let id = players[i].account_id.clone().unwrap_or_default();
                    if let Some(c) = clans.as_ref().filter(|_| full).map(|v| parse_wg_clan_account(&v["data"][&id])) {
                        players[i].clan.get_or_insert(c);
                    }
                    if !players[i].read_account(&accounts["data"][&id], opts) {
                        players[i].error = Some("账号统计暂不可用".into());
                    } else if players[i].status == Status::Ready {
                        // the row is complete only with its per-ship stats (PR, average tier and the ship score need them)
                        work.push(ships_job(i, id));
                        continue;
                    }
                    on(i, Update::Stats(players[i].clone()));
                }
                None
            }
            Step::Ships(i, ships) => {
                match ships {
                    Ok(ships) => (players[i].ships, players[i].status) = (ships, Status::Ready),
                    Err(e) => fail(&mut players[i], &e),
                }
                Some(i)
            }
            Step::Extras(i, update) => {
                extras_left[i] = false;
                on(i, update);
                None
            }
        };
        if let Some(i) = done {
            on(i, Update::Stats(players[i].clone()));
        }
        // one call of each kind at a time: whoever fails meanwhile shares the next one
        if listing.is_empty() && !unnamed.is_empty() {
            listing = std::mem::take(&mut unnamed);
            let names = listing.iter().map(|i| players[*i].name.as_str()).collect::<Vec<_>>().join(",");
            work.push(async move { Step::Ids(account_list(wg, region, &names).await) }.boxed());
        }
        if asking.is_empty() && !waiting.is_empty() {
            asking = std::mem::take(&mut waiting);
            let ids = asking.iter().filter_map(|i| players[*i].account_id.clone()).collect::<Vec<_>>().join(",");
            work.push(
                async move {
                    let clans = async { if full { wg_account_clans(wg, region, &ids).await.ok() } else { None } };
                    let (acc, clans) = tokio::join!(accounts(wg, region, &ids, full), clans);
                    Step::Accounts(acc, clans)
                }
                .boxed(),
            );
        }
    }

    // nobody whose account was not found has karma or seven-day stats
    for i in (0..players.len()).filter(|i| extras_left[*i]) {
        on(i, Update::Extras(None, None));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::ApiConfig;
    use crate::fetch::tests::{clients, paused, quick_http};

    #[test]
    fn malformed_vortex_account_returns_an_error() {
        let mut http = Http::new(ApiConfig::vortex()).unwrap();
        http.answer = Some(std::sync::Arc::new(|_| (Duration::ZERO, Some(serde_json::json!({"status":"ok", "data":[]})))));
        let vortex = Vortex { http: &http, region: Region::Asia, turns: Semaphore::new(1), failures: AtomicU32::new(0), patience: VORTEX_PATIENCE, sink: None };
        let (id, result) = paused().block_on(vortex.player("p1", Some("1".into()), false));
        assert_eq!(id.as_deref(), Some("1"));
        assert!(result.is_err());
    }

    /// Fetches players p1..=pN (ids 1..=N) from servers that fail every URL containing one of `down`. Returns the
    /// players (each must get exactly one update of every kind asked for) and the requests sent.
    /// `slow` ones answer only after 12 s (the clock is tokio's paused one: no real waiting).
    fn fetch(players: usize, down: &'static [&'static str], slow: &'static str, opts: Options) -> (Vec<RawPlayer>, Vec<String>) {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            let wait = if !slow.is_empty() && url.contains(slow) { Duration::from_secs(12) } else { Duration::from_millis(600) };
            if down.iter().any(|d| url.contains(d)) {
                return (wait, None);
            }
            let (pvp, id) = (serde_json::json!({"battles": 10, "wins": 5}), url.split("accounts/").nth(1).map(|u| u.split('/').next().unwrap()).unwrap_or_default());
            let data = if url.contains("account/list") {
                (1..=players).map(|n| serde_json::json!({"nickname": format!("P{n}"), "account_id": n})).collect()
            } else if players == 1 {
                serde_json::json!([{"name": "P10", "spa_id": 10}]) // nobody is called exactly that
            } else if let Some(name) = url.split("search/p").nth(1) {
                serde_json::json!([{"name": format!("P{}", name.trim_end_matches('/')), "spa_id": name.trim_end_matches('/').parse::<u64>().unwrap()}])
            } else if url.contains("account/info") {
                (1..=players).map(|n| (n.to_string(), serde_json::json!({"statistics": {"pvp": pvp, "pvp_solo": pvp}}))).collect::<serde_json::Map<_, _>>().into()
            } else if url.contains("ships/stats") {
                (1..=players).map(|n| (n.to_string(), serde_json::json!([{"ship_id": 99, "pvp": pvp}]))).collect::<serde_json::Map<_, _>>().into()
            } else if url.contains("ships/pvp") {
                serde_json::json!({id: {"statistics": {"99": {"pvp": pvp}}}})
            } else {
                serde_json::json!({id: {"statistics": {"pvp": pvp, "pvp_solo": pvp, "basic": {"karma": 3}}}})
            };
            (wait, Some(serde_json::json!({"status": "ok", "data": data})))
        }));
        let names: Vec<String> = (1..=players).map(|n| format!("p{n}")).collect();
        let plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, opts, crate::cache::KEEP_SECS);
        let clients = clients(http);
        let (mut rows, mut updates) = (plan.players.clone(), vec![0; players]);
        paused().block_on(fetch_progressive(&clients, Region::Asia, &plan, opts, |i, u| {
            updates[i] += 1;
            rows[i].apply(u);
        }));
        assert!(updates.iter().all(|n| *n == 1) && rows.iter().all(|p| p.pending.is_empty()));
        let sent = log.lock().unwrap().clone();
        (rows, sent)
    }

    #[test]
    fn vortex_first_then_the_public_api() {
        let on = Options { karma: true, yuyuko: false, mode: Mode::NoApi };
        let count = |sent: &[String], what: &str| sent.iter().filter(|u| u.contains(what)).count();
        let good = |rows: &[RawPlayer]| rows.iter().all(|p| p.status == Status::Ready && p.overall.battles == 10 && p.ships["99"].battles == 10);

        // all well: three vortex requests per player, karma included, none to the public API
        let (rows, sent) = fetch(24, &[], "", on);
        assert!(good(&rows) && rows.iter().all(|p| p.karma == Some(3)));
        assert_eq!((sent.len(), count(&sent, "api.worldofwarships")), (72, 0));

        // one player fails on vortex: only that one goes to the public API, without karma
        let (rows, sent) = fetch(24, &["accounts/5/ships"], "", on);
        assert!(good(&rows) && rows[4].karma.is_none() && rows[3].karma == Some(3));
        assert_eq!((count(&sent, "account/list"), count(&sent, "account/info"), count(&sent, "ships/stats")), (0, 1, 1));

        // one name cannot be searched for: account/list, then vortex again
        let (rows, sent) = fetch(24, &["search/p5/"], "", on);
        assert!(good(&rows) && rows[4].karma == Some(3));
        assert_eq!((count(&sent, "account/list"), count(&sent, "account/info")), (1, 0));

        // nobody has that name: an answer, the public API is not asked
        let (rows, sent) = fetch(1, &[], "", on);
        assert_eq!((rows[0].status, rows[0].transient, sent.len()), (Status::NotFound, false, 1));

        // vortex down, or so slow that it might as well be: given up after a few players, few batches
        for (down, slow) in [(&["vortex"][..], ""), (&[][..], "vortex")] {
            let (rows, sent) = fetch(24, down, slow, on);
            assert!(good(&rows));
            assert!(count(&sent, "vortex") <= 8 && count(&sent, "account/list") <= 3 && count(&sent, "account/info") <= 3, "{sent:?}");
            assert_eq!(count(&sent, "ships/stats"), 24);
        }

        // both down: a failure worth asking again for everyone
        let (rows, _) = fetch(24, &["vortex", "worldofwarships"], "", on);
        assert!(rows.iter().all(|p| p.status == Status::Unavailable && p.transient && p.error.is_some()));
    }

    #[test]
    fn only_vortex_answers_go_to_the_upload() {
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(|url: &str| {
            let pvp = serde_json::json!({"battles_count": 10, "wins": 5});
            let id = url.split("accounts/").nth(1).map(|u| u.split('/').next().unwrap()).unwrap_or_default();
            if url.contains("vortex") && url.contains("accounts/2/") {
                return (Duration::from_millis(10), None);
            }
            let data = if url.contains("account/info") {
                serde_json::json!({"2": {"statistics": {"pvp": {"battles": 10, "wins": 5}}}})
            } else if url.contains("ships/stats") {
                serde_json::json!({"2": [{"ship_id": 99, "pvp": {"battles": 10, "wins": 5}}]})
            } else if url.contains("ships/pvp") {
                serde_json::json!({id: {"statistics": {"99": {"pvp": pvp}}}})
            } else {
                serde_json::json!({id: {"statistics": {"pvp": pvp}}})
            };
            (Duration::from_millis(10), Some(serde_json::json!({"status": "ok", "data": data})))
        }));
        let sink = std::sync::Arc::new(std::sync::Mutex::new(crate::relay::Sink::default()));
        let clients = Clients { sink: Some(sink.clone()), ..clients(http) };
        let names: Vec<String> = ["p1", "p2"].map(String::from).to_vec();
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, Options::default(), crate::cache::KEEP_SECS);
        plan.know(&HashMap::from([("p1".to_string(), 1), ("p2".to_string(), 2)]));
        let mut rows = plan.players.clone();
        paused().block_on(fetch_progressive(&clients, Region::Asia, &plan, Options::default(), |i, u| rows[i].apply(u)));
        assert!(rows.iter().all(|p| p.status == Status::Ready));
        let sink = sink.lock().unwrap();
        assert_eq!(sink.stats.iter().map(|(id, s)| (*id, s.account.pvp.battles, s.ships.len())).collect::<Vec<_>>(), [(1, 10, 1)]);
        assert!(relay_proto::check::sound(&sink.stats[0].1));
    }

    /// China: only by the ids from the replay's roster, never by name, and no public API; Lesta: by name on its vortex.
    #[test]
    fn china_is_asked_by_id_and_lesta_by_name() {
        let run = |region: Region, ids: &[(&str, i64)], down: &'static str| {
            let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let seen = log.clone();
            let mut http = quick_http();
            http.answer = Some(std::sync::Arc::new(move |url: &str| {
                seen.lock().unwrap().push(url.to_string());
                if !down.is_empty() && url.contains(down) {
                    return (Duration::from_millis(100), None);
                }
                let pvp = serde_json::json!({"battles": 10, "wins": 5});
                let id = url.split("accounts/").nth(1).map(|u| u.split('/').next().unwrap()).unwrap_or_default();
                let data = if url.contains("search/") {
                    serde_json::json!([{"name": "p1", "spa_id": 1}])
                } else if url.contains("ships/pvp") {
                    serde_json::json!({id: {"statistics": {"99": {"pvp": pvp}}}})
                } else {
                    serde_json::json!({id: {"statistics": {"pvp": pvp}}})
                };
                (Duration::from_millis(100), Some(serde_json::json!({"status": "ok", "data": data})))
            }));
            let names: Vec<String> = ["p1", "p2"].map(String::from).to_vec();
            let mut plan = crate::cache::PlayerCache::load(None).plan(region, &names, Options::default(), crate::cache::KEEP_SECS);
            plan.know(&ids.iter().map(|(n, id)| (n.to_string(), *id)).collect());
            let mut rows = plan.players.clone();
            paused().block_on(fetch_progressive(&clients(http), region, &plan, Options::default(), |i, u| rows[i].apply(u)));
            let sent = log.lock().unwrap().clone();
            (rows, sent)
        };
        let (rows, sent) = run(Region::Cn, &[("p1", 7_050_000_004)], "");
        assert_eq!((rows[0].status, rows[0].account_id.as_deref(), rows[0].overall.battles), (Status::Ready, Some("7050000004"), 10));
        // not in the roster: nobody can find him, and he is told why
        assert_eq!(rows[1].status, Status::Unavailable);
        assert!(rows[1].error.as_deref().is_some_and(|e| e.contains("录像")), "{:?}", rows[1].error);
        assert!(sent.iter().all(|u| u.starts_with("https://vortex.wowsgame.cn/api/accounts/7050000004/")), "{sent:?}");
        let (rows, sent) = run(Region::Ru, &[], "");
        assert_eq!(rows[0].status, Status::Ready);
        assert!(sent.iter().any(|u| u.contains("search/p1/")) && sent.iter().all(|u| u.starts_with("https://vortex.korabli.su/")), "{sent:?}");
        // vortex fails for a moment: worth asking again, not a refusal by a public API neither server has
        for region in [Region::Cn, Region::Ru] {
            let (rows, _) = run(region, &[("p1", 1), ("p2", 2)], "ships/pvp");
            assert!(rows.iter().all(|p| p.status == Status::Unavailable && p.transient), "{region:?} {rows:?}");
        }
    }

    /// A slow line to a server with no public API behind it (a player in China to Lesta, 2026-12-18): each request takes
    /// 12 s, longer than the 10 s a lookup gets where there is one, and nobody is given up on.
    #[test]
    fn a_slow_vortex_with_nothing_behind_it_is_waited_for() {
        let run = |region: Region| {
            let mut http = Http::new(ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..ApiConfig::vortex() }).unwrap();
            http.answer = Some(std::sync::Arc::new(|url: &str| {
                let id = url.split("accounts/").nth(1).and_then(|u| u.split('/').next()).unwrap_or_default().to_string();
                let pvp = serde_json::json!({"battles": 10, "wins": 5});
                let data = if url.contains("ships/pvp") { serde_json::json!({id: {"statistics": {"99": {"pvp": pvp}}}}) } else { serde_json::json!({id: {"statistics": {"pvp": pvp}}}) };
                (Duration::from_secs(12), Some(serde_json::json!({"status": "ok", "data": data})))
            }));
            let names: Vec<String> = (1..=24).map(|n| format!("p{n}")).collect();
            let mut plan = crate::cache::PlayerCache::load(None).plan(region, &names, Options::default(), crate::cache::KEEP_SECS);
            plan.know(&(1..=24).map(|n| (format!("p{n}"), n)).collect());
            let mut rows = plan.players.clone();
            paused().block_on(fetch_progressive(&clients(http), region, &plan, Options::default(), |i, u| rows[i].apply(u)));
            rows
        };
        let rows = run(Region::Ru);
        assert!(rows.iter().all(|p| p.status == Status::Ready), "{rows:?}");
        // where the public API is there the 10 s stand: vortex is left after three, and the rest are asked there
        let rows = run(Region::Asia);
        assert!(rows.iter().all(|p| p.status != Status::Ready), "{rows:?}");
    }

    #[test]
    fn a_refresh_shares_the_request_slots_and_asks_the_public_api_for_everything() {
        // every request takes 600 ms, so counting the starts within 600 ms of each start counts the requests in flight
        let starts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = starts.clone();
        let mut http = Http::new(ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..ApiConfig::vortex() }).unwrap();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            log.lock().unwrap().push((tokio::time::Instant::now(), url.to_string()));
            (Duration::from_millis(600), (!url.contains("accounts/3/")).then(|| serde_json::json!({"status": "ok", "data": {}})))
        }));
        let clients = clients(http);
        let cached = (1..=24).map(|n| RawPlayer { account_id: Some(n.to_string()), status: Status::Ready, overall: Combat { battles: 9, ..Default::default() }, ..RawPlayer::new(&format!("p{n}")) }).collect();
        let shown = Plan { players: cached, need_stats: vec![false; 24], need_extras: vec![false; 24] };
        let (refresh, again) = (shown.refresh(Options::default()).unwrap(), shown.refresh(Options::default()).unwrap());
        let run = async { tokio::join!(fetch_progressive(&clients, Region::Asia, &refresh, Options::default(), |_, _| ()), fetch_progressive(&clients, Region::Asia, &again, Options::default(), |_, _| ())) };
        paused().block_on(run);
        let starts = starts.lock().unwrap();
        let most = starts.iter().map(|(t, _)| starts.iter().filter(|(s, _)| s <= t && *t - *s < Duration::from_millis(600)).count()).max();
        assert_eq!(most, Some(12));
        // vortex failed for player 3: the public API is asked for the account too, not only for the ships
        assert!(starts.iter().any(|(_, url)| url.contains("account/info")));
    }
}
