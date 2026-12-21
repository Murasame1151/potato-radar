//! The roster's lookups, reported player by player as they land.
use super::evidence;
use super::parse::{is_hidden, karma_of, parse_ids, parse_search, parse_vortex_ships};
use super::requests::{account_list, accounts, checked_wg_clan_account, ship_stats, vortex_clan, wg_account_clans, yuyuko_recent};
use super::{Clients, Combat, Options, Plan, PlayerClan, RawPlayer, Status, Update, MAX_VORTEX_CLANS};
use crate::api::{self, vortex_base, wg_base};
use crate::game::Region;
use crate::plan_a::Mode;
use anyhow::{Context, Result};
use futures::future::{BoxFuture, FutureExt};
use futures::stream::{FuturesUnordered, StreamExt};
use serde_json::Value;
use std::collections::{HashMap, HashSet, VecDeque};
use std::future::Future;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::Arc;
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
/// Lesta: this many players' stats at once, two requests each, which is `http`'s six for it (`api::LESTA_SLOTS`); and
/// how often a lookup's clock looks whether a request of its is on the wire (user, 2026-12-19: "莱服客户端下载参数改一下").
const LESTA_TURNS: usize = 3;
const WIRE_TICK: Duration = Duration::from_millis(100);

/// The account, its timestamp, its ships, and ship evidence; None when nobody has that name. Clan membership is fetched independently.
type Found = Result<Option<(Value, Option<u64>, HashMap<String, Combat>, evidence::ShipEvidence)>>;

struct Vortex<'a> {
    clients: &'a Clients,
    region: Region,
    /// Players being looked up at once: enough to keep all of `http`'s slots busy, and few enough that most are
    /// still waiting here, not in `http`'s queue, when vortex turns out to be down.
    turns: Semaphore,
    failures: AtomicU32,
    patience: Duration,
    sink: Option<std::sync::Arc<std::sync::Mutex<crate::relay::Sink>>>,
}

const MAX_SEARCH_NAME_BYTES: usize = 128;
const MAX_WG_BATCH: usize = 50;

/// Builds `{base}search/{name}/` with `name` percent-encoded as a single path segment; skips empty/whitespace-only
/// names, names over 128 bytes, ASCII control characters, `.` / `..`, or anything that collapses path segments.
fn vortex_search_url(base: &str, name: &str) -> Option<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || name.len() > MAX_SEARCH_NAME_BYTES || trimmed == "." || trimmed == ".." || name.bytes().any(|b| b.is_ascii_control()) {
        return None;
    }
    let mut url = reqwest::Url::parse(base).ok()?;
    {
        let mut segs = url.path_segments_mut().ok()?;
        segs.pop_if_empty().push("search").push(name).push("");
    }
    let segs: Vec<&str> = url.path_segments()?.collect();
    let [.., prev, seg, tail] = segs.as_slice() else { return None };
    if *prev != "search" || seg.is_empty() || !tail.is_empty() {
        return None;
    }
    Some(url.into())
}

fn wg_listable(name: &str) -> bool {
    !name.trim().is_empty() && name.len() <= MAX_SEARCH_NAME_BYTES && !name.contains(',') && !name.bytes().any(|b| b.is_ascii_control())
}

impl Vortex<'_> {
    async fn ask<T>(&self, lookup: impl Future<Output = Result<T>>) -> Result<T> {
        let _turn = self.turns.acquire().await?;
        if self.failures.load(Ordering::Relaxed) >= VORTEX_GIVE_UP {
            return Err(api::busy("战绩服务连接失败：Vortex 暂时不可用"));
        }
        let alone = api::wg_base(self.region).is_none();
        let (result, slow) = match self.within_patience(lookup).await {
            Some(r) => (r, false),
            None => (Err(api::busy("战绩服务连接失败：Vortex 超时")), true),
        };
        // an unknown name or account says nothing about the service
        if result.as_ref().is_err_and(api::transient) && !(slow && alone) {
            self.failures.fetch_add(1, Ordering::Relaxed);
        }
        result
    }

    /// Five starts per second are shared across all regions. A turn spent waiting for the
    /// client clock is not a slow response and must not open the Vortex circuit breaker.
    async fn within_patience<T>(&self, lookup: impl Future<Output = T>) -> Option<T> {
        let timed = async {
            tokio::pin!(lookup);
            let mut left = self.patience;
            while !left.is_zero() {
                let tick = tokio::time::Instant::now();
                if let Ok(r) = tokio::time::timeout(left.min(WIRE_TICK), &mut lookup).await {
                    return Some(r);
                }
                if api::ON_WIRE.with(std::cell::Cell::get) > 0 {
                    left = left.saturating_sub(tick.elapsed());
                }
            }
            None
        };
        api::ON_WIRE.scope(std::cell::Cell::new(0), timed).await
    }

    /// Looks one player up: the account id first unless it is known (the search matches prefixes), then `/{id}/`
    /// and every ship of `/{id}/ships/pvp/`; no ships for a hidden profile. Clan membership is fetched independently.
    /// The id comes back even when the rest fails.
    /// With `one` (his ships from before and the ship he plays now) only that one ship is asked for at first
    /// (`/{id}/ships/{ship}/pvp/`, ~2 KB against 100-700 KB): kept with the rest when the account's totals add up, and
    /// sent up as a `ShipDelta`; else every ship after all.
    async fn player(&self, name: &str, mut id: Option<String>, ship_id: Option<u64>, before: Option<HashMap<String, Combat>>) -> (Option<String>, Found) {
        let base = vortex_base(self.region);
        let search_url = if id.is_none() {
            let Some(url) = vortex_search_url(base, name) else { return (None, Ok(None)) };
            Some(url)
        } else {
            None
        };
        let found = self
            .ask(async {
                if id.is_none() {
                    anyhow::ensure!(self.region != Region::Cn, "国服只能按录像里的账号编号查，名单还没读到");
                    let Some(url) = search_url.as_deref() else { return Ok(None) };
                    let search = self.clients.vortex.wg_json(url).await?;
                    id = parse_search(&search, name)?;
                }
                let Some(id) = id.as_deref() else { return Ok(None) };
                let (account_url, ships_url) = (format!("{base}{id}/"), format!("{base}{id}/ships/pvp/"));
                let one = before.zip(ship_id);
                let ships_first = match &one {
                    Some((_, ship)) => format!("{base}{id}/ships/{ship}/pvp/"),
                    None => ships_url.clone(),
                };
                let timed_acc = async {
                    let _ = &account_url;
                    self.clients.vortex_account_timed(self.region, id).await.map(|(v, at)| (v.as_ref().clone(), at))
                };
                let timed_ships = |url| async move { self.clients.vortex.wg_json(url).await.map(|v| (v, evidence::now())) };
                let ((account, at), (mut response, mut ship_at)) = tokio::try_join!(timed_acc, timed_ships(&ships_first))?;
                let record = relay_proto::Account::from_vortex(&account);
                let n = id.parse::<u64>().ok();
                let ships_of = |v: &Value| parse_vortex_ships(&v["data"][id]).context("战绩服务返回了未知内容");
                let mut delta = None;
                let ships = if is_hidden(&account) {
                    HashMap::new()
                } else if let Some((before, ship)) = one {
                    let merged = record.as_ref().zip(n).and_then(|(record, n)| {
                        let d = relay_proto::ShipDelta { id: n, account: record.clone(), ship: ships_of(&response).ok()?.remove_entry(&ship.to_string()) };
                        relay_proto::check::merge_single_ship(&relay_proto::Stats { account: record.clone(), ships: before }, &d).map(|m| (m.ships, d))
                    });
                    match merged {
                        Some((ships, d)) => {
                            delta = Some(d);
                            ships
                        }
                        // he played another ship since: all of them after all
                        None => {
                            (response, ship_at) = timed_ships(&ships_url).await?;
                            ships_of(&response)?
                        }
                    }
                } else {
                    ships_of(&response)?
                };
                let stats = response["data"][id]["statistics"].as_object().filter(|m| m.len() <= 2048 && !is_hidden(&account));
                let complete = delta.is_none() && stats.is_some_and(|m| m.iter().all(|(id, v)| {
                    evidence::positive_id(id).is_some() && (v["pvp"].as_object().is_some_and(|p| p.is_empty()) || evidence::five(&v["pvp"]))
                }));
                let ship = evidence::ShipEvidence::read(ship_id.and_then(|n| stats?.get(&n.to_string())), ship_at, complete);
                if let (Some(sink), Some(record), Some(n)) = (&self.sink, record, n) {
                    let mut sink = sink.lock().unwrap();
                    match delta {
                        Some(d) => sink.deltas.push(d),
                        None if !sink.stats.iter().any(|(existing, _)| *existing == n) => {
                            sink.stats.push((n, relay_proto::Stats { account: record, ships: ships.clone() }));
                        }
                        None => {}
                    }
                }
                Ok(Some((account, at, ships, ship)))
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
pub async fn fetch_progressive(clients: &Clients, region: Region, plan: &Plan, opts: Options, on: impl FnMut(usize, Update)) {
    fetch_progressive_inner(clients, region, plan, opts, &[], on).await;
}

/// Opening lookup for a live battle: cached rows scheduled for background refresh (`refreshing[i] == true`) skip
/// opening account/clan extras so they are fetched once during refresh instead of twice.
pub async fn fetch_opening(clients: &Clients, region: Region, plan: &Plan, opts: Options, refreshing: &[bool], on: impl FnMut(usize, Update)) {
    fetch_progressive_inner(clients, region, plan, opts, refreshing, on).await;
}

async fn fetch_progressive_inner(clients: &Clients, region: Region, plan: &Plan, opts: Options, refreshing: &[bool], mut on: impl FnMut(usize, Update)) {
    enum Step {
        Vortex(usize, Option<String>, Found),
        /// The public API's answers for the players in `listing` and in `asking`.
        Ids(Result<Value>),
        Accounts(Result<(Value, Option<u64>)>),
        WgClans(Vec<(usize, String)>, Result<Value>),
        Ships(usize, Result<(HashMap<String, Combat>, evidence::ShipEvidence)>),
        Extras(usize, Update),
        Clan(usize, String, Option<PlayerClan>, bool, bool),
    }
    let Clients { vortex, wg, yuyuko, .. } = clients;
    let turns = if region == Region::Ru { LESTA_TURNS.min(vortex.config.concurrency) } else { vortex.config.concurrency };
    let vortex = &Vortex { clients, region, turns: Semaphore::new(turns), failures: AtomicU32::new(0), patience: if api::wg_base(region).is_some() { VORTEX_PATIENCE } else { ALONE_PATIENCE } * clients.patience, sink: clients.sink.clone() };
    let full = opts.mode == Mode::Full;
    // Lesta: the clans wait for `fetch_full_inputs`, after the stats, which then have `http`'s slots to themselves
    let clan_now = full && region != Region::Ru;
    let mut players = plan.players.clone();
    let mut extras_left = plan.need_extras.clone();
    let mut stats_emitted: Vec<bool> = plan.need_stats.iter().map(|need| !*need).collect();
    let mut work: FuturesUnordered<BoxFuture<'_, Step>> = FuturesUnordered::new();
    // Players vortex failed for, by what is asked of the public API: waiting for the next call, and in the one under way.
    let (mut unnamed, mut listing): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    let (mut waiting, mut asking): (Vec<usize>, Vec<usize>) = (Vec::new(), Vec::new());
    // Decoupled clan queues: bounded Vortex clan lookups with a battle-shared concurrency semaphore and independent
    // failure breaker, plus buffered WG clan replies waiting for their row's Stats.
    let (clan_slots, clan_failures) = match &clients.battle {
        Some(b) => (b.clan_slots.clone(), b.clan_failures.clone()),
        None => (Arc::new(Semaphore::new(MAX_VORTEX_CLANS)), Arc::new(AtomicU32::new(0))),
    };
    let mut vortex_clan_queue: VecDeque<(usize, String, bool)> = VecDeque::new();
    let mut vortex_clan_seen: HashSet<(Region, String)> = HashSet::new();
    let mut vortex_clans_in_flight: usize = 0;
    let mut pending_wg_clans: HashMap<usize, (String, PlayerClan)> = HashMap::new();

    let extras_job = |i: usize, p: &RawPlayer| {
        // a player whose stats are being fetched (or refreshed right after prebattle) gets account/clan there;
        // clan lookups for non-deferred extras rows are routed through the bounded `vortex_clan_queue` below.
        let deferred = refreshing.get(i).copied().unwrap_or(false);
        let karma = opts.karma && !plan.need_stats[i] && !deferred && p.status == Status::Ready && p.karma.is_none();
        let need_deep = full && !plan.need_stats[i] && !deferred && p.deep.is_none() && matches!(p.status, Status::Ready | Status::Hidden);
        let _ = clan_now;
        let id = p.account_id.clone().unwrap_or_default();
        async move {
            let account = async {
                if !karma && !need_deep {
                    return (None, None);
                }
                if let Ok(acc) = clients.vortex_account(region, &id).await {
                    return (karma_of(&acc).filter(|_| karma), if need_deep { evidence::DeepRefresh::read(&acc, "vortex") } else { None });
                }
                if need_deep {
                    if let Ok(v) = accounts(wg, region, &id, true).await {
                        return (None, evidence::DeepRefresh::read(&v["data"][&id], "wg"));
                    }
                }
                (None, None)
            };
            let recent = async { if opts.yuyuko { yuyuko_recent(yuyuko, region, &id).await.ok() } else { None } };
            let ((karma, deep), recent) = tokio::join!(account, recent);
            let (deep, deep_refresh) = deep.unzip();
            let update = if full && deep.is_some() { Update::ExtrasFull { karma, recent, deep, deep_refresh, clan: None } } else { Update::Extras(karma, recent) };
            Step::Extras(i, update)
        }
        .boxed()
    };
    let vortex_job = |i: usize, p: &RawPlayer| {
        let (name, id) = (p.name.clone(), p.account_id.clone());
        let ship_id = plan.ship_ids.get(i).copied().flatten().or(p.evidence.ship_id);
        let before = plan.bases.get(i).cloned().flatten();
        async move {
            let (id, found) = vortex.player(&name, id, ship_id, before).await;
            Step::Vortex(i, id, found)
        }
        .boxed()
    };
    let ships_job = |i: usize, id: String| async move { Step::Ships(i, ship_stats(wg, region, &id, plan.players[i].evidence.ship_id).await) }.boxed();
    let report_stats = |p: &RawPlayer| {
        let mut fresh = p.clone();
        fresh.evidence.received_at = evidence::now();
        fresh
    };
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
            let deferred = refreshing.get(i).copied().unwrap_or(false);
            if clan_now && !plan.need_stats[i] && !deferred && p.clan.is_none() && matches!(p.status, Status::Ready | Status::Hidden) {
                if let Some(aid) = p.account_id.clone() {
                    if clan_failures.load(Ordering::Relaxed) < VORTEX_GIVE_UP && vortex_clan_seen.insert((region, aid.clone())) {
                        vortex_clan_queue.push_back((i, aid, false));
                    }
                }
            }
        }
    }
    while vortex_clans_in_flight < MAX_VORTEX_CLANS && clan_failures.load(Ordering::Relaxed) < VORTEX_GIVE_UP {
        let Some((i, id, can_upload)) = vortex_clan_queue.pop_front() else { break };
        vortex_clans_in_flight += 1;
        let url = format!("{}{id}/clans/", vortex_base(region));
        let patience = vortex.patience;
        let slots = clan_slots.clone();
        let failures = clan_failures.clone();
        work.push(
            async move {
                let _permit = slots.acquire().await.expect("clan semaphore closed");
                if failures.load(Ordering::Relaxed) >= VORTEX_GIVE_UP {
                    return Step::Clan(i, id, None, can_upload, false);
                }
                let res = match tokio::time::timeout(patience, clients.vortex.wg_json(&url)).await {
                    Ok(r) => r,
                    Err(_) => Err(api::busy("军团查询超时")),
                };
                let transient_err = res.as_ref().is_err_and(api::transient);
                let clan = vortex_clan(region, res);
                Step::Clan(i, id, clan, can_upload, transient_err)
            }
            .boxed(),
        );
    }

    let emit_stats = |i: usize,
                      players: &mut [RawPlayer],
                      stats_emitted: &mut [bool],
                      pending_wg_clans: &mut HashMap<usize, (String, PlayerClan)>,
                      on: &mut dyn FnMut(usize, Update)| {
        stats_emitted[i] = true;
        on(i, Update::Stats(players[i].clone()));
        if let Some((cid, clan)) = pending_wg_clans.remove(&i) {
            if matches!(players[i].status, Status::Ready | Status::Hidden) && players[i].account_id.as_deref() == Some(cid.as_str()) {
                players[i].clan = Some(clan.clone());
                on(i, Update::Clan { account_id: cid, clan });
            }
        }
    };

    while let Some(step) = work.next().await {
        // the player whose stats lookup this step ended
        let done = match step {
            Step::Vortex(i, id, found) => {
                let p = &mut players[i];
                p.evidence.source = Some("vortex");
                if p.account_id.is_none() && id.is_some() {
                    p.account_id = id;
                    if extras_left[i] {
                        work.push(extras_job(i, p));
                    }
                }
                match (found, p.account_id.clone()) {
                    (Ok(Some((account, at, ships, ship))), _) if p.read_account(&account, opts) => {
                        p.evidence.account(&account, "vortex", at);
                        p.evidence.ships(ship);
                        p.ships = ships;
                        if clan_now && p.clan.is_none() && clan_failures.load(Ordering::Relaxed) < VORTEX_GIVE_UP {
                            if let Some(aid) = p.account_id.clone() {
                                if vortex_clan_seen.insert((region, aid.clone())) {
                                    let can_upload = clients.sink.is_some() && relay_proto::Account::from_vortex(&account).is_some() && aid.parse::<u64>().is_ok();
                                    vortex_clan_queue.push_back((i, aid, can_upload));
                                }
                            }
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
                    // nor for an answer read_account refused: as the public API's refused one below
                    (Ok(Some(_)), _) if wg_base(region).is_none() => {
                        p.error = Some("账号统计暂不可用".into());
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
                    players[i].evidence.source = Some("wg");
                    fail(&mut players[i], &e);
                    players[i].evidence.received_at = evidence::now();
                    emit_stats(i, &mut players, &mut stats_emitted, &mut pending_wg_clans, &mut on);
                }
                None
            }
            Step::Ids(Ok(found)) => {
                let ids = parse_ids(&found);
                for i in listing.drain(..) {
                    let p = &mut players[i];
                    p.evidence.source = Some("wg");
                    p.account_id = ids.get(&p.name.to_lowercase()).cloned();
                    if p.account_id.is_none() {
                        p.not_found();
                        p.evidence.received_at = evidence::now();
                        emit_stats(i, &mut players, &mut stats_emitted, &mut pending_wg_clans, &mut on);
                        continue;
                    }
                    if extras_left[i] {
                        work.push(extras_job(i, p));
                    }
                    work.push(vortex_job(i, p)); // moves on to the public API by itself when vortex is down
                }
                None
            }
            Step::Accounts(Err(e)) => {
                for i in asking.drain(..) {
                    players[i].evidence.source = Some("wg");
                    fail(&mut players[i], &e);
                    emit_stats(i, &mut players, &mut stats_emitted, &mut pending_wg_clans, &mut on);
                }
                None
            }
            Step::Accounts(Ok((accounts, at))) => {
                for i in asking.drain(..) {
                    players[i].evidence.source = Some("wg");
                    let id = players[i].account_id.clone().unwrap_or_default();
                    let account = &accounts["data"][&id];
                    let accepted = players[i].read_account(account, opts);
                    if !accepted {
                        players[i].error = Some("账号统计暂不可用".into());
                    } else {
                        players[i].evidence.account(account, "wg", at);
                    }
                    if accepted && players[i].status == Status::Ready {
                        // the row is complete only with its per-ship stats (PR, average tier and the ship score need them)
                        work.push(ships_job(i, id));
                        continue;
                    }
                    players[i].evidence.received_at = evidence::now();
                    emit_stats(i, &mut players, &mut stats_emitted, &mut pending_wg_clans, &mut on);
                }
                None
            }
            Step::WgClans(pairs, Ok(clans)) => {
                for (i, id) in pairs {
                    let Some(clan) = checked_wg_clan_account(&clans, &id) else { continue };
                    if stats_emitted[i] {
                        if matches!(players[i].status, Status::Ready | Status::Hidden) && players[i].account_id.as_deref() == Some(id.as_str()) {
                            players[i].clan = Some(clan.clone());
                            on(i, Update::Clan { account_id: id, clan });
                        }
                    } else {
                        pending_wg_clans.insert(i, (id, clan));
                    }
                }
                None
            }
            Step::WgClans(_, Err(_)) => None,
            Step::Ships(i, ships) => {
                players[i].evidence.source = Some("wg");
                match ships {
                    Ok((ships, ship)) => {
                        players[i].evidence.ships(ship);
                        (players[i].ships, players[i].status) = (ships, Status::Ready);
                    }
                    Err(e) => fail(&mut players[i], &e),
                }
                Some(i)
            }
            Step::Extras(i, update) => {
                extras_left[i] = false;
                on(i, update);
                None
            }
            Step::Clan(i, id, clan, can_upload, transient_err) => {
                vortex_clans_in_flight = vortex_clans_in_flight.saturating_sub(1);
                if let Some(clan) = clan {
                    if can_upload {
                        if let (Some(sink), Ok(n)) = (&clients.sink, id.parse::<u64>()) {
                            let mut sink = sink.lock().unwrap();
                            if !sink.clans.iter().any(|(existing, _)| *existing == n) {
                                sink.clans.push((n, clan.clone()));
                            }
                        }
                    }
                    if matches!(players[i].status, Status::Ready | Status::Hidden) && players[i].account_id.as_deref() == Some(id.as_str()) {
                        players[i].clan = Some(clan.clone());
                        on(i, Update::Clan { account_id: id, clan });
                    }
                } else if transient_err {
                    let count = clan_failures.fetch_add(1, Ordering::Relaxed) + 1;
                    if count >= VORTEX_GIVE_UP {
                        vortex_clan_queue.clear();
                    }
                }
                None
            }
        };
        if let Some(i) = done {
            players[i] = report_stats(&players[i]);
            emit_stats(i, &mut players, &mut stats_emitted, &mut pending_wg_clans, &mut on);
        }
        // one call of each kind at a time: whoever fails meanwhile shares the next one
        if listing.is_empty() && !unnamed.is_empty() {
            let mut rest = Vec::new();
            for i in unnamed.drain(..) {
                if !wg_listable(&players[i].name) {
                    players[i].not_found();
                    players[i] = report_stats(&players[i]);
                    emit_stats(i, &mut players, &mut stats_emitted, &mut pending_wg_clans, &mut on);
                } else if listing.len() < MAX_WG_BATCH {
                    listing.push(i);
                } else {
                    rest.push(i);
                }
            }
            unnamed = rest;
            if !listing.is_empty() {
                let names = listing.iter().map(|i| players[*i].name.as_str()).collect::<Vec<_>>().join(",");
                work.push(async move { Step::Ids(account_list(wg, region, &names).await) }.boxed());
            }
        }
        if asking.is_empty() && !waiting.is_empty() {
            let take = waiting.len().min(MAX_WG_BATCH);
            asking = waiting.drain(..take).collect();
            let pairs: Vec<(usize, String)> = asking.iter().filter_map(|&i| Some((i, players[i].account_id.clone()?))).collect();
            let ids = pairs.iter().map(|(_, id)| id.as_str()).collect::<Vec<_>>().join(",");
            let ids_acc = ids.clone();
            work.push(async move { Step::Accounts(accounts(wg, region, &ids_acc, full).await.map(|v| (v, evidence::now()))) }.boxed());
            if full && !pairs.is_empty() {
                work.push(async move { Step::WgClans(pairs, wg_account_clans(wg, region, &ids).await) }.boxed());
            }
        }
        while vortex_clans_in_flight < MAX_VORTEX_CLANS && clan_failures.load(Ordering::Relaxed) < VORTEX_GIVE_UP {
            let Some((i, id, can_upload)) = vortex_clan_queue.pop_front() else { break };
            vortex_clans_in_flight += 1;
            let url = format!("{}{id}/clans/", vortex_base(region));
            let patience = vortex.patience;
            let slots = clan_slots.clone();
            let failures = clan_failures.clone();
            work.push(
                async move {
                    let _permit = slots.acquire().await.expect("clan semaphore closed");
                    if failures.load(Ordering::Relaxed) >= VORTEX_GIVE_UP {
                        return Step::Clan(i, id, None, can_upload, false);
                    }
                    let res = match tokio::time::timeout(patience, clients.vortex.wg_json(&url)).await {
                        Ok(r) => r,
                        Err(_) => Err(api::busy("军团查询超时")),
                    };
                    let transient_err = res.as_ref().is_err_and(api::transient);
                    let clan = vortex_clan(region, res);
                    Step::Clan(i, id, clan, can_upload, transient_err)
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
    use crate::api::{ApiConfig, Http};
    use crate::fetch::tests::{clients, paused, quick_http};

    #[test]
    fn malformed_vortex_account_returns_an_error() {
        let mut http = crate::api::Http::new(ApiConfig::vortex()).unwrap();
        http.answer = Some(std::sync::Arc::new(|_| (Duration::ZERO, Some(serde_json::json!({"status":"ok", "data":[]})))));
        let c = clients(http);
        let vortex = Vortex { clients: &c, region: Region::Asia, turns: Semaphore::new(1), failures: AtomicU32::new(0), patience: VORTEX_PATIENCE, sink: None };
        let (id, result) = paused().block_on(vortex.player("p1", Some("1".into()), None, None));
        assert_eq!(id.as_deref(), Some("1"));
        assert!(result.is_err());
    }

    /// A player with ships from before is refreshed by his one ship when the account's totals add up (no
    /// `ships/pvp/`, a delta sent up), and by all of them when he has played another ship since.
    #[test]
    fn a_refresh_asks_for_one_ship_when_the_totals_add_up() {
        use std::sync::{Arc, Mutex};
        let c = |b: u64| Combat { battles: b, wins: b, damage: b * 1_000, frags: b, survived: b };
        let run = |account: u64| {
            let log = Arc::new(Mutex::new(Vec::<String>::new()));
            let seen = log.clone();
            let mut http = Http::new(ApiConfig::vortex()).unwrap();
            http.answer = Some(Arc::new(move |url: &str| {
                seen.lock().unwrap().push(url.to_string());
                let v = |b: u64| serde_json::json!({"battles_count": b, "wins": b, "damage_dealt": b * 1_000, "frags": b, "survived": b});
                let data = if url.ends_with("/ships/99/pvp/") {
                    serde_json::json!({"1": {"statistics": {"99": {"pvp": v(11)}}}})
                } else if url.ends_with("/ships/pvp/") {
                    let mut updated = v(11);
                    updated["xp"] = 1234.into();
                    serde_json::json!({"1": {"statistics": {"99": {"pvp": updated}, "98": {"pvp": v(account - 11)}}}})
                } else {
                    serde_json::json!({"1": {"statistics": {"pvp": v(account), "pvp_solo": v(0), "basic": {"karma": 3}}}})
                };
                (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": data})))
            }));
            let sink = Arc::new(Mutex::new(crate::relay::Sink::default()));
            let mut cl = clients(http);
            cl.begin_battle(Vec::new());
            let vortex = Vortex { clients: &cl, region: Region::Asia, turns: Semaphore::new(1), failures: AtomicU32::new(0), patience: VORTEX_PATIENCE, sink: Some(sink.clone()) };
            let before = HashMap::from([("99".to_string(), c(10)), ("98".to_string(), c(5))]);
            let (_, found) = paused().block_on(vortex.player("p1", Some("1".into()), Some(99), Some(before)));
            let (_, at, ships, ship) = found.unwrap().unwrap();
            assert!(at.is_some());
            let raw = ship.raw.unwrap();
            assert_eq!(raw["battles"], 11);
            assert_eq!(raw["xp"].as_u64(), (account == 17).then_some(1234));
            let sink = std::mem::take(&mut *sink.lock().unwrap());
            let urls = log.lock().unwrap().clone();
            (ships, sink, urls)
        };
        // 10 + 5 before, one more in 99: the one ship is enough
        let (ships, sink, urls) = run(16);
        assert_eq!((ships["99"].battles, ships["98"].battles), (11, 5));
        assert!(!urls.iter().any(|u| u.ends_with("/ships/pvp/")), "{urls:?}");
        assert_eq!((sink.deltas.len(), sink.stats.len()), (1, 0));
        assert_eq!(sink.deltas[0].ship.as_ref().map(|(id, c)| (id.as_str(), c.battles)), Some(("99", 11)));
        // one more in 98 too: every ship after all, sent up whole
        let (ships, sink, urls) = run(17);
        assert_eq!((ships["99"].battles, ships["98"].battles), (11, 6));
        assert!(urls.iter().any(|u| u.ends_with("/ships/pvp/")), "{urls:?}");
        assert_eq!((sink.deltas.len(), sink.stats.len()), (0, 1));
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
    fn research_distinguishes_sources_without_changing_the_row_or_requests() {
        let catalog = crate::ships::Catalog::load(None);
        let (rows, sent) = fetch(2, &["accounts/2/ships"], "", Options::default());
        let direct = rows[0].research("99", &catalog);
        assert_eq!(direct["source"], "vortex");
        assert!(direct["received_at"].as_u64().is_some_and(|n| n > 0));
        assert_eq!(direct["pvp"]["battles"], 10);
        assert_eq!(direct["solo"]["wins"], 5);
        assert_eq!(direct["ship"]["wins"], 5);
        assert!(direct["pvp"]["damage"].is_null());
        assert_eq!(rows[1].research("99", &catalog)["source"], "wg");
        let wg = rows[1].research("99", &catalog);
        assert!(wg["ship_fetched_at"].is_u64() && wg["original_fetched_at"].is_u64());
        assert!(wg["account_updated_at"].is_null() && wg["ship_stats_updated_at"].is_null());
        assert_eq!(wg["ship_coverage"], "unverified");
        assert!(wg["experience_counts"].is_null());
        assert_eq!(sent.iter().filter(|u| u.contains("ships/stats")).count(), 1);
        let cached = serde_json::to_value(&rows[0]).unwrap();
        assert!(cached.get("evidence").is_none());
        assert_eq!(cached["overall"]["damage"], 0);
    }

    #[test]
    fn research_separates_source_clocks_and_preserves_them_when_cached() {
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(|url: &str| {
            let pvp = serde_json::json!({"battles_count":10,"wins":5,"frags":2,"damage_dealt":3500,"survived":1,
                "original_exp":0,"premium_exp":5000,"art_agro":4_000_000_001_u64,"damage_scouting":0});
            let v = if url.contains("ships/pvp") {
                serde_json::json!({"statistics":{"99":{"updated_at":1700000200,"last_battle_time":1700000000,"pvp":pvp}}})
            } else {
                serde_json::json!({"updated_at":1700000150,"statistics":{"basic":{"last_battle_time":1700000100},"pvp":pvp,"pvp_solo":{"battles_count":10}}})
            };
            (Duration::ZERO, Some(serde_json::json!({"status":"ok","data":{"1":v}})))
        }));
        let mut cache = crate::cache::PlayerCache::load(None);
        let mut plan = cache.plan(Region::Asia, &["p1".into()], Options::default(), 0);
        let arena = crate::arena::parse_arena_bytes(br#"{"vehicles":[{"id":10,"name":"p1","shipId":99,"relation":0}]}"#).unwrap();
        plan.mark_bots(&arena);
        plan.players[0].account_id = Some("1".into());
        let mut row = plan.players[0].clone();
        let catalog = crate::ships::Catalog::load(None);
        paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, Options::default(), |_, u| row.apply(u)));
        let direct = row.research("99", &catalog);
        assert_eq!(direct["account_updated_at"], 1700000150);
        assert_eq!(direct["last_battle_time"], 1700000100);
        assert_eq!(direct["ship_stats_updated_at"], 1700000200);
        assert_eq!(direct["ship_last_battle_time"], 1700000000);
        assert!(direct["ship_fetched_at"].as_u64().is_some());
        assert_eq!(direct["ship_coverage"], "matched");
        assert_eq!(direct["experience_counts"], serde_json::json!([[2,1,10,5,3500,2,1]]));
        cache.store(Region::Asia, &plan, &[row], Options::default(), true);
        let local = cache.plan(Region::Asia, &["p1".into()], Options::default(), u64::MAX);
        let hit = local.players[0].research("99", &catalog);
        assert_eq!(hit["source"], "local");
        assert_eq!(hit["origin_source"], "vortex");
        assert_eq!(hit["account_updated_at"], direct["account_updated_at"]);
        assert_eq!(hit["original_fetched_at"], direct["fetched_at"]);
        assert_eq!(hit["pvp"]["missing_mask"], direct["pvp"]["missing_mask"]);
        assert_eq!(hit["pvp"]["capped_mask"], 256);
        assert_eq!(hit["ship"]["missing_mask"], direct["ship"]["missing_mask"]);
        assert!(local.players[0].research("100", &catalog)["ship_last_battle_time"].is_null());
        let mut partial = local.players[0].clone();
        partial.ships.clear();
        let missing = partial.research("99",&catalog);
        assert_eq!(missing["ship_coverage"], "mismatch");
        assert!(missing["nation_counts"].is_null() && missing["experience_counts"].is_null());
    }

    #[test]
    fn research_only_retains_whitelisted_counters_for_this_ship() {
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(|url: &str| {
            let stats = if url.contains("ships/pvp") {
                serde_json::json!({"99":{"pvp":{"battles_count":0, "wins":0, "frags":-1, "original_exp":0, "private":"secret"}},
                                   "101":{"pvp":{"battles_count":9,"wins":4,"damage_dealt":7000,"frags":5,"survived":1,"private":"secret"}}})
            } else {
                serde_json::json!({"pvp":{"battles_count":9,"wins":4,"premium_exp":8000,"art_agro":4_000_000_001_u64, "private":"secret",
                                        "ships_spotted":7,"control_captured_points":18,"control_dropped_points":0,"updated_at":1700000100},
                                   "basic":{"updated_at":1700000000000_u64,"last_battle_time":-1},
                                   "pve":{"battles_count":34,"wins":29,"private":"secret"},
                                   "pvp_div2":{"battles_count":3,"wins":2,"damage_dealt":4000,"frags":2,"survived":1,"original_exp":2000}})
            };
            (Duration::ZERO, Some(serde_json::json!({"status":"ok","data":{"1":{"statistics":stats}}})))
        }));
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &["p1".into()], Options::default(), 0);
        let arena = crate::arena::parse_arena_bytes(br#"{"vehicles":[{"id":10,"name":"p1","shipId":99,"relation":0}]}"#).unwrap();
        plan.mark_bots(&arena);
        plan.players[0].account_id = Some("1".into());
        let mut row = plan.players[0].clone();
        paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, Options::default(), |_, u| row.apply(u)));
        let catalog = crate::ships::Catalog::load(None);
        let out = row.research("99", &catalog);
        assert_eq!(out["pvp"]["capped_mask"], 256);
        assert_eq!(out["pvp"]["spotted"],7);
        assert_eq!(out["pvp"]["control_captured_points"],18);
        assert_eq!(out["pvp"]["control_dropped_points"],0);
        assert_eq!(out["pvp"]["updated_at"],1700000100);
        assert_eq!(out["pve"]["wins"],29);
        assert!(out["account_updated_at"].is_null() && out["last_battle_time"].is_null());
        assert_eq!(out["div2"]["base_xp"], 2000);
        assert_eq!(out["ship"]["wins"], 0);
        assert_eq!(out["ship"]["missing_mask"], (1u32 << 20) - 1 - 67);
        assert_eq!(out["ship_status"], "zero");
        assert_eq!(out["class_tier_counts"], serde_json::json!([["Unknown",0,[9,4,7000,5,1]]]));
        assert!(!out.to_string().contains("secret"));
        assert!(!row.ships.contains_key("99"));
        let mut cache = crate::cache::PlayerCache::load(None);
        cache.store(Region::Asia, &plan, &[row.clone()], Options::default(), true);
        let cached = cache.plan(Region::Asia, &["p1".into()], Options::default(), u64::MAX);
        assert_eq!(cached.players[0].research("99",&catalog)["ship_status"],"zero");
        assert_ne!(cached.players[0].research("111",&catalog)["ship_status"],"zero");
        row.ships.insert("100".into(), Combat { battles: u64::MAX, ..Default::default() });
        assert!(row.research("0", &catalog)["class_tier_counts"].is_null());
        for bad in ["0", "-1", "01", "+99","18446744073709551616"] {
            assert!(row.research(bad, &catalog)["ship"].is_null());
        }
        row.status = Status::Hidden;
        assert!(row.research("99", &catalog)["pvp"].is_null());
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
        let arena = crate::arena::Arena {
            vehicles: names.iter().enumerate().map(|(i, n)| crate::arena::Vehicle { id: i as i64 + 1, name: n.clone(), relation: 1, ship_id: "1".into() }).collect(),
            match_group: Some("pvp".into()),
            players_per_team: Some(12),
            date_time: None,
            map_name: None,
            map_display_name: None,
            player_name: None,
            client_version_from_xml: None,
        };
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, Options::default(), crate::cache::KEEP_SECS);
        plan.know(&arena, &HashMap::from([("p1".to_string(), crate::live::replay::RosterAccount { human: Some(1), has_bot: false }), ("p2".to_string(), crate::live::replay::RosterAccount { human: Some(2), has_bot: false })]));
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
            let arena = crate::arena::Arena {
                vehicles: names.iter().enumerate().map(|(i, n)| crate::arena::Vehicle { id: i as i64 + 1, name: n.clone(), relation: 1, ship_id: "1".into() }).collect(),
                match_group: Some("pvp".into()),
                players_per_team: Some(12),
                date_time: None,
                map_name: None,
                map_display_name: None,
                player_name: None,
                client_version_from_xml: None,
            };
            let mut plan = crate::cache::PlayerCache::load(None).plan(region, &names, Options::default(), crate::cache::KEEP_SECS);
            plan.know(&arena, &ids.iter().map(|(n, id)| (n.to_string(), crate::live::replay::RosterAccount { human: Some(*id), has_bot: false })).collect());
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
            let arena = crate::arena::Arena {
                vehicles: names.iter().enumerate().map(|(i, n)| crate::arena::Vehicle { id: i as i64 + 1, name: n.clone(), relation: 1, ship_id: "1".into() }).collect(),
                match_group: Some("pvp".into()),
                players_per_team: Some(12),
                date_time: None,
                map_name: None,
                map_display_name: None,
                player_name: None,
                client_version_from_xml: None,
            };
            let mut plan = crate::cache::PlayerCache::load(None).plan(region, &names, Options::default(), crate::cache::KEEP_SECS);
            plan.know(&arena, &(1..=24).map(|n| (format!("p{n}"), crate::live::replay::RosterAccount { human: Some(n), has_bot: false })).collect());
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

    /// Lesta (user, 2026-12-19: "莱服客户端下载参数改一下"): three players' stats at once, their clans left for later, and
    /// a lookup's 30 s do not run while its requests queue behind those of the 24 players from the cache.
    #[test]
    fn lesta_looks_three_players_up_at_once_and_does_not_time_their_queueing() {
        const TOOK: Duration = Duration::from_secs(14);
        let starts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = starts.clone();
        let mut http = Http::new(ApiConfig { retry_attempts: 0, ..ApiConfig::vortex() }).unwrap();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            log.lock().unwrap().push((tokio::time::Instant::now(), url.to_string()));
            let id = url.split("accounts/").nth(1).and_then(|u| u.split('/').next()).unwrap_or_default().to_string();
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            let data = if url.contains("ships/pvp") { serde_json::json!({id: {"statistics": {"99": {"pvp": pvp}}}}) } else { serde_json::json!({id: {"statistics": {"pvp": pvp}}}) };
            (TOOK, Some(serde_json::json!({"status": "ok", "data": data})))
        }));
        let new = (1..=6).map(|n| RawPlayer { account_id: Some(n.to_string()), ..RawPlayer::new(&format!("p{n}")) });
        let cached = (101..=124).map(|n| RawPlayer { account_id: Some(n.to_string()), status: Status::Ready, overall: Combat { battles: 9, ..Default::default() }, ..RawPlayer::new(&format!("p{n}")) });
        let need_stats: Vec<bool> = (0..30).map(|i| i < 6).collect();
        let plan = Plan { players: new.chain(cached).collect(), need_extras: need_stats.iter().map(|s| !s).collect(), need_stats, roster_human: vec![false; 30], ship_ids: vec![], bases: vec![] };
        let opts = Options { karma: true, yuyuko: false, mode: Mode::Full };
        let mut rows = plan.players.clone();
        paused().block_on(fetch_progressive(&clients(http), Region::Ru, &plan, opts, |i, u| rows[i].apply(u)));
        assert!(rows[..6].iter().all(|p| p.status == Status::Ready && p.overall.battles == 10), "{rows:?}");
        let starts = starts.lock().unwrap().clone();
        assert!(starts.iter().all(|(_, url)| !url.contains("/clans/")), "{starts:?}");
        // each new player's lookup, from its first request's start to its last one's answer
        let mut spans: Vec<_> = (1..=6)
            .map(|n| {
                let at: Vec<_> = starts.iter().filter(|(_, url)| url.contains(&format!("accounts/{n}/"))).map(|(t, _)| *t).collect();
                assert_eq!(at.len(), 2, "{n}: {starts:?}");
                (at[0], at[1] + TOOK)
            })
            .collect();
        let at_once = spans.iter().map(|(from, _)| spans.iter().filter(|(a, b)| a <= from && from < b).count()).max();
        assert_eq!(at_once, Some(LESTA_TURNS));
        // the fourth lookup got its turn when one of the first three ended, and then queued for longer than the 30 s
        // it gets before its first request went out: nobody was given up on for that (the rows above)
        spans.sort();
        let turn = spans[..3].iter().map(|(_, end)| *end).min().unwrap();
        assert!(spans[3].0 - turn > ALONE_PATIENCE, "{spans:?}");
    }

    #[test]
    fn a_refresh_shares_the_request_slots_and_asks_the_public_api_for_everything() {
        // every request takes 600 ms, so counting the starts within 600 ms of each start counts the requests in flight
        let starts = std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let log = starts.clone();
        let mut http = Http::new(ApiConfig { spacing: Duration::ZERO, retry_attempts: 0, ..ApiConfig::vortex() }).unwrap();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            log.lock().unwrap().push((tokio::time::Instant::now(), url.to_string()));
            if url.contains("accounts/3/") {
                return (Duration::from_millis(600), None);
            }
            let data = if let Some(id) = url.strip_prefix("https://vortex.worldofwarships.asia/api/accounts/").and_then(|s| s.strip_suffix('/')) {
                serde_json::json!({ id: { "statistics": { "pvp": { "battles": 10 } } } })
            } else {
                serde_json::json!({})
            };
            (Duration::from_millis(600), Some(serde_json::json!({"status": "ok", "data": data})))
        }));
        let clients = clients(http);
        let cached = (1..=24).map(|n| RawPlayer { account_id: Some(n.to_string()), status: Status::Ready, overall: Combat { battles: 9, ..Default::default() }, ..RawPlayer::new(&format!("p{n}")) }).collect();
        let shown = Plan { players: cached, need_stats: vec![false; 24], need_extras: vec![false; 24], roster_human: vec![false; 24], ship_ids: vec![], bases: vec![] };
        let (refresh, again) = (shown.refresh(Options::default()).unwrap(), shown.refresh(Options::default()).unwrap());
        let run = async { tokio::join!(fetch_progressive(&clients, Region::Asia, &refresh, Options::default(), |_, _| ()), fetch_progressive(&clients, Region::Asia, &again, Options::default(), |_, _| ())) };
        paused().block_on(run);
        let starts = starts.lock().unwrap();
        let most = starts.iter().map(|(t, _)| starts.iter().filter(|(s, _)| s <= t && *t - *s < Duration::from_millis(600)).count()).max();
        assert_eq!(most, Some(12));
        // vortex failed for player 3: the public API is asked for the account too, not only for the ships
        assert!(starts.iter().any(|(_, url)| url.contains("account/info")));
    }

    #[test]
    fn vortex_search_percent_encodes_path_segment() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = crate::api::Http::new(ApiConfig::vortex()).unwrap();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": []})))
        }));
        let c = clients(http);
        let vortex = Vortex { clients: &c, region: Region::Asia, turns: Semaphore::new(1), failures: AtomicU32::new(0), patience: VORTEX_PATIENCE, sink: None };
        let (_, res) = paused().block_on(vortex.player("../x?y#z", None, None, None));
        assert!(matches!(res, Ok(None)));
        let sent = log.lock().unwrap().clone();
        assert_eq!(sent.len(), 1);
        let parsed = reqwest::Url::parse(&sent[0]).unwrap();
        assert!(parsed.query().is_none() && parsed.fragment().is_none(), "unexpected query/fragment in {}", sent[0]);
        let segs: Vec<&str> = parsed.path_segments().unwrap().collect();
        assert_eq!(segs, ["api", "accounts", "search", "..%2Fx%3Fy%23z", ""]);

        for skip in ["", ".", "..", " . ", " .. ", ".\t.", ".\n.", ".\r.", "\n", "   "] {
            assert!(vortex_search_url("https://vortex.worldofwarships.asia/api/accounts/", skip).is_none(), "expected None for {skip:?}");
            let (_, res) = paused().block_on(vortex.player(skip, None, None, None));
            assert!(matches!(res, Ok(None)), "expected Ok(None) for {skip:?}");
        }
        assert_eq!(log.lock().unwrap().len(), 1, "`.` / `..` / empty / whitespace / control must not trigger a search request");

        for (raw, expected_seg) in [("%2e%2e", "%252e%252e"), ("%2f", "%252f"), ("a\\b", "a%5Cb")] {
            let u = vortex_search_url("https://vortex.worldofwarships.asia/api/accounts/", raw).unwrap();
            let parsed = reqwest::Url::parse(&u).unwrap();
            assert!(parsed.query().is_none() && parsed.fragment().is_none(), "unexpected query/fragment in {u}");
            let segs: Vec<&str> = parsed.path_segments().unwrap().collect();
            assert_eq!(segs, ["api", "accounts", "search", expected_seg, ""]);
        }
    }

    #[test]
    fn vortex_breaker_open_still_skips_unsearchable_names_and_wg_batch_omits_empty() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            (Duration::ZERO, None)
        }));
        let c = clients(http);
        let vortex = Vortex {
            clients: &c,
            region: Region::Asia,
            turns: Semaphore::new(1),
            failures: AtomicU32::new(VORTEX_GIVE_UP),
            patience: VORTEX_PATIENCE,
            sink: None,
        };
        for bad in ["", "   ", ".\n.", "\t"] {
            let (_, res) = paused().block_on(vortex.player(bad, None, None, None));
            assert!(matches!(res, Ok(None)), "breaker-open player({bad:?}) must return Ok(None), got {res:?}");
        }
        assert!(log.lock().unwrap().is_empty(), "breaker-open unsearchable names must send no request");

        assert!(!wg_listable(""));
        assert!(!wg_listable("   "));
        assert!(!wg_listable("a\nb"));
        assert!(!wg_listable("a,b"));
        assert!(wg_listable("p1"));

        let sent_log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen_sent = sent_log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen_sent.lock().unwrap().push(url.to_string());
            if url.contains("vortex") {
                return (Duration::from_millis(10), None);
            }
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            let data = if url.contains("account/list") {
                serde_json::json!([
                    {"nickname": "p1", "account_id": 1},
                    {"nickname": "p2", "account_id": 2},
                    {"nickname": "p3", "account_id": 3},
                    {"nickname": "p4", "account_id": 4}
                ])
            } else if url.contains("account/info") {
                (1..=4).map(|n| (n.to_string(), serde_json::json!({"statistics": {"pvp": pvp, "pvp_solo": pvp}}))).collect::<serde_json::Map<_, _>>().into()
            } else if url.contains("ships/stats") {
                (1..=4).map(|n| (n.to_string(), serde_json::json!([{"ship_id": 99, "pvp": pvp}]))).collect::<serde_json::Map<_, _>>().into()
            } else {
                serde_json::json!({})
            };
            (Duration::from_millis(10), Some(serde_json::json!({"status": "ok", "data": data})))
        }));
        let names: Vec<String> = ["p1", "p2", "p3", "p4", "", "   ", "\n"].iter().map(|s| (*s).to_string()).collect();
        let plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, Options::default(), crate::cache::KEEP_SECS);
        let (mut rows, mut updates) = (plan.players.clone(), vec![0usize; names.len()]);
        paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, Options::default(), |i, u| {
            updates[i] += 1;
            rows[i].apply(u);
        }));
        assert!(updates.iter().all(|&n| n == 1), "every player must receive one update: {updates:?}");
        for (i, row) in rows.iter().take(4).enumerate() {
            assert_eq!(row.status, Status::Ready, "real player p{} must be Ready: {row:?}", i + 1);
        }
        for (row, name) in rows[4..].iter().zip(&names[4..]) {
            assert_eq!(row.status, Status::NotFound, "unsearchable name {name:?} must be NotFound");
        }
        let sent = sent_log.lock().unwrap().clone();
        let lists: Vec<String> = sent.into_iter().filter(|u| u.contains("account/list")).collect();
        assert!(!lists.is_empty(), "real players must fall back to account/list");
        for list_url in lists {
            let parsed = reqwest::Url::parse(&list_url).unwrap();
            let search = parsed.query_pairs().find(|(k, _)| k == "search").map(|(_, v)| v.into_owned()).unwrap();
            assert!(!search.bytes().any(|b| b.is_ascii_control()), "account/list search must have no control chars: {search:?}");
            assert!(search.split(',').all(|t| !t.trim().is_empty()), "account/list search must have no empty terms: {search:?}");
        }
    }

    #[test]
    fn wg_account_list_batch_omits_names_with_commas() {
        let run = |names: &[&str]| {
            let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let seen = log.clone();
            let mut http = quick_http();
            http.answer = Some(std::sync::Arc::new(move |url: &str| {
                seen.lock().unwrap().push(url.to_string());
                if url.contains("vortex") && url.contains("search/") {
                    return (Duration::from_millis(10), None);
                }
                let pvp = serde_json::json!({"battles": 10, "wins": 5});
                let data = if url.contains("account/list") {
                    serde_json::json!([{"nickname": "p1", "account_id": 1}])
                } else if url.contains("ships/pvp") {
                    serde_json::json!({"1": {"statistics": {"99": {"pvp": pvp}}}})
                } else {
                    serde_json::json!({"1": {"statistics": {"pvp": pvp}}})
                };
                (Duration::from_millis(10), Some(serde_json::json!({"status": "ok", "data": data})))
            }));
            let names: Vec<String> = names.iter().map(|s| (*s).to_string()).collect();
            let plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, Options::default(), crate::cache::KEEP_SECS);
            let (mut rows, mut updates) = (plan.players.clone(), vec![0usize; names.len()]);
            paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, Options::default(), |i, u| {
                updates[i] += 1;
                rows[i].apply(u);
            }));
            assert!(updates.iter().all(|&n| n == 1), "every player must receive one update: {updates:?}");
            let sent = log.lock().unwrap().clone();
            (rows, sent)
        };

        let (rows, sent) = run(&["p1", "a,b"]);
        assert_eq!(rows[0].status, Status::Ready);
        assert_eq!(rows[1].status, Status::NotFound);
        let lists: Vec<String> = sent.into_iter().filter(|u| u.contains("account/list")).collect();
        assert_eq!(lists.len(), 1);
        let parsed = reqwest::Url::parse(&lists[0]).unwrap();
        let search = parsed.query_pairs().find(|(k, _)| k == "search").map(|(_, v)| v.into_owned());
        assert_eq!(search.as_deref(), Some("p1"));

        let (only_comma, sent_comma) = run(&["a,b"]);
        assert_eq!(only_comma[0].status, Status::NotFound);
        assert!(!sent_comma.iter().any(|u| u.contains("account/list")), "comma-only batch must not call account/list: {sent_comma:?}");
    }

    #[test]
    fn names_over_128_bytes_skip_vortex_search_and_wg_list() {
        let max_ok = "a".repeat(128);
        let too_long = "a".repeat(129);
        assert!(vortex_search_url("https://vortex.worldofwarships.asia/api/accounts/", &max_ok).is_some());
        assert!(vortex_search_url("https://vortex.worldofwarships.asia/api/accounts/", &too_long).is_none());
        assert!(wg_listable(&max_ok));
        assert!(!wg_listable(&too_long));

        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            if url.contains("vortex") && url.contains("search/") {
                return (Duration::from_millis(10), None);
            }
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            let data = if url.contains("account/list") {
                serde_json::json!([{"nickname": "p1", "account_id": 1}])
            } else if url.contains("account/info") {
                serde_json::json!({"1": {"statistics": {"pvp": pvp, "pvp_solo": pvp}}})
            } else if url.contains("ships/stats") {
                serde_json::json!({"1": [{"ship_id": 99, "pvp": pvp}]})
            } else {
                serde_json::json!({})
            };
            (Duration::from_millis(10), Some(serde_json::json!({"status": "ok", "data": data})))
        }));
        let names = vec!["p1".to_string(), too_long.clone()];
        let plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, Options::default(), crate::cache::KEEP_SECS);
        let (mut rows, mut updates) = (plan.players.clone(), vec![0usize; names.len()]);
        paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, Options::default(), |i, u| {
            updates[i] += 1;
            rows[i].apply(u);
        }));
        assert!(updates.iter().all(|&n| n == 1), "every player must receive one update: {updates:?}");
        assert_eq!(rows[0].status, Status::Ready);
        assert_eq!(rows[1].status, Status::NotFound);

        let sent = log.lock().unwrap().clone();
        assert!(!sent.iter().any(|u| u.contains(&too_long)), "over-128-byte name must not appear in any request: {sent:?}");
        let lists: Vec<String> = sent.into_iter().filter(|u| u.contains("account/list")).collect();
        assert_eq!(lists.len(), 1);
        let parsed = reqwest::Url::parse(&lists[0]).unwrap();
        let search = parsed.query_pairs().find(|(k, _)| k == "search").map(|(_, v)| v.into_owned());
        assert_eq!(search.as_deref(), Some("p1"));
    }

    #[test]
    fn wg_account_list_chunks_large_rosters_to_most_50_names() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            if url.contains("vortex") && url.contains("search/") {
                return (Duration::from_millis(10), None);
            }
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            let id = url.split("accounts/").nth(1).and_then(|u| u.split('/').next()).unwrap_or_default();
            let data = if url.contains("account/list") {
                (1..=110).map(|n| serde_json::json!({"nickname": format!("P{n}"), "account_id": n})).collect()
            } else if url.contains("account/info") {
                (1..=110).map(|n| (n.to_string(), serde_json::json!({"statistics": {"pvp": pvp, "pvp_solo": pvp}}))).collect::<serde_json::Map<_, _>>().into()
            } else if url.contains("ships/stats") {
                (1..=110).map(|n| (n.to_string(), serde_json::json!([{"ship_id": 99, "pvp": pvp}]))).collect::<serde_json::Map<_, _>>().into()
            } else if url.contains("ships/pvp") {
                serde_json::json!({id: {"statistics": {"99": {"pvp": pvp}}}})
            } else {
                serde_json::json!({id: {"statistics": {"pvp": pvp, "pvp_solo": pvp}}})
            };
            (Duration::from_millis(10), Some(serde_json::json!({"status": "ok", "data": data})))
        }));
        let names: Vec<String> = (1..=110).map(|n| format!("p{n}")).collect();
        let plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, Options::default(), crate::cache::KEEP_SECS);
        let (mut rows, mut updates) = (plan.players.clone(), vec![0usize; names.len()]);
        paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, Options::default(), |i, u| {
            updates[i] += 1;
            rows[i].apply(u);
        }));
        assert!(updates.iter().all(|&n| n == 1));
        assert!(rows.iter().all(|p| p.status == Status::Ready));
        let sent = log.lock().unwrap().clone();
        let lists: Vec<String> = sent.into_iter().filter(|u| u.contains("account/list")).collect();
        assert!(lists.len() >= 3, "expected >= 3 chunked account/list calls for > 100 names, got {}", lists.len());
        for list_url in lists {
            let parsed = reqwest::Url::parse(&list_url).unwrap();
            let search = parsed.query_pairs().find(|(k, _)| k == "search").map(|(_, v)| v.into_owned()).unwrap();
            let count = search.split(',').count();
            assert!(count <= MAX_WG_BATCH, "batch exceeded {MAX_WG_BATCH}: {count}");
        }
    }

    #[test]
    fn wg_account_info_and_clans_chunk_large_rosters_when_vortex_is_down() {
        let query_ids = |url: &str, key: &str| -> usize {
            let parsed = reqwest::Url::parse(url).unwrap();
            parsed.query_pairs().find(|(k, _)| k == key).map(|(_, v)| v.split(',').count()).unwrap_or(0)
        };
        let run = |known_ids: bool| {
            let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
            let seen = log.clone();
            let mut http = quick_http();
            http.answer = Some(std::sync::Arc::new(move |url: &str| {
                seen.lock().unwrap().push(url.to_string());
                if url.contains("vortex") {
                    return (Duration::from_millis(10), None);
                }
                let pvp = serde_json::json!({"battles": 10, "wins": 5});
                let data = if url.contains("account/list") {
                    (1..=110).map(|n| serde_json::json!({"nickname": format!("P{n}"), "account_id": n})).collect()
                } else if url.contains("account/info") {
                    (1..=110).map(|n| (n.to_string(), serde_json::json!({"statistics": {"pvp": pvp, "pvp_solo": pvp}}))).collect::<serde_json::Map<_, _>>().into()
                } else if url.contains("clans/accountinfo") {
                    (1..=110).map(|n| (n.to_string(), serde_json::json!({"clan": {"tag": "CLAN"}, "clan_id": 77, "role": "private", "joined_at": 100}))).collect::<serde_json::Map<_, _>>().into()
                } else if url.contains("ships/stats") {
                    (1..=110).map(|n| (n.to_string(), serde_json::json!([{"ship_id": 99, "pvp": pvp}]))).collect::<serde_json::Map<_, _>>().into()
                } else {
                    serde_json::Value::Null
                };
                (Duration::from_millis(10), Some(serde_json::json!({"status": "ok", "data": data})))
            }));
            let names: Vec<String> = (1..=110).map(|n| format!("p{n}")).collect();
            let arena = crate::arena::Arena {
                vehicles: names.iter().enumerate().map(|(i, n)| crate::arena::Vehicle { id: i as i64 + 1, name: n.clone(), relation: 1, ship_id: "1".into() }).collect(),
                match_group: Some("pvp".into()),
                players_per_team: Some(12),
                date_time: None,
                map_name: None,
                map_display_name: None,
                player_name: None,
                client_version_from_xml: None,
            };
            let opts = Options { mode: Mode::Full, ..Options::default() };
            let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, opts, crate::cache::KEEP_SECS);
            if known_ids {
                plan.know(&arena, &(1..=110).map(|n| (format!("p{n}"), crate::live::replay::RosterAccount { human: Some(n), has_bot: false })).collect());
            }
            let (mut rows, mut updates) = (plan.players.clone(), vec![0usize; names.len()]);
            paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, opts, |i, u| {
                if matches!(u, Update::Stats(_)) {
                    updates[i] += 1;
                }
                rows[i].apply(u);
            }));
            assert!(updates.iter().all(|&n| n == 1), "known_ids={known_ids}: missing stats update");
            assert!(rows.iter().all(|p| p.status == Status::Ready), "known_ids={known_ids}: not all ready");
            let sent = log.lock().unwrap().clone();
            let infos: Vec<&String> = sent.iter().filter(|u| u.contains("account/info")).collect();
            let clans: Vec<&String> = sent.iter().filter(|u| u.contains("clans/accountinfo")).collect();
            assert!(infos.len() >= 3, "known_ids={known_ids}: expected >= 3 chunked account/info calls, got {}", infos.len());
            assert!(clans.len() >= 3, "known_ids={known_ids}: expected >= 3 chunked clans/accountinfo calls, got {}", clans.len());
            for u in infos.into_iter().chain(clans) {
                let count = query_ids(u, "account_id");
                assert!(count > 0 && count <= MAX_WG_BATCH, "known_ids={known_ids}: batch exceeded {MAX_WG_BATCH}: {count} in {u}");
            }
            if !known_ids {
                let lists: Vec<&String> = sent.iter().filter(|u| u.contains("account/list")).collect();
                assert!(lists.len() >= 3);
                for u in lists {
                    let count = query_ids(u, "search");
                    assert!(count > 0 && count <= MAX_WG_BATCH, "account/list exceeded {MAX_WG_BATCH}: {count} in {u}");
                }
            }
        };
        run(false);
        run(true);
    }

    #[test]
    fn slow_vortex_clan_does_not_delay_stats() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            if url.contains("/clans/") {
                return (
                    Duration::from_secs(12),
                    Some(serde_json::json!({"status": "ok", "data": {"clan_id": 700, "role": "private", "joined_at": "2024-01-01T00:00:00", "clan": {"tag": "SLOW"}}})),
                );
            }
            if url.contains("/ships/pvp/") {
                return (Duration::from_millis(200), Some(serde_json::json!({"status": "ok", "data": {"1": {"statistics": {"99": {"pvp": pvp}}}}})));
            }
            (Duration::from_millis(200), Some(serde_json::json!({"status": "ok", "data": {"1": {"statistics": {"pvp": pvp, "pvp_solo": pvp}}}})))
        }));
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &["p1".into()], Options { mode: Mode::Full, ..Default::default() }, crate::cache::KEEP_SECS);
        plan.players[0].account_id = Some("1".into());
        let mut rows = plan.players.clone();
        let mut stats_at = None;
        let mut clan_at = None;
        paused().block_on(async {
            let t0 = tokio::time::Instant::now();
            fetch_progressive(&clients(http), Region::Asia, &plan, Options { mode: Mode::Full, ..Default::default() }, |i, u| {
                match &u {
                    Update::Stats(_) => stats_at = Some(t0.elapsed()),
                    Update::Clan { .. } => clan_at = Some(t0.elapsed()),
                    _ => {}
                }
                rows[i].apply(u);
            })
            .await;
        });
        assert!(stats_at.unwrap() < Duration::from_secs(1), "stats delayed by slow clan: {stats_at:?}");
        assert_eq!(rows[0].status, Status::Ready);
        // 12s exceeds VORTEX_PATIENCE (10s): clan timed out cleanly without triggering WG fallback for stats!
        assert!(clan_at.is_none());
        let sent = log.lock().unwrap().clone();
        assert!(!sent.iter().any(|u| u.contains("account/info") || u.contains("ships/stats")), "slow clan must not trigger WG fallback: {sent:?}");
    }

    #[test]
    fn slow_wg_clan_does_not_delay_stats() {
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            if url.contains("vortex") {
                return (Duration::ZERO, None);
            }
            if url.contains("clans/accountinfo") {
                return (Duration::from_secs(8), Some(serde_json::json!({"status": "ok", "data": {"1": {"clan_id": 88, "role": "private", "joined_at": 100}}})));
            }
            if url.contains("account/info") {
                return (Duration::from_millis(100), Some(serde_json::json!({"status": "ok", "data": {"1": {"statistics": {"pvp": pvp, "pvp_solo": pvp}}}})));
            }
            (Duration::from_millis(100), Some(serde_json::json!({"status": "ok", "data": {"1": [{"ship_id": 99, "pvp": pvp}]}})))
        }));
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &["p1".into()], Options { mode: Mode::Full, ..Default::default() }, crate::cache::KEEP_SECS);
        plan.players[0].account_id = Some("1".into());
        let mut rows = plan.players.clone();
        let (mut stats_at, mut clan_at) = (None, None);
        paused().block_on(async {
            let t0 = tokio::time::Instant::now();
            fetch_progressive(&clients(http), Region::Asia, &plan, Options { mode: Mode::Full, ..Default::default() }, |i, u| {
                match &u {
                    Update::Stats(_) => stats_at = Some(t0.elapsed()),
                    Update::Clan { .. } => clan_at = Some(t0.elapsed()),
                    _ => {}
                }
                rows[i].apply(u);
            })
            .await;
        });
        assert!(stats_at.unwrap() < Duration::from_secs(1), "WG stats delayed by slow WG clan: {stats_at:?}");
        assert!(clan_at.unwrap() >= Duration::from_secs(8));
        assert_eq!(rows[0].clan.as_ref().and_then(|c| c.clan_id), Some(88));
    }

    #[test]
    fn clan_timeout_does_not_trip_stats_breaker() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            let id = url.split("accounts/").nth(1).and_then(|u| u.split('/').next()).unwrap_or_default();
            if url.contains("/clans/") {
                return (Duration::from_secs(20), None);
            }
            if url.contains("/ships/pvp/") {
                return (Duration::from_millis(100), Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"99": {"pvp": pvp}}}}})));
            }
            (Duration::from_millis(100), Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"pvp": pvp, "pvp_solo": pvp}}}})))
        }));
        let names: Vec<String> = (1..=5).map(|n| format!("p{n}")).collect();
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, Options { mode: Mode::Full, ..Default::default() }, crate::cache::KEEP_SECS);
        for (i, p) in plan.players.iter_mut().enumerate() {
            p.account_id = Some((i + 1).to_string());
        }
        let mut rows = plan.players.clone();
        paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, Options { mode: Mode::Full, ..Default::default() }, |i, u| rows[i].apply(u)));
        assert!(rows.iter().all(|p| p.status == Status::Ready));
        let sent = log.lock().unwrap().clone();
        assert!(!sent.iter().any(|u| u.contains("api.worldofwarships")), "clan timeouts must not trip Vortex stats breaker: {sent:?}");
    }

    #[test]
    fn clan_update_does_not_clear_seven_day_pending() {
        let mut p = RawPlayer { status: Status::Ready, account_id: Some("10".into()), pending: vec!["extras".into()], ..RawPlayer::new("p1") };
        p.apply(Update::Clan { account_id: "10".into(), clan: PlayerClan { clan_id: Some(123), tag: Some("ABC".into()), ..Default::default() } });
        assert_eq!(p.clan.as_ref().and_then(|c| c.clan_id), Some(123));
        assert!(p.waits("extras"), "Update::Clan must not clear pending extras");
    }

    #[test]
    fn hidden_player_can_still_receive_clan() {
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            if url.contains("/clans/") {
                return (Duration::from_millis(50), Some(serde_json::json!({"status": "ok", "data": {"clan_id": 456, "role": "private", "joined_at": "2024-01-01T00:00:00", "clan": {"tag": "HID"}}})));
            }
            if url.contains("/ships/pvp/") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"55": {"statistics": {}}}})));
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"55": {"hidden_profile": true, "statistics": {"basic": {"created_at": 1_700_000_000}}}}})))
        }));
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &["HiddenOne".into()], Options { mode: Mode::Full, ..Default::default() }, crate::cache::KEEP_SECS);
        plan.players[0].account_id = Some("55".into());
        let mut rows = plan.players.clone();
        paused().block_on(fetch_progressive(&clients(http), Region::Asia, &plan, Options { mode: Mode::Full, ..Default::default() }, |i, u| rows[i].apply(u)));
        assert_eq!(rows[0].status, Status::Hidden);
        assert_eq!(rows[0].clan.as_ref().and_then(|c| c.clan_id), Some(456));
    }

    #[test]
    fn wg_clan_is_never_uploaded_to_relay() {
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            if url.contains("vortex") {
                return (Duration::ZERO, None);
            }
            if url.contains("clans/accountinfo") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"1": {"clan_id": 999, "role": "private", "joined_at": 100}}})));
            }
            if url.contains("account/info") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"1": {"statistics": {"pvp": pvp, "pvp_solo": pvp}}}})));
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {"1": [{"ship_id": 99, "pvp": pvp}]}})))
        }));
        let sink = Arc::new(std::sync::Mutex::new(crate::relay::Sink::default()));
        let mut c = clients(http);
        c.sink = Some(sink.clone());
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &["p1".into()], Options { mode: Mode::Full, ..Default::default() }, crate::cache::KEEP_SECS);
        plan.players[0].account_id = Some("1".into());
        let mut rows = plan.players.clone();
        paused().block_on(fetch_progressive(&c, Region::Asia, &plan, Options { mode: Mode::Full, ..Default::default() }, |i, u| rows[i].apply(u)));
        assert_eq!(rows[0].clan.as_ref().and_then(|c| c.clan_id), Some(999));
        let got = sink.lock().unwrap();
        assert!(got.stats.is_empty());
        assert!(got.clans.is_empty(), "WG clan must never enter relay sink");
    }

    #[test]
    fn vortex_clan_breaker_cuts_short_stalled_queue_without_tripping_stats() {
        let log = std::sync::Arc::new(std::sync::Mutex::new(Vec::<String>::new()));
        let seen = log.clone();
        let mut http = quick_http();
        http.answer = Some(std::sync::Arc::new(move |url: &str| {
            seen.lock().unwrap().push(url.to_string());
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            let id = url.split("accounts/").nth(1).and_then(|u| u.split('/').next()).unwrap_or_default();
            if url.contains("/clans/") {
                return (Duration::from_secs(20), None);
            }
            if url.contains("/ships/pvp/") {
                return (Duration::from_millis(100), Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"99": {"pvp": pvp}}}}})));
            }
            (Duration::from_millis(100), Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"pvp": pvp, "pvp_solo": pvp}}}})))
        }));
        let names: Vec<String> = (1..=24).map(|n| format!("p{n}")).collect();
        let mut plan = crate::cache::PlayerCache::load(None).plan(Region::Asia, &names, Options { mode: Mode::Full, ..Default::default() }, crate::cache::KEEP_SECS);
        for (i, p) in plan.players.iter_mut().enumerate() {
            p.account_id = Some((i + 1).to_string());
        }
        let mut rows = plan.players.clone();
        let took = paused().block_on(async {
            let t0 = tokio::time::Instant::now();
            fetch_progressive(&clients(http), Region::Asia, &plan, Options { mode: Mode::Full, ..Default::default() }, |i, u| rows[i].apply(u)).await;
            t0.elapsed()
        });
        assert!(rows.iter().all(|p| p.status == Status::Ready), "all 24 stats must still succeed on Vortex");
        let sent = log.lock().unwrap().clone();
        let clan_reqs = sent.iter().filter(|u| u.contains("/clans/")).count();
        assert!(clan_reqs <= 4, "clan breaker must stop stalled queue early, got {clan_reqs} requests");
        assert!(took < Duration::from_secs(30), "24 stalled clans must not stall 120s, took {took:?}");
        assert!(!sent.iter().any(|u| u.contains("api.worldofwarships")), "stalled clans must not trip Vortex stats breaker");
    }

    #[test]
    fn battle_clan_budget_caps_overlapping_opening_and_refresh_clans_at_two() {
        let active = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let peak = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let active_c = active.clone();
        let peak_c = peak.clone();
        let mut http = quick_http();
        // Use a real HTTP answer with delay to observe concurrent clan requests across opening + refresh.
        http.answer = Some(Arc::new(move |url: &str| {
            let pvp = serde_json::json!({"battles": 10, "wins": 5});
            let id = url.split("accounts/").nth(1).and_then(|u| u.split('/').next()).unwrap_or_default();
            if url.contains("/clans/") {
                let cur = active_c.fetch_add(1, Ordering::SeqCst) + 1;
                peak_c.fetch_max(cur, Ordering::SeqCst);
                return (
                    Duration::from_millis(200),
                    Some(serde_json::json!({"status": "ok", "data": {"clan_id": 700, "role": "private", "joined_at": "2024-01-01T00:00:00", "clan": {"tag": "CAP"}}})),
                );
            }
            if url.contains("/ships/pvp/") {
                return (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"99": {"pvp": pvp}}}}})));
            }
            (Duration::ZERO, Some(serde_json::json!({"status": "ok", "data": {id: {"statistics": {"pvp": pvp, "pvp_solo": pvp}}}})))
        }));

        let mut c = clients(http);
        c.begin_battle(Vec::new());
        let full = Options { mode: Mode::Full, ..Default::default() };
        // Opening plan: 4 shared-fresh rows needing clan extras.
        let open_plan = Plan {
            players: (1..=4)
                .map(|n| RawPlayer { account_id: Some(n.to_string()), status: Status::Ready, ..RawPlayer::new(&format!("open{n}")) })
                .collect(),
            need_stats: vec![false; 4],
            need_extras: vec![true; 4],
            roster_human: vec![false; 4],
            bases: Vec::new(),
            ship_ids: Vec::new(),
        };
        // Refresh plan: 4 cached rows needing stats + clans.
        let ref_plan = Plan {
            players: (5..=8)
                .map(|n| RawPlayer { account_id: Some(n.to_string()), ..RawPlayer::new(&format!("ref{n}")) })
                .collect(),
            need_stats: vec![true; 4],
            need_extras: vec![false; 4],
            roster_human: vec![false; 4],
            bases: Vec::new(),
            ship_ids: Vec::new(),
        };

        let mut open_players = open_plan.players.clone();
        let mut ref_players = ref_plan.players.clone();
        let c2 = c.clone();
        let active_dec1 = active.clone();
        let active_dec2 = active.clone();
        paused().block_on(async {
            let f1 = fetch_opening(&c, Region::Asia, &open_plan, full, &[], |i, u| {
                if matches!(u, Update::Clan { .. }) {
                    active_dec1.fetch_sub(1, Ordering::SeqCst);
                }
                open_players[i].apply(u);
            });
            let f2 = fetch_progressive(&c2, Region::Asia, &ref_plan, full, |i, u| {
                if matches!(u, Update::Clan { .. }) {
                    active_dec2.fetch_sub(1, Ordering::SeqCst);
                }
                ref_players[i].apply(u);
            });
            tokio::join!(f1, f2);
        });
        assert!(open_players.iter().all(|p| p.clan.as_ref().and_then(|c| c.clan_id) == Some(700)));
        assert!(ref_players.iter().all(|p| p.clan.as_ref().and_then(|c| c.clan_id) == Some(700)));
        assert!(peak.load(Ordering::SeqCst) <= MAX_VORTEX_CLANS, "peak concurrent clans across opening+refresh was {}", peak.load(Ordering::SeqCst));
    }
}
